@echo off
chcp 65001 >nul
setlocal
set "SRC=D:\agent\target\release\quote-agent.exe"
set "DST=D:\Pima\quote-agent.exe"

if not exist "%SRC%" (
  echo 找不到新版程序：%SRC%
  echo 请先编译后再试。
  pause
  exit /b 1
)

taskkill /IM quote-agent.exe /F >nul 2>&1
ping -n 2 127.0.0.1 >nul

copy /Y "%SRC%" "%DST%" >nul 2>&1
if errorlevel 1 (
  ping -n 2 127.0.0.1 >nul
  copy /Y "%SRC%" "%DST%" >nul 2>&1
)

fc /b "%SRC%" "%DST%" >nul 2>&1
if errorlevel 1 (
  echo.
  echo 更新失败：请先完全关闭 Pima，再重新双击本文件。
  echo 若仍失败，请右键本文件，选择以管理员身份运行。
  pause
  exit /b 1
)

echo 更新成功，正在打开 Pima...
start "" "D:\Pima\start.bat"
ping -n 3 127.0.0.1 >nul
exit /b 0
