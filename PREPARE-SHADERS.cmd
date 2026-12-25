@echo off
rem Optional ahead-of-time shader preparation for Xiaohu (scripts\prepare-shaders.ps1). ASCII only.
rem Builds the game's common shaders from your own game files (shaders.rpf) without starting the game
rem so your first session does not stutter. Completely optional: skip this anytime and launch normally.
rem   PREPARE-SHADERS.cmd         show time & disk space needed, ask to confirm, then prepare shaders
rem   PREPARE-SHADERS.cmd now     start immediately without the confirmation question
rem   PREPARE-SHADERS.cmd check   only show estimated time, worker cap, and disk space needed
rem   PREPARE-SHADERS.cmd 16      prepare shaders matching the 16 GB RAM profile (or 8, its number in PLAY_FRAMEGEN.cmd)
rem   PREPARE-SHADERS.cmd -NoRam16   prepare them for the other modes
rem   Without either: as the launcher starts the game (the mode chosen there, else by this PC's memory).
setlocal
set "PS1=%~dp0scripts\prepare-shaders.ps1"
set "PSH=powershell"
where pwsh >nul 2>nul && set "PSH=pwsh"
if not exist "%PS1%" (
  echo Not found: "%PS1%"
  echo.
  echo If you started this from inside the zip: close this window and extract the WHOLE zip first.
  echo Right-click the zip, choose Extract All, then start PREPARE-SHADERS.cmd from the extracted folder.
  pause
  exit /b 1
)
if /i "%~1"=="check" (
  %PSH% -NoProfile -ExecutionPolicy Bypass -File "%PS1%" -Check
  set "PREP_RC=%errorlevel%"
  echo.
  pause
  exit /b %PREP_RC%
)
if /i "%~1"=="now" (
  %PSH% -NoProfile -ExecutionPolicy Bypass -File "%PS1%" -Yes
  set "PREP_RC=%errorlevel%"
  exit /b %PREP_RC%
)
if "%~1"=="8" goto :ram16
if "%~1"=="16" goto :ram16
%PSH% -NoProfile -ExecutionPolicy Bypass -File "%PS1%" %*
set "PREP_RC=%errorlevel%"
echo.
pause
exit /b %PREP_RC%

:ram16
%PSH% -NoProfile -ExecutionPolicy Bypass -File "%PS1%" -Ram16
set "PREP_RC=%errorlevel%"
echo.
pause
exit /b %PREP_RC%
