# The new face of the Xiaohu launcher: its frame. Dot-sourced by launcher-gui.ps1 at its tail, unless the player chose the
# old face (launcher.ini: new_face=0, or XIAOHU_LAUNCHER_NEW=0); scripts\tests\ui\check.ps1 loads it too, without a window. ASCII only.
# Windows PowerShell 5.1 and PowerShell 7. The rules all of this follows are in scripts\tests\ui\CONTRACT.md.
#
# Today's window is built and filled as ever. Its content ($ui) is then taken out of it and lives on as the model behind
# this face, and the face is put into the window in its place (Enter-NuFace). This file
# holds the window, the styles and colours, the four tabs, focus, keyboard, pad, the status line, the texts, the bridges
# to today's window, and the runs of -SelfTest and -Snapshot. The pages are in the five files it loads at its end.
# At load nothing here touches a control or a file: functions and tables only.

$script:NuLoaded = $false
$script:NuOn = $false
$script:NuDir = $PSScriptRoot
$NuPages = 'Play', 'Before', 'Mods', 'Settings', 'Help'
$NuTabs = 'Play', 'Mods', 'Settings', 'Help'
$NuFiles = [ordered]@{ Play = 'page-play.ps1'; Before = 'before-play.ps1'; Mods = 'page-mods.ps1'; Settings = 'page-settings.ps1'; Help = 'page-help.ps1' }
# The names the frame promises (CONTRACT.md, 6).
$NuFixedNames = 'NuFrameRoot', 'NuTabPlay', 'NuTabMods', 'NuTabSettings', 'NuTabHelp', 'NuFramePages', 'NuFrameStatus', 'NuFrameGame', 'NuFrameAsk', 'NuFrameOld'
$script:NuEnglish = @{}
$nu = @{}
$script:NuRoot = $null
$script:NuWindow = $null
$script:NuLang = 'en'
$script:NuSmall = $false
$script:NuMode = 'simple'
$script:NuXaml = ''
$script:NuLater = $false   # in the window: the pages that are not open are built behind it (Confirm-NuPageBuilt); tests and pictures build all at once
$script:NuState = @{
    Page = 'Play'; Built = $false; Showing = $false; Failed = @{}; Errors = @{}; Refresh = @{}
    Hints = ''; PadPress = @{}; Ask = $null; Moved = @{}; OldAsks = $false; RowLists = @{}; DryOld = $false; Answer = -1; AnswerNow = $null; AnswerFrame = $null
    Later = @()   # the pages that are not built yet
    Idle = (New-Object System.Collections.Generic.List[object])
    StatusSeen = $null; StatusAt = [datetime]::MinValue; SetStamp = ''; Beat = 0
    Opening = ''; Soon = $false; Refreshing = $false; FocusPut = $null; FocusFell = $false; Wheels = @{}; AheadOf = $null; ShownAt = $null
    Tips = @{}; TipTimer = $null; TipPending = $null; TipShown = $null
    ForceAdvanced = $false; ModeSyncing = $false; ModeStamp = ''; UpdateStamp = ''
}

# ---- Texts ----------------------------------------------------------------------------------------------------------

# A page gives its English once, at load: key (page.name, lower case) to text; {0} {1} are filled by Get-NuText.
function Add-NuEnglish([hashtable]$Texts) {
    foreach ($k in @($Texts.Keys)) { $script:NuEnglish[[string]$k] = [string]$Texts[$k] }
}

# The language the face is in: the player's (XIAOHU_LANGUAGE), else the one of Windows, as one of the launcher's tags.
function Get-NuLanguage {
    $tag = ''
    try { if (Get-Command Get-AskLanguage -ErrorAction SilentlyContinue) { $tag = [string](Get-AskLanguage) } } catch { $tag = '' }
    try { if (Get-Command Resolve-LocaleTag -ErrorAction SilentlyContinue) { return [string](Resolve-LocaleTag $tag) } } catch { }
    if ($tag) { return $tag }
    return 'en'
}

# One text of the new face in the player's language. Its key in locales\<tag>.json is launcher.new.<key>; English from
# the page is the fallback. Never throws.
function Get-NuText([string]$Key, [object[]]$With = @()) {
    $english = if ($script:NuEnglish.ContainsKey($Key)) { [string]$script:NuEnglish[$Key] } else { $Key }
    if (Get-Command Get-LauncherText -ErrorAction SilentlyContinue) {
        try { return [string](Get-LauncherText "launcher.new.$Key" $english $With $script:NuLang) } catch { }
    }
    $text = $english
    for ($i = 0; $i -lt $With.Count; $i++) { $text = $text.Replace("{$i}", "$($With[$i])") }
    return $text
}

# The marks @@page.name@@ of a piece of XAML, each replaced by its text, made safe for XML and for XAML.
# (Some four hundred of them: looked up straight in the language's table, where Get-LauncherText has it read already; asked one by one it took a fifth
# of a second. Taken apart and put together by operators: PowerShell 7 shows every argument of a .NET call to the virus scanner, and the whole
# XAML handed over four hundred times took longer still.)
function Expand-NuMarks([string]$Xaml) {
    $parts = $Xaml -csplit '@@([a-z0-9_.]+)@@'
    if ($parts.Count -lt 2) { return $Xaml }
    [void](Get-NuText 'frame.tab.play')   # (reads the language, if nobody has)
    $own = $null   # (not "$own = if ...": that would take the table apart into a list)
    if ($script:StartTexts -is [hashtable] -and $script:StartTexts[$script:NuLang]) { $own = $script:StartTexts[$script:NuLang].PSObject.Properties }
    $said = @{}
    for ($i = 1; $i -lt $parts.Count; $i += 2) {   # (text, mark, text, mark, ... text)
        $key = $parts[$i]
        $t = $said[$key]
        if ($null -eq $t) {
            $have = if ($own) { $own["launcher.new.$key"] } else { $null }
            $t = if ($have) { [string]$have.Value } else { '' }
            if (-not $t) { $t = if ($own -and $script:NuEnglish.ContainsKey($key)) { [string]$script:NuEnglish[$key] } else { Get-NuText $key } }
            if ($t -match '[<>&"'']') { $t = [Security.SecurityElement]::Escape($t) }
            if ($t -like '{*') { $t = '{}' + $t }   # (XAML reads a value that begins with a brace as a markup extension)
            $said[$key] = $t
        }
        $parts[$i] = $t
    }
    return ($parts -join '')
}
Add-NuEnglish @{
    'frame.tab.play'     = 'Play'
    'frame.tab.mods'     = 'Mods'
    'frame.tab.settings' = 'Settings'
    'frame.tab.help'     = 'Help'
    'frame.keys'         = 'Keyboard: arrows, Enter, Esc, Ctrl+F to search'
    'frame.min'          = 'Minimize'
    'frame.max'          = 'Maximize'
    'frame.close'        = 'Close'
    'frame.pad.tab'      = 'Switch tab'
    'frame.pad.back'     = 'Back'
    'frame.pad.press'    = 'Choose'
    'frame.yes'          = 'Yes'
    'frame.no'           = 'No'
    'frame.new'          = 'New launcher'
    'frame.old_opened'   = 'The new launcher could not open, so this is the old one. "New launcher" on the left tries it again.'
    'frame.ended'        = 'The game has ended. For a report of that run: {0}.'
    'frame.broken'       = 'This page could not be built. The others work.'
    'frame.failed'       = 'Something went wrong on this page: {0}'
    'frame.mode.simple'  = 'Simple'
    'frame.mode.advanced' = 'Advanced'
    'frame.mode.tip'     = 'Switch between Simple and Advanced views (Ctrl+M). Your settings stay as they are.'
    'frame.mode.name'    = 'Launcher view'
    'frame.update.prompt' = 'Xiaohu {0} is out. Download now?'
    'frame.update.now'   = 'Update now'
    'frame.update.later' = 'Later'
}

# ---- Today's styles, and ours --------------------------------------------------------------------------------------

# The text of today's styles (the resources of today's window), so that they are in reach of the new face without
# being written twice. $script:Xaml is today's window as launcher-gui.ps1 built it (check.ps1 reads it from the file).
function Get-NuOldResourcesXaml {
    $all = [string]$script:Xaml
    $a = $all.IndexOf('<Border.Resources>')
    if ($a -lt 0) { return '' }
    $b = $all.IndexOf('</Border.Resources>', $a)
    if ($b -lt 0) { return '' }
    return $all.Substring($a + 18, $b - $a - 18)
}

# The template of a button of ours: its body, and the ring and the glow that show where the focus is.
function Get-NuButtonTemplateXaml([string]$Type, [int]$Radius, [string]$Extra = '', [string]$Triggers = '', [switch]$Plain) {
    $ring = $Radius + 7
    $halo = $Radius + 10
    # A button's text stands in the middle, with a tick before it where it is a choice, and wraps where it is long.
    # $Plain (a tile, a card): the content is the page's own panel and fills the button as the page lays it out.
    $inside = if ($Plain) {
        '<ContentPresenter HorizontalAlignment="{TemplateBinding HorizontalContentAlignment}" VerticalAlignment="{TemplateBinding VerticalContentAlignment}"/>'
    } else {
        @'
<Grid HorizontalAlignment="{TemplateBinding HorizontalContentAlignment}" VerticalAlignment="{TemplateBinding VerticalContentAlignment}">
        <Grid.ColumnDefinitions><ColumnDefinition Width="Auto"/><ColumnDefinition Width="*"/></Grid.ColumnDefinitions>
        <TextBlock x:Name="Tick" Text="&#xE73E;" FontFamily="Segoe MDL2 Assets" FontSize="12" Margin="0,1,7,0" VerticalAlignment="Center" Visibility="Collapsed"/>
        <ContentPresenter Grid.Column="1" VerticalAlignment="Center" RecognizesAccessKey="True">
          <ContentPresenter.Resources>
            <Style TargetType="TextBlock"><Setter Property="TextWrapping" Value="Wrap"/><Setter Property="TextAlignment" Value="Center"/></Style>
          </ContentPresenter.Resources>
        </ContentPresenter>
      </Grid>
'@
    }
    return @"
<ControlTemplate TargetType="$Type">
  <Grid>
    <Border x:Name="Halo" Margin="-10" CornerRadius="$halo" Background="#2BF6A821" Visibility="Collapsed" IsHitTestVisible="False"/>
    <Border x:Name="Body" Background="{TemplateBinding Background}" BorderBrush="{TemplateBinding BorderBrush}" BorderThickness="{TemplateBinding BorderThickness}" CornerRadius="$Radius" Padding="{TemplateBinding Padding}">
      $inside
    </Border>
    <Border x:Name="Over" Background="#FFFFFF" CornerRadius="$Radius" Opacity="0" IsHitTestVisible="False"/>
    $Extra
    <Border x:Name="Ring" Margin="-7" CornerRadius="$ring" BorderBrush="{StaticResource NuAccentLight}" BorderThickness="3" Visibility="Collapsed" IsHitTestVisible="False"/>
  </Grid>
  <ControlTemplate.Triggers>
    <Trigger Property="IsMouseOver" Value="True"><Setter TargetName="Over" Property="Opacity" Value="0.07"/></Trigger>
    <Trigger Property="IsPressed" Value="True"><Setter TargetName="Body" Property="Opacity" Value="0.78"/></Trigger>
    $Triggers
    <Trigger Property="IsKeyboardFocused" Value="True"><Setter TargetName="Ring" Property="Visibility" Value="Visible"/><Setter TargetName="Halo" Property="Visibility" Value="Visible"/></Trigger>
    <Trigger Property="IsEnabled" Value="False"><Setter Property="Opacity" Value="0.45"/></Trigger>
  </ControlTemplate.Triggers>
</ControlTemplate>
"@
}

# Our own styles and colours (CONTRACT.md, 9). They stand after today's in the same resources, so they may build on them.
function Get-NuResourcesXaml {
    $button = Get-NuButtonTemplateXaml 'Button' 10
    $play = Get-NuButtonTemplateXaml 'Button' 18
    $tabLine = '<Border x:Name="Line" Height="4" CornerRadius="2" Margin="24,0,24,5" VerticalAlignment="Bottom" Background="{StaticResource NuAccent}" Visibility="Collapsed" IsHitTestVisible="False"/>'
    $tabOn = '<Trigger Property="IsChecked" Value="True"><Setter TargetName="Body" Property="Background" Value="{StaticResource NuPanel2}"/><Setter TargetName="Line" Property="Visibility" Value="Visible"/><Setter Property="Foreground" Value="{StaticResource NuText}"/></Trigger>'
    $tab = Get-NuButtonTemplateXaml 'RadioButton' 12 $tabLine $tabOn
    $choiceOn = '<Trigger Property="IsChecked" Value="True"><Setter TargetName="Body" Property="Background" Value="{StaticResource NuChosen}"/><Setter TargetName="Body" Property="BorderBrush" Value="{StaticResource NuAccent}"/><Setter TargetName="Tick" Property="Visibility" Value="Visible"/></Trigger>'
    $choice = Get-NuButtonTemplateXaml 'RadioButton' 10 '' $choiceOn
    $tile = Get-NuButtonTemplateXaml 'Button' 16 -Plain
    $cardOn = '<Trigger Property="IsChecked" Value="True"><Setter TargetName="Body" Property="Background" Value="{StaticResource NuChosen}"/><Setter TargetName="Body" Property="BorderBrush" Value="{StaticResource NuAccent}"/></Trigger>'
    $card = Get-NuButtonTemplateXaml 'RadioButton' 16 '' $cardOn -Plain
    return @"
<SolidColorBrush x:Key="NuInk" Color="#0C0D10"/>
<SolidColorBrush x:Key="NuPanel" Color="#15171C"/>
<SolidColorBrush x:Key="NuPanel2" Color="#1C1F26"/>
<SolidColorBrush x:Key="NuLine" Color="#2A2E37"/>
<SolidColorBrush x:Key="NuLine2" Color="#3A3F4B"/>
<SolidColorBrush x:Key="NuText" Color="#F3F1EA"/>
<SolidColorBrush x:Key="NuTextMuted" Color="#A7ABB4"/>
<SolidColorBrush x:Key="NuAccent" Color="{Binding Path=Tag[Strong], Source={StaticResource AccentPalette}, FallbackValue=#F6A821}"/>
<SolidColorBrush x:Key="NuAccentLight" Color="{Binding Path=Tag[Light], Source={StaticResource AccentPalette}, FallbackValue=#FFC857}"/>
<SolidColorBrush x:Key="NuOnAccent" Color="#15110A"/>
<SolidColorBrush x:Key="NuChosen" Color="#221B0C"/>
<SolidColorBrush x:Key="NuOk" Color="#63D690"/>
<SolidColorBrush x:Key="NuWarn" Color="#F5B94A"/>
<SolidColorBrush x:Key="NuBad" Color="#FF6B6B"/>

<Style x:Key="NuBody" TargetType="TextBlock">
  <Setter Property="FontSize" Value="16"/><Setter Property="Foreground" Value="{StaticResource NuText}"/><Setter Property="TextWrapping" Value="Wrap"/>
</Style>
<Style x:Key="NuMuted" TargetType="TextBlock" BasedOn="{StaticResource NuBody}">
  <Setter Property="FontSize" Value="15"/><Setter Property="Foreground" Value="{StaticResource NuTextMuted}"/>
</Style>
<Style x:Key="NuCaps" TargetType="TextBlock" BasedOn="{StaticResource NuBody}">
  <Setter Property="FontSize" Value="13.5"/><Setter Property="FontWeight" Value="Bold"/><Setter Property="Foreground" Value="{StaticResource NuTextMuted}"/>
</Style>
<Style x:Key="NuH1" TargetType="TextBlock" BasedOn="{StaticResource NuBody}">
  <Setter Property="FontFamily" Value="Segoe UI Variable Display, Segoe UI, Microsoft YaHei UI"/><Setter Property="FontSize" Value="34"/><Setter Property="FontWeight" Value="ExtraBold"/>
</Style>
<Style x:Key="NuH2" TargetType="TextBlock" BasedOn="{StaticResource NuBody}">
  <Setter Property="FontSize" Value="21"/><Setter Property="FontWeight" Value="Bold"/>
</Style>
<Style x:Key="NuKey" TargetType="ContentControl">
  <Setter Property="Focusable" Value="False"/><Setter Property="IsTabStop" Value="False"/><Setter Property="VerticalAlignment" Value="Center"/>
  <Setter Property="Foreground" Value="{StaticResource NuText}"/><Setter Property="FontSize" Value="13"/><Setter Property="FontWeight" Value="Bold"/>
  <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="ContentControl">
    <Border Background="#21242C" BorderBrush="#4D525E" BorderThickness="1,1,1,3" CornerRadius="6" Padding="8,1" MinWidth="26">
      <ContentPresenter HorizontalAlignment="Center" VerticalAlignment="Center"/>
    </Border>
  </ControlTemplate></Setter.Value></Setter>
</Style>

<Style x:Key="NuBtn" TargetType="Button">
  <Setter Property="Background" Value="{StaticResource NuPanel2}"/><Setter Property="BorderBrush" Value="{StaticResource NuLine2}"/><Setter Property="BorderThickness" Value="1"/>
  <Setter Property="Foreground" Value="{StaticResource NuText}"/><Setter Property="FontSize" Value="15"/><Setter Property="FontWeight" Value="SemiBold"/>
  <Setter Property="Padding" Value="16,8"/><Setter Property="MinHeight" Value="40"/><Setter Property="Cursor" Value="Hand"/>
  <Setter Property="HorizontalContentAlignment" Value="Center"/><Setter Property="VerticalContentAlignment" Value="Center"/>
  <Setter Property="FocusVisualStyle" Value="{x:Null}"/><Setter Property="SnapsToDevicePixels" Value="True"/>
  <Setter Property="Template"><Setter.Value>$button</Setter.Value></Setter>
</Style>
<Style x:Key="NuBtnAccent" TargetType="Button" BasedOn="{StaticResource NuBtn}">
  <Setter Property="Background" Value="Transparent"/><Setter Property="BorderBrush" Value="{StaticResource NuAccent}"/><Setter Property="BorderThickness" Value="1.5"/>
  <Setter Property="Foreground" Value="{StaticResource NuAccentLight}"/><Setter Property="FontWeight" Value="Bold"/>
</Style>
<Style x:Key="NuBtnGhost" TargetType="Button" BasedOn="{StaticResource NuBtn}">
  <Setter Property="Background" Value="Transparent"/><Setter Property="BorderBrush" Value="Transparent"/><Setter Property="Foreground" Value="{StaticResource NuAccentLight}"/>
</Style>
<Style x:Key="NuBtnPlay" TargetType="Button" BasedOn="{StaticResource NuBtn}">
  <Setter Property="Background"><Setter.Value>
    <LinearGradientBrush StartPoint="0,0" EndPoint="0,1"><GradientStop Color="#FFCB5C" Offset="0"/><GradientStop Color="#F29A0E" Offset="1"/></LinearGradientBrush>
  </Setter.Value></Setter>
  <Setter Property="BorderThickness" Value="0"/><Setter Property="Foreground" Value="{StaticResource NuOnAccent}"/>
  <Setter Property="FontSize" Value="36"/><Setter Property="FontWeight" Value="ExtraBold"/>
  <Setter Property="Padding" Value="36,0"/><Setter Property="MinHeight" Value="96"/>
  <Setter Property="Template"><Setter.Value>$play</Setter.Value></Setter>
</Style>
<Style x:Key="NuTab" TargetType="RadioButton">
  <Setter Property="Background" Value="Transparent"/><Setter Property="BorderBrush" Value="Transparent"/><Setter Property="BorderThickness" Value="0"/>
  <Setter Property="Foreground" Value="{StaticResource NuTextMuted}"/><Setter Property="FontSize" Value="21"/><Setter Property="FontWeight" Value="SemiBold"/>
  <Setter Property="Padding" Value="28,11,28,15"/><Setter Property="Margin" Value="2,0"/><Setter Property="Cursor" Value="Hand"/>
  <Setter Property="HorizontalContentAlignment" Value="Center"/><Setter Property="VerticalContentAlignment" Value="Center"/>
  <Setter Property="VerticalAlignment" Value="Center"/>
  <Setter Property="FocusVisualStyle" Value="{x:Null}"/><Setter Property="WindowChrome.IsHitTestVisibleInChrome" Value="True"/>
  <Setter Property="Template"><Setter.Value>$tab</Setter.Value></Setter>
</Style>
<Style x:Key="NuChoice" TargetType="RadioButton">
  <Setter Property="Background" Value="{StaticResource NuPanel2}"/><Setter Property="BorderBrush" Value="{StaticResource NuLine2}"/><Setter Property="BorderThickness" Value="1"/>
  <Setter Property="Foreground" Value="{StaticResource NuText}"/><Setter Property="FontSize" Value="15"/><Setter Property="FontWeight" Value="SemiBold"/>
  <Setter Property="Padding" Value="14,8"/><Setter Property="MinHeight" Value="40"/><Setter Property="Cursor" Value="Hand"/>
  <Setter Property="HorizontalContentAlignment" Value="Center"/><Setter Property="VerticalContentAlignment" Value="Center"/>
  <Setter Property="FocusVisualStyle" Value="{x:Null}"/>
  <Setter Property="Template"><Setter.Value>$choice</Setter.Value></Setter>
</Style>
<Style x:Key="NuBtnTile" TargetType="Button" BasedOn="{StaticResource NuBtn}">
  <Setter Property="Background" Value="{StaticResource NuPanel}"/><Setter Property="BorderBrush" Value="{StaticResource NuLine}"/><Setter Property="BorderThickness" Value="1"/>
  <Setter Property="FontWeight" Value="Normal"/><Setter Property="Padding" Value="0"/>
  <Setter Property="HorizontalContentAlignment" Value="Stretch"/><Setter Property="VerticalContentAlignment" Value="Stretch"/>
  <Setter Property="Template"><Setter.Value>$tile</Setter.Value></Setter>
</Style>
<Style x:Key="NuChoiceCard" TargetType="RadioButton" BasedOn="{StaticResource NuChoice}">
  <Setter Property="Background" Value="{StaticResource NuPanel}"/><Setter Property="BorderBrush" Value="{StaticResource NuLine}"/>
  <Setter Property="FontWeight" Value="Normal"/><Setter Property="Padding" Value="20,16"/>
  <Setter Property="HorizontalContentAlignment" Value="Stretch"/><Setter Property="VerticalContentAlignment" Value="Stretch"/>
  <Setter Property="Template"><Setter.Value>$card</Setter.Value></Setter>
</Style>

<Style x:Key="NuCard" TargetType="Border">
  <Setter Property="Background" Value="{StaticResource NuPanel}"/><Setter Property="BorderBrush" Value="{StaticResource NuLine}"/><Setter Property="BorderThickness" Value="1"/>
  <Setter Property="CornerRadius" Value="16"/><Setter Property="Padding" Value="20,16"/>
</Style>
<Style x:Key="NuCardChosen" TargetType="Border" BasedOn="{StaticResource NuCard}">
  <Setter Property="Background" Value="{StaticResource NuChosen}"/><Setter Property="BorderBrush" Value="{StaticResource NuAccent}"/><Setter Property="BorderThickness" Value="1.5"/>
</Style>
<Style x:Key="NuCardWarn" TargetType="Border" BasedOn="{StaticResource NuCard}">
  <Setter Property="Background" Value="#241C0C"/><Setter Property="BorderBrush" Value="#7A5E1E"/>
</Style>
<Style x:Key="NuCardTick" TargetType="TextBlock">
  <Setter Property="Text" Value="&#xE73E;"/><Setter Property="FontFamily" Value="Segoe MDL2 Assets"/><Setter Property="FontSize" Value="14"/>
  <Setter Property="Foreground" Value="{StaticResource NuAccentLight}"/><Setter Property="VerticalAlignment" Value="Center"/><Setter Property="Visibility" Value="Hidden"/>
  <Style.Triggers><DataTrigger Binding="{Binding IsChecked, RelativeSource={RelativeSource AncestorType=RadioButton}}" Value="True"><Setter Property="Visibility" Value="Visible"/></DataTrigger></Style.Triggers>
</Style>
<Style x:Key="NuPageBody" TargetType="FrameworkElement">
  <Setter Property="Margin" Value="12,12,16,12"/>
  <Style.Triggers><DataTrigger Binding="{Binding ComputedVerticalScrollBarVisibility, RelativeSource={RelativeSource AncestorType=ScrollViewer}}" Value="Visible"><Setter Property="Margin" Value="12,12,4,12"/></DataTrigger></Style.Triggers>
</Style>
<Style x:Key="NuListBody" TargetType="FrameworkElement">
  <Setter Property="Margin" Value="0,0,16,0"/>
  <Style.Triggers><DataTrigger Binding="{Binding ComputedVerticalScrollBarVisibility, RelativeSource={RelativeSource AncestorType=ScrollViewer}}" Value="Visible"><Setter Property="Margin" Value="0,0,4,0"/></DataTrigger></Style.Triggers>
</Style>
<Style x:Key="NuRow" TargetType="Border">
  <Setter Property="Background" Value="Transparent"/><Setter Property="BorderBrush" Value="{StaticResource NuLine}"/><Setter Property="BorderThickness" Value="0,0,0,1"/>
  <Setter Property="Padding" Value="20,6"/><Setter Property="MinHeight" Value="46"/>
</Style>

<Style x:Key="NuRowFocus" TargetType="ContentControl">
  <Setter Property="Focusable" Value="True"/><Setter Property="IsTabStop" Value="True"/><Setter Property="FocusVisualStyle" Value="{x:Null}"/>
  <Setter Property="Background" Value="Transparent"/><Setter Property="BorderThickness" Value="0,0,0,1"/><Setter Property="Padding" Value="20,4"/><Setter Property="MinHeight" Value="46"/>
  <Setter Property="HorizontalContentAlignment" Value="Stretch"/><Setter Property="VerticalContentAlignment" Value="Center"/>
  <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="ContentControl">
    <Grid>
      <Border x:Name="Body" Background="{TemplateBinding Background}" BorderBrush="{StaticResource NuLine}" BorderThickness="{TemplateBinding BorderThickness}" Padding="{TemplateBinding Padding}">
        <ContentPresenter HorizontalAlignment="{TemplateBinding HorizontalContentAlignment}" VerticalAlignment="{TemplateBinding VerticalContentAlignment}"/>
      </Border>
      <Border x:Name="Ring" CornerRadius="10" BorderBrush="{StaticResource NuAccentLight}" BorderThickness="3" Visibility="Collapsed" IsHitTestVisible="False"/>
    </Grid>
    <ControlTemplate.Triggers>
      <Trigger Property="IsMouseOver" Value="True"><Setter TargetName="Body" Property="Background" Value="#0CFFFFFF"/></Trigger>
      <Trigger Property="IsKeyboardFocused" Value="True"><Setter TargetName="Ring" Property="Visibility" Value="Visible"/><Setter TargetName="Body" Property="Background" Value="{StaticResource NuPanel2}"/></Trigger>
      <Trigger Property="IsEnabled" Value="False"><Setter Property="Opacity" Value="0.45"/></Trigger>
    </ControlTemplate.Triggers>
  </ControlTemplate></Setter.Value></Setter>
</Style>

<Style x:Key="NuToggle" TargetType="ToggleButton" BasedOn="{StaticResource F1Toggle}"/>
<Style x:Key="NuCombo" TargetType="ComboBox" BasedOn="{StaticResource F1Combo}"/>
<Style x:Key="NuCheck" TargetType="CheckBox" BasedOn="{StaticResource DarkCheck}"><Setter Property="Foreground" Value="{StaticResource NuText}"/></Style>
<Style x:Key="NuSlider" TargetType="Slider" BasedOn="{StaticResource F1Slider}"/>
<Style x:Key="NuBar" TargetType="ProgressBar" BasedOn="{StaticResource PrebuildBar}"/>
<Style x:Key="NuSearch" TargetType="TextBox" BasedOn="{StaticResource {x:Type TextBox}}">
  <Setter Property="FontSize" Value="16"/><Setter Property="Padding" Value="14,10"/><Setter Property="MinHeight" Value="44"/>
  <Setter Property="VerticalContentAlignment" Value="Center"/>
</Style>
"@
}

