# The new face of the Xiaohu launcher: the page Play. Loaded by scripts\ui\frame.ps1. ASCII only.
# Rules: scripts\tests\ui\CONTRACT.md. What it must look like: spec.md, 5 (pictures 01, 06, 07, 13).
#
# From top to bottom, which is also the order of the focus: the line about this PC (quiet while all is well; one
# sentence and one button when today's launcher has something to say), an update when there is one, the big button,
# the three looks with what each turns on, and what is new in 4.3.
#
# The big button goes to the page between Play and the game where that has something to ask (before-play.ps1), else
# it is today's PLAY (Start-Game). The three looks are today's three answers to "What matters more to you?"
# (Invoke-Ask). No fps is said before the player's own first session. Notes: scripts\tests\ui\notes-play.md.

$script:NuPlayState = @{
    Stamp = ''; Applied = 0
    Looks = $null; LooksFor = ''; Dirty = $true      # what each look turns on, reckoned when the page opens and after a choice
    NoticePress = ''                                 # today's button the one button of the PC line presses
    CrashSaid = ''                                   # the log of the crash that was said already
    Facts = $null                                    # made-up facts for a test or a picture (CONTRACT.md, 10)
}

Add-NuEnglish @{
    'play.go'              = 'Play'
    'play.hint'            = 'Play'
    'play.pc.looking'      = 'Looking at this PC ...'
    'play.pc.ready'        = 'This PC is ready'
    'play.pc.card'         = '{0}, {1} GB'
    'play.update.now'      = 'Update now'
    'play.update.later'    = 'Later'
    'play.last.fps'        = '{0} fps'
    'play.last.minutes'    = '{0} minutes'
    'play.before.ask'      = 'Play asks first what to get ready for this PC. One choice, then the game.'
    'play.before.kept'     = 'Before you play: your choice is remembered, and Play starts at once.'
    'play.before.change'   = 'Change'
    'play.look.ask'        = 'How should it look and run?'
    'play.look.fps'        = 'Smoother'
    'play.look.balanced'   = 'Balanced'
    'play.look.picture'    = 'Prettier'
    'play.look.chosen'     = 'chosen'
    'play.look.undo'       = 'Undo'
    'play.tag.fg'          = 'Frame generation on'
    'play.tag.fg_off'      = 'Frame generation off'
    'play.tag.scale_fast'  = 'Softer picture'
    'play.tag.scale_sharp' = 'Sharper picture'
    'play.tag.rt_on'       = 'Ray tracing on'
    'play.tag.rt_off'      = 'Ray tracing off'
    'play.tag.card6'       = 'Lighter, for cards with 6 GB'
    'play.tag.weak'        = 'Simpler things far away'
    'play.tag.as'          = 'As this PC starts'
    'play.new.title'       = 'New in 4.3'
    'play.new.replay'      = 'Replay Editor'
    'play.new.replay.said' = 'Keep your best moments and cut them into a video.'
    'play.new.replay.rec'  = 'records'
    'play.new.replay.open' = 'opens it'
    'play.new.replay.btn'  = 'Get it under Mods'
    'play.new.photo'       = 'Photo Mode'
    'play.new.photo.said'  = 'Stop the game, move the camera freely, take the picture.'
    'play.new.photo.how'   = 'In the game, press End. The game stops and the camera is yours.'
    'play.new.tune'        = 'Tune my PC'
    'play.new.tune.said'   = 'Finds the settings that suit this PC by itself.'
    'play.new.tune.how'    = 'In the game, press F1 and choose Tune my PC. It takes a few minutes and shows what it changed.'
    'play.new.ingame'      = 'in the game'
    'play.new.how'         = 'How it works'
    'play.new.ok'          = 'OK'
    'play.crash'           = 'The game stopped unexpectedly last time.'
    'play.crash.report'    = 'Make a report of it'
    'play.crash.again'     = 'Play again'
    'play.adv.quick'       = 'Quick controls'
    'play.adv.sixty'       = 'Aim for 60 fps'
    'play.adv.sixty.tip'   = 'Adjusts picture size and detail for 60 drawn frames a second where your card can.'
    'play.adv.all'         = 'All settings'
    'play.adv.world'       = 'Before you play & saves'
    'play.adv.saves'       = 'Saves'
    'play.adv.pc'          = 'This PC'
    'play.adv.prepare'     = 'Prepare shaders'
    'play.adv.details'     = 'This PC details'
    'play.adv.logs'        = 'Logs'
    'play.adv.report'      = 'Report'
    'play.adv.summary'     = 'Next start: {0}'
    'play.adv.custom'      = '{0} from Advanced'
}

