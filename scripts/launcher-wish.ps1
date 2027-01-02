# The launcher's two questions: "What matters more to you?" at a first start, and "How did it run?" after playing.
# launcher-gui.ps1 loads this file and shows them; here stands what an answer changes, and how it is taken back.
# ASCII only, Windows PowerShell 5.1 and PowerShell 7.
#
# The rules:
# - A value the player chose is never touched, wherever it was chosen: a line of victory-settings.txt (an empty one too: that
#   is "back to the default"), a row of the F1 menu (the game's settings.ini), the window's environment, the mode and the
#   render scale on the Play page.
# - Every value set here is marked in launcher.ini (own=NAME:value|...). Only a line that still says what its mark says is
#   ours. A line without a mark, or with another value than the mark has, is the player's from then on.
# - One answer after playing changes one thing at most, and only after a click.
# - Undo puts back what was there: the settings file byte for byte where nothing else has changed in it since, else each line
#   that still has our value.
# The lines are the ones the F1 menu writes, so the game, the F1 menu and the other start files know nothing new.

# What may be set here. Key: the line it is written as; Names: every name that says something of it; Ini: its rows in the
# game's settings.ini; Label: its name in the F1 menu (locales\*.json, and in English).
$WishRows = [ordered]@{
    mode    = @{ Key = 'mode'; Names = @('VICTORY_RAM16_PROFILE', 'XIAOHU_RAM16_PROFILE', 'VICTORY_MENU_CONSOLE', 'XIAOHU_CONSOLE', 'VICTORY_CONSOLE'); Ini = @(); Label = 'launcher.wish.n_mode'; English = 'the mode' }
    scale   = @{ Key = 'VICTORY_MENU_DLSS'; Names = @('VICTORY_MENU_DLSS', 'XIAOHU_UPSCALER_SCALE', 'VICTORY_UPSCALER_SCALE'); Ini = @('upscaler_mode'); Label = 'setting.upscaler_mode.label'; English = 'Upscaler Mode' }
    fg      = @{ Key = 'VICTORY_MENU_FRAMEGEN'; Names = @('VICTORY_MENU_FRAMEGEN', 'XIAOHU_FRAME_GENERATION', 'VICTORY_FRAME_GENERATION', 'XIAOHU_FRAMEGEN', 'XIAOHU_FRAMEGEN_X', 'VICTORY_FRAMEGEN', 'VICTORY_FRAMEGEN_X', 'GTA6_FRAMEGEN_X'); Ini = @('frame_generation'); Label = 'setting.frame_generation.label'; English = 'Frame Generation' }
    rt      = @{ Key = 'VICTORY_HW_RT'; Names = @('VICTORY_HW_RT', 'XIAOHU_HW_RT', 'VICTORY_HW_RT_DEFAULT', 'XIAOHU_HW_RT_DEFAULT'); Ini = @('ray_tracing'); Label = 'setting.ray_tracing.label'; English = 'Ray Tracing (HW DXR)' }
    cap     = @{ Key = 'VICTORY_MENU_FPS'; Names = @('VICTORY_MENU_FPS', 'XIAOHU_FRAME_RATE', 'VICTORY_FRAME_RATE', 'VICTORY_FPS_CAP', 'XIAOHU_FRAME_INTERVAL_MS', 'VICTORY_FRAME_INTERVAL_MS', 'XIAOHU_FRAME_INTERVAL_US', 'VICTORY_FRAME_INTERVAL_US'); Ini = @('frame_rate'); Label = 'setting.frame_rate.label'; English = 'Frame-Rate Cap' }
    weak    = @{ Key = 'XIAOHU_WEAK_CPU'; Names = @('XIAOHU_WEAK_CPU', 'VICTORY_WEAK_CPU'); Ini = @(); Label = 'launcher.cpu.name'; English = 'Weaker processor' }
    preset  = @{ Key = 'XIAOHU_PERFORMANCE_PRESET'; Names = @('XIAOHU_PERFORMANCE_PRESET', 'VICTORY_PERFORMANCE_PRESET'); Ini = @('performance_preset'); Label = 'look.start.graphics_preset.label'; English = 'Performance preset' }
    texture = @{ Key = 'XIAOHU_TEXTURE_DETAIL'; Names = @('XIAOHU_TEXTURE_DETAIL', 'VICTORY_TEXTURE_DETAIL'); Ini = @('texture_detail'); Label = 'setting.texture_detail.label'; English = 'Texture Detail' }
    card6   = @{ Key = 'XIAOHU_CARD6_PROFILE'; Names = @('XIAOHU_CARD6_PROFILE', 'VICTORY_CARD6_PROFILE'); Ini = @(); Label = ''; English = '6 GB' }
    extra   = @{ Key = 'XIAOHU_EXTRA_FPS'; Names = @('XIAOHU_EXTRA_FPS', 'XIAOHU_NATIVE_EXTRA_FPS'); Ini = @('extra_fps'); Label = 'setting.extra_fps.label'; English = 'Extra fps (Native)' }
}
# More of the player's choices that say this is no first start.
$WishOtherNames = 'VICTORY_UPSCALER', 'XIAOHU_UPSCALER', 'VICTORY_PC_FSR', 'VICTORY_MENU_RES', 'XIAOHU_RESOLUTION', 'VICTORY_RESOLUTION', 'XIAOHU_NATIVE_SIZE', 'VICTORY_NATIVE_SIZE', 'XIAOHU_NATIVE_OUTPUT', 'VICTORY_NATIVE_OUTPUT'
$WishOtherIni = 'upscaler', 'resolution', 'graphics_preset'

