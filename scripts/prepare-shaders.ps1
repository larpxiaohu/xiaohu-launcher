# Optional ahead-of-time shader preparation for Xiaohu (ASCII only, CRLF).
# PREPARE-SHADERS.cmd and PLAY_FRAMEGEN.cmd (option P / `prepare`) run this.
# Compiles the ~8,600 common + first-use pipelines from your own game files
# (shaders.rpf) without starting the game so your first session does not stutter.
# Skipping this step leaves normal launches completely unchanged.
param(
    [string]$GameDir = '',
    [string]$CacheDir = '',
    # For the 16 GB RAM profile / for a start without it. Neither: as the launcher starts the game (Resolve-PrepareProfile).
    [switch]$Ram16,
    [switch]$NoRam16,
    [switch]$Check,
    [switch]$Yes
)
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent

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

$checks = $false
try { . (Join-Path $PSScriptRoot 'launch-checks.ps1'); $checks = [bool](Get-Command Get-ArchivePrepareEstimate -ErrorAction SilentlyContinue) } catch { }

if (-not $GameDir) { $GameDir = Find-GameDir }
if (-not (Test-GameDir $GameDir)) {
    Write-Host 'Game folder not found. It is the folder that holds game_scarlett_master.exe and shaders.rpf.'
    while (-not $Check -and [Environment]::UserInteractive) {
        $typed = Read-Host 'Paste its full path and press Enter (just Enter: cancel)'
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
        Write-Host 'Put its full path on the first line of game_dir.txt in this folder, or skip this step and launch normally.'
        exit 1
    }
}

$gameExe = Join-Path $GameDir 'game_scarlett_master.exe'
$shadersRpf = Join-Path $GameDir 'shaders.rpf'
if (-not (Test-Path -LiteralPath $shadersRpf -PathType Leaf)) {
    Write-Host "shaders.rpf was not found in: $GameDir"
    Write-Host 'Ahead-of-time shader preparation reads shaders.rpf from your game folder. You can skip this step and launch normally.'
    exit 1
}

if (-not $Check -and (Get-Process -Name victory, xiaohu -ErrorAction SilentlyContinue)) {
    Write-Host 'The game or another shader build is already running. Close it first.'
    exit 1
}

$xiaohuBrand = if ($checks -and (Get-Command Get-XiaohuBrand -ErrorAction SilentlyContinue)) { Get-XiaohuBrand $repo } else { 'Xiaohu' }
$menuFile = Join-Path $repo 'victory-settings.txt'
$settingsMap = @{}
if ($checks -and (Get-Command Read-VictorySettingsMap -ErrorAction SilentlyContinue) -and (Test-Path -LiteralPath $menuFile -PathType Leaf)) {
    $rawMap = Read-VictorySettingsMap $menuFile
    if ($rawMap) { foreach ($k in $rawMap.Keys) { $settingsMap[[string]$k] = [string]$rawMap[$k] } }
}

if ($checks) { Set-FoundGameDir (Resolve-Path -LiteralPath $GameDir).ProviderPath }
$effectiveCacheNamed = if ($CacheDir) { $CacheDir } elseif ($checks -and (Get-Command Get-NamedLine -ErrorAction SilentlyContinue)) { Get-NamedLine 'CACHE_DIR' $settingsMap } else { '' }
$resolvedCacheDir = if ($checks -and (Get-Command Get-CacheDir -ErrorAction SilentlyContinue)) {
    Get-CacheDir $effectiveCacheNamed $repo $settingsMap
} elseif ($effectiveCacheNamed) {
    $effectiveCacheNamed
} else {
    Join-Path $env:LOCALAPPDATA 'victory\cache'
}

$logicalThreads = [Environment]::ProcessorCount
$ramMB = [int64]0
try { $ramMB = [int64]((Get-CimInstance Win32_ComputerSystem -OperationTimeoutSec 3 -ErrorAction Stop).TotalPhysicalMemory / 1MB) } catch { }
$ramGB = if ($ramMB -gt 0) { [Math]::Round($ramMB / 1024.0, 0) } else { 0 }

$prepareFor = if ($checks -and (Get-Command Resolve-PrepareProfile -ErrorAction SilentlyContinue)) {
    Resolve-PrepareProfile $repo $ramMB ([bool]$Ram16) ([bool]$NoRam16)
} else { @{ Ram16 = [bool]$Ram16; Why = '' } }
$Ram16 = [bool]$prepareFor.Ram16