# ---- The XAML of the frame ------------------------------------------------------------------------------------------

# What stands in the place of a page that is not there or could not be built.
function Get-NuEmptyPageXaml([string]$Page) {
    return "<Grid x:Name=`"Nu${Page}Root`"><TextBlock x:Name=`"Nu${Page}Broken`" Style=`"{StaticResource NuMuted}`" Text=`"@@frame.broken@@`"/></Grid>"
}

# The face: top bar with the four tabs, the place of the pages, the line at the bottom. The marks in capitals are filled
# by Get-NuFaceXaml: today's styles, ours, and the five pages.
function Get-NuFrameXaml {
    $slots = ($NuPages | ForEach-Object { "      <Border x:Name=`"NuFrameSlot$_`" Padding=`"40,24`" Visibility=`"Collapsed`">@@NU_PAGE_$($_.ToUpperInvariant())@@</Border>" }) -join "`r`n"
    $tabs = ($NuTabs | ForEach-Object { "          <RadioButton x:Name=`"NuTab$_`" Style=`"{StaticResource NuTab}`" GroupName=`"NuTabs`" Content=`"@@frame.tab.$($_.ToLowerInvariant())@@`"/>" }) -join "`r`n"
    return @"
<Border xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation"
        xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml"
        x:Name="NuFrameRoot" Background="#0C0D10" BorderBrush="#2A2E37" BorderThickness="1"
        TextElement.Foreground="#F3F1EA" TextElement.FontFamily="Segoe UI Variable Text, Segoe UI, Microsoft YaHei UI" TextElement.FontSize="15">
  <Border.Resources>
@@NU_OLD_RESOURCES@@
@@NU_RESOURCES@@
  </Border.Resources>
  <Grid>
    <Grid.RowDefinitions><RowDefinition x:Name="NuFrameTopRow" Height="72"/><RowDefinition Height="Auto"/><RowDefinition Height="*"/><RowDefinition x:Name="NuFrameFootRow" Height="44"/></Grid.RowDefinitions>
    <Border Grid.RowSpan="4" IsHitTestVisible="False">
      <Border.Background>
        <RadialGradientBrush Center="0.85,-0.1" GradientOrigin="0.85,-0.1" RadiusX="0.75" RadiusY="0.6">
          <GradientStop Color="#FF211B0D" Offset="0"/><GradientStop Color="#00211B0D" Offset="0.62"/>
        </RadialGradientBrush>
      </Border.Background>
    </Border>
    <Grid x:Name="NuFrameBack" Grid.Row="2" Height="230" VerticalAlignment="Bottom" IsHitTestVisible="False">
      <Path Stretch="Fill" Fill="#0F1116" Data="M0,96 C110,52 210,84 330,66 C470,44 560,104 700,80 C840,54 930,0 1060,34 C1130,52 1170,40 1200,46 L1200,230 L0,230 Z"/>
      <Path Stretch="Fill" VerticalAlignment="Bottom" Height="120" Fill="#121419" Data="M0,46 C180,0 320,62 500,38 C700,10 820,74 980,44 C1080,24 1150,38 1200,22 L1200,120 L0,120 Z"/>
    </Grid>

    <Grid Grid.Row="0">
      <Grid.ColumnDefinitions><ColumnDefinition Width="Auto"/><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
      <Border Grid.ColumnSpan="3" Height="1" VerticalAlignment="Bottom" Background="{StaticResource NuLine}" IsHitTestVisible="False"/>
      <StackPanel Orientation="Horizontal" Margin="24,0,12,0" VerticalAlignment="Center" IsHitTestVisible="False">
        <Grid Width="34" Height="34">
          <Image x:Name="NuFrameIcon" Stretch="Uniform" RenderOptions.BitmapScalingMode="HighQuality" Visibility="Collapsed"/>
          <Viewbox x:Name="NuFrameMark">
            <Canvas Width="24" Height="24">
              <Path Data="M2,3 L8.2,3 L12,9.2 L15.8,3 L22,3 L15.2,12 L22,21 L15.8,21 L12,14.8 L8.2,21 L2,21 L8.8,12 Z" Fill="#F6A821"/>
            </Canvas>
          </Viewbox>
        </Grid>
        <TextBlock x:Name="NuFrameBrand" FontSize="18" FontWeight="Bold" Margin="10,0,0,0" VerticalAlignment="Center" Foreground="{StaticResource NuText}"/>
        <TextBlock x:Name="NuFrameVersion" FontSize="14" Margin="8,2,0,0" VerticalAlignment="Center" Foreground="{StaticResource NuTextMuted}"/>
      </StackPanel>
      <StackPanel x:Name="NuFrameTabs" Grid.Column="1" Orientation="Horizontal" HorizontalAlignment="Center" VerticalAlignment="Center">
        <ContentControl x:Name="NuFramePadPrev" Style="{StaticResource NuKey}" Content="LB" Margin="0,0,10,0" Visibility="Collapsed"/>
$tabs
        <ContentControl x:Name="NuFramePadNext" Style="{StaticResource NuKey}" Content="RB" Margin="10,0,0,0" Visibility="Collapsed"/>
      </StackPanel>
      <StackPanel Grid.Column="2" Orientation="Horizontal">
        <Border x:Name="NuFrameModeBox" Background="{StaticResource NuPanel}" BorderBrush="{StaticResource NuLine2}" BorderThickness="1" CornerRadius="10" Padding="3" Margin="0,0,12,0" VerticalAlignment="Center" Visibility="Collapsed" WindowChrome.IsHitTestVisibleInChrome="True" AutomationProperties.Name="@@frame.mode.name@@">
          <StackPanel Orientation="Horizontal">
            <RadioButton x:Name="NuFrameModeSimple" Style="{StaticResource NuChoice}" GroupName="NuFrameMode" Padding="11,4" MinHeight="30" FontSize="13.5" WindowChrome.IsHitTestVisibleInChrome="True" Content="@@frame.mode.simple@@"/>
            <RadioButton x:Name="NuFrameModeAdvanced" Style="{StaticResource NuChoice}" GroupName="NuFrameMode" Padding="11,4" MinHeight="30" FontSize="13.5" Margin="3,0,0,0" WindowChrome.IsHitTestVisibleInChrome="True" Content="@@frame.mode.advanced@@"/>
          </StackPanel>
        </Border>
        <Button x:Name="NuFrameMin" Style="{StaticResource ChromeBtn}" Content="&#xE921;" ToolTip="@@frame.min@@"/>
        <Button x:Name="NuFrameMax" Style="{StaticResource ChromeBtn}" Content="&#xE922;" ToolTip="@@frame.max@@"/>
        <Button x:Name="NuFrameClose" Style="{StaticResource ChromeCloseBtn}" Content="&#xE8BB;" ToolTip="@@frame.close@@"/>
      </StackPanel>
    </Grid>

    <Border x:Name="NuFrameUpdate" Grid.Row="1" Style="{StaticResource NuCardChosen}" Padding="18,10,12,10" Margin="40,12,40,0" Visibility="Collapsed">
      <DockPanel>
        <StackPanel DockPanel.Dock="Right" Orientation="Horizontal" VerticalAlignment="Center" Margin="16,0,0,0">
          <Button x:Name="NuFrameUpdateBtn" Style="{StaticResource NuBtnAccent}" Content="@@frame.update.now@@"/>
          <Button x:Name="NuFrameUpdateLater" Style="{StaticResource NuBtnGhost}" Content="@@frame.update.later@@" Margin="6,0,0,0"/>
        </StackPanel>
        <StackPanel VerticalAlignment="Center">
          <TextBlock x:Name="NuFrameUpdateTitle" Style="{StaticResource NuBody}" FontWeight="Bold"/>
          <TextBlock x:Name="NuFrameUpdateSub" Style="{StaticResource NuMuted}"/>
        </StackPanel>
      </DockPanel>
    </Border>

    <Grid x:Name="NuFramePages" Grid.Row="2">
$slots
      <Border x:Name="NuFrameOld"/>
      <Grid x:Name="NuFrameAsk" Visibility="Collapsed" Background="#C8050507" KeyboardNavigation.TabNavigation="Cycle" KeyboardNavigation.DirectionalNavigation="Cycle">
        <Border Style="{StaticResource NuCard}" BorderBrush="{StaticResource NuAccent}" MaxWidth="640" HorizontalAlignment="Center" VerticalAlignment="Center" Padding="32,28">
          <StackPanel>
            <TextBlock x:Name="NuFrameAskTitle" Style="{StaticResource NuH2}" FontSize="24"/>
            <TextBlock x:Name="NuFrameAskText" Style="{StaticResource NuMuted}" Margin="0,8,0,0"/>
            <WrapPanel x:Name="NuFrameAskButtons" Margin="0,22,0,-10"/>
          </StackPanel>
        </Border>
      </Grid>
    </Grid>

    <Grid Grid.Row="3" Background="#0A0B0D">
      <Border Height="1" VerticalAlignment="Top" Background="{StaticResource NuLine}" IsHitTestVisible="False"/>
      <Grid Margin="24,0">
        <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
        <TextBlock x:Name="NuFrameStatus" Text="@@frame.keys@@" FontSize="13.5" Foreground="{StaticResource NuTextMuted}" VerticalAlignment="Center" TextTrimming="CharacterEllipsis"/>
        <StackPanel x:Name="NuFrameGameBox" Grid.Column="1" Orientation="Horizontal" VerticalAlignment="Center" Margin="18,0,0,0" Visibility="Collapsed">
          <Ellipse x:Name="NuFrameGameDot" Width="8" Height="8" Fill="{StaticResource NuOk}" Margin="0,0,8,0" VerticalAlignment="Center"/>
          <TextBlock x:Name="NuFrameGame" FontSize="13.5" Foreground="{StaticResource NuTextMuted}" VerticalAlignment="Center"/>
        </StackPanel>
        <StackPanel x:Name="NuFrameHints" Grid.Column="2" Orientation="Horizontal" VerticalAlignment="Center" Margin="18,0,0,0" Visibility="Collapsed"/>
      </Grid>
    </Grid>

    <Canvas x:Name="NuFrameTipCanvas" Grid.RowSpan="4" IsHitTestVisible="False" Panel.ZIndex="200">
      <Border x:Name="NuFrameTip" Background="#F5101218" BorderBrush="{StaticResource NuAccent}" BorderThickness="1.5" CornerRadius="12" Padding="14,10" MaxWidth="460" Visibility="Collapsed">
        <TextBlock x:Name="NuFrameTipText" Style="{StaticResource NuBody}" FontSize="14" TextWrapping="Wrap"/>
      </Border>
    </Canvas>
  </Grid>
</Border>
"@
}

# The XAML of a page as its file gives it, or the empty page when it is named in $Empty, has no function, or threw.
function Get-NuPageXaml([string]$Page, [string[]]$Empty = @(), [hashtable]$Why = $null) {
    if ($Empty -notcontains $Page -and (Get-Command "Get-Nu${Page}Xaml" -ErrorAction SilentlyContinue)) {
        try {
            $x = [string](& "Get-Nu${Page}Xaml")
            if ($x.Trim()) { return $x }
            if ($Why) { $Why[$Page] = 'its XAML is empty' }
        } catch { if ($Why) { $Why[$Page] = $_.Exception.Message } }
    } elseif ($Why -and $Empty -notcontains $Page) { $Why[$Page] = "Get-Nu${Page}Xaml is not there" }
    return (Get-NuEmptyPageXaml $Page)
}

# The whole face as one piece of XAML, texts in. $Empty: pages to leave empty (one that does not build). $Later: pages whose place stays free.
function Get-NuFaceXaml([string[]]$Empty = @(), [hashtable]$Why = $null, [string[]]$Later = @()) {
    $old = Get-NuOldResourcesXaml
    if (-not $old.Trim()) { throw "today's styles were not found in today's window" }
    $x = Get-NuFrameXaml
    foreach ($p in $NuPages) { $x = $x.Replace("@@NU_PAGE_$($p.ToUpperInvariant())@@", $(if ($Later -contains $p) { '' } else { Get-NuPageXaml $p $Empty $Why })) }
    $x = Expand-NuMarks $x
    # (After the texts: today's styles have no marks, and ours none either.)
    return $x.Replace('@@NU_RESOURCES@@', (Get-NuResourcesXaml)).Replace('@@NU_OLD_RESOURCES@@', $old)
}

# ---- Building the face ----------------------------------------------------------------------------------------------

function Get-NuResource([string]$Key) {
    try { if ($script:NuRoot) { return $script:NuRoot.FindResource($Key) } } catch { }
    return $null
}

# Takes an element out of whatever holds it. True when it is free afterwards.
function Remove-NuFromParent($Element) {
    if (-not $Element) { return $false }
    $parent = $null
    try { $parent = $Element.Parent } catch { }
    if (-not $parent) { try { $parent = [Windows.Media.VisualTreeHelper]::GetParent($Element) } catch { } }
    if (-not $parent) { return $true }
    if ($parent -is [Windows.Controls.Panel]) { $parent.Children.Remove($Element); return $true }
    if ($parent -is [Windows.Controls.Decorator]) { $parent.Child = $null; return $true }
    if ($parent -is [Windows.Controls.ContentControl]) { $parent.Content = $null; return $true }
    if ($parent -is [Windows.Controls.ItemsControl]) { $parent.Items.Remove($Element); return $true }
    return $false
}

