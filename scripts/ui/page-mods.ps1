# The new face of the Xiaohu launcher: the page Mods. Loaded by scripts\ui\frame.ps1. ASCII only.
# Rules: scripts\tests\ui\CONTRACT.md. What it must look like: spec.md, 7 (picture 08).
#
# Everything a button does here is done by today's launcher: the functions of the page Mods in launcher-gui.ps1
# (Start-BrowseModInstall, Invoke-BrowseModToggle, Invoke-BrowseModRemove, Invoke-SetNativeMods, ...) and
# launcher-mods.ps1 behind them. This file shows, searches and asks; it writes, moves and fetches nothing itself.
# What it uses of today's launcher, and what has no place here yet: notes-mods.md.

$script:NuModsState = @{
    Query = ''; Group = 'all'; Sort = 'popular'; Limit = 24; Detail = ''
    Dirty = $true; Reread = $true; Tick = 0; Stamp = ''; ChipStamp = ''
    Asked = $false; WasBusy = $false; Cache = @{}; Tiles = @{}; Last = $null
    SaidB = ''; SaidN = ''; Said = ''; Syncing = $false
    Facts = $null; ManStamp = ''; Step = 24
    Made = @{}; Fill = $null; Look = ''; Left = $false; Typed = $null; Pics = @{}; PicsAsked = @(); PicsBusy = $false; PicsFetched = @{}; PicsPut = @(); Fetch = $null; OldOwed = $false; OldWatched = $false
    Groups = @('all', 'favs', 'graphics', 'gameplay', 'audio', 'menus', 'tools', 'fixes', 'installed')
}

Add-NuEnglish @{
    'mods.search.name'  = 'Search mods'
    'mods.search.hint'  = 'Search {0} mods'
    'mods.search.wait'  = 'Search mods'
    'mods.group.all'    = 'All {0}'
    'mods.group.favs'   = 'Favourites {0}'
    'mods.group.graphics' = 'Looks {0}'
    'mods.group.gameplay' = 'Gameplay {0}'
    'mods.group.audio'  = 'Sound {0}'
    'mods.group.menus'  = 'Menus and map {0}'
    'mods.group.tools'  = 'Tools {0}'
    'mods.group.fixes'  = 'Fixes {0}'
    'mods.group.installed' = 'Installed {0}'
    'mods.all'          = 'Use mods'
    'mods.all.name'     = 'Use mods: all of them on or off'
    'mods.on'           = 'On'
    'mods.off'          = 'Off'
    'mods.keep'         = 'Switching a mod off keeps it. It is not deleted.'
    'mods.risk'         = 'Mods are made by other people, not by us. Install them at your own risk.'
    'mods.wait'         = 'Looking for your mods...'
    'mods.loading'      = 'Getting the list of mods...'
    'mods.engine'       = 'Mods can be used once the game is set up. Press Play first.'
    'mods.none'         = 'No mod fits these words. Try fewer words or another group.'
    'mods.none.favs'    = 'No favourites yet. The star on a mod keeps it here.'
    'mods.none.installed' = 'Nothing is installed yet. Install a mod from the list, or add one from a file.'
    'mods.install'      = 'Install'
    'mods.update'       = 'Update'
    'mods.remove'       = 'Remove'
    'mods.details'      = 'Details'
    'mods.page'         = 'Open its page'
    'mods.soon'         = 'Coming soon'
    'mods.builtin'      = 'Part of the game'
    'mods.broken'       = 'Its files are missing'
    'mods.video'        = 'Get what saves videos'
    'mods.installing'   = 'Installing, {0}%'
    'mods.cancel'       = 'Cancel'
    'mods.more'         = 'Show more ({0} of {1} shown)'
    'mods.add'          = 'Add a mod from a file'
    'mods.sort'         = 'Order'
    'mods.sort.popular' = 'Most liked first'
    'mods.sort.name'    = 'By name'
    'mods.sort.newest'  = 'Newest first'
    'mods.fav.add'      = 'Keep as a favourite'
    'mods.fav.remove'   = 'No longer a favourite'
    'mods.back'         = 'Back to the list'
    'mods.by'           = 'by {0}'
    'mods.version'      = 'Version {0}'
    'mods.size'         = '{0} to fetch'
    'mods.changed'      = 'You changed files of this mod. They are kept before anything is changed.'
    'mods.needs.helper' = 'Needs the mod helper. It is offered when you install this.'
    'mods.ask.remove'   = 'Remove {0}?'
    'mods.ask.remove.text' = 'Its files are moved aside, not deleted. You can install it again at any time.'
    'mods.ask.keep'     = 'Keep it'
    'mods.wrong.yes'    = 'Move them over'
    'mods.wrong.no'     = 'Not now'
    'mods.plain'        = 'Switch the mods folder on too'
    'mods.hand.pack'    = 'Added in the game. Switch or remove it there.'
    'mods.hand.own'     = 'Part of the mod helper: it can be switched off, not removed.'
    'mods.hand.waits'   = 'Not loaded while its switch is off.'
    'mods.readonly'     = 'The settings cannot be written here, so nothing can be changed.'
    'mods.hint.a'       = 'Install or switch'
}

function Get-NuModsXaml {
    return @'
<Grid x:Name="NuModsRoot">
  <Grid.RowDefinitions>
    <RowDefinition Height="Auto"/><RowDefinition Height="Auto"/><RowDefinition Height="Auto"/><RowDefinition Height="*"/><RowDefinition Height="Auto"/>
  </Grid.RowDefinitions>

  <Grid Grid.Row="0">
    <TextBox x:Name="NuModsSearch" Style="{StaticResource NuSearch}" Padding="44,10,14,10" AutomationProperties.Name="@@mods.search.name@@"/>
    <TextBlock Text="&#xE721;" FontFamily="Segoe MDL2 Assets" FontSize="16" Foreground="{StaticResource NuTextMuted}" Margin="16,0,0,0" HorizontalAlignment="Left" VerticalAlignment="Center" IsHitTestVisible="False"/>
    <TextBlock x:Name="NuModsSearchHint" Style="{StaticResource NuMuted}" FontSize="16" Margin="46,0,14,0" VerticalAlignment="Center" IsHitTestVisible="False" Text="@@mods.search.wait@@"/>
  </Grid>

  <Grid Grid.Row="1" Margin="0,12,0,0">
    <Grid.Style><Style TargetType="Grid"><Style.Triggers><DataTrigger Binding="{Binding Visibility, ElementName=NuModsDetail}" Value="Visible"><Setter Property="Visibility" Value="Hidden"/></DataTrigger></Style.Triggers></Style></Grid.Style>
    <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
    <WrapPanel x:Name="NuModsChips"/>
    <StackPanel Grid.Column="1" Orientation="Horizontal" VerticalAlignment="Top" Margin="16,0,0,0">
      <TextBlock x:Name="NuModsAllLabel" Style="{StaticResource NuBody}" FontWeight="SemiBold" VerticalAlignment="Center" Margin="0,0,10,0" Text="@@mods.all@@"/>
      <ToggleButton x:Name="NuModsAllToggle" Style="{StaticResource NuToggle}" VerticalAlignment="Center" AutomationProperties.Name="@@mods.all.name@@"/>
    </StackPanel>
  </Grid>

  <StackPanel Grid.Row="2">
    <StackPanel.Style><Style TargetType="StackPanel"><Style.Triggers><DataTrigger Binding="{Binding Visibility, ElementName=NuModsDetail}" Value="Visible"><Setter Property="Visibility" Value="Hidden"/></DataTrigger></Style.Triggers></Style></StackPanel.Style>
    <TextBlock x:Name="NuModsAllSaid" Style="{StaticResource NuMuted}" FontSize="13.5" Margin="0,6,0,0" Visibility="Collapsed"/>
    <Button x:Name="NuModsPlainBtn" Style="{StaticResource NuBtn}" HorizontalAlignment="Left" Margin="0,8,0,0" Visibility="Collapsed" Content="@@mods.plain@@"/>
    <Border x:Name="NuModsWrongCard" Style="{StaticResource NuCardWarn}" Margin="0,10,0,0" Visibility="Collapsed">
      <StackPanel>
        <TextBlock x:Name="NuModsWrongText" Style="{StaticResource NuBody}" FontSize="15"/>
        <WrapPanel Margin="0,10,0,0">
          <Button x:Name="NuModsWrongYes" Style="{StaticResource NuBtnAccent}" Margin="0,0,10,0" Content="@@mods.wrong.yes@@"/>
          <Button x:Name="NuModsWrongNo" Style="{StaticResource NuBtn}" Content="@@mods.wrong.no@@"/>
        </WrapPanel>
      </StackPanel>
    </Border>
    <Grid x:Name="NuModsBusyBox" Margin="0,10,0,0" Visibility="Collapsed">
      <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
      <StackPanel VerticalAlignment="Center">
        <ProgressBar x:Name="NuModsBar" Style="{StaticResource NuBar}" Minimum="0" Maximum="100" Height="8"/>
        <TextBlock x:Name="NuModsBusyText" Style="{StaticResource NuMuted}" FontSize="13.5" Margin="0,4,0,0"/>
      </StackPanel>
      <Button x:Name="NuModsCancelBtn" Grid.Column="1" Style="{StaticResource NuBtn}" Margin="14,0,0,0" Content="@@mods.cancel@@"/>
    </Grid>
    <TextBlock x:Name="NuModsSaid" Style="{StaticResource NuMuted}" FontSize="13.5" Margin="0,8,0,0" Visibility="Collapsed"/>
  </StackPanel>

  <ScrollViewer x:Name="NuModsScroll" Grid.Row="3" Margin="0,12,-16,0" VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled" Focusable="False">
    <StackPanel Style="{StaticResource NuListBody}">
      <TextBlock x:Name="NuModsEmpty" Style="{StaticResource NuMuted}" Margin="0,18,0,18" Text="@@mods.wait@@"/>
      <UniformGrid x:Name="NuModsGrid" Columns="4" Margin="0,0,-16,0"/>
      <StackPanel x:Name="NuModsHand"/>
      <Button x:Name="NuModsMoreBtn" Style="{StaticResource NuBtn}" HorizontalAlignment="Center" Margin="0,4,0,12" Visibility="Collapsed"/>
    </StackPanel>
  </ScrollViewer>

  <StackPanel x:Name="NuModsFoot" Grid.Row="4" Margin="0,4,0,0">
    <StackPanel.Style><Style TargetType="StackPanel"><Style.Triggers><DataTrigger Binding="{Binding Visibility, ElementName=NuModsDetail}" Value="Visible"><Setter Property="Visibility" Value="Collapsed"/></DataTrigger></Style.Triggers></Style></StackPanel.Style>
    <Border Height="1" Background="{StaticResource NuLine}" Margin="0,4,0,10"/>
    <Grid>
      <Grid.ColumnDefinitions><ColumnDefinition Width="*"/><ColumnDefinition Width="Auto"/></Grid.ColumnDefinitions>
      <StackPanel>
        <TextBlock x:Name="NuModsKeep" Style="{StaticResource NuMuted}" FontSize="13.5" Text="@@mods.keep@@" Visibility="Collapsed"/>
        <TextBlock x:Name="NuModsRisk" Style="{StaticResource NuMuted}" FontSize="13.5" Margin="0,2,0,0" Text="@@mods.risk@@"/>
        <WrapPanel Margin="0,8,0,0">
          <Button x:Name="NuModsAddBtn" Style="{StaticResource NuBtn}" Margin="0,0,16,4" Content="@@mods.add@@"/>
          <TextBlock x:Name="NuModsSortLabel" Style="{StaticResource NuMuted}" VerticalAlignment="Center" Margin="0,0,8,4" Text="@@mods.sort@@"/>
          <ComboBox x:Name="NuModsSort" Style="{StaticResource NuCombo}" MinWidth="170" Margin="0,0,0,4" AutomationProperties.Name="@@mods.sort@@"/>
        </WrapPanel>
      </StackPanel>
    </Grid>
  </StackPanel>

  <Border x:Name="NuModsDetail" Grid.Row="1" Grid.RowSpan="4" Visibility="Collapsed" Margin="0,12,0,0">
    <ScrollViewer Margin="0,0,-16,0" VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled" Focusable="False">
      <StackPanel Style="{StaticResource NuListBody}">
        <Button x:Name="NuModsDetailBack" Style="{StaticResource NuBtnGhost}" Margin="-17,-8,0,0" HorizontalAlignment="Left" Content="@@mods.back@@"/>
        <Border Style="{StaticResource NuCard}" Margin="0,10,0,12">
          <StackPanel>
            <Border x:Name="NuModsDetailPicBox" Height="150" CornerRadius="10" Margin="0,0,0,14" Background="{StaticResource NuPanel2}" ClipToBounds="True" Visibility="Collapsed">
              <Image x:Name="NuModsDetailPic" Stretch="UniformToFill"/>
            </Border>
            <TextBlock x:Name="NuModsDetailName" Style="{StaticResource NuH1}"/>
            <TextBlock x:Name="NuModsDetailBy" Style="{StaticResource NuMuted}" Margin="0,2,0,0"/>
            <TextBlock x:Name="NuModsDetailWorks" Style="{StaticResource NuMuted}" FontSize="13.5" Margin="0,8,0,0"/>
            <TextBlock x:Name="NuModsDetailText" Style="{StaticResource NuBody}" Margin="0,12,0,0"/>
            <TextBlock x:Name="NuModsDetailNotes" Style="{StaticResource NuMuted}" Margin="0,10,0,0"/>
            <TextBlock x:Name="NuModsDetailFacts" Style="{StaticResource NuMuted}" FontSize="13.5" Margin="0,10,0,0"/>
            <TextBlock x:Name="NuModsDetailState" Style="{StaticResource NuMuted}" FontSize="13.5" Margin="0,6,0,0"/>
            <WrapPanel x:Name="NuModsDetailActs" Margin="0,16,0,-8"/>
          </StackPanel>
        </Border>
      </StackPanel>
    </ScrollViewer>
  </Border>
</Grid>
'@
}

