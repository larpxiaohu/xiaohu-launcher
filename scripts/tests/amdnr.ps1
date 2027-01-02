# Test of the AMDNR row, import and removal (scripts\launch-checks.ps1: Test-AmdnrCard, Test-AmdnrNamed, Get-AmdnrState,
# Import-AmdnrCopy, Remove-AmdnrCopy, Read-AmdnrAnswer).
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\tests\amdnr.ps1 [-Work <folder>]
# Nothing of the tool is needed: the DLLs are made here and hold a version name and no code of anybody's. Makes its
# folders under -Work (default: the TEMP folder) and removes what it made. Opens no window.
param([string]$Work = '')
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\launch-checks.ps1')
if (-not $Work) { $Work = $env:TEMP }
$root = Join-Path $Work ("amdnr-test-{0}" -f $PID)
$fails = 0
function Check([bool]$ok, [string]$what) { if ($ok) { Write-Host "ok   $what" } else { Write-Host "FAIL $what"; $script:fails++ } }
function Put([string]$path, [string]$text = 'x') { $null = [IO.Directory]::CreateDirectory((Split-Path $path -Parent)); [IO.File]::WriteAllText($path, $text) }
# An empty library whose version words are the ones given.
function New-Dll([string]$path, [string]$product, [string]$title) {
    $null = [IO.Directory]::CreateDirectory((Split-Path $path -Parent))
    $n = 'T' + [guid]::NewGuid().ToString('N')
    # (Made elsewhere: Add-Type takes [ ] in a path for a pattern.)
    $made = Join-Path $root "$n.dll"
    $code = "[assembly: System.Reflection.AssemblyProduct(`"$product`")] [assembly: System.Reflection.AssemblyTitle(`"$title`")] public class $n { }"
    # (PowerShell 7's Add-Type writes no version words into the file, which are what is looked at here: Windows' own compiler does.)
    if ($PSVersionTable.PSVersion.Major -lt 6) { Add-Type -OutputAssembly $made -OutputType Library -TypeDefinition $code }
    else { [IO.File]::WriteAllText("$made.cs", $code); $null = & "$env:SystemRoot\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /target:library "/out:$made" "$made.cs"; [IO.File]::Delete("$made.cs") }
    [IO.File]::Copy($made, $path, $true); [IO.File]::Delete($made)
}
function Keys($s) { @($s.Subs | ForEach-Object { $_.Key }) -join ' ' }
$rx = 'AMD Radeon RX 7800 XT'
try {
    foreach ($n in 'AMD Radeon RX 6600', 'AMD Radeon RX 6950 XT', $rx, 'AMD Radeon RX 7600M XT', 'AMD Radeon RX 9070 XT', 'AMD Radeon RX 9060 XT', 'AMD Radeon(TM) 780M', 'AMD Radeon(TM) 890M Graphics', 'AMD Radeon(TM) 8060S Graphics', 'AMD Radeon PRO W7900') {
        Check ((Test-AmdnrCard $n) -eq 'yes') "made for: $n"
    }
    foreach ($n in 'AMD Radeon RX 5700 XT', 'AMD Radeon RX 580', 'AMD Radeon RX Vega 56', 'AMD Radeon(TM) 610M', 'AMD Radeon(TM) 680M', 'NVIDIA GeForce RTX 4070', 'NVIDIA GeForce RTX 5090', 'Intel(R) Arc(TM) B580 Graphics') {
        Check ((Test-AmdnrCard $n) -eq 'no') "not made for: $n"
    }
    foreach ($n in '', 'AMD Radeon(TM) Graphics', 'AMD Radeon Graphics') { Check ((Test-AmdnrCard $n) -eq 'unknown') "the name does not say it: '$n'" }

    $repo = Join-Path $root 'launcher [1]'; $from = Join-Path $root 'mine [2]'
    $null = [IO.Directory]::CreateDirectory($repo)
    $slot = Join-Path $repo 'amd-sdk\AMDNR'; $dll = Join-Path $from 'OptiScaler.dll'
    New-Dll $dll 'OptiScaler' 'OptiScaler'
    New-Dll (Join-Path $root 'n\a.dll') 'AMDNR 0.3.5' 'Adaptive'
    New-Dll (Join-Path $root 'n\b.dll') 'OptiScaler v0.9.1-final (abc)' 'x'
    New-Dll (Join-Path $root 'n\c.dll') 'OptiScaler Helper' 'Some Tool'
    Check ((Test-AmdnrNamed $dll) -and (Test-AmdnrNamed (Join-Path $root 'n\a.dll')) -and (Test-AmdnrNamed (Join-Path $root 'n\b.dll'))) 'the three ways it can name itself'
    Check (-not (Test-AmdnrNamed (Join-Path $root 'n\c.dll')) -and -not (Test-AmdnrNamed (Join-Path $root 'n\gone.dll'))) 'another tool and a missing file are not it'

    $s = Get-AmdnrState $repo 'NVIDIA GeForce RTX 4070'
    Check ($s.State -eq 'card' -and -not $s.Usable -and $s.Subs[0].Args[0] -eq 'NVIDIA GeForce RTX 4070') 'a card it is not made for: greyed out, with the card in the reason'
    $s = Get-AmdnrState $repo $rx
    Check ($s.State -eq 'none' -and $s.Usable -and -not $s.CanSwitch -and -not $s.On) 'no copy: nothing to switch on'

    # What is refused, and that nothing is copied then.
    Put (Join-Path $from 'other.dll')
    Check ((Import-AmdnrCopy (Join-Path $from 'other.dll') $repo).Key -eq 'err_name') 'a file of another name is refused'
    Check ((Import-AmdnrCopy (Join-Path $from 'gone\OptiScaler.dll') $repo).Key -eq 'err_name') 'a missing file is refused'
    $bad = Join-Path $root 'bad\OptiScaler.dll'; New-Dll $bad 'Something' 'Else'
    Check ((Import-AmdnrCopy $bad $repo).Key -eq 'err_unknown') 'a file that names itself otherwise is refused'
    $game = Join-Path $root 'game\OptiScaler.dll'; New-Dll $game 'OptiScaler' 'OptiScaler'; Put (Join-Path $root 'game\game.exe')
    $r = Import-AmdnrCopy $game $repo
    Check ($r.Key -eq 'err_folder' -and $r.Args[0] -eq 'game.exe') 'the folder of a game is refused, and its program named'
    $up = Join-Path $repo 'OptiScaler.dll'; New-Dll $up 'OptiScaler' 'OptiScaler'
    Check ((Import-AmdnrCopy $up $repo).Key -eq 'err_folder') "the launcher's own folder is refused"
    [IO.File]::Delete($up)
    Check (-not (Test-Path -LiteralPath $slot) -and -not (Test-Path -LiteralPath "$slot.part")) 'nothing was copied so far'
    $amdnrMostFiles = 2
    Check ((Import-AmdnrCopy $dll $repo).Ok) 'two files are within a limit of two'
    Put (Join-Path $from 'third.dll')
    Check ((Import-AmdnrCopy $dll $repo).Key -eq 'err_folder') 'three are not'
    $amdnrMostFiles = 3000
    Check ((Remove-AmdnrCopy $repo).Ok -and -not (Test-Path -LiteralPath $slot)) 'the slot is emptied'

    # A whole copy, with what does not belong beside a game left out.
    Put (Join-Path $from 'OptiScaler.ini') "[FrameGen]`r`nFGInput=auto"
    Put (Join-Path $from 'OptiScaler\streamline\x.dll') 'deep'
    foreach ($f in 'AMDNR-Launcher.exe', 'setup.bat', 'a.ps1', 'pack.zip') { Put (Join-Path $from $f) }
    [IO.File]::SetAttributes($dll, 'ReadOnly')
    $r = Import-AmdnrCopy $dll $repo
    Check ($r.Ok -and $r.Key -eq 'copied' -and [IO.File]::ReadAllText((Join-Path $slot 'OptiScaler\streamline\x.dll')) -eq 'deep') 'the folder is copied with what is below it'
    Check (@(Get-ChildItem -LiteralPath $slot -Recurse -File | Where-Object { $_.Extension -in '.exe', '.bat', '.ps1', '.zip' }).Count -eq 0) 'programs, scripts and archives are left out'
    Check (Test-Path -LiteralPath (Join-Path $from 'AMDNR-Launcher.exe')) "the player's own folder is as it was"
    $s = Get-AmdnrState $repo $rx
    Check ($s.State -eq 'ready' -and -not $s.On -and $s.CanSwitch -and (Keys $s) -eq 'found no_runtime') 'a copy is off until it is switched on; the missing runtime is said'
    Put (Join-Path $from 'MochizukiNrRuntime.dll')
    Put (Join-Path $slot 'OptiScaler.ini') 'mine'
    $r = Import-AmdnrCopy $dll $repo
    Check ($r.Ok -and [IO.File]::ReadAllText((Join-Path $slot 'OptiScaler.ini')) -eq 'mine') "a newer copy keeps the settings of the tool's own menu"
    $s = Get-AmdnrState $repo $rx
    Check ((Keys $s) -eq 'found' -and $s.Subs[0].Args[0] -eq 'OptiScaler.dll, OptiScaler.ini, MochizukiNrRuntime.dll') 'with the runtime there it is found whole'
    Check ((Import-AmdnrCopy (Join-Path $slot 'OptiScaler.dll') $repo).Ok -and (Test-Path -LiteralPath (Join-Path $slot 'OptiScaler.dll'))) 'the copy already there can be picked'

    # The game holds the DLL: neither a new copy nor a removal may leave half of it.
    $held = [IO.File]::Open((Join-Path $slot 'OptiScaler.dll'), 'Open', 'Read', 'Read')
    $i = Import-AmdnrCopy $dll $repo; $d = Remove-AmdnrCopy $repo
    $held.Dispose()
    Check ($i.Key -eq 'err_copy' -and $d.Key -eq 'err_copy' -and (Test-Path -LiteralPath (Join-Path $slot 'OptiScaler\streamline\x.dll')) -and (Get-AmdnrState $repo $rx).State -eq 'ready') 'a copy in use stays whole, and it is said'
    Check (-not (Test-Path -LiteralPath "$slot.part") -and -not (Test-Path -LiteralPath "$slot.old")) 'and no half copy is left'

    # On, and what the last start said.
    $on = @{ XIAOHU_AMDNR = '1' }
    Check ((Get-AmdnrState $repo $rx $on).State -eq 'on' -and (Get-AmdnrState $repo $rx @{ VICTORY_AMDNR = 'on' }).On -and -not (Get-AmdnrState $repo $rx @{ XIAOHU_AMDNR = '0'; VICTORY_AMDNR = '1' }).On) 'switched on by either name, the first one counts'
    $at = '2026-12-26T12:00:00.000000Z  INFO xiaohu::amdnr: AMDNR: '
    $said = { param([string[]]$t) Read-AmdnrAnswer (@('some other line') + @($t | ForEach-Object { "$at$_" })) }
    Check ((Get-AmdnrState $repo $rx $on (& $said 'loaded OptiScaler.dll from the slot')).State -eq 'ran') 'it was loaded'
    $s = Get-AmdnrState $repo $rx $on (& $said 'not loaded: the last 2 starts with it ended early')
    Check ($s.State -eq 'out' -and $s.Subs[-1].Args[0] -eq 'the last 2 starts with it ended early') 'it was left out, and why'
    Check ((Keys (Get-AmdnrState $repo $rx @{ XIAOHU_AMDNR = '1'; XIAOHU_MFG_UNLOCKER = '1' })) -like '*unlocker*') 'MFG Unlocker on as well is said'
    Check ((Get-AmdnrState $repo 'AMD Radeon RX 5700 XT' $on).State -eq 'card') 'and on another card it stays grey'

    # One under a name Windows loads by itself; ReShade under the same name is none of our business.
    New-Dll (Join-Path $repo 'target\release\dxgi.dll') 'ReShade' 'ReShade'
    Check ((Keys (Get-AmdnrState $repo $rx)) -notlike '*beside*') 'another tool beside victory.exe is not taken for one'
    New-Dll (Join-Path $repo 'target\release\winmm.dll') 'OptiScaler' 'OptiScaler'
    $s = Get-AmdnrState $repo $rx
    Check ($s.Subs[-1].Key -eq 'beside' -and $s.Subs[-1].Args[0] -eq 'winmm.dll') 'a copy beside victory.exe is named'

    # The slot led elsewhere: nothing is copied or removed there.
    $null = Remove-AmdnrCopy $repo
    $else = Join-Path $root 'elsewhere'; Put (Join-Path $else 'keep.txt')
    $null = New-Item -ItemType Junction -Path ($slot -replace '\[', '`[' -replace '\]', '`]') -Target $else -ErrorAction SilentlyContinue
    if (-not (Test-Path -LiteralPath $slot)) { $null = cmd /c mklink /J "$slot" "$else" }
    Check ((Test-Path -LiteralPath $slot) -and (Import-AmdnrCopy $dll $repo).Key -eq 'err_copy' -and (Remove-AmdnrCopy $repo).Key -eq 'err_copy' -and (Test-Path -LiteralPath (Join-Path $else 'keep.txt'))) 'a link in place of the slot is not followed'
    [IO.Directory]::Delete($slot)

    # The words: every text used is there in every language, and the English in the script is that of en.json.
    $source = [IO.File]::ReadAllText((Join-Path $PSScriptRoot '..\launch-checks.ps1')) + [IO.File]::ReadAllText((Join-Path $PSScriptRoot '..\launcher-gui.ps1'))
    $locales = @(Get-ChildItem -LiteralPath (Join-Path $PSScriptRoot '..\..\locales') -Filter '*.json')
    $missing = @(foreach ($l in $locales) {
            $m = ([IO.File]::ReadAllText($l.FullName, [Text.Encoding]::UTF8) | ConvertFrom-Json).messages
            foreach ($k in $amdnrEnglish.Keys) {
                $t = [string]$m."launcher.amdnr.$k"
                if (-not $t -or $t.Contains('{0}') -ne $amdnrEnglish[$k].Contains('{0}')) { "$($l.BaseName):$k" }
                elseif ($l.BaseName -eq 'en' -and $t -cne $amdnrEnglish[$k]) { "en:$k differs" }
            }
        })
    Check ($locales.Count -eq 12 -and $missing.Count -eq 0) "every text in $($locales.Count) languages $($missing -join ' ')"
    Check (@($amdnrEnglish.Keys | Where-Object { -not $source.Contains("'$_'") }).Count -eq 0) 'no text without a use'

    # The program looks in the same folder and says the words read here.
    $rs = [IO.File]::ReadAllText((Join-Path $PSScriptRoot '..\..\apps\xiaohu\src\amdnr.rs'))
    foreach ($words in '["amd-sdk", "AMDNR"]', '"OptiScaler.dll"', 'AMDNR: loaded ', 'AMDNR: the start came through', 'AMDNR: not loaded: ', '"XIAOHU_AMDNR", "VICTORY_AMDNR"') {
        Check ($rs.Contains($words)) "the program still says: $words"
    }
}
finally {
    if (Test-Path -LiteralPath $root) {
        Get-ChildItem -LiteralPath $root -Recurse -File -Force | ForEach-Object { $_.Attributes = 'Normal' }
        Remove-Item -LiteralPath $root -Recurse -Force
    }
}
Write-Host $(if ($fails) { "$fails failed" } else { 'all good' })
exit $(if ($fails) { 1 } else { 0 })
