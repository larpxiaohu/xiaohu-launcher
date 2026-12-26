# Every saved choice of the upscaler and of frame generation, through the real start script, for one card of each kind:
#   pwsh -NoProfile -File scripts\tests\saved-choices.ps1 [-Only <name of a card below>] [-Work <folder>] [-Script <play-foxhound.ps1>]
# (powershell 5.1 too; about 40 seconds a card). Nothing is started: a copy of play-foxhound.ps1 ends where its settings are
# whole. What victory.exe makes of them and of victory-settings.txt, which it reads as well, is worked out by the two
# functions below, after resolve_settings_updates (crates\xiaohu-core\src\config.rs) and wanted / resolve_upscaler
# (crates\xiaohu-gpu\src\dlss.rs): change those, change these. Asked of every case:
# - As Series S the game's upscaler is never left alone (black screen).
# - Off by hand (XIAOHU_UPSCALER) apart, a card without DLSS ends with FSR or XeSS as Series S. As Series X, off by hand
#   leaves the game's upscaler alone.
# - The script counts on frame generation exactly where the game runs it (GTX 16).
param([string]$Only = '', [string]$Work = '', [string]$Script = '')
$ErrorActionPreference = 'Stop'
$scripts = Split-Path $PSScriptRoot -Parent
if (-not $Script) { $Script = Join-Path $scripts 'play-foxhound.ps1' }
if (-not $Work) { $Work = if (Test-Path -LiteralPath 'E:\vt\tmp' -PathType Container) { 'E:\vt\tmp' } else { $env:TEMP } }
$root = Join-Path $Work ("saved-choices-{0}-{1}" -f $PID, ([guid]::NewGuid().ToString('N').Substring(0, 6)))
$fsr = Join-Path $root 'amd-sdk\FidelityFX\bin'; $nv = Join-Path $root 'nvidia-sdk\Streamline\bin\x64'; $xe = Join-Path $root 'xess'
Get-ChildItem Env:XIAOHU_*, Env:VICTORY_* -ErrorAction SilentlyContinue | ForEach-Object { Remove-Item "Env:$($_.Name)" }
foreach ($p in (Join-Path $root 'scripts'), $fsr, $nv, $xe, (Join-Path $root 'home')) { [void][IO.Directory]::CreateDirectory($p) }
$env:VICTORY_HOME = Join-Path $root 'home'   # bindings.ini would go there
foreach ($f in 'amd_fidelityfx_loader_dx12.dll', 'amd_fidelityfx_framegeneration_dx12.dll', 'amd_fidelityfx_upscaler_dx12.dll') { [IO.File]::WriteAllText((Join-Path $fsr $f), 'x') }
$stubs = @"

