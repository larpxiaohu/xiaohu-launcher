//! Hooks in the title's own code, placed before it runs: the table for
//! the build is `xiaohu_game::hooks`, the detours are the loader's, and
//! what a hook learns goes to the graphics side.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// Safety-net `WaitOnAddress` timeout in `fence_wait_detour` when
/// `XIAOHU_FENCE_WAIT_LONG` is enabled (the default). `fence::set()` wakes
/// waiters immediately via `WakeByAddressAll`, so this ceiling only bounds
/// recovery from an unexpected missed wake; 25 ms avoids 1 ms OS timer
/// wakeups on every 16-35 ms GPU-bound frame.
const FENCE_WAIT_TIMEOUT_LONG_MS: u32 = 25;
/// Legacy `WaitOnAddress` timeout in `fence_wait_detour` when
/// `XIAOHU_FENCE_WAIT_LONG=0` (or `VICTORY_FENCE_WAIT_LONG=0`).
const FENCE_WAIT_TIMEOUT_SHORT_MS: u32 = 1;
/// Watchdog timeout when `XIAOHU_FENCE_WAKE_DIRECT=1` and `WaitOnAddress` is
/// available: normal wakes arrive immediately via `WakeByAddressAll` from every
/// fence signal and bottom-of-pipe write without relying on the 25 ms timeout,
/// while a 1000 ms watchdog still prevents freezes and detects/counts any
/// unexpected missed wake.
const FENCE_WAIT_WATCHDOG_MS: u32 = 1_000;

static FENCE_WAIT_ORIG: AtomicUsize = AtomicUsize::new(0);
static DEFAULT_COMPARE: AtomicUsize = AtomicUsize::new(0);
static FENCE_WAIT_TIMEOUT_MS: AtomicU32 = AtomicU32::new(FENCE_WAIT_TIMEOUT_LONG_MS);
static FENCE_WAKE_DIRECT: AtomicBool = AtomicBool::new(false);
static FALLBACKS: AtomicU64 = AtomicU64::new(0);
static FAST_HITS: AtomicU64 = AtomicU64::new(0);
static SPIN_HITS: AtomicU64 = AtomicU64::new(0);
static WAKE_HITS: AtomicU64 = AtomicU64::new(0);
static TIMEOUT_HITS: AtomicU64 = AtomicU64::new(0);
static TIMEOUTS: AtomicU64 = AtomicU64::new(0);
static MISSED_WAKES: AtomicU64 = AtomicU64::new(0);

fn parse_fence_wait_long(xiaohu: Option<&str>, victory: Option<&str>) -> bool {
    let raw = xiaohu
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| victory.map(str::trim).filter(|v| !v.is_empty()));
    match raw {
        Some(v)
            if v == "0"
                || v.eq_ignore_ascii_case("off")
                || v.eq_ignore_ascii_case("false")
                || v.eq_ignore_ascii_case("no") =>
        {
            false
        }
        _ => true,
    }
}

fn fence_wait_timeout_ms_from_env() -> (bool, u32) {
    let xiaohu = std::env::var("XIAOHU_FENCE_WAIT_LONG").ok();
    let victory = std::env::var("VICTORY_FENCE_WAIT_LONG").ok();
    let long = parse_fence_wait_long(xiaohu.as_deref(), victory.as_deref());
    let timeout_ms = if long {
        FENCE_WAIT_TIMEOUT_LONG_MS
    } else {
        FENCE_WAIT_TIMEOUT_SHORT_MS
    };
    (long, timeout_ms)
}

/// Installs the native fence wait on the supported retail build unless disabled via XIAOHU_OPT_FENCE_WAIT=0.
pub fn fence_wait(blake3_hex: &str, base: usize) {
    if !xiaohu_hle::opt_fence_wait() {
        return;
    }
    let Some(hook) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.fence_wait) else {
        tracing::debug!("hook: fence wait is unavailable for this build");
        return;
    };
    let direct = xiaohu_hle::fence_wake_direct();
    FENCE_WAKE_DIRECT.store(direct, Ordering::Relaxed);
    let (long, timeout_ms) = if direct {
        let ms = if xiaohu_hle::has_wait_on_address() {
            FENCE_WAIT_WATCHDOG_MS
        } else {
            FENCE_WAIT_TIMEOUT_SHORT_MS
        };
        (true, ms)
    } else {
        fence_wait_timeout_ms_from_env()
    };
    FENCE_WAIT_TIMEOUT_MS.store(timeout_ms, Ordering::Relaxed);
    DEFAULT_COMPARE.store(base + hook.default_compare, Ordering::Relaxed);
    let f = hook.wait;
    // SAFETY: this build's entry and signature are known, and the title
    // has not started yet.
    match unsafe {
        xiaohu_loader::detour(
            base + f.rva, f.entry, f.rip_relative, fence_wait_detour as *const () as usize, &FENCE_WAIT_ORIG,
        )
    } {
        Ok(()) if direct => tracing::info!(
            timeout_ms,
            fence_wake_direct = true,
            "hook: installed title fence wait (XIAOHU_FENCE_WAKE_DIRECT=on, direct wakes, watchdog {} ms)",
            timeout_ms,
        ),
        Ok(()) => tracing::info!(
            timeout_ms,
            fence_wait_long = long,
            "hook: installed title fence wait (XIAOHU_FENCE_WAIT_LONG={}, WaitOnAddress timeout {} ms)",
            if long { "on" } else { "off" },
            timeout_ms,
        ),
        Err(error) => tracing::warn!(%error, "hook: could not install title fence wait"),
    }
}

#[repr(C)]
struct FenceDesc {
    context: usize,
    compare: usize,
}

fn fence_reached(observed: u64, expected: u64) -> bool {
    observed.wrapping_sub(expected) & 0x0080_0000_0000_0000 == 0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirectWaitOutcome {
    Reached { woken: bool },
    Fallback,
}

/// Pure blocking wait loop used under `XIAOHU_FENCE_WAKE_DIRECT=1`: distinguishes
/// genuine missed wakes (`!woken && observed != prev_observed`, where the value
/// changed while `WaitOnAddress` timed out) from unchanged-value timeouts.
/// Returns `(outcome, timeouts_before_reach, missed_wakes)`.
fn run_direct_wait_loop(
    mut observed: u64,
    expected: u64,
    mut wait_fn: impl FnMut(u64) -> Result<bool, u32>,
    mut load_fn: impl FnMut() -> u64,
    mut on_missed: impl FnMut(u64, u64),
) -> (DirectWaitOutcome, u64, u64) {
    let mut timeouts = 0u64;
    let mut missed_wakes = 0u64;
    loop {
        let prev = observed;
        let woken = match wait_fn(prev) {
            Ok(woken) => woken,
            Err(code) => {
                static WARN: std::sync::Once = std::sync::Once::new();
                WARN.call_once(|| tracing::warn!(
                    win32_error = code,
                    "hook: WaitOnAddress failed, using the original fence wait (said once)"
                ));
                return (DirectWaitOutcome::Fallback, timeouts, missed_wakes);
            }
        };
        observed = load_fn();
        if observed == u64::MAX {
            return (DirectWaitOutcome::Fallback, timeouts, missed_wakes);
        }
        if !woken && observed != prev {
            missed_wakes += 1;
            on_missed(prev, observed);
        }
        if fence_reached(observed, expected) {
            return (DirectWaitOutcome::Reached { woken }, timeouts, missed_wakes);
        }
        if !woken {
            timeouts += 1;
        }
    }
}

extern "system" fn fence_wait_detour(obj: *const c_void, expected: u64, desc: *const FenceDesc, mode: u8) {
    let fallback = || {
        FALLBACKS.fetch_add(1, Ordering::Relaxed);
        type Original = extern "system" fn(*const c_void, u64, *const FenceDesc, u8);
        // SAFETY: the installed detour saved the original with this ABI.
        let original: Original = unsafe { std::mem::transmute(FENCE_WAIT_ORIG.load(Ordering::Acquire)) };
        original(obj, expected, desc, mode);
    };
    if obj.is_null() || desc.is_null() {
        return fallback();
    }
    // SAFETY: the title passes a live descriptor for this call.
    let desc = unsafe { &*desc };
    if desc.context != 0 || desc.compare != DEFAULT_COMPARE.load(Ordering::Relaxed) {
        return fallback();
    }
    type Address = extern "system" fn(*const c_void) -> u64;
    // SAFETY: the title's live fence object has an address method at slot 12.
    let get_address: Address = unsafe {
        let vtable = *obj.cast::<*const usize>();
        std::mem::transmute(*vtable.add(0x60 / size_of::<usize>()))
    };
    let addr = get_address(obj);
    if addr == 0 || addr & 7 != 0 {
        return fallback();
    }
    // SAFETY: the fence owns this aligned qword throughout the call.
    let value = unsafe { &*(addr as *const AtomicU64) };
    let mut observed = value.load(Ordering::Acquire);
    if observed == u64::MAX {
        return fallback();
    }
    if fence_reached(observed, expected) {
        FAST_HITS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    for _ in 0..64 {
        std::hint::spin_loop();
        observed = value.load(Ordering::Acquire);
        if observed == u64::MAX {
            return fallback();
        }
        if fence_reached(observed, expected) {
            SPIN_HITS.fetch_add(1, Ordering::Relaxed);
            return;
        }
    }
    let _hitch = xiaohu_hle::hitch_fence_wait();
    let _wait_hitch = xiaohu_gpu::hitch_wait_scope(
        xiaohu_gpu::WaitKind::FenceEvent,
        xiaohu_gpu::WaitSignaller::Fence,
        addr as usize,
        0,
    );
    let timeout_ms = FENCE_WAIT_TIMEOUT_MS.load(Ordering::Relaxed);
    if FENCE_WAKE_DIRECT.load(Ordering::Relaxed) {
        let _waiter = xiaohu_hle::register_fence_address_waiter(addr as usize);
        observed = value.load(Ordering::SeqCst);
        if observed == u64::MAX {
            return fallback();
        }
        if fence_reached(observed, expected) {
            SPIN_HITS.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let (outcome, local_timeouts, _) = run_direct_wait_loop(
            observed,
            expected,
            |prev| unsafe {
                // SAFETY: `addr` is an aligned live fence qword and `prev` is a local u64.
                xiaohu_hle::wait_on_address(addr as *const c_void, (&raw const prev).cast(), 8, timeout_ms)
            },
            || value.load(Ordering::Acquire),
            |prev, cur| {
                let n = MISSED_WAKES.fetch_add(1, Ordering::Relaxed) + 1;
                if n <= 8 || n.is_power_of_two() {
                    tracing::warn!(
                        missed_wakes = n,
                        addr = format_args!("{addr:#x}"),
                        prev_observed = prev,
                        observed = cur,
                        expected,
                        timeout_ms,
                        "hook: title fence wait missed wake (value changed during WaitOnAddress timeout)"
                    );
                }
            },
        );
        if local_timeouts != 0 {
            TIMEOUTS.fetch_add(local_timeouts, Ordering::Relaxed);
        }
        match outcome {
            DirectWaitOutcome::Fallback => return fallback(),
            DirectWaitOutcome::Reached { woken } => {
                let hit = if woken { &WAKE_HITS } else { &TIMEOUT_HITS };
                let hits = hit.fetch_add(1, Ordering::Relaxed) + 1;
                if hits == 1 || (hits >= 64 && hits.is_power_of_two()) || hits.is_multiple_of(4096) {
                    tracing::info!(
                        fast_hits = FAST_HITS.load(Ordering::Relaxed),
                        spin_hits = SPIN_HITS.load(Ordering::Relaxed),
                        wake_hits = WAKE_HITS.load(Ordering::Relaxed),
                        timeout_hits = TIMEOUT_HITS.load(Ordering::Relaxed),
                        timeouts = TIMEOUTS.load(Ordering::Relaxed),
                        missed_wakes = MISSED_WAKES.load(Ordering::Relaxed),
                        write_wakes = xiaohu_hle::fence_write_wakes(),
                        fallbacks = FALLBACKS.load(Ordering::Relaxed),
                        "hook: title fence wait counters"
                    );
                }
                return;
            }
        }
    }
    loop {
        // SAFETY: `addr` is an aligned live fence qword and `observed` is a local u64.
        let wait = unsafe {
            xiaohu_hle::wait_on_address(addr as *const c_void, (&raw const observed).cast(), 8, timeout_ms)
        };
        let woken = match wait {
            Ok(woken) => woken,
            Err(code) => {
                static WARN: std::sync::Once = std::sync::Once::new();
                WARN.call_once(|| tracing::warn!(
                    win32_error = code,
                    "hook: WaitOnAddress failed, using the original fence wait (said once)"
                ));
                return fallback();
            }
        };
        observed = value.load(Ordering::Acquire);
        if observed == u64::MAX {
            return fallback();
        }
        if fence_reached(observed, expected) {
            let hit = if woken { &WAKE_HITS } else { &TIMEOUT_HITS };
            let hits = hit.fetch_add(1, Ordering::Relaxed) + 1;
            if hits == 1 || (hits >= 64 && hits.is_power_of_two()) || hits.is_multiple_of(4096) {
                tracing::info!(
                    fast_hits = FAST_HITS.load(Ordering::Relaxed),
                    spin_hits = SPIN_HITS.load(Ordering::Relaxed),
                    wake_hits = WAKE_HITS.load(Ordering::Relaxed),
                    timeout_hits = TIMEOUT_HITS.load(Ordering::Relaxed),
                    timeouts = TIMEOUTS.load(Ordering::Relaxed),
                    fallbacks = FALLBACKS.load(Ordering::Relaxed),
                    "hook: title fence wait counters"
                );
            }
            return;
        }
        if !woken {
            TIMEOUTS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Patches the title's constant buffer uploads in the image at `base` to
/// allocate on 256 bytes of the transient pool, if it is a build we have
/// them for (`xiaohu_game::hooks::Hooks::constant_alignments`): a table's
/// constant view in the fed graphics heap is then on 256 bytes of its card
/// buffer, and bound where it is with no copy where no heap view reads it
/// (`xiaohu_gpu`'s `draw::table_constants`). Without them such a view is
/// copied into the list's scratch memory there, as any view off 256 bytes
/// is. Call before the title runs.
pub fn constant_uploads(blake3_hex: &str, base: usize) {
    let Some(hooks) = xiaohu_game::hooks::hooks(blake3_hex).filter(|h| !h.constant_alignments.is_empty()) else {
        tracing::warn!("hook: none for this build (constant buffer uploads): tables' constant views are copied");
        return;
    };
    let placed = hooks
        .constant_alignments
        .iter()
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet; `mov r8d, 10h` becomes
        // `mov r8d, 100h`.
        .filter(|&&rva| match unsafe {
            xiaohu_loader::patch(base + rva, &[0x41, 0xB8, 0x10, 0, 0, 0], &[0x41, 0xB8, 0, 1, 0, 0])
        } {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("hook: constant alignment at title+{rva:#x} not patched: {e}");
                false
            }
        })
        .count();
    tracing::debug!(
        "hook: {placed} of {} constant buffer uploads allocate on 256 bytes of the transient pool (bound in place)",
        hooks.constant_alignments.len()
    );
}

/// Computes the 2 MiB-aligned UI memory pool size for two 3840x2160 legacy UI
/// surfaces plus two `w x h` RGBA8 64 KiB-tiled (`SW_64KB_D_X`, 128x128 px/tile)
/// UI targets. The title asserts at `+0x247AF2D` that at most `0x1FFFFF` bytes
/// remain unused in this pool (Issues #7 & #14).
pub fn ui_pool_bytes_for(w: u32, h: u32) -> u32 {
    let surface_64k = |sw: u32, sh: u32| -> u64 {
        u64::from(sw.div_ceil(128)) * u64::from(sh.div_ceil(128)) * 65_536
    };
    let total = surface_64k(3840, 2160) * 2 + surface_64k(w, h) * 2;
    total.next_multiple_of(2 << 20) as u32
}

pub(crate) const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// The settings collection's copy (`0x1D70750`), which every settings store
/// goes through (the init's apply, the runtime updates, the backups): its
/// last store of the video block and the `vzeroupper` after it (11 bytes).
/// The video settings start at collection `+0x450`, so the legacy UI flag is
/// at `+0x638` (settings `+0x1E8`, byte), the legacy UI size at
/// `+0x63C/+0x640` (`+0x1EC/+0x1F0`) and the output size at `+0x654/+0x658`
/// (`+0x204/+0x208`).
const SETTINGS_COPY: u32 = 0x01d7_0b98;
const STOCK_SETTINGS_COPY: &str = "9d8829e6720f7624fd7004b8905ccfd6e1d9c6610ec186100f8350e091344038";
const SETTINGS_COPY_LEN: usize = 11;
/// Padding (`int3`, 60 bytes from `0x55FF284`) between two functions, inside
/// the mapped code.
const SETTINGS_CAVE: u32 = 0x055f_f285;
const SETTINGS_CAVE_LEN: usize = 59;

/// Our code for the cave: the copy's store (as `vmovdqu`, the same store),
/// then the three settings as Series S has them, with `output` as the output,
/// and the jump back after the patched site.
fn settings_cave_bytes(output: (u32, u32)) -> anyhow::Result<Vec<u8>> {
    let pair = |w: u32, h: u32| (u64::from(h) << 32 | u64::from(w)).to_le_bytes();
    let mut cave = Vec::with_capacity(SETTINGS_CAVE_LEN);
    cave.extend_from_slice(&[0xc5, 0xfe, 0x7f, 0x86, 0x38, 0x06, 0, 0]); // vmovdqu [rsi+0x638], ymm0
    cave.extend_from_slice(&[0xc6, 0x86, 0x38, 0x06, 0, 0, 0x01]); // mov byte [rsi+0x638], 1
    cave.extend_from_slice(&[0x48, 0xb8]); // mov rax, legacy size
    cave.extend_from_slice(&pair(3840, 2160));
    cave.extend_from_slice(&[0x48, 0x89, 0x86, 0x3c, 0x06, 0, 0]); // mov [rsi+0x63c], rax
    cave.extend_from_slice(&[0x48, 0xb8]); // mov rax, output size
    cave.extend_from_slice(&pair(output.0, output.1));
    cave.extend_from_slice(&[0x48, 0x89, 0x86, 0x54, 0x06, 0, 0]); // mov [rsi+0x654], rax
    cave.extend_from_slice(&[0xc5, 0xf8, 0x77]); // vzeroupper
    let back = i64::from(SETTINGS_COPY) + SETTINGS_COPY_LEN as i64 - (i64::from(SETTINGS_CAVE) + cave.len() as i64 + 5);
    cave.push(0xe9); // jmp back
    cave.extend_from_slice(&i32::try_from(back)?.to_le_bytes());
    anyhow::ensure!(cave.len() <= SETTINGS_CAVE_LEN, "settings cave code too long");
    Ok(cave)
}

/// `jmp cave` and NOPs over the copy's last store.
fn settings_copy_bytes() -> anyhow::Result<[u8; SETTINGS_COPY_LEN]> {
    let mut site = [0x90; SETTINGS_COPY_LEN];
    site[0] = 0xe9;
    let to = i64::from(SETTINGS_CAVE) - (i64::from(SETTINGS_COPY) + 5);
    site[1..5].copy_from_slice(&i32::try_from(to)?.to_le_bytes());
    Ok(site)
}

/// Darner's native output profile (GPL-3.0-or-later). Verify the mode, scale
/// and pool together before changing the mapped image or starting title threads.
pub unsafe fn ultrawide_output(hash: &str, base: usize, series_s: bool, output: (u32, u32)) -> anyhow::Result<()> {
    anyhow::ensure!(hash == RETAIL_BUILD, "unsupported build for native ultrawide output");
    let mode = base + 0x0615_c100;
    let scale = base + 0x028f_1e7e;
    let (pool, stock_pool) = if series_s {
        (base + 0x0247_ad45, [0xb8, 0, 0, 0x20, 5])
    } else {
        (base + 0x0247_ad4a, [0xb9, 0, 0, 0, 4])
    };
    // SAFETY: the caller holds the mapped retail image, identified above.
    unsafe {
        let stock_mode = (mode as *const [u8; 16]).read_unaligned();
        anyhow::ensure!(blake3::hash(&stock_mode).to_hex().as_str() ==
            "abfb5438d8153b6a0b8d08f33f4f0066e5383925b55aacc5f669131f3f51d4cf", "unexpected SDR mode");
        let stock_scale = (2.0f32 / 3.0).to_le_bytes();
        anyhow::ensure!((scale as *const [u8; 4]).read_unaligned() == stock_scale, "unexpected temporal scale");
        anyhow::ensure!((pool as *const [u8; 5]).read_unaligned() == stock_pool, "unexpected UI pool");
        let copy = base + SETTINGS_COPY as usize;
        let cave = base + SETTINGS_CAVE as usize;
        let stock_copy = (copy as *const [u8; SETTINGS_COPY_LEN]).read_unaligned();
        anyhow::ensure!(blake3::hash(&stock_copy).to_hex().as_str() == STOCK_SETTINGS_COPY, "unexpected settings copy");
        let code = settings_cave_bytes(output)?;
        let jump = settings_copy_bytes()?;
        anyhow::ensure!((cave as *const [u8; SETTINGS_CAVE_LEN]).read_unaligned() == [0xcc; SETTINGS_CAVE_LEN], "unexpected settings padding");
        let mut new_mode = stock_mode;
        new_mode[..4].copy_from_slice(&output.0.to_le_bytes());
        new_mode[4..8].copy_from_slice(&output.1.to_le_bytes());
        let mut new_pool = stock_pool;
        new_pool[1..].copy_from_slice(&ui_pool_bytes_for(output.0, output.1).to_le_bytes());
        xiaohu_loader::patch(cave, &[0xcc; SETTINGS_CAVE_LEN][..code.len()], &code)?;
        xiaohu_loader::patch(copy, &stock_copy, &jump)?;
        xiaohu_loader::patch(mode, &stock_mode, &new_mode)?;
        // A Series S keeps the two thirds: it has no room for a scene of the output's size.
        if crate::native_scene::whole_scene_at(series_s) {
            xiaohu_loader::patch(scale, &stock_scale, &1.0f32.to_le_bytes())?;
        }
        xiaohu_loader::patch(pool, &stock_pool, &new_pool)?;
    }
    Ok(())
}

/// Patches the Series X (`+0x247AD4A`) and Series S (`+0x247AD45`) UI memory
/// pool sizes in the retail build to hold the scene's and the interface's
/// planes, preventing the `+0x247AF2D` (`exit -2147483645`) assert at
/// `System Init`. Returns whether the pool holds both.
pub fn ui_pool_for_resolution(blake3_hex: &str, base: usize, series_s: bool, (w, h): (u32, u32)) -> bool {
    const UI_POOL_X: usize = 0x0247_AD4A; // mov ecx, 0x04000000 (64 MiB)
    const UI_POOL_S: usize = 0x0247_AD45; // mov eax, 0x05200000 (82 MiB)
    if blake3_hex != RETAIL_BUILD {
        return false;
    }
    // Stock Series S @ 1920x1080 already holds both.
    if series_s && (w, h) == (1920, 1080) {
        return true;
    }
    let pool = ui_pool_bytes_for(w, h);
    let bytes = pool.to_le_bytes();
    let (rva, expected, replacement) = if series_s {
        (
            UI_POOL_S,
            [0xB8, 0x00, 0x00, 0x20, 0x05],
            [0xB8, bytes[0], bytes[1], bytes[2], bytes[3]],
        )
    } else {
        (
            UI_POOL_X,
            [0xB9, 0x00, 0x00, 0x00, 0x04],
            [0xB9, bytes[0], bytes[1], bytes[2], bytes[3]],
        )
    };
    // SAFETY: verified retail build hash and exact stock opcode bytes before patching.
    match unsafe { xiaohu_loader::patch(base + rva, &expected, &replacement) } {
        Ok(()) => {
            tracing::info!(
                width = w,
                height = h,
                pool_mb = pool >> 20,
                "hook: UI memory pool patched"
            );
            crate::outln!(
                "resolution     UI memory pool adjusted to {} MiB for {w}x{h}",
                pool >> 20
            );
            true
        }
        Err(e) => {
            tracing::warn!("hook: UI pool at title+{rva:#x} not patched: {e}");
            false
        }
    }
}

#[cfg(test)]
mod ui_pool_tests {
    use super::ui_pool_bytes_for;

    #[test]
    fn ui_pool_matches_known_console_and_1440p_sizes() {
        assert_eq!(ui_pool_bytes_for(1920, 1080), 0x0520_0000); // 82 MiB (exact Series S stock)
        assert_eq!(ui_pool_bytes_for(2560, 1440), 0x05E0_0000); // 94 MiB (exact Darner 1440p)
        assert_eq!(ui_pool_bytes_for(3840, 2160), 0x0800_0000); // 128 MiB (exact Darner 4K S)
        assert_eq!(ui_pool_bytes_for(1664, 936), 0x04E0_0000); // 78 MiB
        assert_eq!(ui_pool_bytes_for(1280, 720), 0x0480_0000); // 72 MiB
        assert_eq!(ui_pool_bytes_for(3440, 1440), 106 << 20);
        assert_eq!(ui_pool_bytes_for(5120, 1440), 124 << 20);
    }

    #[test]
    fn ui_pool_for_3840x1200_uses_authored_layout_size() {
        assert_eq!(ui_pool_bytes_for(3840, 1200), 102 << 20);
    }
}

/// The write-combined heap's size given to the title in place of the
/// console's: the most its allocator's u32 offsets hold, on the heap's
/// 2 MiB pages.
const WC_HEAP: u64 = 0xF000_0000;
/// The title shifts the page count left by 16 in a 32-bit register.
fn alias_pages(expanded: bool) -> u32 {
    if expanded { 0xffff } else { 0x8000 }
}

#[cfg(test)]
#[test]
fn alias_page_count_fits_the_title_byte_count() {
    assert_eq!(alias_pages(false), 0x8000);
    assert_eq!(alias_pages(true).checked_mul(1 << 16), Some(0xffff0000));
}

/// `xmem_extheap_alloc_vfn` and `xmem_extheap_free_vfn` as they were.
static WC_HEAP_ALLOC: AtomicUsize = AtomicUsize::new(0);
static WC_HEAP_FREE: AtomicUsize = AtomicUsize::new(0);

/// In place of `xmem_extheap_alloc_vfn(allocator, size, align)`: the
/// function as it was, then the pages of what it handed out are committed
/// if the allocator is the write-combined heap's (`xiaohu_gpu::wcdemand`).
extern "system" fn wc_heap_alloc(allocator: u64, size: u64, align: u64) -> u64 {
    // SAFETY: the function as it was, with its arguments.
    let original: extern "system" fn(u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(WC_HEAP_ALLOC.load(Ordering::Acquire)) };
    let at = original(allocator, size, align);
    xiaohu_hle::wcdemand::allocated(allocator as usize, at as usize, size as usize);
    at
}

/// In place of `xmem_extheap_free_vfn(allocator, address)`: the pages only
/// this allocation holds are given back, then the function as it was.
extern "system" fn wc_heap_free(allocator: u64, at: u64) -> u64 {
    xiaohu_hle::wcdemand::freeing(allocator as usize, at as usize);
    // SAFETY: the function as it was, with its arguments; its `rax` is passed back.
    let original: extern "system" fn(u64, u64) -> u64 =
        unsafe { std::mem::transmute(WC_HEAP_FREE.load(Ordering::Acquire)) };
    original(allocator, at)
}

/// Gives the title's write-combined heap and its alias pool room past the
/// console's (`xiaohu_game::hooks::Capacities`), in the image at `base`,
/// if it is a build we have them for. Both are sized for the console's
/// memory, by the model the title sees, and the title stops at a break
/// when its render targets do not fit: at the render sizes and quality
/// options this host is given they do not (the pool's placer wanted 811
/// and 1293 MiB of its 710; the heap had no range for a target of the
/// output's size). Here neither size is memory: the heap is a reservation
/// committed as the title allocates from it (`xiaohu_gpu::wcdemand`), and
/// the pool's pages are a section never committed, its targets and buffers
/// on the card only (`xiaohu_gpu::regions`).
///
/// The pool's page numbers lie in a table in the image with room for 1 GiB
/// of pages, so the table moves to memory of ours near the image and the
/// four instructions that address it are aimed there; without that the
/// pool keeps the console's size. Call before the title runs.
pub fn capacities(blake3_hex: &str, base: usize) {
    let Some(c) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.capacities.as_ref()) else {
        tracing::warn!("hook: none for this build (capacities): the write-combined heap and the alias pool are the console's");
        return;
    };
    xiaohu_hle::title_wc_heap(base + c.wc_heap_allocator);
    // The heap committed as it is used: both entries hooked, or the heap
    // stays the title's own commit (at the size patched below).
    let entries = [
        ("xmem_extheap_alloc_vfn", c.wc_heap_alloc, wc_heap_alloc as *const () as usize, &WC_HEAP_ALLOC),
        ("xmem_extheap_free_vfn", c.wc_heap_free, wc_heap_free as *const () as usize, &WC_HEAP_FREE),
    ];
    // SAFETY: the image is mapped at `base`; each entry's bytes are read.
    let differs = entries
        .iter()
        .find(|(_, f, ..)| unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } != f.entry);
    match differs {
        Some((name, f, ..)) => tracing::warn!("hook: {name} at title+{:#x} is not the code the table names", f.rva),
        None => {
            // SAFETY: the table is for this exact image (its hash), mapped at `base`, its
            // entries compared above, and no title code runs yet. The alloc's detour goes
            // first: alone it commits pages that are committed already.
            let placed = entries.iter().all(|&(name, f, hook, original)| {
                match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
                    Ok(()) => true,
                    Err(e) => {
                        tracing::warn!("hook: {name} at title+{:#x} not placed: {e}", f.rva);
                        false
                    }
                }
            });
            if placed {
                xiaohu_hle::wcdemand::arm(base + c.wc_heap_allocator);
                tracing::debug!("hook: write-combined heap reserved, committed as the title allocates from it");
            }
        }
    }
    // SAFETY (every patch below): the table is for this exact image (its
    // hash), mapped at `base`; each patch replaces bytes it compares
    // first with as many, and no title code runs yet.
    let heap = c
        .wc_heap
        .iter()
        .filter(|&&(rva, size)| match unsafe {
            xiaohu_loader::patch(base + rva, &size.to_le_bytes(), &WC_HEAP.to_le_bytes())
        } {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("hook: write-combined heap size at title+{rva:#x} not patched: {e}");
                false
            }
        })
        .count();
    tracing::debug!(
        "hook: write-combined heap of {WC_HEAP:#x} bytes in {heap} of {} rows of the title's sizes",
        c.wc_heap.len()
    );

    let expanded = std::env::var("XIAOHU_EXPAND_ALIAS_POOL")
        .or_else(|_| std::env::var("VICTORY_EXPAND_ALIAS_POOL"))
        .is_ok_and(|v| v.trim() == "1");
    let pages_requested = alias_pages(expanded);
    let table = match xiaohu_loader::near_data(base + c.alias_page_table, pages_requested as usize * 8) {
        Ok(table) => table,
        Err(e) => {
            tracing::warn!("hook: alias pool not enlarged: {e}");
            return;
        }
    };
    // An instruction that addresses the table, aimed at `to`.
    let lea = |rva: usize, head: [u8; 3], to: usize| -> Option<[u8; 7]> {
        let disp = i32::try_from(to as i64 - (base + rva + 7) as i64).ok()?;
        let mut code = [0u8; 7];
        code[..3].copy_from_slice(&head);
        code[3..].copy_from_slice(&disp.to_le_bytes());
        Some(code)
    };
    let image = base + c.alias_page_table;
    let mut moved = 0;
    for &(rva, head) in &c.alias_page_table_uses {
        let done = match (lea(rva, head, image), lea(rva, head, table)) {
            (Some(old), Some(new)) => unsafe { xiaohu_loader::patch(base + rva, &old, &new) }.map_err(|e| e.to_string()),
            _ => Err("the table of ours is out of reach".to_owned()),
        };
        if let Err(e) = done {
            tracing::warn!("hook: alias pool not enlarged: its page table's use at title+{rva:#x}: {e}");
            break;
        }
        moved += 1;
    }
    if moved < c.alias_page_table_uses.len() {
        // All four or none: the page allocation fills the table the placer reads.
        for &(rva, head) in &c.alias_page_table_uses[..moved] {
            if let (Some(old), Some(new)) = (lea(rva, head, image), lea(rva, head, table)) {
                // SAFETY: as above; the bytes written a moment ago.
                let _ = unsafe { xiaohu_loader::patch(base + rva, &new, &old) };
            }
        }
        return;
    }
    let pages = c
        .alias_pages
        .iter()
        .filter(|&&(rva, opcode, count)| {
            let code = |n: u32| {
                let mut code = [opcode; 5];
                code[1..].copy_from_slice(&n.to_le_bytes());
                code
            };
            match unsafe { xiaohu_loader::patch(base + rva, &code(count), &code(pages_requested)) } {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!("hook: alias pool page count at title+{rva:#x} not patched: {e}");
                    false
                }
            }
        })
        .count();
    if pages > 0 {
        xiaohu_hle::alias_pool_pages(pages_requested as usize);
    }
    tracing::debug!(
        "hook: alias pool of {pages_requested:#x} pages ({} MiB) in {pages} of {} console models' counts, its page table moved to {table:#x}",
        pages_requested as usize >> 4,
        c.alias_pages.len()
    );
}

