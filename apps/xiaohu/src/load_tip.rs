//! The title's loading scene with the tip, not longer than it is of use (`XIAOHU_LOAD_TIP`,
//! default `short`; F1 row "Loading scene"; with `keep` nothing of this runs).
//!
//! On the way from the menu into the world the title shows a live scene with a tip for 8 s, at
//! every start seen, mostly with nothing left to load. A trace of all native calls of the title's
//! scripts (23 Dec 2026) shows how: the script [`SCRIPT`] reads the game's clock once at the
//! start of the scene ([`START`]) and then twice a frame ([`CHECKS`]) until the scene is over; no
//! other native it asks changes its answer in that time. About 7,000 ms after the start it lets
//! the picture fade out for a second, about 8,000 ms after it the scene ends ([`OVER`]).
//!
//! `short` changes the answer at those two places and nowhere else: once the scene has shown for
//! [`SHOWN_MS`] and the world is ready ([`Ready`]), they are told a clock that stands at the
//! start of the script's own fade. The script then takes its usual last steps, the fade among
//! them, so the scene takes 3 s instead of 8. Every other caller of the clock, and this script
//! anywhere else and at any other time, is told the true time.
//!
//! **The script's time never runs backwards in the scene**: the lead is given once and stays the
//! same to the end of the scene. After it the two places are not asked again, and in the trace
//! (two minutes) no other place of the script asks this clock again either, so there is nothing
//! it could compare. Should one ask within the lead, the log says so ([`Told`]).
//!
//! `watch` changes no answer and only says in the log what `short` would have done, and `quick`
//! before the scene.
//!
//! **`quick`** (never the default yet) does what `short` does and cuts two more waits of a fixed
//! length. Right before the scene the same script stands still for 2,000 ms on a dark screen: it
//! reads the clock ([`SETTLE_START`]) and asks nothing but the clock, once a frame, until they are
//! over ([`SETTLE_CHECK`]). With a ready world it is told a clock past them ([`SETTLE_TOLD_MS`]).
//! And the scene itself may end after [`QUICK_SHOWN_MS`], when its fade-in is over, not after
//! [`SHOWN_MS`]. A drive that still reads keeps both at their full length.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use xiaohu_gpu::LoadState;

use crate::script_natives::Place;

/// The script whose code holds the scene.
const SCRIPT: u32 = 0x17CA_1D94;
/// The native that tells the game's clock in ms, and the one that sets the picture's fade.
const CLOCK: u32 = 0x3E8_57D0;
const FADE: u32 = 0x3CD_6350;
/// Offsets of its calls: the start is noted, the time is checked (first in the loop's head, then
/// in its body), the scene is over.
const START: u32 = 0x1A_6530;
const CHECKS: [u32; 2] = [0x1A_6542, 0x1A_65DF];
const OVER: u32 = 0x1A_6170;
/// The wait before the scene: the time is noted, then checked once a frame. The next time the
/// script asks the clock is at [`START`], which is always told the true one.
const SETTLE_START: u32 = 0x1A_6373;
const SETTLE_CHECK: u32 = 0x1A_638D;

/// The scene shows for at least this long, its fade-in of a second counted in.
const SHOWN_MS: i32 = 2_000;
/// The same with `quick`: the fade-in alone.
const QUICK_SHOWN_MS: i32 = 1_000;
/// The wait before the scene is over 2,000 ms after its start (traced: not at 1,991, at 2,001); told
/// a little more, so that it does not matter whether the script asks for "more than" or "as much".
const SETTLE_MS: i32 = 2_000;
const SETTLE_TOLD_MS: i32 = SETTLE_MS + 50;
/// So long after the start the script begins its fade-out (traced: between 6,995 and 7,015).
const FADE_OUT_MS: i32 = 7_000;
/// The signs of [`Ready`] have to hold for this long.
const QUIET_US: u64 = 500_000;
/// The storage readers count as idle when at least one was at work for at most this part of that
/// time. Not zero: the living scene itself reads about 200 small pieces a second, 0.16 ms each on
/// an SSD (3 %). A drive that still has a load to do is at work all the time.
const READING_PERCENT: u64 = 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
enum Mode {
    Keep = 0,
    Watch = 1,
    Short = 2,
    Quick = 3,
}

