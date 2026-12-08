//! Grabación de vídeo (MP4) sincronizada con la sesión de eventos.
//!
//! Funciona en Windows, Linux y macOS reutilizando herramientas de código
//! abierto como procesos externos (ni este código ni los vídeos heredan sus
//! licencias):
//!
//! | Plataforma | Motor | Captura de monitores |
//! |---|---|---|
//! | Windows | ffmpeg | `gdigrab` «desktop»: todos los monitores en un vídeo |
//! | macOS | ffmpeg | `avfoundation` (pantalla principal; multi-monitor: un vídeo por pantalla) |
//! | Linux X11 | ffmpeg | `x11grab` sobre el área unión de los monitores |
//! | Linux Wayland | gpu-screen-recorder | portal xdg-desktop-portal; una instancia por monitor |
//!
//! En Wayland el portal de KDE solo permite compartir una fuente por sesión:
//! para grabar todos los monitores se lanza una instancia de
//! gpu-screen-recorder por monitor (cada una con su token
//! `-portal-session-token-filepath`, así solo se pregunta la primera vez) y al
//! parar se componen las partes (`monitor-<n>.mp4`) en un único
//! `session_events.mp4` con la disposición real del escritorio (`xstack` de
//! ffmpeg). El primer diálogo corresponde al monitor más a la izquierda. El
//! audio solo se captura en la primera instancia para no duplicarlo; la
//! composición re-codifica con libx264 (CPU).
//!
//! gpu-screen-recorder es GPL-3 y ffmpeg es LGPL: lanzados como binarios
//! separados, no obligan a cambiar la licencia de este programa.
//!
//! Audio: se mezcla el audio del sistema con el micrófono en una única pista
//! AAC. El audio del sistema no es capturable en macOS (limitación del propio
//! sistema) y en Windows necesita un dispositivo de bucle de DirectShow: la
//! «Mezcla estéreo» del driver de sonido o, si no está activada, el filtro
//! virtual-audio-capturer; el micrófono funciona siempre.
//!
//! Sincronía vídeo↔eventos: el JSON lleva `video.start_offset_ms` (sesión
//! transcurrida al lanzar el proceso) y, en Wayland con gpu-screen-recorder,
//! `video.first_frame_offset_ms` (primer fotograma real, con precisión de
//! milisegundos).
//!
//! Si el motor no está instalado, la sesión sigue grabándose solo con eventos
//! y el motivo queda anotado en el JSON.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Serialize;

/// Framerate de grabación: 30 fps sobran para correlacionar clics y dejan la GPU libre.
const FPS: u32 = 30;
/// Espera al cierre limpio antes de pasar a señales más fuertes.
const STOP_GRACE: Duration = Duration::from_secs(6);
/// Sondeo del hilo vigilante.
const WATCH_INTERVAL: Duration = Duration::from_millis(250);
/// Cuántos bytes del final del log se leen para diagnosticar un fallo.
const LOG_TAIL_BYTES: u64 = 4096;

/// Estado de la grabación de vídeo que acompaña al JSON de la sesión.
#[derive(Debug, Clone, Serialize)]
pub struct VideoInfo {
    /// Programa externo y versión detectada, p. ej. «ffmpeg 9.1».
    pub backend: String,
    /// Ruta del MP4 (real o previsto) de la sesión.
    pub file: String,
    /// Cómo se captura: «portal», «x11grab», «gdigrab» o «avfoundation».
    pub capture: String,
    /// Qué audio se graba: «sistema+micro», «sistema», «micro» o «ninguno».
    pub audio: String,
    /// «guardado», «cancelado», «no iniciado» o «error: …».
    pub status: String,
    /// Milisegundos de sesión transcurridos al lanzar el proceso.
    pub start_offset_ms: u64,
    /// Milisegundos de sesión en el primer fotograma real, si se conoció.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_frame_offset_ms: Option<u64>,
    /// MP4 de cada monitor (Wayland multipantalla), antes de componer.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub partes: Vec<String>,
}

/// Qué fuentes de audio se usarán.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AudioPlan {
    SystemAndMic,
    System,
    Mic,
    None,
}

