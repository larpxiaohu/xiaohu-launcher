# The new face of the Xiaohu launcher: the page Help. Loaded by scripts\ui\frame.ps1. ASCII only.
# Rules: scripts\tests\ui\CONTRACT.md. What it must look like: spec.md, 11 (picture 12).
#
# Six tiles, each with one button that does the thing at once, and a view behind each for the rest. Everything a
# button does is today's launcher: Start-Report, Start-Readings, Start-UpdateCheck, Open-Guide, Open-Kbm, Open-Logs,
# today's buttons of the pages Saves and This PC, and the save backup of launcher-mods.ps1. What it uses of today's
# launcher, and what has no place here yet: notes-help.md.

$script:NuHelpState = @{
    View = ''; Stamp = ''; Dirty = $true; ReportAsked = $false
    Saves = $null; Backup = $null; BackupBusy = $false; Trophies = $false
    Views = @('Wrong', 'Keys', 'Saves', 'New', 'About', 'Pc', 'Trophies', 'Support')
    Facts = $null
}

Add-NuEnglish @{
    'help.title'        = 'Help'
    'help.pick'         = 'Pick what fits. No forms to fill in.'
    'help.back'         = 'Back to Help'
    'help.wrong'        = 'Something is wrong'
    'help.wrong.text'   = 'Makes a report of your PC, your settings and what the game last wrote down. It is saved in the launcher''s folder and copied. Nothing is sent: you pass it on yourself, where you ask for help.'
    'help.wrong.go'     = 'Make the report'
    'help.wrong.making' = 'Making the report. A few seconds...'
    'help.wrong.done'   = 'Done. The report is in the launcher''s folder and copied. Nothing was sent: paste it where you ask for help.'
    'help.wrong.failed' = 'The report could not be made.'
    'help.wrong.none'   = 'No report yet.'
    'help.wrong.name'   = 'The report'
    'help.wrong.copy'   = 'Copy it again'
    'help.wrong.again'  = 'Make it again'
    'help.fix'          = 'Try these first'
    'help.fix.text'     = 'None of them touches your saves, mods or settings.'
    'help.fix.look'     = 'Look at this PC again'
    'help.fix.ready'    = 'Get what is missing'
    'help.fix.prepare'  = 'Prepare the game for this graphics card again'
    'help.fix.check'    = 'Run the full check (opens a text window)'
    'help.fix.logs'     = 'Open what the game wrote down'
    'help.fix.pc'       = 'Show this PC'
    'help.keys'         = 'Keys in the game'
    'help.keys.f1'      = 'settings and Tune my PC'
    'help.keys.home'    = 'record a replay'
    'help.keys.f11'     = 'Replay Editor'
    'help.keys.end'     = 'Photo Mode'
    'help.keys.go'      = 'All keys'
    'help.keys.more'    = 'Every key and every controller button can be changed in the game: F1, then Controls.'
    'help.keys.guide'   = 'Keyboard and mouse guide'
    'help.saves'        = 'Back up my saves'
    'help.saves.text'   = 'Makes a copy now and shows where it is.'
    'help.saves.last'   = 'Last copy: {0}.'
    'help.saves.never'  = 'No copy yet.'
    'help.saves.go'     = 'Back up now'
    'help.saves.manage' = 'Open / Import'
    'help.saves.busy'   = 'Copying your saves...'
    'help.saves.done'   = 'Done. Your saves are copied.'
    'help.saves.none'   = 'There are no saves yet, so there is nothing to copy.'
    'help.saves.failed' = 'The copy was not made: {0}'
    'help.saves.playing' = 'Close the game first: a copy made while it writes could be broken.'
    'help.saves.cannot' = 'A copy cannot be made here. The game makes one by itself at every start.'
    'help.saves.facts'  = 'Saves found: {0}. Copies the game made at its starts: {1}.'
    'help.saves.show'   = 'Show this copy'
    'help.saves.open'   = 'Open my saves'
    'help.saves.copies' = 'Open the copies made at each start'
    'help.saves.folder' = 'Bring in a save from a folder'
    'help.saves.zip'    = 'Bring in a save from a zip file'
    'help.saves.old'    = 'Take over the saves of the old version again'
    'help.steps'        = 'First steps'
    'help.steps.text'   = 'A short guide: how to start, what Play asks, where mods and settings are.'
    'help.steps.go'     = 'Open the guide'
    'help.new'          = 'What is new'
    'help.new.in'       = 'What is new in {0}'
    'help.new.text'     = 'Replay Editor, Photo Mode, Tune my PC and the smaller changes.'
    'help.new.go'       = 'Show me'
    'help.new.replay'   = 'Replay Editor'
    'help.new.replay.text' = 'Keep your best moments and cut them into a video.'
    'help.new.photo'    = 'Photo Mode'
    'help.new.photo.text' = 'Stop the game, move the camera freely, take the picture.'
    'help.new.tune'     = 'Tune my PC'
    'help.new.tune.text' = 'Finds the settings that suit this PC by itself. You just play.'
    'help.new.all'      = 'All changes'
    'help.about'        = 'About'
    'help.about.more'   = 'Shortcuts & folder'
    'help.about.version' = 'Version {0}.'
    'help.about.unknown' = 'The version of this copy is not known.'
    'help.about.go'     = 'Look for an update'
    'help.about.desktop' = 'Put a shortcut on the desktop'
    'help.about.start'  = 'Put a shortcut into the Start menu'
    'help.about.folder' = 'Open the launcher''s folder'
    'help.videos'       = 'My videos'
    'help.photos'       = 'My photos'
    'help.videos.none'  = 'No video has been saved yet. The Replay Editor saves them (F11 in the game).'
    'help.photos.none'  = 'No photo has been taken yet. Photo Mode takes them (End in the game).'
    'help.pc'           = 'This PC'
    'help.pc.wait'      = 'Looking at this PC...'
    'help.pc.gpu'       = 'Graphics card'
    'help.pc.nvheap'    = 'Room for prepared graphics (NVIDIA)'
    'help.pc.ram'       = 'Memory'
    'help.pc.hags'      = 'Graphics scheduling by Windows'
    'help.pc.rebar'     = 'Resizable BAR'
    'help.pc.cpu'       = 'Processor'
    'help.pc.game'      = 'Game folder'
    'help.pc.dlss'      = 'Files for a sharper picture (DLSS, FSR)'
    'help.pc.dlss5'     = 'DLSS 5 (your own file)'
    'help.pc.amdnr'     = 'AMD noise remover (your own copy)'
    'help.pc.d3d12'     = 'Graphics parts of Windows'
    'help.pc.built'     = 'This version'
    'help.trophies'     = 'Trophies'
    'help.trophies.none' = 'The trophies are shown once the game has been set up.'
    'help.readonly'     = 'The settings cannot be written here, so nothing can be changed.'
    'help.hint.a'       = 'Open'
}

