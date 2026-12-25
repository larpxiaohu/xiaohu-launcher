//! Recording threads default to the build maximum. `XIAOHU_SUBRENDER_WORKERS=auto`
//! opts into topology-based sizing.
//! Scheduling also works with the original five threads.
//!
//! The title records its parallel render phases on five threads, a count
//! compiled into it: its per-thread data are static arrays of five (by the
//! index byte in the thread's TLS block) or six (by index + flag, the
//! render thread first), addressed from some four thousand instructions,
//! and a setter called off those threads changes all six elements with
//! code written out six times. What is done about each, before the title
//! runs (the arrays first, the count last):
//!
//! 1. Every such array is moved to memory near the image with room behind
//!    it, and every instruction that addresses it is aimed there
//!    (`xiaohu_loader::move_data`, which finds them itself and refuses on
//!    a count the build's table does not give). The first elements stay as
//!    they are laid out, so the title's code for its own five is unchanged.
//! 2. An added thread gets an index byte the build never used
//!    (`xiaohu_game::subrender`, `added`), so its elements lie in that
//!    room, and the title's indexed code serves it as written.
//! 3. The setters that change "all six" are detoured to a thunk that runs
//!    each again for every added element (`xiaohu_loader`, `replay`), from
//!    the first start of the recording threads on.
//! 4. What the title counts or encodes by thread: the count itself, the
//!    index byte a thread is given, the waiter's tag in a task's budget
//!    word (the thread's number, so it stays in four bits), the ranks that
//!    have a page reservation, and the mask of slots its contexts take in
//!    the textures' state records (a byte: eight threads at most). A record
//!    has two pointers for each of five such slots; an added thread's are
//!    kept here, by the record's address (`track_cell`).
//! 5. Arrays inside objects (the particle manager's, the async queue's
//!    events, the render-phase objects' viewports): the object is made
//!    longer and the added elements lie behind its end, or the array is
//!    used at its end. Where the title builds or rewrites an array element
//!    by element, with code written out for five, the added elements are
//!    done right after its last (`xiaohu_loader::call_after`): the same
//!    call, or a copy of the last element where the title makes them alike.
//!
//! Each worker can use a graphics context and a compute context. Eight workers
//! plus the render thread need 17 indices, beyond the native pool of 12.
//! With extra workers, async compute defaults off. XIAOHU_TITLE_ASYNC_COMPUTE=1
//! selects the expanded context pool and state records in crate::subrender_async.
//!
//! Once installation may have changed the image, a failure stops startup.
//! Even with five threads, constructors and sized frees use the patched sizes.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use xiaohu_game::subrender::{Act, Built, By, Fill, Site, Subrender, Table};

mod schedule;

pub(crate) use schedule::{active as split_recording, bind_in_order, view_table_written};

/// Retail image BLAKE3 hash verified before arming retail-only code checks.
const RETAIL_HASH: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
const EXEC_CALL_SITE: usize = 0x043C_430F;
const EXEC_TARGET: usize = 0x043C_4370;
/// Return address after `0x986afe: call 0x11fa20` (which tail-jumps to `Sleep(0)`).
const TASK_YIELD_RETURN: usize = 0x0098_6B03;

struct YieldByteCheck {
    name: &'static str,
    rva: usize,
    expected: &'static [u8],
}

const TASK_YIELD_CHECKS: [YieldByteCheck; 3] = [
    // 0x986af0: push rsi; push rdi; sub rsp, 0x28; mov rsi, rcx; mov ecx, 1;
    // call 0x11fa20; mov edx, [rsi + 8]; mov rcx, rsi; mov r8b, 1
    YieldByteCheck {
        name: "recording task yield caller",
        rva: 0x0098_6AF0,
        expected: &[
            0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x89, 0xCE, 0xB9, 0x01, 0x00, 0x00, 0x00,
            0xE8, 0x1D, 0x8F, 0x79, 0xFF, 0x8B, 0x56, 0x08, 0x48, 0x89, 0xF1, 0x41, 0xB0, 0x01,
        ],
    },
    // 0x11fa29 (after 9-byte TLS slot load): flag claim via lock cmpxchg -> je 0x4fb0e90; ret
    YieldByteCheck {
        name: "recording task yield flag claim",
        rva: 0x0011_FA29,
        expected: &[
            0x48, 0x8D, 0x15, 0xEC, 0xA6, 0x87, 0x09, 0x41, 0xB0, 0x01, 0x48, 0x8B, 0x00, 0x89,
            0x88, 0xF0, 0x0F, 0x00, 0x00, 0x89, 0xC9, 0x31, 0xC0, 0xF0, 0x44, 0x0F, 0xB0, 0x04,
            0x11, 0x0F, 0x84, 0x44, 0x14, 0xE9, 0x04, 0xC3,
        ],
    },
    // 0x4fb0e90: xor ecx, ecx; jmp [rip + 0x17e2cff] (`Sleep` import slot 0x6793b98)
    YieldByteCheck {
        name: "recording task yield sleep tail",
        rva: 0x04FB_0E90,
        expected: &[0x31, 0xC9, 0x48, 0xFF, 0x25, 0xFF, 0x2C, 0x7E, 0x01],
    },
];

static SKIP_YIELD_ARMED: AtomicBool = AtomicBool::new(false);
static SKIP_YIELD_IMAGE: AtomicUsize = AtomicUsize::new(0);

#[inline]
pub(super) fn skip_yield_armed() -> bool {
    SKIP_YIELD_ARMED.load(Ordering::Acquire)
}

/// `XIAOHU_SUBRENDER_SKIP_YIELD` (alias `VICTORY_SUBRENDER_SKIP_YIELD`, default
/// OFF): return immediately from the retail `Sleep(0)` at `title+0x986b03` when
/// invoked inside a subrender recording task.
fn subrender_skip_yield_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either(
            "XIAOHU_SUBRENDER_SKIP_YIELD",
            "VICTORY_SUBRENDER_SKIP_YIELD",
        )
        .unwrap_or(false)
    })
}

fn verify_yield_checks<'a>(
    checks: &[YieldByteCheck],
    mut read: impl FnMut(usize, usize) -> &'a [u8],
) -> Result<(), &'static str> {
    for c in checks {
        if read(c.rva, c.expected.len()) != c.expected {
            return Err(c.name);
        }
    }
    Ok(())
}

/// Standalone exec call-site wrapper used when `XIAOHU_SUBRENDER_SKIP_YIELD=1`
/// is enabled without `XIAOHU_REA_SCHED=1`.
extern "system" fn exec_task_skip_yield(task: usize, ctx: usize, async_ctx: usize) -> u64 {
    let base = SKIP_YIELD_IMAGE.load(Ordering::Acquire);
    // SAFETY: verified retail call target (`EXEC_TARGET`).
    let exec: extern "system" fn(usize, usize, usize) -> u64 =
        unsafe { std::mem::transmute(base + EXEC_TARGET) };
    let _recording_task = xiaohu_hle::modules::waits::RecordingTask::enter();
    exec(task, ctx, async_ctx)
}

fn arm_task_yield_skip(blake3_hex: &str, base: usize, scheduled: bool) {
    if !subrender_skip_yield_enabled() {
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_HASH) {
        tracing::warn!(
            "subrender yield skip: unsupported image hash; keeping title Sleep(0)"
        );
        return;
    }
    if let Err(name) = verify_yield_checks(&TASK_YIELD_CHECKS, |rva, len| {
        // SAFETY: mapped hash-verified retail image before title threads start.
        unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) }
    }) {
        tracing::warn!(
            site = name,
            "subrender yield skip: retail bytes did not match; keeping title Sleep(0)"
        );
        return;
    }
    if !scheduled {
        let rel = (EXEC_TARGET as i64 - EXEC_CALL_SITE as i64 - 5) as i32;
        let mut expected_call = [0xE8u8; 5];
        expected_call[1..].copy_from_slice(&rel.to_le_bytes());
        SKIP_YIELD_IMAGE.store(base, Ordering::Release);
        // SAFETY: verified retail direct call site before title threads start.
        if let Err(err) = unsafe {
            xiaohu_loader::call_site(
                base + EXEC_CALL_SITE,
                &expected_call,
                exec_task_skip_yield as *const () as usize,
            )
        } {
            tracing::warn!(
                error = %err,
                "subrender yield skip: exec call site patch failed; keeping title Sleep(0)"
            );
            return;
        }
    }
    xiaohu_hle::modules::waits::skip_task_yield_at(TASK_YIELD_RETURN);
    SKIP_YIELD_ARMED.store(true, Ordering::Release);
    tracing::info!(
        scheduled,
        site = format_args!("title+{TASK_YIELD_RETURN:#x}"),
        "subrender yield skip: armed for recording-task Sleep(0) (XIAOHU_SUBRENDER_SKIP_YIELD)"
    );
}

/// The title's function that claims a phase's flag and ends in `Sleep(0)`.
const ONE_SHOT_YIELD: usize = 0x0011_FA20;

/// The five bytes of the call of [`ONE_SHOT_YIELD`] that returns to `back`.
fn one_shot_call(back: usize) -> [u8; 5] {
    let rel = (ONE_SHOT_YIELD as i64 - back as i64) as i32;
    let mut call = [0xE8u8; 5];
    call[1..].copy_from_slice(&rel.to_le_bytes());
    call
}