# ---- What there is to show ------------------------------------------------------------------------------------------

# The facts of the page: from today's launcher, or made up by a test or a picture ($script:NuModsState.Facts).
# Why: '' (the list can be shown), 'wait' (today's launcher is not there yet), 'engine' (no mods with this set-up),
# 'loading' (the list is being read), or a sentence of today's that says what is wrong with the folders.
function Get-NuModsFacts {
    $S = $script:NuModsState
    if ($S.Facts) { return $S.Facts }
    $f = @{
        Why = 'wait'; Mods = @(); Updated = ''; Now = $null; Manifest = $null; Status = $S.Cache; Favs = @{}; Hand = @()
        Loads = $false; AllSaid = ''; Plain = $false; ReadOnly = [bool]$script:ReadOnlyMode
        Busy = $false; BusyId = ''; Pct = -1; BusyText = ''; CanCancel = $false; Said = ''; Wrong = ''
    }
    foreach ($need in 'Test-ModsOfNative', 'Get-NativeModsNow', 'Select-BrowseMods', 'Read-InstalledBrowseMods') {
        if (-not (Get-Command $need -ErrorAction SilentlyContinue)) { return $f }
    }
    if (-not (Test-ModsOfNative)) { $f.Why = 'engine'; return $f }
    $now = $null
    try { $now = Get-NativeModsNow } catch { return $f }
    if (-not $now -or -not $now.State) { return $f }
    $f.Now = $now
    $st = $now.State
    $f.Loads = [bool]$st.Loads
    $f.Plain = [bool]($st.ViseOn -and -not $st.Plain -and -not $st.Off)
    $f.AllSaid = Get-OldText 'ModsNatState'
    if ($now.Place -and $now.Place.Trouble) { $f.Why = [string]$now.Place.Trouble; return $f }
    # Today's launcher reads the list when its own view of it opens: that view is opened once, by its button.
    if (-not $script:BrowseCatalogLoaded -or -not $script:BrowseCatalog) {
        if (-not $S.Asked) { $S.Asked = $true; [void](Invoke-OldClick 'ModsTabBrowse') }
        if (-not $script:BrowseCatalog) { $f.Why = 'loading'; return $f }
    }
    $f.Why = ''
    $f.Mods = @($script:BrowseCatalog.Mods)
    $f.Updated = [string]$script:BrowseCatalog.Updated
    try { $f.Manifest = Read-InstalledBrowseMods $st } catch { $f.Manifest = @{ Installed = @{} } }
    # What was found out about each mod holds while the record of what is installed and the switches are the same.
    $man = ''
    try { $mp = [string](Get-BrowseManifestPath $st); if ($mp -and [IO.File]::Exists($mp)) { $man = "$([IO.File]::GetLastWriteTimeUtc($mp).Ticks)" } } catch { }
    $man = "$man|$([bool]$st.Off)|$([bool]$st.Plain)|$([bool]$st.ViseOn)|$([bool]$st.ViseThere)"
    if ($man -ne $S.ManStamp) { $S.ManStamp = $man; $S.Cache = @{}; $f.Status = $S.Cache }
    try { $f.Favs = Read-ModFavourites $now.Place } catch { $f.Favs = @{} }
    try { $f.Hand = @(Get-NativeMods $st) } catch { $f.Hand = @() }
    $f.Busy = [bool]$script:BrowseBusy
    if ($f.Busy) {
        if ($script:BrowseInstalling -and $script:BrowseInstalling.Mod) { $f.BusyId = [string]$script:BrowseInstalling.Mod.Id }
        if ($f.BusyId) {
            $f.Pct = [int]$script:BrowseSyncProgress['Pct']
            try { $f.BusyText = [string](Get-BrowseProgressText $script:BrowseSyncProgress (Get-AskLanguage)) } catch { }
        } else {
            $v = Get-OldValue 'ModsBrowseProgress'
            if ($null -ne $v) { $f.Pct = [int]$v }
            $f.BusyText = Get-OldText 'ModsBrowseStatusText'
        }
        $f.CanCancel = [bool]($f.BusyId -and (Test-OldEnabled 'ModsBrowseCancelBtn'))
    }
    if ($script:BrowseWrongFound -and $script:BrowseWrongFound.Items -and @($script:BrowseWrongFound.Items).Count -and -not $script:BrowseWrongDismissed) {
        $f.Wrong = Get-OldText 'ModsWrongPlaceText'
    }
    # What today's launcher said last about mods, whichever of its two lines spoke later.
    $b = Get-OldText 'ModsBrowseStatusText'
    $n = Get-OldText 'ModsNatSaid'
    if ($b -ne $S.SaidB) { $S.SaidB = $b; $S.Said = $b }
    if ($n -ne $S.SaidN) { $S.SaidN = $n; $S.Said = $n }
    $f.Said = [string]$S.Said
    return $f
}

# What a mod of the list is on this PC: Kind is install, on, off, link, soon, builtin or broken.
function Get-NuModsKind($Mod, $F) {
    $id = [string]$Mod.Id
    if ($F.Status.ContainsKey($id)) { return $F.Status[$id] }
    $k = @{ Kind = 'install'; Update = $false; Wait = ''; Video = $false; Changed = $false; Version = '' }
    $src = [string]$Mod.Source.Type
    $replay = ($src -eq 'builtin' -and [string]$Mod.Source.Key -eq 'replay-editor')
    if ($src -eq 'link') { $k.Kind = 'link' }
    elseif ($F.Now -and $F.Now.State) {
        $state = $F.Now.State
        try {
            if ($replay) {
                $re = Get-BuiltinReplayEditorStatus $repo $state $F.Manifest
                if (-not $re.Installed) {
                    $k.Kind = switch ([string]$re.Package.State) { 'ready' { 'install' } 'soon' { 'soon' } default { 'broken' } }
                } else {
                    $k.Kind = if ($re.Enabled) { 'on' } else { 'off' }
                    $k.Update = [bool]$re.HasUpdate
                    $k.Video = -not $re.HasFfmpeg
                    $k.Changed = [bool]$re.ChangedByYou
                    $k.Version = [string]$re.InstalledVersion
                }
            } elseif ($src -eq 'builtin') {
                $k.Kind = if (Test-BuiltinModAvailable ([string]$Mod.Source.Key) $repo) { 'builtin' } else { 'soon' }
            } else {
                $is = Get-BrowseModInstallStatus $id ([string]$Mod.Tag) $F.Manifest $state
                if ($is.Installed) {
                    $k.Kind = if ($is.Enabled) { 'on' } else { 'off' }
                    $k.Update = [bool]$is.HasUpdate
                    $k.Changed = [bool]$is.ChangedByYou
                    $k.Version = [string]$is.Tag
                }
            }
            if ($k.Kind -eq 'on') { $k.Wait = [string](Get-BrowseModWaitKey $Mod $state) }
        } catch { }
    }
    $F.Status[$id] = $k
    return $k
}

