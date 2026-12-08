//! Detección del servidor gráfico y comprobaciones de permisos antes de capturar.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayServer {
    #[cfg(target_os = "linux")]
    Wayland,
    #[cfg(target_os = "linux")]
    X11,
    #[cfg(target_os = "linux")]
    Console,
    #[cfg(not(target_os = "linux"))]
    Native,
}

impl DisplayServer {
    pub fn detect() -> Self {
        #[cfg(target_os = "linux")]
        {
            if std::env::var_os("WAYLAND_DISPLAY").is_some() {
                return Self::Wayland;
            }
            if std::env::var_os("DISPLAY").is_some() {
                return Self::X11;
            }
            Self::Console
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self::Native
        }
    }

    pub fn describe(&self) -> String {
        match self {
            #[cfg(target_os = "linux")]
            Self::Wayland => "wayland".to_owned(),
            #[cfg(target_os = "linux")]
            Self::X11 => "x11".to_owned(),
            #[cfg(target_os = "linux")]
            Self::Console => "consola".to_owned(),
            #[cfg(not(target_os = "linux"))]
            Self::Native => std::env::consts::OS.to_owned(),
        }
    }
}

/// Comprobaciones específicas de Linux sobre `/dev/input`.
#[cfg(target_os = "linux")]
pub struct InputAccess {
    pub readable_devices: usize,
    pub error: Option<String>,
    pub warnings: Vec<String>,
}

#[cfg(target_os = "linux")]
pub fn check_input_access() -> InputAccess {
    use std::fs::File;

    let dir = match std::fs::read_dir("/dev/input") {
        Ok(dir) => dir,
        Err(error) => {
            return InputAccess {
                readable_devices: 0,
                error: Some(format!("no se puede listar /dev/input: {error}")),
                warnings: Vec::new(),
            };
        }
    };

    let mut readable_devices = 0;
    for entry in dir.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("event") {
            continue;
        }
        if File::open(entry.path()).is_ok() {
            readable_devices += 1;
        }
    }

    let mut warnings = Vec::new();
    if readable_devices == 0 {
        warnings.push(
            "sin acceso a /dev/input/event*: ejecuta `sudo usermod -aG input $USER` y reinicia la sesión"
                .to_owned(),
        );
    }
    for entry in std::fs::read_dir("/sys/bus/usb/devices")
        .into_iter()
        .flatten()
        .flatten()
    {
        let product = entry.path().join("product");
        let vendor_id = std::fs::read_to_string(entry.path().join("idVendor"))
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let product_id = std::fs::read_to_string(entry.path().join("idProduct"))
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let product = std::fs::read_to_string(product)
            .unwrap_or_default()
            .trim()
            .to_owned();
        if vendor_id == "0b00" && (product_id == "1101" || product_id == "0420") {
            warnings.push(format!(
                "detectado '{}' ({vendor_id}:{product_id}): es un dispositivo USB de emulación (QEMU); \
                 asegúrate de lanzar el programa en el host",
                if product.is_empty() { "dispositivo i8042" } else { &product }
            ));
        }
    }

    InputAccess {
        readable_devices,
        error: None,
        warnings,
    }
}

/// Un monitor con su geometría en el escritorio virtual (Wayland multipantalla).
#[derive(Debug, Clone, PartialEq)]
pub struct Monitor {
    pub nombre: String,
    pub x: f64,
    pub y: f64,
    pub ancho: f64,
    pub alto: f64,
}

/// Layout de monitores: descripción de cada salida y área unión.
#[derive(Debug, Clone, Default)]
pub struct MonitorLayout {
    pub monitors: Vec<String>,
    /// Mismas salidas con geometría, ordenadas de izquierda a derecha.
    pub geometrias: Vec<Monitor>,
    /// (min_x, min_y, max_x, max_y) del área unión de todas las salidas.
    pub bounds: Option<(f64, f64, f64, f64)>,
}

/// Detecta el layout de monitores: `kscreen-doctor` (KDE/Wayland) y, como
/// alternativa, `xrandr` (X11). Sin datos, las coordenadas no se acotan.
#[cfg(target_os = "linux")]
pub fn detect_monitor_layout() -> MonitorLayout {
    if let Some(layout) = run_command("kscreen-doctor", &["-o"])
        .as_deref()
        .and_then(parse_kscreen)
    {
        return layout;
    }
    if let Some(layout) = run_command("xrandr", &["--query"])
        .as_deref()
        .and_then(parse_xrandr)
    {
        return layout;
    }
    MonitorLayout {
        monitors: Vec::new(),
        geometrias: Vec::new(),
        bounds: None,
    }
}

