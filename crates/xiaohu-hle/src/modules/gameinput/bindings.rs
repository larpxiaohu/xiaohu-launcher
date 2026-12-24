//! Controller button remapping: in effect as soon as a button has another action than its own
//! (`XIAOHU_PAD_BINDINGS`, alias `VICTORY_PAD_BINDINGS`: `0` never, `1` always).
//!
//! The actions are `[controller]` entries of `settings.ini` (`bind_<button> = <action>`), under
//! a line for the button in `victory-settings.txt` ([`ButtonDef::var`], which the launcher
//! writes). They remap pad buttons, triggers, and extra buttons/paddles after host pads are
//! read and before the title sees them. With nothing bound the runtime hook is never entered
//! and pad state passes through unchanged.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};

use super::{
    A, B, DOWN, KeyState, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PADS, PadState, RIGHT,
    RIGHT_SHOULDER, RIGHT_STICK, UP, VIEW, X, Y,
};

/// Trigger pull threshold treated as a digital button press when binding `lt` / `rt`.
pub const TRIGGER_DIGITAL_THRESHOLD: f32 = 0.5;

/// Synthetic bit in `PadState::buttons` for left trigger (`>= 0.5`); stripped before title.
pub const LT_BIT: u32 = 1 << 14;
/// Synthetic bit in `PadState::buttons` for right trigger (`>= 0.5`); stripped before title.
pub const RT_BIT: u32 = 1 << 15;
/// PlayStation Create / Share button (distinct from touchpad click); stripped before title.
pub const CREATE_BIT: u32 = 1 << 16;
/// PlayStation touchpad click; stripped before title.
pub const TOUCHPAD_BIT: u32 = 1 << 17;
/// Guide / Xbox / PS button; stripped before title.
pub const GUIDE_BIT: u32 = 1 << 18;
/// Xbox Series Share / DualSense Mute / SDL misc1; stripped before title.
pub const MISC_BIT: u32 = 1 << 19;
/// Back paddle R1 (P1 / DualSense Edge right back / generic button 17); stripped before title.
pub const PADDLE_R1_BIT: u32 = 1 << 20;
/// Back paddle L1 (P2 / DualSense Edge left back / generic button 18); stripped before title.
pub const PADDLE_L1_BIT: u32 = 1 << 21;
/// Back paddle R2 (P3 / DualSense Edge right Fn / generic button 19); stripped before title.
pub const PADDLE_R2_BIT: u32 = 1 << 22;
/// Back paddle L2 (P4 / DualSense Edge left Fn / generic button 20); stripped before title.
pub const PADDLE_L2_BIT: u32 = 1 << 23;

/// Extra non-title pad bits (Guide, Misc, Paddles).
pub const EXTRA_BITS: u32 =
    GUIDE_BIT | MISC_BIT | PADDLE_R1_BIT | PADDLE_L1_BIT | PADDLE_R2_BIT | PADDLE_L2_BIT;

/// Every private bit never exposed to the title.
pub const PRIVATE_BITS: u32 = LT_BIT | RT_BIT | CREATE_BIT | TOUCHPAD_BIT | EXTRA_BITS;

/// Number of bindable controller buttons/paddles in [`BUTTONS`].
pub const BUTTON_COUNT: usize = 24;

/// Number of title-targetable buttons at the front of [`BUTTONS`] (14 digital + LT/RT).
pub const TITLE_BUTTON_COUNT: usize = 16;

/// Definition of one bindable controller button or paddle.
#[derive(Clone, Copy, Debug)]
pub struct ButtonDef {
    pub key: &'static str,
    /// The button's row in the launcher, and its `settings.ini` key.
    pub row: &'static str,
    /// The variable (a line of `victory-settings.txt`) that names its action.
    pub var: &'static str,
    pub bit: u32,
    pub label_key: &'static str,
    pub fallback_label: &'static str,
    pub aliases: &'static [&'static str],
    pub title_target: bool,
}