# The mods of a group, searched and in order, by today's Select-BrowseMods.
function Select-NuMods($F, [string]$Group, [string]$Query, [string]$Sort) {
    if ($Group -eq 'installed') { return @() }
    $cat = if ($Group -in 'all', 'favs') { 'all' } else { $Group }
    $favs = $(if ($Group -eq 'favs') { $F.Favs } else { $null })
    if (Get-Command Select-BrowseMods -ErrorAction SilentlyContinue) {
        return @(Select-BrowseMods -Mods $F.Mods -Query $Query -Category $cat -Sort $Sort -FavouritesOnly ($Group -eq 'favs') -Favourites $favs)
    }
    # (Without today's launcher, as in a picture of made-up mods: the same rule, plainly.)
    $words = @("$Query".Trim().ToLowerInvariant() -split '\s+' | Where-Object { $_ })
    return @($F.Mods | Where-Object {
            $m = $_
            ($cat -eq 'all' -or $m.Category -ceq $cat) -and ($Group -ne 'favs' -or ($favs -and $favs.ContainsKey(([string]$m.Id).ToLowerInvariant()))) -and
            (@($words | Where-Object { ([string]$m.SearchText).IndexOf($_, [StringComparison]::Ordinal) -lt 0 }).Count -eq 0)
        })
}

function Get-NuModsCount($F, [string]$Group) {
    switch ($Group) {
        'all' { return @($F.Mods).Count }
        'favs' { return @($F.Mods | Where-Object { $F.Favs.ContainsKey(([string]$_.Id).ToLowerInvariant()) }).Count }
        'installed' { return @($F.Hand).Count }
        default { return @($F.Mods | Where-Object { $_.Category -ceq $Group }).Count }
    }
}

# ---- What a button does: today's function for it, and a fresh look afterwards ---------------------------------------

function Request-NuModsLook([switch]$Reread) {
    $S = $script:NuModsState
    $S.Dirty = $true
    if ($Reread) { $S.Reread = $true }
    Request-NuRefresh 'Mods'
}

function Find-NuMod([string]$Id) {
    $F = Get-NuModsFacts
    foreach ($m in @($F.Mods)) { if ([string]$m.Id -ceq $Id) { return $m } }
    return $null
}

function Invoke-NuModsAct([string]$Do, $What) {
    $S = $script:NuModsState
    if ($S.Syncing -or -not $What) { return }
    $replay = $false
    try { $replay = ([string]$What.Source.Type -eq 'builtin' -and [string]$What.Source.Key -eq 'replay-editor') } catch { }
    switch ($Do) {
        'install' { if ($replay) { Start-BuiltinReplayEditorInstall $What } else { Start-BrowseModInstall $What } }
        'update' { if ($replay) { Start-BuiltinReplayEditorInstall $What -IsUpdate } else { Start-BrowseModInstall $What -IsUpdate } }
        'on' { Invoke-BrowseModToggle $What $true }
        'off' { Invoke-BrowseModToggle $What $false }
        'video' { Start-BuiltinReplayEditorFfmpeg }
        'page' { Open-BrowseSafeUrl ([string]$What.Source.Url) }
        'fav' { Invoke-ToggleModFavourite (([string]$What.Id).ToLowerInvariant()) }
        'details' { $S.Detail = [string]$What.Id }
        'remove' {
            $script:NuModsState.Last = @{ Mod = $What; Replay = $replay }
            Show-NuAsk -Title (Get-NuText 'mods.ask.remove' @([string]$What.Name)) -Text (Get-NuText 'mods.ask.remove.text') -Buttons @(
                @{ Text = (Get-NuText 'mods.remove'); Accent = $true; Do = {
                        $l = $script:NuModsState.Last
                        if ($l -and $l.Mod) { if ($l.Replay) { Invoke-BuiltinReplayEditorRemove $l.Mod } else { Invoke-BrowseModRemove $l.Mod } }
                        $script:NuModsState.Detail = ''
                        Request-NuModsLook -Reread
                    } },
                @{ Text = (Get-NuText 'mods.ask.keep') })
            return
        }
        'hand-switch' { Switch-NativeMod $What }
        'hand-fav' { Invoke-ToggleModFavourite ([string](Get-InstalledEntryFavKey $What)) }
        'hand-remove' {
            $script:NuModsState.Last = @{ Entry = $What }
            Show-NuAsk -Title (Get-NuText 'mods.ask.remove' @([string]$What.Id)) -Text (Get-NuText 'mods.ask.remove.text') -Buttons @(
                @{ Text = (Get-NuText 'mods.remove'); Accent = $true; Do = {
                        $l = $script:NuModsState.Last
                        if ($l -and $l.Entry) { Move-NativeModAway $l.Entry }
                        Request-NuModsLook -Reread
                    } },
                @{ Text = (Get-NuText 'mods.ask.keep') })
            return
        }
    }
    Request-NuModsLook -Reread:($Do -notin 'details', 'page')
}

# ---- The tiles ------------------------------------------------------------------------------------------------------

function New-NuModsText([string]$Text, [string]$Style, [double]$Size = 0) {
    $t = New-Object Windows.Controls.TextBlock
    $s = Get-NuResource $Style
    if ($s) { $t.Style = $s }
    $t.Text = $Text
    $t.TextWrapping = 'Wrap'
    if ($Size -gt 0) { $t.FontSize = $Size }
    return $t
}

# A button of a tile. Its Tag says what it does and to what; one handler serves them all.
function New-NuModsButton([string]$Text, [string]$Style, [string]$Do, $What, [bool]$Enabled = $true) {
    $b = New-Object Windows.Controls.Button
    $s = Get-NuResource $Style
    if ($s) { $b.Style = $s }
    $b.Content = $Text
    $b.Tag = @{ Do = $Do; What = $What }
    $b.IsEnabled = $Enabled
    $b.Margin = New-Object Windows.Thickness(0, 0, 8, 8)
    [Windows.Automation.AutomationProperties]::SetName($b, $Text)
    $b.Add_Click({ param($s, $e) $e.Handled = $true; Invoke-NuModsAct ([string]$s.Tag.Do) $s.Tag.What })
    return $b
}

function New-NuModsStar($What, [string]$Do, [bool]$Fav, [bool]$Enabled) {
    $b = New-NuModsButton ([string][char]$(if ($Fav) { 0xE735 } else { 0xE734 })) 'NuBtnGhost' $Do $What $Enabled
    $b.FontFamily = New-Object Windows.Media.FontFamily('Segoe MDL2 Assets')
    $b.Padding = New-Object Windows.Thickness(10, 8, 10, 8)
    $said = Get-NuText $(if ($Fav) { 'mods.fav.remove' } else { 'mods.fav.add' })
    $b.ToolTip = $said
    [Windows.Automation.AutomationProperties]::SetName($b, $said)
    return $b
}

function New-NuModsSwitch([bool]$On, [string]$Name, $What, [string]$DoOn, [string]$DoOff, [bool]$Enabled) {
    $t = New-Object Windows.Controls.Primitives.ToggleButton
    $s = Get-NuResource 'NuToggle'
    if ($s) { $t.Style = $s }
    $t.IsChecked = $On
    $t.Content = Get-NuText $(if ($On) { 'mods.on' } else { 'mods.off' })
    $t.IsEnabled = $Enabled
    $t.Tag = @{ On = $DoOn; Off = $DoOff; What = $What }
    $t.Margin = New-Object Windows.Thickness(0, 0, 8, 8)
    $t.MinWidth = 0; $t.MinHeight = 40; $t.HorizontalAlignment = 'Left'
    [Windows.Automation.AutomationProperties]::SetName($t, $Name)
    $t.Add_Click({ param($s, $e) $e.Handled = $true; Invoke-NuModsAct ([string]$(if ($s.IsChecked) { $s.Tag.On } else { $s.Tag.Off })) $s.Tag.What })
    return $t
}

# (In the face's own language. Get-AskLanguage reads the whole settings file, here once or twice for each tile.)
function Get-NuModsWorks($Mod) {
    if (Get-Command Get-BrowseWorksPillInfo -ErrorAction SilentlyContinue) {
        try { return [string](Get-BrowseWorksPillInfo ([string]$Mod.Works) $script:NuLang).Text } catch { }
    }
    return ''
}

# ---- The pictures ---------------------------------------------------------------------------------------------------

