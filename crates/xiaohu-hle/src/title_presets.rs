//! The graphics presets the title read from its own data (build 1.0.2.1 only).
//!
//! At its start the settings manager reads `platform:/data/settings/presets.zmt`
//! (the name is scrambled in the image, +0x1d6ff00) into a table of its own:
//! key to preset, at manager +0x2470. The boot then takes one of them by the
//! console (+0x5b56bc0): `0xdeadbeef` on Series S, `0xbeefbabe` on Series X.
//! Nothing in the title takes another one while the game runs. The data hold
//! five.
//!
//! Three switches, all off:
//! - `XIAOHU_PRESET_LIST=1`: one log line with the keys. Reads only.
//! - `XIAOHU_PRESET_DUMP=1`: every preset field by field, side by side, read
//!   by the title's own function into blocks of ours ([`booting`]).
//! - `XIAOHU_PRESET_KEY=<hex>`: the picture part of another preset in place
//!   of the console's. The output size, the frame rate and the fields that
//!   size the rendering, memory or queues stay the console's ([`KEPT`]), and
//!   so does the key in the block; and medium sun shadows do not become low
//!   ones ([`SUN_SHADOWS_AT`]). What the title makes of the console itself
//!   (memory pools, texture budgets) does not come from the preset and is not
//!   touched. The layer's settings go over all this at the apply that follows.

use std::ops::Range;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};

use xiaohu_game::settings::{BLOCK_SIZE, Kind, SETTINGS, Setting, Target};

use crate::settings::{get, value_text};

/// The table in the manager: `u32` groups, `u32` entries, pointer to groups.
const TABLE_AT: usize = 0x2470;
/// The preset the boot took, in the current block (+0x848 + 0x6f0).
const TAKEN_AT: usize = 0xF38;
/// A group: 16 marks of one byte (top bit set = empty), then 16 entries of
/// 16 bytes, the key first.
const GROUP: usize = 0x110;
/// More groups than this is not the table we know.
const MOST_GROUPS: usize = 64;

/// The preset's key in a settings block.
const KEY_AT: usize = 0x6F0;
/// The graphics and advanced graphics parts of a settings block: all that is
/// taken of another preset. The video part (output size, frame rate, display
/// interval) begins at its end.
const PICTURE: Range<usize> = 0x460..0x628;
/// The block's one field that owns memory (a text of the title's): emptied in
/// our copies, so that the title's function cannot free what is not ours.
const TEXT: Range<usize> = 0x668..0x678;
/// Words in [`PICTURE`] that stay the console's own: they set the size of
/// what is rendered, of memory, or the queues, or are the player's.
static KEPT: [(usize, &str); 9] = [
    (0x490, "gamma"),
    (0x49C, "desired_fps"),
    (0x4CC, "taa"),
    (0x4F0, "async_compute_enabled"),
    (0x51C, "hair_gpu_memory_budget"),
    (0x564, "texture_streaming_quality"),
    (0x594, "scaling_mode"),
    (0x598, "+0x598 (beside scaling_mode)"),
    (0x5C4, "transfer_queues_enabled"),
];
/// The sun's shadow quality. The title's maps are 1536, 1280, 2048 and 4096
/// wide for low (0), medium, high and ultra: low in place of medium (Series S)
/// is 1.44 times the pixels, in place of high (Series X) it is fewer.
const SUN_SHADOWS_AT: usize = 0x4A0;
/// Fields known from the title's code that are no option of ours.
static READ: [(usize, &str); 3] = [
    (0x494, "ambient_lighting_quality"),
    (0x578, "particle_lighting_quality"),
    (0x5E4, "volumetrics_raymarch_quality"),
];
/// A field whose key holds one of these is logged even where all presets
/// agree.
static ALWAYS: [&str; 13] = [
    "resolution",
    "frame_rate",
    "fps",
    "sync_interval",
    "scaling",
    "shadow",
    "light",
    "water",
    "volumetric",
    "tree",
    "detail",
    "cull",
    "vehicle",
];

