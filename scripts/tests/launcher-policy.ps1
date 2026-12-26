# Test of what Xiaohu-Launcher.cmd says where a rule of Windows (Group Policy) stops PowerShell scripts: its hidden window
# would end without a word.
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\tests\launcher-policy.ps1 [-Work <folder on an NTFS drive>]
# (pwsh too). Reads and changes no rule of this PC and opens no window: a copy of the .cmd asks a list in a file in place of
# the registry, and says STARTED where it would start the launcher.
param([string]$Work = '')
$ErrorActionPreference = 'Stop'
if (-not $Work) { $Work = $env:TEMP }
$root = Join-Path $Work ("policy [test] (1) & {0}" -f $PID)
$fails = 0
$win = 'SOFTWARE\Policies\Microsoft\Windows\PowerShell'; $core = 'SOFTWARE\Policies\Microsoft\PowerShellCore'
try {
    [void][IO.Directory]::CreateDirectory("$root\scripts")
    $gui = "$root\scripts\launcher-gui.ps1"
    [IO.File]::WriteAllText($gui, '')
    $cmd = [IO.File]::ReadAllText((Join-Path $PSScriptRoot '..\..\Xiaohu-Launcher.cmd'))
    $find = 'where pwsh >nul 2>nul && set "PSH=pwsh"'; $start = 'start "Xiaohu Launcher" /min'
    foreach ($s in $find, $start, 'reg query') { if (-not $cmd.Contains($s)) { Write-Host "FAIL Xiaohu-Launcher.cmd no longer has: $s"; exit 1 } }
    $cmd = $cmd.Replace('reg query', 'call "%~dp0reg.cmd"').Replace($start, 'echo STARTED').Replace($find, 'set "PSH=%TEST_PSH%"')
    [IO.File]::WriteAllText("$root\launcher.cmd", $cmd)
    # As reg query: the line, or errorlevel 1.
    [IO.File]::WriteAllText("$root\reg.cmd", "@`"%SystemRoot%\System32\find.exe`" /i `"%~1~%~3~`" `"%~dp0rules.txt`"`r`n")
    function Get-Said([string]$Shell, [string[]]$Rules, [string]$Zone) {
        [IO.File]::WriteAllText("$root\rules.txt", ($Rules -join "`r`n") + "`r`n")
        Remove-Item -LiteralPath $gui -Stream Zone.Identifier -ErrorAction SilentlyContinue
        if ($Zone) { Set-Content -LiteralPath $gui -Stream Zone.Identifier -Value "[ZoneTransfer]`r`nZoneId=$Zone" }
        $psi = New-Object Diagnostics.ProcessStartInfo("$env:SystemRoot\System32\cmd.exe", "/d /c `"`"$root\launcher.cmd`"`"")
        $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
        $psi.RedirectStandardInput = $true; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
        $psi.EnvironmentVariables['TEST_PSH'] = $Shell
        $p = [Diagnostics.Process]::Start($psi)
        $p.StandardInput.Close()
        $err = $p.StandardError.ReadToEndAsync(); $out = $p.StandardOutput.ReadToEnd(); $p.WaitForExit()
        $what = if ($out -match 'STARTED') { 'starts' } elseif ($out -match 'came from the internet') { 'unblock' } elseif ($out -match 'stops all PowerShell scripts') { 'blocked' } else { 'silent' }
        return "$what $($p.ExitCode)$(if ($err.Result.Trim()) { ' ' + $err.Result.Trim() })"
    }
    $on = 'EnableScripts~    EnableScripts    REG_DWORD    0x1'
    $remote = 'ExecutionPolicy~    ExecutionPolicy    REG_SZ    RemoteSigned'
    $use = 'UseWindowsPowerShellPolicySetting~    UseWindowsPowerShellPolicySetting    REG_DWORD    0x1'
    foreach ($c in @(
            @('no rule, marked files', 'powershell', @(), '3', 'starts 0'),
            @('RemoteSigned, files from the internet', 'powershell', @("HKLM\$win~$on", "HKLM\$win~$remote"), '3', 'unblock 1'),
            @('RemoteSigned for the user', 'powershell', @("HKCU\$win~$on", "HKCU\$win~$remote"), '3', 'unblock 1'),
            @('RemoteSigned, files without the mark', 'powershell', @("HKLM\$win~$on", "HKLM\$win~$remote"), '', 'starts 0'),
            @('RemoteSigned, files from the local network', 'powershell', @("HKLM\$win~$on", "HKLM\$win~$remote"), '1', 'starts 0'),
            @('the PC says Unrestricted, the user RemoteSigned', 'powershell', @("HKLM\$win~$on", "HKLM\$win~ExecutionPolicy~    ExecutionPolicy    REG_SZ    Unrestricted", "HKCU\$win~$on", "HKCU\$win~$remote"), '3', 'starts 0'),
            @('AllSigned', 'powershell', @("HKLM\$win~$on", "HKLM\$win~ExecutionPolicy~    ExecutionPolicy    REG_SZ    AllSigned"), '3', 'blocked 1'),
            @('scripts off', 'powershell', @("HKLM\$win~EnableScripts~    EnableScripts    REG_DWORD    0x0"), '', 'blocked 1'),
            @('PowerShell 7: the rule of Windows PowerShell is not its own', 'pwsh', @("HKLM\$win~$on", "HKLM\$win~$remote"), '3', 'starts 0'),
            @('PowerShell 7 told to take it', 'pwsh', @("HKLM\$core~$use", "HKLM\$win~$on", "HKLM\$win~$remote"), '3', 'unblock 1'),
            @('PowerShell 7 told to take it, scripts off', 'pwsh', @("HKLM\$core~$use", "HKLM\$win~EnableScripts~    EnableScripts    REG_DWORD    0x0"), '', 'blocked 1'),
            @('PowerShell 7, its own rule', 'pwsh', @("HKLM\$core~$on", "HKLM\$core~$remote"), '3', 'unblock 1'))) {
        $got = Get-Said $c[1] $c[2] $c[3]
        if ($got -ceq $c[4]) { Write-Host "ok   $($c[0]): $got" } else { Write-Host "FAIL $($c[0]): $got, not $($c[4])"; $fails++ }
    }
}
finally { if ([IO.Directory]::Exists($root)) { [IO.Directory]::Delete($root, $true) } }
if ($fails) { Write-Host "$fails FAILED"; exit 1 }
Write-Host "launcher and the rules for scripts: all ok (PowerShell $($PSVersionTable.PSVersion))"
exit 0
