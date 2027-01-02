# The small window at the start (scripts\launcher-start.ps1): when it is shown, what it says, and that the launcher still opens without it. No window.
# ASCII only.
#   pwsh -NoProfile -File scripts\tests\launcher-start.ps1      (and under powershell)
$ErrorActionPreference = 'Stop'
$scripts = Split-Path $PSScriptRoot -Parent
$repo = Split-Path $scripts -Parent
$script:Bad = 0
function Check([bool]$Ok, [string]$What) { if ($Ok) { Write-Host "ok: $What" } else { $script:Bad++; Write-Host "FAIL: $What" } }

$file = Join-Path $scripts 'launcher-start.ps1'
$text = [IO.File]::ReadAllText($file)
$errors = $null
$ast = [Management.Automation.Language.Parser]::ParseFile($file, [ref]$null, [ref]$errors)
Check (-not $errors.Count -and $text -cnotmatch '[^\x00-\x7F]' -and -not $text.Contains("`r")) "it parses, ASCII, LF ($($errors.Count))"
$part = { param($name) $ast.Find({ param($a) $a -is [Management.Automation.Language.AssignmentStatementAst] -and $a.Left.Extent.Text -eq $name }.GetNewClosure(), $true).Right.Extent.Text.Trim() -replace '(?s)\A\{(.*)\}\z', '$1' }
$face = [scriptblock]::Create((& $part '$XiaohuStartFace'))

# When it is shown: as the launcher chooses its face, in a folder made for it.
$dir = Join-Path ([IO.Path]::GetTempPath()) "xiaohu-start-test-$PID"
$keep = @{}; foreach ($n in 'XIAOHU_START_WINDOW', 'XIAOHU_LAUNCHER_NEW', 'LOCALAPPDATA') { $keep[$n] = [Environment]::GetEnvironmentVariable($n) }
$see = {
    param([string]$Ini = '', [hashtable]$Env = @{}, [bool]$Off = $false)
    foreach ($n in 'XIAOHU_START_WINDOW', 'XIAOHU_LAUNCHER_NEW') { [Environment]::SetEnvironmentVariable($n, $Env[$n]) }
    $at = Join-Path $dir 'launcher.ini'
    if ($Ini) { [IO.File]::WriteAllText($at, $Ini) } elseif ([IO.File]::Exists($at)) { [IO.File]::Delete($at) }
    $s = @{ Repo = $dir; Off = $Off; Ask = $true; Wanted = $false; Error = '' }
    & $face $s
    if ($s.Error) { $s.Error } else { "$($s.Wanted)" }
}
try {
    [void][IO.Directory]::CreateDirectory((Join-Path $dir 'scripts')); [void][IO.Directory]::CreateDirectory((Join-Path $dir 'local\victory'))
    [Environment]::SetEnvironmentVariable('LOCALAPPDATA', (Join-Path $dir 'local'))
    $gui = Join-Path $dir 'scripts\launcher-gui.ps1'
    $line = { param($to, [switch]$Old) [IO.File]::WriteAllText($gui, "`n`$NewFaceByDefault = `$$to`n$(if (-not $Old) { 'function Close-StartWindow {' })`n") }
    & $line 'true'
    $said = @((& $see), (& $see "mode=3`r`nnew_face=1`r`n"), (& $see "new_face=0`r`n"), (& $see "new_face_open=1`r`n"), (& $see "new_face=0`r`n" @{ XIAOHU_LAUNCHER_NEW = '1' }), (& $see '' @{ XIAOHU_LAUNCHER_NEW = '0' }), (& $see '' @{ XIAOHU_START_WINDOW = '0' })) -join ' '
    Check ($said -ceq 'True True False False True False False') "before the new face alone: not for the old one, not after a start that got stuck, not where it is turned off ($said)"
    & $line 'false'
    $said = "$(& $see) $(& $see "new_face=1`r`n")"
    Check ($said -ceq 'False True') "where the old face is in front by the launcher's own line, only for who chose the new one ($said)"
    & $line 'true' -Old
    $said = "$(& $see) $(& $see "new_face=1`r`n") $([IO.File]::ReadAllText((Join-Path $scripts 'launcher-gui.ps1')).Contains('function Close-StartWindow {'))"
    Check ($said -ceq 'False False True') "not beside an older launcher that would not take it away again ($said)"
    Check ([regex]::Matches([IO.File]::ReadAllText((Join-Path $scripts 'launcher-gui.ps1')), '(?m)^\$NewFaceByDefault = \$(true|false)').Count -eq 1) 'that line stands in launcher-gui.ps1, once'
    & $line 'true'

    # Where a launcher is open from this folder: its mark has the name the launcher gives it, and a process that lives.
    . (Join-Path $scripts 'launch-checks.ps1')
    $mark = Join-Path $dir "local\victory\$((Get-LauncherInstanceKey $dir @{}).MarkerName)"
    $other = Get-Process | Where-Object { $_.Id -gt 100 -and $_.Id -ne $PID } | Select-Object -First 1
    [IO.File]::WriteAllText($mark, "$($other.Id) 4711"); $open = & $see
    [IO.File]::WriteAllText($mark, '2000000011 4711'); $gone = & $see
    Check ("$open $gone" -ceq 'False True') "not where a launcher is open from this folder; a mark of one that is gone does not count ($open $gone)"
    Check (@(Get-ChildItem -LiteralPath $dir -Recurse -File).Count -eq 2) 'nothing was written'
} finally {
    foreach ($n in @($keep.Keys)) { [Environment]::SetEnvironmentVariable($n, $keep[$n]) }
    Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue
}

