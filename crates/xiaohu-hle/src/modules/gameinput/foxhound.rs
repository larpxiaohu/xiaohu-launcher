//! FoxHound keyboard and mouse controls (`controls.txt`):
//! 24 dual-slot pad bindings, raw mouse stick response curve (`deadzone`,
//! `curve`, `full_at`, `sensitivity`, `invert_y`), key-cap prompt mapping,
//! and live-editable `%LOCALAPPDATA%\victory\controls.txt` seeding.
//!
//! Pure Rust with zero GPU crate dependencies.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;

use xiaohu_core::pad::PadControl;

/// The 24 FoxHound virtual pad functions and their default dual-slot Windows
/// virtual key codes (`0` = unbound).
pub const FUNCTIONS: [(&str, [u8; 2]); 24] = [
    ("menu", [0x1B, 0]),
    ("view", [0x09, 0]),
    ("a", [0x0D, 0x20]),
    ("b", [0x08, 0]),
    ("x", [b'X', 0]),
    ("y", [b'Y', 0]),
    ("up", [0x26, 0]),
    ("down", [0x28, 0]),
    ("left", [0x25, 0]),
    ("right", [0x27, 0]),
    ("lb", [b'Q', 0]),
    ("rb", [b'E', 0]),
    ("ls", [b'F', 0x10]),
    ("rs", [b'H', 0x04]),
    ("lt", [b'Z', 0x02]),
    ("rt", [b'C', 0x01]),
    ("move_up", [b'W', 0]),
    ("move_down", [b'S', 0]),
    ("move_left", [b'A', 0]),
    ("move_right", [b'D', 0]),
    ("look_up", [b'I', 0]),
    ("look_down", [b'K', 0]),
    ("look_left", [b'J', 0]),
    ("look_right", [b'L', 0]),
];

/// Display labels for each of the 24 FoxHound pad functions.
pub const FUNCTION_LABELS: [&str; 24] = [
    "MENU (START)",
    "VIEW (BACK)",
    "A",
    "B",
    "X",
    "Y",
    "D-PAD UP",
    "D-PAD DOWN",
    "D-PAD LEFT",
    "D-PAD RIGHT",
    "LEFT BUMPER (LB)",
    "RIGHT BUMPER (RB)",
    "LEFT STICK CLICK (LS)",
    "RIGHT STICK CLICK (RS)",
    "LEFT TRIGGER (LT)",
    "RIGHT TRIGGER (RT)",
    "MOVE FORWARD",
    "MOVE BACK",
    "MOVE LEFT",
    "MOVE RIGHT",
    "LOOK UP",
    "LOOK DOWN",
    "LOOK LEFT",
    "LOOK RIGHT",
];

/// Mapping from each [`FUNCTIONS`] index to its corresponding [`PadControl`].
const PAD_CONTROLS: [PadControl; 24] = [
    PadControl::Menu,
    PadControl::View,
    PadControl::A,
    PadControl::B,
    PadControl::X,
    PadControl::Y,
    PadControl::Up,
    PadControl::Down,
    PadControl::Left,
    PadControl::Right,
    PadControl::LeftShoulder,
    PadControl::RightShoulder,
    PadControl::LeftStick,
    PadControl::RightStick,
    PadControl::LeftTrigger,
    PadControl::RightTrigger,
    PadControl::LeftStickUp,
    PadControl::LeftStickDown,
    PadControl::LeftStickLeft,
    PadControl::LeftStickRight,
    PadControl::RightStickUp,
    PadControl::RightStickDown,
    PadControl::RightStickLeft,
    PadControl::RightStickRight,
];