# A picture of a mod, as wide as its place needs it. Those that lie on this PC are read and made small on a thread of their
# own, all that are waiting in one go, and kept; the page is never held up by one.
function Show-NuModsPicture([string]$Url, $Img, $Box, [int]$Wide) {
    $S = $script:NuModsState
    $Img.Tag = $Url
    if (-not (Test-NuLive) -or -not (Test-NuFn 'Get-CachedModImagePath')) { Request-BrowseCardImage $Url $Img $Box; return }
    $kept = $S.Pics["$Wide|$Url"]
    if ($kept) { $Img.Source = $kept; $Box.Visibility = 'Visible'; return }
    $S.PicsAsked = @($S.PicsAsked) + @(@{ Url = $Url; Img = $Img; Box = $Box; Wide = $Wide })
    if (-not $S.PicsBusy) { $S.PicsBusy = $true; if (-not (Start-NuSoon { Start-NuModsPictures } 'ContextIdle')) { $S.PicsBusy = $false } }
}
function Start-NuModsPictures {
    $S = $script:NuModsState
    $asked = @($S.PicsAsked); $S.PicsAsked = @()
    $paths = Get-BrowseCachePaths
    $here = @(); $put = @()
    foreach ($a in $asked) {
        $file = ''
        try { $file = [string](Get-CachedModImagePath $paths.ImageCache $a.Url) } catch { }
        if ($file -and [IO.File]::Exists($file)) { $here += @{ Key = "$($a.Wide)|$($a.Url)"; File = $file; Wide = $a.Wide }; $put += $a }
        elseif (-not $S.Fetch.Came.ContainsKey($a.Url)) { $S.PicsFetched[$a.Url] = $a; if (-not $S.Fetch.Asked.ContainsKey($a.Url)) { $S.Fetch.Asked[$a.Url] = $true; $S.Fetch.Todo.Enqueue([string]$a.Url) } }
    }
    Start-NuModsFetch $paths.ImageCache
    if (-not $here.Count) { $S.PicsBusy = $false; return }
    $S.PicsPut = $put
    Start-Background {
        param($Files)
        $out = @{}
        foreach ($f in $Files) {
            try {
                $b = New-Object Windows.Media.Imaging.BitmapImage
                $b.BeginInit()
                $b.CacheOption = [Windows.Media.Imaging.BitmapCacheOption]::OnLoad
                $b.DecodePixelWidth = [int]$f.Wide
                $b.UriSource = New-Object Uri($f.File)
                $b.EndInit()
                $b.Freeze()
                $out[$f.Key] = $b
            } catch { }
        }
        return @{ Pics = $out }
    } @(, $here) {
        param($res, $err)
        $S = $script:NuModsState
        $S.PicsBusy = $false
        if ($res -and $res.Pics) {
            if ($S.Pics.Count -gt 300) { $S.Pics = @{} }   # (some 60 MB)
            foreach ($k in @($res.Pics.Keys)) { $S.Pics[$k] = $res.Pics[$k] }
            foreach ($a in @($S.PicsPut)) { $pic = $S.Pics["$($a.Wide)|$($a.Url)"]; if ($pic -and $a.Img.Tag -ceq $a.Url) { $a.Img.Source = $pic; $a.Box.Visibility = 'Visible' } }
        }
        $S.PicsPut = @()
        if (@($S.PicsAsked).Count) { $S.PicsBusy = [bool](Start-NuSoon { Start-NuModsPictures } 'ContextIdle') }
    }
}
# Those that are not here yet, by today's function for it, all on one thread beside the window. (Today's page begins a worker
# of its own for each picture, and each beginning holds the window up.) What has come is noted in Came, file by file.
function New-NuModsFetch { return @{ Todo = [Collections.Queue]::Synchronized((New-Object Collections.Queue)); Came = [hashtable]::Synchronized(@{}); Asked = @{}; Busy = $false } }
function Start-NuModsFetch([string]$CacheDir) {
    $x = $script:NuModsState.Fetch
    if ($x.Busy -or -not $x.Todo.Count -or -not (Test-NuFn 'Invoke-FetchModImage')) { return }
    $x.Busy = $true
    $hosts = if ($script:BrowseTestOverrides -and $script:BrowseTestOverrides.TestHosts) { @($script:BrowseTestOverrides.TestHosts) } else { @() }
    Start-Background {
        param($Todo, $Came, [string]$Dir, [string[]]$Hosts)
        while ($Todo.Count) {
            $url = [string]$Todo.Dequeue()
            $r = try { Invoke-FetchModImage -Url $url -CacheDir $Dir -TestHosts $Hosts } catch { $null }
            $Came[$url] = [bool]($r -and $r.Ok)
        }
        return @{ Done = $true }
    } @($x.Todo, $x.Came, $CacheDir, $hosts) {
        param($res, $err)
        $script:NuModsState.Fetch.Busy = $false
    } @('Test-PrivateOrLoopbackHost', 'Test-SafeHttpsUrl', 'Invoke-BrowseHttpFetch', 'Get-StringSha256Hex', 'Test-ImageHeaderBytes', 'Get-CachedModImagePath', 'Invoke-TrimModImageCache', 'Invoke-FetchModImage') @{ BrowseModsUserAgent = $BrowseModsUserAgent; BrowseModsImageMaxBytes = $BrowseModsImageMaxBytes; BrowseModsImageCacheMaxBytes = $BrowseModsImageCacheMaxBytes }
}
function Step-NuModsPictures {
    $S = $script:NuModsState
    foreach ($url in @($S.PicsFetched.Keys)) {
        if (-not $S.Fetch.Came.ContainsKey($url)) { continue }   # (not here yet)
        $a = $S.PicsFetched[$url]
        $S.PicsFetched.Remove($url)
        if ($S.Fetch.Came[$url] -and $a.Img.Tag -ceq $url) { Show-NuModsPicture $url $a.Img $a.Box $a.Wide }
    }
    if ($S.Fetch.Todo.Count -and -not $S.Fetch.Busy) { Start-NuModsFetch (Get-BrowseCachePaths).ImageCache }
}

# The controls of a mod that act: on a tile the main one alone, on its own page all of them.
function Add-NuModsActs($Panel, $Mod, $K, $F, [bool]$All) {
    $can = -not $F.ReadOnly -and -not $F.Busy
    $id = [string]$Mod.Id
    $main = $null
    switch ([string]$K.Kind) {
        'install' { $main = New-NuModsButton (Get-NuText 'mods.install') 'NuBtnAccent' 'install' $Mod $can }
        'link' { $main = New-NuModsButton (Get-NuText 'mods.page') 'NuBtn' 'page' $Mod $true }
        'on' { $main = New-NuModsSwitch $true ([string]$Mod.Name) $Mod 'on' 'off' $can }
        'off' { $main = New-NuModsSwitch $false ([string]$Mod.Name) $Mod 'on' 'off' $can }
        'soon' { [void]$Panel.Children.Add((New-NuModsText (Get-NuText 'mods.soon') 'NuMuted' 13.5)) }
        'builtin' { [void]$Panel.Children.Add((New-NuModsText (Get-NuText 'mods.builtin') 'NuMuted' 13.5)) }
        'broken' { [void]$Panel.Children.Add((New-NuModsText (Get-NuText 'mods.broken') 'NuMuted' 13.5)) }
    }
    if ($main) { [void]$Panel.Children.Add($main) }
    if ($K.Kind -in 'on', 'off') {
        if ($K.Update) { [void]$Panel.Children.Add((New-NuModsButton (Get-NuText 'mods.update') 'NuBtnAccent' 'update' $Mod $can)) }
        if ($All -and $K.Video) { [void]$Panel.Children.Add((New-NuModsButton (Get-NuText 'mods.video') 'NuBtn' 'video' $Mod $can)) }
        if ($All) { [void]$Panel.Children.Add((New-NuModsButton (Get-NuText 'mods.remove') 'NuBtn' 'remove' $Mod $can)) }
    }
    return $main
}

function New-NuModsTile($Mod, $F) {
    $S = $script:NuModsState
    $id = [string]$Mod.Id
    $K = Get-NuModsKind $Mod $F
    $card = New-Object Windows.Controls.Border
    $cs = Get-NuResource 'NuCard'
    if ($cs) { $card.Style = $cs }
    $card.Padding = New-Object Windows.Thickness(0)
    $card.Margin = New-Object Windows.Thickness(0, 0, 16, 16)
    $card.ClipToBounds = $true
    $all = New-Object Windows.Controls.DockPanel
    $card.Child = $all
    # The picture. Its room is kept from the start, so that nothing jumps when it comes.
    if (-not $script:NuSmall -and $Mod.Image -and (Get-Command Request-BrowseCardImage -ErrorAction SilentlyContinue)) {
        $box = New-Object Windows.Controls.Border
        $box.Height = 92; $box.ClipToBounds = $true
        $back = Get-NuResource 'NuPanel2'; if ($back) { $box.Background = $back }
        $img = New-Object Windows.Controls.Image
        $img.Stretch = 'UniformToFill'
        $box.Child = $img
        [Windows.Controls.DockPanel]::SetDock($box, 'Top')
        [void]$all.Children.Add($box)
        try { Show-NuModsPicture ([string]$Mod.Image) $img $box 320 } catch { }
    }
    $foot = New-Object Windows.Controls.WrapPanel
    $foot.Margin = New-Object Windows.Thickness(14, 6, 6, 6)
    [Windows.Controls.DockPanel]::SetDock($foot, 'Bottom')
    [void]$all.Children.Add($foot)
    $body = New-Object Windows.Controls.StackPanel
    $body.Margin = New-Object Windows.Thickness(14, 12, 14, 0)
    [void]$all.Children.Add($body)
    $name = New-NuModsText ([string]$Mod.Name) 'NuBody' 16.5
    $name.FontWeight = 'Bold'
    $star = New-NuModsStar $Mod 'fav' ([bool]$F.Favs.ContainsKey($id.ToLowerInvariant())) (-not $F.ReadOnly)
    $star.Padding = New-Object Windows.Thickness(6, 2, 6, 2); $star.MinHeight = 28; $star.VerticalAlignment = 'Top'; $star.Margin = New-Object Windows.Thickness(6, -3, -6, 0)
    $head = New-Object Windows.Controls.DockPanel
    [Windows.Controls.DockPanel]::SetDock($star, 'Right')
    [void]$head.Children.Add($star); [void]$head.Children.Add($name)
    [void]$body.Children.Add($head)
    if (-not $script:NuSmall -and $Mod.Summary) {
        $sum = New-NuModsText ([string]$Mod.Summary) 'NuMuted' 13.5
        $sum.MaxHeight = 56; $sum.TextTrimming = 'CharacterEllipsis'; $sum.Margin = New-Object Windows.Thickness(0, 3, 0, 0)
        [void]$body.Children.Add($sum)
    } elseif ($Mod.Summary) {
        Set-NuHelpTip $card ([string]$Mod.Summary)
    }
    $works = Get-NuModsWorks $Mod
    $state = if ($K.Wait -and (Get-Command Get-BrowseModsText -ErrorAction SilentlyContinue)) { [string](Get-BrowseModsText $K.Wait @() $script:NuLang) } else { $works }
    if ($state) {
        $w = New-NuModsText $state 'NuMuted' 13
        $w.Margin = New-Object Windows.Thickness(0, 8, 0, 0)
        if ($K.Wait) { $brush = Get-NuResource 'NuWarn'; if ($brush) { $w.Foreground = $brush } }
        [void]$body.Children.Add($w)
    }
    $parts = @{ Card = $card; Main = $null; Bar = $null; BarText = $null }
    if ($F.Busy -and $F.BusyId -ceq $id) {
        # (While it is installed: the bar in place of the button.)
        $bar = New-Object Windows.Controls.ProgressBar
        $bs = Get-NuResource 'NuBar'
        if ($bs) { $bar.Style = $bs }
        $bar.Minimum = 0; $bar.Maximum = 100; $bar.Height = 8; $bar.MinWidth = 90
        $bar.Value = [Math]::Max(0, [Math]::Min(100, [int]$F.Pct))
        $bar.Margin = New-Object Windows.Thickness(0, 6, 10, 10)
        $said = New-NuModsText (Get-NuText 'mods.installing' @([int]$bar.Value)) 'NuMuted' 13
        $said.Margin = New-Object Windows.Thickness(0, 0, 8, 8)
        [void]$foot.Children.Add($bar); [void]$foot.Children.Add($said)
        $parts.Bar = $bar; $parts.BarText = $said
    } else {
        $parts.Main = Add-NuModsActs $foot $Mod $K $F $false
    }
    $more = New-NuModsButton (Get-NuText 'mods.details') 'NuBtnGhost' 'details' $Mod $true
    [void]$foot.Children.Add($more)
    $parts.More = $more
    $S.Tiles[$id] = $parts
    return $card
}

