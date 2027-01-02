//! Fast path for the title's per-frame bump allocator (`+0x3_1E30`).
//!
//! `XIAOHU_NATIVE_PC_FRAME_HEAP_FAST=1` (closed, [`SOUND`]` = false`) tried per-thread 8 KiB pieces.
//! `XIAOHU_NATIVE_PC_FRAME_HEAP_PLAIN=1` (off by default) keeps no pieces and no epochs: it computes
//! the exact same answer and state word as `+0x3_1E30` with one `lock cmpxchg` (`SeqCst`) on the
//! title's state word (`+0x77A_E340`), dropping the two 64-bit divisions for power-of-two and
//! `3 * 2^k` alignments (`0x30` in class 9), and falls back to the title's own function on anything
//! unusual (size, alignment, class, full heap, uninitialized heap).
//! `XIAOHU_NATIVE_PC_FRAME_HEAP_PLAIN=check` calls the title's own function and compares 1 in 16
//! uncontended calls against our calculation.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

const SWITCH: &str = "XIAOHU_NATIVE_PC_FRAME_HEAP_FAST";
const PLAIN_SWITCH: &str = "XIAOHU_NATIVE_PC_FRAME_HEAP_PLAIN";
const ALIGN_CLASSES: usize = 11;

const FRAMEHEAP_AT: usize = 0x3_1E30;
/// `push r15..rbx`; `sub rsp, 0x38` (16 bytes, no RIP-relative operands).
const FRAMEHEAP_ENTRY: [u8; 16] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x38,
];

/// RIP-relative `lea` instructions inside `+0x3_1E30` naming the per-class
/// alignment table, per-heap bias, base, buffers, and state words.
const FRAMEHEAP_LEAS: [(usize, [u8; 7], usize); 5] = [
    (0x3_1E45, [0x48, 0x8D, 0x15, 0x74, 0x67, 0x1D, 0x06], 0x620_85C0),
    (0x3_1EB2, [0x48, 0x8D, 0x0D, 0xE7, 0xC3, 0x77, 0x07], 0x77A_E2A0),
    (0x3_1EB9, [0x48, 0x8D, 0x35, 0x50, 0xC4, 0x77, 0x07], 0x77A_E310),
    (0x3_1ECE, [0x48, 0x8D, 0x0D, 0xFB, 0xC2, 0x77, 0x07], 0x77A_E1D0),
    (0x3_1EE0, [0x48, 0x8D, 0x05, 0x59, 0xC4, 0x77, 0x07], 0x77A_E340),
];
const FRAMEHEAP_BUFFER_STRIDE: usize = 0x18;
const HEAPS: usize = 6;
const PIECE: u32 = 8192;
const SMALL: u32 = 1024;

/// Whether the switch may put this in place. It may not: what is wrong is in the plan, and no small change mends it.
///
/// * A thread keeps what it does not use of its piece, up to [`PIECE`] bytes in each heap and from each end, and the rest of a piece that is too short
///   for what is asked is lost. A heap that just held a frame with the title's own code can run over with ours, and one that runs over stops the game
///   (`int3` at `+0x3_1F50` and `+0x3_202C`). How much is lost goes with what is asked for, so holding some of a heap back is no bound for it.
/// * `render::turns` writes down how much of a heap the card gets, and only then [`turning`] keeps pieces from being taken: one that is taken in between
///   is not copied. To call it earlier is not enough. While a heap turns, who asks goes to the title's code, which takes room all the same: he would
///   have to wait.
/// * Who got his room just before a turn may write into it behind it. [`BUMPING`] knows who takes room, not who still writes, and nobody says when he
///   is done.
const SOUND: bool = false;

type Alloc = extern "win64" fn(u64, u64, u64, u64, u64) -> u64;

static INSTALLED: AtomicBool = AtomicBool::new(false);
/// `0` = off, `1` = `=1` plain division-free bump, `2` = `=check` compare 1 in 16 against title.
static PLAIN_MODE: AtomicU8 = AtomicU8::new(0);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static TABLES: [AtomicUsize; 5] = [const { AtomicUsize::new(0) }; 5];
/// Frames turned since start (incremented once per frame in [`turned`] when plain/check is active).
static FRAMES: AtomicU64 = AtomicU64::new(0);
static LAST_FRAMES: AtomicU64 = AtomicU64::new(0);
static LAST_CALLS: AtomicU64 = AtomicU64::new(0);
static LAST_COMPARED: AtomicU64 = AtomicU64::new(0);
static DIFFERENT: AtomicU64 = AtomicU64::new(0);
static CHECK_STOPPED: AtomicBool = AtomicBool::new(false);

/// Per-thread counters on their own cache line so hot-path allocations never touch a shared atomic.
#[repr(align(128))]
struct ThreadCounts {
    calls: AtomicU64,
    compared: AtomicU64,
}

static THREAD_COUNTS: Mutex<Vec<&'static ThreadCounts>> = Mutex::new(Vec::new());
thread_local! {
    static MINE: (&'static ThreadCounts, Cell<u32>) = {
        let mine: &'static ThreadCounts = Box::leak(Box::new(ThreadCounts {
            calls: AtomicU64::new(0),
            compared: AtomicU64::new(0),
        }));
        THREAD_COUNTS.lock().unwrap_or_else(PoisonError::into_inner).push(mine);
        (mine, Cell::new(0))
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlainMode {
    Off,
    Plain,
    Check,
}

fn plain_mode(said: Option<&str>) -> PlainMode {
    match said.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("check") => PlainMode::Check,
        Some(v) if v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes") || v.eq_ignore_ascii_case("on") => PlainMode::Plain,
        _ => PlainMode::Off,
    }
}