/// En Windows se enumeran los monitores con `EnumDisplayMonitors`: gdigrab
/// captura todo el escritorio virtual, así que sus rectángulos (que pueden ser
/// negativos si hay pantallas a la izquierda o encima de la principal) son
/// justo los que hacen falta para pasar de coordenadas del ratón a píxeles del
/// vídeo y para acotar las posiciones.
#[cfg(target_os = "windows")]
pub fn detect_monitor_layout() -> MonitorLayout {
    let mut geometrias = win_monitores::enumerar();
    if geometrias.is_empty() {
        return MonitorLayout::default();
    }
    geometrias = ordenar_geometrias(geometrias);
    let monitors = geometrias
        .iter()
        .map(|monitor| {
            format!(
                "{}: {:.0}x{:.0} en ({:.0}, {:.0})",
                monitor.nombre, monitor.ancho, monitor.alto, monitor.x, monitor.y
            )
        })
        .collect();
    let min_x = geometrias.iter().map(|m| m.x).fold(f64::INFINITY, f64::min);
    let min_y = geometrias.iter().map(|m| m.y).fold(f64::INFINITY, f64::min);
    let max_x = geometrias
        .iter()
        .map(|m| m.x + m.ancho)
        .fold(f64::NEG_INFINITY, f64::max);
    let max_y = geometrias
        .iter()
        .map(|m| m.y + m.alto)
        .fold(f64::NEG_INFINITY, f64::max);
    MonitorLayout {
        monitors,
        geometrias,
        bounds: Some((min_x, min_y, max_x, max_y)),
    }
}

/// En macOS no se sondea el layout: el vídeo cubre la pantalla principal y sus
/// coordenadas globales empiezan en (0, 0).
#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub fn detect_monitor_layout() -> MonitorLayout {
    MonitorLayout::default()
}

#[cfg(target_os = "linux")]
fn run_command(program: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Quita las secuencias de color ANSI que kscreen-doctor emite aunque no haya tty.
#[cfg(target_os = "linux")]
fn strip_ansi(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(char) = chars.next() {
        if char == '\x1b' {
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            clean.push(char);
        }
    }
    clean
}

/// Rectángulo (x, y, ancho, alto) en coordenadas globales lógicas.
#[cfg(target_os = "linux")]
type Rect = (f64, f64, f64, f64);

/// Salida de `kscreen-doctor -o`: bloques «Output: <id> <nombre> <uuid>» con
/// líneas «enabled» y «Geometry: X,Y ANCHOxALTO», con colores ANSI intercalados.
#[cfg(target_os = "linux")]
fn parse_kscreen(output: &str) -> Option<MonitorLayout> {
    let clean = strip_ansi(output);
    let mut monitors = Vec::new();
    let mut geometrias: Vec<Monitor> = Vec::new();
    let mut rects: Vec<Rect> = Vec::new();
    let mut current_name: Option<String> = None;
    let mut current_enabled = false;

    for line in clean.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("Output:") {
            let mut parts = rest.split_whitespace();
            let _id = parts.next();
            current_name = parts.next().map(str::to_owned);
            current_enabled = false;
        } else if line == "enabled" {
            current_enabled = true;
        } else if line == "disabled" {
            current_enabled = false;
        } else if let Some(rest) = line.strip_prefix("Geometry:")
            && current_enabled
            && let Some(rect) = parse_kscreen_geometry(rest)
        {
            let (x, y, width, height) = rect;
            if let Some(name) = &current_name {
                monitors.push(format!("{name}: {width}x{height} en ({x}, {y})"));
                geometrias.push(Monitor {
                    nombre: name.clone(),
                    x,
                    y,
                    ancho: width,
                    alto: height,
                });
            }
            rects.push(rect);
        }
    }

    if rects.is_empty() {
        return None;
    }
    Some(MonitorLayout {
        monitors,
        geometrias: ordenar_geometrias(geometrias),
        bounds: Some(union_bounds(&rects)),
    })
}