function Get-NuPlayXaml {
    return @'
<Grid x:Name="NuPlayRoot">
  <ScrollViewer x:Name="NuPlayScroll" Margin="-12,-12,-16,-12" VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled" Focusable="False">
    <StackPanel Style="{StaticResource NuPageBody}">
      <StackPanel x:Name="NuPlayPcLine" Orientation="Horizontal" Margin="0,0,0,12">
        <Ellipse x:Name="NuPlayPcDot" Width="9" Height="9" Fill="{StaticResource NuTextMuted}" VerticalAlignment="Center" Margin="0,1,10,0"/>
        <TextBlock x:Name="NuPlayPcText" Style="{StaticResource NuMuted}" Text="@@play.pc.looking@@"/>
      </StackPanel>
      <Border x:Name="NuPlayPcBox" Style="{StaticResource NuCardWarn}" Padding="18,10,12,10" Margin="0,0,0,12" Visibility="Collapsed">
        <DockPanel>
          <WrapPanel DockPanel.Dock="Right" MaxWidth="560" Margin="16,0,0,0" VerticalAlignment="Center">
            <Button x:Name="NuPlayPcBtn" Style="{StaticResource NuBtnAccent}"/>
            <Button x:Name="NuPlayPcQuiet" Style="{StaticResource NuBtnGhost}" Margin="6,0,0,0" Visibility="Collapsed"/>
          </WrapPanel>
          <TextBlock x:Name="NuPlayPcSaid" Style="{StaticResource NuBody}" VerticalAlignment="Center"/>
        </DockPanel>
      </Border>

      <Border x:Name="NuPlayUpdate" Style="{StaticResource NuCardChosen}" Padding="18,10,12,10" Margin="0,0,0,12" Visibility="Collapsed">
        <DockPanel>
          <StackPanel DockPanel.Dock="Right" Orientation="Horizontal" VerticalAlignment="Center" Margin="16,0,0,0">
            <Button x:Name="NuPlayUpdateBtn" Style="{StaticResource NuBtnAccent}" Content="@@play.update.now@@"/>
            <Button x:Name="NuPlayUpdateLater" Style="{StaticResource NuBtnGhost}" Content="@@play.update.later@@" Margin="6,0,0,0"/>
          </StackPanel>
          <StackPanel VerticalAlignment="Center">
            <TextBlock x:Name="NuPlayUpdateTitle" Style="{StaticResource NuBody}" FontWeight="Bold"/>
            <TextBlock x:Name="NuPlayUpdateSub" Style="{StaticResource NuMuted}"/>
          </StackPanel>
        </DockPanel>
      </Border>

      <StackPanel x:Name="NuPlayOldHost"/>

      <StackPanel x:Name="NuPlaySimplePanel">
      <Grid Margin="0,0,0,24">
        <Grid.ColumnDefinitions><ColumnDefinition Width="Auto"/><ColumnDefinition Width="*"/></Grid.ColumnDefinitions>
        <Button x:Name="NuPlayBtn" Style="{StaticResource NuBtnPlay}" Content="@@play.go@@" MinWidth="430"/>
        <StackPanel Grid.Column="1" Margin="24,0,0,0" VerticalAlignment="Center">
          <TextBlock x:Name="NuPlayLast" Style="{StaticResource NuMuted}" FontSize="15.5" Margin="0,0,0,6" Visibility="Collapsed"/>
          <TextBlock x:Name="NuPlayBefore" Style="{StaticResource NuMuted}" FontSize="15.5" Visibility="Collapsed"/>
          <Button x:Name="NuPlayBeforeBtn" Style="{StaticResource NuBtnGhost}" Content="@@play.before.change@@" HorizontalAlignment="Left" Padding="0,2" MinHeight="26" Margin="-1,2,0,0" Visibility="Collapsed"/>
        </StackPanel>
      </Grid>

      <TextBlock Style="{StaticResource NuMuted}" Margin="0,0,0,8" Text="@@play.look.ask@@"/>
      <UniformGrid x:Name="NuPlayLooks" Columns="3" Margin="0,0,-16,0">
        <RadioButton x:Name="NuPlayLookFps" Style="{StaticResource NuChoiceCard}" GroupName="NuPlayLook" Padding="20,14" Margin="0,0,16,0" AutomationProperties.Name="@@play.look.fps@@">
          <StackPanel>
            <DockPanel>
              <TextBlock DockPanel.Dock="Right" Style="{StaticResource NuCardTick}"/>
              <TextBlock Style="{StaticResource NuH2}" FontSize="19" Text="@@play.look.fps@@"/>
            </DockPanel>
            <WrapPanel x:Name="NuPlayTagsFps" MinHeight="28" Margin="0,8,-6,-4"/>
          </StackPanel>
        </RadioButton>
        <RadioButton x:Name="NuPlayLookBalanced" Style="{StaticResource NuChoiceCard}" GroupName="NuPlayLook" Padding="20,14" Margin="0,0,16,0" AutomationProperties.Name="@@play.look.balanced@@">
          <StackPanel>
            <DockPanel>
              <TextBlock DockPanel.Dock="Right" Style="{StaticResource NuCardTick}"/>
              <TextBlock Style="{StaticResource NuH2}" FontSize="19" Text="@@play.look.balanced@@"/>
            </DockPanel>
            <WrapPanel x:Name="NuPlayTagsBalanced" MinHeight="28" Margin="0,8,-6,-4"/>
          </StackPanel>
        </RadioButton>
        <RadioButton x:Name="NuPlayLookPicture" Style="{StaticResource NuChoiceCard}" GroupName="NuPlayLook" Padding="20,14" Margin="0,0,16,0" AutomationProperties.Name="@@play.look.picture@@">
          <StackPanel>
            <DockPanel>
              <TextBlock DockPanel.Dock="Right" Style="{StaticResource NuCardTick}"/>
              <TextBlock Style="{StaticResource NuH2}" FontSize="19" Text="@@play.look.picture@@"/>
            </DockPanel>
            <WrapPanel x:Name="NuPlayTagsPicture" MinHeight="28" Margin="0,8,-6,-4"/>
          </StackPanel>
        </RadioButton>
      </UniformGrid>
      <DockPanel x:Name="NuPlayLookFoot" Margin="0,10,0,0" Visibility="Collapsed">
        <StackPanel DockPanel.Dock="Right" Orientation="Horizontal" VerticalAlignment="Center" Margin="12,0,0,0">
          <Button x:Name="NuPlayCustomBtn" Style="{StaticResource NuBtnGhost}" Padding="10,4" MinHeight="30" Margin="0,0,6,0" Visibility="Collapsed"/>
          <Button x:Name="NuPlayUndoBtn" Style="{StaticResource NuBtnGhost}" Content="@@play.look.undo@@" Padding="10,4" MinHeight="30" Visibility="Collapsed"/>
        </StackPanel>
        <TextBlock x:Name="NuPlayStays" Style="{StaticResource NuMuted}" FontSize="15.5" TextWrapping="Wrap" VerticalAlignment="Center" Visibility="Collapsed"/>
      </DockPanel>

      <TextBlock x:Name="NuPlayNewTitle" Style="{StaticResource NuH2}" Margin="0,24,0,12" Text="@@play.new.title@@"/>
      <UniformGrid x:Name="NuPlayNew" Columns="3" Margin="0,0,-16,0">
        <Border x:Name="NuPlayReplayCard" Style="{StaticResource NuCard}" Margin="0,0,16,0">
          <DockPanel>
            <Button DockPanel.Dock="Bottom" x:Name="NuPlayReplayBtn" Style="{StaticResource NuBtn}" HorizontalAlignment="Left" Margin="0,8,0,0" Content="@@play.new.replay.btn@@"/>
            <StackPanel>
            <Border x:Name="NuPlayReplayArt" Height="72" CornerRadius="10" Background="{StaticResource NuInk}" Margin="0,0,0,12" Visibility="Collapsed">
              <Viewbox><Canvas Width="312" Height="80">
                <Path Stroke="{StaticResource NuLine2}" StrokeThickness="1" Data="M20,12 V16 M54,12 V16 M88,12 V16 M122,12 V16 M156,12 V16 M190,12 V16 M224,12 V16 M258,12 V16 M292,12 V16"/>
                <Path Stroke="{StaticResource NuLine2}" StrokeThickness="1" Fill="{StaticResource NuPanel2}" Data="M25,24 H85 A5,5 0 0 1 90,29 V45 A5,5 0 0 1 85,50 H25 A5,5 0 0 1 20,45 V29 A5,5 0 0 1 25,24 Z M203,24 H237 A5,5 0 0 1 242,29 V45 A5,5 0 0 1 237,50 H203 A5,5 0 0 1 198,45 V29 A5,5 0 0 1 203,24 Z M251,24 H287 A5,5 0 0 1 292,29 V45 A5,5 0 0 1 287,50 H251 A5,5 0 0 1 246,45 V29 A5,5 0 0 1 251,24 Z"/>
                <Path Stroke="{StaticResource NuAccent}" StrokeThickness="1.5" Fill="{StaticResource NuChosen}" Data="M99,24 H189 A5,5 0 0 1 194,29 V45 A5,5 0 0 1 189,50 H99 A5,5 0 0 1 94,45 V29 A5,5 0 0 1 99,24 Z"/>
                <Path Stroke="{StaticResource NuTextMuted}" StrokeThickness="2" Opacity="0.4" Data="M22,63 V67 M28,61 V69 M34,59 V71 M40,62 V68 M46,60 V70 M52,58 V72 M58,61 V69 M64,63 V67 M70,62 V68 M76,59 V71 M82,57 V73 M88,60 V70 M94,62 V68 M100,61 V69 M106,58 V72 M112,60 V70 M118,63 V67 M124,62 V68 M130,60 V70 M136,57 V73 M142,59 V71 M148,61 V69 M154,62 V68 M160,63 V67 M166,60 V70 M172,58 V72 M178,59 V71 M184,61 V69 M190,63 V67 M196,62 V68 M202,59 V71 M208,60 V70 M214,58 V72 M220,61 V69 M226,62 V68 M232,63 V67 M238,61 V69 M244,59 V71 M250,62 V68 M256,60 V70 M262,63 V67 M268,61 V69 M274,62 V68 M280,63 V67 M286,64 V66"/>
                <Path Stroke="{StaticResource NuAccentLight}" StrokeThickness="2" Fill="{StaticResource NuAccentLight}" Data="M150,10 V76 M145,6 H155 L150,12 Z"/>
              </Canvas></Viewbox>
            </Border>
            <TextBlock Style="{StaticResource NuH2}" FontSize="19" Text="@@play.new.replay@@"/>
            <TextBlock x:Name="NuPlayReplaySaid" Style="{StaticResource NuMuted}" FontSize="14" Margin="0,2,0,0" Text="@@play.new.replay.said@@" Visibility="Collapsed"/>
            <WrapPanel Margin="0,10,0,0">
              <DockPanel Margin="0,0,12,6"><ContentControl Style="{StaticResource NuKey}" Content="Home" Margin="0,0,6,0"/><TextBlock Style="{StaticResource NuMuted}" FontSize="13.5" VerticalAlignment="Center" Text="@@play.new.replay.rec@@"/></DockPanel>
              <DockPanel Margin="0,0,12,6"><ContentControl Style="{StaticResource NuKey}" Content="F11" Margin="0,0,6,0"/><TextBlock Style="{StaticResource NuMuted}" FontSize="13.5" VerticalAlignment="Center" Text="@@play.new.replay.open@@"/></DockPanel>
            </WrapPanel>
            </StackPanel>
          </DockPanel>
        </Border>
        <Border x:Name="NuPlayPhotoCard" Style="{StaticResource NuCard}" Margin="0,0,16,0">
          <DockPanel>
            <Button DockPanel.Dock="Bottom" x:Name="NuPlayPhotoBtn" Style="{StaticResource NuBtn}" HorizontalAlignment="Left" Margin="0,8,0,0" Content="@@play.new.how@@"/>
            <StackPanel>
            <Border x:Name="NuPlayPhotoArt" Height="72" CornerRadius="10" Background="{StaticResource NuInk}" Margin="0,0,0,12" Visibility="Collapsed">
              <Viewbox><Canvas Width="312" Height="80">
                <Path Fill="{StaticResource NuAccent}" Data="M196,30 A10,10 0 1 1 176,30 A10,10 0 1 1 196,30 Z"/>
                <Path Fill="{StaticResource NuLine2}" Data="M92,66 L126,34 L146,52 L162,40 L190,66 Z"/>
                <Path Fill="{StaticResource NuLine}" Data="M140,66 L180,46 L220,66 Z"/>
                <Path Stroke="{StaticResource NuText}" StrokeThickness="2" StrokeLineJoin="Round" Data="M84,20 V8 H98 M214,8 H228 V20 M228,60 V72 H214 M98,72 H84 V60"/>
              </Canvas></Viewbox>
            </Border>
            <TextBlock Style="{StaticResource NuH2}" FontSize="19" Text="@@play.new.photo@@"/>
            <TextBlock x:Name="NuPlayPhotoSaid" Style="{StaticResource NuMuted}" FontSize="14" Margin="0,2,0,0" Text="@@play.new.photo.said@@" Visibility="Collapsed"/>
            <WrapPanel Margin="0,10,0,0">
              <ContentControl Style="{StaticResource NuKey}" Content="End" Margin="0,0,6,6"/>
              <TextBlock Style="{StaticResource NuMuted}" FontSize="13.5" VerticalAlignment="Center" Margin="0,0,0,6" Text="@@play.new.ingame@@"/>
            </WrapPanel>
            </StackPanel>
          </DockPanel>
        </Border>
        <Border x:Name="NuPlayTuneCard" Style="{StaticResource NuCard}" Margin="0,0,16,0">
          <DockPanel>
            <Button DockPanel.Dock="Bottom" x:Name="NuPlayTuneBtn" Style="{StaticResource NuBtn}" HorizontalAlignment="Left" Margin="0,8,0,0" Content="@@play.new.how@@"/>
            <StackPanel>
            <Border x:Name="NuPlayTuneArt" Height="72" CornerRadius="10" Background="{StaticResource NuInk}" Margin="0,0,0,12" Visibility="Collapsed">
              <Viewbox><Canvas Width="312" Height="80">
                <Path Stroke="{StaticResource NuLine2}" StrokeThickness="10" Data="M36,70 V60 M56,70 V56 M76,70 V58 M96,70 V50 M116,70 V47 M136,70 V49 M156,70 V41 M176,70 V38 M196,70 V34"/>
                <Path Stroke="{StaticResource NuAccent}" StrokeThickness="10" Data="M216,70 V28 M236,70 V24 M256,70 V20 M276,70 V20"/>
                <Path Stroke="{StaticResource NuTextMuted}" StrokeThickness="1.5" StrokeDashArray="4,4" Opacity="0.7" Data="M24,24 H288"/>
              </Canvas></Viewbox>
            </Border>
            <TextBlock Style="{StaticResource NuH2}" FontSize="19" Text="@@play.new.tune@@"/>
            <TextBlock x:Name="NuPlayTuneSaid" Style="{StaticResource NuMuted}" FontSize="14" Margin="0,2,0,0" Text="@@play.new.tune.said@@" Visibility="Collapsed"/>
            <WrapPanel Margin="0,10,0,0">
              <ContentControl Style="{StaticResource NuKey}" Content="F1" Margin="0,0,6,6"/>
              <TextBlock Style="{StaticResource NuMuted}" FontSize="13.5" VerticalAlignment="Center" Margin="0,0,0,6" Text="@@play.new.ingame@@"/>
            </WrapPanel>
            </StackPanel>
          </DockPanel>
        </Border>
      </UniformGrid>
      </StackPanel>

      <Grid x:Name="NuPlayAdvGrid" Visibility="Collapsed">
        <Grid.ColumnDefinitions><ColumnDefinition Width="1.45*"/><ColumnDefinition Width="18"/><ColumnDefinition Width="*"/></Grid.ColumnDefinitions>
        <StackPanel Grid.Column="0">
          <Border Style="{StaticResource NuCard}" Margin="0,0,0,14">
            <StackPanel>
              <DockPanel Margin="0,0,0,10">
                <Button x:Name="NuPlayAdvAllBtn" DockPanel.Dock="Right" Style="{StaticResource NuBtnGhost}" Padding="10,4" MinHeight="30" Content="@@play.adv.all@@"/>
                <TextBlock Style="{StaticResource NuH2}" FontSize="18" VerticalAlignment="Center" Text="@@play.adv.quick@@"/>
              </DockPanel>
              <WrapPanel Margin="0,0,0,12">
                <RadioButton x:Name="NuPlayAdvFps" Style="{StaticResource NuChoice}" GroupName="NuPlayAdvLook" Margin="0,0,6,6" Content="@@play.look.fps@@"/>
                <RadioButton x:Name="NuPlayAdvBalanced" Style="{StaticResource NuChoice}" GroupName="NuPlayAdvLook" Margin="0,0,6,6" Content="@@play.look.balanced@@"/>
                <RadioButton x:Name="NuPlayAdvPicture" Style="{StaticResource NuChoice}" GroupName="NuPlayAdvLook" Margin="0,0,6,6" Content="@@play.look.picture@@"/>
                <Button x:Name="NuPlayAdvUndoBtn" Style="{StaticResource NuBtnGhost}" Padding="10,4" MinHeight="34" Margin="2,0,0,6" Content="@@play.look.undo@@" Visibility="Collapsed"/>
              </WrapPanel>
              <Border x:Name="NuPlayAdvSixtyBox" Background="{StaticResource NuPanel2}" BorderBrush="{StaticResource NuLine}" BorderThickness="1" CornerRadius="10" Padding="12,8" Margin="0,0,0,12">
                <DockPanel>
                  <ToggleButton x:Name="NuPlayAdvSixty" DockPanel.Dock="Right" Style="{StaticResource NuToggle}" VerticalAlignment="Center" AutomationProperties.Name="@@play.adv.sixty@@"/>
                  <TextBlock Style="{StaticResource NuBody}" FontWeight="SemiBold" VerticalAlignment="Center" Text="@@play.adv.sixty@@"/>
                </DockPanel>
              </Border>
              <UniformGrid x:Name="NuPlayAdvQuickGrid" Columns="2" Margin="0,0,-10,-10">
                <Border Background="{StaticResource NuInk}" BorderBrush="{StaticResource NuLine}" BorderThickness="1" CornerRadius="10" Padding="12,8,12,10" Margin="0,0,10,10">
                  <StackPanel>
                    <TextBlock x:Name="NuPlayAdvScaleName" Style="{StaticResource NuBody}" FontSize="13.5" FontWeight="SemiBold" Margin="0,0,0,6" Text="@@set.name.upscaler_mode@@"/>
                    <ComboBox x:Name="NuPlayAdvScale" Style="{StaticResource NuCombo}" HorizontalAlignment="Stretch" AutomationProperties.Name="@@set.name.upscaler_mode@@"/>
                  </StackPanel>
                </Border>
                <Border Background="{StaticResource NuInk}" BorderBrush="{StaticResource NuLine}" BorderThickness="1" CornerRadius="10" Padding="12,8,12,10" Margin="0,0,10,10">
                  <StackPanel>
                    <TextBlock x:Name="NuPlayAdvRaysName" Style="{StaticResource NuBody}" FontSize="13.5" FontWeight="SemiBold" Margin="0,0,0,6" Text="@@set.name.ray_tracing@@"/>
                    <ToggleButton x:Name="NuPlayAdvRays" Style="{StaticResource NuToggle}" HorizontalAlignment="Left" Margin="0,4,0,0" AutomationProperties.Name="@@set.name.ray_tracing@@"/>
                  </StackPanel>
                </Border>
                <Border Background="{StaticResource NuInk}" BorderBrush="{StaticResource NuLine}" BorderThickness="1" CornerRadius="10" Padding="12,8,12,10" Margin="0,0,10,10">
                  <StackPanel>
                    <TextBlock x:Name="NuPlayAdvFgName" Style="{StaticResource NuBody}" FontSize="13.5" FontWeight="SemiBold" Margin="0,0,0,6" Text="@@set.name.frame_generation@@"/>
                    <ComboBox x:Name="NuPlayAdvFg" Style="{StaticResource NuCombo}" HorizontalAlignment="Stretch" AutomationProperties.Name="@@set.name.frame_generation@@"/>
                  </StackPanel>
                </Border>
                <Border Background="{StaticResource NuInk}" BorderBrush="{StaticResource NuLine}" BorderThickness="1" CornerRadius="10" Padding="12,8,12,10" Margin="0,0,10,10">
                  <StackPanel>
                    <TextBlock x:Name="NuPlayAdvCapName" Style="{StaticResource NuBody}" FontSize="13.5" FontWeight="SemiBold" Margin="0,0,0,6" Text="@@set.name.frame_rate@@"/>
                    <ComboBox x:Name="NuPlayAdvCap" Style="{StaticResource NuCombo}" HorizontalAlignment="Stretch" AutomationProperties.Name="@@set.name.frame_rate@@"/>
                  </StackPanel>
                </Border>
              </UniformGrid>
            </StackPanel>
          </Border>
          <Border Style="{StaticResource NuCard}">
            <DockPanel>
              <WrapPanel DockPanel.Dock="Right" VerticalAlignment="Center" Margin="12,0,0,0">
                <Button x:Name="NuPlayAdvBeforeBtn" Style="{StaticResource NuBtn}" Margin="0,0,8,0" Content="@@play.before.change@@"/>
                <Button x:Name="NuPlayAdvSavesBtn" Style="{StaticResource NuBtnGhost}" Content="@@play.adv.saves@@"/>
              </WrapPanel>
              <StackPanel VerticalAlignment="Center">
                <TextBlock Style="{StaticResource NuBody}" FontWeight="SemiBold" Text="@@play.adv.world@@"/>
                <TextBlock x:Name="NuPlayAdvBeforeText" Style="{StaticResource NuMuted}" FontSize="13.5" Margin="0,2,0,0"/>
              </StackPanel>
            </DockPanel>
          </Border>
        </StackPanel>

        <StackPanel Grid.Column="2">
          <Border Style="{StaticResource NuCard}" Margin="0,0,0,14">
            <StackPanel>
              <TextBlock Style="{StaticResource NuH2}" FontSize="18" Margin="0,0,0,8" Text="@@play.adv.pc@@"/>
              <TextBlock x:Name="NuPlayAdvPcGpu" Style="{StaticResource NuBody}" FontSize="14.5"/>
              <TextBlock x:Name="NuPlayAdvLast" Style="{StaticResource NuMuted}" FontSize="13.5" Margin="0,4,0,0" Visibility="Collapsed"/>
              <WrapPanel Margin="0,12,0,-6">
                <Button x:Name="NuPlayAdvPrepBtn" Style="{StaticResource NuBtn}" Margin="0,0,8,6" Content="@@play.adv.prepare@@"/>
                <Button x:Name="NuPlayAdvPcBtn" Style="{StaticResource NuBtnGhost}" Margin="0,0,4,6" Content="@@play.adv.details@@"/>
                <Button x:Name="NuPlayAdvLogsBtn" Style="{StaticResource NuBtnGhost}" Margin="0,0,4,6" Content="@@play.adv.logs@@"/>
                <Button x:Name="NuPlayAdvReportBtn" Style="{StaticResource NuBtnGhost}" Margin="0,0,0,6" Content="@@play.adv.report@@"/>
              </WrapPanel>
            </StackPanel>
          </Border>
          <Border Style="{StaticResource NuCard}" Padding="14,10" Margin="0,0,0,14">
            <TextBlock x:Name="NuPlayAdvSummary" Style="{StaticResource NuMuted}" FontSize="13.5"/>
          </Border>
          <Button x:Name="NuPlayAdvGoBtn" Style="{StaticResource NuBtnPlay}" Content="@@play.go@@" MinHeight="82" MinWidth="0"/>
        </StackPanel>
      </Grid>
    </StackPanel>
  </ScrollViewer>
</Grid>
'@
}

