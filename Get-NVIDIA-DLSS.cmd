@echo off
rem Xiaohu: downloads the NVIDIA files that DLSS, Ray Reconstruction and DLSS frame generation need (about 120 MB)
rem from NVIDIA's own GitHub and puts them where the launcher looks for them (nvidia-sdk\ in this folder). Run it once.
rem They are NVIDIA's files under NVIDIA's licences, which are saved beside them; this repository does
rem not contain them. Without them the game still runs, with its own upscaling and no frame generation.
rem Started from PowerShell 7, Windows PowerShell would look for its own commands (Get-FileHash) in the wrong place.
set "PSModulePath="
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\get-nvidia-sdks.ps1" %*
echo.
pause