/// Human-readable key or mouse button name for a Windows virtual key code.
pub fn key_name(vk: u8) -> String {
    match vk {
        0 => "-".into(),
        0x01 => "MOUSE LEFT".into(),
        0x02 => "MOUSE RIGHT".into(),
        0x04 => "MOUSE MIDDLE".into(),
        0x05 => "MOUSE SIDE 1".into(),
        0x06 => "MOUSE SIDE 2".into(),
        0x08 => "BACKSPACE".into(),
        0x09 => "TAB".into(),
        0x0D => "ENTER".into(),
        0x10 => "SHIFT".into(),
        0x11 => "CTRL".into(),
        0x12 => "ALT".into(),
        0x14 => "CAPS LOCK".into(),
        0x1B => "ESC".into(),
        0x20 => "SPACE".into(),
        0x21 => "PAGE UP".into(),
        0x22 => "PAGE DOWN".into(),
        0x23 => "END".into(),
        0x24 => "HOME".into(),
        0x25 => "LEFT".into(),
        0x26 => "UP".into(),
        0x27 => "RIGHT".into(),
        0x28 => "DOWN".into(),
        0x2D => "INSERT".into(),
        0x2E => "DELETE".into(),
        0x30..=0x39 | 0x41..=0x5A => (vk as char).to_string(),
        0x60..=0x69 => format!("NUM {}", vk - 0x60),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0xA0 => "LSHIFT".into(),
        0xA1 => "RSHIFT".into(),
        0xA2 => "LCTRL".into(),
        0xA3 => "RCTRL".into(),
        0xA4 => "LALT".into(),
        0xA5 => "RALT".into(),
        _ => format!("0X{vk:02X}"),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Controls {
    pub keys: [[u8; 2]; 24],
    /// The mouse turns the camera (the right stick), and the cursor is
    /// hidden and kept in the window while the title is in front.
    pub mouse: bool,
    /// Sensitivity multiplier over [`Controls::full_at`] (default `1.0`).
    pub sensitivity: f32,
    pub invert_y: bool,
    /// Minimum stick deflection when the mouse moves at all, clearing the
    /// title's inner right-stick deadzone (default `0.2`).
    pub deadzone: f32,
    /// Response curve exponent applied to normalized mouse speed
    /// (`0.3` to `3.0`; default `1.0` = linear).
    pub curve: f32,
    /// Mouse counts per second, at `sensitivity = 1.0`, that reach full stick
    /// deflection (`200` to `20000`; default `1200`).
    pub full_at: f32,
}

impl Default for Controls {
    fn default() -> Self {
        Controls {
            keys: FUNCTIONS.map(|(_, keys)| keys),
            mouse: true,
            sensitivity: 1.0,
            invert_y: false,
            deadzone: 0.2,
            curve: 1.0,
            full_at: 1200.0,
        }
    }
}

impl Controls {
    /// Parses `<function> <hex_vk> [<hex_vk>]` lines plus `mouse 0|1`,
    /// `sensitivity <x>`, `invert_y 0|1`, `deadzone <x>`, `curve <x>`, and
    /// `full_at <n>`. Omitted entries retain their defaults.
    pub fn parse(text: &str) -> Controls {
        let mut c = Controls::default();
        for line in text.trim_start_matches('\u{FEFF}').lines() {
            let trimmed = line.split(['#', ';']).next().unwrap_or("").trim();
            let mut words = trimmed.split_whitespace();
            let Some(name) = words.next() else { continue };
            let number = |w: Option<&str>| {
                w.and_then(|v| v.parse::<f32>().ok())
                    .filter(|v| v.is_finite())
            };
            match name {
                "mouse" => c.mouse = words.next() != Some("0"),
                "invert_y" => c.invert_y = words.next() == Some("1"),
                "sensitivity" => {
                    c.sensitivity =
                        number(words.next()).map_or(c.sensitivity, |v| v.clamp(0.05, 20.0));
                }
                "deadzone" => {
                    c.deadzone = number(words.next()).map_or(c.deadzone, |v| v.clamp(0.0, 0.9));
                }
                "curve" => c.curve = number(words.next()).map_or(c.curve, |v| v.clamp(0.3, 3.0)),
                "full_at" => {
                    c.full_at = number(words.next()).map_or(c.full_at, |v| v.clamp(200.0, 20000.0));
                }
                _ => {
                    if let Some(i) = FUNCTIONS.iter().position(|(n, ..)| *n == name) {
                        let mut keys = [0u8; 2];
                        for (key, word) in keys.iter_mut().zip(words) {
                            let hex = word
                                .strip_prefix("0x")
                                .or_else(|| word.strip_prefix("0X"))
                                .unwrap_or(word);
                            *key = u8::from_str_radix(hex, 16).unwrap_or(0);
                        }
                        c.keys[i] = keys;
                    }
                }
            }
        }
        c
    }

    pub fn text(&self) -> String {
        let mut text = format!(
            "mouse {}\nsensitivity {}\ninvert_y {}\ndeadzone {}\ncurve {}\nfull_at {}\n",
            self.mouse as u8,
            self.sensitivity,
            self.invert_y as u8,
            self.deadzone,
            self.curve,
            self.full_at
        );
        for ((name, _), [a, b]) in FUNCTIONS.iter().zip(self.keys) {
            text.push_str(&format!("{name} {a:02X} {b:02X}\n"));
        }
        text
    }

    /// Other pad functions that also use virtual key `vk` (excluding `slot` in `0..48`).
    pub fn duplicate_labels(&self, slot: usize, vk: u8) -> Vec<&'static str> {
        if vk == 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for m in 0..FUNCTIONS.len() * 2 {
            if m != slot && self.keys[m / 2][m % 2] == vk {
                let label = FUNCTION_LABELS[m / 2];
                if !out.contains(&label) {
                    out.push(label);
                }
            }
        }
        out
    }

    /// Key bindings formatted for `xiaohu_game::prompts::use_bound_keys`.
    /// When mouse look is enabled, right-stick directions are omitted so their
    /// prompts keep the stick glyph.
    pub fn bound_keys(&self) -> Vec<(PadControl, Vec<u8>)> {
        let count = if self.mouse { 20 } else { 24 };
        (0..count)
            .map(|i| {
                let mut vks = Vec::with_capacity(2);
                for vk in self.keys[i] {
                    if vk != 0 && !vks.contains(&vk) {
                        vks.push(vk);
                    }
                }
                (PAD_CONTROLS[i], vks)
            })
            .collect()
    }
}

/// Converts smoothed mouse velocity `(vx, vy)` (counts/sec) into a right-stick
/// deflection vector using FoxHound's `deadzone`, `curve`, `full_at`,
/// `sensitivity`, and `invert_y` parameters.
pub fn mouse_stick(vx: f32, vy: f32, c: &Controls) -> (f32, f32) {
    let speed = vx.hypot(vy);
    let push = speed * c.sensitivity / c.full_at;
    if push < 0.01 {
        return (0.0, 0.0);
    }
    let shaped = if c.curve == 1.0 {
        push.min(1.0)
    } else {
        push.min(1.0).powf(c.curve)
    };
    let m = c.deadzone + (1.0 - c.deadzone) * shaped;
    let flip = if c.invert_y { 1.0 } else { -1.0 };
    (m * vx / speed, flip * m * vy / speed)
}

fn controls_path(
    controls_file: Option<OsString>,
    victory_home: Option<OsString>,
    local_app_data: Option<OsString>,
) -> io::Result<PathBuf> {
    let non_empty = |v: Option<OsString>| v.filter(|s| !s.is_empty()).map(PathBuf::from);
    non_empty(controls_file)
        .or_else(|| non_empty(victory_home).map(|p| p.join("controls.txt")))
        .or_else(|| non_empty(local_app_data).map(|p| p.join("victory").join("controls.txt")))
        .ok_or_else(|| io::Error::other("no controls directory"))
}

/// Resolves `%LOCALAPPDATA%\victory\controls.txt` (or `VICTORY_CONTROLS_FILE` /
/// `VICTORY_HOME\controls.txt`), creating and seeding it with defaults on first use.
pub fn file() -> io::Result<PathBuf> {
    #[cfg(test)]
    {
        ensure_file(xiaohu_core::test_home::require("controls.txt").join("controls.txt"))
    }
    #[cfg(not(test))]
    {
        let controls_file = std::env::var_os("XIAOHU_CONTROLS_FILE")
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var_os("VICTORY_CONTROLS_FILE").filter(|s| !s.is_empty()));
        let home = std::env::var_os("XIAOHU_HOME")
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var_os("VICTORY_HOME").filter(|s| !s.is_empty()));
        let path = controls_path(controls_file, home, std::env::var_os("LOCALAPPDATA"))?;
        ensure_file(path)
    }
}