/// De izquierda a derecha (y de arriba abajo a igual x): el orden fijo en el
/// que se asignan los diálogos del portal y se compone el vídeo.
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn ordenar_geometrias(mut monitores: Vec<Monitor>) -> Vec<Monitor> {
    monitores.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    monitores
}

/// Enumeración de monitores con la API de Windows (`user32`), sin dependencias
/// externas: se declaran solo las dos funciones que hacen falta.
#[cfg(target_os = "windows")]
mod win_monitores {
    use super::Monitor;
    use std::ffi::c_void;

    /// `CCHDEVICENAME`: longitud máxima del nombre de un dispositivo.
    const NOMBRE_MAX: usize = 32;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    /// `MONITORINFOEXW`: rectángulo del monitor, área de trabajo y nombre.
    #[repr(C)]
    struct MonitorInfoExW {
        cb_size: u32,
        rc_monitor: Rect,
        rc_work: Rect,
        flags: u32,
        nombre: [u16; NOMBRE_MAX],
    }

    type Hmonitor = *mut c_void;
    type Hdc = *mut c_void;
    type Bool = i32;
    type MonitorEnumProc =
        Option<unsafe extern "system" fn(Hmonitor, Hdc, *mut Rect, isize) -> Bool>;

    unsafe extern "system" {
        fn EnumDisplayMonitors(
            hdc: Hdc,
            recorte: *const Rect,
            callback: MonitorEnumProc,
            datos: isize,
        ) -> Bool;
        fn GetMonitorInfoW(monitor: Hmonitor, info: *mut MonitorInfoExW) -> Bool;
    }

    unsafe extern "system" fn acumular(
        monitor: Hmonitor,
        _hdc: Hdc,
        _recorte: *mut Rect,
        datos: isize,
    ) -> Bool {
        // `datos` es el `Vec<Monitor>` que vive durante toda la enumeración.
        let monitores = unsafe { &mut *(datos as *mut Vec<Monitor>) };
        let mut info = MonitorInfoExW {
            cb_size: std::mem::size_of::<MonitorInfoExW>() as u32,
            rc_monitor: Rect::default(),
            rc_work: Rect::default(),
            flags: 0,
            nombre: [0; NOMBRE_MAX],
        };
        if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
            return 1;
        }
        let fin = info
            .nombre
            .iter()
            .position(|&caracter| caracter == 0)
            .unwrap_or(NOMBRE_MAX);
        let area = info.rc_monitor;
        monitores.push(Monitor {
            nombre: String::from_utf16_lossy(&info.nombre[..fin]),
            x: f64::from(area.left),
            y: f64::from(area.top),
            ancho: f64::from(area.right - area.left),
            alto: f64::from(area.bottom - area.top),
        });
        1
    }

    pub fn enumerar() -> Vec<Monitor> {
        let mut monitores = Vec::new();
        let enumerado = unsafe {
            EnumDisplayMonitors(
                std::ptr::null_mut(),
                std::ptr::null(),
                Some(acumular),
                &mut monitores as *mut Vec<Monitor> as isize,
            )
        };
        if enumerado == 0 {
            return Vec::new();
        }
        monitores
    }
}

/// «2560,0 2560x1440» → (2560.0, 0.0, 2560.0, 1440.0).
#[cfg(target_os = "linux")]
fn parse_kscreen_geometry(rest: &str) -> Option<Rect> {
    let mut parts = rest.split_whitespace();
    let position = parts.next()?;
    let size = parts.next()?;
    let (x, y) = position.split_once(',')?;
    let (width, height) = size.split_once('x')?;
    Some((
        x.parse().ok()?,
        y.parse().ok()?,
        width.parse().ok()?,
        height.parse().ok()?,
    ))
}

/// Salida de `xrandr --query`: líneas «DP-2 connected primary 2560x1440+2560+0 …».
#[cfg(target_os = "linux")]
fn parse_xrandr(output: &str) -> Option<MonitorLayout> {
    let mut monitors = Vec::new();
    let mut geometrias: Vec<Monitor> = Vec::new();
    let mut rects: Vec<Rect> = Vec::new();

    for line in output.lines() {
        let Some((name, rest)) = line.split_once(" connected ") else {
            continue;
        };
        for token in rest.split_whitespace() {
            if let Some(rect) = parse_xrandr_geometry(token) {
                let (x, y, width, height) = rect;
                monitors.push(format!(
                    "{}: {width}x{height} en ({x}, {y})",
                    name.trim()
                ));
                geometrias.push(Monitor {
                    nombre: name.trim().to_owned(),
                    x,
                    y,
                    ancho: width,
                    alto: height,
                });
                rects.push(rect);
                break;
            }
        }
    }

    if rects.is_empty() {
        return None;
    }
    Some(MonitorLayout {
        monitors,
        geometrias: ordenar_geometrias(geometrias),
        bounds: Some(union_bounds(&rects)),
    })
}