function Get-NuHelpXaml {
    return @'
<Grid x:Name="NuHelpRoot">
  <ScrollViewer x:Name="NuHelpScroll" Margin="-12,-12,-16,-12" VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled" Focusable="False">
    <StackPanel Style="{StaticResource NuPageBody}">
      <StackPanel x:Name="NuHelpHome">
        <TextBlock x:Name="NuHelpTitle" Style="{StaticResource NuH1}" Text="@@help.title@@"/>
        <TextBlock x:Name="NuHelpPick" Style="{StaticResource NuMuted}" Margin="0,2,0,16" Text="@@help.pick@@" Visibility="Collapsed"/>
        <Grid x:Name="NuHelpTiles" Margin="0,12,-16,0">
          <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="*"/><ColumnDefinition Width="*"/></Grid.ColumnDefinitions>
          <Grid.RowDefinitions><RowDefinition Height="Auto"/><RowDefinition Height="Auto"/><RowDefinition Height="Auto"/></Grid.RowDefinitions>
          <Border x:Name="NuHelpWrongCard" Grid.Row="0" Grid.Column="0" Style="{StaticResource NuCard}" Margin="0,0,16,16">
            <DockPanel>
              <Button x:Name="NuHelpFocus" DockPanel.Dock="Bottom" Style="{StaticResource NuBtnAccent}" HorizontalAlignment="Left" Margin="0,12,0,0" Content="@@help.wrong.go@@"/>
              <StackPanel>
                <TextBlock Style="{StaticResource NuH2}" Text="@@help.wrong@@"/>
                <TextBlock x:Name="NuHelpWrongText" Style="{StaticResource NuMuted}" Margin="0,6,0,0" Text="@@help.wrong.text@@" Visibility="Collapsed"/>
              </StackPanel>
            </DockPanel>
          </Border>
          <Border Grid.Row="0" Grid.Column="1" Style="{StaticResource NuCard}" Margin="0,0,16,16">
            <DockPanel>
              <Button x:Name="NuHelpKeysBtn" DockPanel.Dock="Bottom" Style="{StaticResource NuBtn}" HorizontalAlignment="Left" Margin="0,12,0,0" Content="@@help.keys.go@@"/>
              <StackPanel>
                <TextBlock Style="{StaticResource NuH2}" Text="@@help.keys@@"/>
                <WrapPanel x:Name="NuHelpKeysLine" Margin="0,6,0,0">
                  <DockPanel Margin="0,0,16,6"><ContentControl Style="{StaticResource NuKey}" Content="F1" Margin="0,0,8,0"/><TextBlock Style="{StaticResource NuMuted}" VerticalAlignment="Center" Text="@@help.keys.f1@@"/></DockPanel>
                  <DockPanel Margin="0,0,16,6"><ContentControl Style="{StaticResource NuKey}" Content="Home" Margin="0,0,8,0"/><TextBlock Style="{StaticResource NuMuted}" VerticalAlignment="Center" Text="@@help.keys.home@@"/></DockPanel>
                  <DockPanel Margin="0,0,16,6"><ContentControl Style="{StaticResource NuKey}" Content="F11" Margin="0,0,8,0"/><TextBlock Style="{StaticResource NuMuted}" VerticalAlignment="Center" Text="@@help.keys.f11@@"/></DockPanel>
                  <DockPanel Margin="0,0,16,6"><ContentControl Style="{StaticResource NuKey}" Content="End" Margin="0,0,8,0"/><TextBlock Style="{StaticResource NuMuted}" VerticalAlignment="Center" Text="@@help.keys.end@@"/></DockPanel>
                </WrapPanel>
              </StackPanel>
            </DockPanel>
          </Border>
          <Border x:Name="NuHelpSavesCard" Grid.Row="0" Grid.Column="2" Style="{StaticResource NuCard}" Margin="0,0,16,16">
            <DockPanel>
              <WrapPanel DockPanel.Dock="Bottom" Margin="0,12,0,-6">
                <Button x:Name="NuHelpSavesBtn" Style="{StaticResource NuBtn}" Margin="0,0,8,6" Content="@@help.saves.go@@"/>
                <Button x:Name="NuHelpSavesManageBtn" Style="{StaticResource NuBtnGhost}" Margin="0,0,0,6" Content="@@help.saves.manage@@"/>
              </WrapPanel>
              <StackPanel>
                <TextBlock Style="{StaticResource NuH2}" Text="@@help.saves@@"/>
                <TextBlock x:Name="NuHelpSavesText" Style="{StaticResource NuMuted}" Margin="0,6,0,0"/>
              </StackPanel>
            </DockPanel>
          </Border>
          <Border x:Name="NuHelpStepsCard" Grid.Row="1" Grid.Column="0" Style="{StaticResource NuCard}" Margin="0,0,16,16">
            <DockPanel>
              <Button x:Name="NuHelpStepsBtn" DockPanel.Dock="Bottom" Style="{StaticResource NuBtn}" HorizontalAlignment="Left" Margin="0,12,0,0" Content="@@help.steps.go@@"/>
              <StackPanel>
                <TextBlock Style="{StaticResource NuH2}" Text="@@help.steps@@"/>
                <TextBlock x:Name="NuHelpStepsText" Style="{StaticResource NuMuted}" Margin="0,6,0,0" Text="@@help.steps.text@@" Visibility="Collapsed"/>
              </StackPanel>
            </DockPanel>
          </Border>
          <Border x:Name="NuHelpNewCard" Grid.Row="1" Grid.Column="1" Style="{StaticResource NuCard}" Margin="0,0,16,16">
            <DockPanel>
              <Button x:Name="NuHelpNewBtn" DockPanel.Dock="Bottom" Style="{StaticResource NuBtn}" HorizontalAlignment="Left" Margin="0,12,0,0" Content="@@help.new.go@@"/>
              <StackPanel>
                <TextBlock x:Name="NuHelpNewTitle" Style="{StaticResource NuH2}" Text="@@help.new@@"/>
                <TextBlock x:Name="NuHelpNewText" Style="{StaticResource NuMuted}" Margin="0,6,0,0" Text="@@help.new.text@@" Visibility="Collapsed"/>
              </StackPanel>
            </DockPanel>
          </Border>
          <Border Grid.Row="1" Grid.Column="2" Style="{StaticResource NuCard}" Margin="0,0,16,16">
            <DockPanel>
              <Button x:Name="NuHelpAboutBtn" DockPanel.Dock="Bottom" Style="{StaticResource NuBtn}" HorizontalAlignment="Left" Margin="0,12,0,0" Content="@@help.about.go@@"/>
              <StackPanel>
                <TextBlock Style="{StaticResource NuH2}" Text="@@help.about@@"/>
                <TextBlock x:Name="NuHelpAboutText" Style="{StaticResource NuMuted}" Margin="0,6,0,0"/>
              </StackPanel>
            </DockPanel>
          </Border>
        </Grid>
        <WrapPanel Margin="-17,-4,0,0">
          <Button x:Name="NuHelpVideosBtn" Style="{StaticResource NuBtnGhost}" Margin="0,0,8,8" Content="@@help.videos@@"/>
          <Button x:Name="NuHelpPhotosBtn" Style="{StaticResource NuBtnGhost}" Margin="0,0,8,8" Content="@@help.photos@@"/>
          <Button x:Name="NuHelpPcBtn" Style="{StaticResource NuBtnGhost}" Margin="0,0,8,8" Content="@@help.pc@@"/>
          <Button x:Name="NuHelpTrophiesBtn" Style="{StaticResource NuBtnGhost}" Margin="0,0,8,8" Content="@@help.trophies@@"/>
          <Button x:Name="NuHelpMoreBtn" Style="{StaticResource NuBtnGhost}" Margin="0,0,8,8" Content="@@help.about.more@@"/>
          <Button x:Name="NuHelpSupportBtn" Style="{StaticResource NuBtnGhost}" Margin="0,0,8,8" Visibility="Collapsed"/>
        </WrapPanel>
      </StackPanel>

      <StackPanel x:Name="NuHelpView" Visibility="Collapsed">
        <Button x:Name="NuHelpBack" Style="{StaticResource NuBtnGhost}" HorizontalAlignment="Left" Margin="-7,0,0,0" Content="@@help.back@@"/>
        <TextBlock x:Name="NuHelpViewTitle" Style="{StaticResource NuH1}" Margin="0,0,0,12"/>

        <StackPanel x:Name="NuHelpViewWrong" Visibility="Collapsed">
          <Border Style="{StaticResource NuCard}" Margin="0,0,0,14">
            <StackPanel>
              <TextBlock x:Name="NuHelpWrongSaid" Style="{StaticResource NuBody}"/>
              <TextBox x:Name="NuHelpWrongReport" IsReadOnly="True" TextWrapping="NoWrap" AcceptsReturn="True" MaxHeight="220" Margin="0,10,0,0" FontFamily="Consolas" FontSize="12.5" VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Auto" Visibility="Collapsed" AutomationProperties.Name="@@help.wrong.name@@"/>
              <WrapPanel Margin="0,12,0,-8">
                <Button x:Name="NuHelpWrongCopy" Style="{StaticResource NuBtnAccent}" Margin="0,0,10,8" Content="@@help.wrong.copy@@"/>
                <Button x:Name="NuHelpWrongAgain" Style="{StaticResource NuBtn}" Margin="0,0,10,8" Content="@@help.wrong.again@@"/>
              </WrapPanel>
            </StackPanel>
          </Border>
          <TextBlock x:Name="NuHelpFixHead" Style="{StaticResource NuH2}" Margin="0,0,0,10" Text="@@help.fix@@"/>
          <TextBlock x:Name="NuHelpFixText" Style="{StaticResource NuMuted}" Margin="0,2,0,10" Text="@@help.fix.text@@" Visibility="Collapsed"/>
          <WrapPanel>
            <Button x:Name="NuHelpFixLook" Style="{StaticResource NuBtn}" Margin="0,0,10,10" Content="@@help.fix.look@@"/>
            <Button x:Name="NuHelpFixReady" Style="{StaticResource NuBtnAccent}" Margin="0,0,10,10" Visibility="Collapsed" Content="@@help.fix.ready@@"/>
            <Button x:Name="NuHelpFixPrepare" Style="{StaticResource NuBtn}" Margin="0,0,10,10" Content="@@help.fix.prepare@@"/>
            <Button x:Name="NuHelpFixLogs" Style="{StaticResource NuBtn}" Margin="0,0,10,10" Content="@@help.fix.logs@@"/>
            <Button x:Name="NuHelpFixCheck" Style="{StaticResource NuBtn}" Margin="0,0,10,10" Content="@@help.fix.check@@"/>
            <Button x:Name="NuHelpFixPc" Style="{StaticResource NuBtnGhost}" Margin="0,0,10,10" Content="@@help.fix.pc@@"/>
          </WrapPanel>
        </StackPanel>

        <StackPanel x:Name="NuHelpViewKeys" Visibility="Collapsed">
          <Border Style="{StaticResource NuCard}" Margin="0,0,0,14">
            <StackPanel>
              <StackPanel Orientation="Horizontal" Margin="0,0,0,8"><ContentControl Style="{StaticResource NuKey}" Content="F1" MinWidth="58"/><TextBlock Style="{StaticResource NuBody}" Margin="12,0,0,0" VerticalAlignment="Center" Text="@@help.keys.f1@@"/></StackPanel>
              <StackPanel Orientation="Horizontal" Margin="0,0,0,8"><ContentControl Style="{StaticResource NuKey}" Content="Home" MinWidth="58"/><TextBlock Style="{StaticResource NuBody}" Margin="12,0,0,0" VerticalAlignment="Center" Text="@@help.keys.home@@"/></StackPanel>
              <StackPanel Orientation="Horizontal" Margin="0,0,0,8"><ContentControl Style="{StaticResource NuKey}" Content="F11" MinWidth="58"/><TextBlock Style="{StaticResource NuBody}" Margin="12,0,0,0" VerticalAlignment="Center" Text="@@help.keys.f11@@"/></StackPanel>
              <StackPanel Orientation="Horizontal"><ContentControl Style="{StaticResource NuKey}" Content="End" MinWidth="58"/><TextBlock Style="{StaticResource NuBody}" Margin="12,0,0,0" VerticalAlignment="Center" Text="@@help.keys.end@@"/></StackPanel>
            </StackPanel>
          </Border>
          <TextBlock Style="{StaticResource NuMuted}" Margin="0,0,0,10" Text="@@help.keys.more@@"/>
          <Button x:Name="NuHelpKeysGuide" Style="{StaticResource NuBtn}" HorizontalAlignment="Left" Content="@@help.keys.guide@@"/>
        </StackPanel>

        <StackPanel x:Name="NuHelpViewSaves" Visibility="Collapsed">
          <Border Style="{StaticResource NuCard}" Margin="0,0,0,14">
            <StackPanel>
              <TextBlock x:Name="NuHelpSavesSaid" Style="{StaticResource NuBody}"/>
              <TextBlock x:Name="NuHelpSavesFacts" Style="{StaticResource NuMuted}" Margin="0,6,0,0"/>
              <WrapPanel Margin="0,12,0,-8">
                <Button x:Name="NuHelpSavesAgain" Style="{StaticResource NuBtnAccent}" Margin="0,0,10,8" Content="@@help.saves.go@@"/>
                <Button x:Name="NuHelpSavesShow" Style="{StaticResource NuBtn}" Margin="0,0,10,8" Visibility="Collapsed" Content="@@help.saves.show@@"/>
              </WrapPanel>
            </StackPanel>
          </Border>
          <WrapPanel>
            <Button x:Name="NuHelpSavesOpen" Style="{StaticResource NuBtn}" Margin="0,0,10,10" Content="@@help.saves.open@@"/>
            <Button x:Name="NuHelpSavesCopies" Style="{StaticResource NuBtn}" Margin="0,0,10,10" Content="@@help.saves.copies@@"/>
            <Button x:Name="NuHelpSavesFolder" Style="{StaticResource NuBtn}" Margin="0,0,10,10" Content="@@help.saves.folder@@"/>
            <Button x:Name="NuHelpSavesZip" Style="{StaticResource NuBtn}" Margin="0,0,10,10" Content="@@help.saves.zip@@"/>
            <Button x:Name="NuHelpSavesOld" Style="{StaticResource NuBtn}" Margin="0,0,10,10" Visibility="Collapsed" Content="@@help.saves.old@@"/>
          </WrapPanel>
          <TextBlock x:Name="NuHelpSavesOut" Style="{StaticResource NuMuted}" FontSize="13.5" Visibility="Collapsed"/>
        </StackPanel>

        <StackPanel x:Name="NuHelpViewNew" Visibility="Collapsed">
          <Border Style="{StaticResource NuCard}" Margin="0,0,0,10">
            <StackPanel>
              <TextBlock Style="{StaticResource NuH2}" Text="@@help.new.replay@@"/>
              <TextBlock Style="{StaticResource NuMuted}" Margin="0,2,0,8" Text="@@help.new.replay.text@@"/>
              <WrapPanel>
                <ContentControl Style="{StaticResource NuKey}" Content="Home" Margin="0,0,6,0"/><TextBlock Style="{StaticResource NuMuted}" VerticalAlignment="Center" Margin="0,0,14,0" Text="@@help.keys.home@@"/>
                <ContentControl Style="{StaticResource NuKey}" Content="F11" Margin="0,0,6,0"/><TextBlock Style="{StaticResource NuMuted}" VerticalAlignment="Center" Text="@@help.keys.f11@@"/>
              </WrapPanel>
            </StackPanel>
          </Border>
          <Border Style="{StaticResource NuCard}" Margin="0,0,0,10">
            <StackPanel>
              <TextBlock Style="{StaticResource NuH2}" Text="@@help.new.photo@@"/>
              <TextBlock Style="{StaticResource NuMuted}" Margin="0,2,0,8" Text="@@help.new.photo.text@@"/>
              <WrapPanel><ContentControl Style="{StaticResource NuKey}" Content="End" Margin="0,0,6,0"/><TextBlock Style="{StaticResource NuMuted}" VerticalAlignment="Center" Text="@@help.keys.end@@"/></WrapPanel>
            </StackPanel>
          </Border>
          <Border Style="{StaticResource NuCard}" Margin="0,0,0,14">
            <StackPanel>
              <TextBlock Style="{StaticResource NuH2}" Text="@@help.new.tune@@"/>
              <TextBlock Style="{StaticResource NuMuted}" Margin="0,2,0,8" Text="@@help.new.tune.text@@"/>
              <WrapPanel><ContentControl Style="{StaticResource NuKey}" Content="F1" Margin="0,0,6,0"/><TextBlock Style="{StaticResource NuMuted}" VerticalAlignment="Center" Text="@@help.keys.f1@@"/></WrapPanel>
            </StackPanel>
          </Border>
          <Button x:Name="NuHelpNewAll" Style="{StaticResource NuBtn}" HorizontalAlignment="Left" Content="@@help.new.all@@"/>
        </StackPanel>

        <StackPanel x:Name="NuHelpViewAbout" Visibility="Collapsed">
          <TextBlock x:Name="NuHelpAboutVersion" Style="{StaticResource NuBody}" Margin="0,0,0,12"/>
          <WrapPanel>
            <Button x:Name="NuHelpAboutUpdate" Style="{StaticResource NuBtnAccent}" Margin="0,0,10,10" Content="@@help.about.go@@"/>
            <Button x:Name="NuHelpAboutDesktop" Style="{StaticResource NuBtn}" Margin="0,0,10,10" Content="@@help.about.desktop@@"/>
            <Button x:Name="NuHelpAboutStart" Style="{StaticResource NuBtn}" Margin="0,0,10,10" Content="@@help.about.start@@"/>
            <Button x:Name="NuHelpAboutFolder" Style="{StaticResource NuBtn}" Margin="0,0,10,10" Content="@@help.about.folder@@"/>
            <Button x:Name="NuHelpAboutPc" Style="{StaticResource NuBtnGhost}" Margin="0,0,10,10" Content="@@help.pc@@"/>
            <Button x:Name="NuHelpAboutTrophies" Style="{StaticResource NuBtnGhost}" Margin="0,0,10,10" Content="@@help.trophies@@"/>
          </WrapPanel>
        </StackPanel>

        <StackPanel x:Name="NuHelpViewSupport" Visibility="Collapsed" MaxWidth="760" HorizontalAlignment="Left">
          <TextBlock x:Name="NuHelpSupportFree" Style="{StaticResource NuMuted}" Margin="0,0,0,16"/>
          <Border Style="{StaticResource NuCard}" Padding="24,20">
            <StackPanel>
              <TextBlock x:Name="NuHelpSupportText" Style="{StaticResource NuBody}"/>
              <TextBlock x:Name="NuHelpSupportNever" Style="{StaticResource NuMuted}" Margin="0,10,0,0"/>
              <Button x:Name="NuHelpSupportGo" Style="{StaticResource NuBtnAccent}" HorizontalAlignment="Left" Margin="0,20,0,0" Padding="24,11"/>
              <TextBlock x:Name="NuHelpSupportWhere" Style="{StaticResource NuMuted}" FontSize="13" Margin="0,10,0,0"/>
              <TextBlock x:Name="NuHelpSupportOpens" Style="{StaticResource NuMuted}" FontSize="13" Margin="0,3,0,0"/>
            </StackPanel>
          </Border>
          <TextBlock x:Name="NuHelpSupportElse" Style="{StaticResource NuMuted}" Margin="0,20,0,0"/>
        </StackPanel>

        <StackPanel x:Name="NuHelpViewPc" Visibility="Collapsed">
          <Border Style="{StaticResource NuCard}" Padding="0" Margin="0,0,0,14">
            <StackPanel x:Name="NuHelpPcRows"/>
          </Border>
          <Button x:Name="NuHelpPcLook" Style="{StaticResource NuBtn}" HorizontalAlignment="Left" Content="@@help.fix.look@@"/>
        </StackPanel>

        <StackPanel x:Name="NuHelpViewTrophies" Visibility="Collapsed">
          <TextBlock x:Name="NuHelpTrophiesNone" Style="{StaticResource NuMuted}" Text="@@help.trophies.none@@"/>
          <Border x:Name="NuHelpTrophiesHost"/>
        </StackPanel>
      </StackPanel>
    </StackPanel>
  </ScrollViewer>
</Grid>
'@
}

