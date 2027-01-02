//! The rows "Memory" and "Advanced" of Xiaohu Native's menu, by their keys there: what the native program does with each (`docs/F1_MENU.md`).
//!
//! The menu asks [`about`] whether a row can be changed, and calls [`set`] with Xiaohu Native's key and value. Only rows that change something here take one: the
//! others say why not, so that none pretends to work. At the start the same come from the environment ([`begins`]), under the names in [`ROWS`].
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::Relaxed};

use crate::render::{self, limit};
use crate::system::{cores, trim};

/// What a row can do here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Does {
    /// A change counts at once. These are its values, Xiaohu Native's; the first is the native program's own.
    Now(&'static [&'static str]),
    /// The native renderer always works the way the row asks for.
    Always(&'static str),
    /// There is nothing here that the row could change.
    Nothing(&'static str),
}

pub struct Row {
    pub key: &'static str,
    /// The variable that sets it at the start.
    pub var: Option<&'static str>,
    pub does: Does,
}

const fn now(key: &'static str, var: &'static str, values: &'static [&'static str]) -> Row {
    Row { key, var: Some(var), does: Does::Now(values) }
}

const fn always(key: &'static str, why: &'static str) -> Row {
    Row { key, var: None, does: Does::Always(why) }
}

const fn nothing(key: &'static str, why: &'static str) -> Row {
    Row { key, var: None, does: Does::Nothing(why) }
}

pub static ROWS: &[Row] = &[
    now("card_budget", "XIAOHU_NATIVE_CARD_BUDGET_MB", &["", "4096", "6144", "8192", "10240", "12288", "16384", "20480"]),
    now("rrb", "XIAOHU_NATIVE_RRB", &["0", "1"]),
    Row {
        key: "host_cache",
        var: None,
        does: Does::Now(crate::render::host_cache::CHOICES),
    },
    now("ram_trim", "XIAOHU_NATIVE_RAM_TRIM", &["driver-cache", "soft", "whole", "off"]),
    now("pipeline_release", "XIAOHU_NATIVE_PIPELINE_RELEASE", &["1", "0"]),
    now("audio_heap_lock", "XIAOHU_NATIVE_AUDIO_HEAP_LOCK", &["0", "1"]),
    now("skip_title_asserts", "XIAOHU_NATIVE_SKIP_TITLE_ASSERTS", &["0", "1"]),
    now("what_limits_fps", "XIAOHU_NATIVE_WHAT_LIMITS_FPS", &["0", "1"]),
    now("advisor", "XIAOHU_NATIVE_ADVISOR", &["1", "0"]),
    now("fps_line", "XIAOHU_NATIVE_FPS_LINE", &["1", "0"]),
    now("cores", "XIAOHU_NATIVE_CORES", &["free", "ccd"]),
    now("fog_filter", "XIAOHU_NATIVE_FOG_FILTER", &["0", "1"]),
    now("water_filter", "XIAOHU_NATIVE_WATER_FILTER", &["1", "0"]),
    always("rebar", "The game writes straight into the card's memory. The renderer needs that and has no other way."),
    always("wc_no_back", "Only the few pictures the game itself reads are copied back."),
    always("inplace_view", "The card reads the game's memory where it is; nothing is copied for it first."),
    always("soft_views", "No Windows views of the memory are made or cut, so there is nothing to freeze at."),
    nothing("texture_no_wait", "A draw waits, 50 ms at most, only for a texture whose result the game keeps. Without the wait such a picture would stay wrong."),
    nothing("texture_pass_budget", "Textures are not looked through once a frame: they go to the card from a thread of their own, on its copy queue."),
    always("relay", "The game's own threads record the card's lists, and its own thread hands them over in order."),
    always("card_steps", "Queues wait for each other on the card, not on the processor."),
    always("placed_fills", "Constants and copies run on the card in the order the game gave them."),
    nothing("narrow_barriers", "Changes of a texture's layout name exactly what they wait for. Those of memory wait for everything, as the game asks: it does not say for what."),
    nothing("indirect_batch", "Each of the game's indirect draws goes to the card by itself, with nothing translated that could be shared."),
    nothing("card_buffers_min_kb", "Memory is not compared to find changes: the card works in the game's own."),
    always("port_constants", "Constants are read where the game wrote them."),
    always("thin", "There is one list, the one the game records. No second one is made from it."),
    nothing("join_parts", "The game's lists are not cut into parts, so there are none to join. What follows without a wait goes to the card in one call."),
    always("async_submit", "The game's own thread for it hands the lists over, beside the one that records."),
    always("bake_flush_narrow", "Work that the game keeps waits for its own textures, not for all."),
    nothing("early_depth", "The finished programs have the depth test the game's have. Nothing is translated while it runs."),
];

/// Which of its values each row has.
static AT: [AtomicUsize; 32] = [const { AtomicUsize::new(0) }; 32];
const _: () = assert!(ROWS.len() <= AT.len());
/// Whether the start's advice is wanted, and what limits the frames is shown.
static ADVICE: AtomicBool = AtomicBool::new(true);
static LIMITS: AtomicBool = AtomicBool::new(false);
/// Whether the frame rate is there while no panel says it.
static FPS_LINE: AtomicBool = AtomicBool::new(true);

/// What the driver's profile had for the game's programs at this start, in MiB; nought: no answer.
pub(crate) static SHADER_HEAP: AtomicU32 = AtomicU32::new(0);

