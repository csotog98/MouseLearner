//! Transcripción del micrófono con marcas de tiempo sincronizadas con la sesión.
//!
//! Método estándar local (offline): [whisper.cpp](https://github.com/ggml-org/whisper.cpp)
//! como binario externo, el mismo patrón del vídeo con ffmpeg: este programa no
//! enlaza el modelo, lanza el binario y degrada sin él (licencia MIT; los
//! modelos ggml tienen sus propios términos).
//!
//! | Plataforma | Micrófono para ffmpeg | Requisito |
//! |---|---|---|
//! | Linux | `-f pulse` (fuente por defecto de pactl) | `ffmpeg` |
//! | Windows | `-f dshow` (primer micrófono de DirectShow) | `ffmpeg` |
//! | macOS | `-f avfoundation` (`:0`, audio por defecto) | `ffmpeg` + permiso de micrófono |
//!
//! Además, en paralelo, se graba el audio del PC (monitor del sink; en Windows
//! el dispositivo de bucle DirectShow: «Mezcla estéreo» o
//! virtual-audio-capturer; macOS no lo permite) directamente a
//! `audio-pc.mp3` (libmp3lame, 192 kbps) con otro proceso de ffmpeg.
//!
//! Flujo: durante la sesión ffmpeg escribe `audio-micro.wav` (16 kHz mono, el
//! formato nativo de whisper); al parar la sesión, `whisper-cli -oj` escribe
//! `transcripcion.json` con los segmentos en ms, desplazados con `-ot` para
//! que sean relativos al inicio de la sesión (como `video.start_offset_ms`
//! para el vídeo); por último se fusionan en `session_events.json` como
//! `transcripcion.segmentos`. Si el proceso principal muere a mitad de la
//! transcripción, el hijo de whisper sigue vivo y deja `transcripcion.json`
//! (sin fusionar) en la carpeta de la sesión.
//!
//! Configuración por variables de entorno:
//! - `REGISTRADOR_WHISPER_BIN`: ruta del binario (si no, `whisper-cli` en PATH).
//! - `REGISTRADOR_WHISPER_MODELO`: ruta al modelo ggml; si falta, se busca en
//!   `~/.cache/whisper/` (preferencia: base, small, resto sin variantes `.en`).
//! - `REGISTRADOR_IDIOMA`: idioma de la transcripción (por defecto `es`).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Formato nativo de whisper: 16 kHz mono (~1,2 MB/min en PCM 16 bits).
const SAMPLE_RATE: u32 = 16_000;
const IDIOMA_DEFECTO: &str = "es";
/// Espera al cierre limpio de ffmpeg antes de escalar a señales más fuertes.
const STOP_GRACE: Duration = Duration::from_secs(6);
/// El binario moderno de whisper.cpp (el antiguo `main` se descarta a
/// propósito: lanzar cualquier ejecutable de PATH llamado `main` sería una sorpresa).
const BINARIO_WHISPER: &str = "whisper-cli";

/// Resumen de la transcripción dentro de `session_events.json`.
#[derive(Debug, Clone, Serialize)]
pub struct TranscripcionInfo {
    /// Motor con versión, p. ej. «whisper.cpp v1.9.5».
    pub motor: String,
    /// Nombre del fichero del modelo usado.
    pub modelo: String,
    /// Idioma pedido (o detectado, con `auto`).
    pub idioma: String,
    /// WAV del micro transcripto.
    pub audio: String,
    /// Milisegundos de sesión al empezar a grabar el micro.
    pub inicio_ms: u64,
    /// «grabando», «procesando», «guardada», «no disponible: …» o «error: …».
    pub estado: String,
    /// Segmentos con tiempos relativos al inicio de la sesión.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub segmentos: Vec<Segmento>,
}

/// Un tramo de habla con sus tiempos de sesión y su texto.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Segmento {
    pub inicio_ms: u64,
    pub fin_ms: u64,
    pub texto: String,
}

/// Micrófono detectado, según plataforma.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FuenteMicro {
    /// Nombre de la fuente de PulseAudio/PipeWire.
    Pulse(String),
    /// Nombre del dispositivo DirectShow (Windows).
    DShow(String),
    /// Dispositivo de audio por defecto de macOS.
    AvFoundation,
}

impl FuenteMicro {
    /// Detecta el micrófono de la plataforma; None si no hay ninguno utilizable.
    pub(crate) fn detectar() -> Option<FuenteMicro> {
        match target_os() {
            TargetOs::Linux => crate::video::pulse_default_source().map(FuenteMicro::Pulse),
            TargetOs::Windows => {
                crate::video::dshow_microphone(&crate::video::dshow_audio_devices())
                    .map(FuenteMicro::DShow)
            }
            TargetOs::Macos => Some(FuenteMicro::AvFoundation),
        }
    }

