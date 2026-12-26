//! `XIAOHU_FG_PACE_FIX` (alias `VICTORY_FG_PACE_FIX`), default off: the swap
//! chain presents from a queue of its own, and frame generation's lists run
//! there, so that a picture the pacer shows between two of the title's
//! frames reaches the screen when the pacer sends it.
//!
//! Why (13 Dec 2026, PresentMon captures of app-managed DLSS frame
//! generation, Independent Flip): the displayed times of 2x alternate short
//! and long (16.0 / 2.5 ms, 22 / 11 ms, 5.6 / 10.5 ms) instead of even. With
//! one host graphics queue, the pacer's list that copies the title's own
//! picture into the window and its `Present` go to the queue behind the
//! title's next frame, which the title has already sent when it is
//! card-bound: they run, and the picture flips, only when that frame's
//! rendering is done, right before the next generated picture. The pacer's
//! CPU timing never reaches the screen. (The 26 % of presents never
//! displayed in the older captures was Composed: Flip at 60 Hz: 80
//! presents a second into 60 refreshes.)
//!
//! With the switch: a direct queue of high priority, made beside the host
//! queues ([`PresentQueue`]); the swap chain is made on it. Frame
//! generation's lists run on it (`crate::host::Host::run_own`): a list that
//! reads what the title drew (the generation at the title's present) waits
//! there for everything sent to the graphics queue before it, and the
//! graphics queue waits for that list before the title's next work, so
//! those two stay in the order one queue gave them. A list that only shows
//! a picture of ours (`crate::dlssfg` `CARD_SHOWN`) and its `Present` wait
//! for nothing on the graphics queue. A present of the title's picture
//! drawn on the graphics queue (frame generation off or stepping aside)
//! goes into a texture of ours ([`Stage`]), not the window buffer: D3D12
//! lets only the swap chain's queue write its buffers. The present queue
//! waits for the graphics queue, copies the stage into the buffer and
//! presents; the graphics queue waits for that present before it writes the
//! stage again. Streamline's frame
//! generation makes its own queues and swap chain: no present queue then.
//! Off: one graphics queue for everything, as before.

use std::sync::atomic::AtomicU64;
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC, D3D12_COMMAND_QUEUE_PRIORITY_HIGH, D3D12_FENCE_FLAG_NONE,
    D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST,
    D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_PRESENT, ID3D12CommandAllocator, ID3D12CommandQueue,
    ID3D12Device, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::core::Interface;

/// D3D12 lets a list that writes a swap chain's buffer run only on the queue
/// the swap chain was made on (the runtime's `WRONGSWAPCHAINBUFFERREFERENCE`;
/// on the card: device removed, "access privileges", 13 Dec 2026 bench). So
/// with a present queue the title's picture presented as it is (frame
/// generation off or stepping aside) is drawn on the graphics queue into this
/// texture of ours, like the window buffer, and a list on the present queue
/// copies it into the buffer before the `Present`.
pub(crate) struct Stage {
    pub(crate) texture: ID3D12Resource,
    /// Width, height and format of the window buffer it was made like.
    pub(crate) made_for: (u64, u32, i32),
}

/// A list of the present queue that copies the stage into the window buffer,
/// and the gate value behind its last run.
pub(crate) struct StageCopy {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    ran_before: u64,
}

/// The most stage copy lists kept (one runs per plain present; they are
/// free again as soon as the present queue passed them).
const STAGE_COPIES_MOST: usize = 4;

/// Whether `XIAOHU_FG_PACE_FIX` asks for a present queue; read once, said once.
pub(crate) fn asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_FG_PACE_FIX",
        "VICTORY_FG_PACE_FIX",
        "frame generation: swap chain and frame generation's lists on a present queue of their own",
    )
    // A tool that makes the frames reads the upscaler's pictures on the queue the swap chain is on.
    && !crate::mfg::radeon_tool_holds_frames()
}

/// The present queue and the two fences that order it against the host
/// graphics queue.
pub(crate) struct PresentQueue {
    pub(crate) queue: ID3D12CommandQueue,
    /// Signalled on the graphics queue; the present queue waits for it.
    pub(crate) graphics_gate: ID3D12Fence,
    /// Signalled on the present queue; the graphics queue waits for it.
    pub(crate) present_gate: ID3D12Fence,
    /// The last value of `graphics_gate` signalled (written under the host's
    /// graphics queue lock).
    pub(crate) graphics_value: AtomicU64,
    /// Serializes every call on `queue` (lists, waits, signals, `Present`);
    /// holds the last value of `present_gate` signalled.
    pub(crate) lock: Mutex<u64>,
    /// `present_gate`'s value behind the last `Present`.
    pub(crate) last_present: AtomicU64,
    /// The highest `present_gate` value the graphics queue was told to wait
    /// for (written under the host's graphics queue lock).
    pub(crate) graphics_waited: AtomicU64,
    /// The stage for plain presents ([`Stage`]); never locked while `lock` is held.
    pub(crate) stage: Mutex<Option<Stage>>,
    /// The stage copy lists; locked only while `lock` is held.
    pub(crate) stage_copies: Mutex<Vec<StageCopy>>,
}