# ---- What there is to show ------------------------------------------------------------------------------------------

# How many saves there are and when the last copy was made: read when the page opens and after a copy, not at
# every tick. Count -1: not known.
function Read-NuHelpSaves {
    $o = @{ Count = -1; Copies = 0; Last = $null }
    try {
        if (-not (Get-Command Get-ActiveSavePaths -ErrorAction SilentlyContinue)) { return $o }
        $paths = Get-ActiveSavePaths
        if (-not $paths -or $paths.Trouble) { return $o }
        if ($script:NativeScriptReady -and (Get-Command Get-EngineSaveSummary -ErrorAction SilentlyContinue)) {
            $sum = Get-EngineSaveSummary $paths
            $o.Count = [int]$sum.Containers
            $o.Copies = [int]$sum.Backups
        }
        # The copies the game makes at its starts, and the ones made here (launcher-mods.ps1 keeps those beside them).
        $dirs = @([string]$paths.BackupsDir)
        if (Get-Command Get-NativeModsNow -ErrorAction SilentlyContinue) {
            try { $place = (Get-NativeModsNow).Place; if ($place -and -not $place.Trouble -and $place.Home) { $dirs += (Join-Path ([string]$place.Home) 'save-backups-native') } } catch { }
        }
        foreach ($dir in $dirs) {
            if (-not $dir -or -not [IO.Directory]::Exists($dir)) { continue }
            foreach ($entry in [IO.Directory]::GetFileSystemEntries($dir)) {
                $at = [IO.Directory]::GetLastWriteTime($entry)
                if ($null -eq $o.Last -or $at -gt $o.Last) { $o.Last = $at }
            }
        }
    } catch { }
    return $o
}