/// All bindable controller buttons in menu order (title buttons first, then extra buttons/paddles).
pub static BUTTONS: [ButtonDef; BUTTON_COUNT] = [
    ButtonDef {
        key: "a",
        row: "bind_a",
        var: "XIAOHU_PAD_BIND_A",
        bit: A,
        label_key: "pad_bind.btn.a",
        fallback_label: "A / Cross",
        aliases: &["cross", "south"],
        title_target: true,
    },
    ButtonDef {
        key: "b",
        row: "bind_b",
        var: "XIAOHU_PAD_BIND_B",
        bit: B,
        label_key: "pad_bind.btn.b",
        fallback_label: "B / Circle",
        aliases: &["circle", "east"],
        title_target: true,
    },
    ButtonDef {
        key: "x",
        row: "bind_x",
        var: "XIAOHU_PAD_BIND_X",
        bit: X,
        label_key: "pad_bind.btn.x",
        fallback_label: "X / Square",
        aliases: &["square", "west"],
        title_target: true,
    },
    ButtonDef {
        key: "y",
        row: "bind_y",
        var: "XIAOHU_PAD_BIND_Y",
        bit: Y,
        label_key: "pad_bind.btn.y",
        fallback_label: "Y / Triangle",
        aliases: &["triangle", "north"],
        title_target: true,
    },
    ButtonDef {
        key: "lb",
        row: "bind_lb",
        var: "XIAOHU_PAD_BIND_LB",
        bit: LEFT_SHOULDER,
        label_key: "pad_bind.btn.lb",
        fallback_label: "LB / L1",
        aliases: &["l1", "left_shoulder", "left_bumper"],
        title_target: true,
    },
    ButtonDef {
        key: "rb",
        row: "bind_rb",
        var: "XIAOHU_PAD_BIND_RB",
        bit: RIGHT_SHOULDER,
        label_key: "pad_bind.btn.rb",
        fallback_label: "RB / R1",
        aliases: &["r1", "right_shoulder", "right_bumper"],
        title_target: true,
    },
    ButtonDef {
        key: "lt",
        row: "bind_lt",
        var: "XIAOHU_PAD_BIND_LT",
        bit: LT_BIT,
        label_key: "pad_bind.btn.lt",
        fallback_label: "LT / L2",
        aliases: &["l2", "left_trigger"],
        title_target: true,
    },
    ButtonDef {
        key: "rt",
        row: "bind_rt",
        var: "XIAOHU_PAD_BIND_RT",
        bit: RT_BIT,
        label_key: "pad_bind.btn.rt",
        fallback_label: "RT / R2",
        aliases: &["r2", "right_trigger"],
        title_target: true,
    },
    ButtonDef {
        key: "ls",
        row: "bind_ls",
        var: "XIAOHU_PAD_BIND_LS",
        bit: LEFT_STICK,
        label_key: "pad_bind.btn.ls",
        fallback_label: "LS / L3",
        aliases: &["l3", "left_stick"],
        title_target: true,
    },
    ButtonDef {
        key: "rs",
        row: "bind_rs",
        var: "XIAOHU_PAD_BIND_RS",
        bit: RIGHT_STICK,
        label_key: "pad_bind.btn.rs",
        fallback_label: "RS / R3",
        aliases: &["r3", "right_stick"],
        title_target: true,
    },
    ButtonDef {
        key: "view",
        row: "bind_view",
        var: "XIAOHU_PAD_BIND_VIEW",
        bit: VIEW,
        label_key: "pad_bind.btn.view",
        fallback_label: "View / Back",
        aliases: &["back", "select"],
        title_target: true,
    },
    ButtonDef {
        key: "menu",
        row: "bind_menu",
        var: "XIAOHU_PAD_BIND_MENU",
        bit: MENU,
        label_key: "pad_bind.btn.menu",
        fallback_label: "Menu / Options",
        aliases: &["start", "options"],
        title_target: true,
    },
    ButtonDef {
        key: "up",
        row: "bind_up",
        var: "XIAOHU_PAD_BIND_UP",
        bit: UP,
        label_key: "pad_bind.btn.up",
        fallback_label: "D-pad Up",
        aliases: &["dpad_up"],
        title_target: true,
    },
    ButtonDef {
        key: "down",
        row: "bind_down",
        var: "XIAOHU_PAD_BIND_DOWN",
        bit: DOWN,
        label_key: "pad_bind.btn.down",
        fallback_label: "D-pad Down",
        aliases: &["dpad_down"],
        title_target: true,
    },
    ButtonDef {
        key: "left",
        row: "bind_left",
        var: "XIAOHU_PAD_BIND_LEFT",
        bit: LEFT,
        label_key: "pad_bind.btn.left",
        fallback_label: "D-pad Left",
        aliases: &["dpad_left"],
        title_target: true,
    },
    ButtonDef {
        key: "right",
        row: "bind_right",
        var: "XIAOHU_PAD_BIND_RIGHT",
        bit: RIGHT,
        label_key: "pad_bind.btn.right",
        fallback_label: "D-pad Right",
        aliases: &["dpad_right"],
        title_target: true,
    },
    ButtonDef {
        key: "create",
        row: "bind_create",
        var: "XIAOHU_PAD_BIND_CREATE",
        bit: CREATE_BIT,
        label_key: "pad_bind.btn.create",
        fallback_label: "Create / Share (PS)",
        aliases: &["share"],
        title_target: false,
    },
    ButtonDef {
        key: "touchpad",
        row: "bind_touchpad",
        var: "XIAOHU_PAD_BIND_TOUCHPAD",
        bit: TOUCHPAD_BIT,
        label_key: "pad_bind.btn.touchpad",
        fallback_label: "Touchpad click (PS)",
        aliases: &["touch"],
        title_target: false,
    },
    ButtonDef {
        key: "guide",
        row: "bind_guide",
        var: "XIAOHU_PAD_BIND_GUIDE",
        bit: GUIDE_BIT,
        label_key: "pad_bind.btn.guide",
        fallback_label: "Guide / PS",
        aliases: &["ps", "home", "xbox"],
        title_target: false,
    },
    ButtonDef {
        key: "misc",
        row: "bind_misc",
        var: "XIAOHU_PAD_BIND_MISC",
        bit: MISC_BIT,
        label_key: "pad_bind.btn.misc",
        fallback_label: "Share / Mute",
        aliases: &["mute", "misc1"],
        title_target: false,
    },
    ButtonDef {
        key: "paddle_r1",
        row: "bind_paddle_r1",
        var: "XIAOHU_PAD_BIND_PADDLE_R1",
        bit: PADDLE_R1_BIT,
        label_key: "pad_bind.btn.paddle_r1",
        fallback_label: "Paddle R1 (P1)",
        aliases: &["p1", "r4"],
        title_target: false,
    },
    ButtonDef {
        key: "paddle_l1",
        row: "bind_paddle_l1",
        var: "XIAOHU_PAD_BIND_PADDLE_L1",
        bit: PADDLE_L1_BIT,
        label_key: "pad_bind.btn.paddle_l1",
        fallback_label: "Paddle L1 (P2)",
        aliases: &["p2", "l4"],
        title_target: false,
    },
    ButtonDef {
        key: "paddle_r2",
        row: "bind_paddle_r2",
        var: "XIAOHU_PAD_BIND_PADDLE_R2",
        bit: PADDLE_R2_BIT,
        label_key: "pad_bind.btn.paddle_r2",
        fallback_label: "Paddle R2 (P3)",
        aliases: &["p3", "pr"],
        title_target: false,
    },
    ButtonDef {
        key: "paddle_l2",
        row: "bind_paddle_l2",
        var: "XIAOHU_PAD_BIND_PADDLE_L2",
        bit: PADDLE_L2_BIT,
        label_key: "pad_bind.btn.paddle_l2",
        fallback_label: "Paddle L2 (P4)",
        aliases: &["p4", "pl"],
        title_target: false,
    },
];

/// Named virtual keys accepted by `key:<name>` bindings.
const NAMED_KEYS: &[(&str, &str, u8)] = &[
    ("space", "Space", 0x20),
    ("enter", "Enter", 0x0D),
    ("esc", "Esc", 0x1B),
    ("tab", "Tab", 0x09),
    ("backspace", "Backspace", 0x08),
    ("shift", "Shift", 0xA0),
    ("ctrl", "Ctrl", 0xA2),
    ("alt", "Alt", 0xA4),
    ("up", "Up", 0x26),
    ("down", "Down", 0x28),
    ("left", "Left", 0x25),
    ("right", "Right", 0x27),
    ("f1", "F1", 0x70),
    ("f2", "F2", 0x71),
    ("f3", "F3", 0x72),
    ("f4", "F4", 0x73),
    ("f5", "F5", 0x74),
    ("f6", "F6", 0x75),
    ("f7", "F7", 0x76),
    ("f8", "F8", 0x77),
    ("f9", "F9", 0x78),
    ("f10", "F10", 0x79),
    ("f11", "F11", 0x7A),
    ("f12", "F12", 0x7B),
];

/// Curated keyboard targets offered in the F1 menu picker (any key still works via `settings.ini`).
const MENU_KEY_TARGETS: &[u8] = &[
    0x20, // Space
    0x0D, // Enter
    0x1B, // Esc
    0x09, // Tab
    0xA0, // Left Shift
    0xA2, // Left Ctrl
    b'E', b'F', b'G', b'Q', b'R', b'M', b'1', b'2', b'3', b'4', 0x70, // F1
    0x76, // F7
    0x78, // F9
];

/// `XIAOHU_PAD_BINDINGS` / `VICTORY_PAD_BINDINGS` as set from outside, if at all.
/// Read once and logged once.
fn switch() -> Option<bool> {
    static SWITCH: OnceLock<Option<bool>> = OnceLock::new();
    *SWITCH.get_or_init(|| {
        let asked = xiaohu_core::switch::asked_either("XIAOHU_PAD_BINDINGS", "VICTORY_PAD_BINDINGS");
        tracing::info!(
            "controller bindings: {} (XIAOHU_PAD_BINDINGS)",
            match asked {
                Some(true) => "on",
                Some(false) => "off",
                None => "on once a button has another action",
            }
        );
        asked
    })
}

/// Whether a button or combination has another action than its own.
static BOUND: AtomicBool = AtomicBool::new(false);

fn runs(switch: Option<bool>, bound: bool) -> bool {
    switch.unwrap_or(bound)
}

/// Whether the bindings are in effect: something is bound, or
/// `XIAOHU_PAD_BINDINGS=1`; never with `XIAOHU_PAD_BINDINGS=0`.
pub fn enabled() -> bool {
    runs(switch(), BOUND.load(Ordering::Relaxed))
}

/// Whether `XIAOHU_PAD_BINDINGS=0` holds the bindings back.
pub fn switched_off() -> bool {
    switch() == Some(false)
}

/// Whether the pads' readers report the buttons the title does not know
/// (paddles, Create, Guide): for the bindings, and for the F1 menu's "Find a
/// button" while it is open.
pub(super) fn reads_extra() -> bool {
    enabled() || (crate::settings::is_open() && !switched_off())
}