#[inline(always)]
fn note_call() -> u32 {
    MINE.try_with(|(mine, seq)| {
        // Only this thread writes its counter: plain load+store emits no `lock` prefix.
        mine.calls.store(mine.calls.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
        let n = seq.get();
        seq.set(n.wrapping_add(1));
        n
    })
    .unwrap_or(1)
}

#[inline(always)]
fn note_compared() {
    let _ = MINE.try_with(|(mine, _)| {
        mine.compared.store(mine.compared.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
    });
}

/// Periodic report line when `XIAOHU_NATIVE_PC_FRAME_HEAP_PLAIN` (`=1` or `=check`) is active.
pub(crate) fn line() -> Option<String> {
    if PLAIN_MODE.load(Ordering::Relaxed) == 0 {
        return None;
    }
    let (calls, compared) = {
        let all = THREAD_COUNTS.lock().unwrap_or_else(PoisonError::into_inner);
        all.iter().fold((0u64, 0u64), |(c, m), t| (c + t.calls.load(Ordering::Relaxed), m + t.compared.load(Ordering::Relaxed)))
    };
    let frames = FRAMES.load(Ordering::Relaxed);
    let calls_delta = calls.saturating_sub(LAST_CALLS.swap(calls, Ordering::Relaxed));
    let compared_delta = compared.saturating_sub(LAST_COMPARED.swap(compared, Ordering::Relaxed));
    let frames_delta = frames.saturating_sub(LAST_FRAMES.swap(frames, Ordering::Relaxed));
    if calls_delta == 0 && frames_delta == 0 {
        return None;
    }
    let per_frame = if frames_delta > 0 { (calls_delta + frames_delta / 2) / frames_delta } else { calls_delta };
    let diff = DIFFERENT.load(Ordering::Relaxed);
    Some(format!("frame heap: {per_frame} calls a frame, {compared_delta} compared, {diff} different"))
}
/// Even nonzero = open for allocations; odd = heap turn in progress; 0 = uninitialized.
static EPOCH: AtomicU32 = AtomicU32::new(0);
/// Number of threads currently inside a guarded `bump()` call; `turning()` drains this to 0.
static BUMPING: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy)]
struct Piece {
    epoch: u32,
    base: u64,
    start: u32,
    end: u32,
}

thread_local! {
    static PIECES: [[Cell<Piece>; 2]; HEAPS] = const {
        [const { [const { Cell::new(Piece { epoch: 0, base: 0, start: 0, end: 0 }) }; 2] }; HEAPS]
    };
}

impl Piece {
    #[inline(always)]
    fn take(&mut self, size: u32, reverse: bool, delta: u64, align: u64) -> Option<u32> {
        if reverse {
            let top = self.end.checked_sub(size)? & 0xFFFF_FF80;
            let placed = u32::try_from(align_down(u64::from(top), delta, align)).ok()?;
            if placed > top || placed < self.start {
                return None;
            }
            self.end = placed;
            Some(placed)
        } else {
            let placed = u32::try_from(align_up(u64::from(self.start), delta, align)).ok()?;
            let end = placed.checked_add(size)?;
            if placed < self.start || end > self.end {
                return None;
            }
            self.start = end;
            Some(placed)
        }
    }
}

#[inline]
const fn next_turning_epoch(cur: u32) -> u32 {
    cur.wrapping_add(1) | 1
}

#[inline]
const fn next_turned_epoch(cur: u32) -> u32 {
    let step = if cur & 1 == 0 { 2 } else { 1 };
    let next = cur.wrapping_add(step) & !1;
    if next == 0 { 2 } else { next }
}

#[inline]
const fn epoch_open(epoch: u32) -> bool {
    epoch != 0 && (epoch & 1) == 0
}

struct BumpGuard<'a>(&'a AtomicU32);

impl Drop for BumpGuard<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

fn turning_with(epoch: &AtomicU32, bumping: &AtomicU32) {
    let cur = epoch.load(Ordering::Relaxed);
    epoch.store(next_turning_epoch(cur), Ordering::SeqCst);
    while bumping.load(Ordering::SeqCst) != 0 {
        std::hint::spin_loop();
    }
}

fn turned_with(epoch: &AtomicU32) {
    let cur = epoch.load(Ordering::Relaxed);
    epoch.store(next_turned_epoch(cur), Ordering::Release);
}

/// Called right before the title resets its frame heaps: marks a turn in
/// progress (odd epoch) so no thread reuses a previous-frame piece or enters
/// a bump, and waits for any in-flight bump to finish.
#[inline]
pub(crate) fn turning() {
    if INSTALLED.load(Ordering::Relaxed) {
        turning_with(&EPOCH, &BUMPING);
    }
}

/// Called right after the title resets its frame heaps so thread-local pieces
/// advance to a fresh even epoch before the next frame's allocations begin.
#[inline]
pub(crate) fn turned() {
    if PLAIN_MODE.load(Ordering::Relaxed) != 0 {
        FRAMES.fetch_add(1, Ordering::Relaxed);
    }
    if INSTALLED.load(Ordering::Relaxed) {
        turned_with(&EPOCH);
    }
}

fn lea_target(at: usize, lea: &[u8; 7]) -> usize {
    let displacement = i32::from_le_bytes([lea[3], lea[4], lea[5], lea[6]]);
    (at + lea.len()).wrapping_add_signed(displacement as isize)
}

fn gcd(mut u: u64, mut v: u64) -> u64 {
    if u == 0 || v == 0 {
        return u | v;
    }
    let shift = (u | v).trailing_zeros();
    u >>= u.trailing_zeros();
    loop {
        v >>= v.trailing_zeros();
        if u > v {
            std::mem::swap(&mut u, &mut v);
        }
        v -= u;
        if v == 0 {
            return u << shift;
        }
    }
}

/// `table * caller / gcd`, wrapping as the title's `imul`/`div` do; `None` for
/// a zero alignment, which falls back to the title's original code.
#[inline(always)]
fn lcm(table: u64, caller: u64) -> Option<u64> {
    if table == 0 || caller == 0 {
        return None;
    }
    if table.is_power_of_two()
        && caller.is_power_of_two()
        && table.trailing_zeros() + caller.trailing_zeros() < 64
    {
        return Some(table.max(caller));
    }
    if table == 0x30 && caller.is_power_of_two() && caller <= 1 << 57 {
        return Some(if caller <= 16 { 0x30 } else { caller * 3 });
    }
    let value = table.wrapping_mul(caller) / gcd(table, caller);
    (value != 0).then_some(value)
}