impl AudioPlan {
    fn label(self) -> &'static str {
        match self {
            Self::SystemAndMic => "sistema+micro",
            Self::System => "sistema",
            Self::Mic => "micro",
            Self::None => "ninguno",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackendKind {
    /// gpu-screen-recorder con control por IPC (solo Linux).
    #[cfg(target_os = "linux")]
    Gsr,
    /// ffmpeg controlado por su stdin («q»).
    Ffmpeg,
}

impl BackendKind {
    /// ¿Es gpu-screen-recorder? En plataformas sin GSR siempre falso.
    fn is_gsr(self) -> bool {
        #[cfg(target_os = "linux")]
        {
            matches!(self, Self::Gsr)
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }
}

/// Sistemas operativos con estrategia propia; explícito para poder probar los
/// constructores de argumentos en cualquier plataforma.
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

/// ¿Sesión Wayland? Solo tiene sentido en Linux; en el resto, falso.
fn is_wayland() -> bool {
    #[cfg(target_os = "linux")]
    {
        crate::diagnostics::DisplayServer::detect()
            == crate::diagnostics::DisplayServer::Wayland
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Un proceso de captura: una instancia de gpu-screen-recorder por monitor en
/// Wayland, o el único ffmpeg del resto de plataformas.
#[derive(Debug)]
struct Instancia {
    child: Child,
    ipc_path: Option<PathBuf>,
    stdin: Option<std::process::ChildStdin>,
    ts_path: Option<PathBuf>,
    log_path: PathBuf,
    video_path: PathBuf,
}

#[derive(Debug)]
struct Running {
    kind: BackendKind,
    instancias: Vec<Instancia>,
    /// Geometrías (izquierda→derecha) para componer el MP4 final.
    monitores: Vec<crate::diagnostics::Monitor>,
    /// MP4 final de la sesión (el compuesto cuando hay varios monitores).
    salida: PathBuf,
}

#[derive(Debug)]
struct State {
    gsr_bin: Option<PathBuf>,
    gsr_version: Option<String>,
    ffmpeg_bin: Option<PathBuf>,
    ffmpeg_version: Option<String>,
    audio: AudioPlan,
    audio_note: Option<String>,
    unavailable_reason: Option<String>,
    running: Option<Running>,
    finished: Option<VideoInfo>,
    /// `started_at_unix_ms` de la sesión, para convertir el realtime del `.ts` en offset.
    base_realtime_ms: u64,
    /// Sesión transcurrida al lanzar el proceso.
    spawn_offset_ms: u64,
    /// Offset del primer fotograma si ya se leyó del `.ts`.
    first_frame_offset_ms: Option<u64>,
}

/// Grabador de pantalla compartido por los modos CLI y gráfico.
pub struct ScreenRecorder {
    enabled: AtomicBool,
    state: Mutex<State>,
}

impl ScreenRecorder {
    pub fn new() -> Self {
        Self {
            enabled: AtomicBool::new(true),
            state: Mutex::new(State {
                gsr_bin: None,
                gsr_version: None,
                ffmpeg_bin: None,
                ffmpeg_version: None,
                audio: AudioPlan::None,
                audio_note: None,
                unavailable_reason: None,
                running: None,
                finished: None,
                base_realtime_ms: 0,
                spawn_offset_ms: 0,
                first_frame_offset_ms: None,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Localiza los binarios y las fuentes de audio. Devuelve `true` si esta
    /// plataforma puede grabar vídeo con lo que haya instalado.
    pub fn probe(&self) -> bool {
        let mut state = self.lock();
        #[cfg(target_os = "linux")]
        {
            state.gsr_bin = locate_binary("gpu-screen-recorder", "GSR_BIN");
            state.gsr_version = state
                .gsr_bin
                .as_deref()
                .and_then(probe_version);
        }
        state.ffmpeg_bin = locate_binary("ffmpeg", "FFMPEG_BIN");
        state.ffmpeg_version = state.ffmpeg_bin.as_deref().and_then(probe_version);

        let wayland = is_wayland();
        let (audio, audio_note) = probe_audio();
        state.audio = audio;
        state.audio_note = audio_note;

        let usable = if wayland {
            state.gsr_bin.is_some()
        } else {
            state.ffmpeg_bin.is_some()
        };
        if !usable {
            state.unavailable_reason = Some(if wayland {
                "en Wayland la captura de pantalla necesita gpu-screen-recorder (instálalo, p. ej. \
                 `sudo pacman -S gpu-screen-recorder`); ffmpeg solo puede grabar la pantalla en X11"
                    .to_owned()
            } else {
                "no se encontró ffmpeg: pon ffmpeg.exe junto al ejecutable (o en una carpeta bin/ dentro), o instálalo (Windows: `winget install ffmpeg`, macOS: `brew install ffmpeg`, Linux: gestor de paquetes)"
                    .to_owned()
            });
        }
        usable
    }

    /// `true` si hay motor de vídeo usable en esta plataforma.
    pub fn available(&self) -> bool {
        let state = self.lock();
        let wayland = is_wayland();
        if wayland {
            state.gsr_bin.is_some()
        } else {
            state.ffmpeg_bin.is_some()
        }
    }

    /// Línea descriptiva del motor y del audio, para el arranque y el JSON.
    pub fn describe(&self) -> Option<String> {
        let state = self.lock();
        describe_from(&state)
    }

    /// Nota de arranque para `environment` del JSON, haya o vídeo o no.
    pub fn startup_note(&self) -> Option<String> {
        let state = self.lock();
        if let Some(reason) = &state.unavailable_reason {
            return Some(format!("vídeo: no disponible — {reason}"));
        }
        let mut note = describe_from(&state).map(|description| format!("vídeo: {description}"))?;
        if let Some(audio_note) = &state.audio_note {
            note.push_str(&format!(" ({audio_note})"));
        }
        Some(note)
    }

    /// Botón o parámetro que decide si esta sesión graba vídeo.
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }
}

impl ScreenRecorder {
    /// Lanza la grabación de vídeo de la sesión. `session` permite al vigilante
    /// parar el vídeo en cuanto la sesión se guarde por cualquier vía.
    pub fn start(self: &Arc<Self>, video_path: PathBuf, offset_ms: u64, base_realtime_ms: u64) {
        if !self.is_enabled() {
            return;
        }
        let mut state = self.lock();
        // Una sesión de este recorder, un vídeo: no relanzar si ya hay algo.
        if state.running.is_some() || state.finished.is_some() {
            return;
        }
        state.base_realtime_ms = base_realtime_ms;
        state.spawn_offset_ms = offset_ms;
        state.first_frame_offset_ms = None;

        match self.launch(&mut state, &video_path) {
            Ok(running) => {
                state.running = Some(running);
                drop(state);
                spawn_watcher(Arc::clone(self));
            }
            Err(reason) => {
                state.finished = Some(VideoInfo {
                    backend: "vídeo".to_owned(),
                    file: video_path.display().to_string(),
                    capture: String::new(),
                    audio: String::new(),
                    status: format!("error: {reason}"),
                    start_offset_ms: offset_ms,
                    first_frame_offset_ms: None,
                    partes: Vec::new(),
                });
            }
        }
    }

    /// Elige motor, construye argumentos y crea el proceso (o procesos: uno
    /// por monitor en Wayland, cada uno con su diálogo del portal).
    fn launch(&self, state: &mut State, video_path: &Path) -> Result<Running, String> {
        #[cfg(target_os = "linux")]
        if crate::diagnostics::DisplayServer::detect() == crate::diagnostics::DisplayServer::Wayland {
            let bin = state
                .gsr_bin
                .clone()
                .ok_or_else(|| "gpu-screen-recorder no está instalado".to_owned())?;
            // Un diálogo del portal por monitor: el token persistente de cada
            // índice hace que a partir de la segunda sesión no se pregunte.
            let monitores = crate::diagnostics::detect_monitor_layout().geometrias;
            let cantidad = monitores.len().max(1);
            let dir = video_path.parent().unwrap_or(Path::new(".")).to_path_buf();
            let mut instancias = Vec::new();
            for indice in 0..cantidad {
                let parte = if cantidad == 1 {
                    video_path.to_owned()
                } else {
                    dir.join(format!("monitor-{}.mp4", indice + 1))
                };
                let ipc_path = std::env::temp_dir().join(format!(
                    "registrador-video-{}-{}.sock",
                    std::process::id(),
                    indice + 1
                ));
                let token = ruta_token(indice + 1);
                // El audio va solo en la primera instancia: las demás lo duplicarían.
                let audio = if indice == 0 { state.audio } else { AudioPlan::None };
                let args = gsr_args(audio, &ipc_path, &parte, token.as_deref());
                let log_path = log_path_for(&parte);
                let child = spawn_gsr(&bin, &args, &log_path)
                    .map_err(|error| format!("no se pudo lanzar gpu-screen-recorder: {error}"))?;
                instancias.push(Instancia {
                    child,
                    ipc_path: Some(ipc_path),
                    stdin: None,
                    ts_path: Some(ts_path_for(&parte)),
                    log_path,
                    video_path: parte,
                });
            }
            return Ok(Running {
                kind: BackendKind::Gsr,
                instancias,
                monitores,
                salida: video_path.to_owned(),
            });
        }

        let bin = state
            .ffmpeg_bin
            .clone()
            .ok_or_else(|| "ffmpeg no está instalado".to_owned())?;
        let os = target_os();
        let bounds = (os == TargetOs::Linux)
            .then(crate::diagnostics::detect_monitor_layout)
            .and_then(|layout| layout.bounds);
        let plan = ffmpeg_inputs(os, state.audio, bounds);
        let args = ffmpeg_args(&plan, video_path);
        let log_path = log_path_for(video_path);
        let mut child = spawn_ffmpeg(&bin, &args, &log_path)
            .map_err(|error| format!("no se pudo lanzar ffmpeg: {error}"))?;
        let stdin = child.stdin.take();
        Ok(Running {
            kind: BackendKind::Ffmpeg,
            instancias: vec![Instancia {
                child,
                ipc_path: None,
                stdin,
                ts_path: None,
                log_path,
                video_path: video_path.to_owned(),
            }],
            monitores: Vec::new(),
            salida: video_path.to_owned(),
        })
    }
}

/// Argumentos de gpu-screen-recorder: portal de Wayland con sesión recordada,
/// audio sistema+micro, sello de tiempo del primer fotograma y token propio del
/// portal (uno por monitor: así cada instancia recuerda cuál le toca).
#[cfg(target_os = "linux")]
fn gsr_args(audio: AudioPlan, ipc: &Path, output: &Path, token: Option<&Path>) -> Vec<String> {
    let mut args = vec![
        "-w".to_owned(),
        "portal".to_owned(),
        "-restore-portal-session".to_owned(),
        "yes".to_owned(),
        "-f".to_owned(),
        FPS.to_string(),
        "-ac".to_owned(),
        "aac".to_owned(),
        "-write-first-frame-ts".to_owned(),
        "yes".to_owned(),
        "-ipc".to_owned(),
        ipc.display().to_string(),
        "-o".to_owned(),
        output.display().to_string(),
    ];
    if let Some(token) = token {
        args.push("-portal-session-token-filepath".to_owned());
        args.push(token.display().to_string());
    }
    if let Some(source) = audio.argument() {
        args.push("-a".to_owned());
        args.push(source.to_owned());
    }
    args
}

/// Ruta persistente del token del portal para la instancia `indice` (1..=n):
/// cada monitor se recuerda entre sesiones y solo se pregunta la primera vez.
#[cfg(target_os = "linux")]
fn ruta_token(indice: usize) -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local").join("state"))
        })?;
    let dir = base.join("registrador-eventos");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join(format!("portal-token-{indice}")))
}

/// Argumentos de ffmpeg para componer las partes de cada monitor en un único
/// vídeo con la disposición real del escritorio: cada parte se escala al
/// tamaño de su monitor y se coloca con `xstack`.
#[cfg(target_os = "linux")]
fn args_componer(
    partes: &[PathBuf],
    monitores: &[crate::diagnostics::Monitor],
    salida: &Path,
) -> Vec<String> {
    let mut args = vec!["-hide_banner".to_owned(), "-loglevel".to_owned(), "warning".to_owned()];
    for parte in partes {
        args.push("-i".to_owned());
        args.push(parte.display().to_string());
    }
    let min_x = monitores.iter().map(|m| m.x).fold(f64::INFINITY, f64::min);
    let min_y = monitores.iter().map(|m| m.y).fold(f64::INFINITY, f64::min);
    let mut filtros = String::new();
    let mut disposicion = String::new();
    for (indice, monitor) in monitores.iter().enumerate() {
        let ancho = monitor.ancho.round().max(1.0) as i64;
        let alto = monitor.alto.round().max(1.0) as i64;
        filtros.push_str(&format!(
            "[{indice}:v]scale={ancho}:{alto},fps={FPS},setsar=1[v{indice}];"
        ));
        if indice > 0 {
            disposicion.push('|');
        }
        disposicion.push_str(&format!(
            "{}_{}",
            (monitor.x - min_x).round() as i64,
            (monitor.y - min_y).round() as i64
        ));
    }
    let entradas: String = (0..monitores.len()).map(|i| format!("[v{i}]")).collect();
    filtros.push_str(&format!(
        "{entradas}xstack=inputs={}:layout={disposicion}:fill=black[compuesto]",
        monitores.len()
    ));
    args.extend([
        "-filter_complex".to_owned(),
        filtros,
        "-map".to_owned(),
        "[compuesto]".to_owned(),
        "-map".to_owned(),
        "0:a?".to_owned(),
    ]);
    args.extend([
        "-c:v".to_owned(),
        "libx264".to_owned(),
        "-preset".to_owned(),
        "veryfast".to_owned(),
        "-crf".to_owned(),
        "23".to_owned(),
        "-pix_fmt".to_owned(),
        "yuv420p".to_owned(),
        "-c:a".to_owned(),
        "aac".to_owned(),
        "-b:a".to_owned(),
        "160k".to_owned(),
        "-y".to_owned(),
        salida.display().to_string(),
    ]);
    args
}

/// Compone las partes de cada monitor en el MP4 final. Re-codifica con libx264
/// (CPU), así que tarda un poco en sesiones largas.
#[cfg(target_os = "linux")]
fn componer_monitores(instancias: &[Instancia], monitores: &[crate::diagnostics::Monitor], salida: &Path) -> Result<(), String> {
    let ffmpeg = locate_binary("ffmpeg", "FFMPEG_BIN")
        .ok_or_else(|| "ffmpeg no está instalado".to_owned())?;
    if monitores.len() != instancias.len() {
        return Err("el número de monitores no coincide con el de capturas".to_owned());
    }
    let partes: Vec<PathBuf> = instancias.iter().map(|i| i.video_path.clone()).collect();
    let log = salida.with_extension("composicion.log");
    let log_archivo = std::fs::File::create(&log).map_err(|error| error.to_string())?;
    let log_err = log_archivo.try_clone().map_err(|error| error.to_string())?;
    let args = args_componer(&partes, monitores, salida);
    let estado = Command::new(&ffmpeg)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_archivo))
        .stderr(Stdio::from(log_err))
        .status()
        .map_err(|error| format!("no se pudo lanzar ffmpeg: {error}"))?;
    if !estado.success() {
        return Err(log_tail(&log));
    }
    Ok(())
}

impl AudioPlan {
    /// Valor del argumento `-a` de gpu-screen-recorder.
    fn argument(self) -> Option<&'static str> {
        match self {
            Self::SystemAndMic => Some("default_output|default_input"),
            Self::System => Some("default_output"),
            Self::Mic => Some("default_input"),
            Self::None => None,
        }
    }
}

/// Entradas ffmpeg ya construidas: vídeo (siempre), audio extra y mapas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FfmpegInputs {
    pub video: Vec<String>,
    /// Entradas de audio extra: se emiten **antes** que la del vídeo para que
    /// el dispositivo de sonido se abra primero (ver `ffmpeg_args`).
    pub audio: Vec<Vec<String>>,
    /// Mapas y filtro (`None` cuando no hay audio o va dentro del vídeo).
    pub mapping: Vec<String>,
}

