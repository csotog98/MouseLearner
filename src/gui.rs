//! Ventana gráfica para iniciar, vigilar y guardar una sesión sin usar la terminal.
//!
//! egui/eframe no depende de GTK ni Qt y habla Wayland y X11: winit abre las
//! librerías del sistema con dlopen, así que no hacen falta paquetes de desarrollo.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use eframe::egui;

use crate::model::RecordedEvent;
use crate::recorder::{Recorder, SaveOutcome, StopSignal};
use crate::Setup;

/// Cuántos eventos recientes se muestran mientras se graba.
const RECENT_SHOWN: usize = 12;

const WINDOW_TITLE: &str = "Registrador de eventos";

/// Punto de entrada del modo gráfico.
pub fn run(setup: Setup) {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([480.0, 640.0]),
        ..Default::default()
    };
    let app = App::new(setup);
    if let Err(error) = eframe::run_native(
        WINDOW_TITLE,
        options,
        Box::new(move |creation_context| {
            // Ctrl+C y SIGTERM: guardar y despertar la interfaz en vez de hacer
            // exit() con el contexto gráfico vivo, que Plasma interpreta como
            // cierre repentino.
            let recorder = Arc::clone(&app.recorder);
            let stop = Arc::clone(&app.stop_signal);
            let ctx = creation_context.egui_ctx.clone();
            if let Err(error) = ctrlc::set_handler(move || {
                if let Err(error) = recorder.save("señal de parada") {
                    eprintln!("{error}");
                }
                stop.stop();
                ctx.request_repaint();
            }) {
                eprintln!("Aviso: no se pudo instalar el manejador de señales: {error}");
            }
            Ok(Box::new(app))
        }),
    ) {
        eprintln!("No se pudo abrir la ventana: {error}");
        std::process::exit(1);
    }
}

/// Estado de la sesión dentro de la ventana.
enum Phase {
    /// Aún no se ha empezado a capturar.
    Idle,
    /// Capturando en segundo plano.
    Recording,
    /// Guardada correctamente.
    Saved { outcome: SaveOutcome },
    /// No se pudo guardar.
    Failed { message: String },
}

/// Acción elegida al dibujar; se ejecuta después, fuera del `match` de la fase,
/// para no mezclar préstamos mutables del estado.
enum Action {
    None,
    Start,
    Stop,
    /// Vuelve a la espera con un `Recorder` nuevo: otra grabación sin reiniciar.
    NewSession,
    /// Abre una carpeta o un fichero con el visor del sistema.
    Open(PathBuf),
    Exit,
}

struct App {
    recorder: Arc<Recorder>,
    server: String,
    backend: &'static str,
    environment: Vec<String>,
    warnings: Vec<String>,
    readable_devices: Option<usize>,
    use_libinput: bool,
    /// Señal de parada compartida con los hilos de captura (F10, botón, señales).
    stop_signal: Arc<StopSignal>,
    /// Error reportado por el hilo de captura (solo rdev devuelve errores).
    capture_error: Arc<Mutex<Option<String>>>,
    capture_message: Option<String>,
    phase: Phase,
    /// Casilla de la ventana: grabar pantalla con audio (MP4) junto a los eventos.
    record_video: bool,
    /// Casilla de la ventana: transcribir el micro con marcas de tiempo.
    record_transcripcion: bool,
    /// Ya se canceló un cierre avisando que la transcripción sigue; el próximo sale.
    cerrar_avisado: bool,
}

impl App {
    fn new(setup: Setup) -> Self {
        let Setup {
            recorder,
            server,
            backend,
            environment,
            warnings,
            readable_devices,
            use_libinput,
            ..
        } = setup;
        let record_video = recorder.video().available();
        let record_transcripcion = recorder.transcripcion().available();
        Self {
            recorder,
            server,
            backend,
            environment,
            warnings,
            readable_devices,
            use_libinput,
            stop_signal: Arc::new(StopSignal::default()),
            capture_error: Arc::new(Mutex::new(None)),
            capture_message: None,
            phase: Phase::Idle,
            record_video,
            record_transcripcion,
            cerrar_avisado: false,
        }
    }

