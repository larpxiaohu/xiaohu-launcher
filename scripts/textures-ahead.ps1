# Optional pre-unpacking of Native textures ("Prepare textures"), off by default.
# Loaded by launcher-gui.ps1. Pure ASCII; works in Windows PowerShell 5.1 and PowerShell 7.
#
# Contract with X1's `xiaohu-native textures-ahead` (patches\n430\TX\CONTRACT-X1.md):
#   xiaohu-native.exe textures-ahead "<game exe>" --gb <1..1000>   (sized limit, slider 10..135 GB)
#   xiaohu-native.exe textures-ahead "<game exe>" --everything     (Everything, ~139 GB, refused on HDD)
#   xiaohu-native.exe textures-ahead "<game exe>" --state [--gb N | --everything]
#   xiaohu-native.exe textures-ahead "<game exe>" --check
#   xiaohu-native.exe textures-ahead "<game exe>" --delete
#   Stdout: one UTF-8 JSON object per line (`ahead`: state|looking|step|helps|checked|stopped|done|failed).
#   Exit codes: 0 = done, 3 = stopped (can go on), 1 = failed.
#   Stop: write empty file `stop` into the folder reported by `state` (<cache_dir>\textures-ahead\stop).
#   Game opt-in: pass XIAOHU_NATIVE_TEXTURES_AHEAD=1 to `run` ONLY when the player turned it on and --state is part/ready.
#   Without the button, nothing runs, no thread starts, no memory is kept, and no file is created.

# One-line release switch: set to $false to hide the "Prepare textures" tile and leave XIAOHU_NATIVE_TEXTURES_AHEAD unset (Delete stays reachable if data exists).
$script:TexturesAheadOffered = $true
# One-line world switch: set to $false to hide the world tick and leave --world and world env vars unset.
$script:TexturesAheadWorld = $true
# One-line switch for "Less room" (the same pieces, packed on the drive): how many GB "Everything" takes that way, as MEASURED on the game's own textures (the test what_packing_gives, or
# one preparing with XIAOHU_NATIVE_TEXTURES_AHEAD_PACKED=1). 0: nobody has measured it, and the choice is not there.
$script:TexturesAheadPackedAllGB = 0
# One-line recommendation switch: 'everything' (Everything if >= 170 GB free, else largest of 30/20/10), '30' / '20' / '10' (that size at most), or 'none' (no mark, starts at 10 GB, "Try it on your PC.").
# ('none' until a run on a small processor or a SATA drive has shown a gain: offered to everybody with an SSD, advised to nobody.)
$script:TexturesAheadRecommend = 'none'
# One-line audience switch for the first-PLAY question: 'all' (everyone eligible), 'weak' (processors with 8 threads or less, or 6 cores or less), or 'none' (never ask at PLAY).
$script:TexturesAheadAskFor = 'none'

$script:TexturesAheadChoices = @(10, 20, 30)
$script:TexturesAheadMinGB = 1
$script:TexturesAheadMaxGB = 1000
$script:TexturesAheadSliderMinGB = 10
$script:TexturesAheadSliderMaxGB = 135
$script:TexturesAheadSliderStepGB = 5
$script:TexturesAheadEverythingApproxGB = 139
$script:TexturesAheadEverythingMinFreeGB = 170
$script:TexturesAheadConfirmOverGB = 100
$script:TexturesAheadKeepFreeGB = 20
$script:TexturesAheadWorldChoices = @(25, 50)
$script:TexturesAheadWorldDefaultGB = 25
$script:TexturesAheadWorldMinGB = 1
$script:TexturesAheadWorldMaxGB = 250
$script:TexturesAheadTotalMaxGB = 250
$script:TexturesAheadModeKey = 'textures_ahead_mode'
$script:TexturesAheadGbKey = 'textures_ahead_gb'
$script:TexturesAheadOnKey = 'textures_ahead_on'
$script:TexturesAheadAskedKey = 'textures_ahead_asked'
$script:TexturesAheadWorldKey = 'textures_ahead_world'
$script:TexturesAheadWorldGbKey = 'textures_ahead_world_gb'
$script:TexturesAheadPackedKey = 'textures_ahead_packed'
$script:TexturesAheadHelpsThreshold = 0.80

# Builds the 27 slider stops: 10, 15, ..., 135 GB (indices 0..25) plus Everything (index 26).
function Get-TexturesAheadSliderStops([int]$EverythingGB = 0) {
    $allGB = if ($EverythingGB -gt 0) { $EverythingGB } else { [int]$script:TexturesAheadEverythingApproxGB }
    $stops = New-Object System.Collections.ArrayList
    $idx = 0
    for ($gb = [int]$script:TexturesAheadSliderMinGB; $gb -le [int]$script:TexturesAheadSliderMaxGB; $gb += [int]$script:TexturesAheadSliderStepGB) {
        [void]$stops.Add(@{ Index = $idx; Mode = 'recommended'; SizeGB = $gb; IsEverything = $false })
        $idx++
    }
    [void]$stops.Add(@{ Index = $idx; Mode = 'everything'; SizeGB = $allGB; IsEverything = $true })
    return @($stops)
}

# English fallbacks matching launcher.tx.* in locales\en.json (ASCII only).
# No promise of higher FPS: honestly explains who benefits (slower CPUs with the game on an SSD).
$script:TexturesAheadEnglish = @{
    cap              = 'PREPARE TEXTURES (NATIVE)'
    title            = 'Prepare textures ahead of time (optional)'
    about            = 'Unpacks textures ahead of time into Native''s cache, taking part of the work off your processor. Models, map and collision are unpacked in play, most of all in fast driving; the tick for the world below prepares part of them too. Meant for slower processors with the game on an SSD; no fps promise. Optional and off by default; game files are only read.'
    choice_all_rec   = 'Everything (recommended)'
    choice_all       = 'Everything'
    choice_most      = 'The most needed'
    size_label       = 'Size limit:'
    size_gb          = '{0} GB'
    rec_hint         = 'Unpacks the {0} GB of textures needed most. The time left is shown once it runs.'
    all_hint         = 'Unpacks the 46 main texture pools (about {0} GB; models, map and collision are still unpacked in play). The time left is shown once it runs.'
    all_confirm_ask  = 'This will prepare about {0} GB of textures (over 100 GB) and keeps 20 GB free on the drive. The time left is shown once it runs; you can pause or delete anytime. Start now?'
    all_confirm_yes  = 'Yes, start ({0} GB)'
    all_confirm_no   = 'Cancel'
    slider_name      = 'Prepare textures size'
    slider_gb        = 'Size: {0} GB'
    slider_gb_rec    = 'Size: {0} GB (Recommended)'
    slider_all       = 'Size: Everything (about {0} GB)'
    slider_all_rec   = 'Size: Everything (about {0} GB, Recommended)'
    slider_min       = '10 GB'
    slider_max_all   = 'Everything (~{0} GB)'
    slider_max_gb    = '{0} GB max'
    slider_rec_mark  = 'Recommended: {0}'
    btn_use_rec      = 'Use recommended'
    slider_most_line = 'The textures you need most come first. The time left is shown once it runs.'
    slider_all_line  = 'Every texture of the game. The time left is shown once it runs.'
    slider_try_pc    = 'Try it on your PC.'
    slider_room_line = 'Takes about {0} GB  |  About {1} GB left free on {2} (keeps 20 GB free)'
    slider_cap_line  = 'Slider stops at {0} GB so {1} keeps 20 GB free.'
    shrink_hint      = 'You already have {0} GB prepared. Nothing is deleted unless you click Shrink.'
    btn_shrink       = 'Shrink to {0} GB'
    shrink_confirm_ask = 'You already have {0} GB prepared. Shrinking to {1} GB deletes about {2} GB of prepared textures. Shrink now?'
    shrink_confirm_yes = 'Yes, shrink to {0} GB'
    space_line       = 'Prepared: {0} GB  |  Drive {1}: {2} GB free (keeps 20 GB free)'
    space_need       = 'Prepared: {0} GB  |  Needs {1} GB more  |  Drive {2}: {3} GB free (keeps 20 GB free)'
    space_unknown    = 'Prepared: {0} GB  |  Free drive space unknown'
    pill_off         = 'OFF'
    pill_ready       = 'READY'
    pill_paused      = 'PAUSED'
    pill_old         = 'OUTDATED'
    pill_running     = 'PREPARING'
    pill_stopping    = 'PAUSING'
    pill_full        = 'DRIVE FULL'
    pill_hdd         = 'HDD'
    pill_error       = 'STOPPED'
    btn_start        = 'Prepare textures'
    btn_continue     = 'Continue'
    btn_renew        = 'Renew'
    btn_done         = 'Done'
    btn_stop         = 'Pause'
    btn_stopping     = 'Pausing...'
    btn_delete       = 'Delete prepared textures'
    prog_look        = 'Scanning texture pools ({0} of {1})...'
    prog_start       = 'Starting texture preparation...'
    prog_step        = '{0} / {1} GB  |  {2} pieces  |  {3} MB/s  |  {4} left  |  {5} GB free'
    prog_done        = 'Prepared {0} GB ({1} pieces) in {2}. Native uses it on the next start.'
    prog_renew       = 'Ready ({0} GB). Since then the game asked for {1} GB more - click Renew to add them.'
    prog_more        = 'Ready: {0} GB. What is chosen now needs {1} GB more.'
    prog_paused      = 'Paused at {0} / {1} GB. What is done stays usable; click Continue later to finish.'
    prog_old         = 'The game or texture format changed since these {0} GB were prepared, so Native ignores them. Click Prepare textures to rebuild or Delete to free the space.'
    upd_part         = 'After an update of the game {0} of {1} GB are still good. Renew makes only what is missing ({2} GB).'
    upd_old          = 'After an update of the game only {0} of {1} GB are still good. That is too little to go on with, so Renew makes all of it anew.'
    warn_hdd         = 'This cache drive is a hard disk (HDD). Preparing textures is not offered on a hard disk because it takes too long and does not help HDD read times.'
    warn_unknown_drive = 'We could not tell whether this drive is an SSD. On a hard disk, prepared textures can make the game slower.'
    play_sub         = 'Do this once before you play: takes work off your processor. About {0} GB, or less if you like.'
    play_sub_none    = 'Optional: try it on your PC.'
    play_running     = 'Preparing ... {0} %'
    play_ready       = 'Textures ready'
    ask_title        = 'Prepare textures first?'
    ask_body         = 'Your PC can do part of the work now, so it has less to do while you play. You can stop any time.'
    ask_prep         = 'Prepare first'
    ask_play         = 'Play now'
    ask_no_again     = 'Don''t ask again'
    ask_close        = 'Close'
    world_chk        = 'Also prepare the world: models, map, collision. It learns from what you play.'
    world_size_name  = 'World data size'
    world_warn       = 'Save your game first. Untick it if anything looks wrong.'
    world_no_lists   = 'Play once with this ticked. Then press Prepare again: the launcher prepares what your game used.'
    kind_label       = 'How it lies on the drive:'
    kind_quick       = 'Quickest'
    kind_room        = 'Less room'
    kind_quick_hint  = 'Your processor has the least to do in play. Takes the most room.'
    kind_room_hint   = 'Takes less room on the drive. Your processor has a little more to do in play, and preparing takes longer.'
    kind_ask         = '{0} GB are prepared the other way and will be made anew. That takes a while. What is there stays until the new files are done, if the drive has room for both. Start now?'
    kind_yes         = 'Yes, start'
    warn_space       = 'Not enough free space on {0}: needs about {1} GB more while keeping 20 GB free, and {2} GB are free. Choose a smaller size or free space.'
    warn_no_help     = 'On this drive, prepared textures took {0} us vs {1} us to unpack now - it will not clearly help on this drive. You can delete them to get the space back.'
    helps_good       = 'Measured on this drive: {0} us prepared vs {1} us unpacked on the fly.'
    err_game_run     = 'Close the game before preparing or deleting textures.'
    err_no_game      = 'Game folder is not set yet. Choose it under GAME FOLDER first.'
    err_no_prog      = 'Native (xiaohu-native.exe) is not in this folder yet.'
    err_stop_game    = 'Stopped because the game started. What was prepared stays usable.'
    err_stop_asked   = 'Stopped. What was prepared stays usable; click Continue later.'
    err_stop_room    = 'Stopped to keep 20 GB free on the drive. What was prepared stays usable.'
    err_busy         = 'Another texture preparation is already running, or the game is open. Close it and try again.'
    err_access       = 'Windows did not allow writing to the cache folder. Check folder permissions or your antivirus, then try again.'
    err_pools        = 'Could not find or read the game''s texture files. Check that the game folder is complete.'
    err_failed       = 'Texture preparation failed: {0}'
    deleted          = 'Deleted prepared textures. Game files were not touched.'
    del_busy         = 'Stop texture preparation before deleting.'
    del_none         = 'There are no prepared textures to delete.'
    auto_paused      = 'Stopped texture preparation so it does not compete with the game.'
    time_sec         = '{0}s'
    time_min         = '{0}m {1}s'
}