/// Construye las entradas y mapas según el sistema y el audio disponible.
fn ffmpeg_inputs(os: TargetOs, audio: AudioPlan, bounds: Option<(f64, f64, f64, f64)>) -> FfmpegInputs {
    let fps = FPS.to_string();
    let (video, audio_in_video) = match os {
        TargetOs::Linux => {
            let input = match bounds {
                Some((min_x, min_y, max_x, max_y)) => {
                    let width = (max_x - min_x).round().max(1.0) as i64;
                    let height = (max_y - min_y).round().max(1.0) as i64;
                    let display = std::env::var("DISPLAY").unwrap_or_else(|_| ":0".to_owned());
                    vec![
                        "-f".to_owned(),
                        "x11grab".to_owned(),
                        "-framerate".to_owned(),
                        fps.clone(),
                        "-video_size".to_owned(),
                        format!("{width}x{height}"),
                        "-i".to_owned(),
                        format!("{display}+{min_x:.0},{min_y:.0}"),
                    ]
                }
                None => vec![
                    "-f".to_owned(),
                    "x11grab".to_owned(),
                    "-framerate".to_owned(),
                    fps.clone(),
                    "-i".to_owned(),
                    std::env::var("DISPLAY").unwrap_or_else(|_| ":0".to_owned()),
                ],
            };
            (input, false)
        }
        // «desktop» es la pantalla virtual completa: todos los monitores combinados.
        TargetOs::Windows => (
            vec![
                "-f".to_owned(),
                "gdigrab".to_owned(),
                "-framerate".to_owned(),
                fps.clone(),
                "-i".to_owned(),
                "desktop".to_owned(),
            ],
            false,
        ),
        // avfoundation combina pantalla y micrófono en una sola entrada; el audio
        // del sistema no es capturable en macOS.
        TargetOs::Macos => {
            let audio_index = match audio {
                AudioPlan::None => "none",
                _ => "0",
            };
            (
                vec![
                    "-f".to_owned(),
                    "avfoundation".to_owned(),
                    "-framerate".to_owned(),
                    fps.clone(),
                    "-capture_cursor".to_owned(),
                    "1".to_owned(),
                    "-i".to_owned(),
                    format!("0:{audio_index}"),
                ],
                audio != AudioPlan::None,
            )
        }
    };

    let mut audio_inputs: Vec<Vec<String>> = Vec::new();
    match (os, audio) {
        (TargetOs::Linux, AudioPlan::SystemAndMic) => {
            if let Some(monitor) = pulse_monitor_source() {
                audio_inputs.push(vec!["-f".to_owned(), "pulse".to_owned(), "-i".to_owned(), monitor]);
            }
            if let Some(mic) = pulse_default_source() {
                audio_inputs.push(vec!["-f".to_owned(), "pulse".to_owned(), "-i".to_owned(), mic]);
            }
        }
        (TargetOs::Linux, AudioPlan::System) => {
            if let Some(monitor) = pulse_monitor_source() {
                audio_inputs.push(vec!["-f".to_owned(), "pulse".to_owned(), "-i".to_owned(), monitor]);
            }
        }
        (TargetOs::Linux, AudioPlan::Mic) => {
            if let Some(mic) = pulse_default_source() {
                audio_inputs.push(vec!["-f".to_owned(), "pulse".to_owned(), "-i".to_owned(), mic]);
            }
        }
        (TargetOs::Windows, plan) => {
            let devices = dshow_audio_devices();
            if matches!(plan, AudioPlan::SystemAndMic | AudioPlan::System)
                && let Some(bucle) = dshow_loopback(&devices)
            {
                audio_inputs.push(vec!["-f".to_owned(), "dshow".to_owned(), "-i".to_owned(), format!("audio={bucle}")]);
            }
            if matches!(plan, AudioPlan::SystemAndMic | AudioPlan::Mic)
                && let Some(mic) = dshow_microphone(&devices)
            {
                audio_inputs.push(vec!["-f".to_owned(), "dshow".to_owned(), "-i".to_owned(), format!("audio={mic}")]);
            }
        }
        _ => {}
    }

    ordenar_entradas(audio_inputs, video, audio_in_video)
}

