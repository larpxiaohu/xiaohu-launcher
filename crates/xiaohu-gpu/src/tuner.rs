//! `XIAOHU_TUNE` (off by default): while somebody plays, tries speed switches
//! that change no picture, one group at a time, and keeps on what this PC runs
//! faster with. The rule, and why it can be trusted, is in
//! [`xiaohu_core::tune`]; here is what it needs from the layer.
//!
//! Licensed under GPL-3.0-or-later.
//!
//! - **The clock** is the title's present ([`presented`]): the time from one to
//!   the next, over a stretch, is the time of a frame, whoever holds it up.
//! - **Play** is what `crate::guard` calls so: no menu, no film, no load, no cut
//!   just now. The window must be in front, and no limit on the frame rate may
//!   be what holds it.
//! - **What is tried** ([`SWITCHES`]) are words of `crate::live_words`, which can
//!   change in any frame. One the player set himself, either way, is left alone.
//! - **The file** ([`FILE`], in the data folder) names card, driver and version,
//!   what was found, and who is on trial. It is on the disk before a switch is
//!   turned on for the first time: a game that goes down leaves its name there.
//!   A thread of its own writes it; nothing waits for it but the next trial.
//! - Where `XIAOHU_AT` has steps of its own, a run is being measured, and this
//!   stands back.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::*};
use std::time::Instant;

use crate::guard::sign;
use xiaohu_core::tune::{Act, Candidate, Is, Limit, Look, Tuner};

const UNREAD: u8 = 0;
const OFF: u8 = 1;
const ON: u8 = 2;

static ENABLED: AtomicU8 = AtomicU8::new(UNREAD);

/// Live status shown beside the row's description in the F1 menu when active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Testing switch `done + 1` of `total`; `kept` switches kept so far.
    Trying { done: usize, total: usize, kept: usize },
    /// Paused (menu, cutscene, loading, or capped frame rate); `kept` kept so far.
    Paused { kept: usize },
    /// Finished testing all candidate switches for this card, driver and version.
    Done { kept: usize },
}

/// Whether `XIAOHU_TUNE` is currently on.
#[inline]
pub fn on() -> bool {
    match ENABLED.load(Acquire) {
        UNREAD => read_initial(),
        state => state == ON,
    }
}

#[cold]
fn read_initial() -> bool {
    let wanted = xiaohu_core::switch::asked_either("XIAOHU_TUNE", "VICTORY_TUNE")
        .unwrap_or(xiaohu_core::menu_defaults::TUNE_PC);
    let to = if wanted { ON } else { OFF };
    if ENABLED.compare_exchange(UNREAD, to, AcqRel, Relaxed).is_ok() && wanted {
        tracing::info!("tuner: on, asked for at the start (XIAOHU_TUNE)");
    }
    ENABLED.load(Relaxed) == ON
}

/// Switches `XIAOHU_TUNE` while the game runs (from the F1 menu or `XIAOHU_AT`).
/// Off, the next present turns off all it had turned on.
pub fn ask(wanted: bool) {
    if on() == wanted {
        return;
    }
    ENABLED.store(if wanted { ON } else { OFF }, Release);
    tracing::info!(on = wanted, "tuner: asked for while the game runs (XIAOHU_TUNE)");
}

/// `XIAOHU_AT` word `tune=1|0|on|off`.
pub(crate) fn ask_word(value: &str) -> bool {
    let wanted = match value.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => true,
        "0" | "off" | "false" | "no" => false,
        _ => return false,
    };
    ask(wanted);
    true
}

// ------------------------------------------------------------- what is tried

/// A word of `crate::live_words`: the picture is the same with it, and it can
/// change between any two frames.
struct Switch {
    candidate: Candidate,
    /// The switches that say the same, without `XIAOHU_`: what the player set
    /// himself is left alone.
    set_by: &'static [&'static str],
    may: fn() -> bool,
}

/// No more processors than the title and the layer keep busy together (a mixed
/// processor's small cores counted).
fn few_processors() -> bool {
    std::thread::available_parallelism().is_ok_and(|n| n.get() <= 20)
}

