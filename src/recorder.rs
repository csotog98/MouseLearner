//! Orquestación de la sesión: reloj monotónico común, máquina de estados de clic/arrastre,
//! parada por tecla o señal y guardado final en `session_events.json`.

#[cfg(not(target_os = "linux"))]
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::model::{
    DRAG_THRESHOLD_PX, Gesture, Modifiers, MouseButton, RecordedEvent, SCHEMA_VERSION, SessionLog,
    millis, round2,
};

/// Frecuencia máxima con la que se muestrea el recorrido del ratón (~60 Hz).
const MOVE_SAMPLE_INTERVAL: Duration = Duration::from_millis(16);
/// Desplazamiento mínimo para guardar un punto nuevo del recorrido.
const MOVE_MIN_STEP_PX: f64 = 4.0;
/// Con el puntero parado se guarda un punto de referencia cada este tiempo, para
/// que la quietud (un «quieto») tenga marcas temporales en el JSON.
const MOVE_STILL_INTERVAL: Duration = Duration::from_millis(250);
#[cfg(not(target_os = "linux"))]
const SESSION_FILE: &str = "session_events.json";

#[derive(Default)]
struct State {
    events: Vec<RecordedEvent>,
    modifiers: Modifiers,
    drags: std::collections::HashMap<MouseButton, ActiveDrag>,
    last_position: Option<(f64, f64)>,
    last_move_sample: Option<Instant>,
    /// Último punto muestreado, para el filtro por distancia.
    last_sampled_position: Option<(f64, f64)>,
}

struct ActiveDrag {
    start_x: f64,
    start_y: f64,
    max_distance_px: f64,
    started_at: Instant,
}

/// Cero del reloj de la sesión: instante monotónico (duraciones) y su
/// equivalente en Unix ms (JSON y sincronía del vídeo).
struct Inicio {
    instante: Instant,
    unix_ms: u64,
}

impl Inicio {
    fn nuevo() -> Self {
        Self {
            instante: Instant::now(),
            unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |transcurrido| transcurrido.as_millis() as u64),
        }
    }
}

pub struct Recorder {
    /// Cero del reloj de la sesión: se re-fija al pulsar «Iniciar grabación»
    /// (`marcar_inicio`), no al crear el `Recorder`.
    inicio: Mutex<Inicio>,
    output_path: PathBuf,
    capture_backend: &'static str,
    /// Área unión de los monitores detectados: (min_x, min_y, max_x, max_y).
    bounds: Option<(f64, f64, f64, f64)>,
    environment: Mutex<Vec<String>>,
    state: Mutex<State>,
    finished: AtomicBool,
    /// Grabación de pantalla (MP4) sincronizada con esta sesión.
    video: Arc<crate::video::ScreenRecorder>,
    /// Transcripción del micro con marcas de tiempo (whisper.cpp).
    transcripcion: Arc<crate::transcripcion::Transcriptor>,
}

/// Carpeta de una sesión de grabación: `output/<n>` bajo `base`, con `n` =
/// mayor número ya presente + 1 (una grabación, una carpeta; el número nunca
/// se reutiliza y las entradas no numéricas de `output/` se ignoran). La
/// carpeta de sesión queda creada; si no se puede crear, devuelve `base`
/// para no perder la sesión por un problema de permisos.
pub fn allocate_session_dir(base: &Path) -> PathBuf {
    let output_root = base.join("output");
    if std::fs::create_dir_all(&output_root).is_err() {
        return base.to_path_buf();
    }
    let mut next: u64 = 1;
    for entry in std::fs::read_dir(&output_root).into_iter().flatten().flatten() {
        if let Ok(numero) = entry.file_name().to_string_lossy().parse::<u64>() {
            next = next.max(numero + 1);
        }
    }
    // create_dir es atómico: si otra instancia tomara el número, se avanza.
    loop {
        let dir = output_root.join(next.to_string());
        match std::fs::create_dir(&dir) {
            Ok(()) => return dir,
            Err(_) if next < u64::MAX => next += 1,
            Err(_) => return output_root,
        }
    }
}

