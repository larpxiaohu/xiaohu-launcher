//! `XIAOHU_WIND_HZ`: the title's two grids of wind step at a set rate
//! (`xiaohu_game::wind_grid` has how the title does it). Off, nothing is
//! placed.
//!
//! A frame is left out only where [`xiaohu_gpu::turns`] gives this block its
//! turn: at most one in three, never two in a row. With `XIAOHU_BRAIN` set at
//! the start the hooks are placed too and act while the brain lets blocks rest
//! (`xiaohu_gpu::rests::follow`).

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use xiaohu_game::face_net;
use xiaohu_game::hooks::Function;
use xiaohu_game::water_rest::Turn;
use xiaohu_game::wind_grid::{self, Owed, WindGrid};

/// The functions as they were.
static UPDATE: AtomicUsize = AtomicUsize::new(0);
static LARGE_STEPS: AtomicUsize = AtomicUsize::new(0);
static FINE_STEPS: AtomicUsize = AtomicUsize::new(0);
static KEEP_TIME: AtomicUsize = AtomicUsize::new(0);
/// The image's base, the table and the rate asked for (none: only the
/// brain's), set before a hook is placed.
static PLACED: OnceLock<(usize, WindGrid, Option<u32>, Instant)> = OnceLock::new();
/// Steps a second where only the brain asks: always due by the time its turn
/// comes round, so that the turns alone decide.
const BRAIN_HZ: u32 = 20;
/// Every hook of the rate is in place: only then a frame is left out.
static READY: AtomicBool = AtomicBool::new(false);
/// No grid steps in this frame.
static LEFT_OUT: AtomicBool = AtomicBool::new(false);
static TURN: Mutex<Turn> = Mutex::new(Turn::new());
/// What each grid is owed, by its address.
static OWED: Mutex<[(usize, Owed); 2]> = Mutex::new([(0, Owed::new()); 2]);
static FRAMES: AtomicU64 = AtomicU64::new(0);
static LEFT: AtomicU64 = AtomicU64::new(0);

/// Places the hooks if the switch asks for them and the build is one we have the
/// table for. Call before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    let raw = ["XIAOHU_WIND_HZ", "VICTORY_WIND_HZ"]
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .find(|value| !value.trim().is_empty());
    let hz = raw.as_deref().and_then(face_net::parse_hz);
    if let Some(raw) = raw.as_deref().filter(|_| hz.is_none()) {
        if !matches!(raw.trim(), "0" | "off") {
            tracing::info!(value = %raw, "wind: XIAOHU_WIND_HZ is not a rate from 10 to 120: the grids step as the title has them");
        }
        return;
    }
    if hz.is_none() && !xiaohu_gpu::rests::brain_at_start() {
        return;
    }
    let Some(table) = wind_grid::build(blake3_hex) else {
        tracing::warn!("hook: XIAOHU_WIND_HZ left out: no table for this build");
        return;
    };
    if hz.is_some() {
        // What tells a cutscene or a menu from play.
        xiaohu_gpu::moment::want();
    }
    let _ = PLACED.set((base, table, hz, Instant::now()));
    let all = place(base, &table.keep_time, keep_time as *const () as usize, &KEEP_TIME)
        && place(base, &table.large_steps, large_steps as *const () as usize, &LARGE_STEPS)
        && place(base, &table.fine_steps, fine_steps as *const () as usize, &FINE_STEPS)
        && place(base, &table.update, update as *const () as usize, &UPDATE);
    READY.store(all, Ordering::Release);
    if all {
        tracing::info!(
            ?hz,
            "hook: the grids of wind at title+{:#x}: a turn at most this often a second (None: as the brain says)",
            table.update.rva
        );
    }
}

fn place(base: usize, function: &Function, hook: usize, original: &AtomicUsize) -> bool {
    // SAFETY: the table is for this exact image (its hash), mapped at `base`,
    // and no title code runs yet; each hook has its function's signature.
    match unsafe { xiaohu_loader::detour(base + function.rva, function.entry, function.rip_relative, hook, original) } {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!("hook: the grids of wind: title+{:#x} not placed: {e}", function.rva);
            false
        }
    }
}