/// Coloca las entradas de audio delante de la del vídeo y calcula los mapas:
/// el índice del vídeo depende de cuántos audios haya.
fn ordenar_entradas(
    audio_inputs: Vec<Vec<String>>,
    video: Vec<String>,
    audio_in_video: bool,
) -> FfmpegInputs {
    let indice_video = audio_inputs.len();
    let mapping = match audio_inputs.len() {
        0 if audio_in_video => vec!["-map".to_owned(), "0:v".to_owned(), "-map".to_owned(), "0:a".to_owned()],
        0 => vec!["-map".to_owned(), "0:v".to_owned()],
        1 => vec![
            "-map".to_owned(),
            format!("{indice_video}:v"),
            "-map".to_owned(),
            "0:a".to_owned(),
        ],
        _ => vec![
            "-filter_complex".to_owned(),
            "[0:a][1:a]amix=inputs=2:normalize=0[aout]".to_owned(),
            "-map".to_owned(),
            format!("{indice_video}:v"),
            "-map".to_owned(),
            "[aout]".to_owned(),
        ],
    };

    FfmpegInputs {
        video,
        audio: audio_inputs,
        mapping,
    }
}

/// Args completos de ffmpeg: entradas + mapas + códecs + salida.
///
/// Las entradas de **audio van primero**: ffmpeg abre las entradas en orden y
/// mientras abre una no lee las demás, así que el dispositivo de sonido (que
/// tarda entre 1 y varios segundos en arrancar, sobre todo DirectShow en
/// Windows) tiene que abrirse antes de empezar a capturar la pantalla. Con el
/// vídeo primero, los primeros segundos se quedaban con un único fotograma
/// congelado y el audio se desincronizaba ese mismo tiempo.
fn ffmpeg_args(inputs: &FfmpegInputs, output: &Path) -> Vec<String> {
    let mut args = vec!["-hide_banner".to_owned(), "-loglevel".to_owned(), "warning".to_owned()];
    for input in &inputs.audio {
        args.extend(input.iter().cloned());
    }
    args.extend(inputs.video.iter().cloned());
    args.extend(inputs.mapping.iter().cloned());
    args.extend([
        "-c:v".to_owned(),
        "libx264".to_owned(),
        "-preset".to_owned(),
        "veryfast".to_owned(),
        "-crf".to_owned(),
        "23".to_owned(),
        "-pix_fmt".to_owned(),
        "yuv420p".to_owned(),
        "-c:a".to_owned(),
        "aac".to_owned(),
        "-b:a".to_owned(),
        "160k".to_owned(),
        "-y".to_owned(),
        output.display().to_string(),
    ]);
    args
}

/// Fuente de monitor de la salida por defecto de PulseAudio/PipeWire: el audio del sistema.
pub(crate) fn pulse_monitor_source() -> Option<String> {
    let sink = run_line("pactl", &["get-default-sink"])?;
    Some(format!("{sink}.monitor"))
}

/// Fuente de entrada por defecto: el micrófono.
pub(crate) fn pulse_default_source() -> Option<String> {
    run_line("pactl", &["get-default-source"])
}

/// Nombres de dispositivos de audio DirectShow (Windows) según ffmpeg.
pub(crate) fn dshow_audio_devices() -> Vec<String> {
    let ffmpeg = locate_binary("ffmpeg", "FFMPEG_BIN");
    let Some(ffmpeg) = ffmpeg else {
        return Vec::new();
    };
    let output = Command::new(ffmpeg)
        .args(["-hide_banner", "-list_devices", "true", "-f", "dshow", "-i", "dummy"])
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    parse_dshow_audio_devices(&String::from_utf8_lossy(&output.stderr))
}

/// Extrae los nombres de los dispositivos de **audio** de `-list_devices`.
///
/// ffmpeg moderno lista todos los dispositivos juntos, cada línea con el
/// prefijo `[in#0 @ 0x…]` delante y el tipo entre paréntesis después:
///
/// ```text
/// [in#0 @ 00000239bf2002c0] "WEB CAM" (video)
/// [in#0 @ 00000239bf2002c0] "Microphone (Razer Barracuda X 2.4)" (audio)
/// ```
///
/// Las versiones antiguas separaban secciones con una cabecera
/// `DirectShow audio devices` y no marcaban el tipo; ahí manda la sección.
fn parse_dshow_audio_devices(stderr: &str) -> Vec<String> {
    let mut in_audio_section = false;
    let mut devices: Vec<String> = Vec::new();
    for line in stderr.lines() {
        let texto = sin_prefijo_ffmpeg(line).trim();
        if texto.contains("DirectShow audio devices") {
            in_audio_section = true;
            continue;
        }
        let Some(resto) = texto.strip_prefix('"') else {
            continue;
        };
        let Some((nombre, tipo)) = resto.split_once('"') else {
            continue;
        };
        let tipo = tipo.trim();
        let es_audio = match tipo {
            "(audio)" => true,
            // Cámaras y filtros que no capturan sonido (OBS Virtual Camera…).
            "(video)" | "(none)" => false,
            // Sin marca (ffmpeg antiguo): solo vale dentro de la sección de audio.
            _ => in_audio_section && tipo.is_empty(),
        };
        if es_audio && !nombre.is_empty() && !devices.iter().any(|visto| visto == nombre) {
            devices.push(nombre.to_owned());
        }
    }
    devices
}

/// Quita el prefijo que ffmpeg pone delante de cada línea: `[in#0 @ 0x…] `.
fn sin_prefijo_ffmpeg(line: &str) -> &str {
    let recortada = line.trim_start();
    let Some(resto) = recortada.strip_prefix('[') else {
        return recortada;
    };
    match resto.split_once("] ") {
        Some((_prefijo, texto)) => texto,
        None => recortada,
    }
}

