//! `truekeys.ini`: which keys drive which game actions, per player state.
//!
//! ```text
//! [options]
//! aim_key = Mouse2          # while held, the [aim] section is looked at first
//! tap_ms = 120              # how long a `tap:` target stays on
//! wheel_ms = 120            # how long one mouse-wheel notch holds its key
//! wheel_gap_ms = 130        # key up between two notches (at most 2 notches wait)
//! kind.9 = boat             # vehicle kind byte -> section
//!
//! [groups]                  # names for lists of targets
//! @LS_UP = MOVE_UD*-1 MOVE_UP_ONLY
//!
//! [foot]                    # parent: [common]
//! W = @LS_UP                # key = targets
//! Space = JUMP DIVE_ASCEND
//! H = tap:OPEN_WHEEL_MENU   # on for tap_ms from the press, however long the key is held
//! J = tap(0-300):A tap(200-320):B   # timed: on from..to ms after the press
//! LShift =                  # empty: the key does nothing here (parents are not asked)
//!
//! [car : vehicle]           # parent named after the colon; `: -` for none
//! ```
//!
//! Targets: `ACTION` (the game's `INPUT_` name without the prefix; value 1), `ACTION*v` (value v,
//! e.g. `MOVE_UD*-1`), `@GROUP`, `pad:BUTTON` (the old way: presses a pad input; `A B X Y LB RB
//! LS RS UP DOWN LEFT RIGHT MENU VIEW LT RT LS_UP LS_DOWN LS_LEFT LS_RIGHT RS_UP RS_DOWN RS_LEFT RS_RIGHT`), any of them after
//! `tap:` or `tap(from-to):`. Values of one action from several keys add up (W and S cancel out).
//!
//! Lookup for a key: the [aim] section first while the aim key is held on foot, then the state's section
//! and its parents. The first section that names the key decides. A state without a section of
//! its own uses `vehicle` (any vehicle state) or `common`.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Mouse wheel notches, after the virtual keys.
pub const WHEEL_UP: u16 = 0x100;
pub const WHEEL_DOWN: u16 = 0x101;

/// Pad inputs for `pad:` targets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pad {
    /// The game's pad-writer button index (2..=15).
    Button(u32),
    LeftTrigger,
    RightTrigger,
    /// Left stick direction, game axes (up = y -1).
    LeftStick(f32, f32),
    /// Right stick direction (up = y -1, as the weapon wheel's pointer).
    RightStick(f32, f32),
}

#[derive(Clone, Debug, PartialEq)]
pub enum What {
    /// Action name (no `INPUT_`), its index in the game's table once resolved, value.
    Action(String, Option<usize>, f32),
    Pad(Pad),
    /// A key pressed in the game's own input queue (an alias for a [native] key).
    Key(u16),
    /// `layer:name`: while on, the section `[name]` is looked at first.
    Layer(String),
    /// `level:+0.05` / `level:-0.05`: changes the throttle level by that much on each press (see
    /// [`LEVEL`]).
    Level(f32),
    /// `weapon:1`..`weapon:9` (a weapon slot: equips that slot's next item), `weapon:next` /
    /// `weapon:prev` (the next / previous weapon), on each press (weapons.rs).
    Weapon(WeaponOp),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WeaponOp {
    Slot(u8),
    Next,
    Prev,
}

/// An action value of `*level` (e.g. `VEH_ACCELERATE*level`): the action gets the trigger pressure
/// meter's level (0 to 1, 1 to begin with) instead of a fixed value. The pressure key + the mouse
/// set it, `level:` targets step it; it stays where it is set.
pub const LEVEL: f32 = f32::INFINITY;

#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub what: What,
    pub tap: bool,
    /// `short:` / `short(from-to):`: fires on key release if released before `hold_ms`.
    pub short: bool,
    /// `hold:`: held continuously once the key has been held for at least `hold_ms`.
    pub hold: bool,
    /// `tap(from-to):` ms after the press, or `short(from-to):` ms after release; (0, 0) = tap_ms.
    pub window: (u32, u32),
    /// `toggle:`: one press turns it on, the next off (off too when the player's state changes).
    pub toggle: bool,
}

impl Target {
    /// Whether an action gets the throttle level ([`LEVEL`]) for as long as the key is held.
    pub fn drives_level(&self) -> bool {
        !self.tap && matches!(self.what, What::Action(_, _, v) if v == LEVEL)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Section {
    pub name: String,
    pub parent: Option<String>,
    pub binds: Vec<(u16, Vec<Target>)>,
}

/// Which keys pitch and roll helicopters and planes (`fly_keys`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FlyKeys {
    /// Numpad only (`Num8` / `Num5` / `Num4` / `Num6`), as the file has it.
    #[default]
    Numpad,
    /// Numpad and arrow keys (`Up` / `Down` / `Left` / `Right` overlaid on `[heli]` and `[plane]`).
    Arrows,
}

/// What happens to the pad input the host gives the game (`host_pad`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostPad {
    /// Dropped, whatever it comes from.
    Ignore,
    /// Let through, whatever it comes from.
    Keep,
    /// Dropped while the keyboard and mouse are in use, let through while a controller is
    /// (device.rs).
    Auto,
}

/// How the mouse turns the camera (`[mouse]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraMode {
    /// The mouse added into the cameras' own look input, inside their update (camera.rs).
    Native,
    /// The game's own camera heading / pitch requests (camera.rs).
    Direct,
    /// The look actions (`LOOK_LR` / `LOOK_UD`), as a stick would set them.
    Look,
    /// The mod leaves the mouse alone.
    Off,
}

impl CameraMode {
    pub fn name(self) -> &'static str {
        match self {
            CameraMode::Native => "native",
            CameraMode::Direct => "direct",
            CameraMode::Look => "look",
            CameraMode::Off => "off",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mouse {
    pub camera: CameraMode,
    pub sensitivity: f32,
    pub aim_sensitivity: f32,
    pub vehicle_sensitivity: f32,
    pub invert_y: bool,
    /// Zoomed aim (scopes) turns slower, by the field of view.
    pub zoom_scale: bool,
    /// How far the mouse moves the weapon-wheel pointer.
    pub wheel_sensitivity: f32,
    /// Vertical turning relative to horizontal (1 = the same).
    pub vertical_sensitivity: f32,
    /// Zero the look's stick ramp after each look update (camera.rs NO_COAST).
    pub no_coast: bool,
    /// Menus: the item under the pointer gets the focus (menu.rs).
    pub menu_hover: bool,
    /// Menus: a left click only goes through over an item the pointer can focus.
    pub menu_click_on_item: bool,
    /// Menus: the Windows cursor shown and let move (hosts hide it and pin it for the mouse look).
    pub menu_cursor: bool,
    /// The Windows cursor stays in the game's window while the game is in front (confine.rs).
    pub confine_cursor: bool,
    /// The plug-in's own menu pointer (when the host hides the cursor): share of the window per
    /// mouse count, x 1920.
    pub menu_pointer_speed: f32,
    /// Relative phone navigation. 0 leaves the phone's input alone.
    pub phone_navigation_sensitivity: f32,
    /// Vehicles: the follow camera's auto-center (camera.rs): 0 on (the game's), 1 off, 2 auto
    /// (held for a moment after the mouse moves).
    pub vehicle_auto_center: u8,
    /// Vehicles: milliseconds until a held gas key gives full gas (gas.rs); 0: at once.
    pub gas_rise_ms: u16,
}

impl Default for Mouse {
    fn default() -> Self {
        Mouse {
            camera: CameraMode::Native,
            sensitivity: 1.0,
            aim_sensitivity: 0.7,
            vehicle_sensitivity: 1.0,
            invert_y: false,
            zoom_scale: true,
            wheel_sensitivity: 1.0,
            vertical_sensitivity: 1.0,
            no_coast: false,
            menu_hover: true,
            menu_click_on_item: true,
            menu_cursor: true,
            confine_cursor: true,
            menu_pointer_speed: 1.0,
            phone_navigation_sensitivity: 0.0,
            vehicle_auto_center: 1,
            gas_rise_ms: 0,
        }
    }
}

/// A screen of the game by what shows while it is open: the input context on top of its stack, a component of the HUD, a widget (0: not asked for).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScreenMarks {
    pub context: u32,
    pub hud: u32,
    pub widget: u32,
}

/// The list of saved games, for a file that names no `save_menu_screens`. Empty until a run has shown its marks (`log_reads = on`, SCREENID lines).
pub const SAVE_SCREENS: &[ScreenMarks] = &[];

/// Marks that show elsewhere too and tell nothing alone. Contexts: FrontendMenu, GameMenu. HUD: weapon wheel, pause menu, shop, the phone's two, its
/// camera, the map.
const EVERYDAY: [u32; 9] =
    [0x4418_DF2D, 0x0F1B_373C, 0x2C79_0E9C, 0x01C4_6AD2, 0x4CE0_2008, 0xC44A_10D7, 0x515F_8E76, 0x85F4_84DE, 0x8646_B488];

/// `ctx:1a2b3c4d+ui:5e6f7a8b hud:9c0d1e2f`: one screen a word, all of a word's marks at once.
fn screen_marks(text: &str) -> Result<Vec<ScreenMarks>, String> {
    let mut screens = Vec::new();
    for word in text.split_whitespace() {
        let bad = || alloc::format!("save_menu_screens: expected ctx:HEX, hud:HEX or ui:HEX, joined by +, got {word}");
        let mut marks = ScreenMarks::default();
        for part in word.split('+') {
            let (place, value) = part.split_once(':').ok_or_else(bad)?;
            let value = u32::from_str_radix(value.trim_start_matches("0x"), 16).ok().filter(|&v| v != 0).ok_or_else(bad)?;
            match place {
                "ctx" => marks.context = value,
                "hud" => marks.hud = value,
                "ui" => marks.widget = value,
                _ => return Err(bad()),
            }
        }
        if [marks.context, marks.hud, marks.widget].iter().all(|m| *m == 0 || EVERYDAY.contains(m)) {
            return Err(alloc::format!("save_menu_screens: {word} shows on other screens too; add a mark of its own"));
        }
        screens.push(marks);
    }
    Ok(screens)
}

#[derive(Clone, Debug)]
pub struct Config {
    pub sections: Vec<Section>,
    pub aim_key: Option<u16>,
    pub tap_ms: u64,
    pub hold_ms: u64,
    pub wheel_ms: u64,
    pub wheel_gap_ms: u64,
    /// `host_pad = ignore`: while the plug-in is on, the pad input the host gives the game (its
    /// own keyboard / mouse to controller mapping, or a controller) is dropped, so keys act only
    /// as truekeys.ini says. `keep`: the host's pad counts too. `auto`: as `ignore` until a
    /// controller is used, which then has the game until a key or the mouse is.
    pub host_pad: HostPad,
    /// `log = on`: truekeys writes a run log (`truekeys-run<N>.log`, the newest 10 kept). Off by
    /// default: writing it costs a little every frame something happens, and old runs add up.
    pub log: bool,
    /// `log_reads = on`: the run log says which actions the game starts / stops reading (finding
    /// what a new screen or minigame listens to).
    pub log_reads: bool,
    /// `save_menu = on`: the arrows, the wheel and the mouse work in the list of saved games (save_menu.rs), which is one of `save_menu_screens`.
    pub save_menu: bool,
    pub save_menu_screens: Vec<ScreenMarks>,
    /// The trigger pressure meter's key: while held, the mouse's up / down sets the meter (and
    /// doesn't turn the camera). None: no meter (`*level` stays at full).
    pub pressure_key: Option<u16>,
    /// Mouse counts for the meter to go from empty to full.
    pub pressure_counts: f32,
    /// Show the game's toast about the pressure key on each load into the world (toast.rs).
    pub pressure_note: bool,
    /// The game runs under VODKA (set by the installer's VODKA option): its own keyboard and
    /// mouse mode is switched off in the bindings file it uses (vodka.rs).
    pub vodka: bool,
    /// Actions whose analog value the meter scales whatever presses them (native keys too).
    /// `*level` targets use the meter as their value already.
    pub pressure_actions: Vec<String>,
    /// The world map: W A S D pan speed (screen pixels per second).
    pub map_pan_speed: f32,
    /// The world map's cursor: screen pixels per mouse count (at 1920 x 1080).
    pub map_cursor_speed: f32,
    /// The world map: mouse counts the left button may move and still be a click (a waypoint), not a drag.
    pub map_click_slop: i32,
    /// F8 recordings also watch the equipped weapon with hardware watchpoints (devtools.rs).
    pub write_watch: bool,
    /// The world map: a drag moves the map the other way / the wheel zooms the other way.
    pub map_drag_invert: bool,
    pub map_wheel_invert: bool,
    /// Actions the mod also writes into the game's own rows, for game code that reads those itself:
    /// a motorbike's and a bicycle's lean, unless the file names others.
    pub write_actions: Vec<String>,
    /// Action whose whole object is dumped 80 ms into every key press (SNAP lines).
    pub snap_action: Option<String>,
    /// Diagnostics: log the game code that reads this action (callers.rs).
    pub caller_action: Option<String>,
    /// Action whose counters/flags/value get hardware write watchpoints (WATCH lines).
    pub watch_action: Option<String>,
    /// Action whose bindings are searched for once (SCAN lines).
    pub scan_action: Option<String>,
    /// Rebinds: (action, source u32 for the binding at action+0x28).
    pub rebind: Vec<(String, u32)>,
    /// Action whose pointers are searched for in all memory (MEMSCAN lines).
    pub memscan_action: Option<String>,
    /// (action, other action): the action's first live source entry copied from the other's.
    pub rebind_copy: Vec<(String, String)>,
    /// Actions pressed through the game's own input entry (0x1441CBF80) instead of injected.
    pub native_actions: Vec<String>,
    /// Native keyboard bindings: (action, key code). The game's own keyboard device is attached
    /// to the player's controls and the key is put into the action's live source list.
    pub keybind: Vec<(String, u16)>,
    /// Xiaohu Native: `letters = place`: the file's letters are places on a US keyboard, not what the layout prints.
    pub by_place: bool,
    /// Which keys pitch and roll helicopters and planes (`fly_keys = numpad | arrows`).
    pub fly_keys: FlyKeys,
    /// Vehicle kind byte -> section name.
    pub kinds: Vec<(u8, String)>,
    pub mouse: Mouse,
}

impl Default for Config {
    fn default() -> Self {
        Config { sections: Vec::new(), aim_key: None, tap_ms: 120, hold_ms: 220, wheel_ms: 120, wheel_gap_ms: 130, host_pad: HostPad::Auto, log: false, log_reads: false, save_menu: false, save_menu_screens: SAVE_SCREENS.to_vec(), pressure_key: Some(0xA4), pressure_counts: 500.0, pressure_note: true, vodka: false, pressure_actions: Vec::new(), map_pan_speed: 600.0, map_cursor_speed: 1.0, map_click_slop: 30, write_watch: false, map_drag_invert: false, map_wheel_invert: false, write_actions: alloc::vec!["VEH_MOVE_UD".into()], snap_action: None, caller_action: None, watch_action: None, scan_action: None, rebind: Vec::new(), memscan_action: None, rebind_copy: Vec::new(), native_actions: Vec::new(), keybind: Vec::new(), by_place: false, fly_keys: FlyKeys::Numpad, kinds: Vec::new(), mouse: Mouse::default() }
    }
}

/// The ini name of a pad input.
pub fn pad_name(p: Pad) -> &'static str {
    PAD.iter().find(|(_, q)| *q == p).map_or("?", |(n, _)| n)
}