impl Mode {
    fn now() -> Mode {
        match MODE.load(Relaxed) {
            1 => Mode::Watch,
            2 => Mode::Short,
            3 => Mode::Quick,
            _ => Mode::Keep,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Mode::Keep => "keep",
            Mode::Watch => "watch",
            Mode::Short => "short",
            Mode::Quick => "quick",
        }
    }

    /// Whether the scene's checks are told another time.
    fn tells(self) -> bool {
        matches!(self, Mode::Short | Mode::Quick)
    }

    /// The scene shows for at least this long.
    fn shown_ms(self) -> i32 {
        if self == Mode::Quick { QUICK_SHOWN_MS } else { SHOWN_MS }
    }
}

fn parse(raw: &str) -> Option<Mode> {
    match raw.trim().trim_matches('"').trim().to_ascii_lowercase().as_str() {
        "keep" => Some(Mode::Keep),
        "watch" => Some(Mode::Watch),
        "" | "short" => Some(Mode::Short),
        "quick" => Some(Mode::Quick),
        _ => None,
    }
}

/// Why the world is not ready.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(usize)]
enum Wait {
    Reading = 0,
    Held = 1,
    Pipelines = 2,
    Unknown = 3,
    Early = 4,
}

const WAITS: [&str; 5] = [
    "storage readers at work",
    "the title's streaming pause",
    "pipelines being made",
    "readers or pause not known",
    "not yet quiet for half a second",
];

/// Whether what the title asked for is there. All of this for [`QUIET_US`]: the storage readers
/// have (nearly) nothing to do and nothing waits for them, the title does not hold the game for
/// its streaming, and no pipeline waits to be made. What is not known counts as not ready.
#[derive(Default)]
struct Ready {
    /// When, and the readers' time at work until then.
    looks: VecDeque<(u64, u64)>,
}

impl Ready {
    /// One look, at `now_us`. `Ok`: ready, with the part of the time a reader was at work.
    fn look(&mut self, now_us: u64, s: LoadState) -> Result<u64, Wait> {
        let wait = match s {
            LoadState { readers: 0, .. } | LoadState { held: None, .. } => Some(Wait::Unknown),
            LoadState { held: Some(true), .. } => Some(Wait::Held),
            LoadState { pipelines: 1.., .. } => Some(Wait::Pipelines),
            _ => None,
        };
        if let Some(wait) = wait {
            self.looks.clear();
            return Err(wait);
        }
        self.looks.push_back((now_us, s.reading_us));
        while self.looks.get(1).is_some_and(|l| l.0 + QUIET_US <= now_us) {
            self.looks.pop_front();
        }
        let (since, then) = self.looks[0];
        let took = now_us.saturating_sub(since);
        if took < QUIET_US {
            return Err(Wait::Early);
        }
        let percent = s.reading_us.saturating_sub(then) * 100 / took;
        if s.reading || percent > READING_PERCENT { Err(Wait::Reading) } else { Ok(percent) }
    }
}

/// The world was found ready.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Found {
    /// The scene had shown for so long.
    after_us: u64,
    /// What the checks are told beyond the true time (with `watch`: would have been).
    lead_ms: i32,
    reading_percent: u64,
}

/// The wait of a fixed length before the scene.
struct Settle {
    /// The script thread that waits.
    thread: usize,
    start_ms: i32,
    ready: Ready,
    /// The world was found ready after so long; what the check is told beyond the true time.
    found: Option<(i32, i32)>,
    /// The latest time the check was told, if it was not the true one.
    told: Told,
}

impl Settle {
    fn new(thread: usize, start_ms: i32) -> Settle {
        Settle { thread, start_ms, ready: Ready::default(), found: None, told: Told(None) }
    }

    /// The check asks the time, once a frame. What it is told in place of `clock_ms`, if the world
    /// is ready; the lead is given once and stays the same.
    fn look(&mut self, clock_ms: i32, now_us: u64, state: LoadState) -> Option<i32> {
        let waited_ms = clock_ms.wrapping_sub(self.start_ms);
        if self.found.is_none()
            && (0..SETTLE_MS).contains(&waited_ms)
            && self.ready.look(now_us, state).is_ok()
        {
            self.found = Some((waited_ms, SETTLE_TOLD_MS - waited_ms));
        }
        self.found.map(|(_, lead_ms)| clock_ms.wrapping_add(lead_ms))
    }

