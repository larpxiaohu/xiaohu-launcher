@echo off
rem Xiaohu Launcher (scripts\launcher-gui.ps1): modes, this PC's readiness, the settings
rem file, the report and the guides in one window. ASCII only. PLAY_FRAMEGEN.cmd, PLAY_16GB.cmd and REPORT.cmd
rem still work as before; the window starts them.
rem   Xiaohu-Launcher.cmd            the window
rem   Xiaohu-Launcher.cmd selftest   builds the window and checks it without showing it or starting the game
setlocal
set "PS1=%~dp0scripts\launcher-gui.ps1"
set "PSH=powershell"
where pwsh >nul 2>nul && set "PSH=pwsh"
if not exist "%PS1%" (
  echo Not found: "%PS1%"
  echo.
  echo If you started this from inside the zip: close this window and extract the WHOLE zip first.
  echo Right-click the zip, choose Extract All, then start Xiaohu-Launcher.cmd from the extracted folder.
  pause
  exit /b 1
)
if /i "%~1"=="selftest" (
  %PSH% -NoProfile -ExecutionPolicy Bypass -STA -File "%PS1%" -SelfTest
  pause
  exit /b
)
rem Windows can be told to run no scripts at all, over the Bypass below. The hidden window would end without a word.
set "RULE=SOFTWARE\Policies\Microsoft\Windows\PowerShell"
set "CORE=SOFTWARE\Policies\Microsoft\PowerShellCore"
if "%PSH%"=="pwsh" set "RULE=%CORE%"
rem PowerShell 7 can be told to take the rule of Windows PowerShell.
if "%PSH%"=="pwsh" for %%R in (HKLM HKCU) do (
  reg query "%%R\%CORE%" /v UseWindowsPowerShellPolicySetting 2>nul | findstr /r /i /c:"REG_DWORD *0x1$" >nul && set "RULE=SOFTWARE\Policies\Microsoft\Windows\PowerShell"
)
set "BLOCKED="
set "REMOTE="
rem The PC's rule counts before the user's: one of the PC that allows scripts is not overruled.
set "SEEN="
for %%R in (HKLM HKCU) do if not defined SEEN (
  reg query "%%R\%RULE%" /v EnableScripts >nul 2>nul && set "SEEN=1"
  reg query "%%R\%RULE%" /v ExecutionPolicy 2>nul | findstr /r /i /c:"REG_SZ *AllSigned" /c:"REG_SZ *Restricted" >nul && set "BLOCKED=1"
  reg query "%%R\%RULE%" /v ExecutionPolicy 2>nul | findstr /r /i /c:"REG_SZ *RemoteSigned" >nul && set "REMOTE=1"
  reg query "%%R\%RULE%" /v EnableScripts 2>nul | findstr /r /i /c:"REG_DWORD *0x0" >nul && set "BLOCKED=1"
)
if defined BLOCKED (
  echo A rule on this PC stops all PowerShell scripts, so the launcher cannot start.
  echo The rule is called "Turn on Script Execution" ^(ExecutionPolicy^).
  echo On a work or school PC, please ask the person who looks after it.
  pause
  exit /b 1
)
rem RemoteSigned stops the scripts that carry the mark of a download, which Windows puts on every file out of a downloaded zip.
if defined REMOTE (
  (findstr /r /c:"ZoneId=[34]" < "%PS1%:Zone.Identifier") >nul 2>nul && set "BLOCKED=1"
)
if defined BLOCKED (
  echo A rule on this PC stops PowerShell scripts that came from the internet, so the launcher cannot start.
  echo The rule is called "Turn on Script Execution" ^(ExecutionPolicy RemoteSigned^).
  echo Right-click the zip you downloaded, choose Properties, tick Unblock and click OK.
  echo Then extract it again ^(Extract All^) and start Xiaohu-Launcher.cmd from the new folder.
  echo On a work or school PC, please ask the person who looks after it.
  pause
  exit /b 1
)
rem Smart App Control (Windows 11) refuses programs without a signature Windows knows, and the hidden window would end
rem without a word: said first, then tried all the same.
reg query "HKLM\SYSTEM\CurrentControlSet\Control\CI\Policy" /v VerifiedAndReputablePolicyState 2>nul | findstr /r /i /c:"REG_DWORD *0x1$" >nul && (
  echo Smart App Control is on. It can stop this launcher and the game, because they have no signature Windows knows.
  echo You find it in Windows Security, App and browser control, Smart App Control settings.
  echo If nothing opens after this, that is the reason.
  pause
)
rem Its own hidden PowerShell (minimized until it hides itself): this window closes at once, and a terminal it was
rem typed in is never hidden.
start "Xiaohu Launcher" /min %PSH% -NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -STA -File "%PS1%"
exit /b 0
