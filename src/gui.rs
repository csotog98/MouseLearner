//! Ventana gráfica para iniciar, vigilar y guardar una sesión sin usar la terminal.
//!
//! egui/eframe no depende de GTK ni Qt y habla Wayland y X11: winit abre las
//! librerías del sistema con dlopen, así que no hacen falta paquetes de desarrollo.

use std::path::Path;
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
    OpenFolder(String),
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
        }
    }

    fn start_capture(&mut self) {
        self.capture_message = None;
        self.phase = Phase::Recording;

        // El vídeo se lanza primero: su primer fotograma queda lo más cerca
        // posible del inicio de los eventos.
        self.recorder.video().set_enabled(self.record_video);
        self.recorder.start_video();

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
    }
}

impl eframe::App for App {
    /// egui 0.38 entrega un `Ui` directamente (antes era `update` con `Context`).
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let closing = ui.ctx().input(|input| input.viewport().close_requested());
        // F10 ya guardó y pidió este cierre: no repetir el guardado.
        if closing && matches!(self.phase, Phase::Recording) && !self.recorder.is_finished() {
            if let Err(error) = self.recorder.save("cierre de la ventana") {
                eprintln!("{error}");
            }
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

        if matches!(self.phase, Phase::Recording) {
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
                if let Some(video) = self.recorder.video().info() {
                    ui.add_space(4.0);
                    ui.label(format!("Vídeo ({}) en:", video.status));
                    ui.monospace(video.file);
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("Abrir carpeta").clicked() {
                        action = Action::OpenFolder(outcome.path.display().to_string());
                    }
                    if ui.button("Salir").clicked() {
                        action = Action::Exit;
                    }
                });
                ui.add_space(6.0);
                ui.weak("Lanza la aplicación de nuevo para grabar otra sesión.");
            }
            Phase::Failed { message } => {
                ui.colored_label(egui::Color32::from_rgb(214, 80, 56), message);
                ui.add_space(10.0);
                if ui.button("Cerrar").clicked() {
                    action = Action::Exit;
                }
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
            Action::OpenFolder(path) => open_folder(Path::new(&path)),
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

fn open_folder(path: &Path) {
    #[cfg(target_os = "linux")]
    let opener = "xdg-open";
    #[cfg(target_os = "macos")]
    let opener = "open";
    #[cfg(target_os = "windows")]
    let opener = "explorer";
    if let Err(error) = std::process::Command::new(opener).arg(path).spawn() {
        eprintln!("No se pudo abrir la carpeta: {error}");
    }
}
