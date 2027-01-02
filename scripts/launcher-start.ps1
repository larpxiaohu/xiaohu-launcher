# What Xiaohu-Launcher.cmd starts. The launcher itself is scripts\launcher-gui.ps1, two megabytes of it, and its window comes after all of that is
# read: some seconds. So two things are begun beside it here, each in a thread of its own, and then it runs as if it had been started itself:
#
#   the small window   looks like the page Play of the new launcher and is there in about a second. Nothing can be pressed in it but its own
#                      three buttons (minimize, maximize, close): Play is greyed and the line over it says what it waits for. It reads
#                      launcher.ini and victory-settings.txt and writes nothing. The launcher's window takes its place and its size and closes it
#                      (Close-StartWindow in launcher-gui.ps1); who closes it before that has closed the launcher.
#   reading ahead      PowerShell keeps a script it has read, for every thread of the process: the files the launcher loads next are read
#                      while it is still at its first one.
#
# None of this is needed: whatever goes wrong here, the launcher opens as before, only later. XIAOHU_START_WINDOW=0 leaves the small window out. It is not
# shown where the old launcher opens, and where one is open from this folder already. ASCII only. Windows PowerShell 5.1 and PowerShell 7.
# (No commands of PowerShell's modules before the launcher runs: loading one costs more than what it would do.)
#   -CloseAfter <s>   tests only, as in launcher-gui.ps1: far off the screen
param([int]$CloseAfter = 0)

