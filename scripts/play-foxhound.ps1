# Xiaohu launcher script: starts your own copy of the title with tuned profiles (Series X 1440p, Series S,
# 8 GB / 10 GB VRAM, 16 GB RAM, DLSS / AMD FSR Super Resolution & Frame Generation).
#
#   Optional environment switches: XIAOHU_WINDOWS_PERF_ADVICE=1 prints Windows gaming settings.
#   XIAOHU_PLAY_HIGH_PERFORMANCE=1 temporarily selects High performance during play.
#   .\scripts\play-foxhound.ps1 -Exe 'D:\MyDump\game_scarlett_master.exe'
#   .\scripts\play-foxhound.ps1 -Exe ... -Dlss off            the title's own upscaling, no DLSS
#   .\scripts\play-foxhound.ps1 -Exe ... -Dlss balanced -FrameGen
#   .\scripts\play-foxhound.ps1 -Exe ... -SeriesS             Series S profile (1280x720 inside, faster, softer)
#   .\scripts\play-foxhound.ps1 -Exe ... -Build diag          diagnostics build (slower; captures, timelines)
#   .\scripts\play-foxhound.ps1 -Exe ... -More @{XIAOHU_HDR='1'}   add or override switches
#
# In the game, F1 / F10 opens the settings menu. What it saves goes to victory-settings.txt in the repository's
# folder and is applied here at every start, over the options above and -More; delete that file to go back to them.
#
# Build first (README). Run from a normal window, not as administrator. Each run writes a log to
# %LOCALAPPDATA%\victory\logs (falling back to %TEMP%\victory-logs). ASCII only.
param(
    [Parameter(Mandatory)][string]$Exe,
    [ValidateSet('diag', 'release')][string]$Build = 'release',
    [switch]$SeriesS,
    # The size of the output: 1080: 1920x1080 (Series S); 1440: 2560x1440 (Series X); 1080to1440: the same as 1440 since
    # version 3, still taken (-RenderScale 0.75 draws the scene at 1080p under it); 4k: stock Series X output (3840x2160);
    # 936/720: lower output sizes.
    [ValidateSet('1080', '1440', '1080to1440', '4k', '936', '720')][string]$Res = '1440',
    # DLSS Super Resolution in place of the title's upscaling; needs NVIDIA Streamline (README).
    [ValidateSet('off', 'dlaa', 'ultraquality', 'quality', 'balanced', 'performance', 'ultraperformance')][string]$Dlss = 'quality',
    # Render scale for DLSS and FSR: medium (0.58), high (0.75), or a number from 0.33 to 1.0 (empty leaves -Dlss to decide).
    [string]$RenderScale = '',
    # DLSS Frame Generation (RTX 40 or later, hardware-accelerated GPU scheduling on); needs DLSS.
    [switch]$FrameGen,
    # Frames shown for each one rendered with -FrameGen: 2 to 6 (more than 2 needs an RTX 50; the layer asks the
    # driver how many this card does and gives no more).
    [ValidateRange(2, 6)][int]$FrameGenX = 2,
    # Frame generation is made ready at every start with Streamline, on or off, so that the F1 menu switches it
    # and changes its amount while playing. Only with -FrameGenReady now: ready but off, Streamline's swap chain
    # held this PC's frames at 14 a second (20 without), so frame generation off is off unless asked.
    [switch]$FrameGenReady,
    # (The default now; still taken.)
    [switch]$NoFrameGenReady,
    # Which frame generation: auto (DLSS Frame Generation where it runs, AMD PC FSR 4 / FSR 3 on Radeon
    # RDNA 2/3/3.5/4, MVFG for >2X where native backend is 2X max, else AMD's FSR 3), dlss, fsr (FSR 3 even
    # on an RTX 40/50; 2X only), fsr4 (AMD PC FidelityFX FSR 3.1/4 upscaler + FSR 4 / FSR 3 FG; 2X only),
    # or mvfg / vfg (built-in motion-vector frame generation, 2X-4X on any GPU: NVIDIA, AMD, or Intel).
    [ValidateSet('auto', 'dlss', 'fsr', 'fsr4', 'mvfg', 'vfg')][string]$FgType = 'auto',
    # Frame-rate cap: 0 (default) leaves the title / settings.ini default; 1..60 maps to XIAOHU_FRAME_RATE;
    # > 60 (e.g. 120 or 1000) requests uncapped frame pacing (VICTORY_FRAME_INTERVAL_MS=0).
    [ValidateRange(0, 1000)][int]$Fps = 0,
    # -Fps also gives the title its own frame rate (VICTORY_FRAME_INTERVAL_MS), so that its simulation steps by the
    # time that passed: with only our clock faster, each frame still moved game time 1/30 s and above 30 fps the game
    # ran fast. -FixedStep: our clock alone (VICTORY_FRAME_INTERVAL_US), as before.
    [switch]$FixedStep,
    # Every shader and the loading pipelines made first (`victory preload`), then the game; the F1 menu's
    # PRELOAD SHADERS starts this again with it.
    [switch]$Preload,
    # Run `victory preload` with this start's full settings and exit without starting the game (used by the
    # launcher's "Preload Shaders" button and `PLAY_FRAMEGEN.cmd preload`).
    [switch]$PreloadOnly,
    # Opt-in offline archive precompile (`PREPARE-SHADERS.cmd` / `PLAY_FRAMEGEN.cmd prepare`): runs `victory preload --used`
    # with XIAOHU_ARCHIVE_PRECOMPILE=1 and XIAOHU_FIRST_USE_MANIFEST=1 without starting the game. Off by default.
    [switch]$ArchivePrepare,
    # The picture fixes, on by default since v1.9 ($settings below): VICTORY_BVH_MISS=1 and VICTORY_NAN_SCRUB=1.
    # -PictureFixes (the default now; still taken). -NoPictureFixes leaves the fixes unset, as before v1.9 (and wins
    # over -PictureFixes); the fixes are keys of the shader cache, so switching either way translates shaders again as
    # they are needed.
    [switch]$PictureFixes,
    [switch]$NoPictureFixes,
    # Of an older engine, without effect since version 3; still taken, for old shortcuts and restarts.
    [switch]$LowWaterLight,
    # The 8 GB profile (Set-SmallCardSettings and --card-8gb), on by itself on a card with less than $card8BelowMB MB of its own memory:
    # -Card8GB turns it on on any card, -NoCard8GB off on any card (and wins over -Card8GB).
    [switch]$Card8GB,
    [switch]$NoCard8GB,
    # The 12 GB Series X profile (zero-visual-cost VRAM savings for 12 GB cards in Series X mode; 16 GB+ and
    # Series S stay untouched): -Card12GB forces it on, -NoCard12GB turns it off (and wins over -Card12GB).
    [switch]$Card12GB,
    [switch]$NoCard12GB,
    # Extra Private RAM savings ($ram16Auto below), on by itself on a PC with less than $ram16BelowMB MB (20 GiB)
    # of physical RAM: -Ram16GB turns it on on any PC, -NoRam16GB off on any PC (and wins over -Ram16GB).
    [switch]$Ram16GB,
    [switch]$NoRam16GB,
    # The 16 GB RAM profile ($ram16Settings + Set-Ram16Settings below): Series S, frame generation off, lower RAM caps.
    # Also turned on by VICTORY_RAM16_PROFILE=1 in victory-settings.txt or the environment; off by default.
    [switch]$Ram16,
    # Of an older engine too, still taken.
    [switch]$NoSmallRamWindows,
    # Skip the one-time Direct3D 12 runtime download on Windows 10.
    [switch]$NoD3D12,
    [hashtable]$More = @{}
)
$reportDetails = $env:VICTORY_REPORT_DETAILS -eq '1'
$launchReasons = @()
$repo = Split-Path $PSScriptRoot -Parent
# The options the F1 menu's restarts start this script again with (VICTORY_MENU_ARGS, after `& '<this script>'`):
# this start's own, as given on its command line, and -More. The menu's saved choices still go over them at the
# next start, as at every start. The switches of this start are cleared at the restart (below, before the game),
# so what is not here was lost: a restart from PLAY_FRAMEGEN.cmd came back without -FrameGen, -Dlss, -SeriesS and
# its -More (the thread pools), unless the menu had saved them. `victory play` keeps its own the same way.
function Format-RestartArgs([hashtable]$Given, [hashtable]$More) {
    $q = { param($t) "'" + ("$t" -replace "'", "''") + "'" }
    $a = @("-Exe $(& $q $Given.Exe)", "-Build $($Given.Build)")
    if ($Given.SeriesS) { $a += '-SeriesS' }
    if ($Given.NoD3D12) { $a += '-NoD3D12' }
    $a += "-Res $(& $q $Given.Res)", "-Dlss $(& $q $Given.Dlss)"
    if ($Given.RenderScale) { $a += "-RenderScale $(& $q $Given.RenderScale)" }
    if ($Given.FrameGen) { $a += '-FrameGen' }
    $a += "-FrameGenX $([int]$Given.FrameGenX)"
    if ($Given.FrameGenReady -and -not $Given.NoFrameGenReady) { $a += '-FrameGenReady' }
    $a += "-FgType $(& $q $Given.FgType)"
    if ([int]$Given.Fps -gt 0) { $a += "-Fps $([int]$Given.Fps)" }
    if ($Given.FixedStep) { $a += '-FixedStep' }
    if ($Given.NoPictureFixes) { $a += '-NoPictureFixes' } elseif ($Given.PictureFixes) { $a += '-PictureFixes' }
    if ($Given.NoCard8GB) { $a += '-NoCard8GB' } elseif ($Given.Card8GB) { $a += '-Card8GB' }
    if ($Given.NoCard12GB) { $a += '-NoCard12GB' } elseif ($Given.Card12GB) { $a += '-Card12GB' }
    if ($Given.NoRam16GB) { $a += '-NoRam16GB' } elseif ($Given.Ram16GB) { $a += '-Ram16GB' }
    if ($Given.Ram16) { $a += '-Ram16' }
    if ($More -and $More.Count) { $a += '-More @{' + (@($More.Keys | Sort-Object | ForEach-Object { "$(& $q $_)=$(& $q $More[$_])" }) -join ';') + '}' }
    $a -join ' '
}
function Set-WindowsReadDefaults([hashtable]$Settings, [int]$WindowsBuild) {
    if ($WindowsBuild -lt 22000) { $Settings.VICTORY_READ_BOUNCE = '1' }
}

