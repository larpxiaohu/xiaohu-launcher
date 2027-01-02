//! Programs of ours that run in the place of one of the title's in some frames, with everything the pack's program there is given: its root signature, and
//! so its views, constants and buffers at the registers it has them. (One that runs in every frame belongs into the pack, or into `renewed.rs`.)
//!
//! Which registers those are, the pack's maker chooses. A program here says which it was written for ([`Wants`]); that is compared with the plan of the
//! pipeline it stands in for before it is made, and with any other it is not made ([`fits`]). It is made on a thread of its own when the first list asks.
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
use windows::core::Interface;

use super::compiled::Name;
use super::desc::Stage;
use super::pipelines::{Made, PixelStandInOrder};
use super::plan::{Plan, Run, Source};
use crate::d3d::err;

/// Keeps on-demand stand-in shader compile threads behind live frame work on low-core CPUs.
pub(super) fn background_compile() {
    crate::system::cores::prefer_slow();
    // SAFETY: plain priority call on the worker thread itself.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
}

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

    /// Whether compiled bytecode was included in this build (empty placeholders wait for compilation).
    pub(super) fn has_program(&self) -> bool {
        !self.program.is_empty()
    }

    fn refuse(&self, why: &str) {
        self.there.store(false, Release);
        if !self.refused.swap(true, Relaxed) {
            tracing::warn!("{}: without our program: {why}", self.what);
        }
    }

    fn ready(&'static self, device: &ID3D12Device, made: &Made) -> Option<Arc<Ready>> {
        if self.program.is_empty() {
            self.refuse("not compiled yet");
            return None;
        }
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
        if let Err(e) = std::thread::Builder::new().name("a program of ours".into()).spawn(move || {
            background_compile();
            make(order);
        }) {
            self.refuse(&format!("no thread to make it: {e}"));
        }
        None
    }

    /// Compiles our program synchronously on the caller's thread (for background `AHEAD` prepare workers,
    /// avoiding any live-frame thread spawn or driver compile hitch during play).
    pub(super) fn prewarm(&'static self, device: &ID3D12Device, made: &Made) {
        if self.program.is_empty() {
            self.refuse("not compiled yet");
            return;
        }
        let Some(signature) = made.signature.as_ref() else { return };
        let at = signature.as_raw() as usize;
        {
            let mut twin = self.twin.lock().unwrap_or_else(PoisonError::into_inner);
            match &twin.now {
                Twin::Made(of, _) if of.as_raw() as usize == at => return,
                Twin::Not(of) if *of == at => return,
                _ => {}
            }
            self.there.store(false, Release);
            let prev = std::mem::replace(&mut twin.now, Twin::Not(at));
            if let Twin::Made(of, ready) = prev {
                twin.retired.push((of, ready));
            }
            if let Err(why) = fits(&made.plan, &self.wants) {
                self.refuse(&why);
                return;
            }
        }
        make(Order(self, device.clone(), signature.clone()));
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
            let at = signature.as_raw() as usize;
            let mut twin = of.twin.lock().unwrap_or_else(PoisonError::into_inner);
            if matches!(twin.now, Twin::Not(expected) if expected == at) {
                twin.now = Twin::Made(signature, ready);
                of.there.store(true, Release);
                tracing::info!("{}: our program is there", of.what);
            } else {
                twin.retired.push((signature, ready));
            }
        }
        Err(why) => of.refuse(&why),
    }
}

/// What a pixel-shader graphics stand-in expects of the `Stage::Pixel` stage in a graphics pipeline's plan.
#[derive(Debug, PartialEq)]
pub(super) struct PixelWants {
    pub(super) constants: &'static [Place],
    pub(super) raw: &'static [Place],
    pub(super) read: &'static [Place],
    pub(super) written: &'static [Place],
    pub(super) shifts: u32,
    pub(super) table_0: Option<u32>,
    pub(super) table_1: Option<u32>,
    pub(super) zero: Option<u32>,
    pub(super) system: bool,
    pub(super) static_samplers: usize,
}