/// `sub_140BC0380(this, size, slot)` as it was.
static SLOT_ENSURE_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// The allocator's recursive critical section, as the image has it: the
/// object, the lock and the unlock.
static ALLOCATOR_LOCK_OBJECT: AtomicUsize = AtomicUsize::new(0);
static ALLOCATOR_LOCK: AtomicUsize = AtomicUsize::new(0);
static ALLOCATOR_UNLOCK: AtomicUsize = AtomicUsize::new(0);
/// The allocator's capacity, watermark and two list heads, and whether the
/// one-shot log of them has run.
static RANGE_GLOBALS: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static RANGE_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The slot ensure's arguments and result, and the lock's one argument.
type SlotEnsureFn = unsafe extern "system" fn(usize, u32, usize) -> usize;
type LockFn = unsafe extern "system" fn(usize);

/// Says once what the allocator's globals hold: the node array's capacity,
/// the free-range watermark and the two reserved list heads, and whether the
/// heads are the init's adjacent top pair (values `capacity-2`/`capacity-1`,
/// one apart, as the init at `+0x5BA9270` sets them — the globals themselves
/// sit two bytes apart, `0x908f030`/`0x908f032`). That is what makes the
/// free-node patch's `jbe` exactly the out-of-range half rather than a
/// guess (issue #395, S2 §2.2).
fn range_geometry_once() {
    if RANGE_LOGGED.swap(true, Ordering::Relaxed) {
        return;
    }
    // SAFETY: the title's four globals in its mapped image, read as the title
    // writes them (a u32 and three u16); this is a diagnostic of values the
    // allocator keeps for the run.
    let (capacity, watermark, head_a, head_b) = unsafe {
        (
            (RANGE_GLOBALS[0].load(Ordering::Relaxed) as *const u32).read_volatile(),
            (RANGE_GLOBALS[1].load(Ordering::Relaxed) as *const u16).read_volatile(),
            (RANGE_GLOBALS[2].load(Ordering::Relaxed) as *const u16).read_volatile(),
            (RANGE_GLOBALS[3].load(Ordering::Relaxed) as *const u16).read_volatile(),
        )
    };
    tracing::info!(
        capacity,
        watermark,
        head_a,
        head_b,
        "hook: range allocator's nodes, watermark, heads (heads adjacent, capacity-2/capacity-1: {})",
        head_a.wrapping_add(1) == head_b
    );
}

/// In place of `sub_140BC0380`: the slot's A and B sizes are read, the four
/// free/alloc helpers are called and the tail call runs as one step under the
/// allocator's own lock, so two workers cannot both pass the size test on one
/// slot and overwrite a live node (issue #395: a list cycle a walker spins on,
/// or a dangling -1 link whose merge writes 20 bytes times 0xFFFFFFFF past the
/// array). The helpers take the same object and it is recursive (the lock at
/// `+0x4B40` counts its owner's re-entries), so their own lock/unlock nest.
unsafe extern "system" fn slot_ensure_locked(this: usize, size: u32, slot: usize) -> usize {
    // SAFETY: all three are stored before the detour is placed and never change.
    let (lock, unlock, original) = unsafe {
        (
            std::mem::transmute::<usize, LockFn>(ALLOCATOR_LOCK.load(Ordering::Relaxed)),
            std::mem::transmute::<usize, LockFn>(ALLOCATOR_UNLOCK.load(Ordering::Relaxed)),
            std::mem::transmute::<usize, SlotEnsureFn>(SLOT_ENSURE_ORIGINAL.load(Ordering::Acquire)),
        )
    };
    let object = ALLOCATOR_LOCK_OBJECT.load(Ordering::Relaxed);
    range_geometry_once();
    // SAFETY: the allocator's own object and entry points, and the body as it
    // was with its own arguments.
    unsafe {
        lock(object);
        let out = original(this, size, slot);
        unlock(object);
        out
    }
}

/// Wraps the title's 16-bit range allocator's slot ensure in the allocator's
/// own lock and makes its free-node check reject the -1 link, in the image at
/// `base`, if it is a build we have them for
/// (`xiaohu_game::hooks::RangeAllocator`). Without the first, two workers can
/// both pass the slot size test and overwrite a live node: the free lists take
/// a cycle (a walker spins for good) or a link becomes -1 (the merge scales it
/// by the node's 20 bytes and writes far outside the array). Without the
/// second, `is_free_node(-1)` is true and the "mint a node" path hands -1 to
/// that merge. Call before the title runs.
///
/// Ported from Victory-xmem's `crates/victory-loader/src/range_allocator.rs`
/// (upstream PR #466, by vMohammad24, GPL-3.0-or-later; ported 2026-12-06):
/// the same two fixes at the same three RVAs, with `xiaohu_loader::detour`
/// building the relay, the copy of the displaced prologue and the jump back,
/// so no page is written executable and writable at once and no hand-written
/// trampoline is needed.
pub fn range_allocator(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "#395's hang and its -1 crash are not fixed";
    let Some(r) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.range_allocator.as_ref()) else {
        tracing::warn!("hook: none for this build (range allocator): {WITHOUT}");
        return;
    };
    for (slot, rva) in RANGE_GLOBALS.iter().zip([r.capacity, r.watermark, r.head_a, r.head_b]) {
        slot.store(base + rva, Ordering::Relaxed);
    }
    ALLOCATOR_LOCK_OBJECT.store(base + r.lock_object, Ordering::Relaxed);
    ALLOCATOR_LOCK.store(base + r.lock, Ordering::Relaxed);
    ALLOCATOR_UNLOCK.store(base + r.unlock, Ordering::Relaxed);
    let f = &r.slot_ensure;
    // SAFETY: the table is for this exact image (its hash), mapped at `base`;
    // the entry bytes are whole instructions with no rip-relative operand and
    // no branch into them, and no title code runs yet.
    match unsafe {
        xiaohu_loader::detour(
            base + f.rva,
            f.entry,
            f.rip_relative,
            slot_ensure_locked as *const () as usize,
            &SLOT_ENSURE_ORIGINAL,
        )
    } {
        Ok(()) => tracing::info!(
            site = format_args!("{:#x}", f.rva),
            "hook: range allocator's slot ensure runs under the allocator's lock (the race between workers is gone)"
        ),
        Err(e) => tracing::warn!(
            "hook: range allocator's slot ensure at title+{:#x} not placed: {e}; {WITHOUT}",
            f.rva
        ),
    }
    let p = &r.is_free_node_head;
    // SAFETY: as above; the patch replaces bytes it compares first with as many.
    match unsafe { xiaohu_loader::patch(base + p.rva, p.old, p.new) } {
        Ok(()) => tracing::info!(
            site = format_args!("{:#x}", p.rva),
            "hook: range allocator's free-node check rejects the -1 link (the merge's wild write is unreachable from there)"
        ),
        Err(e) => tracing::warn!(
            "hook: range allocator's free-node check at title+{:#x} not patched: {e}; {WITHOUT}",
            p.rva
        ),
    }
}

/// Keeps the title's take of a frame batch context from breaking on an
/// empty pool, in the image at `base`, if it is a build we have it for
/// (`xiaohu_game::hooks::FrameBatchTake`, issue #2989): the take's breakpoint
/// is caught and the take sent back to its test once a context is back
/// (`xiaohu_loader::frame_batch_take`). Call before the title runs.
/// Registration adds a process-wide exception callback, so it is placed only
/// where the image's own code matches the table byte for byte, and the
/// handler acts on that one breakpoint with the pool reading empty: every
/// other exception goes on to the search as it would, including a debugger's
/// breakpoint anywhere else.
pub fn frame_batch_take(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "a take that finds the frame batch pool empty breaks the title (#2989)";
    let Some(t) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.frame_batch_take.as_ref()) else {
        tracing::debug!("hook: none for this build (frame batch take): {WITHOUT}");
        return;
    };
    let (retest, breaks) = (base + t.retest.rva, base + t.breaks);
    // SAFETY: the table is for this exact image (its hash), mapped at `base`;
    // the test's bytes and the int3 lie in its code.
    let (test, int3) = unsafe { (std::slice::from_raw_parts(retest as *const u8, t.retest.old.len()), *(breaks as *const u8)) };
    if test != t.retest.old || int3 != 0xCC {
        tracing::warn!(
            "hook: frame batch take at title+{:#x} not placed: the take's test or its int3 is not the code expected; {WITHOUT}",
            t.retest.rva
        );
        return;
    }
    let take = xiaohu_loader::frame_batch_take::EmptyTake {
        pool: base + t.pool,
        free_head: t.free_head,
        free_index: t.free_index,
        free_none: t.free_none,
        breaks,
        retest,
        empty_rsi: t.empty_rsi,
    };
    // SAFETY: the bytes just compared are the take's test of the head (rcx
    // and rax only) and the int3 it jumps to; `pool` is the image's pointer
    // to the pool, which once made stays committed.
    use xiaohu_loader::frame_batch_take::Install;
    match unsafe { xiaohu_loader::frame_batch_take::install(take) } {
        Install::Done => tracing::info!(
            site = format_args!("{:#x}", t.breaks),
            "hook: a frame batch take that finds the pool empty waits for a context and tests again (#2989)"
        ),
        Install::AlreadyInstalled => tracing::debug!("hook: frame batch take already in place"),
        Install::RegistrationFailed => tracing::warn!(
            "hook: frame batch take at title+{:#x} not placed: the system did not register the exception handler; {WITHOUT}",
            t.breaks
        ),
    }
}

/// Lets the title go on from its stop over a streaming pool it takes for
/// deadlocked, in the image at `base`, if it is a build we have it for
/// (`xiaohu_game::hooks::StreamStop`): the breakpoint is caught, and where the
/// pager raises the lowered budget for it (`xiaohu_hle::pager::rescue_at_stop`:
/// cards of less than 8704 MB, or `XIAOHU_STREAM_RESCUE=1`) the title goes on
/// behind it. Everywhere else the breakpoint goes on as it did. Placed only
/// where the image's code matches the table byte for byte. Call before the
/// title runs.
pub fn stream_stop(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "a streaming pool that stays full while the title waits for it ends the title";
    let Some(t) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.stream_stop.as_ref()) else {
        tracing::debug!("hook: none for this build (stream stop): {WITHOUT}");
        return;
    };
    // SAFETY: the table is for this exact image (its hash), mapped at `base`;
    // the bytes lie in its code.
    let code = unsafe { std::slice::from_raw_parts((base + t.code.rva) as *const u8, t.code.old.len()) };
    if code != t.code.old {
        tracing::warn!(
            "hook: stream stop at title+{:#x} not placed: it is not the code expected; {WITHOUT}",
            t.breaks
        );
        return;
    }
    let stop = xiaohu_loader::stream_stop::Stop { breaks: base + t.breaks, give_room: xiaohu_hle::pager::rescue_at_stop };
    use xiaohu_loader::stream_stop::Install;
    // SAFETY: the bytes just compared are the int3 and, behind it, the title's
    // own jump to the function's end.
    match unsafe { xiaohu_loader::stream_stop::install(stop) } {
        Install::Done => tracing::debug!("hook: the title's stop over a full streaming pool at title+{:#x} is caught", t.breaks),
        Install::AlreadyInstalled => tracing::debug!("hook: stream stop already in place"),
        Install::RegistrationFailed => tracing::warn!(
            "hook: stream stop at title+{:#x} not placed: the system did not register the exception handler; {WITHOUT}",
            t.breaks
        ),
    }
}

#[cfg(test)]
mod stream_stop_tests {
    use super::RETAIL_BUILD;

    /// The table's code says what its fields say: the pause byte the pager
    /// reads, the jump to the int3, and a way on behind it to the place the
    /// title goes to when it does not stop.
    #[test]
    fn the_stops_code_names_the_pause_and_a_way_on_behind_the_int3() {
        let h = xiaohu_game::hooks::hooks(RETAIL_BUILD).expect("the build");
        let t = h.stream_stop.expect("the build's entry");
        let code = t.code.old;
        assert_eq!(code.len(), 26);
        let short = |at: usize| (t.code.rva + at + 2) as i64 + i64::from(code[at + 1] as i8);
        // cmp al, 1 and ja: over 1 is the streaming pause.
        assert_eq!(code[14..16], [0x3C, 0x01]);
        assert_eq!(code[16], 0x77);
        assert_eq!(short(16), t.breaks as i64);
        assert!(xiaohu_hle::pager::STREAMING_PAUSE > code[15]);
        // test bl, 1 and je past the int3 to the function's end.
        assert_eq!(code[18..21], [0xF6, 0xC3, 0x01]);
        assert_eq!(code[21], 0x74);
        // The int3, and the jump behind it to that same place.
        assert_eq!(t.breaks, t.code.rva + 23);
        assert_eq!(code[23], 0xCC);
        assert_eq!(code[24], 0xEB);
        assert_eq!(short(24), short(21));
    }
}

#[cfg(test)]
mod frame_batch_take_tests {
    use super::RETAIL_BUILD;

    /// The table's test of the head says what its fields say: the load of
    /// the pool's pointer (RIP-relative), the head's offset, the empty
    /// index compared, and the `je` to the int3.
    #[test]
    fn the_takes_test_names_the_pool_the_head_and_the_int3() {
        let t = xiaohu_game::hooks::hooks(RETAIL_BUILD).and_then(|h| h.frame_batch_take).expect("the build's entry");
        let code = t.retest.old;
        let rel = |at: usize| i32::from_le_bytes(code[at..at + 4].try_into().unwrap()) as i64;
        assert_eq!(code.len(), 22);
        // mov rcx, [rip+disp32]: the pointer to the pool.
        assert_eq!(&code[..3], &[0x48, 0x8B, 0x0D]);
        assert_eq!(t.retest.rva as i64 + 7 + rel(3), t.pool as i64);
        // mov rax, [rcx+disp8]: the head. disp8 is signed, not a byte value.
        assert_eq!(&code[7..10], &[0x48, 0x8B, 0x41]);
        assert_eq!(code[10] as i8 as i64, t.free_head as i64);
        // cmp eax, imm32: the empty index, inside the index bits. imm32 is an
        // unsigned immediate, not a sign-extended number.
        assert_eq!(code[11], 0x3D);
        assert_eq!(
            u32::from_le_bytes(code[12..16].try_into().unwrap()) as u64,
            t.free_none
        );
        assert_eq!(t.free_none & t.free_index, t.free_none);
        // je rel32 to the int3.
        assert_eq!(&code[16..18], &[0x0F, 0x84]);
        assert_eq!(t.retest.rva as i64 + 22 + rel(18), t.breaks as i64);
    }
}

#[cfg(test)]
mod range_allocator_tests {
    use super::{ALLOCATOR_LOCK, ALLOCATOR_LOCK_OBJECT, ALLOCATOR_UNLOCK, RANGE_LOGGED, RETAIL_BUILD, SLOT_ENSURE_ORIGINAL, slot_ensure_locked};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    static LOCKED: AtomicBool = AtomicBool::new(false);
    static LOCK_TIMEOUT: AtomicBool = AtomicBool::new(false);
    static ENTERED: AtomicBool = AtomicBool::new(false);
    static CONTENDED: AtomicBool = AtomicBool::new(false);
    static UNLOCKED_ENTRY: AtomicBool = AtomicBool::new(false);
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    static OVERLAPS: AtomicUsize = AtomicUsize::new(0);
    static SLOT_VALUE: AtomicUsize = AtomicUsize::new(0);
    static LOCK_CALLS: AtomicUsize = AtomicUsize::new(0);
    static LOCK_ATTEMPTS: AtomicUsize = AtomicUsize::new(0);
    static UNLOCK_CALLS: AtomicUsize = AtomicUsize::new(0);

    struct RestoreCallbacks {
        original: usize,
        lock: usize,
        unlock: usize,
        object: usize,
        logged: bool,
    }

    impl Drop for RestoreCallbacks {
        fn drop(&mut self) {
            SLOT_ENSURE_ORIGINAL.store(self.original, Ordering::Release);
            ALLOCATOR_LOCK.store(self.lock, Ordering::Release);
            ALLOCATOR_UNLOCK.store(self.unlock, Ordering::Release);
            ALLOCATOR_LOCK_OBJECT.store(self.object, Ordering::Release);
            RANGE_LOGGED.store(self.logged, Ordering::Release);
        }
    }

    unsafe extern "system" fn test_lock(_: usize) {
        LOCK_ATTEMPTS.fetch_add(1, Ordering::SeqCst);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while LOCKED.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            if std::time::Instant::now() >= deadline {
                LOCK_TIMEOUT.store(true, Ordering::Relaxed);
                return;
            }
            std::thread::yield_now();
        }
        LOCK_CALLS.fetch_add(1, Ordering::Relaxed);
    }

    unsafe extern "system" fn test_unlock(_: usize) {
        UNLOCK_CALLS.fetch_add(1, Ordering::Relaxed);
        LOCKED.store(false, Ordering::Release);
    }

    unsafe extern "system" fn test_slot_ensure(_: usize, size: u32, slot: usize) -> usize {
        if !LOCKED.load(Ordering::Acquire) {
            UNLOCKED_ENTRY.store(true, Ordering::Relaxed);
        }
        if ACTIVE.fetch_add(1, Ordering::SeqCst) != 0 {
            OVERLAPS.fetch_add(1, Ordering::SeqCst);
        }
        ENTERED.store(true, Ordering::Release);
        let old = SLOT_VALUE.load(Ordering::Relaxed);
        // Keep the first call inside the original until the second worker
        // has reached the lock callback, so this is actual lock contention.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while old == 0 && LOCK_ATTEMPTS.load(Ordering::SeqCst) < 2 && std::time::Instant::now() < deadline {
            std::thread::yield_now();
        }
        if old == 0 && LOCK_ATTEMPTS.load(Ordering::SeqCst) >= 2 {
            CONTENDED.store(true, Ordering::Relaxed);
        }
        SLOT_VALUE.store(old + size as usize, Ordering::Relaxed);
        ACTIVE.fetch_sub(1, Ordering::SeqCst);
        slot
    }

    #[test]
    fn two_workers_updating_one_slot_enter_the_original_one_at_a_time() {
        LOCKED.store(false, Ordering::Relaxed);
        LOCK_TIMEOUT.store(false, Ordering::Relaxed);
        ENTERED.store(false, Ordering::Relaxed);
        CONTENDED.store(false, Ordering::Relaxed);
        UNLOCKED_ENTRY.store(false, Ordering::Relaxed);
        ACTIVE.store(0, Ordering::Relaxed);
        OVERLAPS.store(0, Ordering::Relaxed);
        SLOT_VALUE.store(0, Ordering::Relaxed);
        LOCK_CALLS.store(0, Ordering::Relaxed);
        LOCK_ATTEMPTS.store(0, Ordering::Relaxed);
        UNLOCK_CALLS.store(0, Ordering::Relaxed);
        let _restore = RestoreCallbacks {
            original: SLOT_ENSURE_ORIGINAL.swap(test_slot_ensure as *const () as usize, Ordering::AcqRel),
            lock: ALLOCATOR_LOCK.swap(test_lock as *const () as usize, Ordering::AcqRel),
            unlock: ALLOCATOR_UNLOCK.swap(test_unlock as *const () as usize, Ordering::AcqRel),
            object: ALLOCATOR_LOCK_OBJECT.swap(1, Ordering::AcqRel),
            logged: RANGE_LOGGED.swap(true, Ordering::AcqRel),
        };

        let (first, second, did_enter) = std::thread::scope(|scope| {
            let first = scope.spawn(|| unsafe { slot_ensure_locked(1, 1, 7) });
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
            while !ENTERED.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                std::thread::yield_now();
            }
            let did_enter = ENTERED.load(Ordering::Acquire);
            let second = did_enter.then(|| scope.spawn(|| unsafe { slot_ensure_locked(1, 1, 7) }));
            (first.join(), second.map(|worker| worker.join()), did_enter)
        });
        assert!(did_enter, "first worker did not reach the original");
        assert_eq!(first.unwrap(), 7);
        assert_eq!(second.unwrap().unwrap(), 7);
        assert_eq!(LOCK_CALLS.load(Ordering::Relaxed), 2);
        assert_eq!(LOCK_ATTEMPTS.load(Ordering::Relaxed), 2);
        assert_eq!(UNLOCK_CALLS.load(Ordering::Relaxed), 2);
        assert!(!LOCK_TIMEOUT.load(Ordering::Relaxed));
        assert!(CONTENDED.load(Ordering::Relaxed));
        assert!(!UNLOCKED_ENTRY.load(Ordering::Relaxed));
        assert_eq!(OVERLAPS.load(Ordering::Relaxed), 0);
        assert_eq!(SLOT_VALUE.load(Ordering::Relaxed), 2);
    }

    fn range_allocator() -> xiaohu_game::hooks::RangeAllocator {
        xiaohu_game::hooks::hooks(RETAIL_BUILD).and_then(|h| h.range_allocator).expect("the build's entry")
    }

    /// The free-node patch changes one byte of the check, `je` to `jbe`: same
    /// length, same target, so the free set only ever narrows (issue #395).
    #[test]
    fn the_free_node_check_rejects_the_negative_index() {
        let p = range_allocator().is_free_node_head;
        assert_eq!(p.old.len(), p.new.len());
        assert_eq!(p.old[7], 0x74, "je short");
        assert_eq!(p.new[7], 0x76, "jbe short");
        assert_eq!(&p.old[..7], &p.new[..7], "the compare is as it was");
        assert_eq!(p.old[8], p.new[8], "the same target");
        assert_eq!(p.old.iter().zip(p.new).filter(|(old, new)| old != new).count(), 1);
    }

    /// The slot ensure's prologue is whole instructions that fit a detour's
    /// displacement (5 to 19 bytes) and hold no RIP-relative operand, so the
    /// detour can move it to its copy (`xiaohu_loader::detour`).
    #[test]
    fn the_slot_ensure_prologue_fits_a_detour() {
        let f = range_allocator().slot_ensure;
        assert_eq!(f.entry.len(), 15);
        assert!((5..=19).contains(&f.entry.len()));
        assert!(f.rip_relative.is_empty());
    }

    /// The allocator's globals sit where the init reads and writes them: the
    /// capacity's dword, then the watermark and the two heads as u16s. The
    /// globals sit two bytes apart (`+0x14`/`+0x16` from the capacity's
    /// RVA); their VALUES are `capacity-2`/`capacity-1`, adjacent, which is
    /// what `jbe` relies on.
    #[test]
    fn the_allocator_geometry_is_the_one_the_init_sets() {
        let r = range_allocator();
        assert_eq!(r.watermark, r.capacity + 0x12);
        assert_eq!(r.head_a, r.capacity + 0x14);
        assert_eq!(r.head_b, r.capacity + 0x16);
        assert_eq!(r.head_b - r.head_a, 2);
    }
}

// Budget the verified pusher's 0x20 argument plus the 0x10 record header.
// This assumes a payload length. If it already includes the header, the
// guard triggers 16 bytes early. The walker uses each stored size instead.
const RECORD_SET_PUSH_BYTES: u32 = 0x20 + 0x10;
const RECORD_SET_NEAR: u32 = 0xFF00;
const RECORD_SET_KEEP: u32 = 0x8000;
const RECORD_SET_LOG_LIMIT: u64 = 16;

static RECORD_SET_KILL: AtomicUsize = AtomicUsize::new(0);
static RECORD_SET_COMPACT: AtomicUsize = AtomicUsize::new(0);
static RECORD_SET_INTERVENTIONS: AtomicU64 = AtomicU64::new(0);
static RECORD_SET_BROKEN_SETS: AtomicU64 = AtomicU64::new(0);
static RECORD_SET_AFTER_BAD: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static RECORD_SET_BUSY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn record_set_guard_enabled(value: Option<&std::ffi::OsStr>) -> bool {
    value == Some(std::ffi::OsStr::new("1"))
}

// A helper visiting A can push B. Serialize all visits so that recursive
// entry already holds the only callback lock and cannot race a visit to B.
// This does not lock the original push or other accesses by the title.
static RECORD_SET_VISIT: std::sync::Mutex<()> = std::sync::Mutex::new(());

// Never evict an address, even on reuse. None in an occupied slot means shared
// for the rest of the process. If all 64 candidate slots are occupied, the
// address stays ineligible because no slot can ever become vacant again.
fn record_set_owned(set: u64) -> bool {
    use std::{sync::Mutex, thread};

    type Slot = Option<(u64, Option<thread::ThreadId>)>;
    const CAPACITY: usize = 4096;
    static OWNERS: Mutex<[Slot; CAPACITY]> = Mutex::new([None; CAPACITY]);

    let current = Some(thread::current().id());
    let Ok(mut slots) = OWNERS.lock() else { return false };
    let start = (set >> 3) as usize % CAPACITY;
    let (left, right) = slots.split_at_mut(start);
    for slot in right.iter_mut().chain(left).take(64) {
        match slot {
            None => {
                *slot = Some((set, current));
                return true;
            }
            Some((address, owner)) if *address == set => {
                if *owner != current {
                    *owner = None;
                }
                return owner.is_some();
            }
            _ => {}
        }
    }
    false
}

fn with_record_set_lock(set: u64, visit: impl FnOnce()) {
    // Even a recursive push can reveal a second producer. Never hold the
    // ownership table across a callback lock or a call into the title.
    let owned = record_set_owned(set);
    match RECORD_SET_BUSY.try_with(|b| b.replace(true)) {
        Ok(true) => return,
        Ok(false) => {}
        Err(_) => {
            // Without TLS we cannot visit, but must still drain any active visit.
            drop(RECORD_SET_VISIT.lock());
            return;
        }
    }
    struct BusyGuard;
    impl Drop for BusyGuard {
        fn drop(&mut self) {
            let _ = RECORD_SET_BUSY.try_with(|b| b.set(false));
        }
    }
    let _busy = BusyGuard;
    if let Ok(_guard) = RECORD_SET_VISIT.lock() {
        // A shared set must still wait for an in-flight callback before
        // returning to the original push. Recheck after waiting.
        if owned && record_set_owned(set) {
            visit();
        }
    }
}

// Assumed Windows x64 signatures are kill(record) and compact(set), with
// the single address in RCX. Prologue checks identify sites, not their ABI.
type RecordSetFn = unsafe extern "system" fn(u64);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct RecordSetHead {
    base: u64,
    count: u16,
    used: u16,
    cap: u16,
    flags: u16,
}

fn record_set_head_from(b: &[u8; 0x30]) -> RecordSetHead {
    RecordSetHead {
        base: u64::from_le_bytes(b[8..16].try_into().unwrap_or([0; 8])),
        count: u16::from_le_bytes([b[0x24], b[0x25]]),
        used: u16::from_le_bytes([b[0x26], b[0x27]]),
        cap: u16::from_le_bytes([b[0x28], b[0x29]]),
        flags: u16::from_le_bytes([b[0x2A], b[0x2B]]),
    }
}

/// Walks the records of `h` from newest (`base + cap - used`) to oldest:
/// `(address, size, type)`; `None` if the header or chain is inconsistent.
fn walk_record_set(h: &RecordSetHead, rd: impl Fn(u64) -> [u8; 16]) -> Option<Vec<(u64, u8, u8)>> {
    if h.cap == 0
        || h.used > h.cap
        || h.base < (1 << 16)
        || h.base >= (1 << 47)
        || u32::from(h.count) * 0x10 > u32::from(h.used)
    {
        return None;
    }
    let end = h.base + u64::from(h.cap);
    let mut pos = end - u64::from(h.used);
    let mut recs = Vec::with_capacity(usize::from(h.count));
    for _ in 0..h.count {
        if pos + 0x10 > end {
            return None;
        }
        let r = rd(pos);
        let (size, ty) = (r[0xE], r[0xF]);
        if size < 0x10 || ty > 0x24 || pos + u64::from(size) > end {
            return None;
        }
        recs.push((pos, size, ty));
        pos += u64::from(size);
    }
    (pos == end).then_some(recs)
}

/// The type of record the hooked pusher writes: the only type the guard kills.
const RECORD_SET_OWN_TYPE: u8 = 0x1a;

/// Chooses the oldest live type-`0x1a` records to kill so remaining live bytes
/// are at most `keep`. Live records of other types belong to other systems:
/// they are counted as kept and never killed. Returns the kill list and the
/// live bytes left after it.
fn oldest_live_to_kill(recs: &[(u64, u8, u8)], keep: u32) -> (Vec<u64>, u32) {
    let mut live: u32 = recs.iter().filter(|r| r.2 != 0).map(|r| u32::from(r.1)).sum();
    let mut kill = Vec::new();
    for &(at, size, ty) in recs.iter().rev() {
        if live <= keep {
            break;
        }
        if ty == RECORD_SET_OWN_TYPE {
            kill.push(at);
            live -= u32::from(size);
        }
    }
    (kill, live)
}

#[derive(Debug, PartialEq, Eq)]
enum RecordSetTrimPlan {
    Broken,
    /// Kill these records (possibly none), then compact the set.
    Trim(Vec<u64>),
}

/// What to do with a set whose `used` is near the 16-bit limit. Dead records
/// still count in `used` until the set is compacted, so the set is always
/// compacted; records are killed only when the live bytes alone would not
/// leave room for the push.
fn plan_record_set_trim(h: &RecordSetHead, rd: impl Fn(u64) -> [u8; 16]) -> RecordSetTrimPlan {
    let Some(recs) = walk_record_set(h, rd) else {
        return RecordSetTrimPlan::Broken;
    };
    let live: u32 = recs.iter().filter(|r| r.2 != 0).map(|r| u32::from(r.1)).sum();
    if live + RECORD_SET_PUSH_BYTES <= RECORD_SET_NEAR {
        return RecordSetTrimPlan::Trim(Vec::new());
    }
    // If other owners alone exceed the low-water mark, make just enough
    // room for the push. When even the safety margin is unreachable, keep
    // all eligible records that still fit under the last aligned capacity.
    let other: u32 = recs.iter()
        .filter(|r| r.2 != 0 && r.2 != RECORD_SET_OWN_TYPE)
        .map(|r| u32::from(r.1))
        .sum();
    let target = if other <= RECORD_SET_KEEP {
        RECORD_SET_KEEP
    } else if other + RECORD_SET_PUSH_BYTES <= RECORD_SET_NEAR {
        RECORD_SET_NEAR - RECORD_SET_PUSH_BYTES
    } else {
        0xFFE0 - RECORD_SET_PUSH_BYTES
    };
    RecordSetTrimPlan::Trim(oldest_live_to_kill(&recs, target).0)
}

/// Compares every expected instruction sequence against the mapped image at `base`
/// (`image_size` bytes), returning descriptions of any out-of-bounds or mismatched sites.
///
/// # Safety
/// `base..base + image_size` must be readable mapped image memory.
pub(crate) unsafe fn verify_image_bytes(base: usize, image_size: usize, checks: &[(usize, &[u8], &str)]) -> Vec<String> {
    let mut mismatches = Vec::new();
    for &(rva, want, label) in checks {
        if rva.checked_add(want.len()).is_none_or(|end| end > image_size) {
            mismatches.push(format!("{rva:#x} ({label}): outside image ({image_size:#x} bytes)"));
            continue;
        }
        let Some(addr) = base.checked_add(rva) else {
            mismatches.push(format!("{rva:#x} ({label}): address overflow"));
            continue;
        };
        // SAFETY: bounds checked above against `image_size`; caller guarantees mapped image.
        let got = unsafe { std::slice::from_raw_parts(addr as *const u8, want.len()) };
        if got != want {
            mismatches.push(format!("{rva:#x} ({label}): got {got:02x?}, expected {want:02x?}"));
        }
    }
    mismatches
}

/// Cold path when a push would cross the safety margin. An entry hook
/// cannot cancel the push. If other types alone fill the set, even compacting
/// and dropping every eligible record may leave the capacity at risk of wrap.
///
/// # Safety
/// `c` must be a valid record-set header currently being pushed into on this thread.
#[cold]
#[inline(never)]
unsafe fn handle_near_record_set_overflow(c: u64) {
    let planned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: caller guarantees `c` is a valid record-set header on this thread.
        let before = record_set_head_from(&unsafe { std::ptr::read_volatile(c as *const [u8; 0x30]) });
        if u32::from(before.used) + RECORD_SET_PUSH_BYTES <= RECORD_SET_NEAR {
            return None;
        }
        // SAFETY: `walk_record_set` bounds every read inside `[before.base, before.base + before.cap)`.
        match plan_record_set_trim(&before, |at| unsafe { std::ptr::read_volatile(at as *const [u8; 16]) }) {
            RecordSetTrimPlan::Broken => {
                let n = RECORD_SET_BROKEN_SETS.fetch_add(1, Ordering::Relaxed) + 1;
                if n <= RECORD_SET_LOG_LIMIT {
                    tracing::warn!(
                        set = format_args!("{c:#x}"),
                        count = before.count,
                        used = format_args!("{:#x}", before.used),
                        cap = format_args!("{:#x}", before.cap),
                        flags = format_args!("{:#x}", before.flags),
                        "record-set guard: set near 16-bit limit has an inconsistent walk; skipping trim ({n})"
                    );
                }
                None
            }
            RecordSetTrimPlan::Trim(kill) => Some((kill, before)),
        }
    }));

    let Some((kill, before)) = (match planned {
        Ok(plan) => plan,
        Err(_) => {
            tracing::error!(
                set = format_args!("{c:#x}"),
                "record-set guard: panic while inspecting set; skipping intervention"
            );
            return;
        }
    }) else {
        return;
    };

    let (kill_addr, compact_addr) = (
        RECORD_SET_KILL.load(Ordering::Acquire),
        RECORD_SET_COMPACT.load(Ordering::Acquire),
    );
    if kill_addr == 0 || compact_addr == 0 {
        return;
    }

    // SAFETY: `kill_addr` and `compact_addr` were verified against the known image before installing.
    let (kill_fn, compact_fn) = unsafe {
        (
            std::mem::transmute::<usize, RecordSetFn>(kill_addr),
            std::mem::transmute::<usize, RecordSetFn>(compact_addr),
        )
    };
    // Call the title's own kill/compact helpers outside `catch_unwind` so no unwind crosses title frames.
    for &at in &kill {
        // SAFETY: `at` is a live record address inside this set validated by `walk_record_set`.
        unsafe { kill_fn(at) };
    }
    // SAFETY: `c` is the set being pushed on this thread.
    unsafe { compact_fn(c) };

    let verified = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: `c` remains valid on this thread after compaction.
        let after = record_set_head_from(&unsafe { std::ptr::read_volatile(c as *const [u8; 0x30]) });
        // SAFETY: `walk_record_set` bounds every read inside `[after.base, after.base + after.cap)`.
        let ok = walk_record_set(&after, |at| unsafe { std::ptr::read_volatile(at as *const [u8; 16]) }).is_some()
            && u32::from(after.used) + RECORD_SET_PUSH_BYTES <= RECORD_SET_NEAR;
        if !ok {
            RECORD_SET_AFTER_BAD.fetch_add(1, Ordering::Relaxed);
        }
        let n = RECORD_SET_INTERVENTIONS.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= RECORD_SET_LOG_LIMIT || n.is_power_of_two() || !ok {
            tracing::warn!(
                set = format_args!("{c:#x}"),
                dropped = kill.len(),
                before_count = before.count,
                before_used = format_args!("{:#x}", before.used),
                before_cap = format_args!("{:#x}", before.cap),
                before_flags = format_args!("{:#x}", before.flags),
                after_count = after.count,
                after_used = format_args!("{:#x}", after.used),
                after_cap = format_args!("{:#x}", after.cap),
                ok,
                interventions = n,
                "record-set guard: compacted before push; {}", if ok {
                    "safety margin restored"
                } else {
                    "verification failed or margin exhausted; push proceeds and capacity may wrap"
                }
            );
        }
    }));
    if verified.is_err() {
        tracing::error!(
            set = format_args!("{c:#x}"),
            "record-set guard: panic while verifying set after compact"
        );
    }
}