# ---- What is known ---------------------------------------------------------------------------------------------------

function New-NuPlayFacts {
    return @{
        Ready = $false; Gpu = ''; CardGB = 0; CanPlay = $true; ReadOnly = $false
        Notice = $null          # Text, Button, Press: what today's launcher says of this PC, the first of its notices
        Update = $null          # Title, Sub, CanNow, CanLater
        Last = $null            # Said, Fps, Minutes, Crash, Log: the player's own last session
        Wish = ''               # the look that is chosen: fps, balanced, picture, or ''
        Looks = $null           # fps, balanced, picture: each the tags of what it turns on
        Stays = ''              # what of the chosen look does not come, as the player chose it: a sentence of today's, or ''
        CanUndo = $false        # whether the last look choice can be taken back
        Before = ''             # ask: Play asks first; kept: the choice is remembered; '': nothing to say
    }
}

# What each look turns on, in today's own words for it (the parts of Get-WishPlan), without modes and without numbers.
function Read-NuPlayLooks {
    $looks = @{ fps = @(); balanced = @(); picture = @() }
    if (-not $script:Readings -or -not (Get-Command Get-WishPlan -ErrorAction SilentlyContinue) -or -not (Get-Command Get-AskNow -ErrorAction SilentlyContinue)) { return $null }
    $st = Get-AskNow
    $pc = Get-AskPc
    foreach ($wish in 'fps', 'balanced', 'picture') {
        $plan = Get-WishPlan $wish $pc $st
        $looks[$wish] = @(foreach ($part in @($plan.Parts)) {
                switch ("$($part.Key)") {
                    'p_fg' { 'fg' } 'p_fg_off' { 'fg_off' } 'p_scale_fast' { 'scale_fast' } 'p_scale_sharp' { 'scale_sharp' }
                    'p_rt_on' { 'rt_on' } 'p_rt_off' { 'rt_off' } 'p_card6' { 'card6' } 'p_weak' { 'weak' }
                }
            })
    }
    return $looks
}