# launcher.wish.* of locales\en.json, for a folder where no language file can be read.
$WishEnglish = @{
    about           = 'Xiaohu then picks the settings for this PC. What you have set yourself stays, and you can change everything later.'
    again           = 'Choose for me'
    balanced        = 'Balanced'
    c_cap           = 'The limit of {0} frames a second held the last session, not this PC.'
    c_card          = 'The graphics card was the limit in the last session, at {0} drawn frames a second.'
    c_card_memory   = 'The memory of the graphics card was full in the last session.'
    c_cpu           = 'The processor was the limit in the last session, at {0} drawn frames a second.'
    c_memory        = 'This PC ran short of memory in the last session.'
    c_none          = 'The log does not say what held the last session back.'
    c_others        = 'Other programs kept the processor busy in the last session.'
    c_room          = 'The graphics card had room to spare in the last session: it was {0} % busy.'
    c_shaders       = 'The game was still preparing shaders while you played, as it does after the first start, an update or a new driver.'
    change          = 'Change it'
    chosen          = 'Chosen: {0}.'
    chosen_title    = 'Chosen for this PC'
    done_title      = 'Changed'
    e_card          = 'The settings we would change are at their fastest already. More is in Settings.'
    e_card_memory   = 'Close other programs that use the graphics card, first the browser.'
    e_cpu           = 'No other setting helps much here. Close other programs, first the browser and anything that records.'
    e_hand          = 'What could help is "{0}", but you chose that yourself, so it stays. You can change it in Settings.'
    e_memory        = 'No setting cures that. Close other programs before you play, first the browser and anything that records.'
    e_picture       = 'The settings we would change are at their best for this PC already. More is in Settings.'
    e_shaders       = 'No setting cures that: it passes while you play. "Prepare shaders" on this page does it ahead of time.'
    e_stutter       = 'The log names no cause that a setting could cure. If it goes on, send us the report from the Report page.'
    fps             = 'More fps'
    from_next       = 'This counts from the next start.'
    good            = 'Good'
    how_about       = 'Your last session was {0} minutes long. Nothing changes without your click.'
    how_title       = 'How did it run?'
    keep            = 'Keep it'
    n_mode          = 'the mode'
    o_cap           = 'Raise the limit to {0}?'
    o_fg            = 'Turn frame generation on? It shows about twice as many pictures, and the controls answer a little later.'
    o_mode_1        = 'Use mode 1 (Series X at 1440p)? It shows more detail and costs frames.'
    o_mode_16       = 'Use the 16 GB profile? It takes less memory.'
    o_mode_3        = 'Use mode 3 (Series S at 1080p)? Then there is less to draw.'
    o_preset        = 'Make shadows, water and distant things simpler? That gives a few frames.'
    o_rt_off        = 'Turn ray tracing off? That gives a few frames and frees memory of the card, and reflections get simpler. The next start may prepare shaders again.'
    o_rt_on         = 'Turn ray tracing on? Reflections and light look better, and it costs some frames. The next start may prepare shaders again.'
    o_scale_down    = 'Set Upscaler Mode to "{0}"? The game then draws a smaller picture and enlarges it: more frames, a little less sharp.'
    o_scale_up      = 'Set Upscaler Mode to "{0}"? The game then draws a larger picture: sharper, and some frames less.'
    o_texture       = 'Make textures one step coarser? That frees memory of the card.'
    o_weak          = 'Make distant things and water a little simpler? That takes work off the processor.'
    o_weak_stutter  = 'Make distant things and water a little simpler? That takes work off the processor. It may run calmer then, but we cannot promise it.'
    p_cap           = 'up to {0} drawn frames a second'
    p_card6         = 'the profile for 6 GB cards'
    p_extra         = 'Extra fps on Fastest (trees and buildings simpler from nearer by)'
    p_fg            = 'about twice as many pictures by frame generation'
    p_fg_off        = 'no frame generation'
    p_mode          = 'mode {0}'
    p_mode_1        = 'Series X at 1440p (more detail)'
    p_mode_16       = 'the profile for PCs with 16 GB of memory'
    p_mode_3        = 'Series S at 1080p (the lighter version)'
    p_rt_off        = 'no ray tracing'
    p_rt_on         = 'ray tracing'
    p_scale_fast    = 'a smaller picture that is enlarged'
    p_scale_sharp   = 'a larger and sharper picture'
    p_weak          = 'simpler things at a distance'
    picture         = 'Better picture'
    pro             = 'Like a PS5 Pro'
    pro_said        = 'Chosen for Native: Series X with ray tracing, finer light and reflections, and up to as many pixels as a PS5 Pro draws, as far as your card can.'
    pro_why         = 'Not quite the same: the ray-traced sun shadows of that console stay off. What you have set in Settings or in the F1 menu stays.'
    skip            = 'Skip'
    slow            = 'Too slow'
    stay_both       = 'Ray Reconstruction and frame generation stay on and cost real frames.'
    stay_classic    = 'Taken over from Classic''s settings.'
    stay_fg         = 'Frame generation stays on and costs real frames.'
    stay_off_both   = 'Turn both off'
    stay_off_fg     = 'Turn frame generation off'
    stay_off_rr     = 'Turn Ray Reconstruction off'
    stay_rr         = 'Ray Reconstruction stays on and takes a lot of the graphics card (about 4 ms a frame on an RTX 4070 at 1440p): if the game runs slowly, turn it off first.'
    stutter         = 'It stuttered'
    thanks          = 'Good. Then everything stays as it is.'
    title           = 'What matters more to you?'
    ugly            = 'Picture not nice enough'
    undo            = 'Undo'
    undone          = 'Undone: the settings are as they were before.'
    w_balanced      = 'Why: this runs well on most PCs like yours ({0}, {1} GB of memory).'
    w_card6         = 'Why: the graphics card has {0} GB of its own memory, which is little for this game.'
    w_cpu           = 'Why: the processor has few cores for this game, so it gets less to do.'
    w_fps           = 'Why: with less to draw in each frame, this PC ({0}) makes more of them.'
    w_picture       = 'Why: your graphics card ({0}) can draw more than the usual settings ask for, at the cost of some frames.'
    w_ram16         = 'Why: this PC has {0} GB of memory, and the game needs settings that take less.'
}
function Get-WishText([string]$Key, [object[]]$With = @(), [string]$Language = '') { return (Get-LauncherText "launcher.wish.$Key" ([string]$WishEnglish[$Key]) $With $Language) }
# Said since 4.3.2, in every language here (Get-TableText): what of a look stays as the player set it, and what a click on a mode turns on.
$WishMoreSaid = @{
    'en' = @{
        stays     = 'You chose these yourself, so this look leaves them as they are: {0}. You can change them in Settings.'
        mode_both = 'Mode {0} runs with frame generation and without a frame limit. You can change both in Settings.'
        mode_fg   = 'Mode {0} runs with frame generation. You can change that in Settings.'
        mode_free = 'Mode {0} runs without a frame limit. You can change that in Settings.'
    }
    'de' = @{
        stays     = 'Das hast du selbst gew\u00e4hlt, darum bleibt es auch hier, wie es ist: {0}. \u00c4ndern kannst du es in den Einstellungen.'
        mode_both = 'Modus {0} l\u00e4uft mit Frame Generation und ohne FPS-Limit. Beides kannst du in den Einstellungen \u00e4ndern.'
        mode_fg   = 'Modus {0} l\u00e4uft mit Frame Generation. Das kannst du in den Einstellungen \u00e4ndern.'
        mode_free = 'Modus {0} l\u00e4uft ohne FPS-Limit. Das kannst du in den Einstellungen \u00e4ndern.'
    }
    'es' = @{
        stays     = 'Esto lo elegiste t\u00fa, as\u00ed que aqu\u00ed se queda como est\u00e1: {0}. Puedes cambiarlo en Ajustes.'
        mode_both = 'El modo {0} funciona con generaci\u00f3n de fotogramas y sin l\u00edmite de fps. Puedes cambiar ambas cosas en Ajustes.'
        mode_fg   = 'El modo {0} funciona con generaci\u00f3n de fotogramas. Puedes cambiarlo en Ajustes.'
        mode_free = 'El modo {0} funciona sin l\u00edmite de fps. Puedes cambiarlo en Ajustes.'
    }
    'fr' = @{
        stays     = 'Tu as choisi ceci toi-m\u00eame, donc rien n''y change ici : {0}. Tu peux le modifier dans les Param\u00e8tres.'
        mode_both = 'Le mode {0} tourne avec la g\u00e9n\u00e9ration d''images et sans limite de FPS. Tu peux modifier les deux dans les Param\u00e8tres.'
        mode_fg   = 'Le mode {0} tourne avec la g\u00e9n\u00e9ration d''images. Tu peux le modifier dans les Param\u00e8tres.'
        mode_free = 'Le mode {0} tourne sans limite de FPS. Tu peux le modifier dans les Param\u00e8tres.'
    }
    'it' = @{
        stays     = 'Questo lo hai scelto tu, quindi qui resta com''\u00e8: {0}. Puoi cambiarlo nelle Impostazioni.'
        mode_both = 'La modalit\u00e0 {0} usa la generazione di frame e non ha limite di frame rate. Puoi cambiare entrambe le cose nelle Impostazioni.'
        mode_fg   = 'La modalit\u00e0 {0} usa la generazione di frame. Puoi cambiarlo nelle Impostazioni.'
        mode_free = 'La modalit\u00e0 {0} non ha limite di frame rate. Puoi cambiarlo nelle Impostazioni.'
    }
    'pl' = @{
        stays     = 'To zosta\u0142o wybrane r\u0119cznie, wi\u0119c tutaj si\u0119 nie zmienia: {0}. Mo\u017cesz to zmieni\u0107 w Ustawieniach.'
        mode_both = 'Tryb {0} dzia\u0142a z generowaniem klatek i bez limitu klatek. Jedno i drugie mo\u017cesz zmieni\u0107 w Ustawieniach.'
        mode_fg   = 'Tryb {0} dzia\u0142a z generowaniem klatek. Mo\u017cesz to zmieni\u0107 w Ustawieniach.'
        mode_free = 'Tryb {0} dzia\u0142a bez limitu klatek. Mo\u017cesz to zmieni\u0107 w Ustawieniach.'
    }
    'pt-BR' = @{
        stays     = 'Isto foi escolhido por voc\u00ea, ent\u00e3o aqui fica como est\u00e1: {0}. Voc\u00ea pode mudar nas Configura\u00e7\u00f5es.'
        mode_both = 'O modo {0} roda com gera\u00e7\u00e3o de quadros e sem limite de taxa de quadros. Voc\u00ea pode mudar as duas coisas nas Configura\u00e7\u00f5es.'
        mode_fg   = 'O modo {0} roda com gera\u00e7\u00e3o de quadros. Voc\u00ea pode mudar isso nas Configura\u00e7\u00f5es.'
        mode_free = 'O modo {0} roda sem limite de taxa de quadros. Voc\u00ea pode mudar isso nas Configura\u00e7\u00f5es.'
    }
    'ru' = @{
        stays     = '\u042d\u0442\u043e \u0432\u044b \u0432\u044b\u0431\u0440\u0430\u043b\u0438 \u0441\u0430\u043c\u0438, \u043f\u043e\u044d\u0442\u043e\u043c\u0443 \u0437\u0434\u0435\u0441\u044c \u043e\u043d\u043e \u043d\u0435 \u043c\u0435\u043d\u044f\u0435\u0442\u0441\u044f: {0}. \u0418\u0437\u043c\u0435\u043d\u0438\u0442\u044c \u043c\u043e\u0436\u043d\u043e \u0432 \u041d\u0430\u0441\u0442\u0440\u043e\u0439\u043a\u0430\u0445.'
        mode_both = '\u0420\u0435\u0436\u0438\u043c {0} \u0440\u0430\u0431\u043e\u0442\u0430\u0435\u0442 \u0441 \u0433\u0435\u043d\u0435\u0440\u0430\u0446\u0438\u0435\u0439 \u043a\u0430\u0434\u0440\u043e\u0432 \u0438 \u0431\u0435\u0437 \u043b\u0438\u043c\u0438\u0442\u0430 FPS. \u0418 \u0442\u043e \u0438 \u0434\u0440\u0443\u0433\u043e\u0435 \u043c\u043e\u0436\u043d\u043e \u0438\u0437\u043c\u0435\u043d\u0438\u0442\u044c \u0432 \u041d\u0430\u0441\u0442\u0440\u043e\u0439\u043a\u0430\u0445.'
        mode_fg   = '\u0420\u0435\u0436\u0438\u043c {0} \u0440\u0430\u0431\u043e\u0442\u0430\u0435\u0442 \u0441 \u0433\u0435\u043d\u0435\u0440\u0430\u0446\u0438\u0435\u0439 \u043a\u0430\u0434\u0440\u043e\u0432. \u042d\u0442\u043e \u043c\u043e\u0436\u043d\u043e \u0438\u0437\u043c\u0435\u043d\u0438\u0442\u044c \u0432 \u041d\u0430\u0441\u0442\u0440\u043e\u0439\u043a\u0430\u0445.'
        mode_free = '\u0420\u0435\u0436\u0438\u043c {0} \u0440\u0430\u0431\u043e\u0442\u0430\u0435\u0442 \u0431\u0435\u0437 \u043b\u0438\u043c\u0438\u0442\u0430 FPS. \u042d\u0442\u043e \u043c\u043e\u0436\u043d\u043e \u0438\u0437\u043c\u0435\u043d\u0438\u0442\u044c \u0432 \u041d\u0430\u0441\u0442\u0440\u043e\u0439\u043a\u0430\u0445.'
    }
    'tr' = @{
        stays     = 'Bunlar\u0131 siz se\u00e7tiniz, bu y\u00fczden burada oldu\u011fu gibi kal\u0131r: {0}. Ayarlardan de\u011fi\u015ftirebilirsiniz.'
        mode_both = 'Mod {0} kare \u00fcretimiyle ve FPS s\u0131n\u0131r\u0131 olmadan \u00e7al\u0131\u015f\u0131r. \u0130kisini de Ayarlardan de\u011fi\u015ftirebilirsiniz.'
        mode_fg   = 'Mod {0} kare \u00fcretimiyle \u00e7al\u0131\u015f\u0131r. Bunu Ayarlardan de\u011fi\u015ftirebilirsiniz.'
        mode_free = 'Mod {0} FPS s\u0131n\u0131r\u0131 olmadan \u00e7al\u0131\u015f\u0131r. Bunu Ayarlardan de\u011fi\u015ftirebilirsiniz.'
    }
    'cs' = @{
        stays     = 'Tohle jste si zvolili sami, proto to tady z\u016fst\u00e1v\u00e1, jak to je: {0}. Zm\u011bnit to m\u016f\u017eete v Nastaven\u00ed.'
        mode_both = 'Re\u017eim {0} b\u011b\u017e\u00ed s generov\u00e1n\u00edm sn\u00edmk\u016f a bez limitu sn\u00edmk\u016f. Oboj\u00ed m\u016f\u017eete zm\u011bnit v Nastaven\u00ed.'
        mode_fg   = 'Re\u017eim {0} b\u011b\u017e\u00ed s generov\u00e1n\u00edm sn\u00edmk\u016f. M\u016f\u017eete to zm\u011bnit v Nastaven\u00ed.'
        mode_free = 'Re\u017eim {0} b\u011b\u017e\u00ed bez limitu sn\u00edmk\u016f. M\u016f\u017eete to zm\u011bnit v Nastaven\u00ed.'
    }
    'zh-CN' = @{
        stays     = '\u4ee5\u4e0b\u662f\u60a8\u81ea\u5df1\u9009\u62e9\u7684\uff0c\u56e0\u6b64\u8fd9\u91cc\u4fdd\u6301\u4e0d\u53d8\uff1a{0}\u3002\u60a8\u53ef\u4ee5\u5728\u8bbe\u7f6e\u4e2d\u66f4\u6539\u3002'
        mode_both = '\u6a21\u5f0f {0} \u4f7f\u7528\u5e27\u751f\u6210\uff0c\u5e76\u4e14\u6ca1\u6709\u5e27\u7387\u4e0a\u9650\u3002\u4e24\u8005\u90fd\u53ef\u4ee5\u5728\u8bbe\u7f6e\u4e2d\u66f4\u6539\u3002'
        mode_fg   = '\u6a21\u5f0f {0} \u4f7f\u7528\u5e27\u751f\u6210\u3002\u60a8\u53ef\u4ee5\u5728\u8bbe\u7f6e\u4e2d\u66f4\u6539\u3002'
        mode_free = '\u6a21\u5f0f {0} \u6ca1\u6709\u5e27\u7387\u4e0a\u9650\u3002\u60a8\u53ef\u4ee5\u5728\u8bbe\u7f6e\u4e2d\u66f4\u6539\u3002'
    }
    'zh-TW' = @{
        stays     = '\u4ee5\u4e0b\u662f\u60a8\u81ea\u5df1\u9078\u64c7\u7684\uff0c\u56e0\u6b64\u9019\u88e1\u4fdd\u6301\u4e0d\u8b8a\uff1a{0}\u3002\u60a8\u53ef\u4ee5\u5728\u8a2d\u5b9a\u4e2d\u66f4\u6539\u3002'
        mode_both = '\u6a21\u5f0f {0} \u4f7f\u7528\u5f71\u683c\u751f\u6210\uff0c\u4e26\u4e14\u6c92\u6709\u5e40\u7387\u4e0a\u9650\u3002\u5169\u8005\u90fd\u53ef\u4ee5\u5728\u8a2d\u5b9a\u4e2d\u66f4\u6539\u3002'
        mode_fg   = '\u6a21\u5f0f {0} \u4f7f\u7528\u5f71\u683c\u751f\u6210\u3002\u60a8\u53ef\u4ee5\u5728\u8a2d\u5b9a\u4e2d\u66f4\u6539\u3002'
        mode_free = '\u6a21\u5f0f {0} \u6c92\u6709\u5e40\u7387\u4e0a\u9650\u3002\u60a8\u53ef\u4ee5\u5728\u8a2d\u5b9a\u4e2d\u66f4\u6539\u3002'
    }
}