const PAD: &[(&str, Pad)] = &[
    ("LB", Pad::Button(0x2)),
    ("RB", Pad::Button(0x3)),
    ("Y", Pad::Button(0x4)),
    ("B", Pad::Button(0x5)),
    ("A", Pad::Button(0x6)),
    ("X", Pad::Button(0x7)),
    ("VIEW", Pad::Button(0x8)),
    ("LS", Pad::Button(0x9)),
    ("RS", Pad::Button(0xA)),
    ("MENU", Pad::Button(0xB)),
    ("UP", Pad::Button(0xC)),
    ("RIGHT", Pad::Button(0xD)),
    ("DOWN", Pad::Button(0xE)),
    ("LEFT", Pad::Button(0xF)),
    ("LT", Pad::LeftTrigger),
    ("RT", Pad::RightTrigger),
    ("LS_UP", Pad::LeftStick(0.0, -1.0)),
    ("LS_DOWN", Pad::LeftStick(0.0, 1.0)),
    ("LS_LEFT", Pad::LeftStick(-1.0, 0.0)),
    ("LS_RIGHT", Pad::LeftStick(1.0, 0.0)),
    ("RS_UP", Pad::RightStick(0.0, -1.0)),
    ("RS_DOWN", Pad::RightStick(0.0, 1.0)),
    ("RS_LEFT", Pad::RightStick(-1.0, 0.0)),
    ("RS_RIGHT", Pad::RightStick(1.0, 0.0)),
];

/// Key names (case does not matter) besides single letters/digits and F1-F24.
const KEYS: &[(&str, u16)] = &[
    ("Mouse1", 0x01),
    ("Mouse2", 0x02),
    ("Mouse3", 0x04),
    ("Mouse4", 0x05),
    ("Mouse5", 0x06),
    ("WheelUp", WHEEL_UP),
    ("WheelDown", WHEEL_DOWN),
    ("Backspace", 0x08),
    ("Tab", 0x09),
    ("Enter", 0x0D),
    ("Pause", 0x13),
    ("CapsLock", 0x14),
    ("Esc", 0x1B),
    ("Escape", 0x1B),
    ("Space", 0x20),
    ("PageUp", 0x21),
    ("PageDown", 0x22),
    ("End", 0x23),
    ("Home", 0x24),
    ("Left", 0x25),
    ("Up", 0x26),
    ("Right", 0x27),
    ("Down", 0x28),
    ("Insert", 0x2D),
    ("Delete", 0x2E),
    ("Num0", 0x60),
    ("Num1", 0x61),
    ("Num2", 0x62),
    ("Num3", 0x63),
    ("Num4", 0x64),
    ("Num5", 0x65),
    ("Num6", 0x66),
    ("Num7", 0x67),
    ("Num8", 0x68),
    ("Num9", 0x69),
    ("NumMul", 0x6A),
    ("NumAdd", 0x6B),
    ("NumSub", 0x6D),
    ("NumDecimal", 0x6E),
    ("NumDiv", 0x6F),
    ("LShift", 0xA0),
    ("RShift", 0xA1),
    ("LCtrl", 0xA2),
    ("RCtrl", 0xA3),
    ("LAlt", 0xA4),
    ("RAlt", 0xA5),
    ("Semicolon", 0xBA),
    ("Equals", 0xBB),
    ("Comma", 0xBC),
    ("Minus", 0xBD),
    ("Period", 0xBE),
    ("Slash", 0xBF),
    ("Grave", 0xC0),
    ("LBracket", 0xDB),
    ("Backslash", 0xDC),
    ("RBracket", 0xDD),
    ("Quote", 0xDE),
];

pub fn key_code(name: &str) -> Option<u16> {
    let name = name.trim();
    let b = name.as_bytes();
    if b.len() == 1 && b[0].is_ascii_alphanumeric() {
        return Some(u16::from(b[0].to_ascii_uppercase()));
    }
    if let Some(n) = name.strip_prefix(['F', 'f']).and_then(|n| n.parse::<u16>().ok()) {
        if (1..=24).contains(&n) {
            return Some(0x6F + n);
        }
    }
    KEYS.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|&(_, c)| c)
}

pub fn key_name(code: u16) -> String {
    match code {
        0x30..=0x39 | 0x41..=0x5A => String::from(char::from(code as u8)),
        0x70..=0x87 => alloc::format!("F{}", code - 0x6F),
        _ => KEYS.iter().find(|&&(_, c)| c == code).map_or_else(|| alloc::format!("vk{code:#x}"), |&(n, _)| String::from(n)),
    }
}

/// Mouse buttons (read from the OS, not the game's keyboard table).
pub fn is_mouse_button(code: u16) -> bool {
    matches!(code, 0x01 | 0x02 | 0x04 | 0x05 | 0x06)
}

fn parse_target(word: &str, groups: &[(String, Vec<Target>)], out: &mut Vec<Target>) -> Result<(), String> {
    if let Some(w) = word.strip_prefix("toggle:") {
        if w.starts_with("tap") || w.starts_with("short") || w.starts_with("hold:") || w.starts_with("toggle:") {
            return Err(alloc::format!("toggle: does not combine with tap:/short:/hold: ({word})"));
        }
        let start = out.len();
        parse_target(w, groups, out)?;
        for t in &mut out[start..] {
            t.toggle = true;
        }
        return Ok(());
    }
    if let Some(step) = word.strip_prefix("level:") {
        let d = step.trim_start_matches('+').parse::<f32>().ok().filter(|d| d.is_finite() && *d != 0.0 && d.abs() <= 1.0);
        let d = d.ok_or_else(|| alloc::format!("bad level step in {word} (level:+0.05 or level:-0.05)"))?;
        out.push(Target { what: What::Level(d), tap: false, short: false, hold: false, window: (0, 0), toggle: false });
        return Ok(());
    }
    if let Some(w) = word.strip_prefix("weapon:") {
        let op = match w.to_ascii_lowercase().as_str() {
            "next" => WeaponOp::Next,
            "prev" => WeaponOp::Prev,
            n => match n.parse::<u8>() {
                Ok(k @ 1..=9) => WeaponOp::Slot(k),
                _ => return Err(alloc::format!("bad weapon target {word} (weapon:1 to weapon:9, weapon:next, weapon:prev)")),
            },
        };
        out.push(Target { what: What::Weapon(op), tap: false, short: false, hold: false, window: (0, 0), toggle: false });
        return Ok(());
    }
    if let Some(name) = word.strip_prefix("layer:") {
        if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-') {
            return Err(alloc::format!("bad layer name in {word}"));
        }
        out.push(Target { what: What::Layer(name.to_ascii_lowercase()), tap: false, short: false, hold: false, window: (0, 0), toggle: false });
        return Ok(());
    }
    let parse_window = |times: &str, kind: &str| -> Result<(u32, u32), String> {
        let bad = || alloc::format!("bad {kind} times in {word} ({kind}(from-to): in ms, from < to)");
        let (from, to) = times.split_once('-').ok_or_else(bad)?;
        let (from, to) = (from.trim().parse::<u32>().map_err(|_| bad())?, to.trim().parse::<u32>().map_err(|_| bad())?);
        if from >= to {
            return Err(bad());
        }
        Ok((from, to))
    };
    let (tap, short, hold, window, word) = if let Some(w) = word.strip_prefix("tap:") {
        (true, false, false, (0, 0), w)
    } else if let Some((times, w)) = word.strip_prefix("tap(").and_then(|r| r.split_once("):")) {
        (true, false, false, parse_window(times, "tap")?, w)
    } else if let Some(w) = word.strip_prefix("short:") {
        (false, true, false, (0, 0), w)
    } else if let Some((times, w)) = word.strip_prefix("short(").and_then(|r| r.split_once("):")) {
        (false, true, false, parse_window(times, "short")?, w)
    } else if let Some(w) = word.strip_prefix("hold:") {
        if w.starts_with("tap") || w.starts_with("short") || w.starts_with("hold:") || w.starts_with("toggle:") {
            return Err(alloc::format!("hold: does not combine with tap:/short:/toggle: ({word})"));
        }
        (false, false, true, (0, 0), w)
    } else {
        (false, false, false, (0, 0), word)
    };
    if let Some(g) = word.strip_prefix('@') {
        let list = groups
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(g))
            .ok_or_else(|| alloc::format!("unknown group @{g}"))?;
        for t in &list.1 {
            let timed = tap || short;
            out.push(Target {
                what: t.what.clone(),
                tap: tap || t.tap,
                short: short || t.short,
                hold: hold || t.hold,
                window: if timed { window } else { t.window },
                toggle: t.toggle,
            });
        }
        return Ok(());
    }
    if let Some(kname) = word.strip_prefix("key:") {
        let code = key_code(kname).ok_or_else(|| alloc::format!("unknown key {kname}"))?;
        out.push(Target { what: What::Key(code), tap, short, hold, window, toggle: false });
        return Ok(());
    }
    if let Some(p) = word.strip_prefix("pad:") {
        let pad = PAD
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(p))
            .ok_or_else(|| alloc::format!("unknown pad input {p}"))?;
        out.push(Target { what: What::Pad(pad.1), tap, short, hold, window, toggle: false });
        return Ok(());
    }
    let (name, value) = match word.split_once('*') {
        Some((n, "level")) => (n, LEVEL),
        Some((n, v)) => (n, v.parse::<f32>().map_err(|_| alloc::format!("bad value in {word}"))?),
        None => (word, 1.0),
    };
    let name = name.strip_prefix("INPUT_").unwrap_or(name);
    if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
        return Err(alloc::format!("bad action name {word}"));
    }
    out.push(Target { what: What::Action(canonical_action(name), None, value), tap, short, hold, window, toggle: false });
    Ok(())
}