    fn start_capture(&mut self) {
        self.capture_message = None;
        self.phase = Phase::Recording;
        // El timer y los tiempos de eventos/vídeo/transcripción empiezan aquí,
        // al pulsar el botón, no cuando se abrió la ventana.
        self.recorder.marcar_inicio();

        // El vídeo se lanza primero: su primer fotograma queda lo más cerca
        // posible del inicio de los eventos.
        self.recorder.video().set_enabled(self.record_video);
        self.recorder.start_video();
        self.recorder.transcripcion().set_enabled(self.record_transcripcion);
        self.recorder.start_audio();

        #[cfg(target_os = "linux")]
        if self.use_libinput {
            let recorder = Arc::clone(&self.recorder);
            let stop = Arc::clone(&self.stop_signal);
            if self
                .spawn("captura-libinput", move || {
                    crate::linux_backend::run_until_stop(recorder, stop);
                })
                .is_err()
            {
                self.phase = Phase::Failed {
                    message: "no se pudo crear el hilo de captura".to_owned(),
                };
            }
            return;
        }

        let recorder = Arc::clone(&self.recorder);
        let stop = Some(Arc::clone(&self.stop_signal));
        let errors = Arc::clone(&self.capture_error);
        if self
            .spawn("captura-rdev", move || {
                if let Err(error) = crate::rdev_backend::start(recorder, stop)
                    && let Ok(mut slot) = errors.lock()
                {
                    *slot = Some(format!("la captura global falló: {error:?}"));
                }
            })
            .is_err()
        {
            self.phase = Phase::Failed {
                message: "no se pudo crear el hilo de captura".to_owned(),
            };
        }
    }

    fn spawn(&self, name: &str, body: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
        std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(body)
            .map(|_join_handle| ())
    }

    fn stop_capture(&mut self) {
        self.stop_signal.stop(); // los hilos de captura terminan sus bucles
        match self.recorder.save("botón Detener") {
            Ok(outcome) => self.phase = Phase::Saved { outcome },
            Err(message) => self.phase = Phase::Failed { message },
        }
        self.lanzar_transcripcion();
    }

    /// Vuelve a la espera con una sesión nueva (carpeta `output/<n>` nueva)
    /// para grabar otra vez sin reiniciar la aplicación.
    fn nueva_sesion(&mut self) {
        self.stop_signal = Arc::new(StopSignal::default());
        self.capture_error = Arc::new(Mutex::new(None));
        self.capture_message = None;
        self.cerrar_avisado = false;
        // Sondear de nuevo por si algo cambió (ffmpeg, gpu-screen-recorder, modelo…).
        let recorder = Recorder::new(self.backend, self.environment.clone());
        recorder.video().probe();
        recorder.transcripcion().probe();
        self.recorder = Arc::new(recorder);
        self.record_video = self.recorder.video().available();
        self.record_transcripcion = self.recorder.transcripcion().available();
        self.phase = Phase::Idle;
    }

    /// Lanza la transcripción en un hilo propio si toca: el piloto indica el
    /// avance y la ventana queda abierta y libre para cerrarse.
    fn lanzar_transcripcion(&mut self) {
        let transcripcion = self.recorder.transcripcion();
        if transcripcion.is_enabled() && transcripcion.available() && transcripcion.en_curso() {
            let recorder = Arc::clone(&self.recorder);
            let _ = self.spawn("transcripcion", move || recorder.transcribir_pendiente());
        }
    }

    /// Color y texto del piloto según la fase de la sesión.
    fn estado_piloto(&self) -> (egui::Color32, String) {
        match &self.phase {
            Phase::Idle => (PILOTO_GRIS, "En espera".to_owned()),
            Phase::Recording => (PILOTO_ROJO, "Grabando".to_owned()),
            Phase::Saved { .. } => {
                let transcripcion = self.recorder.transcripcion();
                if transcripcion.en_curso() {
                    (
                        PILOTO_ROJO,
                        "Transcribiendo el micro… (el piloto pasará a verde al terminar)".to_owned(),
                    )
                } else if transcripcion.is_enabled() && transcripcion.available() {
                    (PILOTO_VERDE, "Sesión guardada · transcripción lista".to_owned())
                } else {
                    (PILOTO_VERDE, "Sesión guardada".to_owned())
                }
            }
            Phase::Failed { .. } => (PILOTO_ROJO, "Error".to_owned()),
        }
    }
}