impl Recorder {
    pub fn new(capture_backend: &'static str, environment: Vec<String>) -> Self {
        #[cfg(target_os = "linux")]
        let output_path = crate::linux_files::output_path();
        #[cfg(not(target_os = "linux"))]
        let output_path = {
            let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            allocate_session_dir(&base).join(SESSION_FILE)
        };
        Self::with_output_path(capture_backend, environment, output_path)
    }

    /// Igual que `new` pero con ruta de salida explícita (útil en pruebas).
    pub fn with_output_path(
        capture_backend: &'static str,
        environment: Vec<String>,
        output_path: PathBuf,
    ) -> Self {
        Self {
            inicio: Mutex::new(Inicio::nuevo()),
            output_path,
            capture_backend,
            bounds: None,
            environment: Mutex::new(environment),
            state: Mutex::new(State::default()),
            finished: AtomicBool::new(false),
            video: Arc::new(crate::video::ScreenRecorder::new()),
            transcripcion: Arc::new(crate::transcripcion::Transcriptor::new()),
        }
    }

    pub fn output_path(&self) -> &Path {
        &self.output_path
    }

    /// Grabador de pantalla: sondeo, estado y ajuste desde la interfaz.
    pub fn video(&self) -> &Arc<crate::video::ScreenRecorder> {
        &self.video
    }

    /// Transcriptor del micro: sondeo, estado y ajuste desde la interfaz.
    pub fn transcripcion(&self) -> &Arc<crate::transcripcion::Transcriptor> {
        &self.transcripcion
    }

    /// Lanza las capturas de audio de la sesión: micro (WAV, para transcribir)
    /// y audio del PC (MP3), si la plataforma lo permite.
    pub fn start_audio(&self) {
        let wav = self.output_path.with_file_name("audio-micro.wav");
        let mp3 = self.output_path.with_file_name("audio-pc.mp3");
        self.transcripcion.start(&wav, &mp3, self.elapsed_ms());
    }

    /// Transcribe el WAV del micro si toca; idempotente (CLI y GUI la llaman
    /// desde sus hilos).
    pub fn transcribir_pendiente(&self) {
        self.transcripcion.transcribir(&self.output_path);
    }

    /// Lanza el vídeo (si está activado y hay motor) junto a esta sesión.
    pub fn start_video(self: &Arc<Self>) {
        let video_path = self.output_path.with_extension("mp4");
        self.video
            .start(video_path, self.elapsed_ms(), self.inicio_unix_ms());
    }

    pub fn add_note(&self, note: String) {
        self.lock_environment().push(note);
    }