/// Marcadores (en minúsculas) de un dispositivo que devuelve la salida del
/// PC: «Mezcla estéreo» del driver de sonido o un bucle virtual instalado.
const MARCADORES_BUCLE: [&str; 7] = [
    "virtual-audio-capturer",
    "stereo mix",
    "mezcla estéreo",
    "mezcla stereo",
    "what u hear",
    "cable output",
    "voicemeeter",
];

/// ¿Este dispositivo DirectShow reproduce el audio del sistema?
pub(crate) fn es_bucle_de_audio_pc(nombre: &str) -> bool {
    let minusculas = nombre.to_lowercase();
    MARCADORES_BUCLE.iter().any(|marca| minusculas.contains(marca))
}

/// Dispositivo de bucle (audio del PC) entre los dispositivos DirectShow.
pub(crate) fn dshow_loopback(devices: &[String]) -> Option<String> {
    devices
        .iter()
        .find(|nombre| es_bucle_de_audio_pc(nombre))
        .cloned()
}

/// Micrófono entre los dispositivos DirectShow: el primero que se anuncia como
/// tal y, si ninguno lo hace, el primer dispositivo que no sea un bucle de la
/// salida del PC.
pub(crate) fn dshow_microphone(devices: &[String]) -> Option<String> {
    let se_anuncia_como_micro = |nombre: &str| {
        let minusculas = nombre.to_lowercase();
        minusculas.contains("microphone") || minusculas.contains("micrófono")
    };
    devices
        .iter()
        .find(|nombre| se_anuncia_como_micro(nombre))
        .or_else(|| devices.iter().find(|nombre| !es_bucle_de_audio_pc(nombre)))
        .cloned()
}

/// Qué hacer cuando Windows no expone un bucle de la salida del PC.
pub(crate) const AYUDA_BUCLE_WINDOWS: &str = "activa «Mezcla estéreo» en Sonido → Grabar (clic \
     derecho → Mostrar dispositivos deshabilitados) o instala el filtro virtual-audio-capturer \
     (screen-capture-recorder)";

/// Descubre qué audio se puede grabar en este sistema y por qué, si falta algo.
fn probe_audio() -> (AudioPlan, Option<String>) {
    match target_os() {
        TargetOs::Linux => {
            let sink = run_line("pactl", &["get-default-sink"]).is_some();
            let mic = run_line("pactl", &["get-default-source"]).is_some();
            match (sink, mic) {
                (true, true) => (AudioPlan::SystemAndMic, None),
                (true, false) => (AudioPlan::System, None),
                (false, true) => (AudioPlan::Mic, None),
                (false, false) => (
                    AudioPlan::None,
                    Some("pactl no está disponible: no se grabará audio".to_owned()),
                ),
            }
        }
        TargetOs::Windows => {
            let devices = dshow_audio_devices();
            let bucle = dshow_loopback(&devices);
            let mic = dshow_microphone(&devices);
            match (mic, bucle) {
                (Some(_), Some(_)) => (AudioPlan::SystemAndMic, None),
                (Some(_), None) => (AudioPlan::Mic, Some(AYUDA_BUCLE_WINDOWS.to_owned())),
                (None, Some(_)) => (AudioPlan::System, None),
                (None, None) => (
                    AudioPlan::None,
                    Some("sin dispositivos de audio DirectShow: no se grabará audio".to_owned()),
                ),
            }
        }
        TargetOs::Macos => (
            AudioPlan::Mic,
            Some(
                "macOS no permite capturar el audio del sistema; se graba el micrófono".to_owned(),
            ),
        ),
    }
}

fn run_line(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

/// Busca `program` junto al ejecutable (carpeta raíz y `bin/`, `tools/`, `lib/`),
/// luego en PATH, y por último usa la variable de entorno `env_var` como ruta directa.
/// En Windows prueba también la variante `.exe`.
pub(crate) fn locate_binary(program: &str, env_var: &str) -> Option<PathBuf> {
    // 1) Variable de entorno con ruta explícita.
    if let Some(path) = std::env::var_os(env_var) {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    // 2) Junto al ejecutable: portable (zip desempaquetado).
    let con_exe = format!("{program}.exe");
    for dir in directorios_junto_al_ejecutable() {
        for nombre in [program, con_exe.as_str()] {
            let candidato = dir.join(nombre);
            if candidato.is_file() {
                return Some(candidato);
            }
        }
    }
    // 3) PATH del sistema.
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths).find_map(|dir| {
        let directo = dir.join(program);
        if directo.is_file() {
            return Some(directo);
        }
        let con_extension = dir.join(&con_exe);
        con_extension.is_file().then_some(con_extension)
    })
}

/// Carpetas donde buscar binarios externos cuando el programa se distribuye
/// como paquete portable: el directorio del ejecutable y subcarpetas típicas.
fn directorios_junto_al_ejecutable() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(carpeta) = exe.parent()
    {
        dirs.push(carpeta.to_path_buf());
        for sub in ["bin", "tools", "lib"] {
            dirs.push(carpeta.join(sub));
        }
    }
    dirs
}

/// Primera línea de `program --version` (para anotar el backend en el JSON).
fn probe_version(bin: &Path) -> Option<String> {
    let output = Command::new(bin).arg("--version").output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let first = text.lines().next()?.trim();
    // «ffmpeg version 9.1 ...» → «9.1»; gpu-screen-recorder imprime solo la versión.
    let version = first
        .strip_prefix("ffmpeg version ")
        .unwrap_or(first)
        .split_whitespace()
        .next()?
        .to_owned();
    (!version.is_empty()).then_some(version)
}

/// Lanza ffmpeg con stdin conectado (para pedirle el cierre con «q») y su
/// salida registrada en el log de la sesión.
fn spawn_ffmpeg(bin: &Path, args: &[String], log_path: &Path) -> std::io::Result<Child> {
    let log = std::fs::File::create(log_path)?;
    let log_err = log.try_clone()?;
    Command::new(bin)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err))
        .spawn()
}

/// Lanza gpu-screen-recorder; si este proceso muere, el hijo recibe SIGINT
/// (PR_SET_PDEATHSIG) y guarda el MP4 en vez de quedarse grabando huérfano.
#[cfg(target_os = "linux")]
fn spawn_gsr(bin: &Path, args: &[String], log_path: &Path) -> std::io::Result<Child> {
    use std::os::unix::process::CommandExt;

    let log = std::fs::File::create(log_path)?;
    let log_err = log.try_clone()?;
    // SAFETY: pre_exec corre en el hijo recién creado, antes de exec; prctl
    // solo fija la señal de muerte del padre y no toca memoria ajena.
    unsafe {
        Command::new(bin)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err))
            .pre_exec(|| {
                // prctl solo afecta al hijo recién creado; con SIGINT guarda y sale.
                libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGINT, 0, 0, 0);
                Ok(())
            })
            .spawn()
    }
}

/// Hilo vigilante: cierra el vídeo cuando la sesión termina por cualquier vía
/// (botón, F10, cierre de ventana, señales) o si el motor muere antes de tiempo.
fn spawn_watcher(me: Arc<ScreenRecorder>) {
    std::thread::Builder::new()
        .name("vigilante-video".to_owned())
        .spawn(move || loop {
            std::thread::sleep(WATCH_INTERVAL);
            let exited = {
                let mut state = me.lock();
                let Some(running) = &mut state.running else {
                    return; // stop() ya hizo el trabajo
                };
                running
                    .instancias
                    .first_mut()
                    .map(|instancia| instancia.child.try_wait().ok().flatten().is_some())
                    .unwrap_or(true)
            };
            if exited {
                me.stop(); // clasifica el desenlace desde el MP4 y el log
                return;
            }
            me.read_first_frame_from_ts();
        })
        .expect("no se pudo crear el hilo vigilante del vídeo");
}