/// Colores del piloto de estado.
const PILOTO_ROJO: egui::Color32 = egui::Color32::from_rgb(214, 80, 56);
const PILOTO_VERDE: egui::Color32 = egui::Color32::from_rgb(96, 176, 96);
const PILOTO_GRIS: egui::Color32 = egui::Color32::from_rgb(140, 140, 140);

/// Piloto: círculo relleno junto al texto del estado.
fn piloto(ui: &mut egui::Ui, color: egui::Color32) {
    let (recto, _) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
    ui.painter().circle_filled(recto.center(), 8.0, color);
}

impl eframe::App for App {
    /// egui 0.38 entrega un `Ui` directamente (antes era `update` con `Context`).
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let closing = ui.ctx().input(|input| input.viewport().close_requested());
        // F10 ya guardó y pidió este cierre: no repetir el guardado.
        if closing && matches!(self.phase, Phase::Recording) && !self.recorder.is_finished() {
            match self.recorder.save("cierre de la ventana") {
                Ok(outcome) => self.phase = Phase::Saved { outcome },
                Err(message) => self.phase = Phase::Failed { message },
            }
            self.lanzar_transcripcion();
        }
        // Con la transcripción en curso, el primer cierre se cancela y el piloto
        // sigue rojo; el segundo deja salir (whisper termina en segundo plano y
        // deja `transcripcion.json` en la carpeta de la sesión).
        if closing && self.recorder.transcripcion().en_curso() && !self.cerrar_avisado {
            self.cerrar_avisado = true;
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }

        if let Ok(mut slot) = self.capture_error.lock()
            && let Some(error) = slot.take()
        {
            self.capture_message = Some(error);
        }

        // F10 o señal: el hilo de captura ya guardó; cerrar por la vía limpia
        // en lugar de hacer exit() con el contexto gráfico vivo.
        if self.stop_signal.is_stopped() && matches!(self.phase, Phase::Recording | Phase::Idle) {
            self.phase = Phase::Idle;
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        egui::CentralPanel::default().show(ui, |ui| self.panel(ui));

        // Refrescar el piloto y el contador mientras haya algo en marcha.
        if matches!(self.phase, Phase::Recording) || self.recorder.transcripcion().en_curso() {
            ui.ctx().request_repaint_after(Duration::from_millis(150));
        }
    }
}

