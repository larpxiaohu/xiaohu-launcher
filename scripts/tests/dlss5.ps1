# Test of the DLSS 5 row and import (scripts\launch-checks.ps1: Read-Dlss5Answer, Get-Dlss5State, Import-Dlss5File).
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\tests\dlss5.ps1 [-Work <folder>]
# No such file is needed: the answer about the signature is given in, and once taken from Windows for a file that has
# none. Makes its folders under -Work (default: the TEMP folder) and removes what it made. Opens no window.
param([string]$Work = '')
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\launch-checks.ps1')
if (-not $Work) { $Work = $env:TEMP }
$root = Join-Path $Work ("dlss5-test-{0}" -f $PID)
$fails = 0
function Check([bool]$ok, [string]$what) { if ($ok) { Write-Host "ok   $what" } else { Write-Host "FAIL $what"; $script:fails++ } }
$good = { param($p) '' }
$bad = { param($p) 'HashMismatch' }
try {
    $repo = Join-Path $root 'launcher [1]'; $from = Join-Path $root 'from'
    foreach ($d in $repo, $from) { $null = [IO.Directory]::CreateDirectory($d) }
    $mine = Join-Path $from 'nvngx_dlssnr.dll'; [IO.File]::WriteAllText($mine, 'one')
    $put = Join-Path $repo 'nvidia-sdk\DLSS5\nvngx_dlssnr.dll'

    # The states, in the order a player meets them.
    $s = Get-Dlss5State $repo '621.47' $null $good
    Check ($s.State -eq 'none' -and $s.Sub -like '*nvidia-sdk\DLSS5*' -and $s.Sub -like '*nvngx_dlssnr.dll*') 'no file: the row names the file and its folder'

    $r = Import-Dlss5File $mine $repo $bad
    Check (-not $r.Ok -and $r.Text -like '*not signed by NVIDIA*' -and -not (Test-Path -LiteralPath $put)) 'a changed file is refused and not copied'
    $r = Import-Dlss5File $mine $repo
    Check (-not $r.Ok -and -not (Test-Path -LiteralPath $put)) "Windows' own answer for a file without a signature refuses it ($($r.Text))"
    $other = Join-Path $from 'nvngx_dlss.dll'; [IO.File]::WriteAllText($other, 'x')
    $r = Import-Dlss5File $other $repo $good
    Check (-not $r.Ok -and $r.Text -like '*called nvngx_dlssnr.dll*') 'a file of another name is refused'
    Check (-not (Import-Dlss5File (Join-Path $from 'gone.dll') $repo $good).Ok) 'a missing file is refused'

    $r = Import-Dlss5File $mine $repo $good
    Check ($r.Ok -and [IO.File]::ReadAllText($put) -eq 'one' -and -not (Test-Path -LiteralPath "$put.part")) 'a good file is copied into its folder, also below a folder with [ ] in its name'
    [IO.File]::WriteAllText($mine, 'two')
    $r = Import-Dlss5File $mine $repo $good
    Check ($r.Ok -and [IO.File]::ReadAllText($put) -eq 'two') 'a newer one takes its place'
    $r = Import-Dlss5File $put $repo $good
    Check ($r.Ok -and [IO.File]::ReadAllText($put) -eq 'two') 'the file already there can be picked'
    # A read-only file of the player's, while the game holds the one that is there: nothing of the try may stay in the way.
    [IO.File]::SetAttributes($mine, 'ReadOnly')
    $held = [IO.File]::Open($put, 'Open', 'Read', 'Read')
    $r = Import-Dlss5File $mine $repo $good
    $held.Dispose()
    Check (-not $r.Ok -and -not (Test-Path -LiteralPath "$put.part")) 'a read-only file, with the old one in use: refused, and no half copy is left'
    $r = Import-Dlss5File $mine $repo $good
    Check ($r.Ok -and -not (Test-Path -LiteralPath "$put.part")) 'and it is taken once the old one is free'
    $r = Import-Dlss5File $mine $repo $good
    Check $r.Ok 'and once more'
    [IO.File]::SetAttributes($mine, 'Normal')

    # The log of a game that is running, held open for writing.
    $log = Join-Path $from 'play.log'
    $w = [IO.File]::Open($log, 'Create', 'Write', 'ReadWrite')
    $b = [Text.Encoding]::UTF8.GetBytes("one`r`nx DLSS 5: running, 1.0 ms`r`ntwo`r`n"); $w.Write($b, 0, $b.Length); $w.Flush()
    $got = @(Get-Dlss5LogLines $log)
    $w.Dispose()
    Check ($got.Count -eq 1 -and (Read-Dlss5Answer $got).State -eq 'running') 'a log the game is writing is read'
    Check (@(Get-Dlss5LogLines '').Count -eq 0 -and (Read-Dlss5Answer (Get-Dlss5LogLines '')).State -eq '') 'no log: nothing said'

    $hold = [IO.File]::Open($put, 'Open', 'Read', 'Read')
    try { $r = Import-Dlss5File $mine $repo $good } finally { $hold.Dispose() }
    Check (-not $r.Ok -and $r.Text -like '*close it first*' -and [IO.File]::ReadAllText($put) -eq 'two' -and -not (Test-Path -LiteralPath "$put.part")) 'a file in use stays, and it is said'

    Check ((Get-Dlss5State $repo '621.47' $null $bad).State -eq 'unsigned') 'a file that is not NVIDIA''s is named as such'
    $s = Get-Dlss5State $repo '32.0.16.1088' $null $good
    Check ($s.State -eq 'driver' -and $s.Sub -like '*616.64*' -and $s.Sub -like '*610.88*') 'an old driver: the least version and the one here'
    Check ((Get-Dlss5State $repo '' $null $good).State -eq 'file') 'a driver that could not be read stops nothing'
    Check ((Get-Dlss5State $repo '621.47' $null $good).State -eq 'file') 'a good file before the first start'

    # The log's lines, as crates\xiaohu-gpu\src\dlss_nr.rs writes them.
    $at = '2026-12-25T12:00:00.000000Z  INFO xiaohu_gpu::dlss_nr: DLSS 5: '
    $answer = { param($t) Read-Dlss5Answer @('some other line', "$at$t available=Some(0)") }
    $yes = & $answer "NVIDIA's answer: it can run here"
    $old = & $answer "NVIDIA's answer: the driver is too old, 620.05 or newer is needed"
    $card = & $answer "NVIDIA's answer: this card is not supported by NVIDIA's file yet"
    $runs = Read-Dlss5Answer @("${at}NVIDIA's answer: it can run here", "${at}running, the first picture was sent to the card")
    $stop = Read-Dlss5Answer @("${at}running, the first picture was sent to the card", "${at}turned itself off, the game's own picture is shown: 8 pictures in a row failed")
    Check ((Read-Dlss5Answer @('nothing of it')).State -eq '' -and $yes.State -eq 'ready') 'the log: nothing, and yes'
    Check ($old.State -eq 'driver' -and $old.Least -eq '620.05') 'the log: a later driver than we know of'
    Check ((Get-Dlss5State $repo '616.64' $old $good).Sub -like '*620.05*') 'the row then names that driver'
    Check ((Get-Dlss5State $repo '621.47' $old $good).State -eq 'file') 'a driver updated since is no longer called old'
    Check ((Get-Dlss5State $repo '621.47' $card $good).State -eq 'card') 'the card is not supported yet'
    Check ((Get-Dlss5State $repo '621.47' $runs $good).State -eq 'running') 'it ran'
    $s = Get-Dlss5State $repo '621.47' $stop $good
    Check ($s.State -eq 'stopped' -and $s.Sub -like '*8 pictures in a row failed*') 'it turned itself off, and why'

    # The words of the program are the ones read here.
    $source = [IO.File]::ReadAllText((Join-Path $PSScriptRoot '..\..\crates\xiaohu-gpu\src\dlss_nr.rs'))
    foreach ($words in "DLSS 5: NVIDIA's answer: {}", 'it can run here', 'the driver is too old, {} or newer is needed', "this card is not supported by NVIDIA's file yet",
        'DLSS 5: running, the first picture', "DLSS 5: turned itself off, the game's own picture is shown: {why}", 'const LEAST_DRIVER: u32 = 61664;', '["nvidia-sdk", "DLSS5"]') {
        Check ($source.Contains($words)) "the program still says: $words"
    }
    Check ($dlss5Driver -eq '616.64' -and $dlss5Folder -eq 'nvidia-sdk\DLSS5') 'the same driver and folder in both'
}
finally { if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force } }
Write-Host $(if ($fails) { "$fails failed" } else { 'all good' })
exit $(if ($fails) { 1 } else { 0 })
