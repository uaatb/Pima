# Run all backend tests (quote core, local persistence, DeepSeek tool loop).
# Usage (from the project root):
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\test.ps1
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$msysBin = Join-Path $root '.tools\msys2\mingw64\bin'
$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
$toolchainBin = Join-Path $env:USERPROFILE '.rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained'

$env:TMP = Join-Path $root '.tmp'
$env:TEMP = $env:TMP
New-Item -ItemType Directory -Force -Path $env:TMP | Out-Null
$env:GPUI_SHADERS_DIR = Join-Path $root 'shaders'
$env:Path = "$msysBin;$cargoBin;$toolchainBin;$env:Path"

& cargo test --release --lib --bin quote-agent --test quote_core --test service --test agent --no-fail-fast
exit $LASTEXITCODE
