//! Culls unculled prop shadow batches per sun cascade by running the title's own `CS_Prop_BatchCull` in place of `CS_Prop_BatchNoCull`.
//!
//! In the sun's batch-cull compute list the engine dispatches `CS_Prop_BatchCull` (`17af15c4015cb4b6`) and then `CS_Prop_BatchNoCull`
//! (`fdd56d97a806bcca`) into the same indirect-draw and draw-count buffers (`u1.1`, `u1.3`), reading the same scene-record buffer (`t0.86`).
//! `CS_Prop_BatchNoCull` skips all per-cascade tests: cascade OBB overlap, nearer-cascade deduplication, cascade 2/3 projected-area floor,
//! per-cascade frustum planes, and extruded shadow-ray camera frustum/Hi-Z culling. In saved frames those unculled batches leave 0 clipped
//! triangles in ~85% of groups (up to 39% of all sun-shadow triangles in dense scenes).
//!
//! Behind `XIAOHU_NATIVE_SUN_PROP_CULL=1` (`sun_prop_cull`, off by default, live-toggleable via `PC_PARTS`), this module captures the ready
//! `CS_Prop_BatchCull` pipeline and its two extra read-only inputs (`b1.5`, `r0.16`) when it runs for a sun multi-cascade view, verifies plan
//! compatibility, identical output buffers, matching sun/main views, and finite positive local bounds (`template+8..48`) for every unique job
//! in the following `CS_Prop_BatchNoCull` dispatch, and swaps the pipeline for that dispatch alone. Any mismatch falls back untouched.
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::desc::Stage;
use super::files;
use super::pipelines::Made;
use super::plan::{Plan, Source, StagePlan};
use crate::engine::parts::SUN_PROP_CULL;

/// `CS_Prop_BatchCull`: full per-cascade + extruded shadow-ray frustum/Hi-Z prop culler.
pub(super) const PROP_CULL: u64 = 0x17af_15c4_015c_b4b6;
/// `CS_Prop_BatchNoCull`: unculled prop emitter into the same sun-cascade output buffers.
pub(super) const PROP_NO_CULL: u64 = 0xfdd5_6d97_a806_bcca;
/// `CS_Tree_BatchCull_ImposterOnly`: often sits between `PROP_CULL` and `PROP_NO_CULL` in the sun batch-cull list.
const TREE_IMPOSTER_CULL: u64 = 0x89d0_8e56_1897_d4e5;

/// Table bindings shared by `PROP_CULL` and `PROP_NO_CULL`.
pub(super) const RECORDS: (u8, u32) = (0, 86);
pub(super) const JOBS: (u8, u32) = (1, 0);
pub(super) const OUT_ARGS: (u8, u32) = (1, 1);
pub(super) const OUT_COUNTS: (u8, u32) = (1, 3);

/// The two read-only bindings `PROP_CULL` adds beyond `PROP_NO_CULL` (`cb128s1` and `t128s1`).
pub(super) const CBV: (u8, u32) = (1, 5);
pub(super) const RAW: (u8, u32) = (0, 16);

/// Offsets inside the view record (`t0.86`) read by `CS_Prop_BatchCull`.
const VIEW_FLAGS: u64 = 276;
const VIEW_SCALE: u64 = 280;
const VIEW_CASCADES: u64 = 388;
const VIEW_MIN_BYTES: u64 = 392;
const MAIN_VIEW_MIN_BYTES: u64 = 284;

/// Offsets inside the job header (`job+0..12`) and template bounds (`template+8..48`).
const JOB_HEADER_BYTES: u64 = 12;
const TEMPLATE_BOUNDS_OFFSET: u64 = 8;
const TEMPLATE_BOUNDS_BYTES: u64 = 40;
const TEMPLATE_MIN_BYTES: u64 = TEMPLATE_BOUNDS_OFFSET + TEMPLATE_BOUNDS_BYTES;

