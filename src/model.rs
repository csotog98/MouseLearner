//! Modelo de datos de la sesión grabada: eventos normalizados, botones, teclas y la
//! serialización JSON con `serde`.

use std::fmt;

use serde::{Serialize, Serializer};

/// Umbral de desplazamiento máximo desde el punto de pulsación para considerar un arrastre.
pub const DRAG_THRESHOLD_PX: f64 = 5.0;

#[derive(Debug, Serialize)]
pub struct SessionLog {
    pub version: u32,
    pub started_at_unix_ms: u64,
    pub duration_ms: u64,
    pub capture_backend: &'static str,
    /// Detalles por plataforma (servidor gráfico, dispositivos, avisos).
    pub environment: Vec<String>,
    /// Grabación de pantalla sincronizada, si la sesión llevaba vídeo.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video: Option<crate::video::VideoInfo>,
    /// Transcripción del micro con marcas de tiempo, si se lleva.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcripcion: Option<crate::transcripcion::TranscripcionInfo>,
    /// MP3 con el audio del PC capturado junto a la sesión, si lo hubo.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_pc: Option<String>,
    pub events: Vec<RecordedEvent>,
}

pub const SCHEMA_VERSION: u32 = 1;

/// Evento normalizado, independiente del backend de captura.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RecordedEvent {
    MouseMove {
        timestamp_ms: u64,
        x: f64,
        y: f64,
    },
    MouseDown {
        timestamp_ms: u64,
        x: f64,
        y: f64,
        button: MouseButton,
    },
    MouseUp {
        timestamp_ms: u64,
        x: f64,
        y: f64,
        button: MouseButton,
        gesture: Gesture,
    },
    /// Resumen derivado que se emite después del `mouse_up` cuando hubo arrastre.
    Drag {
        timestamp_ms: u64,
        button: MouseButton,
        start_x: f64,
        start_y: f64,
        end_x: f64,
        end_y: f64,
        distance_px: f64,
        duration_ms: u64,
    },
    KeyPress {
        timestamp_ms: u64,
        key: String,
        modifiers: Vec<&'static str>,
    },
    Wheel {
        timestamp_ms: u64,
        delta_x: i64,
        delta_y: i64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Gesture {
    Click,
    Drag,
}

/// Botón de ratón común a rdev y libinput.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
    Unknown(u32),
}

impl fmt::Display for MouseButton {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Left => f.write_str("left"),
            Self::Right => f.write_str("right"),
            Self::Middle => f.write_str("middle"),
            Self::Back => f.write_str("back"),
            Self::Forward => f.write_str("forward"),
            Self::Unknown(code) => write!(f, "unknown_{code}"),
        }
    }
}

impl Serialize for MouseButton {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

impl From<rdev::Button> for MouseButton {
    fn from(button: rdev::Button) -> Self {
        match button {
            rdev::Button::Left => Self::Left,
            rdev::Button::Right => Self::Right,
            rdev::Button::Middle => Self::Middle,
            rdev::Button::Unknown(code) => Self::Unknown(u32::from(code)),
        }
    }
}

/// Códigos de botón de Linux/evdev (BTN_*).
#[cfg(target_os = "linux")]
impl MouseButton {
    pub fn from_evdev_code(code: u32) -> Self {
        match code & 0xffff {
            0x110 => Self::Left,
            0x111 => Self::Right,
            0x112 => Self::Middle,
            0x113 => Self::Back,
            0x114 => Self::Forward,
            other => Self::Unknown(other),
        }
    }
}

#[derive(Default, Debug, Clone, Copy)]
pub struct Modifiers {
    ctrl_left: bool,
    ctrl_right: bool,
    shift_left: bool,
    shift_right: bool,
    alt: bool,
    alt_gr: bool,
    meta_left: bool,
    meta_right: bool,
}

impl Modifiers {
    /// Devuelve `true` si la tecla era un modificador (y actualiza su estado).
    pub fn update_rdev(&mut self, key: rdev::Key, pressed: bool) -> bool {
        use rdev::Key;

        let slot = match key {
            Key::ControlLeft => &mut self.ctrl_left,
            Key::ControlRight => &mut self.ctrl_right,
            Key::ShiftLeft => &mut self.shift_left,
            Key::ShiftRight => &mut self.shift_right,
            Key::Alt => &mut self.alt,
            Key::AltGr => &mut self.alt_gr,
            Key::MetaLeft => &mut self.meta_left,
            Key::MetaRight => &mut self.meta_right,
            _ => return false,
        };
        *slot = pressed;
        true
    }

