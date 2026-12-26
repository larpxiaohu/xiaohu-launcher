//! Many dispatches of one group each, sent as one dispatch
//! (`XIAOHU_FUSE_GROUPS`, off).
//!
//! Licensed under GPL-3.0-or-later.
//!
//! The title places its far-away stand-ins for trees and props with 260 to 310
//! dispatches of one group each (`CS_ComputeImposterTransform`), one behind the
//! other, no barrier between them, only four root constants different. On an
//! RTX 4070 they take 38 to 66 us of a frame (X-ray of 25 Dec 2026), and for
//! 85 % of that no shader core has work: the card's front end sets constants
//! and starts one group at a time.
//!
//! Here the first dispatch of such a run is recorded as an indirect one of the
//! same program in another form (`xiaohu_shader::emit::with_fused_groups`):
//! group x takes its root constants from row x of a table in the list's upload
//! memory. Each further dispatch only adds its row and raises the count, both
//! of which the card reads when the list runs.
//!
//! What must hold, and where it is looked at:
//! - The later dispatches run where the first one stood. Nothing may be
//!   recorded in between, by the title or by the layer (a copy a bind asks
//!   for, say): `crate::barriers::drop_covered::recorded` counts every barrier
//!   and every piece of work on the list, and another count ends the run.
//!   Dispatches with no barrier between them have no order among themselves on
//!   the title's side either.
//! - Everything but the constants is the same: root signature, root views,
//!   tables of views and the view heap are compared for each dispatch.
//! - The other form binds what the ordinary one does; if not, it is not used.
//!
//! `XIAOHU_AT` has the word `fuse_groups=1|0` where the switch was on at the
//! start.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{OnceLock, RwLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

/// `CS_ComputeImposterTransform`. Its groups store to a buffer only.
const PROGRAMS: [u64; 1] = [0xe309_70f1_7270_63fd];

/// Dwords of a row; a program with more root constants is not taken.
pub(crate) const ROW: usize = (xiaohu_shader::emit::FUSED_ROW / 4) as usize;
/// Rows of a run. The title sends about 310; a longer run begins anew.
pub(crate) const ROWS: usize = 512;
/// Root arguments besides the constants a run can compare.
const VIEWS: usize = 6;

/// Whether the switch was on at the start (`XIAOHU_FUSE_GROUPS`, alias `VICTORY_FUSE_GROUPS`).
/// NVIDIA cards alone: elsewhere nothing says that the front end is what the time goes to.
pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_FUSE_GROUPS", "VICTORY_FUSE_GROUPS").unwrap_or(false)
    })
}

/// The live half of the switch.
static ON: AtomicBool = AtomicBool::new(true);

/// `fuse_groups=1|0` of `XIAOHU_AT`; false for another value, and where the switch is off.
pub(crate) fn ask(value: &str) -> bool {
    let on = match value {
        "1" | "on" => true,
        "0" | "off" => false,
        _ => return false,
    };
    ON.store(on, Relaxed);
    enabled()
}

/// Whether dispatches of program `hash` are taken now.
#[inline]
pub(crate) fn takes(hash: u64) -> bool {
    PROGRAMS.contains(&hash) && enabled() && ON.load(Relaxed)
}

/// Runs begun and dispatches added to them, for one line of the log.
static BEGUN: AtomicU64 = AtomicU64::new(0);
static ADDED: AtomicU64 = AtomicU64::new(0);
const TOLD_AT: u64 = 600;

/// Runs behind one another that ended with one dispatch, and how many are too many: each run
/// takes 32 KiB of upload memory, so runs that never grow are given up for the session.
static ALONE: AtomicU64 = AtomicU64::new(0);
const TOO_MANY_ALONE: u64 = 200;

struct Made {
    /// The title's pipeline, held so that its address stays its own.
    ordinary: ID3D12PipelineState,
    fused: ID3D12PipelineState,
}

// SAFETY: pipeline states are free-threaded objects (D3D12: only command allocators and lists
// are not).
unsafe impl Send for Made {}
// SAFETY: as above.
unsafe impl Sync for Made {}

static MADE: RwLock<Vec<Made>> = RwLock::new(Vec::new());