/// View flag bits in `view+276` (`v243.w` in `CS_Prop_BatchCull`):
/// - bit 1 (`2`): sun multi-cascade path (blocks `1510..2560`).
/// - bit 7 (`128`): extruded shadow-ray camera frustum/Hi-Z check against `job+4` (`main_view`).
const SUN_VIEW_BIT: u32 = 2;
const EXTRUDED_HIZ_BIT: u32 = 128;

/// Upper bound on threadgroups per `PROP_NO_CULL` dispatch we validate on the CPU (observed sun dispatches are ~60–100 groups).
const MAX_GROUPS: u32 = 2048;
/// Number of `u32` job offsets read per `ReadProcessMemory` chunk.
const JOB_CHUNK: usize = 256;

static SWAPPED: AtomicU64 = AtomicU64::new(0);
static SWAPPED_GROUPS: AtomicU64 = AtomicU64::new(0);
static HELD: AtomicU64 = AtomicU64::new(0);
static HELD_GROUPS: AtomicU64 = AtomicU64::new(0);
static SKIP_PLAN: AtomicU64 = AtomicU64::new(0);
static SKIP_BIND: AtomicU64 = AtomicU64::new(0);
static SKIP_VIEW: AtomicU64 = AtomicU64::new(0);
static SKIP_BOUNDS: AtomicU64 = AtomicU64::new(0);

/// Live switch state for one dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    /// Switch is off and not participating in `PC_PARTS`.
    Off,
    /// Participating in `PC_PARTS`, currently held off for this turn.
    Held,
    /// Active: capture sun `PROP_CULL` state and swap eligible `PROP_NO_CULL` dispatches.
    Active,
}

/// Captured state from a sun-cascade `CS_Prop_BatchCull` dispatch in the same command list.
#[derive(Clone)]
pub(super) struct SunPropCull {
    pub(super) made: Arc<Made>,
    pub(super) sun: SunView,
    pub(super) outputs: [u64; 2],
    pub(super) cbv: (u64, u64),
    pub(super) raw: (u64, u64),
}

/// One-dispatch table fallback for `b1.5` and/or `r0.16` when `PROP_NO_CULL`'s layout omits either entry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Override {
    /// `(table_index, engine_record, aligned_256_gpu_va)` for `b1.5`.
    pub(super) cbv: Option<(usize, u64, u64)>,
    /// `(table_index, engine_record, gpu_va)` for `r0.16`.
    pub(super) raw: Option<(usize, u64, u64)>,
}

impl Override {
    #[inline]
    pub(super) fn any(self) -> bool {
        self.cbv.is_some() || self.raw.is_some()
    }

    #[inline]
    pub(super) fn cell(self, table_index: usize, entry: u32) -> Option<(u64, u64)> {
        if entry == CBV.1
            && let Some((ti, record, va)) = self.cbv
            && ti == table_index
        {
            return Some((record, va));
        }
        if entry == RAW.1
            && let Some((ti, record, va)) = self.raw
            && ti == table_index
        {
            return Some((record, va));
        }
        None
    }

    #[inline]
    pub(super) fn va(self, table_index: usize, entry: u32) -> Option<u64> {
        self.cell(table_index, entry).map(|(_, va)| va)
    }
}

/// Decoded sun-cascade view header from `CS_Prop_BatchCull`'s first job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SunView {
    pub(super) view: u32,
    pub(super) main_view: u32,
    pub(super) flags: u32,
}

/// Why a candidate `PROP_NO_CULL` dispatch was left untouched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Skip {
    View,
    Bounds,
}

#[inline]
pub(super) fn state() -> State {
    if SUN_PROP_CULL.on() {
        State::Active
    } else if SUN_PROP_CULL.is_in_place() {
        State::Held
    } else {
        State::Off
    }
}

#[inline]
pub(super) fn is_on() -> bool {
    SUN_PROP_CULL.on()
}