/// What is tried, in this order. (Another one is a line here. It must be exact,
/// right in either form for every list on its way, and worth 0.1 ms or more:
/// less than that takes hours of play to see.)
const SWITCHES: [Switch; 2] = [
    Switch {
        candidate: Candidate { name: "small", limit: Limit::Card, skip_frames: 10 },
        set_by: &[
            "GI_FILL_FAST",
            "GI_FILL_SKIP",
            "DEPTH_COPY_DIRECT",
            "DEPTH_COPY_LISTS",
            "DEPTH_UPSCALE_LAZY",
            "TWIN_ONE_PLANE",
            "SHARPEN_DIRECT",
            "SPLIT_AS_MADE",
            "LET_GO_JOINED",
            "CLEAR_BARS_ONLY",
        ],
        may: || true,
    },
    Switch {
        candidate: Candidate { name: "record_first", limit: Limit::Processor, skip_frames: 0 },
        set_by: &["OPT_RECORD_PRIORITY", "CRITICAL_THREADS"],
        may: few_processors,
    },
];

/// Whether the player said anything about it.
fn set_by_hand(switch: &Switch) -> bool {
    switch.set_by.iter().any(|name| {
        ["XIAOHU_", "VICTORY_"].iter().any(|maker| {
            std::env::var_os(format!("{maker}{name}"))
                .is_some_and(|v| !v.to_string_lossy().trim().is_empty())
        })
    })
}

/// Whether `XIAOHU_AT` has steps other than `tune`.
fn measured(plan: &str) -> bool {
    plan.split([',', ';'])
        .map(str::trim)
        .filter(|step| !step.is_empty())
        .any(|step| step.split_once(' ').is_none_or(|(_, rest)| !rest.trim().starts_with("tune=")))
}

// ----------------------------------------------------------------- the frame

struct State {
    tuner: Tuner,
    acts: Vec<Act>,
    /// The frame time, over the last half second or so.
    ms: f32,
    last_us: u64,
    presents: u32,
    focused: bool,
    card_full: bool,
    /// Something other than our own menu stands in the way of a trial.
    barred: bool,
    /// What the player plays with now, since when, and what the rule was told.
    setting: u64,
    setting_us: u64,
    told: u64,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// [`State`] is being made, or was: once a run.
static MADE: AtomicBool = AtomicBool::new(false);
/// Something of it may be on.
static RUNS: AtomicBool = AtomicBool::new(false);
/// The card is lost: the end of this run is no end as it should be.
static GONE: AtomicBool = AtomicBool::new(false);

/// At each present of the title's, behind the steps of the frame plan.
pub(crate) fn presented() {
    if !on() {
        if RUNS.load(Relaxed) && RUNS.swap(false, AcqRel) {
            let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(state) = state.as_mut() {
                state.tuner.leave(&mut state.acts);
                state.act();
                tracing::info!("tuner: off, and all it had turned on");
            }
        }
        return;
    }
    if !MADE.load(Relaxed) && !MADE.swap(true, AcqRel) {
        begin();
    }
    // (Held elsewhere for the menu's figures or at the end alone: this present
    // then says nothing.)
    let Ok(mut state) = STATE.try_lock() else { return };
    let Some(state) = state.as_mut() else { return };
    RUNS.store(true, Relaxed);
    let look = state.look();
    state.enter(&look);
    state.tuner.step(&look, &mut state.acts);
    state.act();
}

impl State {
    fn look(&mut self) -> Look {
        let now_us = crate::host::now_us();
        let ms = now_us.saturating_sub(self.last_us) as f32 / 1000.0;
        self.last_us = now_us;
        self.ms += (ms.min(250.0) - self.ms) * 0.05;
        if self.presents.is_multiple_of(4) {
            let window = crate::host::presentation_hwnd() as usize;
            self.focused = window == 0 || crate::dxgi::focus::is_window_focused(window);
        }
        self.presents = self.presents.wrapping_add(1);
        // The busy share comes every few seconds; 1 where nobody counts it.
        let share = crate::moment::card_share();
        self.card_full = if self.card_full { share >= 0.8 } else { share >= 0.9 };
        // (The driver's limits and other programs' show in the frames alone: the rule sees to them.)
        let limited = crate::frame::active_cap_interval()
            .max(crate::frame::fps_cap_interval())
            .is_some_and(|cap| f64::from(self.ms) < 1050.0 * cap.as_secs_f64());
        // (Long frames for want of memory say nothing of a switch.)
        let otherwise = !self.focused || limited || crate::cardmem::shared_or_commit_tight();
        let verdict = crate::guard::now();
        self.barred = otherwise || verdict.frame == 0 || stopped(verdict.signs) & !sign::OVERLAY != 0;
        Look {
            now_us,
            open: plays(verdict) && !otherwise,
            card_full: self.card_full,
            setting: setting(),
            steps: STEPS.load(Relaxed),
            uneven: UNEVEN.load(Relaxed),
            did: self.tuner.trying().map_or(0, |k| crate::live_words::did(SWITCHES[k].candidate.name)),
            saved: SAVED.load(Acquire),
        }
    }