/// Entry hook on the title's type-`0x1a` record pusher (`rcx` = record set).
unsafe extern "C" fn record_set_pusher_entry(regs: *mut xiaohu_loader::callhook::Regs) {
    // SAFETY: `xiaohu_loader::callhook` passes a valid pointer to the saved registers.
    let c = unsafe { (*regs).rcx };
    if c == 0 || c & 7 != 0 || c >= 1 << 47 {
        return;
    }
    with_record_set_lock(c, || {
        // SAFETY: the supported pusher must supply a live set with u16 used at +0x26.
        let used = unsafe { ((c + 0x26) as *const u16).read_volatile() };
        if u32::from(used) + RECORD_SET_PUSH_BYTES > RECORD_SET_NEAR {
            // SAFETY: the same set must remain valid throughout the callback.
            unsafe { handle_near_record_set_overflow(c) };
        }
    });
}

/// Installs the 16-bit record-set overflow guard for known builds
/// (`xiaohu_game::hooks::RecordSetGuard`).
///
/// The title's `reserve/grow` computes the new capacity in 32 bits but
/// truncates it into a 16-bit `cap` field (`+0x4DA2EB0`), so once live
/// records pass `0xFFE0` bytes the capacity wraps and pushes corrupt memory
/// below the buffer. Type-`0x1a` records are never deduplicated by compaction,
/// so long sessions accumulate them until wrap. After verifying all relied-on
/// instruction sites against `base..base + image_size`, this places an entry
/// hook on the type-`0x1a` pusher that drops the oldest live records and
/// compacts the set whenever a push would cross `0xFF00` live bytes.
///
/// Call before the title runs.
pub fn record_set_guard(blake3_hex: &str, base: usize, image_size: usize) {
    const WITHOUT: &str = "long-session type-0x1a record-set 16-bit capacity wrap is not guarded";
    let Some(r) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.record_set_guard.as_ref()) else {
        tracing::warn!("hook: none for this build (record-set guard): {WITHOUT}");
        return;
    };
    // SAFETY: `base` is the mapped title image of `image_size` bytes from `LoadedImage`.
    let mismatches = unsafe { verify_image_bytes(base, image_size, r.checks) };
    if !mismatches.is_empty() {
        tracing::warn!(
            mismatches = %mismatches.join("; "),
            "hook: record-set guard byte checks failed; nothing placed ({WITHOUT})"
        );
        return;
    }
    RECORD_SET_KILL.store(base + r.kill, Ordering::Release);
    RECORD_SET_COMPACT.store(base + r.compact, Ordering::Release);
    let f = &r.pusher;
    // SAFETY: `base` is the verified mapped image matching `blake3_hex`, all relied-on
    // instruction sites matched above, `f.entry` is whole position-independent instructions
    // (9 bytes), and no title thread runs yet.
    match unsafe { xiaohu_loader::callhook::hook_entry(base + f.rva, f.entry, record_set_pusher_entry) } {
        Ok(()) => tracing::info!(
            site = format_args!("{:#x}", f.rva),
            checks = r.checks.len(),
            kill = format_args!("{:#x}", r.kill),
            compact = format_args!("{:#x}", r.compact),
            "hook: type-0x1a record-set 16-bit overflow guard placed"
        ),
        Err(e) => tracing::warn!(
            "hook: type-0x1a record-set guard at title+{:#x} not placed: {e}; {WITHOUT}",
            f.rva
        ),
    }
}

#[cfg(test)]
mod record_set_guard_tests {
    #[test]
    fn requires_explicit_opt_in() {
        assert!(!super::record_set_guard_enabled(None));
        for value in ["", "0", "true", " 1", "2"] {
            assert!(!super::record_set_guard_enabled(Some(value.as_ref())));
        }
        assert!(super::record_set_guard_enabled(Some("1".as_ref())));
    }

    #[test]
    fn second_thread_permanently_disables_intervention_for_only_that_set() {
        use super::{RECORD_SET_VISIT, with_record_set_lock};
        use std::sync::{TryLockError, mpsc};

        const SET: u64 = 0x1238;
        const COLLISION: u64 = SET + 4096 * 8;
        let mut visits = 0;
        with_record_set_lock(SET, || visits += 1);
        let (ready, waiting) = mpsc::channel();
        let mut worker = None;
        with_record_set_lock(SET, || {
            visits += 1;
            with_record_set_lock(SET, || panic!("recursive entry"));
            worker = Some(std::thread::spawn(move || {
                assert!(matches!(RECORD_SET_VISIT.try_lock(), Err(TryLockError::WouldBlock)));
                ready.send(()).unwrap();
                let mut entered = false;
                with_record_set_lock(SET, || entered = true);
                assert!(!entered);
                with_record_set_lock(SET, || panic!("second thread regained access"));
            }));
            waiting.recv().unwrap();
        });
        worker.unwrap().join().unwrap();
        assert_eq!(visits, 2);
        with_record_set_lock(SET, || panic!("original owner regained access"));
        with_record_set_lock(COLLISION, || visits += 1);
        assert_eq!(visits, 3);
    }

    #[test]
    fn nested_cross_set_push_waits_for_the_other_threads_visit() {
        use super::with_record_set_lock;
        use std::{sync::mpsc, time::Duration};

        // Distinct buckets under the old (set >> 3) % 64 scheme.
        const A: u64 = 0x3210;
        const B: u64 = 0x3218;
        let (ready, started) = mpsc::channel();
        let (resume, resumed) = mpsc::channel();
        std::thread::scope(|scope| {
            with_record_set_lock(B, || {
                scope.spawn(move || {
                    ready.send(()).unwrap();
                    with_record_set_lock(A, || {
                        with_record_set_lock(A, || panic!("same-set recursion"));
                        with_record_set_lock(B, || panic!("nested intervention"));
                        // The original B push would resume here.
                        resume.send(()).unwrap();
                    });
                });
                started.recv().unwrap();
                assert_eq!(
                    resumed.recv_timeout(Duration::from_millis(100)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                );
            });
            resumed.recv_timeout(Duration::from_secs(5)).unwrap();
        });
        with_record_set_lock(B, || panic!("shared B regained access"));
    }

    #[test]
    fn saturated_owner_slots_never_evict_or_admit_untracked_sets() {
        use super::record_set_owned;

        let address = |i: u64| 0x6000 + i * 4096 * 8;
        for i in 0..64 {
            assert!(record_set_owned(address(i)));
        }
        assert!(!record_set_owned(address(64)));
        assert!(record_set_owned(address(0)));
        assert!(!record_set_owned(address(64)));
    }

    #[test]
    fn recursive_push_also_observes_ownership() {
        use super::with_record_set_lock;

        std::thread::spawn(|| {
            with_record_set_lock(0x4560, || {
                with_record_set_lock(0x4568, || panic!("recursive entry"));
            });
        })
        .join()
        .unwrap();
        with_record_set_lock(0x4568, || panic!("missed recursive producer"));
    }

    use super::{
        RECORD_SET_KEEP, RECORD_SET_PUSH_BYTES, RETAIL_BUILD, RecordSetHead, RecordSetTrimPlan,
        oldest_live_to_kill, plan_record_set_trim, record_set_head_from, verify_image_bytes,
        walk_record_set,
    };

    fn record_set_guard() -> xiaohu_game::hooks::RecordSetGuard {
        xiaohu_game::hooks::hooks(RETAIL_BUILD)
            .and_then(|h| h.record_set_guard)
            .expect("the build's entry")
    }

    fn build_set(specs: &[(u8, u8)], cap: u16) -> (Vec<u8>, RecordSetHead) {
        let mut buf = vec![0u8; usize::from(cap)];
        let used: usize = specs.iter().map(|&(sz, _)| usize::from(sz)).sum();
        let start = usize::from(cap) - used;
        let mut pos = start;
        for &(sz, ty) in specs {
            buf[pos + 0xE] = sz;
            buf[pos + 0xF] = ty;
            pos += usize::from(sz);
        }
        let base = 0x10_0000u64;
        let head = RecordSetHead {
            base,
            count: specs.len() as u16,
            used: used as u16,
            cap,
            flags: 0x5000,
        };
        (buf, head)
    }

    fn reader(buf: &[u8], base: u64) -> impl Fn(u64) -> [u8; 16] + '_ {
        move |at| {
            let offset = (at - base) as usize;
            buf[offset..offset + 16].try_into().unwrap()
        }
    }

    #[test]
    fn retail_table_is_consistent() {
        let r = record_set_guard();
        assert_eq!(r.pusher.entry.len(), 9);
        assert!(r.pusher.rip_relative.is_empty());
        assert_eq!(r.checks.len(), 7);
        assert_eq!(r.checks[0].0, r.pusher.rva);
        assert!(r.checks[0].1.starts_with(r.pusher.entry));
        assert!(r.checks.iter().any(|&(rva, _, _)| rva == r.kill));
        assert!(r.checks.iter().any(|&(rva, _, _)| rva == r.compact));
    }

    #[test]
    fn head_from_decodes_layout_offsets() {
        let mut raw = [0u8; 0x30];
        raw[8..16].copy_from_slice(&0x1234_5678_9ABCu64.to_le_bytes());
        raw[0x24..0x26].copy_from_slice(&0x0554u16.to_le_bytes());
        raw[0x26..0x28].copy_from_slice(&0xFFD0u16.to_le_bytes());
        raw[0x28..0x2A].copy_from_slice(&0xFFE0u16.to_le_bytes());
        raw[0x2A..0x2C].copy_from_slice(&0x5000u16.to_le_bytes());
        assert_eq!(
            record_set_head_from(&raw),
            RecordSetHead {
                base: 0x1234_5678_9ABC,
                count: 0x0554,
                used: 0xFFD0,
                cap: 0xFFE0,
                flags: 0x5000,
            }
        );
    }

    #[test]
    fn walk_and_trim_drops_oldest_live_records_at_brink() {
        let specs = vec![(0x30u8, 0x1Au8); 1364];
        let (buf, head) = build_set(&specs, 0xFFE0);
        let recs = walk_record_set(&head, reader(&buf, head.base)).unwrap();
        assert_eq!(recs.len(), 1364);
        let RecordSetTrimPlan::Trim(kill) = plan_record_set_trim(&head, reader(&buf, head.base)) else {
            panic!("expected trim plan at brink");
        };
        let remaining_live = u32::from(head.used) - (kill.len() as u32) * RECORD_SET_PUSH_BYTES;
        assert!(remaining_live <= RECORD_SET_KEEP);
        assert!(remaining_live + RECORD_SET_PUSH_BYTES > RECORD_SET_KEEP);
        assert_eq!(kill[0], recs.last().unwrap().0);
        assert_eq!(kill.len() + (remaining_live / RECORD_SET_PUSH_BYTES) as usize, 1364);
        // Oldest records are removed first, leaving newest entries untouched.
        assert!(kill.windows(2).all(|w| w[0] > w[1]));
        assert!(!kill.contains(&recs[0].0));
    }

    #[test]
    fn dead_records_prevent_unnecessary_kills_and_are_skipped() {
        // Enough dead records so live bytes + 0x30 stay <= 0xFF00: compact only, kill nothing.
        let mut mostly_dead = vec![(0x30u8, 0x00u8); 100];
        mostly_dead.extend(std::iter::repeat_n((0x30u8, 0x1Au8), 1264));
        let (buf, head) = build_set(&mostly_dead, 0xFFE0);
        assert_eq!(
            plan_record_set_trim(&head, reader(&buf, head.base)),
            RecordSetTrimPlan::Trim(Vec::new())
        );

        // Mixed live/dead still over 0xFF00 live bytes: dead records are never killed.
        let mut mixed = vec![(0x30u8, 0x1Au8); 1362];
        mixed.push((0x30u8, 0x00u8));
        mixed.push((0x30u8, 0x00u8));
        let (buf, head) = build_set(&mixed, 0xFFE0);
        let recs = walk_record_set(&head, reader(&buf, head.base)).unwrap();
        let (kill, remaining) = oldest_live_to_kill(&recs, RECORD_SET_KEEP);
        assert!(remaining <= RECORD_SET_KEEP);
        let dead_oldest = recs[1363].0;
        let dead_second_oldest = recs[1362].0;
        assert!(!kill.contains(&dead_oldest));
        assert!(!kill.contains(&dead_second_oldest));
        assert_eq!(kill[0], recs[1361].0);
    }

    #[test]
    fn a_dead_heavy_set_near_capacity_is_still_compacted() {
        // `used` is at the brink but nearly every record is dead: the old
        // plan returned "dead enough" and skipped compaction, so `used`
        // stayed at the brink. The set must be compacted (with no kills).
        let mut specs = vec![(0x30u8, 0x00u8); 1360];
        specs.extend(std::iter::repeat_n((0x30u8, 0x1Au8), 4));
        let (buf, head) = build_set(&specs, 0xFFE0);
        assert!(u32::from(head.used) + RECORD_SET_PUSH_BYTES > 0xFF00);
        assert_eq!(
            plan_record_set_trim(&head, reader(&buf, head.base)),
            RecordSetTrimPlan::Trim(Vec::new())
        );
    }

    #[test]
    fn dominant_foreign_records_leave_newer_owned_records_intact() {
        let mut specs = vec![(0x30, 0x1a); 64];
        specs.extend(std::iter::repeat_n((0x30, 0x05), 1300));
        let (buf, head) = build_set(&specs, 0xFFE0);
        let recs = walk_record_set(&head, reader(&buf, head.base)).unwrap();
        // 1364 records plus one push minus 1360 slots below the margin.
        let expected = recs[59..64].iter().rev().map(|r| r.0).collect();
        assert_eq!(plan_record_set_trim(&head, reader(&buf, head.base)), RecordSetTrimPlan::Trim(expected));
    }

    #[test]
    fn unreachable_margin_still_leaves_space_for_a_push() {
        let mut specs = vec![(0x30, 0x05); 1360];
        specs.extend(std::iter::repeat_n((0x30, 0x1a), 4));
        let (buf, head) = build_set(&specs, 0xFFE0);
        let recs = walk_record_set(&head, reader(&buf, head.base)).unwrap();
        assert_eq!(
            plan_record_set_trim(&head, reader(&buf, head.base)),
            RecordSetTrimPlan::Trim(vec![recs[1363].0])
        );
    }

    #[test]
    fn a_full_foreign_set_cannot_be_made_safe_by_killing_other_types() {
        let specs = vec![(0x30, 0x05); 1364];
        let (buf, head) = build_set(&specs, 0xFFE0);
        assert_eq!(
            plan_record_set_trim(&head, reader(&buf, head.base)),
            RecordSetTrimPlan::Trim(Vec::new())
        );
        assert!(u32::from(head.used) + RECORD_SET_PUSH_BYTES > 0xFFE0);
    }

    #[test]
    fn only_type_0x1a_records_are_killed_in_a_mixed_set() {
        // Oldest half is another system's type 0x05, newest half type 0x1a.
        let mut specs = vec![(0x30u8, 0x1Au8); 682];
        specs.extend(std::iter::repeat_n((0x30u8, 0x05u8), 682));
        let (buf, head) = build_set(&specs, 0xFFE0);
        let recs = walk_record_set(&head, reader(&buf, head.base)).unwrap();
        let RecordSetTrimPlan::Trim(kill) = plan_record_set_trim(&head, reader(&buf, head.base)) else {
            panic!("expected a trim plan");
        };
        assert!(!kill.is_empty());
        for at in &kill {
            let ty = recs.iter().find(|r| r.0 == *at).unwrap().2;
            assert_eq!(ty, 0x1A, "killed a record of type {ty:#x}");
        }
        // Type 0x05 bytes count as kept, so the kill stops once the total fits.
        let (_, remaining) = oldest_live_to_kill(&recs, RECORD_SET_KEEP);
        assert!(remaining <= RECORD_SET_KEEP);
    }

    #[test]
    fn malformed_sets_are_rejected() {
        let specs = vec![(0x30u8, 0x1Au8); 10];
        let (buf, head) = build_set(&specs, 0x200);
        assert!(walk_record_set(&head, reader(&buf, head.base)).is_some());

        let mut bad = head;
        bad.cap = 0;
        assert!(walk_record_set(&bad, reader(&buf, bad.base)).is_none());

        bad = head;
        bad.used = bad.cap + 1;
        assert!(walk_record_set(&bad, reader(&buf, bad.base)).is_none());

        bad = head;
        bad.base = 0x1000;
        assert!(walk_record_set(&bad, reader(&buf, bad.base)).is_none());

        bad = head;
        bad.base = 1u64 << 47;
        assert!(walk_record_set(&bad, reader(&buf, bad.base)).is_none());

        bad = head;
        bad.count = 0x30;
        assert!(walk_record_set(&bad, reader(&buf, bad.base)).is_none());

        bad = head;
        bad.count = 9;
        assert!(walk_record_set(&bad, reader(&buf, bad.base)).is_none());

        let mut bad_size = buf.clone();
        let start = usize::from(head.cap) - usize::from(head.used);
        bad_size[start + 0x30 + 0xE] = 0x08;
        assert!(walk_record_set(&head, reader(&bad_size, head.base)).is_none());

        let mut bad_ty = buf.clone();
        bad_ty[start + 0x30 + 0xF] = 0x25;
        assert!(walk_record_set(&head, reader(&bad_ty, head.base)).is_none());

        let mut overrun = buf;
        overrun[start + 9 * 0x30 + 0xE] = 0x40;
        assert!(walk_record_set(&head, reader(&overrun, head.base)).is_none());
    }

    #[test]
    fn verify_image_bytes_checks_bounds_and_content() {
        let image = [0x41u8, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x28];
        let base = image.as_ptr() as usize;

        // SAFETY: `base..base + image.len()` is our local slice above.
        let ok = unsafe {
            verify_image_bytes(
                base,
                image.len(),
                &[(0, &image[..4], "head"), (4, &image[4..], "tail")],
            )
        };
        assert!(ok.is_empty(), "{ok:?}");

        // SAFETY: `verify_image_bytes` rejects out-of-bounds and overflow RVAs before reading.
        let errs = unsafe {
            verify_image_bytes(
                base,
                image.len(),
                &[
                    (7, &[0xEC, 0x28, 0x00], "oob"),
                    (usize::MAX, &[0x00], "overflow"),
                    (1, &[0x90, 0x56], "mismatch"),
                ],
            )
        };
        assert_eq!(errs.len(), 3);
        assert!(errs[0].contains("outside image"));
        assert!(errs[1].contains("outside image"));
        assert!(errs[2].contains("got [56, 56]"));
    }
}

/// The title's functions as they were, for the detours below, and where
/// its globals for the pager's windows are.
static RELEASE: AtomicUsize = AtomicUsize::new(0);
static RELEASE_MAP: AtomicUsize = AtomicUsize::new(0);
static VERTEX_FILLS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
static WINDOW_GLOBALS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];

/// The pager's windows as the title's globals hold them now.
fn pager_windows() -> xiaohu_hle::streamed::Windows {
    // SAFETY: the title's globals, eight bytes each, in its mapped image
    // (their addresses were stored before any detour could run).
    let read = |i: usize| unsafe { (WINDOW_GLOBALS[i].load(Ordering::Relaxed) as *const usize).read_volatile() };
    xiaohu_hle::streamed::Windows { cpu: read(0), size: read(1), gpu: read(2) }
}

/// The physical chunks of a resource map as the title lays it out: counts
/// of virtual and physical chunks at +0 and +1, chunks of 24 bytes
/// `{source, destination, size}` from +16, the physical ones after the
/// virtual ones; (destination, size) of each.
///
/// # Safety
/// `map` is a resource map the title passed to one of its functions, alive
/// for the call.
unsafe fn physical_chunks(map: *const u8) -> Vec<(usize, usize)> {
    // SAFETY: by the contract, the header and the chunks it counts.
    unsafe {
        let (virtuals, physicals) = (usize::from(map.read()), usize::from(map.add(1).read()));
        (virtuals..virtuals + physicals)
            .map(|i| {
                let chunk = map.add(16 + 24 * i).cast::<u64>();
                (chunk.add(1).read_unaligned() as usize, chunk.add(2).read_unaligned() as usize)
            })
            .collect()
    }
}

/// In place of `xmem_pager_writeback_ranges_if_unaliased_q(map)`, with the
/// layer's allocator in the pager's place (`xiaohu_gpu::pager`): the map's
/// physical chunks are final. The title's function does nothing else on a
/// console with a GPU, and with the pager's windows one it writes the
/// chunks' cache lines back, which is the console's concern and not the
/// host's. It has no result (what it leaves in the register is the window's
/// address or its loop's counter).
extern "system" fn chunks_placed(map: *const u8) {
    // SAFETY: the map the title passed, alive for this call.
    let chunks = unsafe { physical_chunks(map) };
    xiaohu_hle::streamed::placed_owned(pager_windows(), chunks);
}

/// In place of `xmem_stream_free_single_chunk_q(address, size,
/// is_physical)`: a physical chunk stops being final, then the function
/// gives it back (from then on it can be handed out again).
extern "system" fn chunk_released(address: u64, size: u64, is_physical: u64) -> u64 {
    // SAFETY: as above, three arguments.
    let original: extern "system" fn(u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(RELEASE.load(Ordering::Acquire)) };
    // A byte, in the low byte of its register.
    if is_physical & 0xff != 0 {
        xiaohu_hle::streamed::released(
            pager_windows(),
            address as usize,
            size as usize,
            xiaohu_hle::streamed::Release::Chunk,
        );
    }
    original(address, size, is_physical)
}

/// In place of `xmem_resource_map_release_q(manager, map)`: the map's
/// physical chunks that go back other than through
/// `xmem_stream_free_single_chunk_q` (under 0x801 bytes, to the tiny slab;
/// all of a map with a page count at +2) stop being final, then the
/// function releases the map.
extern "system" fn map_released(manager: usize, map: *const u8) -> u64 {
    // SAFETY: as above, two arguments.
    let original: extern "system" fn(usize, *const u8) -> u64 =
        unsafe { std::mem::transmute(RELEASE_MAP.load(Ordering::Acquire)) };
    // SAFETY: the map the title passed, alive for this call.
    let (whole, chunks) = unsafe { (map.add(2).cast::<u16>().read_unaligned() != 0, physical_chunks(map)) };
    let windows = pager_windows();
    for (address, size) in chunks {
        if address != 0 && (whole || size < 0x801) {
            xiaohu_hle::streamed::released(windows, address, size, xiaohu_hle::streamed::Release::InMap);
        }
    }
    original(manager, map)
}

/// In place of one of the three functions that write the vertices of a
/// vertex-buffer editor copy (`fn(owner, ...)`): the function itself, then
/// the bytes of the vertex buffer of the copy the owner now shows are final
/// (`xiaohu_gpu::streamed::filled`). The buffer has no resource of the API
/// (bind 9: `gbuf_wants_d3d_resource` is false), so its range is read from
/// the title's buffer object.
fn vertex_copy_filled<const N: usize>(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    // SAFETY: the function as it was; it takes at most four integer
    // arguments and its `rax` is passed back as it comes.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(VERTEX_FILLS[N].load(Ordering::Acquire)) };
    let result = original(owner, b, c, d);
    // SAFETY: the owner the title passed, alive for this call: its current
    // copy at +32 (null if none was made), the copy's vertex buffer object
    // at +32 (null if its creation failed), which the copy keeps alive.
    let (memory, len) = unsafe {
        let copy = (owner as *const u8).add(32).cast::<usize>().read_unaligned();
        let buffer = if copy == 0 { 0 } else { (copy as *const u8).add(32).cast::<usize>().read_unaligned() };
        if buffer == 0 {
            (0, 0)
        } else {
            let buffer = resource_at(buffer as *const u8);
            (buffer.memory, buffer.len)
        }
    };
    xiaohu_hle::streamed::filled(pager_windows(), memory, len);
    result
}

extern "system" fn vertex_copy_filled_0(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    vertex_copy_filled::<0>(owner, b, c, d)
}

extern "system" fn vertex_copy_filled_1(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    vertex_copy_filled::<1>(owner, b, c, d)
}

extern "system" fn vertex_copy_filled_2(owner: u64, b: u64, c: u64, d: u64) -> u64 {
    vertex_copy_filled::<2>(owner, b, c, d)
}

/// Detours the streaming pager's placement and releases of chunks in the
/// image at `base`, if it is a build we have them for: what they say makes
/// physical chunks final for the host copies (`xiaohu_gpu::streamed`).
/// Call before the title runs.
pub fn streamed_final(blake3_hex: &str, base: usize) {
    let Some(chunks) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.streamed) else {
        tracing::warn!("hook: none for this build (streamed chunks): no streamed chunk is final");
        return;
    };
    for (slot, rva) in WINDOW_GLOBALS.iter().zip([chunks.window_a, chunks.window_size, chunks.window_b]) {
        slot.store(base + rva, Ordering::Relaxed);
    }
    // The vertex copies' fills: without them a vertex copy's piece keeps
    // the bytes it had when it was made (`xiaohu_gpu::pieces::filled`).
    let fills = [
        ("gbuf_vertex_copy_fill_q", vertex_copy_filled_0 as *const () as usize),
        ("gbuf_vertex_copy_fill_from_editor_q", vertex_copy_filled_1 as *const () as usize),
        ("gbuf_vertex_copy_fill_b_q", vertex_copy_filled_2 as *const () as usize),
    ];
    for (((name, hook), f), original) in fills.into_iter().zip(&chunks.vertex_copy_fills).zip(&VERTEX_FILLS) {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (streamed chunks)", f.rva),
            Err(e) => tracing::warn!(
                "hook: {name} at title+{:#x} not placed: {e}; vertex copies it fills keep the bytes \
                 they were made with (streamed chunks)",
                f.rva
            ),
        }
    }
    // The releases first: a placement detoured without them would leave
    // ranges final after their release.
    let detours = [
        ("xmem_stream_free_single_chunk_q", &chunks.release, chunk_released as *const () as usize, &RELEASE),
        ("xmem_resource_map_release_q", &chunks.release_map, map_released as *const () as usize, &RELEASE_MAP),
    ];
    for (name, f, hook, original) in detours {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (streamed chunks)", f.rva),
            Err(e) => {
                tracing::warn!(
                    "hook: {name} at title+{:#x} not placed: {e}; no streamed chunk is final \
                     (streamed chunks)",
                    f.rva
                );
                return;
            }
        }
    }
    let f = &chunks.place;
    // SAFETY: as above; the function is replaced for good (its entry is
    // compared first).
    match unsafe { xiaohu_loader::replace(base + f.rva, f.entry, chunks_placed as *const () as usize) } {
        Ok(()) => tracing::debug!(
            "hook: xmem_pager_writeback_ranges_if_unaliased_q at title+{:#x} replaced (streamed chunks)",
            f.rva
        ),
        Err(e) => {
            tracing::warn!(
                "hook: xmem_pager_writeback_ranges_if_unaliased_q at title+{:#x} not replaced: {e}; no \
                 streamed chunk is final (streamed chunks)",
                f.rva
            );
            return;
        }
    }
}

/// Where the title keeps what the replacements of its pager read: the
/// windows' bases and size, the prereserved window and its size (offsets
/// resolved to addresses), and the functions the readback's destination
/// calls.
static PAGER_GLOBALS: std::sync::OnceLock<PagerGlobals> = std::sync::OnceLock::new();

struct PagerGlobals {
    window_a: usize,
    window_size: usize,
    window_b: usize,
    prereserved: usize,
    prereserved_size: usize,
    readback: xiaohu_game::hooks::ReadbackCalls,
    base: usize,
}

fn pager_globals() -> &'static PagerGlobals {
    PAGER_GLOBALS.get().expect("set before the replacements are placed")
}

/// In place of `xmem_pager_init(window_size, pool_size)`: the arena of the
/// layer's allocator, of the window's size (the prereserved window's, which
/// overrides the argument as in the title's code), in the title's window's
/// address range (XMem flags 0x21: from 4 GiB to 2^40), published as both
/// windows; no pool, no pool view, no queue. Beside it, by the same call,
/// the range of the pieces' addresses (`xiaohu_gpu::pieces`), of the
/// same size: reserved, never backed. 0 if the windows are set already, or
/// the arena cannot be reserved (said).
extern "system" fn pager_init(window_size: u64, _pool_size: u64) -> u64 {
    let g = pager_globals();
    // SAFETY: the title's globals, eight bytes each, in its mapped image.
    let read = |at: usize| unsafe { (at as *const u64).read_volatile() };
    if read(g.window_a) != 0 {
        return 0;
    }
    let (pre, pre_size) = (read(g.prereserved), read(g.prereserved_size));
    let size = if pre != 0 && pre_size != 0 { pre_size } else { window_size } as usize;
    const MEM_RESERVE: u32 = 0x2000;
    const PAGE_READWRITE: u32 = 4;
    let arena =
        xiaohu_hle::modules::xmem::XMemVirtualAlloc(std::ptr::null_mut(), size, MEM_RESERVE, 0x21, PAGE_READWRITE);
    if arena.is_null() {
        xiaohu_hle::pager::not_reserved(size);
        return 0;
    }
    xiaohu_hle::pager::open(arena as usize, size);
    let pieces =
        xiaohu_hle::modules::xmem::XMemVirtualAlloc(std::ptr::null_mut(), size, MEM_RESERVE, 0x21, PAGE_READWRITE);
    if pieces.is_null() {
        xiaohu_hle::pieces::not_reserved(size);
    } else {
        xiaohu_hle::pieces::open(pieces as usize, size);
    }
    // SAFETY: the title's globals, as above; no title thread reads them
    // before the init returns.
    unsafe {
        (g.window_size as *mut u64).write_volatile(size as u64);
        (g.window_b as *mut u64).write_volatile(arena as u64);
        (g.window_a as *mut u64).write_volatile(arena as u64);
    }
    1
}

/// In place of `xmem_pager_alloc_resource_map(cmds, map)`.
extern "system" fn pager_alloc_map(_cmds: usize, map: *mut u8) -> u64 {
    // SAFETY: the title's resource map, alive for the call.
    u64::from(unsafe { xiaohu_hle::pager::alloc_map(map) })
}

/// In place of `xmem_pager_free_resource_map(cmds, map)`.
extern "system" fn pager_free_map(_cmds: usize, map: *mut u8) {
    // SAFETY: as above.
    unsafe { xiaohu_hle::pager::free_map(map) }
}

/// In place of `xmem_pager_span_encode(address, size)`: no span of pool
/// pages, so every read names its destination by address.
extern "system" fn pager_span_encode(_address: u64, _size: u64) -> u64 {
    0
}

