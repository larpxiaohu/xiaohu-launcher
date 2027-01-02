// SPDX-License-Identifier: GPL-3.0-or-later
//! Texture streaming grades at driving speed with smooth ramp and resident-level retention
//! (`XIAOHU_NATIVE_TEXTURES_AT_SPEED=soft|fine|game|off`, off by default).
//!
//! Streaming grades run from 0 (coarsest) to 3. Above 28 m/s (~100 km/h) in a car or on a
//! motorbike, the title's limiter at `+0x4FC_AB50` returns 0 even for a `2 -> 3` upgrade on
//! roadside objects (`+0xC8 < 7.0`), actively evicting already-resident mips. This replacement
//! spreads the onset over 28..33.6 m/s per object (`soft`), keeps roadside detail at grade 2
//! instead of 0, and even under VRAM/read pressure holds `game.max(now)` so an upgrade request
//! never evicts an already-resident level while real eviction requests (`wanted <= now`) pass
//! through unchanged.
//!
//! Licence: GPL-3.0-or-later. Authors and origin are listed in `native/NOTICE.md`.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

const SWITCH: &str = "XIAOHU_NATIVE_TEXTURES_AT_SPEED";
const ROAD_SHARP_SWITCH: &str = "XIAOHU_NATIVE_ROAD_SHARP_TIGHT";
/// Single F1 row ("Sharper while driving fast", off by default): enables `soft` speed grades,
/// tight-VRAM road protection, near building/prop fade-in, and +5 m tree fade unless overridden.
pub(super) const BUNDLE: &str = "XIAOHU_NATIVE_SHARP_AT_SPEED";

pub(super) fn bundled() -> bool {
    xiaohu_native_core::switch::on(BUNDLE)
}
// cmp cl, dl; ja +3; mov eax, ecx; ret; cmp byte ptr [driving], 1
const MAY: usize = 0x4FC_AB50;
const ENTRY: [u8; 14] = [0x38, 0xD1, 0x77, 0x03, 0x89, 0xC8, 0xC3, 0x80, 0x3D, 0xBF, 0xCC, 0x90, 0x04, 0x01];
// Title frame snapshot for streaming workers.
const SPEED: usize = 0x98D_7810;
const DRIVING: usize = 0x98D_781D;
const MARK: usize = 0x98D_7820;
const LIMIT: usize = 0x98D_7830;
// Object importance score (0..8; >= 7.0 in the centre of view).
const IMPORTANCE: usize = 0xC8;
const HIGH_IMPORTANCE: f32 = 7.0;

const GAME: u8 = 0;
const SOFT: u8 = 1;
const FINE: u8 = 2;

const TIGHT_CARD_LEFT: i64 = 384 << 20;
const TIGHT_DEDICATED: u64 = 7 << 30;
const TIGHT_READ_WAIT: Duration = Duration::from_millis(400);
const POOL_LID_ON: u64 = 300 << 20;
const POOL_LID_OFF: u64 = 400 << 20;
const SAMPLE_EVERY: Duration = Duration::from_millis(250);

static HOOK: OnceLock<(usize, u8)> = OnceLock::new();

/// For the bench, which moves its player along the road without a car (`XIAOHU_NATIVE_BENCH_DRIVING=<m/s>`, only beside `XIAOHU_TEST_SCENE`): the rule sees a
/// car of that speed, at the title's own limit. What `state` points to otherwise.
#[repr(C, align(16))]
struct Snapshot([u8; LIMIT - SPEED + 4]);
const TITLES_LIMIT: f32 = 28.0;

fn bench_snapshot(speed: Option<&str>, scene: Option<&str>) -> Option<Snapshot> {
    let speed = speed?.trim().parse::<f32>().ok().filter(|v| (1.0..=80.0).contains(v))?;
    scene.filter(|s| !s.trim().is_empty())?;
    let mut to = Snapshot([0; LIMIT - SPEED + 4]);
    to.0[..4].copy_from_slice(&speed.to_le_bytes());
    to.0[DRIVING - SPEED] = 1;
    to.0[LIMIT - SPEED..].copy_from_slice(&TITLES_LIMIT.to_le_bytes());
    Some(to)
}
static VRAM_TIGHT: AtomicBool = AtomicBool::new(false);
static READ_TIGHT: AtomicBool = AtomicBool::new(false);
static POOL_LID: AtomicBool = AtomicBool::new(false);
static POOL_LID_HELD: AtomicU64 = AtomicU64::new(0);
static POOL_LID_HELD_TOTAL: AtomicU64 = AtomicU64::new(0);
static POOL_LID_ENGAGED: AtomicU64 = AtomicU64::new(0);