impl ScreenRecorder {
    /// Para el vídeo si está activo y espera el cierre limpio. Idempotente.
    pub fn stop(&self) {
        let mut state = self.lock();
        let Some(mut running) = state.running.take() else {
            return;
        };

        let mut errores: Vec<String> = Vec::new();
        for instancia in &mut running.instancias {
            let resultado = match running.kind {
                BackendKind::Ffmpeg => stop_ffmpeg(instancia),
                #[cfg(target_os = "linux")]
                BackendKind::Gsr => stop_gsr(instancia),
            };
            if let Err(error) = resultado {
                errores.push(error);
            }
        }

        let first_frame_offset_ms = running
            .instancias
            .iter()
            .filter_map(|instancia| {
                read_first_frame_offset(&instancia.ts_path, state.base_realtime_ms)
            })
            .min()
            .or(state.first_frame_offset_ms);

        // `partes` solo lleva contenido en Linux (una parte por monitor).
        let (partes, status) = if running.instancias.len() > 1 {
            // Multipantalla: componer las partes en un único MP4 de escritorio.
            #[cfg(target_os = "linux")]
            {
                let partes: Vec<String> = running
                    .instancias
                    .iter()
                    .map(|instancia| instancia.video_path.display().to_string())
                    .collect();
                let status = match componer_monitores(&running.instancias, &running.monitores, &running.salida) {
                    Ok(()) if video_file_is_valid(&running.salida) => "guardado".to_owned(),
                    Ok(()) => format!(
                        "error: la composición no dejó MP4 ({})",
                        errores.first().map(String::as_str).unwrap_or("ffmpeg sin salida")
                    ),
                    Err(error) => format!("error: composición: {error}"),
                };
                (partes, status)
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = &running.monitores;
                (Vec::new(), "error: multipantalla solo en Wayland".to_owned())
            }
        } else if video_file_is_valid(&running.salida) {
            (Vec::new(), "guardado".to_owned())
        } else {
            let message = errores.first().cloned().unwrap_or_default();
            let tail = log_tail(&running.instancias[0].log_path).to_lowercase();
            let status = if message.contains("cancel") || tail.contains("cancel") {
                "cancelado".to_owned()
            } else if !message.is_empty() {
                format!("error: {message}")
            } else if !tail.is_empty() {
                format!("error: {tail}")
            } else {
                "cancelado".to_owned()
            };
            (Vec::new(), status)
        };

        state.finished = Some(VideoInfo {
            backend: describe_backend(&state),
            file: running.salida.display().to_string(),
            capture: capture_label(&state, running.instancias.len()),
            audio: state.audio.label().to_owned(),
            status,
            start_offset_ms: state.spawn_offset_ms,
            first_frame_offset_ms,
            partes,
        });
        state.first_frame_offset_ms = first_frame_offset_ms;
    }

    /// Estado para el JSON: `None` si la sesión no lleva vídeo.
    pub fn info(&self) -> Option<VideoInfo> {
        let state = self.lock();
        if let Some(info) = &state.finished {
            return Some(info.clone());
        }
        let running = state.running.as_ref()?;
        Some(VideoInfo {
            backend: describe_backend(&state),
            file: running.salida.display().to_string(),
            capture: capture_label(&state, running.instancias.len()),
            audio: state.audio.label().to_owned(),
            status: "grabando".to_owned(),
            start_offset_ms: state.spawn_offset_ms,
            first_frame_offset_ms: state.first_frame_offset_ms,
            partes: if running.instancias.len() > 1 {
                running
                    .instancias
                    .iter()
                    .map(|instancia| instancia.video_path.display().to_string())
                    .collect()
            } else {
                Vec::new()
            },
        })
    }

    /// Línea de estado para la interfaz; vacía si no hay vídeo activo.
    pub fn status_text(&self) -> String {
        let state = self.lock();
        if let Some(info) = &state.finished {
            return format!("Vídeo: {}", info.status);
        }
        let Some(running) = &state.running else {
            return String::new();
        };
        // En Wayland el portal muestra un diálogo: hasta que llega el primer
        // fotograma, el usuario está decidiendo qué pantallas compartir.
        if running.kind.is_gsr() && state.first_frame_offset_ms.is_none() {
            return if running.instancias.len() > 1 {
                format!(
                    "Vídeo: esperando permiso (elige una pantalla en cada uno de los {} diálogos, de izquierda a derecha)",
                    running.instancias.len()
                )
            } else {
                "Vídeo: esperando permiso (elige monitor/es en el diálogo de pantalla)".to_owned()
            };
        }
        "Vídeo: grabando".to_owned()
    }

    /// Lee los `.ts` del primer fotograma (gpu-screen-recorder) y se queda con
    /// el más temprano de todas las instancias.
    fn read_first_frame_from_ts(&self) {
        let (ts_paths, base) = {
            let state = self.lock();
            let Some(running) = &state.running else {
                return;
            };
            (
                running
                    .instancias
                    .iter()
                    .filter_map(|instancia| instancia.ts_path.clone())
                    .collect::<Vec<_>>(),
                state.base_realtime_ms,
            )
        };
        let offsets: Vec<u64> = ts_paths
            .iter()
            .filter_map(|ts_path| read_first_frame_offset(&Some(ts_path.clone()), base))
            .collect();
        if let Some(offset) = offsets.into_iter().min() {
            let mut state = self.lock();
            state.first_frame_offset_ms = Some(offset);
        }
    }
}

/// Desenlace de ffmpeg: «q» por stdin, SIGINT/kill como escalada.
fn stop_ffmpeg(instancia: &mut Instancia) -> Result<(), String> {
    if let Some(mut stdin) = instancia.stdin.take() {
        let _ = stdin.write_all(b"q");
        let _ = stdin.flush();
        drop(stdin);
    }
    if !wait_exit(&mut instancia.child, STOP_GRACE) {
        #[cfg(unix)]
        {
            // SAFETY: enviar SIGINT a un pid propio (hijo) es inofensivo si ya salió.
            unsafe { libc::kill(instancia.child.id() as libc::pid_t, libc::SIGINT) };
            if !wait_exit(&mut instancia.child, Duration::from_secs(2)) {
                let _ = instancia.child.kill();
            }
        }
        #[cfg(not(unix))]
        {
            let _ = instancia.child.kill();
        }
        let _ = instancia.child.wait();
    }
    Ok(())
}

/// Desenlace de gpu-screen-recorder: IPC «stop» (responde cuando el MP4 está
/// guardado), SIGINT de reserva y SIGKILL como último recurso.
#[cfg(target_os = "linux")]
fn stop_gsr(instancia: &mut Instancia) -> Result<(), String> {
    let ipc = instancia.ipc_path.clone();
    let ipc_result = ipc.as_deref().map_or_else(
        || Err("sin socket IPC".to_owned()),
        ipc_stop,
    );
    if ipc_result.is_err() {
        // SAFETY: pid hijo propio; si ya salió, la señal no tiene efecto.
        unsafe { libc::kill(instancia.child.id() as libc::pid_t, libc::SIGINT) };
    }
    if !wait_exit(&mut instancia.child, STOP_GRACE) {
        let _ = instancia.child.kill();
        let _ = instancia.child.wait();
    }
    ipc_result
}