# The facts of the page: from today's launcher, or made up by a test or a picture ($script:NuHelpState.Facts).
function Get-NuHelpFacts {
    $H = $script:NuHelpState
    if ($H.Facts) { return $H.Facts }
    $o = @{
        Version = [string]$script:XiaohuVersion; ReadOnly = [bool]$script:ReadOnlyMode
        Report = 'none'; ReportSaid = ''; ReportText = ''; CanCopy = $false
        Pc = @(); Ready = $false; OldSaves = $false; SavesOut = ''
        CanBackup = [bool]((Get-Command Invoke-BrowseModsSaveBackup -ErrorAction SilentlyContinue) -and (Get-Command Get-NativeModsNow -ErrorAction SilentlyContinue) -and -not $script:ReadOnlyMode)
        Saves = $H.Saves; Backup = $H.Backup; BackupBusy = [bool]$H.BackupBusy; Trophies = [bool](Get-Command Update-TrophiesUi -ErrorAction SilentlyContinue)
    }
    # The report is today's: its text, and whether it is being made.
    if ($H.ReportAsked) {
        $o.ReportText = Get-OldText 'RepText'
        $o.CanCopy = Test-OldEnabled 'RepCopy'
        if ($script:ReportDone) { $o.Report = 'done' }
        elseif (-not (Test-OldEnabled 'RepMake')) { $o.Report = 'making' }
        else { $o.Report = 'failed'; $o.ReportSaid = Get-OldText 'RepStatus' }
    }
    if ($H.View -in 'Wrong', 'Pc') {
        $o.Ready = Test-OldShown 'ReadyCard'
        $rows = Get-Variable -Name SysRows -ValueOnly -ErrorAction SilentlyContinue
        foreach ($r in @($rows)) {
            if (-not $r -or -not $r.Id) { continue }
            $el = $ui["Val$($r.Id)"]
            $o.Pc += @{ Id = ([string]$r.Id).ToLowerInvariant(); Label = [string]$r.Label; Value = $(if ($el) { [string]$el.Text } else { '' }) }
        }
    }
    if ($H.View -eq 'Saves') {
        $o.OldSaves = Test-OldShown 'SavesToNativeBtn'
        $o.SavesOut = Get-OldText 'SavesStatus'
    }
    return $o
}

# ---- What a button does ---------------------------------------------------------------------------------------------

function Show-NuHelpView([string]$View) {
    $H = $script:NuHelpState
    $H.View = $View
    $H.Dirty = $true
    $H.Stamp = ''
    if ($View -eq 'Saves') {
        # (Today's page Saves is brought up to date, so that what it would show can be asked.)
        if (Get-Command Update-SavesUi -ErrorAction SilentlyContinue) { try { Update-SavesUi } catch { } }
        $H.Saves = Read-NuHelpSaves
    }
    Update-NuHelp
    try {
        if ($View) { [void]$nu.NuHelpBack.Focus() } else { [void]$nu.NuHelpFocus.Focus() }
        $nu.NuHelpScroll.ScrollToTop()
    } catch { }
}

# Esc and B: from a view back to the six tiles.
function Invoke-NuHelpBack {
    if (-not $script:NuHelpState.View) { return $false }
    Show-NuHelpView ''
    return $true
}

# The report, in one click: today's Start-Report makes it, saves it beside the launcher and puts it on the
# clipboard. Where nothing can be written it is made without the file. Other pages may call this (after a crash).
function Invoke-NuHelpReport {
    $H = $script:NuHelpState
    if (-not (Get-Command Start-Report -ErrorAction SilentlyContinue)) { return }
    if ($H.ReportAsked -and -not $script:ReportDone -and -not (Test-OldEnabled 'RepMake')) { Show-NuHelpView 'Wrong'; return }
    $H.ReportAsked = $true
    if ($script:ReadOnlyMode) { Start-Report -NoSave } else { Start-Report }
    Show-NuHelpView 'Wrong'
}

# A copy of the saves now, by the function that copies them before the first mod is installed (launcher-mods.ps1).
# Off the window's thread; nothing while a game runs, and nothing where nothing can be written.
function Start-NuHelpBackup {
    $H = $script:NuHelpState
    if ($H.BackupBusy -or $script:ReadOnlyMode) { Show-NuHelpView 'Saves'; return }
    if (-not (Get-Command Invoke-BrowseModsSaveBackup -ErrorAction SilentlyContinue) -or -not (Get-Command Get-NativeModsNow -ErrorAction SilentlyContinue)) {
        $H.Backup = @{ Why = 'cannot' }
        Show-NuHelpView 'Saves'
        return
    }
    $place = $null
    try { $place = (Get-NativeModsNow).Place } catch { }
    if (-not $place -or $place.Trouble -or -not $place.Data) { $H.Backup = @{ Why = 'cannot' }; Show-NuHelpView 'Saves'; return }
    $plays = $true
    try { $plays = [bool](Test-ModsGameRunning $place) } catch { }
    if ($plays) { $H.Backup = @{ Why = 'playing' }; Show-NuHelpView 'Saves'; return }
    $H.BackupBusy = $true
    $H.Backup = $null
    Start-Background {
        param([string]$ScriptsDir, $Place)
        Invoke-BrowseModsSaveBackup $ScriptsDir $Place 'by-hand'
    } @($scripts, $place) {
        param($res, $err)
        $H = $script:NuHelpState
        $H.BackupBusy = $false
        if ($err -or -not $res) { $H.Backup = @{ Why = 'failed'; Error = "$err" } }
        elseif ($res.NoSaves) { $H.Backup = @{ Why = 'none' } }
        elseif ($res.Ok) { $H.Backup = @{ Why = 'done'; Folder = [string]$res.Folder } }
        else { $H.Backup = @{ Why = 'failed'; Error = [string]$res.Error } }
        $H.Saves = Read-NuHelpSaves
        $H.Dirty = $true
        Request-NuRefresh 'Help'
    } @('Invoke-BrowseModsSaveBackup')
    Show-NuHelpView 'Saves'
}

# The trophies are today's list, shown here as it is (its own words are in every language).
function Show-NuHelpTrophies {
    $H = $script:NuHelpState
    if (Get-Command Update-TrophiesUi -ErrorAction SilentlyContinue) {
        if ($script:NuState.Moved['TrophiesHost'] -ne 'NuHelpTrophiesHost') { $H.Trophies = [bool](Move-OldPart 'TrophiesHost' 'NuHelpTrophiesHost') }
        try { Update-TrophiesUi } catch { }
    }
    Show-NuHelpView 'Trophies'
}

# "My videos" and "My photos": where the Replay Editor saves a finished video (the player's Videos, in the editor's own
# folder there: its movies.cpp, exports_directory) and where the game's camera and Photo Mode save a picture (the player's
# Pictures: Native's screenshot.rs). Opened where it is there; where nothing was saved yet the status line says so.
# $Folder: tests only.
function Open-NuHelpMine([string]$Kind, [string]$Folder = '') {
    $dir = $Folder
    if (-not $dir) {
        $base = [Environment]::GetFolderPath($(if ($Kind -eq 'videos') { 'MyVideos' } else { 'MyPictures' }))
        if ($base) { $dir = Join-Path $base $(if ($Kind -eq 'videos') { 'GTA VI' } else { 'Grand Theft Auto VI' }) }
    }
    if (-not $dir -or -not [IO.Directory]::Exists($dir)) { Set-Status (Get-NuText "help.$Kind.none"); return }
    if (Get-Command Open-Path -ErrorAction SilentlyContinue) { [void](Open-Path $dir) }
}

# Support (today's page of 4.3.1): a quiet button at the foot of Help and a view behind it. The words are today's nine
# texts (launcher.ui.support*), which today's launcher has in every language, and the address is today's $SupportPageUrl:
# both are written once, there. The English here is theirs, for where no language file is read. Without the address
# (a launcher older than 4.3.1 behind this face) the button at the foot is not shown.
$NuHelpSupportEnglish = @{
    support       = 'Support'
    support_title = 'Support Xiaohu'
    support_free  = 'Xiaohu is free, and it stays free.'
    support_text  = 'I work on Xiaohu every day: new versions, fixes, and answers to your messages. If you like it and want to help, you can buy me a coffee.'
    support_never = 'It is never needed. Nothing is locked, and everybody gets every update.'
    support_btn   = 'Buy me a coffee'
    support_opens = 'Opens in your browser. Xiaohu does not see who gives or how much.'
    support_else  = 'You can also help without money: send a report when something breaks, and tell your friends. Thank you!'
}
function Get-NuHelpSupportText([string]$Name) {
    $english = [string]$NuHelpSupportEnglish[$Name]
    if (Get-Command Get-LauncherText -ErrorAction SilentlyContinue) { try { return [string](Get-LauncherText "launcher.ui.$Name" $english @() $script:NuLang) } catch { } }
    return $english
}
function Get-NuHelpSupportUrl { return "$SupportPageUrl".Trim() }
# Opens the address in the browser, on the click alone: today's Open-WebAddress, which opens nothing in a test or for
# a picture.
function Open-NuHelpSupport {
    $url = Get-NuHelpSupportUrl
    if (-not $url -or -not (Get-Command Open-WebAddress -ErrorAction SilentlyContinue)) { return }
    try { Open-WebAddress $url } catch { Set-Status "$($_.Exception.Message)" }
}