    /// `key` es un código evdev (Linux).
    #[cfg(target_os = "linux")]
    pub fn update_evdev(&mut self, key: u32, pressed: bool) -> bool {
        const KEY_LEFTCTRL: u32 = 29;
        const KEY_RIGHTCTRL: u32 = 97;
        const KEY_LEFTSHIFT: u32 = 42;
        const KEY_RIGHTSHIFT: u32 = 54;
        const KEY_LEFTALT: u32 = 56;
        const KEY_RIGHTALT: u32 = 100;
        const KEY_LEFTMETA: u32 = 125;
        const KEY_RIGHTMETA: u32 = 126;

        let slot = match key {
            KEY_LEFTCTRL => &mut self.ctrl_left,
            KEY_RIGHTCTRL => &mut self.ctrl_right,
            KEY_LEFTSHIFT => &mut self.shift_left,
            KEY_RIGHTSHIFT => &mut self.shift_right,
            KEY_LEFTALT => &mut self.alt,
            KEY_RIGHTALT => &mut self.alt_gr,
            KEY_LEFTMETA => &mut self.meta_left,
            KEY_RIGHTMETA => &mut self.meta_right,
            _ => return false,
        };
        *slot = pressed;
        true
    }

    pub fn any(&self) -> bool {
        self.ctrl_left
            || self.ctrl_right
            || self.shift_left
            || self.shift_right
            || self.alt
            || self.alt_gr
            || self.meta_left
            || self.meta_right
    }

    pub fn names(&self) -> Vec<&'static str> {
        let mut names = Vec::with_capacity(4);
        if self.ctrl_left || self.ctrl_right {
            names.push("ctrl");
        }
        if self.shift_left || self.shift_right {
            names.push("shift");
        }
        if self.alt || self.alt_gr {
            names.push("alt");
        }
        if self.meta_left || self.meta_right {
            names.push("meta");
        }
        names
    }
}

/// Etiqueta estable basada en la posición física de la tecla (QWERTY).
pub fn rdev_key_label(key: rdev::Key) -> String {
    use rdev::Key::*;

    let label = match key {
        Alt => "alt",
        AltGr => "alt_gr",
        Backspace => "backspace",
        CapsLock => "caps_lock",
        ControlLeft => "ctrl_left",
        ControlRight => "ctrl_right",
        Delete => "delete",
        DownArrow => "down",
        End => "end",
        Escape => "escape",
        F1 => "f1",
        F2 => "f2",
        F3 => "f3",
        F4 => "f4",
        F5 => "f5",
        F6 => "f6",
        F7 => "f7",
        F8 => "f8",
        F9 => "f9",
        F10 => "f10",
        F11 => "f11",
        F12 => "f12",
        Home => "home",
        LeftArrow => "left",
        MetaLeft => "meta_left",
        MetaRight => "meta_right",
        PageDown => "page_down",
        PageUp => "page_up",
        Return => "enter",
        RightArrow => "right",
        ShiftLeft => "shift_left",
        ShiftRight => "shift_right",
        Space => "space",
        Tab => "tab",
        UpArrow => "up",
        PrintScreen => "print_screen",
        ScrollLock => "scroll_lock",
        Pause => "pause",
        NumLock => "num_lock",
        BackQuote => "`",
        Num1 => "1",
        Num2 => "2",
        Num3 => "3",
        Num4 => "4",
        Num5 => "5",
        Num6 => "6",
        Num7 => "7",
        Num8 => "8",
        Num9 => "9",
        Num0 => "0",
        Minus => "-",
        Equal => "=",
        KeyQ => "q",
        KeyW => "w",
        KeyE => "e",
        KeyR => "r",
        KeyT => "t",
        KeyY => "y",
        KeyU => "u",
        KeyI => "i",
        KeyO => "o",
        KeyP => "p",
        LeftBracket => "[",
        RightBracket => "]",
        KeyA => "a",
        KeyS => "s",
        KeyD => "d",
        KeyF => "f",
        KeyG => "g",
        KeyH => "h",
        KeyJ => "j",
        KeyK => "k",
        KeyL => "l",
        SemiColon => ";",
        Quote => "'",
        BackSlash => "\\",
        IntlBackslash => "intl_backslash",
        KeyZ => "z",
        KeyX => "x",
        KeyC => "c",
        KeyV => "v",
        KeyB => "b",
        KeyN => "n",
        KeyM => "m",
        Comma => ",",
        Dot => ".",
        Slash => "/",
        Insert => "insert",
        KpReturn => "numpad_enter",
        KpMinus => "numpad_minus",
        KpPlus => "numpad_plus",
        KpMultiply => "numpad_multiply",
        KpDivide => "numpad_divide",
        Kp0 => "numpad_0",
        Kp1 => "numpad_1",
        Kp2 => "numpad_2",
        Kp3 => "numpad_3",
        Kp4 => "numpad_4",
        Kp5 => "numpad_5",
        Kp6 => "numpad_6",
        Kp7 => "numpad_7",
        Kp8 => "numpad_8",
        Kp9 => "numpad_9",
        KpDelete => "numpad_delete",
        Function => "fn",
        Unknown(code) => return format!("unknown_{code}"),
    };

    label.to_owned()
}

