//! Programs of ours that run in the place of one of the title's in some frames, with everything the pack's program there is given: its root signature, and
//! so its views, constants and buffers at the registers it has them. (One that runs in every frame belongs into the pack, or into `renewed.rs`.)
//!
//! Which registers those are, the pack's maker chooses. A program here says which it was written for ([`Wants`]); that is compared with the plan of the
//! pipeline it stands in for before it is made, and with any other it is not made ([`fits`]). It is made on a thread of its own when the first list asks.
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::pipelines::Made;
use super::plan::{Plan, Run, Source};
use crate::d3d::err;

/// A view of the title's: the root's parameter and the entry in its table.
pub(super) type Place = (u8, u32);

/// What a program is given, register by register from the first on: constants (`b128, space1`), raw buffers (`t128, space1`), what it reads out of tables
/// (`t0, space2`) and what it writes (`u0, space2`); the word that says how early the raw buffers begin, and that of the title's table 1.
#[derive(Debug, PartialEq)]
pub(super) struct Wants {
    pub(super) constants: &'static [Place],
    pub(super) raw: &'static [Place],
    pub(super) read: &'static [Place],
    pub(super) written: &'static [Place],
    pub(super) shifts: u32,
    pub(super) table_1: Option<u32>,
}

/// Whether a pipeline with this plan gives a program what it wants.
pub(super) fn fits(plan: &Plan, wants: &Wants) -> Result<(), String> {
    let [stage] = &plan.stages[..] else { return Err("it has more than one stage".into()) };
    // (The runs are in the registers' order, and so are the views of each.)
    let views = |runs: &[Run]| -> Vec<Place> { runs.iter().flat_map(|run| &run.views).map(|(_, view)| (view.slot, view.entry)).collect() };
    let same = |what: &str, are: Vec<Place>, wanted: &[Place]| if are == wanted { Ok(()) } else { Err(format!("{what} are {are:?}, not {wanted:?}")) };
    same("its constants", stage.cbvs.iter().map(|c| (c.slot, c.entry)).collect(), wants.constants)?;
    same("its raw buffers", stage.raw_srvs.iter().map(|s| (s.slot, s.entry)).collect(), wants.raw)?;
    same("what it reads", views(&stage.srvs), wants.read)?;
    same("what it writes", views(&stage.uavs), wants.written)?;
    if !stage.root_cbvs.is_empty() || !stage.root_srvs.is_empty() || !stage.root_uavs.is_empty() {
        return Err("it has root descriptors the stand-in was not written for".into());
    }
    if !stage.structures.is_empty() || stage.pool.is_some() || !stage.samplers.is_empty() {
        return Err("it has structures or sampler tables the stand-in was not written for".into());
    }
    let word = |at: u32, is: &dyn Fn(&Source) -> bool| stage.words.as_ref().is_some_and(|words| words.from.iter().any(|(n, from)| *n == at && is(from)));
    if !word(wants.shifts, &|from| *from == Source::RawShifts) {
        return Err(format!("its word {} is not where its raw buffers begin", wants.shifts));
    }
    if wants.table_1.is_some_and(|at| !word(at, &|from| matches!(from, Source::Table { slot: 1, .. }))) {
        return Err("its table 1 is named by another word".into());
    }
    Ok(())
}

struct Ready {
    state: ID3D12PipelineState,
    /// Serializes the first `SetPipelineState` across recording threads (as `pipelines.rs` `Made::set`).
    used: OnceLock<()>,
}

enum Twin {
    No,
    /// For the root signature at this address one is being made, or cannot be.
    Not(usize),
    /// (The signature is held, so that no other can have its address.)
    Made(ID3D12RootSignature, Arc<Ready>),
}

struct Held {
    now: Twin,
    /// Retired states stay alive so in-flight GPU command lists never reference a dropped PSO.
    retired: Vec<(ID3D12RootSignature, Arc<Ready>)>,
}
// SAFETY: D3D12's objects are free-threaded.
unsafe impl Send for Held {}