    pub fn capture_backend(&self) -> &'static str {
        self.capture_backend
    }

    /// Cuenta de eventos actual; barata de refrescar desde una interfaz.
    pub fn event_count(&self) -> usize {
        self.lock_state().events.len()
    }

    /// Milisegundos transcurridos desde el arranque de la sesión.
    pub fn elapsed_ms(&self) -> u64 {
        millis(self.lock_inicio().instante.elapsed())
    }

    /// `started_at_unix_ms` de la sesión (Unix ms del arranque de la grabación).
    pub fn inicio_unix_ms(&self) -> u64 {
        self.lock_inicio().unix_ms
    }

    fn lock_inicio(&self) -> MutexGuard<'_, Inicio> {
        self.inicio
            .lock()
            .unwrap_or_else(|envenenado| envenenado.into_inner())
    }

    /// Fija el cero del reloj: el timer, los tiempos de los eventos, el vídeo y
    /// la transcripción empiezan aquí (al pulsar «Iniciar grabación»), aunque
    /// el `Recorder` llevara creado un rato.
    pub fn marcar_inicio(&self) {
        *self.lock_inicio() = Inicio::nuevo();
    }

    /// Últimos `n` eventos en orden cronológico, para mostrarlos en vivo.
    pub fn recent_events(&self, n: usize) -> Vec<RecordedEvent> {
        let state = self.lock_state();
        let start = state.events.len().saturating_sub(n);
        state.events[start..].to_vec()
    }

    /// Modificadores + posición para un backend que no usa `rdev` (libinput).
    pub fn lock_key_state(&self) -> KeyStateGuard<'_> {
        KeyStateGuard {
            state: self.lock_state(),
        }
    }

    pub fn last_position(&self) -> (f64, f64) {
        self.lock_state().last_position.unwrap_or((0.0, 0.0))
    }

    /// Fija el área unión de los monitores para acotar las coordenadas acumuladas.
    /// Se llama antes de compartir el `Recorder` con los hilos de captura.
    pub fn set_bounds(&mut self, bounds: Option<(f64, f64, f64, f64)>) {
        self.bounds = bounds;
    }

    /// Acota una posición al área unión de los monitores detectados, si se conoce.
    fn clamp_position(&self, x: f64, y: f64) -> (f64, f64) {
        match self.bounds {
            Some((min_x, min_y, max_x, max_y)) => {
                (x.clamp(min_x, max_x), y.clamp(min_y, max_y))
            }
            None => (x, y),
        }
    }

    pub fn set_last_position(&self, x: f64, y: f64) {
        let (x, y) = self.clamp_position(x, y);
        self.lock_state().last_position = Some((x, y));
    }

    /// Sin coordenadas absolutas, el puntero se reconstruye sumando los deltas de libinput.
    pub fn relative_position(&self, delta: (f64, f64)) -> (f64, f64) {
        let mut state = self.lock_state();
        let (x, y) = match state.last_position {
            Some((x, y)) => (x + delta.0, y + delta.1),
            None => delta,
        };
        let (x, y) = self.clamp_position(x, y);
        state.last_position = Some((x, y));
        (x, y)
    }

    fn lock_state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lock_environment(&self) -> MutexGuard<'_, Vec<String>> {
        self.environment
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn now(&self) -> Instant {
        Instant::now()
    }

    pub fn timestamp_ms(&self, now: Instant) -> u64 {
        millis(now.saturating_duration_since(self.lock_inicio().instante))
    }

    #[cfg(any(target_os = "macos", test))]
    pub fn is_dragging(&self) -> bool {
        !self.lock_state().drags.is_empty()
    }

    pub fn on_mouse_move(&self, x: f64, y: f64, now: Instant) {
        let (x, y) = self.clamp_position(x, y);
        let mut state = self.lock_state();
        // Ojo: no comparar con `last_position`, porque `relative_position` ya lo
        // dejó actualizado y en Wayland (libinput) eso descartaba todos los
        // puntos. El filtro real es el de distancia e intervalo, más abajo.
        state.last_position = Some((x, y));

        for drag in state.drags.values_mut() {
            let distance = (x - drag.start_x).hypot(y - drag.start_y);
            drag.max_distance_px = drag.max_distance_px.max(distance);
        }

        // El recorrido se muestrea siempre, con o sin botón pulsado: los gestos
        // del ratón (círculo, zigzag, quieto) se reconocen después en `gestos.rs`.
        // El filtro por distancia evita llenar el archivo de puntos redundantes y
        // el punto de quietud deja marcas temporales cuando el puntero se para.
        if state
            .last_move_sample
            .is_some_and(|last| now.saturating_duration_since(last) < MOVE_SAMPLE_INTERVAL)
        {
            return;
        }
        let avanzado = state
            .last_sampled_position
            .is_some_and(|(previo_x, previo_y)| (x - previo_x).hypot(y - previo_y) >= MOVE_MIN_STEP_PX);
        let referencia_vencida = state
            .last_move_sample
            .is_none_or(|last| now.saturating_duration_since(last) >= MOVE_STILL_INTERVAL);
        if !avanzado && !referencia_vencida {
            return;
        }

        state.events.push(RecordedEvent::MouseMove {
            timestamp_ms: self.timestamp_ms(now),
            x: round2(x),
            y: round2(y),
        });
        state.last_move_sample = Some(now);
        state.last_sampled_position = Some((x, y));
    }

    pub fn on_button(&self, button: MouseButton, pressed: bool, x: f64, y: f64, now: Instant) {
        let (x, y) = self.clamp_position(x, y);
        let timestamp_ms = self.timestamp_ms(now);
        let mut state = self.lock_state();
        state.last_position = Some((x, y));

        if pressed {
            state.events.push(RecordedEvent::MouseDown {
                timestamp_ms,
                x: round2(x),
                y: round2(y),
                button,
            });
            state.drags.entry(button).or_insert_with(|| ActiveDrag {
                start_x: x,
                start_y: y,
                max_distance_px: 0.0,
                started_at: now,
            });
            state.last_move_sample = None;
            return;
        }

        let drag_summary = state.drags.remove(&button).and_then(|drag| {
            let distance = drag
                .max_distance_px
                .max((x - drag.start_x).hypot(y - drag.start_y));
            (distance > DRAG_THRESHOLD_PX).then_some((drag, distance))
        });
        let gesture = if drag_summary.is_some() {
            Gesture::Drag
        } else {
            Gesture::Click
        };

        state.events.push(RecordedEvent::MouseUp {
            timestamp_ms,
            x: round2(x),
            y: round2(y),
            button,
            gesture,
        });

        if let Some((drag, distance)) = drag_summary {
            state.events.push(RecordedEvent::Drag {
                timestamp_ms,
                button,
                start_x: round2(drag.start_x),
                start_y: round2(drag.start_y),
                end_x: round2(x),
                end_y: round2(y),
                distance_px: round2(distance),
                duration_ms: millis(now.saturating_duration_since(drag.started_at)),
            });
        }

        if state.drags.is_empty() {
            state.last_move_sample = None;
        }
    }

    /// `key` ya es la etiqueta estable y `modifiers` los modificadores activos.
    pub fn on_non_modifier_key(&self, key: String, modifiers: Vec<&'static str>, now: Instant) {
        let timestamp_ms = self.timestamp_ms(now);
        self.lock_state().events.push(RecordedEvent::KeyPress {
            timestamp_ms,
            key,
            modifiers,
        });
    }

    pub fn on_wheel(&self, delta_x: i64, delta_y: i64, now: Instant) {
        if delta_x == 0 && delta_y == 0 {
            return;
        }
        let timestamp_ms = self.timestamp_ms(now);
        self.lock_state().events.push(RecordedEvent::Wheel {
            timestamp_ms,
            delta_x,
            delta_y,
        });
    }

    pub fn snapshot(&self) -> SessionLog {
        let state = self.lock_state();
        SessionLog {
            version: SCHEMA_VERSION,
            started_at_unix_ms: self.inicio_unix_ms(),
            duration_ms: self.elapsed_ms(),
            capture_backend: self.capture_backend,
            environment: self.lock_environment().clone(),
            video: None,
            transcripcion: None,
            audio_pc: None,
            events: state.events.clone(),
        }
    }

    /// Guarda el JSON sin terminar el proceso. Es idempotente: una segunda
    /// llamada devuelve error porque la sesión ya se volcó.
    pub fn save(&self, reason: &str) -> Result<SaveOutcome, String> {
        if self.finished.swap(true, Ordering::SeqCst) {
            return Err("la sesión ya se había guardado".to_owned());
        }
        self.write_snapshot(reason)
    }

    /// Cierto cuando la sesión ya se volcó (`save` o `finish`).
    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }

    fn write_snapshot(&self, reason: &str) -> Result<SaveOutcome, String> {
        // El vídeo se para antes de serializar: así el JSON describe el
        // desenlace real del MP4 y `duration_ms` no incluye la espera del cierre.
        let mut log = self.snapshot();
        self.video.stop();
        log.video = self.video.info();
        // El micro también: el WAV debe quedar cerrado antes de transcribir.
        self.transcripcion.parar();
        log.transcripcion = self.transcripcion.info();
        log.audio_pc = self.transcripcion.audio_pc();
        let event_count = log.events.len();
        let mut json = serde_json::to_vec_pretty(&log)
            .map_err(|error| format!("no se pudo serializar la sesión: {error}"))?;
        json.push(b'\n');

        #[cfg(target_os = "linux")]
        let write_result = crate::linux_files::write_owned_by_user(&self.output_path, &json);
        #[cfg(not(target_os = "linux"))]
        let write_result = fs::write(&self.output_path, &json);

        write_result
            .map_err(|error| format!("no se pudo escribir {}: {error}", self.output_path.display()))?;

        // Gestos reconocidos (círculo, recuadro, zigzag, quieto, clic…): un
        // fichero aparte, derivado, que se puede recalcular con `--analizar`.
        let offset_video_ms = log.video.as_ref().map_or(0, |video| {
            video
                .first_frame_offset_ms
                .unwrap_or(video.start_offset_ms)
        });
        if let Err(error) = crate::gestos::escribir(
            &self.output_path,
            &log.events,
            log.duration_ms,
            offset_video_ms,
        ) {
            eprintln!("Aviso: no se pudieron detectar gestos: {error}");
        }

        println!(
            "\nCaptura detenida ({reason}). {event_count} eventos guardados en {}",
            self.output_path.display()
        );
        if event_count == 0 {
            println!("No se detectó ninguna entrada. Revisa \"environment\" en el JSON.");
        }
        let _ = io::stdout().flush();
        Ok(SaveOutcome {
            event_count,
            path: self.output_path.clone(),
        })
    }

    /// Detiene la sesión: guarda el JSON y termina el proceso. Solo lo llaman
    /// el modo terminal (F10 en X11, Ctrl+C); el modo gráfico usa `save` más
    /// `StopSignal` para cerrar la ventana por la vía normal y no saltarse el
    /// desmontaje del contexto gráfico (que hacía saltar a DrKonqi).
    pub fn finish(&self, reason: &str) -> ! {
        if self.finished.swap(true, Ordering::SeqCst) {
            loop {
                std::thread::park();
            }
        }
        if let Err(error) = self.write_snapshot(reason) {
            eprintln!("{error}");
            process::exit(1);
        }
        // La transcripción corre antes de salir: en la terminal se ve el avance.
        self.transcribir_pendiente();
        process::exit(0);
    }
}