/// The title's `load(manager, key, block) -> bool`.
pub type Load = unsafe extern "system" fn(usize, u32, usize) -> u8;

/// 0 = not looked at, 1 = nothing (more) to do, 2 = asked for.
static STATE: AtomicU8 = AtomicU8::new(0);

/// The keys of the entries in use, sorted.
fn keys(groups: &[u8]) -> Vec<u32> {
    let mut out = Vec::new();
    for group in groups.chunks_exact(GROUP) {
        for slot in 0..16 {
            if group[slot] & 0x80 == 0 {
                let at = 16 + slot * 16;
                out.push(u32::from_le_bytes([group[at], group[at + 1], group[at + 2], group[at + 3]]));
            }
        }
    }
    out.sort_unstable();
    out
}

fn name(key: u32) -> String {
    match key {
        0xDEAD_BEEF => "0xdeadbeef (Series S)".to_owned(),
        0xBEEF_BABE => "0xbeefbabe (Series X)".to_owned(),
        _ => format!("{key:#010x} (never taken by the title)"),
    }
}

/// Logs the title's presets once. One atomic load when off or done.
///
/// # Safety
/// `manager` must be the title's settings manager (build 1.0.2.1), after its
/// start, on a thread that may read it.
pub unsafe fn once(manager: usize) {
    if STATE.load(Relaxed) == 1 {
        return;
    }
    if STATE.load(Relaxed) == 0 {
        let asked = std::env::var("XIAOHU_PRESET_LIST")
            .or_else(|_| std::env::var("VICTORY_PRESET_LIST"))
            .is_ok_and(|v| v.trim() == "1");
        STATE.store(if asked { 2 } else { 1 }, Relaxed);
        if !asked {
            return;
        }
    }
    STATE.store(1, Relaxed);
    // SAFETY: the manager (the caller).
    let Some(held) = (unsafe { table(manager) }) else {
        return;
    };
    // SAFETY: the manager's own field (the caller).
    let taken = unsafe { ((manager + TAKEN_AT) as *const u32).read() };
    let list: Vec<String> = held.into_iter().map(name).collect();
    tracing::info!("title presets: {} in the title's data: {}; taken: {}", list.len(), list.join(", "), name(taken));
}

/// The keys in the manager's table; `None`, with a warning, if it does not
/// look like the table we know.
///
/// # Safety
/// As [`once`].
unsafe fn table(manager: usize) -> Option<Vec<u32>> {
    // SAFETY: the manager's own fields (the caller).
    let (count, entries, at) = unsafe {
        (
            ((manager + TABLE_AT) as *const u32).read() as usize,
            ((manager + TABLE_AT + 4) as *const u32).read() as usize,
            ((manager + TABLE_AT + 8) as *const usize).read(),
        )
    };
    if at == 0 || !at.is_multiple_of(16) || count == 0 || count > MOST_GROUPS || !count.is_power_of_two() || entries > count * 16 {
        tracing::warn!("title presets: no table to read ({count} groups, {entries} entries)");
        return None;
    }
    // SAFETY: the title's table of `count` groups, filled at its start and
    // not changed before its end.
    let groups = unsafe { std::slice::from_raw_parts(at as *const u8, count * GROUP) };
    Some(keys(groups))
}

/// What `XIAOHU_PRESET_DUMP` and `XIAOHU_PRESET_KEY` ask for.
struct Asked {
    dump: bool,
    key: Option<u32>,
}

fn asked() -> &'static Asked {
    static ASKED: OnceLock<Asked> = OnceLock::new();
    ASKED.get_or_init(|| {
        let text = std::env::var("XIAOHU_PRESET_KEY")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| std::env::var("VICTORY_PRESET_KEY").ok())
            .filter(|v| !v.trim().is_empty());
        let key = text.as_deref().and_then(parse_key);
        if key.is_none()
            && let Some(text) = &text
        {
            tracing::warn!("title presets: XIAOHU_PRESET_KEY={text} is no key of up to 8 hex digits: the title takes its own preset");
        }
        Asked {
            dump: xiaohu_core::switch::on_either("XIAOHU_PRESET_DUMP", "VICTORY_PRESET_DUMP"),
            key,
        }
    })
}

