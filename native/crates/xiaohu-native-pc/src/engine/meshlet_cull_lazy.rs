//! Defer speculative double-slot meshlet culling (`XIAOHU_NATIVE_PC_MESHLET_CULL_LAZY=1`; off by itself until measured).
//!
//! Every render phase with meshlet draws enters `OpenSlots` (`title+0x10642a0`) on its first draw (`tls+0x8a1 & 0x10 != 0`).
//! Stock `OpenSlots` clears indirect-arg buffer `buf[0]` via `InitDirect` (`title+0x325c1b0`) and then immediately calls
//! `RecordCull` (`title+0x325c500`) **twice back-to-back** — once for real batch 0 (`slot[0]`, `buf[0]`, `out[0]`), and a second
//! time speculatively for batch 1 (`slot[1]`, `buf[1]`, `out[1]`) — and each `RecordCull` also speculatively dispatches an
//! indirect `CS_BatchCullInitArgs` (`16x1x1`) to clear `buf[(k + 1) % 3]`.
//!
//! Because >90% of render phases never overflow 1024 meshlet draws into `slot[1]`, both the speculative `InitArgs(buf[1])`
//! and the entire second `RecordCull` (`CS_BatchCull*Meshlets*`, `CS_BatchCull*PreSkinned*`, `CS_BatchCullInitArgs(buf[2])`
//! plus five resource barriers) execute on empty `[0, 0, 0]` indirect arguments and change zero pixels.
//!
//! **How.** Draws in `title+0x325b4f0` index `slot[(~k) & 1]`, `out[(~k) & 1]`, and `buf[(k + 2) % 3]` and require only the
//! first two barriers of `RecordCull(k)` (`out[(k ^ 1) & 1] -> 0x101` SRV, `buf[(k + 2) % 3] -> 0x106` indirect arg) to read
//! the previous batch's culled output.
//!
//! * On the first draw of a phase (`first && single == 0`), we keep `k` and `slot[0..2]` identical to stock: we clear
//!   `buf[k0 % 3]` directly, run `RecordCull(k0)` with its trailing speculative `CS_BatchCullInitArgs` skipped in
//!   [`crate::render::recorder::Recorder::dispatch`], advance `CloseSlot` + `AllocSlot(0)` to `k1 = k0 + 1`, emit only the
//!   two read barriers (`out[k0 & 1] -> 0x101`, `buf[k0 % 3] -> 0x106`), and record `Pending { mode, k: k1 }`.
//! * If the phase ends without overflowing (`EndPhase` `title+0x5233050`), `Pending` is discarded: the dead speculative cull
//!   and dead `InitArgs` dispatches are never recorded or executed.
//! * If a batch overflows (`!first && single == 0`), we materialize `Pending` first while `k == p.k`: clear `buf[p.k % 3]`
//!   directly via `InitDirect` (routing its UAV slot to `uav[p.k % 3]` in `Recorder::dispatch`), run `RecordCull(p.mode)`
//!   (still skipping speculative `InitArgs`), then advance `CloseSlot` + `AllocSlot(mask)` to `k2 = p.k + 1`, emit the two
//!   read barriers for batch `p.k`, and defer `k2`.
//! * Live toggle (`PC_PARTS`) and `Resume` (`single != 0`, `title+0x1064200`) drain any `Pending` slot back to stock with
//!   speculative `InitArgs` enabled and `dirty[0..3]` restored to `0x400`, so no buffer can ever be left uninitialized.
//!
//! **Zero pixel change.** Every batch that actually receives draws executes the exact same `CS_BatchCullInitArgs`,
//! `CS_BatchCull*Meshlets*`, `CS_BatchCull*PreSkinned*`, and resource transitions in the same order before its draws read
//! `out[]` and `buf[]`.
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::*};

use super::parts::MESHLET_CULL_LAZY;
use super::probe_rest::leads;
use super::thread_block;

/// Detoured functions in the title image (prologues contain no RIP-relative operands and no `gs:[0x58]` loads).
const OPEN_SLOTS: (usize, &[u8]) = (0x106_42A0, &[0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x28]);
const BEGIN_PHASE: (usize, &[u8]) = (0x325_D2A0, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30]);
const END_PHASE: (usize, &[u8]) = (0x523_3050, &[0x56, 0x53, 0x48, 0x83, 0xEC, 0x28]);

/// Helper functions of the title called directly from our hook.
const INIT_DIRECT: usize = 0x325_C1B0;
const RECORD_CULL: usize = 0x325_C500;
const CLOSE_SLOT: usize = 0x39_9BE0;
const ALLOC_SLOT: usize = 0x557_4D60;
const BARRIER: usize = 0x4DB_CE00;

/// Title globals used by the meshlet-culling ring (`out[2]`, `buf[3]`, `uav[3]`, UAV bind slot word, barrier resource cap).
const UAV_SLOT_WORD: usize = 0x840_62C0;
const OUT_BUFS: usize = 0x840_62D0;
const ARG_BUFS: usize = 0x840_62F0;
const ARG_UAVS: usize = 0x840_6310;
const RES_MAX: usize = 0xA94_3AB8;

/// Offsets inside the title's per-thread TLS block (`super::thread_block()`).
const TLS_INITED: usize = 0x08;
const TLS_FLAGS_0: usize = 0x8A0;
const TLS_FLAGS_1: usize = 0x8A1;
const TLS_RING_K: usize = 0x8A4;
const TLS_SLOTS: usize = 0x8B0;
const TLS_SLOT_STRIDE: usize = 0x20;
const TLS_DIRTY: usize = 0x920;
const TLS_CTX: usize = 0x12A8;

/// Context offset written before calling [`BARRIER`] (`at::WORKED`).
const CTX_WORKED: usize = 0x121A4;
/// Resource header offset checked against [`RES_MAX`] before calling [`BARRIER`].
const RES_ID_OFF: usize = 0x12;