# Builds the face (again): the XAML of the frame and of every page, the table $nu, the wiring, the page that was open.
# A page whose XAML does not build is left empty and named in $script:NuState.Failed; the others are built.
# With $script:NuLater only the open page is built here; each other one when it is opened, or when the window has nothing else to do.
function Build-NuFace {
    $script:NuLang = Get-NuLanguage
    # Parts of today's window that were shown in the old face: set free, so that the new one can show them.
    foreach ($name in @($script:NuState.Moved.Keys)) { try { [void](Remove-NuFromParent (Get-OldPart $name)) } catch { } }
    $script:NuState.Moved = @{}
    $script:NuState.Built = $false
    $script:NuState.Failed = @{}
    $script:NuState.Errors = @{}
    $script:NuState.Ask = $null
    $script:NuState.Hints = ''
    $script:NuState.StatusSeen = $null
    Hide-NuHelpTip
    $script:NuState.Tips = @{}
    $script:NuState.RowLists = @{}
    $script:NuState.Idle.Clear()
    $why = @{}
    $root = $null
    $later = @(if ($script:NuLater) { $NuPages | Where-Object { $_ -ne $script:NuState.Page } })
    $face = Get-NuFaceXaml @() $why $later
    try { $root = [Windows.Markup.XamlReader]::Parse($face) }
    catch {
        # One page's XAML is wrong. Which: each page alone with the others empty.
        $later = @()
        $bad = @()
        foreach ($p in $NuPages) {
            $others = @($NuPages | Where-Object { $_ -ne $p })
            try { [void][Windows.Markup.XamlReader]::Parse((Get-NuFaceXaml $others)) } catch { $bad += $p; $why[$p] = $_.Exception.Message }
        }
        if (-not $bad.Count) { $bad = @($NuPages); foreach ($p in $NuPages) { $why[$p] = 'the pages do not build together (the same name twice?)' } }
        $face = Get-NuFaceXaml $bad
        $root = [Windows.Markup.XamlReader]::Parse($face)   # (throws when the frame itself is wrong: Enter-NuFace then leaves today's window as it is)
    }
    foreach ($p in @($why.Keys)) { $script:NuState.Failed[$p] = [string]$why[$p]; Write-Host "new face: page $p is left empty: $($why[$p])" }
    $nu.Clear()
    Add-NuNames $root $face
    $script:NuState.Later = $later
    $script:NuRoot = $root
    $script:NuXaml = $face
    if ($script:NuWindow) { $script:NuWindow.Content = $root }
    Connect-NuFrame
    foreach ($p in $later) { Invoke-NuWhenIdle ([scriptblock]::Create("Confirm-NuPageBuilt '$p'")) }
    foreach ($p in $NuPages) { if ($later -notcontains $p) { Connect-NuPage $p } }
    # Today's question over the page (shaders, textures ahead, the second engine's setup) is shown inside the new face: it
    # stands over the pages from the start and comes up when today's code opens it, with today's keys.
    if (Get-OldPart 'PrebuildOverlay') { try { [void](Move-OldPart 'PrebuildOverlay' 'NuFrameOld') } catch { Write-Host "new face: today's question is not taken over: $($_.Exception.Message)" } }
    $script:NuState.Built = $true
    if ($script:NuWindow -and $script:NuWindow.ActualWidth -gt 0) { Set-NuSize $script:NuWindow.ActualWidth $script:NuWindow.ActualHeight }
    Show-NuPage $script:NuState.Page
}

# The named controls of a piece that was built, into the table $nu.
function Add-NuNames($Root, [string]$Xaml) {
    foreach ($m in [regex]::Matches($Xaml, 'x:Name="(Nu[A-Za-z0-9_]+)"')) {
        $n = $m.Groups[1].Value
        $el = $Root.FindName($n)
        if ($null -ne $el) { $nu[$n] = $el }
    }
}

function Connect-NuPage([string]$Page) {
    if ($script:NuState.Failed.ContainsKey($Page)) { return }
    if (-not (Get-Command "Connect-Nu$Page" -ErrorAction SilentlyContinue)) { return }
    try { $null = & "Connect-Nu$Page" } catch { $script:NuState.Failed[$Page] = "wiring: $($_.Exception.Message)"; Write-Host "new face: page $Page is not wired: $($_.Exception.Message)" }
}

# Builds and wires a page that Build-NuFace left for later, and puts it into its place. Nothing is done where it is there already.
# (It is read by itself, outside the face, where a fixed look at the styles would find none: so it asks for them when it is put in.)
function Confirm-NuPageBuilt([string]$Page) {
    if (@($script:NuState.Later) -notcontains $Page) { return }
    $script:NuState.Later = @($script:NuState.Later | Where-Object { $_ -ne $Page })
    $slot = $nu["NuFrameSlot$Page"]
    if (-not $slot) { return }
    $why = @{}
    $root = $null
    foreach ($empty in $false, $true) {
        $x = if ($empty) { Get-NuEmptyPageXaml $Page } else { Get-NuPageXaml $Page @() $why }
        $x = (Expand-NuMarks $x).Trim() -replace '\{StaticResource ', '{DynamicResource ' -replace '\A<Grid ', '<Grid xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation" xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml" '
        try { $root = [Windows.Markup.XamlReader]::Parse($x); break } catch { if (-not $empty) { $why[$Page] = $_.Exception.Message } }
    }
    if ($why[$Page]) { $script:NuState.Failed[$Page] = [string]$why[$Page]; Write-Host "new face: page $Page is left empty: $($why[$Page])" }
    if (-not $root) { return }
    $slot.Child = $root
    Add-NuNames $root $x
    Connect-NuPage $Page
}

# The frame's own wiring: tabs, the three buttons of the window, the brand, the keys.
function Connect-NuFrame {
    if ($nu.NuFrameRoot) { $nu.NuFrameRoot.Add_PreviewMouseWheel({ param($s, $e) try { Invoke-NuWheelOnList $e } catch { } }) }
    foreach ($t in $NuTabs) {
        $tab = $nu["NuTab$t"]
        if (-not $tab) { continue }
        $tab.Tag = $t
        $tab.Add_Checked({ param($s, $e) if (-not $script:NuState.Showing) { Show-NuPage ([string]$s.Tag) } })
    }
    Read-NuMode
    if ($nu.NuFrameModeSimple) {
        $nu.NuFrameModeSimple.Add_Checked({ if (-not $script:NuState.ModeSyncing) { Set-NuMode 'simple' } })
        Set-NuHelpTip $nu.NuFrameModeSimple (Get-NuText 'frame.mode.tip')
    }
    if ($nu.NuFrameModeAdvanced) {
        $nu.NuFrameModeAdvanced.Add_Checked({ if (-not $script:NuState.ModeSyncing) { Set-NuMode 'advanced' } })
        Set-NuHelpTip $nu.NuFrameModeAdvanced (Get-NuText 'frame.mode.tip')
    }
    if ($nu.NuFrameModeBox) { Set-NuHelpTip $nu.NuFrameModeBox (Get-NuText 'frame.mode.tip') }
    $script:NuState.ModeStamp = ''
    Sync-NuModeUi
    if ($nu.NuFrameMin) { $nu.NuFrameMin.Add_Click({ if ($script:NuWindow) { $script:NuWindow.WindowState = 'Minimized' } }) }
    if ($nu.NuFrameMax) { $nu.NuFrameMax.Add_Click({ if ($script:NuWindow) { $script:NuWindow.WindowState = $(if ($script:NuWindow.WindowState -eq 'Maximized') { 'Normal' } else { 'Maximized' }) } }) }
    if ($nu.NuFrameClose) { $nu.NuFrameClose.Add_Click({ if ($script:NuWindow) { $script:NuWindow.Close() } }) }
    if ($nu.NuFrameUpdateBtn) { $nu.NuFrameUpdateBtn.Add_Click({ [void](Invoke-OldClick 'UpdateNowBtn'); Sync-NuFrameUpdate }) }
    if ($nu.NuFrameUpdateLater) { $nu.NuFrameUpdateLater.Add_Click({ [void](Invoke-OldClick 'UpdateLaterBtn'); Sync-NuFrameUpdate }) }
    $script:NuState.UpdateStamp = ''
    Sync-NuFrameUpdate
    if ($nu.NuFrameBrand) { $nu.NuFrameBrand.Text = 'Xiaohu' }
    if ($nu.NuFrameVersion) { $nu.NuFrameVersion.Text = $(if ($script:XiaohuVersion) { ($script:XiaohuVersion -replace '^(\d+\.\d+)\.0$', '$1') } else { '' }) }
    try {
        if ($nu.NuFrameIcon -and $headerIcon) { $nu.NuFrameIcon.Source = $headerIcon; $nu.NuFrameIcon.Visibility = 'Visible'; $nu.NuFrameMark.Visibility = 'Collapsed' }
    } catch { }
    Update-NuChrome
}

# A maximized window reaches past the screen by its border: kept inside, as today's does.
function Update-NuChrome {
    if (-not $script:NuWindow -or -not $script:NuRoot) { return }
    $max = $script:NuWindow.WindowState -eq 'Maximized'
    $script:NuRoot.Margin = if ($max) { New-Object Windows.Thickness(7) } else { New-Object Windows.Thickness(0) }
    if ($nu.NuFrameMax) { $nu.NuFrameMax.Content = if ($max) { [string][char]0xE923 } else { [string][char]0xE922 } }
}

# Below 1000 wide or 640 high the bars are lower and the pages have less air (spec, 2). Pages read $script:NuSmall.
function Set-NuSize([double]$Width, [double]$Height) {
    $small = ($Width -gt 0 -and $Width -lt 1000) -or ($Height -gt 0 -and $Height -lt 640)
    $changed = $small -ne $script:NuSmall
    $script:NuSmall = $small
    if ($nu.NuFrameTopRow) { $nu.NuFrameTopRow.Height = New-Object Windows.GridLength($(if ($small) { 56 } else { 72 })) }
    if ($nu.NuFrameFootRow) { $nu.NuFrameFootRow.Height = New-Object Windows.GridLength($(if ($small) { 34 } else { 44 })) }
    $pad = if ($small) { New-Object Windows.Thickness(24, 12, 24, 12) } else { New-Object Windows.Thickness(40, 24, 40, 24) }
    foreach ($p in $NuPages) { $slot = $nu["NuFrameSlot$p"]; if ($slot) { $slot.Padding = $pad } }
    if ($nu.NuFrameUpdate) { $nu.NuFrameUpdate.Margin = if ($small) { New-Object Windows.Thickness(24, 8, 24, 0) } else { New-Object Windows.Thickness(40, 12, 40, 0) } }
    try {
        if ($script:NuWindow) { $chrome = [Windows.Shell.WindowChrome]::GetWindowChrome($script:NuWindow); if ($chrome) { $chrome.CaptionHeight = $(if ($small) { 56 } else { 72 }) } }
    } catch { }
    Hide-NuHelpTip
    $script:NuState.ModeStamp = ''
    Sync-NuModeUi
    if ($changed -and $script:NuState.Built) { Request-NuRefresh }
}

# ---- The Simple | Advanced switch (off by itself; XIAOHU_LAUNCHER_ADVANCED=1 shows it) ------------------------------

function Test-NuModeOffered {
    return [bool]($script:NuState.ForceAdvanced -or "$($env:XIAOHU_LAUNCHER_ADVANCED)".Trim() -eq '1')
}

function Get-NuMode {
    if (-not (Test-NuModeOffered)) { return 'simple' }
    if ("$($script:NuMode)" -eq 'advanced') { return 'advanced' }
    return 'simple'
}

function Read-NuMode {
    $want = 'simple'
    try {
        if (Test-NuFn 'Read-LauncherIni') {
            $ini = Read-LauncherIni $script:SettingsDir
            if ("$($ini['ui_mode'])".Trim().ToLowerInvariant() -eq 'advanced') { $want = 'advanced' }
        }
    } catch { }
    $script:NuMode = $want
}

function Sync-NuModeUi {
    $offered = Test-NuModeOffered
    $mode = Get-NuMode
    $stamp = "$offered|$mode|$($script:NuSmall)"
    if ($stamp -eq [string]$script:NuState.ModeStamp) { return }
    $script:NuState.ModeStamp = $stamp
    if ($nu.NuFrameModeBox) {
        $nu.NuFrameModeBox.Visibility = if ($offered) { 'Visible' } else { 'Collapsed' }
    }
    $script:NuState.ModeSyncing = $true
    try {
        $pad = if ($script:NuSmall) { New-Object Windows.Thickness(8, 3, 8, 3) } else { New-Object Windows.Thickness(11, 4, 11, 4) }
        $fs = if ($script:NuSmall) { 12.5 } else { 13.5 }
        foreach ($pair in @(@('NuFrameModeSimple', ($mode -ne 'advanced')), @('NuFrameModeAdvanced', ($mode -eq 'advanced')))) {
            $b = $nu[$pair[0]]
            if (-not $b) { continue }
            $b.IsChecked = [bool]$pair[1]
            $b.Padding = $pad
            $b.FontSize = $fs
        }
        $tabPad = if ($offered -and $script:NuSmall) { New-Object Windows.Thickness(16, 9, 16, 13) } else { New-Object Windows.Thickness(28, 11, 28, 15) }
        foreach ($t in $NuTabs) { $tab = $nu["NuTab$t"]; if ($tab) { $tab.Padding = $tabPad } }
    } finally { $script:NuState.ModeSyncing = $false }
}

function Set-NuMode([string]$Mode, [switch]$NoSave) {
    $want = if ($Mode -eq 'advanced') { 'advanced' } else { 'simple' }
    $changed = ($want -ne [string]$script:NuMode)
    $script:NuMode = $want
    if (-not $NoSave -and -not $script:ReadOnlyMode -and (Test-NuFn 'Read-LauncherIni') -and (Test-NuFn 'Write-LauncherIni')) {
        try {
            $ini = Read-LauncherIni $script:SettingsDir
            $ini['ui_mode'] = $want
            Write-LauncherIni $script:SettingsDir $ini
        } catch { }
    }
    Hide-NuHelpTip
    $script:NuState.ModeStamp = ''
    Sync-NuModeUi
    if ($script:NuState.Built -and $changed) {
        if ($script:NuPlayState -is [hashtable]) { $script:NuPlayState.Dirty = $true; $script:NuPlayState.Stamp = '' }
        if ($script:NuSettingsState -is [hashtable]) { $script:NuSettingsState.Dirty = $true; $script:NuSettingsState.Shown = ''; $script:NuSettingsState.ListStamp = ''; $script:NuSettingsState.GroupsStamp = '' }
        Update-NuPage ([string]$script:NuState.Page)
    }
}

# ---- The one shared help card (500 ms mouse hover, instant keyboard focus, screen reader HelpText) ------------------

function Hide-NuHelpTip {
    if ($script:NuState.TipTimer) { try { $script:NuState.TipTimer.Stop() } catch { } }
    $script:NuState.TipPending = $null
    $script:NuState.TipShown = $null
    if ($nu.NuFrameTip -and "$($nu.NuFrameTip.Visibility)" -ne 'Collapsed') { $nu.NuFrameTip.Visibility = 'Collapsed' }
}

function Show-NuHelpTip($Target, [string]$Why = 'focus') {
    if (-not ($Target -is [Windows.FrameworkElement]) -or -not $nu.NuFrameTip -or -not $script:NuRoot) { Hide-NuHelpTip; return }
    $entry = $script:NuState.Tips[(Get-NuRef $Target)]
    if (-not $entry -or -not "$($entry.Text)".Trim()) { Hide-NuHelpTip; return }
    if ((Test-NuLive) -and -not $Target.IsVisible) { Hide-NuHelpTip; return }
    if ("$($Target.Visibility)" -ne 'Visible') { Hide-NuHelpTip; return }
    try { $pt = $Target.TranslatePoint((New-Object Windows.Point(0, 0)), $script:NuRoot) } catch { Hide-NuHelpTip; return }
    $nu.NuFrameTipText.Text = [string]$entry.Text
    $rw = if ($script:NuRoot.ActualWidth -gt 0) { [double]$script:NuRoot.ActualWidth } else { 1200.0 }
    $rh = if ($script:NuRoot.ActualHeight -gt 0) { [double]$script:NuRoot.ActualHeight } else { 800.0 }
    $maxW = [Math]::Max(240.0, [Math]::Min(460.0, $rw - 32.0))
    $nu.NuFrameTip.MaxWidth = $maxW
    $nu.NuFrameTip.Measure((New-Object Windows.Size($maxW, $rh)))
    $cw = [Math]::Max(1.0, [double]$nu.NuFrameTip.DesiredSize.Width)
    $ch = [Math]::Max(1.0, [double]$nu.NuFrameTip.DesiredSize.Height)
    $tw = [double]$Target.ActualWidth
    $th = [double]$Target.ActualHeight
    $topLim = if ($nu.NuFrameTopRow) { [double]$nu.NuFrameTopRow.Height.Value + 6.0 } else { 78.0 }
    $botLim = $rh - $(if ($nu.NuFrameFootRow) { [double]$nu.NuFrameFootRow.Height.Value } else { 44.0 }) - 8.0
    $gap = 6.0
    $x = [Math]::Max(16.0, [Math]::Min($pt.X + $(if ($tw -gt 520) { 16.0 } else { 0.0 }), $rw - $cw - 16.0))
    $y = 0.0
    if ($pt.Y + $th + $gap + $ch -le $botLim) {
        $y = $pt.Y + $th + $gap
    } elseif ($pt.Y - $gap - $ch -ge $topLim) {
        $y = $pt.Y - $gap - $ch
    } elseif ($pt.X + $tw + $gap + $cw -le $rw - 16.0) {
        $x = $pt.X + $tw + $gap
        $y = [Math]::Max($topLim, [Math]::Min($pt.Y, $botLim - $ch))
    } elseif ($pt.X - $gap - $cw -ge 16.0) {
        $x = $pt.X - $gap - $cw
        $y = [Math]::Max($topLim, [Math]::Min($pt.Y, $botLim - $ch))
    } else {
        $roomBelow = $botLim - ($pt.Y + $th)
        $roomAbove = $pt.Y - $topLim
        $y = if ($roomBelow -ge $roomAbove) { [Math]::Min($botLim - $ch, $pt.Y + $th + $gap) } else { [Math]::Max($topLim, $pt.Y - $gap - $ch) }
        $y = [Math]::Max($topLim, [Math]::Min($botLim - $ch, $y))
    }
    [Windows.Controls.Canvas]::SetLeft($nu.NuFrameTip, $x)
    [Windows.Controls.Canvas]::SetTop($nu.NuFrameTip, $y)
    $nu.NuFrameTip.Visibility = 'Visible'
    $script:NuState.TipShown = @{ El = $Target; Why = $Why; X = $x; Y = $y; W = $cw; H = $ch }
}

function Start-NuHelpTipTimer($Target) {
    if (-not $script:NuState.TipTimer) {
        $t = New-Object Windows.Threading.DispatcherTimer
        $t.Interval = [TimeSpan]::FromMilliseconds(500)
        $t.Add_Tick({
                $script:NuState.TipTimer.Stop()
                $p = $script:NuState.TipPending
                $script:NuState.TipPending = $null
                if ($p -and (-not (Test-NuLive) -or $p.IsMouseOver)) { Show-NuHelpTip $p 'mouse' }
            })
        $script:NuState.TipTimer = $t
    }
    $script:NuState.TipTimer.Stop()
    $script:NuState.TipPending = $Target
    $script:NuState.TipTimer.Start()
}

# Attaches an explanation sentence to the one shared help card (500 ms on mouse hover, at once on keyboard focus)
# and sets AutomationProperties.HelpText for screen readers. Calling with '' clears it.
function Set-NuHelpTip($Element, [string]$Text) {
    if (-not ($Element -is [Windows.FrameworkElement])) { return }
    $clean = "$Text".Trim()
    [Windows.Automation.AutomationProperties]::SetHelpText($Element, $clean)
    $id = Get-NuRef $Element
    $had = $script:NuState.Tips.ContainsKey($id)
    $script:NuState.Tips[$id] = @{ El = $Element; Text = $clean }
    if ($script:NuState.TipShown -and [object]::ReferenceEquals($script:NuState.TipShown.El, $Element)) {
        if ($clean) { Show-NuHelpTip $Element ([string]$script:NuState.TipShown.Why) } else { Hide-NuHelpTip }
    }
    if ($had) { return }
    $Element.Add_MouseEnter({
            param($s, $e)
            $ent = $script:NuState.Tips[(Get-NuRef $s)]
            if ($ent -and "$($ent.Text)".Trim()) { Start-NuHelpTipTimer $s }
        })
    $Element.Add_MouseLeave({
            param($s, $e)
            if ($script:NuState.TipPending -and [object]::ReferenceEquals($script:NuState.TipPending, $s)) {
                if ($script:NuState.TipTimer) { $script:NuState.TipTimer.Stop() }
                $script:NuState.TipPending = $null
            }
            if ($script:NuState.TipShown -and [object]::ReferenceEquals($script:NuState.TipShown.El, $s) -and $script:NuState.TipShown.Why -eq 'mouse') { Hide-NuHelpTip }
        })
    $Element.Add_PreviewMouseDown({ param($s, $e) Hide-NuHelpTip })
    $Element.Add_GotKeyboardFocus({
            param($s, $e)
            if ($script:NuState.TipTimer) { $script:NuState.TipTimer.Stop() }
            $script:NuState.TipPending = $null
            if ([Windows.Input.Mouse]::LeftButton -eq [Windows.Input.MouseButtonState]::Pressed) { return }
            $ent = $script:NuState.Tips[(Get-NuRef $s)]
            if ($ent -and "$($ent.Text)".Trim()) { Show-NuHelpTip $s 'focus' }
        })
    $Element.Add_LostKeyboardFocus({
            param($s, $e)
            if ($script:NuState.TipShown -and [object]::ReferenceEquals($script:NuState.TipShown.El, $s)) { Hide-NuHelpTip }
        })
    $Element.Add_IsVisibleChanged({
            param($s, $e)
            if (-not $s.IsVisible) {
                if ($script:NuState.TipPending -and [object]::ReferenceEquals($script:NuState.TipPending, $s)) { Hide-NuHelpTip }
                elseif ($script:NuState.TipShown -and [object]::ReferenceEquals($script:NuState.TipShown.El, $s)) { Hide-NuHelpTip }
            }
        })
}

