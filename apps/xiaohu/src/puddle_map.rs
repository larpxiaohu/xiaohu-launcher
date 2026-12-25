//! `XIAOHU_PUDDLE_MAP_HOLD`: the title's map of the puddles around the player
//! is left out while it would come out the same (`xiaohu_game::puddle_map`
//! has how the title makes it). Off, nothing is placed.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use xiaohu_game::puddle_map::{self, Hold};

/// The recording function as it was.
static RECORD: AtomicUsize = AtomicUsize::new(0);
/// Where the camera's place is in the phase, the clock's start, and whether
/// the switch is on (no: only while the load governor spares); set before the
/// hook is placed.
static PLACED: OnceLock<(usize, Instant, bool)> = OnceLock::new();
static HOLD: Mutex<Hold> = Mutex::new(Hold::new());
/// Frames the phase ran in and frames it was left out of.
static RAN: AtomicU64 = AtomicU64::new(0);
static LEFT_OUT: AtomicU64 = AtomicU64::new(0);

/// Places the hook if the switch asks for it and the build is one we have the
/// table for. Call before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    let said = xiaohu_core::console_pace::said(&["XIAOHU_PUDDLE_MAP_HOLD"], xiaohu_core::console_pace::HOLD);
    let on = said.as_deref().is_some_and(puddle_map::parse_on);
    let others = xiaohu_gpu::load_governor::on() || xiaohu_gpu::brain::asked_at_start();
    if !on && (said.is_some() || !others) {
        return;
    }
    let Some(table) = puddle_map::build(blake3_hex) else {
        tracing::warn!("hook: XIAOHU_PUDDLE_MAP_HOLD left out: no table for this build; the puddle map is drawn every frame");
        return;
    };
    let (at, expected) = table.view_copy;
    // SAFETY: the table is for this exact image (its hash), mapped at `base`;
    // the bytes lie in its code.
    let found = unsafe { std::slice::from_raw_parts((base + at) as *const u8, expected.len()) };
    if found != expected {
        tracing::warn!("hook: XIAOHU_PUDDLE_MAP_HOLD left out: title+{at:#x} is not the code expected; the puddle map is drawn every frame");
        return;
    }
    let _ = PLACED.set((table.camera_at, Instant::now(), on));
    // SAFETY: as above, and no title code runs yet; the hook has the
    // function's signature.
    match unsafe {
        xiaohu_loader::detour(base + table.record.rva, table.record.entry, table.record.rip_relative, record as *const () as usize, &RECORD)
    } {
        Ok(()) => tracing::info!("hook: the puddle map at title+{:#x}: left out while it would come out the same", table.record.rva),
        Err(e) => tracing::warn!("hook: XIAOHU_PUDDLE_MAP_HOLD left out: title+{:#x} not placed: {e}", table.record.rva),
    }
}

/// In place of `record(phase, number)`: the function, unless the last runs
/// drew the same.
extern "system" fn record(phase: usize, number: usize) -> u64 {
    // SAFETY: the function as it was, with its two arguments.
    let original: extern "system" fn(usize, usize) -> u64 = unsafe { std::mem::transmute(RECORD.load(Ordering::Acquire)) };
    let Some((camera_at, since, on)) = PLACED.get() else { return original(phase, number) };
    if !*on && !xiaohu_gpu::load_governor::spares() {
        return original(phase, number);
    }
    // SAFETY: the phase's object, whose render-side view the function is about
    // to read itself; the title copies it before it records the frame.
    let place = unsafe { ((phase + camera_at) as *const [f32; 3]).read_unaligned() };
    let now_us = since.elapsed().as_micros() as u64;
    let run = match HOLD.lock() {
        Ok(mut hold) => {
            // Behind a cut or a load it runs as it always did.
            let full = xiaohu_gpu::turns::full_rate();
            hold.runs_now_if_it_fits(place, now_us, xiaohu_gpu::turns::fits_in) || full
        }
        Err(_) => true,
    };
    if run {
        RAN.fetch_add(1, Ordering::Relaxed);
        return original(phase, number);
    }
    let left_out = LEFT_OUT.fetch_add(1, Ordering::Relaxed) + 1;
    if left_out == 1 || left_out.is_multiple_of(1_000) {
        tracing::info!(ran = RAN.load(Ordering::Relaxed), left_out, "puddles: the map around the player left out, nothing moved (XIAOHU_PUDDLE_MAP_HOLD)");
    }
    0
}