#[inline(always)]
fn rem(x: u64, align: u64) -> u64 {
    if align.is_power_of_two() {
        x & (align - 1)
    } else {
        let shift = align.trailing_zeros();
        if (align >> shift) == 3 {
            // `align = 3 << shift` (class 9 `0x30` with any power-of-two caller align): `u64 % 3` lowers to multiply-high, zero `div`.
            let low_mask = (1u64 << shift) - 1;
            (((x >> shift) % 3) << shift) | (x & low_mask)
        } else {
            x % align
        }
    }
}

#[inline(always)]
fn align_up(off: u64, delta: u64, align: u64) -> u64 {
    let sum = delta.wrapping_add(off);
    if align.is_power_of_two() {
        let r = sum & (align - 1);
        if r == 0 { off } else { off.wrapping_add(align - r) }
    } else if rem(sum, align) == 0 {
        off
    } else {
        align
            .wrapping_add(off)
            .wrapping_sub(1)
            .wrapping_sub(rem(align.wrapping_add(sum).wrapping_sub(1), align))
    }
}

#[inline(always)]
fn align_down(off: u64, delta: u64, align: u64) -> u64 {
    off.wrapping_sub(rem(delta.wrapping_add(off), align))
}

/// Computes `(placed_offset, next_state)` for one step from `seen`, matching `+0x31E30` bit-for-bit,
/// or returns `None` when unusual or overflowing so the caller falls back to the title's original function.
#[inline(always)]
fn plan_step(seen: u64, size: u32, reverse: bool, delta: u64, align: u64) -> Option<(u32, u64)> {
    const MAX_OFFSET: u32 = i32::MAX as u32;
    if size > MAX_OFFSET || align == 0 || align > u64::from(MAX_OFFSET) {
        return None;
    }
    let fwd = seen as u32;
    let rev = (seen >> 32) as u32;
    if fwd > MAX_OFFSET || rev > MAX_OFFSET || fwd > rev {
        return None;
    }
    if reverse {
        // Title +0x31f0f..+0x31f16: 32-bit `rev - size`, then `& 0xFFFFFF80`, then `align_down`.
        // Note: applies even at `size == 0` (`rev` retreats to `align_down(rev & 0xFFFFFF80)`).
        let top = rev.checked_sub(size)? & 0xFFFF_FF80;
        let aligned = align_down(u64::from(top), delta, align);
        if aligned > u64::from(top) {
            return None;
        }
        let placed = u32::try_from(aligned).ok()?;
        // Title +0x31f1e: signed `fwd <= placed`.
        if placed < fwd || placed > rev {
            return None;
        }
        Some((placed, u64::from(fwd) | (u64::from(placed) << 32)))
    } else {
        // Title +0x31fe8..+0x31ff9: `align_up(fwd, delta, align)`, `end = placed + size`, signed `end <= rev`.
        // Note: at `size == 0`, `fwd` still advances to `placed` and returns `base + placed`.
        let aligned = align_up(u64::from(fwd), delta, align);
        if aligned < u64::from(fwd) {
            return None;
        }
        let placed = u32::try_from(aligned).ok()?;
        let end = placed.checked_add(size)?;
        if end > MAX_OFFSET || end > rev {
            return None;
        }
        Some((placed, u64::from(end) | (u64::from(rev) << 32)))
    }
}

fn bump(state: &AtomicU64, size: u32, reverse: bool, delta: u64, align: u64) -> Option<u32> {
    let mut seen = state.load(Ordering::Acquire);
    loop {
        let (placed, next) = plan_step(seen, size, reverse, delta, align)?;
        // Strong `SeqCst` CAS matches the title's `lock cmpxchg` at `+0x31fbe` and `+0x320b2`.
        match state.compare_exchange(seen, next, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return Some(placed),
            Err(now) => {
                std::hint::spin_loop();
                seen = now;
            }
        }
    }
}