# The small window. $S: what both sides know. Repo, Off and Done come from here; Dispatcher, Box, Active, Closed, Shown, Api, First and End from the window.
$XiaohuStartFace = {
    param($S)
    try {
        $repo = [string]$S.Repo
        # Windows' own word on which window is in front (First: the one at this moment, from which the launcher was started). Made without a compiler,
        # which would cost Windows PowerShell half a second here. Before anything that leaves this window out: the launcher asks for it all the same.
        try {
            $made = [Reflection.Emit.AssemblyBuilder]::DefineDynamicAssembly((New-Object Reflection.AssemblyName 'XiaohuStartApi'), 'Run').DefineDynamicModule('XiaohuStartApi').DefineType('XiaohuStartApi', 'Public,Class')
            foreach ($f in @('GetForegroundWindow', 'user32.dll', [IntPtr], @()), @('GetWindowThreadProcessId', 'user32.dll', [int], @([IntPtr], [int].MakeByRefType())), @('GetWindowTextW', 'user32.dll', [int], @([IntPtr], [Text.StringBuilder], [int])), @('GetConsoleWindow', 'kernel32.dll', [IntPtr], @()), @('GetAncestor', 'user32.dll', [IntPtr], @([IntPtr], [int])),
                @('TerminateProcess', 'kernel32.dll', [bool], @([IntPtr], [int]))) {
                $made.DefinePInvokeMethod($f[0], $f[1], 'Public,Static,PinvokeImpl', 'Standard', $f[2], [Type[]]$f[3], 'Winapi', 'Unicode').SetImplementationFlags('PreserveSig')
            }
            $api = $made.CreateType()
            $S.First = $api::GetForegroundWindow()
            $S.Api = $api
            # And an end for a launcher that is closed and does not go (launcher-gui.ps1, where its window has closed): this program, ended with 0. For a
            # clock of .NET's own, which needs no PowerShell and holds nothing up.
            $last = New-Object Reflection.Emit.DynamicMethod('XiaohuStartEnd', [void], [Type[]]@([object]), $true)
            $il = $last.GetILGenerator()
            $il.Emit([Reflection.Emit.OpCodes]::Ldc_I4_M1); $il.Emit([Reflection.Emit.OpCodes]::Conv_I); $il.Emit([Reflection.Emit.OpCodes]::Ldc_I4_0)
            $il.Emit([Reflection.Emit.OpCodes]::Call, [Reflection.MethodInfo]$api.GetMethod('TerminateProcess')); $il.Emit([Reflection.Emit.OpCodes]::Pop); $il.Emit([Reflection.Emit.OpCodes]::Ret)
            $S.End = $last.CreateDelegate([Threading.TimerCallback])
        } catch { }

        if ("$($env:XIAOHU_START_WINDOW)".Trim() -eq '0') { return }

        # Only before a launcher that takes it away again: beside an older one, after an update that broke off, it would stand there as long as that is open.
        $gui = [IO.File]::ReadAllText([IO.Path]::Combine($repo, 'scripts\launcher-gui.ps1'))
        if (-not $gui.Contains('function Close-StartWindow {')) { return }

        # Only before the new face: the choice as Test-NewFace makes it (launcher-gui.ps1).
        $ini = @{}
        $file = [IO.Path]::Combine($repo, 'launcher.ini')
        if ([IO.File]::Exists($file)) { foreach ($l in [IO.File]::ReadAllLines($file)) { if ($l -match '^\s*([A-Za-z0-9_]+)\s*=(.*)$') { $ini[$Matches[1]] = $Matches[2].Trim() } } }
        $said = "$($env:XIAOHU_LAUNCHER_NEW)".Trim()
        if ($said -eq '0') { return }
        if ($said -ne '1') {
            if ($ini['new_face'] -eq '0' -or $ini['new_face_open']) { return }
            if ($ini['new_face'] -ne '1' -and $gui -match '(?m)^\$NewFaceByDefault = \$false') { return }
        }

        # Not where a launcher is open from this folder: that one comes to the front (Enter-LauncherSingleInstance).
        if (-not $S.Off) {
            $sha = [Security.Cryptography.SHA256]::Create()
            $key = ([BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($repo.TrimEnd('\', '/').ToLowerInvariant()))) -replace '-').ToLowerInvariant() -replace '(?<=\A.{16}).*'
            $marks = [IO.Path]::Combine("$($env:LOCALAPPDATA)", 'victory')
            if ([IO.Directory]::Exists($marks)) {
                foreach ($m in [IO.Directory]::GetFiles($marks, "launcher-hwnd-$key*.txt")) {
                    try { if ([IO.File]::ReadAllText($m) -match '^(\d+) ' -and [int]$Matches[1] -ne $PID) { $null = [Diagnostics.Process]::GetProcessById([int]$Matches[1]); return } } catch { }
                }
            }
        }

        $S.Wanted = $true
        if ($S.Ask) { return }   # (tests: only whether)

        foreach ($a in 'WindowsBase', 'PresentationCore', 'PresentationFramework') { [void][Reflection.Assembly]::Load("$a, Version=4.0.0.0, Culture=neutral, PublicKeyToken=31bf3856ad364e35") }

        # Its words are the new face's own, in the player's language (the language as Resolve-LocaleTag finds it).
        $words = @{
            'frame.tab.play' = 'Play'; 'frame.tab.mods' = 'Mods'; 'frame.tab.settings' = 'Settings'; 'frame.tab.help' = 'Help'; 'play.go' = 'Play'
            'play.pc.looking' = 'Looking at this PC ...'; 'play.look.ask' = 'How should it look and run?'; 'play.look.fps' = 'Smoother'; 'play.look.balanced' = 'Balanced'; 'play.look.picture' = 'Prettier'
        }
        $tag = ''
        $file = [IO.Path]::Combine($repo, 'victory-settings.txt')
        if ([IO.File]::Exists($file)) {
            $set = @{}
            foreach ($l in [IO.File]::ReadAllLines($file)) { if ($l -match '^\s*(XIAOHU|VICTORY)_LANGUAGE\s*=(.*)$') { $set[$Matches[1]] = $Matches[2].Trim() } }
            $tag = if ($set['XIAOHU']) { $set['XIAOHU'] } else { "$($set['VICTORY'])" }
        }
        if ($tag -in '', 'auto', 'system', 'default') { $tag = [Globalization.CultureInfo]::CurrentUICulture.Name }
        $tag = $tag -replace '_', '-'
        $tags = if ($tag -match '^zh-(tw|hk|hant)') { 'zh-TW' } elseif ($tag -match '^zh') { 'zh-CN' } elseif ($tag -match '^pt') { 'pt-BR' } else { $tag; ($tag -split '-')[0]; 'en' }
        foreach ($t in $tags) {
            $file = [IO.Path]::Combine($repo, "locales\$t.json")
            if ($t -notmatch '^[A-Za-z-]+$' -or -not [IO.File]::Exists($file)) { continue }
            $all = [IO.File]::ReadAllText($file)
            foreach ($k in @($words.Keys)) { if ($all -match ('"launcher\.new\.' + ($k -replace '\.', '\.') + '":\s*"((?:[^"\\]|\\.)+)"')) { $words[$k] = [regex]::Unescape($Matches[1]) } }
            break
        }

        # As large as the launcher's window will be (launcher-gui.ps1, "Never larger than the screen's work area").
        $wa = [Windows.SystemParameters]::WorkArea
        $w = [Math]::Max(720, [Math]::Min(1200, $wa.Width - 24)); $h = [Math]::Max(460, [Math]::Min(800, $wa.Height - 24))
        $small = $w -lt 1000 -or $h -lt 640
        $say = { param($k) $t = [Security.SecurityElement]::Escape($words[$k]); if ($t -like '{*') { "{}$t" } else { $t } }
        $version = ''
        try { $version = ([IO.File]::ReadAllText([IO.Path]::Combine($repo, 'VERSION'))).Trim() } catch { }
        $title = if ($version) { "Xiaohu v$version Launcher" } else { 'Xiaohu Launcher' }
        $tabs = foreach ($t in 'play', 'mods', 'settings', 'help') {
            $on = $t -eq 'play'
            "<Border CornerRadius=`"12`" Margin=`"2,0`" Background=`"$(if ($on) { '#1C1F26' } else { 'Transparent' })`"><Grid><TextBlock Text=`"$(& $say "frame.tab.$t")`" FontSize=`"21`" FontWeight=`"SemiBold`" Margin=`"28,11,28,15`" Foreground=`"$(if ($on) { '#F3F1EA' } else { '#A7ABB4' })`"/>$(if ($on) { '<Border Height="4" CornerRadius="2" Margin="24,0,24,5" VerticalAlignment="Bottom" Background="#F6A821"/>' })</Grid></Border>"
        }
        $looks = foreach ($t in 'fps', 'balanced', 'picture') {
            "<Border CornerRadius=`"10`" Background=`"#1C1F26`" BorderBrush=`"#3A3F4B`" BorderThickness=`"1.5`" Padding=`"16,10`" Margin=`"0,0,$(if ($t -eq 'picture') { 0 } else { 14 }),0`" Opacity=`"0.45`"><TextBlock Text=`"$(& $say "play.look.$t")`" FontSize=`"19`" FontWeight=`"Bold`"/></Border>"
        }
        $chrome = foreach ($b in @(@('StartMin', '&#xE921;'), @('StartMax', '&#xE922;'), @('StartClose', '&#xE8BB;'))) {
            "<Button x:Name=`"$($b[0])`" Content=`"$($b[1])`" Width=`"46`" Height=`"54`" Focusable=`"False`" FontFamily=`"Segoe MDL2 Assets`" FontSize=`"10`" Foreground=`"#F3F1EA`" WindowChrome.IsHitTestVisibleInChrome=`"True`"><Button.Template><ControlTemplate TargetType=`"Button`"><Border x:Name=`"B`" Background=`"Transparent`"><ContentPresenter HorizontalAlignment=`"Center`" VerticalAlignment=`"Center`"/></Border><ControlTemplate.Triggers><Trigger Property=`"IsMouseOver`" Value=`"True`"><Setter TargetName=`"B`" Property=`"Background`" Value=`"$(if ($b[0] -eq 'StartClose') { '#C42B1C' } else { '#22FFFFFF' })`"/></Trigger></ControlTemplate.Triggers></ControlTemplate></Button.Template></Button>"
        }
        $moves = [bool][Windows.SystemParameters]::ClientAreaAnimation
        $window = [Windows.Markup.XamlReader]::Parse(@"
<Window xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation" xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml" Title="$([Security.SecurityElement]::Escape($title))"
        Width="$([int]$w)" Height="$([int]$h)" MinWidth="720" MinHeight="460" WindowStartupLocation="CenterScreen" Background="#0C0D10" UseLayoutRounding="True" SnapsToDevicePixels="True">
  <WindowChrome.WindowChrome><WindowChrome CaptionHeight="$(if ($small) { 56 } else { 72 })" ResizeBorderThickness="6" CornerRadius="0" GlassFrameThickness="0,0,0,1" UseAeroCaptionButtons="False"/></WindowChrome.WindowChrome>
  <Border x:Name="StartRoot" Background="#0C0D10" BorderBrush="#2A2E37" BorderThickness="1" TextElement.Foreground="#F3F1EA" TextElement.FontFamily="Segoe UI Variable Text, Segoe UI, Microsoft YaHei UI" TextElement.FontSize="15">
    <Grid>
      <Grid.RowDefinitions><RowDefinition Height="$(if ($small) { 56 } else { 72 })"/><RowDefinition Height="*"/><RowDefinition Height="$(if ($small) { 34 } else { 44 })"/></Grid.RowDefinitions>
      <Grid>
        <Grid.ColumnDefinitions><ColumnDefinition Width="Auto"/><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
        <Border Grid.ColumnSpan="3" Height="1" VerticalAlignment="Bottom" Background="#2A2E37"/>
        <ProgressBar Grid.ColumnSpan="3" Height="2" VerticalAlignment="Bottom" BorderThickness="0" Background="Transparent" Foreground="#F6A821" IsIndeterminate="$moves"/>
        <StackPanel Orientation="Horizontal" Margin="24,0,12,0" VerticalAlignment="Center">
          <Viewbox Width="34" Height="34"><Canvas Width="24" Height="24"><Path Data="M2,3 L8.2,3 L12,9.2 L15.8,3 L22,3 L15.2,12 L22,21 L15.8,21 L12,14.8 L8.2,21 L2,21 L8.8,12 Z" Fill="#F6A821"/></Canvas></Viewbox>
          <TextBlock Text="Xiaohu" FontSize="18" FontWeight="Bold" Margin="10,0,0,0" VerticalAlignment="Center"/>
          <TextBlock Text="$([Security.SecurityElement]::Escape(($version -replace '^(\d+\.\d+)\.0$', '$1')))" FontSize="14" Margin="8,2,0,0" VerticalAlignment="Center" Foreground="#A7ABB4"/>
        </StackPanel>
        <StackPanel Grid.Column="1" Orientation="Horizontal" HorizontalAlignment="Center" VerticalAlignment="Center">$($tabs -join '')</StackPanel>
        <StackPanel Grid.Column="2" Orientation="Horizontal">$($chrome -join '')</StackPanel>
      </Grid>
      <StackPanel Grid.Row="1" Margin="$(if ($small) { '24,12,34,12' } else { '40,24,50,24' })">
        <StackPanel Orientation="Horizontal" Margin="0,0,0,10"><Ellipse Width="9" Height="9" Fill="#A7ABB4" VerticalAlignment="Center" Margin="0,1,10,0"/><TextBlock Text="$(& $say 'play.pc.looking')" Foreground="#A7ABB4"/></StackPanel>
        <Border CornerRadius="18" MinWidth="$(if ($small) { 290 } else { 430 })" MinHeight="$(if ($small) { 66 } else { 96 })" Margin="0,6,0,18" HorizontalAlignment="Left" Opacity="0.45">
          <Border.Background><LinearGradientBrush StartPoint="0,0" EndPoint="0,1"><GradientStop Color="#FFCB5C" Offset="0"/><GradientStop Color="#F29A0E" Offset="1"/></LinearGradientBrush></Border.Background>
          <TextBlock Text="$(& $say 'play.go')" FontSize="$(if ($small) { 27 } else { 36 })" FontWeight="ExtraBold" Foreground="#15110A" HorizontalAlignment="Center" VerticalAlignment="Center" Margin="36,0"/>
        </Border>
        <TextBlock Text="$(& $say 'play.look.ask')" Foreground="#A7ABB4" Margin="0,0,0,8" TextWrapping="Wrap"/>
        <UniformGrid Columns="3">$($looks -join '')</UniformGrid>
      </StackPanel>
      <Border Grid.Row="2" Background="#0A0B0D" BorderBrush="#2A2E37" BorderThickness="0,1,0,0"/>
    </Grid>
  </Border>
</Window>
"@)
        $window.FindName('StartMin').Add_Click({ $window.WindowState = 'Minimized' })
        $window.FindName('StartMax').Add_Click({ $window.WindowState = $(if ($window.WindowState -eq 'Maximized') { 'Normal' } else { 'Maximized' }) })
        $window.FindName('StartClose').Add_Click({ $window.Close() })
        # (Read whole at once, OnLoad: else the file stays open as long as this program runs, and the launcher's update cannot put the new one in its place.)
        try { $window.Icon = [Windows.Media.Imaging.BitmapFrame]::Create([Uri][IO.Path]::Combine($repo, 'assets\xiaohu.ico'), 'None', 'OnLoad') } catch { }
        if ($S.Off) { $window.WindowStartupLocation = 'Manual'; $window.Left = -30000; $window.Top = -30000; $window.ShowActivated = $false; $window.ShowInTaskbar = $false }

        # It comes up in front, also where Windows does not give it the focus: the black window of Xiaohu-Launcher.cmd has that, and may itself come up
        # later than this one (Windows Terminal). So in the first seconds it goes in front of that one again, and of no other.
        $isConsole = {
            param([IntPtr]$At)
            if (-not $S.Api -or $At -eq [IntPtr]::Zero) { return $false }
            $api = $S.Api
            $black = $api::GetConsoleWindow()
            if ($black -ne [IntPtr]::Zero -and $At -in $black, $api::GetAncestor($black, 3)) { return $true }
            # (Not by WT_SESSION: a start by double click is handed to Windows Terminal later, and has no such variable.)
            try {
                $of = 0; [void]$api::GetWindowThreadProcessId($At, [ref]$of)
                if ($of -gt 0) {
                    $p = [Diagnostics.Process]::GetProcessById($of)
                    try {
                        if ($p.ProcessName -ieq 'WindowsTerminal') {
                            $sb = New-Object Text.StringBuilder 256
                            [void]$api::GetWindowTextW($At, $sb, $sb.Capacity)
                            if ($sb.ToString() -like '*Xiaohu Launcher*') { return $true }
                        }
                    } finally { $p.Dispose() }
                }
            } catch { }
            return $false
        }
        $mayFront = {
            if (-not $S.Api) { return $true }
            try {
                $at = $S.Api::GetForegroundWindow()
                if ($at -eq [IntPtr]::Zero -or $at -eq $S.First) { return $true }
                $of = 0; [void]$S.Api::GetWindowThreadProcessId($at, [ref]$of)
                if ($of -eq $PID) { return $true }
                # (Windows' own: the folder, the Start menu or the search it was started from. The latter two close, and First with them.)
                $p = [Diagnostics.Process]::GetProcessById($of)
                try { if ($p.ProcessName -in 'explorer', 'StartMenuExperienceHost', 'SearchHost', 'SearchApp', 'SearchUI', 'ShellExperienceHost') { return $true } } finally { $p.Dispose() }
                return (& $isConsole $at)
            } catch { return $false }
        }
        $front = { if (-not $S.Off -and "$($window.WindowState)" -ne 'Minimized') { $window.Topmost = $true; $window.Topmost = $false; [void]$window.Activate() } }
        $looks = @{ Left = 14 }
        $over = New-Object Windows.Threading.DispatcherTimer
        $over.Interval = [TimeSpan]::FromMilliseconds(250)
        $over.Add_Tick({
                if (--$looks.Left -le 0 -or $S.Done -or -not $S.Api) { $over.Stop(); return }
                if (& $isConsole ($S.Api::GetForegroundWindow())) { & $front }
            })

        # Where it stands, for the launcher's window. (While it is minimized or maximized: where it would stand otherwise.)
        $place = {
            $state = "$($window.WindowState)"
            $window.FindName('StartRoot').Margin = [Windows.Thickness]::new($(if ($state -eq 'Maximized') { 7 } else { 0 }))
            $r = if ($state -eq 'Normal') { [Windows.Rect]::new($window.Left, $window.Top, $window.ActualWidth, $window.ActualHeight) } else { $window.RestoreBounds }
            if (-not $r.IsEmpty -and $r.Width -gt 0) { $S.Box = @{ Left = $r.X; Top = $r.Y; Width = $r.Width; Height = $r.Height; State = $state } }
        }
        $window.Add_LocationChanged($place); $window.Add_SizeChanged($place); $window.Add_StateChanged($place)
        $window.Add_Activated({ $S.Active = $true }); $window.Add_Deactivated({ $S.Active = $false })
        $window.Add_ContentRendered({ & $place; $S.Shown = [int]([DateTime]::Now - [Diagnostics.Process]::GetCurrentProcess().StartTime).TotalMilliseconds; if (& $mayFront) { & $front }; if (-not $S.Off) { $over.Start() } })
        $window.Add_Closed({ if (-not $S.Done) { $S.Closed = $true }; $window.Dispatcher.BeginInvokeShutdown('Normal') })
        # A launcher that breaks off with an error never closes this window, and the program would wait for it for ever: after a minute it goes by itself.
        # (A launcher that is only slow still opens then. Not by a try around it: inside of one its small errors would end it, which it goes on after now.
        # And not by asking whether it still runs: its runspace says "Available" in the middle of its work.)
        $watch = New-Object Windows.Threading.DispatcherTimer
        $watch.Interval = [TimeSpan]::FromSeconds($(if ($S.Off) { 8 } else { 60 }))
        $watch.Add_Tick({ $watch.Stop(); $S.Done = $true; $window.Close() })
        $watch.Start()
        $S.Dispatcher = $window.Dispatcher
        if ($S.Done) { return }   # (the launcher's window was there first)
        if (-not $S.Off -and -not (& $mayFront)) { $window.ShowActivated = $false }
        $window.Show()
        [Windows.Threading.Dispatcher]::Run()
    } catch { $S.Error = "$($_.Exception.Message) (line $($_.InvocationInfo.ScriptLineNumber))" }
}

# Reading ahead, in the order the launcher loads them. (A command that is looked at is a file that is read and kept.)
$XiaohuStartAhead = {
    param([string]$Dir)
    foreach ($n in 'launch-checks', 'launcher-native', 'launcher-mods', 'textures-ahead', 'camera-suite', 'launcher-wish', 'graphics-memory', 'launcher-trophies', 'get-ready', 'first-run', 'launcher-language',
        'ui\frame', 'ui\page-settings', 'ui\page-help', 'ui\before-play', 'ui\page-mods', 'ui\page-play', 'ui\before-first', 'ui\files-place') {
        try { $c = $ExecutionContext.InvokeCommand.GetCommand("$Dir\$n.ps1", 'ExternalScript'); if ($c) { $null = $c.ScriptBlock } } catch { }
    }
}

$XiaohuStartWindow = [hashtable]::Synchronized(@{ Repo = [IO.Path]::GetDirectoryName($PSScriptRoot); Off = ($CloseAfter -gt 0); Done = $false; Closed = $false; Active = $false; Dispatcher = $null; Box = $null; Shown = 0; Error = ''; Api = $null; First = [IntPtr]::Zero; End = $null })
foreach ($XiaohuStartPart in @(@($XiaohuStartFace, $XiaohuStartWindow), @($XiaohuStartAhead, $PSScriptRoot))) {
    try {
        $XiaohuStartSpace = [Management.Automation.Runspaces.InitialSessionState]::CreateDefault2()
        try { $XiaohuStartSpace.ExecutionPolicy = 'Bypass' } catch { }
        $XiaohuStartSpace = [Management.Automation.Runspaces.RunspaceFactory]::CreateRunspace($XiaohuStartSpace)
        $XiaohuStartSpace.ApartmentState = 'STA'; $XiaohuStartSpace.ThreadOptions = 'ReuseThread'
        $XiaohuStartSpace.Open()
        $XiaohuStartShell = [PowerShell]::Create()
        $XiaohuStartShell.Runspace = $XiaohuStartSpace
        [void]$XiaohuStartShell.AddScript($XiaohuStartPart[0].ToString()).AddArgument($XiaohuStartPart[1])
        [void]$XiaohuStartShell.BeginInvoke()
    } catch { }
}

# (An exit in launcher-gui.ps1 ends that file alone and leaves its code here. Where it could not be read to its end, a broken download or half an update,
# there is none: then it is the error set before, and Xiaohu-Launcher.cmd says what can be done and does not close without a word.)
$global:LASTEXITCODE = 1
# Xiaohu-Launcher.cmd sees by this that the launcher itself was reached. Whatever ends this script before that, it starts the launcher without it.
if ($env:XH_START_MARK) { try { [IO.File]::Delete($env:XH_START_MARK) } catch { }; $env:XH_START_MARK = $null }
. ([IO.Path]::Combine($PSScriptRoot, 'launcher-gui.ps1')) -CloseAfter $CloseAfter
# (Where the launcher broke off before its window came, the small one still stands there. It goes first: a program that ends under a window of another
# thread breaks down, with a code of Windows' own.)
$XiaohuStartWindow.Done = $true
$XiaohuStartFace = $XiaohuStartWindow.Dispatcher
if ($XiaohuStartFace -and -not $XiaohuStartFace.HasShutdownFinished) {
    try { $null = $XiaohuStartFace.BeginInvokeShutdown('Send') } catch { }
    for ($XiaohuStartPart = 0; $XiaohuStartPart -lt 80 -and -not $XiaohuStartFace.HasShutdownFinished; $XiaohuStartPart++) { [Threading.Thread]::Sleep(25) }
}
exit $global:LASTEXITCODE
