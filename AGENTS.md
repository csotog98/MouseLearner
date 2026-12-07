# AGENTS.md — Registrador de eventos

Graba ratón y teclado en JSON y, opcionalmente, la pantalla con audio
(sistema + micro) en MP4 sincronizado. Rust + egui/eframe.

## Comandos

- `cargo test` — todos los tests deben estar en verde antes de commitear.
  Los tests usan rutas temporales y NO deben crear nada en `output/`.
- `cargo build --release` — el `.desktop` lanza `target/release/registrador_eventos`;
  tras cambiar código hay que reconstruirlo para probar la GUI.
- Prueba rápida de CLI: `./target/release/registrador_eventos --cli --sin-video`
  (se detiene con Ctrl+C; guarda y sale).

## Estructura

- `src/main.rs` — arranque, modos CLI/GUI, diagnóstico del entorno
- `src/recorder.rs` — núcleo de sesión; `allocate_session_dir` numera las salidas
- `src/video.rs` — grabación MP4: ffmpeg (X11/Win/macOS), gpu-screen-recorder (Wayland; una instancia por monitor + composición `xstack`)
- `src/transcripcion.rs` — micro a WAV + transcripción con whisper.cpp (`transcripcion.json` + campo en el JSON)
- `src/gestos.rs` — gestos del ratón (círculo, recuadro, zigzag h/v/diagonal, quieto, clic, arrastre) → `acciones_detectadas.json`; `--analizar <carpeta>` lo recalcula sin volver a grabar (así se afinan umbrales contra grabaciones reales)
- `src/linux_backend.rs` — captura de entrada con libinput en Wayland
- `src/rdev_backend.rs` — captura X11 (XRecord)
- `src/gui.rs` — ventana (eframe); `src/model.rs` — tipos del JSON
- `output/<n>/` — salidas de cada sesión (JSON, MP4, logs, `acciones_detectadas.json`), ignoradas por git

## Convenciones y notas

- **Git: NUNCA ejecutar ninguna operación de git** (add, commit, push,
  checkout, stash, reset…). El usuario gestiona git manualmente; solo se
  permiten lecturas puntuales (status/diff/log) si son imprescindibles para
  investigar, y jamás cambios de estado.
- Wayland/KDE: el portal de captura solo admite una fuente por sesión
  (un monitor); con `-restore-portal-session` las siguientes sesiones no
  preguntan. Requiere `gpu-screen-recorder` instalado.
- El recorrido del ratón se muestrea siempre (no solo al arrastrar): sin esos
  puntos no hay reconocimiento de gestos. El análisis es geometría pura, así
  que es igual en Linux, Windows y macOS; lo que cambia por plataforma es el
  layout de pantallas (`gestos::pantallas_actuales`, solo Linux por ahora).
- Al editar `config.toml` de Vibe o ficheros del proyecto: leer antes, cambiar
  lo mínimo, y no tocar `session_events` históricos.