/// Looks up a button index in [`BUTTONS`] by canonical key or alias (ASCII case-insensitive).
pub fn button_index(name: &str) -> Option<usize> {
    let needle = name.trim();
    if needle.is_empty() {
        return None;
    }
    BUTTONS.iter().position(|def| {
        def.key.eq_ignore_ascii_case(needle)
            || def.aliases.iter().any(|a| a.eq_ignore_ascii_case(needle))
    })
}

/// Looks up the first button index in [`BUTTONS`] matching `bit`.
pub fn button_index_for_bit(bit: u32) -> Option<usize> {
    BUTTONS.iter().position(|def| def.bit == bit)
}

/// `settings.ini` key for button index `idx`: `bind_<key>`.
pub fn setting_key_for_button(idx: usize) -> String {
    format!("bind_{}", BUTTONS[idx].key)
}

/// Whether `key` belongs to the `[controller]` bindings family in `settings.ini`.
pub fn is_controller_key(key: &str) -> bool {
    strip_prefix_ignore_ascii_case(key.trim(), "bind_").is_some_and(|name| !name.is_empty())
}

/// Parses a virtual-key specification after `key:` (named key, single ASCII letter/digit, or `0xNN`).
pub fn parse_key_vk(spec: &str) -> Option<u8> {
    let t = spec.trim();
    if t.is_empty() {
        return None;
    }
    if let Some(&(_, _, vk)) = NAMED_KEYS
        .iter()
        .find(|&&(n, _, _)| n.eq_ignore_ascii_case(t))
    {
        return Some(vk);
    }
    if t.eq_ignore_ascii_case("escape") {
        return Some(0x1B);
    }
    if t.eq_ignore_ascii_case("return") {
        return Some(0x0D);
    }
    if t.len() == 1 {
        let b = t.as_bytes()[0].to_ascii_uppercase();
        if b.is_ascii_uppercase() || b.is_ascii_digit() {
            return Some(b);
        }
    }
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X"))
        && let Ok(vk) = u8::from_str_radix(hex, 16)
        && (0x08..=0xFE).contains(&vk)
    {
        return Some(vk);
    }
    None
}

/// Canonical `settings.ini` token for a virtual key (`space`, `e`, `f9`, or `0xNN`).
pub fn format_key_token(vk: u8) -> String {
    if let Some(&(name, _, _)) = NAMED_KEYS.iter().find(|&&(_, _, code)| code == vk) {
        return name.to_owned();
    }
    if vk.is_ascii_uppercase() || vk.is_ascii_digit() {
        return (vk as char).to_ascii_lowercase().to_string();
    }
    format!("0x{vk:02X}")
}

/// Human-readable display label for a virtual key (`Space`, `E`, `F9`, or `0xNN`).
pub fn display_key_name(vk: u8) -> String {
    if let Some(&(_, label, _)) = NAMED_KEYS.iter().find(|&&(_, _, code)| code == vk) {
        return label.to_owned();
    }
    if vk.is_ascii_uppercase() || vk.is_ascii_digit() {
        return (vk as char).to_string();
    }
    format!("0x{vk:02X}")
}

/// What a bound controller button or paddle produces while active.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TargetAction {
    /// Leave the button unchanged (pass-through).
    #[default]
    Default,
    /// Swallow the button so it does nothing.
    Disabled,
    /// Open or close the F1 settings menu (rising edge).
    Menu,
    /// Show or hide the F9 performance telemetry panel (rising edge).
    PerfPanel,
    /// Toggle first-person / third-person camera (rising edge).
    FirstPerson,
    /// Hold a title gamepad button bit (or pull `LT_BIT` / `RT_BIT` to 1.0).
    PadButton(u32),
    /// Hold a keyboard virtual key (`0x08..=0xFE`).
    Key(u8),
}

impl TargetAction {
    /// Canonical value written into `settings.ini`.
    pub fn to_ini_value(self) -> String {
        match self {
            Self::Default => "default".to_owned(),
            Self::Disabled => "none".to_owned(),
            Self::Menu => "menu".to_owned(),
            Self::PerfPanel => "perf_panel".to_owned(),
            Self::FirstPerson => "first_person".to_owned(),
            Self::PadButton(bit) => {
                let name = BUTTONS
                    .iter()
                    .find(|b| b.title_target && b.bit == bit)
                    .map_or("a", |b| b.key);
                format!("pad:{name}")
            }
            Self::Key(vk) => format!("key:{}", format_key_token(vk)),
        }
    }

    /// Parses one `settings.ini` binding value.
    pub fn parse(raw: &str) -> Option<Self> {
        let t = raw.trim();
        if t.is_empty() || t.eq_ignore_ascii_case("default") {
            return Some(Self::Default);
        }
        if t.eq_ignore_ascii_case("none")
            || t.eq_ignore_ascii_case("off")
            || t.eq_ignore_ascii_case("disabled")
        {
            return Some(Self::Disabled);
        }
        if t.eq_ignore_ascii_case("menu") || t.eq_ignore_ascii_case("f1") {
            return Some(Self::Menu);
        }
        if t.eq_ignore_ascii_case("perf_panel")
            || t.eq_ignore_ascii_case("stats_panel")
            || t.eq_ignore_ascii_case("panel")
        {
            return Some(Self::PerfPanel);
        }
        if t.eq_ignore_ascii_case("first_person") || t.eq_ignore_ascii_case("f7") {
            return Some(Self::FirstPerson);
        }
        if let Some(rest) = strip_prefix_ignore_ascii_case(t, "pad:")
            .or_else(|| strip_prefix_ignore_ascii_case(t, "pad_"))
        {
            let idx = button_index(rest)?;
            return BUTTONS[idx]
                .title_target
                .then_some(Self::PadButton(BUTTONS[idx].bit));
        }
        if let Some(rest) = strip_prefix_ignore_ascii_case(t, "key:")
            .or_else(|| strip_prefix_ignore_ascii_case(t, "key_"))
        {
            return parse_key_vk(rest).map(Self::Key);
        }
        None
    }

    /// Localized display string for the F1 menu.
    pub fn display_label(self) -> String {
        match self {
            Self::Default => xiaohu_core::i18n::lookup("pad_bind.action.default")
                .unwrap_or("Default")
                .to_owned(),
            Self::Disabled => xiaohu_core::i18n::lookup("pad_bind.action.none")
                .unwrap_or("Nothing")
                .to_owned(),
            Self::Menu => xiaohu_core::i18n::lookup("pad_bind.action.menu")
                .unwrap_or("F1 Menu")
                .to_owned(),
            Self::PerfPanel => xiaohu_core::i18n::lookup("pad_bind.action.perf_panel")
                .unwrap_or("Perf Panel (F9)")
                .to_owned(),
            Self::FirstPerson => xiaohu_core::i18n::lookup("pad_bind.action.first_person")
                .unwrap_or("First Person (F7)")
                .to_owned(),
            Self::PadButton(bit) => {
                let btn = BUTTONS
                    .iter()
                    .find(|b| b.title_target && b.bit == bit)
                    .map(|b| xiaohu_core::i18n::lookup(b.label_key).unwrap_or(b.fallback_label))
                    .unwrap_or("?");
                if xiaohu_core::i18n::lookup("pad_bind.action.pad").is_some() {
                    xiaohu_core::i18n::format("pad_bind.action.pad", &[&btn])
                } else {
                    format!("Pad: {btn}")
                }
            }
            Self::Key(vk) => {
                let name = display_key_name(vk);
                if xiaohu_core::i18n::lookup("pad_bind.action.key").is_some() {
                    xiaohu_core::i18n::format("pad_bind.action.key", &[&name])
                } else {
                    format!("Key: {name}")
                }
            }
        }
    }
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    // `get`: a text of the player's may have a longer character there.
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix).then(|| &s[prefix.len()..])
}

