# One-click GTA VI on Xiaohu: DLSS / FSR Super Resolution + frame generation.
# PLAY_FRAMEGEN.cmd runs this. What it does, in order:
#   1. finds the game folder (game_dir.txt in this folder, else near this folder, else a search of every drive; asks if none)
#   2. backs up the saves (7952987A in the folder the game saves to, without temp and older backups), checked by SHA-256
#   3. gets NVIDIA's DLSS files once (scripts\get-nvidia-sdks.ps1, from github.com/NVIDIA-RTX/Streamline)
#   4. starts scripts\play-foxhound.ps1, which locates victory.exe / victory.exe (building release if needed)
# Modes: 1 Series X 1440p + frame generation 2x
#        2 Series X 1440p, no frame generation
#        3 Series S 1080p + frame generation 2x (Recommended, default)
#        4 Series X 1440p + frame generation 2x (same as mode 1)
#        5 EXTREME: Series S 1080p + frame generation 2x + uncapped FPS + big pools
#        6 EXTREME: Series X 1440p + frame generation 2x + uncapped FPS + big pools
#        7 LOW SPEC (8 GB cards): Series S 1080p + frame generation 2x + the 8 GB profile
#          (less texture memory, a little softer; it turns itself on anyway on a card under 10 GB)
#        9 Series X 1080p + frame generation 2x (Series X detail at 1920x1080 output)
# Render scale (DLSS and FSR): -RenderScale medium|high (or GTA6_RENDER_SCALE=medium|high|0.33..1.0).
#   medium = 0.58 (Recommended, default); high = 0.75 (sharper, slower with ray tracing on).
param(
    [ValidateSet('1', '2', '3', '4', '5', '6', '7', '9')][string]$Mode = '3',
    [string]$GameDir = '',
    # Render scale for DLSS and FSR: medium (0.58, Recommended) or high (0.75), or 0.33..1.0. Reads GTA6_RENDER_SCALE if empty.
    [string]$RenderScale = '',
    [switch]$Check,
    [switch]$PreloadOnly,
    [switch]$NoBackup,
    # Enable facial mesh relocation compute to fix missing character face meshes.
    [switch]$FaceMeshFix,
    # 16 GB RAM profile: Series S, no frame generation, lower texture/worker/staging memory caps.
    [switch]$Ram16,
    # Console menu pre-check: print the Windows 10 NVIDIA driver update advice once before the mode menu, then exit.
    [switch]$DriverAdvicePrompt,
    # Print the console menu number without opening the game or asking for its folder.
    [switch]$RecommendedMenuMode
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent

function Format-BackupByteSize([int64]$Bytes) {
    $inv = [Globalization.CultureInfo]::InvariantCulture
    if ($Bytes -ge 1GB) { return ([string]::Format($inv, '{0:0.0} GB', ($Bytes / 1GB))) }
    if ($Bytes -ge 1MB) { return ([string]::Format($inv, '{0:0.0} MB', ($Bytes / 1MB))) }
    if ($Bytes -ge 1KB) { return ([string]::Format($inv, '{0:0} KB', ($Bytes / 1KB))) }
    return ([string]::Format($inv, '{0} B', [Math]::Max([int64]0, $Bytes)))
}

function Test-IsReparsePoint([IO.FileSystemInfo]$Item) {
    if ($null -eq $Item) { return $false }
    return [bool]($Item.Attributes -band [IO.FileAttributes]::ReparsePoint)
}

function Get-SafeDirectoryStats([string]$DirPath) {
    $bytes = [int64]0
    $hasLink = $false
    try {
        $rootInfo = New-Object IO.DirectoryInfo($DirPath)
        if (-not $rootInfo.Exists) { return @{ Bytes = [int64]0; HasReparsePoint = $false } }
        if (Test-IsReparsePoint $rootInfo) { return @{ Bytes = [int64]0; HasReparsePoint = $true } }
        $stack = New-Object 'System.Collections.Generic.Stack[IO.DirectoryInfo]'
        $stack.Push($rootInfo)
        while ($stack.Count -gt 0) {
            $cur = $stack.Pop()
            foreach ($f in $cur.EnumerateFiles()) {
                if (Test-IsReparsePoint $f) { $hasLink = $true; return @{ Bytes = $bytes; HasReparsePoint = $true } }
                $bytes += $f.Length
            }
            foreach ($d in $cur.EnumerateDirectories()) {
                if (Test-IsReparsePoint $d) { $hasLink = $true; return @{ Bytes = $bytes; HasReparsePoint = $true } }
                $stack.Push($d)
            }
        }
    } catch {
        return @{ Bytes = $bytes; HasReparsePoint = $hasLink; Failed = $true }
    }
    return @{ Bytes = $bytes; HasReparsePoint = $hasLink; Failed = $false }
}

function Get-LauncherSaveBackups {
    param(
        [Parameter(Mandatory)][string]$BackupRoot,
        [string]$TitleId = '7952987A'
    )
    if (-not $BackupRoot -or -not $TitleId) { return @() }
    try {
        $rootInfo = New-Object IO.DirectoryInfo($BackupRoot)
        if (-not $rootInfo.Exists) { return @() }
        $rx = '^' + [regex]::Escape($TitleId) + '-(\d{8}-\d{6})-before-nvidia$'
        $inv = [Globalization.CultureInfo]::InvariantCulture
        $out = New-Object 'System.Collections.Generic.List[object]'
        foreach ($d in $rootInfo.EnumerateDirectories()) {
            if (Test-IsReparsePoint $d) { continue }
            if ($d.Name -notmatch $rx) { continue }
            $ts = [DateTime]::MinValue
            if (-not [DateTime]::TryParseExact($Matches[1], 'yyyyMMdd-HHmmss', $inv, [Globalization.DateTimeStyles]::None, [ref]$ts)) { continue }
            $out.Add([pscustomobject]@{
                Name      = $d.Name
                FullName  = $d.FullName
                Timestamp = $ts
            })
        }
        return @($out.ToArray() | Sort-Object -Property @{ Expression = 'Timestamp'; Descending = $true }, @{ Expression = 'Name'; Descending = $true })
    } catch {
        return @()
    }
}

function Clear-OldBackupTempDumps {
    param(
        [Parameter(Mandatory)][string]$BackupRoot,
        [string]$TitleId = '7952987A',
        [int]$MaxFiles = 16,
        [int]$MaxBackupsScanned = 25,
        [int]$MaxMilliseconds = 400
    )
    $deletedCount = 0
    $deletedBytes = [int64]0
    $hitLimit = $false
    if (-not $BackupRoot -or $MaxFiles -le 0 -or $MaxBackupsScanned -le 0) {
        return @{ DeletedCount = 0; DeletedBytes = [int64]0; HitLimit = $false }
    }
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $backups = @(Get-LauncherSaveBackups -BackupRoot $BackupRoot -TitleId $TitleId)
    $scanned = 0
    foreach ($b in $backups) {
        if ($deletedCount -ge $MaxFiles -or $scanned -ge $MaxBackupsScanned -or ($scanned -gt 0 -and $MaxMilliseconds -gt 0 -and $sw.ElapsedMilliseconds -ge $MaxMilliseconds)) {
            $hitLimit = $true
            break
        }
        $tempPath = Join-Path $b.FullName 'temp'
        if (-not [IO.Directory]::Exists($tempPath)) { continue }
        try {
            $tempInfo = New-Object IO.DirectoryInfo($tempPath)
            if (Test-IsReparsePoint $tempInfo) { continue }
            # Only a backup that still holds a dump counts: with many cleared ones in front the older were never reached.
            $dump = $null
            foreach ($d in $tempInfo.EnumerateFiles('*.dmp', [IO.SearchOption]::AllDirectories)) { $dump = $d; break }
            if (-not $dump) { continue }
            $scanned++
            $stack = New-Object 'System.Collections.Generic.Stack[IO.DirectoryInfo]'
            $stack.Push($tempInfo)
            while ($stack.Count -gt 0) {
                if ($deletedCount -ge $MaxFiles -or ($deletedCount -gt 0 -and $MaxMilliseconds -gt 0 -and $sw.ElapsedMilliseconds -ge $MaxMilliseconds)) {
                    $hitLimit = $true
                    break
                }
                $cur = $stack.Pop()
                foreach ($f in $cur.EnumerateFiles()) {
                    if (Test-IsReparsePoint $f) { continue }
                    if ($f.Extension -ine '.dmp') { continue }
                    try {
                        $len = $f.Length
                        [IO.File]::Delete($f.FullName)
                        $deletedCount++
                        $deletedBytes += $len
                    } catch { }
                    if ($deletedCount -ge $MaxFiles -or ($MaxMilliseconds -gt 0 -and $sw.ElapsedMilliseconds -ge $MaxMilliseconds)) {
                        $hitLimit = $true
                        break
                    }
                }
                if ($hitLimit) { break }
                foreach ($sub in $cur.EnumerateDirectories()) {
                    if (-not (Test-IsReparsePoint $sub)) { $stack.Push($sub) }
                }
            }
        } catch { }
    }
    return @{ DeletedCount = $deletedCount; DeletedBytes = [int64]$deletedBytes; HitLimit = $hitLimit }
}

function Clear-LiveTempDumps {
    param(
        [Parameter(Mandatory)][string]$LiveDataDir,
        [int]$KeepNewest = 5
    )
    $deletedCount = 0
    $deletedBytes = [int64]0
    if (-not $LiveDataDir) { return @{ DeletedCount = 0; DeletedBytes = [int64]0 } }
    $tempPath = Join-Path $LiveDataDir 'temp'
    if (-not [IO.Directory]::Exists($tempPath)) { return @{ DeletedCount = 0; DeletedBytes = [int64]0 } }
    $keep = [Math]::Max(1, $KeepNewest)
    try {
        $tempInfo = New-Object IO.DirectoryInfo($tempPath)
        if (Test-IsReparsePoint $tempInfo) { return @{ DeletedCount = 0; DeletedBytes = [int64]0 } }
        $dumps = New-Object 'System.Collections.Generic.List[IO.FileInfo]'
        $stack = New-Object 'System.Collections.Generic.Stack[IO.DirectoryInfo]'
        $stack.Push($tempInfo)
        while ($stack.Count -gt 0) {
            $cur = $stack.Pop()
            foreach ($f in $cur.EnumerateFiles()) {
                if (-not (Test-IsReparsePoint $f) -and $f.Extension -ieq '.dmp') { $dumps.Add($f) }
            }
            foreach ($sub in $cur.EnumerateDirectories()) {
                if (-not (Test-IsReparsePoint $sub)) { $stack.Push($sub) }
            }
        }
        if ($dumps.Count -le $keep) { return @{ DeletedCount = 0; DeletedBytes = [int64]0 } }
        $ordered = @($dumps.ToArray() | Sort-Object -Property @{ Expression = 'LastWriteTimeUtc'; Descending = $true }, @{ Expression = 'CreationTimeUtc'; Descending = $true }, @{ Expression = 'Name'; Descending = $true })
        for ($i = $keep; $i -lt $ordered.Count; $i++) {
            try {
                $len = $ordered[$i].Length
                [IO.File]::Delete($ordered[$i].FullName)
                $deletedCount++
                $deletedBytes += $len
            } catch { }
        }
    } catch { }
    return @{ DeletedCount = $deletedCount; DeletedBytes = [int64]$deletedBytes }
}

function Format-SaveCleanupSummary {
    param(
        [int]$OldTempDumps = 0,
        [int]$LiveTempDumps = 0,
        [int64]$TotalBytes = 0
    )
    $parts = @()
    $totalDumps = $OldTempDumps + $LiveTempDumps
    if ($totalDumps -gt 0) {
        $parts += ('{0} old crash {1}' -f $totalDumps, $(if ($totalDumps -eq 1) { 'dump' } else { 'dumps' }))
    }
    if ($parts.Count -eq 0) { return '' }
    return ('Cleared {0} ({1} freed).' -f ($parts -join ' and '), (Format-BackupByteSize $TotalBytes))
}

# Only crash dumps are cleared. The backups themselves are never thinned out: a rule that counts starts cannot tell
# the last good save from the bad ones made after it, and without the dumps a backup is a few MB.
function Invoke-SaveBackupMaintenance {
    param(
        [string]$BackupRoot = '',
        [string]$LiveDataDir = '',
        [string]$TitleId = '7952987A',
        [int]$KeepLiveDumps = 5,
        [int]$MaxOldDumpFiles = 16,
        [int]$MaxOldBackupsScanned = 25,
        [int]$MaxOldDumpMilliseconds = 400
    )
    $oldDumps = if ($BackupRoot) {
        Clear-OldBackupTempDumps -BackupRoot $BackupRoot -TitleId $TitleId -MaxFiles $MaxOldDumpFiles -MaxBackupsScanned $MaxOldBackupsScanned -MaxMilliseconds $MaxOldDumpMilliseconds
    } else {
        @{ DeletedCount = 0; DeletedBytes = [int64]0; HitLimit = $false }
    }
    $liveDumps = if ($LiveDataDir) {
        Clear-LiveTempDumps -LiveDataDir $LiveDataDir -KeepNewest $KeepLiveDumps
    } else {
        @{ DeletedCount = 0; DeletedBytes = [int64]0 }
    }
    $totalBytes = [int64]$oldDumps.DeletedBytes + [int64]$liveDumps.DeletedBytes
    $summary = Format-SaveCleanupSummary -OldTempDumps $oldDumps.DeletedCount -LiveTempDumps $liveDumps.DeletedCount -TotalBytes $totalBytes
    return @{
        OldTempDumps  = $oldDumps.DeletedCount
        LiveTempDumps = $liveDumps.DeletedCount
        TotalBytes    = $totalBytes
        Summary       = $summary
    }
}

# Whether the game may still play from 00000000, where earlier versions kept the saves of a player whose game folder
# names no title ID: it holds saves, and they were not brought over to $TitleId yet (as plays_on_zero_id in
# apps\xiaohu\src\run.rs decides it). Once they were, 00000000 is an old copy that never changes.
function Test-ZeroIdSaves([string]$DataDir, [string]$TitleId = '7952987A') {
    $anyFile = {
        param($d)
        if (-not [IO.Directory]::Exists($d)) { return $false }
        foreach ($f in [IO.Directory]::EnumerateFiles($d, '*', [IO.SearchOption]::AllDirectories)) { return $true }
        return $false
    }
    try {
        if (-not (& $anyFile (Join-Path $DataDir '00000000\saves'))) { return $false }
        $title = Join-Path $DataDir $TitleId
        if (-not (& $anyFile (Join-Path $title 'saves'))) { return $true }
        return @(Get-ChildItem -LiteralPath (Join-Path $title 'save-backups') -Filter 'zero-id-recovery-*' -ErrorAction SilentlyContinue).Count -eq 0
    } catch { return $true }
}

# Copies what the game saved under $DataDir into the new folder $Destination and compares every file by its hash.
# Left out: temp (the title's scratch drive), half-done imports, and save-backups, the game's own older copies: they were
# copied again at every start, five sixths of each backup. What the game does not renew there (zips of an import,
# recovered 00000000 folders, anything the player put there) is kept once, in $KeptRoot\<title>-imports.
# Throws when saves or storage cannot be copied. Bad: files of saves and storage that differ from their source. Other:
# logs, settings and older zips that could not be copied; the saves are whole without them. Deletes nothing.
function Backup-GameSaves {
    param(
        [Parameter(Mandatory)][string]$DataDir,
        [Parameter(Mandatory)][string]$Destination,
        [string]$KeptRoot = '',
        [string]$TitleId = '7952987A'
    )
    $out = @{ Files = 0; Bad = 0; Other = 0; Kept = 0 }
    $title = Join-Path $DataDir $TitleId
    $sets = @()
    if (Test-Path -LiteralPath $title -PathType Container) { $sets += @{ From = $title; To = $Destination } }
    if (Test-ZeroIdSaves $DataDir $TitleId) { $sets += @{ From = (Join-Path $DataDir '00000000'); To = (Join-Path $Destination '00000000') } }
    foreach ($set in $sets) {
        $null = New-Item -ItemType Directory -Force -Path $set.To -ErrorAction Stop
        $base = (Get-Item -LiteralPath $set.From -Force -ErrorAction Stop).FullName.TrimEnd('\')
        foreach ($part in @(Get-ChildItem -LiteralPath $base -Force -ErrorAction Stop)) {
            if ($part.PSIsContainer -and ($part.Name -in 'temp', 'save-backups' -or $part.Name -like '.tmp-*' -or $part.Name -like '.import-apply-*' -or $part.Name -like 'import-not-applied-*')) { continue }
            $vital = $part.PSIsContainer -and $part.Name -in 'saves', 'storage'
            try { Copy-Item -LiteralPath $part.FullName -Destination $set.To -Recurse -Force -ErrorAction Stop }
            catch {
                if ($vital) { throw }
                $out.Other++
                continue
            }
            $files = @(if ($part.PSIsContainer) { Get-ChildItem -LiteralPath $part.FullName -Recurse -File -ErrorAction Stop } else { $part })
            foreach ($f in $files) {
                $same = $false
                try {
                    $copy = Join-Path $set.To $f.FullName.Substring($base.Length)
                    $same = (Test-Path -LiteralPath $copy) -and (Get-FileHash -LiteralPath $f.FullName -ErrorAction Stop).Hash -eq (Get-FileHash -LiteralPath $copy -ErrorAction Stop).Hash
                } catch { }
                $out.Files++
                if (-not $same) { if ($vital) { $out.Bad++ } else { $out.Other++ } }
            }
        }
    }
    $older = Join-Path $title 'save-backups'
    if ($KeptRoot -and (Test-Path -LiteralPath $older -PathType Container)) {
        $keptDir = Join-Path $KeptRoot "$TitleId-imports"
        foreach ($item in @(Get-ChildItem -LiteralPath $older -Force -ErrorAction SilentlyContinue)) {
            # The game's own copies, which it renews; half-done ones; and this launcher's, if its folder is this one.
            if ($item.Name -match '^saves-\d{8}-\d{6}(-[1-9]\d*)?$' -or $item.Name -like '.tmp-*' -or $item.Name -like "$TitleId-*") { continue }
            $to = Join-Path $keptDir $item.Name
            if (Test-Path -LiteralPath $to) { continue }
            try {
                $null = New-Item -ItemType Directory -Force -Path $keptDir -ErrorAction Stop
                # Under another name until it is whole.
                $half = "$to.half-$PID-$([DateTime]::Now.Ticks)"
                Copy-Item -LiteralPath $item.FullName -Destination $half -Recurse -Force -ErrorAction Stop
                Move-Item -LiteralPath $half -Destination $to -ErrorAction Stop
                $out.Kept++
            } catch { $out.Other++ }
        }
    }
    return $out
}

if ($MyInvocation.InvocationName -eq '.') { return }

if ($DriverAdvicePrompt) {
    $ErrorActionPreference = 'Continue'
    try {
        . (Join-Path $PSScriptRoot 'launch-checks.ps1')
        $adapter = Get-NamedLine 'ADAPTER' (Read-VictorySettingsMap (Join-Path $repo 'victory-settings.txt'))
        $sel = if (Get-Command Get-SelectedCard -ErrorAction SilentlyContinue) { Get-SelectedCard $adapter } else { $null }
        if ($sel -and (Get-Command Get-NvidiaDriverAdvice -ErrorAction SilentlyContinue)) {
            $adv = Get-NvidiaDriverAdvice (Get-WindowsBuildNumber) ([string]$sel.Name) ([string]$sel.DriverVersion)
            $null = Show-ConsoleNvidiaDriverAdvice $adv
        }
    } catch { }
    exit 0
}

# Title pipeline hashes: face mesh relocation and atmospheric scatter / heat haze.
# Both now run by default (VICTORY_LEAVE_OUT is left unset).
$FACE_MESH_RELOCATION_HASH = '02384a60fda6f2d0'
$HEAT_HAZE_HASH = '731a39171b568298'

# A game folder holds the executable and its data (a lone copy of the exe does not count). Paths are taken as they
# are written (a folder may be called "[Repack]"); one that cannot be a path at all is simply not a game folder.
function Test-GameDir([string]$d) {
    try {
        if (-not $d -or -not (Test-Path -LiteralPath (Join-Path $d 'game_scarlett_master.exe'))) { return $false }
        return (Test-Path -LiteralPath (Join-Path $d 'shaders.rpf')) -or (Test-Path -LiteralPath (Join-Path $d 'MicrosoftGame.config'))
    } catch { return $false }
}
function Find-GameDir {
    $txt = Join-Path $repo 'game_dir.txt'
    if (Test-Path -LiteralPath $txt) {
        $first = Get-Content -LiteralPath $txt -Encoding UTF8 -TotalCount 1
        $d = if ($first) { "$first".Trim().Trim('"') } else { '' }
        if (Test-GameDir $d) { return $d }
    }
    # Near this folder first: it is usually put beside the game folder, or inside it. Three levels up, and the
    # folders next to each of them.
    $up = Split-Path $repo -Parent
    for ($i = 0; $i -lt 3 -and $up; $i++) {
        if (Test-GameDir $up) { return $up }
        foreach ($c in @(Get-ChildItem -LiteralPath $up -Directory -ErrorAction SilentlyContinue)) { if (Test-GameDir $c.FullName) { return $c.FullName } }
        $up = Split-Path $up -Parent
    }
    foreach ($drive in (Get-PSDrive -PSProvider FileSystem | Where-Object { $null -ne $_.Free })) {
        $cands = @(Get-ChildItem -LiteralPath $drive.Root -Directory -ErrorAction SilentlyContinue)
        $cands += @($cands | ForEach-Object { Get-ChildItem -LiteralPath $_.FullName -Directory -ErrorAction SilentlyContinue })
        foreach ($c in $cands) { if (Test-GameDir $c.FullName) { return $c.FullName } }
    }
    return $null
}

if (-not $RecommendedMenuMode -and -not $GameDir) { $GameDir = Find-GameDir }
if (-not $RecommendedMenuMode -and -not (Test-GameDir $GameDir)) {
    Write-Host 'Game folder not found. It is the folder that holds game_scarlett_master.exe with its data beside it.'
    # Asked for here and kept in game_dir.txt, so it is asked once (not when only checking).
    while (-not $Check -and [Environment]::UserInteractive) {
        $typed = Read-Host 'Paste its full path and press Enter (just Enter: give up)'
        if (-not $typed) { break }
        $typed = $typed.Trim().Trim('"')
        if (Test-GameDir $typed) {
            $typed = (Resolve-Path -LiteralPath $typed).Path
            try {
                [System.IO.File]::WriteAllText((Join-Path $repo 'game_dir.txt'), $typed, (New-Object System.Text.UTF8Encoding($false)))
                Write-Host "Saved in game_dir.txt: $typed"
            } catch { Write-Host "Could not write game_dir.txt here (it will be asked again next time): $typed" }
            $GameDir = $typed
            break
        }
        Write-Host "No game_scarlett_master.exe with its data in: $typed"
    }
    if (-not (Test-GameDir $GameDir)) {
        Write-Host 'Put its full path on the first line of game_dir.txt in this folder, for example D:\Games\GTA VI'
        exit 1
    }
}
if (-not $RecommendedMenuMode) { $gameExe = Join-Path $GameDir 'game_scarlett_master.exe' }

function Resolve-StartRenderScale([string]$ParamVal, [string]$EnvVal) {
    $raw = if ($ParamVal -and $ParamVal.Trim()) { $ParamVal.Trim() } elseif ($EnvVal -and $EnvVal.Trim()) { $EnvVal.Trim() } else { '' }
    $t = $raw.ToLowerInvariant()
    if (-not $t -or $t -eq 'medium') {
        return @{ Choice = 'medium'; Value = '0.58'; Label = 'Medium (0.58, Recommended)'; Fallback = $false }
    }
    if ($t -eq 'high') {
        return @{ Choice = 'high'; Value = '0.75'; Label = 'High (0.75)'; Fallback = $false }
    }
    $num = 0.0
    if ([double]::TryParse($t, [Globalization.NumberStyles]::Float, [Globalization.CultureInfo]::InvariantCulture, [ref]$num) -and $num -ge 0.33 -and $num -le 1.0) {
        if ([math]::Abs($num - 0.5) -lt 0.0001) {
            return @{ Choice = 'medium'; Value = '0.58'; Label = 'Medium (0.58, Recommended)'; Fallback = $false }
        }
        if ([math]::Abs($num - 0.75) -lt 0.0001) {
            return @{ Choice = 'high'; Value = '0.75'; Label = 'High (0.75)'; Fallback = $false }
        }
        $fmt = $num.ToString('0.####', [Globalization.CultureInfo]::InvariantCulture)
        return @{ Choice = 'custom'; Value = $fmt; Label = "Custom ($fmt)"; Fallback = $false }
    }
    return @{ Choice = 'medium'; Value = '0.58'; Label = 'Medium (0.58, Recommended)'; Fallback = $true; Raw = $raw }
}
$scaleInfo = Resolve-StartRenderScale $RenderScale $env:GTA6_RENDER_SCALE
$dlssPreset = if ($scaleInfo.Choice -eq 'high') { 'quality' } else { 'performance' }

$slDefault = Join-Path $repo 'nvidia-sdk\Streamline\bin\x64'
$sl = if ($env:VICTORY_STREAMLINE_DIR) { $env:VICTORY_STREAMLINE_DIR } elseif ($env:XIAOHU_DLSS_PATH) { $env:XIAOHU_DLSS_PATH } else { $slDefault }
$slCustom = [bool]($env:VICTORY_STREAMLINE_DIR -or $env:XIAOHU_DLSS_PATH)
# The checks play-foxhound.ps1 makes before the game loads (scripts\launch-checks.ps1; GPU scheduling read there).
$checks = $false
try { . (Join-Path $PSScriptRoot 'launch-checks.ps1'); $checks = [bool](Get-Command Format-LaunchChecks -ErrorAction SilentlyContinue) } catch { }
$victory = if ($checks -and (Get-Command Resolve-XiaohuExe -ErrorAction SilentlyContinue)) { Resolve-XiaohuExe $repo 'release' } else { '' }
if (-not $victory) {
    $v1 = Join-Path $repo 'target\release\victory.exe'
    $v2 = Join-Path $repo 'target\release\victory.exe'
    $victory = if (Test-Path -LiteralPath $v1) { $v1 } elseif (Test-Path -LiteralPath $v2) { $v2 } else { '' }
}
if (-not $slCustom -and $checks -and (Get-Command Get-DlssDir -ErrorAction SilentlyContinue)) { $sl = Get-DlssDir $repo }
$savedFgType = ''
$savedScaleOverride = ''
$menuFile = Join-Path $repo 'victory-settings.txt'
$menuLines = if (Test-Path -LiteralPath $menuFile) {
    if ($checks -and (Get-Command Read-VictorySettingsLines -ErrorAction SilentlyContinue)) {
        Read-VictorySettingsLines $menuFile
    } else {
        Get-Content -LiteralPath $menuFile -ErrorAction SilentlyContinue
    }
} else { @() }
$adapter = if ($checks) { Get-NamedLine 'ADAPTER' (Read-VictorySettingsMap $menuFile) } else { '' }
foreach ($line in $menuLines) {
    if ($line -match '^\s*VICTORY_MENU_FG_TYPE\s*=(.+)$') { $savedFgType = $Matches[1].Trim() }
    elseif ($line -match '^\s*(VICTORY_MENU_DLSS|XIAOHU_UPSCALER_SCALE|VICTORY_UPSCALER_SCALE)\s*=(.+)$') {
        $sv = $Matches[2].Trim()
        if ($sv) { $savedScaleOverride = "$($Matches[1])=$sv" }
    }
    elseif ($line -match '^\s*VICTORY_STREAMLINE_DIR\s*=(.*)$') {
        $v = $Matches[1].Trim()
        if ($v) { $sl = $v; $slCustom = $true }
        else { $sl = if ($env:VICTORY_STREAMLINE_DIR) { $env:VICTORY_STREAMLINE_DIR } else { $slDefault }; $slCustom = [bool]$env:VICTORY_STREAMLINE_DIR }
    }
}
$selectedCard = if ($checks -and (Get-Command Get-SelectedCard -ErrorAction SilentlyContinue)) { Get-SelectedCard $adapter } else { $null }
$gpuName = if ($selectedCard) { [string]$selectedCard.Name } elseif ($checks) { Get-CardOwnMB $adapter -NameOnly } else { '' }
if ($selectedCard -and $selectedCard.Name) {
    $noMeshAdvice = Get-NoMeshShaderAdvice $selectedCard.Name
    if ($noMeshAdvice) { Write-Warning "$($selectedCard.Name): $noMeshAdvice" }
    $noRtAdvice = Get-NoRtCardAdvice $selectedCard.Name
    if ($noRtAdvice) { Write-Warning "$($selectedCard.Name): $noRtAdvice" }
}
$gpuDriver = if ($selectedCard) { [string]$selectedCard.DriverVersion } else { '' }
if (-not $gpuName) {
    $gpus = @(Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue)
    $pickedGpu = $gpus | Where-Object { $_.Name -match 'NVIDIA' } | Select-Object -First 1
    if (-not $pickedGpu) {
        $pickedGpu = $gpus | Where-Object { $_.Name -match 'Radeon|\bAMD\b' } | Select-Object -First 1
    }
    if (-not $pickedGpu) {
        $pickedGpu = $gpus | Where-Object { $_.Name -match '\bArc(?:\(TM\))?\s+(?:Pro\b|Mobile\b|[AB]\d{2,3}M?\b)' } | Select-Object -First 1
    }
    if (-not $pickedGpu) {
        $pickedGpu = $gpus | Where-Object { $_.Name -match '\bIntel\b' } | Select-Object -First 1
    }
    if ($pickedGpu) {
        $gpuName = [string]$pickedGpu.Name
        if (-not $gpuDriver) { $gpuDriver = [string]$pickedGpu.DriverVersion }
    }
}
if ($env:XIAOHU_AUTO_PROFILE -eq '1' -and $checks -and -not $Ram16 -and -not $PSBoundParameters.ContainsKey('Mode')) {
    $ini = @{}
    foreach ($line in (Get-Content -LiteralPath (Join-Path $repo 'launcher.ini') -ErrorAction SilentlyContinue)) {
        if ($line -match '^\s*(mode|mode_chosen)\s*=(.*)$') { $ini[$Matches[1]] = $Matches[2].Trim() }
    }
    $saved = $ini['mode']
    if ($saved -in @('1','2','4','5','6','7','9','16') -or ($saved -eq '3' -and $ini['mode_chosen'] -eq '1')) {
        $choice = $saved
    } else {
        $ramMB = 0
        try { $ramMB = [int64]((Get-CimInstance Win32_ComputerSystem -OperationTimeoutSec 3 -ErrorAction Stop).TotalPhysicalMemory / 1MB) } catch { }
        $choice = Get-AutoProfileMode $ramMB $gpuName $selectedCard.DedicatedMB (Get-AutoProfileCores)
    }
    if ($choice -eq '16') { $Ram16 = $true } else { $Mode = $choice }
}
if ($RecommendedMenuMode) {
    if ($Ram16) { '8' } else { $Mode }
    exit 0
}
if ($Ram16) {
    $opts = @{ SeriesS = $true; Res = '1080'; Dlss = $dlssPreset; RenderScale = $scaleInfo.Value; Ram16 = $true }
    $what = '16 GB RAM profile: Series S 1080p, no frame generation, lower texture/worker/staging memory'
} else {
    switch ($Mode) {
        '1' { $opts = @{ Dlss = $dlssPreset; RenderScale = $scaleInfo.Value; FrameGen = $true }; $what = 'Series X 2560x1440, frame generation 2x' }
        '2' { $opts = @{ Dlss = $dlssPreset; RenderScale = $scaleInfo.Value }; $what = 'Series X 2560x1440, no frame generation' }
        '3' { $opts = @{ SeriesS = $true; Res = '1080'; Dlss = $dlssPreset; RenderScale = $scaleInfo.Value; FrameGen = $true }; $what = 'Series S 1080p, frame generation 2x (Recommended, default)' }
        '4' { $opts = @{ Dlss = $dlssPreset; RenderScale = $scaleInfo.Value; FrameGen = $true }; $what = 'Series X 2560x1440, frame generation 2x (same as mode 1)' }
        '5' { $opts = @{ SeriesS = $true; Res = '1080'; Dlss = $dlssPreset; RenderScale = $scaleInfo.Value; FrameGen = $true; Fps = 1000 }; $what = 'EXTREME: Series S 1080p, frame generation 2x, no cap, big pools' }
        '6' { $opts = @{ Dlss = $dlssPreset; RenderScale = $scaleInfo.Value; FrameGen = $true; Fps = 1000 }; $what = 'EXTREME: Series X 2560x1440, frame generation 2x, no cap, big pools' }
        '7' { $opts = @{ SeriesS = $true; Res = '1080'; Dlss = $dlssPreset; RenderScale = $scaleInfo.Value; FrameGen = $true; Card8GB = $true }; $what = 'LOW SPEC: Series S 1080p, frame generation 2x, the 8 GB profile (less texture memory)' }
        '9' { $opts = @{ Res = '1080'; Dlss = $dlssPreset; RenderScale = $scaleInfo.Value; FrameGen = $true }; $what = 'Series X 1920x1080, frame generation 2x (Series X detail at 1080p)' }
    }
}
$driverAdvice = if ($checks -and (Get-Command Get-NvidiaDriverAdvice -ErrorAction SilentlyContinue)) {
    Get-NvidiaDriverAdvice (Get-WindowsBuildNumber) $gpuName $gpuDriver
} else { $null }
$noDlss = $checks -and (Test-CardWithoutDlss $gpuName)
$amdFsr4 = $checks -and (Test-AmdFsr4Card $gpuName)
$intelCard = if ($checks -and (Get-Command Test-IntelCard -ErrorAction SilentlyContinue)) { Test-IntelCard $gpuName } else { [bool]($gpuName -and ($gpuName -match '\bIntel\b')) }
$xessDir = if ($env:XIAOHU_XESS_PATH) { $env:XIAOHU_XESS_PATH } elseif ($env:VICTORY_XESS_PATH) { $env:VICTORY_XESS_PATH } else { Join-Path $repo 'xess' }
$hasIntelXess = $intelCard -and (Test-Path -LiteralPath (Join-Path $xessDir 'libxess.dll') -PathType Leaf)
if ($hasIntelXess) { $what = "$what (Intel XeSS)" }
elseif ($intelCard) { $what = "$what (AMD FSR 3.1)" }
elseif ($noDlss -and -not $amdFsr4) { $what = 'Series S, PC FSR upscaling, no frame generation' }
elseif ($amdFsr4) { $what = "$what (AMD FSR 3.1/4)" }
$hags = if ($checks) { Get-HagsState } else { '' }
$hagsText = switch ($hags) {
    'on' { 'on' }
    'default' { 'default (on in Windows 11)' }
    'off' { if ($checks -and -not (Test-NeedsHags $gpuName $(if ($savedFgType) { $savedFgType } else { 'auto' }))) { 'off (not needed: this start does not use DLSS frame generation)' } else { 'off: DLSS frame generation needs it (Settings > System > Display > Graphics)' } }
    default { 'not read' }
}

if ($Check) {
    $hasDlss = if ($checks -and (Get-Command Test-DlssFiles -ErrorAction SilentlyContinue)) { Test-DlssFiles $sl } else { (Test-Path -LiteralPath (Join-Path $sl 'nvngx_dlss.dll')) -or (Test-Path -LiteralPath (Join-Path $sl 'sl.interposer.dll')) }
    $builtLabel = if ($victory -and (Test-Path -LiteralPath $victory)) { "yes ($([IO.Path]::GetFileName($victory)))" } else { $(if (Test-Path -LiteralPath (Join-Path $repo 'RELEASE\MANIFEST.txt')) { 'NO: victory.exe is missing (look in the quarantine of your virus scanner, or unpack the zip again)' } else { 'no (built at first start)' }) }
    $d3d12Ready = ($victory -and (Test-Path -LiteralPath (Join-Path (Split-Path -Parent $victory) 'D3D12\D3D12Core.dll'))) -or
        (Test-Path -LiteralPath (Join-Path $repo 'target\release\D3D12\D3D12Core.dll')) -or
        (Test-Path -LiteralPath (Join-Path $repo 'D3D12\D3D12Core.dll')) -or
        (Test-Path -LiteralPath (Join-Path $repo 'bin\D3D12\D3D12Core.dll'))
    Write-Host "repo:    $repo"
    Write-Host "game:    $gameExe"
    Write-Host "mode:    $(if ($Ram16) { '16gb' } else { $Mode }) ($what)"
    $upscalerKind = if ($amdFsr4) { 'AMD FSR 3.1/4' } elseif ($hasIntelXess) { 'Intel XeSS' } elseif ($intelCard) { 'AMD FSR 3.1' } elseif ($noDlss) { 'PC FSR' } else { 'DLSS' }
    $scaleEnvNote = if ($savedScaleOverride) {
        "overridden by victory-settings.txt ($savedScaleOverride)"
    } else {
        "XIAOHU_UPSCALER_SCALE=$($scaleInfo.Value) ($upscalerKind$(if (-not $noDlss -or $amdFsr4) { "; VICTORY_DLSS_MODE=$($opts.Dlss)" }))"
    }
    Write-Host "scale:   $($scaleInfo.Label) -> $scaleEnvNote"
    $coverStatus = if ($checks -and (Get-Command Format-FlipCoverStatus -ErrorAction SilentlyContinue)) {
        Format-FlipCoverStatus ([string]$env:XIAOHU_FLIP_COVER)
    } elseif ($env:XIAOHU_FLIP_COVER -and "$($env:XIAOHU_FLIP_COVER)".Trim().ToLowerInvariant() -in @('0', 'off', 'false', 'no')) {
        "off (XIAOHU_FLIP_COVER=$($env:XIAOHU_FLIP_COVER.Trim()); regular window)"
    } elseif ($env:XIAOHU_FLIP_COVER -and "$($env:XIAOHU_FLIP_COVER)".Trim()) {
        "on (XIAOHU_FLIP_COVER=$($env:XIAOHU_FLIP_COVER.Trim()))"
    } else {
        'auto (the game may fill the screen by itself; recommended)'
    }
    Write-Host "cover:   $coverStatus"
    Write-Host "DLSS:    $(if ($noDlss) { 'unavailable on this card' } elseif ($hasDlss) { 'present' } else { 'not yet (downloaded at first start)' })"
    if ($amdFsr4) {
        $fsrState = if (Test-PcFsrFiles (Get-FsrDir $repo -IncludeUpscaler)) { 'present' } else { 'downloaded on first start (~85 MB)' }
        Write-Host "AMD FSR: PC FidelityFX FSR 3.1 / FSR 4 upscaler and frame generation files $fsrState."
    } elseif ($intelCard) {
        $fsrState = if (Test-PcFsrFiles (Get-FsrDir $repo -IncludeUpscaler)) { 'present' } else { 'downloaded on first start (~85 MB)' }
        Write-Host "AMD FSR: PC FidelityFX FSR 3.1 upscaler and FSR 3 frame generation files $fsrState (DLSS and Reflex off on Intel)."
    } elseif ($noDlss) {
        $fsrState = if (Test-FsrFiles (Get-FsrDir $repo)) { 'present' } else { 'downloaded on first start' }
        Write-Host "FSR 3:   files $fsrState. Frame generation needs DLSS and stays off on this card."
    }
    Write-Host "D3D12:   $(if ($d3d12Ready) { 'present (Agility SDK)' } else { 'not yet (downloaded at first start or Get-D3D12.cmd)' })"
    Write-Host "built:   $builtLabel"
    Write-Host "HAGS:    $hagsText"
    # The same lines the start shows (the 8 GB profile as the launcher sets it by itself).
    if ($checks) {
        $ErrorActionPreference = 'Continue'
        try {
            $cardMB = if ($selectedCard) { [int64]$selectedCard.DedicatedMB } else { Get-CardOwnMB $adapter }
            $r = Get-LaunchReadings $GameDir (Get-CacheDir $env:VICTORY_CACHE_DIR $repo)
            $r.DriverAdvice = $driverAdvice
            $small = $cardMB -gt 0 -and $cardMB -lt $card8BelowMB
            $found = @(Format-LaunchChecks $r ([bool]$opts.FrameGen -and -not $noDlss) $cardMB $small '(the launcher turns it on; -NoCard8GB there turns it off)' $false (Test-NeedsHags $gpuName $(if ($savedFgType) { $savedFgType } else { 'auto' })))
            $pages = (@($r.PageDrives) | ForEach-Object { "$($_.TrimEnd('\')) $([int]($r.FreeMB[$_] / 1024)) GB free" }) -join ', '
            Write-Host ("memory:  RAM {0:N1} GB, with the page files up to about {1:N0} GB; page files on {2}; %LOCALAPPDATA% on {3}, {4} GB free" -f ($r.RamMB / 1024), ($r.CommitMB / 1024), $(if ($pages) { $pages } else { 'none' }), "$($r.DataDrive)".TrimEnd('\'), [int]($r.FreeMB[$r.DataDrive] / 1024))
            if ($r.GameDrive) { Write-Host ("disks:   the game's folder on {0}, {1} GB free (whether that drive spins is not checked)" -f "$($r.GameDrive)".TrimEnd('\'), [int]($r.FreeMB[$r.GameDrive] / 1024)) }
            Write-Host "card:    $(if ($cardMB -gt 0) { "$cardMB MB of its own memory" } else { 'own memory not read' })"
            if (Get-Command Get-ShaderCacheStatus -ErrorAction SilentlyContinue) {
                $ss = Get-ShaderCacheStatus -Repo $repo -SettingsFile $menuFile -Ram16:$Ram16 -GpuName $gpuName
                Write-Host "shaders: $($ss.Summary)"
                if ($ss.CheckLine) { $found += $ss.CheckLine }
            }
            if ($found.Count) { $found | ForEach-Object { Write-Host "CHECK:   $_" } } else { Write-Host 'checks:  nothing wrong' }
        }
        catch { Write-Host 'checks:  could not be made' }
    }
    exit 0
}
if (Get-Process -Name victory, xiaohu -ErrorAction SilentlyContinue) { Write-Host 'The game is already running. Close it first.'; exit 1 }

if ($PreloadOnly) {
    $env:VICTORY_GAME_DIR = $GameDir
    $env:XIAOHU_GAME_DIR = $GameDir
    # No mode named: for the start the launcher makes on this PC, as PREPARE-SHADERS.cmd does.
    if (-not $Ram16 -and -not $PSBoundParameters.ContainsKey('Mode') -and $checks -and (Get-Command Resolve-PrepareProfile -ErrorAction SilentlyContinue)) {
        $ramMB = [int64]0
        try { $ramMB = [int64]((Get-CimInstance Win32_ComputerSystem -OperationTimeoutSec 3 -ErrorAction Stop).TotalPhysicalMemory / 1MB) } catch { }
        $prepareFor = Resolve-PrepareProfile $repo $ramMB
        $Ram16 = [bool]$prepareFor.Ram16
        Write-Host "Shaders are prepared for $($prepareFor.Why)."
    }
    $ErrorActionPreference = 'Continue'
    & (Join-Path $PSScriptRoot 'play-foxhound.ps1') -Exe $gameExe -Build release -Dlss off -PreloadOnly -Ram16:$Ram16
    exit $LASTEXITCODE
}

if ($driverAdvice -and $env:VICTORY_DRIVER_ADVICE_SHOWN -ne '1' -and (Get-Command Show-ConsoleNvidiaDriverAdvice -ErrorAction SilentlyContinue)) {
    $null = Show-ConsoleNvidiaDriverAdvice $driverAdvice
    $env:VICTORY_DRIVER_ADVICE_SHOWN = '1'
}

# 2. Saves backup, verified file by file.
# Where: XIAOHU_SAVE_BACKUPS (or VICTORY_SAVE_BACKUPS) when set; else a backup folder an earlier version already made (the root of D: or the
# user's folder); else %LOCALAPPDATA%\victory\save-backups. A folder that cannot be written is passed over (a D:
# drive whose root the user may not write, a disc drive, a full disk). When no backup can be made the game still
# starts and says so: a backup that cannot be made must not keep anybody from playing. Only a backup that WAS made
# and does not match its source stops the start.
# The `temp` folder stays out: it is the title's scratch drive (T:) and holds no save, but every crash dump the title
# ever wrote (30 to 40 MB each). They were copied and read twice for their hashes at every start, and kept in every
# backup: on one PC 458 of 466 MB, about 4 seconds a start and 76 GB of backups (22 Dec 2026).
# The saves are taken from the folder this start hands to the game (Get-GameDataDir), not from a fixed one.
if (-not $NoBackup) {
    $dataDir = ''
    if ($checks -and (Get-Command Get-GameDataDir -ErrorAction SilentlyContinue)) { $dataDir = Get-GameDataDir (Read-VictorySettingsMap $menuFile) $repo }
    if (-not $dataDir) { $dataDir = Join-Path $env:LOCALAPPDATA 'victory\data' }
    $src = Join-Path $dataDir '7952987A'
    if (-not (Test-Path -LiteralPath $src) -and -not (Test-ZeroIdSaves $dataDir)) {
        Write-Host "No saves yet in $dataDir (normal before the first start): nothing to back up."
    } else {
        $roots = @()
        foreach ($named in @($env:XIAOHU_SAVE_BACKUPS, $env:VICTORY_SAVE_BACKUPS)) { if ($named) { $roots += $named } }
        foreach ($old in @('D:\victory-save-backups', (Join-Path $env:USERPROFILE 'victory-save-backups'))) {
            if (Test-Path -LiteralPath $old -PathType Container) { $roots += $old }
        }
        $roots += (Join-Path $env:LOCALAPPDATA 'victory\save-backups')
        $root = ''
        foreach ($c in $roots) {
            try {
                New-Item -ItemType Directory -Force -Path $c -ErrorAction Stop | Out-Null
                $probe = Join-Path $c ('.write-test-' + $PID)
                [IO.File]::WriteAllText($probe, 'x')
                Remove-Item -LiteralPath $probe -Force -ErrorAction Stop
                $root = $c
                break
            } catch { }
        }
        $copied = $null
        $dst = ''
        if ($root) {
            $dst = Join-Path $root ('7952987A-{0:yyyyMMdd-HHmmss}-before-nvidia' -f (Get-Date))
            try {
                New-Item -ItemType Directory -Path $dst -ErrorAction Stop | Out-Null
                $copied = Backup-GameSaves -DataDir $dataDir -Destination $dst -KeptRoot $root
            }
            catch {
                Write-Host "Saves NOT backed up this time ($($_.Exception.Message)). Starting anyway."
                # What was copied so far must not pass for a whole backup.
                try { Rename-Item -LiteralPath $dst -NewName ((Split-Path -Leaf $dst) + '-incomplete') -ErrorAction Stop } catch { }
            }
        } else {
            Write-Host 'Saves NOT backed up this time: no backup folder could be written. Starting anyway.'
            Write-Host '  (To choose a folder: set XIAOHU_SAVE_BACKUPS=<folder> before starting.)'
        }
        if ($copied) {
            if ($copied.Bad) {
                Write-Host "Save backup check failed ($($copied.Bad) of $($copied.Files) files). Not starting."
                try { Rename-Item -LiteralPath $dst -NewName ((Split-Path -Leaf $dst) + '-incomplete') -ErrorAction Stop } catch { }
                exit 1
            }
            Write-Host "Saves backed up and checked: $dst ($($copied.Files) files)"
            if ($copied.Kept) { Write-Host "  Older import zips and recovered saves kept once in $(Join-Path $root '7952987A-imports') ($($copied.Kept) new)." }
            if ($copied.Other) { Write-Host "  $($copied.Other) other file(s) (logs, settings, older zips) could not be copied; the saves are whole." }
        }
        try {
            $maint = Invoke-SaveBackupMaintenance -BackupRoot $root -LiveDataDir $src -TitleId '7952987A'
            if ($maint.Summary) { Write-Host $maint.Summary }
        } catch { }
    }
}

# 3. NVIDIA's DLSS and frame generation files, once (skip auto-download when a custom VICTORY_STREAMLINE_DIR / XIAOHU_DLSS_PATH is configured).
$hasDlssFiles = if ($checks -and (Get-Command Test-DlssFiles -ErrorAction SilentlyContinue)) { Test-DlssFiles $sl } else { (Test-Path -LiteralPath (Join-Path $sl 'nvngx_dlss.dll')) -or (Test-Path -LiteralPath (Join-Path $sl 'sl.interposer.dll')) }
if (-not $noDlss -and -not $slCustom -and -not $hasDlssFiles) {
    Write-Host 'Getting NVIDIA DLSS files (about 70 MB, once) ...'
    try { & (Join-Path $PSScriptRoot 'get-nvidia-sdks.ps1') }
    catch { Write-Host "Could not get them ($($_.Exception.Message)): the game runs without DLSS and frame generation." }
}
# (GPU scheduling off with frame generation: play-foxhound.ps1's checks say it, with the others, before the game loads.)

# 4. Start (play-foxhound.ps1 locates target\release\victory.exe or target\release\victory.exe, building the first time).
$xiaohuBrand = if ($checks -and (Get-Command Get-XiaohuBrand -ErrorAction SilentlyContinue)) { Get-XiaohuBrand $repo } else { 'Xiaohu' }
if ((-not $victory -or -not (Test-Path -LiteralPath $victory)) -and -not (Test-Path -LiteralPath (Join-Path $repo 'RELEASE\MANIFEST.txt'))) { Write-Host "First start: building $xiaohuBrand, a few minutes ..." }
Write-Host "Starting GTA VI on ${xiaohuBrand}: $what; Render scale: $($scaleInfo.Label)"
Write-Host 'In the game: F1 / F10 settings menu, F9 stats panel. Keep this window open while playing.'
$env:VICTORY_GAME_DIR = $GameDir
$env:XIAOHU_GAME_DIR = $GameDir
$env:XIAOHU_LAUNCHED_BY = 'xiaohu-launcher'
$ErrorActionPreference = 'Continue'
# foxhound reads these but play-foxhound.ps1 does not set them: AnyXboxX's worker pools for 16/24+ logical CPUs
# (measured on an RTX 4070 SUPER: heavy scenes +22-29 %) and Vice-Tay's placed order. GTA6_NO_TUNE=1: leave them out.
$cpus = [Environment]::ProcessorCount
$more = @{ VICTORY_PLACED_ORDER = '1'; VICTORY_LAUNCHER_MODE = $(if ($Ram16) { '16gb' } else { $Mode }) }
if ($cpus -ge 24) { $more.VICTORY_THIN_THREADS = '12'; $more.VICTORY_UNDER_THREADS = '8'; $more.VICTORY_LAND_THREADS = '8' }
elseif ($cpus -ge 16) { $more.VICTORY_THIN_THREADS = '12'; $more.VICTORY_UNDER_THREADS = '8'; $more.VICTORY_LAND_THREADS = '6' }
# Extreme: the landing pool sat full at 8 (x6.1-6.6 of 8 in heavy scenes). The shader workers are those of every
# mode (play-foxhound.ps1: 12 where there are more than 12 threads), and so is the priority: victory.exe raises itself once the world is up
# (XIAOHU_PROCESS_PRIORITY; `high` there is what these modes did on every PC, from the shader build on).
if (-not $Ram16 -and ($Mode -in @('5', '6')) -and $cpus -ge 24) { $more.VICTORY_LAND_THREADS = '12' }
if ($env:GTA6_NO_TUNE -eq '1') { $more = @{}; Write-Host 'GTA6_NO_TUNE=1: foxhound defaults (no pool or placed-order tuning).' }
else { Write-Host ("Tuning for {0} logical CPUs: {1}" -f $cpus, (($more.GetEnumerator() | Sort-Object Name | ForEach-Object { "$($_.Name)=$($_.Value)" }) -join ' ')) }
if ($env:XIAOHU_FLIP_COVER -and "$($env:XIAOHU_FLIP_COVER)".Trim()) {
    $fcRaw = "$($env:XIAOHU_FLIP_COVER)".Trim()
    $fcOn = if ($checks -and (Get-Command Resolve-FlipCoverChoice -ErrorAction SilentlyContinue)) {
        Resolve-FlipCoverChoice $fcRaw
    } else {
        -not ($fcRaw.ToLowerInvariant() -in @('0', 'off', 'false', 'no'))
    }
    if (-not $fcOn) { $more.XIAOHU_FLIP_COVER = '0' }
}
if ($env:XIAOHU_PIPELINE_LRU_CAP -and "$($env:XIAOHU_PIPELINE_LRU_CAP)".Trim()) {
    $more.XIAOHU_PIPELINE_LRU_CAP = "$($env:XIAOHU_PIPELINE_LRU_CAP)".Trim()
}
if ($FaceMeshFix) {
    Write-Host "Face mesh relocation ($FACE_MESH_RELOCATION_HASH) and atmospheric scatter ($HEAT_HAZE_HASH) are enabled by default."
}
$opts.More = $more
# RTX 50 cards with >=8.5 GB VRAM do multi frame generation: 4x there (the layer asks the driver and gives no more than it does).
# 8 GB RTX 50 laptops/cards (<8704 MB VRAM) cap at 2x (never auto-4x). GTA6_FRAMEGEN_X=2..6 overrides. RTX 40 stays at 2x.
$cardMB = if ($selectedCard) { [int64]$selectedCard.DedicatedMB } elseif ($checks) { Get-CardOwnMB $adapter } else { [int64]0 }
$vramUnder8500 = $cardMB -gt 0 -and $cardMB -lt 8704
$menuFgType = ''
foreach ($line in $menuLines) {
    if ($line -match '^\s*VICTORY_MENU_FG_TYPE\s*=(.+)$') { $menuFgType = $Matches[1].Trim() }
}
if ($opts.FrameGen -and $amdFsr4) {
    $opts.FrameGenX = 2
    Write-Host ('GPU: {0}; AMD FSR 4 / FSR 3 frame generation 2x (FSR: 2X MAX)' -f $gpuName)
} elseif ($opts.FrameGen -and $intelCard) {
    $opts.FrameGenX = 2
    Write-Host ('GPU: {0}; AMD FSR 3 frame generation 2x (FSR: 2X MAX)' -f $gpuName)
} elseif ($opts.FrameGen -and -not $noDlss) {
    if ($menuFgType -in 'fsr', 'fsr4') {
        $opts.FrameGenX = 2
        Write-Host ('GPU: {0}; frame generation 2x (FSR: 2X MAX)' -f $gpuName)
    } else {
        if ($env:GTA6_FRAMEGEN_X -match '^[2-6]$') { $opts.FrameGenX = [int]$env:GTA6_FRAMEGEN_X }
        elseif ($gpuName -match 'RTX\s*50\d\d' -and $menuFgType -ne 'vfg' -and -not $vramUnder8500) { $opts.FrameGenX = 4 }
        $fgx = if ($opts.FrameGenX) { $opts.FrameGenX } else { 2 }
        if ($vramUnder8500 -and $gpuName -match 'RTX\s*50\d\d' -and $fgx -le 2) {
            Write-Host ('GPU: {0} ({1} MB VRAM); frame generation {2}x (8 GB VRAM capped at 2x max)' -f $gpuName, $cardMB, $fgx)
        } else {
            Write-Host ('GPU: {0}; frame generation {1}x' -f $gpuName, $fgx)
        }
    }
}
& (Join-Path $PSScriptRoot 'play-foxhound.ps1') -Exe $gameExe -Build release @opts
