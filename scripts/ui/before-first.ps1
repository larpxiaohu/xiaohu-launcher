# The new face of the Xiaohu launcher: what a new download sees on the page "Before you play". Loaded by
# scripts\ui\before-play.ps1, whose page it is a part of. ASCII only. Rules: scripts\tests\ui\CONTRACT.md.
#
# Three steps in this order: prepare the shaders, Tune my PC, play. Who sees them, their states, their words and what
# their buttons start is scripts\first-run.ps1's; here they are only drawn. "Get the world ready" is no step of a first
# start: it stands below them as an extra, and nobody has ticked it. Who has played before never comes here.

Add-NuEnglish @{
    'before.first.extra' = 'Extra, if you like. Your first game does not need it.'
}

# ---- On which drive it lies ------------------------------------------------------------------------------------------
# The line and the button of a part, 'Shaders' or 'World'. What they say, and the question behind the button, are
# scripts\ui\files-place.ps1's; without it neither is shown.

function Get-NuBeforePlaceXaml([string]$Part) {
    return @"
                <StackPanel x:Name="NuBefore${Part}Place" Margin="0,6,0,0" Visibility="Collapsed">
                  <TextBlock x:Name="NuBefore${Part}PlaceText" Style="{StaticResource NuMuted}" FontSize="13.5"/>
                  <Button x:Name="NuBefore${Part}PlaceBtn" Style="{StaticResource NuBtnGhost}" FontSize="13.5" MinHeight="28" Margin="-1,0,0,0" Padding="0,2" HorizontalAlignment="Left"/>
                </StackPanel>
"@
}

function Get-NuBeforePlaces {
    if (-not (Get-Command Get-NuPlaces -ErrorAction SilentlyContinue)) { return $null }
    try { return (Get-NuPlaces) } catch { return $null }
}

function Get-NuBeforePlaceStamp($Places) {
    if (-not $Places) { return '' }
    return (@('Shaders', 'World' | ForEach-Object { $p = $Places[$_]; if ($p) { "$($p.Line)~$($p.Button)~$($p.CanChange)~$($p.Why)" } }) -join '^')
}

function Update-NuBeforePlace([string]$Part, $Places) {
    $p = if ($Places) { $Places[$Part] } else { $null }
    Set-NuBeforeSeen "NuBefore${Part}Place" ([bool]($p -and $p.Line))
    if (-not $p -or -not $p.Line) { return }
    $nu["NuBefore${Part}PlaceText"].Text = (@($p.Line, $(if (-not $p.CanChange) { $p.Why })) | Where-Object { $_ }) -join ' '
    $b = $nu["NuBefore${Part}PlaceBtn"]
    $b.Content = [string]$p.Button
    Set-NuBeforeSeen "NuBefore${Part}PlaceBtn" ([bool]($p.CanChange -and $p.Button))
    [Windows.Automation.AutomationProperties]::SetName($b, "$($p.Button): $($p.Line)")
}

function Connect-NuBeforePlaces {
    $nu.NuBeforeShadersPlaceBtn.Add_Click({ Show-NuPlaceAsk 'shaders' })
    $nu.NuBeforeWorldPlaceBtn.Add_Click({ Show-NuPlaceAsk 'world' })
}

# ---- The steps -------------------------------------------------------------------------------------------------------

