@echo off
rem Xiaohu: downloads the Intel XeSS SDK runtime libraries (libxess.dll for XeSS-SR upscaling and
rem libxell.dll for XeLL low latency) from Intel's official GitHub release and puts them in xess\
rem in this folder. Run it once. They are Intel's files under the Intel Simplified Software License,
rem which is saved beside them; this repository does not contain them.
rem Started from PowerShell 7, Windows PowerShell would look for its own commands (Get-FileHash) in the wrong place.
set "PSModulePath="
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\get-intel-xess.ps1" %*
echo.
pause
