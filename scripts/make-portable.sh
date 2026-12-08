#!/usr/bin/env bash
# Genera el paquete portable completo: ejecutable + ffmpeg/ffprobe + whisper-cli +
# modelo ggml. Sin instalar nada en el sistema de destino.
#
# Uso: ./scripts/make-portable.sh [windows|linux|macos] [version]
#   Opciones por entorno:
#     SIN_MODELO=1        no descarga ggml-base.bin (~150 MB)
#     WHISPER_TAG=v1.8.4  fija la release de whisper.cpp (si no, la última)
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

# --- Funciones ---------------------------------------------------------------
descargar_ffmpeg_linux() {
  echo "==> Descargando ffmpeg estático (johnvansickle)..."
  local tmp; tmp="$(mktemp -d)"
  curl -fsSL -o "$tmp/ffmpeg.tar.xz" \
    "https://johnvansickle.com/ffmpeg/releases/ffmpeg-release-amd64-static.tar.xz"
  tar -xf "$tmp/ffmpeg.tar.xz" -C "$tmp"
  cp "$tmp"/ffmpeg-*-static/ffmpeg "$tmp"/ffmpeg-*-static/ffprobe "$BIN/"
  chmod +x "$BIN/ffmpeg" "$BIN/ffprobe"
  rm -rf "$tmp"
}

descargar_ffmpeg_macos() {
  echo "==> Descargando ffmpeg estático (evermeet)..."
  local tmp; tmp="$(mktemp -d)"
  if curl -fsSL -o "$tmp/ffmpeg.zip" "https://evermeet.cx/ffmpeg/getrelease/ffmpeg/zip" \
     && curl -fsSL -o "$tmp/ffprobe.zip" "https://evermeet.cx/ffmpeg/getrelease/ffprobe/zip"; then
    unzip -o -q "$tmp/ffmpeg.zip" -d "$BIN"
    unzip -o -q "$tmp/ffprobe.zip" -d "$BIN"
    chmod +x "$BIN/ffmpeg" "$BIN/ffprobe"
  else
    echo "    descarga directa no disponible; se copia ffmpeg del sistema si existe"
    command -v ffmpeg >/dev/null && cp "$(command -v ffmpeg)" "$BIN/ffmpeg" || true
    command -v ffprobe >/dev/null && cp "$(command -v ffprobe)" "$BIN/ffprobe" || true
  fi
  rm -rf "$tmp"
}

construir_whisper() {
  if [ -x "$BIN/whisper-cli" ]; then return; fi
  if ! command -v cmake >/dev/null || ! { command -v make >/dev/null || command -v ninja >/dev/null; }; then
    echo "    AVISO: sin cmake/make no se puede compilar whisper.cpp; el paquete irá sin transcripción"
    return
  fi
  echo "==> Compilando whisper.cpp (puede tardar unos minutos)..."
  local tmp; tmp="$(mktemp -d)"
  git clone --depth 1 "https://github.com/ggml-org/whisper.cpp" "$tmp/whisper.cpp"
  cmake -S "$tmp/whisper.cpp" -B "$tmp/build" -DCMAKE_BUILD_TYPE=Release \
        -DWHISPER_BUILD_EXAMPLES=ON -DWHISPER_BUILD_TESTS=OFF >/dev/null
  cmake --build "$tmp/build" --config Release -j"$(nproc 2>/dev/null || sysctl -n hw.ncpu)" >/dev/null
  local encontrado; encontrado="$(find "$tmp/build" -type f -name "whisper-cli" | head -1)"
  if [ -z "$encontrado" ]; then
    echo "    AVISO: no se generó whisper-cli"
  else
    cp "$encontrado" "$BIN/whisper-cli"
    chmod +x "$BIN/whisper-cli"
    find "$tmp/build" -type f \( -name "*.so*" -o -name "*.dylib" \) -exec cp {} "$BIN/" \; 2>/dev/null || true
  fi
  rm -rf "$tmp"
}

# --- Detección de plataforma -------------------------------------------------
UNAME="$(uname -s)"
PLATFORM="${1:-}"
if [ -z "$PLATFORM" ]; then
  case "$UNAME" in
    MINGW*|MSYS*|CYGWIN*) PLATFORM="windows" ;;
    Linux*)  PLATFORM="linux" ;;
    Darwin*) PLATFORM="macos" ;;
    *) echo "Plataforma desconocida: $UNAME"; exit 1 ;;
  esac
fi
VERSION="${2:-$(date +%Y%m%d)}"
OUT="dist/registrador-eventos-${PLATFORM}-${VERSION}"
BIN="$OUT/bin"
MODELS="$OUT/models"
ZIP="dist/registrador-eventos-${PLATFORM}-${VERSION}.zip"

echo "==> Plataforma: $PLATFORM (versión $VERSION)"
echo "==> Compilando release..."
cargo build --release
if [ -f "target/release/registrador_eventos.exe" ]; then
  EXE="target/release/registrador_eventos.exe"
else
  EXE="target/release/registrador_eventos"
fi
[ -f "$EXE" ] || { echo "No se encontró el binario compilado"; exit 1; }

echo "==> Montando $OUT ..."
rm -rf "$OUT" "$ZIP"
mkdir -p "$BIN" "$MODELS"
cp "$EXE" "$OUT/"

# --- Dependencias externas ---------------------------------------------------
case "$PLATFORM" in
  windows)
    POWERSHELL="$(command -v powershell.exe || command -v pwsh || true)"
    [ -n "$POWERSHELL" ] || { echo "Se necesita PowerShell para preparar el paquete Windows"; exit 1; }
    DEST_WIN="$(cygpath -w "$BIN" 2>/dev/null || echo "$BIN")"
    MOD_WIN="$(cygpath -w "$MODELS" 2>/dev/null || echo "$MODELS")"
    ARGS=(-NoProfile -ExecutionPolicy Bypass -File scripts/get-deps.ps1 -Dest "$DEST_WIN" -Models "$MOD_WIN")
    [ "${SIN_MODELO:-0}" = "1" ] || ARGS+=(-ConModelo)
    [ -z "${WHISPER_TAG:-}" ] || ARGS+=(-WhisperTag "$WHISPER_TAG")
    "$POWERSHELL" "${ARGS[@]}"
    ;;
  linux)
    descargar_ffmpeg_linux
    construir_whisper
    ;;
  macos)
    descargar_ffmpeg_macos
    construir_whisper
    ;;
esac

# --- Modelo ggml (linux/macos; en Windows lo hace get-deps.ps1) ---------------
if [ "${SIN_MODELO:-0}" != "1" ] && [ "$PLATFORM" != "windows" ]; then
  echo "==> Descargando modelo ggml-base.bin..."
  curl -fsSL -o "$MODELS/ggml-base.bin" \
    "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.bin"
fi

# --- Empaquetado -------------------------------------------------------------
mkdir -p dist
echo "==> Creando $ZIP ..."
if command -v zip >/dev/null; then
  zip -r -q "$ZIP" "$OUT"
else
  ZIP="${ZIP%.zip}.tar.gz"
  tar -czf "$ZIP" "$OUT"
fi

echo ""
echo "==> Paquete listo: $ZIP"
find "$OUT" -maxdepth 2 -mindepth 1 | sed 's/^/    /'