/// Ordered list of actions offered when cycling a binding in the F1 menu.
pub fn menu_action_choices() -> &'static [TargetAction] {
    static CHOICES: LazyLock<Vec<TargetAction>> = LazyLock::new(|| {
        let mut list = vec![
            TargetAction::Default,
            TargetAction::Disabled,
            TargetAction::Menu,
            TargetAction::PerfPanel,
            TargetAction::FirstPerson,
        ];
        for def in &BUTTONS[..TITLE_BUTTON_COUNT] {
            list.push(TargetAction::PadButton(def.bit));
        }
        for &vk in MENU_KEY_TARGETS {
            list.push(TargetAction::Key(vk));
        }
        list
    });
    &CHOICES
}

/// Buttons reserved for built-in chords (`Create + Options` for F1, `Create + Touchpad/View`).
pub const RESERVED_CHORD_BITS: [u32; 4] = [CREATE_BIT, MENU, TOUCHPAD_BIT, VIEW];

/// Returns true when button index `idx` cannot be bound in a `Create + <button>` combination.
pub fn is_reserved_create_chord(idx: usize) -> bool {
    BUTTONS
        .get(idx)
        .is_none_or(|b| RESERVED_CHORD_BITS.contains(&b.bit))
}

/// Ordered [`BUTTONS`] indices eligible for `Create + <button>` combinations on PlayStation pads.
pub fn create_chord_buttons() -> &'static [usize] {
    static CHORDS: LazyLock<Vec<usize>> = LazyLock::new(|| {
        (0..BUTTON_COUNT)
            .filter(|&i| !RESERVED_CHORD_BITS.contains(&BUTTONS[i].bit))
            .collect()
    });
    &CHORDS
}

/// `settings.ini` key for a PlayStation `Create + <button>` combination: `bind_create_<key>`.
pub fn setting_key_for_create_chord(idx: usize) -> String {
    format!("bind_create_{}", BUTTONS[idx].key)
}

/// Full controller binding table (single buttons and PlayStation `Create + button` combinations).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindingTable {
    single: [TargetAction; BUTTON_COUNT],
    create_chords: [TargetAction; BUTTON_COUNT],
}

impl Default for BindingTable {
    fn default() -> Self {
        Self::new()
    }
}

impl BindingTable {
    pub const fn new() -> Self {
        Self {
            single: [TargetAction::Default; BUTTON_COUNT],
            create_chords: [TargetAction::Default; BUTTON_COUNT],
        }
    }

    /// True when every button and combination uses `TargetAction::Default`.
    pub fn is_all_default(&self) -> bool {
        self.single.iter().all(|&a| a == TargetAction::Default)
            && self
                .create_chords
                .iter()
                .all(|&a| a == TargetAction::Default)
    }

    pub fn get(&self, idx: usize) -> TargetAction {
        self.single
            .get(idx)
            .copied()
            .unwrap_or(TargetAction::Default)
    }

    pub fn set(&mut self, idx: usize, action: TargetAction) {
        if let Some(slot) = self.single.get_mut(idx) {
            *slot = action;
        }
    }

    pub fn get_create_chord(&self, idx: usize) -> TargetAction {
        if is_reserved_create_chord(idx) {
            return TargetAction::Default;
        }
        self.create_chords
            .get(idx)
            .copied()
            .unwrap_or(TargetAction::Default)
    }

    pub fn set_create_chord(&mut self, idx: usize, action: TargetAction) {
        if is_reserved_create_chord(idx) {
            return;
        }
        if let Some(slot) = self.create_chords.get_mut(idx) {
            *slot = action;
        }
    }

    pub fn clear_all(&mut self) {
        self.single = [TargetAction::Default; BUTTON_COUNT];
        self.create_chords = [TargetAction::Default; BUTTON_COUNT];
    }

    /// Parses `[controller]` `bind_*` and `bind_create_*` entries, returning the table and warnings.
    pub fn parse_entries<'a>(
        entries: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> (Self, Vec<String>) {
        let mut table = Self::new();
        let mut warnings = Vec::new();
        for (raw_key, raw_value) in entries {
            let key = raw_key.trim();
            if let Some(name) = strip_prefix_ignore_ascii_case(key, "bind_create_")
                .or_else(|| strip_prefix_ignore_ascii_case(key, "bind_create+"))
            {
                match (button_index(name), TargetAction::parse(raw_value)) {
                    (Some(idx), _) if is_reserved_create_chord(idx) => warnings.push(format!(
                        "{key}: Create + `{name}` is reserved and cannot be bound"
                    )),
                    (Some(idx), Some(action)) => table.create_chords[idx] = action,
                    (None, _) => warnings.push(format!("{key}: unknown pad button `{name}`")),
                    (_, None) => warnings.push(format!("{key}: unknown action `{raw_value}`")),
                }
            } else if let Some(name) = strip_prefix_ignore_ascii_case(key, "bind_") {
                match (button_index(name), TargetAction::parse(raw_value)) {
                    (Some(idx), Some(action)) => table.single[idx] = action,
                    (None, _) => warnings.push(format!("{key}: unknown pad button `{name}`")),
                    (_, None) => warnings.push(format!("{key}: unknown action `{raw_value}`")),
                }
            }
        }
        (table, warnings)
    }
}

/// Side-effect actions triggered on a rising edge during a poll.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PollOutcome {
    /// Menu action bits (`crate::settings::TOGGLE` / `crate::settings::FIRST_PERSON`).
    pub menu_actions: u32,
    /// Toggle the F9 performance telemetry panel.
    pub toggle_perf_panel: bool,
}

/// Stateful per-poll binding router (edge tracking and chord latching across polls).
#[derive(Clone, Debug, Default)]
pub struct BindingRouter {
    prev_bits: [u32; PADS],
    /// Per-slot buttons currently latched by an active `Create + <button>` combination;
    /// kept suppressed from the title and from single bindings until released.
    latched_chords: [u32; PADS],
}

impl BindingRouter {
    pub const fn new() -> Self {
        Self {
            prev_bits: [0; PADS],
            latched_chords: [0; PADS],
        }
    }

    /// Takes the buttons held now as held before, and drops every combination.
    fn note_held(&mut self, pads: &[Option<PadState>; PADS]) {
        self.prev_bits = std::array::from_fn(|slot| pads[slot].as_ref().map_or(0, effective_bits));
        self.latched_chords = [0; PADS];
    }