fn ensure_file(path: PathBuf) -> io::Result<PathBuf> {
    if !path.exists() {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        match std::fs::File::create_new(&path) {
            Ok(mut f) => f.write_all(Controls::default().text().as_bytes())?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
    }
    Ok(path)
}

/// Loads `controls.txt` (seeding it if missing) and returns key bindings for
/// `XIAOHU_PROMPTS=keys`.
pub fn bound_keys() -> Vec<(PadControl, Vec<u8>)> {
    let controls = file()
        .ok()
        .and_then(|p| std::fs::read(p).ok())
        .map(|bytes| Controls::parse(&super::mouse::decode_controls(&bytes)))
        .unwrap_or_default();
    controls.bound_keys()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_partial_profile() {
        let c = Controls::parse("a 41 42\ncurve nan\nfull_at 4\ndeadzone 9");
        assert_eq!(c.keys[2], [65, 66]);
        assert_eq!(c.keys[3], [8, 0]);
        assert_eq!((c.curve, c.full_at, c.deadzone), (1.0, 200.0, 0.9));
        assert_eq!(Controls::parse(&c.text()), c);
    }

    #[test]
    fn mouse_stick_response_curve() {
        let c = Controls::default();
        assert_eq!(mouse_stick(600.0, 0.0, &c), (0.6, 0.0));
        assert_eq!(mouse_stick(0.0, 1200.0, &c), (0.0, -1.0));
        let c = Controls::parse("curve 2\nfull_at 2400\ninvert_y 1");
        assert_eq!(mouse_stick(0.0, 1200.0, &c), (0.0, 0.4));
    }

    #[test]
    fn key_names_duplicates_paths_and_prompts() {
        assert_eq!(key_name(0), "-");
        assert_eq!(key_name(0x01), "MOUSE LEFT");
        assert_eq!(key_name(0x02), "MOUSE RIGHT");
        assert_eq!(key_name(0x04), "MOUSE MIDDLE");
        assert_eq!(key_name(0x05), "MOUSE SIDE 1");
        assert_eq!(key_name(0x06), "MOUSE SIDE 2");
        assert_eq!(key_name(0x1B), "ESC");
        assert_eq!(key_name(0x2E), "DELETE");
        assert_eq!(key_name(0x65), "NUM 5");
        assert_eq!(key_name(0x71), "F2");
        assert_eq!(key_name(b'W'), "W");

        let mut c = Controls::default();
        assert!(c.duplicate_labels(0, 0).is_empty());
        assert!(c.duplicate_labels(0, 0x1B).is_empty());
        c.keys[3][1] = 0x20;
        assert_eq!(c.duplicate_labels(7, 0x20), vec!["A"]);

        let parsed = Controls::parse(
            "\u{FEFF}a 20\r\nrt 43 02\r\nmouse 0\r\nsensitivity 2.5\r\ninvert_y 1\r\ncurve 1.5\r\nfull_at 2400\r\nnonsense 1\r\n",
        );
        assert_eq!(parsed.keys[2], [0x20, 0]);
        assert_eq!(parsed.keys[15], [0x43, 0x02]);
        assert!(!parsed.mouse && parsed.invert_y);
        assert_eq!(
            (parsed.sensitivity, parsed.curve, parsed.full_at),
            (2.5, 1.5, 2400.0)
        );
        assert_eq!(Controls::parse(&parsed.text()), parsed);

        // Prompt bindings match controls.txt and omit right stick when mouse=1.
        let default_prompts = Controls::default().bound_keys();
        assert_eq!(default_prompts.len(), 20);
        assert_eq!(
            default_prompts.iter().find(|(k, _)| *k == PadControl::A).unwrap().1,
            vec![0x0D, 0x20]
        );
        assert_eq!(
            default_prompts.iter().find(|(k, _)| *k == PadControl::RightTrigger).unwrap().1,
            vec![b'C', 0x01]
        );
        // With mouse=0, look keys are included too.
        assert_eq!(parsed.bound_keys().len(), 24);

        let p = controls_path(
            Some("".into()),
            Some(r"C:\Home".into()),
            Some(r"C:\AppData".into()),
        )
        .unwrap();
        assert_eq!(p, PathBuf::from(r"C:\Home\controls.txt"));
        let p = controls_path(None, Some("".into()), Some(r"C:\AppData".into())).unwrap();
        assert_eq!(p, PathBuf::from(r"C:\AppData\victory\controls.txt"));
        let p = controls_path(
            Some(r"D:\custom\controls.txt".into()),
            Some(r"C:\Home".into()),
            Some(r"C:\AppData".into()),
        )
        .unwrap();
        assert_eq!(p, PathBuf::from(r"D:\custom\controls.txt"));
    }

    #[test]
    fn ensure_file_seeds_default_controls_txt_once() {
        let dir = std::env::temp_dir().join(format!("xiaohu-foxhound-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("controls.txt");
        let created = ensure_file(path.clone()).unwrap();
        assert_eq!(created, path);
        let parsed = Controls::parse(&std::fs::read_to_string(&path).unwrap());
        assert_eq!(parsed, Controls::default());
        std::fs::write(&path, "sensitivity 2.25\n").unwrap();
        ensure_file(path.clone()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "sensitivity 2.25\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
