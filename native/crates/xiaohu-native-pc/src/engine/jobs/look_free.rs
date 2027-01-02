//! Above twelve processors the engine's workers look on for a job only while processors are free (`XIAOHU_NATIVE_PC_LOOK_FREE=1`; off until a run has shown
//! what it is worth).
//!
//! A worker that finds no job looks on for 30 us before it sleeps ([`super`]): a wake and a sleep spared for each job found so, and the job is begun sooner.
//! That is the processor's time: 14 to 18 ms of all threads together in a frame on sixteen and twenty processors. In a player's log of 31 Dec 2026 (twenty
//! processors, 28.9 ms a frame) it was 18.5 ms: 1,088 jobs a frame were found so, at 7.9 us of looking each, and 330 looks of 30 us found nothing, which is
//! more than half of it. What a find spares is a call of 2.7 us for who has the job, a sleep of the worker's, and 9.3 us until it is up.
//!
//! While processors are free that is time nobody else wants, and looking is right. While they are full it is taken from a thread that records, renders or is
//! the driver's, and a job begun sooner by one worker is begun later by nobody: all are at work. With twelve processors or fewer, where they are always full
//! when the processor is what the frames wait for, workers sleep at once since a run showed 3.5 % more frames for it (`cpu-look0`, 30 Dec 2026).
//!
//! So the same goes above twelve by what is measured, not by how many processors there are. How many processors stood idle is read once for all who ask
//! whether the PC is full (`render/meanwhile.rs`: with each frame that is shown, followed over some twenty of them; the part `full_pc` asks the same reading
//! with numbers of its own). Of those, what this program may use counts ([`frame`]). Under [`FULL_UNDER`] the workers sleep at once, as the engine has it;
//! from [`FREE_FROM`] on they look on again. Between the two it stays as it was: who looks on takes up to two processors of those that were idle, so the two
//! numbers lie further apart than that.
//!
//! Not where `XIAOHU_NATIVE_PC_JOB_LOOK` says how they look, nor where they sleep at once anyway.
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};

use super::super::parts::LOOK_FREE;

/// With fewer idle processors than this the workers sleep at once.
const FULL_UNDER: f64 = 1.5;
/// With so many or more they look on again. (Reckoned, as the one above: `XIAOHU_NATIVE_PC_PARTS=look_free,nothing` says what both are worth together.)
const FREE_FROM: f64 = 4.0;

/// Whether the processors are full just now.
static FULL: AtomicBool = AtomicBool::new(false);
/// Frames since the log's last line at which they were full, all frames since then, and tenths of a processor that were free at the last one.
static SAID: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];

/// Whether a worker that finds no job is to sleep at once just now. (Never where the part is not in place: nobody writes it then.)
#[inline]
pub(super) fn full() -> bool {
    FULL.load(Relaxed) && LOOK_FREE.works()
}

/// Whether the processors are full with so many of them free, where they were or were not before: the one question of `render/meanwhile.rs`, with the
/// workers' own numbers.
fn is_full(was: bool, free: f64) -> bool {
    crate::render::pc_full_with(free, was, FULL_UNDER, FREE_FROM)
}

/// How many processors this program may use. Asked again every [`ASKS_EVERY`] frames: a process may be held later, and it is several questions to Windows.
fn usable() -> usize {
    /// What was said last, and how many frames asked so far.
    static USABLE: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];
    if USABLE[1].fetch_add(1, Relaxed) % ASKS_EVERY == 0 {
        USABLE[0].store(xiaohu_native_core::processors::usable() as u32, Relaxed);
    }
    USABLE[0].load(Relaxed) as usize
}
const ASKS_EVERY: u32 = 64;

/// A frame was shown: whether the processors are full by the reading of the last frames. (Also while the part is held off for its turn: then it knows when
/// it is let go again. Nothing where it is not in place.)
pub(super) fn frame() {
    if !LOOK_FREE.is_in_place() {
        return;
    }
    // (None: Windows has not said yet how long its processors were idle. They look on as without the part until it does.)
    let Some(lately) = crate::render::pc_lately() else { return };
    let free = lately.free_of(usable());
    let full = is_full(FULL.load(Relaxed), free);
    FULL.store(full, Relaxed);
    SAID[0].fetch_add(u32::from(full), Relaxed);
    SAID[1].fetch_add(1, Relaxed);
    SAID[2].store((free * 10.0) as u32, Relaxed);
}

/// What it did since the last line, for the log.
pub(super) fn line() -> Option<String> {
    LOOK_FREE.is_in_place().then(|| {
        let [full, all] = [0, 1].map(|n| SAID[n].swap(0, Relaxed));
        format!(
            "look free: in {full} of the last {all} frames fewer than {FULL_UNDER} processors were free (or fewer than {FREE_FROM} since), and workers slept at once; \
             {:.1} were free at the last one",
            f64::from(SAID[2].load(Relaxed)) / 10.0
        )
    })
}