# What is reckoned for the looks: what each turns on, and then whether Play asks first.
function Step-NuPlayLooks([switch]$Before) {
    $s = $script:NuPlayState
    if (-not $Before) {
        $s.Looks.Tags = $null
        try { $s.Looks.Tags = Read-NuPlayLooks } catch { Write-Host "new face: the three looks could not be reckoned: $($_.Exception.Message)" }
        $s.Looks.Stays = ''
        try { if ($s.Looks.Tags -and $s.Looks.Wish -and (Get-Command Get-AskStaysLine -ErrorAction SilentlyContinue)) { $s.Looks.Stays = [string](Get-AskStaysLine $s.Looks.Wish (Get-AskNow) (Get-AskLanguage)) } } catch { }
        return
    }
    $say = ''
    try {
        if (Get-Command Test-NuBeforeDue -ErrorAction SilentlyContinue) {
            if (Test-NuBeforeDue) { $say = 'ask' } elseif ((Get-NuBeforeSaved -Fresh).Remember) { $say = 'kept' }
        }
    } catch { }
    $s.Looks.Before = $say
}

function Read-NuPlayNow {
    $s = $script:NuPlayState
    $f = New-NuPlayFacts
    $f.ReadOnly = [bool]$script:ReadOnlyMode
    $f.CanPlay = Test-OldEnabled 'PlayBtn'
    $r = $script:Readings
    if ($r) {
        $f.Ready = $true
        $f.Gpu = ("$($r.GpuName)" -replace '\((?:R|TM)\)', '' -replace '^(?:NVIDIA|AMD|Intel)\s+(?:GeForce\s+|Radeon\s+)?', '').Trim()
        if ([int64]$r.CardMB -gt 0) { $f.CardGB = [int][Math]::Round([int64]$r.CardMB / 1024.0) }
    }
    # What today's launcher has to say of this PC: the first of its notices that is up, with its one button.
    # Before all of them: without the game, or with half of it, nothing starts.
    if ($r -and (-not "$($r.GameDir)" -or "$($r.GameExeState)" -eq 'missing')) { $f.Notice = @{ Text = (Get-NuText 'before.nogame'); Button = (Get-NuText 'before.nogame.btn'); Press = 'GameBrowse' } }
    elseif ($r -and "$($r.GameExeState)" -in 'cloud', 'incomplete' -and (Get-Command Get-NativeText -ErrorAction SilentlyContinue)) { $f.Notice = @{ Text = (Get-NativeText $(if ("$($r.GameExeState)" -eq 'cloud') { 'pc_cloud' } else { 'pc_incomplete' }) @('game_scarlett_master.exe') (Get-AskLanguage)); Button = (Get-NuText 'before.nogame.btn'); Press = 'GameBrowse' } }
    elseif (Test-OldShown 'DriverNoticeCard') { $f.Notice = @{ Text = (Get-OldText 'DriverNoticeText'); Button = (Get-OldText 'DriverDownloadBtn'); Press = 'DriverDownloadBtn'; Quiet = (Get-OldText 'DriverSuppressChk') } }
    elseif (Test-OldShown 'DlssNoticeCard') { $dlssBtn = Test-OldShown 'DlssNoticeGetBtn'; $f.Notice = @{ Text = (Get-OldText 'DlssNoticeText'); Button = $(if ($dlssBtn) { Get-OldText 'DlssNoticeGetBtn' } else { '' }); Press = $(if ($dlssBtn) { 'DlssNoticeGetBtn' } else { '' }) } }
    elseif (Test-OldShown 'HungLauncherCard') { $f.Notice = @{ Text = (Get-OldText 'HungLauncherText'); Button = (Get-OldText 'HungLauncherCloseBtn'); Press = 'HungLauncherCloseBtn' } }
    elseif (Test-OldShown 'WeakCpuCard') { $f.Notice = @{ Text = (Get-OldText 'WeakCpuText'); Button = (Get-OldText 'WeakCpuUseBtn'); Press = 'WeakCpuUseBtn'; Quiet = (Get-OldText 'WeakCpuLaterBtn') } }
    if ($f.Notice -and -not "$($f.Notice.Text)".Trim()) { $f.Notice = $null }
    if (-not $nu.NuFrameUpdate -and (Test-OldShown 'UpdateBanner')) {
        $far = if (Test-OldShown 'UpdateProgressBar') { [int](Get-OldValue 'UpdateProgressBar') } else { -1 }
        $f.Update = @{ Title = (Get-OldText 'UpdateBannerTitle'); Sub = "$(Get-OldText 'UpdateBannerSub')$(if ($far -ge 0) { "  $far %" })".Trim(); CanNow = [bool]((Test-OldShown 'UpdateNowBtn') -and (Test-OldEnabled 'UpdateNowBtn')); CanLater = (Test-OldShown 'UpdateLaterBtn') }
    }
    # The player's own last session, in today's words; its fps only where today's launcher measured them.
    $sum = $script:LastRunSummary
    if ($sum -and $sum.HasRun) {
        $f.Last = @{ Said = "$($sum.Title)"; Fps = 0; Minutes = 0; Crash = ("$($sum.Kind)" -eq 'crash'); Log = "$($sum.LogName)" }
        if ($script:PlayLimit -and [double]$script:PlayLimit.Fps -gt 0) { $f.Last.Fps = [int][Math]::Round([double]$script:PlayLimit.Fps) }
        if ($script:RunFacts -and [double]$script:RunFacts.Minutes -ge 1) { $f.Last.Minutes = [int][Math]::Floor([double]$script:RunFacts.Minutes) }
    }
    # The looks: reckoned when the page opens, after a choice, and when this PC has been read (they read the settings files).
    $for = "$([bool]$r)|$($script:Engine)|$($script:NuLang)"
    if ($s.Dirty -or $s.LooksFor -cne $for) {
        # (In the window: which look is chosen at once, the rest behind the picture in two pieces, and only where something it
        # goes by has changed since. Until then the page shows what it knew.)
        $at = if (Get-Command Get-NuBeforeLook -ErrorAction SilentlyContinue) { Get-NuBeforeLook } else { '' }
        $same = $at -and $s.Looks -and $s.LooksFor -ceq $for -and $s.LooksAt -ceq $at
        $s.Dirty = $false; $s.LooksFor = $for; $s.LooksAt = $at
        if (-not $same) {
            $s.Looks = @{ Wish = ''; Undo = $false; Stays = ''; Tags = $(if ($s.Looks) { $s.Looks.Tags } else { $null }); Before = $(if ($s.Looks) { [string]$s.Looks.Before } else { '' }) }
            try { $lIni = Read-LauncherIni $script:SettingsDir; $s.Looks.Wish = "$($lIni['wish'])"; $s.Looks.Undo = [bool]$lIni.ContainsKey('undo') } catch { }
            if (-not (Start-NuSoon { Step-NuPlayLooks; if (-not (Start-NuSoon { Step-NuPlayLooks -Before; Request-NuRefresh 'Play' })) { Step-NuPlayLooks -Before } })) { Step-NuPlayLooks; Step-NuPlayLooks -Before }
        }
    }
    if ($s.Looks) { $f.Wish = [string]$s.Looks.Wish; $f.CanUndo = [bool]$s.Looks.Undo; $f.Looks = $s.Looks.Tags; $f.Stays = [string]$s.Looks.Stays; $f.Before = [string]$s.Looks.Before }
    return $f
}

function Get-NuPlayFacts {
    $s = $script:NuPlayState
    if ($s.Facts) {
        $f = New-NuPlayFacts
        foreach ($k in @($s.Facts.Keys)) { $f[$k] = $s.Facts[$k] }
        return $f
    }
    return (Read-NuPlayNow)
}

# ---- What the buttons do ---------------------------------------------------------------------------------------------

# The big button: the page between Play and the game where it has something to ask, else today's PLAY.
function Invoke-NuPlayGo {
    $script:NuPlayState.Dirty = $true
    if (Get-Command Invoke-NuBeforeFromPlay -ErrorAction SilentlyContinue) { Invoke-NuBeforeFromPlay; return }
    Start-Game
}

# One of the three looks: today's answer to "What matters more to you?", which sets what is free and keeps what the
# player set by hand.
function Set-NuPlayLook([string]$Wish) {
    if ($Wish -notin 'fps', 'balanced', 'picture') { return }
    Invoke-Ask "wish:$Wish"
    $script:NuPlayState.Dirty = $true
    $script:NuPlayState.Stamp = ''
    Update-NuPlay
}

function Set-NuPlayAdvChoice([string]$Id, [string]$ChoiceId) {
    if ($script:NuPlayState.AdvBusy -or $script:ReadOnlyMode -or -not (Get-Command Invoke-F1SettingChange -ErrorAction SilentlyContinue)) { return }
    $m = if ($script:NuPlayState.Facts -and $script:NuPlayState.Facts.Model) { $script:NuPlayState.Facts.Model } else { $script:F1Model }
    if (-not $m -or -not $m.ItemsById -or -not $m.ItemsById.ContainsKey($Id)) { return }
    $it = $m.ItemsById[$Id]
    if ([string]$it.CurrentId -ieq $ChoiceId) { return }
    Invoke-F1SettingChange $it $ChoiceId
    $script:NuPlayState.Dirty = $true; $script:NuPlayState.Stamp = ''
    Request-NuRefresh 'Play'
}

function Show-NuPlayHow([string]$Title, [string]$Text) {
    Show-NuAsk -Title (Get-NuText $Title) -Text (Get-NuText $Text) -Buttons @(@{ Text = (Get-NuText 'play.new.ok'); Accent = $true })
}

