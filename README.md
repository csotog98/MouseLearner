# registrador_eventos

Grabador global de ratón y teclado, sincronizado con un reloj monotónico común
(`std::time::Instant`) y con salida JSON.

## Por qué la primera versión no grababa nada

El JSON con un único `backspace` era el síntoma de usar `rdev` 0.5.3 en una sesión
**Wayland**: `rdev` captura mediante XRecord (X11), así que solo ve clientes
XWayland. KDE Plasma ejecuta las aplicaciones en Wayland nativo y los eventos no
llegan a XRecord.

Además, el entorno donde se ejecutó la prueba no expone `/dev/input`, por lo que
ningún backend basado en evdev puede abrir dispositivos. El programa ahora lo
detecta y lo explica en consola y en el propio JSON.

La selección actual es:

| Plataforma | Backend |
|---|---|
| Linux Wayland | libinput/evdev (lee `/dev/input` directamente) |
| Linux X11 | rdev/XRecord |
| Windows | rdev (hooks Win32) |
| macOS | rdev (CGEventTap) + sondeo durante arrastre |

## Requisitos en Linux

El usuario debe poder leer `/dev/input/event*`:

```bash
sudo usermod -aG input "$USER"
# Cierra la sesión y vuelve a entrar para aplicar el grupo
```

Paquetes de compilación (el crate `input` enlaza con libinput):

```bash
# Debian/Ubuntu
sudo apt install libinput-dev libudev-dev libx11-dev libxtst-dev pkg-config
# Arch
sudo pacman -S libinput libx11 libxtst
# Fedora
sudo dnf install libinput-devel libudev-devel libX11-devel libXtst-devel pkgconf-pkg-config
```

Si se ejecuta dentro de un contenedor o sandbox sin `/dev/input`, la captura es
imposible: no hay dispositivos que leer. En ese caso hay que ejecutar el binario
en el host o exponer los dispositivos:

```bash
docker run --device /dev/input ...
```

No se recomienda ejecutar todo como `root`; si se hace con `sudo`, el programa
intenta devolver el JSON al usuario real.

### Wayland

- La posición se reconstruye sumando los deltas de libinput (los acelerados, los
  mismos que aplica el compositor). XQueryPointer en Wayland/XWayland devuelve
  valores congelados de XWayland, así que ya no se usa en cada clic: solo como
  ancla inicial aproximada.
- El origen es aproximado: el ancla inicial puede venir desviada de XWayland y
  los deltas con aceleración no son píxeles exactos.
- Las coordenadas se acotan al área unión de los monitores detectados
  (`kscreen-doctor` en KDE, `xrandr` en X11), con lo que varios monitores —
  incluso en posiciones negativas— quedan dentro del área. El layout se registra
  en `environment` (`monitor: …`, `área_captura: …`).
- `F10` lo captura libinput; `Ctrl+C` lo captura el manejador de señales.

## Uso

```bash
cargo run --release
# Detener: F10 o Ctrl+C
cat output/1/session_events.json   # cada sesión va a su carpeta: output/1, output/2, …
```

Cada sesión además graba el audio del PC en `audio-pc.mp3` (Linux/Windows;
macOS no permite capturar el audio del sistema) y, con `whisper.cpp` instalado
y un modelo ggml en `~/.cache/whisper/`, el micro en `audio-micro.wav`, que se
transcribe con marcas de tiempo relativas al inicio de la sesión (campo
`transcripcion` del JSON).
Ejemplo del modelo:

```bash
curl -L --create-dirs -o ~/.cache/whisper/ggml-base.bin \
    https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.bin
```

También hay ventana gráfica:

```bash
cargo run --release -- --gui
```

Sin argumentos, el modo se elige solo: lanzado desde una terminal arranca en
modo texto; con doble clic abre la ventana (`--gui` y `--cli` lo fuerzan).

## Ventana gráfica y doble clic

`registrador-eventos.desktop` abre la ventana desde el Escritorio o el menú de
aplicaciones:

```bash
cp registrador-eventos.desktop ~/Desktop/
chmod +x ~/Desktop/registrador-eventos.desktop
cp registrador-eventos.desktop ~/.local/share/applications/
```

La primera vez, Plasma preguntará si confías en el lanzador: acepta. En la
ventana se inicia y detiene la grabación con botones, se ven la duración, el
contador y los últimos eventos, y se abre la carpeta del JSON al guardar.
Cerrar la ventana durante la grabación guarda la sesión automáticamente (F10
guarda y cierra el programa entero). El `Exec` apunta a
`target/release/registrador_eventos`: si ejecutas `cargo clean`, recompila.

## Formato

El archivo incluye metadatos de entorno y eventos normalizados:

```json
{
  "version": 1,
  "started_at_unix_ms": 1796348931611,
  "duration_ms": 1200,
  "capture_backend": "libinput",
  "environment": ["servidor_grafico: wayland", "sesion_escritorio: wayland (KDE)"],
  "events": [
    { "type": "mouse_down", "timestamp_ms": 120, "x": 400.0, "y": 300.0, "button": "left" },
    { "type": "mouse_move", "timestamp_ms": 140, "x": 412.0, "y": 305.0 },
    { "type": "mouse_up", "timestamp_ms": 200, "x": 430.0, "y": 320.0, "button": "left", "gesture": "drag" },
    { "type": "drag", "timestamp_ms": 200, "button": "left", "start_x": 400.0, "start_y": 300.0, "end_x": 430.0, "end_y": 320.0, "distance_px": 36.06, "duration_ms": 80 }
  ]
}
```

- Movimiento solo durante arrastre y como máximo a ~60 Hz.
- `mouse_up.gesture` distingue `click` de `drag` con umbral de 5 px.
- `drag` es un resumen derivado que se emite después de `mouse_up`.
- Las teclas son posiciones físicas QWERTY; los modificadores activos van en
  `modifiers`.
- `environment` y `capture_backend` permiten diagnosticar por qué no hay eventos.

## Diagnóstico

Si `events` está vacío:

1. Comprueba la línea `Backend:` al arrancar.
2. Revisa `environment` en el JSON.
3. En Linux comprueba `ls -l /dev/input/event*` y que tu usuario esté en `input`.
4. En macOS concede permiso de Accesibilidad al binario/terminal.
5. En un contenedor, ejecuta en el host o pasa `/dev/input`.

## Límites conocidos

- `rdev` 0.5.3 en macOS no reporta el botón central; izquierdo y derecho sí.
- El log contiene teclas pulsadas; puede incluir datos sensibles. No escribas
  contraseñas durante la grabación.
