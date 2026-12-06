//! Backend Linux basado en libinput (evdev): funciona igual en X11 y en Wayland.
//!
//! La tecla de parada F10 llega por el propio flujo de libinput; Ctrl+C y las
//! señales de terminación se gestionan aparte.

use std::fs::File;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use input::event::Event;
use input::event::keyboard::{KeyState, KeyboardEventTrait};
use input::event::pointer::{Axis, ButtonState, PointerEvent};
use input::{Libinput, LibinputInterface};

use crate::model::{MouseButton, evdev_key_label};
use crate::recorder::{Recorder, StopSignal};

const CHECK_INTERVAL: Duration = Duration::from_millis(200);

/// Tecla de parada: F10 sin modificadores.
const STOP_KEY_LABEL: &str = "f10";

/// En Wayland se usa libinput; en X11, rdev (XRecord).
pub fn should_run() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var("XDG_SESSION_TYPE").is_ok_and(|kind| kind.eq_ignore_ascii_case("wayland"))
        || std::env::var_os("DISPLAY").is_none()
}

/// Captura hasta que alguien marque la señal de parada (F10, la interfaz o una
/// señal); entonces guarda y devuelve, sin `process::exit` por el camino.
pub fn run_until_stop(recorder: Arc<Recorder>, stop: Arc<StopSignal>) {
    let interface = EvdevInterface::default();
    let mut libinput = Libinput::new_with_udev(interface.clone());

    let seat_assigned = libinput.udev_assign_seat("seat0").is_ok();
    let opened = interface.opened_count();
    if !seat_assigned || opened == 0 {
        recorder.add_note(
            "libinput: 0 dispositivos abiertos; revisa el acceso a /dev/input/event*".to_owned(),
        );
        eprintln!("Aviso: libinput no pudo abrir ningún dispositivo de entrada.");
        eprintln!("  · comprueba que existen /dev/input/event* y son legibles");
        eprintln!("  · añade tu usuario al grupo input: sudo usermod -aG input $USER");
        eprintln!("  · cierra la sesión y vuelve a entrar; después ejecuta `cargo run --release`");
        eprintln!("  · dentro de un contenedor, ejecútalo en el host o pasa --device /dev/input");
    } else {
        recorder.add_note(format!(
            "libinput: {opened} dispositivos de entrada abiertos"
        ));
    }

    if let Some((x, y)) = crate::rdev_backend::cursor_position() {
        recorder.set_last_position(x, y);
    }

    loop {
        if stop.is_stopped() {
            return;
        }
        if !wait_for_input(libinput.as_raw_fd(), CHECK_INTERVAL) {
            continue;
        }

        loop {
            if let Err(error) = libinput.dispatch() {
                eprintln!("libinput dispatch: {error}");
                break;
            }
            let events: Vec<Event> = libinput.by_ref().collect();
            if events.is_empty() {
                break;
            }
            for event in events {
                handle_event(&recorder, &stop, event);
            }
        }
    }
}

fn handle_event(recorder: &Recorder, stop: &StopSignal, event: Event) {
    let now = recorder.now();
    match event {
        Event::Pointer(pointer) => match pointer {
            PointerEvent::Motion(motion) => {
                let (x, y) = recorder.relative_position((motion.dx(), motion.dy()));
                recorder.on_mouse_move(x, y, now);
            }
            PointerEvent::Button(button) => {
                let pressed = button.button_state() == ButtonState::Pressed;
                // La posición acumulada con los deltas de libinput es la fuente de
                // verdad: XQueryPointer en Wayland devuelve valores congelados de
                // XWayland y machacaba la pista en cada clic.
                let (x, y) = recorder.last_position();
                recorder.on_button(
                    MouseButton::from_evdev_code(button.button()),
                    pressed,
                    x,
                    y,
                    now,
                );
            }
            // Los dispositivos absolutos (tabletas) se omiten en esta versión.
            PointerEvent::MotionAbsolute(_) => {}
            PointerEvent::ScrollWheel(scroll) => {
                let delta = (
                    scroll.scroll_value_v120(Axis::Horizontal) / 120.0,
                    scroll.scroll_value_v120(Axis::Vertical) / 120.0,
                );
                recorder.on_wheel(round_wheel(delta.0), round_wheel(delta.1), now);
            }
            _ => {}
        },
        Event::Keyboard(input::event::keyboard::KeyboardEvent::Key(key)) => {
            let pressed = key.key_state() == KeyState::Pressed;
            let code = key.key();
            let label = evdev_key_label(code);
            let stop_requested;
            let modifiers = {
                let mut key_state = recorder.lock_key_state();
                if key_state.modifiers_mut().update_evdev(code, pressed) || !pressed {
                    return;
                }
                stop_requested = label == STOP_KEY_LABEL && !key_state.modifiers().any();
                key_state.modifiers().names()
            };
            if stop_requested {
                // Guarda y pide la parada: el hilo termina su bucle y la ventana
                // (o la terminal) se cierra por la vía normal, sin exit() aquí.
                stop.request_stop(recorder, "tecla de parada F10");
                return;
            }
            recorder.on_non_modifier_key(label, modifiers, now);
        }
        _ => {}
    }
}

fn round_wheel(value: f64) -> i64 {
    if value.is_finite() {
        value.round() as i64
    } else {
        0
    }
}

/// `poll(2)` sobre el descriptor de libinput para no consumir CPU en espera.
fn wait_for_input(fd: std::os::fd::RawFd, timeout: Duration) -> bool {
    let mut poll_fd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `poll_fd` es válido durante toda la llamada y nfds es 1.
    let ready = unsafe { libc::poll(&mut poll_fd, 1, timeout.as_millis() as libc::c_int) };
    ready > 0 && (poll_fd.revents & libc::POLLIN) != 0
}

#[derive(Clone, Default)]
struct EvdevInterface {
    opened: Arc<Mutex<Vec<PathBuf>>>,
}

impl EvdevInterface {
    fn opened_count(&self) -> usize {
        self.opened.lock().map(|opened| opened.len()).unwrap_or(0)
    }
}

impl LibinputInterface for EvdevInterface {
    fn open_restricted(&mut self, path: &Path, flags: i32) -> Result<OwnedFd, i32> {
        let access = flags & libc::O_ACCMODE;
        let file = std::fs::OpenOptions::new()
            .custom_flags(flags)
            .read(access == libc::O_RDONLY || access == libc::O_RDWR)
            .write(access == libc::O_WRONLY || access == libc::O_RDWR)
            .open(path)
            .map_err(|error| error.raw_os_error().unwrap_or(-1))?;
        if let Ok(mut opened) = self.opened.lock() {
            opened.push(path.to_owned());
        }
        Ok(file.into())
    }

    fn close_restricted(&mut self, fd: OwnedFd) {
        drop(File::from(fd));
    }
}

pub fn desktop_session() -> String {
    let kind = std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "desconocido".to_owned());
    let desktop = std::env::var("XDG_CURRENT_DESKTOP")
        .or_else(|_| std::env::var("DESKTOP_SESSION"))
        .unwrap_or_default();
    if desktop.is_empty() {
        kind
    } else {
        format!("{kind} ({desktop})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redondeo_de_rueda() {
        assert_eq!(round_wheel(15.0), 15);
        assert_eq!(round_wheel(-15.0), -15);
        assert_eq!(round_wheel(f64::NAN), 0);
    }
}