/// Whether the `Stage::Pixel` stage of a graphics pipeline's `plan` gives a pixel stand-in every register it was written for.
pub(super) fn fits_pixel(plan: &Plan, wants: &PixelWants) -> Result<(), String> {
    let stage = plan.stages.iter().find(|s| s.stage == Stage::Pixel).ok_or_else(|| "it has no pixel stage".to_owned())?;
    let views = |runs: &[Run]| -> Vec<Place> { runs.iter().flat_map(|run| &run.views).map(|(_, view)| (view.slot, view.entry)).collect() };
    let same = |what: &str, are: Vec<Place>, wanted: &[Place]| if are == wanted { Ok(()) } else { Err(format!("{what} are {are:?}, not {wanted:?}")) };
    same("its constants", stage.cbvs.iter().map(|c| (c.slot, c.entry)).collect(), wants.constants)?;
    same("its raw buffers", stage.raw_srvs.iter().map(|s| (s.slot, s.entry)).collect(), wants.raw)?;
    same("what it reads", views(&stage.srvs), wants.read)?;
    same("what it writes", views(&stage.uavs), wants.written)?;
    if !stage.root_cbvs.is_empty() || !stage.root_srvs.is_empty() || !stage.root_uavs.is_empty() {
        return Err("it has root descriptors the pixel stand-in was not written for".into());
    }
    if !stage.structures.is_empty() || stage.pool.is_some() || !stage.samplers.is_empty() {
        return Err("it has structures or sampler tables the pixel stand-in was not written for".into());
    }
    if wants.system && plan.system.is_none() {
        return Err("it has no system table (t252..t255, space1)".into());
    }
    let word = |at: u32, is: &dyn Fn(&Source) -> bool| stage.words.as_ref().is_some_and(|words| words.from.iter().any(|(n, from)| *n == at && is(from)));
    if !word(wants.shifts, &|from| *from == Source::RawShifts) {
        return Err(format!("its word {} is not where its raw buffers begin", wants.shifts));
    }
    if wants.table_0.is_some_and(|at| !word(at, &|from| matches!(from, Source::Table { slot: 0, .. }))) {
        return Err("its table 0 is named by another word".into());
    }
    if wants.table_1.is_some_and(|at| !word(at, &|from| matches!(from, Source::Table { slot: 1, .. }))) {
        return Err("its table 1 is named by another word".into());
    }
    if wants.zero.is_some_and(|at| !word(at, &|from| *from == Source::Zero)) {
        return Err("its zero word is named by another word".into());
    }
    Ok(())
}

/// Ready pixel-shader stand-in state held alive by [`GraphicsStandIn`].
pub(super) struct GraphicsReady(Arc<Ready>);

type GraphicsKey = (Name, usize);

