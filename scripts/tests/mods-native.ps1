# The launcher's page Mods while Native is chosen: it shows and changes Native's own mods, never while a game of either engine runs, and Classic's
# folder, switch and part of the page stay Classic's.
#   pwsh -NoProfile -File scripts\tests\mods-native.ps1 [-Work <folder>] [-All]      (powershell 5.1 too)
# The page is built out of the launcher's own XAML and its own functions, all of them and in their order, so that of two with one name the later one
# counts here as it does there. Its buttons are clicked. No window is made, no game and no program is started: what is made up is what Windows says of
# running programs, never what our own functions make of it. All files are made up, in a folder of the test's own.
param([string]$Work = '', [switch]$All)
$ErrorActionPreference = 'Stop'
# Before anything of the launcher is read: no program and no web page can be opened from here, whatever the launcher does wrong. It is noted.
$script:started = @()
function Start-Process { param([string]$FilePath, $ArgumentList) $script:started += $FilePath }
if ((Get-Command Start-Process).CommandType -ne 'Function') { Write-Host 'FAIL the stand-in for Start-Process is not in place'; exit 1 }
$scripts = Split-Path $PSScriptRoot -Parent
$tree = Split-Path $scripts -Parent
if (-not $Work) { $Work = [IO.Path]::GetTempPath() }
$root = Join-Path $Work ("mods-native-{0}-{1}" -f $PID, ([guid]::NewGuid().ToString('N').Substring(0, 6)))
$script:fails = 0; $script:count = 0
function Test-That($Ok, [string]$What) {
    $script:count++
    if (-not $Ok) { $script:fails++ }
    if ($All -or -not $Ok) { Write-Host "$(if ($Ok) { 'ok  ' } else { 'FAIL' }) $What" }
}
$utf8 = New-Object Text.UTF8Encoding($false)
function Put([string]$Path, $What = 'x') {
    [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($Path))
    if ($What -is [byte[]]) { [IO.File]::WriteAllBytes($Path, $What) } else { [IO.File]::WriteAllText($Path, [string]$What, $utf8) }
}
# Every folder and file below $Dir with its bytes, as one text.
function Get-TreeText([string]$Dir) {
    if (-not [IO.Directory]::Exists($Dir)) { return '' }
    return (@([IO.Directory]::GetFileSystemEntries($Dir, '*', [IO.SearchOption]::AllDirectories) | Sort-Object | ForEach-Object { "$_|$(if ([IO.File]::Exists($_)) { [Convert]::ToBase64String([IO.File]::ReadAllBytes($_)) })" }) -join "`n")
}
# A library for 64-bit Windows that offers $Names and has $Words in it. It has no code at all.
function New-TestLibrary([string[]]$Names = @(), [string]$Words = '', [switch]$Wide, [int]$Machine = 0x8664) {
    $b = New-Object byte[] 4096
    $put = { param([int]$At, [byte[]]$What) [Array]::Copy($What, 0, $b, $At, $What.Length) }
    $w16 = { param([int]$At, [int]$V) & $put $At ([BitConverter]::GetBytes([uint16]$V)) }; $w32 = { param([int]$At, [int]$V) & $put $At ([BitConverter]::GetBytes([uint32]$V)) }
    & $w16 0 0x5A4D; & $w32 0x3C 0x40; & $w32 0x40 0x4550; & $w16 0x44 $Machine; & $w16 0x46 1; & $w16 0x54 240; & $w16 0x56 0x2022; & $w16 0x58 0x20B
    # (One section: 0x1000 in memory is 0x200 in the file.)
    $s = 0x58 + 240; & $w32 ($s + 8) 0xE00; & $w32 ($s + 12) 0x1000; & $w32 ($s + 16) 0xE00; & $w32 ($s + 20) 0x200
    if ($Names.Count) {
        & $w32 (0x58 + 112) 0x1000; & $w32 (0x200 + 24) $Names.Count; & $w32 (0x200 + 32) 0x1040
        $at = 0x300
        for ($i = 0; $i -lt $Names.Count; $i++) { & $w32 (0x240 + 4 * $i) (0x1000 + $at - 0x200); $n = [Text.Encoding]::ASCII.GetBytes($Names[$i]); & $put $at $n; $at += $n.Length + 1 }
    }
    if ($Words) { & $put 0x800 $(if ($Wide) { [Text.Encoding]::Unicode.GetBytes($Words) } else { [Text.Encoding]::ASCII.GetBytes($Words) }) }
    return , $b
}
function Click($Button, $Checked = $null) {
    if ($null -ne $Checked) { $Button.IsChecked = [bool]$Checked }
    $Button.RaiseEvent((New-Object Windows.RoutedEventArgs ([Windows.Controls.Primitives.ButtonBase]::ClickEvent)))
}
$kept = @{}; Get-ChildItem Env:XIAOHU_*, Env:VICTORY_*, Env:GTA6_* -ErrorAction SilentlyContinue | ForEach-Object { $kept[$_.Name] = $_.Value; Remove-Item "Env:$($_.Name)" }
$keptLocal = $env:LOCALAPPDATA
$held = $null
try {
    Add-Type -AssemblyName PresentationFramework, WindowsBase, PresentationCore
    $env:LOCALAPPDATA = Join-Path $root 'local'
    $app = Join-Path $root 'app'
    [void][IO.Directory]::CreateDirectory((Join-Path $env:LOCALAPPDATA 'victory')); [void][IO.Directory]::CreateDirectory($app)

    # ---- The launcher's own functions, as it loads them ----
    $trees = [ordered]@{}
    foreach ($f in 'launch-checks.ps1', 'camera-suite.ps1', 'launcher-wish.ps1', 'graphics-memory.ps1', 'launcher-trophies.ps1', 'launcher-language.ps1', 'launcher-native.ps1', 'textures-ahead.ps1', 'launcher-gui.ps1') {
        $errors = $null
        $trees[$f] = [Management.Automation.Language.Parser]::ParseFile((Join-Path $scripts $f), [ref]$null, [ref]$errors)
        Test-That (-not $errors.Count) "$f parses"
    }
    foreach ($f in 'launcher-native.ps1', 'launcher-gui.ps1', 'tests\mods-native.ps1') { Test-That ([IO.File]::ReadAllText((Join-Path $scripts $f)) -notmatch '[^\x00-\x7F]') "$f is ASCII only" }
    foreach ($f in @($trees.Keys | Where-Object { $_ -ne 'launcher-gui.ps1' })) { . (Join-Path $scripts $f) }
    $gui = $trees['launcher-gui.ps1'].EndBlock.Statements
    foreach ($s in $gui) { if ($s -is [Management.Automation.Language.FunctionDefinitionAst]) { . ([scriptblock]::Create($s.Extent.Text)) } }
    # (The refused patch had a second Test-NativeGameRunning; the one further down won and always said no.)
    $twice = @($trees.Values | ForEach-Object { $_.EndBlock.Statements } | Where-Object { $_ -is [Management.Automation.Language.FunctionDefinitionAst] } | Group-Object Name | Where-Object { $_.Count -gt 1 } | ForEach-Object { $_.Name })
    Test-That (-not @($twice | Where-Object { $_ -match 'Mod|Game|Native|Running|Playing' }).Count) "no function about mods or running games is there twice ($($twice -join ', '))"

    $Snapshot = ''; $SnapshotModsRoot = ''; $SnapshotLog = ''; $SnapshotLang = ''; $SelfTest = $true; $window = $null
    $script:ReadOnlyMode = $false; $script:SettingsFileOverride = ''; $script:NativeScriptReady = $true; $script:EngineBusy = $false
    $script:XiaohuVersion = '9.8.7'; $script:XiaohuBrand = 'Xiaohu v9.8.7'; $script:LauncherTitle = 'Xiaohu v9.8.7 Launcher'
    $values = '$SettingsName', '$ModeIds', '$IniName', '$BrushConv', '$Brush', '$script:ModsSyncing', '$script:SuiteNews', '$script:SuiteAsked', '$script:SuiteCheckBusy', '$script:ModsPageOfNative', '$script:ModsLook', '$script:NativeModsSeen', '$script:NativeModsOffer', '$script:NativeModsAnswered', '$script:NativeModsAsked', '$NativeModsOfferKey', '$script:WebAddressesNoted', '$ChoiceRows'
    # (The window's text: the texts of its rows and cards do not count here.)
    $parts = '$Modes', '$SysRows', '$Presets', '$presetXaml', '$ResetEnglish', '$Xaml'
    foreach ($s in $gui) { if ($s -is [Management.Automation.Language.AssignmentStatementAst] -and $s.Left.Extent.Text -in ($values + $parts)) { . ([scriptblock]::Create($s.Extent.Text)) } }
    $repo = $app; $script:repo = $app; $script:SettingsDir = $app
    $script:EngineAsked = ''; $script:EngineAnswer = $true

    # The page itself, with the window's own styles, and no window.
    $styles = [regex]::Match($Xaml, '(?s)<Border\.Resources>(.*?)</Border\.Resources>').Groups[1].Value
    $page = [regex]::Match($Xaml, '(?s)<ScrollViewer x:Name="PageMods".*?</ScrollViewer>').Value
    $piece = [Windows.Markup.XamlReader]::Parse("<Border xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' xmlns:x='http://schemas.microsoft.com/winfx/2006/xaml' x:Name='RootBorder'><Border.Resources>$styles</Border.Resources>$page</Border>")
    $ui = @{ RootBorder = $piece; StatusText = (New-Object Windows.Controls.TextBlock); AmdnrModsOn = (New-Object Windows.Controls.Button) }
    foreach ($m in [regex]::Matches($page, 'x:Name="([A-Za-z0-9_]+)"')) { $ui[$m.Groups[1].Value] = $piece.FindName($m.Groups[1].Value) }
    $wired = @($gui | Where-Object { $_.Extent.Text -match '^(?:\$ui\.(?:Mods\w+|CameraSuiteToggle|AmdnrModsOn)\.Add_|foreach \(\$b in ''ModsShowNative'')' })
    foreach ($s in $wired) { . ([scriptblock]::Create($s.Extent.Text)) }
    Test-That ($wired.Count -ge 15) "the page's buttons are wired ($($wired.Count))"

    # What Windows says of running programs. All that asks it is the launcher's own.
    $script:runs = @()
    function Get-Process { param([string[]]$Name, [int]$Id, $ErrorAction) return @($script:runs | Where-Object { $p = $_; @($Name | Where-Object { $p.Name -like $_ }).Count }) }
    function Get-CimInstance { param($ClassName, $Filter, $OperationTimeoutSec, $ErrorAction) return @($script:runs | Where-Object { $_.Name -in 'victory', 'xiaohu' }) }
    function New-Running([string]$Name, [string]$Path, [string]$Line, [int]$Handle = 77) { return [pscustomobject]@{ Name = $Name; Id = 4242; ProcessId = 4242; Path = $Path; ExecutablePath = $Path; CommandLine = $Line; MainWindowHandle = [IntPtr]$Handle; TotalProcessorTime = [timespan]::FromSeconds(9); StartTime = (Get-Date).AddMinutes(-5) } }

    $set = Join-Path $app 'victory-settings.txt'
    $native = Join-Path $app 'target\native\native'
    $nMods = "$native\mods"; $cMods = "$app\mods"
    Put "$app\target\native\xiaohu-native.exe"; Put "$native\nxiaohu.exe"; Put "$app\target\release\victory.exe"
    $place = Get-NativePlace @{} $app
    $menu = Join-Path $place.Title 'menu_style.ini'
    Test-That (-not $place.Trouble -and $place.Title.StartsWith($root, [StringComparison]::OrdinalIgnoreCase)) "all folders are the test's own ($($place.Title); $($place.Trouble))"
    $fresh = {
        param([string]$Lines = "XIAOHU_ENGINE=native`r`nXIAOHU_LANGUAGE=en`r`n", [string]$Rows = '', [switch]$HideClassic)
        $script:runs = @(); $script:Engine = 'native'; $script:ModsLook = 'native'; $script:EngineAsked = ''; $script:EngineAnswer = $true
        $script:NativeModsAsked = $false; $script:NativeModsAnswered = $false; $script:NativeModsOffer = $null; $script:NativeModsSeen = @{}
        $script:ShowClassic = -not $HideClassic
        foreach ($d in $nMods, $cMods, "$native\VISE", $place.Data) { if ([IO.Directory]::Exists($d)) { [IO.Directory]::Delete($d, $true) } }
        foreach ($f in $set, "$app\launcher.ini") { if ([IO.File]::Exists($f)) { [IO.File]::Delete($f) } }
        Put $set $Lines
        if (-not $HideClassic) { Put "$app\launcher.ini" "show_classic=on`r`n" }
        if ($Rows) { Put $menu $Rows }
        $ui.PageMods.Visibility = 'Visible'
    }
    $lineOf = { param([string]$Name) $m = Read-VictorySettingsMap $set; if ($m.Contains($Name)) { [string]$m[$Name] } else { '(none)' } }
    $rowsNow = { if ([IO.File]::Exists($menu)) { [IO.File]::ReadAllText($menu) } else { '' } }
    $begin = { param([string]$What) (& $begun $What).EnvironmentVariables['XIAOHU_NATIVE_NO_MODS'] }
    $begun = { param([string]$What) New-NativeStart "$native\nxiaohu.exe" 'run' $place '' @{} $app (Read-VictorySettingsMap $set) }
    $plainDll = New-TestLibrary @('Init')
    $names = { @($ui.ModsNatList.Children | ForEach-Object { $_.Children[0].Children[0].Text }) -join ' ' }

    # ---- Classic hidden (default for Native players): no Classic tabs, buttons or mentions ----
    & $fresh -HideClassic
    Put "$cMods\classic.dll" $plainDll
    Update-ModsUi
    Test-That ($ui.ModsNativePanel.Visibility -eq 'Visible' -and $ui.ModsWhichBar.Visibility -eq 'Collapsed' -and $ui.ModsNatFromBtn.Visibility -eq 'Collapsed' -and $ui.ModsNatOffer.Visibility -eq 'Collapsed' -and $ui.ModsNatAbout.Text -ceq $NativeModsEnglish.about_only -and $ui.ModsNatEmpty.Text -ceq $NativeModsEnglish.empty_only -and $ui.ModsNatState.Text -ceq $NativeModsEnglish.off_only -and $ui.ModsNatAbout.Text -notlike '*Classic*' -and $ui.ModsNatEmpty.Text -notlike '*Classic*' -and $ui.ModsNatState.Text -notlike '*Classic*') "with show_classic off, the Mods page hides Classic UI and names no Classic ($($ui.ModsWhichBar.Visibility)/$($ui.ModsNatFromBtn.Visibility)/$($ui.ModsNatState.Text))"

    # ---- Whose page it is ----
    & $fresh
    Put "$cMods\classic.dll" $plainDll; Put "$nMods\mine.asi" $plainDll; Put "$nMods\sleeps.dll.off" $plainDll; Put "$nMods\deep\not.dll" $plainDll; Put "$nMods\readme.txt"; Put "$nMods\textures\a.dgtex"; Put "$nMods\.packs\b.dgtex"
    Update-ModsUi
    Test-That ($ui.ModsNativePanel.Visibility -eq 'Visible' -and $ui.ModsClassicPanel.Visibility -eq 'Collapsed' -and $ui.ModsWhichBar.Visibility -eq 'Visible' -and $ui.ModsNatPath.Text -ieq $nMods) "with Native the page shows Native's folder ($($ui.ModsNatPath.Text))"
    Test-That ((& $names) -ceq 'mine.asi sleeps.dll' -and $ui.ModsNatCount.Text -ceq '2 mods (1 on, 1 off)' -and $ui.ModsNatTextures.Text -like '*1 files*') "and what lies in it, as Native's loader sees it ($(& $names); $($ui.ModsNatCount.Text); $($ui.ModsNatTextures.Text))"
    Test-That (-not $ui.ModsNatToggle.IsChecked -and $ui.ModsNatState.Text -ceq $NativeModsEnglish.off_new) "the switch says off while Native would load nothing: the promise broken in 4.2.1 ($($ui.ModsNatState.Text))"
    Click $ui.ModsShowClassic
    Test-That ($ui.ModsClassicPanel.Visibility -eq 'Visible' -and $ui.ModsNativePanel.Visibility -eq 'Collapsed' -and $ui.ModsPathText.Text -ieq $cMods -and $ui.ModsWhichText.Text -ceq $NativeModsEnglish.classic_view) "Classic's part is one click away and says whose it is"
    Click $ui.ModsShowNative
    $script:Engine = 'classic'; $was = $ui.ModsMasterSub.Text; Update-ModsUi
    Test-That ($ui.ModsClassicPanel.Visibility -eq 'Visible' -and $ui.ModsNativePanel.Visibility -eq 'Collapsed' -and $ui.ModsWhichBar.Visibility -eq 'Collapsed' -and $ui.ModsPathText.Text -ieq $cMods -and $ui.ModsCountText.Text -ceq '1 mod (1 on)' -and $ui.ModsLoadToggle.IsChecked) 'with Classic there is only what always was'
    $script:Engine = 'native'; $script:ModsPageOfNative = $false; Update-ModsUi
    Test-That ($ui.ModsWhichBar.Visibility -eq 'Collapsed' -and $ui.ModsClassicPanel.Visibility -eq 'Visible') 'one line gives the old page back'
    $script:ModsPageOfNative = $true

    # ---- Fault 1: nothing is written while a game runs ----
    # Each click on the page that changes anything, with everything there that it could change.
    $clicks = [ordered]@{
        'Load mods on'         = { Click $ui.ModsNatToggle $true }
        'Load mods off'        = { Click $ui.ModsNatToggle $false }
        'the folder on too'    = { Click $ui.ModsNatPlainBtn }
        'a mod off'            = { Switch-NativeMod (@(Get-NativeMods (Get-NativeModsNow).State) | Where-Object { $_.Id -eq 'mine.asi' }) }
        'a mod on'             = { Switch-NativeMod (@(Get-NativeMods (Get-NativeModsNow).State) | Where-Object { $_.Id -eq 'sleeps.dll' }) }
        'a mod removed'        = { Move-NativeModAway (@(Get-NativeMods (Get-NativeModsNow).State) | Where-Object { $_.Id -eq 'mine.asi' }) }
        'a mod added'          = { Add-NativeMods @("$root\new\added.dll") }
        "Classic's mods taken" = { Click $ui.ModsNatFromBtn; if (-not $script:NativeModsOffer) { throw 'nothing was offered' }; Click $ui.ModsNatOfferYes }
    }
    Put "$root\new\added.dll" $plainDll
    $games = [ordered]@{
        'nobody plays'                          = { }
        'Native plays'                          = { $script:runs = @(New-Running 'nxiaohu' "$native\nxiaohu.exe" 'nxiaohu.exe run') }
        'Classic plays'                         = { $script:runs = @(New-Running 'victory' "$app\target\release\victory.exe" "`"$app\target\release\victory.exe`" run `"D:\My Game\game_scarlett_master.exe`" --execute") }
        'Native begins and has no window yet'   = { [void][IO.Directory]::CreateDirectory($place.Title); $script:held = New-Object IO.FileStream((Join-Path $place.Title 'playing'), [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None) }
    }
    foreach ($game in $games.Keys) {
        $wrote = @(); $silent = @()
        foreach ($what in $clicks.Keys) {
            & $fresh "XIAOHU_ENGINE=native`r`nXIAOHU_LANGUAGE=en`r`n$(if ($what -eq 'Load mods on') { "XIAOHU_NATIVE_NO_MODS=1`r`n" })" "language = de`nvise = 1`n"
            Put "$cMods\classic.dll" $plainDll; Put "$nMods\mine.asi" $plainDll; Put "$nMods\sleeps.dll.off" $plainDll
            Update-ModsUi
            & $games[$game]
            # (The file "playing" cannot be read while it is held, which is what it is for.)
            $look = { (@($set, $menu | ForEach-Object { "$(if ([IO.File]::Exists($_)) { [IO.File]::ReadAllText($_) })" }) + (Get-TreeText $native) + (Get-TreeText $cMods)) -join "`n" }
            $before = & $look
            Set-NativeModsSaid ''
            & $clicks[$what]
            if ((& $look) -cne $before) { $wrote += $what }
            if ($ui.ModsNatSaid.Text -cne $NativeModsEnglish.running) { $silent += $what }
            if ($script:held) { $script:held.Dispose(); $script:held = $null }
        }
        if ($game -eq 'nobody plays') { Test-That ($wrote.Count -eq $clicks.Count) "${game}: every click does its work ($($wrote -join ', '))" }
        else { Test-That (-not $wrote.Count -and -not $silent.Count) "${game}: nothing is written, and the page says so (written: $($wrote -join ', '); not said: $($silent -join ', '))" }
    }
    # A question may stand for an hour, and a game begin behind it.
    & $fresh; Put "$nMods\mine.asi" $plainDll
    $askWas = ${function:Confirm-NativeMods}
    function Confirm-NativeMods([string]$Text) { & $games['Native plays']; return $true }
    Click $ui.ModsNatToggle $true
    Test-That (-not (& $rowsNow) -and $ui.ModsNatSaid.Text -ceq $NativeModsEnglish.running -and -not $ui.ModsNatToggle.IsChecked) 'a game that begins behind the question stops it too'
    ${function:Confirm-NativeMods} = $askWas
    # Whoever adds a way to write has to go through the one door, or this fails.
    $doors = @($gui | Where-Object { $_ -is [Management.Automation.Language.FunctionDefinitionAst] -and $_.Name -ne 'Invoke-NativeModsChange' } | ForEach-Object {
            foreach ($c in $_.FindAll({ param($x) $x -is [Management.Automation.Language.CommandAst] -and $x.GetCommandName() -in 'Set-NativeModOn', 'Remove-NativeMod', 'Add-NativeMod', 'Set-NativeModsRow' }, $true)) {
                for ($p = $c.Parent; $p -and -not ($p -is [Management.Automation.Language.CommandAst] -and $p.GetCommandName() -eq 'Invoke-NativeModsChange'); $p = $p.Parent) { }
                if (-not $p) { "$($_.Name): $($c.GetCommandName())" }
            }
        })
    Test-That (-not $doors.Count) "every change goes through the door that asks ($($doors -join ', '))"

    # ---- Fault 2: Classic's mods do not come back unasked ----
    & $fresh "XIAOHU_ENGINE=native`r`nXIAOHU_LANGUAGE=en`r`nXIAOHU_NO_MODS=1`r`n" "mods = 1`n"
    Update-ModsUi
    Test-That (-not $ui.ModsNatToggle.IsChecked -and $ui.ModsNatState.Text -ceq $NativeModsEnglish.off_both -and (& $begin) -eq '1') "Classic's Load mods off keeps Native's out too, and the page says whose switch it is"
    $script:EngineAnswer = $false; Click $ui.ModsNatToggle $true
    Test-That ($script:EngineAsked -like "*$($NativeModsEnglish.ask_both)*" -and (& $lineOf 'XIAOHU_NO_MODS') -eq '1' -and -not $ui.ModsNatToggle.IsChecked) "before that line goes the player is told what comes back with it, and a no leaves it ($($script:EngineAsked -replace '\s+', ' '))"
    $script:EngineAnswer = $true; Click $ui.ModsNatToggle $true
    Test-That ((& $lineOf 'XIAOHU_NO_MODS') -eq '(none)' -and $ui.ModsNatToggle.IsChecked -and "$(& $begin)" -eq '') 'a yes switches both on'
    foreach ($who in 'native', 'classic') {
        & $fresh "XIAOHU_ENGINE=$who`r`nXIAOHU_NO_MODS=1`r`n"
        $script:Engine = $who; Put "$cMods\classic.dll" $plainDll; Click $ui.CameraSuiteToggle $true
        $with = "$(& $lineOf 'XIAOHU_CAMERA_SUITE')/$(& $lineOf 'XIAOHU_NO_MODS')"
        & $fresh "XIAOHU_ENGINE=$who`r`nXIAOHU_NO_MODS=1`r`n"
        $script:Engine = $who; Put "$nMods\mine.dll" $plainDll; Click $ui.CameraSuiteToggle $true
        Test-That ($with -eq '1/1' -and (& $lineOf 'XIAOHU_NO_MODS') -ne '1') "the camera suite's switch looks at Classic's own mods with $who, and at no others ($with; without: $(& $lineOf 'XIAOHU_NO_MODS'))"
    }

    # (Native's own rows are on, and Classic's line alone keeps them out.)
    foreach ($rows in "mods = 1`n", "vise = 1`n") {
        & $fresh "XIAOHU_ENGINE=native`r`nXIAOHU_LANGUAGE=en`r`nXIAOHU_NO_MODS=1`r`n" $rows
        Click $ui.CameraSuiteToggle $true
        Test-That ((& $lineOf 'XIAOHU_NO_MODS') -eq '1' -and (& $begin) -eq '1') "the camera suite's switch does not bring back what Native has on ($($rows.Trim()))"
        Click $ui.AmdnrModsOn
        Test-That ("$(& $begin)" -eq '' -and $ui.StatusText.Text -like "*$($NativeModsEnglish.now_on)") "whoever clicks Classic's Load mods on hears that Native's come back with it ($($ui.StatusText.Text))"
    }
    & $fresh "XIAOHU_ENGINE=native`r`nXIAOHU_LANGUAGE=en`r`nXIAOHU_NO_MODS=1`r`n"; Click $ui.AmdnrModsOn
    Test-That ($ui.StatusText.Text -ceq 'Load mods switched on (XIAOHU_NO_MODS cleared in victory-settings.txt).') 'and where Native has none on, the words are the old ones'

    # ---- Fault 3: no other button switches Native's mods on ----
    & $fresh "XIAOHU_ENGINE=native`r`nXIAOHU_NO_MODS=1`r`nXIAOHU_NATIVE_NO_MODS=1`r`n" "language = de`n"
    $script:EngineAsked = ''; Click $ui.AmdnrModsOn
    Test-That ((& $lineOf 'XIAOHU_NO_MODS') -ne '1' -and (& $lineOf 'XIAOHU_NATIVE_NO_MODS') -eq '1' -and (& $rowsNow) -ceq "language = de`n" -and (& $begin) -eq '1') "the button of the row AMDNR switches Classic's Load mods, and Native's stays as it was"
    & $fresh "XIAOHU_ENGINE=native`r`n"; Click $ui.AmdnrModsOn
    Test-That (-not (& $rowsNow)) 'nor does it write into the menu of Native'

    # ---- Fault 4: off is off, VISE too ----
    foreach ($rows in "vise = 1`n", "mods = 1`n", "mods = 1`nvise = 1`n") {
        & $fresh "XIAOHU_ENGINE=native`r`nXIAOHU_LANGUAGE=en`r`n" "language = de`n$rows"
        Put "$native\VISE\vise_core.dll" $plainDll; Update-ModsUi; $on = $ui.ModsNatToggle.IsChecked
        Click $ui.ModsNatToggle $false
        $off = "$(& $lineOf 'XIAOHU_NATIVE_NO_MODS')/$(& $begin)/$($ui.ModsNatToggle.IsChecked)/$(& $lineOf 'XIAOHU_NO_MODS')"
        Click $ui.ModsNatToggle $true
        Test-That ($on -and $off -ceq '1/1/False/(none)' -and "$(& $begin)" -eq '' -and $ui.ModsNatToggle.IsChecked -and (& $rowsNow) -ceq "language = de`n$rows" -and -not $script:EngineAsked) "off keeps out all of it, Classic's line stays away, and on brings back what was ($($rows -replace '\s+', ' ')$off)"
    }
    $visesOwn = Join-Path $tree 'native\crates\xiaohu-native-pc\src\vise.rs'
    if ([IO.File]::Exists($visesOwn)) { Test-That ([IO.File]::ReadAllText($visesOwn) -match 'const NO_MODS: \[&str; \d\] = \["XIAOHU_NATIVE_NO_MODS"') 'the engine knows that line, for mods and for VISE' }
    & $fresh "XIAOHU_ENGINE=native`r`nXIAOHU_LANGUAGE=en`r`n" "vise = 1`n"; Update-ModsUi
    Test-That ($ui.ModsNatToggle.IsChecked -and $ui.ModsNatState.Text -ceq $NativeModsEnglish.on_vise -and $ui.ModsNatPlainBtn.Visibility -eq 'Visible' -and $ui.ModsNatVise.Text -like '*not in its folder*') "with VISE alone the page never says that all is off ($($ui.ModsNatState.Text) $($ui.ModsNatVise.Text))"
    Click $ui.ModsNatPlainBtn
    Test-That ((& $rowsNow) -ceq "vise = 1`nmods = 1`n" -and $ui.ModsNatState.Text -ceq $NativeModsEnglish.on_all) 'and the folder is switched on beside it'

    # ---- Fault 5: Classic is as it was ----
    & $fresh "# mine`r`nXIAOHU_ENGINE=classic`r`nXIAOHU_NATIVE_NO_MODS=1`r`n" "language = de`n"
    $script:Engine = 'classic'; Put "$cMods\classic.dll" $plainDll; Put "$nMods\mine.asi" $plainDll; Update-ModsUi
    $before = (Get-TreeText $native) + (Get-TreeText $place.Data)
    Test-That ($ui.ModsLoadToggle.IsChecked -and $ui.ModsNatOffer.Visibility -eq 'Collapsed') "Native's line does not touch Classic's switch, and Classic is asked nothing"
    Click $ui.ModsLoadToggle $false; $one = [IO.File]::ReadAllText($set)
    Click $ui.ModsLoadToggle $true; $two = [IO.File]::ReadAllText($set)
    Test-That ($one -ceq "# mine`r`nXIAOHU_ENGINE=classic`r`nXIAOHU_NATIVE_NO_MODS=1`r`nXIAOHU_NO_MODS=1`r`n" -and $two -ceq "# mine`r`nXIAOHU_ENGINE=classic`r`nXIAOHU_NATIVE_NO_MODS=1`r`nXIAOHU_NO_MODS=`r`n") "Classic's switch writes its own line, as before"
    Test-That ($before -ceq ((Get-TreeText $native) + (Get-TreeText $place.Data)) -and $ui.ModsMasterSub.Text -ceq $was -and $was -like '*XIAOHU_NO_MODS=1*') 'nothing of Native changes by it, and its words are the old ones'
    $drops = @($piece, $ui.PageMods, $ui.ModsClassicPanel, $ui.ModsNativePanel | Where-Object { $_.AllowDrop }).Count
    Test-That ($drops -eq 0 -and $page -notmatch 'AllowDrop' -and -not @($gui | Where-Object { $_.Extent.Text -match '^\$ui\.(?:PageMods|Mods\w+)\.Add_(?:Drop|DragOver|PreviewDrop)' }).Count) 'files dropped onto the page are installed nowhere'

    # ---- The first yes ----
    & $fresh; Put "$nMods\mine.asi" $plainDll; $script:EngineAnswer = $false; Update-ModsUi; Click $ui.ModsNatToggle $true
    Test-That ($script:EngineAsked -like "*$($NativeModsEnglish.ask_risk)*" -and -not (& $rowsNow)) 'nobody lets the first mod in without a yes to the risk, as in F1'
    $script:EngineAnswer = $true; Click $ui.ModsNatToggle $true
    Test-That ((& $rowsNow) -ceq "mods = 1`n" -and $ui.ModsNatToggle.IsChecked -and $ui.ModsNatState.Text -ceq $NativeModsEnglish.on_plain) "a yes writes the switch of F1 ($(& $rowsNow))"
    Test-That ((Test-NativeFirstStart $place)) 'and that is no sign that Native has been played: its first start stays one'
    $freshPlace = @{ Trouble = ''; Data = "$root\n\data-native"; Home = "$root\n"; ClassicData = "$root\n\data"; ClassicIni = "$root\n\data\x\settings.ini"; ClassicLines = ''; ClassicCache = ''; Title = "$root\n\data-native\$NativeTitle"; Cache = "$root\n\cache-native" }
    Put "$($freshPlace.Title)\menu_style.ini" "mods = 1`n"; Put "$root\n\set.txt" "XIAOHU_NATIVE_NO_MODS=1`r`n"
    $new = Test-FreshVisualStart @{} "$root\n\set.txt" $freshPlace @{} @{}
    Put "$($freshPlace.Title)\menu_style.ini" "mods = 1`nconsole = series-x`n"; $old = Test-FreshVisualStart @{} "$root\n\set.txt" $freshPlace @{} @{}
    Put "$($freshPlace.Title)\menu_style.ini" "mods = 1`n"; Put "$($freshPlace.Title)\saves\x"; $saves = Test-FreshVisualStart @{} "$root\n\set.txt" $freshPlace @{} @{}
    Test-That ($new -and -not $old -and -not $saves) "a new player who switched mods on is still a new player, and an old one none ($new/$old/$saves)"
    & $fresh "XIAOHU_ENGINE=native`r`nXIAOHU_LANGUAGE=en`r`nXIAOHU_NATIVE_MODS=0`r`n"; Update-ModsUi; Click $ui.ModsNatToggle $true
    Test-That (-not (& $rowsNow) -and $ui.ModsNatSaid.Text -like 'XIAOHU_NATIVE_MODS in victory-settings.txt*') 'where a line of the player decides, the page names it and writes nothing'
    & $fresh "XIAOHU_ENGINE=native`r`nXIAOHU_LANGUAGE=en`r`n" "mods = 1`n"; $env:XIAOHU_NO_MODS = '1'; Click $ui.ModsNatToggle $true; Remove-Item Env:XIAOHU_NO_MODS
    Test-That ($ui.ModsNatSaid.Text -like 'Still off: XIAOHU_NO_MODS*') "a switch from outside the file is named ($($ui.ModsNatSaid.Text))"

    # ---- What fits ----
    $kinds = [ordered]@{
        'plain.dll'       = @((New-TestLibrary @('Init')), 'plain/')
        'pluginvise.dll'  = @((New-TestLibrary @('other', 'vise_plugin_init')), 'plugin/')
        'corevise.dll'    = @((New-TestLibrary @('vise_core_bootstrap')), 'plain/why_vises')
        'vise_core.dll'   = @((New-TestLibrary), 'plain/why_vises')
        'hostapi.asi'     = @((New-TestLibrary @() 'xiaohu_get_mod_api'), 'plain/why_classic')
        'wideexe.asi'     = @((New-TestLibrary @() 'Victory.exe' -Wide), 'plain/why_classic')
        'both.asi'        = @((New-TestLibrary @() 'victory.exe nxiaohu.exe'), 'plain/')
        'x86.dll'         = @((New-TestLibrary @() '' -Machine 0x14C), 'plain/why_bad')
        'text.asi'        = @('no library', 'plain/why_bad')
        'OptiScaler.asi'  = @((New-TestLibrary), 'plain/why_frames')
        'MFGUnlocker.dll' = @((New-TestLibrary), 'plain/why_frames')
        'note.txt'        = @('x', 'plain/why_type')
    }
    $off = @(foreach ($k in $kinds.Keys) { Put "$root\kinds\$k" $kinds[$k][0]; $r = Get-NativeModKind "$root\kinds\$k"; if ("$($r.Kind)/$($r.Why)" -cne $kinds[$k][1]) { "$k is $($r.Kind)/$($r.Why)" } })
    Test-That (-not $off.Count) "what is made for Classic, for VISE and for neither is told apart ($($off -join '; '))"
    $real = @('version.dll', 'winmm.dll', 'dxgi.dll' | ForEach-Object { Get-NativeModKind "$env:SystemRoot\System32\$_" } | ForEach-Object { "$($_.Kind)/$($_.Why)" }) -join ' '
    Test-That ($real -ceq 'plain/ plain/ plain/' -and (Get-DllOffers ([IO.File]::ReadAllBytes("$env:SystemRoot\System32\version.dll"))).Names -ccontains 'GetFileVersionInfoW') "libraries of Windows itself are read right ($real)"

    # ---- The offer ----
    $stock = {
        Put "$cMods\good.asi" (New-TestLibrary @('Init')); Put "$cMods\good.ini" 'a=1'; Put "$cMods\good\data.bin"; Put "$cMods\good\run.cmd"
        Put "$cMods\host.dll" (New-TestLibrary @() 'xiaohu_get_mod_api'); Put "$cMods\plug.dll" (New-TestLibrary @('vise_plugin_init')); Put "$cMods\asleep.dll.off" $plainDll
        Put "$env:LOCALAPPDATA\victory\mods\far.dll" $plainDll
    }
    & $fresh; & $stock; $ui.PageMods.Visibility = 'Collapsed'; Update-ModsUi; $unseen = $ui.ModsNatOffer.Visibility
    $ui.PageMods.Visibility = 'Visible'; $before = Get-TreeText $root; Update-ModsUi; Update-ModsUi
    $asks = $ui.ModsNatOfferText.Text
    Test-That ($unseen -eq 'Collapsed' -and $ui.ModsNatOffer.Visibility -eq 'Visible' -and (Get-TreeText $root) -ceq $before) 'the question stands on the page alone, and looking at it copies nothing'
    Test-That ($asks -like '*can be copied: *good.asi*' -and $asks -like '*far.dll*' -and $asks -like '*host.dll: not made for Native*' -and $asks -like '*plug.dll: a plugin for VISE*' -and $asks -notlike '*asleep*') "it names what fits, and what is not made for Native ($($asks -replace '\s+', ' '))"
    $classic = (Get-TreeText $cMods) + (Get-TreeText "$env:LOCALAPPDATA\victory\mods"); $lines = [IO.File]::ReadAllText($set)
    Click $ui.ModsNatOfferYes
    $came = @([IO.Directory]::GetFiles($nMods, '*', [IO.SearchOption]::AllDirectories) | ForEach-Object { $_.Substring($nMods.Length + 1) } | Sort-Object) -join ' '
    Test-That ($came -ceq 'far.dll good.asi good.ini good\data.bin') "what fits is copied with what belongs to it, and nothing else ($came)"
    Test-That ($classic -ceq ((Get-TreeText $cMods) + (Get-TreeText "$env:LOCALAPPDATA\victory\mods")) -and $lines -ceq [IO.File]::ReadAllText($set) -and -not (& $rowsNow)) "Classic's folders and switch are untouched, and nothing is switched on by it"
    $script:NativeModsAnswered = $false; Update-ModsUi
    Test-That ($ui.ModsNatOffer.Visibility -eq 'Collapsed' -and "$((Read-LauncherIni $app)['native_mods_offer'])" -eq 'yes') 'it is asked once, also after the launcher was closed'
    Click $ui.ModsNatFromBtn
    Test-That ($ui.ModsNatOffer.Visibility -eq 'Visible' -and $ui.ModsNatOfferYes.Visibility -eq 'Collapsed' -and $ui.ModsNatOfferText.Text -like '*good.asi: Native has one*') 'the button asks again when the player wants it, and copies nothing twice'
    & $fresh; & $stock; Update-ModsUi; Click $ui.ModsNatOfferNo; $script:NativeModsAnswered = $false; Update-ModsUi
    Test-That (-not [IO.Directory]::Exists($nMods) -and $ui.ModsNatOffer.Visibility -eq 'Collapsed') 'a no copies nothing and counts as long'
    & $fresh; & $stock; Put "$nMods\good.ini" 'mine'; Put "$nMods\far.dll.off" 'mine'; Update-ModsUi; Click $ui.ModsNatOfferYes
    Test-That ([IO.File]::ReadAllText("$nMods\good.ini") -ceq 'mine' -and [IO.File]::ReadAllText("$nMods\far.dll.off") -ceq 'mine' -and -not [IO.File]::Exists("$nMods\far.dll") -and [IO.File]::Exists("$nMods\good.asi")) 'nothing of the player is written over'

    # A file another program holds, one it holds only when it comes to copying, a full drive, and what is left behind then.
    $hold = { New-Object IO.FileStream("$cMods\good.asi", [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::None) }
    & $fresh; & $stock; $script:held = & $hold; Update-ModsUi; $script:held.Dispose(); $script:held = $null
    Test-That ($ui.ModsNatOfferText.Text -notlike '*good.asi: not there*' -and $ui.ModsNatOfferText.Text -like '*That did not work: good.asi: *' -and $ui.ModsNatOfferText.Text -like '*can be copied: far.dll*') "a file in use is not called gone ($($ui.ModsNatOfferText.Text -replace '\s+', ' '))"
    & $fresh; & $stock; Update-ModsUi; $script:held = & $hold; Click $ui.ModsNatOfferYes; $script:held.Dispose(); $script:held = $null
    Test-That (-not [IO.File]::Exists("$nMods\good.asi") -and [IO.File]::Exists("$nMods\far.dll") -and [IO.File]::Exists("$cMods\good.asi") -and $ui.ModsNatSaid.Text -like '*good.asi*') "one that cannot be read stays behind alone and is named ($($ui.ModsNatSaid.Text -replace '\s+', ' '))"
    & $fresh; & $stock; Update-ModsUi; $copyWas = ${function:Copy-NativeModFile}
    function Copy-NativeModFile([string]$From, [string]$To) { if ($To -like '*data.bin') { throw (New-Object IO.IOException 'There is not enough space on the disk.') }; & $copyWas $From $To }
    Click $ui.ModsNatOfferYes; ${function:Copy-NativeModFile} = $copyWas
    Test-That (-not [IO.File]::Exists("$nMods\good.asi") -and [IO.File]::Exists("$cMods\good.asi") -and $ui.ModsNatSaid.Text -like '*not enough space*') "on a full drive no half mod is left that would be loaded, and the reason is said ($($ui.ModsNatSaid.Text -replace '\s+', ' '))"

    # ---- Managing ----
    & $fresh; Put "$native\VISE\vise_core.dll" $plainDll; Put "$native\VISE\plugins\vise-luau.asi" $plainDll; Put "$native\VISE\scripts\a.luau" 'print(1)'
    Add-NativeMods @("$root\kinds\pluginvise.dll", "$root\kinds\hostapi.asi", "$root\kinds\plain.dll")
    Test-That ([IO.File]::Exists("$native\VISE\plugins\pluginvise.asi") -and [IO.File]::Exists("$nMods\plain.dll") -and -not [IO.File]::Exists("$nMods\hostapi.asi") -and $ui.ModsNatSaid.Text -like '*hostapi.asi: not made for Native*') "a mod is put where it belongs, and one for Classic is named and stays out ($($ui.ModsNatSaid.Text -replace '\s+', ' '))"
    Put "$nMods\pack.dll" $plainDll; Put "$nMods\.packs\My Pack.pack" "v1`nname=My Pack`nstate=on`nneeds_vise=0`nskipped_batch=0`nfile=plain|pack.dll|plain`n"; Put "$nMods\plain.ini"
    Update-ModsUi
    Test-That ((& $names) -ceq 'My Pack plain.dll pluginvise.asi vise-luau.asi a.luau') "packs, mods, plugins and scripts are listed as F1 lists them ($(& $names))"
    $pack = [IO.File]::ReadAllText("$nMods\.packs\My Pack.pack"); Put "$nMods\.packs\My Pack.pack" $pack.Replace('state=on', 'state=off'); Update-ModsUi
    Test-That ((& $names) -like '*pack.dll*') "a player's own file that is called like one of a pack that is off is shown: Native would load it ($(& $names))"
    Put "$nMods\.packs\My Pack.pack" $pack; Update-ModsUi
    $of = { param([string]$Id) @(Get-NativeMods (Get-NativeModsNow).State | Where-Object { $_.Id -eq $Id })[0] }
    Switch-NativeMod (& $of 'My Pack'); Move-NativeModAway (& $of 'vise-luau.asi')
    Test-That ([IO.File]::Exists("$nMods\pack.dll") -and [IO.File]::Exists("$native\VISE\plugins\vise-luau.asi")) "a pack is left to F1, and a part of VISE's own is not removed"
    Switch-NativeMod (& $of 'plain.dll'); $a = [IO.File]::Exists("$nMods\plain.dll.off"); Switch-NativeMod (& $of 'plain.dll'); $b = [IO.File]::Exists("$nMods\plain.dll")
    Move-NativeModAway (& $of 'plain.dll'); $gone = @([IO.Directory]::GetFiles($nMods, 'plain.*', [IO.SearchOption]::AllDirectories) | ForEach-Object { $_.Substring($nMods.Length + 1) -replace '\d{4}-\d\d-\d\d', 'day' } | Sort-Object) -join ' '
    Test-That ($a -and $b -and $gone -ceq 'removed-day\plain.dll removed-day\plain.ini') "off, on and removed, as F1 does it ($a/$b/$gone)"
    $script:ReadOnlyMode = $true; $before = Get-TreeText $app
    Click $ui.ModsNatToggle $true; Add-NativeMods @("$root\kinds\plain.dll"); Switch-NativeMod (& $of 'pluginvise.asi'); Click $ui.ModsNatFromBtn
    Test-That ((Get-TreeText $app) -ceq $before) 'a window that only looks writes nothing'
    $script:ReadOnlyMode = $false

    # ---- "Mods that run in Native" ----
    # Read, and never tried: the way out begins with the question for a window on the screen, there is one, and the mod's button has no other.
    $defOf = { param([string]$Name) @($gui | Where-Object { $_ -is [Management.Automation.Language.FunctionDefinitionAst] -and $_.Name -eq $Name })[0] }
    $starts = { param($Ast) @($Ast.FindAll({ param($x) ($x -is [Management.Automation.Language.CommandAst] -and $x.GetCommandName() -match '(?:^|\\)(?:Start-Process|saps|start|Invoke-Item|ii|Invoke-Expression|iex)$') -or $x.Extent.Text -match '^\[(?:System\.)?Diagnostics\.Process\]::Start$' }, $true)).Count }
    $way = & $defOf 'Open-WebAddress'; $first = $way.Body.EndBlock.Statements[0]
    Test-That ($first -is [Management.Automation.Language.IfStatementAst] -and $first.Clauses[0].Item1.Extent.Text -ceq '$SelfTest -or $Snapshot -or $CloseAfter -or -not $window -or -not $window.IsVisible' -and $first.Clauses[0].Item2.Statements[-1] -is [Management.Automation.Language.ReturnStatementAst] -and (& $starts $first) -eq 0 -and (& $starts $way) -eq 1) 'an address is opened only out of a window on the screen: never in a test or a self-test'
    $other = @('Open-NativeKnownMod', 'Show-NativeKnownMods', 'Update-NativeModsUi', 'Update-ModsUi', 'Show-ModsOfEngine' | Where-Object { (& $starts (& $defOf $_)) -ne 0 })
    Test-That (-not $other.Count) "and the page has no other way out ($($other -join ', '))"
    Test-That (-not $script:WebAddressesNoted.Count) 'in all that was done with the page so far no address was asked for'
    $theirs = 'https://libertycity.net/files/gta-6/252065-kziox-real-3-0.html'
    & $fresh; $before = Get-TreeText $app; Update-ModsUi; Update-ModsUi
    $known = $ui.ModsNatKnown.Children[0]; $says = @($known.Children | Where-Object { $_ -is [Windows.Controls.TextBlock] } | ForEach-Object { $_.Text }) -join ' '; $go = @($known.Children | Where-Object { $_ -is [Windows.Controls.Button] })[0]
    Test-That ($ui.ModsNatKnown.Children.Count -eq 1 -and $ui.ModsNatKnownBox.Visibility -eq 'Visible' -and $ui.ModsNatKnownTitle.Text -ceq 'Mods that run in Native' -and $says -like 'KZIOX REAL by Kziox *VISE 1.2.2*HDR off*Keep frame generation off*Tried by us: version 3.3 with Xiaohu 4.2.1 on an RTX 4070, one short run.') "the one mod is there with what it needs and what we have seen of it ($says)"
    Test-That ($ui.ModsNatKnownRules.Text -like '*made by other people*do not check every version*Copy your saves first*downloads and installs nothing*F1 > Mods > Add mod*' -and $go.ToolTip -ceq $theirs) 'the rules stand beside it, and the address before the click'
    Test-That (-not $script:WebAddressesNoted.Count) 'nothing is opened by itself'
    Click $go
    Test-That (($script:WebAddressesNoted -join '|') -ceq $theirs -and (Get-TreeText $app) -ceq $before) "a click opens that one address and writes nothing ($($script:WebAddressesNoted -join '|'))"
    foreach ($n in 1..5) { Click $go }
    Test-That ($script:WebAddressesNoted.Count -eq 1) "Enter held down or a double click opens it once ($($script:WebAddressesNoted.Count))"
    $script:NativeKnownAt = [DateTime]::UtcNow.AddSeconds(-3); Click $go
    Test-That ($script:WebAddressesNoted.Count -eq 2) 'and a click later on opens it again'
    $script:NativeKnownAt = $null
    $ui.ModsNatPath.Text = ''
    & { function Show-NativeKnownMods { throw 'made up' }; Update-NativeModsUi }
    Test-That ($ui.ModsNatPath.Text -and $ui.ModsNatKnownBox.Visibility -eq 'Collapsed') 'a fault in this part takes nothing from the rest of the page'
    Update-ModsUi
    Click $ui.ModsShowClassic; $a = $ui.ModsNativePanel.Visibility; $script:WebAddressesNoted = @(); $script:Engine = 'classic'; Update-ModsUi; Click $go
    $up = $ui.ModsNatKnownBox; while ($up -and $up -ne $ui.ModsNativePanel) { $up = $up.Parent }
    Test-That ($up -and $a -eq 'Collapsed' -and $ui.ModsNativePanel.Visibility -eq 'Collapsed' -and -not $script:WebAddressesNoted.Count) "it is not there on Classic's part of the page, nor with Classic, and its button does nothing then"
    # Our addresses are whole and fixed, on that one host, and stand in one place; whatever else is asked for opens nothing.
    $script:Engine = 'native'
    $pages = @($NativeKnownMods | ForEach-Object { [string]$_.Page })
    Test-That (-not @($pages | Where-Object { $_ -cnotmatch '^https://libertycity\.net/files/[a-z0-9/-]+\.html$' }).Count -and ($NativeKnownHosts -join ',') -ceq 'libertycity.net' -and $pages[0] -ceq $theirs) "every address is https on libertycity.net ($($pages -join ' '))"
    $wasMods = $NativeKnownMods
    foreach ($page in 'http://libertycity.net/files/a.html', 'https://libertycity.net.example.org/a.html', 'https://example.org/libertycity.net', 'https://libertycity.net@example.org/a', 'https://www.libertycity.net/a', 'https://libertycity.net:8443/a', 'file:///C:/Windows/notepad.exe', 'C:\Windows\notepad.exe', '') { $NativeKnownMods = @(@{ Id = 'x'; Name = 'X'; By = 'Y'; Tried = '1'; With = '1'; Card = 'Z'; About = 'known_title'; Needs = 'known_title'; Page = $page }); Open-NativeKnownMod 'x'; Show-NativeKnownMods; if ($ui.ModsNatKnown.Children.Count -or $ui.ModsNatKnownBox.Visibility -ne 'Collapsed') { $script:WebAddressesNoted += "shown: $page" } }
    $NativeKnownMods = $wasMods
    foreach ($id in $theirs, 'https://example.org', '', 'KZIOX REAL') { Open-NativeKnownMod $id }
    Test-That (-not $script:WebAddressesNoted.Count) "no other host, no other kind of address and no address from outside is opened ($($script:WebAddressesNoted -join '|'))"
    $where = @(Get-ChildItem $scripts -Filter '*.ps1' | Select-String -SimpleMatch 'libertycity.net/' | ForEach-Object { $_.Filename }); $asks = @($trees['launcher-gui.ps1'].FindAll({ param($x) $x -is [Management.Automation.Language.CommandAst] -and $x.GetCommandName() -eq 'Get-NativeKnownPage' }, $true)).Count
    Test-That (($where -join ',') -ceq 'launcher-native.ps1' -and $asks -eq 2) "the address stands in one line, and only the row and its button ask for it ($($where -join ','); $asks)"
    Test-That (-not $script:started.Count) "no program was asked for in the whole test ($($script:started -join '|'))"
    Update-ModsUi

    # ---- The words ----
    $used = @([regex]::Matches([IO.File]::ReadAllText((Join-Path $scripts 'launcher-gui.ps1')) + [IO.File]::ReadAllText((Join-Path $scripts 'launcher-native.ps1')), "(?:Get-NativeModsText|& \`$t(?=[^\r\n]*Offer|[^\r\n]*Nat)) '([a-z_]+)'|'((?:why|offer|on|off|kind|ask|vise|now|own|pack|known)_[a-z_]+)'") | ForEach-Object { "$($_.Groups[1].Value)$($_.Groups[2].Value)" } | Select-Object -Unique)
    $idle = @($NativeModsEnglish.Keys | Where-Object { $_ -notin $used -and [IO.File]::ReadAllText((Join-Path $scripts 'launcher-gui.ps1')) -notmatch "'$_'" })
    Test-That (-not $idle.Count) "every word is used ($($idle -join ', '))"
    $marks = { param([string]$Text) @([regex]::Matches($Text, '\{\d\}') | ForEach-Object { $_.Value } | Sort-Object) -join '' }
    $files = @([IO.Directory]::GetFiles("$tree\locales", '*.json'))
    foreach ($f in $files) {
        $m = ([IO.File]::ReadAllText($f, [Text.Encoding]::UTF8) | ConvertFrom-Json).messages; $tag = [IO.Path]::GetFileNameWithoutExtension($f)
        $bad = @($NativeModsEnglish.Keys | Where-Object { $l = [string]$m."launcher.mods.native_$_"; -not $l -or (& $marks $l) -cne (& $marks $NativeModsEnglish[$_]) -or (($l -ceq $NativeModsEnglish[$_]) -ne ($tag -eq 'en') -and $_ -ne 'offer_ok') })
        Test-That (-not $bad.Count) "$tag has all its words ($($bad -join ', '))"
    }
    Test-That ($files.Count -eq 12) 'in 12 languages'
    & $fresh "XIAOHU_ENGINE=native`r`nXIAOHU_LANGUAGE=de`r`n"; Update-ModsUi
    Test-That ($ui.ModsNatState.Text -like 'Aus,*') "the page speaks the player's language ($($ui.ModsNatState.Text))"
} catch {
    Test-That $false "the test came to its end: $($_.Exception.Message) at $($_.InvocationInfo.ScriptLineNumber): $($_.InvocationInfo.Line)"
} finally {
    if ($script:held) { $script:held.Dispose() }
    Get-ChildItem Env:XIAOHU_*, Env:VICTORY_*, Env:GTA6_* -ErrorAction SilentlyContinue | ForEach-Object { Remove-Item "Env:$($_.Name)" }
    foreach ($k in $kept.Keys) { Set-Item "Env:$k" $kept[$k] }
    $env:LOCALAPPDATA = $keptLocal
    if ([IO.Directory]::Exists($root)) { try { [IO.Directory]::Delete($root, $true) } catch { } }
}
if ($script:fails) { Write-Host "$($script:fails) of $($script:count) failed"; exit 1 }
Write-Host "mods-native: ok ($($script:count))"
exit 0