/// Whether `hash` may appear in the sun batch-cull sequence without clearing captured `PROP_CULL` state.
#[inline]
pub(super) fn keeps_state(hash: u64) -> bool {
    matches!(hash, PROP_CULL | TREE_IMPOSTER_CULL | PROP_NO_CULL)
}

#[inline]
pub(super) fn note_swapped(groups: u32) {
    SWAPPED.fetch_add(1, Relaxed);
    SWAPPED_GROUPS.fetch_add(u64::from(groups), Relaxed);
}

#[inline]
pub(super) fn note_held(groups: u32) {
    HELD.fetch_add(1, Relaxed);
    HELD_GROUPS.fetch_add(u64::from(groups), Relaxed);
}

#[inline]
pub(super) fn skip_plan() {
    SKIP_PLAN.fetch_add(1, Relaxed);
}

#[inline]
pub(super) fn skip_bind() {
    SKIP_BIND.fetch_add(1, Relaxed);
}

#[inline]
pub(super) fn skip_reason(why: Skip) {
    match why {
        Skip::View => SKIP_VIEW.fetch_add(1, Relaxed),
        Skip::Bounds => SKIP_BOUNDS.fetch_add(1, Relaxed),
    };
}

fn plain_compute_stage(plan: &Plan) -> Option<&StagePlan> {
    if !plan.slot_entries.is_empty() || plan.stages.len() != 1 {
        return None;
    }
    let stage = &plan.stages[0];
    if stage.stage != Stage::Compute
        || !stage.root_cbvs.is_empty()
        || !stage.root_srvs.is_empty()
        || !stage.root_uavs.is_empty()
        || !stage.structures.is_empty()
        || stage.pool.is_some()
        || !stage.samplers.is_empty()
        || !stage.halves.is_empty()
    {
        return None;
    }
    Some(stage)
}

fn has_view(runs: &[super::plan::Run], target: (u8, u32)) -> bool {
    runs.iter().flat_map(|r| &r.views).any(|(_, v)| (v.slot, v.entry) == target)
}

fn same_views(a: &[super::plan::Run], b: &[super::plan::Run]) -> bool {
    let mut va: Vec<(u8, u32, u8)> = a.iter().flat_map(|r| &r.views).map(|(_, v)| (v.slot, v.entry, v.shape)).collect();
    let mut vb: Vec<(u8, u32, u8)> = b.iter().flat_map(|r| &r.views).map(|(_, v)| (v.slot, v.entry, v.shape)).collect();
    va.sort_unstable();
    vb.sort_unstable();
    va == vb
}

/// Checks that `cull` has the exact compute binding shape expected of `CS_Prop_BatchCull`.
pub(super) fn cull_plan_valid(cull: &Plan) -> bool {
    let Some(s) = plain_compute_stage(cull) else { return false };
    if s.cbvs.len() != 1 || (s.cbvs[0].slot, s.cbvs[0].entry) != CBV {
        return false;
    }
    if s.raw_srvs.len() != 1 || (s.raw_srvs[0].slot, s.raw_srvs[0].entry) != RAW {
        return false;
    }
    if !has_view(&s.srvs, RECORDS) || !has_view(&s.srvs, JOBS) || !has_view(&s.uavs, OUT_ARGS) || !has_view(&s.uavs, OUT_COUNTS) {
        return false;
    }
    s.words.as_ref().is_none_or(|w| w.from.iter().all(|(_, src)| !matches!(src, Source::Other(_) | Source::Address { .. })))
}