/// The game's action table (index, name hash, INPUT_ name where known).
const ACTION_TABLE: &str = include_str!("../../../data/actions.tsv");

/// An action name as the code compares it, upper case: `ID_<hex>` (an action by its index) becomes
/// the action's name when data/actions.tsv has one, so `ID_132` and `VEH_ARTICULATED_ARM_MOVE_UD`
/// are the same action everywhere (files written before the name was known keep working).
pub fn canonical_action(name: &str) -> String {
    let up = name.trim_start_matches("INPUT_").to_ascii_uppercase();
    let Some(index) = up.strip_prefix("ID_").and_then(|h| usize::from_str_radix(h, 16).ok()) else { return up };
    ACTION_TABLE
        .lines()
        .find_map(|line| {
            let mut f = line.split('\t');
            let i = usize::from_str_radix(f.next()?.trim_start_matches("0x"), 16).ok()?;
            (i == index).then(|| f.nth(1).map(str::trim).and_then(|n| n.strip_prefix("INPUT_")).filter(|n| !n.is_empty()).map(String::from))?
        })
        .unwrap_or(up)
}

fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| c.is_whitespace() || c == ',').filter(|w| !w.is_empty())
}

fn strip_comment(line: &str) -> &str {
    match line.find('#') {
        Some(i) => &line[..i],
        None => line,
    }
}