    /// Applies `table` across all connected pads, mutating `pads` and appending any
    /// bound keyboard keys to `keys`. Always strips [`PRIVATE_BITS`] from every pad.
    pub(super) fn apply_poll(
        &mut self,
        table: &BindingTable,
        pads: &mut [Option<PadState>; PADS],
        keys: &mut Vec<KeyState>,
        menu_open: bool,
        scan_code: impl Fn(u8) -> u32,
    ) -> PollOutcome {
        let mut outcome = PollOutcome::default();
        if table.is_all_default() {
            for (slot, pad) in pads.iter_mut().enumerate() {
                if let Some(p) = pad {
                    let eff = effective_bits(p);
                    self.prev_bits[slot] = eff;
                    self.latched_chords[slot] = 0;
                    p.buttons &= !PRIVATE_BITS;
                } else {
                    self.prev_bits[slot] = 0;
                    self.latched_chords[slot] = 0;
                }
            }
            return outcome;
        }

        for (slot, pad_opt) in pads.iter_mut().enumerate() {
            let Some(pad) = pad_opt else {
                self.prev_bits[slot] = 0;
                self.latched_chords[slot] = 0;
                continue;
            };
            let current = effective_bits(pad);
            let rising = current & !self.prev_bits[slot];
            self.prev_bits[slot] = current;
            // Release any latched chord buttons that are no longer held.
            self.latched_chords[slot] &= current;

            if menu_open {
                // While the F1 menu is open, keep normal navigation intact and allow only
                // explicit `Menu` bindings to close it.
                for (idx, def) in BUTTONS.iter().enumerate() {
                    if table.single[idx] == TargetAction::Menu && (rising & def.bit) != 0 {
                        outcome.menu_actions |= crate::settings::TOGGLE;
                    }
                    if (current & CREATE_BIT) != 0
                        && table.create_chords[idx] == TargetAction::Menu
                        && (rising & def.bit) != 0
                    {
                        self.latched_chords[slot] |= def.bit;
                        outcome.menu_actions |= crate::settings::TOGGLE;
                    }
                }
                // A button of a `Create + <button>` combination is the
                // combination's until it is let go, in the menu too.
                pad.buttons &= !(PRIVATE_BITS | self.latched_chords[slot]);
                continue;
            }

            let mut strip_mask = PRIVATE_BITS;
            let mut add_buttons = 0u32;
            let mut add_lt = 0.0f32;
            let mut add_rt = 0.0f32;
            let mut zero_lt = false;
            let mut zero_rt = false;

            // Phase 1: check PlayStation `Create + <button>` combinations first.
            if (current & CREATE_BIT) != 0 {
                for (idx, def) in BUTTONS.iter().enumerate() {
                    let chord = table.create_chords[idx];
                    if chord == TargetAction::Default || is_reserved_create_chord(idx) {
                        continue;
                    }
                    if (rising & def.bit) != 0 {
                        self.latched_chords[slot] |= def.bit;
                    }
                }
            }

            let active_chords = self.latched_chords[slot];
            if active_chords != 0 && (current & CREATE_BIT) != 0 {
                // Keep Create's underlying VIEW bit from leaking to the title while firing a chord.
                strip_mask |= VIEW;
            }

            // PlayStation pads report `VIEW` with Create and with the touchpad.
            // If those of the two that are held have actions of their own, it
            // is not pressed; but Create + Options still opens the menu.
            let mut held = current;
            let view_from = current & (CREATE_BIT | TOUCHPAD_BIT);
            if view_from != 0
                && BUTTONS.iter().zip(&table.single).all(|(def, &action)| {
                    view_from & def.bit == 0 || action != TargetAction::Default
                })
            {
                held &= !VIEW;
                if current & (CREATE_BIT | MENU) != CREATE_BIT | MENU {
                    strip_mask |= VIEW;
                }
            }

            for (idx, def) in BUTTONS.iter().enumerate() {
                if (active_chords & def.bit) != 0 {
                    strip_mask |= def.bit;
                    if def.bit == LT_BIT {
                        zero_lt = true;
                    }
                    if def.bit == RT_BIT {
                        zero_rt = true;
                    }
                    let pressed = (rising & def.bit) != 0;
                    apply_action(
                        table.create_chords[idx],
                        pressed,
                        &mut outcome,
                        &mut add_buttons,
                        &mut add_lt,
                        &mut add_rt,
                        keys,
                        &scan_code,
                    );
                    continue;
                }

                let action = table.single[idx];
                if action == TargetAction::Default {
                    continue;
                }
                // A bound trigger does not reach the title by its first half
                // either, and on a trigger it stays as far down as it is pulled.
                if def.bit == LT_BIT || def.bit == RT_BIT {
                    let pull = if def.bit == LT_BIT {
                        zero_lt = true;
                        pad.left_trigger
                    } else {
                        zero_rt = true;
                        pad.right_trigger
                    };
                    match action {
                        TargetAction::PadButton(LT_BIT) => {
                            add_lt = add_lt.max(pull);
                            continue;
                        }
                        TargetAction::PadButton(RT_BIT) => {
                            add_rt = add_rt.max(pull);
                            continue;
                        }
                        _ => {}
                    }
                }
                if (held & def.bit) == 0 {
                    continue;
                }
                // Consume the source button so the title does not also receive it.
                strip_mask |= def.bit;
                let pressed = (rising & def.bit) != 0;
                apply_action(
                    action,
                    pressed,
                    &mut outcome,
                    &mut add_buttons,
                    &mut add_lt,
                    &mut add_rt,
                    keys,
                    &scan_code,
                );
            }

            pad.buttons = (pad.buttons & !strip_mask) | add_buttons;
            if zero_lt {
                pad.left_trigger = 0.0;
            }
            if zero_rt {
                pad.right_trigger = 0.0;
            }
            pad.left_trigger = pad.left_trigger.max(add_lt);
            pad.right_trigger = pad.right_trigger.max(add_rt);
        }

        outcome
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_action(
    action: TargetAction,
    pressed: bool,
    outcome: &mut PollOutcome,
    add_buttons: &mut u32,
    add_lt: &mut f32,
    add_rt: &mut f32,
    keys: &mut Vec<KeyState>,
    scan_code: &impl Fn(u8) -> u32,
) {
    match action {
        TargetAction::Default | TargetAction::Disabled => {}
        TargetAction::Menu if pressed => {
            outcome.menu_actions |= crate::settings::TOGGLE;
        }
        TargetAction::PerfPanel if pressed => {
            outcome.toggle_perf_panel = true;
        }
        TargetAction::FirstPerson if pressed => {
            outcome.menu_actions |= crate::settings::FIRST_PERSON;
        }
        TargetAction::PadButton(target_bit) => match target_bit {
            LT_BIT => *add_lt = 1.0,
            RT_BIT => *add_rt = 1.0,
            b => *add_buttons |= b & !PRIVATE_BITS,
        },
        TargetAction::Key(vk) => {
            if !keys.iter().any(|k| k.virtual_key == vk) {
                keys.push(KeyState {
                    scan_code: scan_code(vk),
                    code_point: 0,
                    virtual_key: vk,
                    dead_key: false,
                });
            }
        }
        _ => {}
    }
}

fn effective_bits(pad: &PadState) -> u32 {
    let mut bits = pad.buttons;
    if pad.left_trigger >= TRIGGER_DIGITAL_THRESHOLD {
        bits |= LT_BIT;
    }
    if pad.right_trigger >= TRIGGER_DIGITAL_THRESHOLD {
        bits |= RT_BIT;
    }
    bits
}

#[cfg(windows)]
fn host_scan_code(vk: u8) -> u32 {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VK_TO_VSC_EX, MapVirtualKeyW};
    // SAFETY: plain read-only Win32 key mapping query.
    unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) }
}

#[cfg(not(windows))]
fn host_scan_code(_vk: u8) -> u32 {
    0
}

static TABLE: Mutex<BindingTable> = Mutex::new(BindingTable::new());
static ROUTER: Mutex<BindingRouter> = Mutex::new(BindingRouter::new());
/// Serializes tests that mutate the global binding table.
#[cfg(test)]
pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());
/// Bitmask of all raw buttons (including triggers and private/extra bits) held across pads
/// on the latest poll. Read by the F1 "Find a button" helper.
static RAW_HELD_BITS: AtomicU32 = AtomicU32::new(0);

