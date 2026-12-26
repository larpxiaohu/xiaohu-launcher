@echo off
rem Xiaohu: sets the NVIDIA driver shader heap for victory.exe / xiaohu.exe to 2048 MiB (1024 on 6 GB cards)
rem (prevents 0x887A0005 / -2005270523 Device Lost crashes caused by the driver's 512 MiB default).
rem Prompts for Administrator permission (UAC) once, applies the driver profile, and verifies it. ASCII only.
setlocal
if not exist "%~dp0scripts\fix-nvidia-shader-heap.ps1" (
  echo Not found: "%~dp0scripts\fix-nvidia-shader-heap.ps1"
  echo.
  echo If you started this from inside the zip: close this window and extract the WHOLE zip first.
  echo Right-click the zip, choose Extract All, then start Fix-NVIDIA-ShaderHeap.cmd from the extracted folder.
  pause
  exit /b 1
)
rem Started from PowerShell 7, Windows PowerShell would look for its own commands (Get-FileHash) in the wrong place.
set "PSModulePath="
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\fix-nvidia-shader-heap.ps1" %*
exit /b %errorlevel%