function Get-TxText([string]$Key, [object[]]$With = @(), [string]$Language = '') {
    $fallback = if ($script:TexturesAheadEnglish.ContainsKey($Key)) { [string]$script:TexturesAheadEnglish[$Key] } else { $Key }
    if (Get-Command Get-LauncherText -ErrorAction SilentlyContinue) {
        return (Get-LauncherText "launcher.tx.$Key" $fallback $With $Language)
    }
    $text = $fallback
    for ($i = 0; $i -lt $With.Count; $i++) { $text = $text.Replace("{$i}", [string]$With[$i]) }
    return $text
}

function ConvertTo-TxArg([string]$Value) {
    if ($null -eq $Value -or $Value -eq '') { return '""' }
    if ($Value -notmatch '[\s"]') { return $Value }
    $sb = New-Object Text.StringBuilder
    [void]$sb.Append('"')
    $bs = 0
    foreach ($ch in $Value.ToCharArray()) {
        if ($ch -eq '\') {
            $bs++
        } elseif ($ch -eq '"') {
            if ($bs -gt 0) { [void]$sb.Append('\', $bs * 2); $bs = 0 }
            [void]$sb.Append('\"')
        } else {
            if ($bs -gt 0) { [void]$sb.Append('\', $bs); $bs = 0 }
            [void]$sb.Append($ch)
        }
    }
    if ($bs -gt 0) { [void]$sb.Append('\', $bs * 2) }
    [void]$sb.Append('"')
    return $sb.ToString()
}

function Format-TxGB([double]$Bytes) {
    $inv = [Globalization.CultureInfo]::InvariantCulture
    return ([Math]::Round([Math]::Max(0.0, $Bytes) / 1GB, 1)).ToString('0.0', $inv)
}

function Format-TxDuration([int64]$Seconds, [string]$Language = '') {
    $s = [Math]::Max([int64]0, $Seconds)
    if ($s -lt 60) { return (Get-TxText 'time_sec' @($s) $Language) }
    $m = [int64][Math]::Floor($s / 60)
    $rem = $s % 60
    return (Get-TxText 'time_min' @($m, $rem) $Language)
}

function Resolve-TexturesAheadMode([string]$Raw) {
    if ($Raw -and $Raw.Trim().ToLowerInvariant() -eq 'everything') { return 'everything' }
    return 'recommended'
}

function Resolve-TexturesAheadSizeGB($Raw, [int]$Fallback = 20) {
    $n = 0
    if ($null -ne $Raw -and "$Raw".Trim() -match '^\d+$' -and [int]::TryParse("$Raw".Trim(), [ref]$n) -and $n -ge $script:TexturesAheadMinGB -and $n -le $script:TexturesAheadMaxGB) {
        return $n
    }
    return $Fallback
}

function Resolve-TexturesAheadWorldGB($Raw, [int]$Fallback = 25) {
    $n = 0
    if ($null -ne $Raw -and "$Raw".Trim() -match '^\d+$' -and [int]::TryParse("$Raw".Trim(), [ref]$n) -and $n -ge $script:TexturesAheadWorldMinGB -and $n -le $script:TexturesAheadWorldMaxGB) {
        return $n
    }
    return $Fallback
}

# Computes the effective world size (25 GB default, capped by 250 GiB total store limit and free space keeping 20 GB free).
function Resolve-TexturesAheadWorldBounds {
    param(
        [int]$RequestedGB = 25,
        [int]$TexturesGB = 20,
        [int64]$FreeBytes = -1,
        [int64]$UsedBytes = 0
    )
    $req = Resolve-TexturesAheadWorldGB $RequestedGB $script:TexturesAheadWorldDefaultGB
    $maxByStore = [Math]::Max(0, [int]$script:TexturesAheadTotalMaxGB - [Math]::Max(0, $TexturesGB))
    $maxGB = $maxByStore
    if ($FreeBytes -ge 0) {
        $headroom = [int64]$script:TexturesAheadKeepFreeGB * 1GB
        $availTotalGB = [int][Math]::Floor([Math]::Max([int64]0, ($FreeBytes + [Math]::Max([int64]0, $UsedBytes) - $headroom)) / 1GB)
        $maxByRoom = [Math]::Max(0, $availTotalGB - [Math]::Max(0, $TexturesGB))
        $maxGB = [Math]::Min($maxByStore, $maxByRoom)
    }
    $eff = if ($maxGB -le 0) { 0 } else { [Math]::Max(1, [Math]::Min($req, $maxGB)) }
    return @{ RequestedGB = $req; EffectiveGB = $eff; MaxGB = $maxGB; Fits = ($eff -ge 1); Capped = ($eff -lt $req) }
}

# Reads the planned world size in bytes from <store>\plan.txt ('world <bytes>'); 0 if absent (K4 point a).
function Get-TexturesAheadPlannedWorld([string]$Folder) {
    try {
        $p = Join-Path $Folder 'plan.txt'
        if ($Folder -and [IO.File]::Exists($p)) {
            foreach ($l in [IO.File]::ReadAllLines($p)) {
                if ($l -match '^world (\d{1,18})$') { return [int64]$Matches[1] }
            }
        }
    } catch { }
    return [int64]0
}

# How many bytes would go for a choice that is no smaller in all, so that the question about the whole says nothing: textures for the world's room, or some of the world for textures (K4).
# It goes by the choice the last preparing noted in plan.txt. The textures are laid in first: where some of the world lies, all of them do. Nothing without a world, before or now.
function Get-TexturesAheadSwapped([string]$Folder, [string]$Mode, [int64]$UsedBytes, [int64]$TexturesBytes, [int64]$WorldBytes) {
    try {
        if ($WorldBytes -le 0 -and (Get-TexturesAheadPlannedWorld $Folder) -le 0) { return [int64]0 }
        $p = Join-Path $Folder 'plan.txt'
        if (-not [IO.File]::Exists($p)) { return [int64]0 }
        $had = ''
        foreach ($l in [IO.File]::ReadAllLines($p)) { if ($l -match '^choice (\d{1,18}|everything)$') { $had = [string]$Matches[1]; break } }
        if (-not $had) { return [int64]0 }
        $there = if ($had -eq 'everything') { [int64]$script:TexturesAheadEverythingApproxGB * 1GB } else { [int64]$had }
        $there = [Math]::Min([int64]$UsedBytes, [int64]$there)
        $goes = [int64]0
        if ($Mode -ne 'everything') { $goes += [Math]::Max([int64]0, [int64]($there - $TexturesBytes)) }
        if ($had -ne 'everything') { $goes += [Math]::Max([int64]0, [int64]($UsedBytes - $there - $WorldBytes)) }
        if ($goes -gt 1MB) { return [int64]$goes }
    } catch { }
    return [int64]0
}

# Maps a saved/selected world size to the launcher's two stops (25 or 50 GB): any other saved number becomes 50 so UI and CLI always match (K4 point e).
function Resolve-TexturesAheadWorldChoiceGB($Raw, [int]$Fallback = 25) {
    if ($null -eq $Raw -or "$Raw".Trim() -eq '') { return $Fallback }
    $n = 0
    if ("$Raw".Trim() -match '^\d+$' -and [int]::TryParse("$Raw".Trim(), [ref]$n)) {
        if ($n -eq 25) { return 25 }
        return 50
    }
    return $Fallback
}

# Reads the saved world tick (OFF by default) and requested size (25 GB default; 25 or 50 only) from launcher.ini.
function Resolve-TexturesAheadSavedWorld([hashtable]$LauncherIni) {
    $on = $false
    $gb = [int]$script:TexturesAheadWorldDefaultGB
    if ($LauncherIni) {
        if ($script:TexturesAheadWorld -and "$($LauncherIni[$script:TexturesAheadWorldKey])".Trim() -eq '1') { $on = $true }
        if ($LauncherIni.ContainsKey($script:TexturesAheadWorldGbKey)) { $gb = Resolve-TexturesAheadWorldChoiceGB $LauncherIni[$script:TexturesAheadWorldGbKey] $gb }
    }
    return @{ On = $on; SizeGB = $gb }
}

# Whether the player wants "Less room". (Without the choice nobody does, whatever stands in the file.)
function Resolve-TexturesAheadSavedPacked([hashtable]$LauncherIni) {
    return ([int]$script:TexturesAheadPackedAllGB -gt 0 -and $null -ne $LauncherIni -and "$($LauncherIni[$script:TexturesAheadPackedKey])".Trim() -eq '1')
}

# How many GB "Everything" takes of the drive.
function Get-TexturesAheadAllGB($Packed = $false) {
    if ($Packed -and [int]$script:TexturesAheadPackedAllGB -gt 0) { return [int]$script:TexturesAheadPackedAllGB }
    return [int]$script:TexturesAheadEverythingApproxGB
}

# Where the pieces and their plan.txt lie. (The file `stop` and what the game was asked for lie in the folder itself, whichever kind it is.)
function Get-TexturesAheadKindFolder([string]$Folder, $Packed = $false) {
    if ($Packed -and $Folder) { return (Join-Path $Folder 'packed') }
    return $Folder
}

# Whether the game is to look for packed pieces: the player chose them, or some are there from before (who has gone back to "Quickest" and not prepared since still has the use of them).
function Test-TexturesAheadPackedForGame([hashtable]$LauncherIni, [string]$Folder = '', [string]$RepoDir = '', $Place = $null) {
    if ([int]$script:TexturesAheadPackedAllGB -le 0) { return $false }
    if (Resolve-TexturesAheadSavedPacked $LauncherIni) { return $true }
    if (-not $Folder) { try { $Folder = Get-TexturesAheadFolder $RepoDir $Place } catch { $Folder = '' } }
    return [bool]($Folder -and [IO.Directory]::Exists((Get-TexturesAheadKindFolder $Folder $true)))
}

# Decides whether the "Prepare textures" card is shown and whether it is Delete-only
# when $script:TexturesAheadOffered is $false (so anyone who already prepared data can still delete it).
function Get-TexturesAheadTileVisibility([bool]$Offered, [bool]$HasData = $false, [bool]$IsRunning = $false) {
    if ($Offered) {
        return @{ ShowCard = $true; DeleteOnly = $false; ShowStart = $true; ShowDelete = $true }
    }
    $show = ($HasData -or $IsRunning)
    return @{ ShowCard = $show; DeleteOnly = $true; ShowStart = $false; ShowDelete = $show }
}

# Normalizes drive type words: 'ssd', 'disk' (both 'disk' and 'hdd'), or 'unknown'.
function Resolve-TexturesAheadDriveKind([string]$Drive = 'unknown') {
    $d = if ($Drive) { $Drive.Trim().ToLowerInvariant() } else { 'unknown' }
    if ($d -eq 'ssd') { return 'ssd' }
    if ($d -in @('disk', 'hdd')) { return 'disk' }
    return 'unknown'
}

# Picks the pre-selected choice from $script:TexturesAheadRecommend, drive type and free space:
#   - Hard disk ('disk' or 'hdd'): not offered.
#   - Unknown drive ('unknown' or empty): never acts as an SSD; no recommendation of Everything, smallest size (10 GB) pre-selected, player may still go on.
#   - SSD ('ssd'):
#       - 'none': no recommendation mark; slider starts at 10 GB ("Try it on your PC.").
#       - '30' / '20' / '10': that size at most, stepping down to what fits with 20 GB kept free.
#       - 'everything': Everything where >= 170 GB are free, else largest of 30 / 20 / 10 GB that fits with 20 GB kept free.
function Resolve-TexturesAheadDefaultChoice([int64]$FreeBytes, [string]$Drive = 'unknown', [string]$Recommend = '') {
    $stops = Get-TexturesAheadSliderStops
    $lastIdx = $stops.Count - 1
    $recRaw = if ($Recommend) { $Recommend } elseif ($script:TexturesAheadRecommend) { [string]$script:TexturesAheadRecommend } else { 'everything' }
    $recMode = $recRaw.Trim().ToLowerInvariant()
    if ($recMode -notin @('everything', '30', '20', '10', 'none')) { $recMode = 'everything' }
    $dk = Resolve-TexturesAheadDriveKind $Drive
    if ($dk -eq 'disk') {
        return @{ Offered = $false; FitsAny = $false; Mode = 'recommended'; SizeGB = 10; StopIndex = 0; HasRecommendation = $false; EverythingRecommended = $false; RecommendMode = $recMode; DriveKind = 'disk'; DriveUnknown = $false }
    }
    $freeGB = if ($FreeBytes -ge 0) { [double]$FreeBytes / 1GB } else { -1.0 }
    $fitsAny = ($freeGB -lt 0 -or $freeGB -ge ($script:TexturesAheadSliderMinGB + $script:TexturesAheadKeepFreeGB))
    if ($dk -eq 'unknown') {
        return @{ Offered = $true; FitsAny = $fitsAny; Mode = 'recommended'; SizeGB = 10; StopIndex = 0; HasRecommendation = $false; EverythingRecommended = $false; RecommendMode = $recMode; DriveKind = 'unknown'; DriveUnknown = $true }
    }
    if ($recMode -eq 'none') {
        return @{ Offered = $true; FitsAny = $fitsAny; Mode = 'recommended'; SizeGB = 10; StopIndex = 0; HasRecommendation = $false; EverythingRecommended = $false; RecommendMode = 'none'; DriveKind = 'ssd'; DriveUnknown = $false }
    }
    if (-not $fitsAny) {
        return @{ Offered = $true; FitsAny = $false; Mode = 'recommended'; SizeGB = 10; StopIndex = 0; HasRecommendation = $false; EverythingRecommended = $false; RecommendMode = $recMode; DriveKind = 'ssd'; DriveUnknown = $false }
    }
    if ($recMode -eq 'everything' -and $freeGB -ge $script:TexturesAheadEverythingMinFreeGB) {
        return @{ Offered = $true; FitsAny = $true; Mode = 'everything'; SizeGB = 30; StopIndex = $lastIdx; HasRecommendation = $true; EverythingRecommended = $true; RecommendMode = 'everything'; DriveKind = 'ssd'; DriveUnknown = $false }
    }
    $capGB = if ($recMode -in @('10', '20', '30')) { [int]$recMode } else { 30 }
    $sz = 10
    foreach ($cand in @(30, 20, 10)) {
        if ($cand -le $capGB -and ($freeGB -lt 0 -or $freeGB -ge ($cand + $script:TexturesAheadKeepFreeGB))) {
            $sz = $cand
            break
        }
    }
    $sIdx = [int](($sz - $script:TexturesAheadSliderMinGB) / $script:TexturesAheadSliderStepGB)
    return @{ Offered = $true; FitsAny = $true; Mode = 'recommended'; SizeGB = $sz; StopIndex = $sIdx; HasRecommendation = $true; EverythingRecommended = $false; RecommendMode = $recMode; DriveKind = 'ssd'; DriveUnknown = $false }
}

# Maps a (Mode, SizeGB) pair to the nearest slider stop index (0..26).
function Get-TexturesAheadStopForChoice([string]$Mode, [int]$SizeGB = 20, [int]$MaxIndex = 26) {
    $stops = Get-TexturesAheadSliderStops
    $last = [Math]::Min($MaxIndex, $stops.Count - 1)
    if ($Mode -and $Mode.Trim().ToLowerInvariant() -eq 'everything') { return $last }
    $clamped = [Math]::Max($script:TexturesAheadSliderMinGB, [Math]::Min($script:TexturesAheadSliderMaxGB, $SizeGB))
    $idx = [int][Math]::Round(($clamped - $script:TexturesAheadSliderMinGB) / [double]$script:TexturesAheadSliderStepGB)
    return [Math]::Max(0, [Math]::Min($last, $idx))
}

# Maps a slider stop index (0..26) back to @{ Index; Mode; SizeGB; IsEverything }.
function Get-TexturesAheadStopByIndex([int]$Index, [int]$EverythingGB = 0) {
    $stops = Get-TexturesAheadSliderStops $EverythingGB
    $clamped = [Math]::Max(0, [Math]::Min($stops.Count - 1, $Index))
    return $stops[$clamped]
}

# Computes the slider's reachable range on this drive (never past what fits with 20 GB left free).
function Get-TexturesAheadSliderBounds {
    param(
        [int64]$FreeBytes = -1,
        [int64]$UsedBytes = 0,
        [int64]$EverythingBytes = 0,
        [string]$Drive = 'unknown'
    )
    $allGB = if ($EverythingBytes -gt 0) { [int][Math]::Ceiling([double]$EverythingBytes / 1GB) } else { [int]$script:TexturesAheadEverythingApproxGB }
    $allBytes = if ($EverythingBytes -gt 0) { $EverythingBytes } else { [int64]$script:TexturesAheadEverythingApproxGB * 1GB }
    $stops = Get-TexturesAheadSliderStops $allGB
    $lastIdx = $stops.Count - 1
    # (What is prepared already counts as room: who has prepared Everything is not advised 30 GB afterwards.)
    $rec = Resolve-TexturesAheadDefaultChoice -FreeBytes $(if ($FreeBytes -lt 0) { $FreeBytes } else { $FreeBytes + [Math]::Max([int64]0, $UsedBytes) }) -Drive $Drive
    $dk = Resolve-TexturesAheadDriveKind $Drive
    if ($dk -eq 'disk') {
        return @{ Stops = $stops; MaxIndex = 0; FitsAny = $false; CappedBySpace = $false; MaxGB = $stops[0].SizeGB; Recommended = $rec; EverythingGB = $allGB }
    }
    if ($FreeBytes -lt 0) {
        return @{ Stops = $stops; MaxIndex = $lastIdx; FitsAny = $true; CappedBySpace = $false; MaxGB = $allGB; Recommended = $rec; EverythingGB = $allGB }
    }
    $headroom = [int64]$script:TexturesAheadKeepFreeGB * 1GB
    $availBytes = [Math]::Max([int64]0, ($FreeBytes + [Math]::Max([int64]0, $UsedBytes)) - $headroom)
    $maxIdx = -1
    for ($i = 0; $i -lt $stops.Count; $i++) {
        $need = if ($stops[$i].IsEverything) { $allBytes } else { [int64]$stops[$i].SizeGB * 1GB }
        if ($need -le $availBytes) { $maxIdx = $i }
    }
    $fitsAny = ($maxIdx -ge 0)
    if ($maxIdx -lt 0) { $maxIdx = 0 }
    return @{
        Stops         = $stops
        MaxIndex      = $maxIdx
        FitsAny       = $fitsAny
        CappedBySpace = ($maxIdx -lt $lastIdx)
        MaxGB         = $stops[$maxIdx].SizeGB
        Recommended   = $rec
        EverythingGB  = $allGB
    }
}

# Reads an earlier choice from launcher.ini (10 / 20 / 30 / any 1..1000 GB / everything);
# broken or unrecognized values fall back cleanly to the recommendation.
function Resolve-TexturesAheadSavedChoice([hashtable]$LauncherIni, [int64]$FreeBytes = -1, [string]$Drive = 'unknown') {
    $rec = Resolve-TexturesAheadDefaultChoice -FreeBytes $FreeBytes -Drive $Drive
    if (-not $LauncherIni) {
        return @{ Mode = $rec.Mode; SizeGB = $rec.SizeGB; FromSaved = $false; FallbackUsed = $false; Recommended = $rec }
    }
    $hasMode = $LauncherIni.ContainsKey($script:TexturesAheadModeKey) -and "$($LauncherIni[$script:TexturesAheadModeKey])".Trim() -ne ''
    $hasGb = $LauncherIni.ContainsKey($script:TexturesAheadGbKey) -and "$($LauncherIni[$script:TexturesAheadGbKey])".Trim() -ne ''
    if (-not $hasMode -and -not $hasGb) {
        return @{ Mode = $rec.Mode; SizeGB = $rec.SizeGB; FromSaved = $false; FallbackUsed = $false; Recommended = $rec }
    }
    $rawMode = if ($hasMode) { "$($LauncherIni[$script:TexturesAheadModeKey])".Trim().ToLowerInvariant() } else { '' }
    if ($rawMode -eq 'everything') {
        return @{ Mode = 'everything'; SizeGB = $rec.SizeGB; FromSaved = $true; FallbackUsed = $false; Recommended = $rec }
    }
    if ($hasMode -and $rawMode -ne 'recommended') {
        return @{ Mode = $rec.Mode; SizeGB = $rec.SizeGB; FromSaved = $false; FallbackUsed = $true; Recommended = $rec }
    }
    if ($hasGb) {
        $parsed = Resolve-TexturesAheadSizeGB $LauncherIni[$script:TexturesAheadGbKey] -1
        if ($parsed -ge $script:TexturesAheadMinGB -and $parsed -le $script:TexturesAheadMaxGB) {
            return @{ Mode = 'recommended'; SizeGB = $parsed; FromSaved = $true; FallbackUsed = $false; Recommended = $rec }
        }
        return @{ Mode = $rec.Mode; SizeGB = $rec.SizeGB; FromSaved = $false; FallbackUsed = $true; Recommended = $rec }
    }
    return @{ Mode = $rec.Mode; SizeGB = $rec.SizeGB; FromSaved = $false; FallbackUsed = $true; Recommended = $rec }
}

# Asks once more before starting when the planned preparation takes more than 100 GB.
function Test-TexturesAheadNeedsConfirm([string]$Mode, [int64]$PlannedBytes = 0, [int]$SizeGB = 0) {
    $limit = [int64]$script:TexturesAheadConfirmOverGB * 1GB
    if ($PlannedBytes -gt 0) { return ($PlannedBytes -gt $limit) }
    if ($Mode -eq 'everything') { return $true }
    return ($SizeGB -gt $script:TexturesAheadConfirmOverGB)
}

# True when the chosen size is smaller than what is already stored on disk (matches textures_ahead.rs > most + 1 MiB).
function Test-TexturesAheadNeedsShrinkConfirm([int64]$UsedBytes = 0, [int64]$TargetBytes = 0) {
    if ($UsedBytes -le 0 -or $TargetBytes -le 0) { return $false }
    return ($UsedBytes -gt ($TargetBytes + 1MB))
}

# Decides the primary button action from `--state` (CONTRACT-X1.md 02b):
#   shrink (chosen size < already stored by > 1 GB) -> 'shrink' (never deletes without explicit confirmation)
#   ready + needs > 0 -> 'renew' (new textures asked by game since last run)
#   ready + needs == 0 -> 'done' (nothing to do)
#   part -> 'continue'
#   none / old -> 'start'
function Get-TexturesAheadActionKind([string]$StateWord, [int64]$NeedsBytes = 0, [int64]$UsedBytes = 0, [int64]$PlannedBytes = 0) {
    $st = if ($StateWord) { $StateWord.Trim().ToLowerInvariant() } else { 'none' }
    if ($st -ne 'old' -and (Test-TexturesAheadNeedsShrinkConfirm -UsedBytes $UsedBytes -TargetBytes $PlannedBytes)) {
        return 'shrink'
    }
    if ($st -eq 'ready') {
        if ($NeedsBytes -gt 0) { return 'renew' }
        return 'done'
    }
    if ($st -eq 'part') { return 'continue' }
    return 'start'
}

# What the last preparing noted in <store>\plan.txt: 'done' (it got to its end), 'open' (it was stopped on the way), or '' (there is no note).
function Get-TexturesAheadPlanWord([string]$Folder) {
    try {
        $p = Join-Path $Folder 'plan.txt'
        if ($Folder -and [IO.File]::Exists($p)) {
            foreach ($l in [IO.File]::ReadAllLines($p)) { if ($l -match '^done ([01])$') { return $(if ($Matches[1] -eq '1') { 'done' } else { 'open' }) } }
        }
    } catch { }
    return ''
}

# "Paused" and "Continue" are for who paused. When the last preparing got to its end and something is missing all the same, it was chosen or played since: the world was ticked, a larger
# size taken, or the game asked for more. $OnlyWorld: all that is missing is of the world. (Without a note all is as it was.)
# 'renew' stays: the program says 'ready' only where this very world was prepared before, so the game has asked for what is missing since, and the line above the button says so.
function Resolve-TexturesAheadPaused([string]$StateWord, [string]$PlanWord, [string]$ActionKind, [bool]$OnlyWorld = $false) {
    $paused = ($StateWord -eq 'part' -and $PlanWord -ne 'done')
    if ($ActionKind -eq 'continue' -and $OnlyWorld -and -not ($paused -and $PlanWord -eq 'open')) { $ActionKind = 'start' }
    if ($ActionKind -eq 'continue' -and -not $paused) { $ActionKind = 'start' }
    return @{ Paused = $paused; ActionKind = $ActionKind }
}

# Behind an update of the game: one line that says how much is still good, and how much of it that is (0 to 100). $null where nothing is to be renewed, or the program did not say.
function Get-TexturesAheadUpdate($StateLine, [string]$Language = '') {
    if (-not $StateLine -or -not $StateLine.Changed -or $StateLine.Bytes -le 0) { return $null }
    $old = $StateLine.State -eq 'old'
    if (-not $old -and $StateLine.Needs -le 0) { return $null }
    $good = [Math]::Max([int64]0, [Math]::Min([int64]$StateLine.Bytes, [int64]$StateLine.Good))
    $with = @((Format-TxGB $good), (Format-TxGB $StateLine.Bytes)) + $(if ($old) { @() } else { @(Format-TxGB $StateLine.Needs) })
    return @{ Text = (Get-TxText $(if ($old) { 'upd_old' } else { 'upd_part' }) $with $Language); Percent = [int][Math]::Floor($good * 100.0 / $StateLine.Bytes); All = $old }
}

function Get-TexturesAheadExe([string]$RepoDir) {
    if (-not $RepoDir) { return '' }
    if (Get-Command Get-NativeExe -ErrorAction SilentlyContinue) {
        try {
            $e = Get-NativeExe $RepoDir
            if ($e -and [IO.File]::Exists($e)) { return [string]$e }
        } catch { }
    }
    $fallback = Join-Path $RepoDir 'target\native\xiaohu-native.exe'
    if ([IO.File]::Exists($fallback)) { return $fallback }
    return ''
}

function Get-TexturesAheadGameExe([string]$GameDir) {
    if (-not $GameDir) { return '' }
    if ($GameDir.EndsWith('.exe', [StringComparison]::OrdinalIgnoreCase)) { return $GameDir }
    return (Join-Path $GameDir 'game_scarlett_master.exe')
}

function Get-TexturesAheadFolder([string]$RepoDir, $Place = $null, [hashtable]$SettingsMap = $null) {
    # (Another drive the player has chosen: prepared-place.ps1.)
    if ($Place -and $Place.Prepared) { return (Join-Path ([string]$Place.Prepared) 'textures-ahead') }
    $cacheDir = ''
    if ($Place -and $Place.Cache) {
        $cacheDir = [string]$Place.Cache
    } elseif ($SettingsMap -and (Get-Command Get-NativePlace -ErrorAction SilentlyContinue)) {
        try {
            $p = Get-NativePlace $SettingsMap $RepoDir
            if ($p -and $p.Cache) { $cacheDir = [string]$p.Cache }
        } catch { }
    }
    if (-not $cacheDir -and $RepoDir) { $cacheDir = Join-Path $RepoDir 'cache-native' }
    return (Join-Path $cacheDir 'textures-ahead')
}

function Get-TexturesAheadStopFile([string]$Folder) {
    return (Join-Path $Folder 'stop')
}

# Builds the exact command line for `xiaohu-native.exe textures-ahead ...` per CONTRACT-X1.md and CONTRACT-ALL.md.
function Get-TexturesAheadArguments {
    param(
        [Parameter(Mandatory)][string]$GameExe,
        [ValidateSet('prepare', 'state', 'check', 'delete')][string]$Action = 'prepare',
        [ValidateSet('recommended', 'everything')][string]$Mode = 'recommended',
        [int]$SizeGB = 20,
        [switch]$WithChoice,
        [switch]$WorldOn,
        [int]$WorldGB = 0,
        [string[]]$PrefixArgs = @()
    )
    $parts = New-Object System.Collections.Generic.List[string]
    foreach ($p in @($PrefixArgs)) { if ($p) { $parts.Add((ConvertTo-TxArg $p)) } }
    $parts.Add('textures-ahead')
    $parts.Add((ConvertTo-TxArg $GameExe))
    $addWorld = ([bool]$script:TexturesAheadWorld -and [bool]$WorldOn -and $WorldGB -ge $script:TexturesAheadWorldMinGB)
    switch ($Action) {
        'prepare' {
            if ($Mode -eq 'everything') { $parts.Add('--everything') }
            else { $parts.Add('--gb'); $parts.Add([string](Resolve-TexturesAheadSizeGB $SizeGB)) }
            if ($addWorld) { $parts.Add('--world'); $parts.Add([string](Resolve-TexturesAheadWorldGB $WorldGB)) }
        }
        'state' {
            $parts.Add('--state')
            if ($WithChoice) {
                if ($Mode -eq 'everything') { $parts.Add('--everything') }
                else { $parts.Add('--gb'); $parts.Add([string](Resolve-TexturesAheadSizeGB $SizeGB)) }
                if ($addWorld) { $parts.Add('--world'); $parts.Add([string](Resolve-TexturesAheadWorldGB $WorldGB)) }
            }
        }
        'check'  { $parts.Add('--check') }
        'delete' { $parts.Add('--delete') }
    }
    return ($parts -join ' ')
}

function Get-TxProp($Obj, [string]$Name, $Default) {
    if ($null -eq $Obj) { return $Default }
    $p = $Obj.PSObject.Properties[$Name]
    if ($null -ne $p -and $null -ne $p.Value) { return $p.Value }
    return $Default
}

# Parses one stdout JSON line per CONTRACT-X1.md (`ahead` discriminator).
# Non-JSON lines (log lines not starting with `{`) return $null; unknown extra fields are ignored.
function ConvertFrom-TexturesAheadLine([string]$Line) {
    if (-not $Line) { return $null }
    $t = $Line.Trim()
    if (-not $t.StartsWith('{')) { return $null }
    $obj = $null
    try { $obj = ConvertFrom-Json -InputObject $t -ErrorAction Stop } catch { return $null }
    if ($null -eq $obj) { return $null }
    $kind = [string](Get-TxProp $obj 'ahead' '')
    if (-not $kind) { return $null }
    $kind = $kind.Trim().ToLowerInvariant()
    switch ($kind) {
        'state' {
            $st = ([string](Get-TxProp $obj 'state' 'none')).Trim().ToLowerInvariant()
            $bytes = [int64](Get-TxProp $obj 'bytes' 0)
            $pieces = [int64](Get-TxProp $obj 'pieces' 0)
            $planned = [int64](Get-TxProp $obj 'planned' 0)
            $free = [int64](Get-TxProp $obj 'free' -1)
            $needs = [int64](Get-TxProp $obj 'needs' 0)
            $fits = [bool](Get-TxProp $obj 'fits' $true)
            $drive = ([string](Get-TxProp $obj 'drive' 'unknown')).Trim().ToLowerInvariant()
            $folder = [string](Get-TxProp $obj 'folder' '')
            $lists = [int64](Get-TxProp $obj 'lists' -1)
            $worldBytes = [int64](Get-TxProp $obj 'world' 0)
            $worldNeeds = [int64](Get-TxProp $obj 'world_needs' 0)
            # (Behind an update of the game: some of its files are others now, and so much of what lies there is still good. A program that does not say it says nothing new here.)
            $changed = [bool](Get-TxProp $obj 'changed' $false)
            $good = [int64](Get-TxProp $obj 'good' 0)
            $beside = [int64](Get-TxProp $obj 'beside' 0)
            return @{ Changed = $changed; Good = $good; Ahead = 'state'; State = $st; Bytes = $bytes; Beside = $beside; Pieces = $pieces; Planned = $planned; Free = $free; Needs = $needs; Fits = $fits; Drive = $drive; Folder = $folder; Lists = $lists; WorldBytes = $worldBytes; WorldNeeds = $worldNeeds }
        }
        'world' {
            $lists = [int64](Get-TxProp $obj 'lists' 0)
            $old = [int64](Get-TxProp $obj 'old' 0)
            $pieces = [int64](Get-TxProp $obj 'pieces' 0)
            $bytes = [int64](Get-TxProp $obj 'bytes' 0)
            return @{ Ahead = 'world'; Lists = $lists; Old = $old; Pieces = $pieces; Bytes = $bytes }
        }
        'looking' {
            $done = [int64](Get-TxProp $obj 'done' 0)
            $of = [int64](Get-TxProp $obj 'of' 0)
            $pct = if ($of -gt 0) { [int][Math]::Max(0, [Math]::Min(100, [Math]::Floor(($done * 100.0) / $of))) } else { 0 }
            return @{ Ahead = 'looking'; Done = $done; Of = $of; Percent = $pct }
        }
        'step' {
            $bytes = [int64](Get-TxProp $obj 'bytes' 0)
            $planned = [int64](Get-TxProp $obj 'planned' 0)
            $pieces = [int64](Get-TxProp $obj 'pieces' 0)
            $pace = [int64](Get-TxProp $obj 'pace' 0)
            $seconds = [int64](Get-TxProp $obj 'seconds' 0)
            $free = [int64](Get-TxProp $obj 'free' -1)
            $pct = if ($planned -gt 0) { [int][Math]::Max(0, [Math]::Min(100, [Math]::Floor(($bytes * 100.0) / $planned))) } else { 0 }
            return @{ Ahead = 'step'; Bytes = $bytes; Planned = $planned; Pieces = $pieces; Pace = $pace; Seconds = $seconds; Free = $free; Percent = $pct }
        }
        'helps' {
            $today = [int64](Get-TxProp $obj 'today_us' 0)
            $prep = [int64](Get-TxProp $obj 'prepared_us' 0)
            $pieces = [int64](Get-TxProp $obj 'pieces' 0)
            $clear = ($today -gt 0 -and ([double]$prep) -lt ([double]$today * $script:TexturesAheadHelpsThreshold))
            return @{ Ahead = 'helps'; TodayUs = $today; PreparedUs = $prep; Pieces = $pieces; HelpsClearly = $clear }
        }
        'checked' {
            $pieces = [int64](Get-TxProp $obj 'pieces' 0)
            $wrong = [int64](Get-TxProp $obj 'wrong' 0)
            return @{ Ahead = 'checked'; Pieces = $pieces; Wrong = $wrong }
        }
        'stopped' {
            $why = ([string](Get-TxProp $obj 'why' 'asked')).Trim().ToLowerInvariant()
            return @{ Ahead = 'stopped'; Why = $why }
        }
        'done' {
            $bytes = [int64](Get-TxProp $obj 'bytes' 0)
            $pieces = [int64](Get-TxProp $obj 'pieces' 0)
            $seconds = [int64](Get-TxProp $obj 'seconds' 0)
            return @{ Ahead = 'done'; Bytes = $bytes; Pieces = $pieces; Seconds = $seconds }
        }
        'failed' {
            $why = [string](Get-TxProp $obj 'why' '')
            return @{ Ahead = 'failed'; Why = $why }
        }
        default {
            return @{ Ahead = $kind }
        }
    }
}

function Format-TexturesAheadStopReason([string]$Why, [string]$Language = '') {
    switch ($Why.Trim().ToLowerInvariant()) {
        'game'  { return (Get-TxText 'err_stop_game' @() $Language) }
        'room'  { return (Get-TxText 'err_stop_room' @() $Language) }
        default { return (Get-TxText 'err_stop_asked' @() $Language) }
    }
}

# Maps X1's raw English failure strings to localized plain words for players.
function Format-TexturesAheadFailure([string]$Why, [string]$Language = '') {
    $w = if ($Why) { $Why.Trim() } else { '' }
    if (-not $w) { return (Get-TxText 'err_failed' @('unknown error') $Language) }
    if ($w -match '(?i)another preparation|wouldblock|already running|game runs') { return (Get-TxText 'err_busy' @() $Language) }
    if ($w -match '(?i)hard disk') { return (Get-TxText 'warn_hdd' @() $Language) }
    if ($w -match '(?i)not enough space|storage full|disk full|\broom\b') { return (Get-TxText 'err_stop_room' @() $Language) }
    if ($w -match '(?i)access is denied|permission|unauthorized') { return (Get-TxText 'err_access' @() $Language) }
    if ($w -match '(?i)no pools|no packed texture|game''s folder|cannot find the path|not found') { return (Get-TxText 'err_pools' @() $Language) }
    return (Get-TxText 'err_failed' @($w) $Language)
}

# Pure read-only local disk snapshot (no process spawned, no file created).
function Get-TexturesAheadLocalInfo {
    param(
        [Parameter(Mandatory)][string]$Folder,
        [scriptblock]$DriveFreeBytes = $null,
        $CacheSsd = $null,
        [switch]$Packed
    )
    # (Of the kind that is chosen, and beside it of the other one.)
    $bytes = [int64]0
    $beside = [int64]0
    foreach ($kind in $false, $true) {
        $at = Get-TexturesAheadKindFolder $Folder $kind
        $sum = [int64]0
        if ([IO.Directory]::Exists($at)) {
            try {
                foreach ($f in [IO.Directory]::GetFiles($at)) {
                    $n = [IO.Path]::GetFileName($f)
                    if ($n -ieq 'stop' -or $n -ieq 'asked.bin') { continue }
                    try { $sum += (New-Object IO.FileInfo $f).Length } catch { }
                }
            } catch { }
        }
        if ($kind -eq [bool]$Packed) { $bytes = $sum } else { $beside = $sum }
    }
    $extra = [int64]0
    # (Count runtime-learned world data that --delete removes; exclude archives\ notes/starter lists preserved across --delete.)
    $worldDir = Join-Path $Folder 'world'
    if ([IO.Directory]::Exists($worldDir)) {
        try {
            $di = New-Object IO.DirectoryInfo $worldDir
            if (-not ($di.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                foreach ($f in [IO.Directory]::GetFiles($worldDir)) {
                    try { $extra += (New-Object IO.FileInfo $f).Length } catch { }
                }
            }
        } catch { }
    }
    $diskBytes = $bytes + $beside + $extra
    $driveRoot = ''
    try { $driveRoot = [IO.Path]::GetPathRoot([IO.Path]::GetFullPath($Folder)) } catch { }
    $free = [int64]-1
    if ($null -ne $DriveFreeBytes) {
        try { $free = [int64](& $DriveFreeBytes $Folder) } catch { $free = -1 }
    } elseif ($driveRoot) {
        try { $free = [int64]([IO.DriveInfo]::new($driveRoot).AvailableFreeSpace) } catch { $free = -1 }
    }
    $drive = 'unknown'
    if ($CacheSsd -and $CacheSsd.ContainsKey('IsSsd')) {
        if ($CacheSsd.IsSsd) { $drive = 'ssd' }
        elseif ($CacheSsd.Reason -and "$($CacheSsd.Reason)" -match '(?i)\b(hard disk|hdd|network drive|optical drive)\b') { $drive = 'disk' }   # (No USB drive or volume over several drives that does not say it turns: that is 'unknown'.)
    }
    return @{
        Folder    = $Folder
        DriveRoot = $driveRoot
        Bytes     = $bytes
        Beside    = $beside
        DiskBytes = $diskBytes
        Free      = $free
        Drive     = $drive
        HasData   = ($diskBytes -gt 0)
    }
}

# Returns the larger of indexed --state bytes and actual on-disk bytes in the prepared-textures folder
# (covering orphan part-*.bin files without valid .idx, unsealed tails, .idx headers, packed, and world).
function Get-TexturesAheadShownBytes {
    param(
        [int64]$StateBytes = 0,
        $LocalInfo = $null
    )
    $shown = [Math]::Max([int64]0, $StateBytes)
    if ($LocalInfo) {
        $disk = if ($LocalInfo.ContainsKey('DiskBytes')) { [int64]$LocalInfo.DiskBytes } else { [int64]$LocalInfo.Bytes + [int64]$LocalInfo.Beside }
        if ($disk -gt $shown) { $shown = $disk }
    }
    return $shown
}

# Evaluates whether a start is allowed, enforcing HDD refusal and 20 GB headroom.
function Test-TexturesAheadCanStart {
    param(
        [ValidateSet('recommended', 'everything')][string]$Mode = 'recommended',
        [int]$SizeGB = 20,
        [switch]$WorldOn,
        [int]$WorldGB = 0,
        [string]$GameDir = '',
        [bool]$GameRunning = $false,
        [string]$ExePath = '',
        $StateLine = $null,
        $LocalInfo = $null,
        [switch]$Packed
    )
    if (-not $script:TexturesAheadOffered) { return @{ Ok = $false; Why = 'disabled'; NeedBytes = [int64]0; FreeBytes = [int64]-1; Drive = 'unknown' } }
    if ($GameRunning) { return @{ Ok = $false; Why = 'game_running'; NeedBytes = [int64]0; FreeBytes = [int64]-1; Drive = 'unknown' } }
    if (-not $ExePath) { return @{ Ok = $false; Why = 'no_program'; NeedBytes = [int64]0; FreeBytes = [int64]-1; Drive = 'unknown' } }
    if (-not $GameDir) { return @{ Ok = $false; Why = 'game_missing'; NeedBytes = [int64]0; FreeBytes = [int64]-1; Drive = 'unknown' } }

    $drive = if ($StateLine -and $StateLine.Drive) { Resolve-TexturesAheadDriveKind ([string]$StateLine.Drive) }
        elseif ($LocalInfo -and $LocalInfo.Drive) { Resolve-TexturesAheadDriveKind ([string]$LocalInfo.Drive) }
        else { 'unknown' }
    # (Native's program knows no volume over several drives and says 'unknown'; the launcher's own look asks each of them. Whoever saw a hard disk is right.)
    if ($drive -eq 'unknown' -and $LocalInfo -and (Resolve-TexturesAheadDriveKind ([string]$LocalInfo.Drive)) -eq 'disk') { $drive = 'disk' }
    if ($drive -eq 'disk') {
        return @{ Ok = $false; Why = 'hdd'; NeedBytes = [int64]0; FreeBytes = $(if ($StateLine -and $StateLine.Free -ge 0) { [int64]$StateLine.Free } elseif ($LocalInfo) { [int64]$LocalInfo.Free } else { [int64]-1 }); Drive = 'disk' }
    }

    $free = if ($StateLine -and $StateLine.Free -ge 0) { [int64]$StateLine.Free } elseif ($LocalInfo) { [int64]$LocalInfo.Free } else { [int64]-1 }
    $worldExtraBytes = if ($script:TexturesAheadWorld -and $WorldOn -and $WorldGB -gt 0) { [int64](Resolve-TexturesAheadWorldGB $WorldGB) * 1GB } else { [int64]0 }
    $planned = if ($StateLine -and $StateLine.Planned -gt 0) { [int64]$StateLine.Planned }
        elseif ($Mode -eq 'everything') { [Math]::Min([int64]$script:TexturesAheadTotalMaxGB * 1GB, ([int64](Get-TexturesAheadAllGB ([bool]$Packed)) * 1GB) + $worldExtraBytes) }
        else { [Math]::Min([int64]$script:TexturesAheadTotalMaxGB * 1GB, ([int64](Resolve-TexturesAheadSizeGB $SizeGB) * 1GB) + $worldExtraBytes) }
    $used = if ($StateLine -and $StateLine.Bytes -ge 0) { [int64]$StateLine.Bytes } elseif ($LocalInfo) { [int64]$LocalInfo.Bytes } else { [int64]0 }
    $needs = if ($StateLine -and $StateLine.Needs -ge 0 -and $StateLine.Planned -gt 0) { [int64]$StateLine.Needs } else { [Math]::Max([int64]0, $planned - $used) }
    $headroom = [int64]$script:TexturesAheadKeepFreeGB * 1GB
    # (What is prepared the other way makes room for this one. What the program says has that in it.)
    $besideNow = if ($LocalInfo) { [int64]$LocalInfo.Beside } else { [int64]0 }
    $isShrink = Test-TexturesAheadNeedsShrinkConfirm -UsedBytes $used -TargetBytes $planned
    $fits = if ($isShrink) { $true } elseif ($StateLine -and $StateLine.Planned -gt 0) { [bool]$StateLine.Fits } elseif ($free -ge 0) { ($free + $besideNow) -ge ($needs + $headroom) } else { $true }
    if (-not $fits) {
        return @{ Ok = $false; Why = 'no_space'; NeedBytes = $needs; FreeBytes = $free; Drive = $drive }
    }
    return @{ Ok = $true; Why = ''; NeedBytes = $needs; FreeBytes = $free; Drive = $drive; PlannedBytes = $planned }
}

function New-TexturesAheadStartInfo {
    param(
        [Parameter(Mandatory)][string]$ExePath,
        [Parameter(Mandatory)][string]$Arguments,
        $Place = $null,
        [string]$GameDir = '',
        [string]$RepoDir = '',
        $Menu = $null,
        [string]$Action = 'prepare',
        [switch]$Packed
    )
    if ($Place -and (Get-Command New-NativeStart -ErrorAction SilentlyContinue)) {
        $psi = New-NativeStart $ExePath $Arguments $Place $GameDir @{} $RepoDir $Menu
    } else {
        $psi = New-Object Diagnostics.ProcessStartInfo($ExePath, $Arguments)
        $psi.WorkingDirectory = Split-Path -Parent $ExePath
        $psi.UseShellExecute = $false
        $psi.CreateNoWindow = $true
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError = $true
        $utf8 = New-Object Text.UTF8Encoding($false)
        $psi.StandardOutputEncoding = $utf8
        $psi.StandardErrorEncoding = $utf8
        if ($Place -and $Place.Data) { $psi.EnvironmentVariables['XIAOHU_NATIVE_DATA_DIR'] = [string]$Place.Data; $psi.EnvironmentVariables['XIAOHU_NATIVE_HOME'] = [string]$Place.Data }
        if ($Place -and $Place.Cache) { $psi.EnvironmentVariables['XIAOHU_NATIVE_CACHE_DIR'] = [string]$Place.Cache }
        if ($GameDir) { $psi.EnvironmentVariables['XIAOHU_NATIVE_GAME_DIR'] = $GameDir }
    }
    if ($Packed) { $psi.EnvironmentVariables['XIAOHU_NATIVE_TEXTURES_AHEAD_PACKED'] = '1' }
    if ($Place -and $Place.Prepared) { $psi.EnvironmentVariables['XIAOHU_NATIVE_TEXTURES_AHEAD_DIR'] = [string]$Place.Prepared }
    return $psi
}

# The list a new player begins with (world-starter.ps1). Without it all goes on as if there were none.
try { . (Join-Path $PSScriptRoot 'world-starter.ps1') } catch { }

# Another SSD for all of this (prepared-place.ps1). Without that file it lies in the usual place.
try { . (Join-Path $PSScriptRoot 'prepared-place.ps1') } catch { }

# Only with the world's tick, and before the program is asked or prepares: whoever has no notes of their own yet gets the ones we ship. Never a reason to stop.
function Add-TexturesAheadStarter([bool]$WorldOn, [int]$WorldGB, [string]$GameExe, [string]$Folder, [string]$ExePath = '') {
    try {
        if (-not $script:TexturesAheadWorld -or -not $WorldOn -or $WorldGB -lt $script:TexturesAheadWorldMinGB -or -not $Folder) { return }
        if (-not (Get-Command Add-WorldStarter -ErrorAction SilentlyContinue)) { return }
        $runs = $false
        if ($ExePath -and (Get-Command Test-NativeGameRunning -ErrorAction SilentlyContinue)) { $runs = [bool](Test-NativeGameRunning (Get-NativeProcesses $ExePath)) }
        [void](Add-WorldStarter -GameDir $GameExe -Folder $Folder -GameRunning $runs)
    } catch { }
}

# Synchronous short helper call (--state, --delete, --check) returning parsed JSON messages + exit code.
function Invoke-TexturesAheadCommand {
    param(
        [Parameter(Mandatory)][string]$ExePath,
        [Parameter(Mandatory)][string]$GameExe,
        [ValidateSet('state', 'check', 'delete')][string]$Action = 'state',
        [ValidateSet('recommended', 'everything')][string]$Mode = 'recommended',
        [int]$SizeGB = 20,
        [switch]$WithChoice,
        [switch]$WorldOn,
        [int]$WorldGB = 0,
        [string[]]$PrefixArgs = @(),
        $Place = $null,
        [string]$GameDir = '',
        [string]$RepoDir = '',
        $Menu = $null,
        [int]$TimeoutMs = 15000,
        [hashtable]$Hold = $null,
        [switch]$Packed
    )
    if ($Action -eq 'state' -and $WithChoice -and ($RepoDir -or ($Place -and $Place.Cache))) { Add-TexturesAheadStarter ([bool]$WorldOn) $WorldGB $GameExe (Get-TexturesAheadFolder $RepoDir $Place) $ExePath }
    # (PLAY was pressed meanwhile: nothing is to read the drive beside the game's start.)
    if ($null -ne $Hold -and $Hold['Ended']) { return @{ Ok = $false; ExitCode = -1; Messages = @(); Last = $null; StdErr = 'the game starts' } }
    $argStr = Get-TexturesAheadArguments -GameExe $GameExe -Action $Action -Mode $Mode -SizeGB $SizeGB -WithChoice:$WithChoice -WorldOn:$WorldOn -WorldGB $WorldGB -PrefixArgs $PrefixArgs
    $psi = New-TexturesAheadStartInfo -ExePath $ExePath -Arguments $argStr -Place $Place -GameDir $GameDir -RepoDir $RepoDir -Menu $Menu -Action $Action -Packed:$Packed
    $p = [Diagnostics.Process]::Start($psi)
    if ($null -ne $Hold) { $Hold['Proc'] = $p }
    try {
        # (Pressed in the very moment between the two lines above: then nobody had it to end.)
        if ($null -ne $Hold -and $Hold['Ended']) { try { $p.Kill() } catch { } }
        $outTask = $p.StandardOutput.ReadToEndAsync()
        $errTask = $p.StandardError.ReadToEndAsync()
        if (-not $p.WaitForExit($TimeoutMs)) {
            try { $p.Kill() } catch { }
            try { [void]$p.WaitForExit(2000) } catch { }
            return @{ Ok = $false; ExitCode = -1; Messages = @(); Last = $null; StdErr = 'timed out' }
        }
        $rawOut = if ($outTask.Wait(2000)) { [string]$outTask.Result } else { '' }
        $rawErr = if ($errTask.Wait(2000)) { [string]$errTask.Result } else { '' }
        $msgs = New-Object System.Collections.Generic.List[hashtable]
        foreach ($line in ($rawOut -split "`r?`n")) {
            $parsed = ConvertFrom-TexturesAheadLine $line
            if ($null -ne $parsed) { [void]$msgs.Add($parsed) }
        }
        $last = if ($msgs.Count -gt 0) { $msgs[$msgs.Count - 1] } else { $null }
        $code = $p.ExitCode
        return @{ Ok = ($code -eq 0); ExitCode = $code; Messages = @($msgs); Last = $last; StdErr = $rawErr.Trim() }
    } finally {
        if ($null -ne $Hold) { $Hold['Proc'] = $null }
        try { $p.Dispose() } catch { }
    }
}

# Starts a streaming background preparation job (no window, Idle priority) and reads JSON lines asynchronously.
function Start-TexturesAheadJob {
    param(
        [Parameter(Mandatory)][string]$ExePath,
        [Parameter(Mandatory)][string]$GameExe,
        [ValidateSet('recommended', 'everything')][string]$Mode = 'recommended',
        [int]$SizeGB = 20,
        [switch]$WorldOn,
        [int]$WorldGB = 0,
        [Parameter(Mandatory)][string]$Folder,
        [string[]]$PrefixArgs = @(),
        $Place = $null,
        [string]$GameDir = '',
        [string]$RepoDir = '',
        $Menu = $null,
        [switch]$Packed
    )
    $stopFile = Get-TexturesAheadStopFile $Folder
    try { if ([IO.File]::Exists($stopFile)) { [IO.File]::Delete($stopFile) } } catch { }

    # (As a rule the question for the state has done this already, beside the window.)
    Add-TexturesAheadStarter ([bool]$WorldOn) $WorldGB $GameExe $Folder $ExePath
    $argStr = Get-TexturesAheadArguments -GameExe $GameExe -Action 'prepare' -Mode $Mode -SizeGB $SizeGB -WorldOn:$WorldOn -WorldGB $WorldGB -PrefixArgs $PrefixArgs
    $psi = New-TexturesAheadStartInfo -ExePath $ExePath -Arguments $argStr -Place $Place -GameDir $GameDir -RepoDir $RepoDir -Menu $Menu -Action 'prepare' -Packed:$Packed
    $proc = New-Object Diagnostics.Process
    $proc.StartInfo = $psi
    [void]$proc.Start()
    try { $proc.PriorityClass = [Diagnostics.ProcessPriorityClass]::Idle } catch { }

    return @{
        Proc          = $proc
        OutTask       = $proc.StandardOutput.ReadLineAsync()
        ErrTask       = $proc.StandardError.ReadLineAsync()
        Folder        = $Folder
        StopFile      = $stopFile
        Mode          = $Mode
        SizeGB        = Resolve-TexturesAheadSizeGB $SizeGB
        WorldOn       = ([bool]$script:TexturesAheadWorld -and [bool]$WorldOn -and $WorldGB -ge $script:TexturesAheadWorldMinGB)
        WorldGB       = if ($WorldGB -ge $script:TexturesAheadWorldMinGB) { Resolve-TexturesAheadWorldGB $WorldGB } else { 0 }
        StopRequested = $false
        LastState     = $null
        LastWorld     = $null
        LastLooking   = $null
        LastStep      = $null
        LastHelps     = $null
        LastStopped   = $null
        LastDone      = $null
        LastFailed    = $null
        History       = (New-Object System.Collections.Generic.List[hashtable])
        Exited        = $false
        ExitCode      = 0
        LastErrorLine = ''
    }
}

function Step-TexturesAheadJob([hashtable]$Job) {
    if ($null -eq $Job -or $Job.Exited) { return $Job }
    $drain = {
        while ($null -ne $Job.OutTask -and $Job.OutTask.IsCompleted) {
            $line = $null
            try { $line = $Job.OutTask.Result } catch { $line = $null }
            if ($null -eq $line) { $Job.OutTask = $null; break }
            $msg = ConvertFrom-TexturesAheadLine $line
            if ($null -ne $msg) {
                [void]$Job.History.Add($msg)
                switch ($msg.Ahead) {
                    'state'   {
                        $Job.LastState = $msg
                        if ($msg.Folder) { $Job.Folder = [string]$msg.Folder; $Job.StopFile = Get-TexturesAheadStopFile $Job.Folder }
                    }
                    'world'   { $Job.LastWorld = $msg }
                    'looking' { $Job.LastLooking = $msg }
                    'step'    { $Job.LastStep = $msg }
                    'helps'   { $Job.LastHelps = $msg }
                    'stopped' { $Job.LastStopped = $msg }
                    'done'    { $Job.LastDone = $msg }
                    'failed'  { $Job.LastFailed = $msg }
                }
            }
            $Job.OutTask = $Job.Proc.StandardOutput.ReadLineAsync()
        }
        while ($null -ne $Job.ErrTask -and $Job.ErrTask.IsCompleted) {
            $eline = $null
            try { $eline = $Job.ErrTask.Result } catch { $eline = $null }
            if ($null -eq $eline) { $Job.ErrTask = $null; break }
            if ($eline.Trim()) { $Job.LastErrorLine = $eline.Trim() }
            $Job.ErrTask = $Job.Proc.StandardError.ReadLineAsync()
        }
    }
    & $drain
    if ($Job.Proc.HasExited) {
        for ($i = 0; $i -lt 5 -and ($null -ne $Job.OutTask -or $null -ne $Job.ErrTask); $i++) {
            if ($null -ne $Job.OutTask) { try { [void]$Job.OutTask.Wait(40) } catch { } }
            if ($null -ne $Job.ErrTask) { try { [void]$Job.ErrTask.Wait(20) } catch { } }
            & $drain
        }
        $Job.Exited = $true
        try { $Job.ExitCode = $Job.Proc.ExitCode } catch { $Job.ExitCode = -1 }
        try { $Job.Proc.Dispose() } catch { }
        try { if ($Job.StopFile -and [IO.File]::Exists($Job.StopFile)) { [IO.File]::Delete($Job.StopFile) } } catch { }
    } elseif ($Job.StopRequested -and $Job.StopFile -and -not [IO.File]::Exists($Job.StopFile)) {
        # (The program takes away what an earlier one left there when it begins. A click on Stop in that moment would be lost with it.)
        try { [IO.File]::WriteAllBytes($Job.StopFile, [byte[]]@()) } catch { }
    }
    return $Job
}

function Request-TexturesAheadStop([hashtable]$Job) {
    if ($null -eq $Job -or $Job.Exited) { return $false }
    $Job.StopRequested = $true
    try {
        $parent = Split-Path -Parent $Job.StopFile
        if ($parent) { [void][IO.Directory]::CreateDirectory($parent) }
        [IO.File]::WriteAllBytes($Job.StopFile, [byte[]]@())
        return $true
    } catch {
        return $false
    }
}

# Returns $true ONLY when the player opted in (textures_ahead_on=1 in launcher.ini) AND `--state` says `part` or `ready`.
# When off, spawns nothing and costs nothing.
function Test-TexturesAheadRunEnabled {
    param(
        [Parameter(Mandatory)][string]$SettingsDir,
        [string]$Exe = '',
        $Place = $null,
        [string]$GameDir = '',
        [string]$Repo = '',
        $Menu = $null,
        [string[]]$PrefixArgs = @()
    )
    if (-not $script:TexturesAheadOffered) { return $false }
    if (-not $SettingsDir -or -not $Exe -or -not $GameDir) { return $false }
    $ini = $null
    try {
        if (Get-Command Read-LauncherIni -ErrorAction SilentlyContinue) { $ini = Read-LauncherIni $SettingsDir }
    } catch { $ini = $null }
    if (-not $ini -or "$($ini[$script:TexturesAheadOnKey])".Trim() -ne '1') { return $false }
    try {
        $res = Invoke-TexturesAheadCommand -ExePath $Exe -GameExe (Get-TexturesAheadGameExe $GameDir) -Action 'state' -PrefixArgs $PrefixArgs -Place $Place -GameDir $GameDir -RepoDir $Repo -Menu $Menu -TimeoutMs 5000 -Packed:(Test-TexturesAheadPackedForGame $ini '' $Repo $Place)
        $st = @($res.Messages | Where-Object { $_.Ahead -eq 'state' } | Select-Object -Last 1)
        return ($st.Count -gt 0 -and $st[0].State -in @('part', 'ready'))
    } catch {
        return $false
    }
}

# True when the processor has 8 threads or less, or 6 cores or less (used when $script:TexturesAheadAskFor = 'weak').
function Test-TexturesAheadWeakCpu([int]$Cores = 0, [int]$Threads = 0) {
    if ($Cores -le 0 -and $Threads -le 0) { return $false }
    return (($Threads -gt 0 -and $Threads -le 8) -or ($Cores -gt 0 -and $Cores -le 6))
}

# Decides whether a click on PLAY should show the one-time "Prepare textures first?" question.
# Uses only state already queried in the background (HasState=$false -> never waits at PLAY).
function Test-TexturesAheadShouldAskOnPlay {
    param(
        [string]$Engine = 'classic',
        [bool]$Offered = [bool]$script:TexturesAheadOffered,
        [string]$Recommend = '',
        [string]$AskFor = '',
        [int]$CpuCores = 0,
        [int]$CpuThreads = 0,
        [bool]$Running = $false,
        [bool]$HasPreparedData = $false,
        [bool]$HasState = $true,
        [string]$StateWord = 'none',
        [string]$Drive = 'unknown',
        [int64]$FreeBytes = -1,
        [hashtable]$LauncherIni = $null,
        [bool]$Interactive = $true,
        [bool]$HasProgram = $true,
        [bool]$HasGameDir = $true,
        [bool]$AskedInSession = $false
    )
    if (-not $Interactive) { return @{ Ask = $false; Why = 'not_interactive' } }
    if (-not $Offered) { return @{ Ask = $false; Why = 'not_offered' } }
    if (-not $Engine -or $Engine.Trim().ToLowerInvariant() -ne 'native') { return @{ Ask = $false; Why = 'not_native' } }
    $recRaw = if ($Recommend) { $Recommend } elseif ($script:TexturesAheadRecommend) { [string]$script:TexturesAheadRecommend } else { 'everything' }
    if ($recRaw.Trim().ToLowerInvariant() -eq 'none') { return @{ Ask = $false; Why = 'recommend_none' } }
    $askForRaw = if ($AskFor) { $AskFor } elseif ($script:TexturesAheadAskFor) { [string]$script:TexturesAheadAskFor } else { 'all' }
    $askForMode = $askForRaw.Trim().ToLowerInvariant()
    if ($askForMode -notin @('all', 'weak', 'none')) { $askForMode = 'all' }
    if ($askForMode -eq 'none') { return @{ Ask = $false; Why = 'ask_for_none' } }
    if ($askForMode -eq 'weak' -and -not (Test-TexturesAheadWeakCpu -Cores $CpuCores -Threads $CpuThreads)) { return @{ Ask = $false; Why = 'not_weak_cpu' } }
    if (-not $HasProgram) { return @{ Ask = $false; Why = 'no_program' } }
    if (-not $HasGameDir) { return @{ Ask = $false; Why = 'no_game' } }
    if ($Running) { return @{ Ask = $false; Why = 'running' } }
    if ($AskedInSession) { return @{ Ask = $false; Why = 'already_asked' } }
    if ($LauncherIni) {
        if ("$($LauncherIni[$script:TexturesAheadAskedKey])".Trim() -eq '1') { return @{ Ask = $false; Why = 'already_asked' } }
        if ("$($LauncherIni[$script:TexturesAheadOnKey])".Trim() -eq '1') { return @{ Ask = $false; Why = 'already_prepared' } }
    }
    if (-not $HasState) { return @{ Ask = $false; Why = 'no_state' } }
    $st = if ($StateWord) { $StateWord.Trim().ToLowerInvariant() } else { 'none' }
    if ($HasPreparedData -or $st -in @('part', 'ready', 'old')) { return @{ Ask = $false; Why = 'already_prepared' } }
    $dk = Resolve-TexturesAheadDriveKind $Drive
    if ($dk -eq 'disk') { return @{ Ask = $false; Why = 'hdd' } }
    if ($dk -ne 'ssd') { return @{ Ask = $false; Why = 'unknown_drive' } }
    $needBytes = [int64]($script:TexturesAheadSliderMinGB + $script:TexturesAheadKeepFreeGB) * 1GB
    if ($FreeBytes -lt 0 -or $FreeBytes -lt $needBytes) { return @{ Ask = $false; Why = 'no_space' } }
    return @{ Ask = $true; Why = '' }
}

# Maps the player's answer ('prepare' | 'play' | 'close') and tick; asked at most once per PC either way.
function Resolve-TexturesAheadPlayAskResult([string]$Choice, [bool]$DontAskAgain = $false) {
    $c = if ($Choice) { $Choice.Trim().ToLowerInvariant() } else { 'close' }
    $action = if ($c -eq 'prepare') { 'prepare' } else { 'play' }
    return @{ Action = $action; MarkAsked = $true; DontAskAgain = $DontAskAgain }
}

# Decides what the "Prepare textures" block beside PLAY shows: hidden, running, ready, or offer.
function Get-TexturesAheadPlayButtonState {
    param(
        [string]$Engine = 'classic',
        [bool]$Offered = [bool]$script:TexturesAheadOffered,
        [bool]$Running = $false,
        [int]$Percent = 0,
        [string]$StateWord = 'none',
        [string]$Drive = 'unknown',
        [int64]$FreeBytes = -1,
        [int64]$UsedBytes = 0,
        [int64]$EverythingBytes = 0,
        [string]$Recommend = ''
    )
    if (-not $Offered -or -not $Engine -or $Engine.Trim().ToLowerInvariant() -ne 'native') { return @{ Visible = $false; Mode = 'hidden'; SizeGB = 0; UseNoneLine = $false; Percent = 0 } }
    $dk = Resolve-TexturesAheadDriveKind $Drive
    if ($dk -eq 'disk') { return @{ Visible = $false; Mode = 'hidden'; SizeGB = 0; UseNoneLine = $false; Percent = 0 } }
    if ($Running) { return @{ Visible = $true; Mode = 'running'; SizeGB = 0; UseNoneLine = $false; Percent = [Math]::Max(0, [Math]::Min(100, $Percent)) } }
    $st = if ($StateWord) { $StateWord.Trim().ToLowerInvariant() } else { 'none' }
    if ($st -eq 'ready') { return @{ Visible = $true; Mode = 'ready'; SizeGB = 0; UseNoneLine = $false; Percent = 100 } }
    $totalFree = if ($FreeBytes -lt 0) { $FreeBytes } else { $FreeBytes + [Math]::Max([int64]0, $UsedBytes) }
    $rec = Resolve-TexturesAheadDefaultChoice -FreeBytes $totalFree -Drive $dk -Recommend $Recommend
    if (-not $rec.Offered -or -not $rec.FitsAny) { return @{ Visible = $false; Mode = 'hidden'; SizeGB = 0; UseNoneLine = $false; Percent = 0 } }
    $allGB = if ($EverythingBytes -gt 0) { [int][Math]::Ceiling([double]$EverythingBytes / 1GB) } else { [int]$script:TexturesAheadEverythingApproxGB }
    $useNone = ($rec.RecommendMode -eq 'none' -or $rec.DriveUnknown)
    $sz = if ($rec.EverythingRecommended) { $allGB } else { [int]$rec.SizeGB }
    return @{ Visible = $true; Mode = 'offer'; SizeGB = $sz; UseNoneLine = $useNone; Percent = 0 }
}

# Builds the extra game environment switches for world archives (LJ TX\73b on post/world-2).
# With the tick OFF, returns @{} (byte for byte as 4444ccbf1).
# (Where packed pieces are chosen or there, and the store is ON: XIAOHU_NATIVE_TEXTURES_AHEAD_PACKED=1 besides, tick or not. Without the choice "Less room" never.)
# With the tick ON, returns ONLY XIAOHU_NATIVE_ARCHIVES_ASKED=1 and (when store is ON) XIAOHU_NATIVE_TEXTURES_AHEAD_RPF=1.
function Get-TexturesAheadRunEnv {
    param(
        [string]$SettingsDir = '',
        [hashtable]$LauncherIni = $null,
        [bool]$StoreOn = $false,
        [string]$Folder = ''
    )
    $out = @{}
    if (-not $script:TexturesAheadOffered) { return $out }
    $ini = $LauncherIni
    if (-not $ini -and $SettingsDir -and (Get-Command Read-LauncherIni -ErrorAction SilentlyContinue)) {
        try { $ini = Read-LauncherIni $SettingsDir } catch { $ini = $null }
    }
    if ($StoreOn -and (Test-TexturesAheadPackedForGame $ini $Folder)) { $out['XIAOHU_NATIVE_TEXTURES_AHEAD_PACKED'] = '1' }
    if (-not $script:TexturesAheadWorld) { return $out }
    $w = Resolve-TexturesAheadSavedWorld $ini
    if (-not $w.On) { return $out }
    if ($StoreOn) { $out['XIAOHU_NATIVE_TEXTURES_AHEAD_RPF'] = '1' }
    $out['XIAOHU_NATIVE_ARCHIVES_ASKED'] = '1'
    return $out
}