/// Engine resource states passed to [`BARRIER`].
const STATE_SRV: u16 = 0x101;
const STATE_UAV: u16 = 0x105;
const STATE_INDIRECT: u16 = 0x106;

/// Full indirect-arg buffer clear count (`1024` entries = `16` thread groups of `64`).
const FULL_DIRTY: u32 = 0x400;
const FULL_INIT_GROUPS: [u32; 3] = [16, 1, 1];
/// Offset of `CS_BatchCullInitArgs` indirect dispatch args inside a `0x240`-byte slot block.
const SLOT_INIT_ARGS_OFF: usize = 0x40;

/// Compute shader hash for `CS_BatchCullInitArgs`.
pub(crate) const CS_BATCH_CULL_INIT_ARGS: u64 = 0x9146_291B_38EA_9CE1;

/// Code bytes checked before installing any detour (contains zero `gs:[0x58]` instructions, safe under DLL TLS redirection).
const CODE: [(usize, &[u8]); 14] = [
    OPEN_SLOTS,
    BEGIN_PHASE,
    END_PHASE,
    (INIT_DIRECT, &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x40]),
    (RECORD_CULL, &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xEC, 0x58]),
    (0x106_42ED, &[0xE8, 0xBE, 0x7E, 0x1F, 0x02]),
    (0x106_4319, &[0xE8, 0xC2, 0x58, 0x33, 0xFF]),
    (0x106_4320, &[0xE8, 0x3B, 0x0A, 0x51, 0x04]),
    (0x106_4327, &[0xE8, 0xD4, 0x81, 0x1F, 0x02]),
    (0x106_4335, &[0xE8, 0xA6, 0x58, 0x33, 0xFF]),
    (0x106_433C, &[0xE8, 0x1F, 0x0A, 0x51, 0x04]),
    (0x106_4343, &[0xE8, 0xB8, 0x81, 0x1F, 0x02]),
    (0x325_C601, &[0xE8, 0xFA, 0x07, 0xB6, 0x01]),
    (0x325_C69B, &[0xE8, 0x60, 0x07, 0xB6, 0x01]),
];

/// RIP-relative targets verified against the title image: `(target, disp_at, trailing_bytes)`.
const NAMED_AT: [(usize, usize, usize); 13] = [
    (INIT_DIRECT, 0x106_42EE, 0),
    (CLOSE_SLOT, 0x106_431A, 0),
    (ALLOC_SLOT, 0x106_4321, 0),
    (RECORD_CULL, 0x106_4328, 0),
    (BARRIER, 0x325_C602, 0),
    (BARRIER, 0x325_C69C, 0),
    (ARG_BUFS, 0x325_C1E4, 0),
    (RES_MAX, 0x325_C1FA, 0),
    (UAV_SLOT_WORD, 0x325_C253, 0),
    (ARG_UAVS, 0x325_C269, 0),
    (OUT_BUFS, 0x325_C5B7, 0),
    (ARG_BUFS, 0x325_C63F, 0),
    (ARG_UAVS, 0x325_C862, 0),
];

type OpenSlotsFn = unsafe extern "system" fn(u32, u32, u32);
type BeginPhaseFn = unsafe extern "system" fn(u32);
type EndPhaseFn = unsafe extern "system" fn(u32);
type InitDirectFn = unsafe extern "system" fn();
type RecordCullFn = unsafe extern "system" fn(u32);
type CloseSlotFn = unsafe extern "system" fn(u8, u8);
type AllocSlotFn = unsafe extern "system" fn(u32);
type BarrierFn = unsafe extern "system" fn(*mut u8, u8, *const u8, *const [u16; 3], u16);

static BASE: AtomicUsize = AtomicUsize::new(0);
static O_OPEN_SLOTS: AtomicUsize = AtomicUsize::new(0);
static O_BEGIN_PHASE: AtomicUsize = AtomicUsize::new(0);
static O_END_PHASE: AtomicUsize = AtomicUsize::new(0);

/// Counters since the last log line: `[deferred, saved_on_end, materialized, skipped_init, drained]`.
static COUNTS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
const C_DEFERRED: usize = 0;
const C_SAVED_END: usize = 1;
const C_MATERIALIZED: usize = 2;
const C_SKIPPED_INIT: usize = 3;
const C_DRAINED: usize = 4;

/// A speculative `RecordCull(k)` deferred until draws actually overflow into slot `k`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pending {
    mode: u32,
    k: u32,
}

/// Per-thread state mirroring the title's per-thread meshlet ring (`tls + 0x8a0..0x930`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SlotState {
    pending: Option<Pending>,
    /// True once any speculative `CS_BatchCullInitArgs` was skipped in this phase, so the next batch
    /// must initialize its `buf[idx]` directly (including across `MidPhaseReset` `0x399a10` or a live OFF toggle).
    uninit_next: bool,
}

thread_local! {
    static STATE: Cell<SlotState> = const { Cell::new(SlotState { pending: None, uninit_next: false }) };
    static SKIP_SPECULATIVE_INIT: Cell<bool> = const { Cell::new(false) };
    static INIT_UAV_OVERRIDE: Cell<Option<(u16, u64)>> = const { Cell::new(None) };
}

struct SkipInitGuard(bool);
impl Drop for SkipInitGuard {
    fn drop(&mut self) {
        SKIP_SPECULATIVE_INIT.with(|c| c.set(self.0));
    }
}

struct ClearInitOverride;
impl Drop for ClearInitOverride {
    fn drop(&mut self) {
        INIT_UAV_OVERRIDE.with(|c| c.set(None));
    }
}

/// Computes the context UAV slot byte offset (`at::UNORDERED + (slot >> 2) * 8`) and dirty mask (`0x10 << (slot & 3)`),
/// matching `title+0x325c26d..0x325c292`.
#[inline]
pub(crate) const fn uav_slot_offset_and_bit(slot_word: u16) -> (usize, u64) {
    ((slot_word as usize >> 2) * 8, 0x10u64 << (slot_word & 3))
}