# A row of what Native finds in its own folders (the group Installed), also what was put there by hand.
function New-NuModsHandRow($Entry, $F) {
    $row = New-Object Windows.Controls.Border
    $rs = Get-NuResource 'NuRow'
    if ($rs) { $row.Style = $rs }
    $grid = New-Object Windows.Controls.Grid
    foreach ($wide in (New-Object Windows.GridLength(1, [Windows.GridUnitType]::Star)), [Windows.GridLength]::Auto) {
        $c = New-Object Windows.Controls.ColumnDefinition; $c.Width = $wide; [void]$grid.ColumnDefinitions.Add($c)
    }
    $row.Child = $grid
    $left = New-Object Windows.Controls.StackPanel
    $left.VerticalAlignment = 'Center'
    $name = New-NuModsText ([string]$Entry.Id) 'NuBody' 15.5
    $name.FontWeight = 'SemiBold'
    [void]$left.Children.Add($name)
    $note = if ($Entry.Pack) { 'mods.hand.pack' } elseif ($Entry.Own) { 'mods.hand.own' } elseif ($Entry.Waits -and $Entry.On) { 'mods.hand.waits' } else { '' }
    if ($note) { [void]$left.Children.Add((New-NuModsText (Get-NuText $note) 'NuMuted' 13)) }
    [void]$grid.Children.Add($left)
    if ($Entry.Pack) { return $row }
    $does = New-Object Windows.Controls.WrapPanel
    $does.VerticalAlignment = 'Center'
    $does.Margin = New-Object Windows.Thickness(12, 8, 0, 0)
    $can = -not $F.ReadOnly -and -not $F.Busy
    [void]$does.Children.Add((New-NuModsSwitch ([bool]$Entry.On) ([string]$Entry.Id) $Entry 'hand-switch' 'hand-switch' $can))
    if (-not $Entry.Own) { [void]$does.Children.Add((New-NuModsButton (Get-NuText 'mods.remove') 'NuBtn' 'hand-remove' $Entry $can)) }
    if (Get-Command Get-InstalledEntryFavKey -ErrorAction SilentlyContinue) {
        $fav = $false
        try { $fav = [bool]$F.Favs.ContainsKey([string](Get-InstalledEntryFavKey $Entry)) } catch { }
        [void]$does.Children.Add((New-NuModsStar $Entry 'hand-fav' $fav (-not $F.ReadOnly)))
    }
    [Windows.Controls.Grid]::SetColumn($does, 1)
    [void]$grid.Children.Add($does)
    return $row
}

function Show-NuModsDetail($Mod, $F) {
    $K = Get-NuModsKind $Mod $F
    $nu.NuModsDetailName.Text = [string]$Mod.Name
    $nu.NuModsDetailBy.Text = if ($Mod.Author) { Get-NuText 'mods.by' @([string]$Mod.Author) } else { '' }
    $nu.NuModsDetailWorks.Text = (@((Get-NuModsWorks $Mod), [string]$Mod.Why) | Where-Object { $_ }) -join '. '
    $nu.NuModsDetailText.Text = if ($Mod.Description) { [string]$Mod.Description } else { [string]$Mod.Summary }
    $nu.NuModsDetailNotes.Text = [string]$Mod.Notes
    $nu.NuModsDetailNotes.Visibility = if ($Mod.Notes) { 'Visible' } else { 'Collapsed' }
    $facts = @()
    $ver = if ($K.Version) { [string]$K.Version } else { [string]$Mod.Tag }
    if ($ver) { $facts += Get-NuText 'mods.version' @($ver) }
    if ($Mod.Size -and [int64]$Mod.Size -gt 0 -and (Get-Command Format-ModSize -ErrorAction SilentlyContinue)) { $facts += Get-NuText 'mods.size' @((Format-ModSize ([int64]$Mod.Size))) }
    if ($Mod.Licence) { $facts += [string]$Mod.Licence }
    if ($Mod.Needs -contains 'vise') { $facts += Get-NuText 'mods.needs.helper' }
    $nu.NuModsDetailFacts.Text = $facts -join '  |  '
    $state = @()
    if ($K.Wait -and (Get-Command Get-BrowseModsText -ErrorAction SilentlyContinue)) { $state += [string](Get-BrowseModsText $K.Wait @() $script:NuLang) }
    if ($K.Changed) { $state += Get-NuText 'mods.changed' }
    $nu.NuModsDetailState.Text = $state -join ' '
    $nu.NuModsDetailState.Visibility = if ($state.Count) { 'Visible' } else { 'Collapsed' }
    $nu.NuModsDetailActs.Children.Clear()
    $main = Add-NuModsActs $nu.NuModsDetailActs $Mod $K $F $true
    [void]$nu.NuModsDetailActs.Children.Add((New-NuModsStar $Mod 'fav' ([bool]$F.Favs.ContainsKey(([string]$Mod.Id).ToLowerInvariant())) (-not $F.ReadOnly)))
    $nu.NuModsDetailPicBox.Visibility = 'Collapsed'
    if ($Mod.Image -and (Get-Command Request-BrowseCardImage -ErrorAction SilentlyContinue)) {
        $nu.NuModsDetailPic.Source = $null
        try { Show-NuModsPicture ([string]$Mod.Image) $nu.NuModsDetailPic $nu.NuModsDetailPicBox 960 } catch { }
    }
    return $main
}

# ---- The four functions of a page -----------------------------------------------------------------------------------

function Connect-NuMods {
    $S = $script:NuModsState
    $S.Stamp = ''; $S.ChipStamp = ''; $S.Tiles = @{}; $S.Dirty = $true
    $S.Made = @{}; $S.Fill = $null; $S.Look = ''; $S.Left = $false; $S.PicsAsked = @(); $S.PicsPut = @(); $S.PicsFetched = @{}; if (-not $S.Fetch) { $S.Fetch = New-NuModsFetch }
    $S.Syncing = $true
    try {
        $nu.NuModsSearch.Text = [string]$S.Query
        $nu.NuModsSort.Items.Clear()
        foreach ($way in 'popular', 'name', 'newest') {
            $item = New-Object Windows.Controls.ComboBoxItem
            $item.Tag = $way
            $item.Content = Get-NuText "mods.sort.$way"
            [void]$nu.NuModsSort.Items.Add($item)
            if ($way -eq $S.Sort) { $nu.NuModsSort.SelectedItem = $item }
        }
    } finally { $S.Syncing = $false }
    $nu.NuModsSearch.Add_TextChanged({
            $S = $script:NuModsState
            if ($S.Syncing) { return }
            $S.Query = [string]$nu.NuModsSearch.Text
            $S.Limit = $script:NuModsState.Step
            $S.Detail = ''
            Set-NuModsSeen $nu.NuModsSearchHint (-not $S.Query)
            # (The list follows when the keys have rested for 150 ms, not at each letter.)
            if (-not (Test-NuLive)) { Request-NuModsLook; return }
            if (-not $S.Typed) {
                $S.Typed = New-Object Windows.Threading.DispatcherTimer
                $S.Typed.Interval = [TimeSpan]::FromMilliseconds(150)
                $S.Typed.Add_Tick({ $script:NuModsState.Typed.Stop(); Request-NuModsLook })
            }
            $S.Typed.Stop(); $S.Typed.Start()
        })
    $nu.NuModsSort.Add_SelectionChanged({
            $S = $script:NuModsState
            $sel = $nu.NuModsSort.SelectedItem
            if ($S.Syncing -or -not $sel -or -not $sel.Tag) { return }
            $S.Sort = [string]$sel.Tag
            $S.Limit = $script:NuModsState.Step
            Request-NuModsLook
        })
    $nu.NuModsAllToggle.Add_Click({
            if ($script:NuModsState.Syncing) { return }
            Invoke-SetNativeMods ([bool]$nu.NuModsAllToggle.IsChecked)
            Request-NuModsLook -Reread
        })
    $nu.NuModsPlainBtn.Add_Click({ Invoke-SetNativeMods $true -Plain; Request-NuModsLook -Reread })
    $nu.NuModsWrongYes.Add_Click({ Invoke-CopyWrongPlaceMods; Request-NuModsLook -Reread })
    $nu.NuModsWrongNo.Add_Click({ [void](Invoke-OldClick 'ModsWrongPlaceNo'); Request-NuModsLook })
    $nu.NuModsCancelBtn.Add_Click({ [void](Invoke-OldClick 'ModsBrowseCancelBtn'); Request-NuModsLook })
    $nu.NuModsMoreBtn.Add_Click({ $script:NuModsState.Limit = [int]$script:NuModsState.Limit + $script:NuModsState.Step; Request-NuModsLook })
    # (Today's button: it looks whether a game runs, opens the file picker with the window as its owner, and adds.)
    $nu.NuModsAddBtn.Add_Click({ [void](Invoke-OldClick 'ModsNatAddBtn'); Request-NuModsLook -Reread })
    $nu.NuModsDetailBack.Add_Click({ [void](Invoke-NuModsBack) })
    $keepTip = Get-NuText 'mods.keep'
    Set-NuHelpTip $nu.NuModsAllToggle $keepTip
    Set-NuHelpTip $nu.NuModsAllLabel $keepTip
}

