#!/usr/bin/env bash
# Compila solo si hay cambios y abre el registrador (Linux y macOS).
#
# Uso: ./run.sh [--gui | --cli] [--sin-video] [--sin-transcripcion] [--analizar <carpeta>]
#   Sin argumentos abre la ventana (útil con doble clic, que sí da terminal).
#   Cargo no recompila nada si no ha cambiado el código: comprobarlo cuesta
#   décimas de segundo, así que este script es también el arranque «de diario».
set -euo pipefail

cd "$(dirname "$0")"

if [ "$#" -eq 0 ]; then
  set -- --gui
fi

# Abierto con doble clic (macOS) el PATH puede no incluir cargo.
if ! command -v cargo >/dev/null 2>&1 && [ -x "$HOME/.cargo/bin/cargo" ]; then
  PATH="$HOME/.cargo/bin:$PATH"
fi

EXE=target/release/registrador_eventos
[ -f "$EXE.exe" ] && EXE="$EXE.exe"

if command -v cargo >/dev/null 2>&1; then
  if ! cargo build --release --quiet; then
    echo "No se pudo compilar el ejecutable." >&2
    exit 1
  fi
elif [ ! -f "$EXE" ]; then
  echo "Falta cargo y no hay binario compilado en $EXE" >&2
  exit 1
fi

exec "$EXE" "$@"