/// `XIAOHU_KEEP_ONE_SHOT_YIELD` (alias `VICTORY_KEEP_ONE_SHOT_YIELD`, default off): the
/// title's update thread and a recording task keep their processor where the title gives
/// it away once in the middle of a frame (`waits::ONE_SHOT_YIELDS`). Called before any
/// title thread runs; nothing in the image is changed.
pub(crate) fn keep_one_shot_yields(blake3_hex: &str, base: usize) {
    if !xiaohu_core::switch::on_either("XIAOHU_KEEP_ONE_SHOT_YIELD", "VICTORY_KEEP_ONE_SHOT_YIELD") {
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(RETAIL_HASH) {
        tracing::warn!("one-shot yields: unknown image; the title's Sleep(0) stays (XIAOHU_KEEP_ONE_SHOT_YIELD)");
        return;
    }
    // SAFETY: inside the mapped image whose hash was compared above.
    let read = |rva: usize, len: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) };
    let shared = verify_yield_checks(&TASK_YIELD_CHECKS[1..], read).is_ok();
    let calls = xiaohu_hle::modules::waits::ONE_SHOT_YIELDS.iter().all(|&back| read(back - 5, 5) == one_shot_call(back));
    if !shared || !calls {
        tracing::warn!(shared, calls, "one-shot yields: other bytes than expected; the title's Sleep(0) stays (XIAOHU_KEEP_ONE_SHOT_YIELD)");
        return;
    }
    xiaohu_hle::modules::waits::keep_one_shot_yields();
    tracing::info!("one-shot yields: the title's update thread and recording task keep their processor (XIAOHU_KEEP_ONE_SHOT_YIELD)");
}

/// The build's recording threads, and the elements it has by slot.
const BUILT: usize = 5;

struct Live {
    table: &'static Subrender,
    base: usize,
    /// Where each of the table's arrays is now.
    homes: Vec<usize>,
    /// The index bytes of the threads added.
    added: &'static [u8],
}

static LIVE: OnceLock<Live> = OnceLock::new();

/// The element of an added thread (its number among the added ones, its
/// index byte) in an array addressed by `by`.
fn element(by: By, k: usize, index: u8) -> usize {
    match by {
        By::Slot => index as usize + 1,
        By::Worker => index as usize,
        By::Thread | By::Rank => BUILT + k,
    }
}

/// The elements the build has in an array, and the elements it gets.
fn elements(by: By, highest: u8) -> (usize, usize) {
    match by {
        By::Slot => (BUILT + 1, highest as usize + 2),
        By::Worker => (BUILT, highest as usize + 1),
        By::Thread | By::Rank => (BUILT, 16),
    }
}

/// The bytes a moved array gets: every row where it is, and the last one
/// as long as the highest element needs.
fn room(t: &Table, highest: u8) -> usize {
    let (built, all) = elements(t.by, highest);
    t.len - built * t.stride + all * t.stride
}

impl Live {
    /// Calls `each` with the address of every added thread's element in
    /// every row of array `i`, and of the build's last element in that row.
    fn added_elements(&self, i: usize, mut each: impl FnMut(usize, usize)) {
        let t = &self.table.tables[i];
        let (built, _) = elements(t.by, 0);
        for &row in t.rows {
            let first = self.homes[i] + row;
            for (k, &index) in self.added.iter().enumerate() {
                each(first + element(t.by, k, index) * t.stride, first + (built - 1) * t.stride);
            }
        }
    }
}

/// `XIAOHU_SUBRENDER_TRACK_CACHE` (or `VICTORY_SUBRENDER_TRACK_CACHE`, default ON):
/// cache the permanent `entry -> &'static [AtomicU64; 6]` and shadow-view
/// pointers in per-thread direct-mapped tables so added recording threads
/// (slots 5..7) avoid global `RwLock` + SipHash lookups on every track op.
#[inline]
fn track_cache_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let val = std::env::var("XIAOHU_SUBRENDER_TRACK_CACHE")
            .or_else(|_| std::env::var("VICTORY_SUBRENDER_TRACK_CACHE"))
            .ok();
        !matches!(
            val.as_deref().map(str::trim),
            Some("0" | "false" | "off" | "no" | "FALSE" | "OFF" | "NO")
        )
    })
}

const TRACK_TLS_SLOTS: usize = 256;
const SHADOW_TLS_SLOTS: usize = 64;

#[inline(always)]
fn track_tls_idx(entry: usize) -> usize {
    // Records are >= 64-byte aligned; multiply-shift prevents stride aliasing.
    ((entry >> 6).wrapping_mul(0x9E37_79B9_7F4A_7C15usize) >> 56) & (TRACK_TLS_SLOTS - 1)
}

#[inline(always)]
fn shadow_tls_idx(row: usize, thread: usize, index: usize) -> usize {
    let h = (row >> 4)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15usize)
        ^ thread.wrapping_mul(0x517C_C1B7_2722_0A95usize)
        ^ index.wrapping_mul(0x94D0_49BB_1331_11EBusize);
    (h >> 58) & (SHADOW_TLS_SLOTS - 1)
}

thread_local! {
    static TRACK_TLS: std::cell::UnsafeCell<[(usize, *const [std::sync::atomic::AtomicU64; 6]); TRACK_TLS_SLOTS]> =
        const { std::cell::UnsafeCell::new([(0, std::ptr::null()); TRACK_TLS_SLOTS]) };
    static SHADOW_TLS: std::cell::UnsafeCell<[(usize, usize, usize, usize); SHADOW_TLS_SLOTS]> =
        const { std::cell::UnsafeCell::new([(0, 0, 0, 0); SHADOW_TLS_SLOTS]) };
}
/// Number of lock shards for the backing `TRACK` and `SHADOW_VIEWS` maps.
const SHARDS: usize = 64;

/// `XIAOHU_SUBRENDER_TLS=1` (or `VICTORY_SUBRENDER_TLS=1`; default off): the
/// added recording threads find a record's cells and a shadow target's view
/// in a per-thread cache first and in 64 locks after it. Off, every lookup
/// takes the one lock of each map, as before (shard 0 only, no cache).
/// Set once by [`recording_threads`] before any hook that reads it is placed.
static SHARDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn sharded() -> bool {
    SHARDED.load(Ordering::Relaxed)
}

/// The lock a hash belongs to: one of [`SHARDS`] with the switch on, the
/// first (a single lock, as before) with it off.
#[inline(always)]
fn shard_of(hash: usize) -> usize {
    if sharded() { hash & (SHARDS - 1) } else { 0 }
}

/// Size of the per-thread direct-mapped cache for `track_cell` (power of two).
const TRACK_TLS_SIZE: usize = 2048;
/// Size of the per-thread direct-mapped cache for `shadow_view` (power of two).
const SHADOW_TLS_SIZE: usize = 512;

#[inline(always)]
fn hash_usize(x: usize) -> usize {
    // Fibonacci / golden-ratio multiplicative mix folded from high bits so
    // power-of-two-spaced addresses (e.g. 1 KiB / 4 KiB apart) spread across
    // all shards and TLS slots instead of colliding in low bits.
    let h = (x >> 4).wrapping_mul(0x9E37_79B9_7F4A_7C15usize);
    h ^ (h >> 32) ^ (h >> 16)
}

#[inline(always)]
fn hash_shadow_key(row: usize, thread: usize, index: usize) -> usize {
    let h = (hash_usize(row) ^ thread.wrapping_mul(0x517C_C1B7_2722_0A95usize))
        .wrapping_mul(0x9E37_79B9_7F4A_7C15usize)
        ^ index;
    h ^ (h >> 32) ^ (h >> 16)
}

/// The pointers a texture's state record would hold for the queue slots
/// behind the build's five (two for each: `first_use_rec`, `worker_xrec`),
/// by the record's address. A record's cells are never taken away: the
/// title clears a record it allocates, and so are they then.
///
/// Backed by 64 lock shards and fronted by a zero-lock, zero-atomic
/// `thread_local!` direct-mapped cache on each recording thread. Because the
/// leaked `&'static [AtomicU64; 6]` pointers are immortal and `track_made`
/// resets the atomics in place, cached pointers never become stale.
type TrackMap = std::collections::HashMap<usize, &'static [std::sync::atomic::AtomicU64; 6]>;
static TRACK: [std::sync::RwLock<Option<TrackMap>>; SHARDS] =
    [const { std::sync::RwLock::new(None) }; SHARDS];

thread_local! {
    static SHARDED_TRACK_TLS: std::cell::UnsafeCell<Box<[(usize, Option<&'static [std::sync::atomic::AtomicU64; 6]>); TRACK_TLS_SIZE]>> =
        std::cell::UnsafeCell::new(vec![(0, None); TRACK_TLS_SIZE].into_boxed_slice().try_into().unwrap());
    static SHARDED_SHADOW_TLS: std::cell::UnsafeCell<Box<[((usize, usize, usize), usize); SHADOW_TLS_SIZE]>> =
        std::cell::UnsafeCell::new(vec![((0, 0, 0), 0); SHADOW_TLS_SIZE].into_boxed_slice().try_into().unwrap());
}

fn track_cell_slow(entry: usize) -> &'static [std::sync::atomic::AtomicU64; 6] {
    let shard = &TRACK[shard_of(hash_usize(entry))];
    if let Some(cells) = shard
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|map| map.get(&entry).copied())
    {
        return cells;
    }
    let mut map = shard.write().unwrap_or_else(|e| e.into_inner());
    *map.get_or_insert_with(Default::default)
        .entry(entry)
        .or_insert_with(|| Box::leak(Box::new([const { std::sync::atomic::AtomicU64::new(0) }; 6])))
}