/// `XIAOHU_NATIVE_ROAD_SHARP_TIGHT=1` (off by default): on a full 8 GB card, keep centre-of-view
/// road textures (`+0xC8 >= 7.0`) upgrading at driving speed while reads keep up, and pay for them
/// by thinning distant distance bands (`0..=1`) first while protecting nearest camera band `3`.
fn road_sharp_for(said: Option<&str>) -> bool {
    said.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

fn road_sharp_with(said: Option<&str>, bundled: bool) -> bool {
    match said.filter(|v| !v.trim().is_empty()) {
        Some(v) => road_sharp_for(Some(v)),
        None => bundled,
    }
}

pub(super) fn road_sharp() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = road_sharp_with(std::env::var(ROAD_SHARP_SWITCH).ok().as_deref(), bundled());
        if on {
            tracing::info!("the engine: keeping near centre-of-view roads sharp under tight VRAM by thinning far bands first ({ROAD_SHARP_SWITCH}=1)");
        }
        on
    })
}

/// The road's textures are kept: the part is in place, the card has the size it is for, and Windows has moved nothing in use out of it. (Where it has, finer
/// textures would only push more out, the pictures made in between among them.)
static KEEPS_ROAD: AtomicBool = AtomicBool::new(false);
/// What is far away is a level coarser to pay for that ([`Thins`]).
static THINS_FAR: AtomicBool = AtomicBool::new(false);

pub(super) fn keeps_road() -> bool {
    KEEPS_ROAD.load(Relaxed)
}

pub(super) fn thins_far() -> bool {
    THINS_FAR.load(Relaxed)
}

/// When what is far away gets coarser, and when finer again. What it gives back makes room at once: by the same line for both it would go to and fro, finer,
/// coarser, finer. So it ends only with much more room than it began with, and after a while of that.
#[derive(Default)]
struct Thins {
    on: bool,
    since: Option<Instant>,
}

impl Thins {
    const BEGINS: Duration = Duration::from_secs(2);
    const ENDS: Duration = Duration::from_secs(30);
    const ENDS_WITH: i64 = 1024 << 20;

    /// `left`: what is free of the card's memory, if that is known.
    fn look(&mut self, tight: bool, left: Option<i64>, now: Instant) -> bool {
        let (turns, after) = if self.on { (!tight && left.is_some_and(|left| left >= Self::ENDS_WITH), Self::ENDS) } else { (tight, Self::BEGINS) };
        if !turns {
            self.since = None;
        } else if now.saturating_duration_since(*self.since.get_or_insert(now)) >= after {
            (self.on, self.since) = (!self.on, None);
        }
        self.on
    }
}

/// Off by default when unset. Accepts `soft`/`1`/`on`, `fine`/`2`, `game`, or `off`/`0`.
fn configured(value: Option<&str>) -> Option<u8> {
    let word = value?.trim().to_ascii_lowercase();
    match word.as_str() {
        "" | "0" | "off" | "false" | "no" => None,
        "game" => Some(GAME),
        "soft" | "1" | "on" => Some(SOFT),
        "fine" | "2" => Some(FINE),
        _ => {
            tracing::warn!("{SWITCH}={word:?} ignored; use soft, fine, game, or off");
            None
        }
    }
}

fn configured_for(value: Option<&str>, bundled: bool) -> Option<u8> {
    match value.filter(|v| !v.trim().is_empty()) {
        Some(v) => configured(Some(v)),
        None if bundled => Some(SOFT),
        None => None,
    }
}

/// Start at the title's speed limit so nothing loses detail earlier, and spread the transition
/// over the next 20% (`1.0x..1.2x`) with a stable per-object threshold.
fn on_ramp(thing: usize, speed: f32, limit: f32) -> bool {
    let place = if thing == 0 {
        0.5
    } else {
        ((thing as u64 >> 4).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40) as f32 / (1u64 << 24) as f32
    };
    speed >= limit * (1.0 + 0.2 * place)
}

fn upgrade(mode: u8, wanted: u8, now: u8, important: bool, marked: bool, tight: bool) -> u8 {
    let game = if !important {
        0
    } else if marked {
        1
    } else {
        wanted.min(2)
    };
    match mode {
        GAME => game,
        _ if tight => game.max(now),
        SOFT if !important => wanted.min(2),
        _ => wanted,
    }
}