/// Resumen de una sesión guardada sin terminar el proceso.
pub struct SaveOutcome {
    pub event_count: usize,
    pub path: PathBuf,
}

/// Señal compartida para pedir la parada de los hilos de captura sin matar el
/// proceso: los backends la comprueban en su bucle y la interfaz la sondea.
#[derive(Default)]
pub struct StopSignal {
    stop: AtomicBool,
}

impl StopSignal {
    pub fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// Guarda la sesión y marca la parada: lo usan los backends al detectar F10.
    /// Así el cierre lo hace la interfaz por la vía normal, no `process::exit`.
    pub fn request_stop(&self, recorder: &Recorder, reason: &str) {
        if let Err(error) = recorder.save(reason) {
            eprintln!("{error}");
        }
        self.stop();
    }
}

pub struct KeyStateGuard<'a> {
    state: MutexGuard<'a, State>,
}

impl KeyStateGuard<'_> {
    pub fn modifiers(&self) -> &Modifiers {
        &self.state.modifiers
    }

    pub fn modifiers_mut(&mut self) -> &mut Modifiers {
        &mut self.state.modifiers
    }
}

pub fn install_ctrlc_handler(recorder: Arc<Recorder>) {
    if let Err(error) = ctrlc::set_handler(move || recorder.finish("señal de parada")) {
        eprintln!("Aviso: no se pudo instalar el manejador de señales: {error}");
    }
}

/// rdev 0.5.3 descarta los eventos `*MouseDragged` en macOS. Mientras haya un
/// botón pulsado se consulta la posición para no perder la trayectoria del arrastre.
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code)]
pub fn spawn_drag_sampler(recorder: Arc<Recorder>, position: fn() -> Option<(f64, f64)>) {
    std::thread::spawn(move || {
        loop {
            if recorder.is_dragging() {
                if let Some((x, y)) = position() {
                    recorder.on_mouse_move(x, y, Instant::now());
                }
                std::thread::sleep(Duration::from_millis(8));
            } else {
                std::thread::sleep(Duration::from_millis(16));
            }
        }
    });
}
