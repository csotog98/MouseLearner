//! Backend multiplataforma basado en `rdev` (Windows, macOS y X11 en Linux).

use rdev::EventType;

use crate::model::{MouseButton, rdev_key_label};
use crate::recorder::{Recorder, StopSignal};

/// Tecla de parada cuando `rdev` está capturando (la tecla no llega a las aplicaciones).
pub const STOP_KEY: rdev::Key = rdev::Key::F10;

pub fn cursor_position() -> Option<(f64, f64)> {
    #[cfg(target_os = "linux")]
    std::env::var_os("DISPLAY")?;

    use mouse_position::mouse_position::Mouse;

    match Mouse::get_mouse_position() {
        Mouse::Position { x, y } => Some((f64::from(x), f64::from(y))),
        Mouse::Error => None,
    }
}

pub fn handle_event(recorder: &Recorder, stop: Option<&StopSignal>, event: rdev::Event) {
    let now = recorder.now();
    match event.event_type {
        EventType::MouseMove { x, y } => recorder.on_mouse_move(x, y, now),
        EventType::ButtonPress(button) => {
            let (x, y) = position_or_last(recorder);
            recorder.on_button(MouseButton::from(button), true, x, y, now);
        }
        EventType::ButtonRelease(button) => {
            let (x, y) = position_or_last(recorder);
            recorder.on_button(MouseButton::from(button), false, x, y, now);
        }
        EventType::KeyPress(key) => {
            let is_stop;
            let modifiers = {
                let mut key_state = recorder.lock_key_state();
                if key_state.modifiers_mut().update_rdev(key, true) {
                    return;
                }
                // XRecord no puede ocultar la tecla: el programa termina justo después de ella.
                is_stop = key == STOP_KEY && !key_state.modifiers().any();
                key_state.modifiers().names()
            };
            if is_stop {
                match stop {
                    // Ventana: guarda y pide la parada; la interfaz cierra por la vía limpia.
                    Some(stop) => stop.request_stop(recorder, "tecla de parada F10"),
                    // Terminal X11: nadie sondea la señal, toca salir aquí mismo.
                    None => recorder.finish("tecla de parada F10"),
                }
                return;
            }
            recorder.on_non_modifier_key(rdev_key_label(key), modifiers, now);
        }
        EventType::KeyRelease(key) => {
            recorder
                .lock_key_state()
                .modifiers_mut()
                .update_rdev(key, false);
        }
        EventType::Wheel { delta_x, delta_y } => recorder.on_wheel(delta_x, delta_y, now),
    }
}

fn position_or_last(recorder: &Recorder) -> (f64, f64) {
    cursor_position().unwrap_or_else(|| recorder.last_position())
}

pub fn start(
    recorder: std::sync::Arc<Recorder>,
    stop: Option<std::sync::Arc<StopSignal>>,
) -> Result<(), rdev::ListenError> {
    rdev::listen(move |event| handle_event(&recorder, stop.as_deref(), event))
}