/// Driving-speed upgrade choice with optional centre-of-view road protection under tight VRAM
/// (`XIAOHU_NATIVE_ROAD_SHARP_TIGHT=1`). Slow disk/decode reads (`read_tight`) still throttle
/// everything to `game.max(now)` to avoid streaming stutters.
#[allow(clippy::too_many_arguments)]
fn upgrade_for(mode: u8, wanted: u8, now: u8, important: bool, marked: bool, vram_tight: bool, read_tight: bool, road_sharp: bool) -> u8 {
    if !road_sharp || read_tight || !vram_tight || mode == GAME {
        return upgrade(mode, wanted, now, important, marked, vram_tight || read_tight);
    }
    if important {
        return if marked { wanted.min(2).max(now) } else { wanted };
    }
    now
}

/// The same with the lid on what streamed textures may take (`lid`, [`pool_lid_next`]): while it holds, what stands beside the road stays as it is in `soft`.
/// The road ahead goes by the rules above, on a full card too: the lid never gives anybody more than he has without it. Whether it held this one.
#[allow(clippy::too_many_arguments)]
fn upgrade_with_lid(mode: u8, wanted: u8, now: u8, important: bool, marked: bool, vram_tight: bool, read_tight: bool, lid: bool, road_sharp: bool) -> (u8, bool) {
    let without = upgrade_for(mode, wanted, now, important, marked, vram_tight, read_tight, road_sharp);
    if mode == SOFT && lid && !important { (without.min(now), without > now) } else { (without, false) }
}

/// Pure hysteresis for `soft`'s streamed-texture pool lid: engages below [`POOL_LID_ON`] (300 MiB)
/// and releases above [`POOL_LID_OFF`] (400 MiB). Unknown pool (`None`) keeps the previous state.
fn pool_lid_next(was: bool, textures_left: Option<u64>) -> bool {
    match textures_left {
        Some(left) if left < POOL_LID_ON => true,
        Some(left) if left > POOL_LID_OFF => false,
        _ => was,
    }
}

/// Pure VRAM pressure predicate used by [`frame`].
fn is_vram_tight(dedicated: u64, card_left: Option<i64>, demoted: u64) -> bool {
    (dedicated != 0 && dedicated < TIGHT_DEDICATED)
        || demoted > 0
        || card_left.is_some_and(|left| left < TIGHT_CARD_LEFT)
}

/// Pure read-queue pressure predicate used by [`frame`].
fn is_read_tight(read_wait: Duration) -> bool {
    read_wait > TIGHT_READ_WAIT
}

/// Both of them.
#[cfg(test)]
fn is_tight(dedicated: u64, card_left: Option<i64>, demoted: u64, read_wait: Duration) -> bool {
    is_vram_tight(dedicated, card_left, demoted) || is_read_tight(read_wait)
}

/// Samples VRAM headroom and read wait on the settings thread so streaming workers only read an atomic.
pub(crate) fn frame() {
    if HOOK.get().is_none() {
        return;
    }
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let now = Instant::now();
    {
        let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
        if last.is_some_and(|t| now.saturating_duration_since(t) < SAMPLE_EVERY) {
            return;
        }
        *last = Some(now);
    }
    let dedicated = crate::render::card_memory_capped();
    let left = crate::render::card_memory_left().map(|(bytes, _)| bytes);
    let demoted = crate::render::strayed::demoted_active();
    let wait = crate::system::reads_wait();
    let tex_left = crate::system::textures_left();
    let was_lid = POOL_LID.load(Relaxed);
    let lid = pool_lid_next(was_lid, tex_left);
    let vram = is_vram_tight(dedicated, left, demoted);
    VRAM_TIGHT.store(vram, Relaxed);
    READ_TIGHT.store(is_read_tight(wait), Relaxed);
    POOL_LID.store(lid, Relaxed);
    if lid && !was_lid {
        POOL_LID_ENGAGED.fetch_add(1, Relaxed);
    }
    // (A card under 7 GiB counts as tight all the time: it has no room to give the road.)
    if road_sharp() && (dedicated == 0 || dedicated >= TIGHT_DEDICATED) {
        static THINS: Mutex<Thins> = Mutex::new(Thins { on: false, since: None });
        KEEPS_ROAD.store(demoted == 0, Relaxed);
        THINS_FAR.store(THINS.lock().unwrap_or_else(PoisonError::into_inner).look(vram, left, now), Relaxed);
    }
}