# ---- Whose a value is -------------------------------------------------------------------------------------------

# The marks of launcher.ini: name -> the value set here.
function Get-OwnMarks([hashtable]$Ini) {
    $own = [ordered]@{}
    foreach ($m in ("$($Ini['own'])" -split '\|')) { if ($m -match '^([A-Za-z0-9_]+):(.*)$') { $own[$Matches[1]] = $Matches[2] } }
    return $own
}
function Set-OwnMarks([hashtable]$Ini, $Own) {
    if ($Own.Count) { $Ini['own'] = @($Own.Keys | ForEach-Object { "${_}:$($Own[$_])" }) -join '|' } else { $Ini.Remove('own') }
}

# What is chosen now. $Entries: the lines of victory-settings.txt a change is laid over; $Ini: launcher.ini; $Rows: the game's
# settings.ini; $ModeByHand: a mode clicked in this window.
function New-WishState($Entries, [hashtable]$Ini, [hashtable]$Rows = @{}, [bool]$ModeByHand = $false) {
    $map = [ordered]@{}
    foreach ($e in $Entries) { if ($e.Kind -eq 'setting') { $map[$e.Name.ToUpperInvariant()] = "$($e.Value)".Trim('"', "'", ' ') } }
    return @{ Map = $map; Ini = $Ini; Rows = $(if ($Rows) { $Rows } else { @{} }); Own = (Get-OwnMarks $Ini); ModeByHand = $ModeByHand }
}

# Whose the value of a row is (none, own, hand), and the value.
function Get-WishRowState([string]$Row, $St) {
    $r = $WishRows[$Row]
    if ($Row -eq 'mode') {
        $now = "$($St.Ini['mode'])"
        if ($St.ModeByHand) { return @{ Who = 'hand'; Value = $now } }
        if (Test-SavedModeChoice $St.Ini) { return @{ Who = $(if ($St.Own['mode'] -and $St.Own['mode'] -eq $now) { 'own' } else { 'hand' }); Value = $now } }
        if (@($r.Names | Where-Object { "$($St.Map[$_])" -or "$([Environment]::GetEnvironmentVariable($_))".Trim() }).Count) { return @{ Who = 'hand'; Value = '' } }
        return @{ Who = 'none'; Value = '' }
    }
    $iniSays = ''
    foreach ($k in $r.Ini) { $v = "$($St.Rows[$k])".Trim(); if ($v -and $v -ine 'default') { $iniSays = $v } }
    $here = @($r.Names | Where-Object { $St.Map.Contains($_) })
    if ($here.Count) {
        $ours = $here.Count -eq 1 -and $here[0] -eq $r.Key -and $St.Own.Contains($r.Key) -and "$($St.Own[$r.Key])" -ceq "$($St.Map[$r.Key])"
        if ($ours -and -not $iniSays) { return @{ Who = 'own'; Value = "$($St.Map[$r.Key])" } }
        return @{ Who = 'hand'; Value = "$(@($here | ForEach-Object { $St.Map[$_] } | Where-Object { $_ })[0])" }
    }
    foreach ($n in $r.Names) { $v = "$([Environment]::GetEnvironmentVariable($n))".Trim(); if ($v) { return @{ Who = 'hand'; Value = $v } } }
    if ($iniSays) { return @{ Who = 'hand'; Value = $iniSays } }
    if ($Row -eq 'scale') {
        # The render scale of the Play page, and an upscaler that is switched off.
        # (High can be what the launcher began with: start_vis.)
        if ("$($St.Ini['render_scale'])" -eq 'high') { return @{ Who = $(if ("$($St.Ini['start_vis'])" -eq '1' -and "$($St.Ini['render_scale_chosen'])" -ne '1') { 'none' } else { 'hand' }); Value = '0.75' } }
        if ("$($St.Ini['render_scale_chosen'])" -eq '1') { return @{ Who = 'hand'; Value = '0.58' } }
        if ("$($St.Rows['upscaler'])" -in 'off', '0') { return @{ Who = 'hand'; Value = 'off' } }
    }
    # "Not now" said to the preset for weaker processors is an answer.
    if ($Row -eq 'weak' -and "$($St.Ini['weak_cpu_offer'])" -eq 'no') { return @{ Who = 'hand'; Value = '0' } }
    # Mode 2 says in its name that it has no frame generation.
    if ($Row -eq 'fg' -and "$($St.Ini['mode'])" -eq '2' -and (Get-WishRowState 'mode' $St).Who -eq 'hand') { return @{ Who = 'hand'; Value = '0' } }
    return @{ Who = 'none'; Value = '' }
}