/// Whether `Recorder::dispatch` should skip the trailing speculative indirect `CS_BatchCullInitArgs` inside `RecordCull`.
#[inline]
pub(crate) fn skips_speculative_init(hash: Option<u64>, title: &str) -> bool {
    if !SKIP_SPECULATIVE_INIT.with(Cell::get) {
        return false;
    }
    let is_init = hash == Some(CS_BATCH_CULL_INIT_ARGS) || title == "CS_BatchCullInitArgs";
    if is_init {
        COUNTS[C_SKIPPED_INIT].fetch_add(1, Relaxed);
    }
    is_init
}

/// Consumes a one-shot `(slot_word, uav_ptr)` override for a direct `CS_BatchCullInitArgs(16, 1, 1)` call on `buf[1]` or `buf[2]`.
#[inline]
pub(crate) fn take_init_uav_override(groups: [u32; 3]) -> Option<(u16, u64)> {
    if groups != FULL_INIT_GROUPS {
        return None;
    }
    INIT_UAV_OVERRIDE.with(|c| c.replace(None))
}

/// Ring buffer index (`0..3`) for step `k`.
#[inline]
const fn buf_idx(k: u32) -> usize {
    (k % 3) as usize
}

/// Output buffer index (`0..2`) for step `k`.
#[inline]
const fn out_idx(k: u32) -> usize {
    (k & 1) as usize
}

/// Barrier targets emitted by `RecordCull(k)` before draws of batch `k - 1` read them:
/// `(out[(k ^ 1) & 1] -> SRV, buf[(k + 2) % 3] -> INDIRECT_ARG)`.
#[inline]
const fn read_barrier_indices(k: u32) -> (usize, usize) {
    (((k & 1) ^ 1) as usize, (k.wrapping_add(2) % 3) as usize)
}

/// Low-level ring operations abstracted so the exact state machine runs in no-game unit tests as well as live hooks.
trait RingOps {
    fn ring_k(&self) -> u32;
    fn flags_1(&self) -> u8;
    fn clear_flag_0_bit20(&mut self);
    fn set_flag_1_inited(&mut self);
    fn clear_flag_1_first(&mut self);
    fn init_args(&mut self, buf: usize);
    fn close_slot(&mut self);
    fn alloc_slot(&mut self, mask: u32);
    fn record_cull(&mut self, mode: u32, skip_speculative_init: bool);
    fn emit_read_barriers(&mut self, k: u32);
    fn force_full_init_slot(&mut self, slot: usize);
    fn restore_dirty_all(&mut self);
    fn call_orig_open_slots(&mut self, mask: u32, single: u32, mode: u32);
}

/// Pure state-machine transition for `BeginPhase` (`title+0x325d2a0`).
fn on_begin_phase(state: &mut SlotState) {
    *state = SlotState::default();
}

/// Pure state-machine transition for `EndPhase` (`title+0x5233050`, also called by `MidPhaseReset` `title+0x399a10`).
/// Returns `true` when a deferred speculative slot was discarded without ever running.
fn on_end_phase(state: &mut SlotState) -> bool {
    state.pending.take().is_some()
}

/// Drains any deferred state back to the stock ring invariant before calling `orig_open_slots`.
fn drain_to_stock<O: RingOps>(state: &mut SlotState, ops: &mut O) -> bool {
    let mut did_work = false;
    let k = ops.ring_k();
    if let Some(p) = state.pending.take()
        && p.k == k
    {
        ops.init_args(buf_idx(p.k));
        ops.force_full_init_slot(out_idx(p.k));
        ops.restore_dirty_all();
        ops.record_cull(p.mode, false);
        state.uninit_next = false;
        return true;
    }
    if state.uninit_next {
        ops.restore_dirty_all();
        if (ops.flags_1() & 0x08) != 0 {
            ops.init_args(buf_idx(k.wrapping_add(1)));
            did_work = true;
        }
        state.uninit_next = false;
    }
    did_work
}

/// Outcome metrics returned by [`on_open_slots`] for counters and tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct StepCounts {
    deferred: u64,
    materialized: u64,
    drained: u64,
}

/// Pure state-machine transition for `OpenSlots(mask, single, mode)` (`title+0x10642a0`).
fn on_open_slots<O: RingOps>(state: &mut SlotState, ops: &mut O, active: bool, mask: u32, single: u32, mode: u32) -> StepCounts {
    let mut counts = StepCounts::default();
    let is_single = (single & 0xFF) != 0;
    if !active || is_single {
        if state.pending.is_some() || state.uninit_next {
            if drain_to_stock(state, ops) {
                counts.drained += 1;
            }
        }
        ops.call_orig_open_slots(mask, single, mode);
        return counts;
    }

    ops.clear_flag_0_bit20();
    let flags = ops.flags_1();
    let first = (flags & 0x10) != 0;
    let inited = (flags & 0x08) != 0;

    if first {
        state.pending = None;
        let k0 = ops.ring_k().wrapping_add(1);
        if !inited || state.uninit_next {
            ops.init_args(buf_idx(k0));
            ops.set_flag_1_inited();
        }
        // Slot A (real batch): close previous, allocate `slot[k0 & 1]`, record cull without speculative InitArgs.
        ops.close_slot();
        ops.alloc_slot(mask);
        ops.record_cull(mode, true);
        // Slot B (speculative batch): allocate `slot[k1 & 1]`, emit only the two read barriers for Slot A, and defer cull.
        ops.close_slot();
        ops.alloc_slot(0);
        let k1 = ops.ring_k();
        ops.emit_read_barriers(k1);
        ops.clear_flag_1_first();
        state.pending = Some(Pending { mode, k: k1 });
        state.uninit_next = true;
        counts.deferred += 1;
    } else {
        let k = ops.ring_k();
        if let Some(p) = state.pending.take() {
            if p.k == k {
                ops.init_args(buf_idx(p.k));
                ops.record_cull(p.mode, true);
                counts.materialized += 1;
            } else {
                // External `k` advance (e.g. Pause/CloseSlot without EndPhase): never hand an unculled/uninitialized
                // slot to draws : restore stock dirty counts, clear the next arg buffer, and fall back to stock.
                ops.restore_dirty_all();
                if state.uninit_next && (ops.flags_1() & 0x08) != 0 {
                    ops.init_args(buf_idx(k.wrapping_add(1)));
                }
                state.uninit_next = false;
                counts.drained += 1;
                ops.call_orig_open_slots(mask, single, mode);
                return counts;
            }
        }
        // Advance to next speculative slot `k_next` and defer it too; emit read barriers for the just-materialized batch.
        ops.close_slot();
        ops.alloc_slot(mask);
        let k_next = ops.ring_k();
        ops.emit_read_barriers(k_next);
        ops.clear_flag_1_first();
        state.pending = Some(Pending { mode, k: k_next });
        state.uninit_next = true;
        counts.deferred += 1;
    }
    counts
}