function Connect-NuPlay {
    $s = $script:NuPlayState
    $s.Stamp = ''; $s.Dirty = $true
    $nu.NuPlayBtn.Add_Click({ Invoke-NuPlayGo })
    $nu.NuPlayBeforeBtn.Add_Click({ if (Get-Command Update-NuBefore -ErrorAction SilentlyContinue) { $script:NuBeforeState.Ask = $true }; Show-NuPage 'Before' })
    $nu.NuPlayLookFps.Add_Click({ Set-NuPlayLook 'fps' })
    $nu.NuPlayLookBalanced.Add_Click({ Set-NuPlayLook 'balanced' })
    $nu.NuPlayLookPicture.Add_Click({ Set-NuPlayLook 'picture' })
    $nu.NuPlayUndoBtn.Add_Click({
            if ($script:ReadOnlyMode) { return }
            Invoke-Ask 'undo'
            $script:NuPlayState.Dirty = $true
            $script:NuPlayState.Stamp = ''
            Update-NuPlay
        })
    # The one button of the PC line presses today's button for that notice.
    $nu.NuPlayPcBtn.Add_Click({
            switch ([string]$script:NuPlayState.NoticePress) {
                'DriverDownloadBtn' { [void](Invoke-OldClick 'DriverDownloadBtn') }
                'DlssNoticeGetBtn' { [void](Invoke-OldClick 'DlssNoticeGetBtn') }
                'GameBrowse' { if (-not (Invoke-OldClick 'GameBrowse')) { Set-Status (Get-NuText 'set.folder.cannot') } }
                'HungLauncherCloseBtn' { [void](Invoke-OldClick 'HungLauncherCloseBtn') }
                'WeakCpuUseBtn' { [void](Invoke-OldClick 'WeakCpuUseBtn') }
            }
            $script:NuPlayState.Dirty = $true
            Request-NuRefresh 'Play'
        })
    $nu.NuPlayPcQuiet.Add_Click({
            switch ([string]$script:NuPlayState.NoticePress) {
                'DriverDownloadBtn' { [void](Set-OldChecked 'DriverSuppressChk' $true) }
                'WeakCpuUseBtn' { [void](Invoke-OldClick 'WeakCpuLaterBtn') }
            }
            Request-NuRefresh 'Play'
        })
    # Two cards of today's, as they are: a start that went wrong (with its five buttons), and Classic that was retired.
    foreach ($card in 'EngineFailCard', 'ClassicRetiredCard') { if (Get-OldPart $card) { try { [void](Move-OldCard $card 'NuPlayOldHost') } catch { } } }
    $nu.NuPlayUpdateBtn.Add_Click({ [void](Invoke-OldClick 'UpdateNowBtn'); Request-NuRefresh 'Play' })
    $nu.NuPlayUpdateLater.Add_Click({ [void](Invoke-OldClick 'UpdateLaterBtn'); Request-NuRefresh 'Play' })
    $nu.NuPlayReplayBtn.Add_Click({ Show-NuPage 'Mods' })
    $nu.NuPlayPhotoBtn.Add_Click({ Show-NuPlayHow 'play.new.photo' 'play.new.photo.how' })
    $nu.NuPlayTuneBtn.Add_Click({ Show-NuPlayHow 'play.new.tune' 'play.new.tune.how' })
    foreach ($pair in @(@('NuPlayReplayCard', 'NuPlayReplayBtn', 'play.new.replay.said'), @('NuPlayPhotoCard', 'NuPlayPhotoBtn', 'play.new.photo.said'), @('NuPlayTuneCard', 'NuPlayTuneBtn', 'play.new.tune.said'))) {
        $tip = Get-NuText $pair[2]
        Set-NuHelpTip $nu[$pair[0]] $tip
        Set-NuHelpTip $nu[$pair[1]] $tip
    }
    $nu.NuPlayCustomBtn.Add_Click({
            if ($script:NuSettingsState -is [hashtable]) { $script:NuSettingsState.Chip = 'mine'; $script:NuSettingsState.Group = ''; $script:NuSettingsState.Query = '' }
            Set-NuMode 'advanced'
            Show-NuPage 'Settings'
        })
    $nu.NuPlayAdvGoBtn.Add_Click({ Invoke-NuPlayGo })
    $nu.NuPlayAdvAllBtn.Add_Click({ Show-NuPage 'Settings' })
    $nu.NuPlayAdvFps.Add_Click({ Set-NuPlayLook 'fps' })
    $nu.NuPlayAdvBalanced.Add_Click({ Set-NuPlayLook 'balanced' })
    $nu.NuPlayAdvPicture.Add_Click({ Set-NuPlayLook 'picture' })
    $nu.NuPlayAdvUndoBtn.Add_Click({ if (-not $script:ReadOnlyMode) { Invoke-Ask 'undo'; $script:NuPlayState.Dirty = $true; $script:NuPlayState.Stamp = ''; Update-NuPlay } })
    $nu.NuPlayAdvSixty.Add_Click({ param($s, $e) Set-NuPlayAdvChoice 'fps60' $(if ($s.IsChecked) { 'on' } else { 'off' }) })
    $nu.NuPlayAdvRays.Add_Click({ param($s, $e) Set-NuPlayAdvChoice 'ray_tracing' $(if ($s.IsChecked) { 'on' } else { 'off' }) })
    $nu.NuPlayAdvScale.Add_SelectionChanged({ param($s, $e) if ($s.SelectedItem -and $s.SelectedItem.Tag) { Set-NuPlayAdvChoice 'upscaler_mode' ([string]$s.SelectedItem.Tag) } })
    $nu.NuPlayAdvFg.Add_SelectionChanged({ param($s, $e) if ($s.SelectedItem -and $s.SelectedItem.Tag) { Set-NuPlayAdvChoice 'frame_generation' ([string]$s.SelectedItem.Tag) } })
    $nu.NuPlayAdvCap.Add_SelectionChanged({ param($s, $e) if ($s.SelectedItem -and $s.SelectedItem.Tag) { Set-NuPlayAdvChoice 'frame_rate' ([string]$s.SelectedItem.Tag) } })
    $nu.NuPlayAdvBeforeBtn.Add_Click({ if (Get-Command Update-NuBefore -ErrorAction SilentlyContinue) { $script:NuBeforeState.Ask = $true }; Show-NuPage 'Before' })
    $nu.NuPlayAdvSavesBtn.Add_Click({ Show-NuPage 'Help'; if (Get-Command Show-NuHelpView -ErrorAction SilentlyContinue) { Show-NuHelpView 'Saves' } })
    $nu.NuPlayAdvPrepBtn.Add_Click({ if ("$($script:Engine)" -eq 'native' -and (Get-Command Start-NativeGame -ErrorAction SilentlyContinue)) { Start-NativeGame -First 'shaders' } else { [void](Invoke-OldClick 'PreloadBtn') } })
    $nu.NuPlayAdvPcBtn.Add_Click({ Show-NuPage 'Help'; if (Get-Command Show-NuHelpView -ErrorAction SilentlyContinue) { Show-NuHelpView 'Pc' } })
    $nu.NuPlayAdvLogsBtn.Add_Click({ if (Get-Command Open-Logs -ErrorAction SilentlyContinue) { Open-Logs } })
    $nu.NuPlayAdvReportBtn.Add_Click({ Show-NuPage 'Help'; if (Get-Command Invoke-NuHelpReport -ErrorAction SilentlyContinue) { Invoke-NuHelpReport } elseif (Get-Command Start-Report -ErrorAction SilentlyContinue) { Start-Report } })
    Set-NuHelpTip $nu.NuPlayAdvSixtyBox (Get-NuText 'play.adv.sixty.tip')
    Set-NuHelpTip $nu.NuPlayAdvSixty (Get-NuText 'play.adv.sixty.tip')
    Set-NuHelpTip $nu.NuPlayAdvRays (Get-NuText 'set.row.rays.line')
    Set-NuHelpTip $nu.NuPlayAdvFg (Get-NuText 'set.row.fg.line')
}

function Close-NuPlay { $script:NuPlayState.Dirty = $true }

# ---- What is shown ---------------------------------------------------------------------------------------------------

function Set-NuPlaySeen([string]$Name, [bool]$On) {
    $el = $nu[$Name]
    if (-not $el) { return }
    $v = if ($On) { 'Visible' } else { 'Collapsed' }
    if ("$($el.Visibility)" -ne $v) { $el.Visibility = $v }
}

# The small labels under a look.
function Set-NuPlayTags([string]$Name, [string[]]$Keys) {
    $panel = $nu[$Name]
    if (-not $panel) { return }
    $panel.Children.Clear()
    foreach ($key in @($Keys)) {
        if (-not $key) { continue }
        $text = New-Object Windows.Controls.TextBlock
        $text.Text = Get-NuText "play.tag.$key"
        $text.FontSize = $(if ($script:NuSmall) { 11.5 } else { 12 })
        $soft = Get-NuResource 'NuTextMuted'; if ($soft) { $text.Foreground = $soft }
        $box = New-Object Windows.Controls.Border
        $box.Child = $text
        $box.CornerRadius = New-Object Windows.CornerRadius(6)
        $box.BorderThickness = New-Object Windows.Thickness(1)
        $box.Padding = New-Object Windows.Thickness(7, 2, 7, 3)
        $box.Margin = New-Object Windows.Thickness(0, 0, 5, 5)
        $line = Get-NuResource 'NuLine2'; if ($line) { $box.BorderBrush = $line }
        $back = Get-NuResource 'NuPanel2'; if ($back) { $box.Background = $back }
        [void]$panel.Children.Add($box)
    }
}

# After a crash, once for each: one sentence, two buttons (spec, 10). What is known is said, no more.
function Show-NuPlayCrash($Last) {
    $s = $script:NuPlayState
    $s.CrashSaid = [string]$Last.Log
    if (-not $script:ReadOnlyMode) { try { $ini = Read-LauncherIni $script:SettingsDir; $ini['play_crash_said'] = [string]$Last.Log; Write-LauncherIni $script:SettingsDir $ini } catch { } }
    Show-NuAsk -Title (Get-NuText 'play.crash') -Text '' -Buttons @(
        @{ Text = (Get-NuText 'play.crash.report'); Accent = $true; Do = { Show-NuPage 'Help'; try { if (Get-Command Invoke-NuHelpReport -ErrorAction SilentlyContinue) { Invoke-NuHelpReport } else { Start-Report } } catch { } } },
        @{ Text = (Get-NuText 'play.crash.again'); Do = { Invoke-NuPlayGo } },
        # (The last one is what Esc and B do: nothing. It was "Play again", and Esc started the game.)
        @{ Text = (Get-NuText 'play.new.ok') }
    )
}

