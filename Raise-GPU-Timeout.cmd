@echo off
rem Xiaohu: shows Windows' GPU timeout (TdrDelay) and, if you agree, raises it to 10 s.
rem Helps when the game ends with 0x887A0005 / "device removed" on a slower graphics card:
rem Windows resets a GPU that takes longer than TdrDelay (2 s by default) for one frame.
rem Asks first, then prompts for Administrator permission (UAC). Undo: Raise-GPU-Timeout.cmd -Reset
rem A restart of Windows applies the change. ASCII only.
setlocal
if not exist "%~dp0scripts\raise-gpu-timeout.ps1" (
  echo Not found: "%~dp0scripts\raise-gpu-timeout.ps1"
  echo.
  echo If you started this from inside the zip: close this window and extract the WHOLE zip first.
  pause
  exit /b 1
)
rem Started from PowerShell 7, Windows PowerShell would look for its own commands (Get-FileHash) in the wrong place.
set "PSModulePath="
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\raise-gpu-timeout.ps1" %*
exit /b %errorlevel%
