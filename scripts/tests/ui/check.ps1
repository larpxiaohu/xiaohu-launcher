# The quick check of the launcher's new face: no window, a second or two, Windows PowerShell 5.1 and PowerShell 7.
#
#   scripts\tests\ui\check.ps1                every file of scripts\ui, the frame and the five pages
#   scripts\tests\ui\check.ps1 -Page Play     the frame and that page alone
#   scripts\tests\ui\check.ps1 -Build         also lets WPF build the whole face from its XAML (no window is made or shown;
#                                       about a second more; needs -STA under Windows PowerShell 5.1)
#   scripts\tests\ui\check.ps1 -Tests         also runs every page's own self-test and every state it draws, at 1200x800 and
#                                       960x520, without today's launcher: the face is built as with -Build, the few
#                                       things of today's every page needs are stand-ins, and whatever else a page
#                                       would call of today's is fenced (noted, not done). Some seconds. The same tests
#                                       run beside today's real functions in launcher-gui.ps1 -New -SelfTest.
#   scripts\tests\ui\check.ps1 -Pictures <dir> [-Lang de] [-Width 960 -Height 520]
#                                       draws every state of the pages (made-up facts, without today's launcher) as
#                                       <dir>\<page>-<state>.png and names every text that is cut off. The page Settings
#                                       has no settings here: its real pictures are launcher-gui.ps1 -New -Snapshot's.
#
# What it proves is in scripts\tests\ui\CONTRACT.md, 10. It reads launcher-gui.ps1 as text, for today's styles and the names
# of today's controls; it never runs it. Exit 0 when all holds. ASCII only.
param(
    [ValidateSet('', 'Play', 'Before', 'Mods', 'Settings', 'Help')][string]$Page = '',
    [switch]$Build,
    [switch]$Tests,
    [string]$Pictures = '',
    [string]$Lang = 'en',
    [int]$Width = 1200,
    [int]$Height = 800
)
$ErrorActionPreference = 'Stop'
$scripts = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
$uiDir = Join-Path $scripts 'ui'
$repo = Split-Path $scripts -Parent
$fails = New-Object System.Collections.Generic.List[string]
$check = { param($cond, [string]$what) if ($cond) { Write-Host "ok: $what" } else { Write-Host "FAIL: $what"; $fails.Add($what) } }
Write-Host "quick check of the new face under $(if ($PSVersionTable.PSEdition -eq 'Core') { 'pwsh' } else { 'Windows PowerShell' }) $($PSVersionTable.PSVersion)"

# ---- Every file: parses, ASCII, nothing that Windows PowerShell 5.1 does not know -----------------------------------
$files = @(Get-ChildItem -LiteralPath $uiDir, $PSScriptRoot -Filter *.ps1 | Sort-Object Name)
foreach ($f in $files) {
    $tokens = $null; $errors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseFile($f.FullName, [ref]$tokens, [ref]$errors)
    & $check (-not $errors.Count) "$($f.Name): parses$(if ($errors.Count) { " (line $($errors[0].Extent.StartLineNumber): $($errors[0].Message))" })"
    $bytes = [IO.File]::ReadAllBytes($f.FullName)
    $high = 0; $cr = 0
    foreach ($b in $bytes) { if ($b -gt 127) { $high++ } elseif ($b -eq 13) { $cr++ } }
    & $check ($high -eq 0) "$($f.Name): ASCII only ($high bytes are not)"
    & $check ($cr -eq 0) "$($f.Name): line ends as in the other scripts, LF ($cr CR)"
    # (Under pwsh these parse; under Windows PowerShell 5.1 they are errors and the check above says so.)
    $newer = @($ast.FindAll({ param($n) $n.GetType().Name -in 'TernaryExpressionAst', 'PipelineChainAst' }, $true))
    $newer += @($tokens | Where-Object { "$($_.Kind)" -in 'QuestionQuestion', 'QuestionQuestionEquals', 'QuestionDot', 'QuestionLBracket' })
    & $check (-not $newer.Count) "$($f.Name): nothing that Windows PowerShell 5.1 does not know$(if ($newer.Count) { " (line $($newer[0].Extent.StartLineNumber))" })"
}