struct LiveOps {
    base: usize,
    tls: usize,
    ctx: *mut u8,
    slot_word: u16,
    out_bufs: [*const u8; 2],
    arg_bufs: [*const u8; 3],
    arg_uavs: [u64; 3],
}

impl LiveOps {
    /// Reads and validates the title's per-thread context and ring globals; returns `None` if TLS or globals are not ready.
    ///
    /// # Safety
    /// `base` is the mapped title image; called on a title rendering thread.
    unsafe fn acquire(base: usize) -> Option<Self> {
        let tls = thread_block();
        if tls == 0 {
            return None;
        }
        // SAFETY: `tls` is the thread's title static-TLS block (redirected if mapped as DLL).
        let inited = unsafe { ((tls + TLS_INITED) as *const u8).read_volatile() };
        if inited == 0 {
            return None;
        }
        // SAFETY: `tls + TLS_CTX` holds the thread's active graphics context pointer.
        let ctx = unsafe { ((tls + TLS_CTX) as *const *mut u8).read_volatile() };
        if ctx.is_null() {
            return None;
        }
        // SAFETY: verified globals in the mapped title image.
        let (slot_word, out_bufs, arg_bufs, arg_uavs) = unsafe {
            let slot_word = ((base + UAV_SLOT_WORD) as *const u16).read_volatile();
            let out_bufs = [
                ((base + OUT_BUFS) as *const *const u8).read_volatile(),
                ((base + OUT_BUFS + 8) as *const *const u8).read_volatile(),
            ];
            let arg_bufs = [
                ((base + ARG_BUFS) as *const *const u8).read_volatile(),
                ((base + ARG_BUFS + 8) as *const *const u8).read_volatile(),
                ((base + ARG_BUFS + 16) as *const *const u8).read_volatile(),
            ];
            let arg_uavs = [
                ((base + ARG_UAVS) as *const u64).read_volatile(),
                ((base + ARG_UAVS + 8) as *const u64).read_volatile(),
                ((base + ARG_UAVS + 16) as *const u64).read_volatile(),
            ];
            (slot_word, out_bufs, arg_bufs, arg_uavs)
        };
        if slot_word == 0 || out_bufs.iter().any(|p| p.is_null()) || arg_bufs.iter().any(|p| p.is_null()) || arg_uavs.iter().any(|&u| u == 0) {
            return None;
        }
        Some(LiveOps { base, tls, ctx, slot_word, out_bufs, arg_bufs, arg_uavs })
    }

    /// Emits one engine resource transition via `title+0x4dbce00`, matching `0x325c1eb..0x325c22a` and `0x325c5c2..0x325c69b`.
    unsafe fn emit_barrier(&self, res: *const u8, write_like: u8, state: u16) {
        if res.is_null() {
            return;
        }
        // SAFETY: resource header `+0x12` and global cap `RES_MAX` verified in `CODE`/`NAMED_AT`.
        let (id, max_res) = unsafe {
            let id = (res.add(RES_ID_OFF) as *const u16).read_volatile().wrapping_sub(1);
            let max_res = ((self.base + RES_MAX) as *const u16).read_volatile();
            (id, max_res)
        };
        if id >= max_res {
            return;
        }
        let subres = [0xFFFFu16; 3];
        // SAFETY: matches `0x325c5e5..0x325c601` (`ctx->worked = 1`, Win64 5-arg call to `0x4dbce00`).
        unsafe {
            self.ctx.add(CTX_WORKED).write(1u8);
            std::mem::transmute::<usize, BarrierFn>(self.base + BARRIER)(self.ctx, write_like, res, &subres, state);
        }
    }
}

impl RingOps for LiveOps {
    fn ring_k(&self) -> u32 {
        // SAFETY: thread-owned TLS field `tls + 0x8a4`.
        unsafe { ((self.tls + TLS_RING_K) as *const u32).read_volatile() }
    }

    fn flags_1(&self) -> u8 {
        // SAFETY: thread-owned TLS field `tls + 0x8a1`.
        unsafe { ((self.tls + TLS_FLAGS_1) as *const u8).read_volatile() }
    }

    fn clear_flag_0_bit20(&mut self) {
        // SAFETY: matches `0x10642dc: and byte ptr [rax + 0x8a0], 0xdf`.
        unsafe {
            let p = (self.tls + TLS_FLAGS_0) as *mut u8;
            p.write(p.read() & !0x20);
        }
    }

    fn set_flag_1_inited(&mut self) {
        // SAFETY: matches `0x1064304: or al, 8`.
        unsafe {
            let p = (self.tls + TLS_FLAGS_1) as *mut u8;
            p.write(p.read() | 0x08);
        }
    }

    fn clear_flag_1_first(&mut self) {
        // SAFETY: matches `0x1064354: and byte ptr [rax + 0x8a1], 0xef`.
        unsafe {
            let p = (self.tls + TLS_FLAGS_1) as *mut u8;
            p.write(p.read() & !0x10);
        }
    }

