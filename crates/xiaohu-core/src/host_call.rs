//! Lock-free per-thread "current host call" marker table shared between
//! `xiaohu-gpu` (writer) and `xiaohu-loader` (crash-record reader).
//!
//! Each thread entering a key D3D12 host call writes its active [`HostCall`]
//! tag into a fixed 64-slot atomic table (zero locks, zero allocations on the
//! hot path) and restores the previous tag on drop. When an unhandled
//! exception, panic, or host abort occurs — including on a driver worker thread
//! whose stack never reaches our code — the crash record prints what the
//! faulting thread (or our threads at that moment) were calling.

use std::cell::Cell;
use std::sync::atomic::{
    AtomicU16, AtomicU32, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};

/// Maximum concurrent threads tracked in the lock-free host-call table.
pub const MAX_SLOTS: usize = 64;

/// Coarse D3D12 host calls tracked in crash records.
#[repr(u16)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostCall {
    CreatePipelineState = 1,
    CreateRootSignature = 2,
    CreateDescriptorHeap = 3,
    CreateDescriptorView = 4,
    CreateResource = 5,
    CreateHeap = 6,
    ExecuteCommandLists = 7,
    Present = 8,
    FirstFramePass = 9,
}

impl HostCall {
    pub const fn name(self) -> &'static str {
        match self {
            HostCall::CreatePipelineState => "CreatePipelineState",
            HostCall::CreateRootSignature => "CreateRootSignature",
            HostCall::CreateDescriptorHeap => "CreateDescriptorHeap",
            HostCall::CreateDescriptorView => "CreateDescriptorView",
            HostCall::CreateResource => "CreateResource",
            HostCall::CreateHeap => "CreateHeap",
            HostCall::ExecuteCommandLists => "ExecuteCommandLists",
            HostCall::Present => "Present",
            HostCall::FirstFramePass => "FirstFramePass",
        }
    }

    pub const fn from_u16(raw: u16) -> Option<Self> {
        match raw {
            1 => Some(HostCall::CreatePipelineState),
            2 => Some(HostCall::CreateRootSignature),
            3 => Some(HostCall::CreateDescriptorHeap),
            4 => Some(HostCall::CreateDescriptorView),
            5 => Some(HostCall::CreateResource),
            6 => Some(HostCall::CreateHeap),
            7 => Some(HostCall::ExecuteCommandLists),
            8 => Some(HostCall::Present),
            9 => Some(HostCall::FirstFramePass),
            _ => None,
        }
    }
}

struct Slot {
    thread_id: AtomicU32,
    call_id: AtomicU16,
}

impl Slot {
    const fn new() -> Self {
        Self {
            thread_id: AtomicU32::new(0),
            call_id: AtomicU16::new(0),
        }
    }
}

const CACHE_LINE: usize = 64;
const SLOTS_PER_LINE: usize = CACHE_LINE / std::mem::size_of::<Slot>();
const _: () = assert!(CACHE_LINE % std::mem::size_of::<Slot>() == 0);

#[repr(align(64))]
struct SlotStorage([Slot; MAX_SLOTS * SLOTS_PER_LINE]);

/// Fixed lock-free table of active host D3D12 calls across threads.
pub struct HostCallTable {
    slots: SlotStorage,
    stride: AtomicUsize,
}

impl Default for HostCallTable {
    fn default() -> Self {
        Self::new()
    }
}

impl HostCallTable {
    pub const fn new() -> Self {
        Self {
            slots: SlotStorage([const { Slot::new() }; MAX_SLOTS * SLOTS_PER_LINE]),
            stride: AtomicUsize::new(0),
        }
    }

    // Zero means no layout has been selected. The first selection is permanent
    // because TLS and crash readers address slots by physical index.
    fn select_stride(&self, stride: usize) -> usize {
        match self.stride.compare_exchange(0, stride, Relaxed, Relaxed) {
            Ok(_) => stride,
            Err(selected) => selected,
        }
    }

    fn claim_for(&self, tid: u32) -> Option<usize> {
        let stride = match self.stride.load(Relaxed) {
            // Also support embedders entering a marker before application startup.
            0 => self.select_stride(1),
            stride => stride,
        };
        let slots = || self.slots.0.iter().enumerate().step_by(stride).take(MAX_SLOTS);
        // First look for an existing slot owned by this thread.
        for (i, slot) in slots() {
            if slot.thread_id.load(Relaxed) == tid {
                return Some(i);
            }
        }
        // Otherwise claim a free slot (`thread_id == 0`) or steal an idle slot (`call_id == 0`).
        for (i, slot) in slots() {
            if slot
                .thread_id
                .compare_exchange(0, tid, Acquire, Relaxed)
                .is_ok()
            {
                return Some(i);
            }
        }
        for (i, slot) in slots() {
            if slot.call_id.load(Acquire) == 0 {
                let prev = slot.thread_id.load(Relaxed);
                if prev != 0
                    && slot
                        .thread_id
                        .compare_exchange(prev, tid, Acquire, Relaxed)
                        .is_ok()
                {
                    if slot.call_id.load(Acquire) == 0 {
                        return Some(i);
                    }
                    // Raced with previous owner becoming active: back off cleanly.
                    slot.thread_id.store(prev, Release);
                }
            }
        }
        None
    }