/// Whether the boot's choice is to be hooked at all.
pub fn wanted() -> bool {
    asked().dump || asked().key.is_some()
}

/// The menu's "Low": the title's own lighter preset.
pub(crate) const LOW: u32 = 0x7c3f_7b63;

/// A key as written: hex digits, `0x` or not, or the menu's word for one.
pub(crate) fn parse_key(text: &str) -> Option<u32> {
    let t = text.trim();
    if t.eq_ignore_ascii_case("low") {
        return Some(LOW);
    }
    let t = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t);
    if !t.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(t, 16).ok()
}

/// Which preset the boot gets.
#[derive(Debug, PartialEq, Eq)]
enum Choice {
    /// The console's, as without us.
    Own,
    /// The one asked for is not in the title's data: the console's.
    Unknown(u32),
    Take(u32),
}

fn choose(asked: Option<u32>, own: u32, held: &[u32]) -> Choice {
    match asked {
        None => Choice::Own,
        Some(key) if key == own => Choice::Own,
        Some(key) if held.contains(&key) => Choice::Take(key),
        Some(key) => Choice::Unknown(key),
    }
}

/// A settings block of ours, aligned as the title's.
#[derive(Clone)]
struct Block(Vec<u128>);

impl Block {
    /// A copy of the title's block, its [`TEXT`] emptied.
    ///
    /// # Safety
    /// `block` must be [`BLOCK_SIZE`] readable bytes.
    unsafe fn copy(block: *const u8) -> Self {
        let mut copy = Self(vec![0u128; BLOCK_SIZE.div_ceil(16)]);
        // SAFETY: BLOCK_SIZE bytes on both sides, ours new.
        unsafe { std::ptr::copy_nonoverlapping(block, copy.0.as_mut_ptr().cast::<u8>(), BLOCK_SIZE) };
        copy.bytes_mut()[TEXT].fill(0);
        copy
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the vector holds BLOCK_SIZE bytes or more.
        unsafe { std::slice::from_raw_parts(self.0.as_ptr().cast::<u8>(), BLOCK_SIZE) }
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: as above, borrowed mutably.
        unsafe { std::slice::from_raw_parts_mut(self.0.as_mut_ptr().cast::<u8>(), BLOCK_SIZE) }
    }
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// Puts the picture part of `preset` into `block`, both [`BLOCK_SIZE`] bytes,
/// but for [`KEPT`] and low sun shadows in place of medium ones
/// ([`SUN_SHADOWS_AT`]). The number of words changed, and the names of the
/// kept ones the preset has otherwise.
fn merge(block: &mut [u8], preset: &[u8]) -> (usize, Vec<&'static str>) {
    let mut changed = 0;
    let mut kept: Vec<&'static str> = Vec::new();
    for at in PICTURE.step_by(4) {
        if word(block, at) == word(preset, at) {
            continue;
        }
        if at == SUN_SHADOWS_AT && word(block, at) == 1 && word(preset, at) == 0 {
            kept.push("directional_shadow_quality");
            continue;
        }
        match KEPT.iter().find(|k| k.0 == at) {
            Some(k) => kept.push(k.1),
            None => {
                block[at..at + 4].copy_from_slice(&preset[at..at + 4]);
                changed += 1;
            }
        }
    }
    (changed, kept)
}

/// A word no option of ours names: a small whole number, a plausible
/// fraction, or its bits.
fn word_text(v: u32) -> String {
    let whole = v as i32;
    let part = f32::from_bits(v);
    if (-65536..=65536).contains(&whole) {
        whole.to_string()
    } else if part.is_finite() && (1e-4..1e6).contains(&part.abs()) {
        part.to_string()
    } else {
        format!("{v:#010x}")
    }
}

/// One line of the side by side, a `*` at each value that is not the first
/// column's; `None` if all are alike and `always` is not set.
fn row(name: &str, texts: &[String], always: bool) -> Option<String> {
    let first = texts.first()?;
    if !always && texts.iter().all(|t| t == first) {
        return None;
    }
    let list: Vec<String> = texts.iter().map(|t| if t == first { t.clone() } else { format!("{t}*") }).collect();
    Some(format!("{name}: {}", list.join(" | ")))
}

/// The presets side by side, one line a field: those that differ and those of
/// [`ALWAYS`]. Every column is [`BLOCK_SIZE`] bytes.
fn rows(columns: &[&[u8]]) -> Vec<String> {
    let mut out = Vec::new();
    let mut named = vec![false; BLOCK_SIZE];
    let mut fields: Vec<(usize, &Setting)> = Vec::new();
    for s in SETTINGS {
        match s.target {
            Target::Field { at, kind } => {
                let len = if kind == Kind::Bool { 1 } else { 4 };
                named[at..at + len].fill(true);
                fields.push((at, s));
            }
            Target::OutputSize { width_at, height_at } => {
                named[width_at..width_at + 4].fill(true);
                named[height_at..height_at + 4].fill(true);
                fields.push((width_at, s));
            }
            _ => {}
        }
    }
    fields.sort_by_key(|f| f.0);
    for (_, s) in fields {
        let mut texts: Vec<String> = Vec::new();
        for c in columns {
            // SAFETY: a column is a whole block.
            if let Some(v) = unsafe { get(c.as_ptr(), s.target) } {
                texts.push(value_text(s, v));
            }
        }
        out.extend(row(s.key, &texts, ALWAYS.iter().any(|w| s.key.contains(*w))));
    }
    for at in (0..BLOCK_SIZE).step_by(4) {
        if TEXT.contains(&at) {
            continue;
        }
        // The bytes of this word that no option names.
        let free = |i: usize| if named[at + i] { 0u8 } else { 0xFF };
        let mask = u32::from_le_bytes([free(0), free(1), free(2), free(3)]);
        if mask == 0 {
            continue;
        }
        let mut texts: Vec<String> = Vec::new();
        for c in columns {
            let v = word(c, at) & mask;
            texts.push(if at == KEY_AT { format!("{v:#010x}") } else { word_text(v) });
        }
        match READ.iter().find(|r| r.0 == at) {
            Some(r) => out.extend(row(r.1, &texts, true)),
            None => out.extend(row(&format!("+{at:#05x}"), &texts, false)),
        }
    }
    out
}

/// In place of the boot's taking of its preset: `own` is that, as it was, and
/// its answer is returned. Then the dump, once, and the preset asked for.
///
/// # Safety
/// `manager` must be the title's settings manager with its table of presets
/// read, `block` the settings block its boot fills ([`BLOCK_SIZE`] bytes,
/// writable, used by this thread alone), `load` the title's function for them.
pub unsafe fn booting(manager: usize, block: usize, own: impl FnOnce() -> u64, load: Load) -> u64 {
    static DUMPED: AtomicBool = AtomicBool::new(false);
    // The block before any preset: what the title itself loads one over.
    // SAFETY: the caller's block.
    let before = unsafe { Block::copy(block as *const u8) };
    let answer = own();
    // SAFETY: the caller's manager.
    let Some(held) = (unsafe { table(manager) }) else {
        return answer;
    };
    // SAFETY: the caller's block, whose key the title has just written.
    let taken = unsafe { ((block + KEY_AT) as *const u32).read() };
    let read = |key: u32| -> Option<Block> {
        let mut copy = before.clone();
        // SAFETY: the title's function with its manager and a block of ours
        // it may write.
        let found = unsafe { load(manager, key, copy.bytes_mut().as_mut_ptr() as usize) };
        (found != 0).then_some(copy)
    };
    if asked().dump && !DUMPED.swap(true, Relaxed) {
        // The console's own first: the others are marked against it.
        let mut order = vec![taken];
        order.extend(held.iter().copied().filter(|&k| k != taken));
        let mut names: Vec<String> = Vec::new();
        let mut blocks: Vec<Block> = Vec::new();
        for key in order {
            if let Some(b) = read(key) {
                names.push(name(key));
                blocks.push(b);
            }
        }
        let columns: Vec<&[u8]> = blocks.iter().map(Block::bytes).collect();
        tracing::info!("title presets, side by side (* = not the first one's value): {}", names.join(" | "));
        for line in rows(&columns) {
            tracing::info!("title presets: {line}");
        }
    }
    match choose(asked().key, taken, &held) {
        Choice::Own => {}
        Choice::Unknown(key) => {
            let list: Vec<String> = held.iter().copied().map(name).collect();
            tracing::warn!("title presets: {key:#010x} is not in the title's data ({}): {} stays", list.join(", "), name(taken));
        }
        Choice::Take(key) => match read(key) {
            None => tracing::warn!("title presets: the title did not read {}: {} stays", name(key), name(taken)),
            Some(preset) => {
                // SAFETY: the caller's block, writable and this thread's alone.
                let bytes = unsafe { std::slice::from_raw_parts_mut(block as *mut u8, BLOCK_SIZE) };
                let (changed, kept) = merge(bytes, preset.bytes());
                tracing::info!(
                    "title presets: {} in place of {}: {changed} words of the picture part changed; kept from the console's where they differ: {}",
                    name(key),
                    name(taken),
                    if kept.is_empty() { "none".to_owned() } else { kept.join(", ") }
                );
            }
        },
    }
    answer
}

#[cfg(test)]
mod tests {
    use super::{
        BLOCK_SIZE, Block, Choice, GROUP, KEPT, KEY_AT, PICTURE, SETTINGS, SUN_SHADOWS_AT, TEXT, Target, choose, keys, merge,
        name, parse_key, rows, word, word_text,
    };