# The page is left: what was found out about the mods is looked at anew when it opens again (the game may have
# switched one in its own menu meanwhile).
# Today's page Mods makes its own cards of the same list, two dozen at a time, behind this face where nobody sees them: one to two
# seconds at the first opening and again after each star and each switch. Here they are made only while they can be seen
# (Advanced > The old page Mods), and made up for when they come to be seen.
if (-not $script:NuOldCards -and (Get-Command Update-BrowseCardsList -CommandType Function -ErrorAction SilentlyContinue)) { $script:NuOldCards = ${function:Update-BrowseCardsList} }
if ($script:NuOldCards) {
    function Update-BrowseCardsList {
        $seen = $ui.ModsBrowseCardsHost
        if ((Test-NuLive) -and $seen -and -not $seen.IsVisible) {
            if (-not $script:NuModsState.OldWatched) {
                $script:NuModsState.OldWatched = $true
                $seen.Add_IsVisibleChanged({ if ($script:NuModsState.OldOwed -and $ui.ModsBrowseCardsHost.IsVisible) { $script:NuModsState.OldOwed = $false; Update-BrowseCardsList } })
            }
            $script:NuModsState.OldOwed = $true
            return
        }
        $script:NuModsState.OldOwed = $false
        & $script:NuOldCards
    }
}

function Close-NuMods {
    $script:NuModsState.Left = $true
}

# What the page goes by, for next to nothing: the files and folders behind the list by their time stamps, and today's states.
# While this is the same nothing is read and nothing is looked through. '' while there is something to wait for.
function Get-NuModsLook($F) {
    $base = Get-NuLookStamp
    if (-not $base -or -not $F -or $F.Why -or -not $F.Now -or $script:BrowseBusy) { return '' }
    $st = $F.Now.State
    $at = @()
    try { $at += [string](Get-BrowseManifestPath $st) } catch { }
    try { $at += [string](Get-ModFavouritesPath $F.Now.Place) } catch { }
    foreach ($root in [string]$st.Folder, [string]$st.Vise) { if ($root) { $at += $root, "$root\.packs", "$root\plugins", "$root\scripts" } }
    return "$base|$(@($at | ForEach-Object { Get-NuFileTime $_ }) -join '/')|$(Get-NuRef $script:BrowseCatalog)|$(Get-NuRef $script:BrowseWrongFound)|$([bool]$script:BrowseWrongDismissed)|$(Get-OldText 'ModsNatState')|$(Get-OldText 'ModsBrowseStatusText')|$(Get-OldText 'ModsNatSaid')|$(Get-OldText 'ModsWrongPlaceText')"
}

# Esc and B: from a mod's own page back to the list.
function Invoke-NuModsBack {
    $S = $script:NuModsState
    if (-not $S.Detail) { return $false }
    $was = [string]$S.Detail
    $S.Detail = ''
    $S.Dirty = $true
    Update-NuMods
    try { if ($S.Tiles.ContainsKey($was) -and $S.Tiles[$was].More) { [void]$S.Tiles[$was].More.Focus() } } catch { }
    return $true
}

function Set-NuModsSeen($Control, [bool]$Seen) {
    $want = if ($Seen) { 'Visible' } else { 'Collapsed' }
    if ($Control -and "$($Control.Visibility)" -ne $want) { $Control.Visibility = $want }
}

# Puts the tiles of $Page into the grid. A tile that was made before and still says the truth is taken as it is, the others
# are made: as many as 30 ms allow at once, the rest in pieces behind the picture, so that the window answers in between.
# $Need: a mod whose tile has to be there at once (the focus goes back to it).
function Show-NuModsTiles($Page, $F, [string]$Need = '') {
    $S = $script:NuModsState
    $S.Tiles = @{}
    $keep = New-Object 'System.Collections.Generic.HashSet[object]'
    foreach ($m in $Page) { $old = $S.Made[[string]$m.Id]; if ($old -and $old.Key -ceq (Get-NuModsTileKey $m $F) -and [object]::ReferenceEquals($old.Mod, $m)) { [void]$keep.Add($old.Parts.Card) } }
    $kids = $nu.NuModsGrid.Children
    for ($i = $kids.Count - 1; $i -ge 0; $i--) { if (-not $keep.Contains($kids[$i])) { $kids.RemoveAt($i) } }
    $must = -1
    if ($Need) { for ($i = 0; $i -lt $Page.Count; $i++) { if ([string]$Page[$i].Id -ceq $Need) { $must = $i; break } } }
    $S.Fill = @{ Page = $Page; F = $F; At = 0; Must = $must; Root = $nu.NuModsGrid }
    Step-NuModsTiles
}
# All that a tile shows, as one word.
function Get-NuModsTileKey($Mod, $F) {
    $k = Get-NuModsKind $Mod $F
    return "$($script:NuLang)|$($script:NuSmall)|$([bool]$F.ReadOnly)|$([bool]$F.Busy)|$([bool]($F.Busy -and $F.BusyId -ceq [string]$Mod.Id))|$($k.Kind)|$($k.Update)|$($k.Wait)|$([bool]$F.Favs.ContainsKey(([string]$Mod.Id).ToLowerInvariant()))"
}
function Step-NuModsTiles {
    $S = $script:NuModsState
    $w = $S.Fill
    if (-not $w -or -not [object]::ReferenceEquals($w.Root, $nu.NuModsGrid)) { return }
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $live = Test-NuLive
    $kids = $nu.NuModsGrid.Children
    while ($w.At -lt $w.Page.Count) {
        $mod = $w.Page[$w.At]
        $id = [string]$mod.Id
        $key = Get-NuModsTileKey $mod $w.F
        $old = $S.Made[$id]
        if (-not $old -or $old.Key -cne $key -or -not [object]::ReferenceEquals($old.Mod, $mod)) {
            if ($live -and $clock.ElapsedMilliseconds -ge 30 -and $w.At -gt $w.Must) { [void](Start-NuSoon { Step-NuModsTiles }); return }
            [void](New-NuModsTile $mod $w.F)
            $old = @{ Key = $key; Mod = $mod; Parts = $S.Tiles[$id] }
            $S.Made[$id] = $old
        } else { $S.Tiles[$id] = $old.Parts }
        $card = $old.Parts.Card
        if ($w.At -ge $kids.Count -or -not [object]::ReferenceEquals($kids[$w.At], $card)) {
            $was = $kids.IndexOf($card)
            if ($was -ge 0) { $kids.RemoveAt($was) }
            $kids.Insert([Math]::Min($w.At, $kids.Count), $card)
        }
        $w.At++
    }
    $S.Fill = $null
}