# ---- The PC -----------------------------------------------------------------------------------------------------

# What of the launcher's readings counts here. $Recommended: the mode it recommends for this PC.
function ConvertTo-WishPc($R, [string]$Recommended = '3') {
    $gpu = "$($R.GpuName)"; $card = [int64]$R.CardMB; $ram = [int64]$R.RamMB
    $threads = if ($R.Cpu) { [int]$R.Cpu.Threads } else { [Environment]::ProcessorCount }
    $cpu = if ($R.Cpu) { "$($R.Cpu.Name)" } else { '' }
    $below16 = if ($ram16BelowMB -gt 0) { $ram16BelowMB } else { 20480 }
    $below6 = if ($card6BelowMB -gt 0) { $card6BelowMB } else { 7000 }
    $rtx = $gpu -match '\bRTX\b' -and -not $R.IsGtx16 -and -not $R.NoDlss
    # Cards that draw Series X at 1440p. (An RTX 4060 Ti or an RX 9060 XT has the memory for it, and not the speed.)
    $fast = $card -ge 15000 -and $gpu -match '\bRTX\s*(?:30[89]0|40[789]0|50[789]0)|\bRX\s*(?:9070|79\d0)'
    return @{
        Gpu = ($gpu -replace '\((?:R|TM)\)', '' -replace '^(?:NVIDIA|AMD|Intel)\s+', '').Trim(); CardMB = $card; RamMB = $ram
        RamGB = [int][math]::Round($ram / 1024.0); CardGB = [int][math]::Round($card / 1024.0)
        Recommended = $Recommended
        Ram16 = $ram -gt 0 -and $ram -lt $below16
        Card6 = $card -gt 0 -and $card -lt $below6
        Weak = [bool](Test-WeakProcessor $cpu $threads)
        Many = $threads -ge 16
        # The processor held the last session back, by its log (Get-AskPc).
        CpuHeld = $false
        # Old Radeons and GTX 10 have the game's own upscaling alone: another render scale does nothing there.
        Scales = -not $R.NoDlss -or $R.AmdFsr4 -or $R.IsIntel -or $R.IsGtx16
        Fg = [bool]($gpu -and -not $R.IsGtx16 -and (-not $R.NoDlss -or $R.AmdFsr4 -or $R.IsIntel))
        # Windows' GPU scheduling is off: NVIDIA's frame generation does not run then.
        FgHeld = [bool]($R.NeedsHags -and "$($R.Hags)" -eq 'off')
        Rt = [bool]($rtx -and $card -ge 10000)
        RtByItself = [bool]($gpu -and (Test-RtOnByItself $gpu))
        Sharp = ($rtx -and $card -ge 10000) -or $fast
        Fast = [bool]$fast
        # Cards that make more than 60 frames of Series S at 1080p with Balanced in Native (an RTX 4070: 71 to 74): "More fps" draws no less there.
        Brisk = [bool]($card -ge 9500 -and $gpu -match '\bRTX\s*(?:30[89]0|40[789]0|50[789]0)\b' -and $gpu -notmatch 'Laptop')
        # What a new player begins with here (Get-AskPc): Classic's render scale High, and no rays by themselves with Native.
        StartHigh = $false; NoRays = $false; NoFg = $false
        # Native is what starts (Get-AskPc). It has neither the preset "Weaker processor" nor the F1 row "Performance preset" (both
        # are "classic" in native\shared\classic-settings.txt): neither is set, offered or promised there.
        Native = $false
        # Native on a screen under 85 Hz: with frame generation 2x its limit holds the game's own frames to 30 at 60 Hz (settings\by_screen.rs).
        SlowScreen = $false
    }
}

# How the game would start now: the mode, the render scale, ray tracing, frame generation.
function Get-WishNow($Pc, $St) {
    $m = Get-WishRowState 'mode' $St
    $mode = if ($m.Value) { $m.Value } else { $Pc.Recommended }
    $s = "$((Get-WishRowState 'scale' $St).Value)".ToLowerInvariant() -replace '[ _-]', ''
    $on = { param($Row) "$((Get-WishRowState $Row $St).Value)".ToLowerInvariant() }
    $card6 = (& $on 'card6') -in '1', 'on', 'true', 'yes'
    $scales = @{ off = 1.0; native = 1.0; dlaa = 1.0; ultraquality = 0.77; quality = 0.667; balanced = 0.58; performance = 0.5; ultraperformance = 0.333 }
    $n = 0.0
    $scale = if ($scales.ContainsKey($s)) { $scales[$s] }
        elseif ([double]::TryParse($s, [Globalization.NumberStyles]::Float, [Globalization.CultureInfo]::InvariantCulture, [ref]$n) -and $n -gt 0.2 -and $n -le 1.0) { $n }
        elseif ($card6) { 0.5 } elseif ($Pc.StartHigh) { 0.75 } else { 0.58 }
    $rt = & $on 'rt'; $fg = & $on 'fg'
    $weak = (& $on 'weak') -in '1', 'on', 'true', 'yes'
    return @{
        Mode = $mode; Scale = $scale; Weak = $weak; Card6 = $card6; Preset = (& $on 'preset') -in '1', 'on', 'true', 'yes'
        Rt = if ($rt) { $rt -in '1', 'on', 'true', 'yes', 'hardware' } else { $Pc.RtByItself -and -not $Pc.NoRays -and $mode -ne '16' -and -not $card6 }
        Fg = if ($mode -eq '16') { $weak -and $Pc.Fg -and $Pc.CardMB -ge 7000 -and $fg -notin '0', 'off' }
            elseif ($fg) { $fg -notin '0', 'off', 'false', 'no' } elseif (-not $Pc.Native -and $St.Map.Contains('VICTORY_MENU_FRAMEGEN')) { $false } else { $Pc.Fg -and $mode -ne '2' -and -not $card6 }
    }
}

# What the preset "Weaker processor" would still set at the next start of this mode.
function Get-WishWeakPlan($Pc, $St, [string]$Mode) {
    $f = Get-WishRowState 'fg' $St
    $rate = if ($f.Who -ne 'none' -and $f.Value -in '0', 'off', 'false', 'no') { 0 } else { $null }
    return (Get-WeakCpuPlan $St.Map $null $St.Rows $rate $Pc.CardMB ($Pc.Fg -and $Mode -eq '16') ($Mode -notin '2', '16'))
}

# ---- "What matters more to you?" --------------------------------------------------------------------------------

# Whether nobody has chosen anything yet that an answer would touch, and the question was not answered or skipped.
function Test-FirstWishDue($St) {
    if ("$($St.Ini['wish'])") { return $false }
    foreach ($row in $WishRows.Keys) { if ((Get-WishRowState $row $St).Who -eq 'hand') { return $false } }
    if (@($WishOtherNames | Where-Object { "$($St.Map[$_])" }).Count) { return $false }
    return @($WishOtherIni | Where-Object { "$($St.Rows[$_])".Trim() -notin '', 'default' }).Count -eq 0
}