/// MiB the driver's profile had at this start, for the line under the figures (`render/driver_profile.rs` reads it).
pub fn shader_heap() -> Option<u32> {
    Some(SHADER_HEAP.load(Relaxed)).filter(|&mib| mib > 0)
}

/// Where the title's program is: its first address and how many bytes.
static TITLE: std::sync::OnceLock<(usize, usize)> = std::sync::OnceLock::new();

fn find(key: &str) -> Option<usize> {
    ROWS.iter().position(|row| row.key == key)
}

/// What the row with Xiaohu Native's `key` does here.
pub fn about(key: &str) -> Option<&'static Row> {
    find(key).map(|i| &ROWS[i])
}

/// Why this computer has nothing the row could change, where another has.
pub fn not_here(key: &str) -> Option<&'static str> {
    (key == "cores" && !cores::there())
        .then_some("For processors made of two parts with a cache each, such as a Ryzen 9 with 12 or 16 cores. Here there is nothing to choose.")
}

/// The value it has.
pub fn is(key: &str) -> Option<&'static str> {
    let i = find(key)?;
    let Does::Now(values) = ROWS[i].does else { return None };
    values.get(AT[i].load(Relaxed)).copied()
}

/// Gives a row one of its values. False: this row cannot be changed, or not to that.
pub fn set(key: &str, value: &str) -> bool {
    let Some(i) = find(key) else { return false };
    let Does::Now(values) = ROWS[i].does else { return false };
    let Some(at) = values.iter().position(|v| *v == value.trim()) else { return false };
    AT[i].store(at, Relaxed);
    let (value, on) = (values[at], values[at] == "1");
    match key {
        "card_budget" => limit::set_most(value.parse().ok()),
        "rrb" => limit::set_beside(on),
        "host_cache" => {
            if !render::host_cache::set(value) {
                return false;
            }
        }
        "ram_trim" => trim::set(trim::Mode::named(value).unwrap_or(trim::Mode::Off)),
        "pipeline_release" => render::pipelines_stay(!on),
        "cores" => cores::keep(value == "ccd"),
        "fog_filter" => render::smooth::ask_fog(on),
        "water_filter" => render::smooth::ask_water(on),
        "audio_heap_lock" => xiaohu_native_sound::stays(on),
        "skip_title_asserts" => {
            let Some(&(base, bytes)) = TITLE.get() else { return false };
            xiaohu_native_loader::step_over_checks(base, bytes, on);
        }
        "what_limits_fps" => {
            LIMITS.store(on, Relaxed);
            crate::panels::changed();
        }
        "advisor" => ADVICE.store(on, Relaxed),
        "fps_line" => {
            FPS_LINE.store(on, Relaxed);
            crate::panels::changed();
        }
        _ => return false,
    }
    tracing::info!("the menu's {key} is {}", if value.is_empty() { "as Windows has it" } else { value });
    true
}

pub(crate) fn advice() -> bool {
    ADVICE.load(Relaxed)
}

pub(crate) fn limits() -> bool {
    LIMITS.load(Relaxed)
}

pub(crate) fn fps_line() -> bool {
    FPS_LINE.load(Relaxed)
}

/// F4: shows or hides the frame rate, until the next start.
pub(crate) fn turn_fps_line() {
    set("fps_line", if fps_line() { "0" } else { "1" });
}

/// F2: shows or hides what limits the frames.
pub(crate) fn turn_limits() {
    set("what_limits_fps", if limits() { "0" } else { "1" });
}

/// Before the card, the sound and the system: the rows as the environment has them, else as they are by themselves. The title's program is at `base`.
pub(crate) fn begins(base: usize, bytes: usize) {
    let _ = TITLE.set((base, bytes));
    for row in ROWS {
        let (Some(var), Does::Now(values)) = (row.var, row.does) else { continue };
        let asked = std::env::var(var).ok();
        if let Some(asked) = asked.as_deref().filter(|text| !set(row.key, text)) {
            tracing::warn!("{var}={asked}: it has to be one of {}", values.join(", "));
        } else if asked.is_some() {
            continue;
        }
        // (Only this one does something without being asked.)
        if row.key == "ram_trim" {
            set(row.key, values[0]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_takes_its_own_values_and_no_others() {
        // (One that no other test depends on.)
        assert!(set("what_limits_fps", "1") && limits() && is("what_limits_fps") == Some("1"));
        assert!(!set("what_limits_fps", "2") && limits());
        turn_limits();
        assert!(!limits() && is("what_limits_fps") == Some("0"));
        assert!(!set("relay", "2") && is("relay").is_none() && !set("what", "1"));
    }

    #[test]
    fn every_row_that_cannot_change_says_why() {
        for (i, row) in ROWS.iter().enumerate() {
            assert_eq!(find(row.key), Some(i), "{} is there twice", row.key);
            match row.does {
                Does::Now(values) => assert!(values.len() > 1),
                Does::Always(why) | Does::Nothing(why) => assert!(!why.is_empty() && row.var.is_none()),
            }
        }
    }

    #[test]
    fn water_filter_defaults_on_and_turns_off() {
        let _one = render::smooth::test_lock();
        assert_eq!(is("water_filter"), Some("1"));
        assert!(render::smooth::water_asked());
        assert!(set("water_filter", "0") && is("water_filter") == Some("0") && !render::smooth::water_asked());
        assert!(!set("water_filter", "2") && !render::smooth::water_asked());
        assert!(set("water_filter", "1") && is("water_filter") == Some("1") && render::smooth::water_asked());
    }
}