function Update-NuMods {
    $S = $script:NuModsState
    $S.Tick = ([int]$S.Tick + 1) % 100000
    # A look at the folders costs file reads, and what a mod is on this PC costs more (its files are compared): the
    # folders every two seconds, the mods only after something was done.
    if ($S.PicsFetched.Count) { Step-NuModsPictures }
    if ($S.Left) {
        # (Opened again: where nothing has changed meanwhile the page stands as it was left.)
        $S.Left = $false
        if (-not $S.Dirty -and $S.Look -and $S.Look -ceq (Get-NuModsLook $S.Seen)) { Set-NuHints @(@{ Pad = 'A'; Text = 'mods.hint.a' }); return }
        $S.Dirty = $true; $S.Reread = $true
    }
    if (-not $S.Dirty -and -not $S.Facts -and -not $S.WasBusy -and (($S.Tick % 4) -ne 0 -or ($S.Look -and $S.Look -ceq (Get-NuModsLook $S.Seen)))) { return }
    if ($S.Reread -and -not $S.Facts) { $S.Cache = @{}; $S.Reread = $false }
    $F = Get-NuModsFacts
    if ($S.WasBusy -and -not $F.Busy -and -not $S.Facts) { $S.Cache = @{}; $F.Status = $S.Cache }
    $S.WasBusy = [bool]$F.Busy
    $S.Dirty = $false
    $S.Seen = $F
    $S.Look = Get-NuModsLook $F
    $lang = [string]$script:NuLang

    # The switch for all mods, and what today's launcher says of it.
    $S.Syncing = $true
    try {
        if ([bool]$nu.NuModsAllToggle.IsChecked -ne [bool]$F.Loads) { $nu.NuModsAllToggle.IsChecked = [bool]$F.Loads }
        $word = Get-NuText $(if ($F.Loads) { 'mods.on' } else { 'mods.off' })
        if ("$($nu.NuModsAllToggle.Content)" -ne $word) { $nu.NuModsAllToggle.Content = $word }
    } finally { $S.Syncing = $false }
    $ready = -not $F.Why
    $canAll = [bool]($F.Now -or $S.Facts) -and $F.Why -notin 'wait', 'engine' -and -not $F.ReadOnly
    if ($nu.NuModsAllToggle.IsEnabled -ne $canAll) { $nu.NuModsAllToggle.IsEnabled = $canAll }
    $allSaid = if ($F.ReadOnly -and $ready) { Get-NuText 'mods.readonly' } else { [string]$F.AllSaid }
    if ($nu.NuModsAllSaid.Text -ne $allSaid) { $nu.NuModsAllSaid.Text = $allSaid }
    Set-NuModsSeen $nu.NuModsAllSaid ([bool]$allSaid)
    Set-NuModsSeen $nu.NuModsPlainBtn ([bool]$F.Plain -and -not $F.ReadOnly)
    Set-NuModsSeen $nu.NuModsWrongCard ([bool]$F.Wrong)
    if ($F.Wrong -and $nu.NuModsWrongText.Text -ne [string]$F.Wrong) { $nu.NuModsWrongText.Text = [string]$F.Wrong }
    if ($nu.NuModsWrongYes.IsEnabled -eq [bool]$F.ReadOnly) { $nu.NuModsWrongYes.IsEnabled = -not $F.ReadOnly }

    # What is being done now: the bar above the list, and the bar on the mod's own tile.
    Set-NuModsSeen $nu.NuModsBusyBox ([bool]$F.Busy)
    if ($F.Busy) {
        $pct = [Math]::Max(0, [Math]::Min(100, [int]$F.Pct))
        $nu.NuModsBar.IsIndeterminate = ([int]$F.Pct -lt 0)
        if ($nu.NuModsBar.Value -ne $pct) { $nu.NuModsBar.Value = $pct }
        if ($nu.NuModsBusyText.Text -ne [string]$F.BusyText) { $nu.NuModsBusyText.Text = [string]$F.BusyText }
        Set-NuModsSeen $nu.NuModsCancelBtn ([bool]$F.BusyId)
        if ($nu.NuModsCancelBtn.IsEnabled -ne [bool]$F.CanCancel) { $nu.NuModsCancelBtn.IsEnabled = [bool]$F.CanCancel }
        $tile = $S.Tiles[[string]$F.BusyId]
        if ($tile -and $tile.Bar) {
            if ($tile.Bar.Value -ne $pct) { $tile.Bar.Value = $pct; $tile.BarText.Text = Get-NuText 'mods.installing' @($pct) }
        }
    }
    $said = if ($F.Busy) { '' } else { [string]$F.Said }
    if ($nu.NuModsSaid.Text -ne $said) { $nu.NuModsSaid.Text = $said }
    Set-NuModsSeen $nu.NuModsSaid ([bool]$said)
    if ($nu.NuModsAddBtn.IsEnabled -ne ($canAll -and -not $F.Busy)) { $nu.NuModsAddBtn.IsEnabled = ($canAll -and -not $F.Busy) }

    # The search field says how many there are.
    $hint = if ($ready) { Get-NuText 'mods.search.hint' @(@($F.Mods).Count) } else { Get-NuText 'mods.search.wait' }
    if ($nu.NuModsSearchHint.Text -ne $hint) { $nu.NuModsSearchHint.Text = $hint }
    Set-NuModsSeen $nu.NuModsSearchHint (-not $nu.NuModsSearch.Text)

    # The groups, with how many each holds: built again when the list, the favourites or the language change.
    $chipStamp = "$lang|$ready|$(@($F.Mods).Count)|$($F.Updated)|$(@($F.Hand).Count)|$((@($F.Favs.Keys) | Sort-Object) -join ',')"
    if ($chipStamp -ne $S.ChipStamp) {
        $S.ChipStamp = $chipStamp
        $nu.NuModsChips.Children.Clear()
        if ($ready) {
            $style = Get-NuResource 'NuChoice'
            foreach ($g in @($S.Groups)) {
                $n = Get-NuModsCount $F $g
                if (-not $n -and $g -notin 'all', 'installed', $S.Group) { continue }
                $chip = New-Object Windows.Controls.RadioButton
                if ($style) { $chip.Style = $style }
                $chip.GroupName = 'NuModsGroup'
                $chip.Tag = $g
                $chip.Content = Get-NuText "mods.group.$g" @($n)
                $chip.IsChecked = ($g -eq $S.Group)
                $chip.Margin = New-Object Windows.Thickness(0, 0, 8, 8)
                [Windows.Automation.AutomationProperties]::SetName($chip, [string]$chip.Content)
                $chip.Add_Click({ param($chosen, $e)
                        $script:NuModsState.Group = [string]$chosen.Tag
                        $script:NuModsState.Limit = $script:NuModsState.Step
                        $script:NuModsState.Detail = ''
                        Request-NuModsLook
                    })
                [void]$nu.NuModsChips.Children.Add($chip)
            }
        }
    }

    # The list. Its stamp holds all that a tile shows, so that it is built again only when something changed.
    $shown = @()
    if ($ready) { $shown = @(Select-NuMods $F $S.Group $S.Query $S.Sort) }
    $total = $shown.Count
    $page = @($shown | Select-Object -First ([int]$S.Limit))
    $hand = @(if ($ready -and $S.Group -eq 'installed') { $F.Hand })
    $parts = @($lang, [bool]$script:NuSmall, $F.Why, $S.Group, $S.Query, $S.Sort, $S.Limit, $S.Detail, $F.ReadOnly, $F.Busy, $F.BusyId, $total)
    $parts += @($page | ForEach-Object { $k = Get-NuModsKind $_ $F; "$($_.Id)=$($k.Kind)$([int]$k.Update)$($k.Wait)$([int]$k.Video)$([int]$F.Favs.ContainsKey(([string]$_.Id).ToLowerInvariant()))" })
    $parts += @($hand | ForEach-Object { "$($_.Kind)/$($_.Id)=$([int][bool]$_.On)$([int][bool]$_.Waits)" })
    $stamp = $parts -join '|'
    if ($stamp -ne $S.Stamp) {
        $S.Stamp = $stamp
        # (Where the focus was, so that it is there again after the tiles are built anew.)
        $at = $null
        # (PowerShell takes $f and $F for one name: the element with the focus has a name of its own.)
        try { $held = [Windows.Input.Keyboard]::FocusedElement; if ($held -and $held.Tag -is [hashtable] -and $held.Tag.What) { $at = @{ Id = [string]$held.Tag.What.Id; Details = ("$($held.Tag.Do)" -eq 'details') } } } catch { }
        $nu.NuModsHand.Children.Clear()
        $cols = if ($script:NuSmall) { 3 } else { 4 }
        if ($nu.NuModsGrid.Columns -ne $cols) { $nu.NuModsGrid.Columns = $cols }
        Show-NuModsTiles $page $F $(if ($at) { [string]$at.Id } else { '' })
        foreach ($e in $hand) { [void]$nu.NuModsHand.Children.Add((New-NuModsHandRow $e $F)) }
        $empty = ''
        if ($F.Why -in 'wait', 'loading', 'engine') { $empty = Get-NuText "mods.$($F.Why)" }
        elseif ($F.Why) { $empty = [string]$F.Why }
        elseif ($S.Group -eq 'installed') { if (-not $hand.Count) { $empty = Get-NuText 'mods.none.installed' } }
        elseif (-not $total) { $empty = Get-NuText $(if ($S.Group -eq 'favs' -and -not $S.Query) { 'mods.none.favs' } else { 'mods.none' }) }
        $nu.NuModsEmpty.Text = [string]$empty
        Set-NuModsSeen $nu.NuModsEmpty ([bool]$empty)
        Set-NuModsSeen $nu.NuModsMoreBtn ($total -gt $page.Count)
        if ($total -gt $page.Count) { $nu.NuModsMoreBtn.Content = Get-NuText 'mods.more' @($page.Count, $total) }
        # A mod's own page, over the list.
        $mod = $null
        if ($S.Detail) { foreach ($m in @($F.Mods)) { if ([string]$m.Id -ceq [string]$S.Detail) { $mod = $m; break } } }
        if ($S.Detail -and -not $mod) { $S.Detail = '' }
        Set-NuModsSeen $nu.NuModsDetail ([bool]$mod)
        Set-NuModsSeen $nu.NuModsScroll (-not $mod)
        if ($nu.NuModsFoot) { Set-NuModsSeen $nu.NuModsFoot (-not $mod) }
        if ($mod) {
            $main = Show-NuModsDetail $mod $F
            try { if ($main -and $main.IsEnabled) { [void]$main.Focus() } else { [void]$nu.NuModsDetailBack.Focus() } } catch { }
        } elseif ($at -and $S.Tiles.ContainsKey($at.Id)) {
            $t = $S.Tiles[$at.Id]
            try { if ($at.Details -or -not $t.Main -or -not $t.Main.IsEnabled) { [void]$t.More.Focus() } else { [void]$t.Main.Focus() } } catch { }
        }
    }
    Set-NuHints @(@{ Pad = 'A'; Text = 'mods.hint.a' })
}

# ---- Its test and its pictures --------------------------------------------------------------------------------------

# Mods made up for a test or a picture: the shape of today's list, none of its names.
function Get-NuModsSample {
    $mods = @()
    $i = 0
    foreach ($row in @('clear-map', 'Clearer Map', 'menus', 'Bigger icons and sharper roads on the map.'), @('soft-nights', 'Softer Nights', 'graphics', 'Nights stay dark, but you can still see the path.'),
        @('far-view', 'Sharper Far View', 'graphics', 'Hills and buildings far away keep their detail.'), @('big-subs', 'Bigger Subtitles', 'menus', 'Larger text with a dark band behind it.'),
        @('quiet-menus', 'Quiet Menus', 'audio', 'Lowers menu sounds and the music between sessions.'), @('calm-camera', 'Calm Camera', 'gameplay', 'Less camera shake when running and riding.')) {
        $mods += [pscustomobject]@{
            Id = $row[0]; Name = $row[1]; NameLower = $row[1].ToLowerInvariant(); Author = 'somebody'; Summary = $row[3]; Description = $row[3]; Category = $row[2]
            Source = @{ Type = 'github'; Url = '' }; Tag = 'v1'; Size = [int64]1048576; Needs = @(); Install = @(); Works = 'tested'; Why = ''; Notes = ''; Image = ''; Licence = ''
            SearchText = "$($row[1]) $($row[3]) $($row[2]) $($row[0])".ToLowerInvariant(); PopSortKey = ('{0:D3}' -f $i); NewestSortKey = ('{0:D3}' -f $i)
        }
        $i++
    }
    return @{
        Why = ''; Mods = $mods; Updated = 'sample'; Now = $null; Manifest = $null; Favs = @{ 'far-view' = $true }
        Hand = @('Clearer Map', 'Softer Nights' | ForEach-Object { [pscustomobject]@{ Id = $_; On = ($_ -eq 'Clearer Map'); Pack = $false; Own = $false; Waits = $false } })
        Status = @{
            'clear-map'   = @{ Kind = 'on'; Update = $false; Wait = ''; Video = $false; Changed = $false; Version = 'v1' }
            'soft-nights' = @{ Kind = 'off'; Update = $false; Wait = ''; Video = $false; Changed = $false; Version = 'v1' }
        }
        Loads = $true; AllSaid = ''; Plain = $false; ReadOnly = $false
        Busy = $false; BusyId = ''; Pct = -1; BusyText = ''; CanCancel = $false; Said = ''; Wrong = ''
    }
}

function Get-NuModsShots {
    return @(
        @{ Name = 'list'; Set = { $script:NuModsState.Facts = Get-NuModsSample; $script:NuModsState.Dirty = $true } },
        @{ Name = 'installing'; Set = { $f = Get-NuModsSample; $f.Busy = $true; $f.BusyId = 'calm-camera'; $f.Pct = 60; $f.BusyText = 'Calm Camera'; $f.CanCancel = $true; $script:NuModsState.Facts = $f; $script:NuModsState.Dirty = $true } },
        @{ Name = 'details'; Set = { $script:NuModsState.Facts = Get-NuModsSample; $script:NuModsState.Detail = 'far-view'; $script:NuModsState.Dirty = $true } },
        @{ Name = 'waiting'; Set = { $f = Get-NuModsSample; $f.Why = 'loading'; $f.Mods = @(); $script:NuModsState.Facts = $f; $script:NuModsState.Dirty = $true } }
    )
}