    fn text(&self, mode: Mode) -> String {
        let Some((after_ms, _)) = self.found else {
            return format!(
                "wait before the loading scene: its full 2 s (XIAOHU_LOAD_TIP={}): the world was not ready",
                mode.word()
            );
        };
        let (after, early) = (f64::from(after_ms) / 1000.0, f64::from(SETTLE_MS - after_ms) / 1000.0);
        if mode == Mode::Quick {
            format!("wait before the loading scene: over after {after:.1} s, {early:.1} s early (XIAOHU_LOAD_TIP=quick): the world was ready")
        } else {
            format!(
                "wait before the loading scene: its full 2 s (XIAOHU_LOAD_TIP={}): `quick` would have ended it {early:.1} s earlier",
                mode.word()
            )
        }
    }
}

/// A scene being shown.
struct Scene {
    mode: Mode,
    /// The script thread that shows it.
    thread: usize,
    start_ms: i32,
    start_us: u64,
    ready: Ready,
    found: Option<Found>,
    /// Frames from [`Mode::shown_ms`] on in which the world was not ready, by [`Wait`].
    waits: [u32; WAITS.len()],
    /// The latest time the checks were told, if it was not the true one.
    told_ms: Option<i32>,
}

impl Scene {
    fn new(mode: Mode, thread: usize, start_ms: i32, start_us: u64) -> Scene {
        Scene {
            mode,
            thread,
            start_ms,
            start_us,
            ready: Ready::default(),
            found: None,
            waits: [0; WAITS.len()],
            told_ms: None,
        }
    }

    /// The loop's head asks the time, once a frame: is this the frame the scene may end from?
    fn look(&mut self, clock_ms: i32, now_us: u64, state: LoadState) {
        let shown_ms = clock_ms.wrapping_sub(self.start_ms);
        if self.found.is_some() || !(0..FADE_OUT_MS).contains(&shown_ms) {
            return;
        }
        let ready = self.ready.look(now_us, state);
        let after_us = now_us.saturating_sub(self.start_us);
        let least_ms = self.mode.shown_ms();
        if shown_ms < least_ms || after_us < least_ms as u64 * 1000 {
            return;
        }
        match ready {
            Ok(reading_percent) => {
                self.found = Some(Found { after_us, lead_ms: FADE_OUT_MS - shown_ms, reading_percent });
            }
            Err(wait) => self.waits[wait as usize] += 1,
        }
    }

    /// What a check is told in place of `clock_ms`; `None`: the true time.
    fn tell(&mut self, clock_ms: i32) -> Option<i32> {
        let found = self.found.filter(|_| self.mode.tells())?;
        self.told_ms = Some(clock_ms.wrapping_add(found.lead_ms));
        self.told_ms
    }

    fn text(&self, now_us: u64) -> String {
        let shown = now_us.saturating_sub(self.start_us) as f64 / 1e6;
        let mode = self.mode.word();
        match self.found {
            Some(f) => {
                let ready = format!(
                    "ready after {:.1} s (storage readers at work {}% of the last half second, no streaming pause, no \
                     pipeline to be made)",
                    f.after_us as f64 / 1e6,
                    f.reading_percent
                );
                let lead = f64::from(f.lead_ms) / 1000.0;
                if self.mode.tells() {
                    format!(
                        "loading scene: shown for {shown:.1} s, ended {lead:.1} s early (XIAOHU_LOAD_TIP={mode}): the \
                         world was {ready}"
                    )
                } else {
                    format!(
                        "loading scene: shown for {shown:.1} s, its full length (XIAOHU_LOAD_TIP={mode}): `short` would \
                         have ended it {lead:.1} s earlier, the world was {ready}"
                    )
                }
            }
            None => {
                let mut waits: Vec<_> = self.waits.iter().zip(WAITS).filter(|(n, _)| **n > 0).collect();
                waits.sort_by_key(|(n, _)| std::cmp::Reverse(**n));
                let why: Vec<_> = waits.iter().map(|(n, what)| format!("{what} in {n} frames")).collect();
                format!(
                    "loading scene: shown for {shown:.1} s, its full length (XIAOHU_LOAD_TIP={mode}): the world was not \
                     ready from {} s on: {}",
                    self.mode.shown_ms() / 1000,
                    if why.is_empty() { "no frame to look at".to_owned() } else { why.join(", ") }
                )
            }
        }
    }
}