/// What must be alike in both forms of a program for the one to stand in for the other.
pub(crate) fn same_interface(a: &xiaohu_shader::emit::HostShader, b: &xiaohu_shader::emit::HostShader) -> bool {
    let sorted = |v: &[u8]| {
        let mut v = v.to_vec();
        v.sort_unstable();
        v
    };
    a.user_data == b.user_data
        && sorted(&a.root_srvs) == sorted(&b.root_srvs)
        && a.root_cbvs.is_empty()
        && b.root_cbvs.is_empty()
        && a.root_uavs.is_empty()
        && b.root_uavs.is_empty()
        && a.static_samplers == b.static_samplers
}

/// Makes the other form of `shader`'s pipeline `ordinary`, on the thread that made that one.
pub(crate) fn prepare(
    device: &ID3D12Device,
    shader: &crate::pipeline::Shader,
    root: &ID3D12RootSignature,
    ordinary: &ID3D12PipelineState,
) {
    if !PROGRAMS.contains(&shader.hash_u64) || !enabled() || !xiaohu_shader::emit::host_nvidia() {
        return;
    }
    let refused = |why: &str| {
        tracing::warn!(hash = %shader.hash, "fused groups: the title's dispatches stay as they are: {why}");
    };
    let Some(plain) = shader.translated() else { return };
    if plain.replaced {
        return refused("the program has a replacement");
    }
    let fused = match shader.fused_groups() {
        Ok(fused) => fused,
        Err(why) => return refused(&why),
    };
    if !same_interface(&plain.host, &fused) || plain.host.user_data_dwords() as usize > ROW {
        return refused("the other form of the program binds something else");
    }
    // SAFETY: `root` and the code live through the call.
    let made = unsafe {
        crate::host::own_pipeline(
            device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                // (a borrowed pointer the description never releases)
                pRootSignature: std::mem::transmute_copy(root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: fused.dxil.as_ptr().cast(),
                    BytecodeLength: fused.dxil.len(),
                },
                ..Default::default()
            }),
            "one-group dispatches as one",
        )
    };
    match made {
        Ok(fused) => {
            let mut all = MADE.write().unwrap_or_else(|e| e.into_inner());
            all.retain(|m| m.ordinary.as_raw() != ordinary.as_raw());
            all.push(Made { ordinary: ordinary.clone(), fused });
            tracing::info!(
                hash = %shader.hash,
                "fused groups: runs of one-group dispatches of this program go out as one (XIAOHU_FUSE_GROUPS)"
            );
        }
        Err(e) => refused(&e.to_string()),
    }
}

/// The other form of the title's pipeline `ordinary`, once it is made.
pub(crate) fn other_form(ordinary: &ID3D12PipelineState) -> Option<ID3D12PipelineState> {
    let all = MADE.read().unwrap_or_else(|e| e.into_inner());
    all.iter().find(|m| m.ordinary.as_raw() == ordinary.as_raw()).map(|m| m.fused.clone())
}

/// What the dispatches of a run have in common.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(crate) struct Common {
    /// The host list, the title's pipeline and the view heap, by address.
    pub(crate) list: usize,
    pub(crate) pipeline: usize,
    pub(crate) heap: usize,
    /// The root arguments besides the constants.
    pub(crate) views: [u64; VIEWS],
    /// The dwords of root constants.
    pub(crate) words: usize,
}

impl Common {
    /// Notes root argument `k`; false where there are more than a run compares.
    pub(crate) fn view(&mut self, k: usize, value: u64) -> bool {
        self.views.get_mut(k).map(|v| *v = value).is_some()
    }
}

/// The open run of a recording: its place in the list's upload memory.
#[derive(Default)]
pub(crate) struct Run {
    common: Common,
    /// `drop_covered::recorded` behind the run's own dispatch.
    recorded: u64,
    /// The dispatch arguments (three dwords), then the rows; by address, 0 for no run.
    at: usize,
    rows: usize,
}

/// The byte of the first row behind the arguments.
pub(crate) const FIRST_ROW: u64 = 16;
/// The dwords a run takes: the arguments and the rows.
pub(crate) const WORDS: usize = FIRST_ROW as usize / 4 + ROWS * ROW;

