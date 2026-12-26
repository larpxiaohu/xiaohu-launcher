# What the player chose besides the size (chosen-size.ps1), against every mode, through the real start script: the upscaler, its
# mode, frame generation and its generator, the frame-rate cap, Reflex, mouse and keyboard; and that sharpening, the DLSS
# preset and ray tracing, which no mode names, stay as chosen.
#   pwsh -NoProfile -File scripts\tests\chosen-rows.ps1 [-Work <folder>] [-Script <play-foxhound.ps1>] [-Before <an older one>] [-All]
# (powershell 5.1 too). Nothing is started: a copy of play-foxhound.ps1 ends where its settings are whole. Four questions:
# 1. A choice that stands in settings.ini alone (a new version's folder) must give the very start its line in
#    victory-settings.txt gives (the folder it was made in): every row, every mode, one card of each kind.
# 2. Which one counts where several speak: worked out by Get-Game, after resolve_settings_updates
#    (crates\xiaohu-core\src\config.rs) and env_with / load (crates\xiaohu-hle\src\settings.rs): change those, change this.
#    What the case does not name must be as where nobody chose.
# 3. Where nobody chose, nothing comes of settings.ini; with -Before also: the same start as that script gives.
# 4. The last choice made by hand counts, in F1 or in the launcher, also from a new folder: the launcher's own functions
#    (taken out of launcher-gui.ps1) and its schema of the menu for the self-test, with a settings.ini as the game writes it.
param([string]$Work = '', [string]$Script = '', [string]$Before = '', [switch]$All)
$ErrorActionPreference = 'Stop'
$scripts = Split-Path $PSScriptRoot -Parent
if (-not $Script) { $Script = Join-Path $scripts 'play-foxhound.ps1' }
if (-not $Work) { $Work = if (Test-Path -LiteralPath 'E:\vt\tmp' -PathType Container) { 'E:\vt\tmp' } else { $env:TEMP } }
$root = Join-Path $Work ("chosen-rows-{0}-{1}" -f $PID, ([guid]::NewGuid().ToString('N').Substring(0, 6)))
$local = Join-Path $root 'local'; $nv = Join-Path $root 'nvidia-sdk\Streamline\bin\x64'; $fsr = Join-Path $root 'amd-sdk\FidelityFX\bin'; $xe = Join-Path $root 'xess'
foreach ($p in (Join-Path $root 'scripts'), $nv, $fsr, $xe, (Join-Path $local 'victory\data\7952987A')) { [void][IO.Directory]::CreateDirectory($p) }
foreach ($f in 'amd_fidelityfx_loader_dx12.dll', 'amd_fidelityfx_framegeneration_dx12.dll', 'amd_fidelityfx_upscaler_dx12.dll') { [IO.File]::WriteAllText((Join-Path $fsr $f), 'x') }
$file = Join-Path $root 'victory-settings.txt'; $ini = Join-Path $local 'victory\data\7952987A\settings.ini'
$stubs = @"

function Get-SelectedCard([string]`$Named = '') { return [pscustomobject]@{ Name = `$global:RowsCard.Name; DedicatedMB = [int64]`$global:RowsCard.MB; DriverVersion = ''; IsIntegrated = `$false } }
function Initialize-FsrFiles { }
function Test-StablePathEnabled { return `$false }
function Get-LaunchReadings { throw 'not read here' }
"@
[IO.File]::WriteAllText((Join-Path $root 'scripts\launch-checks.ps1'), [IO.File]::ReadAllText((Join-Path $scripts 'launch-checks.ps1')) + $stubs)
function New-CutScript([string]$From, [string]$Name) {
    $t = [IO.File]::ReadAllText($From).Replace("`r`n", "`n")
    $a = $t.IndexOf("& (Join-Path `$PSScriptRoot 'cpu-check.ps1')"); $b = $t.IndexOf('# Auto-wire Xiaohu (XIAOHU_*) paths'); $c = $t.IndexOf('# Compute Xiaohu CLI budgets')
    if ($a -lt 0 -or $b -lt $a -or $c -lt $b) { Write-Host "FAIL $From no longer has the three places this test cuts it at"; exit 1 }
    $t = $t.Substring(0, $a) + "`$exeParentDir = 'X:\game'`n" + $t.Substring($b, $c - $b) + "`n`$global:RowsOut = @{ S = `$settings; Console = `$console; Fg = [bool]`$fgOn }`nreturn`n"
    $t = $t.Replace('(Get-CimInstance Win32_ComputerSystem -OperationTimeoutSec 3 -ErrorAction Stop).TotalPhysicalMemory', '68719476736')
    $to = Join-Path $root "scripts\$Name"
    [IO.File]::WriteAllText($to, $t)
    return $to
}
$play = New-CutScript $Script 'play-foxhound.ps1'

# The options of each mode, out of play-gta6-framegen.ps1 itself.
$gta = [IO.File]::ReadAllText((Join-Path $scripts 'play-gta6-framegen.ps1'))
$dlssPreset = 'performance'; $scaleInfo = @{ Value = '0.58' }
$modes = [ordered]@{}
foreach ($m in [regex]::Matches($gta, "(?m)^\s+'(\d)' \{ \`$opts = (@\{.*?\}); \`$what")) { $modes[$m.Groups[1].Value] = & ([scriptblock]::Create($m.Groups[2].Value)) }
$modes['16'] = @{ SeriesS = $true; Res = '1080'; Dlss = $dlssPreset; RenderScale = '0.58'; Ram16 = $true }
if ($modes.Count -ne 9) { Write-Host "FAIL $($modes.Count) modes read out of play-gta6-framegen.ps1 instead of 9"; exit 1 }

