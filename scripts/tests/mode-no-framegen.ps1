# A mode that says "no frame gen" starts without it, in Classic and in Native, and what a mode's name promises is what it sets.
#   pwsh -NoProfile -File scripts\tests\mode-no-framegen.ps1 [-Work <folder>] [-All]      (powershell 5.1 too)
# No window and no game: the launcher's own functions are taken out of launcher-gui.ps1 and clicked on with stand-ins for what they show. What Classic
# would start with says a copy of play-foxhound.ps1 that ends where its settings are whole, as in ram16-framegen.ps1; what Native would, the order in
# which its settings\mod.rs takes them (Get-NativeWould below; the first start itself is tried in that file's own tests).
param([string]$Work = '', [switch]$All)
$ErrorActionPreference = 'Stop'
$scripts = Split-Path $PSScriptRoot -Parent
$tree = Split-Path $scripts -Parent
if (-not $Work) { $Work = if (Test-Path -LiteralPath 'E:\vt\tmp' -PathType Container) { 'E:\vt\tmp' } else { [IO.Path]::GetTempPath() } }
$root = Join-Path $Work ("mode-no-framegen-{0}-{1}" -f $PID, ([guid]::NewGuid().ToString('N').Substring(0, 6)))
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
function Put([string]$Path, [string]$Text) { [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($Path)); [IO.File]::WriteAllText($Path, $Text, $utf8) }
function Get-Text([string]$Path) { if ([IO.File]::Exists($Path)) { [IO.File]::ReadAllText($Path) } else { '(none)' } }