/// In place of `xmem_readback_item_alloc_dest_q(item)` (0x1409799E0, read
/// in its disassembly): it sizes the item and says where the CPU reads the
/// texture, as the title's does with three differences. The copy into a
/// block of the general heap is made whenever `tex_readback_copy_wanted_q`
/// says so (the title's test that window A is not window B is gone: the
/// card's memory is apart from the processor's here, always); the
/// texture's address is taken as it is (the title moves one in window B
/// into window A; the allocator's arena is both windows); and an item over
/// a texture the card writes reads a block of the layer's (below).
///
/// The item (`rage_tex_readback_item`): +8 its descriptor (width +8, height
/// +0xA, depth +0xC, dimension +0xE, format +0xF), +0x18 the CPU's source,
/// +0x24 the size, +0x30 the texture, +0x38 the getter, +0x40 the mip
/// (eight bytes copied), +0x48 the kind, +0x50 the copy's destination,
/// +0x58 the row pitch. The texture (`rage_gpu_resource`): +8 the count,
/// +0xC the stride (low 12 bits), +0xE the bind flags, +0x10 the memory
/// flags, +0x18 the memory, +0x20 the resource, +0x30 the attribute list,
/// +0x38 its descriptor, whose byte +0xC (+0x44) holds the flags.
extern "system" fn readback_dest(item: *mut u8) -> u64 {
    let g = pager_globals();
    let calls = &g.readback;
    let at = |rva: usize| g.base + rva;
    // SAFETY: the title's functions at their offsets in this build, with
    // the signatures read in their disassembly.
    let (substitute, blocks, bits, getter, set_getter, copy_wanted, new16, plain_size) = unsafe {
        (
            std::mem::transmute::<usize, extern "system" fn(u32) -> u32>(at(calls.substitute)),
            std::mem::transmute::<usize, extern "system" fn(u32, u32, u32) -> u32>(at(calls.blocks)),
            std::mem::transmute::<usize, extern "system" fn(u32) -> u32>(at(calls.bits)),
            std::mem::transmute::<usize, extern "system" fn(*mut u8) -> usize>(at(calls.getter)),
            std::mem::transmute::<usize, extern "system" fn(*mut u8, usize)>(at(calls.set_getter)),
            std::mem::transmute::<usize, extern "system" fn(usize, u8) -> u64>(at(calls.copy_wanted)),
            std::mem::transmute::<usize, extern "system" fn(u64) -> u64>(at(calls.new16)),
            std::mem::transmute::<usize, extern "system" fn(*mut u8) -> u32>(at(calls.plain_size)),
        )
    };
    // SAFETY: the item the title passed and its texture, alive for the call,
    // at the offsets above.
    unsafe {
        let mut format = u32::from(item.add(0xF).read());
        if (format <= 0x37 && (0x0080_0100_0010_0000u64 >> format) & 1 != 0) || format == 0x76 {
            format = substitute(format);
            item.add(0xF).write(format as u8);
        }
        let texture = item.add(0x30).cast::<*mut u8>().read_unaligned();
        // Block-compressed formats (BC1 to BC5, BC6H and BC7, and 121 to 124):
        // a row of blocks is four rows of pixels.
        let bc = (format.wrapping_sub(0x46) as u8) < 0xF
            || (format.wrapping_sub(0x5E) as u8) < 6
            || (format.wrapping_sub(0x79) as u8) < 4;
        let shift = u32::from(bc) * 2;
        let width = blocks(u32::from(item.add(8).cast::<u16>().read_unaligned()), format, 0);
        let height = blocks(u32::from(item.add(0xA).cast::<u16>().read_unaligned()), format, 0);
        // Bits times width, in bytes (per row of blocks for a compressed
        // format), on 256 bytes, at least 256.
        let row = (bits(format).wrapping_mul(width) >> ((shift ^ 3) & 31)).wrapping_add(0xFF) & 0xFFFF_FF00;
        let pitch = if row >= 0x101 { row } else { 0x100 };
        item.add(0x58).cast::<u32>().write_unaligned(pitch);
        let depth =
            if item.add(0xE).read() == 3 { u32::from(item.add(0xC).cast::<u16>().read_unaligned()) } else { 1 };
        item.add(0x24).cast::<u32>().write_unaligned(depth.wrapping_mul(height).wrapping_mul(pitch >> shift));
        item.add(0x50).cast::<u64>().write_unaligned(0);
        // A texture the card writes: the console's reader read its memory
        // in place, through a layout of the texture's. Here the item reads
        // a block of the layer's holding the item's level, rows in order at
        // the item's pitch (`crate::copyback::item_block`), through the
        // layout of the item's description (its level the first) in the
        // plain layout: swizzle mode (byte 8) 0 and flags byte 0xC without
        // 0x10, which would force a tiled mode (`tex_desc_to_d3d_desc`).
        let resource = texture.add(0x20).cast::<usize>().read_unaligned();
        if crate::copyback::card_written(resource) {
            let mut block = [0u64; 4];
            let b = block.as_mut_ptr().cast::<u8>();
            std::ptr::copy_nonoverlapping(item.add(8).cast_const(), b, 14);
            b.add(8).write(0);
            b.add(0xC).write(b.add(0xC).read() & !0x10);
            b.add(0xE).write(texture.add(0x10).read() & 3);
            b.add(0x18).cast::<u32>().write_unaligned(u32::from(texture.add(0xE).cast::<u16>().read_unaligned()));
            b.add(0x1C).write(item.add(0x48).read());
            let layout = getter(b);
            set_getter(item, layout);
            return crate::copyback::item_block(item as usize, resource, layout);
        }
        // The getter's block: the texture's descriptor (its first 14
        // bytes), the memory flags' low two bits, the item's mip (eight
        // bytes), the bind flags, the kind. The title leaves byte 15 and
        // the last three as its stack held them; here they are 0.
        let mut block = [0u64; 4];
        let b = block.as_mut_ptr().cast::<u8>();
        b.cast::<u64>().write_unaligned(texture.add(0x38).cast::<u64>().read_unaligned());
        b.add(6).cast::<u64>().write_unaligned(texture.add(0x3E).cast::<u64>().read_unaligned());
        b.add(0xE).write(texture.add(0x10).read() & 3);
        b.add(0x10).cast::<u64>().write_unaligned(item.add(0x40).cast::<u64>().read_unaligned());
        b.add(0x18).cast::<u32>().write_unaligned(u32::from(texture.add(0xE).cast::<u16>().read_unaligned()));
        b.add(0x1C).write(item.add(0x48).read());
        set_getter(item, getter(b));
        let mut memory = texture.add(0x18).cast::<u64>().read_unaligned();
        if memory == 0 {
            // The resource's GPU address (its vtable's +88).
            let resource = texture.add(0x20).cast::<*mut usize>().read_unaligned();
            let vtable = resource.read() as *const usize;
            let gpu_address: extern "system" fn(*mut usize) -> u64 = std::mem::transmute(vtable.add(11).read());
            memory = gpu_address(resource);
        }
        let bytes = u32::from(texture.add(0xC).cast::<u16>().read_unaligned() & 0xFFF)
            .wrapping_mul(texture.add(8).cast::<u32>().read_unaligned());
        if copy_wanted(texture.add(0x30).cast::<usize>().read_unaligned(), texture.add(0x44).read()) != 0 {
            memory = new16(u64::from(bytes));
            item.add(0x50).cast::<u64>().write_unaligned(memory);
        }
        item.add(0x18).cast::<u64>().write_unaligned(memory);
        let size = if bytes != 0 { bytes } else { plain_size(item.add(8)) };
        item.add(0x24).cast::<u32>().write_unaligned(size);
        u64::from(size)
    }
}

/// Replaces the streaming pager's entry points in the image at `base` with
/// the layer's allocator (`xiaohu_gpu::pager`). All or none: every entry
/// is compared before the first is written. The layer serves streamed
/// memory only through the allocator, so a build with no table, or an
/// image whose entries are not the code the table names, is an error that
/// stops the run. Call before the title runs, and before
/// [`streamed_final`], which follows it.
/// `budget`: the pool budget the launch asked for in the title's place, in
/// bytes (`xiaohu_gpu::pager`, `lower_budget`).
pub fn stream_pager(blake3_hex: &str, base: usize, budget: Option<u64>) -> Result<(), String> {
    let Some(p) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.stream_pager) else {
        return Err("no table of the streaming pager's entry points for this build (stream pager): the layer serves \
                    streamed memory only through its allocator in the pager's place"
            .into());
    };
    let replacements = [
        ("xmem_pager_init", p.init, pager_init as *const () as usize),
        ("xmem_pager_alloc_resource_map", p.alloc_map, pager_alloc_map as *const () as usize),
        ("xmem_pager_free_resource_map", p.free_map, pager_free_map as *const () as usize),
        ("xmem_pager_span_encode", p.span_encode, pager_span_encode as *const () as usize),
        ("xmem_readback_item_alloc_dest_q", p.readback_dest, readback_dest as *const () as usize),
    ];
    // SAFETY: the image is mapped at `base`; each entry's bytes are read.
    let differs = replacements
        .iter()
        .find(|(_, f, _)| unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } != f.entry);
    if let Some((name, f, _)) = differs {
        return Err(format!(
            "{name} at title+{:#x} is not the code the table names (stream pager): the layer serves streamed memory \
             only through its allocator in the pager's place",
            f.rva
        ));
    }
    let _ = PAGER_GLOBALS.set(PagerGlobals {
        window_a: base + p.window_a,
        window_size: base + p.window_size,
        window_b: base + p.window_b,
        prereserved: base + p.prereserved,
        prereserved_size: base + p.prereserved_size,
        readback: p.readback_calls,
        base,
    });
    xiaohu_hle::pager::install(
        xiaohu_hle::pager::Title {
            lock: base + p.lock,
            lock_fn: base + p.lock_fn,
            unlock_fn: base + p.unlock_fn,
            used: base + p.used,
            budget: base + p.budget,
            starved: base + p.starved,
            peak: base + p.peak,
            categories: base + p.categories,
            pause: base + p.pause,
        },
        xiaohu_hle::modules::dstorage::destination_in_flight,
        budget,
    );
    for (name, f, hook) in replacements {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, its entries compared above, and no title code runs yet.
        match unsafe { xiaohu_loader::replace(base + f.rva, f.entry, hook) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} replaced (stream pager)", f.rva),
            // With some replaced and not all, hand-outs and releases would
            // go to two allocators.
            Err(e) => panic!("{name} at title+{:#x} not replaced after its entry was compared: {e}; the pager would be \
                              half replaced", f.rva),
        }
    }
    Ok(())
}

/// The title's function that calls a render phase, as it was; the offset
/// of the phase's number in its record; and for each number the names of
/// its zone on the card's rows and of its zone on the recording thread.
static PHASE_INVOKE: AtomicUsize = AtomicUsize::new(0);
static PHASE_ID: AtomicUsize = AtomicUsize::new(0);
static PHASE_NAMES: std::sync::OnceLock<Vec<(&'static str, &'static str)>> = std::sync::OnceLock::new();

/// In place of the title's call of a render phase: the same call, with the
/// phase named to the layer for as long as it records
/// (`xiaohu_hle::cardzones::title_records`, `xiaohu_hle::overlap::phase`), and a zone on this thread.
extern "system" fn phase_invoke(phase: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(PHASE_INVOKE.load(Ordering::Acquire)) };
    // SAFETY: the title's record of the phase, which it is about to read.
    let id = unsafe { ((phase + PHASE_ID.load(Ordering::Relaxed)) as *const u32).read_unaligned() };
    let names = PHASE_NAMES.get().and_then(|names| names.get(id as usize)).copied();
    let _zone = xiaohu_tracy::Zone::named(names.map_or("title records a phase", |n| n.1));
    let before = xiaohu_hle::cardzones::title_records(names.map(|n| n.0));
    let phase_before = xiaohu_hle::overlap::phase(Some(id));
    let deferred = xiaohu_gpu::list::phase_begins(id);
    let result = original(phase);
    xiaohu_gpu::list::phase_ends(deferred);
    xiaohu_hle::overlap::phase(phase_before);
    xiaohu_hle::cardzones::title_records(before);
    result
}

/// In a build that is a profiler's client, when `XIAOHU_CARD_TIMES=1` sums
/// GPU time by render phase, when `XIAOHU_THIN_LISTS` names phases whose lists
/// our threads translate, or when `XIAOHU_DISPATCH_OVERLAP` (`skinning`, or `all`,
/// which a card without known Xe2 identity takes as that) asks for one phase's
/// dispatches (`xiaohu_hle::overlap`): detours the title's call of a render phase in
/// the image at `base`, if it is a build we have it for, so the zones of
/// the card's time are grouped by the phase whose work they are. Also when
/// `XIAOHU_VIS_AUDIT` counts the phases' draws, or `XIAOHU_BRAIN_PARTS` names
/// `unseen`, which knows draws by their phase. Call before the title runs.
pub fn render_phases(blake3_hex: &str, base: usize) {
    if !xiaohu_hle::cardzones::on()
        && !xiaohu_gpu::list::deferred_by_phase()
        && !xiaohu_gpu::vis_audit::configured()
        && !xiaohu_hle::overlap::wants_phases()
        && !xiaohu_gpu::unseen::configured()
    {
        return;
    }
    const WITHOUT: &str = "the zones of the card's time are not grouped by the title's phases, no list is \
                           translated later by phase (XIAOHU_THIN_LISTS=lighting), and XIAOHU_DISPATCH_OVERLAP=skinning finds none";
    let Some(phases) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.render_phases) else {
        tracing::warn!("hook: none for this build (render phases): {WITHOUT}");
        return;
    };
    PHASE_ID.store(phases.id, Ordering::Relaxed);
    let _ = PHASE_NAMES.set(
        (0..256u32)
            .map(|id| -> (&'static str, &'static str) {
                let text = match phases.names.iter().find(|(n, _)| *n == id) {
                    Some((_, name)) => format!("phase {id}: {name}"),
                    None => format!("phase {id}"),
                };
                let recorded = format!("title records {text}");
                (Box::leak(text.into_boxed_str()), Box::leak(recorded.into_boxed_str()))
            })
            .collect(),
    );
    let f = phases.invoke;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, phase_invoke as *const () as usize, &PHASE_INVOKE) } {
        Ok(()) => tracing::debug!("hook: frame_render_phase_invoke at title+{:#x} (render phases)", f.rva),
        Err(e) => tracing::warn!("hook: frame_render_phase_invoke at title+{:#x} not placed: {e}; {WITHOUT} (render phases)", f.rva),
    }
}

/// `frame_render_phases_create` as it was.
static PHASES_CREATE: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_render_phases_create()`: opens world-load pipeline
/// retention (`make::render_phases_begin`), runs the function (which ends
/// with the title's own wait for all its pipeline jobs), then holds for
/// the host pipelines of what it created
/// (`xiaohu_gpu::pipeline`, `make::wait_until_all_made`).
extern "system" fn phases_created() -> u64 {
    xiaohu_hle::modules::d3d12x::render_phases_begin();
    // SAFETY: the function as it was; it takes no argument.
    let original: extern "system" fn() -> u64 = unsafe { std::mem::transmute(PHASES_CREATE.load(Ordering::Acquire)) };
    let result = original();
    xiaohu_hle::modules::d3d12x::wait_until_all_made();
    result
}

/// Detours the routine that builds the title's render phases in the image
/// at `base`, if it is a build we have it for: the title then waits there
/// for the host pipelines too, and its world does not start before they
/// are made. Call before the title runs.
pub fn render_phases_create(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "a first run's world starts while its pipelines are still being made";
    let Some(f) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.render_phases_create) else {
        tracing::warn!("hook: none for this build (frame_render_phases_create): {WITHOUT}");
        return;
    };
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, phases_created as *const () as usize, &PHASES_CREATE) } {
        Ok(()) => {
            xiaohu_hle::modules::d3d12x::render_phases_hooked();
            tracing::debug!("hook: frame_render_phases_create at title+{:#x} (held until every pipeline is made)", f.rva)
        }
        Err(e) => tracing::warn!("hook: frame_render_phases_create at title+{:#x} not placed: {e}; {WITHOUT}", f.rva),
    }
}

/// `frame_game_state_ingame_tick_q` as it was.
static INGAME_TICK: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_game_state_ingame_tick_q(state)`: the function,
/// between the driver's sleep with the start of a frame's simulation and
/// that simulation's end (`xiaohu_gpu::reflex`).
extern "system" fn ingame_ticking<const MOD_EVENTS: bool>(state: usize) -> usize {
    use xiaohu_hle::modules::placement::{CriticalFrameRole, hint_critical_frame_role};
    xiaohu_core::threads::promote_critical_thread(xiaohu_core::threads::CriticalTier::FrameCore);
    hint_critical_frame_role(CriticalFrameRole::Simulation);
    // SAFETY: the function as it was; its caller passes the state alone.
    let original: extern "system" fn(usize) -> usize = unsafe { std::mem::transmute(INGAME_TICK.load(Ordering::Acquire)) };
    xiaohu_hle::reflex::tick_begin();
    xiaohu_hle::antilag2::tick_begin();
    xiaohu_hle::xell::tick_begin();
    #[cfg(windows)]
    let update = if MOD_EVENTS && xiaohu_core::mod_api::GAME_UPDATE.active() {
        let epoch = crate::mod_api::xiaohu_local_recording_epoch_v1();
        (epoch != 0).then(|| (epoch, xiaohu_core::mod_api::begin_game_update()))
    } else {
        None
    };
    let result = original(state);
    xiaohu_hle::xell::tick_end();
    xiaohu_hle::reflex::tick_end();
    #[cfg(windows)]
    if MOD_EVENTS && let Some((epoch, id)) = update
        && crate::mod_api::xiaohu_local_recording_epoch_v1() == epoch
    {
        xiaohu_core::mod_api::end_game_update(id);
    }
    result
}

/// `frame_post_frame_token` as it was.
static POST_FRAME_TOKEN: AtomicUsize = AtomicUsize::new(0);
/// Whether the opt-in `XIAOHU_RT_SHADOW_PRODUCT=1` hooks were installed.
static RT_SHADOW_PRODUCT_INSTALLED: AtomicBool = AtomicBool::new(false);

/// In place of `frame_post_frame_token(token)`, which the render thread
/// calls as it begins a frame: the frame takes its number
/// (`xiaohu_gpu::reflex`), a change of upscaler not yet taken asks for the
/// title's frame reset (`xiaohu_gpu::dlss` `render_frame_begins`), the
/// what is known of the moment is settled for the frame
/// (`xiaohu_hle::moment_feed`), the frame is counted (`xiaohu_gpu::turns`,
/// which goes by that), then the function, which posts the item the submit thread runs.
extern "system" fn frame_token_posting(token: u64) -> u64 {
    use xiaohu_hle::modules::placement::{CriticalFrameRole, hint_critical_frame_role};
    xiaohu_core::threads::promote_critical_thread(xiaohu_core::threads::CriticalTier::FrameCore);
    hint_critical_frame_role(CriticalFrameRole::Render);
    // SAFETY: the function as it was.
    let original: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(POST_FRAME_TOKEN.load(Ordering::Acquire)) };
    xiaohu_hle::reflex::frame_posted(token);
    xiaohu_hle::xell::frame_posted(token);
    xiaohu_hle::dlss::render_frame_begins();
    xiaohu_hle::moment_feed::render_frame_begins(cameras_at_begin);
    xiaohu_gpu::turns::frame_begins();
    xiaohu_gpu::vis_audit::frame_begins();
    if RT_SHADOW_PRODUCT_INSTALLED.load(Ordering::Relaxed) {
        xiaohu_game::rt_local_shadows::on_render_frame_begin();
    }
    original(token)
}

/// Detours the title's in-game tick and its render thread's posting of a
/// frame's token item in the image at `base`, if it is a build we have them
/// for: the driver's low latency mode then decides when a frame's
/// simulation starts, the frame's number goes with it to its present, and
/// the render thread's frame begin is where the upscaler asks for a frame reset
/// (the third place, the frame heaps' flip, is a heap event's hook). Call
/// before the title runs.
pub fn reflex(blake3_hex: &str, base: usize) -> bool {
    let mut tick_ready = false;
    let tick: extern "system" fn(usize) -> usize = if *xiaohu_core::mod_api::ENABLED {
        ingame_ticking::<true>
    } else {
        ingame_ticking::<false>
    };
    let hooks = xiaohu_game::hooks::hooks(blake3_hex);
    const NO_TICK: &str = "Reflex's markers have no simulation and its sleep is not called";
    const NO_POST: &str = "no present carries its tick's frame number, and a change of upscaler waits for the next start";
    let places = [
        ("frame_game_state_ingame_tick_q", hooks.and_then(|h| h.ingame_tick), tick as *const () as usize, &INGAME_TICK, NO_TICK),
        ("frame_post_frame_token", hooks.and_then(|h| h.post_frame_token), frame_token_posting as *const () as usize, &POST_FRAME_TOKEN, NO_POST),
    ];
    for (name, function, replacement, original, without) in places {
        let Some(f) = function else {
            tracing::warn!("hook: none for this build ({name}): {without}");
            continue;
        };
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, replacement, original) } {
            Ok(()) => {
                tracing::debug!("hook: {name} at title+{:#x} (Reflex)", f.rva);
                if std::ptr::eq(original, &INGAME_TICK) { tick_ready = true; }
                if std::ptr::eq(original, &POST_FRAME_TOKEN) {
                    xiaohu_hle::dlss::render_thread_hooked();
                }
            }
            Err(e) => tracing::warn!("hook: {name} at title+{:#x} not placed: {e}; {without}", f.rva),
        }
    }
    tick_ready
}

/// The two functions that bind a global block's shared table, as they
/// were; where the title's byte per block is and how many blocks there are;
/// the lock one thread holds while a block's table is rewritten; first
/// binds that took the lock, and those of them that found another thread
/// holding it.
static GLOBAL_TABLE_BINDS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static GLOBAL_TABLE_WRITTEN: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static GLOBAL_TABLE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static GLOBAL_TABLE_COUNTS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

#[repr(align(128))]
struct PaddedBlockLock(std::sync::Mutex<()>);

/// Per-block locks for `global_table_bound` (`XIAOHU_GLOBAL_TABLE_PER_BLOCK_LOCK`).
/// Covers up to 127 independent blocks with zero false sharing plus slot 127
/// for any overflow index (the title has 62 global shader blocks).
const GLOBAL_TABLE_LOCK_SLOTS: usize = 128;
static GLOBAL_TABLE_BLOCK_LOCKS: [PaddedBlockLock; GLOBAL_TABLE_LOCK_SLOTS] =
    [const { PaddedBlockLock(std::sync::Mutex::new(())) }; GLOBAL_TABLE_LOCK_SLOTS];

fn global_table_per_block_lock_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var_os("XIAOHU_GLOBAL_TABLE_PER_BLOCK_LOCK")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("VICTORY_GLOBAL_TABLE_PER_BLOCK_LOCK").filter(|v| !v.is_empty()));
        let on = raw.as_deref().and_then(|v| v.to_str()).map(str::trim).is_none_or(|v| {
            v != "0"
                && !v.eq_ignore_ascii_case("off")
                && !v.eq_ignore_ascii_case("false")
                && !v.eq_ignore_ascii_case("no")
        });
        tracing::info!(
            on,
            "perf: per-block lock and double-check in global_table_bound (XIAOHU_GLOBAL_TABLE_PER_BLOCK_LOCK)"
        );
        on
    })
}

thread_local! {
    /// This thread is inside a bind that holds the legacy global lock (a block's
    /// setter may bind another block).
    static GLOBAL_TABLE_INSIDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Bitmask of per-block locks (`0..128`) currently held by this thread.
    static GLOBAL_TABLE_HELD_MASK: std::cell::Cell<u128> = const { std::cell::Cell::new(0) };
}

#[inline(always)]
fn global_table_is_written(index: usize) -> bool {
    index < GLOBAL_TABLE_WRITTEN[1].load(Ordering::Relaxed)
        // SAFETY: the title's array of a byte per block, in its image.
        && unsafe { ((GLOBAL_TABLE_WRITTEN[0].load(Ordering::Relaxed) + index) as *const u8).read_volatile() } & 1 != 0
}

#[inline]
fn global_table_bound_per_block<R>(
    index: usize,
    is_written: impl Fn(usize) -> bool,
    run_original: impl FnOnce() -> R,
) -> R {
    if is_written(index) {
        return run_original();
    }
    let slot = index.min(GLOBAL_TABLE_LOCK_SLOTS - 1);
    let bit = 1u128 << slot;
    let held_mask = GLOBAL_TABLE_HELD_MASK.get();
    if held_mask & bit != 0 {
        return run_original();
    }
    let lock = &GLOBAL_TABLE_BLOCK_LOCKS[slot].0;
    let guard = match lock.try_lock() {
        Ok(g) => Some(g),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => {
            if held_mask == 0 {
                let waited = GLOBAL_TABLE_COUNTS[1].fetch_add(1, Ordering::Relaxed) + 1;
                if waited.is_power_of_two() {
                    tracing::debug!(
                        "global tables: a frame's first bind found another thread in block {index} {waited} times so \
                         far, of {} first binds",
                        GLOBAL_TABLE_COUNTS[0].load(Ordering::Relaxed) + 1
                    );
                }
                Some(lock.lock().unwrap_or_else(|e| e.into_inner()))
            } else {
                // Nested bind while holding another block lock: strict ascending
                // order guarantees zero AB-BA deadlock; descending contended
                // slots do a bounded yield wait for `written` or `try_lock`.
                let highest_held = (127 - held_mask.leading_zeros()) as usize;
                if slot > highest_held {
                    Some(lock.lock().unwrap_or_else(|e| e.into_inner()))
                } else {
                    let mut acquired = None;
                    for _ in 0..64 {
                        if is_written(index) {
                            return run_original();
                        }
                        match lock.try_lock() {
                            Ok(g) => {
                                acquired = Some(g);
                                break;
                            }
                            Err(std::sync::TryLockError::Poisoned(e)) => {
                                acquired = Some(e.into_inner());
                                break;
                            }
                            Err(std::sync::TryLockError::WouldBlock) => std::thread::yield_now(),
                        }
                    }
                    acquired
                }
            }
        }
    };
    // Double-check after acquiring the per-block lock: if the previous holder
    // just finished rewriting `block` and set `written[index] = 1`, release the
    // lock immediately before running the bind-only `original()` call so waiting
    // recording threads do not form a convoy.
    if is_written(index) {
        drop(guard);
        return run_original();
    }
    GLOBAL_TABLE_COUNTS[0].fetch_add(1, Ordering::Relaxed);
    struct MaskGuard(u128);
    impl Drop for MaskGuard {
        fn drop(&mut self) {
            GLOBAL_TABLE_HELD_MASK.set(self.0);
        }
    }
    let _mask_guard = MaskGuard(held_mask);
    if guard.is_some() {
        GLOBAL_TABLE_HELD_MASK.set(held_mask | bit);
    }
    let result = run_original();
    drop(_mask_guard);
    drop(guard);
    result
}

/// In place of `desc_global_table_bind_gfx_q(context, block)` and
/// `desc_global_table_bind_compute_q(context, block)`: the function, with
/// one thread at a time in it while the block's byte says its table is not
/// written this frame. The first thread rewrites the table and sets the
/// byte; the others wait, find the byte set and bind the address alone, so
/// no thread rewrites a table that another already records draws from
/// (`xiaohu_game::hooks::GlobalTables`). A bind that finds the byte set
/// takes no lock: the byte is set after the last entry is written.
///
/// The title takes no lock here: two threads that find the byte clear both
/// rewrite the table, and a rewrite first writes the entry of the render
/// slot's state as the null view and then puts a view of a fresh copy
/// there. The console's card reads the entries when the lists run, after
/// every rewrite; the layer reads them as each draw is recorded
/// (`xiaohu_gpu` `table_lists`), where a draw on one thread met another
/// thread's rewrite and read that entry as null for one frame.
fn global_table_bound<const N: usize>(context: u64, block: u64) -> u64 {
    // SAFETY: the function as it was, two integer arguments.
    let original: extern "system" fn(u64, u64) -> u64 =
        unsafe { std::mem::transmute(GLOBAL_TABLE_BINDS[N].load(Ordering::Acquire)) };
    let index = block as u32 as usize;
    if global_table_per_block_lock_on() {
        return global_table_bound_per_block(index, global_table_is_written, || original(context, block));
    }
    let written = global_table_is_written(index);
    if written || GLOBAL_TABLE_INSIDE.get() {
        return original(context, block);
    }
    let held = match GLOBAL_TABLE_LOCK.try_lock() {
        Ok(held) => held,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let waited = GLOBAL_TABLE_COUNTS[1].fetch_add(1, Ordering::Relaxed) + 1;
            if waited.is_power_of_two() {
                tracing::debug!(
                    "global tables: a frame's first bind found another thread in one {waited} times so far, of {} \
                     first binds",
                    GLOBAL_TABLE_COUNTS[0].load(Ordering::Relaxed) + 1
                );
            }
            GLOBAL_TABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
        }
    };
    GLOBAL_TABLE_COUNTS[0].fetch_add(1, Ordering::Relaxed);
    GLOBAL_TABLE_INSIDE.set(true);
    let result = original(context, block);
    GLOBAL_TABLE_INSIDE.set(false);
    drop(held);
    result
}

extern "system" fn global_table_bound_gfx(context: u64, block: u64) -> u64 {
    global_table_bound::<0>(context, block)
}

extern "system" fn global_table_bound_compute(context: u64, block: u64) -> u64 {
    global_table_bound::<1>(context, block)
}

/// `global_table_bound` while lighting and water record in parts: the parts of a
/// phase also make a frame's first binds in the title's order. A setter may bind
/// another block, so a thread that already holds a block never waits here.
extern "system" fn global_table_ordered<const N: usize>(context: u64, block: u64) -> u64 {
    let index = block as u32 as usize;
    if GLOBAL_TABLE_INSIDE.get() || GLOBAL_TABLE_HELD_MASK.get() != 0 {
        let was_written = global_table_is_written(index);
        let result = global_table_bound::<N>(context, block);
        if !was_written {
            crate::subrender::view_table_written(index);
        }
        return result;
    }
    crate::subrender::bind_in_order(index, global_table_is_written, || {
        global_table_bound::<N>(context, block)
    })
}

/// Detours the two functions that bind a global block's shared table in
/// the image at `base`, if it is a build we have them for, so that one
/// thread rewrites a block's table in a frame and no other thread records
/// from it meanwhile. Call before the title runs.
pub fn global_tables(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "threads that record may rewrite a shared table of views while another reads it";
    let Some(tables) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.global_tables) else {
        tracing::warn!("hook: none for this build (global tables): {WITHOUT}");
        return;
    };
    GLOBAL_TABLE_WRITTEN[0].store(base + tables.written, Ordering::Relaxed);
    GLOBAL_TABLE_WRITTEN[1].store(tables.blocks, Ordering::Relaxed);
    // Chosen here, so that recording without parts runs none of the ordering.
    let binds = if crate::subrender::split_recording() {
        [
            ("desc_global_table_bind_gfx_q", global_table_ordered::<0> as *const () as usize),
            ("desc_global_table_bind_compute_q", global_table_ordered::<1> as *const () as usize),
        ]
    } else {
        [
            ("desc_global_table_bind_gfx_q", global_table_bound_gfx as *const () as usize),
            ("desc_global_table_bind_compute_q", global_table_bound_compute as *const () as usize),
        ]
    };
    for (((name, hook), f), original) in binds.into_iter().zip(&tables.binds).zip(&GLOBAL_TABLE_BINDS) {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (global tables)", f.rva),
            Err(e) => tracing::warn!("hook: {name} at title+{:#x} not placed: {e}; {WITHOUT} (global tables)", f.rva),
        }
    }
}

/// Original `frame_linear_pools_init` (`+0x0cc8170`) and
/// `loading_screen_overlay_flush` (`+0x0122190`) when `XIAOHU_BOOT_POOL_GUARD=1`.
static BOOT_POOLS_INIT_ORIG: AtomicUsize = AtomicUsize::new(0);
static BOOT_OVERLAY_FLUSH_ORIG: AtomicUsize = AtomicUsize::new(0);
static BOOT_POOLS_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static BOOT_POOL_GUARD_DEFERRED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn parse_boot_pool_guard(raw: Option<&std::ffi::OsStr>) -> bool {
    !raw.and_then(|v| v.to_str()).map(str::trim).is_some_and(|v| {
        ["0", "false", "off", "no"].iter().any(|off| v.eq_ignore_ascii_case(off))
    })
}

fn boot_pool_guard_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var_os("XIAOHU_BOOT_POOL_GUARD")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("VICTORY_BOOT_POOL_GUARD").filter(|v| !v.is_empty()));
        let on = parse_boot_pool_guard(raw.as_deref());
        tracing::info!(
            on,
            "stability: defer loading-screen overlay flush until frame linear pools initialize (XIAOHU_BOOT_POOL_GUARD)"
        );
        on
    })
}

#[inline]
fn boot_overlay_flush_dispatch(
    bind_gfx: u8,
    ready: &std::sync::atomic::AtomicBool,
    deferred: &std::sync::atomic::AtomicU64,
    run_original: impl FnOnce() -> u64,
) -> u64 {
    if (bind_gfx & 1) != 0 && !ready.load(Ordering::Acquire) {
        let count = deferred.fetch_add(1, Ordering::Relaxed) + 1;
        if count == 1 {
            tracing::info!(
                "boot pool guard: deferred loading-screen overlay flush before frame linear pools initialized"
            );
        }
        return 0;
    }
    run_original()
}

extern "system" fn boot_pools_init_hook(params: u64, arg2: u64, arg3: u64) -> u64 {
    // SAFETY: original `frame_linear_pools_init(params, arg2, arg3)`, three integer arguments.
    let original: extern "system" fn(u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(BOOT_POOLS_INIT_ORIG.load(Ordering::Acquire)) };
    let result = original(params, arg2, arg3);
    BOOT_POOLS_READY.store(true, Ordering::Release);
    let deferred = BOOT_POOL_GUARD_DEFERRED.load(Ordering::Relaxed);
    if deferred > 0 {
        tracing::info!(
            deferred,
            "boot pool guard: frame linear pools initialized; loading-screen overlay flush unblocked"
        );
    }
    result
}

extern "system" fn boot_overlay_flush_hook(obj: u64, bind_gfx: u64) -> u64 {
    // SAFETY: original `loading_screen_overlay_flush(obj, bind_gfx)`, two integer arguments.
    let original: extern "system" fn(u64, u64) -> u64 =
        unsafe { std::mem::transmute(BOOT_OVERLAY_FLUSH_ORIG.load(Ordering::Acquire)) };
    boot_overlay_flush_dispatch(
        bind_gfx as u8,
        &BOOT_POOLS_READY,
        &BOOT_POOL_GUARD_DEFERRED,
        || original(obj, bind_gfx),
    )
}