/// `said`: whether `XIAOHU_NATIVE_PC_JOB_LOOK` says how they look; `look_on`: whether they look on at all.
pub(super) fn install(said: bool, look_on: bool) {
    if !LOOK_FREE.wanted() {
        return;
    }
    if said {
        return LOOK_FREE.is_not("XIAOHU_NATIVE_PC_JOB_LOOK says how they look on");
    }
    if !look_on {
        return LOOK_FREE.is_not("its workers sleep at once as it is");
    }
    LOOK_FREE.is_there("its workers look on for a job only while processors are free");
}

/// Default-on guard that sleeps workers at once on hybrid slow cores (`=0`: off; inactive when `LOOK_FREE` or `JOB_LOOK` is set). Where the switch
/// says `1`, on every core too while the processor is truly full (>85% busy without D3D background shader compilation, for [`QUIET_HOLD`] frames):
/// not by itself, as it held in two frames of three on 16 processors and made the engine's tick 0.5 ms longer (2 January 2027).
const QUIET_SWITCH: &str = "XIAOHU_NATIVE_PC_LOOK_QUIET";
const QUIET_BUSY_FROM: f64 = 0.85;
const QUIET_BUSY_UNDER: f64 = 0.75;
const QUIET_HOLD: u32 = 30;

static QUIET_ON: AtomicBool = AtomicBool::new(false);
/// Whether a full processor counts too: only where somebody asked ([`QUIET_SWITCH`]`=1`).
static QUIET_WHEN_FULL: AtomicBool = AtomicBool::new(false);
static QUIET_FULL: AtomicBool = AtomicBool::new(false);
static QUIET_ABOVE: AtomicU32 = AtomicU32::new(0);
static QUIET_SLOW: AtomicU64 = AtomicU64::new(0);
/// Frames quiet, all frames seen, last busy share (tenths of a percent), and last driver compile cores (tenths).
static QUIET_SAID: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];

/// Non-compiler busy fraction of `usable` processors, excluding D3D background shader compilation (`driver_cores`).
fn busy_share_without_driver(free_of: f64, driver_cores: f64, usable: usize) -> f64 {
    let usable = usable.max(1) as f64;
    let effective_free = (free_of + driver_cores.max(0.0)).clamp(0.0, usable);
    (1.0 - effective_free / usable).clamp(0.0, 1.0)
}

/// Hysteresis step: enter after [`QUIET_HOLD`] consecutive frames above [`QUIET_BUSY_FROM`], exit once at or below [`QUIET_BUSY_UNDER`].
fn quiet_step(was: bool, above: u32, busy_share: f64) -> (bool, u32) {
    if was {
        if busy_share <= QUIET_BUSY_UNDER { (false, 0) } else { (true, QUIET_HOLD) }
    } else if busy_share > QUIET_BUSY_FROM {
        let next = above.saturating_add(1);
        (next >= QUIET_HOLD, next.min(QUIET_HOLD))
    } else {
        (false, 0)
    }
}

/// Whether a worker should skip the 30 us spin right now because the processor is truly full (>85% excl. driver compile)
/// or because this worker is currently executing on a hybrid slow core (no-op on homogeneous CPUs).
#[inline]
pub(super) fn quiet_now() -> bool {
    if !QUIET_ON.load(Relaxed) {
        return false;
    }
    if QUIET_FULL.load(Relaxed) {
        return true;
    }
    if crate::render::on_slow_core() == Some(true) {
        QUIET_SLOW.fetch_add(1, Relaxed);
        return true;
    }
    false
}

pub(super) fn quiet_frame() {
    if !QUIET_ON.load(Relaxed) || !QUIET_WHEN_FULL.load(Relaxed) {
        return;
    }
    let Some(lately) = crate::render::pc_lately() else { return };
    let usable = usable();
    let driver = crate::render::driver_compile_cores();
    let share = busy_share_without_driver(lately.free_of(usable), driver, usable);
    let (full, above) = quiet_step(QUIET_FULL.load(Relaxed), QUIET_ABOVE.load(Relaxed), share);
    QUIET_FULL.store(full, Relaxed);
    QUIET_ABOVE.store(above, Relaxed);
    QUIET_SAID[0].fetch_add(u32::from(full), Relaxed);
    QUIET_SAID[1].fetch_add(1, Relaxed);
    QUIET_SAID[2].store((share * 1000.0).round() as u32, Relaxed);
    QUIET_SAID[3].store((driver * 10.0).round() as u32, Relaxed);
}