    fn init_args(&mut self, buf: usize) {
        debug_assert!(buf < 3);
        if buf != 0 {
            // SAFETY: transitions `buf[buf]` to UAV before `InitDirect` dispatches `CS_BatchCullInitArgs` on `uav[buf]`.
            unsafe { self.emit_barrier(self.arg_bufs[buf], 1, STATE_UAV) };
            INIT_UAV_OVERRIDE.with(|c| c.set(Some((self.slot_word, self.arg_uavs[buf]))));
        }
        let _clear = ClearInitOverride;
        // SAFETY: calls `title+0x325c1b0` (`InitDirect`) with its exact signature.
        unsafe { std::mem::transmute::<usize, InitDirectFn>(self.base + INIT_DIRECT)() };
    }

    fn close_slot(&mut self) {
        // SAFETY: matches `0x1064319` / `0x1064335` (`CloseSlot(0, 0)`).
        unsafe { std::mem::transmute::<usize, CloseSlotFn>(self.base + CLOSE_SLOT)(0, 0) };
    }

    fn alloc_slot(&mut self, mask: u32) {
        // SAFETY: matches `0x1064320` / `0x106433c` (`AllocSlot(mask)`).
        unsafe { std::mem::transmute::<usize, AllocSlotFn>(self.base + ALLOC_SLOT)(mask) };
    }

    fn record_cull(&mut self, mode: u32, skip_speculative_init: bool) {
        let prev = SKIP_SPECULATIVE_INIT.with(|c| c.replace(skip_speculative_init));
        let _guard = SkipInitGuard(prev);
        // SAFETY: matches `0x1064327` / `0x1064343` (`RecordCull(mode)`).
        unsafe { std::mem::transmute::<usize, RecordCullFn>(self.base + RECORD_CULL)(mode) };
    }

    fn emit_read_barriers(&mut self, k: u32) {
        let (out_i, buf_i) = read_barrier_indices(k);
        // SAFETY: exact Barrier #1 (`out[(k^1)&1] -> 0x101`) and Barrier #2 (`buf[(k+2)%3] -> 0x106`) of `0x325c500`.
        unsafe {
            self.emit_barrier(self.out_bufs[out_i], 0, STATE_SRV);
            self.emit_barrier(self.arg_bufs[buf_i], 0, STATE_INDIRECT);
        }
    }

    fn force_full_init_slot(&mut self, slot: usize) {
        debug_assert!(slot < 2);
        // SAFETY: `slot[slot].ptr` is a `0x240`-byte GPU-visible args block; `+0x40` holds `[groups_x, 1, 1]` for `InitArgs`.
        unsafe {
            let ptr = ((self.tls + TLS_SLOTS + slot * TLS_SLOT_STRIDE) as *const *mut u32).read_volatile();
            if !ptr.is_null() {
                let args = ptr.byte_add(SLOT_INIT_ARGS_OFF);
                args.write(FULL_INIT_GROUPS[0]);
                args.add(1).write(FULL_INIT_GROUPS[1]);
                args.add(2).write(FULL_INIT_GROUPS[2]);
            }
        }
    }

    fn restore_dirty_all(&mut self) {
        // SAFETY: matches `BeginPhase` (`0x325d3bf..0x325d3cf`), setting `dirty[0..3] = 0x400`.
        unsafe {
            let p = (self.tls + TLS_DIRTY) as *mut u32;
            p.write(FULL_DIRTY);
            p.add(1).write(FULL_DIRTY);
            p.add(2).write(FULL_DIRTY);
        }
    }

    fn call_orig_open_slots(&mut self, mask: u32, single: u32, mode: u32) {
        let orig = O_OPEN_SLOTS.load(Acquire);
        // SAFETY: original `0x10642a0` trampoline written by `detour`.
        unsafe { std::mem::transmute::<usize, OpenSlotsFn>(orig)(mask, single, mode) };
    }
}

/// Detour for `OpenSlots` (`title+0x10642a0`).
unsafe extern "system" fn open_slots(mask: u32, single: u32, mode: u32) {
    let orig = O_OPEN_SLOTS.load(Acquire);
    let base = BASE.load(Acquire);
    let active = base != 0 && MESHLET_CULL_LAZY.works();
    let mut state = STATE.with(Cell::get);
    if !active && state.pending.is_none() && !state.uninit_next {
        // SAFETY: fast path when held off and clean; 100% identical to stock.
        unsafe { std::mem::transmute::<usize, OpenSlotsFn>(orig)(mask, single, mode) };
        return;
    }
    // SAFETY: `base` is the mapped title image; called on a rendering thread.
    let Some(mut ops) = (unsafe { LiveOps::acquire(base) }) else {
        STATE.with(|c| c.set(SlotState::default()));
        // SAFETY: fallback to stock `OpenSlots`.
        unsafe { std::mem::transmute::<usize, OpenSlotsFn>(orig)(mask, single, mode) };
        return;
    };
    let c = on_open_slots(&mut state, &mut ops, active, mask, single, mode);
    STATE.with(|cell| cell.set(state));
    if c.deferred != 0 {
        COUNTS[C_DEFERRED].fetch_add(c.deferred, Relaxed);
    }
    if c.materialized != 0 {
        COUNTS[C_MATERIALIZED].fetch_add(c.materialized, Relaxed);
    }
    if c.drained != 0 {
        COUNTS[C_DRAINED].fetch_add(c.drained, Relaxed);
    }
}

/// Detour for `BeginPhase` (`title+0x325d2a0`).
unsafe extern "system" fn begin_phase(phase: u32) {
    STATE.with(|cell| {
        let mut s = cell.get();
        on_begin_phase(&mut s);
        cell.set(s);
    });
    let orig = O_BEGIN_PHASE.load(Acquire);
    // SAFETY: original `0x325d2a0` trampoline written by `detour`.
    unsafe { std::mem::transmute::<usize, BeginPhaseFn>(orig)(phase) };
}

