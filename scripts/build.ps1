# Build the optimized executable and publish it OUTSIDE the source folder.
#
# Source stays in D:\agent. The daily-use app lives in D:\Pima:
#   quote-agent.exe, start.bat, data\
#
# Usage (from the project root):
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\build.ps1
#
# Publishing only replaces quote-agent.exe and start.bat. Existing files under
# D:\Pima\data (price edits, work list, sessions, API key, backups) are
# NEVER overwritten. Seed data is copied only when a file does not exist yet.
param([string]$PublishDir = 'D:\Pima')

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$msysBin = Join-Path $root '.tools\msys2\mingw64\bin'
$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
$toolchainBin = Join-Path $env:USERPROFILE '.rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained'

if (-not (Test-Path (Join-Path $cargoBin 'cargo.exe'))) {
    throw 'Rust/Cargo not found. Install the GNU Windows Rust toolchain first.'
}
if (-not (Test-Path (Join-Path $msysBin 'dlltool.exe'))) {
    throw 'Local MinGW binutils not found in .tools\msys2\mingw64\bin. See README (Rebuild).'
}
if (-not (Test-Path (Join-Path $root 'shaders\quad_vs.cso'))) {
    throw 'Precompiled GPUI shaders not found in shaders\. See README (Rebuild).'
}

$env:TMP = Join-Path $root '.tmp'
$env:TEMP = $env:TMP
New-Item -ItemType Directory -Force -Path $env:TMP | Out-Null
$env:GPUI_SHADERS_DIR = Join-Path $root 'shaders'
$env:Path = "$msysBin;$cargoBin;$toolchainBin;$env:Path"

& cargo build --release
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

# Publish to the separate daily-use folder.
$releaseDir = $PublishDir
$releaseData = Join-Path $releaseDir 'data'
New-Item -ItemType Directory -Force -Path $releaseData | Out-Null

$sourceExe = Join-Path $root 'target\release\quote-agent.exe'
$targetExe = Join-Path $releaseDir 'quote-agent.exe'
try {
    Copy-Item $sourceExe $targetExe -Force -ErrorAction Stop
}
catch {
    # Windows locks a running .exe against overwrite, but it can be renamed.
    # Keep the old image as .old-*; start.bat removes it on the next launch.
    $suffix = Get-Date -Format 'yyyyMMdd-HHmmss'
    Rename-Item -LiteralPath $targetExe -NewName "quote-agent.exe.old-$suffix" -ErrorAction Stop
    Copy-Item $sourceExe $targetExe -Force -ErrorAction Stop
    Write-Host 'Pima is running; new quote-agent.exe published. Close and reopen Pima to use it.'
}

# Seed data only on first publish; never overwrite user edits or settings.
foreach ($name in @('quote-data.json', 'work-list.txt')) {
    $dest = Join-Path $releaseData $name
    if (-not (Test-Path $dest)) {
        Copy-Item (Join-Path $root "data\$name") $dest
        Write-Host "Seeded release data: $name"
    }
}

# Launcher for the release folder (ASCII-only so it works in any code page).
$launcher = @(
    '@echo off',
    'setlocal',
    'cd /d "%~dp0"',
    'if not exist "%~dp0quote-agent.exe" (',
    '  echo quote-agent.exe not found. Run D:\agent\scripts\build.ps1 first.',
    '  pause',
    '  exit /b 1',
    ')',
    'rem Clean up binaries renamed during earlier hot updates.',
    'for %%F in ("%~dp0quote-agent.exe.old*") do del /f /q "%%~fF" >nul 2>&1',
    'start "" "%~dp0quote-agent.exe"'
) -join "`r`n"
Set-Content -LiteralPath (Join-Path $releaseDir 'start.bat') -Value $launcher -Encoding ASCII

# Keep the desktop shortcut pointing at the published launcher.
$shortcutScript = Join-Path $PSScriptRoot 'create-shortcut.ps1'
if (Test-Path $shortcutScript) {
    try { & $shortcutScript -PublishDir $releaseDir | Out-Null } catch { Write-Host "Shortcut note: $($_.Exception.Message)" }
}

# Remove the old in-project binary so there is only one obvious program.
$oldInProject = Join-Path $root 'quote-agent.exe'
if (Test-Path $oldInProject) { Remove-Item $oldInProject -Force }

Write-Host ''
Write-Host "Build OK. Daily-use app: $releaseDir\quote-agent.exe"
Write-Host "Desktop shortcut: Pima"
Write-Host "Your data stays in: $releaseData"