/// Código evdev (Linux) → etiqueta estable. Usa códigos de posición (QWERTY), igual que rdev.
#[cfg(target_os = "linux")]
pub fn evdev_key_label(code: u32) -> String {
    const LABELS: &[(&str, &[u32])] = &[
        ("escape", &[1]),
        ("1", &[2]),
        ("2", &[3]),
        ("3", &[4]),
        ("4", &[5]),
        ("5", &[6]),
        ("6", &[7]),
        ("7", &[8]),
        ("8", &[9]),
        ("9", &[10]),
        ("0", &[11]),
        ("-", &[12]),
        ("=", &[13]),
        ("backspace", &[14]),
        ("tab", &[15]),
        ("q", &[16]),
        ("w", &[17]),
        ("e", &[18]),
        ("r", &[19]),
        ("t", &[20]),
        ("y", &[21]),
        ("u", &[22]),
        ("i", &[23]),
        ("o", &[24]),
        ("p", &[25]),
        ("[", &[26]),
        ("]", &[27]),
        ("enter", &[28]),
        ("ctrl_left", &[29]),
        ("a", &[30]),
        ("s", &[31]),
        ("d", &[32]),
        ("f", &[33]),
        ("g", &[34]),
        ("h", &[35]),
        ("j", &[36]),
        ("k", &[37]),
        ("l", &[38]),
        (";", &[39]),
        ("'", &[40]),
        ("`", &[41]),
        ("shift_left", &[42]),
        ("\\", &[43]),
        ("intl_backslash", &[86]),
        ("z", &[44]),
        ("x", &[45]),
        ("c", &[46]),
        ("v", &[47]),
        ("b", &[48]),
        ("n", &[49]),
        ("m", &[50]),
        (",", &[51]),
        (".", &[52]),
        ("/", &[53]),
        ("shift_right", &[54]),
        ("numpad_multiply", &[55]),
        ("alt", &[56]),
        ("space", &[57]),
        ("caps_lock", &[58]),
        ("f1", &[59]),
        ("f2", &[60]),
        ("f3", &[61]),
        ("f4", &[62]),
        ("f5", &[63]),
        ("f6", &[64]),
        ("f7", &[65]),
        ("f8", &[66]),
        ("f9", &[67]),
        ("f10", &[68]),
        ("num_lock", &[69]),
        ("scroll_lock", &[70]),
        ("numpad_7", &[71]),
        ("numpad_8", &[72]),
        ("numpad_9", &[73]),
        ("numpad_minus", &[74]),
        ("numpad_4", &[75]),
        ("numpad_5", &[76]),
        ("numpad_6", &[77]),
        ("numpad_plus", &[78]),
        ("numpad_1", &[79]),
        ("numpad_2", &[80]),
        ("numpad_3", &[81]),
        ("numpad_0", &[82]),
        ("numpad_delete", &[83]),
        ("f11", &[87]),
        ("f12", &[88]),
        ("numpad_enter", &[96]),
        ("ctrl_right", &[97]),
        ("numpad_divide", &[98]),
        ("print_screen", &[99]),
        ("alt_gr", &[100]),
        ("home", &[102]),
        ("up", &[103]),
        ("page_up", &[104]),
        ("left", &[105]),
        ("right", &[106]),
        ("end", &[107]),
        ("down", &[108]),
        ("page_down", &[109]),
        ("insert", &[110]),
        ("delete", &[111]),
        ("pause", &[119]),
        ("meta_left", &[125]),
        ("meta_right", &[126]),
        ("fn", &[465]),
    ];

    if let Some((label, _)) = LABELS.iter().find(|(_, codes)| codes.contains(&code)) {
        return (*label).to_owned();
    }

    if let Some(name) = known_key_name(code) {
        return name.to_ascii_lowercase().replace([' ', '-'], "_");
    }

    format!("evdev_{code}")
}

