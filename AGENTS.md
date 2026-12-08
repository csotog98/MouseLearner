# AGENTS.md — Registrador de eventos

Graba ratón y teclado en JSON y, opcionalmente, la pantalla con audio
(sistema + micro) en MP4 sincronizado. Rust + egui/eframe.

## Comandos

- `cargo test` — todos los tests deben estar en verde antes de commitear.
  Los tests usan rutas temporales y NO deben crear nada en `output/`.
- `./run.sh` (Linux y macOS) y `run.bat` (Windows) — compilan en release solo si
  hay cambios y arrancan el programa; sin argumentos abren la ventana, con
  argumentos los pasan tal cual (p. ej. `./run.sh --analizar output/3`). Es la
  forma normal de probar la GUI sin escribir comandos distintos por sistema.
- `cargo build --release` — el binario es `target/release/registrador_eventos[.exe]`;
  tras cambiar código hay que reconstruirlo para probar la GUI.
- Prueba rápida de CLI: `./target/release/registrador_eventos --cli --sin-video`
  (se detiene con Ctrl+C; guarda y sale).
- `./scripts/make-portable.sh [windows|linux|macos] [version]` — deja en `dist/`
  el paquete portable (binario + `bin/` con ffmpeg/whisper + `models/` con el
  ggml) y su ZIP; en Windows delega las descargas en `scripts/get-deps.ps1`.
  `dist/` está ignorado por git.

## Estructura

- `src/main.rs` — arranque, modos CLI/GUI, diagnóstico del entorno
- `src/recorder.rs` — núcleo de sesión; `allocate_session_dir` numera las salidas
- `src/video.rs` — grabación MP4: ffmpeg (X11/Win/macOS), gpu-screen-recorder (Wayland; una instancia por monitor + composición `xstack`)
- `src/transcripcion.rs` — micro a WAV + transcripción con whisper.cpp (`transcripcion.json` + campo en el JSON)
- `src/gestos.rs` — gestos del ratón → `acciones_detectadas.json` + miniatura
  `acciones/<id>.png` recortada del MP4. Tipos: `circulo` (con `repeticiones`
  cuando se repasa la misma zona), `zigzag` (`horizontal`/`vertical`), `clic`
  (<500 ms), `doble_clic` y `arrastre` (todo lo demás, incluida una pulsación
  larga sin moverse; no hay acción de recuadro ni de quieto). `--analizar` con
  la carpeta de una sesión lo recalcula sin volver a grabar (así se afinan
  umbrales contra grabaciones reales)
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
  layout de pantallas (`gestos::pantallas_actuales`, solo Linux por ahora, así
  que fuera de Linux `pantallas` va vacío y los recortes parten de (0, 0)).
- Reglas de los gestos (todas en `Umbrales`, dentro de `acciones_detectadas.json`
  para que el resultado sea reproducible): el círculo exige giro siempre en el
  mismo sentido (`giro_consistente`), cierre del trazo (`circulo_cierre`) y más
  de `circulo_duracion_ms` (800 ms por defecto, contados tras fusionar las
  vueltas); los círculos seguidos que se solapan (15 % de margen) y son de
  tamaño parecido se funden en una acción con `repeticiones`, y la región
  fusionada no puede pasar del triple de una vuelta. Un clic es pulsar y soltar
  en el sitio en menos de `clic_max_ms`; el resto de pulsaciones es `arrastre`.
- Las miniaturas (`acciones/<id>.png`) se recortan del MP4 con `ffmpeg`: sin
  `ffmpeg` o sin vídeo no hay recorte, y eso no debe romper el guardado de la
  sesión (se avisa por consola y se sigue).
- Al editar `config.toml` de Vibe o ficheros del proyecto: leer antes, cambiar
  lo mínimo, y no tocar `session_events` históricos.