# Its words are the new face's, in every language.
$words = @{}
foreach ($m in [regex]::Matches(([regex]::Match($text, '(?s)\$words = @\{(.+?)\r?\n        \}')).Groups[1].Value, "'([a-z.]+)' = '([^']+)'")) { $words[$m.Groups[1].Value] = $m.Groups[2].Value }
$faces = (@(Get-ChildItem -LiteralPath (Join-Path $scripts 'ui') -Filter *.ps1) | ForEach-Object { [IO.File]::ReadAllText($_.FullName) }) -join "`n"
$far = @($words.Keys | Where-Object { $faces -cnotmatch "'$([regex]::Escape($_))'\s*=\s*'$([regex]::Escape($words[$_]))'" })
$lack = foreach ($f in Get-ChildItem -LiteralPath (Join-Path $repo 'locales') -Filter *.json) { $all = [IO.File]::ReadAllText($f.FullName); foreach ($k in $words.Keys) { if (-not $all.Contains("`"launcher.new.$k`": `"")) { "$($f.BaseName):$k" } } }
Check ($words.Count -ge 9 -and -not $far.Count -and -not @($lack).Count) "its $($words.Count) words are the new face's own, in every language ($($far -join ' ') $($lack -join ' '))"

# The files it reads ahead are there, and Xiaohu-Launcher.cmd does without it.
$names = [regex]::Matches((& $part '$XiaohuStartAhead'), "'([a-z]+(?:[\\-][a-z-]+)+)'") | ForEach-Object { $_.Groups[1].Value }
$gone = @($names | Where-Object { -not (Test-Path -LiteralPath (Join-Path $scripts "$_.ps1")) })
Check (@($names).Count -gt 15 -and -not $gone.Count) "the $(@($names).Count) files it reads ahead are there ($($gone -join ' '))"
$cmd = [IO.File]::ReadAllText((Join-Path $repo 'Xiaohu-Launcher.cmd'))
Check ($cmd.Contains('if exist "%~dp0scripts\launcher-start.ps1" set "PS1=%~dp0scripts\launcher-start.ps1"') -and $cmd.Contains('set "PS1=%~dp0scripts\launcher-gui.ps1"')) 'Xiaohu-Launcher.cmd starts it where it is there, else the launcher itself'

