# Descarga las dependencias externas del paquete portable en Windows.
# Uso: powershell -ExecutionPolicy Bypass -File scripts\get-deps.ps1 -Dest dist\...\bin -Models dist\...\models
param(
    [Parameter(Mandatory = $true)][string]$Dest,
    [string]$Models = "",
    [switch]$ConModelo,
    [string]$WhisperTag = ""   # p. ej. v1.8.4; vacío = última release con binarios
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

New-Item -ItemType Directory -Force -Path $Dest | Out-Null
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("registrador-deps-" + [guid]::NewGuid().ToString("N").Substring(0, 8))
New-Item -ItemType Directory -Force -Path $tmp | Out-Null

function Get-File($url, $out) {
    Write-Host "    descargando $(Split-Path $url -Leaf)"
    Invoke-WebRequest -Uri $url -OutFile $out -UseBasicParsing
}

try {
    # --- ffmpeg + ffprobe (gyan.dev, build estático) -------------------------
    if (-not (Test-Path (Join-Path $Dest "ffmpeg.exe"))) {
        $zip = Join-Path $tmp "ffmpeg.zip"
        Get-File "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip" $zip
        Expand-Archive -Path $zip -DestinationPath (Join-Path $tmp "ffmpeg") -Force
        $carpeta = Get-ChildItem (Join-Path $tmp "ffmpeg") -Directory | Select-Object -First 1
        Copy-Item (Join-Path $carpeta.FullName "bin\ffmpeg.exe") $Dest -Force
        Copy-Item (Join-Path $carpeta.FullName "bin\ffprobe.exe") $Dest -Force
    } else {
        Write-Host "    ffmpeg ya presente, se omite"
    }

    # --- whisper-cli (release oficial de whisper.cpp) ------------------------
    if (-not (Test-Path (Join-Path $Dest "whisper-cli.exe"))) {
        if ($WhisperTag) {
            $url = "https://github.com/ggml-org/whisper.cpp/releases/download/$WhisperTag/whisper-bin-x64.zip"
        } else {
            Write-Host "    buscando última release de whisper.cpp con binarios Windows"
            $api = Invoke-RestMethod -Uri "https://api.github.com/repos/ggml-org/whisper.cpp/releases?per_page=30" -UseBasicParsing
            $conBinarios = $api | Where-Object { $_.assets.name -contains "whisper-bin-x64.zip" } | Select-Object -First 1
            if (-not $conBinarios) { throw "no se encontró ninguna release con whisper-bin-x64.zip" }
            $url = ($conBinarios.assets | Where-Object { $_.name -eq "whisper-bin-x64.zip" }).browser_download_url
            Write-Host "    release: $($conBinarios.tag_name)"
        }
        $zip = Join-Path $tmp "whisper.zip"
        Get-File $url $zip
        Expand-Archive -Path $zip -DestinationPath (Join-Path $tmp "whisper") -Force
        # El zip trae whisper-cli.exe en una carpeta Release/, junto a las DLL que
        # necesita. Se copian el ejecutable y todas las DLL (nada de tests ni servers).
        $release = Get-ChildItem (Join-Path $tmp "whisper") -Recurse -Filter "whisper-cli.exe" | Select-Object -First 1
        if (-not $release) { throw "whisper-bin-x64.zip no contiene whisper-cli.exe" }
        Copy-Item $release.FullName $Dest -Force
        Get-ChildItem $release.DirectoryName -Filter "*.dll" | ForEach-Object {
            Copy-Item $_.FullName $Dest -Force
        }
    } else {
        Write-Host "    whisper-cli ya presente, se omite"
    }

    # --- modelo ggml (opcional pero por defecto sí) --------------------------
    if ($ConModelo -and $Models) {
        New-Item -ItemType Directory -Force -Path $Models | Out-Null
        $modelo = Join-Path $Models "ggml-base.bin"
        if (-not (Test-Path $modelo)) {
            Get-File "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-base.bin" $modelo
        } else {
            Write-Host "    modelo ya presente, se omite"
        }
    }
} finally {
    Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host "    dependencias listas en $Dest"