function Get-NuBeforeFirstXaml {
    $steps = foreach ($i in 1, 2, 3) {
        @"
          <Border x:Name="NuBeforeStep$i" Style="{StaticResource NuCard}" Padding="20,14">
            <DockPanel LastChildFill="True">
              <WrapPanel x:Name="NuBeforeStep${i}Row" DockPanel.Dock="Bottom" Margin="0,10,0,0">
                <Button x:Name="NuBeforeStep${i}Btn" Style="{StaticResource NuBtn}" Padding="20,8" Margin="0,0,8,0"/>
                <Button x:Name="NuBeforeStep${i}Btn2" Style="{StaticResource NuBtnGhost}" Padding="12,8"/>
              </WrapPanel>
              <StackPanel>
                <DockPanel>
                  <Border DockPanel.Dock="Left" Width="34" Height="34" CornerRadius="17" Background="{StaticResource NuChosen}" BorderBrush="{StaticResource NuAccent}" BorderThickness="1.5" VerticalAlignment="Top" Margin="0,0,12,0">
                    <TextBlock x:Name="NuBeforeStep${i}No" Style="{StaticResource NuBody}" FontWeight="Bold" Foreground="{StaticResource NuAccentLight}" HorizontalAlignment="Center" VerticalAlignment="Center" Text="$i"/>
                  </Border>
                  <StackPanel>
                    <TextBlock x:Name="NuBeforeStep${i}Title" Style="{StaticResource NuH2}"/>
                    <TextBlock x:Name="NuBeforeStep${i}State" Style="{StaticResource NuCaps}" FontSize="12.5"/>
                  </StackPanel>
                </DockPanel>
                <TextBlock x:Name="NuBeforeStep${i}Text" Style="{StaticResource NuMuted}" Margin="0,8,0,0"/>
                <ProgressBar x:Name="NuBeforeStep${i}Bar" Style="{StaticResource NuBar}" Minimum="0" Maximum="100" Margin="0,12,0,0" Visibility="Collapsed"/>
                <TextBlock x:Name="NuBeforeStep${i}How" Style="{StaticResource NuMuted}" FontSize="13.5" Margin="0,6,0,0" Visibility="Collapsed"/>
$(if ($i -eq 1) { Get-NuBeforePlaceXaml 'Shaders' })
              </StackPanel>
            </DockPanel>
          </Border>
"@
    }
    return @"
      <StackPanel x:Name="NuBeforeFirst" Visibility="Collapsed">
        <UniformGrid x:Name="NuBeforeSteps" Columns="3" Margin="0,0,-16,0">
$($steps -join "`n")
        </UniformGrid>
        <DockPanel Margin="0,8,0,4">
          <Button x:Name="NuBeforeFirstClose" DockPanel.Dock="Right" Style="{StaticResource NuBtnGhost}" Margin="0,0,-17,0" VerticalAlignment="Center"/>
          <TextBlock x:Name="NuBeforeFirstExtra" Style="{StaticResource NuCaps}" VerticalAlignment="Center" Text="@@before.first.extra@@"/>
        </DockPanel>
      </StackPanel>
"@
}

# What first-run.ps1 says of the steps, while they are open; else $null.
function Get-NuBeforeFirst {
    if (-not $script:First -or -not (Get-Command Get-FirstRunPage -ErrorAction SilentlyContinue)) { return $null }
    return (Get-FirstRunPage)
}

# All of it as one line: the controls are left alone while it is the same.
function Get-NuBeforeFirstStamp($First) {
    if (-not $First) { return '' }
    return (@($First.Title) + @($First.Steps | ForEach-Object { "$($_.Word)~$($_.State)~$($_.Text)~$($_.How)~$($_.Bar)~$($_.Btn)~$($_.Btn2)~$($_.On)~$($_.On2)~$($_.Main)" })) -join '^'
}

# The button to press next: where the focus rests.
function Get-NuBeforeFocus {
    if (-not (Get-NuBeforeFacts).First) { return $nu.NuBeforeFocus }
    if ("$($nu.NuBeforeNoGame.Visibility)" -eq 'Visible') { return $nu.NuBeforeFolderBtn }
    $any = $null
    foreach ($i in 1, 2, 3) { foreach ($b in $nu["NuBeforeStep${i}Btn"], $nu["NuBeforeStep${i}Btn2"]) {
            if ("$($b.Visibility)" -ne 'Visible' -or -not $b.IsEnabled) { continue }
            if ([object]::ReferenceEquals($b.Style, (Get-NuResource 'NuBtnAccent'))) { return $b }
            if (-not $any) { $any = $b }
        } }
    if ($any) { return $any }
    return $nu.NuBeforeFirstClose
}