    #[test]
    fn only_entries_in_use_are_listed() {
        let mut groups = vec![0u8; 2 * GROUP];
        for group in groups.chunks_exact_mut(GROUP) {
            group[..16].fill(0x80);
        }
        let mut put = |group: usize, slot: usize, key: u32| {
            let base = group * GROUP;
            groups[base + slot] = (key & 0x7F) as u8;
            let at = base + 16 + slot * 16;
            groups[at..at + 4].copy_from_slice(&key.to_le_bytes());
        };
        put(0, 3, 0xDEAD_BEEF);
        put(1, 15, 0xBEEF_BABE);
        // A key left behind under an empty mark does not count.
        groups[16..20].copy_from_slice(&7u32.to_le_bytes());
        assert_eq!(keys(&groups), [0xBEEF_BABE, 0xDEAD_BEEF]);
        assert_eq!(keys(&[]), Vec::<u32>::new());
    }

    #[test]
    fn a_third_preset_is_named_as_unused() {
        assert!(name(0xDEAD_BEEF).contains("Series S"));
        assert!(name(0xBEEF_BABE).contains("Series X"));
        assert_eq!(name(0x12), "0x00000012 (never taken by the title)");
    }

    #[test]
    fn a_key_is_hex_with_or_without_0x() {
        assert_eq!(parse_key("0xcafebabe"), Some(0xCAFE_BABE));
        assert_eq!(parse_key(" CAFED00D "), Some(0xCAFE_D00D));
        assert_eq!(parse_key("0X7c3f7b63"), Some(0x7C3F_7B63));
        for bad in ["", "0x", "series-x", "+5", "-1", "0x1cafebabe", "cafe babe"] {
            assert_eq!(parse_key(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn only_a_key_in_the_data_is_taken() {
        let held = [0x7C3F_7B63, 0xBEEF_BABE, 0xDEAD_BEEF];
        let own = 0xDEAD_BEEF;
        assert_eq!(choose(None, own, &held), Choice::Own);
        assert_eq!(choose(Some(own), own, &held), Choice::Own);
        assert_eq!(choose(Some(0x7C3F_7B63), own, &held), Choice::Take(0x7C3F_7B63));
        assert_eq!(choose(Some(0x1234), own, &held), Choice::Unknown(0x1234));
        assert_eq!(choose(Some(0xBEEF_BABE), own, &[]), Choice::Unknown(0xBEEF_BABE));
    }

    #[test]
    fn another_preset_changes_the_picture_part_only() {
        let mut block = vec![1u8; BLOCK_SIZE];
        let preset = vec![2u8; BLOCK_SIZE];
        let (changed, kept) = merge(&mut block, &preset);
        assert_eq!(kept.len(), KEPT.len());
        assert_eq!(changed, PICTURE.len() / 4 - KEPT.len());
        for (at, b) in block.iter().enumerate() {
            let held = !PICTURE.contains(&at) || KEPT.iter().any(|k| (k.0..k.0 + 4).contains(&at));
            assert_eq!(*b, if held { 1 } else { 2 }, "+{at:#x}");
        }
        // The output size, the frame rate, the display interval and the key.
        for at in [0x654, 0x658, 0x660, 0x664, KEY_AT] {
            assert!(!PICTURE.contains(&at), "+{at:#x}");
        }
        let same = block.clone();
        assert_eq!(merge(&mut block, &same), (0, Vec::new()));
    }

    #[test]
    fn low_sun_shadows_do_not_take_the_place_of_medium_ones() {
        let row = SETTINGS.iter().find(|s| s.key == "directional_shadow_quality").expect("the sun's row");
        assert!(matches!(row.target, Target::Field { at: SUN_SHADOWS_AT, .. }));
        // The console's, the preset's, and what comes out.
        for (own, other, out) in [(1u8, 0u8, 1u32), (2, 0, 0), (3, 0, 0), (0, 1, 1), (1, 2, 2), (0, 0, 0)] {
            let mut block = vec![0u8; BLOCK_SIZE];
            let mut preset = block.clone();
            block[SUN_SHADOWS_AT] = own;
            preset[SUN_SHADOWS_AT] = other;
            let (changed, kept) = merge(&mut block, &preset);
            assert_eq!(word(&block, SUN_SHADOWS_AT), out, "{other} over {own}");
            let stays = (own, other) == (1, 0);
            assert_eq!(kept.contains(&"directional_shadow_quality"), stays, "{other} over {own}");
            assert_eq!(changed, usize::from(own != other && !stays), "{other} over {own}");
        }
    }

    #[test]
    fn the_side_by_side_names_what_it_knows() {
        let first = vec![0u8; BLOCK_SIZE];
        let mut second = first.clone();
        second[0x4C0] = 2; // particle_quality
        second[0x500] = 1; // decal_quality
        second[0x5E4] = 3; // volumetrics_raymarch_quality
        second[0x470] = 7; // no name
        second[TEXT.start] = 9;
        let lines = rows(&[first.as_slice(), second.as_slice()]);
        for line in [
            "particle_quality: low | high*",
            "decal_quality: low | medium*",
            "volumetrics_raymarch_quality: 0 | 3*",
            "+0x470: 0 | 7*",
            // Alike, but always shown.
            "tree_quality: low | low",
        ] {
            assert!(lines.iter().any(|l| l == line), "{line} not in {lines:#?}");
        }
        assert!(!lines.iter().any(|l| l.starts_with("pom_quality") || l.starts_with("+0x668")));
        assert!(rows(&[]).is_empty());
    }

    #[test]
    fn an_unnamed_word_reads_as_what_it_looks_like() {
        assert_eq!(word_text(3), "3");
        assert_eq!(word_text(u32::MAX), "-1");
        assert_eq!(word_text(0.5f32.to_bits()), "0.5");
        assert_eq!(word_text(0xCAFE_BABE), "0xcafebabe");
    }

    #[test]
    fn a_copy_of_a_block_owns_no_text_of_the_titles() {
        let block = vec![5u128; BLOCK_SIZE.div_ceil(16)];
        // SAFETY: BLOCK_SIZE bytes of ours.
        let copy = unsafe { Block::copy(block.as_ptr().cast::<u8>()) };
        assert!(copy.bytes()[TEXT].iter().all(|&b| b == 0));
        assert_eq!(copy.bytes()[0], 5);
        assert_eq!(copy.bytes()[0x680], 5);
    }
}