function Invoke-NuHelpDo([string]$What) {
    $H = $script:NuHelpState
    switch ($What) {
        'report' { Invoke-NuHelpReport }
        'copy' { [void](Invoke-OldClick 'RepCopy') }
        'look' { if (Get-Command Start-Readings -ErrorAction SilentlyContinue) { Start-Readings } }
        'ready' { [void](Invoke-OldClick 'ReadyStartBtn') }
        'prepare' { if ("$($script:Engine)" -eq 'native' -and (Get-Command Start-NativeGame -ErrorAction SilentlyContinue)) { Start-NativeGame -First 'shaders' } else { [void](Invoke-OldClick 'PreloadBtn') } }
        'check' { [void](Invoke-OldClick 'CheckBtn') }
        'logs' { if (Get-Command Open-Logs -ErrorAction SilentlyContinue) { Open-Logs } }
        'guide' { if (Get-Command Open-Guide -ErrorAction SilentlyContinue) { Open-Guide } }
        'kbm' { if (Get-Command Open-Kbm -ErrorAction SilentlyContinue) { Open-Kbm } }
        'backup' { Start-NuHelpBackup }
        'show-copy' { if ($H.Backup -and $H.Backup.Folder -and (Get-Command Open-Path -ErrorAction SilentlyContinue)) { [void](Open-Path ([string]$H.Backup.Folder)) } }
        'saves-open' { [void](Invoke-OldClick 'SavesOpenBtn') }
        'saves-copies' { [void](Invoke-OldClick 'BackupsOpenBtn') }
        'saves-folder' { [void](Invoke-OldClick 'SavesImportFolderBtn') }
        'saves-zip' { [void](Invoke-OldClick 'SavesImportZipBtn') }
        'saves-old' { if (Get-Command Start-NativeSavesAgain -ErrorAction SilentlyContinue) { Start-NativeSavesAgain } }
        'all-changes' { if ((Get-Command Open-WebAddress -ErrorAction SilentlyContinue) -and $UpdateReleasesPageUrl) { Open-WebAddress ([string]$UpdateReleasesPageUrl) } }
        'update' { if (Get-Command Start-UpdateCheck -ErrorAction SilentlyContinue) { Start-UpdateCheck -Manual } }
        'desktop' { if (Get-Command Add-LauncherShortcut -ErrorAction SilentlyContinue) { Add-LauncherShortcut 'Desktop' } }
        'start' { if (Get-Command Add-LauncherShortcut -ErrorAction SilentlyContinue) { Add-LauncherShortcut 'Programs' } }
        'folder' { [void](Invoke-OldClick 'TileFolder') }
        'trophies' { Show-NuHelpTrophies }
        'support' { Open-NuHelpSupport }
        'videos' { Open-NuHelpMine 'videos' }
        'photos' { Open-NuHelpMine 'photos' }
        'back' { [void](Invoke-NuHelpBack) }
        default { if ($What -like 'view-*') { Show-NuHelpView $What.Substring(5) } }
    }
    $H.Dirty = $true
    Request-NuRefresh 'Help'
}

# ---- The four functions of a page -----------------------------------------------------------------------------------

function Connect-NuHelp {
    $H = $script:NuHelpState
    $H.Stamp = ''; $H.Dirty = $true
    # Which button does what. One handler serves them all: the button's Tag says it.
    $does = @{
        NuHelpFocus = 'report'; NuHelpKeysBtn = 'view-Keys'; NuHelpSavesBtn = 'backup'; NuHelpSavesManageBtn = 'view-Saves'; NuHelpStepsBtn = 'guide'; NuHelpNewBtn = 'view-New'; NuHelpAboutBtn = 'update'
        NuHelpPcBtn = 'view-Pc'; NuHelpTrophiesBtn = 'trophies'; NuHelpMoreBtn = 'view-About'; NuHelpBack = 'back'; NuHelpVideosBtn = 'videos'; NuHelpPhotosBtn = 'photos'; NuHelpSupportBtn = 'view-Support'; NuHelpSupportGo = 'support'
        NuHelpWrongCopy = 'copy'; NuHelpWrongAgain = 'report'; NuHelpFixLook = 'look'; NuHelpFixReady = 'ready'; NuHelpFixPrepare = 'prepare'; NuHelpFixLogs = 'logs'
        NuHelpFixCheck = 'check'; NuHelpFixPc = 'view-Pc'; NuHelpKeysGuide = 'kbm'
        NuHelpSavesAgain = 'backup'; NuHelpSavesShow = 'show-copy'; NuHelpSavesOpen = 'saves-open'; NuHelpSavesCopies = 'saves-copies'; NuHelpSavesFolder = 'saves-folder'
        NuHelpSavesZip = 'saves-zip'; NuHelpSavesOld = 'saves-old'; NuHelpNewAll = 'all-changes'
        NuHelpAboutUpdate = 'update'; NuHelpAboutDesktop = 'desktop'; NuHelpAboutStart = 'start'; NuHelpAboutFolder = 'folder'; NuHelpAboutPc = 'view-Pc'; NuHelpAboutTrophies = 'trophies'
        NuHelpPcLook = 'look'
    }
    foreach ($name in @($does.Keys)) {
        $b = $nu[$name]
        if (-not $b) { continue }
        $b.Tag = [string]$does[$name]
        $b.Add_Click({ param($pressed, $e) Invoke-NuHelpDo ([string]$pressed.Tag) })
    }
    Set-NuHelpTip $nu.NuHelpTitle (Get-NuText 'help.pick')
    foreach ($pair in @(@('NuHelpWrongCard', 'NuHelpFocus', 'help.wrong.text'), @('NuHelpSavesCard', 'NuHelpSavesBtn', 'help.saves.text'), @('NuHelpStepsCard', 'NuHelpStepsBtn', 'help.steps.text'), @('NuHelpNewCard', 'NuHelpNewBtn', 'help.new.text'))) {
        $tip = Get-NuText $pair[2]
        Set-NuHelpTip $nu[$pair[0]] $tip
        Set-NuHelpTip $nu[$pair[1]] $tip
    }
    Set-NuHelpTip $nu.NuHelpSavesManageBtn (Get-NuText 'help.saves.text')
    $fixTip = Get-NuText 'help.fix.text'
    foreach ($n in 'NuHelpFixHead', 'NuHelpFixLook', 'NuHelpFixReady', 'NuHelpFixPrepare', 'NuHelpFixLogs', 'NuHelpFixCheck', 'NuHelpFixPc') { Set-NuHelpTip $nu[$n] $fixTip }
    # (The face was built again, in another language: today's list of trophies is put into the new place.)
    if ($H.View -eq 'Trophies') { $H.View = '' }
}

# The page is left: the saves are counted anew when it opens again.
function Close-NuHelp {
    $script:NuHelpState.Dirty = $true
    $script:NuHelpState.Left = $true
}

function Set-NuHelpSeen($Control, [bool]$Seen) {
    $want = if ($Seen) { 'Visible' } else { 'Collapsed' }
    if ($Control -and "$($Control.Visibility)" -ne $want) { $Control.Visibility = $want }
}

function Set-NuHelpText($Control, [string]$Text) {
    if ($Control -and [string]$Control.Text -cne $Text) { $Control.Text = $Text }
}