/// The latest time a scene was told ahead of the true clock, until the clock has passed it.
#[derive(Default)]
struct Told(Option<i32>);

impl Told {
    /// The script asked the true clock at a place of its own: by how much it lies before what the
    /// scene was told last. Once for each scene.
    fn behind(&mut self, clock_ms: i32) -> Option<i32> {
        let behind = self.0.take()?.wrapping_sub(clock_ms);
        (behind > 0).then_some(behind)
    }
}

#[derive(Default)]
struct Watch {
    settle: Option<Settle>,
    scene: Option<Scene>,
    told: Told,
}

static MODE: AtomicU8 = AtomicU8::new(Mode::Keep as u8);
static WATCH: Mutex<Watch> = Mutex::new(Watch { settle: None, scene: None, told: Told(None) });

fn now_us() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64
}

/// Whether calls of the native at title+`native` are to come to [`answered`].
pub(crate) fn wants(native: usize) -> bool {
    MODE.load(Relaxed) != Mode::Keep as u8 && (native == CLOCK as usize || native == FADE as usize)
}

/// A script called one of [`wants`]' natives and it answered `answer`. Returns what the script is
/// told instead, if anything.
pub(crate) fn answered(place: Place, thread: usize, answer: Option<u64>) -> Option<u64> {
    if place.script != SCRIPT {
        return None;
    }
    let mut watch = WATCH.lock().unwrap_or_else(|e| e.into_inner());
    step(&mut watch, Mode::now(), place, thread, answer, now_us(), xiaohu_gpu::load_state)
}

fn step(
    watch: &mut Watch,
    mode: Mode,
    place: Place,
    thread: usize,
    answer: Option<u64>,
    now_us: u64,
    state: impl FnOnce() -> LoadState,
) -> Option<u64> {
    if place.native == FADE {
        if place.at == OVER
            && let Some(scene) = watch.scene.take_if(|s| s.thread == thread)
        {
            tracing::info!("{}", scene.text(now_us));
            watch.told = Told(scene.told_ms);
        }
        return None;
    }
    // (The native gives a 32-bit number, widened with its sign.)
    let clock_ms = answer? as i32;
    if place.at == SETTLE_START && mode != Mode::Short {
        watch.settle = Some(Settle::new(thread, clock_ms));
    } else if place.at == SETTLE_CHECK
        && let Some(settle) = watch.settle.as_mut().filter(|s| s.thread == thread)
    {
        let told = settle.look(clock_ms, now_us, state()).filter(|_| mode == Mode::Quick);
        settle.told = Told(told);
        return told.map(|told| i64::from(told) as u64);
    } else if place.at == START {
        if let Some(settle) = watch.settle.take_if(|s| s.thread == thread) {
            tracing::info!("{}", settle.text(mode));
        }
        watch.scene = Some(Scene::new(mode, thread, clock_ms, now_us));
    } else if CHECKS.contains(&place.at)
        && let Some(scene) = watch.scene.as_mut().filter(|s| s.thread == thread)
    {
        if place.at == CHECKS[0] {
            scene.look(clock_ms, now_us, state());
        }
        return scene.tell(clock_ms).map(|told| i64::from(told) as u64);
    }
    // (At START the wait before the scene is gone: that one is told the true time on purpose.)
    let settle = watch.settle.as_mut().filter(|s| s.thread == thread);
    if let Some(behind) = settle.and_then(|s| s.told.behind(clock_ms)) {
        tracing::warn!(
            at = format_args!("{:#x}", place.at),
            behind_ms = behind,
            "loading scene: its script asked the clock again before it had caught up with the shortened wait before it"
        );
    }
    if let Some(behind) = watch.told.behind(clock_ms) {
        tracing::warn!(
            at = format_args!("{:#x}", place.at),
            behind_ms = behind,
            "loading scene: its script asked the clock again before it had caught up with the shortened scene"
        );
    }
    None
}

