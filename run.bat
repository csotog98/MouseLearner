@echo off
REM Compila solo si hay cambios y abre el registrador (Windows).
REM
REM Uso: run.bat [--gui ^| --cli] [--sin-video] [--sin-transcripcion] [--analizar ^<carpeta^>]
REM   Sin argumentos (doble clic) abre la ventana gráfica sin consola a la vista.
REM   Con argumentos se ejecuta en esta misma consola, que es donde se ve la
REM   salida de --cli y --analizar.
setlocal
cd /d "%~dp0"

where cargo >nul 2>nul
if errorlevel 1 goto sincargo

cargo build --release --quiet
if errorlevel 1 goto fallo

if "%~1"=="" goto ventana
"target\release\registrador_eventos.exe" %*
exit /b %errorlevel%

:ventana
REM Start-Process con -WindowStyle Hidden: la ventana gráfica sale sola, sin una
REM consola negra detrás que se cerraría al pulsar cualquier tecla.
powershell -NoProfile -Command "Start-Process -FilePath 'target\release\registrador_eventos.exe' -ArgumentList '--gui' -WindowStyle Hidden"
exit /b 0

:sincargo
if not exist "target\release\registrador_eventos.exe" (
  echo Falta cargo y no hay binario compilado en target\release\registrador_eventos.exe
  pause
  exit /b 1
)
if "%~1"=="" (
  powershell -NoProfile -Command "Start-Process -FilePath 'target\release\registrador_eventos.exe' -ArgumentList '--gui' -WindowStyle Hidden"
  exit /b 0
)
"target\release\registrador_eventos.exe" %*
exit /b %errorlevel%

:fallo
echo.
echo No se pudo compilar.
echo Si la ventana del registrador esta abierta, cierrala y vuelve a intentarlo:
echo Windows bloquea el .exe mientras se ejecuta y no deja reemplazarlo.
pause
exit /b 1