impl Config {
    /// The configuration in `text`, and one note per line not understood ("line N: why"). Lines
    /// not understood are left out; everything else still applies.
    pub fn parse(text: &str) -> (Config, Vec<String>) {
        let mut cfg = Config::default();
        let mut notes = Vec::new();
        // Groups first, so a binding can use a group defined further down.
        let mut groups: Vec<(String, Vec<Target>)> = Vec::new();
        let mut section = String::new();
        for (n, raw) in text.lines().enumerate() {
            let line = strip_comment(raw).trim();
            if let Some(h) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = String::from(h.split(':').next().unwrap_or("").trim());
                continue;
            }
            if section != "groups" || line.is_empty() {
                continue;
            }
            let Some((name, rest)) = line.split_once('=') else {
                notes.push(alloc::format!("line {}: expected @name = targets", n + 1));
                continue;
            };
            let name = name.trim().trim_start_matches('@');
            let mut list = Vec::new();
            for w in words(rest) {
                if let Err(e) = parse_target(w, &groups, &mut list) {
                    notes.push(alloc::format!("line {}: {e}", n + 1));
                }
            }
            groups.push((String::from(name), list));
        }
        let mut current: Option<usize> = None;
        let mut in_other = false;
        // Sections that name their parent (a missing implicit [common] is fine).
        let mut explicit: Vec<String> = Vec::new();
        for (n, raw) in text.lines().enumerate() {
            let line = strip_comment(raw).trim();
            if line.is_empty() {
                continue;
            }
            if let Some(h) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                let (name, parent) = match h.split_once(':') {
                    Some((a, b)) => (a.trim(), Some(b.trim())),
                    None => (h.trim(), None),
                };
                in_other = name == "options" || name == "groups" || name == "mouse" || name == "native";
                current = None;
                if in_other {
                    if name == "options" {
                        current = None;
                    }
                    section = String::from(name);
                    continue;
                }
                section = String::from(name);
                if parent.is_some() {
                    explicit.push(String::from(name));
                }
                let parent = match parent {
                    Some("-") | Some("") => None,
                    Some(p) => Some(String::from(p)),
                    None if name == "common" => None,
                    None => Some(String::from("common")),
                };
                if let Some(i) = cfg.sections.iter().position(|s| s.name == name) {
                    cfg.sections[i].parent = parent;
                    current = Some(i);
                } else {
                    cfg.sections.push(Section { name: String::from(name), parent, binds: Vec::new() });
                    current = Some(cfg.sections.len() - 1);
                }
                continue;
            }
            let Some((lhs, rhs)) = line.split_once('=') else {
                notes.push(alloc::format!("line {}: expected key = targets", n + 1));
                continue;
            };
            let (lhs, rhs) = (lhs.trim(), rhs.trim());
            if in_other {
                let r = match section.as_str() {
                    "options" => cfg.option(lhs, rhs),
                    "mouse" => cfg.mouse_option(lhs, rhs),
                    "native" => match key_code(lhs) {
                        Some(code) => {
                            for w in rhs.split(|c: char| c.is_whitespace() || c == ',').filter(|w| !w.is_empty()) {
                                // `ACTION-` / `ACTION+`: one half of an axis; the name is still canonical.
                                let (bare, half) = match w.strip_suffix('-').or_else(|| w.strip_suffix('+')) {
                                    Some(b) => (b, &w[b.len()..]),
                                    None => (w, ""),
                                };
                                cfg.keybind.push((alloc::format!("{}{half}", canonical_action(bare)), code));
                            }
                            Ok(())
                        }
                        None => Err(alloc::format!("unknown key {lhs}")),
                    },
                    _ => Ok(()),
                };
                if let Err(e) = r {
                    notes.push(alloc::format!("line {}: {e}", n + 1));
                }
                continue;
            }
            let Some(sec) = current else {
                notes.push(alloc::format!("line {}: binding outside a section", n + 1));
                continue;
            };
            let Some(code) = key_code(lhs) else {
                notes.push(alloc::format!("line {}: unknown key {lhs}", n + 1));
                continue;
            };
            let mut targets = Vec::new();
            for w in words(rhs) {
                if let Err(e) = parse_target(w, &groups, &mut targets) {
                    notes.push(alloc::format!("line {}: {e}", n + 1));
                }
            }
            let binds = &mut cfg.sections[sec].binds;
            match binds.iter_mut().find(|(c, _)| *c == code) {
                Some(b) => b.1 = targets,
                None => binds.push((code, targets)),
            }
        }
        for s in &cfg.sections {
            if let Some(p) = &s.parent {
                if explicit.contains(&s.name) && !cfg.sections.iter().any(|o| &o.name == p) {
                    notes.push(alloc::format!("[{}]: parent [{}] does not exist", s.name, p));
                }
            }
        }
        cfg.apply_fly_keys(&groups);
        if cfg.by_place {
            cfg.turn_letters(truekeys_host::xiaohu_native::letter_here);
        }
        (cfg, notes)
    }

    /// The native key for a button of the door / safe keypad, by its binding id: hidden mappings on
    /// one D-pad direction each, made when a keypad opens. They go to W / S / A / D instead of the
    /// arrows: the player can't walk while a keypad is open, and Space presses the digit. Its left
    /// (0x2014A) would otherwise go with the other D-pad-left-only mappings to the radio menu's key (F15).
    /// (Xiaohu Native: `here` as for [`Self::turn_letters`], where the file's letters are places.)
    pub fn keypad_key(&self, binding: u32, here: impl Fn(u16) -> u16) -> Option<u16> {
        const KEYPAD_BY_BINDING: [(u32, u16); 4] = [(0x201F6, 0x57), (0x2010E, 0x53), (0x2014A, 0x41), (0x20269, 0x44)];
        let (_, key) = KEYPAD_BY_BINDING.into_iter().find(|&(b, _)| b == binding)?;
        Some(if self.by_place { here(key) } else { key })
    }

    /// `fly_keys = arrows`: lays Up / Down / Left / Right onto `[heli]` and `[plane]` for pitch
    /// and roll (numpad keys keep working; a player's own arrow line in either section wins).
    /// Prepended so on-screen prompts pick the arrow keys while flying.
    fn apply_fly_keys(&mut self, groups: &[(String, Vec<Target>)]) {
        if self.fly_keys != FlyKeys::Arrows {
            return;
        }
        const OVERLAY: [(u16, &str, &str); 4] = [
            (0x26, "PITCH_DOWN", "VEH_FLY_PITCH_UD*-1 VEH_FLY_PITCH_DOWN_ONLY VEH_PLANE_PITCH_UD*-1 VEH_PLANE_PITCH_DOWN_ONLY VEH_MOVE_UD*-1 MOVE_UD*-1"),
            (0x28, "PITCH_UP", "VEH_FLY_PITCH_UD VEH_FLY_PITCH_UP_ONLY VEH_PLANE_PITCH_UD VEH_PLANE_PITCH_UP_ONLY VEH_MOVE_UD MOVE_UD"),
            (0x25, "ROLL_LEFT", "VEH_FLY_ROLL_LR*-1 VEH_FLY_ROLL_LEFT_ONLY VEH_PLANE_ROLL_LR*-1 VEH_PLANE_ROLL_LEFT_ONLY VEH_MOVE_LR*-1 MOVE_LR*-1"),
            (0x27, "ROLL_RIGHT", "VEH_FLY_ROLL_LR VEH_FLY_ROLL_RIGHT_ONLY VEH_PLANE_ROLL_LR VEH_PLANE_ROLL_RIGHT_ONLY VEH_MOVE_LR MOVE_LR"),
        ];
        let mut resolved: Vec<(u16, Vec<Target>)> = Vec::with_capacity(4);
        for &(code, group, fallback) in &OVERLAY {
            let targets = if let Some((_, list)) = groups.iter().find(|(n, _)| n.eq_ignore_ascii_case(group)) {
                list.clone()
            } else {
                let mut list = Vec::new();
                for w in words(fallback) {
                    let _ = parse_target(w, groups, &mut list);
                }
                list
            };
            resolved.push((code, targets));
        }
        for section in &mut self.sections {
            if !matches!(section.name.as_str(), "heli" | "plane") {
                continue;
            }
            let mut extra = Vec::new();
            for (code, targets) in &resolved {
                if !section.binds.iter().any(|(c, _)| c == code) {
                    extra.push((*code, targets.clone()));
                }
            }
            if !extra.is_empty() {
                section.binds.splice(0..0, extra);
            }
        }
    }

    /// Xiaohu Native: every key of the file's, with `here` saying which one this keyboard has at the place of a letter.
    fn turn_letters(&mut self, here: impl Fn(u16) -> u16) {
        for key in self.aim_key.iter_mut().chain(&mut self.pressure_key).chain(self.keybind.iter_mut().map(|(_, key)| key)) {
            *key = here(*key);
        }
        for (key, targets) in self.sections.iter_mut().flat_map(|section| &mut section.binds) {
            *key = here(*key);
            for target in targets {
                if let What::Key(key) = &mut target.what {
                    *key = here(*key);
                }
            }
        }
    }

    fn option(&mut self, key: &str, value: &str) -> Result<(), String> {
        let ms = || value.parse::<u64>().map_err(|_| alloc::format!("{key}: expected milliseconds"));
        match key {
            _ if key.eq_ignore_ascii_case("letters") => {
                self.by_place = match value.to_ascii_lowercase().as_str() {
                    "place" => true,
                    "written" => false,
                    _ => return Err(alloc::format!("letters: expected place or written, not {value}")),
                }
            }
            _ if key.eq_ignore_ascii_case("fly_keys") => {
                self.fly_keys = match value.to_ascii_lowercase().as_str() {
                    "numpad" | "off" => FlyKeys::Numpad,
                    "arrows" | "both" => FlyKeys::Arrows,
                    _ => return Err(alloc::format!("fly_keys: expected numpad or arrows, not {value}")),
                }
            }
            "aim_key" if value.is_empty() => self.aim_key = None,
            "aim_key" => self.aim_key = Some(key_code(value).ok_or_else(|| alloc::format!("unknown key {value}"))?),
            "tap_ms" => self.tap_ms = ms()?,
            "hold_ms" => self.hold_ms = ms()?,
            "wheel_ms" => self.wheel_ms = ms()?,
            "wheel_gap_ms" => self.wheel_gap_ms = ms()?,
            // Gone (the throttle level is the pressure meter now, which stays where it is set);
            // still read so older files load without a note.
            "throttle_reset_ms" => {
                ms()?;
            }
            "pressure_key" if value.is_empty() => self.pressure_key = None,
            "pressure_key" => self.pressure_key = Some(key_code(value).ok_or_else(|| alloc::format!("unknown key {value}"))?),
            "pressure_counts" => {
                self.pressure_counts = value.parse::<f32>().ok().filter(|v| v.is_finite() && (20.0..=20_000.0).contains(v)).ok_or_else(|| alloc::format!("{key}: expected 20-20000 mouse counts"))?
            }
            "pressure_note" => {
                self.pressure_note = match value.to_ascii_lowercase().as_str() {
                    "on" => true,
                    "off" => false,
                    _ => return Err(alloc::format!("pressure_note: expected on or off, not {value}")),
                }
            }
            "vodka" => {
                self.vodka = match value.to_ascii_lowercase().as_str() {
                    "on" => true,
                    "off" => false,
                    _ => return Err(alloc::format!("vodka: expected on or off, not {value}")),
                }
            }
            "pressure_actions" => {
                self.pressure_actions = value
                    .split(|c: char| c.is_whitespace() || c == ',')
                    .filter(|w| !w.is_empty())
                    .map(|w| w.trim_start_matches("INPUT_").to_uppercase())
                    .collect()
            }
            "map_pan_speed" | "map_cursor_speed" => {
                let v = value.parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0).ok_or_else(|| alloc::format!("{key}: expected a number above 0"))?;
                match key {
                    "map_pan_speed" => self.map_pan_speed = v,
                    _ => self.map_cursor_speed = v,
                }
            }
            "map_click_slop" => self.map_click_slop = value.parse::<i32>().ok().filter(|v| (0..=200).contains(v)).ok_or_else(|| alloc::format!("{key}: expected 0-200"))?,
            "write_watch" => {
                self.write_watch = match value.to_ascii_lowercase().as_str() {
                    "on" | "true" | "1" => true,
                    "off" | "false" | "0" => false,
                    _ => return Err(alloc::format!("write_watch: expected on or off")),
                }
            }
            "map_drag_invert" | "map_wheel_invert" => {
                let on = match value.to_ascii_lowercase().as_str() {
                    "on" | "true" | "1" | "yes" => true,
                    "off" | "false" | "0" | "no" => false,
                    _ => return Err(alloc::format!("{key}: expected on or off")),
                };
                if key == "map_drag_invert" { self.map_drag_invert = on } else { self.map_wheel_invert = on }
            }
            "save_menu_screens" => self.save_menu_screens = screen_marks(value)?,
            "log" | "log_reads" | "save_menu" => {
                let on = match value.to_ascii_lowercase().as_str() {
                    "on" | "true" | "1" => true,
                    "off" | "false" | "0" => false,
                    _ => return Err(alloc::format!("{key}: expected on or off, not {value}")),
                };
                match key {
                    "log" => self.log = on,
                    "log_reads" => self.log_reads = on,
                    _ => self.save_menu = on,
                }
            }
            "host_pad" => {
                self.host_pad = match value.to_ascii_lowercase().as_str() {
                    "auto" => HostPad::Auto,
                    "ignore" | "off" => HostPad::Ignore,
                    "keep" | "on" => HostPad::Keep,
                    _ => return Err(alloc::format!("host_pad: expected auto, ignore or keep, not {value}")),
                }
            }
            "memscan_action" if value.is_empty() => self.memscan_action = None,
            "memscan_action" => self.memscan_action = Some(value.trim_start_matches("INPUT_").to_uppercase()),
            "keybind" => {
                self.keybind.clear();
                for w in value.split_whitespace() {
                    let (a, kname) = w.split_once(':').ok_or_else(|| alloc::format!("keybind: expected ACTION:Key, got {w}"))?;
                    let code = key_code(kname).ok_or_else(|| alloc::format!("keybind: unknown key {kname}"))?;
                    self.keybind.push((a.trim_start_matches("INPUT_").to_uppercase(), code));
                }
            }
            "native_actions" => {
                self.native_actions = value
                    .split(|c: char| c.is_whitespace() || c == ',')
                    .filter(|w| !w.is_empty())
                    .map(|w| w.trim_start_matches("INPUT_").to_uppercase())
                    .collect()
            }
            "rebind_copy" => {
                self.rebind_copy.clear();
                for w in value.split_whitespace() {
                    let (a, b) = w.split_once('=').ok_or_else(|| alloc::format!("rebind_copy: expected ACTION=OTHER, got {w}"))?;
                    self.rebind_copy.push((a.trim_start_matches("INPUT_").to_uppercase(), b.trim_start_matches("INPUT_").to_uppercase()));
                }
            }
            "rebind" => {
                self.rebind.clear();
                for w in value.split_whitespace() {
                    let (a, v) = w.split_once(':').ok_or_else(|| alloc::format!("rebind: expected ACTION:0xSOURCE, got {w}"))?;
                    let v = u32::from_str_radix(v.trim_start_matches("0x"), 16).map_err(|_| alloc::format!("rebind: bad source {v}"))?;
                    self.rebind.push((a.trim_start_matches("INPUT_").to_uppercase(), v));
                }
            }
            "scan_action" if value.is_empty() => self.scan_action = None,
            "scan_action" => self.scan_action = Some(value.trim_start_matches("INPUT_").to_uppercase()),
            "watch_action" if value.is_empty() => self.watch_action = None,
            "watch_action" => self.watch_action = Some(value.trim_start_matches("INPUT_").to_uppercase()),
            "caller_action" if value.is_empty() => self.caller_action = None,
            "caller_action" => self.caller_action = Some(value.trim_start_matches("INPUT_").to_uppercase()),
            "snap_action" if value.is_empty() => self.snap_action = None,
            "snap_action" => self.snap_action = Some(value.trim_start_matches("INPUT_").to_uppercase()),
            "write_actions" => {
                self.write_actions = value
                    .split(|c: char| c.is_whitespace() || c == ',')
                    .filter(|w| !w.is_empty())
                    .map(|w| w.trim_start_matches("INPUT_").to_uppercase())
                    .collect()
            }
            k if k.starts_with("kind.") => {
                let kind = k[5..].parse::<u8>().map_err(|_| alloc::format!("{k}: expected kind.<0-255>"))?;
                self.kinds.retain(|(n, _)| *n != kind);
                self.kinds.push((kind, String::from(value)));
            }
            _ => return Err(alloc::format!("unknown option {key}")),
        }
        Ok(())
    }

    fn mouse_option(&mut self, key: &str, value: &str) -> Result<(), String> {
        let num = |lo: f32, hi: f32| {
            value
                .parse::<f32>()
                .ok()
                .filter(|v| v.is_finite() && (lo..=hi).contains(v))
                .ok_or_else(|| alloc::format!("{key}: expected a number {lo}-{hi}"))
        };
        let flag = || match value.to_ascii_lowercase().as_str() {
            "true" | "on" | "yes" | "1" => Ok(true),
            "false" | "off" | "no" | "0" => Ok(false),
            _ => Err(alloc::format!("{key}: expected true or false")),
        };
        let m = &mut self.mouse;
        match key {
            "camera" => {
                m.camera = match value {
                    "native" => CameraMode::Native,
                    "direct" => CameraMode::Direct,
                    "look" => CameraMode::Look,
                    "off" => CameraMode::Off,
                    _ => return Err(String::from("camera: expected native, direct, look or off")),
                }
            }
            "sensitivity" => m.sensitivity = num(0.05, 10.0)?,
            "aim_sensitivity" => m.aim_sensitivity = num(0.05, 10.0)?,
            "vehicle_sensitivity" => m.vehicle_sensitivity = num(0.05, 10.0)?,
            "wheel_sensitivity" => m.wheel_sensitivity = num(0.05, 10.0)?,
            "invert_y" => m.invert_y = flag()?,
            "vertical_sensitivity" => m.vertical_sensitivity = num(0.05, 10.0)?,
            "no_coast" => m.no_coast = flag()?,
            "menu_hover" => m.menu_hover = flag()?,
            "menu_click_on_item" => m.menu_click_on_item = flag()?,
            "menu_cursor" => m.menu_cursor = flag()?,
            "confine_cursor" => m.confine_cursor = flag()?,
            "menu_pointer_speed" => m.menu_pointer_speed = num(0.05, 10.0)?,
            "phone_navigation_sensitivity" => m.phone_navigation_sensitivity = num(0.0, 4.0)?,
            "zoom_scale" => m.zoom_scale = flag()?,
            "gas_rise_ms" => m.gas_rise_ms = num(0.0, 5000.0)? as u16,
            "vehicle_auto_center" => {
                m.vehicle_auto_center = match value.to_ascii_lowercase().as_str() {
                    "on" | "true" | "1" | "yes" => 0,
                    "off" | "false" | "0" | "no" => 1,
                    "auto" => 2,
                    _ => return Err(alloc::format!("{key}: expected on, off or auto")),
                }
            }
            _ => return Err(alloc::format!("unknown mouse setting {key}")),
        }
        Ok(())
    }

    fn index(&self, name: &str) -> Option<usize> {
        self.sections.iter().position(|s| s.name == name)
    }

    /// The section name for a vehicle kind byte, if the file names one.
    pub fn kind_section(&self, kind: u8) -> Option<&str> {
        self.kinds.iter().find(|(k, _)| *k == kind).map(|(_, s)| s.as_str())
    }

    /// Sections asked for a key in `state`, in order.
    pub fn chain(&self, state: &str, aim: bool) -> Vec<usize> {
        let mut out = Vec::new();
        if aim && state == "foot" {
            if let Some(i) = self.index("aim") {
                out.push(i);
            }
        }
        let vehicle_state = !matches!(state, "foot" | "menu" | "common");
        let start = self
            .index(state)
            .or_else(|| if vehicle_state { self.index("vehicle") } else { None })
            .or_else(|| if state == "menu" { None } else { self.index("common") });
        let mut at = start;
        while let Some(i) = at {
            if out.contains(&i) || out.len() > 12 {
                break;
            }
            out.push(i);
            at = self.sections[i].parent.as_deref().and_then(|p| self.index(p));
        }
        out
    }

    /// `chain` with the layers the held keys bring in front, and those layers' names (`on`: the
    /// layers already in it). A held layer's own keys can bring further ones, as a toggled layer's
    /// can (on foot: Left held = [radio], whose Mouse2 = layer:radio_tabs), so this looks again
    /// until no key adds one.
    pub fn with_held_layers(&self, mut chain: Vec<usize>, on: &[String], held: &[u16]) -> (Vec<usize>, Vec<String>) {
        let mut names: Vec<String> = Vec::new();
        loop {
            let before = names.len();
            for &c in held {
                for t in self.lookup(&chain, c).unwrap_or_default() {
                    if let (What::Layer(n), false) = (&t.what, t.toggle) {
                        if !on.contains(n) && !names.contains(n) {
                            names.push(n.clone());
                        }
                    }
                }
            }
            if names.len() == before {
                return (chain, names);
            }
            for n in &names[before..] {
                chain = self.with_layer(chain, n);
            }
        }
    }

    /// The mouse button of `down` (held for the game now) that `key` would let go of by opening
    /// [talk], whose clicks are the replies. Only that layer: the radio menu's Mouse2 is meant to
    /// take over a button that is already held.
    pub fn talk_takes(&self, chain: &[usize], key: u16, down: &[u16]) -> Option<u16> {
        let opens = self.lookup(chain, key)?.iter().any(|t| !t.toggle && matches!(&t.what, What::Layer(n) if n == "talk"));
        down.iter().copied().find(|&c| opens && c != key && is_mouse_button(c) && self.binds_in("talk", c))
    }

    /// `chain` with the [wheel] section in front (used while a key holds the pad's LB, the weapon
    /// wheel button), if the file has one.
    pub fn with_wheel(&self, mut chain: Vec<usize>) -> Vec<usize> {
        if let Some(i) = self.index("wheel") {
            chain.retain(|&c| c != i);
            chain.insert(0, i);
        }
        chain
    }

    /// Whether the file has a section `name`.
    pub fn has_section(&self, name: &str) -> bool {
        self.index(name).is_some()
    }

    /// The menu alias for its native extra option (Tab -> Y in the default bindings).
    pub fn menu_extra_alias(&self) -> Option<u16> {
        let (_, native) = self.keybind.iter().find(|(action, _)| action == "GAME_MENU_EXTRA_OPTION")?;
        self.sections[self.index("menu")?].binds.iter().find_map(|(key, targets)| {
            (targets.len() == 1 && !targets[0].tap && !targets[0].toggle
                && matches!(targets[0].what, What::Key(target) if target == *native)).then_some(*key)
        })
    }

    /// Whether the section `name` binds `key` itself.
    pub fn binds_in(&self, name: &str, key: u16) -> bool {
        self.index(name).is_some_and(|i| self.sections[i].binds.iter().any(|(c, _)| *c == key))
    }

    /// `chain` with the section `name` in front (a `layer:` that is on), if the file has one.
    pub fn with_layer(&self, mut chain: Vec<usize>, name: &str) -> Vec<usize> {
        if let Some(i) = self.index(name) {
            chain.retain(|&c| c != i);
            chain.insert(0, i);
        }
        chain
    }

    /// Whether `targets` hold the pad's LB (the weapon wheel button) while the key is down.
    pub fn holds_wheel(targets: &[Target]) -> bool {
        targets.iter().any(|t| {
            !t.tap
                && !t.short
                && match &t.what {
                    What::Pad(p) => *p == Pad::Button(0x2),
                    What::Key(_) | What::Layer(_) | What::Level(_) | What::Weapon(_) => false,
                    What::Action(n, _, _) => n == "OPEN_WHEEL_MENU",
                }
        })
    }

    /// What `key` does with the sections in `chain` (None: no section names it).
    pub fn lookup<'a>(&'a self, chain: &[usize], key: u16) -> Option<&'a [Target]> {
        for &i in chain {
            if let Some((_, t)) = self.sections[i].binds.iter().find(|(c, _)| *c == key) {
                return Some(t);
            }
        }
        None
    }

    /// When a passenger has the stock inherited vehicle wheel, borrow the
    /// native zoom keys for the binoculars. Preserve explicit unbinds, user
    /// overrides and all other wheel targets. Do not send the scope's extra tap.
    pub fn binocular_keys(&self, chain: &[usize]) -> Option<[u16; 2]> {
        let direction = |wheel, inherited: &str, zoom: &str| {
            if self.binds_in("passenger", wheel) {
                return None;
            }
            let [target] = self.lookup(chain, wheel)? else { return None };
            if target.tap || target.toggle || !matches!(&target.what, What::Action(a, _, v) if a == inherited && *v == 1.0) {
                return None;
            }
            let (_, key) = self.keybind.iter().find(|(a, _)| a == zoom)?;
            // Only reuse spare keys dedicated to zoom. A shared key would also
            // trigger its other native actions each time the wheel turns.
            ((0x7C..=0x87).contains(key) && self.keybind.iter().all(|(a, k)| k != key || a.starts_with("SNIPER_ZOOM_"))).then_some(*key)
        };
        let up = direction(WHEEL_UP, "VEH_SELECT_PREV_WEAPON", "SNIPER_ZOOM_IN_SECONDARY")?;
        let down = direction(WHEEL_DOWN, "VEH_SELECT_NEXT_WEAPON", "SNIPER_ZOOM_OUT_SECONDARY")?;
        (up != down).then_some([up, down])
    }

    /// Map panning follows the resolved on-foot layout, including groups and
    /// inherited bindings. Leave mouse gestures and explicit map actions alone.
    pub fn map_pan_keys(&self) -> [Option<u16>; 4] {
        let map = self.index("map");
        self.walk_keys_where(|key| map.is_some_and(|i| self.lookup(&[i], key).is_some_and(|targets| !targets.is_empty())))
    }

    /// The on-foot walk keys (up, down, left, right), from the resolved [foot] layout.
    pub fn walk_keys(&self) -> [Option<u16>; 4] {
        self.walk_keys_where(|_| false)
    }

    fn walk_keys_where(&self, skip: impl Fn(u16) -> bool) -> [Option<u16>; 4] {
        let foot = self.chain("foot", false);
        let mut keys = [None; 4];
        for key in self.keys() {
            if is_mouse_button(key) || key >= WHEEL_UP || skip(key) {
                continue;
            }
            for target in self.lookup(&foot, key).unwrap_or_default() {
                let What::Action(name, _, value) = &target.what else { continue };
                let direction = match name.as_str() {
                    "MOVE_UP_ONLY" => 0,
                    "MOVE_DOWN_ONLY" => 1,
                    "MOVE_LEFT_ONLY" => 2,
                    "MOVE_RIGHT_ONLY" => 3,
                    "MOVE_UD" if *value != 0.0 => usize::from(*value > 0.0),
                    "MOVE_LR" if *value != 0.0 => 2 + usize::from(*value > 0.0),
                    _ => continue,
                };
                keys[direction].get_or_insert(key);
            }
        }
        keys
    }

    /// The keys the list of saved games listens to on foot: up, down, take, back (W, S, Space and left Ctrl in the stock file).
    pub fn save_menu_keys(&self) -> [Option<u16>; 4] {
        let first = |action: &str| self.keybind.iter().find(|(a, _)| a == action).map(|&(_, key)| key);
        let [up, down, _, _] = self.walk_keys();
        [
            up.or_else(|| first("GAME_MENU_STICK_UP")),
            down.or_else(|| first("GAME_MENU_STICK_DOWN")),
            first("FRONTEND_ACCEPT"),
            first("FRONTEND_CANCEL"),
        ]
    }

    /// Which ATM amount actions the controls move to [`Config::atm_amount_keys`] on the amount
    /// screen: those still on their stock D-pad keys (Left / Right) in [native]. A player's own
    /// binding is left alone.
    pub fn atm_amount_moves(&self) -> [bool; 2] {
        let first = |action: &str| self.keybind.iter().find(|(a, _)| a == action).map(|&(_, k)| k);
        [("GAME_MENU_DECREASE_AMOUNT", 0x25), ("GAME_MENU_INCREASE_AMOUNT", 0x27)].map(|(a, stock)| first(a) == Some(stock))
    }

    /// The ATM amount screen's decrease / increase keys: walk left / right (A / D in the stock
    /// layout), so a remapped layout (Q / D on AZERTY) steps the amount with its own keys.
    pub fn atm_amount_keys(&self) -> [u16; 2] {
        let [_, _, left, right] = self.walk_keys();
        [left.unwrap_or(0x41), right.unwrap_or(0x44)]
    }

    /// The shop's previous-tab key: the key [menu] sends the native previous tab (F13) for,
    /// Q in the stock file. The shop runs on foot, where [menu] isn't looked at.
    pub fn shop_prev_tab_key(&self) -> u16 {
        const PREV_TAB: u16 = 0x7C;
        let Some(menu) = self.index("menu") else { return 0x51 };
        self.keys()
            .into_iter()
            .filter(|&key| !is_mouse_button(key) && key < WHEEL_UP && key != PREV_TAB)
            .find(|&key| {
                self.lookup(&[menu], key)
                    .is_some_and(|targets| targets.iter().any(|t| matches!(t.what, What::Key(PREV_TAB))))
            })
            .unwrap_or(0x51)
    }

    /// Every key named anywhere (the keys worth polling).
    pub fn keys(&self) -> Vec<u16> {
        let mut v: Vec<u16> = self.sections.iter().flat_map(|s| s.binds.iter().map(|(c, _)| *c)).collect();
        if let Some(a) = self.aim_key {
            v.push(a);
        }
        if let Some(p) = self.pressure_key {
            v.push(p);
        }
        v.extend(self.keybind.iter().map(|(_, c)| *c));
        v.sort_unstable();
        v.dedup();
        v
    }

    /// Fills in action indexes with `find` (name -> index); returns the names it could not find.
    pub fn resolve(&mut self, find: impl Fn(&str) -> Option<usize>) -> Vec<String> {
        let mut missing = Vec::new();
        for s in &mut self.sections {
            for (_, targets) in &mut s.binds {
                for t in targets {
                    if let What::Action(name, id, _) = &mut t.what {
                        *id = find(name);
                        if id.is_none() && !missing.contains(name) {
                            missing.push(name.clone());
                        }
                    }
                }
            }
        }
        missing
    }

    pub fn uses_pad(&self) -> bool {
        self.sections
            .iter()
            .any(|s| s.binds.iter().any(|(_, t)| t.iter().any(|t| matches!(t.what, What::Pad(_)))))
    }

    pub fn summary(&self) -> String {
        let mut s = String::new();
        for sec in &self.sections {
            let _ = core::fmt::Write::write_fmt(
                &mut s,
                format_args!(
                    "[{}{}] {} keys; ",
                    sec.name,
                    sec.parent.as_deref().map(|p| alloc::format!(" : {p}")).unwrap_or_default(),
                    sec.binds.len()
                ),
            );
        }
        s.trim_end_matches("; ").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
[options]
aim_key = Mouse2
tap_ms = 90
kind.9 = boat

[foot]
W = @LS_UP
Space = JUMP, DIVE_ASCEND
H = tap:OPEN_WHEEL_MENU
LShift =
Q = pad:RB

[groups]
@LS_UP = MOVE_UD*-1 MOVE_UP_ONLY

[common]
Esc = FRONTEND_PAUSE
LShift = SPRINT

[vehicle]
W = VEH_ACCELERATE

[car : vehicle]
Space = VEH_HANDBRAKE

[aim : -]
WheelUp = SNIPER_ZOOM_IN_SECONDARY
"#;

    #[test]
    fn the_gas_rises_only_if_the_file_says_so() {
        assert_eq!(Config::parse("").0.mouse.gas_rise_ms, 0);
        let (c, notes) = Config::parse("[mouse]\ngas_rise_ms = 750\n[car]\nW = VEH_ACCELERATE*level\nS = VEH_BRAKE\n");
        assert!(notes.is_empty() && c.mouse.gas_rise_ms == 750, "{notes:?}");
        let chain = c.chain("car", false);
        let drives = |key| c.lookup(&chain, key).unwrap().iter().any(Target::drives_level);
        assert!(drives(u16::from(b'W')) && !drives(u16::from(b'S')));
        assert_eq!(Config::parse("[mouse]\ngas_rise_ms = -5\n").1.len(), 1);
    }

    #[test]
    fn pressure_options() {
        let (c, notes) = Config::parse("[options]\nthrottle_reset_ms = 2000\n");
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(c.pressure_key, Some(0xA4), "LAlt unless the file says otherwise");
        assert!(c.keys().contains(&0xA4));
        let (c, notes) = Config::parse("[options]\npressure_key = RAlt\npressure_counts = 800\npressure_actions = INPUT_SCRIPT_RT, script_lt\n");
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(c.pressure_key, Some(0xA5));
        assert_eq!(c.pressure_counts, 800.0);
        assert_eq!(c.pressure_actions, ["SCRIPT_RT", "SCRIPT_LT"]);
        assert!(c.pressure_note, "on unless the file says otherwise");
        assert!(!Config::parse("[options]\npressure_note = off\n").0.pressure_note);
        assert!(!c.vodka, "off unless the installer's VODKA option set it");
        assert!(Config::parse("[options]\nvodka = on\n").0.vodka);
        let (c, _) = Config::parse("[options]\npressure_key =\n");
        assert_eq!(c.pressure_key, None);
        let (_, notes) = Config::parse("[options]\npressure_counts = 0\n");
        assert_eq!(notes.len(), 1);
    }

    #[test]
    fn parses_sections_groups_and_options() {
        let (c, notes) = Config::parse(SAMPLE);
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(c.aim_key, Some(0x02));
        assert_eq!(c.tap_ms, 90);
        assert_eq!(c.kind_section(9), Some("boat"));
        let foot = c.chain("foot", false);
        let w = c.lookup(&foot, key_code("W").unwrap()).unwrap();
        assert_eq!(w.len(), 2);
        assert_eq!(w[0].what, What::Action("MOVE_UD".into(), None, -1.0));
        assert!(c.lookup(&foot, key_code("H").unwrap()).unwrap()[0].tap);
        // Empty binding stops the lookup: LShift does nothing on foot although [common] binds it.
        assert_eq!(c.lookup(&foot, 0xA0), Some(&[][..]));
        assert_eq!(c.lookup(&foot, 0x1B).unwrap()[0].what, What::Action("FRONTEND_PAUSE".into(), None, 1.0));
        assert_eq!(c.lookup(&foot, key_code("Q").unwrap()).unwrap()[0].what, What::Pad(Pad::Button(3)));
        assert!(c.uses_pad());
    }

    #[test]
    fn map_pan_uses_foot_directions_only() {
        let (stock, notes) = Config::parse(include_str!("../../../config/truekeys.ini"));
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(stock.map_pan_keys(), [87, 83, 65, 68].map(Some));

        let text = "[groups]\n@UP = MOVE_UD*-1 MOVE_UP_ONLY\n[common]\nS = MOVE_DOWN_ONLY\n[foot]\nZ = @UP\nQ = MOVE_LR*-1\nD = MOVE_RIGHT_ONLY\n[car]\nA = MOVE_LEFT_ONLY\n[menu : -]\nQ = key:F13\n[map : -]\nD =\n";
        let (custom, notes) = Config::parse(text);
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(custom.map_pan_keys(), [90, 83, 81, 68].map(Some));
        let (reserved, _) = Config::parse(&alloc::format!("{text}Q = key:F13\n"));
        assert_eq!(reserved.map_pan_keys(), [Some(90), Some(83), None, Some(68)]);
    }

    #[test]
    fn shop_and_atm_keys_follow_the_layout() {
        let (stock, _) = Config::parse(include_str!("../../../config/truekeys.ini"));
        assert_eq!(stock.atm_amount_keys(), [0x41, 0x44]);
        assert_eq!(stock.shop_prev_tab_key(), 0x51);
        assert_eq!(stock.atm_amount_moves(), [true, true]);

        // AZERTY: walk on Z Q S D, previous tab moved to A.
        let text = "[foot]\nZ = MOVE_UP_ONLY\nQ = MOVE_LR*-1\nS = MOVE_DOWN_ONLY\nD = MOVE_LR\n[menu : -]\nA = key:F13\n";
        let (azerty, notes) = Config::parse(text);
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(azerty.atm_amount_keys(), [0x51, 0x44]);
        assert_eq!(azerty.shop_prev_tab_key(), 0x41);

        // Nothing walks left/right and no previous-tab alias: the stock keys.
        let (bare, _) = Config::parse("[foot]\nZ = MOVE_UP_ONLY\n[menu : -]\nMouse2 = key:F13\n");
        assert_eq!(bare.atm_amount_keys(), [0x41, 0x44]);
        assert_eq!(bare.shop_prev_tab_key(), 0x51);

        // The player's own amount keys stay theirs: only the one still on its D-pad key moves.
        let (own, _) = Config::parse("[native]\nPageUp = GAME_MENU_DECREASE_AMOUNT\nRight = GAME_MENU_INCREASE_AMOUNT\n");
        assert_eq!(own.atm_amount_moves(), [false, true]);
    }

    #[test]
    fn space_is_the_stock_accept_key() {
        let (stock, _) = Config::parse(include_str!("../../../config/truekeys.ini"));
        for action in ["FRONTEND_ACCEPT", "GAME_MENU_ACCEPT", "FRONTEND_RDOWN", "MAP_MENU_ACCEPT", "FEED_MESSAGE_ACCEPT",
            "PHONE_NOTIFICATION_ACCEPT", "SKIP_CUTSCENE"]
        {
            let keys: Vec<u16> = stock.keybind.iter().filter(|(a, _)| a == action).map(|&(_, k)| k).collect();
            assert_eq!(keys, [0x20], "{action}");
        }
        // [menu]: Enter and the left button press the native Space.
        let menu = stock.chain("menu", false);
        for key in [0x0D, 0x01] {
            assert!(stock.lookup(&menu, key).is_some_and(|t| t.iter().any(|t| t.what == What::Key(0x20))), "{key:#x}");
        }
    }

    #[test]
    fn chain_falls_back_and_overlays_aim() {
        let (c, _) = Config::parse(SAMPLE);
        let names = |v: Vec<usize>| v.into_iter().map(|i| c.sections[i].name.clone()).collect::<Vec<_>>();
        assert_eq!(names(c.chain("car", false)), ["car", "vehicle", "common"]);
        assert_eq!(names(c.chain("heli", false)), ["vehicle", "common"]);
        assert_eq!(names(c.chain("foot", true)), ["aim", "foot", "common"]);
        assert_eq!(names(c.chain("car", true)), ["car", "vehicle", "common"]);
        assert_eq!(names(c.chain("menu", false)), Vec::<String>::new());
        let car = c.chain("car", false);
        assert_eq!(c.lookup(&car, 0x1B).unwrap()[0].what, What::Action("FRONTEND_PAUSE".into(), None, 1.0));
    }

    #[test]
    fn notes_bad_lines_and_keeps_the_rest() {
        let (c, notes) = Config::parse("[foot]\nW = MOVE_UD*x\nNotAKey = JUMP\nSpace = JUMP @nope\n");
        assert_eq!(notes.len(), 3, "{notes:?}");
        let foot = c.chain("foot", false);
        assert_eq!(c.lookup(&foot, 0x20).unwrap().len(), 1);
    }

    #[test]
    fn timed_taps_parse() {
        let (c, notes) = Config::parse("[car]\nPeriod = tap(0-700):JUMP tap(450-570):DIVE tap:JUMP\n");
        assert!(notes.is_empty(), "{notes:?}");
        let t = c.lookup(&c.chain("car", false), key_code("Period").unwrap()).unwrap();
        assert_eq!((t[0].tap, t[0].window, &t[0].what), (true, (0, 700), &What::Action("JUMP".into(), None, 1.0)));
        assert_eq!((t[1].tap, t[1].window), (true, (450, 570)));
        assert_eq!((t[2].tap, t[2].window), (true, (0, 0)));
        let (_, notes) = Config::parse("[car]\nPeriod = tap(500-400):JUMP tap(x-1):JUMP tap(1-2:JUMP\n");
        assert_eq!(notes.len(), 3, "{notes:?}"); // one note per bad word
    }

    #[test]
    fn level_parses() {
        let (c, notes) = Config::parse("[car]\nW = VEH_ACCELERATE*level layer:throttle\n[throttle : -]\nWheelUp = level:+0.05\nWheelDown = level:-0.05\n");
        assert!(notes.is_empty(), "{notes:?}");
        let w = c.lookup(&c.chain("car", false), key_code("W").unwrap()).unwrap();
        assert_eq!(w[0].what, What::Action("VEH_ACCELERATE".into(), None, LEVEL));
        let chain = c.with_layer(c.chain("car", false), "throttle");
        let down = c.lookup(&chain, WHEEL_DOWN).unwrap();
        assert_eq!(down[0].what, What::Level(-0.05));
        let (_, notes) = Config::parse("[car]\nW = level:0 level:x level:+2\n");
        assert_eq!(notes.len(), 3, "{notes:?}");
    }

    #[test]
    fn talk_leaves_a_mouse_button_held_before_it() {
        let (c, _) = Config::parse(include_str!("../../../config/truekeys.ini"));
        let key = |n: &str| key_code(n).unwrap();
        let (e, rmb) = (key("E"), key("Mouse2"));
        // In a taxi: right mouse button (the driver's options), then E (skip the ride) (#43).
        for state in ["passenger", "car"] {
            let chain = c.chain(state, false);
            assert_eq!(c.talk_takes(&chain, e, &[rmb]), Some(rmb));
            // E first: the clicks after it are the replies.
            assert_eq!(c.talk_takes(&chain, e, &[]), None);
            assert_eq!(c.talk_takes(&chain, key("W"), &[rmb]), None);
            assert_eq!(c.with_held_layers(chain, &[], &[e]).1, ["talk"]);
        }
        // G talks to the driver there, as on foot; H is the negative reply.
        for (k, action) in [("G", "INTERACT_LOCKON_POS"), ("H", "INTERACT_LOCKON_NEG")] {
            let targets = c.lookup(&c.chain("passenger", false), key(k)).unwrap();
            assert!(targets.iter().any(|t| matches!(&t.what, What::Action(n, ..) if n == action)), "{k}");
        }
        // On foot: the radio menu still takes the aim button over, and E has no layer.
        let foot = c.chain("foot", true);
        assert_eq!(c.talk_takes(&foot, key("Left"), &[rmb]), None);
        assert_eq!(c.talk_takes(&foot, e, &[rmb]), None);
    }

    #[test]
    fn foot_radio_rail_with_the_aim_key_held() {
        let (c, _) = Config::parse(include_str!("../../../config/truekeys.ini"));
        let key = |n: &str| key_code(n).unwrap();
        let what = |chain: &[usize], n: &str| -> Vec<What> {
            c.lookup(chain, key(n)).unwrap_or_default().iter().map(|t| t.what.clone()).collect()
        };
        // Right click on foot is the aim key too; whichever order the keys come in.
        for held in [[key("Left"), key("Mouse2")], [key("Mouse2"), key("Left")]] {
            let (chain, names) = c.with_held_layers(c.chain("foot", true), &[], &held);
            assert_eq!(names, ["radio", "radio_tabs"]);
            assert!(what(&chain, "Left").contains(&What::Key(key("F15"))));
            assert!(matches!(&what(&chain, "WheelUp")[0], What::Action(n, ..) if n == "HUD_QUICK_SELECT_STICK_UP"));
        }
        // Without it: the stations. Aiming alone: X switches shoulder and the wheel zooms.
        let (chain, names) = c.with_held_layers(c.chain("foot", false), &[], &[key("Left")]);
        assert_eq!(names, ["radio"]);
        assert!(matches!(&what(&chain, "WheelUp")[0], What::Action(n, ..) if n == "HUD_QUICK_SELECT_AUDIO_SELECTION_PREV"));
        let (chain, names) = c.with_held_layers(c.chain("foot", true), &[], &[key("Mouse2")]);
        assert!(names.is_empty());
        assert_eq!(what(&chain, "X"), [What::Key(key("F16"))]);
        let shoulder: Vec<u16> = c.keybind.iter().filter(|(a, _)| a == "SWITCH_SHOULDER").map(|&(_, k)| k).collect();
        assert_eq!(shoulder, [key("F16")]);
        // The zoom only takes a native key: the wheel presses it, and no other key has it (#22).
        for (wheel, spare, action) in [("WheelUp", "F17", "SNIPER_ZOOM_IN_SECONDARY"), ("WheelDown", "F18", "SNIPER_ZOOM_OUT_SECONDARY")] {
            assert_eq!(what(&chain, wheel)[0], What::Key(key(spare)));
            let on: Vec<u16> = c.keybind.iter().filter(|(a, _)| a == action).map(|&(_, k)| k).collect();
            assert_eq!(on, [key(spare)]);
        }
        // Aim down the sight: its own native key, pressed by V and the wheel up while aiming; Shift
        // is sprint only, so sprint starts while aiming. V's camera view is a spare key, so V while
        // aiming doesn't switch the camera too.
        let on = |action: &str| -> Vec<u16> { c.keybind.iter().filter(|(a, _)| a == action).map(|&(_, k)| k).collect() };
        assert_eq!(on("ACCURATE_AIM"), [key("F19")]);
        assert_eq!(on("NEXT_CAMERA"), [key("F20")]);
        assert_eq!(on("SPRINT"), [key("LShift")]);
        assert_eq!(what(&chain, "V"), [What::Key(key("F19"))]);
        let up = c.lookup(&chain, key("WheelUp")).unwrap();
        assert!(up.iter().any(|t| t.tap && t.what == What::Key(key("F19"))));
        assert_eq!(what(&chain, "LShift"), []);
        let (foot, _) = c.with_held_layers(c.chain("foot", false), &[], &[]);
        assert_eq!(what(&foot, "V"), [What::Key(key("F20"))]);
    }

    #[test]
    fn toggle_and_layer_parse() {
        let (c, notes) = Config::parse("[car]\nQ = toggle:key:F15 toggle:layer:radio\n[radio : -]\nMouse1 = JUMP\n");
        assert!(notes.is_empty(), "{notes:?}");
        let t = c.lookup(&c.chain("car", false), key_code("Q").unwrap()).unwrap();
        assert_eq!((&t[0].what, t[0].toggle, t[0].tap), (&What::Key(0x7E), true, false));
        assert_eq!((&t[1].what, t[1].toggle), (&What::Layer("radio".into()), true));
        let chain = c.with_layer(c.chain("car", false), "radio");
        assert!(c.lookup(&chain, 0x01).is_some());
        assert!(c.lookup(&c.chain("car", false), 0x01).is_none());
        let (_, notes) = Config::parse("[car]\nQ = toggle:tap:JUMP layer:\n");
        assert_eq!(notes.len(), 2, "{notes:?}");
    }

    #[test]
    fn host_pad_modes() {
        assert_eq!(Config::parse("").0.host_pad, HostPad::Auto);
        for (text, mode) in [("auto", HostPad::Auto), ("ignore", HostPad::Ignore), ("off", HostPad::Ignore), ("keep", HostPad::Keep), ("on", HostPad::Keep)] {
            let (c, notes) = Config::parse(&alloc::format!("[options]\nhost_pad = {text}\n"));
            assert!(notes.is_empty(), "{notes:?}");
            assert_eq!(c.host_pad, mode, "{text}");
        }
        let (c, notes) = Config::parse("[options]\nhost_pad = both\n");
        assert_eq!((c.host_pad, notes.len()), (HostPad::Auto, 1), "{notes:?}");
    }

    #[test]
    fn the_save_list_is_off_and_known_only_by_marks_of_its_own() {
        let (stock, notes) = Config::parse(include_str!("../../../config/truekeys.ini"));
        assert!(notes.is_empty() && !stock.save_menu && stock.save_menu_screens == SAVE_SCREENS);
        let (c, notes) = Config::parse("[options]\nsave_menu = on\nsave_menu_screens = ctx:4418df2d+ui:0x12345678 hud:9c0d1e2f\n");
        assert!(notes.is_empty() && c.save_menu, "{notes:?}");
        assert_eq!(
            c.save_menu_screens,
            [ScreenMarks { context: 0x4418_DF2D, hud: 0, widget: 0x1234_5678 }, ScreenMarks { context: 0, hud: 0x9C0D_1E2F, widget: 0 }]
        );
        for wrong in ["ctx:4418df2d", "hud:01c46ad2+ctx:0f1b373c", "12345678", "ui:0", "page:12345678", "ui:save"] {
            let (c, notes) = Config::parse(&alloc::format!("[options]\nsave_menu_screens = {wrong}\n"));
            assert!(notes.len() == 1 && c.save_menu_screens == SAVE_SCREENS, "{wrong}");
        }
    }

    #[test]
    fn the_save_list_takes_the_keys_that_work_there() {
        let (c, _) = Config::parse(include_str!("../../../config/truekeys.ini"));
        assert_eq!(c.save_menu_keys(), [Some(0x57), Some(0x53), Some(0x20), Some(0xA2)]);
    }

    #[test]
    fn default_file_parses_cleanly() {
        let (c, notes) = Config::parse(include_str!("../../../config/truekeys.ini"));
        assert!(notes.is_empty(), "{notes:?}");
        for state in ["foot", "car", "motorbike", "bicycle", "boat", "heli", "plane", "passenger", "menu"] {
            assert!(!c.chain(state, false).is_empty(), "{state}");
        }
    }

    #[test]
    fn dpad_holds_have_both_halves() {
        // The phone and the radar: tap and hold on one key each, natively (the holds' hidden
        // mappings follow these actions' keys in the plug-in); neither key presses an arrow, and
        // the arrows don't press them.
        let (c, _) = Config::parse(include_str!("../../../config/truekeys.ini"));
        let (n, z) = (key_code("N").unwrap(), key_code("Z").unwrap());
        let on = |a: &str, k: u16| c.keybind.iter().any(|(n, kk)| n == a && *kk == k);
        assert!(on("PHONE", n), "PHONE on N");
        assert!(["SELECT_RADAR_MODE", "MAINTAIN_RADAR_MODE", "REVEAL_HUD"].iter().all(|a| on(a, z)), "radar on Z");
        for state in ["foot", "car"] {
            let chain = c.chain(state, false);
            for k in ["N", "Z", "Up", "Down"] {
                let presses = c.lookup(&chain, key_code(k).unwrap()).is_some_and(|t| t.iter().any(|t| matches!(t.what, What::Key(_))));
                assert!(!presses, "{state}: {k} presses no other key");
            }
        }
        // Flying: pitch / roll on the numpad only; the arrows keep their D-pad jobs.
        for state in ["heli", "plane"] {
            let chain = c.chain(state, false);
            for k in ["Up", "Down", "Left", "Right"] {
                assert!(c.lookup(&chain, key_code(k).unwrap()).is_none(), "{state}: {k} doesn't fly");
            }
            assert!(c.lookup(&chain, key_code("Num8").unwrap()).is_some(), "{state}: Num8 pitches");
        }
    }

    #[test]
    fn g_and_h_answer_with_or_without_aiming() {
        // The safe's "retry?" prompt asks for the lock-on replies while nobody is aiming.
        let (c, _) = Config::parse(include_str!("../../../config/truekeys.ini"));
        for (key, action) in [("G", "INTERACT_LOCKON_POS"), ("H", "INTERACT_LOCKON_NEG")] {
            for aiming in [false, true] {
                let t = c.lookup(&c.chain("foot", aiming), key_code(key).unwrap()).expect("bound on foot");
                assert!(t.iter().any(|t| matches!(&t.what, What::Action(n, ..) if n == action)), "{key}, aiming: {aiming}");
            }
        }
    }

    #[test]
    fn vehicle_e_talks_and_g_honks() {
        // In vehicles E locks on to a person (natively) and, held, makes the mouse buttons the
        // replies; the horn is on G. One key each: the lock-on is off the Up arrow.
        let (c, _) = Config::parse(include_str!("../../../config/truekeys.ini"));
        let on = |a: &str, k: &str| c.keybind.iter().any(|(n, kk)| n == a && *kk == key_code(k).unwrap());
        assert!(on("INTERACT_LOCKON_VEH", "E") && !on("INTERACT_LOCKON_VEH", "Up"));
        assert!(on("VEH_HORN", "G") && !on("VEH_HORN", "E"));
        // The boost needs the horn's action with it.
        for state in ["car", "motorbike"] {
            let t = c.lookup(&c.chain(state, false), key_code("B").unwrap()).expect("B in a vehicle");
            for action in ["VEH_CAR_BOOST", "VEH_HORN"] {
                assert!(t.iter().any(|t| matches!(&t.what, What::Action(n, _, v) if n == action && *v == 1.0)), "{state}: {action}");
            }
        }
        let e = key_code("E").unwrap();
        for state in ["car", "boat", "passenger"] {
            let t = c.lookup(&c.chain(state, false), e).expect("E in a vehicle");
            assert!(t.iter().any(|t| matches!(&t.what, What::Layer(n) if n == "talk")), "{state}");
        }
        // G answers what asks for the pad's A at the wheel, and H what asks for its X.
        for state in ["car", "motorbike", "boat"] {
            for (key, action) in [("G", "INTERACT_POS"), ("G", "VEH_HORN"), ("H", "INTERACT_NEG")] {
                let t = c.lookup(&c.chain(state, false), key_code(key).unwrap()).expect("bound in a vehicle");
                assert!(t.iter().any(|t| matches!(&t.what, What::Action(n, ..) if n == action)), "{state}: {key} {action}");
            }
        }
        for state in ["heli", "plane"] {
            let has_talk = c.lookup(&c.chain(state, false), e).is_some_and(|t| t.iter().any(|t| matches!(&t.what, What::Layer(n) if n == "talk")));
            assert!(!has_talk, "{state}: no talk layer");
        }
        let talk = c.with_layer(c.chain("car", false), "talk");
        for k in ["Mouse1", "Mouse2"] {
            assert!(c.binds_in("talk", key_code(k).unwrap()), "{k} replies");
            assert!(c.lookup(&talk, key_code(k).unwrap()).is_some());
        }
    }

    #[test]
    fn r_also_melees_on_foot() {
        // Doors and objects: R presses the punches' native key F23 too (on foot and aiming, which
        // falls through to [foot]); vehicles keep R as it was.
        let (c, _) = Config::parse(include_str!("../../../config/truekeys.ini"));
        let r = key_code("R").unwrap();
        for aim in [false, true] {
            let t = c.lookup(&c.chain("foot", aim), r).expect("R on foot");
            assert!(t.iter().any(|t| matches!(t.what, What::Key(k) if k == key_code("F23").unwrap())));
        }
        assert!(c.lookup(&c.chain("car", false), r).is_none());
        // Without a gun only a short press does: held, R belongs to the prompt that asks for it.
        for aim in [false, true] {
            let t = c.lookup(&c.with_layer(c.chain("foot", aim), "melee"), r).expect("[melee] R");
            assert!(t.len() == 1 && matches!(t[0].what, What::Key(k) if k == key_code("F23").unwrap()) && t[0].short && !t[0].tap, "{t:?}");
        }
    }

    #[test]
    fn left_click_punches_only_without_a_gun() {
        // The native left button only shoots / draws; [melee] (no firearm in hand) adds the punches
        // to it (native, on F23), aiming or not. With a gun out nothing else is on left click, so it never melees.
        let (c, _) = Config::parse(include_str!("../../../config/truekeys.ini"));
        let m1 = key_code("Mouse1").unwrap();
        let native: Vec<&str> = c.keybind.iter().filter(|(_, kc)| *kc == m1).map(|(n, _)| n.as_str()).collect();
        assert!(native.contains(&"ATTACK") && !native.iter().any(|n| n.starts_with("MELEE_ATTACK") || n.starts_with("MELEE_GRAPPLE_ATTACK")), "{native:?}");
        for aim in [false, true] {
            assert!(c.lookup(&c.chain("foot", aim), m1).is_none());
            // Unarmed the game reads the punches only from a native key: left click presses F23.
            let t = c.lookup(&c.with_layer(c.chain("foot", aim), "melee"), m1).expect("[melee] left click");
            assert!(t.iter().any(|t| matches!(t.what, What::Key(k) if k == key_code("F23").unwrap())));
        }
        let f23 = key_code("F23").unwrap();
        for a in ["MELEE_ATTACK", "MELEE_ATTACK_HOLD_ON", "MELEE_GRAPPLE_ATTACK"] {
            assert!(c.keybind.iter().any(|(n, kc)| *kc == f23 && n == a), "{a}");
        }
    }

    #[test]
    fn adjusting_the_cue_does_not_turn_the_shot() {
        // [pool_cue] in front: WASD are named there with nothing to send, aiming (A / D) or not.
        let (c, notes) = Config::parse(include_str!("../../../config/truekeys.ini"));
        assert!(notes.is_empty(), "{notes:?}");
        for aiming in [false, true] {
            let chain = c.with_layer(c.chain("foot", aiming), "pool_cue");
            for key in ["W", "A", "S", "D"] {
                assert!(c.lookup(&chain, key_code(key).unwrap()).is_some_and(|t| t.is_empty()), "{key}");
            }
        }
    }

    #[test]
    fn placing_the_cue_ball_does_not_walk() {
        // [pool_ball] in front, aiming or not: WASD send the ball's two axes and nothing else, both
        // of them never 0 (the game moves the ball only then).
        let (c, _) = Config::parse(include_str!("../../../config/truekeys.ini"));
        for aiming in [false, true] {
            let chain = c.with_layer(c.chain("foot", aiming), "pool_ball");
            for key in ["W", "A", "S", "D"] {
                let t = c.lookup(&chain, key_code(key).unwrap()).expect("bound");
                assert_eq!(t.len(), 2, "{key}");
                for ball in ["MINIGAME_POOL_REPOSITION_CUE_BALL_UD", "MINIGAME_POOL_REPOSITION_CUE_BALL_LR"] {
                    assert!(t.iter().any(|t| matches!(&t.what, What::Action(n, _, v) if n == ball && *v != 0.0)), "{key}: {ball}");
                }
            }
        }
    }

    #[test]
    fn unnamed_and_named_spellings_are_one_action() {
        assert_eq!(canonical_action("ID_132"), "VEH_ARTICULATED_ARM_MOVE_UD");
        assert_eq!(canonical_action("id_2fe"), "MINIGAME_POOL_REPOSITION_CUE_BALL_UD");
        assert_eq!(canonical_action("INPUT_jump"), "JUMP");
        assert_eq!(canonical_action("ID_34B"), "ID_34B"); // still unnamed
        let (a, _) = Config::parse("[native]\nNum8 = ID_132-\n[car]\nNum5 = ID_132\n");
        assert_eq!(a.keybind, [(String::from("VEH_ARTICULATED_ARM_MOVE_UD-"), key_code("Num8").unwrap())]);
        let t = a.lookup(&a.chain("car", false), key_code("Num5").unwrap()).unwrap();
        assert!(matches!(&t[0].what, What::Action(n, _, _) if n == "VEH_ARTICULATED_ARM_MOVE_UD"));
    }

    #[test]
    fn mouse_settings_parse() {
        let text = "# top\n[mouse]\n# how fast\nsensitivity = 1.0\ncamera = look\n\n[foot]\nW = JUMP\n";
        let (c, notes) = Config::parse(text);
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(c.mouse.camera, CameraMode::Look);
        assert!(c.lookup(&c.chain("foot", false), 0x57).is_some());
        assert_eq!(Config::parse("[mouse]\ncamera = off\n").0.mouse.camera, CameraMode::Off);
        assert_eq!(Config::parse("[mouse]\ncamera = native\n").0.mouse.camera, CameraMode::Native);
    }

    #[test]
    fn weapon_targets_parse() {
        let (c, notes) = Config::parse("[foot]\n1 = weapon:1\nWheelDown = weapon:next\nWheelUp = weapon:prev\n2 = weapon:0 weapon:x\n");
        assert_eq!(notes.len(), 2, "{notes:?}");
        let foot = c.chain("foot", false);
        assert_eq!(c.lookup(&foot, key_code("1").unwrap()).unwrap()[0].what, What::Weapon(WeaponOp::Slot(1)));
        assert_eq!(c.lookup(&foot, WHEEL_DOWN).unwrap()[0].what, What::Weapon(WeaponOp::Next));
        assert_eq!(c.lookup(&foot, WHEEL_UP).unwrap()[0].what, What::Weapon(WeaponOp::Prev));
    }

    #[test]
    fn new_mouse_settings_parse() {
        let (c, notes) = Config::parse("[mouse]\nvertical_sensitivity = 0.8\nno_coast = on\nmenu_hover = off\nmenu_click_on_item = false\nmenu_pointer_speed = 2\nphone_navigation_sensitivity = 0.33\n");
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(c.mouse.vertical_sensitivity, 0.8);
        assert!(c.mouse.no_coast && !c.mouse.menu_hover && !c.mouse.menu_click_on_item);
        assert_eq!(c.mouse.menu_pointer_speed, 2.0);
        assert_eq!(c.mouse.phone_navigation_sensitivity, 0.33);
    }

    #[test]
    fn short_and_hold_parse_and_foot_e_splits_pickup_from_carry() {
        let (c, notes) = Config::parse("[options]\nhold_ms = 250\n[foot]\nE = short:key:F21 short(115-195):key:F22 hold:key:F22\n");
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(c.hold_ms, 250);
        let t = c.lookup(&c.chain("foot", false), key_code("E").unwrap()).unwrap();
        assert_eq!(t.len(), 3);
        assert_eq!((t[0].short, t[0].hold, t[0].window, &t[0].what), (true, false, (0, 0), &What::Key(key_code("F21").unwrap())));
        assert_eq!((t[1].short, t[1].hold, t[1].window, &t[1].what), (true, false, (115, 195), &What::Key(key_code("F22").unwrap())));
        assert_eq!((t[2].short, t[2].hold, t[2].window, &t[2].what), (false, true, (0, 0), &What::Key(key_code("F22").unwrap())));
        let (_, notes) = Config::parse("[foot]\nE = short(200-100):key:F21 hold:tap:JUMP toggle:short:key:F21\n");
        assert_eq!(notes.len(), 3, "{notes:?}");

        // Default bindings: PICKUP (LB) and carry/loot/interact (Y / D-pad right) use separate
        // spare native keys F21 / F22, PROMPT_PAGE_NEXT is on Q (on-foot RB), and [foot] E splits
        // short press vs hold cleanly.
        let (def, notes) = Config::parse(include_str!("../../../config/truekeys.ini"));
        assert!(notes.is_empty(), "{notes:?}");
        let on = |a: &str| -> Vec<u16> { def.keybind.iter().filter(|(n, _)| n == a).map(|&(_, k)| k).collect() };
        assert_eq!(on("PICKUP"), [key_code("F21").unwrap()]);
        for a in ["CONTEXT", "CONTEXT_Y", "LOOT", "LOOT2", "TALK", "DYNAMIC_SCENARIO"] {
            assert_eq!(on(a), [key_code("F22").unwrap()], "{a}");
        }
        assert_eq!(on("PROMPT_PAGE_NEXT"), [key_code("Q").unwrap()]);
        let foot_e = def.lookup(&def.chain("foot", false), key_code("E").unwrap()).expect("[foot] E");
        assert!(foot_e.iter().any(|t| t.short && t.what == What::Key(key_code("F21").unwrap())));
        assert!(foot_e.iter().any(|t| t.hold && t.what == What::Key(key_code("F22").unwrap())));
        assert!(!foot_e.iter().any(|t| t.hold && t.what == What::Key(key_code("F21").unwrap())));
    }

    #[test]
    fn extra_option_uses_the_configured_menu_alias() {
        let default = include_str!("../../../config/truekeys.ini");
        assert_eq!(Config::parse(default).0.menu_extra_alias(), Some(0x09));
        let custom = default.replace("Tab = key:Y", "G = key:Y");
        assert_eq!(Config::parse(&custom).0.menu_extra_alias(), Some(0x47));
        assert_eq!(Config::parse(&custom.replace("G = key:Y", "G =")).0.menu_extra_alias(), None);
    }

    #[test]
    fn letters_are_places_only_where_the_file_says_so() {
        let azerty = |key: u16| match key {
            0x57 => 0x5A,
            0x5A => 0x57,
            0x41 => 0x51,
            0x51 => 0x41,
            _ => key,
        };
        let text = "[options]\nletters = place\naim_key = Q\n[native]\nZ = COVER\nF = ENTER\n[foot]\nW = MOVE_UP_ONLY\nX = key:A\n1 = JUMP\n";
        let (mut c, notes) = Config::parse(text);
        assert!(c.by_place && notes.is_empty(), "{notes:?}");
        c.turn_letters(azerty);
        assert_eq!(c.aim_key, Some(0x41));
        assert_eq!(c.keybind.iter().map(|&(_, key)| key).collect::<Vec<_>>(), [0x57, 0x46]);
        assert_eq!(c.sections[0].binds.iter().map(|&(key, _)| key).collect::<Vec<_>>(), [0x5A, 0x58, 0x31]);
        assert!(matches!(c.sections[0].binds[1].1[0].what, What::Key(0x51)));
        assert!(!Config::parse(&text.replace("place", "written")).0.by_place && !Config::parse("[foot]\nW = JUMP\n").0.by_place);
        assert_eq!(Config::parse("[options]\nletters = there\n").1.len(), 1);
        // The keypad of doors and safes: up, down, left, right, and what is none of its buttons.
        let keypad = |c: &Config| [0x201F6, 0x2010E, 0x2014A, 0x20269, 0x2005A].map(|binding| c.keypad_key(binding, azerty));
        assert_eq!(keypad(&c), [Some(0x5A), Some(0x53), Some(0x51), Some(0x44), None]);
        assert_eq!(keypad(&Config::parse("").0), [Some(0x57), Some(0x53), Some(0x41), Some(0x44), None]);
    }

    #[test]
    fn fly_keys_defaults_to_numpad_overlays_arrows_and_respects_own_lines() {
        let stock = include_str!("../../../config/truekeys.ini").replace("\r\n", "\n");
        let has_action = |c: &Config, state: &str, key: &str, action: &str| {
            c.lookup(&c.chain(state, false), key_code(key).unwrap())
                .is_some_and(|ts| ts.iter().any(|t| matches!(&t.what, What::Action(n, _, _) if n.as_str() == action)))
        };
        // Default (and a file without fly_keys): numpad only, arrows untouched.
        for text in [stock.clone(), stock.replace("fly_keys = numpad\n", "")] {
            let (c, notes) = Config::parse(&text);
            assert!(notes.is_empty(), "{notes:?}");
            assert_eq!(c.fly_keys, FlyKeys::Numpad);
            for state in ["heli", "plane"] {
                assert!(has_action(&c, state, "Num8", "VEH_FLY_PITCH_DOWN_ONLY"));
                for arrow in ["Up", "Down", "Left", "Right"] {
                    assert!(c.lookup(&c.chain(state, false), key_code(arrow).unwrap()).is_none(), "{state} {arrow}");
                }
            }
        }
        // fly_keys = arrows: lays arrows over [heli] and [plane], keeps numpad, leaves other states alone.
        let arrows_ini = stock.replace("fly_keys = numpad", "fly_keys = arrows");
        let (c, notes) = Config::parse(&arrows_ini);
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(c.fly_keys, FlyKeys::Arrows);
        for state in ["heli", "plane"] {
            for (key, action) in [
                ("Up", "VEH_FLY_PITCH_DOWN_ONLY"),
                ("Down", "VEH_FLY_PITCH_UP_ONLY"),
                ("Left", "VEH_FLY_ROLL_LEFT_ONLY"),
                ("Right", "VEH_FLY_ROLL_RIGHT_ONLY"),
                ("Num8", "VEH_FLY_PITCH_DOWN_ONLY"),
                ("Num5", "VEH_FLY_PITCH_UP_ONLY"),
                ("Num4", "VEH_FLY_ROLL_LEFT_ONLY"),
                ("Num6", "VEH_FLY_ROLL_RIGHT_ONLY"),
            ] {
                assert!(has_action(&c, state, key, action), "{state} {key} -> {action}");
            }
        }
        for untouched in ["passenger", "menu", "foot", "car"] {
            for arrow in ["Up", "Down", "Left", "Right"] {
                assert!(!has_action(&c, untouched, arrow, "VEH_FLY_PITCH_DOWN_ONLY"), "{untouched} {arrow}");
                assert!(!has_action(&c, untouched, arrow, "VEH_FLY_ROLL_LEFT_ONLY"), "{untouched} {arrow}");
            }
        }
        // Player's own arrow lines in [plane] / [heli] win over the overlay (both a custom target and empty).
        let custom = arrows_ini
            .replace("[plane : vehicle]\n", "[plane : vehicle]\nUp = VEH_HEADLIGHT\nLeft =\n")
            .replace("[heli : vehicle]\n", "[heli : vehicle]\nDown = VEH_HORN\n");
        let (c, notes) = Config::parse(&custom);
        assert!(notes.is_empty(), "{notes:?}");
        assert!(has_action(&c, "plane", "Up", "VEH_HEADLIGHT") && !has_action(&c, "plane", "Up", "VEH_FLY_PITCH_DOWN_ONLY"));
        assert_eq!(c.lookup(&c.chain("plane", false), key_code("Left").unwrap()).map(|ts| ts.len()), Some(0));
        assert!(has_action(&c, "plane", "Down", "VEH_FLY_PITCH_UP_ONLY") && has_action(&c, "plane", "Right", "VEH_FLY_ROLL_RIGHT_ONLY"));
        assert!(has_action(&c, "heli", "Down", "VEH_HORN") && has_action(&c, "heli", "Up", "VEH_FLY_PITCH_DOWN_ONLY"));
        // Switching back while the game runs restores numpad-only bindings without touching player lines.
        let back = custom.replace("fly_keys = arrows", "fly_keys = numpad");
        let (c, notes) = Config::parse(&back);
        assert!(notes.is_empty() && c.fly_keys == FlyKeys::Numpad, "{notes:?}");
        assert!(has_action(&c, "plane", "Up", "VEH_HEADLIGHT") && c.lookup(&c.chain("plane", false), key_code("Down").unwrap()).is_none());
        assert_eq!(Config::parse("[options]\nfly_keys = sideways\n").1.len(), 1);
    }

    #[test]
    fn key_names_round_trip() {
        for n in ["W", "7", "F10", "Mouse2", "WheelUp", "LShift", "Num8", "Period"] {
            assert_eq!(key_name(key_code(n).unwrap()), n);
        }
    }
}