/// Nombres de teclas de `libinput debug-events` para códigos sin etiqueta propia.
#[cfg(target_os = "linux")]
fn known_key_name(code: u32) -> Option<&'static str> {
    Some(match code {
        113 => "Mute",
        114 => "VolumeDown",
        115 => "VolumeUp",
        116 => "Power",
        117 => "KpEquals",
        118 => "KpComma",
        120 => "Scale",
        121 => "KpComma",
        128 => "Stop",
        130 => "Compose",
        131 => "Menu",
        139 => "Menu",
        158 => "Back",
        159 => "Forward",
        163 => "NextSong",
        164 => "PlayPause",
        165 => "PreviousSong",
        166 => "StopCd",
        172 => "HomePage",
        173 => "Refresh",
        217 => "Search",
        240 => "KbBrightnessUp",
        241 => "KbBrightnessDown",
        248 => "BrightnessAuto",
        249 => "DisplayOff",
        465 => "Fn",
        _ => return None,
    })
}

pub fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

pub fn millis(duration: std::time::Duration) -> u64 {
    duration.as_millis().min(u128::from(u64::MAX)) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_os = "linux")]
    fn etiquetas_evdev_son_estables() {
        assert_eq!(evdev_key_label(46), "c");
        assert_eq!(evdev_key_label(68), "f10");
        assert_eq!(evdev_key_label(29), "ctrl_left");
        assert_eq!(evdev_key_label(9999), "evdev_9999");
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn botones_evdev_se_normalizan() {
        assert_eq!(MouseButton::from_evdev_code(0x110), MouseButton::Left);
        assert_eq!(MouseButton::from_evdev_code(0x111), MouseButton::Right);
        assert_eq!(MouseButton::from_evdev_code(0x112), MouseButton::Middle);
        assert_eq!(MouseButton::from_evdev_code(0x113), MouseButton::Back);
        assert_eq!(MouseButton::from_evdev_code(0x114), MouseButton::Forward);
        assert_eq!(
            MouseButton::from_evdev_code(0x11b),
            MouseButton::Unknown(0x11b)
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn modificadores_evdev() {
        let mut modifiers = Modifiers::default();
        assert!(modifiers.update_evdev(29, true));
        assert!(modifiers.update_evdev(42, true));
        assert!(!modifiers.update_evdev(46, true));
        assert_eq!(modifiers.names(), ["ctrl", "shift"]);
        modifiers.update_evdev(29, false);
        modifiers.update_evdev(42, false);
        assert!(!modifiers.any());
    }

    #[test]
    fn botones_se_serializan_como_texto() {
        let value = serde_json::to_value(MouseButton::Forward).unwrap();
        assert_eq!(value, "forward");
    }
}