/// Boot-order guard (on; `XIAOHU_BOOT_POOL_GUARD=0` leaves it out): defers
/// the loading-screen render thread's `loading_screen_overlay_flush(obj, 1)`
/// call (`+0x0122190`) until `frame_linear_pools_init` (`+0x0cc8170`) has
/// returned, preventing the `+0x031f50` `int3` crash when CPU oversubscription
/// widens the window between boot task `0x36cc186c` publishing `[+0x9aae570]`
/// and boot task `0x3e459916` initializing `[+0x77ae340]`. Without it 7 of
/// 258 starts of the last versions ended there within 10 seconds.
pub fn boot_pool_guard(blake3_hex: &str, base: usize) {
    if !boot_pool_guard_enabled() {
        return;
    }
    let Some(guard) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.boot_pool_guard) else {
        tracing::warn!("hook: none for this build (boot pool guard)");
        return;
    };
    BOOT_POOLS_READY.store(false, Ordering::Relaxed);
    BOOT_POOL_GUARD_DEFERRED.store(0, Ordering::Relaxed);
    // Place `pools_init` first so `overlay_flush` can never be guarded without
    // the signal that unblocks it.
    // SAFETY: exact retail image verified by hash and displaced entry bytes, before title threads run.
    let init_res = unsafe {
        xiaohu_loader::detour(
            base + guard.pools_init.rva,
            guard.pools_init.entry,
            guard.pools_init.rip_relative,
            boot_pools_init_hook as *const () as usize,
            &BOOT_POOLS_INIT_ORIG,
        )
    };
    if let Err(e) = init_res {
        tracing::warn!(
            "hook: frame_linear_pools_init at title+{:#x} not placed: {e} (boot pool guard disabled)",
            guard.pools_init.rva
        );
        return;
    }
    // SAFETY: exact retail image verified by hash and displaced entry bytes, before title threads run.
    let flush_res = unsafe {
        xiaohu_loader::detour(
            base + guard.overlay_flush.rva,
            guard.overlay_flush.entry,
            guard.overlay_flush.rip_relative,
            boot_overlay_flush_hook as *const () as usize,
            &BOOT_OVERLAY_FLUSH_ORIG,
        )
    };
    match flush_res {
        Ok(()) => tracing::info!(
            "hook: boot pool guard placed at pools_init=title+{:#x}, overlay_flush=title+{:#x}",
            guard.pools_init.rva,
            guard.overlay_flush.rva
        ),
        Err(e) => tracing::warn!(
            "hook: loading_screen_overlay_flush at title+{:#x} not placed: {e} (boot pool guard inactive)",
            guard.overlay_flush.rva
        ),
    }
}

/// The two fill functions as they were (graphics, async compute).
static TABLE_FILLS: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

/// In place of a descriptor table fill `fn(binding block, layout, table)`:
/// the function fills the table, then the layer is told the table and its
/// layout, for the bind that follows on this thread
/// (`xiaohu_gpu::tablefill`).
fn table_filled<const N: usize>(block: u64, layout: u64, table: u64) -> u64 {
    // SAFETY: the function as it was, three integer arguments; it returns
    // nothing, and `rax` is passed back as it comes.
    let original: extern "system" fn(u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(TABLE_FILLS[N].load(Ordering::Acquire)) };
    let result = original(block, layout, table);
    xiaohu_hle::tablefill::filled(table, layout);
    result
}

extern "system" fn table_filled_gfx(block: u64, layout: u64, table: u64) -> u64 {
    table_filled::<0>(block, layout, table)
}

extern "system" fn table_filled_compute(block: u64, layout: u64, table: u64) -> u64 {
    table_filled::<1>(block, layout, table)
}

/// Detours the two functions that fill a transient descriptor table in the
/// image at `base`, and places the title's array of persistent tables, so
/// that the layer is told what each table a draw binds holds. Without them
/// (another build, or a detour not placed) no transient table is described
/// and every draw or dispatch that reads one is dropped: the layer has no
/// other way to a table's contents. Call before the title runs.
pub fn descriptor_tables(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "every draw or dispatch that reads a transient descriptor table is dropped";
    let Some(tables) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.descriptor_tables) else {
        tracing::error!("hook: none for this build (descriptor table fills): {WITHOUT}");
        return;
    };
    xiaohu_hle::tablefill::persistent_tables(
        base + tables.objects,
        tables.count,
        base + tables.made,
        tables.layout_at,
        tables.table_at,
    );
    let fills = [
        ("descriptor_table_fill", table_filled_gfx as *const () as usize),
        ("cctx_descriptor_table_fill_impl", table_filled_compute as *const () as usize),
    ];
    for (((name, hook), f), original) in fills.into_iter().zip(&tables.fills).zip(&TABLE_FILLS) {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (descriptor tables)", f.rva),
            Err(e) => tracing::error!("hook: {name} at title+{:#x} not placed: {e}; {WITHOUT}", f.rva),
        }
    }
}

/// The title's functions as they were, for the write-combined heap's
/// detours below.
#[cfg(feature = "diagnostics")]
static RING_LOCK: AtomicUsize = AtomicUsize::new(0);
static TEX_UNLOCK: AtomicUsize = AtomicUsize::new(0);
static RELEASE_PARTS: AtomicUsize = AtomicUsize::new(0);
static RING_FILL: AtomicUsize = AtomicUsize::new(0);
static BUFFER_RELEASE: AtomicUsize = AtomicUsize::new(0);
/// The functions that make rings whose members are taken, as they were.
static TAKEN_RINGS: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
/// The functions that make rings whose members are buffer objects, as they
/// were.
static OBJECT_RINGS: [AtomicUsize; 1] = [const { AtomicUsize::new(0) }; 1];
/// The open-lock diagnostic's rings: where their globals are, and their
/// offsets in the image (their names).
#[cfg(feature = "diagnostics")]
static WATCHED_RINGS: [(AtomicUsize, AtomicUsize); 2] = [const { (AtomicUsize::new(0), AtomicUsize::new(0)) }; 2];

/// A title buffer's fields the write-combined heap's events need, as
/// `xiaohu_game::hooks::WcHeapWrites` lays them out, and its bind flags
/// (+0xE, two bytes) for the diagnostics.
///
/// # Safety
/// `resource` is a resource object the title passed to one of its
/// functions, alive for the call.
pub(crate) unsafe fn resource_at(resource: *const u8) -> xiaohu_hle::wcheap::Resource {
    // SAFETY: by the contract, the object's header.
    unsafe {
        let count = resource.add(8).cast::<u32>().read_unaligned() as usize;
        let stride = (resource.add(0xC).cast::<u16>().read_unaligned() & 0xFFF) as usize;
        xiaohu_hle::wcheap::Resource {
            mem_flags: resource.add(0x10).cast::<u16>().read_unaligned(),
            bind: resource.add(0xE).cast::<u16>().read_unaligned(),
            memory: resource.add(0x18).cast::<u64>().read_unaligned() as usize,
            len: count * stride,
        }
    }
}

/// A title lock as it is now (`rage_tex_lock`).
///
/// # Safety
/// `lock` is a lock the title passed to one of its functions, alive for
/// the call; its resource, if not null, is alive too.
pub(crate) unsafe fn lock_at(lock: *const u8) -> xiaohu_hle::wcheap::Lock {
    // SAFETY: by the contract, the lock's 64 bytes and its resource.
    unsafe {
        let resource = lock.add(0x30).cast::<u64>().read_unaligned() as *const u8;
        xiaohu_hle::wcheap::Lock {
            ptr: lock.cast::<u64>().read_unaligned() as usize,
            size: lock.add(0x18).cast::<u32>().read_unaligned() as usize,
            mode: lock.add(0x3C).read(),
            resource: (!resource.is_null()).then(|| resource_at(resource)),
        }
    }
}

/// In place of `gbuf_ring_lock_write(ring, lock) -> bool` (diagnostics
/// builds): the function (which ends in `tex_lock`, told above), then a
/// lock of a watched ring is told to the open-lock diagnostic.
#[cfg(feature = "diagnostics")]
extern "system" fn ring_locked(ring: usize, lock: *mut u8) -> u64 {
    // SAFETY: as above, two arguments.
    let original: extern "system" fn(usize, *mut u8) -> u64 =
        unsafe { std::mem::transmute(RING_LOCK.load(Ordering::Acquire)) };
    let result = original(ring, lock);
    if result & 0xff != 0 {
        watched_ring_locked(ring, lock);
    }
    result
}

/// A ring lock that succeeded, if the ring is one the open-lock
/// diagnostic watches: its member locked, its members and its counter.
#[cfg(feature = "diagnostics")]
fn watched_ring_locked(ring: usize, lock: *const u8) {
    for (global, name) in &WATCHED_RINGS {
        let global = global.load(Ordering::Relaxed);
        // SAFETY: the title's global, eight bytes in its mapped image.
        if global == 0 || unsafe { (global as *const usize).read_volatile() } != ring {
            continue;
        }
        // SAFETY: the ring the title locked and the lock it passed, alive
        // for this call (`rage_gpu_buffer_ring`: members +0, flags +0x18,
        // counter +0x20; the lock's resource +0x30; a member's memory
        // +0x18).
        unsafe {
            let ring_at = ring as *const u8;
            let count: u8 = if ring_at.add(0x18).cast::<u32>().read_unaligned() & 2 != 0 { 3 } else { 2 };
            let resource = lock.add(0x30).cast::<usize>().read_unaligned();
            let mut members = [0usize; 3];
            let mut member = None;
            for i in 0..count as usize {
                let buffer = ring_at.add(8 * i).cast::<usize>().read_unaligned();
                if buffer != 0 {
                    members[i] = (buffer as *const u8).add(0x18).cast::<usize>().read_unaligned();
                }
                if buffer == resource {
                    member = Some(i as u8);
                }
            }
            let counter = ring_at.add(0x20).cast::<u64>().read_unaligned();
            xiaohu_hle::wcheap::watched_ring_locked(name.load(Ordering::Relaxed), ring, member, members, count, counter);
        }
        return;
    }
}

/// In place of `tex_unlock(lock)`: the end of the write window is told,
/// then the function runs with the lock's mode left for the Unmap it makes
/// (the texture events take it there: `tex_lock` never passes the mode to
/// the API), and the mode is taken back after it.
extern "system" fn tex_unlocking(lock: *mut u8) -> u64 {
    // SAFETY: as above, one argument; `rax` is passed back as it comes.
    let original: extern "system" fn(*mut u8) -> u64 =
        unsafe { std::mem::transmute(TEX_UNLOCK.load(Ordering::Acquire)) };
    // SAFETY: the lock the title passed, alive for this call.
    let l = unsafe { lock_at(lock) };
    xiaohu_hle::wcheap::unlocking(l);
    let set_tex_mode = !xiaohu_hle::texevents::texevents_fast() || l.resource.is_none_or(|r| r.is_texture());
    if set_tex_mode {
        xiaohu_hle::texevents::unlocking(Some(l.mode));
    }
    let result = original(lock);
    if set_tex_mode {
        xiaohu_hle::texevents::unlocking(None);
    }
    result
}

/// In place of `gbuf_release(buffer)`: a buffer on borrowed memory is told
/// released (one that owns its memory is told by `gbuf_release_parts`,
/// which this calls) and a buffer over streamed memory ended, its piece
/// with it (`xiaohu_gpu::pieces`: this is where the title ends a buffer
/// object's resource, from every class's destructor and for an object it
/// makes again); then the function runs.
extern "system" fn buffer_released(buffer: *const u8) -> u64 {
    // SAFETY: as above, one argument; `rax` passed back.
    let original: extern "system" fn(*const u8) -> u64 =
        unsafe { std::mem::transmute(BUFFER_RELEASE.load(Ordering::Acquire)) };
    // SAFETY: the buffer the title passed, alive for this call.
    let resource = unsafe { resource_at(buffer) };
    xiaohu_hle::pieces::ended(buffer as usize, resource.memory);
    xiaohu_hle::wcheap::buffer_releasing(resource);
    original(buffer)
}

/// In place of `gbuf_ring_fill(ring, flags, factory) -> bool`: the buffers
/// created while it runs on this thread are ring members.
extern "system" fn ring_filled(ring: *mut u8, flags: u32, factory: *const u8) -> u64 {
    // SAFETY: as above, three arguments; `rax` passed back.
    let original: extern "system" fn(*mut u8, u32, *const u8) -> u64 =
        unsafe { std::mem::transmute(RING_FILL.load(Ordering::Acquire)) };
    xiaohu_hle::wcheap::ring_filling(true);
    let result = original(ring, flags, factory);
    xiaohu_hle::wcheap::ring_filling(false);
    result
}

/// In place of function `N` of those that make rings whose members are
/// taken (at most three arguments; the four argument registers are passed
/// as found): the ring members made while it runs on this thread are the
/// GPU's.
extern "system" fn taken_rings_made<const N: usize>(a: u64, b: u64, c: u64, d: u64) -> u64 {
    // SAFETY: the function as it was; `rax` passed back.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(TAKEN_RINGS[N].load(Ordering::Acquire)) };
    xiaohu_hle::wcheap::taken_rings_making(true);
    let result = original(a, b, c, d);
    xiaohu_hle::wcheap::taken_rings_making(false);
    result
}

/// In place of function `N` of those that make rings whose members are
/// buffer objects despite their bind (at most three arguments; the four
/// argument registers are passed as found): the ring members made while it
/// runs on this thread are in the CPU-written class.
extern "system" fn object_rings_made<const N: usize>(a: u64, b: u64, c: u64, d: u64) -> u64 {
    // SAFETY: the function as it was; `rax` passed back.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(OBJECT_RINGS[N].load(Ordering::Acquire)) };
    xiaohu_hle::wcheap::object_rings_making(true);
    let result = original(a, b, c, d);
    xiaohu_hle::wcheap::object_rings_making(false);
    result
}

/// In place of `gbuf_release_parts(parts)`: the buffer's memory is told
/// released, then the function gives it back.
extern "system" fn buffer_parts_released(parts: *const u8) -> u64 {
    // SAFETY: as above, one argument; `rax` passed back.
    let original: extern "system" fn(*const u8) -> u64 =
        unsafe { std::mem::transmute(RELEASE_PARTS.load(Ordering::Acquire)) };
    // SAFETY: the parts record the title passed, alive for this call.
    let (memory, cpu_kind) =
        unsafe { (parts.add(0x18).cast::<u64>().read_unaligned() as usize, parts.add(0x10).read()) };
    xiaohu_hle::wcheap::released(memory, cpu_kind);
    original(parts)
}

/// Detours the write-combined heap's write windows (`gbuf_ring_lock_write`,
/// `tex_unlock`) and its buffers' release in the image at `base`, if it is
/// a build we have them for, and has the replacements of `tex_lock` and
/// `gbuf_create_resource` tell their events (`crate::pieces`): what they
/// say makes buffers there final for the host copies
/// (`xiaohu_gpu::wcheap`). Call before the title runs.
pub fn wcheap_final(blake3_hex: &str, base: usize) {
    let Some(writes) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.wcheap) else {
        tracing::warn!("hook: none for this build (write-combined heap): nothing in the write-combined heap is final");
        return;
    };
    // The ends first: the release (without it a range would stay final
    // over memory handed to another owner), the unlock, then the lock's
    // event and the ring fill, then the creation's event. A failure leaves
    // the rest unplaced, and what is placed makes nothing final without
    // what follows it. The ring fill goes before the creation's event:
    // without it a ring member could not be told apart from a buffer the GPU
    // is given, and no creation is seen.
    let detours = [
        ("gbuf_release_parts", &writes.release, buffer_parts_released as *const () as usize, &RELEASE_PARTS),
        ("tex_unlock", &writes.unlock, tex_unlocking as *const () as usize, &TEX_UNLOCK),
        ("gbuf_ring_fill", &writes.ring_fill, ring_filled as *const () as usize, &RING_FILL),
    ];
    for (i, (name, f, hook, original)) in detours.into_iter().enumerate() {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (write-combined heap)", f.rva),
            Err(e) => {
                tracing::warn!(
                    "hook: {name} at title+{:#x} not placed: {e}; the hooks after it are not placed \
                     (write-combined heap)",
                    f.rva
                );
                if i == 2 {
                    crate::pieces::wcheap_hooked(false);
                }
                return;
            }
        }
    }
    crate::pieces::wcheap_hooked(true);
    // The rings whose members are taken: without a hook its rings'
    // members are mirrored ring members, as every other ring's.
    let hooks = [
        taken_rings_made::<0> as *const () as usize,
        taken_rings_made::<1> as *const () as usize,
        taken_rings_made::<2> as *const () as usize,
        taken_rings_made::<3> as *const () as usize,
    ];
    for ((f, hook), original) in writes.taken_rings.iter().zip(hooks).zip(&TAKEN_RINGS) {
        // SAFETY: as above.
        match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: a creation of taken rings at title+{:#x} (write-combined heap)", f.rva),
            Err(e) => tracing::warn!(
                "hook: a creation of taken rings at title+{:#x} not placed: {e}; its rings' members are \
                 mirrored (write-combined heap)",
                f.rva
            ),
        }
    }
    // The rings whose members are buffer objects: without a hook its rings'
    // members are mirrored ring members, as every other ring's with a
    // copy-destination bind.
    let hooks = [object_rings_made::<0> as *const () as usize];
    for ((f, hook), original) in writes.object_rings.iter().zip(hooks).zip(&OBJECT_RINGS) {
        // SAFETY: as above.
        match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: a creation of object rings at title+{:#x} (write-combined heap)", f.rva),
            Err(e) => tracing::warn!(
                "hook: a creation of object rings at title+{:#x} not placed: {e}; its rings' members are \
                 mirrored (write-combined heap)",
                f.rva
            ),
        }
    }
    // The open-lock diagnostic's rings and its detour of the ring lock.
    #[cfg(feature = "diagnostics")]
    {
        let watched = &writes.watched_rings;
        for ((global, name), &rva) in WATCHED_RINGS.iter().zip(watched.rings) {
            global.store(base + rva, Ordering::Relaxed);
            name.store(rva, Ordering::Relaxed);
        }
        xiaohu_hle::wcheap::watch_rings(xiaohu_hle::wcheap::RingWatch {
            tls_index: xiaohu_loader::title_tls_index(),
            flags_at: watched.thread_flags,
            flags_mask: watched.thread_mask,
            live_counter: base + watched.live_counter,
            snapshot_counter: base + watched.snapshot_counter,
        });
        let f = &writes.ring_lock;
        let hook = ring_locked as *const () as usize;
        // SAFETY: as above.
        match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &RING_LOCK) } {
            Ok(()) => tracing::debug!("hook: gbuf_ring_lock_write at title+{:#x} (write-combined heap, diagnostics)", f.rva),
            Err(e) => tracing::debug!(
                "hook: gbuf_ring_lock_write at title+{:#x} not placed: {e}; the watched rings' line is empty \
                 (write-combined heap, diagnostics)",
                f.rva
            ),
        }
    }
    // The release of a buffer on borrowed memory: without it no such
    // buffer is registered (`xiaohu_gpu::wcheap::created_borrowed`), and
    // a piece ends only when its object is made again or the allocator
    // takes its memory back (so too where a failure above left this
    // unplaced).
    let f = &writes.buffer_release;
    let hook = buffer_released as *const () as usize;
    // SAFETY: as above.
    match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &BUFFER_RELEASE) } {
        Ok(()) => {
            xiaohu_hle::wcheap::borrowed_releases_seen();
            tracing::debug!("hook: gbuf_release at title+{:#x} (write-combined heap; a piece's end)", f.rva);
        }
        Err(e) => tracing::warn!(
            "hook: gbuf_release at title+{:#x} not placed: {e}; no buffer on borrowed memory is registered \
             (write-combined heap), and no piece ends with its buffer object",
            f.rva
        ),
    }
}

/// The title's upscaler pick as it was, and where its caps are.
static PICK_MODE: AtomicUsize = AtomicUsize::new(0);
static UPSCALER_CAPS: AtomicUsize = AtomicUsize::new(0);

/// Maps the title's native upscaler mode pick using its capability byte and whether
/// a PC upscaler (DLSS/FSR) is answering in this run.
fn map_upscaler_mode(picked: u32, caps: u8, pc_upscaler_answers: bool) -> u32 {
    if pc_upscaler_answers {
        if picked == 6 && caps & 0x40 != 0 { 7 } else { picked }
    } else if picked == 7 {
        6
    } else {
        picked
    }
}

/// In place of `frame_upscaler_pick_mode() -> u32`: the function itself,
/// then where it picked the title's own upscaler (6) on a device that is
/// not a Series S, FidelityFX (7) under the same condition on the caps as
/// its Series S branch (0x40), read after the call (it fills them on first
/// use), while the settings have DLSS or FSR as the title last took them
/// (`xiaohu_gpu::dlss` `answers`). FidelityFX is then answered by that.
/// When no PC upscaler answers (or the settings chose the title's own),
/// a native Series S FidelityFX pick (7) falls back to the title's own
/// TAA2 (6) so the console's un-translatable FSR4 shaders are not invoked.
extern "system" fn upscaler_mode_picked() -> u32 {
    // SAFETY: what the detour stored before this could be reached: the
    // function as it was, which takes nothing and returns the mode in eax.
    let original: extern "system" fn() -> u32 = unsafe { std::mem::transmute(PICK_MODE.load(Ordering::Acquire)) };
    let picked = original();
    // SAFETY: the title's global, a byte in its mapped image.
    let caps = unsafe { (UPSCALER_CAPS.load(Ordering::Relaxed) as *const u8).read_volatile() };
    let answered = map_upscaler_mode(picked, caps, xiaohu_hle::dlss::answers());
    xiaohu_hle::dlss::mode_picked(picked, answered);
    answered
}

/// The title's viewport records, as addresses ([`camera_source`]).
static VIEWPORTS: std::sync::OnceLock<(xiaohu_game::hooks::Viewports, usize, u32)> = std::sync::OnceLock::new();

/// The calling thread's block of the title's static thread-local data.
/// The title's code reads it as slot 0 of the thread's TLS array (it was
/// built as the process's executable); the loader maps the title as a
/// library with a TLS index of its own and redirects those loads
/// (`xiaohu_loader::title_tls_index`), so code of ours that does what a
/// title function does takes the block from that index. Slot 0 is another
/// module's block: a write at a title offset there lands past its end, in
/// whatever the heap put behind it.
pub(crate) fn title_tls_block() -> usize {
    let array: usize;
    // SAFETY: reads the TEB's pointer to the calling thread's TLS array.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    let index = xiaohu_loader::title_tls_index().unwrap_or(0) as usize;
    // SAFETY: the array has a slot for every TLS index of the process.
    unsafe { ((array + index * 8) as *const usize).read() }
}

/// The camera of the frame the calling thread draws, from the title's
/// viewport record: the one `pass_postfx_chain_q` takes its upscaler's
/// planes and field of view from, picked as it picks it (by the thread's
/// flags). For frame generation (`xiaohu_gpu::dlssfg`), which checks it
/// against the dispatch.
fn camera() -> Option<xiaohu_hle::dlssfg::Camera> {
    let (v, base, tls_index) = VIEWPORTS.get()?;
    let array: usize;
    // SAFETY: reads the TEB's pointer to the calling thread's TLS array.
    unsafe { std::arch::asm!("mov {}, gs:[0x58]", out(reg) array, options(nostack, readonly, preserves_flags)) };
    if array == 0 {
        return None;
    }
    // SAFETY: the thread's TLS array and, if the thread has one, the
    // title's static block in it (the dispatch is recorded by a thread of
    // the title's); the title's globals in its mapped image, the index
    // bounded so that the record read is inside it.
    unsafe {
        let block = ((array + 8 * *tls_index as usize) as *const usize).read();
        if block == 0 {
            return None;
        }
        let flags = ((block + v.thread_flags) as *const u32).read_unaligned();
        let index = ((base + v.index[usize::from(flags & v.thread_mask != 0)]) as *const i32).read_volatile();
        camera_of(v, *base, index)
    }
}

/// The camera in the title's viewport record `index`; `None` past the table.
///
/// # Safety
/// `v` is the table of the image mapped at `base`.
unsafe fn camera_of(v: &xiaohu_game::hooks::Viewports, base: usize, index: i32) -> Option<xiaohu_hle::dlssfg::Camera> {
    if !(0..16).contains(&index) {
        return None;
    }
    let record = base + v.table + index as usize * v.record;
    // SAFETY: the title's globals in its mapped image, the record inside the
    // table by the check above.
    unsafe {
        let matrix = ((record + v.camera) as *const [[f32; 4]; 4]).read_volatile();
        let [near, far, fov_degrees, aspect] = ((record + v.perspective) as *const [f32; 4]).read_volatile();
        Some(xiaohu_hle::dlssfg::Camera { matrix, near, far, fov_degrees, aspect })
    }
}

/// The two camera records as the render thread begins a frame: the one the
/// threads that draw use now, and the other. The title has two and changes
/// from one to the other (`1 - index`, at `0x511AD0`).
fn cameras_at_begin() -> [Option<xiaohu_hle::dlssfg::Camera>; 2] {
    let Some((v, base, _)) = VIEWPORTS.get() else { return [None; 2] };
    // SAFETY: the table is for this image; the index is checked in `camera_of`.
    unsafe {
        let index = ((base + v.index[1]) as *const i32).read_volatile();
        [index, 1i32.wrapping_sub(index)].map(|index| camera_of(v, *base, index))
    }
}

/// Keeps where this build's viewport records are, for whoever asks for the
/// camera, with or without an upscaler of the layer; false if not known.
/// Reads nothing. Call before the title runs.
pub fn viewports(blake3_hex: &str, base: usize) -> bool {
    let Some(viewports) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.viewports) else {
        return false;
    };
    let Some(tls_index) = xiaohu_loader::title_tls_index() else {
        return false;
    };
    let _ = VIEWPORTS.set((viewports, base, tls_index));
    true
}

/// Gives frame generation the title's camera, if this build's viewport
/// records are known; false if not. Call before the title runs.
pub fn camera_source(blake3_hex: &str, base: usize) -> bool {
    if !viewports(blake3_hex, base) {
        return false;
    }
    xiaohu_hle::dlssfg::set_camera_source(camera);
    true
}

/// The FidelityFX object's render size as it was.
static FSR_RENDER_SIZE: AtomicUsize = AtomicUsize::new(0);