/// Detour for `EndPhase` (`title+0x5233050`).
unsafe extern "system" fn end_phase(free_all: u32) {
    let saved = STATE.with(|cell| {
        let mut s = cell.get();
        let saved = on_end_phase(&mut s);
        cell.set(s);
        saved
    });
    if saved {
        COUNTS[C_SAVED_END].fetch_add(1, Relaxed);
    }
    let orig = O_END_PHASE.load(Acquire);
    // SAFETY: original `0x5233050` trampoline written by `detour`.
    unsafe { std::mem::transmute::<usize, EndPhaseFn>(orig)(free_all) };
}

/// For the periodic log: counts how many speculative meshlet-cull slots were deferred, avoided, materialized, or drained.
pub(crate) fn line() -> Option<String> {
    let counts = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    told(&counts)
}

fn told(c: &[u64; 5]) -> Option<String> {
    (c[C_DEFERRED] > 0 || c[C_SKIPPED_INIT] > 0 || c[C_DRAINED] > 0).then(|| {
        format!(
            "lazy meshlet culling: {} speculative slots deferred ({} skipped at phase end, {} materialized on overflow), {} speculative init dispatches skipped ({} drained)",
            c[C_DEFERRED], c[C_SAVED_END], c[C_MATERIALIZED], c[C_SKIPPED_INIT], c[C_DRAINED]
        )
    })
}

