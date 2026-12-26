# The switches of PLAY-FASTER.cmd for this PC. ASCII only. Changes nothing by itself: it says what it would set, and with
# -Out writes the switches there as NAME=value for the .cmd, whose launcher (and the game after it) then has them.
#   scripts\play-faster.ps1 [-Out <file>] [-Card <name>] [-Settings <file>]     (-Card and -Settings: for its test)
# - What the player set, in victory-settings.txt or in the environment, stays (under either name, XIAOHU_ or VICTORY_).
#   An empty line in the file is "back to the default" and counts as not set. Reflex and frame generation also where they
#   were chosen in F1 and stand in the game's settings.ini alone, as after an update into a new folder. (The other rows say
#   "off" there for "back to the default" too, so they are not taken from it.)
# - -Neural (the launcher's "Play with neural network"): frame generation 2x too where the player said nothing of it, since
#   the network forecasts for it; and a line #SAID= in -Out where something the player set keeps the network from working.
# - NVIDIA: all of them, as they were measured together on an RTX 4070.
# - AMD, Intel, or a card that cannot be read: only the four that leave out work of the card and keep the picture and the
#   order of its work. Not there: the second queue, which has not been run on those cards (nor the way textures are let go
#   that belongs to it), Reflex (NVIDIA's), MVFG in place of FSR, and the two that have a row of their own in F1.
param([string]$Out = '', [string]$Card = '', [string]$Settings = '', [switch]$Neural)
$repo = Split-Path -Parent $PSScriptRoot
if (-not $Settings) {
    $Settings = Join-Path $repo 'victory-settings.txt'
    # Without one here the game reads the one in its home folder.
    if (-not (Test-Path -LiteralPath $Settings) -and $env:LOCALAPPDATA) { $Settings = Join-Path $env:LOCALAPPDATA 'victory\victory-settings.txt' }
}
$file = @{}
try {
    . (Join-Path $PSScriptRoot 'launch-checks.ps1')
    $file = Read-VictorySettingsMap $Settings
    $null = Add-KeptChoices $file $null (Read-GameIniRows $file $repo) @('upscaler', 'upscaler_mode', 'frame_rate', 'mnk_mode')
    if (-not $Card) { $Card = "$((Get-SelectedCard (Get-NamedLine 'ADAPTER' $file)).Name)" }
} catch { }
$nvidia = [bool]((Get-Command Test-NvidiaCard -ErrorAction SilentlyContinue) -and (Test-NvidiaCard $Card))