impl PresentQueue {
    /// A present queue on `device`, or why not (then everything stays on the
    /// graphics queue).
    pub(crate) fn make(device: &ID3D12Device) -> windows::core::Result<PresentQueue> {
        // SAFETY: plain object creation on a live device.
        unsafe {
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                Priority: D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
                ..Default::default()
            })?;
            let graphics_gate: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let present_gate: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            Ok(PresentQueue {
                queue,
                graphics_gate,
                present_gate,
                graphics_value: AtomicU64::new(0),
                lock: Mutex::new(0),
                last_present: AtomicU64::new(0),
                graphics_waited: AtomicU64::new(0),
                stage: Mutex::new(None),
                stage_copies: Mutex::new(Vec::new()),
            })
        }
    }

    /// Waits on the CPU (bounded: a removed device never signals) until
    /// everything sent to the present queue has run: before the swap chain's
    /// buffers are made again.
    /// The stage for a window buffer like `back` (made, or made again for
    /// another size or format once the present queue is idle), or none if it
    /// could not be made (said once).
    pub(crate) fn stage_for(&self, back: &ID3D12Resource) -> Option<ID3D12Resource> {
        // SAFETY: a live texture.
        let desc = unsafe { back.GetDesc() };
        let key = (desc.Width, desc.Height, desc.Format.0);
        let mut slot = self.stage.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(stage) = slot.as_ref().filter(|s| s.made_for == key) {
            return Some(stage.texture.clone());
        }
        if slot.is_some() {
            // A copy on the present queue may still read the old one.
            self.idle();
        }
        let mut like = desc;
        like.Alignment = 0;
        like.Flags &= D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        like.Flags |= D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
        let Some(texture) = crate::dlssfg::texture(&like, D3D12_RESOURCE_STATE_PRESENT) else {
            *slot = None;
            static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
                tracing::warn!(width = key.0, height = key.1, format = key.2, "present queue: no stage texture for a plain present; that frame is not shown (said once)");
            }
            return None;
        };
        tracing::info!(width = key.0, height = key.1, format = key.2, "present queue: stage for plain presents made (XIAOHU_FG_PACE_FIX)");
        *slot = Some(Stage { texture: texture.clone(), made_for: key });
        Some(texture)
    }

    /// Runs on the present queue a copy of `stage` into `back` (both in the
    /// present state, which they are left in). Call with `lock` held, `last`
    /// being its value: the gate is signalled behind the copy (returned, or
    /// none if nothing ran).
    pub(crate) fn copy_stage(&self, device: &ID3D12Device, last: &mut u64, stage: &ID3D12Resource, back: &ID3D12Resource) -> Option<u64> {
        let mut copies = self.stage_copies.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: our fence.
        let done = unsafe { self.present_gate.GetCompletedValue() };
        let ran: Vec<u64> = copies.iter().map(|c| c.ran_before).collect();
        let index = match pick_stage_copy(&ran, done, STAGE_COPIES_MOST) {
            CopyPick::Free(i) => i,
            CopyPick::Make => {
                // SAFETY: plain object creation; the list is closed before use.
                let made = unsafe {
                    (|| -> windows::core::Result<StageCopy> {
                        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                        list.Close()?;
                        Ok(StageCopy { allocator, list, ran_before: 0 })
                    })()
                };
                match made {
                    Ok(c) => {
                        copies.push(c);
                        copies.len() - 1
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "present queue: no list for the stage copy");
                        return None;
                    }
                }
            }
            CopyPick::Oldest(i) => {
                // All in flight: the oldest finishes first (bounded wait).
                let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
                // SAFETY: our fence.
                while unsafe { self.present_gate.GetCompletedValue() } < copies[i].ran_before && std::time::Instant::now() < until {
                    std::thread::sleep(std::time::Duration::from_micros(100));
                }
                i
            }
        };
        let c = &mut copies[index];
        // SAFETY: the list's last run has finished; both textures live and in
        // the present state; the queue is the swap chain's; `lock` is held.
        let ran = unsafe {
            (|| -> windows::core::Result<()> {
                c.allocator.Reset()?;
                c.list.Reset(&c.allocator, None)?;
                c.list.ResourceBarrier(&[
                    crate::host::transition(back, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_DEST),
                    crate::host::transition(stage, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COPY_SOURCE),
                ]);
                c.list.CopyResource(back, stage);
                c.list.ResourceBarrier(&[
                    crate::host::transition(back, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_PRESENT),
                    crate::host::transition(stage, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_PRESENT),
                ]);
                c.list.Close()?;
                self.queue.ExecuteCommandLists(&[Some(c.list.cast()?)]);
                *last += 1;
                self.queue.Signal(&self.present_gate, *last)
            })()
        };
        match ran {
            Ok(()) => {
                c.ran_before = *last;
                Some(*last)
            }
            Err(e) => {
                static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
                if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    tracing::warn!(error = %e, "present queue: the stage copy did not run (said once)");
                }
                None
            }
        }
    }

    pub(crate) fn idle(&self) {
        let value = {
            let mut last = self.lock.lock().unwrap_or_else(|e| e.into_inner());
            *last += 1;
            // SAFETY: our queue and fence.
            if unsafe { self.queue.Signal(&self.present_gate, *last) }.is_err() {
                return;
            }
            *last
        };
        let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
        // SAFETY: our fence.
        while unsafe { self.present_gate.GetCompletedValue() } < value && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
    }
}