function Get-SelectedCard([string]`$Named = '') { return [pscustomobject]@{ Name = `$global:SavedCard.Name; DedicatedMB = [int64]`$global:SavedCard.MB; DriverVersion = ''; IsIntegrated = `$false } }
function Initialize-FsrFiles { }
function Test-StablePathEnabled { return `$false }
function Get-LaunchReadings { throw 'not read here' }
"@
[IO.File]::WriteAllText((Join-Path $root 'scripts\launch-checks.ps1'), [IO.File]::ReadAllText((Join-Path $scripts 'launch-checks.ps1')) + $stubs)
$t = [IO.File]::ReadAllText($Script).Replace("`r`n", "`n")
$a = $t.IndexOf("& (Join-Path `$PSScriptRoot 'cpu-check.ps1')"); $b = $t.IndexOf('# Auto-wire Xiaohu (XIAOHU_*) paths'); $c = $t.IndexOf('# Compute Xiaohu CLI budgets')
if ($a -lt 0 -or $b -lt $a -or $c -lt $b) { Write-Host 'FAIL play-foxhound.ps1 no longer has the three places this test cuts it at'; exit 1 }
$t = $t.Substring(0, $a) + "`$exeParentDir = 'X:\game'`n" + $t.Substring($b, $c - $b) + "`n`$global:SavedOut = @{ S = `$settings; SeriesS = (`$console -eq 'series-s'); FgOn = [bool]`$fgOn }`nreturn`n"
$t = $t.Replace('(Get-CimInstance Win32_ComputerSystem -OperationTimeoutSec 3 -ErrorAction Stop).TotalPhysicalMemory', '34359738368')
$play = Join-Path $root 'scripts\play-foxhound.ps1'
[IO.File]::WriteAllText($play, $t)

# What the game has in its environment once it has read the file: @{ E = both together; X = named under a XIAOHU_ name }.
function Join-AsGame($Set, $File) {
    $e = @{}
    foreach ($k in $File.Keys) { if ("$($File[$k])".Trim() -and -not ($k -like 'XIAOHU_*' -and "$($Set['VICTORY_' + $k.Substring(7)])".Trim())) { $e[$k] = "$($File[$k])".Trim() } }
    foreach ($k in $Set.Keys) { if ("$($Set[$k])".Trim()) { $e[$k] = "$($Set[$k])".Trim() } }
    return $e
}
$onWords = '1', 'on', 'true', 'yes'; $offWords = '0', 'off', 'false', 'no'
$modes = 'ultraquality', 'quality', 'balanced', 'performance', 'ultraperformance', 'dlaa', 'native'
# unhooked: the game's upscaler left alone; own: the game's own through victory.exe; dlss, fsr, xess.
function Get-GameUpscaler($E, $Card) {
    $up = "$($E.XIAOHU_UPSCALER)"
    if (-not $up) {
        $up = if ($E.VICTORY_PC_FSR -in $onWords) { 'fsr' }
            elseif ($E.VICTORY_MENU_DLSS) { if ($E.VICTORY_MENU_DLSS -in 'off', '0') { 'off' } elseif ($E.VICTORY_MENU_DLSS -in $modes) { 'dlss' } }
            elseif ($E.VICTORY_DLSS -in $onWords) { 'dlss' } elseif ($E.VICTORY_DLSS -in $offWords) { 'off' }
    }
    if (-not $up) { $up = "$($E.VICTORY_UPSCALER)" }
    if ($up -in 'off', '0') { return $(if ($E.VICTORY_DLSS -eq '1' -or $E.VICTORY_PC_FSR -eq '1') { 'own' } else { 'unhooked' }) }
    if ($up -in 'fsr', '2') { return 'fsr' }
    if ($up -in 'dlss', '1') { return $(if ($Card.Dlss) { 'dlss' } else { 'own' }) }
    if ($Card.Xess -and ($up -in 'xess', '3' -or $Card.Name -like 'Intel*')) { return 'xess' }
    return $(if ($Card.Dlss) { 'dlss' } else { 'fsr' })
}
function Test-GameFrameGen($E) {
    $v = "$($E.XIAOHU_FRAME_GENERATION)"
    if (-not $v) {
        $fsrOn = $E.VICTORY_FSR_FRAMEGEN -and $E.VICTORY_FSR_FRAMEGEN -notin $offWords
        $v = if ($E.VICTORY_FRAMEGEN -in $offWords -and -not $fsrOn) { 'off' }
            elseif ($E.VICTORY_FRAMEGEN_X -and $E.VICTORY_FRAMEGEN -notin $offWords) { $E.VICTORY_FRAMEGEN_X }
            elseif ($E.VICTORY_FRAMEGEN -match '^[2-6]x?$') { $E.VICTORY_FRAMEGEN }
            elseif ($E.VICTORY_MENU_FRAMEGEN) { $E.VICTORY_MENU_FRAMEGEN }
            elseif ($E.VICTORY_FRAMEGEN -in $onWords -or $fsrOn) { '2x' } else { 'off' }
    }
    return $v -notin $offWords
}
$cards = @(
    @{ Id = 'gtx16'; Name = 'NVIDIA GeForce GTX 1660'; MB = 6144 }, @{ Id = 'gtx16-old'; Name = 'NVIDIA GeForce GTX 1660'; MB = 6144; More = 'XIAOHU_GTX16_FSR=0' },
    @{ Id = 'amd'; Name = 'AMD Radeon RX 6600'; MB = 8176 }, @{ Id = 'amd-plain'; Name = 'AMD Radeon(TM) Graphics'; MB = 2048 },
    @{ Id = 'intel'; Name = 'Intel(R) Arc(TM) A770 Graphics'; MB = 16128 }, @{ Id = 'intel-xess'; Name = 'Intel(R) Arc(TM) A770 Graphics'; MB = 16128; Xess = $true },
    @{ Id = 'rtx'; Name = 'NVIDIA GeForce RTX 4070'; MB = 12010; Dlss = $true }, @{ Id = 'rtx-no-files'; Name = 'NVIDIA GeForce RTX 4070'; MB = 12010 })
$asS = @{ SeriesS = $true; Res = '1080'; Dlss = 'balanced'; RenderScale = '0.58'; FrameGen = $true; More = @{ VICTORY_LAUNCHER_MODE = '3' } }
$asX = @{ Dlss = 'balanced'; RenderScale = '0.58'; FrameGen = $true; More = @{ VICTORY_LAUNCHER_MODE = '1' } }
# $null: no such line in the file; '': an empty one, which the F1 menu writes to take a choice back.
$rows = [ordered]@{ VICTORY_UPSCALER = $null, '', 'dlss', 'fsr', 'xess', 'off'; VICTORY_PC_FSR = $null, '', '1'; VICTORY_MENU_DLSS = $null, '', 'off', 'quality'
    XIAOHU_UPSCALER = $null, '', 'off', 'fsr', 'dlss'; VICTORY_MENU_FG_TYPE = $null, 'mvfg' }
$fgRows = [ordered]@{ XIAOHU_FRAME_GENERATION = $null, '2x', 'off'; VICTORY_FRAMEGEN_X = $null, '2', '0'; VICTORY_FRAMEGEN = $null, '1', '0', '2'; VICTORY_MENU_FRAMEGEN = $null, '', '0', '2'; VICTORY_FRAME_GENERATION = $null, '2x' }
function Get-Files($Rows) {
    $all = @(, @{})
    foreach ($k in $Rows.Keys) { $all = @(foreach ($f in $all) { foreach ($v in $Rows[$k]) { $n = $f.Clone(); if ($null -ne $v) { $n[$k] = $v }; $n } }) }
    return $all
}
$fails = 0
foreach ($card in $cards) {
    if ($Only -and $card.Id -ne $Only) { continue }
    $global:SavedCard = $card
    foreach ($f in 'nvngx_dlss.dll', 'nvngx_dlssg.dll', 'sl.interposer.dll') { $p = Join-Path $nv $f; if ($card.Dlss) { [IO.File]::WriteAllText($p, 'x') } elseif ([IO.File]::Exists($p)) { [IO.File]::Delete($p) } }
    $p = Join-Path $xe 'libxess.dll'; if ($card.Xess) { [IO.File]::WriteAllText($p, 'x') } elseif ([IO.File]::Exists($p)) { [IO.File]::Delete($p) }
    $sets = @(@{ Files = @(Get-Files $rows); Fg = $false }); if ($card.Id -eq 'gtx16') { $sets += @{ Files = @(Get-Files $fgRows); Fg = $true } }
    $bad = New-Object System.Collections.ArrayList; $ends = @{}; $count = 0
    foreach ($set in $sets) { foreach ($file in $set.Files) { foreach ($opts in $asS, $asX) {
        $lines = @($file.Keys | Sort-Object | ForEach-Object { "$_=$($file[$_])" }); if ($card.More) { $lines += $card.More }
        [IO.File]::WriteAllText((Join-Path $root 'victory-settings.txt'), ($lines -join "`r`n") + "`r`n")
        $global:SavedOut = $null; $count++
        $case = "$(if ($opts.SeriesS) { 'mode 3' } else { 'mode 1' }), file: $($lines -join ' ')"
        try { & $play -Exe 'X:\game\g.exe' @opts *> $null } catch { [void]$bad.Add("$case -> $_"); continue }
        $out = $global:SavedOut
        if (-not $out) { [void]$bad.Add("$case -> the script ended early"); continue }
        $e = Join-AsGame $out.S $file
        $up = Get-GameUpscaler $e $card
        $ends["$(if ($out.SeriesS) { 'S' } else { 'X' }) $up"]++
        if ($out.SeriesS -and $up -eq 'unhooked') { [void]$bad.Add("$case -> black screen") }
        if ($out.SeriesS -and $up -eq 'own' -and -not $card.Dlss -and -not $card.Name.Contains('RTX') -and $file.XIAOHU_UPSCALER -ne 'off') { [void]$bad.Add("$case -> the game's own upscaler") }
        if ($file.XIAOHU_UPSCALER -eq 'off' -and -not $out.SeriesS -and $up -ne 'unhooked') { [void]$bad.Add("$case -> off by hand, and yet $up") }
        if ($file.XIAOHU_UPSCALER -eq 'off' -and $opts.Res -ne '1080' -and $card.Dlss -and $out.SeriesS) { [void]$bad.Add("$case -> off by hand made it Series S") }
        if ($set.Fg -and $out.FgOn -ne (Test-GameFrameGen $e)) { [void]$bad.Add("$case -> frame generation: script $($out.FgOn), game $(-not $out.FgOn)") }
    } } }
    Write-Host "$(if ($bad.Count) { 'FAIL' } else { 'ok  ' }) $($card.Id): $count cases; $(($ends.Keys | Sort-Object | ForEach-Object { "$_ $($ends[$_])" }) -join ', ')"
    if ($bad.Count) { $fails++; Write-Host "     $($bad.Count) wrong, the shortest:"; $bad | Sort-Object Length | Select-Object -First 5 | ForEach-Object { Write-Host "     $_" } }
}
Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
if ($fails) { Write-Host "$fails card(s) FAILED"; exit 1 }
Write-Host 'saved choices: all ok'
exit 0