/// In place of `update()`: decides whether a grid steps in this frame. If none
/// does, the turn stays with the grid that has it.
extern "system" fn update() {
    // SAFETY: the function as it was; it takes nothing.
    let original: extern "system" fn() = unsafe { std::mem::transmute(UPDATE.load(Ordering::Acquire)) };
    let Some((base, table, asked, since)) = PLACED.get() else {
        original();
        return;
    };
    let hz = asked.or_else(|| xiaohu_gpu::rests::follows().then_some(BRAIN_HZ)).filter(|_| in_turns());
    let steps = match hz.filter(|_| READY.load(Ordering::Acquire)) {
        None => true,
        Some(hz) => match TURN.lock() {
            Ok(mut turn) => {
                let now_us = since.elapsed().as_micros() as u64;
                turn.runs_now_in_turn(false, now_us, 1_000_000 / u64::from(hz), || {
                    xiaohu_gpu::rests::open()
                        && !xiaohu_gpu::moment::now().is_some_and(|m| m.jumped)
                        && xiaohu_gpu::turns::may_rest(xiaohu_gpu::turns::Rest::Wind)
                })
            }
            Err(_) => true,
        },
    };
    // SAFETY: a byte of the title's image that only the function below writes.
    let turn = unsafe { &*((base + table.turn) as *const AtomicU8) };
    let had = turn.load(Ordering::Acquire);
    LEFT_OUT.store(!steps, Ordering::Release);
    original();
    let frames = FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
    if !steps {
        turn.store(had, Ordering::Release);
        let left = LEFT.fetch_add(1, Ordering::Relaxed) + 1;
        if left == 1 || left.is_multiple_of(1_000) {
            tracing::info!(frames, left, "wind: no grid steps in this frame (XIAOHU_WIND_HZ)");
        }
    }
}

/// Whether this frame is left out: only while the grids take turns.
fn left_out() -> bool {
    LEFT_OUT.load(Ordering::Acquire) && in_turns()
}

/// Whether the grids take turns now. While both step in every frame there is
/// nothing to leave out, and no turn is asked for that others could use.
fn in_turns() -> bool {
    let Some((base, table, _, _)) = PLACED.get() else { return false };
    // SAFETY: a byte of the title's image.
    let way = unsafe { &*((base + table.way) as *const AtomicU8) };
    wind_grid::takes_turns(way.load(Ordering::Acquire))
}

/// In place of the large grid's `steps() -> bool`.
extern "system" fn large_steps() -> u8 {
    // SAFETY: the function as it was; it takes nothing.
    let original: extern "system" fn() -> u8 = unsafe { std::mem::transmute(LARGE_STEPS.load(Ordering::Acquire)) };
    if left_out() { 0 } else { original() }
}

/// In place of the fine grid's `steps() -> bool`.
extern "system" fn fine_steps() -> u8 {
    // SAFETY: as above.
    let original: extern "system" fn() -> u8 = unsafe { std::mem::transmute(FINE_STEPS.load(Ordering::Acquire)) };
    if left_out() { 0 } else { original() }
}

/// In place of `keep_time(grid, steps, two_parts, async)`: the function, then
/// the time of the frames a grid waited beyond the title's own one.
extern "system" fn keep_time(grid: usize, steps: u32, two_parts: u32, by_async: u32) {
    // SAFETY: the function as it was, with its four arguments.
    let original: extern "system" fn(usize, u32, u32, u32) =
        unsafe { std::mem::transmute(KEEP_TIME.load(Ordering::Acquire)) };
    // SAFETY: two floats of the grid, which the function itself writes here.
    let (waited, stepped) = unsafe {
        (
            &*((grid + wind_grid::TIME_WAITED) as *const AtomicU32),
            &*((grid + wind_grid::TIME_STEPPED) as *const AtomicU32),
        )
    };
    let get = |time: &AtomicU32| f32::from_bits(time.load(Ordering::Acquire));
    let before = get(waited);
    original(grid, steps, two_parts, by_async);
    let Ok(mut owed) = OWED.lock() else { return };
    let known = owed.iter().position(|slot| slot.0 == grid);
    let Some(at) = known.or_else(|| owed.iter().position(|slot| slot.0 == 0)) else { return };
    owed[at].0 = grid;
    if let Some((w, s)) = owed[at].1.frame(steps & 0xFF != 0, before, get(waited), get(stepped)) {
        waited.store(w.to_bits(), Ordering::Release);
        stepped.store(s.to_bits(), Ordering::Release);
    }
}