# It ends as the launcher ends, and with an error where the launcher could not be read. A launcher made up for the test, in a folder with a name that is
# hard to get right; no window.
$dir = Join-Path ([IO.Path]::GetTempPath()) "xiaohu [start] (1) & test $PID"
$keep = @{}; foreach ($n in 'XIAOHU_START_WINDOW', 'XIAOHU_NO_PAUSE') { $keep[$n] = [Environment]::GetEnvironmentVariable($n) }
$shell = [Diagnostics.Process]::GetCurrentProcess().MainModule.FileName
$gui = Join-Path $dir 'scripts\launcher-gui.ps1'; $start = Join-Path $dir 'scripts\launcher-start.ps1'
try {
    [void][IO.Directory]::CreateDirectory((Join-Path $dir 'scripts'))
    [Environment]::SetEnvironmentVariable('XIAOHU_START_WINDOW', '0'); [Environment]::SetEnvironmentVariable('XIAOHU_NO_PAUSE', '1')
    [IO.File]::WriteAllText($start, $text)
    $run = { param($Body) if ($null -ne $Body) { [IO.File]::WriteAllText($gui, $Body) } else { [IO.File]::Delete($gui) }; $ErrorActionPreference = 'Continue'; $null = & $shell -NoProfile -ExecutionPolicy Bypass -STA -File $start 2>&1; $LASTEXITCODE }
    $codes = @((& $run "param([int]`$CloseAfter = 0)`n`$null = cmd /c exit 7`nexit 0"), (& $run 'exit 3'), (& $run "Write-Host 'begun'`nfunction Show-All { if (`$true) { Write-Host 'cut in ha"), (& $run "`$ErrorActionPreference = 'Stop'; throw 'broke'"), (& $run $null)) -join ' '
    Check ($codes -ceq '0 3 1 1 1') "it ends with the launcher's own code (0, 3), and with an error where the launcher is cut in half, breaks off or is gone ($codes)"
    # And with the small window standing there, far off the screen: a launcher that breaks off after it has come. It used to stand there for ever.
    [Environment]::SetEnvironmentVariable('XIAOHU_START_WINDOW', $null)
    $wasNew = [Environment]::GetEnvironmentVariable('XIAOHU_LAUNCHER_NEW')
    try {
        [Environment]::SetEnvironmentVariable('XIAOHU_LAUNCHER_NEW', '1')
        # (And it holds no file: an update of the launcher puts new ones in their place while this program still runs.)
        [void][IO.Directory]::CreateDirectory((Join-Path $dir 'assets')); [IO.File]::Copy((Join-Path $repo 'assets\xiaohu.ico'), (Join-Path $dir 'assets\xiaohu.ico'), $true)
        [IO.File]::WriteAllText($gui, "param([int]`$CloseAfter = 0)`nfor (`$i = 0; `$i -lt 400 -and -not `$XiaohuStartWindow.Shown; `$i++) { [Threading.Thread]::Sleep(50) }`n[Threading.Thread]::Sleep(2500)`n`$icon = 'free'; try { [IO.File]::Open([IO.Path]::Combine([IO.Path]::GetDirectoryName(`$PSScriptRoot), 'assets\xiaohu.ico'), 'Open', 'ReadWrite', 'None').Dispose() } catch { `$icon = 'held' }`n[IO.File]::WriteAllText((Join-Path `$PSScriptRoot 'shown.txt'), `"`$(`$XiaohuStartWindow.Shown -gt 0) `$(`$XiaohuStartWindow.Done) `$icon`")`nthrow 'broke'`n# function Close-StartWindow {")
        $psi = New-Object Diagnostics.ProcessStartInfo($shell, "-NoProfile -ExecutionPolicy Bypass -STA -File `"$start`" -CloseAfter 5")
        $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
        $p = [Diagnostics.Process]::Start($psi); $err = $p.StandardError.ReadToEndAsync(); $out = $p.StandardOutput.ReadToEndAsync()
        $ended = $p.WaitForExit(60000); if (-not $ended) { $p.Kill() }
        $seen = Join-Path $dir 'scripts\shown.txt'; $seen = if (Test-Path -LiteralPath $seen) { [IO.File]::ReadAllText($seen) } else { 'nothing' }
        Check ($ended -and $p.ExitCode -ne 0 -and $seen -ceq 'True False free') "the small window stays while the launcher works and holds no file, and one that breaks off then ends, with an error (ended $ended, shown $seen$(if ($ended) { ", code $($p.ExitCode)" }))"
        # A launcher that is closed and hangs at its end: ended by the clock it is given, with 0.
        [IO.File]::WriteAllText($gui, "param([int]`$CloseAfter = 0)`nfor (`$i = 0; `$i -lt 400 -and -not `$XiaohuStartWindow.Shown; `$i++) { [Threading.Thread]::Sleep(50) }`n`$clock = New-Object Threading.Timer(`$XiaohuStartWindow.End, `$null, 1500, [Threading.Timeout]::Infinite)`n[Threading.Thread]::Sleep(60000)`nexit 5`n# function Close-StartWindow {")
        $p = [Diagnostics.Process]::Start($psi); $err = $p.StandardError.ReadToEndAsync(); $out = $p.StandardOutput.ReadToEndAsync()
        $ended = $p.WaitForExit(45000); if (-not $ended) { $p.Kill() }
        Check ($ended -and $p.ExitCode -eq 0) "a launcher that is closed and does not go is ended, without an error (ended $ended$(if ($ended) { ", code $($p.ExitCode)" }))"
    } finally { [Environment]::SetEnvironmentVariable('XIAOHU_LAUNCHER_NEW', $wasNew) }
} finally {
    foreach ($n in @($keep.Keys)) { [Environment]::SetEnvironmentVariable($n, $keep[$n]) }
    Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue
}