function Update-NuHelp {
    $H = $script:NuHelpState
    # (Counted anew at an opening where something has changed since: see Get-NuLookStamp. The window in front again counts as that.)
    if ($H.Left) { $H.Left = $false; $look = Get-NuLookStamp; if (-not $look -or $look -cne [string]$H.SavesLook) { $H.Saves = $null } }
    if ($null -eq $H.Saves -and -not $H.Facts) { $H.Saves = Read-NuHelpSaves; $H.SavesLook = Get-NuLookStamp }
    $F = Get-NuHelpFacts
    $view = [string]$H.View
    $saves = $F.Saves
    $backup = $F.Backup

    # All that is shown, as one stamp: the controls are left alone while it is the same.
    $parts = @([string]$script:NuLang, [bool]$script:NuSmall, $view, $F.Version, $F.ReadOnly, $F.Report, $F.ReportSaid, ([string]$F.ReportText).Length, $F.CanCopy, $F.Ready, $F.OldSaves, $F.SavesOut, $F.CanBackup, $F.BackupBusy, $F.Trophies)
    if ($saves) { $parts += "$($saves.Count)/$($saves.Copies)/$($saves.Last)" }
    if ($backup) { $parts += "$($backup.Why)/$($backup.Folder)/$($backup.Error)" }
    $parts += @($F.Pc | ForEach-Object { "$($_.Id)=$($_.Value)" })
    $supportUrl = Get-NuHelpSupportUrl
    $parts += "support=$supportUrl"
    $stamp = $parts -join '|'
    if ($stamp -eq $H.Stamp -and -not $H.Dirty) { Set-NuHints @(@{ Pad = 'A'; Text = 'help.hint.a' }); return }
    $H.Stamp = $stamp
    $H.Dirty = $false

    Set-NuHelpSeen $nu.NuHelpHome (-not $view)
    Set-NuHelpSeen $nu.NuHelpView ([bool]$view)
    foreach ($v in @($H.Views)) { Set-NuHelpSeen $nu["NuHelpView$v"] ($v -eq $view) }
    $cols = if ($script:NuSmall) { 2 } else { 3 }
    if ($nu.NuHelpTiles.ColumnDefinitions.Count -ne $cols) {
        $nu.NuHelpTiles.ColumnDefinitions.Clear()
        for ($c = 0; $c -lt $cols; $c++) {
            $cd = New-Object Windows.Controls.ColumnDefinition
            $cd.Width = New-Object Windows.GridLength(1, [Windows.GridUnitType]::Star)
            [void]$nu.NuHelpTiles.ColumnDefinitions.Add($cd)
        }
        $idx = 0
        foreach ($ch in $nu.NuHelpTiles.Children) {
            [Windows.Controls.Grid]::SetRow($ch, [int][Math]::Floor($idx / $cols))
            [Windows.Controls.Grid]::SetColumn($ch, $idx % $cols)
            $idx++
        }
    }
    # Explanations live in the shared help card; states stay visible (dropped only in a small window).
    foreach ($n in 'NuHelpWrongText', 'NuHelpStepsText', 'NuHelpNewText', 'NuHelpPick', 'NuHelpFixText') { Set-NuHelpSeen $nu[$n] $false }
    foreach ($n in 'NuHelpKeysLine', 'NuHelpAboutText') { Set-NuHelpSeen $nu[$n] (-not $script:NuSmall) }
    $nu.NuHelpTitle.Margin = New-Object Windows.Thickness(0, 0, 0, 0)

    # The tiles.
    $ver = [string]$F.Version
    Set-NuHelpText $nu.NuHelpNewTitle $(if ($ver) { Get-NuText 'help.new.in' @($ver) } else { Get-NuText 'help.new' })
    $about = if ($ver) { Get-NuText 'help.about.version' @($ver) } else { Get-NuText 'help.about.unknown' }
    Set-NuHelpText $nu.NuHelpAboutText $about
    $last = if ($saves -and $saves.Last) { Get-NuText 'help.saves.last' @(([datetime]$saves.Last).ToString('g')) } elseif ($saves) { Get-NuText 'help.saves.never' } else { '' }
    Set-NuHelpText $nu.NuHelpSavesText $last
    Set-NuHelpSeen $nu.NuHelpSavesText ([bool]$last -and -not $script:NuSmall)
    $canBackup = [bool]$F.CanBackup -and -not $F.BackupBusy
    foreach ($n in 'NuHelpSavesBtn', 'NuHelpSavesAgain') { if ($nu[$n].IsEnabled -ne $canBackup) { $nu[$n].IsEnabled = $canBackup } }
    foreach ($n in 'NuHelpAboutDesktop', 'NuHelpAboutStart', 'NuHelpSavesFolder', 'NuHelpSavesZip', 'NuHelpSavesOld', 'NuHelpFixReady') {
        if ($nu[$n].IsEnabled -eq [bool]$F.ReadOnly) { $nu[$n].IsEnabled = -not $F.ReadOnly }
    }
    $canPrep = -not [bool]$F.ReadOnly -and -not [bool]$script:EngineBusy
    if ($nu.NuHelpFixPrepare.IsEnabled -ne $canPrep) { $nu.NuHelpFixPrepare.IsEnabled = $canPrep }
    Set-NuHelpSeen $nu.NuHelpTrophiesBtn ([bool]$F.Trophies)
    Set-NuHelpSeen $nu.NuHelpAboutTrophies ([bool]$F.Trophies)
    # Support: the last of the quiet buttons, there while today's launcher has the address.
    $supportSaid = Get-NuHelpSupportText 'support'
    if ([string]$nu.NuHelpSupportBtn.Content -cne $supportSaid) { $nu.NuHelpSupportBtn.Content = $supportSaid }
    Set-NuHelpSeen $nu.NuHelpSupportBtn ([bool]$supportUrl)

    # The view that is open.
    $title = switch ($view) {
        'Wrong' { Get-NuText 'help.wrong' } 'Keys' { Get-NuText 'help.keys' } 'Saves' { Get-NuText 'help.saves' } 'About' { Get-NuText 'help.about' }
        'New' { if ($ver) { Get-NuText 'help.new.in' @($ver) } else { Get-NuText 'help.new' } } 'Pc' { Get-NuText 'help.pc' } 'Trophies' { Get-NuText 'help.trophies' } 'Support' { Get-NuHelpSupportText 'support_title' } default { '' }
    }
    Set-NuHelpText $nu.NuHelpViewTitle ([string]$title)
    if ($view -eq 'Wrong') {
        $said = switch ([string]$F.Report) {
            'making' { Get-NuText 'help.wrong.making' } 'done' { Get-NuText 'help.wrong.done' } 'none' { Get-NuText 'help.wrong.none' }
            default { if ($F.ReportSaid) { [string]$F.ReportSaid } else { Get-NuText 'help.wrong.failed' } }
        }
        Set-NuHelpText $nu.NuHelpWrongSaid ([string]$said)
        Set-NuHelpText $nu.NuHelpWrongReport ([string]$F.ReportText)
        Set-NuHelpSeen $nu.NuHelpWrongReport ([bool]$F.ReportText)
        $copy = [bool]($F.Report -eq 'done' -and $F.CanCopy)
        if ($nu.NuHelpWrongCopy.IsEnabled -ne $copy) { $nu.NuHelpWrongCopy.IsEnabled = $copy }
        $again = ($F.Report -ne 'making')
        if ($nu.NuHelpWrongAgain.IsEnabled -ne $again) { $nu.NuHelpWrongAgain.IsEnabled = $again }
        Set-NuHelpSeen $nu.NuHelpFixReady ([bool]$F.Ready)
    } elseif ($view -eq 'Saves') {
        $said = if ($F.BackupBusy) { Get-NuText 'help.saves.busy' }
        elseif (-not $backup) { if ($F.ReadOnly) { Get-NuText 'help.readonly' } elseif ($last) { $last } else { Get-NuText 'help.saves.text' } }
        elseif ($backup.Why -eq 'failed') { Get-NuText 'help.saves.failed' @([string]$backup.Error) }
        else { Get-NuText "help.saves.$($backup.Why)" }
        Set-NuHelpText $nu.NuHelpSavesSaid ([string]$said)
        $facts = if ($saves -and $saves.Count -ge 0) { Get-NuText 'help.saves.facts' @($saves.Count, $saves.Copies) } else { '' }
        Set-NuHelpText $nu.NuHelpSavesFacts $facts
        Set-NuHelpSeen $nu.NuHelpSavesFacts ([bool]$facts)
        Set-NuHelpSeen $nu.NuHelpSavesShow ([bool]($backup -and $backup.Why -eq 'done' -and $backup.Folder))
        Set-NuHelpSeen $nu.NuHelpSavesOld ([bool]$F.OldSaves)
        Set-NuHelpText $nu.NuHelpSavesOut ([string]$F.SavesOut)
        Set-NuHelpSeen $nu.NuHelpSavesOut ([bool]$F.SavesOut)
    } elseif ($view -eq 'Support') {
        foreach ($pair in @(@('NuHelpSupportFree', 'support_free'), @('NuHelpSupportText', 'support_text'), @('NuHelpSupportNever', 'support_never'), @('NuHelpSupportOpens', 'support_opens'), @('NuHelpSupportElse', 'support_else'))) { Set-NuHelpText $nu[$pair[0]] (Get-NuHelpSupportText $pair[1]) }
        $go = Get-NuHelpSupportText 'support_btn'
        if ([string]$nu.NuHelpSupportGo.Content -cne $go) { $nu.NuHelpSupportGo.Content = $go }
        Set-NuHelpText $nu.NuHelpSupportWhere ($supportUrl -replace '^https?://', '')
        if ($nu.NuHelpSupportGo.IsEnabled -ne [bool]$supportUrl) { $nu.NuHelpSupportGo.IsEnabled = [bool]$supportUrl }
    } elseif ($view -eq 'About') {
        Set-NuHelpText $nu.NuHelpAboutVersion $about
    } elseif ($view -eq 'Pc') {
        $nu.NuHelpPcRows.Children.Clear()
        $rowStyle = Get-NuResource 'NuRow'
        $nameStyle = Get-NuResource 'NuMuted'
        $valueStyle = Get-NuResource 'NuBody'
        $rows = @($F.Pc)
        if (-not $rows.Count) { $rows = @(@{ Id = ''; Label = ''; Value = (Get-NuText 'help.pc.wait') }) }
        foreach ($r in $rows) {
            $row = New-Object Windows.Controls.Border
            if ($rowStyle) { $row.Style = $rowStyle }
            $grid = New-Object Windows.Controls.Grid
            foreach ($wide in 2, 3) { $c = New-Object Windows.Controls.ColumnDefinition; $c.Width = New-Object Windows.GridLength($wide, [Windows.GridUnitType]::Star); [void]$grid.ColumnDefinitions.Add($c) }
            $name = New-Object Windows.Controls.TextBlock
            if ($nameStyle) { $name.Style = $nameStyle }
            $key = "help.pc.$($r.Id)"
            $name.Text = if ($r.Id -and $script:NuEnglish.ContainsKey($key)) { Get-NuText $key } else { [string]$r.Label }
            $name.VerticalAlignment = 'Center'; $name.Margin = New-Object Windows.Thickness(0, 0, 12, 0)
            $value = New-Object Windows.Controls.TextBlock
            if ($valueStyle) { $value.Style = $valueStyle }
            $value.Text = [string]$r.Value
            $value.FontSize = 15; $value.VerticalAlignment = 'Center'
            [Windows.Controls.Grid]::SetColumn($value, 1)
            [void]$grid.Children.Add($name); [void]$grid.Children.Add($value)
            $row.Child = $grid
            [void]$nu.NuHelpPcRows.Children.Add($row)
        }
        $row.BorderThickness = New-Object Windows.Thickness(0)   # (the last one: the card's own edge is under it)
    } elseif ($view -eq 'Trophies') {
        Set-NuHelpSeen $nu.NuHelpTrophiesNone (-not $H.Trophies -and -not $H.Facts)
    }
    Set-NuHints @(@{ Pad = 'A'; Text = 'help.hint.a' })
}

