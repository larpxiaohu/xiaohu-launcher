# Test of scripts\bench-settings.ps1: the manifest it reads, the ini rows it would write, and what it reads from a Native log.
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\tests\bench-settings.ps1      (pwsh too)
# Neither Native nor the game is started, and no settings file is written outside a folder of the test's own.
$ErrorActionPreference = 'Stop'
$repo = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
$scripts = Join-Path $repo 'scripts'
$file = Join-Path $scripts 'bench-settings.ps1'
$example = Join-Path $scripts 'bench-settings.example.json'
$bad = 0
function Say($Good, [string]$What) {
    if ($Good) { Write-Host "ok: $What" }
    else { Write-Host "FAIL: $What"; $script:bad++ }
}

# 1. Syntax, ASCII only, and the example manifest as JSON
$errs = $null
[void][Management.Automation.Language.Parser]::ParseFile($file, [ref]$null, [ref]$errs)
Say (-not $errs.Count) 'scripts\bench-settings.ps1 parses cleanly'
$nonAscii = [IO.File]::ReadAllBytes($file) | Where-Object { $_ -gt 127 } | Select-Object -First 1
Say ($null -eq $nonAscii) 'scripts\bench-settings.ps1 is ASCII only'
$parsed = $null
try { $parsed = ConvertFrom-Json -InputObject ([IO.File]::ReadAllText($example)) } catch { $parsed = $null }
Say ($null -ne $parsed -and @($parsed).Count -eq 7) 'scripts\bench-settings.example.json is 7 configurations'

. $file
$list = Read-BenchManifest $example
Say ($list.Count -eq 7) "the example manifest reads as 7 configurations ($($list.Count))"
$names = @($list | ForEach-Object { $_.Name })
Say (($names -join ',') -ceq 'default,A-shadows,B-water,C-textures-lod,D-volumetrics,E-gi-lights,F-rest') "the configurations are named ($($names -join ', '))"
Say (@($list | Where-Object { $_.Name -eq 'default' -and $_.Ini.Count -eq 0 -and $_.Env.Count -eq 0 }).Count -eq 1) 'default touches no file and sets no variable'
$sizes = @{}
foreach ($c in $list) { $sizes[$c.Name] = $c.Ini.Count }
Say ($sizes['A-shadows'] -eq 14 -and $sizes['B-water'] -eq 8 -and $sizes['C-textures-lod'] -eq 26 -and $sizes['D-volumetrics'] -eq 4 -and $sizes['E-gi-lights'] -eq 5 -and $sizes['F-rest'] -eq 24) "the six groups hold 14, 8, 26, 4, 5 and 24 rows ($($sizes['A-shadows']), $($sizes['B-water']), $($sizes['C-textures-lod']), $($sizes['D-volumetrics']), $($sizes['E-gi-lights']), $($sizes['F-rest']))"
$rows = @($list | ForEach-Object { $_.Ini } | Where-Object { $null -ne $_ })
Say ($rows.Count -eq 81) "81 rows in all, no row in two groups ($($rows.Count))"
Say (@($rows | Where-Object { $_.File -ne '7952987A/settings.ini' }).Count -eq 0) 'every row is a row of Native''s own settings.ini (7952987A/settings.ini)'
Say (@($rows | ForEach-Object { $_.Key } | Sort-Object -Unique).Count -eq $rows.Count) 'no key is set twice'
Say (@($rows | Where-Object { -not $_.Key -or -not $_.Value }).Count -eq 0) 'every row has a key and a value'

# 2. The ini rows: one row set, the rest of the file as it was; a key that is not there is added
$ini = "; head`n[untested]`ndirectional_shadow_quality = default`nwater_quality = high`n"
$one = Set-IniLines $ini 'water_quality' 'low'
Say ($one -ceq "; head`n[untested]`ndirectional_shadow_quality = default`nwater_quality = low`n") 'one row changes and nothing else in the file does'
$twice = Set-IniLines $one 'water_quality' 'off'
Say ($twice -ceq "; head`n[untested]`ndirectional_shadow_quality = default`nwater_quality = off`n") 'setting the same row again replaces it (no second row)'
$added = Set-IniLines $ini 'tree_quality' 'low'
Say ($added -ceq "$ini" + "tree_quality = low`n") 'a key that is not in the file is added at its end'
$crlf = Set-IniLines "a = 1`r`nb = 2`r`n" 'b' '9'
Say ($crlf -ceq "a = 1`r`nb = 9`r`n") 'a file with CRLF keeps its line ends'
$shadow = Set-IniLines $ini 'directional_shadow' 'low'
Say ($shadow -match 'directional_shadow_quality = default') 'a key only begins a row when the whole name matches'