    /// The thread `tid` is parked for good inside its call: nothing of it is shown any more,
    /// and its slot may go to another. Not for a thread that still runs.
    pub fn clear_thread(&self, tid: u32) {
        for slot in &self.slots.0 {
            if tid != 0 && slot.thread_id.load(Relaxed) == tid {
                slot.call_id.store(0, Release);
            }
        }
    }

    /// Snapshot every active thread's current host call, faulting thread first.
    pub fn snapshot(&self, faulting_thread: Option<u32>) -> Vec<(u32, HostCall, bool)> {
        let mut out = Vec::new();
        // No slot is claimed until the stride is published. A crash reader
        // can interrupt initialization and must never wait for it.
        let stride = self.stride.load(Relaxed);
        if stride == 0 {
            return out;
        }
        for slot in self.slots.0.iter().step_by(stride).take(MAX_SLOTS) {
            let raw = slot.call_id.load(Acquire);
            let Some(call) = HostCall::from_u16(raw) else {
                continue;
            };
            let tid = slot.thread_id.load(Relaxed);
            if tid == 0 {
                continue;
            }
            let faulting = faulting_thread == Some(tid);
            out.push((tid, call, faulting));
        }
        // Put the faulting thread first, then order deterministically by thread ID.
        out.sort_by_key(|&(tid, _, faulting)| (!faulting, tid));
        out
    }

    /// Formats `  calling: thread <id> <CallName>[ (faulting)]` crash lines.
    pub fn format_crash_lines(&self, faulting_thread: Option<u32>) -> Vec<String> {
        self.snapshot(faulting_thread)
            .into_iter()
            .map(|(tid, call, faulting)| {
                if faulting {
                    format!("  calling: thread {tid} {} (faulting)", call.name())
                } else {
                    format!("  calling: thread {tid} {}", call.name())
                }
            })
            .collect()
    }
}

/// Process-wide host-call marker table read by `xiaohu-loader::crash`.
pub static HOST_CALLS: HostCallTable = HostCallTable::new();

/// Select the marker layout on the startup thread before workers enter host calls.
pub fn init_layout() {
    let padded = crate::switch::exact_on("XIAOHU_PAD_HOST_CALL_SLOTS", "1");
    HOST_CALLS.select_stride(if padded { SLOTS_PER_LINE } else { 1 });
}

#[cfg(windows)]
fn current_thread_id() -> u32 {
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
    }
    // SAFETY: plain Win32 query for the calling thread's numeric ID.
    unsafe { GetCurrentThreadId() }
}

#[cfg(not(windows))]
fn current_thread_id() -> u32 {
    1
}

thread_local! {
    static THREAD_SLOT: Cell<Option<(usize, u32)>> = const { Cell::new(None) };
}

/// RAII guard recording `call` for the current thread in [`HOST_CALLS`],
/// restoring any enclosing call on drop.
pub struct HostCallGuard {
    slot: Option<usize>,
    prev: u16,
}

impl HostCallGuard {
    #[inline]
    pub fn enter(call: HostCall) -> Self {
        let tid = current_thread_id();
        let slot = THREAD_SLOT.with(|c| {
            if let Some((idx, cached_tid)) = c.get()
                && cached_tid == tid
                && HOST_CALLS.slots.0[idx].thread_id.load(Relaxed) == tid
            {
                return Some(idx);
            }
            let idx = HOST_CALLS.claim_for(tid);
            if let Some(i) = idx {
                c.set(Some((i, tid)));
            }
            idx
        });
        let Some(idx) = slot else {
            return Self { slot: None, prev: 0 };
        };
        let prev = HOST_CALLS.slots.0[idx].call_id.swap(call as u16, Release);
        Self {
            slot: Some(idx),
            prev,
        }
    }
}

impl Drop for HostCallGuard {
    #[inline]
    fn drop(&mut self) {
        if let Some(idx) = self.slot {
            HOST_CALLS.slots.0[idx].call_id.store(self.prev, Release);
        }
    }
}

/// Enters a [`HostCallGuard`] in the global [`HOST_CALLS`] table.
#[inline]
pub fn enter(call: HostCall) -> HostCallGuard {
    HostCallGuard::enter(call)
}