/// Checks that `nocull` binds the same SRVs, UAVs, root constants, and tables as `cull`, differing at most by `cull`'s `b1.5` and `r0.16`.
pub(super) fn compatible_plans(cull: &Plan, nocull: &Plan) -> bool {
    if !cull_plan_valid(cull) {
        return false;
    }
    let Some(cs) = plain_compute_stage(cull) else { return false };
    let Some(ns) = plain_compute_stage(nocull) else { return false };
    if !ns.cbvs.iter().all(|v| (v.slot, v.entry) == CBV) || !ns.raw_srvs.iter().all(|v| (v.slot, v.entry) == RAW) {
        return false;
    }
    if !same_views(&cs.srvs, &ns.srvs) || !same_views(&cs.uavs, &ns.uavs) {
        return false;
    }
    if let Some(cw) = &cs.words {
        let Some(nw) = &ns.words else { return false };
        for &(_, src) in &cw.from {
            match src {
                Source::Constant { slot, dword } => {
                    if !nw.from.iter().any(|&(_, n)| n == Source::Constant { slot, dword }) {
                        return false;
                    }
                }
                Source::Table { slot, .. } => {
                    if !nw.from.iter().any(|&(_, n)| matches!(n, Source::Table { slot: ns_slot, .. } if ns_slot == slot)) {
                        return false;
                    }
                }
                Source::Zero | Source::RawShifts | Source::FirstGroupX | Source::Frames => {}
                _ => return false,
            }
        }
    }
    true
}

fn read_u32(read: &impl Fn(u64, &mut [u8]) -> bool, at: u64) -> Option<u32> {
    let mut b = [0u8; 4];
    read(at, &mut b).then(|| u32::from_le_bytes(b))
}

fn in_bounds(len: u64, offset: u32, need: u64) -> Option<u64> {
    let off = u64::from(offset);
    off.checked_add(need).filter(|&end| end <= len).map(|_| off)
}

fn valid_bounds(bytes: &[u8; TEMPLATE_BOUNDS_BYTES as usize]) -> bool {
    let f = |i: usize| f32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
    let sphere_center = [f(0), f(4), f(8)];
    let sphere_r = f(12);
    let aabb_min = [f(16), f(20), f(24)];
    let aabb_max = [f(28), f(32), f(36)];
    if !sphere_r.is_finite() || sphere_r <= 0.0 || !sphere_center.iter().all(|v| v.is_finite()) {
        return false;
    }
    let mut any_positive = false;
    for k in 0..3 {
        let (lo, hi) = (aabb_min[k], aabb_max[k]);
        if !lo.is_finite() || !hi.is_finite() || lo > hi {
            return false;
        }
        any_positive |= hi > lo;
    }
    any_positive
}

fn inspect_cull_view_with(jobs: u64, records: u64, records_len: u64, read: impl Fn(u64, &mut [u8]) -> bool) -> Option<SunView> {
    let job_off = read_u32(&read, jobs)?;
    let job_rel = in_bounds(records_len, job_off, JOB_HEADER_BYTES)?;
    let job_at = records.checked_add(job_rel)?;
    let mut header = [0u8; 8];
    if !read(job_at, &mut header) {
        return None;
    }
    let view = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    let main_view = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);

    let view_rel = in_bounds(records_len, view, VIEW_MIN_BYTES)?;
    let view_at = records.checked_add(view_rel)?;
    let mut view_words = [0u8; 8];
    if !read(view_at.checked_add(VIEW_FLAGS)?, &mut view_words) {
        return None;
    }
    let flags = u32::from_le_bytes([view_words[0], view_words[1], view_words[2], view_words[3]]);
    let scale = f32::from_le_bytes([view_words[4], view_words[5], view_words[6], view_words[7]]);
    let cascades = read_u32(&read, view_at.checked_add(VIEW_CASCADES)?)?;
    // `flags & 2` selects the sun multi-cascade path in `CS_Prop_BatchCull`; main-camera views do not set it.
    if (flags & SUN_VIEW_BIT) == 0 || !scale.is_finite() || scale <= 0.0 || scale >= 1000.0 || !(1..=4).contains(&cascades) {
        return None;
    }
    if (flags & EXTRUDED_HIZ_BIT) != 0 {
        let main_rel = in_bounds(records_len, main_view, MAIN_VIEW_MIN_BYTES)?;
        let main_at = records.checked_add(main_rel)?;
        let _ = read_u32(&read, main_at.checked_add(VIEW_FLAGS)?)?;
    }
    Some(SunView { view, main_view, flags })
}