/// Which stage copy list to record into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CopyPick {
    /// This one has run (the gate passed it).
    Free(usize),
    /// None is free and there is room: a new one.
    Make,
    /// None is free and there is no room: wait for this one (the oldest).
    Oldest(usize),
}

/// From the gate values behind each list's last run and the gate's
/// completed value.
pub(crate) fn pick_stage_copy(ran_before: &[u64], done: u64, most: usize) -> CopyPick {
    if let Some(i) = ran_before.iter().position(|&v| v <= done) {
        return CopyPick::Free(i);
    }
    if ran_before.len() < most.max(1) {
        return CopyPick::Make;
    }
    let oldest = (0..ran_before.len()).min_by_key(|&i| ran_before[i]).unwrap_or(0);
    CopyPick::Oldest(oldest)
}

/// The value of the present queue's gate the graphics queue must still be
/// told to wait for before it writes a window buffer: the last present's,
/// unless it was told already.
pub(crate) fn graphics_wait_needed(last_present: u64, graphics_waited: u64) -> Option<u64> {
    (last_present > graphics_waited).then_some(last_present)
}

/// Whether a list of frame generation's on the present queue waits there for
/// everything sent to the graphics queue (and the graphics queue for it):
/// every list but one that only shows a picture of ours. A picture shown with
/// a mod's present hook may be read by the mod's own work on the graphics
/// queue, so it waits too.
pub(crate) fn list_waits_for_graphics(shows_only: bool, mod_hook: bool) -> bool {
    !shows_only || mod_hook
}

#[cfg(test)]
mod tests {
    use super::{CopyPick, graphics_wait_needed, list_waits_for_graphics, pick_stage_copy};

    #[test]
    fn a_stage_copy_list_is_reused_only_after_it_ran() {
        assert_eq!(pick_stage_copy(&[], 0, 4), CopyPick::Make);
        assert_eq!(pick_stage_copy(&[3], 3, 4), CopyPick::Free(0));
        assert_eq!(pick_stage_copy(&[3], 2, 4), CopyPick::Make);
        assert_eq!(pick_stage_copy(&[5, 2, 7], 4, 4), CopyPick::Free(1));
        assert_eq!(pick_stage_copy(&[5, 6, 7, 8], 4, 4), CopyPick::Oldest(0));
        assert_eq!(pick_stage_copy(&[9, 6, 7, 8], 4, 4), CopyPick::Oldest(1));
    }

    #[test]
    fn the_graphics_queue_waits_once_for_each_newer_present() {
        assert_eq!(graphics_wait_needed(0, 0), None);
        assert_eq!(graphics_wait_needed(3, 0), Some(3));
        assert_eq!(graphics_wait_needed(3, 3), None);
        assert_eq!(graphics_wait_needed(3, 5), None);
        assert_eq!(graphics_wait_needed(7, 5), Some(7));
    }

    #[test]
    fn only_lists_that_show_a_picture_of_ours_skip_the_graphics_queue() {
        // The generation at the title's present reads the title's picture, depth and vectors.
        assert!(list_waits_for_graphics(false, false));
        assert!(list_waits_for_graphics(false, true));
        // The pacer's later pictures: ours only, they must not queue behind the title's next frame.
        assert!(!list_waits_for_graphics(true, false));
        // A mod's present hook sees the graphics queue: keep the old order.
        assert!(list_waits_for_graphics(true, true));
    }
}
