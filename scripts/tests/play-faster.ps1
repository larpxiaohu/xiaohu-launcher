# Test of scripts\play-faster.ps1 with made-up cards and settings files. No game, no window, nothing of the player's.
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\tests\play-faster.ps1 [-Work <folder>]
param([string]$Work = $env:TEMP)
$ErrorActionPreference = 'Stop'
$script = Join-Path $PSScriptRoot '..\play-faster.ps1'
$dir = Join-Path $Work "play-faster-test-$PID"
$null = New-Item -ItemType Directory -Force $dir
Get-ChildItem Env: | Where-Object { $_.Name -match '^(XIAOHU|VICTORY)_' } | ForEach-Object { Remove-Item "Env:$($_.Name)" }
$env:XIAOHU_SETTINGS_INI = Join-Path $dir 'settings.ini'   # never the player's own
$fails = 0
$small = 'GI_FILL_FAST=1 DEPTH_COPY_DIRECT=1 SPLIT_AS_MADE=1 CLEAR_BARS_ONLY=1'
$nv = "$small REFLEX=boost BRAIN=1 BRAIN_NEURAL=1 SKIP_HIDDEN=1 QUEUE_BESIDE=1 LET_GO_JOINED=1"
$even = 'FG_EVEN_MVFG=1 FG_BESIDE=1'
function Check([string]$What, [string]$Card, [string]$Lines, [string]$Want, [hashtable]$Env = @{}, [switch]$Neural, [string]$Ini = '') {
    [IO.File]::WriteAllText($env:XIAOHU_SETTINGS_INI, "[picture]`n$Ini`n")
    $file = Join-Path $dir 'settings.txt'; $out = Join-Path $dir 'out.txt'
    [IO.File]::WriteAllText($file, $Lines)
    foreach ($k in $Env.Keys) { Set-Item "Env:$k" $Env[$k] }
    try { & $script -Card $Card -Settings $file -Out $out -Neural:$Neural 6>$null } finally { foreach ($k in $Env.Keys) { Remove-Item "Env:$k" } }
    $got = (@([IO.File]::ReadAllLines($out)) -replace '^XIAOHU_', '') -join ' '
    if ($got -ceq $Want) { Write-Host "ok   $What" } else { Write-Host "FAIL $What`n  got  $got`n  want $Want"; $script:fails++ }
}
try {
    $n = 'NVIDIA GeForce RTX 4070'
    Check 'NVIDIA, nothing set: all of them' $n '' "$nv FRAME_GENERATOR=mvfg $even"
    Check 'an empty line is the default, a comment nothing' $n "XIAOHU_BRAIN=`r`n#XIAOHU_REFLEX=off`r`n" "$nv FRAME_GENERATOR=mvfg $even"
    Check 'what the file says stays, under the old name too' $n "VICTORY_REFLEX=off`nXIAOHU_BRAIN=0`nVICTORY_SKIP_HIDDEN=0`n" "$small QUEUE_BESIDE=1 LET_GO_JOINED=1 FRAME_GENERATOR=mvfg $even"
    Check 'what the environment says stays' $n '' ($nv.Replace(' QUEUE_BESIDE=1', '') + " FRAME_GENERATOR=mvfg $even") @{ XIAOHU_QUEUE_BESIDE = '0' }
    Check 'DLSS by name stays, without what is for MVFG' $n 'VICTORY_MENU_FG_TYPE=dlss' $nv
    Check 'MVFG by name' $n 'VICTORY_MENU_FG_TYPE=mvfg' "$nv $even"
    Check 'chosen in F1, in settings.ini alone' $n '' ($nv.Replace(' REFLEX=boost', '')) -Ini "reflex = off`nframe_generator = dlss"
    Check 'settings.ini as the game writes it' $n '' "$nv FRAME_GENERATOR=mvfg $even" -Ini "reflex = default`nframe_generator = default`nframe_generation = default`nupscaler = default"
    Check 'a row put back there is no choice' $n '' "$nv FRAME_GENERATOR=mvfg $even" -Ini "adaptive_frame = off`nskip_hidden = off"
    Check 'the file goes over settings.ini' $n "VICTORY_REFLEX=`nVICTORY_MENU_FG_TYPE=mvfg" "$nv $even" -Ini "reflex = off`nframe_generator = dlss"
    Check 'the neural button: 4x in settings.ini stays' $n '' $nv -Neural -Ini 'frame_generation = 4x'
    Check 'automatic is no choice' $n 'VICTORY_MENU_FG_TYPE=auto' "$nv FRAME_GENERATOR=mvfg $even"
    Check '4x keeps its generator' $n 'VICTORY_MENU_FRAMEGEN=4' $nv
    Check 'lanes: no second order of the work' $n 'XIAOHU_LANES=1' ($nv.Replace(' QUEUE_BESIDE=1 LET_GO_JOINED=1', '') + " FRAME_GENERATOR=mvfg $even")
    Check 'the neural button: 2x too' $n '' "$nv FRAME_GENERATOR=mvfg $even FRAME_GENERATION=2x" -Neural
    Check 'the neural button: 3x of the player stays' $n 'VICTORY_MENU_FRAMEGEN=3' $nv -Neural
    Check 'the neural button says that frame generation is off' $n 'XIAOHU_FRAME_GENERATION=off' "$nv FRAME_GENERATOR=mvfg $even #SAID=Frame generation is off in your settings, and the neural network works with it: turn it on in F1." -Neural
    Check 'the neural button says that the forecast is off' $n 'XIAOHU_BRAIN_NEURAL=0' ($nv.Replace(' BRAIN_NEURAL=1', '') + " FRAME_GENERATOR=mvfg $even FRAME_GENERATION=2x #SAID=Neural forecast is off in your settings: turn it on in F1.") -Neural
    Check 'the neural button on AMD: said, and only the small ones' 'AMD Radeon RX 9070 XT' '' "$small #SAID=The neural network is for NVIDIA cards for now, so it stays off." -Neural
    foreach ($c in 'AMD Radeon RX 9070 XT', 'AMD Radeon(TM) Graphics', 'Intel(R) Arc(TM) B580 Graphics', 'Microsoft Basic Display Adapter') { Check "${c}: the four small ones" $c '' $small }
} finally { Remove-Item -LiteralPath $dir -Recurse -Force }
if ($fails) { Write-Host "$fails failed"; exit 1 }
Write-Host 'all ok'