/// Formats `  calling: ...` lines from the global [`HOST_CALLS`] table.
pub fn format_crash_lines(faulting_thread: Option<u32>) -> Vec<String> {
    HOST_CALLS.format_crash_lines(faulting_thread)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_tracks_nested_calls_and_orders_faulting_thread_first() {
        let table = HostCallTable::new();
        let s1 = table.claim_for(100).unwrap();
        let s2 = table.claim_for(200).unwrap();
        table.slots.0[s1]
            .call_id
            .store(HostCall::ExecuteCommandLists as u16, Release);
        table.slots.0[s2]
            .call_id
            .store(HostCall::CreatePipelineState as u16, Release);

        let lines = table.format_crash_lines(Some(200));
        assert_eq!(
            lines,
            vec![
                "  calling: thread 200 CreatePipelineState (faulting)",
                "  calling: thread 100 ExecuteCommandLists",
            ]
        );

        // Fault on a driver worker thread not in our table still reports our active threads.
        let driver_lines = table.format_crash_lines(Some(999));
        assert_eq!(
            driver_lines,
            vec![
                "  calling: thread 100 ExecuteCommandLists",
                "  calling: thread 200 CreatePipelineState",
            ]
        );

        table.slots.0[s2].call_id.store(0, Release);
        assert_eq!(
            table.format_crash_lines(Some(100)),
            vec!["  calling: thread 100 ExecuteCommandLists (faulting)"]
        );
    }

    #[test]
    fn a_parked_thread_is_shown_no_more() {
        let table = HostCallTable::new();
        for tid in [100, 200] {
            let at = table.claim_for(tid).unwrap();
            table.slots.0[at].call_id.store(HostCall::CreatePipelineState as u16, Release);
        }
        table.clear_thread(100);
        assert_eq!(table.snapshot(None), [(200, HostCall::CreatePipelineState, false)]);
    }

    #[test]
    fn both_layouts_track_all_workers_and_preserve_capacity() {
        for stride in [1, SLOTS_PER_LINE] {
            let table = HostCallTable::new();
            assert_eq!(table.select_stride(stride), stride);
            for i in 0..MAX_SLOTS {
                let tid = i as u32 + 1;
                let idx = table.claim_for(tid).unwrap();
                assert_eq!(idx, i * stride);
                if stride == SLOTS_PER_LINE {
                    let addr = std::ptr::from_ref(&table.slots.0[idx]) as usize;
                    assert_eq!(addr % CACHE_LINE, 0);
                }
                table.slots.0[idx].call_id.store(HostCall::Present as u16, Release);
                assert_eq!(table.claim_for(tid), Some(idx));
            }
            assert_eq!(table.claim_for(1000), None);
            let calls = table.snapshot(Some(MAX_SLOTS as u32));
            assert_eq!(calls.len(), MAX_SLOTS);
            assert_eq!(calls[0], (MAX_SLOTS as u32, HostCall::Present, true));
        }
    }

    #[test]
    fn concurrent_first_claims_keep_one_layout() {
        let table = HostCallTable::new();
        let gate = std::sync::Barrier::new(9);
        std::thread::scope(|scope| {
            for tid in 1..=8 {
                let (table, gate) = (&table, &gate);
                scope.spawn(move || {
                    gate.wait();
                    let idx = table.claim_for(tid).unwrap();
                    table.slots.0[idx].call_id.store(HostCall::Present as u16, Release);
                });
            }
            gate.wait();
            let selected = table.select_stride(SLOTS_PER_LINE);
            assert!(selected == 1 || selected == SLOTS_PER_LINE);
        });
        let calls = table.snapshot(None);
        assert_eq!(calls.len(), 8);
        for (i, entry) in calls.into_iter().enumerate() {
            assert_eq!(entry, (i as u32 + 1, HostCall::Present, false));
        }
    }

    #[test]
    fn guard_nests_and_clears_on_drop() {
        let tid = current_thread_id();
        {
            let _outer = enter(HostCall::FirstFramePass);
            assert!(
                format_crash_lines(Some(tid))
                    .iter()
                    .any(|l| l.contains("FirstFramePass (faulting)"))
            );
            {
                let _inner = enter(HostCall::ExecuteCommandLists);
                assert!(
                    format_crash_lines(Some(tid))
                        .iter()
                        .any(|l| l.contains("ExecuteCommandLists (faulting)"))
                );
            }
            assert!(
                format_crash_lines(Some(tid))
                    .iter()
                    .any(|l| l.contains("FirstFramePass (faulting)"))
            );
        }
        assert!(
            !format_crash_lines(Some(tid))
                .iter()
                .any(|l| l.contains(&format!("thread {tid} ")))
        );
    }
}