# Stopped before its first line (here: it does not parse), Xiaohu-Launcher.cmd starts the launcher itself; else the launcher runs once, also where it
# ends with an error.
$dir = Join-Path ([IO.Path]::GetTempPath()) "xiaohu [cmd] (1) & test $PID"
$keep = @{}; foreach ($n in 'XIAOHU_START_WINDOW', 'XIAOHU_NO_PAUSE', 'XH_START_MARK') { $keep[$n] = [Environment]::GetEnvironmentVariable($n) }
try {
    [void][IO.Directory]::CreateDirectory((Join-Path $dir 'scripts'))
    [Environment]::SetEnvironmentVariable('XIAOHU_START_WINDOW', '0'); [Environment]::SetEnvironmentVariable('XIAOHU_NO_PAUSE', '1')
    [IO.File]::WriteAllText((Join-Path $dir 'Xiaohu-Launcher.cmd'), $cmd)
    $left = { @(Get-ChildItem -LiteralPath ([IO.Path]::GetTempPath()) -Filter 'xiaohu-start-*.txt').Count }
    $was = & $left
    $run = {
        param([string]$Start, [int]$Code)
        [IO.File]::WriteAllText((Join-Path $dir 'scripts\launcher-start.ps1'), $Start)
        [IO.File]::WriteAllText((Join-Path $dir 'scripts\launcher-gui.ps1'), "param([int]`$CloseAfter = 0)`n[IO.File]::AppendAllText((Join-Path `$PSScriptRoot 'ran.txt'), 'x')`nexit $Code")
        $psi = New-Object Diagnostics.ProcessStartInfo("$env:SystemRoot\System32\cmd.exe", "/d /c `"`"$dir\Xiaohu-Launcher.cmd`"`"")
        $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
        $p = [Diagnostics.Process]::Start($psi); $err = $p.StandardError.ReadToEndAsync(); $out = $p.StandardOutput.ReadToEnd(); $p.WaitForExit()
        $ran = Join-Path $dir 'scripts\ran.txt'; $n = 0; if (Test-Path -LiteralPath $ran) { $n = [IO.File]::ReadAllText($ran).Length; [IO.File]::Delete($ran) }
        "$($p.ExitCode)/$n/$($out -match 'exited with an error')"
    }
    # (The fifth ends while the small window is being made, before the launcher.)
    $broken = $text.Replace('$XiaohuStartWindow = [hashtable]', "throw 'broken'`n`$XiaohuStartWindow = [hashtable]")
    $said = @((& $run $text 0), (& $run $text 1), (& $run 'function f { ' 0), (& $run 'function f { ' 1), (& $run $broken 0)) -join ' '
    Check ($broken -cne $text -and $cmd -match 'System32\\WindowsPowerShell\\v1\.0\\powershell\.exe" [^\r\n]*"%GUI%"' -and $said -ceq '0/1/False 1/1/True 0/1/False 1/1/True 0/1/False' -and (& $left) -eq $was) "where this script alone is stopped Xiaohu-Launcher.cmd starts the launcher itself, and never twice ($said)"
} finally {
    foreach ($n in @($keep.Keys)) { [Environment]::SetEnvironmentVariable($n, $keep[$n]) }
    Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue
}

# The other face: the launcher opens again by this very line, in such a folder as well.
$line = [regex]::Match([IO.File]::ReadAllText((Join-Path $scripts 'launcher-gui.ps1')), "(?m)^    try \{ (\`$again = .+?) \} catch \{").Groups[1].Value
$dir = Join-Path ([IO.Path]::GetTempPath()) "xiaohu [again] (1) & test $PID"
try {
    [void][IO.Directory]::CreateDirectory($dir)
    [IO.File]::WriteAllText((Join-Path $dir 'Xiaohu-Launcher.cmd'), "@echo off`r`necho here>opened.txt`r`nexit`r`n")
    $repo = $dir; $why = ''
    try { . ([scriptblock]::Create($line.Replace('$again.UseShellExecute = $true', '$again.UseShellExecute = $true; $again.WindowStyle = "Hidden"'))) } catch { $why = $_.Exception.Message }
    $until = (Get-Date).AddSeconds(10); while (-not (Test-Path -LiteralPath (Join-Path $dir 'opened.txt')) -and (Get-Date) -lt $until) { Start-Sleep -Milliseconds 100 }
    Check ($line -and -not $why -and (Test-Path -LiteralPath (Join-Path $dir 'opened.txt'))) "after the other face was chosen the launcher opens again, whatever the folder is called ($why)"
} finally { Start-Sleep -Milliseconds 300; Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue }
# In front after the start: not where the player has gone to another program meanwhile. Windows is played by a class of the test; then the real calls once.
Add-Type -TypeDefinition 'using System; public static class StartTestApi { public static IntPtr Front, Black, Root; public static int Of; public static IntPtr GetForegroundWindow() { return Front; } public static int GetWindowThreadProcessId(IntPtr h, ref int p) { p = Of; return 1; } public static IntPtr GetConsoleWindow() { return Black; } public static IntPtr GetAncestor(IntPtr h, int k) { return Root; } }'
$guiAst = [Management.Automation.Language.Parser]::ParseFile((Join-Path $scripts 'launcher-gui.ps1'), [ref]$null, [ref]$null)
. ([scriptblock]::Create($guiAst.Find({ param($a) $a -is [Management.Automation.Language.FunctionDefinitionAst] -and $a.Name -eq 'Test-StartFront' }, $true).Extent.Text))
$ask = { param([int]$Front, [int]$Of, [bool]$Active = $false, $Api = [StartTestApi]) [StartTestApi]::Front = [IntPtr]$Front; [StartTestApi]::Of = $Of; [StartTestApi]::Black = [IntPtr]50; [StartTestApi]::Root = [IntPtr]51; Test-StartFront @{ Active = $Active; Api = $Api; First = [IntPtr]40 } }
$said = @((& $ask 99 1 $true), (& $ask 40 1), (& $ask 50 1), (& $ask 51 1), (& $ask 99 $PID), (& $ask 0 0), (& $ask 99 1), (& $ask 99 1 $false $null)) -join ' '
Check ($said -ceq 'True True True True True True False False') "after the start the launcher comes to the front: before its black window and the one it was started from, not before a program the player has gone to ($said)"
$block = [regex]::Match($text, '(?s)\$made = \[Reflection\.Emit.+?\$api = \$made\.CreateType\(\)').Value
$said = try { . ([scriptblock]::Create($block)); $at = $api::GetForegroundWindow(); $of = 0; [void]$api::GetWindowThreadProcessId($at, [ref]$of); [void]$api::GetAncestor($api::GetConsoleWindow(), 3); "$($at -is [IntPtr]) $($at -eq [IntPtr]::Zero -or $of -gt 0)" } catch { $_.Exception.Message }
Check ($said -ceq 'True True') "Windows is asked which window is in front without a compiler ($said)"
if ($script:Bad) { Write-Host "launcher-start: $($script:Bad) FAILED"; exit 1 }
Write-Host 'launcher-start: ok'
exit 0