/// Where record `entry` keeps pointer `kind` (0, 1) of queue slot `slot`
/// (5 to 7).
extern "C" fn track_cell(entry: usize, slot: usize, kind: usize) -> *const std::sync::atomic::AtomicU64 {
    let at = ((slot - BUILT) * 2 + kind).min(5);
    if sharded() {
        let idx = hash_usize(entry) & (TRACK_TLS_SIZE - 1);
        let cells = SHARDED_TRACK_TLS.with(|tls| {
            // SAFETY: thread-local, non-reentrant access within this function only.
            let table = unsafe { &mut *tls.get() };
            let slot_ref = &mut table[idx];
            if slot_ref.0 == entry
                && let Some(cells) = slot_ref.1
            {
                return cells;
            }
            let cells = track_cell_slow(entry);
            *slot_ref = (entry, Some(cells));
            cells
        });
        return &cells[at];
    }
    if track_cache_on() && entry != 0 {
        let idx = track_tls_idx(entry);
        let cached = TRACK_TLS.with(|cell| {
            // SAFETY: thread-local, non-reentrant leaf access.
            let table = unsafe { &*cell.get() };
            let (k, ptr) = table[idx];
            if k == entry { Some(ptr) } else { None }
        });
        if let Some(ptr) = cached {
            // SAFETY: `ptr` was stored from a leaked `&'static [AtomicU64; 6]`.
            return unsafe { &(*ptr)[at] };
        }
        let cells = track_cell_slow(entry);
        TRACK_TLS.with(|cell| {
            // SAFETY: thread-local, non-reentrant leaf access.
            let table = unsafe { &mut *cell.get() };
            table[idx] = (entry, cells as *const _);
        });
        return &cells[at];
    }
    &track_cell_slow(entry)[at]
}

/// After the title cleared a record it just allocated (`entry`).
fn track_made(entry: usize, _: usize) {
    let shard = &TRACK[shard_of(hash_usize(entry))];
    if let Some(cells) = shard
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|map| map.get(&entry).copied())
    {
        for cell in cells.iter() {
            cell.store(0, Ordering::Relaxed);
        }
    }
}

/// A view as the title keeps it (`rage_tex_view`): the texture at +8, the
/// range of its last transition at +0x12, its descriptor at +0x18.
#[repr(C, align(16))]
struct View([u8; 32]);

/// An added thread's views of the shadow maps' depth targets, by the row,
/// the thread and the target.
type ShadowMap = std::collections::HashMap<(usize, usize, usize), usize>;
static SHADOW_VIEWS: [std::sync::RwLock<Option<ShadowMap>>; SHARDS] =
    [const { std::sync::RwLock::new(None) }; SHARDS];

fn shadow_view_slow(key: (usize, usize, usize), hash: usize) -> usize {
    let shard = &SHADOW_VIEWS[shard_of(hash)];
    if let Some(known) = shard
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|map| map.get(&key).copied())
    {
        return known;
    }
    let mut map = shard.write().unwrap_or_else(|e| e.into_inner());
    *map.get_or_insert_with(Default::default)
        .entry(key)
        .or_insert_with(|| Box::leak(Box::new(View([0; 32]))) as *mut View as usize)
}

#[inline(never)]


/// The view of target `index` of the row at `row` for the thread whose
/// index byte is `scaled / 16`. The title's five views of a target differ
/// in nothing but the range each thread writes before it uses its own
/// (they have one descriptor), and a use begins and ends within one call
/// on one thread: an added thread's is a copy of the first thread's, taken
/// again at every use so that it follows the title's making the views anew.
extern "C" fn shadow_view(row: usize, scaled: usize, index: usize) -> usize {
    let thread = scaled >> 4;
    let key = (row, thread, index);
    let hash = hash_shadow_key(row, thread, index);
    let view = if sharded() {
        let idx = hash & (SHADOW_TLS_SIZE - 1);
        SHARDED_SHADOW_TLS.with(|tls| {
            // SAFETY: thread-local, non-reentrant access within this function only.
            let table = unsafe { &mut *tls.get() };
            let slot_ref = &mut table[idx];
            if slot_ref.0 == key && slot_ref.1 != 0 {
                return slot_ref.1;
            }
            let view = shadow_view_slow(key, hash);
            *slot_ref = (key, view);
            view
        })
    } else if track_cache_on() && row != 0 {
        let idx = shadow_tls_idx(row, thread, index);
        let cached = SHADOW_TLS.with(|cell| {
            // SAFETY: thread-local, non-reentrant leaf access.
            let table = unsafe { &*cell.get() };
            let (r, t, i, v) = table[idx];
            if r == row && t == thread && i == index && v != 0 { Some(v) } else { None }
        });
        match cached {
            Some(v) => v,
            None => {
                let v = shadow_view_slow(key, hash);
                SHADOW_TLS.with(|cell| {
                    // SAFETY: thread-local, non-reentrant leaf access.
                    let table = unsafe { &mut *cell.get() };
                    table[idx] = (row, thread, index, v);
                });
                v
            }
        }
    } else {
        shadow_view_slow(key, hash)
    };
    unsafe {
        let first = *((*(row as *const usize) + index * 8) as *const usize);
        std::ptr::copy_nonoverlapping(first as *const u8, view as *mut u8, 32);
    }
    view
}

unsafe extern "C" {
    fn xiaohu_shadow_view_r12();
    fn xiaohu_shadow_view_r15();
    fn xiaohu_track_load_first();
    fn xiaohu_track_store_first();
    fn xiaohu_track_clear_second();
    fn xiaohu_track_load_second();
    fn xiaohu_track_store_second();
    fn xiaohu_track_clear_first();
}

// One routine for each of the six instructions (`track_slots`), called in
// its place: the instruction itself for a slot below five, else the same
// on the cell `track_cell` gives. `xiaohu_track_cell` takes the record,
// the slot and the kind on the stack, returns the cell in rax and keeps
// every other register and the flags; the two that clear keep the flags
// themselves, the others stand before a `test` or a `cmp`.
std::arch::global_asm!(
    "
    .globl xiaohu_track_cell
xiaohu_track_cell:
    pushfq
    push rbp
    mov rbp, rsp
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    lea rsp, [rsp - 0x80]
    and rsp, -16
    movups [rsp + 0x20], xmm0
    movups [rsp + 0x30], xmm1
    movups [rsp + 0x40], xmm2
    movups [rsp + 0x50], xmm3
    movups [rsp + 0x60], xmm4
    movups [rsp + 0x70], xmm5
    mov rcx, [rbp + 40]
    mov rdx, [rbp + 32]
    mov r8, [rbp + 24]
    call {cell}
    movups xmm0, [rsp + 0x20]
    movups xmm1, [rsp + 0x30]
    movups xmm2, [rsp + 0x40]
    movups xmm3, [rsp + 0x50]
    movups xmm4, [rsp + 0x60]
    movups xmm5, [rsp + 0x70]
    lea rsp, [rbp - 48]
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rbp
    popfq
    ret

    .globl xiaohu_shadow_view
xiaohu_shadow_view:
    pushfq
    push rbp
    mov rbp, rsp
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    lea rsp, [rsp - 0x80]
    and rsp, -16
    movups [rsp + 0x20], xmm0
    movups [rsp + 0x30], xmm1
    movups [rsp + 0x40], xmm2
    movups [rsp + 0x50], xmm3
    movups [rsp + 0x60], xmm4
    movups [rsp + 0x70], xmm5
    mov rcx, [rbp + 40]
    mov rdx, [rbp + 32]
    mov r8, [rbp + 24]
    call {view}
    movups xmm0, [rsp + 0x20]
    movups xmm1, [rsp + 0x30]
    movups xmm2, [rsp + 0x40]
    movups xmm3, [rsp + 0x50]
    movups xmm4, [rsp + 0x60]
    movups xmm5, [rsp + 0x70]
    lea rsp, [rbp - 48]
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rbp
    popfq
    ret

    .globl xiaohu_shadow_view_r12
xiaohu_shadow_view_r12:
    pushfq
    cmp eax, 80
    jae 1f
    mov rax, [rax + rdx]
    mov r12, [rax + rcx*8]
    popfq
    ret
1:  push rdx
    push rax
    push rcx
    call xiaohu_shadow_view
    lea rsp, [rsp + 24]
    mov r12, rax
    popfq
    ret

    .globl xiaohu_shadow_view_r15
xiaohu_shadow_view_r15:
    pushfq
    cmp eax, 80
    jae 1f
    mov rax, [rax + rdx]
    mov r15, [rax + rcx*8]
    popfq
    ret
1:  push rdx
    push rax
    push rcx
    call xiaohu_shadow_view
    lea rsp, [rsp + 24]
    mov r15, rax
    popfq
    ret

    .globl xiaohu_track_load_first
xiaohu_track_load_first:
    cmp edi, 5
    jae 1f
    mov r12, [r13 + rdi*8]
    ret
1:  push rax
    push r13
    push rdi
    push 0
    call xiaohu_track_cell
    lea rsp, [rsp + 24]
    mov r12, [rax]
    pop rax
    ret

    .globl xiaohu_track_store_first
xiaohu_track_store_first:
    cmp edi, 5
    jae 1f
    mov [r13 + rdi*8], r12
    ret
1:  push rax
    push r13
    push rdi
    push 0
    call xiaohu_track_cell
    lea rsp, [rsp + 24]
    mov [rax], r12
    pop rax
    ret

    .globl xiaohu_track_clear_second
xiaohu_track_clear_second:
    pushfq
    cmp edi, 5
    jae 1f
    mov qword ptr [r13 + rdi*8 + 0x28], 0
    popfq
    ret
1:  push rax
    push r13
    push rdi
    push 1
    call xiaohu_track_cell
    lea rsp, [rsp + 24]
    mov qword ptr [rax], 0
    pop rax
    popfq
    ret

    .globl xiaohu_track_load_second
xiaohu_track_load_second:
    cmp r12d, 5
    jae 1f
    mov rbx, [r14 + r12*8 + 0x28]
    ret
1:  push rax
    push r14
    push r12
    push 1
    call xiaohu_track_cell
    lea rsp, [rsp + 24]
    mov rbx, [rax]
    pop rax
    ret

    .globl xiaohu_track_store_second
xiaohu_track_store_second:
    cmp r12d, 5
    jae 1f
    mov [r14 + r12*8 + 0x28], rbx
    ret
1:  push rax
    push r14
    push r12
    push 1
    call xiaohu_track_cell
    lea rsp, [rsp + 24]
    mov [rax], rbx
    pop rax
    ret

    .globl xiaohu_track_clear_first
xiaohu_track_clear_first:
    pushfq
    cmp r12d, 5
    jae 1f
    mov qword ptr [r14 + r12*8], 0
    popfq
    ret
1:  push rax
    push r14
    push r12
    push 0
    call xiaohu_track_cell
    lea rsp, [rsp + 24]
    mov qword ptr [rax], 0
    pop rax
    popfq
    ret
    ",
    cell = sym track_cell,
    view = sym shadow_view,
);