$alreadyCached = 0
$driverChanged = $false
if ($checks -and (Get-Command Get-ShaderCacheStatus -ErrorAction SilentlyContinue)) {
    try {
        $st = Get-ShaderCacheStatus -Repo $repo -SettingsFile $menuFile -CacheNamed $effectiveCacheNamed -Ram16:$Ram16
        if ($st) {
            $driverChanged = [bool]$st.DriverChanged
            if (-not $driverChanged -and $null -ne $st.WarmCount) { $alreadyCached = [int]$st.WarmCount }
            elseif (-not $driverChanged -and $null -ne $st.V3Blobs) { $alreadyCached = [int]$st.V3Blobs }
        }
    } catch { }
}

$est = if ($checks) {
    Get-ArchivePrepareEstimate -LogicalThreads $logicalThreads -RamMB $ramMB -AlreadyCached $alreadyCached
} else {
    @{ Workers = [Math]::Min(12, [Math]::Max(1, $logicalThreads)); Target = 8600; Cached = $alreadyCached; Remaining = [Math]::Max(0, 8600 - $alreadyCached); Text = 'about 8-10 minutes' }
}

$diskInfo = if ($checks) {
    Get-DriverShaderCacheDriveInfo -CacheDir $resolvedCacheDir -SettingsMap $settingsMap
} else {
    @{ DriverDrive = 'C:'; DriverFreeMB = -1; CacheDrive = 'C:'; CacheFreeMB = -1; SameDrive = $true; Summary = 'C: (needs about 2.5-4.0 GB for driver + Xiaohu shader caches)'; Warning = ''; TooLow = '' }
}

$ramLabel = if ($ramGB -gt 0) { "capped to stay under ~half of $ramGB GB RAM" } else { 'capped by physical RAM' }
$cachedNote = if ($driverChanged) { 'driver changed; rebuilding' } elseif ($alreadyCached -gt 0) { "$alreadyCached already cached; resuming" } else { 'cold cache' }

Write-Host ''
Write-Host '================================================================'
Write-Host "  Prepare shaders now (optional) - $xiaohuBrand"
Write-Host '================================================================'
Write-Host '  Builds the game''s common shaders ahead of time from your own'
Write-Host '  game files (shaders.rpf) so your first session does not'
Write-Host '  stutter. Does not start the game.'
Write-Host ''
Write-Host '  This step is optional -- skip it anytime and launch normally.'
Write-Host '  Press Ctrl+C at any time to cancel safely; shaders already'
Write-Host '  built are saved on disk so the next run or game launch reuses'
Write-Host '  them.'
Write-Host ''
Write-Host "  Game folder:        $GameDir"
if ($prepareFor.Why) { Write-Host "  Prepared for:       $($prepareFor.Why)" }
Write-Host "  Target shaders:     ~$($est.Target.ToString('N0')) common + first-use pipelines ($cachedNote)"
Write-Host "  Workers (RAM cap):  $($est.Workers) workers ($ramLabel, below-normal priority)"
Write-Host "  Estimated time:     $($est.Text) (live progress and ETA shown while running)"
if ($diskInfo.SameDrive) {
    $freeTxt = if ($diskInfo.DriverFreeMB -ge 0) { ('{0:N1} GB free' -f ($diskInfo.DriverFreeMB / 1024.0)) } else { 'free space unknown' }
    Write-Host "  Driver+app cache:   $($diskInfo.DriverDrive) ($freeTxt; needs about 2.5-4.0 GB, 5.0 GB recommended)"
} else {
    $drvFreeTxt = if ($diskInfo.DriverFreeMB -ge 0) { ('{0:N1} GB free' -f ($diskInfo.DriverFreeMB / 1024.0)) } else { 'free space unknown' }
    $cacheFreeTxt = if ($diskInfo.CacheFreeMB -ge 0) { ('{0:N1} GB free' -f ($diskInfo.CacheFreeMB / 1024.0)) } else { 'free space unknown' }
    Write-Host "  Driver cache drive: $($diskInfo.DriverDrive) ($drvFreeTxt; needs about 1.5-2.5 GB, 3.0 GB recommended)"
    Write-Host "  Xiaohu cache drive: $($diskInfo.CacheDrive) ($cacheFreeTxt; needs about 1.0-1.5 GB, 2.0 GB recommended)"
}
if ($diskInfo.Warning) {
    Write-Host ''
    Write-Host "  WARNING: $($diskInfo.Warning)"
}
Write-Host '================================================================'

