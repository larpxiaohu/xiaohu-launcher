# The size of the picture the player chose, by every way there is, against every mode, through the real start script:
#   pwsh -NoProfile -File scripts\tests\chosen-size.ps1 [-Work <folder>] [-Script <play-foxhound.ps1>] [-All]
# (powershell 5.1 too). Nothing is started: a copy of play-foxhound.ps1 ends where its settings are whole, as in
# saved-choices.ps1. The size victory.exe makes of them, of victory-settings.txt and of settings.ini is worked out by
# Get-GameSize, after resolve_settings_updates (crates\xiaohu-core\src\config.rs) and env_with / load
# (crates\xiaohu-hle\src\settings.rs): change those, change this. -All: every line, not only the wrong ones.
# The rule: a size chosen by hand beats the mode's; the mode's holds where nobody chose, or chose "Default" last.
param([string]$Work = '', [string]$Script = '', [switch]$All)
$ErrorActionPreference = 'Stop'
$scripts = Split-Path $PSScriptRoot -Parent
if (-not $Script) { $Script = Join-Path $scripts 'play-foxhound.ps1' }
if (-not $Work) { $Work = if (Test-Path -LiteralPath 'E:\vt\tmp' -PathType Container) { 'E:\vt\tmp' } else { $env:TEMP } }
$root = Join-Path $Work ("chosen-size-{0}-{1}" -f $PID, ([guid]::NewGuid().ToString('N').Substring(0, 6)))
$local = Join-Path $root 'local'; $nv = Join-Path $root 'nvidia-sdk\Streamline\bin\x64'
foreach ($p in (Join-Path $root 'scripts'), $nv, (Join-Path $local 'victory\data\7952987A')) { [void][IO.Directory]::CreateDirectory($p) }
foreach ($f in 'nvngx_dlss.dll', 'nvngx_dlssg.dll', 'sl.interposer.dll') { [IO.File]::WriteAllText((Join-Path $nv $f), 'x') }
$file = Join-Path $root 'victory-settings.txt'; $oldFile = Join-Path $local 'victory\victory-settings.txt'
$ini = Join-Path $local 'victory\data\7952987A\settings.ini'
$stubs = @"