/// `frame_run_render_phases` as it was.
static RUN_PHASES: AtomicUsize = AtomicUsize::new(0);

/// In place of `frame_run_render_phases(list)`, whose first call makes the
/// recording threads: before that call, the added threads' elements of the
/// arrays marked so become copies of the build's last one (which no thread
/// has had for its own yet), their wait semaphores are made, and the
/// setters start to run for them too.
extern "system" fn run_phases(list: usize, b: usize, c: usize, d: usize) -> u64 {
    static FIRST: std::sync::Once = std::sync::Once::new();
    FIRST.call_once(|| {
        let Some(live) = LIVE.get() else { return };
        let s = live.table;
        for (i, t) in s.tables.iter().enumerate() {
            if t.fill == Fill::Copy {
                // SAFETY: elements of an array of ours, `stride` long each;
                // no thread has an added element's index yet.
                live.added_elements(i, |element, last| unsafe {
                    std::ptr::copy_nonoverlapping(last as *const u8, element as *mut u8, t.stride);
                    for &at in t.fix {
                        let pointer = (element + at) as *mut usize;
                        if let Some(inside) = pointer.read().checked_sub(last).filter(|&inside| inside < t.stride) {
                            pointer.write(element + inside);
                        }
                    }
                });
            }
        }
        // SAFETY: the title's own maker of these semaphores, on its render
        // thread; the table of handles is ours, 16 long.
        let create: extern "system" fn(u32) -> usize = unsafe { std::mem::transmute(live.base + s.semaphore_create) };
        live.added_elements(s.wait_semaphores, |element, _| unsafe { (element as *mut usize).write(create(0)) });
        xiaohu_loader::replay_for(live.added);
    });
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(RUN_PHASES.load(Ordering::Acquire)) };
    original(list, b, c, d)
}

/// The function of `reset` as it was.
static RESET: AtomicUsize = AtomicUsize::new(0);