impl App {
    fn panel(&mut self, ui: &mut egui::Ui) {
        let server = self.server.clone();
        let backend = self.backend;
        let output = self.recorder.output_path().display().to_string();

        ui.heading(WINDOW_TITLE);
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let (color, texto) = self.estado_piloto();
            piloto(ui, color);
            ui.label(texto);
        });

        egui::Grid::new("info")
            .num_columns(2)
            .spacing([10.0, 2.0])
            .show(ui, |ui| {
                ui.weak("Servidor");
                ui.monospace(server);
                ui.end_row();
                ui.weak("Backend");
                ui.monospace(backend);
                ui.end_row();
                ui.weak("Salida");
                ui.monospace(output);
                ui.end_row();
            });

        for warning in &self.warnings {
            ui.colored_label(egui::Color32::from_rgb(224, 144, 32), warning);
        }
        if self.readable_devices == Some(0) {
            ui.add_space(2.0);
            ui.colored_label(
                egui::Color32::from_rgb(214, 80, 56),
                "Sin acceso a /dev/input/event*: la captura no verá nada.",
            );
            ui.monospace("  sudo usermod -aG input $USER   # y vuelve a iniciar sesión");
        }

        ui.add_space(10.0);
        ui.separator();
        ui.add_space(6.0);

        let mut action = Action::None;
        match &self.phase {
            Phase::Idle => {
                ui.label(
                    "Graba clics, arrastres y teclas de todo el escritorio. Se para con \
                     F10 o con «Detener y guardar». El JSON puede contener datos \
                     sensibles: no escribas contraseñas mientras grabas.",
                );
                ui.add_space(10.0);
                if self.recorder.video().available() {
                    ui.checkbox(
                        &mut self.record_video,
                        "Grabar también la pantalla con audio del sistema y micro (MP4)",
                    );
                } else if let Some(reason) = self.recorder.video().startup_note() {
                    ui.colored_label(egui::Color32::from_rgb(224, 144, 32), reason);
                }
                if self.recorder.transcripcion().available() {
                    ui.checkbox(
                        &mut self.record_transcripcion,
                        "Grabar audio: micro (transcrito con whisper.cpp) y PC (MP3)",
                    );
                } else if let Some(nota) = self.recorder.transcripcion().nota_arranque() {
                    ui.colored_label(egui::Color32::from_rgb(224, 144, 32), nota);
                }
                ui.add_space(6.0);
                if ui
                    .add_sized(
                        [ui.available_width(), 46.0],
                        egui::Button::new("Iniciar grabación"),
                    )
                    .clicked()
                {
                    action = Action::Start;
                }
            }
            Phase::Recording => {
                let elapsed_ms = self.recorder.elapsed_ms();
                let count = self.recorder.event_count();
                ui.heading(
                    egui::RichText::new("Grabando…").color(egui::Color32::from_rgb(214, 80, 56)),
                );
                ui.add_space(2.0);
                ui.label(format!(
                    "Duración: {} · Eventos: {count} (movimiento solo al arrastrar)",
                    fmt_duration(elapsed_ms)
                ));
                ui.add_space(8.0);
                let video_status = self.recorder.video().status_text();
                if !video_status.is_empty() {
                    ui.weak(video_status);
                }
                let transcripcion_status = self.recorder.transcripcion().texto_estado();
                if !transcripcion_status.is_empty() {
                    ui.weak(transcripcion_status);
                }
                if ui
                    .add_sized(
                        [ui.available_width(), 46.0],
                        egui::Button::new("Detener y guardar"),
                    )
                    .clicked()
                {
                    action = Action::Stop;
                }
                ui.add_space(4.0);
                ui.weak("Últimos eventos");
                egui::ScrollArea::vertical()
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for event in self.recorder.recent_events(RECENT_SHOWN) {
                            ui.monospace(describe_event(&event));
                        }
                    });
                ui.add_space(4.0);
                ui.weak("Cerrar la ventana también guarda la sesión.");
            }
            Phase::Saved { outcome } => {
                ui.heading("Sesión guardada");
                ui.add_space(2.0);
                ui.label(format!("{} eventos guardados en:", outcome.event_count));
                ui.monospace(outcome.path.display().to_string());
                let carpeta = outcome
                    .path
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_default();
                let transcripcion_json = carpeta.join("transcripcion.json");
                let acciones_json = carpeta.join(crate::gestos::ARCHIVO);
                let video_mp4 = outcome.path.with_extension("mp4");
                if let Some(video) = self.recorder.video().info() {
                    ui.add_space(4.0);
                    ui.label(format!("Vídeo ({}) en:", video.status));
                    ui.monospace(video.file);
                }
                let transcripcion_status = self.recorder.transcripcion().texto_estado();
                if !transcripcion_status.is_empty() {
                    ui.add_space(4.0);
                    ui.label(transcripcion_status);
                    if self.recorder.transcripcion().en_curso() {
                        ui.weak("Cierra de nuevo para salir sin esperar a que termine.");
                    }
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Abrir carpeta").clicked() {
                        action = Action::Open(carpeta.clone());
                    }
                    if ui.button("Abrir session_events.json").clicked() {
                        action = Action::Open(outcome.path.clone());
                    }
                });
                ui.horizontal(|ui| {
                    if transcripcion_json.is_file()
                        && ui.button("Abrir transcripcion.json").clicked()
                    {
                        action = Action::Open(transcripcion_json.clone());
                    }
                    if video_mp4.is_file() && ui.button("Abrir MP4").clicked() {
                        action = Action::Open(video_mp4.clone());
                    }
                    if acciones_json.is_file()
                        && ui.button("Abrir acciones_detectadas.json").clicked()
                    {
                        action = Action::Open(acciones_json.clone());
                    }
                    let recortes = carpeta.join(crate::gestos::CARPETA_RECORTES);
                    if recortes.is_dir() && ui.button("Abrir recortes").clicked() {
                        action = Action::Open(recortes.clone());
                    }
                });
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Nueva grabación").clicked() {
                        action = Action::NewSession;
                    }
                    if ui.button("Salir").clicked() {
                        action = Action::Exit;
                    }
                });
                ui.add_space(6.0);
                ui.weak("«Nueva grabación» empieza otra sesión en output/<n> (n = máximo + 1).");
            }
            Phase::Failed { message } => {
                ui.colored_label(egui::Color32::from_rgb(214, 80, 56), message);
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Nueva grabación").clicked() {
                        action = Action::NewSession;
                    }
                    if ui.button("Cerrar").clicked() {
                        action = Action::Exit;
                    }
                });
            }
        }

        if let Some(message) = &self.capture_message {
            ui.add_space(6.0);
            ui.colored_label(egui::Color32::from_rgb(214, 80, 56), message);
        }

        match action {
            Action::None => {}
            Action::Start => self.start_capture(),
            Action::Stop => self.stop_capture(),
            Action::NewSession => self.nueva_sesion(),
            Action::Open(ruta) => abrir_ruta(&ruta),
            Action::Exit => ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close),
        }

        ui.add_space(10.0);
        egui::CollapsingHeader::new("Detalles del entorno").show(ui, |ui| {
            for line in &self.environment {
                ui.monospace(line);
            }
        });
    }
}

