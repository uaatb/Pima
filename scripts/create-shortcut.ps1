param([string]$PublishDir = 'D:\Pima')

# Creates the desktop shortcut used for daily launching.
# Usage:
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\create-shortcut.ps1
$ErrorActionPreference = 'Stop'

$launcher = Join-Path $PublishDir 'start.bat'
$exe = Join-Path $PublishDir 'quote-agent.exe'
if (-not (Test-Path $launcher)) {
    throw "Launcher not found: $launcher. Run scripts\build.ps1 first."
}
if (-not (Test-Path $exe)) {
    throw "Executable not found: $exe. Run scripts\build.ps1 first."
}

$desktop = [Environment]::GetFolderPath('Desktop')
$shortcutPath = Join-Path $desktop 'Pima.lnk'
$oldShortcut = Join-Path $desktop '表匠报价助手.lnk'
if (Test-Path $oldShortcut) {
    Remove-Item $oldShortcut -Force -ErrorAction SilentlyContinue
}

$shell = New-Object -ComObject WScript.Shell
$shortcut = $shell.CreateShortcut($shortcutPath)
$shortcut.TargetPath = $launcher
$shortcut.WorkingDirectory = $PublishDir
$shortcut.IconLocation = "$exe,0"
$shortcut.Description = 'Pima（DeepSeek 对话 + 手表维修报价工具）'
$shortcut.WindowStyle = 7
$shortcut.Save()

Write-Output "Desktop shortcut ready: $shortcutPath"
