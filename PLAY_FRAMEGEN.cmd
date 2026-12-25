@echo off
rem One-click GTA VI on Xiaohu (DLSS + frame generation). ASCII only.
rem Tip: double-click Xiaohu-Launcher.cmd for the Xiaohu Launcher window.
rem   PLAY_FRAMEGEN.cmd          menu
rem   PLAY_FRAMEGEN.cmd 1..8     start that mode directly (8 = 16 GB RAM profile)
rem   PLAY_FRAMEGEN.cmd check    only show paths and what is ready
rem   PLAY_FRAMEGEN.cmd preload  preload shaders for current settings without launching the game (preload 1..9: for that mode)
rem   PLAY_FRAMEGEN.cmd prepare  optional: prepare common shaders ahead of time (same as PREPARE-SHADERS.cmd)
rem   PLAY_FRAMEGEN.cmd report   a short report of the last run (no names or paths), also on the clipboard
rem   Optional: set GTA6_RENDER_SCALE=medium (0.58, default) or high (0.75) before running.
setlocal
if not defined VICTORY_REPORT_DETAILS set "VICTORY_REPORT_DETAILS=1"
rem Set only by the F1 menu's restart (crates\victory-gpu\src\host\menu.rs): never by an ordinary start.
set "VICTORY_MENU_RESTART="
rem Written by the F1 menu just before the game ends itself for a restart (crates\victory-gpu\src\host\menu.rs,
rem RESTARTED_MARKER): this window then closes instead of waiting at pause. One left from before never counts.
set "RESTARTED=%LOCALAPPDATA%\victory\menu-restarted.txt"
if exist "%RESTARTED%" del "%RESTARTED%" 2>nul
set "PS1=%~dp0scripts\play-gta6-framegen.ps1"
set "PSH=powershell"
where pwsh >nul 2>nul && set "PSH=pwsh"
if not exist "%PS1%" (
  echo Not found: "%PS1%"
  echo.
  echo If you started this from inside the zip: close this window and extract the WHOLE zip first.
  echo Right-click the zip, choose Extract All, then start PLAY_FRAMEGEN.cmd from the extracted folder.
  pause
  exit /b 1
)
if /i "%~1"=="report" goto :report
if /i "%~1"=="preload" goto :preload
if /i "%~1"=="prepare" goto :prepare
if /i "%~1"=="check" (
  %PSH% -NoProfile -ExecutionPolicy Bypass -File "%PS1%" -Check
  pause
  exit /b 0
)
set "PICK=%~1"
if not "%PICK%"=="" goto :run

if not "%VICTORY_DRIVER_ADVICE_SHOWN%"=="1" (
  %PSH% -NoProfile -ExecutionPolicy Bypass -File "%PS1%" -DriverAdvicePrompt
  set "VICTORY_DRIVER_ADVICE_SHOWN=1"
)

set "XIAOHU_VER="
if exist "%~dp0VERSION" set /p "XIAOHU_VER="<"%~dp0VERSION"
set "XIAOHU_BRAND=Xiaohu"
for /f "tokens=1" %%V in ("%XIAOHU_VER%") do set "XIAOHU_BRAND=Xiaohu v%%V"