    /// Argumentos `-f … -i …` de ffmpeg para capturar esta fuente.
    fn argumentos_entrada(&self) -> Vec<String> {
        match self {
            FuenteMicro::Pulse(fuente) => vec![
                "-f".to_owned(),
                "pulse".to_owned(),
                "-i".to_owned(),
                fuente.clone(),
            ],
            FuenteMicro::DShow(nombre) => vec![
                "-f".to_owned(),
                "dshow".to_owned(),
                "-i".to_owned(),
                format!("audio={nombre}"),
            ],
            FuenteMicro::AvFoundation => vec![
                "-f".to_owned(),
                "avfoundation".to_owned(),
                "-i".to_owned(),
                ":0".to_owned(),
            ],
        }
    }
}

/// Fuente del audio del sistema (la salida del PC), independiente del micro.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FuenteAudioPc {
    /// Monitor de la salida por defecto de PulseAudio/PipeWire.
    Pulse(String),
    /// Dispositivo de bucle de DirectShow (Windows).
    DShow(String),
}

impl FuenteAudioPc {
    /// Detecta el audio del sistema; None si esta plataforma no lo permite.
    pub(crate) fn detectar() -> Option<FuenteAudioPc> {
        match target_os() {
            TargetOs::Linux => crate::video::pulse_monitor_source().map(FuenteAudioPc::Pulse),
            TargetOs::Windows => {
                crate::video::dshow_loopback(&crate::video::dshow_audio_devices())
                    .map(FuenteAudioPc::DShow)
            }
            // macOS no permite capturar el audio del sistema por medios públicos.
            TargetOs::Macos => None,
        }
    }