# ---- Its test and its pictures --------------------------------------------------------------------------------------

function Get-NuHelpSample {
    return @{
        Version = '4.3.0'; ReadOnly = $false; Report = 'none'; ReportSaid = ''; ReportText = ''; CanCopy = $false
        Pc = @(@{ Id = 'gpu'; Label = 'GRAPHICS CARD'; Value = 'NVIDIA GeForce RTX 4070, 12 GB' }, @{ Id = 'ram'; Label = 'MEMORY (RAM)'; Value = '32 GB' }, @{ Id = 'cpu'; Label = 'PROCESSOR (AVX2)'; Value = '8 cores' })
        Ready = $false; OldSaves = $false; SavesOut = ''; CanBackup = $true; BackupBusy = $false; Trophies = $true
        Saves = @{ Count = 3; Copies = 5; Last = (New-Object datetime(2026, 12, 31, 21, 14, 0)) }; Backup = $null
    }
}

function Get-NuHelpShots {
    return @(
        @{ Name = 'tiles'; Set = { $script:NuHelpState.Facts = Get-NuHelpSample; $script:NuHelpState.View = ''; $script:NuHelpState.Dirty = $true } },
        @{ Name = 'report'; Set = { $f = Get-NuHelpSample; $f.Report = 'done'; $f.CanCopy = $true; $f.ReportText = "Xiaohu report`r`nGraphics card: NVIDIA GeForce RTX 4070`r`nMemory: 32 GB"; $script:NuHelpState.Facts = $f; $script:NuHelpState.View = 'Wrong'; $script:NuHelpState.Dirty = $true } },
        @{ Name = 'saves'; Set = { $f = Get-NuHelpSample; $f.Backup = @{ Why = 'done'; Folder = 'sample' }; $script:NuHelpState.Facts = $f; $script:NuHelpState.View = 'Saves'; $script:NuHelpState.Dirty = $true } },
        @{ Name = 'this-pc'; Set = { $script:NuHelpState.Facts = Get-NuHelpSample; $script:NuHelpState.View = 'Pc'; $script:NuHelpState.Dirty = $true } },
        @{ Name = 'new'; Set = { $script:NuHelpState.Facts = Get-NuHelpSample; $script:NuHelpState.View = 'New'; $script:NuHelpState.Dirty = $true } }
    )
}