/// The frame reset's callback that sets the sizes, as it was.
static RESET_SIZES: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_reset_cb_output_render_size()`: what the settings ask
/// of the upscaler is taken (`xiaohu_gpu::dlss` `resetting`), then the function
/// itself, which asks the upscaler's pick and render size, as does every
/// callback of the reset after it.
extern "system" fn reset_sizes() {
    let _reset = xiaohu_hle::dlss::resetting_scope();
    // SAFETY: what the detour stored before this could be reached: the
    // function as it was, which takes nothing and returns nothing.
    let original: extern "system" fn() = unsafe { std::mem::transmute(RESET_SIZES.load(Ordering::Acquire)) };
    original()
}

/// In place of `frame_upscaler_fsr_render_size`: the function itself, then
/// a render size of ours over its results. On a device that is not a
/// Series S the function gives the output size, which no state of the
/// title renders at (its own upscaler renders at 0.6667 of the output on
/// both consoles, its Series S branch here too) and whose render targets
/// the title's write-combined heap has no room for.
/// The render size on the path DLSS or FSR answers is the part of the output size
/// the settings ask for, on the title's grid (`xiaohu_gpu::dlss`
/// `render_size`); the title's own on its consoles is 0.6667, DLSS Quality.
extern "system" fn fsr_render_size(fsr: usize, width: *mut i32, height: *mut i32, out_width: i32, out_height: i32) -> i32 {
    type Original = extern "system" fn(usize, *mut i32, *mut i32, i32, i32) -> i32;
    // SAFETY: what the detour stored before this could be reached: the
    // function as it was.
    let original: Original = unsafe { std::mem::transmute(FSR_RENDER_SIZE.load(Ordering::Acquire)) };
    original(fsr, width, height, out_width, out_height);
    let (w, h) = xiaohu_hle::dlss::render_size(out_width, out_height);
    xiaohu_hle::dlss::note_fsr_render_size(w, h);
    // SAFETY: the two results the title's function has just written.
    unsafe {
        width.write(w);
        height.write(h);
    }
    h
}

/// The title's own upscaler's render size and resolve size as they were.
static OWN_RENDER_SIZE: AtomicUsize = AtomicUsize::new(0);
static OWN_RESOLVE_SIZE: AtomicUsize = AtomicUsize::new(0);
/// Whether both detours are placed: until then (or if one could not be)
/// each passes the title's sizes through, so the render size is never
/// changed without the resolve size.
static OWN_BOTH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The render size last said (width in the high half), so that a line is
/// written only when it changes.
static OWN_SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

type OwnSize = extern "system" fn(usize, *mut i32, *mut i32, i32, i32) -> i32;

/// In place of the title's own upscaler's (TAA2) render size: the function
/// itself, which gives two thirds of the output whatever the render scale
/// says, then, where the settings set the render scale, that part of the
/// output size (`xiaohu_gpu::dlss` `own_sizes`).
extern "system" fn own_render_size(this: usize, width: *mut i32, height: *mut i32, out_width: i32, out_height: i32) -> i32 {
    // SAFETY: what the detour stored before this could be reached: the
    // function as it was.
    let original: OwnSize = unsafe { std::mem::transmute(OWN_RENDER_SIZE.load(Ordering::Acquire)) };
    let result = original(this, width, height, out_width, out_height);
    if width.is_null() || height.is_null() {
        return result;
    }
    // SAFETY: the two results the title's function has just written, not null.
    let title = unsafe { (width.read(), height.read()) };
    let taken = own_sizes_if_both(out_width, out_height).map(|(render, _)| render);
    if let Some((w, h)) = taken {
        // SAFETY: as above.
        unsafe {
            width.write(w);
            height.write(h);
        }
    }
    let (w, h) = taken.unwrap_or(title);
    xiaohu_hle::dlss::note_own_render_size(w, h);
    let said = (u64::from(w as u32) << 32) | u64::from(h as u32);
    if OWN_SAID.swap(said, Ordering::Relaxed) != said {
        tracing::info!(
            "upscaler: the title's own renders at {w}x{h} of a {out_width}x{out_height} output ({})",
            if taken.is_some() {
                format!("the render scale set; the title's own would be {}x{}", title.0, title.1)
            } else {
                "the title's own scale; set the render scale to change it".to_owned()
            }
        );
    }
    result
}

/// In place of the title's own upscaler's resolve size: the function
/// itself (two thirds of the output on a Series X), then the whole output
/// where the settings set the render scale, as FidelityFX resolves.
extern "system" fn own_resolve_size(this: usize, width: *mut i32, height: *mut i32, out_width: i32, out_height: i32) -> i32 {
    // SAFETY: what the detour stored before this could be reached: the
    // function as it was.
    let original: OwnSize = unsafe { std::mem::transmute(OWN_RESOLVE_SIZE.load(Ordering::Acquire)) };
    let result = original(this, width, height, out_width, out_height);
    if width.is_null() || height.is_null() {
        return result;
    }
    if let Some((_, (w, h))) = own_sizes_if_both(out_width, out_height) {
        // SAFETY: the two results the title's function has just written, not null.
        unsafe {
            width.write(w);
            height.write(h);
        }
    }
    result
}

/// The sizes the settings set (`xiaohu_gpu::dlss` `own_sizes`), but only
/// once both detours are placed.
fn own_sizes_if_both(out_width: i32, out_height: i32) -> Option<((i32, i32), (i32, i32))> {
    if !OWN_BOTH.load(Ordering::Acquire) {
        return None;
    }
    xiaohu_hle::dlss::own_sizes(out_width, out_height)
}

/// The first of `fs` whose code in the image at `base` is not the code its
/// detour was written for, if any.
fn first_other_code<'a>(base: usize, fs: &[&'a xiaohu_game::hooks::Function]) -> Option<&'a xiaohu_game::hooks::Function> {
    fs.iter().copied().find(|f| {
        // SAFETY: the caller's image is mapped at `base`, and each entry
        // lies in its code.
        unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) != f.entry }
    })
}

/// Whether [`own_upscaler_sizes`] places its detours. Not placed: the title
/// sizes its own upscaler's resources for two thirds of the output, and
/// rendering and resolving at the whole output (render scale 1/1 with the
/// upscaler off) makes it read through a null pointer at title+0xbfb84c
/// right after start; the setting is kept, so every later start does too.
/// Placed again once a size the title has room for is known.
const PLACE_OWN_SIZES: bool = false;

/// Detours the title's own upscaler's render and resolve sizes in the
/// image at `base`, so that a render scale set in the settings counts on
/// that path. Both or neither: both entries are checked before either is
/// placed, and the sizes change only once both are. False if they do not,
/// which leaves the title's sizes. Call before the title runs.
pub fn own_upscaler_sizes(base: usize, mode: &xiaohu_game::hooks::UpscalerMode) -> bool {
    if !PLACE_OWN_SIZES {
        tracing::info!(
            "upscaler: the title's own upscaler keeps its two thirds of the output with the upscaler off; the render \
             scale applies to DLSS and FSR"
        );
        return false;
    }
    if let Some(f) = first_other_code(base, &[&mode.own_render_size, &mode.own_resolve_size]) {
        tracing::warn!(
            "upscaler: the title's own upscaler's sizes not placed: the code at title+{:#x} is not the code the \
             hook was written for; it renders at two thirds of the output whatever the render scale",
            f.rva
        );
        return false;
    }
    for (f, entry, slot, name) in [
        (&mode.own_render_size, own_render_size as *const () as usize, &OWN_RENDER_SIZE, "render size"),
        (&mode.own_resolve_size, own_resolve_size as *const () as usize, &OWN_RESOLVE_SIZE, "resolve size"),
    ] {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, entry, slot) } {
            Ok(()) => tracing::debug!("hook: the title's own upscaler's {name} at title+{:#x}: the render scale set", f.rva),
            Err(e) => {
                // A detour placed before this one passes the sizes through:
                // `OWN_BOTH` stays false.
                tracing::warn!(
                    "upscaler: the title's own upscaler's {name} at title+{:#x} not placed: {e}; it renders at two \
                     thirds of the output whatever the render scale",
                    f.rva
                );
                return false;
            }
        }
    }
    OWN_BOTH.store(true, Ordering::Release);
    xiaohu_hle::dlss::own_sizes_placed();
    true
}

/// Detours only `frame_upscaler_pick_mode` in the image at `base` so that
/// Series S falls back from FidelityFX (7) to the title's own TAA2 (6)
/// when no PC upscaler is active (`XIAOHU_UPSCALER=off` or none ready).
pub fn upscaler_mode_pick_only(base: usize, mode: &xiaohu_game::hooks::UpscalerMode) -> bool {
    if PICK_MODE.load(Ordering::Acquire) != 0 {
        return true;
    }
    UPSCALER_CAPS.store(base + mode.caps, Ordering::Relaxed);
    let f = &mode.pick;
    let entry = upscaler_mode_picked as *const () as usize;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, entry, &PICK_MODE) } {
        Ok(()) => {
            tracing::debug!(
                "hook: frame_upscaler_pick_mode at title+{:#x}: fallback to the title's own upscaler when PC upscalers are off",
                f.rva
            );
            true
        }
        Err(e) => {
            tracing::warn!("upscaler: frame_upscaler_pick_mode at title+{:#x} not placed: {e}", f.rva);
            false
        }
    }
}

/// Detours the title's upscaler pick in the image at `base` so that the
/// FidelityFX path is taken (`XIAOHU_UPSCALER`), and that path's render size;
/// false if not placed, which leaves the pick as it was. Call before the
/// title runs.
pub fn upscaler_mode(base: usize, mode: &xiaohu_game::hooks::UpscalerMode) -> bool {
    UPSCALER_CAPS.store(base + mode.caps, Ordering::Relaxed);
    // The render size first: the path is not taken without it.
    let f = &mode.render_size;
    let entry = fsr_render_size as *const () as usize;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, entry, &FSR_RENDER_SIZE) } {
        Ok(()) => tracing::debug!(
            "hook: frame_upscaler_fsr_render_size at title+{:#x} (XIAOHU_UPSCALER): the settings' part of the output size",
            f.rva
        ),
        Err(e) => {
            crate::outln!("dlss           not used: frame_upscaler_fsr_render_size at title+{:#x} not placed: {e}", f.rva);
            xiaohu_hle::dlss::not_used("a hook of the title's upscaler was not placed");
            return false;
        }
    }
    let f = &mode.pick;
    let entry = upscaler_mode_picked as *const () as usize;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, entry, &PICK_MODE) } {
        Ok(()) => {
            tracing::debug!(
                "hook: frame_upscaler_pick_mode at title+{:#x} (XIAOHU_UPSCALER): the FidelityFX path, answered by DLSS or FSR",
                f.rva
            );
            // The frame reset last: a change of the settings while the
            // title runs needs it, the start does not.
            let f = &mode.reset_sizes;
            let entry = reset_sizes as *const () as usize;
            // SAFETY: as above.
            match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, entry, &RESET_SIZES) } {
                Ok(()) => {
                    xiaohu_hle::dlss::reset_hooked(base + mode.reset_request);
                    tracing::debug!(
                        "hook: frame_reset_cb_output_render_size at title+{:#x} (XIAOHU_UPSCALER): the settings' \
                         upscaler and render size taken at the title's frame reset",
                        f.rva
                    );
                }
                Err(e) => tracing::warn!(
                    "upscaler: frame_reset_cb_output_render_size at title+{:#x} not placed: {e}; a change of upscaler \
                     or its render size waits for the next start",
                    f.rva
                ),
            }
            true
        }
        Err(e) => {
            crate::outln!("dlss           not used: frame_upscaler_pick_mode at title+{:#x} not placed: {e}", f.rva);
            xiaohu_hle::dlss::not_used("a hook of the title's upscaler was not placed");
            false
        }
    }
}

/// `xmem_alloc_wc_256_or_break` and `xmem_free_bvh` as they were.
static BVH_ALLOC: AtomicUsize = AtomicUsize::new(0);
static BVH_FREE: AtomicUsize = AtomicUsize::new(0);

/// In place of `xmem_alloc_wc_256_or_break(size)`: a host buffer's card address
/// (`xiaohu_gpu::bvh::structure_block`), or what the function as it was makes, a block of the
/// write-combined heap.
extern "system" fn bvh_alloc(size: u64) -> u64 {
    xiaohu_hle::bvh::structure_block(size, |size| {
        // SAFETY: the function as it was, which takes the size and returns the address.
        let original: extern "system" fn(u64) -> u64 =
            unsafe { std::mem::transmute(BVH_ALLOC.load(Ordering::Acquire)) };
        original(size)
    })
}

/// In place of `xmem_free_bvh(memory)`: the layer ends what it holds at the address
/// (`xiaohu_gpu::bvh::structure_freed`), then the function as it was gives the memory back
/// unless it was a buffer of the layer's. The function returns nothing (it ends in jumps to
/// the two frees, or returns what a test left in `rax`; the callers read in the database call
/// it for nothing back), so 0 stands for it when it does not run.
extern "system" fn bvh_freed(memory: u64) -> u64 {
    if !xiaohu_hle::bvh::structure_freed(memory) {
        return 0;
    }
    // SAFETY: the function as it was, which takes the address; its `rax` is passed back.
    let original: extern "system" fn(u64) -> u64 = unsafe { std::mem::transmute(BVH_FREE.load(Ordering::Acquire)) };
    original(memory)
}

/// Detours `xmem_alloc_wc_256_or_break` and `xmem_free_bvh` in the image at `base`, both or
/// neither (both entries compared first), and gives `xiaohu_gpu::bvh` the structure arena's
/// global and the allocation-failure counts. True when both are in place: only then may the
/// builder's imports be hooked (`run.rs` `bvh_builder`), so that the title's structure memory
/// is the layer's buffers exactly when the layer builds the title's structures. Until the
/// imports are hooked the detours run the functions as they were. Call before the title runs.
pub fn bvh_memory(blake3_hex: &str, base: usize) -> bool {
    let hooks = xiaohu_game::hooks::hooks(blake3_hex);
    let (Some(alloc), Some(free), Some(arena)) =
        (hooks.and_then(|h| h.bvh_alloc), hooks.and_then(|h| h.bvh_free), hooks.and_then(|h| h.bvh_arena))
    else {
        tracing::warn!("hook: none for this build (xmem_alloc_wc_256_or_break, xmem_free_bvh, g_mem_bvh_arena_q)");
        return false;
    };
    // SAFETY: the image is mapped at `base`; each entry's bytes are read.
    let differs = [("xmem_alloc_wc_256_or_break", alloc), ("xmem_free_bvh", free)]
        .into_iter()
        .find(|(_, f)| unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } != f.entry);
    if let Some((name, f)) = differs {
        tracing::warn!("hook: {name} at title+{:#x} is not the code the table names", f.rva);
        return false;
    }
    xiaohu_hle::bvh::arena_at(base + arena, hooks.and_then(|h| h.bvh_alloc_fail).map(|rva| base + rva));
    let placed = [
        ("xmem_alloc_wc_256_or_break", alloc, bvh_alloc as *const () as usize, &BVH_ALLOC),
        ("xmem_free_bvh", free, bvh_freed as *const () as usize, &BVH_FREE),
    ];
    for (name, f, hook, original) in placed {
        // SAFETY: the table is for this exact image (its hash), mapped at `base`, its entry
        // compared above, and no title code runs yet. A detour placed before the other fails
        // runs the function as it was until the imports are hooked, which they then are not.
        match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (host ray tracing)", f.rva),
            Err(e) => {
                tracing::warn!("hook: {name} at title+{:#x} not placed: {e}", f.rva);
                return false;
            }
        }
    }
    if let Some(sizes) = hooks.and_then(|h| h.bvh_sizes) {
        crate::structure_room::install(&sizes, hooks.and_then(|h| h.bvh_alloc_fail), base);
    }
    true
}

/// `desc_view_pool_free` as it was.
static VIEW_POOL_FREE: AtomicUsize = AtomicUsize::new(0);

/// In place of `desc_view_pool_free(slot)`: the layer is told that the
/// slot is no texture's any more; the slot's record is made to read as no
/// view and the slot is held back from the title's pool until no list in
/// flight can name it, when the function as it was pushes it
/// (`xiaohu_gpu::slotfree`); then the layer is told that the slot holds no
/// view (`xiaohu_gpu::descriptor`). The function's `rax` was its
/// compare-and-exchange's leftover, which no caller reads:
/// `desc_view_free_slot` and `gbuf_release_parts` return nothing, and
/// `desc_view_free_slot_nocheck` leaves `rax` as it came when the view has
/// no slot.
extern "system" fn view_pool_freed(slot: u64) -> u64 {
    xiaohu_hle::view_slot_freeing(slot);
    xiaohu_hle::slotfree::defer(slot);
    xiaohu_hle::view_slot_freed(slot);
    0
}

/// Detours `desc_view_pool_free` in the image at `base`, if it is a build
/// we have it for: a view slot the title frees is told to the layer, which
/// no device call does. Call before the title runs.
pub fn view_pool_free(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "a freed view slot is found by the sweep of the buffer views picked by index";
    let Some(f) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.view_pool_free) else {
        tracing::warn!("hook: none for this build (desc_view_pool_free): {WITHOUT}");
        return;
    };
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet.
    match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, view_pool_freed as *const () as usize, &VIEW_POOL_FREE) } {
        Ok(()) => {
            xiaohu_hle::slotfree::placed(VIEW_POOL_FREE.load(Ordering::Acquire));
            tracing::debug!("hook: desc_view_pool_free at title+{:#x} (freed view slots, held back from the pool)", f.rva);
        }
        Err(e) => tracing::warn!("hook: desc_view_pool_free at title+{:#x} not placed: {e}; {WITHOUT}", f.rva),
    }
}

/// In place of `tex_stream_band_from_thresholds(d2, thresholds, n, scale)`:
/// the title's band (`xiaohu_game::hooks` `Hooks::stream_band` has its
/// rule), less the levels the texture detail or the streaming pressure asks
/// for (`xiaohu_hle::cardmem::band_drop`), at least 0.
///
/// The title asks for a texture's levels by band, one mip level a band, 3
/// the finest, from its distance against thresholds four times apart (two
/// times in distance). So every band less k is every streamed texture asked
/// for k levels coarser at every distance: the finest k levels of those
/// near the camera, and as far out as their bands reach. Scaling the
/// thresholds instead (the title's free-memory scale, the view's scale
/// terms) moves the bands outward but leaves the nearest textures whole, and
/// misses paths that build thresholds without that term or shrinks the
/// range of entities streamed at all. The title drops the
/// levels through its own jobs and sets its own views; a texture whose
/// class has fewer levels is capped by the title after this, as before.
extern "system" fn stream_band(d2: f32, thresholds: *const f32, n: u32, scale: f32) -> u32 {
    let x = d2 * scale;
    // With none the title reads nothing (the pointer need not be one).
    let i = if n == 0 {
        0
    } else {
        // SAFETY: the title's `n` thresholds, as the function it replaces
        // reads them.
        let thresholds = unsafe { std::slice::from_raw_parts(thresholds, n as usize) };
        thresholds.iter().position(|&t| t > x).unwrap_or(n as usize)
    };
    let band = 3u32.saturating_sub(i as u32);
    // The player's texture detail, or the streaming pressure's thinning by
    // distance where that asks for more (`xiaohu_hle::cardmem::band_drop`).
    band.saturating_sub(xiaohu_hle::cardmem::band_drop(band))
}

/// Replaces the title's band choice of streamed textures in the image at
/// `base` ([`stream_band`]), if it is a build we have it for: the texture
/// detail of the menu then takes effect. Call before the title runs.
pub fn stream_band_choice(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "the texture detail option does nothing";
    let Some(f) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.stream_band) else {
        tracing::warn!("hook: none for this build (tex_stream_band_from_thresholds): {WITHOUT}");
        return;
    };
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, its entry compared by
    // the call; the replacement has the function's signature and no title code runs yet.
    match unsafe { xiaohu_loader::replace(base + f.rva, f.entry, stream_band as *const () as usize) } {
        Ok(()) => {
            xiaohu_hle::cardmem::texture_drop_placed();
            tracing::debug!("hook: tex_stream_band_from_thresholds at title+{:#x} replaced (texture detail)", f.rva);
        }
        Err(e) => tracing::warn!("hook: tex_stream_band_from_thresholds at title+{:#x} not replaced: {e}; {WITHOUT}", f.rva),
    }
}

/// `frame_settings_mgr_apply` and `frame_settings_mgr_update` as they were.
static SETTINGS_APPLY: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
static SETTINGS_UPDATE: AtomicUsize = AtomicUsize::new(0);
/// `frame_settings_mgr_needs_update` as it was.
static SETTINGS_ASK: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_settings_mgr_apply(manager, settings, flag)`: the
/// layer's settings go into the block (`xiaohu_hle::settings`), then the
/// function applies it. Every reader of the settings reads them from the
/// block this makes current.
extern "system" fn settings_applied(manager: usize, settings: usize, flag: u32) -> u64 {
    // SAFETY: the title's settings block, 0x6F8 bytes, which it is about to
    // read whole on this thread.
    unsafe { xiaohu_hle::settings::applying(settings as *mut u8) };
    // SAFETY: the function as it was, with its own arguments.
    let original: extern "system" fn(usize, usize, u32) -> u64 =
        unsafe { std::mem::transmute(SETTINGS_APPLY.load(Ordering::Acquire)) };
    original(manager, settings, flag)
}

/// In place of `frame_settings_mgr_update(manager)`, in a diagnostics
/// build: counted (`xiaohu_hle::settings`). The function takes its one
/// argument in rcx and returns in al.
#[cfg(feature = "diagnostics")]
extern "system" fn settings_updated(manager: usize) -> u64 {
    // SAFETY: the title's settings manager.
    unsafe { xiaohu_hle::settings::updating(manager) };
    // SAFETY: the function as it was, with its argument.
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(SETTINGS_UPDATE.load(Ordering::Acquire)) };
    original(manager)
}

/// In place of `frame_settings_mgr_needs_update(manager)`, the condition
/// of the update's node: a change of the layer's settings that takes
/// effect in this run goes to the manager's set first
/// (`xiaohu_hle::settings::asking`), then the condition answers with what
/// the set left pending. One argument in rcx; `al` returned.
extern "system" fn settings_asked(manager: usize) -> u64 {
    // SAFETY: the title's settings manager, at the entry of its update's
    // condition.
    unsafe { xiaohu_hle::settings::asking(manager) };
    // SAFETY: the function as it was, with its argument.
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(SETTINGS_ASK.load(Ordering::Acquire)) };
    original(manager)
}

/// `pass_rain_collision_render_prepare_q` as it was.
static RAIN_PREPARE: AtomicUsize = AtomicUsize::new(0);

/// In place of `pass_rain_collision_render_prepare_q(phase)`: the function
/// copies the phase's view for its depth draws, then the layer copies the
/// height range that goes with that view (`xiaohu_hle::rainrange`).
extern "system" fn rain_collision_prepared(phase: usize) -> u64 {
    // SAFETY: the function as it was, with its own argument.
    let original: extern "system" fn(usize) -> u64 = unsafe { std::mem::transmute(RAIN_PREPARE.load(Ordering::Acquire)) };
    let result = original(phase);
    // SAFETY: the rain collision phase object, whose prepare this is.
    unsafe { xiaohu_hle::rainrange::prepared(phase) };
    result
}

/// In place of `pass_rain_collision_phase_get()` at the height map build's
/// two calls: the load after each reads the copy's top or bottom.
extern "system" fn rain_height_range_read() -> usize {
    xiaohu_hle::rainrange::read()
}

/// Detours the rain collision phase's prepare and retargets the height
/// map build's two reads of the phase's height range in the image at
/// `base`, if it is a build we have them for: the build then turns a
/// frame's depth into heights with the range that depth was drawn with,
/// not with what the next tick has made of it (`xiaohu_hle::rainrange`).
/// Call before the title runs.
pub fn rain_height_range(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "the height map's build reads the range as the tick leaves it (heights off for a frame when it changes)";
    let Some(r) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.rain_height_range.as_ref()) else {
        tracing::warn!("hook: none for this build (rain height range): {WITHOUT}");
        return;
    };
    for site in &r.reads {
        // SAFETY: the table is for this exact image (its hash), mapped at `base`.
        if unsafe { std::slice::from_raw_parts((base + site.rva) as *const u8, 5) } != site.bytes {
            tracing::warn!("hook: the height map build's call at title+{:#x} is not the code the table names: {WITHOUT}", site.rva);
            return;
        }
    }
    xiaohu_hle::rainrange::hooked(r);
    let f = &r.prepare;
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet.
    match unsafe {
        xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, rain_collision_prepared as *const () as usize, &RAIN_PREPARE)
    } {
        Ok(()) => tracing::debug!("hook: pass_rain_collision_render_prepare_q at title+{:#x} (the height range copied with the view)", f.rva),
        Err(e) => {
            tracing::warn!("hook: pass_rain_collision_render_prepare_q at title+{:#x} not placed: {e}; {WITHOUT}", f.rva);
            return;
        }
    }
    for site in &r.reads {
        // SAFETY: a direct call of this exact image, compared above; the hook has the called
        // function's signature; no title code runs yet.
        match unsafe { xiaohu_loader::call_site(base + site.rva, &site.bytes, rain_height_range_read as *const () as usize) } {
            Ok(()) => tracing::debug!("hook: the height map build's call at title+{:#x} reads the copied height range", site.rva),
            Err(e) => panic!(
                "the height map build's call at title+{:#x} not changed after it was compared: {e}; its two reads would \
                 be of different ranges",
                site.rva
            ),
        }
    }
}

/// Detours the title's settings apply and its settings manager's update
/// in the image at `base`, if it is a build we have them for: the layer's
/// settings (the settings file and the menu, `xiaohu_hle::settings`,
/// among them the frame-rate cap of `XIAOHU_FRAME_RATE`) reach the title
/// at its own points. Call before the title runs, after the settings are
/// loaded.
pub fn settings(blake3_hex: &str, base: usize) {
    let Some(m) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.settings.as_ref()) else {
        tracing::warn!("hook: none for this build (frame_settings_mgr_apply): the title's settings are not changed");
        return;
    };
    let f = &m.apply;
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet.
    match unsafe {
        xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, settings_applied as *const () as usize, &SETTINGS_APPLY)
    } {
        Ok(()) => tracing::debug!("hook: frame_settings_mgr_apply at title+{:#x} (settings)", f.rva),
        Err(e) => {
            tracing::warn!("settings: frame_settings_mgr_apply at title+{:#x} not placed: {e}; the title's settings are not changed", f.rva);
            return;
        }
    }
    let f = &m.needs_update;
    // SAFETY: as above.
    let live = match unsafe {
        xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, settings_asked as *const () as usize, &SETTINGS_ASK)
    } {
        Ok(()) => {
            tracing::debug!("hook: frame_settings_mgr_needs_update at title+{:#x} (settings changed while the title runs)", f.rva);
            true
        }
        Err(e) => {
            tracing::warn!("settings: frame_settings_mgr_needs_update at title+{:#x} not placed: {e}; every change waits for the next start", f.rva);
            false
        }
    };
    #[cfg(feature = "diagnostics")]
    {
        let f = &m.update;
        // SAFETY: as above.
        match unsafe {
            xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, settings_updated as *const () as usize, &SETTINGS_UPDATE)
        } {
            Ok(()) => tracing::debug!("hook: frame_settings_mgr_update at title+{:#x} (counted)", f.rva),
            Err(e) => tracing::debug!("settings: frame_settings_mgr_update at title+{:#x} not placed: {e}; its calls are not counted", f.rva),
        }
    }
    xiaohu_hle::settings::hooked(m, live);
}

/// The boot's taking of the console's graphics preset, as it was.
static PRESET_BOOT: AtomicUsize = AtomicUsize::new(0);
/// The title's `load(manager, key, settings)`, called and never changed.
static PRESET_LOAD: AtomicUsize = AtomicUsize::new(0);

/// In place of the boot's `take(manager, settings)`: the title takes its own
/// preset, then `xiaohu_hle::title_presets` logs the others or puts the one
/// asked for in its place. The block is applied after this returns, where the
/// layer's settings go over it ([`settings_applied`]).
extern "system" fn preset_taken(manager: usize, settings: usize) -> u64 {
    // SAFETY: the function as it was, with its own arguments.
    let original: extern "system" fn(usize, usize) -> u64 = unsafe { std::mem::transmute(PRESET_BOOT.load(Ordering::Acquire)) };
    // SAFETY: the title's function, stored before the detour was placed.
    let load: xiaohu_hle::title_presets::Load = unsafe { std::mem::transmute(PRESET_LOAD.load(Ordering::Acquire)) };
    // SAFETY: the title's settings manager and the block its boot fills on
    // this thread, 0x6F8 bytes; `load` is the title's own for them.
    unsafe { xiaohu_hle::title_presets::booting(manager, settings, || original(manager, settings), load) }
}

/// Detours the boot's choice of a graphics preset in the image at `base`, if
/// `XIAOHU_PRESET_DUMP` or `XIAOHU_PRESET_KEY` asks for it and it is a build
/// we have it for. Without them no byte of the title changes. Call before the
/// title runs.
pub fn title_presets(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "the title takes its own preset";
    if !xiaohu_hle::title_presets::wanted() {
        return;
    }
    let Some(p) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.title_presets) else {
        tracing::warn!("title presets: no hook for this build: {WITHOUT}");
        return;
    };
    let load = base + p.load.rva;
    // SAFETY: the table is for this exact image (its hash), mapped at `base`.
    if unsafe { std::slice::from_raw_parts(load as *const u8, p.load.entry.len()) } != p.load.entry {
        tracing::warn!("title presets: title+{:#x} is not the code the table names: {WITHOUT}", p.load.rva);
        return;
    }
    PRESET_LOAD.store(load, Ordering::Release);
    let f = &p.boot;
    // SAFETY: the table is for this exact image, mapped at `base`, and no title code runs yet.
    match unsafe {
        xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, preset_taken as *const () as usize, &PRESET_BOOT)
    } {
        Ok(()) => tracing::debug!("hook: the boot's graphics preset at title+{:#x}", f.rva),
        Err(e) => tracing::warn!("title presets: title+{:#x} not placed: {e}; {WITHOUT}", f.rva),
    }
}

/// Holds the title's world LOD scale at the value the layer's `lod_scale`
/// option asked for, in the image at `base`, if it is a build we have them
/// for (`xiaohu_game::hooks::LodScale`). The title's LOD start-up stores 1.0
/// into it (+0x1df504d) and a subsystem init stores 0.0 (+0x5c7c855), and
/// its per-frame consumer divides by it, so either would leave the setting
/// ignored (or the distances infinite) for the rest of the session. The
/// check runs inside the settings manager update's condition, which the
/// title asks every frame in the world; when that is not hooked, a thread
/// every half second instead. The metres global beside it (+0x6b520b0) is
/// only written by the title's own settings apply and never clobbered, so
/// the hold never writes it. Call before the title runs, after
/// `settings`.
pub fn lod_scale(blake3_hex: &str, base: usize) {
    const WITHOUT: &str = "the title's LOD start-up wins after it runs";
    let Some(r) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.lod_scale.as_ref()) else {
        tracing::warn!("hook: none for this build (lod scale hold): {WITHOUT}");
        return;
    };
    xiaohu_hle::settings::lod_scale_at(base + r.scale);
    // Less detail while driving fast (`XIAOHU_FAST_DETAIL`, off): the same value, every frame.
    xiaohu_hle::fast_detail::install(base + r.scale, base + r.small_cull, xiaohu_hle::settings::live());
    if xiaohu_hle::settings::live() {
        return;
    }
    tracing::info!(
        "settings: the update's condition is not watched: object detail distance held by a thread"
    );
    let started = std::thread::Builder::new().name("xiaohu-lod".to_owned()).spawn(|| loop {
        xiaohu_hle::settings::lod_scale_once();
        std::thread::sleep(std::time::Duration::from_millis(500));
    });
    if let Err(error) = started {
        tracing::warn!(
            "settings: object detail distance is not held, its thread did not start: {error}"
        );
    }
}

#[cfg(test)]
mod lod_scale_tests {
    use super::RETAIL_BUILD;

    /// The two globals for the world LOD scale and the metres derived from it.
    #[test]
    fn the_globals_are_where_the_title_keeps_them() {
        let r = xiaohu_game::hooks::hooks(RETAIL_BUILD)
            .and_then(|h| h.lod_scale)
            .expect("the build's entry");
        assert_eq!(r.scale, 0x0a15_e200);
        assert_eq!(r.metres, 0x06b5_20b0);
        assert_eq!(r.small_cull, 0x0684_984c);
    }
}

/// The title's camera selector as it was, the accessor of the object that
/// holds the view mode, and where things are in it
/// (`xiaohu_game::hooks::FirstPerson`).
static FIRST_PERSON_SELECT: AtomicUsize = AtomicUsize::new(0);
static FIRST_PERSON_STATE: AtomicUsize = AtomicUsize::new(0);
static FIRST_PERSON: std::sync::OnceLock<&'static xiaohu_game::hooks::FirstPerson> = std::sync::OnceLock::new();

/// At the entry of the title's camera selector, on its camera thread: the
/// view mode is held at first person or given back
/// (`xiaohu_hle::firstperson`).
extern "C" fn first_person_selecting() {
    // SAFETY: the title's own accessor, which takes no arguments, called on the camera thread
    // as the title calls it.
    let state = unsafe { std::mem::transmute::<usize, extern "C" fn() -> usize>(FIRST_PERSON_STATE.load(Ordering::Acquire)) }();
    if let Some(p) = FIRST_PERSON.get().filter(|_| state != 0) {
        // SAFETY: the live object whose view mode the title's own test reads.
        unsafe { xiaohu_hle::firstperson::selecting(state as *mut u8, &p.fields) };
    }
}

/// In place of the camera selector, whose arguments are not known: the
/// flags and every register a caller may pass something in are kept over
/// [`first_person_selecting`] (called with its shadow space, the stack on
/// 16 bytes), then the selector as it was runs with them.
#[unsafe(naked)]
extern "C" fn first_person_select() {
    core::arch::naked_asm!(
        "pushfq",
        "push rax",
        "push rcx",
        "push rdx",
        "push r8",
        "push r9",
        "push r10",
        "push r11",
        "sub rsp, 0x88",
        "movups [rsp + 0x20], xmm0",
        "movups [rsp + 0x30], xmm1",
        "movups [rsp + 0x40], xmm2",
        "movups [rsp + 0x50], xmm3",
        "movups [rsp + 0x60], xmm4",
        "movups [rsp + 0x70], xmm5",
        "call {selecting}",
        "movups xmm0, [rsp + 0x20]",
        "movups xmm1, [rsp + 0x30]",
        "movups xmm2, [rsp + 0x40]",
        "movups xmm3, [rsp + 0x50]",
        "movups xmm4, [rsp + 0x60]",
        "movups xmm5, [rsp + 0x70]",
        "add rsp, 0x88",
        "pop r11",
        "pop r10",
        "pop r9",
        "pop r8",
        "pop rdx",
        "pop rcx",
        "pop rax",
        "popfq",
        "jmp qword ptr [rip + {original}]",
        selecting = sym first_person_selecting,
        original = sym FIRST_PERSON_SELECT,
    )
}

/// Detours the title's camera selector in the image at `base`, if it is a
/// build we have it for: the `first_person` option (the settings file, the
/// menu's row, F7) then switches the title's first-person view. Call
/// before the title runs.
pub fn first_person(blake3_hex: &str, base: usize) {
    let Some(p) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.first_person.as_ref()) else {
        tracing::warn!("hook: none for this build (camera selector): the first-person option does nothing");
        return;
    };
    FIRST_PERSON_STATE.store(base + p.view_state, Ordering::Release);
    let _ = FIRST_PERSON.set(p);
    let f = &p.select;
    // SAFETY: the table is for this exact image (its hash), mapped at `base`, and no title
    // code runs yet; the hook keeps the selector's registers and stack.
    match unsafe {
        xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, first_person_select as *const () as usize, &FIRST_PERSON_SELECT)
    } {
        Ok(()) => {
            tracing::debug!("hook: the camera selector at title+{:#x} (first-person view, F7 or the menu)", f.rva);
            view_menu(&p.menu, base);
        }
        Err(e) => tracing::warn!("hook: the camera selector at title+{:#x} not placed: {e}; the first-person option does nothing", f.rva),
    }
}

/// The three functions of the title's view controls as they were
/// (`xiaohu_game::hooks::ViewMenu`), and where the title's image is.
static VIEW_MENU_CONDITION: AtomicUsize = AtomicUsize::new(0);
static VIEW_MENU_UPDATE: AtomicUsize = AtomicUsize::new(0);
static VIEW_MENU_SAVING: AtomicUsize = AtomicUsize::new(0);
static VIEW_MENU_BASE: AtomicUsize = AtomicUsize::new(0);

/// In place of the condition of the title's first-person entry.
extern "C" fn view_menu_condition(control: usize, player: usize) -> u32 {
    // SAFETY: the title's function as it was, called as the title calls it.
    let answer = unsafe {
        std::mem::transmute::<usize, extern "C" fn(usize, usize) -> u32>(VIEW_MENU_CONDITION.load(Ordering::Acquire))
    }(control, player);
    xiaohu_hle::firstperson::offered(answer)
}

/// Offers the player the title's first-person control for this frame, as the
/// title's update of the view object offers the distance controls.
///
/// # Safety
/// The image is mapped at `base` and its code checked ([`view_menu`]); on the
/// title's thread that updates the view object; `controls` is what the title's
/// pointer to its controls holds.
unsafe fn offer_first_person(m: &xiaohu_game::hooks::ViewMenu, base: usize, controls: usize) {
    use xiaohu_hle::firstperson::{CONTROL_FIRST_PERSON, CONTROLS_DISTANCE};
    /// More than the 56 bytes the title fills, aligned as its vector writes need.
    #[repr(C, align(16))]
    struct About([u8; 128]);
    static SAID: AtomicBool = AtomicBool::new(false);
    if controls == 0 {
        return;
    }
    // SAFETY: the title's functions, with the arguments the title's own update gives them.
    unsafe {
        let definition = std::mem::transmute::<usize, extern "C" fn(u32) -> usize>(base + m.definition.rva);
        if definition(CONTROLS_DISTANCE[1]) != 0 {
            xiaohu_hle::firstperson::distance_leaves();
        }
        if definition(CONTROL_FIRST_PERSON) == 0 {
            // (Before the data is read none of them is there.)
            if definition(CONTROLS_DISTANCE[0]) != 0 {
                xiaohu_hle::firstperson::entry_missing();
            }
            return;
        }
        let player = std::mem::transmute::<usize, extern "C" fn() -> usize>(base + m.player.rva)();
        if player == 0 {
            return;
        }
        let mut about = About([0; 128]);
        std::mem::transmute::<usize, extern "C" fn(*mut u8, usize) -> usize>(base + m.about.rva)(
            about.0.as_mut_ptr(),
            player,
        );
        let offered = std::mem::transmute::<usize, extern "C" fn(usize, u32, *const u8) -> usize>(base + m.offer.rva)(
            controls,
            CONTROL_FIRST_PERSON,
            about.0.as_ptr(),
        );
        if offered != 0 && !SAID.swap(true, Ordering::Relaxed) {
            tracing::info!("view menu: the title's first-person control is there for the player");
        }
    }
}

/// In place of the title's update of its view object, which it does once a frame.
extern "C" fn view_menu_update(view: usize) {
    // SAFETY: the title's function as it was, called as the title calls it.
    let original = unsafe {
        std::mem::transmute::<usize, extern "C" fn(usize)>(VIEW_MENU_UPDATE.load(Ordering::Acquire))
    };
    let Some(p) = FIRST_PERSON.get().filter(|_| view != 0) else {
        return original(view);
    };
    let base = VIEW_MENU_BASE.load(Ordering::Acquire);
    // SAFETY: the live object the title updates here, on its thread; the pointer is a global of
    // the mapped image, which the update itself reads.
    unsafe {
        let controls = (base + p.menu.controls) as *const *const u8;
        offer_first_person(&p.menu, base, controls.read_unaligned() as usize);
        let before = xiaohu_hle::firstperson::before_update(view as *mut u8, &p.fields);
        original(view);
        xiaohu_hle::firstperson::after_update(view as *mut u8, &p.fields, before, controls.read_unaligned());
    }
}