impl Run {
    /// Adds a dispatch with the root constants `words` to the open run, if it is one of it.
    ///
    /// # Safety
    /// The list `common.list` is being recorded by the caller.
    pub(crate) unsafe fn add(&mut self, common: &Common, recorded: u64, words: &[u32]) -> bool {
        if self.at == 0 || self.recorded != recorded || self.common != *common || self.rows == ROWS {
            return false;
        }
        // SAFETY: the caller's; the run's memory is the list's until its reset, which changes the
        // count, and the rows end at ROWS.
        unsafe { self.write(words) };
        ADDED.fetch_add(1, Relaxed);
        true
    }

    /// Opens a run at `at`, [`WORDS`] dwords of the list's upload memory, with its first row.
    ///
    /// # Safety
    /// `at` is that memory, this recording's alone.
    pub(crate) unsafe fn open(&mut self, common: Common, at: *mut u32, words: &[u32]) {
        if self.at != 0 && self.rows == 1 {
            if ALONE.fetch_add(1, Relaxed) + 1 == TOO_MANY_ALONE {
                ON.store(false, Relaxed);
                tracing::warn!("fused groups: the dispatches do not come in runs here, they stay as they are from now on");
            }
        } else {
            ALONE.store(0, Relaxed);
        }
        *self = Self { common, recorded: 0, at: at as usize, rows: 0 };
        // SAFETY: the caller's.
        unsafe {
            at.add(1).write(1);
            at.add(2).write(1);
            self.write(words);
        }
        if BEGUN.fetch_add(1, Relaxed) + 1 == TOLD_AT {
            tracing::info!(
                runs = TOLD_AT,
                dispatches = TOLD_AT + ADDED.load(Relaxed),
                "fused groups: the title's one-group dispatches so far and the runs they were sent in"
            );
        }
    }

    /// Notes the count behind the run's own dispatch.
    pub(crate) fn recorded(&mut self, recorded: u64) {
        self.recorded = recorded;
    }

    /// # Safety
    /// The run's memory is the caller's and has room for one more row.
    unsafe fn write(&mut self, words: &[u32]) {
        let at = self.at as *mut u32;
        let n = words.len().min(ROW);
        // SAFETY: the caller's; the count last.
        unsafe {
            let row = at.add(FIRST_ROW as usize / 4 + self.rows * ROW);
            std::ptr::copy_nonoverlapping(words.as_ptr(), row, n);
            self.rows += 1;
            at.write(self.rows as u32);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn common() -> Common {
        Common { list: 1, pipeline: 2, heap: 3, views: [4, 5, 0, 0, 0, 0], words: 3 }
    }

    #[test]
    fn a_run_takes_rows_until_something_else_is_recorded_or_bound() {
        let mut memory = vec![0u32; WORDS];
        let mut run = Run::default();
        // SAFETY: the vector stands in for the list's memory.
        unsafe {
            assert!(!run.add(&common(), 0, &[1, 2, 3]), "no run is open");
            run.open(common(), memory.as_mut_ptr(), &[1, 2, 3]);
            run.recorded(17);
            assert!(run.add(&common(), 17, &[4, 5, 6]));
            assert!(!run.add(&common(), 18, &[7, 7, 7]), "work or a barrier in between");
            for other in [
                Common { list: 9, ..common() },
                Common { pipeline: 9, ..common() },
                Common { heap: 9, ..common() },
                Common { views: [4, 9, 0, 0, 0, 0], ..common() },
                Common { words: 4, ..common() },
            ] {
                assert!(!run.add(&other, 17, &[7, 7, 7]), "{other:?}");
            }
            for _ in 2..ROWS {
                assert!(run.add(&common(), 17, &[8, 8, 8]));
            }
            assert!(!run.add(&common(), 17, &[7, 7, 7]), "full");
        }
        assert_eq!(memory[..4], [ROWS as u32, 1, 1, 0]);
        assert_eq!(memory[4..7], [1, 2, 3]);
        assert_eq!(memory[4 + ROW..7 + ROW], [4, 5, 6]);
        assert_eq!(memory[4 + (ROWS - 1) * ROW], 8);
        assert!(!memory.contains(&7));
    }

    #[test]
    fn more_root_arguments_than_a_run_compares_are_told() {
        let mut c = Common::default();
        assert!((0..VIEWS).all(|k| c.view(k, 1)));
        assert!(!c.view(VIEWS, 1));
    }
}