pub(super) fn quiet_line() -> Option<String> {
    QUIET_ON.load(Relaxed).then(|| {
        let [full, all] = [0, 1].map(|n| QUIET_SAID[n].swap(0, Relaxed));
        let slow = QUIET_SLOW.swap(0, Relaxed);
        format!(
            "look quiet: in {full} of the last {all} frames CPU without driver compile exceeded {:.0}% (exit <= {:.0}%), last {:.1}% (driver {:.1} cores); \
             {slow} slow-core spins skipped ({QUIET_SWITCH}=0: not)",
            QUIET_BUSY_FROM * 100.0,
            QUIET_BUSY_UNDER * 100.0,
            f64::from(QUIET_SAID[2].load(Relaxed)) / 10.0,
            f64::from(QUIET_SAID[3].load(Relaxed)) / 10.0,
        )
    })
}

pub(super) fn quiet_install(said: bool, look_on: bool) {
    if said || !look_on || LOOK_FREE.is_in_place() {
        return;
    }
    if !xiaohu_native_core::switch::default_on(QUIET_SWITCH) {
        tracing::info!("the engine: workers keep looking on when CPU is full or on slow hybrid cores ({QUIET_SWITCH}=0)");
        return;
    }
    let when_full = xiaohu_native_core::switch::on(QUIET_SWITCH);
    QUIET_WHEN_FULL.store(when_full, Relaxed);
    QUIET_ON.store(true, Relaxed);
    if when_full {
        tracing::info!("the engine: workers sleep at once above {:.0}% non-compiler CPU load or on slow hybrid cores ({QUIET_SWITCH}=0: not)", QUIET_BUSY_FROM * 100.0);
    } else {
        tracing::info!("the engine: workers sleep at once on slow hybrid cores ({QUIET_SWITCH}=0: not; =1: on a full processor too)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_under_one_and_a_half_free_processors_and_free_again_from_four() {
        // They were free: full only when fewer than one and a half are.
        assert_eq!([8.0, 2.0, 1.5, 1.4, 0.0].map(|free| is_full(false, free)), [false, false, false, true, true]);
        // They were full: what looking would take again is not enough to look again.
        assert_eq!([0.0, 1.4, 3.9, 4.0, 8.0].map(|free| is_full(true, free)), [true, true, true, false, false]);
        // (Up to two processors are the lookers' own: without them it would go to and fro.)
        assert!(FREE_FROM - FULL_UNDER > 2.0);
    }

    #[test]
    fn nobody_sleeps_at_once_for_it_by_itself() {
        if std::env::var_os("XIAOHU_NATIVE_PC_LOOK_FREE").is_none() && std::env::var_os("XIAOHU_NATIVE_PC_PARTS").is_none() {
            // (Not in place: a frame asks nothing and writes nothing.)
            frame();
            assert!(!full() && line().is_none());
            assert_eq!(SAID[1].load(Relaxed), 0);
        }
    }

    #[test]
    fn quiet_excludes_driver_compile_and_holds_above_85_percent() {
        // 16T with 1.6 free + 2.5 driver compile = 4.1 effective free -> 74.4% busy (must NOT trigger on 9800X3D).
        let share_9800 = busy_share_without_driver(1.6, 2.5, 16);
        assert!((share_9800 - 0.74375).abs() < 1e-6 && share_9800 <= QUIET_BUSY_FROM);
        // 16T with 2.7 free + 0.0 driver compile = 83.1% busy (rk-def: must NOT trigger).
        assert!(busy_share_without_driver(2.7, 0.0, 16) <= QUIET_BUSY_FROM);
        // 12T affinity-masked with 1.2 free + 0.0 driver compile = 90.0% busy (must trigger after QUIET_HOLD frames).
        let share_full = busy_share_without_driver(1.2, 0.0, 12);
        assert!((share_full - 0.90).abs() < 1e-6);
        let (mut full, mut above) = (false, 0);
        for _ in 0..QUIET_HOLD - 1 {
            (full, above) = quiet_step(full, above, share_full);
            assert!(!full);
        }
        (full, above) = quiet_step(full, above, share_full);
        assert!(full && above == QUIET_HOLD);
        // Stays quiet in the 75-85% hysteresis band, exits immediately at or below 75%.
        assert_eq!(quiet_step(true, QUIET_HOLD, 0.80), (true, QUIET_HOLD));
        assert_eq!(quiet_step(true, QUIET_HOLD, 0.75), (false, 0));
        // A transient spike under QUIET_HOLD resets cleanly without latching.
        assert_eq!(quiet_step(false, 10, 0.80), (false, 0));
    }
}