# $On: the page shows the steps. Called at the end of Update-NuBefore, when something has changed.
function Update-NuBeforeFirst($First, [bool]$On, [bool]$Extra) {
    Set-NuBeforeSeen 'NuBeforeFirst' $On
    if (-not $On) { return }
    $nu.NuBeforeTitle.Text = [string]$First.Title
    $nu.NuBeforeSub.Text = [string]$First.About
    Set-NuBeforeSeen 'NuBeforeSub' ([bool]$First.About)
    $nu.NuBeforeFirstClose.Content = [string]$First.Close
    Set-NuBeforeSeen 'NuBeforeFirstExtra' $Extra
    $small = [bool]$script:NuSmall
    $nu.NuBeforeSteps.Columns = $(if ($small) { 1 } else { 3 })
    $i = 0
    foreach ($v in @($First.Steps)) {
        $i++
        $nu["NuBeforeStep$i"].Margin = New-Object Windows.Thickness(0, 0, 16, $(if ($small) { 12 } else { 0 }))
        $nu["NuBeforeStep$i"].Style = Get-NuResource $(if ($v.Main -or $v.Word -eq 'work') { 'NuCardChosen' } else { 'NuCard' })
        $nu["NuBeforeStep${i}No"].Text = $(if ($v.Word -eq 'done') { [string][char]0x2713 } else { "$i" })
        $nu["NuBeforeStep${i}Title"].Text = [string]$v.Title
        $nu["NuBeforeStep${i}State"].Text = [string]$v.State
        $nu["NuBeforeStep${i}State"].Foreground = Get-NuResource $(switch ([string]$v.Word) { 'done' { 'NuOk' } 'work' { 'NuAccentLight' } 'fail' { 'NuWarn' } default { 'NuTextMuted' } })
        Set-NuBeforeSeen "NuBeforeStep${i}State" ([bool]$v.State)
        $nu["NuBeforeStep${i}Text"].Text = [string]$v.Text
        Set-NuBeforeSeen "NuBeforeStep${i}Bar" ($v.Bar -ge 0)
        if ($v.Bar -ge 0) { $nu["NuBeforeStep${i}Bar"].Value = [double]$v.Bar }
        $nu["NuBeforeStep${i}How"].Text = [string]$v.How
        Set-NuBeforeSeen "NuBeforeStep${i}How" ([bool]$v.How)
        $b = $nu["NuBeforeStep${i}Btn"]; $q = $nu["NuBeforeStep${i}Btn2"]
        $b.Style = Get-NuResource $(if ($v.Main) { 'NuBtnAccent' } else { 'NuBtn' })
        $b.Content = [string]$v.Btn; $b.Tag = [string]$v.Do; $b.IsEnabled = [bool]$v.On
        $q.Content = [string]$v.Btn2; $q.Tag = [string]$v.Do2; $q.IsEnabled = [bool]$v.On2
        Set-NuBeforeSeen "NuBeforeStep${i}Btn" ([bool]$v.Do)
        Set-NuBeforeSeen "NuBeforeStep${i}Btn2" ([bool]$v.Do2)
        $q.Margin = New-Object Windows.Thickness($(if ($v.Do) { 0 } else { -13 }), 0, 0, 0)   # (alone: its word stands in line with the text)
        Set-NuBeforeSeen "NuBeforeStep${i}Row" ([bool]($v.Do -or $v.Do2))
        foreach ($x in $b, $q) { [Windows.Automation.AutomationProperties]::SetName($x, "$($v.Title): $($x.Content)") }
        [Windows.Automation.AutomationProperties]::SetName($nu["NuBeforeStep${i}Bar"], [string]$v.Title)
    }
    # (The button that was just pressed may be gone: then the next one has the focus, and not the window's edge.)
    if ((Get-NuPage) -eq 'Before') {
        $at = [Windows.Input.Keyboard]::FocusedElement
        if (-not ($at -is [Windows.UIElement]) -or -not $at.IsVisible -or -not $at.IsEnabled) { try { [void](Get-NuBeforeFocus).Focus() } catch { } }
    }
}

# A button of a step. Play: the steps are through, and the page does what is ticked below them, then the game.
function Invoke-NuBeforeFirst([string]$Do) {
    if (-not (Test-NuReadable)) { return }
    $s = $script:NuBeforeState
    if ($Do -ne 'play') { Invoke-FirstRun $Do; $s.Stamp = ''; Update-NuBefore; return }
    $world = [bool](Get-NuBeforeChoice (Get-NuBeforeFacts)).World
    Invoke-FirstRun 'play'
    if ($script:First) { return }   # (a step still runs)
    $s.Read = $null; $s.Tune = $false
    if ($world) { $s.World = $true; Start-NuBeforeWork } else { Show-NuPage 'Play'; Start-Game }
}

function Connect-NuBeforeFirst {
    foreach ($i in 1, 2, 3) { foreach ($b in $nu["NuBeforeStep${i}Btn"], $nu["NuBeforeStep${i}Btn2"]) { $b.Add_Click({ param($x, $e) Invoke-NuBeforeFirst ([string]$x.Tag) }) } }
    $nu.NuBeforeFirstClose.Add_Click({ Close-FirstRun; $script:NuBeforeState.Read = $null; Show-NuPage 'Play' })
}

# ---- Pictures and the self-test --------------------------------------------------------------------------------------