/// Changes the live table and notes whether anything is bound now.
fn change(by: impl FnOnce(&mut BindingTable)) {
    let mut table = TABLE.lock().unwrap_or_else(|e| e.into_inner());
    by(&mut table);
    BOUND.store(!table.is_all_default(), Ordering::Relaxed);
}

/// Loads `[controller]` entries from `settings.ini` into the active binding table.
pub fn load_from_entries<'a>(entries: impl IntoIterator<Item = (&'a str, &'a str)>) -> Vec<String> {
    let (parsed, warnings) = BindingTable::parse_entries(entries);
    change(|table| *table = parsed);
    warnings
}

/// The `VICTORY_*` spelling of a button's variable.
pub fn alias_var(var: &str) -> String {
    var.replacen("XIAOHU_", "VICTORY_", 1)
}

/// Lays the buttons' variables over the table: `get` gives a name's value, if
/// there is one. An empty value is the button's own action. Returns warnings.
pub fn lay_over(get: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let mut warnings = Vec::new();
    change(|table| {
        for (idx, def) in BUTTONS.iter().enumerate() {
            let Some(raw) = get(def.var).or_else(|| get(&alias_var(def.var))) else {
                continue;
            };
            match TargetAction::parse(&raw) {
                Some(action) => table.set(idx, action),
                None => warnings.push(format!("{}: unknown action `{raw}`", def.var)),
            }
        }
    });
    warnings
}

/// Returns the current binding for button index `idx`.
pub fn action_for_button(idx: usize) -> TargetAction {
    TABLE.lock().unwrap_or_else(|e| e.into_inner()).get(idx)
}

/// Updates the live binding for button index `idx`.
pub fn set_action_for_button(idx: usize, action: TargetAction) {
    change(|table| table.set(idx, action));
}

/// Returns the current PlayStation `Create + <button>` binding for button index `idx`.
pub fn action_for_create_chord(idx: usize) -> TargetAction {
    TABLE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_create_chord(idx)
}

/// Updates the live PlayStation `Create + <button>` binding for button index `idx`.
pub fn set_action_for_create_chord(idx: usize, action: TargetAction) {
    change(|table| table.set_create_chord(idx, action));
}

/// Resets every binding in the live table back to `TargetAction::Default`.
pub fn reset_all() {
    change(BindingTable::clear_all);
}

/// Returns the raw button bitmask (including `LT_BIT`, `RT_BIT`, and extra/paddle bits)
/// observed across all connected pads on the latest poll.
pub fn raw_held_bits() -> u32 {
    RAW_HELD_BITS.load(Ordering::Relaxed)
}

/// What a poll does while the bindings are not in effect: with the F1 menu open
/// it notes what is held, for "Find a button" and so that a button held while
/// the first binding is made does not count as pressed anew. The title never
/// gets a private bit.
pub(super) fn pass(pads: &mut [Option<PadState>; PADS], menu_open: bool) {
    if menu_open {
        note_raw_held(pads);
        ROUTER.lock().unwrap_or_else(|e| e.into_inner()).note_held(pads);
    }
    for pad in pads.iter_mut().flatten() {
        pad.buttons &= !PRIVATE_BITS;
    }
}

/// Records raw held bits from `pads`: on every poll with the bindings in
/// effect, and while the F1 menu is open.
fn note_raw_held(pads: &[Option<PadState>; PADS]) {
    let all = pads
        .iter()
        .flatten()
        .fold(0u32, |acc, p| acc | effective_bits(p));
    RAW_HELD_BITS.store(all, Ordering::Relaxed);
}