function Test-NuHelp([scriptblock]$check) {
    $H = $script:NuHelpState
    $was = @{}
    foreach ($k in @($H.Keys)) { $was[$k] = $H[$k] }
    $press = { param($el) $el.RaiseEvent((New-Object Windows.RoutedEventArgs -ArgumentList ([Windows.Controls.Primitives.ButtonBase]::ClickEvent))) }
    try {
        $names = 'NuHelpRoot', 'NuHelpScroll', 'NuHelpHome', 'NuHelpTiles', 'NuHelpFocus', 'NuHelpKeysBtn', 'NuHelpSavesBtn', 'NuHelpSavesManageBtn', 'NuHelpStepsBtn', 'NuHelpNewBtn', 'NuHelpAboutBtn', 'NuHelpPcBtn', 'NuHelpTrophiesBtn',
            'NuHelpMoreBtn', 'NuHelpView', 'NuHelpBack', 'NuHelpViewTitle', 'NuHelpWrongSaid', 'NuHelpWrongReport', 'NuHelpWrongCopy', 'NuHelpWrongAgain', 'NuHelpFixLook', 'NuHelpFixReady', 'NuHelpFixPrepare',
            'NuHelpFixLogs', 'NuHelpFixCheck', 'NuHelpFixPc', 'NuHelpKeysGuide', 'NuHelpSavesSaid', 'NuHelpSavesFacts', 'NuHelpSavesAgain', 'NuHelpSavesShow', 'NuHelpSavesOpen', 'NuHelpSavesCopies',
            'NuHelpSavesFolder', 'NuHelpSavesZip', 'NuHelpSavesOld', 'NuHelpSavesOut', 'NuHelpNewAll', 'NuHelpAboutVersion', 'NuHelpAboutUpdate', 'NuHelpAboutDesktop', 'NuHelpAboutStart', 'NuHelpAboutFolder',
            'NuHelpAboutPc', 'NuHelpAboutTrophies', 'NuHelpPcRows', 'NuHelpPcLook', 'NuHelpTrophiesHost', 'NuHelpTrophiesNone'
        $names += @($H.Views | ForEach-Object { "NuHelpView$_" })
        $lack = @($names | Where-Object { -not $nu[$_] })
        & $check (-not $lack.Count) "page Help: built, with every control it wires ($($lack -join ', '))"

        # Nothing read yet: the six tiles stand, nothing thrown, nothing invented.
        $H.Facts = @{ Version = ''; ReadOnly = $false; Report = 'none'; ReportSaid = ''; ReportText = ''; CanCopy = $false; Pc = @(); Ready = $false; OldSaves = $false; SavesOut = ''; CanBackup = $false; BackupBusy = $false; Trophies = $false; Saves = $null; Backup = $null }
        $H.View = ''; $H.Dirty = $true; $H.Stamp = ''
        $threw = ''
        try { Update-NuHelp } catch { $threw = $_.Exception.Message }
        & $check (-not $threw -and $nu.NuHelpHome.Visibility -eq 'Visible' -and $nu.NuHelpView.Visibility -ne 'Visible' -and $nu.NuHelpTiles.Children.Count -eq 6 -and $nu.NuHelpAboutText.Text -ceq (Get-NuText 'help.about.unknown') -and $nu.NuHelpSavesText.Visibility -eq 'Collapsed' -and [Windows.Automation.AutomationProperties]::GetHelpText($nu.NuHelpSavesBtn) -ceq (Get-NuText 'help.saves.text') -and -not $nu.NuHelpSavesBtn.IsEnabled) "page Help: before anything is read the six tiles stand and no number is made up ($threw)"

        # With facts: the version and the last copy on the tiles.
        $H.Facts = Get-NuHelpSample; $H.Dirty = $true
        Update-NuHelp
        & $check ($nu.NuHelpAboutText.Text -ceq (Get-NuText 'help.about.version' @('4.3.0')) -and $nu.NuHelpNewTitle.Text -ceq (Get-NuText 'help.new.in' @('4.3.0')) -and $nu.NuHelpSavesText.Text -like "*$((New-Object datetime(2026, 12, 31, 21, 14, 0)).ToString('g'))*" -and $nu.NuHelpSavesBtn.IsEnabled) "page Help: the tiles say the version and when the saves were last copied ($($nu.NuHelpSavesText.Text))"
        # (A text set from outside stays: the second look sets nothing.)
        $stampWas = [string]$H.Stamp
        $nu.NuHelpAboutText.Text = 'left alone'
        Update-NuHelp
        $left = ($nu.NuHelpAboutText.Text -ceq 'left alone' -and [string]$H.Stamp -ceq $stampWas)
        $H.Dirty = $true; Update-NuHelp
        & $check ($left -and $nu.NuHelpAboutText.Text -ceq (Get-NuText 'help.about.version' @('4.3.0'))) 'page Help: a second look changes nothing, and a look after something was done sets it right'

        # Each button calls what it says.
        $told = @{ Calls = @() }
        & {
            function Start-Report([switch]$NoSave) { $told.Calls += "report:$([bool]$NoSave)" }
            function Start-Readings { $told.Calls += 'readings' }
            function Start-UpdateCheck([switch]$Manual) { $told.Calls += "update:$([bool]$Manual)" }
            function Open-Guide { $told.Calls += 'guide' }
            function Open-Kbm { $told.Calls += 'kbm' }
            function Open-Logs { $told.Calls += 'logs' }
            function Open-Path([string]$Path) { $told.Calls += "path:$Path"; return $true }
            function Open-WebAddress([string]$Address) { $told.Calls += 'web' }
            function Add-LauncherShortcut([string]$Place) { $told.Calls += "shortcut:$Place" }
            function Start-NativeSavesAgain([switch]$Asked) { $told.Calls += 'saves-again' }
            function Invoke-OldClick([string]$Name) { $told.Calls += "old:$Name"; return $true }
            function Update-SavesUi { $told.Calls += 'saves-ui' }
            function Update-TrophiesUi { $told.Calls += 'trophies-ui' }
            function Move-OldPart([string]$Name, [string]$HostName) { $told.Calls += "move:${Name}:$HostName"; return $true }
            function Get-NativeModsNow { return @{ Place = @{ Data = 'data'; Home = 'home'; Trouble = '' }; State = @{} } }
            function Test-ModsGameRunning($Place) { return [bool]$told.Plays }
            function Invoke-BrowseModsSaveBackup([string]$ScriptsDir, $Place) { }
            function Start-Background([scriptblock]$Work, [object[]]$ArgList, [scriptblock]$Done, [string[]]$FunctionNames = @(), [hashtable]$Variables = $null) {
                $told.Calls += "background:$($FunctionNames -join ',')"
                & $Done @{ Ok = $true; NoSaves = $false; Folder = 'the copy'; Error = '' } $null
            }
            $UpdateReleasesPageUrl = 'https://example.invalid/'
            & $press $nu.NuHelpFocus
            $told.ViewAfterReport = [string]$H.View
            foreach ($n in 'NuHelpWrongCopy', 'NuHelpFixLook', 'NuHelpFixReady', 'NuHelpFixPrepare', 'NuHelpFixLogs', 'NuHelpFixCheck', 'NuHelpKeysGuide', 'NuHelpStepsBtn', 'NuHelpAboutBtn', 'NuHelpNewAll',
                'NuHelpAboutDesktop', 'NuHelpAboutStart', 'NuHelpAboutFolder', 'NuHelpSavesOpen', 'NuHelpSavesCopies', 'NuHelpSavesFolder', 'NuHelpSavesZip', 'NuHelpSavesOld', 'NuHelpTrophiesBtn') { & $press $nu[$n] }
            $told.ViewAfterTrophies = [string]$H.View
            # The copy of the saves: not while a game runs, else in the background, and then where it is.
            $told.Plays = $true
            & $press $nu.NuHelpSavesBtn
            $told.WhilePlaying = "$($H.Backup.Why)"
            $told.Plays = $false
            & $press $nu.NuHelpSavesBtn
            $told.AfterCopy = "$($H.Backup.Why)|$($H.Backup.Folder)|$($H.View)"
            $H.Facts.Backup = $H.Backup; $H.Dirty = $true; Update-NuHelp
            & $press $nu.NuHelpSavesShow
        }
        $want = 'report:False', 'old:RepCopy', 'readings', 'old:ReadyStartBtn', 'old:PreloadBtn', 'logs', 'old:CheckBtn', 'kbm', 'guide', 'update:True', 'web', 'shortcut:Desktop', 'shortcut:Programs', 'old:TileFolder',
            'old:SavesOpenBtn', 'old:BackupsOpenBtn', 'old:SavesImportFolderBtn', 'old:SavesImportZipBtn', 'saves-again', 'move:TrophiesHost:NuHelpTrophiesHost', 'trophies-ui', 'background:Invoke-BrowseModsSaveBackup', 'path:the copy'
        $missed = @($want | Where-Object { $told.Calls -notcontains $_ })
        & $check (-not $missed.Count) "page Help: report, copy, look again, get what is missing, prepare, what the game wrote, the check, both guides, update, all changes, both shortcuts, the folder, the four of the saves, the old saves, the trophies and the copy each call today's launcher ($($missed -join ', '))"
        & $check ($told.ViewAfterReport -ceq 'Wrong' -and $told.ViewAfterTrophies -ceq 'Trophies') "page Help: the report and the trophies open their views ($($told.ViewAfterReport), $($told.ViewAfterTrophies))"
        & $check ($told.WhilePlaying -ceq 'playing' -and $told.AfterCopy -ceq 'done|the copy|Saves' -and @($told.Calls | Where-Object { $_ -like 'background:*' }).Count -eq 1) "page Help: no copy of the saves while a game runs; else one copy, off the window's thread, and the view says where it is ($($told.WhilePlaying); $($told.AfterCopy))"
        # Open / Import opens the Saves view directly without firing a backup; Prepare shaders runs Native shader prep on Native.
        $mends = @{ Backup = 0; NativeFirst = '' }
        $wasEng = $script:Engine
        try {
            Show-NuHelpView ''
            & {
                function Start-NuHelpBackup { $mends.Backup++ }
                function Start-NativeGame([string]$First = '') { $mends.NativeFirst = $First }
                & $press $nu.NuHelpSavesManageBtn
                $mends.SavesView = [string]$H.View
                $script:Engine = 'native'
                & $press $nu.NuHelpFixPrepare
            }
        } finally { $script:Engine = $wasEng }
        $helpTips = ($nu.NuHelpWrongText.Visibility -eq 'Collapsed') -and ([Windows.Automation.AutomationProperties]::GetHelpText($nu.NuHelpFocus) -ceq (Get-NuText 'help.wrong.text'))
        & $check ($mends.SavesView -ceq 'Saves' -and $mends.Backup -eq 0 -and $mends.NativeFirst -ceq 'shaders' -and $helpTips) "page Help: Open/Import opens Saves without a backup, Prepare shaders runs Native prep on Native, and tile explanations live in the shared card ($($mends.SavesView)/$($mends.Backup)/$($mends.NativeFirst)/$helpTips)"

        # The views, and back.
        $H.Facts = Get-NuHelpSample; $H.Backup = $null
        Show-NuHelpView 'Pc'
        $pc = ($nu.NuHelpViewPc.Visibility -eq 'Visible' -and $nu.NuHelpPcRows.Children.Count -eq 3 -and $nu.NuHelpHome.Visibility -ne 'Visible' -and $nu.NuHelpViewTitle.Text -ceq (Get-NuText 'help.pc'))
        $back = Invoke-NuHelpBack
        & $check ($pc -and $back -and $nu.NuHelpHome.Visibility -eq 'Visible' -and -not (Invoke-NuHelpBack)) "page Help: This PC shows a row for each part, Back returns to the tiles, and Back on the tiles is not ours ($pc $back)"
        $f = Get-NuHelpSample; $f.Report = 'done'; $f.CanCopy = $true; $f.ReportText = 'the report'
        $H.Facts = $f
        Show-NuHelpView 'Wrong'
        & $check ($nu.NuHelpWrongSaid.Text -ceq (Get-NuText 'help.wrong.done') -and $nu.NuHelpWrongReport.Text -ceq 'the report' -and $nu.NuHelpWrongReport.Visibility -eq 'Visible' -and $nu.NuHelpWrongCopy.IsEnabled) 'page Help: a finished report is said so, shown, and can be copied again'

        # Read-only: the report is made without a file, and nothing else that writes can be pressed.
        $f = Get-NuHelpSample; $f.ReadOnly = $true; $f.CanBackup = $false
        $H.Facts = $f; $H.ReportAsked = $false
        Show-NuHelpView ''
        $wasRead = $script:ReadOnlyMode
        $told2 = @{ Calls = @() }
        try {
            $script:ReadOnlyMode = $true
            & {
                function Start-Report([switch]$NoSave) { $told2.Calls += "report:$([bool]$NoSave)" }
                function Start-Background { $told2.Calls += 'background' }
                & $press $nu.NuHelpFocus
                Start-NuHelpBackup
            }
        } finally { $script:ReadOnlyMode = $wasRead }
        & $check ($told2.Calls -contains 'report:True' -and $told2.Calls -notcontains 'background' -and -not $nu.NuHelpSavesAgain.IsEnabled -and -not $nu.NuHelpAboutDesktop.IsEnabled -and -not $nu.NuHelpSavesFolder.IsEnabled) "page Help: where nothing can be written the report is made without its file, and no copy, shortcut or import can be started ($($told2.Calls -join ', '))"
        # Support: without today's address nothing of it is shown; with it, the quiet button at the foot opens the view,
        # and its one button opens the address through today's Open-WebAddress, on the click alone.
        $hidden = & { $SupportPageUrl = ''; $H.Dirty = $true; Update-NuHelp; $nu.NuHelpSupportBtn.Visibility -ne 'Visible' }   # (today's launcher has one)
        $sup = @{ Opened = @() }
        & {
            $SupportPageUrl = 'https://example.invalid/thanks'
            function Open-WebAddress([string]$Address) { $sup.Opened += $Address }
            $H.Dirty = $true; Update-NuHelp
            $sup.Shown = $nu.NuHelpSupportBtn.Visibility -eq 'Visible' -and [string]$nu.NuHelpSupportBtn.Content -ceq (Get-NuHelpSupportText 'support')
            & $press $nu.NuHelpSupportBtn
            $sup.View = $nu.NuHelpViewSupport.Visibility -eq 'Visible' -and $nu.NuHelpViewTitle.Text -ceq (Get-NuHelpSupportText 'support_title') -and $nu.NuHelpSupportText.Text -ceq (Get-NuHelpSupportText 'support_text') -and $nu.NuHelpSupportWhere.Text -ceq 'example.invalid/thanks' -and [string]$nu.NuHelpSupportGo.Content -ceq (Get-NuHelpSupportText 'support_btn')
            $sup.Before = $sup.Opened.Count
            & $press $nu.NuHelpSupportGo
            Show-NuHelpView ''
        }
        $H.Dirty = $true; Update-NuHelp
        & $check ($hidden -and $sup.Shown -and $sup.View -and $sup.Before -eq 0 -and $sup.Opened.Count -eq 1 -and $sup.Opened[0] -ceq 'https://example.invalid/thanks') "page Help: Support is a quiet button at the foot, shown only where today's launcher has the address; its view says today's words, and the address opens on the click alone ($hidden $($sup.Shown) $($sup.View) $($sup.Opened -join ' '))"
        # My videos and My photos: the folder is opened where there is one, else the status line says nothing was saved yet.
        $mine = @{ Opened = @(); Said = @() }
        & {
            function Open-Path([string]$Path) { $mine.Opened += $Path; return $true }
            function Set-Status([string]$Text) { $mine.Said += $Text }
            Open-NuHelpMine 'videos' (Join-Path ([IO.Path]::GetTempPath()) 'no-such-folder-of-videos')
            Open-NuHelpMine 'photos' ([IO.Path]::GetTempPath())
        }
        & $check ($mine.Said.Count -eq 1 -and $mine.Said[0] -ceq (Get-NuText 'help.videos.none') -and $mine.Opened.Count -eq 1 -and $nu.NuHelpVideosBtn -and $nu.NuHelpPhotosBtn) "page Help: My videos and My photos open their folder, or say that nothing was saved yet ($($mine.Opened.Count) opened, $($mine.Said.Count) said)"
    } finally {
        foreach ($k in @($was.Keys)) { $H[$k] = $was[$k] }
        $H.Stamp = ''; $H.Dirty = $true
        try { Update-NuHelp } catch { }
    }
}