/// Inspects `CS_Prop_BatchCull`'s first job to confirm it is a sun multi-cascade view.
pub(super) fn inspect_cull_view(jobs: u64, records: u64, records_len: u64) -> Option<SunView> {
    inspect_cull_view_with(jobs, records, records_len, files::copied)
}

fn validate_nocull_jobs_with(
    jobs: u64,
    records: u64,
    records_len: u64,
    groups_x: u32,
    sun: SunView,
    read: impl Fn(u64, &mut [u8]) -> bool,
) -> Result<(), Skip> {
    if groups_x == 0 || groups_x > MAX_GROUPS {
        return Err(Skip::View);
    }
    let check_main = (sun.flags & EXTRUDED_HIZ_BIT) != 0;
    let mut buf = [0u8; JOB_CHUNK * 4];
    let mut last_job: Option<u32> = None;
    let mut last_tpl: Option<u32> = None;
    let mut done = 0usize;
    let total = groups_x as usize;
    while done < total {
        let chunk = (total - done).min(JOB_CHUNK);
        let bytes = chunk * 4;
        let Some(at) = jobs.checked_add((done * 4) as u64) else { return Err(Skip::View) };
        if !read(at, &mut buf[..bytes]) {
            return Err(Skip::View);
        }
        for w in buf[..bytes].chunks_exact(4) {
            let job_off = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
            if last_job == Some(job_off) {
                continue;
            }
            last_job = Some(job_off);
            let Some(job_rel) = in_bounds(records_len, job_off, JOB_HEADER_BYTES) else { return Err(Skip::View) };
            let Some(job_at) = records.checked_add(job_rel) else { return Err(Skip::View) };
            let mut header = [0u8; JOB_HEADER_BYTES as usize];
            if !read(job_at, &mut header) {
                return Err(Skip::View);
            }
            let view = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
            let main_view = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
            let tpl_off = u32::from_le_bytes([header[8], header[9], header[10], header[11]]);
            if view != sun.view || (check_main && main_view != sun.main_view) {
                return Err(Skip::View);
            }
            if last_tpl == Some(tpl_off) {
                continue;
            }
            last_tpl = Some(tpl_off);
            let Some(tpl_rel) = in_bounds(records_len, tpl_off, TEMPLATE_MIN_BYTES) else { return Err(Skip::Bounds) };
            let Some(bounds_at) = records.checked_add(tpl_rel).and_then(|p| p.checked_add(TEMPLATE_BOUNDS_OFFSET)) else { return Err(Skip::Bounds) };
            let mut bounds = [0u8; TEMPLATE_BOUNDS_BYTES as usize];
            if !read(bounds_at, &mut bounds) || !valid_bounds(&bounds) {
                return Err(Skip::Bounds);
            }
        }
        done += chunk;
    }
    Ok(())
}

/// Validates every unique job in a candidate `CS_Prop_BatchNoCull` dispatch against the captured sun view and finite positive bounds.
pub(super) fn validate_nocull_jobs(jobs: u64, records: u64, records_len: u64, groups_x: u32, sun: SunView) -> Result<(), Skip> {
    validate_nocull_jobs_with(jobs, records, records_len, groups_x, sun, files::copied)
}

fn said(swapped: u64, swapped_groups: u64, held: u64, held_groups: u64, skips: [u64; 4], on: bool) -> String {
    let mode = if on { "sun_prop_cull: active" } else { "held off just now" };
    format!(
        "the sun's prop culling: {swapped} BatchNoCull dispatches ({swapped_groups} groups) culled via BatchCull since the last line, \
         {held} held off ({held_groups} groups), skipped [plan={} bind={} view={} bounds={}] ({mode})",
        skips[0], skips[1], skips[2], skips[3],
    )
}

