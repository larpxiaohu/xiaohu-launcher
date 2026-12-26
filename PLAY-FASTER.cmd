@echo off
rem Experimental: opens the launcher with the switches that make frames faster and more even. ASCII only.
rem scripts\play-faster.ps1 says which, and leaves alone what you have set yourself.
rem   PLAY-FASTER.cmd          the launcher with these switches (for this start only; nothing is saved)
rem   PLAY-FASTER.cmd check    only says which switches it would set on this PC
setlocal
set "PS1=%~dp0scripts\play-faster.ps1"
set "PSH=powershell"
where pwsh >nul 2>nul && set "PSH=pwsh"
if not exist "%PS1%" (
  echo Not found: "%PS1%"
  echo.
  echo If you started this from inside the zip: close this window and extract the WHOLE zip first.
  echo Right-click the zip, choose Extract All, then start PLAY-FASTER.cmd from the extracted folder.
  pause
  exit /b 1
)
echo.
echo  EXPERIMENTAL: faster and more even frames with frame generation 2x.
echo  Measured on one RTX 4070 only. The controls answer about 3 ms later.
echo  On another card: please try it, and tell us how it went.
echo  If something looks or runs wrong, start Xiaohu-Launcher.cmd instead: nothing is saved here.
echo.
if /i "%~1"=="check" (
  %PSH% -NoProfile -ExecutionPolicy Bypass -File "%PS1%"
  pause
  exit /b 0
)
rem The switches come back as NAME=value; everything else the script says goes to this window by itself.
set "FASTER=%TEMP%\xiaohu-faster-%RANDOM%%RANDOM%.txt"
%PSH% -NoProfile -ExecutionPolicy Bypass -File "%PS1%" -Out "%FASTER%"
if exist "%FASTER%" (
  for /f "usebackq tokens=1* delims==" %%A in ("%FASTER%") do set "%%A=%%B"
  del "%FASTER%" 2>nul
)
echo.
echo  Press a key to open the launcher, then click PLAY.
pause >nul
call "%~dp0Xiaohu-Launcher.cmd"
exit /b
