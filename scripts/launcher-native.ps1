# The second engine, "Native (beta)": which one PLAY starts, its own folder with a copy of the saves, what it is told of the settings,
# its first setup, and what the launcher does when a start fails. Classic is what everybody has who chose nothing.
# Dot-sourced by launcher-gui.ps1 (after launch-checks.ps1, whose helpers it calls) and by report.ps1; it only defines, nothing
# runs by loading it. ASCII only, Windows PowerShell 5.1 and PowerShell 7. Tried by scripts\tests\launcher-native.ps1.
#
# The rules:
# - XIAOHU_ENGINE=native or =classic in victory-settings.txt is the choice; no line or an empty one is none, and goes by the card. Without
#   target\native\xiaohu-native.exe there is no choice at all, and Classic starts whatever the line says.
# - Nothing here writes into a folder Classic reads. Native has <home>\data-native (saves, settings.ini, logs) and
#   <home>\cache-native; Get-NativePlace refuses folders that touch Classic's, and Assert-NativeWrite is asked before each write.
# - The saves are copied once, one way, from Classic: every file read back and compared, put in place whole or not at all.
#   Going back to Classic finds everything as it was left.
#
# What is asked of xiaohu-native.exe:
#   config                 prints "data_dir : <folder>" and "cache_dir : <folder>" and changes nothing. If the folders are not the
#                          ones named here, Native is not started.
#   setup "<game exe>"     makes what is missing (the shader pack, the pipelines) and starts no game and no window. A line
#                          "step <n> <of> <label> <done> <total>" says how far it is, "steps done" that nothing is missing,
#                          "failed: <why>" why it stopped. It may be ended at any moment; the next one goes on there. A program
#                          that does not know the word is started right away and then prepares in a window of its own.
#   run "<game exe>" --execute     starts the game and returns 0 once it has begun; else another number, with the reason as its
#                          last words. It asks for no key and waits for nobody.
# In its environment, each behind XIAOHU_NATIVE_: DATA_DIR, CACHE_DIR, HOME (its logs go to logs in there), GAME_DIR, and where
# they are known DLSS_PATH, STREAMLINE_DIR, FSR_PATH, XESS_PATH; CLASSIC_INI and CLASSIC_LINES (Classic's settings.ini and
# victory-settings.txt) and CLASSIC_PLAY (Get-NativePlayLine), from which it takes the settings; and LISTS (the folder with
# Classic's list of pipelines: with it the first setup makes them all before play). All of these are only read. XIAOHU_HOME
# and XIAOHU_DATA_DIR name Classic's folders, so that it keeps out of them and does not run beside Classic. Of Classic's
# other switches it gets none, and no single setting: from its environment a row could not be changed in its own menu.

$NativeProgram = 'target\native\xiaohu-native.exe'
# The game's own program, which that one makes in target\native\native. Before 4.0.0 it was called xiaohu-native.exe as well: whatever
# runs in that folder under either name is ours. (NVIDIA's driver has an entry "x*metrolog.exe", into which each name with an x in
# front falls: this one has an n there.)
$NativeGameProgram = 'nxiaohu.exe'
$NativeTitle = '7952987A'
$NativeEngineKey = 'XIAOHU_ENGINE'
$NativeStartKey = 'native_start'    # in launcher.ini, from a start of Native until it has run for a while
$NativeBuildKey = 'native_build'     # in launcher.ini, while its setup runs: 'running' or 'gentle' and since when
$NativeRadeonKey = 'native_radeon'  # in launcher.ini, while the last start of Native drew with a Radeon
$NativeRunKey = 'native_run'        # and since when it runs, until it has ended
$NativeStartVisKey = 'start_vis'    # in launcher.ini: '1' for a player who began with the values of Get-StartVisualPlan, 'offer' for one who took them
$NativeStartPlanKey = 'start_plan'  # beside it: '2' for the presets by card. Without it the player began before them, and keeps the values of then.
$NativeBetterPicDismissKey = 'better_pic_dismissed' # in launcher.ini, '1' once the offer of them was closed
$NativeClassicRrFgToldKey = 'classic_rr_fg_told' # in launcher.ini, '1' once the Play page said Classic's RR/FG stay off on Native's first start
$NativeChoseRrKey = 'native_chose_rr' # in launcher.ini, '1' when Ray Reconstruction was turned on in the launcher while Native was selected
$NativeChoseFgKey = 'native_chose_fg' # in launcher.ini, '1' when frame generation was turned on in the launcher while Native was selected
$NativeChoseSunKey = 'native_chose_sun_rays' # in launcher.ini, '1' when ray-traced sun shadows above low were chosen in the launcher while Native was selected
$NativeChoseReflexKey = 'native_chose_reflex' # in launcher.ini, '1' when Reflex was turned on in the launcher while Native was selected: off by itself there since 4.3.1
$NativeFullKey = 'full_res'         # in launcher.ini: "Full resolution", '1' with the game's own smoothing of edges, 'dlaa' with NVIDIA's
$NativeFullSixtyKey = 'full_res_sixty' # and '1' where "60 fps" was on before it
$ClassicShowKey = 'show_classic'    # in launcher.ini: 'on' or 'off' ("Show the old Classic engine" in Settings; absent follows player/card)
$ClassicRetiredToldKey = 'classic_retired_told' # in launcher.ini: '1' once the one-time Classic retired notice was closed or Try Native clicked
$NativeCardLostCountKey = 'native_card_lost' # in launcher.ini: consecutive runs of Native that lost the graphics card (2+ offers Classic on any card)
$NativeStableSeconds = 60           # so long with its window up, and the start counts as a good one
$NativeRestartSeconds = 25          # so long after its end it may be starting itself again
$NativeWindowGapSeconds = 180       # so long its program may run on without the window it had: a question before the game, or its end
$NativeStarterQuietSeconds = 900    # xiaohu-native.exe has said and done nothing for so long: it does not come back
# What the first setup takes at the most, in MB: the pack with what lies beside it while it is made, and 1 GB left alone; the
# compiled pipelines with the driver's own share.
$NativePackMB = 3072
$NativePipelinesMB = 7168
$NativeStorageMaxBytes = [int64]2GB

# launcher.native.* of locales\en.json, for a folder where no language file can be read.
$NativeLanguage = ''
$NativeEnglish = @{
    about_classic   = 'The old Classic engine (no longer developed). Your Classic saves and settings stay as you left them.'
    about_native    = 'The main engine. It plays a copy of your saves in a folder of its own. Classic keeps yours untouched.'
    again           = 'Try again'
    cancel          = 'Stop, go on later'
    card_lost_twice = 'The graphics card stopped twice in Native, so PLAY starts Classic now; "Try again" starts Native.'
    classic         = 'Classic'
    classic_only    = 'This counts for Classic only.'
    classic_rr_fg_off = 'Ray Reconstruction and frame generation from Classic stay off in Native until you turn them on.'
    close           = 'Close'
    fail_ended      = 'Native ended soon after its start'
    fail_last       = 'The last start of Native did not end well'
    fail_log        = 'Its log: {0}'
    fail_prepare    = 'Native could not be prepared'
    fail_start      = 'Native did not start'
    fail_unknown    = 'It gave no reason.'
    first           = 'The first start prepares the game for your graphics card: many minutes, and about {0} GB of disk space. You can stop at any time.'
    folder_shaders  = 'The shader folder of Native ({0}) and the folder {1} must not be the same or lie one inside the other, so Native is not started. The way out: Settings, {2}: another folder, or "{3}".'
    folder_saves    = 'The folder of Native''s saves ({0}) and the folder {1} must not be the same or lie one inside the other. Native is not started, so that your saves stay safe. The way out: change one of these lines in victory-settings.txt or take it out: {2}.'
    folder_same     = 'Native would share a folder with Classic ({0}). It is not started, so that your saves stay safe.'
    folder_unsure   = 'Native did not confirm its own folder for saves. It is not started, so that your saves stay safe.'
    import_native_done = 'Save imported. Your previous saves were put aside, not deleted.'
    left            = 'about {0} min left'
    missing         = 'Native is not in this folder, so Classic starts.'
    native          = 'Native'
    no_game         = 'The game folder is not known yet. Set it on the page This PC first.'
    no_room         = 'Not enough free disk space on {0}: {1} GB are needed, {2} GB are free. Make room and try again, or play with Classic.'
    now_classic     = 'PLAY starts Classic, with your saves as you left them.'
    now_game        = 'Starts the game.'
    now_native      = 'PLAY starts Native.'
    prepare_play    = 'PLAY prepares Native'
    prepare_play_tip = 'Native prepares its shaders by itself when you press PLAY. This button is for Classic.'
    prepare_about   = 'This happens once, and again after an update or with another graphics card. The files of your game are only read.'
    prepare_title   = 'Preparing Native'
    progress        = '{0} % of step {1} of {2}'
    retired_stay    = 'Keep Classic'
    retired_text    = 'Classic is no longer developed and now lives under Settings as a way back. Your choice stays as it is; you can try Native at any time. Native plays a copy of your saves and leaves Classic untouched.'
    retired_title   = 'The Classic engine is retired'
    retired_try     = 'Try Native'
    row_always      = 'Native always does this.'
    row_not_used    = 'Not used by this engine.'
    sixty_far       = 'simpler far things'
    sixty_held      = '"60 fps" sets this on this PC. Change it here, and your choice counts from then on.'
    sixty_held_rays = '"60 fps" keeps ray tracing off on a Radeon, because it has stopped those cards. To have it, turn "60 fps" off first.'
    sixty_lead      = 'our own lead (Reflex)'
    sixty_mine      = 'Your own choice: "60 fps" leaves it alone.'
    sixty_near      = '60 is just within reach in the city by day.'
    sixty_no        = '60 is not to be expected here, only more than without it.'
    sixty_plan      = 'On this PC: {0}.'
    sixty_rays      = 'ray tracing off'
    sixty_rr        = 'Ray Reconstruction off'
    sixty_size      = 'draws {0} % of the width'
    sixty_size_held = '"60 fps" draws {0} % here. Change it, and your choice counts from then on.'
    sixty_yes       = 'About 60 are likely in the city by day.'
    sixty_yours     = 'Left to you, because you changed it: {0}.'
    row_unknown     = 'Native does not have this. It counts for Classic only.'
    row_value       = 'Native does not have the choice "{0}" and uses its own.'
    running         = 'Native is running'
    running_block   = 'Native is still running. Close it first.'
    saves_again     = 'Copy my Classic saves again'
    saves_again_ask = 'Copy your Classic saves to Native again? What Native has now is put aside, not deleted.'
    saves_aside     = 'What Native had before is in {0}.'
    settings_kept   = 'Native kept its own game settings; those of Classic were not taken.'
    saves_busy      = 'The game or an import of saves is still running. Close it and try again.'
    saves_copied    = '{0} saves copied for Native.'
    saves_failed    = 'Your saves could not be copied, so Native was not started. Your Classic saves are unchanged. {0}'
    saves_left      = '{0} save(s) could not be read and were left out.'
    saves_newer     = 'Classic has newer saves than Native.'
    saves_none      = 'There are no Classic saves to copy.'
    saves_unsure    = 'It is not clear which saves Classic plays ({0}). Start Classic once, load your game, close it and try again.'
    save_folder_for = 'SAVE FOLDER ({0})'
    backups_folder_for = 'BACKUPS FOLDER ({0})'
    shader_about_only = 'Shaders are kept here: {0}. In another folder, whatever is missing there is made anew. The old folder is neither moved nor deleted.'
    show_classic_about = 'Classic is no longer developed; it stays as a way back if Native does not work on this PC, or for features Native does not have yet (such as the camera suite). Saved in launcher.ini.'
    show_classic_locked = 'Native cannot run on this PC ({0}), so the old Classic engine stays on.'
    show_classic_title = 'Show the old Classic engine'
    new_game        = 'Native would begin a new game.'
    go_on           = 'Start Native now?'
    storage_left    = '{0} photos or other stored files were left out.'
    show_log        = 'Show the log'
    starting        = 'Native is starting'
    step_check      = 'Checking folders and saves...'
    step_pipelines  = 'Compiling for your graphics card'
    step_programs   = 'Converting the shaders of your game'
    stopped         = 'Stopped. What is done is kept, and the next start goes on there.'
    stopping        = 'Stopping...'
    title           = 'Engine'
    pc_files        = 'Files of Native are missing: {0}. Most often a virus scanner has put them away: look in Windows Security, Protection history, restore them and allow this folder. Or unpack the whole package again.'
    pc_windows      = 'Native needs Windows 11, or Windows 10 version 2004 or later. This PC has build {0}. Please update Windows, or play with Classic.'
    pc_no_nvidia    = 'Native runs on NVIDIA cards (GTX 16 and RTX) and, as a beta, on {1}. This PC has {0}. Please play with Classic.'
    pc_other_card   = 'Native draws with the NVIDIA card of this PC, and {0} is the chosen one. Choose the NVIDIA card (XIAOHU_ADAPTER in Settings), or play with Classic.'
    pc_old_card     = '{0} cannot run Native: it has no mesh shaders. Native needs a GeForce GTX 16 or RTX. Please play with Classic.'
    pc_small_card   = '{0} has {1} GB of memory, and Native needs a card with 6 GB or more. Please play with Classic.'
    pc_driver       = 'The NVIDIA driver {0} is too old for Native. Please install the newest one ({1} or later) and restart the PC.'
    pc_vc           = 'Microsoft''s Visual C++ files are missing on this PC ({0}). Install them from {1}, then start again.'
    pc_version      = 'This is another version of the game than Native is made for. Please play with Classic.'
    pc_refused      = 'Windows does not let Native write into {0}. Move the whole Xiaohu folder to a place of your own, for example C:\Games\Xiaohu.'
    ask_smartapp    = 'Smart App Control of Windows is on. It can stop Native, because Native makes a program on this PC that Windows does not know.'
    ask_driver      = 'The NVIDIA driver {0} makes textures flicker on Windows 10. Version {1} or later cures that.'
    ask_memory      = 'Memory and page file together reach only {0} GB, and the game needs about 28 GB. It may crash while loading. Let Windows manage the page file, or make it larger.'
    ask_page        = 'Drive {0} has {1} GB free. If the page file of Windows grows too, {2} GB are needed.'
    ask_battery     = 'The laptop runs on its battery. The game is much slower then: plug it in.'
    ask_heap        = 'NVIDIA''s driver gives Native only {0} MB for shaders. That can crash the game after a while. Set it to {1} MB now? Windows asks for permission once.'
    heap_shared     = 'NVIDIA keeps Native under the entry "{0}", so that entry is changed.'
    heap_failed     = 'NVIDIA''s setting for Native could not be changed. Native starts all the same, but may crash after a while.'
    heap_why_no     = 'Windows was not given the permission.'
    heap_why_entry  = 'NVIDIA has our program under the entry of another one, "{0}".'
    heap_why_code   = 'The tool for it ended with code {0}.'
    heap_later      = 'To try it yourself, double-click Fix-NVIDIA-ShaderHeap.cmd.'
    mode_cut        = 'This card has {0} GB of memory, so Native starts as Series S at 1080p, whatever the mode. You can change that in its menu (F1).'
    fg_cut          = 'With {0} GB of card memory Native leaves frame generation off, whatever the mode, until you turn it on in its menu (F1).'
    size_larger     = 'Your card and screen are good for more than 1080p, so Native starts at {0}. You can change that in its menu (F1).'
    size_smaller    = 'Native starts with 1080 lines here, and your screen shows {0}x{1}. For a sharper picture choose a higher resolution in its menu (F1): it costs frames and card memory.'
    scanner         = 'A virus scanner may be holding a file of Native. Allow the folder {0} in it, wait a minute and try again.'
    shader_folder   = 'Shader folder'
    shader_about    = '{0} keeps its shaders here: {1}. In another folder, whatever is missing there is made anew. The old folder is neither moved nor deleted.'
    shader_browse   = 'Browse...'
    shader_usual    = 'Usual place'
    shader_saved    = '{0} now keeps its shaders in {1}. The old folder stays: {2}. Delete it yourself if you need the room.'
    shader_inside   = 'Please choose another folder: {0} and {1} must not lie one inside the other.'
    shader_write    = 'Nothing can be written in {0}: {1}'
    shader_room     = 'Not enough room on {0}: {1} GB are needed, {2} GB are free. Please choose another drive.'
    still_loading   = 'Native is still loading. On a slow drive that takes some minutes.'
    pc_cloud        = '{0} of the game lies only in a cloud folder (OneDrive or similar), not on this PC. Right-click the game folder and choose Always keep on this device, or copy the game to a folder outside the cloud.'
    pc_incomplete   = '{0} of the game is missing or cut short. Copy the whole game folder again.'
    ask_slow        = 'The game or its cache lies on a hard disk or USB drive ({0}). The first setup and loading take much longer, and the picture may stutter. An SSD is better.'
    ask_hags        = 'Windows'' hardware-accelerated GPU scheduling is off. Without it there is no DLSS frame generation. Turn it on under Settings, System, Display, Graphics, and restart the PC.'
    close_ask       = 'Native is still starting. Close the launcher and stop it?'
    ended           = 'The game has ended. The Report page makes a report of that run.'
    ask_dlss        = 'NVIDIA''s DLSS files are missing, so there is no DLSS and no DLSS frame generation. Get-NVIDIA-DLSS.cmd in the Xiaohu folder fetches them.'
    ask_dlss_driver = 'The NVIDIA driver {0} may be too old for DLSS, and Native then plays without it. Version {1} or later is recommended.'
    ask_xess_fg     = 'Intel XeSS is chosen for frame generation, but its files (libxess_fg.dll and libxell.dll) are missing. Where frame generation is on, another generator takes its place. Get-Intel-XeSS.cmd in the Xiaohu folder fetches them.'
    xess_what       = 'Intel XeSS frame generation adds one picture of its own between every two the game draws, so the screen shows twice as many (2x); it is made by Intel and fetched from Intel''s own page.'
    xess_ask        = 'Its files are not on this PC yet. Fetch them from Intel''s page now (about {0} MB, once)? With No the game starts all the same, and another frame generator takes its place.'
    xess_button     = 'Get 2x frame generation from Intel'
    xess_fetch      = 'Getting Intel''s files for XeSS frame generation from Intel''s page on GitHub (about {0} MB, once). Native goes on by itself then.'
    xess_none       = 'Intel''s files for XeSS frame generation could not be fetched. Native starts all the same, and another frame generator takes its place. Check that this PC is online; PLAY asks again next time.'
    xess_hint       = 'Its files are not on this PC yet: PLAY asks once and fetches them from Intel (about {0} MB).'
    tune_what       = 'Measures in the game for about {0} minutes at the next start, puts on the best-looking settings that reach your goal, and shows before and after. One row of the card in the game puts your old settings back.'
    tune_no_save    = 'It needs a saved game to measure in. Play until the game has saved once; it is offered here again then.'
    tune_old        = 'This version of Native cannot start it from here yet. In the game it is F1, Tune my PC.'
    tune_not_here   = 'Native''s folders are not known here, so it cannot be started from here.'
    tune_next       = 'The next start tunes for {0} fps.'
    tune_never      = 'Not run yet.'
    tune_last       = 'Last run, {0}: {1}'
    tune_r_reached  = 'the goal of {0} fps was reached ({1} fps before, {2} after).'
    tune_r_already  = 'your settings reach {0} fps already ({1} fps). Nothing was changed.'
    tune_r_offered  = 'the goal of {0} fps was not reached. The nearest settings ({2} fps, {1} before) wait on the card in the game: F1, Tune my PC, Last result.'
    tune_r_nearest  = 'the goal of {0} fps was not reached; the nearest settings are on ({1} fps before, {2} after).'
    tune_r_nothing  = 'nothing that was tried gave more frames ({1} fps). Nothing was changed.'
    tune_r_processor = 'the processor is the limit here ({1} fps), so the picture was left as it is.'
    tune_r_held     = 'something held the frame rate at {1} fps (a limit, the screen''s rate or the graphics driver), so nothing was changed. Turn that off and tune again.'
    tune_r_cut      = 'it did not finish. Your settings are as they were.'
    tune_r_back     = 'you put your old settings back.'
    tune_rough      = 'The frame rate moved by itself while it measured: close other programs for better numbers.'
    import_ask      = 'Imported: Classic has these saves now, Native does not yet. Copy them to Native too? What Native has now is put aside, not deleted.'
    import_both     = 'Classic and Native both have these saves now.'
    import_classic  = 'Imported: Classic has these saves now. What was there before was backed up.'
    import_first    = 'Native takes them over at its first start.'
    import_later    = 'Native still has its own saves. To copy these there later: "{0}" on the Play page.'
    import_not      = 'Native does not have them yet: {0}'
    page_now        = 'PLAY starts {0} now and loads the saves of {0} alone.'
    page_has        = 'Saves in {0}: {1}. Last written: {2}.'
    page_none       = 'Saves in {0}: none yet.'
    page_first      = 'Native takes over the saves of Classic at its first start.'
    page_apart      = 'Each engine has saves of its own. What you copy into one by hand, or save while playing it, does not show up in the other. An import goes to Classic first; if Native has saves of its own, you are asked whether it gets them too.'
    import_for      = 'PLAY starts Native now, and Native has saves of its own. Should it get the imported save too? It then has the saves of Classic in place of its own, which are put aside, not deleted. If not, only Classic gets the import, and you will not see it in Native.'
    import_stopped  = 'Nothing was imported.'
    about_radeon    = 'On a Radeon it is a beta of its own: ray tracing and generated frames are off there until you turn them on in its F1 menu. Classic stays the safe choice.'
    card_lost       = 'The graphics card stopped in the last run of Native, so PLAY starts Classic now; "Try again" starts Native.'
    fail_no_pipes   = 'No shader has been compiled yet. If you start now, the picture stands still again and again while they are compiled in play. Going on with the preparation is better.'
    fsr_fetch       = 'Getting AMD''s files for FSR from AMD''s page on GitHub (about 85 MB, once). Native goes on by itself then.'
    fsr_none        = 'AMD''s files for FSR could not be fetched. {0} Native starts all the same, with the game''s own upscaler, which looks softer. PLAY tries again next time, or run Get-AMD-FSR.cmd in the Xiaohu folder.'
    go_on_prepare   = 'Go on preparing'
    pc_lost         = 'The PC went down while Native was running, so PLAY starts Classic now; "Try again" starts Native.'
    radeon_untried  = 'Nobody has tried Native on this family of Radeon cards yet. If it does not run, Classic is one click away.'
    pc_new_radeon   = 'Nobody has tried Native on this card yet ({0}), so it stays closed there for now. It is open for {1}. Please play with Classic.'
    pc_old_radeon   = '{0} cannot run Native: it has no mesh shaders. Native needs a Radeon RX 6000 or newer. Please play with Classic.'
    play_anyway     = 'Start the game all the same'
    step_restarted  = 'The graphics driver''s compiler stopped at a shader. It was started again and goes on; shaders it cannot do are set aside.'
    crash_microcode = 'Processor: this Intel processor of the 13th or 14th generation runs old microcode ({0}). Without Intel''s fix ({1} or newer) such processors can crash games, most of all while shaders are prepared, and can wear out. Install the newest BIOS from the maker of your mainboard or PC.'
    crash_worn      = 'This PC has an Intel processor of the 13th or 14th generation. Some of these stay unstable even after Intel''s update, once they are worn; we cannot tell whether yours is. Install the newest BIOS, choose "Intel Default Settings" in it, and switch XMP off for a try. If it still crashes, ask Intel''s support about an exchange.'
    crash_memory    = 'Unstable memory or an overclock can cause such crashes. If it crashes again, switch XMP or EXPO off in the BIOS for a try.'
    step_again      = 'Making the shaders stopped unexpectedly. It was started again by itself and goes on from there; this may take a little longer.'
    step_waiting    = 'The graphics driver has been busy with a few shaders for a while. That can take some minutes; if it does not finish, they are set aside and the rest goes on.'
    scale_kept      = 'The upscaler quality chosen in the settings ({0}) counts here, not the render scale above.'
    use_classic     = 'Play with Classic'
}
# For a test package on a Radeon, in English alone: these are in no language file.
$NativeTestEnglish = @{
    try_rays_off    = 'Radeon test, ray tracing OFF: Native is chosen for this window only. Press PLAY.'
    try_rays_on     = 'Radeon test, ray tracing ON: Native is chosen for this window only. Press PLAY.'
    try_card        = 'It draws with the {0}.'
    try_rays_small  = 'Ray tracing needs a card with 12 GB of memory, and the {0} has {1} GB: with less the game could stop the card. Please close this window and use PLAY-NATIVE-RADEON.cmd alone.'
    try_no_radeon   = 'This start is for a Radeon with 2 GB of memory of its own or more, and this PC has {0}. Please close this window and use your normal Xiaohu.'
}
# (Without a language: $NativeLanguage of the caller, else as Windows and the settings file say.)
function Get-NativeText([string]$Key, [object[]]$With = @(), [string]$Language = '') {
    if (-not $Language) { $Language = "$NativeLanguage" }
    $english = if ($NativeEnglish.ContainsKey($Key)) { $NativeEnglish[$Key] } else { $NativeTestEnglish[$Key] }
    return (Get-LauncherText "launcher.native.$Key" ([string]$english) $With $Language)
}

# ---- The choice -------------------------------------------------------------------------------------------------

# The program of the second engine in $Repo, '' where it is not there.
function Get-NativeExe([string]$Repo) {
    $exe = Join-Path $Repo $NativeProgram
    if (Test-Path -LiteralPath $exe -PathType Leaf) { return $exe }
    return ''
}

# Native by itself on a Radeon where nobody has chosen an engine: $false keeps the "Show the old Classic engine" row on by itself and
# starts Classic on Radeon (careful default while RX 7000/9000 Native is beta). Flip this ONE line to $true to start open Radeon cards on
# Native with ray tracing and frame generation off (row off by default). Intel cards stay on Classic either way until Native supports them.
$NativeFirstOnRadeon = $false

# What is written down of the player's choice: 'native', 'classic' (any other word too), or '' for none.
function Get-EngineNoted($Menu) {
    $v = if ($Menu) { "$($Menu[$NativeEngineKey])".Trim().Trim('"', "'").Trim() } else { '' }
    if (-not $v) { return '' }
    if ($v -ieq 'native') { return 'native' }
    return 'classic'
}

# The engine of a player who has chosen none: Native on an RTX card, Classic everywhere else. $Closed: why this PC cannot run Native
# (Get-NativeClosed). $BackBefore: launcher.ini notes that the player turned Native down or went back to Classic. Launchers up to 4.1.2
# took the line away for "Classic", so that note is all there is of such a choice.
function Get-EngineByItself([string]$Card, $Closed = $null, [bool]$BackBefore = $false) {
    if (-not $Card -or $Closed -or $BackBefore) { return 'classic' }
    if (Test-RtxCard $Card) { return 'native' }
    if ($NativeFirstOnRadeon -and (Get-NativeRadeonKind $Card) -eq 'open') { return 'native' }
    return 'classic'
}

# Whether the player explicitly chose Classic (XIAOHU_ENGINE=classic in victory-settings.txt, or pre-4.1.3 native_offer=no in launcher.ini).
function Test-PlayerChoseClassic($Menu, [hashtable]$LauncherIni = @{}) {
    $noted = Get-EngineNoted $Menu
    if ($noted -eq 'classic') { return $true }
    if ($noted -eq 'native') { return $false }
    if ($LauncherIni -and ("$($LauncherIni['native_offer'])" -eq 'no' -or "$($LauncherIni['engine'])" -ieq 'classic')) { return $true }
    return $false
}

# Whether the Settings row "Show the old Classic engine" is on (and Classic is shown in the launcher UI).
# Default is off for new players and Native players on supported cards; on by itself for existing Classic players,
# PCs where Native cannot run (Intel, old GPU/Windows), and Radeon cards while $NativeFirstOnRadeon is $false.
function Test-ShowClassicEngine([hashtable]$LauncherIni = @{}, $Menu = $null, [string]$Card = '', $Closed = $null, [bool]$HasNativeExe = $true, [bool]$HasEngineTry = $false) {
    if ($HasEngineTry) { return $false }
    if (-not $HasNativeExe) { return $true }
    if ($null -ne $Closed) { return $true }
    $saved = if ($LauncherIni) { "$($LauncherIni[$ClassicShowKey])".Trim().ToLowerInvariant() } else { '' }
    if ($saved -in 'on', '1', 'true', 'yes') { return $true }
    if ($saved -in 'off', '0', 'false', 'no') { return $false }
    if (Test-PlayerChoseClassic $Menu $LauncherIni) { return $true }
    if ((Get-EngineNoted $Menu) -eq 'native') { return $false }
    if (-not $Card) { return $false }
    return ((Get-EngineByItself $Card $Closed $false) -eq 'classic')
}

# Whether the one-time "Classic is retired" notice should be shown on the Play page: only to players who chose Classic themselves
# on a PC that can run Native, and only until dismissed or switched to Native.
function Test-ClassicRetiredNotice([string]$Engine, [bool]$HasNativeExe, $Closed, $Menu, [hashtable]$LauncherIni = @{}, [bool]$EngineForced = $false) {
    if ($Engine -ne 'classic' -or -not $HasNativeExe -or $null -ne $Closed -or $EngineForced) { return $false }
    if ($LauncherIni -and "$($LauncherIni[$ClassicRetiredToldKey])" -eq '1') { return $false }
    return (Test-PlayerChoseClassic $Menu $LauncherIni)
}

# Whether Classic has any prior saves, settings, or logs on this PC. Used so a brand-new player starting Native is not prompted
# about missing Classic saves, while an existing Classic player is still warned before starting a new game.
function Test-HasPriorClassicState($Place) {
    if (-not $Place -or $Place.Trouble) { return $false }
    try {
        if ($Place.ClassicIni -and [IO.File]::Exists((ConvertTo-LongPath $Place.ClassicIni))) { return $true }
        if ($Place.ClassicData) {
            foreach ($id in $NativeTitle, '00000000') {
                if (Test-FileInside (Join-Path $Place.ClassicData $id)) { return $true }
            }
        }
        if ($Place.Home) {
            $logsDir = ConvertTo-LongPath (Join-Path $Place.Home 'logs')
            if ([IO.Directory]::Exists($logsDir) -and @([IO.Directory]::EnumerateFiles($logsDir, '*.log')).Count -gt 0) { return $true }
        }
    } catch { return $true }
    return $false
}

# Consecutive Native runs that lost the graphics card (kept in launcher.ini under $NativeCardLostCountKey as "<count> <ticks>").
function Get-NativeCardLostState([hashtable]$LauncherIni = @{}) {
    $raw = if ($LauncherIni) { "$($LauncherIni[$NativeCardLostCountKey])".Trim() } else { '' }
    if ($raw -match '^(\d+)(?:\s+(\d+))?$') { return @{ Count = [int]$Matches[1]; Stamp = "$($Matches[2])" } }
    return @{ Count = 0; Stamp = '' }
}
function Get-NativeCardLostCount([hashtable]$LauncherIni = @{}) { return (Get-NativeCardLostState $LauncherIni).Count }
function Get-NativeCardLostStamp($Place) {
    if (-not $Place -or $Place.Trouble -or -not $Place.Title) { return '' }
    foreach ($d in $Place.Title, $Place.Data) {
        $p = ConvertTo-LongPath (Join-Path $d 'watch-the-card.txt')
        if ([IO.File]::Exists($p)) { try { return "$([IO.File]::GetLastWriteTimeUtc($p).Ticks)" } catch { return '1' } }
    }
    return ''
}

# Which engine counts, 'classic' or 'native'. $Menu: the lines of victory-settings.txt. $ByItself: what it is where none is written down; the
# launcher's window alone says something else than Classic there (Get-EngineByItself).
function Get-EngineChoice($Menu, [string]$ByItself = 'classic') {
    $noted = Get-EngineNoted $Menu
    return $(if ($noted) { $noted } else { $ByItself })
}

# What PLAY starts: Native only where it was chosen and is there.
function Get-EngineToStart($Menu, [string]$Repo, [string]$ByItself = 'classic') {
    if ((Get-EngineChoice $Menu $ByItself) -eq 'native' -and (Get-NativeExe $Repo)) { return 'native' }
    return 'classic'
}

# Whether a player who has not chosen Native is about to meet it with saves in Classic: that is asked first. (Where it cannot be told too.)
# 'copy': Native takes a copy of them now. 'kept': it has saves already and goes on with those. 4.0.0 to 4.1.0 wrote nothing down of a way
# back to Classic, and a folder unpacked anew knows of none: that copy may be far older than what was played in Classic since. '': nothing to ask.
function Get-NativeFirstMeeting($Menu, $Place, [string]$GameDir = '') {
    if (Get-EngineNoted $Menu) { return '' }
    try { if (-not (Test-NativeSaves @{ Title = (Get-ClassicSaveSource $Place $GameDir).At })) { return '' } } catch { }
    return $(if (Test-NativeSaves $Place) { 'kept' } else { 'copy' })
}
$NativeRanFiles = @('settings.ini', 'menu_style.ini', 'crashes.log', 'lost-with.txt', 'lost-beside.txt', 'watch-the-card.txt', 'profiles.txt', 'benchmark.txt')
$NativeRanDirs = @('GraphicsProfiles', 'profiles')
$NativeClassicRrKeys = @('XIAOHU_REFL_RAYS_HIGH', 'VICTORY_REFL_RAYS_HIGH', 'XIAOHU_DLSS_RR_SHADOWS', 'VICTORY_DLSS_RR_SHADOWS')
$NativeClassicFgKeys = @('VICTORY_MENU_FRAMEGEN', 'XIAOHU_FRAME_GENERATION', 'VICTORY_FRAME_GENERATION', 'XIAOHU_FRAMEGEN', 'XIAOHU_FRAMEGEN_X', 'VICTORY_FRAMEGEN', 'VICTORY_FRAMEGEN_X', 'VICTORY_FSR_FRAMEGEN', 'VICTORY_MVFG', 'GTA6_FRAMEGEN_X')

# Whether <Title>\saves holds any save written or updated by Native itself (as opposed to an untouched Classic copy).
function Test-NativeOwnSaves($Place) {
    if (-not $Place -or -not $Place.Title) { return $false }
    $saves = ConvertTo-LongPath (Join-Path $Place.Title 'saves')
    if (-not [IO.Directory]::Exists($saves)) { return $false }
    $files = New-Object System.Collections.Generic.List[IO.FileInfo]
    $stack = New-Object System.Collections.Generic.Stack[string]
    $stack.Push($saves)
    try {
        while ($stack.Count -gt 0) {
            $cur = $stack.Pop()
            foreach ($sub in [IO.Directory]::GetDirectories($cur)) {
                if (-not (Test-LinkFolder $sub)) { $stack.Push($sub) }
            }
            foreach ($f in [IO.Directory]::GetFiles($cur)) {
                $files.Add((New-Object IO.FileInfo($f)))
            }
        }
    } catch { return $true }
    if ($files.Count -eq 0) { return $false }
    $seed = ConvertTo-LongPath (Join-Path $Place.Title 'seeded-from.txt')
    if (-not [IO.File]::Exists($seed)) { return $true }
    $seeded = @{}
    try {
        foreach ($line in [IO.File]::ReadAllLines($seed)) {
            if ($line -match '^[0-9a-fA-F]{64}  (.+)$') {
                $seeded[$Matches[1].Trim().Replace('\', '/').ToLowerInvariant()] = $true
            }
        }
        $seedTime = [IO.File]::GetLastWriteTimeUtc($seed)
    } catch { return $true }
    if ($seeded.Count -eq 0) { return $true }
    $prefix = (ConvertTo-PlainPath $Place.Title).TrimEnd('\') + '\'
    foreach ($fi in $files) {
        $full = ConvertTo-PlainPath $fi.FullName
        if (-not $full.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) { return $true }
        $rel = $full.Substring($prefix.Length).Replace('\', '/').ToLowerInvariant()
        if (-not $seeded.ContainsKey($rel)) { return $true }
        if ($fi.LastWriteTimeUtc -gt $seedTime.AddSeconds(2)) { return $true }
    }
    return $false
}

# True only when Native's title folder is known and has no settings.ini, no post-start marker, and no saves written by Native itself.
function Test-NativeFirstStart($Place) {
    if (-not $Place -or $Place.Trouble -or -not $Place.Title) { return $false }
    foreach ($name in $NativeRanFiles) {
        $at = Join-Path $Place.Title $name
        if ([IO.File]::Exists((ConvertTo-LongPath $at)) -and -not ($name -eq 'menu_style.ini' -and (Test-NativeMenuOnlyMods $at))) { return $false }
    }
    foreach ($name in $NativeRanDirs) {
        if ([IO.Directory]::Exists((ConvertTo-LongPath (Join-Path $Place.Title $name)))) { return $false }
    }
    if (Test-NativeOwnSaves $Place) { return $false }
    return $true
}

# Whether Classic's own files (victory-settings.txt or Classic's settings.ini) turn Ray Reconstruction on.
function Test-ClassicHasRr($Menu, [hashtable]$GameIni = @{}) {
    $refl = ''
    foreach ($k in 'XIAOHU_REFL_RAYS_HIGH', 'VICTORY_REFL_RAYS_HIGH') { if ($Menu -and $Menu.Contains($k) -and "$($Menu[$k])".Trim() -ne '') { $refl = "$($Menu[$k])".Trim().ToLowerInvariant(); break } }
    if (-not $refl -and $GameIni -and $GameIni.Contains('reflection_rays')) { $refl = "$($GameIni['reflection_rays'])".Trim().ToLowerInvariant() }
    $rrSh = ''
    foreach ($k in 'XIAOHU_DLSS_RR_SHADOWS', 'VICTORY_DLSS_RR_SHADOWS') { if ($Menu -and $Menu.Contains($k) -and "$($Menu[$k])".Trim() -ne '') { $rrSh = "$($Menu[$k])".Trim().ToLowerInvariant(); break } }
    if (-not $rrSh -and $GameIni -and $GameIni.Contains('dlss_rr_shadows')) { $rrSh = "$($GameIni['dlss_rr_shadows'])".Trim().ToLowerInvariant() }
    return ($refl -in '3', 'reconstructed', 'rr' -or $rrSh -in '1', 'on', 'true', 'yes')
}

# Whether Classic's own files (victory-settings.txt or Classic's settings.ini) turn frame generation on.
function Test-ClassicHasFg($Menu, [hashtable]$GameIni = @{}) {
    $fg = ''
    foreach ($k in $NativeClassicFgKeys) {
        if ($Menu -and $Menu.Contains($k) -and "$($Menu[$k])".Trim() -ne '') { $fg = "$($Menu[$k])".Trim().ToLowerInvariant(); break }
    }
    if (-not $fg -and $GameIni -and $GameIni.Contains('frame_generation')) { $fg = "$($GameIni['frame_generation'])".Trim().ToLowerInvariant() }
    return ($fg -notin '', '0', 'off', 'false', 'no' -and $fg -match '^(?:[1-6]x?|on|true|yes)$')
}

# Whether Classic turns on RR or FG that has NOT already been explicitly chosen while Native was selected.
function Test-ClassicHasRrOrFg($Menu, [hashtable]$GameIni = @{}, [hashtable]$LauncherIni = @{}) {
    $keepRr = [bool]($LauncherIni -and "$($LauncherIni[$NativeChoseRrKey])" -eq '1')
    $keepFg = [bool]($LauncherIni -and "$($LauncherIni[$NativeChoseFgKey])" -eq '1')
    return ((-not $keepRr -and (Test-ClassicHasRr $Menu $GameIni)) -or (-not $keepFg -and (Test-ClassicHasFg $Menu $GameIni)))
}

# Value for XIAOHU_NATIVE_CHOSEN: keys the player explicitly chose in the launcher while Native was selected.
function Get-NativeChosenForNative([hashtable]$LauncherIni = @{}) {
    if (-not $LauncherIni) { return '' }
    $keep = @()
    if ("$($LauncherIni[$NativeChoseRrKey])" -eq '1') { $keep += 'ray_reconstruction' }
    if ("$($LauncherIni[$NativeChoseFgKey])" -eq '1') { $keep += 'frame_generation' }
    if ("$($LauncherIni[$NativeChoseSunKey])" -eq '1') { $keep += 'rt_directional_shadows' }
    if ("$($LauncherIni[$NativeChoseReflexKey])" -eq '1') { $keep += 'reflex' }
    return ($keep -join ',')
}

# Updates native_chose_rr / native_chose_fg / native_chose_sun_rays in $Ini after a Settings-page row change; returns $true if $Ini changed.
function Set-NativeChosenFromRow([hashtable]$Ini, [string]$Engine, [string]$RowId, [string]$ChoiceId, $Entries = $null, [hashtable]$GameIni = @{}) {
    if ($Ini -and $RowId -eq 'rt_directional_shadows') {
        # (Any other choice takes the mark back, also one made for Classic.)
        $sun = $Engine -eq 'native' -and "$ChoiceId".Trim() -in 'medium', 'high', 'ultra'
        if ($sun -eq ("$($Ini[$NativeChoseSunKey])" -eq '1')) { return $false }
        if ($sun) { $Ini[$NativeChoseSunKey] = '1' } else { $Ini.Remove($NativeChoseSunKey) }
        return $true
    }
    if ($Ini -and $RowId -eq 'reflex') {
        # (As above. Without the mark Native does not look at a line of Reflex in our file: it may be as old as Classic.)
        $low = $Engine -eq 'native' -and "$ChoiceId".Trim() -in 'on', 'boost'
        if ($low -eq ("$($Ini[$NativeChoseReflexKey])" -eq '1')) { return $false }
        if ($low) { $Ini[$NativeChoseReflexKey] = '1' } else { $Ini.Remove($NativeChoseReflexKey) }
        return $true
    }
    if (-not $Ini -or $RowId -notin 'frame_generation', 'reflection_rays', 'dlss_rr_shadows') { return $false }
    $c = "$ChoiceId".Trim().ToLowerInvariant()
    $map = @{}
    foreach ($e in @($Entries)) { if ($e -and $e.Kind -eq 'setting' -and "$($e.Name)".Trim()) { $map[$e.Name.Trim().ToUpperInvariant()] = "$($e.Value)" } }
    $setKey = {
        param([string]$Key, [bool]$On)
        if ($On) {
            if ($Engine -eq 'native' -and "$($Ini[$Key])" -ne '1') { $Ini[$Key] = '1'; return $true }
            return $false
        }
        if ($Ini.ContainsKey($Key)) { $Ini.Remove($Key); return $true }
        return $false
    }
    if ($RowId -eq 'frame_generation') {
        $on = $c -notin '', 'default', '0', 'off', 'false', 'no' -and $c -match '^(?:[1-6]x?|on|true|yes)$'
        return (& $setKey $NativeChoseFgKey $on)
    }
    $otherOn = if ($RowId -eq 'reflection_rays') {
        $sh = ''
        foreach ($k in 'XIAOHU_DLSS_RR_SHADOWS', 'VICTORY_DLSS_RR_SHADOWS') { if ($map.Contains($k) -and "$($map[$k])".Trim() -ne '') { $sh = "$($map[$k])".Trim().ToLowerInvariant(); break } }
        if (-not $sh -and $GameIni -and $GameIni.Contains('dlss_rr_shadows')) { $sh = "$($GameIni['dlss_rr_shadows'])".Trim().ToLowerInvariant() }
        $sh -in '1', 'on', 'true', 'yes'
    } else {
        $rf = ''
        foreach ($k in 'XIAOHU_REFL_RAYS_HIGH', 'VICTORY_REFL_RAYS_HIGH') { if ($map.Contains($k) -and "$($map[$k])".Trim() -ne '') { $rf = "$($map[$k])".Trim().ToLowerInvariant(); break } }
        if (-not $rf -and $GameIni -and $GameIni.Contains('reflection_rays')) { $rf = "$($GameIni['reflection_rays'])".Trim().ToLowerInvariant() }
        $rf -in '3', 'reconstructed', 'rr'
    }
    $thisOn = if ($RowId -eq 'reflection_rays') { $c -in '3', 'reconstructed', 'rr' } else { $c -in '1', 'on', 'true', 'yes' }
    if ($thisOn) { return (& $setKey $NativeChoseRrKey $true) }
    if ($otherOn) { return $false }
    return (& $setKey $NativeChoseRrKey $false)
}

# Updates native_chose_rr / native_chose_fg in $Ini after raw victory-settings.txt edits; returns $true if $Ini changed.
function Set-NativeChosenFromKeys([hashtable]$Ini, [string]$Engine, [string[]]$Names, $Entries = $null, [hashtable]$GameIni = @{}) {
    if (-not $Ini -or -not $Names -or -not $Names.Count) { return $false }
    $upper = @($Names | ForEach-Object { "$_".Trim().ToUpperInvariant() })
    $hitRr = @($upper | Where-Object { $_ -in $NativeClassicRrKeys }).Count -gt 0
    $hitFg = @($upper | Where-Object { $_ -in $NativeClassicFgKeys }).Count -gt 0
    if (-not $hitRr -and -not $hitFg) { return $false }
    $map = @{}
    foreach ($e in @($Entries)) { if ($e -and $e.Kind -eq 'setting' -and "$($e.Name)".Trim()) { $map[$e.Name.Trim().ToUpperInvariant()] = "$($e.Value)" } }
    $dirty = $false
    if ($hitRr) {
        if (Test-ClassicHasRr $map $GameIni) { if ($Engine -eq 'native' -and "$($Ini[$NativeChoseRrKey])" -ne '1') { $Ini[$NativeChoseRrKey] = '1'; $dirty = $true } }
        elseif ($Ini.ContainsKey($NativeChoseRrKey)) { $Ini.Remove($NativeChoseRrKey); $dirty = $true }
    }
    if ($hitFg) {
        if (Test-ClassicHasFg $map $GameIni) { if ($Engine -eq 'native' -and "$($Ini[$NativeChoseFgKey])" -ne '1') { $Ini[$NativeChoseFgKey] = '1'; $dirty = $true } }
        elseif ($Ini.ContainsKey($NativeChoseFgKey)) { $Ini.Remove($NativeChoseFgKey); $dirty = $true }
    }
    return $dirty
}

# One-time Play-page line on a player's first start of Native when Classic has unchosen RR or FG on.
function Get-NativeClassicRrFgNotice([string]$Engine, $Place, $Menu, [hashtable]$GameIni = @{}, [hashtable]$LauncherIni = @{}, [bool]$ShownThisRun = $false, [string]$Language = '') {
    if ($Engine -ne 'native') { return '' }
    if (-not (Test-NativeFirstStart $Place)) { return '' }
    if (-not (Test-ClassicHasRrOrFg $Menu $GameIni $LauncherIni)) { return '' }
    if (-not $ShownThisRun -and $LauncherIni -and "$($LauncherIni[$NativeClassicRrFgToldKey])" -eq '1') { return '' }
    return (Get-NativeText 'classic_rr_fg_off' @() $Language)
}

# What the starter files of the Radeon test ask for (PLAY-NATIVE-RADEON.cmd, PLAY-NATIVE-RADEON-RAYS.cmd: XIAOHU_NATIVE_TRY; in a
# package whose VERSION ends in -amd and a number Xiaohu-Launcher.cmd as well), as the
# variables Native's programs get then; $null for any other start. They count for the window that file opened and are written
# nowhere. The two differ in the rays alone, whatever is set elsewhere, and in the word Native writes its record under. Generated
# frames are off in both, also where Classic has them on: its choice would come before the Play page's.
function Get-NativeTry {
    $rays = switch ("$env:XIAOHU_NATIVE_TRY".Trim()) { 'radeon' { 'off' } 'radeon-rays' { 'hardware' } default { '' } }
    if (-not $rays) { return $null }
    return @{ XIAOHU_NATIVE_ANY_CARD = '1'; XIAOHU_NATIVE_RAY_TRACING = $rays; XIAOHU_NATIVE_FRAME_GENERATION = 'off'; XIAOHU_NATIVE_RECORD = $(if ($rays -eq 'off') { 'rays-off' } else { 'rays-on' }) }
}

# ---- Folders ----------------------------------------------------------------------------------------------------

function ConvertTo-PlainPath([string]$Path) {
    if (-not "$Path".Trim()) { return '' }
    $p = $Path.Trim()
    if ($p.StartsWith('\\?\UNC\', [StringComparison]::OrdinalIgnoreCase)) { $p = "\\$($p.Substring(8))" } elseif ($p.StartsWith('\\?\')) { $p = $p.Substring(4) }
    # (A drive keeps its sign: D: alone is the folder a program stands in there.)
    if ($p -match '^[A-Za-z]:$') { $p += '\' }
    try { $p = [IO.Path]::GetFullPath($p).TrimEnd('\') } catch { $p = $p.TrimEnd('\') }
    if ($p -match '^[A-Za-z]:$') { $p += '\' }
    return $p
}
# Whether $Path is $Dir or lies in it.
function Test-PathWithin([string]$Path, [string]$Dir) {
    $p = ConvertTo-PlainPath $Path; $d = ConvertTo-PlainPath $Dir
    if (-not $p -or -not $d) { return $false }
    return $p -ieq $d -or $p.StartsWith("$($d.TrimEnd('\'))\", [StringComparison]::OrdinalIgnoreCase)
}
# Where a link (a symbolic one or a junction) leads, '' for anything else. What OneDrive and its like look after carries the same
# mark in its attributes and leads nowhere: Windows' own word for the kind of link tells them apart.
function Get-LinkTarget([string]$Path) {
    $p = ConvertTo-LongPath $Path
    try { $a = [IO.File]::GetAttributes($p) }
    catch {
        $e = $_.Exception.GetBaseException()
        if ($e -is [IO.FileNotFoundException] -or $e -is [IO.DirectoryNotFoundException] -or (([int]$e.HResult -band 0xFFFF) -in 15, 21, 53, 67, 267, 1231)) { return '' }
        throw $e
    }
    if (-not ($a -band [IO.FileAttributes]::ReparsePoint)) { return '' }
    $i = if ($a -band [IO.FileAttributes]::Directory) { New-Object IO.DirectoryInfo($p) } else { New-Object IO.FileInfo($p) }
    if ("$($i.LinkType)" -notin 'Junction', 'SymbolicLink') { return '' }
    $to = "$(@($i.Target)[0])"
    if (-not $to) { throw "the folder link $Path could not be resolved; check the folder in victory-settings.txt or play with Classic" }
    return $to
}
function Test-LinkFolder([string]$Path) { return [bool](Get-LinkTarget $Path) }
# A path with every link in it followed, as far as it is there. $Seen: for one look at several paths, which share most of their folders.
function Resolve-RealPath([string]$Path, [hashtable]$Seen = @{}) {
    $p = ConvertTo-PlainPath $Path
    for ($n = 0; $p -and $n -lt 40; $n++) {
        $root = if ($p -match '^(?:[A-Za-z]:\\|\\\\[^\\]+\\[^\\]+)') { $Matches[0] } else { [IO.Path]::GetPathRoot($p) }
        $at = $root; $again = $false
        $parts = @($p.Substring($root.Length) -split '\\' | Where-Object { $_ })
        for ($i = 0; $i -lt $parts.Count; $i++) {
            $up = $at; $at = [IO.Path]::Combine($at, $parts[$i])
            if (-not $Seen.ContainsKey($at)) { $Seen[$at] = Get-LinkTarget $at }
            $to = $Seen[$at]
            if (-not $to) { continue }
            $to = $to -replace '^\\\?\?\\', ''
            if (-not [IO.Path]::IsPathRooted($to)) { $to = [IO.Path]::Combine($up, $to) }
            $p = ConvertTo-PlainPath ((@($to.TrimEnd('\')) + @($parts | Select-Object -Skip ($i + 1))) -join '\')
            $again = $true
            break
        }
        if (-not $again) { return $p }
    }
    throw "the folder $Path could not be resolved (too many links); check the folder in victory-settings.txt or play with Classic"
}

# Where Native keeps what is its own, and where Classic has its saves. Trouble: why Native must not start with these folders.
# XIAOHU_NATIVE_DATA_DIR and XIAOHU_NATIVE_CACHE_DIR (victory-settings.txt, else the window) name others.
# (Within one press in the launcher's window, Use-OneAnswer, it is looked for once for the same lines: each look asks the disk some twenty times. Each
# who asks gets a copy of his own.)
function Get-NativePlace($Menu, [string]$Repo) {
    $one = $script:OneAnswer
    if ($one -and -not $one.Asking -and ($null -eq $Menu -or $Menu -is [System.Collections.IDictionary])) {
        if ($one.Clock.ElapsedMilliseconds -gt 1500) { $one.Places.Clear(); $one.Clock.Restart() }   # (a question that stands there meanwhile)
        $key = "$Repo$(if ($Menu) { foreach ($k in $Menu.Keys) { "`n$k=$($Menu[$k])" } })"
        if (-not $one.Places.ContainsKey($key)) {
            $one.Asking = $true
            try { $one.Places[$key] = Get-NativePlace $Menu $Repo } finally { $one.Asking = $false }
        }
        return $one.Places[$key].Clone()
    }
    $o = @{ Home = ''; Data = ''; Cache = ''; Title = ''; Logs = ''; ClassicData = ''; ClassicCache = ''; ClassicIni = ''; ClassicLines = ''; Playthroughs = $false; Trouble = '' }
    $appHome = Resolve-AppHome $Menu $Repo
    $o.Home = "$($appHome.Path)"
    $o.Trouble = Get-FolderTrouble $Menu $Repo
    $o.ClassicData = Get-GameDataDir $Menu $Repo
    $o.ClassicCache = Get-CacheDir (Get-NamedLine 'CACHE_DIR' $Menu) $Repo $Menu
    foreach ($of in @('Data', 'NATIVE_DATA_DIR', 'data-native'), @('Cache', 'NATIVE_CACHE_DIR', 'cache-native')) {
        $named = ''
        foreach ($v in $(if ($Menu) { $Menu["XIAOHU_$($of[1])"] }), [Environment]::GetEnvironmentVariable("XIAOHU_$($of[1])")) { if (-not $named) { $named = "$v".Trim().Trim('"').Trim() } }
        if ($named) {
            $r = Resolve-NamedFolder $named $Repo
            $o[$of[0]] = $r.Path
            if ($r.Why -and -not $o.Trouble) { $o.Trouble = "XIAOHU_$($of[1]): $($r.Why)" }
        } elseif ($o.Home) { $o[$of[0]] = Join-Path $o.Home $of[2] }
    }
    if (-not $o.Trouble -and (-not $o.Data -or -not $o.Cache)) { $o.Trouble = Get-NativeText 'folder_unsure' }
    if ($o.Trouble) { return $o }
    # Neither in one another's, both ways and by whatever links: a folder may well lie on another drive by one.
    $o.Title = Join-Path $o.Data $NativeTitle
    try {
        $seen = @{}
        $own = @($o.Data, $o.Cache | ForEach-Object { Resolve-RealPath $_ $seen })
        $classic = @($o.ClassicData, $o.ClassicCache, (Join-Path $o.Home 'data'), (Join-Path $o.Home 'cache'), (Join-Path $o.Home 'logs') | Where-Object { $_ } | ForEach-Object { Resolve-RealPath $_ $seen })
        # Shaders or saves, as it is, and the way out. (Saves last: they matter more.)
        $shaders = { param($c) Get-NativeText 'folder_shaders' @($own[1], $c, (Get-NativeText 'shader_folder'), (Get-NativeText 'shader_usual')) }
        foreach ($c in @($classic) + $own[0]) { if ((Test-PathWithin $own[1] $c) -or (Test-PathWithin $c $own[1])) { $o.Trouble = & $shaders $c; break } }
        $said = @('XIAOHU_NATIVE_DATA_DIR', 'XIAOHU_DATA_DIR', 'VICTORY_DATA_DIR', 'XIAOHU_CACHE_DIR', 'VICTORY_CACHE_DIR' | Where-Object { "$(if ($Menu) { $Menu[$_] })".Trim() })
        foreach ($c in $classic) { if ((Test-PathWithin $own[0] $c) -or (Test-PathWithin $c $own[0])) { $o.Trouble = Get-NativeText 'folder_saves' @($own[0], $c, $(if ($said.Count) { $said -join ', ' } else { 'XIAOHU_NATIVE_DATA_DIR' })); break } }
        if (Test-LinkFolder $o.Title) { $o.Trouble = Get-NativeText 'folder_same' @($o.Title) }
    } catch { $o.Trouble = "$(Get-NativeText 'folder_unsure') $($_.Exception.GetBaseException().Message)" }
    # Off in Classic without a word from the player (ON_BY_DEFAULT in playthroughs.rs).
    $o.Playthroughs = (Get-NamedLine 'PLAYTHROUGHS' $Menu) -in '1', 'on', 'true', 'yes'
    $o.Logs = Join-Path $o.Data 'logs'
    $o.ClassicIni = Get-TitleIniPath $Menu $Repo
    # (Where this folder has no file of lines yet, Classic takes the one in its home.)
    $o.ClassicLines = Join-Path $Repo 'victory-settings.txt'
    if (-not [IO.File]::Exists($o.ClassicLines) -and [IO.File]::Exists((Join-Path $o.Home 'victory-settings.txt'))) { $o.ClassicLines = Join-Path $o.Home 'victory-settings.txt' }
    return $o
}

# May $Engine keep its shaders in $Named? '' is the usual place. Path: the folder to be written into the file ('' for the usual place);
# Why: words for the player where it may not. A drive itself, or a folder with other things in it, gets a folder of its own inside:
# a cache may be deleted at any time, and the player's own files must not lie in one. Nothing is moved or deleted; of what is made to
# try whether it can be written, only that goes again. $FreeMB: tests.
function Test-ShaderFolder([string]$Engine, [string]$Named, $Menu, [string]$Repo, [string]$GameDir = '', [int64]$FreeMB = -2) {
    $o = @{ Path = ''; Why = '' }
    if (-not "$Named".Trim()) { return $o }
    $native = $Engine -eq 'native'
    $r = Resolve-NamedFolder $Named $Repo
    if ($r.Why -or -not $r.Path) { $o.Why = Get-NativeText 'shader_write' @($Named, "$($r.Why)"); return $o }
    $path = $r.Path; $made = @()
    try {
        $long = ConvertTo-LongPath $path 300
        $other = $path -eq [IO.Path]::GetPathRoot($path) -or ([IO.Directory]::Exists($long) -and [IO.Directory]::GetFileSystemEntries($long).Length -and -not @('pipelines', 'shaders' | Where-Object { [IO.Directory]::Exists("$long\$_") }).Count)
        if ($other) { $path = Join-Path $path $(if ($native) { 'Xiaohu-Shaders-Native' } else { 'Xiaohu-Shaders-Classic' }) }
        # In no folder of the other engine, of the saves or of the game, nor around one, by whatever links.
        $place = Get-NativePlace $Menu $Repo
        $far = @($place.Data, $place.ClassicData, $place.Logs, (Join-Path $place.Home 'data'), (Join-Path $place.Home 'logs'), $GameDir)
        $far += if ($native) { @($place.ClassicCache, (Join-Path $place.Home 'cache')) } else { @($place.Cache, (Join-Path $place.Home 'cache-native')) }
        $far = @($far | Where-Object { $_ })
        $real = Resolve-RealPath $path
        foreach ($f in $far) { $x = Resolve-RealPath $f; if ((Test-PathWithin $real $x) -or (Test-PathWithin $x $real)) { $o.Why = Get-NativeText 'shader_inside' @($path, $f); return $o } }
        # Room: what this engine still has to make there.
        $drive = Get-DriveRootFromPath $path
        $need = [Math]::Max([int64]1024, [int64]$(if ($native) { $NativePipelinesMB } else { 6144 }) - (Get-FolderMB (Join-Path $path 'pipelines')))
        $free = if ($FreeMB -ge -1) { $FreeMB } else { Get-FreeDriveMB $drive }
        if ($free -ge 0 -and $free -lt $need) { $o.Why = Get-NativeText 'shader_room' @($drive, (Format-NativeGB $need), (Format-NativeGB $free)); return $o }
        for ($d = $path; $d -and -not [IO.Directory]::Exists((ConvertTo-LongPath $d 300)); $d = [IO.Path]::GetDirectoryName($d)) { $made += $d }
        [void][IO.Directory]::CreateDirectory((ConvertTo-LongPath $path 300))
        $try = ConvertTo-LongPath (Join-Path $path ".xiaohu-try-$([guid]::NewGuid().ToString('N'))") 300
        [IO.File]::WriteAllText($try, 'x'); [IO.File]::Delete($try)
        $o.Path = $path
    } catch { $o.Why = Get-NativeText 'shader_write' @($path, $_.Exception.GetBaseException().Message) }
    # (Only folders made here, and only empty ones: Delete without its second word refuses any other.)
    finally { if ($o.Why) { foreach ($d in $made) { try { [IO.Directory]::Delete((ConvertTo-LongPath $d 300)) } catch { break } } } }
    return $o
}

# Asked before every write: throws for a path that is not in Native's own folders.
function Assert-NativeWrite([string]$Path, $Place) {
    if ($Place.Trouble) { throw $Place.Trouble }
    if (-not (Test-PathWithin $Path $Place.Data) -and -not (Test-PathWithin $Path $Place.Cache)) { throw "refusing to write outside Native's own folders: $Path" }
    # (By whatever link: a folder with a name of ours may lead there.)
    if ($Place.ClassicData -and ((Test-PathWithin $Path $Place.ClassicData) -or (Test-PathWithin (Resolve-RealPath $Path) (Resolve-RealPath $Place.ClassicData)))) { throw "refusing to write where Classic keeps its saves: $Path" }
}

# ---- The saves: one copy, one way -------------------------------------------------------------------------------
# Read as Classic reads them (crates\xiaohu-hle\src\modules\xgamesave.rs, playthroughs.rs; apps\xiaohu\src\run.rs). What cannot
# be read, or can be meant in two ways, stops the start with words for the player: a new game in its place would look like
# lost saves.

# file, dir or none. Anything but "it is not there" is an error, and not an empty folder.
function Get-PathKind([string]$Path) {
    try { $a = [IO.File]::GetAttributes((ConvertTo-LongPath $Path 300)) }
    catch {
        $e = $_.Exception.GetBaseException()
        if ($e -is [IO.FileNotFoundException] -or $e -is [IO.DirectoryNotFoundException]) { return 'none' }
        throw $e
    }
    if ($a -band [IO.FileAttributes]::Directory) { return 'dir' }
    return 'file'
}
function Get-SubFolders([string]$Dir) { if ((Get-PathKind $Dir) -eq 'dir') { return @([IO.Directory]::GetDirectories((ConvertTo-LongPath $Dir 300))) }; return @() }
# Whether there is a file anywhere in a folder. (Asked whole, not one by one: a search that is left half way keeps the folder
# open for a while, and Windows then moves no folder around it.)
function Test-FileInside([string]$Dir) {
    if ((Get-PathKind $Dir) -ne 'dir') { return $false }
    if ([IO.Directory]::GetFiles((ConvertTo-LongPath $Dir 300)).Length) { return $true }
    foreach ($d in Get-SubFolders $Dir) { if (Test-FileInside $d) { return $true } }
    return $false
}

# Something lies where Native needs a folder, and is none: a file, or a link that leads to no folder (its drive is not connected, or the folder is gone).
# Native's program stops at either with "a file that already exists" (os error 183) and at every new start again, so the launcher looks first.
# In every language here and not in locales\, as victory.exe is built from those.
$NativeBlockSaid = @{
    'en' = @{
        link         = '{0} is a link to {1}, and there is no folder there now. Native needs a folder here.'
        link_shut    = '{0} is a link to {1}, and that place cannot be opened now. Native needs a folder here.'
        file         = '{0} is a file ({1} bytes). Native needs a folder here.'
        do_link      = 'If that drive is not connected, connect it and press "{0}". If the folder is gone for good, rename the link: Native then makes a new folder here.'
        do_file      = 'Rename the file and press "{0}": Native then makes the folder itself.'
        do_link_self = 'If that drive is not connected, connect it and press "{0}". Otherwise put the link right yourself: other files of yours may belong to it, so the launcher does not touch it.'
        do_file_self = 'Rename the file yourself and press "{0}". The launcher does not touch it, as it lies outside Native''s own folders.'
        btn          = 'Rename it to {0}'
        ask_link     = 'Rename the link {0} to {1}?\n\nNothing is deleted, and the link keeps its target. Native then makes a new folder here. What lies behind the link (saves, settings or shaders) is not in it. To use it again later, move the new folder away and give the link its old name.'
        ask_file     = 'Rename the file {0} to {1}?\n\nNothing is deleted. Native then makes its folder here.'
        done         = 'Renamed to {0}. You can start the game now.'
        changed      = 'It has changed in the meantime, so nothing was renamed. Please start the game again.'
        failed       = 'It could not be renamed: {0}'
        do_whole     = 'Your saves, settings and shaders of Classic and Native are behind this link. They come back with the drive: connect it and press "{0}". If the drive is gone for good, rename the link: an empty folder is then made here, and you start without them.'
        ask_whole    = 'Rename the link {0} to {1}?\n\nYour saves, settings and shaders of Classic and Native are behind it, in {2}. If you can connect that drive again, choose No and do that first.\n\nNothing is deleted, and the link keeps its target. An empty folder is made here, and you start without those saves. To get them back later, connect the drive, move the new folder away and give the link its old name.'
    }
    'de' = @{
        link         = '{0} ist eine Verkn\u00fcpfung zu {1}, und dort ist jetzt kein Ordner. Native braucht hier einen Ordner.'
        link_shut    = '{0} ist eine Verkn\u00fcpfung zu {1}, und dieser Ort l\u00e4sst sich jetzt nicht \u00f6ffnen. Native braucht hier einen Ordner.'
        file         = '{0} ist eine Datei ({1} Bytes). Native braucht hier einen Ordner.'
        do_link      = 'Ist das Laufwerk nicht angeschlossen, schlie\u00df es an und dr\u00fccke \u201e{0}\u201c. Gibt es den Ordner nicht mehr, benenne die Verkn\u00fcpfung um: Native legt dann hier einen neuen Ordner an.'
        do_file      = 'Benenne die Datei um und dr\u00fccke \u201e{0}\u201c: Native legt den Ordner dann selbst an.'
        do_link_self = 'Ist das Laufwerk nicht angeschlossen, schlie\u00df es an und dr\u00fccke \u201e{0}\u201c. Sonst bring die Verkn\u00fcpfung selbst in Ordnung: Es k\u00f6nnen noch andere Dateien von dir daran h\u00e4ngen, darum \u00e4ndert der Launcher sie nicht.'
        do_file_self = 'Benenne die Datei selbst um und dr\u00fccke \u201e{0}\u201c. Der Launcher \u00e4ndert sie nicht, weil sie au\u00dferhalb der Ordner von Native liegt.'
        btn          = 'In {0} umbenennen'
        ask_link     = 'Die Verkn\u00fcpfung {0} in {1} umbenennen?\n\nEs wird nichts gel\u00f6scht, und die Verkn\u00fcpfung beh\u00e4lt ihr Ziel. Native legt dann hier einen neuen Ordner an. Was hinter der Verkn\u00fcpfung liegt (Spielst\u00e4nde, Einstellungen oder Shader), ist darin nicht enthalten. Willst du es sp\u00e4ter wieder nutzen, verschiebe den neuen Ordner und gib der Verkn\u00fcpfung ihren alten Namen zur\u00fcck.'
        ask_file     = 'Die Datei {0} in {1} umbenennen?\n\nEs wird nichts gel\u00f6scht. Native legt dann hier seinen Ordner an.'
        done         = 'In {0} umbenannt. Du kannst das Spiel jetzt starten.'
        changed      = 'Inzwischen hat sich dort etwas ge\u00e4ndert, darum wurde nichts umbenannt. Bitte starte das Spiel noch einmal.'
        failed       = 'Das Umbenennen hat nicht geklappt: {0}'
        do_whole     = 'Deine Spielst\u00e4nde, Einstellungen und Shader von Classic und Native liegen hinter dieser Verkn\u00fcpfung. Sie sind mit dem Laufwerk wieder da: Schlie\u00df es an und dr\u00fccke \u201e{0}\u201c. Gibt es das Laufwerk nicht mehr, benenne die Verkn\u00fcpfung um: Dann wird hier ein leerer Ordner angelegt, und du f\u00e4ngst ohne sie an.'
        ask_whole    = 'Die Verkn\u00fcpfung {0} in {1} umbenennen?\n\nDeine Spielst\u00e4nde, Einstellungen und Shader von Classic und Native liegen dahinter, in {2}. Kannst du das Laufwerk wieder anschlie\u00dfen, w\u00e4hle Nein und tu das zuerst.\n\nEs wird nichts gel\u00f6scht, und die Verkn\u00fcpfung beh\u00e4lt ihr Ziel. Hier wird ein leerer Ordner angelegt, und du f\u00e4ngst ohne diese Spielst\u00e4nde an. Um sie sp\u00e4ter zur\u00fcckzuholen, schlie\u00df das Laufwerk an, verschiebe den neuen Ordner und gib der Verkn\u00fcpfung ihren alten Namen zur\u00fcck.'
    }
    'es' = @{
        link         = '{0} es un enlace a {1}, y ahora no hay ninguna carpeta all\u00ed. Native necesita una carpeta aqu\u00ed.'
        link_shut    = '{0} es un enlace a {1}, y ahora no se puede abrir esa ubicaci\u00f3n. Native necesita una carpeta aqu\u00ed.'
        file         = '{0} es un archivo ({1} bytes). Native necesita una carpeta aqu\u00ed.'
        do_link      = 'Si esa unidad no est\u00e1 conectada, con\u00e9ctala y pulsa \u00ab{0}\u00bb. Si la carpeta ya no existe, cambia el nombre del enlace: Native crear\u00e1 aqu\u00ed una carpeta nueva.'
        do_file      = 'Cambia el nombre del archivo y pulsa \u00ab{0}\u00bb: Native crear\u00e1 la carpeta por s\u00ed mismo.'
        do_link_self = 'Si esa unidad no est\u00e1 conectada, con\u00e9ctala y pulsa \u00ab{0}\u00bb. Si no, arregla t\u00fa el enlace: puede que otros archivos tuyos dependan de \u00e9l, por eso el launcher no lo toca.'
        do_file_self = 'Cambia t\u00fa el nombre del archivo y pulsa \u00ab{0}\u00bb. El launcher no lo toca porque est\u00e1 fuera de las carpetas de Native.'
        btn          = 'Cambiar el nombre a {0}'
        ask_link     = '\u00bfCambiar el nombre del enlace {0} a {1}?\n\nNo se borra nada y el enlace conserva su destino. Native crear\u00e1 aqu\u00ed una carpeta nueva. Lo que hay detr\u00e1s del enlace (partidas, ajustes o shaders) no estar\u00e1 en ella. Para volver a usarlo m\u00e1s adelante, mueve la carpeta nueva a otro sitio y devuelve al enlace su nombre anterior.'
        ask_file     = '\u00bfCambiar el nombre del archivo {0} a {1}?\n\nNo se borra nada. Native crear\u00e1 aqu\u00ed su carpeta.'
        done         = 'El nombre ahora es {0}. Ya puedes iniciar el juego.'
        changed      = 'Algo ha cambiado mientras tanto, as\u00ed que no se ha cambiado ning\u00fan nombre. Inicia el juego otra vez.'
        failed       = 'No se pudo cambiar el nombre: {0}'
        do_whole     = 'Tus partidas, ajustes y shaders de Classic y Native est\u00e1n detr\u00e1s de este enlace. Vuelven con la unidad: con\u00e9ctala y pulsa \u00ab{0}\u00bb. Si ya no tienes esa unidad, cambia el nombre del enlace: se crear\u00e1 aqu\u00ed una carpeta vac\u00eda y empezar\u00e1s sin ellos.'
        ask_whole    = '\u00bfCambiar el nombre del enlace {0} a {1}?\n\nTus partidas, ajustes y shaders de Classic y Native est\u00e1n detr\u00e1s de \u00e9l, en {2}. Si puedes volver a conectar esa unidad, elige No y hazlo primero.\n\nNo se borra nada y el enlace conserva su destino. Se crear\u00e1 aqu\u00ed una carpeta vac\u00eda y empezar\u00e1s sin esas partidas. Para recuperarlas m\u00e1s adelante, conecta la unidad, mueve la carpeta nueva a otro sitio y devuelve al enlace su nombre anterior.'
    }
    'fr' = @{
        link         = '{0} est un lien vers {1}, et il n''y a plus de dossier \u00e0 cet endroit. Native a besoin d''un dossier ici.'
        link_shut    = '{0} est un lien vers {1}, et cet emplacement ne peut pas \u00eatre ouvert pour le moment. Native a besoin d''un dossier ici.'
        file         = '{0} est un fichier ({1} octets). Native a besoin d''un dossier ici.'
        do_link      = 'Si ce disque n''est pas branch\u00e9, branche-le et appuie sur \u00ab {0} \u00bb. Si le dossier n''existe plus, renomme le lien : Native cr\u00e9era alors un nouveau dossier ici.'
        do_file      = 'Renomme le fichier et appuie sur \u00ab {0} \u00bb : Native cr\u00e9era alors le dossier lui-m\u00eame.'
        do_link_self = 'Si ce disque n''est pas branch\u00e9, branche-le et appuie sur \u00ab {0} \u00bb. Sinon, r\u00e9pare le lien toi-m\u00eame : d''autres fichiers \u00e0 toi peuvent en d\u00e9pendre, le launcher n''y touche donc pas.'
        do_file_self = 'Renomme le fichier toi-m\u00eame et appuie sur \u00ab {0} \u00bb. Le launcher n''y touche pas, car il se trouve en dehors des dossiers de Native.'
        btn          = 'Renommer en {0}'
        ask_link     = 'Renommer le lien {0} en {1} ?\n\nRien n''est supprim\u00e9, et le lien garde sa cible. Native cr\u00e9era alors un nouveau dossier ici. Ce qui se trouve derri\u00e8re le lien (sauvegardes, r\u00e9glages ou shaders) n''y sera pas. Pour t''en resservir plus tard, d\u00e9place le nouveau dossier et redonne au lien son ancien nom.'
        ask_file     = 'Renommer le fichier {0} en {1} ?\n\nRien n''est supprim\u00e9. Native cr\u00e9era alors son dossier ici.'
        done         = 'Renomm\u00e9 en {0}. Tu peux lancer le jeu maintenant.'
        changed      = 'Quelque chose a chang\u00e9 entre-temps, rien n''a donc \u00e9t\u00e9 renomm\u00e9. Relance le jeu.'
        failed       = 'Impossible de renommer : {0}'
        do_whole     = 'Tes sauvegardes, r\u00e9glages et shaders de Classic et de Native se trouvent derri\u00e8re ce lien. Ils reviennent avec le disque : branche-le et appuie sur \u00ab {0} \u00bb. Si tu n''as plus ce disque, renomme le lien : un dossier vide sera cr\u00e9\u00e9 ici, et tu commenceras sans eux.'
        ask_whole    = 'Renommer le lien {0} en {1} ?\n\nTes sauvegardes, r\u00e9glages et shaders de Classic et de Native se trouvent derri\u00e8re, dans {2}. Si tu peux rebrancher ce disque, choisis Non et fais-le d''abord.\n\nRien n''est supprim\u00e9, et le lien garde sa cible. Un dossier vide sera cr\u00e9\u00e9 ici, et tu commenceras sans ces sauvegardes. Pour les retrouver plus tard, branche le disque, d\u00e9place le nouveau dossier et redonne au lien son ancien nom.'
    }
    'it' = @{
        link         = '{0} \u00e8 un collegamento a {1}, e ora l\u00ec non c''\u00e8 nessuna cartella. Native ha bisogno di una cartella qui.'
        link_shut    = '{0} \u00e8 un collegamento a {1}, e ora quella posizione non si pu\u00f2 aprire. Native ha bisogno di una cartella qui.'
        file         = '{0} \u00e8 un file ({1} byte). Native ha bisogno di una cartella qui.'
        do_link      = 'Se quell''unit\u00e0 non \u00e8 collegata, collegala e premi "{0}". Se la cartella non esiste pi\u00f9, rinomina il collegamento: Native creer\u00e0 qui una nuova cartella.'
        do_file      = 'Rinomina il file e premi "{0}": Native creer\u00e0 da solo la cartella.'
        do_link_self = 'Se quell''unit\u00e0 non \u00e8 collegata, collegala e premi "{0}". Altrimenti sistema tu il collegamento: altri tuoi file potrebbero dipenderne, quindi il launcher non lo tocca.'
        do_file_self = 'Rinomina tu il file e premi "{0}". Il launcher non lo tocca, perch\u00e9 si trova fuori dalle cartelle di Native.'
        btn          = 'Rinomina in {0}'
        ask_link     = 'Rinominare il collegamento {0} in {1}?\n\nNon viene eliminato nulla e il collegamento mantiene la sua destinazione. Native creer\u00e0 qui una nuova cartella. Ci\u00f2 che si trova dietro il collegamento (salvataggi, impostazioni o shader) non ci sar\u00e0. Per usarlo di nuovo in seguito, sposta la nuova cartella e ridai al collegamento il vecchio nome.'
        ask_file     = 'Rinominare il file {0} in {1}?\n\nNon viene eliminato nulla. Native creer\u00e0 qui la sua cartella.'
        done         = 'Rinominato in {0}. Ora puoi avviare il gioco.'
        changed      = 'Nel frattempo qualcosa \u00e8 cambiato, quindi non \u00e8 stato rinominato nulla. Avvia di nuovo il gioco.'
        failed       = 'Impossibile rinominare: {0}'
        do_whole     = 'I tuoi salvataggi, le impostazioni e gli shader di Classic e Native si trovano dietro questo collegamento. Tornano insieme all''unit\u00e0: collegala e premi "{0}". Se non hai pi\u00f9 quell''unit\u00e0, rinomina il collegamento: qui verr\u00e0 creata una cartella vuota e inizierai senza di essi.'
        ask_whole    = 'Rinominare il collegamento {0} in {1}?\n\nI tuoi salvataggi, le impostazioni e gli shader di Classic e Native si trovano l\u00ec dietro, in {2}. Se puoi ricollegare quell''unit\u00e0, scegli No e fallo prima.\n\nNon viene eliminato nulla e il collegamento mantiene la sua destinazione. Qui verr\u00e0 creata una cartella vuota e inizierai senza quei salvataggi. Per riaverli in seguito, collega l''unit\u00e0, sposta la nuova cartella e ridai al collegamento il vecchio nome.'
    }
    'pl' = @{
        link         = '{0} to \u0142\u0105cze do {1}, a tam nie ma teraz \u017cadnego folderu. Native potrzebuje tu folderu.'
        link_shut    = '{0} to \u0142\u0105cze do {1}, a tego miejsca nie mo\u017cna teraz otworzy\u0107. Native potrzebuje tu folderu.'
        file         = '{0} to plik (bajty: {1}). Native potrzebuje tu folderu.'
        do_link      = 'Je\u015bli ten dysk nie jest pod\u0142\u0105czony, pod\u0142\u0105cz go i naci\u015bnij \u201e{0}\u201d. Je\u015bli folderu ju\u017c nie ma, zmie\u0144 nazw\u0119 \u0142\u0105cza: Native utworzy tu wtedy nowy folder.'
        do_file      = 'Zmie\u0144 nazw\u0119 pliku i naci\u015bnij \u201e{0}\u201d: Native sam utworzy wtedy folder.'
        do_link_self = 'Je\u015bli ten dysk nie jest pod\u0142\u0105czony, pod\u0142\u0105cz go i naci\u015bnij \u201e{0}\u201d. W przeciwnym razie napraw \u0142\u0105cze samodzielnie: mog\u0105 od niego zale\u017ce\u0107 inne twoje pliki, dlatego launcher go nie rusza.'
        do_file_self = 'Zmie\u0144 nazw\u0119 pliku samodzielnie i naci\u015bnij \u201e{0}\u201d. Launcher go nie rusza, bo le\u017cy poza folderami Native.'
        btn          = 'Zmie\u0144 nazw\u0119 na {0}'
        ask_link     = 'Zmieni\u0107 nazw\u0119 \u0142\u0105cza {0} na {1}?\n\nNic nie zostanie usuni\u0119te, a \u0142\u0105cze zachowa sw\u00f3j cel. Native utworzy tu wtedy nowy folder. Nie b\u0119dzie w nim tego, co znajduje si\u0119 za \u0142\u0105czem (zapis\u00f3w gry, ustawie\u0144 lub shader\u00f3w). Aby p\u00f3\u017aniej zn\u00f3w z tego korzysta\u0107, przenie\u015b nowy folder w inne miejsce i przywr\u00f3\u0107 \u0142\u0105czu dawn\u0105 nazw\u0119.'
        ask_file     = 'Zmieni\u0107 nazw\u0119 pliku {0} na {1}?\n\nNic nie zostanie usuni\u0119te. Native utworzy tu wtedy sw\u00f3j folder.'
        done         = 'Nowa nazwa to {0}. Mo\u017cesz teraz uruchomi\u0107 gr\u0119.'
        changed      = 'W mi\u0119dzyczasie co\u015b si\u0119 zmieni\u0142o, wi\u0119c nie zmieniono \u017cadnej nazwy. Uruchom gr\u0119 ponownie.'
        failed       = 'Nie uda\u0142o si\u0119 zmieni\u0107 nazwy: {0}'
        do_whole     = 'Twoje zapisy gry, ustawienia i shadery z Classic i Native znajduj\u0105 si\u0119 za tym \u0142\u0105czem. Wr\u00f3c\u0105 razem z dyskiem: pod\u0142\u0105cz go i naci\u015bnij \u201e{0}\u201d. Je\u015bli nie masz ju\u017c tego dysku, zmie\u0144 nazw\u0119 \u0142\u0105cza: powstanie tu pusty folder i zaczniesz bez nich.'
        ask_whole    = 'Zmieni\u0107 nazw\u0119 \u0142\u0105cza {0} na {1}?\n\nTwoje zapisy gry, ustawienia i shadery z Classic i Native znajduj\u0105 si\u0119 za nim, w {2}. Je\u015bli mo\u017cesz ponownie pod\u0142\u0105czy\u0107 ten dysk, wybierz Nie i zr\u00f3b to najpierw.\n\nNic nie zostanie usuni\u0119te, a \u0142\u0105cze zachowa sw\u00f3j cel. Powstanie tu pusty folder i zaczniesz bez tych zapis\u00f3w. Aby je p\u00f3\u017aniej odzyska\u0107, pod\u0142\u0105cz dysk, przenie\u015b nowy folder w inne miejsce i przywr\u00f3\u0107 \u0142\u0105czu dawn\u0105 nazw\u0119.'
    }
    'pt-BR' = @{
        link         = '{0} \u00e9 um link para {1}, e agora n\u00e3o h\u00e1 nenhuma pasta l\u00e1. O Native precisa de uma pasta aqui.'
        link_shut    = '{0} \u00e9 um link para {1}, e agora n\u00e3o \u00e9 poss\u00edvel abrir esse local. O Native precisa de uma pasta aqui.'
        file         = '{0} \u00e9 um arquivo ({1} bytes). O Native precisa de uma pasta aqui.'
        do_link      = 'Se essa unidade n\u00e3o estiver conectada, conecte-a e clique em "{0}". Se a pasta n\u00e3o existe mais, renomeie o link: o Native criar\u00e1 uma pasta nova aqui.'
        do_file      = 'Renomeie o arquivo e clique em "{0}": o pr\u00f3prio Native criar\u00e1 a pasta.'
        do_link_self = 'Se essa unidade n\u00e3o estiver conectada, conecte-a e clique em "{0}". Caso contr\u00e1rio, corrija voc\u00ea mesmo o link: outros arquivos seus podem depender dele, por isso o launcher n\u00e3o mexe nele.'
        do_file_self = 'Renomeie voc\u00ea mesmo o arquivo e clique em "{0}". O launcher n\u00e3o mexe nele, pois ele fica fora das pastas do Native.'
        btn          = 'Renomear para {0}'
        ask_link     = 'Renomear o link {0} para {1}?\n\nNada \u00e9 apagado, e o link mant\u00e9m o destino. O Native criar\u00e1 uma pasta nova aqui. O que est\u00e1 por tr\u00e1s do link (saves, configura\u00e7\u00f5es ou shaders) n\u00e3o estar\u00e1 nela. Para usar o link de novo mais tarde, mova a pasta nova para outro lugar e devolva ao link o nome antigo.'
        ask_file     = 'Renomear o arquivo {0} para {1}?\n\nNada \u00e9 apagado. O Native criar\u00e1 a pasta dele aqui.'
        done         = 'Renomeado para {0}. Voc\u00ea j\u00e1 pode iniciar o jogo.'
        changed      = 'Algo mudou nesse meio-tempo, ent\u00e3o nada foi renomeado. Inicie o jogo de novo.'
        failed       = 'N\u00e3o foi poss\u00edvel renomear: {0}'
        do_whole     = 'Seus saves, configura\u00e7\u00f5es e shaders do Classic e do Native est\u00e3o por tr\u00e1s deste link. Eles voltam com a unidade: conecte-a e clique em "{0}". Se voc\u00ea n\u00e3o tem mais essa unidade, renomeie o link: uma pasta vazia ser\u00e1 criada aqui, e voc\u00ea come\u00e7ar\u00e1 sem eles.'
        ask_whole    = 'Renomear o link {0} para {1}?\n\nSeus saves, configura\u00e7\u00f5es e shaders do Classic e do Native est\u00e3o por tr\u00e1s dele, em {2}. Se voc\u00ea puder conectar essa unidade de novo, escolha N\u00e3o e fa\u00e7a isso primeiro.\n\nNada \u00e9 apagado, e o link mant\u00e9m o destino. Uma pasta vazia ser\u00e1 criada aqui, e voc\u00ea come\u00e7ar\u00e1 sem esses saves. Para recuper\u00e1-los mais tarde, conecte a unidade, mova a pasta nova para outro lugar e devolva ao link o nome antigo.'
    }
    'ru' = @{
        link         = '{0} \u2014 \u044d\u0442\u043e \u0441\u0441\u044b\u043b\u043a\u0430 \u043d\u0430 {1}, \u043d\u043e \u043f\u0430\u043f\u043a\u0438 \u0442\u0430\u043c \u0441\u0435\u0439\u0447\u0430\u0441 \u043d\u0435\u0442. Native \u043d\u0443\u0436\u043d\u0430 \u0437\u0434\u0435\u0441\u044c \u043f\u0430\u043f\u043a\u0430.'
        link_shut    = '{0} \u2014 \u044d\u0442\u043e \u0441\u0441\u044b\u043b\u043a\u0430 \u043d\u0430 {1}, \u043d\u043e \u043e\u0442\u043a\u0440\u044b\u0442\u044c \u044d\u0442\u043e \u043c\u0435\u0441\u0442\u043e \u0441\u0435\u0439\u0447\u0430\u0441 \u043d\u0435\u043b\u044c\u0437\u044f. Native \u043d\u0443\u0436\u043d\u0430 \u0437\u0434\u0435\u0441\u044c \u043f\u0430\u043f\u043a\u0430.'
        file         = '{0} \u2014 \u044d\u0442\u043e \u0444\u0430\u0439\u043b (\u0440\u0430\u0437\u043c\u0435\u0440 \u0432 \u0431\u0430\u0439\u0442\u0430\u0445: {1}). Native \u043d\u0443\u0436\u043d\u0430 \u0437\u0434\u0435\u0441\u044c \u043f\u0430\u043f\u043a\u0430.'
        do_link      = '\u0415\u0441\u043b\u0438 \u044d\u0442\u043e\u0442 \u0434\u0438\u0441\u043a \u043d\u0435 \u043f\u043e\u0434\u043a\u043b\u044e\u0447\u0451\u043d, \u043f\u043e\u0434\u043a\u043b\u044e\u0447\u0438\u0442\u0435 \u0435\u0433\u043e \u0438 \u043d\u0430\u0436\u043c\u0438\u0442\u0435 \u00ab{0}\u00bb. \u0415\u0441\u043b\u0438 \u043f\u0430\u043f\u043a\u0438 \u0431\u043e\u043b\u044c\u0448\u0435 \u043d\u0435\u0442, \u043f\u0435\u0440\u0435\u0438\u043c\u0435\u043d\u0443\u0439\u0442\u0435 \u0441\u0441\u044b\u043b\u043a\u0443: \u0442\u043e\u0433\u0434\u0430 Native \u0441\u043e\u0437\u0434\u0430\u0441\u0442 \u0437\u0434\u0435\u0441\u044c \u043d\u043e\u0432\u0443\u044e \u043f\u0430\u043f\u043a\u0443.'
        do_file      = '\u041f\u0435\u0440\u0435\u0438\u043c\u0435\u043d\u0443\u0439\u0442\u0435 \u0444\u0430\u0439\u043b \u0438 \u043d\u0430\u0436\u043c\u0438\u0442\u0435 \u00ab{0}\u00bb: \u0442\u043e\u0433\u0434\u0430 Native \u0441\u0430\u043c \u0441\u043e\u0437\u0434\u0430\u0441\u0442 \u043f\u0430\u043f\u043a\u0443.'
        do_link_self = '\u0415\u0441\u043b\u0438 \u044d\u0442\u043e\u0442 \u0434\u0438\u0441\u043a \u043d\u0435 \u043f\u043e\u0434\u043a\u043b\u044e\u0447\u0451\u043d, \u043f\u043e\u0434\u043a\u043b\u044e\u0447\u0438\u0442\u0435 \u0435\u0433\u043e \u0438 \u043d\u0430\u0436\u043c\u0438\u0442\u0435 \u00ab{0}\u00bb. \u0418\u043d\u0430\u0447\u0435 \u0438\u0441\u043f\u0440\u0430\u0432\u044c\u0442\u0435 \u0441\u0441\u044b\u043b\u043a\u0443 \u0441\u0430\u043c\u0438: \u043e\u0442 \u043d\u0435\u0451 \u043c\u043e\u0433\u0443\u0442 \u0437\u0430\u0432\u0438\u0441\u0435\u0442\u044c \u0438 \u0434\u0440\u0443\u0433\u0438\u0435 \u0432\u0430\u0448\u0438 \u0444\u0430\u0439\u043b\u044b, \u043f\u043e\u044d\u0442\u043e\u043c\u0443 \u043b\u0430\u0443\u043d\u0447\u0435\u0440 \u0435\u0451 \u043d\u0435 \u0442\u0440\u043e\u0433\u0430\u0435\u0442.'
        do_file_self = '\u041f\u0435\u0440\u0435\u0438\u043c\u0435\u043d\u0443\u0439\u0442\u0435 \u0444\u0430\u0439\u043b \u0441\u0430\u043c\u0438 \u0438 \u043d\u0430\u0436\u043c\u0438\u0442\u0435 \u00ab{0}\u00bb. \u041b\u0430\u0443\u043d\u0447\u0435\u0440 \u0435\u0433\u043e \u043d\u0435 \u0442\u0440\u043e\u0433\u0430\u0435\u0442, \u043f\u043e\u0442\u043e\u043c\u0443 \u0447\u0442\u043e \u043e\u043d \u043b\u0435\u0436\u0438\u0442 \u0432\u043d\u0435 \u043f\u0430\u043f\u043e\u043a Native.'
        btn          = '\u041f\u0435\u0440\u0435\u0438\u043c\u0435\u043d\u043e\u0432\u0430\u0442\u044c \u0432 {0}'
        ask_link     = '\u041f\u0435\u0440\u0435\u0438\u043c\u0435\u043d\u043e\u0432\u0430\u0442\u044c \u0441\u0441\u044b\u043b\u043a\u0443 {0} \u0432 {1}?\n\n\u041d\u0438\u0447\u0435\u0433\u043e \u043d\u0435 \u0443\u0434\u0430\u043b\u044f\u0435\u0442\u0441\u044f, \u0438 \u0441\u0441\u044b\u043b\u043a\u0430 \u043f\u043e-\u043f\u0440\u0435\u0436\u043d\u0435\u043c\u0443 \u0432\u0435\u0434\u0451\u0442 \u0442\u0443\u0434\u0430 \u0436\u0435. Native \u0441\u043e\u0437\u0434\u0430\u0441\u0442 \u0437\u0434\u0435\u0441\u044c \u043d\u043e\u0432\u0443\u044e \u043f\u0430\u043f\u043a\u0443. \u0422\u043e\u0433\u043e, \u0447\u0442\u043e \u043b\u0435\u0436\u0438\u0442 \u0437\u0430 \u0441\u0441\u044b\u043b\u043a\u043e\u0439 (\u0441\u043e\u0445\u0440\u0430\u043d\u0435\u043d\u0438\u0439, \u043d\u0430\u0441\u0442\u0440\u043e\u0435\u043a \u0438\u043b\u0438 \u0448\u0435\u0439\u0434\u0435\u0440\u043e\u0432), \u0432 \u043d\u0435\u0439 \u043d\u0435 \u0431\u0443\u0434\u0435\u0442. \u0427\u0442\u043e\u0431\u044b \u043f\u043e\u0442\u043e\u043c \u0441\u043d\u043e\u0432\u0430 \u044d\u0442\u0438\u043c \u043f\u043e\u043b\u044c\u0437\u043e\u0432\u0430\u0442\u044c\u0441\u044f, \u043f\u0435\u0440\u0435\u043c\u0435\u0441\u0442\u0438\u0442\u0435 \u043d\u043e\u0432\u0443\u044e \u043f\u0430\u043f\u043a\u0443 \u0432 \u0434\u0440\u0443\u0433\u043e\u0435 \u043c\u0435\u0441\u0442\u043e \u0438 \u0432\u0435\u0440\u043d\u0438\u0442\u0435 \u0441\u0441\u044b\u043b\u043a\u0435 \u043f\u0440\u0435\u0436\u043d\u0435\u0435 \u0438\u043c\u044f.'
        ask_file     = '\u041f\u0435\u0440\u0435\u0438\u043c\u0435\u043d\u043e\u0432\u0430\u0442\u044c \u0444\u0430\u0439\u043b {0} \u0432 {1}?\n\n\u041d\u0438\u0447\u0435\u0433\u043e \u043d\u0435 \u0443\u0434\u0430\u043b\u044f\u0435\u0442\u0441\u044f. Native \u0441\u043e\u0437\u0434\u0430\u0441\u0442 \u0437\u0434\u0435\u0441\u044c \u0441\u0432\u043e\u044e \u043f\u0430\u043f\u043a\u0443.'
        done         = '\u041d\u043e\u0432\u043e\u0435 \u0438\u043c\u044f: {0}. \u0422\u0435\u043f\u0435\u0440\u044c \u043c\u043e\u0436\u043d\u043e \u0437\u0430\u043f\u0443\u0441\u043a\u0430\u0442\u044c \u0438\u0433\u0440\u0443.'
        changed      = '\u0417\u0430 \u044d\u0442\u043e \u0432\u0440\u0435\u043c\u044f \u0447\u0442\u043e-\u0442\u043e \u0438\u0437\u043c\u0435\u043d\u0438\u043b\u043e\u0441\u044c, \u043f\u043e\u044d\u0442\u043e\u043c\u0443 \u043d\u0438\u0447\u0435\u0433\u043e \u043d\u0435 \u043f\u0435\u0440\u0435\u0438\u043c\u0435\u043d\u043e\u0432\u0430\u043d\u043e. \u0417\u0430\u043f\u0443\u0441\u0442\u0438\u0442\u0435 \u0438\u0433\u0440\u0443 \u0435\u0449\u0451 \u0440\u0430\u0437.'
        failed       = '\u041d\u0435 \u0443\u0434\u0430\u043b\u043e\u0441\u044c \u043f\u0435\u0440\u0435\u0438\u043c\u0435\u043d\u043e\u0432\u0430\u0442\u044c: {0}'
        do_whole     = '\u0417\u0430 \u044d\u0442\u043e\u0439 \u0441\u0441\u044b\u043b\u043a\u043e\u0439 \u043b\u0435\u0436\u0430\u0442 \u0432\u0430\u0448\u0438 \u0441\u043e\u0445\u0440\u0430\u043d\u0435\u043d\u0438\u044f, \u043d\u0430\u0441\u0442\u0440\u043e\u0439\u043a\u0438 \u0438 \u0448\u0435\u0439\u0434\u0435\u0440\u044b Classic \u0438 Native. \u041e\u043d\u0438 \u0432\u0435\u0440\u043d\u0443\u0442\u0441\u044f \u0432\u043c\u0435\u0441\u0442\u0435 \u0441 \u0434\u0438\u0441\u043a\u043e\u043c: \u043f\u043e\u0434\u043a\u043b\u044e\u0447\u0438\u0442\u0435 \u0435\u0433\u043e \u0438 \u043d\u0430\u0436\u043c\u0438\u0442\u0435 \u00ab{0}\u00bb. \u0415\u0441\u043b\u0438 \u044d\u0442\u043e\u0433\u043e \u0434\u0438\u0441\u043a\u0430 \u0431\u043e\u043b\u044c\u0448\u0435 \u043d\u0435\u0442, \u043f\u0435\u0440\u0435\u0438\u043c\u0435\u043d\u0443\u0439\u0442\u0435 \u0441\u0441\u044b\u043b\u043a\u0443: \u0442\u043e\u0433\u0434\u0430 \u0437\u0434\u0435\u0441\u044c \u043f\u043e\u044f\u0432\u0438\u0442\u0441\u044f \u043f\u0443\u0441\u0442\u0430\u044f \u043f\u0430\u043f\u043a\u0430, \u0438 \u0432\u044b \u043d\u0430\u0447\u043d\u0451\u0442\u0435 \u0431\u0435\u0437 \u043d\u0438\u0445.'
        ask_whole    = '\u041f\u0435\u0440\u0435\u0438\u043c\u0435\u043d\u043e\u0432\u0430\u0442\u044c \u0441\u0441\u044b\u043b\u043a\u0443 {0} \u0432 {1}?\n\n\u0417\u0430 \u043d\u0435\u0439, \u0432 {2}, \u043b\u0435\u0436\u0430\u0442 \u0432\u0430\u0448\u0438 \u0441\u043e\u0445\u0440\u0430\u043d\u0435\u043d\u0438\u044f, \u043d\u0430\u0441\u0442\u0440\u043e\u0439\u043a\u0438 \u0438 \u0448\u0435\u0439\u0434\u0435\u0440\u044b Classic \u0438 Native. \u0415\u0441\u043b\u0438 \u044d\u0442\u043e\u0442 \u0434\u0438\u0441\u043a \u043c\u043e\u0436\u043d\u043e \u0441\u043d\u043e\u0432\u0430 \u043f\u043e\u0434\u043a\u043b\u044e\u0447\u0438\u0442\u044c, \u0432\u044b\u0431\u0435\u0440\u0438\u0442\u0435 \u00ab\u041d\u0435\u0442\u00bb \u0438 \u0441\u043d\u0430\u0447\u0430\u043b\u0430 \u0441\u0434\u0435\u043b\u0430\u0439\u0442\u0435 \u044d\u0442\u043e.\n\n\u041d\u0438\u0447\u0435\u0433\u043e \u043d\u0435 \u0443\u0434\u0430\u043b\u044f\u0435\u0442\u0441\u044f, \u0438 \u0441\u0441\u044b\u043b\u043a\u0430 \u043f\u043e-\u043f\u0440\u0435\u0436\u043d\u0435\u043c\u0443 \u0432\u0435\u0434\u0451\u0442 \u0442\u0443\u0434\u0430 \u0436\u0435. \u0417\u0434\u0435\u0441\u044c \u043f\u043e\u044f\u0432\u0438\u0442\u0441\u044f \u043f\u0443\u0441\u0442\u0430\u044f \u043f\u0430\u043f\u043a\u0430, \u0438 \u0432\u044b \u043d\u0430\u0447\u043d\u0451\u0442\u0435 \u0431\u0435\u0437 \u044d\u0442\u0438\u0445 \u0441\u043e\u0445\u0440\u0430\u043d\u0435\u043d\u0438\u0439. \u0427\u0442\u043e\u0431\u044b \u043f\u043e\u0442\u043e\u043c \u0438\u0445 \u0432\u0435\u0440\u043d\u0443\u0442\u044c, \u043f\u043e\u0434\u043a\u043b\u044e\u0447\u0438\u0442\u0435 \u0434\u0438\u0441\u043a, \u043f\u0435\u0440\u0435\u043c\u0435\u0441\u0442\u0438\u0442\u0435 \u043d\u043e\u0432\u0443\u044e \u043f\u0430\u043f\u043a\u0443 \u0432 \u0434\u0440\u0443\u0433\u043e\u0435 \u043c\u0435\u0441\u0442\u043e \u0438 \u0432\u0435\u0440\u043d\u0438\u0442\u0435 \u0441\u0441\u044b\u043b\u043a\u0435 \u043f\u0440\u0435\u0436\u043d\u0435\u0435 \u0438\u043c\u044f.'
    }
    'tr' = @{
        link         = '{0}, {1} konumuna giden bir ba\u011flant\u0131 ve orada \u015fu anda klas\u00f6r yok. Native''in burada bir klas\u00f6re ihtiyac\u0131 var.'
        link_shut    = '{0}, {1} konumuna giden bir ba\u011flant\u0131 ve o konum \u015fu anda a\u00e7\u0131lam\u0131yor. Native''in burada bir klas\u00f6re ihtiyac\u0131 var.'
        file         = '{0} bir dosya ({1} bayt). Native''in burada bir klas\u00f6re ihtiyac\u0131 var.'
        do_link      = 'O s\u00fcr\u00fcc\u00fc ba\u011fl\u0131 de\u011filse ba\u011flay\u0131n ve "{0}" d\u00fc\u011fmesine bas\u0131n. Klas\u00f6r art\u0131k yoksa ba\u011flant\u0131y\u0131 yeniden adland\u0131r\u0131n: Native burada yeni bir klas\u00f6r olu\u015fturur.'
        do_file      = 'Dosyay\u0131 yeniden adland\u0131r\u0131n ve "{0}" d\u00fc\u011fmesine bas\u0131n: Native klas\u00f6r\u00fc kendisi olu\u015fturur.'
        do_link_self = 'O s\u00fcr\u00fcc\u00fc ba\u011fl\u0131 de\u011filse ba\u011flay\u0131n ve "{0}" d\u00fc\u011fmesine bas\u0131n. De\u011filse ba\u011flant\u0131y\u0131 kendiniz d\u00fczeltin: ba\u015fka dosyalar\u0131n\u0131z da ona ba\u011fl\u0131 olabilir, bu y\u00fczden launcher ona dokunmaz.'
        do_file_self = 'Dosyay\u0131 kendiniz yeniden adland\u0131r\u0131n ve "{0}" d\u00fc\u011fmesine bas\u0131n. Native''in klas\u00f6rlerinin d\u0131\u015f\u0131nda oldu\u011fu i\u00e7in launcher ona dokunmaz.'
        btn          = 'Yeni ad\u0131 {0} olsun'
        ask_link     = '{0} ba\u011flant\u0131s\u0131n\u0131n ad\u0131 {1} olarak de\u011fi\u015ftirilsin mi?\n\nHi\u00e7bir \u015fey silinmez ve ba\u011flant\u0131 hedefini korur. Native burada yeni bir klas\u00f6r olu\u015fturur. Ba\u011flant\u0131n\u0131n arkas\u0131ndakiler (kay\u0131tlar, ayarlar veya shader''lar) bu klas\u00f6rde olmaz. Daha sonra yeniden kullanmak i\u00e7in yeni klas\u00f6r\u00fc ba\u015fka yere ta\u015f\u0131y\u0131n ve ba\u011flant\u0131ya eski ad\u0131n\u0131 geri verin.'
        ask_file     = '{0} dosyas\u0131n\u0131n ad\u0131 {1} olarak de\u011fi\u015ftirilsin mi?\n\nHi\u00e7bir \u015fey silinmez. Native klas\u00f6r\u00fcn\u00fc burada olu\u015fturur.'
        done         = 'Yeni ad\u0131: {0}. Art\u0131k oyunu ba\u015flatabilirsiniz.'
        changed      = 'Bu arada bir \u015fey de\u011fi\u015fti, bu y\u00fczden hi\u00e7bir ad de\u011fi\u015ftirilmedi. L\u00fctfen oyunu yeniden ba\u015flat\u0131n.'
        failed       = 'Ad de\u011fi\u015ftirilemedi: {0}'
        do_whole     = 'Classic ve Native kay\u0131tlar\u0131n\u0131z, ayarlar\u0131n\u0131z ve shader''lar\u0131n\u0131z bu ba\u011flant\u0131n\u0131n arkas\u0131nda. S\u00fcr\u00fcc\u00fcyle birlikte geri gelirler: s\u00fcr\u00fcc\u00fcy\u00fc ba\u011flay\u0131n ve "{0}" d\u00fc\u011fmesine bas\u0131n. S\u00fcr\u00fcc\u00fc art\u0131k yoksa ba\u011flant\u0131y\u0131 yeniden adland\u0131r\u0131n: burada bo\u015f bir klas\u00f6r olu\u015fturulur ve onlar olmadan ba\u015flars\u0131n\u0131z.'
        ask_whole    = '{0} ba\u011flant\u0131s\u0131n\u0131n ad\u0131 {1} olarak de\u011fi\u015ftirilsin mi?\n\nClassic ve Native kay\u0131tlar\u0131n\u0131z, ayarlar\u0131n\u0131z ve shader''lar\u0131n\u0131z onun arkas\u0131nda, \u015furada: {2}. O s\u00fcr\u00fcc\u00fcy\u00fc yeniden ba\u011flayabiliyorsan\u0131z Hay\u0131r''\u0131 se\u00e7in ve \u00f6nce bunu yap\u0131n.\n\nHi\u00e7bir \u015fey silinmez ve ba\u011flant\u0131 hedefini korur. Burada bo\u015f bir klas\u00f6r olu\u015fturulur ve bu kay\u0131tlar olmadan ba\u015flars\u0131n\u0131z. Daha sonra geri almak i\u00e7in s\u00fcr\u00fcc\u00fcy\u00fc ba\u011flay\u0131n, yeni klas\u00f6r\u00fc ba\u015fka yere ta\u015f\u0131y\u0131n ve ba\u011flant\u0131ya eski ad\u0131n\u0131 geri verin.'
    }
    'cs' = @{
        link         = '{0} je odkaz na {1} a \u017e\u00e1dn\u00e1 slo\u017eka tam te\u010f nen\u00ed. Native tu pot\u0159ebuje slo\u017eku.'
        link_shut    = '{0} je odkaz na {1} a toto m\u00edsto te\u010f nejde otev\u0159\u00edt. Native tu pot\u0159ebuje slo\u017eku.'
        file         = '{0} je soubor (velikost v bajtech: {1}). Native tu pot\u0159ebuje slo\u017eku.'
        do_link      = 'Pokud ten disk nen\u00ed p\u0159ipojen\u00fd, p\u0159ipojte ho a stiskn\u011bte \u201e{0}\u201c. Pokud slo\u017eka u\u017e neexistuje, p\u0159ejmenujte odkaz: Native tu pak vytvo\u0159\u00ed novou slo\u017eku.'
        do_file      = 'P\u0159ejmenujte soubor a stiskn\u011bte \u201e{0}\u201c: Native pak slo\u017eku vytvo\u0159\u00ed s\u00e1m.'
        do_link_self = 'Pokud ten disk nen\u00ed p\u0159ipojen\u00fd, p\u0159ipojte ho a stiskn\u011bte \u201e{0}\u201c. Jinak opravte odkaz sami: mohou na n\u011bm z\u00e1viset i jin\u00e9 va\u0161e soubory, proto ho launcher nem\u011bn\u00ed.'
        do_file_self = 'P\u0159ejmenujte soubor sami a stiskn\u011bte \u201e{0}\u201c. Launcher ho nem\u011bn\u00ed, proto\u017ee le\u017e\u00ed mimo slo\u017eky Native.'
        btn          = 'P\u0159ejmenovat na {0}'
        ask_link     = 'P\u0159ejmenovat odkaz {0} na {1}?\n\nNic se nesma\u017ee a odkaz si ponech\u00e1 sv\u016fj c\u00edl. Native tu pak vytvo\u0159\u00ed novou slo\u017eku. To, co le\u017e\u00ed za odkazem (ulo\u017een\u00e9 hry, nastaven\u00ed nebo shadery), v n\u00ed nebude. Chcete-li to pozd\u011bji znovu pou\u017e\u00edvat, p\u0159esu\u0148te novou slo\u017eku jinam a vra\u0165te odkazu p\u016fvodn\u00ed n\u00e1zev.'
        ask_file     = 'P\u0159ejmenovat soubor {0} na {1}?\n\nNic se nesma\u017ee. Native tu pak vytvo\u0159\u00ed svou slo\u017eku.'
        done         = 'P\u0159ejmenov\u00e1no na {0}. Te\u010f m\u016f\u017eete spustit hru.'
        changed      = 'Mezit\u00edm se tam n\u011bco zm\u011bnilo, proto se nic nep\u0159ejmenovalo. Spus\u0165te hru znovu.'
        failed       = 'P\u0159ejmenov\u00e1n\u00ed se nezda\u0159ilo: {0}'
        do_whole     = 'Za t\u00edmto odkazem jsou va\u0161e ulo\u017een\u00e9 hry, nastaven\u00ed a shadery z Classic i Native. Vr\u00e1t\u00ed se s diskem: p\u0159ipojte ho a stiskn\u011bte \u201e{0}\u201c. Pokud ten disk u\u017e nem\u00e1te, p\u0159ejmenujte odkaz: vytvo\u0159\u00ed se tu pr\u00e1zdn\u00e1 slo\u017eka a za\u010dnete bez nich.'
        ask_whole    = 'P\u0159ejmenovat odkaz {0} na {1}?\n\nZa n\u00edm, v {2}, jsou va\u0161e ulo\u017een\u00e9 hry, nastaven\u00ed a shadery z Classic i Native. Pokud m\u016f\u017eete ten disk znovu p\u0159ipojit, zvolte Ne a ud\u011blejte nejd\u0159\u00edv to.\n\nNic se nesma\u017ee a odkaz si ponech\u00e1 sv\u016fj c\u00edl. Vytvo\u0159\u00ed se tu pr\u00e1zdn\u00e1 slo\u017eka a za\u010dnete bez t\u011bchto ulo\u017een\u00fdch her. Chcete-li je pozd\u011bji z\u00edskat zp\u011bt, p\u0159ipojte disk, p\u0159esu\u0148te novou slo\u017eku jinam a vra\u0165te odkazu p\u016fvodn\u00ed n\u00e1zev.'
    }
    'zh-CN' = @{
        link         = '{0} \u662f\u6307\u5411 {1} \u7684\u94fe\u63a5\uff0c\u4f46\u90a3\u91cc\u73b0\u5728\u6ca1\u6709\u6587\u4ef6\u5939\u3002Native \u5728\u8fd9\u91cc\u9700\u8981\u4e00\u4e2a\u6587\u4ef6\u5939\u3002'
        link_shut    = '{0} \u662f\u6307\u5411 {1} \u7684\u94fe\u63a5\uff0c\u4f46\u73b0\u5728\u65e0\u6cd5\u6253\u5f00\u90a3\u4e2a\u4f4d\u7f6e\u3002Native \u5728\u8fd9\u91cc\u9700\u8981\u4e00\u4e2a\u6587\u4ef6\u5939\u3002'
        file         = '{0} \u662f\u4e00\u4e2a\u6587\u4ef6\uff08{1} \u5b57\u8282\uff09\u3002Native \u5728\u8fd9\u91cc\u9700\u8981\u4e00\u4e2a\u6587\u4ef6\u5939\u3002'
        do_link      = '\u5982\u679c\u90a3\u4e2a\u9a71\u52a8\u5668\u6ca1\u6709\u8fde\u63a5\uff0c\u8bf7\u8fde\u63a5\u540e\u6309\u201c{0}\u201d\u3002\u5982\u679c\u90a3\u4e2a\u6587\u4ef6\u5939\u5df2\u7ecf\u4e0d\u5b58\u5728\uff0c\u8bf7\u91cd\u547d\u540d\u8be5\u94fe\u63a5\uff1aNative \u4f1a\u5728\u8fd9\u91cc\u65b0\u5efa\u4e00\u4e2a\u6587\u4ef6\u5939\u3002'
        do_file      = '\u8bf7\u91cd\u547d\u540d\u8be5\u6587\u4ef6\uff0c\u7136\u540e\u6309\u201c{0}\u201d\uff1aNative \u4f1a\u81ea\u5df1\u521b\u5efa\u6587\u4ef6\u5939\u3002'
        do_link_self = '\u5982\u679c\u90a3\u4e2a\u9a71\u52a8\u5668\u6ca1\u6709\u8fde\u63a5\uff0c\u8bf7\u8fde\u63a5\u540e\u6309\u201c{0}\u201d\u3002\u5426\u5219\u8bf7\u81ea\u884c\u4fee\u590d\u8be5\u94fe\u63a5\uff1a\u60a8\u7684\u5176\u4ed6\u6587\u4ef6\u53ef\u80fd\u4e5f\u4f9d\u8d56\u5b83\uff0c\u56e0\u6b64\u542f\u52a8\u5668\u4e0d\u4f1a\u6539\u52a8\u5b83\u3002'
        do_file_self = '\u8bf7\u81ea\u884c\u91cd\u547d\u540d\u8be5\u6587\u4ef6\uff0c\u7136\u540e\u6309\u201c{0}\u201d\u3002\u5b83\u4e0d\u5728 Native \u81ea\u5df1\u7684\u6587\u4ef6\u5939\u4e2d\uff0c\u56e0\u6b64\u542f\u52a8\u5668\u4e0d\u4f1a\u6539\u52a8\u5b83\u3002'
        btn          = '\u91cd\u547d\u540d\u4e3a {0}'
        ask_link     = '\u8981\u628a\u94fe\u63a5 {0} \u91cd\u547d\u540d\u4e3a {1} \u5417\uff1f\n\n\u4e0d\u4f1a\u5220\u9664\u4efb\u4f55\u5185\u5bb9\uff0c\u94fe\u63a5\u7684\u76ee\u6807\u4e5f\u4fdd\u6301\u4e0d\u53d8\u3002Native \u4f1a\u5728\u8fd9\u91cc\u65b0\u5efa\u4e00\u4e2a\u6587\u4ef6\u5939\uff0c\u5176\u4e2d\u4e0d\u5305\u542b\u94fe\u63a5\u6240\u6307\u4f4d\u7f6e\u7684\u5185\u5bb9\uff08\u5b58\u6863\u3001\u8bbe\u7f6e\u6216\u7740\u8272\u5668\uff09\u3002\u4ee5\u540e\u8981\u91cd\u65b0\u4f7f\u7528\u5b83\uff0c\u8bf7\u5148\u79fb\u8d70\u65b0\u6587\u4ef6\u5939\uff0c\u518d\u628a\u94fe\u63a5\u6539\u56de\u539f\u6765\u7684\u540d\u79f0\u3002'
        ask_file     = '\u8981\u628a\u6587\u4ef6 {0} \u91cd\u547d\u540d\u4e3a {1} \u5417\uff1f\n\n\u4e0d\u4f1a\u5220\u9664\u4efb\u4f55\u5185\u5bb9\u3002Native \u4f1a\u5728\u8fd9\u91cc\u521b\u5efa\u81ea\u5df1\u7684\u6587\u4ef6\u5939\u3002'
        done         = '\u5df2\u91cd\u547d\u540d\u4e3a {0}\u3002\u73b0\u5728\u53ef\u4ee5\u542f\u52a8\u6e38\u620f\u4e86\u3002'
        changed      = '\u5728\u6b64\u671f\u95f4\u60c5\u51b5\u6709\u53d8\uff0c\u56e0\u6b64\u6ca1\u6709\u91cd\u547d\u540d\u4efb\u4f55\u5185\u5bb9\u3002\u8bf7\u91cd\u65b0\u542f\u52a8\u6e38\u620f\u3002'
        failed       = '\u65e0\u6cd5\u91cd\u547d\u540d\uff1a{0}'
        do_whole     = '\u60a8\u5728 Classic \u548c Native \u4e2d\u7684\u5b58\u6863\u3001\u8bbe\u7f6e\u548c\u7740\u8272\u5668\u90fd\u5728\u8fd9\u4e2a\u94fe\u63a5\u6240\u6307\u7684\u4f4d\u7f6e\u3002\u8fde\u63a5\u9a71\u52a8\u5668\u540e\u5b83\u4eec\u5c31\u4f1a\u56de\u6765\uff1a\u8bf7\u8fde\u63a5\u540e\u6309\u201c{0}\u201d\u3002\u5982\u679c\u90a3\u4e2a\u9a71\u52a8\u5668\u5df2\u7ecf\u6ca1\u6709\u4e86\uff0c\u8bf7\u91cd\u547d\u540d\u8be5\u94fe\u63a5\uff1a\u8fd9\u91cc\u4f1a\u65b0\u5efa\u4e00\u4e2a\u7a7a\u6587\u4ef6\u5939\uff0c\u60a8\u5c06\u5728\u6ca1\u6709\u8fd9\u4e9b\u5185\u5bb9\u7684\u60c5\u51b5\u4e0b\u5f00\u59cb\u3002'
        ask_whole    = '\u8981\u628a\u94fe\u63a5 {0} \u91cd\u547d\u540d\u4e3a {1} \u5417\uff1f\n\n\u60a8\u5728 Classic \u548c Native \u4e2d\u7684\u5b58\u6863\u3001\u8bbe\u7f6e\u548c\u7740\u8272\u5668\u90fd\u5728\u5b83\u6240\u6307\u7684\u4f4d\u7f6e\uff1a{2}\u3002\u5982\u679c\u8fd8\u80fd\u8fde\u63a5\u90a3\u4e2a\u9a71\u52a8\u5668\uff0c\u8bf7\u9009\u62e9\u201c\u5426\u201d\uff0c\u5148\u8fde\u63a5\u5b83\u3002\n\n\u4e0d\u4f1a\u5220\u9664\u4efb\u4f55\u5185\u5bb9\uff0c\u94fe\u63a5\u7684\u76ee\u6807\u4e5f\u4fdd\u6301\u4e0d\u53d8\u3002\u8fd9\u91cc\u4f1a\u65b0\u5efa\u4e00\u4e2a\u7a7a\u6587\u4ef6\u5939\uff0c\u60a8\u5c06\u5728\u6ca1\u6709\u8fd9\u4e9b\u5b58\u6863\u7684\u60c5\u51b5\u4e0b\u5f00\u59cb\u3002\u4ee5\u540e\u8981\u53d6\u56de\u5b83\u4eec\uff0c\u8bf7\u8fde\u63a5\u9a71\u52a8\u5668\uff0c\u79fb\u8d70\u65b0\u6587\u4ef6\u5939\uff0c\u518d\u628a\u94fe\u63a5\u6539\u56de\u539f\u6765\u7684\u540d\u79f0\u3002'
    }
    'zh-TW' = @{
        link         = '{0} \u662f\u6307\u5411 {1} \u7684\u9023\u7d50\uff0c\u4f46\u90a3\u88e1\u73fe\u5728\u6c92\u6709\u8cc7\u6599\u593e\u3002Native \u5728\u9019\u88e1\u9700\u8981\u4e00\u500b\u8cc7\u6599\u593e\u3002'
        link_shut    = '{0} \u662f\u6307\u5411 {1} \u7684\u9023\u7d50\uff0c\u4f46\u73fe\u5728\u7121\u6cd5\u958b\u555f\u90a3\u500b\u4f4d\u7f6e\u3002Native \u5728\u9019\u88e1\u9700\u8981\u4e00\u500b\u8cc7\u6599\u593e\u3002'
        file         = '{0} \u662f\u4e00\u500b\u6a94\u6848\uff08{1} \u4f4d\u5143\u7d44\uff09\u3002Native \u5728\u9019\u88e1\u9700\u8981\u4e00\u500b\u8cc7\u6599\u593e\u3002'
        do_link      = '\u5982\u679c\u90a3\u500b\u78c1\u789f\u6a5f\u6c92\u6709\u9023\u63a5\uff0c\u8acb\u9023\u63a5\u5f8c\u6309\u300c{0}\u300d\u3002\u5982\u679c\u90a3\u500b\u8cc7\u6599\u593e\u5df2\u7d93\u4e0d\u5b58\u5728\uff0c\u8acb\u91cd\u65b0\u547d\u540d\u8a72\u9023\u7d50\uff1aNative \u6703\u5728\u9019\u88e1\u5efa\u7acb\u65b0\u7684\u8cc7\u6599\u593e\u3002'
        do_file      = '\u8acb\u91cd\u65b0\u547d\u540d\u8a72\u6a94\u6848\uff0c\u7136\u5f8c\u6309\u300c{0}\u300d\uff1aNative \u6703\u81ea\u5df1\u5efa\u7acb\u8cc7\u6599\u593e\u3002'
        do_link_self = '\u5982\u679c\u90a3\u500b\u78c1\u789f\u6a5f\u6c92\u6709\u9023\u63a5\uff0c\u8acb\u9023\u63a5\u5f8c\u6309\u300c{0}\u300d\u3002\u5426\u5247\u8acb\u81ea\u884c\u4fee\u5fa9\u8a72\u9023\u7d50\uff1a\u60a8\u7684\u5176\u4ed6\u6a94\u6848\u53ef\u80fd\u4e5f\u4f9d\u8cf4\u5b83\uff0c\u56e0\u6b64\u555f\u52d5\u5668\u4e0d\u6703\u66f4\u52d5\u5b83\u3002'
        do_file_self = '\u8acb\u81ea\u884c\u91cd\u65b0\u547d\u540d\u8a72\u6a94\u6848\uff0c\u7136\u5f8c\u6309\u300c{0}\u300d\u3002\u5b83\u4e0d\u5728 Native \u81ea\u5df1\u7684\u8cc7\u6599\u593e\u4e2d\uff0c\u56e0\u6b64\u555f\u52d5\u5668\u4e0d\u6703\u66f4\u52d5\u5b83\u3002'
        btn          = '\u91cd\u65b0\u547d\u540d\u70ba {0}'
        ask_link     = '\u8981\u628a\u9023\u7d50 {0} \u91cd\u65b0\u547d\u540d\u70ba {1} \u55ce\uff1f\n\n\u4e0d\u6703\u522a\u9664\u4efb\u4f55\u5167\u5bb9\uff0c\u9023\u7d50\u7684\u76ee\u6a19\u4e5f\u4fdd\u6301\u4e0d\u8b8a\u3002Native \u6703\u5728\u9019\u88e1\u5efa\u7acb\u65b0\u7684\u8cc7\u6599\u593e\uff0c\u5176\u4e2d\u4e0d\u5305\u542b\u9023\u7d50\u6240\u6307\u4f4d\u7f6e\u7684\u5167\u5bb9\uff08\u5b58\u6a94\u3001\u8a2d\u5b9a\u6216\u8457\u8272\u5668\uff09\u3002\u4e4b\u5f8c\u8981\u91cd\u65b0\u4f7f\u7528\u5b83\uff0c\u8acb\u5148\u79fb\u8d70\u65b0\u8cc7\u6599\u593e\uff0c\u518d\u628a\u9023\u7d50\u6539\u56de\u539f\u4f86\u7684\u540d\u7a31\u3002'
        ask_file     = '\u8981\u628a\u6a94\u6848 {0} \u91cd\u65b0\u547d\u540d\u70ba {1} \u55ce\uff1f\n\n\u4e0d\u6703\u522a\u9664\u4efb\u4f55\u5167\u5bb9\u3002Native \u6703\u5728\u9019\u88e1\u5efa\u7acb\u81ea\u5df1\u7684\u8cc7\u6599\u593e\u3002'
        done         = '\u5df2\u91cd\u65b0\u547d\u540d\u70ba {0}\u3002\u73fe\u5728\u53ef\u4ee5\u555f\u52d5\u904a\u6232\u4e86\u3002'
        changed      = '\u9019\u6bb5\u671f\u9593\u60c5\u6cc1\u6709\u8b8a\uff0c\u56e0\u6b64\u6c92\u6709\u91cd\u65b0\u547d\u540d\u4efb\u4f55\u5167\u5bb9\u3002\u8acb\u91cd\u65b0\u555f\u52d5\u904a\u6232\u3002'
        failed       = '\u7121\u6cd5\u91cd\u65b0\u547d\u540d\uff1a{0}'
        do_whole     = '\u60a8\u5728 Classic \u548c Native \u4e2d\u7684\u5b58\u6a94\u3001\u8a2d\u5b9a\u548c\u8457\u8272\u5668\u90fd\u5728\u9019\u500b\u9023\u7d50\u6240\u6307\u7684\u4f4d\u7f6e\u3002\u9023\u63a5\u78c1\u789f\u6a5f\u5f8c\u5b83\u5011\u5c31\u6703\u56de\u4f86\uff1a\u8acb\u9023\u63a5\u5f8c\u6309\u300c{0}\u300d\u3002\u5982\u679c\u90a3\u500b\u78c1\u789f\u6a5f\u5df2\u7d93\u6c92\u6709\u4e86\uff0c\u8acb\u91cd\u65b0\u547d\u540d\u8a72\u9023\u7d50\uff1a\u9019\u88e1\u6703\u5efa\u7acb\u4e00\u500b\u7a7a\u8cc7\u6599\u593e\uff0c\u60a8\u5c07\u5728\u6c92\u6709\u9019\u4e9b\u5167\u5bb9\u7684\u60c5\u6cc1\u4e0b\u958b\u59cb\u3002'
        ask_whole    = '\u8981\u628a\u9023\u7d50 {0} \u91cd\u65b0\u547d\u540d\u70ba {1} \u55ce\uff1f\n\n\u60a8\u5728 Classic \u548c Native \u4e2d\u7684\u5b58\u6a94\u3001\u8a2d\u5b9a\u548c\u8457\u8272\u5668\u90fd\u5728\u5b83\u6240\u6307\u7684\u4f4d\u7f6e\uff1a{2}\u3002\u5982\u679c\u9084\u80fd\u9023\u63a5\u90a3\u500b\u78c1\u789f\u6a5f\uff0c\u8acb\u9078\u64c7\u300c\u5426\u300d\uff0c\u5148\u9023\u63a5\u5b83\u3002\n\n\u4e0d\u6703\u522a\u9664\u4efb\u4f55\u5167\u5bb9\uff0c\u9023\u7d50\u7684\u76ee\u6a19\u4e5f\u4fdd\u6301\u4e0d\u8b8a\u3002\u9019\u88e1\u6703\u5efa\u7acb\u4e00\u500b\u7a7a\u8cc7\u6599\u593e\uff0c\u60a8\u5c07\u5728\u6c92\u6709\u9019\u4e9b\u5b58\u6a94\u7684\u60c5\u6cc1\u4e0b\u958b\u59cb\u3002\u4e4b\u5f8c\u8981\u53d6\u56de\u5b83\u5011\uff0c\u8acb\u9023\u63a5\u78c1\u789f\u6a5f\uff0c\u79fb\u8d70\u65b0\u8cc7\u6599\u593e\uff0c\u518d\u628a\u9023\u7d50\u6539\u56de\u539f\u4f86\u7684\u540d\u7a31\u3002'
    }
}
function Get-NativeBlockText([string]$Key, [object[]]$With = @(), [string]$Language = '') {
    return (Get-TableText $NativeBlockSaid $Key $With $Language)
}
# Whether a link leads to a folder that is there: 'yes', 'gone', or 'unclear' (a locked drive, a share that wants a password). Windows answers "is there"
# for the link alone, so what is behind it is asked for. (Gone: no such file or path, drive not ready, network path or name not found, or no folder.)
function Get-LinkEnd([string]$Path) {
    try { [void][IO.Directory]::GetDirectories((ConvertTo-LongPath $Path 300)); return 'yes' }
    catch {
        $e = $_.Exception.GetBaseException()
        if ($e -is [UnauthorizedAccessException]) { return 'yes' }
        if (([int]$e.HResult -band 0xFFFF) -in 2, 3, 15, 21, 53, 67, 267, 1231) { return 'gone' }
        return 'unclear'
    }
}
# What keeps $Path from being a folder, looked for from there upwards to the first thing that exists; $null for nothing. Only looks.
function Get-FolderBlock([string]$Path) {
    try {
        for ($p = $Path; $p; $p = [IO.Path]::GetDirectoryName($p)) {
            try { $kind = Get-PathKind $p } catch { if (([int]$_.Exception.GetBaseException().HResult -band 0xFFFF) -in 15, 21, 53, 67, 267, 1231) { continue }; throw }
            if ($kind -eq 'none') { continue }
            $to = (Get-LinkTarget $p) -replace '^\\\?\?\\', ''
            if ($to) {
                $end = Get-LinkEnd $p
                if ($end -eq 'yes') { return $null }
                if (-not [IO.Path]::IsPathRooted($to)) { $to = [IO.Path]::GetFullPath([IO.Path]::Combine([IO.Path]::GetDirectoryName($p), $to)) }
                return @{ Path = $p; Kind = 'link'; To = $to; Gone = ($end -eq 'gone'); Bytes = [int64]0; Whole = $false; MayRename = $false }
            }
            if ($kind -eq 'dir') { return $null }
            return @{ Path = $p; Kind = 'file'; To = ''; Gone = $false; Bytes = [int64](New-Object IO.FileInfo((ConvertTo-LongPath $p 300))).Length; Whole = $false; MayRename = $false }
        }
    } catch { }
    return $null
}
# The same for the folders Native makes: its saves, the game's folder in them, its logs, its shaders. MayRename: it is one of these itself, and nothing of
# Classic's lies there or in it. Whole: it is %LOCALAPPDATA%\victory itself, a link whose target is gone. That one may be renamed too, as Classic has nothing
# there now that it could lose. Whatever lies above it, or is no such link, is only said.
function Get-NativeFolderBlock($Place) {
    if (-not $Place -or -not $Place.Data -or -not $Place.Cache) { return $null }
    $title = Join-Path $Place.Data $NativeTitle
    $own = @($Place.Data, $title, (Join-Path $Place.Data 'logs'), $Place.Cache)
    foreach ($p in $own) {
        $b = Get-FolderBlock $p
        if (-not $b) { continue }
        $classic = @($Place.ClassicData, $Place.ClassicCache | Where-Object { $_ -and ((Test-PathWithin $_ $b.Path) -or (Test-PathWithin $b.Path $_)) }).Count -gt 0
        # (A link in the game's own place is a trouble of its own in Get-NativePlace: a dead one may go all the same.)
        $b.MayRename = [bool](@($own | Where-Object { $_ -ieq $b.Path }).Count -and -not $classic -and ($b.Kind -eq 'file' -or $b.Gone) -and (-not $Place.Trouble -or $b.Path -ieq $title))
        $b.Whole = [bool]($b.Gone -and -not $Place.Trouble -and $env:LOCALAPPDATA -and $b.Path -ieq (Join-Path $env:LOCALAPPDATA 'victory') -and $b.Path -ieq $Place.Home)
        if ($b.Whole) { $b.MayRename = $true }
        return $b
    }
    return $null
}
function Get-NativeBlockWords($Block, [string]$Language = '') {
    $what = if ($Block.Kind -eq 'link') { Get-NativeBlockText $(if ($Block.Gone) { 'link' } else { 'link_shut' }) @($Block.Path, $Block.To) $Language } else { Get-NativeBlockText 'file' @($Block.Path, $Block.Bytes) $Language }
    $do = if ($Block.Whole) { 'do_whole' } elseif ($Block.MayRename) { "do_$($Block.Kind)" } else { "do_$($Block.Kind)_self" }
    return "$what`n$(Get-NativeBlockText $do @((Get-NativeText 'again' @() $Language)) $Language)"
}
# The one question before it is renamed.
function Get-NativeBlockAsk($Block, [string]$NewName, [string]$Language = '') {
    return (Get-NativeBlockText "ask_$(if ($Block.Whole) { 'whole' } else { $Block.Kind })" @($Block.Path, $NewName, $Block.To) $Language)
}
# The name it gets: "-old" behind its own, with a number where that is taken.
function Get-NativeBlockOldName([string]$Path) {
    $up = [IO.Path]::GetDirectoryName($Path); $name = [IO.Path]::GetFileName($Path)
    for ($n = 1; $n -lt 1000; $n++) { $new = "$name-old$(if ($n -gt 1) { "-$n" })"; if ((Get-PathKind (Join-Path $up $new)) -eq 'none') { return $new } }
    throw "no free name beside $Path"
}
# Renames it, nothing else: a link keeps its target, and nothing is deleted. Looked at once more right before, as its drive may be back by now.
function Rename-NativeFolderBlock($Place, $Block, [string]$NewName, [string]$Language = '') {
    try {
        $now = Get-NativeFolderBlock $Place
        if (-not $now -or -not $now.MayRename -or $now.Path -ine $Block.Path -or $now.Kind -ne $Block.Kind -or $now.To -cne $Block.To -or $now.Bytes -ne $Block.Bytes) { return @{ Ok = $false; Why = (Get-NativeBlockText 'changed' @() $Language) } }
        $to = Join-Path ([IO.Path]::GetDirectoryName($now.Path)) $NewName
        if ((Get-PathKind $to) -ne 'none') { return @{ Ok = $false; Why = (Get-NativeBlockText 'changed' @() $Language) } }
        $a = ConvertTo-LongPath $now.Path 300; $b = ConvertTo-LongPath $to 300
        if ((Get-PathKind $now.Path) -eq 'dir') { [IO.Directory]::Move($a, $b) } else { [IO.File]::Move($a, $b) }
        # (victory itself: a plain folder in its place, for Classic as well. Where that fails, the next start makes it.)
        if ($now.Whole) { try { [void][IO.Directory]::CreateDirectory($a) } catch { } }
        return @{ Ok = $true; Why = '' }
    } catch { return @{ Ok = $false; Why = (Get-NativeBlockText 'failed' @($_.Exception.GetBaseException().Message) $Language) } }
}
# A file's bytes; one that a scanner or a sync program holds is waited for.
function Read-HeldBytes([string]$Path) {
    for ($try = 0; ; $try++) {
        try { return , [IO.File]::ReadAllBytes((ConvertTo-LongPath $Path 300)) }
        catch {
            $e = $_.Exception.GetBaseException()
            if ($try -ge 6 -or $e -is [IO.FileNotFoundException] -or $e -is [IO.DirectoryNotFoundException]) { throw $e }
            Start-Sleep -Milliseconds (50 * ($try + 1))
        }
    }
}

# A save's name as a file name and back: letters, digits, - and _ stay, every other byte is %XX. $null: no such name.
function ConvertTo-SaveFile([string]$Name) {
    return (@([Text.Encoding]::UTF8.GetBytes($Name) | ForEach-Object { if (($_ -ge 48 -and $_ -le 57) -or ($_ -ge 65 -and $_ -le 90) -or ($_ -ge 97 -and $_ -le 122) -or $_ -in 45, 95) { [string][char]$_ } else { '%{0:X2}' -f $_ } }) -join '')
}
function ConvertFrom-SaveFile([string]$File) {
    if (-not $File -or $File -notmatch '^(?:[A-Za-z0-9_-]|%[0-9A-F]{2})+$') { return $null }
    $b = @([regex]::Matches($File, '%([0-9A-F]{2})|(.)') | ForEach-Object { if ($_.Groups[1].Success) { [Convert]::ToByte($_.Groups[1].Value, 16) } else { [byte][char]$_.Groups[2].Value } })
    try { $name = (New-Object Text.UTF8Encoding($false, $true)).GetString([byte[]]$b) } catch { return $null }
    if ((ConvertTo-SaveFile $name) -cne $File) { return $null }
    return $name
}
# The folder of a save: its name, cut to 100 letters, and a sum of all of it (FNV-1a, 64 bits).
function Get-SaveFolderName([string]$Name) {
    $h = [bigint]::Parse('14695981039346656037'); $whole = [bigint]::Pow(2, 64)
    foreach ($b in [Text.Encoding]::UTF8.GetBytes($Name)) { $low = [int]($h % 256); $h = (($h - $low + ($low -bxor [int]$b)) * [bigint]1099511628211) % $whole }
    $f = ConvertTo-SaveFile $Name
    if ($f.Length -gt 100) { $f = $f.Substring(0, 100) }
    return "$f~$('{0:x16}' -f [uint64]$h)"
}

# The names in a version's manifest: each behind its length, four bytes. $null where it is none.
function Read-SaveManifest([byte[]]$Bytes) {
    $names = New-Object System.Collections.ArrayList
    $strict = New-Object Text.UTF8Encoding($false, $true)
    $at = 0
    while ($at -lt $Bytes.Length) {
        if ($at + 4 -gt $Bytes.Length) { return $null }
        $n = [BitConverter]::ToUInt32($Bytes, $at)
        $at += 4
        if ($n -gt $Bytes.Length - $at) { return $null }
        try { [void]$names.Add($strict.GetString($Bytes, $at, [int]$n)) } catch { return $null }
        $at += [int]$n
    }
    if ($names.Count -lt 2) { return $null }
    return , $names
}
function New-SaveManifest([string[]]$Names) {
    $m = New-Object IO.MemoryStream
    foreach ($s in $Names) { $b = [Text.Encoding]::UTF8.GetBytes($s); $m.Write([BitConverter]::GetBytes([uint32]$b.Length), 0, 4); $m.Write($b, 0, $b.Length) }
    return , $m.ToArray()
}

# The newest whole version of a save (a folder "<name>~<16 digits>"): its number and its files. $null where it has none. A
# version that is damaged is passed over for the one before it; one that cannot be read is an error.
function Get-WholeSaveVersion([string]$Dir) {
    $folder = [IO.Path]::GetFileName($Dir)
    $all = @(Get-SubFolders $Dir | ForEach-Object {
            if ([IO.Path]::GetFileName($_) -match '^v(0|[1-9]\d{0,17})$') { [pscustomobject]@{ N = [int64]$Matches[1]; Path = $_ } }
        } | Sort-Object N -Descending)
    foreach ($v in $all) {
        if ((Get-PathKind "$($v.Path)\manifest") -ne 'file') { continue }
        $names = Read-SaveManifest (Read-HeldBytes "$($v.Path)\manifest")
        # (Its own name has to be the one its folder is made of: neither engine takes it otherwise.)
        if ($null -eq $names -or (Get-SaveFolderName $names[0]) -ine $folder) { continue }
        $parts = $names.Count - 2
        $files = @('manifest')
        if ((Get-PathKind "$($v.Path)\blobs") -eq 'file') {
            $said = Read-HeldBytes "$($v.Path)\blobs"
            if ($said.Length -ne 4 -or [BitConverter]::ToUInt32($said, 0) -ne $parts) { continue }
            $files += 'blobs'
        }
        for ($i = 0; $i -lt $parts; $i++) { $files += "$i" }
        if (@($files | Where-Object { (Get-PathKind "$($v.Path)\$_") -ne 'file' }).Count) { continue }
        return [pscustomobject]@{ N = $v.N; Path = $v.Path; Files = $files }
    }
    return $null
}

# A save in the form of the first versions: a folder with its plain name, its parts in it under their names. What it is as
# version 1 of today's form, file -> bytes; $null for any other folder, such as copies a player keeps there.
function Get-OldFormSave([string]$Dir) {
    $name = ConvertFrom-SaveFile ([IO.Path]::GetFileName($Dir))
    if (-not $name -or (Get-SubFolders $Dir).Count) { return $null }
    $parts = New-Object 'System.Collections.Generic.SortedDictionary[string,byte[]]' ([StringComparer]::Ordinal)
    $display = ''; $any = $false
    foreach ($f in [IO.Directory]::GetFiles((ConvertTo-LongPath $Dir 300))) {
        $file = [IO.Path]::GetFileName($f)
        if ($file -in 'desktop.ini', 'thumbs.db') { continue }
        $any = $true
        if ($file -ceq '.display') { $display = [Text.Encoding]::UTF8.GetString((Read-HeldBytes $f)); continue }
        $part = ConvertFrom-SaveFile $file
        if (-not $part) { return $null }
        $bytes = Read-HeldBytes $f
        # (A copy of a version folder holds one of our manifests.)
        if ($file -ceq 'manifest' -and $null -ne (Read-SaveManifest $bytes)) { return $null }
        $parts[$part] = $bytes
    }
    if (-not $any) { return $null }
    $files = [ordered]@{ manifest = (New-SaveManifest (@($name, $display) + @($parts.Keys))); blobs = [BitConverter]::GetBytes([uint32]$parts.Count) }
    $i = 0
    foreach ($k in $parts.Keys) { $files["$i"] = $parts[$k]; $i++ }
    return @{ Folder = (Get-SaveFolderName $name); Files = $files }
}

# Whether Native has a save of its own, in any of its profiles. (The game's settings alone are none.)
function Test-NativeSaves($Place) {
    foreach ($at in @($Place.Title) + @(Get-SubFolders (Join-Path $Place.Title 'profiles'))) {
        # (An import that was cut off has them in a folder of its own, and Native's next start puts them back.)
        $cut = @(Get-SubFolders $at | Where-Object { [IO.Path]::GetFileName($_) -like 'import-apply-*' } | ForEach-Object { Join-Path $_ 'previous\saves' })
        foreach ($user in @(@(Join-Path $at 'saves') + $cut | ForEach-Object { Get-SubFolders $_ })) {
            foreach ($scid in Get-SubFolders $user) {
                foreach ($slot in Get-SubFolders $scid) { if ([IO.Path]::GetFileName($slot) -notlike 'SettingsProfileSettings*' -and (Test-FileInside $slot)) { return $true } }
            }
        }
    }
    return $false
}

function Stop-Unsure([string]$What) { throw (Get-NativeText 'saves_unsure' @($What)) }

# Classic's folder of the title: 7952987A, or 00000000, where versions before had the saves of every player whose game names
# no number of its own, and where those play on (plays_on_zero_id in run.rs).
function Get-ClassicTitleFolder($Place, [string]$GameDir) {
    $real = Join-Path $Place.ClassicData $NativeTitle; $zero = Join-Path $Place.ClassicData '00000000'
    if (-not (Test-FileInside (Join-Path $zero 'saves'))) { return $real }
    # (An import that was cut off has them in a folder of its own until Classic's next start: that is no reason to take the old ones.)
    if (@(Get-SubFolders $real | Where-Object { [IO.Path]::GetFileName($_) -like '.import-apply-*' -and (Test-FileInside $_) }).Count) { return $real }
    if (-not (Test-FileInside (Join-Path $real 'saves'))) { return $zero }
    if (@(Get-SubFolders (Join-Path $real 'save-backups') | Where-Object { [IO.Path]::GetFileName($_) -like 'zero-id-recovery-*' }).Count) { return $real }
    # Saves in both: the game's own file decides, as it does for Classic.
    $config = if ($GameDir) { Join-Path $GameDir 'MicrosoftGame.config' } else { '' }
    if (-not $GameDir -or -not [IO.Directory]::Exists((ConvertTo-LongPath $GameDir 240))) { Stop-Unsure '7952987A, 00000000' }
    if ((Get-PathKind $config) -ne 'file') { return $zero }
    $text = [Text.Encoding]::UTF8.GetString((Read-HeldBytes $config))
    if ($text -notmatch '<TitleId>\s*(?:0[xX])?([0-9A-Fa-f\s]+?)\s*</TitleId>') { return $zero }
    $named = ($Matches[1] -replace '\s', '').TrimStart('0')
    if (-not $named) { return $zero }
    if ($named -ine $NativeTitle) { Stop-Unsure $named }
    return $real
}

# Where the saves lie that Classic would play now. Throws where that cannot be told.
function Get-ClassicSaveSource($Place, [string]$GameDir = '') {
    $title = Get-ClassicTitleFolder $Place $GameDir
    $id = [IO.Path]::GetFileName($title)
    $o = @{ Title = $title; Of = $(if ($id -eq '00000000') { $id } else { 'first' }); At = $title; Common = ''; Zero = $id -eq '00000000' }
    # (Off, Classic plays the first one whatever stands there.)
    if ($Place.Playthroughs) {
        $all = Join-Path $title 'playthroughs'
        $chosen = Join-Path $all 'chosen.txt'
        if ((Get-PathKind $chosen) -eq 'none') {
            if (@(Get-SubFolders $all | Where-Object { [IO.Path]::GetFileName($_) -match '^p\d{8}-\d{6}(?:-\d{1,3})?$' }).Count) { Stop-Unsure 'playthroughs\chosen.txt' }
        } else {
            $text = [Text.Encoding]::UTF8.GetString((Read-HeldBytes $chosen)).TrimStart([char]0xFEFF)
            if ($text -cnotmatch '^xiaohu playthrough chosen 1\r?\nplaythrough=(first|p\d{8}-\d{6}(?:-\d{1,3})?)\r?\nend\s*$') { Stop-Unsure 'playthroughs\chosen.txt' }
            if ($Matches[1] -ne 'first') {
                $o.Of = $Matches[1]
                if ((Get-PathKind (Join-Path $all $o.Of)) -ne 'dir') { Stop-Unsure "playthroughs\$($o.Of)" }
                $o.At = Join-Path $all "$($o.Of)\$id"
                $o.Common = Join-Path $title 'saves'
            }
        }
    }
    # An import that was cut off has the saves in a folder of its own until Classic starts and puts them back.
    if (-not (Test-FileInside (Join-Path $o.At 'saves')) -and @(Get-SubFolders $o.At | Where-Object { [IO.Path]::GetFileName($_) -like '.import-apply-*' -and (Test-FileInside $_) }).Count) { Stop-Unsure '.import-apply' }
    return $o
}

# Bytes put on the disk before they count, and read back. Returns their SHA-256.
function Write-FileProved([byte[]]$Bytes, [string]$To) {
    $long = ConvertTo-LongPath $To 300
    [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($long))
    $f = New-Object IO.FileStream($long, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
    try { $f.Write($Bytes, 0, $Bytes.Length); $f.Flush($true) } finally { $f.Dispose() }
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        $a = [BitConverter]::ToString($sha.ComputeHash($Bytes)) -replace '-', ''
        $b = [BitConverter]::ToString($sha.ComputeHash((Read-HeldBytes $To))) -replace '-', ''
    } finally { $sha.Dispose() }
    if ($a -cne $b) { throw "the copied file $([IO.Path]::GetFileName($To)) did not match the original; check the disk and the virus scanner, then try again" }
    return $a.ToLowerInvariant()
}
# By its content, never as a second name of the same file: Native would write into Classic's then.
function Copy-FileProved([string]$From, [string]$To) { return (Write-FileProved (Read-HeldBytes $From) $To) }

# The files below a folder as copy jobs. A link is not followed and counted in $Left; so is what goes over $Most bytes.
function Get-TreeJobs([string]$Dir, [string]$To, [hashtable]$Left, [int64]$Most = [int64]::MaxValue) {
    $jobs = New-Object System.Collections.ArrayList
    if ((Get-PathKind $Dir) -ne 'dir') { return , $jobs }
    $root = ConvertTo-LongPath $Dir 300
    $sum = [int64]0
    $dirs = New-Object System.Collections.Queue
    $dirs.Enqueue($root)
    while ($dirs.Count) {
        $d = $dirs.Dequeue()
        foreach ($sub in [IO.Directory]::GetDirectories($d)) { if (Test-LinkFolder $sub) { $Left.N++ } else { $dirs.Enqueue($sub) } }
        foreach ($f in @([IO.Directory]::GetFiles($d) | ForEach-Object { New-Object IO.FileInfo($_) } | Sort-Object LastWriteTimeUtc -Descending)) {
            if ((Test-LinkFolder $f.FullName) -or $sum + $f.Length -gt $Most) { $Left.N++; continue }
            $sum += $f.Length
            [void]$jobs.Add(@{ From = $f.FullName; To = "$To$($f.FullName.Substring($root.Length))"; Size = $f.Length })
        }
    }
    return , $jobs
}

# Whether Native plays with its folder now: it holds the file "playing" open for itself alone.
function Test-NativePlaying($Place) {
    $at = Join-Path $Place.Title 'playing'
    if ((Get-PathKind $at) -eq 'none') { return $false }
    try { (New-Object IO.FileStream((ConvertTo-LongPath $at 300), [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)).Dispose(); return $false }
    catch { return (Get-PathKind $at) -ne 'none' }
}

# Holds what keeps Classic (and Native while it plays) from these saves: .saves-in-use, as an import does, and the file each
# game holds while it runs. They are only opened, never made. An older Classic has none, so its program must not run either:
# $Running says whether one does. Ok is false while somebody plays or where that cannot be told; the Files are to be closed.
function Lock-ClassicSaves($Place, [scriptblock]$Running = { @(Get-GameProcesses).Count -gt 0 }) {
    $o = @{ Ok = $false; Files = (New-Object System.Collections.ArrayList) }
    try {
        if (Test-NativePlaying $Place) { return $o }
        if (& $Running) { return $o }
        $files = @()
        if ((Get-PathKind $Place.ClassicData) -eq 'dir') { $files = @([IO.Directory]::GetFiles((ConvertTo-LongPath $Place.ClassicData 300), '.*-in-use') | Where-Object { [IO.Path]::GetFileName($_) -match '^\.(?:saves|game-[0-9A-Fa-f]{8})-in-use$' }) }
        foreach ($at in $files) {
            $f = New-Object IO.FileStream($at, [IO.FileMode]::Open, [IO.FileAccess]::Read, ([IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete))
            [void]$o.Files.Add($f)
            if ($at -like '*.saves-in-use') { $f.Lock(0, [long]::MaxValue) } else { $f.Lock(1073741824, 1) }
        }
        $o.Ok = $true
    } catch { }
    if (-not $o.Ok) { Unlock-ClassicSaves $o }
    return $o
}
function Unlock-ClassicSaves($Lock) { foreach ($f in $Lock.Files) { try { $f.Dispose() } catch { } }; $Lock.Files.Clear() }

function Get-AsideName([string]$Title) {
    $aside = "$Title.before-$((Get-Date).ToString('yyyyMMdd-HHmmss', [Globalization.CultureInfo]::InvariantCulture))"
    for ($i = 2; (Get-PathKind $aside) -ne 'none'; $i++) { $aside = ($aside -replace '_\d+$', '') + "_$i" }
    return $aside
}
# Renames a folder. A virus scanner holds a file in it for a moment, and Windows refuses then: tried again for some seconds.
function Move-NativeFolder([string]$From, [string]$To, [int]$Tries = 25) {
    for ($i = 1; ; $i++) {
        try { [IO.Directory]::Move($From, $To); return }
        catch { if ($i -ge $Tries -or -not [IO.Directory]::Exists($From) -or [IO.Directory]::Exists($To)) { throw }; Start-Sleep -Milliseconds 200 }
    }
}
# Whether there is anything for Repair-NativeCopy to do. Only looks.
function Test-NativeLeftover($Place) { return @(Get-SubFolders $Place.Data | Where-Object { [IO.Path]::GetFileName($_) -match "^(?:$NativeTitle\.swap-|\.seed-native-)" }).Count -gt 0 }
# What a copy that was cut off (power, a closed launcher) left in Native's folder: the old folder goes back into its place where
# the new one had not come into it, and half made copies nobody works on go.
function Repair-NativeCopy($Place) {
    $long = { param($p) ConvertTo-LongPath $p 300 }
    foreach ($swap in @(Get-SubFolders $Place.Data | Where-Object { [IO.Path]::GetFileName($_) -match "^$NativeTitle\.swap-" } | Sort-Object -Descending)) {
        Assert-NativeWrite $swap $Place
        if ((Get-PathKind $Place.Title) -ne 'none' -and (Get-PathKind (Join-Path $Place.Title 'seeded-from.txt')) -eq 'none' -and -not (Test-NativeSaves $Place)) {
            # (A start in between has made an empty one.)
            Move-NativeFolder (& $long $Place.Title) (& $long (Get-AsideName $Place.Title))
        }
        if ((Get-PathKind $Place.Title) -eq 'none') { Move-NativeFolder $swap (& $long $Place.Title) } else { Move-NativeFolder $swap (& $long (Get-AsideName $Place.Title)) }
    }
    foreach ($half in @(Get-SubFolders $Place.Data | Where-Object { [IO.Path]::GetFileName($_) -match '^\.seed-native-[0-9a-f-]+$' })) {
        Assert-NativeWrite $half $Place
        $owner = "$half\.owner"
        try {
            if ((Get-PathKind $owner) -eq 'file') { (New-Object IO.FileStream($owner, [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)).Dispose() }
            elseif (((Get-Date) - [IO.Directory]::GetLastWriteTime($half)).TotalMinutes -lt 10) { continue }
            [IO.Directory]::Delete($half, $true)
        } catch { }   # (Another launcher is copying there now.)
    }
    # And a half copy of Classic's saves from the way back.
    $before = Join-Path $Place.Data 'classic-before'
    if (-not (Test-LinkFolder $before)) {
        foreach ($half in @(Get-SubFolders $before | Where-Object { $_ -like '*.half' -and -not (Test-LinkFolder $_) })) { Assert-NativeWrite $half $Place; try { [IO.Directory]::Delete($half, $true) } catch { } }
    }
}

# How many saves a folder "saves" holds, and when the last one was written. (The game's settings alone are none.)
function Get-SaveCount([string]$SavesDir) {
    $o = @{ Saves = 0; Last = $null }
    foreach ($user in Get-SubFolders $SavesDir) {
        foreach ($scid in Get-SubFolders $user) {
            foreach ($slot in Get-SubFolders $scid) {
                if ([IO.Path]::GetFileName($slot) -like 'SettingsProfileSettings*' -or -not (Test-FileInside $slot)) { continue }
                $o.Saves++
                # (The manifest is written with each version; a save in the form of the first versions has none, and its folder must do.)
                $times = @(Get-SubFolders $slot | Where-Object { [IO.Path]::GetFileName($_) -match '^v\d+$' -and (Get-PathKind "$_\manifest") -eq 'file' } | ForEach-Object { [IO.File]::GetLastWriteTime((ConvertTo-LongPath "$_\manifest" 300)) })
                if (-not $times.Count) { $times = @([IO.Directory]::GetLastWriteTime((ConvertTo-LongPath $slot 300))) }
                foreach ($t in $times) { if ($null -eq $o.Last -or $t -gt $o.Last) { $o.Last = $t } }
            }
        }
    }
    return $o
}

# What Classic and Native have where both have saves: how many each, and when the last one was written. Newer: that was in Classic. Mark: when,
# for launcher.ini, so that who plays both is asked once for it. $null: one of them has none, or it cannot be told. Only looks.
function Get-BothSaves($Place, [string]$GameDir = '') {
    try {
        if ($Place.Trouble) { return $null }
        # (All its profiles together: what was played in another one is no older copy.)
        $native = @{ Saves = 0; Last = $null }
        foreach ($at in @($Place.Title) + @(Get-SubFolders (Join-Path $Place.Title 'profiles'))) {
            # (Not Join-Path: in Windows PowerShell it knows no path that begins with \\?\, and so begin the folders of profiles.)
            $n = Get-SaveCount "$at\saves"
            $native.Saves += $n.Saves
            if ($null -ne $n.Last -and ($null -eq $native.Last -or $n.Last -gt $native.Last)) { $native.Last = $n.Last }
        }
        if (-not $native.Saves) { return $null }
        $classic = Get-SaveCount (Join-Path (Get-ClassicSaveSource $Place $GameDir).At 'saves')
        if (-not $classic.Saves) { return $null }
        return @{ Classic = $classic; Native = $native; Newer = $classic.Last -gt $native.Last; Mark = "$($classic.Last.ToUniversalTime().Ticks)" }
    } catch { return $null }
}
function Get-BothSavesText($Both, [string]$Language = '') {
    $lines = @(foreach ($e in 'classic', 'native') { Get-NativeText 'page_has' @((Get-NativeText $e @() $Language), $Both[$e].Saves, $Both[$e].Last.ToString('g')) $Language })
    if ($Both.Newer) { $lines = @(Get-NativeText 'saves_newer' @() $Language) + $lines }
    return ($lines -join "`n")
}

# For the Saves page: which engine PLAY starts, and what each has, that one first. (Native: its first profile, which the launcher starts.)
function Get-EngineSavesText($Place, [string]$ClassicSaves, [string]$Engine, [string]$Language = '') {
    $lines = @(Get-NativeText 'page_now' @((Get-NativeText $Engine @() $Language)) $Language)
    $classic = Get-SaveCount $ClassicSaves
    foreach ($e in @($Engine, $(if ($Engine -eq 'native') { 'classic' } else { 'native' }))) {
        $dir = if ($e -eq 'native') { Join-Path $Place.Title 'saves' } else { $ClassicSaves }
        $has = if ($e -eq 'native') { Get-SaveCount $dir } else { $classic }
        $name = Get-NativeText $e @() $Language
        if ($has.Saves) { $lines += "$(Get-NativeText 'page_has' @($name, $has.Saves, $has.Last.ToString('g')) $Language)`n$dir" }
        else {
            $none = Get-NativeText 'page_none' @($name) $Language
            if ($e -eq 'native' -and $classic.Saves -and -not (Test-NativeSaves $Place)) { $none = "$none $(Get-NativeText 'page_first' @() $Language)" }
            $lines += $none
        }
    }
    $lines += Get-NativeText 'page_apart' @() $Language
    return ($lines -join "`n`n")
}

# Where the chosen engine keeps its saves and backups (for the Saves page and "Open Save Folder").
# Native's folder comes from Get-NativePlace (also when moved via XIAOHU_NATIVE_DATA_DIR or XIAOHU_HOME).
function Get-EngineSavePaths($Menu, [string]$Repo, [string]$Engine, $ClassicPaths) {
    $hasNative = [bool](Get-NativeExe $Repo)
    if ($Engine -eq 'native' -and $hasNative) {
        $place = Get-NativePlace $Menu $Repo
        $titleDir = if ($place.Title) { [string]$place.Title } else { '' }
        return @{
            Engine     = 'native'
            ShowEngine = $true
            DataDir    = [string]$place.Data
            TitleDir   = $titleDir
            SavesDir   = if ($titleDir) { Join-Path $titleDir 'saves' } else { '' }
            BackupsDir = if ($titleDir) { Join-Path $titleDir 'save-backups' } else { '' }
            Trouble    = [string]$place.Trouble
            Classic    = $ClassicPaths
        }
    }
    return @{
        Engine     = 'classic'
        ShowEngine = $hasNative
        DataDir    = if ($ClassicPaths) { [string]$ClassicPaths.DataDir } else { '' }
        TitleDir   = if ($ClassicPaths) { [string]$ClassicPaths.TitleDir } else { '' }
        SavesDir   = if ($ClassicPaths) { [string]$ClassicPaths.SavesDir } else { '' }
        BackupsDir = if ($ClassicPaths) { [string]$ClassicPaths.BackupsDir } else { '' }
        Trouble    = if ($ClassicPaths) { [string]$ClassicPaths.Trouble } else { '' }
        Classic    = $ClassicPaths
    }
}

# The folder "Open Save Folder" / "Open Backups Folder" opens for the chosen engine ('' where none exists yet or there is trouble).
function Get-EngineSaveOpenTarget($Paths, [switch]$Backups) {
    if (-not $Paths -or $Paths.Trouble) { return '' }
    $order = if ($Backups) { @($Paths.BackupsDir, $Paths.TitleDir) } else { @($Paths.SavesDir, $Paths.TitleDir, $Paths.DataDir) }
    foreach ($dir in $order) {
        if ($dir -and [IO.Directory]::Exists((ConvertTo-LongPath $dir 300))) { return (ConvertTo-PlainPath $dir) }
    }
    return ''
}

# Read-only container and backup counts for the Saves page; safe on long, Unicode, read-only and cloud folders in PS 5.1 and 7.
function Get-EngineSaveSummary($Paths) {
    $o = @{ SavesExists = $false; Containers = 0; Backups = 0 }
    if (-not $Paths -or $Paths.Trouble) { return $o }
    $savesLong = if ($Paths.SavesDir) { ConvertTo-LongPath $Paths.SavesDir 300 } else { '' }
    if ($savesLong -and [IO.Directory]::Exists($savesLong)) {
        $o.SavesExists = $true
        try {
            $scidLong = "$($savesLong.TrimEnd('\'))\0009000000000001\00000000-0000-0000-0000-0000$($NativeTitle.ToLowerInvariant())"
            if ([IO.Directory]::Exists($scidLong)) {
                $o.Containers = @([IO.Directory]::GetDirectories($scidLong) | Where-Object {
                        $n = [IO.Path]::GetFileName($_)
                        $n -like '*~*' -and $n -notlike 'SettingsProfileSettings*'
                    }).Count
            }
        } catch { }
    }
    $bakLong = if ($Paths.BackupsDir) { ConvertTo-LongPath $Paths.BackupsDir 300 } else { '' }
    if ($bakLong -and [IO.Directory]::Exists($bakLong)) {
        try {
            $zipBackups = @([IO.Directory]::GetFiles($bakLong, '*.zip')).Count
            $autoBackups = @([IO.Directory]::GetDirectories($bakLong) | Where-Object { [IO.Path]::GetFileName($_) -match '^(?:saves|zero-id-recovery)-\d{8}-\d{6}(-[1-9]\d*)?$' }).Count
            $o.Backups = $zipBackups + $autoBackups
        } catch { }
    }
    return $o
}

# What an import of saves, which goes to Classic, means for Native: 'ask' where Native has saves of its own (it takes Classic's over only
# once, so it would go on with those), 'first' where it was chosen and has none yet, '' where the player has nothing to do with it.
function Get-ImportOffer($Place, [string]$Repo, [string]$Engine) {
    if (-not (Get-NativeExe $Repo) -or $Place.Trouble) { return '' }
    if (Test-NativeSaves $Place) { return 'ask' }
    return $(if ($Engine -eq 'native') { 'first' } else { '' })
}

# Copies Classic's saves (the newest whole version of each), the files the game stored beside them, and the trophies into
# Native's folder. -Again: also where Native has saves; what it had is put aside whole and never deleted.
# Returns State: kept (Native has saves of its own), copied, none (Classic has no save, and nothing was changed), busy, failed.
# Saves; Left: saves no version of which is whole; StorageLeft: stored files left out; Aside; Why.
# SettingsKept: Native went on with its own game settings, and Classic has others.
function Copy-ClassicSaves($Place, [string]$GameDir = '', [switch]$Again, [int64]$FreeMB = -2, [scriptblock]$Running = { @(Get-GameProcesses).Count -gt 0 }) {
    $o = @{ State = 'failed'; Saves = 0; Left = 0; StorageLeft = 0; Aside = ''; SettingsKept = $false; Why = '' }
    if ($Place.Trouble) { $o.Why = $Place.Trouble; return $o }
    $lock = $null; $owner = $null
    $stage = Join-Path $Place.Data ".seed-native-$([guid]::NewGuid().ToString())"
    try {
        if (Test-NativePlaying $Place) { $o.State = 'busy'; $o.Why = Get-NativeText 'saves_busy'; return $o }
        # Nothing is cleared away before the lock is ours: somebody may still be reading from a folder that looks left behind.
        $has = Test-NativeSaves $Place
        if (-not $Again -and $has -and -not (Test-NativeLeftover $Place)) { $o.State = 'kept'; return $o }
        $lock = Lock-ClassicSaves $Place $Running
        # (With saves of its own too: an import may still be at work on what looks left behind, and Native cannot play beside one.)
        if (-not $lock.Ok) { $o.State = 'busy'; $o.Why = Get-NativeText 'saves_busy'; return $o }
        Repair-NativeCopy $Place
        $has = Test-NativeSaves $Place
        if (-not $Again -and $has) { $o.State = 'kept'; return $o }
        $from = Get-ClassicSaveSource $Place $GameDir
        Assert-NativeWrite $stage $Place

        # What is to be copied, all of it looked at before anything is written.
        $jobs = New-Object System.Collections.ArrayList
        $user = '0009000000000001'; $ours = "00000000-0000-0000-0000-0000$($NativeTitle.ToLowerInvariant())"; $zero = '00000000-0000-0000-0000-000000000000'
        $slots = @{}; $elsewhere = 0
        $sources = @(@{ Dir = (Join-Path $from.At 'saves'); Only = $false })
        if ($from.Common) { $sources += @{ Dir = $from.Common; Only = $true } }
        foreach ($src in $sources) {
            foreach ($scid in Get-SubFolders (Join-Path $src.Dir $user)) {
                $scidName = [IO.Path]::GetFileName($scid)
                # (Of a game without a number of its own; the same saves, and Native knows them by the number.)
                if ($from.Zero -and $scidName -eq $zero) { $scidName = $ours }
                $found = New-Object System.Collections.ArrayList
                $folders = @(Get-SubFolders $scid | Where-Object { [IO.Path]::GetFileName($_) -notmatch '\.' })
                foreach ($slot in @($folders | Where-Object { [IO.Path]::GetFileName($_) -like '*~*' })) {
                    $v = Get-WholeSaveVersion $slot
                    if ($null -eq $v) { if (-not $src.Only -and (Test-FileInside $slot)) { $o.Left++ }; continue }
                    [void]$found.Add(@{ Name = [IO.Path]::GetFileName($slot); Jobs = @($v.Files | ForEach-Object { @{ From = "$($v.Path)\$_"; To = "v$([Math]::Max([int64]1, $v.N))\$_"; Size = (New-Object IO.FileInfo("$($v.Path)\$_")).Length } }) })
                }
                foreach ($old in @($folders | Where-Object { [IO.Path]::GetFileName($_) -notlike '*~*' })) {
                    $s = Get-OldFormSave $old
                    # (Where both forms are there, today's counts, as with Classic.)
                    if ($null -eq $s -or @($found | Where-Object { $_.Name -ieq $s.Folder }).Count) { continue }
                    [void]$found.Add(@{ Name = $s.Folder; Jobs = @($s.Files.Keys | ForEach-Object { @{ Bytes = $s.Files[$_]; To = "v1\$_"; Size = $s.Files[$_].Length } }) })
                }
                foreach ($f in $found) {
                    $settings = $f.Name -like 'SettingsProfileSettings*'
                    if ($src.Only -and -not $settings) { continue }
                    $rel = "saves\$user\$scidName\$($f.Name)"
                    if ($slots.ContainsKey($rel)) { if ($src.Only) { continue }; Stop-Unsure $f.Name }
                    $slots[$rel] = $true
                    if (-not $settings) { if ($scidName -eq $ours) { $o.Saves++ } else { $elsewhere++ } }
                    foreach ($j in $f.Jobs) { $j.To = "$rel\$($j.To)"; [void]$jobs.Add($j) }
                }
            }
        }
        if (-not $o.Saves) {
            if ($o.Left) { throw (Get-NativeText 'saves_left' @($o.Left)) }
            if ($elsewhere) { Stop-Unsure "saves\$user" }
            # Nothing takes the place of what Native has, and what was copied before is not copied at each start.
            if ($has -or (Get-PathKind (Join-Path $Place.Title 'seeded-from.txt')) -ne 'none') { $o.State = 'none'; return $o }
        }
        $left = @{ N = 0 }
        foreach ($j in (Get-TreeJobs (Join-Path $from.Title 'storage') 'storage' $left $NativeStorageMaxBytes)) { [void]$jobs.Add($j) }
        $trophies = Join-Path $from.Title 'achievements.txt'
        if ((Get-PathKind $trophies) -eq 'file') { [void]$jobs.Add(@{ From = $trophies; To = 'achievements.txt'; Size = 0 }) }
        $o.StorageLeft = $left.N
        if (-not $jobs.Count) { $o.State = 'none'; return $o }
        # The game's own settings, one container after the other. Native's stay where the player changed them there, and where Classic brings none.
        # Classic's come where Native has no game yet, where Native's hold nothing, and where Native's are still what the last copy brought.
        $own = @()
        $natSet = try { Get-NativeSettingsJobs $Place } catch { if ($Again) { throw }; @{ Slots = @(); Jobs = @() } }   # (They lie aside whole: no reason not to play.)
        foreach ($rel in $natSet.Slots) {
            $mine = @($natSet.Jobs | Where-Object { $_.To.StartsWith("$rel\", [StringComparison]::OrdinalIgnoreCase) })
            $theirs = @($jobs | Where-Object { $_.To.StartsWith("$rel\", [StringComparison]::OrdinalIgnoreCase) })
            if ($theirs.Count) {
                $a = Get-SettingsSums $mine; $b = Get-SettingsSums $theirs
                if ($b.Holds -and (-not $has -or -not $a.Holds -or (Test-SettingsSeeded $Place $rel $a.Sums))) { continue }
                if (-not (Test-SameSums $a.Sums $b.Sums)) { $o.SettingsKept = $true }
                $rest = New-Object System.Collections.ArrayList
                foreach ($j in $jobs) { if (-not $j.To.StartsWith("$rel\", [StringComparison]::OrdinalIgnoreCase)) { [void]$rest.Add($j) } }
                $jobs = $rest
            }
            $slots[$rel] = $true; $own += "own=$rel"
            foreach ($j in $mine) { [void]$jobs.Add($j) }
        }
        # What else is Native's own there (settings, its other profiles) goes along; its old folder stays beside it, whole.
        if ((Get-PathKind $Place.Title) -eq 'dir') {
            $title = ConvertTo-LongPath $Place.Title 300
            foreach ($f in [IO.Directory]::GetFiles($title)) { $n = [IO.Path]::GetFileName($f); if ($n -notin 'achievements.txt', 'seeded-from.txt', 'playing') { [void]$jobs.Add(@{ From = $f; To = $n; Size = (New-Object IO.FileInfo($f)).Length }) } }
            foreach ($d in [IO.Directory]::GetDirectories($title)) { $n = [IO.Path]::GetFileName($d); if ($n -notin 'saves', 'storage', 'temp', 'save-backups') { foreach ($j in (Get-TreeJobs $d $n $left)) { [void]$jobs.Add($j) } } }
        }
        $needMB = [int64][Math]::Ceiling((@($jobs | ForEach-Object { $_.Size }) | Measure-Object -Sum).Sum / 1MB) + 512
        $drive = Get-DriveRootFromPath $Place.Data
        $free = if ($FreeMB -ge -1) { $FreeMB } else { Get-FreeDriveMB $drive }
        if ($free -ge 0 -and $free -lt $needMB) { throw (Get-NativeText 'no_room' @($drive.TrimEnd(':'), (Format-NativeGB $needMB), (Format-NativeGB $free))) }

        $new = Join-Path $stage $NativeTitle
        [void][IO.Directory]::CreateDirectory((ConvertTo-LongPath $new 300))
        $owner = New-Object IO.FileStream((ConvertTo-LongPath "$stage\.owner" 300), [IO.FileMode]::CreateNew, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
        $sums = New-Object System.Collections.ArrayList
        foreach ($j in $jobs) { [void]$sums.Add("$(if ($j.ContainsKey('Bytes')) { Write-FileProved $j.Bytes "$new\$($j.To)" } else { Copy-FileProved $j.From "$new\$($j.To)" })  $($j.To)") }
        # Read once more as Native will read them.
        foreach ($rel in $slots.Keys) { if ($null -eq (Get-WholeSaveVersion "$new\$rel")) { throw "the copied save $([IO.Path]::GetFileName($rel)) was incomplete; close other programs that use that folder and try again" } }
        $note = @('# The saves here are a copy of those of Classic. Classic never reads this folder.',
            "copied=$((Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ', [Globalization.CultureInfo]::InvariantCulture))", "from=$($from.Of)", "saves=$($o.Saves)", "left_out=$($o.Left)", "stored_left_out=$($o.StorageLeft)") + $own + @($sums)
        [void](Write-FileProved ([Text.Encoding]::UTF8.GetBytes(($note -join "`r`n") + "`r`n")) "$new\seeded-from.txt")

        # Into its place. A cut between the two steps leaves the old one as ".swap-", which the next start puts back.
        $title = ConvertTo-LongPath $Place.Title 300; $new = ConvertTo-LongPath $new 300
        if ((Get-PathKind $Place.Title) -ne 'none') {
            $swap = ConvertTo-LongPath "$($Place.Title).swap-$((Get-Date).ToString('yyyyMMdd-HHmmss-fff', [Globalization.CultureInfo]::InvariantCulture))" 300
            Move-NativeFolder $title $swap
            try { Move-NativeFolder $new $title } catch { Move-NativeFolder $swap $title; throw }
            # (The new ones are in their place: what goes wrong from here on is no failure. The next start gives the old folder its name.)
            $aside = Get-AsideName $Place.Title
            try { Move-NativeFolder $swap (ConvertTo-LongPath $aside 300); $o.Aside = $aside } catch { $o.Aside = $swap }
        } else { Move-NativeFolder $new $title }
        $o.State = 'copied'
    } catch { $o.State = 'failed'; $o.Why = $_.Exception.GetBaseException().Message }
    finally {
        if ($owner) { $owner.Dispose() }
        try { if ((Get-PathKind $stage) -ne 'none') { [IO.Directory]::Delete((ConvertTo-LongPath $stage 300), $true) } } catch { }
        if ($lock) { Unlock-ClassicSaves $lock }
    }
    return $o
}

function Test-NativeSettingsContainerName([string]$Name) {
    return ($Name -match '^SettingsProfileSettings[^~\\/:*?"<>|]*~[0-9A-Fa-f]{16}$')
}

# The sums of a container's files by their names, and whether any of its parts holds something. (A power cut can leave a file of its full
# length with nothing but noughts in it; its manifest does not show that.)
function Get-SettingsSums($Jobs) {
    $o = @{ Holds = $false; Sums = @{} }
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        foreach ($j in $Jobs) {
            $bytes = if ($j.ContainsKey('Bytes')) { $j.Bytes } else { Read-HeldBytes $j.From }
            $name = [IO.Path]::GetFileName($j.To)
            $o.Sums[$name] = [BitConverter]::ToString($sha.ComputeHash([byte[]]$bytes)) -replace '-', ''
            if ($name -match '^\d+$' -and -not $o.Holds) { foreach ($b in $bytes) { if ($b) { $o.Holds = $true; break } } }
        }
    } finally { $sha.Dispose() }
    return $o
}
function Test-SameSums([hashtable]$A, [hashtable]$B) {
    if ($A.Count -ne $B.Count) { return $false }
    foreach ($k in $A.Keys) { if ("$($A[$k])" -ine "$($B[$k])") { return $false } }
    return $true
}
# Whether Native's settings are still those the last copy brought from Classic. ("own=" in its note: they were Native's own then already.)
function Test-SettingsSeeded($Place, [string]$Rel, [hashtable]$Sums) {
    $seed = Join-Path $Place.Title 'seeded-from.txt'
    if ((Get-PathKind $seed) -ne 'file') { return $false }
    $was = @{}
    foreach ($line in ([Text.Encoding]::UTF8.GetString((Read-HeldBytes $seed)) -split '\r?\n')) {
        if ($line -ieq "own=$Rel") { return $false }
        if ($line -notmatch '^([0-9a-fA-F]{64})  (.+)$') { continue }
        $sum = $Matches[1]; $to = $Matches[2]
        if ($to.StartsWith("$Rel\", [StringComparison]::OrdinalIgnoreCase)) { $was[[IO.Path]::GetFileName($to)] = $sum }
    }
    return ($was.Count -gt 0 -and (Test-SameSums $was $Sums))
}

# Native's own valid SettingsProfileSettings* containers (never follows links).
function Get-NativeSettingsJobs($Place) {
    $o = @{ Slots = @(); Jobs = @() }
    if (-not $Place -or -not $Place.Title -or (Get-PathKind $Place.Title) -ne 'dir') { return $o }
    $user = '0009000000000001'; $ours = "00000000-0000-0000-0000-0000$($NativeTitle.ToLowerInvariant())"
    $natSaves = Join-Path $Place.Title 'saves'; $natUser = Join-Path $natSaves $user; $natScid = Join-Path $natUser $ours
    if ((Test-LinkFolder $Place.Title) -or (Test-LinkFolder $natSaves) -or (Test-LinkFolder $natUser) -or (Test-LinkFolder $natScid)) { return $o }
    $slots = @(); $jobs = @()
    foreach ($slot in @(Get-SubFolders $natScid | Sort-Object)) {
        $name = [IO.Path]::GetFileName($slot)
        if (-not (Test-NativeSettingsContainerName $name) -or $name -match '\.' -or (Test-LinkFolder $slot)) { continue }
        $v = Get-WholeSaveVersion $slot
        if ($null -eq $v -or (Test-LinkFolder $v.Path) -or @($v.Files | Where-Object { Test-LinkFolder "$($v.Path)\$_" }).Count) { continue }
        $rel = "saves\$user\$ours\$name"
        $slots += $rel
        foreach ($file in $v.Files) {
            $jobs += @{ From = "$($v.Path)\$file"; To = "$rel\v$([Math]::Max([int64]1, $v.N))\$file"; Size = (New-Object IO.FileInfo((ConvertTo-LongPath "$($v.Path)\$file" 300))).Length }
        }
    }
    $o.Slots = $slots; $o.Jobs = $jobs
    return $o
}

# ---- The settings handed over -----------------------------------------------------------------------------------
# Native reads Classic's two files itself at every start (victory-settings.txt and settings.ini, only read) and is told here
# where they are. What becomes of each row stands in one table for the program and this window: classic-settings.txt, six
# fields between |: row, how, names, places, values, unset. Nothing is written into Native's own settings.ini: a line there is
# the player's choice in Native's menu, and goes before everything chosen here. (But a row changed here later is the later choice: Clear-NativeKeptRows.)

# The table: row -> How, Places, Values. Empty where it is not in this folder: then nothing is said of any row.
function Read-NativeTable([string]$Repo) {
    $rows = @{}
    foreach ($rel in 'scripts\classic-settings.txt', 'native\shared\classic-settings.txt') {
        $file = Join-Path $Repo $rel
        if (-not [IO.File]::Exists($file)) { continue }
        try {
            foreach ($l in [IO.File]::ReadAllLines($file, [Text.Encoding]::UTF8)) {
                if ($l -match '^\s*(?:#|$)') { continue }
                $f = @($l -split '\|' | ForEach-Object { $_.Trim() })
                if ($f.Count -ge 5 -and $f[0]) { $rows[$f[0]] = @{ How = $f[1]; Places = $f[3]; Values = $f[4] } }
            }
        } catch { $rows = @{} }
        break
    }
    return $rows
}

# The settings page has its rows from Classic's program. One of Native's own is put beside them: "60 fps", a switch the F1 menu has too (row fps60).
# Off, or its line taken out, and everything is as it was: it changes no other line. $Schema: ConvertFrom-F1SchemaJson's; what it is given it gives back.
# Every GeForce RTX is offered it, one of the same make for work, and as a beta a Radeon RX 6000, 7000 or 9000 (offers in panels\f1\base\sixty.rs).
function Test-NativeSixtyCard([string]$Name) { return ((Test-NativeDlaaCard $Name) -or [bool](Get-NativeSixtyRadeon $Name)) }
# DLAA is NVIDIA's: for an RTX alone.
function Test-NativeDlaaCard([string]$Name) { return ($Name -match '\bRTX(?![a-z])') }
# The number of such a Radeon, with the M or S of a laptop's ('7600M'); '' for any other card. As radeon_pace in panels\f1\base\rig.rs reads the name.
function Get-NativeSixtyRadeon([string]$Name) { return $(if ($Name -match '\bRX[^A-Za-z0-9]+([679]\d{3}[MS]*)(?![A-Za-z0-9])') { $Matches[1] } else { '' }) }
# Whether a variable from outside holds ray tracing on in Native, which goes before "60 fps" there: a starter file of the Radeon test ($Try: Get-NativeTry's), a
# line of victory-settings.txt ($Menu) or this window's environment, in the order New-NativeStart hands them on.
function Test-NativeRaysHeldOn($Menu, $Try = $null) {
    $said = @(foreach ($v in $(if ($Try) { $Try['XIAOHU_NATIVE_RAY_TRACING'] }), $(if ($Menu) { $Menu['XIAOHU_NATIVE_RAY_TRACING'] }), $env:XIAOHU_NATIVE_RAY_TRACING) { if ("$v".Trim()) { "$v".Trim() } })
    return [bool]($said.Count -and $said[0] -notin 'off', '0', 'false', 'no')
}
# The same table as in sixty.rs, as far as this window speaks of it: how many pixels of the world the card draws in time (Pixels; Beside: with Ray
# Reconstruction, 0 where that rests), whether ray tracing goes off (NoRays), and whether 2560x1440 is drawn at Balanced whatever they are (AsBefore).
# $CardMB: 0 where it is not known. $null: "60 fps" is not for this card.
function Get-NativeSixtyRow([string]$Name, [int64]$CardMB = 0) {
    if (-not (Test-NativeSixtyCard $Name)) { return $null }
    $radeon = Get-NativeSixtyRadeon $Name
    if ($radeon) {
        # (Reckoned from the records of three cards; the rays go on all of them: they have stopped RX 9000 cards.)
        $pixels = if ($radeon -eq '9070' -and $Name -match '\bXT\b') { 1.7e6 } elseif ($radeon -eq '9070' -or ($radeon -eq '7900' -and $Name -notmatch '\bGRE\b')) { 1.3e6 } else { 0.8e6 }
        return @{ Pixels = $pixels; Beside = 0.0; NoRays = $true; AsBefore = $false }
    }
    $laptop = $Name -match 'Laptop|Mobile|Max-Q'
    $number = if ($laptop -or $Name -notmatch '\bRTX\s*(?:\((?:TM|R)\)\s*)?(\d{4})\b') { 0 } else { [int]$Matches[1] }
    if ($Name -match '\bAda\b|Blackwell' -or ($Name -match 'RTX\s*(?:\((?:TM|R)\)\s*)?[45]0\d\d' -and $Name -notmatch 'Quadro')) {
        # (Without rays by itself with 8 GB; who chose them there keeps them: as_promised in sixty.rs.)
        if ($CardMB -gt 0 -and $CardMB -le 8704) { return @{ Pixels = 0.8e6; Beside = 0.0; NoRays = $false; AsBefore = $false } }
        if ($number -in 4080..4099 -or $number -in 5080..5099) { return @{ Pixels = 2.8e6; Beside = 2.1e6; NoRays = $false; AsBefore = $true } }
        if ($number -in 4070..4079 -or $number -in 5070..5079) { return @{ Pixels = 1.4e6; Beside = 0.95e6; NoRays = $false; AsBefore = $true } }
        return @{ Pixels = 0.8e6; Beside = 0.0; NoRays = $false; AsBefore = $true }
    }
    if (-not $laptop -and $Name -match 'RTX\s*(?:\((?:TM|R)\)\s*)?30[89]0') { return @{ Pixels = 1.35e6; Beside = 0.0; NoRays = $false; AsBefore = $false } }
    return @{ Pixels = 0.8e6; Beside = 0.0; NoRays = $true; AsBefore = $false }
}
# The most of the width "60 fps" has drawn there, in percent: 67, 58 or 50. $Makes: frames are generated. $Beside: Ray Reconstruction and rays are both on.
function Get-NativeSixtyPercent([string]$Name, [int64]$CardMB, [int]$Width, [int]$Height, [bool]$Makes = $false, [bool]$Beside = $false) {
    $row = Get-NativeSixtyRow $Name $CardMB
    if (-not $row -or $Width -le 0 -or $Height -le 0 -or ($row.AsBefore -and $Width -eq 2560 -and $Height -eq 1440)) { return 58 }
    $pixels = [double]$Width * $Height * $(if ($Width -ge 2 * $Height) { 1.2 } else { 1.0 })
    $room = if ($Beside -and -not $row.NoRays -and $pixels * 0.25 -le $row.Beside) { $row.Beside } else { $row.Pixels }
    if (-not $Makes -and $pixels * 4 / 9 -le $room * 0.9) { return 67 }
    if ($pixels * 0.58 * 0.58 -le $room) { return 58 }
    return 50
}
# Whether frames are generated at the next start (as Native asks it before it starts), and whether Ray Reconstruction makes the pictures then.
# $Radeon: neither the mode nor a choice made for Classic turns them on there, only Native's own menu (waits_for_a_choice_here in settings\mod.rs).
function Test-NativeMakesFrames([string]$Mode, [int64]$CardMB, $Menu, $Place, [bool]$Radeon = $false) {
    if (Test-NativeFgOff $Menu $Place) { return $false }
    if ($Radeon) { $Mode = '2'; $Menu = @{}; $Place = @{ Title = $Place.Title; ClassicIni = '' } }
    if (Get-NativeKept 'frame_generation' @('XIAOHU_FRAME_GENERATION', 'VICTORY_MENU_FRAMEGEN', 'VICTORY_FRAME_GENERATION') $Menu $Place) { return $true }
    return $Mode -notin '2', '16' -and -not (Test-NativeFgCut $Mode $CardMB)
}
# Whether ray tracing is on at the next start as far as the player's choices go. $Radeon: as for Test-NativeMakesFrames.
function Test-NativeHasRays([string]$Name, [string]$Mode, [int64]$CardMB, $Menu, $Place, [bool]$Radeon = $false) {
    if ($Radeon) { $Menu = @{}; $Place = @{ Title = $Place.Title; ClassicIni = '' } }
    $rays = Get-NativeKept 'ray_tracing' @('XIAOHU_HW_RT', 'VICTORY_HW_RT') $Menu $Place
    if ($rays) { return $rays -notin '0', 'off', 'false', 'no' }
    # (Nobody chose: an RTX 50 with enough memory has them on.)
    return $Mode -ne '16' -and $CardMB -ge $NativeCardRaysMB -and $Name -match 'RTX\s*50\d\d'
}
# Whether the player has Ray Reconstruction on, with rays or without them.
function Test-NativeHasRr($Menu, $Place) {
    $own = Get-NativeKept 'ray_reconstruction' @('XIAOHU_DLSS_RR_SHADOWS', 'VICTORY_DLSS_RR_SHADOWS') $Menu $Place
    if (-not $own) { $own = Get-NativeKept 'dlss_rr_shadows' @() $Menu $Place }
    return $own -in '1', 'on', 'true', 'yes'
}
function Test-NativeRebuildsRays([string]$Name, [string]$Mode, [int64]$CardMB, $Menu, $Place) {
    return ((Test-NativeHasRr $Menu $Place) -and (Test-NativeHasRays $Name $Mode $CardMB $Menu $Place))
}
$NativeSixtyLabel = '60 fps (Native)'
$NativeSixtyAbout = 'Only in the Native engine, for GeForce RTX cards, and as a beta for Radeon RX 6000, 7000 and 9000. Aims at 60 drawn frames a second in the city by day, as far as your card can. That is an aim and no promise; heavy places stay below. The game draws a smaller picture, so it gets a little softer, and far things are simpler. On cards with 8 GB, most RTX 20 and 30 and every Radeon it also turns ray tracing off. What it sets on this PC stands on the Play page and in F1; whatever you change there yourself stays as you set it. Frame generation stays as you have it. Off puts everything back. From the next start.'
function Add-NativeOnlyRows($Schema) {
    $Schema = Add-NativeMonitorRow $Schema
    $all = @($Schema.settings)
    if ($all | Where-Object { $_.id -eq 'fps60' }) { return $Schema }
    $at = -1
    for ($i = 0; $i -lt $all.Count; $i++) { if ($all[$i].id -in 'console', 'upscaler_mode') { $at = $i; break } }
    if ($at -lt 0) { return $Schema }
    $by = $all[$at]
    $value = {
        param([string]$Id, [string]$Is, [string]$Name, [string[]]$Also)
        [pscustomobject]@{ id = $Id; value = $Is; label_key = "menu.choice.$Id"; label_detail_key = $null; label_detail_fallback = $null; label_fallback = $Name; aliases = $Also
            writes = @([pscustomobject]@{ key = 'XIAOHU_FPS60'; value = $Is }) }
    }
    $row = [pscustomobject]@{
        id = 'fps60'; page = $by.page; section = $by.section; section_label_key = $by.section_label_key; section_label_fallback = $by.section_label_fallback
        label_key = 'setting.fps60.label'; label_fallback = $NativeSixtyLabel; about_key = 'setting.fps60.about'; about_fallback = $NativeSixtyAbout
        key = 'XIAOHU_FPS60'; read_keys = @('XIAOHU_FPS60', 'VICTORY_FPS60'); kind = 'toggle'; default = 'off'; restart_needed = $true
        values = @((& $value 'off' '0' 'Off' @('0', 'off', 'false', 'no')), (& $value 'on' '1' 'On' @('1', 'on', 'true', 'yes')))
    }
    $before = if ($at) { @($all[0..($at - 1)]) } else { @() }
    $Schema.settings = @($before) + $row + (Get-NativeExtraRow $by) + @($all[$at..($all.Count - 1)])
    if ($Schema.PSObject.Properties['managed_keys']) { $Schema.managed_keys = @($Schema.managed_keys) + 'XIAOHU_FPS60' + 'XIAOHU_EXTRA_FPS' }
    return $Schema
}
# Behind "60 fps": "Extra fps" (row extra_fps of the F1 menu), two steps. What they are made of stands in one table, panels\f1\base\extra_fps.rs. $By: the row
# it stands beside.
$NativeExtraLabel = 'Extra fps (Native)'
$NativeExtraAbout = 'Only in the Native engine. More drawn frames for a picture that is a little plainer. "Faster": a little softer where things move. "Fastest": softer as a whole, and what is small or far away appears later. What you set yourself in another row always counts first, then "60 fps", then this; both can be on. Off puts everything back. From the next start. Default: Faster.'
function Get-NativeExtraRow($By) {
    $value = {
        param([string]$Id, [string]$Is, [string]$Key, [string]$Name, [string[]]$Also)
        [pscustomobject]@{ id = $Id; value = $Is; label_key = "menu.choice.$Key"; label_detail_key = $null; label_detail_fallback = $null; label_fallback = $Name; aliases = $Also
            writes = @([pscustomobject]@{ key = 'XIAOHU_EXTRA_FPS'; value = $Is }) }
    }
    return [pscustomobject]@{
        id = 'extra_fps'; page = $By.page; section = $By.section; section_label_key = $By.section_label_key; section_label_fallback = $By.section_label_fallback
        label_key = 'setting.extra_fps.label'; label_fallback = $NativeExtraLabel; about_key = 'setting.extra_fps.about'; about_fallback = $NativeExtraAbout
        key = 'XIAOHU_EXTRA_FPS'; read_keys = @('XIAOHU_EXTRA_FPS'); kind = 'choice'; default = 'faster'; restart_needed = $true
        values = @((& $value 'off' '0' 'off' 'Off' @('0', 'off', 'false', 'no')), (& $value 'faster' '1' 'extra_faster' 'Faster' @('1', 'faster', 'on', 'true', 'yes')), (& $value 'fastest' '2' 'extra_fastest' 'Fastest' @('2', 'fastest')))
    }
}
# The other one: which monitor the game opens on (row monitor of the F1 menu, which goes before it). Beside the photos of the phone; without that row, nothing.
$NativeMonitorLabel = 'Monitor (Native)'
$NativeMonitorAbout = 'Only in the Native engine. Which monitor the game opens on (Display 1 to 4, as Windows numbers them). Automatic opens it on your main monitor. From the next start.'
function Add-NativeMonitorRow($Schema) {
    $all = @($Schema.settings)
    if ($all | Where-Object { $_.id -eq 'display_monitor' }) { return $Schema }
    $at = -1
    for ($i = 0; $i -lt $all.Count; $i++) { if ($all[$i].id -eq 'phone_photos') { $at = $i; break } }
    if ($at -lt 0) { return $Schema }
    $by = $all[$at]
    $value = {
        param([string]$Id, [string]$Is, [string]$Key, [string]$Name, [string[]]$Also)
        [pscustomobject]@{ id = $Id; value = $Is; label_key = "menu.choice.$Key"; label_detail_key = $null; label_detail_fallback = $null; label_fallback = $Name; aliases = $Also
            writes = @([pscustomobject]@{ key = 'XIAOHU_NATIVE_DISPLAY'; value = $Is }) }
    }
    $row = [pscustomobject]@{
        id = 'display_monitor'; page = $by.page; section = $by.section; section_label_key = $by.section_label_key; section_label_fallback = $by.section_label_fallback
        label_key = 'setting.display_monitor.label'; label_fallback = $NativeMonitorLabel; about_key = 'setting.display_monitor.about'; about_fallback = $NativeMonitorAbout
        key = 'XIAOHU_NATIVE_DISPLAY'; read_keys = @('XIAOHU_NATIVE_DISPLAY', 'XIAOHU_DISPLAY'); kind = 'choice'; default = 'auto'; restart_needed = $true
        values = @((& $value 'auto' '' 'auto' 'Automatic' @('', '0', 'auto', 'default', 'primary', 'main'))) + @(foreach ($n in 1..4) { & $value "$n" "$n" "display_$n" "Display $n" @("$n") })
    }
    $before = if ($at) { @($all[0..($at - 1)]) } else { @() }
    $Schema.settings = @($before) + $row + @($all[$at..($all.Count - 1)])
    if ($Schema.PSObject.Properties['managed_keys']) { $Schema.managed_keys = @($Schema.managed_keys) + 'XIAOHU_NATIVE_DISPLAY' }
    return $Schema
}
# "60 fps" clicked in the launcher is the later choice of the two, so what F1 kept of it in Native's menu_style.ini goes: that
# comes first there, and "Off" here would leave it on. No other line changes. 'gone', 'none' (F1 kept nothing), or 'plays': Native
# runs, has the file in its hands, and nothing is changed.
# $On: it was turned on. Then Native's note of a Radeon lost with it on goes too: who clicks here has read of it, and is to have what is clicked.
# Turned off, the note stays: by it the next start alone goes without ray tracing (before_settings in panels\f1\base\begin.rs).
function Clear-NativeSixtyKept($Place, [bool]$On = $false) {
    if (-not $Place -or $Place.Trouble -or -not $Place.Title) { return 'none' }
    $lost = $On -and (Test-NativeSixtyLost $Place)
    # (And the rows the player had changed himself beside it: a click on "60 fps" gives them back to it, as in F1.)
    $kept = (Read-NativeKeptRows $Place).Menu
    if (-not $lost -and -not $kept.ContainsKey('fps60') -and -not $kept.ContainsKey($NativeSixtyMineKey)) { return 'none' }
    if (Test-NativePlaying $Place) { return 'plays' }
    if ($lost) { [IO.File]::Delete((ConvertTo-LongPath (Join-Path $Place.Title $NativeSixtyLostFile))) }
    $gone = Remove-NativeMenuKeys (Join-Path $Place.Title 'menu_style.ini') @('fps60', $NativeSixtyMineKey) $Place
    return $(if ($gone -or $lost) { 'gone' } else { 'none' })
}
# Whether the last run of Native lost a Radeon with "60 fps" on (was_lost_with_sixty in settings\mod.rs): the next start is without it, and writes that down.
$NativeSixtyLostFile = 'lost-sixty.txt'
function Test-NativeSixtyLost($Place) {
    return [bool]($Place -and -not $Place.Trouble -and $Place.Title -and [IO.File]::Exists((ConvertTo-LongPath (Join-Path $Place.Title $NativeSixtyLostFile))))
}
# The line of the card "60 fps": what it does on this PC, which rows are left to the player, and whether 60 can be expected. $Plan: Get-NativeSixtyPlan's.
# $Labels: word -> the row's name, for those in $Mine. $NoHope: something else holds the frames, and that is said elsewhere. '' where there is nothing to say.
function Get-NativeSixtySaid($Plan, [string[]]$Mine = @(), [hashtable]$Labels = @{}, [bool]$NoHope = $false, [string]$Language = '') {
    if (-not $Plan) { return '' }
    $does = @(foreach ($set in $Plan.Sets) { if ($set -eq 'size') { Get-NativeText 'sixty_size' @($Plan.Percent) $Language } else { Get-NativeText "sixty_$set" @() $Language } })
    $out = @()
    if ($does.Count) { $out += Get-NativeText 'sixty_plan' @($does -join ', ') $Language }
    if (-not $NoHope) { $out += Get-NativeText "sixty_$($Plan.Hope)" @() $Language }
    $names = @(foreach ($word in $Mine) { if ($Labels[$word]) { $Labels[$word] } elseif ($word -in 'far', 'lead') { Get-NativeText "sixty_$word" @() $Language } })
    if ($names.Count) { $out += Get-NativeText 'sixty_yours' @($names -join ', ') $Language }
    return ($out -join ' ')
}
# The one line under a row of the settings page while "60 fps" is on: that it sets the row here, or that the row is the player's own. '' for any other row.
# $Model: the DLSS model the player chose ('' none): E and the word faster stay, and a Radeon has none.
function Get-NativeSixtyRowSaid([string]$Row, $Plan, [string[]]$Mine = @(), [string]$Model = '', [string]$Language = '') {
    $word = $NativeSixtyRows[$Row]
    if (-not $word -or -not $Plan) { return '' }
    $says = switch ($word) { 'rays' { 'rays' -in $Plan.Sets } 'reconstruction' { 'rr' -in $Plan.Sets } 'scale' { 'size' -in $Plan.Sets } 'model' { -not $Plan.Radeon -and $Model -notin 'e', 'faster' } }
    switch (Get-NativeSixtyWho $word $false ($word -in $Mine) $Plan.Radeon ([bool]$says)) {
        'player' { return (Get-NativeText 'sixty_mine' @() $Language) }
        'sixty' {
            if (-not (Test-NativeSixtyMay $word $Plan.Radeon)) { return (Get-NativeText 'sixty_held_rays' @() $Language) }
            return $(if ($word -eq 'scale') { Get-NativeText 'sixty_size_held' @($Plan.Percent) $Language } else { Get-NativeText 'sixty_held' @() $Language })
        }
    }
    return ''
}
# ---- "60 fps" and the player's own rows --------------------------------------------------------------------------
# Who says what a row is while "60 fps" is on (the rule and its reasons: panels\f1\base\sixty_own.rs). A row the player changes himself while it is on is
# his from then on, here as in F1, and he is not asked. The order: a variable from outside, the player's own change, "60 fps", the player's files. Only
# ray tracing on a Radeon stays with "60 fps": it has stopped those cards. The line fps60_mine of Native's menu_style.ini names such rows by the words
# below, between commas; a click on "60 fps" itself takes the line out (Clear-NativeSixtyKept). "60 fps" writes no other line, so off is as before.
$NativeSixtyMineKey = 'fps60_mine'
# The words in the table's order (ROWS in sixty_own.rs), and each one's row in F1. far and lead have a row in F1 alone.
$NativeSixtyWords = 'rays', 'reconstruction', 'scale', 'model', 'far', 'lead'
$NativeSixtyF1Rows = @{ ray_tracing = 'rays'; ray_reconstruction = 'reconstruction'; upscaler_mode = 'scale'; dlss_preset = 'model'; optimised = 'far'; reflex_own_lead = 'lead' }
# The rows of this window's settings page, by Classic's names, and the word of each.
$NativeSixtyRows = @{ ray_tracing = 'rays'; dlss_rr_shadows = 'reconstruction'; reflection_rays = 'reconstruction'; upscaler_mode = 'scale'; dlss_preset = 'model' }
# The words a line names, in the table's order. A word nobody knows is left out; a row's name in F1 counts as its word.
function ConvertTo-NativeSixtyWords([string]$Line) {
    $said = @("$Line".ToLowerInvariant() -split '[,; ]+' | Where-Object { $_ } | ForEach-Object { if ($NativeSixtyF1Rows.ContainsKey($_)) { $NativeSixtyF1Rows[$_] } else { $_ } })
    return @($NativeSixtyWords | Where-Object { $_ -in $said })
}
# Whether the player's own change can take the row from "60 fps".
function Test-NativeSixtyMay([string]$Word, [bool]$Radeon) { return -not ($Radeon -and $Word -eq 'rays') }
# Who says what a row is at a start with "60 fps" on: 'outside' (a variable), 'player', 'sixty', or 'chosen' (the table says nothing of it on this PC).
# $Changed: the player changed it while "60 fps" was on. $Says: the table says something of it here.
function Get-NativeSixtyWho([string]$Word, [bool]$Outside, [bool]$Changed, [bool]$Radeon, [bool]$Says) {
    if ($Outside) { return 'outside' }
    if ($Changed -and (Test-NativeSixtyMay $Word $Radeon)) { return 'player' }
    if ($Says) { return 'sixty' }
    return 'chosen'
}
# The rows that are the player's own beside "60 fps", as words. Reads, and writes nothing.
function Get-NativeSixtyMine($Place, [bool]$Radeon = $false) {
    if (-not $Place -or $Place.Trouble -or -not $Place.Title) { return @() }
    return @(ConvertTo-NativeSixtyWords "$((Read-NativeKeptRows $Place).Menu[$NativeSixtyMineKey])" | Where-Object { Test-NativeSixtyMay $_ $Radeon })
}
# Rows of the settings page ($Rows: their ids) the player has just changed while "60 fps" is on: they are his from here on. 'kept' (the line names them
# now), 'none' (no such row among them, or the line had them), or 'plays': Native runs, has the file in its hands, and nothing is changed.
function Add-NativeSixtyMine($Place, [string[]]$Rows, [bool]$Radeon = $false) {
    if (-not $Place -or $Place.Trouble -or -not $Place.Title) { return 'none' }
    $new = @($Rows | ForEach-Object { $NativeSixtyRows["$_"] } | Where-Object { $_ -and (Test-NativeSixtyMay $_ $Radeon) } | Select-Object -Unique)
    if (-not $new.Count) { return 'none' }
    $had = @(ConvertTo-NativeSixtyWords "$((Read-NativeKeptRows $Place).Menu[$NativeSixtyMineKey])")
    $all = @($NativeSixtyWords | Where-Object { $_ -in $had -or $_ -in $new })
    if ($all.Count -eq $had.Count) { return 'none' }
    if (Test-NativePlaying $Place) { return 'plays' }
    $path = Join-Path $Place.Title 'menu_style.ini'
    if ([IO.File]::Exists((ConvertTo-LongPath $path))) { $null = Set-NativeMenuKeyValues $path @{ $NativeSixtyMineKey = ($all -join ',') } $Place }
    else {
        # (Native has not kept a row of its menu yet: the file is this line.)
        Assert-NativeWrite $path $Place
        [void][IO.Directory]::CreateDirectory((ConvertTo-LongPath $Place.Title))
        Write-NativeAtomicBytes $path ((New-Object Text.UTF8Encoding($false)).GetBytes("$NativeSixtyMineKey = $($all -join ',')`n")) $Place
    }
    return 'kept'
}
# What "60 fps" does on this PC at the next start, and whether 60 can be expected: plan in sixty.rs, as far as this window speaks of it. $null: it is not for
# this card. $Rays, $Rr: the player has ray tracing and Ray Reconstruction on. $Makes: frames are generated. $Scale: the part of the width the player
# chose (0: none). $Mine: the words of the rows that are his own (Get-NativeSixtyMine). $RaysHeld: a variable from outside holds the rays on.
# Sets: what it changes, of 'size', 'far', 'rays', 'rr' (the DLSS model and our own lead are said in F1 alone). Percent: how much of the width is drawn
# then. Hope: 'yes', 'near' or 'no'.
function Get-NativeSixtyPlan([string]$Name, [int64]$CardMB, [int]$Width, [int]$Height, [bool]$Rays = $false, [bool]$Rr = $false, [bool]$Makes = $false, [double]$Scale = 0, [string[]]$Mine = @(), [bool]$RaysHeld = $false) {
    $row = Get-NativeSixtyRow $Name $CardMB
    if (-not $row) { return $null }
    if ($Width -le 0 -or $Height -le 0) { $Width = 2560; $Height = 1440 }
    $radeon = Get-NativeSixtyRadeon $Name
    $laptop = $Name -match 'Laptop|Mobile|Max-Q'
    $number = if ($laptop -or $Name -notmatch '\bRTX\s*(?:\((?:TM|R)\)\s*)?(\d{4})\b') { 0 } else { [int]$Matches[1] }
    $ti = $Name -match ' Ti\b'
    $newer = -not $radeon -and ($Name -match '\bAda\b|Blackwell' -or ($Name -match 'RTX\s*(?:\((?:TM|R)\)\s*)?[45]0\d\d' -and $Name -notmatch 'Quadro'))
    # Whether 60 are to be had without rays and with them, 0 to 2: yes, just so, no (row_of in sixty.rs).
    $hopes = if ($radeon) {
        if ($radeon -in '9070', '7900', '6900', '6950', '7800' -or ($radeon -eq '6800' -and $Name -match '\bXT\b')) { 1, 2 } else { 2, 2 }
    } elseif ($newer) {
        $some = if ($number -in 4070..4099 -or $number -in 5070..5099 -or ($number -eq 5060 -and $ti)) { 1, 2 } else { 2, 2 }
        if ($CardMB -gt 0 -and $CardMB -le 8704) { $some } elseif ($number -in 4070..4099 -or $number -in 5070..5099) { 0, 0 } else { $some }
    } elseif (-not $laptop -and $Name -match 'RTX\s*(?:\((?:TM|R)\)\s*)?30[89]0') { 1, 1 } elseif ($number -eq 3070 -or ($number -eq 2080 -and $ti)) { 1, 2 } else { 2, 2 }
    # (An RTX 40 or 50 keeps the rays and the Ray Reconstruction that were chosen: as_promised. Its row here says so of the rays already.)
    $freeRays = -not $RaysHeld -and -not ('rays' -in $Mine -and (Test-NativeSixtyMay 'rays' ([bool]$radeon)))
    $freeRr = 'reconstruction' -notin $Mine -and -not $newer
    $hasRays = $Rays -and -not ($row.NoRays -and $freeRays)
    $pixels = [double]$Width * $Height * $(if ($Width -ge 2 * $Height) { 1.2 } else { 1.0 })
    $before = $row.AsBefore -and $Width -eq 2560 -and $Height -eq 1440
    $hasTime = $hasRays -and $pixels * 0.25 -le $row.Beside
    $goesOn = $Rr -and (-not $freeRr -or $before -or $hasTime -or -not $Rays)
    $beside = $goesOn -and $hasRays
    $room = if ($beside -and $hasTime) { $row.Beside } else { $row.Pixels }
    $most = if ($Makes -or $before) { 0.58 } else { 1.0 }
    $step = 0.5
    foreach ($part in (2.0 / 3.0), 0.58, 0.5) {
        if ($part -le $most -and ($before -or $pixels * $part * $part -le $(if ($part -gt 0.58) { $room * 0.9 } else { $room }))) { $step = $part; break }
    }
    $kept = $Scale -gt 0 -and ('scale' -in $Mine -or $Scale -le $step)
    $drawn = if ($kept) { $Scale } else { $step }
    $full = $pixels * $drawn * $drawn / $room
    $bySize = if ($beside -and -not $hasTime) { 2 } elseif ($Makes) { if ($full -le 0.5) { 1 } else { 2 } } elseif ($full -le 0.9) { 0 } elseif ($full -le 1.1) { 1 } else { 2 }
    $sets = @()
    if (-not $kept) { $sets += 'size' }
    if ('far' -notin $Mine) { $sets += 'far' }
    if ($Rays -and -not $hasRays) { $sets += 'rays' }
    if ($Rr -and -not $goesOn -and $freeRr) { $sets += 'rr' }
    return @{ Sets = $sets; Percent = [int][Math]::Round($drawn * 100); Hope = @('yes', 'near', 'no')[[Math]::Max($hopes[$(if ($hasRays) { 1 } else { 0 })], $bySize)]; Radeon = [bool]$radeon }
}
# The same for every other row chosen in the launcher while Native is the engine: what F1 kept of it in Native's own files comes first there, and
# the change was saved and did nothing. So the row's line in settings.ini says "default" again, and the one in menu_style.ini is taken out; where a
# row stands says the table. $Chosen: row -> @{ Value }, in Classic's words. F1's choice stays where Native has no word for the new one, and on a
# Radeon for ray tracing and frame generation, which Native takes from its own menu alone there. 'gone', 'none' (F1 kept nothing of them) or 'plays'.
function Clear-NativeKeptRows($Place, [string]$Repo, $Chosen, [bool]$Radeon = $false) {
    if (-not $Place -or $Place.Trouble -or -not $Place.Title) { return 'none' }
    $kept = Read-NativeKeptRows $Place
    if (-not $kept.Ini.Count -and -not $kept.Menu.Count) { return 'none' }
    $table = Read-NativeTable $Repo
    $ini = @(); $menu = @()
    foreach ($row in @($Chosen.Keys)) {
        $r = $table[[string]$row]; $to = "$($Chosen[$row].Value)"
        if (-not $r -or -not (Test-NativeWord $r.Values $to) -or ($Radeon -and $row -in 'ray_tracing', 'frame_generation')) { continue }
        foreach ($at in ("$($r.Places)" -split ' \+ ')) {
            $kind, $name = $at.Trim() -split '\s+', 2
            if ($kind -eq 'set' -and $kept.Ini.ContainsKey($name)) { $ini += $name } elseif ($kind -eq 'menu' -and $kept.Menu.ContainsKey($name)) { $menu += $name }
        }
        # (A size chosen after "off" turns the upscaler on again, as in both menus.)
        if ($row -eq 'upscaler_mode' -and $to -notin '', 'default' -and "$($kept.Ini['upscaler'])" -in 'off', '0') { $ini += 'upscaler' }
    }
    if (-not $ini.Count -and -not $menu.Count) { return 'none' }
    if (Test-NativePlaying $Place) { return 'plays' }
    $gone = $false
    if ($ini.Count -and (Set-NativeIniKeysDefault $kept.IniPath $ini $Place)) { $gone = $true }
    if ($menu.Count -and (Remove-NativeMenuKeys $kept.MenuPath $menu $Place)) { $gone = $true }
    return $(if ($gone) { 'gone' } else { 'none' })
}

# Whether Native has a word for a choice of ours. $Values: that field of the table, "words=its word; ..." with - for none.
function Test-NativeWord([string]$Values, [string]$Choice) {
    $c = $Choice.Trim()
    if (-not $Values -or $c -in '', 'default') { return $true }
    $n = 0.0
    $number = [double]::TryParse($c, [Globalization.NumberStyles]::Float, [Globalization.CultureInfo]::InvariantCulture, [ref]$n)
    # (With several places the words are the same for each: the first one's are looked at.)
    foreach ($group in (($Values -split ' \+ ')[0] -split ';')) {
        $words, $to = $group -split '=', 2
        foreach ($w in ($words -split ',' | ForEach-Object { $_.Trim() })) {
            $is = if ($w.StartsWith('@') -or $w -eq '*') { $true }
                elseif ($w -match '^(-?[\d.]+)\.\.(-?[\d.]+)$') { $number -and $n -ge [double]::Parse($Matches[1], [Globalization.CultureInfo]::InvariantCulture) -and $n -le [double]::Parse($Matches[2], [Globalization.CultureInfo]::InvariantCulture) }
                elseif ($w.EndsWith('*')) { $c.StartsWith($w.TrimEnd('*'), [StringComparison]::OrdinalIgnoreCase) }
                else { $c -ieq $w }
            if ($is) { return "$to".Trim() -ne '-' }
        }
    }
    return $false
}

# What F1 kept in Native's own files, in Classic's words: row -> word, for the settings page, which then shows what the next start takes. Only of a
# row with one place in settings.ini or menu_style.ini, and only a word the table knows.
function Get-NativeKeptWords($Place, [hashtable]$Table) {
    $o = @{}
    if (-not $Place -or $Place.Trouble -or -not $Place.Title) { return $o }
    $kept = Read-NativeKeptRows $Place
    if (-not $kept.Ini.Count -and -not $kept.Menu.Count) { return $o }
    foreach ($row in @($Table.Keys)) {
        if ($row -match '^(?:bind|pad|env|launcher)_') { continue }
        $kind, $name = "$($Table[$row].Places)".Trim() -split '\s+', 2
        $is = if (-not $name -or $name.Contains(' + ')) { '' } elseif ($kind -eq 'set') { "$($kept.Ini[$name])" } elseif ($kind -eq 'menu') { "$($kept.Menu[$name])" } else { '' }
        if (-not $is) { continue }
        # (From before 4.3.1, without Native's own mark beside it: its next start turns that off.)
        if ($row -eq 'reflex' -and $is -in 'on', 'boost' -and "$($kept.Ini['reflex_off_once'])" -ne 'done') { continue }
        $values = switch ("$($Table[$row].Values)") { '@switch' { 'off;on' } '@01' { 'off=0;on=1' } '@quality' { 'low;medium;high;ultra' } default { $_ } }
        foreach ($group in ($values -split ';')) {
            $words, $to = $group.Trim() -split '=', 2
            $first = @($words -split ',')[0].Trim(); $to = "$to".Trim()
            if ($to -eq '-') { continue }
            if ($is -ieq $(if ($to) { $to } else { $first })) { $o[$row] = $first; break }
            $n = 0.0
            if (-not $to -and $words -match '^(-?[\d.]+)\.\.(-?[\d.]+)$' -and [double]::TryParse($is, [Globalization.NumberStyles]::Float, [Globalization.CultureInfo]::InvariantCulture, [ref]$n)) { $o[$row] = $is; break }
        }
    }
    return $o
}

# What to say under a row of the settings page while Native is chosen: Dim, and why. $Choice: what is chosen there now.
function Get-NativeRowNote([hashtable]$Table, [string]$Row, [string]$Choice = '', [string]$Label = '', [string]$Language = '', [switch]$HideClassic) {
    $r = $Table[$Row]
    $none = @{ Dim = $false; Why = '' }
    if (-not $Table.Count -or ($r -and $r.How -eq 'launcher')) { return $none }
    if ($r -and $r.How -eq 'always') { return @{ Dim = $true; Why = (Get-NativeText 'row_always' @() $Language) } }
    if (-not $r -or $r.How -in 'classic', 'needless') { return @{ Dim = $true; Why = (Get-NativeText $(if ($HideClassic) { 'row_not_used' } else { 'row_unknown' }) @() $Language) } }
    if (Test-NativeWord $r.Values $Choice) { return $none }
    return @{ Dim = $false; Why = (Get-NativeText 'row_value' @($(if ($Label) { $Label } else { $Choice })) $Language) }
}

# What only the Play page and this PC say, in Classic's names and words. It is the last thing that counts, after both of Classic's
# files and Native's own menu: what the player chose there stays. $CardMB, $RamMB: 0 where they are not known.
# $Card: the card to draw with where there are several. $Size: Get-NativeFirstSize's, in place of the mode's own. $Radeon: it is one, and
# no Radeon has been tried with rays or generated frames.
function Get-NativePlayLine([string]$Mode = '3', [string]$RenderScale = 'medium', [int64]$CardMB = 0, [int64]$RamMB = 0, [string]$Card = '', [string]$Model = '', [string]$Size = '', [bool]$Radeon = $false, [string]$StartScale = '', [string]$Sharpen = '', [switch]$AllowSizeOnMode1, [switch]$NoRays, [switch]$Rays, [switch]$NoFg) {
    $six = $CardMB -gt 0 -and $CardMB -lt 7000
    $small = $CardMB -gt 0 -and $CardMB -lt $NativeCardSmallMB
    $rows = [ordered]@{
        console          = $(if ($small -or $Mode -in '3', '5', '7', '16') { 'series-s' } else { 'series-x' })
        resolution       = $(if (-not $small -and $Mode -in '1', '2', '4', '6') { '2560x1440' } else { '1920x1080' })
        upscaler_mode    = $(if ($six) { 'performance' } elseif ($RenderScale -eq 'high') { '0.75' } elseif ($StartScale) { $StartScale } else { 'balanced' })
        frame_generation = $(if ($six -or $Mode -in '2', '16') { 'off' } else { '2x' })
    }
    if ($Size -and -not $small -and ($Mode -eq '9' -or ($AllowSizeOnMode1 -and $Mode -in '1', '2'))) { $rows['resolution'] = $Size }
    if ($Mode -in '5', '6') { $rows['frame_rate'] = 'uncapped' }
    if ($Rays) { $rows['ray_tracing'] = 'on' }   # (What follows still takes them away where a card is not to have them.)
    if ($Mode -eq '16' -or ($CardMB -gt 0 -and $CardMB -lt $NativeCardRaysMB)) { $rows['ray_tracing'] = 'off' }
    if ($NoRays) { $rows['ray_tracing'] = 'off' }
    if ($NoFg) { $rows['frame_generation'] = 'off' }
    if ($Radeon) { $rows['upscaler'] = 'fsr'; $rows['frame_generation'] = 'off'; $rows['ray_tracing'] = 'off' }
    if ($six) { $rows['launcher_card6_profile'] = '1' }
    if ($Mode -eq '16' -or ($RamMB -gt 0 -and $RamMB -lt 20480)) { $rows['launcher_ram16_profile'] = '1' }
    if ($Model) { $rows['dlss_preset'] = $Model }
    if ($Sharpen) { $rows['upscaler_sharpening'] = $Sharpen }
    if ($Card -and $Card -notmatch '[;=|]') { $rows['env_adapter'] = $Card }
    return (@($rows.Keys | ForEach-Object { "$_=$($rows[$_])" }) -join ';')
}
# The main screen in real pixels, whatever Windows' scaling is. Noughts where Windows does not say.
function Get-NativeScreen {
    try {
        [void](Get-ScreenHz)   # (It loads what asks Windows.)
        $dc = [XiaohuDisplay.Native]::GetDC([IntPtr]::Zero)
        if ($dc -ne [IntPtr]::Zero) {
            # DESKTOPHORZRES, DESKTOPVERTRES
            try { return @{ W = [XiaohuDisplay.Native]::GetDeviceCaps($dc, 118); H = [XiaohuDisplay.Native]::GetDeviceCaps($dc, 117) } }
            finally { [void][XiaohuDisplay.Native]::ReleaseDC([IntPtr]::Zero, $dc) }
        }
    } catch { }
    return @{ W = 0; H = 0 }
}
# The picture for a player who has chosen neither a mode nor a size, on a card and a screen that are good for more than the 1080 lines
# of mode 9; '' where those stay. Always of 16:9: Native itself makes it as wide or as high as the screen's shape (settings\shape.rs:
# 2560x1440 is 3440x1440 on a screen of 21:9 and 2560x1600 on one of 16:10; 1920x1080 is 2560x1080 and 1920x1200 there).
#
# By what players and we have measured in the city (28 Dec 2026), a frame of the game's own without the generated ones:
#   RTX 5080, 4K DLSS Quality (3.7 million pixels drawn)       29 ms, card memory full, part of it moved out and 20 fps then
#   RTX 5070, 1440p DLSS Quality (1.6 million)                 20 to 24 ms, 470 MB free at the worst, 448 MB moved out
#   RTX 4070, 1080p DLSS Balanced (0.7 million), a long drive  14 ms (18 with frame generation), 10.0 of 11.2 GB
# So 12 GB are full as it is, and 4K is too much for 16 GB. 1440p at the page's Balanced draws 1.2 million, 3440x1440 1.7: for the fast
# cards with 16 GB. The largest two get 4K at Balanced (2.8). Nobody has measured either yet, nor any Radeon: those stay as they are.
function Get-NativeFirstSize([string]$Name, [int64]$CardMB, [int]$W, [int]$H) {
    if ($W -lt 2560 -or $H -lt 1440 -or $CardMB -lt 14500 -or -not (Test-NvidiaCard $Name)) { return '' }
    if ($Name -notmatch '\bRTX\s*(?:3090|4070\s*Ti\s*SUPER|4080|4090|5070\s*Ti|5080|5090)\b') { return '' }
    $largest = $CardMB -ge 20480 -and $Name -match '\bRTX\s*(?:4090|5090)\b' -and $Name -notmatch 'Laptop'
    # (5120x1440 are as many pixels as 4K, nearly. 5120x2160 are a third more than that: 3440x1440 there.)
    if ($W -ge 3 * $H -and -not $largest) { return '' }
    if ($largest -and $W -ge 3840 -and $H -ge 2160 -and $W -lt 2 * $H) { return '3840x2160' }
    return '2560x1440'
}
# What the Play page says of it: @{ Key; With }, or $null. $Kept: a size the player has chosen elsewhere (Get-NativeKept).
function Get-NativeSizeNote([string]$Mode, [bool]$Chosen, [string]$Kept, [string]$Name, [int64]$CardMB, $Screen) {
    if ($Chosen -or $Kept -or $Mode -notin '3', '9' -or $CardMB -lt $NativeCardSmallMB -or $Screen.W -lt 2560 -or $Screen.H -lt 1440) { return $null }
    $size = if ($Mode -eq '9') { Get-NativeFirstSize $Name $CardMB $Screen.W $Screen.H } else { '' }
    if ($size) { return @{ Key = 'size_larger'; With = @("$(($size -split 'x')[1])p") } }
    return @{ Key = 'size_smaller'; With = @($Screen.W, $Screen.H) }
}

# ---- "Full resolution" ------------------------------------------------------------------------------------------

# One click on the Play page: every pixel of the screen is drawn, nothing is enlarged and no frame is made between two. It stands in launcher.ini
# alone ($NativeFullKey), and Native is told of it at its start, in the variables that go before all the player has chosen in either menu. So no
# file with choices is touched, and switched off everything is as it was. While it is on, F1 says of these rows that they are fixed from outside,
# as it does of those "60 fps" holds. (The one thing beside Get-NativePlayLine that is said so: that line comes last of all, and would do nothing
# for whoever has ever chosen a size.)
function Get-NativeFullKind([hashtable]$Ini) {
    $is = if ($Ini) { "$($Ini[$NativeFullKey])".Trim().ToLowerInvariant() } else { '' }
    return $(if ($is -in '1', 'dlaa') { $is } else { '' })
}
# The sizes Native's row "Resolution" has (xiaohu-native-game, settings.rs): another one is no picture to it.
$NativeSizes = '5120x2160', '5120x1440', '3840x2400', '3840x2160', '3840x1600', '3840x1200', '3840x1080', '3440x1440', '2880x1920', '2880x1800', '2560x1600', '2560x1440',
    '2560x1080', '2160x1440', '1920x1200', '1920x1080', '1680x1050', '1664x936', '1600x1200', '1600x900', '1440x1080', '1440x900', '1280x960', '1280x800', '1280x720'
# The picture for a screen of $W x $H: its own size, else the largest of its shape that fits, else the largest that fits. $null: the screen is not
# known. Part: how much of each side is drawn; more than 4096 pixels a side the engine cannot light (scale.rs). Whole: every pixel of the screen.
function Get-NativeFullSize([int]$W, [int]$H) {
    if ($W -lt 1280 -or $H -lt 720) { return $null }
    $best = $null; $most = [int64]0; $like = $false
    foreach ($size in $NativeSizes) {
        $x, $y = @($size -split 'x' | ForEach-Object { [int64]$_ })
        if ($x -gt $W -or $y -gt $H) { continue }
        $a = $x * $H; $b = $y * $W
        $alike = [Math]::Max($a, $b) * 100 -le [Math]::Min($a, $b) * 103
        if (($alike -and -not $like) -or ($alike -eq $like -and $x * $y -gt $most)) { $best = @{ Size = $size; X = $x; Y = $y }; $most = $x * $y; $like = $alike }
    }
    $part = [Math]::Min(1.0, [Math]::Floor(409600 / [Math]::Max($best.X, $best.Y)) / 100)
    return @{
        Size = $best.Size; Part = $part; DrawW = [int][Math]::Round($best.X * $part); DrawH = [int][Math]::Round($best.Y * $part)
        Whole = $part -eq 1.0 -and $best.X -eq $W -and $best.Y -eq $H
    }
}
# The picture Native makes of a mode's size on a screen of another shape than 16:9, where the player has chosen no size by name (settings\shape.rs,
# `filling`): as many lines and wider, or as wide and with more. $Small: a card that gets 2560x1080 at the most.
function Get-NativeFilledSize([string]$Size, [int]$W, [int]$H, [bool]$Small = $false) {
    if ($W -le 0 -or $H -le 0 -or $Size -notmatch '^(\d+)x(\d+)$') { return $Size }
    $sw = [int64]$Matches[1]; $sh = [int64]$Matches[2]
    $alike = { param([int64]$X, [int64]$Y) [Math]::Max($X * $H, $Y * $W) * 100 -le [Math]::Min($X * $H, $Y * $W) * 103 }
    if (& $alike $sw $sh) { return $Size }
    $wider = $W * $sh -gt $sw * $H
    $best = $Size; $most = [int64]0
    foreach ($of in $NativeSizes) {
        $x, $y = @($of -split 'x' | ForEach-Object { [int64]$_ })
        if ($x -gt $W -or $y -gt $H -or -not (& $alike $x $y)) { continue }
        if (($wider -and $y -gt $sh) -or (-not $wider -and $x -gt $sw) -or ($Small -and $x * $y -gt 2560 * 1080)) { continue }
        if ($x * $y -gt $most) { $best = $of; $most = $x * $y }
    }
    return $best
}
# The words of a mode's card with the size it has on this screen: "Series X 3440x1440 (no frame gen)" where 16:9 has 1440p. In any language.
function Get-NativeModeWords([string]$Text, [int]$W, [int]$H, [bool]$Small = $false) {
    foreach ($of in @('2560x1440', '1440p'), @('1920x1080', '1080p')) {
        # (A small card has 1080 lines in every mode, and the page says so below: nothing is promised here.)
        if ($Small -and $of[0] -eq '2560x1440') { continue }
        $fills = Get-NativeFilledSize $of[0] $W $H $Small
        if ($fills -cne $of[0]) { foreach ($word in $of) { $Text = $Text.Replace($word, $fills) } }
    }
    return $Text
}
# What Native is told for it. $Full: Get-NativeFullSize's; $null leaves the size as it is. (Without an upscaler the engine draws two thirds of each
# side by itself, so all of it is said by name; it smooths the edges itself then. DLAA is DLSS that enlarges nothing.)
function Get-NativeFullRows($Full, [string]$Kind) {
    $part = if ($Full) { ([double]$Full.Part).ToString('0.##', [Globalization.CultureInfo]::InvariantCulture) } else { '1' }
    $rows = @{
        XIAOHU_NATIVE_UPSCALER         = $(if ($Kind -eq 'dlaa') { 'dlss' } else { 'off' })
        XIAOHU_NATIVE_UPSCALER_SCALE   = $(if ($part -eq '1') { 'native' } else { $part })
        XIAOHU_NATIVE_PC_SCALE         = $part
        XIAOHU_NATIVE_FRAME_GENERATION = 'off'
        XIAOHU_NATIVE_SUPERSAMPLING    = '0'
    }
    if ($Full) { $rows['XIAOHU_NATIVE_RESOLUTION'] = $Full.Size }
    return $rows
}
# What the card says of it: the size, and what it may cost here. $CardMB: 0 where it is not known.
# Measured: an RTX 5080 took 29 ms for a frame of 3.7 million pixels with its 16 GB full (4K with DLSS Quality, see above); all of 4K is 8.3 million.
# 12 GB ran full at 3440x1440 with rays after half an hour (fits.rs). The other steps are reckoned from these two, nobody has measured them.
function Get-NativeFullSaid($Full, [int64]$CardMB = 0) {
    $say = @()
    if ($Full) {
        $say += if ($Full.Whole) { "On your screen it draws $($Full.DrawW) x $($Full.DrawH) pixels." }
            elseif ($Full.Part -lt 1) { "The game draws 4096 pixels across at the most, so here it draws $($Full.DrawW) x $($Full.DrawH) and enlarges that." }
            else { "The game has no picture of exactly your screen's size, so it draws $($Full.DrawW) x $($Full.DrawH) pixels." }
        $pixels = [int64]$Full.DrawW * $Full.DrawH
        if ($pixels -ge 7000000) { $say += 'At this size even a fast card may stay under 30 to 40 frames a second with ray tracing.' }
        elseif ($pixels -ge 4500000 -and $CardMB -gt 0 -and $CardMB -lt 14500) { $say += 'With ray tracing at this size, a 12 GB or smaller card can drop near 30 frames a second: leave Full resolution off for DLSS Quality or Balanced, or turn ray tracing off in F1.' }
        $needs = if ($pixels -ge 7000000) { 20480 } elseif ($pixels -ge 4500000) { 14500 } elseif ($pixels -ge 3500000) { 11200 } elseif ($pixels -ge 2000000) { 7500 } else { 0 }
        if ($CardMB -gt 0 -and $CardMB -lt $needs) { $say += "Your card has $([int][Math]::Round($CardMB / 1024.0)) GB of memory: it may be full with this, and then the game stutters." }
    }
    return ((@($say) + 'Counts from the next start.') -join ' ')
}
# The screen the game opens on, in real pixels: the one chosen in F1 (row monitor) or in Settings, else the main one. Windows' names of them are
# counted as Native counts them (system\screens.rs).
$NativeScreenSizes = @{}
function Get-NativeGameScreen($Menu, $Place) {
    $said = @("$((Read-NativeKeptRows $Place).Menu['monitor'])".Trim('#', ' ')) + @(foreach ($k in 'XIAOHU_NATIVE_DISPLAY', 'XIAOHU_DISPLAY') { "$(if ($Menu) { $Menu[$k] })".Trim() })
    $n = [int](@($said | Where-Object { $_ -match '^[1-9]\d?$' }) + 0)[0]
    if ($n) {
        if (-not $NativeScreenSizes.ContainsKey($n)) { $NativeScreenSizes[$n] = Get-NativeScreenNumber $n }
        if ($NativeScreenSizes[$n]) { return $NativeScreenSizes[$n] }
    }
    return (Get-NativeScreen)
}
function Get-NativeScreenNumber([int]$Number) {
    try {
        if (-not ('XiaohuDisplay.Modes' -as [type])) {
            Add-Type -Namespace XiaohuDisplay -Name Modes -MemberDefinition '[DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern bool EnumDisplaySettingsW(string device, int mode, byte[] to);' -ErrorAction Stop
        }
        $there = @(foreach ($i in 1..16) {
                # DEVMODEW: its own size at 68, the width at 172 and the height at 176. (-1: the mode it is in.)
                $mode = New-Object byte[] 220; $mode[68] = 220
                if ([XiaohuDisplay.Modes]::EnumDisplaySettingsW("\\.\DISPLAY$i", -1, $mode)) { $wide = [BitConverter]::ToInt32($mode, 172); if ($wide -gt 0) { @{ W = $wide; H = [BitConverter]::ToInt32($mode, 176) } } }
            })
        if ($Number -le $there.Count) { return $there[$Number - 1] }
    } catch { }
    return $null
}

# What a new player who has chosen nothing begins with, by the card and the screen. Native: the card holds it, so Mode, NativeSize ('' or
# '3840x2160'), NativeScale and NativeSharpen say what the card can draw. Classic is held by the processor nearly everywhere, and Series X costs
# it 6 to 9 ms a frame where more pixels cost it nothing: it keeps its mode, and draws more pixels (Get-StartClassicScale).
# CanUpgrade: whether Native can do better than mode 3 here.
# Card x memory x screen preset for Native (used by fresh starts, "Use recommended", and "Choose for me").
# Leaves every hand-chosen setting untouched; NoRays/NoFg only set by_mode defaults in XIAOHU_NATIVE_CLASSIC_PLAY.
function Get-NativeCardPreset([int64]$RamMB, [string]$GpuName, [int64]$CardMB, [int]$W = 0, [int]$H = 0, [bool]$Radeon = $false, [int]$Hz = 0) {
    $ramLimit = if ($ram16BelowMB -gt 0) { [int64]$ram16BelowMB } else { [int64]20480 }
    if ($RamMB -gt 0 -and $RamMB -lt $ramLimit) {
        return @{ Mode = '16'; NativeSize = ''; NativeScale = 'balanced'; NativeSharpen = '0.2'; Tier = 'ram16'; CanUpgrade = $false; NoRays = $true; NoFg = $true }
    }
    $name = "$GpuName".Trim()
    $laptop = $name -match '\b(?:Laptop|Mobile|Max-Q)\b'
    $isNvidia = Test-NvidiaCard $name
    $isRadeon = $Radeon -or (Test-AmdCard $name)
    # (Nothing changes for a laptop, a card we do not know by its name, and one with little memory.)
    $laptop = $laptop -or $name -match '\bRX\s*\d{4}(?:M|S)\b'
    $oldRtx = $isNvidia -and $name -match '\bRTX\s*[23]0\d0\b'
    $slowScreen = $Hz -gt 1 -and $Hz -lt 85
    $noFg = $isRadeon -or $oldRtx -or $slowScreen -or $laptop -or ($CardMB -gt 0 -and $CardMB -lt $NativeCardSmallMB)
    $known = ($isNvidia -and $name -match '\bRTX\s*[2-5]0\d0\b') -or ($isRadeon -and $name -match '\bRX\s*[679]\d{3}\b')
    if ($laptop -or -not $known -or $CardMB -lt $NativeCardSmallMB) {
        return @{ Mode = '3'; NativeSize = ''; NativeScale = $(if ($CardMB -gt 0 -and $CardMB -lt 7000) { 'performance' } else { 'balanced' }); NativeSharpen = '0.2'; Tier = 'small'; CanUpgrade = $false; NoRays = $true; NoFg = $true }
    }
    # (An RX 7000 or 9000 begins with Native as before; Classic's scale goes by the tier.)
    if (Test-NativeRadeonCareful $name) {
        return @{ Mode = '3'; NativeSize = ''; NativeScale = 'balanced'; NativeSharpen = '0.2'; Tier = $(if ($CardMB -ge 14500 -and $name -match '\bRX\s*(?:79\d0|9070)\b') { 'fast16' } else { 'careful' }); CanUpgrade = $false; NoRays = $true; NoFg = $true }
    }
    $has1440 = $W -ge 2560 -and $H -ge 1440
    $is32by9 = $H -gt 0 -and $W -ge 3 * $H
    $is21by9 = $H -gt 0 -and $W -ge 2 * $H -and -not $is32by9
    $is4k16by9 = $W -ge 3840 -and $H -ge 2160 -and $W -lt 2 * $H
    $flagship24 = $isNvidia -and -not $laptop -and $CardMB -ge 20480 -and $name -match '\bRTX\s*(?:4090|5090)\b'
    if ($flagship24) {
        if ($is4k16by9) {
            return @{ Mode = '1'; NativeSize = '3840x2160'; NativeScale = 'balanced'; NativeSharpen = '0.2'; Tier = 'flagship24'; CanUpgrade = $true; NoRays = $false; NoFg = $noFg }
        }
        if ($has1440) {
            return @{ Mode = '1'; NativeSize = ''; NativeScale = $(if ($is32by9) { 'balanced' } else { 'quality' }); NativeSharpen = '0.2'; Tier = 'flagship24'; CanUpgrade = $true; NoRays = $false; NoFg = $noFg }
        }
        return @{ Mode = '9'; NativeSize = ''; NativeScale = 'quality'; NativeSharpen = '0.2'; Tier = 'flagship24'; CanUpgrade = $true; NoRays = $false; NoFg = $noFg }
    }
    $fast16 = $CardMB -ge 14500 -and (
        ($isNvidia -and $name -match '\bRTX\s*(?:3090|4070\s*Ti\s*SUPER|4080|4090|5070\s*Ti|5080|5090)\b') -or
        ($isRadeon -and -not $laptop -and $name -match '\bRX\s*(?:79\d0|9070)\b')
    )
    if ($fast16) {
        $noRtFast16 = $isRadeon -or $oldRtx
        if ($has1440 -and -not $is32by9) {
            $sc = if ($laptop -or $is21by9) { 'balanced' } else { 'quality' }
            return @{ Mode = '1'; NativeSize = ''; NativeScale = $sc; NativeSharpen = '0.2'; Tier = 'fast16'; CanUpgrade = $true; NoRays = $noRtFast16; NoFg = $noFg }
        }
        return @{ Mode = '9'; NativeSize = ''; NativeScale = $(if ($laptop -or $is32by9) { 'balanced' } else { 'quality' }); NativeSharpen = '0.2'; Tier = 'fast16'; CanUpgrade = $true; NoRays = $noRtFast16; NoFg = $noFg }
    }
    if ($CardMB -ge 14500) {
        # Mid 16 GB (RTX 4060 Ti / 5060 Ti 16 GB, RX 6800/6950 XT): Series X 1080p (no 1440p supersampling on 1080p), rays off by default.
        return @{ Mode = '9'; NativeSize = ''; NativeScale = $(if ($laptop -or $is21by9 -or $is32by9 -or $isRadeon) { 'balanced' } else { 'quality' }); NativeSharpen = '0.2'; Tier = 'mid16'; CanUpgrade = $true; NoRays = $true; NoFg = $noFg }
    }
    $fast12 = $isNvidia -and -not $laptop -and $CardMB -ge 11200 -and $name -match '\bRTX\s*(?:3080\s*Ti|3080|4070|5070)\b'
    if ($fast12) {
        if ($has1440 -and -not $is21by9 -and -not $is32by9) {
            return @{ Mode = '1'; NativeSize = ''; NativeScale = 'balanced'; NativeSharpen = '0.2'; Tier = 'fast12'; CanUpgrade = $true; NoRays = $true; NoFg = $noFg }
        }
        $sc = if ($is21by9 -or $is32by9) { 'balanced' } else { 'quality' }
        return @{ Mode = '9'; NativeSize = ''; NativeScale = $sc; NativeSharpen = '0.2'; Tier = 'fast12'; CanUpgrade = $true; NoRays = $true; NoFg = $noFg }
    }
    # RTX 3080 10 GB keeps Series X 1080p Balanced (without rays or FG); other 10-12 GB cards (RTX 2060 12 GB, RTX 2080 Ti 11 GB, RTX 3060 12 GB, RX 6700/6750 XT) start carefully on Series S 1080p Balanced.
    if ($isNvidia -and -not $laptop -and $name -match '\bRTX\s*3080\b') {
        return @{ Mode = '9'; NativeSize = ''; NativeScale = 'balanced'; NativeSharpen = '0.2'; Tier = 'entry12'; CanUpgrade = $true; NoRays = $true; NoFg = $noFg }
    }
    return @{ Mode = '3'; NativeSize = ''; NativeScale = 'balanced'; NativeSharpen = '0.2'; Tier = 'entry12'; CanUpgrade = $false; NoRays = $true; NoFg = $true }
}

function Get-StartVisualPlan([int64]$RamMB, [string]$GpuName, [int64]$CardMB, [int]$W = 0, [int]$H = 0, [bool]$Radeon = $false, [int]$Hz = 0) {
    return (Get-NativeCardPreset $RamMB $GpuName $CardMB $W $H $Radeon $Hz)
}

# Who began (or took "Better picture") before the presets by card keeps what they had: Series X on the cards of 10 to 12 GB, generated frames
# as the mode has them, rays off under 16 GB alone, and nothing but the mode on the cards that had no larger values.
function ConvertTo-BeganPlan($Plan, [int64]$CardMB, [hashtable]$LauncherIni) {
    if (-not $Plan -or -not $LauncherIni -or -not "$($LauncherIni[$NativeStartVisKey])" -or "$($LauncherIni[$NativeStartPlanKey])") { return $Plan }
    $p = $Plan.Clone(); $p.Began = $true; $p.NoFg = $false
    if ($p.Tier -eq 'entry12') { $p.Mode = '9'; $p.CanUpgrade = $true }
    $p.NoRays = [bool]($p.CanUpgrade -and (Test-StartNoRays $CardMB))
    if (-not $p.CanUpgrade) { $p.NativeScale = ''; $p.NativeSharpen = '' }
    return $p
}

# Classic's render scale for such a player: High from 12 GB on, on cards faster than an RTX 3060 or RX 6700 XT.
function Get-StartClassicScale($Plan) { return $(if ($Plan -and $Plan.Tier -in 'fast12', 'fast16', 'flagship24') { 'high' } else { 'medium' }) }
# No rays by themselves under 16 GB or on mid 16 GB / older RTX / laptop / Radeon presets: size and real fps come first there.
function Test-StartNoRays([int64]$CardMB, $Plan = $null) {
    if ($Plan -and $Plan.ContainsKey('NoRays')) { return [bool]$Plan.NoRays }
    return ($CardMB -gt 0 -and $CardMB -lt 14500)
}

$FreshVisualMetaSettings = @(
    'XIAOHU_ENGINE', 'XIAOHU_LANGUAGE', 'VICTORY_LANGUAGE', 'XIAOHU_PLAYTHROUGHS', 'VICTORY_PLAYTHROUGHS',
    'XIAOHU_LAUNCHER_PAD', 'VICTORY_LAUNCHER_PAD', 'XIAOHU_TROPHIES', 'VICTORY_TROPHIES', 'XIAOHU_NATIVE_NO_MODS',
    'XIAOHU_GAME_DIR', 'VICTORY_GAME_DIR', 'GAME_DIR'
)
$FreshVisualOldIniKeys = @(
    'wish', 'how_day', 'how_log', 'how_rest', 'native_start', 'native_build', 'native_told', 'native_heap',
    'native_radeon', 'native_run', 'prebuild_choice', 'own', 'undo', 'mode_undo_mode', 'render_scale_chosen',
    'weak_cpu_offer', 'native_offer', 'better_pic_dismissed'
)
$FreshVisualEnvVars = @(
    'XIAOHU_RESOLUTION', 'VICTORY_RESOLUTION', 'XIAOHU_CONSOLE', 'VICTORY_CONSOLE',
    'XIAOHU_UPSCALER_SCALE', 'VICTORY_UPSCALER_SCALE', 'GTA6_RENDER_SCALE',
    'XIAOHU_HW_RT', 'VICTORY_HW_RT', 'XIAOHU_FRAME_GENERATION', 'VICTORY_FRAME_GENERATION',
    'XIAOHU_SHARPENING', 'VICTORY_NIS_SHARPEN',
    'XIAOHU_NATIVE_RESOLUTION', 'XIAOHU_NATIVE_CONSOLE', 'XIAOHU_NATIVE_UPSCALER_SCALE', 'XIAOHU_NATIVE_SHARPENING'
)

# True only for a new player who has chosen nothing and has no prior Classic or Native state on this PC
# (or one who began so: start_vis=1, and no mode chosen since).
function Test-FreshVisualStart([hashtable]$LauncherIni, [string]$SettingsPath = '', $Place = $null, [hashtable]$GameIni = $null, [hashtable]$EnvOverride = $null) {
    $ini = if ($LauncherIni) { $LauncherIni } else { @{} }
    if ((Get-Command Test-SavedModeChoice -ErrorAction SilentlyContinue) -and (Test-SavedModeChoice $ini)) { return $false }
    if ("$($ini['wish'])" -eq 'fps') { return $false }   # ("More fps": then these values are not wanted)
    if ("$($ini[$NativeStartVisKey])" -eq '1') { return $true }
    foreach ($k in $FreshVisualOldIniKeys) { if ("$($ini[$k])".Trim() -ne '') { return $false } }
    if ("$($ini['render_scale'])".Trim() -notin '', 'medium') { return $false }
    foreach ($ev in $FreshVisualEnvVars) {
        $v = if ($null -ne $EnvOverride) { "$($EnvOverride[$ev])" } else { [Environment]::GetEnvironmentVariable($ev) }
        if ("$v".Trim() -ne '') { return $false }
    }
    if ($GameIni) {
        foreach ($gk in $GameIni.Keys) {
            if ($gk -notin 'language', 'prompts', 'trophies' -and "$($GameIni[$gk])".Trim().ToLowerInvariant() -notin '', 'default') { return $false }
        }
    }
    $hasPictureFileLine = {
        param([string]$File)
        if (-not $File) { return $false }
        $lp = ConvertTo-LongPath $File
        if (-not [IO.File]::Exists($lp)) { return $false }
        try {
            foreach ($line in [IO.File]::ReadAllLines($lp)) {
                if ($line -match '^\s*([A-Za-z0-9_]+)\s*=\s*(.+)$') {
                    $name = $Matches[1].Trim().ToUpperInvariant()
                    $val = $Matches[2].Trim()
                    if ($val -eq '' -or $name -in $FreshVisualMetaSettings -or $name -like 'XIAOHU_PAD_BIND_*' -or $name -like 'VICTORY_PAD_BIND_*') { continue }
                    return $true
                }
            }
        } catch { return $true }
        return $false
    }
    if (& $hasPictureFileLine $SettingsPath) { return $false }
    # Where the folders cannot be made out nobody is new.
    if (-not $Place -or $Place.Trouble -or -not $Place.ClassicData -or -not $Place.Data) { return $false }
    if ($Place) {
        if (& $hasPictureFileLine $Place.ClassicLines) { return $false }
        foreach ($f in @($Place.ClassicIni, $(if ($Place.Title) { Join-Path $Place.Title 'settings.ini' }), $(if ($Place.Title) { Join-Path $Place.Title 'menu_style.ini' }), $(if ($Place.Title) { Join-Path $Place.Title 'seeded-from.txt' }))) {
            if ($f -and [IO.File]::Exists((ConvertTo-LongPath $f)) -and -not ($f -like '*\menu_style.ini' -and (Test-NativeMenuOnlyMods $f))) { return $false }
        }
        # (The switches of the page Mods can be the first thing Native's folder has. Any other file in there counts as ever.)
        $switches = if ($Place.Title) { ConvertTo-PlainPath (Join-Path $Place.Title 'menu_style.ini') } else { '' }
        if (-not $switches -or -not (Test-NativeMenuOnlyMods $switches)) { $switches = '' }
        # (Any file: saves of every playthrough, those of early versions under another number, trophies, settings.)
        foreach ($d in @($Place.ClassicData, $Place.Data, $(if ($Place.ClassicCache) { Join-Path $Place.ClassicCache 'pipelines' }), $(if ($Place.Cache) { Join-Path $Place.Cache 'pipelines' }))) {
            if ($d -and $switches -and $d -eq $Place.Data) { if (@([IO.Directory]::GetFiles((ConvertTo-LongPath $d), '*', [IO.SearchOption]::AllDirectories) | Where-Object { (ConvertTo-PlainPath $_) -ine $switches }).Count) { return $false }; continue }
            if ($d -and (Test-FileInside $d)) { return $false }
        }
        if ($Place.Home) {
            $logsDir = ConvertTo-LongPath (Join-Path $Place.Home 'logs')
            if ([IO.Directory]::Exists($logsDir)) {
                try { if (@([IO.Directory]::EnumerateFiles($logsDir, '*.log')).Count -gt 0) { return $false } } catch { return $false }
            }
        }
    }
    return $true
}

# The offer of them to a player who has played before: with Native alone, since in Classic the processor would pay for it, and not behind a
# session the processor held back ($Held: what did). $null where there is nothing to offer.
function Get-BetterPictureOffer([string]$CurrentMode, $Plan, [string]$Engine, [bool]$IsFresh, [hashtable]$LauncherIni, [hashtable]$Menu, $Place, [string]$GpuName = '', [string]$Language = '', [string]$Held = '') {
    if ($Engine -ne 'native' -or $Held -eq 'cpu' -or ($LauncherIni -and "$($LauncherIni['wish'])" -in 'fps', 'pro')) { return $null }
    if (Get-NativeFullKind $LauncherIni) { return $null }   # (No picture is larger.)
    if ($IsFresh -or -not $Plan -or -not $Plan.CanUpgrade) { return $null }
    $ini = if ($LauncherIni) { $LauncherIni } else { @{} }
    if ("$($ini[$NativeBetterPicDismissKey])" -eq '1' -or "$($ini[$NativeStartVisKey])") { return $null }
    $keptSize = if ($Place) { Get-NativeKeptSize $Menu $Place } else { '' }
    if ($keptSize) { return $null }
    $offer4k = $Plan.NativeSize -eq '3840x2160' -and $CurrentMode -in '1', '3', '7', '9'
    $offerMode = ($CurrentMode -in '3', '7' -and $Plan.Mode -in '1', '9') -or ($CurrentMode -eq '9' -and $Plan.Mode -eq '1')
    if (-not $offerMode -and -not $offer4k) { return $null }
    $gpuShort = ("$GpuName" -replace '\((?:R|TM)\)', '' -replace '^(?:NVIDIA|AMD|Intel)\s+', '').Trim()
    if (-not $gpuShort) { $gpuShort = 'GPU' }
    $text = if ($offer4k) {
        Get-NativeText 'size_larger' @('2160p') $Language
    } elseif ($Plan.Mode -eq '1') {
        if (Get-Command Get-WishText -ErrorAction SilentlyContinue) { Get-WishText 'o_mode_1' @() $Language } else { 'Use mode 1 (Series X at 1440p)? It shows more detail and costs frames.' }
    } else {
        if (Get-Command Get-WishText -ErrorAction SilentlyContinue) { Get-WishText 'w_picture' @($gpuShort) $Language } else { "Why: your graphics card ($gpuShort) can draw more than the usual settings ask for, at the cost of some frames." }
    }
    $btn = if (Get-Command Get-WishText -ErrorAction SilentlyContinue) { Get-WishText 'picture' @() $Language } else { 'Better picture' }
    $close = Get-NativeText 'close' @() $Language
    return @{ TargetMode = $Plan.Mode; NativeSize = $Plan.NativeSize; NativeScale = $Plan.NativeScale; NativeSharpen = $Plan.NativeSharpen; Text = $text; Button = $btn; Close = $close }
}

# The upscaler's quality the player has chosen elsewhere, which goes before the render scale of the Play page. '' where nobody has.
function Get-NativeKeptScale($Menu, $Place) { return (Get-NativeKept 'upscaler_mode' @('XIAOHU_UPSCALER_SCALE', 'VICTORY_UPSCALER_SCALE') $Menu $Place) }
# So the size of the picture.
function Get-NativeKeptSize($Menu, $Place) {
    return (Get-NativeKept 'resolution' @('XIAOHU_NATIVE_OUTPUT', 'VICTORY_NATIVE_OUTPUT', 'XIAOHU_NATIVE_SIZE', 'VICTORY_NATIVE_SIZE', 'XIAOHU_RESOLUTION', 'VICTORY_RESOLUTION') $Menu $Place)
}
# What the player has chosen for $Key by name: in Native's own menu, in victory-settings.txt ($Lines, the row's names there) or in
# Classic's menu, in the order Native reads them.
function Get-NativeKept([string]$Key, [string[]]$Lines, $Menu, $Place) {
    $of = {
        param([string]$File)
        # (The last 4000 lines, from the end. Not as the slice [-1..-4000]: that looks up 4000 places in a file of ten lines, 25 ms each
        # time, and the page Play asks several times for each click.)
        try {
            $long = ConvertTo-LongPath $File
            if (-not [IO.File]::Exists($long)) { return '' }
            $all = @([IO.File]::ReadAllLines($long))
            for ($i = $all.Count - 1; $i -ge [Math]::Max(0, $all.Count - 4000); $i--) { if ($all[$i] -match "^\s*$Key\s*=\s*([^;#]*)") { return $Matches[1].Trim() } }
        } catch { }
        return ''
    }
    $own = if ($Place.Title) { & $of (Join-Path $Place.Title 'settings.ini') } else { '' }
    if ($own -and $own -ne 'default') { return $own }
    foreach ($n in $Lines + "XIAOHU_SETTING_$($Key.ToUpperInvariant())") { $v = "$(if ($Menu) { $Menu[$n] })".Trim(); if ($v -and $v -ne 'default') { return $v } }
    $v = if ($Place.ClassicIni) { & $of $Place.ClassicIni } else { '' }
    if ($v -ne 'default') { return $v }
    return ''
}
# Reads Native's own settings.ini and menu_style.ini into hashtables without writing anything.
function Read-NativeKeptRows($Place) {
    $out = @{ Ini = @{}; Menu = @{}; IniPath = ''; MenuPath = '' }
    if (-not $Place -or -not $Place.Title) { return $out }
    $out.IniPath = Join-Path $Place.Title 'settings.ini'
    $out.MenuPath = Join-Path $Place.Title 'menu_style.ini'
    $iniLong = ConvertTo-LongPath $out.IniPath
    if ([IO.File]::Exists($iniLong)) {
        try {
            foreach ($l in [IO.File]::ReadAllLines($iniLong, [Text.Encoding]::UTF8)) {
                $t = "$l".Trim()
                if (-not $t -or $t.StartsWith(';') -or $t.StartsWith('#') -or $t.StartsWith('[')) { continue }
                if ($t -match '^([A-Za-z0-9_]+)\s*=\s*(.*)$') {
                    $k = $Matches[1].Trim().ToLowerInvariant()
                    $raw = $Matches[2].Trim()
                    $c = if ($raw.StartsWith('"')) { -1 } else { $raw.IndexOfAny([char[]]';#') }
                    $v = if ($c -ge 0) { $raw.Substring(0, $c).Trim() } else { $raw.Trim('"').Trim() }
                    if ($v -and $v -ine 'default') { $out.Ini[$k] = $v } else { $out.Ini.Remove($k) }
                }
            }
        } catch { }
    }
    $menuLong = ConvertTo-LongPath $out.MenuPath
    if ([IO.File]::Exists($menuLong)) {
        try {
            foreach ($l in [IO.File]::ReadAllLines($menuLong, [Text.Encoding]::UTF8)) {
                if ($l -match '^\s*([A-Za-z0-9_]+)\s*=\s*(.+?)\s*$') {
                    $out.Menu[$Matches[1].Trim().ToLowerInvariant()] = $Matches[2].Trim()
                }
            }
        } catch { }
    }
    return $out
}
function Write-NativeAtomicBytes([string]$Path, [byte[]]$Bytes, $Place) {
    Assert-NativeWrite $Path $Place
    $long = ConvertTo-LongPath $Path
    $tmp = "$long.$PID.tmp"
    try {
        [IO.File]::WriteAllBytes($tmp, $Bytes)
        if ([IO.File]::Exists($long)) { [IO.File]::Replace($tmp, $long, [NullString]::Value) } else { [IO.File]::Move($tmp, $long) }
    } finally { if ([IO.File]::Exists($tmp)) { [IO.File]::Delete($tmp) } }
}
# Sets only the named keys in Native's settings.ini to the given values (e.g. 'default'), keeping all other lines and comments.
function Set-NativeIniKeyValues([string]$Path, [hashtable]$Values, $Place) {
    if (-not $Path -or -not $Values -or -not $Values.Count) { return $false }
    Assert-NativeWrite $Path $Place
    $long = ConvertTo-LongPath $Path
    if (-not [IO.File]::Exists($long)) { return $false }
    $utf8 = New-Object Text.UTF8Encoding($false)
    $text = [IO.File]::ReadAllText($long, $utf8)
    if ($text.Contains([string][char]0xFFFD)) { return $false }
    $lines = New-Object System.Collections.Generic.List[string]
    $lines.AddRange([string[]]($text -split "`n"))
    $changed = $false
    foreach ($key in @($Values.Keys)) {
        $want = [string]$Values[$key]
        $at = -1
        for ($i = 0; $i -lt $lines.Count; $i++) {
            if ($lines[$i] -match '^\s*([^=;#\[\s][^=]*?)\s*=' -and $Matches[1].Trim() -ieq $key) { $at = $i }
        }
        if ($at -lt 0) { continue }
        $old = $lines[$at].Substring($lines[$at].IndexOf('=') + 1).Trim()
        $comment = if ($old.StartsWith('"')) { -1 } else { $old.IndexOfAny([char[]]';#') }
        $was = if ($comment -ge 0) { $old.Substring(0, $comment).Trim() } else { $old.Trim('"').Trim() }
        if ($was -ieq $want) { continue }
        $lines[$at] = "$key = $want$(if ($comment -ge 0) { " $($old.Substring($comment))" })$(if ($lines[$at].EndsWith("`r")) { "`r" })"
        $changed = $true
    }
    if (-not $changed) { return $false }
    Write-NativeAtomicBytes $Path ($utf8.GetBytes($lines -join "`n")) $Place
    return $true
}
function Set-NativeIniKeysDefault([string]$Path, [string[]]$Keys, $Place) {
    $vals = @{}
    foreach ($k in @($Keys | Where-Object { $_ })) { $vals[$k] = 'default' }
    return (Set-NativeIniKeyValues $Path $vals $Place)
}
# Removes or sets only the named keys in Native's menu_style.ini, keeping all other lines intact.
function Set-NativeMenuKeyValues([string]$Path, [hashtable]$Values, $Place) {
    if (-not $Path -or -not $Values -or -not $Values.Count) { return $false }
    Assert-NativeWrite $Path $Place
    $long = ConvertTo-LongPath $Path
    if (-not [IO.File]::Exists($long)) { return $false }
    $utf8 = New-Object Text.UTF8Encoding($false)
    $text = [IO.File]::ReadAllText($long, $utf8)
    $eol = if ($text.Contains("`r`n")) { "`r`n" } else { "`n" }
    $raw = @($text -split "`r?`n")
    if ($raw.Count -gt 0 -and $raw[$raw.Count - 1] -eq '' -and $text.EndsWith("`n")) { $raw = if ($raw.Count -gt 1) { @($raw[0..($raw.Count - 2)]) } else { @() } }
    $out = New-Object System.Collections.Generic.List[string]
    $seen = @{}
    $changed = $false
    foreach ($l in $raw) {
        if ($l -match '^\s*([A-Za-z0-9_]+)\s*=(.*)$') {
            $k = $Matches[1].Trim().ToLowerInvariant()
            if ($Values.ContainsKey($k)) {
                $want = [string]$Values[$k]
                if ($want -eq '') { $changed = $true; continue }
                if (-not $seen.ContainsKey($k)) {
                    $newLine = "$k = $want"
                    if ($l -cne $newLine) { $changed = $true }
                    [void]$out.Add($newLine)
                    $seen[$k] = $true
                } else { $changed = $true }
                continue
            }
        }
        [void]$out.Add($l)
    }
    foreach ($k in @($Values.Keys)) {
        $kl = $k.ToLowerInvariant()
        $want = [string]$Values[$k]
        if ($want -ne '' -and -not $seen.ContainsKey($kl)) {
            [void]$out.Add("$kl = $want")
            $changed = $true
        }
    }
    if (-not $changed) { return $false }
    $final = if ($out.Count) { ($out -join $eol) + $eol } else { '' }
    Write-NativeAtomicBytes $Path ($utf8.GetBytes($final)) $Place
    return $true
}
function Remove-NativeMenuKeys([string]$Path, [string[]]$Keys, $Place) {
    $vals = @{}
    foreach ($k in @($Keys | Where-Object { $_ })) { $vals[$k.ToLowerInvariant()] = '' }
    return (Set-NativeMenuKeyValues $Path $vals $Place)
}
function Restore-NativeBackupFile([string]$Path, [byte[]]$Bytes, [bool]$Existed, $Place) {
    if (-not $Path) { return $false }
    Assert-NativeWrite $Path $Place
    $long = ConvertTo-LongPath $Path
    if (-not $Existed) {
        if ([IO.File]::Exists($long)) { [IO.File]::Delete($long); return $true }
        return $false
    }
    Write-NativeAtomicBytes $Path $Bytes $Place
    return $true
}
# ---- Its mods ---------------------------------------------------------------------------------------------------
# What the launcher's page Mods shows and changes while Native is chosen (native\docs\MODS.md). The folders are Native's own, and Classic's are only
# ever read here. "Load mods" off is a line of Native's own in victory-settings.txt, and keeps plain mods and VISE out alike. Classic's line
# (XIAOHU_NO_MODS=1) goes on to count for both engines. None of these functions asks whether a game runs: launcher-gui.ps1 has one door
# for every change (Invoke-NativeModsChange), and that asks for both engines.

$NativeModsOffKey = 'XIAOHU_NATIVE_NO_MODS'
$NativeModsBothKeys = @('XIAOHU_NO_MODS', 'VICTORY_NO_MODS')
$NativeModsLargest = 64MB          # a larger file is not looked through, and so not copied
$NativeModsFolderFiles = 512       # what may come along in the folder of a mod's name, as in F1 (mods.rs)
$NativeModsFolderBytes = 64MB
# What Classic's program offers to mods and Native has nothing for (apps\xiaohu\build.rs), and the names of that program.
$NativeModsClassicMarks = @('xiaohu_get_mod_api', 'xiaohu_on_present_v2', 'xiaohu_picture_pass_v1', 'xiaohu_local_recording_epoch_v1', 'xiaohu_scene_shown_serial_v1', 'xiaohu_set_worker_clock', 'victory.exe', 'xiaohu.exe')

# "Mods that run in Native" on that page: mods of other people that we have tried, each with its maker's own page, linked to with permission. Nothing is
# fetched from there, asked there or installed: a click opens the address in the browser, and that is all. One more is one line here, and its two
# texts (About, Needs) in the words below and in locales\. An address on another host opens only once that host stands in $NativeKnownHosts.
$NativeKnownMods = @(
    @{ Id = 'kziox-real'; Name = 'KZIOX REAL'; By = 'Kziox'; Tried = '3.3'; With = '4.2.1'; Card = 'RTX 4070'; About = 'known_kziox_about'; Needs = 'known_kziox_needs'; Page = 'https://libertycity.net/files/gta-6/252065-kziox-real-3-0.html' }
)
$NativeKnownHosts = @('libertycity.net')
# The address of one of them by its Id; '' for any other, and for one that is not https on a host named above.
function Get-NativeKnownPage([string]$Id) {
    $m = @($NativeKnownMods | Where-Object { $_.Id -ceq $Id })
    if ($m.Count -ne 1) { return '' }
    try { $at = New-Object Uri([string]$m[0].Page) } catch { return '' }
    if ($at.Scheme -cne 'https' -or -not $at.IsDefaultPort -or $at.UserInfo -or $at.Host -cnotin $NativeKnownHosts) { return '' }
    return $at.AbsoluteUri
}

# The same words as in locales\en.json (launcher.mods.native_*).
$NativeModsEnglish = @{
    about        = 'These are the mods of the engine Native, in a folder of their own. A mod is somebody else''s program: take only what you trust, and use it offline, in story mode. If something breaks, switch Load mods off first and try again.'
    about_only   = 'A mod is somebody else''s program: take only what you trust, and use it offline, in story mode. If something breaks, switch Load mods off first and try again.'
    add_failed   = 'That did not work: {0}'
    added        = '{0} is in Native''s folder now. It is loaded while Load mods is on.'
    added_plugin = '{0} is a plugin for VISE and is in VISE''s folder now. It is loaded while VISE is on.'
    ask_both     = 'Load mods is off for both engines. If you switch it on, Classic loads its mods again too.'
    ask_go       = 'Switch Load mods on?'
    ask_risk     = 'A mod is somebody else''s program. It may do whatever you may do on this PC: read, change and delete your files, start programs, use the internet. Xiaohu does not check it. Take mods only from people you trust, only for the offline story mode, and copy your saves first.'
    big_folder   = 'The folder beside {0} is too large and was not copied. Put it there by hand.'
    classic_view = 'These belong to Classic. Native does not load them.'
    empty        = 'Native has no mods yet. Add one here, or copy those of Classic that fit.'
    empty_only   = 'No mods yet. Add one here.'
    fixed        = '{0} in victory-settings.txt decides this. Take that line out to switch it here.'
    kind_pack    = 'Mod pack'
    kind_plugin  = 'VISE plugin'
    kind_script  = 'VISE script'
    known_by     = '{0} by {1}'
    known_kziox_about = 'Real light for the whole day, new ground textures and ten looks.'
    known_kziox_needs = 'Needs VISE 1.2.2, and HDR off for its AI filter. Keep frame generation off as well: with both, the game can crash soon after it starts.'
    known_open   = 'Open its page in the browser'
    known_rules  = 'Mods are made by other people, and we do not check every version. The page shows the newest one, which may not be the one we tried. Copy your saves first. Xiaohu downloads and installs nothing from there: you get the file yourself and add it in the game, under F1 > Mods > Add mod.'
    known_title  = 'Mods that run in Native'
    known_tried  = 'Tried by us: version {0} with Xiaohu {1} on an {2}, one short run.'
    link         = 'Native''s mods folder is a link to another folder, and Native loads nothing through a link. Make it a folder of its own.'
    list_about   = 'What Native finds in its own folders. Switched off, a file has .off behind its name. Remove moves it to removed-(date) and deletes nothing. All of it counts from the next start.'
    now_off      = 'Native loads no mods and no VISE from the next start. Classic is as it was.'
    now_off_only = 'No mods and no VISE are loaded from the next start.'
    now_on       = 'Native loads its mods from the next start.'
    now_on_only  = 'Mods are loaded from the next start.'
    offer_btn    = 'Copy from Classic...'
    offer_copy   = 'Copy'
    offer_done   = 'Copied to Native: {0}. Classic is as it was.'
    offer_later  = 'Nothing was copied. You can still do it with "{0}".'
    offer_no     = 'No, thanks'
    offer_none   = 'None of Classic''s mods can be copied to Native.'
    offer_not    = 'Not copied:'
    offer_ok     = 'OK'
    offer_text   = 'These can be copied: {0}. Classic keeps its own. Nothing is switched on by this, and a mod that runs in Classic may still not work in Native.'
    offer_title  = 'Copy mods from Classic to Native?'
    offer_zero   = 'Classic has no mods that are switched on.'
    off_both     = 'Off for both engines, by Classic''s Load mods. Native loads no mods at all, and no VISE.'
    off_new      = 'Off, as it is at first. Native loads no mods until you switch it on.'
    off_only     = 'Off, as it is at first. No mods are loaded until you switch this on.'
    off_own      = 'Off: Native loads no mods at all, and no VISE. Classic has a switch of its own.'
    off_own_only = 'Off: no mods or VISE are loaded.'
    on_all       = 'On: the next start loads VISE and the mods below.'
    on_plain     = 'On: the next start loads the mods below.'
    on_vise      = 'On for VISE alone. The mods in the folder below stay out until you switch them on too.'
    own_note     = 'A part of VISE itself: it can be switched off, but not removed.'
    pack_note    = 'Added in the game as a pack. Switch or remove it there: F1 > Mods.'
    plain_btn    = 'Switch the folder on too'
    running      = 'A game is running, or its shaders are being prepared. Nothing was changed. Close it and try again.'
    show_classic = 'Classic''s mods'
    show_native  = 'Native''s mods'
    still_off    = 'Still off: {0} is set outside victory-settings.txt.'
    textures     = 'Textures of mods in this folder: {0} files.'
    vise_missing = 'VISE is switched on, but it is not in its folder: {0}'
    vise_off     = 'VISE is off. You switch it in the game: F1 > Mods > Load VISE.'
    vise_on      = 'VISE is on. You switch it in the game: F1 > Mods > Load VISE.'
    waits        = 'Not loaded: its switch is off.'
    why_bad      = '{0}: damaged, or not made for 64-bit Windows.'
    why_classic  = '{0}: not made for Native. It asks for Classic''s own program.'
    why_frames   = '{0}: not made for Native. It changes how Classic generates frames, and Native has its own way.'
    why_gone     = '{0}: not there, or only a link.'
    why_large    = '{0}: too large to be looked through.'
    why_link     = '{0}: Native''s folder for it is a link to another folder.'
    why_taken    = '{0}: Native has one of that name already.'
    why_type     = '{0}: only .dll and .asi files can be added here. Add a zip in the game: F1 > Mods > Add mod.'
    why_vise     = '{0}: a plugin for VISE, and VISE is not installed for Native.'
    why_vises    = '{0}: a part of VISE itself, and no mod.'
}
function Get-NativeModsText([string]$Key, [object[]]$With = @(), [string]$Language = '') {
    return (Get-LauncherText "launcher.mods.native_$Key" ([string]$NativeModsEnglish[$Key]) $With $Language)
}

# How Native's switches stand for the next start, as its own program reads them (mods.rs, vise.rs) behind New-NativeStart. $Menu: the lines of
# victory-settings.txt. Folder, Vise: where its mods and VISE lie. Both: the names that keep mods out of both engines; OwnOff: Native's own line
# does. Plain, ViseOn: which of the two kinds is wanted; PlainBy: the line that says so, where F1 cannot. Loads: whether any mod gets in at all.
function Get-NativeModsState($Menu, $Place, [string]$Repo) {
    $of = {
        param([string]$Name)
        $v = if ($Menu) { "$($Menu[$Name])" } else { '' }
        if (-not $v.Trim()) { $v = "$([Environment]::GetEnvironmentVariable($Name))" }
        $v.Trim()
    }
    $yes = '1', 'on', 'true', 'yes'
    $beside = Join-Path $Repo 'target\native\native'
    $o = @{ Folder = (Join-Path $beside 'mods'); Vise = (Join-Path $beside 'VISE'); ViseThere = $false; Both = @(); OwnOff = $false; Plain = $false; PlainBy = ''; ViseOn = $false; Off = $false; Loads = $false }
    $named = & $of 'XIAOHU_NATIVE_VISE_DIR'
    if ($named) { $o.Vise = if ($named -match '^[A-Za-z]:[\\/]') { ConvertTo-PlainPath $named } else { '' } }
    if ($o.Vise) { $o.ViseThere = Test-NativeModFile (Join-Path $o.Vise 'vise_core.dll') }
    $o.Both = @(foreach ($n in $NativeModsBothKeys) { if (($Menu -and "$($Menu[$n])".Trim() -eq '1') -or "$([Environment]::GetEnvironmentVariable($n))".Trim() -eq '1') { $n } })
    $o.OwnOff = (& $of $NativeModsOffKey) -in $yes
    $kept = if ($Place -and -not $Place.Trouble -and $Place.Title) { (Read-NativeKeptRows $Place).Menu } else { @{} }
    $line = & $of 'XIAOHU_NATIVE_MODS'
    if ($line) { $o.PlainBy = 'XIAOHU_NATIVE_MODS'; $o.Plain = $line -in $yes } else { $o.Plain = "$($kept['mods'])" -eq '1' }
    $line = & $of 'XIAOHU_NATIVE_VISE'
    $o.ViseOn = if ($line) { $line -in $yes } else { "$($kept['vise'])" -eq '1' }
    $o.Off = $o.OwnOff -or $o.Both.Count -gt 0
    $o.Loads = -not $o.Off -and ($o.Plain -or $o.ViseOn)
    return $o
}

# A file itself, and no link to one elsewhere: Native loads nothing through a link.
function Test-NativeModFile([string]$Path) {
    try { return [IO.File]::Exists((ConvertTo-LongPath $Path)) -and -not (Test-LinkFolder $Path) } catch { return $false }
}
function Test-NativeModLink([string]$Dir) {
    try { return [IO.Directory]::Exists((ConvertTo-LongPath $Dir)) -and (Test-LinkFolder $Dir) } catch { return $true }
}

# The packs F1 has put into a folder (mods\pack.rs, .packs\<name>.pack), and which files are theirs: those are switched as one, in F1 alone.
function Get-NativeModPacks($State) {
    $o = @{ Packs = @(); Files = @{} }
    foreach ($root in $State.Folder, $State.Vise) {
        if (-not $root -or (Test-NativeModLink $root)) { continue }
        $dir = Join-Path $root '.packs'
        try { $all = @(if ([IO.Directory]::Exists((ConvertTo-LongPath $dir))) { [IO.Directory]::GetFiles((ConvertTo-LongPath $dir), '*.pack') | Sort-Object }) } catch { continue }
        foreach ($at in $all) {
            try { $lines = @([IO.File]::ReadAllLines($at, [Text.Encoding]::UTF8)) } catch { continue }
            if (-not $lines.Count -or $lines[0].Trim() -ne 'v1') { continue }
            $name = ''; $on = $true; $vise = $false; $its = @()
            foreach ($l in $lines) {
                if ($l -match '^name=(.+)$') { $name = $Matches[1] }
                elseif ($l -match '^state=(.+)$') { $on = $Matches[1] -eq 'on' }
                elseif ($l -match '^needs_vise=(.+)$') { $vise = $Matches[1] -eq '1' }
                elseif ($l -match '^file=(plain|vise)\|([^|]+)\|' -and $Matches[2] -notmatch '(^|[\\/])\.\.([\\/]|$)|:|^[\\/]') {
                    $base = if ($Matches[1] -eq 'vise') { $State.Vise } else { $State.Folder }
                    if ($base) { $its += "$(ConvertTo-PlainPath $base)\$($Matches[2].Replace('/', '\'))" }
                }
            }
            # (Of one that is off nothing lies there: a file of that name is the player's, and is shown.)
            if ($name -and $on) { foreach ($f in $its) { $o.Files[$f] = $true } }
            if ($name) { $o.Packs += [pscustomobject]@{ Kind = 'pack'; Id = $name; Path = (ConvertTo-PlainPath $at); On = $on; Own = $false; Pack = $true; Waits = -not $State.Loads -or ($vise -and -not $State.ViseOn); Size = [int64]0; Time = [IO.File]::GetLastWriteTime($at) } }
        }
    }
    return $o
}

# Everything Native would find, whether its switches are on or not: packs, mods, VISE's plugins and scripts, each by name (list_all in mods.rs).
# Kind; Id: the name while it is on; On; Own: VISE's own part; Pack; Waits: it is on, and its switch is off.
function Get-NativeMods($State) {
    $packs = Get-NativeModPacks $State
    $out = @($packs.Packs)
    $places = @(, @('plain', $State.Folder, '\.(?:dll|asi)', $State.Plain))
    if ($State.Vise) { $places += , @('plugin', (Join-Path $State.Vise 'plugins'), '\.asi', $State.ViseOn); $places += , @('script', (Join-Path $State.Vise 'scripts'), '\.luau', $State.ViseOn) }
    foreach ($p in $places) {
        if (Test-NativeModLink $p[1]) { continue }
        try { $files = @(if ([IO.Directory]::Exists((ConvertTo-LongPath $p[1]))) { [IO.Directory]::GetFiles((ConvertTo-LongPath $p[1])) }) } catch { continue }
        $seen = @{}
        # (Of one that is there both on and off, the one that is on counts.)
        foreach ($f in @($files | Sort-Object { ([IO.Path]::GetFileName($_) -replace '\.off$', '').ToLowerInvariant() }, { $_ -like '*.off' })) {
            $name = [IO.Path]::GetFileName($f)
            if ($name -notmatch "^(.+$($p[2]))(\.off)?$") { continue }
            $id = $Matches[1]; $on = -not $Matches[2]
            $path = "$(ConvertTo-PlainPath $p[1])\$name"
            if ($seen[$id] -or $packs.Files[$path] -or -not (Test-NativeModFile $path)) { continue }
            $seen[$id] = $true
            $info = New-Object IO.FileInfo($f)
            $out += [pscustomobject]@{ Kind = $p[0]; Id = $id; Path = $path; On = $on; Own = ($p[0] -eq 'plugin' -and $id -like 'vise-*'); Pack = $false; Waits = ($on -and ($State.Off -or -not $p[3])); Size = [int64]$info.Length; Time = $info.LastWriteTime }
        }
    }
    return $out
}

# How many textures lie in the folder, up to $Most: they count too, and are in no list (docs\MODS.md, "Textures").
function Get-NativeModTextures([string]$Dir, [int]$Most = 2000) {
    $n = 0
    $todo = New-Object 'System.Collections.Generic.Queue[string]'
    if ($Dir -and -not (Test-NativeModLink $Dir)) { $todo.Enqueue((ConvertTo-LongPath $Dir)) }
    while ($todo.Count -and $n -lt $Most) {
        $d = $todo.Dequeue()
        try {
            if (-not [IO.Directory]::Exists($d)) { continue }
            $n += [IO.Directory]::GetFiles($d, '*.dgtex').Length
            foreach ($s in [IO.Directory]::GetDirectories($d)) { $name = [IO.Path]::GetFileName($s); if (-not $name.StartsWith('.') -and $name -notlike '*.off' -and -not (Test-NativeModLink $s)) { $todo.Enqueue($s) } }
        } catch { }
    }
    return [Math]::Min($n, $Most)
}

# What a library offers by name; $null for what is no library for 64-bit Windows. It is read as data: nothing of it runs.
function Get-DllOffers([byte[]]$Bytes) {
    $u16 = { param([int64]$At) [int64][BitConverter]::ToUInt16($Bytes, [int]$At) }
    $u32 = { param([int64]$At) [int64][BitConverter]::ToUInt32($Bytes, [int]$At) }
    try {
        if ($Bytes.Length -lt 64 -or $Bytes[0] -ne 0x4D -or $Bytes[1] -ne 0x5A) { return $null }
        $pe = & $u32 0x3C
        if ((& $u32 $pe) -ne 0x4550 -or (& $u16 ($pe + 4)) -ne 0x8664 -or -not ((& $u16 ($pe + 22)) -band 0x2000)) { return $null }
    } catch { return $null }
    $names = New-Object System.Collections.Generic.List[string]
    # (What a packer has made unreadable for us may still be one for Windows.)
    try {
        $sections = $pe + 24 + (& $u16 ($pe + 20)); $count = & $u16 ($pe + 6)
        $to = {
            param([int64]$Rva)
            for ($i = 0; $i -lt $count; $i++) {
                $s = $sections + 40 * $i; $from = & $u32 ($s + 12)
                if ($Rva -ge $from -and $Rva -lt $from + [Math]::Max((& $u32 ($s + 8)), (& $u32 ($s + 16)))) { return $Rva - $from + (& $u32 ($s + 20)) }
            }
            throw 'nowhere'
        }
        $rva = & $u32 ($pe + 24 + 112)
        if ((& $u16 ($pe + 24)) -eq 0x20B -and $rva) {
            $dir = & $to $rva
            $many = [Math]::Min((& $u32 ($dir + 24)), 4096); $table = & $to (& $u32 ($dir + 32))
            for ($i = 0; $i -lt $many; $i++) {
                $at = [int](& $to (& $u32 ($table + 4 * $i)))
                $end = [Array]::IndexOf($Bytes, [byte]0, $at, [Math]::Min(256, $Bytes.Length - $at))
                if ($end -gt $at) { $names.Add([Text.Encoding]::ASCII.GetString($Bytes, $at, $end - $at)) }
            }
        }
    } catch { }
    return @{ Names = $names.ToArray() }
}

# What a file is to Native. Kind: plain or plugin; Why: the key of what stands against it, '' where nothing is known that does. One that asks for
# Classic's program or for what only that offers is not made for Native, unless it knows Native's program too (nxiaohu.exe).
function Get-NativeModKind([string]$Path) {
    $o = @{ Kind = 'plain'; Why = '' }
    $leaf = [IO.Path]::GetFileName($Path)
    if ($leaf -notmatch '\.(?:dll|asi)$') { $o.Why = 'why_type'; return $o }
    if (-not (Test-NativeModFile $Path)) { $o.Why = 'why_gone'; return $o }
    if ($leaf -match '^(?:xinput1_4\.dll|vise_core\.dll)') { $o.Why = 'why_vises'; return $o }
    $long = ConvertTo-LongPath $Path
    if ((New-Object IO.FileInfo($long)).Length -gt $NativeModsLargest) { $o.Why = 'why_large'; return $o }
    $bytes = [IO.File]::ReadAllBytes($long)
    $offers = Get-DllOffers $bytes
    if ($null -eq $offers) { $o.Why = 'why_bad'; return $o }
    if (@($offers.Names | Where-Object { $_ -clike 'vise_core_*' }).Count) { $o.Why = 'why_vises'; return $o }
    if (@($offers.Names | Where-Object { $_ -clike 'vise_plugin_init*' }).Count) { $o.Kind = 'plugin'; return $o }
    $said = ''
    try { $v = [Diagnostics.FileVersionInfo]::GetVersionInfo($Path); $said = "$($v.OriginalFilename)|$($v.InternalName)|$($v.ProductName)|$($v.FileDescription)" } catch { }
    if ("$leaf|$said" -match 'OptiScaler|MFG[ _-]?Unlocker') { $o.Why = 'why_frames'; return $o }
    # (A letter in one byte, and in two as Windows' own functions take it.)
    # (Small letters first: to look for large and small ones at once takes Windows PowerShell two seconds for 10 MB, with the window waiting.)
    $text = [Text.Encoding]::GetEncoding(28591).GetString($bytes).ToLowerInvariant()
    $has = { param([string]$Word) $text.IndexOf($Word, [StringComparison]::Ordinal) -ge 0 -or $text.IndexOf(($Word.ToCharArray() -join [string][char]0), [StringComparison]::Ordinal) -ge 0 }
    if (-not (& $has 'nxiaohu.exe')) { foreach ($m in $NativeModsClassicMarks) { if (& $has $m) { $o.Why = 'why_classic'; break } } }
    return $o
}

# Copies a file whole or not at all, and never over another one.
function Copy-NativeModFile([string]$From, [string]$To) {
    $long = ConvertTo-LongPath $To
    $new = "$long.$PID.new"
    try { [IO.File]::Copy((ConvertTo-LongPath $From), $new, $true); [IO.File]::Move($new, $long) }
    finally { if ([IO.File]::Exists($new)) { [IO.File]::Delete($new) } }
}
# What comes along in the folder of a mod's name. $false, and nothing copied, where it is too large. Programs, scripts and links stay behind.
function Copy-NativeModFolder([string]$From, [string]$To) {
    $jobs = @(); $bytes = [int64]0
    $todo = New-Object 'System.Collections.Generic.Queue[string]'
    $root = ConvertTo-LongPath $From
    $todo.Enqueue($root)
    while ($todo.Count) {
        $d = $todo.Dequeue()
        foreach ($s in [IO.Directory]::GetDirectories($d)) { if (-not (Test-NativeModLink $s)) { $todo.Enqueue($s) } }
        foreach ($f in [IO.Directory]::GetFiles($d)) {
            if ($f -match '\.(?:cmd|bat|exe|com|msi|ps1|vbs|js|wsf|scr|lnk|reg)$' -or -not (Test-NativeModFile $f)) { continue }
            $jobs += , @($f, "$To$($f.Substring($root.Length))"); $bytes += (New-Object IO.FileInfo($f)).Length
            if ($jobs.Count -gt $NativeModsFolderFiles -or $bytes -gt $NativeModsFolderBytes) { return $false }
        }
    }
    foreach ($j in $jobs) {
        [void][IO.Directory]::CreateDirectory((ConvertTo-LongPath (Split-Path $j[1] -Parent)))
        if (-not [IO.File]::Exists((ConvertTo-LongPath $j[1]))) { Copy-NativeModFile $j[0] $j[1] }
    }
    return $true
}

# Copies a mod into Native's folder for its kind, with its settings' files and the folder of its name (as "Add mod" in F1 does). Nothing that is there
# is written over, and the source is only read. Ok, Name, Plugin, BigFolder; Why: the key of what stood against it.
function Add-NativeMod([string]$Source, $State) {
    $leaf = [IO.Path]::GetFileName($Source)
    $o = @{ Ok = $false; Name = $leaf; Plugin = $false; BigFolder = $false; Why = '' }
    $what = Get-NativeModKind $Source
    if ($what.Why) { $o.Why = $what.Why; return $o }
    $dir = $State.Folder
    if ($what.Kind -eq 'plugin') {
        if (-not $State.ViseThere) { $o.Why = 'why_vise'; return $o }
        # (VISE takes no other ending.)
        $dir = Join-Path $State.Vise 'plugins'; $o.Plugin = $true; $o.Name = $leaf -replace '\.dll$', '.asi'
    }
    if (Test-NativeModLink $dir) { $o.Why = 'why_link'; return $o }
    $to = Join-Path $dir $o.Name
    foreach ($there in $to, "$to.off") { if ([IO.File]::Exists((ConvertTo-LongPath $there)) -or [IO.Directory]::Exists((ConvertTo-LongPath $there))) { $o.Why = 'why_taken'; return $o } }
    [void][IO.Directory]::CreateDirectory((ConvertTo-LongPath $dir))
    $from = Split-Path $Source -Parent; $stem = [IO.Path]::GetFileNameWithoutExtension($leaf)
    foreach ($end in 'ini', 'json', 'toml', 'cfg', 'xml', 'txt') {
        $f = Join-Path $from "$stem.$end"; $t = Join-Path $dir "$stem.$end"
        if ((Test-NativeModFile $f) -and -not [IO.File]::Exists((ConvertTo-LongPath $t))) { Copy-NativeModFile $f $t }
    }
    $beside = Join-Path $from $stem
    # (Not a folder that has ours in it.)
    if ([IO.Directory]::Exists((ConvertTo-LongPath $beside)) -and -not (Test-NativeModLink $beside) -and -not (Test-PathWithin $dir $beside)) { $o.BigFolder = -not (Copy-NativeModFolder $beside (Join-Path $dir $stem)) }
    # The mod itself last: what is cut off before leaves nothing that would be loaded.
    Copy-NativeModFile $Source $to
    $o.Ok = $true
    return $o
}

# Which of Classic's mods fit. $Paths: those that are on in Classic. Fits: whole paths; Not: @{ Name; Why }. Only looks. $Seen keeps what was
# found out of a file, for as long as it stays the same.
function Get-NativeModsOffer([string[]]$Paths, $State, [hashtable]$Seen = @{}) {
    $o = @{ Fits = @(); Not = @() }
    $have = @{}; foreach ($m in @(Get-NativeMods $State)) { $have["$($m.Id)" -replace '\.dll$', '.asi'] = $true; $have["$($m.Id)"] = $true }
    foreach ($p in @($Paths | Where-Object { $_ })) {
        $leaf = [IO.Path]::GetFileName($p); $why = ''; $name = $leaf
        try {
            $i = New-Object IO.FileInfo((ConvertTo-LongPath $p)); $mark = "$p|$($i.Length)|$($i.LastWriteTimeUtc.Ticks)"
            if (-not $Seen[$mark]) { $Seen[$mark] = Get-NativeModKind $p }
            $why = $Seen[$mark].Why
            if (-not $why) {
                if ($Seen[$mark].Kind -eq 'plugin') { if (-not $State.ViseThere) { $why = 'why_vise' } elseif ($have[($leaf -replace '\.dll$', '.asi')]) { $why = 'why_taken' } }
                elseif ($have[$leaf] -or [IO.File]::Exists((ConvertTo-LongPath (Join-Path $State.Folder $leaf)))) { $why = 'why_taken' }
            }
        } catch {
            # (One that is there and that another program holds is not "gone": Windows' own reason is said.)
            if (Test-NativeModFile $p) { $why = 'add_failed'; $name = "${leaf}: $($_.Exception.GetBaseException().Message)" } else { $why = 'why_gone' }
        }
        if ($why) { $o.Not += @{ Name = $name; Why = $why } } else { $o.Fits += $p }
    }
    return $o
}

# Switches one on or off for the next start by its name, in its own folder, as F1 does. '' or the key of what stood against it.
function Set-NativeModOn($Entry, [bool]$On) {
    if ($Entry.Pack) { return 'pack_note' }
    if (-not (Test-NativeModFile $Entry.Path)) { return 'why_gone' }
    if ($Entry.On -eq $On) { return '' }
    $to = Join-Path (Split-Path $Entry.Path -Parent) $(if ($On) { $Entry.Id } else { "$($Entry.Id).off" })
    if ([IO.File]::Exists((ConvertTo-LongPath $to))) { return 'why_taken' }
    [IO.File]::Move((ConvertTo-LongPath $Entry.Path), (ConvertTo-LongPath $to))
    return ''
}
# Moves one and its settings' files into removed-<date> in its folder; nothing is deleted. Why as above; Folder: that folder's name.
function Remove-NativeMod($Entry, [string]$Date = '') {
    $o = @{ Why = ''; Folder = '' }
    if ($Entry.Pack) { $o.Why = 'pack_note'; return $o }
    if ($Entry.Own) { $o.Why = 'own_note'; return $o }
    if (-not (Test-NativeModFile $Entry.Path)) { $o.Why = 'why_gone'; return $o }
    if (-not $Date) { $Date = (Get-Date).ToString('yyyy-MM-dd', [Globalization.CultureInfo]::InvariantCulture) }
    $dir = Split-Path $Entry.Path -Parent; $o.Folder = "removed-$Date"; $to = Join-Path $dir $o.Folder
    if (Test-NativeModLink $to) { $o.Why = 'why_link'; return $o }
    [void][IO.Directory]::CreateDirectory((ConvertTo-LongPath $to))
    $free = { param([string]$Name) $s = [IO.Path]::GetFileNameWithoutExtension($Name); $e = [IO.Path]::GetExtension($Name); $at = Join-Path $to $Name; for ($i = 2; [IO.File]::Exists((ConvertTo-LongPath $at)); $i++) { $at = Join-Path $to "$s ($i)$e" }; ConvertTo-LongPath $at }
    $stem = [IO.Path]::GetFileNameWithoutExtension($Entry.Id)
    # (Not where another library of that name has the same settings.)
    $shared = @([IO.Directory]::GetFiles((ConvertTo-LongPath $dir)) | ForEach-Object { [IO.Path]::GetFileName($_) } | Where-Object { $_ -match '^(.+)\.(?:dll|asi|luau)(?:\.off)?$' -and $Matches[1] -ieq $stem -and $_ -notin $Entry.Id, "$($Entry.Id).off" }).Count
    [IO.File]::Move((ConvertTo-LongPath $Entry.Path), (& $free $Entry.Id))
    if (-not $shared) { foreach ($end in 'ini', 'json', 'toml', 'cfg', 'xml', 'txt') { $f = Join-Path $dir "$stem.$end"; if (Test-NativeModFile $f) { [IO.File]::Move((ConvertTo-LongPath $f), (& $free "$stem.$end")) } } }
    return $o
}

# F1 > Mods > Load mods, switched on from here: the row `mods` of Native's menu_style.ini. Every other line stays. 'set', 'none' (it was on), or 'plays':
# Native runs, has the file in its hands, and would write over it.
function Set-NativeModsRow($Place) {
    if ($Place.Trouble) { throw $Place.Trouble }
    if (Test-NativePlaying $Place) { return 'plays' }
    $path = Join-Path $Place.Title 'menu_style.ini'
    Assert-NativeWrite $path $Place
    if ([IO.File]::Exists((ConvertTo-LongPath $path))) { return $(if (Set-NativeMenuKeyValues $path @{ mods = '1' } $Place) { 'set' } else { 'none' }) }
    [void][IO.Directory]::CreateDirectory((ConvertTo-LongPath $Place.Title))
    Write-NativeAtomicBytes $path ([Text.Encoding]::ASCII.GetBytes("mods = 1`n")) $Place
    return 'set'
}
# F1 > Mods > Load VISE, switched on from here: the row `vise` of Native's menu_style.ini.
function Set-NativeViseRow($Place) {
    if ($Place.Trouble) { throw $Place.Trouble }
    if (Test-NativePlaying $Place) { return 'plays' }
    $path = Join-Path $Place.Title 'menu_style.ini'
    Assert-NativeWrite $path $Place
    if ([IO.File]::Exists((ConvertTo-LongPath $path))) { return $(if (Set-NativeMenuKeyValues $path @{ vise = '1' } $Place) { 'set' } else { 'none' }) }
    [void][IO.Directory]::CreateDirectory((ConvertTo-LongPath $Place.Title))
    Write-NativeAtomicBytes $path ([Text.Encoding]::ASCII.GetBytes("vise = 1`n")) $Place
    return 'set'
}
# Whether the menu's file has nothing but the switches of the page Mods. The launcher writes those before Native has ever run: that is no sign that
# somebody has played (only_the_switches_of_mods in settings\mod.rs says the same).
function Test-NativeMenuOnlyMods([string]$Path) {
    try {
        $rows = @([IO.File]::ReadAllLines((ConvertTo-LongPath $Path)) | Where-Object { $_.Trim() })
        return $rows.Count -gt 0 -and -not @($rows | Where-Object { $_ -notmatch '^\s*(?:mods|vise)\s*=' }).Count
    } catch { return $false }
}
# DLSS's model where nobody has chosen one, as Classic has it (default_preset_for in crates\xiaohu-gpu\src\dlss.rs): model M is made
# for the RTX 40 and 50 and costs an RTX 20 or 30 much of its time. '' where the engine's own choice is right.
function Get-NativeDlssModel([string]$Name) {
    if ($Name -match '\bAda\b' -or -not (Test-NvidiaCard $Name)) { return '' }
    if ($Name -match 'RTX 20\d\d') { return 'e' }
    if ($Name -match 'RTX 30\d\d') { if ($Name -match 'Laptop|Mobile|Max-Q|RTX 30[56]0') { return 'e' }; return 'k' }
    return ''
}
# Whether a card this small gets less than the mode asks for.
function Test-NativeModeCut([string]$Mode, [int64]$CardMB) { return $CardMB -gt 0 -and $CardMB -lt $NativeCardSmallMB -and $Mode -in '1', '2', '4', '6', '9' }
# Whether it starts without the generated frames the mode names (is_small in settings\classic.rs). A Radeon has none by itself on any card.
function Test-NativeFgCut([string]$Mode, [int64]$CardMB, [bool]$Radeon = $false) { return -not $Radeon -and $CardMB -gt 0 -and $CardMB -le 8704 -and $Mode -notin '2', '16' }

# ---- Starting its program ---------------------------------------------------------------------------------------

# The folders with lists of the engine's pipelines, a ; between them, for XIAOHU_NATIVE_LISTS: what Classic wrote down on this PC, and
# the list of the package (native\lists), without which a new player has most pipelines compiled in the middle of play. A folder with
# a ; in its own name stands in quotes where there are two, as in Windows' PATH; alone it is taken as it is.
function Get-NativeLists($Place, [string]$Repo) {
    $ours = if ($Repo) { Join-Path $Repo 'native\lists' } else { '' }
    if ($ours -and -not [IO.File]::Exists((ConvertTo-LongPath (Join-Path $ours 'created-pipelines.bin')))) { $ours = '' }
    $classic = if ($Place.ClassicCache) { Join-Path $Place.ClassicCache 'pipelines' } else { '' }
    if ($classic -and $ours -and -not [IO.Directory]::Exists((ConvertTo-LongPath $classic))) { $classic = '' }
    $all = @($classic, $ours | Where-Object { $_ })
    if ($all.Count -lt 2) { return "$all" }
    return (@($all | ForEach-Object { if ($_.Contains(';')) { "`"$_`"" } else { $_ } }) -join ';')
}

# Intel XeSS frame generation needs both libxess_fg.dll and libxell.dll in the same folder.
function Test-NativeXessFgFiles([string]$Dir) {
    if (-not $Dir) { return $false }
    return [IO.File]::Exists((Join-Path $Dir 'libxess_fg.dll')) -and [IO.File]::Exists((Join-Path $Dir 'libxell.dll'))
}

# First folder with Intel's XeSS frame generation files (in the same priority order as Native).
function Get-NativeXessDir([string]$Repo, $Menu = $null) {
    $dirs = @(
        $(if ($Menu) { "$($Menu['XIAOHU_NATIVE_XESS_PATH'])" } else { '' }),
        "$env:XIAOHU_NATIVE_XESS_PATH", "$env:XIAOHU_XESS_PATH", "$env:VICTORY_XESS_PATH",
        $(if ($Repo) { Join-Path $Repo 'xess' } else { '' }),
        $(if ($Repo) { Join-Path $Repo 'target\native\xess' } else { '' }),
        $(if ($Repo) { Join-Path $Repo 'target\native\native\xess' } else { '' })
    )
    foreach ($d in $dirs) { if ($d -and (Test-NativeXessFgFiles $d)) { return $d } }
    return ''
}

# Whether the player has said by name that no pictures are to be generated, in the order Native reads it. (Where only the mode says so,
# or a name from before this row stands in the file, that is not known here: $false.)
function Test-NativeFgOff($Menu, $Place) {
    $own = "$(if ($Menu) { $Menu['XIAOHU_NATIVE_FRAME_GENERATION'] })".Trim(); if (-not $own) { $own = "$env:XIAOHU_NATIVE_FRAME_GENERATION".Trim() }
    if (-not $own) {
        if ($Menu -and @('VICTORY_FRAMEGEN', 'VICTORY_FRAMEGEN_X', 'VICTORY_FSR_FRAMEGEN', 'VICTORY_MVFG', 'VICTORY_VFG_X' | Where-Object { "$($Menu[$_])".Trim() }).Count) { return $false }
        $own = Get-NativeKept 'frame_generation' @('XIAOHU_FRAME_GENERATION', 'VICTORY_MENU_FRAMEGEN', 'VICTORY_FRAME_GENERATION') $Menu $Place
    }
    return $own -in '0', 'off', 'false', 'no'
}

# What holds the game's own frames under 60 a second at Native's next start whatever the card can do; $null where nothing does, or it is not known.
# By 'cap': the player's own limit. By 'screen': where nobody chose one it is the screen's rate by the pictures to each frame, 30 at the least
# (settings\by_screen.rs, limit_for_rule), so frame generation 2x leaves 30 of the game's own at 60 Hz and 50 at 100. $Hz: Get-ScreenHz's, 0 not known.
# $Radeon: as for Test-NativeMakesFrames.
function Get-NativeUnderSixty([string]$Mode, [int]$Hz, [int64]$CardMB, $Menu, $Place, [bool]$Radeon = $false) {
    $n = 0
    $cap = Get-NativeKept 'frame_rate' @('XIAOHU_FRAME_RATE', 'VICTORY_FRAME_RATE', 'VICTORY_FPS_CAP', 'VICTORY_MENU_FPS') $Menu $Place
    if ($cap) { if ([int]::TryParse($cap, [ref]$n) -and $n -ge 10 -and $n -lt 60) { return @{ By = 'cap'; Fps = $n; Hz = $Hz; Times = 0 } }; return $null }
    # (Modes 5 and 6 have no limit, and without an upscaler there are no generated frames.)
    if ($Mode -in '5', '6' -or $Hz -lt 59 -or (Test-NativeFgOff $Menu $Place)) { return $null }
    if ((Get-NativeKept 'upscaler' @('XIAOHU_UPSCALER', 'VICTORY_UPSCALER') $Menu $Place) -in 'off', '0') { return $null }
    if ($Menu -and @('VICTORY_FRAMEGEN', 'VICTORY_FRAMEGEN_X', 'VICTORY_FSR_FRAMEGEN', 'VICTORY_MVFG', 'VICTORY_VFG_X' | Where-Object { "$($Menu[$_])".Trim() }).Count) { return $null }
    if ($Radeon) { $Mode = '2'; $Menu = @{}; $Place = @{ Title = $Place.Title; ClassicIni = '' } }
    $kept = Get-NativeKept 'frame_generation' @('XIAOHU_FRAME_GENERATION', 'VICTORY_MENU_FRAMEGEN', 'VICTORY_FRAME_GENERATION') $Menu $Place
    $times = if ($kept -match '^([2-6])x?$') { [int]$Matches[1] } elseif ($kept) { 2 } elseif ($Mode -in '2', '16' -or (Test-NativeFgCut $Mode $CardMB)) { 1 } else { 2 }
    # (Windows says 59 for 59.94, and 143 for 143.9; 144 is a rate of its own.)
    if ($Hz % 24 -and (($Hz + 1) % 5 -eq 0 -or ($Hz + 1) % 24 -eq 0)) { $Hz++ }
    $fps = [int][Math]::Max(30, [Math]::Floor($Hz / $times))
    if ($times -lt 2 -or $fps -ge 60) { return $null }
    return @{ By = 'screen'; Fps = $fps; Hz = $Hz; Times = $times }
}

# Whether the player has chosen Intel's frame generation by name or by its number (5), as Native reads it: its own switch goes first.
# Not where frame generation is off: then nothing is missing.
function Test-NativeWantsXessFg($Menu, $Place) {
    $own = "$(if ($Menu) { $Menu['XIAOHU_NATIVE_FRAME_GENERATOR'] })".Trim(); if (-not $own) { $own = "$env:XIAOHU_NATIVE_FRAME_GENERATOR".Trim() }
    if (-not $own) { $own = Get-NativeKept 'frame_generator' @('VICTORY_MENU_FG_TYPE', 'XIAOHU_FRAME_GENERATOR', 'VICTORY_FRAME_GENERATOR') $Menu $Place }
    return ($own -in 'xess', '5') -and -not (Test-NativeFgOff $Menu $Place)
}

# How to start $Exe with $Arguments (a command line), without a window, its words read by us. Of the switches of Classic,
# which this window and Windows may have set, it gets none; XIAOHU_NATIVE_* goes on, for tests.
function New-NativeStart([string]$Exe, [string]$Arguments, $Place, [string]$GameDir, [hashtable]$More = @{}, [string]$Repo = '', $Menu = $null) {
    $psi = New-Object Diagnostics.ProcessStartInfo($Exe, $Arguments)
    $psi.WorkingDirectory = Split-Path $Exe -Parent
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.StandardOutputEncoding = New-Object Text.UTF8Encoding($false)
    $psi.StandardErrorEncoding = $psi.StandardOutputEncoding
    $of = $psi.EnvironmentVariables
    # ("Load mods" off is a switch of Classic's; Native has it under a name of its own, for a player who has turned mods or VISE on there.)
    $noMods = @(foreach ($k in 'XIAOHU_NO_MODS', 'VICTORY_NO_MODS') { if ($Menu) { "$($Menu[$k])" }; "$($of[$k])" }) | Where-Object { $_.Trim() -eq '1' }
    $displayPick = @(foreach ($k in 'XIAOHU_NATIVE_DISPLAY', 'XIAOHU_DISPLAY') { if ($Menu) { "$($Menu[$k])" }; "$($of[$k])" }) | ForEach-Object { $_.Trim() } | Where-Object { $_ -match '^[1-9]\d*$' } | Select-Object -First 1
    foreach ($k in @($of.Keys)) { if ($k -match '^(?:XIAOHU|VICTORY|GTA6)_' -and $k -notmatch '^XIAOHU_NATIVE_') { $of.Remove($k) } }
    if ($Menu) { foreach ($k in @($Menu.Keys)) { if ($k -match '^XIAOHU_NATIVE_' -and "$($Menu[$k])") { $of[$k] = "$($Menu[$k])" } } }
    if ($displayPick -and -not "$($of['XIAOHU_NATIVE_DISPLAY'])".Trim()) { $of['XIAOHU_NATIVE_DISPLAY'] = $displayPick }
    foreach ($k in $More.Keys) { $of[$k] = "$($More[$k])" }
    $of['XIAOHU_NATIVE_DATA_DIR'] = $Place.Data
    $of['XIAOHU_NATIVE_CACHE_DIR'] = $Place.Cache
    $of['XIAOHU_NATIVE_HOME'] = $Place.Data
    $of['XIAOHU_HOME'] = $Place.Home
    $of['XIAOHU_DATA_DIR'] = $Place.ClassicData
    $of['XIAOHU_NATIVE_CLASSIC_INI'] = $Place.ClassicIni
    $of['XIAOHU_NATIVE_CLASSIC_LINES'] = $Place.ClassicLines
    if ($GameDir) { $of['XIAOHU_NATIVE_GAME_DIR'] = $GameDir }
    $lists = Get-NativeLists $Place $Repo; if ($lists) { $of['XIAOHU_NATIVE_LISTS'] = $lists }
    if ($Repo) {
        $dlss = Get-DlssDir $Repo; if (Test-DlssFiles $dlss) { $of['XIAOHU_NATIVE_DLSS_PATH'] = $dlss; $of['XIAOHU_NATIVE_STREAMLINE_DIR'] = $dlss }
        # (On a Radeon FSR is all there is, and needs the upscaler's file too: a folder with it goes first. For NVIDIA as it always was.)
        $fsr = if ("$($of['XIAOHU_NATIVE_ANY_CARD'])" -eq '1') { Get-NativeFsrDir $Repo } else { '' }
        if (-not $fsr) { $fsr = Get-FsrDir $Repo; if (-not (Test-FsrFiles $fsr)) { $fsr = '' } }
        if ($fsr) { $of['XIAOHU_NATIVE_FSR_PATH'] = $fsr }
        # Native's XeSS frame generation loads libxess_fg.dll and libxell.dll (not libxess.dll).
        $xess = Get-NativeXessDir $Repo $Menu; if ($xess) { $of['XIAOHU_NATIVE_XESS_PATH'] = $xess }
    }
    $try = Get-NativeTry
    $of.Remove('XIAOHU_NATIVE_TRY')
    if ($try) { foreach ($k in $try.Keys) { $of[$k] = $try[$k] } }
    if ($noMods) { $of['XIAOHU_NATIVE_NO_MODS'] = '1' }
    return $psi
}

function Get-NativeArguments([string]$What, [string]$GameExe = '') {
    switch ($What) {
        'config' { return 'config' }
        'setup' { return "setup `"$GameExe`"" }
        'run' { return "run `"$GameExe`" --execute" }
    }
}

# Whether what `config` printed names exactly our folders.
function Test-NativeAnswer([string]$Text, $Place) {
    foreach ($of in @('data_dir', $Place.Data), @('cache_dir', $Place.Cache)) {
        $m = [regex]::Match("$Text", "(?m)^\s*$($of[0])\s*:\s*(\S.*?)\s*$")
        if (-not $m.Success -or (ConvertTo-PlainPath $m.Groups[1].Value) -ine (ConvertTo-PlainPath $of[1])) { return $false }
    }
    return $true
}

# Why its program could not even be started. What Windows' Smart App Control stops (4551) has nothing to do with the folders.
function Get-NativeBlockedText($Exception) {
    $e = $Exception.GetBaseException()
    if ($e -is [ComponentModel.Win32Exception] -and $e.NativeErrorCode -eq 4551) { return (Get-NativeText 'ask_smartapp') }
    return "$(Get-NativeText 'folder_unsure') $($e.Message)"
}

# Runs `config` and looks at the answer. '' where the folders are ours, else why Native must not start.
function Get-NativeAnswerTrouble($Psi, $Place, [int]$Seconds = 20) {
    $p = $null
    try {
        $p = [Diagnostics.Process]::Start($Psi)
        $out = $p.StandardOutput.ReadToEndAsync(); $err = $p.StandardError.ReadToEndAsync()
        if (-not $p.WaitForExit(1000 * $Seconds)) { Stop-NativeTree $p; return (Get-NativeText 'folder_unsure') }
        [void]$err.Wait(2000)
        if (-not $out.Wait(2000) -or -not (Test-NativeAnswer $out.Result $Place)) { return (Get-NativeText 'folder_unsure') }
        return ''
    } catch { return (Get-NativeBlockedText $_.Exception) }
    finally { if ($p) { $p.Dispose() } }
}

# Ends a program we started ourselves, with what it started: by its number, and only while it is still running.
function Stop-NativeTree($Process) {
    try {
        if (-not $Process -or $Process.HasExited) { return }
        $kill = New-Object Diagnostics.ProcessStartInfo((Join-Path $env:SystemRoot 'System32\taskkill.exe'), "/PID $($Process.Id) /T /F")
        $kill.UseShellExecute = $false; $kill.CreateNoWindow = $true; $kill.RedirectStandardOutput = $true; $kill.RedirectStandardError = $true
        $k = [Diagnostics.Process]::Start($kill)
        [void]$k.StandardOutput.ReadToEndAsync(); [void]$k.StandardError.ReadToEndAsync()
        [void]$k.WaitForExit(5000); $k.Dispose()
        if (-not $Process.HasExited) { $Process.Kill() }
    } catch { }
}

# ---- Intel's frame generation, fetched when the player says yes -------------------------------------------------
#
# Intel XeSS frame generation is Intel's own program: libxess_fg.dll with libxell.dll, under the Intel Simplified Software License,
# whose text is saved beside them. Nothing of it comes with Xiaohu. scripts\get-intel-xess.ps1 fetches Intel's release from Intel's
# page on GitHub, checks it, and puts the files into xess\ here; Native's program itself fetches nothing. By Intel's own guide it
# makes one picture to each frame on a card that is not Intel's, so "2x" is what is said of it everywhere.
#
# No function here knows a window, so that any page can have it behind one button:
#   Get-NativeXessState     what to show: is this card offered it, are the files here, is it chosen, and the words for all three
#   Invoke-NativeXessFetch  fetches the files. It waits for the download: call it on a thread of its own, after the player's yes
#   Set-NativeXessChosen    writes the choice (Intel XeSS, 2x) where Native reads it
# PLAY of today's window uses the first two (Start-NativeXessFetch in launcher-gui.ps1); the row "Frame generator" there writes the choice.
$NativeXessMB = 77

# The kind of card Intel's frame generation is offered to by itself, '' for every other. 'geforce': a card NVIDIA makes no DLSS frame
# generation for (RTX 20 and 30, GTX 16). 'radeon': one from before the RX 9000, where AMD's library has its older frame generation
# alone. 'intel': what it is made for. All of them need shader model 6.4. Another card that could run it (RTX 40 and 50, RX 9000) has
# its maker's own, which makes more pictures or fits the card better: there it can be chosen by hand, and nobody is asked.
function Get-NativeXessKind([string]$Name) {
    if (-not $Name -or -not (Test-ShaderModel64Card $Name)) { return '' }
    if (Test-NvidiaCard $Name) { return $(if (Test-NeedsFsrFiles $Name 'auto') { 'geforce' } else { '' }) }
    if (Test-AmdCard $Name) { return $(if (Test-AmdRdna4Card $Name) { '' } else { 'radeon' }) }
    if (Test-IntelCard $Name) { return 'intel' }
    return ''
}

# What a page shows of it. $Card: the name of the card Native draws with. $Have: its files are here. $Chosen: it is the maker the
# player chose, and frame generation is not off.
# State: ''      the card cannot run it: show nothing
#        'on'    chosen, and the files are here: nothing to do
#        'fetch' chosen, and the files are still to be fetched
#        'offer' not chosen, on a card it is offered to (Kind says which)
#        'can'   not chosen, on a card that could run it and has its maker's own: nothing is offered by itself
# What: the one sentence that says what it is and whose. Ask: the question before a fetch, '' where the files are here. Button: the
# words of the one button, '' where there is nothing to press. MB: how much is fetched.
function Get-NativeXessOffer([string]$Card, [bool]$Have, [bool]$Chosen, [string]$Language = '') {
    $kind = Get-NativeXessKind $Card
    $fits = [bool]($Card -and (Test-ShaderModel64Card $Card))
    $state = if (-not $fits) { '' } elseif ($Chosen -and $Have) { 'on' } elseif ($Chosen) { 'fetch' } elseif ($kind) { 'offer' } else { 'can' }
    return @{
        State = $state; Kind = $kind; Have = $Have; Chosen = $Chosen; MB = $NativeXessMB
        What = (Get-NativeText 'xess_what' @() $Language)
        Ask = $(if ($Have) { '' } else { Get-NativeText 'xess_ask' @($NativeXessMB) $Language })
        Button = $(if ($state -in 'offer', 'fetch') { Get-NativeText 'xess_button' @() $Language } else { '' })
    }
}
# The same, read from this PC: $Menu the lines of victory-settings.txt, $Place Native's folders (Get-NativePlace).
function Get-NativeXessState([string]$Repo, $Menu, $Place, [string]$Card, [string]$Language = '') {
    return (Get-NativeXessOffer $Card ([bool](Get-NativeXessDir $Repo $Menu)) ([bool](Test-NativeWantsXessFg $Menu $Place)) $Language)
}

# What the fetch said when it went wrong, as one word: 'net' nothing came, 'check' what came is not Intel's release as this version
# knows it, 'failed' anything else.
function Get-NativeXessWhy([string]$Said) {
    if ($Said -match 'not the archive|not the file this build|not validly signed|archive is missing') { return 'check' }
    if ($Said -match 'could not get|curl: \(\d+\)|remote name|timed out|connection') { return 'net' }
    return 'failed'
}

# Fetches Intel's files into xess\ of $Repo with scripts\get-intel-xess.ps1, in Windows PowerShell and without a window, and says how
# it went: Ok; Dir; Why: '' or 'script' (the script is not there), 'stopped', 'net', 'check', 'failed' (Get-NativeXessWhy); Said: its
# last words. It returns when the script has ended, or after $Seconds: call it on a thread of its own. $Start: a table whose Stop,
# once true, ends it. Ask the player first: this is the only place that fetches, and it asks nobody.
# $Script and $Shell: for tests.
function Invoke-NativeXessFetch([string]$Repo, $Start = $null, [int]$Seconds = 1800, [string]$Script = '', [string]$Shell = '') {
    $o = @{ Ok = $false; Why = ''; Said = ''; Dir = $(if ($Repo) { Join-Path $Repo 'xess' } else { '' }) }
    if ($Repo -and -not $Script) { $Script = Join-Path $Repo 'scripts\get-intel-xess.ps1' }
    if (-not $Repo -or -not $Script -or -not [IO.File]::Exists($Script)) { $o.Why = 'script'; return $o }
    if (-not $Shell) { $Shell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe' }
    $p = $null
    try {
        $psi = New-Object Diagnostics.ProcessStartInfo($Shell, "-NoProfile -NonInteractive -ExecutionPolicy Bypass -File `"$Script`" -To `"$($o.Dir)`"")
        $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
        $psi.WorkingDirectory = $Repo
        # (Started from PowerShell 7, Windows PowerShell would look for its own commands, Get-FileHash among them, in the wrong place.)
        if ($psi.EnvironmentVariables.ContainsKey('PSModulePath')) { $psi.EnvironmentVariables.Remove('PSModulePath') }
        $p = [Diagnostics.Process]::Start($psi)
        $out = $p.StandardOutput.ReadToEndAsync(); $err = $p.StandardError.ReadToEndAsync()
        $until = [DateTime]::UtcNow.AddSeconds($Seconds)
        while (-not $p.WaitForExit(300)) {
            $stop = [bool]($Start -and $Start.Stop)
            if (-not $stop -and [DateTime]::UtcNow -lt $until) { continue }
            Stop-NativeTree $p
            $o.Why = $(if ($stop) { 'stopped' } else { 'net' })
            return $o
        }
        $p.WaitForExit()
        $outLines = @("$($out.Result)" -split "`r?`n" | ForEach-Object { "$_".Trim() } | Where-Object { $_ })
        $errLines = @("$($err.Result)" -split "`r?`n" | ForEach-Object { "$_".Trim() } | Where-Object { $_ })
        # (What went wrong is the first line of its errors; without any, its last word.)
        $o.Said = [string]$(if ($errLines.Count) { $errLines[0] } elseif ($outLines.Count) { $outLines[$outLines.Count - 1] } else { '' })
        if ($o.Said.Length -gt 300) { $o.Said = $o.Said.Substring(0, 300) }
        if ($p.ExitCode -eq 0 -and (Test-NativeXessFgFiles $o.Dir)) { $o.Ok = $true; return $o }
        # (An answer of nought without the files: something took them away again, a virus scanner for one.)
        $o.Why = $(if ($p.ExitCode -eq 0) { 'failed' } else { Get-NativeXessWhy ((@($errLines) + @($outLines)) -join "`n") })
        return $o
    } catch {
        $o.Why = 'failed'; $o.Said = "$($_.Exception.Message)"
        return $o
    } finally { if ($p) { $p.Dispose() } }
}

# The lines of victory-settings.txt named in $Values (an ordered table) get these values: the last line of a name is changed where it
# stands and earlier ones of it go, a new name goes to the end, as the window's own page does it. Plain UTF-8, CRLF, through a file
# beside it that takes its place whole. Only ever a file of that name.
function Set-NativeSettingsLines([string]$Path, $Values) {
    if ([IO.Path]::GetFileName($Path) -cne 'victory-settings.txt') { throw "refusing to write '$Path': the settings file is named victory-settings.txt" }
    $lines = New-Object System.Collections.Generic.List[string]
    foreach ($l in @(Read-VictorySettingsLines $Path)) { [void]$lines.Add([string]$l) }
    foreach ($name in @($Values.Keys)) {
        $at = @(for ($i = 0; $i -lt $lines.Count; $i++) { if ($lines[$i] -match "^\s*$([regex]::Escape([string]$name))\s*=") { $i } })
        if ($at.Count) {
            $lines[$at[$at.Count - 1]] = "$name=$($Values[$name])"
            for ($k = $at.Count - 2; $k -ge 0; $k--) { $lines.RemoveAt($at[$k]) }
        } else { [void]$lines.Add("$name=$($Values[$name])") }
    }
    $text = if ($lines.Count) { ($lines -join "`r`n") + "`r`n" } else { '' }
    $long = ConvertTo-LongPath $Path
    $tmp = "$long.$PID.tmp"
    try {
        [IO.File]::WriteAllBytes($tmp, (New-Object Text.UTF8Encoding($false)).GetBytes($text))
        if ([IO.File]::Exists($long)) { [IO.File]::Replace($tmp, $long, [NullString]::Value) } else { [IO.File]::Move($tmp, $long) }
    } finally { if ([IO.File]::Exists($tmp)) { [IO.File]::Delete($tmp) } }
}

# Writes the choice where Native reads it: Intel XeSS as the maker, and two pictures to a frame where frame generation is off or
# nobody chose a number (a number the player chose stays: on a card that is not Intel's it makes one picture whatever is asked).
# $SettingsFile: victory-settings.txt. Native's own settings.ini, which F1 writes, goes before that file: a line there that says
# otherwise is changed too, and nothing else in it. $true where Native then reads XeSS as chosen. A page that keeps the lines of
# victory-settings.txt in memory reads them again after this.
function Set-NativeXessChosen([string]$SettingsFile, $Place) {
    $off = '0', 'off', 'false', 'no'
    $menu = Read-VictorySettingsMap $SettingsFile
    $set = New-Object System.Collections.Specialized.OrderedDictionary
    $set['VICTORY_MENU_FG_TYPE'] = 'xess'
    # (Native's own switch goes before every other line: one that names another maker would keep that one.)
    $own = "$($menu['XIAOHU_NATIVE_FRAME_GENERATOR'])".Trim()
    if ($own -and $own -notin 'xess', '5') { $set['XIAOHU_NATIVE_FRAME_GENERATOR'] = 'xess' }
    $numbered = $false
    foreach ($n in 'XIAOHU_NATIVE_FRAME_GENERATION', 'XIAOHU_FRAME_GENERATION', 'VICTORY_FRAME_GENERATION') {
        $v = "$($menu[$n])".Trim()
        if ($v -in $off) { $set[$n] = '2x' } elseif ($v -and $v -ne 'default') { $numbered = $true }
    }
    # (The row's own line: written where it says off or nothing, and no other line has a number.)
    $row = "$($menu['VICTORY_MENU_FRAMEGEN'])".Trim()
    if ($row -in $off -or (-not $numbered -and $row -in '', 'default')) { $set['VICTORY_MENU_FRAMEGEN'] = '2' }
    $kept = Read-NativeKeptRows $Place
    $ini = @{}
    if ($kept.Ini.ContainsKey('frame_generator') -and $kept.Ini['frame_generator'] -notin 'xess', '5') { $ini['frame_generator'] = 'xess' }
    if ($kept.Ini.ContainsKey('frame_generation') -and $kept.Ini['frame_generation'] -in $off) { $ini['frame_generation'] = '2x' }
    if ($ini.Count) { [void](Set-NativeIniKeyValues $kept.IniPath $ini $Place) }
    Set-NativeSettingsLines $SettingsFile $set
    return [bool](Test-NativeWantsXessFg (Read-VictorySettingsMap $SettingsFile) $Place)
}

# ---- Tune my PC, begun from the launcher (the page "Before you play") -------------------------------------------
# Native's "Tune my PC" measures in the game itself, so it needs a start of it: the game makes a copy of the saves, begins anew into the
# measuring, comes back with the set on and shows its card. These ask for that and say what came of it, without a window:
#   Get-NativeTuneState   can it run here (is there a save, does this Native know of it), is it asked for, when it last ran, what came of it
#   Start-NativeTune      what the next start of Native needs to begin with it: the page calls it, then today's Start-NativeGame
#   Stop-NativeTune       takes that back ("Just play")
# Start-NativeTune writes no file: it sets a variable of this process, which New-NativeStart hands on as it hands on every variable of
# Native's. Its value ends in a stamp, and Native takes one stamp up once: the starts after it play, also from a launcher that stays open.
$NativeTuneVar = 'XIAOHU_NATIVE_TUNE_AT_START'
# (As the game says it before it begins: scene\bench\tune.rs, `minutes`.)
$NativeTuneMinutes = 5

# The goals to offer: 60, the screen's rate where it is over 60, and 40 for the best picture. (As F1 in the game has them.)
function Get-NativeTuneGoals([int]$Hz = 0) { return @(60; if ($Hz -ge 61 -and $Hz -le 500) { $Hz }; 40) }

# The lines "key = value" of Native's tune-state.txt. Empty where there is none, or it cannot be read.
function Read-NativeTuneFile([string]$Path) {
    $o = @{}
    try {
        if (-not [IO.File]::Exists($Path)) { return $o }
        foreach ($line in [IO.File]::ReadAllLines($Path)) { $at = $line.IndexOf('='); if ($at -gt 0) { $o[$line.Substring(0, $at).Trim()] = $line.Substring($at + 1).Trim() } }
    } catch { }
    return $o
}

# Whether the Native in $Repo knows of a tune at its start: its program names the variable. (One from before would play without a word.)
# Read once for each file as it is.
$script:NativeTuneBuilt = @{}
function Test-NativeTuneBuilt([string]$Repo) {
    $exe = Get-NativeExe $Repo
    if (-not $exe) { return $false }
    $dll = Join-Path (Split-Path $exe -Parent) 'native\xiaohu_native.dll'
    try {
        if (-not [IO.File]::Exists($dll)) { return $false }
        $key = "$dll|$([IO.File]::GetLastWriteTimeUtc($dll).Ticks)"
        if (-not $script:NativeTuneBuilt.ContainsKey($key)) {
            $script:NativeTuneBuilt[$key] = [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes($dll)).Contains($NativeTuneVar)
        }
        return [bool]$script:NativeTuneBuilt[$key]
    } catch { return $false }
}

# What the last run came to, in words: from the lines of tune-state.txt. '' where it never ran.
function Get-NativeTuneSaid([hashtable]$State, [string]$Language = '') {
    $result = "$($State['result'])"
    if (-not $result) { return '' }
    $first = { param($text) ("$text".Trim() -split '\s+')[0] }
    $with = @("$($State['goal'])", (& $first $State['before']), (& $first $State['after']))
    $key = switch ($result) {
        'reached' { 'tune_r_reached' } 'already' { 'tune_r_already' } 'offered' { 'tune_r_offered' } 'nearest' { 'tune_r_nearest' }
        'nothing' { 'tune_r_nothing' } 'processor' { 'tune_r_processor' } 'held' { 'tune_r_held' } 'back' { 'tune_r_back' } 'no-save' { 'tune_no_save' }
        default { 'tune_r_cut' }
    }
    $said = Get-NativeText $key $with $Language
    # (When: as the game wrote it, "2027-01-01 08-30-00". The day and the time without the seconds, the same in every language.)
    $when = if ("$($State['when'])" -match '^(\d{4}-\d{2}-\d{2}) (\d{2})-(\d{2})') { "$($Matches[1]) $($Matches[2]):$($Matches[3])" } else { '' }
    if ($result -eq 'no-save') { return $said }
    $said = if ($when) { Get-NativeText 'tune_last' @($when, $said) $Language } else { $said }
    if ("$($State['rough'])" -eq '1' -and $result -notin 'cut', 'back', 'failed') { $said = "$said $(Get-NativeText 'tune_rough' @() $Language)" }
    return $said
}

# What the page shows. CanRun: the big button may ask for it. Why: words where it may not. HasSave: there is a saved game to measure in.
# Built: this Native knows of it. Asked: a start that tunes is asked for and not taken up yet (its goal in AskedFps). Last: when it last
# ran ($null: never). Result: the game's word for what came of it. Said: that in words. Next: words for "the next start tunes".
# $Hz: the screen's rate, for the goals. Only reads.
function Get-NativeTuneState([string]$Repo, $Place, [int]$Hz = 0, [string]$Language = '') {
    $o = @{ CanRun = $false; Why = ''; HasSave = $false; Built = $false; Asked = $false; AskedFps = 0; Last = $null; Result = ''; Said = ''; Next = ''
        Goals = @(Get-NativeTuneGoals $Hz); Minutes = $NativeTuneMinutes; What = (Get-NativeText 'tune_what' @($NativeTuneMinutes) $Language) }
    if (-not $Place -or $Place.Trouble -or -not $Place.Title) { $o.Why = Get-NativeText 'tune_not_here' @() $Language; return $o }
    $state = Read-NativeTuneFile (Join-Path $Place.Title 'tune-state.txt')
    $o.Result = "$($state['result'])"
    $o.Said = Get-NativeTuneSaid $state $Language
    if (-not $o.Said) { $o.Said = Get-NativeText 'tune_never' @() $Language }
    if ("$($state['when'])" -match '^(\d{4})-(\d{2})-(\d{2}) (\d{2})-(\d{2})-(\d{2})$') {
        try { $o.Last = New-Object DateTime ([int]$Matches[1]), ([int]$Matches[2]), ([int]$Matches[3]), ([int]$Matches[4]), ([int]$Matches[5]), ([int]$Matches[6]) } catch { }
    }
    $o.Built = Test-NativeTuneBuilt $Repo
    $o.HasSave = [bool](Test-FileInside (Join-Path $Place.Title 'saves'))
    # (What this launcher asked for and the game has not taken up: its stamp is not the one the game wrote down.)
    $asked = "$([Environment]::GetEnvironmentVariable($NativeTuneVar))".Trim() -split '\s+'
    if ($asked.Count -ge 3 -and $asked[0] -match '^\d+$' -and $asked[2] -cne "$($state['asked'])") {
        $o.Asked = $true; $o.AskedFps = [int]$asked[0]; $o.Next = Get-NativeText 'tune_next' @($asked[0]) $Language
    }
    if (-not $o.Built) { $o.Why = Get-NativeText 'tune_old' @() $Language }
    elseif (-not $o.HasSave) { $o.Why = Get-NativeText 'tune_no_save' @() $Language }
    else { $o.CanRun = $true }
    return $o
}

# The next start of Native from this launcher begins with the tune for $Fps frames a second; $Hand: what the player chose themselves may be
# lowered too. Gives what it set ('' for a goal the game does not take). Then: today's Start-NativeGame.
function Start-NativeTune([int]$Fps, [bool]$Hand = $false) {
    if ($Fps -lt 20 -or $Fps -gt 500) { return '' }
    $value = "$Fps $([int]$Hand) $([DateTime]::UtcNow.Ticks.ToString('x'))"
    [Environment]::SetEnvironmentVariable($NativeTuneVar, $value)
    return $value
}

# No start of this launcher tunes any more.
function Stop-NativeTune { [Environment]::SetEnvironmentVariable($NativeTuneVar, $null) }

# Since when the game has its window without a break after a tune that is done ($null: not yet, or it has none just now).
function Get-TunePlayedSince($Since, [bool]$Done, [bool]$Window, [datetime]$Now) {
    if (-not $Done -or -not $Window) { return $null }
    if ($Since) { return $Since }
    return $Now
}

# ---- The first setup --------------------------------------------------------------------------------------------

function Format-NativeGB([int64]$MB) { return ([Math]::Max(0, $MB) / 1024).ToString('0.#', [Globalization.CultureInfo]::InvariantCulture) }

# The bytes in a folder, in MB.
function Get-FolderMB([string]$Dir) {
    $sum = [int64]0
    try { foreach ($f in [IO.Directory]::EnumerateFiles((ConvertTo-LongPath $Dir), '*', [IO.SearchOption]::AllDirectories)) { $sum += (New-Object IO.FileInfo($f)).Length } } catch { }
    return [int64][Math]::Floor($sum / 1MB)
}

# What the note that all pipelines were made is of: 'card' is another card or driver, whose own program makes them all again; 'build' is
# another version of Native, which looks through them in seconds and makes what changed; '' is neither. The note itself says it only as a hash,
# so what the PC was like at each look is kept beside it (prepared.seen: the note it knows, what that was made with, the last look). A new note
# was made with what the last look saw: the setup comes right behind it. $Card: the card with its driver; '' (nobody asked): only the build is
# compared, and nothing is written.
function Test-NativePreparedOld([string]$Made, [string]$Card = '') {
    try {
        $file = ConvertTo-LongPath (Join-Path $Made 'prepared.seen')
        $note = ConvertTo-LongPath (Join-Path $Made 'prepared.txt')
        $dll = New-Object IO.FileInfo((ConvertTo-LongPath (Join-Path $Made 'xiaohu_native.dll')))
        $now = @($(if ($dll.Exists) { "$($dll.Length) $($dll.LastWriteTimeUtc.Ticks)" } else { '' }), ($Card -replace '[\r\n|]', ' ').Trim())
        $text = if ([IO.File]::Exists($note)) { ([IO.File]::ReadAllText($note) -replace '\s+', ' ').Trim() } else { '' }
        $was = if ([IO.File]::Exists($file)) { [IO.File]::ReadAllText($file) } else { '' }
        $seen = @($was -split "`n" | ForEach-Object { $_.Trim() }) + '', '', ''
        $of = $seen[1]; $last = $seen[2]
        if ($text -and $text -cne $seen[0]) { $of = $last }
        $old = ''
        if ($text -and $of) {
            $with = @($of -split '\|', 2) + ''
            $old = if ($now[1] -and $with[1] -and $with[1] -cne $now[1]) { 'card' } elseif ($now[0] -and $with[0] -and $with[0] -cne $now[0]) { 'build' } else { '' }
        }
        if ($now[1]) {
            $is = $now -join '|'
            $say = @($text, $(if (-not $text) { '' } elseif ($of) { $of } else { $is }), $is) -join "`n"
            if ($say -cne $was) { try { [IO.File]::WriteAllText($file, $say) } catch { } }
        }
        return $old
    } catch { return '' }
}

# What is still to be made, and the room it takes. $FreeMB: drive -> free MB, in place of asking Windows (tests).
# Pack, Pipelines: whether they are there; NeedMB: all of it; Short: the first drive with too little ($null: none).
# $Card: the card with its driver, where it is known (Test-NativePreparedOld). Look: another version of Native only looks through what is there.
function Get-NativeSetup([string]$Exe, $Place, [hashtable]$FreeMB = $null, [string]$Card = '') {
    $made = Join-Path (Split-Path $Exe -Parent) 'native'
    # (Without the note of what it was made from its program makes it again, unless somebody put it there by hand.)
    $pack = Join-Path $made 'render.pack'
    $o = @{ Pack = (Test-Path -LiteralPath $pack -PathType Leaf) -and -not (Test-Path -LiteralPath "$pack.damaged") -and ((Test-Path -LiteralPath "$pack.from") -or (Test-Path -LiteralPath "$pack.by-hand")); NeedMB = [int64]0; Short = $null }
    # (As its own program asks: the note that all were made, and both files with more in them than the 64 bytes they begin with.)
    $has = Get-FolderMB (Join-Path $Place.Cache 'pipelines\pc')
    $o.Pipelines = [IO.File]::Exists((ConvertTo-LongPath (Join-Path $made 'prepared.txt')))
    foreach ($f in 'pipelines.bin', 'pipelines.list') { $f = New-Object IO.FileInfo((ConvertTo-LongPath (Join-Path $Place.Cache "pipelines\pc\$f"))); if (-not $f.Exists -or $f.Length -le 64) { $o.Pipelines = $false } }
    $old = Test-NativePreparedOld $made $Card
    # (Four updates on two players' PCs made 1 to 24 pipelines of 116,000 each, in 4 to 7 seconds. Asked for all the room of a first setup, who had
    # played until the update with 9 GB free could not start any more. A new shader pack asks for its own room itself.)
    $o.Look = $o.Pipelines -and $old -eq 'build'
    if ($old) { $o.Pipelines = $false }
    # What NVIDIA's driver and Windows put on their own drive meanwhile. (All of it once more where everything is made again.)
    $o.DriverMB = if ($o.Pipelines -or $o.Look) { [int64]1024 } elseif ($old) { [int64]$NativeDriverStoreMB } else { [Math]::Max([int64]1024, $NativeDriverStoreMB - $has) }
    $needs = [ordered]@{}
    $add = { param($path, $mb) $d = Get-DriveRootFromPath $path; if (-not $d) { $d = ConvertTo-PlainPath $path }; $needs[$d] = [int64]$needs[$d] + [int64]$mb }
    # (What an earlier try has made already takes its place already.)
    if (-not $o.Pack) { & $add $Exe ([Math]::Max(1024, $NativePackMB - (Get-FolderMB (Join-Path $made 'making')))) }
    if (-not $o.Pipelines -and -not $o.Look) { & $add $Place.Cache ([Math]::Max($NativeLeaveMB, $NativePipelinesMB - $has)) }
    $o.Needs = $needs
    foreach ($d in $needs.Keys) {
        $o.NeedMB += $needs[$d]
        $free = if ($FreeMB) { if ($FreeMB.ContainsKey($d)) { [int64]$FreeMB[$d] } else { [int64]-1 } } else { Get-FreeDriveMB (Get-DriveRootFromPath $d) }
        if ($free -ge 0 -and $free -lt $needs[$d] -and -not $o.Short) { $o.Short = @{ Drive = $d; NeedMB = $needs[$d]; FreeMB = $free } }
    }
    return $o
}

# Whether the game program and shader pack are ready and only compiled pipelines are missing (or setup is already compiling pipelines, e.g. after toggling an F1 shader row or updating without prepared.seen), so the player may choose to start all the same.
function Test-NativeCanSkipPrepare([string]$Exe, $Place, [hashtable]$State = $null) {
    if (-not $Exe -or -not $Place -or $Place.Trouble) { return $false }
    $made = Join-Path (Split-Path $Exe -Parent) 'native'
    if (-not [IO.File]::Exists((ConvertTo-LongPath (Join-Path $made $NativeGameProgram)))) { return $false }
    $s = Get-NativeSetup $Exe $Place
    return [bool]($s.Pack -and (-not $s.Pipelines -or ($State -and "$($State.Label)" -match 'build|pipeline')))
}

# A line of `setup`: Kind step (Step, Of, Label, Done, Total), done, failed (Why), note (Key: what to say), or $null for any other.
function ConvertFrom-NativeLine([string]$Line) {
    $t = "$Line".Trim()
    if ($t -match '^step (\d{1,4}) (\d{1,4}) (\S+) (\d{1,18}) (\d{1,18})(?: \d+ \d+)?$') {
        return @{ Kind = 'step'; Step = [int]$Matches[1]; Of = [int]$Matches[2]; Label = $Matches[3]; Done = [int64]$Matches[4]; Total = [int64]$Matches[5] }
    }
    if ($t -eq 'steps done') { return @{ Kind = 'done' } }
    if ($t -match '^failed: (.*)$') { return @{ Kind = 'failed'; Why = $Matches[1].Trim() } }
    if ($t -match '^native\s+a pipeline takes this driver too long') { return @{ Kind = 'note'; Key = 'step_waiting' } }
    if ($t -match '^native\s+the program that makes the pipelines crashed.+; it goes on$') { return @{ Kind = 'note'; Key = 'step_restarted' } }
    if ($t -match '^native\s+the program that makes the shaders crashed.+; it goes on$') { return @{ Kind = 'note'; Key = 'step_again' } }
    return $null
}

# How far the setup is, for the window. $State is kept by the caller between the lines; $Now: tests.
function New-NativeProgress { return @{ Step = 0; Of = 0; Label = ''; Percent = 0.0; Since = $null; From = [int64]0; LastDone = [int64]-1; LastMoved = $null; Note = ''; Stalled = $false; Why = ''; Done = $false; Minutes = -1; Tail = (New-Object System.Collections.Queue) } }
function Add-NativeLine([hashtable]$State, [string]$Line, [datetime]$Now = (Get-Date)) {
    $l = ConvertFrom-NativeLine $Line
    if ($null -eq $l) {
        if ("$Line".Trim()) { $State.Tail.Enqueue("$Line".Trim()); while ($State.Tail.Count -gt 40) { [void]$State.Tail.Dequeue() } }
        return
    }
    if ($l.Kind -eq 'done') { $State.Done = $true; $State.Percent = 100.0; $State.Note = ''; $State.Stalled = $false; return }
    if ($l.Kind -eq 'failed') { $State.Why = $l.Why; return }
    if ($l.Kind -eq 'note') {
        $State.Note = $l.Key; $State.Minutes = -1
        $State.Tail.Enqueue("$Line".Trim()); while ($State.Tail.Count -gt 40) { [void]$State.Tail.Dequeue() }
        return
    }
    if ($l.Step -ne $State.Step -or $l.Label -cne $State.Label) {
        $State.Step = $l.Step; $State.Label = $l.Label; $State.Percent = 0.0; $State.Since = $Now; $State.From = $l.Done; $State.LastDone = $l.Done; $State.LastMoved = $Now; $State.Note = ''; $State.Stalled = $false; $State.Minutes = -1
    }
    $State.Of = [Math]::Max($l.Of, $l.Step)
    if ($l.Total -le 0) { return }
    $State.Percent = [Math]::Max([double]$State.Percent, [Math]::Min(100.0, 100.0 * $l.Done / $l.Total))
    if ($l.Done -gt $State.LastDone) {
        $State.LastDone = $l.Done; $State.LastMoved = $Now; $State.Stalled = $false; $State.Note = ''
        $gone = ($Now - $State.Since).TotalSeconds; $did = $l.Done - $State.From
        # (The first seconds say nothing of the rest.)
        if ($gone -ge 20 -and $did -gt 0) { $State.Minutes = [int][Math]::Ceiling($gone * ($l.Total - $l.Done) / $did / 60) }
    } else {
        Update-NativeProgressClock $State $Now
    }
}
function Update-NativeProgressClock([hashtable]$State, [datetime]$Now = (Get-Date)) {
    if ($State.Done -or $State.Label -notmatch 'build|pipeline' -or -not $State.LastMoved -or $State.Percent -ge 100.0) { return }
    if (($Now - $State.LastMoved).TotalSeconds -ge 60) { $State.Stalled = $true }
}
function Get-NativeProgressText([hashtable]$State, [string]$Language = '') {
    $about = if ($State.Note) { Get-NativeText $State.Note @() $Language } elseif ($State.Stalled) { Get-NativeText 'step_waiting' @() $Language } else { Get-NativeText 'prepare_about' @() $Language }
    if (-not $State.Step) { return @{ What = (Get-NativeText 'step_check' @() $Language); How = ''; About = $about } }
    $what = Get-NativeText $(if ($State.Label -match 'build|pipeline') { 'step_pipelines' } else { 'step_programs' }) @() $Language
    $how = Get-NativeText 'progress' @([int][Math]::Floor($State.Percent), $State.Step, $State.Of) $Language
    if ($State.Minutes -gt 0 -and -not $State.Stalled -and -not $State.Note) { $how = "$how, $(Get-NativeText 'left' @($State.Minutes) $Language)" }
    return @{ What = $what; How = $how; About = $about }
}

# What the end of `setup` means: go (start the game), stopped, or failed with Why.
function Resolve-NativeSetupEnd([int]$Code, [hashtable]$State, [bool]$Stopped) {
    if ($Stopped) { return @{ Action = 'stopped'; Why = '' } }
    if ($Code -eq 0) { return @{ Action = 'go'; Why = '' } }
    $said = @($State.Tail) -join "`n"
    # A program that has no such command prepares by itself when it is started.
    if (-not $State.Step -and -not $State.Why -and $said -match "unrecognized subcommand|unknown command|invalid subcommand") { return @{ Action = 'go'; Why = '' } }
    return @{ Action = 'failed'; Why = $(if ($State.Why) { $State.Why } else { Get-LastNativeWords $State.Tail }) }
}
# The last words of a program, without colours and what its own command line says of its usage.
function Get-LastNativeWords($Lines) {
    $l = @($Lines | ForEach-Object { ("$_" -replace '\x1b\[[0-9;]*[A-Za-z]', '').Trim() } | Where-Object { $_ -and $_ -notmatch '^(?:For more information|Usage:|\[|log\s{2,}|folders\s{2,})' })
    if (-not $l.Count) { return '' }
    $t = $l[$l.Count - 1] -replace '^(?:Error|error):\s*', ''
    if ($t.Length -gt 400) { $t = "$($t.Substring(0, 397))..." }
    return $t
}

# ---- Whether this PC can run it ---------------------------------------------------------------------------------
# Read-NativePc looks (beside the window: it takes a second or two), Test-NativePc decides from what was read alone. What stops
# a start is found before a save is copied or a shader made; what only may go wrong is asked in one question.

$NativeCardMinMB = 5500          # the smallest cards it is for have 6 GB, of which Windows shows a little less
$NativeCardSmallMB = 9700        # below this: Series S at 1080p, whatever the mode asks for
$NativeCardRaysMB = 11200        # below this: no ray tracing that nobody chose (an RTX 50 has it on by itself)
$NativeDriverMin = '535.00'      # the first with what the program asks of Direct3D 12 on every card it is for
$NativeWindowsMin = 19041        # Windows 10, version 2004
$NativeCommitMinMB = 28672       # memory and page file together; the game alone takes some 27 GB at a load
$NativeCommitWantMB = 32768
$NativeDriverStoreMB = 5120      # NVIDIA's and Windows' own files while the pipelines are made, on the drive of LOCALAPPDATA
$NativeLeaveMB = 4608            # what its own program wants free there at the least while pipelines are missing
$NativeGameBytes = 120181760     # the build of the game it is made for (title::BUILD): its size, and its SHA-256
$NativeGameSha256 = 'E95020B2FA4A721DB3DF59FDECF75621730AC559D8835252F6C3B658D5A08993'

# What of the package is not there (a virus scanner puts programs away without asking).
function Get-NativeMissingFiles([string]$Repo) {
    $at = Join-Path $Repo 'target\native'
    $miss = @(foreach ($f in 'xiaohu-native.exe', 'native\xiaohu_native.dll', 'native\xiaohu-native-maker.exe') { if (-not [IO.File]::Exists("$at\$f")) { [IO.Path]::GetFileName($f) } })
    if (-not @("$at\native\D3D12", "$at\D3D12", (Join-Path $Repo 'target\release\D3D12') | Where-Object { [IO.File]::Exists("$_\D3D12Core.dll") }).Count) { $miss += 'D3D12Core.dll' }
    return $miss
}

# A GeForce, Quadro or TITAN from before the GTX 16 and RTX, which have no mesh shaders.
function Test-NativeOldCard([string]$Name) {
    return [bool]($Name -match '\bGTX\s*(?:10\d{2}|[4-9]\d{2})|\bGT\s*\d|\bMX\s*[1-4]\d{2}\b|\bQuadro\s+(?:[PMK]\d|GP|GV)|\bTITAN\s+(?:X|V|Z)|\bTesla\s+[PMK]')
}

# Whether a GPU adapter name is known to support Direct3D 12 Shader Model 6.4+ (required by XeSS frame generation):
# NVIDIA Turing+ (GTX 16 / RTX), AMD RDNA 1+ (RX 5000/6000/7000/9000, RDNA iGPUs), Intel Gen12+ (Arc / Iris Xe / UHD 7xx).
function Test-ShaderModel64Card([string]$Name) {
    if (-not $Name) { return $false }
    if (Test-NvidiaCard $Name) { return -not (Test-NativeOldCard $Name) }
    if (Test-AmdCard $Name) {
        if ($Name -match '\bRX\s*[45]\d{2}\b|\bVega\b|\bRadeon\s+(?:HD|R[579]|VII)\b|\bWX\s*\d{4}\b') { return $false }
        return [bool]($Name -match '\bRX\s*[5679]\d{3}|\bPRO\s+(?:W[567]\d{3}|R9\d{3})|\bRadeon\s+(?:6[68]0M|7[468]0M|8[89]0M)\b|\bAMD\s+Custom\s+GPU\b')
    }
    if ((Get-Command Test-IntelCard -ErrorAction SilentlyContinue) -and (Test-IntelCard $Name)) {
        return [bool]($Name -match '\bArc\b|\bIris\s*(?:\(R\)\s*)?Xe\b|\bUHD\s+Graphics\s+7\d{2}\b')
    }
    return $false
}

# The Radeon families Native is open for, by the first digit of their number: RX 6000, 7000 and 9000 with their PRO cards. The one place
# for it: a family taken out is shut again, and told so (pc_new_radeon).
$NativeRadeonSeries = @('6', '7', '9')
# Those of them a player's report has shown to run (RX 6700 XT, RX 9060 XT). The others are told that nobody has tried it there.
$NativeRadeonTried = @('6', '9')
# And those a new player begins on with the larger values of Get-StartVisualPlan. The others begin as before: that it ran says little of how fast.
$NativeRadeonLarge = @('6')
function Get-NativeRadeonFamilies { return (@($NativeRadeonSeries | ForEach-Object { "Radeon RX ${_}000" }) -join ', ') }
# The digit of its family: RX 6000, PRO W6000; RX 7000, PRO W7000; RX 9000, (AI) PRO R9000. '' for any other.
function Get-NativeRadeonDigit([string]$Name) { return $(if ($Name -match '\b(?:RX\s*|Pro\s+[WR])(\d)\d{3}(?!\d)') { $Matches[1] } else { '' }) }
# What a card is to Native on a Radeon: open; new (it could, and nobody has tried it); old (no mesh shaders); '' for any other card, and for
# the graphics unit in a processor.
function Get-NativeRadeonKind([string]$Name) {
    if (-not (Test-AmdCard $Name)) { return '' }
    if (Test-NativeOldRadeon $Name) { return 'old' }
    if (Test-IntegratedCard $Name) { return '' }
    $digit = Get-NativeRadeonDigit $Name
    if ($digit -and $NativeRadeonSeries -contains $digit) { return 'open' }
    return $(if ($digit -in '6', '7', '8', '9') { 'new' } else { '' })
}
function Test-NativeRadeonCareful([string]$Name) { return ((Get-NativeRadeonKind $Name) -eq 'open' -and $NativeRadeonLarge -notcontains (Get-NativeRadeonDigit $Name)) }
function Test-NativeRadeonUntried([string]$Name) { return ((Get-NativeRadeonKind $Name) -eq 'open' -and $NativeRadeonTried -notcontains (Get-NativeRadeonDigit $Name)) }
# Radeon: whether this PC plays Native with one: it is open for that card, and there is no NVIDIA card Native can use (else all goes as
# without a Radeon). AnyCard is on then, as Native's program needs it to be told.
function Complete-NativePc($Pc) {
    $usable = @($Pc.Cards | Where-Object { (Test-NvidiaCard $_.Name) -and -not (Test-NativeOldCard $_.Name) -and ($_.MB -le 0 -or $_.MB -ge $NativeCardMinMB) }).Count
    $Pc.Radeon = -not $Pc.AnyCard -and -not $usable -and @($Pc.Cards | Where-Object { (Get-NativeRadeonKind $_.Name) -eq 'open' }).Count -gt 0
    if ($Pc.Radeon) { $Pc.AnyCard = $true }
    return $Pc
}
# A Radeon from before the RX 6000, which has none either: RX 400, 500, Vega and 5000, Radeon VII, R5 to R9, HD, and the Pro cards of
# their time. The number has to stand alone: an RX 6500 is none of them.
function Test-NativeOldRadeon([string]$Name) {
    return [bool]($Name -match '\bRadeon\b(?:\s*\(TM\))?\s+(?:RX\s+Vega\b|Vega\b|VII\b|RX\s*(?:[45]\d{2}X?|5[3-7]\d{2}(?:M|S|XT)?)\b|R[579]\b|HD\s*\d|Pro\s+(?:VII\b|Vega\b|WX\b|W5\d{3}|5\d{3}|4\d{2}\b|5\d{2}X?\b|Duo\b))')
}
# The folder with AMD's files for FSR that Native is handed: Classic's places for them, but only one with what Native needs (the loader
# and the upscaler; all three go first). '' for none.
function Test-NativeFsrDir([string]$Dir) {
    foreach ($f in 'loader', 'upscaler') { if (-not $Dir -or -not [IO.File]::Exists((ConvertTo-LongPath (Join-Path $Dir "amd_fidelityfx_$($f)_dx12.dll")))) { return $false } }
    return $true
}
function Get-NativeFsrDir([string]$Repo) {
    $all = @((Get-FsrDir $Repo -IncludeUpscaler), (Join-Path $Repo 'amd-sdk\FidelityFX\bin'), (Join-Path $Repo 'bin\fsr')) + @(Get-SdkHomes | ForEach-Object { Join-Path $_ 'amd-fidelityfx' })
    foreach ($d in $all) { if (Test-NativeFsrDir $d) { return $d } }
    return ''
}
# Whether they are anywhere Native looks: there, and in fsr beside it.
function Test-NativeFsr([string]$Repo, $Menu) {
    if (Get-NativeFsrDir $Repo) { return $true }
    $native = Join-Path $Repo 'target\native'
    foreach ($d in $(if ($Menu) { $Menu['XIAOHU_NATIVE_FSR_PATH'] }), $env:XIAOHU_NATIVE_FSR_PATH, "$native\native\fsr", "$native\fsr") { if (Test-NativeFsrDir $d) { return $true } }
    return $false
}

# Every card of this PC: Name, MB, Driver.
function Get-NativeCards {
    $names = @(Get-CimInstance Win32_VideoController -OperationTimeoutSec 5 -ErrorAction SilentlyContinue | ForEach-Object { "$($_.Name)".Trim() } | Where-Object { $_ -and -not (Test-VirtualCard $_) } | Select-Object -Unique)
    return @(foreach ($n in $names) { $c = Get-SelectedCard $n; if ($c -and $c.Name) { @{ Name = $c.Name; MB = [int64]$c.DedicatedMB; Driver = $c.DriverVersion } } })
}

# Whether the game's files are really on this PC: ok, missing, incomplete, cloud (a cloud folder shows them and has not fetched
# them; reading one would download it in the middle of the setup). Name: the file. Only names and sizes are looked at.
function Get-NativeGameFiles([string]$GameDir) {
    $ge = Get-GameExeHealth $GameDir
    if ($ge.State -ne 'ok') { return @{ State = $ge.State; Name = 'game_scarlett_master.exe' } }
    try {
        $dir = New-Object IO.DirectoryInfo((ConvertTo-LongPath $GameDir 240))
        $all = @($dir.GetFiles('*.rpf')) + @($dir.GetDirectories() | Where-Object { $_.Name -in 'data', 'pack' } | ForEach-Object { $_.GetFiles('*.rpf', [IO.SearchOption]::AllDirectories) })
        foreach ($f in $all) { if (([int64]$f.Attributes -band 0x441000) -ne 0) { return @{ State = 'cloud'; Name = $f.Name } } }
        $sh = @($all | Where-Object { $_.Name -eq 'shaders.rpf' })[0]
        # (A symbolic link has no length of its own.)
        if (-not $sh -or ($sh.Length -eq 0 -and -not ($sh.Attributes -band [IO.FileAttributes]::ReparsePoint))) { return @{ State = 'incomplete'; Name = 'shaders.rpf' } }
    } catch { }
    return @{ State = 'ok'; Name = '' }
}

# scripts\cpu-check.ps1, asked in a process of its own: 'no' (the processor has no AVX2), 'ok', or '' where no answer came in time.
function Get-NativeCpuAnswer([string]$File, [int]$Seconds = 20) {
    $p = $null
    try {
        $psi = New-Object Diagnostics.ProcessStartInfo((Get-Process -Id $PID).Path, "-NoProfile -ExecutionPolicy Bypass -File `"$File`"")
        $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
        $p = [Diagnostics.Process]::Start($psi)
        [void]$p.StandardOutput.ReadToEndAsync(); [void]$p.StandardError.ReadToEndAsync()
        if (-not $p.WaitForExit(1000 * $Seconds)) { Stop-NativeTree $p; return '' }
        return $(if ($p.ExitCode -eq 3) { 'no' } else { 'ok' })
    } catch { return '' }
    finally { if ($p) { $p.Dispose() } }
}

# Whether NVIDIA's DLSS file is where Native's own program looks: the folder it is handed, and dlss beside it.
function Test-NativeDlssFiles([string]$Repo, $Menu = $null) {
    $native = Join-Path $Repo 'target\native'
    $dirs = @($(if ($Menu) { $Menu['XIAOHU_NATIVE_DLSS_PATH'] }), (Get-DlssDir $Repo), "$native\dlss", "$native\native\dlss", $native, "$native\native")
    return @($dirs | Where-Object { $_ -and [IO.File]::Exists("$_\nvngx_dlss.dll") }).Count -gt 0
}

function Read-NativePc([string]$Repo, $Place, [string]$GameDir, $Menu) {
    $r = @{ Missing = @(Get-NativeMissingFiles $Repo); Build = (Get-WindowsBuildNumber); Avx2 = ''; Cards = @(); Named = (Get-NamedLine 'ADAPTER' $Menu); AnyCard = (Test-NativeAnyCard $Menu)
        VcMissing = @(); Game = 'ok'; Files = @{ State = 'ok'; Name = '' }; Slow = @(); Refused = ''; SmartApp = $false; RamMB = [int64]0; CommitMB = [int64]0; CommitNowMB = [int64]0; PageDrives = @(); Hags = ''; OnBattery = $false; Dlss = $true; Fsr = $true; XessFg = $false; WantsXessFg = $false; Microcode = '' }
    $native = Join-Path $Repo 'target\native'
    $r.Avx2 = Get-NativeCpuAnswer (Join-Path $PSScriptRoot 'cpu-check.ps1')
    try { $r.Cards = @(Get-NativeCards) } catch { }
    $r = Complete-NativePc $r
    try {
        $r.VcMissing = @(Get-NativeMissingRuntime)
        foreach ($d in $native, $Place.Data, $Place.Cache) { if (-not $r.Refused -and (Test-FolderRefused $d)) { $r.Refused = $d } }
    } catch { }
    try { $r.Files = Get-NativeGameFiles $GameDir } catch { }
    if ($r.Files.State -eq 'ok') { try {
        $file = New-Object IO.FileInfo((Join-Path $GameDir 'game_scarlett_master.exe'))
        if ($file.Length -ne $NativeGameBytes) { $r.Game = 'other' }
        else {
            $sha = [Security.Cryptography.SHA256]::Create()
            $f = New-Object IO.FileStream($file.FullName, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]'ReadWrite, Delete', 1048576)
            try { if (([BitConverter]::ToString($sha.ComputeHash($f)) -replace '-', '') -ne $NativeGameSha256) { $r.Game = 'other' } } finally { $f.Dispose(); $sha.Dispose() }
        }
    } catch { $r.Game = '' } }   # (Held just now: its own program looks once more.)
    try {
        $l = Get-LaunchReadings $GameDir ''
        $r.RamMB = $l.RamMB; $r.CommitMB = $l.CommitMB; $r.CommitNowMB = $l.TotalCommitMB; $r.PageDrives = @($l.PageDrives | ForEach-Object { "$_".TrimEnd('\') })
        $r.Hags = $l.Hags; $r.OnBattery = $l.OnBattery; $r.Microcode = "$($l.Microcode)"; $r.SmartApp = $l.SmartAppControl -eq $true
    } catch { }
    foreach ($d in $GameDir, $Place.Cache) { try { if ((Get-CacheDriveSsdStatus $d).Reason -match '^(?:USB drive|hard disk|removable)') { $r.Slow += Get-DriveRootFromPath $d } } catch { } }
    $r.Dlss = Test-NativeDlssFiles $Repo $Menu
    $r.XessFg = [bool](Get-NativeXessDir $Repo $Menu)
    # Only warn about missing XeSS files when the player explicitly chose XeSS as frame generator.
    $r.WantsXessFg = Test-NativeWantsXessFg $Menu $Place
    $r.Fsr = Test-NativeFsr $Repo $Menu
    return $r
}

# Microsoft's Visual C++ files Windows itself does not have. A copy beside our programs is no help: what makes the game's program asks
# Windows' own folder alone, and that program then ends at the start of play, a quarter of an hour of setup later. $System32: tests.
function Get-NativeMissingRuntime([string]$System32 = '') {
    if (-not $System32) { if (-not [Environment]::Is64BitProcess) { return @() }; $System32 = [Environment]::SystemDirectory }
    return @(foreach ($f in 'VCRUNTIME140.dll', 'VCRUNTIME140_1.dll', 'MSVCP140.dll') { if (-not [IO.File]::Exists((Join-Path $System32 $f))) { $f } })
}

# A card's memory in MB. (0 or less: Windows does not say. A card of its own has 4 GB or more then.)
function Get-NativeCardSize($Card) { if ($Card.MB -gt 0) { return [int64]$Card.MB }; if (Test-IntegratedCard $Card.Name) { return [int64]0 }; return [int64]4096 }
# Whether what the player named is a card's number and not a part of its name.
function Test-NativeCardNumber($Pc) { return "$($Pc.Named)".Trim() -match $(if ($Pc.AnyCard) { '^#?\d{1,2}$' } else { '^#?\d+$' }) }

# The card Native will draw with: the one the player named, else the NVIDIA one with the most memory. $null: none is known.
# With the switch for any card a number of three digits or more is a part of a name, as Native reads it, and no maker comes first: a card of its own goes before one in the processor (which may call much of the
# PC's memory its own), then the one with the most memory. Native is told its name (Get-NativeCardToName), so both take the same.
# A starter file of the Radeon test takes a Radeon, whatever else is in the PC and is named for Classic. Not one with less than 2 GB
# beside a larger card: Native does not see those then.
function Select-NativeCard($Pc) {
    $all = @($Pc.Cards)
    if ($Pc.Radeon) { $all = @($all | Where-Object { (Get-NativeRadeonKind $_.Name) -eq 'open' }) }
    if (Get-NativeTry) {
        $large = @($all | Where-Object { (Get-NativeCardSize $_) -ge 2048 })
        $all = @($(if ($large.Count) { $large } else { $all }) | Where-Object { Test-AmdCard $_.Name })
        if (-not $all.Count) { $all = @($Pc.Cards) }
    }
    if ("$($Pc.Named)".Trim() -and -not (Test-NativeCardNumber $Pc)) { $n = @($all | Where-Object { $_.Name.IndexOf("$($Pc.Named)".Trim(), [StringComparison]::OrdinalIgnoreCase) -ge 0 })[0]; if ($n) { return $n } }
    if ($Pc.AnyCard -and $all.Count) {
        $own = @($all | Where-Object { -not (Test-IntegratedCard $_.Name) }); if (-not $own.Count) { $own = $all }
        # (Of two alike the first one.)
        $best = $own[0]
        foreach ($c in $own) { if ((Get-NativeCardSize $c) -gt (Get-NativeCardSize $best)) { $best = $c } }
        return $best
    }
    $nv = @($all | Where-Object { Test-NvidiaCard $_.Name } | Sort-Object { $_.MB } -Descending)
    if ($nv.Count) { return $nv[0] }
    if ($all.Count) { return @($all | Sort-Object { $_.MB } -Descending)[0] }
    return $null
}

# The card "60 fps" is judged by, where Native will draw with another one than This PC shows ($Shown: Get-SelectedCard's, which goes by the monitor and the
# memory, and not by the maker): @{ Name; MB }. $null: the same card, the only one, or none is known.
function Get-NativeOtherCard($Pc, [string]$Shown) {
    if (@($Pc.Cards).Count -lt 2) { return $null }
    $card = Select-NativeCard $Pc
    if (-not $card -or -not $card.Name -or $card.Name -ceq $Shown) { return $null }
    return @{ Name = [string]$card.Name; MB = [int64]$card.MB }
}

# The name Native is told of the card it is to draw with: only where there are several and the player has named none. (A number is no
# name: each engine counts its own way.) '' where Native finds it by itself.
function Get-NativeCardToName($Pc, $Card) {
    if ($Card -and @($Pc.Cards).Count -gt 1 -and (Get-NativeTry)) { return $Card.Name }
    if (-not $Card -or @($Pc.Cards).Count -lt 2 -or ("$($Pc.Named)".Trim() -and -not (Test-NativeCardNumber $Pc))) { return '' }
    if (-not $Pc.AnyCard -and -not (Test-NvidiaCard $Card.Name)) { return '' }
    return $Card.Name
}

# The room each drive has to have, in MB, while the first setup runs and after. Page: how much Windows' page file may still grow.
# $FreeMB: drive -> free MB, in place of asking Windows (tests). Short: the first drive with too little; Tight: too little only
# if the page file grows as well.
function Get-NativeRoom([string]$Exe, $Place, $Pc, [hashtable]$FreeMB = $null, [string]$Local = $env:LOCALAPPDATA) {
    $card = Select-NativeCard $Pc
    $setup = Get-NativeSetup $Exe $Place $FreeMB $(if ($card -and $card.Driver) { "$($card.Name) $($card.Driver)" } else { '' })
    $needs = @{}; foreach ($d in $setup.Needs.Keys) { $needs[$d] = [int64]$setup.Needs[$d] }
    $of = Get-DriveRootFromPath $Local
    if ($of) { $needs[$of] = [int64]$needs[$of] + $setup.DriverMB }
    $o = @{ Short = $null; Tight = $null; Needs = $needs; Setup = $setup; Free = @{} }
    $grow = if ($Pc.CommitNowMB -gt 0) { [Math]::Max([int64]0, $NativeCommitWantMB - $Pc.CommitNowMB) } else { [int64]0 }
    $page = if ($grow -and $Pc.PageDrives.Count) { "$($Pc.PageDrives[0])".TrimEnd('\') } else { '' }
    foreach ($d in @(@($needs.Keys) + $page | Where-Object { $_ } | Select-Object -Unique)) {
        $free = if ($FreeMB) { if ($FreeMB.ContainsKey($d)) { [int64]$FreeMB[$d] } else { [int64]-1 } } else { Get-FreeDriveMB (Get-DriveRootFromPath $d) }
        $o.Free[$d] = $free
        if ($free -lt 0) { continue }
        $need = [int64]$needs[$d]
        if ($free -lt $need) { if (-not $o.Short) { $o.Short = @{ Drive = $d; NeedMB = $need; FreeMB = $free } } }
        elseif ($d -eq $page -and $free -lt $need + $grow -and -not $o.Tight) { $o.Tight = @{ Drive = $d; NeedMB = $need + $grow; FreeMB = $free } }
    }
    return $o
}

# What of this PC no setting and no update of a driver cures: the choice is closed then, from the start on. $null: nothing is.
# $Pc: Avx2, Build, Cards, Named, AnyCard. Key and With: the words, so that the window can say them in its language.
function Get-NativeClosed($Pc) {
    $c = Select-NativeCard $Pc
    if ($Pc.Avx2 -eq 'no') { return @{ Key = 'no_avx2'; With = @() } }
    if ($Pc.Build -gt 0 -and $Pc.Build -lt $NativeWindowsMin) { return @{ Key = 'pc_windows'; With = @($Pc.Build) } }
    if (-not $c) { return $null }
    if ((Get-NativeTry) -and -not (Test-AmdCard $c.Name)) { return @{ Key = 'try_no_radeon'; With = @($c.Name) } }
    if (-not (Test-NvidiaCard $c.Name) -and -not $Pc.AnyCard) {
        if (@($Pc.Cards | Where-Object { Test-NvidiaCard $_.Name }).Count) { return @{ Key = 'pc_other_card'; With = @($c.Name) } }
        # (Of several the one that says the most: a large Radeon, and not the unit in the processor.)
        foreach ($kind in 'new', 'old') { $x = @($Pc.Cards | Where-Object { (Get-NativeRadeonKind $_.Name) -eq $kind })[0]; if ($x) { return @{ Key = "pc_${kind}_radeon"; With = @($x.Name, (Get-NativeRadeonFamilies)) } } }
        return @{ Key = 'pc_no_nvidia'; With = @($c.Name, (Get-NativeRadeonFamilies)) }
    }
    if (Test-NativeOldCard $c.Name) { return @{ Key = 'pc_old_card'; With = @($c.Name) } }
    if (Test-NativeOldRadeon $c.Name) { return @{ Key = 'pc_old_radeon'; With = @($c.Name) } }
    if ($c.MB -gt 0 -and $c.MB -lt $NativeCardMinMB -and (-not $Pc.AnyCard -or $Pc.Radeon)) { return @{ Key = 'pc_small_card'; With = @($c.Name, (Format-NativeGB $c.MB)) } }
    # (Rays were too much for a card of 8 GB; and a run without them would pass for one with.)
    $try = Get-NativeTry
    if ($try -and $try.XIAOHU_NATIVE_RAY_TRACING -ne 'off' -and $c.MB -gt 0 -and $c.MB -lt $NativeCardRaysMB) { return @{ Key = 'try_rays_small'; With = @($c.Name, (Format-NativeGB $c.MB)) } }
    return $null
}
function Get-NativeClosedText($Closed, [string]$Language = '') {
    if (-not $Closed) { return '' }
    if ($Closed.Key -eq 'no_avx2') { return (Get-StartText 'no_avx2' @() $Language) }
    return (Get-NativeText $Closed.Key $Closed.With $Language)
}
# (As New-NativeStart hands it on: a starter file's own, then the line of victory-settings.txt, then this window's.)
function Test-NativeAnyCard($Menu) {
    if (Get-NativeTry) { return $true }
    $said = if ($Menu) { "$($Menu['XIAOHU_NATIVE_ANY_CARD'])".Trim() } else { '' }
    if (-not $said) { $said = "$env:XIAOHU_NATIVE_ANY_CARD".Trim() }
    return $said -match '^(?:1|on|true|yes)'
}

# What was read, judged. Stop: why it must not start, '' for none. Ask: @{ Id; Text } of what may go wrong. Card: what it draws with.
function Test-NativePc($Pc, $Room, [string]$Language = '') {
    $o = @{ Stop = ''; Ask = (New-Object System.Collections.ArrayList); Card = (Select-NativeCard $Pc) }
    $t = { param($k, $w = @()) Get-NativeText $k $w $Language }
    $ask = { param($id, $text) if ($text) { [void]$o.Ask.Add(@{ Id = $id; Text = $text }) } }
    $c = $o.Card
    $driver = if ($c -and (Test-NvidiaCard $c.Name)) { ConvertTo-NvidiaDriverVersion $c.Driver } else { $null }
    $shut = Get-NativeClosed $Pc
    $o.Stop = if ($Pc.Missing.Count) { & $t 'pc_files' @($Pc.Missing -join ', ') }
        elseif ($shut) { Get-NativeClosedText $shut $Language }
        elseif ($driver -and $driver.Value -lt (ConvertTo-NvidiaDriverVersion $NativeDriverMin).Value) { & $t 'pc_driver' @($driver.Text, $nvidiaMinDriverVersion) }
        elseif (@($Pc.VcMissing | Where-Object { $_ }).Count) { & $t 'pc_vc' @(($Pc.VcMissing -join ', '), $VcRedistUrl) }
        elseif ($Pc.Files.State -eq 'cloud') { & $t 'pc_cloud' @($Pc.Files.Name) }
        elseif ($Pc.Files.State -ne 'ok') { & $t 'pc_incomplete' @($Pc.Files.Name) }
        elseif ($Pc.Game -eq 'other') { & $t 'pc_version' }
        elseif ($Pc.Refused) { & $t 'pc_refused' @($Pc.Refused) }
        elseif ($Room.Short) { & $t 'no_room' @($Room.Short.Drive.TrimEnd(':'), (Format-NativeGB $Room.Short.NeedMB), (Format-NativeGB $Room.Short.FreeMB)) }
        else { '' }
    if ($o.Stop) { return $o }
    if ($Pc.SmartApp) { & $ask 'smartapp' (& $t 'ask_smartapp') }
    if ($driver -and $Pc.Build -gt 0 -and $Pc.Build -lt 22000 -and $driver.Value -lt (ConvertTo-NvidiaDriverVersion $nvidiaMinDriverVersion).Value) { & $ask 'driver' (& $t 'ask_driver' @($driver.Text, $nvidiaMinDriverVersion)) }
    # (Which driver NVIDIA's files want only they know, once they run; the one we name is what this version is tried with.)
    if ($c -and $c.Name -match '\bRTX\b' -and (Test-NvidiaCard $c.Name)) {
        if (-not $Pc.Dlss) { & $ask 'dlss' (& $t 'ask_dlss') }
        elseif ($driver -and $Pc.Build -ge 22000 -and $driver.Value -lt (ConvertTo-NvidiaDriverVersion $nvidiaMinDriverVersion).Value) { & $ask 'dlss_driver' (& $t 'ask_dlss_driver' @($driver.Text, $nvidiaMinDriverVersion)) }
    }
    # Plain words before start only if the player explicitly chose XeSS as generator and its DLLs are missing.
    if ($Pc.WantsXessFg -and -not $Pc.XessFg) { & $ask 'xess_fg' (& $t 'ask_xess_fg') }
    # (Without any page file 32 GB are little too.)
    if ($Pc.CommitMB -gt 0 -and ($Pc.CommitMB -lt $NativeCommitMinMB -or (-not @($Pc.PageDrives).Count -and $Pc.CommitMB -lt 40960))) { & $ask 'memory' (& $t 'ask_memory' @((Format-NativeGB $Pc.CommitMB))) }
    if ($Room.Tight) { & $ask 'page' (& $t 'ask_page' @($Room.Tight.Drive.TrimEnd(':'), (Format-NativeGB $Room.Tight.FreeMB), (Format-NativeGB $Room.Tight.NeedMB))) }
    if (@($Pc.Slow).Count) { & $ask 'slow' (& $t 'ask_slow' @((@($Pc.Slow | ForEach-Object { "$_".TrimEnd('\', ':') } | Select-Object -Unique) -join ', '))) }
    # (NVIDIA's own frame generation, which the RTX 40 and 50 have, works only with it. With 8 GB it is off by itself.)
    if ($Pc.Hags -eq 'off' -and $c -and $c.Name -match 'RTX\s*[45]0\d\d' -and $c.MB -ge $NativeCardSmallMB) { & $ask 'hags' (& $t 'ask_hags') }
    if ($Pc.Microcode) { & $ask 'microcode' $Pc.Microcode }
    if ($Pc.OnBattery) { & $ask 'battery' (& $t 'ask_battery') }
    return $o
}

# NVIDIA's shader room for Native's program, as the driver finds it by the program's name. $Text: what `victory.exe nv-profile`
# says of all our names. HeapMB; Low: under 1 GB; Profile: whose it is; Ours: it can be set without touching another
# program's; ByChance: another program's only through a pattern with * in it (NVIDIA has one that takes in our name). Other: the entry
# of another program that one of Classic's names is in, apart from the one the tool may change: the tool then sets nothing at all.
function ConvertFrom-NativeHeap([string]$Text) {
    $o = @{ Checked = $false; HeapMB = 0; Low = $false; Profile = ''; Ours = $false; ByChance = $false; Other = '' }
    foreach ($l in ($Text -split '\r?\n')) {
        if ($l -match '(?i)^\s*(?!nxiaohu\.exe)([^\\/:]+\.exe):\s*profile\s+"([^"]*)"(?:,\s*matched application\s+"([^"]*)")?') {
            $exe, $of, $as = $Matches[1], $Matches[2], "$($Matches[3])"
            if (-not $o.Other -and -not (Test-IsOwnNvidiaProfile $of) -and -not ($exe -ieq 'victory.exe' -and (Test-IsNvidiaNamesake $of $as))) { $o.Other = $of }
            continue
        }
        if ($l -notmatch '(?i)^\s*nxiaohu\.exe:\s*(?:profile\s+"([^"]*)"|in\s+no\s+profile)') { continue }
        $o.Profile = "$($Matches[1])"
        $heap = [regex]::Match($l, '(?i)shader heap\s+(not\s+set|(\d+(?:\.\d+)?)\s*MiB)')
        if (-not $heap.Success) { continue }
        $o.Checked = $true
        $o.HeapMB = if ($heap.Groups[2].Success) { [int][Math]::Floor([double]::Parse($heap.Groups[2].Value, [Globalization.CultureInfo]::InvariantCulture)) } else { 512 }
        $o.Low = $o.HeapMB -lt 1024
        $o.Ours = -not $o.Profile -or (Test-IsOwnNvidiaProfile $o.Profile)
        $o.ByChance = -not $o.Ours -and $l -match '(?i)matched application\s+"[^"]*\*[^"]*"'
    }
    return $o
}
# Whether it is asked before a start: with the driver's 512 MB the game is known to crash after a while. $Kept: "no" and the version
# the player has said it to, or "failed" and the version whose tool could not do it: only a later version asks once more.
# Never for another program's entry, which we do not change, nor where one stands in the way of the tool.
function Test-NativeHeapAsk($Heap, [string]$Kept = '', [string]$Version = '') { return [bool]($Heap -and $Heap.Checked -and $Heap.Low -and $Heap.Ours -and -not $Heap.Other -and $Kept -notin "no $Version".Trim(), "failed $Version".Trim()) }
# Why the room is still small behind the tool, in a sentence. $Run: how the tool ended (Code, Output); $Heap: what the driver says now.
function Get-NativeHeapWhy($Run, $Heap, [string]$Language = '') {
    $code = if ($Run -and $null -ne $Run.Code) { [int]$Run.Code } else { -1 }
    $of = if ($Heap -and $Heap.Checked -and -not $Heap.Ours) { $Heap.Profile } elseif ($Heap -and $Heap.Other) { $Heap.Other } else { '' }
    $why = if ($of) { Get-NativeText 'heap_why_entry' @($of) $Language } elseif (Test-NativeHeapDenied $Run) { Get-NativeText 'heap_why_no' @() $Language } else { Get-NativeText 'heap_why_code' @($code) $Language }
    return "$(Get-NativeText 'heap_failed' @() $Language) $why $(Get-NativeText 'heap_later' @() $Language)"
}
# Windows' own question was answered with No: that is no failure of the tool, and the player may think again at the next start.
function Test-NativeHeapDenied($Run) { return "$(if ($Run) { $Run.Output })" -match 'elevation was canceled' }
# What launcher.ini is to keep behind a look at the driver or a try of the tool: a failed try is forgotten once the room is there.
function Get-NativeHeapKept([string]$Kept, $Heap, $Run = $null, [string]$Version = '') {
    if ($Heap -and $Heap.Checked -and -not $Heap.Low) { return $(if ($Kept -like 'failed*') { '' } else { $Kept }) }
    if ($Run -and -not (Test-NativeHeapDenied $Run) -and -not ($Heap -and $Heap.Other)) { return "failed $Version".Trim() }
    return $Kept
}
function Get-NativeHeap([string]$VictoryExe) {
    if (-not $VictoryExe -or -not [IO.File]::Exists($VictoryExe)) { return (ConvertFrom-NativeHeap '') }
    try {
        $psi = New-Object Diagnostics.ProcessStartInfo($VictoryExe, "nv-profile --exe victory.exe --exe xiaohu.exe --exe `"$([IO.Path]::GetFileName($VictoryExe))`" --exe $NativeGameProgram")
        $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
        $psi.StandardOutputEncoding = New-Object Text.UTF8Encoding($false); $psi.StandardErrorEncoding = $psi.StandardOutputEncoding
        $p = [Diagnostics.Process]::Start($psi)
        $out = $p.StandardOutput.ReadToEndAsync(); $err = $p.StandardError.ReadToEndAsync()
        if (-not $p.WaitForExit(8000)) { $p.Kill(); return (ConvertFrom-NativeHeap '') }
        return (ConvertFrom-NativeHeap "$($out.Result)`n$($err.Result)")
    } catch { return (ConvertFrom-NativeHeap '') }
}

# Words for a program that Windows or a virus scanner did not let have a file (os error 5, 32, 33, 225, 226), or whose file is held
# by a scanner so that it takes the game for running already. '' for any other reason.
function Get-NativeScannerHint([string]$Why, [string]$Repo, [string]$Language = '') {
    if ($Why -match '(?i)os error 4551\b') { return (Get-NativeText 'ask_smartapp' @() $Language) }   # (Smart App Control's own)
    if ($Why -match '(?i)os error (?:5|32|33|225|226)\b|(?:\b(?:nxiaohu|xiaohu-native)\.exe\b|starting the program that makes the pipelines).*os error [23]\b|running already|is infected|virus|unwanted software') { return (Get-NativeText 'scanner' @((Join-Path $Repo 'target\native')) $Language) }
    return ''
}

# What a player can try where the setup ended because its programs crashed again and again, '' for any other reason. It names what can be the
# cause, never what is: Intel's desktop processors of the 13th and 14th generation with old microcode; the same with new microcode or one that
# cannot be read; for all others memory or an overclock (not where the driver's compiler crashed: that text names the driver).
# $Cpu: Name, Identifier, Microcode, in place of asking Windows.
function Get-NativeCrashAdvice([string]$Why, $Cpu = $null, [string]$Language = '') {
    if ($Why -notmatch "(?:making the game's shaders \(.+\)|the program that makes the pipelines) crashed \d+ times\b") { return '' }
    $driver = $Why -match 'the program that makes the pipelines crashed'
    if (-not $Cpu) { $Cpu = Read-ProcessorIdentity }
    if (Get-IntelMicrocodeAdvice $Cpu.Name $Cpu.Identifier $Cpu.Microcode) {
        return (Get-NativeText 'crash_microcode' @(('0x{0:X}' -f [int64]$Cpu.Microcode), ('0x{0:X}' -f $intelMicrocodeMin)) $Language)
    }
    if (Test-IntelWearingProcessor $Cpu.Name $Cpu.Identifier) { return (Get-NativeText 'crash_worn' @() $Language) }
    if ($driver) { return '' }
    return (Get-NativeText 'crash_memory' @() $Language)
}

# Whether its setup is to go gently: the last one has no end of its own ($Mark) and the PC went down behind its beginning, or it was
# a gentle one that did not come to its end. $Down: tests.
function Test-NativeBuildGentle([string]$Mark, [scriptblock]$Down = { param($t) Test-PcWentDown $t }) {
    if ($Mark -like 'gentle*') { return $true }
    if ($Mark -notmatch '^running (\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ)$') { return $false }
    try { return [bool](& $Down ([datetime]::Parse($Matches[1], [Globalization.CultureInfo]::InvariantCulture, [Globalization.DateTimeStyles]::AdjustToUniversal).ToLocalTime())) } catch { return $false }
}
# Its threads then, 0 for an ordinary one or where the player has named a number.
function Get-NativeGentleThreads([string]$Mark, $Menu, $Place, [scriptblock]$Down = { param($t) Test-PcWentDown $t }) {
    if ("$env:XIAOHU_NATIVE_PRELOAD_JOBS".Trim() -or (Get-NativeKept 'preload_workers' @('XIAOHU_NATIVE_PRELOAD_JOBS') $Menu $Place) -or -not (Test-NativeBuildGentle $Mark $Down)) { return 0 }
    return (Get-GentleThreads)
}

# ---- Watching it ------------------------------------------------------------------------------------------------

# Its programs that run now, from this folder alone: Id, Window, Starter (xiaohu-native.exe itself, which is not the game).
function Get-NativeProcesses([string]$Exe) {
    if (-not $Exe) { return @() }
    $dir = Split-Path $Exe -Parent
    $names = @()
    foreach ($d in $dir, (Join-Path $dir 'native')) { try { $names += @([IO.Directory]::GetFiles($d, '*.exe') | ForEach-Object { [Management.Automation.WildcardPattern]::Escape([IO.Path]::GetFileNameWithoutExtension($_)) }) } catch { } }
    $names = @($names | Select-Object -Unique)
    if (-not $names.Count) { return @() }
    return @(Get-Process -Name $names -ErrorAction SilentlyContinue | ForEach-Object {
            $path = ''; try { $path = "$($_.Path)" } catch { }
            if ($path -and (Test-PathWithin $path $dir)) { $cpu = 0.0; try { $cpu = $_.TotalProcessorTime.TotalSeconds } catch { }; [pscustomobject]@{ Id = $_.Id; Cpu = $cpu; Window = $_.MainWindowHandle -ne [IntPtr]::Zero; Starter = $path -ieq $Exe } }
        })
}
# The game itself has a window; its program without one compiles pipelines in the background.
function Test-NativeGameRunning($Processes) { return @($Processes | Where-Object { $_.Window -and -not $_.Starter }).Count -gt 0 }

# Asks the work Native goes on with behind a closed game to stop, so that Classic has the card for itself.
function Stop-NativeBackground([string]$Exe) {
    try {
        $made = Join-Path (Split-Path $Exe -Parent) 'native'
        if (Test-Path -LiteralPath (Join-Path $made 'preparing.lock')) { [IO.File]::WriteAllText((Join-Path $made 'preparing.stop'), '') }
    } catch { }
}

# Whether that work still goes on: its lock is held open as long as it does.
function Test-NativeBackground([string]$Exe) {
    $lock = Join-Path (Split-Path $Exe -Parent) 'native\preparing.lock'
    if (-not [IO.File]::Exists($lock)) { return $false }
    try { (New-Object IO.FileStream($lock, [IO.FileMode]::Open, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)).Dispose(); return $false }
    # (A file that may only not be written to is held by nobody.)
    catch { return $_.Exception.GetBaseException() -isnot [UnauthorizedAccessException] }
}
# Asks it to stop and waits until it has, $Seconds at the most. $true: nothing works there any more. $Pump: keeps a window alive.
function Wait-NativeBackground([string]$Exe, [double]$Seconds = 15, [scriptblock]$Pump = $null) {
    if (-not $Exe -or -not (Test-NativeBackground $Exe)) { return $true }
    Stop-NativeBackground $Exe
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while ($clock.Elapsed.TotalSeconds -lt $Seconds) { Wait-LeftoverPollSlice -Milliseconds 200 -Pump $Pump; if (-not (Test-NativeBackground $Exe)) { Start-Sleep -Milliseconds 300; return $true } }
    return $false
}
# Asks a setup that compiles to end by itself: it then clears away what NVIDIA's driver laid down meanwhile (gigabytes). Of the other
# step nothing stays behind, and it is ended at once. $true: asked, so give it time.
function Request-NativeSetupStop([string]$Exe, [hashtable]$State) {
    if ("$($State.Label)" -notmatch 'build|pipeline') { return $false }
    try { [IO.File]::WriteAllText((Join-Path (Split-Path $Exe -Parent) 'native\preparing.stop'), ''); return $true } catch { return $false }
}

# Ends a setup nobody watches any more, the window being gone. What it says is read on meanwhile: a full pipe would hold it, and it
# could not clear away. By force after $Seconds. $Nat: Exe, State, Proc, Reads, Lines.
function Stop-NativeSetup($Nat, [double]$Seconds = 15) {
    try {
        if ($Nat.Proc -and (Request-NativeSetupStop $Nat.Exe $Nat.State)) {
            $clock = [Diagnostics.Stopwatch]::StartNew()
            while (-not $Nat.Proc.HasExited -and $clock.Elapsed.TotalSeconds -lt $Seconds) { [void](Read-ProcessLines $Nat.Proc $Nat.Reads $Nat.Lines); Start-Sleep -Milliseconds 100 }
        }
    } catch { }
    Stop-NativeTree $Nat.Proc
}

# How many seconds something has gone on while the PC was awake: what lies between two looks counts for $Most at the most, so
# that hours asleep are no slow start.
function Add-NativeAwake([double]$Awake, [datetime]$Last, [datetime]$Now, [double]$Most = 5) { return $Awake + [Math]::Min($Most, [Math]::Max(0.0, ($Now - $Last).TotalSeconds)) }

# Ends what a start that is given up has left: the game's program without a window, begun since $Since; what compiles behind it is
# asked to end.
function Stop-NativeLeft([string]$Exe, [datetime]$Since) {
    foreach ($p in @(Get-NativeProcesses $Exe | Where-Object { -not $_.Starter -and -not $_.Window })) {
        try { $of = [Diagnostics.Process]::GetProcessById($p.Id); try { if ($of.StartTime -ge $Since) { Stop-NativeTree $of } } finally { $of.Dispose() } } catch { }
    }
    Stop-NativeBackground $Exe
}

# A start the player gives up before its game has a window: ended, with all it began. The game cannot note a good end then, and the next start would take
# this for a crash and turn "More detail far away" and "Light beside drawing" off. So its note of a run that goes on (RUNS in engine\threads_async.rs) goes
# as well: only where the game still ran when it was ended here, is gone now, and wrote the note in this very start. Any other note stays.
$NativeRunsFile = 'runs-beside.txt'
function Stop-NativeGivenUp($Nat, [double]$Seconds = 3) {
    $ran = $false
    try { $ran = $Nat.Place -and $Nat.Place.Title -and (Test-NativePlaying $Nat.Place) } catch { }
    Stop-NativeTree $Nat.Proc
    Stop-NativeLeft $Nat.Exe $Nat.Started
    if (-not $ran) { return }
    try {
        $clock = [Diagnostics.Stopwatch]::StartNew()
        while (Test-NativePlaying $Nat.Place) { if ($clock.Elapsed.TotalSeconds -ge $Seconds) { return }; Start-Sleep -Milliseconds 100 }
        $note = ConvertTo-LongPath (Join-Path $Nat.Place.Title $NativeRunsFile)
        if ([IO.File]::Exists($note) -and [IO.File]::GetLastWriteTimeUtc($note) -ge $Nat.Started.ToUniversalTime()) { [IO.File]::Delete($note) }
    } catch { }
}

# What the launcher does now, a second after the last time. Action: starting, running, grace, ended, failed, close.
# Stable: the start counts as a good one from here on.
function Resolve-NativeWatchStep {
    param([bool]$StarterAlive, [int]$StarterCode = 0, [bool]$GameWindow, [bool]$GameAny, [bool]$Seen, [bool]$Stable,
        # Seconds since its log last grew, and since it last used the processor: a slow drive or a virus scanner takes its time.
        [double]$LogQuiet = 1e9, [double]$CpuQuiet = 1e9, [double]$SinceStart = 0, [double]$WithWindow = 0, [double]$Idle = 0, [bool]$CloseWhilePlaying, [string]$Reason = '',
        # Since the starter last said or did anything; and whether the program that had a window still runs without one.
        [double]$StarterQuiet = 0, [bool]$GameLeft)
    $gap = if ($GameLeft) { $NativeWindowGapSeconds } else { $NativeRestartSeconds }
    if ($GameWindow) {
        $good = $Stable -or $WithWindow -ge $NativeStableSeconds
        return @{ Action = $(if ($good -and $CloseWhilePlaying -and -not $StarterAlive) { 'close' } else { 'running' }); Seen = $true; Stable = $good }
    }
    if ($StarterAlive) { return @{ Action = $(if ($StarterQuiet -ge $NativeStarterQuietSeconds) { 'failed' } else { 'starting' }); Seen = $Seen; Stable = $Stable } }
    if ($StarterCode -ne 0) { return @{ Action = 'failed'; Seen = $Seen; Stable = $Stable } }
    if (-not $Seen) {
        # It said the game has begun, and there is no window yet.
        if ($GameAny -and ($SinceStart -lt 180 -or $LogQuiet -lt 120 -or ($CpuQuiet -lt 60 -and $SinceStart -lt 1200))) { return @{ Action = 'starting'; Seen = $false; Stable = $false } }
        if (-not $GameAny -and $Idle -lt 5) { return @{ Action = 'starting'; Seen = $false; Stable = $false } }
        return @{ Action = 'failed'; Seen = $false; Stable = $false }
    }
    if ($Stable) { return @{ Action = $(if ($Idle -lt $gap) { 'grace' } else { 'ended' }); Seen = $true; Stable = $true } }
    if ($Reason) { return @{ Action = 'failed'; Seen = $true; Stable = $false } }
    return @{ Action = $(if ($Idle -lt $gap) { 'grace' } else { 'ended' }); Seen = $true; Stable = $false }
}

# ---- Its logs ---------------------------------------------------------------------------------------------------

# How long its logs since $Since are together, asked of the files themselves: Windows writes the time and size of an open file
# into its folder late.
function Get-NativeLogBytes($Place, $Since) {
    $sum = [int64]0
    try {
        foreach ($f in [IO.Directory]::GetFiles((ConvertTo-LongPath $Place.Logs), '*.log')) {
            if ([IO.File]::GetCreationTime($f) -lt $Since -and [IO.File]::GetLastWriteTime($f) -lt $Since) { continue }
            $s = New-Object IO.FileStream($f, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]'ReadWrite, Delete')
            try { $sum += $s.Length } finally { $s.Dispose() }
        }
    } catch { }
    return $sum
}
# Its logs, the newest first. $Since: only those written to from then on.
function Get-NativeLogs($Place, $Since = $null) {
    if (-not $Place.Logs) { return @() }
    try {
        return @(Get-ChildItem -LiteralPath $Place.Logs -Filter *.log -File -ErrorAction Stop | Where-Object { $null -eq $Since -or $_.LastWriteTime -ge $Since } | Sort-Object LastWriteTime -Descending)
    } catch { return @() }
}
# The last $Bytes of a text file, as lines; also while its program writes it.
# (-First: the first $Bytes of it, else the last.)
function Read-NativeLines([string]$Path, [int]$Bytes = 1048576, [switch]$First) {
    try {
        $f = New-Object IO.FileStream((ConvertTo-LongPath $Path), [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]'ReadWrite, Delete')
        try {
            $cut = $f.Length -gt $Bytes
            if ($First) {
                $b = New-Object byte[] $Bytes
                $said = [Text.Encoding]::UTF8.GetString($b, 0, $f.Read($b, 0, $Bytes))
            } else {
                if ($cut) { [void]$f.Seek(-$Bytes, [IO.SeekOrigin]::End) }
                $said = (New-Object IO.StreamReader($f, [Text.Encoding]::UTF8)).ReadToEnd()
            }
            $lines = @(($said -replace '\x1b\[[0-9;]*[A-Za-z]', '') -split "`r?`n")
        } finally { $f.Dispose() }
        if ($cut) { $lines = @(if ($First) { $lines | Select-Object -SkipLast 1 } else { $lines | Select-Object -Skip 1 }) }
        return @($lines | Where-Object { "$_".Trim() })
    } catch { return @() }
}
$NativeReasonMark = 'the game cannot start: |the game ends here: |host GPU device removed: '
# Why the game ended or did not start, as its own logs since $Since say; Log: where it stands, else the newest log.
function Get-NativeReason($Place, $Since = $null) {
    $logs = @(Get-NativeLogs $Place $Since)
    foreach ($g in $logs) {
        $hit = @(Read-NativeLines $g.FullName | Where-Object { $_ -match $NativeReasonMark })
        if ($hit.Count) { return @{ Why = ($hit[$hit.Count - 1] -replace "^.*?(?:$NativeReasonMark)", '').Trim(); Log = $g.FullName } }
    }
    return @{ Why = ''; Log = $(if ($logs.Count) { $logs[0].FullName } else { '' }) }
}

# Whether the start marked at $Mark (UTC, in launcher.ini until it has run for a while) went wrong: it named a reason, or its
# logs end within two minutes, as when the PC froze. Bad, Why, Log.
function Test-NativeStartBad([string]$Mark, $Place) {
    $at = [datetime]::MinValue
    if (-not [datetime]::TryParseExact($Mark, 'yyyy-MM-ddTHH:mm:ssZ', [Globalization.CultureInfo]::InvariantCulture, [Globalization.DateTimeStyles]'AssumeUniversal, AdjustToUniversal', [ref]$at)) { return @{ Bad = $false; Why = ''; Log = '' } }
    $since = $at.ToLocalTime()
    $r = Get-NativeReason $Place $since
    if ($r.Why) { return @{ Bad = $true; Why = $r.Why; Log = $r.Log } }
    $logs = @(Get-NativeLogs $Place $since)
    return @{ Bad = (-not $logs.Count -or ($logs[0].LastWriteTime - $since).TotalSeconds -lt 120); Why = ''; Log = $r.Log }
}

# Whether the PC went down in the run marked at $Mark (UTC, in launcher.ini on a Radeon until Native has ended): nobody could write a word
# then. A launcher that was closed while the game played leaves the mark as well, and Windows knows of nothing. $Down: tests.
function Test-NativeWentDown([string]$Mark, [scriptblock]$Down = { param($t) Test-PcWentDown $t }) {
    $at = [datetime]::MinValue
    if (-not [datetime]::TryParseExact($Mark, 'yyyy-MM-ddTHH:mm:ssZ', [Globalization.CultureInfo]::InvariantCulture, [Globalization.DateTimeStyles]'AssumeUniversal, AdjustToUniversal', [ref]$at)) { return $false }
    return [bool](& $Down $at.ToLocalTime())
}
# Whether the last run of Native lost the card: it leaves this file beside its settings then, and takes it away when it starts again.
function Test-NativeCardLost($Place) {
    if ($Place.Trouble -or -not $Place.Title) { return $false }
    foreach ($d in $Place.Title, $Place.Data) { if ([IO.File]::Exists((ConvertTo-LongPath (Join-Path $d 'watch-the-card.txt')))) { return $true } }
    return $false
}

# Whether a record is one of a Radeon (maker 1002) that was lost.
function Test-NativeRadeonLoss([string]$Path) {
    try { $text = [IO.File]::ReadAllText((ConvertTo-LongPath $Path)) } catch { return $false }
    return ($text -cmatch '(?m)^\s*[\d.]+\s+card\s[^\n]*\b1002:[0-9a-f]{4}\b' -and $text -cmatch '(?m)^\s*[\d.]+\s+LOST\s')
}

# Puts the newest record of each kind of test run (record-<word>-<yyyymmdd-hhmmss>.txt, which Native writes beside its logs) into $To,
# whole. The names of the copies. Native writes no name and no path into them; should one stand there all the same, it goes.
# With a Radeon the newest that tells of a lost card goes along: once Native was started again it is not the newest any more.
function Copy-NativeRecords($Place, [string]$To) {
    $out = @()
    if ($Place.Trouble -or -not $Place.Logs) { return $out }
    try { $all = @([IO.Directory]::GetFiles((ConvertTo-LongPath $Place.Logs), 'record-*.txt') | ForEach-Object { [IO.Path]::GetFileName($_) } | Where-Object { $_ -match '^record-(?:[a-z0-9-]+-)?\d{8}-\d{6}\.txt$' }) } catch { return $out }
    # (A name that is a word as well, Max or Ray, goes only where it stands in a path: the record is full of words.)
    $names = New-Object System.Collections.ArrayList
    foreach ($n in @($env:USERPROFILE, '<profile>'), @($env:USERNAME, '<user>'), @($env:COMPUTERNAME, '<PC>')) {
        $is = "$($n[0])".Trim(); if (-not $is) { continue }
        $as = [regex]::Escape($is)
        if ($n[1] -eq '<profile>') { [void]$names.Add(@("(?i)$as(?!\w)", $n[1])) }
        else { [void]$names.Add(@("(?i)(?<=[\\/])$as(?!\w)", $n[1])); if ($is.Length -ge 5 -and $is -match '[\d\s_-]') { [void]$names.Add(@("(?i)(?<!\w)$as(?!\w)", $n[1])) } }
    }
    foreach ($kind in @($all | Group-Object { $_ -replace '-?\d{8}-\d{6}\.txt$', '' } | Sort-Object Name)) {
        $newest = @($kind.Group | Sort-Object { $_.Substring($_.Length - 19) } -Descending)
        $picked = @($newest[0])
        if (-not (Test-NativeRadeonLoss (Join-Path $Place.Logs $newest[0]))) {
            foreach ($older in @($newest | Select-Object -Skip 1)) { if (Test-NativeRadeonLoss (Join-Path $Place.Logs $older)) { $picked += $older; break } }
        }
        foreach ($name in $picked) {
            try {
                $f = New-Object IO.FileStream((ConvertTo-LongPath (Join-Path $Place.Logs $name)), [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]'ReadWrite, Delete')
                try { $rd = New-Object IO.StreamReader($f, [Text.Encoding]::UTF8); $text = $rd.ReadToEnd() } finally { $f.Dispose() }
                foreach ($n in $names) { $text = [regex]::Replace($text, $n[0], $n[1]) }
                [IO.File]::WriteAllText((ConvertTo-LongPath (Join-Path $To $name)), $text, (New-Object Text.UTF8Encoding($false)))
                $out += $name
            } catch { }
        }
    }
    return $out
}

# Why its program ended, from its own words: the reason alone, and the log it names.
function Split-NativeWhy([hashtable]$State) {
    $why = if ($State.Why) { $State.Why } else { Get-LastNativeWords $State.Tail }
    if ($why -match '^(.*?)\s*\(its log: (.+)\)$') { return @{ Why = $Matches[1]; Log = $Matches[2] } }
    return @{ Why = $why; Log = '' }
}

# What of the forms for NVIDIA's cards did not come to anything: programs the driver did not take (now, or in an earlier start: then
# they stand in its list), switches the shader pack has nothing for, and what else the driver's compiler does not get through with (it
# may have been one of those forms, too: where it crashes, the list has only the names). The words are those of render\nvidia.rs, pipelines.rs and broken.rs.
function Get-NativeFormNews([string[]]$Lines) {
    $refused = @(); $lacks = @(); $others = @()
    foreach ($l in $Lines) {
        if ($l -match 'FORM NOT TAKEN: the driver does not take (.+?) in the form for ') { $refused += $Matches[1] }
        elseif ($l -match 'not compiled: [0-9a-f]{32} (.+?), in the form for NVIDIA') { $refused += $Matches[1] }
        elseif ($l -match 'not compiled: [0-9a-f]{32} (.+)$') { $others += $Matches[1].Trim() }
        elseif ($l -match 'THE PACK LACKS PROGRAMS for (.+?): those switches') { $lacks += $Matches[1] }
    }
    $refused = @($refused | Select-Object -Unique); $lacks = @($lacks | Select-Object -Unique); $others = @($others | Select-Object -Unique)
    foreach ($r in @($refused | Select-Object -First 4)) { "Native:    FORM NOT TAKEN by the driver, the usual one runs: $r" }
    if ($refused.Count -gt 4) { "Native:    FORM NOT TAKEN by the driver: $($refused.Count) in all" }
    foreach ($l in $lacks) { "Native:    THE PACK LACKS PROGRAMS for $l" }
    if ($others.Count) { "Native:    not compiled by this driver: $($others.Count), $(@($others | Select-Object -First 3) -join '; ')" }
}

# What seeded-from.txt says of copied saves, as one report line, or '' when there is nothing to say.
# Reads from the start of the file (the header sits above the per-file checksums, which often exceed 4 KB).
function Format-NativeSeedLine([string]$Path) {
    if (-not $Path) { return '' }
    $long = ConvertTo-LongPath $Path
    if (-not [IO.File]::Exists($long)) { return '' }
    $k = @{}
    try {
        $fs = New-Object IO.FileStream($long, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]'ReadWrite, Delete')
        try {
            $rd = New-Object IO.StreamReader($fs, [Text.Encoding]::UTF8)
            try {
                $seen = 0
                for ($n = 0; $n -lt 64 -and $seen -lt 4096 -and $null -ne ($raw = $rd.ReadLine()); $n++) {
                    $seen += $raw.Length + 2
                    $l = $raw.Trim()
                    if (-not $l -or $l.StartsWith('#')) { continue }
                    if ($l -match '^([a-z_]+)=(.*)$') { $k[$Matches[1]] = $Matches[2].Trim() } else { break }
                }
            } finally { $rd.Dispose() }
        } finally { $fs.Dispose() }
    } catch { return '' }
    $saves = if ($k.ContainsKey('saves')) { $k['saves'] } else { '' }
    $copied = if ($k.ContainsKey('copied')) { $k['copied'] } else { '' }
    $left = if ($k.ContainsKey('left_out')) { $k['left_out'] } else { '' }
    if (-not $saves -and -not $copied) { return '' }
    $parts = New-Object System.Collections.ArrayList
    if ($saves) {
        [void]$parts.Add("$saves saves copied$(if ($copied) { " at $copied" })")
    } else {
        [void]$parts.Add("saves copied at $copied")
    }
    if ($left) {
        [void]$parts.Add("$left left out")
    }
    return "Native:    $($parts -join ', ')"
}

# Native's logs write UTC timestamps (yyyy-MM-ddTHH:mm:ss.ffffffZ); the report uses local time everywhere else.
# Rewrite a leading UTC timestamp on a quoted log line to local time so every log time in the report shares one clock.
function Format-NativeLocalTimeLine([string]$Line) {
    if ($Line -match '^((?:\x1b\[[0-9;]*m)?)(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z)((?:\x1b\[[0-9;]*m)?\s.*)$') {
        try {
            $inv = [Globalization.CultureInfo]::InvariantCulture
            $local = [datetime]::Parse($Matches[2], $inv, [Globalization.DateTimeStyles]'AdjustToUniversal,AssumeUniversal').ToLocalTime()
            return $Matches[1] + $local.ToString('yyyy-MM-dd HH:mm:ss', $inv) + $Matches[3]
        } catch { }
    }
    return $Line
}

# What Windows wrote down of crashes of Native's programs in the last week, the newest three: the program, the file it crashed in and where.
# $Read: tests, in place of asking Windows; it gives @{ At; Xml }.
function Get-NativeCrashLines([datetime]$Now = (Get-Date), [scriptblock]$Read = $null) {
    if (-not $Read) {
        $Read = { param($Since)
            foreach ($e in @(Get-WinEvent -FilterHashtable @{ LogName = 'Application'; ProviderName = 'Application Error'; Id = 1000; StartTime = $Since } -MaxEvents 200 -ErrorAction Stop)) { @{ At = $e.TimeCreated; Xml = $e.ToXml() } }
        }
    }
    $hex = { param($v) if ("$v" -match '^(?:0x)?([0-9a-fA-F]{1,16})$') { "0x$($Matches[1].ToLowerInvariant())" } else { 'unknown' } }
    $out = @()
    try {
        foreach ($e in @(& $Read $Now.AddDays(-7))) {
            $named = @{}; $all = @()
            foreach ($d in ([xml]$e.Xml).SelectNodes("/*[local-name()='Event']/*[local-name()='EventData']/*[local-name()='Data']")) {
                $all += $d.InnerText
                if ($d.GetAttribute('Name')) { $named[$d.GetAttribute('Name')] = $d.InnerText }
            }
            if ($named.AppName) { $app = $named.AppName; $module = $named.ModuleName; $code = $named.ExceptionCode; $at = $named.FaultingOffset }
            elseif ($all.Count -ge 8) { $app, $module, $code, $at = $all[0, 3, 6, 7] }
            else { continue }
            $app = ("$app" -split '[\\/]')[-1]; $module = ("$module" -split '[\\/]')[-1]
            if ($app -notin 'xiaohu-native.exe', 'nxiaohu.exe') { continue }
            if ($module -notmatch '^[\w.-]+$') { $module = 'unknown' }
            $out += "Native:    Windows: $app crashed $(([datetime]$e.At).ToString('yyyy-MM-dd HH:mm', [Globalization.CultureInfo]::InvariantCulture)), $(& $hex $code) in $module at $(& $hex $at)"
            if ($out.Count -ge 3) { break }
        }
    } catch { }
    return $out
}

# Whether Windows' recent Native crash lines fit an unstable processor or memory rather than one software bug: an illegal or
# privileged instruction (0xc000001d, 0xc0000096), or two or more crashes at distinct module+offset places.
function Test-NativeScatteredCrashes([string[]]$CrashLines) {
    $places = @()
    foreach ($l in @($CrashLines)) {
        if ($l -notmatch ', (0x[0-9a-f]+) in ([\w.-]+) at (0x[0-9a-f]+|unknown)$') { continue }
        $code = $Matches[1].ToLowerInvariant()
        if ($code -in '0xc000001d', '0xc0000096') { return $true }
        if ($code -in '0xc0000005', '0xc0000094', '0xc0000409') {
            $places += "$($Matches[2].ToLowerInvariant())+$($Matches[3].ToLowerInvariant())"
        }
    }
    return @($places | Select-Object -Unique).Count -ge 2
}

# What REPORT adds of the second engine, at most $Most lines; nothing where it was never used. The lines are raw: report.ps1
# takes names and paths out of them as out of all others.
# $Cpu, $ReadCrashes: tests, as in Get-NativeCrashAdvice and Get-NativeCrashLines.
function Get-NativeReportLines($Menu, [string]$Repo, [int]$Most = 45, [datetime]$Now = (Get-Date), $Cpu = $null, [scriptblock]$ReadCrashes = $null) {
    $exe = Get-NativeExe $Repo
    $place = Get-NativePlace $Menu $Repo
    $logs = @(Get-NativeLogs $place)
    $chosen = (Get-EngineChoice $Menu) -eq 'native'
    if (-not $chosen -and (-not $logs.Count -or ($Now - $logs[0].LastWriteTime).TotalDays -gt 14)) { return @() }
    $inv = [Globalization.CultureInfo]::InvariantCulture
    $out = New-Object System.Collections.ArrayList
    [void]$out.Add("Engine:    $(if ($chosen -and $exe) { 'Native is chosen' } elseif ($chosen) { 'Native is chosen, but its program is not there: Classic starts' } elseif (Get-EngineNoted $Menu) { 'Classic is chosen; Native ran before' } else { 'none is chosen: the launcher goes by the card; Native ran before' })")
    if ($place.Trouble) { [void]$out.Add("Native:    not started: $($place.Trouble)"); return @($out) }
    if ($exe) {
        $s = Get-NativeSetup $exe $place
        $short = (Get-NativeRoom $exe $place @{ Cards = @(); Named = ''; CommitNowMB = [int64]0; PageDrives = @() }).Short
        [void]$out.Add("Native:    shader pack $(if ($s.Pack) { 'made' } else { 'not made' }), pipelines $(if ($s.Pipelines) { 'made' } else { 'not made' })$(if ($short) { "; free disk space is short on $($short.Drive) $(Format-NativeGB $short.NeedMB) GB needed, $(Format-NativeGB $short.FreeMB) GB free" })")
    }
    $seedLine = Format-NativeSeedLine (Join-Path $place.Title 'seeded-from.txt')
    if ($seedLine) {
        [void]$out.Add($seedLine)
    }
    $crashLines = @(Get-NativeCrashLines $Now $ReadCrashes)
    foreach ($l in $crashLines) { [void]$out.Add($l) }
    $intelTold = $false
    # (Of the shaders that crashed while they were made: also where something else ran since.)
    $making = @($logs | Where-Object { $_.Name -like '*-making.log' -and ($Now - $_.LastWriteTime).TotalDays -le 14 } | Select-Object -First 1)
    if ($making.Count) {
        [void]$out.Add("Native:    making the shaders crashed, log of $($making[0].LastWriteTime.ToString('yyyy-MM-dd HH:mm', $inv))")
        $its = @(Read-NativeLines $making[0].FullName | Where-Object { $_ -match '^(?:processor|memory free|converting on|crash \d+ of|then) ' } | Select-Object -Last 12)
        foreach ($l in $its) { [void]$out.Add("           $($l.Trim())") }
        # (Only where crashes were the end of it, and the shaders have not been made since. A sentence a line: a long line is cut.)
        $pack = if ($exe) { ConvertTo-LongPath (Join-Path (Split-Path $exe -Parent) 'native\render.pack') } else { '' }
        if ($its.Count -and $its[-1] -match '^crash \d+ of' -and -not ($pack -and [IO.File]::Exists($pack) -and [IO.File]::GetLastWriteTime($pack) -gt $making[0].LastWriteTime)) {
            if (-not $Cpu) { $Cpu = Read-ProcessorIdentity }
            [void]$out.Add("Native:    processor: $($Cpu.Name), microcode $(if ([int64]$Cpu.Microcode -gt 0) { '0x{0:X}' -f [int64]$Cpu.Microcode } else { 'not readable' })")
            foreach ($l in @((Get-NativeCrashAdvice "making the game's shaders (render.pack) crashed 1 times" $Cpu 'en') -split '(?<=[.;])\s+' | Where-Object { $_ })) { [void]$out.Add("           $l") }
            $intelTold = $true
        }
    }
    if (-not $intelTold -and (Test-NativeScatteredCrashes $crashLines)) {
        if (-not $Cpu) { $Cpu = Read-ProcessorIdentity }
        if (Test-IntelWearingProcessor $Cpu.Name $Cpu.Identifier) {
            [void]$out.Add("Native:    processor: $($Cpu.Name), microcode $(if ([int64]$Cpu.Microcode -gt 0) { '0x{0:X}' -f [int64]$Cpu.Microcode } else { 'not readable' })")
            foreach ($l in @((Get-NativeCrashAdvice "making the game's shaders (render.pack) crashed 1 times" $Cpu 'en') -split '(?<=[.;])\s+' | Where-Object { $_ })) { [void]$out.Add("           $l") }
        }
    }
    if (-not $logs.Count) { [void]$out.Add('Native:    no log yet'); return @($out) }
    # A start has a log of the program that starts the game and one of the game: the newest one and what was written with it.
    $run = @($logs | Where-Object { ($logs[0].LastWriteTime - $_.LastWriteTime).TotalMinutes -le 2 } | Select-Object -First 2)
    $why = Get-NativeReason $place $run[$run.Count - 1].LastWriteTime
    if ($why.Why) { [void]$out.Add("Native:    ended: $($why.Why)") }
    $crash = Join-Path $place.Title 'crashes.log'
    if ([IO.File]::Exists((ConvertTo-LongPath $crash)) -and ([IO.File]::GetLastWriteTime((ConvertTo-LongPath $crash)) -ge $logs[0].LastWriteTime.AddMinutes(-10))) {
        [void]$out.Add('Native:    the end of crashes.log')
        foreach ($l in @(Read-NativeLines $crash 65536 | Select-Object -Last 8)) { [void]$out.Add("           $(Format-NativeLocalTimeLine $l.Trim())") }
    }
    # (Switches and the driver's list are told at a log's beginning, which is not in what is read of a long one.)
    $news = @(foreach ($g in $run) {
            if ($g.Length -gt 1MB) { Read-NativeLines $g.FullName -First }
            Read-NativeLines $g.FullName
        })
    foreach ($l in @(Get-NativeFormNews $news)) { [void]$out.Add($l) }
    # (What of mods was loaded, what was not, and what kept them off: of the newest start, a few lines at the most.)
    $mods = @($news | Where-Object { $_ -match '\bmods: (?:VISE loaded|plain mods loaded: [1-9]|off\b|the game did not end well|.+ did not load|.+ loaded while the game runs)' } | Select-Object -Last 6)
    foreach ($l in $mods) { if ($l -match '\b(mods: .+)$') { [void]$out.Add("Native:    $($Matches[1].Trim())") } }
    # Which mods were loaded and what they cost (native\crates\xiaohu-native-loader\src\mod_cost.rs), as the newest log that tells it said last.
    foreach ($g in $run) {
        $said = @(Read-NativeLines $g.FullName -First) + @(Read-NativeLines $g.FullName)
        $cost = @($said | Where-Object { $_ -match '\bmods: cost: ' } | Select-Object -Last 1)
        if ($cost.Count -and $cost[0] -match '\bmods: (cost: .+)$') { [void]$out.Add("Native:    mods $($Matches[1].Trim())") }
        # (A game that began without mods has none, whatever the start before it had.)
        if ($cost.Count -or @($said -match 'everything is in place; the game begins').Count) { break }
    }
    foreach ($g in $run) {
        $lines = @(Read-NativeLines $g.FullName)
        [void]$out.Add("Native:    log of $($g.LastWriteTime.ToString('yyyy-MM-dd HH:mm', $inv)), $([int][Math]::Ceiling($g.Length / 1KB)) KB, $($lines.Count) lines")
        $bad = @($lines | Where-Object { $_ -match '\b(?:ERROR|WARN)\b' } | Select-Object -Last 6)
        $tail = @($lines | Select-Object -Last 8)
        foreach ($l in @($lines | Select-Object -First 3) + $bad + $tail | Select-Object -Unique) { [void]$out.Add("           $(Format-NativeLocalTimeLine $l.Trim())") }
    }
    if ($out.Count -gt $Most) { return @($out | Select-Object -First $Most) }
    return @($out)
}

# The last line: only with it is all of the above there (launcher-gui.ps1 asks for it before it calls anything of this file).
$script:NativeScriptReady = $true