# What an answer (fps, balanced, picture) sets on this PC. Set: row -> value, only rows that are free. Parts and Why: what is
# said of it. Kept: rows the player chose, which stay.
function Get-WishPlan([string]$Wish, $Pc, $St) {
    $mode = if ($Pc.Ram16) { '16' }
        elseif ($Wish -eq 'picture' -and $Pc.Fast -and $Pc.Many -and $Pc.RamMB -ge 30000) { '1' }
        elseif ($Pc.Recommended -eq '16' -or ($Wish -eq 'fps' -and $Pc.Recommended -in '1', '9')) { '3' } else { $Pc.Recommended }
    $set = [ordered]@{}; $kept = @()
    $ms = Get-WishRowState 'mode' $St
    if ($ms.Who -eq 'hand') { $kept += 'mode'; if ($ms.Value) { $mode = $ms.Value } }
    elseif ($mode -ne $Pc.Recommended) { $set['mode'] = $mode }
    # In the order of what they are worth; each only where nobody chose.
    $want = [ordered]@{}
    if ($Pc.Card6) {
        # The profile is Series S, half the render scale, no frame generation, no ray tracing and coarser textures.
        if ($Wish -ne 'picture') { $want['card6'] = '1' }
        elseif ($mode -ne '16') { $want['fg'] = '0'; if ($Pc.RtByItself) { $want['rt'] = '0' } }
    } else {
        if ($Wish -eq 'fps') {
            if ($Pc.Scales) { $want['scale'] = $(if ($Pc.Native -and $Pc.Brisk) { 'balanced' } else { 'performance' }) }
            if ($Pc.RtByItself -and $mode -ne '16') { $want['rt'] = '0' }
            # A slow screen has room for the game's own frames alone: without generated ones the limit is 60 there by itself.
            if ($Pc.SlowScreen -and $Pc.Fg -and $mode -notin '2', '16' -and (Get-WishRowState 'fg' $St).Who -ne 'hand') { $want['fg'] = '0' }
            # Modes 5 and 6 have no limit.
            elseif ($mode -notin '5', '6') { $want['cap'] = '60' }
        } elseif ($Wish -eq 'picture') {
            if ($Pc.Scales -and $mode -notin '1', '2', '4', '6' -and -not $Pc.StartHigh) { $want['scale'] = 'quality' }   # (High is more than that)
            if ($Pc.Rt -and (-not $Pc.RtByItself -or $Pc.NoRays) -and $mode -ne '16') { $want['rt'] = '1' }
        }
    }
    if ($Wish -eq 'fps' -and $Pc.Native) { $want['extra'] = '2' }
    if ($Wish -ne 'picture') {
        # (Fewer pixels take nothing off the processor: only a softer picture would come of it.)
        if ($Pc.CpuHeld) { $want.Remove('scale') }
        # (With 16 GB of RAM it is also what turns frame generation on.)
        $weak = Get-WishWeakPlan $Pc $St $mode
        # (One that an earlier answer set for Classic stays there.)
        $here = -not $Pc.Native -or (Get-WishRowState 'weak' $St).Who -eq 'own'
        if ($here -and ((($Pc.Weak -or $Pc.CpuHeld) -and ($weak.Set.Count -or $weak.FrameGen)) -or ($Wish -eq 'fps' -and $weak.FrameGen))) { $want['weak'] = '1' }
    }
    foreach ($row in $want.Keys) { if ((Get-WishRowState $row $St).Who -eq 'hand') { $kept += $row } else { $set[$row] = $want[$row] } }

    $parts = @(@{ Key = $(if ($mode -in '1', '3', '16') { "p_mode_$mode" } else { 'p_mode' }); With = @($mode) })
    if ($set.Contains('card6')) { $parts += @{ Key = 'p_card6' } }
    $weakSets = if ($set.Contains('weak') -and -not $Pc.Native) { Get-WishWeakPlan $Pc $St $mode } else { $null }
    $f = Get-WishRowState 'fg' $St
    if ($set['fg'] -eq '0') { $parts += @{ Key = 'p_fg_off' } }
    elseif (-not $Pc.FgHeld -and $f.Who -ne 'hand' -and -not $set.Contains('card6') -and (($Pc.Fg -and $mode -notin '2', '16' -and -not ($Pc.NoFg -and $Wish -ne 'fps' -and $mode -eq $Pc.Recommended)) -or ($weakSets -and $weakSets.FrameGen))) { $parts += @{ Key = 'p_fg' } }
    if ($set.Contains('scale')) { $parts += @{ Key = $(if ($Wish -eq 'fps') { 'p_scale_fast' } else { 'p_scale_sharp' }) } }
    if ($set.Contains('rt')) { $parts += @{ Key = $(if ($set['rt'] -eq '1') { 'p_rt_on' } else { 'p_rt_off' }) } }
    if ($set.Contains('cap')) { $parts += @{ Key = 'p_cap'; With = @($set['cap']) } }
    if ($set.Contains('extra')) { $parts += @{ Key = 'p_extra' } }
    if ($weakSets -and $weakSets.Set.Count) { $parts += @{ Key = 'p_weak' } }

    $gpu = if ($Pc.Gpu) { $Pc.Gpu } else { '?' }
    $why = if ($Pc.Card6) { @{ Key = 'w_card6'; With = @($Pc.CardGB) } }
        elseif ($Pc.Ram16 -and $mode -eq '16') { @{ Key = 'w_ram16'; With = @($Pc.RamGB) } }
        elseif ($Wish -ne 'picture' -and $Pc.Weak -and $weakSets) { @{ Key = 'w_cpu' } }
        elseif ($Wish -eq 'fps' -and $set.Count) { @{ Key = 'w_fps'; With = @($gpu) } }
        elseif ($Wish -eq 'picture' -and $set.Count) { @{ Key = 'w_picture'; With = @($gpu) } }
        else { @{ Key = 'w_balanced'; With = @($gpu, $Pc.RamGB) } }
    return @{ Wish = $Wish; Mode = $mode; Set = $set; Parts = $parts; Why = $why; Kept = @($kept) }
}

# The rows an answer would have otherwise, had the player not chosen them: of the mode, the render scale, frame generation, ray tracing and the limit.
# (Held against how the game would start with the whole of that answer: a row that says the same already is not named.)
function Get-WishStays([string]$Wish, $Pc, $St) {
    $rows = 'mode', 'scale', 'fg', 'rt', 'cap', 'extra'
    $free = @{ Map = [ordered]@{}; Ini = $St.Ini.Clone(); Rows = @{}; Own = [ordered]@{}; ModeByHand = $false }
    $names = @($rows | ForEach-Object { $WishRows[$_].Names }); $inis = @($rows | ForEach-Object { $WishRows[$_].Ini }) + 'upscaler'
    foreach ($k in $St.Map.Keys) { if ($names -notcontains $k) { $free.Map[$k] = $St.Map[$k] } }
    foreach ($k in $St.Own.Keys) { if ($free.Map.Contains($k)) { $free.Own[$k] = $St.Own[$k] } }
    foreach ($k in $St.Rows.Keys) { if ($inis -notcontains $k) { $free.Rows[$k] = $St.Rows[$k] } }
    foreach ($k in 'mode', 'mode_chosen', 'render_scale', 'render_scale_chosen') { $free.Ini.Remove($k) }
    $plan = Get-WishPlan $Wish $Pc $free
    foreach ($row in $plan.Set.Keys) { if ($row -ne 'mode') { $free.Map[$WishRows[$row].Key] = "$($plan.Set[$row])" } }
    $free.Ini['mode'] = $plan.Mode; $free.Ini['mode_chosen'] = '1'
    $to = Get-WishNow $Pc $free; $is = Get-WishNow $Pc $St
    return @(foreach ($row in $rows) {
            $s = Get-WishRowState $row $St
            if ($s.Who -ne 'hand') { continue }
            $other = switch ($row) {
                'mode' { "$($is.Mode)" -ne "$($to.Mode)" } 'scale' { $Pc.Scales -and [Math]::Abs([double]$is.Scale - [double]$to.Scale) -gt 0.01 } 'fg' { [bool]$is.Fg -ne [bool]$to.Fg } 'rt' { [bool]$is.Rt -ne [bool]$to.Rt }
                'cap' { $plan.Set.Contains('cap') -and "$($s.Value)" -ne "$($plan.Set['cap'])" }
                'extra' { $plan.Set.Contains('extra') -and "$($s.Value)".Trim().ToLowerInvariant() -notin '2', 'fastest' }
            }
            if ($other) { $row }
        })
}
function Get-WishStaysLine([string[]]$Rows, [string]$Language = '') {
    if (-not $Rows) { return '' }
    $names = @($Rows | ForEach-Object { Get-LauncherText $WishRows[$_].Label $WishRows[$_].English @() $Language })
    return (Get-TableText $WishMoreSaid 'stays' @($names -join ', ') $Language)
}
# What a click on another mode turns on without having been asked: generated frames, and no limit of the frame rate. $Was, $Is: Get-ModeExpectedValues.
function Get-ModeTurnsOnLine([string]$Mode, $Was, $Is, [string]$Language = '') {
    $free = "$($Is.FrameRate)" -eq 'uncapped'
    $fg = $Is.FgOn -eq $true -and ($free -or $Was.FgOn -ne $true)
    $key = if ($fg -and $free) { 'mode_both' } elseif ($fg) { 'mode_fg' } elseif ($free) { 'mode_free' } else { return '' }
    return (Get-TableText $WishMoreSaid $key @($Mode) $Language)
}

# The two lines on it.
function Get-WishSaid($Plan, [string]$Language = '') {
    $parts = @($Plan.Parts | ForEach-Object { Get-WishText $_.Key @($_.With | Where-Object { $null -ne $_ }) $Language })
    $why = Get-WishText $Plan.Why.Key @($Plan.Why.With | Where-Object { $null -ne $_ }) $Language
    # (A card that could not be read is not named.)
    $why = $why -replace '\s*\(\?\)', '' -replace '\(\?, ', '('
    if ($Plan.Kept.Count) { $why += ' ' + (Get-CpuText 'stays' @() $Language) }
    return @((Get-WishText 'chosen' @($parts -join ', ') $Language), $why)
}

# ---- "Like a PS5 Pro" (Native) -----------------------------------------------------------------------------------