# ---- Today's window, as text ----------------------------------------------------------------------------------------
$gui = [IO.File]::ReadAllText((Join-Path $scripts 'launcher-gui.ps1'))
$from = $gui.IndexOf('<Window xmlns=')
$to = if ($from -ge 0) { $gui.IndexOf('</Window>', $from) } else { -1 }
& $check ($from -ge 0 -and $to -gt $from) "today's window is found in launcher-gui.ps1"
if ($to -le $from) { Write-Host "quick check: $($fails.Count) FAILED"; exit 1 }
$script:Xaml = $gui.Substring($from, $to - $from + 9)
$oldNames = @{}
# (From the whole file, not the window alone: the rows of This PC and their buttons are made in code, before the window.)
foreach ($m in [regex]::Matches($gui, 'x:Name="([A-Za-z0-9_]+)"')) { $oldNames[$m.Groups[1].Value] = $true }
foreach ($need in 'PrebuildOverlay', 'StatusText', 'RootBorder', 'PlayBtn', 'UpdateBanner') { & $check ($oldNames.ContainsKey($need)) "today's window has $need, which the frame uses" }

# ---- The frame and the pages, loaded as launcher-gui.ps1 loads them -------------------------------------------------
if ($Tests) {
    # Two things of today's launcher the frame takes over at load, as stand-ins: the names of the pad's buttons, and the
    # question of the mods code.
    $PadBits = [ordered]@{ Up = 1; Down = 2; Left = 4; Right = 8; Prev = 0x100; Next = 0x200; Choose = 0x1000; Back = 0x2000; ScrollUp = 0x10000; ScrollDown = 0x20000 }
    function Confirm-NativeMods([string]$Text) { $script:EngineAsked = $Text; return [bool]$script:EngineAnswer }
    # (And what asks each thing once within a press: here there is nothing to ask twice.)
    function Use-OneAnswer([scriptblock]$Work) { & $Work }
}
. (Join-Path $uiDir 'frame.ps1')
& $check ([bool]$script:NuLoaded) 'frame.ps1 loads to its end'
$oldRes = Get-NuOldResourcesXaml
& $check ($oldRes.Length -gt 10000) "today's styles are found in today's window ($($oldRes.Length) characters)"
$oldKeys = @{}
foreach ($m in [regex]::Matches($oldRes, 'x:Key="([A-Za-z0-9_]+)"')) { $oldKeys[$m.Groups[1].Value] = $true }
$nuRes = Get-NuResourcesXaml
$nuKeys = @{}
foreach ($m in [regex]::Matches($nuRes, 'x:Key="([A-Za-z0-9_]+)"')) { $nuKeys[$m.Groups[1].Value] = $m.Index }
$twice = @([regex]::Matches($nuRes, 'x:Key="([A-Za-z0-9_]+)"') | ForEach-Object { $_.Groups[1].Value } | Group-Object | Where-Object { $_.Count -gt 1 -or $oldKeys.ContainsKey($_.Name) } | ForEach-Object { $_.Name })
& $check (-not $twice.Count) "the frame's styles: no key twice, none that today's styles have ($($twice -join ', '))"
$notNu = @($nuKeys.Keys | Where-Object { $_ -notlike 'Nu*' })
& $check (-not $notNu.Count) "the frame's styles: every key begins with Nu ($($notNu -join ', '))"
# A style may only name what stands before it (StaticResource does not look ahead).
$ahead = @(foreach ($m in [regex]::Matches($nuRes, '\{StaticResource ([A-Za-z0-9_]+)\}')) {
        $k = $m.Groups[1].Value
        if ($nuKeys.ContainsKey($k)) { if ($nuKeys[$k] -gt $m.Index) { "$k (named before it is there)" } }
        elseif (-not $oldKeys.ContainsKey($k)) { "$k (no such key)" }
    }) | Sort-Object -Unique
& $check (-not $ahead.Count) "the frame's styles: every key they name is there, and before them ($($ahead -join ', '))"

$ns = 'xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation" xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml"'
$xNs = 'http://schemas.microsoft.com/winfx/2006/xaml'
$textProps = 'Text', 'Content', 'Header', 'ToolTip', 'AutomationProperties.Name', 'AutomationProperties.HelpText', 'Title'
$bridge = '(Invoke-OldClick|Set-OldChecked|Set-OldChosen|Set-OldText|Get-OldText|Get-OldValue|Test-OldShown|Test-OldEnabled|Move-OldPart)'

