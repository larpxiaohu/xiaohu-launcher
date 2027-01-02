# The new face of the Xiaohu launcher: the page Settings (ten rows, and all of them with search). Loaded by scripts\ui\frame.ps1. ASCII only.
# Rules: scripts\tests\ui\CONTRACT.md. What it must look like: spec.md, 8 and 9 (pictures 09, 10, 14). Which row goes where: the judge's
# table, kept here in Get-NuSettingsVerdicts. What it uses of today's launcher: notes-settings.md.
#
# Two views in one page. 'rows': the ten plain rows. 'all': Advanced, every row of every tab of today's Settings page, found by its
# new name, its old name, its old page and the name of its line in the settings file. A row of Advanced is one of four things:
# a setting with its control (it writes through today's Invoke-F1SettingChange, so no key and no value is new), a setting that
# lives in the game's F1 menu (no control: the place in F1), a thing of today's launcher (a switch, a button, a part of today's
# page shown as it is), or a word on what the game does by itself.

$script:NuSettingsState = @{
    View = 'rows'; Query = ''; Group = 'top'; Chip = 'all'; Limit = 24
    Index = $null; IndexStamp = ''; Groups = @(); GroupsStamp = ''
    Shown = ''; ListStamp = ''; Rows = @(); Last = @()
    Busy = $false; Dirty = $true; Beat = 0; Painted = 0
    Seen = $null; XessSeen = $null; Xess = $null; Table = $null; Verdicts = $null; ResetRows = @()
    ScreenStamp = ''; ResStamp = ''; ModeStamp = ''; LangStamp = ''
}

Add-NuEnglish @{
    'set.title'            = 'Settings'
    'set.search'           = 'Search every setting, old names too: "mode 7"'
    'set.back'             = 'Back'
    'set.wait'             = 'Reading the settings...'
    'set.on'               = 'On'
    'set.off'              = 'Off'
    'set.open'             = 'Open'
    'set.change'           = 'Change'
    'set.no'               = 'Not now'
    'set.row.look'         = 'Look and speed'
    'set.row.look.line'    = 'Smoother gives more fps, Prettier gives more detail.'
    'set.look.fps'         = 'Smoother'
    'set.look.balanced'    = 'Balanced'
    'set.look.picture'     = 'Prettier'
    'set.row.rays'         = 'Real light and reflections'
    'set.row.rays.tag'     = 'ray tracing'
    'set.row.rays.line'    = 'Light, shadows and mirrors behave as in life. Costs fps.'
    'set.row.fg'           = 'Extra-smooth motion'
    'set.row.fg.tag'       = 'frame generation'
    'set.row.fg.line'      = 'Adds frames between the real ones.'
    'set.row.before'       = 'Before you play'
    'set.row.before.line'  = 'Get the world ready, tune for your PC.'
    'set.before.asks'      = 'Play asks each time.'
    'set.before.kept'      = 'Remembered: Play starts at once.'
    'set.before.again'     = 'Ask me again'
    'set.row.screen'       = 'Screen'
    'set.row.screen.line'  = 'Picture size, window mode, and which screen the game opens on.'
    'set.screen.size'      = 'Picture size'
    'set.screen.window'    = 'Window'
    'set.screen.monitor'   = 'Monitor'
    'set.row.lang'         = 'Language'
    'set.row.lang.line'    = 'Changes the launcher and the menus in the game.'
    'set.row.saves'        = 'Saves'
    'set.row.saves.line'   = 'Back up your saves, or bring one in.'
    'set.saves.now'        = 'Back up now'
    'set.saves.manage'     = 'Open / Import'
    'set.row.keys'         = 'Keys and controller'
    'set.keys.pad'         = 'Controller connected.'
    'set.keys.nopad'       = 'No controller connected.'
    'set.keys.record'      = 'records a replay'
    'set.keys.editor'      = 'Replay Editor'
    'set.keys.photo'       = 'Photo Mode'
    'set.row.folder'       = 'Game folder'
    'set.folder.at'        = 'On drive {0}, in "{1}".'
    'set.folder.drive'     = 'On drive {0}.'
    'set.folder.none'      = 'Not found yet.'
    'set.folder.cannot'    = 'The game folder cannot be changed right now.'
    'set.row.files'        = 'Where files are kept'
    'set.files.both'       = 'Shaders: {0} Prepared world: {1}'
    'set.files.one'        = 'Shaders: {0}'
    'set.files.same'       = 'Shaders and prepared world: {0}'
    'set.row.all'          = 'Advanced'
    'set.row.all.line'     = 'Everything else, every setting you had before, with search. Nothing was removed.'
    'set.xess.busy'        = 'Fetching from Intel...'
    'set.xess.done'        = 'Intel XeSS makes the extra frames from the next start.'
    'set.xess.notyet'      = 'Intel XeSS was fetched, but another choice still stands before it.'
    'set.xess.failed'      = 'Intel XeSS could not be fetched: {0}'
    'set.xess.none'        = 'Fetching Intel XeSS is not in this version.'
    'set.all.title'        = 'Advanced'
    'set.all.about'        = 'Every setting there ever was. Nothing was removed.'
    'set.chip.all'         = 'All'
    'set.chip.mine'        = 'Changed by me'
    'set.count'            = '{0} of {1} settings'
    'set.all.none'         = 'Nothing found. Try another word, or the name you knew before.'
    'set.all.more'         = 'Show more'
    'set.all.reset'        = 'Put these back to recommended'
    'set.all.reset.ask'    = 'Put {0} settings back to what is recommended?'
    'set.all.reset.yes'    = 'Put them back'
    'set.group.all'        = 'All settings'
    'set.group.top'        = 'Most used'
    'set.group.launcher'   = 'Launcher and files'
    'set.group.classic'    = 'Classic engine (retired)'
    'set.was'              = 'Was in: {0}'
    'set.was.settings'     = 'Settings'
    'set.oldname'          = 'Before: {0}'
    'set.ingame'           = 'In the game:'
    'set.byitself'         = 'Chosen by itself on this PC. What you set here stays.'
    'set.always'           = 'The game always does this now.'
    'set.classic.only'     = 'Only the old Classic engine uses this.'
    'set.f1.controls'      = 'Controls'
    'set.f1.display'       = 'Display and info'
    'set.f1.fg'            = 'Frame generation'
    'set.f1.lighting'      = 'Lighting'
    'set.f1.memory'        = 'Memory'
    'set.f1.picture'       = 'Picture'
    'set.f1.effects'       = 'Screen effects'
    'set.f1.shadows'       = 'Shadows'
    'set.name.resolution'       = 'Picture size'
    'set.name.upscaler_mode'    = 'Sharpness'
    'set.name.ray_tracing'      = 'Ray tracing'
    'set.name.frame_generation' = 'Extra frames'
    'set.name.fps60'            = '60 fps'
    'set.sixty.cap'             = 'Your own limit of {0} fps counts here: the game draws no more than that.'
    'set.sixty.screen'          = 'Your screen shows {0} pictures a second. With frame generation on, the game itself draws only {1}: for 60, turn frame generation off.'
    'set.name.extra_fps'        = 'Extra fps'
    'set.name.frame_rate'       = 'Frame limit'
    'set.name.texture_detail'   = 'Texture detail'
    'set.name.hdr'              = 'HDR'
    'set.name.display_monitor'  = 'Screen'
    'set.name.display_mode'     = 'Window mode'
    'set.name.language'         = 'Language'
    'set.x.modes'          = 'The old modes'
    'set.x.modes.about'    = 'Look and speed chooses among them for this PC now.'
    'set.x.modes.go'       = 'Look and speed'
    'set.x.classic'        = 'Show the old Classic engine'
    'set.x.classic.about'  = 'Classic is retired. While this is on, it can be chosen again.'
    'set.x.close'          = 'Close the launcher while playing'
    'set.x.close.about'    = 'What the launcher does while the game runs.'
    'set.x.file'           = 'The settings file, line by line'
    'set.x.file.about'     = 'Its lines one by one, lines pasted in, profiles, and Reset to defaults.'
    'set.x.face'           = 'The old launcher'
    'set.x.face.about'     = 'Closes this window and opens the launcher as it was before. There, "New launcher" on the left brings you back.'
    'set.x.engine'         = 'Native or the old Classic engine'
    'set.x.engine.about'   = 'Which of the two Play starts.'
    'set.x.full'           = 'Full resolution'
    'set.x.full.about'     = 'The game draws every dot of your screen itself. The clearest picture, and it costs a lot of fps.'
    'set.x.textures'       = 'The prepared world'
    'set.x.textures.about' = 'How much of it there is, every size, and how to delete it.'
    'set.x.oldplay'        = 'The old page Play'
    'set.x.oldplay.about'  = 'The modes, graphics memory and separate playthroughs.'
    'set.x.oldpc'          = 'The old page This PC'
    'set.x.oldpc.about'    = 'Every check with its buttons, and your own files for DLSS 5 and Radeon.'
    'set.x.oldmods'        = 'The old page Mods'
    'set.x.oldmods.about'  = 'Mods of the old Classic engine, and the folders.'
    'set.x.oldset'         = 'The old page Settings'
    'set.x.oldset.about'   = 'The colour of the launcher, and every setting as it was laid out before.'
    'set.x.prep'           = 'Getting the game ready before Play'
    'set.x.prep.about'     = 'Whether Play makes the game ready for your graphics card first.'
    'set.x.show'           = 'Show'
    'set.x.support'        = 'Support Xiaohu'
    'set.x.support.about'  = 'Xiaohu is free and stays free. How to say thank you, if you want to.'
    'set.hint.press'       = 'Change'
    'set.hint.back'        = 'Back to Settings'
    'set.g8.picture'       = 'Picture & Upscaling'
    'set.g8.smooth'        = 'Smoothness & Frame Gen'
    'set.g8.light'         = 'Light, Shadows & Effects'
    'set.g8.textures'      = 'Textures & Memory'
    'set.g8.screen'        = 'Screen, Sound & HUD'
    'set.g8.controls'      = 'Controls & Camera'
    'set.g8.files'         = 'Files, Saves & Tools'
    'set.g8.tests'         = 'Advanced & Tests'
    'set.custom.one'       = '1 custom setting from Advanced is active.'
    'set.custom.many'      = '{0} custom settings from Advanced are active.'
    'set.custom.review'    = 'Review in Advanced'
    'set.simple.more'      = 'More settings are in Advanced (top right).'
    'set.simple.open_adv'  = 'Switch to Advanced'
    'set.search.inline'    = '{0} settings match your search'
    'set.search.clear'     = 'Clear search'
}

# ---- The XAML -------------------------------------------------------------------------------------------------------