    /// Says what the player plays with, once that has stood for a second of play.
    fn enter(&mut self, look: &Look) {
        if !look.open || look.setting != self.setting {
            (self.setting, self.setting_us) = (look.setting, look.now_us);
        } else if self.told != self.setting && look.now_us - self.setting_us >= 1_000_000 {
            self.told = self.setting;
            self.tuner.enter(&place(), &mut self.acts);
        }
    }

    fn act(&mut self) {
        for act in self.acts.drain(..) {
            match act {
                Act::Set(k, on) => {
                    crate::live_words::ask(SWITCHES[k].candidate.name, if on { "1" } else { "0" });
                }
                Act::Save(number) => save(number, self.tuner.text(true)),
                Act::Said(k) => {
                    let (name, is, gain, pairs) = self.tuner.about(k);
                    if is == Is::Open {
                        tracing::info!("tuner: {name}: nothing to do for it here, so it is not tried");
                        continue;
                    }
                    tracing::info!(
                        gain = format_args!("{:.1} %", 100.0 * gain),
                        pairs,
                        "tuner: {name}: {}",
                        is.word()
                    );
                }
            }
        }
    }
}

/// Whether the title is played in this frame. A long frame alone does not end
/// that: it would hide what a switch does.
fn plays(verdict: crate::guard::Verdict) -> bool {
    verdict.frame != 0 && !verdict.own_way && stopped(verdict.signs) == 0
}

/// Those of `signs` that end play.
fn stopped(signs: u32) -> u32 {
    const NOT: u32 = crate::guard::OWN_WAY | sign::CUT | sign::CUT_AHEAD | sign::TELEPORT | sign::RESET | sign::RIDE;
    signs & NOT
}

/// What decides how much work a switch can save: another number, another
/// question. Never 0. (Ray tracing is the run's: [`place`].)
fn setting() -> u64 {
    let [w, h] = crate::host::output_size().unwrap_or_default().map(u64::from);
    let generates = crate::dlssfg::running().map_or(0, |g| g as u64 + 1);
    1 | (w & 0xffff) << 1
        | (h & 0xffff) << 17
        | u64::from(crate::dlss::upscaler() & 0xff) << 33
        | generates << 41
        | u64::from(crate::dlssfg::generated_each() & 0xff) << 49
}

/// The same as a word for the file, without how many frames are generated: that
/// changes by itself.
fn place() -> String {
    let rays = if crate::hwrt_policy::decision().enabled { "rays" } else { "no-rays" };
    let generates = crate::dlssfg::running().map_or(0, |g| g as u32 + 1);
    let [w, h] = crate::host::output_size().unwrap_or_default();
    format!("{rays}/upscaler{}/generator{generates}/{w}x{h}", crate::dlss::upscaler())
}

/// Steps from one shown picture to the next, and how many of them were uneven:
/// where frame generation is paced, by the card's own ends.
static STEPS: AtomicU64 = AtomicU64::new(0);
static UNEVEN: AtomicU64 = AtomicU64::new(0);

/// The card had a shown picture done at `now`; `alone`: seen by itself. As
/// `crate::brain` counts them.
pub(crate) fn note_picture(now: Instant, alone: bool) {
    if !RUNS.load(Relaxed) {
        return;
    }
    // (One thread at a time comes here, under the pacer's lock.)
    static LAST_US: AtomicU64 = AtomicU64::new(0);
    static STEP_US: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::us_of(now);
    let last = LAST_US.swap(if alone { now } else { 0 }, Relaxed);
    let step = if alone && last != 0 { now.saturating_sub(last) } else { 0 };
    let before = STEP_US.swap(step, Relaxed);
    if step == 0 || before == 0 || step.max(before) > 250_000 {
        return;
    }
    let (short, long) = (step.min(before), step.max(before));
    STEPS.fetch_add(1, Relaxed);
    if short * 4 < long * 3 && long - short > 1_500 {
        UNEVEN.fetch_add(1, Relaxed);
    }
}

/// Current live status for the F1 menu (`None` when off or before the core runs).
pub fn status() -> Option<Status> {
    if !on() {
        return None;
    }
    let state = STATE.try_lock().ok()?;
    let state = state.as_ref()?;
    let (done, total, kept) = state.tuner.counts();
    if total == 0 {
        // Nothing here to try: all of it set by hand, or not for this card.
        return None;
    }
    // (Asked for by the menu, which itself stands in the way: that is no pause.)
    Some(if done == total {
        Status::Done { kept }
    } else if !state.barred && state.tuner.waits(state.card_full) {
        Status::Trying { done, total, kept }
    } else {
        Status::Paused { kept }
    })
}

// ------------------------------------------------------------------ the file

const FILE: &str = "tuned-for-this-pc.txt";

/// The number of the last state on the disk.
static SAVED: AtomicU32 = AtomicU32::new(0);
/// Held by who writes; the newest number written or given up for a newer one.
static WRITER: Mutex<u32> = Mutex::new(0);

#[cfg(not(test))]
fn path() -> Option<PathBuf> {
    Some(crate::dred_after_hang::data_dir()?.join(FILE))
}

/// (No test writes to a player's folder.)
#[cfg(test)]
fn path() -> Option<PathBuf> {
    None
}

/// Writes `text` whole or not at all, and through to the disk. Tries again for a
/// moment: a virus scanner may hold a file that has just been written.
fn write(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let new = path.with_extension("tmp");
    let once = || {
        let mut file = std::fs::File::create(&new)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&new, path)
    };
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut written = once();
    for _ in 0..5 {
        if written.is_ok() {
            return written;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        written = once();
    }
    if written.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    written
}

/// State `number` to the disk, on a thread of its own. Where that fails nothing
/// more is tried.
fn save(number: u32, text: String) {
    let spawned = std::thread::Builder::new().name("xiaohu-tune-save".into()).spawn(move || {
        let mut newest = WRITER.lock().unwrap_or_else(|e| e.into_inner());
        if *newest >= number {
            return;
        }
        *newest = number;
        match path().ok_or_else(|| std::io::Error::other("no data folder")).and_then(|path| write(&path, &text)) {
            Ok(()) => SAVED.store(number, Release),
            Err(error) => {
                tracing::warn!(%error, "tuner: {FILE} cannot be written, so nothing is tried from here on");
            }
        }
    });
    if let Err(error) = spawned {
        tracing::warn!(%error, "tuner: no thread to write {FILE}, so nothing is tried from here on");
    }
}

/// The title ends as it should (`xiaohu_hle`'s orderly shutdown).
pub fn ends() {
    if GONE.load(Acquire) || !MADE.load(Acquire) {
        return;
    }
    // The presenting thread holds it for a moment only; if it stands in there
    // for good, that is no orderly end.
    for _ in 0..20 {
        if let Ok(mut state) = STATE.try_lock() {
            if let (Some(state), Some(path)) = (state.as_mut(), path()) {
                let text = state.tuner.ends();
                let mut newest = WRITER.lock().unwrap_or_else(|e| e.into_inner());
                *newest = u32::MAX;
                if let Err(error) = write(&path, &text) {
                    tracing::warn!(%error, "tuner: {FILE} not written at the end");
                }
            }
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// The card is lost: who is on trial stays named in the file.
pub(crate) fn device_lost() {
    GONE.store(true, Release);
}

/// Intel's drivers under which the card is lost whatever we do: the switch on
/// trial would be blamed for it, and for good.
const LOSES_THE_CARD: [&str; 1] = ["32.0.101.9175"];

/// Makes [`State`] on a thread of its own: it reads a file and builds shaders.
fn begin() {
    // The guard's signs, which say when somebody plays.
    crate::moment::want();
    let plan = std::env::var("XIAOHU_AT").unwrap_or_default();
    if measured(&plan) {
        tracing::info!("tuner: stands back, XIAOHU_AT has steps of its own");
        return;
    }
    let spawned = std::thread::Builder::new().name("xiaohu-tune".into()).spawn(|| {
        let Some(host) = crate::host::host() else { return };
        let driver = host.driver_version_string();
        if crate::host::is_intel_vendor() && LOSES_THE_CARD.contains(&driver.as_str()) {
            tracing::info!(driver, "tuner: stands back, this driver loses the card by itself");
            return;
        }
        let switches = SWITCHES.each_ref().map(|s| (s.candidate, (s.may)() && !set_by_hand(s)));
        // What has shaders of its own to make makes them now, not in a frame.
        // (Where the driver still compiles for the title that takes its time.)
        for _ in 0..600 {
            if switches.iter().all(|(s, may)| !may || crate::live_words::ready(s.name)) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        let switches = switches.map(|(s, may)| (s, may && crate::live_words::ready(s.name)));
        let pc = format!(
            "{} | {driver} | {}",
            host.adapter_name(),
            xiaohu_core::version::VERSION
        );
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |t| t.as_nanos() as u64);
        let mut tuner = Tuner::new(&switches, &pc, seed);
        if let Some(text) = path().and_then(|path| std::fs::read_to_string(path).ok())
            && let Some(name) = tuner.read(&text)
        {
            tracing::warn!("tuner: the last run did not end as it should while {name} was on: it stays off from now on");
        }
        let (done, total, kept) = tuner.counts();
        let tried: Vec<&str> = switches.iter().filter(|(_, may)| *may).map(|(s, _)| s.name).collect();
        tracing::info!(pc, done, total, kept, file = FILE, "tuner: tries {}", tried.join(", "));
        *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(State {
            tuner,
            acts: Vec::with_capacity(16),
            ms: 0.0,
            last_us: 0,
            presents: 0,
            focused: false,
            card_full: true,
            barred: true,
            setting: 0,
            setting_us: 0,
            told: 0,
        });
    });
    if let Err(error) = spawned {
        tracing::warn!(%error, "tuner: no thread to begin on");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ask_word_accepts_switch_words_and_rejects_junk() {
        let prev = ENABLED.load(Acquire);
        assert!(ask_word("1"));
        assert!(on());
        assert!(ask_word("off"));
        assert!(!on());
        assert!(ask_word("yes"));
        assert!(on());
        assert!(ask_word("0"));
        assert!(!on());
        assert!(!ask_word("maybe"));
        assert!(!ask_word(""));
        ENABLED.store(prev, Release);
    }

    #[test]
    fn a_measured_run_is_left_alone() {
        assert!(!measured(""));
        assert!(!measured("300 tune=1, 900 tune=0"));
        assert!(measured("300 tune=1, 900 gi_fast=2"));
        assert!(measured("1-99999/250 nothing=1|0"));
        assert!(measured("junk"));
    }

    #[test]
    fn the_switches_are_words_with_a_name_fit_for_the_file() {
        for (k, switch) in SWITCHES.iter().enumerate() {
            let name = switch.candidate.name;
            assert!(name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'), "{name}");
            assert!(SWITCHES[..k].iter().all(|s| s.candidate.name != name), "{name}");
            assert!(!switch.set_by.is_empty(), "{name}");
            assert!(crate::live_words::ask(name, "0"), "{name}");
        }
    }

    #[test]
    fn a_long_frame_does_not_end_play_but_a_menu_does() {
        use crate::guard::Verdict;
        let seen = |signs, own_way| plays(Verdict { frame: 7, signs, own_way, ..Verdict::default() });
        assert!(seen(0, false) && seen(sign::HITCH, false) && seen(sign::AIM | sign::SWING, false));
        for signs in [sign::MENU, sign::CUTSCENE, sign::LOADING, sign::CUT, sign::UNKNOWN] {
            assert!(!seen(signs, false));
        }
        assert!(!seen(0, true));
        assert!(!plays(Verdict::default()));
    }

    #[test]
    fn the_file_is_whole_and_replaced() {
        let dir = std::env::temp_dir().join(format!("xiaohu-tune-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // (The folder need not be there.)
        let path = dir.join("data").join(FILE);
        write(&path, "one\n").unwrap();
        write(&path, "two\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two\n");
        assert_eq!(std::fs::read_dir(dir.join("data")).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
