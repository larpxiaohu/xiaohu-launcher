@echo off
rem Xiaohu: downloads Microsoft's Direct3D 12 Agility SDK runtime (D3D12Core.dll, v1.620.2 / SDK 620,
rem about 25 MB) from nuget.org and puts it where Xiaohu looks for it (target\release\D3D12 in this folder,
rem beside victory.exe / victory.exe). Required on Windows 10 and Windows 11 for ID3D12Device15 / byte views.
rem Run it once. It is Microsoft's, under Microsoft's licence, which is saved beside it; this repository
rem does not contain it.
rem Started from PowerShell 7, Windows PowerShell would look for its own commands (Get-FileHash) in the wrong place.
set "PSModulePath="
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\get-d3d12.ps1" %*
echo.
pause