function Get-SelectedCard([string]`$Named = '') { return [pscustomobject]@{ Name = 'NVIDIA GeForce RTX 5080'; DedicatedMB = [int64]16303; DriverVersion = ''; IsIntegrated = `$false } }
function Initialize-FsrFiles { }
function Test-StablePathEnabled { return `$false }
function Get-LaunchReadings { throw 'not read here' }
"@
[IO.File]::WriteAllText((Join-Path $root 'scripts\launch-checks.ps1'), [IO.File]::ReadAllText((Join-Path $scripts 'launch-checks.ps1')) + $stubs)
$t = [IO.File]::ReadAllText($Script).Replace("`r`n", "`n")
$a = $t.IndexOf("& (Join-Path `$PSScriptRoot 'cpu-check.ps1')"); $b = $t.IndexOf('# Auto-wire Xiaohu (XIAOHU_*) paths'); $c = $t.IndexOf('# Compute Xiaohu CLI budgets')
if ($a -lt 0 -or $b -lt $a -or $c -lt $b) { Write-Host 'FAIL play-foxhound.ps1 no longer has the three places this test cuts it at'; exit 1 }
$t = $t.Substring(0, $a) + "`$exeParentDir = 'X:\game'`n" + $t.Substring($b, $c - $b) + "`n`$global:SizeOut = @{ S = `$settings; Console = `$console }`nreturn`n"
$t = $t.Replace('(Get-CimInstance Win32_ComputerSystem -OperationTimeoutSec 3 -ErrorAction Stop).TotalPhysicalMemory', '68719476736')
$play = Join-Path $root 'scripts\play-foxhound.ps1'
[IO.File]::WriteAllText($play, $t)

# The options of each mode, out of play-gta6-framegen.ps1 itself.
$dlssPreset = 'balanced'; $scaleInfo = @{ Value = '0.58' }
$modes = [ordered]@{}
$gta = [IO.File]::ReadAllText((Join-Path $scripts 'play-gta6-framegen.ps1'))
foreach ($m in [regex]::Matches($gta, "(?m)^\s+'(\d)' \{ \`$opts = (@\{.*?\}); \`$what")) { $modes[$m.Groups[1].Value] = & ([scriptblock]::Create($m.Groups[2].Value)) }
$modes['16'] = @{ SeriesS = $true; Res = '1080'; Dlss = $dlssPreset; RenderScale = '0.58'; Ram16 = $true }
if ($modes.Count -ne 9) { Write-Host "FAIL $($modes.Count) modes read out of play-gta6-framegen.ps1 instead of 9"; exit 1 }
# (As Series S with nothing chosen the size is the title's own 1920x1080 or that of -Res: the same.)
$ofMode = @{ '1' = '2560x1440'; '2' = '2560x1440'; '4' = '2560x1440'; '6' = '2560x1440' }

function ConvertTo-Size([string]$Text) {
    switch -Regex ($Text.Trim()) {
        '^(4k|2160p?|3840x2160)$' { return '3840x2160' }
        '^(1440p?|1080to1440|2560x1440)$' { return '2560x1440' }
        '^(1080p?|1920x1080)$' { return '1920x1080' }
        '^(720p?|1280x720)$' { return '1280x720' }
        '^3840x1600$' { return '3840x1600' }
    }
    return ''
}
$native = 'XIAOHU_NATIVE_OUTPUT', 'VICTORY_NATIVE_OUTPUT', 'XIAOHU_NATIVE_SIZE', 'VICTORY_NATIVE_SIZE'
# $Set: what the script gives the game; $Around: the XIAOHU_ names of the window, which it leaves there.
function Get-GameSize($Set, $Around, $File, [string]$Ini) {
    $given = @{}
    foreach ($from in $Around, $Set) { foreach ($k in $from.Keys) { if ("$($from[$k])".Trim()) { $given[$k] = "$($from[$k])".Trim() } } }
    $e = @{}
    foreach ($k in $File.Keys) { if ("$($File[$k])".Trim() -and -not ($k -like 'XIAOHU_*' -and $given['VICTORY_' + $k.Substring(7)])) { $e[$k] = "$($File[$k])".Trim() } }
    foreach ($k in $given.Keys) { $e[$k] = $given[$k] }
    foreach ($n in $native) { $s = ConvertTo-Size "$($e[$n])"; if ($s) { return $s } }
    foreach ($n in 'XIAOHU_RESOLUTION', 'VICTORY_RESOLUTION') { $s = ConvertTo-Size "$($e[$n])"; if ($s) { return $s } }
    if ($e.VICTORY_NATIVE_1440P -in '1', 'on', 'true', 'yes') { return '2560x1440' }
    if ("$($e.VICTORY_MENU_RES)" -and -not ($e.VICTORY_MENU_CONSOLE -eq 'series-s' -and $e.VICTORY_MENU_RES -eq '1440')) { $s = ConvertTo-Size $e.VICTORY_MENU_RES; if ($s) { return $s } }
    if ($File.ContainsKey('VICTORY_RESOLUTION') -and -not $File['VICTORY_RESOLUTION'] -and -not $File['VICTORY_MENU_RES']) { return '' }
    return (ConvertTo-Size $Ini)
}
function Read-Lines([string]$Path) {
    $h = @{}
    if (Test-Path -LiteralPath $Path) { foreach ($l in [IO.File]::ReadAllLines($Path)) { if ($l -match '^\s*(\w+)\s*=\s*(.*?)\s*$') { $h[$Matches[1]] = $Matches[2] } } }
    return $h
}
$k4 = '3840x2160'
# File, Old (the settings file of the program's own folder), Ini, Env, More; Want: the size ('' : the mode's); Then: File of
# the start after it, by F1's "Save & Restart" ($null: the same file) or, SameWindow, by hand in that window, and ThenWant.
$cases = @(
    @{ What = 'nothing chosen'; Want = '' }
    @{ What = 'a new folder, F1 has written its other lines'; File = 'XIAOHU_HDR=0'; Want = '' }
    @{ What = 'chosen in the launcher or in F1'; File = "VICTORY_MENU_RES=4k`nVICTORY_RESOLUTION=3840x2160"; Want = $k4; Then = $null; ThenWant = $k4 }
    @{ What = 'chosen in the launcher, and the line taken out since'; File = "VICTORY_MENU_RES=4k`nVICTORY_RESOLUTION=3840x2160"; Want = $k4; Then = ''; ThenWant = ''; SameWindow = $true }
    @{ What = 'chosen in F1, and "Reset to Defaults" since'; File = "VICTORY_MENU_RES=4k`nVICTORY_RESOLUTION=3840x2160"; Want = $k4; Then = 'XIAOHU_LANGUAGE=en'; ThenWant = '' }
    @{ What = 'the same, with an old line of version 2'; File = "VICTORY_NATIVE_1440P=1`nVICTORY_MENU_RES=4k`nVICTORY_RESOLUTION=3840x2160"; Want = $k4 }
    @{ What = 'a line of version 2'; File = 'VICTORY_MENU_RES=4k'; Want = $k4 }
    @{ What = 'lines of version 2'; File = "VICTORY_NATIVE_1440P=1`nVICTORY_MENU_RES=4k"; Want = $k4 }
    @{ What = 'the menu''s line by hand, in full'; File = 'VICTORY_MENU_RES=3840x2160'; Want = $k4 }
    @{ What = 'the menu''s line by hand, 2160p'; File = 'VICTORY_MENU_RES=2160p'; Want = $k4 }
    @{ What = 'a line by hand'; File = 'VICTORY_RESOLUTION=4k'; Want = $k4 }
    @{ What = 'a line by hand, new name'; File = 'XIAOHU_RESOLUTION=3840x2160'; Want = $k4 }
    @{ What = 'a line by hand, native output'; File = 'XIAOHU_NATIVE_OUTPUT=4k'; Want = $k4 }
    @{ What = 'the 6 GB profile and 4K'; File = "XIAOHU_CARD6_PROFILE=1`nVICTORY_MENU_CONSOLE=series-s`nVICTORY_MENU_RES=4k`nVICTORY_RESOLUTION=3840x2160"; Want = $k4 }
    @{ What = 'an update into a new folder: 4K stands in settings.ini alone'; Ini = $k4; Want = $k4; Then = 'VICTORY_MENU_DLSS=quality'; ThenWant = $k4 }
    @{ What = 'the same, F1 has written its other lines since'; File = 'XIAOHU_HDR=0'; Ini = $k4; Want = $k4; Then = "VICTORY_MENU_RES=`nVICTORY_RESOLUTION="; ThenWant = '' }
    @{ What = 'settings.ini by hand, 4k'; Ini = '4k'; Want = $k4 }
    @{ What = 'settings.ini by hand, with a comment'; Ini = '3840x2160 ; my screen'; Want = $k4 }
    @{ What = 'settings.ini, ultrawide'; Ini = '3840x1600'; Want = '3840x1600' }
    @{ What = 'settings.ini at default'; Ini = 'default'; Want = '' }
    @{ What = 'settings.ini says 4K, "Default" chosen since'; File = "VICTORY_MENU_RES=`nVICTORY_RESOLUTION="; Ini = $k4; Want = '' }
    @{ What = 'settings.ini says 4K, 1080p chosen in the launcher since'; File = "VICTORY_MENU_RES=1080`nVICTORY_RESOLUTION=1920x1080"; Ini = $k4; Want = '1920x1080' }
    @{ What = 'the old settings file'; Old = "VICTORY_MENU_RES=4k`nVICTORY_RESOLUTION=3840x2160"; Want = $k4 }
    @{ What = 'the old settings file, a line of version 2'; Old = 'VICTORY_MENU_RES=4k'; Want = $k4 }
    @{ What = 'the old settings file says 1080p, settings.ini 4K'; Old = "VICTORY_MENU_RES=1080`nVICTORY_RESOLUTION=1920x1080"; Ini = $k4; Want = '1920x1080' }
    @{ What = 'the window''s XIAOHU_RESOLUTION'; Env = @{ XIAOHU_RESOLUTION = '4k' }; Want = $k4; Then = 'VICTORY_MENU_DLSS=quality'; ThenWant = $k4 }
    @{ What = 'the window''s VICTORY_RESOLUTION'; Env = @{ VICTORY_RESOLUTION = $k4 }; Want = $k4; Then = 'VICTORY_MENU_DLSS=quality'; ThenWant = $k4 }
    @{ What = 'the window''s XIAOHU_NATIVE_OUTPUT'; Env = @{ XIAOHU_NATIVE_OUTPUT = $k4 }; Want = $k4 }
    @{ What = 'the window''s VICTORY_NATIVE_OUTPUT'; Env = @{ VICTORY_NATIVE_OUTPUT = $k4 }; Want = $k4 }
    @{ What = 'the window''s VICTORY_NATIVE_SIZE'; Env = @{ VICTORY_NATIVE_SIZE = $k4 }; Want = $k4 }
    @{ What = 'an option of the start script'; More = @{ XIAOHU_RESOLUTION = $k4 }; Want = $k4 }
    @{ What = 'PLAY-FASTER and the neural button'; File = "VICTORY_MENU_RES=4k`nVICTORY_RESOLUTION=3840x2160"; Env = @{ XIAOHU_FRAME_GENERATOR = 'mvfg'; XIAOHU_FRAME_GENERATION = '2x'; XIAOHU_BRAIN = '1' }; Want = $k4 }
)
# What F1's "Save & Restart" clears of these (RESTART_CLEAR_ENV, crates\xiaohu-hle\src\settings\menu.rs).
$restartClears = 'XIAOHU_FRAME_GENERATION', 'XIAOHU_FRAME_GENERATOR', 'XIAOHU_UPSCALER', 'XIAOHU_UPSCALER_SCALE', 'XIAOHU_RESOLUTION'
$before = @{}; Get-ChildItem Env: | ForEach-Object { $before[$_.Name] = $_.Value }
$wasOwn = $global:XiaohuOwnFrameGen; $wasSize = $global:XiaohuOwnSize
$clear = { Get-ChildItem Env:XIAOHU_*, Env:VICTORY_* -ErrorAction SilentlyContinue | ForEach-Object { Remove-Item "Env:$($_.Name)" } }
$put = { param($Path, $Text) if ($Text) { [IO.File]::WriteAllText($Path, ($Text -replace "`n", "`r`n") + "`r`n") } elseif (Test-Path -LiteralPath $Path) { [IO.File]::Delete($Path) } }
$around = { $h = @{}; Get-ChildItem Env:XIAOHU_* -ErrorAction SilentlyContinue | ForEach-Object { $h[$_.Name] = $_.Value }; $h }
$fails = 0; $count = 0
try {
    foreach ($case in $cases) { foreach ($mode in $modes.Keys) {
        & $clear
        $global:XiaohuOwnFrameGen = $null; $global:XiaohuOwnSize = $null
        $env:LOCALAPPDATA = $local
        & $put $file $case.File; & $put $oldFile $case.Old
        & $put $ini $(if ($case.Ini) { "; Resolution`n[picture]`nresolution = $($case.Ini)" } else { '' })
        if ($case.Env) { foreach ($k in $case.Env.Keys) { Set-Item "Env:$k" $case.Env[$k] } }
        $opts = $modes[$mode].Clone(); $opts.More = @{ VICTORY_LAUNCHER_MODE = $mode }
        if ($case.More) { foreach ($k in $case.More.Keys) { $opts.More[$k] = $case.More[$k] } }
        foreach ($round in 'start', 'Save & Restart') {
            if ($round -ne 'start') {
                if (-not $case.ContainsKey('Then')) { break }
                foreach ($k in $global:SizeOut.S.Keys) { Set-Item "Env:$k" $global:SizeOut.S[$k] }
                if (-not $case.SameWindow) {
                    foreach ($k in $restartClears) { Remove-Item "Env:$k" -ErrorAction SilentlyContinue }
                    $env:VICTORY_MENU_RESTART = '1'
                }
                if ($null -ne $case.Then) { & $put $file $case.Then }
            }
            $want = if ($round -eq 'start') { $case.Want } else { $case.ThenWant }
            if (-not $want) { $want = if ($ofMode[$mode]) { $ofMode[$mode] } else { '1920x1080' } }
            $global:SizeOut = $null; $count++; $got = ''; $why = ''
            try { & $play -Exe 'X:\game\g.exe' @opts *> $null } catch { $why = " ($_)" }
            if ($global:SizeOut) {
                $said = if (Test-Path -LiteralPath $file) { Read-Lines $file } else { Read-Lines $oldFile }
                $iniSays = ("$($case.Ini)" -split ';')[0].Trim()
                # An F1 choice goes into settings.ini too.
                if ($round -ne 'start' -and $said.ContainsKey('VICTORY_RESOLUTION')) { $iniSays = $said.VICTORY_RESOLUTION }
                $got = Get-GameSize $global:SizeOut.S (& $around) $said $iniSays
            } else { $why = "$why (the script ended early)" }
            $ok = $got -eq $want
            if (-not $ok) { $fails++ }
            if ($All -or -not $ok) { Write-Host "$(if ($ok) { 'ok  ' } else { 'FAIL' }) mode $mode, ${round}: $($case.What): $(if ($got) { $got } else { 'no size' })$(if (-not $ok) { " instead of $want" })$why" }
            if (-not $global:SizeOut) { break }
        }
    } }
} finally {
    & $clear
    foreach ($k in $before.Keys) { [Environment]::SetEnvironmentVariable($k, $before[$k]) }
    $global:XiaohuOwnFrameGen = $wasOwn; $global:XiaohuOwnSize = $wasSize
    Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
}
if ($fails) { Write-Host "chosen size: $fails of $count starts FAILED"; exit 1 }
Write-Host "chosen size: all ok ($count starts)"
exit 0