/// Ordena «stop» por el socket IPC de gpu-screen-recorder y espera la respuesta.
#[cfg(target_os = "linux")]
fn ipc_stop(socket_path: &Path) -> Result<(), String> {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixStream;

    let mut stream = UnixStream::connect(socket_path)
        .map_err(|error| format!("ipc: {error}"))?;
    stream
        .set_read_timeout(Some(STOP_GRACE))
        .map_err(|error| format!("ipc: {error}"))?;
    stream
        .write_all(b"{\"id\":1,\"name\":\"stop\"}\n")
        .map_err(|error| format!("ipc: {error}"))?;

    let mut line = String::new();
    BufReader::new(stream)
        .read_line(&mut line)
        .map_err(|error| format!("ipc: {error}"))?;
    let reply: serde_json::Value =
        serde_json::from_str(line.trim()).map_err(|error| format!("ipc: respuesta inválida: {error}"))?;
    if reply["result"] == "ok" {
        return Ok(());
    }
    Err(format!(
        "ipc: {}",
        reply["data"].as_str().unwrap_or("error sin detalle")
    ))
}

/// `true` cuando el hijo terminó dentro del plazo.
fn wait_exit(child: &mut Child, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {}
            Err(_) => return true,
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// El MP4 existe y pesa algo: la grabación dejó resultado utilizable.
fn video_file_is_valid(video_path: &Path) -> bool {
    std::fs::metadata(video_path).is_ok_and(|metadata| metadata.len() > 0)
}

/// Segunda línea del `.ts`: «monotónico<TAB>realtime» en microsegundos.
fn read_first_frame_offset(ts_path: &Option<PathBuf>, base_realtime_ms: u64) -> Option<u64> {
    let ts_path = ts_path.as_ref()?;
    let text = std::fs::read_to_string(ts_path).ok()?;
    let data_line = text.lines().nth(1)?;
    let realtime_us: u128 = data_line.split_whitespace().nth(1)?.parse().ok()?;
    let offset_ms = (realtime_us / 1000).min(u128::from(u64::MAX)) as u64;
    Some(offset_ms.saturating_sub(base_realtime_ms))
}

/// Último tramo del log del motor, para diagnosticar fallos.
fn log_tail(log_path: &Path) -> String {
    use std::io::{Read, Seek, SeekFrom};

    let Ok(mut file) = std::fs::File::open(log_path) else {
        return String::new();
    };
    let length = file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
    let start = length.saturating_sub(LOG_TAIL_BYTES);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buffer = Vec::new();
    if file.read_to_end(&mut buffer).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&buffer)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Línea descriptiva a partir de un estado ya bloqueado. Libre para poder
/// llamarla desde métodos que ya sostienen el mutex (un `self.lock()` anidado
/// en `Mutex` estándar se bloquea a sí mismo).
fn describe_from(state: &State) -> Option<String> {
    let wayland = is_wayland();
    let backend = if wayland {
        state.gsr_version.as_ref().map(|version| format!("gpu-screen-recorder {version}"))
    } else {
        state.ffmpeg_version.as_ref().map(|version| format!("ffmpeg {version}"))
    }?;
    Some(format!("{backend} · audio: {}", state.audio.label()))
}

fn describe_backend(state: &State) -> String {
    if let Some(version) = &state.gsr_version {
        return format!("gpu-screen-recorder {version}");
    }
    if let Some(version) = &state.ffmpeg_version {
        return format!("ffmpeg {version}");
    }
    "vídeo".to_owned()
}

fn capture_label(state: &State, cantidad: usize) -> String {
    if state.gsr_bin.is_some() && is_wayland() {
        return if cantidad > 1 {
            format!("portal ({cantidad} monitores)")
        } else {
            "portal".to_owned()
        };
    }
    match target_os() {
        TargetOs::Linux => "x11grab".to_owned(),
        TargetOs::Windows => "gdigrab".to_owned(),
        TargetOs::Macos => "avfoundation".to_owned(),
    }
}

fn ts_path_for(video_path: &Path) -> PathBuf {
    let mut name = video_path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    name.push(".ts");
    video_path.with_file_name(name)
}

fn log_path_for(video_path: &Path) -> PathBuf {
    let mut name = video_path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    name.push(".log");
    video_path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    #[test]
    fn ffmpeg_en_windows_usa_gdigrab_de_todo_el_escritorio() {
        let inputs = ffmpeg_inputs(TargetOs::Windows, AudioPlan::None, None);
        assert!(inputs.video.contains(&"desktop".to_owned()));
        assert!(inputs.video.windows(2).any(|pair| pair[0] == "-f" && pair[1] == "gdigrab"));
        assert_eq!(inputs.mapping, strings(&["-map", "0:v"]));
    }

    #[test]
    fn ffmpeg_en_linux_delimita_el_area_union_de_los_monitores() {
        let inputs = ffmpeg_inputs(TargetOs::Linux, AudioPlan::None, Some((0.0, 0.0, 5120.0, 1440.0)));
        assert!(inputs.video.contains(&"5120x1440".to_owned()));
        let index = inputs.video.iter().position(|arg| arg == "-i").unwrap();
        assert!(inputs.video[index + 1].starts_with(":0+0,0"));
    }

    #[test]
    fn ffmpeg_en_macos_incluye_el_micro_en_la_entrada_avfoundation() {
        let with_mic = ffmpeg_inputs(TargetOs::Macos, AudioPlan::Mic, None);
        assert!(with_mic.video.contains(&"0:0".to_owned()));
        assert!(with_mic.mapping.contains(&"0:a".to_owned()));

        let sin_micro = ffmpeg_inputs(TargetOs::Macos, AudioPlan::None, None);
        assert!(sin_micro.video.contains(&"0:none".to_owned()));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn dos_fuentes_de_audio_se_mezclan_con_amix() {
        let inputs = ffmpeg_inputs(TargetOs::Linux, AudioPlan::SystemAndMic, None);
        assert_eq!(inputs.audio.len(), 2);
        assert!(inputs.mapping.contains(&"[1:a][2:a]amix=inputs=2:normalize=0[aout]".to_owned()));
    }

    #[test]
    fn los_args_de_ffmpeg_terminan_en_los_codecs_y_la_salida() {
        let inputs = ffmpeg_inputs(TargetOs::Windows, AudioPlan::None, None);
        let args = ffmpeg_args(&inputs, Path::new("/tmp/v.mp4"));
        assert_eq!(args.last().unwrap(), "/tmp/v.mp4");
        assert!(args.contains(&"libx264".to_owned()));
        assert!(args.contains(&"aac".to_owned()));
        assert!(args.contains(&"yuv420p".to_owned()));
    }

    #[test]
    fn las_entradas_de_audio_se_abren_antes_que_la_pantalla() {
        // ffmpeg abre las entradas en orden y no lee mientras abre: si el vídeo
        // va primero, el arranque del dispositivo de sonido congela los
        // primeros segundos de imagen y desincroniza el audio.
        let video = || {
            vec![
                "-f".to_owned(),
                "gdigrab".to_owned(),
                "-i".to_owned(),
                "desktop".to_owned(),
            ]
        };
        let audio = |nombre: &str| vec!["-f".to_owned(), "dshow".to_owned(), "-i".to_owned(), nombre.to_owned()];

        let uno = ordenar_entradas(vec![audio("audio=Mic")], video(), false);
        let args = ffmpeg_args(&uno, Path::new("/tmp/v.mp4"));
        let pos_audio = args.iter().position(|arg| arg == "audio=Mic").unwrap();
        let pos_video = args.iter().position(|arg| arg == "desktop").unwrap();
        assert!(pos_audio < pos_video, "args: {args:?}");
        assert_eq!(uno.mapping, strings(&["-map", "1:v", "-map", "0:a"]));

        // Con dos audios se mezclan y el vídeo pasa a ser la entrada 2.
        let dos = ordenar_entradas(
            vec![audio("audio=Mic"), audio("audio=virtual-audio-capturer")],
            video(),
            false,
        );
        assert_eq!(
            dos.mapping,
            strings(&[
                "-filter_complex",
                "[0:a][1:a]amix=inputs=2:normalize=0[aout]",
                "-map",
                "2:v",
                "-map",
                "[aout]",
            ])
        );

        // macOS: el audio viaja dentro de la única entrada (avfoundation).
        let mac = ordenar_entradas(Vec::new(), video(), true);
        assert_eq!(mac.mapping, strings(&["-map", "0:v", "-map", "0:a"]));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn gsr_recibe_portal_sesion_recordada_y_sello_de_tiempo() {
        let args = gsr_args(
            AudioPlan::SystemAndMic,
            Path::new("/tmp/registro.sock"),
            Path::new("/tmp/v.mp4"),
            Some(Path::new("/estado/portal-token-1")),
        );
        let find = |name: &str| args.iter().position(|arg| arg == name).map(|index| args[index + 1].clone());
        assert_eq!(find("-w").as_deref(), Some("portal"));
        assert_eq!(find("-restore-portal-session").as_deref(), Some("yes"));
        assert_eq!(find("-write-first-frame-ts").as_deref(), Some("yes"));
        assert_eq!(find("-ipc").as_deref(), Some("/tmp/registro.sock"));
        assert_eq!(find("-a").as_deref(), Some("default_output|default_input"));
        assert_eq!(
            find("-portal-session-token-filepath").as_deref(),
            Some("/estado/portal-token-1")
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn composicion_coloca_cada_monitor_en_su_posicion() {
        use crate::diagnostics::Monitor;
        let monitores = vec![
            Monitor { nombre: "DP-1".into(), x: 0.0, y: 0.0, ancho: 2560.0, alto: 1440.0 },
            Monitor { nombre: "DP-2".into(), x: 2560.0, y: 0.0, ancho: 2560.0, alto: 1440.0 },
        ];
        let partes = vec![PathBuf::from("/s/monitor-1.mp4"), PathBuf::from("/s/monitor-2.mp4")];
        let args = args_componer(&partes, &monitores, Path::new("/s/session_events.mp4"));
        let filtro = args
            .iter()
            .position(|arg| arg == "-filter_complex")
            .map(|indice| args[indice + 1].clone())
            .unwrap();
        assert!(filtro.contains("scale=2560:1440"), "filtro: {filtro}");
        assert!(filtro.contains("xstack=inputs=2:layout=0_0|2560_0"), "filtro: {filtro}");
        assert!(filtro.ends_with("[compuesto]"), "filtro: {filtro}");
        assert_eq!(
            args.iter().filter(|arg| arg.as_str() == "-i").count(),
            2
        );
        assert_eq!(args.last().unwrap(), "/s/session_events.mp4");
        assert!(args.contains(&"0:a?".to_owned()));
    }

    #[test]
    fn el_ts_del_primer_fotograma_se_parsea_y_se_convierte_en_offset() {
        let path = std::env::temp_dir().join("registrador-primer-frame.ts");
        std::fs::write(&path, "monotonic_microsec\trealtime_microsec\n1000\t1700000000500000\n").unwrap();
        // Sesión iniciada en 1700000000000 ms → primer fotograma a +500 ms.
        assert_eq!(read_first_frame_offset(&Some(path), 1_700_000_000_000), Some(500));
        assert_eq!(read_first_frame_offset(&None, 0), None);
    }

    #[test]
    fn nota_de_arranque_con_backend_no_se_auto_bloquea() {
        // Antes de la corrección, startup_note() sostenía el mutex y llamaba a
        // describe(), que intentaba tomarlo de nuevo: bloqueo mutuo de un hilo
        // (enmascarado hasta que había un motor de vídeo instalado).
        let recorder = ScreenRecorder::new();
        {
            let mut state = recorder.lock();
            state.gsr_version = Some("6.2.1".to_owned());
            state.ffmpeg_version = Some("9.1".to_owned());
            state.audio = AudioPlan::SystemAndMic;
            state.unavailable_reason = None;
            state.audio_note = None;
        }
        let note = recorder.startup_note().unwrap();
        assert!(note.starts_with("vídeo: "), "nota inesperada: {note}");
        assert!(note.contains("audio: sistema+micro"), "nota: {note}");

        recorder.lock().unavailable_reason = Some("prueba".to_owned());
        assert_eq!(recorder.startup_note().as_deref(), Some("vídeo: no disponible — prueba"));
    }

    #[test]
    fn los_dispositivos_dshow_se_extraen_de_su_seccion() {
        // Formato de ffmpeg antiguo: secciones y sin marca de tipo.
        let sample = "\
DirectShow video devices (some may be both video and audio devices)\n\
\"Integrated Camera\"\n\
DirectShow audio devices (some may be both video and audio devices)\n\
\"Microphone (Realtek Audio)\"\n\
\"virtual-audio-capturer\"\n";
        let devices = parse_dshow_audio_devices(sample);
        assert_eq!(devices, ["Microphone (Realtek Audio)", "virtual-audio-capturer"]);
    }

    #[test]
    fn los_dispositivos_dshow_con_prefijo_y_tipo_se_filtran_por_audio() {
        // Formato real de ffmpeg 7+ (así se ve en Windows 11 con ffmpeg 9.1).
        let sample = "\
[in#0 @ 00000239bf2002c0] \"WEB CAM\" (video)\r\n\
[in#0 @ 00000239bf2002c0]   Alternative name \"@device_pnp_\\\\?\\usb#vid_1c3f&pid_2002\"\r\n\
[in#0 @ 00000239bf2002c0] \"OBS Virtual Camera\" (none)\r\n\
[in#0 @ 00000239bf2002c0] \"Microphone (Razer Barracuda X 2.4)\" (audio)\r\n\
[in#0 @ 00000239bf2002c0] \"Mezcla estéreo (Realtek Audio)\" (audio)\r\n";
        let devices = parse_dshow_audio_devices(sample);
        assert_eq!(
            devices,
            ["Microphone (Razer Barracuda X 2.4)", "Mezcla estéreo (Realtek Audio)"]
        );
        assert_eq!(
            dshow_microphone(&devices).as_deref(),
            Some("Microphone (Razer Barracuda X 2.4)")
        );
        assert_eq!(
            dshow_loopback(&devices).as_deref(),
            Some("Mezcla estéreo (Realtek Audio)")
        );
    }

    #[test]
    fn el_bucle_del_pc_se_reconoce_por_su_nombre() {
        for nombre in [
            "virtual-audio-capturer",
            "Stereo Mix (Realtek(R) Audio)",
            "Mezcla estéreo (Realtek(R) Audio)",
            "CABLE Output (VB-Audio Virtual Cable)",
            "VoiceMeeter Output (VB-Audio VoiceMeeter VAIO)",
        ] {
            assert!(es_bucle_de_audio_pc(nombre), "debería ser bucle: {nombre}");
        }
        for nombre in [
            "Microphone (Razer Barracuda X 2.4)",
            "Micrófono (Realtek(R) Audio)",
            "WEB CAM",
        ] {
            assert!(!es_bucle_de_audio_pc(nombre), "no es bucle: {nombre}");
        }
        // Sin micrófono anunciado, el primer dispositivo que no sea bucle vale.
        let devices = [
            "virtual-audio-capturer".to_owned(),
            "Line In (Realtek Audio)".to_owned(),
        ];
        assert_eq!(
            dshow_microphone(&devices).as_deref(),
            Some("Line In (Realtek Audio)")
        );
        assert_eq!(
            dshow_microphone(&["virtual-audio-capturer".to_owned()]),
            None
        );
    }
}