function Update-NuPlay {
    $s = $script:NuPlayState
    $f = Get-NuPlayFacts
    $dot = [string][char]0xB7
    $notice = if ($f.Notice) { "$($f.Notice.Text)|$($f.Notice.Button)|$($f.Notice.Press)|$($f.Notice.Quiet)" } else { '' }
    $update = if ($f.Update) { "$($f.Update.Title)|$($f.Update.Sub)|$($f.Update.CanNow)|$($f.Update.CanLater)" } else { '' }
    $last = if ($f.Last) { "$($f.Last.Said)|$($f.Last.Fps)|$($f.Last.Minutes)|$($f.Last.Crash)|$($f.Last.Log)" } else { '' }
    $looks = if ($f.Looks) { "$(@($f.Looks.fps) -join ',')/$(@($f.Looks.balanced) -join ',')/$(@($f.Looks.picture) -join ',')" } else { '-' }
    # The drawings of the three tiles: where the window is high enough for all of the page with them.
    $art = -not $script:NuSmall -and $script:NuRoot -and $script:NuRoot.ActualHeight -ge $(790 + $(if ($f.Update) { 70 } else { 0 }) + $(if ($f.Notice) { 40 } else { 0 })) -and -not (Test-OldShown 'EngineFailCard')
    $offered = Test-NuModeOffered
    $advPlay = $offered -and ((Get-NuMode) -eq 'advanced')
    $advModel = if ($f.Model) { $f.Model } else { $script:F1Model }
    $customCount = 0
    if ($offered -and -not $advPlay -and $advModel -and $advModel.AllItems) {
        if (Get-Command Get-NuSettingsCustomCountFromModel -ErrorAction SilentlyContinue) {
            $customCount = Get-NuSettingsCustomCountFromModel $advModel
        } else {
            foreach ($ci in @($advModel.AllItems)) {
                if ([string]$ci.CurrentId -ine [string]$ci.DefaultId -and $script:NuSettingsSimpleIds -notcontains [string]$ci.Id) { $customCount++ }
            }
        }
    }
    $advKey = if ($advPlay -and $advModel -and $advModel.ItemsById) { @('fps60', 'upscaler_mode', 'ray_tracing', 'frame_generation', 'frame_rate' | ForEach-Object { if ($advModel.ItemsById.ContainsKey($_)) { "$_=" + [string]$advModel.ItemsById[$_].CurrentId } }) -join ',' } else { '' }
    $stamp = @($script:NuLang, $script:NuSmall, $offered, $advPlay, $customCount, $advKey, $art, $f.Ready, $f.Gpu, $f.CardGB, $f.CanPlay, $f.ReadOnly, $notice, $update, $last, $f.Wish, $f.CanUndo, $looks, $f.Stays, $f.Before) -join '|'
    if ($stamp -cne $s.Stamp) {
        $s.Stamp = $stamp
        $s.Applied = [int]$s.Applied + 1

        # This PC: quiet while all is well, one sentence and one button when not.
        Set-NuPlaySeen 'NuPlayPcLine' (-not $f.Notice)
        Set-NuPlaySeen 'NuPlayPcBox' ([bool]$f.Notice)
        if ($f.Notice) {
            $nu.NuPlayPcSaid.Text = [string]$f.Notice.Text
            $nu.NuPlayPcBtn.Content = [string]$f.Notice.Button
            Set-NuPlaySeen 'NuPlayPcBtn' ([bool]("$($f.Notice.Button)" -and "$($f.Notice.Press)"))
            $nu.NuPlayPcQuiet.Content = [string]$f.Notice.Quiet
            Set-NuPlaySeen 'NuPlayPcQuiet' ([bool]"$($f.Notice.Quiet)")
            $s.NoticePress = [string]$f.Notice.Press
        } else {
            $s.NoticePress = ''
            if (-not $f.Ready) { $nu.NuPlayPcText.Text = Get-NuText 'play.pc.looking' }
            else {
                $said = Get-NuText 'play.pc.ready'
                if ($f.Gpu -and $f.CardGB -gt 0) { $said = "$said  $dot  $(Get-NuText 'play.pc.card' @($f.Gpu, $f.CardGB))" } elseif ($f.Gpu) { $said = "$said  $dot  $($f.Gpu)" }
                $nu.NuPlayPcText.Text = $said
            }
            $fill = Get-NuResource $(if ($f.Ready) { 'NuOk' } else { 'NuTextMuted' })
            if ($fill) { $nu.NuPlayPcDot.Fill = $fill }
        }

        Set-NuPlaySeen 'NuPlayUpdate' ([bool]$f.Update)
        if ($f.Update) {
            $nu.NuPlayUpdateTitle.Text = [string]$f.Update.Title
            $nu.NuPlayUpdateSub.Text = [string]$f.Update.Sub
            Set-NuPlaySeen 'NuPlayUpdateSub' ([bool]"$($f.Update.Sub)")
            Set-NuPlaySeen 'NuPlayUpdateBtn' ([bool]$f.Update.CanNow)
            Set-NuPlaySeen 'NuPlayUpdateLater' ([bool]$f.Update.CanLater)
        }

        $nu.NuPlayBtn.IsEnabled = [bool]$f.CanPlay
        $nu.NuPlayBtn.MinHeight = $(if ($script:NuSmall) { 66 } else { 96 })
        $nu.NuPlayBtn.MinWidth = $(if ($script:NuSmall) { 290 } else { 430 })
        $nu.NuPlayBtn.FontSize = $(if ($script:NuSmall) { 27 } else { 36 })

        # The last session: the player's own, in today's words. Before one there is no number here.
        $said = ''
        if ($f.Last -and -not $f.Last.Crash) {
            # (Today's launcher keeps it in English and puts it into the language only on its own card.)
            $parts = @($(if (Get-Command Get-UiText -ErrorAction SilentlyContinue) { Get-UiText "$($f.Last.Said)".Trim() } else { "$($f.Last.Said)".Trim() }))
            if ([int]$f.Last.Fps -gt 0) { $parts += Get-NuText 'play.last.fps' @([int]$f.Last.Fps) }
            if ([int]$f.Last.Minutes -gt 0) { $parts += Get-NuText 'play.last.minutes' @([int]$f.Last.Minutes) }
            $said = (@($parts | Where-Object { $_ }) -join "  $dot  ")
        }
        $nu.NuPlayLast.Text = $said
        Set-NuPlaySeen 'NuPlayLast' ([bool]$said)
        $nu.NuPlayBefore.Text = if ($f.Before -eq 'kept') { Get-NuText 'play.before.kept' } else { '' }
        Set-NuPlaySeen 'NuPlayBefore' ($f.Before -eq 'kept')
        Set-NuPlaySeen 'NuPlayBeforeBtn' ($f.Before -eq 'kept')
        Set-NuHelpTip $nu.NuPlayBtn $(if ($f.Before -eq 'ask') { Get-NuText 'play.before.ask' } else { '' })

        # The three looks: the chosen one, and under each what it turns on.
        $nu.NuPlayLookFps.IsChecked = ($f.Wish -eq 'fps')
        $nu.NuPlayLookBalanced.IsChecked = ($f.Wish -eq 'balanced')
        $nu.NuPlayLookPicture.IsChecked = ($f.Wish -eq 'picture')
        foreach ($look in 'Fps', 'Balanced', 'Picture') {
            $nu["NuPlayLook$look"].IsEnabled = -not $f.ReadOnly
            $tags = if ($f.Looks) { @($f.Looks[$look.ToLowerInvariant()]) } else { @() }
            if ($f.Looks -and -not $tags.Count) { $tags = @('as') }
            Set-NuPlayTags "NuPlayTags$look" $tags
            $nu["NuPlayTags$look"].MinHeight = $(if ($f.Looks) { 0 } else { 28 })   # (the room of one line of them, until they are known)
        }

        $canUndo = [bool]$f.CanUndo -and -not $f.ReadOnly
        $nu.NuPlayStays.Text = [string]$f.Stays
        Set-NuPlaySeen 'NuPlayStays' ([bool]$f.Stays)
        $nu.NuPlayCustomBtn.Content = if ($customCount -gt 0) { Get-NuText 'play.adv.custom' @($customCount) } else { '' }
        Set-NuPlaySeen 'NuPlayCustomBtn' ($customCount -gt 0)
        Set-NuPlaySeen 'NuPlayUndoBtn' $canUndo
        Set-NuPlaySeen 'NuPlayLookFoot' ([bool]$f.Stays -or $canUndo -or ($customCount -gt 0))

        foreach ($n in 'NuPlayReplayArt', 'NuPlayPhotoArt', 'NuPlayTuneArt') { Set-NuPlaySeen $n $art }
        foreach ($n in 'NuPlayReplaySaid', 'NuPlayPhotoSaid', 'NuPlayTuneSaid') { Set-NuPlaySeen $n $false }

        Set-NuPlaySeen 'NuPlaySimplePanel' (-not $advPlay)
        Set-NuPlaySeen 'NuPlayAdvGrid' $advPlay
        if ($advPlay) {
            $s.AdvBusy = $true
            try {
                $nu.NuPlayAdvFps.IsChecked = ($f.Wish -eq 'fps'); $nu.NuPlayAdvBalanced.IsChecked = ($f.Wish -eq 'balanced'); $nu.NuPlayAdvPicture.IsChecked = ($f.Wish -eq 'picture')
                foreach ($ln in 'NuPlayAdvFps', 'NuPlayAdvBalanced', 'NuPlayAdvPicture') { $nu[$ln].IsEnabled = -not $f.ReadOnly }
                Set-NuPlaySeen 'NuPlayAdvUndoBtn' $canUndo
                $nu.NuPlayAdvGoBtn.IsEnabled = [bool]$f.CanPlay
                $nu.NuPlayAdvPrepBtn.IsEnabled = -not $f.ReadOnly -and -not [bool]$script:EngineBusy
                $nu.NuPlayAdvPcGpu.Text = $nu.NuPlayPcText.Text
                $nu.NuPlayAdvLast.Text = $said
                Set-NuPlaySeen 'NuPlayAdvLast' ([bool]$said)
                $nu.NuPlayAdvBeforeText.Text = if ($f.Before -eq 'kept') { Get-NuText 'play.before.kept' } else { Get-NuText 'play.before.ask' }
                $by = if ($advModel -and $advModel.ItemsById) { $advModel.ItemsById } else { @{} }
                $fillCombo = {
                    param($box, $it)
                    if (-not $it) { $box.IsEnabled = $false; return '' }
                    $box.Items.Clear()
                    $curLabel = ''
                    foreach ($ch in @($it.Choices)) {
                        $cbi = New-Object Windows.Controls.ComboBoxItem; $cbi.Content = [string]$ch.Label; $cbi.Tag = [string]$ch.Id
                        [void]$box.Items.Add($cbi)
                        if ([string]$ch.Id -ieq [string]$it.CurrentId) { $box.SelectedItem = $cbi; $curLabel = [string]$ch.Label }
                    }
                    $box.IsEnabled = -not $f.ReadOnly
                    if ($it.About) { Set-NuHelpTip $box ([string]$it.About) }
                    return $curLabel
                }
                $sixtyIt = $by['fps60']
                $nu.NuPlayAdvSixty.IsChecked = [bool]($sixtyIt -and [string]$sixtyIt.CurrentId -ieq 'on')
                $nu.NuPlayAdvSixty.Content = Get-NuText $(if ($nu.NuPlayAdvSixty.IsChecked) { 'set.on' } else { 'set.off' })
                $nu.NuPlayAdvSixty.IsEnabled = [bool]($sixtyIt -and -not $f.ReadOnly)
                $raysIt = $by['ray_tracing']
                $nu.NuPlayAdvRays.IsChecked = [bool]($raysIt -and [string]$raysIt.CurrentId -ieq 'on')
                $nu.NuPlayAdvRays.Content = Get-NuText $(if ($nu.NuPlayAdvRays.IsChecked) { 'set.on' } else { 'set.off' })
                $nu.NuPlayAdvRays.IsEnabled = [bool]($raysIt -and -not $f.ReadOnly)
                $scaleTxt = & $fillCombo $nu.NuPlayAdvScale $by['upscaler_mode']
                $fgTxt = & $fillCombo $nu.NuPlayAdvFg $by['frame_generation']
                $capTxt = & $fillCombo $nu.NuPlayAdvCap $by['frame_rate']
                $sumParts = @()
                if ($nu.NuPlayAdvSixty.IsChecked) { $sumParts += (Get-NuText 'play.adv.sixty') }
                if ($scaleTxt) { $sumParts += $scaleTxt }
                if ($raysIt) { $sumParts += "$(Get-NuText 'set.name.ray_tracing'): $($nu.NuPlayAdvRays.Content)" }
                if ($fgTxt) { $sumParts += "$(Get-NuText 'set.name.frame_generation'): $fgTxt" }
                if ($capTxt) { $sumParts += $capTxt }
                if (-not $sumParts.Count) { $sumParts += (Get-NuText 'play.pc.ready') }
                $nu.NuPlayAdvSummary.Text = Get-NuText 'play.adv.summary' @(($sumParts -join "  $dot  "))
                $nu.NuPlayAdvQuickGrid.Columns = if ($script:NuSmall) { 1 } else { 2 }
            } finally { $s.AdvBusy = $false }
        }
    }
    # (The frame clears the hints whenever a page opens: said again at every refresh; it leaves them alone while they are the same.)
    Set-NuHints @(@{ Pad = 'A'; Text = 'play.hint' })

    # After a crash, once: said over the page (never in a test or a picture of today's state).
    if ($f.Last -and $f.Last.Crash -and $f.Last.Log -and (Get-NuPage) -eq 'Play' -and -not $script:NuState.Ask) {
        if (-not $s.CrashSaid -and -not $s.Facts) { try { $s.CrashSaid = "$((Read-LauncherIni $script:SettingsDir)['play_crash_said'])" } catch { }; if (-not $s.CrashSaid) { $s.CrashSaid = '-' } }
        if ([string]$f.Last.Log -cne [string]$s.CrashSaid -and ($s.Facts -or (-not $Snapshot -and -not $SelfTest))) { Show-NuPlayCrash $f.Last }
    }
}

