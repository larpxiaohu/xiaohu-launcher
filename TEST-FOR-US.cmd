@echo off
rem Help us test: two starts of the game, a few questions, one zip to send to us. ASCII only.
rem It never sends anything by itself. scripts\tester.ps1 does the work, scripts\tester-tests.psd1 is the list of tests.
setlocal
set "PS1=%~dp0scripts\tester.ps1"
set "PSH=powershell"
where pwsh >nul 2>nul && set "PSH=pwsh"
if not exist "%PS1%" (
  echo Not found: "%PS1%"
  echo.
  echo If you started this from inside the zip: close this window and extract the WHOLE zip first.
  echo Right-click the zip, choose Extract All, then start TEST-FOR-US.cmd from the extracted folder.
  pause
  exit /b 1
)
%PSH% -NoProfile -ExecutionPolicy Bypass -File "%PS1%"
set "RC=%errorlevel%"
echo.
pause
exit /b %RC%