# ---- Pages and tabs -------------------------------------------------------------------------------------------------

function Get-NuPage { return [string]$script:NuState.Page }

# Whether there is a function of this name. Asked of the functions alone: Get-Command looks a name that is not there up in
# every folder of the PATH and in every module, and holds the window for it.
function Test-NuFn([string]$Name) { return [bool](Test-Path -LiteralPath "function:\$Name") }

# Whether the face stands in its window and may put work behind the next picture. In a test and for a picture it may not:
# there everything is done at once, in order.
function Test-NuLive { return [bool]($script:NuOn -and $script:NuWindow) }

# Whether things may move: not where Windows has its animations turned off, nor where WPF draws without the card (a remote
# desktop), where each frame of a movement costs more than it gives.
function Test-NuMoves {
    try { return [bool]((Test-NuLive) -and [Windows.SystemParameters]::ClientAreaAnimation -and ([Windows.Media.RenderCapability]::Tier -shr 16) -gt 0) } catch { return $false }
}

# Runs $Work soon, on this thread, behind what is pressed and drawn first. False where that is not to be had (no window).
function Start-NuSoon([scriptblock]$Work, [string]$Priority = 'Background') {
    if (-not (Test-NuLive)) { return $false }
    try { [void]$script:NuWindow.Dispatcher.BeginInvoke([Windows.Threading.DispatcherPriority]$Priority, [Action]$Work); return $true } catch { return $false }
}

# Whether the open page has been on the screen long enough to be read at all. The page before the game is a question with its big button in the
# focus: a second Enter on Play, or the second press of a double click, would answer it before anybody has seen it. Its buttons ask this.
# (In a test and for a picture there is no such time.)
function Test-NuReadable {
    if (-not (Test-NuLive)) { return $true }
    return [bool](-not $script:NuState.Opening -and $script:NuState.ShownAt -and ((Get-Date) - $script:NuState.ShownAt).TotalMilliseconds -ge 500)
}

# Opens a page. Before is no tab: while it is open the tab Play is the lit one.
# In the window the tab lights up and the page takes the focus at once; what the page shows is brought up to date right
# behind that picture, and the page then comes up softly (Complete-NuPageOpen). Nothing waits for the movement: what is
# pressed meanwhile goes to the page.
function Show-NuPage([string]$Page) {
    if ($NuPages -notcontains $Page) { return }
    Hide-NuHelpTip
    Confirm-NuPageBuilt $Page
    $was = [string]$script:NuState.Page
    if ($script:NuState.Built -and $was -ne $Page -and (Test-NuFn "Close-Nu$was")) { try { $null = & "Close-Nu$was" } catch { } }
    $script:NuState.Page = $Page
    $script:NuState.Showing = $true
    try {
        foreach ($p in $NuPages) {
            $slot = $nu["NuFrameSlot$p"]
            if (-not $slot) { continue }
            if ($p -ne $Page -and $slot.Opacity -ne 1) { $slot.BeginAnimation([Windows.UIElement]::OpacityProperty, $null); $slot.Opacity = 1 }   # (left while it was coming up)
            $slot.Visibility = if ($p -eq $Page) { 'Visible' } else { 'Collapsed' }
        }
        $lit = if ($Page -eq 'Before') { 'Play' } else { $Page }
        foreach ($t in $NuTabs) { $tab = $nu["NuTab$t"]; if ($tab) { $tab.IsChecked = ($t -eq $lit) } }
    } finally { $script:NuState.Showing = $false }
    if (-not $script:NuState.Built) { return }
    if ($was -ne $Page) { $script:NuState.ShownAt = Get-Date }
    Set-NuHints @()
    $slot = $nu["NuFrameSlot$Page"]
    if ($was -ne $Page -and $slot -and (Test-NuLive)) {
        $script:NuState.Opening = $Page
        $slot.BeginAnimation([Windows.UIElement]::OpacityProperty, $null)
        $slot.Opacity = 0
        if (Start-NuSoon { Complete-NuPageOpen }) {
            Set-NuFocus $Page
            $script:NuState.FocusPut = [Windows.Input.Keyboard]::FocusedElement
            return
        }
        $script:NuState.Opening = ''
        $slot.Opacity = 1
    }
    Update-NuPage $Page
    Set-NuFocus $Page
}

# The second half of Show-NuPage in the window: what the page shows, and the page itself. Where another page was opened
# meanwhile, that one.
function Complete-NuPageOpen {
    $page = [string]$script:NuState.Opening
    if (-not $page) { return }
    $script:NuState.Opening = ''
    $slot = $nu["NuFrameSlot$page"]
    try {
        Update-NuPage $page
        # (The focus again where only now something can take it; never away from where the player has put it.)
        $at = [Windows.Input.Keyboard]::FocusedElement
        if ($null -eq $at -or [object]::ReferenceEquals($at, $script:NuWindow) -or ($script:NuState.FocusFell -and [object]::ReferenceEquals($at, $script:NuState.FocusPut))) { Set-NuFocus $page }
        Connect-NuWheel $page
        $script:NuState.ShownAt = Get-Date
    } finally {
        if ($slot) {
            if (-not (Test-NuMoves) -or -not (Start-NuSoon { Start-NuPageFade } 'Loaded')) { $slot.Opacity = 1 }
        }
    }
}

# The open page comes up in 140 ms, begun only when it is laid out and drawn, so that nothing of the movement is lost.
function Start-NuPageFade {
    foreach ($p in $NuPages) {
        $slot = $nu["NuFrameSlot$p"]
        if (-not $slot -or $slot.Opacity -ne 0 -or $p -eq $script:NuState.Opening) { continue }
        $slot.Opacity = 1
        if ($p -ne $script:NuState.Page) { continue }
        $up = New-Object Windows.Media.Animation.DoubleAnimation(0.0, 1.0, (New-Object Windows.Duration([TimeSpan]::FromMilliseconds(140))))
        $up.EasingFunction = New-Object Windows.Media.Animation.QuadraticEase
        $up.FillBehavior = 'Stop'
        $slot.BeginAnimation([Windows.UIElement]::OpacityProperty, $up)
    }
}

# The focus of a page as it opens: what Get-Nu<Page>Focus gives (a page with more than one view), else the control named
# Nu<Page>Focus, else the first that can take it, else its tab.
function Set-NuFocus([string]$Page) {
    try {
        $script:NuState.FocusFell = $false
        # (A question over the page has the keys, whatever opens behind it.)
        if ($script:NuState.Ask) { if ($nu.NuFrameAskButtons.Children.Count) { [void]$nu.NuFrameAskButtons.Children[0].Focus() }; return }
        $first = $null
        if (Test-NuFn "Get-Nu${Page}Focus") { try { $first = & "Get-Nu${Page}Focus" } catch { $first = $null } }
        if (-not $first) { $first = $nu["Nu${Page}Focus"] }
        if ($first -and $first.IsEnabled -and $first.Visibility -eq 'Visible' -and $first.Focusable) { [void]$first.Focus(); return }
        $slot = $nu["NuFrameSlot$Page"]
        if ($slot -and $slot.MoveFocus((New-Object Windows.Input.TraversalRequest([Windows.Input.FocusNavigationDirection]::First)))) { return }
        $tab = $nu["NuTab$(if ($Page -eq 'Before') { 'Play' } else { $Page })"]
        if ($tab) { $script:NuState.FocusFell = $true; [void]$tab.Focus() }   # (nothing on the page could take it yet)
    } catch { }
}

# Refreshes one page now. A page that throws is said once in the status line and left alone until it works again.
function Update-NuPage([string]$Page) {
    if (-not $script:NuState.Built -or $script:NuState.Failed.ContainsKey($Page)) { return }
    if (@($script:NuState.Later) -contains $Page) { return }   # (not built yet: it is refreshed when it opens)
    if (-not (Get-Command "Update-Nu$Page" -ErrorAction SilentlyContinue)) { return }
    try { $null = Use-OneAnswer { & "Update-Nu$Page" }; $script:NuState.Errors.Remove($Page) }
    catch {
        $said = [string]$_.Exception.Message
        if ([string]$script:NuState.Errors[$Page] -ne $said) {
            $script:NuState.Errors[$Page] = $said
            Write-Host "new face: page $Page did not refresh: $said"
            try { Set-Status (Get-NuText 'frame.failed' @($said)) } catch { }
        }
    }
}

# Asks for a refresh soon: once, however often it is asked. Without a name: the open page.
function Request-NuRefresh([string]$Page = '') {
    if (-not $Page) { $Page = [string]$script:NuState.Page }
    $script:NuState.Refresh[$Page] = $true
    # In the window it comes right behind the picture that shows the press, not at the next beat (up to 0.4 s later). What
    # a refresh itself asks for waits for the beat, so that nothing runs in a circle.
    if (-not $script:NuState.Soon -and -not $script:NuState.Refreshing) { $script:NuState.Soon = [bool](Start-NuSoon { Step-NuRefresh }) }
}
function Step-NuRefresh {
    $script:NuState.Soon = $false
    if (-not $script:NuState.Built -or $script:NuState.Refreshing) { return }
    $asked = @($script:NuState.Refresh.Keys)
    $script:NuState.Refresh = @{}
    $script:NuState.Refreshing = $true
    try { foreach ($p in $asked) { Update-NuPage $p } } finally { $script:NuState.Refreshing = $false }
}

function Step-NuTab([int]$By) {
    $lit = if ($script:NuState.Page -eq 'Before') { 'Play' } else { [string]$script:NuState.Page }
    $at = [Math]::Max(0, [Array]::IndexOf($NuTabs, $lit))
    $to = $NuTabs[($at + $By + $NuTabs.Count) % $NuTabs.Count]
    Show-NuPage $to
    if ($nu["NuTab$to"]) { [void]$nu["NuTab$to"].Focus() }
}

# Back: closes the question; else the page's own step back (Invoke-Nu<Page>Back, true when it took one); else from
# Before to Play; else to the tab of the open page.
function Invoke-NuBack {
    if ($script:NuState.Ask) { Complete-NuAsk (@($script:NuState.Ask.Buttons).Count - 1); return }
    $page = [string]$script:NuState.Page
    if (Test-NuFn "Invoke-Nu${page}Back") { try { if (& "Invoke-Nu${page}Back") { return } } catch { } }
    if ($page -eq 'Before') { Show-NuPage 'Play'; return }
    if ($nu["NuTab$page"]) { [void]$nu["NuTab$page"].Focus() }
}

# Play from anywhere (Ctrl+Enter, and Home outside a text box): the page Play with the focus on its big button; $Press
# presses it as well.
function Invoke-NuPlay([switch]$Press) {
    Show-NuPage 'Play'
    if ($script:NuState.Opening -eq 'Play') { Update-NuPage 'Play' }   # (whether it can be pressed now is asked now)
    $btn = if ((Test-NuModeOffered) -and (Get-NuMode) -eq 'advanced' -and $nu.NuPlayAdvGoBtn) { $nu.NuPlayAdvGoBtn } else { $nu.NuPlayBtn }
    if (-not $btn) { return }
    [void]$btn.Focus()
    if ($Press -and $btn.IsEnabled) { $btn.RaiseEvent((New-Object Windows.RoutedEventArgs -ArgumentList ([Windows.Controls.Primitives.ButtonBase]::ClickEvent))) }
}

# The keys that belong to the frame. Everything else goes on to the control that has the focus.
function Invoke-NuKey($e, $Mods = $null) {
    $key = if ($e.Key -eq 'System') { [string]$e.SystemKey } else { [string]$e.Key }
    $mods = if ($null -ne $Mods) { $Mods } else { [Windows.Input.Keyboard]::Modifiers }   # ($Mods: tests only)
    $ctrl = [bool]($mods -band [Windows.Input.ModifierKeys]::Control)
    $shift = [bool]($mods -band [Windows.Input.ModifierKeys]::Shift)
    $at = [Windows.Input.Keyboard]::FocusedElement
    $inText = $at -is [Windows.Controls.Primitives.TextBoxBase]
    $list = $null
    try { $list = Get-PadOpenList $at } catch { }
    if ($key -eq 'Escape') {
        if ($list) { return }   # (an open list closes itself)
        Invoke-NuBack; $e.Handled = $true; return
    }
    if ($script:NuState.Ask) { return }
    # (A key held down is one press: a button that is pressed again and again by it answers what comes after it.)
    if ($e.IsRepeat -and -not $inText -and $key -in 'Return', 'Enter', 'Space') { $e.Handled = $true; return }
    if (-not $ctrl -and -not $list -and (Test-NuRow $at)) {
        $way = switch ($key) { 'Return' { 'Choose' } 'Enter' { 'Choose' } 'Space' { 'Choose' } 'Left' { 'Left' } 'Right' { 'Right' } default { '' } }
        if ($way -and (Invoke-NuRowKey $at $way)) { $e.Handled = $true; return }
    }
    if ($ctrl -and $key -eq 'Tab') { Step-NuTab $(if ($shift) { -1 } else { 1 }); $e.Handled = $true; return }
    if ($ctrl -and $key -match '^(D|NumPad)([1-4])$') { Show-NuPage $NuTabs[[int]$Matches[2] - 1]; $e.Handled = $true; return }
    if ($ctrl -and $key -eq 'M' -and (Test-NuModeOffered)) { Set-NuMode $(if ((Get-NuMode) -eq 'advanced') { 'simple' } else { 'advanced' }); $e.Handled = $true; return }
    if ($ctrl -and $key -eq 'F') {
        $search = $nu["Nu$($script:NuState.Page)Search"]
        if ($search -and $search.IsEnabled) { [void]$search.Focus(); $e.Handled = $true }
        return
    }
    if ($ctrl -and ($key -eq 'Return' -or $key -eq 'Enter')) { Invoke-NuPlay -Press; $e.Handled = $true; return }
    if ($key -eq 'F5') { try { Start-Readings } catch { }; Request-NuRefresh; $e.Handled = $true; return }
    if ($key -eq 'Home' -and -not $inText -and -not $list -and -not $ctrl) { Invoke-NuPlay; $e.Handled = $true; return }
}

# ---- The line at the bottom: status, the game, what the pad's buttons do --------------------------------------------

# What the pad's buttons do on the open page now (CONTRACT.md, 9). Shown while a controller is there.
function Set-NuHints([object[]]$Hints) {
    $all = @($Hints | Where-Object { $_ })
    $all += if ($script:NuState.Page -eq 'Before') { @{ Pad = 'B'; Text = 'frame.pad.back' } } else { @{ Pad = 'LB RB'; Text = 'frame.pad.tab' } }
    $stamp = "$($script:NuLang)|" + (($all | ForEach-Object { "$($_.Pad)=$($_.Text)=$($_.Press)" }) -join '|')
    $script:NuState.PadPress = @{}
    foreach ($h in $all) { if ($h.Press) { $script:NuState.PadPress[[string]$h.Pad] = [string]$h.Press } }
    if ($stamp -eq $script:NuState.Hints -or -not $nu.NuFrameHints) { return }
    $script:NuState.Hints = $stamp
    $nu.NuFrameHints.Children.Clear()
    $keyStyle = Get-NuResource 'NuKey'
    foreach ($h in $all) {
        foreach ($name in ([string]$h.Pad -split ' ')) {
            $key = New-Object Windows.Controls.ContentControl
            if ($keyStyle) { $key.Style = $keyStyle }
            $key.Content = $name
            $key.Margin = New-Object Windows.Thickness(14, 0, 0, 0)
            [void]$nu.NuFrameHints.Children.Add($key)
        }
        $text = New-Object Windows.Controls.TextBlock
        $text.Text = Get-NuText ([string]$h.Text)
        $text.FontSize = 13.5
        $text.FontWeight = 'SemiBold'
        $text.Margin = New-Object Windows.Thickness(7, 0, 4, 0)
        $text.VerticalAlignment = 'Center'
        [void]$nu.NuFrameHints.Children.Add($text)
    }
}

# Whether anything a page shows can have changed since it last read it, for next to nothing: the time stamps of the files the
# settings, the launcher's choices and Native's own menu lie in, and which of today's states is the one in force. A page whose
# stamp is the same leaves its reading (files opened and taken apart, lists made) undone. It also changes each time the window
# comes to the front again, so that what was done outside is seen then. '' in a test: there every look is a whole one.
$script:NuLook = @{ Key = ''; Title = ''; Front = 0; WasFront = $true }
function Get-NuFileTime([string]$Path) { if (-not $Path) { return '-' }; try { return [string][IO.File]::GetLastWriteTimeUtc($Path).Ticks } catch { return '?' } }
function Get-NuRef($Object) { if ($null -eq $Object) { return 0 }; return [Runtime.CompilerServices.RuntimeHelpers]::GetHashCode($Object) }
function Get-NuLookStamp {
    if (-not (Test-NuLive)) { return '' }
    $l = $script:NuLook
    $path = Get-SettingsPath
    $key = "$path|$(Get-NuFileTime $path)|$($script:Engine)"
    if ($key -cne $l.Key) {
        $l.Key = $key; $l.Title = ''
        if (Test-NuFn 'Get-NativePlace') { try { $l.Title = [string](Get-NativePlace (Read-VictorySettingsMap $path) $repo).Title } catch { } }
    }
    $own = if ($l.Title) { "$(Get-NuFileTime "$($l.Title)\settings.ini")/$(Get-NuFileTime "$($l.Title)\menu_style.ini")" } else { '' }
    return "$key|$(Get-NuFileTime "$($script:SettingsDir)\$IniName")|$own|$($l.Front)|$($script:NuLang)|$($script:NuSmall)|$(Test-NuModeOffered)|$(Get-NuMode)|$($script:Mode)|$(Get-NuRef $script:Readings)|$(Get-NuRef $script:F1Model)|$([bool]$script:EngineBusy)|$([bool]$script:LaunchEnabled)|$([bool]$script:ReadOnlyMode)"
}

# Keeps the top-level update card in sync with today's UpdateBanner across every page (Play, Before, Mods, Settings, Help).
function Sync-NuFrameUpdate {
    if (-not $nu.NuFrameUpdate) { return }
    if ($script:UpdatePendingBanner -and (Test-NuFn 'Show-PendingUpdateBanner') -and (Test-NuFn 'Test-GameRunningForUpdate')) {
        if (-not (Test-GameRunningForUpdate)) { Show-PendingUpdateBanner }
    }
    $shown = Test-OldShown 'UpdateBanner'
    if (-not $shown) {
        if ($script:NuState.UpdateStamp -ne 'off') {
            $script:NuState.UpdateStamp = 'off'
            $nu.NuFrameUpdate.Visibility = 'Collapsed'
        }
        return
    }
    $title = Get-OldText 'UpdateBannerTitle'
    if ($script:NuLang -ne 'en' -and $title -cmatch '^Xiaohu ([^\s]+) is out\. Download now\?$') {
        $title = Get-NuText 'frame.update.prompt' @($Matches[1])
    }
    $far = if (Test-OldShown 'UpdateProgressBar') { [int](Get-OldValue 'UpdateProgressBar') } else { -1 }
    $sub = "$(Get-OldText 'UpdateBannerSub')$(if ($far -ge 0) { "  $far %" })".Trim()
    $canNow = [bool]((Test-OldShown 'UpdateNowBtn') -and (Test-OldEnabled 'UpdateNowBtn'))
    $canLater = [bool](Test-OldShown 'UpdateLaterBtn')
    $nowText = Get-OldText 'UpdateNowBtn'
    if (-not $nowText -or $nowText -ceq 'Update now') { $nowText = Get-NuText 'frame.update.now' }
    $laterText = Get-OldText 'UpdateLaterBtn'
    if (-not $laterText -or $laterText -ceq 'Later') { $laterText = Get-NuText 'frame.update.later' }
    $stamp = "$($script:NuLang)|$title|$sub|$canNow|$nowText|$canLater|$laterText"
    if ($stamp -ceq [string]$script:NuState.UpdateStamp) { return }
    $script:NuState.UpdateStamp = $stamp
    $nu.NuFrameUpdateTitle.Text = $title
    $nu.NuFrameUpdateSub.Text = $sub
    $nu.NuFrameUpdateSub.Visibility = if ($sub) { 'Visible' } else { 'Collapsed' }
    $nu.NuFrameUpdateBtn.Content = $nowText
    $nu.NuFrameUpdateBtn.Visibility = if ($canNow) { 'Visible' } else { 'Collapsed' }
    $nu.NuFrameUpdateLater.Content = $laterText
    $nu.NuFrameUpdateLater.Visibility = if ($canLater) { 'Visible' } else { 'Collapsed' }
    $nu.NuFrameUpdate.Visibility = 'Visible'
}

