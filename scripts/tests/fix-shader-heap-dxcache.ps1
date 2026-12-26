# Test of XIAOHU_NV_DXCACHE_DIR=auto in scripts\fix-nvidia-shader-heap.ps1: the Administrator step, which can run as another
# Windows user, names the folder of the user who plays.
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\tests\fix-shader-heap-dxcache.ps1 [-Work <folder>]
# (pwsh too). Asks for no rights and changes no driver profile: Start-Process and victory.exe are stand-ins that write down
# what they were given.
param([string]$Work = '')
$ErrorActionPreference = 'Stop'
$scripts = Split-Path $PSScriptRoot -Parent
if (-not $Work) { $Work = $env:TEMP }
$root = Join-Path $Work ("heap [fix] test {0}" -f $PID)
$fails = 0
function Check([bool]$ok, [string]$what) { if ($ok) { Write-Host "ok   $what" } else { Write-Host "FAIL $what"; $script:fails++ } }
$names = 'XIAOHU_HOME', 'VICTORY_HOME', 'XIAOHU_CACHE_DIR', 'VICTORY_CACHE_DIR', 'XIAOHU_CACHE_ON_GAME_VOLUME', 'VICTORY_CACHE_ON_GAME_VOLUME', 'VICTORY_CONFIG', 'LOCALAPPDATA'
$before = @{}; foreach ($n in $names) { $before[$n] = [Environment]::GetEnvironmentVariable($n) }
try {
    foreach ($n in $names) { [Environment]::SetEnvironmentVariable($n, $null) }
    [void][IO.Directory]::CreateDirectory("$root\scripts")
    [IO.File]::Copy("$scripts\fix-nvidia-shader-heap.ps1", "$root\scripts\fix-nvidia-shader-heap.ps1")
    [IO.File]::WriteAllText("$root\fake.ps1", '[IO.File]::AppendAllText((Join-Path $PSScriptRoot "calls"), ($args -join "|") + "`n"); $global:LASTEXITCODE = 0')
    [IO.File]::WriteAllText("$root\scripts\launch-checks.ps1", [IO.File]::ReadAllText("$scripts\launch-checks.ps1") + @'

function Test-IsAdministrator { $global:HeapTestAdmin }
function Start-Process { param($FilePath, $Verb, [switch]$Wait, [switch]$PassThru, $ArgumentList) $global:HeapTestAsked = @($ArgumentList); @{ ExitCode = 0 } }
'@)
    $fix = "$root\scripts\fix-nvidia-shader-heap.ps1"
    # What nv-profile is told in the Administrator step, asked for by one user and run by another.
    function Get-Told([string[]]$Lines) {
        [IO.File]::WriteAllText("$root\victory-settings.txt", ($Lines -join "`r`n") + "`r`n")
        if ([IO.File]::Exists("$root\calls")) { [IO.File]::Delete("$root\calls") }
        $env:LOCALAPPDATA = "$root\player"; $global:HeapTestAdmin = $false; $global:HeapTestAsked = @()
        & $fix -MB 2048 -Exe "$root\fake.ps1" -NoPause 6> $null
        $given = @{ MB = 2048; Exe = "$root\fake.ps1"; NoPause = $true }
        $i = [array]::IndexOf($global:HeapTestAsked, '-DxCacheDir')
        if ($i -ge 0) { $given.DxCacheDir = $global:HeapTestAsked[$i + 1].Trim('"') }
        $env:LOCALAPPDATA = "$root\admin"; $global:HeapTestAdmin = $true
        & $fix @given 6> $null
        return @([IO.File]::ReadAllLines("$root\calls"))[0]
    }
    $told = Get-Told @('XIAOHU_NV_DXCACHE_DIR=auto', 'XIAOHU_NV_DXCACHE_MB=16384')
    Check ($told -ieq "nv-profile|--mb|2048|--dxcache-dir|$root\player\victory\cache\nv-dxcache|--dxcache-mb|16384") "auto: the player's folder ($told)"
    Check (-not [IO.Directory]::Exists("$root\admin")) 'nothing is made in the Administrator''s folder'
    $told = Get-Told @('XIAOHU_NV_DXCACHE_DIR=auto', "XIAOHU_CACHE_DIR=$root\my cache")
    Check ($told -ieq "nv-profile|--mb|2048|--dxcache-dir|$root\my cache\nv-dxcache") "auto with a cache folder of the player's own ($told)"
    $told = Get-Told @('XIAOHU_NV_DXCACHE_DIR=D:\NvCache')
    Check ($told -ieq 'nv-profile|--mb|2048|--dxcache-dir|D:\NvCache') 'a folder by name: as before'
    $told = Get-Told @('')
    Check ($told -ieq 'nv-profile|--mb|2048') 'no line: as before'
}
finally {
    foreach ($n in $names) { [Environment]::SetEnvironmentVariable($n, $before[$n]) }
    if ([IO.Directory]::Exists($root)) { [IO.Directory]::Delete($root, $true) }
}
if ($fails) { Write-Host "$fails FAILED"; exit 1 }
Write-Host "shader heap fix, DXCache folder: all ok (PowerShell $($PSVersionTable.PSVersion))"
exit 0
