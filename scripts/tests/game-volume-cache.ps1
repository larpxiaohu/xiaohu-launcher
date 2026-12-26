# Test of XIAOHU_CACHE_ON_GAME_VOLUME in a start from the launcher (Get-GameVolumeCache, scripts\launch-checks.ps1, and the
# piece of play-foxhound.ps1 that names the cache folder for the game):
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\tests\game-volume-cache.ps1 [-Work <folder on an NTFS drive>]
# (pwsh too). Makes its folders under -Work (default: the TEMP folder), starts nothing, and removes what it made.
param([string]$Work = '')
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\launch-checks.ps1')
if (-not $Work) { $Work = $env:TEMP }
$root = Join-Path $Work ("cache [test] {0}" -f $PID)
$fails = 0
function Check([bool]$ok, [string]$what) { if ($ok) { Write-Host "ok   $what" } else { Write-Host "FAIL $what"; $script:fails++ } }
function Put([string]$path) { [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path)); [IO.File]::WriteAllText($path, 'x') }
$t = [IO.File]::ReadAllText((Join-Path $PSScriptRoot '..\play-foxhound.ps1')).Replace("`r`n", "`n")
$a = $t.IndexOf("if (-not `$settings['XIAOHU_CACHE_DIR'] -and"); $b = $t.IndexOf("if (-not `$settings['XIAOHU_DLSS_PATH'] -and")
if ($a -lt 0 -or $b -lt $a) { Write-Host 'FAIL play-foxhound.ps1 no longer has the two places this test cuts it at'; exit 1 }
$wire = [scriptblock]::Create($t.Substring($a, $b - $a))
# The folder the start gives the game, with $menu as victory-settings.txt.
function Get-Given($menu) { $checks = $true; $settings = @{}; foreach ($k in $menu.Keys) { $settings[$k] = $menu[$k] }; & $wire 6> $null; return $settings['XIAOHU_CACHE_DIR'] }

