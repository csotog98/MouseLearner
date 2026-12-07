use std::time::{Duration, Instant};

use crate::model::{DRAG_THRESHOLD_PX, Gesture, Modifiers, MouseButton, RecordedEvent, SessionLog};
use crate::recorder::Recorder;

fn recorder() -> Recorder {
    // Ruta temporal: `new` ahora crea carpeta de sesión real, y los tests no
    // deben dejar huella en output/ del proyecto.
    let path = std::env::temp_dir().join(format!(
        "registrador-tests-{}-{}.json",
        std::process::id(),
        Instant::now().elapsed().as_nanos()
    ));
    Recorder::with_output_path("test", vec!["servidor_grafico: test".to_owned()], path)
}

fn click(recorder: &Recorder, from: (f64, f64), to: (f64, f64)) -> SessionLog {
    let start = Instant::now();
    recorder.on_button(MouseButton::Left, true, from.0, from.1, start);
    recorder.on_button(
        MouseButton::Left,
        false,
        to.0,
        to.1,
        start + Duration::from_millis(40),
    );
    recorder.snapshot()
}

#[test]
fn un_clic_corto_no_es_un_arrastre() {
    let recorder = recorder();
    let log = click(&recorder, (100.0, 100.0), (104.0, 103.0));

    assert_eq!(log.events.len(), 2);
    assert!(matches!(log.events[0], RecordedEvent::MouseDown { .. }));
    match &log.events[1] {
        RecordedEvent::MouseUp { gesture, .. } => assert_eq!(*gesture, Gesture::Click),
        other => panic!("se esperaba MouseUp, se obtuvo {other:?}"),
    }
    assert!(
        !log.events
            .iter()
            .any(|event| matches!(event, RecordedEvent::Drag { .. }))
    );
    assert_eq!(log.capture_backend, "test");
    assert_eq!(log.version, 1);
}

#[test]
fn un_arrastre_se_muestrea_y_se_resume() {
    let recorder = recorder();
    let start = Instant::now();
    recorder.on_button(MouseButton::Left, true, 10.0, 10.0, start);
    recorder.on_mouse_move(20.0, 10.0, start + Duration::from_millis(10));
    recorder.on_mouse_move(30.0, 10.0, start + Duration::from_millis(20));
    recorder.on_button(
        MouseButton::Left,
        false,
        40.0,
        10.0,
        start + Duration::from_millis(30),
    );

    let log = recorder.snapshot();
    assert_eq!(log.events.len(), 4);
    assert_eq!(DRAG_THRESHOLD_PX, 5.0);

    match &log.events[1] {
        RecordedEvent::MouseMove { x, .. } => assert_eq!(*x, 20.0),
        other => panic!("se esperaba MouseMove, se obtuvo {other:?}"),
    }
    match &log.events[2] {
        RecordedEvent::MouseUp { gesture, .. } => assert_eq!(*gesture, Gesture::Drag),
        other => panic!("se esperaba MouseUp, se obtuvo {other:?}"),
    }
    match &log.events[3] {
        RecordedEvent::Drag {
            start_x,
            end_x,
            distance_px,
            duration_ms,
            ..
        } => {
            assert_eq!(*start_x, 10.0);
            assert_eq!(*end_x, 40.0);
            assert_eq!(*distance_px, 30.0);
            assert_eq!(*duration_ms, 30);
        }
        other => panic!("se esperaba Drag, se obtuvo {other:?}"),
    }

    let value = serde_json::to_value(&log).unwrap();
    assert_eq!(value["events"][3]["type"], "drag");
    assert_eq!(value["events"][3]["button"], "left");
    assert_eq!(value["events"][3]["distance_px"], 30.0);
}

#[test]
fn la_posicion_relativa_acumula_deltas() {
    let recorder = recorder();
    recorder.set_last_position(100.0, 200.0);
    assert_eq!(recorder.relative_position((10.0, -5.0)), (110.0, 195.0));
    assert_eq!(recorder.relative_position((2.0, 3.0)), (112.0, 198.0));
}

#[test]
fn la_rueda_se_guarda_con_deltas_enteros() {
    let recorder = recorder();
    let start = Instant::now();
    recorder.on_wheel(0, 15, start);
    recorder.on_wheel(0, 0, start);

    let log = recorder.snapshot();
    assert_eq!(log.events.len(), 1);
    match &log.events[0] {
        RecordedEvent::Wheel { delta_y, .. } => assert_eq!(*delta_y, 15),
        other => panic!("se esperaba Wheel, se obtuvo {other:?}"),
    }
}