struct GraphicsHeld {
    /// Distinct graphics state variants (RT formats, depth/stencil, blend) keyed by `(Made::name, signature_ptr)`.
    twins: Vec<(GraphicsKey, Twin)>,
    retired: Vec<(ID3D12RootSignature, Arc<Ready>)>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for GraphicsHeld {}

struct GraphicsOrder(&'static GraphicsStandIn, GraphicsKey, ID3D12Device, ID3D12RootSignature, PixelStandInOrder);
// SAFETY: all fields are free-threaded D3D12 objects or plain owned data.
unsafe impl Send for GraphicsOrder {}

/// Pixel-shader stand-in for a graphics pipeline: inherits the stock pipeline's root signature, first stage (`VS`/`MS`),
/// `rectangles` geometry stage, render targets, depth-stencil, blend, rasterizer, and sample state, compiling on a background
/// thread while the stock pipeline continues to draw without stalling.
pub(super) struct GraphicsStandIn {
    what: &'static str,
    program: &'static [u8],
    wants: PixelWants,
    held: Mutex<GraphicsHeld>,
    there: AtomicBool,
    refused: AtomicBool,
}

impl GraphicsStandIn {
    pub(super) const fn new(what: &'static str, program: &'static [u8], wants: PixelWants) -> GraphicsStandIn {
        GraphicsStandIn {
            what,
            program,
            wants,
            held: Mutex::new(GraphicsHeld { twins: Vec::new(), retired: Vec::new() }),
            there: AtomicBool::new(false),
            refused: AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    pub(super) fn is_there(&self) -> bool {
        self.there.load(Acquire)
    }

    pub(super) fn has_program(&self) -> bool {
        !self.program.is_empty()
    }

    fn refuse(&self, why: &str) {
        if !self.refused.swap(true, Relaxed) {
            tracing::warn!("{}: without our program: {why}", self.what);
        }
    }

    /// Returns the compiled stand-in state for `made` if ready; starts background compilation on first sight and returns `None`
    /// without stalling until the background thread finishes.
    pub(super) fn ready(&'static self, device: &ID3D12Device, made: &Made) -> Option<GraphicsReady> {
        if self.program.is_empty() {
            self.refuse("not compiled yet");
            return None;
        }
        let signature = made.signature.as_ref()?;
        let key: GraphicsKey = (made.name(), signature.as_raw() as usize);
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, twin)) = held.twins.iter().find(|(k, _)| *k == key) {
            return match twin {
                Twin::Made(_, ready) => Some(GraphicsReady(Arc::clone(ready))),
                Twin::Not(_) | Twin::No => None,
            };
        }
        held.twins.push((key, Twin::Not(key.1)));
        drop(held);
        if let Err(why) = fits_pixel(&made.plan, &self.wants) {
            self.refuse(&why);
            return None;
        }
        let order = match made.pixel_stand_in_order(self.program, self.wants.static_samplers) {
            Ok(order) => order,
            Err(why) => {
                self.refuse(&why);
                return None;
            }
        };
        let work = GraphicsOrder(self, key, device.clone(), signature.clone(), order);
        if let Err(e) = std::thread::Builder::new().name("a pixel program of ours".into()).spawn(move || {
            background_compile();
            make_graphics(work);
        }) {
            self.refuse(&format!("no thread to make it: {e}"));
        }
        None
    }

    /// Sets `ready` in `list`, serializing the first `SetPipelineState` across recording threads (as `Made::set`).
    ///
    /// # Safety
    /// `list` is open with the matching graphics root signature bound.
    pub(super) unsafe fn set_ready(&self, ready: &GraphicsReady, list: &ID3D12GraphicsCommandList) {
        // SAFETY: caller's contract.
        unsafe { self.set_ready_first_in(ready, list, || list) };
    }

    /// As [`Self::set_ready`], for a scribed command list: runs the first `SetPipelineState` synchronously on the real
    /// list returned by `itself` so no second thread can race NVIDIA's lazy PSO finalization (`Made::set_first_in`).
    ///
    /// # Safety
    /// `list` and `itself()` are open with the matching graphics root signature bound.
    pub(super) unsafe fn set_ready_first_in<'a>(&self, ready: &GraphicsReady, list: &'a ID3D12GraphicsCommandList, itself: impl FnOnce() -> &'a ID3D12GraphicsCommandList) {
        let mut first = false;
        ready.0.used.get_or_init(|| {
            first = true;
            // SAFETY: caller's contract; `ready.0` stays alive in `self.held`.
            unsafe { itself().SetPipelineState(&ready.0.state) };
        });
        if !first {
            // SAFETY: as above.
            unsafe { list.SetPipelineState(&ready.0.state) };
        }
    }
}

fn make_graphics(work: GraphicsOrder) {
    let GraphicsOrder(of, key, device, signature, order) = work;
    match order.make(&device) {
        Ok(state) => {
            let ready = Arc::new(Ready { state, used: OnceLock::new() });
            let mut held = of.held.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((_, twin)) = held.twins.iter_mut().find(|(k, _)| *k == key) {
                let prev = std::mem::replace(twin, Twin::Made(signature, ready));
                if let Twin::Made(old_sig, old_ready) = prev {
                    held.retired.push((old_sig, old_ready));
                }
            } else {
                held.twins.push((key, Twin::Made(signature, ready)));
            }
            of.there.store(true, Release);
            tracing::info!("{}: our pixel program is there", of.what);
        }
        Err(why) => of.refuse(&why),
    }
}
#[cfg(test)]
mod tests {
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

    #[test]
    fn empty_placeholder_reports_no_program() {
        let empty = StandIn::new("empty", &[], WANTS);
        let full = StandIn::new("full", b"DXBC", WANTS);
        assert!(!empty.has_program() && full.has_program());
    }

    #[test]
    fn pixel_stand_in_checks_pixel_stage_and_system_table() {
        let mut p = plan();
        let vs = StagePlan { stage: Stage::Vertex, ..p.stages[0].clone() };
        let mut ps = p.stages[0].clone();
        ps.stage = Stage::Pixel;
        ps.words = Some(Words {
            at: WordsAt::Constants { param: 0 },
            count: 20,
            from: vec![
                (8, Source::Table { slot: 0, packed: true }),
                (9, Source::Table { slot: 1, packed: true }),
                (15, Source::Zero),
                (16, Source::RawShifts),
            ],
        });
        p.stages = vec![vs, ps];
        p.system = Some(10);
        let wants = PixelWants {
            constants: WANTS.constants,
            raw: WANTS.raw,
            read: WANTS.read,
            written: WANTS.written,
            shifts: 16,
            table_0: Some(8),
            table_1: Some(9),
            zero: Some(15),
            system: true,
            static_samplers: 5,
        };
        assert_eq!(fits_pixel(&p, &wants), Ok(()));
        let mut no_sys = p.clone();
        no_sys.system = None;
        assert!(fits_pixel(&no_sys, &wants).is_err());
        let mut wrong_zero = p.clone();
        wrong_zero.stages[1].words.as_mut().unwrap().from[2].0 = 14;
        assert!(fits_pixel(&wrong_zero, &wants).is_err());
        let mut no_ps = p.clone();
        no_ps.stages.pop();
        assert!(fits_pixel(&no_ps, &wants).is_err());
        let empty = GraphicsStandIn::new("empty", &[], wants);
        assert!(!empty.has_program() && !empty.is_there());
    }
}