/// For the log: how often `soft`'s streamed-texture pool lid held roadside upgrades back.
pub(crate) fn line() -> Option<String> {
    if !HOOK.get().is_some_and(|&(_, mode)| mode == SOFT) {
        return None;
    }
    let held = POOL_LID_HELD.swap(0, Relaxed);
    let total = POOL_LID_HELD_TOTAL.fetch_add(held, Relaxed) + held;
    let engaged = POOL_LID_ENGAGED.load(Relaxed);
    let state = if POOL_LID.load(Relaxed) { "holding" } else { "open" };
    Some(format!(
        "the engine: textures at speed: pool lid {state} (<300 / >400 MiB); held {held} roadside upgrades since last line ({total} in all, {engaged} engagements)"
    ))
}

/// # Safety
/// `state` points to the title's driving snapshot at `SPEED`. A non-null `thing` has a readable
/// `f32` at `IMPORTANCE` throughout this call.
#[cfg(test)]
unsafe fn grade(state: usize, mode: u8, wanted: u8, now: u8, thing: usize, tight: impl FnOnce() -> bool) -> u8 {
    // SAFETY: by contract.
    unsafe { grade_for(state, mode, wanted, now, thing, tight, || false, || false, false) }
}

/// # Safety
/// `state` points to the title's driving snapshot at `SPEED`. A non-null `thing` has a readable
/// `f32` at `IMPORTANCE` throughout this call.
#[allow(clippy::too_many_arguments)]
unsafe fn grade_for(
    state: usize,
    mode: u8,
    wanted: u8,
    now: u8,
    thing: usize,
    vram_tight: impl FnOnce() -> bool,
    read_tight: impl FnOnce() -> bool,
    pool_lid: impl FnOnce() -> bool,
    road_sharp: bool,
) -> u8 {
    if wanted <= now {
        return wanted;
    }
    // SAFETY: title frame snapshot and optional live object.
    unsafe {
        if ((state + (DRIVING - SPEED)) as *const u8).read_volatile() != 1 {
            return wanted;
        }
        let speed = (state as *const f32).read_volatile();
        let limit = ((state + (LIMIT - SPEED)) as *const f32).read_volatile();
        if speed < limit || speed.is_nan() || limit.is_nan() {
            return wanted;
        }
        let vram = mode != GAME && vram_tight();
        let read = mode != GAME && read_tight();
        let lid = mode == SOFT && pool_lid();
        if !vram && !read && !lid && (mode == FINE || (mode == SOFT && !on_ramp(thing, speed, limit))) {
            return wanted;
        }
        let score = if thing == 0 { 0.0 } else { ((thing + IMPORTANCE) as *const f32).read_unaligned() };
        let marked = ((state + (MARK - SPEED)) as *const u8).read_volatile() != 0;
        let (next, held) = upgrade_with_lid(mode, wanted, now, score >= HIGH_IMPORTANCE || score.is_nan(), marked, vram, read, lid, road_sharp);
        if held {
            POOL_LID_HELD.fetch_add(1, Relaxed);
        }
        next
    }
}

extern "system" fn becomes(wanted: u8, now: u8, thing: usize) -> u32 {
    let Some(&(state, mode)) = HOOK.get() else { return wanted.into() };
    // (Who has "Sharper textures" on is not held back at any speed: that stays so.)
    if super::finer::lifts() {
        return wanted.into();
    }
    // SAFETY: title calls this with its own object and the verified snapshot address.
    unsafe {
        grade_for(
            state,
            mode,
            wanted,
            now,
            thing,
            || VRAM_TIGHT.load(Relaxed),
            || READ_TIGHT.load(Relaxed),
            || POOL_LID.load(Relaxed),
            keeps_road(),
        )
    }
    .into()
}