# 3. What the log says: only the windows after the scene is ready, and the numbers of those
$log = @(
    '2026-12-31T02:01:04.386226Z  INFO xiaohu_native_pc::render::frames: 536.3 fps, 1.9 ms a frame, the longest 522.1 ms; 1791 of 11242 MiB on the card, 1336 beside it',
    '2026-12-31T02:01:04.386337Z  INFO xiaohu_native_gpu::host: 536.3 fps, 1.9 ms/frame, 5 draws/frame',
    '2026-12-31T02:01:04.386339Z  INFO xiaohu_native_gpu::host: card memory: the card''s own in use 1791 MB of a budget of 11242 MB, the PC''s shared with the card in use 1336 MB',
    '2026-12-31T01:29:05.622240Z  WARN xiaohu_native_pc::test_drive: test drive: START at -778.9/-192.2/2.0, 20 m of the way known, 5 m/s, the player is moved along the road on foot, 13.1 s after they were put there',
    '2026-12-31T01:29:05.622669Z  WARN xiaohu_native_pc::test_drive: test scene: READY parking: clock 12:00 stopped, weather sunny, rain 0.00',
    'render::frames: 40.0 fps, 25.0 ms a frame, the longest 30.0 ms; 41 fps with generated ones; 10000 of 11242 MiB on the card, 1500 beside it',
    'xiaohu_native_gpu::host: 40.0 fps, 25.0 ms/frame, 7000 draws/frame',
    'render::frames: 36.0 fps, 27.8 ms a frame, the longest 30.0 ms, 4 long; 40 fps with generated ones; 10020 of 11242 MiB on the card, 1500 beside it',
    'xiaohu_native_gpu::host: 36.0 fps, 27.8 ms/frame, 7100 draws/frame',
    'xiaohu_native_gpu::host: card memory: the card''s own in use 10050 MB of a budget of 11242 MB, the PC''s shared with the card in use 1500 MB',
    'render::frames: 34.0 fps, 29.4 ms a frame, the longest 39.6 ms; 103 fps with generated ones; 9626 of 10907 MiB on the card, 1555 beside it',
    'xiaohu_native::host: 34.0 fps, 29.4 ms/frame (the native engine), 7200 draws/frame; pipelines asked for and not there yet (0 being made)',
    'render::frames: 30.0 fps, 33.3 ms a frame, the longest 40.0 ms; 90 fps with generated ones; 9640 of 10907 MiB on the card, 1555 beside it',
    'xiaohu_native::host: 30.0 fps, 33.3 ms/frame (the native engine), 7300 draws/frame; pipelines asked for and not there yet (0 being made)',
    'xiaohu_native::host: hitch: frame 11588 took 1313.1 ms (1/200)',
    'xiaohu_native_pc::test_drive: test drive: END'
) -join "`n"
$m = Measure-BenchLog $log
Say ($m.Ready -and $m.Ended) 'the scene''s start and end are seen in the log'
Say ($m.Windows -eq 4) "4 windows after the scene is ready, the 536 fps ones before it left out ($($m.Windows))"
Say ([Math]::Abs($m.FpsMean - 35.0) -lt 0.001) "mean fps of the windows ($($m.FpsMean))"
Say ([Math]::Abs($m.MsMedian - 28.6) -lt 0.001) "median of ms a frame, the two middle ones averaged ($($m.MsMedian))"
Say ([Math]::Abs($m.MsP95 - 33.3) -lt 0.001 -and [Math]::Abs($m.MsP99 - 33.3) -lt 0.001) "p95 and p99 of ms a frame ($($m.MsP95), $($m.MsP99))"
Say ([Math]::Abs($m.DrawsMean - 7150.0) -lt 0.001) "mean draws per frame ($($m.DrawsMean))"
Say ($m.VramPeakMB -eq 10050) "the highest card memory in use ($($m.VramPeakMB))"
Say ($m.Hitches -eq 1) "the hitches are counted ($($m.Hitches))"