$cards = [ordered]@{
    rtx = @{ Name = 'NVIDIA GeForce RTX 4070'; MB = 12010; Dlss = $true }; amd = @{ Name = 'AMD Radeon RX 6600'; MB = 8176 }
    intel = @{ Name = 'Intel(R) Arc(TM) A770 Graphics'; MB = 16128; Xess = $true }; gtx16 = @{ Name = 'NVIDIA GeForce GTX 1660'; MB = 6144 }
}
function Set-Card([string]$Id) {
    $global:RowsCard = $cards[$Id]
    foreach ($f in 'nvngx_dlss.dll', 'nvngx_dlssg.dll', 'sl.interposer.dll') { $p = Join-Path $nv $f; if ($cards[$Id].Dlss) { [IO.File]::WriteAllText($p, 'x') } elseif ([IO.File]::Exists($p)) { [IO.File]::Delete($p) } }
    $p = Join-Path $xe 'libxess.dll'; if ($cards[$Id].Xess) { [IO.File]::WriteAllText($p, 'x') } elseif ([IO.File]::Exists($p)) { [IO.File]::Delete($p) }
}
$clear = { Get-ChildItem Env:XIAOHU_*, Env:VICTORY_*, Env:GTA6_* -ErrorAction SilentlyContinue | ForEach-Object { Remove-Item "Env:$($_.Name)" } }
$put = { param($Path, $Text) if ($Text) { [IO.File]::WriteAllText($Path, ($Text -replace "`n", "`r`n") + "`r`n") } elseif ([IO.File]::Exists($Path)) { [IO.File]::Delete($Path) } }
function Read-Lines([string]$Path) {
    $h = @{}
    if ([IO.File]::Exists($Path)) { foreach ($l in [IO.File]::ReadAllLines($Path)) { if ($l -match '^\s*(\w+)\s*=\s*([^;#]*?)\s*(?:[;#].*)?$') { $h[$Matches[1]] = $Matches[2] } } }
    return $h
}
# One start. $Case: File, Ini, Env, More, Scale (the render scale as play-gta6-framegen.ps1 hands it on). $Again: in the window as it is.
function Invoke-Start([string]$With, [string]$Mode, $Case, [switch]$Again) {
    if ($Again -and $Case.Restart) {
        # What F1's "Save & Restart" clears of these (RESTART_CLEAR_ENV, crates\xiaohu-hle\src\settings\menu.rs).
        foreach ($k in 'FRAME_GENERATION', 'FRAME_GENERATOR', 'UPSCALER', 'UPSCALER_SCALE', 'RESOLUTION', 'FRAME_RATE', 'REFLEX', 'SHARPENING', 'CONTROLS', 'CONTROLS_INI', 'MNK_DEFAULTED', 'DLSS_PRESET', 'HW_RT') { Remove-Item "Env:XIAOHU_$k" -ErrorAction SilentlyContinue }
        $env:VICTORY_MENU_RESTART = '1'
        $global:XiaohuOwnFrameGen = $null; $global:XiaohuOwnSize = $null; $global:XiaohuOwnChoices = $null
        $Case = $Case.Clone()
        if ($Case.ContainsKey('Later')) { $Case.File = $Case.Later; $Case.Ini = $Case.LaterIni }
    }
    if (-not $Again) {
        & $clear
        $global:XiaohuOwnFrameGen = $null; $global:XiaohuOwnSize = $null; $global:XiaohuOwnChoices = $null
        $env:LOCALAPPDATA = $local
        if ($Case.Env) { foreach ($k in $Case.Env.Keys) { Set-Item "Env:$k" $Case.Env[$k] } }
    }
    & $put $file $Case.File
    if ($Case.IniText) { [IO.File]::WriteAllText($ini, $Case.IniText) }
    else { & $put $ini $(if ($Case.Ini) { "; a comment`n[picture]`n$($Case.Ini)" } else { '' }) }
    $opts = $modes[$Mode].Clone(); $opts.More = @{ VICTORY_LAUNCHER_MODE = $Mode }
    if ($Case.Scale) { $opts.RenderScale = $Case.Scale }
    if ($Case.More) { foreach ($k in $Case.More.Keys) { $opts.More[$k] = $Case.More[$k] } }
    $global:RowsOut = $null
    try { & $With -Exe 'X:\game\g.exe' @opts *> $null } catch { return @{ Why = "$_" } }
    if (-not $global:RowsOut) { return @{ Why = 'the script ended early' } }
    foreach ($k in $global:RowsOut.S.Keys) { Set-Item "Env:$k" $global:RowsOut.S[$k] }
    $around = @{}; Get-ChildItem Env:XIAOHU_* -ErrorAction SilentlyContinue | Where-Object { $_.Name -notmatch '^XIAOHU_FRAME(_GENERATION|_GENERATOR|GEN|GEN_X)$' } | ForEach-Object { $around[$_.Name] = $_.Value }
    return @{ S = $global:RowsOut.S; Around = $around; Console = $global:RowsOut.Console; Fg = $global:RowsOut.Fg }
}
function Format-Start($Out) { if ($Out.Why) { return "!$($Out.Why)" }; return "$($Out.Console) $($Out.Fg) " + (@($Out.S.Keys | Where-Object { $_ -ne 'VICTORY_MENU_PLAY' } | Sort-Object | ForEach-Object { "$_=$($Out.S[$_])" }) -join ' ') }
$off = '0', 'off', 'false', 'no'; $on = '1', 'on', 'true', 'yes'
# What the game makes of a start, of victory-settings.txt and of settings.ini.
function Get-Game($Out) {
    if ($Out.Why) { return @{ upscaler = $Out.Why } }
    $said = Read-Lines $file; $rows = Read-Lines $ini
    $given = @{}
    foreach ($from in $Out.Around, $Out.S) { foreach ($k in $from.Keys) { if ("$($from[$k])".Trim()) { $given[$k] = "$($from[$k])".Trim() } } }
    $e = @{}
    foreach ($k in $said.Keys) { if ($said[$k] -and -not ($k -like 'XIAOHU_*' -and $given['VICTORY_' + $k.Substring(7)])) { $e[$k] = $said[$k] } }
    foreach ($k in $given.Keys) { $e[$k] = $given[$k] }
    # The last word: settings.ini, unless the file has an empty line for the row.
    $orIni = { param($Value, $Row, $Line) if ($Value) { return "$Value" }; if ($said.ContainsKey($Line) -and -not $said[$Line]) { return 'default' }; $v = "$($rows[$Row])"; if ($v) { $v } else { 'default' } }
    $scales = @{ ultraquality = '0.77'; quality = '0.6667'; balanced = '0.58'; performance = '0.5'; ultraperformance = '0.3333'; dlaa = '1.0' }
    if ($said['VICTORY_MENU_FG_TYPE'] -eq 'auto') { $said['VICTORY_MENU_FG_TYPE'] = '' }   # the row's "default"
    $menu = "$($e.VICTORY_MENU_DLSS)"
    $up = "$($e.XIAOHU_UPSCALER)"; $scale = "$($e.XIAOHU_UPSCALER_SCALE)"
    if ($e.VICTORY_PC_FSR -in $on) {
        if (-not $up) { $up = 'fsr' }
        if (-not $scale) { $scale = $scales[$menu]; if (-not $scale) { $scale = $scales["$($e.VICTORY_DLSS_MODE)"] } }
    } elseif ($menu) {
        if (-not $up) { $up = if ($menu -in 'off', '0') { 'off' } else { 'dlss' } }
        if (-not $scale) { $scale = $scales[$menu] }
    }
    $fsrOn = $e.VICTORY_FSR_FRAMEGEN -and $e.VICTORY_FSR_FRAMEGEN -notin $off
    $fg = "$($e.XIAOHU_FRAME_GENERATION)"
    if (-not $fg) {
        $fg = if ($e.VICTORY_FRAMEGEN -in $off -and -not $fsrOn) { 'off' } elseif ($e.VICTORY_FRAMEGEN_X) { $e.VICTORY_FRAMEGEN_X } elseif ($e.VICTORY_MENU_FRAMEGEN) { $e.VICTORY_MENU_FRAMEGEN } elseif ($e.VICTORY_FRAMEGEN -in $on -or $fsrOn) { '2' } else { "$($e.VICTORY_FRAME_GENERATION)" }
    }
    $by = "$($e.XIAOHU_FRAME_GENERATOR)"
    if (-not $by) { $by = switch -Regex ("$($e.VICTORY_MENU_FG_TYPE)") { '^dlss$' { 'dlss' } '^fsr' { 'fsr' } '^m?vfg$' { 'mvfg' } } }
    if (-not $by) { $by = if ($fsrOn -and $e.VICTORY_FRAMEGEN -notin $on) { 'fsr' } else { "$($e.VICTORY_FRAME_GENERATOR)" } }
    $cap = "$($e.XIAOHU_FRAME_RATE)"
    if (-not $cap) { foreach ($n in 'VICTORY_FPS_CAP', 'VICTORY_MENU_FPS') { if (-not $cap -and "$($e[$n])" -match '^[1-9]\d{1,2}$') { $cap = $e[$n] } } }
    if (-not $cap) { $cap = "$($e.VICTORY_FRAME_RATE)" }
    $reflex = "$($e.XIAOHU_REFLEX)"
    if (-not $reflex) { $reflex = "$($e.VICTORY_REFLEX)" }
    if (-not $reflex -and $e.VICTORY_REFLEX_BOOST) { $reflex = if ($e.VICTORY_REFLEX_BOOST -in $on) { 'boost' } else { 'on' } }
    $keys = "$($e.VICTORY_MNK)"; if (-not $keys) { $keys = "$($e.XIAOHU_CONTROLS)" }
    $sharp = "$($e.XIAOHU_SHARPENING)"; if (-not $sharp) { $sharp = "$($e.VICTORY_NIS_SHARPEN)" }
    $preset = "$($e.XIAOHU_DLSS_PRESET)"; if (-not $preset) { $preset = "$($e.VICTORY_DLSS_PRESET)" }
    $rays = "$($e.XIAOHU_HW_RT)"; if (-not $rays) { $rays = "$($e.VICTORY_HW_RT)" }
    return @{
        upscaler = & $orIni $up 'upscaler' 'VICTORY_UPSCALER'; scale = & $orIni $scale 'upscaler_mode' 'VICTORY_MENU_DLSS'
        fg = (& $orIni $fg 'frame_generation' 'VICTORY_MENU_FRAMEGEN') -replace '^0$', 'off' -replace '^([2-6])$', '${1}x'; by = & $orIni $by 'frame_generator' 'VICTORY_MENU_FG_TYPE'
        cap = & $orIni $cap 'frame_rate' 'VICTORY_MENU_FPS'; reflex = & $orIni $reflex 'reflex' 'VICTORY_REFLEX'
        mnk = (& $orIni $keys 'mnk_mode' 'VICTORY_MNK') -replace '^(mnk|on)$', '1' -replace '^(pad|off)$', '0'
        sharp = & $orIni $sharp 'upscaler_sharpening' 'VICTORY_NIS_SHARPEN'; preset = & $orIni $preset 'dlss_preset' 'VICTORY_DLSS_PRESET'; rays = & $orIni $rays 'ray_tracing' 'VICTORY_HW_RT'
    }
}
$fails = 0; $count = 0
function Test-Same([string]$What, [string]$Got, [string]$Want) {
    $script:count++
    $ok = $Got -ceq $Want -and $Got -notlike '!*'
    if (-not $ok) { $script:fails++ }
    if ($All -or -not $ok) {
        Write-Host "$(if ($ok) { 'ok  ' } else { 'FAIL' }) $What"
        if (-not $ok) { $g = $Got -split ' (?=\w+=)'; $w = $Want -split ' (?=\w+=)'; Write-Host "       got  $(@($g | Where-Object { $w -cnotcontains $_ }) -join ' ')`n       want $(@($w | Where-Object { $g -cnotcontains $_ }) -join ' ')" }
    }
}
# 1. settings.ini, and the lines F1 writes beside it (victory_writes_for_opt).
$pairs = @(
    @('upscaler = dlss', "VICTORY_UPSCALER=dlss`nVICTORY_PC_FSR="), @('upscaler = fsr', "VICTORY_UPSCALER=fsr`nVICTORY_PC_FSR=1"), @('upscaler = xess', "VICTORY_UPSCALER=xess`nVICTORY_PC_FSR=")
    @('upscaler = off', "VICTORY_UPSCALER=`nVICTORY_MENU_DLSS=off`nVICTORY_PC_FSR="), @("upscaler_mode = quality`nupscaler = off", "VICTORY_UPSCALER=`nVICTORY_MENU_DLSS=off`nVICTORY_PC_FSR=")
    @('upscaler_mode = native', 'VICTORY_MENU_DLSS=dlaa'), @('upscaler_mode = ultra quality ; mine', 'VICTORY_MENU_DLSS=ultraquality'), @('upscaler_mode = quality', 'VICTORY_MENU_DLSS=quality'), @('upscaler_mode = balanced', 'VICTORY_MENU_DLSS=balanced')
    @('upscaler_mode = performance', 'VICTORY_MENU_DLSS=performance'), @('upscaler_mode = ultra performance', 'VICTORY_MENU_DLSS=ultraperformance'), @('upscaler_mode = 0.5', 'VICTORY_MENU_DLSS=performance')
    @('frame_generation = off', 'VICTORY_MENU_FRAMEGEN=0'), @('frame_generation = 2x', 'VICTORY_MENU_FRAMEGEN=2'), @('frame_generation = 3x', 'VICTORY_MENU_FRAMEGEN=3'), @('frame_generation = 1', 'VICTORY_MENU_FRAMEGEN=2')
    @('frame_generator = dlss', 'VICTORY_MENU_FG_TYPE=dlss'), @('frame_generator = fsr', 'VICTORY_MENU_FG_TYPE=fsr'), @('frame_generator = mvfg', 'VICTORY_MENU_FG_TYPE=mvfg')
    @('reflex = off', 'VICTORY_REFLEX=off'), @('reflex = on', 'VICTORY_REFLEX=on'), @('reflex = boost', 'VICTORY_REFLEX=boost')
    @('mnk_mode = off', 'VICTORY_MNK=0'), @('mnk_mode = foxhound', 'VICTORY_MNK=foxhound')
    @('frame_rate = 57', "VICTORY_MENU_FPS=57`nVICTORY_FRAME_INTERVAL_MS="), @('frame_rate = uncapped', "VICTORY_MENU_FPS=1000`nVICTORY_FRAME_INTERVAL_MS=0")
    @("upscaler = fsr`nupscaler_mode = quality`nframe_generation = 2x`nframe_generator = mvfg`nreflex = off", "VICTORY_UPSCALER=fsr`nVICTORY_PC_FSR=1`nVICTORY_MENU_DLSS=quality`nVICTORY_MENU_FRAMEGEN=2`nVICTORY_MENU_FG_TYPE=mvfg`nVICTORY_REFLEX=off")
)
$nobody = @(
    @{ What = 'no settings.ini' }
    @{ What = 'settings.ini as the game writes it'; Ini = (@('resolution', 'frame_rate', 'vsync', 'upscaler', 'upscaler_mode', 'upscaler_sharpening', 'frame_generation', 'frame_generator', 'reflex' | ForEach-Object { "$_ = default" }) -join "`n") }
    @{ What = 'F1 has written other lines'; File = 'XIAOHU_HDR=0'; Ini = 'hdr = off' }
    @{ What = 'rows put back, and words nobody knows'; Ini = "upscaler = `nupscaler_mode = sharp`nframe_generation = 9x`nframe_generator = auto`nreflex = maybe`nmnk_mode = on" }
    @{ What = 'the old Performance preset, nothing chosen before it'; Ini = "upscaler_mode = ultra performance`nperformance_preset_backup = 1`nperformance_preset_backup_upscaler_mode = default" }
)
# 2. On the RTX card. Want: only what the case is about; Then: a second start by hand in the same window; Restart: one by
# F1, with Later and LaterIni in place of File and Ini, and ThenWant of Want, where the case has them.
$q = 'VICTORY_MENU_DLSS=quality'
$cases = @(
    @{ What = 'the whole of it, in a new folder'; Ini = "upscaler_mode = quality`nframe_generation = 3x`nreflex = off`nupscaler_sharpening = 0.2`ndlss_preset = k`nray_tracing = on"; Want = @{ scale = '0.6667'; fg = '3x'; reflex = 'off'; sharp = '0.2'; preset = 'k'; rays = 'on' }; Then = $true; Fresh16 = @{ fg = 'off' } }
    @{ What = 'the file chosen later goes over settings.ini'; File = "VICTORY_MENU_DLSS=performance`nVICTORY_MENU_FRAMEGEN=0`nVICTORY_REFLEX=on"; Ini = "upscaler_mode = quality`nframe_generation = 3x`nreflex = off"; Want = @{ scale = '0.5'; fg = 'off'; reflex = 'on' } }
    @{ What = 'an empty line is "default", chosen last'; File = "VICTORY_MENU_DLSS=`nVICTORY_MENU_FRAMEGEN=`nVICTORY_REFLEX=`nVICTORY_MENU_FG_TYPE=auto"; Ini = "upscaler_mode = quality`nreflex = off`nframe_generator = mvfg"; Want = @{ }; Free = 'fg', 'reflex' }
    @{ What = 'a line for one row leaves the others'; File = $q; Ini = "reflex = off`nupscaler_mode = balanced"; Want = @{ scale = '0.6667'; reflex = 'off' } }
    @{ What = 'the mode chosen here after "off" there'; File = $q; Ini = 'upscaler = off'; Want = @{ scale = '0.6667' } }
    @{ What = 'the scale by its other names in the file'; File = 'VICTORY_UPSCALER_SCALE=0.7'; Ini = 'upscaler_mode = quality'; Want = @{ scale = '0.7' } }
    @{ What = 'the cap by its old names in the file'; File = 'VICTORY_FPS_CAP=50'; Want = @{ cap = '50' } }
    @{ What = 'the cap in settings.ini'; Ini = 'frame_rate = 50'; Want = @{ cap = '50' }; Then = $true }
    @{ What = 'the scale in the window'; Env = @{ XIAOHU_UPSCALER_SCALE = '0.7' }; Ini = 'upscaler_mode = quality'; Want = @{ scale = '0.7' }; Then = $true }
    @{ What = 'the window''s old names'; Env = @{ VICTORY_UPSCALER_SCALE = '0.7'; VICTORY_REFLEX = 'off'; VICTORY_NIS_SHARPEN = '0.3'; VICTORY_DLSS_PRESET = 'K'; VICTORY_FRAME_RATE = '45' }; Want = @{ scale = '0.7'; reflex = 'off'; sharp = '0.3'; preset = 'K'; cap = '45' }; Then = $true }
    @{ What = 'the same, and "Save & Restart"'; Env = @{ VICTORY_UPSCALER = 'fsr'; VICTORY_UPSCALER_SCALE = '0.7'; VICTORY_REFLEX = 'off' }; Want = @{ upscaler = 'fsr'; scale = '0.7'; reflex = 'off' }; Restart = $true; Later = 'XIAOHU_HDR=0' }
    @{ What = 'chosen in F1, and "Reset to Defaults" since'; File = "VICTORY_UPSCALER=fsr`nVICTORY_PC_FSR=1`n$q`nVICTORY_REFLEX=off"; Ini = "upscaler = fsr`nupscaler_mode = quality`nreflex = off"; Want = @{ upscaler = 'fsr'; scale = '0.6667'; reflex = 'off' }; Restart = $true; Later = 'XIAOHU_LANGUAGE=en'; LaterIni = "upscaler = default`nupscaler_mode = default`nreflex = default"; ThenWant = @{} }
    @{ What = 'settings.ini alone, and one row changed in F1'; Ini = "upscaler = fsr`nupscaler_mode = quality`nreflex = off`nframe_generation = 3x"; Want = @{ upscaler = 'fsr'; scale = '0.6667'; reflex = 'off'; fg = '3x' }; Fresh16 = @{ fg = 'off' }; Restart = $true
        Later = 'VICTORY_REFLEX=on'; LaterIni = "upscaler = fsr`nupscaler_mode = quality`nreflex = on`nframe_generation = 3x"; ThenWant = @{ upscaler = 'fsr'; scale = '0.6667'; reflex = 'on'; fg = '3x' } }
    @{ What = 'FSR typed by hand, one line'; File = 'VICTORY_UPSCALER=fsr'; Want = @{ upscaler = 'fsr' } }
    @{ What = 'the window''s old names, and the file'; File = "$q`nVICTORY_REFLEX=on"; Env = @{ VICTORY_UPSCALER_SCALE = '0.7'; VICTORY_REFLEX = 'off' }; Want = @{ scale = '0.6667'; reflex = 'on' } }
    @{ What = 'frame generation in the window'; Env = @{ XIAOHU_FRAME_GENERATION = '2x'; XIAOHU_FRAME_GENERATOR = 'mvfg' }; Ini = "frame_generation = off`nframe_generator = dlss"; Want = @{ fg = '2x'; by = 'mvfg' } }
    @{ What = 'an option of the start script'; More = @{ XIAOHU_REFLEX = 'off'; XIAOHU_UPSCALER_SCALE = '0.7' }; Ini = "reflex = boost`nupscaler_mode = quality"; Want = @{ reflex = 'off'; scale = '0.7' } }
    @{ What = 'High, chosen in the launcher here'; Env = @{ GTA6_RENDER_SCALE = '0.75' }; Scale = '0.75'; Ini = 'upscaler_mode = performance'; Want = @{ scale = '0.75' } }
    @{ What = 'Medium, chosen in the launcher here'; Env = @{ GTA6_RENDER_SCALE = '0.58' }; Ini = 'upscaler_mode = quality'; Want = @{ scale = '0.58' } }
    @{ What = 'High in the launcher, a line of F1 after it'; Env = @{ GTA6_RENDER_SCALE = '0.75' }; Scale = '0.75'; File = $q; Want = @{ scale = '0.6667' } }
    @{ What = 'the old Performance preset over a choice'; Ini = "upscaler_mode = ultra performance`nperformance_preset_backup = 1`nperformance_preset_backup_upscaler_mode = quality"; Want = @{ scale = '0.6667' } }
    @{ What = 'a choice made after the old Performance preset'; Ini = "upscaler_mode = balanced`nperformance_preset_backup = 1`nperformance_preset_backup_upscaler_mode = quality"; Want = @{ scale = '0.58' } }
)
$was = @{}; Get-ChildItem Env: | ForEach-Object { $was[$_.Name] = $_.Value }
$wasGlobal = $global:XiaohuOwnFrameGen, $global:XiaohuOwnSize, $global:XiaohuOwnChoices
try {
    $older = if ($Before) { New-CutScript $Before 'before.ps1' } else { '' }
    $plain = @{}
    foreach ($id in $cards.Keys) {
        Set-Card $id
        foreach ($mode in $modes.Keys) {
            $first = $null
            foreach ($n in $nobody) {
                $got = Format-Start (Invoke-Start $play $mode $n)
                if ($null -eq $first) { $first = $got; if ($id -eq 'rtx') { $plain[$mode] = Get-Game @{ S = $global:RowsOut.S; Around = @{} } } }
                $hdr = { param($t) $t -replace ' XIAOHU_HDR=0', '' }
                Test-Same "$id, mode ${mode}, nobody chose: $($n.What)" (& $hdr $got) $first
                if ($older) { Test-Same "$id, mode ${mode}, as before: $($n.What)" $got (Format-Start (Invoke-Start $older $mode $n)) }
            }
            foreach ($p in $pairs) {
                # The game takes a cap from settings.ini where the mode has none.
                if ($p[0] -like 'frame_rate*' -and -not $modes[$mode].Fps) { continue }
                $want = Format-Start (Invoke-Start $play $mode @{ File = $p[1] })
                Test-Same "$id, mode ${mode}: $($p[0] -replace "`n", ', ')" (Format-Start (Invoke-Start $play $mode @{ Ini = $p[0] })) $want
            }
        }
    }
    Set-Card 'rtx'
    foreach ($case in $cases) { foreach ($mode in $modes.Keys) {
        foreach ($round in @('start') + $(if ($case.Restart) { 'Save & Restart' } elseif ($case.Then) { 'again in that window' })) {
            $game = Get-Game (Invoke-Start $play $mode $case -Again:($round -ne 'start'))
            $want = $plain[$mode].Clone()
            $say = if ($round -ne 'start' -and $case.ThenWant) { $case.ThenWant } else { $case.Want }
            foreach ($k in $say.Keys) { $want[$k] = $say[$k] }
            if ($mode -eq '16' -and $case.Fresh16 -and $round -ne 'Save & Restart') { foreach ($k in $case.Fresh16.Keys) { $want[$k] = $case.Fresh16[$k] } }
            $show = { param($h) @($h.Keys | Where-Object { $case.Free -notcontains $_ } | Sort-Object | ForEach-Object { "$_=$($h[$_])" }) -join ' ' }
            Test-Same "mode $mode, ${round}: $($case.What)" (& $show $game) (& $show $want)
        }
    } }
    # 4.
    $tokens = $null; $errors = $null
    $ast = [Management.Automation.Language.Parser]::ParseFile((Join-Path $scripts 'launcher-gui.ps1'), [ref]$tokens, [ref]$errors)
    foreach ($n in 'ConvertTo-SettingEntry', 'Read-SettingsFile', 'Write-SettingsFile', 'Set-SettingEntry', 'Remove-SettingEntry', 'Remove-SettingChoice', 'Write-AtomicUtf8File', 'Test-SettingsHeaderLine', 'Ensure-SettingsHeader', 'Get-EntriesKeyMap', 'Get-F1ChoiceSpec',
        'Find-MatchingChoiceId', 'Get-F1SettingCurrentValue', 'Apply-F1SettingToEntries', 'ConvertFrom-F1SchemaJson', 'Get-SelfTestSchemaFixture', 'ConvertTo-ChosenGameIni', 'Get-ChosenRows', 'Set-GameIniChoices', 'Resolve-RenderScale', 'Get-RenderScaleInfo',
        'Get-RenderScaleValue', 'Resolve-FlipCover', 'Resolve-PipelineLruCap', 'Get-PlayCommand', 'Read-LauncherIni', 'Test-Card6ProfileInMap', 'Resolve-LauncherPlayLaunch') {
        $f = @($ast.FindAll({ param($x) $x -is [Management.Automation.Language.FunctionDefinitionAst] -and $x.Name -eq $n }, $false))[0]
        if (-not $f) { throw "launcher-gui.ps1 has no function $n" }
        . ([scriptblock]::Create($f.Extent.Text))
    }
    . (Join-Path $root 'scripts\launch-checks.ps1')
    $SettingsName = 'victory-settings.txt'; $IniName = 'launcher.ini'; $repo = $root; $script:XiaohuBrand = 'Xiaohu'; $script:ReadOnlyMode = $false; $DefaultSettingsHeader = '# Saved by Xiaohu F1 settings menu'
    $RenderScales = @(@{ Id = 'medium'; Scale = '0.58' }, @{ Id = 'high'; Scale = '0.75' })
    $script:ManagedKeys = New-Object 'System.Collections.Generic.HashSet[string]' ([StringComparer]::OrdinalIgnoreCase)
    $schema = ConvertFrom-F1SchemaJson (Get-SelfTestSchemaFixture)
    foreach ($k in $schema.managed_keys) { [void]$script:ManagedKeys.Add([string]$k) }
    $gameIni = "; Xiaohu settings for this title`n`n[picture]`n" + ((@('language', 'resolution', 'frame_rate', 'upscaler', 'upscaler_mode', 'frame_generation', 'frame_generator', 'reflex') | ForEach-Object { "`n; $_. Values: default, more; and so on`n$_ = default`n" }) -join '') + "`n[layer]`n`npipeline_cache_dir = default`n"
    $spec = { param($Id) @($schema.settings | Where-Object { $_.id -eq $Id })[0] }
    # A choice in F1 (victory_writes_for_opt, and the row in settings.ini), and one in the launcher (as Invoke-F1SettingChange).
    $f1 = {
        param($Id, $Choice)
        $en = Read-SettingsFile $file
        Apply-F1SettingToEntries (& $spec $Id) $Choice $en '# F1'
        Write-SettingsFile $file $en
        [IO.File]::WriteAllText($ini, [regex]::Replace([IO.File]::ReadAllText($ini), "(?m)^$Id = [^;\r\n]*", "$Id = $Choice"))
    }
    $gui = {
        param($Id, $Choice)
        $en = Read-SettingsFile $file; $s = & $spec $Id
        Apply-F1SettingToEntries $s $Choice $en '# F1'
        Write-SettingsFile $file $en
        $null = Set-GameIniChoices $ini ([ordered]@{ $Id = @{ Value = $Choice; Default = [string]$s.default } })
    }
    # A line typed into the launcher's list, or taken out of it.
    $typed = {
        param($Name, $Value)
        $en = Read-SettingsFile $file
        if ($null -eq $Value) { [void](Remove-SettingChoice $en '' $Name) } else { [void](Set-SettingEntry $en $Name $Value) }
        Write-SettingsFile $file $en
        $null = Set-GameIniChoices $ini (Get-ChosenRows $schema $en @($Name))
    }
    $newFolder = { [IO.File]::Delete($file) }
    $k4 = '3840x2160'
    $steps = @(
        @{ What = '4K in F1, 1080p in the launcher'; Do = { & $f1 resolution $k4; & $gui resolution '1920x1080' }; Size = '1920x1080' }
        @{ What = '4K in F1, "Default" in the launcher'; Do = { & $f1 resolution $k4; & $gui resolution 'default' }; Size = '' }
        @{ What = '1080p in the launcher, 4K in F1'; Do = { & $gui resolution '1920x1080'; & $f1 resolution $k4 }; Size = $k4 }
        @{ What = '4K in the launcher alone'; Do = { & $gui resolution $k4 }; Size = $k4 }
        @{ What = '4K in F1 of the version before, "Default" in the launcher here'; Do = { & $f1 resolution $k4; & $newFolder; & $gui resolution 'default' }; Size = '' }
        @{ What = '4K in F1, a size typed that is no choice of the row'; Do = { & $f1 resolution $k4; & $typed VICTORY_RESOLUTION '2560x1441' }; Size = ''; NewOnly = $true }
        @{ What = '4K in F1, 1440p typed as a line'; Do = { & $f1 resolution $k4; & $typed VICTORY_RESOLUTION '2560x1440' }; Size = '2560x1440' }
        @{ What = 'quality, 3x and Reflex off in F1; performance, 2x and on in the launcher'; Do = { & $f1 upscaler_mode quality; & $f1 frame_generation 3x; & $f1 reflex off; & $gui upscaler_mode performance; & $gui frame_generation 2x; & $gui reflex on }; Want = @{ scale = '0.5'; fg = '2x'; reflex = 'on' }; Fresh16 = @{ fg = 'off' } }
        @{ What = 'the same in F1; all to "Default" in the launcher'; Do = { & $f1 upscaler_mode quality; & $f1 reflex off; & $f1 upscaler fsr; & $gui upscaler_mode default; & $gui reflex default; & $gui upscaler default }; Want = @{ }; Free = 'reflex' }
        @{ What = 'performance in the launcher, quality in F1'; Do = { & $gui upscaler_mode performance; & $f1 upscaler_mode quality }; Want = @{ scale = '0.6667' } }
        @{ What = 'the upscaler off in F1, a mode in the launcher'; Do = { & $f1 upscaler off; & $gui upscaler_mode quality }; Want = @{ scale = '0.6667' }; NewOnly = $true }
        @{ What = 'quality in F1, its line taken out in the launcher'; Do = { & $f1 upscaler_mode quality; & $typed VICTORY_MENU_DLSS $null }; Want = @{ } }
        @{ What = 'quality and FSR in F1, another mode typed'; Do = { & $f1 upscaler fsr; & $f1 upscaler_mode quality; & $typed VICTORY_MENU_DLSS 'balanced' }; Want = @{ upscaler = 'fsr'; scale = '0.58' } }
        @{ What = 'quality in F1, only another mode of play in the launcher'; Do = { & $f1 upscaler_mode quality; & $f1 resolution $k4 }; Want = @{ scale = '0.6667' }; Size = $k4 }
    )
    $sizes = @{ '4k' = $k4; '1440' = '2560x1440'; '1080' = '1920x1080'; '720' = '1280x720' }
    $sizeOf = { param($Out) if ($Out.S.VICTORY_RESOLUTION) { $Out.S.VICTORY_RESOLUTION } elseif ($sizes[$Out.S.VICTORY_MENU_RES]) { $sizes[$Out.S.VICTORY_MENU_RES] } else { $Out.S.VICTORY_MENU_RES } }
    foreach ($step in $steps) {
        & $clear
        & $newFolder
        [IO.File]::WriteAllText($ini, $gameIni)
        & $step.Do
        $texts = [IO.File]::ReadAllText($ini); $lines = if ([IO.File]::Exists($file)) { [IO.File]::ReadAllText($file) } else { '' }
        # Nothing but the rows' own lines has changed there.
        $other = { param($t) @($t -split "`n" | Where-Object { $_ -notmatch '^(resolution|upscaler|upscaler_mode|frame_generation|reflex) =' }) -join "`n" }
        Test-Same "the other lines of settings.ini: $($step.What)" "$(& $other $texts)" "$(& $other $gameIni)"
        foreach ($place in 'this folder', 'a new folder') {
            if ($step.NewOnly -and $place -eq 'this folder') { continue }
            foreach ($mode in $modes.Keys) {
                $out = Invoke-Start $play $mode @{ File = $(if ($place -eq 'this folder') { $lines }); IniText = $texts }
                $want = $plain[$mode].Clone()
                foreach ($k in $step.Want.Keys) { $want[$k] = $step.Want[$k] }
                if ($mode -eq '16' -and $step.Fresh16) { foreach ($k in $step.Fresh16.Keys) { $want[$k] = $step.Fresh16[$k] } }
                $show = { param($h) @($h.Keys | Where-Object { $step.Free -notcontains $_ } | Sort-Object | ForEach-Object { "$_=$($h[$_])" }) -join ' ' }
                $wantSize = if ($step.Size) { $step.Size } elseif ($mode -in '1', '2', '4', '6') { '2560x1440' } else { '1920x1080' }
                Test-Same "mode $mode, ${place}: $($step.What)" "size=$(& $sizeOf $out) $(& $show (Get-Game $out))" "size=$wantSize $(& $show $want)"
            }
        }
    }
    # The render scale the launcher hands on: only where the player chose one; Medium by itself is no choice.
    foreach ($s in @('Medium, nobody chose', @{ RenderScale = 'medium' }, ''), @('Medium, chosen now', @{ RenderScale = 'medium'; RenderScaleChangedInSession = $true }, '0.58'), @('High', @{ RenderScale = 'high' }, '0.75')) {
        & $newFolder
        $a = $s[1]; Test-Same "the launcher's render scale: $($s[0])" "x=$((Resolve-LauncherPlayLaunch -SettingsPath $file -Mode '3' @a).Env['GTA6_RENDER_SCALE'])" "x=$($s[2])"
    }
    # What the window shows of a row: the file's line, else what F1 left in settings.ini, else the default.
    foreach ($s in @('', 'quality', 'quality'), @('VICTORY_MENU_DLSS=balanced', 'quality', 'balanced'), @('VICTORY_MENU_DLSS=', 'quality', 'default'), @('XIAOHU_HDR=1', 'default', 'default'), @('', 'sharp', 'default')) {
        & $put $file $s[0]
        Test-Same "the launcher's row: file '$($s[0])', settings.ini $($s[1])" "x=$((Get-F1SettingCurrentValue (& $spec upscaler_mode) (Get-EntriesKeyMap (Read-SettingsFile $file)) @{} @{ upscaler_mode = $s[1] }).ValueId)" "x=$($s[2])"
    }
    # A file with Windows' line ends and comments of the player's keeps both; no file, none made.
    [IO.File]::WriteAllText($ini, "[picture]`r`nreflex = off ; mine`r`n[xiaohu]`r`nhdr = on`r`n[controller]`r`nbind_a = x`r`n")
    $null = Set-GameIniChoices $ini ([ordered]@{ reflex = @{ Value = 'on'; Default = 'default' }; skip_intro = @{ Value = 'on'; Default = 'auto' }; load_tip = @{ Value = 'on'; Default = 'on' }; bind_a = @{ Value = 'default'; Default = 'default' } })
    Test-Same 'line ends, comments, a row that was not there' ([IO.File]::ReadAllText($ini) -replace "`r", '~' -replace "`n", '|') '[picture]~|reflex = on ; mine~|[xiaohu]~|hdr = on~|skip_intro = on~|[controller]~|bind_a = x~|'
    [IO.File]::Delete($ini); $null = Set-GameIniChoices $ini ([ordered]@{ reflex = @{ Value = 'on'; Default = 'default' } })
    Test-Same 'no settings.ini, none made' "x=$([IO.File]::Exists($ini))" 'x=False'
} finally {
    & $clear
    foreach ($k in $was.Keys) { [Environment]::SetEnvironmentVariable($k, $was[$k]) }
    $global:XiaohuOwnFrameGen, $global:XiaohuOwnSize, $global:XiaohuOwnChoices = $wasGlobal
    Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
}
if ($fails) { Write-Host "chosen rows: $fails of $count FAILED"; exit 1 }
Write-Host "chosen rows: all ok ($count)"
exit 0