# ---- Pictures and the self-test --------------------------------------------------------------------------------------

function New-NuPlaySample([hashtable]$With = @{}) {
    $f = @{
        Ready = $true; Gpu = 'RTX 4070'; CardGB = 12; CanPlay = $true; Wish = 'balanced'; Before = 'ask'
        Looks = @{ fps = @('fg', 'scale_fast', 'rt_off'); balanced = @('fg'); picture = @('fg', 'scale_sharp') }
    }
    foreach ($k in @($With.Keys)) { $f[$k] = $With[$k] }
    return $f
}

function Get-NuPlayShots {
    return @(
        @{ Name = 'first'; Set = { $script:NuPlayState.Facts = New-NuPlaySample @{ Wish = '' } } },
        @{ Name = 'ready'; Set = { $script:NuPlayState.Facts = New-NuPlaySample @{ Before = 'kept'; Last = @{ Said = 'Last run ended normally.'; Fps = 71; Minutes = 48; Crash = $false; Log = 'a.log' } } } },
        @{ Name = 'pc-speaks-up'; Set = { $script:NuPlayState.Facts = New-NuPlaySample @{ Notice = @{ Text = 'Your graphics driver is two years old, and the game runs faster with a new one.'; Button = 'Get the new driver'; Press = 'DriverDownloadBtn'; Quiet = 'Do not remind me for this driver version' } } } },
        @{ Name = 'update'; Set = { $script:NuPlayState.Facts = New-NuPlaySample @{ Update = @{ Title = 'Xiaohu 4.3.4 is out. Download now?'; Sub = 'Your saves, mods and settings stay as they are.'; CanNow = $true; CanLater = $true } } } },
        @{ Name = 'stays'; Set = { $script:NuPlayState.Facts = New-NuPlaySample @{ Wish = 'fps'; Stays = $(if (Get-Command Get-WishStaysLine -ErrorAction SilentlyContinue) { Get-WishStaysLine @('mode', 'scale', 'fg', 'rt', 'cap') $script:NuLang } else { 'The mode stays.' }) } } },
        @{ Name = 'not-read-yet'; Set = { $script:NuPlayState.Facts = @{ Ready = $false; CanPlay = $true } } },
        @{ Name = 'adv-play'; Set = { $script:NuState.ForceAdvanced = $true; $script:NuMode = 'advanced'; $script:NuState.ModeStamp = ''; Sync-NuModeUi; $script:NuPlayState.Facts = New-NuPlaySample @{ Before = 'kept'; Last = @{ Said = 'Last run ended normally.'; Fps = 71; Minutes = 48; Crash = $false; Log = 'a.log' } } } }
    )
}