# A PS5 Pro draws 2560x1440 and enlarges it to 4K (reports of Digital Foundry's analysis, November 2026). $null: not offered on this card.
# The same cards and sizes as the preset of that name in Native's F1 menu (panels\f1\base\rig.rs, pixels_like_a_pro); on a Radeon and with
# less than 12 GB rays stay off, so there it is not offered here. No card has been measured with it.
function Get-ProPlan([string]$Name, [int64]$CardMB, [int]$W = 0, [int]$H = 0) {
    if ($CardMB -lt 11400 -or $Name -notmatch '\bRTX\b') { return $null }
    $laptop = $Name -match '\b(?:Laptop|Mobile|Max-Q)\b'
    $most = 1.7e6
    if ($CardMB -ge 19456 -and -not $laptop -and $Name -match '\bRTX\s*[45]090\b') { $most = 3.7e6 }
    elseif ($CardMB -ge 15360 -and ($Name -match '\bRTX\s*[45]0[89]\d\b' -or (-not $laptop -and $Name -match '\bRTX\s*(?:3090|[45]07\d)\b'))) { $most = 2.8e6 }
    $four = $most -ge 2.8e6 -and $H -ge 2160
    $wide = if ($four) { 3840.0 } else { 2560.0 }; $high = $wide * 9 / 16
    # (Native makes the picture as wide or as high as the screen's shape.)
    if ($W -gt 0 -and $H -gt 0) { if ($W * 9 -gt $H * 16) { $wide = $high * $W / $H } else { $high = $wide * $H / $W } }
    $scale = 'performance'
    foreach ($s in @('native', 1.0), @('ultra quality', 0.77), @('quality', (2.0 / 3.0)), @('balanced', 0.58)) { if ($wide * $high * $s[1] * $s[1] -le $most) { $scale = $s[0]; break } }
    # What it raises above Series X's own, which has light at medium, reflections at low and the rays' structures at high (its shadows of the sun and of lamps
    # are at high by themselves). The structures take 200 MB more of the card's memory: only for the cards that draw the most. (picture.rs: FINER, STRUCTURES.)
    $finer = 'global_illumination_quality=high;reflection_quality=high' + $(if ($most -ge 2.8e6) { ';bvh_quality=ultra' })
    return @{ Size = $(if ($four) { '3840x2160' } else { '2560x1440' }); Scale = $scale; Finer = $finer }
}
# The Play page's line with these rows behind it, where rays are on. (What the player chose in either menu goes before all of the line.)
function Add-ProRows([string]$Line, $Plan) {
    if ($Plan -and $Plan.Finer -and ";$Line;" -like '*;ray_tracing=on;*') { return "$Line;$($Plan.Finer)" }
    return $Line
}
# Its mode: Series X at 1440p, with generated frames where the card has the memory for them and the screen the refreshes.
function Get-ProMode($Pc) { if ($Pc.CardMB -ge 15360 -and $Pc.Fg -and -not $Pc.FgHeld -and -not $Pc.SlowScreen) { '1' } else { '2' } }
function Test-ProOffered($Pc) { return [bool]($Pc.Native -and -not $Pc.Ram16 -and (Get-ProPlan $Pc.Gpu $Pc.CardMB)) }
# Whether it is what starts: chosen, and its mode still there as the launcher set it.
function Test-ProChosen([hashtable]$Ini, [string]$Mode) { return ("$($Ini['wish'])" -eq 'pro' -and $Mode -in '1', '2' -and "$((Get-OwnMarks $Ini)['mode'])" -eq $Mode) }
# What a click on it changes: the mode, also one chosen by hand (the click names all of it, and Undo brings that back), and what an earlier
# answer had set goes. Its size, scale and rays are said to Native at the start and stand in no file: Classic is not told.
function Get-ProChanges($Pc, $St) {
    $c = Get-WishChanges @{} $St -Whole
    $c['mode'] = Get-ProMode $Pc
    return $c
}
# Whether Ray Reconstruction or frame generation stays on after a preset answer (pro, fps, balanced, picture).
# Nothing is changed here. $NativeIni: Read-NativeKeptRows.Ini (empty when Classic or Native has not written settings.ini).
function Get-WishStayOn([hashtable]$Ini, $St, [string]$Engine = 'native', [string]$Mode = '', [int64]$CardMB = 0, [bool]$Radeon = $false, [hashtable]$NativeIni = @{}, [bool]$NativeFirstStart = $false) {
    if (-not $Ini -or "$($Ini['undo_about'])" -ne 'wish' -or "$($Ini['wish'])" -notin 'pro', 'fps', 'balanced', 'picture') { return $null }
    $wish = "$($Ini['wish'])"
    $m = if ($Mode) { $Mode } elseif ("$($Ini['mode'])") { "$($Ini['mode'])" } else { '3' }
    $nat = if ($NativeIni) { $NativeIni } else { @{} }
    $map = if ($St -and $St.Map) { $St.Map } else { @{} }
    $rows = if ($St -and $St.Rows) { $St.Rows } else { @{} }

    # Ray Reconstruction (only on NVIDIA when ray tracing is not off).
    $rr = $false; $rrFrom = ''
    $rtOff = $Radeon -or $m -eq '16' -or ($Engine -eq 'native' -and "$($nat['ray_tracing'])".Trim().ToLowerInvariant() -in 'off', '0')
    if (-not $rtOff -and $wish -ne 'pro') {
        $rtSt = if ($St) { (Get-WishRowState 'rt' $St).Value } else { '' }
        if ($rtSt -eq '0' -or (-not $rtSt -and $CardMB -gt 0 -and $CardMB -lt 11200)) { $rtOff = $true }
    }
    if (-not $rtOff) {
        $natRr = if ($Engine -eq 'native') { "$($nat['ray_reconstruction'])".Trim().ToLowerInvariant() } else { '' }
        if ($natRr -in 'on', '1') { $rr = $true; $rrFrom = 'native' }
        elseif ($natRr -notin 'off', '0') {
            $refl = ''
            foreach ($k in 'XIAOHU_REFL_RAYS_HIGH', 'VICTORY_REFL_RAYS_HIGH') { if ($map.Contains($k) -and "$($map[$k])".Trim() -ne '') { $refl = "$($map[$k])".Trim().ToLowerInvariant(); break } }
            if (-not $refl -and $rows.Contains('reflection_rays')) { $refl = "$($rows['reflection_rays'])".Trim().ToLowerInvariant() }
            $rrSh = ''
            foreach ($k in 'XIAOHU_DLSS_RR_SHADOWS', 'VICTORY_DLSS_RR_SHADOWS') { if ($map.Contains($k) -and "$($map[$k])".Trim() -ne '') { $rrSh = "$($map[$k])".Trim().ToLowerInvariant(); break } }
            if (-not $rrSh -and $rows.Contains('dlss_rr_shadows')) { $rrSh = "$($rows['dlss_rr_shadows'])".Trim().ToLowerInvariant() }
            $skipClassicRr = ($Engine -eq 'native' -and $NativeFirstStart -and "$($Ini['native_chose_rr'])" -ne '1')
            if (-not $skipClassicRr -and ($refl -in '3', 'reconstructed', 'rr' -or $rrSh -in '1', 'on', 'true', 'yes')) { $rr = $true; $rrFrom = 'classic' }
        }
    }

    # Frame generation (Native settings.ini > Classic victory-settings.txt / settings.ini > mode default).
    $fg = $false; $fgFrom = ''
    $natFg = if ($Engine -eq 'native') { "$($nat['frame_generation'])".Trim().ToLowerInvariant() } else { '' }
    if ($natFg -in 'off', '0') { $fg = $false }
    elseif ($natFg -match '^(?:[2-6]x?|1|on)$') { $fg = $true; $fgFrom = 'native' }
    elseif (-not ($Engine -eq 'native' -and $Radeon)) {
        $classicFg = ''
        foreach ($k in 'VICTORY_MENU_FRAMEGEN', 'XIAOHU_FRAME_GENERATION', 'VICTORY_FRAME_GENERATION', 'XIAOHU_FRAMEGEN', 'XIAOHU_FRAMEGEN_X', 'VICTORY_FRAMEGEN', 'VICTORY_FRAMEGEN_X', 'VICTORY_FSR_FRAMEGEN', 'VICTORY_MVFG', 'GTA6_FRAMEGEN_X') {
            if ($map.Contains($k) -and "$($map[$k])".Trim() -ne '') { $classicFg = "$($map[$k])".Trim().ToLowerInvariant(); break }
        }
        if (-not $classicFg -and $rows.Contains('frame_generation')) { $classicFg = "$($rows['frame_generation'])".Trim().ToLowerInvariant() }
        if ($classicFg -in '0', 'off', 'false', 'no') { $fg = $false }
        elseif ($classicFg -match '^(?:[1-6]x?|on|true|yes)$') { if (-not ($Engine -eq 'native' -and $NativeFirstStart -and "$($Ini['native_chose_fg'])" -ne '1')) { $fg = $true; $fgFrom = 'classic' } }
        # (What the mode of the other answers brings was chosen just now, and the line above says so: "about twice as many pictures by frame generation".)
        elseif ($wish -eq 'pro' -and $m -notin '2', '16' -and -not $Radeon -and -not ($Engine -eq 'native' -and $CardMB -gt 0 -and $CardMB -le 8704)) { $fg = $true; $fgFrom = 'mode' }
    }

    if (-not $rr -and -not $fg) { return $null }
    $action = if ($rr -and $fg) { 'both' } elseif ($rr) { 'rr' } else { 'fg' }
    $fromClassic = ($Engine -eq 'native') -and (($rr -and $rrFrom -eq 'classic') -or ($fg -and $fgFrom -eq 'classic'))
    return @{ Rr = $rr; Fg = $fg; RrFrom = $rrFrom; FgFrom = $fgFrom; FromClassic = $fromClassic; Action = $action }
}
function Get-WishStayLine($Stay, [string]$Language = '') {
    if (-not $Stay -or -not $Stay.Action) { return '' }
    $line = Get-WishText "stay_$($Stay.Action)" @() $Language
    if ($Stay.FromClassic) { $line += ' ' + (Get-WishText 'stay_classic' @() $Language) }
    return $line
}

# ---- "How did it run?" ------------------------------------------------------------------------------------------

$HowMinutes = 5.0
# Whether to look at the last session at all: it ended by itself within the last three days, it was not asked about yet, and
# today there was no such question. A "Good" is left in peace for a week.
function Test-HowDue([hashtable]$Ini, $Summary, [datetime]$Now) {
    if (-not $Summary -or -not $Summary.HasRun -or $Summary.Kind -ne 'ok' -or -not $Summary.LogName) { return $false }
    if ($Summary.EndedAt -and ($Now - [datetime]$Summary.EndedAt).TotalDays -gt 3) { return $false }
    $today = $Now.ToString('yyyy-MM-dd', [Globalization.CultureInfo]::InvariantCulture)
    if ("$($Ini['how_day'])" -eq $today -or "$($Ini['how_log'])" -eq $Summary.LogName) { return $false }
    return -not ("$($Ini['how_rest'])" -and [string]::CompareOrdinal($today, "$($Ini['how_rest'])") -lt 0)
}

