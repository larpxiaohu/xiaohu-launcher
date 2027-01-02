# The second engine in the launcher (scripts\launcher-native.ps1): the choice, its folders, the copy of the saves, what it is
# told of the settings, its first setup, what a start that goes wrong leads to, and its part of the report.
#   pwsh -NoProfile -File scripts\tests\launcher-native.ps1 [-Work <folder>] [-All] [-NoReport]      (powershell 5.1 too)
# Neither the game nor xiaohu-native.exe is started: a small program made here stands in for it. All files are made up, in a
# folder of the test's own; Classic's made-up folder must be the same byte for byte after everything.
param([string]$Work = '', [switch]$All, [switch]$NoReport)
$ErrorActionPreference = 'Stop'
$scripts = Split-Path $PSScriptRoot -Parent
$tree = Split-Path $scripts -Parent
if (-not $Work) { $Work = if (Test-Path -LiteralPath 'E:\vt\tmp' -PathType Container) { 'E:\vt\tmp' } else { [IO.Path]::GetTempPath() } }
$root = Join-Path $Work ("launcher-native-{0}-{1}" -f $PID, ([guid]::NewGuid().ToString('N').Substring(0, 6)))
$script:fails = 0; $script:count = 0
function Test-That($Ok, [string]$What) {
    $script:count++
    if (-not $Ok) { $script:fails++ }
    if ($All -or -not $Ok) { Write-Host "$(if ($Ok) { 'ok  ' } else { 'FAIL' }) $What" }
}
$clear = { Get-ChildItem Env:XIAOHU_*, Env:VICTORY_*, Env:GTA6_* -ErrorAction SilentlyContinue | ForEach-Object { Remove-Item "Env:$($_.Name)" } }
$kept = @{}; Get-ChildItem Env:XIAOHU_*, Env:VICTORY_*, Env:GTA6_* -ErrorAction SilentlyContinue | ForEach-Object { $kept[$_.Name] = $_.Value }
$keptLocal = $env:LOCALAPPDATA
$utf8 = New-Object Text.UTF8Encoding($false)
function Put([string]$Path, [string]$Text = 'x') { [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($Path)); [IO.File]::WriteAllText($Path, $Text, $utf8) }
# Every file below a folder with its bytes and its time, as one text.
function Get-TreeText([string]$Dir) {
    if (-not [IO.Directory]::Exists($Dir)) { return '' }
    return (@([IO.Directory]::GetFileSystemEntries($Dir, '*', [IO.SearchOption]::AllDirectories) | Sort-Object | ForEach-Object {
                "$_|$(if ([IO.File]::Exists($_)) { "$([IO.File]::GetLastWriteTimeUtc($_).Ticks)|$([Convert]::ToBase64String([IO.File]::ReadAllBytes($_)))" })" }) -join "`n")
}
# A version of a save as both engines write it: manifest, blobs, and the parts by number.
function Put-Save([string]$Dir, [string]$Name, [string[]]$Parts, [int]$Said = -1) {
    [void][IO.Directory]::CreateDirectory($Dir)
    $m = New-Object IO.MemoryStream
    foreach ($s in @($Name, '') + @(for ($i = 0; $i -lt $Parts.Count; $i++) { "part$i" })) { $b = $utf8.GetBytes($s); $m.Write([BitConverter]::GetBytes([uint32]$b.Length), 0, 4); $m.Write($b, 0, $b.Length) }
    [IO.File]::WriteAllBytes("$Dir\manifest", $m.ToArray())
    [IO.File]::WriteAllBytes("$Dir\blobs", [BitConverter]::GetBytes([uint32]$(if ($Said -ge 0) { $Said } else { $Parts.Count })))
    for ($i = 0; $i -lt $Parts.Count; $i++) { [IO.File]::WriteAllText("$Dir\$i", $Parts[$i], $utf8) }
}
try {
    & $clear
    $env:LOCALAPPDATA = Join-Path $root 'local'
    . (Join-Path $scripts 'launch-checks.ps1')
    . (Join-Path $scripts 'launcher-native.ps1')
    $text = [IO.File]::ReadAllText((Join-Path $scripts 'launcher-native.ps1'))
    Test-That ($text -notmatch '[^\x00-\x7F]') 'launcher-native.ps1 is ASCII only'
    $repo = Join-Path $root 'app'
    $appHome = Join-Path $root 'local\victory'
    [void][IO.Directory]::CreateDirectory($repo)
    [void][IO.Directory]::CreateDirectory($appHome)

    # ---- The choice ----
    Test-That ((Get-NativeExe $repo) -eq '' -and (Get-EngineToStart @{ XIAOHU_ENGINE = 'native' } $repo) -eq 'classic') 'without its program Classic starts, whatever the line says'
    $exe = Join-Path $repo 'target\native\xiaohu-native.exe'
    Put $exe
    $said = @(foreach ($v in $null, '', 'classic', 'native', ' "Native" ', '1', 'nativ') { Get-EngineToStart @{ XIAOHU_ENGINE = $v } $repo }) -join ','
    Test-That ($said -eq 'classic,classic,classic,native,native,classic,classic' -and (Get-EngineToStart $null $repo) -eq 'classic') "Classic unless the line says native ($said)"

    # ---- Nobody has chosen ----
    $r4 = 'NVIDIA GeForce RTX 4070'
    $by = @(foreach ($c in @($r4, $null, $false), @('NVIDIA GeForce RTX 2060', $null, $false), @($r4, @{ Key = 'pc_small_card' }, $false), @($r4, $null, $true), @('NVIDIA GeForce GTX 1660 Ti', $null, $false), @('NVIDIA GeForce GTX 1080', $null, $false),
            @('Intel(R) Arc(TM) B580 Graphics', $null, $false), @('', $null, $false)) { Get-EngineByItself @c }) -join ','
    Test-That ($by -eq 'native,native,classic,classic,classic,classic,classic,classic') "nobody chose: Native on an RTX card that can run it, Classic after a way back and on all else ($by)"
    $rad = @(foreach ($on in $false, $true) { $NativeFirstOnRadeon = $on; foreach ($c in 'AMD Radeon RX 6700 XT', 'AMD Radeon RX 580') { Get-EngineByItself $c } }) -join ','
    $NativeFirstOnRadeon = $false
    Test-That ($rad -eq 'classic,classic,native,classic' -and [regex]::Matches($text, '(?m)^\$NativeFirstOnRadeon = \$false$').Count -eq 1) "a Radeon has Classic by itself, and one line changes that ($rad)"
    $keeps = @(foreach ($v in $null, '', 'classic', 'native') { "$(Get-EngineNoted @{ XIAOHU_ENGINE = $v })/$(Get-EngineToStart @{ XIAOHU_ENGINE = $v } $repo 'native')/$(Get-EngineToStart @{ XIAOHU_ENGINE = $v } $repo)" }) -join ' '
    Test-That ($keeps -eq '/native/classic /native/classic classic/classic/classic native/native/native') "a choice that is written down stays, and other starters have Classic without one ($keeps)"
    Test-That ((Get-EngineToStart @{} (Join-Path $root 'no-native') 'native') -eq 'classic') 'without its program Classic starts there too'
    # Classic's saves, and Native for the first time without having been chosen: asked once, and nothing of Classic's is touched.
    $fp = Get-NativePlace @{} $repo
    $saveAt = "$($fp.ClassicData)\7952987A\saves\u1\scid\slot1"
    $none = Get-NativeFirstMeeting @{} $fp
    Put "$saveAt\x"
    $wasTree = Get-TreeText $fp.ClassicData
    $meets = @((Get-NativeFirstMeeting @{} $fp), (Get-NativeFirstMeeting @{ XIAOHU_ENGINE = 'native' } $fp), (Get-NativeFirstMeeting @{ XIAOHU_ENGINE = 'classic' } $fp))
    Put "$($fp.Title)\saves\u1\scid\slot1\x"
    $meets += Get-NativeFirstMeeting @{} $fp
    $same = $wasTree -ceq (Get-TreeText $fp.ClassicData)
    [IO.Directory]::Delete((Join-Path $fp.Title 'saves'), $true); [IO.Directory]::Delete("$($fp.ClassicData)\7952987A", $true)
    Test-That (-not $none -and ($meets -join ',') -eq 'copy,,,kept' -and $same) "with saves in Classic the first Native start by itself is asked for, also where Native has older ones ($none, $($meets -join ','))"

    # ---- Folders ----
    $place = Get-NativePlace @{} $repo
    Test-That (-not $place.Trouble -and $place.Data -eq "$appHome\data-native" -and $place.Cache -eq "$appHome\cache-native" -and $place.Logs -eq "$appHome\data-native\logs" -and $place.ClassicData -eq "$appHome\data") "its own folders beside Classic's ($($place.Data); $($place.Trouble))"
    foreach ($bad in @("$appHome\data", 'as Classic'), @("$appHome\data\7952987A\saves", 'in Classic''s'), @($appHome, 'around Classic''s'), @("$appHome\logs", 'the logs'), @("$appHome\cache-native", 'its own cache')) {
        Test-That ((Get-NativePlace @{ XIAOHU_NATIVE_DATA_DIR = $bad[0] } $repo).Trouble) "a folder for its saves is refused: $($bad[1])"
    }
    Test-That ((Get-NativePlace @{ XIAOHU_DATA_DIR = "$appHome\data-native" } $repo).Trouble) 'Classic''s saves in the folder of Native: refused'
    Test-That ((Get-NativePlace @{ XIAOHU_NATIVE_CACHE_DIR = "$appHome\cache" } $repo).Trouble) 'Classic''s cache is refused'
    $two = @(foreach ($n in 'XIAOHU_CACHE_DIR', 'VICTORY_CACHE_DIR') { foreach ($x in "$root\s", "$root\s\in", $root, "$root\t") { [bool](Get-NativePlace @{ XIAOHU_NATIVE_CACHE_DIR = "$root\s"; $n = $x } $repo).Trouble } }) -join ','
    Test-That ($two -ceq 'True,True,True,False,True,True,True,False') "one folder for the shaders of both is refused, by either name of Classic's line ($two)"
    # What is said of it: shaders or saves, as it is, and the way out.
    $NativeLanguage = 'en'
    $t1 = (Get-NativePlace @{ XIAOHU_CACHE_DIR = "$root\s"; XIAOHU_NATIVE_CACHE_DIR = "$root\s" } $repo).Trouble; $t2 = (Get-NativePlace @{ XIAOHU_NATIVE_DATA_DIR = "$appHome\data\in" } $repo).Trouble
    $t3 = (Get-NativePlace @{ XIAOHU_CACHE_DIR = $appHome } $repo).Trouble; $t4 = (Get-NativePlace @{ XIAOHU_NATIVE_CACHE_DIR = "$appHome\data-native\x" } $repo).Trouble
    Test-That ($t1 -like "The shader folder of Native*Settings, $($NativeEnglish.shader_folder)*$($NativeEnglish.shader_usual)*" -and $t1 -notmatch 'saves' -and $t2 -like 'The folder of Native''s saves*out: XIAOHU_NATIVE_DATA_DIR.' -and $t3 -like '*out: XIAOHU_CACHE_DIR.' -and $t4 -like 'The shader folder*data-native*') "one folder for two things: said as it is, with the way out ($t1 | $t2 | $t3)"
    $NativeLanguage = ''
    # The root of a drive is a folder like any other. (Only looked at.)
    $dr = [IO.Path]::GetPathRoot($root); $cd = [Environment]::CurrentDirectory; $NativeLanguage = 'en'
    $t1 = "$(ConvertTo-LongPath 'C:\' 300) $(ConvertTo-LongPath 'C:/' 300) $(ConvertTo-LongPath 'C:\a\' 300)"; $t2 = try { Get-PathKind $dr } catch { $_.Exception.GetBaseException().GetType().Name }
    $l = Lock-ClassicSaves @{ ClassicData = $dr; Title = "$root\none" } { $false }; $t3 = $l.Ok; Unlock-ClassicSaves $l
    try { [Environment]::CurrentDirectory = $root; $t4 = "$(Resolve-RealPath $dr) $(Test-PathWithin "${dr}elsewhere\x" (Resolve-RealPath $dr)) $(Test-PathWithin (Resolve-RealPath $dr) "${dr}elsewhere")" } finally { [Environment]::CurrentDirectory = $cd }
    $t5 = [bool](Get-NativePlace @{ XIAOHU_DATA_DIR = $dr; XIAOHU_NATIVE_DATA_DIR = "${dr}elsewhere" } $repo).Trouble
    Test-That ($t1 -ceq '\\?\C:\ \\?\C:\ \\?\C:\a' -and $t2 -eq 'dir' -and $t3 -and $t4 -ceq "$dr True False" -and $t5) "the root of a drive is a folder too ($t1 | $t2 | $t3 | $t4 | $t5)"
    $NativeLanguage = ''
    # The row "Shader folder": where the shaders may go.
    $NativeLanguage = 'en'; $gd = "$root\sf\game"; Put "$gd\game_scarlett_master.exe"; Put "$root\sf\mine\letter.txt"; Put "$root\sf\had\pipelines\x.bin"; Put "$root\sf\a file"
    $m = @{ XIAOHU_CACHE_DIR = "$root\sf\classic"; XIAOHU_NATIVE_CACHE_DIR = "$root\sf\native" }
    $may = { param($e, $f, [int64]$free = 99999) $r = Test-ShaderFolder $e $f $m $repo $gd $free; if ($r.Why) { @('inside', 'write', 'room' | Where-Object { $r.Why.StartsWith(($NativeEnglish["shader_$_"] -split '\{')[0]) })[0] } else { $r.Path.Replace("$root\sf\", '') } }
    $was = Get-TreeText "$root\sf"
    $no = @(foreach ($f in "$root\sf\classic", "$root\sf\classic\in", "$gd\shaders", $gd, "$appHome\data\x", "$appHome\data-native", "$root\sf\a file", 'Q?:\x', "$root\sf\a file\x") { & $may 'native' $f }) + @((& $may 'classic' "$root\sf\native\x"), (& $may 'classic' "$appHome\cache-native"), (& $may 'native' "$root\sf\small\one" 2000))
    Test-That (($no -join ',') -ceq 'inside,inside,inside,inside,inside,inside,write,write,write,inside,inside,room' -and (Get-TreeText "$root\sf") -ceq $was) "not with the other engine, the game, the saves or on a file or a full drive, and nothing is left behind ($($no -join ','))"
    $yes = @((& $may 'native' "$root\sf\new\deep"), (& $may 'native' "$root\sf\mine"), (& $may 'classic' "$root\sf\mine"), (& $may 'classic' "$root\sf\had\"), (& $may 'native' ''), (& $may 'native' "$root\sf\native")) -join ','
    Test-That ($yes -ceq 'new\deep,mine\Xiaohu-Shaders-Native,mine\Xiaohu-Shaders-Classic,had,,native' -and [IO.File]::Exists("$root\sf\mine\letter.txt") -and @([IO.Directory]::GetFiles("$root\sf", '.xiaohu-try*', 'AllDirectories')).Count -eq 0) "a new folder, one with shaders, and one inside a folder with other things ($yes)"; $NativeLanguage = ''
    $other = Get-NativePlace @{ XIAOHU_NATIVE_DATA_DIR = "$root\elsewhere" } $repo
    Test-That (-not $other.Trouble -and $other.Data -eq "$root\elsewhere") 'another folder named by hand is taken'
    $throws = { param($p) try { Assert-NativeWrite $p $place; $false } catch { $true } }
    Test-That ((& $throws "$appHome\data\x") -and (& $throws "$repo\victory-settings.txt") -and (& $throws "$appHome\data-native\..\data\x") -and (& $throws "$appHome\data-native2\x") -and -not (& $throws "$appHome\data-native\x")) 'nothing is written outside its folders'

    # ---- The saves ----
    # Each case has a made-up folder of Classic's and one of Native's; Classic's is compared byte for byte after every copy.
    $user = 'saves\0009000000000001\00000000-0000-0000-0000-00007952987a'
    $is = { param($p) if ([IO.File]::Exists($p)) { [IO.File]::ReadAllText($p) } else { '-' } }
    $of = { param($n) Get-SaveFolderName $n }
    function New-Case([string]$Name, [hashtable]$More = @{}) {
        $d = Join-Path $root "case-$Name"
        $menu = @{ XIAOHU_HOME = "$d\home"; XIAOHU_DATA_DIR = "$d\classic"; XIAOHU_NATIVE_DATA_DIR = "$d\native"; XIAOHU_NATIVE_CACHE_DIR = "$d\cache" }
        foreach ($k in $More.Keys) { $menu[$k] = $More[$k] }
        [void][IO.Directory]::CreateDirectory("$d\game")
        $p = Get-NativePlace $menu $repo
        if ($p.Trouble) { throw "case ${Name}: $($p.Trouble)" }
        return @{ Dir = $d; Place = $p; Data = "$d\classic"; Real = "$d\classic\7952987A"; To = "$($p.Title)\$user"; Title = $p.Title; Game = "$d\game" }
    }
    function Copy-Case($Case, [switch]$Again, [int64]$FreeMB = -2, [bool]$Runs = $false) {
        $was = Get-TreeText $Case.Data
        $r = Copy-ClassicSaves $Case.Place $Case.Game -Again:$Again -FreeMB $FreeMB -Running ([scriptblock]::Create("`$$Runs"))
        $r.Same = (Get-TreeText $Case.Data) -ceq $was
        $r.Rest = @([IO.Directory]::GetDirectories($Case.Dir, '.seed*', 'AllDirectories')).Count
        return $r
    }
    # (A value of the function's own, from its description: the sum of "a".)
    Test-That ((& $of 'a') -ceq 'a~af63dc4c8601ec8c' -and (& $of 'x/y.z') -clike 'x%2Fy%2Ez~*' -and (& $of ('n' * 120)).Length -eq 117 -and (ConvertFrom-SaveFile 'x%2Fy%2Ez') -ceq 'x/y.z' -and $null -eq (ConvertFrom-SaveFile 'x.y') -and $null -eq (ConvertFrom-SaveFile '%41')) 'the name of a save''s folder is made as both engines make it'

    $c = New-Case 'plain'
    $r = Copy-Case $c
    Test-That ($r.State -eq 'none' -and $r.Same -and -not [IO.Directory]::Exists($c.Title)) "no saves at all: said, and nothing is made ($($r.State) $($r.Why))"
    Put-Save "$($c.Real)\$user\$(& $of 'SARC0001')\v3" 'SARC0001' 'old three', 'b'
    Put-Save "$($c.Real)\$user\$(& $of 'SARC0001')\v12" 'SARC0001' 'new twelve', 'b', ''
    Put-Save "$($c.Real)\$user\$(& $of 'SARC0001')\v13.new" 'SARC0001' @('half')
    Put-Save "$($c.Real)\$user\$(& $of 'SARC0003')\v0" 'SARC0003' @('zero')
    Put-Save "$($c.Real)\$user\$(& $of 'SARC0004')\v1" 'SARC0004' 'a', 'b'; [IO.File]::Delete("$($c.Real)\$user\$(& $of 'SARC0004')\v1\1")
    Put-Save "$($c.Real)\$user\$(& $of 'SettingsProfileSettings')\v2" 'SettingsProfileSettings' @('common')
    Put "$($c.Real)\storage\GA6photo1" 'photo'; Put "$($c.Real)\storage\deep\er\file" 'deep'; Put "$($c.Real)\achievements.txt" "1`t100"; Put "$($c.Real)\settings.ini" "[picture]`r`nupscaler = xess`r`n"
    $r = Copy-Case $c -FreeMB 100
    Test-That ($r.State -eq 'failed' -and $r.Same -and $r.Rest -eq 0 -and -not [IO.Directory]::Exists($c.Title)) "a full disk: nothing half made stays ($($r.Why))"
    $r = Copy-Case $c
    Test-That ($r.State -eq 'copied' -and $r.Saves -eq 2 -and $r.Left -eq 1 -and $r.Same -and $r.Rest -eq 0) "whole saves are copied, one that is whole in no version is named ($($r.State), $($r.Saves), $($r.Left) $($r.Why))"
    Test-That ((& $is "$($c.To)\$(& $of 'SARC0001')\v12\0") -eq 'new twelve' -and (& $is "$($c.To)\$(& $of 'SARC0001')\v12\2") -eq '' -and @([IO.Directory]::GetDirectories("$($c.To)\$(& $of 'SARC0001')")).Count -eq 1) 'the newest whole version alone, by number and not by letters'
    Test-That ((& $is "$($c.To)\$(& $of 'SARC0003')\v1\0") -eq 'zero' -and -not [IO.Directory]::Exists("$($c.To)\$(& $of 'SARC0004')")) 'version nought becomes one; what is not whole does not come along'
    Test-That ((& $is "$($c.To)\$(& $of 'SettingsProfileSettings')\v2\0") -eq 'common' -and (& $is "$($c.Title)\storage\GA6photo1") -eq 'photo' -and (& $is "$($c.Title)\storage\deep\er\file") -eq 'deep' -and (& $is "$($c.Title)\achievements.txt") -eq "1`t100") 'photos, stored files and trophies come along'
    Test-That (-not [IO.File]::Exists("$($c.Title)\settings.ini") -and (& $is "$($c.Title)\seeded-from.txt") -match '(?m)^saves=2\r?$') 'Classic''s settings.ini is not copied, and a note says what was'
    [IO.File]::AppendAllText("$($c.To)\$(& $of 'SARC0001')\v12\0", ' and more')
    $r = Copy-Case $c
    Test-That ($r.State -eq 'kept' -and $r.Same -and (& $is "$($c.Real)\$user\$(& $of 'SARC0001')\v12\0") -eq 'new twelve') 'the next start leaves its saves alone, and a change in them is none in Classic''s'
    Put "$($c.Title)\settings.ini" 'its own'; Put "$($c.Title)\profiles.txt" 'two'; Put-Save "$($c.Title)\profiles\two\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('of another profile')
    $r = Copy-Case $c -Again
    Test-That ($r.State -eq 'copied' -and (& $is "$($c.To)\$(& $of 'SARC0001')\v12\0") -eq 'new twelve' -and (& $is "$($r.Aside)\$user\$(& $of 'SARC0001')\v12\0") -eq 'new twelve and more' -and (& $is "$($c.Title)\settings.ini") -eq 'its own' -and (& $is "$($c.Title)\profiles\two\$user\$(& $of 'SARC0001')\v1\0") -eq 'of another profile') "asked for again: its saves lie aside, its settings and other profiles stay ($($r.Aside) $($r.Why))"
    Put-Save "$($c.To)\$(& $of 'SettingsProfileSettings')\v5" 'SettingsProfileSettings' @('native own')
    $r = Copy-Case $c -Again
    Test-That ($r.State -eq 'copied' -and $r.Same -and $r.Aside -and (& $is "$($c.To)\$(& $of 'SettingsProfileSettings')\v5\0") -eq 'native own' -and -not [IO.Directory]::Exists("$($c.To)\$(& $of 'SettingsProfileSettings')\v2") -and (& $is "$($r.Aside)\$user\$(& $of 'SettingsProfileSettings')\v5\0") -eq 'native own') 'asked for again while Classic has older settings: Native keeps its own SettingsProfileSettings and backs up aside'
    [IO.Directory]::Delete("$($c.Real)\$user\$(& $of 'SettingsProfileSettings')", $true)
    $r = Copy-Case $c -Again
    Test-That ($r.State -eq 'copied' -and $r.Same -and (& $is "$($c.To)\$(& $of 'SettingsProfileSettings')\v5\0") -eq 'native own') 'asked for again with no Classic game settings: Native keeps its own SettingsProfileSettings'
    # Full drive while keeping Native's own settings: nothing written, nothing lost.
    $natSnap = Get-TreeText $c.Title
    $r = Copy-Case $c -Again -FreeMB 100
    Test-That ($r.State -eq 'failed' -and $r.Same -and $r.Rest -eq 0 -and (Get-TreeText $c.Title) -ceq $natSnap) "full drive on re-copy with Native settings: nothing lost ($($r.Why))"
    # Running game of either engine while keeping Native's own settings: refused, nothing written.
    $rClRun = Copy-Case $c -Again -Runs $true
    Put "$($c.Title)\playing" ''
    $playHold = New-Object IO.FileStream("$($c.Title)\playing", [IO.FileMode]::Open, [IO.FileAccess]::Write, [IO.FileShare]::None)
    try { $rNatRun = Copy-Case $c -Again } finally { $playHold.Dispose(); [IO.File]::Delete("$($c.Title)\playing") }
    Test-That ($rClRun.State -eq 'busy' -and $rNatRun.State -eq 'busy' -and $rClRun.Same -and $rNatRun.Same -and (Get-TreeText $c.Title) -ceq $natSnap) "running Classic or Native stops re-copy and leaves Native settings untouched ($($rClRun.State)/$($rNatRun.State))"
    # Read-only file attributes on Native's own settings still copy cleanly; read-only destination fails cleanly without loss.
    $roSetFile = "$($c.To)\$(& $of 'SettingsProfileSettings')\v5\0"
    try {
        [IO.File]::SetAttributes($roSetFile, [IO.FileAttributes]::ReadOnly)
        $rRoOk = Copy-Case $c -Again
        Test-That ($rRoOk.State -eq 'copied' -and $rRoOk.Same -and (& $is $roSetFile) -eq 'native own') "read-only file in Native SettingsProfileSettings is preserved ($($rRoOk.State) $($rRoOk.Why))"
    } finally {
        if ([IO.File]::Exists($roSetFile)) { [IO.File]::SetAttributes($roSetFile, [IO.FileAttributes]::Normal) }
        if ($rRoOk -and $rRoOk.Aside -and [IO.File]::Exists("$($rRoOk.Aside)\$user\$(& $of 'SettingsProfileSettings')\v5\0")) { [IO.File]::SetAttributes("$($rRoOk.Aside)\$user\$(& $of 'SettingsProfileSettings')\v5\0", [IO.FileAttributes]::Normal) }
    }
    $roSnap = Get-TreeText $c.Title
    $roAclWas = Get-Acl -LiteralPath $c.Place.Data
    $roDeny = New-Object Security.AccessControl.FileSystemAccessRule(([Security.Principal.WindowsIdentity]::GetCurrent().Name), 'WriteData,CreateFiles,CreateDirectories,AppendData', 'ContainerInherit,ObjectInherit', 'None', 'Deny')
    try {
        $roAcl = Get-Acl -LiteralPath $c.Place.Data; $roAcl.AddAccessRule($roDeny); Set-Acl -LiteralPath $c.Place.Data -AclObject $roAcl
        $rRoDst = Copy-Case $c -Again
        Test-That ($rRoDst.State -eq 'failed' -and $rRoDst.Same -and (Get-TreeText $c.Title) -ceq $roSnap) "read-only destination folder fails cleanly without losing saves or settings ($($rRoDst.State) $($rRoDst.Why))"
    } finally {
        try { Set-Acl -LiteralPath $c.Place.Data -AclObject $roAclWas } catch { }
    }
    # Damaged Native settings fall back to Classic's valid settings rather than leaving Native broken.
    Put-Save "$($c.Real)\$user\$(& $of 'SettingsProfileSettings')\v2" 'SettingsProfileSettings' @('classic fallback')
    [IO.File]::Delete("$($c.To)\$(& $of 'SettingsProfileSettings')\v5\0")
    if ([IO.Directory]::Exists("$($c.To)\$(& $of 'SettingsProfileSettings')\v2")) { [IO.Directory]::Delete("$($c.To)\$(& $of 'SettingsProfileSettings')\v2", $true) }
    $r = Copy-Case $c -Again
    Test-That ($r.State -eq 'copied' -and (& $is "$($c.To)\$(& $of 'SettingsProfileSettings')\v2\0") -eq 'classic fallback') 'damaged Native SettingsProfileSettings falls back to Classic''s valid one'
    # Unicode path ("other letters") and symlink refusal for Native's own settings.
    $uniTag = "$([char]0x00DC)bung-$([char]0x0418)$([char]0x0433)$([char]0x0440)$([char]0x044B)-$([char]0x5B58)$([char]0x6863)"
    $cu = New-Case "uni-$uniTag"
    Put-Save "$($cu.Real)\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('uni classic')
    Put-Save "$($cu.To)\$(& $of 'SARC0001')\v1" 'SARC0001' @('uni native old')
    Put-Save "$($cu.To)\$(& $of 'SettingsProfileSettings')\v3" 'SettingsProfileSettings' @('uni native settings')
    $ru = Copy-Case $cu -Again
    Test-That ($ru.State -eq 'copied' -and $ru.Same -and $ru.Aside -and (& $is "$($cu.To)\$(& $of 'SARC0001')\v1\0") -eq 'uni classic' -and (& $is "$($cu.To)\$(& $of 'SettingsProfileSettings')\v3\0") -eq 'uni native settings' -and (& $is "$($ru.Aside)\$user\$(& $of 'SARC0001')\v1\0") -eq 'uni native old') "Unicode path keeps Native SettingsProfileSettings and backs up old saves ($($ru.State) $($ru.Why))"
    $linkTarget = "$($cu.Dir)\link-set"; Put-Save "$linkTarget\v9" 'SettingsProfileSettings' @('via link')
    [IO.Directory]::Delete("$($cu.To)\$(& $of 'SettingsProfileSettings')", $true)
    & $env:ComSpec /c "mklink /J `"$($cu.To)\$(& $of 'SettingsProfileSettings')`" `"$linkTarget`"" | Out-Null
    try {
        $jJobs = Get-NativeSettingsJobs $cu.Place
        Test-That ($jJobs.Slots.Count -eq 0) 'symlink/junction SettingsProfileSettings in Native is never followed'
    } finally { try { [IO.Directory]::Delete("$($cu.To)\$(& $of 'SettingsProfileSettings')") } catch { } }
    [IO.Directory]::Delete("$($c.Real)\saves", $true)
    $r = Copy-Case $c -Again
    Test-That ($r.State -eq 'none' -and -not $r.Aside -and (& $is "$($c.To)\$(& $of 'SARC0001')\v12\0") -eq 'new twelve') 'asked for again with nothing in Classic: Native keeps what it has'

    # Whose game settings Native goes on with: its own where they were changed there, Classic's else. What holds nothing wins over nothing.
    $set = 'SettingsProfileSettings'; $sd = & $of $set; $said = @()
    foreach ($k in @('nothing', @('')), @('noughts', @("`0`0`0`0")), @('no parts', @())) {
        $c = New-Case "set $($k[0])"; Put-Save "$($c.Real)\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('game'); Put-Save "$($c.Real)\$user\$sd\v2" $set @('good')
        Put-Save "$($c.To)\$(& $of 'SARC0001')\v1" 'SARC0001' @('native game'); Put-Save "$($c.To)\$sd\v9" $set $k[1]
        $r = Copy-Case $c -Again; $said += "$($r.State)/$(& $is "$($c.To)\$sd\v2\0")/$([IO.Directory]::Exists("$($c.To)\$sd\v9"))/$($r.SettingsKept)/$([IO.Directory]::Exists("$($r.Aside)\$user\$sd\v9"))"
    }
    Test-That (@($said | Where-Object { $_ -ceq 'copied/good/False/False/True' }).Count -eq 3) "settings of Native's with nothing in them do not win over Classic's good ones ($($said -join ' '))"
    $c = New-Case 'set seeded'; Put-Save "$($c.Real)\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('game'); Put-Save "$($c.Real)\$user\$sd\v2" $set @('first')
    [void](Copy-Case $c); Put-Save "$($c.Real)\$user\$sd\v5" $set @('changed in Classic'); $r1 = Copy-Case $c -Again; $a1 = & $is "$($c.To)\$sd\v5\0"
    Put-Save "$($c.To)\$sd\v6" $set @('changed in Native'); $r2 = Copy-Case $c -Again; $a2 = & $is "$($c.To)\$sd\v6\0"; $r3 = Copy-Case $c -Again; $a3 = & $is "$($c.To)\$sd\v6\0"
    Test-That ($a1 -ceq 'changed in Classic' -and -not $r1.SettingsKept -and $a2 -ceq 'changed in Native' -and $r2.SettingsKept -and $a3 -ceq 'changed in Native' -and $r3.SettingsKept -and (& $is "$($c.Title)\seeded-from.txt") -match '(?m)^own=saves\\') "settings Native never changed follow Classic's; once changed there they stay at every copy, and that is said ($a1 | $a2 | $a3)"
    $c = New-Case 'set first'; Put-Save "$($c.Real)\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('game'); Put-Save "$($c.Real)\$user\$sd\v2" $set @('of Classic'); Put-Save "$($c.To)\$sd\v1" $set @('of a start without a game')
    $r = Copy-Case $c; $c2 = New-Case 'set alone'; Put-Save "$($c2.Real)\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('game'); Put-Save "$($c2.To)\$sd\v1" $set @('the only ones'); $r2 = Copy-Case $c2
    Test-That ($r.State -eq 'copied' -and (& $is "$($c.To)\$sd\v2\0") -ceq 'of Classic' -and -not [IO.Directory]::Exists("$($c.To)\$sd\v1") -and (& $is "$($r.Aside)\$user\$sd\v1\0") -ceq 'of a start without a game' -and $r2.State -eq 'copied' -and (& $is "$($c2.To)\$sd\v1\0") -ceq 'the only ones' -and -not $r2.SettingsKept) 'the first copy brings Classic''s settings along where Native has no game yet, and leaves Native''s where Classic has none'
    # Nothing that looks left behind is cleared away while somebody holds Classic's saves: an importer may be reading from it.
    $c = New-Case 'reads'; Put-Save "$($c.Real)\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('one'); Put "$($c.Data)\.saves-in-use"; $src = "$($c.Place.Data)\.seed-native-aaaa"; Put "$src\back\saves\x"; Put "$src\.owner"
    $f = [IO.File]::Open("$($c.Data)\.saves-in-use", 'Open', 'Read', 'ReadWrite, Delete'); $f.Lock(0, [long]::MaxValue)
    try { $r1 = Copy-ClassicSaves $c.Place $c.Game -Running { $false }; $t1 = [IO.File]::Exists("$src\back\saves\x") } finally { $f.Dispose() }
    $r2 = Copy-ClassicSaves $c.Place $c.Game -Running { $false }; $t2 = [IO.Directory]::Exists($src); Put "$src\back\saves\x"; $r3 = Copy-ClassicSaves $c.Place $c.Game -Running { $true }; $t3 = [IO.File]::Exists("$src\back\saves\x")
    Put "$src\.owner"; $r4 = Copy-ClassicSaves $c.Place $c.Game -Running { $false }; $t4 = [IO.Directory]::Exists($src); $r5 = Copy-ClassicSaves $c.Place $c.Game -Running { $true }
    Test-That ($r1.State -eq 'busy' -and $t1 -and $r2.State -eq 'copied' -and -not $t2 -and $r3.State -eq 'busy' -and $t3 -and $r4.State -eq 'kept' -and -not $t4 -and $r5.State -eq 'kept') "it is cleared away only with the lock held, and until then Native waits; with nothing left behind it does not ($($r1.State) $t1 $($r2.State) $t2 $($r3.State) $t3 $($r4.State) $t4 $($r5.State))"
    # So is a half copy of Classic's saves; but nothing behind a link, and nothing is written through one into Classic's folder.
    $c = New-Case 'half'; Put-Save "$($c.Real)\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('one'); $b = "$($c.Place.Data)\classic-before"; Put "$b\20261201-000000.half\x"; Put "$b\20261202-000000\x"
    Repair-NativeCopy $c.Place; $t1 = "$([IO.Directory]::Exists("$b\20261201-000000.half")) $([IO.Directory]::Exists("$b\20261202-000000"))"
    [IO.Directory]::Delete($b, $true); Put "$($c.Data)\y.half\x"; & cmd.exe /c mklink /J "`"$b`"" "`"$($c.Data)`"" | Out-Null
    try { try { Repair-NativeCopy $c.Place } catch { }; $t2 = [IO.File]::Exists("$($c.Data)\y.half\x"); $t3 = try { Assert-NativeWrite "$b\z" $c.Place; 'let through' } catch { 'refused' } } finally { [IO.Directory]::Delete($b) }
    Test-That ($t1 -ceq 'False True' -and $t2 -and $t3 -ceq 'refused') "a half copy from before goes, and nothing goes or comes through a link ($t1 $t2 $t3)"
    # An import of Classic's that was cut off, and older saves in 00000000: those are not taken for Classic's.
    $c = New-Case 'cut import'; Put-Save "$($c.Data)\00000000\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('ancient'); Put-Save "$($c.Real)\.import-apply-1-0\previous\$user\$(& $of 'SARC0001')\v9" 'SARC0001' @('new')
    $r = Copy-Case $c; Test-That ($r.State -eq 'failed' -and $r.Same -and $r.Why -match 'import-apply' -and -not [IO.Directory]::Exists($c.Title)) "saves of long ago do not stand in for those of an import that was cut off ($($r.State) $($r.Why))"

    # A first copy without a save in it does not keep a later one out.
    $c = New-Case 'later'
    Put "$($c.Real)\achievements.txt" "1`t5"; Put-Save "$($c.Real)\$user\$(& $of 'SettingsProfileSettings')\v1" 'SettingsProfileSettings' @('s')
    $r1 = Copy-Case $c; $r2 = Copy-Case $c
    Put-Save "$($c.Real)\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('made later')
    $r3 = Copy-Case $c
    Test-That ("$($r1.State)/$($r1.Saves) $($r2.State)/$($r2.Saves) $($r3.State)/$($r3.Saves)" -ceq 'copied/0 none/0 copied/1' -and -not $r2.Aside -and (& $is "$($c.To)\$(& $of 'SARC0001')\v1\0") -eq 'made later') "a save made in Classic after an empty copy is still found ($($r1.State) $($r2.State) $($r3.State) $($r3.Why))"

    # Damaged newest versions: another name in it, letters that are none, a wrong count, a cut manifest.
    $c = New-Case 'damaged'
    $s = 0
    foreach ($how in 'name', 'letters', 'count', 'cut', 'gone') {
        $s++; $n = "SARC100$s"; $d = "$($c.Real)\$user\$(& $of $n)"
        Put-Save "$d\v7" $n @("good $how")
        Put-Save "$d\v8" $(if ($how -eq 'name') { 'SARC9999' } else { $n }) @('bad') $(if ($how -eq 'count') { 2 } else { -1 })
        $m = [IO.File]::ReadAllBytes("$d\v8\manifest")
        if ($how -eq 'letters') { $m[$m.Length - 1] = 0xC3; [IO.File]::WriteAllBytes("$d\v8\manifest", $m) }
        if ($how -eq 'cut') { [IO.File]::WriteAllBytes("$d\v8\manifest", $m[0..($m.Length - 3)]) }
        if ($how -eq 'gone') { [IO.File]::Delete("$d\v8\manifest") }
    }
    $r = Copy-Case $c
    $good = @('name', 'letters', 'count', 'cut', 'gone' | Where-Object { $s = [Array]::IndexOf(@('name', 'letters', 'count', 'cut', 'gone'), $_) + 1; (& $is "$($c.To)\$(& $of "SARC100$s")\v7\0") -ceq "good $_" })
    Test-That ($r.State -eq 'copied' -and $r.Saves -eq 5 -and $r.Left -eq 0 -and $good.Count -eq 5 -and $r.Same) "a damaged newest version never takes the place of the good one before it ($($good -join ', ') $($r.Why))"
    # One that is only held just now is no damaged one.
    $held = New-Object IO.FileStream("$($c.Real)\$user\$(& $of 'SARC1001')\v7\0", [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::None)
    $c2 = $c.Place.Clone(); $c2.Data = "$($c.Dir)\native2"; $c2.Title = "$($c2.Data)\7952987A"
    $r = Copy-ClassicSaves $c2 $c.Game -Running { $false }
    $held.Dispose()
    Test-That ($r.State -eq 'failed' -and $r.Why -and -not [IO.Directory]::Exists($c2.Title)) "a file that cannot be read stops the copy, and no older save is taken in its place ($($r.Why))"

    # The form of the first versions.
    $c = New-Case 'oldform'
    Put "$($c.Real)\$user\SARC0001\part%2Eb" 'second'; Put "$($c.Real)\$user\SARC0001\Part" 'first'; Put "$($c.Real)\$user\SARC0001\.display" 'My save'; Put "$($c.Real)\$user\SARC0001\desktop.ini" 'x'
    Put "$($c.Real)\$user\SARC0002\part" 'old form'; Put-Save "$($c.Real)\$user\$(& $of 'SARC0002')\v1" 'SARC0002' @('new form')
    Put-Save "$($c.Real)\$user\backup" 'SARC0002' @('a copy of the player')
    Put "$($c.Real)\$user\mycopies\SARC0003\part" 'kept by hand'
    $r = Copy-Case $c
    $d = "$($c.To)\$(& $of 'SARC0001')\v1"
    $names = if ([IO.File]::Exists("$d\manifest")) { (Read-SaveManifest ([IO.File]::ReadAllBytes("$d\manifest"))) -join '|' } else { '-' }
    Test-That ($r.State -eq 'copied' -and $r.Saves -eq 2 -and $names -ceq 'SARC0001|My save|Part|part.b' -and (& $is "$d\0") -eq 'first' -and (& $is "$d\1") -eq 'second' -and $r.Same) "saves of the oldest form come along in today's ($names $($r.State) $($r.Saves) $($r.Why))"
    Test-That ((& $is "$($c.To)\$(& $of 'SARC0002')\v1\0") -eq 'new form' -and @([IO.Directory]::GetDirectories($c.To)).Count -eq 2) 'where both forms are there today''s counts, and copies a player keeps there are none'

    # The folder of players whose game names no number.
    $zero = 'saves\0009000000000001\00000000-0000-0000-0000-000000000000'
    $c = New-Case 'zero'
    Put-Save "$($c.Data)\00000000\$zero\$(& $of 'SARC0001')\v2" 'SARC0001' @('of old'); Put "$($c.Data)\00000000\achievements.txt" "3`t7"; Put "$($c.Data)\00000000\storage\GA1" 'old photo'
    $r = Copy-Case $c
    Test-That ($r.State -eq 'copied' -and $r.Saves -eq 1 -and (& $is "$($c.To)\$(& $of 'SARC0001')\v2\0") -eq 'of old' -and (& $is "$($c.Title)\achievements.txt") -eq "3`t7" -and (& $is "$($c.Title)\storage\GA1") -eq 'old photo' -and $r.Same) "saves in 00000000 come along where Native looks for them ($($r.State) $($r.Why))"
    $c = New-Case 'zeroboth'
    Put-Save "$($c.Data)\00000000\$zero\$(& $of 'SARC0001')\v2" 'SARC0001' @('of old'); Put-Save "$($c.Real)\$user\$(& $of 'SARC0001')\v2" 'SARC0001' @('of today')
    $said = foreach ($how in 'none', 'unnamed', 'named', 'other', 'recovered', 'nogame') {
        $x = $c.Clone(); $x.Place = $c.Place.Clone(); $x.Place.Data = "$($c.Dir)\native-$how"; $x.Place.Title = "$($x.Place.Data)\7952987A"
        if ($how -eq 'unnamed') { Put "$($c.Game)\MicrosoftGame.config" '<Game><Identity Name="x"/></Game>' }
        if ($how -eq 'named') { Put "$($c.Game)\MicrosoftGame.config" '<Game><TitleId>0x7952987A</TitleId></Game>' }
        if ($how -eq 'other') { Put "$($c.Game)\MicrosoftGame.config" '<Game><TitleId>11112222</TitleId></Game>' }
        if ($how -eq 'recovered') { [void][IO.Directory]::CreateDirectory("$($c.Real)\save-backups\zero-id-recovery-20261201") }
        if ($how -eq 'nogame') { [IO.Directory]::Delete("$($c.Real)\save-backups", $true); $x.Game = '' }
        $r = Copy-Case $x; "$($r.State):$(& $is "$($x.Place.Title)\$user\$(& $of 'SARC0001')\v2\0")"
    }
    Test-That (($said -join ' ') -ceq 'copied:of old copied:of old copied:of today failed:- copied:of today failed:-') "saves in both folders: the one Classic plays, and none where that cannot be told ($($said -join ' '))"

    # Playthroughs.
    $p2 = 'p20261226-133712'
    $c = New-Case 'plays'
    Put-Save "$($c.Real)\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('first story'); Put-Save "$($c.Real)\$user\$(& $of 'SettingsProfileSettings')\v1" 'SettingsProfileSettings' @('common')
    Put-Save "$($c.Real)\playthroughs\$p2\7952987A\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('second story')
    $mark = "xiaohu playthrough chosen 1`r`nplaythrough=$p2`r`nend`r`n"
    $said = foreach ($how in 'off', 'on', 'cut', 'head', 'none', 'lost', 'first') {
        $x = $c.Clone(); $x.Place = $c.Place.Clone(); $x.Place.Data = "$($c.Dir)\native-$how"; $x.Place.Title = "$($x.Place.Data)\7952987A"; $x.Place.Playthroughs = $how -ne 'off'
        $file = "$($c.Real)\playthroughs\chosen.txt"
        switch ($how) {
            'cut' { Put $file $mark.Substring(0, $mark.Length - 5) } 'head' { Put $file $mark.Replace('chosen 1', 'chosen 2') } 'none' { [IO.File]::Delete($file) }
            'lost' { Put $file $mark.Replace($p2, 'p20200101-000000') } 'first' { Put $file $mark.Replace($p2, 'first') } default { Put $file $mark }
        }
        $r = Copy-Case $x; "$($r.State):$(& $is "$($x.Place.Title)\$user\$(& $of 'SARC0001')\v1\0"):$(& $is "$($x.Place.Title)\$user\$(& $of 'SettingsProfileSettings')\v1\0")"
    }
    Test-That (($said -join ' ') -ceq 'copied:first story:common copied:second story:common failed:-:- failed:-:- failed:-:- failed:-:- copied:first story:common') "the playthrough Classic plays, and none where that cannot be told ($($said -join ' '))"
    $c = New-Case 'newplay' @{ XIAOHU_PLAYTHROUGHS = '1' }
    Put-Save "$($c.Real)\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('first story'); [void][IO.Directory]::CreateDirectory("$($c.Real)\playthroughs\$p2\7952987A"); Put "$($c.Real)\playthroughs\chosen.txt" $mark
    $r = Copy-Case $c
    Test-That ($r.State -eq 'none' -and $r.Saves -eq 0) "a playthrough without a save yet is a new game, said as one, and no other one's saves ($($r.State) $($r.Why))"
    $c = New-Case 'cutimport'
    Put-Save "$($c.Real)\.import-apply-12\previous\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('waiting')
    $r = Copy-Case $c
    Test-That ($r.State -eq 'failed' -and $r.Why -match 'import-apply' -and $r.Same) "saves an import was cut off with are not taken for none ($($r.Why))"

    # Who plays.
    $c = New-Case 'locks'
    Put-Save "$($c.Real)\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('x')
    $said = @((Copy-Case $c -Runs $true).State)
    foreach ($f in @('.saves-in-use', 0, [long]::MaxValue), @('.game-7952987A-in-use', 1073741824, 1), @('.game-00000000-in-use', 1073741824, 1)) {
        Put "$($c.Data)\$($f[0])" '1'
        $hold = New-Object IO.FileStream("$($c.Data)\$($f[0])", [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::ReadWrite)
        $hold.Lock($f[1], $f[2])
        # (Not through Copy-Case: a locked file cannot be read for the comparison.)
        $said += (Copy-ClassicSaves $c.Place $c.Game -Running { $false }).State
        $hold.Unlock($f[1], $f[2]); $hold.Dispose()
    }
    $said += (Copy-ClassicSaves $c.Place $c.Game -Running { throw 'nobody can say' }).State
    Put "$($c.Title)\playing" ''
    $hold = New-Object IO.FileStream("$($c.Title)\playing", [IO.FileMode]::Open, [IO.FileAccess]::Write, [IO.FileShare]::None)
    $said += (Copy-Case $c).State; $said += (Copy-Case $c -Again).State
    $hold.Dispose()
    Test-That (($said -join ' ') -ceq 'busy busy busy busy busy busy busy' -and -not [IO.Directory]::Exists("$($c.Title)\saves")) "nothing is copied while either plays, or where that cannot be told ($($said -join ' '))"
    $lock = Lock-ClassicSaves $c.Place { $false }
    $other = New-Object IO.FileStream("$($c.Data)\.game-7952987A-in-use", [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::ReadWrite)
    $kept = try { $other.Lock(1073741824, 1); $other.Unlock(1073741824, 1); $false } catch { $true }
    Unlock-ClassicSaves $lock
    $free = try { $other.Lock(1073741824, 1); $other.Unlock(1073741824, 1); $true } catch { $false }
    $other.Dispose()
    Test-That ($lock.Ok -and $kept -and $free) 'while it copies no Classic can start on these saves, and afterwards one can'
    $r = Copy-Case $c
    Test-That ($r.State -eq 'copied' -and $r.Same) "a file left behind by a game that has ended holds nobody up ($($r.State) $($r.Why))"

    # What a power cut in the middle leaves.
    $c = New-Case 'cut'
    Put-Save "$($c.Real)\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('of Classic')
    Put-Save "$($c.Title).swap-20261228-120000-000\$user\$(& $of 'SARC0001')\v9" 'SARC0001' @('of Native')
    $r = Copy-Case $c
    Test-That ($r.State -eq 'kept' -and (& $is "$($c.To)\$(& $of 'SARC0001')\v9\0") -eq 'of Native') "cut between the two steps: Native's saves are back in their place ($($r.State) $($r.Why))"
    [IO.Directory]::Move($c.Title, "$($c.Title).swap-20261228-130000-000"); Put "$($c.Title)\crashes.log" 'made by a start in between'
    $r = Copy-Case $c
    Test-That ($r.State -eq 'kept' -and (& $is "$($c.To)\$(& $of 'SARC0001')\v9\0") -eq 'of Native') 'also where a start in between has made an empty folder'
    Put "$($c.Title)\seeded-from.txt" 'saves=1'; Put-Save "$($c.Title).swap-20261228-140000-000\$user\$(& $of 'SARC0001')\v5" 'SARC0001' @('older')
    $r = Copy-Case $c
    $asides = @([IO.Directory]::GetDirectories($c.Place.Data, '7952987A.before-*') | Where-Object { (& $is "$_\$user\$(& $of 'SARC0001')\v5\0") -eq 'older' })
    Test-That ($r.State -eq 'kept' -and $asides.Count -eq 1 -and (& $is "$($c.To)\$(& $of 'SARC0001')\v9\0") -eq 'of Native') 'cut after both: the new one stays, the old one lies aside'
    $c = New-Case 'half'
    Put-Save "$($c.Real)\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('x')
    foreach ($n in $PID, 'aaaa', 'bbbb', 'cccc') { Put "$($c.Place.Data)\.seed-native-$n\7952987A\part" 'half' }
    Put "$($c.Place.Data)\.seed-native-aaaa\.owner"; Put "$($c.Place.Data)\.seed-native-bbbb\.owner"
    [IO.Directory]::SetLastWriteTime("$($c.Place.Data)\.seed-native-$PID", (Get-Date).AddHours(-1))
    $hold = New-Object IO.FileStream("$($c.Place.Data)\.seed-native-bbbb\.owner", [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
    $r = Copy-Case $c
    $rest = @([IO.Directory]::GetDirectories($c.Place.Data, '.seed*') | ForEach-Object { [IO.Path]::GetFileName($_) } | Sort-Object) -join ' '
    $hold.Dispose()
    Test-That ($r.State -eq 'copied' -and $rest -ceq '.seed-native-bbbb .seed-native-cccc') "half made copies are cleared away, but not one somebody works on, or that is minutes old ($rest $($r.Why))"
    [void](Copy-Case $c)
    $hold = New-Object IO.FileStream("$($c.To)\$(& $of 'SARC0001')\v1\0", [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
    $r = Copy-Case $c -Again
    $hold.Dispose()
    Test-That ($r.State -eq 'failed' -and (& $is "$($c.To)\$(& $of 'SARC0001')\v1\0") -eq 'x' -and @([IO.Directory]::GetDirectories($c.Place.Data, '*.swap-*')).Count -eq 0) "a folder that cannot be moved stays where it is ($($r.Why))"

    # Links, and folders a sync program looks after.
    $c = New-Case 'links'
    Put-Save "$($c.Dir)\far\$(& $of 'SARC0001')\v1" 'SARC0001' @('by a link'); [void][IO.Directory]::CreateDirectory("$($c.Real)\$user"); Put "$($c.Real)\storage\GA1" 'p'; Put "$($c.Dir)\far\more\x" 'x'
    & $env:ComSpec /c "mklink /J `"$($c.Real)\$user\$(& $of 'SARC0001')`" `"$($c.Dir)\far\$(& $of 'SARC0001')`" & mklink /J `"$($c.Real)\storage\elsewhere`" `"$($c.Dir)\far\more`"" | Out-Null
    $r = Copy-ClassicSaves $c.Place $c.Game -Running { $false }
    Test-That ($r.State -eq 'copied' -and $r.Saves -eq 1 -and (& $is "$($c.To)\$(& $of 'SARC0001')\v1\0") -eq 'by a link' -and -not (Test-LinkFolder "$($c.To)\$(& $of 'SARC0001')") -and $r.StorageLeft -eq 1) "a save Classic has by a link is copied, a link among the photos is counted ($($r.State) $($r.StorageLeft) $($r.Why))"
    [void][IO.Directory]::CreateDirectory("$($c.Dir)\other")
    & $env:ComSpec /c "mklink /J `"$($c.Dir)\toclassic`" `"$($c.Data)`" & mklink /J `"$($c.Dir)\toother`" `"$($c.Dir)\other`" & mklink /J `"$($c.Dir)\toall`" `"$($c.Dir)`"" | Out-Null
    $base = @{ XIAOHU_HOME = "$($c.Dir)\home"; XIAOHU_DATA_DIR = $c.Data; XIAOHU_NATIVE_CACHE_DIR = "$($c.Dir)\cache" }
    $said = foreach ($d in "$($c.Dir)\toclassic", "$($c.Dir)\toclassic\7952987A\in", "$($c.Dir)\toall\classic", "$($c.Dir)\toother") { $m = $base.Clone(); $m.XIAOHU_NATIVE_DATA_DIR = $d; [bool](Get-NativePlace $m $repo).Trouble }
    Test-That (($said -join ' ') -ceq 'True True True False') "a link into Classic's folder is seen through, one to another drive is fine ($($said -join ' '))"
    foreach ($d in 'toclassic', 'toother', 'toall', "classic\7952987A\storage\elsewhere", "classic\7952987A\$user\$(& $of 'SARC0001')") { [IO.Directory]::Delete("$($c.Dir)\$d") }
    # A file or a dead link where Native needs a folder: seen before the preparing, said in plain words, and only ever renamed.
    $c = New-Case 'block'; $p = $c.Place; $far = "$($c.Dir)\drive\saves"
    $see = { $b = Get-NativeFolderBlock $p; if ($b) { "$($b.Kind):$($b.Path.Replace("$($c.Dir)\", '')):$($b.MayRename)" } else { '-' } }
    $link = { param($at, $to) & $env:ComSpec /c "mklink /J `"$at`" `"$to`"" | Out-Null }
    $got = @(& $see)                                                                                             # nothing there yet
    [void][IO.Directory]::CreateDirectory($p.Title); [void][IO.Directory]::CreateDirectory($p.Logs); [void][IO.Directory]::CreateDirectory($p.Cache); $got += & $see   # plain folders
    [IO.Directory]::Delete($p.Cache); Put $p.Cache 'abc'; $got += & $see; [IO.File]::Delete($p.Cache)
    [IO.Directory]::Delete($p.Logs); Put $p.Logs; $got += & $see; [IO.File]::Delete($p.Logs)
    [IO.Directory]::Delete($p.Title); Put $p.Title ''; $got += & $see; [IO.File]::Delete($p.Title)
    [IO.Directory]::Delete($p.Data); Put $p.Data; $got += & $see; [IO.File]::Delete($p.Data)
    Test-That (($got -join ' ') -ceq '- - file:cache:True file:native\logs:True file:native\7952987A:True file:native:True') "a file in the place of any of Native's folders is seen, plain folders and none are no matter ($($got -join ' '))"
    Put "$far\kept.txt" 'mine'; & $link $p.Data $far; $got = @(& $see)                                            # a good link, to a folder that is there
    Put "$($c.Dir)\drive\saves\7952987A"; $got += & $see; [IO.File]::Delete("$($c.Dir)\drive\saves\7952987A")      # a file behind a good link
    [IO.Directory]::Move("$($c.Dir)\drive", "$($c.Dir)\drive away"); $got += & $see; $b = Get-NativeFolderBlock $p; $NativeLanguage = 'en'
    Test-That (($got -join ' ') -ceq '- file:native\7952987A:True link:native:True' -and $b.To -ieq $far -and (Get-NativeBlockWords $b 'en').Contains($far)) "a good link is fine, one whose target is gone is seen and says where it leads ($($got -join ' '); $($b.To))"
    # Renamed on its own: the link keeps its target, what lay there is untouched, and a second name is found where the first is taken.
    Put "$($p.Data)-old" 'taken'; $name = Get-NativeBlockOldName $p.Data
    $r = Rename-NativeFolderBlock $p $b $name 'en'; $t = "$($r.Ok) $name $(Get-PathKind $p.Data) $((Get-LinkTarget "$($p.Data)-old-2") -ieq $far) $([IO.File]::ReadAllText("$($p.Data)-old")) $([IO.File]::Exists("$($c.Dir)\drive away\saves\kept.txt")) $(& $see)"
    Test-That ($t -ceq 'True native-old-2 none True taken True -') "a dead link is renamed and keeps its target, nothing is deleted ($t; $($r.Why))"
    # The drive came back between the look and the yes: nothing is renamed.
    & $link $p.Data $far; $b = Get-NativeFolderBlock $p; [IO.Directory]::Move("$($c.Dir)\drive away", "$($c.Dir)\drive"); $r = Rename-NativeFolderBlock $p $b 'native-old-3' 'en'
    $t = "$($r.Ok) $($r.Why -ceq (Get-NativeBlockText 'changed' @() 'en')) $(Get-PathKind "$($p.Data)-old-3") $([IO.File]::ReadAllText("$($p.Data)\kept.txt"))"
    Test-That ($t -ceq 'False True none mine') "a link whose drive is back is left alone ($t)"
    [IO.Directory]::Delete($p.Data); [IO.Directory]::Delete("$($p.Data)-old-2")
    # A dead link in the game's own place, which Get-NativePlace refuses by itself with other words; and one above Native's folders, which is only said.
    [void][IO.Directory]::CreateDirectory($p.Data); & $link $p.Title "$($c.Dir)\gone"; $menu = @{ XIAOHU_HOME = "$($c.Dir)\home"; XIAOHU_DATA_DIR = $c.Data; XIAOHU_NATIVE_DATA_DIR = $p.Data; XIAOHU_NATIVE_CACHE_DIR = $p.Cache }
    $p = Get-NativePlace $menu $repo; $got = @("$([bool]$p.Trouble)", (& $see)); [IO.Directory]::Delete($p.Title)
    & $link "$($c.Dir)\above" "$($c.Dir)\gone"; $menu.XIAOHU_NATIVE_DATA_DIR = "$($c.Dir)\above\native"; $p = Get-NativePlace $menu $repo; $got += & $see
    $b = Get-NativeFolderBlock $p; $r = Rename-NativeFolderBlock $p $b 'above-old' 'en'; $got += "$($r.Ok) $((Get-LinkTarget "$($c.Dir)\above") -ne '')"; [IO.Directory]::Delete("$($c.Dir)\above")
    Test-That (($got -join ' ') -ceq 'True link:native\7952987A:True link:above:False False True') "a dead link in the game's place may be renamed, one above Native's folders not ($($got -join ' '))"
    # %LOCALAPPDATA%\victory itself is a link whose drive is gone: said with its target, renamed on its own, and a plain folder stands there again. Not while
    # the target answers, and not for a link above it.
    $wasLocal = $env:LOCALAPPDATA
    try {
        $env:LOCALAPPDATA = "$($c.Dir)\local"; [void][IO.Directory]::CreateDirectory($env:LOCALAPPDATA); $v = "$env:LOCALAPPDATA\victory"; $far = "$($c.Dir)\games\victory"
        Put "$far\data\7952987A\saves\s.txt" 'my save'; & $link $v $far; $p = Get-NativePlace @{} $repo; $got = @("$($p.Trouble)", (& $see))
        [IO.Directory]::Move("$($c.Dir)\games", "$($c.Dir)\games away"); $p = Get-NativePlace @{} $repo; $got += "$($p.Trouble)", (& $see); $b = Get-NativeFolderBlock $p
        $said = Get-NativeBlockWords $b 'en'; $ask = Get-NativeBlockAsk $b 'victory-old' 'en'; $got += [string]($b.Whole -and $said.Contains($far) -and $said -match 'Classic' -and $ask.Contains($far) -and $ask -notmatch '\{\d\}')
        $r = Rename-NativeFolderBlock $p $b (Get-NativeBlockOldName $v) 'en'
        $got += "$($r.Ok) $(Get-PathKind $v) $(-not (Test-LinkFolder $v)) $((Get-LinkTarget "$v-old") -ieq $far) $([IO.File]::ReadAllText("$($c.Dir)\games away\victory\data\7952987A\saves\s.txt")) $(& $see)"
        [IO.Directory]::Delete("$v-old"); [IO.Directory]::Delete($v, $true); [IO.Directory]::Delete($env:LOCALAPPDATA)
        & $link $env:LOCALAPPDATA "$($c.Dir)\gone"; $p = Get-NativePlace @{} $repo; $got += & $see; [IO.Directory]::Delete($env:LOCALAPPDATA)
    } finally { $env:LOCALAPPDATA = $wasLocal }
    Test-That (($got -join '|') -ceq '|-||link:local\victory:True|True|True dir True True my save -|link:local:False') "victory itself as a dead link: said, renamed, and a plain folder in its place ($($got -join '|'); $($r.Why))"
    $NativeLanguage = ''
    $tags = @('en', 'de', 'es', 'fr', 'it', 'pl', 'pt-BR', 'ru', 'tr', 'cs', 'zh-CN', 'zh-TW'); $keys = @($NativeBlockSaid['en'].Keys | Sort-Object)
    $bad = foreach ($l in $tags) { foreach ($k in $keys) { $w = "$(if ($NativeBlockSaid.ContainsKey($l)) { $NativeBlockSaid[$l][$k] })"; $m = @([regex]::Matches($w, '\{\d\}') | ForEach-Object Value | Sort-Object -Unique) -join ''; if (-not $w -or $m -cne (@([regex]::Matches($NativeBlockSaid['en'][$k], '\{\d\}') | ForEach-Object Value | Sort-Object -Unique) -join '') -or ($l -ne 'en' -and $w -ceq $NativeBlockSaid['en'][$k])) { "$l.$k" } } }
    Test-That ($NativeBlockSaid.Count -eq 12 -and $keys.Count -eq 15 -and -not $bad -and (Get-NativeBlockText 'btn' @('x') 'fr-FR') -ceq (Get-NativeBlockText 'btn' @('x') 'fr') -and (Get-NativeBlockText 'btn' @('x') 'nl') -ceq (Get-NativeBlockText 'btn' @('x') 'en')) "these words are there in twelve languages with the same places ($($keys.Count) each; $($bad -join ', '))"
    # Windows' own cloud folders, without any such program: the folder is made one here and taken back after.
    $c = New-Case 'cloud'
    Put-Save "$($c.Real)\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('in the cloud'); Put "$($c.Real)\storage\GA1" 'photo'
    $cloud = ''
    try {
        if (-not ('XiaohuCloudTest' -as [type])) {
            Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices; using Microsoft.Win32.SafeHandles;
public static class XiaohuCloudTest {
  [StructLayout(LayoutKind.Sequential)] struct Reg { public uint Size; public IntPtr Name; public IntPtr Version; public IntPtr Root; public uint RootLen; public IntPtr File; public uint FileLen; public Guid Provider; }
  [StructLayout(LayoutKind.Sequential)] struct Pol { public uint Size; public ushort A; public ushort B; public ushort C; public ushort D; public uint E; public uint F; public uint G; }
  [DllImport("cldapi.dll", CharSet=CharSet.Unicode)] static extern int CfRegisterSyncRoot(string path, ref Reg r, ref Pol p, uint flags);
  [DllImport("cldapi.dll", CharSet=CharSet.Unicode)] public static extern int CfUnregisterSyncRoot(string path);
  [DllImport("cldapi.dll")] static extern int CfConvertToPlaceholder(SafeFileHandle h, IntPtr id, uint len, uint flags, IntPtr usn, IntPtr ov);
  [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)] static extern SafeFileHandle CreateFileW(string n, uint a, uint s, IntPtr sec, uint d, uint f, IntPtr t);
  public static int Register(string path) {
    var r = new Reg(); r.Size = (uint)Marshal.SizeOf(typeof(Reg)); r.Name = Marshal.StringToHGlobalUni("Made up"); r.Version = Marshal.StringToHGlobalUni("1"); r.Provider = Guid.NewGuid();
    var p = new Pol(); p.Size = (uint)Marshal.SizeOf(typeof(Pol)); p.A = 2; p.C = 3;
    return CfRegisterSyncRoot(path, ref r, ref p, 0); }
  public static int Convert(string path) { using (var h = CreateFileW(path, 0xC0000000, 7, IntPtr.Zero, 3, 0x02000000, IntPtr.Zero)) { return h.IsInvalid ? Marshal.GetLastWin32Error() : CfConvertToPlaceholder(h, IntPtr.Zero, 0, 1, IntPtr.Zero, IntPtr.Zero); } }
}
'@
        }
        if ([XiaohuCloudTest]::Register($c.Dir) -eq 0) { $cloud = $c.Dir }
    } catch { }
    if (-not $cloud) { Write-Host '     (Windows made no cloud folder here: that case is left out)' }
    else {
        try {
            [void][IO.Directory]::CreateDirectory($c.Place.Data)
            foreach ($p in @([IO.Directory]::GetFileSystemEntries($c.Dir, '*', 'AllDirectories') | Sort-Object Length -Descending)) { [void][XiaohuCloudTest]::Convert($p) }
            $marked = ([IO.File]::GetAttributes("$($c.Real)\$user\$(& $of 'SARC0001')\v1\0") -band [IO.FileAttributes]::ReparsePoint) -and ([IO.File]::GetAttributes("$($c.Real)\$user") -band [IO.FileAttributes]::ReparsePoint)
            $again = Get-NativePlace @{ XIAOHU_HOME = "$($c.Dir)\home"; XIAOHU_DATA_DIR = $c.Data; XIAOHU_NATIVE_DATA_DIR = $c.Place.Data; XIAOHU_NATIVE_CACHE_DIR = "$($c.Dir)\cache" } $repo
            $r = Copy-Case $c
            Test-That ($marked -and -not $again.Trouble -and $r.State -eq 'copied' -and $r.Saves -eq 1 -and $r.StorageLeft -eq 0 -and (& $is "$($c.To)\$(& $of 'SARC0001')\v1\0") -eq 'in the cloud' -and (& $is "$($c.Title)\storage\GA1") -eq 'photo') "folders a sync program looks after are read, and Native may lie in one ($([bool]$marked) $($again.Trouble) $($r.State) $($r.Saves) $($r.Why))"
            Put-Save "$($c.To)\$(& $of 'SettingsProfileSettings')\v4" 'SettingsProfileSettings' @('cloud native settings')
            Put-Save "$($c.Real)\$user\$(& $of 'SARC0001')\v2" 'SARC0001' @('in the cloud v2')
            foreach ($p in @([IO.Directory]::GetFileSystemEntries($c.Dir, '*', 'AllDirectories') | Sort-Object Length -Descending)) { [void][XiaohuCloudTest]::Convert($p) }
            $r2 = Copy-Case $c -Again
            Test-That ($r2.State -eq 'copied' -and $r2.Same -and $r2.Aside -and (& $is "$($c.To)\$(& $of 'SARC0001')\v2\0") -eq 'in the cloud v2' -and (& $is "$($c.To)\$(& $of 'SettingsProfileSettings')\v4\0") -eq 'cloud native settings') "cloud-synchronised folder keeps Native SettingsProfileSettings across re-copy ($($r2.State) $($r2.Why))"
        } finally { [void][XiaohuCloudTest]::CfUnregisterSyncRoot($cloud) }
    }
    # For the tests below: Classic's folder of the usual home.
    $classic = "$appHome\data\7952987A"
    Put-Save "$classic\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('usual')
    [void](Copy-ClassicSaves $place '' -Running { $false })

    # ---- The settings it is told of ----
    Test-That ((Read-NativeTable $repo).Count -eq 0 -and -not (Get-NativeRowNote @{} 'anything' 'on').Why) 'without the table nothing is said of any row'
    Put "$repo\scripts\classic-settings.txt" ("# row | how | names | places | values | unset`nupscaler | part | a | set upscaler | off,0;dlss,1;fsr,2;xess,3=- |`nresolution | same | a | set resolution | 3840x2160,4k;1920x1080 |`nframe_rate | mapped | a | set frame_rate | uncapped,off=unlimited;10..999 |`n" +
        "weather | mapped | a | set weather + var X | game,off;story=game + game=0;story=1 |`nbind_a | part | a | pad bind_a | none;pad:*;key:*=- |`nhdr | same | a | set hdr | @switch |`nview_menu | always | a | | |`nconsole_pace | classic | a | | |`nradeon_fast | needless | a | | |`nlauncher_mode | launcher | a | | |`n")
    $table = Read-NativeTable $repo
    $n = { param($row, $v) $r = Get-NativeRowNote $table $row $v '' 'en'; "$(if ($r.Dim) { 'dim' })$(if ($r.Why) { '!' })" }
    $said = @(foreach ($c in @('upscaler', 'fsr'), @('upscaler', 'xess'), @('upscaler', 'default'), @('resolution', '4K'), @('resolution', '3840x1080'), @('frame_rate', '90'), @('frame_rate', '5'), @('frame_rate', 'uncapped'), @('weather', 'story'), @('bind_a', 'pad:b'), @('bind_a', 'key:space'), @('hdr', 'on'),
            @('view_menu', 'on'), @('console_pace', 'on'), @('radeon_fast', 'on'), @('launcher_mode', '3'), @('unheard_of', 'on')) { "[$(& $n $c[0] $c[1])]" }) -join ''
    Test-That ($table.Count -eq 10 -and $said -ceq '[][!][][][!][][!][][][][!][][dim!][dim!][dim!][][dim!]') "each row has its note: a missing choice is named, a missing row is dimmed ($said)"
    Test-That ((Get-NativeRowNote $table 'upscaler' 'xess' 'XeSS' 'en').Why -match 'XeSS' -and (Get-NativeRowNote $table 'view_menu' 'on' '' 'en').Why -ceq $NativeEnglish.row_always) 'the choice stands in the note by its name'
    $real = Join-Path $tree 'native\shared\classic-settings.txt'
    if ([IO.File]::Exists($real)) {
        $every = Read-NativeTable $tree
        Test-That ($every.Count -gt 200 -and @($every.Values | Where-Object { $_.How -notin 'same', 'mapped', 'part', 'always', 'classic', 'needless', 'launcher' }).Count -eq 0 -and -not (Test-NativeWord $every.upscaler.Values 'xess') -and (Test-NativeWord $every.upscaler_mode.Values 'ultra quality')) "the table of this tree can be read ($($every.Count) rows)"
    }
    Test-That ((Get-NativePlayLine '3' 'medium') -ceq 'console=series-s;resolution=1920x1080;upscaler_mode=balanced;frame_generation=2x' -and (Get-NativePlayLine '6' 'high') -ceq 'console=series-x;resolution=2560x1440;upscaler_mode=0.75;frame_generation=2x;frame_rate=uncapped' -and (Get-NativePlayLine '16') -ceq 'console=series-s;resolution=1920x1080;upscaler_mode=balanced;frame_generation=off;ray_tracing=off;launcher_ram16_profile=1') 'the mode of the Play page in Classic''s own words'

    # ---- Its program: a stand-in ----
    $code = 'using System;using System.IO;using System.Threading;class P{static int Main(string[] a){var e=(Func<string,string>)(n=>Environment.GetEnvironmentVariable(n)??"");string how=e("XIAOHU_NATIVE_TEST");Console.OutputEncoding=new System.Text.UTF8Encoding(false);' +
        'if(a[0]=="config"){if(how=="hangs")Thread.Sleep(60000);Console.WriteLine("language    : en (English)");Console.WriteLine("cache_dir   : "+e("XIAOHU_NATIVE_CACHE_DIR"));Console.WriteLine("data_dir    : "+(how=="other"?"C:\\elsewhere":e("XIAOHU_NATIVE_DATA_DIR")));return 0;}' +
        'if(a[0]=="setup"){var all="";foreach(System.Collections.DictionaryEntry d in Environment.GetEnvironmentVariables())all+=d.Key+"="+d.Value+"\n";File.WriteAllText(Path.Combine(AppDomain.CurrentDomain.BaseDirectory,"saw.txt"),string.Join("|",a)+"\n"+all);' +
        'if(how=="old"){Console.Error.WriteLine("error: unrecognized subcommand \u0027setup\u0027");return 2;}Console.WriteLine("step 1 2 shaders.programs 0 0");Console.WriteLine("step 1 2 shaders.programs 50 200");if(how=="slow")Thread.Sleep(60000);' +
        'if(how=="chatty"){Console.WriteLine("step 2 2 preload.step.build 1 10");var stop=Path.Combine(AppDomain.CurrentDomain.BaseDirectory,"native","preparing.stop");for(int i=0;i<200&&!File.Exists(stop);i++)Thread.Sleep(50);' +
        'for(int i=0;i<2000;i++)Console.WriteLine("left out: a pipeline of no use, number "+i);File.WriteAllText(Path.Combine(AppDomain.CurrentDomain.BaseDirectory,"cleared.txt"),"");return 0;}' +
        'if(how=="fails"){Console.WriteLine("failed: the disk is full");return 1;}Console.WriteLine("step 2 2 preload.step.build 9 10 3 4");Console.WriteLine("steps done");return 0;}' +
        'Console.WriteLine("failed: this card has no mesh shaders (its log: C:\\a b\\n.log)");return 1;}}'
    [IO.File]::Delete($exe)
    # (PowerShell 7 makes no programs; Windows' own does.)
    $src = Join-Path $root 'standin.cs'; Put $src $code
    $old = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    & "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -Command "Add-Type -TypeDefinition ([IO.File]::ReadAllText('$src')) -OutputAssembly '$exe' -OutputType ConsoleApplication" 2>&1 | Out-Host
    $ErrorActionPreference = $old
    if (-not [IO.File]::Exists($exe)) { Test-That $false 'the stand-in program could be made' }
    else {
        $env:XIAOHU_FLIP_COVER = '0'; $env:VICTORY_DLSS = '1'; $env:GTA6_RENDER_SCALE = '0.75'; $env:XIAOHU_DATA_DIR = "$appHome\data"
        $menuOf = { param($how) @{ XIAOHU_NATIVE_TEST = $how; XIAOHU_WEAK_CPU = '1' } }
        $start = { param($what, $how) New-NativeStart $exe (Get-NativeArguments $what 'D:\My Game\game_scarlett_master.exe') $place 'D:\My Game' @{ XIAOHU_NATIVE_CLASSIC_PLAY = 'console=series-s' } $repo (& $menuOf $how) }
        Test-That ((Get-NativeAnswerTrouble (& $start 'config' '') $place) -eq '') 'it names our folders: it may start'
        Test-That ((Get-NativeAnswerTrouble (& $start 'config' 'other') $place)) 'it names other folders for its saves: it is not started'
        $clock = [Diagnostics.Stopwatch]::StartNew()
        Test-That ((Get-NativeAnswerTrouble (& $start 'config' 'hangs') $place 2) -and $clock.Elapsed.TotalSeconds -lt 15) 'it does not answer: it is ended and not started'
        # The setup, read as the window reads it.
        $setup = {
            param($how, [bool]$Stop)
            $p = [Diagnostics.Process]::Start((& $start 'setup' $how)); $reads = Start-ProcessLineReads $p
            $q = New-Object System.Collections.Queue; $st = New-NativeProgress; $clock = [Diagnostics.Stopwatch]::StartNew(); $stopped = $false
            while (-not $p.HasExited -and $clock.Elapsed.TotalSeconds -lt 20) {
                [void](Read-ProcessLines $p $reads $q); while ($q.Count) { Add-NativeLine $st $q.Dequeue() }
                if ($Stop -and $st.Percent -ge 25 -and -not $stopped) { $stopped = $true; Stop-NativeTree $p }
                Start-Sleep -Milliseconds 50
            }
            [void](Read-ProcessLines $p $reads $q -ToEnd); while ($q.Count) { Add-NativeLine $st $q.Dequeue() }
            $end = Resolve-NativeSetupEnd $p.ExitCode $st $stopped; $p.Dispose()
            return @{ State = $st; End = $end; Seconds = $clock.Elapsed.TotalSeconds }
        }
        $r = & $setup '' $false
        $saw = [IO.File]::ReadAllText("$(Split-Path $exe -Parent)\saw.txt")
        Test-That ($r.End.Action -eq 'go' -and $r.State.Done -and $r.State.Percent -eq 100) 'a setup that comes to its end starts the game'
        Test-That ($saw.StartsWith("setup|D:\My Game\game_scarlett_master.exe`n") -and $saw -match "(?m)^XIAOHU_NATIVE_DATA_DIR=$([regex]::Escape($place.Data))$" -and $saw -match "(?m)^XIAOHU_NATIVE_CACHE_DIR=$([regex]::Escape($place.Cache))$" -and $saw -match "(?m)^XIAOHU_NATIVE_HOME=$([regex]::Escape($place.Data))$" -and $saw -match '(?m)^XIAOHU_NATIVE_CLASSIC_PLAY=console=series-s$' -and $saw -match "(?m)^XIAOHU_NATIVE_CLASSIC_INI=$([regex]::Escape("$classic\settings.ini"))$" -and $saw -match "(?m)^XIAOHU_NATIVE_CLASSIC_LINES=$([regex]::Escape("$repo\victory-settings.txt"))$" -and $saw -notmatch '(?m)^XIAOHU_NATIVE_(?:FRAME_RATE|LANGUAGE|ADAPTER|CONSOLE)=' -and $saw -match '(?m)^XIAOHU_NATIVE_GAME_DIR=D:\\My Game$') 'it is given its folders, the game, and where the settings are'
        Test-That ($saw -match "(?m)^XIAOHU_DATA_DIR=$([regex]::Escape($place.ClassicData))$" -and $saw -match "(?m)^XIAOHU_HOME=$([regex]::Escape($appHome))$") 'it is told which folders are Classic''s, to keep out of them'
        Test-That ($saw -notmatch '(?m)^(?:VICTORY_|GTA6_|XIAOHU_FLIP_COVER|XIAOHU_WEAK_CPU)') 'and none of Classic''s switches'
        Test-That ($saw -match "(?m)^XIAOHU_NATIVE_LISTS=$([regex]::Escape((Join-Path $place.ClassicCache 'pipelines')))$") 'without a list in the package it is told of Classic''s alone, as before'
        # The lists of pipelines: Classic's, the package's, both; read back as the program does it (a ; splits, but not inside quotes).
        $apart = { param($t) $l = @(); $now = ''; $in = $false; foreach ($ch in $t.ToCharArray()) { if ($ch -eq '"') { $in = -not $in } elseif ($ch -eq ';' -and -not $in) { $l += $now; $now = '' } else { $now += $ch } }; $l += $now; $l -join ' | ' }
        foreach ($name in 'plain one', 'a;b') {
            $pk = Join-Path $root "lists\$name"; $cc = Join-Path $root "lists\$name cache"; $at = @{ ClassicCache = $cc }
            [void][IO.Directory]::CreateDirectory("$pk\native"); $none = Get-NativeLists $at $pk
            Put "$cc\pipelines\created-pipelines.bin"; $one = Get-NativeLists $at $pk
            Put "$pk\native\lists\created-pipelines.bin"; $both = Get-NativeLists $at $pk
            $new = Get-NativeLists @{ ClassicCache = (Join-Path $root 'lists\nobody') } $pk; $no = Get-NativeLists @{ ClassicCache = '' } $pk
            Test-That ($none -ceq "$cc\pipelines" -and $one -ceq "$cc\pipelines" -and (& $apart $both) -ceq "$cc\pipelines | $pk\native\lists" -and $new -ceq "$pk\native\lists" -and $no -ceq "$pk\native\lists" -and (Get-NativeLists $at '') -ceq "$cc\pipelines") "the package's list comes behind Classic's, and alone for a new player ($name)"
        }
        Put "$repo\native\lists\created-pipelines.bin"
        $saw2 = "$((& $start 'setup' '').EnvironmentVariables['XIAOHU_NATIVE_LISTS'])"; [IO.File]::Delete("$repo\native\lists\created-pipelines.bin")
        Test-That ($saw2.EndsWith("$repo\native\lists")) "and the setup is started with it ($saw2)"
        $r = & $setup 'fails' $false
        Test-That ($r.End.Action -eq 'failed' -and $r.End.Why -eq 'the disk is full') "a setup that fails says why ($($r.End.Why))"
        $r = & $setup 'slow' $true
        Test-That ($r.End.Action -eq 'stopped' -and $r.Seconds -lt 15) 'Stop ends it at once, and that is no fault'
        # The window is gone: it says more than a pipe holds before it can clear away.
        [void][IO.Directory]::CreateDirectory("$(Split-Path $exe -Parent)\native")
        $nat = @{ Exe = $exe; State = (New-NativeProgress); Proc = [Diagnostics.Process]::Start((& $start 'setup' 'chatty')); Lines = (New-Object 'System.Collections.Concurrent.ConcurrentQueue[string]') }
        $nat.Reads = Start-ProcessLineReads $nat.Proc; $line = ''
        for ($i = 0; $i -lt 100 -and $nat.State.Label -notmatch 'build'; $i++) { [void](Read-ProcessLines $nat.Proc $nat.Reads $nat.Lines); while ($nat.Lines.TryDequeue([ref]$line)) { Add-NativeLine $nat.State $line }; Start-Sleep -Milliseconds 50 }
        $clock = [Diagnostics.Stopwatch]::StartNew(); Stop-NativeSetup $nat 12
        Test-That ($nat.State.Label -match 'build' -and [IO.File]::Exists("$(Split-Path $exe -Parent)\cleared.txt") -and $nat.Proc.HasExited -and $clock.Elapsed.TotalSeconds -lt 11) "a setup whose window has gone can still clear away ($([int]$clock.Elapsed.TotalSeconds) s)"
        $nat.Proc.Dispose(); [IO.File]::Delete("$(Split-Path $exe -Parent)\native\preparing.stop")
        $r = & $setup 'old' $false
        Test-That ($r.End.Action -eq 'go') 'a program without that command is started and prepares by itself'
        & $clear
        $p = [Diagnostics.Process]::Start((& $start 'run' '')); $reads = Start-ProcessLineReads $p; $q = New-Object System.Collections.Queue; $st = New-NativeProgress
        [void]$p.WaitForExit(10000); [void](Read-ProcessLines $p $reads $q -ToEnd); while ($q.Count) { Add-NativeLine $st $q.Dequeue() }
        Test-That ($p.ExitCode -eq 1 -and (Split-NativeWhy $st).Why -ceq 'this card has no mesh shaders' -and (Split-NativeWhy $st).Log -ceq 'C:\a b\n.log') "a start that fails: its reason and its log ($((Split-NativeWhy $st).Why))"
        $p.Dispose()
        $env:XIAOHU_NATIVE_TEST = 'hangs'
        $p = [Diagnostics.Process]::Start((New-NativeStart $exe 'config' $place ''))
        $mine = @(); for ($i = 0; $i -lt 40 -and -not $mine.Count; $i++) { Start-Sleep -Milliseconds 100; $mine = @(Get-NativeProcesses $exe) }
        Test-That ($mine.Count -eq 1 -and $mine[0].Id -eq $p.Id -and $mine[0].Starter -and -not (Test-NativeGameRunning $mine)) 'its programs are found by their folder; the one that starts the game is not the game'
        Stop-NativeTree $p; [void]$p.WaitForExit(5000)
        Test-That ($p.HasExited) 'a program we started is ended by its number'
        $p.Dispose()
    }
    & $clear

    # ---- Progress in words ----
    $st = New-NativeProgress; $t0 = [datetime]'2026-12-28T12:00:00'
    foreach ($l in @('step 1 2 shaders.programs 0 0', 0), @('step 1 2 shaders.programs 0 1000', 1), @('noise', 5), @('step 1 2 shaders.programs 100 1000', 61), @('step 1 2 shaders.programs 90 1000', 61)) { Add-NativeLine $st $l[0] $t0.AddSeconds($l[1]) }
    $t = Get-NativeProgressText $st 'en'
    Test-That ($t.What -ceq $NativeEnglish.step_programs -and $t.How -ceq '10 % of step 1 of 2, about 10 min left' -and $t.About -ceq $NativeEnglish.prepare_about) "how far it is, and how long still ($($t.How))"
    Add-NativeLine $st 'step 2 2 preload.step.build 0 10 0 99' $t0.AddSeconds(700)
    $t = Get-NativeProgressText $st 'en'
    Test-That ($t.What -ceq $NativeEnglish.step_pipelines -and $t.How -ceq '0 % of step 2 of 2') "the next step begins at nought ($($t.How))"
    Test-That ($null -eq (ConvertFrom-NativeLine 'step one of many') -and $null -eq (ConvertFrom-NativeLine '')) 'other words are no progress'
    # A hanging pipeline freezes ETA and tells the player what is going on, then clears once progress moves again.
    $st = New-NativeProgress
    Add-NativeLine $st 'step 1 1 preload.step.build 0 1000' $t0
    Add-NativeLine $st 'step 1 1 preload.step.build 100 1000' $t0.AddSeconds(60)
    $t1 = Get-NativeProgressText $st 'en'
    Add-NativeLine $st 'step 1 1 preload.step.build 100 1000' $t0.AddSeconds(120)
    $t2 = Get-NativeProgressText $st 'en'
    $hangLine = 'native         a pipeline takes this driver too long (10 of 100 are made): it is made alone or left out, and the others go on'
    Add-NativeLine $st $hangLine $t0.AddSeconds(360)
    $t3 = Get-NativeProgressText $st 'en'
    Add-NativeLine $st 'step 1 1 preload.step.build 120 1000' $t0.AddSeconds(380)
    $t4 = Get-NativeProgressText $st 'en'
    Test-That ($t1.How -ceq '10 % of step 1 of 1, about 9 min left' -and $t2.How -ceq '10 % of step 1 of 1' -and $t2.About -ceq $NativeEnglish.step_waiting -and $t3.About -ceq $NativeEnglish.step_waiting -and $t3.How -ceq '10 % of step 1 of 1' -and $t4.About -ceq $NativeEnglish.prepare_about) "a hanging pipeline is shown in words and stops the ETA from climbing ($($t2.How); $($t3.About))"
    Add-NativeLine $st 'native         the program that makes the pipelines crashed (exit code: 0xc0000005) when it had made 5 of 9; it goes on' $t0.AddSeconds(390)
    $t5 = Get-NativeProgressText $st 'en'
    Test-That ($t5.About -ceq $NativeEnglish.step_restarted -and $t5.About -notmatch '0x') 'a crash of the compiler is told in plain words'
    # The converter crashed and was started again: said in words, and the bar stays where it was.
    $st = New-NativeProgress
    Add-NativeLine $st 'step 1 2 native.step.programs 400 1000' $t0
    Add-NativeLine $st 'native         the program that makes the shaders crashed (exit code: 0xc0000005, at 40 %; 0xc0000005 in some.dll+0x12, thread 003, program 0000000000000007, reading 0x8); it goes on' $t0.AddSeconds(5)
    Add-NativeLine $st 'step 1 2 native.step.programs 0 1000' $t0.AddSeconds(6)
    $t6 = Get-NativeProgressText $st 'en'
    Test-That ($t6.About -ceq $NativeEnglish.step_again -and $t6.How -like '40 %*') "a crash of the converter is told, and the bar does not jump back ($($t6.How))"
    # Half a minute without a step says nothing.
    $st = New-NativeProgress; foreach ($s in @(0, 0), @(100, 60), @(100, 90)) { Add-NativeLine $st "step 1 1 preload.step.build $($s[0]) 1000" $t0.AddSeconds($s[1]) }
    Test-That (-not $st.Stalled -and (Get-NativeProgressText $st 'en').How -like '*about 9 min left') 'half a minute without a step is nothing to tell'
    Test-That (-not (Test-NativeCanSkipPrepare $exe $place)) 'cannot offer play-without-pipelines before pack and game program exist'

    # ---- Room on the disk ----
    $d = Get-DriveRootFromPath $repo
    $s = Get-NativeSetup $exe $place @{ $d = 50000 }
    Test-That (-not $s.Pack -and -not $s.Pipelines -and $s.NeedMB -eq 10240 -and -not $s.Short) "the first setup asks for both parts together ($($s.NeedMB) MB)"
    $s = Get-NativeSetup $exe $place @{ $d = 9000 }
    Test-That ($s.Short.Drive -eq $d -and $s.Short.NeedMB -eq 10240 -and $s.Short.FreeMB -eq 9000) 'too little room is seen before anything begins'
    Put "$(Split-Path $exe -Parent)\native\render.pack"
    $bare = (Get-NativeSetup $exe $place @{ $d = 50000 }).Pack
    Put "$(Split-Path $exe -Parent)\native\render.pack.by-hand" ''; $hand = (Get-NativeSetup $exe $place @{ $d = 50000 }).Pack
    [IO.File]::Delete("$(Split-Path $exe -Parent)\native\render.pack.by-hand"); Put "$(Split-Path $exe -Parent)\native\render.pack.from"
    Test-That (-not $bare -and $hand -and (Get-NativeSetup $exe $place @{ $d = 50000 }).Pack) 'a pack counts only with the note of what it was made from'
    Put "$($place.Cache)\pipelines\pc\pipelines.list"
    $cut = Get-NativeSetup $exe $place @{ $d = 10 }
    Put "$(Split-Path $exe -Parent)\native\prepared.txt"; Put "$($place.Cache)\pipelines\pc\pipelines.list" ('x' * 64); Put "$($place.Cache)\pipelines\pc\pipelines.bin" ('x' * 64)
    $empty = Get-NativeSetup $exe $place @{ $d = 10 }
    Put "$(Split-Path $exe -Parent)\native\$NativeGameProgram" 'MZ'
    $canSkipEmpty = Test-NativeCanSkipPrepare $exe $place
    Test-That (-not $cut.Pipelines -and $cut.NeedMB -eq 7168 -and $cut.DriverMB -eq 5120 -and -not $empty.Pipelines) 'pipelines broken off in the middle, or emptied, count as missing'
    foreach ($f in 'list', 'bin') { Put "$($place.Cache)\pipelines\pc\pipelines.$f" ('x' * 65) }
    $s = Get-NativeSetup $exe $place @{ $d = 10 }
    Test-That ($s.Pipelines -and $s.NeedMB -eq 0 -and $s.DriverMB -eq 1024 -and $canSkipEmpty -and -not (Test-NativeCanSkipPrepare $exe $place)) 'made once, it asks for nothing more, and the skip choice is only for missing pipelines'
    Test-That ((Test-NativeCanSkipPrepare $exe $place @{ Label = 'preload.step.build' }) -and -not (Test-NativeCanSkipPrepare $exe $place @{ Label = 'native.step.programs' })) 'an active pipeline-build step can be skipped even when an earlier prepared.txt is on disk'
    [IO.File]::Delete("$(Split-Path $exe -Parent)\native\$NativeGameProgram")
    # The note that all is made, after another driver or another build of Xiaohu.
    $in = "$(Split-Path $exe -Parent)\native"; $before = 'NVIDIA GeForce RTX 4070 32.0.16.2147'; $after = 'NVIDIA GeForce RTX 4070 32.0.16.3000'
    $ready = { param($card = '') $q = Get-NativeSetup $exe $place @{ $d = 50000 } $card; "$([int]$q.Pipelines)/$($q.NeedMB)/$($q.DriverMB)" }
    Put "$in\xiaohu_native.dll" 'one'; Put "$in\prepared.txt" 'aa 10 70 70'
    $said = @((& $ready), [IO.File]::Exists("$in\prepared.seen"), (& $ready $before), (& $ready $before), (& $ready)) -join ' '
    Test-That ($said -ceq '1/0/1024 False 1/0/1024 1/0/1024 1/0/1024') "a note nobody has looked at yet is believed ($said)"
    $said = @((& $ready $after), (& $ready $after), (& $ready $before), (& $ready $after)) -join ' '
    Test-That ($said -ceq '0/7168/5120 0/7168/5120 1/0/1024 0/7168/5120') "after another driver there is room to ask for, until it is made again ($said)"
    Put "$in\prepared.txt" 'bb 10 70 70'
    $said = @((& $ready), (& $ready $after), (& $ready $before)) -join ' '
    Test-That ($said -ceq '1/0/1024 1/0/1024 0/7168/5120') "made again, it is of the new driver ($said)"
    [void](& $ready $after); Put "$in\xiaohu_native.dll" 'another'
    $said = @((& $ready), (& $ready $after)) -join ' '; Put "$in\prepared.txt" 'cc 10 70 70'; $said += " $(& $ready) $(& $ready $after)"
    Test-That ($said -ceq '0/0/1024 0/0/1024 1/0/1024 1/0/1024') "another build looks through what is there and asks for no more room than a start does, for the page too ($said)"
    # Another build and another driver: the driver decides. And a cache somebody emptied is made again, whatever the build.
    Put "$in\xiaohu_native.dll" 'a third'; $said = @((& $ready $after), (& $ready $before)) -join ' '
    foreach ($f in 'list', 'bin') { Put "$($place.Cache)\pipelines\pc\pipelines.$f" ('x' * 64) }; $said += " $(& $ready $after)"
    foreach ($f in 'list', 'bin') { Put "$($place.Cache)\pipelines\pc\pipelines.$f" ('x' * 65) }
    Test-That ($said -ceq '0/0/1024 0/7168/5120 0/7168/5120') "with another driver, or without what was made, all the room is asked for ($said)"
    # The first setup of all, and the driver changed before the second start.
    [IO.File]::Delete("$in\prepared.seen"); [IO.File]::Delete("$in\prepared.txt")
    $said = "$(& $ready $before)"; Put "$in\prepared.txt" 'dd 10 70 70'; $said += " $(& $ready $after)"
    Test-That ($said -ceq '0/7168/5120 0/7168/5120') "a new driver right after the first setup is seen as well ($said)"
    $pcNow = @{ Cards = @(@{ Name = 'NVIDIA GeForce RTX 4070'; MB = [int64]12000; Driver = '32.0.16.2147' }); Named = ''; CommitNowMB = [int64]0; PageDrives = @() }
    $q = Get-NativeRoom $exe $place $pcNow @{ $d = 50000 } $root
    $pcNow.Cards[0].Driver = '32.0.16.3000'; $q2 = Get-NativeRoom $exe $place $pcNow @{ $d = 8000 } $root
    Test-That (-not $q.Short -and $q.Setup.Pipelines -and -not $q2.Setup.Pipelines -and $q2.Short.NeedMB -eq 12288) "the look before a start asks with the card's driver ($($q2.Short.NeedMB) MB)"
    # An update of Xiaohu on a nearly full drive: who played until then still does.
    $pcNow.Cards[0].Driver = '32.0.16.2147'; [void](Get-NativeRoom $exe $place $pcNow @{ $d = 8000 } $root); Put "$in\xiaohu_native.dll" 'the next one'
    $q3 = Get-NativeRoom $exe $place $pcNow @{ $d = 2000 } $root
    Test-That (-not $q3.Short -and $q3.Setup.Look -and -not $q3.Setup.Pipelines) 'after an update 2 GB are enough to start'
    Put "$in\prepared.seen" "junk"; $said = & $ready $before
    Test-That ($said -ceq '1/0/1024') "a broken look is no reason to make anything again ($said)"
    [IO.File]::Delete("$in\prepared.seen")
    Put "$(Split-Path $exe -Parent)\native\render.pack.damaged"
    Test-That (-not (Get-NativeSetup $exe $place @{ $d = 10 }).Pack) 'a pack that came to harm counts as missing'

    # ---- Watching a start ----
    $see = { param([hashtable]$h) $r = Resolve-NativeWatchStep @h; "$($r.Action)$(if ($r.Stable) { '+' })" }
    $said = @((& $see @{ StarterAlive = $true; SinceStart = 30 }), (& $see @{ StarterCode = 1; SinceStart = 3 }), (& $see @{ GameAny = $true; SinceStart = 40 }), (& $see @{ GameAny = $true; SinceStart = 200 }), (& $see @{ Idle = 9; SinceStart = 20 }),
        (& $see @{ GameWindow = $true; WithWindow = 5; CloseWhilePlaying = $true }), (& $see @{ GameWindow = $true; WithWindow = 61; CloseWhilePlaying = $true }), (& $see @{ GameWindow = $true; WithWindow = 61; CloseWhilePlaying = $true; StarterAlive = $true }), (& $see @{ GameWindow = $true; WithWindow = 61 })) -join ' '
    Test-That ($said -ceq 'starting failed starting failed failed running close+ running+ running+') "a start is watched until it is a good one ($said)"
    $said = @((& $see @{ Seen = $true; Reason = 'the card is gone'; Idle = 1 }), (& $see @{ Seen = $true; Idle = 3 }), (& $see @{ Seen = $true; Idle = 30 }), (& $see @{ Seen = $true; Stable = $true; Reason = 'late'; Idle = 30 }), (& $see @{ Seen = $true; Stable = $true; Idle = 3; GameAny = $true })) -join ' '
    Test-That ($said -ceq 'failed grace ended ended+ grace+') "an end soon after the start with a reason is a failed start, any other end is none ($said)"

    $said = @((& $see @{ GameAny = $true; SinceStart = 600; LogQuiet = 20 }), (& $see @{ GameAny = $true; SinceStart = 600; CpuQuiet = 5 }), (& $see @{ GameAny = $true; SinceStart = 1300; CpuQuiet = 5 }), (& $see @{ GameAny = $true; SinceStart = 600; LogQuiet = 130; CpuQuiet = 70 })) -join ' '
    Test-That ($said -ceq 'starting starting failed failed') "while it works it is waited for ($said)"
    $said = @((& $see @{ StarterAlive = $true; SinceStart = 2000; StarterQuiet = 899 }), (& $see @{ StarterAlive = $true; SinceStart = 2000; StarterQuiet = 900 }), (& $see @{ Seen = $true; Idle = 30; GameLeft = $true }), (& $see @{ Seen = $true; Stable = $true; Idle = 179; GameLeft = $true }),
        (& $see @{ Seen = $true; Idle = 180; GameLeft = $true }), (& $see @{ Seen = $true; Idle = 30; GameLeft = $true; Reason = 'the card is gone' })) -join ' '
    Test-That ($said -ceq 'starting failed grace grace+ ended failed') "a starter that is silent for long has failed, and a question before the game is not its end ($said)"
    $t0 = [datetime]'2026-12-28T12:00:00'
    $a = Add-NativeAwake 10 $t0 $t0.AddSeconds(0.5); $b = Add-NativeAwake 10 $t0 $t0.AddHours(8); $c = Add-NativeAwake 10 $t0 $t0.AddHours(-1)
    Test-That ($a -eq 10.5 -and $b -eq 15 -and $c -eq 10) "a night asleep is no slow start ($a $b $c)"

    # ---- What this PC can run: the decision alone, from facts made up here ----
    $card = { param($name, $mb = 8151, $driver = '32.0.16.2147') @{ Name = $name; MB = [int64]$mb; Driver = $driver } }
    $pcOf = {
        param([hashtable]$with = @{})
        $o = @{ Missing = @(); Build = 26100; Avx2 = 'ok'; Cards = @((& $card 'NVIDIA GeForce RTX 4070' 12000)); Named = ''; AnyCard = $false; VcMissing = @(); Game = 'ok'; Files = @{ State = 'ok'; Name = '' }; Slow = @(); Refused = ''; SmartApp = $false
            RamMB = [int64]32000; CommitMB = [int64]64000; CommitNowMB = [int64]40000; PageDrives = @('C:\'); Hags = 'on'; OnBattery = $false; Dlss = $true; Fsr = $true; Microcode = '' }
        foreach ($k in $with.Keys) { $o[$k] = $with[$k] }
        $o
    }
    $wide = @{ Short = $null; Tight = $null }
    $judge = { param([hashtable]$with, $room = $wide) $r = Test-NativePc (& $pcOf $with) $room 'en'; "$($r.Stop)|$(@($r.Ask | ForEach-Object { $_.Id }) -join ',')" }
    $begins = { param($key) ($NativeEnglish[$key] -split '\{\d\}' | Sort-Object Length -Descending)[0] }
    Test-That ((& $judge @{}) -ceq '|') "a PC that has everything is asked nothing ($(& $judge @{}))"
    foreach ($case in @(
            @('pc_files', @{ Missing = @('xiaohu_native.dll') }), @('pc_windows', @{ Build = 18363 }),
            @('pc_no_nvidia', @{ Cards = @((& $card 'AMD Radeon RX 6700 XT' 12272)) }), @('pc_no_nvidia', @{ Cards = @((& $card 'Intel(R) Arc(TM) A770 Graphics' 16000)) }),
            @('pc_other_card', @{ Cards = @((& $card 'NVIDIA GeForce RTX 4070' 12000), (& $card 'AMD Radeon RX 6700 XT' 12272)); Named = 'Radeon' }),
            @('pc_old_card', @{ Cards = @((& $card 'NVIDIA GeForce GTX 1080 Ti' 11264)) }), @('pc_old_card', @{ Cards = @((& $card 'NVIDIA GeForce MX350' 2048)) }), @('pc_old_card', @{ Cards = @((& $card 'NVIDIA TITAN Xp' 12288)) }),
            @('pc_small_card', @{ Cards = @((& $card 'NVIDIA GeForce GTX 1650' 3937)) }), @('pc_small_card', @{ Cards = @((& $card 'NVIDIA GeForce RTX 3050' 3964)) }),
            @('pc_driver', @{ Cards = @((& $card 'NVIDIA GeForce RTX 3060' 12000 '31.0.15.2824')) }), @('pc_vc', @{ VcMissing = @('MSVCP140.dll') }),
            @('pc_cloud', @{ Files = @{ State = 'cloud'; Name = 'levels.rpf' } }), @('pc_incomplete', @{ Files = @{ State = 'incomplete'; Name = 'shaders.rpf' } }),
            @('pc_version', @{ Game = 'other' }), @('pc_refused', @{ Refused = 'C:\Program Files\Xiaohu' }))) {
        $got = & $judge $case[1]
        Test-That ($got.Contains((& $begins $case[0])) -and $got -notmatch '\{\d\}' -and $got.EndsWith('|')) "$($case[0]) stops the start ($($got.Substring(0, [Math]::Min(90, $got.Length))))"
    }
    Test-That ((& $judge @{ Avx2 = 'no' }) -match 'AVX2') 'a processor without AVX2 stops the start'
    Test-That ((& $judge @{} @{ Short = @{ Drive = 'C:'; NeedMB = 5120; FreeMB = 1024 }; Tight = $null }).StartsWith('Not enough free disk space on C: 5 GB')) "a full drive stops the start ($(& $judge @{} @{ Short = @{ Drive = 'C:'; NeedMB = 5120; FreeMB = 1024 }; Tight = $null }))"
    $ok = @('NVIDIA GeForce GTX 1660 SUPER', 'NVIDIA GeForce RTX 2060', 'NVIDIA GeForce RTX 5060 Laptop GPU', 'NVIDIA TITAN RTX', 'NVIDIA RTX A2000', 'NVIDIA GeForce RTX 9999' | Where-Object { (& $judge @{ Cards = @((& $card $_ 5991)) }) -cne '|' })
    Test-That ($ok.Count -eq 0) "every GTX 16 and RTX with 6 GB may start, and one nobody knows yet ($($ok -join ', '))"
    Test-That ((& $judge @{ Cards = @((& $card 'AMD Radeon RX 6700 XT' 12272)); AnyCard = $true }) -ceq '|' -and (& $judge @{ Cards = @(); Avx2 = ''; Build = 0; Game = '' }) -ceq '|') 'what could not be read stops nobody, nor does the switch for any card'
    # ---- A Radeon, with the switch for any card ----
    # Made-up PCs in both orders: what is chosen, and the name Native gets of it, which its own order cannot change.
    $rx = & $card 'AMD Radeon RX 7800 XT' 16368; $rx66 = & $card 'AMD Radeon RX 6600' 8176; $amdSmall = & $card 'AMD Radeon(TM) Graphics' 512; $amdLarge = & $card 'AMD Radeon 780M Graphics' 16384
    $rtx = & $card 'NVIDIA GeForce RTX 4070' 12282; $uhd = & $card 'Intel(R) UHD Graphics 770' 128
    $both = {
        param($of, $any, $named = '')
        (@(foreach ($cards in $of, @($of[($of.Count - 1)..0])) { $p = & $pcOf @{ Cards = @($cards); AnyCard = $any; Named = $named }; $c = Select-NativeCard $p; "$($c.Name)=$(Get-NativeCardToName $p $c)" }) | Select-Object -Unique) -join ' or '
    }
    $said = @((& $both @($rx, $amdSmall) $true), (& $both @($rx66, $amdLarge) $true), (& $both @($rtx, $amdSmall) $true), (& $both @($rx, $uhd) $true), (& $both @($rx, $rtx) $true), (& $both @($rx, $rtx) $false)) -join '; '
    Test-That ($said -ceq ('{0}={0}; {1}={1}; {2}={2}; {0}={0}; {0}={0}; {2}={2}' -f $rx.Name, $rx66.Name, $rtx.Name)) "a card of its own before one in the processor, then the larger; and Native is told which ($said)"
    $said = @((& $both @($rx, $rtx) $true '#2'), (& $both @($rx, $rtx) $true '4070'), (& $both @(, $rx) $true)) -join '; '
    Test-That ($said -ceq ('{0}={0}; {1}=; {0}=' -f $rx.Name, $rtx.Name)) "a number of Classic's is no choice, a name is, and one card alone needs none ($said)"
    # A starter file: always a Radeon, also beside a larger card of NVIDIA's and whatever Classic has named; and never a small one Native does not see.
    $rtx90 = & $card 'NVIDIA GeForce RTX 4090' 24564; $unsaid = & $card 'AMD Radeon RX 6800' 0
    $env:XIAOHU_NATIVE_TRY = 'radeon'
    try {
        $said = @((& $both @($rtx90, $rx) $true), (& $both @($rtx, $rx66, $amdSmall) $true), (& $both @($rtx90, $rx) $true '4090'), (& $both @($rtx90, $rx, $rx66) $true '6600'), (& $both @($rtx90, $rx) $true '#1'), (& $both @($rtx, $unsaid) $true), (& $both @(, $rx) $true)) -join '; '
        $none = @((& $judge @{ Cards = @($rtx, $amdSmall); AnyCard = $true }), (& $judge @{ Cards = @(, $rtx); AnyCard = $true }), (& $judge @{ Cards = @(, $amdSmall); AnyCard = $true })) -join '; '
    } finally { Remove-Item Env:XIAOHU_NATIVE_TRY }
    Test-That ($said -ceq ('{0}={0}; {1}={1}; {0}={0}; {1}={1}; {0}={0}; {2}={2}; {0}=' -f $rx.Name, $rx66.Name, $unsaid.Name)) "a starter file takes the Radeon and names it ($said)"
    $env:XIAOHU_NATIVE_TRY = 'radeon-rays'
    try { $small = @($rx66, $rx, $unsaid | ForEach-Object { "$((Get-NativeClosed (& $pcOf @{ Cards = @(, $_); AnyCard = $true })).Key)" }) -join '|' } finally { Remove-Item Env:XIAOHU_NATIVE_TRY }
    $env:XIAOHU_NATIVE_TRY = 'radeon'
    try { $small += "/$((Get-NativeClosed (& $pcOf @{ Cards = @(, $rx66); AnyCard = $true })).Key)" } finally { Remove-Item Env:XIAOHU_NATIVE_TRY }
    Test-That ($small -ceq 'try_rays_small||/') "the file with rays asks for 12 GB, the other does not ($small)"
    Test-That ($none -ceq ('{0}|; {0}|; |' -f ($NativeTestEnglish.try_no_radeon -f $rtx.Name))) "without a Radeon Native can draw with it says so ($none)"
    $old = @('AMD Radeon RX 5700 XT', 'AMD Radeon RX 5500M', 'AMD Radeon RX 580 Series', 'Radeon RX 550X', 'AMD Radeon RX Vega 56', 'AMD Radeon(TM) Vega 8 Graphics', 'AMD Radeon(TM) RX Vega 11 Graphics', 'AMD Radeon VII', 'AMD Radeon R9 390', 'AMD Radeon(TM) R7 Graphics', 'AMD Radeon HD 7970', 'AMD Radeon Pro W5700', 'Radeon Pro WX 7100')
    $new = @('AMD Radeon RX 6400', 'AMD Radeon RX 6500 XT', 'AMD Radeon RX 6950 XT', 'AMD Radeon RX 7900 XTX', 'AMD Radeon RX 7700S', 'AMD Radeon RX 9070 XT', 'AMD Radeon RX 9060 XT', 'AMD Radeon(TM) Graphics', 'AMD Radeon(TM) 780M', 'AMD Radeon Pro W6800', 'AMD Radeon PRO W7900', 'NVIDIA GeForce RTX 5060', 'NVIDIA GeForce RTX 5070 Ti')
    $wrong = @($old | Where-Object { -not (Test-NativeOldRadeon $_) }) + @($new | Where-Object { Test-NativeOldRadeon $_ })
    $shut = & $judge @{ Cards = @((& $card 'AMD Radeon RX 5700 XT' 8176)); AnyCard = $true }
    Test-That ($wrong.Count -eq 0 -and $shut -ceq "AMD Radeon RX 5700 XT$($NativeEnglish.pc_old_radeon.Substring(3))|") "a Radeon without mesh shaders is refused in plain words, no other ($($wrong -join ', '); $shut)"
    Test-That ((& $judge @{ Cards = @((& $card 'AMD Radeon RX 9070 XT' 16304 '32.0.21030.2001')); AnyCard = $true; Hags = 'off'; Dlss = $false }) -ceq '|') 'a Radeon hears nothing of NVIDIA''s driver, DLSS or its frame generation'
    $kinds = @('AMD Radeon RX 6700 XT', 'AMD Radeon PRO W6800', 'AMD Radeon Pro W6600M', 'AMD Radeon PRO W7900', 'AMD Radeon RX 7800 XT', 'AMD Radeon RX 9070 XT', 'AMD Radeon Pro W5700', 'AMD Radeon(TM) Graphics' | ForEach-Object { Get-NativeRadeonKind $_ }) -join '/'
    Test-That ($kinds -ceq 'open/open/open/open/open/open/old/' -and (Get-NativeRadeonKind 'AMD Radeon AI PRO R9700') -eq 'open' -and (Get-NativeRadeonKind 'AMD Radeon 780M Graphics') -eq '' -and (Get-NativeRadeonKind 'AMD Radeon(TM) 8060S Graphics') -eq '') "Native is open for the Radeons with mesh shaders, not for the units in processors ($kinds)"
    $un = @('AMD Radeon RX 6700 XT', 'AMD Radeon PRO W6800', 'AMD Radeon RX 7800 XT', 'AMD Radeon PRO W7900', 'AMD Radeon RX 9070 XT', 'AMD Radeon RX 5700 XT', 'NVIDIA GeForce RTX 4070' | ForEach-Object { [int](Test-NativeRadeonUntried $_) }) -join ''
    $slow = @('AMD Radeon RX 6700 XT', 'AMD Radeon RX 7800 XT', 'AMD Radeon RX 9060 XT', 'AMD Radeon AI PRO R9700', 'AMD Radeon RX 5700 XT' | ForEach-Object { [int](Test-NativeRadeonCareful $_) }) -join ''
    Test-That ($un -ceq '0011000' -and $slow -ceq '01110') "only of the RX 7000 it is said that nobody has tried it, and it and the RX 9000 begin carefully ($un $slow)"
    $line = { param($mode, $mb) Get-NativePlayLine $mode 'medium' $mb 32000 '' '' -Radeon $true }
    $said = @((& $line '1' 16368), (& $line '3' 16368), (& $line '1' 8176)) -join ' '
    Test-That ($said -ceq 'console=series-x;resolution=2560x1440;upscaler_mode=balanced;frame_generation=off;upscaler=fsr;ray_tracing=off console=series-s;resolution=1920x1080;upscaler_mode=balanced;frame_generation=off;upscaler=fsr;ray_tracing=off console=series-s;resolution=1920x1080;upscaler_mode=balanced;frame_generation=off;ray_tracing=off;upscaler=fsr') "a Radeon begins with FSR, no rays and no generated frames ($said)"
    # The starter files: what they ask for goes to Native's programs, whatever the lines say; the two differ in the rays alone.
    $asked = {
        param($try, $more = @{})
        $env:XIAOHU_NATIVE_TRY = $try
        try {
            $menu = @{ XIAOHU_NATIVE_ANY_CARD = '0'; XIAOHU_NATIVE_RAY_TRACING = 'software' }; foreach ($k in $more.Keys) { $menu[$k] = $more[$k] }
            $v = (New-NativeStart $exe 'setup' $place 'D:\My Game' @{} $repo $menu).EnvironmentVariables
            "$(Test-NativeAnyCard $menu) $($v['XIAOHU_NATIVE_ANY_CARD']) $($v['XIAOHU_NATIVE_RAY_TRACING']) $($v['XIAOHU_NATIVE_FRAME_GENERATION']) $($v['XIAOHU_NATIVE_RECORD'])/$($v.ContainsKey('XIAOHU_NATIVE_TRY'))"
        } finally { Remove-Item Env:XIAOHU_NATIVE_TRY -ErrorAction SilentlyContinue }
    }
    $said = @((& $asked 'radeon'), (& $asked 'radeon-rays'), (& $asked ''), (& $asked 'anything')) -join '; '
    Test-That ($said -ceq 'True 1 off off rays-off/False; True 1 hardware off rays-on/False; False 0 software  /False; False 0 software  /False') "a starter file counts for its own start alone ($said)"
    $env:XIAOHU_NATIVE_ANY_CARD = '1'; $a = "$(Test-NativeAnyCard @{}) $(Test-NativeAnyCard @{ XIAOHU_NATIVE_ANY_CARD = '0' }) $(Test-NativeAnyCard $null)"; Remove-Item Env:XIAOHU_NATIVE_ANY_CARD
    Test-That ($a -ceq 'True False True') "the switch is read as Native gets it: the line, then the window ($a)"
    # AMD's files, as a Radeon gets them.
    $fsr = Join-Path $repo 'amd-sdk\FidelityFX\bin'
    $handed = { "$(Test-NativeFsr $repo @{})/$([bool](New-NativeStart $exe 'run' $place '' @{ XIAOHU_NATIVE_ANY_CARD = '1' } $repo @{}).EnvironmentVariables['XIAOHU_NATIVE_FSR_PATH'])" }
    $said = @(& $handed); foreach ($f in 'loader', 'framegeneration', 'upscaler') { Put "$fsr\amd_fidelityfx_$($f)_dx12.dll"; $said += & $handed }
    # (Native needs two of them; and a folder named for Classic that lacks one does not hide it.)
    [IO.File]::Delete("$fsr\amd_fidelityfx_framegeneration_dx12.dll"); $said += & $handed
    $env:XIAOHU_FSR_PATH = Join-Path $root 'old fsr'; foreach ($f in 'loader', 'framegeneration') { Put "$env:XIAOHU_FSR_PATH\amd_fidelityfx_$($f)_dx12.dll" }
    $said += "$(& $handed)=$((Get-NativeFsrDir $repo) -ceq $fsr)"; Remove-Item Env:XIAOHU_FSR_PATH
    [IO.Directory]::Delete((Join-Path $repo 'amd-sdk'), $true)
    # (In a folder so deep that Windows PowerShell needs the long form of its path.)
    $part = 'a long folder name of forty letters, so'; $deep = Join-Path $root ((@($part) * 6) -join '\'); $far = Join-Path $deep 'amd-sdk\FidelityFX\bin'
    [void][IO.Directory]::CreateDirectory("\\?\$far"); foreach ($f in 'loader', 'framegeneration', 'upscaler') { [IO.File]::WriteAllText("\\?\$far\amd_fidelityfx_$($f)_dx12.dll", 'x') }
    $said += Test-NativeFsr $deep @{}
    [IO.Directory]::Delete("\\?\$(Join-Path $root $part)", $true)
    Test-That (($said -join ' ') -ceq 'False/False False/False False/True True/True True/True True/True=True True') "FSR is there only with the upscaler's file ($said)"
    # The card was lost: Native's own mark beside its settings.
    $said = @(Test-NativeCardLost $place); Put "$($place.Title)\watch-the-card.txt" '1'; $said += Test-NativeCardLost $place; [IO.File]::Delete("$($place.Title)\watch-the-card.txt"); $said += Test-NativeCardLost $place
    Test-That (($said -join ' ') -ceq 'False True False') "a lost card is known until Native starts again ($said)"
    # The records: the newest of each kind, whole, and without names.
    $to = Join-Path $root 'sent'; [void][IO.Directory]::CreateDirectory($to)
    $many = (@(1..3000 | ForEach-Object { "$_.000  frame  one line" }) -join "`n")
    foreach ($f in 'rays-off-20281228-100000', 'rays-off-20281229-090000', 'rays-on-20281228-235959', 'setup-20281228-080000') { Put "$($place.Logs)\record-$f.txt" "0.000  word  $f`n$many`n9.000  text  of $env:USERPROFILE\x`n" }
    Put "$($place.Logs)\record-of-something.txt"; Put "$($place.Logs)\xiaohu.log"
    $got = @(Copy-NativeRecords $place $to); $text = [IO.File]::ReadAllText("$to\record-rays-off-20281229-090000.txt")
    # A user or a PC with a word for a name: the words stay, a path loses it.
    $keep = @($env:USERNAME, $env:COMPUTERNAME); $env:USERNAME = 'Max'; $env:COMPUTERNAME = 'AMD'
    try {
        Put "$($place.Logs)\record-rays-on-20281230-000000.txt" '1.0 AMD Radeon RX 7800 XT, max 12.0 ms, D:\Max\x, \\AMD\share'
        [void](Copy-NativeRecords $place $to); $words = [IO.File]::ReadAllText("$to\record-rays-on-20281230-000000.txt")
        $env:COMPUTERNAME = 'DESKTOP-1AB'; Put "$($place.Logs)\record-rays-on-20281230-000001.txt" 'on desktop-1ab, C: and <'
        [void](Copy-NativeRecords $place $to); $words += "|$([IO.File]::ReadAllText("$to\record-rays-on-20281230-000001.txt"))"
    } finally { $env:USERNAME, $env:COMPUTERNAME = $keep }
    Test-That ($words -ceq '1.0 AMD Radeon RX 7800 XT, max 12.0 ms, D:\<user>\x, \\<PC>\share|on <PC>, C: and <') "a name that is a word spoils no record ($words)"
    foreach ($f in [IO.Directory]::GetFiles($to, 'record-rays-on-20281230*')) { [IO.File]::Delete($f) }
    Test-That (($got -join ' ') -ceq 'record-rays-off-20281229-090000.txt record-rays-on-20281228-235959.txt record-setup-20281228-080000.txt' -and @([IO.Directory]::GetFiles($to)).Count -eq 3) "the newest record of each kind goes with the report ($got)"
    Test-That ($text.Split("`n").Count -eq 3003 -and -not $text.Contains($env:USERPROFILE) -and $text.Contains('of <profile>')) 'a record is whole, and no profile stands in it'
    # A Radeon was lost and Native started again since: the newest record of a loss goes along. Not another maker's, and none beside a newest that tells of one.
    $amd = "0.5  card      AMD Radeon RX 9070 XT; 1002:7550, board 1`n"; $other = "0.5  card      NVIDIA GeForce RTX 4070; 10de:2786, board 1`n"; $lost = "27.4  LOST      after 897 frames`n"
    foreach ($f in @('rays-on-20281230-100000', "$amd$lost"), @('rays-on-20281230-110000', "$amd$lost"), @('rays-on-20281230-120000', $amd), @('rays-off-20281230-100000', "$other$lost"),
        @('rays-off-20281230-110000', $other), @('setup-20281230-100000', "$amd$lost"), @('setup-20281230-110000', "$amd$lost")) { Put "$($place.Logs)\record-$($f[0]).txt" $f[1] }
    $got = @(Copy-NativeRecords $place $to)
    Test-That (($got -join ' ') -ceq 'record-rays-off-20281230-110000.txt record-rays-on-20281230-120000.txt record-rays-on-20281230-110000.txt record-setup-20281230-110000.txt') "the record of a lost Radeon goes with the report though Native was started again ($got)"
    foreach ($f in [IO.Directory]::GetFiles($place.Logs)) { [IO.File]::Delete($f) }

    $two = @((& $card 'AMD Radeon(TM) 780M Graphics' 16000), (& $card 'NVIDIA GeForce RTX 4060 Laptop GPU' 8188))
    Test-That ((Select-NativeCard (& $pcOf @{ Cards = $two })).Name -like '*4060*' -and (& $judge @{ Cards = $two }) -ceq '|') 'of two cards in a laptop it takes NVIDIA''s'
    $soft = & $judge @{ SmartApp = $true; Build = 19045; Cards = @((& $card 'NVIDIA GeForce RTX 4070' 12000 '32.0.15.7270')); CommitMB = [int64]20000; Slow = @('E:'); Hags = 'off'; OnBattery = $true } @{ Short = $null; Tight = @{ Drive = 'C:'; NeedMB = 9000; FreeMB = 7000 } }
    Test-That ($soft -ceq '|smartapp,driver,memory,page,slow,hags,battery') "what only may go wrong is asked, not forbidden ($soft)"
    $old = @((& $card 'NVIDIA GeForce RTX 3060' 12000 '32.0.15.7270')); $gtx = @((& $card 'NVIDIA GeForce GTX 1660' 5991 '32.0.15.7270'))
    $soft = @((& $judge @{ Dlss = $false }), (& $judge @{ Cards = $old }), (& $judge @{ Cards = $old; Dlss = $false }), (& $judge @{ Cards = $old; Build = 19045 }), (& $judge @{ Cards = $gtx; Dlss = $false })) -join ' '
    Test-That ($soft -ceq '|dlss |dlss_driver |dlss |driver |') "DLSS without its files or with an old driver is said once, and only to a card that has it ($soft)"
    Test-That ((& $judge @{ Hags = 'off'; Cards = @((& $card 'NVIDIA GeForce RTX 3060' 12000)) }) -ceq '|' -and (& $judge @{ Hags = 'off'; Cards = @((& $card 'NVIDIA GeForce RTX 4060' 8188)) }) -ceq '|') 'and only where it matters'

    $shut = { param([hashtable]$with) "$((Get-NativeClosed (& $pcOf $with)).Key)" }
    $said = @((& $shut @{}), (& $shut @{ Avx2 = 'no' }), (& $shut @{ Build = 18363 }), (& $shut @{ Cards = @((& $card 'AMD Radeon RX 5700 XT' 8176)) }), (& $shut @{ Cards = @((& $card 'NVIDIA GeForce RTX 3060' 12000 '31.0.15.2824')) }), (& $shut @{ Cards = @() }), (& $shut @{ Cards = $two })) -join ','
    Test-That ($said -ceq ',no_avx2,pc_windows,pc_old_radeon,,,') "closed only for what no driver and no setting cures ($said)"
    Test-That ((Get-EngineChoice @{}) -eq 'classic' -and (Get-EngineChoice @{ XIAOHU_ENGINE = '' }) -eq 'classic' -and (Get-EngineChoice @{ XIAOHU_ENGINE = 'something' }) -eq 'classic' -and (Get-EngineToStart @{} $repo) -eq 'classic') 'Classic is the engine for everybody who has chosen nothing, Native lying beside it or not'

    $soft = @((& $judge @{ CommitMB = [int64]31800; PageDrives = @() }), (& $judge @{ CommitMB = [int64]31800 }), (& $judge @{ CommitMB = [int64]64000; PageDrives = @() }), (& $judge @{ CommitMB = [int64]0; PageDrives = @() }), (& $judge @{ Microcode = 'old microcode' })) -join ' '
    Test-That ($soft -ceq '|memory | | | |microcode') "no page file at all is told with 32 GB too, and an Intel processor's old microcode ($soft)"
    Test-That ((& $judge @{ Cards = @((& $card 'NVIDIA GeForce RTX 3060' 12000 '31.0.15.3179')) }).Contains((& $begins 'pc_driver')) -and (& $judge @{ Cards = @((& $card 'NVIDIA GeForce RTX 3060' 12000 '31.0.15.3598')); Build = 19045 }) -ceq '|driver') 'a driver Native cannot start with stops it, with the reason'

    # ---- Room on every drive ----
    $far = @{ Data = 'E:\n\data'; Cache = 'E:\n\cache' }
    $none = & $pcOf @{ CommitNowMB = [int64]20000; PageDrives = @('C:\') }
    $r = Get-NativeRoom 'D:\app\target\native\xiaohu-native.exe' $far $none @{ 'C:' = 30000; 'D:' = 30000; 'E:' = 30000 } 'C:\Users\x\AppData\Local'
    Test-That ($r.Needs['D:'] -eq 3072 -and $r.Needs['E:'] -eq 7168 -and $r.Needs['C:'] -eq 5120 -and -not $r.Short -and -not $r.Tight) "each drive is asked for its own part ($(@($r.Needs.Keys | Sort-Object | ForEach-Object { "$_ $($r.Needs[$_])" }) -join ', '))"
    $r = Get-NativeRoom 'D:\app\target\native\xiaohu-native.exe' $far $none @{ 'C:' = 4000; 'D:' = 30000; 'E:' = 30000 } 'C:\Users\x\AppData\Local'
    Test-That ($r.Short.Drive -eq 'C:' -and $r.Short.NeedMB -eq 5120) 'the drive of Windows may be the full one'
    $r = Get-NativeRoom 'D:\app\target\native\xiaohu-native.exe' $far $none @{ 'C:' = 9000; 'D:' = 30000; 'E:' = 18000 } 'C:\Users\x\AppData\Local'
    Test-That (-not $r.Short -and $r.Tight.Drive -eq 'C:' -and $r.Tight.NeedMB -eq 5120 + 12768) "a page file that grows is counted, and only asked about ($($r.Tight.NeedMB))"

    # ---- What a card and its memory get ----
    $line = { param($mode, $mb, $ram = 32000, $name = '') Get-NativePlayLine $mode 'medium' $mb $ram $name }
    $six = & $line '1' 5991; $eight = & $line '1' 8151; $ten = & $line '1' 10240; $twelve = & $line '1' 12000
    Test-That ($six -ceq 'console=series-s;resolution=1920x1080;upscaler_mode=performance;frame_generation=off;ray_tracing=off;launcher_card6_profile=1') "6 GB ($six)"
    Test-That ($eight -ceq 'console=series-s;resolution=1920x1080;upscaler_mode=balanced;frame_generation=2x;ray_tracing=off' -and $ten -like 'console=series-x;*;ray_tracing=off' -and $twelve -ceq (Get-NativePlayLine '1' 'medium')) "8, 10 and 12 GB ($eight)"
    Test-That ((& $line '3' 12000 16000) -like '*;launcher_ram16_profile=1' -and (& $line '3' 12000 32000 'NVIDIA GeForce RTX 4070') -like '*;env_adapter=NVIDIA GeForce RTX 4070' -and (& $line '3' 12000 32000 'a;b=c') -notmatch 'env_adapter') 'and what 16 GB of memory and a second card need'
    Test-That (@('1', '3', '7', '16' | Where-Object { (& $line $_ 5991 16000 'X') -match 'dstorage|texture_store' }).Count -eq 0) 'unpacked textures on disk are the player''s to turn on: nothing is said of them'
    $models = @('NVIDIA GeForce RTX 2060', 'NVIDIA GeForce RTX 2080 Ti', 'NVIDIA GeForce RTX 3050', 'NVIDIA GeForce RTX 3060 Ti', 'NVIDIA GeForce RTX 3070', 'NVIDIA GeForce RTX 3070 Laptop GPU', 'NVIDIA GeForce RTX 3080', 'NVIDIA GeForce RTX 4070', 'NVIDIA GeForce RTX 5060', 'NVIDIA RTX 2000 Ada Generation', 'NVIDIA GeForce GTX 1660', 'AMD Radeon RX 6700 XT' | ForEach-Object { $x = Get-NativeDlssModel $_; if ($x) { $x } else { '-' } }) -join ''
    Test-That ($models -ceq 'eeeekek-----' -and (Get-NativePlayLine '1' 'medium' 12000 32000 '' 'k') -like '*;dlss_preset=k' -and (Get-NativePlayLine '1' 'medium' 12000 32000) -notmatch 'dlss_preset') "DLSS's model by the card, as in Classic ($models)"
    if ([IO.File]::Exists($real)) {
        $rows = @("$(& $line '16' 5991 16000 'X');dlss_preset=e" -split ';' | ForEach-Object { ($_ -split '=')[0] })
        $lost = @($rows | Where-Object { -not $every.ContainsKey($_) -and -not $every.ContainsKey("env_$_") })
        Test-That ($lost.Count -eq 0) "every word of the line is a row of the table ($($lost -join ', '))"
    }
    Test-That ((Test-NativeModeCut '1' 8151) -and -not (Test-NativeModeCut '3' 8151) -and -not (Test-NativeModeCut '1' 12000) -and -not (Test-NativeModeCut '1' 0)) 'the player is told only where he gets less than he chose'
    Test-That ((Test-NativeFgCut '3' 8151) -and (Test-NativeFgCut '7' 6144) -and (Test-NativeFgCut '1' 8151) -and -not (Test-NativeFgCut '2' 8151) -and -not (Test-NativeFgCut '16' 8151) -and -not (Test-NativeFgCut '3' 12282) -and -not (Test-NativeFgCut '3' 0) -and -not (Test-NativeFgCut '3' 8176 $true)) 'and that a small card starts without the generated frames the mode names'

    # Who has chosen the upscaler's quality before the page: Native's menu, the file of the lines, Classic's menu.
    $kp = @{ Title = (Join-Path $root 'kept\title'); ClassicIni = (Join-Path $root 'kept\classic.ini') }
    $said = @("[$(Get-NativeKeptScale @{} $kp)]"); Put $kp.ClassicIni "[picture]`r`nupscaler_mode = performance`r`nupscaler_mode = quality ; mine`r`n"
    $said += Get-NativeKeptScale @{} $kp; $said += Get-NativeKeptScale @{ XIAOHU_UPSCALER_SCALE = '0.6' } $kp; $said += Get-NativeKeptScale @{ XIAOHU_UPSCALER_SCALE = '' } $kp
    Put "$($kp.Title)\settings.ini" "upscaler_mode = balanced`r`n"; $said += Get-NativeKeptScale @{ XIAOHU_UPSCALER_SCALE = '0.6' } $kp
    Put "$($kp.Title)\settings.ini" "upscaler_mode = default`r`n"; $said += Get-NativeKeptScale @{} $kp
    Put $kp.ClassicIni "upscaler_mode = default`r`n"; $said += "[$(Get-NativeKeptScale @{} $kp)]"
    Test-That (($said -join ' ') -ceq '[] quality 0.6 quality balanced quality []') "what the player chose by name before the page is known ($($said -join ' '))"

    # What holds the game's own frames under 60 at the next start, whatever the card can do: screen, frame generation, a limit of the player's.
    $up = @{ Title = (Join-Path $root 'under\title'); ClassicIni = (Join-Path $root 'under\classic.ini') }
    $under = { param($mode, $hz, $mb = 12282, $menu = @{}) $u = Get-NativeUnderSixty $mode $hz $mb $menu $up; if ($u) { "$($u.By):$($u.Hz)/$($u.Times)=$($u.Fps)" } else { '-' } }
    $said = @((& $under '3' 60), (& $under '1' 59), (& $under '9' 75), (& $under '3' 100), (& $under '3' 119), (& $under '3' 144), (& $under '2' 60), (& $under '16' 60), (& $under '5' 60), (& $under '3' 0), (& $under '3' 60 8151)) -join ' '
    Test-That ($said -ceq 'screen:60/2=30 screen:60/2=30 screen:75/2=37 screen:100/2=50 - - - - - - -') "frame generation 2x leaves half the screen's rate, and a mode or a card without it all ($said)"
    $said = @((& $under '3' 144 12282 @{ VICTORY_MENU_FRAMEGEN = '4' }), (& $under '3' 60 8151 @{ XIAOHU_FRAME_GENERATION = '2x' }), (& $under '3' 60 12282 @{ VICTORY_MENU_FRAMEGEN = '0' }), (& $under '3' 60 12282 @{ XIAOHU_UPSCALER = 'off' }), (& $under '3' 60 12282 @{ VICTORY_FRAMEGEN = '1' }),
        (& $under '2' 240 12282 @{ VICTORY_MENU_FPS = '30' }), (& $under '3' 60 12282 @{ VICTORY_MENU_FPS = '60' }), (& $under '3' 60 12282 @{ XIAOHU_FRAME_RATE = 'uncapped' })) -join ' '
    Put "$($up.Title)\settings.ini" "frame_generation = off`r`n"; $said += " $(& $under '3' 60)"; Put "$($up.Title)\settings.ini" "frame_rate = 45`r`n"; $said += " $(& $under '3' 60 12282 @{ VICTORY_MENU_FPS = '60' })"
    Test-That ($said -ceq 'screen:144/4=36 screen:60/2=30 - - - cap:240/0=30 - - - cap:60/0=45') "what the player chose goes before the mode, Native's own menu first ($said)"

    # So the size of the picture, by all its names.
    $kp = @{ Title = (Join-Path $root 'kept2\title'); ClassicIni = (Join-Path $root 'kept2\classic.ini') }
    $said = @("[$(Get-NativeKeptSize @{ XIAOHU_UPSCALER_SCALE = '0.6' } $kp)]"); Put $kp.ClassicIni "[picture]`r`nupscaler_mode = quality`r`nresolution = 2560x1440`r`n"
    $said += Get-NativeKeptSize @{} $kp; $said += Get-NativeKeptSize @{ VICTORY_NATIVE_SIZE = '1920x1080' } $kp; $said += Get-NativeKeptSize @{ XIAOHU_SETTING_RESOLUTION = '3440x1440' } $kp
    Put "$($kp.Title)\settings.ini" "resolution = 3840x2160`r`n"; $said += Get-NativeKeptSize @{ XIAOHU_RESOLUTION = '1080p' } $kp
    Test-That (($said -join ' ') -ceq '[] 2560x1440 1920x1080 3440x1440 3840x2160') "a size the player has chosen is known, wherever it was ($($said -join ' '))"
    if ([IO.File]::Exists($real)) {
        $fsNames = @([regex]::Matches((@([IO.File]::ReadAllLines($real)) -match '^resolution \|')[0], '\b(?:XIAOHU|VICTORY)_[A-Z_]+') | ForEach-Object { $_.Value })
        $body = "${function:Get-NativeKeptSize}"; $lost = @($fsNames | Where-Object { -not $body.Contains("'$_'") })
        Test-That ($fsNames.Count -ge 6 -and $lost.Count -eq 0) "none of the names the table has for it is left out ($($lost -join ', '))"
    }

    # ---- The picture at a first start, by the card and the screen ----
    $fsOf = { param($name, $mb, [int[]]$at) $s = Get-NativeFirstSize $name $mb $at[0] $at[1]; if ($s) { $s } else { '-' } }
    $screens = @(@(1920, 1080), @(2560, 1080), @(2560, 1440), @(3440, 1440), @(3840, 1600), @(2560, 1600), @(2880, 1800), @(3840, 2160), @(3840, 1080), @(5120, 1440), @(5120, 2160), @(1440, 2560), @(0, 0))
    $fsRow = { param($name, $mb) @($screens | ForEach-Object { & $fsOf $name $mb $_ }) -join ' ' }
    $mid = '- - 2560x1440 2560x1440 2560x1440 2560x1440 2560x1440 2560x1440 - - 2560x1440 - -'
    $top = '- - 2560x1440 2560x1440 2560x1440 2560x1440 2560x1440 3840x2160 - 2560x1440 2560x1440 - -'
    $fsNone = '- - - - - - - - - - - - -'
    foreach ($case in @(
            @('NVIDIA GeForce RTX 5080', 15977, $mid), @('NVIDIA GeForce RTX 5070 Ti', 15922, $mid), @('NVIDIA GeForce RTX 4080 SUPER', 16376, $mid), @('NVIDIA GeForce RTX 4070 Ti SUPER', 16376, $mid),
            @('NVIDIA GeForce RTX 3090', 24576, $mid), @('NVIDIA GeForce RTX 3090 Ti', 24564, $mid), @('NVIDIA GeForce RTX 4090 Laptop GPU', 16376, $mid), @('NVIDIA GeForce RTX 5090 Laptop GPU', 24463, $mid),
            @('NVIDIA GeForce RTX 4090', 24564, $top), @('NVIDIA GeForce RTX 5090', 32607, $top),
            # Full at 1080 lines already, or too slow for its memory, or measured by nobody.
            @('NVIDIA GeForce RTX 4070', 12282, $fsNone), @('NVIDIA GeForce RTX 5070', 12227, $fsNone), @('NVIDIA GeForce RTX 4070 Ti', 12282, $fsNone), @('NVIDIA GeForce RTX 5070 Ti Laptop GPU', 12227, $fsNone), @('NVIDIA GeForce RTX 3080', 10240, $fsNone),
            @('NVIDIA GeForce RTX 4060 Ti', 16380, $fsNone), @('NVIDIA GeForce RTX 5060 Ti', 16311, $fsNone), @('NVIDIA GeForce RTX 5060', 8151, $fsNone), @('NVIDIA RTX A4000', 16376, $fsNone), @('AMD Radeon RX 9070 XT', 16304, $fsNone), @('', 0, $fsNone))) {
        $got = & $fsRow $case[0] $case[1]
        Test-That ($got -ceq $case[2]) "the first picture with $($case[0]) $($case[1]) ($got)"
    }
    # Only where nobody chose: the mode the launcher picks for these cards has it, no other mode does, and all else in the line stays.
    $plain = Get-NativePlayLine '9' 'medium' 15977 32000; $more = Get-NativePlayLine '9' 'medium' 15977 32000 -Size '2560x1440'
    Test-That ($plain -like 'console=series-x;resolution=1920x1080;upscaler_mode=balanced;*' -and $more -ceq $plain.Replace('1920x1080', '2560x1440')) "a larger picture, and nothing else ($more)"
    $fsOther = @(foreach ($m in '1', '2', '3', '4', '5', '6', '7', '16') { if ((Get-NativePlayLine $m 'high' 15977 32000 -Size '3840x2160') -cne (Get-NativePlayLine $m 'high' 15977 32000)) { $m } })
    Test-That ($fsOther.Count -eq 0 -and (Get-NativePlayLine '9' 'medium' 8151 32000 -Size '2560x1440') -like '*;resolution=1920x1080;*') "a mode with a size of its own keeps it, and a small card 1080 lines ($($fsOther -join ', '))"
    $fsWide = @{ W = 3440; H = 1440 }
    $note = { param($mode, $chosen, $kept, $name, $mb, $screen = $fsWide) $n = Get-NativeSizeNote $mode $chosen $kept $name $mb $screen; if ($n) { "$($n.Key):$($n.With -join 'x')" } else { '-' } }
    $said = @((& $note '9' $false '' 'NVIDIA GeForce RTX 5080' 15977), (& $note '9' $false '' 'NVIDIA GeForce RTX 4090' 24564 @{ W = 3840; H = 2160 }), (& $note '3' $false '' 'NVIDIA GeForce RTX 4070' 12282), (& $note '9' $false '' 'NVIDIA GeForce RTX 4060 Ti' 16380),
        (& $note '9' $true '' 'NVIDIA GeForce RTX 5080' 15977), (& $note '3' $false '3440x1440' 'NVIDIA GeForce RTX 4070' 12282), (& $note '3' $false '' 'NVIDIA GeForce RTX 5060' 8151), (& $note '1' $false '' 'NVIDIA GeForce RTX 4070' 12282), (& $note '3' $false '' 'NVIDIA GeForce RTX 4070' 12282 @{ W = 1920; H = 1080 }), (& $note '3' $false '' '' 0)) -join ' '
    Test-That ($said -ceq 'size_larger:1440p size_larger:2160p size_smaller:3440x1440 size_smaller:3440x1440 - - - - - -') "the Play page says so, and tells a wide screen on a smaller card where to raise it ($said)"
    $s = Get-NativeScreen
    Test-That ($s.W -ge 0 -and $s.H -ge 0 -and ($s.W -gt 0) -eq ($s.H -gt 0)) "this screen is $($s.W)x$($s.H)"

    # ---- A build that took the PC down ----
    $lg = Join-Path $root 'build logs'; $down = { $true }; $up = { $false }; $end = { param($w) "2026-12-29 01:00:00 start: scope=all`r`n2026-12-29 01:05:00 end: outcome=$w; exit_code=0`r`n" }
    $ask = { param($d) "$(Test-BuildTookPcDown $lg $d)" }
    $got = @((& $ask $down)); Put "$lg\shader-build-20261229-010000.log" "2026-12-29 01:00:00 start: scope=all`r`n2026-12-29 01:04:00 progress: step=2; done=7198/84607"
    $got += (& $ask $down); $got += (& $ask $up); Put "$lg\shader-build-20261229-020000.log" (& $end 'cancelled'); $got += (& $ask $down)
    Put "$lg\shader-build-20261229-030000.log" (& $end 'finished'); $got += (& $ask $down); Put "$lg\shader-build-20261229-040000.log" ("`0" * 300); $got += (& $ask $down); Put "$lg\shader-build-20261229-050000.log" (& $end 'failed'); $got += (& $ask $down)
    Test-That (($got -join ',') -ceq 'False,True,False,True,False,True,True') "only a build without an end behind which the PC went down counts, until one has finished ($($got -join ','))"
    $names = 'XIAOHU_WORKERS_BY_LAUNCHER', 'XIAOHU_PIPELINE_WORKERS', 'VICTORY_PIPELINE_WORKERS', 'XIAOHU_PRELOAD_THREADS', 'VICTORY_PRELOAD_THREADS', 'XIAOHU_PRELOAD_CPU', 'VICTORY_PRELOAD_CPU', 'XIAOHU_NATIVE_PRELOAD_JOBS'; $was4 = @{}; foreach ($n in $names) { $was4[$n] = [Environment]::GetEnvironmentVariable($n); Remove-Item "Env:$n" -ErrorAction SilentlyContinue }
    try {
        $few = Get-GentleThreads; $gm = @{ XIAOHU_DATA_DIR = "$root\gentle" }; $go = { param($m, $d = $down) Get-GentleBuild $lg $m $repo $d }
        $got = @((& $go $gm), (& $go $gm $up), (& $go @{ XIAOHU_DATA_DIR = "$root\gentle"; XIAOHU_PRELOAD_THREADS = '6' }))
        $env:VICTORY_PIPELINE_WORKERS = '12'; $got += (& $go $gm); $env:XIAOHU_WORKERS_BY_LAUNCHER = '1'; $got += (& $go $gm)
        Put "$root\gentle\7952987A\settings.ini" "[xiaohu]`r`npreload_threads = default`r`n"; $got += (& $go $gm); Put "$root\gentle\7952987A\settings.ini" "[xiaohu]`r`npreload_threads = 8`r`n"; $got += (& $go $gm)
        Test-That (($got -join ',') -ceq "$few,0,0,0,$few,$few,0" -and ((2, 8, 12, 16, 64 | ForEach-Object { Get-GentleThreads $_ }) -join ',') -ceq '2,2,3,4,4') "a gentle build has 2 to 4 threads, and a number the player named stays ($($got -join ','))"
        $w = Enter-GentleBuild 3; $in = "$env:XIAOHU_PIPELINE_WORKERS/$env:VICTORY_PIPELINE_WORKERS/$env:XIAOHU_WORKERS_BY_LAUNCHER"; Exit-GentleBuild $w
        Test-That ($in -ceq '3/12/0' -and -not (Test-Path Env:XIAOHU_PIPELINE_WORKERS) -and $env:XIAOHU_WORKERS_BY_LAUNCHER -ceq '1' -and $env:VICTORY_PIPELINE_WORKERS -ceq '12') "it counts for the build alone: before the game starts all is as it was ($in)"
        $np = @{ Title = "$root\gentle\native"; ClassicIni = '' }; $t0 = 'running 2026-12-29T01:00:00Z'; $ng = { param($mark, $m = @{}, $d = $down) Get-NativeGentleThreads $mark $m $np $d }
        $got = @((& $ng ''), (& $ng $t0), (& $ng $t0 @{} $up), (& $ng 'gentle 2026-12-29T01:00:00Z' @{} $up), (& $ng $t0 @{ XIAOHU_NATIVE_PRELOAD_JOBS = '6' }), (& $ng 'running x'))
        Put "$($np.Title)\settings.ini" "preload_workers = 6`r`n"; $got += (& $ng $t0)
        Test-That (($got -join ',') -ceq "0,$few,0,$few,0,0,0") "the same for Native's setup, by its mark ($($got -join ','))"
    } finally { Exit-GentleBuild $was4 }
    Test-That (-not (Test-PcWentDown (Get-Date).AddMinutes(-1))) 'Windows'' own log can be asked, and this PC has not gone down in the last minute'
    $q = Get-PrebuildOptionTexts @{ Minutes = 11 } @{ Minutes = 3 }
    Test-That ($q.AllDesc -match '\b11\b' -and $q.CommonDesc -match '\b3\b' -and $q.AllTitle -and $q.CommonTitle -and $q.AllTitle -cne $q.CommonTitle) "the question before playing has its minutes ($($q.CommonTitle): $($q.CommonDesc))"

    # ---- The game's files ----
    $gd = Join-Path $root 'game files'
    Put "$gd\game_scarlett_master.exe" ('x' * 1048580); Put "$gd\levels.rpf"
    $a = Get-NativeGameFiles $gd
    Put "$gd\shaders.rpf"; $b = Get-NativeGameFiles $gd
    Put "$gd\data\far\one.rpf"; [IO.File]::SetAttributes("$gd\data\far\one.rpf", [IO.FileAttributes]::Offline); $c = Get-NativeGameFiles $gd
    $d2 = Get-NativeGameFiles (Join-Path $root 'nowhere')
    Test-That ("$($a.State) $($a.Name) $($b.State) $($c.State) $($c.Name) $($d2.State)" -ceq 'incomplete shaders.rpf ok cloud one.rpf missing') "files that are missing, or only in the cloud, are seen ($($a.State) $($b.State) $($c.State) $($d2.State))"
    Put (Join-Path $root 'cpu\none.ps1') 'exit 3'; Put (Join-Path $root 'cpu\hangs.ps1') 'Start-Sleep -Seconds 60'
    $clock = [Diagnostics.Stopwatch]::StartNew(); $said = "$(Get-NativeCpuAnswer (Join-Path $root 'cpu\none.ps1'))/$(Get-NativeCpuAnswer (Join-Path $root 'cpu\hangs.ps1') 2)"
    Test-That ($said -ceq 'no/' -and $clock.Elapsed.TotalSeconds -lt 40) "a look at the processor that hangs is given up ($said, $([int]$clock.Elapsed.TotalSeconds) s)"
    # What stands for the whole of it here: it reads this PC without a fault.
    $read = Read-NativePc $repo $place $gd @{}
    Test-That ($read.Files.State -eq 'cloud' -and $read.Missing.Count -ge 2 -and $read.Build -gt 0 -and $read.Avx2 -in 'ok', 'no' -and $read.RamMB -gt 0) "this PC can be read ($($read.Avx2), build $($read.Build), $(@($read.Cards).Count) cards, $($read.RamMB) MB)"

    # ---- NVIDIA's room for shaders, and a virus scanner ----
    $h1 = ConvertFrom-NativeHeap 'nxiaohu.exe: profile "Metrologic X4Metrolog", matched application "x*metrolog.exe", shader heap not set (512 MiB)'
    $h2 = ConvertFrom-NativeHeap "victory.exe: in no profile`nnxiaohu.exe: in no profile, shader heap not set"
    $h3 = ConvertFrom-NativeHeap 'nxiaohu.exe: profile "Some Game", matched application "nxiaohu.exe", shader heap 2048 MiB'
    $h4 = ConvertFrom-NativeHeap 'nvapi64.dll is not here'
    Test-That ($h1.Low -and $h1.ByChance -and -not $h1.Ours -and $h2.Low -and $h2.Ours -and $h3.Checked -and -not $h3.Low -and -not $h3.ByChance -and -not $h4.Checked -and -not $h4.Low) "what the driver says of its program ($($h1.HeapMB) $($h1.Profile))"
    # The tool that sets it, with a stand-in for victory.exe that keeps what it is told in a file. It runs without an administrator:
    # only its own step for this program is taken out of it.
    $ast = [Management.Automation.Language.Parser]::ParseFile((Join-Path $scripts 'fix-nvidia-shader-heap.ps1'), [ref]$null, [ref]$null)
    $step = $ast.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Set-NativeHeap' }, $true).Extent.Text
    $fake = Join-Path $root 'fake\victory.ps1'
    Put $fake ('$at = Join-Path $PSScriptRoot "state.txt"; $has = @([IO.File]::ReadAllLines($at)); Add-Content -LiteralPath (Join-Path $PSScriptRoot "asked.txt") -Value ($args -join " ")' + "`n" +
        'if ($args -contains "--mb") { if ($has[2] -eq "deaf") { "refused"; return }; if ($has[1] -ne "ours" -and $args -notcontains "--allow-existing-profile") { "refused"; return }; $has[0] = $args[2]; [IO.File]::WriteAllLines($at, $has); return }' + "`n" +
        '$heap = if ($has[0] -eq "0") { "not set (512 MiB)" } else { "$($has[0]) MiB" }' + "`n" +
        'if ($has[3]) { $has[3] }' + "`n" +
        'switch ($has[1]) { "ours" { "nxiaohu.exe: in no profile, shader heap $heap" } "chance" { "nxiaohu.exe: profile `"X4`", matched application `"x*metrolog.exe`", shader heap $heap" } "other" { "nxiaohu.exe: profile `"Some Game`", matched application `"nxiaohu.exe`", shader heap $heap" } }')
    $tool = {
        param([string[]]$state, [int]$rc = 0, [bool]$allow = $false, [bool]$yes = $false)
        [IO.File]::WriteAllLines((Join-Path $root 'fake\state.txt'), $state); [IO.File]::Delete((Join-Path $root 'fake\asked.txt'))
        $r = & { param($victory, $MB, $rc, $AllowExistingProfile, $yes) function Confirm-OtherEntry($Rows) { $yes }; . ([scriptblock]::Create($step)); Set-NativeHeap $rc } $fake 2048 $rc $allow $yes 6>$null
        "$r/$([IO.File]::ReadAllLines((Join-Path $root 'fake\state.txt'))[0])/$(@([IO.File]::ReadAllLines((Join-Path $root 'fake\asked.txt')) | Where-Object { $_ -match '--mb' }).Count)"
    }
    $said = @((& $tool @('0', 'ours', '', '')), (& $tool @('0', 'chance', '', '')), (& $tool @('2048', 'chance', '', '')), (& $tool @('0', 'other', '', '')), (& $tool @('0', 'ours', 'deaf', '')), (& $tool @('0', 'ours', '', '') 3), (& $tool @('0', 'nobody', '', ''))) -join ' '
    Test-That ($said -ceq 'True/2048/1 False/0/0 True/2048/0 False/0/0 False/0/1 False/0/0 False/0/0') "an entry that is not ours is never changed, and it is set only where the driver says so afterwards ($said)"
    $said = @((& $tool @('0', 'other', '', '') 0 $true), (& $tool @('0', 'other', '', '') 0 $false $true), (& $tool @('0', 'other', '', '') 3 $false $true)) -join ' '
    Test-That ($said -ceq 'True/2048/1 True/2048/1 False/0/0') "another program's entry is changed with -AllowExistingProfile or after a Yes ($said)"
    # Why it did not come off, in a sentence, and no second question in the same version.
    $row = 'nxiaohu.exe: in no profile, shader heap not set (the driver''s 512 MiB), dxcache dir not set'
    $o1 = ConvertFrom-NativeHeap "victory.exe: profile `"The Culling`", matched application `"victory.exe`" (lookup `"C:\x\victory.exe`"), shader heap not set`n$row"
    $o2 = ConvertFrom-NativeHeap "victory.exe: profile `"Some Game`", matched application `"victory.exe`" (lookup `"C:\x\victory.exe`"), shader heap not set`n$row"
    $o3 = ConvertFrom-NativeHeap "victory.exe: profile `"The Culling`", matched application `"vic*.exe`" (lookup `"C:\x\victory.exe`"), shader heap not set`n$row"
    Test-That ($o1.Other -ceq '' -and $o2.Other -ceq 'Some Game' -and $o3.Other -ceq 'The Culling' -and $o1.Low -and $o1.Ours -and $o2.Ours) "NVIDIA's own entry for our name is told from another program's ($($o1.Other)|$($o2.Other)|$($o3.Other))"
    $o4 = ConvertFrom-NativeHeap "victory.exe: profile `"The Culling`", matched application `"victory.exe`" (lookup `"C:\x\victory.exe`"), shader heap not set`nxiaohu.exe: profile `"Some Game`", matched application `"xiaohu.exe`" (lookup `"xiaohu.exe`"), shader heap not set`n$row"
    $o5 = ConvertFrom-NativeHeap "custom.exe: profile `"Some Game`", matched application `"custom.exe`" (lookup `"custom.exe`"), shader heap not set`n$row"
    $o6 = ConvertFrom-NativeHeap 'nxiaohu.exe: profile "Xiaohu (shader heap)", matched application "nxiaohu.exe" (lookup "nxiaohu.exe"), shader heap 1023.5 MiB (0x3FF80000)'
    Test-That ($o4.Other -ceq 'Some Game' -and $o5.Other -ceq 'Some Game' -and $o6.Checked -and $o6.HeapMB -eq 1023 -and $o6.Low -and -not (Test-NativeHeapAsk $o4) -and -not (Test-NativeHeapAsk $o2) -and (Test-NativeHeapAsk $o1)) 'where another program''s entry stands in the way of the tool nobody is asked for a permission that leads to nothing'
    $no = @{ Code = 1; Output = 'ERROR: Administrator elevation was canceled or failed: x' }; $four = @{ Code = 4; Output = '' }
    $w1 = Get-NativeHeapWhy $no $o1 'en'; $w2 = Get-NativeHeapWhy $null $o2 'en'; $w3 = Get-NativeHeapWhy $four $o1 'en'; $w4 = Get-NativeHeapWhy $null $null 'en'; $w5 = Get-NativeHeapWhy @{ Code = $null } $null 'en'
    Test-That ($w1.Contains($NativeEnglish.heap_why_no) -and $w2.Contains('"Some Game"') -and $w3.Contains('code 4') -and $w4.Contains('code -1') -and $w5.Contains('code -1') -and $w1.StartsWith($NativeEnglish.heap_failed) -and $w1.EndsWith($NativeEnglish.heap_later)) "why it could not be set is said ($w2)"
    $full = ConvertFrom-NativeHeap 'nxiaohu.exe: profile "Xiaohu (shader heap)", matched application "nxiaohu.exe", shader heap 2048 MiB'
    $kept = @((Get-NativeHeapKept '' $o1 $four '4.0.3'), (Get-NativeHeapKept '' $o1 $no '4.0.3'), (Get-NativeHeapKept '' $o2 @{ Code = 3 } '4.0.3'), (Get-NativeHeapKept 'failed 4.0.3' $full), (Get-NativeHeapKept 'no 4.0.3' $full), (Get-NativeHeapKept 'failed 4.0.3' $o1), (Get-NativeHeapKept '' $full $four '4.0.3')) -join '|'
    Test-That ($kept -ceq 'failed 4.0.3|||' + '|no 4.0.3|failed 4.0.3|') "a failed try is kept until the room is there; a No to Windows and an entry in the way are no failed try ($kept)"
    $names = [Management.Automation.Language.Parser]::ParseFile((Join-Path $scripts 'fix-nvidia-shader-heap.ps1'), [ref]$null, [ref]$null).Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Get-HeapNames' }, $true).Extent.Text
    . ([scriptblock]::Create($names))
    $said = @(((Get-HeapNames 'C:\a b\victory.exe' $true) -join ','), ((Get-HeapNames 'C:\a\Custom.exe' $true) -join ','), ((Get-HeapNames 'C:\a\xiaohu.exe' $false) -join ',')) -join ' '
    Test-That ($said -ceq 'victory.exe,xiaohu.exe,nxiaohu.exe victory.exe,xiaohu.exe,Custom.exe,nxiaohu.exe victory.exe,xiaohu.exe') "the driver is asked for every name the call writes for, a renamed program's too ($said)"
    $hint = { param($why) [bool](Get-NativeScannerHint $why $repo 'en') }
    Test-That ((& $hint 'writing: Access is denied. (os error 5)') -and (& $hint 'starting C:\a b\native\nxiaohu.exe: The system cannot find the file specified. (os error 2)') -and (& $hint 'starting C:\a b\native\xiaohu-native.exe: not found (os error 2)') -and (& $hint 'native         the game is running already') -and -not (& $hint 'reading C:\x.rpf: not found (os error 2)') -and -not (& $hint 'the disk is full (os error 112)') -and -not (& $hint 'os error 53')) 'a file a virus scanner took is said in words, other faults are not laid on it'

    # Under its new name and under the old one it is ours; a program of that name elsewhere is not.
    $dirs = @("$(Split-Path $exe -Parent)\native", (Join-Path $root 'elsewhere')); $made = @()
    foreach ($d in $dirs) { [void][IO.Directory]::CreateDirectory($d); foreach ($n in 'nxiaohu.exe', 'xiaohu-native.exe') { if ([IO.File]::Exists($exe)) { [IO.File]::Copy($exe, "$d\$n", $true) } } }
    $was3 = $env:XIAOHU_NATIVE_TEST; $env:XIAOHU_NATIVE_TEST = 'hangs'
    try {
        foreach ($d in $dirs) { foreach ($n in 'nxiaohu.exe', 'xiaohu-native.exe') { $made += [Diagnostics.Process]::Start((New-NativeStart "$d\$n" 'config' $place '')) } }
        $seen = @(); for ($i = 0; $i -lt 40 -and $seen.Count -lt 2; $i++) { Start-Sleep -Milliseconds 100; $seen = @(Get-NativeProcesses $exe) }
        Test-That ($seen.Count -eq 2 -and @($seen | Where-Object { $_.Id -in $made[0].Id, $made[1].Id -and -not $_.Starter }).Count -eq 2) "the game's program is known by its new name and by the old one, and only in our folder ($($seen.Count))"
    } finally { foreach ($p in $made) { Stop-NativeTree $p; [void]$p.WaitForExit(5000); $p.Dispose() }; [Environment]::SetEnvironmentVariable('XIAOHU_NATIVE_TEST', $was3) }
    [IO.File]::Delete("$($dirs[0])\nxiaohu.exe"); [IO.File]::Delete("$($dirs[0])\xiaohu-native.exe")

    # A slow start the player gives up: the note that the game runs goes with it, as the game cannot take it away. It stays where the game was over already,
    # where it is from the run before, and where nobody ended the game. A PowerShell stands in for the game: it holds "playing" as the game does.
    $givenUp = {
        param([bool]$Notes, [bool]$EndsItself, [bool]$End = $true)
        $at = Join-Path $root "given-up-$([guid]::NewGuid().ToString('N').Substring(0, 6))"; $note = "$at\$NativeRunsFile"; Put "$at\settings.ini" 'x'
        if (-not $Notes) { Put $note 'old'; [IO.File]::SetLastWriteTimeUtc($note, [DateTime]::UtcNow.AddMinutes(-5)) }
        $does = "`$f = New-Object IO.FileStream('$at\playing', 'OpenOrCreate', 'ReadWrite', 'None'); $(if ($Notes) { "[IO.File]::WriteAllText('$note', 'new'); " })[IO.File]::WriteAllText('$at\ready', ''); $(if (-not $EndsItself) { 'Start-Sleep -Seconds 60' })"
        $psi = New-Object Diagnostics.ProcessStartInfo((Get-Process -Id $PID).Path, "-NoProfile -EncodedCommand $([Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($does)))")
        $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
        $nat = @{ Exe = $exe; Place = @{ Title = $at }; Started = (Get-Date); Proc = $null }; $nat.Proc = [Diagnostics.Process]::Start($psi)
        try {
            for ($i = 0; $i -lt 200 -and -not [IO.File]::Exists("$at\ready"); $i++) { Start-Sleep -Milliseconds 100 }
            if ($EndsItself) { [void]$nat.Proc.WaitForExit(20000) }
            $held = [int](Test-NativePlaying $nat.Place)
            if ($End) { Stop-NativeGivenUp $nat }
            "$held$([int]$nat.Proc.HasExited)$([int][IO.File]::Exists($note))$([int][IO.File]::Exists("$at\settings.ini"))"
        } finally { Stop-NativeTree $nat.Proc; [void]$nat.Proc.WaitForExit(5000); $nat.Proc.Dispose() }
    }
    $said = @((& $givenUp $true $false), (& $givenUp $true $true), (& $givenUp $false $false), (& $givenUp $true $false $false)) -join ' '
    Test-That ($said -ceq '1101 0111 1111 1011') "a start that is given up leaves no note of a crash, and every other note stays ($said)"
    $runsRs = Join-Path $tree 'native\crates\xiaohu-native-pc\src\engine\threads_async.rs'
    if ([IO.File]::Exists($runsRs)) { Test-That ([IO.File]::ReadAllText($runsRs).Contains("const RUNS: &str = `"$NativeRunsFile`";")) 'the game calls that note so' }
    Test-That ([IO.File]::ReadAllText((Join-Path $scripts 'launcher-gui.ps1')).Contains('elseif ($script:Nat -and $script:NativeGiveUp) { Stop-NativeGivenUp $script:Nat }')) 'closing the window on a slow start gives it up so'
    $free = ConvertFrom-NativeHeap "victory.exe: profile `"Xiaohu (shader heap)`", shader heap 2048 MiB`nnxiaohu.exe: in no profile, shader heap not set (the driver's 512 MiB), dxcache dir not set (driver default); lookup `"nxiaohu.exe`""
    Test-That ((Test-NativeHeapAsk $free) -and (Test-NativeHeapAsk $free 'yes') -and (Test-NativeHeapAsk $free 'no' '4.0.1') -and (Test-NativeHeapAsk $free 'no 4.0.1' '4.0.2') -and -not (Test-NativeHeapAsk $free 'no 4.0.1' '4.0.1') -and -not (Test-NativeHeapAsk $free 'no') -and -not (Test-NativeHeapAsk $free 'failed 4.0.2' '4.0.2') -and (Test-NativeHeapAsk $free 'failed 4.0.2' '4.0.3') -and -not (Test-NativeHeapAsk $h1) -and -not (Test-NativeHeapAsk $h3) -and -not (Test-NativeHeapAsk $h4) -and -not (Test-NativeHeapAsk $null)) 'with the driver''s own 512 MB the player is asked before the start, and a No is kept until the next version'
    Test-That ((Get-NativeScannerHint 'starting C:\a\nxiaohu.exe: blocked (os error 4551)' $repo 'en') -ceq $NativeEnglish.ask_smartapp) 'what Smart App Control stops is said by its name'
    Test-That ((& $hint 'starting the program that makes the pipelines: The system cannot find the file specified. (os error 2)') -and (& $hint 'failed: starting nxiaohu.exe, which makes the pipelines: The system cannot find the file specified. (os error 2)') -and -not (& $hint 'reading the list of pipelines: not found (os error 2)')) 'the game''s program gone before the pipelines: a scanner, in words'
    $NativeLanguage = 'en'; $sac = Get-NativeBlockedText (New-Object ComponentModel.Win32Exception(4551)); $gone = Get-NativeBlockedText (New-Object ComponentModel.Win32Exception(2)); $NativeLanguage = ''
    Test-That ($sac -ceq $NativeEnglish.ask_smartapp -and $gone.StartsWith($NativeEnglish.folder_unsure)) 'Smart App Control does not hide behind the folders'

    # ---- What a virus scanner holds, and what still works behind the game ----
    $held = Join-Path $root 'held one'; Put "$held\a.txt"
    $ps = [PowerShell]::Create(); [void]$ps.AddScript('param($f) $s = [IO.File]::Open($f, "Open", "Read", "None"); Start-Sleep -Milliseconds 900; $s.Dispose()').AddArgument("$held\a.txt"); $job = $ps.BeginInvoke()
    for ($i = 0; $i -lt 100; $i++) { try { [IO.File]::Open("$held\a.txt", 'Open', 'Read', 'None').Dispose(); Start-Sleep -Milliseconds 20 } catch { break } }
    $first = ''; try { [IO.Directory]::Move($held, "$held 2") } catch { $first = 'refused' }
    Move-NativeFolder $held "$held 2"; [void]$ps.EndInvoke($job); $ps.Dispose()
    $never = ''; $s2 = [IO.File]::Open("$held 2\a.txt", 'Open', 'Read', 'None'); try { Move-NativeFolder "$held 2" $held 3 } catch { $never = 'told' } finally { $s2.Dispose() }
    Test-That ($first -eq 'refused' -and [IO.File]::Exists("$held 2\a.txt") -and $never -eq 'told') 'a folder a scanner holds for a moment is renamed all the same; one that stays held is told'
    $lockFile = "$(Split-Path $exe -Parent)\native\preparing.lock"; $stopFile = "$(Split-Path $exe -Parent)\native\preparing.stop"
    Put $lockFile ''; [IO.File]::Delete($stopFile)
    $idle = "$(Test-NativeBackground $exe)/$(Wait-NativeBackground $exe)/$([IO.File]::Exists($stopFile))"
    $s2 = [IO.File]::Open($lockFile, 'Open', 'ReadWrite', 'None')
    try { $clock = [Diagnostics.Stopwatch]::StartNew(); $busy = "$(Test-NativeBackground $exe)/$(Wait-NativeBackground $exe 1)/$([IO.File]::Exists($stopFile))"; $took = $clock.Elapsed.TotalSeconds } finally { $s2.Dispose() }
    $pumps = @{ N = 0 }; $s2 = [IO.File]::Open($lockFile, 'Open', 'ReadWrite', 'None'); try { [void](Wait-NativeBackground $exe 1 { $pumps.N++ }) } finally { $s2.Dispose() }
    [IO.File]::SetAttributes($lockFile, [IO.FileAttributes]::ReadOnly); $only = Test-NativeBackground $exe; [IO.File]::SetAttributes($lockFile, [IO.FileAttributes]::Normal)
    Test-That ($pumps.N -ge 10 -and -not $only) "the window lives while it waits, and a file that is only read-only is held by nobody ($($pumps.N) $only)"
    [IO.File]::Delete($lockFile); [IO.File]::Delete($stopFile)
    Test-That ($idle -ceq 'False/True/False' -and $busy -ceq 'True/False/True' -and $took -lt 8) "what works behind a closed game is asked to stop and waited for, not for ever ($idle, $busy)"
    $a = Request-NativeSetupStop $exe @{ Label = 'native.step.programs' }; $b = [IO.File]::Exists($stopFile); $c = Request-NativeSetupStop $exe @{ Label = 'preload.step.build' }
    Test-That (-not $a -and -not $b -and $c -and [IO.File]::Exists($stopFile)) 'a setup that compiles is asked to end by itself'
    [IO.File]::Delete($stopFile)
    $sys = Join-Path $root 'sys32'; Put "$sys\VCRUNTIME140.dll"; Put "$sys\MSVCP140.dll"
    $some = @(Get-NativeMissingRuntime $sys) -join ','; Put "$sys\VCRUNTIME140_1.dll"
    Test-That ($some -ceq 'VCRUNTIME140_1.dll' -and -not @(Get-NativeMissingRuntime $sys).Count -and @(Get-NativeMissingRuntime (Join-Path $root 'none')).Count -eq 3) "only what Windows itself has counts as there ($some)"
    # The new saves are in their place, and the old folder cannot get its name: that is no failure.
    ${function:realMove} = ${function:Move-NativeFolder}
    try {
        ${function:Move-NativeFolder} = { param($From, $To, $Tries) if ($To -like '*.before-*') { throw 'held' }; realMove $From $To 1 }
        $k = New-Case 'aside held'
        Put-Save "$($k.Real)\$user\$(& $of 'SARC0001')\v3" 'SARC0001' 'one', 'b'
        $one = Copy-Case $k; $two = Copy-Case $k -Again
    } finally { ${function:Move-NativeFolder} = ${function:realMove} }
    Test-That ($one.State -eq 'copied' -and $two.State -eq 'copied' -and $two.Aside -like '*.swap-*') "new saves in place are never called failed ($($one.State) $($two.State) $($one.Why) $($two.Why))"

    # ---- Its logs, and the report ----
    Test-That ((Get-NativeLogBytes $place ([datetime]::MinValue)) -eq 0) 'no log yet'
    Test-That ((Get-NativeReason $place).Log -eq '' -and @(Get-NativeReportLines @{} $repo).Count -eq 0) 'never used: the report says nothing of it'
    $log = "$($place.Logs)\xiaohu-play-20261228-120000-1-native.log"
    Put $log ("$([char]27)[32mINFO$([char]27)[0m card: AMD Radeon RX 6600`r`nINFO opening C:\Users\Bob Secret\Documents\x.bin`r`nWARN one thing`r`n" + ("INFO filler line`r`n" * 50) + "ERROR start: the game cannot start: no room for C:\Users\Bob Secret\y`r`nINFO gone`r`n")
    $size = (New-Object IO.FileInfo($log)).Length
    $hold = New-Object IO.FileStream($log, [IO.FileMode]::Append, [IO.FileAccess]::Write, [IO.FileShare]::ReadWrite)
    try { $hold.Write((New-Object byte[] 7), 0, 7); $hold.Flush(); $grown = Get-NativeLogBytes $place (Get-Date).AddMinutes(-1) } finally { $hold.SetLength($size); $hold.Dispose() }
    Test-That ($grown -eq $size + 7 -and (Get-NativeLogBytes $place (Get-Date).AddMinutes(5)) -eq 0) "a log that is being written is seen to grow ($size, $grown)"
    $r = Get-NativeReason $place (Get-Date).AddMinutes(-1)
    Test-That ($r.Why -like 'no room for *' -and $r.Log -eq $log) "the reason comes out of its log ($($r.Why))"
    $mark = { param($m) (Get-Date).AddMinutes($m).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ') }
    $b1 = Test-NativeStartBad (& $mark -5) $place
    Put $log "INFO fine`r`n"
    $b2 = Test-NativeStartBad (& $mark -5) $place; $b3 = Test-NativeStartBad (& $mark -1) $place; $b4 = Test-NativeStartBad 'nonsense' $place
    [IO.File]::SetLastWriteTime($log, (Get-Date).AddHours(-1)); $b5 = Test-NativeStartBad (& $mark -5) $place
    Test-That ($b1.Bad -and $b1.Why -and -not $b2.Bad -and $b3.Bad -and -not $b4.Bad -and $b5.Bad) 'the next launcher knows of a start that froze the PC, and not of one that ran'
    Test-That (@(Get-NativeReportLines @{ XIAOHU_ENGINE = 'classic' } $repo)[0] -like 'Engine:*Classic is chosen*' -and @(Get-NativeReportLines @{} $repo)[0] -like 'Engine:*none is chosen*' -and @(Get-NativeReportLines @{} $repo -Now (Get-Date).AddDays(20)).Count -eq 0) 'Classic is chosen and it ran lately: it is in the report, later not'
    $form = "WARN xiaohu_native_pc::render::nvidia: PC renderer: FORM NOT TAKEN: the driver does not take mesh 00000000000000a{0} with pixel 00000000000000b0 in the form for NVIDIA's cards, so the usual one runs: the card refuses it`r`n"
    $early = "WARN xiaohu_native_pc::render::nvidia: PC renderer: THE PACK LACKS PROGRAMS for XIAOHU_NATIVE_LEAVES, XIAOHU_NATIVE_WIDE_LOADS: those switches do nothing until it is made anew (delete render.pack)`r`n" +
        "WARN xiaohu_native_pc::render::broken: PC renderer: not compiled: 0123456789abcdef0123456789abcdef compute 00000000000000c0, in the form for NVIDIA's cards: the usual one runs`r`n" +
        "WARN xiaohu_native_pc::render::broken: PC renderer: not compiled: 1123456789abcdef0123456789abcdef mesh 00000000000000d0`r`n"
    $says = { @(Get-NativeReportLines @{} $repo | Where-Object { $_ -cmatch 'FORM NOT TAKEN by|^Native: +(?:THE PACK LACKS|not compiled)' }) }
    Put $log ($early + ($form -f 1) + ($form -f 1) + ("WARN another`r`n" * 20))
    $f1 = @(& $says)
    Test-That ($f1.Count -eq 4 -and $f1[3] -like '*by this driver: 1, mesh 00000000000000d0' -and $f1[0] -like '*runs: compute 00000000000000c0' -and $f1[1] -like '*runs: mesh 00000000000000a1 with pixel 00000000000000b0' -and $f1[2] -like '*LACKS PROGRAMS for XIAOHU_NATIVE_LEAVES, XIAOHU_NATIVE_WIDE_LOADS') "programs the driver did not take and switches without programs are named, though other warnings came after ($($f1 -join ' | '))"
    Put $log ($early + ("INFO filler line of a long log`r`n" * 50000) + (1..6 | ForEach-Object { $form -f $_ }))
    $f2 = @(& $says)
    Test-That ($f2.Count -eq 7 -and $f2[0] -like '*compute 00000000000000c0' -and $f2[4] -like '*: 7 in all' -and $f2[5] -like '*LACKS PROGRAMS*') "in a long log too, four of them and how many there are ($($f2 -join ' | '))"
    Put $log "INFO fine`r`n"
    Test-That (@(& $says).Count -eq 0) 'nothing of it where all of them were taken'
    # Crashes: what Windows has of our two programs alone, by names or by places, and the log of making the shaders.
    $evAt = [datetime]'2026-12-31 00:05'
    $ev = { param($Data) @{ At = $evAt; Xml = "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><EventData>$Data</EventData></Event>" } }
    $evNamed = "<Data Name='AppName'>{0}</Data><Data Name='ModuleName'>{1}</Data><Data Name='ExceptionCode'>c0000005</Data><Data Name='FaultingOffset'>00000000000012AB</Data>"
    $evPlain = -join ('nxiaohu.exe', '1', '2', 'xiaohu_native.dll', '4', '5', 'c0000409', '10' | ForEach-Object { "<Data>$_</Data>" })
    $c1 = @(Get-NativeCrashLines $evAt { param($Since) & $ev ($evNamed -f 'other.exe', 'other.exe'); & $ev ($evNamed -f 'xiaohu-native.exe', 'C:\Users\Bob Secret\some.dll'); & $ev $evPlain })
    Test-That ($c1.Count -eq 2 -and $c1[0] -ceq 'Native:    Windows: xiaohu-native.exe crashed 2026-12-31 00:05, 0xc0000005 in some.dll at 0x00000000000012ab' -and $c1[1] -ceq 'Native:    Windows: nxiaohu.exe crashed 2026-12-31 00:05, 0xc0000409 in xiaohu_native.dll at 0x10') "what Windows has of a crash is in the report ($($c1 -join ' | '))"
    Test-That (@(Get-NativeCrashLines $evAt { throw 'no such events' }).Count -eq 0) 'no events are no error'
    $mkLog = "$($place.Logs)\native-1-2-making.log"
    Put $mkLog "xiaohu-native  4.2.2 abc`n`nmaking render.pack`nprocessor Intel64 Family 6 Model 183 Stepping 1, GenuineIntel, 32 threads`nthread 000 0000000000000007 -----`ncrash 0xc0000005 in some.dll+0x12`n`ncrash 1 of making render.pack: exit code: 0xc0000005, at 40 %; 0xc0000005 in some.dll+0x12`n"
    $c2 = @(Get-NativeReportLines @{} $repo)
    Test-That (@($c2 -like 'Native:    making the shaders crashed, log of *').Count -eq 1 -and @($c2 -like '*crash 1 of making render.pack: *some.dll+0x12').Count -ge 1 -and @($c2 -like '*Model 183*').Count -ge 1) 'the log of a crash while the shaders were made is in the report'
    # What can be the cause: by the processor, only where crashes were the end, and never as a fact.
    $rpl = 'Intel64 Family 6 Model 183 Stepping 1'
    $cpuOld = @{ Name = 'Intel(R) Core(TM) i7-14700K'; Identifier = $rpl; Microcode = [int64]0x12B }; $cpuNew = @{ Name = $cpuOld.Name; Identifier = $rpl; Microcode = [int64]0x12F }
    $cpuBlind = @{ Name = '13th Gen Intel(R) Core(TM) i9-13900KF'; Identifier = $rpl; Microcode = [int64]0 }
    $cpuOther = @{ Name = 'AMD Ryzen 7 5800X 8-Core Processor'; Identifier = 'AMD64 Family 25 Model 33 Stepping 2'; Microcode = [int64]0x0A20120E }
    $cpuLaptop = @{ Name = 'Intel(R) Core(TM) i9-14900HX'; Identifier = $rpl; Microcode = [int64]0x11D }
    $whyMake = "making the game's shaders (render.pack) crashed 8 times, now with exit code: 0xc0000005. What was made is kept."
    $whyDriver = 'the program that makes the pipelines crashed 5 times, now with exit code: 0xc0000005; it is not started again.'
    $a1 = @(foreach ($c in $cpuOld, $cpuNew, $cpuBlind, $cpuOther, $cpuLaptop) { foreach ($w in $whyMake, $whyDriver) { $t = Get-NativeCrashAdvice $w $c 'en'; @('crash_worn', 'crash_memory' | Where-Object { $t -ceq $NativeEnglish[$_] }) + @(if ($t -and $t -ceq (Get-IntelMicrocodeAdvice $c.Name $c.Identifier $c.Microcode)) { 'old' }) + @(if (-not $t) { '-' }) } })
    Test-That (($a1 -join ',') -ceq 'old,old,crash_worn,crash_worn,crash_worn,crash_worn,crash_memory,-,crash_memory,-') "advice after crashes goes by the processor ($($a1 -join ','))"
    $a2 = @(foreach ($w in '', 'the files were not made: no room', "there was not enough memory (RAM and page file) to make the game's shaders (render.pack).", 'the game ended while starting: exit code: 0xc0000005') { Get-NativeCrashAdvice $w $cpuNew 'en' }) -join ''
    Test-That ($a2 -ceq '' -and $NativeEnglish.crash_worn -match 'cannot tell') 'no such advice for any other end, and it does not call the processor broken'
    $packAt = "$repo\target\native\native\render.pack"
    $packWas = [IO.File]::Exists($packAt)
    if (-not $packWas) { Put $packAt 'XNATIVE2' }
    $packTime = [IO.File]::GetLastWriteTime($packAt)
    $has = { @(Get-NativeReportLines @{} $repo -Cpu $cpuNew -ReadCrashes { @() } | Where-Object { $_ -match "microcode 0x12F$|Intel's support" }).Count }
    [IO.File]::SetLastWriteTime($packAt, (Get-Date).AddDays(-1)); $a3 = @(& $has)
    $a4 = @(Get-NativeReportLines @{} $repo -Cpu $cpuNew -ReadCrashes { @() } | Where-Object { $_.Length -gt 215 }).Count
    [IO.File]::SetLastWriteTime($packAt, (Get-Date).AddMinutes(1)); $a3 += & $has
    [IO.File]::SetLastWriteTime($packAt, (Get-Date).AddDays(-1)); [IO.File]::AppendAllText($mkLog, "then render.pack was made`n"); $a3 += & $has
    if ($packWas) { [IO.File]::SetLastWriteTime($packAt, $packTime) } else { [IO.File]::Delete($packAt) }
    Test-That (($a3 -join ',') -ceq '2,0,0' -and $a4 -eq 0) "the report has it only where crashes were the end and nothing was made since ($($a3 -join ','), $a4 too long)"
    $seen = @(foreach ($f in [IO.Directory]::GetFiles("$tree\locales", '*.json')) {
            $m = ([IO.File]::ReadAllText($f, [Text.Encoding]::UTF8) | ConvertFrom-Json).messages
            $o = $m.'launcher.native.crash_microcode'; $w = $m.'launcher.native.crash_worn'
            if ($o -notlike '*{0}*' -or $o -notlike '*{1}*' -or $w -notlike '*Intel Default Settings*' -or $w -notlike '*XMP*' -or -not $m.'launcher.native.crash_memory') { [IO.Path]::GetFileName($f) }
        })
    Test-That ($seen.Count -eq 0) "every language has the advice whole ($($seen -join ' '))"
    [IO.File]::Delete($mkLog)
    # Scattered in-play crashes (distinct offsets or illegal instruction) on 13th/14th-gen desktop Intel emit processor+advice in REPORT; same-offset or single 0xc0000005 stay quiet.
    $evAt2 = [datetime]'2027-01-02 10:00'
    $mkEv = { param($mod, $code, $off) @{ At = $evAt2; Xml = "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><EventData><Data Name='AppName'>nxiaohu.exe</Data><Data Name='ModuleName'>$mod</Data><Data Name='ExceptionCode'>$code</Data><Data Name='FaultingOffset'>$off</Data></EventData></Event>" } }
    $sc1 = @(Get-NativeReportLines @{ XIAOHU_ENGINE = 'native' } $repo 45 $evAt2 $cpuNew { param($s) & $mkEv 'nxiaohu.exe' 'c0000005' '1111'; & $mkEv 'ntdll.dll' 'c0000005' '2222' } | Where-Object { $_ -match "microcode 0x12F$|Intel's support" }).Count
    $scSame = @(Get-NativeReportLines @{ XIAOHU_ENGINE = 'native' } $repo 45 $evAt2 $cpuNew { param($s) & $mkEv 'nvwgf2umx.dll' 'c0000005' '460b97'; & $mkEv 'nvwgf2umx.dll' 'c0000005' '460b97' } | Where-Object { $_ -match "microcode 0x12F$|Intel's support" }).Count
    $scOne = @(Get-NativeReportLines @{ XIAOHU_ENGINE = 'native' } $repo 45 $evAt2 $cpuNew { param($s) & $mkEv 'nvwgf2umx.dll' 'c0000005' '460b97' } | Where-Object { $_ -match "microcode 0x12F$|Intel's support" }).Count
    $scIll = @(Get-NativeReportLines @{ XIAOHU_ENGINE = 'native' } $repo 45 $evAt2 $cpuOld { param($s) & $mkEv 'nxiaohu.exe' 'c000001d' '5af751' } | Where-Object { $_ -match 'microcode 0x12B$|0x12F' }).Count
    Test-That ("$sc1,$scSame,$scOne,$scIll" -ceq '2,0,0,2') "scattered in-play crashes on 13th/14th-gen desktop Intel trigger REPORT advice, single/same-offset stay quiet ($sc1,$scSame,$scOne,$scIll)"
    # seeded-from.txt: header above > 4 KB of checksums is still read; missing date/count leaves the line out.
    $seedFile = Join-Path $place.Title 'seeded-from.txt'
    $bigSums = (1..120 | ForEach-Object { ('0' * 64) + "  saves\0009000000000001\slot_$_\v1\blob" }) -join "`r`n"
    Put $seedFile ("# header`r`ncopied=2026-12-28T12:00:00Z`r`nfrom=classic`r`nsaves=3`r`nleft_out=1`r`n" + $bigSums + "`r`n")
    Test-That ((@(Get-NativeReportLines @{} $repo) -contains 'Native:    3 saves copied at 2026-12-28T12:00:00Z, 1 left out')) 'a long seeded-from.txt still has its header read'
    Put $seedFile "# no fields yet`r`nfrom=classic`r`n"
    Test-That (-not (@(Get-NativeReportLines @{} $repo) -like '*saves copied*')) 'seeded-from.txt without count or date leaves the line out'
    Put $seedFile "saves=2`r`n"
    Test-That ((Format-NativeSeedLine $seedFile) -ceq 'Native:    2 saves copied') 'seeded-from.txt with count alone has no empty date or left out'
    Put $seedFile "copied=2026-12-28T12:00:00Z`r`n"
    Test-That ((Format-NativeSeedLine $seedFile) -ceq 'Native:    saves copied at 2026-12-28T12:00:00Z') 'seeded-from.txt with date alone has no empty count or left out'
    [IO.File]::Delete($seedFile)
    if (-not $NoReport) {
        $who = 'Bob Secret'
        Put $log ("INFO card: AMD Radeon RX 6600`r`nINFO opening C:\Users\$who\Documents\x.bin`r`nWARN user $env:USERNAME on $env:COMPUTERNAME`r`nINFO data in $($place.Data)\saves mail bob@example.org`r`nERROR start: the game cannot start: no room for C:\Users\$who\y`r`n")
        foreach ($sub in 'scripts', 'locales') { [void][IO.Directory]::CreateDirectory("$repo\$sub") }
        foreach ($f in 'launch-checks.ps1', 'launcher-native.ps1', 'report.ps1') { [IO.File]::Copy("$scripts\$f", "$repo\scripts\$f", $true) }
        [IO.File]::Copy("$tree\locales\en.json", "$repo\locales\en.json", $true)
        Put "$repo\victory-settings.txt" "XIAOHU_ENGINE=native`r`n"
        $shell = [Diagnostics.Process]::GetCurrentProcess().MainModule.FileName
        $ErrorActionPreference = 'Continue'
        $out = @(& $shell -NoProfile -ExecutionPolicy Bypass -File "$repo\scripts\report.ps1" -NoSave -Utf8 2>&1 | ForEach-Object { "$_" }) -join "`n"
        $ErrorActionPreference = 'Stop'
        Test-That ($out -match 'Engine:\s+Native is chosen' -and $out -match 'ended: no room for' -and $out -match 'AMD Radeon RX 6600') 'the report has the second engine and its log in it'
        Test-That ($out -notmatch 'Secret' -and $out -notmatch 'example\.org' -and $out -notmatch "(?i)\b$([regex]::Escape($env:COMPUTERNAME))\b" -and $out -notmatch "(?i)\\Users\\$([regex]::Escape($env:USERNAME))" -and $out -notmatch [regex]::Escape($place.Data)) 'without names, folders or addresses'
        if ($All) { Write-Host $out }
    }

    # ---- XeSS frame generation files, Shader Model 6.4 check, and missing-files notice ----
    $savedXessEnv = @{ N = $env:XIAOHU_NATIVE_XESS_PATH; X = $env:XIAOHU_XESS_PATH; V = $env:VICTORY_XESS_PATH }
    try {
        $env:XIAOHU_NATIVE_XESS_PATH = $null; $env:XIAOHU_XESS_PATH = $null; $env:VICTORY_XESS_PATH = $null
        $xessRepo = Join-Path $root 'xess-repo'
        Put "$xessRepo\xess\libxess.dll" 'sr-only'
        Test-That (-not (Test-NativeXessFgFiles "$xessRepo\xess") -and -not (Get-NativeXessDir $xessRepo)) 'libxess.dll alone does not satisfy XeSS frame generation'
        Put "$xessRepo\xess\libxess_fg.dll" 'fg'; Put "$xessRepo\xess\libxell.dll" 'll'
        Test-That ((Test-NativeXessFgFiles "$xessRepo\xess") -and (Get-NativeXessDir $xessRepo) -ieq "$xessRepo\xess") 'both libxess_fg.dll and libxell.dll satisfy XeSS frame generation'
        $psiXess = New-NativeStart "$root\fake.exe" 'config' $place '' @{} $xessRepo
        Test-That ($psiXess.EnvironmentVariables['XIAOHU_NATIVE_XESS_PATH'] -ieq "$xessRepo\xess") 'New-NativeStart passes XIAOHU_NATIVE_XESS_PATH when both FG DLLs exist'
        $sm64 = @(
            @('NVIDIA GeForce RTX 4070', $true), @('NVIDIA GeForce GTX 1660 Ti', $true), @('NVIDIA GeForce GTX 1080', $false),
            @('AMD Radeon RX 7800 XT', $true), @('AMD Radeon RX 580', $false), @('Intel(R) Arc(TM) B580 Graphics', $true),
            @('Intel(R) UHD Graphics 630', $false), @('', $false)
        )
        $smBad = @($sm64 | Where-Object { (Test-ShaderModel64Card $_[0]) -ne $_[1] } | ForEach-Object { $_[0] })
        Test-That ($smBad.Count -eq 0) "Test-ShaderModel64Card classifies SM 6.4+ cards ($($smBad -join ', '))"
        $was5 = $env:XIAOHU_NATIVE_FRAME_GENERATOR; $env:XIAOHU_NATIVE_FRAME_GENERATOR = $null; $xp = @{ Title = "$root\xess-wish"; ClassicIni = '' }
    try {
        $xw = @(foreach ($m in @{}, @{ XIAOHU_FRAME_GENERATOR = 'XeSS' }, @{ VICTORY_FRAME_GENERATOR = '5' }, @{ XIAOHU_FRAME_GENERATOR = 'dlss' }, @{ XIAOHU_FRAME_GENERATOR = 'xess'; XIAOHU_NATIVE_FRAME_GENERATOR = 'fsr' }) { Test-NativeWantsXessFg $m $xp })
        $env:XIAOHU_NATIVE_FRAME_GENERATOR = 'xess'; $xw += Test-NativeWantsXessFg @{} $xp; $env:XIAOHU_NATIVE_FRAME_GENERATOR = $null
        Put "$root\xess-wish\settings.ini" "frame_generator = 5`r`n"; $xw += Test-NativeWantsXessFg @{} $xp
    } finally { $env:XIAOHU_NATIVE_FRAME_GENERATOR = $was5 }
    Test-That (($xw -join ',') -ceq 'False,True,True,False,False,True,True') "XeSS is known as the choice by name and by number, wherever it was made ($($xw -join ','))"
    # Where frame generation is off nobody is asked about the files. (The settings.ini of $xp says XeSS.)
    $was6 = $env:XIAOHU_NATIVE_FRAME_GENERATION; $env:XIAOHU_NATIVE_FRAME_GENERATION = $null
    try {
        $xo = @(foreach ($m in @{ VICTORY_MENU_FRAMEGEN = '0' }, @{ XIAOHU_FRAME_GENERATION = 'off'; VICTORY_MENU_FRAMEGEN = '2' }, @{ VICTORY_MENU_FRAMEGEN = '2' }, @{ VICTORY_MENU_FRAMEGEN = '0'; VICTORY_FRAMEGEN_X = '3' }, @{ VICTORY_MENU_FRAMEGEN = '0'; XIAOHU_NATIVE_FRAME_GENERATION = '2x' }) { Test-NativeWantsXessFg $m $xp })
        Put "$root\xess-wish\settings.ini" "frame_generator = 5`r`nframe_generation = off`r`n"; $xo += Test-NativeWantsXessFg @{ VICTORY_MENU_FRAMEGEN = '2' } $xp
    } finally { $env:XIAOHU_NATIVE_FRAME_GENERATION = $was6 }
    Test-That (($xo -join ',') -ceq 'False,False,True,True,True,False') "nobody is asked for XeSS's files where frame generation is off ($($xo -join ','))"
    $xDe = @((Test-NativePc (& $pcOf @{ WantsXessFg = $true; XessFg = $false }) @{ Short = $null; Tight = $null } 'de').Ask | Where-Object { $_.Id -eq 'xess_fg' } | ForEach-Object { $_.Text }) -join ''
    Test-That ($xDe -match 'fehlen' -and $xDe -match 'Get-Intel-XeSS\.cmd') "the question about XeSS's files is asked in the player's language ($xDe)"
    $xAskNo = Test-NativePc (& $pcOf @{ WantsXessFg = $true; XessFg = $false }) @{ Short = $null; Tight = $null } 'en'
        $xAskOk = Test-NativePc (& $pcOf @{ WantsXessFg = $true; XessFg = $true }) @{ Short = $null; Tight = $null } 'en'
        $xAskDef = Test-NativePc (& $pcOf @{ WantsXessFg = $false; XessFg = $false }) @{ Short = $null; Tight = $null } 'en'
        $xMsg = @($xAskNo.Ask | Where-Object { $_.Id -eq 'xess_fg' } | ForEach-Object { $_.Text }) -join ''
        Test-That (($xMsg -match 'libxess_fg\.dll' -and $xMsg -match 'Get-Intel-XeSS\.cmd') -and
            (@($xAskOk.Ask | Where-Object { $_.Id -eq 'xess_fg' }).Count -eq 0) -and
            (@($xAskDef.Ask | Where-Object { $_.Id -eq 'xess_fg' }).Count -eq 0)) 'missing XeSS FG files warn in plain words only when XeSS is chosen'

    # ---- Tune my PC, begun from the launcher ----
    $tRepo = Join-Path $root 'tune\app'; $tPlace = @{ Title = "$root\tune\data\$NativeTitle"; Data = "$root\tune\data"; Cache = "$root\tune\cache"; Trouble = '' }
    [void][IO.Directory]::CreateDirectory($tPlace.Title)
    $tKept = $env:XIAOHU_NATIVE_TUNE_AT_START
    try {
        Stop-NativeTune
        Test-That ((Get-NativeTuneGoals 0) -join ',' -ceq '60,40' -and (Get-NativeTuneGoals 60) -join ',' -ceq '60,40' -and (Get-NativeTuneGoals 165) -join ',' -ceq '60,165,40' -and (Get-NativeTuneGoals 999) -join ',' -ceq '60,40') 'the goals are 60, the screen''s rate over 60, and 40'
        # No program yet, no save yet: it says why, in words, and may not be asked for.
        $t0 = Get-NativeTuneState $tRepo $tPlace 165 'en'
        Test-That (-not $t0.CanRun -and -not $t0.Built -and -not $t0.HasSave -and $t0.Why -ceq $NativeEnglish.tune_old -and $t0.Said -ceq $NativeEnglish.tune_never -and $null -eq $t0.Last -and $t0.Goals.Count -eq 3 -and $t0.What -match '5 minutes') 'without a Native that knows of it the page says where it starts today'
        Put "$tRepo\target\native\xiaohu-native.exe" 'starter'; Put "$tRepo\target\native\native\xiaohu_native.dll" "before XIAOHU_NATIVE_TUNE_AT_START after"
        $t1 = Get-NativeTuneState $tRepo $tPlace 165 'en'
        Test-That ($t1.Built -and -not $t1.CanRun -and -not $t1.HasSave -and $t1.Why -ceq $NativeEnglish.tune_no_save) 'without a saved game it is not offered, and the words say what to do'
        [void][IO.Directory]::CreateDirectory("$($tPlace.Title)\saves\u\s")
        Test-That (-not (Get-NativeTuneState $tRepo $tPlace 0 'en').HasSave) 'folders alone are no save'
        Put "$($tPlace.Title)\saves\u\s\slot\v1\manifest" 'm'
        $t2 = Get-NativeTuneState $tRepo $tPlace 0 'en'
        Test-That ($t2.CanRun -and $t2.HasSave -and -not $t2.Why -and -not $t2.Asked) 'with a save and a Native that knows of it, it can run'
        $tOld = Join-Path $root 'tune\old'; Put "$tOld\target\native\xiaohu-native.exe" 'starter'; Put "$tOld\target\native\native\xiaohu_native.dll" 'a Native from before'
        Test-That (-not (Get-NativeTuneState $tOld $tPlace 0 'en').CanRun) 'a Native from before it is not asked'
        # Asking: a variable of this process, with a stamp of its own each time; the start hands it on; the game's word that it took it up ends it.
        $tA = Start-NativeTune 60 $false; Start-Sleep -Milliseconds 20; $tB = Start-NativeTune 165 $true
        Test-That ($tA -match '^60 0 [0-9a-f]+$' -and $tB -match '^165 1 [0-9a-f]+$' -and ($tA -split ' ')[2] -cne ($tB -split ' ')[2] -and $env:XIAOHU_NATIVE_TUNE_AT_START -ceq $tB) 'each asking has a stamp of its own'
        Test-That ((Start-NativeTune 10) -ceq '' -and (Start-NativeTune 900) -ceq '' -and $env:XIAOHU_NATIVE_TUNE_AT_START -ceq $tB) 'a goal the game does not take is not asked for'
        $t3 = Get-NativeTuneState $tRepo $tPlace 165 'en'
        Test-That ($t3.Asked -and $t3.AskedFps -eq 165 -and $t3.Next -ceq 'The next start tunes for 165 fps.') 'the page knows that the next start tunes'
        $tPsi = New-NativeStart "$tRepo\target\native\xiaohu-native.exe" '' @{ Data = $tPlace.Data; Cache = $tPlace.Cache; Home = "$root\tune"; ClassicData = ''; ClassicIni = ''; ClassicLines = '' } '' @{} '' $null
        Test-That ("$($tPsi.EnvironmentVariables['XIAOHU_NATIVE_TUNE_AT_START'])" -ceq $tB) 'the start of Native gets it'
        Put "$($tPlace.Title)\tune-state.txt" "asked = $(($tB -split ' ')[2])`n"
        Test-That (-not (Get-NativeTuneState $tRepo $tPlace 165 'en').Asked) 'once the game has taken it up, the next start plays'
        Stop-NativeTune
        Test-That (-not $env:XIAOHU_NATIVE_TUNE_AT_START -and -not (Get-NativeTuneState $tRepo $tPlace 165 'en').Asked) 'Just play takes the asking back'
        # What came of the last run, in words, from the game's own lines.
        $tSay = { param($lines) Put "$($tPlace.Title)\tune-state.txt" ($lines -join "`n"); Get-NativeTuneState $tRepo $tPlace 0 'en' }
        $t4 = & $tSay @('when = 2027-01-01 08-30-05', 'goal = 60', 'result = reached', 'before = 52 44', 'after = 63 53', 'changed = 1', 'rough = 0')
        Test-That ($t4.Said -ceq 'Last run, 2027-01-01 08:30: the goal of 60 fps was reached (52 fps before, 63 after).' -and $t4.Result -ceq 'reached' -and $t4.Last -eq [datetime]'2027-01-01T08:30:05') "a run that reached its goal ($($t4.Said))"
        $t5 = & $tSay @('when = 2027-01-01 08-30-05', 'goal = 165', 'result = offered', 'before = 52 44', 'after = 74 62', 'rough = 1')
        Test-That ($t5.Said -like 'Last run, 2027-01-01 08:30: the goal of 165 fps was not reached. The nearest settings (74 fps, 52 before) wait on the card*' -and $t5.Said.EndsWith($NativeEnglish.tune_rough)) "a run that missed it, with rough numbers ($($t5.Said))"
        $tWords = @(foreach ($r in 'already', 'nearest', 'nothing', 'processor', 'cut', 'back', 'failed', 'no-save', 'a word of tomorrow', 'held') { (& $tSay @('when = 2027-01-01 08-30-05', 'goal = 60', "result = $r", 'before = 52 44', 'after = 52 44', 'rough = 1')).Said })
        Test-That (@($tWords | Where-Object { -not $_ -or $_ -match '\{\d\}' }).Count -eq 0 -and $tWords[4] -notmatch 'close other' -and $tWords[7] -ceq $NativeEnglish.tune_no_save -and $tWords[8] -like '*did not finish*' -and $tWords[9] -like '*held the frame rate at 52 fps*') 'every word of the game''s has words for the player, and an unknown one is not shown raw'
        Put "$($tPlace.Title)\tune-state.txt" "no line of pairs`n= x`n"
        Test-That ((Get-NativeTuneState $tRepo $tPlace 0 'en').Said -ceq $NativeEnglish.tune_never) 'a file without lines of its kind is as none'
        $tBad = Get-NativeTuneState $tRepo @{ Title = ''; Trouble = 'x' } 0 'en'
        Test-That (-not $tBad.CanRun -and $tBad.Why -ceq $NativeEnglish.tune_not_here) 'where Native''s folders are not known it says so'
        # Every language has every text, with its numbers.
        $tLacks = @(Get-ChildItem (Join-Path $tree 'locales') -Filter *.json | ForEach-Object {
                $m = ([IO.File]::ReadAllText($_.FullName, [Text.Encoding]::UTF8) | ConvertFrom-Json).messages; $f = $_.Name
                foreach ($k in @($NativeEnglish.Keys | Where-Object { $_ -like 'tune_*' })) {
                    $want = @([regex]::Matches($NativeEnglish[$k], '\{\d\}') | ForEach-Object { $_.Value } | Sort-Object -Unique) -join ''
                    $has = @([regex]::Matches("$($m."launcher.native.$k")", '\{\d\}') | ForEach-Object { $_.Value } | Sort-Object -Unique) -join ''
                    if (-not "$($m."launcher.native.$k")" -or $want -cne $has) { "$f $k" }
                } })
        Test-That ($tLacks.Count -eq 0 -and @($NativeEnglish.Keys | Where-Object { $_ -like 'tune_*' }).Count -eq 17) "every language has the tune's texts with their numbers ($($tLacks -join ', '))"
    } finally { $env:XIAOHU_NATIVE_TUNE_AT_START = $tKept }

    # ---- Intel's frame generation, fetched when the player says yes ----
    # Which cards it is offered to by itself.
    $xkCards = 'NVIDIA GeForce RTX 3060', 'NVIDIA GeForce RTX 2070 SUPER', 'NVIDIA GeForce GTX 1660 Ti', 'NVIDIA RTX A4000', 'Quadro RTX 4000', 'NVIDIA GeForce RTX 4070', 'NVIDIA GeForce RTX 5080',
        'NVIDIA RTX 2000 Ada Generation', 'NVIDIA GeForce GTX 1080', 'AMD Radeon RX 7800 XT', 'AMD Radeon RX 6700 XT', 'AMD Radeon RX 9070 XT', 'AMD Radeon RX 580', 'Intel(R) Arc(TM) B580 Graphics', 'Intel(R) UHD Graphics 630', ''
    $xk = @(foreach ($c in $xkCards) { $k = Get-NativeXessKind $c; if ($k) { $k } else { '-' } }) -join ' '
    Test-That ($xk -ceq 'geforce geforce geforce geforce geforce - - - - radeon radeon - - intel - -') "Intel's frame generation is offered to RTX 20/30 and GTX 16, a Radeon before the RX 9000, and Intel; to no other ($xk)"
    # What a page is told: the five states, the button only where there is something to press, the question only without the files.
    $xs = @(foreach ($a in @('NVIDIA GeForce RTX 3060', $false, $false), @('NVIDIA GeForce RTX 3060', $false, $true), @('NVIDIA GeForce RTX 3060', $true, $true), @('NVIDIA GeForce RTX 3060', $true, $false),
            @('NVIDIA GeForce RTX 4070', $false, $false), @('NVIDIA GeForce RTX 4070', $false, $true), @('NVIDIA GeForce GTX 1080', $false, $true), @('', $false, $false)) {
            $o = Get-NativeXessOffer $a[0] $a[1] $a[2] 'en'; "$(if ($o.State) { $o.State } else { '-' })$([int][bool]$o.Button)$([int][bool]$o.Ask)" }) -join ' '
    Test-That ($xs -ceq 'offer11 fetch11 on00 offer10 can01 fetch11 -01 -01') "the states of Intel's frame generation, its button and its question ($xs)"
    $xoEn = Get-NativeXessOffer 'NVIDIA GeForce RTX 3060' $false $false 'en'; $xoDe = Get-NativeXessOffer 'NVIDIA GeForce RTX 3060' $false $false 'de'
    Test-That ($xoEn.What -ceq $NativeEnglish.xess_what -and $xoEn.What -match '\(2x\)' -and $xoEn.What -match 'made by Intel' -and $xoEn.Ask -match 'about 77 MB' -and $xoEn.Ask -match 'With No' -and
        $xoEn.Button -ceq 'Get 2x frame generation from Intel' -and $xoEn.MB -eq 77 -and $xoEn.Kind -eq 'geforce' -and $xoDe.What -match 'stammt von Intel' -and $xoDe.Ask -match 'etwa 77 MB' -and $xoDe.Button -match '2x') 'it says 2x, that it is Intel''s, and how much is fetched, in the player''s language'
    # Every language says "2x" and "Intel" in that sentence and on the button, and the size in the question.
    $xLacks = @(foreach ($f in [IO.Directory]::GetFiles("$tree\locales", '*.json')) {
            $m = ([IO.File]::ReadAllText($f, [Text.Encoding]::UTF8) | ConvertFrom-Json).messages
            if ("$($m.'launcher.native.xess_what')" -notmatch '2x' -or "$($m.'launcher.native.xess_what')" -notmatch 'Intel' -or "$($m.'launcher.native.xess_button')" -notmatch '2x' -or "$($m.'launcher.native.xess_button')" -notmatch 'Intel' -or
                "$($m.'launcher.native.xess_ask')" -notmatch '\{0\}' -or "$($m.'launcher.native.xess_ask')" -notmatch 'Intel') { [IO.Path]::GetFileName($f) } })
    Test-That ($xLacks.Count -eq 0) "every language says 2x and Intel ($($xLacks -join ', '))"
    # Read from a PC: the files in xess\ of the folder, the choice in the lines.
    $xRepo = Join-Path $root 'xess-fetch\app'; $xScripts = Join-Path $xRepo 'scripts'
    [void][IO.Directory]::CreateDirectory($xScripts)
    $xPlace = @{ Title = "$root\xess-fetch\data\$NativeTitle"; Data = "$root\xess-fetch\data"; Cache = "$root\xess-fetch\cache"; ClassicIni = ''; ClassicData = ''; Trouble = '' }
    [void][IO.Directory]::CreateDirectory($xPlace.Title)
    $xSt0 = (Get-NativeXessState $xRepo @{} $xPlace 'NVIDIA GeForce RTX 3060' 'en').State
    $xSt1 = (Get-NativeXessState $xRepo @{ VICTORY_MENU_FG_TYPE = 'xess'; VICTORY_MENU_FRAMEGEN = '2' } $xPlace 'NVIDIA GeForce RTX 3060' 'en').State
    # The fetch, with scripts of ours in the place of the real one: nothing is fetched here.
    $xGood = "param([string]`$To = '')`r`n[void][IO.Directory]::CreateDirectory(`$To)`r`nforeach (`$f in 'libxess_fg.dll', 'libxell.dll') { [IO.File]::WriteAllText((Join-Path `$To `$f), 'x') }`r`nWrite-Host 'Done. They are used from the next start.'`r`n"
    Put "$xScripts\none.ps1" "param([string]`$To = '')`r`nWrite-Host 'Done. They are used from the next start.'`r`n"
    Put "$xScripts\net.ps1" "param([string]`$To = '')`r`nthrow 'could not get https://example.invalid/XeSS_SDK.zip (no way there)'`r`n"
    Put "$xScripts\check.ps1" "param([string]`$To = '')`r`nthrow 'libxess_fg.dll is not validly signed by Intel (NotSigned); not kept'`r`n"
    Put "$xScripts\slow.ps1" "param([string]`$To = '')`r`nStart-Sleep -Seconds 60`r`n"
    $xf = @{}
    $xf.Missing = Invoke-NativeXessFetch $xRepo
    foreach ($n in 'none', 'net', 'check') { $xf[$n] = Invoke-NativeXessFetch $xRepo $null 120 "$xScripts\$n.ps1" }
    $xSw = [Diagnostics.Stopwatch]::StartNew()
    $xf.Stopped = Invoke-NativeXessFetch $xRepo @{ Stop = $true } 120 "$xScripts\slow.ps1"
    $xf.Late = Invoke-NativeXessFetch $xRepo $null 1 "$xScripts\slow.ps1"
    $xSlowSeconds = $xSw.Elapsed.TotalSeconds
    Test-That (-not $xf.Missing.Ok -and $xf.Missing.Why -eq 'script' -and -not $xf.none.Ok -and $xf.none.Why -eq 'failed' -and -not $xf.net.Ok -and $xf.net.Why -eq 'net' -and $xf.net.Said -match 'could not get' -and
        -not $xf.check.Ok -and $xf.check.Why -eq 'check' -and $xf.Stopped.Why -eq 'stopped' -and $xf.Late.Why -eq 'net' -and $xSlowSeconds -lt 30 -and -not [IO.Directory]::Exists("$xRepo\xess")) "a fetch that goes wrong says why in one word and leaves nothing ($(@('Missing', 'none', 'net', 'check', 'Stopped', 'Late' | ForEach-Object { $xf[$_].Why }) -join ','); $([int]$xSlowSeconds) s)"
    Test-That ((Get-NativeXessWhy 'XeSS_SDK_3.0.2.zip is not the archive this build was tested with (SHA-256 AB); not kept') -eq 'check' -and (Get-NativeXessWhy 'curl: (6) Could not resolve host') -eq 'net' -and (Get-NativeXessWhy 'Access to the path is denied.') -eq 'failed') 'what the real script says when it fails is told apart'
    Put "$xScripts\get-intel-xess.ps1" $xGood
    $xOk = Invoke-NativeXessFetch $xRepo
    Test-That ($xOk.Ok -and $xOk.Why -eq '' -and $xOk.Dir -ceq "$xRepo\xess" -and (Test-NativeXessFgFiles "$xRepo\xess") -and (Get-NativeXessDir $xRepo @{}) -ceq "$xRepo\xess") "a fetch that goes well puts the files where Native's start looks ($($xOk.Why) $($xOk.Said))"
    $xSt2 = (Get-NativeXessState $xRepo @{ VICTORY_MENU_FG_TYPE = 'xess'; VICTORY_MENU_FRAMEGEN = '2' } $xPlace 'NVIDIA GeForce RTX 3060' 'en').State
    Test-That ("$xSt0,$xSt1,$xSt2" -ceq 'offer,fetch,on') "a PC's state is read from its files and lines ($xSt0,$xSt1,$xSt2)"
    # The choice, written where Native reads it; everything else in both files stays.
    $xSet = Join-Path $xRepo 'victory-settings.txt'
    Put $xSet "# mine`r`nXIAOHU_ENGINE=native`r`nVICTORY_MENU_FG_TYPE=fsr`r`nVICTORY_MENU_FRAMEGEN=0`r`nVICTORY_MENU_FG_TYPE=dlss`r`nXIAOHU_LANGUAGE=de`r`n"
    $xWas = Test-NativeWantsXessFg (Read-VictorySettingsMap $xSet) $xPlace
    $xNow = Set-NativeXessChosen $xSet $xPlace
    $xText = [IO.File]::ReadAllText($xSet)
    Test-That (-not $xWas -and $xNow -and $xText -ceq "# mine`r`nXIAOHU_ENGINE=native`r`nVICTORY_MENU_FRAMEGEN=2`r`nVICTORY_MENU_FG_TYPE=xess`r`nXIAOHU_LANGUAGE=de`r`n") "the choice is written into the lines: XeSS, and 2x where frame generation was off ($($xText -replace "`r`n", '|'))"
    # (A number the player chose stays; Native's own file, which goes first, is changed where it says otherwise, and nowhere else.)
    Put $xSet "XIAOHU_FRAME_GENERATION=3x`r`nXIAOHU_NATIVE_FRAME_GENERATOR=fsr`r`n"
    Put "$($xPlace.Title)\settings.ini" "; kept`r`nresolution = 2560x1440`r`nframe_generator = dlss ; was`r`nframe_generation = off`r`n"
    $xNow2 = Set-NativeXessChosen $xSet $xPlace
    $xText2 = [IO.File]::ReadAllText($xSet); $xIni2 = [IO.File]::ReadAllText("$($xPlace.Title)\settings.ini")
    Test-That ($xNow2 -and $xText2 -ceq "XIAOHU_FRAME_GENERATION=3x`r`nXIAOHU_NATIVE_FRAME_GENERATOR=xess`r`nVICTORY_MENU_FG_TYPE=xess`r`n" -and
        $xIni2 -ceq "; kept`r`nresolution = 2560x1440`r`nframe_generator = xess ; was`r`nframe_generation = 2x`r`n") "a number the player chose stays, and Native's own file is changed only where it said otherwise ($($xText2 -replace "`r`n", '|'); $($xIni2 -replace "`r`n", '|'))"
    $xRefused = $false; try { Set-NativeSettingsLines (Join-Path $xRepo 'other.txt') @{ A = '1' } } catch { $xRefused = $true }
    Test-That ($xRefused -and -not [IO.File]::Exists((Join-Path $xRepo 'other.txt'))) 'no other file than victory-settings.txt is written'
        if ([IO.File]::Exists($real)) {
            $every2 = Read-NativeTable $tree
            Test-That (Test-NativeWord $every2.frame_generator.Values 'xess') 'classic-settings.txt accepts frame_generator = xess'
        }
    } finally {
        $env:XIAOHU_NATIVE_XESS_PATH = $savedXessEnv.N
        $env:XIAOHU_XESS_PATH = $savedXessEnv.X
        $env:VICTORY_XESS_PATH = $savedXessEnv.V
    }

    # ---- "60 fps": one row of Native's own beside Classic's ----
    $sixtyOf = { '{"managed_keys":["A"],"pages":[1],"settings":[{"id":"x"},{"id":"console","page":"p","section":"visual","section_label_key":"k","section_label_fallback":"f"},{"id":"upscaler_mode"}]}' | ConvertFrom-Json }
    $sixty = Add-NativeOnlyRows (Add-NativeOnlyRows (& $sixtyOf))
    $sixtyRow = @($sixty.settings | Where-Object { $_.id -eq 'fps60' })
    Test-That ((@($sixty.settings | ForEach-Object { $_.id }) -join ' ') -ceq 'x fps60 extra_fps console upscaler_mode' -and $sixtyRow.Count -eq 1 -and $sixtyRow[0].section -eq 'visual' -and
        $sixtyRow[0].default -eq 'off' -and (@($sixty.managed_keys) -join ' ') -ceq 'A XIAOHU_FPS60 XIAOHU_EXTRA_FPS') '60 fps is one row beside the console, off by itself'
    Test-That ((@($sixtyRow[0].values | ForEach-Object { "$($_.id):$($_.writes[0].key)=$($_.writes[0].value)" }) -join ' ') -ceq 'off:XIAOHU_FPS60=0 on:XIAOHU_FPS60=1') '60 fps writes its own line and no other'
    $extraRow = @($sixty.settings | Where-Object { $_.id -eq 'extra_fps' })
    Test-That ($extraRow.Count -eq 1 -and $extraRow[0].section -eq 'visual' -and $extraRow[0].default -eq 'faster' -and (@($extraRow[0].values | ForEach-Object { "$($_.id):$($_.writes[0].key)=$($_.writes[0].value)" }) -join ' ') -ceq 'off:XIAOHU_EXTRA_FPS=0 faster:XIAOHU_EXTRA_FPS=1 fastest:XIAOHU_EXTRA_FPS=2') 'Extra fps is one row behind it, Faster by itself, and writes its own line'
    $sixtyCards = @('NVIDIA GeForce RTX 4070', 'NVIDIA GeForce RTX 4060 Laptop GPU', 'NVIDIA GeForce RTX 4070 Ti SUPER', 'NVIDIA GeForce RTX 5080', 'NVIDIA GeForce RTX 3080', 'NVIDIA GeForce RTX 2060',
        'Quadro RTX 4000', 'Quadro RTX 5000', 'AMD Radeon RX 7800 XT', 'AMD Radeon RX 9070 XT', 'AMD Radeon(TM) RX 6800S', 'NVIDIA GeForce GTX 1660 Ti', 'Intel(R) Arc(TM) B580 Graphics',
        'AMD Radeon RX 5700 XT', 'AMD Radeon RX 580', 'AMD Radeon(TM) Graphics', 'AMD Radeon 780M Graphics', 'AMD Radeon PRO W7900', 'AMD Radeon RX', '' | ForEach-Object { [int](Test-NativeSixtyCard $_) }) -join ''
    Test-That ($sixtyCards -ceq '11111111111000000000') "60 fps is offered on every RTX and every Radeon from the RX 6000 on, and on no other card ($sixtyCards)"
    $dlaaCards = @('NVIDIA GeForce RTX 4070', 'Quadro RTX 5000', 'AMD Radeon RX 7800 XT', 'AMD Radeon RX 9070 XT', 'NVIDIA GeForce GTX 1660 Ti' | ForEach-Object { [int](Test-NativeDlaaCard $_) }) -join ''
    Test-That ($dlaaCards -ceq '11000') "DLAA is offered on an RTX alone ($dlaaCards)"
    # The table of sixty.rs (its test has the same lines, but for the rays of an RTX 40 or 50 with 8 GB, which stay where they were chosen): how much of the width is drawn at 1080p, 1440p, 3440x1440 and 4K, and r where ray tracing goes off.
    $sixtyOff = @(foreach ($line in 'NVIDIA GeForce RTX 4070|12282|67 58 50 50', 'NVIDIA GeForce RTX 5070 Ti|16303|67 58 50 50', 'NVIDIA GeForce RTX 5080|16303|67 58 58 58', 'NVIDIA GeForce RTX 5060 Ti|16311|58 58 50 50',
            'NVIDIA GeForce RTX 4080 Laptop GPU|12282|58 58 50 50', 'NVIDIA GeForce RTX 5060 Ti|8151|58 50 50 50', 'NVIDIA GeForce RTX 4060|8188|58 50 50 50', 'NVIDIA GeForce RTX 3080|10240|67 58 50 50',
            'NVIDIA GeForce RTX 3080 Laptop GPU|16384|58 50 50 50 r', 'NVIDIA GeForce RTX 3060|12288|58 50 50 50 r', 'NVIDIA GeForce RTX 3070|8192|58 50 50 50 r', 'NVIDIA GeForce RTX 2080 Ti|11264|58 50 50 50 r', 'Quadro RTX 5000|16384|58 50 50 50 r') {
            $card, $mb, $want = $line -split '\|'
            $is = (@(foreach ($s in @(1920, 1080), @(2560, 1440), @(3440, 1440), @(3840, 2160)) { Get-NativeSixtyPercent $card $mb $s[0] $s[1] }) -join ' ') + $(if ((Get-NativeSixtyRow $card $mb).NoRays) { ' r' })
            if ($is -cne $want) { "$card $is" }
        })
    Test-That (-not $sixtyOff.Count) "60 fps: the launcher and the game have one table$(if ($sixtyOff) { ": not $($sixtyOff -join ', ')" })"
    # The same with the lines of the game's own test, as they stand in sixty.rs (not in a player's folder): whoever changes a row there has to change it here.
    $sixtyRs = Join-Path $tree 'native\crates\xiaohu-native-pc\src\panels\f1\base\sixty.rs'
    if ([IO.File]::Exists($sixtyRs)) {
        $sixtyLines = @([regex]::Matches([IO.File]::ReadAllText($sixtyRs), '(?m)^\s*\("([^"]+)", (\d+), (?:None|Some\("\w"\)), (true|false), \[\((\w), \w+\), \((\w), \w+\), \((\w), \w+\), \((\w), \w+\)\]\),') | ForEach-Object { ,@($_.Groups | Select-Object -Skip 1 | ForEach-Object { $_.Value }) })
        $sixtyOff = @(foreach ($line in $sixtyLines) {
                $card, $gb, $noRays = $line[0], [int]$line[1], ($line[2] -eq 'true'); $mb = 1024 * $gb
                # (An RTX 40 or 50 of 8 GB keeps the rays that were chosen there: as_promised.)
                if ($gb -le 8 -and $card -match 'RTX [45]0\d\d') { $noRays = $false }
                $want = (@($line[3..6] | ForEach-Object { @{ q = 67; b = 58; p = 50 }[$_] }) -join ' ') + $(if ($noRays) { ' r' })
                $is = (@(foreach ($s in @(1920, 1080), @(2560, 1440), @(3440, 1440), @(3840, 2160)) { Get-NativeSixtyPercent $card $mb $s[0] $s[1] }) -join ' ') + $(if ((Get-NativeSixtyRow $card $mb).NoRays) { ' r' })
                if ($is -cne $want) { "$card $is and not $want" }
            })
        $sixtyRadeons = @($sixtyLines | Where-Object { $_[0] -like 'AMD Radeon*' }).Count
        Test-That ($sixtyLines.Count -ge 21 -and $sixtyRadeons -ge 10 -and -not $sixtyOff.Count) "60 fps: every line of the game's table is the launcher's too, those of the Radeons with them ($($sixtyLines.Count), $sixtyRadeons of them Radeons$(if ($sixtyOff) { "; not $($sixtyOff -join ', ')" }))"
    }
    $said = @((Get-NativeSixtyPercent 'NVIDIA GeForce RTX 4070' 12282 1920 1080 $true), (Get-NativeSixtyPercent 'NVIDIA GeForce RTX 4070' 12282 1920 1080 $false $true), (Get-NativeSixtyPercent 'NVIDIA GeForce RTX 4070' 12282 2560 1440 $false $true),
        (Get-NativeSixtyPercent 'NVIDIA GeForce RTX 5080' 16303 3840 2160 $false $true), (Get-NativeSixtyPercent '' 0 1920 1080), (Get-NativeSixtyPercent 'AMD Radeon RX 9070 XT' 16304 1920 1080)) -join ' '
    Test-That ($said -ceq '58 58 58 50 58 67') "60 fps: generated frames and Ray Reconstruction take their share ($said)"
    $sp = @{ Title = (Join-Path $root 'sixty\title'); ClassicIni = (Join-Path $root 'sixty\classic.ini') }; $rtx = 'NVIDIA GeForce RTX 4070'
    $said = @((Test-NativeMakesFrames '3' 12282 @{} $sp), (Test-NativeMakesFrames '2' 12282 @{} $sp), (Test-NativeMakesFrames '3' 8151 @{} $sp), (Test-NativeMakesFrames '3' 8151 @{ XIAOHU_FRAME_GENERATION = '2x' } $sp), (Test-NativeMakesFrames '3' 12282 @{ XIAOHU_FRAME_GENERATION = 'off' } $sp),
        (Test-NativeRebuildsRays $rtx '3' 12282 @{} $sp), (Test-NativeRebuildsRays $rtx '3' 12282 @{ XIAOHU_DLSS_RR_SHADOWS = '1' } $sp), (Test-NativeRebuildsRays $rtx '3' 12282 @{ XIAOHU_DLSS_RR_SHADOWS = '1'; XIAOHU_HW_RT = '1' } $sp),
        (Test-NativeRebuildsRays 'NVIDIA GeForce RTX 5070' '3' 12227 @{ XIAOHU_DLSS_RR_SHADOWS = '1' } $sp) | ForEach-Object { [int]$_ }) -join ''
    Test-That ($said -ceq '100100011') "60 fps: what the next start generates and rebuilds is known ($said)"
    # A Radeon has generated frames only where Native's own menu says so: neither by the mode nor by what was chosen for Classic, and nobody is told otherwise.
    $rp = @{ Title = (Join-Path $root 'sixty-radeon\title'); ClassicIni = (Join-Path $root 'sixty-radeon\classic.ini') }; Put $rp.ClassicIni "frame_generation = 2x`r`n"
    $ofRadeon = { param($menu) $u = Get-NativeUnderSixty '3' 60 16304 $menu $rp $true; "$([int](Test-NativeMakesFrames '3' 16304 $menu $rp $true))$(if ($u) { "$($u.By)=$($u.Fps)" } else { '-' })" }
    $said = @((& $ofRadeon @{}), (& $ofRadeon @{ XIAOHU_FRAME_GENERATION = '2x' }), (& $ofRadeon @{ VICTORY_MENU_FPS = '30' })); Put "$($rp.Title)\settings.ini" "frame_generation = 2x`r`n"; $said += & $ofRadeon @{}
    Test-That (($said -join ' ') -ceq '0- 0- 0cap=30 1screen=30') "60 fps: a Radeon has generated frames by Native's own menu alone ($($said -join ' '))"
    # Ray tracing held on from outside: by a starter file, a line of the settings or the environment, in this order.
    $raysWas = $env:XIAOHU_NATIVE_RAY_TRACING
    try {
        $env:XIAOHU_NATIVE_RAY_TRACING = ''; $on = @{ XIAOHU_NATIVE_RAY_TRACING = 'hardware' }; $offLine = @{ XIAOHU_NATIVE_RAY_TRACING = ' Off ' }
        $said = @((Test-NativeRaysHeldOn $null), (Test-NativeRaysHeldOn @{ XIAOHU_HW_RT = '1' }), (Test-NativeRaysHeldOn $on), (Test-NativeRaysHeldOn $offLine), (Test-NativeRaysHeldOn $on $offLine), (Test-NativeRaysHeldOn $offLine $on))
        $env:XIAOHU_NATIVE_RAY_TRACING = 'software'; $said += (Test-NativeRaysHeldOn @{}), (Test-NativeRaysHeldOn $offLine)
    } finally { $env:XIAOHU_NATIVE_RAY_TRACING = $raysWas }
    $said = @($said | ForEach-Object { [int]$_ }) -join ''
    Test-That ($said -ceq '00100110') "60 fps: it is known whether a variable from outside holds ray tracing on ($said)"
    $sixtyText = ([IO.File]::ReadAllText((Join-Path $tree 'locales\en.json'), [Text.Encoding]::UTF8) | ConvertFrom-Json).messages
    Test-That ($sixtyText.'setting.fps60.label' -ceq $NativeSixtyLabel -and $sixtyText.'setting.fps60.about' -ceq $NativeSixtyAbout) '60 fps says the same with and without the language files'
    Test-That ($sixtyText.'setting.extra_fps.label' -ceq $NativeExtraLabel -and $sixtyText.'setting.extra_fps.about' -ceq $NativeExtraAbout) 'Extra fps says the same with and without the language files'
    $extraMissing = @(foreach ($f in [IO.Directory]::GetFiles((Join-Path $tree 'locales'), '*.json')) { $said = ([IO.File]::ReadAllText($f, [Text.Encoding]::UTF8) | ConvertFrom-Json).messages; foreach ($k in 'setting.extra_fps.label', 'setting.extra_fps.about', 'menu.choice.extra_faster', 'menu.choice.extra_fastest') { if (-not "$($said.$k)".Trim()) { "$([IO.Path]::GetFileName($f)) $k" } } })
    Test-That (-not $extraMissing.Count) "Extra fps is said in every language ($($extraMissing -join ', '))"
    $sixtyNone = Add-NativeOnlyRows ('{"pages":[1],"settings":[{"id":"x"}]}' | ConvertFrom-Json)
    Test-That (@($sixtyNone.settings).Count -eq 1) 'without those rows nothing is added'
    # Who says what a row is while "60 fps" is on: a variable from outside, then the player's own change of the row, then "60 fps", then the player's files.
    $who = @((Get-NativeSixtyWho 'rays' $false $true $false $true), (Get-NativeSixtyWho 'rays' $false $false $false $true), (Get-NativeSixtyWho 'rays' $true $true $false $true), (Get-NativeSixtyWho 'scale' $true $false $false $false),
        (Get-NativeSixtyWho 'model' $false $false $false $false), (Get-NativeSixtyWho 'far' $false $true $false $false), (Get-NativeSixtyWho 'reconstruction' $false $true $true $true), (Get-NativeSixtyWho 'lead' $false $false $true $true)) -join ' '
    Test-That ($who -ceq 'player sixty outside outside chosen player player sixty') "60 fps: the player's own change of a row wins over it, and a variable from outside over both ($who)"
    # Ray tracing on a Radeon alone stays with "60 fps", changed or not: it has stopped those cards.
    $who = @((Get-NativeSixtyWho 'rays' $false $true $true $true), (Get-NativeSixtyWho 'rays' $false $true $true $false), (Get-NativeSixtyWho 'rays' $true $true $true $true)) -join ' '
    $mayNot = @(foreach ($radeon in $false, $true) { foreach ($word in $NativeSixtyWords) { if (-not (Test-NativeSixtyMay $word $radeon)) { "$word/$radeon" } } }) -join ' '
    Test-That ($who -ceq 'sixty chosen outside' -and $mayNot -ceq 'rays/True') "60 fps: on a Radeon ray tracing stays with it, and nothing else does ($who; $mayNot)"
    # The line that names the player's rows: each once and in the table's order, however it is written; a word nobody knows is left out.
    $words = @(' Scale ; ray_tracing, lead,nonsense,,far model', 'rays,rays,RAYS', '', 'reflex_own_lead optimised ray_reconstruction' | ForEach-Object { (ConvertTo-NativeSixtyWords $_) -join ',' }) -join ' | '
    Test-That ($words -ceq 'rays,scale,model,far,lead | rays |  | reconstruction,far,lead') "60 fps: the line of the player's own rows is read however it is written ($words)"
    # The same words and rows as the game has (ROWS in sixty_own.rs): whoever changes one there has to change it here.
    $ownRs = Join-Path $tree 'native\crates\xiaohu-native-pc\src\panels\f1\base\sixty_own.rs'
    if ([IO.File]::Exists($ownRs)) {
        $ownText = [IO.File]::ReadAllText($ownRs)
        $ownRows = @([regex]::Matches($ownText, '(?m)^\s*Row \{ word: "(\w+)", variable: \w+, row: "(\w+)"') | ForEach-Object { "$($_.Groups[1].Value)=$($_.Groups[2].Value)" })
        $ownHere = @($NativeSixtyWords | ForEach-Object { $word = $_; "$word=$(@($NativeSixtyF1Rows.Keys | Where-Object { $NativeSixtyF1Rows[$_] -eq $word })[0])" })
        Test-That ($ownRows.Count -eq 6 -and ($ownRows -join ' ') -ceq ($ownHere -join ' ') -and $ownText.Contains("pub(crate) const LINE: &str = `"$NativeSixtyMineKey`";")) "60 fps: the launcher and the game name the player's own rows by the same words, in the same line ($($ownRows -join ' '))"
    }
    # Whether 60 can be expected: the hopes of the game's own table, line by line (with ray tracing on and nothing else chosen).
    if ([IO.File]::Exists($sixtyRs)) {
        $hopeLines = @([regex]::Matches([IO.File]::ReadAllText($sixtyRs), '(?m)^\s*\("([^"]+)", (\d+), (?:None|Some\("\w"\)), (?:true|false), \[\(\w, (\w+)\), \(\w, (\w+)\), \(\w, (\w+)\), \(\w, (\w+)\)\]\),') | ForEach-Object { ,@($_.Groups | Select-Object -Skip 1 | ForEach-Object { $_.Value }) })
        $hopeOff = @(foreach ($line in $hopeLines) {
                $card, $mb = $line[0], (1024 * [int]$line[1])
                $want = @($line[2..5] | ForEach-Object { @{ Sixty = 'yes'; Near = 'near'; Below = 'no' }[$_] }) -join ' '
                # (An RTX 40 or 50 of 8 GB keeps the rays that were chosen, and the table's line is without them: so they are off here.)
                $rays = -not ([int]$line[1] -le 8 -and $card -match 'RTX [45]0\d\d')
                $is = @(foreach ($s in @(1920, 1080), @(2560, 1440), @(3440, 1440), @(3840, 2160)) { (Get-NativeSixtyPlan $card $mb $s[0] $s[1] $rays).Hope }) -join ' '
                if ($is -cne $want) { "${card}: $is and not $want" }
            })
        Test-That ($hopeLines.Count -ge 21 -and -not $hopeOff.Count) "60 fps: whether 60 can be expected is the same in the launcher and in the game, line by line ($($hopeLines.Count)$(if ($hopeOff) { "; not $($hopeOff -join ', ')" }))"
    }
    # The player of 1 January 2027: an RTX 3060 Ti with 8 GB at 3840x2160, Quality, ray tracing and Ray Reconstruction on. It takes both and draws half the
    # width, and 60 is not to be had. With the rays changed by himself they stay; with every row his own it changes nothing more.
    $planOf = { param($p) if ($p) { "$($p.Sets -join '+')/$($p.Percent)/$($p.Hope)" } else { '-' } }
    $ti = 'NVIDIA GeForce RTX 3060 Ti'
    $plans = @((Get-NativeSixtyPlan $ti 8024 3840 2160 $true $true $false (2.0 / 3.0)), (Get-NativeSixtyPlan $ti 8024 3840 2160 $true $true $false (2.0 / 3.0) @('rays')), (Get-NativeSixtyPlan $ti 8024 3840 2160 $true $true $false (2.0 / 3.0) @('rays', 'reconstruction', 'scale', 'far')),
        (Get-NativeSixtyPlan $ti 8024 3840 2160 $true $false $false 0 @() $true), (Get-NativeSixtyPlan $ti 8024 1920 1080 $false $false), (Get-NativeSixtyPlan 'NVIDIA GeForce GTX 1080' 8192 1920 1080) | ForEach-Object { & $planOf $_ }) -join ' '
    Test-That ($plans -ceq 'size+far+rays+rr/50/no size+far+rr/50/no /67/no size+far/50/no size+far/58/no -') "60 fps: what it changes on a PC, and what it leaves to a player who changed the row himself ($plans)"
    # What the card says of it: what it changes, whether 60 can be expected, and what is left to the player. English here; the languages are looked at below.
    $p3060 = Get-NativeSixtyPlan $ti 8024 3840 2160 $true $true $false (2.0 / 3.0)
    $p3060Rays = Get-NativeSixtyPlan $ti 8024 3840 2160 $true $true $false (2.0 / 3.0) @('rays')
    $names = @{ rays = 'Ray Tracing'; scale = 'Upscaler Mode' }
    $saids = @((Get-NativeSixtySaid $p3060 @() $names $false 'en'), (Get-NativeSixtySaid $p3060Rays @('rays') $names $false 'en'), (Get-NativeSixtySaid $p3060Rays @('rays') $names $true 'en'), (Get-NativeSixtySaid $null @('rays') $names $false 'en'))
    Test-That ($saids[0] -ceq 'On this PC: draws 50 % of the width, simpler far things, ray tracing off, Ray Reconstruction off. 60 is not to be expected here, only more than without it.' -and
        $saids[1] -ceq 'On this PC: draws 50 % of the width, simpler far things, Ray Reconstruction off. 60 is not to be expected here, only more than without it. Left to you, because you changed it: Ray Tracing.' -and
        $saids[2] -cnotmatch 'expected' -and $saids[3] -ceq '') "60 fps: the card says what it does on this PC and whether 60 can be expected ($($saids -join ' | '))"
    # One line under each row it sets; the player's own row says so; a row it has nothing to do with says nothing.
    $rowsSaid = { param($plan, $mine, $model) (@(foreach ($row in 'ray_tracing', 'dlss_rr_shadows', 'upscaler_mode', 'dlss_preset', 'frame_generation') {
                    $line = Get-NativeSixtyRowSaid $row $plan $mine $model 'en'
                    if (-not $line) { '-' } elseif ($line -ceq $NativeEnglish.sixty_mine) { 'mine' } elseif ($line -ceq $NativeEnglish.sixty_held) { 'held' } elseif ($line -ceq $NativeEnglish.sixty_held_rays) { 'radeon' } elseif ($line -match 'draws (\d+) %') { $Matches[1] } else { $line } }) -join ',') }
    $rowsAre = @((& $rowsSaid $p3060 @() 'e'), (& $rowsSaid $p3060Rays @('rays') ''), (& $rowsSaid (Get-NativeSixtyPlan 'NVIDIA GeForce RTX 4070' 12282 2560 1440 $true $false $false 0.5) @() ''),
        (& $rowsSaid (Get-NativeSixtyPlan 'AMD Radeon RX 9070 XT' 16304 1920 1080 $true) @() ''), (& $rowsSaid $null @('rays') '')) -join ' '
    Test-That ($rowsAre -ceq 'held,held,50,-,- mine,held,50,held,- -,-,-,held,- radeon,-,67,-,- -,-,-,-,-') "60 fps: each row it sets says so in one line, and the player's own says that ($rowsAre)"
    # The word "faster" is that model or a lighter one, so it stays as E does (costs_less in begin.rs); "sharper" gives way as a letter does.
    $modelAre = @(foreach ($word in 'e', 'faster', 'sharper', 'm') { if (Get-NativeSixtyRowSaid 'dlss_preset' $p3060 @() $word 'en') { 'held' } else { '-' } }) -join ','
    Test-That ($modelAre -ceq '-,-,held,held') "60 fps: a DLSS model that costs no more stays, and the row does not say otherwise ($modelAre)"
    # Whether the player has rays and Ray Reconstruction at all: by his files, and by himself on a large RTX 50 alone; a Radeon's in Native's own file only.
    $hp = @{ Title = (Join-Path $root 'sixty-has\title'); ClassicIni = (Join-Path $root 'sixty-has\classic.ini') }; Put $hp.ClassicIni "ray_tracing = on`r`ndlss_rr_shadows = on`r`n"; $np = @{ Title = (Join-Path $root 'sixty-has\none'); ClassicIni = '' }
    $has = (@((Test-NativeHasRays $rtx '3' 12282 @{} $hp), (Test-NativeHasRays $rtx '3' 12282 @{} $hp $true), (Test-NativeHasRays $rtx '3' 12282 @{} $np), (Test-NativeHasRays 'NVIDIA GeForce RTX 5080' '3' 16303 @{} $np), (Test-NativeHasRays 'NVIDIA GeForce RTX 5060' '3' 8151 @{} $np),
                (Test-NativeHasRr @{} $hp), (Test-NativeHasRr @{} $np), (Test-NativeRebuildsRays $rtx '3' 12282 @{} $hp)) | ForEach-Object { [int]$_ }) -join ''
    Test-That ($has -ceq '10010101') "60 fps: it is known whether the player has ray tracing and Ray Reconstruction on ($has)"
    # An RTX 4070 at 2560x1440 has what was measured; a Radeon's rays go off though the line names them; a smaller picture of the player's own stays.
    $plans = @((Get-NativeSixtyPlan 'NVIDIA GeForce RTX 4070' 12282 2560 1440 $true), (Get-NativeSixtyPlan 'NVIDIA GeForce RTX 4070' 12282 1920 1080 $true $false $false 0.5), (Get-NativeSixtyPlan 'AMD Radeon RX 9070 XT' 16304 1920 1080 $true $false $false 0 @('rays')),
        (Get-NativeSixtyPlan 'NVIDIA GeForce RTX 4070' 12282 1920 1080 $true $false $true), (Get-NativeSixtyPlan 'NVIDIA GeForce RTX 4070' 12282 0 0 $true) | ForEach-Object { & $planOf $_ }) -join ' '
    Test-That ($plans -ceq 'size+far/58/yes far/50/yes size+far+rays/67/near size+far/58/near size+far/58/yes') "60 fps: the plan for a card that reaches 60, for a Radeon, and beside generated frames ($plans)"
    if ([IO.File]::Exists($real)) { Test-That (-not (Get-NativeRowNote (Read-NativeTable $tree) 'fps60' '1' 'On' 'en').Dim) 'Native has 60 fps' }
    if ([IO.File]::Exists($real)) { Test-That (-not @('1', '2' | Where-Object { (Get-NativeRowNote (Read-NativeTable $tree) 'extra_fps' $_ 'x' 'en').Dim }).Count) 'Native has both steps of Extra fps' }

    # ---- Native on a Radeon: which PC, which card, and what is said where not ----
    $n40 = 'NVIDIA GeForce RTX 4070', 12010; $r6 = 'AMD Radeon RX 6700 XT', 12272; $small = 'AMD Radeon(TM) Graphics', 512
    foreach ($c in @(
            @('NVIDIA alone', @(,$n40), '', 'False||RTX 4070'), @('NVIDIA with a Radeon beside it', @($r6, $n40), '', 'False||RTX 4070'), @('NVIDIA, the Radeon named', @($r6, $n40), 'RX 6700', 'False|pc_other_card|RX 6700 XT'),
            @('RX 6000', @(,$r6), '', 'True||RX 6700 XT'), @('RX 6000 and the unit in the processor', @($small, $r6), '', 'True||RX 6700 XT'), @('the same, that unit named', @($small, $r6), 'Radeon(TM) Graphics', 'True||RX 6700 XT'),
            @('RX 6000 beside an old NVIDIA with more memory', @(@('NVIDIA GeForce GTX 1080 Ti', 11264), @('AMD Radeon RX 6600', 8176)), '', 'True||RX 6600'), @('RX 6000 with 4 GB', @(,@('AMD Radeon RX 6500 XT', 4080)), '', 'True|pc_small_card|RX 6500 XT'),
            @('RX 7000', @(,@('AMD Radeon RX 7800 XT', 16368)), '', 'True||RX 7800 XT'), @('RX 9000', @($small, @('AMD Radeon RX 9070 XT', 16304)), '', 'True||RX 9070 XT'), @('RX 5000', @(,@('AMD Radeon RX 5700 XT', 8176)), '', 'False|pc_old_radeon|RX 5700 XT'),
            @('Vega', @(,@('Radeon RX Vega', 8176)), '', 'False|pc_old_radeon|Vega'), @('the unit in a processor alone', @(,$small), '', 'False|pc_no_nvidia|Graphics'), @('Intel', @(,@('Intel(R) Arc(TM) B580 Graphics', 12216)), '', 'False|pc_no_nvidia|B580 Graphics'))) {
        $p = Complete-NativePc @{ Avx2 = 'yes'; Build = 26100; Named = $c[2]; AnyCard = $false; Cards = @($c[1] | ForEach-Object { @{ Name = $_[0]; MB = [int64]$_[1]; Driver = '' } }) }
        $shut = Get-NativeClosed $p; $want = $c[3] -split '\|'; $name = (Select-NativeCard $p).Name
        Test-That ("$($p.Radeon)" -eq $want[0] -and "$($shut.Key)" -ceq $want[1] -and $name -like "*$($want[2])" -and $p.AnyCard -eq $p.Radeon -and (Get-NativeClosedText $shut 'en') -notmatch '\{\d\}|only') "$($c[0]): Radeon $($p.Radeon), closed '$($shut.Key)', $name"
    }
    # "60 fps" goes by the card Native draws with. This PC shows another one where the screen hangs on it, and with one card nothing is said of it.
    $otherOf = {
        param($cards, $named = '')
        $best = Select-BestCard @(foreach ($c in $cards) { [pscustomobject]@{ Name = $c[0]; DedicatedMB = [int64]$c[1]; DriverVersion = ''; HasMonitor = [bool]$c[2] } }) $named
        $other = Get-NativeOtherCard (Complete-NativePc @{ Avx2 = 'yes'; Build = 26100; Named = $named; AnyCard = $false; Cards = @($cards | ForEach-Object { @{ Name = $_[0]; MB = [int64]$_[1]; Driver = '' } }) }) $best.Name
        "$($best.Name -replace '^.* (?=\w+$)')>$(if ($other) { "$($other.Name -replace '^.* (?=\w+$)')/$($other.MB)" } else { '-' })"
    }
    $rxShown = 'AMD Radeon RX 7800', 16368, $true; $gtxDark = 'NVIDIA GeForce RTX 4060', 8188, $false; $gtxOld = 'NVIDIA GeForce GTX 1080', 8192, $true; $rxDark = 'AMD Radeon RX 6600', 8176, $false
    $said = @((& $otherOf @($rxShown, $gtxDark)), (& $otherOf @($gtxDark, $rxShown)), (& $otherOf @($gtxOld, $rxDark)), (& $otherOf @($rxShown, $gtxDark) '4060'), (& $otherOf @(, $rxShown)), (& $otherOf @(, $gtxDark)), (& $otherOf @(, $gtxOld))) -join ' '
    Test-That ($said -ceq '7800>4060/8188 7800>4060/8188 1080>6600/8176 4060>- 7800>- 4060>- 1080>-') "60 fps: with a Radeon and a GeForce the card Native draws with is known where This PC shows the other one ($said)"
    $asked = @{ At = $null }; $got = @((Test-NativeWentDown '2026-01-02T03:04:05Z' { param($t) $asked.At = $t; $true }), (Test-NativeWentDown '2026-01-02T03:04:05Z' { $false }), (Test-NativeWentDown '' { $true }), (Test-NativeWentDown 'no time' { $true })) -join ' '
    Test-That ($got -ceq 'True False False False' -and $asked.At.ToUniversalTime().ToString('HH:mm:ss') -eq '03:04:05') "the PC went down in a run: only with a mark, and only where Windows says so ($got)"
    $all3 = Get-NativeRadeonFamilies; $keptSeries = $NativeRadeonSeries; $NativeRadeonSeries = @('6')   # (as a family is shut again)
    Test-That ($all3 -ceq 'Radeon RX 6000, Radeon RX 7000, Radeon RX 9000' -and (Get-NativeRadeonFamilies) -ceq 'Radeon RX 6000' -and (Get-NativeClosedText (Get-NativeClosed (Complete-NativePc @{ Avx2 = 'yes'; Build = 26100; Named = ''; AnyCard = $false; Cards = @(@{ Name = 'AMD Radeon RX 7800 XT'; MB = 16368 }) })) 'en') -like '*RX 7800 XT*Radeon RX 6000*') 'one list says which families are open, and the words say it too'
    $NativeRadeonSeries = $keptSeries
    # NVIDIA gets what it always got: AMD's files by Classic's way, and no word of a Radeon.
    $fr = "$root\fsr-two"; foreach ($f in 'loader', 'framegeneration') { Put "$fr\named\amd_fidelityfx_${f}_dx12.dll" }; foreach ($f in 'loader', 'framegeneration', 'upscaler') { Put "$fr\amd-sdk\FidelityFX\bin\amd_fidelityfx_${f}_dx12.dll" }
    $wasFx = $env:VICTORY_FIDELITYFX_DIR; $env:VICTORY_FIDELITYFX_DIR = "$fr\named"
    try { $a = New-NativeStart "$root\fake.exe" 'run' $place '' @{} $fr; $b = New-NativeStart "$root\fake.exe" 'run' $place '' @{ XIAOHU_NATIVE_ANY_CARD = '1' } $fr } finally { if ($wasFx) { $env:VICTORY_FIDELITYFX_DIR = $wasFx } else { Remove-Item Env:VICTORY_FIDELITYFX_DIR -ErrorAction SilentlyContinue } }
    Test-That ($a.EnvironmentVariables['XIAOHU_NATIVE_FSR_PATH'] -ieq "$fr\named" -and $b.EnvironmentVariables['XIAOHU_NATIVE_FSR_PATH'] -ieq "$fr\amd-sdk\FidelityFX\bin" -and -not @($a.EnvironmentVariables.Keys | Where-Object { $_ -match 'ANY_CARD|NATIVE_RECORD|NATIVE_ADAPTER' }).Count) "AMD's files: for NVIDIA the folder of always, for a Radeon the one with the upscaler ($($a.EnvironmentVariables['XIAOHU_NATIVE_FSR_PATH']) $($b.EnvironmentVariables['XIAOHU_NATIVE_FSR_PATH']))"

    # ---- After an import into Classic: is Native to be asked about ----
    $c = New-Case 'import'; Put-Save "$($c.Real)\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('imported'); $withExe = "$root\import-repo"; Put "$withExe\$NativeProgram"
    $got = @((Get-ImportOffer $c.Place $withExe 'classic'), (Get-ImportOffer $c.Place $withExe 'native'), (Get-ImportOffer $c.Place "$root\none" 'native'))
    $r1 = Copy-Case $c; Put-Save "$($c.Real)\$user\$(& $of 'SARC0001')\v2" 'SARC0001' @('imported later')
    $got += (Get-ImportOffer $c.Place $withExe 'classic'), (Get-ImportOffer $c.Place $withExe 'native')
    $r2 = Copy-ClassicSaves $c.Place $c.Game -Running { $false }; $r3 = Copy-ClassicSaves $c.Place $c.Game -Again -Running { $false }
    Test-That (($got -join ',') -ceq ',first,,ask,ask' -and $r1.State -eq 'copied' -and $r2.State -eq 'kept' -and $r3.State -eq 'copied' -and $r3.Aside -and [IO.Directory]::Exists($r3.Aside)) "Native would keep its own after an import: it is asked, and what it had is put aside ($($got -join ',') $($r1.State) $($r2.State) $($r3.State))"

    # ---- The Saves page: which engine has which saves ----
    $c = New-Case 'page'; $cs = "$($c.Real)\saves"; $in = "$($c.Real)\$user"; $when = New-Object DateTime(2026, 12, 5, 10, 30, 0)
    $n0 = Get-SaveCount $cs; $p0 = Get-EngineSavesText $c.Place $cs 'classic' 'en'
    foreach ($s in @('SARC0001', 1), @('SARC0001', 2), @('SARC0002', 1), @('SettingsProfileSettings', 1)) { Put-Save "$in\$(& $of $s[0])\v$($s[1])" $s[0] @("part $($s[1])") }
    foreach ($m in [IO.Directory]::GetFiles($in, 'manifest', 'AllDirectories')) { [IO.File]::SetLastWriteTime($m, $when.AddDays(-1)) }
    [IO.File]::SetLastWriteTime("$in\$(& $of 'SettingsProfileSettings')\v1\manifest", $when.AddDays(9)); [IO.File]::SetLastWriteTime("$in\$(& $of 'SARC0001')\v2\manifest", $when)
    $n1 = Get-SaveCount $cs; $p1 = Get-EngineSavesText $c.Place $cs 'native' 'en'
    $r = Copy-Case $c; Put-Save "$in\$(& $of 'SARC0003')\v1" 'SARC0003' @('by hand')
    $p2 = @((Get-EngineSavesText $c.Place $cs 'native' 'en') -split "`n`n"); $p3 = @((Get-EngineSavesText $c.Place $cs 'classic' 'en') -split "`n`n")
    Test-That ($n0.Saves -eq 0 -and $null -eq $n0.Last -and $n1.Saves -eq 2 -and $n1.Last -eq $when) "saves are counted without the settings, the last one by its newest version ($($n0.Saves) $($n1.Saves) $($n1.Last))"
    Test-That ($p0.Contains('Saves in Native: none yet.') -and -not $p0.Contains($NativeEnglish.page_first) -and $p1.Contains("Saves in Native: none yet. $($NativeEnglish.page_first)") -and $p1.Contains("Saves in Classic: 2. Last written: $($when.ToString('g')).`n$cs")) 'the page says that Native has none yet, and that it takes over those of Classic where there are some'
    Test-That ($r.State -eq 'copied' -and $p2.Count -eq 4 -and $p2[0] -ceq 'PLAY starts Native now and loads the saves of Native alone.' -and $p2[1] -like "Saves in Native: 2. *$($c.Title)\saves" -and $p2[2] -like "Saves in Classic: 3. *$cs" -and $p2[3] -ceq $NativeEnglish.page_apart -and $p3[1] -ceq $p2[2] -and $p3[2] -ceq $p2[1]) "a save put into Classic by hand is counted there alone, and the engine PLAY starts stands first ($($p2[1]) $($p2[2]))"
    # Chosen engine's save & backup folder on the Saves page, default and moved, and what "Open Save Folder" opens.
    $cp = @{ DataDir = $c.Data; TitleDir = $c.Real; SavesDir = $cs; BackupsDir = "$($c.Real)\save-backups"; Trouble = '' }
    $epDef = Get-EngineSavePaths @{} $withExe 'native' $cp
    $epMoved = Get-EngineSavePaths @{ XIAOHU_NATIVE_DATA_DIR = "$($c.Dir)\moved-native" } $withExe 'native' $cp
    $epHomeStay = Get-EngineSavePaths @{ XIAOHU_HOME = "$($c.Dir)\moved-home" } $withExe 'native' $cp
    Put "$($c.Dir)\moved-home\data\.game-7952987A-in-use" '1'
    $epHome = Get-EngineSavePaths @{ XIAOHU_HOME = "$($c.Dir)\moved-home" } $withExe 'native' $cp
    $epCl = Get-EngineSavePaths @{} $withExe 'classic' $cp
    $epNoNat = Get-EngineSavePaths @{} "$root\none" 'native' $cp
    $epBad = Get-EngineSavePaths @{ XIAOHU_NATIVE_DATA_DIR = "$appHome\data\in" } $withExe 'native' $cp
    Test-That ($epDef.Engine -eq 'native' -and $epDef.ShowEngine -and $epDef.SavesDir -eq "$appHome\data-native\7952987A\saves" -and $epDef.BackupsDir -eq "$appHome\data-native\7952987A\save-backups" -and $epMoved.SavesDir -eq "$($c.Dir)\moved-native\7952987A\saves" -and $epHomeStay.SavesDir -eq "$appHome\data-native\7952987A\saves" -and $epHome.SavesDir -eq "$($c.Dir)\moved-home\data-native\7952987A\saves") "Saves page path follows Native, both usual and moved ($($epDef.SavesDir) | $($epMoved.SavesDir) | $($epHome.SavesDir))"
    Test-That ($epCl.Engine -eq 'classic' -and $epCl.ShowEngine -and $epCl.SavesDir -eq $cs -and $epNoNat.Engine -eq 'classic' -and -not $epNoNat.ShowEngine -and $epNoNat.SavesDir -eq $cs -and [bool]$epBad.Trouble) "Classic and missing-Native fall back cleanly, and folder trouble is carried ($($epCl.Engine)/$($epCl.ShowEngine) $($epNoNat.Engine)/$($epNoNat.ShowEngine))"
    $otNone = Get-EngineSaveOpenTarget $epMoved
    [void][IO.Directory]::CreateDirectory($epMoved.DataDir); $otData = Get-EngineSaveOpenTarget $epMoved
    [void][IO.Directory]::CreateDirectory($epMoved.TitleDir); $otTitle = Get-EngineSaveOpenTarget $epMoved; $otBakTitle = Get-EngineSaveOpenTarget $epMoved -Backups
    [void][IO.Directory]::CreateDirectory($epMoved.SavesDir); [void][IO.Directory]::CreateDirectory($epMoved.BackupsDir)
    $otSaves = Get-EngineSaveOpenTarget $epMoved; $otBak = Get-EngineSaveOpenTarget $epMoved -Backups; $otBad = Get-EngineSaveOpenTarget $epBad
    Test-That ($otNone -eq '' -and $otData -eq $epMoved.DataDir -and $otTitle -eq $epMoved.TitleDir -and $otSaves -eq $epMoved.SavesDir -and $otBakTitle -eq $epMoved.TitleDir -and $otBak -eq $epMoved.BackupsDir -and $otBad -eq '' -and -not $otSaves.StartsWith('\\?\')) "Open Save/Backups Folder opens the chosen engine's folder with fallback and stops on trouble ($otSaves | $otBak)"
    Test-That ((Get-NativeText 'save_folder_for' @((Get-NativeText 'native' @() 'en')) 'en') -ceq 'SAVE FOLDER (Native)' -and (Get-NativeText 'save_folder_for' @((Get-NativeText 'classic' @() 'en')) 'en') -ceq 'SAVE FOLDER (Classic)' -and (Get-NativeText 'backups_folder_for' @((Get-NativeText 'native' @() 'de')) 'de') -like '*Native*') 'folder labels carry the chosen engine''s name in the player''s language'
    # Saves page read-only summary + open target on Unicode, long (>260), read-only, and cloud-synchronised folders.
    $uniSeg = "$([char]0x00DC)bung-$([char]0x0418)$([char]0x0433)$([char]0x0440)$([char]0x044B)-$([char]0x5B58)$([char]0x6863)"
    $uniData = Join-Path $c.Dir "$uniSeg\data-native"
    $epUni = Get-EngineSavePaths @{ XIAOHU_NATIVE_DATA_DIR = $uniData } $withExe 'native' $cp
    Put-Save "$($epUni.TitleDir)\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('uni')
    Put-Save "$($epUni.TitleDir)\$user\$(& $of 'SettingsProfileSettings')\v1" 'SettingsProfileSettings' @('uni-set')
    Put "$($epUni.BackupsDir)\saves-backup-20261230-101010.zip" 'zip'
    [void][IO.Directory]::CreateDirectory("$($epUni.BackupsDir)\saves-20261230-101010")
    $uniWas = Get-TreeText $uniData
    $uniSum = Get-EngineSaveSummary $epUni; $uniOpen = Get-EngineSaveOpenTarget $epUni; $uniBakOpen = Get-EngineSaveOpenTarget $epUni -Backups
    Test-That (-not $epUni.Trouble -and $uniSum.SavesExists -and $uniSum.Containers -eq 1 -and $uniSum.Backups -eq 2 -and $uniOpen -ceq $epUni.SavesDir -and $uniBakOpen -ceq $epUni.BackupsDir -and (Get-TreeText $uniData) -ceq $uniWas) "Saves page reads and opens Unicode save/backup folders without writing ($($uniSum.Containers)/$($uniSum.Backups))"
    $longData = Join-Path $c.Dir ((@('longdir-0123456789abcdef') * 9) -join '\')
    $epLong = Get-EngineSavePaths @{ XIAOHU_NATIVE_DATA_DIR = $longData } $withExe 'native' $cp
    $longSlot = ConvertTo-LongPath "$($epLong.TitleDir)\$user\$(& $of 'SARC0001')\v1" 300
    Put-Save $longSlot 'SARC0001' @('deep')
    $longSum = Get-EngineSaveSummary $epLong; $longOpen = Get-EngineSaveOpenTarget $epLong
    Test-That ($epLong.SavesDir.Length -gt 240 -and $longSum.SavesExists -and $longSum.Containers -eq 1 -and $longOpen -ceq $epLong.SavesDir -and -not $longOpen.StartsWith('\\?\')) "Saves page reads long paths (>240 chars) and hands Explorer a plain path ($($epLong.SavesDir.Length) chars, $($longSum.Containers))"
    $roData = Join-Path $c.Dir 'ro-native'
    $epRo = Get-EngineSavePaths @{ XIAOHU_NATIVE_DATA_DIR = $roData } $withExe 'native' $cp
    Put-Save "$($epRo.TitleDir)\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('ro')
    $roFile = "$($epRo.TitleDir)\$user\$(& $of 'SARC0001')\v1\0"
    $roWas = Get-TreeText $roData
    $roAclWas = Get-Acl -LiteralPath $roData
    $roDeny = New-Object Security.AccessControl.FileSystemAccessRule(([Security.Principal.WindowsIdentity]::GetCurrent().Name), 'WriteData,CreateFiles,CreateDirectories,AppendData', 'ContainerInherit,ObjectInherit', 'None', 'Deny')
    try {
        [IO.File]::SetAttributes($roFile, [IO.FileAttributes]::ReadOnly)
        $roAcl = Get-Acl -LiteralPath $roData; $roAcl.AddAccessRule($roDeny); Set-Acl -LiteralPath $roData -AclObject $roAcl
        $roSum = Get-EngineSaveSummary $epRo; $roOpen = Get-EngineSaveOpenTarget $epRo
        Test-That (-not $epRo.Trouble -and $roSum.SavesExists -and $roSum.Containers -eq 1 -and $roOpen -ceq $epRo.SavesDir) "Saves page reads and targets a read-only folder without writing ($($roSum.Containers))"
    } finally {
        try { Set-Acl -LiteralPath $roData -AclObject $roAclWas } catch { }
        try { [IO.File]::SetAttributes($roFile, [IO.FileAttributes]::Normal) } catch { }
    }
    Test-That ((Get-TreeText $roData) -ceq $roWas) 'read-only Saves page lookup left the folder unchanged'
    $clDir = Join-Path $c.Dir 'cloud-page'
    [void][IO.Directory]::CreateDirectory($clDir)
    $clData = Join-Path $clDir 'data-native'
    $epCloud = Get-EngineSavePaths @{ XIAOHU_NATIVE_DATA_DIR = $clData } $withExe 'native' $cp
    Put-Save "$($epCloud.TitleDir)\$user\$(& $of 'SARC0001')\v1" 'SARC0001' @('cloud-page')
    $clReg = ''
    try { if (('XiaohuCloudTest' -as [type]) -and [XiaohuCloudTest]::Register($clDir) -eq 0) { $clReg = $clDir } } catch { }
    if ($clReg) {
        try {
            foreach ($p in @([IO.Directory]::GetFileSystemEntries($clDir, '*', 'AllDirectories') | Sort-Object Length -Descending)) { [void][XiaohuCloudTest]::Convert($p) }
            $clWas = Get-TreeText $clData
            $epCloud2 = Get-EngineSavePaths @{ XIAOHU_NATIVE_DATA_DIR = $clData } $withExe 'native' $cp
            $clSum = Get-EngineSaveSummary $epCloud2; $clOpen = Get-EngineSaveOpenTarget $epCloud2
            Test-That (-not $epCloud2.Trouble -and $clSum.SavesExists -and $clSum.Containers -eq 1 -and $clOpen -ceq $epCloud2.SavesDir -and (Get-TreeText $clData) -ceq $clWas) "Saves page handles a cloud-synchronised folder without trouble or writes ($($epCloud2.Trouble) $($clSum.Containers))"
        } finally { [void][XiaohuCloudTest]::CfUnregisterSyncRoot($clReg) }
    }

    # ---- Both have saves: whose last one is newer, and nothing is written by the look ----
    $c = New-Case 'older'; $in = "$($c.Real)\$user\$(& $of 'SARC0001')"; $day = New-Object DateTime(2026, 12, 5, 10, 30, 0)
    $at = { param($dir, $time) [IO.File]::SetLastWriteTime("$dir\manifest", $time) }
    Put-Save "$in\v1" 'SARC0001' @('first'); & $at "$in\v1" $day
    $b0 = Get-BothSaves $c.Place $c.Game
    $r1 = Copy-Case $c; $b1 = Get-BothSaves $c.Place $c.Game
    # (Played on in Classic since; Native's copy is from the day before.)
    foreach ($m in [IO.Directory]::GetFiles("$($c.Title)\saves", 'manifest', 'AllDirectories')) { [IO.File]::SetLastWriteTime($m, $day.AddDays(-1)) }
    Put-Save "$in\v2" 'SARC0001' @('played on'); & $at "$in\v2" $day.AddDays(2)
    $looked = Get-TreeText $c.Dir; $b2 = Get-BothSaves $c.Place $c.Game; $looked = $looked -ceq (Get-TreeText $c.Dir)
    $t2 = Get-BothSavesText $b2 'en'
    # (Another profile of Native played later: its saves are no older copy.)
    $p2At = "$($c.Title)\profiles\p2\$user\$(& $of 'SARC0001')\v1"; Put-Save $p2At 'SARC0001' @('second player'); & $at $p2At $day.AddDays(3)
    $b3 = Get-BothSaves $c.Place $c.Game; $t3 = Get-BothSavesText $b3 'en'
    $r4 = Copy-Case $c -Again; $b4 = Get-BothSaves $c.Place $c.Game
    $b5 = Get-BothSaves @{ Trouble = 'x' } $c.Game
    Test-That ($null -eq $b0 -and $r1.State -eq 'copied' -and -not $b1.Newer -and $b2.Newer -and $looked -and $b2.Mark -ceq "$($day.AddDays(2).ToUniversalTime().Ticks)" -and -not $b3.Newer -and $b3.Native.Saves -eq 2 -and $r4.State -eq 'copied' -and $r4.Same -and [IO.Directory]::Exists($r4.Aside) -and -not $b4.Newer -and $null -eq $b5) "Native's saves are older only where Classic's last one is newer than any of its own, and a new copy ends that ($($b1.Newer) $($b2.Newer) $($b3.Newer) $($b4.Newer) $($r4.State))"
    Test-That ($t2 -ceq "Classic has newer saves than Native.`nSaves in Classic: 1. Last written: $($day.AddDays(2).ToString('g')).`nSaves in Native: 1. Last written: $($day.AddDays(-1).ToString('g'))." -and $t3 -cnotlike "*$($NativeEnglish.saves_newer)*") "both are said with their dates ($($t2 -replace "`n", ' '))"

    # ---- Native settings read / selective reset / undo (guarded by Assert-NativeWrite) ----
    $nc = New-Case 'mode-reset'
    [void][IO.Directory]::CreateDirectory($nc.Title)
    [void][IO.Directory]::CreateDirectory($nc.Real)
    Put "$($nc.Real)\settings.ini" "[picture]`r`nresolution = 1920x1080`r`n"
    $classicSnap = Get-TreeText $nc.Data
    $nIni = Join-Path $nc.Title 'settings.ini'
    $nMenu = Join-Path $nc.Title 'menu_style.ini'
    $seedNIni = "; Native note`r`n[picture]`r`nresolution = 1920x1080 ; mine`r`nframe_generation = 2x`r`nglobal_illumination_quality = high`r`n"
    $seedNMenu = "console = series-s`r`nlanguage = de`r`n"
    Put $nIni $seedNIni; Put $nMenu $seedNMenu
    $nr = Read-NativeKeptRows $nc.Place
    Test-That ($nr.Ini['resolution'] -eq '1920x1080' -and $nr.Ini['frame_generation'] -eq '2x' -and $nr.Menu['console'] -eq 'series-s') 'Read-NativeKeptRows reads Native settings.ini and menu_style.ini'
    $okIni = Set-NativeIniKeysDefault $nIni @('resolution', 'frame_generation') $nc.Place
    $okMenu = Remove-NativeMenuKeys $nMenu @('console') $nc.Place
    $nrAfter = Read-NativeKeptRows $nc.Place
    Test-That ($okIni -and $okMenu -and (-not $nrAfter.Ini.ContainsKey('resolution')) -and (-not $nrAfter.Ini.ContainsKey('frame_generation')) -and $nrAfter.Ini['global_illumination_quality'] -eq 'high' -and ([IO.File]::ReadAllText($nIni) -like '*; mine*') -and (-not $nrAfter.Menu.ContainsKey('console')) -and $nrAfter.Menu['language'] -eq 'de') 'Set-NativeIniKeysDefault and Remove-NativeMenuKeys reset only targeted mode keys and keep comments and other choices'
    $refused = $false; try { $null = Set-NativeIniKeysDefault "$($nc.Real)\settings.ini" @('resolution') $nc.Place } catch { $refused = $true }
    Test-That ($refused -and (Get-TreeText $nc.Data) -ceq $classicSnap) 'Native settings reset refuses paths outside Native data folder and never touches Classic'
    $null = Restore-NativeBackupFile $nIni ($utf8.GetBytes($seedNIni)) $true $nc.Place
    $null = Restore-NativeBackupFile $nMenu ($utf8.GetBytes($seedNMenu)) $true $nc.Place
    Test-That (([IO.File]::ReadAllText($nIni) -ceq $seedNIni) -and ([IO.File]::ReadAllText($nMenu) -ceq $seedNMenu)) 'Restore-NativeBackupFile restores Native settings.ini and menu_style.ini byte for byte'

    # ---- "Full resolution": all of the screen's pixels ----
    $fullSizes = @(foreach ($s in @(3440, 1440), @(2560, 1440), @(3840, 2160), @(1920, 1080), @(5120, 1440), @(5120, 2880), @(3072, 1920), @(1366, 768), @(1024, 600), @(0, 0)) {
            $f = Get-NativeFullSize $s[0] $s[1]; if ($f) { "$($f.Size):$($f.DrawW)x$($f.DrawH):$([int]$f.Whole)" } else { '-' } }) -join ' '
    Test-That ($fullSizes -ceq '3440x1440:3440x1440:1 2560x1440:2560x1440:1 3840x2160:3840x2160:1 1920x1080:1920x1080:1 5120x1440:4096x1152:0 3840x2160:3840x2160:0 2880x1800:2880x1800:0 1280x720:1280x720:0 - -') "full resolution: the screen's own size, or the largest of its shape ($fullSizes)"
    $settingsRs = Join-Path $tree 'native\crates\xiaohu-native-game\src\settings.rs'
    if ([IO.File]::Exists($settingsRs)) {
        $rsRow = [regex]::Match([IO.File]::ReadAllText($settingsRs), '(?s)key: "resolution",.*?choices: &\[(.*?)\n        \],').Groups[1].Value
        $rsSizes = @([regex]::Matches($rsRow, 'c\("(\d+x\d+)"') | ForEach-Object { $_.Groups[1].Value }) -join ' '
        Test-That ($rsSizes -and $rsSizes -ceq ($NativeSizes -join ' ')) "full resolution: the launcher knows every size of Native's row and no other ($rsSizes)"
    }
    # ---- The modes on a screen that is not 16:9 (the same screens as in settings\shape.rs) ----
    $filled = @(foreach ($s in @(1920, 1080), @(3840, 2160), @(3440, 1440), @(2560, 1080), @(3840, 1600), @(5120, 1440), @(5120, 2160), @(2560, 1600), @(2880, 1920), @(1280, 1024), @(0, 0)) {
            "$(Get-NativeFilledSize '1920x1080' $s[0] $s[1])/$(Get-NativeFilledSize '2560x1440' $s[0] $s[1])" }) -join ' '
    Test-That ($filled -ceq ('1920x1080/2560x1440 1920x1080/2560x1440 2560x1080/3440x1440 2560x1080/2560x1080 2560x1080/3440x1440 3840x1080/5120x1440 2560x1080/3440x1440 1920x1200/2560x1600 ' +
            '1920x1080/2160x1440 1920x1080/2560x1440 1920x1080/2560x1440')) "a mode's picture on a screen of another shape is the one Native makes ($filled)"
    $wide = @((Get-NativeModeWords 'Series X 1440p (no frame gen)' 3440 1440), (Get-NativeModeWords '2560x1440 output without frame generation.' 3440 1440), (Get-NativeModeWords 'Series X 1440p (no frame gen)' 2560 1440),
        (Get-NativeModeWords 'Series X 1440p (no frame gen)' 3440 1440 $true), (Get-NativeModeWords '1080p output with frame generation.' 3440 1440 $true), (Get-NativeModeWords 'Series S 1080p + frame gen' 5120 1440 $true)) -join '|'
    Test-That ($wide -ceq 'Series X 3440x1440 (no frame gen)|3440x1440 output without frame generation.|Series X 1440p (no frame gen)|Series X 1440p (no frame gen)|2560x1080 output with frame generation.|Series S 1080p + frame gen') "the modes' cards say it ($wide)"
    $rowsOf = { param($Rows) (@($Rows.Keys | Sort-Object | ForEach-Object { "$($_.Substring(14))=$($Rows[$_])" }) -join ' ') }
    $fullRows = @((& $rowsOf (Get-NativeFullRows (Get-NativeFullSize 3440 1440) '1')), (& $rowsOf (Get-NativeFullRows (Get-NativeFullSize 5120 1440) 'dlaa')), (& $rowsOf (Get-NativeFullRows $null '1')))
    Test-That (($fullRows -join '|') -ceq ('FRAME_GENERATION=off PC_SCALE=1 RESOLUTION=3440x1440 SUPERSAMPLING=0 UPSCALER=off UPSCALER_SCALE=native|' +
            'FRAME_GENERATION=off PC_SCALE=0.8 RESOLUTION=5120x1440 SUPERSAMPLING=0 UPSCALER=dlss UPSCALER_SCALE=0.8|FRAME_GENERATION=off PC_SCALE=1 SUPERSAMPLING=0 UPSCALER=off UPSCALER_SCALE=native')) "full resolution: what Native is told ($($fullRows -join '|'))"
    $fullKinds = @(foreach ($v in '1', 'dlaa', ' DLAA ', '0', '', 'on') { "[$(Get-NativeFullKind @{ $NativeFullKey = $v })]" }) + "[$(Get-NativeFullKind $null)]" -join ''
    Test-That ($fullKinds -ceq '[1][dlaa][dlaa][][][][]') "full resolution: only its two words switch it on ($fullKinds)"
    $fullSaid = @(foreach ($p in @(3840, 2160, 16303), @(3840, 2160, 24142), @(3440, 1440, 12282), @(3440, 1440, 16303), @(2560, 1440, 8188), @(2560, 1440, 12282), @(1920, 1080, 8188), @(3840, 2160, 0)) {
            $t = Get-NativeFullSaid (Get-NativeFullSize $p[0] $p[1]) $p[2]; "$([int]($t -like '*under 30 to 40 frames*'))$([int]($t -like '*GB of memory*'))" }) -join ' '
    Test-That ($fullSaid -ceq '11 10 01 00 01 00 00 10') "full resolution: 4K and a small memory are warned of, nothing else ($fullSaid)"
    $wide12 = @(foreach ($p in @(3440, 1440, 12227), @(3840, 1600, 12227), @(3440, 1440, 16303), @(2560, 1440, 12227), @(3840, 2160, 12227), @(3440, 1440, 0)) {
            [int]((Get-NativeFullSaid (Get-NativeFullSize $p[0] $p[1]) $p[2]) -like '*near 30 frames a second*DLSS Quality or Balanced*') }) -join ''
    Test-That ($wide12 -ceq '110000') "full resolution: ~5M pixels on 12 GB warns about fps and points to DLSS Quality or Balanced ($wide12)"
    Test-That ($null -eq (Get-BetterPictureOffer '3' @{ CanUpgrade = $true; Mode = '1'; NativeSize = '' } 'native' $false @{ $NativeFullKey = '1' } $null $null)) 'full resolution: no better picture is offered beside it'
    # It is told to Native over what the player chose by name, and no file is needed for it.
    $fullPsi = New-NativeStart $exe (Get-NativeArguments 'run' 'D:\My Game\game_scarlett_master.exe') (Get-NativePlace @{} $repo) 'D:\My Game' (Get-NativeFullRows (Get-NativeFullSize 2560 1440) '1') $repo @{ XIAOHU_NATIVE_RESOLUTION = '1920x1080'; XIAOHU_NATIVE_FRAME_GENERATION = '4x' }
    Test-That ($fullPsi.EnvironmentVariables['XIAOHU_NATIVE_RESOLUTION'] -ceq '2560x1440' -and $fullPsi.EnvironmentVariables['XIAOHU_NATIVE_FRAME_GENERATION'] -ceq 'off') 'full resolution: it goes before the same names in victory-settings.txt'
    # Every sentence of it has its words in every language.
    $fullText = ([IO.File]::ReadAllText((Join-Path $tree 'locales\en.json'), [Text.Encoding]::UTF8) | ConvertFrom-Json).messages
    $fullForms = @($fullText.PSObject.Properties | Where-Object { $_.Name -like 'launcher.ui.full_res*' } | ForEach-Object { '\A' + ([regex]::Escape($_.Value) -replace '\\\{\d\}', '\d+') + '\z' })
    $fullLost = @(foreach ($p in @(3840, 2160, 16303), @(5120, 1440, 16303), @(3440, 1440, 12227), @(3072, 1920, 8188), @(0, 0, 0)) {
            foreach ($t in ((Get-NativeFullSaid (Get-NativeFullSize $p[0] $p[1]) $p[2]) -csplit '(?<=[.!?)]) (?=[A-Z])')) { if (-not @($fullForms | Where-Object { $t -cmatch $_ }).Count) { $t } } })
    Test-That (-not $fullLost.Count) "full resolution: every sentence has a key ($($fullLost -join ' / '))"

    # "60 fps": the later click counts, in the launcher or in F1.
    $sixtySeed = "console = series-s`r`nfps60 = 1`r`noptimised = 1`r`n"
    Put $nMenu $sixtySeed; Put "$($nc.Title)\playing" ''
    $holds = New-Object IO.FileStream("$($nc.Title)\playing", [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
    try { $sixtySaid = @(Clear-NativeSixtyKept $nc.Place) } finally { $holds.Dispose() }
    $sixtyLeft = [IO.File]::ReadAllText($nMenu) -ceq $sixtySeed
    $sixtySaid += (Clear-NativeSixtyKept $nc.Place), (Clear-NativeSixtyKept $nc.Place), (Clear-NativeSixtyKept $null)
    Test-That (($sixtySaid -join ' ') -ceq 'plays gone none none' -and $sixtyLeft -and [IO.File]::ReadAllText($nMenu) -ceq "console = series-s`r`noptimised = 1`r`n") "60 fps clicked in the launcher takes F1's older word for it away, and nothing else ($($sixtySaid -join ' '))"
    # Native's note of a Radeon lost with it on goes when it is turned on, and stays while Native runs.
    $lostAt = "$($nc.Title)\$NativeSixtyLostFile"; $sixtyLost = @(Test-NativeSixtyLost $nc.Place); Put $lostAt '0'
    $holds = New-Object IO.FileStream("$($nc.Title)\playing", [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
    try { $sixtyLost += (Clear-NativeSixtyKept $nc.Place $true), (Test-NativeSixtyLost $nc.Place) } finally { $holds.Dispose() }
    # Turned off it stays, with and without a word of F1's: by it the next start alone goes without ray tracing.
    $sixtyLost += (Clear-NativeSixtyKept $nc.Place $false), (Test-NativeSixtyLost $nc.Place); Put $nMenu $sixtySeed
    $sixtyLost += (Clear-NativeSixtyKept $nc.Place $false), (Test-NativeSixtyLost $nc.Place), ([IO.File]::ReadAllText($nMenu) -cmatch 'fps60')
    $sixtyLost += (Clear-NativeSixtyKept $nc.Place $true), (Test-NativeSixtyLost $nc.Place), (Test-NativeSixtyLost $null)
    Test-That (($sixtyLost -join ' ') -ceq 'False plays True none True gone True False gone False False') "60 fps: turning it on takes the note of a lost Radeon away, turning it off leaves it ($($sixtyLost -join ' '))"
    # A row changed in the launcher while "60 fps" is on is the player's own from then on: one line of Native's menu_style.ini, and no other line changes.
    Put $nMenu "console = series-s`r`nfps60 = 1`r`n"
    $holds = New-Object IO.FileStream("$($nc.Title)\playing", [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
    try { $mineSaid = @(Add-NativeSixtyMine $nc.Place @('ray_tracing')) } finally { $holds.Dispose() }
    $mineSaid += (Add-NativeSixtyMine $nc.Place @('ray_tracing')), (Add-NativeSixtyMine $nc.Place @('ray_tracing')), (Add-NativeSixtyMine $nc.Place @('upscaler_mode', 'dlss_rr_shadows', 'volume')), (Add-NativeSixtyMine $nc.Place @('volume', 'fps60')),
        (Add-NativeSixtyMine $nc.Place @('ray_tracing') $true), (Add-NativeSixtyMine $null @('ray_tracing'))
    $mineIs = [IO.File]::ReadAllText($nMenu)
    $mineRead = "$((Get-NativeSixtyMine $nc.Place) -join ',') $((Get-NativeSixtyMine $nc.Place $true) -join ',') $(@(Get-NativeSixtyMine $null).Count)"
    Test-That (($mineSaid -join ' ') -ceq 'plays kept none kept none none none' -and $mineIs -ceq "console = series-s`r`nfps60 = 1`r`nfps60_mine = rays,reconstruction,scale`r`n" -and $mineRead -ceq 'rays,reconstruction,scale reconstruction,scale 0') "60 fps: a row changed beside it in the launcher is the player's own from then on, and one line says so ($($mineSaid -join ' '); $mineRead)"
    # A click on "60 fps" itself, off or on, takes that line out with F1's word: it has every row again. Off leaves no line of it behind.
    $mineGone = @(Clear-NativeSixtyKept $nc.Place $false); $mineGone += [IO.File]::ReadAllText($nMenu) -ceq "console = series-s`r`n"
    Put $nMenu "console = series-s`r`nfps60_mine = rays`r`n"; $mineGone += (Clear-NativeSixtyKept $nc.Place $true), ([IO.File]::ReadAllText($nMenu) -ceq "console = series-s`r`n"), (Clear-NativeSixtyKept $nc.Place $true)
    Test-That (($mineGone -join ' ') -ceq 'gone True gone True none') "60 fps: a click on it forgets the player's own rows, and off leaves no line of it ($($mineGone -join ' '))"
    # Where Native has not kept a row of its menu yet, the file is made with that one line.
    [IO.File]::Delete($nMenu); $mineNew = @((Add-NativeSixtyMine $nc.Place @('dlss_preset')), ([IO.File]::ReadAllText($nMenu) -ceq "fps60_mine = model`n"))
    Test-That (($mineNew -join ' ') -ceq 'kept True') "60 fps: the line is written where the menu has no file yet ($($mineNew -join ' '))"
    # (The window says which of the two it was.)
    Test-That ([IO.File]::ReadAllText((Join-Path $scripts 'launcher-gui.ps1')).Contains('("$($Choices[''fps60''].Value)" -eq ''on'')')) '60 fps: the window tells whether it was turned on'
    [IO.File]::Delete("$($nc.Title)\playing"); Put $nMenu $seedNMenu

    # Every other row of the settings page: the same. Where it stands in Native's files says the table; what Native has no word for leaves F1's choice.
    $rowsAt = Join-Path $nc.Dir 'with-table'
    Put "$rowsAt\scripts\classic-settings.txt" ("upscaler | part | a | set upscaler | off,0;dlss,1;fsr,2;xess,3=- |`nupscaler_mode | same | a | set upscaler_mode | native;quality;0.33..1 |`nvsync | mapped | a | menu tearing | off=1;on=0 |`n" +
        "frame_generation | same | a | set frame_generation | off,0;2x,2;3x,3 |`nadaptive_frame | mapped | a | set quicker_controls | @switch |`nconsole_pace | classic | a | | |`nbind_a | part | a | pad bind_a | pad:* |`n")
    $rowsIni = "[picture]`r`nupscaler = off`r`nupscaler_mode = quality ; mine`r`nframe_generation = 3x`r`nquicker_controls = on`r`ngamma = 3`r`n[controller]`r`nbind_a = pad:b`r`n"
    $rowsMenu = "tearing = 1`r`nconsole = series-s`r`n"
    $rowsGot = foreach ($c in @(@{ upscaler_mode = @{ Value = '0.71' } }, $false), @(@{ upscaler_mode = @{ Value = 'default' } }, $false), @(@{ upscaler = @{ Value = 'xess' } }, $false), @(@{ frame_generation = @{ Value = '2x' } }, $false), @(@{ frame_generation = @{ Value = '2x' } }, $true),
            @(@{ vsync = @{ Value = 'on' }; adaptive_frame = @{ Value = 'off' } }, $false), @(@{ console_pace = @{ Value = 'on' }; bind_a = @{ Value = 'pad:x' }; nobodys = @{ Value = '1' } }, $false)) {
        Put $nIni $rowsIni; Put $nMenu $rowsMenu
        $is = Clear-NativeKeptRows $nc.Place $rowsAt $c[0] $c[1]
        $left = Read-NativeKeptRows $nc.Place
        "$is $(@(@($left.Ini.Keys) + @($left.Menu.Keys) | Where-Object { $_ -in 'upscaler', 'upscaler_mode', 'frame_generation', 'quicker_controls', 'tearing' } | Sort-Object) -join ',')$(if ($left.Ini['gamma'] -ne '3' -or $left.Ini['bind_a'] -ne 'pad:b' -or $left.Menu['console'] -ne 'series-s') { ' MORE CHANGED' })"
    }
    $rowsAll = 'frame_generation,quicker_controls,tearing,upscaler,upscaler_mode'
    Test-That (($rowsGot -join '|') -ceq "gone frame_generation,quicker_controls,tearing|gone frame_generation,quicker_controls,tearing,upscaler|none $rowsAll|gone quicker_controls,tearing,upscaler,upscaler_mode|none $rowsAll|gone frame_generation,upscaler,upscaler_mode|none $rowsAll") "a row changed in the launcher takes F1's older word for it away, and nothing else ($($rowsGot -join '|'))"
    Put $nIni $rowsIni; Put "$($nc.Title)\playing" ''
    $holds = New-Object IO.FileStream("$($nc.Title)\playing", [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
    try { $rowsPlays = Clear-NativeKeptRows $nc.Place $rowsAt @{ upscaler_mode = @{ Value = '0.71' } } } finally { $holds.Dispose() }
    Test-That ($rowsPlays -ceq 'plays' -and [IO.File]::ReadAllText($nIni) -ceq $rowsIni -and (Clear-NativeKeptRows $null $rowsAt @{}) -ceq 'none' -and [IO.File]::ReadAllText("$($nc.Real)\settings.ini") -like '*1920x1080*') 'while Native plays nothing of it is changed, and Classic''s file never is'
    [IO.File]::Delete("$($nc.Title)\playing")
    # What F1 kept, in the words of the settings page.
    Put "$rowsAt\scripts\classic-settings.txt" ([IO.File]::ReadAllText("$rowsAt\scripts\classic-settings.txt") + "hdr | same | a | set hdr | @switch |`nfg_room | mapped | a | menu fg_room | @01 |`nlighting_quality | same | a | set lighting_quality | @quality |`nweather | mapped | a | set weather + var X | game=0 + game=1 |`n")
    Put $nIni "[picture]`r`nupscaler_mode = 0.71`r`nframe_generation = 3x`r`nquicker_controls = sometimes`r`nhdr = off`r`nlighting_quality = ultra`r`nweather = 0`r`nupscaler = default`r`n"; Put $nMenu "tearing = 1`r`nfg_room = 1`r`n"
    $wordsGot = Get-NativeKeptWords $nc.Place (Read-NativeTable $rowsAt); $wordsGot = @($wordsGot.Keys | Sort-Object | ForEach-Object { "$_=$($wordsGot[$_])" }) -join ' '
    Test-That ($wordsGot -ceq 'fg_room=on frame_generation=3x hdr=off lighting_quality=ultra upscaler_mode=0.71 vsync=off') "what F1 kept is told in the words of the settings page ($wordsGot)"
    Put $nIni $seedNIni; Put $nMenu $seedNMenu

    # First start of Native: Classic RR/FG notice shows once, respects choices made for Native, and treats Native-written saves as played even without settings.ini.
    $fsDir = Join-Path $root 'first-start-check'
    $fsPlace = @{ Title = $fsDir; Trouble = '' }
    $fsSlotDir = Join-Path $fsDir 'saves\00000001\scid'
    [void][IO.Directory]::CreateDirectory($fsSlotDir)
    Test-That (Test-NativeFirstStart $fsPlace) 'first start: empty Native title folder counts as first start'
    $fsSlot1 = Join-Path $fsSlotDir 'slot1'
    $fsSeed = Join-Path $fsDir 'seeded-from.txt'
    $fsPast = (Get-Date).ToUniversalTime().AddSeconds(-30)
    Put $fsSlot1 'classic-save'
    Put $fsSeed ("# seeded`r`n" + ('a' * 64) + "  saves\00000001\scid\slot1`r`n")
    [IO.File]::SetLastWriteTimeUtc($fsSlot1, $fsPast); [IO.File]::SetLastWriteTimeUtc($fsSeed, $fsPast)
    Test-That (Test-NativeFirstStart $fsPlace) 'first start: untouched Classic save copy still counts as first start'
    $rrMenu = @{ XIAOHU_REFL_RAYS_HIGH = '3' }
    $fgMenu = @{ VICTORY_MENU_FRAMEGEN = '2' }
    $fgIni = @{ frame_generation = '2x' }
    Test-That ((Test-ClassicHasRrOrFg $rrMenu @{}) -and (Test-ClassicHasRrOrFg @{} $fgIni) -and (Test-ClassicHasRrOrFg @{ XIAOHU_DLSS_RR_SHADOWS = '1' } @{}) -and (-not (Test-ClassicHasRrOrFg @{ XIAOHU_REFL_RAYS_HIGH = '0' } @{ reflection_rays = '3' })) -and (-not (Test-ClassicHasRrOrFg @{} @{}))) 'first start: detects Classic RR and FG in victory-settings.txt and Classic settings.ini'
    $fsLine = Get-NativeClassicRrFgNotice 'native' $fsPlace $rrMenu @{} @{} $false 'en'
    Test-That ($fsLine -ceq $NativeEnglish.classic_rr_fg_off) "first start: Play page notice shows exact line ($fsLine)"
    $fsAgain = Get-NativeClassicRrFgNotice 'native' $fsPlace $rrMenu @{} @{ $NativeClassicRrFgToldKey = '1' } $false 'en'
    $fsSameRun = Get-NativeClassicRrFgNotice 'native' $fsPlace $rrMenu @{} @{ $NativeClassicRrFgToldKey = '1' } $true 'en'
    $fsClassic = Get-NativeClassicRrFgNotice 'classic' $fsPlace $rrMenu @{} @{} $false 'en'
    $fsBad = Get-NativeClassicRrFgNotice 'native' @{ Title = ''; Trouble = 'cannot tell' } $rrMenu @{} @{} $false 'en'
    Test-That ($fsAgain -ceq '' -and $fsSameRun -ceq $NativeEnglish.classic_rr_fg_off -and $fsClassic -ceq '' -and $fsBad -ceq '') 'first start: Play page notice shows once across runs, stays up in the same run, and stays quiet for Classic or unreadable folders'

    # Choices made in the launcher while Native is selected are marked for Native and forwarded via XIAOHU_NATIVE_CHOSEN.
    $chIni = @{}
    $cClassic = (Set-NativeChosenFromRow $chIni 'classic' 'frame_generation' '2x') -or (Set-NativeChosenFromRow $chIni 'classic' 'reflection_rays' 'reconstructed')
    Test-That ((-not $cClassic) -and (Get-NativeChosenForNative $chIni) -ceq '') 'choices made while Classic is selected are not marked as chosen for Native'
    $cNatFg = Set-NativeChosenFromRow $chIni 'native' 'frame_generation' '2x'
    Test-That ($cNatFg -and (Get-NativeChosenForNative $chIni) -ceq 'frame_generation' -and (Get-NativeClassicRrFgNotice 'native' $fsPlace $fgMenu @{} $chIni $false 'en') -ceq '' -and (Get-NativeClassicRrFgNotice 'native' $fsPlace $rrMenu @{} $chIni $false 'en') -ceq $NativeEnglish.classic_rr_fg_off) 'FG chosen while Native is selected is marked for Native without hiding unchosen Classic RR'
    $cNatRr = Set-NativeChosenFromRow $chIni 'native' 'reflection_rays' 'reconstructed'
    Test-That ($cNatRr -and (Get-NativeChosenForNative $chIni) -ceq 'ray_reconstruction,frame_generation') 'RR chosen while Native is selected joins XIAOHU_NATIVE_CHOSEN'
    $rrBothEntries = @(@{ Kind = 'setting'; Name = 'XIAOHU_DLSS_RR_SHADOWS'; Value = '1' })
    $cKeepRr = Set-NativeChosenFromRow $chIni 'native' 'reflection_rays' 'normal' $rrBothEntries @{}
    $cDropRr = Set-NativeChosenFromRow $chIni 'native' 'dlss_rr_shadows' 'off' @() @{}
    $cDropFg = Set-NativeChosenFromRow $chIni 'native' 'frame_generation' 'off'
    Test-That ((-not $cKeepRr) -and $cDropRr -and $cDropFg -and (Get-NativeChosenForNative $chIni) -ceq '') 'turning RR or FG off clears the Native choice mark only when neither RR row remains on'
    $cSun = @(foreach ($s in @('classic', 'high'), @('native', 'low'), @('native', 'high'), @('native', 'medium'), @('classic', 'high'), @('native', 'ultra'), @('native', 'default')) {
        "$([int](Set-NativeChosenFromRow $chIni $s[0] 'rt_directional_shadows' $s[1])):$(Get-NativeChosenForNative $chIni)"
    }) -join ' '
    Test-That ($cSun -ceq '0: 0: 1:rt_directional_shadows 0:rt_directional_shadows 1: 1:rt_directional_shadows 1:') 'ray-traced sun shadows above low are marked for Native alone, and any other choice takes the mark back'
    $cRaw = Set-NativeChosenFromKeys $chIni 'native' @('VICTORY_MENU_FRAMEGEN') @(@{ Kind = 'setting'; Name = 'VICTORY_MENU_FRAMEGEN'; Value = '2' }) @{}
    $chPsi = New-NativeStart $exe (Get-NativeArguments 'run' 'D:\My Game\game_scarlett_master.exe') (Get-NativePlace @{} $repo) 'D:\My Game' @{ XIAOHU_NATIVE_CHOSEN = (Get-NativeChosenForNative $chIni) } $repo @{}
    Test-That ($cRaw -and $chPsi.EnvironmentVariables['XIAOHU_NATIVE_CHOSEN'] -ceq 'frame_generation') 'raw Settings edit while Native is selected marks and forwards XIAOHU_NATIVE_CHOSEN'

    # Missing settings.ini of a returning player: saves written/updated by Native or post-start markers are never treated as first start.
    Put $fsSlot1 'native-updated-save'
    Test-That ((-not (Test-NativeFirstStart $fsPlace)) -and (Get-NativeClassicRrFgNotice 'native' $fsPlace $rrMenu @{} @{} $false 'en') -ceq '') 'missing settings.ini: seeded save overwritten by Native marks a returning player'
    [IO.File]::SetLastWriteTimeUtc($fsSlot1, $fsPast)
    $fsSlot2 = Join-Path $fsSlotDir 'slot2'
    Put $fsSlot2 'native-new-save'; [IO.File]::SetLastWriteTimeUtc($fsSlot2, $fsPast)
    Test-That (-not (Test-NativeFirstStart $fsPlace)) 'missing settings.ini: new save not in seeded-from.txt marks a returning player'
    [IO.File]::Delete($fsSlot2); [IO.File]::Delete($fsSeed)
    Test-That (-not (Test-NativeFirstStart $fsPlace)) 'missing settings.ini: unseeded save in Native folder marks a returning player'
    [IO.Directory]::Delete((Join-Path $fsDir 'saves'), $true)
    Put (Join-Path $fsDir 'profiles.txt') "main`t0`tPlayer 1`n"
    Test-That (-not (Test-NativeFirstStart $fsPlace)) 'missing settings.ini: profiles.txt marks a returning player'
    [IO.File]::Delete((Join-Path $fsDir 'profiles.txt'))
    [void][IO.Directory]::CreateDirectory((Join-Path $fsDir 'GraphicsProfiles'))
    Test-That (-not (Test-NativeFirstStart $fsPlace)) 'missing settings.ini: GraphicsProfiles folder marks a returning player'
    [IO.Directory]::Delete((Join-Path $fsDir 'GraphicsProfiles'), $true)
    Put (Join-Path $fsDir 'menu_style.ini') "console = series-x`n"
    Test-That ((-not (Test-NativeFirstStart $fsPlace)) -and (Get-NativeClassicRrFgNotice 'native' $fsPlace $rrMenu @{} @{} $false 'en') -ceq '') 'first start: existing menu_style.ini marks a returning Native player'
    [IO.File]::Delete((Join-Path $fsDir 'menu_style.ini'))
    Put (Join-Path $fsDir 'settings.ini') "[picture]`n"
    Test-That ((-not (Test-NativeFirstStart $fsPlace)) -and (Get-NativeClassicRrFgNotice 'native' $fsPlace $rrMenu @{} @{} $false 'en') -ceq '') 'first start: existing settings.ini marks a returning Native player'

    # ---- Deprecating Classic: Settings row, migration, Radeon/Intel, retired notice, lost card twice ----
    $rtx = 'NVIDIA GeForce RTX 4070'
    $rad7 = 'AMD Radeon RX 7800 XT'
    $rad9 = 'AMD Radeon RX 9070 XT'
    $intel = 'Intel(R) Arc(TM) B580 Graphics'
    $closedIntel = @{ Key = 'pc_no_nvidia'; With = @($intel, (Get-NativeRadeonFamilies)) }
    # New player (RTX): row off by default, Native starts, no retired notice.
    Test-That ((-not (Test-ShowClassicEngine @{} @{} $rtx $null $true)) -and (Get-EngineToStart @{} $repo (Get-EngineByItself $rtx)) -eq 'native' -and (-not (Test-ClassicRetiredNotice 'native' $true $null @{} @{}))) 'new player on RTX: show_classic off, Native starts, no retired notice'
    # Native player (XIAOHU_ENGINE=native): row off by default before and after update.
    Test-That ((-not (Test-ShowClassicEngine @{} @{ XIAOHU_ENGINE = 'native' } $rtx $null $true)) -and (-not (Test-ShowClassicEngine @{} @{ XIAOHU_ENGINE = 'native' } $rad7 $null $true))) 'player with Native chosen: show_classic off on RTX and Radeon'
    # Existing Classic player (XIAOHU_ENGINE=classic or pre-4.1.3 native_offer=no): row ON by itself, choice stays Classic, retired notice shown once.
    foreach ($c in @(
            @('XIAOHU_ENGINE=classic', @{ XIAOHU_ENGINE = 'classic' }, @{}),
            @('pre-4.1.3 native_offer=no', @{}, @{ native_offer = 'no' }))) {
        $showOn = Test-ShowClassicEngine $c[2] $c[1] $rtx $null $true
        $eng = Get-EngineToStart $c[1] $repo (Get-EngineByItself $rtx $null ("$($c[2]['native_offer'])" -eq 'no'))
        $retOnce = Test-ClassicRetiredNotice $eng $true $null $c[1] $c[2]
        $iniAfter = $c[2].Clone(); $iniAfter[$ClassicRetiredToldKey] = '1'
        $retAgain = Test-ClassicRetiredNotice $eng $true $null $c[1] $iniAfter
        Test-That ($showOn -and $eng -eq 'classic' -and $retOnce -and -not $retAgain) "existing Classic player ($($c[0])): row on, stays Classic, retired notice once ($showOn/$eng/$retOnce/$retAgain)"
    }
    # Radeon player: careful default ($NativeFirstOnRadeon=$false) keeps row on & Classic; one-line flip ($true) gives row off & Native with rays+FG off.
    $radCareful = (Test-ShowClassicEngine @{} @{} $rad7 $null $true) -and (Test-ShowClassicEngine @{} @{} $rad9 $null $true) -and (Get-EngineByItself $rad7) -eq 'classic' -and (-not (Test-ClassicRetiredNotice 'classic' $true $null @{} @{}))
    $NativeFirstOnRadeon = $true
    $radNative = (-not (Test-ShowClassicEngine @{} @{} $rad7 $null $true)) -and (-not (Test-ShowClassicEngine @{} @{} $rad9 $null $true)) -and (Get-EngineByItself $rad7) -eq 'native' -and (Test-ShowClassicEngine @{} @{ XIAOHU_ENGINE = 'classic' } $rad9 $null $true)
    $radLine = Get-NativePlayLine '3' 'medium' 16368 32768 '' '' '' $true
    $NativeFirstOnRadeon = $false
    Test-That ($radCareful -and $radNative -and $radLine -like '*ray_tracing=off*' -and $radLine -like '*frame_generation=off*') "Radeon: careful default keeps row on + Classic without nag; one-line flip gives Native with rays+FG off ($radCareful/$radNative)"
    # Intel player: Native closed -> row stays on even if show_classic=off in launcher.ini, and no retired notice.
    Test-That ((Test-ShowClassicEngine @{} @{} $intel $closedIntel $true) -and (Test-ShowClassicEngine @{ $ClassicShowKey = 'off' } @{} $intel $closedIntel $true) -and (-not (Test-ClassicRetiredNotice 'classic' $true $closedIntel @{ XIAOHU_ENGINE = 'classic' } @{}))) 'Intel card (Native closed): row stays on even with show_classic=off and no retired notice'
    # Explicit Settings toggle on/off overrides default on supported cards.
    Test-That ((Test-ShowClassicEngine @{ $ClassicShowKey = 'on' } @{ XIAOHU_ENGINE = 'native' } $rtx $null $true) -and (-not (Test-ShowClassicEngine @{ $ClassicShowKey = 'off' } @{ XIAOHU_ENGINE = 'classic' } $rtx $null $true)) -and (-not (Test-ShowClassicEngine @{ $ClassicShowKey = 'off' } @{} $rad9 $null $true))) 'explicit show_classic on/off overrides default on RTX and open Radeon'
    # Row note without naming Classic when HideClassic is set.
    $rnTable = @{ console_pace = @{ How = 'classic'; Places = ''; Values = '' } }
    $rnShown = Get-NativeRowNote $rnTable 'console_pace' '' '' 'en'
    $rnHidden = Get-NativeRowNote $rnTable 'console_pace' '' '' 'en' -HideClassic
    Test-That ($rnShown.Dim -and $rnShown.Why -like '*Classic*' -and $rnHidden.Dim -and $rnHidden.Why -ceq $NativeEnglish.row_not_used -and $rnHidden.Why -notlike '*Classic*') "Get-NativeRowNote hides Classic mention with -HideClassic ($($rnHidden.Why))"
    # Prior Classic state detection for new-player save prompt.
    $pcEmpty = @{ Trouble = ''; Home = "$root\pc-empty"; ClassicData = "$root\pc-empty\data"; ClassicIni = "$root\pc-empty\data\7952987A\settings.ini" }
    $pcUsed = @{ Trouble = ''; Home = "$root\pc-used"; ClassicData = "$root\pc-used\data"; ClassicIni = "$root\pc-used\data\7952987A\settings.ini" }
    Put "$root\pc-used\data\7952987A\settings.ini" "[picture]`n"
    Test-That ((-not (Test-HasPriorClassicState $pcEmpty)) -and (Test-HasPriorClassicState $pcUsed)) 'Test-HasPriorClassicState distinguishes a brand-new player from a prior Classic player'
    # Consecutive lost-card counter parsing.
    $ls0 = Get-NativeCardLostState @{}; $ls1 = Get-NativeCardLostState @{ $NativeCardLostCountKey = '2 123456789' }
    Test-That ($ls0.Count -eq 0 -and $ls0.Stamp -eq '' -and $ls1.Count -eq 2 -and $ls1.Stamp -ceq '123456789') 'Get-NativeCardLostState parses count and timestamp'

    # ---- Words ----
    $used = @([regex]::Matches($text + [IO.File]::ReadAllText((Join-Path $scripts 'launcher-gui.ps1')), "Get-NativeText '([a-z_]+)'") | ForEach-Object { $_.Groups[1].Value } | Select-Object -Unique)
    $lacks = @($used | Where-Object { -not $NativeEnglish.ContainsKey($_) -and -not $NativeTestEnglish.ContainsKey($_) })
    Test-That ($lacks.Count -eq 0) "every word asked for is there ($($lacks -join ', '))"
    Test-That (@($NativeTestEnglish.Keys | Where-Object { $NativeEnglish.ContainsKey($_) }).Count -eq 0 -and (Get-NativeText 'try_card' @('X') 'de') -ceq 'It draws with the X.') 'the words of the Radeon test are English in every language'
    $guiText = [IO.File]::ReadAllText((Join-Path $scripts 'launcher-gui.ps1'))
    $modeUsed = @([regex]::Matches($guiText, "Get-ModeConflictText '([a-z0-9_]+)'") | ForEach-Object { $_.Groups[1].Value } | Select-Object -Unique)
    $modeEn = ([IO.File]::ReadAllText("$tree\locales\en.json", [Text.Encoding]::UTF8) | ConvertFrom-Json).messages
    Test-That (@($modeUsed | Where-Object { -not $modeEn."launcher.mode.$_" }).Count -eq 0) "en.json has every launcher.mode.* key ($(@($modeUsed | Where-Object { -not $modeEn."launcher.mode.$_" }) -join ', '))"
    foreach ($f in [IO.Directory]::GetFiles("$tree\locales", '*.json')) {
        $m = ([IO.File]::ReadAllText($f, [Text.Encoding]::UTF8) | ConvertFrom-Json).messages
        $bad = @($NativeEnglish.Keys | Where-Object {
                $l = [string]$m."launcher.native.$_"
                -not $l -or (@([regex]::Matches($l, '\{\d\}') | ForEach-Object { $_.Value } | Sort-Object) -join '') -cne (@([regex]::Matches($NativeEnglish[$_], '\{\d\}') | ForEach-Object { $_.Value } | Sort-Object) -join '') -or ($f -like '*\en.json' -and $l -cne $NativeEnglish[$_])
            })
        Test-That ($bad.Count -eq 0) "$([IO.Path]::GetFileName($f)) has all its words ($($bad -join ', '))"
        $badMode = @('kept', 'use', 'used', 'undo', 'undone', 'undone_part', 'close_game', 'fg_default', 'n_console', 'n_ram16', 'n_card6' | Where-Object {
                $enVal = [string]$modeEn."launcher.mode.$_"
                $l = [string]$m."launcher.mode.$_"
                -not $l -or (@([regex]::Matches($l, '\{\d\}') | ForEach-Object { $_.Value } | Sort-Object) -join '') -cne (@([regex]::Matches($enVal, '\{\d\}') | ForEach-Object { $_.Value } | Sort-Object) -join '')
            })
        Test-That ($badMode.Count -eq 0) "$([IO.Path]::GetFileName($f)) has all launcher.mode.* keys ($($badMode -join ', '))"
    }
} catch {
    Test-That $false "the test came to its end: $($_.Exception.Message) at $($_.InvocationInfo.ScriptLineNumber)"
} finally {
    & $clear
    foreach ($k in $kept.Keys) { [Environment]::SetEnvironmentVariable($k, $kept[$k]) }
    $env:LOCALAPPDATA = $keptLocal
    try { [IO.Directory]::Delete($root, $true) } catch { Write-Host "left behind: $root" }
}
Write-Host "launcher-native: $($script:count - $script:fails) of $($script:count) ok"
exit $(if ($script:fails) { 1 } else { 0 })