# The steps of a made-up new player, for a run without first-run.ps1 (the quick check's).
function New-NuBeforeFirstSample {
    return @{ Title = 'Three'; About = 'about'; Close = 'not now'; Steps = @(
            @{ Title = 'one'; Word = 'work'; State = 'RUNNING'; Text = 'compiling'; How = '41 %'; Bar = 41.0; Do = ''; Btn = ''; Do2 = 'stop'; Btn2 = 'stop'; On = $false; On2 = $true; Main = $false },
            @{ Title = 'two'; Word = 'later'; State = 'LATER'; Text = 'a save first'; How = ''; Bar = -1; Do = ''; Btn = ''; Do2 = 'skip2'; Btn2 = 'skip'; On = $false; On2 = $false; Main = $false },
            @{ Title = 'three'; Word = 'todo'; State = ''; Text = 'play'; How = ''; Bar = -1; Do = 'play'; Btn = 'Play'; Do2 = ''; Btn2 = ''; On = $true; On2 = $true; Main = $true }) }
}

function Get-NuBeforeFirstShots {
    if (-not (Get-Command Get-FirstRunSample -ErrorAction SilentlyContinue)) { return }
    foreach ($n in 'begin', 'no-game', 'shaders-work', 'shaders-stopped', 'shaders-failed', 'shaders-skipped', 'shaders-done', 'tune-ready', 'tune-work', 'tune-done', 'tune-failed', 'tune-unsure', 'tune-skipped') {
        $set = [scriptblock]::Create("Close-NuBefore; `$now = Get-FirstRunSample '$n'; `$with = @{}; if ('$n' -eq 'no-game') { `$now.Game = `$false; `$with.GameDir = '' }; `$with.First = Get-FirstRunPage `$now; if (Get-Command New-NuPlacesSample -ErrorAction SilentlyContinue) { `$with.Places = New-NuPlacesSample }; `$script:NuBeforeState.Facts = New-NuBeforeSample `$with")
        @{ Name = "first-$n"; Set = $set }
    }
}

