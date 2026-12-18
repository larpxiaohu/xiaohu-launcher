@echo off
rem Xiaohu: puts NVIDIA's Reflex 2 Frame Warp runtime (nvngx_latewarp.dll, version 310) where the opt-in Frame Warp
rem looks for it. NVIDIA has not published the file for download yet; this takes it from your own install of
rem THE FINALS (free on Steam), or from a file you name: Get-NVIDIA-FrameWarp.cmd -From <folder or file>.
rem It checks the file is signed by NVIDIA; this repository does not contain it. Then: F1 > Picture > NVIDIA Frame Warp.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\get-nvidia-framewarp.ps1" %*
echo.
pause