/// # Safety
/// See [`super::install`].
unsafe fn place(base: usize) -> Result<(), String> {
    // SAFETY: code of the program mapped at `base`, by contract.
    let code = |rva: usize, len: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) };
    if let Some((rva, _)) = CODE.iter().find(|(rva, bytes)| code(*rva, bytes.len()) != *bytes) {
        return Err(format!("+{rva:#x} is not the code expected"));
    }
    if let Some((place, at, after)) = NAMED_AT.iter().find(|&&(place, at, after)| leads(at, code(at, 4).try_into().unwrap_or_default(), after) != place) {
        return Err(format!("the code at +{at:#x} does not name +{place:#x}"));
    }
    BASE.store(base, Release);
    // SAFETY: prologues are verified above and hold no relative branches or RIP-relative operands.
    unsafe {
        xiaohu_native_loader::detour(base + BEGIN_PHASE.0, BEGIN_PHASE.1, &[], begin_phase as *const () as usize, &O_BEGIN_PHASE)
            .map_err(|e| format!("+{:#x}: {e}", BEGIN_PHASE.0))?;
        xiaohu_native_loader::detour(base + END_PHASE.0, END_PHASE.1, &[], end_phase as *const () as usize, &O_END_PHASE)
            .map_err(|e| format!("+{:#x}: {e}", END_PHASE.0))?;
        xiaohu_native_loader::detour(base + OPEN_SLOTS.0, OPEN_SLOTS.1, &[], open_slots as *const () as usize, &O_OPEN_SLOTS)
            .map_err(|e| format!("+{:#x}: {e}", OPEN_SLOTS.0))?;
    }
    Ok(())
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    if !MESHLET_CULL_LAZY.wanted() {
        return;
    }
    // SAFETY: by contract.
    match unsafe { place(base) } {
        Ok(()) => MESHLET_CULL_LAZY.is_there("speculative second-slot meshlet culling and init dispatches are deferred until a phase overflows; the log's line \"lazy meshlet culling:\" counts them"),
        Err(e) => MESHLET_CULL_LAZY.is_not(&e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum BufState {
        Uninit,
        CleanUav,
        CulledUav,
        IndirectRead,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum OutState {
        Uav,
        Srv,
    }

    /// Hardware-accurate simulator of the title's 3-buffer `buf[0..3]` / 2-buffer `out[0..2]` / 2-slot ring.
    struct Sim {
        k: u32,
        flags_0: u8,
        flags_1: u8,
        buf: [BufState; 3],
        out: [OutState; 2],
        slot_open: [bool; 2],
        slot_init_groups: [u32; 2],
        dirty: [u32; 3],
        inits_run: usize,
        culls_run: usize,
        spec_inits_run: usize,
    }

    impl Sim {
        fn new() -> Self {
            Sim {
                k: u32::MAX,
                flags_0: 0,
                flags_1: 0,
                buf: [BufState::Uninit; 3],
                out: [OutState::Uav; 2],
                slot_open: [false; 2],
                slot_init_groups: [0; 2],
                dirty: [0; 3],
                inits_run: 0,
                culls_run: 0,
                spec_inits_run: 0,
            }
        }

        fn begin_phase(&mut self, state: &mut SlotState) {
            on_begin_phase(state);
            self.k = u32::MAX;
            self.flags_1 = (self.flags_1 & 0xC7 & 0xF8) | 0x10;
            self.dirty = [FULL_DIRTY; 3];
            self.slot_open = [false; 2];
        }

        fn end_phase(&mut self, state: &mut SlotState, mid_phase_reset: bool) -> bool {
            let saved = on_end_phase(state);
            self.close_slot();
            self.close_slot();
            if mid_phase_reset {
                // `MidPhaseReset` (`0x399a10`) sets `first` (`0x10`) while preserving `inited` (`0x08`).
                self.flags_1 = (self.flags_1 & 0xCF) | 0x10;
            }
            saved
        }

        /// Verifies the invariants `0x325b4f0` requires for every draw in the current active batch.
        fn assert_ready_for_draws(&self) {
            let active_slot = ((!self.k) & 1) as usize;
            let active_out = active_slot;
            let active_buf = (self.k.wrapping_add(2) % 3) as usize;
            assert!(self.slot_open[active_slot], "active slot {active_slot} must be open");
            assert_eq!(self.out[active_out], OutState::Srv, "out[{active_out}] must be SRV before draws");
            assert_eq!(self.buf[active_buf], BufState::IndirectRead, "buf[{active_buf}] must be IndirectArg before draws");
        }
    }

    impl RingOps for Sim {
        fn ring_k(&self) -> u32 {
            self.k
        }

        fn flags_1(&self) -> u8 {
            self.flags_1
        }

        fn clear_flag_0_bit20(&mut self) {
            self.flags_0 &= !0x20;
        }

        fn set_flag_1_inited(&mut self) {
            self.flags_1 |= 0x08;
        }

        fn clear_flag_1_first(&mut self) {
            self.flags_1 &= !0x10;
        }

        fn init_args(&mut self, b: usize) {
            self.buf[b] = BufState::CleanUav;
            self.inits_run += 1;
        }

        fn close_slot(&mut self) {
            let prev = self.k;
            self.k = self.k.wrapping_add(1);
            let s = out_idx(self.k);
            if self.slot_open[s] {
                self.slot_open[s] = false;
                self.dirty[(prev.wrapping_add(2) % 3) as usize] = 64;
            }
        }

        fn alloc_slot(&mut self, _mask: u32) {
            let s = out_idx(self.k);
            assert!(!self.slot_open[s], "slot {s} leaked");
            self.slot_open[s] = true;
            let next_b = buf_idx(self.k.wrapping_add(1));
            let d = self.dirty[next_b];
            self.dirty[next_b] = 0;
            self.slot_init_groups[s] = d.div_ceil(64);
        }

        fn record_cull(&mut self, _mode: u32, skip_speculative_init: bool) {
            let (o_prev, b_prev) = read_barrier_indices(self.k);
            self.out[o_prev] = OutState::Srv;
            if self.buf[b_prev] == BufState::CulledUav {
                self.buf[b_prev] = BufState::IndirectRead;
            }
            let b_cur = buf_idx(self.k);
            assert_eq!(self.buf[b_cur], BufState::CleanUav, "buf[{b_cur}] was NOT cleared before RecordCull(k={})", self.k);
            self.out[out_idx(self.k)] = OutState::Uav;
            self.buf[b_cur] = BufState::CulledUav;
            self.culls_run += 1;
            if !skip_speculative_init {
                let b_next = buf_idx(self.k.wrapping_add(1));
                let groups = self.slot_init_groups[out_idx(self.k)];
                assert!(groups > 0, "stock speculative InitArgs(buf[{b_next}]) had 0 groups");
                self.buf[b_next] = BufState::CleanUav;
                self.spec_inits_run += 1;
            }
        }

        fn emit_read_barriers(&mut self, k: u32) {
            let (o_prev, b_prev) = read_barrier_indices(k);
            self.out[o_prev] = OutState::Srv;
            assert_eq!(self.buf[b_prev], BufState::CulledUav, "buf[{b_prev}] must have been culled before read barrier");
            self.buf[b_prev] = BufState::IndirectRead;
        }

        fn force_full_init_slot(&mut self, slot: usize) {
            self.slot_init_groups[slot] = FULL_INIT_GROUPS[0];
        }

        fn restore_dirty_all(&mut self) {
            self.dirty = [FULL_DIRTY; 3];
        }

        fn call_orig_open_slots(&mut self, mask: u32, single: u32, mode: u32) {
            self.clear_flag_0_bit20();
            if (self.flags_1 & 0x08) == 0 {
                self.init_args(0);
                self.set_flag_1_inited();
            }
            let two = (self.flags_1 & 0x10) != 0 && (single & 0xFF) == 0;
            self.close_slot();
            self.alloc_slot(mask);
            self.record_cull(mode, false);
            if two {
                self.close_slot();
                self.alloc_slot(0);
                self.record_cull(mode, false);
            }
            self.clear_flag_1_first();
        }
    }

    #[test]
    fn single_batch_phase_skips_speculative_slot_and_init() {
        let mut sim = Sim::new();
        let mut state = SlotState::default();
        sim.begin_phase(&mut state);

        let c = on_open_slots(&mut state, &mut sim, true, 0, 0, 1);
        assert_eq!(c, StepCounts { deferred: 1, materialized: 0, drained: 0 });
        sim.assert_ready_for_draws();
        assert_eq!(sim.culls_run, 1, "only real batch 0 culled (stock does 2)");
        assert_eq!(sim.inits_run, 1, "only buf[0] initialized");
        assert_eq!(sim.spec_inits_run, 0, "no speculative InitArgs");
        assert_eq!(sim.buf[1], BufState::Uninit);
        assert_eq!(sim.buf[2], BufState::Uninit);

        assert!(sim.end_phase(&mut state, false));
        assert!(state.pending.is_none());
    }

    #[test]
    fn multi_batch_overflow_wraps_ring_cleanly_and_defers_tail() {
        let mut sim = Sim::new();
        let mut state = SlotState::default();
        sim.begin_phase(&mut state);

        // Batch 0 opens, batch 1 deferred.
        on_open_slots(&mut state, &mut sim, true, 0, 0, 1);
        sim.assert_ready_for_draws();

        // 4 consecutive overflows (batches 1, 2, 3, 4 -> wraps both mod-2 out[] and mod-3 buf[]).
        for batch in 1..=4 {
            let c = on_open_slots(&mut state, &mut sim, true, 1, 0, 1);
            assert_eq!(c, StepCounts { deferred: 1, materialized: 1, drained: 0 }, "batch {batch}");
            sim.assert_ready_for_draws();
        }
        assert_eq!(sim.culls_run, 5, "exact 5 culls for 5 real batches (stock does 6)");
        assert_eq!(sim.inits_run, 5, "exact 5 direct inits for 5 real batches");
        assert_eq!(sim.spec_inits_run, 0);
        assert!(sim.end_phase(&mut state, false));
    }

    #[test]
    fn mid_phase_reset_and_live_toggle_off_never_leave_uninitialized_buffer() {
        // Case 1: MidPhaseReset while active -> next first draw initializes `buf[(k+1)%3]` despite `inited == true`.
        let mut sim = Sim::new();
        let mut state = SlotState::default();
        sim.begin_phase(&mut state);
        on_open_slots(&mut state, &mut sim, true, 0, 0, 1);
        sim.assert_ready_for_draws();
        assert!(sim.end_phase(&mut state, true));
        assert_eq!(sim.flags_1 & 0x18, 0x18, "MidPhaseReset keeps inited=1 and sets first=1");
        on_open_slots(&mut state, &mut sim, true, 0, 0, 1);
        sim.assert_ready_for_draws();
        assert!(sim.end_phase(&mut state, false));

        // Case 2: Toggle OFF right after MidPhaseReset -> drain initializes next buf and restores `dirty=[0x400; 3]`.
        sim.begin_phase(&mut state);
        on_open_slots(&mut state, &mut sim, true, 0, 0, 1);
        assert!(sim.end_phase(&mut state, true));
        let c = on_open_slots(&mut state, &mut sim, false, 0, 0, 1);
        assert_eq!(c.drained, 1);
        assert!(state.pending.is_none() && !state.uninit_next);
        sim.assert_ready_for_draws();
        // Subsequent stock overflow works cleanly without our hook touching anything.
        on_open_slots(&mut state, &mut sim, false, 1, 0, 1);
        sim.assert_ready_for_draws();
        assert!(!sim.end_phase(&mut state, false));

        // Case 3: Toggle OFF mid-batch before overflow (and `single == 1` Resume path).
        for single in [0u32, 1u32] {
            sim.begin_phase(&mut state);
            on_open_slots(&mut state, &mut sim, true, 0, 0, 1);
            sim.assert_ready_for_draws();
            let c = on_open_slots(&mut state, &mut sim, single != 0, 1, single, 1);
            assert_eq!(c.drained, 1);
            assert!(state.pending.is_none() && !state.uninit_next);
            if single == 0 {
                sim.assert_ready_for_draws();
            }
            assert!(!sim.end_phase(&mut state, false));
        }

        // Case 4: Toggle ON mid-phase after stock opened batch 0.
        sim.begin_phase(&mut state);
        on_open_slots(&mut state, &mut sim, false, 0, 0, 1);
        sim.assert_ready_for_draws();
        let c = on_open_slots(&mut state, &mut sim, true, 1, 0, 1);
        assert_eq!(c, StepCounts { deferred: 1, materialized: 0, drained: 0 });
        sim.assert_ready_for_draws();
        assert!(sim.end_phase(&mut state, false));
    }

    #[test]
    fn helpers_displacements_and_log_line_match() {
        assert_eq!(uav_slot_offset_and_bit(0x14), (0x28, 0x10));
        assert_eq!(uav_slot_offset_and_bit(0x17), (0x28, 0x80));
        assert_eq!(read_barrier_indices(1), (0, 0));
        assert_eq!(read_barrier_indices(2), (1, 1));
        assert_eq!(read_barrier_indices(3), (0, 2));
        assert_eq!(read_barrier_indices(4), (1, 0));

        // Verify direct call displacements in `CODE` against their targets in `NAMED_AT`.
        let code_at = |rva: usize| CODE.iter().find(|(a, _)| *a == rva).unwrap().1;
        assert_eq!(leads(0x106_42EE, code_at(0x106_42ED)[1..].try_into().unwrap(), 0), INIT_DIRECT);
        assert_eq!(leads(0x106_431A, code_at(0x106_4319)[1..].try_into().unwrap(), 0), CLOSE_SLOT);
        assert_eq!(leads(0x106_4321, code_at(0x106_4320)[1..].try_into().unwrap(), 0), ALLOC_SLOT);
        assert_eq!(leads(0x106_4328, code_at(0x106_4327)[1..].try_into().unwrap(), 0), RECORD_CULL);
        assert_eq!(leads(0x106_4336, code_at(0x106_4335)[1..].try_into().unwrap(), 0), CLOSE_SLOT);
        assert_eq!(leads(0x106_433D, code_at(0x106_433C)[1..].try_into().unwrap(), 0), ALLOC_SLOT);
        assert_eq!(leads(0x106_4344, code_at(0x106_4343)[1..].try_into().unwrap(), 0), RECORD_CULL);
        assert_eq!(leads(0x325_C602, code_at(0x325_C601)[1..].try_into().unwrap(), 0), BARRIER);
        assert_eq!(leads(0x325_C69C, code_at(0x325_C69B)[1..].try_into().unwrap(), 0), BARRIER);

        // Verify dispatch-hook thread-local helpers.
        assert!(!skips_speculative_init(Some(CS_BATCH_CULL_INIT_ARGS), "CS_BatchCullInitArgs"));
        {
            let _g = SkipInitGuard(SKIP_SPECULATIVE_INIT.with(|c| c.replace(true)));
            assert!(skips_speculative_init(Some(CS_BATCH_CULL_INIT_ARGS), ""));
            assert!(skips_speculative_init(None, "CS_BatchCullInitArgs"));
            assert!(!skips_speculative_init(Some(0x1234), "CS_BatchCullOpaqueMeshlets"));
        }
        assert!(!skips_speculative_init(Some(CS_BATCH_CULL_INIT_ARGS), "CS_BatchCullInitArgs"));

        INIT_UAV_OVERRIDE.with(|c| c.set(Some((0x15, 0xCAFE))));
        assert_eq!(take_init_uav_override([1, 1, 1]), None);
        assert_eq!(take_init_uav_override(FULL_INIT_GROUPS), Some((0x15, 0xCAFE)));
        assert_eq!(take_init_uav_override(FULL_INIT_GROUPS), None);

        assert!(told(&[0; 5]).is_none());
        let line = told(&[1600, 1500, 100, 1700, 2]).unwrap();
        assert!(line.starts_with("lazy meshlet culling: 1600 speculative slots deferred (1500 skipped at phase end, 100 materialized on overflow), 1700 speculative init dispatches skipped (2 drained)"), "{line}");
    }
}