#[test]
fn el_json_tiene_el_esquema_esperado() {
    let recorder = recorder();
    let _ = click(&recorder, (1.0, 2.0), (3.0, 4.0));
    let value = serde_json::to_value(recorder.snapshot()).unwrap();

    assert_eq!(value["version"], 1);
    assert_eq!(value["capture_backend"], "test");
    assert_eq!(value["events"][0]["type"], "mouse_down");
    assert_eq!(value["events"][0]["button"], "left");
    assert_eq!(value["events"][0]["x"], 1.0);
    assert_eq!(value["events"][1]["type"], "mouse_up");
    assert_eq!(value["events"][1]["gesture"], "click");
}

#[test]
fn los_modificadores_forman_atajos() {
    let mut modifiers = Modifiers::default();
    assert!(modifiers.update_rdev(rdev::Key::ControlLeft, true));
    assert!(modifiers.update_rdev(rdev::Key::ShiftLeft, true));
    assert!(!modifiers.update_rdev(rdev::Key::KeyC, true));
    assert_eq!(modifiers.names(), ["ctrl", "shift"]);
    modifiers.update_rdev(rdev::Key::ControlLeft, false);
    modifiers.update_rdev(rdev::Key::ShiftLeft, false);
    assert!(!modifiers.any());
}

#[test]
fn los_eventos_se_describen_para_la_interfaz() {
    use crate::gui::describe_event;

    assert_eq!(
        describe_event(&RecordedEvent::KeyPress {
            timestamp_ms: 1_234,
            key: "h".to_owned(),
            modifiers: vec!["ctrl", "shift"],
        }),
        "[   1.2 s] tecla ctrl+shift + h"
    );
    assert_eq!(
        describe_event(&RecordedEvent::MouseUp {
            timestamp_ms: 200,
            x: 1.0,
            y: 2.0,
            button: MouseButton::Left,
            gesture: Gesture::Click,
        }),
        "[   0.2 s] left soltado en (1, 2) · click"
    );
    assert_eq!(
        describe_event(&RecordedEvent::Drag {
            timestamp_ms: 2_000,
            button: MouseButton::Right,
            start_x: 0.0,
            start_y: 0.0,
            end_x: 10.0,
            end_y: 0.0,
            distance_px: 10.0,
            duration_ms: 250,
        }),
        "[   2.0 s] arrastre con right: desde (0, 0) hasta (10, 0), 10 px en 250 ms"
    );
}

#[test]
fn guardar_sin_salir_del_proceso_es_idempotente() {
    // Escribe en un temporal para no tocar el session_events.json real.
    let path = std::env::temp_dir().join("registrador-eventos-prueba-idempotente.json");
    let recorder = Recorder::with_output_path("test", Vec::new(), path);
    let _ = click(&recorder, (0.0, 0.0), (3.0, 0.0));

    let outcome = recorder.save("test").expect("el primer guardado debe ir bien");
    assert_eq!(outcome.event_count, 2);
    assert_eq!(
        outcome.path.file_name().unwrap(),
        "registrador-eventos-prueba-idempotente.json"
    );

    assert!(recorder.save("segundo intento").is_err());
}

#[test]
fn las_coordenadas_se_acotan_al_area_de_los_monitores() {
    let path = std::env::temp_dir().join("registrador-eventos-prueba-acotado.json");
    let mut recorder = Recorder::with_output_path("test", Vec::new(), path);
    recorder.set_bounds(Some((0.0, 0.0, 5120.0, 1440.0)));

    // El ancla inicial se acota al área de los monitores.
    recorder.set_last_position(-5.0, 2000.0);
    assert_eq!(recorder.last_position(), (0.0, 1440.0));

    // Los deltas acumulados no se salen del área unión al llegar al borde…
    assert_eq!(recorder.relative_position((-10.0, 10.0)), (0.0, 1440.0));
    // …y se recuperan en cuanto vuelves a mover dentro.
    assert_eq!(recorder.relative_position((10.0, -10.0)), (10.0, 1430.0));

    // Un clic con coordenadas imposibles tampoco rompe la pista.
    recorder.on_button(MouseButton::Left, true, -100.0, -100.0, Instant::now());
    assert_eq!(recorder.last_position(), (0.0, 0.0));
}