/// Whether the switch wants the hook; `ini` is `load_tip` of `settings.ini`. Call before the
/// title runs.
pub(crate) fn asked(ini: Option<&str>, known_build: bool) -> bool {
    let set = |name| std::env::var(name).ok().filter(|v: &String| !v.trim().is_empty());
    let raw = set("XIAOHU_LOAD_TIP").or_else(|| set("VICTORY_LOAD_TIP")).or_else(|| ini.map(str::to_owned));
    let raw = raw.unwrap_or_default();
    let mode = parse(&raw).unwrap_or_else(|| {
        tracing::warn!("settings: load_tip={raw:?} is not keep, short or quick, using short");
        Mode::Short
    });
    if mode == Mode::Keep {
        return false;
    }
    if !known_build {
        tracing::info!("loading scene (XIAOHU_LOAD_TIP): not known for this build, it keeps its length");
        return false;
    }
    xiaohu_gpu::want_load_state();
    MODE.store(mode as u8, Relaxed);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDLE: LoadState = LoadState { readers: 12, reading: false, reading_us: 0, held: Some(false), pipelines: 0 };
    const FRAME_MS: i32 = 16;
    const BEGAN: i32 = 27_003;

    fn place(native: u32, at: u32) -> Place {
        Place { script: SCRIPT, at, native }
    }

    /// Plays the script's loop as traced: fade-out from 7,000 ms, over from 7,967 ms on. Returns
    /// how long the scene truly took, what the head was told, and the watch.
    fn play(short: bool, state: impl Fn(i32) -> LoadState) -> (i32, Vec<i32>, Watch, String) {
        play_as(if short { Mode::Short } else { Mode::Watch }, state)
    }

    fn play_as(short: Mode, state: impl Fn(i32) -> LoadState) -> (i32, Vec<i32>, Watch, String) {
        let mut watch = Watch::default();
        let at = |ms: i32| ms as u64 * 1000;
        let clock = |ms: i32| Some((BEGAN + ms) as u64);
        assert_eq!(step(&mut watch, short, place(CLOCK, START), 7, clock(0), at(0), || IDLE), None);
        let (mut told, mut ms, mut fades) = (Vec::new(), 0, false);
        loop {
            ms += FRAME_MS;
            let head = step(&mut watch, short, place(CLOCK, CHECKS[0]), 7, clock(ms), at(ms), || state(ms));
            let head = head.map_or(BEGAN + ms, |t| t as i32);
            told.push(head);
            if head - BEGAN >= 7_967 {
                break;
            }
            let body = step(&mut watch, short, place(CLOCK, CHECKS[1]), 7, clock(ms), at(ms), || unreachable!());
            assert_eq!(body.map_or(BEGAN + ms, |t| t as i32), head, "both checks of a frame see one time");
            fades |= head - BEGAN >= FADE_OUT_MS;
        }
        assert!(fades, "the script's own fade is never jumped over");
        let text = watch.scene.as_ref().unwrap().text(at(ms));
        assert_eq!(step(&mut watch, short, place(FADE, OVER), 7, None, at(ms), || unreachable!()), None);
        assert!(watch.scene.is_none());
        (ms, told, watch, text)
    }

    #[test]
    fn a_ready_world_ends_the_scene_after_its_two_seconds_and_the_fade() {
        let (ms, told, ..) = play(true, |_| IDLE);
        assert!((2_960..3_020).contains(&ms), "{ms}");
        assert!(told.windows(2).all(|t| t[0] < t[1]), "the scene's time only runs forwards");
        // Until the two seconds are over it is the true time.
        assert_eq!(told[..(1_999 / FRAME_MS) as usize].last(), Some(&(BEGAN + 1_984)));
    }

    #[test]
    fn a_drive_that_still_reads_keeps_the_scene_its_full_length() {
        let busy = |ms: i32| LoadState { reading: true, reading_us: ms as u64 * 1000, ..IDLE };
        let (ms, told, watch, text) = play(true, busy);
        assert!((7_967..8_000).contains(&ms), "{ms}");
        assert_eq!(*told.last().unwrap(), BEGAN + ms, "never anything but the true time");
        assert_eq!(watch.told.0, None);
        assert!(text.contains("its full length") && text.contains("storage readers at work in"), "{text}");
        // The same with short gaps between the reads that a look may fall into.
        let gaps = |ms: i32| LoadState { reading: false, reading_us: ms as u64 * 700, ..IDLE };
        assert!(play(true, gaps).0 >= 7_967);
    }

    #[test]
    fn a_load_that_ends_in_the_scene_ends_it_half_a_second_later() {
        let until = |ms: i32| LoadState { reading: ms < 4_000, reading_us: ms.min(4_000) as u64 * 1000, ..IDLE };
        let (ms, _, _, text) = play(true, until);
        assert!((5_300..5_500).contains(&ms), "{ms}");
        assert!(text.contains("early (XIAOHU_LOAD_TIP=short): the world was ready after 4.4 s"), "{text}");
    }

    #[test]
    fn the_streaming_pause_pipelines_and_what_is_not_known_all_keep_it() {
        for s in [
            LoadState { held: Some(true), ..IDLE },
            LoadState { held: None, ..IDLE },
            LoadState { pipelines: 1, ..IDLE },
            LoadState { readers: 0, ..IDLE },
        ] {
            assert!(play(true, |_| s).0 >= 7_967, "{s:?}");
        }
        // One short pause begins the half second anew.
        let once = |ms: i32| LoadState { held: Some((1_900..1_950).contains(&ms)), ..IDLE };
        let (ms, ..) = play(true, once);
        assert!((3_390..3_480).contains(&ms), "{ms}");
    }

    #[test]
    fn a_living_scenes_own_reads_do_not_count() {
        let few = |ms: i32| LoadState { reading_us: ms as u64 * 30, ..IDLE };
        assert!(play(true, few).0 < 3_020);
    }

    #[test]
    fn a_world_ready_only_in_the_last_second_changes_nothing() {
        let late = |ms: i32| LoadState { pipelines: u64::from(ms < 6_800), ..IDLE };
        let (ms, _, watch, _) = play(true, late);
        assert!(ms >= 7_967);
        assert_eq!(watch.told.0, None);
    }

    #[test]
    fn watch_changes_no_answer_and_says_what_short_would_do() {
        let (ms, _, watch, text) = play(false, |_| IDLE);
        assert!(ms >= 7_967);
        assert_eq!(watch.told.0, None);
        assert!(text.contains("its full length (XIAOHU_LOAD_TIP=watch): `short` would"), "{text}");
    }

    #[test]
    fn others_are_told_the_true_time() {
        let mut watch = Watch::default();
        let clock = |ms: i32| Some((BEGAN + ms) as u64);
        let mut ask = |p: Place, thread, ms: i32| {
            step(&mut watch, Mode::Short, p, thread, clock(ms), ms as u64 * 1000, || IDLE)
        };
        // A check with no start seen.
        assert_eq!(ask(place(CLOCK, CHECKS[0]), 7, 0), None);
        ask(place(CLOCK, START), 7, 0);
        for ms in (0..3_000).step_by(16) {
            ask(place(CLOCK, CHECKS[0]), 7, ms);
        }
        assert!(ask(place(CLOCK, CHECKS[1]), 7, 3_000).is_some());
        // Another thread at the same place, and the same thread at another.
        assert_eq!(ask(place(CLOCK, CHECKS[1]), 8, 3_000), None);
        assert_eq!(ask(place(CLOCK, 0x1A_638D), 7, 3_000), None);
        // A new start is a new scene, with the true time.
        ask(place(CLOCK, START), 7, 3_100);
        assert_eq!(ask(place(CLOCK, CHECKS[0]), 7, 3_116), None);
    }

    #[test]
    fn a_clock_asked_again_too_early_is_noticed_once() {
        let (ms, .., mut watch, _) = play(true, |_| IDLE);
        let last = watch.told.0.unwrap();
        assert!(last > BEGAN + ms);
        assert_eq!(watch.told.behind(BEGAN + ms), Some(last - BEGAN - ms));
        assert_eq!(watch.told.behind(BEGAN + ms), None);
        assert_eq!(Told(Some(5)).behind(6), None);
    }

    /// Plays the script's wait before the scene as traced: over at the first answer 2,000 ms after
    /// the start, then the scene's start. Returns how long it truly took and the watch.
    fn wait(mode: Mode, state: impl Fn(i32) -> LoadState) -> (i32, Watch, Option<String>) {
        let mut watch = Watch::default();
        let clock = |ms: i32| Some((BEGAN + ms) as u64);
        let at = |ms: i32| ms as u64 * 1000;
        assert_eq!(step(&mut watch, mode, place(CLOCK, SETTLE_START), 7, clock(0), at(0), || IDLE), None);
        let mut ms = 0;
        loop {
            ms += FRAME_MS;
            let told = step(&mut watch, mode, place(CLOCK, SETTLE_CHECK), 7, clock(ms), at(ms), || state(ms));
            if told.map_or(ms, |t| t as i32 - BEGAN) >= 2_000 {
                break;
            }
        }
        let text = watch.settle.as_ref().map(|s| s.text(mode));
        // The scene begins with the true time, whatever the wait was told, and nothing of it is left.
        assert_eq!(step(&mut watch, mode, place(CLOCK, START), 7, clock(ms), at(ms), || unreachable!()), None);
        assert_eq!(watch.scene.as_ref().unwrap().start_ms, BEGAN + ms);
        assert!(watch.settle.is_none() && watch.told.0.is_none());
        (ms, watch, text)
    }

    #[test]
    fn quick_ends_the_wait_before_the_scene_once_the_world_is_ready() {
        let (ms, _, text) = wait(Mode::Quick, |_| IDLE);
        assert!((500..=540).contains(&ms), "{ms}");
        assert!(text.unwrap().contains("s early (XIAOHU_LOAD_TIP=quick)"));
        // Ready only after a second: half a quiet second later.
        let (ms, ..) = wait(Mode::Quick, |ms| LoadState { pipelines: u64::from(ms < 1_000), ..IDLE });
        assert!((1_490..=1_540).contains(&ms), "{ms}");
    }

    #[test]
    fn a_clock_asked_inside_the_shortened_wait_is_noticed() {
        let mut watch = Watch::default();
        let mut ask = |at: u32, ms: i32| {
            step(&mut watch, Mode::Quick, place(CLOCK, at), 7, Some((BEGAN + ms) as u64), ms as u64 * 1000, || IDLE)
        };
        ask(SETTLE_START, 0);
        for frame in 1..=40 {
            ask(SETTLE_CHECK, frame * FRAME_MS);
        }
        // Another place of the script (seen in a player's log): the true time, and the log says so once.
        let told = watch.settle.as_ref().unwrap().told.0.unwrap();
        assert!(told > BEGAN + 40 * FRAME_MS + 1_000, "{told}");
        let at = 41 * FRAME_MS;
        let other = step(&mut watch, Mode::Quick, place(CLOCK, 0x19_E193), 7, Some((BEGAN + at) as u64), at as u64 * 1000, || unreachable!());
        assert_eq!(other, None);
        assert_eq!(watch.settle.as_ref().unwrap().told.0, None);
    }

    #[test]
    fn the_wait_before_the_scene_keeps_its_length_otherwise() {
        let busy = |ms: i32| LoadState { reading: true, reading_us: ms as u64 * 1000, ..IDLE };
        let (ms, _, text) = wait(Mode::Quick, busy);
        assert_eq!(ms, 2_000);
        assert!(text.unwrap().contains("not ready"));
        assert_eq!(wait(Mode::Quick, |_| LoadState { held: None, ..IDLE }).0, 2_000);
        // `short` leaves it alone, `watch` says what `quick` would have done.
        let (ms, _, text) = wait(Mode::Short, |_| IDLE);
        assert_eq!((ms, text), (2_000, None));
        let (ms, _, text) = wait(Mode::Watch, |_| IDLE);
        assert_eq!(ms, 2_000);
        assert!(text.unwrap().contains("`quick` would have ended it 1.5 s earlier"));
    }

    #[test]
    fn quick_ends_the_scene_after_its_fade_in_and_fade_out() {
        let (ms, told, ..) = play_as(Mode::Quick, |_| IDLE);
        assert!((1_960..2_020).contains(&ms), "{ms}");
        assert!(told.windows(2).all(|t| t[0] < t[1]));
        assert!(told[..(999 / FRAME_MS) as usize].last().unwrap() - BEGAN < 1_000, "the fade-in is shown whole");
        let busy = |ms: i32| LoadState { reading: true, reading_us: ms as u64 * 1000, ..IDLE };
        assert!(play_as(Mode::Quick, busy).0 >= 7_967);
    }

    #[test]
    fn the_settings_words() {
        assert_eq!(parse(""), Some(Mode::Short), "the default");
        assert_eq!(parse(" Keep "), Some(Mode::Keep));
        assert_eq!(parse("\"short\""), Some(Mode::Short));
        assert_eq!(parse("watch"), Some(Mode::Watch));
        assert_eq!(parse("Quick"), Some(Mode::Quick));
        assert_eq!(parse("8"), None);
    }
}