if ($Check) {
    if ($diskInfo.TooLow) { Write-Host "  CHECK: $($diskInfo.TooLow)" }
    exit 0
}

if ($diskInfo.TooLow) {
    Write-Host ''
    Write-Host "ERROR: $($diskInfo.TooLow)"
    Write-Host 'Free up disk space or skip this optional step and launch normally.'
    exit 1
}

if (-not $Yes -and [Environment]::UserInteractive) {
    Write-Host ''
    $ans = Read-Host 'Prepare shaders now? [Y/n] (Enter = Yes, N = skip)'
    $clean = "$ans".Trim().ToLowerInvariant()
    if ($clean -and $clean -notin @('y', 'yes')) {
        Write-Host 'Skipped. You can start the game normally anytime with Xiaohu-Launcher.cmd or PLAY_FRAMEGEN.cmd.'
        exit 0
    }
}

$prevGameDirX = $env:XIAOHU_GAME_DIR
$prevGameDirV = $env:VICTORY_GAME_DIR
$prevCacheDirX = $env:XIAOHU_CACHE_DIR
$prevCacheDirV = $env:VICTORY_CACHE_DIR
$prevArc = $env:XIAOHU_ARCHIVE_PRECOMPILE
$prevFum = $env:XIAOHU_FIRST_USE_MANIFEST
$rc = 1
try {
    $env:XIAOHU_GAME_DIR = $GameDir
    $env:VICTORY_GAME_DIR = $GameDir
    if ($CacheDir) {
        $env:XIAOHU_CACHE_DIR = $CacheDir
        $env:VICTORY_CACHE_DIR = $CacheDir
    }
    $env:XIAOHU_ARCHIVE_PRECOMPILE = '1'
    $env:XIAOHU_FIRST_USE_MANIFEST = '1'

    $ErrorActionPreference = 'Continue'
    $argsMap = @{
        Exe            = $gameExe
        Build          = 'release'
        Dlss           = 'off'
        PreloadOnly    = $true
        ArchivePrepare = $true
    }
    if ($Ram16) { $argsMap['Ram16'] = $true }
    & (Join-Path $PSScriptRoot 'play-foxhound.ps1') @argsMap
    $rc = $LASTEXITCODE
} finally {
    if ($null -ne $prevGameDirX) { $env:XIAOHU_GAME_DIR = $prevGameDirX } else { Remove-Item Env:XIAOHU_GAME_DIR -ErrorAction SilentlyContinue }
    if ($null -ne $prevGameDirV) { $env:VICTORY_GAME_DIR = $prevGameDirV } else { Remove-Item Env:VICTORY_GAME_DIR -ErrorAction SilentlyContinue }
    if ($null -ne $prevCacheDirX) { $env:XIAOHU_CACHE_DIR = $prevCacheDirX } else { Remove-Item Env:XIAOHU_CACHE_DIR -ErrorAction SilentlyContinue }
    if ($null -ne $prevCacheDirV) { $env:VICTORY_CACHE_DIR = $prevCacheDirV } else { Remove-Item Env:VICTORY_CACHE_DIR -ErrorAction SilentlyContinue }
    if ($null -ne $prevArc) { $env:XIAOHU_ARCHIVE_PRECOMPILE = $prevArc } else { Remove-Item Env:XIAOHU_ARCHIVE_PRECOMPILE -ErrorAction SilentlyContinue }
    if ($null -ne $prevFum) { $env:XIAOHU_FIRST_USE_MANIFEST = $prevFum } else { Remove-Item Env:XIAOHU_FIRST_USE_MANIFEST -ErrorAction SilentlyContinue }
}

Write-Host ''
if ($rc -eq 0) {
    Write-Host 'Shaders prepared and saved. Launch normally anytime with Xiaohu-Launcher.cmd or PLAY_FRAMEGEN.cmd.'
} elseif ($rc -eq 130) {
    Write-Host 'Canceled safely. Shaders already built were saved to disk and will be reused next time.'
} else {
    Write-Host "Shader preparation stopped with code $rc. Any shaders already built were kept on disk."
}
exit $rc