function Test-NuBeforeFirst([scriptblock]$check, [scriptblock]$click, [scriptblock]$seen) {
    $s = $script:NuBeforeState
    $wasFirst = $script:First
    try {
        $first = New-NuBeforeFirstSample
        Close-NuBefore; $s.Facts = New-NuBeforeSample @{ First = $first; TuneWay = $true }; Update-NuBefore
        & $check ((& $seen 'NuBeforeFirst') -and $nu.NuBeforeStep1Title.Text -ceq 'one' -and $nu.NuBeforeStep2Title.Text -ceq 'two' -and $nu.NuBeforeStep3Title.Text -ceq 'three' -and $nu.NuBeforeTitle.Text -ceq 'Three') 'page Before: a new download sees its three steps'
        & $check (-not (& $seen 'NuBeforeGoRow') -and -not (& $seen 'NuBeforeTune') -and -not (& $seen 'NuBeforeAlso') -and -not (& $seen 'NuBeforeGoSub')) 'page Before: and not the big button, the second tune or the line about the first start beside them'
        & $check ((& $seen 'NuBeforeWorld') -and -not $nu.NuBeforeWorldTick.IsChecked -and -not (& $seen 'NuBeforeWorldMore') -and (& $seen 'NuBeforeFirstExtra')) 'page Before: the world is an extra below them, not ticked, also on 8 cores'
        & $check ((& $seen 'NuBeforeStep1Bar') -and $nu.NuBeforeStep1Bar.Value -eq 41 -and -not (& $seen 'NuBeforeStep1Btn') -and (& $seen 'NuBeforeStep1Btn2') -and -not (& $seen 'NuBeforeStep2Bar') -and -not $nu.NuBeforeStep2Btn2.IsEnabled) 'page Before: a step at work has its bar and its Stop'
        & $check ([object]::ReferenceEquals((Get-NuBeforeFocus), $nu.NuBeforeStep3Btn) -and (Test-NuBeforeDue)) 'page Before: the focus rests on the step to do next, and Play leads here while they are open'
        $n = $s.Applied; Update-NuBefore
        & $check ($s.Applied -eq $n) 'page Before: a refresh with nothing new leaves the steps alone'
        $s.Facts.GameDir = ''; $s.Stamp = ''; Update-NuBefore
        & $check ((& $seen 'NuBeforeNoGame') -and (& $seen 'NuBeforeFirst') -and -not (& $seen 'NuBeforeAskPanel') -and [object]::ReferenceEquals((Get-NuBeforeFocus), $nu.NuBeforeFolderBtn)) 'page Before: without the game its folder comes before the steps'
        # Who has played before has the page as it is.
        Close-NuBefore; $s.Facts = New-NuBeforeSample @{ TuneWay = $true }; Update-NuBefore
        & $check (-not (& $seen 'NuBeforeFirst') -and (& $seen 'NuBeforeGoRow') -and (& $seen 'NuBeforeTune') -and (& $seen 'NuBeforeWorldMore') -and -not $nu.NuBeforeWorldTick.IsChecked -and $nu.NuBeforeTitle.Text -ceq (Get-NuText 'before.title')) 'page Before: who has played before has it without the steps, as it was'
        # Where it lies: the line and the button, in step 1 and on the world's card.
        $places = @{ Shaders = @{ Line = 'Saved on C: (90 GB free)'; Button = 'Change drive'; CanChange = $true; Why = '' }; World = @{ Line = 'Saved on D: (212 GB free)'; Button = 'Change drive'; CanChange = $false; Why = 'why not' } }
        Close-NuBefore; $s.Facts = New-NuBeforeSample @{ First = $first; Places = $places }; Update-NuBefore
        & $check ((& $seen 'NuBeforeShadersPlace') -and (& $seen 'NuBeforeShadersPlaceBtn') -and $nu.NuBeforeShadersPlaceText.Text -ceq 'Saved on C: (90 GB free)' -and (& $seen 'NuBeforeWorldPlace') -and -not (& $seen 'NuBeforeWorldPlaceBtn') -and $nu.NuBeforeWorldPlaceText.Text -ceq 'Saved on D: (212 GB free) why not') 'page Before: both parts say on which drive they lie, with the button where it can be changed'
        Close-NuBefore; $s.Facts = New-NuBeforeSample @{ First = $first }; Update-NuBefore
        & $check (-not (& $seen 'NuBeforeShadersPlace') -and -not (& $seen 'NuBeforeWorldPlace')) 'page Before: and say nothing where that is not known'
        $told = @{ Did = '' }
        & {
            function Invoke-FirstRun([string]$Do) { $told.Did += "$Do "; if ($Do -eq 'play') { $script:First = $null } }
            function Close-FirstRun { $told.Did += 'close '; $script:First = $null }
            function Start-Game { $told.Did += 'game ' }
            function Start-NuBeforeWork { $told.Did += "work $($script:NuBeforeState.World) $($script:NuBeforeState.Tune) " }
            function Show-FirstRunBehind { }
            function Show-NuPlaceAsk([string]$Of) { $told.Did += "ask $Of " }
            $open = { Close-NuBefore; $script:First = @{ Run = '' }; $script:NuBeforeState.Facts = New-NuBeforeSample @{ First = (New-NuBeforeFirstSample) }; Show-NuPage 'Before' }
            & $open; & $click $nu.NuBeforeStep1Btn2; & $click $nu.NuBeforeStep3Btn; $told.Play = "$($told.Did)$(Get-NuPage)"; $told.Did = ''
            & $open; $script:NuBeforeState.World = $true; & $click $nu.NuBeforeStep3Btn; $told.World = $told.Did; $told.Did = ''
            & $open; & $click $nu.NuBeforeShadersPlaceBtn; & $click $nu.NuBeforeWorldPlaceBtn; $told.Ask = $told.Did; $told.Did = ''
            & $open; & $click $nu.NuBeforeFirstClose; $told.Close = "$($told.Did)$(Get-NuPage)"
        }
        & $check ($told.Play -ceq 'stop play game Play') "page Before: the buttons of the steps do what they say, and Play plays ($($told.Play))"
        & $check ($told.World -ceq 'play work True False ') "page Before: with the world ticked Play makes it first, and tunes nothing ($($told.World))"
        & $check ($told.Ask -ceq 'ask shaders ask world ') "page Before: Change drive asks for the part it stands at ($($told.Ask))"
        & $check ($told.Close -ceq 'close Play') "page Before: Not now leads to the page Play ($($told.Close))"
        # Every state there is, with the real words, where first-run.ps1 is loaded.
        $odd = @(foreach ($shot in @(Get-NuBeforeFirstShots)) {
                & $shot.Set; $s.Stamp = ''; Update-NuBefore
                if (-not (& $seen 'NuBeforeFirst')) { "$($shot.Name): not shown" }
                foreach ($i in 1, 2, 3) { foreach ($b in 'Btn', 'Btn2') { if ((& $seen "NuBeforeStep$i$b") -and -not "$($nu["NuBeforeStep$i$b"].Content)") { "$($shot.Name): a button without a word" } }; if (-not $nu["NuBeforeStep${i}Text"].Text) { "$($shot.Name): step $i says nothing" } }
            })
        & $check (-not $odd.Count) "page Before: every state of the steps can be shown ($($odd -join ', '))"
    } finally { $script:First = $wasFirst }
}