    /// Argumentos `-f … -i …` de ffmpeg para capturar esta fuente.
    fn argumentos_entrada(&self) -> Vec<String> {
        match self {
            FuenteAudioPc::Pulse(fuente) => vec![
                "-f".to_owned(),
                "pulse".to_owned(),
                "-i".to_owned(),
                fuente.clone(),
            ],
            FuenteAudioPc::DShow(nombre) => vec![
                "-f".to_owned(),
                "dshow".to_owned(),
                "-i".to_owned(),
                format!("audio={nombre}"),
            ],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetOs {
    Linux,
    Windows,
    Macos,
}

fn target_os() -> TargetOs {
    match std::env::consts::OS {
        "windows" => TargetOs::Windows,
        "macos" => TargetOs::Macos,
        _ => TargetOs::Linux,
    }
}

/// Una captura de audio en curso (micro → WAV, audio del PC → MP3).
#[derive(Debug)]
struct Captura {
    hijo: Child,
    ruta: PathBuf,
    offset_ms: u64,
}

#[derive(Debug)]
struct Interno {
    ffmpeg: Option<PathBuf>,
    bin: Option<PathBuf>,
    version: Option<String>,
    modelo: Option<PathBuf>,
    idioma: String,
    /// Nota de arranque precalculada en probe (nunca se recalcula bajo el mutex).
    nota: Option<String>,
    /// `true` si esta plataforma puede grabar audio (micro o PC).
    disponible: bool,
    /// Fuente del audio del sistema detectada en probe.
    fuente_pc: Option<FuenteAudioPc>,
    captura: Option<Captura>,
    captura_pc: Option<Captura>,
    /// MP3 con el audio del PC, cuando se capturó.
    pc_ruta: Option<String>,
    pc_error: Option<String>,
    resultado: Option<TranscripcionInfo>,
    transcrito: bool,
}

/// Transcripción del micro con whisper.cpp, compartida por CLI y GUI.
pub struct Transcriptor {
    enabled: AtomicBool,
    interno: Mutex<Interno>,
}

impl Default for Transcriptor {
    fn default() -> Self {
        Self::new()
    }
}

impl Transcriptor {
    pub fn new() -> Self {
        Self {
            enabled: AtomicBool::new(true),
            interno: Mutex::new(Interno {
                ffmpeg: None,
                bin: None,
                version: None,
                modelo: None,
                idioma: IDIOMA_DEFECTO.to_owned(),
                nota: None,
                disponible: false,
                fuente_pc: None,
                captura: None,
                captura_pc: None,
                pc_ruta: None,
                pc_error: None,
                resultado: None,
                transcrito: false,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Interno> {
        self.interno
            .lock()
            .unwrap_or_else(|envenenado| envenenado.into_inner())
    }

    /// Localiza binarios, modelo, micrófono y audio del sistema; precalcula la
    /// nota de arranque. Devuelve `true` si se puede grabar audio.
    pub fn probe(&self) -> bool {
        let mut g = self.lock();
        g.idioma = std::env::var("REGISTRADOR_IDIOMA")
            .ok()
            .filter(|valor| !valor.trim().is_empty())
            .unwrap_or_else(|| IDIOMA_DEFECTO.to_owned());
        g.ffmpeg = crate::video::locate_binary("ffmpeg", "FFMPEG_BIN");
        g.bin = locate_binario();
        g.version = g.bin.as_deref().and_then(version_whisper);
        g.modelo = buscar_modelo(&g.idioma);
        let micro = FuenteMicro::detectar();
        g.fuente_pc = FuenteAudioPc::detectar();

        let razon_micro = if g.ffmpeg.is_none() {
            Some(
                "no se encontró ffmpeg: instálalo (Windows: `winget install ffmpeg`, \
                 macOS: `brew install ffmpeg`, Linux: gestor de paquetes de tu distribución)"
                    .to_owned(),
            )
        } else if g.bin.is_none() {
            Some(
                "whisper.cpp no encontrado: pon whisper-cli junto al ejecutable (o en bin/), o instálalo (Arch: `sudo pacman -S whisper-cpp`; otros: compila whisper.cpp y apunta REGISTRADOR_WHISPER_BIN al binario)"
                    .to_owned(),
            )
        } else if g.modelo.is_none() {
            Some(
                "falta el modelo ggml; descarga uno en ~/.cache/whisper, por ejemplo: \
                 curl -L --create-dirs -o ~/.cache/whisper/ggml-base.bin \
                 https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.bin \
                 (o apunta REGISTRADOR_WHISPER_MODELO a un modelo ggml)"
                    .to_owned(),
            )
        } else if micro.is_none() {
            Some("no se encontró micrófono".to_owned())
        } else {
            None
        };
        let razon_pc = if g.ffmpeg.is_none() {
            Some("sin ffmpeg".to_owned())
        } else if g.fuente_pc.is_none() {
            Some(match target_os() {
                TargetOs::Macos => "macOS no permite capturar el audio del sistema".to_owned(),
                TargetOs::Windows => crate::video::AYUDA_BUCLE_WINDOWS.to_owned(),
                TargetOs::Linux => "pactl no está disponible".to_owned(),
            })
        } else {
            None
        };
        g.disponible = razon_micro.is_none() || razon_pc.is_none();

        let micro_descripcion = || {
            format!(
                "micro transcrito con whisper.cpp {} (modelo {}) · idioma {}",
                g.version.as_deref().unwrap_or("?"),
                nombre_de(g.modelo.as_ref()).unwrap_or_default(),
                g.idioma
            )
        };
        g.nota = Some(match (&razon_micro, &razon_pc) {
            (None, None) => format!("audio: {} · audio del PC en MP3", micro_descripcion()),
            (None, Some(pc)) => format!("audio: {} · sin audio del PC: {pc}", micro_descripcion()),
            (Some(micro), None) => format!("audio del PC en MP3 · transcripción no disponible: {micro}"),
            (Some(micro), Some(pc)) => format!(
                "transcripción no disponible: {micro}; sin audio del PC: {pc}"
            ),
        });
        g.disponible
    }

    /// `true` si esta plataforma puede grabar audio (micro y/o PC).
    pub fn available(&self) -> bool {
        self.lock().disponible
    }

    /// Nota para `environment` y el arranque; siempre disponible tras probe.
    pub fn nota_arranque(&self) -> Option<String> {
        self.lock().nota.clone()
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    /// Lanza las capturas de la sesión: micro al WAV (para transcribir) y
    /// audio del PC al MP3.
    pub fn start(&self, wav_micro: &Path, mp3_pc: &Path, offset_ms: u64) {
        if !self.is_enabled() {
            return;
        }
        let mut g = self.lock();
        let Some(ffmpeg) = g.ffmpeg.clone() else {
            return;
        };
        // Micro → WAV (transcripción).
        if g.captura.is_none() && g.resultado.is_none() {
            if let Some(micro) = FuenteMicro::detectar() {
                let argumentos = args_captura(&micro, wav_micro);
                let log = wav_micro.with_extension("log");
                match spawn_ffmpeg(&ffmpeg, &argumentos, &log) {
                    Ok(hijo) => {
                        g.captura = Some(Captura {
                            hijo,
                            ruta: wav_micro.to_owned(),
                            offset_ms,
                        })
                    }
                    Err(error) => {
                        g.resultado = Some(info_en(
                            &g,
                            wav_micro,
                            offset_ms,
                            &format!("error: no se pudo capturar el micro: {error}"),
                        ));
                    }
                }
            }
        }
        // Audio del PC → MP3.
        if g.captura_pc.is_none() && g.pc_ruta.is_none() && g.pc_error.is_none() {
            if let Some(fuente) = g.fuente_pc.clone() {
                let argumentos = args_captura_pc(&fuente, mp3_pc);
                let log = mp3_pc.with_extension("log");
                match spawn_ffmpeg(&ffmpeg, &argumentos, &log) {
                    Ok(hijo) => {
                        g.captura_pc = Some(Captura {
                            hijo,
                            ruta: mp3_pc.to_owned(),
                            offset_ms,
                        })
                    }
                    Err(error) => {
                        g.pc_error = Some(format!("no se pudo capturar el audio del PC: {error}"))
                    }
                }
            }
        }
    }

    /// Cierra las capturas: deja el WAV del micro listo para transcribir y el
    /// MP3 del audio del PC cerrado en la carpeta de la sesión.
    pub fn parar(&self) {
        let (captura, captura_pc) = {
            let mut g = self.lock();
            (g.captura.take(), g.captura_pc.take())
        };
        if let Some(mut captura) = captura {
            parar_ffmpeg(&mut captura.hijo);
            let vacio = std::fs::metadata(&captura.ruta)
                .map(|m| m.len() == 0)
                .unwrap_or(true);
            let mut g = self.lock();
            g.resultado = Some(if vacio {
                info_en(&g, &captura.ruta, captura.offset_ms, "error: la captura del micro no dejó audio")
            } else {
                info_en(&g, &captura.ruta, captura.offset_ms, "procesando")
            });
        }
        if let Some(mut captura_pc) = captura_pc {
            parar_ffmpeg(&mut captura_pc.hijo);
            let valido = std::fs::metadata(&captura_pc.ruta)
                .map(|m| m.len() > 0)
                .unwrap_or(false);
            let mut g = self.lock();
            if valido {
                g.pc_ruta = Some(captura_pc.ruta.display().to_string());
            } else {
                g.pc_error = Some("la captura del audio del PC no dejó audio".to_owned());
            }
        }
    }

    /// Ruta del MP3 con el audio del PC, si se capturó.
    pub fn audio_pc(&self) -> Option<String> {
        self.lock().pc_ruta.clone()
    }

    /// Estado para el JSON de la sesión.

    /// Estado para el JSON de la sesión.
    pub fn info(&self) -> Option<TranscripcionInfo> {
        self.lock().resultado.clone()
    }

    /// Línea para la interfaz; vacía si no hay nada que mostrar.
    pub fn texto_estado(&self) -> String {
        let g = self.lock();
        match &g.resultado {
            Some(info) => match info.estado.as_str() {
                "guardada" => format!("Transcripción: guardada ({} segmentos)", info.segmentos.len()),
                "procesando" => "Transcripción: transcribiendo el micro…".to_owned(),
                otro => format!("Transcripción: {otro}"),
            },
            None => match (g.captura.is_some(), g.captura_pc.is_some()) {
                (true, true) => "Audio: grabando el micro y el PC (MP3)".to_owned(),
                (true, false) => "Audio: grabando el micro".to_owned(),
                (false, true) => "Audio: grabando el PC (MP3)".to_owned(),
                (false, false) => String::new(),
            },
        }
    }

    /// `true` cuando la transcripción está corriendo o pendiente de correr.
    pub fn en_curso(&self) -> bool {
        self.lock()
            .resultado
            .as_ref()
            .is_some_and(|info| info.estado == "procesando")
    }

    /// Transcribe el WAV y fusiona los segmentos en el JSON de la sesión.
    /// Idempotente y síncrono: la CLI lo llama antes de salir, la GUI en un hilo.
    pub fn transcribir(&self, json_sesion: &Path) {
        let (bin, modelo, idioma, wav, offset) = {
            let mut g = self.lock();
            if g.transcrito {
                return;
            }
            g.transcrito = true;
            match (&g.bin, &g.modelo, g.resultado.as_ref()) {
                (Some(bin), Some(modelo), Some(info)) if info.estado == "procesando" => {
                    (bin.clone(), modelo.clone(), g.idioma.clone(), PathBuf::from(&info.audio), info.inicio_ms)
                }
                _ => return, // sin captura o sin motor: el JSON ya explica el estado
            }
        };

        let dir_sesion = json_sesion.parent().unwrap_or(Path::new(".")).to_path_buf();
        let prefijo = dir_sesion.join("transcripcion");
        let argumentos = args_whisper(&modelo, &idioma, &wav, offset, &prefijo);

        // El binario escribe su JSON en `transcripcion.json`; su registro va a
        // `transcripcion.log`. El hijo sobrevive a este proceso si este muere.
        let salida = Command::new(&bin)
            .args(&argumentos)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output();

        let exito = salida.as_ref().is_ok_and(|s| s.status.success());
        let parseo = if exito {
            std::fs::read_to_string(prefijo.with_extension("json"))
                .ok()
                .and_then(|texto| parsear_salida_whisper(&texto))
        } else {
            None
        };

        if let Ok(salida) = &salida {
            let _ = std::fs::write(dir_sesion.join("transcripcion.log"), &salida.stderr);
        }

        let mut g = self.lock();
        let mut info = match g.resultado.clone() {
            Some(info) if info.estado == "procesando" => info,
            _ => return,
        };
        match parseo {
            Some((segmentos, idioma_detectado)) => {
                info.estado = "guardada".to_owned();
                info.segmentos = segmentos;
                if idioma == "auto"
                    && let Some(detectado) = idioma_detectado
                {
                    info.idioma = detectado;
                }
            }
            None => {
                let detalle = salida
                    .ok()
                    .map(|s| cola_texto(&String::from_utf8_lossy(&s.stderr)))
                    .unwrap_or_else(|| "whisper falló".to_owned());
                info.estado = format!("error: {detalle}");
            }
        }
        if let Ok(valor) = serde_json::to_value(&info) {
            let _ = inyectar_en_json(json_sesion, valor);
        }
        g.resultado = Some(info);
    }
}

/// Info en un estado concreto («procesando», «error: …»).
fn info_en(g: &Interno, wav: &Path, offset_ms: u64, estado: &str) -> TranscripcionInfo {
    TranscripcionInfo {
        motor: format!("whisper.cpp {}", g.version.as_deref().unwrap_or("?")),
        modelo: nombre_de(g.modelo.as_ref()).unwrap_or_default(),
        idioma: g.idioma.clone(),
        audio: wav.display().to_string(),
        inicio_ms: offset_ms,
        estado: estado.to_owned(),
        segmentos: Vec::new(),
    }
}

/// Nombre de fichero de una ruta opcional.
fn nombre_de(ruta: Option<&PathBuf>) -> Option<String> {
    ruta.and_then(|ruta| ruta.file_name())
        .map(|nombre| nombre.to_string_lossy().into_owned())
}

/// Argumentos de ffmpeg para capturar el micro al WAV.
fn args_captura(micro: &FuenteMicro, wav: &Path) -> Vec<String> {
    let mut args = vec!["-hide_banner".to_owned(), "-loglevel".to_owned(), "warning".to_owned()];
    args.extend(micro.argumentos_entrada());
    args.extend([
        "-ac".to_owned(),
        "1".to_owned(),
        "-ar".to_owned(),
        SAMPLE_RATE.to_string(),
        "-c:a".to_owned(),
        "pcm_s16le".to_owned(),
        "-y".to_owned(),
        wav.display().to_string(),
    ]);
    args
}

/// Argumentos de ffmpeg para el audio del PC: monitor del sink a MP3.
fn args_captura_pc(fuente: &FuenteAudioPc, mp3: &Path) -> Vec<String> {
    let mut args = vec!["-hide_banner".to_owned(), "-loglevel".to_owned(), "warning".to_owned()];
    args.extend(fuente.argumentos_entrada());
    args.extend([
        "-c:a".to_owned(),
        "libmp3lame".to_owned(),
        "-b:a".to_owned(),
        "192k".to_owned(),
        "-y".to_owned(),
        mp3.display().to_string(),
    ]);
    args
}

/// Argumentos de whisper-cli: modelo, WAV, idioma, salida JSON y offset de
/// sesión (`-ot`, en ms) para que los tiempos sean relativos al inicio.
fn args_whisper(modelo: &Path, idioma: &str, wav: &Path, offset_ms: u64, prefijo_salida: &Path) -> Vec<String> {
    vec![
        "-m".to_owned(),
        modelo.display().to_string(),
        "-f".to_owned(),
        wav.display().to_string(),
        "-l".to_owned(),
        idioma.to_owned(),
        "-ot".to_owned(),
        offset_ms.to_string(),
        "-oj".to_owned(),
        "-of".to_owned(),
        prefijo_salida.display().to_string(),
    ]
}

/// Salida JSON básica de whisper-cli (`-oj`).
#[derive(Debug, Deserialize)]
struct SalidaWhisper {
    #[serde(default)]
    transcription: Vec<SegmentoWhisper>,
    #[serde(default)]
    result: ResultadoWhisper,
}

#[derive(Debug, Deserialize)]
struct SegmentoWhisper {
    offsets: OffsetWhisper,
    #[serde(default)]
    text: String,
}

#[derive(Debug, Deserialize)]
struct OffsetWhisper {
    from: u64,
    to: u64,
}

#[derive(Debug, Deserialize, Default)]
struct ResultadoWhisper {
    #[serde(default)]
    language: Option<String>,
}

/// Parsea la salida de whisper: segmentos normalizados e idioma detectado.
fn parsear_salida_whisper(texto: &str) -> Option<(Vec<Segmento>, Option<String>)> {
    let salida: SalidaWhisper = serde_json::from_str(texto).ok()?;
    let segmentos = salida
        .transcription
        .into_iter()
        .map(|s| Segmento {
            inicio_ms: s.offsets.from,
            fin_ms: s.offsets.to,
            texto: s.text.trim().to_owned(),
        })
        .collect();
    Some((segmentos, salida.result.language))
}

/// Añade el campo «transcripcion» al JSON de la sesión ya guardado.
fn inyectar_en_json(ruta_sesion: &Path, valor: serde_json::Value) -> std::io::Result<()> {
    let contenido = std::fs::read_to_string(ruta_sesion)?;
    let mut raiz: serde_json::Value = serde_json::from_str(&contenido)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    raiz["transcripcion"] = valor;
    let mut texto = serde_json::to_string_pretty(&raiz)?;
    texto.push('\n');
    std::fs::write(ruta_sesion, texto)
}

/// Última línea no vacía de un texto de error, para los estados «error: …».
fn cola_texto(texto: &str) -> String {
    texto
        .lines()
        .rev()
        .map(str::trim)
        .find(|linea| !linea.is_empty())
        .unwrap_or("sin detalle")
        .to_owned()
}

/// Ruta del binario whisper-cli: junto al ejecutable, en PATH, o env override.
fn locate_binario() -> Option<PathBuf> {
    crate::video::locate_binary(BINARIO_WHISPER, "REGISTRADOR_WHISPER_BIN")
}

/// Versión de whisper-cli: de «whisper.cpp version: 1.9.5-dev» queda «1.9.5-dev».
fn version_whisper(bin: &Path) -> Option<String> {
    let salida = Command::new(bin).arg("--version").output().ok()?;
    let linea = String::from_utf8_lossy(&salida.stdout);
    let texto = linea.lines().next()?.trim();
    Some(texto.strip_prefix("whisper.cpp version:").unwrap_or(texto).trim().to_owned())
        .filter(|version| !version.is_empty())
}

/// Modelo ggml: env override, o búsqueda en ~/.cache/whisper por preferencia.
fn buscar_modelo(idioma: &str) -> Option<PathBuf> {
    if let Some(ruta) = std::env::var_os("REGISTRADOR_WHISPER_MODELO") {
        let ruta = PathBuf::from(ruta);
        if ruta.is_file() {
            return Some(ruta);
        }
    }
    // Junto al ejecutable (paquete portable): raíz, models/, modelos/.
    if let Ok(exe) = std::env::current_exe()
        && let Some(carpeta) = exe.parent()
    {
        for sub in ["", "models", "modelos"] {
            let dir = if sub.is_empty() { carpeta.to_path_buf() } else { carpeta.join(sub) };
            if let Some(modelo) = buscar_en_carpeta(&dir, idioma) {
                return Some(modelo);
            }
        }
    }
    // ~/.cache/whisper (instalación normal).
    let carpeta = home()?.join(".cache").join("whisper");
    buscar_en_carpeta(&carpeta, idioma)
}

fn buscar_en_carpeta(carpeta: &Path, idioma: &str) -> Option<PathBuf> {
    let nombres: Vec<String> = std::fs::read_dir(carpeta)
        .ok()?
        .flatten()
        .filter(|entrada| entrada.path().is_file())
        .filter(|entrada| entrada.file_name().to_string_lossy().starts_with("ggml"))
        .map(|entrada| entrada.file_name().to_string_lossy().into_owned())
        .collect();
    let elegido = elegir_modelo(nombres.iter().map(String::as_str), idioma)?;
    Some(carpeta.join(elegido))
}

/// Política de elección de modelo entre los ggml de una carpeta: los nombres
/// llegan ya filtrados por prefijo `ggml`. Preferencia base > small > medium >
/// large > tiny; sin variantes `.en` salvo que el idioma sea inglés.
fn elegir_modelo<'a>(nombres: impl IntoIterator<Item = &'a str>, idioma: &str) -> Option<String> {
    let solo_ingles = idioma.eq_ignore_ascii_case("en");
    let mut candidatos: Vec<&str> = nombres
        .into_iter()
        .filter(|nombre| solo_ingles || !nombre.contains(".en."))
        .collect();
    candidatos.sort();
    for preferido in ["-base", "-small", "-medium", "-large", "-tiny"] {
        if let Some(nombre) = candidatos.iter().copied().find(|nombre| nombre.contains(preferido)) {
            return Some(nombre.to_owned());
        }
    }
    candidatos.first().map(|nombre| (*nombre).to_owned())
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// ffmpeg con stdin conectado (para pedir el cierre con «q») y, en Unix,
/// PDEATHSIG: si el principal muere, el hijo recibe SIGINT y cierra el WAV
/// en vez de quedarse grabando el micro para siempre.
fn spawn_ffmpeg(bin: &Path, args: &[String], log: &Path) -> std::io::Result<Child> {
    let log_archivo = std::fs::File::create(log)?;
    let log_err = log_archivo.try_clone()?;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: pre_exec corre en el hijo recién creado antes de exec; prctl
        // solo fija la señal de muerte del padre.
        unsafe {
            Command::new(bin)
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::from(log_archivo))
                .stderr(Stdio::from(log_err))
                .pre_exec(|| {
                    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGINT, 0, 0, 0);
                    Ok(())
                })
                .spawn()
        }
    }
    #[cfg(not(unix))]
    Command::new(bin)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(log_archivo))
        .stderr(Stdio::from(log_err))
        .spawn()
}

/// Cierre limpio de ffmpeg: «q» por stdin, luego SIGINT/kill como reserva.
fn parar_ffmpeg(hijo: &mut Child) {
    if let Some(mut stdin) = hijo.stdin.take() {
        let _ = stdin.write_all(b"q");
        let _ = stdin.flush();
        drop(stdin);
    }
    if !espera_salida(hijo, STOP_GRACE) {
        #[cfg(unix)]
        // SAFETY: enviar SIGINT a un pid propio (hijo) es inofensivo si ya salió.
        unsafe {
            libc::kill(hijo.id() as libc::pid_t, libc::SIGINT);
        }
        if !espera_salida(hijo, Duration::from_secs(2)) {
            let _ = hijo.kill();
        }
    }
    let _ = hijo.wait();
}

/// `true` cuando el hijo terminó dentro del plazo.
fn espera_salida(hijo: &mut Child, plazo: Duration) -> bool {
    let limite = Instant::now() + plazo;
    loop {
        match hijo.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {}
            Err(_) => return true,
        }
        if Instant::now() >= limite {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captura_pulse_graba_wav_de_16k_mono() {
        let fuente = FuenteMicro::Pulse("alsa_input.mic".to_owned());
        let args = args_captura(&fuente, Path::new("/tmp/a.wav"));
        assert!(args.windows(2).any(|p| p[0] == "-f" && p[1] == "pulse"));
        assert!(args.windows(2).any(|p| p[0] == "-i" && p[1] == "alsa_input.mic"));
        assert!(args.contains(&"16000".to_owned()) && args.contains(&"1".to_owned()));
        assert!(args.contains(&"pcm_s16le".to_owned()));
        assert_eq!(args.last().unwrap(), "/tmp/a.wav");
    }

    #[test]
    fn captura_dshow_y_avfoundation_por_plataforma() {
        let dshow = FuenteMicro::DShow("Micro (Realtek)".to_owned());
        let args = args_captura(&dshow, Path::new("a.wav"));
        assert!(args.windows(2).any(|p| p[1] == "audio=Micro (Realtek)"));

        let args_av = args_captura(&FuenteMicro::AvFoundation, Path::new("a.wav"));
        assert!(args_av.windows(2).any(|p| p[0] == "-f" && p[1] == "avfoundation"));
        assert!(args_av.contains(&":0".to_owned()));
    }

    #[test]
    fn whisper_recibe_modelo_idioma_offset_y_salida_json() {
        let args = args_whisper(
            Path::new("/m/ggml-base.bin"),
            "es",
            Path::new("/s/audio.wav"),
            1866,
            Path::new("/s/transcripcion"),
        );
        let valor = |nombre: &str| args.iter().position(|a| a == nombre).map(|i| args[i + 1].clone());
        assert_eq!(valor("-m").as_deref(), Some("/m/ggml-base.bin"));
        assert_eq!(valor("-f").as_deref(), Some("/s/audio.wav"));
        assert_eq!(valor("-l").as_deref(), Some("es"));
        assert_eq!(valor("-ot").as_deref(), Some("1866"));
        assert!(args.contains(&"-oj".to_owned()));
        assert_eq!(valor("-of").as_deref(), Some("/s/transcripcion"));
    }

    #[test]
    fn parsea_la_salida_json_de_whisper() {
        let texto = r#"{
            "transcription": [
                {"timestamps": {"from": "00:00:00,500", "to": "00:00:02,000"},
                 "offsets": {"from": 500, "to": 2000},
                 "text": " Hola mundo."},
                {"timestamps": {"from": "00:00:03,000", "to": "00:00:04,000"},
                 "offsets": {"from": 3000, "to": 4000},
                 "text": " Otra frase. "}
            ],
            "result": {"language": "es"}
        }"#;
        let (segmentos, idioma) = parsear_salida_whisper(texto).unwrap();
        assert_eq!(
            segmentos,
            vec![
                Segmento { inicio_ms: 500, fin_ms: 2000, texto: "Hola mundo.".to_owned() },
                Segmento { inicio_ms: 3000, fin_ms: 4000, texto: "Otra frase.".to_owned() },
            ]
        );
        assert_eq!(idioma.as_deref(), Some("es"));
    }

    #[test]
    fn inyecta_la_transcripcion_en_el_json_de_sesion() {
        let ruta = std::env::temp_dir().join(format!("sesion-test-{}.json", std::process::id()));
        std::fs::write(&ruta, r#"{"version":1,"events":[]}"#).unwrap();
        let info = TranscripcionInfo {
            motor: "whisper.cpp v1.9.5".into(),
            modelo: "ggml-base.bin".into(),
            idioma: "es".into(),
            audio: "/s/audio.wav".into(),
            inicio_ms: 120,
            estado: "guardada".into(),
            segmentos: vec![Segmento { inicio_ms: 150, fin_ms: 900, texto: "prueba".into() }],
        };
        inyectar_en_json(&ruta, serde_json::to_value(&info).unwrap()).unwrap();
        let raiz: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&ruta).unwrap()).unwrap();
        assert_eq!(raiz["transcripcion"]["estado"], "guardada");
        assert_eq!(raiz["transcripcion"]["segmentos"][0]["inicio_ms"], 150);
        assert_eq!(raiz["events"], serde_json::json!([]));
        let _ = std::fs::remove_file(&ruta);
    }

    #[test]
    fn eleccion_de_modelo_por_preferencia_e_idioma() {
        let nombres = ["ggml-tiny.bin", "ggml-base.bin", "ggml-base.en.bin", "ggml-small.bin"];
        assert_eq!(elegir_modelo(nombres, "es").as_deref(), Some("ggml-base.bin"));
        assert_eq!(elegir_modelo(nombres, "en").as_deref(), Some("ggml-base.bin"));
        // En español, un modelo solo-inglés no sirve: se descarta.
        assert_eq!(elegir_modelo(["ggml-tiny.en.bin"], "es"), None);
        assert_eq!(elegir_modelo(["ggml-otro.bin"], "es").as_deref(), Some("ggml-otro.bin"));
    }

    #[test]
    fn cola_de_texto_saca_la_ultima_linea_con_contenido() {
        assert_eq!(cola_texto("uno\n\n  dos  \n"), "dos");
        assert_eq!(cola_texto("  \n"), "sin detalle");
    }
}

#[cfg(test)]
mod tests_pc {
    use super::*;

    #[test]
    fn audio_del_pc_va_a_mp3_192k() {
        let fuente = FuenteAudioPc::Pulse("alsa_output.Sink.monitor".to_owned());
        let args = args_captura_pc(&fuente, Path::new("/s/audio-pc.mp3"));
        assert!(args.windows(2).any(|p| p[0] == "-f" && p[1] == "pulse"));
        assert!(args.windows(2).any(|p| p[0] == "-i" && p[1] == "alsa_output.Sink.monitor"));
        assert!(args.windows(2).any(|p| p[0] == "-c:a" && p[1] == "libmp3lame"));
        assert!(args.windows(2).any(|p| p[0] == "-b:a" && p[1] == "192k"));
        assert_eq!(args.last().unwrap(), "/s/audio-pc.mp3");
    }

    #[test]
    fn audio_del_pc_por_dshow_usa_el_bucle() {
        let fuente = FuenteAudioPc::DShow("virtual-audio-capturer".to_owned());
        let args = args_captura_pc(&fuente, Path::new("a.mp3"));
        assert!(args.windows(2).any(|p| p[1] == "audio=virtual-audio-capturer"));
    }
}