function Get-NuSettingsXaml {
    # One of the ten rows: its name (with a small word beside it where the old name is known), its line, its control.
    # The row takes the focus as one thing (NuRowFocus): Enter, Space and A act on its control, left and right change
    # it. So the controls inside do not take the focus themselves, but for the button for Intel XeSS, which is a second
    # thing in its row.
    $row = {
        param([string]$Name, [string]$Title, [string]$Tag, [string]$Line, [string]$Control)
        $tagXaml = if ($Tag) { "<Border BorderBrush=`"{StaticResource NuLine2}`" BorderThickness=`"1`" CornerRadius=`"6`" Padding=`"7,0`" Margin=`"10,2,0,0`" VerticalAlignment=`"Center`"><TextBlock Style=`"{StaticResource NuMuted}`" FontSize=`"12.5`" Text=`"@@$Tag@@`"/></Border>" } else { '' }
        return @"
        <ContentControl x:Name="NuSettings${Name}Row" Style="{StaticResource NuRowFocus}"$(if ($Name -eq 'All') { ' BorderThickness="0"' })>
          <Grid>
            <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
            <StackPanel VerticalAlignment="Center" Margin="0,0,16,0">
              <WrapPanel><TextBlock Style="{StaticResource NuBody}" FontWeight="SemiBold" Text="@@$Title@@"/>$tagXaml</WrapPanel>
              $Line
            </StackPanel>
            <StackPanel Grid.Column="1" Orientation="Horizontal" VerticalAlignment="Center">$Control</StackPanel>
          </Grid>
        </ContentControl>
"@
    }
    $line = { param([string]$Name, [string]$Key, [bool]$Hidden = $false) "<TextBlock x:Name=`"NuSettings${Name}Line`" Style=`"{StaticResource NuMuted}`" FontSize=`"13.5`" Text=`"@@$Key@@`"$(if ($Hidden) { ' Visibility="Collapsed"' })/>" }
    $button = { param([string]$Name, [string]$Key) "<Button x:Name=`"NuSettings${Name}Btn`" Style=`"{StaticResource NuBtn}`" Focusable=`"False`" Content=`"@@$Key@@`"/>" }
    $look = @(foreach ($w in 'Fps', 'Balanced', 'Picture') { "<RadioButton x:Name=`"NuSettingsLook$w`" Style=`"{StaticResource NuChoice}`" GroupName=`"NuSettingsLook`" Focusable=`"False`" Margin=`"4,0,0,0`" Content=`"@@set.look.$($w.ToLowerInvariant())@@`"/>" }) -join ''
    $screenPick = '<WrapPanel VerticalAlignment="Center"><StackPanel x:Name="NuSettingsResWrap" Margin="0,0,8,0" Visibility="Collapsed"><TextBlock Style="{StaticResource NuMuted}" FontSize="11.5" Margin="2,0,0,2" TextWrapping="NoWrap" Text="@@set.screen.size@@"/><ComboBox x:Name="NuSettingsResBox" Style="{StaticResource NuCombo}" MinWidth="120" Focusable="False" Visibility="Collapsed" AutomationProperties.Name="@@set.name.resolution@@"/></StackPanel><StackPanel x:Name="NuSettingsModeWrap" Margin="0,0,8,0" Visibility="Collapsed"><TextBlock Style="{StaticResource NuMuted}" FontSize="11.5" Margin="2,0,0,2" TextWrapping="NoWrap" Text="@@set.screen.window@@"/><ComboBox x:Name="NuSettingsModeBox" Style="{StaticResource NuCombo}" MinWidth="130" Visibility="Collapsed" AutomationProperties.Name="@@set.name.display_mode@@"/></StackPanel><StackPanel x:Name="NuSettingsScreenWrap"><TextBlock Style="{StaticResource NuMuted}" FontSize="11.5" Margin="2,0,0,2" TextWrapping="NoWrap" Text="@@set.screen.monitor@@"/><ComboBox x:Name="NuSettingsScreenBox" Style="{StaticResource NuCombo}" MinWidth="130" AutomationProperties.Name="@@set.name.display_monitor@@"/></StackPanel></WrapPanel>'
    $savesBtns = '<Button x:Name="NuSettingsSavesOpenBtn" Style="{StaticResource NuBtnGhost}" Margin="0,0,8,0" Content="@@set.saves.manage@@"/><Button x:Name="NuSettingsSavesBtn" Style="{StaticResource NuBtn}" Focusable="False" Content="@@set.saves.now@@"/>'
    $keysLine = @"
<WrapPanel>
                <TextBlock x:Name="NuSettingsKeysLine" Style="{StaticResource NuMuted}" FontSize="13.5" Margin="0,0,10,0" Text="@@set.keys.nopad@@"/>
                <ContentControl Style="{StaticResource NuKey}" Content="Home"/><TextBlock Style="{StaticResource NuMuted}" FontSize="13.5" Margin="6,0,12,0" Text="@@set.keys.record@@"/>
                <ContentControl Style="{StaticResource NuKey}" Content="F11"/><TextBlock Style="{StaticResource NuMuted}" FontSize="13.5" Margin="6,0,12,0" Text="@@set.keys.editor@@"/>
                <ContentControl Style="{StaticResource NuKey}" Content="End"/><TextBlock Style="{StaticResource NuMuted}" FontSize="13.5" Margin="6,0,0,0" Text="@@set.keys.photo@@"/>
              </WrapPanel>
"@
    $rows = @(
        (& $row 'Look' 'set.row.look' '' (& $line 'Look' 'set.wait' $true) $look),
        (& $row 'Rays' 'set.row.rays' 'set.row.rays.tag' (& $line 'Rays' 'set.row.rays.line' $true) '<ToggleButton x:Name="NuSettingsRaysSwitch" Style="{StaticResource NuToggle}" Focusable="False" AutomationProperties.Name="@@set.row.rays@@"/>'),
        (& $row 'Fg' 'set.row.fg' 'set.row.fg.tag' (& $line 'Fg' 'set.row.fg.line' $true) '<Grid><Grid.ColumnDefinitions><ColumnDefinition Width="Auto"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions><ToggleButton x:Name="NuSettingsFgSwitch" Grid.Column="1" Style="{StaticResource NuToggle}" Focusable="False" VerticalAlignment="Center" AutomationProperties.Name="@@set.row.fg@@"/><Button x:Name="NuSettingsXessBtn" Style="{StaticResource NuBtnAccent}" Margin="0,0,12,0" Visibility="Collapsed"/></Grid>'),
        (& $row 'Before' 'set.row.before' '' (& $line 'Before' 'set.row.before.line' $true) (& $button 'Before' 'set.open')),
        (& $row 'Screen' 'set.row.screen' '' '' $screenPick),
        (& $row 'Lang' 'set.row.lang' '' '' '<ComboBox x:Name="NuSettingsLangBox" Style="{StaticResource NuCombo}" MinWidth="150" Focusable="False" AutomationProperties.Name="@@set.row.lang@@"/>'),
        (& $row 'Saves' 'set.row.saves' '' '' $savesBtns),
        (& $row 'Keys' 'set.row.keys' '' $keysLine (& $button 'Keys' 'set.change')),
        (& $row 'Folder' 'set.row.folder' '' (& $line 'Folder' 'set.folder.none') (& $button 'Folder' 'set.change')),
        (& $row 'Files' 'set.row.files' '' (& $line 'Files' 'set.wait') (& $button 'Files' 'set.change')),
        (& $row 'All' 'set.row.all' '' '' (& $button 'All' 'set.open'))
    ) -join "`n"
    return @"
<Grid x:Name="NuSettingsRoot">
  <Grid.RowDefinitions><RowDefinition Height="Auto"/><RowDefinition Height="Auto"/><RowDefinition Height="*"/></Grid.RowDefinitions>
  <Grid Margin="0,0,0,16">
    <Grid.ColumnDefinitions><ColumnDefinition Width="Auto"/><ColumnDefinition Width="Auto"/><ColumnDefinition Width="*"/></Grid.ColumnDefinitions>
    <Button x:Name="NuSettingsBack" Style="{StaticResource NuBtn}" Content="@@set.back@@" Margin="0,0,16,0" VerticalAlignment="Center" Visibility="Collapsed"/>
    <StackPanel Grid.Column="1" VerticalAlignment="Center" Margin="0,0,24,0">
      <TextBlock x:Name="NuSettingsTitle" Style="{StaticResource NuH1}" Text="@@set.title@@"/>
      <TextBlock x:Name="NuSettingsAbout" Style="{StaticResource NuMuted}" Text="@@set.all.about@@" Visibility="Collapsed"/>
    </StackPanel>
    <Grid Grid.Column="2" VerticalAlignment="Center" MaxWidth="620" HorizontalAlignment="Right" MinWidth="280">
      <TextBox x:Name="NuSettingsSearch" Style="{StaticResource NuSearch}" AutomationProperties.Name="@@set.search@@"/>
      <TextBlock x:Name="NuSettingsSearchHint" Style="{StaticResource NuMuted}" Text="@@set.search@@" Margin="16,0,12,0" VerticalAlignment="Center" IsHitTestVisible="False" TextWrapping="NoWrap" TextTrimming="CharacterEllipsis"/>
    </Grid>
  </Grid>
  <WrapPanel x:Name="NuSettingsAllBar" Grid.Row="1" Margin="0,0,0,10" Visibility="Collapsed">
    <RadioButton x:Name="NuSettingsChipAll" Style="{StaticResource NuChoice}" GroupName="NuSettingsChip" Content="@@set.chip.all@@" Margin="0,0,8,6" IsChecked="True"/>
    <RadioButton x:Name="NuSettingsChipMine" Style="{StaticResource NuChoice}" GroupName="NuSettingsChip" Content="@@set.chip.mine@@" Margin="0,0,16,6"/>
    <TextBlock x:Name="NuSettingsCount" Style="{StaticResource NuMuted}" VerticalAlignment="Center" Margin="0,0,16,6"/>
    <Button x:Name="NuSettingsResetShown" Style="{StaticResource NuBtnGhost}" Content="@@set.all.reset@@" Margin="0,0,0,6" Visibility="Collapsed"/>
  </WrapPanel>
  <Grid Grid.Row="2">
    <Grid.ColumnDefinitions><ColumnDefinition Width="Auto"/><ColumnDefinition Width="*"/></Grid.ColumnDefinitions>
    <ScrollViewer x:Name="NuSettingsGroupsScroll" VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled" Focusable="False" Margin="0,0,16,0" MaxWidth="260" Visibility="Collapsed">
      <StackPanel x:Name="NuSettingsGroups"/>
    </ScrollViewer>
    <ScrollViewer x:Name="NuSettingsScroll" Grid.Column="1" Margin="0,0,-16,0" VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled" Focusable="False">
      <Grid Style="{StaticResource NuListBody}">
        <StackPanel x:Name="NuSettingsSimpleWrap" VerticalAlignment="Top">
          <Border x:Name="NuSettingsCustomCard" Style="{StaticResource NuCardChosen}" Padding="16,10" Margin="0,0,0,12" Visibility="Collapsed">
            <DockPanel>
              <Button x:Name="NuSettingsCustomBtn" DockPanel.Dock="Right" Style="{StaticResource NuBtnAccent}" Padding="12,5" MinHeight="32" Margin="12,0,0,0" Content="@@set.custom.review@@"/>
              <TextBlock x:Name="NuSettingsCustomText" Style="{StaticResource NuBody}" FontSize="14.5" VerticalAlignment="Center"/>
            </DockPanel>
          </Border>
          <Border x:Name="NuSettingsRowsBox" Style="{StaticResource NuCard}" Padding="0" VerticalAlignment="Top">
            <StackPanel>
$rows
              <Border x:Name="NuSettingsSimpleFoot" Background="{StaticResource NuPanel2}" BorderBrush="{StaticResource NuLine}" BorderThickness="0,1,0,0" Padding="20,10" Visibility="Collapsed">
                <DockPanel>
                  <Button x:Name="NuSettingsSimpleAdvBtn" DockPanel.Dock="Right" Style="{StaticResource NuBtnGhost}" Padding="10,4" MinHeight="30" Content="@@set.simple.open_adv@@"/>
                  <TextBlock Style="{StaticResource NuMuted}" FontSize="13.5" VerticalAlignment="Center" Text="@@set.simple.more@@"/>
                </DockPanel>
              </Border>
            </StackPanel>
          </Border>
        </StackPanel>
        <StackPanel x:Name="NuSettingsAllBox" Visibility="Collapsed">
          <Border x:Name="NuSettingsInlineBar" Style="{StaticResource NuCard}" Padding="16,8" Margin="0,0,0,10" Visibility="Collapsed">
            <DockPanel>
              <Button x:Name="NuSettingsInlineClear" DockPanel.Dock="Right" Style="{StaticResource NuBtnGhost}" Padding="10,4" MinHeight="30" Content="@@set.search.clear@@"/>
              <TextBlock x:Name="NuSettingsInlineText" Style="{StaticResource NuMuted}" FontSize="14" VerticalAlignment="Center"/>
            </DockPanel>
          </Border>
          <Border x:Name="NuSettingsListBox" Style="{StaticResource NuCard}" Padding="0">
            <StackPanel x:Name="NuSettingsList"/>
          </Border>
          <TextBlock x:Name="NuSettingsEmpty" Style="{StaticResource NuMuted}" Text="@@set.all.none@@" Margin="4,12,0,0" Visibility="Collapsed"/>
          <Button x:Name="NuSettingsMore" Style="{StaticResource NuBtn}" Content="@@set.all.more@@" HorizontalAlignment="Left" Margin="0,12,0,0" Visibility="Collapsed"/>
          <StackPanel x:Name="NuSettingsOldHost" Margin="0,16,0,0"/>
        </StackPanel>
      </Grid>
    </ScrollViewer>
  </Grid>
</Grid>
"@
}

# ---- Small helpers --------------------------------------------------------------------------------------------------

# Whether a function of today's launcher (or of another page) is there. Asked of the functions alone: Get-Command looks a
# name that is not there up in every folder of the PATH, which takes the window's thread longer than a blink.
function Test-NuSettingsFn([string]$Name) { return [bool](Test-Path -LiteralPath "function:\$Name") }

# A text of the page that stands in many rows, looked up once for each language.
function Get-NuSettingsWord([string]$Key) {
    $st = $script:NuSettingsState
    if (-not ($st.Words -is [hashtable]) -or $st.WordsLang -ne $script:NuLang) { $st.Words = @{}; $st.WordsLang = $script:NuLang }
    if (-not $st.Words.ContainsKey($Key)) { $st.Words[$Key] = Get-NuText $Key }
    return [string]$st.Words[$Key]
}

# A style of the frame, looked up once for each build of the face.
function Get-NuSettingsRes([string]$Key) {
    $st = $script:NuSettingsState
    if (-not ($st.Res -is [hashtable])) { $st.Res = @{} }
    if (-not $st.Res.ContainsKey($Key)) { $st.Res[$Key] = Get-NuResource $Key }
    return $st.Res[$Key]
}

# ---- Which row goes where (the judge's table, 1 Jan 2027) -----------------------------------------------------------

# The verdict on each row of today's Settings page, by the row's id: S one of the most used (a control, first in Advanced), A
# Advanced (a control), B decided by the program (a control and a word on it; none where Native always does it), G gone with
# Classic (shown under Classic), F lives in the game's F1 menu (no control here: its place there). A row the table does not know
# is judged by the judge's rule: see Get-NuSettingsVerdict.
function Get-NuSettingsVerdicts {
    $st = $script:NuSettingsState
    if ($st.Verdicts) { return $st.Verdicts }
    $of = @{}; $place = @{}
    $lists = @{
        S = 'language resolution display_mode frame_rate upscaler_mode frame_generation frame_generator texture_detail ray_tracing fps60 extra_fps display_monitor hdr'
        A = 'vsync shadow_sharpness antilag2 dlss_nr aniso_16 scaling_mode steady_shadows sharp_shadows fg_room adaptive_frame phone_photos hdr_peak perf_panel nvapi_cvv mnk_mode env_prompts ds5_icons ps_input first_person fov_third_on_foot fov_third_vehicle fov_first_on_foot fov_first_vehicle ds_trigger_strength ds_light sync_interval skip_intro hdr_paper_white fps_pill trophies exposure gamma volumetrics_quality water_quality volumetrics_lighting_quality volumetrics_raymarch_resolution_unclamped water_lighting_quality water_reflection_res_x water_reflection_res_y water_reflection_ssr water_simulation_quality water_surface_wave_sim_quality water_tessellation_quality texture_quality decoration_texture_shift grass_lod object_detail_distance texture_distance_all texture_distance_high_mat texture_distance_medium_mat texture_distance_low_mat texture_distance_buildings texture_distance_objects texture_distance_hd_models texture_distance_lone_hd texture_distance_distant texture_distance_far_1 texture_distance_far_2 texture_distance_far_3 texture_distance_far_4 small_cull_threshold texture_upgrades_a_frame texture_streaming_quality people_texture_limit people_props_texture_limit vehicle_lod_bias vehicle_texture_limit weapon_texture_limit texture_level_bias screen_textures ram_profile launcher_card6_profile launcher_ram16_profile upscaler_sharpening frame_warp draw_scale taa desired_fps global_illumination_quality graphics_quality_preset lighting_quality mirror_quality particle_quality reflection_quality subsurface_scatter_quality tessellation async_compute_enabled alpha_transmission bvh_quality damage_models_enabled decal_quality deepsurface_quality fur_display_quality hair_gpu_memory_budget hair_simulation_quality lens_flares_screen_res_div_exponent pom_quality sharpen_intensity ssro_sample_count transfer_queues_enabled tree_quality tree_tessellation_enabled imposter_quality vehicle_hd_count map_msaa vrs_enabled timecycle_quality dlss_rr_shadows weather vignette screen_gradient lens_flares motion_blur motion_blur_limit motion_blur_scale directional_shadow_quality local_shadow_quality directional_screen_space_shadow_quality rt_directional_shadows rt_lod_light_shadows rt_dynamic_shadows shadow_alpha_shadow_quality shadow_alpha_tinted_shadows shadow_grass_shadows shadow_long_shadows shadow_particle_shadows shadow_soft_shadows world_height_shadow_quality launcher_mode launcher_render_scale launcher_close_while_playing launcher_frame_rate_by_screen launcher_playthroughs launcher_pad trophy_notice trophy_size trophy_place trophy_volume env_adapter env_dstorage_cache_gb env_pad_focus_only env_home env_data_dir env_cache_dir env_game_dir env_log_file'
        B = 'upscaler reflex view_menu dlss_preset room_light console env_console env_window_hold_feed env_front_at_start env_fit_monitor'
        G = 'upscaler_stabilise reflection_calm mfg_unlocker film_grain color_filter graphics_preset performance_preset radeon_fast radeon_test indoor_light even_frames fg_by_load neural_forecast skip_hidden tune_pc steady_fps fast_detail road_ahead console_pace saved_place camera_suite load_tip fresh_autosave mnk_preset pad_left_sens pad_left_curve pad_left_dead pad_right_sens pad_right_curve pad_right_dead pad_trigger_dead launcher_flip_cover launcher_pipeline_lru_cap launcher_weak_cpu launcher_load_mods env_monitor env_hdr_min_nits env_access_keys_guard env_window_ghost env_click_to_front env_rumble_idle_pad env_pad_taps env_driving_rmb_lb env_audio_fallback env_dsp_reverb env_sound_threads env_xma_cores env_reset_next_start env_mods_dir'
    }
    foreach ($k in @($lists.Keys)) { foreach ($id in ($lists[$k] -split ' ')) { if ($id) { $of[$id] = $k } } }
    # Rows that still lose to F1 or Native (24 bind_* in [controller], pad_vibration/xbox_triggers in controls.ini,
    # rt_local_shadows forced to low by lamps_nobody_shows, partial rows reflection_rays/ds5_triggers): stay marked as in the game.
    $f1 = @{
        controls = 'pad_vibration xbox_triggers ds5_triggers'
        picture  = 'reflection_rays'
        shadows  = 'rt_local_shadows'
    }
    foreach ($tab in @($f1.Keys)) { foreach ($id in ($f1[$tab] -split ' ')) { if ($id) { $of[$id] = 'F'; $place[$id] = $tab } } }
    # Old names and words people search by, in English whatever the language (the old launcher said them in English).
    $also = @{
        upscaler_mode         = 'render scale dlss fsr upscaler mode performance balanced quality native dlaa'
        resolution            = 'resolution output size 720p 1080p 1440p 4k'
        frame_generation      = 'frame gen framegen fg 2x 3x 4x smooth motion extra-smooth'
        frame_rate            = 'frame rate cap fps limit uncapped unlimited extreme'
        ray_tracing           = 'rt dxr hw rays real light reflections'
        texture_detail        = 'texture quality vram level down'
        fps60                 = '60 fps sixty native'
        extra_fps             = 'fps extra faster fastest speed slow lag laggy boost performance'
        console               = 'series x series s console detail'
        env_console           = 'series x series s console detail'
        upscaler              = 'dlss fsr xess upscaler'
        display_monitor       = 'monitor display'
        display_mode          = 'window mode fullscreen borderless windowed screen'
        language              = 'interface language'
        launcher_mode         = 'mode 1 mode 2 mode 3 mode 4 mode 5 mode 6 mode 7 mode 9 mode 16'
        launcher_render_scale = 'render scale medium 0.58 high 0.75'
        reflex                = 'nvidia reflex latency'
        hdr                   = 'windows hdr'
    }
    $st.Verdicts = @{ Of = $of; Place = $place; Also = $also }
    return $st.Verdicts
}

# The verdict on one row. $NextStart: it counts from the next start. $How: what Native makes of it (classic-settings.txt).
# The judge's rule for a row the table does not know: what only Classic had is gone, what Native always does is the program's,
# what counts from the next start stays in the launcher, what works at once in the game is F1's.
function Get-NuSettingsVerdict([string]$Id, [bool]$NextStart = $false, [string]$How = '') {
    $t = Get-NuSettingsVerdicts
    if ($t.Of.ContainsKey($Id)) { return [string]$t.Of[$Id] }
    if ($Id -like 'bind_*') { return 'F' }
    if ($How -in 'classic', 'needless') { return 'G' }
    if ($How -eq 'always') { return 'B' }
    if ($How -eq 'launcher' -or $NextStart) { return 'A' }
    return 'F'
}

# ---- The ONE shared list of 8 groups --------------------------------------------------------------------------------
$script:NuSettingsGroup8Order = @('picture', 'smooth', 'light', 'textures', 'screen', 'controls', 'files', 'tests')
function Get-NuSettingsGroup8([string]$Id, [string]$PageId = '') {
    switch -Wildcard ($Id) {
        'bind_*' { return 'controls' }
        'texture_distance_*' { return 'textures' }
        'fov_*' { return 'controls' }
        'trophy_*' { return 'screen' }
        'water_*' { return 'light' }
        'volumetrics_*' { return 'light' }
        'shadow_*' { return 'light' }
        'rt_*' { return 'light' }
        'motion_blur*' { return 'light' }
        'lens_flares*' { return 'light' }
    }
    switch ($Id) {
        { $_ -in 'resolution', 'upscaler_mode', 'upscaler', 'upscaler_sharpening', 'sharpen_intensity', 'dlss_preset', 'dlss_nr', 'taa', 'scaling_mode', 'draw_scale', 'console', 'env_console', 'graphics_quality_preset', 'global_illumination_quality', 'mirror_quality', 'particle_quality', 'reflection_quality', 'subsurface_scatter_quality', 'tessellation', 'decal_quality', 'deepsurface_quality', 'pom_quality', 'fur_display_quality', 'hair_simulation_quality', 'hair_gpu_memory_budget', 'tree_quality', 'tree_tessellation_enabled', 'imposter_quality', 'damage_models_enabled', 'map_msaa', 'vrs_enabled', 'timecycle_quality', 'ssro_sample_count', 'x_full' } { return 'picture' }
        { $_ -in 'fps60', 'extra_fps', 'frame_rate', 'launcher_frame_rate_by_screen', 'desired_fps', 'frame_generation', 'frame_generator', 'fg_room', 'reflex', 'antilag2', 'frame_warp', 'adaptive_frame', 'vsync', 'sync_interval', 'nvapi_cvv' } { return 'smooth' }
        { $_ -in 'ray_tracing', 'dlss_rr_shadows', 'reflection_rays', 'steady_shadows', 'sharp_shadows', 'shadow_sharpness', 'directional_shadow_quality', 'local_shadow_quality', 'directional_screen_space_shadow_quality', 'world_height_shadow_quality', 'lighting_quality', 'exposure', 'gamma', 'weather', 'vignette', 'screen_gradient', 'room_light', 'alpha_transmission', 'bvh_quality' } { return 'light' }
        { $_ -in 'texture_detail', 'texture_quality', 'screen_textures', 'aniso_16', 'texture_streaming_quality', 'texture_upgrades_a_frame', 'decoration_texture_shift', 'texture_level_bias', 'people_texture_limit', 'people_props_texture_limit', 'vehicle_texture_limit', 'weapon_texture_limit', 'vehicle_hd_count', 'vehicle_lod_bias', 'grass_lod', 'object_detail_distance', 'small_cull_threshold', 'launcher_card6_profile', 'ram_profile', 'launcher_ram16_profile', 'x_textures' } { return 'textures' }
        { $_ -in 'display_monitor', 'display_mode', 'hdr', 'hdr_peak', 'hdr_paper_white', 'language', 'skip_intro', 'phone_photos', 'fps_pill', 'perf_panel', 'trophies', 'view_menu', 'env_window_hold_feed', 'env_front_at_start', 'env_fit_monitor' } { return 'screen' }
        { $_ -in 'first_person', 'mnk_mode', 'env_prompts', 'ds5_icons', 'ps_input', 'ds5_triggers', 'ds_trigger_strength', 'ds_light', 'pad_vibration', 'xbox_triggers', 'env_pad_focus_only', 'launcher_pad' } { return 'controls' }
        { $_ -in 'launcher_close_while_playing', 'launcher_playthroughs', 'env_game_dir', 'env_home', 'env_data_dir', 'env_cache_dir', 'env_log_file', 'x_folder', 'x_files', 'x_prep', 'x_oldplay', 'x_oldset', 'x_face', 'x_support' } { return 'files' }
        { $_ -in 'env_adapter', 'env_dstorage_cache_gb', 'async_compute_enabled', 'transfer_queues_enabled', 'x_file', 'x_oldpc' } { return 'tests' }
    }
    if ($PageId -eq 'controller') { return 'controls' }
    if ($PageId -eq 'display') { return 'screen' }
    if ($PageId -eq 'graphics') { return 'picture' }
    return 'tests'
}

# Settings changed in Advanced that are not among the Simple page's own controls.
$script:NuSettingsSimpleIds = @('ray_tracing', 'frame_generation', 'display_monitor', 'display_mode', 'resolution', 'language')
function Get-NuSettingsCustomCount($Index) {
    $n = 0
    foreach ($r in @($Index)) {
        if ($r.Kind -eq 'row' -and $r.Changed -and $r.Verdict -notin 'F', 'G' -and $script:NuSettingsSimpleIds -notcontains [string]$r.Id) { $n++ }
    }
    return $n
}
function Get-NuSettingsCustomCountFromModel($Model) {
    if (-not $Model -or -not $Model.AllItems) { return 0 }
    $seen = @{}; $n = 0
    foreach ($it in @($Model.AllItems)) {
        $id = [string]$it.Id
        if (-not $id -or $seen.ContainsKey($id)) { continue }
        $seen[$id] = $true
        if ([string]$it.CurrentId -ieq [string]$it.DefaultId) { continue }
        if ($script:NuSettingsSimpleIds -contains $id) { continue }
        $v = Get-NuSettingsVerdict $id ([bool]$it.RestartNeeded) ''
        if ($v -in 'F', 'G') { continue }
        $n++
    }
    return $n
}

# ---- The index and the search ---------------------------------------------------------------------------------------

# Every row of every tab of today's model, once, and the things of today's launcher that are no rows, as plain tables:
# Id, Kind ('row' or 'extra'), Verdict, How, Item (today's), Name, Old (today's name where ours is another), About, Key, Group,
# WasIn, F1 (the tab of F1), Changed, Low (the name in small letters) and Hay (everything it is found by, in small letters).
# $Model: $script:F1Model or $null. $Table: Read-NativeTable's. Touches no control and reads no file.
function New-NuSettingsIndex($Model, [hashtable]$Table = @{}) {
    $t = Get-NuSettingsVerdicts
    $list = New-Object System.Collections.ArrayList
    $seen = @{}
    $old = Get-NuText 'set.was.settings'
    if ($Model) {
        foreach ($page in @($Model.Pages)) {
            $pageId = [string]$page.Id
            $pageLabel = [string]$page.Label
            foreach ($it in @($page.Items)) {
                $id = [string]$it.Id
                if (-not $id) { continue }
                if ($seen.ContainsKey($id)) {
                    # (The same row on a second tab: it is found by both, and stands under the later one, its own.)
                    $r = $seen[$id]
                    $r.WasIn = "$($r.WasIn), $pageLabel"
                    $r.Hay = "$($r.Hay) $($pageLabel.ToLowerInvariant())"
                    if ($r.Group -notin 'top', 'classic') { $r.Group = $pageId }
                    continue
                }
                $how = if ($Table -and $Table.ContainsKey($id)) { [string]$Table[$id].How } else { '' }
                $verdict = Get-NuSettingsVerdict $id ([bool]$it.RestartNeeded) $how
                $advMode = Test-NuModeOffered
                if ($advMode -and $verdict -eq 'G') { continue }
                $label = [string]$it.Label
                $plain = if ($script:NuEnglish.ContainsKey("set.name.$id")) { Get-NuText "set.name.$id" } else { '' }
                $name = if ($plain) { $plain } else { $label }
                # (Plain loops here and below: this runs for every row, and pipelines would make it slow.)
                $english = ''
                $keys = [string]$it.Key
                if ($it.Spec) {
                    $english = [string]$it.Spec.label_fallback
                    foreach ($k in @($it.Spec.read_keys)) { if ($k -and $keys.IndexOf([string]$k, [StringComparison]::OrdinalIgnoreCase) -lt 0) { $keys = "$keys $k" } }
                }
                $f1 = if ($t.Place.ContainsKey($id)) { [string]$t.Place[$id] } elseif ($verdict -eq 'F') { 'controls' } else { '' }
                $r = @{
                    Id = $id; Kind = 'row'; Verdict = $verdict; How = $how; Item = $it
                    Name = $name; Old = $(if ($plain -and $label -and $label -ne $plain) { $label } else { '' }); About = [string]$it.About
                    Key = [string]$it.Key; Group = $(if ($advMode) { Get-NuSettingsGroup8 $id $pageId } elseif ($verdict -eq 'G') { 'classic' } elseif ($verdict -eq 'S') { 'top' } elseif ($id -in 'mnk_mode', 'env_prompts', 'ds5_icons', 'ps_input', 'pad_vibration', 'xbox_triggers') { 'controller' } else { $pageId })
                    WasIn = "$old > $pageLabel"; F1 = $f1
                    Changed = ([string]$it.CurrentId -ine [string]$it.DefaultId)
                    Low = "$name $label".ToLowerInvariant(); Hay = ''
                }
                $r.Hay = ("$name $label $english $($it.About) $id $($id.Replace('_', ' ')) $keys $old $pageLabel $(if ($f1) { "f1 $(Get-NuSettingsWord "set.f1.$f1")" }) $($t.Also[$id])").ToLowerInvariant()
                $seen[$id] = $r
                [void]$list.Add($r)
            }
        }
    }
    # What today's launcher has beside its rows. Do: what its control does (Invoke-NuSettingsExtra).
    $extras = @(
        @{ Id = 'x_modes'; Text = 'set.x.modes'; Do = 'modes'; Button = 'set.x.modes.go'; Group = 'launcher'; Also = 'mode 1 mode 2 mode 3 mode 4 mode 5 mode 6 mode 7 mode 9 mode 16 series x series s 1440p 1080p frame gen low spec extreme 8 gb cards 6 gb 16 gb ram profile use recommended choose for me' },
        @{ Id = 'x_classic'; Text = 'set.x.classic'; Do = 'classic'; Group = 'classic'; Also = 'classic engine native old version show' },
        @{ Id = 'x_close'; Text = 'set.x.close'; Do = 'close'; Group = 'launcher'; Also = 'close while playing minimize launcher' },
        @{ Id = 'x_prep'; Text = 'set.x.prep'; Do = 'prep'; Button = 'set.x.show'; Group = 'launcher'; Also = 'prepare shaders shader cache prebuild before play ask' },
        @{ Id = 'x_files'; Text = 'set.row.files'; Do = 'files'; Button = 'set.change'; Group = 'launcher'; Also = 'drive disk ssd hdd folder cache shader shaders preload prebuild prepared world textures where move place room space' },
        @{ Id = 'x_face'; Text = 'set.x.face'; Do = 'face'; Button = 'set.open'; Group = 'launcher'; Also = 'old launcher new launcher classic look back before previous design ui' },
        @{ Id = 'x_engine'; Text = 'set.x.engine'; Do = 'engine'; Button = 'set.x.show'; Group = 'classic'; Also = 'engine native classic choose switch radeon' },
        @{ Id = 'x_full'; Text = 'set.x.full'; Do = 'full'; Button = 'set.x.show'; Group = 'launcher'; Also = 'full resolution native resolution 100 dlaa no upscaling' },
        @{ Id = 'x_textures'; Text = 'set.x.textures'; Do = 'textures'; Button = 'set.x.show'; Group = 'launcher'; Also = 'textures ahead prepare textures world models collision delete gb size preload' },
        @{ Id = 'x_oldplay'; Text = 'set.x.oldplay'; Do = 'oldplay'; Button = 'set.x.show'; Group = 'launcher'; Also = 'playthrough profile vram graphics memory free up tips' },
        @{ Id = 'x_oldpc'; Text = 'set.x.oldpc'; Do = 'oldpc'; Button = 'set.x.show'; Group = 'launcher'; Also = 'this pc check system dlss fsr files dlss 5 amd noise remover nvidia shader heap resizable bar 6 gb profile driver' },
        @{ Id = 'x_oldmods'; Text = 'set.x.oldmods'; Do = 'oldmods'; Button = 'set.x.show'; Group = 'classic'; Also = 'mods folder classic mods load mods copy mods camera suite' },
        @{ Id = 'x_oldset'; Text = 'set.x.oldset'; Do = 'oldset'; Button = 'set.x.show'; Group = 'launcher'; Also = 'accent color colour amber white cyan green purple theme old settings page' },
        @{ Id = 'x_file'; Text = 'set.x.file'; Do = 'file'; Button = 'set.x.show'; Group = 'launcher'; Also = 'victory-settings.txt raw file env switches advanced switches paste lines preset profile reset to defaults add change remove' },
        @{ Id = 'x_folder'; Text = 'set.row.folder'; Do = 'folder'; Button = 'set.change'; Group = 'launcher'; Also = 'game folder browse game_dir' },
        # (Support has its place at the foot of Help; here it is only found, by these words.)
        @{ Id = 'x_support'; Text = 'set.x.support'; Do = 'support'; Button = 'set.open'; Group = 'launcher'; Also = 'support donate donation coffee buy me a coffee thank you tip money free' }
    )
    $advMode = Test-NuModeOffered
    foreach ($x in $extras) {
        if ($advMode -and $x.Group -eq 'classic') { continue }
        if ($advMode -and $x.Id -eq 'x_modes') { continue }
        # (A part today's launcher does not show here has nothing to show: the choice of the engine while Classic is hidden, what Classic's PLAY prepares.)
        $part = switch ([string]$x.Do) { 'engine' { Get-OldPart 'EngineBox' } 'prep' { Get-OldPart 'PrebuildPrefBox' } default { $null } }
        if ($part -and "$($part.Visibility)" -ne 'Visible') { continue }
        $name = Get-NuText $x.Text
        $about = if ($script:NuEnglish.ContainsKey("$($x.Text).about")) { Get-NuText "$($x.Text).about" } else { '' }
        $grp = if ($advMode) { Get-NuSettingsGroup8 ([string]$x.Id) '' } else { [string]$x.Group }
        [void]$list.Add(@{
                Id = $x.Id; Kind = 'extra'; Verdict = 'A'; How = ''; Item = $null; Do = $x.Do; Button = [string]$x.Button
                Name = $name; Old = ''; About = $about; Key = ''; Group = $grp; WasIn = $(if ($x.Id -in 'x_files', 'x_face' -or $x.Id -like 'x_old*') { '' } else { $old }); F1 = ''; Changed = $false
                Low = $name.ToLowerInvariant(); Hay = ("$name $about $($x.Also)").ToLowerInvariant()
            })
    }
    return @($list)
}

# The groups of Advanced with how many rows each has: all, the most used, today's tabs in their order, the launcher's own,
# and Classic last.
function Get-NuSettingsGroups($Index, $Model) {
    $n = @{}
    foreach ($r in @($Index)) { $n[[string]$r.Group] = [int]$n[[string]$r.Group] + 1 }
    $out = New-Object System.Collections.ArrayList
    [void]$out.Add(@{ Id = ''; Label = (Get-NuText 'set.group.all'); Count = @($Index).Count })
    if (Test-NuModeOffered) {
        foreach ($gid in $script:NuSettingsGroup8Order) {
            if ($n[$gid]) { [void]$out.Add(@{ Id = $gid; Label = (Get-NuText "set.g8.$gid"); Count = $n[$gid] }) }
        }
        return @($out)
    }
    if ($n['top']) { [void]$out.Add(@{ Id = 'top'; Label = (Get-NuText 'set.group.top'); Count = $n['top'] }) }
    if ($Model) { foreach ($page in @($Model.Pages)) { $id = [string]$page.Id; if ($n[$id] -and $id -notin 'top', 'classic', 'launcher') { [void]$out.Add(@{ Id = $id; Label = [string]$page.Label; Count = $n[$id] }) } } }
    if ($n['launcher']) { [void]$out.Add(@{ Id = 'launcher'; Label = (Get-NuText 'set.group.launcher'); Count = $n['launcher'] }) }
    if ($n['classic']) { [void]$out.Add(@{ Id = 'classic'; Label = (Get-NuText 'set.group.classic'); Count = $n['classic'] }) }
    return @($out)
}

# The rows that match: every word of $Query stands somewhere in what a row is found by. Those with every word in their name
# come first, the others after, each in the order of the index. $Group '' is every group; $Chip 'mine': changed rows only.
# Plain loops over small letters made once: a blink on 400 rows.
function Find-NuSettingsRows($Index, [string]$Query = '', [string]$Group = '', [string]$Chip = 'all') {
    $words = @("$Query".ToLowerInvariant() -split '\s+' | Where-Object { $_ })
    $first = New-Object System.Collections.ArrayList
    $rest = New-Object System.Collections.ArrayList
    $ordinal = [StringComparison]::Ordinal
    foreach ($r in @($Index)) {
        if ($Group -and $r.Group -ne $Group) { continue }
        if ($Chip -eq 'mine' -and -not $r.Changed) { continue }
        $hit = $true; $inName = $words.Count -gt 0
        foreach ($w in $words) {
            if ($r.Hay.IndexOf($w, $ordinal) -lt 0) { $hit = $false; break }
            if ($inName -and $r.Low.IndexOf($w, $ordinal) -lt 0) { $inName = $false }
        }
        if (-not $hit) { continue }
        if ($inName -or ($Group -in 'controller', 'controls' -and -not $words.Count -and $r.Verdict -ne 'F')) { [void]$first.Add($r) } else { [void]$rest.Add($r) }
    }
    return @(@($first) + @($rest))
}

# ---- What the page reads of today's state ---------------------------------------------------------------------------

# Everything the ten rows show, read from today's state. $script:NuSettingsState.Facts, where a test or a shot has put it,
# is taken in its place. Never throws; Ready is false until today's settings model is there.
# Whether the controls are drawn locked. In read-only mode they are, but for a picture (Facts.Draw): that shows the page as
# a player has it. What writes asks ReadOnlyMode itself and refuses there all the same.
function Test-NuSettingsLocked {
    $facts = $script:NuSettingsState.Facts
    return [bool]($script:ReadOnlyMode -and -not ($facts -is [hashtable] -and $facts.Draw))
}
# For a picture: this PC's real settings, with a made-up game folder and look in place of what a test PC has.
function Set-NuSettingsDrawn {
    $st = $script:NuSettingsState
    $st.Facts = $null
    $f = Get-NuSettingsFacts
    $f.Draw = $true; $f.Ready = $true; $f.ReadOnly = $false; $f.CanWish = $true; $f.Wish = 'balanced'; $f.Drive = 'D'; $f.Folder = 'Games'; $f.Found = $true; $f.Pad = $true
    if (Test-NuSettingsFn 'New-NuPlacesSample') { $f.Places = New-NuPlacesSample }
    $st.Facts = $f; $st.Dirty = $true
}

function Get-NuSettingsFacts {
    $st = $script:NuSettingsState
    if ($st.Facts -is [hashtable]) { return $st.Facts }
    $f = @{
        Ready = $false; ReadOnly = [bool]$script:ReadOnlyMode; Model = $script:F1Model
        Wish = ''; CanWish = $false; Rays = $null; RaysOn = $false; Fg = $null; FgOn = $false; Res = $null; DisplayMode = $null; Screen = $null; Lang = $null
        Pad = $false; Drive = ''; Folder = ''; Found = $false; Before = ''
    }
    try { $f.Pad = [bool]($script:Pad -and $script:Pad.Slot -ge 0) } catch { }
    try {
        $dir = if ($script:Readings) { [string]$script:Readings.GameDir } else { '' }
        if ($dir) {
            $f.Found = $true
            $f.Drive = ([string][IO.Path]::GetPathRoot($dir)).TrimEnd('\').TrimEnd(':')
            # (The folder the game's own folder lies in: the game's folder carries the game's name, which is not ours to say.)
            $parent = Split-Path -Path $dir -Parent
            if ($parent -and (Split-Path -Path $parent -Leaf) -and $parent -ne [IO.Path]::GetPathRoot($dir)) { $f.Folder = Split-Path -Path $parent -Leaf }
        }
    } catch { }
    try { if (Test-NuSettingsFn 'Read-LauncherIni') { $f.Wish = [string](Read-LauncherIni $script:SettingsDir)['wish'] } } catch { }
    $f.CanWish = [bool]($script:Readings -and (Test-NuSettingsFn 'Invoke-Ask'))
    $model = $f.Model
    if ($model -and $model.ItemsById) {
        $f.Ready = $true
        $by = $model.ItemsById
        if ($by.ContainsKey('ray_tracing')) {
            $f.Rays = $by['ray_tracing']
            $cur = [string]$f.Rays.CurrentId
            # (Nobody chose: what this PC does by itself, as today's row says it.)
            $f.RaysOn = if ($cur -ieq 'on') { $true } elseif ($cur -ieq 'off') { $false } else { "$($script:F1RtDefault)" -eq 'on' }
        }
        if ($by.ContainsKey('frame_generation')) {
            $f.Fg = $by['frame_generation']
            $cur = [string]$f.Fg.CurrentId
            $byMode = $false
            try { if (Test-NuSettingsFn 'Test-ModeFrameGen') { $byMode = [bool](Test-ModeFrameGen "$($script:Mode)") } } catch { }
            $f.FgOn = if ($cur -ieq 'off') { $false } elseif (-not $cur -or $cur -ieq 'default') { $byMode } else { $true }
        }
        if ($by.ContainsKey('resolution')) { $f.Res = $by['resolution'] }
        if ($by.ContainsKey('display_mode')) { $f.DisplayMode = $by['display_mode'] }
        if ($by.ContainsKey('display_monitor')) { $f.Screen = $by['display_monitor'] }
        if ($by.ContainsKey('language')) { $f.Lang = $by['language'] }
    }
    # (The page Before you play says whether it is remembered, once it can: see notes-settings.md.)
    try { if (Test-NuSettingsFn 'Get-NuBeforeRemembered') { $f.Before = if (Get-NuBeforeRemembered) { 'kept' } else { 'asks' } } } catch { }
    return $f
}

# Intel's XeSS frame generation on this PC, as launcher-native.ps1 sees it (Get-NativeXessState): $null where Native is not
# the engine, the card is not known yet or this version has no such function. Reads files: not at every refresh.
function Get-NuSettingsXess {
    $st = $script:NuSettingsState
    if ($st.Facts -is [hashtable]) { return $st.Facts.Xess }
    if ("$($script:Engine)" -ne 'native' -or -not (Test-NuSettingsFn 'Get-NativeXessState')) { return $null }
    try {
        $card = if (Test-NuSettingsFn 'Get-SixtyGpu') { [string](Get-SixtyGpu) } elseif ($script:Readings) { [string]$script:Readings.GpuName } else { '' }
        if (-not $card) { return $null }
        $menu = Read-VictorySettingsMap (Get-SettingsPath)
        return (Get-NativeXessState $repo $menu (Get-NativePlace $menu $repo) $card $script:NuLang)
    } catch { return $null }
}

# ---- What the page does ---------------------------------------------------------------------------------------------

# One choice of one row, written as today's Settings page writes it. True when it was written.
# $Again: also where the file says so already ("60 fps" holds the row; writing it makes it the player's own).
function Invoke-NuSettingsChoice($Item, [string]$ChoiceId, [switch]$Again) {
    $st = $script:NuSettingsState
    if ($st.Busy) { return $false }
    $st.Dirty = $true
    if ($script:ReadOnlyMode -or -not $Item -or -not (Test-NuSettingsFn 'Invoke-F1SettingChange')) { $st.Shown = ''; $st.ListStamp = ''; return $false }
    if (-not $Again -and [string]$Item.CurrentId -ieq $ChoiceId) { return $false }
    if (-not @($Item.Choices | Where-Object { [string]$_.Id -ieq $ChoiceId }).Count -and -not $Item.Slider) { $st.Shown = ''; $st.ListStamp = ''; return $false }
    Invoke-F1SettingChange $Item $ChoiceId
    Request-NuRefresh 'Settings'
    return $true
}

# The row of the model as it is now (a change makes the model anew).
function Get-NuSettingsItem([string]$Id) {
    $model = $script:F1Model
    if ($script:NuSettingsState.Facts -is [hashtable]) { $model = $script:NuSettingsState.Facts.Model }
    if ($model -and $model.ItemsById -and $model.ItemsById.ContainsKey($Id)) { return $model.ItemsById[$Id] }
    return $null
}

# Look and speed: today's three answers to "What matters more to you?" (Invoke-Ask), shown always.
function Invoke-NuSettingsLook([string]$Wish) {
    $st = $script:NuSettingsState
    if ($st.Busy -or $Wish -notin 'fps', 'balanced', 'picture') { return }
    $st.Dirty = $true; $st.Shown = ''
    if ($script:ReadOnlyMode -or -not (Test-NuSettingsFn 'Invoke-Ask')) { return }
    if ($st.Seen -and [string]$st.Seen.Wish -eq $Wish) { return }
    Invoke-Ask "wish:$Wish"
    Request-NuRefresh 'Settings'
}

# The two switches: ray tracing on or off; extra frames off, or two pictures to a frame (the judge's table, 3 and 4).
function Invoke-NuSettingsSwitch([string]$Id, [bool]$On) {
    $choice = if ($Id -eq 'frame_generation') { if ($On) { '2x' } else { 'off' } } else { if ($On) { 'on' } else { 'off' } }
    [void](Invoke-NuSettingsChoice (Get-NuSettingsItem $Id) $choice -Again:($Id -eq 'ray_tracing' -and (Test-NuSettingsSixtyRays)))
    try { Update-NuSettings } catch { }
}

# A choice in one of the two lists of the ten rows (the screen, the language).
function Invoke-NuSettingsPick([string]$Id, $Box) {
    if ($script:NuSettingsState.Busy -or -not $Box -or $null -eq $Box.SelectedItem) { return }
    [void](Invoke-NuSettingsChoice (Get-NuSettingsItem $Id) ([string]$Box.SelectedItem.Tag))
    try { Update-NuSettings } catch { }
}

# Before you play: "Ask me again" where it is remembered, else the page itself.
function Invoke-NuSettingsBefore {
    $st = $script:NuSettingsState
    $st.Dirty = $true
    if ($st.Seen -and $st.Seen.Before -eq 'kept' -and -not $script:ReadOnlyMode -and (Test-NuSettingsFn 'Clear-NuBeforeRemembered')) {
        Clear-NuBeforeRemembered
        Request-NuRefresh 'Settings'
        return
    }
    Show-NuPage 'Before'
}

# The game folder: today's "Browse..." of the page This PC, pressed. (It is made in code, not in today's XAML, so the quick
# check does not know its name and Invoke-OldClick may not name it: see the wishes in notes-settings.md.)
function Invoke-NuSettingsFolder {
    if ($script:ReadOnlyMode) { return }
    if (-not (Invoke-OldClick 'GameBrowse')) { Set-Status (Get-NuText 'set.folder.cannot') }
    $script:NuSettingsState.Dirty = $true
}

# The one button for Intel's XeSS frame generation. Where its files are here the press is the choice; else the player is
# asked first (launcher-native.ps1's words), and on a yes they are fetched from Intel, off the window's thread.
function Invoke-NuSettingsXess {
    $st = $script:NuSettingsState
    $offer = $st.XessSeen
    if ($script:ReadOnlyMode -or $st.Xess -or -not $offer -or [string]$offer.State -notin 'offer', 'fetch') { return }
    if (-not [string]$offer.Ask) { Complete-NuSettingsXess; return }
    Show-NuAsk -Title ([string]$offer.What) -Text ([string]$offer.Ask) -Buttons @(
        @{ Text = [string]$offer.Button; Accent = $true; Do = { Start-NuSettingsXess } },
        @{ Text = (Get-NuText 'set.no') })
}
function Start-NuSettingsXess {
    $st = $script:NuSettingsState
    if ($script:ReadOnlyMode -or $st.Xess) { return }
    # (Today's own block for it: it loads launcher-native.ps1 on its thread and calls Invoke-NativeXessFetch.)
    $work = $RunXessFetch
    if (-not ($work -is [scriptblock])) { Set-Status (Get-NuText 'set.xess.none'); return }
    $st.Xess = @{ Stop = $false }
    $st.Dirty = $true; $st.Shown = ''
    Start-Background $work @($scripts, $repo, $st.Xess) {
        param($f, $err)
        $s = $script:NuSettingsState
        $s.Xess = $null; $s.Dirty = $true; $s.Shown = ''
        if ($err -or -not $f -or -not $f.Ok) { Set-Status (Get-NuText 'set.xess.failed' @($(if ($err) { "$err" } elseif ($f) { "$($f.Why) $($f.Said)".Trim() } else { '' }))) }
        else { Complete-NuSettingsXess }
        Request-NuRefresh 'Settings'
    }
    try { Update-NuSettings } catch { }
}
# Its files are here: Intel's XeSS is written down as the maker of the extra frames (Set-NativeXessChosen), and today's
# rows read the file again.
function Complete-NuSettingsXess {
    $st = $script:NuSettingsState
    $st.Dirty = $true; $st.Shown = ''
    if ($script:ReadOnlyMode) { return }
    try {
        $path = Get-SettingsPath
        $ok = Set-NativeXessChosen $path (Get-NativePlace (Read-VictorySettingsMap $path) $repo)
        try { Update-SettingsUi } catch { }
        Set-Status (Get-NuText $(if ($ok) { 'set.xess.done' } else { 'set.xess.notyet' }))
    } catch { Set-Status (Get-NuText 'set.xess.failed' @("$($_.Exception.Message)")) }
    Request-NuRefresh 'Settings'
}

# A thing of today's launcher that is no row. The parts of today's page are shown as they are, under the list.
function Invoke-NuSettingsExtra($Rec, $On = $null) {
    $st = $script:NuSettingsState
    if ($st.Busy -or -not $Rec) { return }
    $st.Dirty = $true; $st.ListStamp = ''
    switch ([string]$Rec.Do) {
        'modes' { Show-NuSettingsView 'rows'; return }
        'folder' { Invoke-NuSettingsFolder; return }
        'support' { Show-NuPage 'Help'; if (Test-NuSettingsFn 'Show-NuHelpView') { Show-NuHelpView 'Support' }; return }
        'classic' { if (-not $script:ReadOnlyMode) { [void](Set-OldChecked 'ShowClassicChk' ([bool]$On)) }; $st.IndexStamp = '' }
        'close' { if (-not $script:ReadOnlyMode) { [void](Set-OldChecked 'CloseOnPlayChk' ([bool]$On)) } }
        'files' { Show-NuPlaceAsk; return }
        'face' { Switch-LauncherFace $false; return }
        'prep' { Show-NuSettingsOld 'PrebuildPrefBox' }
        'file' { Show-NuSettingsOld 'AdvancedExpander' }
        'engine' { Show-NuSettingsOld 'EngineBox' }
        'full' { Show-NuSettingsOld 'FullCard' }
        'textures' { Show-NuSettingsOld 'TexturesCard' 'System' }
        'oldplay' { Show-NuSettingsOld 'PagePlay' 'Play' }
        'oldpc' { Show-NuSettingsOld 'PageSystem' 'System' }
        # (Its installed mods: the list of all, which the page Mods has, is laid out whole here and took seven seconds.)
        'oldmods' { [void](Set-OldChecked 'ModsTabInstalled' $true); Show-NuSettingsOld 'PageMods' 'Mods' }
        'oldset' { Show-NuSettingsOld 'PageSettings' 'Settings' }
    }
    Request-NuRefresh 'Settings'
}

# A part of today's window under the list, as it is: one at a time, each in a place of its own. $Page: today's page it belongs to, which
# is brought up to date first. (A part taken out of a whole page that is shown later stays where it is found by its own name.)
function Show-NuSettingsOld([string]$Name, [string]$Page = '') {
    $box = $nu.NuSettingsOldHost
    if (-not $box -or -not (Get-OldPart $Name)) { return }
    if ($Page -and (Test-NuSettingsFn 'Show-Page')) { try { Show-Page $Page } catch { } }
    $at = "NuSettingsOld_$Name"
    if (-not $nu[$at]) {
        $b = New-Object Windows.Controls.Border
        $b.Name = $at
        # (The wheel turns the page and not the old one inside it, which has no room of its own to turn.)
        $b.Add_PreviewMouseWheel({
                param($s, $e)
                if ([Windows.Input.Mouse]::Captured) { return }   # (an open list)
                $nu.NuSettingsScroll.ScrollToVerticalOffset($nu.NuSettingsScroll.VerticalOffset - $e.Delta); $e.Handled = $true
            })
        [void]$box.Children.Add($b)
        $nu[$at] = $b
    }
    foreach ($c in @($box.Children)) { $c.Visibility = if ($c -eq $nu[$at]) { 'Visible' } else { 'Collapsed' } }
    if ($nu[$at].Child -ne (Get-OldPart $Name)) { [void](Move-OldCard $Name $at 0) }
    try {
        $box.UpdateLayout(); $nu[$at].BringIntoView()
        [void]$nu[$at].MoveFocus((New-Object Windows.Input.TraversalRequest([Windows.Input.FocusNavigationDirection]::First)))
    } catch { }
}
function Hide-NuSettingsOld { if ($nu.NuSettingsOldHost) { foreach ($c in @($nu.NuSettingsOldHost.Children)) { $c.Visibility = 'Collapsed' } } }

# "Put these back to recommended": the rows shown that were changed, each to its default, after one question.
function Invoke-NuSettingsReset {
    $st = $script:NuSettingsState
    if ($script:ReadOnlyMode) { return }
    $rows = @($st.Last | Where-Object { $_.Kind -eq 'row' -and $_.Changed -and $_.Verdict -ne 'F' -and $_.How -ne 'always' } | Select-Object -First 12)
    if (-not $rows.Count) { return }
    $st.ResetRows = $rows
    Show-NuAsk -Title (Get-NuText 'set.all.reset.ask' @($rows.Count)) -Text (@($rows | ForEach-Object { $_.Name }) -join ', ') -Buttons @(
        @{ Text = (Get-NuText 'set.all.reset.yes'); Accent = $true; Do = { Complete-NuSettingsReset } },
        @{ Text = (Get-NuText 'set.no') })
}
function Complete-NuSettingsReset {
    $st = $script:NuSettingsState
    foreach ($r in @($st.ResetRows)) {
        $item = Get-NuSettingsItem ([string]$r.Id)
        if ($item) { [void](Invoke-NuSettingsChoice $item ([string]$item.DefaultId)) }
    }
    $st.ResetRows = @()
    try { Update-NuSettings } catch { }
}

# ---- The two views --------------------------------------------------------------------------------------------------

# Which of the two views stands: what is seen of each, the title, the search box's words.
function Set-NuSettingsLayout {
    $st = $script:NuSettingsState
    if (-not $nu.NuSettingsRoot) { return }
    $offered = Test-NuModeOffered
    $modeAdv = $offered -and ((Get-NuMode) -eq 'advanced')
    $all = if ($offered) { $modeAdv } else { $st.View -eq 'all' }
    $inline = $offered -and (-not $modeAdv) -and [bool]"$($st.Query)".Trim()
    $st.Busy = $true
    try {
        $nu.NuSettingsBack.Visibility = if ($all -and -not $offered) { 'Visible' } else { 'Collapsed' }
        $nu.NuSettingsAbout.Visibility = 'Collapsed'
        Set-NuHelpTip $nu.NuSettingsTitle $(if ($all) { Get-NuText 'set.all.about' } else { '' })
        $nu.NuSettingsTitle.Text = Get-NuText $(if ($all) { 'set.all.title' } else { 'set.title' })
        $nu.NuSettingsAllBar.Visibility = if ($all) { 'Visible' } else { 'Collapsed' }
        $nu.NuSettingsGroupsScroll.Visibility = if ($all) { 'Visible' } else { 'Collapsed' }
        $nu.NuSettingsSimpleWrap.Visibility = if ($all -or $inline) { 'Collapsed' } else { 'Visible' }
        $nu.NuSettingsRowsBox.Visibility = if ($all -or $inline) { 'Collapsed' } else { 'Visible' }
        $nu.NuSettingsAllRow.Visibility = if ($offered) { 'Collapsed' } else { 'Visible' }
        $nu.NuSettingsSimpleFoot.Visibility = if ($offered) { 'Visible' } else { 'Collapsed' }
        $nu.NuSettingsAllBox.Visibility = if ($all -or $inline) { 'Visible' } else { 'Collapsed' }
        $nu.NuSettingsInlineBar.Visibility = if ($inline) { 'Visible' } else { 'Collapsed' }
        $want = if ($all -or $inline) { [string]$st.Query } else { '' }
        if ([string]$nu.NuSettingsSearch.Text -cne $want) { $nu.NuSettingsSearch.Text = $want }
        $nu.NuSettingsSearchHint.Visibility = if ($want) { 'Collapsed' } else { 'Visible' }
        $nu.NuSettingsChipAll.IsChecked = ($st.Chip -ne 'mine')
        $nu.NuSettingsChipMine.IsChecked = ($st.Chip -eq 'mine')
    } finally { $st.Busy = $false }
}

# Opens a view: 'rows' the ten rows, 'all' Advanced with $Query typed and $Group chosen.
function Show-NuSettingsView([string]$View, [string]$Query = '', [string]$Group = '') {
    $st = $script:NuSettingsState
    $st.View = if ($View -eq 'all') { 'all' } else { 'rows' }
    if (Test-NuModeOffered) {
        $wantMode = if ($st.View -eq 'all') { 'advanced' } else { 'simple' }
        if ((Get-NuMode) -ne $wantMode) { Set-NuMode $wantMode -NoSave }
        if ($Group -eq 'controller') { $Group = 'controls' }
        if ($Group -eq 'top') { $Group = '' }
    }
    $st.Query = if ($st.View -eq 'all' -or (Test-NuModeOffered)) { $Query } else { '' }
    $st.Group = $Group
    $st.Limit = 24
    $st.Dirty = $true; $st.Shown = ''; $st.ListStamp = ''; $st.GroupsStamp = ''
    Set-NuSettingsLayout
    try { Update-NuSettings } catch { }
    try {
        if ($st.View -eq 'all') { [void]$nu.NuSettingsSearch.Focus(); $nu.NuSettingsSearch.CaretIndex = ([string]$nu.NuSettingsSearch.Text).Length }
        else {
            # (The chosen one of the three: an arrow from there changes the choice.)
            $wish = if ($st.Seen) { [string]$st.Seen.Wish } else { '' }
            $which = if ($wish -eq 'fps') { 'Fps' } elseif ($wish -eq 'picture') { 'Picture' } else { 'Balanced' }
            $to = $nu["NuSettingsLook$which"]
            if ($to -and $to.IsEnabled) { [void]$to.Focus() }
        }
    } catch { }
}

# What is typed into the search box. With the Simple|Advanced switch on, Simple searches inline without flipping mode;
# without the switch, typing opens Advanced as before.
function Set-NuSettingsQuery([string]$Text) {
    $st = $script:NuSettingsState
    if ($st.Busy) { return }
    try { $nu.NuSettingsSearchHint.Visibility = if ($Text) { 'Collapsed' } else { 'Visible' } } catch { }
    if (Test-NuModeOffered -and (Get-NuMode) -ne 'advanced') {
        if ([string]$st.Query -ceq $Text) { return }
        $st.Query = $Text; $st.Group = ''; $st.Chip = 'all'; $st.Limit = 24
        $st.Dirty = $true; $st.ListStamp = ''
        $has = [bool]"$Text".Trim()
        $nu.NuSettingsSimpleWrap.Visibility = if ($has) { 'Collapsed' } else { 'Visible' }
        $nu.NuSettingsRowsBox.Visibility = if ($has) { 'Collapsed' } else { 'Visible' }
        $nu.NuSettingsAllBox.Visibility = if ($has) { 'Visible' } else { 'Collapsed' }
        $nu.NuSettingsInlineBar.Visibility = if ($has) { 'Visible' } else { 'Collapsed' }
        if (-not $has) { return }
        if ($null -eq $st.Index) { try { Update-NuSettings } catch { }; return }
        Request-NuSettingsList
        return
    }
    if ($st.View -ne 'all') {
        if (-not "$Text".Trim()) { return }
        $st.View = 'all'; $st.Query = $Text; $st.Group = ''; $st.Limit = 24
        $st.Dirty = $true; $st.Shown = ''; $st.ListStamp = ''; $st.GroupsStamp = ''
        $st.Busy = $true
        try { Set-NuSettingsLayoutQuiet } finally { $st.Busy = $false }
        # (In the window the picture of Advanced comes first, its rows right behind it: the next letter is not held up.)
        if (Test-NuLive) { $nu.NuSettingsList.Children.Clear(); Request-NuRefresh 'Settings'; return }
        try { Update-NuSettings } catch { }
        return
    }
    if ([string]$st.Query -ceq $Text) { return }
    $st.Query = $Text
    if ("$Text".Trim()) { $st.Group = '' }
    $st.Limit = 24
    $st.GroupsStamp = ''
    Request-NuSettingsList
}
# The layout for Advanced while the player types: everything but the search box itself, which they are typing in.
function Set-NuSettingsLayoutQuiet {
    $nu.NuSettingsBack.Visibility = 'Visible'
    $nu.NuSettingsAbout.Visibility = 'Collapsed'
    Set-NuHelpTip $nu.NuSettingsTitle (Get-NuText 'set.all.about')
    $nu.NuSettingsTitle.Text = Get-NuText 'set.all.title'
    $nu.NuSettingsAllBar.Visibility = 'Visible'
    $nu.NuSettingsGroupsScroll.Visibility = 'Visible'
    $nu.NuSettingsSimpleWrap.Visibility = 'Collapsed'
    $nu.NuSettingsRowsBox.Visibility = 'Collapsed'
    $nu.NuSettingsAllBox.Visibility = 'Visible'
}

# The list is drawn once the keys have rested for 150 ms: each stroke asks, the last one draws.
function Request-NuSettingsList {
    $st = $script:NuSettingsState
    if (-not (Test-NuLive)) { Show-NuSettingsList; return }
    if (-not $st.Typed) {
        $st.Typed = New-Object Windows.Threading.DispatcherTimer
        $st.Typed.Interval = [TimeSpan]::FromMilliseconds(150)
        $st.Typed.Add_Tick({ $script:NuSettingsState.Typed.Stop(); try { Show-NuSettingsList } catch { } })
    }
    $st.Typed.Stop(); $st.Typed.Start()
}

# Back (Esc, B): clears inline Simple search, or leaves Advanced for the ten rows when the switch is off.
function Invoke-NuSettingsBack {
    $st = $script:NuSettingsState
    if (Test-NuModeOffered -and (Get-NuMode) -ne 'advanced' -and "$($st.Query)".Trim()) {
        $st.Query = ''; $nu.NuSettingsSearch.Text = ''; Set-NuSettingsLayout; return $true
    }
    if (-not (Test-NuModeOffered) -and $st.View -eq 'all') { Show-NuSettingsView 'rows'; return $true }
    return $false
}

# ---- The rows of Advanced, made in code ------------------------------------------------------------------------------

function New-NuSettingsText([string]$Text, [string]$Style, [double]$Size = 0) {
    $t = New-Object Windows.Controls.TextBlock
    $s = Get-NuSettingsRes $Style
    if ($s) { $t.Style = $s }
    $t.Text = $Text
    $t.TextWrapping = 'Wrap'
    if ($Size -gt 0) { $t.FontSize = $Size }
    return $t
}

# The control of one row of Advanced: Element (what stands at the right, $null for none), Kind, Control (what holds the value).
function New-NuSettingsControl($Rec) {
    $o = @{ Element = $null; Kind = 'none'; Control = $null }
    $locked = Test-NuSettingsLocked
    if ($Rec.Kind -eq 'extra') {
        if ([string]$Rec.Do -in 'classic', 'close') {
            $tb = New-Object Windows.Controls.Primitives.ToggleButton
            $s = Get-NuSettingsRes 'NuToggle'; if ($s) { $tb.Style = $s }
            $on = [bool]$(if ($Rec.Do -eq 'classic') { Get-OldValue 'ShowClassicChk' } else { Get-OldValue 'CloseOnPlayChk' })
            $tb.IsChecked = $on
            $tb.Content = Get-NuSettingsWord $(if ($on) { 'set.on' } else { 'set.off' })
            $tb.Tag = $Rec; $tb.IsEnabled = -not $locked
            [Windows.Automation.AutomationProperties]::SetName($tb, [string]$Rec.Name)
            $tb.Add_Click({ param($s, $e) Invoke-NuSettingsExtra $s.Tag ([bool]$s.IsChecked); try { Update-NuSettings } catch { } })
            $o.Element = $tb; $o.Kind = 'extra-toggle'; $o.Control = $tb
            return $o
        }
        $b = New-Object Windows.Controls.Button
        $s = Get-NuSettingsRes 'NuBtn'; if ($s) { $b.Style = $s }
        $b.Content = Get-NuSettingsWord $(if ($Rec.Button) { [string]$Rec.Button } else { 'set.open' })
        $b.Tag = $Rec
        $b.IsEnabled = -not ($locked -and $Rec.Do -in 'folder', 'files', 'face')
        $b.Add_Click({ param($s, $e) Invoke-NuSettingsExtra $s.Tag })
        $o.Element = $b; $o.Kind = 'extra-button'; $o.Control = $b
        return $o
    }
    $it = $Rec.Item
    if ($Rec.Verdict -eq 'F') {
        # No control: where it is in the game's own menu.
        $p = New-Object Windows.Controls.WrapPanel
        $p.VerticalAlignment = 'Center'; $p.MaxWidth = 330
        $a = New-NuSettingsText (Get-NuSettingsWord 'set.ingame') 'NuMuted' 13.5
        $a.Margin = New-Object Windows.Thickness(0, 0, 6, 0); $a.VerticalAlignment = 'Center'
        [void]$p.Children.Add($a)
        $key = New-Object Windows.Controls.ContentControl
        $ks = Get-NuSettingsRes 'NuKey'; if ($ks) { $key.Style = $ks }
        $key.Content = 'F1'
        [void]$p.Children.Add($key)
        $tab = if ($Rec.F1) { Get-NuSettingsWord "set.f1.$($Rec.F1)" } else { '' }
        $where = New-NuSettingsText $(if ($tab) { "> $tab" } else { '' }) 'NuMuted' 13.5
        $where.Margin = New-Object Windows.Thickness(6, 0, 0, 0); $where.VerticalAlignment = 'Center'
        [void]$p.Children.Add($where)
        $o.Element = $p; $o.Kind = 'f1'
        return $o
    }
    if (-not $it -or ($Rec.Verdict -eq 'B' -and $Rec.How -eq 'always')) { return $o }
    if ([string]$it.Kind -eq 'toggle') {
        $tb = New-Object Windows.Controls.Primitives.ToggleButton
        $s = Get-NuSettingsRes 'NuToggle'; if ($s) { $tb.Style = $s }
        $tb.Tag = $Rec; $tb.IsEnabled = -not $locked
        [Windows.Automation.AutomationProperties]::SetName($tb, [string]$Rec.Name)
        $tb.Add_Click({ param($s, $e) [void](Invoke-NuSettingsChoice $s.Tag.Item $(if ($s.IsChecked) { 'on' } else { 'off' })); try { Update-NuSettings } catch { } })
        $o.Element = $tb; $o.Kind = 'toggle'; $o.Control = $tb
        Sync-NuSettingsControl $o $Rec
        return $o
    }
    if ($it.Slider -and (Test-NuSettingsFn 'New-F1SliderControl')) {
        # (Today's slider, ready made: it saves by itself, through the same write.)
        try {
            $made = New-F1SliderControl $it
            if ($made -and $made.Box) { $made.Box.IsEnabled = -not $locked; $o.Element = $made.Box; $o.Kind = 'slider'; $o.Control = $made.Slider; return $o }
        } catch { }
    }
    $cb = New-Object Windows.Controls.ComboBox
    $s = Get-NuSettingsRes 'NuCombo'; if ($s) { $cb.Style = $s }
    $cb.MinWidth = 130; $cb.MaxWidth = 330
    $cb.Tag = $Rec; $cb.IsEnabled = -not $locked
    [Windows.Automation.AutomationProperties]::SetName($cb, [string]$Rec.Name)
    foreach ($ch in @($it.Choices)) {
        $cbi = New-Object Windows.Controls.ComboBoxItem
        $cbi.Content = [string]$ch.Label
        $cbi.Tag = [string]$ch.Id
        [void]$cb.Items.Add($cbi)
    }
    $o.Element = $cb; $o.Kind = 'choice'; $o.Control = $cb
    Sync-NuSettingsControl $o $Rec
    $cb.Add_SelectionChanged({
            param($s, $e)
            if ($script:NuSettingsState.Busy -or $null -eq $s.SelectedItem) { return }
            [void](Invoke-NuSettingsChoice $s.Tag.Item ([string]$s.SelectedItem.Tag))
            try { Update-NuSettings } catch { }
        })
    return $o
}

# Puts what a row's control shows to what the row says now, without a change being written.
function Sync-NuSettingsControl($Made, $Rec) {
    if (-not $Made.Control -or $Made.Kind -eq 'slider') { return }   # (today's slider keeps its own row, text and clock in its Tag: with another one there it saved nothing any more)
    $st = $script:NuSettingsState
    $was = [bool]$st.Busy
    $st.Busy = $true
    try {
        $Made.Control.Tag = $Rec
        if ([string]$Rec.Id -eq 'ray_tracing') { $Made.Control.IsEnabled = -not (Test-NuSettingsLocked) -and -not (Test-NuSettingsSixtyRays -Shut) }
        if ($Made.Kind -eq 'toggle') {
            $on = [string]$Rec.Item.CurrentId -ieq 'on'
            $label = @($Rec.Item.Choices | Where-Object { [string]$_.Id -ieq $(if ($on) { 'on' } else { 'off' }) } | ForEach-Object { [string]$_.Label })[0]
            $Made.Control.IsChecked = $on
            $Made.Control.Content = if ($label) { $label } else { Get-NuSettingsWord $(if ($on) { 'set.on' } else { 'set.off' }) }
        } elseif ($Made.Kind -eq 'choice') {
            for ($i = 0; $i -lt $Made.Control.Items.Count; $i++) { if ([string]$Made.Control.Items[$i].Tag -ieq [string]$Rec.Item.CurrentId) { if ($Made.Control.SelectedIndex -ne $i) { $Made.Control.SelectedIndex = $i }; break } }
        } elseif ($Made.Kind -eq 'extra-toggle') {
            $on = [bool]$(if ($Rec.Do -eq 'classic') { Get-OldValue 'ShowClassicChk' } else { Get-OldValue 'CloseOnPlayChk' })
            $Made.Control.IsChecked = $on
            $Made.Control.Content = Get-NuSettingsWord $(if ($on) { 'set.on' } else { 'set.off' })
        }
    } finally { $st.Busy = $was }
}

# What "60 fps" does on this PC (today's Get-SixtyPlanHere and its words), for the rows it sets, its own row, and the page
# before the game. Files are read for it: once for each refresh of the page, kept in the state until then. $null where
# today's launcher has no such plan, without Native, or on a card it is not for. Facts.Sixty: a test's own.
#   Line   what it does here and whether 60 can be expected; where a limit under 60 is set, that is said as well
#   On     it counts at the next start; Here: Plan, Mine (the rows the player changed himself beside it), Model
function Get-NuSettingsSixty {
    $st = $script:NuSettingsState
    if ($st.Facts -is [hashtable] -and $st.Facts.ContainsKey('Sixty')) { return $st.Facts.Sixty }
    if ($st.SixtyRead) { return $st.Sixty }
    $st.SixtyRead = $true; $st.Sixty = $null
    if ("$($script:Engine)" -ne 'native') { return $null }
    foreach ($fn in 'Get-SixtyPlanHere', 'Test-SixtyPlays', 'Get-NativeSixtySaid', 'Get-NativeSixtyRowSaid') { if (-not (Test-NuSettingsFn $fn)) { return $null } }
    try {
        $here = Get-SixtyPlanHere
        if (-not $here -or -not $here.Plan) { return $null }
        $on = [bool](Test-SixtyPlays)
        $limit = ''
        if ($on -and (Test-NuSettingsFn 'Get-NativeUnderSixty')) {
            try {
                $menu = Read-VictorySettingsMap (Get-SettingsPath)
                $under = Get-NativeUnderSixty (Get-SixtyMode) ([int](Get-ScreenHz)) (Get-SixtyCardMB) $menu (Get-NativePlace $menu $repo) ([bool]$here.Plan.Radeon)
                if ($under) { $limit = if ($under.By -eq 'cap') { Get-NuText 'set.sixty.cap' @($under.Fps) } else { Get-NuText 'set.sixty.screen' @($under.Hz, $under.Fps) } }
            } catch { $limit = '' }
        }
        $line = [string](Get-NativeSixtySaid $here.Plan $(if ($on) { $here.Mine } else { @() }) (Get-SixtyLabels) ([bool]$limit) $script:NuLang)
        $st.Sixty = @{ On = $on; Here = $here; Line = ((@($line, $limit) | Where-Object { $_ }) -join ' ') }
    } catch { $st.Sixty = $null }
    return $st.Sixty
}
# The line under one row while "60 fps" counts: that it sets the row, or that the row is the player's own. '' for the others.
function Get-NuSettingsSixtyRow([string]$Id) {
    $x = Get-NuSettingsSixty
    if (-not $x) { return '' }
    if ($Id -eq 'fps60') { return [string]$x.Line }
    if (-not $x.On) { return '' }
    try { return [string](Get-NativeSixtyRowSaid $Id $x.Here.Plan $x.Here.Mine $x.Here.Model $script:NuLang) } catch { return '' }
}
# Whether "60 fps" keeps ray tracing off now though the row may say on; and whether the player may not change that (a Radeon).
function Test-NuSettingsSixtyRays([switch]$Shut) {
    $x = Get-NuSettingsSixty
    if (-not $x -or -not $x.On -or 'rays' -notin @($x.Here.Plan.Sets) -or 'rays' -in @($x.Here.Mine)) { return $false }
    return [bool](-not $Shut -or $x.Here.Plan.Radeon)
}

# What stands beside 3x and more of frame generation (Get-FgManySaid); '' for every other row and choice.
function Get-NuSettingsMany($Item) { if ($Item -and $Item.PSObject.Properties['Many']) { return [string]$Item.Many }; return '' }

# The word under a row on what the program makes of it: what "60 fps" does to it, else today's own (Get-NativeRowNote)
# where it has one.
function Get-NuSettingsNote($Rec) {
    if ($Rec.Kind -ne 'row') { return '' }
    $many = Get-NuSettingsMany $Rec.Item
    $sixty = Get-NuSettingsSixtyRow ([string]$Rec.Id)
    if ($sixty) { return "$sixty $many".Trim() }
    if ($many) { return $many }
    if ($Rec.Verdict -eq 'B') { return (Get-NuSettingsWord $(if ($Rec.How -eq 'always') { 'set.always' } else { 'set.byitself' })) }
    if ($Rec.Verdict -ne 'G') { return '' }
    $table = $script:NuSettingsState.Table
    if ($table -and $table.Count -and "$($script:Engine)" -eq 'native' -and (Test-NuSettingsFn 'Get-NativeRowNote')) {
        try { $note = Get-NativeRowNote $table ([string]$Rec.Id) ([string]$Rec.Item.CurrentId) '' $script:NuLang -HideClassic:(-not $script:ShowClassic); if ($note -and $note.Why) { return [string]$note.Why } } catch { }
    }
    return (Get-NuSettingsWord 'set.classic.only')
}

# $Open: the row is folded open. Folded up it leaves out the one note that stands at so many rows that it says nothing.
function Set-NuSettingsNote($Text, $Rec, [bool]$Open = $true) {
    $say = [string](Get-NuSettingsNote $Rec)
    if (-not $Open -and $say -ceq (Get-NuSettingsWord 'set.byitself')) { $say = '' }
    if ($Text.Text -cne $say) { $Text.Text = $say }
    # (Two sentences that are to be read, also folded up.)
    $Text.TextWrapping = if ($Open -or (Get-NuSettingsMany $Rec.Item)) { 'Wrap' } else { 'NoWrap' }
    $want = if ($say) { 'Visible' } else { 'Collapsed' }
    if ("$($Text.Visibility)" -ne $want) { $Text.Visibility = $want }
}

# The one line a row of Advanced says by itself: the first sentence of what today's row says of it. Where that one only says
# for which cards it is, the second. (The sentences stand in the same order in every language.)
function Get-NuSettingsShort($Rec) {
    $all = @([regex]::Split(([string]$Rec.About).Trim(), '(?<=[.!?])\s+|(?<=\u3002)') | Where-Object { $_ })
    if (-not $all.Count) { return '' }
    $i = if ($all.Count -gt 1 -and $Rec.Item -and [string]$Rec.Item.Id -in 'fps60', 'extra_fps', 'display_monitor') { 1 } else { 0 }
    return [string]$all[$i]
}

# Folds a row of Advanced open or up. The long text is made when it is asked for the first time. Which rows are open is
# kept while the launcher runs.
function Set-NuSettingsOpen($Made, [bool]$On) {
    $st = $script:NuSettingsState
    if (-not ($st.Open -is [hashtable])) { $st.Open = @{} }
    $id = [string]$Made.Rec.Id
    if ($On) { $st.Open[$id] = $true } else { $st.Open.Remove($id) }
    $Made.Open = $On
    if ($On -and -not $Made.Full) {
        $Made.Full = New-NuSettingsText ([string]$Made.Rec.About) 'NuMuted' 13.5
        $Made.Full.Margin = New-Object Windows.Thickness(0, 2, 0, 0)
        $Made.Left.Children.Insert(2, $Made.Full)
    }
    $Made.Short.Visibility = 'Collapsed'
    if ($Made.Full) { $Made.Full.Visibility = if ($On) { 'Visible' } else { 'Collapsed' } }
    $Made.Note.TextWrapping = if ($On) { 'Wrap' } else { 'NoWrap' }
    Set-NuSettingsNote $Made.Note $Made.Rec $On
    # (What it was called before and where it was: also while something is searched, for it may be found by just that.)
    if ($Made.Was) { $Made.Was.Visibility = if ($On -or "$($st.Query)".Trim()) { 'Visible' } else { 'Collapsed' } }
    if ($Made.More) { $Made.More.Content = [string][char]$(if ($On) { 0xE70E } else { 0xE70D }) }
}

# One row of Advanced: its name, one line of what it does, its control, and a small button that folds the rest open: all of
# what it does, where it was and what it was called, the name of its line in the file.
function New-NuSettingsRow($Rec) {
    $row = New-Object Windows.Controls.Border
    $s = Get-NuSettingsRes 'NuRow'; if ($s) { $row.Style = $s }
    $grid = New-Object Windows.Controls.Grid
    $c0 = New-Object Windows.Controls.ColumnDefinition; $c0.Width = New-Object Windows.GridLength(1, [Windows.GridUnitType]::Star)
    $c1 = New-Object Windows.Controls.ColumnDefinition; $c1.Width = [Windows.GridLength]::Auto
    $c2 = New-Object Windows.Controls.ColumnDefinition; $c2.Width = New-Object Windows.GridLength(40)
    [void]$grid.ColumnDefinitions.Add($c0); [void]$grid.ColumnDefinitions.Add($c1); [void]$grid.ColumnDefinitions.Add($c2)
    $grid.Margin = New-Object Windows.Thickness(0, 0, -12, 0)
    $left = New-Object Windows.Controls.StackPanel
    $left.VerticalAlignment = 'Center'; $left.Margin = New-Object Windows.Thickness($(if ($Rec.Under) { 28 } else { 0 }), 0, 16, 0)
    $name = New-NuSettingsText ([string]$Rec.Name) 'NuBody'
    $name.FontWeight = 'SemiBold'
    [void]$left.Children.Add($name)
    $line = New-NuSettingsText (Get-NuSettingsShort $Rec) 'NuMuted' 13.5
    $line.TextWrapping = 'NoWrap'; $line.TextTrimming = 'CharacterEllipsis'
    [void]$left.Children.Add($line)
    $note = New-NuSettingsText '' 'NuMuted' 13.5
    $note.TextTrimming = 'CharacterEllipsis'
    [void]$left.Children.Add($note)
    $was = $null
    $small = @()
    if ($Rec.Old) { $small += (Get-NuSettingsWord 'set.oldname').Replace('{0}', [string]$Rec.Old) }
    if ($Rec.WasIn) { $small += (Get-NuSettingsWord 'set.was').Replace('{0}', [string]$Rec.WasIn) }
    if ($Rec.Key) { $small += [string]$Rec.Key }
    if ($small.Count) { $was = New-NuSettingsText ($small -join '   ') 'NuMuted' 12.5; $was.Margin = New-Object Windows.Thickness(0, 2, 0, 0); [void]$left.Children.Add($was) }
    [void]$grid.Children.Add($left)
    $made = New-NuSettingsControl $Rec
    if ($made.Element) {
        $made.Element.VerticalAlignment = 'Center'
        [Windows.Controls.Grid]::SetColumn($made.Element, 1)
        [void]$grid.Children.Add($made.Element)
    }
    if ($Rec.Verdict -eq 'G') { $left.Opacity = 0.7 }
    $row.Child = $grid
    $tip = ([string]$Rec.About).Trim()
    if ($tip) {
        Set-NuHelpTip $row $tip
        if ($made.Control) { Set-NuHelpTip $made.Control $tip }
    }
    $o = @{ Rec = $Rec; Row = $row; Kind = $made.Kind; Control = $made.Control; Note = $note; Left = $left; Short = $line; Full = $null; Was = $was; More = $null; Open = $false }
    # (Nothing to fold where there is neither an old name, a key nor an explanation.)
    if ($Rec.Old -or $Rec.Key -or $tip) {
        $b = New-Object Windows.Controls.Button
        $s = Get-NuSettingsRes 'NuBtnGhost'; if ($s) { $b.Style = $s }
        $s = Get-NuSettingsRes 'NuTextMuted'; if ($s) { $b.Foreground = $s }
        $b.FontFamily = New-Object Windows.Media.FontFamily('Segoe MDL2 Assets'); $b.FontSize = 12
        $b.Padding = New-Object Windows.Thickness(0); $b.Width = 32; $b.MinHeight = 32; $b.Height = 32; $b.HorizontalAlignment = 'Right'; $b.VerticalAlignment = 'Center'
        $more = Get-NuSettingsWord 'mods.details'   # (a word every language has)
        $b.ToolTip = $more; [Windows.Automation.AutomationProperties]::SetName($b, "$($Rec.Name): $more")
        $b.Tag = $o
        $b.Add_Click({ param($s, $e) Set-NuSettingsOpen $s.Tag (-not $s.Tag.Open) })
        [Windows.Controls.Grid]::SetColumn($b, 2)
        [void]$grid.Children.Add($b)
        $o.More = $b
        # (By mouse the words do it too.)
        $left.Background = 'Transparent'; $left.Cursor = 'Hand'; $left.Tag = $o
        $left.Add_MouseLeftButtonUp({ param($s, $e) Set-NuSettingsOpen $s.Tag (-not $s.Tag.Open) })
    }
    Set-NuSettingsOpen $o ([bool]($script:NuSettingsState.Open -is [hashtable] -and $script:NuSettingsState.Open[[string]$Rec.Id]))
    return $o
}

# The groups at the left, made anew when their names or numbers change.
function Show-NuSettingsGroups {
    $st = $script:NuSettingsState
    if (-not $nu.NuSettingsGroups) { return }
    $groups = @($st.Groups)
    $stamp = "$($script:NuLang)|" + (@($groups | ForEach-Object { "$($_.Id)=$($_.Label)=$($_.Count)" }) -join '|')
    $st.Busy = $true
    try {
        if ($stamp -ne $st.GroupsStamp -or $nu.NuSettingsGroups.Children.Count -ne $groups.Count) {
            $st.GroupsStamp = $stamp
            $nu.NuSettingsGroups.Children.Clear()
            $style = Get-NuSettingsRes 'NuChoice'
            foreach ($g in $groups) {
                $b = New-Object Windows.Controls.RadioButton
                if ($style) { $b.Style = $style }
                $b.GroupName = 'NuSettingsGroup'
                $b.Content = "$($g.Label)   $($g.Count)"
                $b.Tag = [string]$g.Id
                $b.HorizontalContentAlignment = 'Left'
                $b.Background = 'Transparent'; $b.BorderBrush = 'Transparent'   # (a list, not eight buttons: only the chosen one has a box)
                $b.Margin = New-Object Windows.Thickness(0, 0, 0, 2)
                $b.Add_Checked({
                        param($s, $e)
                        $state = $script:NuSettingsState
                        if ($state.Busy) { return }
                        $state.Group = [string]$s.Tag; $state.Limit = 24
                        Show-NuSettingsList
                    })
                [void]$nu.NuSettingsGroups.Children.Add($b)
            }
        }
        foreach ($b in @($nu.NuSettingsGroups.Children)) { $on = ([string]$b.Tag -eq [string]$st.Group); if ([bool]$b.IsChecked -ne $on) { $b.IsChecked = $on } }
    } finally { $st.Busy = $false }
}

# "Extra fps" stands on its own. While "60 fps" is on it stands right under that, set in, and not a second time further down.
function Add-NuSettingsSub($Found) {
    $out = New-Object System.Collections.ArrayList
    $set = $false
    foreach ($r in @($Found)) {
        if ($set -and [string]$r.Id -eq 'extra_fps') { continue }
        [void]$out.Add($r)
        if ([string]$r.Id -ne 'fps60' -or $r.Kind -ne 'row' -or [string]$r.Item.CurrentId -ine 'on') { continue }
        $x = @($script:NuSettingsState.Index | Where-Object { $_.Kind -eq 'row' -and $_.Id -eq 'extra_fps' })[0]
        if ($x) { $y = $x.Clone(); $y.Id = 'extra_fps_under'; $y.Under = $true; [void]$out.Add($y); $set = $true }
    }
    # (Where it was found before "60 fps" it goes as well.)
    if ($set) { for ($i = $out.Count - 1; $i -ge 0; $i--) { if ([string]$out[$i].Id -eq 'extra_fps') { $out.RemoveAt($i) } } }
    return $out.ToArray()
}

# Draws the first $Take rows of $Found. A row that was drawn before is taken again and set to what it says now; the others are
# made: as many as 30 ms allow at once, the rest in pieces behind the picture, so that the window answers in between.
function Start-NuSettingsRows($Found, [int]$Take) {
    $st = $script:NuSettingsState
    # (Rows drawn of another index, in another language or size say something else.)
    $kind = "$($script:NuLang)|$($script:NuSmall)|$([bool]$script:ReadOnlyMode)|$($st.IndexShape)"
    if ($kind -cne [string]$st.MadeOf -or -not ($st.Made -is [hashtable])) { $st.MadeOf = $kind; $st.Made = @{} }
    $nu.NuSettingsList.Children.Clear()
    $st.Rows = @()
    $st.Fill = @{ Found = $Found; Take = $Take; At = 0; Rows = (New-Object System.Collections.ArrayList); Again = $false; Root = $nu.NuSettingsList }
    Step-NuSettingsRows
}
function Step-NuSettingsRows {
    $st = $script:NuSettingsState
    $w = $st.Fill
    if (-not $w -or -not [object]::ReferenceEquals($w.Root, $nu.NuSettingsList)) { return }
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $live = Test-NuLive
    while ($w.At -lt $w.Take) {
        $rec = $w.Found[$w.At]
        $id = [string]$rec.Id
        # (With other choices than it was made with, a file fetched meanwhile, a row is made anew.)
        $r = $st.Made[$id]; $many = if ($rec.Item) { @($rec.Item.Choices).Count } else { 0 }
        if ($r -and [int]$r.Many -ne $many) { $r = $null }
        # (Today's slider saves by itself and is not set from here: one whose row was changed elsewhere is made anew.)
        if ($r -and ([bool]$rec.Under -or ($r.Kind -eq 'slider' -and [string]$r.Cur -cne [string]$rec.Item.CurrentId))) { $r = $null }
        if ($r) {
            $r.Rec = $rec
            Sync-NuSettingsControl $r $rec
            # (Folded as it was left; what it was called before is shown while something is searched.)
            Set-NuSettingsOpen $r ([bool]($st.Open -is [hashtable] -and $st.Open[$id]))
        } else {
            if ($live -and $clock.ElapsedMilliseconds -ge 30) { if (Start-NuSoon { Step-NuSettingsRows }) { return } else { $live = $false } }
            $r = New-NuSettingsRow $rec
            $r.Cur = if ($rec.Item) { [string]$rec.Item.CurrentId } else { '' }; $r.Many = $many
            $st.Made[$id] = $r
        }
        # (The last row has no line: the card's own edge is under it.)
        $r.Row.BorderThickness = New-Object Windows.Thickness(0, 0, 0, $(if ($w.At -eq $w.Take - 1) { 0 } else { 1 }))
        [void]$w.Root.Children.Add($r.Row)
        [void]$w.Rows.Add($r)
        $w.At++
    }
    $st.Rows = $w.Rows.ToArray()
    $st.Fill = $null
    if ($w.Again) { for ($i = 0; $i -lt $w.Take; $i++) { $st.Rows[$i].Rec = $w.Found[$i]; Sync-NuSettingsControl $st.Rows[$i] $w.Found[$i]; if ($st.Rows[$i].Note) { Set-NuSettingsNote $st.Rows[$i].Note $w.Found[$i] $st.Rows[$i].Open } } }
}

# Draws the list of Advanced: what the search, the group and the chip leave, the first $st.Limit of it. Where the same rows
# stand as before, their controls are only set to what the rows say now (a hand on a control keeps it).
function Show-NuSettingsList {
    $st = $script:NuSettingsState
    if (-not $nu.NuSettingsList) { return }
    $index = @($st.Index)
    $found = @(Find-NuSettingsRows $index ([string]$st.Query) ([string]$st.Group) ([string]$st.Chip))
    $st.Last = $found
    $hits = $found.Count
    $found = @(Add-NuSettingsSub $found)
    $take = [Math]::Min($found.Count, [int]$st.Limit)
    $ids = @(for ($i = 0; $i -lt $take; $i++) { [string]$found[$i].Id }) -join ' '
    $stamp = "$($script:NuLang)|$($script:NuSmall)|$([bool]$script:ReadOnlyMode)|$([bool]"$($st.Query)".Trim())|$ids"
    if ($st.Fill -and $stamp -eq $st.ListStamp) {
        # (Still being drawn: the rows that are to come are drawn from what is found now.)
        $st.Fill.Found = $found; $st.Fill.Again = $true
    } elseif ($stamp -eq $st.ListStamp -and @($st.Rows).Count -eq $take) {
        for ($i = 0; $i -lt $take; $i++) { $st.Rows[$i].Rec = $found[$i]; Sync-NuSettingsControl $st.Rows[$i] $found[$i]; if ($st.Rows[$i].Note) { Set-NuSettingsNote $st.Rows[$i].Note $found[$i] $st.Rows[$i].Open } }
    } else {
        $st.ListStamp = $stamp
        if ($ids -cne [string]$st.OldIds) { $st.OldIds = $ids; Hide-NuSettingsOld }   # (another list: what stood under the last one goes)
        $st.Painted = [int]$st.Painted + 1
        Start-NuSettingsRows $found $take
    }
    $nu.NuSettingsCount.Text = Get-NuText 'set.count' @($hits, $index.Count)
    if ($nu.NuSettingsInlineText) { $nu.NuSettingsInlineText.Text = Get-NuText 'set.search.inline' @($hits) }
    $nu.NuSettingsListBox.Visibility = if ($take) { 'Visible' } else { 'Collapsed' }
    $nu.NuSettingsEmpty.Visibility = if ($found.Count) { 'Collapsed' } else { 'Visible' }
    $nu.NuSettingsMore.Visibility = if ($found.Count -gt $take) { 'Visible' } else { 'Collapsed' }
    $back = @($found | Where-Object { $_.Kind -eq 'row' -and $_.Changed -and $_.Verdict -ne 'F' -and $_.How -ne 'always' }).Count
    $nu.NuSettingsResetShown.Visibility = if ($back -and -not $script:ReadOnlyMode -and ("$($st.Query)".Trim() -or $st.Chip -eq 'mine')) { 'Visible' } else { 'Collapsed' }
    Show-NuSettingsGroups
}

# Made ahead while the window has nothing else to do (the frame's Invoke-NuWhenIdle): the list of every setting that
# Advanced searches, and the table of what only Classic had, so that opening Advanced the first time only has to draw
# its first rows (it took 84 to 98 ms, more than a blink; the list was half of that). True when there is nothing more
# to do; false where today's settings are not read yet, and it is asked again. What it leaves is exactly what
# Update-NuSettings would have made, so that Update finds it and makes nothing twice.
function Step-NuSettingsAhead {
    $st = $script:NuSettingsState
    if (-not $nu.NuSettingsRoot -or $null -ne $st.Index) { return $true }
    $f = Get-NuSettingsFacts
    $model = if ($f) { $f.Model } else { $null }
    if (-not $model) { return $false }
    if ($null -eq $st.Table) { $st.Table = @{}; try { if (Test-NuSettingsFn 'Read-NativeTable') { $st.Table = Read-NativeTable $repo } } catch { $st.Table = @{} } }
    $sb = New-Object Text.StringBuilder
    [void]$sb.Append([string]$model.LocaleTag); foreach ($it in @($model.AllItems)) { [void]$sb.Append('|').Append([string]$it.CurrentId) }
    $st.IndexShape = "$($script:NuLang)|$(Test-NuModeOffered)|$([bool]$script:ShowClassic)|$($script:Engine)|$($model.LocaleTag)|$(@($model.AllItems).Count)"
    $st.IndexStamp = "$($script:NuLang)|$([bool]$script:ShowClassic)|$($script:Engine)|$($sb.ToString())"
    $st.Index = New-NuSettingsIndex $model $st.Table
    $st.Groups = Get-NuSettingsGroups $st.Index $model
    return $true
}
function Start-NuSettingsAhead {
    $script:NuSettingsState.AheadTries = 40
    if (-not (Test-NuSettingsFn 'Invoke-NuWhenIdle')) { return }
    $piece = {
        $st = $script:NuSettingsState
        $st.AheadTries = [int]$st.AheadTries - 1
        $done = $true
        try { $done = [bool](Step-NuSettingsAhead) } catch { $done = $true }
        if (-not $done -and $st.AheadTries -gt 0) { Invoke-NuWhenIdle $script:NuSettingsState.AheadPiece }
    }
    $script:NuSettingsState.AheadPiece = $piece
    Invoke-NuWhenIdle $piece
}

# The control that has the focus when the page opens: the first of the ten rows; in Advanced its search (spec, 8 and 9).
function Get-NuSettingsFocus {
    if ($script:NuSettingsState.View -eq 'all') { return $nu.NuSettingsSearch }
    return $nu.NuSettingsLookRow
}

# ---- The four functions of a page -----------------------------------------------------------------------------------

function Connect-NuSettings {
    $st = $script:NuSettingsState
    $st.Index = $null; $st.IndexShape = ''; $st.Made = @{}; $st.Fill = $null; $st.Look = ''
    Start-NuSettingsAhead
    # (The face was built anew: nothing of the old one is shown any more.)
    $st.Shown = ''; $st.ListStamp = ''; $st.GroupsStamp = ''; $st.Rows = @(); $st.Dirty = $true; $st.ScreenStamp = ''; $st.ResStamp = ''; $st.ModeStamp = ''; $st.LangStamp = ''; $st.IndexStamp = ''; $st.Res = @{}; $st.Words = $null
    foreach ($w in 'Fps', 'Balanced', 'Picture') {
        $b = $nu["NuSettingsLook$w"]
        $b.Tag = $w.ToLowerInvariant()
        $b.Add_Checked({ param($s, $e) Invoke-NuSettingsLook ([string]$s.Tag) })
    }
    $nu.NuSettingsRaysSwitch.Add_Click({ param($s, $e) if (-not $script:NuSettingsState.Busy) { Invoke-NuSettingsSwitch 'ray_tracing' ([bool]$s.IsChecked) } })
    $nu.NuSettingsFgSwitch.Add_Click({ param($s, $e) if (-not $script:NuSettingsState.Busy) { Invoke-NuSettingsSwitch 'frame_generation' ([bool]$s.IsChecked) } })
    $nu.NuSettingsXessBtn.Add_Click({ Invoke-NuSettingsXess })
    $nu.NuSettingsBeforeBtn.Add_Click({ Invoke-NuSettingsBefore })
    $nu.NuSettingsResBox.Add_SelectionChanged({ param($s, $e) Invoke-NuSettingsPick 'resolution' $s })
    $nu.NuSettingsModeBox.Add_SelectionChanged({ param($s, $e) Invoke-NuSettingsPick 'display_mode' $s })
    $nu.NuSettingsScreenBox.Add_SelectionChanged({ param($s, $e) Invoke-NuSettingsPick 'display_monitor' $s })
    $nu.NuSettingsLangBox.Add_SelectionChanged({ param($s, $e) Invoke-NuSettingsPick 'language' $s })
    # (Open / Import goes straight to Help's Saves view without firing a backup; Back up now copies as before.)
    $nu.NuSettingsSavesOpenBtn.Add_Click({ Show-NuPage 'Help'; if (Test-NuSettingsFn 'Show-NuHelpView') { Show-NuHelpView 'Saves' } })
    $nu.NuSettingsSavesBtn.Add_Click({ Show-NuPage 'Help'; if (Test-NuSettingsFn 'Start-NuHelpBackup') { Start-NuHelpBackup } })
    $nu.NuSettingsKeysBtn.Add_Click({ if (Test-NuModeOffered) { Set-NuMode 'advanced'; Show-NuSettingsView 'all' '' 'controls' } else { Show-NuSettingsView 'all' '' 'controller' } })
    $nu.NuSettingsFolderBtn.Add_Click({ Invoke-NuSettingsFolder })
    $nu.NuSettingsFilesBtn.Add_Click({ if (-not $script:ReadOnlyMode -and (Test-NuSettingsFn 'Show-NuPlaceAsk')) { Show-NuPlaceAsk } })
    $nu.NuSettingsAllBtn.Add_Click({ Show-NuSettingsView 'all' '' 'top' })
    $nu.NuSettingsSimpleAdvBtn.Add_Click({ Set-NuMode 'advanced' })
    $nu.NuSettingsCustomBtn.Add_Click({
            $script:NuSettingsState.Chip = 'mine'
            $script:NuSettingsState.Group = ''
            $script:NuSettingsState.Query = ''
            Set-NuMode 'advanced'
            Show-NuSettingsView 'all' '' ''
        })
    $nu.NuSettingsInlineClear.Add_Click({ $script:NuSettingsState.Query = ''; $nu.NuSettingsSearch.Text = ''; Set-NuSettingsLayout })
    $nu.NuSettingsBack.Add_Click({ Show-NuSettingsView 'rows' })
    $nu.NuSettingsSearch.Add_TextChanged({ param($s, $e) Set-NuSettingsQuery ([string]$s.Text) })
    $nu.NuSettingsChipAll.Add_Checked({ $state = $script:NuSettingsState; if (-not $state.Busy) { $state.Chip = 'all'; $state.Limit = 24; Show-NuSettingsList } })
    $nu.NuSettingsChipMine.Add_Checked({ $state = $script:NuSettingsState; if (-not $state.Busy) { $state.Chip = 'mine'; $state.Limit = 24; Show-NuSettingsList } })
    $nu.NuSettingsMore.Add_Click({ $state = $script:NuSettingsState; $state.Limit = [int]$state.Limit + 24; Show-NuSettingsList })
    $nu.NuSettingsResetShown.Add_Click({ Invoke-NuSettingsReset })
    foreach ($pair in @(
            @('NuSettingsLookRow', 'set.row.look.line'),
            @('NuSettingsRaysRow', 'set.row.rays.line'),
            @('NuSettingsFgRow', 'set.row.fg.line'),
            @('NuSettingsBeforeRow', 'set.row.before.line'),
            @('NuSettingsScreenRow', 'set.row.screen.line'),
            @('NuSettingsResBox', 'set.row.screen.line'),
            @('NuSettingsModeBox', 'set.row.screen.line'),
            @('NuSettingsScreenBox', 'set.row.screen.line'),
            @('NuSettingsLangRow', 'set.row.lang.line'),
            @('NuSettingsSavesRow', 'set.row.saves.line'),
            @('NuSettingsSavesOpenBtn', 'set.row.saves.line'),
            @('NuSettingsAllRow', 'set.row.all.line')
        )) { Set-NuHelpTip $nu[$pair[0]] (Get-NuText $pair[1]) }
    Set-NuSettingsLayout
}

# Fills one of the two lists of the ten rows from today's row, when its choices or its language are others.
function Set-NuSettingsBox($Box, $Item, [string]$StampName) {
    $st = $script:NuSettingsState
    if (-not $Item) { $Box.IsEnabled = $false; return }
    $stamp = "$($script:NuLang)|" + (@($Item.Choices | ForEach-Object { "$($_.Id)=$($_.Label)" }) -join '|')
    if ($stamp -ne [string]$st[$StampName] -or $Box.Items.Count -ne @($Item.Choices).Count) {
        $st[$StampName] = $stamp
        $Box.Items.Clear()
        foreach ($ch in @($Item.Choices)) {
            $cbi = New-Object Windows.Controls.ComboBoxItem
            $cbi.Content = [string]$ch.Label
            $cbi.Tag = [string]$ch.Id
            [void]$Box.Items.Add($cbi)
        }
    }
    for ($i = 0; $i -lt $Box.Items.Count; $i++) { if ([string]$Box.Items[$i].Tag -ieq [string]$Item.CurrentId) { if ($Box.SelectedIndex -ne $i) { $Box.SelectedIndex = $i }; break } }
    $Box.IsEnabled = -not (Test-NuSettingsLocked)
}

# What this page goes by, for next to nothing. '' in a test and while the settings are not read yet: then each look is a whole one.
function Get-NuSettingsLook {
    $st = $script:NuSettingsState
    if ($st.Facts -is [hashtable] -or -not $script:F1Model -or -not $script:Readings) { return '' }
    $base = Get-NuLookStamp
    if (-not $base) { return '' }
    $pad = [bool]($script:Pad -and $script:Pad.Slot -ge 0)
    $works = [bool]($null -ne $script:TxJob -and -not $script:TxJob.Exited)
    return "$base|$pad|$works|$([bool]$script:ShowClassic)|$([bool]$st.Xess)|$($st.View)|$($script:F1RtDefault)|$(Get-NuRef $script:NuPlacesState.Drives)"
}

function Update-NuSettings {
    $st = $script:NuSettingsState
    if (-not $nu.NuSettingsRoot) { return }
    $st.Beat = ([int]$st.Beat + 1) % 100000
    if ($st.View -eq 'all') { Set-NuHints @(@{ Pad = 'A'; Text = 'set.hint.press' }, @{ Pad = 'B'; Text = 'set.hint.back' }) } else { Set-NuHints @(@{ Pad = 'A'; Text = 'set.hint.press' }) }
    # Today's state is read again when something was done here, and every two seconds; in between nothing is touched.
    if (-not $st.Dirty -and $st.Seen -and ($st.Beat % 5) -ne 0) { return }
    # (And then only where something it goes by has changed: see Get-NuLookStamp.)
    $look = Get-NuSettingsLook
    if (-not $st.Dirty -and $look -and $look -ceq [string]$st.Look) { return }
    $was = [bool]$st.Dirty
    $st.Dirty = $false
    if (-not ($st.Facts -is [hashtable])) {
        # (The F1 menu may have saved while the game ran: today's own look at the file, which does nothing while it is the same.)
        try { if ($script:F1Schema -and (Test-NuSettingsFn 'Update-SettingsUi')) { Update-SettingsUi -IfChanged } } catch { }
    }
    $st.SixtyRead = $false
    $f = Get-NuSettingsFacts
    $st.Seen = $f
    $sixty = Get-NuSettingsSixty
    $sixtyRays = Get-NuSettingsSixtyRow 'ray_tracing'
    $sixtyOff = Test-NuSettingsSixtyRays; $sixtyShut = Test-NuSettingsSixtyRays -Shut
    $sixtyStamp = "$sixtyRays/$sixtyOff/$sixtyShut/$(if ($sixty) { "$($sixty.On)/$($sixty.Line)/$(@($sixty.Here.Mine) -join '+')" })"
    if ($was -or -not $st.XessAt -or ($st.Beat % 15) -eq 0) { $st.XessSeen = Get-NuSettingsXess; $st.XessAt = 1 }
    $x = $st.XessSeen
    $model = $f.Model
    $sb = New-Object Text.StringBuilder
    if ($model) { [void]$sb.Append([string]$model.LocaleTag); foreach ($it in @($model.AllItems)) { [void]$sb.Append('|').Append([string]$it.CurrentId) } }
    [void]$sb.Append('|').Append($sixtyStamp)
    $modelStamp = $sb.ToString()
    $places = if ($f.Places) { $f.Places } elseif (Test-NuSettingsFn 'Get-NuPlaces') { Get-NuPlaces } else { $null }
    $placesStamp = if ($places) { "$($places.Shaders.Line)/$($places.Shaders.CanChange)/$($places.World.Line)/$($places.World.CanChange)" } else { '' }
    $xStamp = if ($x) { "$($x.State)/$($x.Button)/$([bool]$st.Xess)" } else { "-/$([bool]$st.Xess)" }
    $offered = Test-NuModeOffered; $curMode = Get-NuMode
    if ($offered) { $st.View = if ($curMode -eq 'advanced') { 'all' } else { 'rows' }; Set-NuSettingsLayout }
    $stamp = "$($script:NuLang)|$($script:NuSmall)|$offered|$curMode|$($st.View)|$($f.Ready)|$($f.ReadOnly)|$($f.Wish)|$($f.CanWish)|$($f.RaysOn)|$($f.FgOn)|$(Get-NuSettingsMany $f.Fg)|$($f.Pad)|$($f.Drive)|$($f.Folder)|$($f.Found)|$($f.Before)|$placesStamp|$xStamp|$modelStamp"
    if ($stamp -ne $st.Shown) {
        $st.Shown = $stamp
        $st.Painted = [int]$st.Painted + 1
        $st.Busy = $true
        try {
            $can = $f.Ready -and -not $f.ReadOnly
            # Look and speed (state only when still waiting; explanation lives in the shared help card).
            $nu.NuSettingsLookLine.Text = if ($f.Ready -or $f.CanWish) { '' } else { Get-NuText 'set.wait' }
            $nu.NuSettingsLookLine.Visibility = if ($f.Ready -or $f.CanWish) { 'Collapsed' } else { 'Visible' }
            foreach ($w in 'Fps', 'Balanced', 'Picture') {
                $b = $nu["NuSettingsLook$w"]
                $b.IsChecked = ([string]$f.Wish -eq $w.ToLowerInvariant())
                $b.IsEnabled = [bool]($f.CanWish -and -not $f.ReadOnly)
            }
            # The two switches (only state/warnings show inline; explanations live in the shared help card).
            $nu.NuSettingsRaysLine.Text = $sixtyRays
            $nu.NuSettingsRaysLine.Visibility = if ($sixtyRays) { 'Visible' } else { 'Collapsed' }
            $many = if ($f.FgOn) { Get-NuSettingsMany $f.Fg } else { '' }
            $nu.NuSettingsFgLine.Text = $many
            $nu.NuSettingsFgLine.Visibility = if ($many) { 'Visible' } else { 'Collapsed' }
            foreach ($pair in @(@('Rays', $f.Rays, ($f.RaysOn -and -not $sixtyOff)), @('Fg', $f.Fg, $f.FgOn))) {
                $sw = $nu["NuSettings$($pair[0])Switch"]
                $sw.IsChecked = [bool]$pair[2]
                $sw.Content = Get-NuText $(if ($pair[2]) { 'set.on' } else { 'set.off' })
                $sw.IsEnabled = [bool]($can -and $pair[1] -and -not ($pair[0] -eq 'Rays' -and $sixtyShut))
            }
            # Intel's XeSS: one button, where launcher-native.ps1 offers one.
            $offer = [bool]($x -and [string]$x.State -in 'offer', 'fetch' -and [string]$x.Button)
            $nu.NuSettingsXessBtn.Visibility = if ($offer -or $st.Xess) { 'Visible' } else { 'Collapsed' }
            $nu.NuSettingsXessBtn.Content = if ($st.Xess) { Get-NuText 'set.xess.busy' } elseif ($offer) { [string]$x.Button } else { '' }
            $nu.NuSettingsXessBtn.IsEnabled = [bool]($offer -and -not $st.Xess -and -not $f.ReadOnly)
            # Before you play (state only inline).
            $beforeLine = if ($f.Before -eq 'kept') { Get-NuText 'set.before.kept' } elseif ($f.Before -eq 'asks') { Get-NuText 'set.before.asks' } else { '' }
            $nu.NuSettingsBeforeLine.Text = $beforeLine
            $nu.NuSettingsBeforeLine.Visibility = if ($beforeLine) { 'Visible' } else { 'Collapsed' }
            $nu.NuSettingsBeforeBtn.Content = Get-NuText $(if ($f.Before -eq 'kept') { 'set.before.again' } else { 'set.open' })
            # Screen (picture size, window mode, monitor) and language.
            $nu.NuSettingsScreenRow.Visibility = if ($f.Res -or $f.DisplayMode -or $f.Screen -or -not $f.Ready) { 'Visible' } else { 'Collapsed' }
            $resVis = if ($f.Res) { 'Visible' } else { 'Collapsed' }
            $modeVis = if ($f.DisplayMode) { 'Visible' } else { 'Collapsed' }
            $scrVis = if ($f.Screen -or -not $f.Ready) { 'Visible' } else { 'Collapsed' }
            $nu.NuSettingsResWrap.Visibility = $resVis; $nu.NuSettingsResBox.Visibility = $resVis
            $nu.NuSettingsModeWrap.Visibility = $modeVis; $nu.NuSettingsModeBox.Visibility = $modeVis
            $nu.NuSettingsScreenWrap.Visibility = $scrVis; $nu.NuSettingsScreenBox.Visibility = $scrVis
            Set-NuSettingsBox $nu.NuSettingsResBox $f.Res 'ResStamp'
            Set-NuSettingsBox $nu.NuSettingsModeBox $f.DisplayMode 'ModeStamp'
            Set-NuSettingsBox $nu.NuSettingsScreenBox $f.Screen 'ScreenStamp'
            Set-NuSettingsBox $nu.NuSettingsLangBox $f.Lang 'LangStamp'
            # Keys and controller, the game folder.
            $nu.NuSettingsKeysLine.Text = Get-NuText $(if ($f.Pad) { 'set.keys.pad' } else { 'set.keys.nopad' })
            $nu.NuSettingsFolderLine.Text = if (-not $f.Found) { Get-NuText 'set.folder.none' } elseif ($f.Folder) { Get-NuText 'set.folder.at' @($f.Drive, $f.Folder) } else { Get-NuText 'set.folder.drive' @($f.Drive) }
            $nu.NuSettingsFolderBtn.IsEnabled = -not $f.ReadOnly
            # Where the shaders and the prepared world are kept.
            $nu.NuSettingsFilesLine.Text = if (-not $places -or -not $places.Shaders.Line) { Get-NuText 'set.wait' } elseif ($places.World.Line -ceq $places.Shaders.Line) { Get-NuText 'set.files.same' @($places.Shaders.Line) } elseif ($places.World.Line) { Get-NuText 'set.files.both' @($places.Shaders.Line, $places.World.Line) } else { Get-NuText 'set.files.one' @($places.Shaders.Line) }
            $nu.NuSettingsFilesBtn.IsEnabled = [bool]($places -and -not $f.ReadOnly -and ($places.Shaders.CanChange -or $places.World.CanChange))
            $nu.NuSettingsAbout.Visibility = 'Collapsed'
        } finally { $st.Busy = $false }
    }
    $needList = ($st.View -eq 'all') -or ($offered -and [bool]"$($st.Query)".Trim())
    if ($needList -or $offered) {
        $indexStamp = "$($script:NuLang)|$offered|$([bool]$script:ShowClassic)|$($script:Engine)|$modelStamp"
        $shape = "$($script:NuLang)|$offered|$([bool]$script:ShowClassic)|$($script:Engine)|$(if ($model) { "$($model.LocaleTag)|$(@($model.AllItems).Count)" })"
        if ($shape -ceq [string]$st.IndexShape -and $null -ne $st.Index -and $indexStamp -ne $st.IndexStamp) {
            $st.IndexStamp = $indexStamp
            foreach ($r in @($st.Index)) {
                if ($r.Kind -ne 'row' -or -not $model -or -not $model.ItemsById.ContainsKey([string]$r.Id)) { continue }
                $r.Item = $model.ItemsById[[string]$r.Id]
                $r.Changed = ([string]$r.Item.CurrentId -ine [string]$r.Item.DefaultId)
            }
            if ($needList) { Show-NuSettingsList }
        } elseif ($shape -cne [string]$st.IndexShape -or $null -eq $st.Index) {
            $st.IndexShape = $shape
            $st.IndexStamp = $indexStamp
            if ($null -eq $st.Table) { $st.Table = @{}; try { if (Test-NuSettingsFn 'Read-NativeTable') { $st.Table = Read-NativeTable $repo } } catch { $st.Table = @{} } }
            $st.Index = New-NuSettingsIndex $model $st.Table
            $st.Groups = Get-NuSettingsGroups $st.Index $model
            if ($st.Group -and -not @($st.Groups | Where-Object { $_.Id -eq $st.Group }).Count) { $st.Group = '' }
            if ($needList) { Show-NuSettingsList }
        } elseif ($needList -and -not $st.ListStamp) { Show-NuSettingsList }
    }
    if ($nu.NuSettingsCustomCard) {
        $custom = if ($offered -and $curMode -ne 'advanced' -and $null -ne $st.Index) { Get-NuSettingsCustomCount $st.Index } else { 0 }
        $nu.NuSettingsCustomCard.Visibility = if ($custom -gt 0) { 'Visible' } else { 'Collapsed' }
        if ($custom -gt 0) {
            $nu.NuSettingsCustomText.Text = if ($custom -eq 1) { Get-NuText 'set.custom.one' } else { Get-NuText 'set.custom.many' @($custom) }
        }
    }
    # (Taken anew: today's own look at the file, above, may have made the rows anew.)
    $st.Look = Get-NuSettingsLook
}

# The page is left: what it shows is read anew when it opens again.
function Close-NuSettings { $script:NuSettingsState.Dirty = $true }

# The states drawn for -Snapshot: the ten rows, and Advanced with a word typed.
function Get-NuSettingsShots {
    return @(
        @{ Name = 'rows'; Set = { $script:NuSettingsState.Open = @{}; Set-NuSettingsDrawn; Show-NuSettingsView 'rows' } },
        @{ Name = 'advanced'; Set = { Set-NuSettingsDrawn; Show-NuSettingsView 'all' '' 'top' } },
        @{ Name = 'advanced-open'; Set = { Set-NuSettingsDrawn; Show-NuSettingsView 'all' '' 'top'; foreach ($r in @($script:NuSettingsState.Rows | Select-Object -First 1)) { Set-NuSettingsOpen $r $true } } },
        @{ Name = 'advanced-search'; Set = { $script:NuSettingsState.Open = @{}; Set-NuSettingsDrawn; Show-NuSettingsView 'all' 'scale' '' } },
        @{ Name = 'advanced-frames'; Set = { $script:NuSettingsState.Open = @{}; Set-NuSettingsDrawn; Show-NuSettingsView 'all' 'frame gen' '' } },
        @{ Name = 'adv-simple'; Set = { $script:NuState.ForceAdvanced = $true; $script:NuMode = 'simple'; $script:NuState.ModeStamp = ''; Sync-NuModeUi; Set-NuSettingsDrawn; Show-NuSettingsView 'rows' } },
        @{ Name = 'adv-groups'; Set = { $script:NuState.ForceAdvanced = $true; $script:NuMode = 'advanced'; $script:NuState.ModeStamp = ''; Sync-NuModeUi; Set-NuSettingsDrawn; Show-NuSettingsView 'all' '' '' } }
    )
}

# The page's self-test (launcher-gui.ps1 -New -SelfTest -NewPage Settings). Made-up facts stand in for today's state; what
# would write is a stand-in defined here. It leaves the page as it found it.
function Test-NuSettings([scriptblock]$check) {
    $st = $script:NuSettingsState
    $names = 'Root', 'Title', 'Search', 'Back', 'LookFps', 'LookBalanced', 'LookPicture', 'RaysSwitch', 'FgSwitch', 'XessBtn', 'BeforeBtn', 'ResWrap', 'ResBox', 'ModeWrap', 'ModeBox', 'ScreenWrap', 'ScreenBox', 'LangBox', 'SavesOpenBtn', 'SavesBtn', 'KeysBtn', 'FolderBtn', 'FilesBtn', 'AllBtn', 'List', 'Groups', 'Count', 'More', 'ChipAll', 'ChipMine', 'ResetShown', 'OldHost', 'Scroll'
    $lack = @($names | Where-Object { -not $nu["NuSettings$_"] })
    & $check (-not $lack.Count) "page Settings: built, with every control it wires ($($lack -join ', '))"
    $rows = @('Look', 'Rays', 'Fg', 'Before', 'Screen', 'Lang', 'Saves', 'Keys', 'Folder', 'Files', 'All' | Where-Object { $nu["NuSettings${_}Row"] }).Count
    & $check ($rows -eq 11) "page Settings: eleven rows, no more ($rows)"
    $wasFacts = $st.Facts; $wasView = $st.View; $wasQuery = $st.Query; $wasGroup = $st.Group; $wasChip = $st.Chip
    $click = { param($el) $el.RaiseEvent((New-Object Windows.RoutedEventArgs -ArgumentList ([Windows.Controls.Primitives.ButtonBase]::ClickEvent))) }
    # A model as today's, made up: three tabs, a row of each kind.
    $choice = { param([string]$Id, [string]$Label) [pscustomobject]@{ Id = $Id; Value = $Id; Label = $Label } }
    $item = {
        param([string]$Id, [string]$Label, [string]$Kind, [string]$Cur, [string]$Def, [object[]]$Choices, [string]$Key, [bool]$Next = $true)
        [pscustomobject]@{ Id = $Id; Label = $Label; About = "About $Label."; Key = $Key; Kind = $Kind; DefaultId = $Def; CurrentId = $Cur; RestartNeeded = $Next; Slider = $null; Hint = ''
            Choices = $Choices; Spec = [pscustomobject]@{ label_fallback = $Label; read_keys = @($Key); default = $Def } }
    }
    $onOff = @((& $choice 'off' 'Off'), (& $choice 'on' 'On'))
    $items = @(
        (& $item 'ray_tracing' 'Ray Tracing (HW DXR)' 'choice' 'default' 'default' @((& $choice 'default' 'Default'), (& $choice 'off' 'Off'), (& $choice 'on' 'On')) 'VICTORY_HW_RT'),
        (& $item 'frame_generation' 'Frame generation' 'choice' 'off' 'default' @((& $choice 'default' 'Default'), (& $choice 'off' 'Off'), (& $choice '2x' '2X'), (& $choice '3x' '3X')) 'VICTORY_MENU_FRAMEGEN'),
        (& $item 'upscaler_mode' 'Render scale (DLSS/FSR)' 'choice' 'quality' 'balanced' @((& $choice 'balanced' 'Balanced'), (& $choice 'quality' 'Quality')) 'VICTORY_MENU_DLSS'),
        (& $item 'vsync' 'Vsync' 'toggle' 'off' 'off' $onOff 'XIAOHU_VSYNC'),
        (& $item 'draw_scale' 'Draw scale' 'choice' 'default' 'default' @((& $choice 'default' 'Default')) 'XIAOHU_DRAW_SCALE' $false),
        (& $item 'film_grain' 'Film grain' 'toggle' 'off' 'off' $onOff 'XIAOHU_FILM_GRAIN'),
        (& $item 'language' 'Interface language' 'choice' 'auto' 'auto' @((& $choice 'auto' 'Same as Windows'), (& $choice 'de' 'Deutsch')) 'XIAOHU_LANGUAGE'),
        (& $item 'display_monitor' 'Monitor (Native)' 'choice' 'auto' 'auto' @((& $choice 'auto' 'Automatic'), (& $choice '2' 'Display 2')) 'XIAOHU_NATIVE_DISPLAY'),
        (& $item 'resolution' 'Resolution' 'choice' '1080p' '1080p' @((& $choice '1080p' '1920x1080'), (& $choice '1440p' '2560x1440')) 'XIAOHU_RESOLUTION'),
        (& $item 'display_mode' 'Window mode' 'choice' 'automatic' 'automatic' @((& $choice 'automatic' 'Automatic'), (& $choice 'windowed' 'Window'), (& $choice 'fullscreen' 'Full screen')) 'XIAOHU_DISPLAY_MODE'),
        (& $item 'mnk_mode' 'Mouse & Keyboard' 'choice' 'auto' 'auto' @((& $choice 'auto' 'Automatic'), (& $choice 'off' 'Off')) 'VICTORY_MNK'),
        (& $item 'pad_vibration' 'Vibration' 'choice' '100' '100' @((& $choice '0' 'Off'), (& $choice '100' '100%')) 'XIAOHU_PAD_VIBRATION'),
        (& $item 'ds_light' 'Lightbar' 'choice' 'own' 'own' @((& $choice 'own' 'Own')) 'XIAOHU_DS_LIGHTBAR' $false),
        (& $item 'rt_local_shadows' 'RT local shadows' 'choice' 'low' 'low' @((& $choice 'low' 'Low'), (& $choice 'high' 'High')) 'XIAOHU_RT_LOCAL_SHADOWS' $false)
    )
    $byId = @{}; foreach ($i in $items) { $byId[$i.Id] = $i }
    $model = [pscustomobject]@{ LocaleTag = 'en'; AllItems = $items; ItemsById = $byId; Pages = @(
            [pscustomobject]@{ Id = 'quick'; Label = 'Quick'; Items = @($items[0], $items[1], $items[2]) },
            [pscustomobject]@{ Id = 'graphics'; Label = 'Graphics'; Items = @($items[2], $items[3], $items[4], $items[5], $items[13]) },
            [pscustomobject]@{ Id = 'display'; Label = 'Display'; Items = @($items[6], $items[7], $items[8], $items[9]) },
            [pscustomobject]@{ Id = 'xiaohu'; Label = 'Xiaohu'; Items = @($items[10]) },
            [pscustomobject]@{ Id = 'controller'; Label = 'Controller'; Items = @($items[11], $items[12]) }) }
    $facts = { param([bool]$Ready) @{ Ready = $Ready; ReadOnly = $false; Model = $(if ($Ready) { $model } else { $null }); Wish = 'balanced'; CanWish = $Ready; Rays = $(if ($Ready) { $byId['ray_tracing'] }); RaysOn = $false; Fg = $(if ($Ready) { $byId['frame_generation'] }); FgOn = $false
            Res = $(if ($Ready) { $byId['resolution'] }); DisplayMode = $(if ($Ready) { $byId['display_mode'] }); Screen = $(if ($Ready) { $byId['display_monitor'] }); Lang = $(if ($Ready) { $byId['language'] }); Pad = $false; Drive = 'D'; Folder = 'Games'; Found = $Ready; Before = ''; Xess = $null } }
    try {
        # Nothing read yet: calm, nothing to press that would write, nothing thrown.
        $st.Facts = & $facts $false
        $threw = ''
        try { Show-NuSettingsView 'rows' } catch { $threw = $_.Exception.Message }
        & $check (-not $threw -and -not $nu.NuSettingsRaysSwitch.IsEnabled -and -not $nu.NuSettingsLookBalanced.IsEnabled -and $nu.NuSettingsLookLine.Text -ceq (Get-NuText 'set.wait')) "page Settings: with nothing read yet it waits calmly and nothing can be changed ($threw)"
        # Read: the rows say what the facts say; a second refresh touches nothing.
        $st.Facts = & $facts $true
        $st.Dirty = $true; Update-NuSettings
        $painted = [int]$st.Painted
        $st.Dirty = $true; Update-NuSettings; Update-NuSettings
        & $check ($nu.NuSettingsLookBalanced.IsChecked -and $nu.NuSettingsRaysSwitch.IsEnabled -and -not $nu.NuSettingsRaysSwitch.IsChecked -and $nu.NuSettingsLangBox.Items.Count -eq 2 -and $nu.NuSettingsFolderLine.Text -ceq 'On drive D, in "Games".') 'page Settings: the ten rows show the wish, the switches, the languages and where the game is'
        & $check ([int]$st.Painted -eq $painted) "page Settings: a second refresh changes nothing ($painted, then $($st.Painted))"
        # Each control calls what it says.
        $told = @{ Changes = @(); Asks = @(); Pages = @() }
        & {
            function Invoke-F1SettingChange($Item, [string]$ChoiceId) { $told.Changes += "$($Item.Id)=$ChoiceId" }
            function Invoke-Ask([string]$Id) { $told.Asks += $Id }
            function Show-NuPage([string]$Page) { $told.Pages += $Page }
            function Start-NuHelpBackup { $told.Pages += 'copy' }
            function Show-NuHelpView([string]$View) { $told.Pages += "view:$View" }
            $nu.NuSettingsRaysSwitch.IsChecked = $true; & $click $nu.NuSettingsRaysSwitch
            $st.Dirty = $true; Update-NuSettings
            $nu.NuSettingsFgSwitch.IsChecked = $true; & $click $nu.NuSettingsFgSwitch
            $st.Dirty = $true; Update-NuSettings
            $nu.NuSettingsLookFps.IsChecked = $true
            $st.Dirty = $true; Update-NuSettings
            $nu.NuSettingsResBox.SelectedIndex = 1
            $nu.NuSettingsModeBox.SelectedIndex = 1
            $nu.NuSettingsScreenBox.SelectedIndex = 1
            $nu.NuSettingsLangBox.SelectedIndex = 1
            $st.Dirty = $true; Update-NuSettings
            & $click $nu.NuSettingsSavesOpenBtn
            & $click $nu.NuSettingsSavesBtn
            & $click $nu.NuSettingsBeforeBtn
        }
        & $check (($told.Changes -join ' ') -ceq 'ray_tracing=on frame_generation=2x resolution=1440p display_mode=windowed display_monitor=2 language=de' -and ($told.Asks -join ' ') -ceq 'wish:fps' -and ($told.Pages -join ' ') -ceq 'Help view:Saves Help copy Before') "page Settings: switches, Screen (size/mode/monitor), language, Saves (Open/Import and Back up) and Before you play call what they say ($($told.Changes -join ' ') / $($told.Asks -join ' ') / $($told.Pages -join ' '))"
        # Where files are kept: the line says both drives, the button asks, a drive chosen goes to today's setter, and the words people use find it.
        $pf = & $facts $true; $pf.Places = New-NuPlacesSample; $st.Facts = $pf; $st.Dirty = $true; Update-NuSettings
        $plTold = @{ Set = @() }
        $wasPl = $script:NuPlacesState.Facts; $wasDr = $script:NuPlacesState.Drives; $wasDrAt = $script:NuPlacesState.DrivesAt
        try {
            $script:NuPlacesState.Facts = New-NuPlacesSample; $script:NuPlacesState.Drives = @(@{ Root = 'D:\'; FreeGB = 212 }, @{ Root = 'E:\'; FreeGB = 80 }); $script:NuPlacesState.DrivesAt = Get-Date
            & {
                function Set-ShaderFolder([string]$Folder) { $plTold.Set += "shaders $Folder" }
                function Set-PreparedDrive([string]$Root) { $plTold.Set += "world $Root" }
                function Get-NuPlaceUsual { '' }
                & $click $nu.NuSettingsFilesBtn
                $plTold.Which = $nu.NuFrameAskButtons.Children.Count
                Complete-NuAsk 0; $plTold.Shaders = @($nu.NuFrameAskButtons.Children | ForEach-Object { [string]$_.Content }) -join '|'
                Complete-NuAsk 0
                Show-NuPlaceAsk 'world'; $plTold.World = $nu.NuFrameAskButtons.Children.Count; Complete-NuAsk 0
                Show-NuPlaceAsk 'world'; Invoke-NuBack
            }
        } finally { $script:NuPlacesState.Facts = $wasPl; $script:NuPlacesState.Drives = $wasDr; $script:NuPlacesState.DrivesAt = $wasDrAt; $script:NuPlacesState.Now = $null }
        $plIndex = New-NuSettingsIndex $model @{}
        $plMiss = @('drive', 'disk', 'ssd', 'folder', 'cache', 'shader', 'preload' | Where-Object { 'x_files' -notin @((Find-NuSettingsRows $plIndex $_) | ForEach-Object { $_.Id }) })
        & $check ($nu.NuSettingsFilesLine.Text -match '212' -and $plTold.Which -eq 3 -and $plTold.World -eq 2 -and $plTold.Shaders -ceq "$(Get-NuText 'places.drive' @('E', 80))|$(Get-NuText 'places.folder')|$(Get-NuText 'places.cancel')" -and ($plTold.Set -join ', ') -ceq 'shaders E:\, world E:\' -and -not $plMiss.Count) "page Settings: where files are kept says the drives, asks for another and sets it through today's functions, and is found by its words ($($nu.NuSettingsFilesLine.Text); $($plTold.Which) $($plTold.World); $($plTold.Shaders); $($plTold.Set -join ', '); $($plMiss -join ' '))"
        # The old launcher is one press away, and a part of today's window comes one at a time.
        & {
            function Switch-LauncherFace([bool]$ToNew) { $plTold.Face = "to new: $ToNew" }
            Invoke-NuSettingsExtra @(New-NuSettingsIndex $model @{} | Where-Object { $_.Id -eq 'x_face' })[0]
        }
        & $check ($plTold.Face -ceq 'to new: False') "page Settings: the way back to the old launcher is there ($($plTold.Face))"
        $st.Facts = & $facts $true; $st.Dirty = $true; Update-NuSettings
        # Made ahead: the list Advanced searches is there before Advanced opens, and opening does not make it again.
        $st.Facts = & $facts $false
        $st.Index = $null; $st.IndexShape = ''
        $early = Step-NuSettingsAhead
        $st.Facts = & $facts $true
        $ahead = Step-NuSettingsAhead
        $aheadIndex = $st.Index
        Show-NuSettingsView 'all' '' ''
        & $check (-not $early -and $ahead -and @($aheadIndex).Count -gt 0 -and [object]::ReferenceEquals($aheadIndex, $st.Index) -and @($st.Rows).Count -gt 0) "page Settings: the list of all settings is made ahead once today's settings are read, and opening Advanced uses it ($early $ahead, $(@($aheadIndex).Count) entries, $(@($st.Rows).Count) rows drawn)"
        Show-NuSettingsView 'rows'
        & $check ((Test-NuRow $nu.NuSettingsLookRow) -and (Test-NuRow $nu.NuSettingsAllRow) -and -not $nu.NuSettingsRaysSwitch.Focusable -and $nu.NuSettingsXessBtn.Focusable -and (Get-NuSettingsFocus) -eq $nu.NuSettingsLookRow) 'page Settings: each of the ten rows takes the focus as one thing, the first of them when the page opens'
        $st.Facts = & $facts $true; $st.Dirty = $true; Update-NuSettings
        $wasRays = [bool]$nu.NuSettingsRaysSwitch.IsChecked
        $rowTold = @{ Changes = @() }
        & {
            function Invoke-F1SettingChange($Item, [string]$ChoiceId) { $rowTold.Changes += "$($Item.Id)=$ChoiceId" }
            [void](Invoke-NuRowKey $nu.NuSettingsRaysRow 'Choose')
        }
        & $check ($rowTold.Changes.Count -eq 1 -and $rowTold.Changes[0] -like 'ray_tracing=*' -and [bool]$nu.NuSettingsRaysSwitch.IsChecked -ne $wasRays) "page Settings: Enter on the row of ray tracing presses its switch ($($rowTold.Changes -join ' '))"
        $st.Dirty = $true; Update-NuSettings
        # "60 fps": its row says what it does here; a row it sets says so, and the player's own says that; the switch of ray
        # tracing shows what will be, and a click on it is written though the file says on already. On a Radeon it is shut.
        & {
            function Get-NativeSixtyRowSaid([string]$Row, $Plan, [string[]]$Mine = @(), [string]$Model = '', [string]$Language = '') { if ($Row -ne 'ray_tracing') { return '' }; if ('rays' -in $Mine) { return 'yours' }; return 'held' }
            $plan = { param([bool]$On, [string[]]$Mine, [bool]$Radeon) @{ On = $On; Line = 'On this PC: ray tracing off.'; Here = @{ Plan = @{ Sets = @('rays'); Radeon = $Radeon }; Mine = $Mine; Model = '' } } }
            $sxTold = @{ Changes = @() }
            function Invoke-F1SettingChange($Item, [string]$ChoiceId) { $sxTold.Changes += "$($Item.Id)=$ChoiceId" }
            $wasId = [string]$byId['ray_tracing'].CurrentId
            $byId['ray_tracing'].CurrentId = 'on'
            # 3x and more of frame generation: said on the first page and beside the row of Advanced, all of it also folded up; nothing at 2x.
        $fmSee = foreach ($say in 'They can come unevenly. Choose 2x.', '') {
            $fmIt = (@($model.AllItems | Where-Object { $_.Id -eq 'frame_generation' })[0]) | Select-Object -Property *; $fmIt | Add-Member -NotePropertyName Many -NotePropertyValue $say -Force
            $st.Facts = & $facts $true; $st.Facts.Fg = $fmIt; $st.Facts.FgOn = $true; $st.Dirty = $true; Update-NuSettings
            $fmText = New-NuSettingsText '' 'NuMuted'; Set-NuSettingsNote $fmText @{ Kind = 'row'; Id = 'frame_generation'; Item = $fmIt; Verdict = 'S' } $false
            "$($nu.NuSettingsFgLine.Text -ceq $say)/$($nu.NuSettingsFgLine.Visibility)/$($fmText.Text -ceq $say)/$($fmText.TextWrapping)/$($fmText.Visibility)"
        }
        & $check (($fmSee -join ' ') -ceq 'True/Visible/True/Wrap/Visible True/Collapsed/True/NoWrap/Collapsed') "page Settings: beside 3x and more of frame generation stands its warning, at 2x the explanation stays in the help card ($($fmSee -join ' '))"
        $see = { param($X) $st.Facts = & $facts $true; $st.Facts.RaysOn = $true; $st.Facts.Sixty = $X; $st.Dirty = $true; Update-NuSettings; "$([bool]$nu.NuSettingsRaysSwitch.IsChecked)/$($nu.NuSettingsRaysSwitch.IsEnabled)/$(if ($nu.NuSettingsRaysLine.Visibility -eq 'Collapsed') { 'plain' } else { $nu.NuSettingsRaysLine.Text })" }
            try {
                $sxSaid = @((& $see $null), (& $see (& $plan $false @() $false)), (& $see (& $plan $true @() $true)), (& $see (& $plan $true @('rays') $false)), (& $see (& $plan $true @() $false)))
                $nu.NuSettingsRaysSwitch.IsChecked = $true; & $click $nu.NuSettingsRaysSwitch
                $sxNotes = @('fps60', 'ray_tracing', 'vsync' | ForEach-Object { Get-NuSettingsSixtyRow $_ }) -join '|'
            } finally { $byId['ray_tracing'].CurrentId = $wasId }
            & $check (($sxSaid -join ' ') -ceq 'True/True/plain True/True/plain False/False/held True/True/yours False/True/held' -and ($sxTold.Changes -join ' ') -ceq 'ray_tracing=on' -and $sxNotes -ceq 'On this PC: ray tracing off.|held|') "page Settings: what `"60 fps`" sets is said under the row, the switch shows what will be, the player's own choice wins, and on a Radeon it is shut ($($sxSaid -join ' '); $($sxTold.Changes -join ' '); $sxNotes)"
        }
        $st.Facts = & $facts $true; $st.Dirty = $true; Update-NuSettings
        # Advanced: the index, the search, the rows.
        $index = New-NuSettingsIndex $model @{ film_grain = @{ How = 'classic' } }
        $found = { param([string]$q) @((Find-NuSettingsRows $index $q) | ForEach-Object { $_.Id }) -join ' ' }
        & $check (@($index | Where-Object { $_.Kind -eq 'row' }).Count -eq $items.Count -and (& $found 'render scale') -ceq 'upscaler_mode' -and (& $found 'victory_menu_dlss') -ceq 'upscaler_mode' -and (& $found 'sharp') -ceq 'upscaler_mode' -and (& $found 'mode 7') -ceq 'x_modes' -and (& $found 'quick') -like '*ray_tracing*' -and (& $found 'no such thing') -ceq '') "page Settings: every row is in the index once, and is found by its new name, its old name, its old tab and the name of its line ($(& $found 'render scale') / $(& $found 'mode 7'))"
        $kinds = @('upscaler_mode', 'display_mode', 'vsync', 'mnk_mode', 'ds_light', 'draw_scale', 'pad_vibration', 'rt_local_shadows', 'film_grain' | ForEach-Object { $id = $_; $r = @($index | Where-Object { $_.Id -eq $id })[0]; "$($r.Verdict)$($r.Group)" }) -join ' '
        & $check ($kinds -ceq 'Stop Stop Agraphics Acontroller Acontroller Agraphics Fcontroller Fgraphics Gclassic') "page Settings: verified rows unlock while rows that lose to F1/Native stay marked as F1 ($kinds)"
        $ctrlFound = @((Find-NuSettingsRows $index '' 'controller') | ForEach-Object { "$($_.Id):$($_.Verdict)" }) -join ' '
        & $check ($ctrlFound -ceq 'mnk_mode:A ds_light:A pad_vibration:F') "page Settings: Keys and controller opens onto editable controls before F1-only rows ($ctrlFound)"
        Show-NuSettingsView 'all' 'rt_local_shadows' ''
        $f1Shown = @($st.Rows | ForEach-Object { "$($_.Rec.Id):$($_.Kind)" }) -join ' '
        Show-NuSettingsView 'all' 'scale' ''
        $shown = @($st.Rows | ForEach-Object { "$($_.Rec.Id):$($_.Kind)" }) -join ' '
        & $check ($nu.NuSettingsAllBox.Visibility -eq 'Visible' -and $nu.NuSettingsRowsBox.Visibility -eq 'Collapsed' -and $shown -ceq 'upscaler_mode:choice draw_scale:choice' -and $f1Shown -ceq 'rt_local_shadows:f1' -and $nu.NuSettingsSearch.Text -ceq 'scale') "page Settings: Advanced shows live controls for unlocked rows and F1 place for rows that lose to F1 ($shown / $f1Shown)"
        # "Extra fps": a row of its own, found by what people say; while "60 fps" is on it stands under that, and only there.
        $xfItem = & $item 'extra_fps' 'Extra fps (Native)' 'choice' 'off' 'off' @((& $choice 'off' 'Off'), (& $choice 'faster' 'Faster'), (& $choice 'fastest' 'Fastest')) 'XIAOHU_EXTRA_FPS'
        $xsItem = & $item 'fps60' '60 fps (Native)' 'toggle' 'off' 'off' @((& $choice 'off' 'Off'), (& $choice 'on' 'On')) 'XIAOHU_FPS60'
        $xfModel = [pscustomobject]@{ LocaleTag = 'en'; AllItems = @($xsItem, $xfItem); ItemsById = @{ fps60 = $xsItem; extra_fps = $xfItem }; Pages = @([pscustomobject]@{ Id = 'quick'; Label = 'Quick'; Items = @($xsItem, $xfItem) }) }
        $xfSee = {
            $st.Facts = & $facts $true; $st.Facts.Model = $xfModel; $st.Index = $null; $st.IndexShape = ''; Show-NuSettingsView 'all' '' 'top'
            @($st.Rows | ForEach-Object { "$($_.Rec.Id)$(if ($_.Rec.Under) { '>' })$(if ($_.Rec.Item.Id -eq 'extra_fps') { '=' + $_.Control.SelectedIndex })" }) -join ' '
        }
        $xfOff = & $xfSee; $xsItem.CurrentId = 'on'; $xfItem.CurrentId = 'faster'; $xfOn = & $xfSee
        $xfMiss = @('fps', 'faster', 'speed', 'slow', 'lag' | Where-Object { 'extra_fps' -notin @((Find-NuSettingsRows $st.Index $_) | ForEach-Object { $_.Id }) })
        $xfTold = @{ Changes = @() }
        & {
            function Invoke-F1SettingChange($Item, [string]$ChoiceId) { $xfTold.Changes += "$($Item.Id)=$ChoiceId" }
            foreach ($r in @($st.Rows | Where-Object { $_.Rec.Item.Id -eq 'extra_fps' })) { $r.Control.SelectedIndex = 2 }
        }
        & $check ($xfOff -ceq 'fps60 extra_fps=0' -and $xfOn -ceq 'fps60 extra_fps_under>=1' -and -not $xfMiss.Count -and $xfTold.Changes.Count -ge 1 -and -not @($xfTold.Changes | Where-Object { $_ -cne 'extra_fps=fastest' }).Count) "page Settings: Extra fps stands on its own and, while 60 fps is on, under it and not twice; it sets the one setting, and is found by its words ($xfOff | $xfOn | $($xfTold.Changes -join ' ') | $($xfMiss -join ' '))"
        $st.Facts = & $facts $true; $st.Index = $null; $st.IndexShape = ''; Show-NuSettingsView 'all' 'scale' ''
        $told.Changes = @()
        & {
            function Invoke-F1SettingChange($Item, [string]$ChoiceId) { $told.Changes += "$($Item.Id)=$ChoiceId" }
            $st.Rows[0].Control.SelectedIndex = 0
        }
        & $check (($told.Changes -join ' ') -ceq 'upscaler_mode=balanced') "page Settings: a row of Advanced writes through today's row ($($told.Changes -join ' '))"
        # Explanations of rows stay in the shared help card when folded up; the small button still folds full details open and up.
        $fold = $st.Rows[0]; $wasOpen = $st.Open; $st.Open = @{}
        $foldTip = [Windows.Automation.AutomationProperties]::GetHelpText($fold.Row)
        $fold.Rec = $fold.Rec.Clone(); $fold.Rec.About = 'It does this. And all of that besides.'
        $folds = @("$($fold.Short.Visibility) $([bool]$fold.Full)")
        & $click $fold.More; $folds += "$($fold.Short.Visibility) $($fold.Full.Text -ceq $fold.Rec.About) $($fold.Full.Visibility) $($st.Open.Count)"
        & $click $fold.More; $folds += "$($fold.Short.Visibility) $($fold.Full.Visibility) $($st.Open.Count)"
        $st.Open = $wasOpen; $st.Made = $null   # (the row with the made-up words is not kept)
        $rowTip = [Windows.Automation.AutomationProperties]::GetHelpText($nu.NuSettingsAllRow)
        & $check ($foldTip -like 'About*' -and $rowTip -ceq (Get-NuText 'set.row.all.line') -and ($folds -join ', ') -ceq 'Collapsed False, Collapsed True Visible 1, Collapsed Collapsed 0') "page Settings: row explanations stay in the shared help card when folded up, and the small button still folds details open and up ($($folds -join ', '))"
        # Typed letter by letter as in the window, where the list is drawn a moment behind the keys: what stands there at the end is what was
        # typed. (The list stood at the first letter, and no test saw it: without a window it is drawn at once.)
        $typed = & {
            function Test-NuLive { $true }
            function Start-NuSoon { $false }
            Show-NuSettingsView 'rows'
            foreach ($q in 's', 'sc', 'scale') { $nu.NuSettingsSearch.Text = $q; Set-NuSettingsQuery $q }
            $frame = New-Object Windows.Threading.DispatcherFrame
            $end = New-Object Windows.Threading.DispatcherTimer; $end.Interval = [TimeSpan]::FromMilliseconds(600); $end.Tag = $frame
            $end.Add_Tick({ param($x, $e) $x.Stop(); $x.Tag.Continue = $false }); $end.Start()
            [Windows.Threading.Dispatcher]::PushFrame($frame)
            "$($st.Query): $(@($st.Rows | ForEach-Object { $_.Rec.Id }) -join ' ')"
        }
        & $check ($typed -ceq 'scale: upscaler_mode draw_scale') "page Settings: the search follows every letter in the window too ($typed)"
        Show-NuSettingsView 'all' 'scale' ''
        $back = Invoke-NuSettingsBack; $again = Invoke-NuSettingsBack
        & $check ($back -and -not $again -and $st.View -eq 'rows' -and $nu.NuSettingsRowsBox.Visibility -eq 'Visible') "page Settings: Back leaves Advanced for the ten rows, and then is the frame's ($back $again)"
        # Intel's XeSS: the button stands where it is offered, asks first, and fetches nothing by itself.
        $f = & $facts $true
        $f.Xess = @{ State = 'offer'; Button = 'Get Intel XeSS'; What = 'What it is.'; Ask = 'Fetch it?'; Have = $false }
        $st.Facts = $f; $st.Dirty = $true; Update-NuSettings
        $offered = $nu.NuSettingsXessBtn.Visibility -eq 'Visible' -and [string]$nu.NuSettingsXessBtn.Content -ceq 'Get Intel XeSS'
        $told.Fetched = 0
        & { function Start-Background { $told.Fetched++ }; & $click $nu.NuSettingsXessBtn }
        $asked = [bool]$script:NuState.Ask -and $told.Fetched -eq 0
        Hide-NuAsk
        $f2 = & $facts $true; $st.Facts = $f2; $st.Dirty = $true; Update-NuSettings
        & $check ($offered -and $asked -and $nu.NuSettingsXessBtn.Visibility -eq 'Collapsed') "page Settings: Intel's XeSS has its one button where it is offered, asks before anything is fetched, and is not there otherwise ($offered $asked)"
        # Step 2 (XIAOHU_LAUNCHER_ADVANCED=1): 8 shared groups (no Classic), inline search in Simple without flipping mode,
        # and changes made in Advanced stay when returning to Simple with a 1-line count banner.
        $wasAdv2 = [bool]$script:NuState.ForceAdvanced; $wasMode2 = [string]$script:NuMode
        try {
            $script:NuState.ForceAdvanced = $true; $script:NuMode = 'advanced'; $script:NuState.ModeStamp = ''; Sync-NuModeUi
            $st.Facts = & $facts $true; $st.Index = $null; $st.IndexShape = ''; $st.Dirty = $true; Update-NuSettings
            $g8Ids = @($st.Groups | ForEach-Object { $_.Id }) -join ' '
            $noClassic = -not @($st.Index | Where-Object { $_.Verdict -eq 'G' -or $_.Id -eq 'film_grain' }).Count
            # Return to Simple: upscaler_mode is changed ('quality' vs 'balanced'), so custom banner shows 1 active setting.
            Set-NuMode 'simple' -NoSave
            $st.Dirty = $true; Update-NuSettings
            $customUp = ($nu.NuSettingsCustomCard.Visibility -eq 'Visible') -and ($nu.NuSettingsCustomText.Text -ceq (Get-NuText 'set.custom.one'))
            # Inline search in Simple finds rows across all 8 groups without flipping mode to Advanced.
            $nu.NuSettingsSearch.Text = 'vsync'; Set-NuSettingsQuery 'vsync'
            $inlineOk = ((Get-NuMode) -ceq 'simple') -and ($nu.NuSettingsInlineBar.Visibility -eq 'Visible') -and (@($st.Rows | Where-Object { $_.Rec.Id -eq 'vsync' }).Count -eq 1)
            [void](Invoke-NuSettingsBack)
            $clearedOk = ($nu.NuSettingsInlineBar.Visibility -eq 'Collapsed') -and ($nu.NuSettingsSimpleWrap.Visibility -eq 'Visible')
            & $check ($noClassic -and $g8Ids -like '*picture*' -and $g8Ids -like '*smooth*' -and $g8Ids -like '*controls*' -and $customUp -and $inlineOk -and $clearedOk) "page Settings (Step 2): 8 shared groups exclude Classic, Simple shows custom Advanced count, and inline search finds every row without flipping mode ($g8Ids | custom=$customUp | inline=$inlineOk | cleared=$clearedOk)"
        } finally {
            $script:NuState.ForceAdvanced = $wasAdv2; $script:NuMode = $wasMode2; $script:NuState.ModeStamp = ''; Sync-NuModeUi
            $st.Index = $null; $st.IndexShape = ''; $st.Query = ''; $st.Group = ''; $st.Chip = 'all'
        }

        # Read-only: nothing is written.
        $wasRo = $script:ReadOnlyMode
        $told.Changes = @(); $told.Asks = @()
        try {
            $script:ReadOnlyMode = $true
            & {
                function Invoke-F1SettingChange($Item, [string]$ChoiceId) { $told.Changes += "$($Item.Id)=$ChoiceId" }
                function Invoke-Ask([string]$Id) { $told.Asks += $Id }
                [void](Invoke-NuSettingsChoice $byId['vsync'] 'on')
                Invoke-NuSettingsLook 'picture'
                Invoke-NuSettingsSwitch 'ray_tracing' $true
            }
        } finally { $script:ReadOnlyMode = $wasRo }
        & $check (-not $told.Changes.Count -and -not $told.Asks.Count) "page Settings: read-only writes nothing ($($told.Changes.Count) $($told.Asks.Count))"
    } finally {
        $st.Facts = $wasFacts; $st.View = $wasView; $st.Query = $wasQuery; $st.Group = $wasGroup; $st.Chip = $wasChip
        $st.Dirty = $true; $st.Shown = ''; $st.ListStamp = ''; $st.IndexStamp = ''; $st.Index = $null
        try { Set-NuSettingsLayout; Update-NuSettings } catch { }
    }
}

# What is set in Advanced reaches the file: one thing after another, through today's real functions (launcher-gui.ps1 -New -SelfTest, before
# its fence; the settings folder is a copy there). Two sliders, a switch, a list and the first slider once more: each change draws the rows
# anew, and what the next one writes has to be there too.
function Test-NuSettingsSaves([scriptblock]$check) {
    $st = $script:NuSettingsState
    $path = Get-SettingsPath
    $wasText = if ([IO.File]::Exists($path)) { [IO.File]::ReadAllText($path) } else { $null }
    $was = @{ Schema = $script:F1Schema; View = $st.View; Query = $st.Query; Group = $st.Group; Facts = $st.Facts }
    try {
        if (-not $script:F1Schema) { $script:F1Schema = Add-NativeOnlyRows (ConvertFrom-F1SchemaJson (Get-SelfTestSchemaFixture)) }
        Build-F1SettingsUi (Read-SettingsFile $path)
        $st.Facts = $null; $st.Index = $null; $st.IndexShape = ''; $st.Dirty = $true
        Show-NuPage 'Settings'; Show-NuSettingsView 'all' '' ''
        $find = { param([string]$Kind) @($st.Index | Where-Object { $_.Kind -eq 'row' -and $_.Verdict -ne 'F' -and -not ($_.Verdict -eq 'B' -and $_.How -eq 'always') -and $(if ($Kind -eq 'slider') { $_.Item.Slider } elseif ($Kind -eq 'toggle') { [string]$_.Item.Kind -eq 'toggle' } else { -not $_.Item.Slider -and [string]$_.Item.Kind -ne 'toggle' -and @($_.Item.Choices).Count -gt 2 }) } | ForEach-Object { [string]$_.Id }) }
        $sliders = @(& $find 'slider'); $toggles = @(& $find 'toggle'); $lists = @(& $find 'choice' | Where-Object { $_ -in 'texture_detail', 'resolution', 'graphics_preset' })   # (not one that another row sets: a render scale chosen turns the upscaler on again)
        $row = { param([string]$Id) $st.Limit = 400; $st.Query = ''; $st.Group = ''; $st.Chip = 'all'; Show-NuSettingsList; @($st.Rows | Where-Object { [string]$_.Rec.Id -eq $Id })[0] }
        $now = { param([string]$Id) [string]$script:F1Model.ItemsById[$Id].CurrentId }
        $log = New-Object System.Collections.Generic.List[string]
        # A slider as a key and the clock behind it do it: the place, then what 450 ms of rest do.
        $slide = {
            param([string]$Id, [double]$By)
            $sl = (& $row $Id).Control; $before = & $now $Id
            $to = if ($sl.Value + $By -gt $sl.Maximum) { $sl.Value - $By } else { $sl.Value + $By }
            $sl.Value = $to; Save-F1Slider $sl
            $st.Dirty = $true; Update-NuSettings
            $log.Add("${Id}: $before > $(& $now $Id)")
            return ((& $now $Id) -ine $before)
        }
        $want = @{}
        $a = $false; $b = $false; $c = $false; $d = $false; $e = $false
        if ($sliders.Count -ge 2 -and $toggles.Count -and $lists.Count) {
            $a = & $slide $sliders[0] 6; $want[$sliders[0]] = & $now $sliders[0]
            $b = & $slide $sliders[1] 4; $want[$sliders[1]] = & $now $sliders[1]
            $tb = (& $row $toggles[0]).Control; $before = & $now $toggles[0]
            $tb.IsChecked = -not [bool]$tb.IsChecked; $tb.RaiseEvent((New-Object Windows.RoutedEventArgs -ArgumentList ([Windows.Controls.Primitives.ButtonBase]::ClickEvent)))
            $st.Dirty = $true; Update-NuSettings; $want[$toggles[0]] = & $now $toggles[0]; $c = $want[$toggles[0]] -ine $before; $log.Add("$($toggles[0]): $before > $($want[$toggles[0]])")
            $cb = (& $row $lists[0]).Control; $before = & $now $lists[0]
            $cb.SelectedIndex = ($cb.SelectedIndex + 1) % $cb.Items.Count
            $st.Dirty = $true; Update-NuSettings; $want[$lists[0]] = & $now $lists[0]; $d = $want[$lists[0]] -ine $before; $log.Add("$($lists[0]): $before > $($want[$lists[0]])")
            $e = & $slide $sliders[0] 5; $want[$sliders[0]] = & $now $sliders[0]
        }
        # Read back from the file, by a model made of nothing else.
        $read = New-F1SettingsModel $script:F1Schema (Read-SettingsFile $path) (Read-LocaleCatalog $repo 'en') @{} -Engine "$($script:Engine)"
        $lost = @($want.Keys | Where-Object { [string]$read.ItemsById[$_].CurrentId -ine $want[$_] } | ForEach-Object { "$_ is $($read.ItemsById[$_].CurrentId), not $($want[$_])" })
        & $check ($a -and $b -and $c -and $d -and $e -and $want.Count -eq 4 -and -not $lost.Count) "page Settings: two sliders, a switch, a list and the first slider again, changed one after another, are all in the file ($($log -join '; ')$(if ($lost.Count) { '; LOST: ' + ($lost -join ', ') }))"
        # One answer for one press: with it and without it a change writes the same files and says the same. (XIAOHU_TEST_ALL_ROWS=1: every row there is.)
        $iniAt = Join-Path $script:SettingsDir $IniName
        $begin = @($path, $iniAt | ForEach-Object { if ([IO.File]::Exists($_)) { , [IO.File]::ReadAllBytes($_) } else { , $null } })
        $put = { foreach ($i in 0, 1) { $at = @($path, $iniAt)[$i]; if ($null -eq $begin[$i]) { [IO.File]::Delete($at) } else { [IO.File]::WriteAllBytes($at, $begin[$i]) } } }
        $rows = @(if ($env:XIAOHU_TEST_ALL_ROWS -eq '1') { $script:F1Model.ItemsById.Keys } else { 'fps60', 'extra_fps', 'ray_tracing', 'frame_generation', 'upscaler', 'upscaler_mode', 'texture_detail', 'resolution', 'reflex', 'ram_profile', 'vsync', 'language' } )
        $differ = @(); $pressed = 0; $wasEngine = $script:Engine
        try {
            $script:Engine = 'native'   # (Native asks for more, and it is what is played)
            foreach ($id in @($rows | Where-Object { $script:F1Model.ItemsById.ContainsKey($_) })) {
                $came = foreach ($off in $false, $true) {
                    & $put; $script:SetStamp = ''; Update-SettingsUi
                    $it = $script:F1Model.ItemsById[$id]; $to = @($it.Choices | Where-Object { [string]$_.Id -ine [string]$it.CurrentId })[-1]
                    if (-not $to) { continue }
                    $script:OneAnswerOff = $off; $pressed++
                    try { Invoke-F1SettingChange $it ([string]$to.Id) } finally { $script:OneAnswerOff = $false }
                    (@(foreach ($at in $path, $iniAt) { if ([IO.File]::Exists($at)) { [IO.File]::ReadAllText($at) } else { 'none' } }) + @($ui.PlayNote.Text, $ui.PlaySummary.Text, $ui.ScaleHeld.Text, "$($ui.ScaleHeld.Visibility)", $ui.SetStatus.Text, "$($script:F1Model.ItemsById[$id].CurrentId)")) -join "`n--`n"
                }
                if (@($came).Count -eq 2 -and $came[0] -cne $came[1]) { $differ += $id }
            }
        } finally { $script:Engine = $wasEngine; & $put; $script:SetStamp = ''; Update-SettingsUi }
        & $check ($pressed -ge 10 -and -not $differ.Count -and $null -eq $script:OneAnswer) "page Settings: what one press asks once leads to the same files and the same words as asking each time ($pressed presses$(if ($differ.Count) { '; other: ' + ($differ -join ', ') }))"
        # The same pattern elsewhere: what a control of today's keeps of its own is still there after the rows were drawn again.
        $torn = @($st.Rows | Where-Object { $_.Kind -eq 'slider' -and -not ($_.Control.Tag -is [hashtable] -and $_.Control.Tag.Rest -and $_.Control.Tag.Text) } | ForEach-Object { [string]$_.Rec.Id })
        & $check (-not $torn.Count -and @($st.Rows | Where-Object { $_.Kind -eq 'slider' }).Count -ge 2) "page Settings: every slider keeps what it saves with ($($torn -join ' '))"
    } catch { & $check $false "page Settings: what is set is saved: the test ran to its end ($($_.Exception.Message), line $($_.InvocationInfo.ScriptLineNumber))" }
    finally {
        try { if ($null -eq $wasText) { [IO.File]::Delete($path) } else { [IO.File]::WriteAllText($path, $wasText) } } catch { }
        $script:F1Schema = $was.Schema; $script:F1Model = $null; $script:SetStamp = ''
        $st.View = $was.View; $st.Query = $was.Query; $st.Group = $was.Group; $st.Facts = $was.Facts; $st.Limit = 24
        $st.Index = $null; $st.IndexShape = ''; $st.ListStamp = ''; $st.Shown = ''; $st.Dirty = $true
        try { Set-NuSettingsLayout; Show-NuPage 'Play' } catch { }
    }
}