# The switches of a start, in $Settings (from the options): -More over the options, what the F1 menu saved over
# both (an empty value unsets). The menu wins over -More: -More comes back at every restart from the menu
# (above), and a switch that is also a menu item (VICTORY_LEAVE_OUT, which PLAY_FRAMEGEN's -FaceMeshFix puts in
# -More) would otherwise undo the player's choice at SAVE AND RESTART.
function Join-Settings([hashtable]$Settings, $Menu, [hashtable]$More) {
    foreach ($k in $More.Keys) {
        $Settings[$k] = $More[$k]
    }
    foreach ($k in $Menu.Keys) {
        if ($k -like 'VICTORY_MENU_*' -or $k -like 'XIAOHU_TEST_*' -or $k -like 'VICTORY_TEST_*') { continue }  # test switches: process environment only
        if ($Menu[$k]) { $Settings[$k] = $Menu[$k] } else { $Settings.Remove($k) }
    }
}
# The small cards' profiles (under $card8BelowMB MB, and from there to 10,500 MB, e.g. an RTX 3080 with 10 GB): the windows
# over the title's memory stay in the PC's memory. That is all the launcher adds beside --card-budget and --card-8gb (under
# $card8BelowMB MB). How much of the card the game uses is held by victory.exe itself (crates\xiaohu-gpu\src\cardmem.rs):
# under the budget Windows gives, less 1/32 of it, and on budgets under 7.5 GB less what frame generation needs. The room in
# percent and the MB kept free that stood here belonged to version 2; nothing has read them since.
function Set-SmallCardSettings([hashtable]$Settings) {
    $Settings.VICTORY_WINDOWS_BAR_MB = '0'
}
# What the game may use of a card under $card8BelowMB MB (--card-budget): seven eighths of its memory, about what Windows
# leaves of it (7,127 of 8,151 MB on an RTX 5060 with nothing else open, 5,152 on an RTX 4050 laptop); the lower of the two
# holds. On cards of 6 to 8.5 GB ($Once) nothing is taken off for frame generation here: victory.exe keeps its room free by
# itself (cardmem.rs, by the generator that runs), and until 3.6 both took it, up to 500 MB of an 8 GB card for nothing.
# $Fg: dlss, fsr, or empty (none, or MVFG).
function Get-SmallCardBudgetMB([int64]$CardMB, [string]$Fg, [bool]$Once) {
    $budget = [int64][math]::Floor($CardMB * 7 / 8)
    if ($Once -and $CardMB -ge 5800 -and $CardMB -lt 8704) { return $budget }
    if ($Fg -eq 'dlss') { return [math]::Max([int64]4096, $budget - 512) }
    if ($Fg -eq 'fsr') {
        $least = if ($CardMB -ge 5800) { [int64]5400 } else { [int64]3072 }
        return [math]::Min([math]::Max($least, $budget - 128), $CardMB)
    }
    return $budget
}
# Whether that holds in this start: XIAOHU_FG_ROOM_ONCE (alias VICTORY_), on unless switched off, as victory.exe reads it
# (VICTORY_ names in the environment do not reach it). On AMD's and Intel's cards the game has always kept 512 MB for every
# generator, so there only the launcher's 128 MB go. Never for graphics built into the processor.
function Test-FgRoomOnce([hashtable]$Settings, [bool]$BuiltIn) {
    if ($BuiltIn) { return $false }
    foreach ($said in $Settings['XIAOHU_FG_ROOM_ONCE'], $env:XIAOHU_FG_ROOM_ONCE, $Settings['VICTORY_FG_ROOM_ONCE']) {
        $word = "$said".Trim().Trim('"').Trim()
        if ($word) { return $word -notin '0', 'off', 'false', 'no' }
    }
    return $true
}
# Pure decision for the 12 GB Series X VRAM profile in the launcher:
# - -NoCard12GB or XIAOHU_CARD12_PROFILE=0/off/false/no always disables (wins over -Card12GB).
# - -Card12GB or XIAOHU_CARD12_PROFILE=1/on/true/yes forces on.
# - Otherwise active only on Series X with 12 GB dedicated VRAM (10,501..=13,312 MB, i.e. ~9.5-13 GiB DXGI
#   budget), leaving 8 GB, 10 GB, 16 GB+, and Series S completely untouched.
function Test-Card12Profile([int64]$CardMB, [bool]$SeriesS, [bool]$Card8On, [bool]$Card10On, [bool]$ForceOn, [bool]$ForceOff, [string]$EnvVal = '') {
    $ev = "$EnvVal".Trim().ToLowerInvariant()
    if ($ForceOff -or $ev -in @('0', 'off', 'false', 'no')) { return $false }
    if ($ForceOn -or $ev -in @('1', 'on', 'true', 'yes')) { return $true }
    if ($SeriesS -or $Card8On -or $Card10On) { return $false }
    return ($CardMB -gt 10500 -and $CardMB -le 13312)
}
# Applies launcher-side 12 GB Series X VRAM defaults without overriding explicit settings:
# runtime savings (alias-pool sharing, 256 MiB kept-mip cap, 384 MiB card copies, 256 MiB BAR windows,
# 32 MiB card heap blocks, 6s/2s sparse tile idle unmap, FG headroom in target, 4000 warm graphics cap)
# run natively in Rust on direct starts too, and each part keeps its own override switch.
function Set-Card12Settings([hashtable]$Settings, [bool]$FgOn) {
    $null = $FgOn
    if (-not $Settings.ContainsKey('VICTORY_WINDOWS_BAR_MB')) {
        $Settings.VICTORY_WINDOWS_BAR_MB = '256'
    }
}
# Whether Frame Generation is active for Mode 16 BAR/headroom decisions (covers NVIDIA DLSS-G,
# FSR 3 on RTX 20/30, AMD PC FSR 4/3.1 on RDNA 2/3/3.5/4 where $noDlss=$true and $pcFsr=$true,
# and built-in MVFG / VFG on any GPU).
function Test-Ram16FgOn([hashtable]$Settings, [bool]$NoDlss, [bool]$PcFsr) {
    return (
        ($Settings.XIAOHU_FRAME_GENERATOR -eq 'mvfg' -and $Settings.XIAOHU_FRAME_GENERATION -and $Settings.XIAOHU_FRAME_GENERATION -ne 'off') -or
        ((-not $NoDlss -or $PcFsr) -and (
            ($Settings.VICTORY_FRAMEGEN -eq '1') -or
            ($Settings.VICTORY_FSR_FRAMEGEN -in @('1', '4')) -or
            ($Settings.VICTORY_VFG_X -and $Settings.VICTORY_VFG_X -ne '0')
        ))
    )
}
# The 16 GB RAM profile: $Ram16Base, and how many MB of the windows over the title's memory may lie in the card's memory
# instead of the PC's (victory.exe puts them there only while the card has room by its own budget):
# - frame generation on: none, that memory is needed on the card.
# - frame generation off: 2048 from 14,000 MB of card memory on, 1536 above 10,500 MB, 256 with the 8 GB profile (none under
#   7,000 MB), 512 on what is left (10 GB cards, or a card whose size is not known).
function Set-Ram16Settings([hashtable]$Settings, $Ram16Base, [int64]$CardMB, [bool]$Card8On, [bool]$FgOn) {
    foreach ($k in $Ram16Base.Keys) { $Settings[$k] = $Ram16Base[$k] }
    $Settings.VICTORY_WINDOWS_BAR_MB = if ($FgOn) { '0' }
        elseif ($Card8On) { if ($CardMB -gt 0 -and $CardMB -lt 7000) { '0' } else { '256' } }
        elseif ($CardMB -ge 14000) { '2048' }
        elseif ($CardMB -gt 10500) { '1536' }
        else { '512' }
}
# Hardware ray tracing's card default (on by default on eligible RTX 50 cards when no choice is set)
# is decided in ONE place inside victory.exe (`xiaohu_gpu::hwrt_policy`), so the launcher, a direct
# start of victory.exe, `preload`, `shader-key`, and the F1 menu always agree. Leave VICTORY_HW_RT /
# XIAOHU_HW_RT unset here unless the player chose on or off, and keep VICTORY_UPLOAD_GUARD /
# VICTORY_PLACED_COPIED / VICTORY_THIN_UPLOAD_ORDER strictly opt-in via victory-settings.txt or -More.
function Set-HwRtDefaults([hashtable]$Settings, $Menu, [hashtable]$More) {
    $null = $Settings, $Menu, $More
}
# Normalizes VICTORY_MENU_DLSS (all values the F1 menu writes for upscaler_mode plus off/dlaa).
function Resolve-MenuDlssMode([string]$Raw, [string]$Fallback) {
    $t = "$Raw".Trim().ToLowerInvariant()
    if (-not $t) { return $Fallback }
    switch ($t) {
        'off' { return 'off' }
        '0' { return 'off' }
        'dlaa' { return 'dlaa' }
        'native' { return 'dlaa' }
        'ultraquality' { return 'ultraquality' }
        'ultra quality' { return 'ultraquality' }
        'ultra_quality' { return 'ultraquality' }
        'ultra-quality' { return 'ultraquality' }
        'quality' { return 'quality' }
        'balanced' { return 'balanced' }
        'performance' { return 'performance' }
        'ultraperformance' { return 'ultraperformance' }
        'ultra performance' { return 'ultraperformance' }
        'ultra_performance' { return 'ultraperformance' }
        'ultra-performance' { return 'ultraperformance' }
        default { return $Fallback }
    }
}
# Keeps the script's default VICTORY_REFLEX_BOOST=1 untouched when the player made no explicit
# Reflex choice, but lets an explicit VICTORY_REFLEX / XIAOHU_REFLEX choice in victory-settings.txt
# or -More win over the script's default boost (unless VICTORY_REFLEX_BOOST was also set explicitly).
function Resolve-ReflexSettings([hashtable]$Settings, $Menu, [hashtable]$More) {
    $explicitReflex = $false
    foreach ($k in 'VICTORY_REFLEX', 'XIAOHU_REFLEX') {
        if ($Menu -and $Menu.Contains($k) -and "$($Menu[$k])".Trim()) { $explicitReflex = $true }
        if ($More -and $More.ContainsKey($k) -and "$($More[$k])".Trim()) { $explicitReflex = $true }
    }
    if (-not $explicitReflex) { return }
    $explicitBoost = $false
    foreach ($bk in 'VICTORY_REFLEX_BOOST', 'XIAOHU_REFLEX_BOOST') {
        if ($Menu -and $Menu.Contains($bk) -and "$($Menu[$bk])".Trim()) { $explicitBoost = $true }
        if ($More -and $More.ContainsKey($bk) -and "$($More[$bk])".Trim()) { $explicitBoost = $true }
    }
    if (-not $explicitBoost) {
        $Settings.Remove('VICTORY_REFLEX_BOOST')
    }
}
# Normalizes -RenderScale (medium -> 0.58, high -> 0.75, or a number 0.33..1.0); empty/invalid returns ''.
function Resolve-RenderScaleValue([string]$Raw) {
    $t = "$Raw".Trim().ToLowerInvariant()
    if (-not $t) { return '' }
    if ($t -eq 'medium') { return '0.58' }
    if ($t -eq 'high') { return '0.75' }
    $num = 0.0
    if ([double]::TryParse($t, [Globalization.NumberStyles]::Float, [Globalization.CultureInfo]::InvariantCulture, [ref]$num)) {
        if ($num -ge 0.33 -and $num -le 1.0) {
            return $num.ToString('0.####', [Globalization.CultureInfo]::InvariantCulture)
        }
    }
    return ''
}
# Sets XIAOHU_UPSCALER_SCALE for both DLSS and FSR when -RenderScale is given, unless the player explicitly
# saved an upscaler mode/scale in victory-settings.txt or asked for -Dlss off.
function Set-RenderScaleSetting([hashtable]$Settings, [string]$RenderScale, $Menu, [bool]$ExplicitDlssOff) {
    $val = Resolve-RenderScaleValue $RenderScale
    if (-not $val -or $ExplicitDlssOff) { return '' }
    if ($Menu) {
        foreach ($mk in 'VICTORY_MENU_DLSS', 'XIAOHU_UPSCALER_SCALE', 'VICTORY_UPSCALER_SCALE') {
            if ($Menu.Contains($mk) -and "$($Menu[$mk])".Trim()) { return '' }
        }
    }
    $Settings['XIAOHU_UPSCALER_SCALE'] = $val
    return $val
}
# Reads victory-settings.txt safely (UTF-16LE/BE BOM, UTF-8 BOM, plain UTF-8) into a case-insensitive
# OrderedDictionary with uppercase keys and outer quotes stripped so hand-added switches survive intact.
function Read-SettingsMenuFile([string]$Path) {
    if (Get-Command Read-VictorySettingsMap -ErrorAction SilentlyContinue) {
        return (Read-VictorySettingsMap $Path)
    }
    $map = New-Object 'System.Collections.Specialized.OrderedDictionary' ([StringComparer]::OrdinalIgnoreCase)
    if (-not $Path -or -not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $map }
    $bytes = [IO.File]::ReadAllBytes($Path)
    $text = if ($bytes.Length -ge 2 -and $bytes[0] -eq 0xFF -and $bytes[1] -eq 0xFE) {
        [Text.Encoding]::Unicode.GetString($bytes, 2, $bytes.Length - 2)
    } elseif ($bytes.Length -ge 2 -and $bytes[0] -eq 0xFE -and $bytes[1] -eq 0xFF) {
        [Text.Encoding]::BigEndianUnicode.GetString($bytes, 2, $bytes.Length - 2)
    } elseif ($bytes.Length -ge 3 -and $bytes[0] -eq 0xEF -and $bytes[1] -eq 0xBB -and $bytes[2] -eq 0xBF) {
        (New-Object Text.UTF8Encoding($false)).GetString($bytes, 3, $bytes.Length - 3)
    } else {
        (New-Object Text.UTF8Encoding($false)).GetString($bytes)
    }
    foreach ($raw in ($text -split "`n")) {
        $line = $raw -replace "`r", ''
        if ($line -match '^\s*((?:VICTORY|XIAOHU)_[A-Z0-9_]+)\s*=(.*)$') {
            $k = $Matches[1].ToUpperInvariant()
            $v = $Matches[2].Trim()
            if ($v.Length -ge 2 -and (($v.StartsWith('"') -and $v.EndsWith('"')) -or ($v.StartsWith("'") -and $v.EndsWith("'")))) {
                $v = $v.Substring(1, $v.Length - 2)
            }
            $map[$k] = $v
        }
    }
    return $map
}
# Clears stale XIAOHU_* aliases in $Settings when the launcher / F1 menu has chosen an explicit
# frame-rate pacing or frame-generation mode via VICTORY_* (unless the caller passed XIAOHU_* in -More).
function Clear-ShadowedXiaohuSettings([hashtable]$Settings, $Menu, [hashtable]$More, [bool]$FixedStep, [int]$FpsWanted) {
    if ($FixedStep -and $FpsWanted -gt 0 -and -not ($More -and $More.ContainsKey('XIAOHU_FRAME_INTERVAL_US'))) {
        $Settings.Remove('XIAOHU_FRAME_INTERVAL_US')
    }
    if (-not $FixedStep -and $FpsWanted -gt 60 -and -not ($More -and $More.ContainsKey('XIAOHU_FRAME_INTERVAL_MS'))) {
        $Settings.Remove('XIAOHU_FRAME_INTERVAL_MS')
    }
    if ($Menu -and $Menu.Contains('VICTORY_MENU_FRAMEGEN') -and "$($Menu['VICTORY_MENU_FRAMEGEN'])".Trim()) {
        if (-not ($More -and $More.ContainsKey('XIAOHU_FRAMEGEN'))) {
            $Settings.Remove('XIAOHU_FRAMEGEN')
        }
        if (-not ($More -and $More.ContainsKey('XIAOHU_FRAMEGEN_X'))) {
            $Settings.Remove('XIAOHU_FRAMEGEN_X')
        }
    }
}
# Repairs two saved Upscaler choices after Join-Settings; every other start keeps what it had:
# - Default, DLSS or XeSS writes an empty VICTORY_PC_FSR=, which also took away the VICTORY_PC_FSR=1 of cards that
#   upscale with PC FSR (AMD, Intel): the start then ran with the upscaler off and no frame generation.
# - XeSS (VICTORY_UPSCALER=xess) lost to VICTORY_MENU_DLSS / VICTORY_PC_FSR inside victory.exe.
# Upscaler = Off ($Dlss 'off', also set for cards without DLSS) and an XIAOHU_UPSCALER set by hand are left alone.
function Resolve-UpscalerSettings([hashtable]$Settings, [hashtable]$More, [bool]$PcFsr, [string]$Dlss, [string]$EnvUpscaler = '') {
    if ($Dlss -eq 'off') { return }
    $byHand = "$($Settings['XIAOHU_UPSCALER'])".Trim()
    if (-not $byHand) { $byHand = "$EnvUpscaler".Trim() }
    $named = if ($byHand) { $byHand } else { "$($Settings['VICTORY_UPSCALER'])".Trim() }
    if ($named -in 'off', '0') { return }
    if (-not $byHand -and $named -in 'xess', '3') { $Settings['XIAOHU_UPSCALER'] = 'xess' }
    if ($PcFsr -and -not $Settings.ContainsKey('VICTORY_PC_FSR') -and -not ($More -and $More.ContainsKey('VICTORY_PC_FSR'))) {
        $Settings['VICTORY_PC_FSR'] = '1'
    }
}
# On an Intel card with libxess.dll ($IntelXess) a player who left the upscaler on Default gets XeSS, named before
# VICTORY_PC_FSR and VICTORY_MENU_DLSS can name another (victory.exe takes those first). VICTORY_PC_FSR stays: it names the
# quality mode, and FSR upscales where XeSS cannot start. $DlssAsked: 'off' where the player took the upscaler off.
function Set-IntelXessDefault([hashtable]$Settings, [bool]$IntelXess, [string]$DlssAsked, [string]$EnvUpscaler = '') {
    if (-not $IntelXess -or $DlssAsked -eq 'off') { return }
    foreach ($named in $Settings['XIAOHU_UPSCALER'], $EnvUpscaler, $Settings['VICTORY_UPSCALER']) {
        if ("$named".Trim() -notin @('', 'auto', 'default')) { return }
    }
    $Settings['XIAOHU_UPSCALER'] = 'xess'
}
# The last word on the upscaler. As Series S the game shows a black screen where victory.exe leaves its upscaler alone: it
# does so for XIAOHU_UPSCALER=off, and for VICTORY_MENU_DLSS=off with neither VICTORY_DLSS=1 nor VICTORY_PC_FSR=1 beside it.
# That is what a saved "Upscaler: Off" comes to on AMD, Intel and GTX 16 cards (it empties VICTORY_PC_FSR), what a line
# XIAOHU_UPSCALER=off in victory-settings.txt comes to (the game reads that file too), and what an RTX card without NVIDIA's
# files starts with. $Instead upscales there then: fsr, or xess on an Intel card that has its file. A card without DLSS
# ($NoDlss) that is told to use it by name gets $Instead as well: victory.exe would take the game's own upscaler, and frame
# generation needs another. What -More or this window's environment names holds for this start as it is.
function Set-UpscalerFloor([hashtable]$Settings, [hashtable]$More, [bool]$SeriesS, [bool]$NoDlss, [string]$Instead = 'fsr', [string]$EnvUpscaler = '') {
    if ($EnvUpscaler.Trim() -or ($More -and "$($More['XIAOHU_UPSCALER'])".Trim())) { return }
    $up = "$($Settings['XIAOHU_UPSCALER'])".Trim()
    if ($NoDlss -and $up -in 'dlss', '1') { $Settings['XIAOHU_UPSCALER'] = $Instead; return }
    if (-not $SeriesS -or ($up -and $up -notin 'off', '0')) { return }
    if ("$($Settings['VICTORY_PC_FSR'])".Trim() -eq '1' -or "$($Settings['VICTORY_DLSS'])".Trim() -eq '1') { return }
    $Settings['XIAOHU_UPSCALER'] = $Instead
}
# Frame generation as the player chose it, not as the mode has it: 0 off, 2 to 6, $null where nobody chose. $Named: named in
# the environment (Read-NamedFrameGen). Then the lines of victory-settings.txt or -More, in the order victory.exe takes them
# (config.rs): a number under VICTORY_FRAMEGEN wins over the row of the F1 menu, a plain on or off does not. $IgnoreRow: a
# 16 GB start, which leaves that row out.
function Get-ChosenFrameGen($Named, $Menu, [hashtable]$More, [bool]$IgnoreRow) {
    if ($null -ne $Named) { return $Named }
    $said = { param($name) foreach ($from in @($Menu, $More)) { if ($from) { $v = "$($from[$name])".Trim(); if ($v) { return $v } } } }
    $plain = "$(& $said 'VICTORY_FRAMEGEN')"
    $order = @("$(& $said 'XIAOHU_FRAME_GENERATION')", "$(& $said 'VICTORY_FRAMEGEN_X')", $(if ($plain -match '^[2-6]x?$') { $plain }),
        $(if (-not $IgnoreRow) { "$(& $said 'VICTORY_MENU_FRAMEGEN')" }), $plain, "$(& $said 'VICTORY_FRAME_GENERATION')")
    foreach ($v in $order) {
        $rate = (Read-NamedFrameGen "$v" '').Rate
        if ($null -ne $rate) { return $rate }
    }
    return $null
}
# What a player who chose XeSS is told when its file is not there; '' when it is, or when another upscaler is chosen.
# $Folders: where victory.exe looks too, each itself and its xess and bin folders. $Instead: what upscales then.
function Get-XessMissingNote([hashtable]$Settings, [string]$EnvUpscaler, [string[]]$Folders, [string]$Instead) {
    $named = "$($Settings['XIAOHU_UPSCALER'])".Trim()
    if (-not $named) { $named = "$EnvUpscaler".Trim() }
    if (-not $named) { $named = "$($Settings['VICTORY_UPSCALER'])".Trim() }
    if ($named -notin 'xess', '3') { return '' }
    foreach ($f in $Folders) {
        if (-not "$f".Trim()) { continue }
        foreach ($d in $f, (Join-Path $f 'xess'), (Join-Path $f 'bin')) {
            if (Test-Path -LiteralPath (Join-Path $d 'libxess.dll') -PathType Leaf) { return '' }
        }
    }
    return "XeSS is chosen, but its file libxess.dll is not in the folder xess: $Instead upscales instead. Get-Intel-XeSS.cmd fetches the file from Intel."
}
# Runs $Work with this console reading and showing UTF-8, which victory.exe writes: Windows PowerShell and pwsh otherwise
# read a program's lines in the console's old code page, and every warning in Russian, Chinese or German came out garbled,
# in the log too. Put back afterwards, also after Ctrl+C. Where there is no console, nothing changes.
function Invoke-WithUtf8Output([scriptblock]$Work) {
    $before = $null
    try { $before = [Console]::OutputEncoding; [Console]::OutputEncoding = New-Object Text.UTF8Encoding($false) } catch { }
    try { & $Work }
    finally { if ($before) { try { [Console]::OutputEncoding = $before } catch { } } }
}
# Shader worker counts. Ours keep processors free for the running game; an offline shader build (preload) has the PC to
# itself and chooses its own count (XIAOHU_WORKERS_BY_LAUNCHER=1), unless the player named one (22 Dec 2026: 4 workers
# built on every 6-core PC). A count the player names is the count: victory.exe asks for *_PIPELINE_WORKERS first, so ours
# goes when only *_PRELOAD_THREADS or *_PRELOAD_CPU is named. $Few: a PC with little memory or 12 threads and less.
function Set-WorkerSettings([hashtable]$Settings, $Menu, [hashtable]$More, [bool]$Few) {
    $byUs = $More -and "$($More['XIAOHU_WORKERS_BY_LAUNCHER'])" -eq '1'
    $byUsEnv = "$env:XIAOHU_WORKERS_BY_LAUNCHER" -eq '1'
    $named = {
        param([string[]]$Names)
        @($Names | Where-Object {
                "$($Menu[$_])".Trim() -or
                ($More -and -not $byUs -and "$($More[$_])".Trim()) -or
                (-not $byUsEnv -and "$([Environment]::GetEnvironmentVariable($_))".Trim())
            }).Count -gt 0
    }
    $workers = & $named @('XIAOHU_PIPELINE_WORKERS', 'VICTORY_PIPELINE_WORKERS')
    $threads = & $named @('XIAOHU_PRELOAD_THREADS', 'VICTORY_PRELOAD_THREADS', 'XIAOHU_PRELOAD_CPU', 'VICTORY_PRELOAD_CPU')
    if ($threads -and -not $workers) {
        $Settings.Remove('VICTORY_PIPELINE_WORKERS')
    } elseif ($Few -and -not $Settings['XIAOHU_PRELOAD_THREADS'] -and -not $env:XIAOHU_PRELOAD_THREADS) {
        $Settings['XIAOHU_PRELOAD_THREADS'] = if ($Settings['VICTORY_PIPELINE_WORKERS']) { $Settings['VICTORY_PIPELINE_WORKERS'] } else { '4' }
    }
    $Settings['XIAOHU_WORKERS_BY_LAUNCHER'] = if ($workers -or $threads) { '0' } else { '1' }
}
# Sets variables for a first start only (no pipeline list yet) and names them in XIAOHU_START_FILLED, with spaces between:
# F1's "Save & Restart" hands its whole environment on, and clears the names it finds there, so that the next run does not
# go without the usual shaders. One the player has set already stays, and is not named.
function Set-StartFilled([hashtable]$Values) {
    $marked = @("$env:XIAOHU_START_FILLED" -split '\s+' | Where-Object { $_ })
    foreach ($k in @($Values.Keys | Sort-Object)) {
        if ("$([Environment]::GetEnvironmentVariable($k))".Trim() -and $marked -notcontains $k) { continue }
        Set-Item "Env:$k" $Values[$k]
        if ($marked -notcontains $k) { $marked += $k }
    }
    $env:XIAOHU_START_FILLED = $marked -join ' '
}
# Frame generation as the player named it in the environment (XIAOHU_FRAME_GENERATION, XIAOHU_FRAME_GENERATOR; the words
# victory.exe takes). Rate: 0 off, 2 to 6, $null nothing named; Kind: dlss, fsr, mvfg or ''; Unknown: what is neither.
function Read-NamedFrameGen([string]$Rate, [string]$Kind) {
    $named = @{ Rate = $null; Kind = ''; Unknown = @() }
    switch -Regex ($Rate.Trim()) {
        '^$' { break }
        '^(0|off|false|no)$' { $named.Rate = 0; break }
        '^(1|on|true|yes)$' { $named.Rate = 2; break }
        '^([2-6])x?$' { $named.Rate = [int]$Matches[1]; break }
        default { $named.Unknown += "XIAOHU_FRAME_GENERATION=$Rate" }
    }
    switch -Regex ($Kind.Trim()) {
        '^(auto)?$' { break }
        '^(dlss|1)$' { $named.Kind = 'dlss'; break }
        '^(fsr[34]?|2)$' { $named.Kind = 'fsr'; break }
        '^(mvfg|vfg|3)$' { $named.Kind = 'mvfg'; break }
        default { $named.Unknown += "XIAOHU_FRAME_GENERATOR=$Kind" }
    }
    $named
}
# The size of the picture the player chose, as text ('' where nobody chose), and where it stands. A mode names a size too
# (VICTORY_MENU_RES and VICTORY_NATIVE_1440P, below), and in the game the environment wins over its settings.ini: a choice
# that stands only there was lost at every start. $Menu, $More: victory-settings.txt, -More. $OldMenu: the settings file of
# the program's own folder, which the game reads where this folder has none (else $null). $Ini: `resolution` in settings.ini.
# $Restart: by F1's "Save & Restart", with the window of the start before it: what the file says counts there, "Default" too.
function Get-ChosenSize($Menu, [hashtable]$More, $OldMenu, [string]$Ini, [bool]$Restart, [hashtable]$Own, [string[]]$WindowNames) {
    $names = 'XIAOHU_NATIVE_OUTPUT', 'VICTORY_NATIVE_OUTPUT', 'XIAOHU_NATIVE_SIZE', 'VICTORY_NATIVE_SIZE', 'XIAOHU_RESOLUTION', 'VICTORY_RESOLUTION'
    $size = '^(?:\d{3,4}x\d{3,4}|\d{3,4}p?|4k)$'
    $in = {
        param($From)
        foreach ($n in $names) { $v = "$($From[$n])".Trim(); if ($v -match $size) { return $v } }
        # 1440 alone is what version 2 wrote with every Series X mode: the game does not take it as a choice either.
        $v = "$($From['VICTORY_MENU_RES'])".Trim()
        if ($v -match $size -and $v -ne '1440') { return $v }
        return ''
    }
    $says = { param($From) @(@($names) + 'VICTORY_MENU_RES' | Where-Object { $From.Contains($_) }).Count -gt 0 }
    foreach ($from in $Menu, $More) {
        if ($from) { $v = & $in $from; if ($v) { return @{ Size = $v; At = 'victory-settings.txt' } } }
    }
    $fileSays = [bool]($Menu -and (& $says $Menu))
    if (-not ($Restart -and $fileSays)) {
        foreach ($n in $names) {
            $v = "$([Environment]::GetEnvironmentVariable($n))".Trim()
            # At a restart VICTORY_ names are the start's before it: "Reset to Defaults" leaves no line of them in the file.
            if ($Restart -and $n -like 'VICTORY_*' -and $WindowNames -notcontains $n) { continue }
            # Our own, still there from an earlier start in the same window, is nobody's choice.
            if ($v -match $size -and ($Restart -or -not $Own -or $Own[$n] -ne $v)) { return @{ Size = $v; At = $n } }
        }
    }
    if ($fileSays) { return @{ Size = ''; At = '' } }
    if ($OldMenu -and (& $says $OldMenu)) { return @{ Size = (& $in $OldMenu); At = 'the older victory-settings.txt' } }
    if ($Ini -match $size) { return @{ Size = $Ini; At = 'settings.ini, where the F1 menu keeps it' } }
    return @{ Size = ''; At = '' }
}
# End of Format-RestartArgs.
# As given, before the menu's saved choices stand in for them below.
$given = @{
    NoD3D12 = [bool]$NoD3D12
    Ram16 = [bool]$Ram16
    Ram16GB = [bool]$Ram16GB; NoRam16GB = [bool]$NoRam16GB
    Build = $Build; SeriesS = [bool]$SeriesS; Res = $Res; Dlss = $Dlss; RenderScale = $RenderScale; FrameGen = [bool]$FrameGen; FrameGenX = $FrameGenX
    FrameGenReady = [bool]$FrameGenReady; NoFrameGenReady = [bool]$NoFrameGenReady; FgType = $FgType; Fps = $Fps
    FixedStep = [bool]$FixedStep; PictureFixes = [bool]$PictureFixes; NoPictureFixes = [bool]$NoPictureFixes; Card8GB = [bool]$Card8GB; NoCard8GB = [bool]$NoCard8GB; Card12GB = [bool]$Card12GB; NoCard12GB = [bool]$NoCard12GB
}
# The checks before the game loads and the card's memory for the 8 GB profile ($card8BelowMB, Get-CardOwnMB,
# Get-LaunchReadings, Format-LaunchChecks). Without that file: no checks and no profile by itself; the start goes on.
$checks = $false
try { . (Join-Path $PSScriptRoot 'launch-checks.ps1'); $checks = [bool](Get-Command Format-LaunchChecks -ErrorAction SilentlyContinue) } catch { }
# What play-gta6-framegen.ps1 found out for this one start (XIAOHU_LAUNCH_FAST).
$ahead = $global:XiaohuStartAhead
$global:XiaohuStartAhead = $null
# XIAOHU_STABLE_PATH=1 or auto (off by default): start the game through one fixed path, a junction to this folder, so the GPU
# driver's per-program shader cache carries over to the next release instead of starting empty in every new folder
# (Get-StableRepo). Everything below that is built from $repo (the exe, the settings file, the working folder) then
# goes through the link; $repoReal stays the folder itself. Read from XIAOHU_ only: the VICTORY_ switches of a start
# are cleared before the game, and a restart from the F1 menu must come back to the same path.
$repoReal = $repo
$stablePathOn = if ($checks -and (Get-Command Test-StablePathEnabled -ErrorAction SilentlyContinue)) { Test-StablePathEnabled -Repo $repo } else { "$($env:XIAOHU_STABLE_PATH)".Trim() -match '^(?i)(1|on|true|yes)$' }
if ($checks -and $stablePathOn -and (Get-Command Get-StableRepo -ErrorAction SilentlyContinue)) {
    $repo = Get-StableRepo $repo -Hold
    $viaLink = $env:LOCALAPPDATA -and ($repo.TrimEnd('\') -ieq (Join-Path $env:LOCALAPPDATA 'victory-run'))
    if ($viaLink -and $repo -ne $repoReal) { Write-Host "Fixed launch path (XIAOHU_STABLE_PATH): $repo -> $repoReal" }
    elseif ($viaLink) { Write-Host "Fixed launch path (XIAOHU_STABLE_PATH): $repo" }
    else { Write-Host 'Fixed launch path (XIAOHU_STABLE_PATH) asked for, but the link could not be made; starting from this folder.' }
}
# The F1 menu's "PRELOAD SHADERS" restarts this with -Preload (and VICTORY_PRELOAD=1, read here before the
# switches below are cleared).
$preload = $Preload -or $env:VICTORY_PRELOAD -eq '1'
$preloadThen = $env:VICTORY_PRELOAD_THEN   # the menu's line for after the preload (crates\victory-gpu\src\host\menu.rs)
$menuRestart = $env:VICTORY_MENU_RESTART   # an F1 menu restart (menu.rs; its tick, any non-empty value): carried to the game below
$prebuildHandled = $env:VICTORY_PREBUILD_HANDLED -eq '1'
$prebuildMode = "$($env:VICTORY_PREBUILD_MODE)".Trim().ToLowerInvariant()
$prebuildPipelines = "$($env:VICTORY_PREBUILD_PIPELINES)".Trim()   # the folder of compiled pipelines the window found in use
# What the F1 menu saved: its own choices (VICTORY_MENU_...) stand in for this script's options, and its
# switches go over the settings below. An empty value unsets a switch.
$menuFile = Join-Path $repo 'victory-settings.txt'
$menu = Read-SettingsMenuFile $menuFile
# What the player chose beats what the mode names, wherever it stands: in a new version's folder the F1 menu's choices are
# in the game's settings.ini alone (Add-KeptChoices in launch-checks.ps1).
$iniRows = @{}
$fromWindow = @{}
$ownNames = @{}
$windowNames = @("$env:VICTORY_WINDOW_NAMES" -split ' ' | Where-Object { $_ })
if ($checks -and (Get-Command Add-KeptChoices -ErrorAction SilentlyContinue)) {
    $iniRows = Read-GameIniRows $menu $repo
    $skipRows = @()
    # Only modes 5 and 6 go over a cap; else the game takes it from there itself.
    if ($Fps -le 0) { $skipRows += 'frame_rate' }
    # Saved frame generation does not count in a fresh start of the 16 GB profile (below).
    if ($Ram16 -and -not $menuRestart) { $skipRows += 'frame_generation' }
    # A render scale named by hand: GTA6_RENDER_SCALE, which the launcher sets only where the player chose one.
    if ((Resolve-RenderScaleValue "$env:GTA6_RENDER_SCALE") -or (Resolve-RenderScaleValue $RenderScale) -notin '', '0.58') { $skipRows += 'upscaler_mode' }
    foreach ($from in $global:XiaohuOwnChoices, $global:XiaohuOwnFrameGen) { if ($from) { foreach ($k in $from.Keys) { if ($from[$k]) { $ownNames[$k] = $from[$k] } } } }
    # Restarted by F1, this window has all the start before it set, also what the menu has taken back since. Of its VICTORY_
    # names only those the player had set in the window before that start ($windowNames) are a choice.
    if ($menuRestart) { foreach ($n in $ChoiceRows.Window) { if ($windowNames -notcontains $n) { $ownNames[$n] = "$([Environment]::GetEnvironmentVariable($n))".Trim() } } }
    $kept = @(Add-KeptChoices $menu $More $iniRows $skipRows $ownNames $fromWindow)
    if ($kept.Count) { Write-Host "Chosen in F1, and kept whatever the mode says (settings.ini): $($kept -join ', '). F1 changes it." }
}
# Nothing that is proven ready is asked for again (launch-checks.ps1).
$launchFast = $checks -and (Get-Command Test-LaunchFast -ErrorAction SilentlyContinue) -and (Test-LaunchFast $menu)
$ram16Request = if ($menu.Contains('VICTORY_RAM16_PROFILE')) { $menu['VICTORY_RAM16_PROFILE'] }
    elseif ($menu.Contains('XIAOHU_RAM16_PROFILE')) { $menu['XIAOHU_RAM16_PROFILE'] }
    elseif ($env:VICTORY_RAM16_PROFILE) { $env:VICTORY_RAM16_PROFILE }
    else { $env:XIAOHU_RAM16_PROFILE }
$ram16On = [bool]$Ram16 -or ($ram16Request -eq '1')
$fpsWanted = $Fps
$resExplicit = $PSBoundParameters.ContainsKey('Res')
if ($ram16On) {
    # 16 GB RAM profile defaults to Series S 1080p with frame generation off; explicit F1 restarts still override.
    $SeriesS = $true
    $FrameGen = $false
    $FrameGenReady = $false
}
# The 6 GB card profile (XIAOHU_CARD6_PROFILE=1; off by default): Series S 1080p, frame generation off, render scale 0.5.
# victory.exe sets the whole profile itself, but only what nobody named, and every start from here names these three. What
# the player named (a line in victory-settings.txt, another scale than Medium) stays.
$card6On = $false
if ($checks -and (Get-Command Test-Card6ProfileSwitch -ErrorAction SilentlyContinue)) {
    $card6On = Test-Card6ProfileSwitch $(if ($menu['XIAOHU_CARD6_PROFILE']) { $menu['XIAOHU_CARD6_PROFILE'] } else { "$($menu['VICTORY_CARD6_PROFILE'])" })
}
if ($card6On) {
    if (-not ($menu['XIAOHU_CONSOLE'] -or $menu['VICTORY_CONSOLE'])) { $SeriesS = $true }
    if (-not ($menu['XIAOHU_FRAME_GENERATION'] -or $menu['VICTORY_FRAME_GENERATION'] -or $menu['VICTORY_FRAMEGEN'])) {
        $FrameGen = $false
        $FrameGenReady = $false
    }
    if ((Resolve-RenderScaleValue $RenderScale) -eq '0.58') { $RenderScale = '0.5' }
    Write-Host 'The 6 GB card profile is on (XIAOHU_CARD6_PROFILE).'
}
# Frame generation the player named in the environment goes before the mode's and the saved choice, in the F1 menu's file too.
# Not at a restart from that menu, which clears these names: what it saved counts again there, and where it saved nothing the
# options, which carry the named choice on. Values this script set itself, still there from an earlier start in the same
# window ($global:XiaohuOwnFrameGen), are nobody's choice.
$fgNamed = Read-NamedFrameGen '' ''
if (-not $menuRestart) {
    $fgSaid = @{}
    foreach ($n in 'FRAME_GENERATION', 'FRAME_GENERATOR') {
        $v = "$([Environment]::GetEnvironmentVariable("XIAOHU_$n"))".Trim()
        if ($v -and $global:XiaohuOwnFrameGen -and $global:XiaohuOwnFrameGen["XIAOHU_$n"] -eq $v) { $v = '' }
        if (-not $v) { $v = "$([Environment]::GetEnvironmentVariable("VICTORY_$n"))".Trim() }
        $fgSaid[$n] = $v
    }
    $fgNamed = Read-NamedFrameGen $fgSaid.FRAME_GENERATION $fgSaid.FRAME_GENERATOR
}
if ($null -ne $fgNamed.Rate) {
    $FrameGen = $fgNamed.Rate -ge 2
    if ($FrameGen) { $FrameGenX = $fgNamed.Rate }
    $given.FrameGen = [bool]$FrameGen; $given.FrameGenX = $FrameGenX
    foreach ($k in 'VICTORY_MENU_FRAMEGEN', 'XIAOHU_FRAME_GENERATION', 'VICTORY_FRAME_GENERATION', 'XIAOHU_FRAMEGEN', 'XIAOHU_FRAMEGEN_X', 'VICTORY_FRAMEGEN', 'VICTORY_FRAMEGEN_X') { $menu.Remove($k) }
    Write-Host "Frame generation: $(if ($FrameGen) { "${FrameGenX}x" } else { 'off' }), as XIAOHU_FRAME_GENERATION asks."
}
if ($fgNamed.Kind) {
    $FgType = $fgNamed.Kind
    $given.FgType = $FgType
    foreach ($k in 'VICTORY_MENU_FG_TYPE', 'XIAOHU_FRAME_GENERATOR', 'VICTORY_FRAME_GENERATOR') { $menu.Remove($k) }
    Write-Host "Frame generator: $FgType, as XIAOHU_FRAME_GENERATOR asks."
}
foreach ($u in $fgNamed.Unknown) { Write-Host "Not known, so left out: $u (off or 2x to 6x; dlss, fsr or mvfg)." }
if (-not ($Ram16 -and -not $menuRestart) -and $menu.Contains('VICTORY_MENU_CONSOLE')) { $SeriesS = $menu['VICTORY_MENU_CONSOLE'] -eq 'series-s' }
if ($SeriesS -and -not $resExplicit) { $Res = '1080' }
if ($menu['VICTORY_MENU_RES'] -in '1080', '1440', '1080to1440', '4k', '936', '720') { $Res = $menu['VICTORY_MENU_RES'] }
$oldMenu = $null
if (-not (Test-Path -LiteralPath $menuFile -PathType Leaf)) {
    $oldHome = @($env:XIAOHU_HOME, $env:VICTORY_HOME, $(if ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA 'victory' }) | Where-Object { $_ })[0]
    if ($oldHome) { $oldMenu = Read-SettingsMenuFile (Join-Path $oldHome.Trim().Trim('"') 'victory-settings.txt') }
}
$sizeChosen = Get-ChosenSize $menu $More $oldMenu "$($iniRows['resolution'])" ([bool]$menuRestart) $global:XiaohuOwnSize $windowNames
$resByHand = [bool]$sizeChosen.Size
if ($resByHand) {
    foreach ($known in @('4k', '^(4k|2160p?|3840x2160)$'), @('1440', '^(1440p?|2560x1440)$'), @('1080', '^(1080p?|1920x1080)$'), @('936', '^(936p?|1664x936)$'), @('720', '^(720p?|1280x720)$')) {
        if ($sizeChosen.Size -match $known[1]) { $Res = $known[0] }
    }
    Write-Host "Picture size: $($sizeChosen.Size), as you chose ($($sizeChosen.At)). It stays whatever the mode says; F1, Resolution changes it."
}
if ($menu.Contains('VICTORY_MENU_DLSS')) { $Dlss = Resolve-MenuDlssMode $menu['VICTORY_MENU_DLSS'] $Dlss }
$explicitDlssOff = ($Dlss -eq 'off')
$timesWanted = $FrameGenX
# Explicit fresh PLAY_16GB (-Ram16) launch (not an F1 SAVE AND RESTART):
# a stale saved VICTORY_MENU_FRAMEGEN line in victory-settings.txt must not silently force FG back on.
$ignoreSavedFgForRam16 = [bool]$Ram16 -and -not [bool]$menuRestart
if ($menu.Contains('VICTORY_MENU_FRAMEGEN')) {
    if ($ignoreSavedFgForRam16) {
        if ($menu['VICTORY_MENU_FRAMEGEN'] -match '^[1-6]$') {
            Write-Host "16 GB RAM profile (-Ram16): ignoring saved VICTORY_MENU_FRAMEGEN=$($menu['VICTORY_MENU_FRAMEGEN']) so frame generation stays off (use F1 > SAVE AND RESTART if you want to enable it)."
            if ($reportDetails) { $launchReasons += "16 GB RAM profile (-Ram16): ignored saved VICTORY_MENU_FRAMEGEN=$($menu['VICTORY_MENU_FRAMEGEN'])." }
        }
    } else {
        # 0: off; 2 to 6: that many frames shown for each one rendered (1, from an older file: 2).
        $FrameGen = $menu['VICTORY_MENU_FRAMEGEN'] -match '^[1-6]$'
        if ($menu['VICTORY_MENU_FRAMEGEN'] -match '^[2-6]$') { $timesWanted = [int]$menu['VICTORY_MENU_FRAMEGEN'] }
    }
}
if ($menu['VICTORY_MENU_FG_TYPE'] -in 'auto', 'dlss', 'fsr', 'fsr4', 'mvfg', 'vfg') { $FgType = $menu['VICTORY_MENU_FG_TYPE'] }
# AMD FidelityFX FSR 3 / FSR 4 frame generation generates at most one frame per rendered frame (2X max).
if ($FgType -in 'fsr', 'fsr4' -and $FrameGen -and $timesWanted -gt 2) {
    $timesWanted = 2
    Write-Host 'FSR: 2X MAX (capped from higher frame generation multiplier).'
}
if ($menu['VICTORY_MENU_FPS'] -eq 'uncapped') { $fpsWanted = 1000 }
elseif ($menu['VICTORY_MENU_FPS'] -match '^\d+$' -and [int]$menu['VICTORY_MENU_FPS'] -ge 10 -and [int]$menu['VICTORY_MENU_FPS'] -le 1000) { $fpsWanted = [int]$menu['VICTORY_MENU_FPS'] }
elseif ($menu['VICTORY_MENU_FPS'] -match '^\d+$' -and [int]$menu['VICTORY_MENU_FPS'] -ge 1 -and [int]$menu['VICTORY_MENU_FPS'] -lt 10) {
    Write-Host "WARNING: ignoring absurdly low VICTORY_MENU_FPS=$($menu['VICTORY_MENU_FPS']) (< 10 fps) in victory-settings.txt."
    if ($reportDetails) { $launchReasons += "Ignored absurdly low VICTORY_MENU_FPS=$($menu['VICTORY_MENU_FPS']) (< 10 fps)." }
}
if ($fpsWanted -ge 1 -and $fpsWanted -lt 10) {
    Write-Host "WARNING: ignoring absurdly low -Fps $fpsWanted (< 10 fps); keeping default frame-rate pacing."
    if ($reportDetails) { $launchReasons += "Ignored absurdly low -Fps $fpsWanted (< 10 fps)." }
    $fpsWanted = 0
}
$logicalThreads = [Environment]::ProcessorCount
$defaultPipelineWorkers = if ($logicalThreads -le 12) { '4' } else { '12' }
$settings = @{
    # Submission and copy machinery
    VICTORY_THIN = '1'; VICTORY_JOIN_PARTS = '8'; VICTORY_RELAY = '2'; VICTORY_RELAY_COPY = '1'; VICTORY_WIDE_BACK = '1'
    VICTORY_CARD_REHASH_RUNS = '1'; VICTORY_JOIN_COPIES = '1'; VICTORY_CARD_STEPS = '2'
    # The card kept awake: off (VICTORY_AB in one mode 3 run, 8 s turns, off / on: 30.0 / 27.9 fps, every on turn
    # slower than both off turns beside it, spread between turns 1.75; submit thread worked 32.7 / 36.0 ms)
    VICTORY_CARD_AWAKE = '0'
    VICTORY_CARD_BUFFERS_MIN_KB = '64'; VICTORY_INDIRECT_WINDOW = '1'; VICTORY_INDIRECT_BATCH = '2'
    VICTORY_UPLOAD_AHEAD = '1'; VICTORY_SHOW_AFTER = '1'; VICTORY_MAP_THREADS = '1'
    # VICTORY_SLOTS_TOGETHER: on since v1.6 (below). Within the spread of VICTORY_AB runs, left off:
    # VICTORY_CARD_IN_SEND 33.9 / 33.7, VICTORY_GUARD_WORDS 32.7 / 32.5, VICTORY_FRONT_SIFT and VICTORY_FLUSH_SIFT
    # 33.7 / 33.3 / 33.5 / both 33.5.
    # Shader writes into big write-combined copies stay on the card (-5 ms a frame)
    VICTORY_WC_NO_BACK = '1'; VICTORY_WC_NO_BACK_MIN_KB = '1024'
    # The title's page-mapping copies kept without Windows views (no cutscene freezes at scene cuts)
    VICTORY_SOFT_VIEWS = 'copies'
    # Textures: pool with no blocks made ahead, 32 ms a pass, no catch-up, levels not on demand (sharp)
    VICTORY_TEXTURE_POOL = '1'; VICTORY_RIPE_BLOCKS = '0'; VICTORY_TEXTURE_NO_WAIT = '1'; VICTORY_TEXTURE_CATCHUP = '0'
    VICTORY_TEXTURE_STAGE_MS = '32'; VICTORY_LEVELS_ON_DEMAND = '0'
    VICTORY_PRELUDE_UPLOADS = '1'; VICTORY_SHOW_NEW_LATER = '1'; VICTORY_POOL_SMALL = '1'; VICTORY_TABLED_REREAD = '1'
    VICTORY_QUEUE_HOST_TEXTURES = '0'
    # Descriptor heaps' records
    VICTORY_HEAP_SYNC_FIRST = '1'; VICTORY_SYNC_IN_PLACE = '1'; VICTORY_SPANS_QUICK = '1'; VICTORY_SYNC_FINE = '1'
    VICTORY_HEAP_SYNC_AT_SUBMIT = '1'
    # On upstream's recorded walk (d7c2d8a7), 262,144 dynamic slots dropped up to 1,900 draws in
    # 5 s; 393,216 dropped none. A capped heap leaves 606,783 view slots for the title, down from 737,855.
    VICTORY_DYNAMIC_SLOTS = '393216'
    # Light without the title's ray tracing: an estimate of indirect light (specular off, matching rt-tester-6)
    VICTORY_AMBIENT = '0.8'; VICTORY_AMBIENT_AIR = '1.5'; VICTORY_AMBIENT_SPECULAR = '0'
    # Pixel programs keep the console's early depth test
    VICTORY_EARLY_DEPTH = '1'
    # Leave VICTORY_LEAVE_OUT unset by default so atmospheric scatter (731a39171b568298) and
    # defrag/face-relocation (02384a60fda6f2d0) run cleanly; opt in via victory-settings.txt or -More.
    # Pipelines the title makes are written down, so `victory warm` can make them ahead
    VICTORY_PIPELINE_BOOK = '1'
    # Pipelines the library cannot hold are made again every start: up to 12 makers on >12-thread CPUs,
    # capped at 4 on <=12-thread CPUs (e.g. 6-core Ryzen 5 5500) and <20 GB RAM hosts so shader compilation
    # never thrashes 6-core CPUs or 16 GB RAM.
    VICTORY_PIPELINE_LOWEST = '0'; VICTORY_PIPELINE_WORKERS = $defaultPipelineWorkers; VICTORY_PIPELINE_SLOW = '0'
    # Slot eviction off: its walk over every texture was the texture part of a 26-57 ms sweep on the
    # submit thread about once a second, and this base has the lock-order inversion (texture registry
    # against a slot's stripe) that upstream fixed in cf338eab. With the next line, RTX 4070 12 GB,
    # Series S, standing in the cell: frames over 50 ms a minute 36, 4, 1.5 against 66, 48, 42 (three
    # pairs of runs), the sweep's mean 13-14 ms against 35 ms, fps rendered the same.
    VICTORY_SLOT_EVICT = '0'
    # The idle texture sweep by the card's need, not by the host rule: the card at 8.6-9.0 GB of a
    # 10.5 GB budget and never over (with the host rule 10.4-10.7 GB, over for 1-8 s in a camera turn),
    # the process flat at 24.6 GB private over 8 minutes against 26.8-27.0 GB. In 11 minutes of play
    # no "Exceeded VRAM budget" warning from Streamline (7,616 in the 10 minutes played before).
    VICTORY_HOST_TEXTURE_SWEEP = '0'
    # Memory stack (skornuta): old allocators taken anew, small buffers packed
    VICTORY_ALLOCATOR_TRIM = '1'
    VICTORY_BUDGET_PACK = '1'
    # The first stable version (30 Nov): an R32_UINT alias of an R9G9B9E5 texture copied in one copy, not two
    # through a buffer (upstream 1ef976c3; 59 of 59 alias views of the cell run and of the owner's play are such).
    VICTORY_ALIAS_DIRECT = '1'
    # Leave VICTORY_WINDOWS_BAR_MB unset globally so Rust's VRAM-scaled window_mapped_most_for()
    # (256 / 1024 / 1536 / 4096 MiB) runs automatically; card8/card10/ram16 profiles or -More can still override.
    # The list of pipelines to make at load is saved every 60 s in a file of its own, so a crash or a forced
    # close no longer loses up to ten minutes of it. On the owner's save (30 Nov; a cutscene's camera cuts) one
    # minute made 16 pipelines on first sight instead of 62 and waited 66 ms for them instead of 861.
    VICTORY_EARLY_SAVE_S = '60'
    # v1.3: the next submission is prepared while the last is sent, on a thread of its own ('0' turns it off). Heavy
    # test scene: frame median 36.1 -> 33.7 and 35.1 -> 35.0 ms; with the striped lock fps 29.1 -> 30.4, > 50 ms 43 -> 29.
    VICTORY_SUBMIT_SPLIT = '1'
    # v1.3: the guards' lock in stripes ('0' turns it off): heavy test scene, frame median -3.0 / -2.1 / +0.1 ms in
    # three pairs; on the boat cutscene the refresh -0.6 / -0.9 ms.
    VICTORY_GUARDS_SHARD = '1'
    # v1.4: a guarded texture is hashed at most once a frame while nothing tells of a write to it ('0' turns it off).
    # Heavy test scene, two pairs: texture hashing 3.48 -> 2.01 ms, refresh flush -0.53 ms, preparing -0.8 ms; boat
    # cutscene with the owner's settings, one pair: hashing 6.00 -> 2.65 ms, preparing -1.6 ms, frame median -1.1 ms;
    # no stale texture seen. The trade: one untold write to a texture that is not hot is found up to 8 frames later,
    # once per texture.
    VICTORY_HASH_ONCE = '1'
    # v1.5: card memory under a second user of the card. Small textures from a pool of their own (POOL_SMALL with
    # POOL_SMALL_APART above / here).
    # v1.7.3: the host's spare buffers back to the exe's defaults (VICTORY_BUFFERS_AHEAD, VICTORY_EXACT_POOL_MB,
    # VICTORY_SEND_SPARE_MB unset, as in v1.4): with v1.5's caps a heavy scene's frames were less even.
    VICTORY_POOL_SMALL_APART = '1'
    # v1.6: the slots of the card's steps written under one hold of the heaps' lock, what they showed before let go
    # together ('0' turns it off). Heavy test scene, VICTORY_AB in one run: the slots 0.254 -> 0.10-0.11 us a fill,
    # about 0.8 ms a frame of preparing; again 0.104 in a second run. (On fps it was inside the spread on 29 Nov.)
    VICTORY_SLOTS_TOGETHER = '1'
    # v1.9: frame generation's rescue (VICTORY_FG_RESCUE) is in the exe, off; '1' turns it on.
    # v1.8.3: one Streamline frame token per title frame, shared by DLSS and frame generation ('0' turns it off).
    # Before, each asked with its own counter; every switch-on that entered the missing-tag mode had the two counters
    # 0 apart modulo 6 (Streamline keeps 6 frames), no clean one did. Test starts with it: 0 missing-tag lines.
    # v1.9.1: VICTORY_SL_ONE_TOKEN no longer set (off): in the owner's by-eye comparison of 2 Dec (window in front,
    # frame generation at 2x both times) play stuttered with it on and not with it off. '1' through -More turns it on.
    # v1.9.3: one Streamline token per frame again, with the simulation-start marker set where two counters set it
    # (VICTORY_SL_TOKEN_AHEAD, lead110): the old missing-tag clash, provoked on Streamline's ring of 32, gives no tag
    # line with it (24 without). It turns the one-token wiring on by itself, so VICTORY_SL_ONE_TOKEN stays unset.
    # '0' or unset: off. VICTORY_SL_DLSS_STEER, VICTORY_SL_SIM_AT_PRESENT and VICTORY_SL_GAP_START stay unset.
    # v1.9.4: VICTORY_SL_TOKEN_AHEAD no longer set: off since v1.9.4 by the owner's eye (2 Dec 07:05), so frame
    # generation is back to v1.9.2's two frame numbers. The code stays as an off switch; '1' through -More turns it on.
    # v1.8: a submission's one asking made first, what lands the direct way noted in the journal after its bytes are
    # in ('0' turns it off). Heavy test scene, separate runs: the asking 2.73-2.85 -> 2.37-2.49 ms a frame (-0.24 to
    # -0.42 in every window), nothing asked again after flights. VICTORY_ASK_AHEAD stays off.
    VICTORY_ASK_FIRST = '1'
    # v1.8.1: VICTORY_GPU_RO_SKIP (v1.8's read-only skip) is no longer set, so it is off: with it on the title drew a
    # palm tree where the shore's dead tree stands (one pair, on vs off), and a run with it had 1-4 s frames while the
    # PC paged hard. The code stays, off, for study ('1' through -More turns it on).
    # v1.8.2: the freeze when the world is entered. Upload buffers of our own made resident with their creation, not
    # waited for ('1' or unset waits, as before), and a submission's sends in reusable chunks ('0' or unset: off).
    # Boat cutscene, one pair (both on vs both off): the world-entry frame 2,626 -> 1,861 ms, its longest wait for new
    # memory 560 -> 11 ms; play the same within the spread (median 27.5 / 28.1 ms, longest 183 / 138 ms).
    VICTORY_WAIT_RESIDENT_UPLOADS = '0'
    VICTORY_SEND_CHUNKS = '1'
    # v1.8.2 marks trial: write marks. Translated shaders mark the pieces their buffer stores touch, and the compare
    # after a submission looks only at marked pieces ('0' or unset: off, as before; a new shader key). Honour lets the
    # compare skip pieces the marks say are unchanged ('0' or unset: every declared range compared).
    VICTORY_WRITE_MARKS = '1'
    VICTORY_MARKS_HONOUR = '1'
    # v1.8.3: where the card and the title both wrote the same bytes since the last landing, the title's bytes are
    # kept when the card's copy lands (VICTORY_LAND_TITLE_WINS; '0' or unset: the card's, as before).
    # v2.3: OFF. With it on, landing pushed the title's bytes back over the card's (GPU skinning output) while
    # later frames were in flight: black / torn skinned meshes (owner's PC, 5 Dec; tester 7B/4B bisect).
    VICTORY_LAND_TITLE_WINS = '0'
    # v2.3: GPU-written card buffers (skinned vertices) take exact dword-diff uploads, never blind copies or whole
    # pages over the GPU's output, plus the HW RT refit/TLAS ordering fixes: the black / torn character flicker.
    VICTORY_SKIN_ORDER = '1'
    # v2.3: card buffers by owner (Xiaohu-style): GPU-only buffers skip write-back, refresh and watch; CPU-only
    # buffers go up one way; only shared ones merge (owner's PC, 5 Dec: 82% of card copy traffic skipped).
    VICTORY_CARD_OWNER = '1'
    # v1.8.3: title memory read-only for the card left out of the planner's read test for fills only, still compared
    # and merged; the first difference found there turns it off for the run ('0' turns it off). In-run A/B: planning
    # -36 %, 0 differences in 3 runs, pictures the same.
    VICTORY_GPU_RO_PLAN = '1'
    # v1.9: the picture fixes ('-NoPictureFixes' leaves the fixes unset). Rays miss every node while the structure
    # builder is off (VICTORY_BVH_MISS: no garbage light from unbuilt structures, purple/magenta plants); NaN and
    # infinity in written colours become 0 (VICTORY_NAN_SCRUB: no black blobs spread by blur and the temporal
    # upscaler). Both are keys of the shader cache.
    VICTORY_BVH_MISS = '1'
    VICTORY_NAN_SCRUB = '1'
    # The two near-terrain layers use infinity for a saturated colour channel.
    VICTORY_NAN_SCRUB_ONE = '7684dd778f02c82f,768b3b09838ccf17'
    VICTORY_NAN_SCRUB_ONE_AS = 'finite'
    # v1.9.1: VICTORY_KEEP_SHOWN unset again (kept unchecked, as before v1.9). With 'checked' a moved slot showed the
    # neutral texture about 250 times a second in v1.9's check runs, where earlier versions kept the old texture until
    # the upload landed. 'checked' through -More is still available (after upstream 4e77a5c5 by 101Leafy).
    # DirectStorage workers & priority left unset by default so Xiaohu's core-scaled
    # worker pool (12-16 workers on multi-core CPUs at below-normal priority -1) runs
    # unthrottled. Explicit VICTORY_DSTORAGE_WORKERS / VICTORY_DSTORAGE_PRIORITY env
    # or victory-settings.txt overrides still apply.
    # v1.9: indirect argument and count ranges kept inside the buffers the call names, and the indirect window never
    # clamping records past that end (from upstream #1321; '0' turns it off, as before). A call past its buffer's end
    # is dropped instead of reading what lies after it.
    VICTORY_INDIRECT_RANGE = '1'
    # Keep per-frame pipeline wait budget unset (opt-in via victory-settings.txt or -More) so
    # draws and indirect dispatches are not dropped during shader warmup.
    # v1.9.2: the trees' culling programs translated as the title means them (VICTORY_TREE_CULL, after upstream
    # 24556e2b5): palms and mangroves that were missing are drawn. A new shader key: one re-translation at the first
    # start (~1 min). Outdoor cutscenes cost a little more (30.1 vs 32.0 frames a second, +205 MB card memory); play
    # the same. '0' turns it off.
    VICTORY_TREE_CULL = '1'
    # v1.9.7: the water's tile classification and the light probes' variance filter translated (VICTORY_LDS_PROOFS,
    # after upstream 82221d1ac, PR #1773): before, they were refused on this card and their dispatches dropped. An
    # exact proof, no barriers. A new shader key: one re-translation at the first start. '0' turns it off.
    VICTORY_LDS_PROOFS = '1'
    VICTORY_FILE_BUFFERED = '1'
    VICTORY_COMPARE_ROOM_KB = '1024'
    VICTORY_WATCH_SKIP_REFUSED = '1'
    # v1.9.9: start the virtual texture writer pipeline at creation and wait at first use if it is still compiling.
    # This keeps its page draw from being dropped. '0' turns it off.
    VICTORY_VT_WRITE_WAIT = '1'
    # Keep the original remap waits and record the cost of long frames.
    VICTORY_REMAP_WAIT_TOUCHING = 'count'
    VICTORY_LONG_FRAME_LINES = '1'
    # v1.9.7: the in-scattering pass (731a39171b568298, left out above through VICTORY_LEAVE_OUT) runs while the camera is
    # under water only (VICTORY_SCATTER_UNDER_WATER): without it the water was almost black there. Above water as before.
    # Nothing when the pass is not left out (the F1 menu's RUN). Anything but '1' turns it off.
    VICTORY_SCATTER_UNDER_WATER = '1'
    # v1.9.4: the game window's focus state is the system's foreground window (VICTORY_FOCUS_REAL, lead110), read at each
    # focus message and checked once a second: the log's focus lines are true from the window's start (a window activated
    # inside its own thread while another program keeps the foreground was said to have "gained" it), and they, the
    # caption and the "frame generation paused" notice name the program in front (its file name and its window's class,
    # never a window's title). Input and the notice's rule as before. '0' turns it off.
    VICTORY_FOCUS_REAL = '1'
    # v1.9.4: the game window brought in front once at its start (VICTORY_FRONT_AT_START, lead110) when the launch's
    # console, a terminal, the desktop, the taskbar or no window is in front: the one in front as the game started, or any
    # of them with no keyboard or mouse input since (after an F1 restart); never from another program. Started behind the
    # console, frame generation showed no frame of its own until a click. '0' turns it off.
    VICTORY_FRONT_AT_START = '1'
    # A preload (-Preload, F1's PRELOAD SHADERS) builds only the pipelines earlier runs drew with into the driver's
    # cache, not all ~88k known ones: minutes instead of half an hour after a shader change. '0' for all.
    VICTORY_PRELOAD_USED = '1'
    # v2.2: shaders checked before each start (apps\victory\src\play.rs auto_preload). The run writes what its shaders
    # were made for (translator and its switches, card, driver) beside the pipeline library; when that, or this
    # victory.exe, differs from what the last finished preload prepared, the next start first rebuilds the pipelines
    # earlier runs drew with (`victory preload --used --auto`), so a new build or driver does not stutter in the world.
    # Stopped half way, it runs again at the next start. '0' turns it off.
    VICTORY_PRELOAD_AUTO = '1'
    # v2.1: the changes that passed on 3-4 Dec (RTX 4070 12 GB, 31 GB RAM, mode 3; BOAT and HEAVY against the load
    # baselines). Each one off with NAME=0 in victory-settings.txt (an empty value also unsets it).
    # Title threads capped at normal priority, audio's time critical kept (Darner PR #199): 2 runs, BOAT turn 28.6 -> 31.3 / 33.3 fps, turn frames > 50 ms 28 -> 6 / 1, HEAVY +1-4 %, no audio warnings. Its 0 is the cap: 'off' or an empty value turns it off.
    VICTORY_TITLE_PRIORITY_MAX = '0'
    # The once-a-second sweep on its own thread: submit-thread sweep 1,243 -> 274 ms a run (longest 60 -> 0.46 ms); HEAVY turn frames > 50 ms 7 -> 0, BOAT 28 -> 9.
    VICTORY_SWEEP_OFF_THREAD = '1'
    # Slot eviction's VRAM line counted as room() counts it (#3829); fired live in both dsweep runs. Acts only with VICTORY_SLOT_EVICT=1 (off above).
    VICTORY_SLOT_EVICT_KEPT = '1'
    # Slot eviction's 33-49 ms texture scan off the submit thread, cycle-free locks; 0 errors, shots clean. Acts only with VICTORY_SLOT_EVICT=1 (off above).
    VICTORY_SLOT_EVICT_ASIDE = '1'
    # Unchanged table entries not looked up again: HEAVY descriptor lookups 80,095 -> 57,568 a frame (-28 %), fps the same, shots identical.
    VICTORY_TABLE_SAME = '1'
    # Graphics root arguments the list already holds not set again: 359-439 calls a frame skipped (HEAVY), draw workers -4.5 ms a frame summed.
    VICTORY_ROOT_ARG_SKIP = '1'
    # A title copy flushes only the refreshes it writes over: HEAVY flushes 31.6 -> 20.0 a frame (-37 %), submit list steps -0.6 ms; BOAT shots clean.
    VICTORY_SCOPED_WRITES = '1'
    # Retired descriptor resources collected in batches: list-worker cycles -4.2 to -4.4 % (~51,000 locks a frame gone), BOAT turn 30.6-31.5 -> 32.3-32.7 fps.
    VICTORY_RETIRE_BATCH = '1'
    # Write-watch asks with a 256 KiB gap: helper CPU -16.8 %, submit asking 2.2 -> 1.8 ms, 1,390 -> 1,020 MB scanned a frame (HEAVY).
    VICTORY_WATCH_FEW = '1'
    # The memory four below (ram16b step 2, measured with a fifth that version 3 does not have; 2 HEAVY runs): peak private 25.7 -> 23.4 / 23.1 GB, median free RAM 1.3 -> 3.3 / 3.8 GB, fps the same.
    # Windows of asks with a length cut on a 1 MiB grid, not 4 MiB (with the others: the RAM saving above). '0' keeps 4 MiB.
    VICTORY_WINDOW_KB = '1024'
    # A root view's window begins at its ask, not at the 4 MiB line below it (with the others: the RAM saving above).
    VICTORY_WINDOW_TAILS = '1'
    # Tail and fine-grid asks found under the read lock first (FoxHound c9d1c41; with the others: the RAM saving above).
    VICTORY_LOOSE_READ = '1'
    # Mesh streams end at the next live texture (FoxHound 0aab0c5; with the others: the RAM saving above).
    VICTORY_STREAM_BOUND = '1'
    # DirectStorage reads through worker buffers kept steady (Darner, ported by dfile/dfile3; spare memory capped and
    # shrunk when RAM runs low, STAGING_NEXT off): HEAVY 40.3 / 40.7 fps, turn frames > 50 ms 0, peak RAM as v2.1.
    VICTORY_DSTORAGE_BUFFERS = '1'
    VICTORY_DSTORAGE_STEADY = '1'
    # v2.2: the changes that passed on 4 Dec (same PC, BOAT and HEAVY against v2.1). Each one off with NAME=0 in
    # victory-settings.txt.
    # The texture pass's independent per-slot work spread over worker threads.
    VICTORY_TEXPAR = '1'
    # Dynamic descriptor references kept lock-free per list, retired in batches.
    VICTORY_KEEP_REF_LOCAL = '1'
    # Frames in flight paced so the submit thread no longer waits on the relay lock: HEAVY turn frames > 50 ms 7 -> 0,
    # longest 73 -> 30 ms.
    VICTORY_FLIGHT_PACE = '1'
    # v2.3: verified RT-OFF/shared picture, flicker, ambient, RAM, streaming, CPU, and latency fixes.
    # (VICTORY_UPLOAD_GUARD / VICTORY_PLACED_COPIED /
    # VICTORY_THIN_UPLOAD_ORDER stay opt-in via victory-settings.txt / -More so RT-ON avoids
    # SetPredication / batch-stall / twin-copy overhead; VICTORY_RAYMISS_KEEP=1 (v2.6; was rt, which kept
    # CS_RayMiss skipped on RT-OFF and left some cars black) runs it always: sky/horizon/glass miss
    # rays with or without VICTORY_HW_RT=1; VICTORY_INDIRECT_POOL=1 cuts
    # indirect batch buffer allocs across Mode 3 and RT-ON; VICTORY_HW_RT /
    # VICTORY_PLACED_WAIT / VICTORY_PRESENT_OVERLAP stay unset.)
    VICTORY_DLSSG_FIX_CONSTANTS = '1'
    VICTORY_PARTLY_CLAMP = '1'
    VICTORY_NEUTRAL_ALL_KINDS = '1'
    VICTORY_STATE_SYNC_FIX = '1'
    VICTORY_SPLIT_HEAP_SYNC = '1'
    VICTORY_DESC_DEFER_CLEAR = '1'
    VICTORY_KEEP_SHOWN_SAFE = '1'
    VICTORY_DESC_PAGE_BOUNDARY = '1'
    VICTORY_TEX_SLOT_SAFE = '1'
    VICTORY_AHEAD_FINISH_SAFE = '1'
    VICTORY_TEXPAR_BATCH_SAFE = '1'
    VICTORY_ALIAS_CACHE_SAFE = '1'
    VICTORY_RES_RETRY_TRANSIENT = '1'
    VICTORY_AMBIENT_FAST = '1'
    VICTORY_AMBIENT_GUARD = '1'
    VICTORY_AMBIENT_AIR_ROOM = '1'
    VICTORY_VEHICLE_STREAM_SAFE = '1'
    VICTORY_RESIDENT_FAST = '1'
    VICTORY_CACHE_DIET = '1'
    VICTORY_NO_MIRROR = '1'
    VICTORY_TEX_COPIES_RELEASE = '1'
    VICTORY_TEXTURE_SUPERSEDED = '1'
    VICTORY_LIST_FAST_V2 = '1'
    VICTORY_REFRESH_FAST = '1'
    VICTORY_SUBMIT_STEPS_FAST = '1'
    VICTORY_WIDE_FAST = '1'
    VICTORY_RELAY_HITCH_FIX = '1'
    VICTORY_INPUT_FAST = '1'
    VICTORY_SUBMIT_HOTPATH_V2 = '1'
    VICTORY_LIST_WORKERS_SMART = '1'
    VICTORY_HLE_FAST = '1'
    VICTORY_TEX_SIMD_FAST = '1'
    VICTORY_WC_STREAM_FAST = '1'
    VICTORY_SENDER_FAST = '1'
    VICTORY_COMPARE_FETCH_FAST = '1'
    VICTORY_REMAP_FAST = '1'
    VICTORY_WATCH_ASK_FAST = '1'
    VICTORY_PM4_FAST = '1'
    VICTORY_PSO_LOOKUP_FAST = '1'
    VICTORY_INDIRECT_HEAP_FAST = '1'
    VICTORY_DESC_SLOT_FAST = '1'
    VICTORY_REFLEX_BOOST = '1'
    VICTORY_ALIAS_CAST = '1'
    VICTORY_CLAMP_AHEAD = '1'
    # 3.1.7 (owner): Intel 12th-14th gen hybrid CPUs use the fast P-cores for the title and frame threads
    # (XIAOHU_CORES=fast); the old hybrid placement put the 5 recording workers and the time-critical audio threads on
    # E-cores only. VICTORY_HYBRID_PCORE=1 (or XIAOHU_CORES=hybrid) brings it back.
    VICTORY_HYBRID_PCORE = 'fast'
    VICTORY_X3D_CCD_PIN = '1'
    VICTORY_SLOT_EVICT_ON_FULL = '1'
    VICTORY_INDIRECT_POOL = '1'
    VICTORY_RAYMISS_KEEP = '1'
    # v2.3: verified RT-ON-only switches (zero effect when VICTORY_HW_RT is unset/0).
    VICTORY_RT_SHADOW_FIX = '1'
    VICTORY_HWRT_MIN_T = '1'
    VICTORY_HW_RT_FAST_LOAD = '1'
    VICTORY_HW_RT_SKIN_SYNC = '1'
    VICTORY_HW_RT_EVICT_SAFE = '1'
    VICTORY_HW_RT_PERF = '1'
    VICTORY_REFLECT_SHADERS = 'rt'
    VICTORY_EXACT64 = 'rt'
}
# Auto-16GB RAM savings: switches layered over $settings on PCs with less than $ram16BelowMB MB (20 GiB)
# of physical RAM, or with -Ram16GB (-NoRam16GB turns them off): 4 pipeline workers (preventing thrash on
# 16 GB RAM / 6-core CPUs) and bounded DirectStorage staging/buffer caps (VICTORY_DSTORAGE_*). The rest (smaller
# heaps, trims when Windows runs short of memory) victory.exe does by itself on such PCs.
# Off on >=20 GiB PCs; victory-settings.txt (including NAME=0) and -More still win.
$ram16Auto = [ordered]@{
    VICTORY_PIPELINE_WORKERS = '4'
    VICTORY_DSTORAGE_STAGING_CAP_MB = '64'
    VICTORY_DSTORAGE_BUFFER_BUDGET = '32'
}
# The 16 GB RAM profile (Mode 16 / ram16): off by default; turned on by -Ram16 (PLAY_16GB.cmd) or
# VICTORY_RAM16_PROFILE=1 in victory-settings.txt / env. The same switches, and VICTORY_WINDOWS_BAR_MB by the card and
# frame generation in Set-Ram16Settings.
$ram16Settings = $ram16Auto
# The card the game will take: the one the menu file names, else -More, else this window (XIAOHU_ADAPTER or
# VICTORY_ADAPTER, both kept for the game below).
$adapter = if ($checks) { Get-NamedLine 'ADAPTER' $menu $More } else { '' }
$selectedCard = if ($launchFast -and $ahead -and $ahead.Card -and $ahead.Adapter -ceq $adapter) { $ahead.Card } elseif ($checks -and (Get-Command Get-SelectedCard -ErrorAction SilentlyContinue)) { Get-SelectedCard $adapter } else { $null }
$gpuName = if ($selectedCard) { [string]$selectedCard.Name } elseif ($checks) { Get-CardOwnMB $adapter -NameOnly } else { '' }
$vram8gbBelowMB = 8704
$cardMB = if ($NoCard8GB -or -not $checks) { [int64]0 } elseif ($selectedCard) { [int64]$selectedCard.DedicatedMB } else { Get-CardOwnMB $adapter }
$simVramRaw = if ($menu['XIAOHU_SIMULATE_VRAM_MB']) { $menu['XIAOHU_SIMULATE_VRAM_MB'] }
    elseif ($menu['VICTORY_SIMULATE_VRAM_MB']) { $menu['VICTORY_SIMULATE_VRAM_MB'] }
    elseif ($More -and $More.ContainsKey('XIAOHU_SIMULATE_VRAM_MB')) { $More['XIAOHU_SIMULATE_VRAM_MB'] }
    elseif ($More -and $More.ContainsKey('VICTORY_SIMULATE_VRAM_MB')) { $More['VICTORY_SIMULATE_VRAM_MB'] }
    elseif ($env:XIAOHU_SIMULATE_VRAM_MB) { $env:XIAOHU_SIMULATE_VRAM_MB }
    else { $env:VICTORY_SIMULATE_VRAM_MB }
$simVramMB = if ($checks -and (Get-Command Get-SimulatedVramMB -ErrorAction SilentlyContinue)) { Get-SimulatedVramMB "$simVramRaw" } else { [int64]0 }
if ($simVramMB -gt 0 -and $cardMB -gt 0) {
    $cardMB = Get-EffectiveCardMB $cardMB $simVramMB
    Write-Host "simulated card $simVramMB MiB (XIAOHU_SIMULATE_VRAM_MB; launcher card_mb=$cardMB)"
}
# The card's real size for what stays behind after this start (the driver's heap below): 0, not known, when a smaller card
# is only played.
$realMB = if ($simVramMB -gt 0) { [int64]0 } elseif ($selectedCard) { [int64]$selectedCard.DedicatedMB } elseif ($checks) { [int64](Get-CardOwnMB $adapter) } else { [int64]0 }
$vramUnder8500 = -not $NoCard8GB -and $cardMB -gt 0 -and $cardMB -lt $vram8gbBelowMB
$noDlss = $checks -and (Test-CardWithoutDlss $gpuName)
$intelCard = if ($checks -and (Get-Command Test-IntelCard -ErrorAction SilentlyContinue)) { Test-IntelCard $gpuName } else { [bool]($gpuName -and ($gpuName -match '\bIntel\b')) }
$gtx16Fsr = $checks -and (Test-Gtx16Fsr $gpuName $menu $More)
$xessDir = if ($env:XIAOHU_XESS_PATH) { $env:XIAOHU_XESS_PATH } elseif ($env:VICTORY_XESS_PATH) { $env:VICTORY_XESS_PATH } else { Join-Path $repo 'xess' }
$hasIntelXess = $intelCard -and (Test-Path -LiteralPath (Join-Path $xessDir 'libxess.dll') -PathType Leaf)
$amdCard = $checks -and (Test-AmdCard $gpuName)
$amdFsr4 = $checks -and (Test-AmdFsr4Card $gpuName)
if ($intelCard -or $amdCard) {
    # NVIDIA Reflex is NVIDIA-only; never leave default Reflex boost wired on AMD or Intel cards.
    $settings.Remove('VICTORY_REFLEX_BOOST')
}
$vfgDir = if ($checks) { Get-VfgDir $repo } elseif ($env:VICTORY_VFG_RUNTIME) { $env:VICTORY_VFG_RUNTIME } else { Join-Path $repo 'nvidia-sdk\vfg' }
$hasVfgFiles = if ($checks) { Test-VfgFiles $vfgDir } else { Test-Path -LiteralPath (Join-Path $vfgDir 'NVVideoEffects.dll') -PathType Leaf }
$fgAsked = $FrameGen -or ($FrameGenReady -and -not $NoFrameGenReady)
# `auto` probes DLSS Frame Generation (RTX 40/50, or RTX 20/30 with user-modified NVIDIA SDK DLLs / MFG Unlocker)
# and falls back to native AMD FSR 3 on stock RTX 20/30. On AMD RDNA 2/3/3.5/4 cards, `auto`, `fsr` and `dlss` (from
# the settings of another card) become AMD PC FidelityFX FSR 4/3.1 (`fsr4`): FSR 4 on RX 9000, FSR 3 on the others.
# On Intel cards, DLSS/DLSS-G/VFG are unavailable: `auto`/`dlss`/`vfg`
# route to PC FidelityFX FSR 3.1 upscaling and analytical FSR 3 frame generation (2X max), or MVFG if selected.
# A GTX 16 has no DLSS either: the same FSR 3, or MVFG if selected.
# NVIDIA VFG only ships Ada/Blackwell models, so `auto` never hijacks RTX 20/30 to VFG; explicit `-FgType vfg` / F1 stays available on NVIDIA.
$effectiveFgType = if ($amdFsr4 -and $FgType -in 'auto', 'fsr', 'dlss') { 'fsr4' }
    elseif ($intelCard -and $FgType -in 'auto', 'dlss', 'fsr4', 'vfg') { 'fsr' }
    elseif ($gtx16Fsr -and $FgType -in 'auto', 'dlss', 'fsr4') { 'fsr' }
    else { $FgType }
$isMvfg = $effectiveFgType -in 'mvfg', 'vfg'
if ($amdFsr4 -and $FgType -eq 'dlss') {
    Write-Host "AMD card: DLSS frame generation is unavailable; AMD FSR $(if (Test-AmdRdna4Card $gpuName) { '4' } else { '3' }) (2X max) is used."
}
if ($intelCard -and $FgType -in 'dlss', 'vfg') {
    Write-Host 'Intel card: DLSS / NVIDIA VFG are unavailable; AMD FSR 3 (2X max) is used.'
}
$pcFsr = ($effectiveFgType -eq 'fsr4') -or (($intelCard -or $gtx16Fsr) -and -not $isMvfg)
if ($gtx16Fsr -and $pcFsr) {
    Write-Host "$gpuName has no DLSS: AMD FSR 3.1 upscales (XIAOHU_GTX16_FSR=0: as until version 3.5.2)."
    # Nobody has measured frame generation on these cards: the player's own choice turns it on, the mode alone does not.
    $fgChosen = Get-ChosenFrameGen $fgNamed.Rate $menu $More $ignoreSavedFgForRam16
    $fgOfMode = [bool]$FrameGen
    $FrameGen = $null -ne $fgChosen -and $fgChosen -ge 2
    if ($FrameGen) { $timesWanted = $fgChosen }
    $fgAsked = $FrameGen -or ($FrameGenReady -and -not $NoFrameGenReady)
    if ($fgOfMode -and $null -eq $fgChosen) {
        Write-Host 'Frame generation stays off until you choose it (Frame Generation 2x, in the F1 menu or the launcher): AMD FSR 3 then makes it.'
    }
    if (-not $SeriesS) {
        Write-Host 'Series X modes 1, 2, 4 and 6 need DLSS. Switching this run to Series S.'
        $SeriesS = $true
        if (-not $resExplicit -and -not $menu['VICTORY_MENU_RES'] -and -not $resByHand) { $Res = '1080' }
    }
}
# The upscaler saved as off: FSR upscales all the same (Series S has no picture without it), from this size. A GTX 16 keeps
# the half size it always had there.
$fsrWhenOff = if ($gtx16Fsr) { 'performance' } else { 'quality' }
$fgNo8gbCap = ($menu['VICTORY_FG_NO_8GB_CAP'] -eq '1') -or ($menu['XIAOHU_FG_NO_8GB_CAP'] -eq '1') `
    -or ($More -and ($More['VICTORY_FG_NO_8GB_CAP'] -eq '1' -or $More['XIAOHU_FG_NO_8GB_CAP'] -eq '1')) `
    -or ($env:VICTORY_FG_NO_8GB_CAP -eq '1') -or ($env:XIAOHU_FG_NO_8GB_CAP -eq '1')
# One rule with victory.exe started directly (launch-checks.ps1; without that file no card is known, and nothing is held).
$fgSaved = if ($FrameGen) { $timesWanted } else { 0 }
$fgTimes = if ($checks) {
    Resolve-FrameGenTimes $fgSaved $FgType ($pcFsr -or ($intelCard -and $effectiveFgType -eq 'fsr')) $(if ($vramUnder8500) { $cardMB } else { 0 }) $fgNo8gbCap { Get-ScreenHz } (Test-FgSavedX $menu $More)
} else { @{ Times = $fgSaved; ByMvfg = $false; Why = '' } }
if ($FrameGen) { $timesWanted = $fgTimes.Times }
if ($fgTimes.ByMvfg) {
    Write-Host "Frame generation ${timesWanted}x: the game's own MVFG makes it, as FSR makes 2x at most (Frame Generation 2x: FSR again)."
    if ($reportDetails) { $launchReasons += "Frame generation ${timesWanted}x by MVFG, the generator being on automatic." }
}
if ($fgTimes.Why -eq 'fsr') { Write-Host 'FSR: 2X MAX (capped from higher frame generation multiplier).' }
if ($fgTimes.Why -eq 'screen') {
    Write-Host "Frame generation is saved as ${fgSaved}x and starts at ${timesWanted}x: at ${fgSaved}x fewer than 30 drawn frames a second fit this screen's rate. To have it all the same, choose MVFG as the frame generator."
    if ($reportDetails) { $launchReasons += "Frame generation ${fgSaved}x held to ${timesWanted}x by the screen's rate." }
}
if ($fgTimes.Why -eq 'memory') {
    Write-Host "The card has $cardMB MB of its own memory: frame generation capped at 2X max (prevents VRAM exhaustion and GPU reset; set VICTORY_FG_NO_8GB_CAP=1 to override)."
    if ($reportDetails) { $launchReasons += "Card with $cardMB MB of its own memory: capped frame generation to 2X max." }
}
if ($gtx16Fsr -and $pcFsr -and $reportDetails) {
    $launchReasons += "Card without DLSS: Series S with AMD FSR 3.1 upscaling, frame generation $(if (-not $FrameGen) { 'off' } elseif ($fgTimes.ByMvfg) { "${timesWanted}x by MVFG" } else { 'by AMD FSR 3' })."
}
if ($checks) {
    $fx = Get-FsrDir $repo -IncludeUpscaler:($pcFsr -or $noDlss)
    if ($noDlss -or $pcFsr -or (-not $isMvfg -and ($FrameGen -or $FrameGenReady))) { Initialize-FsrFiles $gpuName $effectiveFgType $fx }
}
$dlssAsked = $Dlss
if ($noDlss -and -not $pcFsr) {
    if ($isMvfg) {
        if ($reportDetails) { $launchReasons += 'Card without DLSS: Series S with PC FSR upscaling and MVFG frame generation.' }
        if (-not $SeriesS) { Write-Host 'Series X modes 1, 2, 4 and 6 need DLSS. Switching this run to Series S.' }
        Write-Host "$gpuName uses Series S with PC FSR upscaling and MVFG frame generation (DLSS off)."
        $SeriesS = $true
        $Dlss = 'off'
    } else {
        if ($reportDetails) { $launchReasons += 'Card without DLSS: Series S with PC FSR upscaling, frame generation off.' }
        if (-not $SeriesS) { Write-Host 'Series X modes 1, 2, 4 and 6 need DLSS. Switching this run to Series S.' }
        Write-Host "$gpuName uses Series S with PC FSR upscaling (keeping FidelityFX loader hooked). DLSS and frame generation are off."
        $SeriesS = $true
        $Dlss = 'off'
        $FrameGen = $false
        $FrameGenReady = $false
        $fgAsked = $false
    }
    # Never force XIAOHU_UPSCALER=off when forcing Series S on Intel/non-DLSS GPUs:
    # leaving amd_fidelityfx_loader_xbox.dll unhooked causes a black screen.
    # On Intel cards with xess\libxess.dll present, leave XIAOHU_UPSCALER unset so the
    # runtime's Intel default order picks XeSS first and falls back to FSR.
    if (-not $settings['XIAOHU_UPSCALER'] -and -not $env:XIAOHU_UPSCALER -and -not $hasIntelXess) {
        $settings['XIAOHU_UPSCALER'] = 'fsr'
    }
}
# Not on Intel cards, which play as Series S below: victory.exe takes this switch for that console too, and drew 2560x1440.
if (-not $SeriesS -and -not $intelCard) {
    if ($Res -in '1440', '1080to1440') { $settings.VICTORY_NATIVE_1440P = '1' }
}
if ($intelCard -and -not $SeriesS) {
    if ($hasIntelXess) {
        Write-Host 'Intel card: Series X modes 1, 2, 4 and 6 need DLSS. Switching this run to Series S with Intel XeSS.'
        if ($reportDetails) { $launchReasons += 'Intel card: Series S with Intel XeSS upscaling (falls back to AMD FSR 3.1; DLSS and Reflex off).' }
    } else {
        Write-Host 'Intel card: Series X modes 1, 2, 4 and 6 need DLSS. Switching this run to Series S with AMD FSR 3.1 (run Get-Intel-XeSS.cmd for Intel XeSS).'
        if ($reportDetails) { $launchReasons += 'Intel card: Series S with PC FSR 3.1 upscaling (DLSS and Reflex off).' }
    }
    $SeriesS = $true
    if (-not $resExplicit -and -not $menu['VICTORY_MENU_RES'] -and -not $resByHand) { $Res = '1080' }
}
# XIAOHU_UPSCALER=off (victory-settings.txt, -More or this window) holds as Series X: with VICTORY_DLSS=1 or VICTORY_PC_FSR=1
# beside it victory.exe takes it for a leftover and upscales all the same. Frame generation has no input then and rests, MVFG
# too, which would make the run Series S. There the game has no picture without an upscaler, and off is not taken (below).
$upscalerByHand = "$($menu['XIAOHU_UPSCALER'])".Trim()
if (-not $upscalerByHand -and $More) { $upscalerByHand = "$($More['XIAOHU_UPSCALER'])".Trim() }
if (-not $upscalerByHand) { $upscalerByHand = "$env:XIAOHU_UPSCALER".Trim() }
$upscalerOff = -not $SeriesS -and $upscalerByHand -in 'off', '0'
if ($upscalerOff) {
    Write-Host "The upscaler is off (XIAOHU_UPSCALER=$upscalerByHand): the game's own is used, and frame generation rests."
    $Dlss = 'off'; $explicitDlssOff = $true; $pcFsr = $false
    $isMvfg = $false; $FrameGen = $false; $FrameGenReady = $false; $fgAsked = $false
}
if ($pcFsr) {
    if (-not $checks) {
        $fx = if ($env:VICTORY_FIDELITYFX_DIR) { $env:VICTORY_FIDELITYFX_DIR } else { Join-Path $repo 'amd-sdk\FidelityFX\bin' }
    }
    if (Test-Path -LiteralPath $fx) { $fx = (Resolve-Path -LiteralPath $fx).ProviderPath }
    $settings.VICTORY_PC_FSR = '1'; $settings.VICTORY_FIDELITYFX_DIR = $fx
    $settings.VICTORY_DLSS_MODE = if ($Dlss -eq 'off') { $fsrWhenOff } else { $Dlss }
    if ($intelCard) {
        if (-not $hasIntelXess -and -not $settings['XIAOHU_UPSCALER'] -and -not $env:XIAOHU_UPSCALER) {
            $settings.XIAOHU_UPSCALER = 'fsr'
        }
        $settings.Remove('VICTORY_DLSS')
    }
    if (-not (Test-Path -LiteralPath (Join-Path $fx 'amd_fidelityfx_upscaler_dx12.dll'))) {
        if ($reportDetails) { $launchReasons += 'AMD FidelityFX PC upscaler DLL missing.' }
        Write-Host "No AMD FidelityFX upscaler DLL in ${fx}: Get-AMD-FSR.cmd in the repository's folder fetches it from AMD"
        Write-Host '(about 85 MB, once, with both the FSR 3.1 / FSR 4 upscaler and FSR 3 / FSR 4 frame generation).'
    }
}
if (-not $pcFsr -and $Dlss -ne 'off') {
    # NVIDIA's files: where VICTORY_STREAMLINE_DIR / XIAOHU_DLSS_PATH says (victory-settings.txt, -More, or env),
    # else nvidia-sdk\Streamline\bin\x64 (where Get-NVIDIA-DLSS.cmd puts them) or bin\dlss.
    $slNamed = if ($menu['VICTORY_STREAMLINE_DIR']) { $menu['VICTORY_STREAMLINE_DIR'] }
        elseif ($menu['XIAOHU_DLSS_PATH']) { $menu['XIAOHU_DLSS_PATH'] }
        elseif ($More -and $More['VICTORY_STREAMLINE_DIR']) { $More['VICTORY_STREAMLINE_DIR'] }
        elseif ($More -and $More['XIAOHU_DLSS_PATH']) { $More['XIAOHU_DLSS_PATH'] }
        else { '' }
    $sl = if ($checks -and (Get-Command Get-DlssDir -ErrorAction SilentlyContinue)) { Get-DlssDir $repo $slNamed }
        elseif ($slNamed) { $slNamed }
        elseif ($env:XIAOHU_DLSS_PATH) { $env:XIAOHU_DLSS_PATH }
        elseif ($env:VICTORY_STREAMLINE_DIR) { $env:VICTORY_STREAMLINE_DIR }
        else { Join-Path $repo 'nvidia-sdk\Streamline\bin\x64' }
    $hasDlss = if ($checks -and (Get-Command Test-DlssFiles -ErrorAction SilentlyContinue)) { Test-DlssFiles $sl } else { (Test-Path -LiteralPath (Join-Path $sl 'nvngx_dlss.dll')) -or (Test-Path -LiteralPath (Join-Path $sl 'sl.interposer.dll')) }
    if ($hasDlss) {
        # Absolute: the title is started from the repository's folder, where a relative path is not found.
        $sl = (Resolve-Path -LiteralPath $sl).ProviderPath
        $settings.VICTORY_DLSS = '1'; $settings.VICTORY_DLSS_MODE = $Dlss; $settings.VICTORY_STREAMLINE_DIR = $sl
        if (-not $settings.ContainsKey('XIAOHU_DLSS_PATH')) { $settings.XIAOHU_DLSS_PATH = $sl }
        # Upscalings DLSS answers "out of VRAM" (a warning; 0-214 a run in mode 3) kept, not thrown away for a stale frame
        $settings.VICTORY_DLSS_VRAM_WARNING_KEPT = '1'
        if (-not $isMvfg) {
            if ($FrameGen) { $settings.VICTORY_FRAMEGEN = '1'; $settings.VICTORY_FRAMEGEN_X = [string]$timesWanted }
            elseif ($FrameGenReady -and -not $NoFrameGenReady) { $settings.VICTORY_FRAMEGEN = '1'; $settings.VICTORY_FRAMEGEN_X = '0' }   # ready, off
        }
        if ($settings.VICTORY_FRAMEGEN -eq '1') {
            # Frame generation kept on while a movie plays inside an upscaled scene: without it mode 3 had 0 presents
            # of the world with frame generation (an in-world movie kept it shut); with it 2x, 62-66 fps shown.
            $settings.VICTORY_MOVIE_GATE_SCENE = '1'
        }
    } else {
        if ($reportDetails) { $launchReasons += 'Missing NVIDIA files: running without DLSS and frame generation.' }
        Write-Host "No NVIDIA files in ${sl}: running without DLSS and frame generation. Get-NVIDIA-DLSS.cmd in the"
        Write-Host "repository folder fetches them from NVIDIA once (about 70 MB); VICTORY_STREAMLINE_DIR names another folder."
    }
}
# AMD FSR 3 / FSR 4 frame generation: made ready as DLSS Frame Generation is (on, or ready and off for the F1 menu).
# auto: DLSS Frame Generation where it runs, else FSR 3 (NVIDIA RTX 20/30) or FSR 4/3 with PC upscaler (AMD RDNA 2/3/3.5/4).
if ($effectiveFgType -in 'auto', 'fsr', 'fsr4' -and $fgAsked) {
    if (-not $checks) {
        $fx = if ($env:VICTORY_FIDELITYFX_DIR) { $env:VICTORY_FIDELITYFX_DIR } else { Join-Path $repo 'amd-sdk\FidelityFX\bin' }
    }
    if (Test-Path -LiteralPath $fx) { $fx = (Resolve-Path -LiteralPath $fx).ProviderPath }
    # Asked whatever is here: the layer checks the files and the card, and the start's notice (on the picture for
    # its first 30 s, and in this window) reports whether it runs.
    $settings.VICTORY_FSR_FRAMEGEN = if ($effectiveFgType -eq 'fsr4') { '4' } else { '1' }; $settings.VICTORY_FIDELITYFX_DIR = $fx
    if (-not (Test-Path -LiteralPath (Join-Path $fx 'amd_fidelityfx_framegeneration_dx12.dll'))) {
        if ($reportDetails) { $launchReasons += 'AMD FSR 3 / FSR 4 frame generation files missing.' }
        Write-Host "No AMD FSR files in ${fx}: Get-AMD-FSR.cmd in the repository's folder fetches them from AMD (about"
        Write-Host '85 MB, once, with both the FSR 3.1 / FSR 4 upscaler and FSR 3 / FSR 4 frame generation).'
    }
    # Both named: the generator stays on automatic (config.rs), so FSR makes 2x and MVFG what is more.
    if ($fgTimes.ByMvfg) { $settings.VICTORY_FRAMEGEN = '1'; $settings.VICTORY_FRAMEGEN_X = [string]$timesWanted }
    elseif ($effectiveFgType -in 'fsr', 'fsr4') { $settings.Remove('VICTORY_FRAMEGEN') }
    if (-not $settings.VICTORY_FRAMEGEN_X) { $settings.VICTORY_FRAMEGEN_X = if ($FrameGen) { [string]$timesWanted } else { '0' } }
}
if ($isMvfg) {
    $settings.Remove('VICTORY_FRAMEGEN')
    $settings.Remove('VICTORY_FRAMEGEN_X')
    $settings.Remove('VICTORY_FSR_FRAMEGEN')
    $settings.XIAOHU_FRAME_GENERATOR = 'mvfg'
    $settings.XIAOHU_FRAME_GENERATION = if ($FrameGen) { "${timesWanted}x" } else { 'off' }
    $settings.VICTORY_VFG_X = if ($FrameGen) { [string]$timesWanted } else { '0' }
}
if ($FixedStep -and $fpsWanted -gt 0) {
    $settings.VICTORY_FRAME_INTERVAL_US = [string][int][math]::Round(1000000 / $fpsWanted)
}
elseif ($fpsWanted -ge 1000) {
    # Explicit uncapped request (> 60): no interval wait of ours, and the title told 59 so simulation steps cleanly.
    $settings.VICTORY_FRAME_INTERVAL_MS = '0'; $settings.VICTORY_TITLE_FPS = '59'
    if (-not $env:XIAOHU_FRAME_RATE) { $settings.XIAOHU_FRAME_RATE = 'uncapped' }
}
elseif ($fpsWanted -gt 0) {
    # A frame-rate cap (30, 40, 60, 90, 120): XIAOHU_FRAME_RATE alone. VICTORY_FRAME_INTERVAL_MS=0 beside it did nothing
    # until "Default (Title)" was picked in the F1 menu: then the game ran uncapped.
    if (-not $env:XIAOHU_FRAME_RATE) { $settings.XIAOHU_FRAME_RATE = [string]$fpsWanted }
}
if ($NoPictureFixes) { foreach ($k in 'VICTORY_BVH_MISS', 'VICTORY_NAN_SCRUB', 'VICTORY_NAN_SCRUB_ONE', 'VICTORY_NAN_SCRUB_ONE_AS', 'VICTORY_BVH_MISS_SHADE') { $settings.Remove($k) } }
elseif ($PictureFixes) {
    $settings.VICTORY_BVH_MISS = '1'
    $settings.VICTORY_NAN_SCRUB = '1'
    $settings.VICTORY_NAN_SCRUB_ONE = '7684dd778f02c82f,768b3b09838ccf17'
    $settings.VICTORY_NAN_SCRUB_ONE_AS = 'finite'
}
$cardSmall = $cardMB -gt 0 -and $cardMB -lt $card8BelowMB
$card8On = -not $NoCard8GB -and ($Card8GB -or $cardSmall)
$card8How = if ($NoCard8GB) { '(-NoCard8GB)' } elseif ($Card8GB) { '(asked with -Card8GB)' } else { '(-NoCard8GB turns it off)' }
if ($card8On) { Set-SmallCardSettings $settings }
$fgOn = Test-Ram16FgOn $settings $noDlss $pcFsr
# From $card8BelowMB MB to 10,500 MB of the card's own (an RTX 3080 with 10 GB); 12 GB cards and larger are not touched.
$card10On = -not $NoCard8GB -and -not $card8On -and $cardMB -ge $card8BelowMB -and $cardMB -le 10500
if ($card10On) {
    Set-SmallCardSettings $settings
    Write-Host "10 GB card ($cardMB MB): the windows over the title's memory stay in the PC's memory (-NoCard8GB: on the card too). The game keeps under Windows' budget for the card by itself."
    if ($reportDetails) { $launchReasons += "10 GB card ($cardMB MB): VICTORY_WINDOWS_BAR_MB=0." }
}
$card12Env = if ($menu.Contains('XIAOHU_CARD12_PROFILE')) { $menu['XIAOHU_CARD12_PROFILE'] }
    elseif ($menu.Contains('VICTORY_CARD12_PROFILE')) { $menu['VICTORY_CARD12_PROFILE'] }
    elseif ($More -and $More.ContainsKey('XIAOHU_CARD12_PROFILE')) { $More['XIAOHU_CARD12_PROFILE'] }
    elseif ($More -and $More.ContainsKey('VICTORY_CARD12_PROFILE')) { $More['VICTORY_CARD12_PROFILE'] }
    elseif ($env:XIAOHU_CARD12_PROFILE) { $env:XIAOHU_CARD12_PROFILE }
    else { $env:VICTORY_CARD12_PROFILE }
$card12On = Test-Card12Profile $cardMB ([bool]$SeriesS) $card8On $card10On ([bool]$Card12GB) ([bool]$NoCard12GB) "$card12Env"
if ($NoCard12GB) {
    $settings.XIAOHU_CARD12_PROFILE = '0'
} elseif ($card12On) {
    Set-Card12Settings $settings $fgOn
    Write-Host "12 GB profile: on ($cardMB MB VRAM, Series X; -NoCard12GB or XIAOHU_CARD12_PROFILE=0 turns it off)."
    $launchReasons += "12 GB profile: on ($cardMB MB VRAM, Series X; -NoCard12GB turns it off)"
}
if ($card6On) { $settings.XIAOHU_CARD6_PROFILE = '1' }
if ($ram16On) {
    Set-Ram16Settings $settings $ram16Settings $cardMB $card8On $fgOn
    $barText = if ($settings.VICTORY_WINDOWS_BAR_MB -eq '0') { 'all windows over the title''s memory in the PC''s memory' } else { "up to $($settings.VICTORY_WINDOWS_BAR_MB) MB of the windows over the title's memory on the card" }
    Write-Host "The 16 GB RAM profile is on (Series S, $barText, $($settings.VICTORY_PIPELINE_WORKERS) shader workers)."
    if ($reportDetails) { $launchReasons += '16 GB RAM profile on (-Ram16 / VICTORY_RAM16_PROFILE=1).' }
}
# Asked on a card not under the limit (or not read): said here; under it, the checks below say it.
if ($card8On -and -not $cardSmall) { Write-Host "The 8 GB profile is on $card8How." }
# The checks before the game loads (scripts\launch-checks.ps1): a line for each thing wrong, none when all is well.
if ($checks) { try { Set-FoundGameDir (Split-Path -Parent (Resolve-Path -LiteralPath $Exe -ErrorAction Stop).ProviderPath) } catch { } }
$checkLines = @()
$checkRead = ''
$readings = $null
if ($checks) {
    $gameDir = try { Split-Path -Parent (Resolve-Path -LiteralPath $Exe -ErrorAction Stop).ProviderPath } catch { '' }
    $cacheNamed = Get-NamedLine 'CACHE_DIR' $menu $More
    try {
        $readCache = Get-CacheDir $cacheNamed $repo $menu
        $readings = if ($launchFast -and $ahead) { Receive-ReadingsAhead $ahead.Readings $gameDir $readCache } else { $null }
        if (-not $readings) { $readings = Get-LaunchReadings $gameDir $readCache }
        if (Get-Command Get-NvidiaDriverAdvice -ErrorAction SilentlyContinue) {
            $gpuDrv = if ($selectedCard) { [string]$selectedCard.DriverVersion } else { '' }
            $readings.DriverAdvice = Get-NvidiaDriverAdvice $readings.WindowsBuild $gpuName $gpuDrv
        }
        $checkLines = @(Format-LaunchChecks $readings ($FrameGen -and $effectiveFgType -notin 'fsr', 'fsr4', 'mvfg', 'vfg') $cardMB $card8On $card8How $card6On (Test-NeedsHags $gpuName $effectiveFgType))
        # For the log: what was read (0 or empty: not read).
        $checkRead = 'ram_mb={0} commit_mb={1} card_mb={2} hags={3} battery={4} power_saver={5} cold={6}' -f $readings.RamMB, $readings.CommitMB, $cardMB, $readings.Hags, [int]$readings.OnBattery, [int]$readings.PowerSaver, $(if ($null -eq $readings.Cold) { '' } else { [int]$readings.Cold })
    }
    catch { }
}
# The pipeline library's folder (apps\victory\src\warm.rs folder(): the cache folder's 'pipelines'), for the shader check
# before the start. Unknown (no launch-checks.ps1): the check is left to victory.exe (`preload --used --auto`).
$libDir = $null
try {
    if ($checks) {
        $cacheDir = Get-CacheDir $cacheNamed $repo $menu
        if ($cacheDir) { $libDir = Get-PipelinesDir $cacheDir $menu $More }
    }
} catch { }
Set-WindowsReadDefaults $settings ([Environment]::OSVersion.Version.Build)
$ram16LimitMB = if ($checks -and $ram16BelowMB -gt 0) { [int64]$ram16BelowMB } else { [int64]20480 }
$ramMB = if ($readings -and $readings.RamMB -gt 0) { [int64]$readings.RamMB } else { [int64]0 }
if (-not $ramMB -and -not $NoRam16GB) {
    try { $ramMB = [int64]([math]::Floor((Get-CimInstance Win32_ComputerSystem -OperationTimeoutSec 3 -ErrorAction Stop).TotalPhysicalMemory / 1MB)) } catch { }
}
$ramSmall = $ramMB -gt 0 -and $ramMB -lt $ram16LimitMB
$ram16AutoOn = -not $NoRam16GB -and ($Ram16GB -or $ramSmall)
$ram16AutoHow = if ($NoRam16GB) { '(-NoRam16GB)' } elseif ($Ram16GB) { '(asked with -Ram16GB)' } else { '(-NoRam16GB turns it off)' }
if ($ram16AutoOn) {
    foreach ($k in $ram16Auto.Keys) { $settings[$k] = $ram16Auto[$k] }
    Write-Host "Automatic 16 GB RAM savings are on $ram16AutoHow."
    if ($reportDetails) { $launchReasons += "Auto 16 GB RAM savings on $ram16AutoHow." }
}
# A scale named in the window beats the mode's as well (not one an earlier start left there).
$scaleHere = "$env:XIAOHU_UPSCALER_SCALE".Trim()
if ("$($ownNames['XIAOHU_UPSCALER_SCALE'])" -eq $scaleHere -or -not ((Resolve-RenderScaleValue $scaleHere) -or $scaleHere -match '^(?:native|dlaa|quality|balanced|performance|ultra[ _-]?(?:quality|performance))$')) {
    $null = Set-RenderScaleSetting $settings $RenderScale $menu $explicitDlssOff
}
Join-Settings $settings $menu $More
Resolve-UpscalerSettings $settings $More ([bool]$pcFsr) $Dlss "$env:XIAOHU_UPSCALER"
Set-IntelXessDefault $settings ([bool]$hasIntelXess) $dlssAsked "$env:XIAOHU_UPSCALER"
$xessNote = Get-XessMissingNote $settings "$env:XIAOHU_UPSCALER" @($settings['XIAOHU_XESS_PATH'], $settings['VICTORY_XESS_PATH'],
    $env:XIAOHU_XESS_PATH, $env:VICTORY_XESS_PATH, $env:XIAOHU_XESS_DIR, $env:VICTORY_XESS_DIR,
    $repo, (Join-Path $repo 'xess'), (Join-Path $repo 'target\release')) $(if ($pcFsr) { 'AMD FSR' } else { 'DLSS or AMD FSR' })
if ($xessNote) {
    Write-Host $xessNote
    $launchReasons += $xessNote
}
Resolve-ReflexSettings $settings $menu $More
Clear-ShadowedXiaohuSettings $settings $menu $More ([bool]$FixedStep) $fpsWanted
# A line of the F1 menu's (VICTORY_PC_FSR=1 for FSR) does not bring back the upscaler turned off by hand: 0, as the game reads the file too.
if ($upscalerOff) { foreach ($k in 'VICTORY_DLSS', 'VICTORY_PC_FSR') { if ($settings[$k]) { $settings[$k] = '0' } } }
# Self-heal stale VICTORY_UPSCALER=off / XIAOHU_UPSCALER=off left in victory-settings.txt when DLSS/PC FSR
# is active or on Series S (where unhooked Xbox FSR returns E_NOTIMPL -> black screen).
if ($settings.VICTORY_UPSCALER -eq 'off' -and -not ($More -and $More.ContainsKey('VICTORY_UPSCALER')) -and ($settings.VICTORY_DLSS -eq '1' -or $settings.VICTORY_PC_FSR -eq '1' -or $SeriesS)) {
    $settings.Remove('VICTORY_UPSCALER')
}
if ($settings.XIAOHU_UPSCALER -eq 'off' -and -not ($More -and $More.ContainsKey('XIAOHU_UPSCALER')) -and ($settings.VICTORY_DLSS -eq '1' -or $settings.VICTORY_PC_FSR -eq '1' -or $SeriesS)) {
    $settings.Remove('XIAOHU_UPSCALER')
}
Set-HwRtDefaults $settings $menu $More
# Mouse and keyboard (F1 > MOUSE AND KEYBOARD):
# - VICTORY_MNK=1: wire VICTORY_MNK_BINDINGS & XIAOHU_CONTROLS_INI to bindings.ini (seeded if absent)
# - VICTORY_MNK=foxhound | mapper: use FoxHound controls.txt backend; NEVER leak bindings.ini
# - VICTORY_MNK=0 | off: off / controller-only; NEVER leak bindings.ini (unset = 1 since 3.1.12)
# The program's folder: with the key bindings here, and below with the game's data and caches.
$localAppData = if ($env:LOCALAPPDATA) { $env:LOCALAPPDATA } else { [Environment]::GetFolderPath('LocalApplicationData') }
if ($checks -and (Get-Command Get-FolderTrouble -ErrorAction SilentlyContinue)) {
    $trouble = Get-FolderTrouble $settings $repo
    if ($trouble) { Write-Host $trouble; exit 1 }
    $note = (Resolve-AppHome $settings $repo).Note
    if ($note -and -not (Get-NamedLine 'DATA_DIR' $settings)) { Write-Host $note }
}
$victoryHome = if ($checks -and (Get-Command Resolve-AppHome -ErrorAction SilentlyContinue)) { (Resolve-AppHome $settings $repo).Path }
    elseif ($settings['VICTORY_HOME']) { $settings['VICTORY_HOME'] } elseif ($env:VICTORY_HOME) { $env:VICTORY_HOME } elseif ($localAppData) { Join-Path $localAppData 'victory' } else { '' }
$mnkFile = Join-Path $victoryHome 'bindings.ini'
$mnkAt = if ($checks -and (Get-Command ConvertTo-LongPath -ErrorAction SilentlyContinue)) { ConvertTo-LongPath $mnkFile 30 } else { $mnkFile }
$mnkMode = if ($null -ne $settings['VICTORY_MNK']) {
    "$($settings['VICTORY_MNK'])".Trim().ToLowerInvariant()
} elseif ($env:VICTORY_MNK) {
    "$env:VICTORY_MNK".Trim().ToLowerInvariant()
} else {
    # default ON since 3.1.12 (owner, 10 Dec 2026): unset means mouse & keyboard with bindings.ini; the game is told
    # it was the default (XIAOHU_MNK_DEFAULTED=1) so its button prompts follow the connected pad.
    $env:XIAOHU_MNK_DEFAULTED = '1'
    '1'
}
if ($mnkMode -in @('on', 'true', 'auto')) { $mnkMode = '1' }
$mnkPreset = if ($null -ne $settings['XIAOHU_MNK_PRESET'] -and "$($settings['XIAOHU_MNK_PRESET'])".Trim()) {
    "$($settings['XIAOHU_MNK_PRESET'])".Trim().ToLowerInvariant()
} elseif ($env:XIAOHU_MNK_PRESET -and $env:XIAOHU_MNK_PRESET.Trim()) {
    $env:XIAOHU_MNK_PRESET.Trim().ToLowerInvariant()
} else {
    ''
}
if ($mnkMode -eq '1') {
    if (-not $settings['VICTORY_MNK_BINDINGS']) {
        if (-not (Test-Path -LiteralPath $mnkAt -PathType Leaf)) {
            try {
                $null = [IO.Directory]::CreateDirectory($mnkAt.Substring(0, $mnkAt.LastIndexOf('\')))
                $repoBindings = Join-Path $repo 'bindings.ini'
                if (Test-Path -LiteralPath $repoBindings -PathType Leaf) {
                    Copy-Item -LiteralPath $repoBindings -Destination $mnkAt -Force
                } else {
                    $defaultBindings = @(
                        '# Edit while the game is closed, or save for your next launch.',
                        '# Multiple keys for one button are separated by commas. Mouse1 = left, Mouse2 = right.',
                        '# A-Z, 0-9, named keys below, or Windows virtual key codes such as 0xA2.',
                        '# Sensitivity is stick deflection per cursor pixel over an 8 ms polling interval.',
                        'Sensitivity = 0.135',
                        'MoveUp = W',
                        'MoveDown = S',
                        'MoveLeft = A',
                        'MoveRight = D',
                        'RT = Mouse1',
                        'LT = Mouse2',
                        'A = Shift, Enter',
                        'B = R, Backspace',
                        'X = Space',
                        'Y = F',
                        'LB = Tab',
                        'RB = Q',
                        'LS = Ctrl',
                        'RS = Mouse3',
                        'Menu = Esc',
                        'View = V',
                        'DpadUp = Up',
                        'DpadDown = Down',
                        'DpadLeft = Left',
                        'DpadRight = Right'
                    ) -join "`r`n"
                    $mnkTmp = "$mnkAt.$PID.tmp"
                    try {
                        $mnkBytes = (New-Object Text.UTF8Encoding($false)).GetBytes($defaultBindings + "`r`n")
                        $mnkFs = New-Object IO.FileStream($mnkTmp, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
                        try { $mnkFs.Write($mnkBytes, 0, $mnkBytes.Length); $mnkFs.Flush($true) } finally { $mnkFs.Dispose() }
                        [IO.File]::Move($mnkTmp, $mnkAt)
                    } finally {
                        if (Test-Path -LiteralPath $mnkTmp -PathType Leaf) { Remove-Item -LiteralPath $mnkTmp -Force -ErrorAction SilentlyContinue }
                    }
                }
            } catch { }
        }
        if (Test-Path -LiteralPath $mnkAt -PathType Leaf) {
            if ($mnkPreset) {
                Write-Host "mouse/keyboard on (preset=$mnkPreset): keys and sensitivity in $mnkFile"
            } else {
                Write-Host "mouse/keyboard on: keys and sensitivity in $mnkFile"
            }
            $settings['VICTORY_MNK_BINDINGS'] = $mnkFile
        }
    }
    if (-not $settings['XIAOHU_CONTROLS'] -and -not $env:XIAOHU_CONTROLS) { $settings['XIAOHU_CONTROLS'] = 'mnk' }
    if (-not $settings['XIAOHU_CONTROLS_INI'] -and -not $env:XIAOHU_CONTROLS_INI -and $settings['VICTORY_MNK_BINDINGS']) {
        $settings['XIAOHU_CONTROLS_INI'] = $settings['VICTORY_MNK_BINDINGS']
    }
} elseif ($mnkMode -eq 'foxhound' -or $mnkMode -eq 'mapper') {
    $settings.Remove('VICTORY_MNK_BINDINGS')
    $settings.Remove('XIAOHU_CONTROLS_INI')
    if (-not $settings['XIAOHU_CONTROLS'] -and -not $env:XIAOHU_CONTROLS) { $settings['XIAOHU_CONTROLS'] = $mnkMode }
    $controlsFile = if ($settings['VICTORY_CONTROLS_FILE']) {
        $settings['VICTORY_CONTROLS_FILE']
    } elseif ($env:VICTORY_CONTROLS_FILE) {
        $env:VICTORY_CONTROLS_FILE
    } else {
        Join-Path $victoryHome 'controls.txt'
    }
    if ($mnkMode -eq 'mapper') {
        Write-Host "mouse/keyboard (mapper -> FoxHound): live controls in $controlsFile"
    } else {
        Write-Host "mouse/keyboard (FoxHound): live controls in $controlsFile"
    }
} else {
    $settings.Remove('VICTORY_MNK_BINDINGS')
    $settings.Remove('XIAOHU_CONTROLS_INI')
    if ($mnkMode -in '0', 'off', 'false', 'pad', 'controller') {
        if (-not $settings['XIAOHU_CONTROLS'] -and -not $env:XIAOHU_CONTROLS) { $settings['XIAOHU_CONTROLS'] = 'pad' }
    }
}
# An explicit DLSS or FSR 3 choice must not be hijacked by a stale VICTORY_VFG_X left in victory-settings.txt
# (an explicit -More @{ VICTORY_VFG_X = '...' } override still wins).
$fgKindChosen = $effectiveFgType -in 'dlss', 'fsr' -or ($amdFsr4 -and $FgType -in 'dlss', 'fsr')
if ($fgKindChosen -and -not ($More -and $More.ContainsKey('VICTORY_VFG_X'))) {
    $settings.Remove('VICTORY_VFG_X')
}
# MFG Unlocker external DLL (opt-in, RTX 20/30 only): RTX 40/50 use the built-in unlocker without downloading an external DLL.
$isAdaOrBlackwell = $gpuName -match '(?i)RTX\s*[45]0\d\d|\bAda\b|\bBlackwell\b|\bL40'
if (($settings.VICTORY_MFG_UNLOCKER -eq '1' -or $settings.XIAOHU_MFG_UNLOCKER -eq '1') -and $settings.VICTORY_DLSS -eq '1' -and -not $settings.VICTORY_MFG_UNLOCKER_DLL -and -not $isAdaOrBlackwell) {
    $mfgDir = Join-Path $victoryHome 'mfg-unlocker'
    $mfgDll = Join-Path $mfgDir 'MFGUnlocker.dll'
    if (-not (Test-Path -LiteralPath $mfgDll -PathType Leaf)) {
        $mfgScript = Join-Path $PSScriptRoot 'get-mfg-unlocker.ps1'
        if (Test-Path -LiteralPath $mfgScript -PathType Leaf) {
            Write-Host 'MFG UNLOCKER is on and not on this PC yet: downloading it.'
            try { & $mfgScript -To $mfgDir }
            catch { Write-Host "MFG Unlocker did not arrive ($($_.Exception.Message)): running without it." }
        }
    }
    if (Test-Path -LiteralPath $mfgDll -PathType Leaf) {
        $settings.VICTORY_MFG_UNLOCKER_DLL = $mfgDll
    }
}
# AMD breakable-glass alpha prepass fix (Darner `8796899`, GPL-3.0-or-later):
# leave out pixel shader cad3ecfdcdcf2a7d on AMD cards unless XIAOHU_AMD_GLASS_PREPASS=1 or VICTORY_AMD_GLASS_PREPASS=1 keeps it.
# (The function is in launch-checks.ps1, which also names the card: without that file $amdCard is false.)
if ($amdCard) { Merge-AmdGlassLeaveOut $settings $true "$env:XIAOHU_LEAVE_OUT" "$env:XIAOHU_AMD_GLASS_PREPASS" "$env:VICTORY_AMD_GLASS_PREPASS" }
foreach ($line in $checkLines) { Write-Host $line }
if ($noDlss -and -not $pcFsr) {
    foreach ($key in 'VICTORY_DLSS', 'VICTORY_FRAMEGEN', 'VICTORY_FSR_FRAMEGEN', 'VICTORY_NATIVE_1440P') {
        $settings.Remove($key)
    }
    if (-not ($More -and $More.ContainsKey('XIAOHU_FRAMEGEN'))) { $settings.Remove('XIAOHU_FRAMEGEN') }
}
if ($pcFsr) {
    $settings.Remove('VICTORY_DLSS')
    if (-not $fgTimes.ByMvfg) { $settings.Remove('VICTORY_FRAMEGEN') }
    if (-not ($More -and $More.ContainsKey('XIAOHU_FRAMEGEN'))) { $settings.Remove('XIAOHU_FRAMEGEN') }
    if (-not ($More -and $More.ContainsKey('VICTORY_VFG_X'))) {
        $settings.Remove('VICTORY_VFG_X')
    }
    if ($gtx16Fsr) { $settings.Remove('VICTORY_NATIVE_1440P') }
}
if ($isMvfg -and $settings.VICTORY_DLSS -ne '1') {
    if (-not $SeriesS) { Write-Host 'MVFG without DLSS uses the Series S profile with FSR upscaling.' }
    $SeriesS = $true
    $settings.Remove('VICTORY_NATIVE_1440P')
    if (-not $settings['XIAOHU_UPSCALER'] -and -not $env:XIAOHU_UPSCALER -and -not $hasIntelXess) {
        $settings['XIAOHU_UPSCALER'] = 'fsr'
    }
}
$console = if ($SeriesS) { 'series-s' } else { 'series-x' }
# For the menu: what it shows as the current choices, where it saves, and how it starts the game again
# (VICTORY_MENU_ARGS below, once the game's path is whole).
$settings.VICTORY_MENU_CONSOLE = $console
$settings.VICTORY_MENU_RES = $Res
$sizeNames = 'XIAOHU_NATIVE_OUTPUT', 'VICTORY_NATIVE_OUTPUT', 'XIAOHU_NATIVE_SIZE', 'VICTORY_NATIVE_SIZE', 'XIAOHU_RESOLUTION', 'VICTORY_RESOLUTION'
# The name that beats the mode's two in the game (config.rs).
if ($resByHand -and -not @($sizeNames | Where-Object { "$($settings[$_])".Trim() })) { $settings.VICTORY_RESOLUTION = $sizeChosen.Size }
# What the player set in the window, for a restart by F1. (A size named there is handed on as VICTORY_RESOLUTION.)
$byWindow = @(@($fromWindow.Keys) + $(if ($sizeChosen.At -in $sizeNames) { $sizeChosen.At, 'VICTORY_RESOLUTION' }) | Where-Object { $_ } | Sort-Object -Unique)
if ($byWindow.Count) { $settings.VICTORY_WINDOW_NAMES = $byWindow -join ' ' }
$global:XiaohuOwnSize = @{}
if ($sizeChosen.At -notin $sizeNames) { foreach ($n in $sizeNames) { if ($settings[$n]) { $global:XiaohuOwnSize[$n] = "$($settings[$n])".Trim() } } }
$settings.VICTORY_MENU_DLSS = if ($settings.VICTORY_DLSS -eq '1') { $Dlss } elseif ($settings.VICTORY_PC_FSR -eq '1') { if ($Dlss -eq 'off') { $fsrWhenOff } else { $Dlss } } elseif ($gtx16Fsr) { $dlssAsked } else { 'off' }
$settings.VICTORY_MENU_FRAMEGEN = if ($isMvfg) {
    if ($FrameGen) { [string]$timesWanted } else { '0' }
} elseif ($settings.VICTORY_FRAMEGEN -eq '1' -or $settings.VICTORY_FSR_FRAMEGEN -in '1', '4') {
    [string]$settings.VICTORY_FRAMEGEN_X
} else {
    '0'
}
$settings.VICTORY_MENU_FG_TYPE = if ($isMvfg) { 'mvfg' } elseif ($fgTimes.ByMvfg) { 'auto' } elseif ($pcFsr) { 'fsr4' } else { $FgType }
if ($fpsWanted -gt 0) { $settings.VICTORY_MENU_FPS = [string]$fpsWanted }
$settings.VICTORY_MENU_FILE = $menuFile
$settings.VICTORY_MENU_PLAY = $MyInvocation.MyCommand.Path

# Before anything starts the exe (the preload too): a processor without AVX2 is told why, instead of a crash.
& (Join-Path $PSScriptRoot 'cpu-check.ps1'); if ($LASTEXITCODE -eq 3) { exit 3 }
$victory = if ($checks -and (Get-Command Resolve-XiaohuExe -ErrorAction SilentlyContinue)) { Resolve-XiaohuExe $repo $Build } else { '' }
if (-not $victory) {
    $candV = Join-Path $repo "target\$Build\victory.exe"
    $candL = Join-Path $repo "target\$Build\victory.exe"
    $victory = if (Test-Path -LiteralPath $candV -PathType Leaf) { $candV } elseif (Test-Path -LiteralPath $candL -PathType Leaf) { $candL } else { '' }
}
$xiaohuVer = if ($checks -and (Get-Command Get-XiaohuVersion -ErrorAction SilentlyContinue)) { Get-XiaohuVersion $repo } else { '' }
$xiaohuBrand = if ($xiaohuVer) { "Xiaohu v$xiaohuVer" } else { 'Xiaohu' }
if (@(Get-ChildItem -LiteralPath (Join-Path $repo '.xiaohu-update') -Filter 'added.txt' -Recurse -Depth 1 -File -Force -ErrorAction SilentlyContinue).Count) {
    Write-Host 'The last update was broken off, so files of two versions lie here. Start Xiaohu-Launcher.cmd once: it puts them right.'
}
if (-not $victory -or -not (Test-Path -LiteralPath $victory -PathType Leaf)) {
    # A release brings victory.exe along. Gone from there, it was not left to be built: say what happens to players.
    if (Test-Path -LiteralPath (Join-Path $repo 'RELEASE\MANIFEST.txt') -PathType Leaf) {
        Write-Host "The game program is missing: $(Join-Path $repo 'target\release\victory.exe')"
        Write-Host 'Most often a virus scanner has put it away. Look in its list of quarantined files, restore the file and allow this folder.'
        Write-Host 'Or the zip was not unpacked whole: unpack it again (right-click it, Extract All), then start again.'
        exit 1
    }
    # Not built yet: build here once (prefers crate `victory` if present, else Xiaohu's `xiaohu`).
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { Write-Host "No target\$Build\victory.exe, and no cargo to build it with: install Rust (README), then start this again."; exit 1 }
    $pkg = if (Test-Path -LiteralPath (Join-Path $repo 'apps\victory') -PathType Container) { 'victory' } else { 'xiaohu' }
    Write-Host "Building $xiaohuBrand ($pkg, a few minutes the first time) ..."
    Push-Location -LiteralPath $repo
    try {
        if ($Build -eq 'diag') { cargo build --locked --profile diag -p $pkg --features diagnostics }
        else { cargo build --release --locked -p $pkg }
    } finally { Pop-Location }
    $victory = if ($checks -and (Get-Command Resolve-XiaohuExe -ErrorAction SilentlyContinue)) { Resolve-XiaohuExe $repo $Build } else { Join-Path $repo "target\$Build\$pkg.exe" }
    if (-not $victory -or -not (Test-Path -LiteralPath $victory -PathType Leaf)) { Write-Host "The build did not make target\$Build\victory.exe."; exit 1 }
}
if (-not (Test-Path -LiteralPath $Exe)) { Write-Host "No $Exe."; exit 1 }
$noRuntime = if ($checks -and (Get-Command Get-MissingRuntimeLine -ErrorAction SilentlyContinue)) { Get-MissingRuntimeLine (Split-Path -Parent $victory) } else { '' }
if ($noRuntime) { Write-Host $noRuntime; exit 1 }
$oldRuntime = if ($checks -and -not $noDlss -and (Get-Command Get-OldRuntimeLine -ErrorAction SilentlyContinue)) { Get-OldRuntimeLine (Split-Path -Parent $victory) } else { '' }
if ($oldRuntime) { Write-Host $oldRuntime }
# A program of the game that was cut off while it was copied: said here, not by a parser's words. A shader build does not
# read that file and goes on.
if (-not $PreloadOnly -and $checks -and [IO.Path]::GetFileName($Exe) -ieq 'game_scarlett_master.exe' -and (Get-Command Get-GameFileNote -ErrorAction SilentlyContinue)) {
    $gameNote = Get-GameFileNote ([IO.Path]::GetDirectoryName((Resolve-Path -LiteralPath $Exe).ProviderPath))
    if ($gameNote.Stop) { Write-Host $gameNote.Text; exit 1 }
}
# After victory.exe ended with a code that has a plain reason: what to do about it.
function Write-ExitCodeAdvice([int]$Code) {
    if (-not $checks -or -not (Get-Command Get-ExitCodeAdvice -ErrorAction SilentlyContinue)) { return }
    # Its words from the start of this run's log, for the two codes they matter to. Our own lines begin with #.
    $words = @(if ($Code -in 78, -1073741795 -and $log) {
            Get-Content -LiteralPath $log -TotalCount 2000 -Encoding UTF8 -ErrorAction SilentlyContinue | ForEach-Object { $_ -replace '^# preload: ', '' } | Where-Object { $_ -notmatch '^#' }
        })
    $advice = Get-ExitCodeAdvice $Code (Split-Path -Parent $victory) $words
    if ($advice) { Write-Host $advice }
}
# VICTORY_PRELOAD_AUTO=1: whether the shaders need rebuilding before this start, read from the stamps beside the
# library alone (no card open here).
function Get-ShaderPreloadNeed([string]$LibDir, [string]$Victory) {
    if (-not $LibDir) { return 'run: the cache folder was not found here' }
    $created = Join-Path $LibDir 'created-pipelines.bin'
    $known = Join-Path $LibDir 'known-pipelines.bin'
    if (-not (Test-Path -LiteralPath $created) -and -not (Test-Path -LiteralPath $known)) { return 'none: no earlier run on this PC yet (the first load makes them)' }
    $read = {
        param($file)
        $path = Join-Path $LibDir $file
        if (-not (Test-Path -LiteralPath $path)) { return $null }
        $s = @{ fingerprint = ''; exe = '' }
        foreach ($line in Get-Content -LiteralPath $path -ErrorAction SilentlyContinue) {
            if ($line -match '^(fingerprint|exe)=(.*)$') { $s[$Matches[1]] = $Matches[2].Trim() }
        }
        if ($s.fingerprint) { $s } else { $null }
    }
    $prepared = & $read 'preload-prepared.txt'
    $opened = & $read 'preload-opened.txt'
    $fi = Get-Item -LiteralPath $Victory
    $exe = '{0} {1} {2}' -f $fi.FullName.ToLowerInvariant(), $fi.Length, ([DateTimeOffset]$fi.LastWriteTimeUtc).ToUnixTimeSeconds()
    if (-not $prepared) { return 'run: no finished shader rebuild is recorded for this cache' }
    if ($prepared.exe -ne $exe) { return 'run: a different engine binary from the last rebuild (an update, or another build was played)' }
    if ($opened -and $opened.exe -eq $exe -and $opened.fingerprint -ne $prepared.fingerprint) {
        return 'run: the last run''s shaders differed (a setting or the graphics driver changed)'
    }
    return 'skip: ready for this build, card and driver'
}
function Initialize-D3D12Runtime([int]$WindowsBuild, [string]$ExeDir, [string]$RepoRoot) {
    $null = $WindowsBuild
    try {
        $dir = Join-Path $ExeDir 'D3D12'
        $dll = Join-Path $dir 'D3D12Core.dll'
        if (Test-Path -LiteralPath $dll -PathType Leaf) { return }
        # Auto-wire D3D12\ from repository root or bin\D3D12\ beside the engine binary if already downloaded.
        foreach ($srcDir in @((Join-Path $RepoRoot 'D3D12'), (Join-Path $RepoRoot 'bin\D3D12'), (Join-Path $RepoRoot 'target\release\D3D12'))) {
            $srcDll = Join-Path $srcDir 'D3D12Core.dll'
            if ($srcDir -ne $dir -and (Test-Path -LiteralPath $srcDll -PathType Leaf)) {
                New-Item -ItemType Directory -Force $dir | Out-Null
                Copy-Item -LiteralPath $srcDll -Destination $dll -Force
                $srcLayers = Join-Path $srcDir 'd3d12SDKLayers.dll'
                if (Test-Path -LiteralPath $srcLayers -PathType Leaf) {
                    Copy-Item -LiteralPath $srcLayers -Destination (Join-Path $dir 'd3d12SDKLayers.dll') -Force
                }
                Write-Host "Wired D3D12 Agility SDK into $dir from $srcDir"
                return
            }
        }
        $d3dBrand = if (Get-Command Get-XiaohuBrand -ErrorAction SilentlyContinue) { Get-XiaohuBrand $RepoRoot } else { 'Xiaohu' }
        Write-Host "$d3dBrand needs Microsoft's Direct3D 12 Agility SDK (1.620.2 / SDK 620). Fetching it once from Microsoft's NuGet (about 25 MB)."
        & (Join-Path $PSScriptRoot 'get-d3d12.ps1') -To $dir
        if (-not (Test-Path -LiteralPath $dll -PathType Leaf)) { throw 'D3D12Core.dll is missing.' }
    } catch {
        Write-Host "Continuing without the newer Direct3D 12 runtime: $_"
        Write-Host "To get it manually, run Get-D3D12.cmd -To ""$dir""."
    }
}
if (-not $NoD3D12) {
    Initialize-D3D12Runtime ([Environment]::OSVersion.Version.Build) (Split-Path -Parent $victory) $repo
}
# Auto-raise NVIDIA's default 512 MiB driver shader heap once before launching (prevents 0x887A0005 crashes): to 2048 MiB, to
# 1024 on cards of 6 GB and less (Get-RecommendedNvidiaShaderHeapMB). One that is larger already is left as it is.
# Skipped on non-NVIDIA GPUs, when already >= 1024 MiB, on -PreloadOnly, on F1 restarts, or if VICTORY_NO_NV_HEAP_AUTO=1.
if (-not $PreloadOnly -and -not $menuRestart -and $checks `
    -and $settings['VICTORY_NO_NV_HEAP_AUTO'] -ne '1' -and $env:VICTORY_NO_NV_HEAP_AUTO -ne '1' `
    -and (Get-Command Get-NvidiaShaderHeapStatus -ErrorAction SilentlyContinue)) {
    try {
        $nvStamp = if ($launchFast) { Get-NvidiaHeapStamp $victory $repo $realMB } else { '' }
        $nvHeap = if ($nvStamp -and (Test-LaunchReady 'nv-heap' $nvStamp)) { $null } else { Get-NvidiaShaderHeapStatus -VictoryExe $victory -GpuName $gpuName -CardMB $realMB }
        if ($nvStamp -and $nvHeap -and $nvHeap.Checked -and $nvHeap.IsNvidia -and -not $nvHeap.NeedsFix) { Save-LaunchReady 'nv-heap' $nvStamp }
        if ($nvHeap -and $nvHeap.NeedsFix) {
            if ($nvHeap.CanAutoFix) {
                $nvFixScript = Join-Path $PSScriptRoot 'fix-nvidia-shader-heap.ps1'
                if (Test-Path -LiteralPath $nvFixScript -PathType Leaf) {
                    Write-Host "NVIDIA shader heap is at default 512 MiB (can cause 0x887A0005 crashes). Requesting one-time UAC approval to raise it to $($nvHeap.TargetMB) MiB..."
                    & $nvFixScript -MB $nvHeap.TargetMB -Exe $victory -NoPause
                    if ($LASTEXITCODE -ne 0) {
                        Write-Host 'Continuing without raising NVIDIA shader heap (you can run Fix-NVIDIA-ShaderHeap.cmd anytime).'
                    }
                }
            } elseif ($nvHeap.Detail) {
                Write-Host $nvHeap.Detail
            }
        }
    } catch { }
}
# Absolute before the folder changes below: the title is started from the repository's folder, where a
# relative path would not be found (the check above looks from the folder the launcher was started in).
$Exe = (Resolve-Path -LiteralPath $Exe).ProviderPath
$exeParentDir = [IO.Path]::GetDirectoryName($Exe)
# Whole, as the restart starts from the repository's folder too.
$given.Exe = $Exe
$settings.VICTORY_MENU_ARGS = Format-RestartArgs $given $More

# Auto-wire Xiaohu (XIAOHU_*) paths & SDKs while preserving full VICTORY_* and %LOCALAPPDATA%\victory compatibility.
if (-not $settings['XIAOHU_GAME_DIR'] -and -not $env:XIAOHU_GAME_DIR) { $settings['XIAOHU_GAME_DIR'] = $exeParentDir }
if (-not $settings['XIAOHU_DATA_DIR'] -and -not $env:XIAOHU_DATA_DIR) {
    if ($settings['VICTORY_DATA_DIR']) { $settings['XIAOHU_DATA_DIR'] = $settings['VICTORY_DATA_DIR'] }
    elseif ($env:VICTORY_DATA_DIR) { $settings['XIAOHU_DATA_DIR'] = $env:VICTORY_DATA_DIR }
    elseif ($victoryHome) { $settings['XIAOHU_DATA_DIR'] = Join-Path $victoryHome 'data' }
}
if (-not $settings['XIAOHU_CACHE_DIR'] -and -not $env:XIAOHU_CACHE_DIR) {
    if ($settings['VICTORY_CACHE_DIR']) { $settings['XIAOHU_CACHE_DIR'] = $settings['VICTORY_CACHE_DIR'] }
    elseif ($env:VICTORY_CACHE_DIR) { $settings['XIAOHU_CACHE_DIR'] = $env:VICTORY_CACHE_DIR }
    elseif ($victoryHome) {
        $settings['XIAOHU_CACHE_DIR'] = Join-Path $victoryHome 'cache'
        if ($checks) {
            $besideGame = Get-GameVolumeCache $settings['XIAOHU_CACHE_DIR'] $repo $menu
            $settings['XIAOHU_CACHE_DIR'] = $besideGame.Path
            if ($besideGame.Note) { Write-Host $besideGame.Note }
        }
    }
}
if (-not $settings['XIAOHU_DLSS_PATH'] -and -not $env:XIAOHU_DLSS_PATH) {
    $dlssWire = if ($settings['VICTORY_STREAMLINE_DIR']) { $settings['VICTORY_STREAMLINE_DIR'] }
        elseif ($checks -and (Get-Command Get-DlssDir -ErrorAction SilentlyContinue)) { Get-DlssDir $repo }
        else { Join-Path $repo 'nvidia-sdk\Streamline\bin\x64' }
    if ($dlssWire -and (Test-Path -LiteralPath $dlssWire -PathType Container)) {
        $hasDlssWire = if ($checks -and (Get-Command Test-DlssFiles -ErrorAction SilentlyContinue)) { Test-DlssFiles $dlssWire } else { (Test-Path -LiteralPath (Join-Path $dlssWire 'nvngx_dlss.dll')) -or (Test-Path -LiteralPath (Join-Path $dlssWire 'sl.interposer.dll')) }
        if ($hasDlssWire) { $settings['XIAOHU_DLSS_PATH'] = (Resolve-Path -LiteralPath $dlssWire).ProviderPath }
    }
}
if (-not $settings['XIAOHU_FSR_PATH'] -and -not $env:XIAOHU_FSR_PATH) {
    $needFsrUp = $pcFsr -or ($SeriesS -and $Dlss -eq 'off')
    $fsrWire = if ($settings['VICTORY_FIDELITYFX_DIR']) { $settings['VICTORY_FIDELITYFX_DIR'] }
        elseif ($checks -and (Get-Command Get-FsrDir -ErrorAction SilentlyContinue)) { Get-FsrDir $repo -IncludeUpscaler:$needFsrUp }
        else { Join-Path $repo 'amd-sdk\FidelityFX\bin' }
    if ($fsrWire -and (Test-Path -LiteralPath (Join-Path $fsrWire 'amd_fidelityfx_loader_dx12.dll') -PathType Leaf)) {
        $settings['XIAOHU_FSR_PATH'] = (Resolve-Path -LiteralPath $fsrWire).ProviderPath
    }
}
if (-not $settings['XIAOHU_UPSCALER'] -and -not $env:XIAOHU_UPSCALER -and $Dlss -eq 'off' -and -not $pcFsr) {
    if ($SeriesS -or $intelCard) {
        # Series S (including Intel Series S) must keep amd_fidelityfx_loader_xbox.dll hooked
        # via XeSS (on Intel when libxess.dll is present) or FSR; forcing XIAOHU_UPSCALER=off
        # skips the hook and guarantees a black screen. Clear any conflicting VICTORY_UPSCALER
        # (e.g. stale VICTORY_UPSCALER=dlss paired with VICTORY_MENU_DLSS=off).
        if (-not $hasIntelXess) {
            $settings['XIAOHU_UPSCALER'] = 'fsr'
            if ($settings.Contains('VICTORY_UPSCALER') -and $settings['VICTORY_UPSCALER'] -ne 'fsr') {
                $settings.Remove('VICTORY_UPSCALER')
            }
        } elseif ($settings.Contains('VICTORY_UPSCALER') -and $settings['VICTORY_UPSCALER'] -in 'off', 'dlss') {
            $settings.Remove('VICTORY_UPSCALER')
        }
    } else {
        $settings['XIAOHU_UPSCALER'] = 'off'
    }
}
Set-UpscalerFloor $settings $More ([bool]$SeriesS) ([bool]$noDlss) $(if ($hasIntelXess) { 'xess' } else { 'fsr' }) "$env:XIAOHU_UPSCALER"
if ($settings['VICTORY_MFG_UNLOCKER'] -eq '1' -and -not $settings['XIAOHU_MFG_UNLOCKER'] -and -not $env:XIAOHU_MFG_UNLOCKER) {
    $settings['XIAOHU_MFG_UNLOCKER'] = '1'
}
if ($settings['VICTORY_MFG_UNLOCKER_DLL'] -and -not $settings['XIAOHU_MFG_UNLOCKER_DLL'] -and -not $env:XIAOHU_MFG_UNLOCKER_DLL) {
    $settings['XIAOHU_MFG_UNLOCKER_DLL'] = $settings['VICTORY_MFG_UNLOCKER_DLL']
}
if ($settings['VICTORY_AMD_GLASS_PREPASS'] -eq '1' -and -not $settings['XIAOHU_AMD_GLASS_PREPASS'] -and -not $env:XIAOHU_AMD_GLASS_PREPASS) {
    $settings['XIAOHU_AMD_GLASS_PREPASS'] = '1'
}
if ($settings['VICTORY_HDR'] -eq '1' -and -not $settings['XIAOHU_HDR'] -and -not $env:XIAOHU_HDR) {
    $settings['XIAOHU_HDR'] = '1'
}
if ($settings['VICTORY_TRAINER'] -eq '1' -and -not $settings['XIAOHU_TRAINER'] -and -not $env:XIAOHU_TRAINER) {
    $settings['XIAOHU_TRAINER'] = '1'
}
Set-WorkerSettings $settings $menu $More (-not $ArchivePrepare -and ($ram16On -or $ram16AutoOn -or $logicalThreads -le 12))
if ($ArchivePrepare) {
    # Optional ahead-of-time shader preparation: compile the ~8.6k common + first-use set from shaders.rpf
    # without starting the game; never alter victory-settings.txt or default launches.
    $settings['XIAOHU_ARCHIVE_PRECOMPILE'] = '1'
    $settings['XIAOHU_FIRST_USE_MANIFEST'] = '1'
    $settings['VICTORY_PRELOAD_USED'] = '1'
    $settings['XIAOHU_PRELOAD_USED'] = '1'
}
if (($ram16On -or $ram16AutoOn) -and -not $settings['XIAOHU_DSTORAGE_STAGING_MB'] -and -not $settings['VICTORY_DSTORAGE_STAGING_MB'] -and -not $env:XIAOHU_DSTORAGE_STAGING_MB) {
    $settings['XIAOHU_DSTORAGE_STAGING_MB'] = '32'
}
if (($ram16On -or $ram16AutoOn) -and -not $settings['VICTORY_COMPILE_MEMORY'] -and -not $env:VICTORY_COMPILE_MEMORY) {
    $settings['VICTORY_COMPILE_MEMORY'] = '1'
}
if (($ram16On -or $ram16AutoOn -or $card8On) -and -not $settings['XIAOHU_RT_POSITIONS_MB'] -and -not $env:XIAOHU_RT_POSITIONS_MB) {
    $settings['XIAOHU_RT_POSITIONS_MB'] = '256'
}
# Fresh PLAY_16GB (-Ram16) launch (not an F1 restart): keep the RTX 50 automatic hardware RT default off
# when the player has not explicitly chosen Ray Tracing on or off (in victory-settings.txt, env, or -More).
$moreSetsHwRt = $More -and ($More.ContainsKey('VICTORY_HW_RT') -or $More.ContainsKey('XIAOHU_HW_RT'))
$explicitHwRt = $moreSetsHwRt -or
    ($settings['VICTORY_HW_RT'] -and "$($settings['VICTORY_HW_RT'])".Trim() -ne '') -or
    ($settings['XIAOHU_HW_RT'] -and "$($settings['XIAOHU_HW_RT'])".Trim() -ne '') -or
    ($env:VICTORY_HW_RT -and "$env:VICTORY_HW_RT".Trim() -ne '') -or
    ($env:XIAOHU_HW_RT -and "$env:XIAOHU_HW_RT".Trim() -ne '')
if ($ignoreSavedFgForRam16 -and -not $explicitHwRt) {
    if (-not $settings['XIAOHU_HW_RT_DEFAULT'] -and -not $env:XIAOHU_HW_RT_DEFAULT -and -not $settings['VICTORY_HW_RT_DEFAULT'] -and -not $env:VICTORY_HW_RT_DEFAULT) {
        $settings['XIAOHU_HW_RT_DEFAULT'] = '0'
    }
}
if ($settings['VICTORY_HW_RT'] -in '0', '1' -and -not $settings['XIAOHU_HW_RT'] -and -not $env:XIAOHU_HW_RT) {
    $settings['XIAOHU_HW_RT'] = $settings['VICTORY_HW_RT']
}
$rtDefaultOff = "$(if ($checks) { Get-NamedLine 'HW_RT_DEFAULT' $settings $null })" -in '0', 'off', 'false', 'no'
$rtNote = if ($checks -and -not $explicitHwRt -and -not $rtDefaultOff) { Get-RtOnByItselfNote $gpuName $cardMB $card12On } else { '' }
if ($rtNote) {
    Write-Host $rtNote
    if ($reportDetails) { $launchReasons += $rtNote }
}
if ($card12On -and ($settings['XIAOHU_HW_RT'] -eq '1' -or $settings['VICTORY_HW_RT'] -eq '1' -or $env:XIAOHU_HW_RT -eq '1' -or $env:VICTORY_HW_RT -eq '1')) {
    Write-Host '12 GB profile note: Series X + Ray Tracing adds ~470 MB of RT acceleration structures and may exceed a 10-10.8 GB Windows VRAM budget. If you see stutter or VRAM warnings, turn Ray Tracing off or switch to Mode 3 (Series S).'
    $launchReasons += '12 GB profile note: Series X + Ray Tracing may exceed a 10-10.8 GB budget (turn RT off or use Mode 3 if VRAM is tight)'
}

# What this start names itself stays in the window it was started from: no choice of the player's at the next start there.
$global:XiaohuOwnChoices = @{}
if ($checks) {
    foreach ($n in $ChoiceRows.Names) { if ("$($settings[$n])".Trim() -and -not $fromWindow[$n]) { $global:XiaohuOwnChoices[$n] = "$($settings[$n])".Trim() } }
}

# Compute Xiaohu CLI budgets (--stream-budget / --card-budget).
# --stream-budget is opt-in only (XIAOHU_STREAM_BUDGET / VICTORY_STREAM_BUDGET): leaving it unset lets
# the title keep its safe default (3977 MB) streaming category budgets so pause menus and Manual Save
# (strStreamingEngine pool 0x29, upstream #352) never wedge or stall. VRAM headroom is handled natively
# in Rust via poolheap alias sharing, VRAM-scaled WINDOW_MAPPED_MOST, FG_VRAM_HEADROOM_MB=384, and
# bounded mips::Store::trim().
$streamBudgetMB = $null
$cardBudgetMB = $null
$sbParsed = 0
$sbExplicit = if ($settings['XIAOHU_STREAM_BUDGET']) { $settings['XIAOHU_STREAM_BUDGET'] } elseif ($settings['VICTORY_STREAM_BUDGET']) { $settings['VICTORY_STREAM_BUDGET'] } elseif ($env:XIAOHU_STREAM_BUDGET) { $env:XIAOHU_STREAM_BUDGET } else { $env:VICTORY_STREAM_BUDGET }
if ($sbExplicit -and [int]::TryParse("$sbExplicit".Trim(), [ref]$sbParsed) -and $sbParsed -gt 0) {
    $streamBudgetMB = $sbParsed
}

$cbParsed = 0
$cbExplicit = if ($settings['XIAOHU_CARD_BUDGET']) { $settings['XIAOHU_CARD_BUDGET'] } elseif ($settings['VICTORY_CARD_BUDGET']) { $settings['VICTORY_CARD_BUDGET'] } elseif ($env:XIAOHU_CARD_BUDGET) { $env:XIAOHU_CARD_BUDGET } else { $env:VICTORY_CARD_BUDGET }
# DLSS frame generation (RTX 40/50 or MFG Unlocker) and the lighter FSR 3, for Get-SmallCardBudgetMB.
$isHeavyDlssG = $fgOn -and ($settings.VICTORY_FRAMEGEN -eq '1') -and ($effectiveFgType -notin 'fsr', 'fsr4', 'mvfg', 'vfg') -and (
    ($effectiveFgType -eq 'dlss') -or ($settings.VICTORY_MFG_UNLOCKER -eq '1') -or ($settings.XIAOHU_MFG_UNLOCKER -eq '1') -or (-not ($checks -and (Test-NeedsFsrFiles $gpuName $effectiveFgType)))
)
$isFsrFg = $fgOn -and -not $isHeavyDlssG -and ($effectiveFgType -notin 'mvfg', 'vfg')
if ($cbExplicit -and [int]::TryParse("$cbExplicit".Trim(), [ref]$cbParsed) -and $cbParsed -gt 0) {
    $cardBudgetMB = $cbParsed
} elseif ("$cbExplicit".Trim() -in '0', 'off', 'default') {
    # The player's word for Windows' own budget: ours on the command line would win over it.
    $cardBudgetMB = $null
} elseif ($cardMB -gt 0 -and $cardMB -lt 1024) {
    # Intel/AMD UMA iGPU (e.g. 128 MB dedicated): never pass --card-budget 112 (which makes
    # cardmem::target() == 0); omit --card-budget so DXGI's shared UMA budget applies cleanly.
    $cardBudgetMB = $null
} elseif ($card8On) {
    if ($cardMB -ge 1024 -and $cardMB -lt $card8BelowMB) {
        $fgRoom = if ($isHeavyDlssG) { 'dlss' } elseif ($isFsrFg) { 'fsr' } else { '' }
        $cardBudgetMB = [int](Get-SmallCardBudgetMB $cardMB $fgRoom (Test-FgRoomOnce $settings ([bool]($selectedCard -and $selectedCard.IsIntegrated))))
    } else {
        $cardBudgetMB = if ($isHeavyDlssG) { 6656 } else { 7168 }
    }
} elseif ($ram16On -and $cardMB -ge 1024 -and $cardMB -lt $card8BelowMB) {
    $cardBudgetMB = [int][math]::Floor($cardMB * 7 / 8)
}
if ($cardBudgetMB -and -not $cbParsed -and $selectedCard -and $selectedCard.IsIntegrated) {
    Write-Host "Built-in graphics: the game keeps to $cardBudgetMB MB of the $cardMB MB set aside for them. If textures stay blurry and the PC has memory to spare, put XIAOHU_CARD_BUDGET=off in victory-settings.txt."
}

# Under the names themselves, so that a line in victory-settings.txt does not win over them inside the game.
if ($null -ne $fgNamed.Rate -and -not ($More -and $More.ContainsKey('XIAOHU_FRAME_GENERATION'))) {
    $settings.XIAOHU_FRAME_GENERATION = if ($FrameGen) { "${timesWanted}x" } else { 'off' }
}
if ($fgNamed.Kind -and -not ($More -and $More.ContainsKey('XIAOHU_FRAME_GENERATOR'))) {
    $settings.XIAOHU_FRAME_GENERATOR = if ($isMvfg) { 'mvfg' } elseif ($effectiveFgType -in 'fsr', 'fsr4') { 'fsr' } else { 'dlss' }
}
# Switches left over in this window are cleared; path settings and the named card stay.
$paths = 'VICTORY_REPORT_DETAILS', 'VICTORY_RAM16_PROFILE', 'VICTORY_WARM_GRAPHICS_CAP', 'VICTORY_CONFIG', 'VICTORY_HOME', 'VICTORY_LOG', 'VICTORY_ADAPTER', 'VICTORY_GAME_DIR', 'VICTORY_CACHE_DIR', 'VICTORY_PIPELINE_CACHE_DIR', 'VICTORY_DATA_DIR', 'VICTORY_STREAMLINE_DIR', 'VICTORY_FIDELITYFX_DIR', 'VICTORY_VFG_RUNTIME', 'VICTORY_FG_NO_8GB_CAP', 'VICTORY_HW_RT', 'VICTORY_HW_RT_DEFAULT', 'VICTORY_HW_RT_FORCE_RTX50', 'VICTORY_CARD_BUDGET', 'VICTORY_SIMULATE_VRAM_MB'
Get-ChildItem Env:VICTORY_* -ErrorAction SilentlyContinue | Where-Object { $_.Name -notin $paths } | ForEach-Object { Remove-Item "Env:$($_.Name)" }
foreach ($stale in 'XIAOHU_FRAME_GENERATION', 'XIAOHU_FRAME_GENERATOR', 'XIAOHU_FRAMEGEN', 'XIAOHU_FRAMEGEN_X') {
    Remove-Item "Env:$stale" -ErrorAction SilentlyContinue
}
if ($settings.ContainsKey('VICTORY_FRAME_INTERVAL_MS') -and -not $settings.ContainsKey('XIAOHU_FRAME_INTERVAL_MS')) {
    Remove-Item 'Env:XIAOHU_FRAME_INTERVAL_MS' -ErrorAction SilentlyContinue
}
if ($settings.ContainsKey('VICTORY_FRAME_INTERVAL_US') -and -not $settings.ContainsKey('XIAOHU_FRAME_INTERVAL_US')) {
    Remove-Item 'Env:XIAOHU_FRAME_INTERVAL_US' -ErrorAction SilentlyContinue
}
if ($menu.Contains('VICTORY_MENU_DLSS') -and "$($menu['VICTORY_MENU_DLSS'])".Trim() -and -not $settings.ContainsKey('XIAOHU_UPSCALER_SCALE')) {
    Remove-Item 'Env:XIAOHU_UPSCALER_SCALE' -ErrorAction SilentlyContinue
}
# 3.3.3 hotfix (15 Dec 2026): with frame generation on, Intel 12th-14th gen hybrid processors keep the 3.1.1 core
# placement (VICTORY_HYBRID_PCORE=1): with every frame thread pinned to the fast cores ('fast', since 3.1.7) the frame
# generation pacer woke late at 4x on an i9-14900K and dropped generated frames (take_due), felt as lag; the 3.1.1
# placement fixed it on that PC. Without frame generation 'fast' stays. XIAOHU_CORES set by the player wins.
if ($settings.VICTORY_HYBRID_PCORE -eq 'fast' -and $fgOn -and -not $env:XIAOHU_CORES) { $settings.VICTORY_HYBRID_PCORE = '1' }
foreach ($k in $settings.Keys) { Set-Item "Env:$k" $settings[$k] }
$global:XiaohuOwnFrameGen = @{
    XIAOHU_FRAME_GENERATION = $(if ($null -eq $fgNamed.Rate) { $env:XIAOHU_FRAME_GENERATION })
    XIAOHU_FRAME_GENERATOR = $(if (-not $fgNamed.Kind) { $env:XIAOHU_FRAME_GENERATOR })
}
if ($menuRestart) { $env:VICTORY_MENU_RESTART = $menuRestart }
$env:XIAOHU_LAUNCHED_BY = 'xiaohu-launcher'

$log = $null
$writer = $null
$logName = 'victory-nvidia-{0:yyyyMMdd-HHmmss}-{1}.log' -f (Get-Date), $PID
$logDirs = @()
if ($checks -and (Get-Command Get-XiaohuLogsDir -ErrorAction SilentlyContinue)) {
    $primaryLogDir = Get-XiaohuLogsDir $localAppData
    if ($primaryLogDir) { $logDirs += $primaryLogDir }
}
if ($localAppData) { $logDirs += (Join-Path $localAppData 'victory\logs') }
if ($env:TEMP) { $logDirs += (Join-Path $env:TEMP 'victory-logs') }
$logDirs = @($logDirs | Select-Object -Unique)
$logErr = $null
foreach ($dir in $logDirs) {
    try {
        New-Item -ItemType Directory -Force -Path $dir -ErrorAction Stop | Out-Null
        $candidate = Join-Path $dir $logName
        $w = [IO.StreamWriter]::new($candidate, $false, [Text.UTF8Encoding]::new($false))
        $w.AutoFlush = $true
        $log = $candidate
        $writer = $w
        break
    } catch {
        $logErr = $_.Exception.Message
    }
}
if (-not $writer) {
    Write-Warning "Could not open a log file ($logErr). Continuing without writing a log file (check antivirus / Controlled Folder Access for %LOCALAPPDATA%\victory\logs)."
}
function Write-RunLog([string]$Text) {
    if ($script:writer) {
        try { $script:writer.WriteLine($Text) } catch { }
    }
}
function Close-RunLog {
    if ($script:writer) {
        try { $script:writer.Dispose() } catch { }
        $script:writer = $null
    }
}
function Save-PreloadedShaderStamp([string]$ExePath, [string]$SettingsPath, [string]$LibFolder) {
    if (-not $LibFolder -or -not (Get-Command Get-ShaderKey -ErrorAction SilentlyContinue)) { return }
    try {
        $k = Get-ShaderKey -VictoryExe $ExePath -SettingsFile $SettingsPath -Repo $repo -CacheDir $cacheDir -EnvReady
        if ($k.Ok -and $k.Hash -match '^[0-9a-f]{64}$') {
            New-Item -ItemType Directory -Force $LibFolder | Out-Null
            $pk = Join-Path $LibFolder 'preloaded-keys.txt'
            $existing = @(Read-PreloadedShaderKeys $pk)
            if ($existing -notcontains $k.Hash) {
                $all = @($existing + $k.Hash)
                $pkTmp = "$pk.$PID.tmp"
                try {
                    $pkBytes = (New-Object Text.UTF8Encoding($false)).GetBytes(($all -join "`r`n") + "`r`n")
                    $pkFs = New-Object IO.FileStream($pkTmp, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
                    try { $pkFs.Write($pkBytes, 0, $pkBytes.Length); $pkFs.Flush($true) } finally { $pkFs.Dispose() }
                    if (Test-Path -LiteralPath $pk) { [IO.File]::Replace($pkTmp, $pk, [NullString]::Value) } else { [IO.File]::Move($pkTmp, $pk) }
                } finally {
                    if (Test-Path -LiteralPath $pkTmp -PathType Leaf) { Remove-Item -LiteralPath $pkTmp -Force -ErrorAction SilentlyContinue }
                }
            }
        }
    } catch { }
}
$budgetNote = ''
if ($streamBudgetMB) { $budgetNote += " stream_budget=$streamBudgetMB" }
if ($cardBudgetMB) { $budgetNote += " card_budget=$cardBudgetMB" }
$xiaohuLogTag = if ($xiaohuVer) { "v$xiaohuVer" } else { 'v3' }
function Format-LoggedSwitch($Entry) {
    $value = $Entry.Value
    if ($Entry.Name -like 'XIAOHU_DIAG_*' -or $Entry.Name -in 'XIAOHU_HITCH_EXPLAIN','XIAOHU_REPORT_DIAGNOSTICS') {
        $value = [int]("$value".Trim() -in '1','true','yes','on')
    }
    "$($Entry.Name)=$value"
}
Write-RunLog ("# xiaohu=$xiaohuLogTag exe=$([IO.Path]::GetFileName($victory)) console=$console build=$Build preload=$preload card_mb=$cardMB card8=$(if ($card8On) { 'on' } else { 'off' }) card12=$(if ($card12On) { 'on' } else { 'off' })$budgetNote switches: " + (($settings.GetEnumerator() | Sort-Object Name | ForEach-Object { Format-LoggedSwitch $_ }) -join ' '))
if ($card12On) { Write-RunLog "# launcher: 12 GB profile: on ($cardMB MB VRAM, Series X; -NoCard12GB turns it off)" }
if ($reportDetails) {
    if ($card8On) { $launchReasons += "8 GB profile on $card8How." }
    if ($streamBudgetMB) { $launchReasons += "$xiaohuBrand stream budget: $streamBudgetMB MB." }
    if ($cardBudgetMB) { $launchReasons += "$xiaohuBrand card budget: $cardBudgetMB MB." }
    foreach ($reason in ($launchReasons | Where-Object { -not ($card12On -and $_ -like '12 GB profile: on*') })) { Write-RunLog "# launcher: $reason" }
}
if ($checkRead) { Write-RunLog "# check: $checkRead" }
foreach ($line in $checkLines) { Write-RunLog "# check: $line" }
if ($log) { Write-Host "Log: $log" }
Push-Location -LiteralPath $repo
try {
    # What lies in the folder of compiled pipelines decides below: the folder in use, not the one looked for first.
    if ($checks -and ($PreloadOnly -or $preload -or $prebuildHandled) -and (Get-Command Get-PipelinesDirInUse -ErrorAction SilentlyContinue)) {
        $libDir = Get-PipelinesDirInUse $libDir $prebuildPipelines $victory $menuFile $repo $cacheDir
    }
    $preloadArgs = @('preload')
    if ($settings.VICTORY_PRELOAD_USED -eq '0') { $preloadArgs += '--all' } else { $preloadArgs += '--used' }
    $sbLogsDir = if ($checks -and (Get-Command Get-XiaohuLogsDir -ErrorAction SilentlyContinue)) { Get-XiaohuLogsDir $localAppData } elseif ($localAppData) { Join-Path $localAppData 'victory\logs' } else { '' }
    $sbVer = if ($checks -and (Get-Command Get-XiaohuBadgeText -ErrorAction SilentlyContinue)) { Get-XiaohuBadgeText $repo } else { $xiaohuBrand }
    if ($PreloadOnly) {
        # Preload missing cached D3D12 pipelines via Xiaohu `preload` and exit cleanly without starting the game.
        if ($ArchivePrepare) {
            Write-Host "Preparing common shaders ahead of time for $xiaohuBrand (optional; does not start the game). Press Ctrl+C anytime to cancel safely and keep progress."
        } else {
            Write-Host "Preloading cached D3D12 pipelines for $xiaohuBrand. This may take a few minutes if new pipelines need compiling."
        }
        $began = Get-Date
        $sbScope = if ($settings.VICTORY_PRELOAD_USED -eq '0') { 'all' } else { 'common' }
        $sbLog = if ($checks -and (Get-Command New-ShaderBuildLogger -ErrorAction SilentlyContinue)) {
            New-ShaderBuildLogger -LogsDir $sbLogsDir -Scope $sbScope -Threads $logicalThreads -Version $sbVer -StartedAt $began
        } else { $null }
        $preloadCode = 1
        try {
            Invoke-WithUtf8Output { & $victory @preloadArgs 2>&1 | ForEach-Object { $line = "$_"; Write-RunLog "# preload: $line"; if ($sbLog) { Write-ShaderBuildLogLine -Logger $sbLog -RawLine $line }; $line } }
            $preloadCode = $LASTEXITCODE
        } finally {
            if ($sbLog -and -not $sbLog.Closed) { Complete-ShaderBuildLog -Logger $sbLog -ExitCode $preloadCode -CancelRequested ($preloadCode -eq 130) }
        }
        $hasCreatedList = $libDir -and (Test-Path -LiteralPath (Join-Path $libDir 'created-pipelines.bin') -PathType Leaf)
        if ($preloadCode -eq 0 -and ($hasCreatedList -or $ArchivePrepare)) { Save-PreloadedShaderStamp $victory $menuFile $libDir }
        $how = if ($preloadCode -eq 0) { 'done' } elseif ($preloadCode -eq 130) { 'canceled (partial cache kept)' } else { "ended with code $preloadCode" }
        $said = 'Preload {0} after {1:N1} min.' -f $how, ((Get-Date) - $began).TotalMinutes
        Write-RunLog "# $said"; Write-Host $said
        Write-ExitCodeAdvice $preloadCode
        Close-RunLog
        exit $preloadCode
    }
    elseif ($preload) {
        # Preload missing cached D3D12 pipelines before starting the game; lines go to the log too.
        Write-Host 'Preloading cached D3D12 pipelines before the game starts. This may take a few minutes if new pipelines need compiling.'
        $began = Get-Date
        $sbScope = if ($settings.VICTORY_PRELOAD_USED -eq '0') { 'all' } else { 'common' }
        $sbLog = if ($checks -and (Get-Command New-ShaderBuildLogger -ErrorAction SilentlyContinue)) {
            New-ShaderBuildLogger -LogsDir $sbLogsDir -Scope $sbScope -Threads $logicalThreads -Version $sbVer -StartedAt $began
        } else { $null }
        $preloadCode = 1
        try {
            Invoke-WithUtf8Output { & $victory @preloadArgs 2>&1 | ForEach-Object { $line = "$_"; Write-RunLog "# preload: $line"; if ($sbLog) { Write-ShaderBuildLogLine -Logger $sbLog -RawLine $line }; $line } }
            $preloadCode = $LASTEXITCODE
        } finally {
            if ($sbLog -and -not $sbLog.Closed) { Complete-ShaderBuildLog -Logger $sbLog -ExitCode $preloadCode -CancelRequested ($preloadCode -eq 130) }
        }
        $hasCreatedList = $libDir -and (Test-Path -LiteralPath (Join-Path $libDir 'created-pipelines.bin') -PathType Leaf)
        if ($preloadCode -eq 0 -and $hasCreatedList) { Save-PreloadedShaderStamp $victory $menuFile $libDir }
        $how = if ($preloadCode -eq 0) { 'done' } else { "ended with code $preloadCode" }
        $said = 'Preload {0} after {1:N1} min. Starting the game.' -f $how, ((Get-Date) - $began).TotalMinutes
        Write-RunLog "# $said"; Write-Host $said
        if ($preloadThen) { Write-Host $preloadThen }
    }
    elseif (-not $prebuildHandled -and -not $menuRestart -and $checks -and (Get-Command Resolve-PrebuildDecision -ErrorAction SilentlyContinue)) {
        $pbCacheDir = if ($settings['XIAOHU_CACHE_DIR']) { $settings['XIAOHU_CACHE_DIR'] } else { '' }
        $pbStatus = Get-ShaderCacheStatus -Repo $repo -SettingsFile $menuFile -CacheNamed $pbCacheDir -VictoryExe $victory -EnvReady
        if ($pbStatus.PipelinesDir) { $libDir = $pbStatus.PipelinesDir }
        $pbSaved = Get-SavedPrebuildChoice $repo
        $pbDec = Resolve-PrebuildDecision $pbStatus $pbSaved ([bool]$launchFast)
        $pbAction = [string]$pbDec.Action
        $pbHasListed = ([int]$pbStatus.V3Listed -ne 0) -or ($libDir -and (Test-Path -LiteralPath (Join-Path $libDir 'created-pipelines.bin') -PathType Leaf))

        if ($pbDec.ShowChoice -and [Environment]::UserInteractive) {
            $hasShaders = $pbCacheDir -and (Test-Path -LiteralPath (Join-Path $pbCacheDir 'shaders') -PathType Container) -and (@(Get-ChildItem -LiteralPath (Join-Path $pbCacheDir 'shaders') -Directory -ErrorAction SilentlyContinue).Count -gt 0)
            $allEst = Get-PrebuildTimeEstimate -LogicalThreads $logicalThreads -RemainingPipelines ([int]$pbDec.RemainingAll) -UsedOnly:$false -HasTranslatedShaders:$hasShaders
            $comEst = Get-PrebuildTimeEstimate -LogicalThreads $logicalThreads -RemainingPipelines ([int]$pbDec.RemainingCommon) -UsedOnly:$true -HasTranslatedShaders:$hasShaders
            $optTxt = Get-PrebuildOptionTexts $allEst $comEst
            $diskWarn = Get-PrebuildDiskWarning ([int64]$pbStatus.CacheFreeMB) ([int64]$pbStatus.DriverCacheFreeMB) $false

            Write-Host ''
            Write-Host '================================================================'
            Write-Host '  Prepare shaders before playing?'
            Write-Host "  $($pbDec.Reason)"
            if ($diskWarn) { Write-Host "  WARNING: $diskWarn" }
            Write-Host '================================================================'
            Write-Host "  1. $($optTxt.AllTitle)"
            Write-Host "     $($optTxt.AllDesc)"
            Write-Host "  2. $($optTxt.CommonTitle) [Default]"
            Write-Host "     $($optTxt.CommonDesc)"
            Write-Host "  3. $($optTxt.NowTitle)"
            Write-Host "     $($optTxt.NowDesc)"
            Write-Host ''
            Write-Host "Add 'r' to remember your choice (e.g. 2r), or change it in Launcher Settings."
            $rawPick = Read-Host 'Choose 1-3 [Enter = 2, Build the common ones]'
            $pickClean = "$rawPick".Trim().ToLowerInvariant()
            $remember = $pickClean.EndsWith('r')
            if ($remember) { $pickClean = $pickClean.Substring(0, $pickClean.Length - 1).Trim() }
            if ($pickClean -in @('q', 'c', 'cancel')) {
                Write-Host 'Canceled.'
                Close-RunLog
                exit 0
            }
            $pickedMode = switch ($pickClean) {
                '1' { 'all' }
                '2' { 'common' }
                ''  { 'common' }
                '3' { 'now' }
                default { 'common' }
            }
            if ($remember) {
                try { Save-PrebuildChoice $repo $pickedMode; Write-Host "Remembered choice in launcher.ini: $pickedMode (changeable in Launcher Settings)." } catch { }
            }
            $pbAction = switch ($pickedMode) {
                'all'    { 'build_all' }
                'common' { 'build_common' }
                default  { 'launch_now' }
            }
        }

        if ($pbAction -eq 'build_all' -or $pbAction -eq 'build_common') {
            $wantAll = ($pbAction -eq 'build_all')
            if ($pbHasListed) {
                $runPreloadArgs = @('preload')
                if ($wantAll) { $runPreloadArgs += '--all' } else { $runPreloadArgs += '--used' }
                Write-Host ($(if ($wantAll) { 'Building all shaders before the game starts (Ctrl+C cancels and keeps progress)...' } else { 'Building common shaders before the game starts (Ctrl+C cancels and keeps progress)...' }))
                $began = Get-Date
                $sbResumed = [bool]($pbStatus -and (-not $pbStatus.DriverChanged) -and [int]$pbStatus.WarmCount -gt 0)
                $sbResumedFrom = if ($sbResumed) { [int]$pbStatus.WarmCount } else { 0 }
                $sbResumedTotal = if ($pbStatus -and [int]$pbStatus.ListedTotal -gt 0) { [int]$pbStatus.ListedTotal } else { 0 }
                $sbLog = if ($checks -and (Get-Command New-ShaderBuildLogger -ErrorAction SilentlyContinue)) {
                    New-ShaderBuildLogger -LogsDir $sbLogsDir -Scope $(if ($wantAll) { 'all' } else { 'common' }) -Threads $logicalThreads -Version $sbVer -Resumed $sbResumed -ResumedFrom $sbResumedFrom -ResumedTotal $sbResumedTotal -StartedAt $began
                } else { $null }
                $preloadCode = 1
                try {
                    Invoke-WithUtf8Output { & $victory @runPreloadArgs 2>&1 | ForEach-Object { $line = "$_"; Write-RunLog "# preload: $line"; if ($sbLog) { Write-ShaderBuildLogLine -Logger $sbLog -RawLine $line }; $line } }
                    $preloadCode = $LASTEXITCODE
                } finally {
                    if ($sbLog -and -not $sbLog.Closed) { Complete-ShaderBuildLog -Logger $sbLog -ExitCode $preloadCode -CancelRequested ($preloadCode -eq 130) }
                }
                if ($preloadCode -eq 130) {
                    Write-Host 'Shader build canceled. Shaders already built were kept; the next start will continue.'
                    Write-RunLog '# preload: canceled by user (resumable)'
                    Close-RunLog
                    exit 130
                }
                if ($preloadCode -ne 0) {
                    Write-Host "Shader build stopped with code $preloadCode."
                    Write-ExitCodeAdvice $preloadCode
                    Write-RunLog "# preload: failed with code $preloadCode"
                    Close-RunLog
                    exit $preloadCode
                }
                Save-PreloadedShaderStamp $victory $menuFile $libDir
                $said = 'Shaders built in {0:N1} min. Starting the game...' -f ((Get-Date) - $began).TotalMinutes
                Write-RunLog "# $said"; Write-Host $said
            } elseif ($wantAll) {
                Write-Host 'First start on this install: building all shaders while the game loads at the menu.'
                Set-StartFilled @{ VICTORY_TWO_TIER = '0'; XIAOHU_TWO_TIER = '0' }
            } else {
                Write-Host 'First start on this install: building common shaders while the game loads at the menu.'
            }
        } elseif ($pbAction -eq 'launch_now') {
            if (-not $pbHasListed) {
                Set-StartFilled @{ VICTORY_COMMON_PIPELINES = 'off'; XIAOHU_COMMON_PIPELINES = 'off' }
            }
        }
    }
    elseif ($prebuildHandled) {
        $pbHasListed = $libDir -and (Test-Path -LiteralPath (Join-Path $libDir 'created-pipelines.bin') -PathType Leaf)
        if (-not $pbHasListed) {
            if ($prebuildMode -eq 'all') {
                Set-StartFilled @{ VICTORY_TWO_TIER = '0'; XIAOHU_TWO_TIER = '0' }
            } elseif ($prebuildMode -eq 'now') {
                Set-StartFilled @{ VICTORY_COMMON_PIPELINES = 'off'; XIAOHU_COMMON_PIPELINES = 'off' }
            }
        }
    }
    elseif ($settings.VICTORY_PRELOAD_AUTO -eq '1') {
        $need = Get-ShaderPreloadNeed $libDir $victory
        Write-RunLog "# shaders: $need ($xiaohuBrand compiles pipelines automatically on startup)"
    }
}
finally { Pop-Location }
$runArgs = @('run', '--execute', $Exe, '--console', $console)
if ($streamBudgetMB) { $runArgs += @('--stream-budget', [string]$streamBudgetMB) }
if ($cardBudgetMB) { $runArgs += @('--card-budget', [string]$cardBudgetMB) }
if ($NoRam16GB) { $runArgs += '--no-ram-16gb' } elseif ($ram16On -or $ram16AutoOn) { $runArgs += '--ram-16gb' }
if ($NoCard8GB) { $runArgs += '--no-card-8gb' } elseif ($card8On) { $runArgs += '--card-8gb' }
if ($NoCard12GB) { $runArgs += '--no-card-12gb' } elseif ($Card12GB) { $runArgs += '--card-12gb' }
# The fixed launch path must still lead to this folder. The start of an older version, which does not know that the link is
# taken, may have turned it: then the game starts from the folder itself, with every path it was given.
if ($repo -ine $repoReal -and (Get-Command Get-StableTarget -ErrorAction SilentlyContinue) -and (Get-StableTarget $repo) -ine $repoReal.TrimEnd('\')) {
    $linkNow = $repo.TrimEnd('\'); $realNow = $repoReal.TrimEnd('\')
    foreach ($e in @(Get-ChildItem Env:)) {
        if ("$($e.Value)".StartsWith("$linkNow\", [StringComparison]::OrdinalIgnoreCase)) { Set-Item -LiteralPath "Env:$($e.Name)" ($realNow + $e.Value.Substring($linkNow.Length)) }
    }
    if ($victory.StartsWith("$linkNow\", [StringComparison]::OrdinalIgnoreCase)) { $victory = $realNow + $victory.Substring($linkNow.Length) }
    $repo = $repoReal
    Write-Host 'The fixed launch path was turned to another folder meanwhile; starting from this folder.'
}
$highPerformance = '8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c'
$planMutex = $null
$ownsPlanMutex = $false
$restorePlan = $null
Push-Location -LiteralPath $repo
try {
    # Launcher equivalents of perf_flags::env_bool_default_off. Environment or -More.
    if ($checks -and ([string]$env:XIAOHU_WINDOWS_PERF_ADVICE).Trim() -in '1','on','true','yes') {
        $advice = Get-WindowsPerfAdvice $readings
        Write-Host $advice
        Write-RunLog $advice
    }
    if ($checks -and ([string]$env:XIAOHU_PLAY_HIGH_PERFORMANCE).Trim() -in '1','on','true','yes') {
        try {
            $planMutex = [Threading.Mutex]::new($false, 'Global\XiaohuPlayPowerPlan')
            try { $ownsPlanMutex = $planMutex.WaitOne(0) }
            catch [Threading.AbandonedMutexException] { $ownsPlanMutex = $true }
            if ($ownsPlanMutex) {
                $previous = Get-PlayPowerPlan
                if (!$previous) { Write-Warning 'Could not read the current plan. Skipping the power plan switch.' }
                elseif ($previous -ne $highPerformance) {
                    if (Set-PlayPowerPlan $highPerformance) {
                        $restorePlan = $previous
                        Write-Host "High performance selected for play. Original plan: $previous"
                    } else { Write-Warning 'Windows could not activate the High performance plan.' }
                }
            } else { Write-Warning 'Another launcher owns the temporary power plan. Skipping the switch.' }
        } catch { Write-Warning "Power plan switch skipped: $_" }
    }
    $env:XIAOHU_LAUNCHED_BY = 'xiaohu-launcher'
    Invoke-WithUtf8Output { & $victory @runArgs 2>&1 | ForEach-Object { $line = "$_"; Write-RunLog $line; $line } }
    $code = $LASTEXITCODE
    if ($reportDetails) { Write-RunLog "# xiaohu exit code: $code" }
}
finally {
    try {
        if ($restorePlan) {
            $active = Get-PlayPowerPlan
            if (!$active -or ($active -eq $highPerformance -and !(Set-PlayPowerPlan $restorePlan))) {
                Write-Warning "Could not restore the original power plan. To restore manually: powercfg /setactive $restorePlan"
            }
        }
    } finally {
        if ($ownsPlanMutex) { $planMutex.ReleaseMutex() }
        if ($planMutex) { $planMutex.Dispose() }
        if (Get-Command Clear-StableHold -ErrorAction SilentlyContinue) { Clear-StableHold }
        Pop-Location
        Close-RunLog
    }
}
$menuRestarted = $localAppData -and (Test-Path -LiteralPath (Join-Path $localAppData 'victory\menu-restarted.txt') -PathType Leaf)
$lastRunDir = if ($log) { Split-Path $log -Parent } elseif ($sbLogsDir) { $sbLogsDir } else { '' }
if (-not $menuRestarted -and $lastRunDir) {
    try {
        New-Item -ItemType Directory -Force -Path $lastRunDir | Out-Null
        $lastRunFile = Join-Path $lastRunDir 'last-run.txt'
        $logLeaf = if ($log) { [IO.Path]::GetFileName($log) } else { '' }
        $lrLines = @(
            "exit_code=$code"
            "ended_utc=$((Get-Date).ToUniversalTime().ToString('o'))"
        )
        if ($logLeaf) { $lrLines += "log=$logLeaf" }
        [IO.File]::WriteAllText($lastRunFile, (($lrLines -join "`r`n") + "`r`n"), (New-Object Text.UTF8Encoding($false)))
    } catch { }
}
if ($code -ne 0 -and -not $menuRestarted) {
    Write-Host ''
    if ($null -ne $code) { Write-ExitCodeAdvice $code }
    Write-Host "$xiaohuBrand ended with code $code. Bundling the logs for a bug report:"
    try {
        & $victory zip-logs
        Write-Host 'Attach the zip named above to your report. Review it for personal information first.'
    } catch {
        Write-Warning "Could not bundle logs automatically ($($_.Exception.Message))."
    }
}
# Only a line (scripts\report.ps1 reads the log when asked).
Write-Host 'A short report of this run (no names or paths, for whoever helps you): double-click REPORT.cmd (or PLAY_FRAMEGEN.cmd report)'
# What `run --execute` returned: a title that failed is a failed start for whoever called this script.
exit $code
