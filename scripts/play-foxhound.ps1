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
    # 1080: Series S native 1920x1080; 1440: output and scene 2560x1440 (Series X); 1080to1440: 1080p scene upscaled to
    # 1440p; 4k: stock Series X output (3840x2160); 936/720: lower output sizes.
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
    # Darker water, faster on GPU-limited PCs (VICTORY_WATER_LIGHT=0; without it unset, as before).
    [switch]$LowWaterLight,
    # The 8 GB profile ($card8 below), on by itself on a card with less than $card8BelowMB MB of its own memory:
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
    # The 16 GB RAM profile ($ram16Settings + Set-Ram16Settings below): Series S, frame generation off, adaptive VRAM/BAR balance and lower RAM caps.
    # Also turned on by VICTORY_RAM16_PROFILE=1 in victory-settings.txt or the environment; off by default.
    [switch]$Ram16,
    # Skip the VICTORY_SMALL_RAM_WINDOWS=1 profile, including on F1 restarts.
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
    if ($Given.NoSmallRamWindows) { $a += '-NoSmallRamWindows' }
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
    if ($Given.LowWaterLight) { $a += '-LowWaterLight' }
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
        if ($k -eq 'VICTORY_TEXTURE_ROOM_PERCENT') { $Settings.Remove('VICTORY_FRAMEGEN_ROOM_RESERVE') }
        $Settings[$k] = $More[$k]
    }
    foreach ($k in $Menu.Keys) {
        if ($k -like 'VICTORY_MENU_*' -or $k -like 'XIAOHU_TEST_*' -or $k -like 'VICTORY_TEST_*') { continue }  # test switches: process environment only
        if ($k -eq 'VICTORY_TEXTURE_ROOM_PERCENT') { $Settings.Remove('VICTORY_FRAMEGEN_ROOM_RESERVE') }
        if ($Menu[$k]) { $Settings[$k] = $Menu[$k] } else { $Settings.Remove($k) }
    }
}
# Applies $Card8 switches to $Settings without ever raising VICTORY_TEXTURE_ROOM_PERCENT upward
# (e.g., RTX 5060 8 GB with 4x MFG sets 74 %; $card8's 80 % must not clobber 74 -> 80).
function Set-Card8Settings([hashtable]$Settings, $Card8) {
    foreach ($k in $Card8.Keys) {
        if ($k -eq 'VICTORY_TEXTURE_ROOM_PERCENT' -and $Settings.ContainsKey($k)) {
            $cur = 0; $next = 0
            if ([int]::TryParse([string]$Settings[$k], [ref]$cur) -and [int]::TryParse([string]$Card8[$k], [ref]$next) -and $cur -lt $next) {
                continue
            }
        }
        $Settings[$k] = $Card8[$k]
    }
}
# Applies the 10 GB VRAM tier (10,000..10,500 MB dedicated, e.g. RTX 3080 10 GB with ~8.5-9.3 GB live
# DXGI budget): enables VICTORY_VRAM_TIGHT=1, keeps BAR windows out of VRAM, caps texture room at 80%
# with FG on (never raising a tighter setting like 74%) or 84% with FG off, and keeps 384/256 MB free
# so 10 GB cards do not overflow DXGI budget and thrash MakeResident. Strictly leaves 12 GB+ untouched.
function Set-Card10Settings([hashtable]$Settings, [bool]$FgOn) {
    $targetRoom = if ($FgOn) { 80 } else { 84 }
    $keepExisting = $false
    if ($Settings.ContainsKey('VICTORY_TEXTURE_ROOM_PERCENT')) {
        $cur = 0
        if ([int]::TryParse([string]$Settings['VICTORY_TEXTURE_ROOM_PERCENT'], [ref]$cur) -and $cur -lt $targetRoom) {
            $keepExisting = $true
        }
    }
    if (-not $keepExisting) { $Settings.VICTORY_TEXTURE_ROOM_PERCENT = [string]$targetRoom }
    $Settings.VICTORY_WINDOWS_BAR_MB = '0'
    $Settings.VICTORY_VRAM_TIGHT = '1'
    $Settings.VICTORY_TEXTURE_KEEP_FREE_MB = if ($FgOn) { '384' } else { '256' }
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
# Apply the 16 GB RAM profile with GPU-VRAM-aware and Frame-Generation-aware VRAM/BAR balance:
# - FG OFF + 8 GB (7,000-9,999 MB or -Card8GB): 92% texture room, 256 MB keep-free & first-upload
#   margins, 1280 MB BAR windows (up to 88% VRAM) so ~1.25 GB of loose windows move out of 16 GB RAM.
# - FG OFF + <=6 GB (1-6,999 MB): 90% room, 256 MB margins, 512 MB BAR windows (up to 85% VRAM).
# - FG OFF + 10-12 GB (10,000-13,999 MB): uncapped room (exe line_for ~91.5-93%), no keep-free
#   throttle, 1536 MB BAR windows (up to 88% VRAM).
# - FG OFF + 16+ GB (>=14,000 MB): uncapped room (exe line_for ~94.7-95%), no keep-free throttle,
#   2048 MB BAR windows (up to 88% VRAM).
# - FG OFF + unknown VRAM (0): conservative 90% room, 256 MB margins, 512 MB BAR windows (up to 85%).
# - FG ON (user re-enabled FG via F1): keep FG's own VRAM headroom (74% for 3x-6x, 80% on 8 GB 2x
#   or AMD FSR 4, 90%/86% on 10+ GB) and keep VICTORY_WINDOWS_BAR_MB=0 so FG never starves for VRAM.
function Set-Ram16Settings([hashtable]$Settings, $Ram16Base, [int64]$CardMB, [bool]$Card8On, [bool]$FgOn) {
    foreach ($k in $Ram16Base.Keys) { $Settings[$k] = $Ram16Base[$k] }
    if ($FgOn) {
        $Settings.VICTORY_WINDOWS_BAR_MB = '0'
        $Settings.Remove('VICTORY_WINDOWS_BAR_CEIL_PERCENT')
        if ($Card8On) {
            $Settings.VICTORY_TEXTURE_KEEP_FREE_MB = '512'
        } elseif ($CardMB -gt 10500) {
            $Settings.Remove('VICTORY_TEXTURE_KEEP_FREE_MB')
        } elseif ($CardMB -ge 10000) {
            $Settings.VICTORY_TEXTURE_KEEP_FREE_MB = '384'
        } else {
            $Settings.VICTORY_TEXTURE_KEEP_FREE_MB = '256'
        }
        return
    }
    if ($Card8On) {
        if ($CardMB -gt 0 -and $CardMB -lt 7000) {
            $Settings.VICTORY_TEXTURE_ROOM_PERCENT = '90'
            $Settings.VICTORY_TEXTURE_KEEP_FREE_MB = '256'
            $Settings.VICTORY_FIRST_UPLOAD_UNDER_BUDGET_MB = '256'
            $Settings.VICTORY_WINDOWS_BAR_MB = '0'
            $Settings.Remove('VICTORY_WINDOWS_BAR_CEIL_PERCENT')
        } else {
            $Settings.VICTORY_TEXTURE_ROOM_PERCENT = '92'
            $Settings.VICTORY_TEXTURE_KEEP_FREE_MB = '256'
            $Settings.VICTORY_FIRST_UPLOAD_UNDER_BUDGET_MB = '256'
            $Settings.VICTORY_WINDOWS_BAR_MB = '256'
            $Settings.Remove('VICTORY_WINDOWS_BAR_CEIL_PERCENT')
        }
    } elseif ($CardMB -ge 14000) {
        $Settings.Remove('VICTORY_TEXTURE_ROOM_PERCENT')
        $Settings.Remove('VICTORY_TEXTURE_KEEP_FREE_MB')
        $Settings.VICTORY_WINDOWS_BAR_MB = '2048'
        $Settings.VICTORY_WINDOWS_BAR_CEIL_PERCENT = '88'
    } elseif ($CardMB -gt 10500) {
        $Settings.Remove('VICTORY_TEXTURE_ROOM_PERCENT')
        $Settings.Remove('VICTORY_TEXTURE_KEEP_FREE_MB')
        $Settings.VICTORY_WINDOWS_BAR_MB = '1536'
        $Settings.VICTORY_WINDOWS_BAR_CEIL_PERCENT = '88'
    } elseif ($CardMB -ge 10000) {
        $Settings.VICTORY_TEXTURE_ROOM_PERCENT = '84'
        $Settings.VICTORY_TEXTURE_KEEP_FREE_MB = '256'
        $Settings.VICTORY_WINDOWS_BAR_MB = '512'
        $Settings.VICTORY_WINDOWS_BAR_CEIL_PERCENT = '85'
    } else {
        $Settings.VICTORY_TEXTURE_ROOM_PERCENT = '90'
        $Settings.VICTORY_TEXTURE_KEEP_FREE_MB = '256'
        $Settings.VICTORY_FIRST_UPLOAD_UNDER_BUDGET_MB = '256'
        $Settings.VICTORY_WINDOWS_BAR_MB = '512'
        $Settings.VICTORY_WINDOWS_BAR_CEIL_PERCENT = '85'
    }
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
# Merges the AMD breakable-glass alpha prepass hash (cad3ecfdcdcf2a7d) into VICTORY_LEAVE_OUT and,
# when XIAOHU_LEAVE_OUT is already set in $Settings or the environment, into XIAOHU_LEAVE_OUT too so
# XIAOHU_-first lookup keeps both the player's hashes and the AMD workaround.
function Merge-AmdGlassLeaveOut([hashtable]$Settings, [bool]$AmdCard, [string]$EnvXiaohuLeaveOut = '', [string]$EnvXiaohuGlass = '', [string]$EnvVictoryGlass = '') {
    if (-not $AmdCard) { return }
    if ($EnvXiaohuGlass -eq '1' -or $Settings['XIAOHU_AMD_GLASS_PREPASS'] -eq '1' -or $EnvVictoryGlass -eq '1' -or $Settings['VICTORY_AMD_GLASS_PREPASS'] -eq '1') { return }
    $curLeave = "$($Settings['VICTORY_LEAVE_OUT'])".Trim()
    $parts = @($curLeave -split ',' | ForEach-Object { $_.Trim() } | Where-Object { $_ })
    if (-not ($parts | Where-Object { $_.Equals('cad3ecfdcdcf2a7d', [StringComparison]::OrdinalIgnoreCase) })) {
        $Settings['VICTORY_LEAVE_OUT'] = if ($parts.Count) { ($parts + 'cad3ecfdcdcf2a7d') -join ',' } else { 'cad3ecfdcdcf2a7d' }
    }
    $curXiaohuLeave = if ($Settings.ContainsKey('XIAOHU_LEAVE_OUT')) { "$($Settings['XIAOHU_LEAVE_OUT'])".Trim() } else { "$EnvXiaohuLeaveOut".Trim() }
    if ($curXiaohuLeave) {
        $xParts = @($curXiaohuLeave -split ',' | ForEach-Object { $_.Trim() } | Where-Object { $_ })
        if (-not ($xParts | Where-Object { $_.Equals('cad3ecfdcdcf2a7d', [StringComparison]::OrdinalIgnoreCase) })) {
            $Settings['XIAOHU_LEAVE_OUT'] = ($xParts + 'cad3ecfdcdcf2a7d') -join ','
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
# End of Format-RestartArgs.
# As given, before the menu's saved choices stand in for them below.
$given = @{
    NoSmallRamWindows = [bool]$NoSmallRamWindows
    NoD3D12 = [bool]$NoD3D12
    Ram16 = [bool]$Ram16
    Ram16GB = [bool]$Ram16GB; NoRam16GB = [bool]$NoRam16GB
    Build = $Build; SeriesS = [bool]$SeriesS; Res = $Res; Dlss = $Dlss; RenderScale = $RenderScale; FrameGen = [bool]$FrameGen; FrameGenX = $FrameGenX
    FrameGenReady = [bool]$FrameGenReady; NoFrameGenReady = [bool]$NoFrameGenReady; FgType = $FgType; Fps = $Fps
    FixedStep = [bool]$FixedStep; PictureFixes = [bool]$PictureFixes; NoPictureFixes = [bool]$NoPictureFixes; LowWaterLight = [bool]$LowWaterLight; Card8GB = [bool]$Card8GB; NoCard8GB = [bool]$NoCard8GB; Card12GB = [bool]$Card12GB; NoCard12GB = [bool]$NoCard12GB
}
# The checks before the game loads and the card's memory for the 8 GB profile ($card8BelowMB, Get-CardOwnMB,
# Get-LaunchReadings, Format-LaunchChecks). Without that file: no checks and no profile by itself; the start goes on.
$checks = $false
try { . (Join-Path $PSScriptRoot 'launch-checks.ps1'); $checks = [bool](Get-Command Format-LaunchChecks -ErrorAction SilentlyContinue) } catch { }
# XIAOHU_STABLE_PATH=1 or auto (off by default): start the game through one fixed path, a junction to this folder, so the GPU
# driver's per-program shader cache carries over to the next release instead of starting empty in every new folder
# (Get-StableRepo). Everything below that is built from $repo (the exe, the settings file, the working folder) then
# goes through the link; $repoReal stays the folder itself. Read from XIAOHU_ only: the VICTORY_ switches of a start
# are cleared before the game, and a restart from the F1 menu must come back to the same path.
$repoReal = $repo
$stablePathOn = if ($checks -and (Get-Command Test-StablePathEnabled -ErrorAction SilentlyContinue)) { Test-StablePathEnabled -Repo $repo } else { "$($env:XIAOHU_STABLE_PATH)".Trim() -match '^(?i)(1|on|true|yes)$' }
if ($checks -and $stablePathOn -and (Get-Command Get-StableRepo -ErrorAction SilentlyContinue)) {
    $repo = Get-StableRepo $repo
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
# What the F1 menu saved: its own choices (VICTORY_MENU_...) stand in for this script's options, and its
# switches go over the settings below. An empty value unsets a switch.
$menuFile = Join-Path $repo 'victory-settings.txt'
$menu = Read-SettingsMenuFile $menuFile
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
if (-not ($Ram16 -and -not $menuRestart) -and $menu.Contains('VICTORY_MENU_CONSOLE')) { $SeriesS = $menu['VICTORY_MENU_CONSOLE'] -eq 'series-s' }
if ($SeriesS -and -not $resExplicit) { $Res = '1080' }
if ($menu['VICTORY_MENU_RES'] -in '1080', '1440', '1080to1440', '4k', '936', '720') { $Res = $menu['VICTORY_MENU_RES'] }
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
# Cap before choosing VICTORY_TEXTURE_ROOM_PERCENT so FSR never gets DLSS 3X-6X's tighter 74% budget.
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
    # POOL_SMALL_APART above / here) and first uploads only while 512 MB of the budget stay free. With
    # 1280 MB of the card held by another program: "past budget" warnings 512 -> 0, seconds over budget 30 % -> 0 %,
    # longest frame 1,262 -> 253 ms, the card 1 GB lower, pictures sharp (one pair). Each '0' (or unset) turns it off.
    # v1.7.3: the host's spare buffers back to the exe's defaults (VICTORY_BUFFERS_AHEAD, VICTORY_EXACT_POOL_MB,
    # VICTORY_SEND_SPARE_MB unset, as in v1.4): with v1.5's caps a heavy scene's frames were less even.
    VICTORY_POOL_SMALL_APART = '1'
    VICTORY_FIRST_UPLOAD_UNDER_BUDGET_MB = '512'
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
    # The memory five below (ram16b step 2, all five on; 2 HEAVY runs): peak private 25.7 -> 23.4 / 23.1 GB, median free RAM 1.3 -> 3.3 / 3.8 GB, fps the same.
    # Windows of 4 MiB or less in buffers of their own, not 64 MiB shared blocks (with the four below: the RAM saving above).
    VICTORY_WINDOWS_UNPOOLED = '1'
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
    # (VICTORY_SEND_MOST_MB=128 stays restricted to $ram16Auto / $ram16Settings to prevent 16-29 ms
    # relay landing stutters on >=24 GB PCs; VICTORY_UPLOAD_GUARD / VICTORY_PLACED_COPIED /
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
# The 8 GB profile: switches layered over $settings on cards with less than $card8BelowMB MB of dedicated
# memory (limit in scripts\launch-checks.ps1), or with -Card8GB. victory-settings.txt and -More still win.
# VRAM headroom (poolheap alias sharing, VRAM-scaled WINDOW_MAPPED_MOST, FG_VRAM_HEADROOM_MB=384, and bounded
# mips::Store::trim()) is auto-scaled natively in Rust; VICTORY_WINDOWS_BAR_MB stays wired here alongside
# legacy compatibility keys (VICTORY_TEXTURE_ROOM_PERCENT, VICTORY_VRAM_TIGHT).
$card8 = [ordered]@{
    VICTORY_TEXTURE_ROOM_PERCENT = '80'
    VICTORY_WINDOWS_BAR_MB = '0'
    VICTORY_VRAM_TIGHT = '1'
}
# Auto-16GB RAM savings: switches layered over $settings on PCs with less than $ram16BelowMB MB (20 GiB)
# of physical RAM, or with -Ram16GB (-NoRam16GB turns them off). Wires 4 pipeline workers (preventing
# thrash on 16 GB RAM / 6-core CPUs) and bounded DirectStorage staging/buffer caps (VICTORY_DSTORAGE_*);
# legacy pool, trim, and mirror caps below are now auto-scaled natively in Rust and kept for compatibility.
# Off on >=20 GiB PCs; victory-settings.txt (including NAME=0) and -More still win.
$ram16Auto = [ordered]@{
    VICTORY_NO_MIRROR = '1'
    VICTORY_TEX_COPIES_RELEASE = '1'
    VICTORY_TEXTURE_SUPERSEDED = '1'
    VICTORY_PIPELINE_WORKERS = '4'
    VICTORY_ALLOCATOR_TRIM = '1'
    VICTORY_ALLOCATOR_TRIM_S = '15'
    VICTORY_SEND_MOST_MB = '128'
    VICTORY_SEND_SPARE_MB = '128'
    VICTORY_EXACT_POOL_MB = '64'
    VICTORY_UPLOAD_POOL_MB = '128'
    VICTORY_VRAM_TIGHT = '1'
    VICTORY_DSTORAGE_STAGING_CAP_MB = '64'
    VICTORY_DSTORAGE_BUFFER_BUDGET = '32'
    VICTORY_XMEM_SAFE = '1'
}
# The 16 GB RAM profile (Mode 16 / ram16): off by default; turned on by -Ram16 (PLAY_16GB.cmd) or
# VICTORY_RAM16_PROFILE=1 in victory-settings.txt / env. Wires 4 pipeline workers and DirectStorage caps
# here, plus VRAM/FG-aware VICTORY_WINDOWS_BAR_MB placement in Set-Ram16Settings; legacy pool/trim/mirror
# caps are now auto-scaled natively in Rust and kept for compatibility.
$ram16Settings = [ordered]@{
    VICTORY_PIPELINE_WORKERS = '4'
    VICTORY_ALLOCATOR_TRIM = '1'
    VICTORY_ALLOCATOR_TRIM_S = '15'
    VICTORY_SEND_MOST_MB = '128'
    VICTORY_SEND_SPARE_MB = '128'
    VICTORY_EXACT_POOL_MB = '64'
    VICTORY_UPLOAD_POOL_MB = '128'
    VICTORY_VRAM_TIGHT = '1'
    VICTORY_DSTORAGE_STAGING_CAP_MB = '64'
    VICTORY_DSTORAGE_BUFFER_BUDGET = '32'
    VICTORY_XMEM_SAFE = '1'
}
# The card the game will take: the one the menu file names, else -More, else this window (VICTORY_ADAPTER, kept
# for the game below).
$adapter = if ($menu['VICTORY_ADAPTER']) { $menu['VICTORY_ADAPTER'] } elseif ($More.VICTORY_ADAPTER) { $More.VICTORY_ADAPTER } else { $env:VICTORY_ADAPTER }
$selectedCard = if ($checks -and (Get-Command Get-SelectedCard -ErrorAction SilentlyContinue)) { Get-SelectedCard $adapter } else { $null }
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
$vramUnder8500 = -not $NoCard8GB -and $cardMB -gt 0 -and $cardMB -lt $vram8gbBelowMB
$noDlss = $checks -and (Test-CardWithoutDlss $gpuName)
$intelCard = if ($checks -and (Get-Command Test-IntelCard -ErrorAction SilentlyContinue)) { Test-IntelCard $gpuName } else { [bool]($gpuName -and ($gpuName -match '\bIntel\b')) }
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
# and falls back to native AMD FSR 3 on stock RTX 20/30. On AMD RDNA 2/3/3.5/4 cards, `auto` and `fsr` upgrade
# to AMD PC FidelityFX FSR 4/3.1 (`fsr4`). On Intel cards, DLSS/DLSS-G/VFG are unavailable: `auto`/`dlss`/`vfg`
# route to PC FidelityFX FSR 3.1 upscaling and analytical FSR 3 frame generation (2X max), or MVFG if selected.
# NVIDIA VFG only ships Ada/Blackwell models, so `auto` never hijacks RTX 20/30 to VFG; explicit `-FgType vfg` / F1 stays available on NVIDIA.
$effectiveFgType = if ($amdFsr4 -and $FgType -in 'auto', 'fsr') { 'fsr4' }
    elseif ($intelCard -and $FgType -in 'auto', 'dlss', 'fsr4', 'vfg') { 'fsr' }
    else { $FgType }
$isMvfg = $effectiveFgType -in 'mvfg', 'vfg'
if ($amdFsr4 -and $FgType -eq 'fsr') {
    Write-Host 'AMD card: FSR 3 frame generation needs DLSS, which AMD cards do not have; FSR 4 is used.'
}
if ($intelCard -and $FgType -in 'dlss', 'vfg') {
    Write-Host 'Intel card: DLSS / NVIDIA VFG are unavailable; AMD FSR 3 (2X max) is used.'
}
$pcFsr = ($effectiveFgType -eq 'fsr4') -or ($intelCard -and -not $isMvfg)
if (($pcFsr -or ($intelCard -and $effectiveFgType -eq 'fsr')) -and $FrameGen -and $timesWanted -gt 2) {
    $timesWanted = 2
    Write-Host 'FSR: 2X MAX (capped from higher frame generation multiplier).'
}
$fgNo8gbCap = ($menu['VICTORY_FG_NO_8GB_CAP'] -eq '1') -or ($menu['XIAOHU_FG_NO_8GB_CAP'] -eq '1') `
    -or ($More -and ($More['VICTORY_FG_NO_8GB_CAP'] -eq '1' -or $More['XIAOHU_FG_NO_8GB_CAP'] -eq '1')) `
    -or ($env:VICTORY_FG_NO_8GB_CAP -eq '1') -or ($env:XIAOHU_FG_NO_8GB_CAP -eq '1')
if ($vramUnder8500 -and -not $fgNo8gbCap -and $FrameGen -and $timesWanted -gt 2) {
    $timesWanted = 2
    Write-Host "8 GB VRAM ($cardMB MB): frame generation capped at 2X max (prevents VRAM exhaustion and GPU reset; set VICTORY_FG_NO_8GB_CAP=1 to override)."
    if ($reportDetails) { $launchReasons += "8 GB VRAM ($cardMB MB): capped frame generation to 2X max." }
}
if ($checks) {
    $fx = Get-FsrDir $repo -IncludeUpscaler:($pcFsr -or $noDlss)
    if ($noDlss -or $pcFsr -or (-not $isMvfg -and ($FrameGen -or $FrameGenReady))) { Initialize-FsrFiles $gpuName $effectiveFgType $fx }
}
if ($amdCard -and -not $env:VICTORY_AMD_SIZE_HANDLE) { $settings.VICTORY_AMD_SIZE_HANDLE = '1' }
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
if (-not $SeriesS) {
    if ($Res -eq '1440') { $settings.VICTORY_NATIVE_1440P = '1' }
    elseif ($Res -eq '1080to1440') { $settings.VICTORY_RENDER_1080P = '1' }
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
}
if ($pcFsr) {
    if (-not $checks) {
        $fx = if ($env:VICTORY_FIDELITYFX_DIR) { $env:VICTORY_FIDELITYFX_DIR } else { Join-Path $repo 'amd-sdk\FidelityFX\bin' }
    }
    if (Test-Path -LiteralPath $fx) { $fx = (Resolve-Path -LiteralPath $fx).ProviderPath }
    $settings.VICTORY_PC_FSR = '1'; $settings.VICTORY_FIDELITYFX_DIR = $fx
    $settings.VICTORY_DLSS_MODE = if ($Dlss -eq 'off') { 'quality' } else { $Dlss }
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
        # Frame generation takes 1.5 to 2 GB of the card's memory, which the layer otherwise fills with textures up
        # to nine tenths of its budget (on a 12 GB card it then ran out: no generated frames). On from the start, it
        # is left a fifth of the budget; ready but off, a little less is held back.
        # With the idle sweep by the card's need (VICTORY_HOST_TEXTURE_SWEEP=0, above) 2x needs only a tenth: at 80
        # the card held 2.9-3.1 GB of textures and left 1 to 1.8 GB of its budget unused (the owner: "textures a
        # bit off"); at 90 it holds 3.9-4.2 GB, stays 1 GB under a 10.6 GB budget over 7 minutes (RTX 4070 12 GB,
        # Series S, his save), 2.00 frames shown per rendered throughout, fps and long frames the same.
        if ($settings.VICTORY_FRAMEGEN -eq '1') {
            # Frame generation kept on while a movie plays inside an upscaled scene: without it mode 3 had 0 presents
            # of the world with frame generation (an in-world movie kept it shut); with it 2x, 62-66 fps shown.
            $settings.VICTORY_MOVIE_GATE_SCENE = '1'
            $settings.VICTORY_TEXTURE_ROOM_PERCENT = if ($FrameGen -and $timesWanted -gt 2) { '74' } elseif ($FrameGen) { '90' } else { '86' }
            $settings.VICTORY_FRAMEGEN_ROOM_RESERVE = '1'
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
    if ($effectiveFgType -in 'fsr', 'fsr4') { $settings.Remove('VICTORY_FRAMEGEN') }
    if (-not $settings.VICTORY_FRAMEGEN_X) { $settings.VICTORY_FRAMEGEN_X = if ($FrameGen) { [string]$timesWanted } else { '0' } }
    if (-not $settings.VICTORY_TEXTURE_ROOM_PERCENT) {
        $settings.VICTORY_TEXTURE_ROOM_PERCENT = if ($FrameGen) { '80' } else { '86' }
        $settings.VICTORY_FRAMEGEN_ROOM_RESERVE = '1'
    }
}
if ($isMvfg) {
    $settings.Remove('VICTORY_FRAMEGEN')
    $settings.Remove('VICTORY_FRAMEGEN_X')
    $settings.Remove('VICTORY_FSR_FRAMEGEN')
    $settings.XIAOHU_FRAME_GENERATOR = 'mvfg'
    $settings.XIAOHU_FRAME_GENERATION = if ($FrameGen) { "${timesWanted}x" } else { 'off' }
    $settings.VICTORY_VFG_X = if ($FrameGen) { [string]$timesWanted } else { '0' }
    if (-not $settings.VICTORY_TEXTURE_ROOM_PERCENT) {
        $settings.VICTORY_TEXTURE_ROOM_PERCENT = if ($FrameGen -and $timesWanted -gt 2) { '74' } else { '86' }
        $settings.VICTORY_FRAMEGEN_ROOM_RESERVE = '1'
    }
}
if ($FixedStep -and $fpsWanted -gt 0) {
    $settings.VICTORY_FRAME_INTERVAL_US = [string][int][math]::Round(1000000 / $fpsWanted)
}
elseif ($fpsWanted -ge 1000) {
    # Explicit uncapped request (> 60): no interval wait of ours, and the title told 59 so simulation steps cleanly.
    $settings.VICTORY_FRAME_INTERVAL_MS = '0'; $settings.VICTORY_TITLE_FPS = '59'
    if (-not $env:XIAOHU_FRAME_RATE) { $settings.XIAOHU_FRAME_RATE = 'uncapped' }
}
elseif ($fpsWanted -gt 60) {
    # Explicit high-FPS request (> 60): map to XIAOHU_FRAME_RATE and remove the lower interval wait.
    if (-not $env:XIAOHU_FRAME_RATE) { $settings.XIAOHU_FRAME_RATE = [string]$fpsWanted }
    $settings.VICTORY_FRAME_INTERVAL_MS = '0'
}
elseif ($fpsWanted -gt 0) {
    # Explicit <= 60 FPS cap (e.g. 30, 40, 60): map cleanly to XIAOHU_FRAME_RATE without forcing VICTORY_FRAME_INTERVAL_MS=0.
    if (-not $env:XIAOHU_FRAME_RATE) { $settings.XIAOHU_FRAME_RATE = [string]$fpsWanted }
}
if ($NoPictureFixes) { foreach ($k in 'VICTORY_BVH_MISS', 'VICTORY_NAN_SCRUB', 'VICTORY_NAN_SCRUB_ONE', 'VICTORY_NAN_SCRUB_ONE_AS', 'VICTORY_BVH_MISS_SHADE') { $settings.Remove($k) } }
elseif ($PictureFixes) {
    $settings.VICTORY_BVH_MISS = '1'
    $settings.VICTORY_NAN_SCRUB = '1'
    $settings.VICTORY_NAN_SCRUB_ONE = '7684dd778f02c82f,768b3b09838ccf17'
    $settings.VICTORY_NAN_SCRUB_ONE_AS = 'finite'
}
if ($LowWaterLight) { $settings.VICTORY_WATER_LIGHT = '0' }
$cardSmall = $cardMB -gt 0 -and $cardMB -lt $card8BelowMB
$card8On = -not $NoCard8GB -and ($Card8GB -or $cardSmall)
$card8How = if ($NoCard8GB) { '(-NoCard8GB)' } elseif ($Card8GB) { '(asked with -Card8GB)' } else { '(-NoCard8GB turns it off)' }
if ($card8On -and $card8.Count -eq 0) { $card8How += '; no switches in it yet' }
if ($card8On) { Set-Card8Settings $settings $card8 }
$fgOn = Test-Ram16FgOn $settings $noDlss $pcFsr
# Preserve 512 MB VRAM headroom whenever Frame Generation is ON on 8 GB cards (even outside Mode 16).
if ($card8On -and $fgOn) {
    $settings.VICTORY_TEXTURE_KEEP_FREE_MB = '512'
}
# 10 GB VRAM tier (10,000..10,500 MB dedicated, e.g. RTX 3080 10 GB with ~8.5-9.3 GB live DXGI budget):
# strictly leaves 12 GB+ cards (e.g. RTX 4070 12,010 MB) 100% untouched.
$card10On = -not $NoCard8GB -and -not $card8On -and $cardMB -ge $card8BelowMB -and $cardMB -le 10500
if ($card10On) {
    Set-Card10Settings $settings $fgOn
    Write-Host "10 GB VRAM profile is on ($cardMB MB VRAM: room=$($settings.VICTORY_TEXTURE_ROOM_PERCENT)%, keep_free=$($settings.VICTORY_TEXTURE_KEEP_FREE_MB) MB, VRAM_TIGHT=1; -NoCard8GB turns it off)."
    if ($reportDetails) { $launchReasons += "10 GB VRAM profile on ($cardMB MB VRAM)." }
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
# Disable VICTORY_WINDOWS_UNPOOLED automatically on <8.5 GB VRAM cards (6 GB / 8 GB GPUs) to avoid
# thousands of MakeResident stalls; 10+/12+ GB cards stay untouched, and victory-settings.txt / -More still win.
if ($vramUnder8500) {
    $settings.VICTORY_WINDOWS_UNPOOLED = '0'
    if ($reportDetails) { $launchReasons += "8 GB VRAM ($cardMB MB): VICTORY_WINDOWS_UNPOOLED=0 (avoids MakeResident thrash)." }
}
if ($ram16On) {
    Set-Ram16Settings $settings $ram16Settings $cardMB $card8On $fgOn
    $ram16Room = if ($settings.VICTORY_TEXTURE_ROOM_PERCENT) { "$($settings.VICTORY_TEXTURE_ROOM_PERCENT)%" } else { 'auto' }
    Write-Host "The 16 GB RAM profile is on (Series S, adaptive VRAM/BAR balance: room=$ram16Room, bar=$($settings.VICTORY_WINDOWS_BAR_MB) MB, workers=$($settings.VICTORY_PIPELINE_WORKERS))."
    if ($reportDetails) { $launchReasons += '16 GB RAM profile on (-Ram16 / VICTORY_RAM16_PROFILE=1).' }
}
# Asked on a card not under the limit (or not read): said here; under it, the checks below say it.
if ($card8On -and -not $cardSmall) { Write-Host "The 8 GB profile is on $card8How." }
# The checks before the game loads (scripts\launch-checks.ps1): a line for each thing wrong, none when all is well.
$checkLines = @()
$checkRead = ''
$readings = $null
if ($checks) {
    $gameDir = try { Split-Path -Parent (Resolve-Path -LiteralPath $Exe -ErrorAction Stop).ProviderPath } catch { '' }
    $cacheNamed = if ($menu['VICTORY_CACHE_DIR']) { $menu['VICTORY_CACHE_DIR'] } elseif ($More.VICTORY_CACHE_DIR) { $More.VICTORY_CACHE_DIR } else { $env:VICTORY_CACHE_DIR }
    try {
        $readings = Get-LaunchReadings $gameDir (Get-CacheDir $cacheNamed $repo)
        if (Get-Command Get-NvidiaDriverAdvice -ErrorAction SilentlyContinue) {
            $gpuDrv = if ($selectedCard) { [string]$selectedCard.DriverVersion } else { '' }
            $readings.DriverAdvice = Get-NvidiaDriverAdvice $readings.WindowsBuild $gpuName $gpuDrv
        }
        $checkLines = @(Format-LaunchChecks $readings ($FrameGen -and $effectiveFgType -notin 'fsr', 'fsr4', 'mvfg', 'vfg') $cardMB $card8On $card8How)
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
        if (-not $cacheNamed) { $cacheNamed = if ($menu['VICTORY_CACHE_DIR']) { $menu['VICTORY_CACHE_DIR'] } elseif ($More.VICTORY_CACHE_DIR) { $More.VICTORY_CACHE_DIR } else { $env:VICTORY_CACHE_DIR } }
        $cacheDir = Get-CacheDir $cacheNamed $repo
        if ($cacheDir) { $libDir = Join-Path $cacheDir 'pipelines' }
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
$smallRamWindows = $false
$smallRamRequest = if ($menu.Contains('VICTORY_SMALL_RAM_WINDOWS')) { $menu['VICTORY_SMALL_RAM_WINDOWS'] }
    elseif ($menu.Contains('XIAOHU_SMALL_RAM_WINDOWS')) { $menu['XIAOHU_SMALL_RAM_WINDOWS'] }
    elseif ($env:VICTORY_SMALL_RAM_WINDOWS) { $env:VICTORY_SMALL_RAM_WINDOWS }
    else { $env:XIAOHU_SMALL_RAM_WINDOWS }
if ($checks -and -not $NoSmallRamWindows -and $smallRamRequest -eq '1') {
    $ramGiB = $readings.RamMB / 1024
    if (-not $ramGiB) {
        try { $ramGiB = (Get-CimInstance Win32_ComputerSystem -OperationTimeoutSec 3 -ErrorAction Stop).TotalPhysicalMemory / 1GB } catch { }
    }
    $smallRamWindows = Test-SmallRamWindows $ramGiB
    if ($smallRamWindows) {
        $settings.VICTORY_WINDOW_KB = '1024'
        $settings.VICTORY_WINDOW_TAILS = '1'
        # Without VICTORY_WINDOWS_UNPOOLED=1, <=4 MiB windows land in 64 MiB shared blocks and
        # fragment shared GPU RAM upward (shadow.rs:617), except on <8.5 GB VRAM cards where
        # unpooled small windows trigger MakeResident thrash stalls. Pair with LOOSE_READ + STREAM_BOUND.
        if (-not $vramUnder8500) { $settings.VICTORY_WINDOWS_UNPOOLED = '1' }
        $settings.VICTORY_LOOSE_READ = '1'
        $settings.VICTORY_STREAM_BOUND = '1'
    }
}
$null = Set-RenderScaleSetting $settings $RenderScale $menu $explicitDlssOff
Join-Settings $settings $menu $More
Resolve-UpscalerSettings $settings $More ([bool]$pcFsr) $Dlss "$env:XIAOHU_UPSCALER"
$xessNote = Get-XessMissingNote $settings "$env:XIAOHU_UPSCALER" @($settings['XIAOHU_XESS_PATH'], $settings['VICTORY_XESS_PATH'],
    $env:XIAOHU_XESS_PATH, $env:VICTORY_XESS_PATH, $env:XIAOHU_XESS_DIR, $env:VICTORY_XESS_DIR,
    $repo, (Join-Path $repo 'xess'), (Join-Path $repo 'target\release')) $(if ($pcFsr) { 'AMD FSR' } else { 'DLSS or AMD FSR' })
if ($xessNote) {
    Write-Host $xessNote
    $launchReasons += $xessNote
}
Resolve-ReflexSettings $settings $menu $More
Clear-ShadowedXiaohuSettings $settings $menu $More ([bool]$FixedStep) $fpsWanted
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
$mnkHome = if ($settings['VICTORY_HOME']) { $settings['VICTORY_HOME'] } elseif ($env:VICTORY_HOME) { $env:VICTORY_HOME } else { Join-Path $env:LOCALAPPDATA 'victory' }
$mnkFile = Join-Path $mnkHome 'bindings.ini'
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
        if (-not (Test-Path -LiteralPath $mnkFile -PathType Leaf)) {
            try {
                New-Item -ItemType Directory -Force $mnkHome | Out-Null
                $repoBindings = Join-Path $repo 'bindings.ini'
                if (Test-Path -LiteralPath $repoBindings -PathType Leaf) {
                    Copy-Item -LiteralPath $repoBindings -Destination $mnkFile -Force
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
                    $mnkTmp = "$mnkFile.$PID.tmp"
                    try {
                        $mnkBytes = (New-Object Text.UTF8Encoding($false)).GetBytes($defaultBindings + "`r`n")
                        $mnkFs = New-Object IO.FileStream($mnkTmp, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
                        try { $mnkFs.Write($mnkBytes, 0, $mnkBytes.Length); $mnkFs.Flush($true) } finally { $mnkFs.Dispose() }
                        [IO.File]::Move($mnkTmp, $mnkFile)
                    } finally {
                        if (Test-Path -LiteralPath $mnkTmp -PathType Leaf) { Remove-Item -LiteralPath $mnkTmp -Force -ErrorAction SilentlyContinue }
                    }
                }
            } catch { }
        }
        if (Test-Path -LiteralPath $mnkFile -PathType Leaf) {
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
        Join-Path $mnkHome 'controls.txt'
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
if ($effectiveFgType -in 'dlss', 'fsr' -and -not ($More -and $More.ContainsKey('VICTORY_VFG_X'))) {
    $settings.Remove('VICTORY_VFG_X')
}
# MFG Unlocker external DLL (opt-in, RTX 20/30 only): RTX 40/50 use the built-in unlocker without downloading an external DLL.
$isAdaOrBlackwell = $gpuName -match '(?i)RTX\s*[45]0\d\d|\bAda\b|\bBlackwell\b|\bL40'
if (($settings.VICTORY_MFG_UNLOCKER -eq '1' -or $settings.XIAOHU_MFG_UNLOCKER -eq '1') -and $settings.VICTORY_DLSS -eq '1' -and -not $settings.VICTORY_MFG_UNLOCKER_DLL -and -not $isAdaOrBlackwell) {
    $mfgHome = if ($env:VICTORY_HOME) { $env:VICTORY_HOME } else { Join-Path $env:LOCALAPPDATA 'victory' }
    $mfgDir = Join-Path $mfgHome 'mfg-unlocker'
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
Merge-AmdGlassLeaveOut $settings ([bool]$amdCard) "$env:XIAOHU_LEAVE_OUT" "$env:XIAOHU_AMD_GLASS_PREPASS" "$env:VICTORY_AMD_GLASS_PREPASS"
if ($smallRamWindows) {
    $grid = if ($settings.VICTORY_WINDOW_KB) { $settings.VICTORY_WINDOW_KB } else { 'default' }
    $tails = if ($settings.VICTORY_WINDOW_TAILS) { $settings.VICTORY_WINDOW_TAILS } else { 'default' }
    $unpooled = if ($settings.VICTORY_WINDOWS_UNPOOLED) { $settings.VICTORY_WINDOWS_UNPOOLED } else { 'default' }
    $looseRead = if ($settings.VICTORY_LOOSE_READ) { $settings.VICTORY_LOOSE_READ } else { 'default' }
    $streamBound = if ($settings.VICTORY_STREAM_BOUND) { $settings.VICTORY_STREAM_BOUND } else { 'default' }
    $reach = if ($settings.VICTORY_WINDOW_REACH_KB) { $settings.VICTORY_WINDOW_REACH_KB } else { 'default' }
    $checkLines += "Small-RAM windows selected for $([math]::Round($ramGiB, 2)) GiB RAM. Grid (KiB)=$grid, tails=$tails, unpooled=$unpooled, loose_read=$looseRead, stream_bound=$streamBound, extra mesh reach (KiB)=$reach. -NoSmallRamWindows skips this profile."
}
foreach ($line in $checkLines) { Write-Host $line }
if ($noDlss -and -not $pcFsr) {
    foreach ($key in 'VICTORY_DLSS', 'VICTORY_FRAMEGEN', 'VICTORY_FSR_FRAMEGEN', 'VICTORY_NATIVE_1440P', 'VICTORY_RENDER_1080P') {
        $settings.Remove($key)
    }
    if (-not ($More -and $More.ContainsKey('XIAOHU_FRAMEGEN'))) { $settings.Remove('XIAOHU_FRAMEGEN') }
}
if ($pcFsr) {
    foreach ($key in 'VICTORY_DLSS', 'VICTORY_FRAMEGEN') {
        $settings.Remove($key)
    }
    if (-not ($More -and $More.ContainsKey('XIAOHU_FRAMEGEN'))) { $settings.Remove('XIAOHU_FRAMEGEN') }
    if (-not ($More -and $More.ContainsKey('VICTORY_VFG_X'))) {
        $settings.Remove('VICTORY_VFG_X')
    }
}
if ($isMvfg -and $settings.VICTORY_DLSS -ne '1') {
    if (-not $SeriesS) { Write-Host 'MVFG without DLSS uses the Series S profile with FSR upscaling.' }
    $SeriesS = $true
    $settings.Remove('VICTORY_NATIVE_1440P')
    $settings.Remove('VICTORY_RENDER_1080P')
    if (-not $settings['XIAOHU_UPSCALER'] -and -not $env:XIAOHU_UPSCALER -and -not $hasIntelXess) {
        $settings['XIAOHU_UPSCALER'] = 'fsr'
    }
}
$console = if ($SeriesS) { 'series-s' } else { 'series-x' }
# For the menu: what it shows as the current choices, where it saves, and how it starts the game again
# (VICTORY_MENU_ARGS below, once the game's path is whole).
$settings.VICTORY_MENU_CONSOLE = $console
$settings.VICTORY_MENU_RES = $Res
$settings.VICTORY_MENU_DLSS = if ($settings.VICTORY_DLSS -eq '1') { $Dlss } elseif ($settings.VICTORY_PC_FSR -eq '1') { if ($Dlss -eq 'off') { 'quality' } else { $Dlss } } else { 'off' }
$settings.VICTORY_MENU_FRAMEGEN = if ($isMvfg) {
    if ($FrameGen) { [string]$timesWanted } else { '0' }
} elseif ($settings.VICTORY_FRAMEGEN -eq '1' -or $settings.VICTORY_FSR_FRAMEGEN -in '1', '4') {
    [string]$settings.VICTORY_FRAMEGEN_X
} else {
    '0'
}
$settings.VICTORY_MENU_FG_TYPE = if ($isMvfg) { 'mvfg' } elseif ($pcFsr) { 'fsr4' } else { $FgType }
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
# Auto-raise NVIDIA's default 512 MiB driver shader heap to 2048 MiB once before launching (prevents 0x887A0005 crashes).
# Skipped on non-NVIDIA GPUs, when already >= 1024 MiB, on -PreloadOnly, on F1 restarts, or if VICTORY_NO_NV_HEAP_AUTO=1.
if (-not $PreloadOnly -and -not $menuRestart -and $checks `
    -and $settings['VICTORY_NO_NV_HEAP_AUTO'] -ne '1' -and $env:VICTORY_NO_NV_HEAP_AUTO -ne '1' `
    -and (Get-Command Get-NvidiaShaderHeapStatus -ErrorAction SilentlyContinue)) {
    try {
        $nvHeap = Get-NvidiaShaderHeapStatus -VictoryExe $victory -GpuName $gpuName
        if ($nvHeap -and $nvHeap.NeedsFix) {
            if ($nvHeap.CanAutoFix) {
                $nvFixScript = Join-Path $PSScriptRoot 'fix-nvidia-shader-heap.ps1'
                if (Test-Path -LiteralPath $nvFixScript -PathType Leaf) {
                    Write-Host 'NVIDIA shader heap is at default 512 MiB (can cause 0x887A0005 crashes). Requesting one-time UAC approval to raise it to 2048 MiB...'
                    & $nvFixScript -MB 2048 -Exe $victory -NoPause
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
$localAppData = if ($env:LOCALAPPDATA) { $env:LOCALAPPDATA } else { [Environment]::GetFolderPath('LocalApplicationData') }
$victoryHome = if ($settings['VICTORY_HOME']) { $settings['VICTORY_HOME'] } elseif ($env:VICTORY_HOME) { $env:VICTORY_HOME } elseif ($localAppData) { Join-Path $localAppData 'victory' } else { '' }
if (-not $settings['XIAOHU_GAME_DIR'] -and -not $env:XIAOHU_GAME_DIR) { $settings['XIAOHU_GAME_DIR'] = $exeParentDir }
if (-not $settings['XIAOHU_DATA_DIR'] -and -not $env:XIAOHU_DATA_DIR) {
    if ($settings['VICTORY_DATA_DIR']) { $settings['XIAOHU_DATA_DIR'] = $settings['VICTORY_DATA_DIR'] }
    elseif ($env:VICTORY_DATA_DIR) { $settings['XIAOHU_DATA_DIR'] = $env:VICTORY_DATA_DIR }
    elseif ($victoryHome) { $settings['XIAOHU_DATA_DIR'] = Join-Path $victoryHome 'data' }
}
if (-not $settings['XIAOHU_CACHE_DIR'] -and -not $env:XIAOHU_CACHE_DIR) {
    if ($settings['VICTORY_CACHE_DIR']) { $settings['XIAOHU_CACHE_DIR'] = $settings['VICTORY_CACHE_DIR'] }
    elseif ($env:VICTORY_CACHE_DIR) { $settings['XIAOHU_CACHE_DIR'] = $env:VICTORY_CACHE_DIR }
    elseif ($victoryHome) { $settings['XIAOHU_CACHE_DIR'] = Join-Path $victoryHome 'cache' }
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
if (-not $ArchivePrepare -and ($ram16On -or $ram16AutoOn -or $logicalThreads -le 12) -and -not $settings['XIAOHU_PRELOAD_THREADS'] -and -not $env:XIAOHU_PRELOAD_THREADS) {
    $settings['XIAOHU_PRELOAD_THREADS'] = if ($settings['VICTORY_PIPELINE_WORKERS']) { $settings['VICTORY_PIPELINE_WORKERS'] } else { '4' }
}
# These worker counts keep processors free for the running game. An offline shader build (preload) has the PC to
# itself and chooses its own count, unless the player named one (22 Dec 2026: 4 workers built on every 6-core PC).
$workerNames = 'XIAOHU_PIPELINE_WORKERS', 'VICTORY_PIPELINE_WORKERS', 'XIAOHU_PRELOAD_THREADS', 'VICTORY_PRELOAD_THREADS', 'XIAOHU_PRELOAD_CPU', 'VICTORY_PRELOAD_CPU'
$launcherMore = $More -and "$($More['XIAOHU_WORKERS_BY_LAUNCHER'])" -eq '1'
$launcherEnv = "$env:XIAOHU_WORKERS_BY_LAUNCHER" -eq '1'
$workersNamed = @($workerNames | Where-Object {
        "$($menu[$_])".Trim() -or
        ($More -and -not $launcherMore -and "$($More[$_])".Trim()) -or
        (-not $launcherEnv -and "$([Environment]::GetEnvironmentVariable($_))".Trim())
    }).Count -gt 0
$settings['XIAOHU_WORKERS_BY_LAUNCHER'] = if ($workersNamed) { '0' } else { '1' }
if ($ArchivePrepare) {
    # Optional ahead-of-time shader preparation: compile the ~8.6k common + first-use set from shaders.rpf
    # without starting the game; never alter victory-settings.txt or default launches.
    $settings['XIAOHU_ARCHIVE_PRECOMPILE'] = '1'
    $settings['XIAOHU_FIRST_USE_MANIFEST'] = '1'
    $settings['VICTORY_PRELOAD_USED'] = '1'
    $settings['XIAOHU_PRELOAD_USED'] = '1'
}
if (($ram16On -or $ram16AutoOn) -and -not $settings['XIAOHU_DSTORAGE_STAGING_MB'] -and -not $env:XIAOHU_DSTORAGE_STAGING_MB) {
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
if ($card12On -and ($settings['XIAOHU_HW_RT'] -eq '1' -or $settings['VICTORY_HW_RT'] -eq '1' -or $env:XIAOHU_HW_RT -eq '1' -or $env:VICTORY_HW_RT -eq '1')) {
    Write-Host '12 GB profile note: Series X + Ray Tracing adds ~470 MB of RT acceleration structures and may exceed a 10-10.8 GB Windows VRAM budget. If you see stutter or VRAM warnings, turn Ray Tracing off or switch to Mode 3 (Series S).'
    $launchReasons += '12 GB profile note: Series X + Ray Tracing may exceed a 10-10.8 GB budget (turn RT off or use Mode 3 if VRAM is tight)'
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
# Distinguish heavy DLSS-G (RTX 40/50 or MFG Unlocker) from lightweight FSR 3 frame generation
# so 6 GB / 8 GB cards running FSR 3 are not over-clamped by DLSS-G's -512 MB deduction.
$isHeavyDlssG = $fgOn -and ($settings.VICTORY_FRAMEGEN -eq '1') -and ($effectiveFgType -notin 'fsr', 'fsr4', 'mvfg', 'vfg') -and (
    ($effectiveFgType -eq 'dlss') -or ($settings.VICTORY_MFG_UNLOCKER -eq '1') -or ($settings.XIAOHU_MFG_UNLOCKER -eq '1') -or (-not ($checks -and (Test-NeedsFsrFiles $gpuName $effectiveFgType)))
)
$isFsrFg = $fgOn -and -not $isHeavyDlssG -and ($effectiveFgType -notin 'mvfg', 'vfg')
if ($cbExplicit -and [int]::TryParse("$cbExplicit".Trim(), [ref]$cbParsed) -and $cbParsed -gt 0) {
    $cardBudgetMB = $cbParsed
} elseif ($cardMB -gt 0 -and $cardMB -lt 1024) {
    # Intel/AMD UMA iGPU (e.g. 128 MB dedicated): never pass --card-budget 112 (which makes
    # cardmem::target() == 0); omit --card-budget so DXGI's shared UMA budget applies cleanly.
    $cardBudgetMB = $null
} elseif ($card8On) {
    if ($cardMB -ge 1024 -and $cardMB -lt $card8BelowMB) {
        $cb = [int64][math]::Floor($cardMB * 7 / 8)
        if ($isHeavyDlssG) {
            $cb = [math]::Max([int64]4096, $cb - 512)
        } elseif ($isFsrFg) {
            $fsrFloor = if ($cardMB -ge 5800) { [int64]5400 } else { [int64]3072 }
            $cb = [math]::Max($fsrFloor, $cb - 128)
            if ($cb -gt $cardMB) { $cb = $cardMB }
        }
        $cardBudgetMB = [int]$cb
    } else {
        $cardBudgetMB = if ($isHeavyDlssG) { 6656 } else { 7168 }
    }
} elseif ($ram16On -and $cardMB -ge 1024 -and $cardMB -lt $card8BelowMB) {
    $cardBudgetMB = [int][math]::Floor($cardMB * 7 / 8)
}

# Switches left over in this window are cleared; path settings and the named card stay.
$paths = 'VICTORY_REPORT_DETAILS', 'VICTORY_RAM16_PROFILE', 'VICTORY_SMALL_RAM_WINDOWS', 'VICTORY_WARM_GRAPHICS_CAP', 'VICTORY_CONFIG', 'VICTORY_HOME', 'VICTORY_LOG', 'VICTORY_ADAPTER', 'VICTORY_GAME_DIR', 'VICTORY_CACHE_DIR', 'VICTORY_DATA_DIR', 'VICTORY_STREAMLINE_DIR', 'VICTORY_FIDELITYFX_DIR', 'VICTORY_VFG_RUNTIME', 'VICTORY_FG_NO_8GB_CAP', 'VICTORY_HW_RT', 'VICTORY_HW_RT_DEFAULT', 'VICTORY_HW_RT_FORCE_RTX50', 'VICTORY_CARD_BUDGET', 'VICTORY_SIMULATE_VRAM_MB'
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
        $k = Get-ShaderKey -VictoryExe $ExePath -SettingsFile $SettingsPath -Repo $repo -CacheDir (Split-Path -Parent $LibFolder)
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
            & $victory @preloadArgs 2>&1 | ForEach-Object { $line = "$_"; Write-RunLog "# preload: $line"; if ($sbLog) { Write-ShaderBuildLogLine -Logger $sbLog -RawLine $line }; $line }
            $preloadCode = $LASTEXITCODE
        } finally {
            if ($sbLog -and -not $sbLog.Closed) { Complete-ShaderBuildLog -Logger $sbLog -ExitCode $preloadCode -CancelRequested ($preloadCode -eq 130) }
        }
        $hasCreatedList = $libDir -and (Test-Path -LiteralPath (Join-Path $libDir 'created-pipelines.bin') -PathType Leaf)
        if ($preloadCode -eq 0 -and ($hasCreatedList -or $ArchivePrepare)) { Save-PreloadedShaderStamp $victory $menuFile $libDir }
        $how = if ($preloadCode -eq 0) { 'done' } elseif ($preloadCode -eq 130) { 'canceled (partial cache kept)' } else { "ended with code $preloadCode" }
        $said = 'Preload {0} after {1:N1} min.' -f $how, ((Get-Date) - $began).TotalMinutes
        Write-RunLog "# $said"; Write-Host $said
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
            & $victory @preloadArgs 2>&1 | ForEach-Object { $line = "$_"; Write-RunLog "# preload: $line"; if ($sbLog) { Write-ShaderBuildLogLine -Logger $sbLog -RawLine $line }; $line }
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
        $pbStatus = Get-ShaderCacheStatus -Repo $repo -SettingsFile $menuFile -CacheNamed $pbCacheDir -VictoryExe $victory
        $pbSaved = Get-SavedPrebuildChoice $repo
        $pbDec = Resolve-PrebuildDecision $pbStatus $pbSaved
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
                    & $victory @runPreloadArgs 2>&1 | ForEach-Object { $line = "$_"; Write-RunLog "# preload: $line"; if ($sbLog) { Write-ShaderBuildLogLine -Logger $sbLog -RawLine $line }; $line }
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
                    Write-RunLog "# preload: failed with code $preloadCode"
                    Close-RunLog
                    exit $preloadCode
                }
                Save-PreloadedShaderStamp $victory $menuFile $libDir
                $said = 'Shaders built in {0:N1} min. Starting the game...' -f ((Get-Date) - $began).TotalMinutes
                Write-RunLog "# $said"; Write-Host $said
            } elseif ($wantAll) {
                Write-Host 'First start on this install: building all shaders while the game loads at the menu.'
                $env:VICTORY_TWO_TIER = '0'
                $env:XIAOHU_TWO_TIER = '0'
            } else {
                Write-Host 'First start on this install: building common shaders while the game loads at the menu.'
            }
        } elseif ($pbAction -eq 'launch_now') {
            if (-not $pbHasListed) {
                $env:XIAOHU_COMMON_PIPELINES = 'off'
                $env:VICTORY_COMMON_PIPELINES = 'off'
            }
        }
    }
    elseif ($prebuildHandled) {
        $pbHasListed = $libDir -and (Test-Path -LiteralPath (Join-Path $libDir 'created-pipelines.bin') -PathType Leaf)
        if (-not $pbHasListed) {
            if ($prebuildMode -eq 'all') {
                $env:VICTORY_TWO_TIER = '0'
                $env:XIAOHU_TWO_TIER = '0'
            } elseif ($prebuildMode -eq 'now') {
                $env:XIAOHU_COMMON_PIPELINES = 'off'
                $env:VICTORY_COMMON_PIPELINES = 'off'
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
    & $victory @runArgs 2>&1 | ForEach-Object { $line = "$_"; Write-RunLog $line; $line }
    $code = $LASTEXITCODE
    if ($reportDetails) { Write-RunLog "# xiaohu exit code: $code" }
    if ($libDir -and (Test-Path -LiteralPath (Join-Path $libDir 'created-pipelines.bin') -PathType Leaf) -and (Test-Path -LiteralPath (Join-Path $libDir 'blobs') -PathType Container)) {
        Save-PreloadedShaderStamp $victory $menuFile $libDir
    }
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