echo ================================================
echo   GTA VI - %XIAOHU_BRAND%, DLSS/FSR + frame generation
echo   (RTX 50: frame generation 4x automatically)
echo   (Render scale: Medium 0.58 default; set GTA6_RENDER_SCALE=high for 0.75)
echo   (GUI: double-click Xiaohu-Launcher.cmd)
echo ================================================
echo   1. Series X 1440p + frame gen
echo   2. Series X 1440p, no frame gen
if "%XIAOHU_AUTO_PROFILE%"=="1" echo   3. Series S 1080p + frame gen
if not "%XIAOHU_AUTO_PROFILE%"=="1" echo   3. Series S 1080p + frame gen                  (Recommended, default)
echo   4. Series X 1440p + frame gen                  (same as mode 1)
echo   5. EXTREME Series S 1080p: frame gen + uncapped FPS + big pools
echo   6. EXTREME Series X 1440p: frame gen + uncapped FPS + big pools
echo   7. LOW SPEC (8 GB cards): Series S 1080p + frame gen, less texture memory
echo   8. 16 GB RAM PCs: Series S 1080p, no frame gen, lower memory caps (same as PLAY_16GB.cmd)
echo   9. Series X 1080p + frame gen: Series X detail at 1920x1080
echo   P. Prepare shaders now (optional, ahead of time; does not start the game)
echo   R. Report of the last run, to paste for whoever helps you
echo   Q. Quit
echo.
set "PICK="
set "DEFAULT_PICK=3"
if "%XIAOHU_AUTO_PROFILE%"=="1" (
  for /f "delims=" %%M in ('%PSH% -NoProfile -ExecutionPolicy Bypass -File "%PS1%" -RecommendedMenuMode') do (
    for %%N in (1 2 3 4 5 6 7 8 9) do if "%%M"=="%%N" set "DEFAULT_PICK=%%N"
  )
)
if "%XIAOHU_AUTO_PROFILE%"=="1" (
  set /p "PICK=Choose 1-9, P, R or Q [Enter = %DEFAULT_PICK%, saved or recommended]: "
) else set /p "PICK=Choose 1-9, P, R or Q [Enter = 3, Recommended]: "
if "%PICK%"=="" set "PICK=%DEFAULT_PICK%"
if /i "%PICK%"=="Q" goto :end
if /i "%PICK%"=="P" goto :prepare
if /i "%PICK%"=="R" goto :report
if "%PICK%"=="1" goto :run
if "%PICK%"=="2" goto :run
if "%PICK%"=="3" goto :run
if "%PICK%"=="4" goto :run
if "%PICK%"=="5" goto :run
if "%PICK%"=="6" goto :run
if "%PICK%"=="7" goto :run
if "%PICK%"=="8" goto :ram16
if "%PICK%"=="9" goto :run
echo Invalid choice "%PICK%". Starting default Mode 3 (Recommended).
set "PICK=3"

:run
if "%PICK%"=="8" goto :ram16
echo.
%PSH% -NoProfile -ExecutionPolicy Bypass -File "%PS1%" -Mode %PICK%
goto :end

:ram16
echo.
%PSH% -NoProfile -ExecutionPolicy Bypass -File "%PS1%" -Ram16
goto :end

:report
%PSH% -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\report.ps1"
goto :end

:preload
set "PREFOR=%~2"
if "%PREFOR%"=="8" set "PREFOR=16"
if "%PREFOR%"=="" (
  %PSH% -NoProfile -ExecutionPolicy Bypass -File "%PS1%" -PreloadOnly
) else if "%PREFOR%"=="16" (
  %PSH% -NoProfile -ExecutionPolicy Bypass -File "%PS1%" -Ram16 -PreloadOnly
) else (
  %PSH% -NoProfile -ExecutionPolicy Bypass -File "%PS1%" -Mode %PREFOR% -PreloadOnly
)
set "PRELOAD_RC=%errorlevel%"
echo.
pause
exit /b %PRELOAD_RC%

:prepare
rem `prepare 8` (or 16) is for the 16 GB RAM profile, `prepare 3` and the like for the other modes; without a number
rem it is as the launcher starts the game (the mode chosen there, else by the memory of this PC).
set "PREFOR="
if "%~2"=="8" set "PREFOR=-Ram16"
if "%~2"=="16" set "PREFOR=-Ram16"
for %%N in (1 2 3 4 5 6 7 9) do if "%~2"=="%%N" set "PREFOR=-NoRam16"
if /i "%~2"=="now" (
  %PSH% -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\prepare-shaders.ps1" -Yes
  exit /b %errorlevel%
)
if /i "%~2"=="check" (
  %PSH% -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\prepare-shaders.ps1" -Check
  set "PREP_RC=%errorlevel%"
  echo.
  pause
  exit /b %PREP_RC%
)
%PSH% -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\prepare-shaders.ps1" %PREFOR%
set "PREP_RC=%errorlevel%"
echo.
pause
exit /b %PREP_RC%

:end
if exist "%RESTARTED%" (
  del "%RESTARTED%" 2>nul
  exit /b 0
)
echo.
pause