#[test]
fn cada_sesion_graba_en_una_carpeta_numerada_nueva() {
    use crate::recorder::allocate_session_dir;
    let base = std::env::temp_dir().join(format!("registrador-sesiones-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);

    let primera = allocate_session_dir(&base);
    assert_eq!(primera, base.join("output").join("1"));
    assert!(primera.is_dir());

    let segunda = allocate_session_dir(&base);
    assert_eq!(segunda, base.join("output").join("2"));

    // Las carpetas no numéricas no cuentan; tras un hueco alto, sigue el máximo.
    std::fs::create_dir_all(base.join("output").join("viejo")).unwrap();
    assert_eq!(allocate_session_dir(&base), base.join("output").join("3"));
    std::fs::create_dir_all(base.join("output").join("7")).unwrap();
    assert_eq!(allocate_session_dir(&base), base.join("output").join("8"));

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn si_output_no_se_puede_crear_la_sesion_va_a_la_base() {
    use crate::recorder::allocate_session_dir;
    let base = std::env::temp_dir().join(format!("registrador-sesiones2-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    // Un fichero ocupa el lugar de la carpeta output: sin carpeta de sesión,
    // la sesión debe poder guardarse igualmente en la base.
    std::fs::write(base.join("output"), b"ocupa el lugar de la carpeta").unwrap();
    assert_eq!(allocate_session_dir(&base), base);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn marcar_inicio_reinicia_el_reloj_de_la_sesion() {
    let path = std::env::temp_dir().join(format!("registrador-reloj-{}.json", std::process::id()));
    let recorder = Recorder::with_output_path("test", Vec::new(), path);
    std::thread::sleep(Duration::from_millis(50));
    // Antes de pulsar «Iniciar grabación» el reloj corre desde la creación…
    assert!(recorder.elapsed_ms() >= 50);
    // …y al pulsarlo vuelve a cero (lo que ve el timer y usan los eventos).
    recorder.marcar_inicio();
    assert!(recorder.elapsed_ms() < 30, "el reloj no volvió a cero");
    assert!(recorder.timestamp_ms(Instant::now()) < 30);
}

#[test]
fn el_recorrido_se_muestrea_tambien_sin_boton_pulsado() {
    let recorder = recorder();
    let start = Instant::now();
    recorder.on_mouse_move(100.0, 100.0, start);
    recorder.on_mouse_move(140.0, 100.0, start + Duration::from_millis(20));
    recorder.on_mouse_move(180.0, 100.0, start + Duration::from_millis(40));

    let log = recorder.snapshot();
    let movimientos: Vec<&RecordedEvent> = log
        .events
        .iter()
        .filter(|evento| matches!(evento, RecordedEvent::MouseMove { .. }))
        .collect();
    assert_eq!(movimientos.len(), 3, "eventos: {:?}", log.events);
}

#[test]
fn el_temblor_del_raton_no_llena_el_json_de_puntos() {
    let recorder = recorder();
    let start = Instant::now();
    recorder.on_mouse_move(100.0, 100.0, start);
    // Un píxel de temblor: no aporta geometría y no debe guardarse.
    recorder.on_mouse_move(101.0, 100.0, start + Duration::from_millis(20));
    recorder.on_mouse_move(100.5, 100.5, start + Duration::from_millis(40));

    let log = recorder.snapshot();
    assert_eq!(log.events.len(), 1, "eventos: {:?}", log.events);
}

#[test]
fn guardar_escribe_las_acciones_detectadas_junto_a_la_sesion() {
    let recorder = recorder();
    let start = Instant::now();
    // Un círculo con el puntero: la acción esperada es `circulo`.
    for indice in 0..=90u64 {
        let angulo = (indice as f64 / 45.0) * std::f64::consts::TAU;
        recorder.on_mouse_move(
            600.0 + 100.0 * angulo.cos(),
            400.0 + 100.0 * angulo.sin(),
            start + Duration::from_millis(indice * 16),
        );
    }

    let outcome = recorder.save("prueba de guardado").unwrap();
    let acciones = outcome.path.with_file_name(crate::gestos::ARCHIVO);
    let texto = std::fs::read_to_string(&acciones)
        .unwrap_or_else(|error| panic!("no se leyó {}: {error}", acciones.display()));
    assert!(texto.contains("\"sesion\": "), "{texto}");
    assert!(texto.contains("\"tipo\": \"circulo\""), "{texto}");
    std::fs::remove_file(&outcome.path).ok();
    std::fs::remove_file(&acciones).ok();
}

#[test]
fn el_movimiento_relativo_de_libinput_se_guarda() {
    // El backend de Wayland acumula deltas con `relative_position` y luego llama
    // a `on_mouse_move`: si el punto se descarta por "no haber cambiado de
    // posición" no queda recorrido y ningún gesto se puede reconocer.
    let recorder = recorder();
    recorder.set_last_position(500.0, 500.0);
    let start = Instant::now();
    for paso in 1..=5 {
        let (x, y) = recorder.relative_position((10.0, 4.0));
        recorder.on_mouse_move(x, y, start + Duration::from_millis(paso * 20));
    }

    let log = recorder.snapshot();
    assert_eq!(log.events.len(), 5, "eventos: {:?}", log.events);
    match &log.events[4] {
        RecordedEvent::MouseMove { x, y, .. } => {
            assert_eq!((*x, *y), (550.0, 520.0));
        }
        other => panic!("se esperaba MouseMove, se obtuvo {other:?}"),
    }
}
