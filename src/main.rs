use std::io::IsTerminal;
use std::sync::Arc;

mod diagnostics;
mod gui;
mod model;
mod rdev_backend;
mod recorder;
mod video;

#[cfg(target_os = "linux")]
mod linux_backend;

#[cfg(target_os = "linux")]
mod linux_files;

#[cfg(test)]
mod tests;

use diagnostics::DisplayServer;
use recorder::{Recorder, StopSignal, install_ctrlc_handler};

const HELP: &str = "\
Registrador de eventos: graba ratón y teclado en session_events.json,
y opcionalmente la pantalla con audio del sistema y micro en session_events.mp4.

Uso: registrador_eventos [--gui | --cli] [--sin-video]

  Sin argumentos: abre la ventana gráfica si no hay terminal y el modo
                  texto si lo hay.
  --gui           fuerza la ventana gráfica.
  --cli           fuerza el modo terminal.
  --sin-video     no graba el MP4 de pantalla (solo eventos).

  La captura se detiene con F10 o Ctrl+C (terminal), con el botón
  «Detener y guardar» (ventana) o cerrando la ventana, y guarda el JSON
  y el vídeo (si lo hubo) en output/<n>/ (1, 2, …) dentro del directorio
  actual: una carpeta por sesión.
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        print!("{HELP}");
        return;
    }
    let force_gui = args.iter().any(|arg| arg == "--gui");
    let force_cli = args.iter().any(|arg| arg == "--cli");
    let sin_video = args.iter().any(|arg| arg == "--sin-video");
    let use_gui = if force_cli {
        false
    } else {
        force_gui || !std::io::stdin().is_terminal()
    };

    if use_gui {
        gui::run(prepare());
    } else {
        run_cli(prepare(), sin_video);
    }
}

/// Diagnóstico común y `Recorder` compartido por los modos CLI y gráfico.
pub struct Setup {
    pub recorder: Arc<Recorder>,
    pub server: String,
    pub backend: &'static str,
    pub use_libinput: bool,
    pub environment: Vec<String>,
    pub warnings: Vec<String>,
    pub readable_devices: Option<usize>,
}

fn prepare() -> Setup {
    let display_server = DisplayServer::detect();
    #[allow(unused_mut)]
    let mut environment = vec![format!("servidor_grafico: {}", display_server.describe())];

    #[cfg(target_os = "linux")]
    let use_libinput = linux_backend::should_run();
    #[cfg(not(target_os = "linux"))]
    let use_libinput = false;

    let backend = if cfg!(target_os = "windows") {
        "win32_hooks"
    } else if cfg!(target_os = "macos") {
        "cgeventtap"
    } else if use_libinput {
        "libinput"
    } else {
        "xrecord"
    };

    let mut warnings = Vec::new();

    #[cfg(target_os = "linux")]
    let readable_devices = {
        environment.push(format!(
            "sesion_escritorio: {}",
            linux_backend::desktop_session()
        ));
        let access = diagnostics::check_input_access();
        if let Some(error) = &access.error {
            eprintln!("Aviso: {error}");
            environment.push(error.clone());
            warnings.push(error.clone());
        }
        environment.push(format!(
            "dispositivos_/dev/input/event*: {} legibles",
            access.readable_devices
        ));
        for warning in access.warnings {
            eprintln!("Aviso: {warning}");
            environment.push(warning.clone());
            warnings.push(warning);
        }
        Some(access.readable_devices)
    };
    #[cfg(not(target_os = "linux"))]
    let readable_devices: Option<usize> = None;

    let (monitor_lines, bounds) = detect_layout_lines();
    environment.extend(monitor_lines);

    let mut recorder = Recorder::new(backend, environment.clone());
    recorder.set_bounds(bounds);
    let recorder = Arc::new(recorder);

    // Motor de vídeo: binarios disponibles y fuentes de audio, con nota para
    // el arranque, la ventana y el JSON.
    recorder.video().probe();
    if let Some(note) = recorder.video().startup_note() {
        recorder.add_note(note.clone());
        environment.push(note);
    }

    Setup {
        recorder,
        server: display_server.describe(),
        backend,
        use_libinput,
        environment,
        warnings,
        readable_devices,
    }
}

/// Líneas de entorno sobre los monitores detectados y el área de captura.
fn detect_layout_lines() -> (Vec<String>, Option<(f64, f64, f64, f64)>) {
    #[cfg(target_os = "linux")]
    {
        let layout = diagnostics::detect_monitor_layout();
        let mut lines = Vec::new();
        if layout.monitors.is_empty() {
            lines.push("monitores: no se pudo detectar el layout".to_owned());
        } else {
            lines.push(format!("monitores: {}", layout.monitors.len()));
            for monitor in &layout.monitors {
                lines.push(format!("monitor: {monitor}"));
            }
            if let Some((min_x, min_y, max_x, max_y)) = layout.bounds {
                lines.push(format!(
                    "área_captura: de ({min_x}, {min_y}) a ({max_x}, {max_y})"
                ));
            }
        }
        (lines, layout.bounds)
    }
    #[cfg(not(target_os = "linux"))]
    {
        (Vec::new(), None)
    }
}

fn run_cli(setup: Setup, sin_video: bool) {
    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
    let Setup {
        recorder,
        server,
        use_libinput,
        ..
    } = setup;
    install_ctrlc_handler(Arc::clone(&recorder));
    if sin_video {
        recorder.video().set_enabled(false);
    }
    print_startup(&recorder, &server);
    recorder.start_video();

    #[cfg(target_os = "linux")]
    if use_libinput {
        let stop = Arc::new(StopSignal::default());
        linux_backend::run_until_stop(Arc::clone(&recorder), Arc::clone(&stop));
        std::process::exit(0);
    }

    #[cfg(target_os = "macos")]
    recorder::spawn_drag_sampler(Arc::clone(&recorder), rdev_backend::cursor_position);

    if let Err(error) = rdev_backend::start(Arc::clone(&recorder), None) {
        eprintln!("No se pudo iniciar la captura global: {error:?}");
        #[cfg(target_os = "macos")]
        eprintln!(
            "Concede permiso de Accesibilidad al proceso (Ajustes > Privacidad y seguridad)."
        );
        #[cfg(target_os = "linux")]
        eprintln!("Comprueba que DISPLAY apunta a una sesión X11 con la extensión XRecord.");
        std::process::exit(1);
    }

    recorder.finish("fin de la captura");
}

fn print_startup(recorder: &Recorder, server: &str) {
    println!("Registrador de eventos iniciado");
    println!("  Backend:   {}", recorder.capture_backend());
    println!("  Servidor:  {server}");
    println!("  Parada:    F10 o Ctrl+C en la terminal");
    println!("  Salida:    {}", recorder.output_path().display());
    if recorder.video().is_enabled() && recorder.video().available() {
        println!(
            "  Vídeo:     {}",
            recorder
                .video()
                .describe()
                .unwrap_or_else(|| "gpu-screen-recorder/ffmpeg".to_owned())
        );
        println!(
             "             → {}",
            recorder.output_path().with_extension("mp4").display()
        );
    } else if let Some(note) = recorder.video().startup_note() {
        println!("  {note}");
    }
    println!("  Ratón:     clic y arrastre (movimiento muestreado solo al arrastrar)");
    println!("  Teclado:   teclas y atajos; el archivo puede contener datos sensibles");
}