try {
    & $clear
    $env:LOCALAPPDATA = Join-Path $root 'local'
    foreach ($d in 'scripts', 'local', 'amd-sdk\FidelityFX\bin', 'nvidia-sdk\Streamline\bin\x64') { [void][IO.Directory]::CreateDirectory((Join-Path $root $d)) }
    . (Join-Path $scripts 'launch-checks.ps1')
    . (Join-Path $scripts 'launcher-native.ps1')
    . (Join-Path $scripts 'launcher-wish.ps1')
    $SelfTest = $false; $Snapshot = ''; $repo = $tree
    $tokens = $null; $errors = $null
    $parts = [Management.Automation.Language.Parser]::ParseFile((Join-Path $scripts 'launcher-gui.ps1'), [ref]$tokens, [ref]$errors).EndBlock.Statements
    $code = foreach ($p in $parts) {
        if ($p -is [Management.Automation.Language.FunctionDefinitionAst]) { $p.Extent.Text }
        elseif ($p -is [Management.Automation.Language.AssignmentStatementAst] -and $p.Left.Extent.Text -in '$Modes', '$ModeIds', '$ModeConflictEnglish', '$ModeBackupFile', '$ModeBackupIni', '$ModeBackupNatIni', '$ModeBackupNatMenu', '$IniName', '$SettingsName', '$DefaultSettingsHeader') { $p.Extent.Text }
    }
    . ([scriptblock]::Create($code -join "`n"))

    # ---- Stand-ins ----
    $file = Join-Path $root 'victory-settings.txt'; $gameIni = Join-Path $root 'classic\7952987A\settings.ini'; $title = Join-Path $root 'data-native\7952987A'; $natIni = Join-Path $title 'settings.ini'
    $place = @{ Trouble = ''; Data = (Join-Path $root 'data-native'); Cache = (Join-Path $root 'cache-native'); Title = $title; ClassicData = (Join-Path $root 'classic') }
    $script:SettingsDir = $root; $script:SettingsFileOverride = ''; $script:NativeScriptReady = $true; $script:ReadOnlyMode = $false; $script:Runs = ''; $script:Said = ''; $script:Recommended = '3'
    $script:Readings = @{ CardMB = 12010; GpuName = 'NVIDIA GeForce RTX 4070'; NativeRadeon = $false }
    function Get-WindowGameIni { return $gameIni }
    function Update-GameIniRows { $script:GameIniRows = Read-GameIniPathRows $gameIni }
    function Get-OldSettingsFile { return '' }
    function Get-NativePlace($Menu, [string]$Repo) { return $place }
    function Get-NativeExe([string]$Repo) { return 'X:\native.exe' }
    function Get-GameProcesses { if ($script:Runs -eq 'classic') { 'one' } }
    function Get-NativeProcesses([string]$Exe) { }
    function Test-NativeGameRunning($Processes) { return $script:Runs -eq 'native' }
    function Set-Status([string]$Text) { $script:Said = $Text }
    function Select-Mode([string]$Id, [switch]$FromUser, [switch]$ShownLater) { $script:Mode = $Id; $script:ModeFromUser = [bool]$FromUser }
    foreach ($n in 'Update-ModeVisuals', 'Update-SettingsUi', 'Update-Ask', 'Show-SixtyCard', 'Show-WeakCpu', 'Start-ShaderStatusRefresh', 'Save-StartVisMark') { Set-Item "function:$n" { } }
    $Brush = @{}
    $ui = @{}; foreach ($n in 'RecUse', 'AskCard', 'ModeConflictBar', 'ModeConflictText', 'ModeConflictUseBtn', 'ModeConflictUndoBtn') { $ui[$n] = New-Object psobject -Property @{ IsEnabled = $false; Visibility = ''; Text = ''; Content = ''; Foreground = $null; Background = $null; BorderBrush = $null } }
    Set-Item function:Update-ModeConflictUi ([scriptblock]::Create((Get-Item function:Update-ModeConflictUi).Definition.Replace('[Windows.Automation.AutomationProperties]::SetName(', '[void]@(')))

    # A player: the mode that is saved, Classic's two files, Native's own ($null: Native was never started), launcher.ini beside the mode.
    function New-Player([string]$Mode, [string]$Engine = 'native', [string]$Lines = '', [string]$Rows = '', $Native = $null, [hashtable]$Ini = @{}) {
        foreach ($f in $file, $gameIni, (Join-Path $root 'launcher.ini')) { if ([IO.File]::Exists($f)) { [IO.File]::Delete($f) } }
        if ([IO.Directory]::Exists($title)) { [IO.Directory]::Delete($title, $true) }
        [void][IO.Directory]::CreateDirectory($title)
        if ($Lines) { Put $file $Lines }
        if ($Rows) { Put $gameIni $Rows }
        if ($null -ne $Native) { Put $natIni $Native }
        $h = @{ mode = $Mode; mode_chosen = '1' }; foreach ($k in $Ini.Keys) { $h[$k] = $Ini[$k] }
        Write-LauncherIni $root $h
        $script:Mode = $Mode; $script:Engine = $Engine; $script:Runs = ''; $script:Said = ''; $script:ModeChangedInSession = $false; $script:StartVisualPlan = $null; $script:AskState = ''; $script:F1Model = $null
        Update-GameIniRows
    }
    function Get-Mark([string]$Name) { return "$((Read-LauncherIni $root)[$Name])" }
    $whole = { "$(Get-Text $file)|$(Get-Text $gameIni)|$(Get-Text $natIni)" }

    # Native, as its settings.ini, what the launcher hands on, Classic's two files and the Play page's line are taken there, one before the other.
    function Get-NativeWould([string]$Mode) {
        $menu = Read-VictorySettingsMap $file
        $said = ConvertTo-ModeFg "$($menu['XIAOHU_NATIVE_FRAME_GENERATION'])"; if ($said) { return $said }
        $said = ConvertTo-ModeFg "$((Read-NativeKeptRows $place).Ini['frame_generation'])"; if ($said) { return $said }
        if (Test-ClassicHasFg $menu $script:GameIniRows) {
            if ((Test-NativeFirstStart $place) -and (Get-NativeChosenForNative (Read-LauncherIni $root)) -notlike '*frame_generation*') { return 'off' }
            return 'on, from Classic'
        }
        foreach ($p in (Get-NativePlayLine $Mode 'medium' 12010) -split ';') { if ($p -like 'frame_generation=*') { return $p.Substring(17) } }
    }

    # Classic, through its own start script.
    foreach ($f in 'amd_fidelityfx_loader_dx12.dll', 'amd_fidelityfx_framegeneration_dx12.dll', 'amd_fidelityfx_upscaler_dx12.dll') { Put (Join-Path $root "amd-sdk\FidelityFX\bin\$f") 'x' }
    foreach ($f in 'nvngx_dlss.dll', 'nvngx_dlssg.dll', 'sl.interposer.dll') { Put (Join-Path $root "nvidia-sdk\Streamline\bin\x64\$f") 'x' }
    Put (Join-Path $root 'scripts\launch-checks.ps1') ([IO.File]::ReadAllText((Join-Path $scripts 'launch-checks.ps1')) + @'

function Get-SelectedCard([string]$Named = '') { return [pscustomobject]@{ Name = 'NVIDIA GeForce RTX 4070'; DedicatedMB = [int64]12010; DriverVersion = ''; IsIntegrated = $false } }
function Initialize-FsrFiles { }
function Test-StablePathEnabled { return $false }
function Get-LaunchReadings { throw 'not read here' }
'@)
    $t = [IO.File]::ReadAllText((Join-Path $scripts 'play-foxhound.ps1')).Replace("`r`n", "`n")
    $a = $t.IndexOf("& (Join-Path `$PSScriptRoot 'cpu-check.ps1')"); $b = $t.IndexOf('# Auto-wire Xiaohu (XIAOHU_*) paths'); $c = $t.IndexOf('# Compute Xiaohu CLI budgets')
    if ($a -lt 0 -or $b -lt $a -or $c -lt $b) { throw 'play-foxhound.ps1 no longer has the three places this test cuts it at' }
    $t = $t.Substring(0, $a) + "`$exeParentDir = 'X:\game'`n" + $t.Substring($b, $c - $b) + "`n`$global:NoFgOut = [bool]`$fgOn`nreturn`n"
    Put (Join-Path $root 'scripts\play-foxhound.ps1') $t.Replace('(Get-CimInstance Win32_ComputerSystem -OperationTimeoutSec 3 -ErrorAction Stop).TotalPhysicalMemory', '34359738368')
    # The options of each mode, read out of play-gta6-framegen.ps1.
    $console = [IO.File]::ReadAllText((Join-Path $scripts 'play-gta6-framegen.ps1'))
    $dlssPreset = 'balanced'; $scaleInfo = @{ Value = '0.58' }; $optsOf = @{}
    foreach ($m in [regex]::Matches($console, "(?m)^\s+'(\d)' \{ \`$opts = (@\{[^\r\n]*?\}); \`$what = '([^'\r\n]*(?:''[^'\r\n]*)*)'")) { $optsOf[$m.Groups[1].Value] = @{ Opts = (& ([scriptblock]::Create($m.Groups[2].Value))); What = $m.Groups[3].Value } }
    if ($console -match "(?m)^if \(\`$Ram16\) \{\r?\n\s+\`$opts = (@\{[^\r\n]*\})\r?\n\s+\`$what = '([^']*)'") { $what16 = $Matches[2]; $optsOf['16'] = @{ Opts = (& ([scriptblock]::Create($Matches[1]))); What = $what16 } }
    function Get-ClassicWould([string]$Mode, [hashtable]$Window = @{}) {
        & $clear
        $global:XiaohuOwnChoices = $null; $global:XiaohuOwnFrameGen = $null; $global:XiaohuOwnSize = $null; $global:NoFgOut = $null
        $env:VICTORY_HOME = Join-Path $root 'local'; $env:XIAOHU_SETTINGS_INI = $gameIni
        foreach ($k in $Window.Keys) { Set-Item "Env:$k" $Window[$k] }
        $o = $optsOf[$Mode].Opts.Clone(); $o['More'] = @{ VICTORY_LAUNCHER_MODE = $Mode }
        try { & (Join-Path $root 'scripts\play-foxhound.ps1') -Exe 'X:\game\g.exe' @o *> $null } finally { & $clear }
        if ($null -eq $global:NoFgOut) { throw "mode ${Mode}: the start ended early" }
        return $(if ($global:NoFgOut) { 'on' } else { 'off' })
    }

    # ---- 1. What a mode's name says ----
    foreach ($m in $Modes) {
        $says = "$($m.Title) $($m.Sub)"; $id = $m.Id
        $without = $says -match 'no frame gen|without frame gen'; $with = -not $without -and $says -match '(?:\+|with) frame gen|same as mode 1'
        Test-That ($without -ne $with) "mode ${id}: its name says with or without frame generation ($says)"
        Test-That ((Test-ModeFrameGen $id) -eq $with) "mode ${id}: the launcher takes it for a mode $(if ($with) { 'with' } else { 'without' })"
        $c = Get-ModeExpectedValues $id 'classic' 16304; $n = Get-ModeExpectedValues $id 'native' 16304
        Test-That ($c.FgOn -eq $with -and $n.FgOn -eq $with) "mode ${id}: frame generation in Classic $($c.FgOn), in Native $($n.FgOn)"
        Test-That ($optsOf.ContainsKey($id) -and [bool]$optsOf[$id].Opts.FrameGen -eq $with -and ($optsOf[$id].What -match 'no frame generation') -eq $without) "mode ${id}: the console's start sets the same and says it"
        if ($says -match '1440p' -or $says -match '1080p') { $size = if ($says -match '1440p') { '2560x1440' } else { '1920x1080' }; Test-That ($c.Resolution -eq $size -and $n.Resolution -eq $size) "mode ${id}: $size" }
        if ($says -match 'Series (S|X)') { $which = "series-$($Matches[1].ToLowerInvariant())"; Test-That ($c.Console -eq $which -and $n.Console -eq $which) "mode ${id}: $which" }
        Test-That (($says -match 'no frame-rate limit') -eq ($c.FrameRate -eq 'uncapped') -and ($c.FrameRate -eq 'uncapped') -eq ($optsOf[$id].Opts.Fps -eq 1000)) "mode ${id}: a limit, or none"
        # Clicked by somebody who has it on everywhere, in either engine.
        foreach ($engine in 'classic', 'native') {
            New-Player '99' $engine "VICTORY_MENU_FRAMEGEN=2`r`nXIAOHU_FRAME_GENERATION=2x`r`nVICTORY_FSR_FRAMEGEN=1`r`nXIAOHU_NATIVE_FRAME_GENERATION=2x`r`nXIAOHU_HDR=1`r`n" "[picture]`r`nframe_generation = 2x`r`nhdr = on`r`n" "[picture]`nframe_generation = 2x`nhdr = on`n"
            $was = & $whole
            Invoke-ModeClicked $id
            $got = "$(Get-ClassicWould $id)/$(Get-NativeWould $id)"
            if ($without) { Test-That ($got -ceq 'off/off' -and (Get-Text $file) -like '*XIAOHU_HDR=1*' -and (Get-Text $gameIni) -like '*hdr = on*' -and (Get-Text $natIni) -like '*hdr = on*' -and $script:Said -ceq $ModeConflictEnglish.fg_off.Replace('{0}', (Get-ModeLabel $id))) "mode $id clicked with ${engine}: off in both, nothing else gone, and it is said ($got; $($script:Said))" }
            # (The two without a limit say so, and that they run with generated frames.)
            else { Test-That ($got -ceq 'on/2x' -and (& $whole) -ceq $was -and $script:Said -ceq $(if ($id -in '5', '6') { Get-TableText $WishMoreSaid 'mode_both' @($id) (Get-AskLanguage) } else { '' })) "mode $id clicked with ${engine}: stays on, no file is touched ($got; $($script:Said))" }
        }
    }

    foreach ($pick in '2', '16') {
        # ---- 2. A new player ----
        New-Player '3'
        Invoke-ModeClicked $pick
        Test-That ("$(Get-ClassicWould $pick)/$(Get-NativeWould $pick)" -ceq 'off/off' -and (& $whole) -ceq '(none)|(none)|(none)' -and $script:Said -ceq '' -and (Get-Mark 'fg_off_for') -ceq $pick) "new player, mode ${pick}: without, no file is made and nothing is said"

        # ---- 3. From Classic with both on, Native never started ----
        $both = "VICTORY_MENU_FRAMEGEN=2`r`nXIAOHU_REFL_RAYS_HIGH=3`r`n"
        New-Player '1' 'native' $both "[picture]`r`nframe_generation = 2x`r`nreflection_rays = reconstructed`r`n" $null @{ native_chose_fg = '1' }
        Invoke-ModeClicked $pick
        Test-That ("$(Get-ClassicWould $pick)/$(Get-NativeWould $pick)" -ceq 'off/off' -and (Get-NativeChosenForNative (Read-LauncherIni $root)) -ceq '' -and (Get-Text $file) -like '*XIAOHU_REFL_RAYS_HIGH=3*' -and -not [IO.File]::Exists($natIni)) "from Classic with both on, mode ${pick}: frame generation is off, Classic keeps its Ray Reconstruction, Native's file is not made"
        Test-That ((Get-NativeClassicRrFgNotice 'native' $place (Read-VictorySettingsMap $file) $script:GameIniRows (Read-LauncherIni $root)) -ceq $NativeEnglish.classic_rr_fg_off) "and the Play page says that Native begins without Classic's Ray Reconstruction"
        # (Marked for Native once, and nothing is on: the mark goes, or Classic's would come along later.)
        New-Player '1' 'native' '' '' $null @{ native_chose_fg = '1' }
        Invoke-ModeClicked $pick; $script:Engine = 'classic'; Put $file $both
        Test-That ((Get-NativeWould $pick) -ceq 'off') "an old wish for Native does not outlast the choice of mode $pick"

        # ---- 4. Turned on after the choice ----
        foreach ($where in 'Native''s F1', 'Classic''s F1', 'Settings') {
            New-Player '3' 'native' $both '' "[picture]`nframe_generation = 2x`n"
            Invoke-ModeClicked $pick
            switch ($where) { "Native's F1" { Put $natIni "[picture]`nframe_generation = 3x`n" } "Classic's F1" { Put $gameIni "[picture]`r`nframe_generation = 3x`r`n" } default { Put $file "VICTORY_MENU_FRAMEGEN=3`r`n" } }
            Update-GameIniRows; $was = & $whole; $script:Said = ''
            Complete-ModeFgOff; Invoke-ModeClicked $pick; Complete-ModeFgOff
            Test-That ((& $whole) -ceq $was -and $script:Said -ceq '' -and (Get-NativeWould $pick) -ne 'off') "mode ${pick}, then on in ${where}: starts and clicks on the same mode leave it ($(Get-NativeWould $pick))"
        }

        # ---- 5. The mode was chosen in a version before, and it is still on ----
        New-Player $pick 'native' $both '' "[picture]`nframe_generation = 2x`n"
        $was = & $whole; Complete-ModeFgOff
        Test-That ((& $whole) -ceq $was) "mode $pick from a version before: a start changes nothing"
        Invoke-ModeClicked $pick
        Test-That ("$(Get-ClassicWould $pick)/$(Get-NativeWould $pick)" -ceq 'off/off') 'and one click on it is the wish'

        # ---- 6. Chosen while a game runs ----
        foreach ($engine in 'classic', 'native') {
            New-Player '3' $engine $both '' "[picture]`nframe_generation = 2x`n" @{ native_chose_fg = '1' }
            $was = & $whole; $script:Runs = $engine
            Invoke-ModeClicked $pick
            Test-That ((& $whole) -ceq $was -and $script:Said -ceq $ModeConflictEnglish.fg_off_next.Replace('{0}', (Get-ModeLabel $pick)) -and (Get-Mark 'native_chose_fg') -ceq '1') "mode $pick while $engine runs: no file is touched, and it is said"
            Complete-ModeFgOff
            Test-That ((& $whole) -ceq $was) 'as long as it runs'
            $script:Runs = ''; Complete-ModeFgOff
            Test-That ("$(Get-ClassicWould $pick)/$(Get-NativeWould $pick)" -ceq 'off/off' -and (Get-Mark 'fg_off_wait') -ceq '' -and (Get-Mark 'fg_off_for') -ceq $pick) 'the next PLAY is without'
        }
        New-Player '3' 'native' $both '' "[picture]`nframe_generation = 2x`n"
        $script:Runs = 'native'; Invoke-ModeClicked $pick; $script:Runs = ''
        Put $natIni "[picture]`nframe_generation = 4x`n"; $was = & $whole
        Complete-ModeFgOff
        Test-That ((& $whole) -ceq $was -and (Get-NativeWould $pick) -ceq '4x') 'changed in F1 after that click: the later choice stays'
        New-Player '3' 'native' $both '' "[picture]`nframe_generation = 2x`n"
        $script:Runs = 'native'; Invoke-ModeClicked $pick; $script:Runs = ''; $was = & $whole
        Invoke-ModeClicked '1'; Complete-ModeFgOff
        Test-That ((& $whole) -ceq $was -and (Get-Mark 'fg_off_wait') -ceq '') 'another mode after that click: nothing goes'

        # (On in one place alone, beside other lines as in every real file.)
        foreach ($engine in 'classic', 'native') { foreach ($c in @("XIAOHU_HDR=1`r`nVICTORY_MENU_FRAMEGEN=2`r`nVICTORY_MENU_RES=1080`r`n", ''), @("XIAOHU_HDR=1`r`nVICTORY_MENU_RES=1080`r`n", "[picture]`r`nhdr = on`r`nframe_generation = 2x`r`n")) {
            New-Player '3' $engine $c[0] $c[1] "[picture]`nhdr = on`n"
            $was = & $whole; Invoke-ModeClicked $pick
            Test-That ((& $whole) -notmatch 'FRAMEGEN|= 2x' -and (Get-Text $file) -like '*XIAOHU_HDR=1*VICTORY_MENU_RES=1080*' -and (Get-NativeWould $pick) -ceq 'off' -and $script:Said) "mode $pick clicked with ${engine}, on in $(if ($c[1]) { "Classic's settings.ini" } else { 'victory-settings.txt' }) alone: it goes"
            Invoke-ModeUndoValues
            Test-That ((& $whole) -ceq $was) 'and comes back byte for byte'
        } }
        # (On in several places: each is looked at by itself, whichever counts first.)
        foreach ($c in @('classic', "[picture]`nframe_generation = 2x`n", 'game'), @('classic', "[picture]`nframe_generation = 2x`n", 'line'), @('native', "[picture]`nhdr = on`n", 'native')) {
            New-Player '3' $c[0] $both "[picture]`r`nframe_generation = 2x`r`n" $c[1]
            $script:Runs = $c[0]; Invoke-ModeClicked $pick
            switch ($c[2]) { 'game' { Put $gameIni "[picture]`r`nframe_generation = 4x`r`n" } 'line' { Put $file "VICTORY_MENU_FRAMEGEN=4`r`n" } default { Put $natIni "[picture]`nframe_generation = 2x`n" } }
            $was = & $whole
            $script:Runs = ''; Complete-ModeFgOff; Invoke-ModeClicked $pick
            Test-That ((& $whole) -ceq $was) "mode $pick while $($c[0]) runs, then on in its $($c[2]): the later choice stays, whatever the other places say"
        }
        foreach ($runs in 'native', '') {
            New-Player '3' 'native' $both '' "[picture]`nframe_generation = 2x`n"
            $script:Runs = 'native'; Invoke-ModeClicked $pick; Put $natIni "[picture]`nframe_generation = 4x`n"; $was = & $whole
            $script:Runs = $runs; Invoke-ModeClicked $pick; $script:Runs = ''; Complete-ModeFgOff
            Test-That ((& $whole) -ceq $was) "and another click on mode $pick $(if ($runs) { 'while it runs' } else { 'after the game' }) does not take it away"
        }
        New-Player '3' 'native' $both '' "[picture]`nframe_generation = 2x`n"
        $script:Runs = 'native'; Invoke-ModeClicked $pick; Put $natIni "[picture]`nframe_generation = off`n"; $script:Runs = ''
        Invoke-ModeClicked $pick
        Test-That ("$(Get-ClassicWould $pick)/$(Get-NativeWould $pick)" -ceq 'off/off' -and (Get-Mark 'fg_off_wait') -ceq '') 'turned off in F1 after that click, and clicked once more: off in both'

        # ---- 7. Said on the page, and put back ----
        New-Player '3' 'native' $both "[picture]`r`nframe_generation = 2x`r`n" "[picture]`nframe_generation = 2x`n" @{ native_chose_fg = '1' }
        $was = & $whole
        Invoke-ModeClicked $pick; Update-ModeConflictUi
        Test-That ($ui.ModeConflictText.Text -like "$($ModeConflictEnglish.fg_off.Replace('{0}', (Get-ModeLabel $pick)))*" -and $ui.ModeConflictUndoBtn.Visibility -eq 'Visible') "mode ${pick}: the bar says what was turned off, with Put back ($($ui.ModeConflictText.Text))"
        Invoke-ModeUndoValues; Complete-ModeFgOff; Invoke-ModeClicked $pick
        Test-That ((& $whole) -ceq $was -and (Get-Mark 'native_chose_fg') -ceq '1') "mode ${pick}: put back byte for byte, and it stays so"

        # (A line the launcher had set itself, "Choose for me": it is the launcher's again.)
        New-Player '3' 'classic' "VICTORY_MENU_FRAMEGEN=2`r`nXIAOHU_HDR=1`r`n" '' $null @{ own = 'VICTORY_MENU_FRAMEGEN:2' }
        $was = & $whole; Invoke-ModeClicked $pick; $gone = Get-Mark 'own'; Invoke-ModeUndoValues; $back = Get-Mark 'own'; Invoke-ModeUndoValues
        Test-That ($gone -ceq '' -and $back -ceq 'VICTORY_MENU_FRAMEGEN:2' -and (& $whole) -ceq $was -and (Get-Mark 'own') -ceq $back) "mode ${pick}: put back with whose it was, and a second click on that does nothing ($gone / $back)"
        # (By hand, for Native alone.)
        New-Player '3' 'native' "XIAOHU_SETTING_FRAME_GENERATION=2x`r`n"
        Invoke-ModeClicked $pick
        Test-That ((Get-Text $file) -notlike '*FRAME_GENERATION*') 'the line that any row may have, which Native reads too, goes as well'

        # A file nobody may write: all stays, it is said, and the next click tries again.
        New-Player '3' 'native' $both '' "[picture]`nframe_generation = 2x`n"
        $was = & $whole
        [IO.File]::SetAttributes($natIni, 'ReadOnly')
        try { Invoke-ModeClicked $pick } finally { [IO.File]::SetAttributes($natIni, 'Normal') }
        $failed = (& $whole) -ceq $was -and $script:Said -ne ''
        Invoke-ModeClicked $pick
        Test-That ($failed -and "$(Get-ClassicWould $pick)/$(Get-NativeWould $pick)" -ceq 'off/off') "mode ${pick}: a file that cannot be written leaves all as it was, and another click does it"
    }

    # ---- 8. A mode that says "with", at Native's first start ----
    New-Player '2' 'native' "VICTORY_MENU_FRAMEGEN=2`r`nXIAOHU_REFL_RAYS_HIGH=3`r`n"
    Test-That ((Get-NativeWould '1') -ceq 'off') 'from Classic with both on, no mode clicked: Native begins without'
    Invoke-ModeClicked '1'
    Test-That ((Get-NativeWould '1') -like 'on*' -and (Get-NativeChosenForNative (Read-LauncherIni $root)) -ceq 'frame_generation') 'a mode "+ frame gen" clicked with Native selected is a wish for Native, for frame generation alone'
    $script:Readings.CardMB = 8188
    New-Player '2' 'native' "VICTORY_MENU_FRAMEGEN=2`r`n"
    Invoke-ModeClicked '3'
    Test-That ((Get-NativeChosenForNative (Read-LauncherIni $root)) -ceq '') 'on a card of 8 GB, where the page says that no mode has it, it is none'
    $script:Readings.CardMB = 12010
    New-Player '2' 'classic' "VICTORY_MENU_FRAMEGEN=2`r`n"
    Invoke-ModeClicked '1'
    Test-That ((Get-NativeChosenForNative (Read-LauncherIni $root)) -ceq '') 'with Classic selected it is none'

    # ---- 8b. The presets by card: "Use recommended" where the preset begins without, and a card "+ frame gen" clicked by hand ----
    $startLine = ([Management.Automation.Language.Parser]::ParseFile((Join-Path $scripts 'launcher-gui.ps1'), [ref]$tokens, [ref]$errors)).Find({ param($x) $x -is [Management.Automation.Language.CommandAst] -and $x.GetCommandName() -eq 'Get-NativePlayLine' -and $x.Extent.Text -like '*$natPlan.NoFg*' }, $true).Extent.Text
    $starts = {
        $lIniNat = Read-LauncherIni $root; $natPlan = $script:StartVisualPlan; $natPro = $null; $natSize = ''; $natScale = ''; $natSharp = ''
        $r = @{ CardMB = [int64]12282; RamMB = [int64]32768; Card = ''; Model = '' }; $script:Nat = @{ Radeon = $false }; $script:RenderScale = 'medium'
        $useStartVis = $script:Fresh -or "$($lIniNat['start_vis'])" -in '1', 'offer'
        $useStartVis = $useStartVis -and $script:Mode -eq $natPlan.Mode
        $line = . ([scriptblock]::Create($startLine))
        "$(@($line -split ';' | Where-Object { $_ -like 'frame_generation=*' })[0].Substring(17)) $(Get-NativeChosenForNative $lIniNat)".Trim()
    }
    function Save-StartVisMark([string]$Value = '1') { $h = Read-LauncherIni $root; if ($Value) { $h['start_vis'] = $Value } else { $h.Remove('start_vis') }; Write-LauncherIni $root $h }
    $script:Fresh = $false; $script:Recommended = '1'
    foreach ($hz in 60, 144) {
        $script:StartVisualPlan = Get-NativeCardPreset 32768 'NVIDIA GeForce RTX 4070' 12282 2560 1440 $false $hz
        $want = if ($hz -eq 60) { 'off' } else { '2x frame_generation' }
        New-Player '3' 'native' "VICTORY_MENU_FRAMEGEN=2`r`nXIAOHU_HDR=1`r`n"; $script:StartVisualPlan = Get-NativeCardPreset 32768 'NVIDIA GeForce RTX 4070' 12282 2560 1440 $false $hz
        Invoke-UseRecommended; $one = & $starts
        Invoke-ModeClicked '9'; Invoke-ModeClicked '3'; Invoke-UseRecommended; $two = & $starts
        Test-That ($one -ceq $want -and $two -ceq $want) "Use recommended on an RTX 4070 at $hz Hz, with frame generation in Classic: $one, and after other modes $two"
    }
    New-Player '3' 'native'; $script:StartVisualPlan = Get-NativeCardPreset 32768 'NVIDIA GeForce RTX 4070' 12282 2560 1440 $false 60; $script:Fresh = $true
    Invoke-ModeClicked '1'; $byHand = & $starts; Invoke-ModeClicked '2'; $none = & $starts; Invoke-ModeClicked '1'; $again = & $starts; Invoke-UseRecommended; $rec = & $starts
    Test-That ($byHand -like '2x*' -and $none -ceq 'off' -and $again -like '2x*' -and $rec -ceq 'off') "a new player at 60 Hz who clicks a card `"+ frame gen`" has it: $byHand, $none, $again, then Use recommended: $rec"
    New-Player '3' 'native' '' '' $null @{ native_chose_fg = '1' }; $script:StartVisualPlan = Get-NativeCardPreset 32768 'NVIDIA GeForce RTX 4070' 12282 2560 1440 $false 60
    Invoke-UseRecommended
    Test-That ((Get-Mark 'native_chose_fg') -ceq '1') 'a wish for Native that was made in Settings stays'
    $script:StartVisualPlan = $null

    # ---- 9. The words ----
    $say = @{}
    foreach ($f in Get-ChildItem -LiteralPath (Join-Path $tree 'locales') -Filter '*.json') {
        $j = [IO.File]::ReadAllText($f.FullName, $utf8) | ConvertFrom-Json
        foreach ($k in 'fg_off', 'fg_off_next') { $v = "$($j.messages."launcher.mode.$k")"; $say["$($f.BaseName) $k"] = $v; Test-That ($v.Contains('{0}') -and $v.Contains($(if ($k -eq 'fg_off') { 'F1' } elseif ($f.BaseName -eq 'cs') { 'Hr' + [char]0xE1 + 't' } else { 'PLAY' })) -and -not $v.Contains([string][char]0xFFFD)) "$($f.BaseName): $k" }
        if ($f.BaseName -eq 'en') { Test-That ($v -ceq $ModeConflictEnglish.fg_off_next -and "$($j.messages.'launcher.mode.fg_off')" -ceq $ModeConflictEnglish.fg_off) 'the English texts are those of the script' }
    }
    Test-That ($say.Count -eq 24 -and @($say.Values | Select-Object -Unique).Count -eq 24) "12 languages, each with its own words ($($say.Count))"
} finally {
    & $clear
    foreach ($k in $kept.Keys) { Set-Item "Env:$k" $kept[$k] }
    $env:LOCALAPPDATA = $keptLocal
    Remove-Variable -Name NoFgOut -Scope Global -ErrorAction SilentlyContinue
    if ([IO.Directory]::Exists($root)) { Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue }
}
if ($script:fails) { Write-Host "$($script:fails) of $($script:count) FAILED"; exit 1 }
Write-Host "modes without frame generation: all $($script:count) ok"
exit 0