# What the frame does by itself, about twice a second (CONTRACT.md, 11), and then the refresh of the open page.
function Update-NuFrame {
    if (-not $script:NuState.Built) { return }
    $script:NuState.Beat = ([int]$script:NuState.Beat + 1) % 100000
    Sync-NuModeUi
    Sync-NuFrameUpdate
    # (Developers: the watcher of the window's thread. Players do not have its file.)
    if ($env:XIAOHU_UI_WATCH -and $script:NuWindow -and -not $script:NuState.Watched) {
        $script:NuState.Watched = $true
        try { $watch = Join-Path $repo 'scripts\tests\ui\watch.ps1'; if (Test-Path -LiteralPath $watch) { . $watch; Start-NuWatch } } catch { Write-Host "new face: not watched: $($_.Exception.Message)" }
    }
    # Today's status text, for ten seconds after it changes; else what the keyboard does.
    $said = Get-OldText 'StatusText'
    if ($null -eq $script:NuState.StatusSeen) { $script:NuState.StatusSeen = $said }
    elseif ($said -ne $script:NuState.StatusSeen) { $script:NuState.StatusSeen = $said; $script:NuState.StatusAt = Get-Date }
    if ($nu.NuFrameStatus) {
        $show = if ($said -and ((Get-Date) - $script:NuState.StatusAt).TotalSeconds -lt 10) { $said } else { Get-NuText 'frame.keys' }
        if ($nu.NuFrameStatus.Text -ne $show) { $nu.NuFrameStatus.Text = $show; $nu.NuFrameStatus.ToolTip = $show }
    }
    # Whether the game runs, in today's words.
    if ($nu.NuFrameGameBox) {
        $runs = "$($script:GameStateNow)" -eq 'run'
        $nu.NuFrameGameBox.Visibility = if ($runs) { 'Visible' } else { 'Collapsed' }
        if ($runs -and $nu.NuFrameGame.Text -ne "$($script:GameStateSaid)") { $nu.NuFrameGame.Text = "$($script:GameStateSaid)" }
    }
    # The hints for the pad: only while a controller is there.
    $pad = [bool]($script:Pad -and $script:Pad.Slot -ge 0)
    $padSeen = if ($pad) { 'Visible' } else { 'Collapsed' }
    foreach ($n in 'NuFramePadPrev', 'NuFramePadNext', 'NuFrameHints') { if ($nu[$n] -and $nu[$n].Visibility -ne $padSeen) { $nu[$n].Visibility = $padSeen } }
    # Today's question over the page: the focus goes into it when it comes up, and back to the page when it goes.
    $asks = Test-OldShown 'PrebuildOverlay'
    if ($nu.NuFrameOld -and $asks -ne [bool]$script:NuState.OldAsks) {
        $script:NuState.OldAsks = $asks
        if ($asks) {
            $at = [Windows.Input.Keyboard]::FocusedElement
            if (-not ($at -is [Windows.DependencyObject] -and $nu.NuFrameOld.IsAncestorOf($at))) { try { [void]$nu.NuFrameOld.MoveFocus((New-Object Windows.Input.TraversalRequest([Windows.Input.FocusNavigationDirection]::First))) } catch { } }
        } else { Set-NuFocus ([string]$script:NuState.Page) }
    }
    # A start of the game that went wrong is said on the page Play: that page opens for it, once each time it comes up.
    $failed = Test-OldShown 'EngineFailCard'
    if ($failed -ne [bool]$script:NuState.FailSeen) {
        $script:NuState.FailSeen = $failed
        if ($failed -and -not $asks) { Show-NuPage 'Play'; try { $nu.NuPlayOldHost.UpdateLayout(); [void](Get-OldPart 'EngineFailAgainBtn').Focus() } catch { } }   # ("Try again", not the first button: that one changes the engine)
    }
    # The accent colour the player chose reaches our copy of today's styles.
    try {
        $theirs = $ui.RootBorder.Resources['AccentPalette']; $ours = $script:NuRoot.Resources['AccentPalette']
        if ($theirs -and $ours -and -not [object]::ReferenceEquals($theirs.Tag, $ours.Tag)) { $ours.Tag = $theirs.Tag }
    } catch { }
    # The language, looked at every few seconds and only when the settings file changed: the face is built again in it.
    if ($script:NuState.Beat % 8 -eq 0 -and (Get-Command Get-FileStamp -ErrorAction SilentlyContinue)) {
        $stamp = ''
        try { $stamp = Get-FileStamp (Get-SettingsPath) } catch { }
        if ($stamp -ne $script:NuState.SetStamp) {
            $first = -not $script:NuState.SetStamp
            $script:NuState.SetStamp = $stamp
            if (-not $first -and (Get-NuLanguage) -ne $script:NuLang) { Build-NuFace; return }
        }
    }
    if ($script:NuWindow) { $front = [bool]$script:NuWindow.IsActive; if ($front -and -not $script:NuLook.WasFront) { $script:NuLook.Front++ }; $script:NuLook.WasFront = $front }
    # The pages not opened yet are laid out out of sight, one a beat, so that the first opening of each only has to show it.
    Connect-NuWheel ([string]$script:NuState.Page)
    if ($script:NuWindow -and $script:NuWindow.IsVisible -and -not [object]::ReferenceEquals($script:NuState.AheadOf, $script:NuRoot)) {
        if (-not $script:NuState.AheadOf -and (Test-NuFn 'Start-NuBeforeAhead')) { Start-NuBeforeAhead }
        $script:NuState.AheadOf = $script:NuRoot
        $script:NuState.AheadLeft = @($NuPages | Where-Object { $_ -ne $script:NuState.Page })
        foreach ($p in $script:NuState.AheadLeft) { Invoke-NuWhenIdle { Step-NuPageAhead } }
    }
    # Work made ahead: one piece a beat, when the window has nothing else to do.
    if ($script:NuState.Idle.Count -and $script:NuWindow) { try { [void]$script:NuWindow.Dispatcher.BeginInvoke([Windows.Threading.DispatcherPriority]::ApplicationIdle, [Action] { Step-NuIdle }) } catch { } }
    $page = [string]$script:NuState.Page
    foreach ($p in @($script:NuState.Refresh.Keys)) { if ($p -ne $page) { Update-NuPage $p } }
    $script:NuState.Refresh = @{}
    Update-NuPage $page
}

# ---- The small question over the page -------------------------------------------------------------------------------

# One sentence and at most three buttons: @{ Text = '...'; Accent = $true; Do = { ... } }. Esc and B choose the last.
function Show-NuAsk([string]$Title, [string]$Text = '', [object[]]$Buttons = @()) {
    if (-not $nu.NuFrameAsk) { return }
    Hide-NuHelpTip
    $script:NuState.Ask = @{ Buttons = @($Buttons); Focus = [Windows.Input.Keyboard]::FocusedElement }
    $nu.NuFrameAskTitle.Text = $Title
    $nu.NuFrameAskText.Text = $Text
    $nu.NuFrameAskText.Visibility = if ($Text) { 'Visible' } else { 'Collapsed' }
    $nu.NuFrameAskButtons.Children.Clear()
    $i = 0
    $first = $null
    foreach ($b in @($Buttons)) {
        $btn = New-Object Windows.Controls.Button
        $btn.Content = [string]$b.Text
        $style = Get-NuResource $(if ($b.Accent) { 'NuBtnAccent' } else { 'NuBtn' })
        if ($style) { $btn.Style = $style }
        $btn.Margin = New-Object Windows.Thickness(0, 0, 12, 10)
        $btn.Tag = $i
        $btn.Add_Click({ param($s, $e) Complete-NuAsk ([int]$s.Tag) })
        [void]$nu.NuFrameAskButtons.Children.Add($btn)
        if (-not $first) { $first = $btn }
        $i++
    }
    $nu.NuFrameAsk.Visibility = 'Visible'
    if ($nu.NuFrameTabs) { $nu.NuFrameTabs.IsEnabled = $false }   # (it is answered first: over another page it would be a question about nothing there)
    try { $nu.NuFrameAsk.UpdateLayout(); if ($first) { [void]$first.Focus() } } catch { }
}

function Hide-NuAsk {
    Hide-NuHelpTip
    $ask = $script:NuState.Ask
    $script:NuState.Ask = $null
    if ($script:NuState.AnswerFrame) { $script:NuState.AnswerFrame.Continue = $false }   # (whoever waits for the answer goes on)
    if ($nu.NuFrameAsk) { $nu.NuFrameAsk.Visibility = 'Collapsed' }
    if ($nu.NuFrameTabs) { $nu.NuFrameTabs.IsEnabled = $true }
    try { if ($ask -and $ask.Focus -is [Windows.UIElement]) { [void]$ask.Focus.Focus() } else { Set-NuFocus ([string]$script:NuState.Page) } } catch { }
}

# The window is going: an open question is answered by its last button, and where code waits for the answer it goes on with that.
function Stop-NuAsk {
    if ($script:NuState.Ask) { Complete-NuAsk (@($script:NuState.Ask.Buttons).Count - 1) }
    if ($script:NuState.AnswerFrame) { $script:NuState.AnswerFrame.Continue = $false }
}

function Complete-NuAsk([int]$Index) {
    $ask = $script:NuState.Ask
    Hide-NuAsk
    if (-not $ask -or $Index -lt 0 -or $Index -ge @($ask.Buttons).Count) { return }
    $do = $ask.Buttons[$Index].Do
    if ($do) { & $do }
}

# ---- A question that waits for its answer ---------------------------------------------------------------------------

# The small question, asked so that the code that asks waits for the answer as it waits for a box: the window goes on
# turning meanwhile. Gives back the place of the button pressed (the last one for Esc and B); -1 where there is no
# window of ours to ask in. $script:NuState.AnswerNow (tests): that button is pressed at once.
function Read-NuAsk([string]$Title, [string]$Text = '', [string[]]$Buttons = @(), [int]$Accent = 0) {
    $now = $script:NuState.AnswerNow
    if ($null -eq $now -and (-not $script:NuOn -or -not $script:NuWindow)) { return -1 }
    $script:NuState.Answer = -1
    $script:NuState.AnswerFrame = New-Object Windows.Threading.DispatcherFrame
    $list = @(for ($i = 0; $i -lt $Buttons.Count; $i++) { @{ Text = $Buttons[$i]; Accent = ($i -eq $Accent); Do = [scriptblock]::Create("`$script:NuState.Answer = $i") } })
    Show-NuAsk $Title $Text $list
    try {
        if ($null -ne $now) { Complete-NuAsk ([int]$now) }
        elseif ($script:NuState.Ask) { [Windows.Threading.Dispatcher]::PushFrame($script:NuState.AnswerFrame) }
    } finally { $script:NuState.AnswerFrame = $null }
    return [int]$script:NuState.Answer
}

# Today's mods code asks by a box and waits (Confirm-NativeMods: the risk before the first mod, the mod helper, all
# mods on, a copy of the saves that failed). With the new face on, the same words are the small question: the first
# paragraph is its title, Yes and No its buttons, No for Esc as in the box. Without our window (a test, a picture,
# today's face) today's function answers as ever; it is kept here before ours takes its name.
$script:NuOldConfirmNativeMods = $null
try { $script:NuOldConfirmNativeMods = (Get-Command Confirm-NativeMods -CommandType Function -ErrorAction Stop).ScriptBlock } catch { }
function Confirm-NativeMods([string]$Text) {
    $script:EngineAsked = $Text
    if ($SelfTest -or ($null -eq $script:NuState.AnswerNow -and (-not $script:NuOn -or -not $script:NuState.Built))) {
        if ($script:NuOldConfirmNativeMods) { return [bool](& $script:NuOldConfirmNativeMods $Text) }
        return $false
    }
    $parts = @("$Text" -split "(\r?\n){2,}" | Where-Object { "$_".Trim() })
    $title = if ($parts.Count) { [string]$parts[0] } else { '' }
    $rest = if ($parts.Count -gt 1) { ($parts[1..($parts.Count - 1)] -join "`n`n") } else { '' }
    return ((Read-NuAsk $title $rest @((Get-NuText 'frame.yes'), (Get-NuText 'frame.no')) 0) -eq 0)
}

# ---- The fence of the tests and the pictures -----------------------------------------------------------------------
# In a self-test and for a picture nothing of today's launcher that reaches outside may run by a page's doing: no game,
# no program, no fetch, no folder or web page opened, no file picker, no copy of the saves, no mod put in or taken out.
# A page's test proves what its buttons call with stand-ins of its own, inside its own script block; those stand
# nearer and win. What a test forgot to stand in for ends here instead of in the player's files: the name and what it
# was given are noted in $NuFencedCalls, and nothing is done. The bridges that press today's controls note and do
# nothing likewise (today's handlers open pickers and folders).
$NuFenced = 'Start-Game', 'Start-GameNow', 'Start-NativeGame', 'Start-NativeTune', 'Start-Preload', 'Start-Report', 'Start-Readings',
'Start-UpdateCheck', 'Start-UpdateInstall', 'Start-Background', 'Start-TexturesAhead', 'Stop-TexturesAhead', 'Invoke-DeleteTexturesAhead',
'Set-TexturesAheadChoice', 'Set-TexturesAheadWorld', 'Start-BrowseModInstall', 'Install-BrowseMod', 'Remove-BrowseMod', 'Set-BrowseModEnabled',
'Invoke-BrowseModToggle', 'Invoke-BrowseModRemove', 'Invoke-SetNativeMods', 'Switch-NativeMod', 'Move-NativeModAway', 'Invoke-CopyWrongPlaceMods',
'Start-BuiltinReplayEditorInstall', 'Start-BuiltinReplayEditorFfmpeg', 'Invoke-BuiltinReplayEditorRemove', 'Invoke-ToggleModFavourite',
'Invoke-BrowseModsSaveBackup', 'Start-NativeSavesAgain', 'Invoke-NativeXessFetch', 'Invoke-RefreshModsCatalog', 'Request-BrowseCardImage',
'Request-ReadyLook', 'Open-WebAddress', 'Open-Guide', 'Open-Kbm', 'Open-Logs', 'Open-Path', 'Open-BrowseSafeUrl', 'Add-LauncherShortcut',
'Invoke-Ask', 'Invoke-F1SettingChange', 'Set-ShaderFolder', 'Set-PreparedDrive', 'Switch-LauncherFace', 'Save-TxPlayAsked', 'Invoke-FirstRun', 'Close-FirstRun', 'Start-FirstRunPart'
$NuFencedCalls = New-Object System.Collections.Generic.List[string]
# Dot-sourced inside the run that is to be fenced (". $NuFence"), so that the stand-ins belong to that run alone.
$NuFence = {
    foreach ($NuFenceName in $NuFenced) {
        Set-Item -Path "function:$NuFenceName" -Value ([scriptblock]::Create("[void]`$NuFencedCalls.Add(('$NuFenceName ' + (`$args -join ' ')).Trim())"))
    }
    $script:NuState.DryOld = $true
}

# ---- The bridges to today's window (CONTRACT.md, 7 B and C) ---------------------------------------------------------

function Get-OldPart([string]$Name) {
    if ($ui -and $Name -and $ui.ContainsKey($Name)) { return $ui[$Name] }
    return $null
}

# Presses today's button: its handler runs as if the player had pressed it. False when it is not there or not enabled.
function Invoke-OldClick([string]$Name) {
    $el = Get-OldPart $Name
    if (-not $el -or -not $el.IsEnabled) { return $false }
    if ($script:NuState.DryOld) { [void]$NuFencedCalls.Add("Invoke-OldClick $Name"); return $true }
    $el.RaiseEvent((New-Object Windows.RoutedEventArgs -ArgumentList ([Windows.Controls.Primitives.ButtonBase]::ClickEvent)))
    return $true
}

# Sets today's toggle, check box or radio button as a press does: the new state first, then its click.
function Set-OldChecked([string]$Name, [bool]$On) {
    $el = Get-OldPart $Name
    if (-not ($el -is [Windows.Controls.Primitives.ToggleButton]) -or -not $el.IsEnabled) { return $false }
    if ([bool]$el.IsChecked -eq $On) { return $true }
    if ($script:NuState.DryOld) { [void]$NuFencedCalls.Add("Set-OldChecked $Name $On"); return $true }
    $el.IsChecked = $On
    $el.RaiseEvent((New-Object Windows.RoutedEventArgs -ArgumentList ([Windows.Controls.Primitives.ButtonBase]::ClickEvent)))
    return $true
}

# Chooses in today's combo box: by place (a number), else by the Tag or the text of an item.
function Set-OldChosen([string]$Name, $Which) {
    $el = Get-OldPart $Name
    if (-not ($el -is [Windows.Controls.Primitives.Selector]) -or -not $el.IsEnabled) { return $false }
    if ($script:NuState.DryOld) { [void]$NuFencedCalls.Add("Set-OldChosen $Name $Which"); return $true }
    if ($Which -is [int]) {
        if ($Which -lt 0 -or $Which -ge $el.Items.Count) { return $false }
        $el.SelectedIndex = $Which
        return $true
    }
    for ($i = 0; $i -lt $el.Items.Count; $i++) {
        $item = $el.Items[$i]
        $tag = ''; $text = "$item"
        try { if ($null -ne $item.Tag) { $tag = "$($item.Tag)" } } catch { }
        try { if ($null -ne $item.Content) { $text = "$($item.Content)" } } catch { }
        if ($tag -eq "$Which" -or $text -eq "$Which") { $el.SelectedIndex = $i; return $true }
    }
    return $false
}

function Set-OldText([string]$Name, [string]$Text) {
    $el = Get-OldPart $Name
    if (-not ($el -is [Windows.Controls.TextBox])) { return $false }
    if ($script:NuState.DryOld) { [void]$NuFencedCalls.Add("Set-OldText $Name $Text"); return $true }
    $el.Text = $Text
    return $true
}

# The text today's control shows, as a string; '' when it is not there.
function Get-OldText([string]$Name) {
    $el = Get-OldPart $Name
    if (-not $el) { return '' }
    try {
        if ($el -is [Windows.Controls.TextBlock] -or $el -is [Windows.Controls.TextBox]) { return [string]$el.Text }
        if ($el -is [Windows.Controls.Primitives.Selector]) {
            $item = $el.SelectedItem
            if ($null -eq $item) { return '' }
            try { if ($null -ne $item.Content) { return "$($item.Content)" } } catch { }
            return "$item"
        }
        if ($el -is [Windows.Controls.HeaderedContentControl]) { return "$($el.Header)" }
        if ($el -is [Windows.Controls.ContentControl]) { return "$($el.Content)" }
    } catch { }
    return ''
}

# IsChecked, Value or SelectedIndex, whichever today's control has; $null when it is not there.
function Get-OldValue([string]$Name) {
    $el = Get-OldPart $Name
    if (-not $el) { return $null }
    if ($el -is [Windows.Controls.Primitives.ToggleButton]) { return [bool]$el.IsChecked }
    if ($el -is [Windows.Controls.Primitives.RangeBase]) { return [double]$el.Value }
    if ($el -is [Windows.Controls.Primitives.Selector]) { return [int]$el.SelectedIndex }
    return $null
}

# Whether today's launcher would show this now: it and what holds it in today's window are set visible. Today's pages
# (Page...) do not count: which of them is open says nothing, since none is on screen.
function Test-OldShown([string]$Name) {
    $el = Get-OldPart $Name
    if (-not $el) { return $false }
    for ($at = $el; $at -is [Windows.FrameworkElement]; $at = $at.Parent) {
        # (Today's content is outside the window, and a part we took over sits in a place of ours: neither says anything.)
        if ($at -is [Windows.Window] -or ($at -ne $el -and "$($at.Name)" -like 'Nu*')) { break }
        if ($at -ne $el -and "$($at.Name)" -like 'Page*') { continue }
        if ($at.Visibility -ne 'Visible') { return $false }
    }
    return $true
}

function Test-OldEnabled([string]$Name) {
    $el = Get-OldPart $Name
    return [bool]($el -and $el.IsEnabled)
}

# Shows a part of today's window inside the new one: taken out of where it is and put into the Border, ContentControl
# or Panel of ours named $HostName. Its handlers and its entry in $ui go with it.
function Move-OldPart([string]$Name, [string]$HostName) {
    $el = Get-OldPart $Name
    $to = $nu[$HostName]
    if (-not $el -or -not $to) { return $false }
    if (-not (Remove-NuFromParent $el)) { return $false }
    if ($to -is [Windows.Controls.Decorator]) { $to.Child = $el }
    elseif ($to -is [Windows.Controls.ContentControl]) { $to.Content = $el }
    elseif ($to -is [Windows.Controls.Panel]) { [void]$to.Children.Add($el) }
    else { return $false }
    $script:NuState.Moved[$Name] = $HostName
    return $true
}

