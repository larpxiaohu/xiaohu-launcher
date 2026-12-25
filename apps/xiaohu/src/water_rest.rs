//! `XIAOHU_WATER_UNSEEN_HZ`: while no water is in the picture, the title
//! works out its water this often a second, not once a frame
//! (`xiaohu_game::water_rest` has how the title does it). Off, nothing is
//! placed. A run gets the time of the frames left out before it.

use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use xiaohu_game::water_rest::{self, Clocks, Owed, Turn, WaterRest};

/// The title's function as it was.
static SIMULATE: AtomicUsize = AtomicUsize::new(0);
/// The image's base, the table and the rate asked for (none: only the load
/// governor's), set before the hook is placed.
static PLACED: OnceLock<(usize, WaterRest, Option<u32>, Instant)> = OnceLock::new();
static TURN: Mutex<Turn> = Mutex::new(Turn::new());
/// The time of the frames left out since the last run.
static OWED: Mutex<Owed> = Mutex::new(Owed::new());
/// Frames with water in the picture, frames without that ran, frames left
/// out, and frames let through because the second queue has a part in it.
static SEEN: AtomicU64 = AtomicU64::new(0);
static UNSEEN: AtomicU64 = AtomicU64::new(0);
static LEFT_OUT: AtomicU64 = AtomicU64::new(0);
static SECOND_QUEUE: AtomicU64 = AtomicU64::new(0);

/// Places the hook if the switch asks for it and the build is one we have the
/// table for. Call before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    let raw = xiaohu_core::console_pace::said(&["XIAOHU_WATER_UNSEEN_HZ"], xiaohu_core::console_pace::HZ);
    if raw.is_none() && !xiaohu_gpu::load_governor::on() && !xiaohu_gpu::brain::asked_at_start() {
        return;
    }
    let hz = raw.as_deref().and_then(water_rest::parse_hz);
    if raw.is_some() && hz.is_none() {
        tracing::info!(value = ?raw, "water: XIAOHU_WATER_UNSEEN_HZ is not a rate from 10 to 120: it runs every frame");
        return;
    }
    let Some(table) = water_rest::build(blake3_hex) else {
        tracing::warn!(
            "hook: XIAOHU_WATER_UNSEEN_HZ left out: no table for this build; the water runs every frame"
        );
        return;
    };
    for (at, expected) in table.readers.into_iter().chain(table.clocks.code) {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`; the bytes lie in its code.
        let found = unsafe { std::slice::from_raw_parts((base + at) as *const u8, expected.len()) };
        if found != expected {
            tracing::warn!(
                "hook: XIAOHU_WATER_UNSEEN_HZ left out: title+{at:#x} is not the code expected; the water runs every frame"
            );
            return;
        }
    }
    let _ = PLACED.set((base, table, hz, Instant::now()));
    // SAFETY: as above, and no title code runs yet; the hook has the
    // function's signature.
    match unsafe {
        xiaohu_loader::detour(
            base + table.simulate.rva,
            table.simulate.entry,
            table.simulate.rip_relative,
            simulate as *const () as usize,
            &SIMULATE,
        )
    } {
        Ok(()) => {
            tracing::info!(
                ?hz,
                "hook: the water's simulation at title+{:#x}: this often a second while none is in the picture (None: as the load governor or the brain says)",
                table.simulate.rva
            );
        }
        Err(e) => {
            tracing::warn!(
                "hook: XIAOHU_WATER_UNSEEN_HZ left out: title+{:#x} not placed: {e}",
                table.simulate.rva
            );
        }
    }
}

/// Sees to the time of the title's water clocks: before a frame that `runs`
/// they get what they are owed, and of one left out they are owed the step.
fn see_to_clocks(base: usize, table: &WaterRest, runs: bool) {
    let Ok(mut owed) = OWED.lock() else { return };
    let clocks = &table.clocks;
    // SAFETY (both): bytes and aligned dwords of the title's image, whose code
    // reads and writes them on this thread in the function we stand in for.
    let byte = |at: usize| unsafe { (*((base + at) as *const AtomicU8)).load(Ordering::Acquire) };
    let dword = |at: usize| unsafe { &*((base + at) as *const AtomicU32) };
    if byte(table.nothing_to_do) != 0 {
        owed.clear();
        return;
    }
    let step = f32::from_bits(dword(clocks.step).load(Ordering::Acquire));
    let paused = clocks.paused.map(byte);
    let paused_if_one = byte(clocks.paused_if_one);
    for (m, manager) in clocks.managers.into_iter().enumerate() {
        let step = Clocks::step(step, paused, paused_if_one, byte(manager + clocks.stopped));
        for (s, sum) in clocks.sums.into_iter().enumerate() {
            let clock = m * clocks.sums.len() + s;
            if !runs {
                owed.left_out(clock, step);
                continue;
            }
            let sum = dword(manager + sum);
            let was = f32::from_bits(sum.load(Ordering::Acquire));
            if let Some(now) = owed.runs(clock, was, step) {
                sum.store(now.to_bits(), Ordering::Release);
            }
        }
    }
}

/// In place of `simulate(flag)`: the function, or nothing if no water is in
/// the picture and it is not due.
extern "system" fn simulate(flag: u32) {
    // SAFETY: the function as it was, with its one argument.
    let original: extern "system" fn(u32) =
        unsafe { std::mem::transmute(SIMULATE.load(Ordering::Acquire)) };
    let Some(&(base, table, asked, since)) = PLACED.get() else {
        original(flag);
        return;
    };
    let original = |flag: u32| {
        see_to_clocks(base, &table, true);
        original(flag);
    };
    let Some(hz) = xiaohu_gpu::load_governor::rate(xiaohu_gpu::load_governor::Work::Water, asked) else {
        original(flag);
        return;
    };
    let period_us = 1_000_000 / u64::from(hz);
    // SAFETY: bytes of the title's image; it sets them at the frame's start,
    // before this phase, and its own code reads them just like this.
    let mark = |at: usize| unsafe { (*((base + at) as *const AtomicU8)).load(Ordering::Acquire) };
    if mark(table.second_queue) != 0 {
        if SECOND_QUEUE.fetch_add(1, Ordering::Relaxed) == 0 {
            tracing::info!(
                "water: a part of it goes to the second queue, so it runs every frame (XIAOHU_WATER_UNSEEN_HZ)"
            );
        }
        original(flag);
        return;
    }
    let seen = mark(table.in_picture[0]) != 0 && mark(table.in_picture[1]) != 0;
    let now_us = since.elapsed().as_micros() as u64;
    let run = match TURN.lock() {
        Ok(mut turn) => turn.runs_now_in_turn(seen, now_us, period_us, || {
            xiaohu_gpu::turns::may_rest(xiaohu_gpu::turns::Rest::Water)
        }),
        Err(_) => true,
    };
    let count = if seen {
        &SEEN
    } else if run {
        &UNSEEN
    } else {
        &LEFT_OUT
    };
    count.fetch_add(1, Ordering::Relaxed);
    let (seen, unseen, left_out) = (
        SEEN.load(Ordering::Relaxed),
        UNSEEN.load(Ordering::Relaxed),
        LEFT_OUT.load(Ordering::Relaxed),
    );
    if (!run && left_out == 1) || (seen + unseen + left_out).is_multiple_of(1_000) {
        tracing::info!(
            seen,
            unseen,
            left_out,
            "water: frames that showed some, frames that showed none and ran, frames left out (XIAOHU_WATER_UNSEEN_HZ)"
        );
    }
    if run {
        original(flag);
    } else {
        see_to_clocks(base, &table, false);
    }
}