# The names of a piece of XAML that share one scope: those outside templates and styles.
function Get-CheckNames($Node, [System.Collections.Generic.List[string]]$Into) {
    foreach ($child in @($Node.ChildNodes)) {
        if ($child.NodeType -ne 'Element') { continue }
        if ($child.LocalName -in 'ControlTemplate', 'DataTemplate', 'ItemsPanelTemplate', 'Style') { continue }
        $name = $child.GetAttribute('Name', $xNs)
        if ($name) { $Into.Add($name) }
        Get-CheckNames $child $Into
    }
}

# The texts of a piece of XAML that are written out instead of marked (CONTRACT.md, 8). Keys and pad buttons (style
# NuKey), glyphs, numbers and bindings are no texts.
function Get-CheckPlainTexts($Node, [System.Collections.Generic.List[string]]$Into) {
    foreach ($child in @($Node.ChildNodes)) {
        if ($child.NodeType -eq 'Text') {
            $left = [regex]::Replace($child.Value, '@@[a-z0-9_.]+@@', '')
            if ($left -match '[A-Za-z]{2}' -and $Node.LocalName -in 'TextBlock', 'Run', 'Button', 'Label') { $Into.Add("<$($Node.LocalName)>$($child.Value.Trim())") }
            continue
        }
        if ($child.NodeType -ne 'Element') { continue }
        $isKey = "$($child.GetAttribute('Style'))" -match 'NuKey'
        foreach ($a in @($child.Attributes)) {
            if ($textProps -notcontains $a.Name -or $isKey) { continue }
            $v = [string]$a.Value
            if ($v.StartsWith('{')) { continue }
            $left = [regex]::Replace($v, '@@[a-z0-9_.]+@@', '')
            if ($left -match '[A-Za-z]{2}') { $Into.Add("$($child.LocalName) $($a.Name)=`"$v`"") }
        }
        Get-CheckPlainTexts $child $Into
    }
}

$pages = if ($Page) { @($Page) } else { @($NuPages) }
$allNames = New-Object System.Collections.Generic.List[string]
foreach ($p in $pages) {
    $file = $NuFiles[$p]
    $lack = @("Get-Nu${p}Xaml", "Connect-Nu$p", "Update-Nu$p", "Test-Nu$p" | Where-Object { -not (Get-Command $_ -ErrorAction SilentlyContinue) })
    & $check (-not $lack.Count) "${file}: has its four functions ($($lack -join ', '))"
    $state = Get-Variable -Scope Script -Name "Nu${p}State" -ErrorAction SilentlyContinue
    & $check ($state -and $state.Value -is [hashtable]) "${file}: makes its state table `$script:Nu${p}State"
    if ($lack -contains "Get-Nu${p}Xaml") { continue }
    $raw = ''
    try { $raw = [string](& "Get-Nu${p}Xaml") } catch { & $check $false "${file}: Get-Nu${p}Xaml runs without a window ($($_.Exception.Message))"; continue }
    $doc = $null
    try { $doc = [xml]"<Grid $ns>$raw</Grid>" } catch { & $check $false "${file}: its XAML is well formed ($($_.Exception.Message))"; continue }
    & $check $true "${file}: its XAML is well formed"
    $top = @($doc.DocumentElement.ChildNodes | Where-Object { $_.NodeType -eq 'Element' })
    & $check ($top.Count -eq 1 -and $top[0].LocalName -eq 'Grid' -and $top[0].GetAttribute('Name', $xNs) -ceq "Nu${p}Root") "${file}: one root, <Grid x:Name=`"Nu${p}Root`">"
    & $check ($raw -notmatch 'xmlns' -and $raw -notmatch '<Window') "${file}: a fragment, without xmlns and without a window"
    $names = New-Object System.Collections.Generic.List[string]
    Get-CheckNames $doc.DocumentElement $names
    $wrong = @($names | Where-Object { $_ -cnotlike "Nu${p}*" })
    & $check (-not $wrong.Count) "${file}: every name begins with Nu$p ($($wrong -join ', '))"
    foreach ($n in $names) { $allNames.Add($n) }
    $marks = @([regex]::Matches($raw, '@@([A-Za-z0-9_.]+)@@') | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
    $noEnglish = @($marks | Where-Object { -not $script:NuEnglish.ContainsKey($_) })
    & $check (-not $noEnglish.Count) "${file}: every mark has its English ($($noEnglish -join ', '))"
    $plain = New-Object System.Collections.Generic.List[string]
    Get-CheckPlainTexts $doc.DocumentElement $plain
    & $check (-not $plain.Count) "${file}: no text is written into the XAML, all are marks ($(@($plain | Select-Object -First 3) -join '; '))"
    $keys = @([regex]::Matches($raw, '\{(?:StaticResource|DynamicResource) ([^}\s]+)\}') | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
    $foreign = @($keys | Where-Object { -not $nuKeys.ContainsKey($_) })
    & $check (-not $foreign.Count) "${file}: every style and brush it names is one of the frame's ($($foreign -join ', '))"
    # What it uses of today's window, by name.
    $source = [IO.File]::ReadAllText((Join-Path $uiDir $file))
    $uses = @([regex]::Matches($source, "$bridge\s+'([A-Za-z0-9_]+)'") | ForEach-Object { $_.Groups[2].Value } | Sort-Object -Unique)
    $gone = @($uses | Where-Object { -not $oldNames.ContainsKey($_) })
    & $check (-not $gone.Count) "${file}: every part of today's window it names is there ($($gone -join ', '))"
    Write-Host "  ${file}: of today's window it uses: $(if ($uses.Count) { $uses -join ', ' } else { 'nothing by name' })"
    $direct = [regex]::Matches($source, '\$ui\.[A-Za-z0-9_]+\s*=[^=]|\[System\.Windows\.MessageBox\]|\[Windows\.MessageBox\]').Count
    & $check ($direct -eq 0) "${file}: does not set `$ui directly and shows no message box of its own ($direct places)"
}

# ---- The whole face -------------------------------------------------------------------------------------------------
$face = ''
try { $face = Get-NuFaceXaml } catch { & $check $false "the face: its XAML is put together ($($_.Exception.Message))" }
if ($face) {
    $faceDoc = $null
    try { $faceDoc = [xml]$face } catch { & $check $false "the face: its XAML is well formed ($($_.Exception.Message))" }
    if ($faceDoc) {
        & $check $true "the face: its XAML is well formed ($($face.Length) characters, today's styles in it)"
        $left = @([regex]::Matches($face, '@@[A-Za-z0-9_.]+@@') | ForEach-Object { $_.Value } | Sort-Object -Unique)
        & $check (-not $left.Count) "the face: no mark is left in it ($($left -join ', '))"
        $names = New-Object System.Collections.Generic.List[string]
        $root = $faceDoc.DocumentElement.GetAttribute('Name', $xNs)
        if ($root) { $names.Add($root) }
        foreach ($child in @($faceDoc.DocumentElement.ChildNodes)) { if ($child.NodeType -eq 'Element' -and $child.LocalName -ne 'Border.Resources') { Get-CheckNames $child $names } }
        $double = @($names | Group-Object | Where-Object { $_.Count -gt 1 } | ForEach-Object { $_.Name })
        & $check (-not $double.Count) "the face: no name twice ($($double -join ', '))"
        $lack = @($NuFixedNames | Where-Object { $names -notcontains $_ })
        & $check (-not $lack.Count) "the face: every name the contract promises is there ($($lack -join ', '))"
        $clash = @($names | Where-Object { $oldNames.ContainsKey($_) })
        & $check (-not $clash.Count) "the face: no name that today's window has ($($clash -join ', '))"
        $frameXaml = Get-NuFrameXaml
        $framePlain = New-Object System.Collections.Generic.List[string]
        try {
            $frameDoc = [xml]($frameXaml.Replace('@@NU_OLD_RESOURCES@@', '').Replace('@@NU_RESOURCES@@', '') -replace '@@NU_PAGE_[A-Z]+@@', '')
            Get-CheckPlainTexts $frameDoc.DocumentElement $framePlain
        } catch { $framePlain.Add("not well formed: $($_.Exception.Message)") }
        & $check (-not $framePlain.Count) "frame.ps1: no text is written into its XAML, all are marks ($(@($framePlain | Select-Object -First 3) -join '; '))"
        $frameMarks = @([regex]::Matches($frameXaml, '@@([a-z0-9_.]+)@@') | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique | Where-Object { -not $script:NuEnglish.ContainsKey($_) })
        & $check (-not $frameMarks.Count) "frame.ps1: every mark has its English ($($frameMarks -join ', '))"
    }
}
Write-Host "  texts of the new face so far: $($script:NuEnglish.Count)"

# ---- -Build: WPF builds the face from its XAML. No window is made, nothing is shown. -------------------------------
if ($Build -and $face) {
    try {
        Add-Type -AssemblyName PresentationFramework, PresentationCore, WindowsBase
        if ([Threading.Thread]::CurrentThread.GetApartmentState() -ne [Threading.ApartmentState]::STA) { throw 'this needs -STA (powershell -STA -File ...)' }
        $built = [Windows.Markup.XamlReader]::Parse($face)
        $found = @($NuFixedNames | Where-Object { $null -ne $built.FindName($_) }).Count
        & $check ($found -eq $NuFixedNames.Count) "the face: WPF builds it from the XAML and finds its controls ($found of $($NuFixedNames.Count))"
        foreach ($key in @($nuKeys.Keys | Sort-Object)) { if ($null -eq $built.TryFindResource($key)) { & $check $false "the face: the style or brush $key is there once built" } }
    } catch {
        $e = $_.Exception
        while ($e.InnerException) { $e = $e.InnerException }
        & $check $false "the face: WPF builds it from the XAML ($($_.Exception.Message) / $($e.Message))"
    }
}

# ---- -Tests: every page's own self-test, without today's launcher ----------------------------------------------------
if ($Tests -and $face) {
    Add-Type -AssemblyName PresentationFramework, PresentationCore, WindowsBase
    if ([Threading.Thread]::CurrentThread.GetApartmentState() -ne [Threading.ApartmentState]::STA) { & $check $false 'the tests need -STA (powershell -STA -File ...)' }
    else {
        # What every page may take for granted of today's launcher, as stand-ins; the rest is fenced.
        # Today's window, as much of it as the frame itself uses: its status text, its question over the page, its PLAY.
        $ui = @{
            StatusText = (New-Object Windows.Controls.TextBlock); PrebuildOverlay = (New-Object Windows.Controls.Border); PlayBtn = (New-Object Windows.Controls.Button)
            UpdateBanner = (New-Object Windows.Controls.Border); UpdateBannerTitle = (New-Object Windows.Controls.TextBlock); UpdateBannerSub = (New-Object Windows.Controls.TextBlock)
            UpdateProgressBar = (New-Object Windows.Controls.ProgressBar); UpdateNowBtn = (New-Object Windows.Controls.Button); UpdateLaterBtn = (New-Object Windows.Controls.Button)
        }
        $ui.PrebuildOverlay.Visibility = 'Collapsed'; $ui.UpdateBanner.Visibility = 'Collapsed'; $ui.UpdateProgressBar.Visibility = 'Collapsed'
        $updHost = New-Object Windows.Controls.StackPanel; foreach ($k in 'UpdateBannerTitle', 'UpdateBannerSub', 'UpdateProgressBar', 'UpdateNowBtn', 'UpdateLaterBtn') { [void]$updHost.Children.Add($ui[$k]) }
        $ui.UpdateBanner.Child = $updHost
        $oldRoot = New-Object Windows.Controls.Grid; foreach ($k in 'StatusText', 'PrebuildOverlay', 'PlayBtn', 'UpdateBanner') { [void]$oldRoot.Children.Add($ui[$k]) }
        $SupportedLocales = @('en', 'de')
        function Get-PadOpenList($At) { }
        function Invoke-PadPress([string]$Press, $Room) { return ($Press -in 'Up', 'Down', 'Left', 'Right', 'Choose') }
        $SelfTest = $true; $Snapshot = ''; $NewPage = ''
        $script:ReadOnlyMode = $false
        $script:SettingsDir = Join-Path ([IO.Path]::GetTempPath()) "xiaohu-new-face-check-$PID"
        New-Item -ItemType Directory -Force $script:SettingsDir | Out-Null
        function Read-LauncherIni([string]$Dir) { $h = @{}; $p = Join-Path $Dir 'launcher.ini'; if (Test-Path -LiteralPath $p) { foreach ($l in [IO.File]::ReadAllLines($p)) { if ($l -match '^([^=]+)=(.*)$') { $h[$Matches[1]] = $Matches[2] } } }; return $h }
        function Write-LauncherIni([string]$Dir, $Ini) { [IO.File]::WriteAllLines((Join-Path $Dir 'launcher.ini'), @($Ini.Keys | Sort-Object | ForEach-Object { "$_=$($Ini[$_])" })) }
        function Set-Status([string]$Text) { $ui.StatusText.Text = $Text }
        function Get-LauncherText([string]$Name, [string]$English, [object[]]$With = @(), [string]$Language = '') { $text = $English; for ($i = 0; $i -lt $With.Count; $i++) { $text = $text.Replace("{$i}", "$($With[$i])") }; return $text }
        function Get-ScreenHz { 144 }
        . $NuFence
        try {
            Build-NuFace
            & $check ($script:NuState.Built -and -not $script:NuState.Failed.Count) "the tests: the face builds and every page is wired ($((@($script:NuState.Failed.Keys) | ForEach-Object { "${_}: $($script:NuState.Failed[$_])" }) -join '; '))"
            if (-not $Page) {
                Set-NuLayout 1200 800
                $before = $fails.Count
                try { Test-NuFrame $check } catch { & $check $false "the frame's own test ran to its end ($($_.Exception.Message), line $($_.InvocationInfo.ScriptLineNumber))" }
                Write-Host "  the frame: $(if ($fails.Count -eq $before) { 'its test holds' } else { "$($fails.Count - $before) FAILED" })"
            }
            foreach ($size in @(1200, 800), @(960, 520)) {
                Set-NuLayout $size[0] $size[1]
                foreach ($p in $pages) {
                    if (-not (Get-Command "Test-Nu$p" -ErrorAction SilentlyContinue)) { continue }
                    $before = $fails.Count
                    $NuFencedCalls.Clear()
                    try { Show-NuPage $p; & "Test-Nu$p" $check } catch { & $check $false "page $p at $($size -join 'x'): its test ran to its end ($($_.Exception.Message), line $($_.InvocationInfo.ScriptLineNumber))" }
                    if ($script:NuState.Errors.Count) { & $check $false "page $p at $($size -join 'x'): refreshed without an error ($((@($script:NuState.Errors.Values)) -join '; '))"; $script:NuState.Errors = @{} }
                    Write-Host "  page $p at $($size -join 'x'): $(if ($fails.Count -eq $before) { 'its test holds' } else { "$($fails.Count - $before) FAILED" })$(if ($NuFencedCalls.Count) { "; reached the fence $($NuFencedCalls.Count) times ($((@($NuFencedCalls | Select-Object -Unique -First 6)) -join '; '))" })"
                }
            }
            function Find-NuBrokenWords($Root) {
                $bad = New-Object System.Collections.ArrayList
                $stack = New-Object System.Collections.Stack
                $stack.Push($Root)
                while ($stack.Count -gt 0) {
                    $el = $stack.Pop()
                    if (-not $el) { continue }
                    if ($el -is [Windows.UIElement] -and $el.Visibility -ne [Windows.Visibility]::Visible) { continue }
                    if ($el -is [Windows.Controls.Primitives.TextBoxBase] -or $el -is [Windows.Controls.ComboBox]) { continue }
                    if ($el -is [Windows.Controls.TextBlock]) {
                        $txt = [string]$el.Text
                        $avail = [double]$el.ActualWidth - [double]$el.Padding.Left - [double]$el.Padding.Right
                        if ($txt -and $avail -gt 0 -and $el.TextWrapping -ne [Windows.TextWrapping]::NoWrap -and $el.TextTrimming -eq [Windows.TextTrimming]::None) {
                            $tf = New-Object Windows.Media.Typeface($el.FontFamily, $el.FontStyle, $el.FontWeight, $el.FontStretch)
                            foreach ($tok in ($txt -split '[\s-]+')) {
                                $w = $tok.Trim('.,:;!?()[]''"')
                                if ($w.Length -lt 2 -or $w -match '[_/\\:]') { continue }
                                $ft = New-Object Windows.Media.FormattedText($w, [Globalization.CultureInfo]::InvariantCulture, [Windows.FlowDirection]::LeftToRight, $tf, $el.FontSize, [Windows.Media.Brushes]::Black)
                                if ($ft.Width -gt ($avail + 1.5)) {
                                    $nm = if ($el.Name) { $el.Name } else { 'TextBlock' }
                                    [void]$bad.Add("$nm='$w' ($([Math]::Round($ft.Width))px>$([Math]::Round($avail))px)")
                                    break
                                }
                            }
                        }
                        continue
                    }
                    $n = [Windows.Media.VisualTreeHelper]::GetChildrenCount($el)
                    for ($i = 0; $i -lt $n; $i++) { $stack.Push([Windows.Media.VisualTreeHelper]::GetChild($el, $i)) }
                }
                return @($bad)
            }
            foreach ($p in $pages) {
                if (-not (Get-Command "Get-Nu${p}Shots" -ErrorAction SilentlyContinue)) { continue }
                $state = (Get-Variable -Scope Script -Name "Nu${p}State").Value
                foreach ($shot in @(& "Get-Nu${p}Shots")) {
                    $wasFacts = $state['Facts']
                    try {
                        Show-NuPage $p; if ($shot.Set) { & $shot.Set }; Update-NuPage $p; Set-NuLayout 1200 800
                        & $check (-not $script:NuState.Errors.ContainsKey($p)) "page ${p}: the state '$($shot.Name)' can be drawn ($($script:NuState.Errors[$p]))"
                        $broken = @(Find-NuBrokenWords $script:NuRoot)
                        & $check (-not $broken.Count) "page ${p}: the state '$($shot.Name)' breaks no word in half ($($broken -join '; '))"
                    }
                    catch { & $check $false "page ${p}: the state '$($shot.Name)' can be drawn ($($_.Exception.Message))" }
                    finally { $state['Facts'] = $wasFacts; $script:NuState.ForceAdvanced = $false; $script:NuMode = 'simple'; $script:NuState.ModeStamp = ''; try { Sync-NuModeUi } catch { }; $script:NuState.Errors = @{}; try { Hide-NuAsk } catch { } }
                }
            }
            # Long German and Russian names on Advanced Play quick controls must never break inside a word (1200x800 and 960x520).
            if ($nu.NuPlayAdvScaleName -and $nu.NuPlayAdvRaysName -and $nu.NuPlayAdvFgName -and $nu.NuPlayAdvCapName) {
                $wasN = @($nu.NuPlayAdvScaleName.Text, $nu.NuPlayAdvRaysName.Text, $nu.NuPlayAdvFgName.Text, $nu.NuPlayAdvCapName.Text)
                try {
                    Show-NuPage 'Play'
                    $script:NuState.ForceAdvanced = $true; $script:NuMode = 'advanced'; $script:NuState.ModeStamp = ''; Sync-NuModeUi
                    Update-NuPage 'Play'
                    $longDeRu = @(
                        @("Sch$([char]0xE4)rfe", 'Raytracing', "Zus$([char]0xE4)tzliche Bilder", 'FPS-Limit'),
                        @("$([char]0x041C)$([char]0x0430)$([char]0x0441)$([char]0x0448)$([char]0x0442)$([char]0x0430)$([char]0x0431)$([char]0x0438)$([char]0x0440)$([char]0x043E)$([char]0x0432)$([char]0x0430)$([char]0x043D)$([char]0x0438)$([char]0x0435)", "$([char]0x0422)$([char]0x0440)$([char]0x0430)$([char]0x0441)$([char]0x0441)$([char]0x0438)$([char]0x0440)$([char]0x043E)$([char]0x0432)$([char]0x043A)$([char]0x0430) $([char]0x043B)$([char]0x0443)$([char]0x0447)$([char]0x0435)$([char]0x0439)", "$([char]0x0414)$([char]0x043E)$([char]0x043F)$([char]0x043E)$([char]0x043B)$([char]0x043D)$([char]0x0438)$([char]0x0442)$([char]0x0435)$([char]0x043B)$([char]0x044C)$([char]0x043D)$([char]0x044B)$([char]0x0435) $([char]0x043A)$([char]0x0430)$([char]0x0434)$([char]0x0440)$([char]0x044B)", "$([char]0x041E)$([char]0x0433)$([char]0x0440)$([char]0x0430)$([char]0x043D)$([char]0x0438)$([char]0x0447)$([char]0x0435)$([char]0x043D)$([char]0x0438)$([char]0x0435) $([char]0x043A)$([char]0x0430)$([char]0x0434)$([char]0x0440)$([char]0x043E)$([char]0x0432)")
                    )
                    $longBad = @()
                    foreach ($set in $longDeRu) {
                        $nu.NuPlayAdvScaleName.Text = $set[0]; $nu.NuPlayAdvRaysName.Text = $set[1]; $nu.NuPlayAdvFgName.Text = $set[2]; $nu.NuPlayAdvCapName.Text = $set[3]
                        foreach ($sz in @(1200, 800), @(960, 520)) {
                            Set-NuLayout $sz[0] $sz[1]
                            $longBad += @(Find-NuBrokenWords $nu.NuPlayAdvQuickGrid)
                        }
                    }
                    & $check (-not $longBad.Count) "page Play (Advanced): long German and Russian quick-control names break no word in half ($($longBad -join '; '))"
                } finally {
                    $nu.NuPlayAdvScaleName.Text = $wasN[0]; $nu.NuPlayAdvRaysName.Text = $wasN[1]; $nu.NuPlayAdvFgName.Text = $wasN[2]; $nu.NuPlayAdvCapName.Text = $wasN[3]
                    $script:NuState.ForceAdvanced = $false; $script:NuMode = 'simple'; $script:NuState.ModeStamp = ''; try { Sync-NuModeUi } catch { }
                }
            }
        } catch { & $check $false "the tests ran to their end ($($_.Exception.Message), line $($_.InvocationInfo.ScriptLineNumber))" }
        finally { Remove-Item -LiteralPath $script:SettingsDir -Recurse -Force -ErrorAction SilentlyContinue }
    }
}

# ---- -Pictures: every state of every page, drawn off-screen from made-up facts ---------------------------------------
if ($Pictures -and $face) {
    Add-Type -AssemblyName PresentationFramework, PresentationCore, WindowsBase
    $guiAst = [Management.Automation.Language.Parser]::ParseFile((Join-Path $scripts 'launcher-gui.ps1'), [ref]$null, [ref]$null)
    foreach ($fn in 'Save-VisualToPng', 'Invoke-ForceVisualTemplates', 'Invoke-UiPump') {
        $def = $guiAst.Find({ param($a) $a -is [Management.Automation.Language.FunctionDefinitionAst] -and $a.Name -eq $fn }.GetNewClosure(), $true)
        if ($def) { . ([scriptblock]::Create($def.Extent.Text)) } else { & $check $false "launcher-gui.ps1 has $fn" }
    }
    $SelfTest = $true; $Snapshot = ''; $NewPage = ''; $script:ReadOnlyMode = $true; $script:SettingsDir = 'Z:\none'; $script:XiaohuVersion = "$(Get-Content -LiteralPath (Join-Path $repo 'VERSION') -TotalCount 1)".Trim()
    $ui = @{ StatusText = (New-Object Windows.Controls.TextBlock); PlayBtn = (New-Object Windows.Controls.Button) }
    $NuPicTexts = ([IO.File]::ReadAllText((Join-Path $repo "locales\$Lang.json"), [Text.Encoding]::UTF8) | ConvertFrom-Json).messages
    function Read-LauncherIni { @{} }
    function Write-LauncherIni { }
    function Set-Status { }
    function Get-ScreenHz { 144 }
    function Get-AskLanguage { $Lang }
    function Get-LauncherText([string]$Name, [string]$English, [object[]]$With = @(), [string]$Language = '') { $text = if ($NuPicTexts.$Name) { [string]$NuPicTexts.$Name } else { $English }; for ($i = 0; $i -lt $With.Count; $i++) { $text = $text.Replace("{$i}", "$($With[$i])") }; return $text }
    foreach ($file in 'launcher-native.ps1', 'first-run.ps1', 'launcher-language.ps1') { try { . (Join-Path $scripts $file) } catch { } }
    [void][IO.Directory]::CreateDirectory($Pictures)
    . $NuFence
    Build-NuFace
    Set-NuLayout $Width $Height
    foreach ($p in $pages) {
        $state = (Get-Variable -Scope Script -Name "Nu${p}State").Value
        foreach ($shot in @(if (Get-Command "Get-Nu${p}Shots" -ErrorAction SilentlyContinue) { & "Get-Nu${p}Shots" })) {
            try { Show-NuPage $p; if ($shot.Set) { & $shot.Set }; Update-NuPage $p; Set-NuLayout $Width $Height; Save-VisualToPng $script:NuRoot $Width $Height 1 (Join-Path $Pictures "$($p.ToLowerInvariant())-$($shot.Name).png") }
            catch { & $check $false "page ${p}: the picture '$($shot.Name)' ($($_.Exception.Message))" }
            finally { $state['Facts'] = $null; $script:NuState.ForceAdvanced = $false; $script:NuMode = 'simple'; $script:NuState.ModeStamp = ''; try { Sync-NuModeUi } catch { }; try { Hide-NuAsk } catch { } }
        }
    }
}

if ($fails.Count) { Write-Host "quick check: $($fails.Count) FAILED"; exit 1 }
Write-Host 'quick check: ok'
exit 0
