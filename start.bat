@echo off
setlocal
if not exist "D:\Pima\start.bat" (
  echo The app is not published yet. Run scripts\build.ps1 from D:\agent first.
  pause
  exit /b 1
)
call "D:\Pima\start.bat"