# The same for a card of today's page Play or a whole page of today's: without the air its old place gave it.
function Move-OldCard([string]$Name, [string]$HostName, [double]$Below = 12) {
    if (-not (Move-OldPart $Name $HostName)) { return $false }
    try { (Get-OldPart $Name).Margin = New-Object Windows.Thickness(0, 0, 0, $Below) } catch { }
    return $true
}

# ---- Rows that take the focus whole, and work made ahead ------------------------------------------------------------

# A row of the style NuRowFocus takes the focus as one thing (spec, 8); its controls inside are not focusable. Enter,
# Space and A act on its control, left and right change it. The control is the first of the row: the radio buttons of
# a choice, a switch or check box, a list, a slider, or a button.
function Test-NuRow($Element) {
    if (-not ($Element -is [Windows.Controls.ContentControl])) { return $false }
    $style = Get-NuResource 'NuRowFocus'
    return [bool]($style -and [object]::ReferenceEquals($Element.Style, $style))
}

function Get-NuRowControls($Row) {
    $found = New-Object System.Collections.Generic.List[object]
    $walk = {
        param($node)
        foreach ($child in @([Windows.LogicalTreeHelper]::GetChildren($node))) {
            if (-not ($child -is [Windows.FrameworkElement]) -or $child.Visibility -ne 'Visible') { continue }
            if ($child -is [Windows.Controls.Primitives.ButtonBase] -or $child -is [Windows.Controls.ComboBox] -or $child -is [Windows.Controls.Slider]) { if ($child.IsEnabled) { $found.Add($child) }; continue }
            & $walk $child
        }
    }
    & $walk $Row
    return $found.ToArray()
}

# $Way: Choose, Left or Right. True when the row had something to do with it. A radio button and a switch are set as a
# press sets them: the new state, then the click.
function Invoke-NuRowKey($Row, [string]$Way) {
    $all = @(Get-NuRowControls $Row)
    if (-not $all.Count) { return $false }
    $click = { param($c) $c.RaiseEvent((New-Object Windows.RoutedEventArgs -ArgumentList ([Windows.Controls.Primitives.ButtonBase]::ClickEvent))) }
    $first = $all[0]
    if ($first -is [Windows.Controls.RadioButton]) {
        $radios = @($all | Where-Object { $_ -is [Windows.Controls.RadioButton] })
        $at = -1
        for ($i = 0; $i -lt $radios.Count; $i++) { if ($radios[$i].IsChecked) { $at = $i } }
        $to = if ($Way -eq 'Left') { $at - 1 } elseif ($Way -eq 'Right') { $at + 1 } else { ($at + 1) % $radios.Count }
        if ($to -ge 0 -and $to -lt $radios.Count -and $to -ne $at) { $radios[$to].IsChecked = $true; & $click $radios[$to] }
        return $true
    }
    if ($first -is [Windows.Controls.Primitives.ToggleButton]) {
        $want = if ($Way -eq 'Left') { $false } elseif ($Way -eq 'Right') { $true } else { -not [bool]$first.IsChecked }
        if ([bool]$first.IsChecked -ne $want) { $first.IsChecked = $want; & $click $first }
        return $true
    }
    if ($first -is [Windows.Controls.ComboBox]) {
        if ($Way -eq 'Choose') {
            # The list opens with the focus in it; when it closes the focus is the row's again.
            $id = [Runtime.CompilerServices.RuntimeHelpers]::GetHashCode($first)
            if (-not $script:NuState.RowLists.ContainsKey($id)) {
                $script:NuState.RowLists[$id] = $true
                $first.Add_DropDownClosed({
                        param($s, $e)
                        $s.Focusable = $false
                        for ($at = $s.Parent; $at -is [Windows.FrameworkElement]; $at = $at.Parent) { if (Test-NuRow $at) { [void]$at.Focus(); break } }
                    })
            }
            $first.Focusable = $true
            [void]$first.Focus()
            $first.IsDropDownOpen = $true
            return $true
        }
        $to = $first.SelectedIndex + $(if ($Way -eq 'Left') { -1 } else { 1 })
        if ($to -ge 0 -and $to -lt $first.Items.Count) { $first.SelectedIndex = $to }
        return $true
    }
    if ($first -is [Windows.Controls.Slider]) {
        if ($Way -eq 'Choose') { return $false }
        $step = if ($first.SmallChange -gt 0) { $first.SmallChange } else { 1 }
        $first.Value = [Math]::Max($first.Minimum, [Math]::Min($first.Maximum, $first.Value + $(if ($Way -eq 'Left') { -$step } else { $step })))
        return $true
    }
    if ($Way -eq 'Choose') { & $click $first; return $true }
    return $false
}

# The wheel over a closed list turns the page and not the list: nobody means to choose another order, or another setting, by reading on.
function Get-NuClosedList($At) {
    for ($n = 0; $At -and $n -lt 60; $n++) {
        if ($At -is [Windows.Controls.ComboBox]) { if ($At.IsDropDownOpen) { return $null }; return $At }
        $At = if ($At -is [Windows.Media.Visual]) { [Windows.Media.VisualTreeHelper]::GetParent($At) } else { [Windows.LogicalTreeHelper]::GetParent($At) }
    }
    return $null
}
function Invoke-NuWheelOnList($e) {
    Hide-NuHelpTip
    $list = Get-NuClosedList $e.OriginalSource
    if (-not $list) { return }
    $e.Handled = $true
    for ($at = [Windows.Media.VisualTreeHelper]::GetParent($list); $at; $at = [Windows.Media.VisualTreeHelper]::GetParent($at)) {
        if ($at -is [Windows.Controls.ScrollViewer] -and $at.ScrollableHeight -gt 0) { $at.ScrollToVerticalOffset($at.VerticalOffset - 96.0 * $e.Delta / 120.0); return }
    }
}

# The wheel turns a page softly: where WPF jumps 48 dots, the page glides to the new place in 130 ms, and a further turn
# goes on from there. A fine turn (a touch pad sends many small ones) and a part that turns by itself are left to WPF.
$script:NuGlide = @{ El = $null; From = 0.0; To = 0.0; Set = 0.0; Clock = $null; Tick = $null }
function Connect-NuWheel([string]$Page) {
    $Scroll = $nu["Nu${Page}Scroll"]
    if (-not ($Scroll -is [Windows.Controls.ScrollViewer]) -or [object]::ReferenceEquals($script:NuState.Wheels[$Page], $Scroll)) { return }
    $script:NuState.Wheels[$Page] = $Scroll   # (once for each build of the face)
    $Scroll.Add_PreviewMouseWheel({ param($s, $e) try { Invoke-NuWheel $s $e } catch { } })
}
function Invoke-NuWheel($Scroll, $e) {
    Hide-NuHelpTip
    if ($e.Handled -or [Math]::Abs($e.Delta) -lt 120 -or [Windows.Input.Mouse]::Captured -or [Windows.Input.Keyboard]::Modifiers -ne 'None' -or -not (Test-NuMoves)) { return }
    for ($at = $e.OriginalSource; $at -and -not [object]::ReferenceEquals($at, $Scroll);) {
        if ($at -is [Windows.Controls.ScrollViewer] -and $at.ScrollableHeight -gt 0) { return }
        $at = if ($at -is [Windows.Media.Visual]) { [Windows.Media.VisualTreeHelper]::GetParent($at) } else { [Windows.LogicalTreeHelper]::GetParent($at) }
    }
    $g = $script:NuGlide
    $now = $Scroll.VerticalOffset
    $base = if ($g.Clock -and [object]::ReferenceEquals($g.El, $Scroll)) { $g.To } else { $now }
    $to = [Math]::Max(0.0, [Math]::Min([double]$Scroll.ScrollableHeight, $base - 96.0 * $e.Delta / 120.0))
    $e.Handled = $true
    if ($to -eq $now) { return }
    $g.El = $Scroll; $g.From = $now; $g.Set = $now; $g.To = $to
    if ($g.Clock) { $g.Clock.Restart(); return }
    $g.Clock = [Diagnostics.Stopwatch]::StartNew()
    if (-not $g.Tick) { $g.Tick = [EventHandler] { try { Step-NuGlide } catch { Stop-NuGlide } } }
    [Windows.Media.CompositionTarget]::add_Rendering($g.Tick)
}
function Step-NuGlide {
    $g = $script:NuGlide
    if (-not $g.Clock) { Stop-NuGlide; return }
    # (Something else has moved the page meanwhile, a hand on its bar or the focus: that counts.)
    if ([Math]::Abs($g.El.VerticalOffset - $g.Set) -gt 1.5) { Stop-NuGlide; return }
    $t = [Math]::Min(1.0, $g.Clock.Elapsed.TotalMilliseconds / 130.0)
    $g.Set = $g.From + ($g.To - $g.From) * (1 - (1 - $t) * (1 - $t))
    $g.El.ScrollToVerticalOffset($g.Set)
    $g.El.UpdateLayout()
    $g.Set = $g.El.VerticalOffset
    if ($t -ge 1) { Stop-NuGlide }
}
function Stop-NuGlide {
    $g = $script:NuGlide
    if ($g.Tick) { [Windows.Media.CompositionTarget]::remove_Rendering($g.Tick) }
    $g.Clock = $null; $g.El = $null
}

# Work that makes something ahead (the first rows of a long list), for when nothing else is to do: one piece at a time,
# after the window is on screen. Each piece short; it may never run (no window) and must look whether its controls
# are still there. Forgotten when the face is built again: Connect-Nu<Page> asks anew.
function Invoke-NuWhenIdle([scriptblock]$Work) {
    if ($Work) { [void]$script:NuState.Idle.Add($Work) }
}
function Step-NuIdle {
    if (-not $script:NuState.Idle.Count -or $script:NuState.Opening) { return }   # (a page is opening: later)
    $work = $script:NuState.Idle[0]
    $script:NuState.Idle.RemoveAt(0)
    try { $null = & $work } catch { Write-Host "new face: work made ahead did not run: $($_.Exception.Message)" }
}

# One page laid out before it is opened: its styles are read and its controls made, which is most of a first opening. It is
# hidden while that happens and gone again before the next picture. What it shows is not asked for: that starts at its opening.
function Step-NuPageAhead {
    $page, $rest = @($script:NuState.AheadLeft)
    $script:NuState.AheadLeft = @($rest)
    if (-not $page -or $page -eq $script:NuState.Page) { return }
    $slot = $nu["NuFrameSlot$page"]
    if (-not $slot -or -not $nu["Nu${page}Root"] -or "$($slot.Visibility)" -ne 'Collapsed') { return }
    try { $slot.Visibility = 'Hidden'; $slot.UpdateLayout() } finally { if ($page -ne $script:NuState.Page) { $slot.Visibility = 'Collapsed' } }
}

# ---- The pad --------------------------------------------------------------------------------------------------------

# While the new face is on, a press of the pad comes here: today's timer calls Invoke-PadAction by its name, and this
# definition stands after today's. Moving and pressing is today's Invoke-PadPress; the tabs and Back are ours.
function Invoke-NuPadAction([string]$Press) {
    if (-not $script:NuState.Built -or -not $script:NuRoot) { return }
    $room = if ($script:NuState.Ask) { $nu.NuFrameAsk } elseif ($nu.NuFrameOld -and (Test-OldShown 'PrebuildOverlay')) { $nu.NuFrameOld } else { $script:NuRoot }
    $at = [Windows.Input.Keyboard]::FocusedElement
    if ($Press -in 'Choose', 'Left', 'Right' -and (Test-NuRow $at) -and -not (Get-PadOpenList $at) -and (Invoke-NuRowKey $at $Press)) { return }
    if (Invoke-PadPress $Press $room) { return }
    switch -Wildcard ($Press) {
        'Back' { Invoke-NuBack }
        'Prev' { if ($room -eq $script:NuRoot) { Step-NuTab -1 } }
        'Next' { if ($room -eq $script:NuRoot) { Step-NuTab 1 } }
        'Scroll*' {
            $scroll = $nu["Nu$($script:NuState.Page)Scroll"]
            if ($scroll -is [Windows.Controls.ScrollViewer]) { $scroll.ScrollToVerticalOffset($scroll.VerticalOffset + $(if ($Press -eq 'ScrollUp') { -40 } else { 40 })) }
        }
        'Menu' { if ($room -eq $script:NuRoot) { Invoke-NuPlay } }
        default {
            # X and Y press what the page named in Set-NuHints; Y without a name goes to the page's search (spec, 4).
            if ($room -ne $script:NuRoot) { return }
            $name = [string]$script:NuState.PadPress[$Press]
            if ($name -and $nu[$name] -and $nu[$name].IsEnabled) { $nu[$name].RaiseEvent((New-Object Windows.RoutedEventArgs -ArgumentList ([Windows.Controls.Primitives.ButtonBase]::ClickEvent))) }
            elseif ($Press -eq 'Y') { $search = $nu["Nu$($script:NuState.Page)Search"]; if ($search -and $search.IsEnabled) { [void]$search.Focus() } }
        }
    }
}
function Invoke-PadAction([string]$Press) { Invoke-NuPadAction $Press }

# X, Y and Menu: today's reading of the pad hands over all of its buttons; only these three had no name. Given here, so
# that today's code is as it was without the new face.
try {
    if ($PadBits -is [System.Collections.IDictionary]) { foreach ($NuPadMore in @(@('Menu', 0x10), @('X', 0x4000), @('Y', 0x8000))) { if (-not $PadBits.Contains($NuPadMore[0])) { $PadBits[$NuPadMore[0]] = $NuPadMore[1] } } }
} catch { }

# ---- The window -----------------------------------------------------------------------------------------------------

# The window is today's window itself ($window): its content is taken out and the new face put in. So everything that
# belongs to the window stays today's and proven: closing and what is asked before it, minimising while the game runs,
# the boxes today's code shows with the window as their owner, the one-launcher-per-folder mark, the pad's timer.
# Today's content (the root of $ui) lives on outside the window as the model behind the new face.

# The keys, before today's window sees them: today's window has its own (Ctrl+1 to 9 and Ctrl+0 for its pages, Ctrl+Enter for
# its PLAY), which would act on pages that are not on screen.
function Invoke-NuPreKey($e) {
    if (-not $script:NuOn -or -not $script:NuState.Built) { return }
    $in = $e.StagingItem.Input
    if (-not ($in -is [Windows.Input.KeyEventArgs]) -or $in.RoutedEvent -ne [Windows.Input.Keyboard]::PreviewKeyDownEvent) { return }
    if (-not $window.IsActive) { return }
    # Today's question over the page has its keys in today's window (Esc, Enter, Ctrl+Enter): left to it.
    if ($ui.PrebuildOverlay -and $ui.PrebuildOverlay.Visibility -eq 'Visible') { return }
    Invoke-NuKey $in
    if ($in.Handled) { $e.Cancel(); return }
    $key = if ($in.Key -eq 'System') { [string]$in.SystemKey } else { [string]$in.Key }
    $ctrl = [bool]([Windows.Input.Keyboard]::Modifiers -band [Windows.Input.ModifierKeys]::Control)
    if ($ctrl -and $key -match '^(D[0-9]|NumPad[0-9]|Return|Enter)$') { $e.Cancel() }
}

# Puts the new face into today's window, before it is shown. Where the face does not build, nothing is changed and
# today's launcher opens as ever: a fault here never leaves the player without a launcher.
function Enter-NuFace {
    $script:NuOn = $false
    $script:NuWindow = $null
    $oldRoot = $window.Content
    try {
        # (Today's controls find each other by name through the window; outside it they need the names themselves.)
        try { $names = [Windows.NameScope]::GetNameScope($window); if ($names -and $oldRoot -is [Windows.DependencyObject] -and -not [Windows.NameScope]::GetNameScope($oldRoot)) { [Windows.NameScope]::SetNameScope($oldRoot, $names) } } catch { }
        $took = [Diagnostics.Stopwatch]::StartNew()
        $script:NuLater = $true
        $null = Build-NuFace
        $script:NuState.BuildMs = [int]$took.ElapsedMilliseconds
        if (-not $script:NuRoot) { throw 'nothing was built' }
        $window.Content = $script:NuRoot
        $script:NuWindow = $window
    } catch {
        Write-Host "new face: not built, today's launcher opens instead: $($_.Exception.Message)"
        try { if ($window.Content -ne $oldRoot) { $window.Content = $oldRoot } } catch { }
        $script:NuWindow = $null
        return
    }
    $script:NuOn = $true
    if ($script:StartClock) { Add-StartMark 'the face and its open page' }
    try {
        $window.Background = Get-NuResource 'NuInk'
        $wa = [System.Windows.SystemParameters]::WorkArea
        $window.MinWidth = [Math]::Min(960, [Math]::Max(640, $wa.Width - 24))
        $window.MinHeight = [Math]::Min(520, [Math]::Max(420, $wa.Height - 24))
    } catch { }
    $window.Add_StateChanged({ try { Update-NuChrome } catch { } })
    # (Closed while a question waits for its answer: that is its last button, as Esc is. Whoever waited would wait for ever, without a window.)
    $window.Add_Closed({ try { Stop-NuAsk } catch { } })
    $window.Add_SizeChanged({ try { Set-NuSize $window.ActualWidth $window.ActualHeight } catch { } })
    $window.Add_ContentRendered({ try { Set-NuSize $window.ActualWidth $window.ActualHeight; Set-NuFocus ([string]$script:NuState.Page) } catch { } })
    try { [Windows.Input.InputManager]::Current.Add_PreProcessInput({ param($s, $e) try { Invoke-NuPreKey $e } catch { } }) } catch { Write-Host "new face: its keys are not wired: $($_.Exception.Message)" }
    $script:NuTimer = New-Object Windows.Threading.DispatcherTimer
    $script:NuTimer.Interval = [TimeSpan]::FromMilliseconds(400)
    $script:NuTimer.Add_Tick({
            # (Drawn and alive: the next start needs no care.)
            if ($script:NuState.OpenMark) { $script:NuState.OpenMark = $false; try { Set-NewFaceKey $script:SettingsDir $NewFaceOpenKey '' } catch { } }
            try { Update-NuFrame } catch { }
        })
    # Until then launcher.ini says that the new face is being opened: where that never ends, the next start takes the old face (Test-NewFace).
    if ($CloseAfter -le 0 -and -not $script:ReadOnlyMode) { try { Set-NewFaceKey $script:SettingsDir $NewFaceOpenKey '1'; $script:NuState.OpenMark = $true } catch { } }
    $script:NuTimer.Start()
    if ($CloseAfter -gt 0) { $window.Add_Closed({ Write-Host "new face: in the window $([object]::ReferenceEquals($window.Content, $script:NuRoot)); page $($script:NuState.Page); $($nu.Count) controls; built in $($script:NuState.BuildMs) ms; $([int]$window.ActualWidth)x$([int]$window.ActualHeight), small $($script:NuSmall); today's content still holds $(@($ui.Keys).Count) controls, its status: $(Get-OldText 'StatusText'); ours: $($nu.NuFrameStatus.Text); left empty: $(@($script:NuState.Failed.Keys) -join ', ')" }) }
    if ($NewPage -and $NuPages -contains $NewPage) { $null = Show-NuPage $NewPage }
    try { Set-NuSize $window.Width $window.Height } catch { }
}
# ---- -SelfTest and -Snapshot ----------------------------------------------------------------------------------------

# Today's state as a start gives it, without a window: what launcher-gui.ps1's snapshot does first, each step by itself
# so that one that fails does not take the others with it. $Readings: this PC is read as well (hidden programs, slow).
function Initialize-NuModel([switch]$Readings) {
    $steps = @(
        { $ini = Read-LauncherIni $script:SettingsDir; $script:ModeSaved = Test-SavedModeChoice $ini; Select-Mode $(if ($script:ModeSaved) { $ini['mode'] } else { '3' }); Select-RenderScale ([string]$ini[$RenderScaleIniKey]); Select-FlipCover ([string]$ini[$FlipCoverIniKey]) },
        { Sync-PrebuildPrefCombo }, { Sync-CloseWhilePlayingChk }, { Sync-AccentChoice }, { Update-LastRunBanner },
        { Update-SettingsUi }, { Update-SavesUi }, { Update-ModsUi }
    )
    foreach ($step in $steps) { try { & $step } catch { Write-Host "new face: today's state, one step left out: $($_.Exception.Message)" } }
    if (-not $Readings) { return }
    try {
        $exe = Resolve-VictoryBinary
        $script:F1SchemaTriedExe = $exe
        if ($SchemaFixture -and (Test-Path -LiteralPath $SchemaFixture -PathType Leaf)) { $script:F1Schema = ConvertFrom-F1SchemaJson ([IO.File]::ReadAllText($SchemaFixture, [Text.Encoding]::UTF8)) }
        else { $res = Get-F1SettingsSchema $exe $repo; if ($res.Ok) { $script:F1Schema = $res.Schema } else { Show-F1Unavailable $res.Error } }
        # (The rows Native adds, as the window's own reading of the list has them.)
        if ($script:F1Schema -and (Get-Command Add-NativeOnlyRows -ErrorAction SilentlyContinue)) { $script:F1Schema = Add-NativeOnlyRows $script:F1Schema }
        Start-Readings
        [void](Wait-Background 60)
        # (The rows of the settings are made from the list only now, as today's snapshot does; the step above ran without it.)
        if ($SnapshotNative) { $script:EngineForced = 'native'; $script:Engine = 'native'; $script:ModsLook = 'native' }
        if ($script:F1Schema) { Build-F1SettingsUi (Read-SettingsFile (Get-SettingsPath)); $script:SetStamp = ''; Update-SettingsUi }
        Write-Host "  settings for the pictures: $(if ($script:F1Model) { "$(@($script:F1Model.AllItems).Count) rows" } else { 'NONE, the page Settings will be empty' }); engine $($script:Engine)"
    } catch { Write-Host "new face: this PC was not read: $($_.Exception.Message)" }
}