# The lines report.ps1 -Facts prints.
function ConvertFrom-RunFacts([string[]]$Lines) {
    $f = @{ Minutes = 0.0; Causes = @() }
    foreach ($l in $Lines) {
        if ($l -match '^minutes=([\d.]+)$') { $f.Minutes = [double]::Parse($Matches[1], [Globalization.CultureInfo]::InvariantCulture) }
        elseif ($l -match '^causes=(.+)$') { $f.Causes = @($Matches[1] -split ' ' | Where-Object { $_ }) }
    }
    return $f
}

# What is offered for an answer (slow, stutter, ugly). $Limit: Get-PlayLimit of that session; $Causes: what the report proves.
# Cause: what the log says. Set and Offer: the one change, row -> value; or End: why there is none.
function Get-HowOffer([string]$Answer, $Limit, [string[]]$Causes, $Pc, $St) {
    $now = Get-WishNow $Pc $St
    $kind = if ($Limit) { "$($Limit.Kind)" } else { '' }
    $fps = if ($Limit) { ([double]$Limit.Fps).ToString('0', [Globalization.CultureInfo]::InvariantCulture) } else { '0' }
    $out = @{ Cause = $null; Set = [ordered]@{}; Offer = $null; End = $null }
    $said = switch ($kind) { 'cap' { @{ Key = 'c_cap'; With = @(([double]$Limit.Cap).ToString('0.##', [Globalization.CultureInfo]::InvariantCulture)) } } 'card' { @{ Key = 'c_card'; With = @($fps) } } 'cpu' { @{ Key = 'c_cpu'; With = @($fps) } } default { @{ Key = 'c_none' } } }
    $heavy = $now.Mode -in '1', '2', '4', '6', '9'
    $weakPlan = Get-WishWeakPlan $Pc $St $now.Mode
    # The things to try, in turn: the first that would change something and that is free is offered.
    $down = @{ Row = 'scale'; Value = $(if ($now.Scale -gt 0.6) { 'balanced' } else { 'performance' }); Offer = 'o_scale_down'; When = $Pc.Scales -and $now.Scale -gt 0.51 }
    $rtOff = @{ Row = 'rt'; Value = '0'; Offer = 'o_rt_off'; When = $now.Rt }
    $mode3 = @{ Row = 'mode'; Value = '3'; Offer = 'o_mode_3'; When = $heavy -and -not $Pc.Ram16 }
    $weak = @{ Row = 'weak'; Value = '1'; Offer = 'o_weak'; When = -not $Pc.Native -and -not $now.Weak -and $weakPlan.Set.Count -gt 0 }
    $preset = @{ Row = 'preset'; Value = '1'; Offer = 'o_preset'; When = -not $Pc.Native -and -not $now.Weak -and -not $now.Preset }
    $fgOn = @{ Row = 'fg'; Value = '2'; Offer = 'o_fg'; When = -not $now.Fg -and $Pc.Fg -and -not $Pc.FgHeld -and $now.Mode -ne '16' -and -not $Pc.Card6 }
    $steps = @(); $end = $null
    if ($Answer -eq 'slow') {
        $out.Cause = $said
        switch ($kind) {
            'cap' {
                $to = if ($Limit.Cap -lt 60) { '60' } elseif ($Limit.Cap -lt 120) { '120' } else { '' }
                $steps = @(@{ Row = 'cap'; Value = $to; Offer = 'o_cap'; With = @($to); When = [bool]$to }); $end = 'e_card'
            }
            'cpu' { $steps = @($weak, $mode3, $fgOn); $end = 'e_cpu' }
            default { $steps = @($down, $rtOff, $mode3, $preset, $fgOn); $end = 'e_card' }
        }
    } elseif ($Answer -eq 'stutter') {
        if ($Causes -contains 'memory') {
            $out.Cause = @{ Key = 'c_memory' }; $end = 'e_memory'
            $steps = @(@{ Row = 'mode'; Value = '16'; Offer = 'o_mode_16'; When = $Pc.Ram16 -and $now.Mode -ne '16' })
        } elseif ($Causes -contains 'shaders') { $out.Cause = @{ Key = 'c_shaders' }; $end = 'e_shaders' }
        elseif ($Causes -contains 'others') { $out.Cause = @{ Key = 'c_others' }; $end = 'e_memory' }
        elseif ($Causes -contains 'card-memory') {
            $out.Cause = @{ Key = 'c_card_memory' }; $end = 'e_card_memory'
            $steps = @($rtOff, @{ Row = 'texture'; Value = '1'; Offer = 'o_texture'; When = -not $now.Card6 -and -not (Get-WishRowState 'texture' $St).Value })
        } elseif ($Causes -contains 'card' -and $kind -in 'card', 'both') {
            $out.Cause = @{ Key = 'c_card'; With = @($fps) }; $end = 'e_card'; $steps = @($down, $rtOff)
        } elseif ($kind -eq 'cpu') {
            $out.Cause = $said; $end = 'e_cpu'
            $weak.Offer = 'o_weak_stutter'; $steps = @($weak)
        } else { $end = 'e_stutter' }
    } elseif ($Answer -eq 'ugly') {
        if ($kind -eq 'card') { $out.Cause = $said } elseif ($kind -and [int]$Limit.Busy -gt 0 -and [int]$Limit.Busy -lt 85) { $out.Cause = @{ Key = 'c_room'; With = @([int]$Limit.Busy) } }
        $end = 'e_picture'
        $up = if ($now.Scale -lt 0.49) { 'performance' } elseif ($now.Scale -lt 0.57) { 'balanced' } elseif ($now.Scale -lt 0.66) { 'quality' } elseif ($now.Scale -lt 0.74 -and $Pc.Sharp) { 'ultraquality' } else { '' }
        $steps = @(@{ Row = 'scale'; Value = $up; Offer = 'o_scale_up'; When = $Pc.Scales -and $up }
            @{ Row = 'rt'; Value = '1'; Offer = 'o_rt_on'; When = $Pc.Rt -and -not $now.Rt -and $now.Mode -ne '16' }
            @{ Row = 'mode'; Value = '1'; Offer = 'o_mode_1'; When = $Pc.Fast -and $Pc.Many -and $Pc.RamMB -ge 30000 -and -not $heavy })
    } else { return $out }
    $hand = ''
    foreach ($s in $steps) {
        if (-not $s.When) { continue }
        if ((Get-WishRowState $s.Row $St).Who -eq 'hand') { if (-not $hand) { $hand = $s.Row }; continue }
        $out.Set[$s.Row] = $s.Value
        $out.Offer = @{ Key = $s.Offer; With = $(if ($s.With) { $s.With } elseif ($s.Row -eq 'scale') { @{ Label = "menu.choice.$($s.Value -replace '^ultraquality$', 'ultra_quality')"; English = ($s.Value -replace '^ultra', 'ultra ') } }) }
        return $out
    }
    $out.End = if ($hand) { @{ Key = 'e_hand'; With = @{ Label = $WishRows[$hand].Label; English = $WishRows[$hand].English } } } else { @{ Key = $end } }
    return $out
}

# One of its texts. (With: values, or the name of a row of the F1 menu in the player's language.)
function Get-HowText($Part, [string]$Language = '') {
    if (-not $Part) { return '' }
    $with = if ($Part.With -is [hashtable]) { @(Get-LauncherText $Part.With.Label $Part.With.English @() $Language) } else { @($Part.With | Where-Object { $null -ne $_ }) }
    return (Get-WishText $Part.Key $with $Language)
}

# ---- Writing it, and taking it back -----------------------------------------------------------------------------

$WishBackupName = 'victory-settings.backup-before-launcher.txt'
function Get-WishHash([string]$Path) {
    if (-not [IO.File]::Exists($Path)) { return '-' }
    $sha = [Security.Cryptography.SHA256]::Create()
    try { return ([BitConverter]::ToString($sha.ComputeHash([IO.File]::ReadAllBytes($Path))) -replace '-', '') } finally { $sha.Dispose() }
}

# The names behind the rows of $Set with their values, without those that are so already. $Whole: a new answer to the first
# question also takes back what an earlier answer set ('-').
function Get-WishChanges($Set, $St, [switch]$Whole) {
    $c = [ordered]@{}
    foreach ($row in $Set.Keys) {
        $s = Get-WishRowState $row $St
        if ($s.Who -eq 'hand' -or ($s.Who -eq 'own' -and $s.Value -ceq "$($Set[$row])")) { continue }
        $c[$WishRows[$row].Key] = "$($Set[$row])"
    }
    if ($Whole) { foreach ($row in $WishRows.Keys) { if (-not $Set.Contains($row) -and (Get-WishRowState $row $St).Who -eq 'own') { $c[$WishRows[$row].Key] = '-' } } }
    return $c
}

