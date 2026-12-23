# Test of Get-StableRepo (scripts\launch-checks.ps1): the fixed launch path's junction.
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\tests\stable-path.ps1 [-Work <folder on an NTFS drive>]
# Makes its folders under -Work (default: the TEMP folder), never touches %LOCALAPPDATA%, and removes what it made.
param([string]$Work = '')
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\launch-checks.ps1')
if (-not $Work) { $Work = $env:TEMP }
$root = Join-Path $Work ("stable-path-test-{0}" -f $PID)
$fails = 0
function Check([bool]$ok, [string]$what) { if ($ok) { Write-Host "ok   $what" } else { Write-Host "FAIL $what"; $script:fails++ } }
function IsLink([string]$p) { $i = Get-Item -LiteralPath $p -Force -ErrorAction SilentlyContinue; [bool]($i -and ($i.Attributes -band [IO.FileAttributes]::ReparsePoint)) }
try {
    $a = Join-Path $root 'release-a'; $b = Join-Path $root 'release-b'; $link = Join-Path $root 'run'
    foreach ($d in $a, $b) { $null = New-Item -ItemType Directory -Force -Path (Join-Path $d 'scripts') }
    [IO.File]::WriteAllText((Join-Path $a 'which.txt'), 'a'); [IO.File]::WriteAllText((Join-Path $b 'which.txt'), 'b')

    # 1. First use: the link is made and points at the folder.
    $r = Get-StableRepo $a $link
    Check ($r -ieq $link) "first use returns the link ($r)"
    Check (IsLink $link) 'the link is a junction'
    Check ([IO.File]::ReadAllText((Join-Path $link 'which.txt')) -eq 'a') 'the link shows release a'

    # 2. Same folder again: nothing changes.
    $made = (Get-Item -LiteralPath $link -Force).CreationTimeUtc
    $r = Get-StableRepo $a $link
    Check ($r -ieq $link -and (Get-Item -LiteralPath $link -Force).CreationTimeUtc -eq $made) 'same folder again keeps the same link'

    # 3. Started through the link itself: stays on the link, the link still shows release a.
    $r = Get-StableRepo $link $link
    Check ($r -ieq $link -and [IO.File]::ReadAllText((Join-Path $link 'which.txt')) -eq 'a') 'a start through the link stays on it'

    # 4. A newer release folder: the link is re-pointed, the old folder keeps its files.
    $r = Get-StableRepo $b $link
    Check ($r -ieq $link -and [IO.File]::ReadAllText((Join-Path $link 'which.txt')) -eq 'b') 'a second folder re-points the link'
    Check ((Test-Path -LiteralPath (Join-Path $a 'which.txt')) -and (Test-Path -LiteralPath (Join-Path $a 'scripts'))) 're-pointing deleted nothing in the first folder'

    # 5. A real folder in the way is left alone and the folder itself is used.
    $plain = Join-Path $root 'plain'; $null = New-Item -ItemType Directory -Force -Path $plain
    [IO.File]::WriteAllText((Join-Path $plain 'keep.txt'), 'x')
    $r = Get-StableRepo $a $plain
    Check ($r -ieq $a) 'a real folder at the link path is not used'
    Check ((Test-Path -LiteralPath (Join-Path $plain 'keep.txt')) -and -not (IsLink $plain)) 'the real folder and its file are untouched'

    # 6. A folder without scripts\ (not a release folder) does not become the launch path.
    $empty = Join-Path $root 'not-a-release'; $null = New-Item -ItemType Directory -Force -Path $empty
    $link2 = Join-Path $root 'run2'
    $r = Get-StableRepo $empty $link2
    Check ($r -ieq $empty) 'a folder without scripts\ falls back to itself'

    # 7. A missing folder, an empty name: unchanged, no error.
    $gone = Join-Path $root 'gone'
    Check ((Get-StableRepo $gone (Join-Path $root 'run3')) -eq $gone) 'a missing folder comes back unchanged'
    Check ((Get-StableRepo '' $link) -eq '') 'an empty folder name comes back unchanged'

    # 8. Get-StableExe: a program file inside the folder is named through the link; one outside it is left alone.
    $exeDir = Join-Path $b 'target\release'; $null = New-Item -ItemType Directory -Force -Path $exeDir
    $exe = Join-Path $exeDir 'victory.exe'; [IO.File]::WriteAllText($exe, 'x')
    $link4 = Join-Path $root 'run4'
    $r = Get-StableExe $exe $b $link4
    Check ($r -ieq (Join-Path $link4 'target\release\victory.exe')) "a program file in the folder goes through the link ($r)"
    Check ((Get-StableRepo $b $link4) -ieq $link4) 'the game start then uses the same link'
    $other = Join-Path $root 'elsewhere.exe'; [IO.File]::WriteAllText($other, 'x')
    Check ((Get-StableExe $other $b $link4) -ieq $other) 'a program file outside the folder is left alone'
    Check ((Get-StableExe $exe $b $plain) -ieq $exe) 'no usable link: the program file is left alone'
    Check ((Get-StableExe '' $b $link4) -eq '') 'an empty program name comes back unchanged'

    # 9. auto: a folder Windows holds a filled cache for keeps its own path; a new one takes the link; a link stays.
    $cache = Join-Path $root 'D3DSCache'; $entry = Join-Path $cache '0123456789abcdef'; $null = New-Item -ItemType Directory -Force -Path $entry
    $file = Join-Path $entry 'x.dxcache'
    [IO.File]::WriteAllBytes($file, [byte[]](,0 * 40941) + [Text.Encoding]::UTF8.GetBytes($exe.ToUpperInvariant()) + [byte[]](,0 * 90000))
    Check (Test-DriverCacheFilled $b $cache 1000) 'a filled cache of a program in the folder is found (any letter case)'
    Check (-not (Test-DriverCacheFilled $a $cache 1000)) 'another folder has none'
    Check (-not (Test-DriverCacheFilled $b $cache)) 'a small cache (a helper run) does not count'
    Check (-not (Test-DriverCacheFilled $b (Join-Path $root 'no-cache'))) 'no cache folder: none'
    $held = [IO.File]::Open($file, [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::ReadWrite)
    try { Check (Test-DriverCacheFilled $b $cache 1000) 'a cache file in use is still read' } finally { $held.Dispose() }
    $link5 = Join-Path $root 'run5'
    Check (Test-StablePathAuto $a $link5 $cache) 'auto: a new folder takes the fixed path'
    $big = [IO.File]::Open($file, [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite); try { $big.SetLength(101MB) } finally { $big.Dispose() }
    Check (-not (Test-StablePathAuto $b $link5 $cache)) 'auto: a folder with a filled cache keeps its own path'
    $null = Get-StableRepo $a $link5
    Check (Test-StablePathAuto $b $link5 $cache) 'auto: once the link is there every folder uses it'
    Check (-not (Test-StablePathAuto $a $plain $cache)) 'auto: a real folder at the link path means no'
    Check (-not (Test-StablePathEnabled 'auto' '') -and -not (Test-StablePathEnabled '' '' $a) -and (Test-StablePathEnabled '1' '' $a)) 'auto needs a folder; unset stays off; 1 is unchanged'
} finally {
    foreach ($l in 'run', 'run2', 'run3', 'run4', 'run5') { $p = Join-Path $root $l; if (IsLink $p) { [IO.Directory]::Delete($p, $false) } }
    if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue }
}
if ($fails) { Write-Host "$fails check(s) failed"; exit 1 }
Write-Host 'all checks passed'
exit 0