# A log with no scene line counts every window of it, and one with only the host's lines reads those.
$plain = Measure-BenchLog ((@('render::frames: 500.0 fps, 2.0 ms a frame, the longest 3.0 ms; 500 fps with generated ones; 100 of 11242 MiB on the card, 10 beside it') * 2) -join "`n")
Say ($plain.Windows -eq 2 -and -not $plain.Ready -and [Math]::Abs($plain.FpsMean - 500.0) -lt 0.001) 'a log without a scene line reads its windows'
$hostOnly = Measure-BenchLog ((@('xiaohu_native::host: 50.0 fps, 20.1 ms/frame (the native engine), 4028 draws/frame; pipelines asked for and not there yet (0 being made)') * 2) -join "`n")
Say ($hostOnly.Windows -eq 2 -and [Math]::Abs($hostOnly.MsMedian - 20.1) -lt 0.001 -and [Math]::Abs($hostOnly.DrawsMean - 4028.0) -lt 0.001) 'a log with only the host''s lines reads fps, ms and draws from them'
$empty = Measure-BenchLog 'nothing to see here'
Say ($empty.Windows -eq 0 -and $null -eq $empty.FpsMean) 'a log without a window gives no numbers'

# The status of a run: a log left in the menu has windows, and is no measure of the scene.
$menu = Measure-BenchLog ((@('render::frames: 1000.0 fps, 1.0 ms a frame, the longest 1.1 ms; 1000 fps with generated ones; 1700 of 11242 MiB on the card, 10 beside it') * 3) -join "`n")
Say ((-not $menu.Ready) -and ((Get-BenchStatus $menu $true) -ceq 'no scene')) "a run that never reached the scene is not ok ($(Get-BenchStatus $menu $true))"
Say (((Get-BenchStatus $m $true) -ceq 'ok') -and ((Get-BenchStatus $m $false) -ceq 'timeout')) 'a run that reached the scene and ended is ok, one that did not end is a timeout'
Say ((Get-BenchStatus $empty $true) -ceq 'no samples') 'a run without a window has no samples'

# Only the logs made after the run began are its own: a log of the run before is left out however close its last write is.
$logsDir = Join-Path ([IO.Path]::GetTempPath()) ("bench-logs-test-{0}-{1}" -f $PID, ([guid]::NewGuid().ToString('N').Substring(0, 6)))
[void][IO.Directory]::CreateDirectory($logsDir)
try {
    [IO.File]::WriteAllText((Join-Path $logsDir 'native-1-game.log'), 'the run before')
    Start-Sleep -Milliseconds 50
    $since = Get-Date
    [IO.File]::WriteAllText((Join-Path $logsDir 'native-2-game.log'), 'this run')
    $got = @(Get-BenchLogs $logsDir $since | ForEach-Object { Split-Path $_ -Leaf })
    Say ($got.Count -eq 1 -and $got[0] -ceq 'native-2-game.log') "only the log made after the run began is read ($($got -join ', '))"
} finally {
    if ([IO.Directory]::Exists($logsDir)) { [IO.Directory]::Delete($logsDir, $true) }
}

# 4. -DryRun: it prints every configuration and writes nothing
$psExe = (Get-Process -Id $PID).Path
$before = @(Get-ChildItem -LiteralPath (Join-Path $repo 'bench-results') -ErrorAction SilentlyContinue).Count
$out = @(& $psExe -NoProfile -ExecutionPolicy Bypass -File $file -DryRun -Config $example 2>&1 | ForEach-Object { "$_" })
$text = $out -join "`n"
Say ($LASTEXITCODE -eq 0) "-DryRun ends 0 ($LASTEXITCODE)"
Say ($text -match 'dry run: 7 configuration') '-DryRun says how many configurations there are'
foreach ($name in $names) { Say ([bool]($text -match "(?m)^\[\d+\] $([regex]::Escape($name))$")) "-DryRun lists $name" }
Say ($text -match 'water_reflection_res_x = 256' -and $text -match 'texture_level_bias = 0.5' -and $text -match 'vrs_enabled = off') '-DryRun prints the rows of a configuration'
Say ($text -match 'XIAOHU_TEST_SCENE=city-day,seat=foot,for=150') '-DryRun prints the scene it would run'
Say (@(Get-ChildItem -LiteralPath (Join-Path $repo 'bench-results') -ErrorAction SilentlyContinue).Count -eq $before) '-DryRun writes nothing'