/// Applies the live binding table on one poll of `Hub::poll` (caller gates on [`enabled`]).
pub(super) fn apply(
    pads: &mut [Option<PadState>; PADS],
    keys: &mut Vec<KeyState>,
    menu_open: bool,
) -> PollOutcome {
    note_raw_held(pads);
    let table = TABLE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut router = ROUTER.lock().unwrap_or_else(|e| e.into_inner());
    router.apply_poll(&table, pads, keys, menu_open, host_scan_code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pad_with(buttons: u32) -> [Option<PadState>; PADS] {
        [
            Some(PadState {
                buttons,
                ..Default::default()
            }),
            None,
            None,
            None,
        ]
    }

    #[test]
    fn bindings_run_once_something_is_bound_unless_switched_off() {
        assert!(!runs(None, false));
        assert!(runs(None, true));
        assert!(runs(Some(true), false));
        assert!(!runs(Some(false), true));
    }

    #[test]
    fn a_buttons_variable_goes_over_its_line_in_the_menus_file() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert!(load_from_entries([("bind_a", "pad:b"), ("bind_x", "none"), ("bind_y", "menu")]).is_empty());
        let lines = [
            ("XIAOHU_PAD_BIND_A", "pad:y"),
            ("XIAOHU_PAD_BIND_X", ""),
            ("VICTORY_PAD_BIND_PADDLE_L1", "key:space"),
            ("XIAOHU_PAD_BIND_B", "nonsense"),
        ];
        let warnings =
            lay_over(|name| lines.iter().find(|(key, _)| *key == name).map(|(_, value)| (*value).to_owned()));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        let action = |name: &str| action_for_button(button_index(name).unwrap());
        assert_eq!(action("a"), TargetAction::PadButton(Y));
        assert_eq!(action("x"), TargetAction::Default, "an empty line is the button's own");
        assert_eq!(action("y"), TargetAction::Menu, "no line: the menu's file counts");
        assert_eq!(action("b"), TargetAction::Default);
        assert_eq!(action("paddle_l1"), TargetAction::Key(0x20));
        assert!(BOUND.load(Ordering::Relaxed));
        reset_all();
        assert!(!BOUND.load(Ordering::Relaxed));
    }

    #[test]
    fn every_button_has_its_own_row_and_variable() {
        for (idx, def) in BUTTONS.iter().enumerate() {
            assert_eq!(def.row, setting_key_for_button(idx));
            assert_eq!(def.var, format!("XIAOHU_PAD_BIND_{}", def.key.to_ascii_uppercase()));
        }
    }

    #[test]
    fn a_button_held_when_the_first_binding_is_made_is_not_pressed_anew() {
        let mut router = BindingRouter::new();
        let mut table = BindingTable::new();
        table.set(button_index("a").unwrap(), TargetAction::Menu);
        router.note_held(&pad_with(A));
        let mut keys = Vec::new();
        let outcome = router.apply_poll(&table, &mut pad_with(A), &mut keys, true, |_| 0);
        assert_eq!(outcome, PollOutcome::default());
        router.apply_poll(&table, &mut pad_with(0), &mut keys, true, |_| 0);
        let outcome = router.apply_poll(&table, &mut pad_with(A), &mut keys, true, |_| 0);
        assert_eq!(outcome.menu_actions, crate::settings::TOGGLE);
    }

    #[test]
    fn button_lookup_covers_every_canonical_key_and_alias() {
        for (i, def) in BUTTONS.iter().enumerate() {
            assert_eq!(button_index(def.key), Some(i), "canonical key {}", def.key);
            assert_eq!(
                button_index(&def.key.to_ascii_uppercase()),
                Some(i),
                "uppercase {}",
                def.key
            );
            for &alias in def.aliases {
                assert_eq!(button_index(alias), Some(i), "alias {alias}");
            }
            assert_eq!(button_index_for_bit(def.bit), Some(i));
        }
        assert_eq!(button_index(""), None);
        assert_eq!(button_index("unknown_btn"), None);
    }

    #[test]
    fn action_parse_and_format_round_trip() {
        let cases = [
            ("default", TargetAction::Default, "default"),
            ("none", TargetAction::Disabled, "none"),
            ("menu", TargetAction::Menu, "menu"),
            ("perf_panel", TargetAction::PerfPanel, "perf_panel"),
            ("stats_panel", TargetAction::PerfPanel, "perf_panel"),
            ("first_person", TargetAction::FirstPerson, "first_person"),
            ("pad:a", TargetAction::PadButton(A), "pad:a"),
            ("pad:cross", TargetAction::PadButton(A), "pad:a"),
            ("pad:lt", TargetAction::PadButton(LT_BIT), "pad:lt"),
            ("key:space", TargetAction::Key(0x20), "key:space"),
            ("key:E", TargetAction::Key(b'E'), "key:e"),
            ("key:f3", TargetAction::Key(0x72), "key:f3"),
            ("key:0x41", TargetAction::Key(b'A'), "key:a"),
            ("key:0xDC", TargetAction::Key(0xDC), "key:0xDC"),
        ];
        for (input, expected, canonical) in cases {
            let parsed = TargetAction::parse(input).unwrap_or_else(|| panic!("failed {input}"));
            assert_eq!(parsed, expected, "input={input}");
            assert_eq!(parsed.to_ini_value(), canonical, "canonical for {input}");
            assert_eq!(TargetAction::parse(canonical), Some(expected));
        }
        // Extra/paddle buttons cannot be targeted as title outputs.
        assert_eq!(TargetAction::parse("pad:paddle_r1"), None);
        assert_eq!(TargetAction::parse("pad:guide"), None);
        assert_eq!(TargetAction::parse("key:not_a_key"), None);
        assert_eq!(TargetAction::parse("nonsense"), None);
    }

    #[test]
    fn parse_entries_records_valid_bindings_and_warns_on_invalid() {
        let (table, warnings) = BindingTable::parse_entries([
            ("bind_paddle_r1", "pad:a"),
            ("bind_x", "none"),
            ("bind_y", "key:space"),
            ("bind_badbtn", "none"),
            ("bind_a", "bad_action"),
            ("unrelated_key", "1"),
        ]);
        assert_eq!(
            table.get(button_index("paddle_r1").unwrap()),
            TargetAction::PadButton(A)
        );
        assert_eq!(
            table.get(button_index("x").unwrap()),
            TargetAction::Disabled
        );
        assert_eq!(
            table.get(button_index("y").unwrap()),
            TargetAction::Key(0x20)
        );
        assert_eq!(warnings.len(), 2);
    }

    #[test]
    fn unbound_table_passes_title_state_unchanged_and_strips_private_bits() {
        let table = BindingTable::new();
        let mut router = BindingRouter::new();
        let mut pads = pad_with(A | B | PADDLE_R1_BIT | GUIDE_BIT);
        pads[0].as_mut().unwrap().left_trigger = 0.75;
        let mut keys = Vec::new();

        let out = router.apply_poll(&table, &mut pads, &mut keys, false, |_| 0);
        assert_eq!(out, PollOutcome::default());
        assert_eq!(pads[0].unwrap().buttons, A | B);
        assert_eq!(pads[0].unwrap().left_trigger, 0.75);
        assert!(keys.is_empty());
    }

    #[test]
    fn paddle_to_pad_button_and_disabled_swallow() {
        let mut table = BindingTable::new();
        table.set(
            button_index("paddle_r1").unwrap(),
            TargetAction::PadButton(A),
        );
        table.set(button_index("b").unwrap(), TargetAction::Disabled);
        let mut router = BindingRouter::new();

        let mut pads = pad_with(PADDLE_R1_BIT | B | X);
        let mut keys = Vec::new();
        router.apply_poll(&table, &mut pads, &mut keys, false, |_| 0);
        // Paddle R1 becomes A, B is swallowed, X stays untouched, private bits stripped.
        assert_eq!(pads[0].unwrap().buttons, A | X);
    }

    #[test]
    fn button_to_keyboard_key_injects_while_held_and_stops_on_release() {
        let mut table = BindingTable::new();
        table.set(button_index("paddle_l1").unwrap(), TargetAction::Key(b'E'));
        let mut router = BindingRouter::new();

        let mut pads = pad_with(PADDLE_L1_BIT);
        let mut keys = Vec::new();
        router.apply_poll(&table, &mut pads, &mut keys, false, |vk| u32::from(vk) + 1);
        assert_eq!(pads[0].unwrap().buttons, 0);
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].virtual_key, b'E');
        assert_eq!(keys[0].scan_code, u32::from(b'E') + 1);

        // Releasing the paddle stops injecting the key on the next poll.
        let mut pads_up = pad_with(0);
        let mut keys_up = Vec::new();
        router.apply_poll(&table, &mut pads_up, &mut keys_up, false, |_| 0);
        assert!(keys_up.is_empty());
    }

    #[test]
    fn trigger_remapping_both_as_source_and_target() {
        let mut table = BindingTable::new();
        table.set(
            button_index("lt").unwrap(),
            TargetAction::PadButton(LEFT_SHOULDER),
        );
        table.set(
            button_index("paddle_r2").unwrap(),
            TargetAction::PadButton(RT_BIT),
        );
        let mut router = BindingRouter::new();

        let mut pads = [
            Some(PadState {
                buttons: PADDLE_R2_BIT,
                left_trigger: 0.9,
                right_trigger: 0.0,
                ..Default::default()
            }),
            None,
            None,
            None,
        ];
        let mut keys = Vec::new();
        router.apply_poll(&table, &mut pads, &mut keys, false, |_| 0);
        let p = pads[0].unwrap();
        assert_eq!(p.buttons, LEFT_SHOULDER);
        assert_eq!(p.left_trigger, 0.0);
        assert_eq!(p.right_trigger, 1.0);
    }

    /// One poll of a pad at rest before, with the bindings `entries`.
    fn polled(entries: &[(&str, &str)], pad: PadState) -> PadState {
        let (table, warnings) = BindingTable::parse_entries(entries.iter().copied());
        assert!(warnings.is_empty(), "{warnings:?}");
        let mut pads = [Some(pad), None, None, None];
        BindingRouter::new().apply_poll(&table, &mut pads, &mut Vec::new(), false, |_| 0);
        pads[0].unwrap()
    }

    #[test]
    fn a_bound_trigger_gives_the_title_nothing_of_its_first_half() {
        let pulled = |left_trigger| PadState { left_trigger, right_trigger: 0.2, ..Default::default() };
        for (pull, buttons) in [(0.1, 0), (0.49, 0), (0.5, X), (1.0, X)] {
            let out = polled(&[("bind_lt", "pad:x")], pulled(pull));
            assert_eq!((out.buttons, out.left_trigger, out.right_trigger), (buttons, 0.0, 0.2), "{pull}");
        }
        assert_eq!(polled(&[("bind_lt", "none")], pulled(0.4)).left_trigger, 0.0);
    }

    #[test]
    fn triggers_that_change_places_keep_their_pull() {
        let pad = PadState { left_trigger: 0.3, right_trigger: 0.8, ..Default::default() };
        let out = polled(&[("bind_lt", "pad:rt"), ("bind_rt", "pad:lt")], pad);
        assert_eq!((out.buttons, out.left_trigger, out.right_trigger), (0, 0.8, 0.3));
        // Both on one: the further pull; a button on a trigger pulls it whole.
        let out = polled(&[("bind_lt", "pad:rt")], pad);
        assert_eq!((out.left_trigger, out.right_trigger), (0.0, 0.8));
        let out = polled(&[("bind_a", "pad:lt")], PadState { buttons: A, ..pad });
        assert_eq!((out.buttons, out.left_trigger, out.right_trigger), (0, 1.0, 0.8));
    }

    #[test]
    fn a_bound_create_or_touchpad_is_not_view_as_well() {
        let buttons = |entries: &[(&str, &str)], buttons| {
            polled(entries, PadState { buttons, ..Default::default() }).buttons
        };
        let create = VIEW | CREATE_BIT;
        let touchpad = VIEW | TOUCHPAD_BIT;
        assert_eq!(buttons(&[("bind_create", "pad:x")], create), X);
        assert_eq!(buttons(&[("bind_create", "none")], create), 0);
        assert_eq!(buttons(&[("bind_create", "pad:x"), ("bind_view", "pad:y")], create), X);
        assert_eq!(buttons(&[("bind_touchpad", "pad:x")], touchpad), X);
        // The one that is not bound is View still.
        assert_eq!(buttons(&[("bind_create", "none")], touchpad), VIEW);
        assert_eq!(buttons(&[("bind_touchpad", "none")], create | TOUCHPAD_BIT), VIEW);
        // Create + Options opens the F1 menu whatever Create does.
        assert_eq!(buttons(&[("bind_create", "none")], create | MENU), VIEW | MENU);
    }

    #[test]
    fn a_line_in_any_script_is_read_without_harm() {
        for text in ["тест", "пробел", "按键空格", "é", "bin\u{e9}_a", "bind_"] {
            assert!(!is_controller_key(text), "{text}");
            assert_eq!(TargetAction::parse(text), None, "{text}");
        }
        assert!(is_controller_key(" BIND_a "));
        let (table, warnings) = BindingTable::parse_entries([("bind_é", "none"), ("bind_a", "клавиша")]);
        assert!(table.is_all_default());
        assert_eq!(warnings.len(), 2);
    }

    #[test]
    fn edge_actions_fire_once_per_press_and_menu_open_only_runs_menu_action() {
        let mut table = BindingTable::new();
        table.set(button_index("paddle_r1").unwrap(), TargetAction::Menu);
        table.set(button_index("paddle_l1").unwrap(), TargetAction::PerfPanel);
        table.set(button_index("a").unwrap(), TargetAction::Disabled);
        let mut router = BindingRouter::new();

        // Press both paddles while closed -> both fire on rising edge.
        let mut pads = pad_with(PADDLE_R1_BIT | PADDLE_L1_BIT);
        let mut keys = Vec::new();
        let out1 = router.apply_poll(&table, &mut pads, &mut keys, false, |_| 0);
        assert_eq!(out1.menu_actions, crate::settings::TOGGLE);
        assert!(out1.toggle_perf_panel);

        // Held on next poll -> neither re-fires.
        let mut pads2 = pad_with(PADDLE_R1_BIT | PADDLE_L1_BIT);
        let out2 = router.apply_poll(&table, &mut pads2, &mut keys, false, |_| 0);
        assert_eq!(out2, PollOutcome::default());

        // Release, then press A + Paddle L1 + Paddle R1 while menu is OPEN:
        // A is NOT swallowed (menu navigation works), PerfPanel does NOT fire, Menu DOES fire.
        let mut pads_rel = pad_with(0);
        router.apply_poll(&table, &mut pads_rel, &mut keys, true, |_| 0);
        let mut pads_open = pad_with(A | PADDLE_R1_BIT | PADDLE_L1_BIT);
        let out3 = router.apply_poll(&table, &mut pads_open, &mut keys, true, |_| 0);
        assert_eq!(out3.menu_actions, crate::settings::TOGGLE);
        assert!(!out3.toggle_perf_panel);
        assert_eq!(pads_open[0].unwrap().buttons, A);
    }

    #[test]
    fn what_closes_the_menu_stays_the_pads_own_button_until_it_is_let_go() {
        let (table, warnings) =
            BindingTable::parse_entries([("bind_b", "pad:a"), ("bind_create_x", "menu")]);
        assert!(warnings.is_empty(), "{warnings:?}");
        let mut router = BindingRouter::new();
        let mut keys = Vec::new();
        let mut poll = |buttons: u32, own_buttons: bool| {
            let mut pads = pad_with(buttons);
            let out = router.apply_poll(&table, &mut pads, &mut keys, own_buttons, |_| 0);
            (pads[0].unwrap().buttons, out.menu_actions)
        };
        // B closes the open menu; while the menu holds B back it stays B, so
        // that the menu's mask takes it out. Bound again, it would be an A.
        assert_eq!(poll(B, true), (B, 0));
        assert_eq!(poll(B, true), (B, 0));
        assert_eq!(poll(B, false), (A, 0));
        assert_eq!(poll(0, false), (0, 0));

        // Create + X closes the menu: X, which is none of the menu's buttons,
        // must not reach the title while Create is still held back.
        assert_eq!(poll(VIEW | CREATE_BIT, true), (VIEW, 0));
        assert_eq!(poll(VIEW | CREATE_BIT | X, true), (VIEW, crate::settings::TOGGLE));
        assert_eq!(poll(VIEW | CREATE_BIT | X, true), (VIEW, 0));
        assert_eq!(poll(X, false), (0, 0));
        assert_eq!(poll(0, false), (0, 0));
        assert_eq!(poll(X, false), (X, 0));
    }

    #[test]
    fn create_chord_latches_suppresses_single_binding_and_rejects_reserved() {
        let (table, warnings) = BindingTable::parse_entries([
            ("bind_x", "pad:y"),
            ("bind_create_x", "perf_panel"),
            ("bind_create_menu", "none"),
            ("bind_create_touchpad", "none"),
            ("bind_create_view", "none"),
            ("bind_create_create", "none"),
        ]);
        assert_eq!(warnings.len(), 4, "all 4 reserved chords must warn");
        assert_eq!(
            table.get_create_chord(button_index("x").unwrap()),
            TargetAction::PerfPanel
        );

        let mut router = BindingRouter::new();
        let mut keys = Vec::new();

        // 1. Hold Create (PlayStation sets VIEW | CREATE_BIT), then press X:
        //    chord fires PerfPanel, X does NOT emit its single `pad:y` binding or title X,
        //    and VIEW is suppressed while firing the chord.
        let mut pads_create = pad_with(VIEW | CREATE_BIT);
        router.apply_poll(&table, &mut pads_create, &mut keys, false, |_| 0);
        let mut pads_chord = pad_with(VIEW | CREATE_BIT | X);
        let out = router.apply_poll(&table, &mut pads_chord, &mut keys, false, |_| 0);
        assert!(out.toggle_perf_panel);
        assert_eq!(pads_chord[0].unwrap().buttons, 0);

        // 2. Release Create while still holding X: X stays latched (no leak to title or single `pad:y`).
        let mut pads_still_x = pad_with(X);
        let out2 = router.apply_poll(&table, &mut pads_still_x, &mut keys, false, |_| 0);
        assert!(!out2.toggle_perf_panel);
        assert_eq!(pads_still_x[0].unwrap().buttons, 0);

        // 3. Release X, then press X alone: single binding (`pad:y`) acts normally again.
        let mut pads_none = pad_with(0);
        router.apply_poll(&table, &mut pads_none, &mut keys, false, |_| 0);
        let mut pads_x_alone = pad_with(X);
        router.apply_poll(&table, &mut pads_x_alone, &mut keys, false, |_| 0);
        assert_eq!(pads_x_alone[0].unwrap().buttons, Y);
    }
}