$names = 'XIAOHU_HOME', 'VICTORY_HOME', 'XIAOHU_CACHE_DIR', 'VICTORY_CACHE_DIR', 'XIAOHU_GAME_DIR', 'VICTORY_GAME_DIR', 'XIAOHU_CACHE_ON_GAME_VOLUME', 'VICTORY_CACHE_ON_GAME_VOLUME', 'VICTORY_CONFIG', 'LOCALAPPDATA'
$before = @{}; foreach ($n in $names) { $before[$n] = [Environment]::GetEnvironmentVariable($n) }
$link = "$root\link"; $denied = "$root\locked"
try {
    foreach ($n in $names) { [Environment]::SetEnvironmentVariable($n, $null) }
    $env:LOCALAPPDATA = "$root\local"
    $victoryHome = "$root\local\victory"; $user = "$victoryHome\cache"
    $repo = "$root\program"; [void][IO.Directory]::CreateDirectory($repo)
    $game = "$root\drive\GTA [VI]"; $beside = "$game.xiaohu-cache"
    Put "$game\game_scarlett_master.exe"
    $on = @{ XIAOHU_CACHE_ON_GAME_VOLUME = '1' }

    Check ((Get-CacheDir '' $repo $on) -ieq $user -and (Get-GameVolumeCache $user $repo $on).Note) 'the game not known yet: the usual folder, and a word why'
    Set-FoundGameDir $game
    foreach ($off in @{}, @{ XIAOHU_CACHE_ON_GAME_VOLUME = '0'; VICTORY_CACHE_ON_GAME_VOLUME = '1' }) {
        Check ((Get-CacheDir '' $repo $off) -ieq $user -and (Get-Given $off) -ieq $user -and -not (Get-GameVolumeCache $user $repo $off).Note) "off ($($off.Count) lines): the usual folder"
    }
    foreach ($yes in $on, @{ VICTORY_CACHE_ON_GAME_VOLUME = 'ON' }) {
        Check ((Get-CacheDir '' $repo $yes) -ieq $beside -and (Get-Given $yes) -ieq $beside) "on ($($yes.Keys)): beside the game, for the checks and for the game"
    }
    $env:XIAOHU_CACHE_ON_GAME_VOLUME = 'yes'
    Check ((Get-Given @{}) -ieq $beside) 'on in the environment'
    $env:XIAOHU_CACHE_ON_GAME_VOLUME = $null
    Check (-not [IO.Directory]::Exists($beside)) 'looking makes no folder'
    $named = @{ XIAOHU_CACHE_ON_GAME_VOLUME = '1'; XIAOHU_CACHE_DIR = "$root\mine" }
    Check ((Get-CacheDir "$root\mine" $repo $named) -ieq "$root\mine" -and (Get-Given $named) -ieq "$root\mine") 'a folder named by hand wins'

    [void][IO.Directory]::CreateDirectory("$user\pipelines")
    Check ((Get-Given $on) -ieq $beside) 'empty folders are no cache'
    Put "$beside\pipelines\new.bin"
    Check ((Get-Given $on) -ieq $beside -and [IO.File]::Exists("$beside\pipelines\new.bin")) 'the next start stays beside the game'
    Put "$user\pipelines\old.bin"
    $r = Get-GameVolumeCache $user $repo $on
    Check ($r.Path -ieq $user -and $r.Note -and $r.Note -notlike '*To move them*' -and (Get-Given $on) -ieq $user) 'shaders there already: they stay in use'
    Check ([IO.File]::Exists("$user\pipelines\old.bin") -and [IO.File]::Exists("$beside\pipelines\new.bin")) 'neither cache was moved or deleted'
    [IO.Directory]::Delete($beside, $true)
    Check ((Get-GameVolumeCache $user $repo $on).Note.EndsWith("move that folder to $beside")) 'how to move them is said'
    [IO.Directory]::Delete($user, $true)

    $null = & "$env:SystemRoot\System32\cmd.exe" /c mklink /J "`"$link`"" "`"$game`""
    Set-FoundGameDir $link
    Check ((Get-Given $on) -ieq $beside) 'a link to the game: beside the folder it leads to'
    [AppDomain]::CurrentDomain.SetData('XiaohuGameDir', $null)
    [IO.File]::WriteAllText("$repo\game_dir.txt", "$game\`r`n")
    Check ((Get-Given $on) -ieq $beside) 'the game out of game_dir.txt'
    [IO.File]::Delete("$repo\game_dir.txt")

    Put "$root\source\.xiaohu-root"; Put "$root\source\game\game_scarlett_master.exe"
    Set-FoundGameDir "$root\source\game"
    Check ((Get-Given $on) -ieq $user) 'never inside a source tree'
    Put "$denied\game\game_scarlett_master.exe"
    $who = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $null = & "$env:SystemRoot\System32\icacls.exe" $denied /deny "*${who}:(AD,WD)"
    Set-FoundGameDir "$denied\game"
    $r = Get-GameVolumeCache $user $repo $on
    Check ($r.Path -ieq $user -and $r.Note) "nothing can be written beside the game: the usual folder ($($r.Note))"
}
finally {
    foreach ($n in $names) { [Environment]::SetEnvironmentVariable($n, $before[$n]) }
    [AppDomain]::CurrentDomain.SetData('XiaohuGameDir', $null)
    if ([IO.Directory]::Exists($denied)) { $null = & "$env:SystemRoot\System32\icacls.exe" $denied /reset /T /Q }
    if ([IO.Directory]::Exists($link)) { [IO.Directory]::Delete($link) }
    if ([IO.Directory]::Exists($root)) { [IO.Directory]::Delete($root, $true) }
}
if ($fails) { Write-Host "$fails FAILED"; exit 1 }
Write-Host "game volume cache: all ok (PowerShell $($PSVersionTable.PSVersion))"
exit 0