/// Descripción legible de un evento para la lista en vivo.
pub(crate) fn describe_event(event: &RecordedEvent) -> String {
    match event {
        RecordedEvent::MouseMove { timestamp_ms, x, y } => {
            format!("{} movimiento a ({x}, {y})", stamp(*timestamp_ms))
        }
        RecordedEvent::MouseDown { timestamp_ms, x, y, button } => {
            format!(
                "{} {button} presionado en ({x}, {y})",
                stamp(*timestamp_ms)
            )
        }
        RecordedEvent::MouseUp { timestamp_ms, x, y, button, gesture } => {
            let gesture = format!("{gesture:?}").to_lowercase();
            format!("{} {button} soltado en ({x}, {y}) · {gesture}", stamp(*timestamp_ms))
        }
        RecordedEvent::Drag { timestamp_ms, button, start_x, start_y, end_x, end_y, distance_px, duration_ms } => {
            format!(
                "{} arrastre con {button}: desde ({start_x}, {start_y}) hasta ({end_x}, {end_y}), {distance_px} px en {duration_ms} ms",
                stamp(*timestamp_ms)
            )
        }
        RecordedEvent::KeyPress { timestamp_ms, key, modifiers } => {
            if modifiers.is_empty() {
                format!("{} tecla {key}", stamp(*timestamp_ms))
            } else {
                format!(
                    "{} tecla {} + {key}",
                    stamp(*timestamp_ms),
                    modifiers.join("+")
                )
            }
        }
        RecordedEvent::Wheel { timestamp_ms, delta_x, delta_y } => {
            format!("{} rueda dx={delta_x} dy={delta_y}", stamp(*timestamp_ms))
        }
    }
}

fn stamp(timestamp_ms: u64) -> String {
    format!("[{:>6.1} s]", timestamp_ms as f64 / 1000.0)
}

fn fmt_duration(ms: u64) -> String {
    let total_seconds = ms / 1000;
    if total_seconds < 60 {
        format!("{total_seconds} s")
    } else {
        format!("{} min {} s", total_seconds / 60, total_seconds % 60)
    }
}

/// Abre una carpeta o un fichero con el visor del sistema (xdg-open, open o
/// explorer). El JSON, la transcripción y el MP4 se abren como ficheros; la
/// carpeta de la sesión, como carpeta.
fn abrir_ruta(ruta: &Path) {
    #[cfg(target_os = "linux")]
    let opener = "xdg-open";
    #[cfg(target_os = "macos")]
    let opener = "open";
    #[cfg(target_os = "windows")]
    let opener = "explorer";
    if let Err(error) = std::process::Command::new(opener).arg(ruta).spawn() {
        eprintln!("No se pudo abrir {}: {error}", ruta.display());
    }
}