/// «2560x1440+2560+0» o «1920x1080+0-1080» → (x, y, ancho, alto).
#[cfg(target_os = "linux")]
fn parse_xrandr_geometry(token: &str) -> Option<Rect> {
    let first_sign = token.find(['+', '-'])?;
    let (width, height) = token[..first_sign].split_once('x')?;
    let rest = &token[first_sign..];
    let second_sign = rest[1..].find(['+', '-'])? + 1;
    Some((
        rest[..second_sign].parse().ok()?,
        rest[second_sign..].parse().ok()?,
        width.parse().ok()?,
        height.parse().ok()?,
    ))
}

/// Área unión de todos los rectángulos: (min_x, min_y, max_x, max_y).
#[cfg(target_os = "linux")]
fn union_bounds(rects: &[Rect]) -> (f64, f64, f64, f64) {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &(x, y, width, height) in rects {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x + width);
        max_y = max_y.max(y + height);
    }
    (min_x, min_y, max_x, max_y)
}

#[cfg(all(test, target_os = "linux"))]
mod layout_tests {
    use super::*;

    const KSCREEN_SAMPLE: &str = concat!(
        "\x1b[01;32mOutput: \x1b[0;0m1 DP-2 81c10ebd-029d-4d16-95f1-2415ece88372\n",
        "\tenabled\n",
        "\tconnected\n",
        "\tpriority 2\n",
        "\t\x1b[01;33mGeometry: \x1b[0;0m2560,0 2560x1440\n",
        "\t\x1b[01;33mScale: \x1b[0;0m1\n",
        "\x1b[01;32mOutput: \x1b[0;0m2 DP-1 4b3928a7-0a58-4185-ae39-e47a40919609\n",
        "\tenabled\n",
        "\tconnected\n",
        "\tpriority 1\n",
        "\t\x1b[01;33mGeometry: \x1b[0;0m0,0 2560x1440\n",
        "\x1b[01;32mOutput: \x1b[0;0m3 DP-3 00000000-0000-0000-0000-000000000000\n",
        "\tdisabled\n",
        "\tconnected\n",
        "\t\x1b[01;33mGeometry: \x1b[0;0m9999,9999 640x480\n",
    );

    const XRANDR_SAMPLE: &str = "Screen 0: minimum 320 x 200, current 5120 x 1440\n\
        DP-2 connected primary 2560x1440+2560+0 (normal left inverted right x axis y axis) 597mm x 336mm\n\
        DP-1 connected 2560x1440+0+0 (normal left inverted right x axis y axis) 597mm x 336mm\n\
        HDMI-0 disconnected (normal left inverted right x axis y axis)\n";

    #[test]
    fn el_layout_de_kscreen_se_parsea_con_colores_ansi() {
        let layout = parse_kscreen(KSCREEN_SAMPLE).expect("debe parsear");
        assert_eq!(
            layout.monitors,
            ["DP-2: 2560x1440 en (2560, 0)", "DP-1: 2560x1440 en (0, 0)"]
        );
        assert_eq!(layout.bounds, Some((0.0, 0.0, 5120.0, 1440.0)));
    }

    #[test]
    fn el_layout_de_xrandr_ignora_desconectados_y_sabe_de_signos_negativos() {
        let layout = parse_xrandr(XRANDR_SAMPLE).expect("debe parsear");
        assert_eq!(layout.monitors.len(), 2);
        assert_eq!(layout.bounds, Some((0.0, 0.0, 5120.0, 1440.0)));

        let layout_neg = parse_xrandr(
            "DP-1 connected 1920x1080+0-1080\nDP-2 connected 1920x1080+1920+0\n",
        )
        .expect("debe parsear");
        assert_eq!(layout_neg.bounds, Some((0.0, -1080.0, 3840.0, 1080.0)));
    }
}