/// In place of the title's function that fills the view's block of a save file.
extern "C" fn view_menu_saving(block: usize) {
    // SAFETY: the title's function as it was, called as the title calls it.
    let original = unsafe {
        std::mem::transmute::<usize, extern "C" fn(usize)>(VIEW_MENU_SAVING.load(Ordering::Acquire))
    };
    original(block);
    if let Some(p) = FIRST_PERSON.get().filter(|_| block != 0) {
        // SAFETY: the flag the function just wrote.
        unsafe { xiaohu_hle::firstperson::saving((block + p.menu.saved_prefers_third) as *mut u8) };
    }
}

/// `XIAOHU_VIEW_MENU`: first person in the title's own camera controls. The
/// condition goes in last: without the two others, which keep it apart from
/// F7 and out of save files, the entry stays as the title has it.
fn view_menu(m: &xiaohu_game::hooks::ViewMenu, base: usize) {
    let asked = xiaohu_hle::firstperson::view_menu();
    if asked == xiaohu_hle::firstperson::ViewMenu::Off {
        return;
    }
    // SAFETY: the table is for this exact image (its hash), mapped at `base`.
    if unsafe { ((base + m.answer_rva) as *const [u8; 5]).read() } != m.answer {
        tracing::warn!("hook: XIAOHU_VIEW_MENU left out: the title's code at title+{:#x} is not the one expected", m.answer_rva);
        return;
    }
    for f in [&m.definition, &m.player, &m.about, &m.offer] {
        // SAFETY: as above.
        if unsafe { std::slice::from_raw_parts((base + f.rva) as *const u8, f.entry.len()) } != f.entry {
            tracing::warn!("hook: XIAOHU_VIEW_MENU left out: the title's code at title+{:#x} is not the one expected", f.rva);
            return;
        }
    }
    VIEW_MENU_BASE.store(base, Ordering::Release);
    let places = [
        (&m.saving, view_menu_saving as *const () as usize, &VIEW_MENU_SAVING),
        (&m.update, view_menu_update as *const () as usize, &VIEW_MENU_UPDATE),
        (&m.condition, view_menu_condition as *const () as usize, &VIEW_MENU_CONDITION),
    ];
    for (f, hook, original) in places {
        // SAFETY: as above; no title code runs yet, and each hook has its function's signature.
        if let Err(e) = unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            tracing::warn!("hook: XIAOHU_VIEW_MENU left out: title+{:#x} not placed: {e}", f.rva);
            return;
        }
    }
    tracing::info!("hook: first person is offered in the title's camera controls (XIAOHU_VIEW_MENU, {asked:?})");
}

/// Takes out the title's limit on the camera's turn between two frames. It
/// shortens the motion vectors of a fast turn, and upscaling and frame
/// generation then smear or double the picture. This is the title's own other
/// way, one flag of its motion blur settings: the blur alone is then told of
/// the fast turn, and may look different above the limit. Only where the player
/// asks for it with `XIAOHU_TURN_LIMIT=0` (alias `VICTORY_TURN_LIMIT=0`): the
/// two pictures were not compared in the game yet. Call before the title runs.
pub fn turn_limit(blake3_hex: &str, base: usize) {
    let raw = std::env::var("XIAOHU_TURN_LIMIT")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var("VICTORY_TURN_LIMIT")
                .ok()
                .filter(|v| !v.trim().is_empty())
        });
    if !turn_limit_lifted(raw.as_deref()) {
        return;
    }
    let Some(l) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.turn_limit) else {
        tracing::warn!("hook: none for this build (turn limit): the motion vectors of fast turns stay short");
        return;
    };
    // SAFETY: the table is for this exact image (its hash), mapped at `base`,
    // and no title code runs yet; the bytes are checked before they change.
    match unsafe { xiaohu_loader::patch(base + l.rva, l.old, l.new) } {
        Ok(()) => tracing::info!("hook: motion vectors follow the camera through fast turns (title+{:#x})", l.rva),
        Err(e) => tracing::warn!(
            "hook: the turn limit at title+{:#x} not patched: {e}; the motion vectors of fast turns stay short",
            l.rva
        ),
    }
}

/// Whether `XIAOHU_TURN_LIMIT`'s value takes the limit out: an off word only.
fn turn_limit_lifted(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

#[cfg(test)]
#[test]
fn the_turn_limit_stays_unless_an_off_word_asks() {
    for kept in [None, Some(""), Some(" "), Some("1"), Some("on"), Some("maybe")] {
        assert!(!turn_limit_lifted(kept), "{kept:?}");
    }
    for lifted in ["0", " off ", "False", "no"] {
        assert!(turn_limit_lifted(Some(lifted)), "{lifted}");
    }
}

/// Mip streaming's decisions as they were, for the diagnostics counts
/// (`xiaohu_gpu::texevents::mips`): add entry, eligible, lower caps,
/// records' expiry, handle release, record init, owner band (the swap-in's
/// count is taken by its replacement, `crate::mips`).
#[cfg(feature = "diagnostics")]
static MIP_COUNTS: [AtomicUsize; 7] = [const { AtomicUsize::new(0) }; 7];

/// # Safety
/// Slot `i` of [`MIP_COUNTS`] holds the function as it was, of type `F`.
#[cfg(feature = "diagnostics")]
unsafe fn mip_original<F: Copy>(i: usize) -> F {
    let at = MIP_COUNTS[i].load(Ordering::Acquire);
    // SAFETY: by the contract, a function pointer of type `F`.
    unsafe { std::mem::transmute_copy(&at) }
}

/// In place of `tex_mip_job_add_entry_q(job, texinfo, target, prio)`:
/// four register arguments, nothing read above its return address; `rax`
/// (0 added, 1 the job's pages, 2 its ring) passed back.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_add_entry(job: u64, texinfo: u64, target: u64, prio: u64) -> u64 {
    use xiaohu_hle::texevents::mips;
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 = unsafe { mip_original(0) };
    let queued = mips::queued(texinfo as usize);
    let outcome = original(job, texinfo, target, prio);
    mips::asked(texinfo as usize, target as u8, queued, outcome as u32);
    outcome
}

/// In place of `tex_mip_request_eligible_q(class, slot, job, target,
/// force)`: the fifth argument is on the stack and is passed on there;
/// the result is al.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_eligible(class: u64, slot: u64, job: u64, target: u64, force: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64, u64, u64, u64, u64) -> u64 = unsafe { mip_original(1) };
    let result = original(class, slot, job, target, force);
    xiaohu_hle::texevents::mips::eligible(
        class as u32,
        slot as u16,
        job as usize,
        target as u8,
        force as u8 != 0,
        result as u8 != 0,
    );
    result
}

/// In place of `tex_stream_budget_lower_caps(&saved, shortfall, lo, hi)`.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_lower_caps(saved: u64, shortfall: u64, lo: u64, hi: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 = unsafe { mip_original(2) };
    let read = || {
        if saved == 0 {
            return 0;
        }
        // SAFETY: the title's i64 the function adds to, alive through its call.
        unsafe { (saved as *const i64).read_unaligned() }
    };
    let before = read();
    let result = original(saved, shortfall, lo, hi);
    xiaohu_hle::texevents::mips::lowered(shortfall as i64, read().wrapping_sub(before));
    result
}

/// In place of `tex_stream_records_expire_q(map)`: the thread marked while
/// it runs.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_expire(map: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64) -> u64 = unsafe { mip_original(3) };
    xiaohu_hle::texevents::mips::expiring(true);
    let result = original(map);
    xiaohu_hle::texevents::mips::expiring(false);
    result
}

/// In place of `tex_stream_handle_release(&handle)`: a live handle counted
/// before the call (which clears it).
#[cfg(feature = "diagnostics")]
extern "system" fn mip_release(handle: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64) -> u64 = unsafe { mip_original(4) };
    // SAFETY: the title's handle dword, alive through its own call.
    if handle != 0 && unsafe { (handle as *const u32).read_unaligned() } & 0x1FFF_FFFF != 0 {
        xiaohu_hle::texevents::mips::released();
    }
    original(handle)
}

/// In place of `tex_stream_record_init_q`: seven arguments, the last three
/// on the stack (the sixth a float, passed on by its bits).
#[cfg(feature = "diagnostics")]
extern "system" fn mip_record_init(a: u64, b: u64, c: u64, d: u64, e: u64, f: u64, g: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64, u64, u64, u64, u64, u64, u64) -> u64 = unsafe { mip_original(5) };
    xiaohu_hle::texevents::mips::record_made();
    original(a, b, c, d, e, f, g)
}

/// In place of `tex_stream_owner_set_band(owner, band)`: the owner's band
/// (+13 bits 4-6) read before the call.
#[cfg(feature = "diagnostics")]
extern "system" fn mip_set_band(owner: u64, band: u64) -> u64 {
    // SAFETY: the function as it was (`mip_counts`).
    let original: extern "system" fn(u64, u64) -> u64 = unsafe { mip_original(6) };
    // SAFETY: the title's owner, alive through its own call.
    let old = if owner != 0 { (unsafe { (owner as *const u8).add(13).read() } >> 4) & 7 } else { 4 };
    xiaohu_hle::texevents::mips::band_set(old, band as u8);
    original(owner, band)
}

/// Diagnostics builds: detours mip streaming's decisions and the stream
/// records' life in the image at `base`, if it is a build we have them
/// for, for the counts that follow each mip slot and the stream memory's
/// state (`xiaohu_gpu::texevents::mips`). Call before the title runs.
#[cfg(feature = "diagnostics")]
pub fn mip_counts(blake3_hex: &str, base: usize) {
    let Some(m) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.mip_counts) else {
        tracing::debug!("hook: none for this build (mip counts): mip slots are not followed");
        return;
    };
    xiaohu_hle::texevents::mips::hooked(xiaohu_hle::texevents::mips::Globals {
        slots: base + m.slots,
        classes: base + m.classes,
        limits: base + m.limits,
        starved: base + m.starved,
        pressure: base + m.pressure,
        reserve: base + m.reserve,
        used: base + m.used,
        budget: base + m.budget,
        step: base + m.step,
        view: base + m.view,
        scales: base + m.scales,
        mip_bias: base + m.mip_bias,
        motion: base + m.motion,
    });
    let detours: [(&str, &xiaohu_game::hooks::Function, usize); 7] = [
        ("tex_mip_job_add_entry_q", &m.add_entry, mip_add_entry as *const () as usize),
        ("tex_mip_request_eligible_q", &m.eligible, mip_eligible as *const () as usize),
        ("tex_stream_budget_lower_caps", &m.lower_caps, mip_lower_caps as *const () as usize),
        ("tex_stream_records_expire_q", &m.expire, mip_expire as *const () as usize),
        ("tex_stream_handle_release", &m.release, mip_release as *const () as usize),
        ("tex_stream_record_init_q", &m.record_init, mip_record_init as *const () as usize),
        ("tex_stream_owner_set_band", &m.set_band, mip_set_band as *const () as usize),
    ];
    for (i, (name, f, hook)) in detours.into_iter().enumerate() {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, &MIP_COUNTS[i]) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (mip counts)", f.rva),
            Err(e) => tracing::debug!("hook: {name} at title+{:#x} not placed: {e} (mip counts)", f.rva),
        }
    }
}

/// `tex_bink_writeback_frame_planes` as it was, and where its player's
/// fields are (`xiaohu_game::hooks::VideoPlanes`).
static WRITEBACK: AtomicUsize = AtomicUsize::new(0);
static VIDEO_FIELDS: [AtomicUsize; 11] = [const { AtomicUsize::new(0) }; 11];

/// In place of `tex_bink_writeback_frame_planes(player)`: the function
/// itself (it only writes cache lines back), then, as it decides, the
/// present planes of the set just decoded are told to the texture events
/// (`xiaohu_gpu::texevents::video_written`) with their window-A pointers,
/// or why it did nothing. Wrapped: one argument in rcx, nothing read above
/// its return address; the other argument registers are passed on as they
/// come and `rax` is passed back.
extern "system" fn planes_written_back(player: u64, b: u64, c: u64, d: u64) -> u64 {
    use xiaohu_hle::texevents::VideoSkip;
    // SAFETY: the function as it was.
    let original: extern "system" fn(u64, u64, u64, u64) -> u64 =
        unsafe { std::mem::transmute(WRITEBACK.load(Ordering::Acquire)) };
    let result = original(player, b, c, d);
    let field = |i: usize| VIDEO_FIELDS[i].load(Ordering::Relaxed);
    let [
        no_textures_at,
        state_at,
        playing,
        set_at,
        sets_at,
        set_stride,
        plane_stride,
        sets,
        planes,
        movie_at,
        movie_frame_at,
    ] = std::array::from_fn(field);
    let p = player as *const u8;
    if p.is_null() {
        return result;
    }
    // SAFETY: the player the title passed, alive through its own call; the
    // offsets are the build's (`VideoPlanes`).
    let (no_textures, state) = unsafe { (p.add(no_textures_at).read(), p.add(state_at).read()) };
    if no_textures != 0 {
        xiaohu_hle::texevents::video_skipped(VideoSkip::NoTextures);
        return result;
    }
    if usize::from(state) != playing {
        xiaohu_hle::texevents::video_skipped(VideoSkip::NotPlaying);
        return result;
    }
    // SAFETY: as above.
    let set = unsafe { p.add(set_at).cast::<u32>().read_unaligned() };
    if set as usize >= sets {
        xiaohu_hle::texevents::video_skipped(VideoSkip::SetIndex);
        return result;
    }
    // Which picture it is matters to `XIAOHU_VIDEO_HELD_PICTURE` alone: not read without it.
    static HELD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let asked = *HELD.get_or_init(|| {
        xiaohu_core::switch::on_either("XIAOHU_VIDEO_HELD_PICTURE", "VICTORY_VIDEO_HELD_PICTURE")
    });
    let movie = if asked {
        // SAFETY: as above; the title read this number of the movie right ahead
        // of the call this stands in for.
        unsafe {
            let movie = p.add(movie_at).cast::<usize>().read_unaligned();
            (movie != 0).then(|| (movie, (movie as *const u8).add(movie_frame_at).cast::<u32>().read_unaligned()))
        }
    } else {
        None
    };
    if xiaohu_hle::texevents::texevents_fast() && planes <= 8 {
        let mut present = [(0u32, 0usize); 8];
        let mut n = 0usize;
        for plane in 0..planes {
            // SAFETY: as above: the set's planes, 16 bytes each.
            let (buffer, allocate) = unsafe {
                let at = p.add(sets_at + set_stride * set as usize + plane_stride * plane);
                (at.cast::<u64>().read_unaligned(), at.add(8).cast::<u32>().read_unaligned())
            };
            if allocate != 0 && buffer != 0 {
                present[n] = (plane as u32, buffer as usize);
                n += 1;
            }
        }
        xiaohu_hle::texevents::video_written(pager_windows(), player as usize, set, movie, &present[..n]);
    } else {
        let mut present = Vec::with_capacity(planes);
        for plane in 0..planes {
            // SAFETY: as above: the set's planes, 16 bytes each.
            let (buffer, allocate) = unsafe {
                let at = p.add(sets_at + set_stride * set as usize + plane_stride * plane);
                (at.cast::<u64>().read_unaligned(), at.add(8).cast::<u32>().read_unaligned())
            };
            if allocate != 0 && buffer != 0 {
                present.push((plane as u32, buffer as usize));
            }
        }
        xiaohu_hle::texevents::video_written(pager_windows(), player as usize, set, movie, &present);
    }
    result
}