# The pages the run is about: all five, or the one named by -NewPage.
function Get-NuRunPages { if ($NewPage -and $NuPages -contains $NewPage) { return @($NewPage) }; return @($NuPages) }

# Lays the face out at a size without a window, as a picture needs it.
function Set-NuLayout([double]$Width, [double]$Height) {
    Set-NuSize $Width $Height
    $script:NuRoot.Measure((New-Object Windows.Size($Width, $Height)))
    $script:NuRoot.Arrange((New-Object Windows.Rect(0, 0, $Width, $Height)))
    $script:NuRoot.UpdateLayout()
}

# The frame's own self-test. $check as in launcher-gui.ps1: & $check <true or false> '<what>'.
function Test-NuFrame([scriptblock]$check) {
    & $check ($null -ne $script:NuRoot -and $script:NuState.Built) 'new face: built from the XAML of the frame and the five pages'
    $missing = @($NuFixedNames | Where-Object { -not $nu[$_] })
    & $check (-not $missing.Count) "new face: every control the contract promises is there ($($missing -join ', '))"
    $roots = @($NuPages | Where-Object { -not $nu["Nu${_}Root"] })
    & $check (-not $roots.Count) "new face: every page has its root ($($roots -join ', '))"
    & $check (-not $script:NuState.Failed.Count) "new face: no page was left empty ($((@($script:NuState.Failed.Keys) | ForEach-Object { "${_}: $($script:NuState.Failed[$_])" }) -join '; '))"
    $fns = @(foreach ($p in $NuPages) { foreach ($f in "Get-Nu${p}Xaml", "Connect-Nu$p", "Update-Nu$p", "Test-Nu$p") { if (-not (Get-Command $f -ErrorAction SilentlyContinue)) { $f } } })
    & $check (-not $fns.Count) "new face: every page has its four functions ($($fns -join ', '))"

    # Pages and tabs.
    $seen = foreach ($p in $NuPages) { Show-NuPage $p; $open = @($NuPages | Where-Object { $nu["NuFrameSlot$_"].Visibility -eq 'Visible' }) -join '+'; $lit = @($NuTabs | Where-Object { $nu["NuTab$_"].IsChecked }) -join '+'; "$open/$lit" }
    & $check (($seen -join ' ') -ceq 'Play/Play Before/Play Mods/Mods Settings/Settings Help/Help') "new face: one page is open at a time and its tab is lit, Play's for Before ($($seen -join ' '))"
    Show-NuPage 'Play'
    $nu.NuTabSettings.IsChecked = $true
    $byTab = Get-NuPage
    Step-NuTab 1; $next = Get-NuPage
    Step-NuTab 1; $round = Get-NuPage
    Step-NuTab -1; $prev = Get-NuPage
    & $check ("$byTab $next $round $prev" -ceq 'Settings Help Play Help') "new face: a tab opens its page, and the tabs go round both ways ($byTab $next $round $prev)"
    Show-NuPage 'Before'; Invoke-NuBack; $fromBefore = Get-NuPage
    & $check ($fromBefore -ceq 'Play') "new face: Back leaves Before for Play ($fromBefore)"
    Show-NuPage 'Mods'; Invoke-PadAction 'Next'; $padNext = Get-NuPage; Invoke-PadAction 'Prev'; Invoke-PadAction 'Prev'; $padPrev = Get-NuPage
    & $check ("$padNext $padPrev" -ceq 'Settings Play') "new face: LB and RB of the pad change the tab through today's pad code ($padNext $padPrev)"
    Show-NuPage 'Play'

    # The keys of the frame, as the window hands them over.
    $none = [Windows.Input.ModifierKeys]::None; $ctrl = [Windows.Input.ModifierKeys]::Control; $ctrlShift = $ctrl -bor [Windows.Input.ModifierKeys]::Shift
    $told = @{ Started = 0 }
    $press = { param([string]$Key, $With) $e = New-Object psobject -Property @{ Key = [Windows.Input.Key]$Key; SystemKey = [Windows.Input.Key]::None; Handled = $false }; Invoke-NuKey $e $With; "$(Get-NuPage)$(if ($e.Handled) { '!' })" }
    $realPlay = $nu['NuPlayBtn']
    $testPlay = New-Object Windows.Controls.Button; $testPlay.Add_Click({ $told.Started++ }.GetNewClosure())
    $nu['NuPlayBtn'] = $testPlay   # (what the page's own big button does is the page's test)
    $keys = & {
        function Start-Readings { }
        Show-NuPage 'Play'
        (& $press 'Tab' $ctrl), (& $press 'Tab' $ctrl), (& $press 'Tab' $ctrlShift), (& $press 'D4' $ctrl), (& $press 'NumPad1' $ctrl), (& $press 'D5' $ctrl), (& $press 'F' $ctrl), (& $press 'F5' $none), (& $press 'A' $none)
        Show-NuPage 'Before'; (& $press 'Escape' $none)
        Show-NuPage 'Help'; (& $press 'Home' $none)
        Show-NuPage 'Mods'; (& $press 'Return' $ctrl)
    }
    $nu['NuPlayBtn'] = $realPlay
    & $check (($keys -join ' ') -ceq 'Mods! Settings! Mods! Help! Play! Play Play Play! Play Play! Play! Play!' -and $told.Started -eq 1) "new face: Ctrl+Tab and Ctrl+1 to 4 change the tab, Esc leaves Before, Home goes to Play, Ctrl+Enter presses Play, other keys are left alone ($($keys -join ' '); started $($told.Started))"
    Show-NuPage 'Play'

    # Texts.
    $wasLang = $script:NuLang; $wasEnglish = $script:NuEnglish.Clone()
    try {
        $script:NuLang = 'en'
        Add-NuEnglish @{ 'frame.test.with' = 'a {0} b {1}'; 'frame.test.sharp' = 'Fish & <chips> "now"'; 'frame.test.brace' = '{0} first' }
        $texts = @((Get-NuText 'frame.tab.play'), (Get-NuText 'frame.test.with' @(1, 'two')), (Get-NuText 'frame.no.such'))
        & $check (($texts -join '|') -ceq 'Play|a 1 b two|frame.no.such') "new face: a text comes by its key, its places are filled, a key without English shows itself ($($texts -join '|'))"
        $marked = Expand-NuMarks '<TextBlock Text="@@frame.test.sharp@@"/><TextBlock Text="@@frame.test.brace@@"/>'
        & $check ($marked -ceq '<TextBlock Text="Fish &amp; &lt;chips&gt; &quot;now&quot;"/><TextBlock Text="{}{0} first"/>') "new face: a text goes into the XAML safe for XML, and one that begins with a brace safe for XAML ($marked)"
        $left = [regex]::Matches($script:NuXaml, '@@[A-Za-z0-9_.]+@@').Count
        & $check ($left -eq 0) "new face: no mark is left in the XAML that was built ($left)"
    } finally { $script:NuLang = $wasLang; $script:NuEnglish = $wasEnglish }
    $lack = foreach ($tag in @($SupportedLocales | Where-Object { $_ -ne 'en' })) {
        $have = $null
        try { $have = ([IO.File]::ReadAllText((Join-Path $repo "locales\$tag.json"), [Text.Encoding]::UTF8) | ConvertFrom-Json).messages } catch { }
        $n = @($script:NuEnglish.Keys | Where-Object { -not $have -or -not $have."launcher.new.$_" }).Count
        "$tag $n"
    }
    Write-Host "new face: texts still to be translated, of $($script:NuEnglish.Count): $($lack -join ', ')"

    # The bridges, on parts made for the test and put into $ui for its time.
    $told = @{ Clicks = 0; Checks = 0 }
    $box = New-Object Windows.Controls.StackPanel
    $btn = New-Object Windows.Controls.Button; $btn.Add_Click({ $told.Clicks++ }.GetNewClosure())
    $chk = New-Object Windows.Controls.CheckBox; $chk.Add_Click({ $told.Checks++ }.GetNewClosure())
    $txt = New-Object Windows.Controls.TextBlock; $txt.Text = 'said'
    $part = New-Object Windows.Controls.Border
    foreach ($c in $btn, $chk, $txt, $part) { [void]$box.Children.Add($c) }
    $ui['NuTestBtn'] = $btn; $ui['NuTestChk'] = $chk; $ui['NuTestTxt'] = $txt; $ui['NuTestPart'] = $part; $ui['NuTestBox'] = $box
    $wasDry = $script:NuState.DryOld
    $script:NuState.DryOld = $false   # (these parts are the test's own: pressed for real)
    try {
        $a = Invoke-OldClick 'NuTestBtn'; $btn.IsEnabled = $false; $b = Invoke-OldClick 'NuTestBtn'; $c = Invoke-OldClick 'NuTestNoSuch'
        & $check ($a -and -not $b -and -not $c -and $told.Clicks -eq 1) "new face: pressing today's button runs its handler once; one that is disabled or not there is not pressed ($a $b $c $($told.Clicks))"
        $a = Set-OldChecked 'NuTestChk' $true; $b = Set-OldChecked 'NuTestChk' $true; $v = Get-OldValue 'NuTestChk'
        & $check ($a -and $b -and $v -eq $true -and $told.Checks -eq 1) "new face: setting today's check box runs its click once, and not again when it is set already ($a $b $v $($told.Checks))"
        & $check ((Get-OldText 'NuTestTxt') -ceq 'said' -and (Get-OldText 'NuTestNoSuch') -ceq '') "new face: today's text is read, '' where there is none"
        $shown = Test-OldShown 'NuTestTxt'; $box.Visibility = 'Collapsed'; $hidden = Test-OldShown 'NuTestTxt'; $box.Visibility = 'Visible'
        & $check ($shown -and -not $hidden) "new face: a part counts as shown only while what holds it is ($shown $hidden)"
        $moved = Move-OldPart 'NuTestPart' 'NuFrameAskButtons'
        & $check ($moved -and $nu.NuFrameAskButtons.Children.Contains($part) -and $box.Children.Count -eq 3 -and $script:NuState.Moved['NuTestPart'] -ceq 'NuFrameAskButtons') "new face: a part of today's window is taken over into the new one ($moved)"
        [void](Remove-NuFromParent $part); $script:NuState.Moved.Remove('NuTestPart')
    } finally { $script:NuState.DryOld = $wasDry; foreach ($n in 'NuTestBtn', 'NuTestChk', 'NuTestTxt', 'NuTestPart', 'NuTestBox') { $ui.Remove($n) } }

    # Today's status line and today's question reach the new window.
    $wasStatus = Get-OldText 'StatusText'
    $script:NuState.StatusSeen = $null; $script:NuState.StatusAt = [datetime]::MinValue
    Update-NuFrame; $quiet = $nu.NuFrameStatus.Text
    Set-Status 'Said by the test.'; Update-NuFrame; $loud = $nu.NuFrameStatus.Text
    Set-Status $wasStatus
    & $check ($quiet -ceq (Get-NuText 'frame.keys') -and $loud -ceq 'Said by the test.') "new face: the line at the bottom says what the keyboard does, and today's status when it changes ($quiet / $loud)"
    if ($ui.PrebuildOverlay) {
        $wasSeen = $ui.PrebuildOverlay.Visibility
        $ui.PrebuildOverlay.Visibility = 'Visible'; Update-NuFrame
        $taken = $nu.NuFrameOld.Child -eq $ui.PrebuildOverlay -and (Test-OldShown 'PrebuildOverlay') -and $script:NuState.OldAsks
        $ui.PrebuildOverlay.Visibility = 'Collapsed'; Update-NuFrame
        $gone = -not (Test-OldShown 'PrebuildOverlay') -and -not $script:NuState.OldAsks
        $ui.PrebuildOverlay.Visibility = $wasSeen
        & $check ($taken -and $gone) "new face: today's question over the page stands inside the new face and is up when today's code shows it ($taken $gone)"
    } else { & $check $false "new face: today's window has its question over the page (PrebuildOverlay)" }

    # The small question.
    $did = @{ Which = '' }
    Show-NuAsk 'One sentence.' '' @(@{ Text = 'Yes'; Accent = $true; Do = { $did.Which += 'yes' }.GetNewClosure() }, @{ Text = 'No'; Do = { $did.Which += 'no' }.GetNewClosure() })
    $up = $nu.NuFrameAsk.Visibility -eq 'Visible' -and $nu.NuFrameAskButtons.Children.Count -eq 2 -and $nu.NuFrameAskText.Visibility -eq 'Collapsed'
    Invoke-NuBack
    $down = $nu.NuFrameAsk.Visibility -eq 'Collapsed' -and $null -eq $script:NuState.Ask
    Show-NuAsk 'One sentence.' 'And why.' @(@{ Text = 'Yes'; Do = { $did.Which += 'yes' }.GetNewClosure() })
    Complete-NuAsk 0
    & $check ($up -and $down -and $did.Which -ceq 'noyes') "new face: the small question shows its buttons, Back chooses the last one, a button does what it was given ($up $down $($did.Which))"

    # Closed while code waits for an answer: it goes on with the last button's. The tabs rest meanwhile.
    $script:NuState.Answer = -1
    $wasOn = $script:NuOn; $wasWin = $script:NuWindow
    $askTold = @{ Tabs = $true }
    try {
        $script:NuOn = $true; $script:NuWindow = New-Object Windows.Window   # (never shown)
        $later = New-Object Windows.Threading.DispatcherTimer; $later.Interval = [TimeSpan]::FromMilliseconds(30)
        $later.Add_Tick({ param($t, $e) $t.Stop(); $script:NuTestTabs = [bool]$nu.NuFrameTabs.IsEnabled; Stop-NuAsk })
        $later.Start()
        $gave = Read-NuAsk 'Install?' '' @('Yes', 'No')
    } finally { $script:NuOn = $wasOn; $script:NuWindow = $wasWin }
    & $check ($gave -eq 1 -and -not $script:NuTestTabs -and $nu.NuFrameTabs.IsEnabled -and -not $script:NuState.AnswerFrame) "new face: a window closed while a question waits answers it with its last button and nothing waits on, and the tabs rest while it stands there ($gave $($script:NuTestTabs) $($nu.NuFrameTabs.IsEnabled))"
    # The wheel over a closed list.
    $wb = New-Object Windows.Controls.ComboBox; foreach ($i in 1..3) { [void]$wb.Items.Add("$i") }; $wb.SelectedIndex = 1
    $wp = New-Object Windows.Controls.StackPanel; [void]$wp.Children.Add($wb); $wt = New-Object Windows.Controls.Border; $wt.Height = 900; [void]$wp.Children.Add($wt)
    $ws = New-Object Windows.Controls.ScrollViewer; $ws.Content = $wp; $ws.Measure((New-Object Windows.Size(200, 200))); $ws.Arrange((New-Object Windows.Rect(0, 0, 200, 200))); $ws.UpdateLayout()
    $we = New-Object psobject -Property @{ OriginalSource = $wb; Delta = -120; Handled = $false }
    Invoke-NuWheelOnList $we; $ws.UpdateLayout()
    $wo = New-Object psobject -Property @{ OriginalSource = $wt; Delta = -120; Handled = $false }; Invoke-NuWheelOnList $wo
    & $check ($we.Handled -and $wb.SelectedIndex -eq 1 -and $ws.VerticalOffset -eq 96 -and -not $wo.Handled) "new face: the wheel over a closed list turns the page and leaves the list alone ($($wb.SelectedIndex) $($ws.VerticalOffset) $($wo.Handled))"

    # Rows that take the focus whole, and work made ahead.
    $rowStyle = Get-NuResource 'NuRowFocus'
    $newRow = { param($inside) $r = New-Object Windows.Controls.ContentControl; $r.Style = $rowStyle; $p = New-Object Windows.Controls.StackPanel; foreach ($c in $inside) { [void]$p.Children.Add($c) }; $r.Content = $p; $r }
    $rowTold = @{ Clicks = 0 }
    $sw = New-Object Windows.Controls.Primitives.ToggleButton; $sw.Add_Click({ $rowTold.Clicks++ }.GetNewClosure())
    $label = New-Object Windows.Controls.TextBlock
    $swRow = & $newRow @($label, $sw)
    $a = Invoke-NuRowKey $swRow 'Choose'; $on1 = [bool]$sw.IsChecked; [void](Invoke-NuRowKey $swRow 'Right'); [void](Invoke-NuRowKey $swRow 'Left'); $on2 = [bool]$sw.IsChecked
    $three = @(1..3 | ForEach-Object { $rb = New-Object Windows.Controls.RadioButton; $rb.GroupName = 'NuTestRow'; $rb })
    $three[1].IsChecked = $true
    $rbRow = & $newRow $three
    [void](Invoke-NuRowKey $rbRow 'Right'); $r1 = [Array]::IndexOf($three, @($three | Where-Object { $_.IsChecked })[0])
    [void](Invoke-NuRowKey $rbRow 'Right'); $r2 = [Array]::IndexOf($three, @($three | Where-Object { $_.IsChecked })[0])
    [void](Invoke-NuRowKey $rbRow 'Left'); [void](Invoke-NuRowKey $rbRow 'Left'); $r3 = [Array]::IndexOf($three, @($three | Where-Object { $_.IsChecked })[0])
    $sl = New-Object Windows.Controls.Slider; $sl.Minimum = 0; $sl.Maximum = 10; $sl.SmallChange = 2; $sl.Value = 9
    $slRow = & $newRow @($sl)
    [void](Invoke-NuRowKey $slRow 'Right'); $s1 = $sl.Value; [void](Invoke-NuRowKey $slRow 'Left'); $s2 = $sl.Value
    $empty = Invoke-NuRowKey (& $newRow @($label2 = New-Object Windows.Controls.TextBlock)) 'Choose'
    & $check ((Test-NuRow $swRow) -and -not (Test-NuRow $sw) -and $a -and $on1 -and -not $on2 -and $rowTold.Clicks -eq 2 -and "$r1 $r2 $r3" -ceq '2 2 0' -and "$s1 $s2" -ceq '10 8' -and -not $empty) "new face: a row that takes the focus whole presses its switch, moves its choice left and right and stops at the ends, moves its slider ($a $on1 $on2 $($rowTold.Clicks); $r1 $r2 $r3; $s1 $s2; $empty)"
    $script:NuTestIdle = 0
    $script:NuState.Idle.Clear()   # (what the pages asked for when the face was built is not this test's)
    Invoke-NuWhenIdle { $script:NuTestIdle++ }; Invoke-NuWhenIdle { throw 'a piece that fails' }; Invoke-NuWhenIdle { $script:NuTestIdle += 10 }
    Step-NuIdle; $i1 = $script:NuTestIdle; Step-NuIdle; Step-NuIdle; Step-NuIdle; $i2 = $script:NuTestIdle
    & $check ("$i1 $i2 $($script:NuState.Idle.Count)" -ceq '1 11 0') "new face: work made ahead runs one piece at a time, and a piece that fails does not stop the next ($i1 $i2)"

    # A question that waits; today's mods question in the new look; X, Y and Menu of the pad.
    $script:NuState.AnswerNow = 1
    try {
        $picked = Read-NuAsk 'Title.' 'Text.' @('One', 'Two', 'Three')
        $wasSelfTest = $SelfTest
        $asked = & { $SelfTest = $false; $script:NuState.AnswerNow = 0; $yes = Confirm-NativeMods "First words.`n`nAnd the rest."; $script:NuState.AnswerNow = 1; $no = Confirm-NativeMods 'Only one.'; "$yes $no" }
    } finally { $script:NuState.AnswerNow = $null }
    $script:EngineAnswer = $true; $byToday = Confirm-NativeMods 'In a test.'; $script:EngineAnswer = $false
    & $check ($picked -eq 1 -and $asked -ceq 'True False' -and $nu.NuFrameAskTitle.Text -ceq 'Only one.' -and $nu.NuFrameAsk.Visibility -eq 'Collapsed' -and $byToday -and $script:EngineAsked -ceq 'In a test.') "new face: a question that waits gives back the button pressed; the mods' question is asked in the new look, and in a test by today's function ($picked; $asked; $byToday)"
    $padTold = @{ Started = 0 }
    $testPlay = New-Object Windows.Controls.Button; $testPlay.Add_Click({ $padTold.Started++ }.GetNewClosure())
    $nu['NuPlayBtn'] = $testPlay
    $padSaid = & {
        Show-NuPage 'Help'; Invoke-PadAction 'Menu'; $menu = Get-NuPage
        Set-NuHints @(@{ Pad = 'X'; Text = 'frame.pad.press'; Press = 'NuPlayBtn' }); Invoke-PadAction 'X'; Invoke-PadAction 'Y'
        "$menu $($PadBits['X'])/$($PadBits['Y'])/$($PadBits['Menu'])"
    }
    $nu['NuPlayBtn'] = $realPlay
    & $check ($padSaid -ceq 'Play 16384/32768/16' -and $padTold.Started -eq 1) "new face: Menu of the pad goes to Play, X presses what the page named, Y without a name presses nothing ($padSaid; started $($padTold.Started))"
    Show-NuPage 'Play'

    # The fence: what reaches outside is noted and not done, and a stand-in of a test's own wins.
    $NuFencedCalls.Clear()
    $fenced = & {
        . $NuFence
        Start-Game; Open-Path 'C:\somewhere'; $pressed = Invoke-OldClick 'PlayBtn'
        $own = & { function Start-Game { 'the test''s own' }; Start-Game }
        "$($NuFencedCalls -join '|')/$own"
    }
    $script:NuState.DryOld = $wasDry
    & $check ($fenced -ceq "Start-Game|Open-Path C:\somewhere$(if ($ui.PlayBtn.IsEnabled) { '|Invoke-OldClick PlayBtn' })/the test's own") "new face: in a test what reaches outside is noted and not done, and a test's own stand-in wins ($fenced)"
    $NuFencedCalls.Clear()

    # Shared help card: 500 ms mouse timer, screen reader HelpText, never overlaps its target, hides on leave/page switch.
    Show-NuPage 'Play'; Set-NuLayout 1200 800
    $tipTarget = $nu.NuPlayBtn
    Set-NuHelpTip $tipTarget 'Explanation in the shared card, long enough to wrap for German and Russian.'
    $ht = [Windows.Automation.AutomationProperties]::GetHelpText($tipTarget)
    Start-NuHelpTipTimer $tipTarget
    $tipMs = if ($script:NuState.TipTimer) { [int]$script:NuState.TipTimer.Interval.TotalMilliseconds } else { -1 }
    if ($script:NuState.TipTimer) { $script:NuState.TipTimer.Stop() }
    Show-NuHelpTip $tipTarget 'focus'
    $tipUp = $nu.NuFrameTip.Visibility -eq 'Visible' -and $nu.NuFrameTipText.Text -ceq $ht
    $tPt = $tipTarget.TranslatePoint((New-Object Windows.Point(0, 0)), $script:NuRoot)
    $tRect = New-Object Windows.Rect($tPt.X, $tPt.Y, $tipTarget.ActualWidth, $tipTarget.ActualHeight)
    $cRect = New-Object Windows.Rect($script:NuState.TipShown.X, $script:NuState.TipShown.Y, $script:NuState.TipShown.W, $script:NuState.TipShown.H)
    $noOverlap = -not $tRect.IntersectsWith($cRect)
    Show-NuPage 'Settings'
    $tipGone = $nu.NuFrameTip.Visibility -eq 'Collapsed'
    Set-NuHelpTip $tipTarget ''
    Show-NuPage 'Play'
    & $check ($ht -like 'Explanation*' -and $tipMs -eq 500 -and $tipUp -and $noOverlap -and $tipGone) "new face: shared help card sets HelpText, waits 500 ms for mouse, never covers its control, and hides on leave ($tipMs ms, up=$tipUp, noOverlap=$noOverlap, gone=$tipGone)"

    # Simple | Advanced switch: hidden by default, shown with XIAOHU_LAUNCHER_ADVANCED=1, persists ui_mode, Ctrl+M toggles.
    $wasAdv = [bool]$script:NuState.ForceAdvanced; $wasMode = [string]$script:NuMode; $wasEnvAdv = $env:XIAOHU_LAUNCHER_ADVANCED
    try {
        $env:XIAOHU_LAUNCHER_ADVANCED = ''; $script:NuState.ForceAdvanced = $false; $script:NuState.ModeStamp = ''; Sync-NuModeUi
        $offHidden = $nu.NuFrameModeBox.Visibility -eq 'Collapsed' -and (Get-NuMode) -ceq 'simple'
        $script:NuState.ForceAdvanced = $true; $script:NuState.ModeStamp = ''; Sync-NuModeUi
        $onShown = $nu.NuFrameModeBox.Visibility -eq 'Visible'
        Set-NuMode 'advanced'
        $savedAdv = ((Get-NuMode) -ceq 'advanced') -and ("$((Read-LauncherIni $script:SettingsDir)['ui_mode'])" -ceq 'advanced')
        $mk = New-Object psobject -Property @{ Key = 'M'; SystemKey = 'None'; IsRepeat = $false; Handled = $false }
        Invoke-NuKey $mk $ctrl
        $ctrlBack = $mk.Handled -and ((Get-NuMode) -ceq 'simple')
        $wasRo = $script:ReadOnlyMode; $script:ReadOnlyMode = $true
        try { Set-NuMode 'advanced' } finally { $script:ReadOnlyMode = $wasRo }
        $roUnwritten = ("$((Read-LauncherIni $script:SettingsDir)['ui_mode'])" -ceq 'simple')
        & $check ($offHidden -and $onShown -and $savedAdv -and $ctrlBack -and $roUnwritten) "new face: Simple|Advanced switch is hidden by default, shown under flag, saved to launcher.ini, toggled by Ctrl+M, and read-only writes nothing ($offHidden/$onShown/$savedAdv/$ctrlBack/$roUnwritten)"
    } finally {
        $env:XIAOHU_LAUNCHER_ADVANCED = $wasEnvAdv; $script:NuState.ForceAdvanced = $wasAdv; $script:NuMode = $wasMode; $script:NuState.ModeStamp = ''; Sync-NuModeUi
    }

    # Top-level update card: visible across every page (Play, Before, Mods, Settings, Help), synced even when banner arrives before Build-NuFace.
    if ($ui.UpdateBanner) {
        $wasBannerVis = $ui.UpdateBanner.Visibility; $wasTitle = $ui.UpdateBannerTitle.Text; $wasSub = $ui.UpdateBannerSub.Text; $wasNowVis = $ui.UpdateNowBtn.Visibility; $wasNowEn = $ui.UpdateNowBtn.IsEnabled; $wasLaterVis = $ui.UpdateLaterBtn.Visibility
        try {
            $ui.UpdateBannerTitle.Text = 'Xiaohu 4.3.4 is out. Download now?'
            $ui.UpdateBannerSub.Text = ''
            $ui.UpdateNowBtn.Visibility = 'Visible'; $ui.UpdateNowBtn.IsEnabled = $true; $ui.UpdateNowBtn.Content = 'Update now'
            $ui.UpdateLaterBtn.Visibility = 'Visible'; $ui.UpdateLaterBtn.Content = 'Later'
            $ui.UpdateBanner.Visibility = 'Visible'
            Build-NuFace
            $onPlay = $nu.NuFrameUpdate.Visibility -eq 'Visible' -and $nu.NuFrameUpdateTitle.Text -ceq 'Xiaohu 4.3.4 is out. Download now?'
            Show-NuPage 'Before'; $onBefore = $nu.NuFrameUpdate.Visibility -eq 'Visible'
            Show-NuPage 'Settings'; $onSet = $nu.NuFrameUpdate.Visibility -eq 'Visible'
            $updClicked = @{ Hits = @() }
            & {
                function Invoke-OldClick([string]$Name) { $updClicked.Hits += $Name; return $true }
                $nu.NuFrameUpdateBtn.RaiseEvent((New-Object Windows.RoutedEventArgs -ArgumentList ([Windows.Controls.Primitives.ButtonBase]::ClickEvent)))
                $nu.NuFrameUpdateLater.RaiseEvent((New-Object Windows.RoutedEventArgs -ArgumentList ([Windows.Controls.Primitives.ButtonBase]::ClickEvent)))
            }
            $ui.UpdateBanner.Visibility = 'Collapsed'; Sync-NuFrameUpdate
            $hid = $nu.NuFrameUpdate.Visibility -eq 'Collapsed'
            & $check ($onPlay -and $onBefore -and $onSet -and ($updClicked.Hits -join ',') -ceq 'UpdateNowBtn,UpdateLaterBtn' -and $hid) "new face: top-level update card appears on every page including Before and even when shown before Build-NuFace, wires Update now and Later, and hides cleanly ($onPlay/$onBefore/$onSet/$($updClicked.Hits -join ',')/$hid)"
        } finally {
            $ui.UpdateBanner.Visibility = $wasBannerVis; $ui.UpdateBannerTitle.Text = $wasTitle; $ui.UpdateBannerSub.Text = $wasSub; $ui.UpdateNowBtn.Visibility = $wasNowVis; $ui.UpdateNowBtn.IsEnabled = $wasNowEn; $ui.UpdateLaterBtn.Visibility = $wasLaterVis
            Sync-NuFrameUpdate; Show-NuPage 'Play'
        }
    }

    # Sizes.
    Set-NuLayout 960 520; $small = "$($script:NuSmall)/$($nu.NuFrameTopRow.Height.Value)/$($nu.NuFrameFootRow.Height.Value)/$($nu.NuFrameSlotPlay.Padding.Left)"
    Set-NuLayout 1200 800; $large = "$($script:NuSmall)/$($nu.NuFrameTopRow.Height.Value)/$($nu.NuFrameFootRow.Height.Value)/$($nu.NuFrameSlotPlay.Padding.Left)"
    & $check ("$small $large" -ceq 'True/56/34/24 False/72/44/40') "new face: at 960x520 the bars are lower and the pages have less air ($small $large)"
    $tabsWide = $nu.NuFrameTabs.ActualWidth
    & $check ($tabsWide -gt 100 -and $tabsWide -lt 700) "new face: the four tabs are laid out and leave room beside them ($([int]$tabsWide) of 1200)"

    # A page that does not build is left empty; the others stand.
    & {
        function Get-NuHelpXaml { '<Grid x:Name="NuHelpRoot"><NoSuchThing/></Grid>' }
        Build-NuFace
        & $check ($script:NuState.Failed.ContainsKey('Help') -and $script:NuState.Failed.Count -eq 1 -and $nu.NuHelpBroken -and $nu.NuPlayRoot -and $nu.NuTabHelp) "new face: a page whose XAML is wrong is left empty and says so, the others are built ($(@($script:NuState.Failed.Keys) -join ', '))"
    }
    Build-NuFace
    & $check (-not $script:NuState.Failed.Count -and $nu.NuHelpRoot -and -not $nu.NuHelpBroken) 'new face: built again, whole'
    # As in the window: the open page at once, each other one when it is opened or when there is time; then every control is there as in one go.
    Show-NuPage 'Play'
    $whole = @($nu.Keys | Sort-Object) -join ' '
    try {
        $script:NuLater = $true
        Build-NuFace
        $one = "$(@($script:NuState.Later) -join '+')/$([bool]$nu.NuPlayBtn)$([bool]$nu.NuModsSearch)"
        Update-NuPage 'Mods'; $calm = -not $script:NuState.Errors.Count
        Show-NuPage 'Mods'; $two = "$(@($script:NuState.Later) -join '+')/$([bool]$nu.NuModsSearch)"
        $ours = $nu.NuModsRoot; Show-NuPage 'Play'; Show-NuPage 'Mods'; $kept = [object]::ReferenceEquals($ours, $nu.NuModsRoot)
        $dressed = [object]::ReferenceEquals($nu.NuModsSearch.Style, (Get-NuResource 'NuSearch'))
        foreach ($p in @($script:NuState.Later)) { Confirm-NuPageBuilt $p }
        $all = @($nu.Keys | Sort-Object) -join ' '
        & $check ($one -ceq 'Before+Mods+Settings+Help/TrueFalse' -and $two -ceq 'Before+Settings+Help/True' -and $calm -and $kept -and $dressed -and $all -ceq $whole -and -not $script:NuState.Later.Count -and -not $script:NuState.Failed.Count) "new face: a page is built when it is opened, once, in its styles, and at the end every control is there ($one $two $calm $kept $dressed $($all -ceq $whole) $(@($script:NuState.Failed.Keys) -join ','))"
        & {
            function Get-NuHelpXaml { '<Grid x:Name="NuHelpRoot"><NoSuchThing/></Grid>' }
            Show-NuPage 'Play'; Build-NuFace; Show-NuPage 'Help'
            & $check ($script:NuState.Failed.ContainsKey('Help') -and $nu.NuHelpBroken -and (Get-NuPage) -ceq 'Help') 'new face: a page built later whose XAML is wrong is left empty and says so'
        }
    } finally { $script:NuLater = $false; Show-NuPage 'Play'; Build-NuFace }
    # Another language: the face builds in it (with English where a text is not translated yet).
    & { function Get-NuLanguage { 'de' }; Build-NuFace }
    & $check ($script:NuLang -ceq 'de' -and -not $script:NuState.Failed.Count -and $nu.NuTabPlay) "new face: builds in another language ($($script:NuLang))"
    Build-NuFace
}