/// Whether `actual_ptr` and `state_after` belong to `state_before` alone (no other thread allocated or turned the heap between).
fn nobody_came_between(
    state_before: u64,
    state_after: u64,
    heap_base_before: u64,
    heap_base_after: u64,
    actual_ptr: u64,
    size: u32,
    reverse: bool,
    align: u64,
) -> bool {
    if heap_base_after != heap_base_before {
        return false;
    }
    let (fwd0, rev0) = (state_before as u32, (state_before >> 32) as u32);
    let (fwd1, rev1) = (state_after as u32, (state_after >> 32) as u32);
    let Some(actual_off) = actual_ptr.checked_sub(heap_base_before).and_then(|d| u32::try_from(d).ok()) else {
        return false;
    };
    if reverse {
        let Some(top0) = rev0.checked_sub(size).map(|v| v & 0xFFFF_FF80) else {
            return false;
        };
        fwd1 == fwd0 && rev1 == actual_off && actual_off <= top0 && u64::from(top0 - actual_off) < align
    } else {
        rev1 == rev0 && actual_off.checked_add(size) == Some(fwd1) && actual_off >= fwd0 && u64::from(actual_off - fwd0) < align
    }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn bump_guarded_with(
    epoch_word: &AtomicU32,
    bumping_word: &AtomicU32,
    expected_epoch: u32,
    state: &AtomicU64,
    size: u32,
    reverse: bool,
    delta: u64,
    align: u64,
) -> Option<u32> {
    if !epoch_open(expected_epoch) {
        return None;
    }
    bumping_word.fetch_add(1, Ordering::SeqCst);
    let _guard = BumpGuard(bumping_word);
    if epoch_word.load(Ordering::SeqCst) != expected_epoch {
        return None;
    }
    bump(state, size, reverse, delta, align)
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn small_with(
    epoch_word: &AtomicU32,
    bumping_word: &AtomicU32,
    expected_epoch: u32,
    heap_base: u64,
    state: &AtomicU64,
    heap: usize,
    size: u32,
    reverse: bool,
    delta: u64,
    align: u64,
) -> Option<u32> {
    if size == 0 || size > SMALL || align > u64::from(SMALL) || heap >= HEAPS || !epoch_open(expected_epoch) {
        return None;
    }
    PIECES
        .try_with(|pieces| {
            let slot = &pieces[heap][usize::from(reverse)];
            let mut piece = slot.get();
            if piece.epoch == expected_epoch && piece.base == heap_base {
                if let Some(placed) = piece.take(size, reverse, delta, align) {
                    if epoch_word.load(Ordering::Acquire) != expected_epoch {
                        return None;
                    }
                    slot.set(piece);
                    return Some(placed);
                }
            }
            let start = bump_guarded_with(epoch_word, bumping_word, expected_epoch, state, PIECE, reverse, delta, 128)?;
            let end = start.checked_add(PIECE)?;
            let mut fresh = Piece { epoch: expected_epoch, base: heap_base, start, end };
            let placed = fresh.take(size, reverse, delta, align)?;
            if epoch_word.load(Ordering::Acquire) != expected_epoch {
                return None;
            }
            slot.set(fresh);
            Some(placed)
        })
        .ok()
        .flatten()
}

#[cold]
#[inline(never)]
fn original(size: u64, reverse: u64, class: u64, align: u64, heap: u64) -> u64 {
    // SAFETY: `detour` published the relocated entry before the hook could be reached.
    let f = unsafe { std::mem::transmute::<usize, Alloc>(ORIGINAL.load(Ordering::Acquire)) };
    f(size, reverse, class, align, heap)
}

extern "win64" fn alloc(size: u64, reverse: u64, class: u64, align: u64, heap: u64) -> u64 {
    let heap_at = heap as u32 as usize;
    if heap_at >= HEAPS {
        return original(size, reverse, class, align, heap);
    }
    let epoch = EPOCH.load(Ordering::Acquire);
    if !epoch_open(epoch) {
        return original(size, reverse, class, align, heap);
    }
    let table_addr = |i: usize| TABLES[i].load(Ordering::Relaxed);
    let (aligns, biases, bases, buffers, states) =
        (table_addr(0), table_addr(1), table_addr(2), table_addr(3), table_addr(4));
    // SAFETY: the title's alignment table, indexed by the class it passes.
    let class_align = unsafe { *((aligns + (class as u32 as usize) * 8) as *const u64) };
    let Some(align_lcm) = lcm(class_align, align) else {
        return original(size, reverse, class, align, heap);
    };
    // SAFETY: the title's per-heap arrays verified at install time, bounded by `HEAPS`.
    let (delta, heap_base, state) = unsafe {
        let bias = u64::from(((biases + heap_at * 4) as *const u32).read_volatile());
        let heap_base = ((bases + heap_at * 8) as *const u64).read_volatile();
        let buffer = ((buffers + heap_at * FRAMEHEAP_BUFFER_STRIDE) as *const u64).read_volatile();
        let state = AtomicU64::from_ptr((states + heap_at * 8) as *mut u64);
        (bias.wrapping_add(heap_base).wrapping_sub(buffer), heap_base, state)
    };
    if heap_base == 0 || EPOCH.load(Ordering::Acquire) != epoch {
        return original(size, reverse, class, align, heap);
    }
    let Some(size32) = u32::try_from(size).ok().filter(|&s| s <= i32::MAX as u32) else {
        return original(size, reverse, class, align, heap);
    };
    let reverse_end = reverse as u8 != 0;
    if let Some(offset) = small_with(&EPOCH, &BUMPING, epoch, heap_base, state, heap_at, size32, reverse_end, delta, align_lcm) {
        super::gap::did(super::gap::Did::Room, 1, 1);
        return u64::from(offset).wrapping_add(heap_base);
    }
    super::gap::did(super::gap::Did::Room, 0, 1);
    match bump_guarded_with(&EPOCH, &BUMPING, epoch, state, size32, reverse_end, delta, align_lcm) {
        Some(offset) => u64::from(offset).wrapping_add(heap_base),
        None => original(size, reverse, class, align, heap),
    }
}

extern "win64" fn alloc_plain(size: u64, reverse: u64, class: u64, align: u64, heap: u64) -> u64 {
    note_call();
    let heap_at = heap as u32 as usize;
    let class_at = class as u32 as usize;
    if heap_at >= HEAPS || class_at >= ALIGN_CLASSES {
        return original(size, reverse, class, align, heap);
    }
    let Some(size32) = u32::try_from(size).ok().filter(|&s| s <= i32::MAX as u32) else {
        return original(size, reverse, class, align, heap);
    };
    let table_addr = |i: usize| TABLES[i].load(Ordering::Relaxed);
    let (aligns, biases, bases, buffers, states) =
        (table_addr(0), table_addr(1), table_addr(2), table_addr(3), table_addr(4));
    // SAFETY: the title's alignment table (`+0x62085C0`), bounded by `ALIGN_CLASSES` (11).
    let class_align = unsafe { *((aligns + class_at * 8) as *const u64) };
    let Some(align_lcm) = lcm(class_align, align) else {
        return original(size, reverse, class, align, heap);
    };
    // SAFETY: the title's per-heap arrays verified at install time, bounded by `HEAPS` (6).
    let (delta, heap_base, state) = unsafe {
        let bias = u64::from(((biases + heap_at * 4) as *const u32).read_volatile());
        let heap_base = ((bases + heap_at * 8) as *const u64).read_volatile();
        let buffer = ((buffers + heap_at * FRAMEHEAP_BUFFER_STRIDE) as *const u64).read_volatile();
        let state = AtomicU64::from_ptr((states + heap_at * 8) as *mut u64);
        (bias.wrapping_add(heap_base).wrapping_sub(buffer), heap_base, state)
    };
    if heap_base == 0 {
        return original(size, reverse, class, align, heap);
    }
    let reverse_end = reverse as u8 != 0;
    match bump(state, size32, reverse_end, delta, align_lcm) {
        Some(offset) => {
            // Re-read heap base after CAS, matching title `+0x320c7`.
            // SAFETY: as above.
            let base_after = unsafe { ((bases + heap_at * 8) as *const u64).read_volatile() };
            u64::from(offset).wrapping_add(base_after)
        }
        None => original(size, reverse, class, align, heap),
    }
}

extern "win64" fn alloc_check(size: u64, reverse: u64, class: u64, align: u64, heap: u64) -> u64 {
    let seq = note_call();
    if (seq & 15) != 0 || CHECK_STOPPED.load(Ordering::Relaxed) {
        return original(size, reverse, class, align, heap);
    }
    let heap_at = heap as u32 as usize;
    let class_at = class as u32 as usize;
    let Some(size32) = u32::try_from(size).ok().filter(|&s| s <= i32::MAX as u32) else {
        return original(size, reverse, class, align, heap);
    };
    if heap_at >= HEAPS || class_at >= ALIGN_CLASSES {
        return original(size, reverse, class, align, heap);
    }
    let table_addr = |i: usize| TABLES[i].load(Ordering::Relaxed);
    let (aligns, biases, bases, buffers, states) =
        (table_addr(0), table_addr(1), table_addr(2), table_addr(3), table_addr(4));
    // SAFETY: alignment table and per-heap arrays verified at install time, bounded by `ALIGN_CLASSES` / `HEAPS`.
    let (class_align, delta, heap_base_before, state) = unsafe {
        let class_align = *((aligns + class_at * 8) as *const u64);
        let bias = u64::from(((biases + heap_at * 4) as *const u32).read_volatile());
        let heap_base = ((bases + heap_at * 8) as *const u64).read_volatile();
        let buffer = ((buffers + heap_at * FRAMEHEAP_BUFFER_STRIDE) as *const u64).read_volatile();
        let state = AtomicU64::from_ptr((states + heap_at * 8) as *mut u64);
        (class_align, bias.wrapping_add(heap_base).wrapping_sub(buffer), heap_base, state)
    };
    if heap_base_before == 0 {
        return original(size, reverse, class, align, heap);
    }
    let Some(align_lcm) = lcm(class_align, align) else {
        return original(size, reverse, class, align, heap);
    };
    let reverse_end = reverse as u8 != 0;
    let state_before = state.load(Ordering::Acquire);
    let Some((expected_off, expected_state)) = plan_step(state_before, size32, reverse_end, delta, align_lcm) else {
        return original(size, reverse, class, align, heap);
    };
    let expected_ptr = u64::from(expected_off).wrapping_add(heap_base_before);
    let actual_ptr = original(size, reverse, class, align, heap);
    let state_after = state.load(Ordering::Acquire);
    // SAFETY: as above.
    let heap_base_after = unsafe { ((bases + heap_at * 8) as *const u64).read_volatile() };
    if nobody_came_between(state_before, state_after, heap_base_before, heap_base_after, actual_ptr, size32, reverse_end, align_lcm) {
        note_compared();
        if actual_ptr != expected_ptr || state_after != expected_state {
            if !CHECK_STOPPED.swap(true, Ordering::AcqRel) {
                DIFFERENT.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(
                    "frame heap: difference (stopping checks): size={size} reverse={reverse} class={class} align={align} heap={heap} \
                     class_align={class_align} lcm={align_lcm} delta={delta:#x} base={heap_base_before:#x} \
                     state_before={state_before:#018x} expected_ptr={expected_ptr:#x} expected_state={expected_state:#018x} \
                     actual_ptr={actual_ptr:#x} state_after={state_after:#018x}"
                );
            }
        }
    }
    actual_ptr
}

/// # Safety
/// `base` is the mapped title image and no title thread is running yet.
pub(super) unsafe fn install(base: usize) {
    if xiaohu_native_core::switch::on(SWITCH) && !SOUND {
        tracing::warn!(
            "the engine: {SWITCH} is asked for and not put in place: with it a frame heap could run over, which stops the game, and the card could miss data of a frame. The game's own code gives out the room"
        );
    }
    let mode = plain_mode(std::env::var(PLAIN_SWITCH).ok().as_deref());
    if mode == PlainMode::Off {
        if !xiaohu_native_core::switch::on(SWITCH) || !SOUND {
            return;
        }
    }
    let leas_match = FRAMEHEAP_LEAS.iter().all(|&(at, expected, target)| {
        // SAFETY: by contract, `base` is the mapped retail image.
        let bytes = unsafe { std::slice::from_raw_parts((base + at) as *const u8, expected.len()) };
        bytes == expected && lea_target(at, &expected) == target
    });
    if !leas_match {
        let name = if mode != PlainMode::Off { PLAIN_SWITCH } else { SWITCH };
        tracing::warn!("the engine: {name}: frame heap instructions differ, left as it is");
        return;
    }
    for (slot, &(_, _, rva)) in TABLES.iter().zip(&FRAMEHEAP_LEAS) {
        slot.store(base + rva, Ordering::Relaxed);
    }
    let target = match mode {
        PlainMode::Plain => alloc_plain as *const () as usize,
        PlainMode::Check => alloc_check as *const () as usize,
        PlainMode::Off => alloc as *const () as usize,
    };
    // SAFETY: prologue verified by `detour`, no RIP-relative operands, matching signature.
    match unsafe { xiaohu_native_loader::detour(base + FRAMEHEAP_AT, &FRAMEHEAP_ENTRY, &[], target, &ORIGINAL) } {
        Ok(()) => match mode {
            PlainMode::Plain => {
                PLAIN_MODE.store(1, Ordering::Release);
                tracing::info!("the engine: plain division-free frame heap allocator ({PLAIN_SWITCH}=1)");
            }
            PlainMode::Check => {
                PLAIN_MODE.store(2, Ordering::Release);
                tracing::info!("the engine: frame heap plain check mode, 1 in 16 compared ({PLAIN_SWITCH}=check)");
            }
            PlainMode::Off => {
                INSTALLED.store(true, Ordering::Release);
                tracing::info!("the engine: fast frame heap with per-thread pieces ({SWITCH}=0: not)");
            }
        },
        Err(e) => {
            let name = if mode != PlainMode::Off { PLAIN_SWITCH } else { SWITCH };
            tracing::warn!("the engine: without {name}: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program with everything [`install`] looks for: it is asked for, and the code stays the title's.
    #[test]
    fn the_switch_changes_nothing_as_long_as_it_is_not_sound() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree};
        // SAFETY: memory of the test's own, in which nothing is run; and no other test asks for this variable.
        unsafe {
            let room = VirtualAlloc(std::ptr::null(), 0x3_3000, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
            assert!(!room.is_null());
            let base = room.cast::<u8>();
            base.add(FRAMEHEAP_AT).cast::<[u8; 16]>().write_unaligned(FRAMEHEAP_ENTRY);
            for (at, lea, _) in FRAMEHEAP_LEAS {
                base.add(at).cast::<[u8; 7]>().write_unaligned(lea);
            }
            std::env::set_var(SWITCH, "1");
            install(base as usize);
            std::env::remove_var(SWITCH);
            assert_eq!(base.add(FRAMEHEAP_AT).cast::<[u8; 16]>().read_unaligned(), FRAMEHEAP_ENTRY);
            assert!(!INSTALLED.load(Ordering::Acquire));
            VirtualFree(room, 0, MEM_RELEASE);
        }
    }

    /// One reason why it is not ([`SOUND`]): eight threads ask for 64 bytes each, and a heap that is all but empty is full. Who mends that turns this around.
    #[test]
    fn pieces_fill_a_heap_that_has_room_enough_one_by_one() {
        const THREADS: u32 = 8;
        let (epoch, bumping) = (AtomicU32::new(2), AtomicU32::new(0));
        let [one_by_one, in_pieces] = [(); 2].map(|()| AtomicU64::new(u64::from(THREADS * PIECE) << 32));
        for _ in 0..THREADS {
            assert!(bump(&one_by_one, 64, false, 0, 64).is_some());
            let small = || small_with(&epoch, &bumping, 2, 0x1000_0000, &in_pieces, 3, 64, false, 0, 64);
            assert!(std::thread::scope(|s| s.spawn(small).join().unwrap()).is_some());
        }
        assert_eq!(bump(&one_by_one, 4096, false, 0, 64), Some(THREADS * 64));
        assert_eq!(bump(&in_pieces, 4096, false, 0, 64), None);
    }

    #[test]
    fn lea_targets_match_tables() {
        for &(at, lea, target) in &FRAMEHEAP_LEAS {
            assert_eq!(lea_target(at, &lea), target, "at {at:#x}");
        }
    }

    #[test]
    fn lcm_fast_and_general() {
        assert_eq!(lcm(0, 16), None);
        assert_eq!(lcm(16, 0), None);
        assert_eq!(lcm(16, 256), Some(256));
        assert_eq!(lcm(256, 16), Some(256));
        assert_eq!(lcm(0x30, 16), Some(0x30));
        assert_eq!(lcm(0x30, 32), Some(96));
        assert_eq!(lcm(0x30, 256), Some(768));
        assert_eq!(lcm(12, 18), Some(36));
    }

    #[test]
    fn align_up_and_down_match_offsets() {
        assert_eq!(align_up(0, 0, 256), 0);
        assert_eq!(align_up(1, 0, 256), 256);
        assert_eq!(align_up(16, 0x20, 0x30), 0x10);
        assert_eq!(align_down(0x180, 0, 256), 0x100);
        assert_eq!(align_down(0x100, 0x20, 0x30), 0x100);
    }

    #[test]
    fn bump_forward_and_reverse_respect_bounds() {
        let state = AtomicU64::new(0x0001_0000u64 << 32);
        let a = bump(&state, 64, false, 0, 256).unwrap();
        assert_eq!(a, 0);
        let b = bump(&state, 64, false, 0, 256).unwrap();
        assert_eq!(b, 256);
        let r = bump(&state, 128, true, 0, 256).unwrap();
        assert_eq!(r, 0xFF00);
        assert_eq!(bump(&state, 0x1_0000, false, 0, 16), None);
    }

    #[test]
    fn piece_suballocates_and_respects_epoch() {
        let mut p = Piece { epoch: 2, base: 0x1_0000, start: 0, end: PIECE };
        assert_eq!(p.take(64, false, 0, 256), Some(0));
        assert_eq!(p.take(64, false, 0, 256), Some(256));
        let mut pr = Piece { epoch: 2, base: 0x1_0000, start: 0, end: PIECE };
        assert_eq!(pr.take(128, true, 0, 256), Some(PIECE - 256));
        assert_eq!(pr.take(128, true, 0, 256), Some(PIECE - 512));
    }

    #[test]
    fn epoch_transitions_keep_turning_odd_and_turned_even_nonzero() {
        assert!(!epoch_open(0));
        let mut e = 0u32;
        for _ in 0..4 {
            let odd = next_turning_epoch(e);
            assert!(!epoch_open(odd) && odd & 1 == 1);
            let even = next_turned_epoch(odd);
            assert!(epoch_open(even) && even != e);
            e = even;
        }
        // Direct turned() without turning() also advances to a fresh even epoch.
        assert_eq!(next_turned_epoch(0), 2);
        assert_eq!(next_turned_epoch(2), 4);
        // Wraparound skips 0 so fast-path stays open after turning wraps.
        assert_eq!(next_turning_epoch(u32::MAX - 1), u32::MAX);
        assert_eq!(next_turned_epoch(u32::MAX), 2);
        assert_eq!(next_turned_epoch(u32::MAX - 1), 2);
    }

    #[test]
    fn small_rejects_turn_in_progress_and_base_change() {
        let epoch = AtomicU32::new(0);
        let bumping = AtomicU32::new(0);
        let state = AtomicU64::new(0x0010_0000u64 << 32);
        // Uninitialized (epoch 0) and turning (odd) must reject fast-path allocations.
        assert_eq!(small_with(&epoch, &bumping, 0, 0x10_0000, &state, 1, 64, false, 0, 64), None);
        turning_with(&epoch, &bumping);
        let odd = epoch.load(Ordering::Acquire);
        assert_eq!(small_with(&epoch, &bumping, odd, 0x10_0000, &state, 1, 64, false, 0, 64), None);
        // Open frame 1 at base 0x10_0000: fills a TLS piece and serves a second hit from it.
        turned_with(&epoch);
        let e1 = epoch.load(Ordering::Acquire);
        assert_eq!(small_with(&epoch, &bumping, e1, 0x10_0000, &state, 1, 64, false, 0, 64), Some(0));
        assert_eq!(small_with(&epoch, &bumping, e1, 0x10_0000, &state, 1, 64, false, 0, 64), Some(64));
        // If base changes unexpectedly under the same epoch, the cached piece is NOT reused (refills at PIECE).
        assert_eq!(small_with(&epoch, &bumping, e1, 0x20_0000, &state, 1, 64, false, 0, 64), Some(PIECE));
        // Next turn invalidates the TLS piece and resets the heap cleanly.
        turning_with(&epoch, &bumping);
        state.store(0x0010_0000u64 << 32, Ordering::Release);
        turned_with(&epoch);
        let e2 = epoch.load(Ordering::Acquire);
        assert_eq!(small_with(&epoch, &bumping, e2, 0x30_0000, &state, 1, 64, false, 0, 64), Some(0));
    }

    #[test]
    fn turning_drains_concurrent_bumps_without_stale_offsets() {
        const CAP: u32 = 0x0020_0000;
        let epoch = AtomicU32::new(2);
        let bumping = AtomicU32::new(0);
        let state = AtomicU64::new(u64::from(CAP) << 32);
        let base = AtomicU64::new(0x1000_0000);
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            let workers: Vec<_> = (0..3)
                .map(|_| {
                    s.spawn(|| {
                        while !stop.load(Ordering::Relaxed) {
                            let e = epoch.load(Ordering::Acquire);
                            if !epoch_open(e) {
                                std::hint::spin_loop();
                                continue;
                            }
                            let b = base.load(Ordering::Acquire);
                            if epoch.load(Ordering::Acquire) != e {
                                continue;
                            }
                            if let Some(off) = small_with(&epoch, &bumping, e, b, &state, 2, 128, false, 0, 64) {
                                assert!(off + 128 <= CAP);
                            }
                            if let Some(off) = bump_guarded_with(&epoch, &bumping, e, &state, 2048, false, 0, 64) {
                                assert!(off + 2048 <= CAP);
                            }
                        }
                    })
                })
                .collect();
            for turn in 1u64..=200 {
                turning_with(&epoch, &bumping);
                // (Not asked here whether `bumping` is nought: a worker that comes late counts itself in for a moment, sees the closed epoch and goes. An assert
                // that failed on it left the workers waiting for ever for the next epoch, and the test with them.)
                base.store(0x1000_0000 + turn * 0x100_0000, Ordering::Release);
                state.store(u64::from(CAP) << 32, Ordering::Release);
                turned_with(&epoch);
                std::thread::yield_now();
            }
            stop.store(true, Ordering::Relaxed);
            for w in workers {
                w.join().unwrap();
            }
        });
    }

    /// Exact alignment table from `.rdata+0x62085C0` (classes 0..=10).
    const TITLE_ALIGN_TABLE: [u64; ALIGN_CLASSES] = [16, 16, 16, 16, 16, 16, 16, 16, 32, 48, 64];

    /// Literal model of `+0x31E30`, `+0x1F4510`, `+0x55B0C00`, and `+0x55B0890` using plain `u64` `/` and `%`.
    /// Returns `None` where the title hits `int3` (overflow) or `#DE` (zero alignment).
    #[allow(clippy::too_many_arguments)]
    fn title_model(
        state: u64,
        heap_base: u64,
        bias: u32,
        buffer: u64,
        size: u64,
        reverse: bool,
        class: usize,
        caller_align: u64,
    ) -> Option<(u64, u64)> {
        let table_align = TITLE_ALIGN_TABLE[class];
        let (mut rax, mut rdx) = if table_align < caller_align { (caller_align, table_align) } else { (table_align, caller_align) };
        let gcd = if rdx == 0 {
            rax
        } else {
            loop {
                let r8 = rdx;
                let rem = rax % r8;
                rax = r8;
                rdx = rem;
                if rdx == 0 {
                    break r8;
                }
            }
        };
        if gcd == 0 {
            return None;
        }
        let align = table_align.wrapping_mul(caller_align) / gcd;
        if align == 0 {
            return None;
        }
        let delta = u64::from(bias).wrapping_add(heap_base).wrapping_sub(buffer);
        let r14 = state;
        if reverse {
            let ecx = ((r14 >> 32) as u32).wrapping_sub(size as u32) & 0xFFFF_FF80;
            let rcx = u64::from(ecx);
            let rem = delta.wrapping_add(rcx) % align;
            let r15 = rcx.wrapping_sub(rem);
            if (r14 as i32) > (r15 as i32) {
                return None;
            }
            let next = ((r14 as i32) as i64 as u64) | (r15 << 32);
            Some((u64::from(r15 as u32).wrapping_add(heap_base), next))
        } else {
            let rbp = (r14 >> 32) as u32;
            let rcx = u64::from(r14 as u32);
            let r9 = delta.wrapping_add(rcx);
            let r15 = if r9 % align == 0 {
                rcx
            } else {
                let num = align.wrapping_add(r9).wrapping_sub(1);
                align.wrapping_add(rcx).wrapping_sub(1).wrapping_sub(num % align)
            };
            let esi = (r15 as u32).wrapping_add(size as u32);
            if (esi as i32) > (rbp as i32) {
                return None;
            }
            let next = (r14 & 0xFFFF_FFFF_0000_0000) | ((esi as i32) as i64 as u64);
            Some((u64::from(r15 as u32).wrapping_add(heap_base), next))
        }
    }

    #[test]
    fn plain_matches_title_disassembly_over_100k_calls_and_all_table_alignments() {
        const CALLER_ALIGNS: [u64; 22] = [
            1, 2, 3, 4, 6, 8, 12, 16, 24, 32, 48, 64, 96, 128, 192, 256, 384, 512, 768, 1024, 4096, 65536,
        ];
        let mut rng = 0x5EED_CAFE_1234_5678u64;
        let mut next_u64 = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        let mut ok_fwd = 0u32;
        let mut ok_rev = 0u32;
        let mut ok_zero = 0u32;
        let mut overflows = 0u32;

        for i in 0..100_000u32 {
            let class = (i as usize) % ALIGN_CLASSES;
            let caller_align = CALLER_ALIGNS[(next_u64() as usize) % CALLER_ALIGNS.len()];
            let reverse = (next_u64() & 1) != 0;
            // Mix aligned, unaligned, and wrapping-delta heap layouts.
            let heap_base = 0x0000_0200_0000_0000u64.wrapping_add(next_u64() & 0x0FFF_FFFF);
            let bias = (next_u64() & 0xFFFF) as u32;
            let buffer = match i % 5 {
                0 => heap_base,
                1 => heap_base.wrapping_add(next_u64() & 0xFFFF_FFFF),
                2 => heap_base.wrapping_sub(next_u64() & 0xFFFF),
                3 => 0,
                _ => next_u64(),
            };
            let cap = 0x0001_0000u32 + ((next_u64() as u32) & 0x00FF_FFFF);
            let fwd = (next_u64() as u32) % (cap + 1);
            let rev = fwd + ((next_u64() as u32) % (cap - fwd + 1));
            let state = u64::from(fwd) | (u64::from(rev) << 32);
            let size = match i % 10 {
                0 => 0,
                1..=5 => (next_u64() as u32) & 0x3FF,
                6..=7 => (next_u64() as u32) & 0xFFFF,
                8 => rev - fwd,
                _ => (rev - fwd).saturating_add(1 + ((next_u64() as u32) & 0x3FF)),
            };

            let delta = u64::from(bias).wrapping_add(heap_base).wrapping_sub(buffer);
            let align_lcm = lcm(TITLE_ALIGN_TABLE[class], caller_align).unwrap();
            let ours = plan_step(state, size, reverse, delta, align_lcm);
            let title = title_model(state, heap_base, bias, buffer, u64::from(size), reverse, class, caller_align);

            match (ours, title) {
                (Some((off, next)), Some((t_ptr, t_next))) => {
                    let our_ptr = u64::from(off).wrapping_add(heap_base);
                    assert_eq!((our_ptr, next), (t_ptr, t_next), "i={i} class={class} align={caller_align} rev={reverse} size={size} state={state:#x} delta={delta:#x}");
                    assert!(nobody_came_between(state, next, heap_base, heap_base, our_ptr, size, reverse, align_lcm));
                    if size == 0 {
                        ok_zero += 1;
                    }
                    if reverse { ok_rev += 1 } else { ok_fwd += 1 };
                }
                (None, None) => overflows += 1,
                other => panic!("mismatch at i={i}: ours/title = {other:?} (class={class} align={caller_align} rev={reverse} size={size} state={state:#x} delta={delta:#x})"),
            }
        }
        assert!(ok_fwd > 25_000 && ok_rev > 25_000 && ok_zero > 5_000 && overflows > 5_000);
    }

    #[test]
    fn size_zero_and_reverse_mask_match_title_exactly() {
        let base = 0x1_0000_0000u64;
        // Forward size=0 on unaligned fwd advances fwd to aligned offset and returns base + aligned.
        let s_fwd = 0x18u64 | (0x1000u64 << 32);
        let ours = plan_step(s_fwd, 0, false, 0, 0x30).unwrap();
        let title = title_model(s_fwd, base, 0, base, 0, false, 9, 16).unwrap();
        assert_eq!((u64::from(ours.0) + base, ours.1), title);
        assert_eq!(ours, (0x30, 0x30u64 | (0x1000u64 << 32)));

        // Reverse size=0 still applies `& 0xFFFFFF80` before `align_down`, retreating rev.
        let s_rev = 0x80u64 | (0x140u64 << 32);
        let ours = plan_step(s_rev, 0, true, 0, 16).unwrap();
        let title = title_model(s_rev, base, 0, base, 0, true, 0, 16).unwrap();
        assert_eq!((u64::from(ours.0) + base, ours.1), title);
        assert_eq!(ours, (0x100, 0x80u64 | (0x100u64 << 32)));

        // Reverse size=0 where `(rev & 0xFFFFFF80) < fwd` overflows -> None (falls back to title's int3).
        let s_tight = 0x120u64 | (0x140u64 << 32);
        assert_eq!(plan_step(s_tight, 0, true, 0, 16), None);
        assert_eq!(title_model(s_tight, base, 0, base, 0, true, 0, 16), None);
    }

    #[test]
    fn check_filter_detects_races_and_catches_real_differences() {
        let base = 0x2000_0000u64;
        let state_before = 0x10u64 | (0x1000u64 << 32);
        let (off, state_after) = plan_step(state_before, 0x20, false, 0, 0x40).unwrap();
        let ptr = base + u64::from(off);
        assert!(nobody_came_between(state_before, state_after, base, base, ptr, 0x20, false, 0x40));
        // Concurrent forward allocation before ours shifts ptr by >= align -> filtered out.
        assert!(!nobody_came_between(state_before, (0x80 + 0x20) | (0x1000u64 << 32), base, base, base + 0x80, 0x20, false, 0x40));
        // Concurrent forward allocation after ours moves fwd past actual_off + size -> filtered out.
        assert!(!nobody_came_between(state_before, (u64::from(off) + 0x40) | (0x1000u64 << 32), base, base, ptr, 0x20, false, 0x40));
        // Concurrent reverse allocation changes rev -> filtered out.
        assert!(!nobody_came_between(state_before, (u64::from(off) + 0x20) | (0x0F00u64 << 32), base, base, ptr, 0x20, false, 0x40));
        // Heap turn changes base -> filtered out.
        assert!(!nobody_came_between(state_before, state_after, base, base + 0x1000, ptr, 0x20, false, 0x40));
        // A real alignment bug (actual_off inside [fwd0, fwd0 + align)) still passes the filter so the mismatch is reported.
        assert!(nobody_came_between(state_before, (0x20 + 0x20) | (0x1000u64 << 32), base, base, base + 0x20, 0x20, false, 0x40));
    }

    #[test]
    fn plain_switch_is_off_by_default_and_parses_modes() {
        assert_eq!(plain_mode(None), PlainMode::Off);
        assert_eq!(plain_mode(Some("0")), PlainMode::Off);
        assert_eq!(plain_mode(Some("1")), PlainMode::Plain);
        assert_eq!(plain_mode(Some("check")), PlainMode::Check);
        assert_eq!(plain_mode(Some(" CHECK ")), PlainMode::Check);
        assert_eq!(plain_mode(Some("bogus")), PlainMode::Off);
        if std::env::var_os(PLAIN_SWITCH).is_none() {
            assert_eq!(PLAIN_MODE.load(Ordering::Relaxed), 0);
        }
    }
}