function Test-NuPlay([scriptblock]$check) {
    $s = $script:NuPlayState
    $was = @{}; foreach ($k in @($s.Keys)) { $was[$k] = $s[$k] }
    $wasReadings = $script:Readings
    $click = { param($el) $el.RaiseEvent((New-Object Windows.RoutedEventArgs -ArgumentList ([Windows.Controls.Primitives.ButtonBase]::ClickEvent))) }
    $seen = { param([string]$n) [bool]($nu[$n] -and "$($nu[$n].Visibility)" -eq 'Visible') }
    try {
        $wired = 'NuPlayRoot', 'NuPlayBtn', 'NuPlayPcText', 'NuPlayPcBox', 'NuPlayPcBtn', 'NuPlayUpdate', 'NuPlayUpdateBtn', 'NuPlayUpdateLater', 'NuPlayLast', 'NuPlayBefore', 'NuPlayBeforeBtn',
            'NuPlayLookFps', 'NuPlayLookBalanced', 'NuPlayLookPicture', 'NuPlayTagsFps', 'NuPlayTagsBalanced', 'NuPlayTagsPicture', 'NuPlayUndoBtn', 'NuPlayReplayBtn', 'NuPlayPhotoBtn', 'NuPlayTuneBtn'
        $lack = @($wired | Where-Object { -not $nu[$_] })
        & $check (-not $lack.Count -and "$($nu.NuPlayBtn.Content)" -ceq (Get-NuText 'play.go')) "page Play: built, with its big button and every control it wires ($($lack -join ', '))"

        # Nothing read yet: calm, and the button is there.
        $s.Facts = $null; $s.Stamp = ''; $s.Dirty = $true; $script:Readings = $null
        $threw = ''
        try { Update-NuPlay } catch { $threw = $_.Exception.Message }
        & $check (-not $threw -and $nu.NuPlayPcText.Text -ceq (Get-NuText 'play.pc.looking') -and -not (& $seen 'NuPlayPcBox') -and -not (& $seen 'NuPlayLast')) "page Play: with nothing read yet it says that it looks at this PC, and no number ($threw)"
        $script:Readings = $wasReadings

        # All is well: the quiet line, the chosen look, what each turns on, and no fps before a session.
        $s.Facts = New-NuPlaySample; $s.Stamp = ''; Update-NuPlay
        $tags = @($nu.NuPlayTagsFps.Children | ForEach-Object { $_.Child.Text }) -join ', '
        & $check ((& $seen 'NuPlayPcLine') -and $nu.NuPlayPcText.Text -match 'RTX 4070' -and $nu.NuPlayLookBalanced.IsChecked -and -not $nu.NuPlayLookFps.IsChecked) "page Play: the PC line is quiet and names the card, Balanced is the chosen look ($($nu.NuPlayPcText.Text))"
        & $check ($tags -ceq "$(Get-NuText 'play.tag.fg'), $(Get-NuText 'play.tag.scale_fast'), $(Get-NuText 'play.tag.rt_off')") "page Play: under a look stands what it turns on ($tags)"
        $shown = @('NuPlayPcText', 'NuPlayLast', 'NuPlayBefore' | Where-Object { & $seen $_ } | ForEach-Object { $nu[$_].Text }) -join ' '
        & $check (-not (& $seen 'NuPlayLast') -and $shown -notmatch 'fps' -and $tags -notmatch '\d') "page Play: no fps is said before the player's own first session ($shown)"
        $n = $s.Applied; Update-NuPlay; Update-NuPlay
        & $check ($s.Applied -eq $n) "page Play: a refresh with nothing new leaves the controls alone ($n, $($s.Applied))"

        # The ring of the focus stands 10 outside the big button: the page's scroll area must not cut it off.
        Show-NuPage 'Play'
        if ($nu.NuPlayBtn.ActualWidth -le 0) { Set-NuLayout 1200 800 }
        $script:NuRoot.UpdateLayout()
        $at = $nu.NuPlayBtn.TranslatePoint((New-Object Windows.Point(0, 0)), $nu.NuPlayScroll)
        & $check ($at.X -ge 10 -and $at.Y -ge 10) "page Play: there is room for the focus ring around the big button ($([int]$at.X), $([int]$at.Y))"

        # After a session: its own numbers, in one line.
        $s.Facts = New-NuPlaySample @{ Last = @{ Said = 'Last run ended normally.'; Fps = 71; Minutes = 48; Crash = $false; Log = 'a.log' } }; Update-NuPlay
        & $check ((& $seen 'NuPlayLast') -and $nu.NuPlayLast.Text -match '71 fps' -and $nu.NuPlayLast.Text -match '48 minutes') "page Play: after a session its fps and minutes stand in one line ($($nu.NuPlayLast.Text))"

        # Something is wrong: one sentence, one button, and it presses today's.
        $s.Facts = New-NuPlaySample @{ Notice = @{ Text = 'The driver is old.'; Button = 'Get the new driver'; Press = 'DriverDownloadBtn' } }; Update-NuPlay
        $told = @{ Old = ''; Game = 0; Before = 0; Ask = ''; Page = '' }
        & {
            function Invoke-OldClick([string]$Name) { $told.Old = $Name; return $true }
            & $click $nu.NuPlayPcBtn
        }
        & $check ((& $seen 'NuPlayPcBox') -and -not (& $seen 'NuPlayPcLine') -and $nu.NuPlayPcSaid.Text -ceq 'The driver is old.' -and "$($nu.NuPlayPcBtn.Content)" -ceq 'Get the new driver' -and $told.Old -ceq 'DriverDownloadBtn') "page Play: when this PC has something to say it is one sentence and one button, which presses today's ($($told.Old))"

        # Without the game, or with half of it, this PC is not ready: said at once, with the way to choose the folder.
        $s.Facts = $null
        $none = foreach ($c in @('', ''), @('D:\Games\Game', 'incomplete'), @('D:\Games\Game', 'ok')) {
            $script:Readings = @{ GpuName = 'NVIDIA GeForce RTX 4070'; CardMB = 12282; GameDir = $c[0]; GameExeState = $c[1] }; $s.Stamp = ''
            & { if (-not (Get-Command Get-NativeText -ErrorAction SilentlyContinue)) { function Get-NativeText { 'half a game' }; function Get-AskLanguage { 'en' } }; function Test-OldShown { $false }; function Start-NuSoon { $true }; function Invoke-OldClick([string]$Name) { $told.Old = $Name; return $true }; $told.Old = ''; Update-NuPlay; if (& $seen 'NuPlayPcBox') { & $click $nu.NuPlayPcBtn } }
            "$(& $seen 'NuPlayPcLine') $($nu.NuPlayPcSaid.Text -ceq (Get-NuText 'before.nogame')) $($told.Old)"
        }
        $script:Readings = $wasReadings
        & $check (($none -join '|') -ceq 'False True GameBrowse|False False GameBrowse|True False ') "page Play: without the game, or with half of it, it does not say that this PC is ready, and offers to choose the folder ($($none -join '|'))"

        # An update: said, with today's two buttons.
        $s.Facts = New-NuPlaySample @{ Update = @{ Title = 'Xiaohu 4.3.2 is here.'; Sub = ''; CanNow = $true; CanLater = $true } }; Update-NuPlay
        & {
            function Invoke-OldClick([string]$Name) { $told.Old = $Name; return $true }
            & $click $nu.NuPlayUpdateBtn
        }
        & $check ((& $seen 'NuPlayUpdate') -and $nu.NuPlayUpdateTitle.Text -ceq 'Xiaohu 4.3.2 is here.' -and $told.Old -ceq 'UpdateNowBtn') "page Play: an update is said and its button presses today's ($($told.Old))"

        # The big button: the page before the game where that is due, else today's PLAY.
        $s.Facts = New-NuPlaySample; Update-NuPlay
        & {
            function Start-Game { $told.Game++ }
            function Invoke-NuBeforeFromPlay { $told.Before++ }
            & $click $nu.NuPlayBtn
        }
        & $check ($told.Before -eq 1 -and $told.Game -eq 0) "page Play: the big button goes by the page before the game ($($told.Before), $($told.Game))"
        & {
            function Start-Game { $told.Game++ }
            function Test-NuBeforeDue { $false }
            function Get-NuBeforeSaved { @{ Remember = $false } }
            function Get-NuBeforeFacts { @{ Ready = $true; GameDir = 'D:\Games\Game' } }
            & $click $nu.NuPlayBtn
        }
        & $check ($told.Game -eq 1) "page Play: where nothing is to be asked the big button is today's PLAY ($($told.Game))"
        $s.Facts = New-NuPlaySample @{ CanPlay = $false }; Update-NuPlay; $off = $nu.NuPlayBtn.IsEnabled
        $s.Facts = New-NuPlaySample; Update-NuPlay; $on = $nu.NuPlayBtn.IsEnabled
        & $check (-not $off -and $on) "page Play: the big button can be pressed whenever today's PLAY can ($off $on)"

        # A look: today's answer to the question.
        & {
            function Invoke-Ask([string]$Id) { $told.Ask = $Id }
            & $click $nu.NuPlayLookFps
        }
        & $check ($told.Ask -ceq 'wish:fps') "page Play: a look is today's answer to what matters more ($($told.Ask))"

        # What of the look stays as the player chose it stands under the three, and Undo takes back the last choice.
        $stays = foreach ($t in 'The mode stays.', '') { $s.Facts = New-NuPlaySample @{ Stays = $t }; Update-NuPlay; "$(& $seen 'NuPlayStays') $($nu.NuPlayStays.Text)" }
        & $check (($stays -join '|') -ceq 'True The mode stays.|False ') "page Play: under the looks stands what stays as the player chose it ($($stays -join '|'))"
        $undo = @{ Ask = '' }
        $s.Facts = New-NuPlaySample @{ CanUndo = $true }; Update-NuPlay
        $undoShown = & $seen 'NuPlayUndoBtn'
        & { function Invoke-Ask([string]$Id) { $undo.Ask = $Id }; & $click $nu.NuPlayUndoBtn }
        $s.Facts = New-NuPlaySample @{ CanUndo = $false }; Update-NuPlay
        $undoGone = -not (& $seen 'NuPlayUndoBtn')
        $tipsOk = (-not (& $seen 'NuPlayReplaySaid')) -and ([Windows.Automation.AutomationProperties]::GetHelpText($nu.NuPlayReplayBtn) -ceq (Get-NuText 'play.new.replay.said'))
        & $check ($undoShown -and $undo.Ask -ceq 'undo' -and $undoGone -and $tipsOk) "page Play: Undo takes back the last look choice, and tile explanations live in the shared help card ($undoShown/$($undo.Ask)/$undoGone/$tipsOk)"

        # The tiles say their key and explain themselves in one press.
        & $click $nu.NuPlayPhotoBtn
        $asked = [bool]$script:NuState.Ask -and $nu.NuFrameAskTitle.Text -ceq (Get-NuText 'play.new.photo')
        Hide-NuAsk
        & $check $asked 'page Play: a tile explains itself in one press'

        # Step 2 (XIAOHU_LAUNCHER_ADVANCED=1): Advanced Play shows 2-column quick controls and writes through Invoke-F1SettingChange.
        $wasAdvP = [bool]$script:NuState.ForceAdvanced; $wasModeP = [string]$script:NuMode
        try {
            $script:NuState.ForceAdvanced = $true; $script:NuMode = 'advanced'; $script:NuState.ModeStamp = ''; Sync-NuModeUi
            $advCh = { param($id, $lbl) [pscustomobject]@{ Id = $id; Label = $lbl } }
            $advIt = { param($id, $cur, $def, $chs) [pscustomobject]@{ Id = $id; CurrentId = $cur; DefaultId = $def; About = "About $id"; Choices = $chs } }
            $mItems = @(
                (& $advIt 'fps60' 'off' 'off' @((& $advCh 'off' 'Off'), (& $advCh 'on' 'On'))),
                (& $advIt 'upscaler_mode' 'quality' 'balanced' @((& $advCh 'balanced' 'Balanced'), (& $advCh 'quality' 'Quality'))),
                (& $advIt 'ray_tracing' 'off' 'off' @((& $advCh 'off' 'Off'), (& $advCh 'on' 'On'))),
                (& $advIt 'frame_generation' '2x' 'off' @((& $advCh 'off' 'Off'), (& $advCh '2x' '2x'))),
                (& $advIt 'frame_rate' '60' '60' @((& $advCh '60' '60 fps'), (& $advCh '120' '120 fps')))
            )
            $mBy = @{}; foreach ($mi in $mItems) { $mBy[$mi.Id] = $mi }
            $advM = [pscustomobject]@{ AllItems = $mItems; ItemsById = $mBy }
            $s.Facts = New-NuPlaySample @{ Model = $advM }; $s.Stamp = ''; Update-NuPlay
            $advSeen = (& $seen 'NuPlayAdvGrid') -and (-not (& $seen 'NuPlaySimplePanel'))
            $advTold = @{ Changes = @() }
            & { function Invoke-F1SettingChange($Item, [string]$ChoiceId) { $advTold.Changes += "$($Item.Id)=$ChoiceId" }; $nu.NuPlayAdvSixty.IsChecked = $true; & $click $nu.NuPlayAdvSixty }
            Set-NuMode 'simple' -NoSave; $s.Stamp = ''; Update-NuPlay
            $simCustom = (& $seen 'NuPlaySimplePanel') -and (& $seen 'NuPlayCustomBtn')
            & $check ($advSeen -and ($advTold.Changes -join ' ') -ceq 'fps60=on' -and $simCustom) "page Play (Step 2): Advanced Play shows 2-column quick controls, writes settings, and Simple shows custom Advanced badge ($advSeen / $($advTold.Changes -join ' ') / $simCustom)"
        } finally {
            $script:NuState.ForceAdvanced = $wasAdvP; $script:NuMode = $wasModeP; $script:NuState.ModeStamp = ''; Sync-NuModeUi
        }

        # After a crash: Esc closes the question and starts nothing.
        $crash = @{ Game = 0 }
        & {
            function Start-Game { $crash.Game++ }
            function Invoke-NuBeforeFromPlay { $crash.Game++ }
            Show-NuPage 'Play'; Show-NuPlayCrash @{ Log = 'test-crash.log' }; $crash.Up = [bool]$script:NuState.Ask; Invoke-NuBack; $crash.Down = -not $script:NuState.Ask
        }
        & $check ($crash.Up -and $crash.Down -and $crash.Game -eq 0) "page Play: after a crash Esc closes the question and starts no game ($($crash.Up) $($crash.Down) $($crash.Game))"
    } finally {
        foreach ($k in @($was.Keys)) { $s[$k] = $was[$k] }
        $s.Stamp = ''; $s.Dirty = $true
        $script:Readings = $wasReadings
        try { Hide-NuAsk } catch { }
        Show-NuPage 'Play'
    }
}