# A manifest of the wrong shape stops with what is wrong with it.
$tmp = Join-Path ([IO.Path]::GetTempPath()) ("bench-settings-test-{0}-{1}" -f $PID, ([guid]::NewGuid().ToString('N').Substring(0, 6)))
try {
    [void][IO.Directory]::CreateDirectory($tmp)
    $badFile = Join-Path $tmp 'bad.json'
    [IO.File]::WriteAllText($badFile, '[{"name":"x","ini":[{"file":"a.ini","value":"1"}]}]')
    $why = ''
    try { [void](Read-BenchManifest $badFile) } catch { $why = $_.Exception.Message }
    Say ($why -match 'without a file or a key') "a row without a key is refused ($why)"
    $noName = Join-Path $tmp 'noname.json'
    [IO.File]::WriteAllText($noName, '[{"env":{}}]')
    $why = ''
    try { [void](Read-BenchManifest $noName) } catch { $why = $_.Exception.Message }
    Say ($why -match 'has no name') "a configuration without a name is refused ($why)"
    $envFile = Join-Path $tmp 'env.json'
    [IO.File]::WriteAllText($envFile, '[{"name":"x","env":{"XIAOHU_NATIVE_FPS60":"1"},"ini":[]}]')
    $withEnv = Read-BenchManifest $envFile
    Say ($withEnv[0].Env['XIAOHU_NATIVE_FPS60'] -eq '1') 'a variable of a configuration is read'

    # A row's file is an .ini inside Native's data folder, and nothing else: the script writes into it.
    $data = Join-Path $tmp 'data-native'
    [void][IO.Directory]::CreateDirectory((Join-Path $data '7952987A'))
    $own = Join-Path $data '7952987A\settings.ini'
    Say ((Resolve-BenchFile '7952987A/settings.ini' $data) -ieq $own) 'a row names its file from Native''s data folder on'
    foreach ($badPath in @((Join-Path $tmp 'elsewhere.ini'), '..\elsewhere.ini', '7952987A\..\..\elsewhere.ini', '7952987A/notes.txt')) {
        $why = ''
        try { [void](Resolve-BenchFile $badPath $data) } catch { $why = $_.Exception.Message }
        Say ([bool]$why) "a file that is no .ini of the data folder is refused ($badPath)"
    }

    # The player's own file comes back: at the end of a run, and after a run that was cut short.
    $was = [Text.Encoding]::UTF8.GetBytes("tree_quality = high`r`n")
    $same = { (Get-BenchSha ([IO.File]::ReadAllBytes($own))) -ceq (Get-BenchSha $was) }
    [IO.File]::WriteAllBytes($own + $script:BenchKeep, $was)
    [IO.File]::WriteAllText($own, "tree_quality = low`r`n")
    $left = @(Restore-BenchFiles @(@{ Path = $own; Bytes = $was; Sha = (Get-BenchSha $was) }))
    Say ($left.Count -eq 0 -and (& $same) -and -not [IO.File]::Exists($own + $script:BenchKeep)) 'after a run the file is as it was, and the copy beside it is gone'
    [IO.File]::WriteAllBytes($own + $script:BenchKeep, $was)
    [IO.File]::WriteAllText($own, "tree_quality = low`r`n")
    Say ((Restore-BenchLeft $own) -and (& $same) -and -not [IO.File]::Exists($own + $script:BenchKeep)) 'a run that was cut short is put back at the next start'
    Say (-not (Restore-BenchLeft $own)) 'a file with no copy beside it is left alone'

    # The start is put together here without starting anything. (It threw at every run once: it wrote $home, PowerShell's own.)
    $start = New-BenchStart 'D:\x\xiaohu-native.exe' 'G:\g\game_scarlett_master.exe' 'parking,seat=foot' $data 'G:\g' (Join-Path $tmp 'in.txt') $tmp @{ XIAOHU_NATIVE_FPS60 = '1' }
    $of = $start.EnvironmentVariables
    Say ($start.Arguments -ceq 'run "G:\g\game_scarlett_master.exe" --execute' -and $of['XIAOHU_TEST_SCENE'] -ceq 'parking,seat=foot' -and $of['XIAOHU_NATIVE_DATA_DIR'] -ieq $data -and $of['XIAOHU_HOME'] -ieq $tmp -and $of['XIAOHU_NATIVE_FPS60'] -ceq '1') 'the start names the game, the scene, the data folder and the configuration''s variable'
} finally {
    if ([IO.Directory]::Exists($tmp)) { [IO.Directory]::Delete($tmp, $true) }
}

if ($bad -gt 0) { Write-Host "$bad FAILED"; exit 1 }
Write-Host "bench-settings: all ok (PowerShell $($PSVersionTable.PSVersion))"
exit 0