# Writes such changes into the settings file at $Path and launcher.ini in $Dir, with their marks and all that Undo needs.
# $Wish: the answer to the first question ('' leaves what is there). $About: wish or how, for what is said of it later.
# Throws where a file cannot be written; then nothing has changed.
function Save-WishChanges([string]$Path, [string]$Dir, $Changes, [string]$Wish = '', [string]$About = 'how', [string]$Engine = '') {
    $ini = Read-LauncherIni $Dir
    $own = Get-OwnMarks $ini
    $was = @{ Own = "$($ini['own'])"; Wish = "$($ini['wish'])"; NatRr = "$($ini['native_chose_rr'])"; NatFg = "$($ini['native_chose_fg'])" }
    $list = @()
    $lines = @($Changes.Keys | Where-Object { $_ -ne 'mode' })
    $before = $null; $had = [IO.File]::Exists($Path)
    $entries = if ($lines.Count) { Read-SettingsForChange $Path } else { $null }
    foreach ($name in $Changes.Keys) {
        $new = "$($Changes[$name])"
        if ($name -eq 'mode') {
            foreach ($k in 'mode', 'mode_chosen') {
                $to = if ($new -eq '-') { '-' } elseif ($k -eq 'mode') { $new } else { '1' }
                $list += "${k}:${to}:$(if ($ini.ContainsKey($k)) { $ini[$k] } else { '-' })"
                if ($to -eq '-') { $ini.Remove($k) } else { $ini[$k] = $to }
            }
        } else {
            $at = @($entries | Where-Object { $_.Kind -eq 'setting' -and $_.Name -ieq $name })
            $list += "${name}:${new}:$(if ($at.Count) { $at[$at.Count - 1].Value } else { '-' })"
            if ($new -eq '-') { while (Remove-SettingEntry $entries '' $name) { } } else { [void](Set-SettingEntry $entries $name $new) }
        }
        if ($new -eq '-') { $own.Remove($name) } else { $own[$name] = $new }
    }
    try {
        if ($lines.Count) {
            if ($had) { $before = [IO.File]::ReadAllBytes($Path); [IO.File]::WriteAllBytes((Join-Path $Dir $WishBackupName), $before) }
            Write-SettingsFile $Path $entries
        }
        Set-OwnMarks $ini $own
        if ($Wish) { $ini['wish'] = $Wish }
        # Choices made on the Play page while Native is selected count as choices for Native on its first start.
        if ($Engine -eq 'native') {
            foreach ($name in $Changes.Keys) {
                $nv = "$($Changes[$name])".Trim().ToLowerInvariant()
                if ($name -in 'VICTORY_MENU_FRAMEGEN', 'XIAOHU_FRAME_GENERATION', 'VICTORY_FRAME_GENERATION', 'XIAOHU_FRAMEGEN', 'XIAOHU_FRAMEGEN_X', 'VICTORY_FRAMEGEN', 'VICTORY_FRAMEGEN_X', 'GTA6_FRAMEGEN_X') {
                    if ($nv -notin '', '-', '0', 'off', 'false', 'no' -and $nv -match '^(?:[1-6]x?|on|true|yes)$') { $ini['native_chose_fg'] = '1' } else { $ini.Remove('native_chose_fg') }
                }
            }
            if ($Wish -eq 'pro' -and "$($Changes['mode'])" -eq '1') { $ini['native_chose_fg'] = '1' }
        }
        # (A click that wrote no line leaves the way back of the change before it alone: GitHub issue 40.)
        $keepsUndo = -not $list.Count -and "$($ini['undo'])"
        if (-not $keepsUndo) { foreach ($k in 'undo', 'undo_own', 'undo_wish', 'undo_about', 'undo_hash', 'undo_nat_chosen') { $ini.Remove($k) } }
        if ($keepsUndo) { $ini['undo_about'] = $About }
        if (-not $keepsUndo -and ($list.Count -or $Wish)) {
            $ini['undo'] = $list -join '|'; $ini['undo_own'] = $was.Own; $ini['undo_wish'] = $was.Wish; $ini['undo_about'] = $About
            $ini['undo_nat_chosen'] = "$($was.NatRr)|$($was.NatFg)"
            # Of the file as it is now, and whether there was one before; '' where it was not touched.
            $ini['undo_hash'] = if ($lines.Count) { "$(if ($had) { 'had' } else { 'new' }):$(Get-WishHash $Path)" } else { '' }
        }
        Write-LauncherIni $Dir $ini
    } catch {
        if ($lines.Count) { try { if ($had) { if ($before) { [IO.File]::WriteAllBytes($Path, $before) } } elseif ([IO.File]::Exists($Path)) { [IO.File]::Delete($Path) } } catch { } }
        throw
    }
}

# Puts back what was there before the last such change. Returns the names that stay, because the player has changed them since.
function Undo-WishChanges([string]$Path, [string]$Dir) {
    $ini = Read-LauncherIni $Dir
    if (-not $ini.ContainsKey('undo')) { return @() }
    $stay = @()
    $list = @("$($ini['undo'])" -split '\|' | Where-Object { $_ -match '^([A-Za-z0-9_]+):([^:]*):(.*)$' } | ForEach-Object { @{ Name = $Matches[1]; New = $Matches[2]; Old = $Matches[3] } })
    $lines = @($list | Where-Object { $_.Name -notlike 'mode*' })
    $backup = Join-Path $Dir $WishBackupName
    $ownNow = Get-OwnMarks $ini
    if ($lines.Count) {
        $hash = "$($ini['undo_hash'])" -split ':'
        # (A line without its mark was set by hand since, be it to the same value.)
        $byHand = @($lines | Where-Object { $_.New -ne '-' -and -not $ownNow.Contains($_.Name) } | ForEach-Object { $_.Name })
        if (-not $byHand.Count -and $hash.Count -eq 2 -and $hash[1] -eq (Get-WishHash $Path) -and $hash[1] -ne '-' -and ($hash[0] -eq 'new' -or [IO.File]::Exists($backup))) {
            if ($hash[0] -eq 'new') { [IO.File]::Delete($Path) } else { Write-AtomicBytes $Path ([IO.File]::ReadAllBytes($backup)) }
        } else {
            # Something else has changed in it since: line by line, and only those that still say what was set here.
            $entries = Read-SettingsFile $Path
            $map = (New-WishState $entries @{}).Map
            foreach ($l in $lines) {
                $now = if ($map.Contains($l.Name)) { "$($map[$l.Name])" } else { '-' }
                if ($now -cne $l.New -or $byHand -contains $l.Name) { $stay += $l.Name; continue }
                if ($l.Old -eq '-') { while (Remove-SettingEntry $entries '' $l.Name) { } } else { [void](Set-SettingEntry $entries $l.Name $l.Old) }
            }
            Write-SettingsFile $Path $entries
        }
    }
    $m = @($list | Where-Object { $_.Name -eq 'mode' })[0]
    if ($m) {
        $now = if ($ini.ContainsKey('mode')) { "$($ini['mode'])" } else { '-' }
        $mine = $ownNow.Contains('mode') -or $m.New -eq '-'
        if ($now -cne $m.New -or -not $mine) { $stay += 'mode' }
        else { foreach ($l in $list) { if ($l.Name -like 'mode*') { if ($l.Old -eq '-') { $ini.Remove($l.Name) } else { $ini[$l.Name] = $l.Old } } } }
    }
    $own = Get-OwnMarks @{ own = "$($ini['undo_own'])" }
    foreach ($n in $stay) { $own.Remove($n) }
    Set-OwnMarks $ini $own
    if ("$($ini['undo_wish'])") { $ini['wish'] = "$($ini['undo_wish'])" } else { $ini.Remove('wish') }
    if ($ini.ContainsKey('undo_nat_chosen')) {
        $nc = "$($ini['undo_nat_chosen'])" -split '\|', 2
        if ($nc.Count -eq 2) {
            if ($nc[0] -eq '1') { $ini['native_chose_rr'] = '1' } else { $ini.Remove('native_chose_rr') }
            if ($nc[1] -eq '1') { $ini['native_chose_fg'] = '1' } else { $ini.Remove('native_chose_fg') }
        }
    }
    Clear-WishUndo $ini $Dir
    Write-LauncherIni $Dir $ini
    return $stay
}

# The same bytes, through a file beside it: a crash never leaves half of it.
function Write-AtomicBytes([string]$Path, [byte[]]$Bytes) {
    $tmp = "$Path.$PID.tmp"
    try {
        [IO.File]::WriteAllBytes($tmp, $Bytes)
        if ([IO.File]::Exists($Path)) { [IO.File]::Replace($tmp, $Path, [NullString]::Value) } else { [IO.File]::Move($tmp, $Path) }
    } finally { if ([IO.File]::Exists($tmp)) { [IO.File]::Delete($tmp) } }
}

# There is nothing to take back any more ($Ini is changed, not written).
function Clear-WishUndo([hashtable]$Ini, [string]$Dir) {
    foreach ($k in 'undo', 'undo_own', 'undo_wish', 'undo_about', 'undo_hash', 'undo_nat_chosen') { $Ini.Remove($k) }
    try { $b = Join-Path $Dir $WishBackupName; if ([IO.File]::Exists($b)) { [IO.File]::Delete($b) } } catch { }
}

# The player has just set these names in the window: they are theirs from now on, also at the value we had given them.
function Clear-OwnMarks([string]$Dir, [string[]]$Names) {
    if ($script:ReadOnlyMode) { return }
    $ini = Read-LauncherIni $Dir
    $own = Get-OwnMarks $ini
    $gone = @($Names | Where-Object { $_ -and $own.Contains($_) })
    if (-not $gone.Count) { return }
    foreach ($n in $gone) { $own.Remove($n) }
    Set-OwnMarks $ini $own
    Write-LauncherIni $Dir $ini
}