# What the player said of a switch: the environment, then the file; '' where nothing.
function Get-Said([string[]]$Names) {
    foreach ($n in $Names) { $v = "$([Environment]::GetEnvironmentVariable($n))".Trim(); if ($v) { return $v } }
    foreach ($n in $Names) { $v = "$($file[$n])".Trim(); if ($v) { return $v } }
    return ''
}
$set = [ordered]@{}
$kept = @()
function Add-Switch([string]$Name, [string]$Value, [string[]]$Also = @()) {
    $said = Get-Said (@("XIAOHU_$Name", "VICTORY_$Name") + $Also)
    if ($said) { $script:kept += "$Name=$said" } else { $script:set["XIAOHU_$Name"] = $Value }
}
Add-Switch 'GI_FILL_FAST' '1'
Add-Switch 'DEPTH_COPY_DIRECT' '1'
Add-Switch 'SPLIT_AS_MADE' '1'
Add-Switch 'CLEAR_BARS_ONLY' '1'
if ($nvidia) {
    Add-Switch 'REFLEX' 'boost' @('XIAOHU_REFLEX_BOOST', 'VICTORY_REFLEX_BOOST')
    Add-Switch 'BRAIN' '1'
    # The small network's forecast steers Quicker controls; without them it has nothing to do.
    if ((Get-Said @('XIAOHU_BRAIN', 'VICTORY_BRAIN')) -notmatch '^(0|off|false|no)$') { Add-Switch 'BRAIN_NEURAL' '1' }
    Add-Switch 'SKIP_HIDDEN' '1'
    # Another way to order the card's work, asked for by hand: not both at once.
    $other = Get-Said @('XIAOHU_LANES', 'VICTORY_LANES', 'XIAOHU_BARRIER_DIRTY_STAGES', 'VICTORY_BARRIER_DIRTY_STAGES', 'XIAOHU_SCOPED_BARRIERS', 'VICTORY_SCOPED_BARRIERS')
    if ($other -and $other -notmatch '^(0|off|false|no)$') { $kept += 'QUEUE_BESIDE (another switch orders the work)' }
    else {
        Add-Switch 'QUEUE_BESIDE' '1'
        Add-Switch 'LET_GO_JOINED' '1'
    }
    # MVFG, and what makes its pictures even, are for 2x. A generator the player chose stays, and more than 2x too.
    $by = Get-Said @('XIAOHU_FRAME_GENERATOR', 'VICTORY_FRAME_GENERATOR', 'VICTORY_MENU_FG_TYPE')
    $times = Get-Said @('XIAOHU_FRAME_GENERATION', 'VICTORY_FRAME_GENERATION', 'VICTORY_MENU_FRAMEGEN')
    $mvfg = $by -match '^(mvfg|vfg|3)$'
    if ($times -match '^[3-6]x?$') { $kept += "frame generation $times" }
    elseif (-not $by -or $by -match '^(auto|default)$') { $set['XIAOHU_FRAME_GENERATOR'] = 'mvfg'; $mvfg = $true }
    elseif (-not $mvfg) {
        $kept += "frame generator $by"
        Write-Host " You chose $by for frame generation, and it stays. The gain was measured with MVFG (F1, Frame Generator)."
    }
    if ($mvfg -and $times -notmatch '^[3-6]x?$') {
        Add-Switch 'FG_EVEN_MVFG' '1'
        Add-Switch 'FG_BESIDE' '1'
    }
}
else {
    Write-Host " This card is not from NVIDIA, or could not be read: only the switches that keep the order of the card's work are set."
    Write-Host ' We have not measured them there. Expect little.'
}
$say = ''
if ($Neural) {
    $off = '^(0|1x?|off|false|no|none)$'
    if (-not $nvidia) { $say = 'The neural network is for NVIDIA cards for now, so it stays off.' }
    else {
        $fg = Get-Said @('XIAOHU_FRAME_GENERATION', 'VICTORY_FRAME_GENERATION', 'VICTORY_MENU_FRAMEGEN')
        if (-not $fg -and -not (Get-Said @('VICTORY_FRAMEGEN', 'XIAOHU_FRAMEGEN'))) { $set['XIAOHU_FRAME_GENERATION'] = '2x' }
        if ($fg -match $off) { $say = 'Frame generation is off in your settings, and the neural network works with it: turn it on in F1.' }
        elseif ((Get-Said @('XIAOHU_BRAIN', 'VICTORY_BRAIN')) -match $off) { $say = 'Quicker controls are off in your settings, and the neural network works for them: turn them on in F1.' }
        elseif ((Get-Said @('XIAOHU_BRAIN_NEURAL', 'VICTORY_BRAIN_NEURAL')) -match $off) { $say = 'Neural forecast is off in your settings: turn it on in F1.' }
    }
    if ($say) { Write-Host " $say" }
}
Write-Host " Set for this start: $(if ($set.Count) { (@($set.Keys) | ForEach-Object { "$_=$($set[$_])" }) -join ' ' } else { 'nothing' })"
if ($kept.Count) { Write-Host " Yours, left as they are: $($kept -join ', ')" }
if ($Out) { [IO.File]::WriteAllLines($Out, [string[]]@(@(@($set.Keys) | ForEach-Object { "$_=$($set[$_])" }) + $(if ($say) { "#SAID=$say" })), (New-Object Text.ASCIIEncoding)) }
