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
    # 10. What the switch is where nobody set it.
    $was = $script:StablePathDefault
    $script:StablePathDefault = '1'
    Check ((Test-StablePathEnabled '' '' $a) -and -not (Test-StablePathEnabled '0' '' $a)) 'the default can be on; 0 still turns it off'
    $script:StablePathDefault = 'auto'
    Check (-not (Test-StablePathEnabled '' '')) 'the default auto needs a folder too'
    $script:StablePathDefault = $was

    # 11. Where the link leads, and a program started through it: Windows names it by the link.
    $link6 = Join-Path $root 'run6'; $null = Get-StableRepo $a $link6
    Check ((Get-StableTarget $link6) -ieq $a -and (Get-StableTarget $plain) -eq '' -and (Get-StableTarget (Join-Path $root 'none')) -eq '') 'where the link leads'
    Check ((ConvertFrom-StablePath (Join-Path $link6 'target\release\victory.exe') $link6) -ieq (Join-Path $a 'target\release\victory.exe')) 'a program path through the link is the folder''s own'
    Check ((ConvertFrom-StablePath $link6 $link6) -ieq $a -and (ConvertFrom-StablePath "$link6-2\x.exe" $link6) -eq "$link6-2\x.exe" -and (ConvertFrom-StablePath $exe $link6) -eq $exe -and (ConvertFrom-StablePath '' $link6) -eq '') 'any other path stays as it is'
    $wasLocal = $env:LOCALAPPDATA
    try {
        $gone = @(foreach ($d in 'Q', 'R', 'U', 'V', 'W', 'Y', 'Z') { if (-not [IO.Directory]::Exists("${d}:\\")) { $d } })[0]
        $env:LOCALAPPDATA = "${gone}:\none"; $x = try { ConvertFrom-StablePath $exe } catch { 'stopped' }
        $env:LOCALAPPDATA = $root; $y = ConvertFrom-StablePath (Join-Path $root 'victory-run\x.exe'); $z = ConvertFrom-StablePath '\\pc\share\victory.exe'
    } finally { $env:LOCALAPPDATA = $wasLocal }
    Check ($x -eq $exe -and $y -eq (Join-Path $root 'victory-run\x.exe') -and $z -eq '\\pc\share\victory.exe') 'no link, a network path, a user folder on a drive that is not there: the path stays as it is, nothing stops'
    # The same for a folder with odd letters.
    $odd = Join-Path $root "r $([char]0xFC)$([char]0x4E2D) & 'x'"; $null = [IO.Directory]::CreateDirectory((Join-Path $odd 'scripts'))
    Check ((Get-StableRepo $odd $link6) -ieq $link6 -and (Get-StableTarget $link6) -ieq $odd -and (ConvertFrom-StablePath "$link6\a.exe" $link6) -ieq "$odd\a.exe") 'a folder with odd letters'
    # Windows PowerShell makes no link to a folder with [ ] in its name: then the folder's own path, no error.
    $odd = Join-Path $root 'r [1]'; $null = [IO.Directory]::CreateDirectory((Join-Path $odd 'scripts')); $r = Get-StableRepo $odd $link6
    Check ($r -ceq $odd -or ($r -ieq $link6 -and (Get-StableTarget $link6) -ieq $odd)) 'a folder with [ ] in its name: the link or its own path'
    # A folder that was moved away: the link leads nowhere, and the next start turns it.
    $moved = Join-Path $root 'release-moved'; $null = New-Item -ItemType Directory -Force -Path (Join-Path $moved 'scripts')
    $null = Get-StableRepo $moved $link6
    $there = Join-Path $root 'release-there'; [IO.Directory]::Move($moved, $there)
    Check ((Get-StableRepo $there $link6) -ieq $link6 -and (Get-StableTarget $link6) -ieq $there) 'a folder that was moved: its next start turns the link after it'
    $null = Get-StableRepo $a $link6

    # 12. Two folders started at once: the link stays with the start that has it until that start ends (-Hold).
    $flag = Join-Path $root 'end.flag'; $has = Join-Path $root 'has.flag'
    $self = [Diagnostics.Process]::GetCurrentProcess().MainModule.FileName
    $child = Join-Path $root 'hold.ps1'
    [IO.File]::WriteAllText($child, ". '$(Join-Path $PSScriptRoot '..\launch-checks.ps1')'`r`n[IO.File]::WriteAllText('$has.tmp', (Get-StableRepo '$a' '$link6' -Hold)); [IO.File]::Move('$has.tmp', '$has')`r`nfor (`$i = 0; `$i -lt 300 -and -not (Test-Path '$flag'); `$i++) { Start-Sleep -Milliseconds 50 }`r`n")
    $psi = New-Object Diagnostics.ProcessStartInfo($self, "-NoProfile -ExecutionPolicy Bypass -File `"$child`""); $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
    $p = [Diagnostics.Process]::Start($psi)
    for ($i = 0; $i -lt 300 -and -not (Test-Path -LiteralPath $has); $i++) { Start-Sleep -Milliseconds 50 }
    Check ([IO.File]::ReadAllText($has) -ieq $link6) 'the first of two starts gets the link'
    Check ((Get-StableRepo $b $link6 -Hold) -ieq $b -and (Get-StableTarget $link6) -ieq $a) 'the second, from another folder, keeps its own path and leaves the link alone'
    Check ((Get-StableRepo $a $link6) -ieq $link6) 'the window of the same folder still goes through the link'
    [IO.File]::WriteAllText($flag, 'x'); $null = $p.WaitForExit(20000)
    Check ((Get-StableRepo $b $link6) -ieq $link6 -and (Get-StableTarget $link6) -ieq $b) 'when the first has ended the link can be turned'
} finally {
    foreach ($l in 'run', 'run2', 'run3', 'run4', 'run5', 'run6') { $p = Join-Path $root $l; if (IsLink $p) { [IO.Directory]::Delete($p, $false) } }
    if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue }
}
if ($fails) { Write-Host "$fails check(s) failed"; exit 1 }
Write-Host 'all checks passed'
exit 0