# launcher-gui.ps1 -New -SelfTest: today's window is built, the new face is built off-screen (no window is shown), the frame's
# test and each page's run. The settings folder is a copy in TEMP for the time; the real files are proved untouched.
function Invoke-NuSelfTest {
    $fails = New-Object System.Collections.Generic.List[string]
    $check = { param($cond, [string]$what) if ($cond) { Write-Host "ok: $what" } else { Write-Host "FAIL: $what"; $fails.Add($what) } }
    Write-Host "self-test of the new face under $(if ($PSVersionTable.PSEdition -eq 'Core') { 'pwsh' } else { 'Windows PowerShell' }) $($PSVersionTable.PSVersion)"
    $before = Get-RealSettingsWatchStamps $repo
    $tempRoot = if ($SelfTestTempRoot) { $SelfTestTempRoot } else { [IO.Path]::GetTempPath() }
    $tmp = Join-Path $tempRoot "xiaohu-new-face-$PID"
    $wasDir = $script:SettingsDir
    # (The tests run in English whatever the player's language is, so that a page's test can be written once.)
    function Get-NuLanguage { 'en' }
    try {
        New-Item -ItemType Directory -Force $tmp | Out-Null
        foreach ($name in $SettingsName, $IniName) { $from = Join-Path $wasDir $name; if (Test-Path -LiteralPath $from) { Copy-Item -LiteralPath $from -Destination (Join-Path $tmp $name) -Force } }
        $script:SettingsDir = $tmp
        Initialize-NuModel
        try { Build-NuFace } catch { & $check $false "new face: built ($($_.Exception.Message))" }
        if ($script:NuRoot) {
            Set-NuLayout 1200 800
            # (Before the fence: this one writes, into the copy of the settings folder.)
            if ((Get-NuRunPages) -contains 'Settings' -and (Get-Command Test-NuSettingsSaves -ErrorAction SilentlyContinue)) { Test-NuSettingsSaves $check }
            . $NuFence
            if (-not $NewPage) { try { Test-NuFrame $check } catch { & $check $false "new face: the frame's test ran to its end ($($_.Exception.Message), line $($_.InvocationInfo.ScriptLineNumber))" } }
            foreach ($p in (Get-NuRunPages)) {
                if (-not (Get-Command "Test-Nu$p" -ErrorAction SilentlyContinue)) { & $check $false "page ${p}: has a self-test (Test-Nu$p)"; continue }
                $wasReadings = $script:Readings
                $NuFencedCalls.Clear()
                try { Show-NuPage $p; & "Test-Nu$p" $check; if ($NuFencedCalls.Count) { Write-Host "  page ${p}: its test reached the fence $($NuFencedCalls.Count) times, nothing was done: $((@($NuFencedCalls | Select-Object -First 12)) -join '; ')" } } catch { & $check $false "page ${p}: its test ran to its end ($($_.Exception.Message))" }
                finally { $script:Readings = $wasReadings }
            }
        }
    } finally {
        $script:SettingsDir = $wasDir
        $script:NuState.DryOld = $false
        try { Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue } catch { }
        foreach ($j in @($script:Jobs)) { try { $j.Ps.Stop(); $j.Ps.Dispose(); $j.Rs.Dispose() } catch { } }
    }
    $diffs = Compare-RealSettingsWatchStamps $before (Get-RealSettingsWatchStamps $repo)   # (a list, given back whole)
    & $check ($diffs.Count -eq 0) ("new face: the real settings files are untouched" + $(if ($diffs.Count) { ": $($diffs -join '; ')" } else { '' }))
    if ($fails.Count) { Write-Host "self-test of the new face: $($fails.Count) FAILED"; exit 1 }
    Write-Host 'self-test of the new face: ok'
    exit 0
}

# launcher-gui.ps1 -New -Snapshot <dir>: every page in every state it names, as <dir>\new-<page>-<shot>.png. Nothing is
# written but the pictures, and no window is shown.
function Invoke-NuSnapshot {
    $script:ReadOnlyMode = $true
    New-Item -ItemType Directory -Force -Path $Snapshot | Out-Null
    $outDir = (Resolve-Path -LiteralPath $Snapshot).Path
    $w = [double][Math]::Max(400, $SnapshotWidth)
    $h = [double][Math]::Max(300, $SnapshotHeight)
    $scale = [double][Math]::Max(0.5, [Math]::Min(4.0, $SnapshotScale))
    Write-Host ("snapshot of the new face: dir={0} size={1}x{2} scale={3:0.##} lang={4}" -f $outDir, [int]$w, [int]$h, $scale, $(if ($SnapshotLang) { $SnapshotLang } else { '(the settings)' }))
    $code = 0
    try {
        Initialize-NuModel -Readings
        . $NuFence
        Build-NuFace
        Set-NuLayout $w $h
        foreach ($p in (Get-NuRunPages)) {
            $shots = @(@{ Name = 'as-it-is'; Set = $null })
            if (Get-Command "Get-Nu${p}Shots" -ErrorAction SilentlyContinue) { try { $named = @(& "Get-Nu${p}Shots"); if ($named.Count) { $shots = $named } } catch { Write-Host "  page ${p}: its shots could not be listed: $($_.Exception.Message)" } }
            foreach ($shot in $shots) {
                $wasReadings = $script:Readings
                $state = Get-Variable -Scope Script -Name "Nu${p}State" -ErrorAction SilentlyContinue
                $wasFacts = if ($state -and $state.Value -is [hashtable]) { $state.Value['Facts'] } else { $null }
                $wasAdv = [bool]$script:NuState.ForceAdvanced; $wasMode = [string]$script:NuMode
                try {
                    Show-NuPage $p
                    if ($shot.Set) { & $shot.Set }
                    Update-NuPage $p
                    Set-NuLayout $w $h
                    Save-VisualToPng $script:NuRoot $w $h $scale (Join-Path $outDir ("new-{0}-{1}.png" -f $p.ToLowerInvariant(), ([string]$shot.Name -replace '[^A-Za-z0-9-]', '-')))
                } catch { $code = 1; Write-Host "  page $p, shot $($shot.Name): $($_.Exception.Message)" }
                finally {
                    $script:Readings = $wasReadings
                    $script:NuState.ForceAdvanced = $wasAdv; $script:NuMode = $wasMode; $script:NuState.ModeStamp = ''; Sync-NuModeUi
                    if ($state -and $state.Value -is [hashtable]) { $state.Value['Facts'] = $wasFacts }
                    try { Hide-NuAsk } catch { }
                }
            }
        }
    } catch { $code = 1; Write-Host "snapshot of the new face: $($_.Exception.Message)" }
    finally { foreach ($j in @($script:Jobs)) { try { $j.Ps.Stop(); $j.Ps.Dispose(); $j.Rs.Dispose() } catch { } } }
    if ($script:NuState.Failed.Count) { $code = 1 }
    Write-Host $(if ($code) { 'snapshot of the new face: FAILED' } else { 'snapshot of the new face: ok' })
    exit $code
}

# ---- The pages ------------------------------------------------------------------------------------------------------

# Each page file by itself: one that does not load (a slip of the pen, a file taken away) leaves its page empty and the
# others as they are.
try { . (Join-Path $script:NuDir 'files-place.ps1') } catch { Write-Host "new face: files-place.ps1 did not load: $($_.Exception.Message)" }
foreach ($NuPageName in $NuPages) {
    $NuPageFile = Join-Path $script:NuDir $NuFiles[$NuPageName]
    try { . $NuPageFile } catch { Write-Host "new face: $($NuFiles[$NuPageName]) did not load: $($_.Exception.Message)" }
}
$script:NuLoaded = $true