/// Installs the driving-speed texture upgrade replacement when `XIAOHU_NATIVE_TEXTURES_AT_SPEED`
/// is configured.
///
/// # Safety
/// The verified retail title is idle at `base`, before its streaming workers start.
pub(super) unsafe fn install(base: usize) {
    let own = std::env::var(SWITCH).ok();
    let from_bundle = own.as_deref().is_none_or(|v| v.trim().is_empty()) && bundled();
    let Some(mode) = configured_for(own.as_deref(), bundled()) else {
        return;
    };
    let var = |name: &str| std::env::var(name).ok();
    let state = match bench_snapshot(var("XIAOHU_NATIVE_BENCH_DRIVING").as_deref(), var("XIAOHU_TEST_SCENE").as_deref()) {
        Some(own) => {
            tracing::info!("the engine: textures at speed: the bench says how fast a car is driven (XIAOHU_NATIVE_BENCH_DRIVING)");
            Box::leak(Box::new(own)).0.as_ptr().addr()
        }
        None => base + SPEED,
    };
    let _ = HOOK.set((state, mode));
    // SAFETY: whole function replacement; `+0x4FC_AB50..+0x4FC_AB5E` is disjoint from
    // `engine::finer`'s comparison patch at `+0x4FC_AB68`.
    if let Err(why) = unsafe { xiaohu_native_loader::replace(base + MAY, &ENTRY, becomes as *const () as usize) } {
        tracing::warn!("the engine: textures at speed ({SWITCH}): {why}, keeping default path");
        return;
    }
    let name = match mode {
        GAME => "game",
        SOFT => "soft",
        _ => "fine",
    };
    if from_bundle {
        tracing::info!("the engine: textures at speed active ({SWITCH}={name}, via {BUNDLE}=1)");
    } else {
        tracing::info!("the engine: textures at speed active ({SWITCH}={name})");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_and_off_stay_disabled_and_modes_parse() {
        assert_eq!(configured(None), None);
        for off in ["", " OFF ", "0", "false", "no", "unknown"] {
            assert_eq!(configured(Some(off)), None);
        }
        for (text, mode) in [("game", GAME), ("soft", SOFT), ("1", SOFT), ("on", SOFT), ("2", FINE), (" FINE ", FINE)] {
            assert_eq!(configured(Some(text)), Some(mode));
        }
    }

    #[test]
    fn the_bench_drives_only_beside_a_scene() {
        for (speed, scene) in [(None, Some("city-day")), (Some("32"), None), (Some("32"), Some(" ")), (Some("fast"), Some("city-day")), (Some("0"), Some("city-day")), (Some("NaN"), Some("city-day"))] {
            assert!(bench_snapshot(speed, scene).is_none(), "{speed:?} {scene:?}");
        }
        let grades = |speed: &str| {
            let own = bench_snapshot(Some(speed), Some("city-day,seat=foot")).unwrap();
            // SAFETY: the snapshot is as long as what is read of it, and there is no object.
            [GAME, SOFT, FINE].map(|mode| unsafe { grade(own.0.as_ptr().addr(), mode, 3, 1, 0, || false) })
        };
        assert_eq!((grades("20"), grades("34")), ([3, 3, 3], [0, 2, 3]));
    }

    #[test]
    fn under_pressure_an_upgrade_never_discards_a_resident_level() {
        for (important, mark, original, soft) in [(false, false, 0, 2), (false, true, 0, 2), (true, false, 2, 3), (true, true, 1, 3)] {
            assert_eq!(upgrade(GAME, 3, 2, important, mark, false), original);
            assert_eq!(upgrade(SOFT, 3, 0, important, mark, false), soft);
            assert_eq!(upgrade(FINE, 3, 0, important, mark, false), 3);
            for mode in [SOFT, FINE] {
                for wanted in 1..=3 {
                    for now in 0..wanted {
                        let held = upgrade(mode, wanted, now, important, mark, true);
                        assert_eq!(held, original.min(wanted).max(now));
                        assert!((now..=wanted).contains(&upgrade(mode, wanted, now, important, mark, false)));
                    }
                }
            }
        }
    }

    #[test]
    fn driving_snapshot_respects_speed_importance_and_real_downgrades() {
        #[repr(align(4))]
        struct State([u8; LIMIT - SPEED + 4]);
        let check = |driving, speed: f32, limit: f32, score: Option<f32>, mode, wanted, now, tight| {
            let mut state = State([0; LIMIT - SPEED + 4]);
            state.0[..4].copy_from_slice(&speed.to_le_bytes());
            state.0[DRIVING - SPEED] = driving;
            state.0[LIMIT - SPEED..].copy_from_slice(&limit.to_le_bytes());
            let mut thing = [0u8; IMPORTANCE + 4];
            let at = score.map_or(0, |s| {
                thing[IMPORTANCE..].copy_from_slice(&s.to_le_bytes());
                thing.as_ptr().addr()
            });
            // SAFETY: local aligned snapshot and optional object.
            unsafe { grade(state.0.as_ptr().addr(), mode, wanted, now, at, || tight) }
        };
        for (driving, speed, limit) in [(0, 40.0, 28.0), (2, 40.0, 28.0), (1, 27.9, 28.0), (1, f32::NAN, 28.0), (1, 30.0, f32::NAN)] {
            assert_eq!(check(driving, speed, limit, None, SOFT, 3, 1, true), 3);
            assert_eq!(check(driving, speed, limit, None, SOFT, 3, 1, false), 3);
        }
        for (score, important) in [(None, false), (Some(6.999), false), (Some(7.0), true), (Some(f32::NAN), true)] {
            assert_eq!(check(1, 28.0, 28.0, score, GAME, 3, 2, false), if important { 2 } else { 0 });
            assert_eq!(check(1, 40.0, 28.0, score, SOFT, 3, 1, false), if important { 3 } else { 2 });
            assert_eq!(check(1, 40.0, 28.0, score, FINE, 3, 2, false), 3);
            assert_eq!(check(1, 28.0, 28.0, score, SOFT, 3, 2, true), 2);
            assert_eq!(check(1, 40.0, 28.0, score, FINE, 1, 3, true), 1);
            assert_eq!(check(1, 40.0, 28.0, score, SOFT, 3, 3, false), 3);
        }
    }

    #[test]
    fn ramp_is_stable_per_object_and_tracks_engine_limit() {
        let things = (0..4096).map(|n| 0x2_4000_0000 + n * 0x1a0);
        for (speed, expected) in [(27.9, 0.0), (29.4, 0.25), (30.8, 0.5), (32.2, 0.75), (34.0, 1.0)] {
            let n = things.clone().filter(|&t| on_ramp(t, speed, 28.0)).count();
            assert!((n as f32 / 4096.0 - expected).abs() < 0.02);
            assert!(things.clone().all(|t| on_ramp(t, speed, 28.0) == on_ramp(t, speed * 2.0, 56.0)));
        }
    }

    #[test]
    fn tight_predicate_detects_small_card_demotion_low_headroom_and_slow_reads() {
        let ok_wait = Duration::from_millis(50);
        assert!(!is_tight(8 << 30, Some(512 << 20), 0, ok_wait));
        assert!(is_tight(6 << 30, Some(512 << 20), 0, ok_wait));
        assert!(is_tight(12 << 30, Some(256 << 20), 0, ok_wait));
        assert!(is_tight(12 << 30, Some(1024 << 20), 1, ok_wait));
        assert!(is_tight(12 << 30, Some(1024 << 20), 0, Duration::from_millis(500)));
    }

    #[test]
    fn what_is_far_does_not_go_to_and_fro() {
        let began = Instant::now();
        let at = |seconds: u64| began + Duration::from_secs(seconds);
        let mib = |n: i64| Some(n << 20);
        let mut far = Thins::default();
        assert!(!far.look(true, mib(300), at(0)) && !far.look(false, mib(500), at(1)) && !far.look(true, mib(300), at(2)), "a moment is not enough");
        assert!(far.look(true, mib(300), at(4)));
        // The room it makes itself does not end it, however long that lasts, nor does much room for a moment.
        assert!(far.look(false, mib(600), at(5)) && far.look(false, mib(900), at(500)));
        assert!(far.look(false, mib(1500), at(501)) && far.look(false, mib(1500), at(530)) && far.look(true, mib(200), at(531)) && far.look(false, mib(1500), at(532)));
        assert!(!far.look(false, mib(1500), at(562)));
        // Nobody knows how much is left: as it is.
        assert!(!far.look(false, None, at(600)));
    }

    #[test]
    fn road_sharp_switch_defaults_off_and_keeps_centre_road_sharp_under_vram_pressure() {
        assert!(!road_sharp_for(None) && !road_sharp_for(Some("0")) && road_sharp_for(Some("1")));
        // Off: identical to existing tight behaviour (centre road caps at 2, marked at 1, roadside at 0).
        assert_eq!(upgrade_for(SOFT, 3, 0, true, false, true, false, false), 2);
        assert_eq!(upgrade_for(SOFT, 3, 0, true, true, true, false, false), 1);
        assert_eq!(upgrade_for(SOFT, 3, 0, false, false, true, false, false), 0);
        // On + tight VRAM + healthy reads: centre road upgrades to 3 (2 when looking aside), roadside stays at `now`.
        assert_eq!(upgrade_for(SOFT, 3, 0, true, false, true, false, true), 3);
        assert_eq!(upgrade_for(SOFT, 3, 0, true, true, true, false, true), 2);
        assert_eq!(upgrade_for(SOFT, 3, 1, false, false, true, false, true), 1);
        assert_eq!(upgrade_for(SOFT, 3, 0, false, false, true, false, true), 0);
        // Slow reads still throttle everything to avoid streaming stutters.
        assert_eq!(upgrade_for(SOFT, 3, 0, true, false, true, true, true), 2);
        assert_eq!(upgrade_for(SOFT, 3, 0, true, true, false, true, true), 1);
        // GAME mode always matches the title's own limiter.
        assert_eq!(upgrade_for(GAME, 3, 2, true, false, true, false, true), 2);
    }

    #[test]
    fn sharp_at_speed_bundle_defaults_off_and_yields_to_individual_switches() {
        assert_eq!(configured_for(None, false), None);
        assert_eq!(configured_for(None, true), Some(SOFT));
        assert_eq!(configured_for(Some(" "), true), Some(SOFT));
        assert_eq!(configured_for(Some("0"), true), None);
        assert_eq!(configured_for(Some("off"), true), None);
        assert_eq!(configured_for(Some("fine"), true), Some(FINE));
        assert_eq!(configured_for(Some("game"), true), Some(GAME));
        assert!(!road_sharp_with(None, false) && road_sharp_with(None, true) && road_sharp_with(Some(" "), true));
        assert!(!road_sharp_with(Some("0"), true) && road_sharp_with(Some("1"), false));
    }

    #[test]
    fn pool_lid_hysteresis_holds_below_300_and_releases_above_400() {
        const MIB: u64 = 1 << 20;
        // Lower edge (300 MiB): under 300 engages, at 300 stays open.
        assert!(!pool_lid_next(false, Some(300 * MIB)));
        assert!(pool_lid_next(false, Some(300 * MIB - 1)));
        assert!(pool_lid_next(false, Some(0)));
        // Deadband [300, 400] MiB keeps previous state.
        for mid in [300 * MIB, 350 * MIB, 400 * MIB] {
            assert!(!pool_lid_next(false, Some(mid)), "{mid}");
            assert!(pool_lid_next(true, Some(mid)), "{mid}");
        }
        // Upper edge (400 MiB): over 400 releases, at 400 stays held.
        assert!(pool_lid_next(true, Some(400 * MIB)));
        assert!(!pool_lid_next(true, Some(400 * MIB + 1)));
        assert!(!pool_lid_next(true, Some(512 * MIB)));
        // Unknown pool keeps previous state.
        assert!(!pool_lid_next(false, None));
        assert!(pool_lid_next(true, None));
    }

    #[test]
    fn the_lid_holds_what_stands_beside_the_road_and_gives_nobody_more() {
        let with = |mode, wanted, now, important, vram, read, lid| upgrade_with_lid(mode, wanted, now, important, false, vram, read, lid, false);
        // Beside the road: as it is now, and told of only where it would have got more. The road ahead goes on.
        assert_eq!([0, 1, 2].map(|now| with(SOFT, 3, now, false, false, false, true)), [(0, true), (1, true), (2, false)]);
        assert_eq!((with(SOFT, 3, 0, true, false, false, true), with(SOFT, 3, 0, false, false, false, false)), ((3, false), (2, false)));
        // The title's own rule and `fine` know no lid.
        assert!([GAME, FINE].iter().all(|&mode| with(mode, 3, 0, false, false, false, true) == with(mode, 3, 0, false, false, false, false)));
        // Never more than without it, whatever else is short.
        for bits in 0..64u8 {
            let is = |n: u8| bits >> n & 1 == 1;
            for (wanted, now) in [(1, 0), (2, 0), (3, 0), (2, 1), (3, 1), (3, 2)] {
                for mode in [GAME, SOFT, FINE] {
                    let of = |lid| upgrade_with_lid(mode, wanted, now, is(0), is(1), is(2), is(3), lid, is(4)).0;
                    assert!(of(true) <= of(false) && (is(0) && of(true) == of(false) || !is(0)), "{mode} {wanted} {now} {bits:b}");
                }
            }
        }
    }
}