/// What a thread of ours makes one of.
struct Order(&'static StandIn, ID3D12Device, ID3D12RootSignature);
// SAFETY: as above.
unsafe impl Send for Order {}

pub(super) struct StandIn {
    /// For the log.
    what: &'static str,
    program: &'static [u8],
    wants: Wants,
    twin: Mutex<Held>,
    there: AtomicBool,
    refused: AtomicBool,
}

impl StandIn {
    pub(super) const fn new(what: &'static str, program: &'static [u8], wants: Wants) -> StandIn {
        StandIn { what, program, wants, twin: Mutex::new(Held { now: Twin::No, retired: Vec::new() }), there: AtomicBool::new(false), refused: AtomicBool::new(false) }
    }

    /// Whether it was written for a pipeline with this plan.
    pub(super) fn takes(&self, plan: &Plan) -> bool {
        fits(plan, &self.wants).is_ok()
    }

    /// What it reads at register `t<register>, space2`.
    #[cfg(test)]
    pub(super) fn reads(&self, register: usize) -> Option<Place> {
        self.wants.read.get(register).copied()
    }

    /// Whether it can be had.
    pub(super) fn is_there(&self) -> bool {
        self.there.load(Acquire)
    }

    fn refuse(&self, why: &str) {
        self.there.store(false, Release);
        if !self.refused.swap(true, Relaxed) {
            tracing::warn!("{}: without our program: {why}", self.what);
        }
    }

    fn ready(&'static self, device: &ID3D12Device, made: &Made) -> Option<Arc<Ready>> {
        let signature = made.signature.as_ref()?;
        let at = signature.as_raw() as usize;
        let mut twin = self.twin.lock().unwrap_or_else(PoisonError::into_inner);
        match &twin.now {
            Twin::Made(of, ready) if of.as_raw() as usize == at => return Some(Arc::clone(ready)),
            Twin::Not(of) if *of == at => return None,
            _ => {}
        }
        self.there.store(false, Release);
        let prev = std::mem::replace(&mut twin.now, Twin::Not(at));
        if let Twin::Made(of, ready) = prev {
            twin.retired.push((of, ready));
        }
        if let Err(why) = fits(&made.plan, &self.wants) {
            self.refuse(&why);
            return None;
        }
        let order = Order(self, device.clone(), signature.clone());
        if let Err(e) = std::thread::Builder::new().name("a program of ours".into()).spawn(move || make(order)) {
            self.refuse(&format!("no thread to make it: {e}"));
        }
        None
    }

    /// Ours for the pipeline `made`, if it is there. Who asks first has it made.
    pub(super) fn of(&'static self, device: &ID3D12Device, made: &Made) -> Option<ID3D12PipelineState> {
        self.ready(device, made).map(|ready| ready.state.clone())
    }

    /// Sets ours in `list`, serializing the first `SetPipelineState` across recording threads.
    ///
    /// # Safety
    /// `list` is open with `made`'s root signature bound.
    pub(super) unsafe fn set(&'static self, device: &ID3D12Device, made: &Made, list: &ID3D12GraphicsCommandList) -> bool {
        let Some(ready) = self.ready(device, made) else { return false };
        let mut first = false;
        ready.used.get_or_init(|| {
            first = true;
            // SAFETY: caller's contract; `ready` is kept alive in `self.twin`.
            unsafe { list.SetPipelineState(&ready.state) };
        });
        if !first {
            // SAFETY: as above.
            unsafe { list.SetPipelineState(&ready.state) };
        }
        true
    }
}

fn make(order: Order) {
    let Order(of, device, signature) = order;
    let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        pRootSignature: std::mem::ManuallyDrop::new(Some(signature.clone())),
        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: of.program.as_ptr().cast(), BytecodeLength: of.program.len() },
        ..Default::default()
    };
    // SAFETY: a description that lives for the call, a program of ours; the signature is let go once.
    let made: Result<ID3D12PipelineState, String> = unsafe {
        let made = device.CreateComputePipelineState(&desc).map_err(err("the driver"));
        std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
        made
    };
    match made {
        Ok(state) => {
            let ready = Arc::new(Ready { state, used: OnceLock::new() });
            let mut twin = of.twin.lock().unwrap_or_else(PoisonError::into_inner);
            let prev = std::mem::replace(&mut twin.now, Twin::Made(signature, ready));
            if let Twin::Made(old_sig, old_ready) = prev {
                twin.retired.push((old_sig, old_ready));
            }
            of.there.store(true, Release);
            tracing::info!("{}: our program is there", of.what);
        }
        Err(why) => of.refuse(&why),
    }
}

#[cfg(test)]
mod tests {
    use super::super::desc::Stage;
    use super::super::plan::{StagePlan, TableCbv, TableRawSrv, TableView, Words, WordsAt};
    use super::*;

    const WANTS: Wants = Wants { constants: &[(1, 28), (0, 120)], raw: &[(1, 0)], read: &[(1, 5), (1, 9), (0, 80)], written: &[(1, 20)], shifts: 6, table_1: Some(5) };

    fn plan() -> Plan {
        let run = |views: &[Place]| Run {
            param: 0,
            count: views.len() as u32,
            views: views.iter().enumerate().map(|(n, &(slot, entry))| (n as u32, TableView { shift_index: 0xff, slot, entry, shape: 2 })).collect(),
            is_half: vec![false; views.len()],
        };
        let stage = StagePlan {
            stage: Stage::Compute,
            words: Some(Words { at: WordsAt::Constants { param: 0 }, count: 8, from: vec![(5, Source::Table { slot: 1, packed: false }), (6, Source::RawShifts)] }),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_cbvs: Vec::new(),
            cbvs: WANTS.constants.iter().map(|&(slot, entry)| TableCbv { slot, entry, param: 1 }).collect(),
            raw_srvs: WANTS.raw.iter().map(|&(slot, entry)| TableRawSrv { shift_index: 0, slot, entry, max_bytes: 0, param: 2 }).collect(),
            structures: Vec::new(),
            pool: None,
            // (The first by itself, as a view many programs share is.)
            srvs: vec![run(&WANTS.read[..1]), run(&WANTS.read[1..])],
            uavs: vec![run(WANTS.written)],
            samplers: Vec::new(),
            halves: Vec::new(),
            half_ranges: Vec::new(),
            halves_index: Default::default(),
        };
        Plan { slot_entries: Vec::new(), slot_ranges: Vec::new(), slot_index: Default::default(), system: None, heap_views: None, stages: vec![stage], dwords: 0 }
    }

    #[test]
    fn a_program_stands_in_only_where_every_register_is_the_one_it_was_written_for() {
        assert_eq!(fits(&plan(), &WANTS), Ok(()));
        let changes: [fn(&mut StagePlan); 7] = [
            |s| s.cbvs.swap(0, 1),
            |s| s.raw_srvs[0].entry += 1,
            |s| s.srvs.swap(0, 1),
            |s| s.srvs[1].views[1].1.slot = 1,
            |s| s.uavs.clear(),
            |s| s.words.as_mut().unwrap().from[1].0 = 7,
            |s| s.words.as_mut().unwrap().from[0].1 = Source::Table { slot: 0, packed: false },
        ];
        for (n, change) in changes.into_iter().enumerate() {
            let mut other = plan();
            change(&mut other.stages[0]);
            assert!(fits(&other, &WANTS).is_err(), "{n}");
        }
        assert!(fits(&Plan { stages: Vec::new(), ..plan() }, &WANTS).is_err());
    }
}