/// Periodic summary line for the log when `sun_prop_cull` is in place.
pub(super) fn line() -> Option<String> {
    if !SUN_PROP_CULL.is_in_place() {
        return None;
    }
    let swapped = SWAPPED.swap(0, Relaxed);
    let swapped_groups = SWAPPED_GROUPS.swap(0, Relaxed);
    let held = HELD.swap(0, Relaxed);
    let held_groups = HELD_GROUPS.swap(0, Relaxed);
    let skips = [
        SKIP_PLAN.swap(0, Relaxed),
        SKIP_BIND.swap(0, Relaxed),
        SKIP_VIEW.swap(0, Relaxed),
        SKIP_BOUNDS.swap(0, Relaxed),
    ];
    Some(said(swapped, swapped_groups, held, held_groups, skips, SUN_PROP_CULL.on()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::plan::{Run, SlotIndex, TableCbv, TableRawSrv, TableView, Words, WordsAt};

    fn run(param: u32, views: &[(u8, u32, u8)]) -> Run {
        Run {
            param,
            count: views.len() as u32,
            views: views
                .iter()
                .enumerate()
                .map(|(i, &(slot, entry, shape))| (i as u32, TableView { shift_index: i as u8, slot, entry, shape }))
                .collect(),
            is_half: vec![false; views.len()],
        }
    }

    fn base_plan(with_extra: bool) -> Plan {
        let stage = StagePlan {
            stage: Stage::Compute,
            words: Some(Words {
                at: WordsAt::Constants { param: 0 },
                count: 11,
                from: vec![
                    (5, Source::Constant { slot: 1, dword: 2 }),
                    (6, Source::Constant { slot: 2, dword: 0 }),
                    (9, Source::FirstGroupX),
                    (10, Source::RawShifts),
                ],
            }),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            root_cbvs: Vec::new(),
            cbvs: if with_extra { vec![TableCbv { slot: CBV.0, entry: CBV.1, param: 1 }] } else { Vec::new() },
            raw_srvs: if with_extra { vec![TableRawSrv { shift_index: 0, slot: RAW.0, entry: RAW.1, max_bytes: 24, param: 2 }] } else { Vec::new() },
            structures: Vec::new(),
            pool: None,
            srvs: vec![run(3, &[(RECORDS.0, RECORDS.1, 11), (JOBS.0, JOBS.1, 11)])],
            uavs: vec![run(4, &[(1, 2, 11), (0, 185, 11), (OUT_ARGS.0, OUT_ARGS.1, 11), (OUT_COUNTS.0, OUT_COUNTS.1, 11)])],
            samplers: Vec::new(),
            halves: Vec::new(),
            half_ranges: Vec::new(),
            halves_index: Default::default(),
        };
        Plan {
            slot_entries: Vec::new(),
            slot_ranges: Vec::new(),
            slot_index: SlotIndex::new(&[]),
            system: Some(5),
            heap_views: Some(6),
            stages: vec![stage],
            dwords: 20,
        }
    }

    fn write_u32(mem: &mut [u8], at: usize, v: u32) {
        mem[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn write_f32(mem: &mut [u8], at: usize, v: f32) {
        mem[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn write_bounds(mem: &mut [u8], tpl: usize, center: [f32; 3], r: f32, lo: [f32; 3], hi: [f32; 3]) {
        for (i, &v) in center.iter().chain([&r]).chain(&lo).chain(&hi).enumerate() {
            write_f32(mem, tpl + 8 + i * 4, v);
        }
    }

    fn make_reader<'a>(jobs_base: u64, jobs: &'a [u32], rec_base: u64, rec: &'a [u8]) -> impl Fn(u64, &mut [u8]) -> bool + 'a {
        move |addr, dst| {
            let jobs_bytes = (jobs.len() * 4) as u64;
            if addr >= jobs_base && addr + dst.len() as u64 <= jobs_base + jobs_bytes {
                let off = (addr - jobs_base) as usize;
                for (i, b) in dst.iter_mut().enumerate() {
                    let word = jobs[(off + i) / 4].to_le_bytes();
                    *b = word[(off + i) % 4];
                }
                return true;
            }
            if addr >= rec_base && addr + dst.len() as u64 <= rec_base + rec.len() as u64 {
                let off = (addr - rec_base) as usize;
                dst.copy_from_slice(&rec[off..off + dst.len()]);
                return true;
            }
            false
        }
    }

    #[test]
    fn plan_compatibility_accepts_matching_and_rejects_mismatched_bindings() {
        let cull = base_plan(true);
        let nocull = base_plan(false);
        assert!(cull_plan_valid(&cull));
        assert!(compatible_plans(&cull, &nocull));
        assert!(!cull_plan_valid(&nocull));

        // Extra UAV in nocull must be rejected.
        let mut bad_uav = base_plan(false);
        bad_uav.stages[0].uavs[0].views.push((4, TableView { shift_index: 4, slot: 1, entry: 9, shape: 11 }));
        assert!(!compatible_plans(&cull, &bad_uav));

        // Missing root constant dword in nocull must be rejected.
        let mut bad_const = base_plan(false);
        bad_const.stages[0].words.as_mut().unwrap().from.remove(0);
        assert!(!compatible_plans(&cull, &bad_const));

        // Non-empty slot_entries must be rejected.
        let mut bad_slots = base_plan(true);
        bad_slots.slot_entries.push((0, 1));
        assert!(!cull_plan_valid(&bad_slots));
    }

    #[test]
    fn inspect_cull_view_distinguishes_sun_cascades_from_main_camera() {
        let (jobs_base, rec_base) = (0x1000, 0x20_0000);
        let mut rec = vec![0u8; 4096];
        let (job, view, main_view) = (0x100usize, 0x400usize, 0x800usize);
        write_u32(&mut rec, job, view as u32);
        write_u32(&mut rec, job + 4, main_view as u32);
        write_u32(&mut rec, view + VIEW_FLAGS as usize, SUN_VIEW_BIT | EXTRUDED_HIZ_BIT);
        write_f32(&mut rec, view + VIEW_SCALE as usize, 1.0);
        write_u32(&mut rec, view + VIEW_CASCADES as usize, 4);
        write_u32(&mut rec, main_view + VIEW_FLAGS as usize, 0x20);
        let jobs = [job as u32];

        let got = inspect_cull_view_with(jobs_base, rec_base, rec.len() as u64, make_reader(jobs_base, &jobs, rec_base, &rec));
        assert_eq!(got, Some(SunView { view: view as u32, main_view: main_view as u32, flags: SUN_VIEW_BIT | EXTRUDED_HIZ_BIT }));

        // Main-camera view lacks SUN_VIEW_BIT -> rejected.
        write_u32(&mut rec, view + VIEW_FLAGS as usize, 0x20);
        assert_eq!(inspect_cull_view_with(jobs_base, rec_base, rec.len() as u64, make_reader(jobs_base, &jobs, rec_base, &rec)), None);

        // Zero cascades -> rejected.
        write_u32(&mut rec, view + VIEW_FLAGS as usize, SUN_VIEW_BIT);
        write_u32(&mut rec, view + VIEW_CASCADES as usize, 0);
        assert_eq!(inspect_cull_view_with(jobs_base, rec_base, rec.len() as u64, make_reader(jobs_base, &jobs, rec_base, &rec)), None);
    }

    #[test]
    fn validate_nocull_jobs_checks_every_unique_job_view_and_bounds() {
        let (jobs_base, rec_base) = (0x2000, 0x30_0000);
        let mut rec = vec![0u8; 4096];
        let (view, main_view) = (0x400u32, 0x800u32);
        let (job0, job1, tpl0, tpl1) = (0x100usize, 0x140usize, 0x200usize, 0x260usize);
        write_u32(&mut rec, job0, view);
        write_u32(&mut rec, job0 + 4, main_view);
        write_u32(&mut rec, job0 + 8, tpl0 as u32);
        write_u32(&mut rec, job1, view);
        write_u32(&mut rec, job1 + 4, main_view);
        write_u32(&mut rec, job1 + 8, tpl1 as u32);
        // Solid prop + flat thin prop (zero on X, positive on Y/Z) both pass.
        write_bounds(&mut rec, tpl0, [0.0, 0.0, 1.0], 2.5, [-1.0, -1.0, 0.0], [1.0, 1.0, 2.0]);
        write_bounds(&mut rec, tpl1, [0.0, 0.0, 0.0], 0.5, [0.0, -0.5, -0.5], [0.0, 0.5, 0.5]);

        let sun_hiz = SunView { view, main_view, flags: SUN_VIEW_BIT | EXTRUDED_HIZ_BIT };
        let sun_plain = SunView { view, main_view, flags: SUN_VIEW_BIT };
        let jobs = [job0 as u32, job0 as u32, job1 as u32];
        assert_eq!(validate_nocull_jobs_with(jobs_base, rec_base, rec.len() as u64, 3, sun_hiz, make_reader(jobs_base, &jobs, rec_base, &rec)), Ok(()));

        // Zeroed / degenerate bounds on second template -> Skip::Bounds.
        write_bounds(&mut rec, tpl1, [0.0; 3], 0.0, [0.0; 3], [0.0; 3]);
        assert_eq!(
            validate_nocull_jobs_with(jobs_base, rec_base, rec.len() as u64, 3, sun_hiz, make_reader(jobs_base, &jobs, rec_base, &rec)),
            Err(Skip::Bounds)
        );

        // NaN or inverted AABB -> Skip::Bounds.
        write_bounds(&mut rec, tpl1, [0.0; 3], 1.0, [1.0, 0.0, 0.0], [-1.0, 1.0, 1.0]);
        assert_eq!(
            validate_nocull_jobs_with(jobs_base, rec_base, rec.len() as u64, 3, sun_hiz, make_reader(jobs_base, &jobs, rec_base, &rec)),
            Err(Skip::Bounds)
        );

        // Mismatched main_view when EXTRUDED_HIZ_BIT is set -> Skip::View.
        write_bounds(&mut rec, tpl1, [0.0; 3], 1.0, [-1.0; 3], [1.0; 3]);
        write_u32(&mut rec, job1 + 4, main_view + 16);
        assert_eq!(
            validate_nocull_jobs_with(jobs_base, rec_base, rec.len() as u64, 3, sun_hiz, make_reader(jobs_base, &jobs, rec_base, &rec)),
            Err(Skip::View)
        );
        // When EXTRUDED_HIZ_BIT is clear, main_view is not read so it passes.
        assert_eq!(validate_nocull_jobs_with(jobs_base, rec_base, rec.len() as u64, 3, sun_plain, make_reader(jobs_base, &jobs, rec_base, &rec)), Ok(()));
    }

    #[test]
    fn override_and_log_line_behave_as_expected() {
        let ov = Override { cbv: Some((1, 0x1111, 0x2000)), raw: Some((0, 0x2222, 0x3004)) };
        assert!(ov.any());
        assert_eq!(ov.cell(1, CBV.1), Some((0x1111, 0x2000)));
        assert_eq!(ov.va(0, RAW.1), Some(0x3004));
        assert_eq!(ov.cell(0, CBV.1), None);
        assert_eq!(ov.cell(1, 0), None);
        assert!(!Override::default().any());

        let active = said(120, 9240, 0, 0, [0, 1, 2, 3], true);
        assert!(active.contains("120 BatchNoCull dispatches (9240 groups) culled via BatchCull"), "{active}");
        assert!(active.contains("skipped [plan=0 bind=1 view=2 bounds=3] (sun_prop_cull: active)"), "{active}");
        assert!(said(0, 0, 60, 4200, [0; 4], false).contains("60 held off (4200 groups)") && said(0, 0, 60, 4200, [0; 4], false).contains("held off just now"));
    }
}