/// In place of the function that sets every element of an array to -1: the
/// function, then the same for the added threads' elements.
extern "system" fn reset(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(RESET.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    if let Some(live) = LIVE.get() {
        let i = live.table.reset.1;
        let stride = live.table.tables[i].stride;
        // SAFETY: elements of an array of ours.
        live.added_elements(i, |element, _| unsafe { std::ptr::write_bytes(element as *mut u8, 0xFF, stride) });
    }
    result
}

/// After call `k` of `built`, whose rcx was `first`: the same for each
/// added thread's element, which lies as far behind the build's last as
/// its index says.
fn built(first: usize, k: usize) {
    let Some(live) = LIVE.get() else { return };
    let built = &live.table.built[k];
    let (count, _) = elements(built.by, 0);
    let rel = i32::from_le_bytes([built.call.bytes[1], built.call.bytes[2], built.call.bytes[3], built.call.bytes[4]]);
    let callee = (live.base + built.call.rva + 5).wrapping_add_signed(rel as isize);
    for &row in built.rows {
        let last = first.wrapping_add_signed(row);
        for (k, &index) in live.added.iter().enumerate() {
            let added = match built.into {
                Some(table) => live.homes[table] + element(built.by, k, index) * built.stride,
                None => last + (element(built.by, k, index) - (count - 1)) * built.stride,
            };
            // SAFETY: an element of an array of ours, or of an object the
            // title allocated as long as `grown` says; the function is the
            // one the title's call names, which takes the element only.
            unsafe {
                match built.act {
                    Act::Call => {
                        let call: extern "system" fn(usize) -> usize = std::mem::transmute(callee);
                        call(added);
                    }
                    Act::Copy => std::ptr::copy_nonoverlapping(last as *const u8, added as *mut u8, built.stride),
                }
            }
        }
    }
}

/// The functions that make and that refresh the slots' viewports, as they
/// were.
static VIEWPORTS_CREATE: AtomicUsize = AtomicUsize::new(0);
static VIEWPORTS_REFRESH: AtomicUsize = AtomicUsize::new(0);

// Consecutive workers share one viewport entry. Retry that entry if the
// allocator failed on the preceding worker, as the original loop did.
fn refresh_slots(added: &[u8], mut refresh: impl FnMut(usize) -> bool) {
    let mut previous = None;
    for &index in added {
        let slot = usize::from(index) + 1;
        if previous != Some(slot) {
            refresh(slot);
        }
        previous = refresh(slot + 1).then_some(slot + 1);
    }
}

/// The added threads' viewports of the table of seven: allocated if the
/// build's last is and they are not, and its bytes.
fn slot_viewports() {
    let Some(live) = LIVE.get() else { return };
    let v = &live.table.slot_viewports;
    let table = live.homes[v.table] as *mut usize;
    // SAFETY: the table of ours, as long as the highest index needs; the
    // title's allocator, on a thread of the title's.
    unsafe {
        let last = table.add(BUILT + 1).read();
        if last == 0 {
            return;
        }
        let allocate: extern "system" fn(usize) -> usize = std::mem::transmute(live.base + v.allocate);
        refresh_slots(live.added, |entry| {
            let mut viewport = table.add(entry).read();
            if viewport == 0 {
                viewport = allocate(v.size);
                if viewport == 0 {
                    return false;
                }
            }
            std::ptr::copy_nonoverlapping(last as *const u8, viewport as *mut u8, v.size);
            table.add(entry).write(viewport);
            true
        });
    }
}

extern "system" fn viewports_create(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(VIEWPORTS_CREATE.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    slot_viewports();
    result
}

extern "system" fn viewports_refresh(a: usize, b: usize, c: usize, d: usize) -> u64 {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 = unsafe { std::mem::transmute(VIEWPORTS_REFRESH.load(Ordering::Acquire)) };
    let result = original(a, b, c, d);
    slot_viewports();
    result
}

/// The particle manager's three arrays at its end: (offset, bytes, fill).
fn particle_arrays(s: &Subrender) -> ([(usize, usize, u8); 3], usize) {
    let all = *s.added.iter().max().unwrap_or(&0) as usize + 1;
    let mut at = s.particles.size;
    let arrays = s.particles.arrays.map(|(_, stride, fill)| {
        let array = (at, all * stride, fill);
        at += (all * stride).next_multiple_of(8);
        array
    });
    (arrays, at.next_multiple_of(16))
}

/// The particle manager's constructor as it was.
static PARTICLES: AtomicUsize = AtomicUsize::new(0);

/// In place of the particle manager's constructor: the constructor, then
/// the arrays at the object's end filled as it fills the build's.
extern "system" fn particles(this: usize, b: usize, c: usize, d: usize) -> usize {
    // SAFETY: the address the detour stored, of the function's moved start.
    let original: extern "system" fn(usize, usize, usize, usize) -> usize = unsafe { std::mem::transmute(PARTICLES.load(Ordering::Acquire)) };
    let result = original(this, b, c, d);
    if let Some(live) = LIVE.get() {
        for (at, bytes, fill) in particle_arrays(live.table).0 {
            // SAFETY: the object is allocated as long as these arrays need.
            unsafe { std::ptr::write_bytes((this + at) as *mut u8, fill, bytes) };
        }
    }
    result
}

/// The async queue's length with an event for every slot.
fn async_queue_size(s: &Subrender) -> usize {
    (s.async_queue.events_at + (*s.added.iter().max().unwrap_or(&0) as usize + 2) * 8).next_multiple_of(16)
}

/// In place of the call of the async queue's constructor: the call, then
/// an event for every slot behind the build's six.
extern "system" fn async_queue(this: usize, b: usize, c: usize, d: usize) -> usize {
    let Some(live) = LIVE.get() else { return 0 };
    let q = &live.table.async_queue;
    let rel = i32::from_le_bytes([q.construct.bytes[1], q.construct.bytes[2], q.construct.bytes[3], q.construct.bytes[4]]);
    let target = (live.base + q.construct.rva + 5).wrapping_add_signed(rel as isize);
    // SAFETY: the constructor the title's call names, and its own maker of
    // these events; the object is allocated as long as the events need.
    unsafe {
        let constructor: extern "system" fn(usize, usize, usize, usize) -> usize = std::mem::transmute(target);
        let result = constructor(this, b, c, d);
        let create: extern "system" fn() -> usize = std::mem::transmute(live.base + q.event_create);
        for slot in BUILT + 1..(async_queue_size(live.table) - q.events_at) / 8 {
            ((this + q.events_at + slot * 8) as *mut usize).write(create());
        }
        // `XIAOHU_TITLE_ASYNC_COMPUTE=1`: a row for each compute id.
        crate::subrender_async::queue_made(this);
        result
    }
}

/// `mov byte [rax + flag], 1` as the title has it, then the index byte:
/// the thread's number (sil) for the build's five, an added one's from
/// `added`, which are consecutive.
fn index_store_stub(s: &Subrender) -> Vec<u8> {
    let mut stub = s.index_store.old.to_vec();
    stub.extend([0x40, 0x80, 0xFE, BUILT as u8, 0x72, 0x04]); // cmp sil, 5; jb +4
    stub.extend([0x40, 0x80, 0xC6, s.added[0] - BUILT as u8]); // add sil, first - 5
    stub.extend([0x40, 0x88, 0xB0]); // mov [rax + index], sil
    stub.extend((s.index_at as u32).to_le_bytes());
    stub.push(0xC3);
    stub
}

/// `movzx r10d, byte [rax + index]` as the title has it, then the
/// thread's number from an added thread's index byte.
fn tag_stub(s: &Subrender) -> Vec<u8> {
    let mut stub = s.tag_index.old.to_vec();
    stub.extend([0x41, 0x80, 0xFA, s.added[0], 0x72, 0x04]); // cmp r10b, first; jb +4
    stub.extend([0x41, 0x83, 0xEA, s.added[0] - BUILT as u8]); // sub r10d, first - 5
    stub.push(0xC3);
    stub
}

/// Fast-core (P-core on hybrid, physical core on homogeneous) threshold at or
/// below which `XIAOHU_SUBRENDER_WORKERS_AUTO=1` keeps the title's native
/// [`BUILT`] (5) recording threads.
///
/// The console build uses 5 workers because its 12 context track slots hold
/// the render thread plus 5 workers × 2 contexts (graphics + async compute =
/// 11 <= 12). By default, raising the count to 8 disables async compute, adds `TRACK` /
/// `SHADOW_VIEWS` lock traffic for slots 5..7, and oversubscribes <= 6 fast
/// cores (especially under `XIAOHU_CORES=fast` on 6P Intel CPUs).
const AUTO_NATIVE_MAX_FAST_CORES: usize = 6;

/// Pure resolution of the recording thread count (`None` = keep the title's
/// native [`BUILT`] = 5 threads; `Some(n)` = patch to `n` in `6..=most`).
/// An explicit `XIAOHU_SUBRENDER_WORKERS` value always wins unchanged.
fn resolve_asked(
    most: usize,
    explicit: Option<&str>,
    auto_enabled: bool,
    fast_physical_cores: usize,
) -> Option<usize> {
    if let Some(text) = explicit {
        return match text.trim().parse::<usize>() {
            Ok(n) if n == BUILT => None,
            Ok(n) if (BUILT + 1..=most).contains(&n) => Some(n),
            _ => {
                tracing::warn!(
                    "recording threads: XIAOHU_SUBRENDER_WORKERS={text} is not {BUILT} to {most}; the title keeps its {BUILT}"
                );
                None
            }
        };
    }
    if auto_enabled && fast_physical_cores > 0 && fast_physical_cores <= AUTO_NATIVE_MAX_FAST_CORES {
        tracing::info!(
            fast_cores = fast_physical_cores,
            "recording threads: XIAOHU_SUBRENDER_WORKERS_AUTO=1 keeps native {BUILT} for <= {AUTO_NATIVE_MAX_FAST_CORES} fast/physical cores (async compute stays on)"
        );
        return None;
    }
    (most > BUILT).then_some(most)
}

fn asked(most: usize, text: Option<&str>, fast: impl FnOnce() -> Option<usize>) -> usize {
    let Some(text) = text.map(str::trim) else { return most };
    if text.eq_ignore_ascii_case("auto") {
        return match fast() {
            Some(0..=AUTO_NATIVE_MAX_FAST_CORES) => BUILT,
            Some(n) => n.min(most),
            None => most,
        };
    }
    match text.parse::<usize>() {
        Ok(n) if (BUILT..=most).contains(&n) => n,
        _ => {
            tracing::warn!(
                "recording threads: XIAOHU_SUBRENDER_WORKERS={text} is invalid. Use {BUILT} to {most} or auto. Keeping {BUILT} threads"
            );
            BUILT
        }
    }
}

/// What [`xiaohu_core::few_cores`] makes of the count and of async compute
/// where the player named neither: fewer added threads on a PC with few cores,
/// and async compute off as with the added ones. Five threads alone would turn
/// it on again, which cost 5 to 11 % of the frames here, so that five and async
/// compute were only ever measured together.
fn with_few_cores(
    few: Option<usize>,
    threads: usize,
    async_compute: Option<bool>,
    kept_async: bool,
) -> (usize, Option<bool>) {
    if few.is_none() {
        return (threads, async_compute);
    }
    let fewer = xiaohu_core::few_cores::recorders(few, threads);
    let off = fewer < threads && !kept_async;
    (fewer, async_compute.or(off.then_some(false)))
}

#[derive(Clone, Copy)]
struct Plan {
    threads: usize,
    scheduled: bool,
    disable_async: bool,
}

impl Plan {
    fn new(threads: usize, scheduled: bool, async_compute: Option<bool>) -> Self {
        Self { threads, scheduled, disable_async: threads > BUILT || async_compute == Some(false) }
    }

    // On the built-in runner the only optional writes are the scheduler
    // detours and the verified async switch. Expansion needs both the
    // runner detour (to initialize added workers) and async disabled.
    fn finish(
        self,
        runner: impl FnOnce() -> Result<(), String>,
        disable: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        if self.scheduled || self.threads > BUILT {
            runner()?;
        }
        if self.disable_async {
            disable()?;
        }
        Ok(())
    }
}

/// Gives the title in the image at `base` the recording threads
/// [`asked`] says, if it is a build we have the table
/// for. Call before any other hook is placed (a detour's moved
/// instructions would keep an address this aims elsewhere) and before the
/// title runs. On error the image may be partially patched and must not run.
pub fn recording_threads(blake3_hex: &str, base: usize) -> Result<(), String> {
    let Some(s) = xiaohu_game::hooks::hooks(blake3_hex).and_then(|h| h.subrender) else {
        tracing::warn!("hook: none for this build (recording threads); the title keeps its {BUILT}");
        return Ok(());
    };
    // Eight at most: a recording thread's context takes a bit of a byte.
    let most = (BUILT + s.added.len().min(xiaohu_loader::MAX_ADDED)).min(8);
    let text = std::env::var("XIAOHU_SUBRENDER_WORKERS").ok();
    let threads = if text.is_some() {
        asked(most, text.as_deref(), xiaohu_hle::modules::placement::fast_core_count)
    } else {
        // Default OFF again since 3.1.10 (10 Dec 2026): on 9 Dec it was turned on by default without a measurement; the
        // bench then showed 5 threads (async compute on) 5-11 % slower with more hitches, and 6-core players reported black
        // screens and slow starts on 3.1.9. `XIAOHU_SUBRENDER_WORKERS_AUTO=1` turns it on.
        let on = |k: &str| {
            std::env::var(k)
                .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
        };
        let auto_enabled = on("XIAOHU_SUBRENDER_WORKERS_AUTO") || on("VICTORY_SUBRENDER_WORKERS_AUTO");
        let fast_cores = if auto_enabled {
            xiaohu_hle::modules::placement::topology().p_core_physical_count
        } else {
            0
        };
        resolve_asked(most, None, auto_enabled, fast_cores).unwrap_or(BUILT)
    };
    let async_compute = xiaohu_core::switch::asked("XIAOHU_ASYNC_COMPUTE");
    let few = if text.is_some() {
        None
    } else {
        xiaohu_core::few_cores::few(xiaohu_core::few_cores::Group::Recorders)
    };
    let (threads, async_compute) =
        with_few_cores(few, threads, async_compute, crate::subrender_async::asked());
    let scheduled = schedule::requested(blake3_hex, s.run_phases, base, || schedule::Machine {
        workers: threads,
        async_compute: async_compute != Some(false)
            && (threads == BUILT || crate::subrender_async::asked()),
        fast_l3: xiaohu_hle::modules::placement::fast_shared_l3_domain(),
        workers_on_slow_cores: xiaohu_hle::modules::placement::recording_workers_on_slow_cores(),
    });
    let plan = Plan::new(threads, scheduled, async_compute);
    // A missing TLS index or failed expansion leaves the built-in runner intact. Only apply the
    // explicit async override, without installing callbacks or publishing LIVE.
    let fallback = || {
        place(base, s, Plan::new(BUILT, false, async_compute), None)
            .map(|_| ())
            .map_err(incomplete_installation)
    };
    if threads == BUILT {
        if scheduled && xiaohu_loader::title_tls_index().is_none() {
            tracing::warn!("recording threads: title TLS index unknown; continuing without the scheduler");
            return fallback();
        }
        place(base, s, plan, None).map_err(incomplete_installation)?;
        if scheduled {
            schedule::activate(base, threads);
        }
        arm_task_yield_skip(blake3_hex, base, scheduled);
        tracing::info!("recording threads: {threads}; async compute {}", if plan.disable_async { "off" } else { "unchanged" });
        return Ok(());
    }
    let added = &s.added[..threads - BUILT];
    let Some(tls) = xiaohu_loader::title_tls_index() else {
        tracing::warn!("recording threads: the title's TLS index is not known; the title keeps its {BUILT}");
        return fallback();
    };
    let highest = *s.added.iter().max().unwrap_or(&0);

    // `XIAOHU_TITLE_ASYNC_COMPUTE=1`: every byte of its places compared
    // before anything is written.
    let mut kept = if async_compute != Some(false) && crate::subrender_async::asked() {
        crate::subrender_async::checked(s, base)
    } else {
        None
    };

    // 1. The arrays (and async compute's, behind them).
    let moved: Vec<xiaohu_loader::Moved> = s
        .tables
        .iter()
        .map(|t| xiaohu_loader::Moved { rva: t.rva as u32, len: t.len as u32, room: room(t, highest) as u32, sites: t.sites, extra: t.extra, fields: t.fields })
        .collect();
    let mut with_async = moved.clone();
    if let Some(a) = kept {
        with_async.extend(crate::subrender_async::moved(a));
    }
    // SAFETY: the table is for this exact image (its hash), mapped at
    // `base`; no title code has run and no hook is placed. A refusal
    // changes nothing, so the arrays without async compute's can be tried.
    let mut homes = match unsafe { xiaohu_loader::move_data(base, &with_async) } {
        Ok(homes) => homes,
        // Earlier sections may already point at the moved arrays.
        Err(e @ xiaohu_loader::MoveError::Protect(_)) => return Err(incomplete_installation(e)),
        Err(e) if kept.is_some() => {
            tracing::warn!("async compute: its arrays not moved: {e}; it stays off");
            kept = None;
            match unsafe { xiaohu_loader::move_data(base, &moved) } {
                Ok(homes) => homes,
                Err(e @ xiaohu_loader::MoveError::Protect(_)) => return Err(incomplete_installation(e)),
                Err(e) => {
                    tracing::warn!("recording threads: the title's arrays not moved: {e}; the title keeps its {BUILT}");
                    return fallback();
                }
            }
        }
        Err(e) => {
            tracing::warn!("recording threads: the title's arrays not moved: {e}; the title keeps its {BUILT}");
            return fallback();
        }
    };
    if let Some(a) = kept {
        crate::subrender_async::moved_in(a, base, homes.split_off(s.tables.len()), threads);
    }
    let sites: u32 = s.tables.iter().map(|t| t.sites).sum();
    tracing::debug!("hook: recording threads: {} arrays moved, {sites} instructions aimed at them", s.tables.len());
    let live = Live { table: s, base, homes, added };
    for (i, t) in s.tables.iter().enumerate() {
        if t.fill == Fill::Ones {
            // SAFETY: elements of an array of ours.
            live.added_elements(i, |element, _| unsafe { std::ptr::write_bytes(element as *mut u8, 0xFF, t.stride) });
        }
    }

    let on = xiaohu_core::switch::exact_on("XIAOHU_SUBRENDER_TLS", "1")
        || xiaohu_core::switch::exact_on("VICTORY_SUBRENDER_TLS", "1");
    SHARDED.store(on, Ordering::Relaxed);
    tracing::info!(
        on,
        "perf: per-thread cache and 64 locks for the added recording threads' record cells and shadow views (XIAOHU_SUBRENDER_TLS)"
    );
    let mut async_on = false;
    install(&LIVE, live, |live| {
        async_on = place(base, s, plan, Some((live, tls, kept.is_some())))?;
        Ok(())
    })?;
    if scheduled {
        schedule::activate(base, threads);
    }
    arm_task_yield_skip(blake3_hex, base, scheduled);
    if async_compute == Some(true) && !async_on {
        static WARN: std::sync::Once = std::sync::Once::new();
        WARN.call_once(|| tracing::warn!(
            "recording threads: XIAOHU_ASYNC_COMPUTE=1 ignored at {threads} workers; async compute stays off above {BUILT} workers due to the 12-context limit. Set XIAOHU_SUBRENDER_WORKERS={BUILT} to keep native async compute (said once)"
        ));
    }
    let replayed = s.replay.len();
    tracing::info!(
        "recording threads: {threads} (index bytes {added:?} for the added ones), {replayed} setters reach each; async compute {}",
        if async_on { "kept on" } else { "off" }
    );
    Ok(())
}

fn incomplete_installation(error: impl std::fmt::Display) -> String {
    format!("recording threads: {error}. Installation incomplete. Restart with XIAOHU_SUBRENDER_WORKERS={BUILT}, XIAOHU_REA_SCHED=0 and XIAOHU_ASYNC_COMPUTE unset.")
}

// Nothing runs the title during placement. Publish the callback state only
// after every patch, including the final thread count, has succeeded.
fn install(published: &OnceLock<Live>, live: Live, place: impl FnOnce(&Live) -> Result<(), String>) -> Result<(), String> {
    place(&live).map_err(incomplete_installation)?;
    published.set(live).map_err(|_| "recording threads: callback state already installed. Restart the application.".to_owned())
}

// The copies in `built` reach beyond the original objects even before
// the title starts its recording threads. Grow every allocation and free first.
fn place_viewports(
    s: &Subrender,
    mut grow: impl FnMut(&Site, u32) -> Result<(), String>,
    mut hook: impl FnMut(usize, &Built) -> Result<(), String>,
) -> Result<(), String> {
    for (site, size) in s.grown {
        grow(site, *size)?;
    }
    for (k, b) in s.built.iter().enumerate() {
        hook(k, b)?;
    }
    Ok(())
}

/// Steps 3 to 5, the count last. Individual patches cannot undo earlier ones.
/// With `expansion` (`keep_async`: its arrays moved), async compute stays on if
/// its places can be changed. Returns whether async compute is on.
fn place(
    base: usize,
    s: &Subrender,
    plan: Plan,
    expansion: Option<(&Live, u32, bool)>,
) -> Result<bool, String> {
    let threads = plan.threads;
    // SAFETY (every call below): the table is for this exact image (its
    // hash), mapped at `base`; each patch compares the bytes it replaces,
    // each detour decodes the function it is placed in, and no title code
    // runs yet.
    let patch = |what: &str, rva: usize, old: &[u8], new: &[u8]| unsafe {
        xiaohu_loader::patch(base + rva, old, new).map_err(|e| format!("{what} at title+{rva:#x} not patched: {e}"))
    };
    let ends = |starts: &[usize]| -> Result<Vec<(usize, usize)>, String> {
        let rvas: Vec<u32> = starts.iter().map(|&f| f as u32).collect();
        unsafe { xiaohu_loader::function_ends(base, &rvas) }
            .iter()
            .zip(starts)
            .map(|(end, &start)| end.map(|end| (base + start, base + end as usize)).ok_or(format!("title+{start:#x} is no function of the image")))
            .collect()
    };
    let detour = |what: &str, rva: usize, hook: usize, original: &AtomicUsize| -> Result<(), String> {
        let (start, end) = ends(&[rva])?[0];
        unsafe { xiaohu_loader::detour_found(start, end, hook, original) }.map_err(|e| format!("{what} at title+{rva:#x} not placed: {e}"))
    };
    let with_last = |site: &Site, last: &[u8]| -> Vec<u8> {
        let mut new = site.old.to_vec();
        let at = new.len() - last.len();
        new[at..].copy_from_slice(last);
        new
    };

    let place_runner = || {
        let runner = if plan.scheduled {
            schedule::place(base, detour)?;
            schedule::run as *const ()
        } else {
            run_phases as *const ()
        };
        detour("frame_run_render_phases", s.run_phases, runner as usize, &RUN_PHASES)
    };
    let disable_async = || {
        patch("async compute's switch", s.async_compute.rva, s.async_compute.old, &with_last(&s.async_compute, &[0]))
    };
    let Some((live, tls, keep_async)) = expansion else {
        plan.finish(place_runner, disable_async)?;
        return Ok(!plan.disable_async);
    };

    // 3. The setters.
    xiaohu_loader::replay_bytes(tls, s.flag_at, s.index_at);
    let dirty = live.homes[s.dirty_words];
    xiaohu_loader::replay_dirty(std::array::from_fn(|row| dirty + s.tables[s.dirty_words].rows[row]));
    let starts: Vec<usize> = s.replay.iter().map(|&(start, _)| start).collect();
    let functions: Vec<(usize, usize, u32)> = ends(&starts)?.iter().zip(s.replay).map(|(&(start, end), &(_, dirty))| (start, end, dirty)).collect();
    let failed = unsafe { xiaohu_loader::replay_install(&functions) };
    if let Some((at, e)) = failed.first() {
        return Err(format!("{} of {} setters not detoured, the first at {at:#x}: {e}", failed.len(), s.replay.len()));
    }

    // 5. Arrays inside objects, and elements the title constructs.
    let p = &s.particles;
    let (arrays, size) = particle_arrays(s);
    patch("the particle manager's size", p.alloc.rva, p.alloc.old, &with_last(&p.alloc, &(size as u32).to_le_bytes()))?;
    patch("the particle manager's size", p.free.rva, p.free.old, &with_last(&p.free, &(size as u32).to_le_bytes()))?;
    detour("the particle manager's constructor", p.constructor, particles as *const () as usize, &PARTICLES)?;
    for &(rva, array) in p.uses {
        patch("a particle array's offset", rva, &(p.arrays[array].0 as u32).to_le_bytes(), &(arrays[array].0 as u32).to_le_bytes())?;
    }
    let q = &s.async_queue;
    let size = (async_queue_size(s) as u32).to_le_bytes();
    patch("the async queue's size", q.alloc.rva, q.alloc.old, &with_last(&q.alloc, &size))?;
    patch("the async queue's size", q.free.rva, q.free.old, &with_last(&q.free, &size))?;
    unsafe { xiaohu_loader::call_site(base + q.construct.rva, &q.construct.bytes, async_queue as *const () as usize) }
        .map_err(|e| format!("the async queue's constructor call not replaced: {e}"))?;
    place_viewports(
        s,
        |site, size| patch("an object's size", site.rva, site.old, &with_last(site, &size.to_le_bytes())),
        |k, b| {
            // SAFETY: the build table identifies this direct call and its returning callee.
            // No title thread runs during installation.
            unsafe { xiaohu_loader::call_after(base + b.call.rva, &b.call.bytes, built, k) }
                .map_err(|e| format!("the call at title+{:#x} not replaced: {e}", b.call.rva))
        },
    )?;
    detour("the slot viewports' maker", s.slot_viewports.create, viewports_create as *const () as usize, &VIEWPORTS_CREATE)?;
    detour("the slot viewports' refresh", s.slot_viewports.refresh, viewports_refresh as *const () as usize, &VIEWPORTS_REFRESH)?;
    detour("the reset of an array", s.reset.0, reset as *const () as usize, &RESET)?;

    // 4. Counted or encoded by thread.
    unsafe { xiaohu_loader::call_stub(base + s.tag_index.rva, s.tag_index.old, &tag_stub(s)) }
        .map_err(|e| format!("the waiter's tag at title+{:#x} not patched: {e}", s.tag_index.rva))?;
    unsafe { xiaohu_loader::call_stub(base + s.index_store.rva, s.index_store.old, &index_store_stub(s)) }
        .map_err(|e| format!("the index byte's store at title+{:#x} not patched: {e}", s.index_store.rva))?;
    // Every rank the table of ours has an entry for; the title fills as
    // many as it has threads and the rest stay 0, which is what a rank
    // without an entry gets.
    for bound in &s.rank_bounds {
        patch("a rank bound", bound.rva, bound.old, &with_last(bound, &[(BUILT + s.added.len() - 1) as u8]))?;
    }
    let routines: [unsafe extern "C" fn(); 6] = [
        xiaohu_track_load_first,
        xiaohu_track_store_first,
        xiaohu_track_clear_second,
        xiaohu_track_load_second,
        xiaohu_track_store_second,
        xiaohu_track_clear_first,
    ];
    for (site, routine) in s.track_slots.iter().zip(routines) {
        // `jmp [rip]` and the routine's address: the title's call of the
        // stub goes on into the routine, which returns to the title.
        let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
        stub.extend((routine as usize as u64).to_le_bytes());
        unsafe { xiaohu_loader::call_stub(base + site.rva, site.old, &stub) }
            .map_err(|e| format!("a state record's slot at title+{:#x} not patched: {e}", site.rva))?;
    }
    let views: [unsafe extern "C" fn(); 2] = [xiaohu_shadow_view_r12, xiaohu_shadow_view_r15];
    for (site, routine) in s.shadow_views.iter().zip(views) {
        let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
        stub.extend((routine as usize as u64).to_le_bytes());
        unsafe { xiaohu_loader::call_stub(base + site.rva, site.old, &stub) }
            .map_err(|e| format!("a shadow map's view at title+{:#x} not patched: {e}", site.rva))?;
    }
    unsafe { xiaohu_loader::call_after(base + s.track_made.rva, &s.track_made.bytes, track_made, 0) }
        .map_err(|e| format!("the state record's clearing at title+{:#x} not replaced: {e}", s.track_made.rva))?;
    patch("the contexts' slot mask", s.context_slots.rva, s.context_slots.old, &with_last(&s.context_slots, &[((1u32 << threads) - 1) as u8]))?;
    // `XIAOHU_TITLE_ASYNC_COMPUTE=1`: its places changed, or (nothing of
    // them written) the title's switch off as without it.
    let on = keep_async
        && crate::subrender_async::keep(base)
            .inspect_err(|e| tracing::warn!("async compute: {e}; it stays off"))
            .is_ok();
    let effective = Plan { disable_async: plan.disable_async && !on, ..plan };
    effective.finish(place_runner, disable_async)?;
    patch("the count", s.count.rva, s.count.old, &with_last(&s.count, &(threads as u32).to_le_bytes()))?;
    Ok(on)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewport_refresh_visits_each_slot_once_and_retries_failed_allocations() {
        for (fail, expected) in [(None, &[22, 23, 24, 25][..]), (Some(23), &[22, 23, 23, 24, 25][..])] {
            let mut seen = Vec::new();
            refresh_slots(&[21, 22, 23], |slot| {
                seen.push(slot);
                Some(slot) != fail || seen.len() == 3
            });
            assert_eq!(seen, expected);
        }
    }

    #[test]
    fn only_auto_reads_topology() {
        let unexpected = || -> Option<usize> { panic!("only auto should query topology") };
        assert_eq!(asked(8, None, unexpected), 8);
        assert_eq!(asked(7, None, unexpected), 7);
        for n in 5..=8 {
            assert_eq!(asked(8, Some(&format!(" {n} ")), unexpected), n);
        }
        for invalid in ["", "invalid", "4", "9"] {
            assert_eq!(asked(8, Some(invalid), unexpected), 5);
        }
        assert_eq!(asked(7, Some("8"), unexpected), 5);
    }

    #[test]
    fn auto_caps_fast_cores_at_the_build_maximum() {
        for text in ["auto", "AUTO", " Auto "] {
            for (fast, expected) in [(0, 5), (4, 5), (6, 5), (7, 7), (8, 8), (16, 8)] {
                assert_eq!(asked(8, Some(text), || Some(fast)), expected);
            }
            assert_eq!(asked(7, Some(text), || Some(16)), 7);
            assert_eq!(asked(8, Some(text), || None), 8);
        }
    }

    #[test]
    fn stock_scheduler_needs_no_extended_tables_and_preserves_native_async() {
        for (scheduled, request, expected) in [
            (true, None, (Some(5), false)),
            (true, Some(true), (Some(5), false)),
            (true, Some(false), (Some(5), true)),
            (false, Some(false), (None, true)),
            (false, None, (None, false)),
            (false, Some(true), (None, false)),
        ] {
            let plan = Plan::new(asked(8, Some("5"), || Some(16)), scheduled, request);
            let mut runner = None;
            let mut disabled = false;
            plan.finish(
                || { runner = Some(plan.threads); Ok(()) },
                || { disabled = true; Ok(()) },
            ).unwrap();
            assert_eq!((runner, disabled), expected);
        }
    }

    #[test]
    fn expansion_disables_explicit_async_even_without_the_scheduler() {
        for scheduled in [false, true] {
            for workers in 6..=8 {
                let plan = Plan::new(workers, scheduled, Some(true));
                let mut disabled = false;
                plan.finish(|| Ok(()), || { disabled = true; Ok(()) }).unwrap();
                assert!(disabled, "{workers} workers, scheduled={scheduled}");
            }
        }
    }

    fn subrender_table() -> &'static Subrender {
        xiaohu_game::KNOWN_BUILDS
            .iter()
            .filter_map(|build| xiaohu_game::hooks::hooks(build.blake3))
            .find_map(|hooks| hooks.subrender)
            .expect("a build with recording thread hooks")
    }

    #[test]
    fn viewport_hooks_require_every_allocation_and_sized_free() {
        let s = subrender_table();
        assert_eq!(s.grown.len(), 8, "allocation and sized free for each of four objects");
        assert!(s.built.len() >= 2);
        for fail in 0..=s.grown.len() {
            let mut grown = 0;
            let mut hooks = Vec::new();
            let result = place_viewports(
                s,
                |_, _| {
                    if grown == fail {
                        return Err("size patch failed".into());
                    }
                    grown += 1;
                    Ok(())
                },
                |k, b| {
                    hooks.push((k, b.call.rva));
                    Ok(())
                },
            );
            assert_eq!(grown, fail);
            if fail < s.grown.len() {
                assert!(result.unwrap_err().contains("size patch"));
                assert!(hooks.is_empty(), "installed hooks after only {fail} size patches");
            } else {
                result.unwrap();
                assert_eq!(hooks, s.built.iter().enumerate().map(|(k, b)| (k, b.call.rva)).collect::<Vec<_>>());
            }
        }
    }

    #[test]
    fn partial_placement_returns_an_error_without_publishing_callbacks() {
        let s = subrender_table();
        // A private instance of LIVE lets the success case publish without affecting other tests.
        let published = OnceLock::new();
        let live = || Live { table: s, base: 0, homes: vec![], added: &s.added[..1] };
        for (fail_size, expected) in [(true, "sized free failed"), (false, "second hook failed")] {
            let result = install(&published, live(), |_| {
                assert!(published.get().is_none(), "callbacks active before placement finished");
                place_viewports(
                    s,
                    |site, _| {
                        if fail_size && site.rva == s.grown[1].0.rva {
                            return Err("sized free failed".into());
                        }
                        Ok(())
                    },
                    |k, _| {
                        if k == 1 {
                            return Err("second hook failed".into());
                        }
                        Ok(())
                    },
                )
            });
            let error = result.unwrap_err();
            assert!(error.contains(expected), "{error}");
            assert!(error.contains("XIAOHU_SUBRENDER_WORKERS=5"), "{error}");
            assert!(published.get().is_none(), "callbacks active after {expected}");
        }

        install(&published, live(), |_| place_viewports(s, |_, _| Ok(()), |_, _| Ok(()))).unwrap();
        assert!(published.get().is_some(), "callbacks inactive after placement");
    }

    #[test]
    fn duplicate_install_preserves_the_original_callback_state() {
        let s = subrender_table();
        let published = OnceLock::new();
        let live = |base| Live { table: s, base, homes: vec![], added: &s.added[..1] };
        install(&published, live(1), |_| Ok(())).unwrap();
        let error = install(&published, live(2), |_| Ok(())).unwrap_err();
        assert!(error.contains("callback state already installed"), "{error}");
        assert_eq!(published.get().map(|live| live.base), Some(1));
    }

    #[test]
    fn few_cores_get_fewer_recorders_and_never_async_compute_by_it() {
        let of = |few, threads, asked| with_few_cores(few, threads, asked, false);
        for threads in [5, 8] {
            for asked in [None, Some(false), Some(true)] {
                assert_eq!(of(None, threads, asked), (threads, asked), "off, or more than twelve processors");
            }
        }
        assert_eq!(of(Some(12), 8, None), (6, Some(false)));
        assert_eq!(of(Some(6), 8, None), (5, Some(false)));
        // The title's five without async compute: only that one write.
        let (threads, async_compute) = of(Some(6), 8, None);
        let plan = Plan::new(threads, false, async_compute);
        assert!(plan.threads == BUILT && plan.disable_async);
        assert!(!Plan::new(BUILT, false, None).disable_async, "five alone keep it on");
        // The player's own word stands, and a count that was five already is left alone.
        assert_eq!(of(Some(6), 8, Some(true)), (5, Some(true)));
        assert_eq!(of(Some(6), 5, None), (5, None));
        assert_eq!(with_few_cores(Some(12), 8, None, true), (6, None), "XIAOHU_TITLE_ASYNC_COMPUTE=1");
    }

    #[test]
    fn asked_defaults_to_most_when_auto_off() {
        assert_eq!(resolve_asked(8, None, false, 4), Some(8));
        assert_eq!(resolve_asked(8, None, false, 6), Some(8));
        assert_eq!(resolve_asked(8, None, false, 8), Some(8));
        assert_eq!(resolve_asked(5, None, false, 8), None);
    }

    #[test]
    fn asked_auto_keeps_native_five_for_six_or_fewer_fast_cores() {
        for cores in [2, 4, 6] {
            assert_eq!(
                resolve_asked(8, None, true, cores),
                None,
                "expected native 5 workers for {cores} fast/physical cores"
            );
        }
    }

    #[test]
    fn asked_auto_keeps_most_above_six_fast_cores_and_unknown_zero() {
        for cores in [0, 7, 8, 12, 16] {
            assert_eq!(
                resolve_asked(8, None, true, cores),
                Some(8),
                "expected 8 workers for {cores} fast/physical cores"
            );
        }
    }

    #[test]
    fn asked_explicit_env_always_overrides_auto() {
        assert_eq!(resolve_asked(8, Some("8"), true, 6), Some(8));
        assert_eq!(resolve_asked(8, Some("6"), true, 6), Some(6));
        assert_eq!(resolve_asked(8, Some(" 7 "), true, 4), Some(7));
        assert_eq!(resolve_asked(8, Some("5"), true, 16), None);
        assert_eq!(resolve_asked(8, Some("5"), false, 16), None);
        assert_eq!(resolve_asked(8, Some("99"), true, 16), None);
        assert_eq!(resolve_asked(8, Some("bad"), true, 6), None);
    }

    #[test]
    fn cpug_track_cell_tls_cache_matches_slow_and_microbench() {
        use std::hint::black_box;
        use std::time::Instant;

        let entries: Vec<usize> = (1..=64usize).map(|i| 0x7000_0000 + i * 128).collect();
        for &e in &entries {
            for slot in 5..=7usize {
                for kind in 0..=1usize {
                    let at = ((slot - BUILT) * 2 + kind).min(5);
                    let expected = &track_cell_slow(e)[at] as *const _;
                    let got = track_cell(e, slot, kind);
                    assert_eq!(got, expected, "TLS cache pointer mismatch for entry={e:#x} slot={slot} kind={kind}");
                }
            }
        }
        // Verify `track_made` zeroes the exact same cells visible through TLS cache.
        let p = track_cell(entries[0], 5, 0);
        // SAFETY: `p` points to leaked static `AtomicU64`.
        unsafe { (*p).store(0xDEAD_BEEF, Ordering::Relaxed) };
        track_made(entries[0], 0);
        assert_eq!(unsafe { (*p).load(Ordering::Relaxed) }, 0);

        // Microbenchmark: 100k lookups across 64 working-set entries.
        let iters = 100_000usize;
        let t0 = Instant::now();
        for i in 0..iters {
            let e = entries[i & 63];
            let at = ((5 - BUILT) * 2) as usize;
            black_box(&track_cell_slow(black_box(e))[at] as *const _);
        }
        let slow_ns = t0.elapsed().as_nanos() as f64 / iters as f64;

        let t1 = Instant::now();
        for i in 0..iters {
            let e = entries[i & 63];
            black_box(track_cell(black_box(e), 5, 0));
        }
        let fast_ns = t1.elapsed().as_nanos() as f64 / iters as f64;
        eprintln!(
            "bench_cpug_track_cell: rwlock_hashmap={slow_ns:.2} ns/call -> tls_cache={fast_ns:.2} ns/call ({:.2}x)",
            slow_ns / fast_ns.max(0.01)
        );
    }
    #[test]
    fn track_cell_tls_returns_stable_pointers_and_observes_in_place_reset() {
        let entry = 0x1000_2040usize;
        let p1 = track_cell(entry, BUILT, 0);
        let p2 = track_cell(entry, BUILT, 0);
        assert_eq!(p1, p2);
        // SAFETY: `track_cell` returns a valid `&'static AtomicU64`.
        unsafe { (*p1).store(0xDEAD_BEEF, Ordering::Relaxed) };
        track_made(entry, 0);
        assert_eq!(unsafe { (*p2).load(Ordering::Relaxed) }, 0);

        // Second thread resolves the exact same backing cell pointer.
        let other = std::thread::spawn(move || track_cell(entry, BUILT, 0) as usize)
            .join()
            .unwrap();
        assert_eq!(other, p1 as usize);
    }

    #[test]
    fn shadow_view_tls_copies_first_view_and_reuses_slot() {
        let mut first_view = [0u8; 32];
        for (i, b) in first_view.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(3);
        }
        let table = [first_view.as_ptr() as usize];
        let table_ptr = table.as_ptr() as usize;
        let row = &table_ptr as *const usize as usize;
        let v1 = shadow_view(row, 5 << 4, 0);
        let v2 = shadow_view(row, 5 << 4, 0);
        assert_eq!(v1, v2);
        // SAFETY: `shadow_view` returns a leaked 32-byte `View`.
        let copied = unsafe { std::slice::from_raw_parts(v1 as *const u8, 32) };
        assert_eq!(copied, &first_view);
    }

    #[test]
    fn hash_usize_spreads_power_of_two_spaced_addresses_across_shards_and_tls() {
        let mut shards = std::collections::HashSet::new();
        let mut slots = std::collections::HashSet::new();
        for i in 0..64usize {
            let addr = 0x1_0000_0000usize + i * 4096;
            let h = hash_usize(addr);
            shards.insert(h & (SHARDS - 1));
            slots.insert(h & (TRACK_TLS_SIZE - 1));
        }
        assert!(shards.len() >= 32, "expected wide shard spread, got {}", shards.len());
        assert!(slots.len() >= 56, "expected wide TLS spread, got {}", slots.len());
    }

    #[test]
    fn one_shot_calls_are_the_retail_bytes() {
        // As they stand in the image: `call 0x11fa20` in front of 0x986b03 and 0x32b59a8.
        assert_eq!(one_shot_call(TASK_YIELD_RETURN), [0xE8, 0x1D, 0x8F, 0x79, 0xFF]);
        assert_eq!(one_shot_call(0x032B_59A8), [0xE8, 0x78, 0xA0, 0xE6, 0xFC]);
        assert_eq!(TASK_YIELD_CHECKS[1].rva, ONE_SHOT_YIELD + 9);
        assert!(xiaohu_hle::modules::waits::ONE_SHOT_YIELDS.contains(&TASK_YIELD_RETURN));
    }

    #[test]
    fn task_yield_byte_checks_decode_retail_targets_and_reject_mismatches() {
        let [caller, claim, tail] = &TASK_YIELD_CHECKS;
        let rel32 = |check: &YieldByteCheck, at: usize| {
            let rel = i32::from_le_bytes(check.expected[at..at + 4].try_into().unwrap());
            (check.rva + at + 4).wrapping_add_signed(rel as isize)
        };
        let call_off = TASK_YIELD_RETURN - 5 - caller.rva;
        assert_eq!(caller.expected[call_off], 0xE8);
        let callee = rel32(caller, call_off + 1);
        assert_eq!(callee, 0x0011_FA20);
        assert_eq!(claim.rva, callee + 9);
        let n = claim.expected.len();
        assert_eq!(claim.expected[n - 7..n - 5], [0x0F, 0x84]);
        assert_eq!(rel32(claim, n - 5), tail.rva);
        assert_eq!(claim.expected[n - 1], 0xC3);
        assert_eq!(tail.expected[..5], [0x31, 0xC9, 0x48, 0xFF, 0x25]);
        assert_eq!(rel32(tail, 5), 0x0679_3B98);

        for check in &TASK_YIELD_CHECKS {
            let mut buf = check.expected.to_vec();
            let local = [YieldByteCheck { rva: 0, ..*check }];
            assert!(verify_yield_checks(&local, |rva, len| &buf[rva..rva + len]).is_ok());
            buf[0] ^= 1;
            assert_eq!(
                verify_yield_checks(&local, |rva, len| &buf[rva..rva + len]),
                Err(check.name)
            );
        }
    }
}