function Test-NuMods([scriptblock]$check) {
    $S = $script:NuModsState
    $was = @{}
    foreach ($k in @($S.Keys)) { $was[$k] = $S[$k] }
    $press = { param($el) $el.RaiseEvent((New-Object Windows.RoutedEventArgs -ArgumentList ([Windows.Controls.Primitives.ButtonBase]::ClickEvent))) }
    try {
        $names = 'NuModsRoot', 'NuModsSearch', 'NuModsSearchHint', 'NuModsChips', 'NuModsAllToggle', 'NuModsAllSaid', 'NuModsPlainBtn', 'NuModsWrongCard', 'NuModsWrongText', 'NuModsWrongYes',
            'NuModsWrongNo', 'NuModsBusyBox', 'NuModsBar', 'NuModsBusyText', 'NuModsCancelBtn', 'NuModsSaid', 'NuModsScroll', 'NuModsEmpty', 'NuModsGrid', 'NuModsHand', 'NuModsMoreBtn',
            'NuModsAddBtn', 'NuModsSort', 'NuModsDetail', 'NuModsDetailBack', 'NuModsDetailName', 'NuModsDetailActs', 'NuModsDetailPic', 'NuModsDetailPicBox'
        $lack = @($names | Where-Object { -not $nu[$_] })
        & $check (-not $lack.Count) "page Mods: built, with every control it wires ($($lack -join ', '))"

        # Nothing read yet: a calm line, no tile, nothing thrown.
        $S.Facts = @{ Why = 'wait'; Mods = @(); Updated = ''; Now = $null; Manifest = $null; Status = @{}; Favs = @{}; Hand = @(); Loads = $false; AllSaid = ''; Plain = $false; ReadOnly = $false; Busy = $false; BusyId = ''; Pct = -1; BusyText = ''; CanCancel = $false; Said = ''; Wrong = '' }
        $S.Dirty = $true; $S.Stamp = ''; $S.ChipStamp = ''
        $threw = ''
        try { Update-NuMods } catch { $threw = $_.Exception.Message }
        & $check (-not $threw -and $nu.NuModsGrid.Children.Count -eq 0 -and $nu.NuModsEmpty.Visibility -eq 'Visible' -and $nu.NuModsEmpty.Text -ceq (Get-NuText 'mods.wait') -and -not $nu.NuModsAllToggle.IsEnabled) "page Mods: before anything is read it waits calmly ($threw)"

        # Six made-up mods: a tile each, the groups with their numbers, the switches as the facts say.
        $S.Facts = Get-NuModsSample; $S.Group = 'all'; $S.Query = ''; $S.Detail = ''; $S.Limit = $script:NuModsState.Step; $S.Dirty = $true
        Update-NuMods
        $tiles = $nu.NuModsGrid.Children.Count
        $chips = @($nu.NuModsChips.Children | ForEach-Object { "$($_.Content)" })
        & $check ($tiles -eq 6 -and $chips -contains (Get-NuText 'mods.group.all' @(6)) -and $chips -contains (Get-NuText 'mods.group.favs' @(1)) -and $chips -contains (Get-NuText 'mods.group.graphics' @(2)) -and $nu.NuModsEmpty.Visibility -ne 'Visible') "page Mods: six mods give six tiles and the groups with their numbers ($tiles; $($chips -join ', '))"
        $on = $S.Tiles['clear-map'].Main; $off = $S.Tiles['soft-nights'].Main; $new = $S.Tiles['far-view'].Main
        & $check ($on -is [Windows.Controls.Primitives.ToggleButton] -and $on.IsChecked -and $off -is [Windows.Controls.Primitives.ToggleButton] -and -not $off.IsChecked -and $new -is [Windows.Controls.Button] -and "$($new.Content)" -ceq (Get-NuText 'mods.install')) 'page Mods: an installed mod has its switch, on or off as it is, another one has Install'
        & $check ($nu.NuModsSearchHint.Text -ceq (Get-NuText 'mods.search.hint' @(6)) -and [bool]$nu.NuModsAllToggle.IsChecked -and $nu.NuModsAllToggle.IsEnabled) 'page Mods: the search says how many mods there are, and the switch for all is on as the facts say'

        # A second look changes nothing.
        $first = $nu.NuModsGrid.Children[0]
        Update-NuMods; $S.Dirty = $true; Update-NuMods
        & $check ([object]::ReferenceEquals($first, $nu.NuModsGrid.Children[0])) 'page Mods: a second look builds no tile again'

        # Each button calls today's function for it.
        $told = @{ Calls = @() }
        & {
            function Start-BrowseModInstall($Mod, [switch]$IsUpdate) { $told.Calls += "install:$($Mod.Id):$([bool]$IsUpdate)" }
            function Invoke-BrowseModToggle($Mod, [bool]$WantOn) { $told.Calls += "toggle:$($Mod.Id):$WantOn" }
            function Invoke-BrowseModRemove($Mod) { $told.Calls += "remove:$($Mod.Id)" }
            function Invoke-ToggleModFavourite([string]$FavKey) { $told.Calls += "fav:$FavKey" }
            function Invoke-SetNativeMods([bool]$WantOn, [switch]$Plain) { $told.Calls += "all:${WantOn}:$([bool]$Plain)" }
            function Invoke-CopyWrongPlaceMods { $told.Calls += 'wrong' }
            function Invoke-OldClick([string]$Name) { $told.Calls += "old:$Name"; return $true }
            & $press $S.Tiles['far-view'].Main
            $sw = $S.Tiles['clear-map'].Main; $sw.IsChecked = $false; & $press $sw
            $sw = $S.Tiles['soft-nights'].Main; $sw.IsChecked = $true; & $press $sw
            Invoke-NuModsAct 'fav' (Find-NuMod 'big-subs')
            $nu.NuModsAllToggle.IsChecked = $false; & $press $nu.NuModsAllToggle
            & $press $nu.NuModsPlainBtn
            & $press $nu.NuModsWrongYes
            & $press $nu.NuModsWrongNo
            & $press $nu.NuModsCancelBtn
            & $press $nu.NuModsAddBtn
            # Remove asks first; the first answer removes.
            Invoke-NuModsAct 'remove' (Find-NuMod 'clear-map')
            $asked = [bool]$script:NuState.Ask
            $told.Asked = $asked
            if ($asked) { Complete-NuAsk 0 }
        }
        $want = 'install:far-view:False', 'toggle:clear-map:False', 'toggle:soft-nights:True', 'fav:big-subs', 'all:False:False', 'all:True:True', 'wrong', 'old:ModsWrongPlaceNo', 'old:ModsBrowseCancelBtn', 'old:ModsNatAddBtn', 'remove:clear-map'
        $missed = @($want | Where-Object { $told.Calls -notcontains $_ })
        & $check (-not $missed.Count -and $told.Asked) "page Mods: install, switch, favourite, all mods, the folder, move over, not now, cancel, add and remove each call today's function, remove after a question ($($missed -join ', '))"

        # Search and groups.
        $S.Facts = Get-NuModsSample; $S.Query = 'camera'; $S.Dirty = $true; Update-NuMods
        $found = $nu.NuModsGrid.Children.Count
        $S.Query = 'no such words'; $S.Dirty = $true; Update-NuMods
        $none = ($nu.NuModsGrid.Children.Count -eq 0 -and $nu.NuModsEmpty.Text -ceq (Get-NuText 'mods.none'))
        $S.Query = ''; $S.Group = 'favs'; $S.Dirty = $true; Update-NuMods
        $favs = $nu.NuModsGrid.Children.Count
        $S.Facts.Hand = @(); $S.Group = 'installed'; $S.Dirty = $true; Update-NuMods
        $inst = ($nu.NuModsGrid.Children.Count -eq 0 -and $nu.NuModsEmpty.Text -ceq (Get-NuText 'mods.none.installed'))
        & $check ($found -eq 1 -and $none -and $favs -eq 1 -and $inst) "page Mods: the search finds by words, says when nothing fits, and the groups Favourites and Installed show theirs ($found $none $favs $inst)"

        # Installing: the bar on the mod's tile and above the list, with Cancel.
        $f = Get-NuModsSample; $f.Busy = $true; $f.BusyId = 'calm-camera'; $f.Pct = 60; $f.CanCancel = $true
        $S.Facts = $f; $S.Group = 'all'; $S.Dirty = $true; Update-NuMods
        $t = $S.Tiles['calm-camera']
        & $check ($t.Bar -and $t.Bar.Value -eq 60 -and $t.BarText.Text -ceq (Get-NuText 'mods.installing' @(60)) -and $nu.NuModsBusyBox.Visibility -eq 'Visible' -and $nu.NuModsCancelBtn.IsEnabled -and -not $S.Tiles['far-view'].Main.IsEnabled) 'page Mods: while a mod is installed its tile shows the bar and the percent, Cancel is there, and nothing else can be started'

        # A mod's own page, and back.
        $S.Facts = Get-NuModsSample; $S.Detail = 'far-view'; $S.Dirty = $true; Update-NuMods
        $open = ($nu.NuModsDetail.Visibility -eq 'Visible' -and $nu.NuModsDetailName.Text -ceq 'Sharper Far View' -and $nu.NuModsDetailActs.Children.Count -ge 2)
        $back = Invoke-NuModsBack
        & $check ($open -and $back -and $nu.NuModsDetail.Visibility -ne 'Visible' -and -not (Invoke-NuModsBack)) "page Mods: Details opens the mod's own page, Back closes it, and Back on the list is not ours ($open $back)"

        # Read-only: nothing can be pressed that changes something.
        $f = Get-NuModsSample; $f.ReadOnly = $true
        $S.Facts = $f; $S.Dirty = $true; Update-NuMods
        & $check (-not $S.Tiles['far-view'].Main.IsEnabled -and -not $S.Tiles['clear-map'].Main.IsEnabled -and -not $nu.NuModsAllToggle.IsEnabled -and -not $nu.NuModsAddBtn.IsEnabled -and $nu.NuModsAllSaid.Text -ceq (Get-NuText 'mods.readonly')) 'page Mods: where nothing can be written no button that changes something can be pressed, and the page says why'
    } finally {
        foreach ($k in @($was.Keys)) { $S[$k] = $was[$k] }
        $S.Stamp = ''; $S.ChipStamp = ''; $S.Dirty = $true
    }
}