/// Detours the video player's write-back of a decoded frame's planes in
/// the image at `base`, if it is a build we have it for and the pager's
/// windows are known (`streamed_final` placed its detours: the plane
/// pointers are window-A addresses): each plane of the set just decoded
/// goes up whole into the host textures at its window-B address
/// (`xiaohu_gpu::texevents`). Call after `streamed_final`, before the
/// title runs.
pub fn video_planes(blake3_hex: &str, base: usize) {
    let Some(v) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.video_planes) else {
        tracing::warn!("hook: none for this build (video planes): video planes get no statement of their write-back (texture events)");
        return;
    };
    if WINDOW_GLOBALS[0].load(Ordering::Relaxed) == 0 {
        tracing::warn!(
            "hook: tex_bink_writeback_frame_planes not placed: the pager's windows are not known; video \
             planes get no statement of their write-back (texture events)"
        );
        return;
    }
    let fields = [
        v.no_textures_at,
        v.state_at,
        usize::from(v.playing),
        v.set_at,
        v.sets_at,
        v.set_stride,
        v.plane_stride,
        v.sets as usize,
        v.planes as usize,
        v.movie_at,
        v.movie_frame_at,
    ];
    for (slot, value) in VIDEO_FIELDS.iter().zip(fields) {
        slot.store(value, Ordering::Relaxed);
    }
    let f = &v.writeback;
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`, and no title code runs yet.
    match unsafe {
        xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, planes_written_back as *const () as usize, &WRITEBACK)
    } {
        Ok(()) => tracing::debug!("hook: tex_bink_writeback_frame_planes at title+{:#x} (texture events)", f.rva),
        Err(e) => tracing::warn!(
            "hook: tex_bink_writeback_frame_planes at title+{:#x} not placed: {e}; video planes get no \
             statement of their write-back (texture events)",
            f.rva
        ),
    }
}

/// TEMPORARY (phone audio): `aud_speech_line_play_q` and the two speech
/// prepares as they were.
#[cfg(feature = "diagnostics")]
static LINE_PLAY: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
static PREPARE_SOUND: AtomicUsize = AtomicUsize::new(0);
#[cfg(feature = "diagnostics")]
static PREPARE_WITH_DSP: AtomicUsize = AtomicUsize::new(0);

/// A title string of at most 96 bytes, or `-` for a null pointer.
#[cfg(feature = "diagnostics")]
fn title_str(at: usize) -> String {
    if at == 0 {
        return "-".into();
    }
    // SAFETY: a string the title reads in the same function.
    let bytes = (0..96).map(|i| unsafe { ((at + i) as *const u8).read() }).take_while(|&b| b != 0);
    String::from_utf8_lossy(&bytes.collect::<Vec<_>>()).into_owned()
}

/// In place of `aud_speech_line_play_q(line, params)`: the function, and a
/// line naming the line, its volume type and route, the player index the
/// route set, the result and the speech sound and owner it made, which the
/// prepare lines name.
#[cfg(feature = "diagnostics")]
extern "system" fn speech_line_play(line: usize, params: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize) -> u64 = unsafe { std::mem::transmute(LINE_PLAY.load(Ordering::Acquire)) };
    // SAFETY: the title's line and its sound parameters, which the function reads.
    let ((context, other, kind), route, player) = unsafe {
        let desc = ((line + 48) as *const usize).read();
        let names = if desc == 0 {
            ("-".to_string(), "-".to_string(), u32::MAX)
        } else {
            (
                title_str((desc as *const usize).read()),
                title_str(((desc + 8) as *const usize).read()),
                ((desc + 16) as *const u32).read(),
            )
        };
        (names, ((params + 96) as *const u32).read(), ((params + 404) as *const u8).read())
    };
    let result = original(line, params);
    // SAFETY: as above; the sound the function stored, live unless its state is 6.
    let (sound, owner) = unsafe {
        let sound = ((line + 24) as *const usize).read();
        let live = sound != 0 && ((sound + 532) as *const u32).read() != 6;
        (sound, if live { ((sound + 456) as *const usize).read() } else { 0 })
    };
    tracing::debug!(
        %context,
        %other,
        volume_type = kind,
        route = format_args!("{route:#010x}"),
        player,
        played = result as u8,
        sound = format_args!("{sound:#x}"),
        owner = format_args!("{owner:#x}"),
        "speech line"
    );
    result
}

/// The last result each speech owner's prepare gave, by function.
#[cfg(feature = "diagnostics")]
fn speech_prepared(which: &'static str, owner: usize, slot: usize, result: u32) {
    static LAST: std::sync::Mutex<Option<std::collections::HashMap<(&'static str, usize), u32>>> = std::sync::Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let before = last.get_or_insert_with(Default::default).insert((which, owner), result);
    if before != Some(result) {
        tracing::debug!(
            owner = format_args!("{owner:#x}"),
            slot = format_args!("{slot:#x}"),
            before = ?before,
            result,
            "speech {which}: result changed (0 ready, 1 pending, 2 failed)"
        );
    }
}

#[cfg(feature = "diagnostics")]
extern "system" fn speech_prepare_sound(owner: usize, slot: usize, a3: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { std::mem::transmute(PREPARE_SOUND.load(Ordering::Acquire)) };
    let result = original(owner, slot, a3);
    speech_prepared("prepare", owner, slot, result as u32);
    result
}

#[cfg(feature = "diagnostics")]
extern "system" fn speech_prepare_with_dsp(owner: usize, slot: usize, a3: usize) -> u64 {
    // SAFETY: the function as it was.
    let original: extern "system" fn(usize, usize, usize) -> u64 = unsafe { std::mem::transmute(PREPARE_WITH_DSP.load(Ordering::Acquire)) };
    let result = original(owner, slot, a3);
    speech_prepared("prepare with DSP presets", owner, slot, result as u32);
    result
}

/// TEMPORARY (phone audio): detours the title's speech line play and its
/// speech prepares, in a diagnostics build, to log what each line does.
/// Call before the title runs.
#[cfg(feature = "diagnostics")]
pub fn speech(blake3_hex: &str, base: usize) {
    let Some(s) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.speech) else {
        tracing::warn!("hook: none for this build (speech): no speech lines are logged");
        return;
    };
    let hooks: [(&str, xiaohu_game::hooks::Function, usize, &AtomicUsize); 3] = [
        ("aud_speech_line_play_q", s.line_play, speech_line_play as *const () as usize, &LINE_PLAY),
        ("aud_speech_prepare_sound_q", s.prepare_sound, speech_prepare_sound as *const () as usize, &PREPARE_SOUND),
        ("aud_speech_prepare_with_dsp_q", s.prepare_with_dsp, speech_prepare_with_dsp as *const () as usize, &PREPARE_WITH_DSP),
    ];
    for (name, f, hook, original) in hooks {
        // SAFETY: the table is for this exact image (its hash), mapped at
        // `base`, and no title code runs yet.
        match unsafe { xiaohu_loader::detour(base + f.rva, f.entry, f.rip_relative, hook, original) } {
            Ok(()) => tracing::debug!("hook: {name} at title+{:#x} (speech lines)", f.rva),
            Err(e) => tracing::warn!("hook: {name} at title+{:#x} not placed: {e} (speech lines)", f.rva),
        }
    }
}

/// Patches the early-return audio lock leak in `aud_mix_output_streams_q`
/// (`title+0x5267747` -> `title+0x5267c7f`), preventing the frame-82
/// `0x80000003` (`title+0x4dcbc9d`) audio crash. Strictly fail-closed: only
/// writes when the build hash, unlocking epilogue bytes, and exact original
/// `je rel32` bytes all match. Call before the title runs.
pub fn audio_lock_fix(blake3_hex: &str, base: usize) {
    let Some(fix) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.audio_lock_fix) else {
        tracing::debug!("hook: none for this build (audio lock-leak fix)");
        return;
    };
    // SAFETY: mapped title image verified by BLAKE3 hash; no title code runs yet.
    let epilogue_matches = unsafe {
        std::slice::from_raw_parts(
            (base + fix.epilogue_rva) as *const u8,
            fix.epilogue_bytes.len(),
        ) == fix.epilogue_bytes
    };
    if !epilogue_matches {
        tracing::warn!(
            epilogue = format_args!("{:#x}", fix.epilogue_rva),
            "hook: audio lock-leak epilogue bytes mismatch; skipping patch"
        );
        return;
    }
    // SAFETY: `xiaohu_loader::patch` verifies `fix.old` byte-for-byte before writing.
    match unsafe { xiaohu_loader::patch(base + fix.branch_rva, &fix.old, &fix.new) } {
        Ok(()) => tracing::info!(
            branch = format_args!("{:#x}", fix.branch_rva),
            target = format_args!("{:#x}", fix.epilogue_rva),
            "hook: patched aud_mix_output_streams_q early return to unlock audio mutex"
        ),
        Err(e) => tracing::warn!(
            "hook: audio lock-leak branch at title+{:#x} not patched: {e}",
            fix.branch_rva
        ),
    }
}

/// Detours the title's spatial audio endpoint initializer
/// (`xiaohu_game::hooks::SpatialAudioInit`) to diagnose COM failures on the
/// default endpoint and fall back to a working spatial render endpoint.
/// Call before the title runs.
pub fn spatial_audio_init(blake3_hex: &str, base: usize) {
    let Some(spec) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.spatial_audio_init.as_ref()) else {
        tracing::debug!("hook: none for this build (spatial audio fallback)");
        return;
    };
    // SAFETY: `spec` is looked up by this image's BLAKE3 hash and no title
    // thread runs yet.
    match unsafe { xiaohu_hle::spatial_fallback::install(base, spec) } {
        Ok(()) => tracing::debug!(
            "hook: spatial audio initializer at title+{:#x} hooked for COM diagnostics and endpoint fallback",
            spec.init.rva
        ),
        Err(e) => tracing::warn!(
            "hook: spatial audio initializer at title+{:#x} not hooked: {e}",
            spec.init.rva
        ),
    }
}

/// Startup outcome of the opt-in weather-cycle fix (`XIAOHU_WEATHER`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WeatherStatus {
    /// Default (`game`): title weather code left untouched.
    Game,
    /// `story`: verified entry hook placed on `CWeather::UpdateDynamic`.
    StoryApplied,
    /// `varied`: all six sites matched and were patched.
    VariedApplied,
    /// `story` or `varied` asked on a build other than retail 1.0.2.1.
    UnsupportedBuild(xiaohu_game::weather::WeatherMode),
    /// `story` or `varied` asked, but verified bytes did not match; nothing written.
    Differs(xiaohu_game::weather::WeatherMode),
    /// `story` or `varied` asked, but hooking or writing a site failed; nothing left patched.
    Failed(xiaohu_game::weather::WeatherMode),
}

/// Applies the opt-in weather fix (`XIAOHU_WEATHER=story|varied`) before any
/// title thread starts. Leaves the title untouched when `XIAOHU_WEATHER` is
/// `game` (default). Always verifies every target address/byte before writing
/// anything and logs one line describing what happened.
pub fn weather(blake3_hex: &str, base: usize, size: usize) -> WeatherStatus {
    use xiaohu_game::weather::WeatherMode;
    match xiaohu_hle::settings::weather_mode() {
        WeatherMode::Game => WeatherStatus::Game,
        WeatherMode::Story => {
            // SAFETY: mapped title image of `size` bytes at `base`; no title thread runs yet.
            match unsafe { xiaohu_hle::weather::install_story(blake3_hex, base, size) } {
                xiaohu_hle::weather::StoryInstall::Applied => {
                    tracing::info!(
                        "hook: weather follows story chapters and clears expired holds / stale locks; mission weather untouched (XIAOHU_WEATHER=story, after ZiZc3's VI-Patch 3.3)"
                    );
                    WeatherStatus::StoryApplied
                }
                xiaohu_hle::weather::StoryInstall::UnsupportedBuild => {
                    tracing::warn!(
                        "hook: XIAOHU_WEATHER=story left out: not for this game build (1.0.2.1 only)"
                    );
                    WeatherStatus::UnsupportedBuild(WeatherMode::Story)
                }
                xiaohu_hle::weather::StoryInstall::Differs(why) => {
                    tracing::warn!("hook: XIAOHU_WEATHER=story left out (nothing placed): {why}");
                    WeatherStatus::Differs(WeatherMode::Story)
                }
                xiaohu_hle::weather::StoryInstall::Failed(why) => {
                    tracing::warn!("hook: XIAOHU_WEATHER=story left out (hook failed): {why}");
                    WeatherStatus::Failed(WeatherMode::Story)
                }
            }
        }
        WeatherMode::Varied => {
            let Some(sites) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.weather) else {
                tracing::warn!("hook: XIAOHU_WEATHER=varied left out: no weather sites for this build");
                return WeatherStatus::UnsupportedBuild(WeatherMode::Varied);
            };
            // SAFETY: mapped title image of `size` bytes at `base`; no title thread runs yet.
            match unsafe { xiaohu_game::weather::apply(base, size, sites) } {
                xiaohu_game::weather::PatchOutcome::Applied => {
                    tracing::info!(
                        "hook: weather walks every weather type on the game clock; seasons and story chapters not followed (XIAOHU_WEATHER=varied, after ZiZc3's VI-Patch)"
                    );
                    WeatherStatus::VariedApplied
                }
                xiaohu_game::weather::PatchOutcome::Differs => {
                    tracing::warn!(
                        "hook: XIAOHU_WEATHER=varied left out: the title's bytes are not the ones expected (another build?)"
                    );
                    WeatherStatus::Differs(WeatherMode::Varied)
                }
                xiaohu_game::weather::PatchOutcome::Failed(why) => {
                    tracing::warn!("hook: XIAOHU_WEATHER=varied left out (reverted): {why}");
                    WeatherStatus::Failed(WeatherMode::Varied)
                }
            }
        }
    }
}

/// Startup outcome of the opt-in directional RT sun-shadow rate override
/// (`XIAOHU_SUN_SHADOW_RATE=4|2|1`, default `4` = unchanged).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SunShadowRateStatus {
    /// Default (`4`): title directional RT sun-shadow code left untouched.
    Default,
    /// `2` or `1`: all verified sites matched and were patched.
    Applied(xiaohu_game::sun_shadow::SunShadowRate),
    /// `2` or `1` asked on a build without verified sun-shadow sites.
    UnsupportedBuild(xiaohu_game::sun_shadow::SunShadowRate),
    /// `2` or `1` asked, but verified bytes did not match; nothing written.
    Differs(xiaohu_game::sun_shadow::SunShadowRate),
    /// `2` or `1` asked, but writing a site failed; every earlier site was reverted.
    Failed(xiaohu_game::sun_shadow::SunShadowRate),
}

/// Parses `XIAOHU_SUN_SHADOW_RATE` (or `VICTORY_SUN_SHADOW_RATE`), falling back
/// to `Quarter` (`4`, unchanged) with a warning on an unrecognized value.
pub fn parse_sun_shadow_rate_env(raw: Option<&std::ffi::OsStr>) -> xiaohu_game::sun_shadow::SunShadowRate {
    use xiaohu_game::sun_shadow::SunShadowRate;
    let Some(raw) = raw else {
        return SunShadowRate::Quarter;
    };
    let text = raw.to_string_lossy();
    match SunShadowRate::parse(&text) {
        Some(rate) => rate,
        None => {
            tracing::warn!(
                value = %text,
                "hook: unrecognized XIAOHU_SUN_SHADOW_RATE (expected 4, 2, or 1); keeping default 4 (unchanged)"
            );
            SunShadowRate::Quarter
        }
    }
}

/// Applies the opt-in directional RT sun-shadow rate override
/// (`XIAOHU_SUN_SHADOW_RATE=4|2|1`, alias `VICTORY_SUN_SHADOW_RATE`) before
/// any title thread starts. Leaves the title byte-identical when unset or `4`.
pub fn sun_shadow_rate(blake3_hex: &str, base: usize, size: usize) -> SunShadowRateStatus {
    use xiaohu_game::sun_shadow::SunShadowRate;
    let raw = std::env::var_os("XIAOHU_SUN_SHADOW_RATE")
        .or_else(|| std::env::var_os("VICTORY_SUN_SHADOW_RATE"));
    let rate = parse_sun_shadow_rate_env(raw.as_deref());
    if matches!(rate, SunShadowRate::Quarter) {
        return SunShadowRateStatus::Default;
    }
    let Some(build) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.sun_shadow) else {
        tracing::warn!(
            rate = rate.as_str(),
            "hook: XIAOHU_SUN_SHADOW_RATE left out: no verified sun-shadow sites for this build"
        );
        return SunShadowRateStatus::UnsupportedBuild(rate);
    };
    // SAFETY: mapped title image of `size` bytes at `base`; no title thread runs yet.
    match unsafe { xiaohu_game::sun_shadow::apply(base, size, build, rate) } {
        xiaohu_game::weather::PatchOutcome::Applied => {
            let n = build.sites_for(rate).len();
            match rate {
                SunShadowRate::Half => tracing::info!(
                    sites = n,
                    "hook: XIAOHU_SUN_SHADOW_RATE=2 applied ({n} sites): RTDistantShadow upgraded from 4x temporal upsample (1/16 RPP) to full half-res (1/4 RPP, 2x2 render px); RTShadow floor raised to 1/2 RPP across all buckets"
                ),
                SunShadowRate::Full => tracing::info!(
                    sites = n,
                    "hook: XIAOHU_SUN_SHADOW_RATE=1 applied ({n} sites): RTShadow upgraded to full 1.0 RPP across all buckets (with rt_directional_shadows=high/ultra); RTDistantShadow upgraded to full half-res (1/4 RPP, 2x2 render px)"
                ),
                SunShadowRate::Quarter => {}
            }
            SunShadowRateStatus::Applied(rate)
        }
        xiaohu_game::weather::PatchOutcome::Differs => {
            tracing::warn!(
                rate = rate.as_str(),
                "hook: XIAOHU_SUN_SHADOW_RATE left out: title bytes do not match expected build (nothing written)"
            );
            SunShadowRateStatus::Differs(rate)
        }
        xiaohu_game::weather::PatchOutcome::Failed(why) => {
            tracing::warn!(
                rate = rate.as_str(),
                "hook: XIAOHU_SUN_SHADOW_RATE left out (reverted): {why}"
            );
            SunShadowRateStatus::Failed(rate)
        }
    }
}

#[cfg(test)]
mod sun_shadow_overlap_tests {
    use super::{
        parse_sun_shadow_rate_env, SETTINGS_CAVE, SETTINGS_CAVE_LEN, SETTINGS_COPY,
        SETTINGS_COPY_LEN,
    };
    use xiaohu_game::sun_shadow::{SunShadowRate, RATE_1_SITES, RATE_2_SITES};

    #[test]
    fn sun_shadow_env_defaults_to_quarter_and_parses_rates() {
        assert_eq!(parse_sun_shadow_rate_env(None), SunShadowRate::Quarter);
        assert_eq!(
            parse_sun_shadow_rate_env(Some(std::ffi::OsStr::new("4"))),
            SunShadowRate::Quarter
        );
        assert_eq!(
            parse_sun_shadow_rate_env(Some(std::ffi::OsStr::new("2"))),
            SunShadowRate::Half
        );
        assert_eq!(
            parse_sun_shadow_rate_env(Some(std::ffi::OsStr::new("1"))),
            SunShadowRate::Full
        );
        assert_eq!(
            parse_sun_shadow_rate_env(Some(std::ffi::OsStr::new("bogus"))),
            SunShadowRate::Quarter
        );
    }

    #[test]
    fn sun_shadow_sites_do_not_overlap_output_or_ui_pool_patches() {
        let output_patches = [
            ("settings_copy", SETTINGS_COPY as usize, SETTINGS_COPY_LEN),
            ("settings_cave", SETTINGS_CAVE as usize, SETTINGS_CAVE_LEN),
            ("sdr_mode", 0x0615_C100, 16),
            ("temporal_scale", 0x028F_1E7E, 4),
            ("ui_pool_series_s", 0x0247_AD45, 5),
            ("ui_pool_series_x", 0x0247_AD4A, 5),
        ];
        for s in RATE_1_SITES.iter().chain(RATE_2_SITES.iter()) {
            for (name, rva, len) in output_patches {
                let apart = s.rva + s.len() <= rva || rva + len <= s.rva;
                assert!(apart, "sun_shadow site {:#x} overlaps {name} at {rva:#x}", s.rva);
            }
        }
    }

    #[test]
    fn rt_local_shadow_product_sites_do_not_overlap_output_or_ui_pool_patches() {
        let output_patches = [
            ("settings_copy", SETTINGS_COPY as usize, SETTINGS_COPY_LEN),
            ("settings_cave", SETTINGS_CAVE as usize, SETTINGS_CAVE_LEN),
            ("sdr_mode", 0x0615_C100, 16),
            ("temporal_scale", 0x028F_1E7E, 4),
            ("ui_pool_series_s", 0x0247_AD45, 5),
            ("ui_pool_series_x", 0x0247_AD4A, 5),
        ];
        for &(span_name, s_rva, s_len) in &xiaohu_game::rt_local_shadows::PATCH_SPANS {
            for (name, rva, len) in output_patches {
                let apart = s_rva + s_len <= rva || rva + len <= s_rva;
                assert!(apart, "{span_name} ({s_rva:#x}) overlaps {name} at {rva:#x}");
            }
        }
    }
}

/// Bridges `xiaohu-game`'s RT local shadow epilogue hook to `xiaohu-gpu`'s
/// D3D12 product-mode composite recorder.
#[cfg(windows)]
fn record_rt_shadow_product_cb(
    req: &xiaohu_game::rt_local_shadows::CompositeRequest,
) -> xiaohu_game::rt_local_shadows::CompositeOutcome {
    let args = xiaohu_gpu::rt_shadow_composite::PassArgs {
        list: req.list,
        packed_atlas: req.packed_atlas,
        target_atlas: req.target_atlas,
        secondary: req.secondary.map(|s| xiaohu_gpu::rt_shadow_composite::SecondaryArgs {
            primary_map: s.primary_map,
            secondary_map: s.secondary_map,
            secondary_atlas: s.secondary_atlas,
        }),
    };
    match xiaohu_gpu::rt_shadow_composite::record_product(&args) {
        xiaohu_gpu::rt_shadow_composite::PassOutcome::Skipped => {
            xiaohu_game::rt_local_shadows::CompositeOutcome::Skipped
        }
        xiaohu_gpu::rt_shadow_composite::PassOutcome::Unpacked => {
            xiaohu_game::rt_local_shadows::CompositeOutcome::Unpacked
        }
        xiaohu_gpu::rt_shadow_composite::PassOutcome::Composited => {
            xiaohu_game::rt_local_shadows::CompositeOutcome::Composited
        }
    }
}

/// Installs the verified local-light RT shadow unpack + product-mode composite
/// hooks when `XIAOHU_RT_SHADOW_PRODUCT=1` is enabled (default OFF).
/// Zero title bytes are touched when off.
pub fn rt_shadow_product(blake3_hex: &str, base: usize, size: usize) {
    if !xiaohu_gpu::rt_shadow_product() {
        return;
    }
    #[cfg(windows)]
    {
        if POST_FRAME_TOKEN.load(Ordering::Acquire) == 0 {
            tracing::warn!(
                "hook: XIAOHU_RT_SHADOW_PRODUCT=1 skipped (frame_post_frame_token hook absent; cannot reset per-frame flags safely)"
            );
            return;
        }
        // SAFETY: `base..base + size` is the mapped title PE image and no title thread has started.
        match unsafe {
            xiaohu_game::rt_local_shadows::install(
                blake3_hex,
                base,
                size,
                record_rt_shadow_product_cb,
            )
        } {
            xiaohu_game::rt_local_shadows::InstallOutcome::Installed => {
                RT_SHADOW_PRODUCT_INSTALLED.store(true, Ordering::Release);
                tracing::info!(
                    "hook: local-light RT shadow product-mode composite hooks installed (XIAOHU_RT_SHADOW_PRODUCT=1)"
                );
            }
            xiaohu_game::rt_local_shadows::InstallOutcome::UnsupportedBuild => {
                tracing::warn!(
                    "hook: XIAOHU_RT_SHADOW_PRODUCT=1 skipped (build not supported)"
                );
            }
            xiaohu_game::rt_local_shadows::InstallOutcome::Mismatch { site, rva } => {
                tracing::warn!(
                    site,
                    rva = format_args!("{rva:#x}"),
                    "hook: XIAOHU_RT_SHADOW_PRODUCT=1 skipped (signature mismatch; image untouched)"
                );
            }
            xiaohu_game::rt_local_shadows::InstallOutcome::Failed { site, error } => {
                tracing::warn!(
                    site,
                    error = %error,
                    "hook: XIAOHU_RT_SHADOW_PRODUCT=1 failed and rolled back"
                );
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (blake3_hex, base, size);
    }
}

#[cfg(test)]
mod weather_overlap_tests {
    use super::{SETTINGS_CAVE, SETTINGS_CAVE_LEN, SETTINGS_COPY, SETTINGS_COPY_LEN};

    #[test]
    fn weather_sites_do_not_overlap_output_or_ui_pool_patches() {
        let output_patches = [
            ("settings_copy", SETTINGS_COPY as usize, SETTINGS_COPY_LEN),
            ("settings_cave", SETTINGS_CAVE as usize, SETTINGS_CAVE_LEN),
            ("sdr_mode", 0x0615_C100, 16),
            ("temporal_scale", 0x028F_1E7E, 4),
            ("ui_pool_series_s", 0x0247_AD45, 5),
            ("ui_pool_series_x", 0x0247_AD4A, 5),
        ];
        let mut weather_ranges: Vec<(String, usize, usize)> = xiaohu_game::weather::SITES
            .iter()
            .map(|s| (format!("weather varied site {:#x}", s.rva), s.rva, s.len()))
            .collect();
        weather_ranges.push((
            format!("weather story hook {:#x}", xiaohu_game::weather::STORY_HOOK_RVA),
            xiaohu_game::weather::STORY_HOOK_RVA,
            xiaohu_game::weather::STORY_HOOK_PROLOGUE.len(),
        ));
        for (w_name, w_rva, w_len) in weather_ranges {
            for (name, rva, len) in output_patches {
                let apart = w_rva + w_len <= rva || rva + len <= w_rva;
                assert!(apart, "{w_name} overlaps {name} at {rva:#x}");
            }
        }
    }
}

#[cfg(test)]
mod audio_lock_fix_tests {
    #[test]
    fn retail_audio_lock_fix_branch_targets_match_epilogue() {
        const RETAIL_BUILD: &str =
            "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
        let fix = xiaohu_game::hooks::hooks(RETAIL_BUILD)
            .and_then(|h| h.audio_lock_fix)
            .expect("retail build must carry audio_lock_fix");
        assert_eq!(&fix.old[..2], &[0x0F, 0x84]);
        assert_eq!(&fix.new[..2], &[0x0F, 0x84]);
        let next_ip = fix.branch_rva + 6;
        let old_rel = i32::from_le_bytes(fix.old[2..6].try_into().unwrap()) as isize;
        let new_rel = i32::from_le_bytes(fix.new[2..6].try_into().unwrap()) as isize;
        assert_eq!(next_ip.wrapping_add_signed(old_rel), 0x526_7CFB);
        assert_eq!(next_ip.wrapping_add_signed(new_rel), fix.epilogue_rva);
        assert_eq!(fix.epilogue_rva, 0x526_7C7F);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DirectWaitOutcome, FENCE_WAIT_TIMEOUT_LONG_MS, FENCE_WAIT_TIMEOUT_SHORT_MS,
        FENCE_WAIT_WATCHDOG_MS, fence_reached, first_other_code, map_upscaler_mode, parse_fence_wait_long,
        run_direct_wait_loop,
    };

    #[test]
    fn own_upscaler_sizes_are_refused_both_when_either_entry_is_other_code() {
        use xiaohu_game::hooks::Function;
        let render = Function { rva: 0, entry: &[0xC5, 0xFA, 0x10, 0x81, 0x90, 0, 0, 0], rip_relative: &[] };
        let resolve = Function { rva: 8, entry: &[0xC5, 0xFA, 0x10, 0x89, 0x94, 0, 0, 0], rip_relative: &[] };
        let mut image = [0u8; 16];
        image[..8].copy_from_slice(render.entry);
        image[8..].copy_from_slice(resolve.entry);
        let base = image.as_ptr() as usize;
        assert!(first_other_code(base, &[&render, &resolve]).is_none());
        // Only the second differs: the first is not placed either.
        image[8] = 0xCC;
        let base = image.as_ptr() as usize;
        assert_eq!(first_other_code(base, &[&render, &resolve]).map(|f| f.rva), Some(8));
        image[8] = 0xC5;
        image[0] = 0xCC;
        let base = image.as_ptr() as usize;
        assert_eq!(first_other_code(base, &[&render, &resolve]).map(|f| f.rva), Some(0));
    }

    #[test]
    fn fence_wait_uses_the_titles_wrapping_comparison() {
        assert!(fence_reached(42, 42));
        assert!(!fence_reached(41, 42));
        assert!(fence_reached(1, u64::MAX - 1));
        assert!(!fence_reached(0x0080_0000_0000_0000, 0));
    }

    #[test]
    fn fence_wait_timeout_avoids_1ms_timer_polling_and_stays_bounded() {
        const {
            assert!(FENCE_WAIT_TIMEOUT_LONG_MS >= 16);
            assert!(FENCE_WAIT_TIMEOUT_LONG_MS <= 100);
            assert!(FENCE_WAIT_TIMEOUT_SHORT_MS == 1);
        }
    }

    #[test]
    fn fence_wait_long_switch_defaults_on_and_accepts_zero_or_off() {
        assert!(parse_fence_wait_long(None, None));
        assert!(parse_fence_wait_long(Some(""), Some("")));
        assert!(parse_fence_wait_long(Some("1"), None));
        assert!(parse_fence_wait_long(Some("on"), None));
        assert!(!parse_fence_wait_long(Some("0"), None));
        assert!(!parse_fence_wait_long(Some(" off "), None));
        assert!(!parse_fence_wait_long(Some("false"), None));
        assert!(!parse_fence_wait_long(Some("NO"), None));
        assert!(!parse_fence_wait_long(None, Some("0")));
        assert!(parse_fence_wait_long(Some("1"), Some("0")));
        assert!(!parse_fence_wait_long(Some("0"), Some("1")));
    }

    #[test]
    fn fence_wake_direct_loop_counts_missed_wakes_separately_from_unchanged_timeouts() {
        use std::cell::Cell;
        const {
            assert!(FENCE_WAIT_WATCHDOG_MS >= 250);
        }
        // Step 1: timeout while value is unchanged (long GPU wait, NOT a missed wake).
        // Step 2: timeout while value advanced to an intermediate value (missed wake!).
        // Step 3: normal wake reaching expected (no missed wake).
        let steps = [(false, 10u64), (false, 11u64), (true, 12u64)];
        let idx = Cell::new(0usize);
        let current = Cell::new(10u64);
        let mut missed_log = Vec::new();
        let (outcome, timeouts, missed) = run_direct_wait_loop(
            current.get(),
            12,
            |_prev| {
                let i = idx.get();
                let (woken, next_val) = steps[i];
                idx.set(i + 1);
                current.set(next_val);
                Ok(woken)
            },
            || current.get(),
            |prev, cur| missed_log.push((prev, cur)),
        );
        assert_eq!(outcome, DirectWaitOutcome::Reached { woken: true });
        assert_eq!(timeouts, 2);
        assert_eq!(missed, 1);
        assert_eq!(missed_log, vec![(10, 11)]);

        // Timeout where value reached expected without being woken: counts missed wake + !woken.
        let cur2 = Cell::new(20u64);
        let mut missed2 = Vec::new();
        let (outcome2, timeouts2, missed_count2) = run_direct_wait_loop(
            cur2.get(),
            25,
            |_prev| {
                cur2.set(25);
                Ok(false)
            },
            || cur2.get(),
            |prev, cur| missed2.push((prev, cur)),
        );
        assert_eq!(outcome2, DirectWaitOutcome::Reached { woken: false });
        assert_eq!(timeouts2, 0);
        assert_eq!(missed_count2, 1);
        assert_eq!(missed2, vec![(20, 25)]);

        // u64::MAX sentinel triggers fallback immediately.
        let (outcome3, timeouts3, missed_count3) = run_direct_wait_loop(
            0,
            1,
            |_| Ok(true),
            || u64::MAX,
            |_, _| panic!("sentinel must not count as missed wake"),
        );
        assert_eq!(outcome3, DirectWaitOutcome::Fallback);
        assert_eq!(timeouts3, 0);
        assert_eq!(missed_count3, 0);

        // WaitOnAddress error triggers fallback immediately without checking the value.
        let (outcome4, timeouts4, missed_count4) = run_direct_wait_loop(
            0,
            1,
            |_| Err(87),
            || panic!("error must fall back before loading"),
            |_, _| panic!("error must not count as missed wake"),
        );
        assert_eq!(outcome4, DirectWaitOutcome::Fallback);
        assert_eq!(timeouts4, 0);
        assert_eq!(missed_count4, 0);
    }

    #[test]
    fn map_upscaler_mode_handles_series_s_fallback_and_pc_upscaler() {
        // Without a PC upscaler answering, Series S native mode 7 falls back to TAA2 (6).
        assert_eq!(map_upscaler_mode(7, 0x40, false), 6);
        assert_eq!(map_upscaler_mode(7, 0x00, false), 6);
        assert_eq!(map_upscaler_mode(6, 0x40, false), 6);

        // With a ready PC upscaler answering, mode 6 with cap bit 0x40 maps to 7,
        // mode 6 without cap bit stays 6, and native mode 7 stays 7.
        assert_eq!(map_upscaler_mode(6, 0x40, true), 7);
        assert_eq!(map_upscaler_mode(6, 0x00, true), 6);
        assert_eq!(map_upscaler_mode(7, 0x40, true), 7);

        // Unrelated modes remain unchanged in both directions.
        for mode in [0, 1, 5, 8] {
            assert_eq!(map_upscaler_mode(mode, 0x40, false), mode);
            assert_eq!(map_upscaler_mode(mode, 0x40, true), mode);
        }
    }

    #[test]
    fn cpui_global_table_per_block_lock_correctness_and_microbench() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Arc, Barrier};
        use std::time::Instant;

        // 1. Mutual exclusion per block + double-check prevents duplicate writes on same block.
        const BLOCKS: usize = 62;
        let written: Arc<Vec<AtomicBool>> = Arc::new((0..BLOCKS).map(|_| AtomicBool::new(false)).collect());
        let active_writers: Arc<Vec<AtomicUsize>> = Arc::new((0..BLOCKS).map(|_| AtomicUsize::new(0)).collect());
        let write_counts: Arc<Vec<AtomicUsize>> = Arc::new((0..BLOCKS).map(|_| AtomicUsize::new(0)).collect());
        let start_barrier = Arc::new(Barrier::new(8));

        let mut handles = Vec::new();
        for tid in 0..8usize {
            let w = Arc::clone(&written);
            let act = Arc::clone(&active_writers);
            let cnt = Arc::clone(&write_counts);
            let bar = Arc::clone(&start_barrier);
            handles.push(std::thread::spawn(move || {
                bar.wait();
                for step in 0..BLOCKS {
                    let b = (step + tid * 3) % BLOCKS;
                    super::global_table_bound_per_block(
                        b,
                        |idx| w[idx].load(Ordering::Acquire),
                        || {
                            if !w[b].load(Ordering::Acquire) {
                                let prev = act[b].fetch_add(1, Ordering::AcqRel);
                                assert_eq!(prev, 0, "concurrent rewrite on block {b}");
                                // Simulate setter work.
                                std::hint::black_box(b.wrapping_mul(17));
                                cnt[b].fetch_add(1, Ordering::Relaxed);
                                w[b].store(true, Ordering::Release);
                                act[b].fetch_sub(1, Ordering::AcqRel);
                            }
                            b as u64
                        },
                    );
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        for b in 0..BLOCKS {
            assert!(written[b].load(Ordering::Acquire));
            assert_eq!(write_counts[b].load(Ordering::Relaxed), 1, "block {b} rewritten != 1");
        }

        // 2. Nested re-entrancy (same block + ascending + descending) must never deadlock.
        let nested_written = [AtomicBool::new(false), AtomicBool::new(false), AtomicBool::new(false)];
        let is_w = |idx: usize| nested_written[idx].load(Ordering::Acquire);
        let r = super::global_table_bound_per_block(10, |_| is_w(1), || {
            // Same block re-entrancy
            super::global_table_bound_per_block(10, |_| is_w(1), || 1u64);
            // Ascending block
            super::global_table_bound_per_block(20, |_| is_w(2), || {
                nested_written[2].store(true, Ordering::Release);
                2u64
            });
            // Descending block
            super::global_table_bound_per_block(5, |_| is_w(0), || {
                nested_written[0].store(true, Ordering::Release);
                3u64
            });
            nested_written[1].store(true, Ordering::Release);
            42u64
        });
        assert_eq!(r, 42);
        assert!(nested_written.iter().all(|b| b.load(Ordering::Acquire)));

        // 3. 8-thread contention microbenchmark: 8 persistent threads x 80 frames x 16 blocks
        //    (each first bind does ~2 us of setter work, subsequent binds do ~0.3 us bind work).
        const FRAMES: usize = 80;
        const THREADS: usize = 8;
        const TEST_BLOCKS: usize = 16;

        fn spin_ns(ns: u64) {
            let t = Instant::now();
            while (t.elapsed().as_nanos() as u64) < ns {
                std::hint::spin_loop();
            }
        }

        // Legacy single global lock (no double-check)
        let legacy_lock = Arc::new(std::sync::Mutex::new(()));
        let w_legacy: Arc<Vec<AtomicBool>> = Arc::new((0..TEST_BLOCKS).map(|_| AtomicBool::new(false)).collect());
        let bar_start = Arc::new(Barrier::new(THREADS));
        let bar_end = Arc::new(Barrier::new(THREADS));
        let t0 = Instant::now();
        {
            let mut hs = Vec::new();
            for tid in 0..THREADS {
                let w = Arc::clone(&w_legacy);
                let l = Arc::clone(&legacy_lock);
                let bs = Arc::clone(&bar_start);
                let be = Arc::clone(&bar_end);
                hs.push(std::thread::spawn(move || {
                    for _ in 0..FRAMES {
                        if tid == 0 {
                            for b in w.iter() {
                                b.store(false, Ordering::Release);
                            }
                        }
                        bs.wait();
                        for k in 0..TEST_BLOCKS {
                            let b = (k + tid * 2) % TEST_BLOCKS;
                            if w[b].load(Ordering::Acquire) {
                                spin_ns(300);
                                continue;
                            }
                            let _g = l.lock().unwrap();
                            if !w[b].load(Ordering::Acquire) {
                                spin_ns(2_000);
                                w[b].store(true, Ordering::Release);
                            }
                            spin_ns(300);
                        }
                        be.wait();
                    }
                }));
            }
            for h in hs {
                h.join().unwrap();
            }
        }
        let legacy_us_per_frame = t0.elapsed().as_secs_f64() * 1e6 / FRAMES as f64;

        // Per-block lock + double-check
        let w_fast: Arc<Vec<AtomicBool>> = Arc::new((0..TEST_BLOCKS).map(|_| AtomicBool::new(false)).collect());
        let bar_start2 = Arc::new(Barrier::new(THREADS));
        let bar_end2 = Arc::new(Barrier::new(THREADS));
        let t1 = Instant::now();
        {
            let mut hs = Vec::new();
            for tid in 0..THREADS {
                let w = Arc::clone(&w_fast);
                let bs = Arc::clone(&bar_start2);
                let be = Arc::clone(&bar_end2);
                hs.push(std::thread::spawn(move || {
                    for _ in 0..FRAMES {
                        if tid == 0 {
                            for b in w.iter() {
                                b.store(false, Ordering::Release);
                            }
                        }
                        bs.wait();
                        for k in 0..TEST_BLOCKS {
                            let b = (k + tid * 2) % TEST_BLOCKS;
                            super::global_table_bound_per_block(
                                b,
                                |idx| w[idx].load(Ordering::Acquire),
                                || {
                                    if !w[b].load(Ordering::Acquire) {
                                        spin_ns(2_000);
                                        w[b].store(true, Ordering::Release);
                                    }
                                    spin_ns(300);
                                },
                            );
                        }
                        be.wait();
                    }
                }));
            }
            for h in hs {
                h.join().unwrap();
            }
        }
        let fast_us_per_frame = t1.elapsed().as_secs_f64() * 1e6 / FRAMES as f64;
        eprintln!(
            "CPUI_BENCH global_table_per_block_lock (8T x {TEST_BLOCKS} blocks/f): legacy={legacy_us_per_frame:.1} us/f fast={fast_us_per_frame:.1} us/f ({:.2}x)",
            legacy_us_per_frame / fast_us_per_frame.max(0.01)
        );
    }

    #[test]
    fn boot_pool_guard_switch_is_default_on() {
        use std::ffi::OsStr;
        assert!(super::parse_boot_pool_guard(None));
        assert!(super::parse_boot_pool_guard(Some(OsStr::new(""))));
        assert!(!super::parse_boot_pool_guard(Some(OsStr::new("0"))));
        assert!(!super::parse_boot_pool_guard(Some(OsStr::new("off"))));
        assert!(!super::parse_boot_pool_guard(Some(OsStr::new("false"))));
        assert!(!super::parse_boot_pool_guard(Some(OsStr::new("no"))));
        assert!(super::parse_boot_pool_guard(Some(OsStr::new("1"))));
        assert!(super::parse_boot_pool_guard(Some(OsStr::new(" true "))));
        assert!(super::parse_boot_pool_guard(Some(OsStr::new("ON"))));
        assert!(super::parse_boot_pool_guard(Some(OsStr::new("yes"))));
    }

    #[test]
    fn boot_pool_guard_defers_loading_flush_until_pools_ready() {
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        let ready = AtomicBool::new(false);
        let deferred = AtomicU64::new(0);
        let mut calls = 0u64;

        // Loading-screen path (bind_gfx = 1) before frame linear pools init: deferred.
        assert_eq!(
            super::boot_overlay_flush_dispatch(1, &ready, &deferred, || {
                calls += 1;
                42
            }),
            0
        );
        assert_eq!(calls, 0);
        assert_eq!(deferred.load(Ordering::Relaxed), 1);

        // Second loading tick while still uninitialized: still deferred.
        assert_eq!(
            super::boot_overlay_flush_dispatch(1, &ready, &deferred, || {
                calls += 1;
                42
            }),
            0
        );
        assert_eq!(calls, 0);
        assert_eq!(deferred.load(Ordering::Relaxed), 2);

        // Main-frame caller (bind_gfx = 0) does not bind global tables and passes straight through.
        assert_eq!(
            super::boot_overlay_flush_dispatch(0, &ready, &deferred, || {
                calls += 1;
                77
            }),
            77
        );
        assert_eq!(calls, 1);
        assert_eq!(deferred.load(Ordering::Relaxed), 2);

        // Once frame_linear_pools_init completes, loading-screen flushes pass through immediately.
        ready.store(true, Ordering::Release);
        assert_eq!(
            super::boot_overlay_flush_dispatch(1, &ready, &deferred, || {
                calls += 1;
                99
            }),
            99
        );
        assert_eq!(calls, 2);
        assert_eq!(deferred.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn boot_pool_guard_retail_signatures_are_valid() {
        let guard = xiaohu_game::hooks::hooks(super::RETAIL_BUILD)
            .and_then(|h| h.boot_pool_guard)
            .expect("retail build boot_pool_guard entry");
        assert_eq!(guard.pools_init.rva, 0x0CC_8170);
        assert_eq!(guard.overlay_flush.rva, 0x012_2190);
        assert!((5..=19).contains(&guard.pools_init.entry.len()));
        assert!((5..=19).contains(&guard.overlay_flush.entry.len()));
        assert!(guard.pools_init.rip_relative.is_empty());
        assert!(guard.overlay_flush.rip_relative.is_empty());
        assert_ne!(guard.pools_init.rva, guard.overlay_flush.rva);
    }
}

static GROUP_WAIT: AtomicUsize = AtomicUsize::new(0);
static GROUP_SIGNAL: AtomicUsize = AtomicUsize::new(0);

extern "system" fn group_wait(handle: usize) -> u32 {
    // The original one-argument title thunk supplies INFINITE to its bound import.
    let wait: extern "system" fn(usize) -> u32 =
        unsafe { std::mem::transmute(GROUP_WAIT.load(Ordering::Relaxed)) };
    if !xiaohu_gpu::mainwake::is_main() {
        return wait(handle);
    }
    xiaohu_gpu::mainwake::event('B', handle);
    let result = wait(handle);
    xiaohu_gpu::mainwake::event(if result == 0 { 'W' } else { 'F' }, handle);
    result
}

extern "system" fn group_signal(handle: usize) -> i32 {
    let signal: extern "system" fn(usize) -> i32 =
        unsafe { std::mem::transmute(GROUP_SIGNAL.load(Ordering::Relaxed)) };
    xiaohu_gpu::mainwake::event('S', handle);
    let result = signal(handle);
    if result == 0 {
        xiaohu_gpu::mainwake::event('X', handle);
    }
    result
}

pub fn mainwake(hash: &str, base: usize) -> Option<xiaohu_gpu::mainwake::Recorder> {
    use xiaohu_gpu::mainwake;
    if !mainwake::requested() || hash != RETAIL_BUILD {
        return None;
    }
    // The counter at group+0x48 just transitioned from 0x80000001.
    // RCX holds the event at group+0x50 at both sites. Start recording only
    // after both installs succeed. A partial install forwards the original call.
    GROUP_WAIT.store(base + 0x1784d0, Ordering::Relaxed);
    GROUP_SIGNAL.store(base + 0x5930, Ordering::Relaxed);
    // SAFETY: exact retail hash, byte-checked direct branches, before spawn_main.
    let result = unsafe {
        xiaohu_loader::call_site(base + 0x5098988, &[0xe8, 0x43, 0xfb, 0x0d, 0xfb], group_wait as *const () as usize)
            .and_then(|()| xiaohu_loader::jump_site(base + 0x500a24f, &[0xe9, 0xdc, 0xb6, 0xff, 0xfa], group_signal as *const () as usize))
    };
    if let Err(error) = result {
        tracing::warn!("mainwake hooks unavailable: {error}");
        return None;
    }
    mainwake::start()
}

const LETTERBOX_SITE: usize = 0x191_4942;
const LETTERBOX_GUARDS: [(usize, &[u8]); 3] = [
    (0x191_4932, &[0xC5, 0xFB, 0x10, 0x15, 0x92, 0xCD, 0xFA, 0x07]),
    (LETTERBOX_SITE, &[0xC5, 0xE8, 0x59, 0xC0]),
    (0x191_4946, &[0xC5, 0xF8, 0x13, 0x05, 0x8A, 0xCD, 0xFA, 0x07]),
];
/// `vxorps xmm0, xmm2, xmm2` — zeroes letterbox bar height in place of `vmulps xmm0, xmm2, xmm0`.
const LETTERBOX_ZERO: [u8; 4] = [0xC5, 0xE8, 0x57, 0xC2];

fn letterbox_supported(hash: &str, image_size: usize) -> bool {
    hash == RETAIL_BUILD
        && LETTERBOX_GUARDS
            .iter()
            .all(|(rva, bytes)| rva.saturating_add(bytes.len()) <= image_size)
}

fn letterbox_mismatch<'a>(
    read: impl Fn(usize, usize) -> &'a [u8],
) -> Option<(usize, &'a [u8], &'static [u8])> {
    LETTERBOX_GUARDS.iter().find_map(|&(rva, expected)| {
        let found = read(rva, expected.len());
        (found != expected).then_some((rva, found, expected))
    })
}

/// Opt-in startup patch to remove cinematic black letterbox bars
/// (`XIAOHU_NO_LETTERBOX`, alias `VICTORY_NO_LETTERBOX`, default OFF).
/// Zero title bytes are touched when off.
pub fn no_letterbox(blake3_hex: &str, base: usize, image_size: usize) {
    if !xiaohu_core::switch::on_either("XIAOHU_NO_LETTERBOX", "VICTORY_NO_LETTERBOX") {
        return;
    }
    if !letterbox_supported(blake3_hex, image_size) {
        tracing::warn!(
            "hook: XIAOHU_NO_LETTERBOX=1 skipped (unsupported build or image size)"
        );
        return;
    }
    // SAFETY: `base..base + image_size` is the mapped title PE image and every
    // guard range was bounds-checked above; no title thread has started yet.
    if let Some((rva, found, expected)) = letterbox_mismatch(|rva, len| unsafe {
        std::slice::from_raw_parts((base + rva) as *const u8, len)
    }) {
        tracing::warn!(
            rva = format_args!("{rva:#x}"),
            found = format_args!("{found:02x?}"),
            expected = format_args!("{expected:02x?}"),
            "hook: XIAOHU_NO_LETTERBOX=1 skipped (guard byte mismatch; image untouched)"
        );
        return;
    }
    // SAFETY: exact retail build, all guard bytes verified above, before title start.
    match unsafe { xiaohu_loader::patch(base + LETTERBOX_SITE, LETTERBOX_GUARDS[1].1, &LETTERBOX_ZERO) } {
        Ok(()) => tracing::info!(
            rva = format_args!("{LETTERBOX_SITE:#x}"),
            "hook: cinematic letterboxing disabled (XIAOHU_NO_LETTERBOX=1)"
        ),
        Err(error) => tracing::warn!(
            rva = format_args!("{LETTERBOX_SITE:#x}"),
            %error,
            "hook: XIAOHU_NO_LETTERBOX=1 failed to patch site"
        ),
    }
}

#[cfg(test)]
mod own_upscaler_size_tests {
    use super::{RETAIL_BUILD, own_sizes_if_both, own_upscaler_sizes};

    /// With the upscaler off and the render scale at 1/1, the title read address 0xc at
    /// title+0xbfb84c on every start (build 1.0.2.1). The title's own sizes are kept: the
    /// detours are not placed (at base 0, placing would read the image's code there) and no size
    /// of ours replaces the title's, whatever scale is asked. Nor is a frame reset asked for the
    /// scale: that reset alone, at the first frame, still ended every start of a player's.
    #[test]
    fn the_titles_own_sizes_are_kept_whatever_the_render_scale() {
        let mode = xiaohu_game::hooks::hooks(RETAIL_BUILD)
            .and_then(|h| h.upscaler_mode)
            .expect("build 1.0.2.1 upscaler mode");
        assert!(!own_upscaler_sizes(0, &mode));
        xiaohu_hle::dlss::ask_own_scale(Some((1, 1)));
        let kept = own_sizes_if_both(2560, 1440);
        let reset = xiaohu_hle::dlss::own_scale_pending(xiaohu_hle::dlss::OWN);
        xiaohu_hle::dlss::ask_own_scale(None);
        assert_eq!(kept, None);
        assert!(!reset, "a frame reset asked for a scale nothing reads");
    }

    #[test]
    fn no_letterbox_checks_build_size_and_guard_bytes() {
        assert!(super::letterbox_supported(RETAIL_BUILD, 0x200_0000));
        assert!(!super::letterbox_supported("deadbeef", 0x200_0000));
        assert!(!super::letterbox_supported(RETAIL_BUILD, 0x191_4946));

        assert!(super::letterbox_mismatch(|rva, len| {
            super::LETTERBOX_GUARDS
                .iter()
                .find(|&&(g, _)| g == rva)
                .map(|&(_, b)| &b[..len])
                .unwrap()
        }).is_none());

        let bad = [0x90u8; 4];
        let mismatch = super::letterbox_mismatch(|rva, len| {
            if rva == super::LETTERBOX_SITE {
                &bad[..len]
            } else {
                super::LETTERBOX_GUARDS
                    .iter()
                    .find(|&&(g, _)| g == rva)
                    .map(|&(_, b)| &b[..len])
                    .unwrap()
            }
        });
        assert_eq!(mismatch.map(|(rva, _, _)| rva), Some(super::LETTERBOX_SITE));
    }
}
