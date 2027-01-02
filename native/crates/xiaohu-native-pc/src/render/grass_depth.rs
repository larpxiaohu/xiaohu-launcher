//! Does the title ask the depth before it draws a plant of the ground, and can its own program be told to do so cleanly?
//!
//! * **`XIAOHU_NATIVE_GRASS_LOOK=1`** (off by itself, changes nothing): once every 64 frames inspects all `CS_Grass_BatchCull`
//!   (`9209777e8face9dd`) dispatches in that frame together with its same-list siblings `CS_Tree_BatchCull` (`55679a0547649d0b`) and
//!   `CS_Prop_BatchCull` (`17af15c4015cb4b6`), logging whether the view's depth-pyramid test ([`DEPTH`]) is on, the view offset,
//!   flags (`+276`), scale (`+280`), pyramid slots (`+924`, `+928`), and `r0.16[+8..+16]`.
//! * **`XIAOHU_NATIVE_GRASS_DEPTH=1`** (`grass_depth`, off by itself, live-toggleable via `PC_PARTS`): brackets single-queue
//!   (`Pipe::Compute`) `CS_Grass_BatchCull` dispatches with two tiny 1-thread GPU compute shaders (`shaders/grass_depth.hlsl`,
//!   compiled by `native/tools/grass-depth.ps1`) inside the same command list: `set` saves the view's original words and enables
//!   bit 5 (`DEPTH`) only for a main perspective view with frustum culling on and a verified non-zero pyramid slot (from the view
//!   itself, copied from a same-list sibling tree/prop main view, or injected from `CS_BatchCullBatchCSMeshlets` `t0.3` when
//!   `XIAOHU_NATIVE_GRASS_DEPTH_PYRAMID=924|928` is explicitly set); `restore` puts the original words back right after the dispatch.
//!   Never runs on `Pipe::Async` (no cross-queue race on `t0.86`) and never sets `DEPTH` without a valid pyramid slot.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;

use super::desc::Stage;
use super::recorder::estimate::compute_pso;
use super::files;
use super::plan::Plan;
use super::rays::own_buffer;
use crate::d3d::err;
use crate::engine::parts::GRASS_DEPTH;

const LOOK_SWITCH: &str = "XIAOHU_NATIVE_GRASS_LOOK";
const PYRAMID_SWITCH: &str = "XIAOHU_NATIVE_GRASS_DEPTH_PYRAMID";

/// `CS_Grass_BatchCull`.
pub(super) const CULLS: u64 = 0x9209_777e_8fac_e9dd;
/// Same-list sibling batch cullers that share `t0.86`, `b1.5`, and `r0.16` with `CS_Grass_BatchCull`.
pub(super) const TREE_CULL: u64 = 0x5567_9a05_4764_9d0b;
pub(super) const PROP_CULL: u64 = 0x17af_15c4_015c_b4b6;
/// `CS_BatchCullBatchCSMeshlets`: binds this frame's depth pyramid at `t0.3`.
pub(super) const BATCH_MESHLETS: u64 = 0x4fb4_1636_9fc5_0b6e;

/// Bindings shared by the batch cullers: table root parameter and entry.
pub(super) const JOBS: (u8, u32) = (1, 0);
pub(super) const RECORDS: (u8, u32) = (0, 86);
pub(super) const RECORDS_UAV: (u8, u32) = (0, 185);
pub(super) const RAW: (u8, u32) = (0, 16);
/// Depth pyramid SRV entry in `CS_BatchCullBatchCSMeshlets`.
pub(super) const PYRAMID_SRV: (u8, u32) = (0, 3);

/// Offsets inside the view record (`t0.86`) read by `CS_Grass_BatchCull`.
const JOB_MIN_BYTES: u64 = 12;
const ASKS: u64 = 276;
const SCALE: u64 = 280;
const PYRAMIDS: [u64; 2] = [924, 928];
const VIEW_MIN_BYTES: u64 = 932;
/// `r0.16` (`t128s1`) bytes read by the `+928` path (`+8..+20`).
const RAW_MIN_BYTES: u64 = 20;

/// View flag bit 5 in `view+276`: depth-pyramid test (`32`).
const DEPTH: u32 = 32;
/// The bits of a pyramid's word that name a descriptor heap slot.
const PLACE: u32 = 0x07FF_FFFF;
/// One diagnostic look every so many frames.
const EVERY: u64 = 64;
/// Minimum dispatch groups for a main-view batch (skips tiny secondary views for sibling preference and optional `t0.3` fallback).
pub(super) const MIN_MAIN_GROUPS: u32 = 32;

/// Ring buffer slots for saved `(active, view, asks, p924, p928)` records on the GPU (32 bytes each).
const RUNS: u32 = 64;
const EACH: u32 = 32;

const SET_CODE: &[u8] = include_bytes!("../../shaders/grass_depth_set.dxil");
const RESTORE_CODE: &[u8] = include_bytes!("../../shaders/grass_depth_restore.dxil");

/// Live switch state for one dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    Off,
    Held,
    Active,
}

/// Captured sibling (`CS_Tree_BatchCull` / `CS_Prop_BatchCull`) context from the same command list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Sibling {
    pub(super) jobs_va: u64,
    pub(super) records_addr: u64,
    pub(super) groups_x: u32,
}

/// GPU addresses and scratch slot passed from `record_set` to `record_restore` around one dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Bracket {
    slot_byte: u32,
    records_len: u32,
    jobs_va: u64,
    sib_va: u64,
    records_va: u64,
}

/// Next frame eligible for a `GRASS_LOOK` sample, and the frame currently being sampled (all dispatches in it).
static NEXT: AtomicU64 = AtomicU64::new(0);
static SAMPLED: AtomicU64 = AtomicU64::new(u64::MAX);
/// `GRASS_LOOK` grass counts: [on, off, no_view].
static LOOKS: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];
/// Last `GRASS_LOOK` grass view: [view_off, asks, scale_bits, p924_tex, p928_tex, groups_x].
static FOUND: [AtomicU32; 6] = [const { AtomicU32::new(0) }; 6];
/// Last `GRASS_LOOK` `r0.16[+8..+20]` float bits (nonzero count in `[3]`).
static RAW_WORDS: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// `GRASS_LOOK` sibling (`trees`/`props`) counts [on, off, no_view] and last view [view_off, asks, p924_tex, p928_tex].
static SIB_LOOKS: [AtomicU32; 3] = [const { AtomicU32::new(0) }; 3];
static SIB_FOUND: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];

/// Persistent `tex63` descriptor slot captured from `CS_BatchCullBatchCSMeshlets` (`t0.3`):
/// `PYR_SLOT` holds `(slot << 32) | tex_id` (0 = none), `PYR_WENT` holds `views.went()` at capture.
static PYR_SLOT: AtomicU64 = AtomicU64::new(0);
static PYR_WENT: AtomicU64 = AtomicU64::new(u64::MAX);
/// First frame already given the optional `t0.3` fallback so a 2nd view in the same frame never inherits the main pyramid.
static FALLBACK_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);

/// `grass_depth` runtime counters since the last log line.
static BRACKETED: AtomicU64 = AtomicU64::new(0);
static BRACKETED_GROUPS: AtomicU64 = AtomicU64::new(0);
static HELD: AtomicU64 = AtomicU64::new(0);
static HELD_GROUPS: AtomicU64 = AtomicU64::new(0);
static SKIP_ASYNC: AtomicU64 = AtomicU64::new(0);
static SKIP_PLAN: AtomicU64 = AtomicU64::new(0);
static SKIP_BIND: AtomicU64 = AtomicU64::new(0);
static SKIP_SHADER: AtomicU64 = AtomicU64::new(0);

fn look_wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on(LOOK_SWITCH))
}

fn parse_fallback_offset(raw: Option<&str>) -> u32 {
    match raw.map(str::trim) {
        Some("924") => PYRAMIDS[0] as u32,
        Some("928") => PYRAMIDS[1] as u32,
        _ => 0,
    }
}

fn fallback_offset() -> u32 {
    static OFF: OnceLock<u32> = OnceLock::new();
    *OFF.get_or_init(|| parse_fallback_offset(std::env::var(PYRAMID_SWITCH).ok().as_deref()))
}

#[inline]
pub(super) fn state() -> State {
    if GRASS_DEPTH.on() {
        State::Active
    } else if GRASS_DEPTH.is_in_place() {
        State::Held
    } else {
        State::Off
    }
}

#[inline]
pub(super) fn is_active() -> bool {
    GRASS_DEPTH.on()
}

#[inline]
pub(super) fn is_sibling(hash: u64) -> bool {
    matches!(hash, TREE_CULL | PROP_CULL)
}

#[inline]
pub(super) fn wants_pyramid() -> bool {
    GRASS_DEPTH.on() && fallback_offset() != 0
}

#[inline]
pub(super) fn note_held(groups: u32) {
    HELD.fetch_add(1, Relaxed);
    HELD_GROUPS.fetch_add(u64::from(groups), Relaxed);
}

#[inline]
pub(super) fn skip_async() {
    SKIP_ASYNC.fetch_add(1, Relaxed);
}

#[inline]
pub(super) fn skip_plan() {
    SKIP_PLAN.fetch_add(1, Relaxed);
}

#[inline]
pub(super) fn skip_bind() {
    SKIP_BIND.fetch_add(1, Relaxed);
}

/// Records the persistent descriptor slot of `CS_BatchCullBatchCSMeshlets`'s depth pyramid (`t0.3`).
pub(super) fn note_pyramid(slot: u32, tex_id: u32, went: u64) {
    if (slot & PLACE) == 0 || slot > PLACE {
        return;
    }
    PYR_WENT.store(went, Relaxed);
    PYR_SLOT.store((u64::from(slot) << 32) | u64::from(tex_id), Relaxed);
}

/// Returns `(slot, offset)` for the optional explicit fallback if configured, still live, and eligible for this dispatch.
/// Intentionally conservative: at most the first main-sized grass dispatch in a frame may borrow the main camera's `t0.3` pyramid.
pub(super) fn fallback_pyramid(frame: u64, groups_x: u32, went: u64, texture: impl Fn(u32) -> Option<u32>) -> (u32, u32) {
    resolve_fallback(fallback_offset(), frame, groups_x, went, &PYR_WENT, &PYR_SLOT, &FALLBACK_FRAME, texture)
}

fn resolve_fallback(
    off: u32,
    frame: u64,
    groups_x: u32,
    went: u64,
    pyr_went: &AtomicU64,
    pyr_slot: &AtomicU64,
    fallback_frame: &AtomicU64,
    texture: impl Fn(u32) -> Option<u32>,
) -> (u32, u32) {
    if off == 0 || groups_x < MIN_MAIN_GROUPS {
        return (0, 0);
    }
    if pyr_went.load(Relaxed) != went {
        return (0, 0);
    }
    let packed = pyr_slot.load(Relaxed);
    let slot = (packed >> 32) as u32;
    let tex_id = packed as u32;
    if slot == 0 || texture(slot) != Some(tex_id) {
        return (0, 0);
    }
    // Only the first main grass dispatch in a frame may borrow the main camera's pyramid.
    if fallback_frame.swap(frame, Relaxed) == frame {
        return (0, 0);
    }
    (slot & PLACE, off)
}

/// Whether `GRASS_LOOK` should inspect this batch-culler dispatch in `frame`.
/// Unlike the earlier probe, keeps `SAMPLED == frame` so multiple dispatches (and siblings) in the same frame are all seen.
#[inline]
pub(super) fn of(hash: u64, frame: u64) -> bool {
    if !matches!(hash, CULLS | TREE_CULL | PROP_CULL) || !look_wanted() {
        return false;
    }
    should_sample_frame(&NEXT, &SAMPLED, frame)
}

fn should_sample_frame(next_at: &AtomicU64, sampled_at: &AtomicU64, frame: u64) -> bool {
    if sampled_at.load(Relaxed) == frame {
        return true;
    }
    let next = next_at.load(Relaxed);
    if frame < next {
        return false;
    }
    if next_at.compare_exchange(next, frame.saturating_add(EVERY), Relaxed, Relaxed).is_ok() {
        sampled_at.store(frame, Relaxed);
        return true;
    }
    sampled_at.load(Relaxed) == frame
}

/// Whether `plan` has the single compute stage with `t0.86`, `t1.0`, and `u0.185` expected of `CS_Grass_BatchCull`.
pub(super) fn binds(plan: &Plan) -> bool {
    let [stage] = &plan.stages[..] else { return false };
    if stage.stage != Stage::Compute {
        return false;
    }
    let has = |runs: &[super::plan::Run], target: (u8, u32)| {
        runs.iter().flat_map(|r| &r.views).any(|(_, v)| (v.slot, v.entry) == target)
    };
    has(&stage.srvs, RECORDS) && has(&stage.srvs, JOBS) && has(&stage.uavs, RECORDS_UAV)
}

/// Checks `offset + need <= len` with 4-byte alignment and no overflow.
fn in_bounds(len: u64, offset: u32, need: u64) -> Option<u64> {
    let off = u64::from(offset);
    (off & 3 == 0).then(|| off.checked_add(need).filter(|&end| end <= len).map(|_| off)).flatten()
}

/// What the view of a job says: its offset, flags, scale, and pyramid slots.
#[derive(Clone, Copy, Debug, PartialEq)]
struct View {
    offset: u32,
    asks: u32,
    scale: f32,
    pyramids: [Option<u32>; 2],
}

/// The view of the first job. Checks bounds against `jobs_len`/`records_len` and allows bit 31 in `asks` (`grass.txt:368`).
fn view(jobs: u64, jobs_len: u64, records: u64, records_len: u64, word: impl Fn(u64) -> Option<u32>) -> Option<View> {
    if jobs_len < 4 {
        return None;
    }
    let at = |offset: u32, more: u64| records.checked_add(u64::from(offset))?.checked_add(more);
    let job = word(jobs)?;
    in_bounds(records_len, job, JOB_MIN_BYTES)?;
    let offset = word(at(job, 0)?)?;
    in_bounds(records_len, offset, VIEW_MIN_BYTES)?;
    let asks = word(at(offset, ASKS)?)?;
    let scale = f32::from_bits(word(at(offset, SCALE)?)?);
    if !scale.is_finite() || !(scale > 0.0 && scale < 1000.0) {
        return None;
    }
    let mut pyramids = [None; 2];
    for (pyramid, more) in pyramids.iter_mut().zip(PYRAMIDS) {
        *pyramid = Some(word(at(offset, more)?)?).filter(|w| (*w & PLACE) != 0).map(|w| w & PLACE);
    }
    Some(View { offset, asks, scale, pyramids })
}

fn encode_tex(place: Option<u32>, texture: &impl Fn(u32) -> Option<u32>) -> u32 {
    place.map_or(0, |p| texture(p).map_or(u32::MAX, |id| id + 1))
}

/// Looks at `jobs`, `records`, and optional `raw` (`r0.16`) for `GRASS_LOOK`.
pub(super) fn look(
    hash: u64,
    jobs: Option<(u64, u64)>,
    records: Option<(u64, u64)>,
    raw: Option<(u64, u64)>,
    groups_x: u32,
    texture: impl Fn(u32) -> Option<u32>,
) {
    let word = |at: u64| {
        let mut bytes = [0; 4];
        files::copied(at, &mut bytes).then(|| u32::from_le_bytes(bytes))
    };
    let found = jobs
        .zip(records)
        .and_then(|((ja, jl), (ra, rl))| view(ja, jl, ra, rl, word));
    if hash == CULLS {
        let Some(found) = found else {
            LOOKS[2].fetch_add(1, Relaxed);
            return;
        };
        LOOKS[usize::from((found.asks & DEPTH) == 0)].fetch_add(1, Relaxed);
        FOUND[0].store(found.offset, Relaxed);
        FOUND[1].store(found.asks, Relaxed);
        FOUND[2].store(found.scale.to_bits(), Relaxed);
        FOUND[3].store(encode_tex(found.pyramids[0], &texture), Relaxed);
        FOUND[4].store(encode_tex(found.pyramids[1], &texture), Relaxed);
        FOUND[5].store(groups_x, Relaxed);
        if let Some((raw_addr, raw_len)) = raw
            && raw_len >= RAW_MIN_BYTES
            && let (Some(a), Some(b), Some(c)) = (
                raw_addr.checked_add(8).and_then(word),
                raw_addr.checked_add(12).and_then(word),
                raw_addr.checked_add(16).and_then(word),
            )
        {
            RAW_WORDS[0].store(a, Relaxed);
            RAW_WORDS[1].store(b, Relaxed);
            RAW_WORDS[2].store(c, Relaxed);
            RAW_WORDS[3].fetch_add(1, Relaxed);
        }
    } else {
        let Some(found) = found else {
            SIB_LOOKS[2].fetch_add(1, Relaxed);
            return;
        };
        SIB_LOOKS[usize::from((found.asks & DEPTH) == 0)].fetch_add(1, Relaxed);
        SIB_FOUND[0].store(found.offset, Relaxed);
        SIB_FOUND[1].store(found.asks, Relaxed);
        SIB_FOUND[2].store(encode_tex(found.pyramids[0], &texture), Relaxed);
        SIB_FOUND[3].store(encode_tex(found.pyramids[1], &texture), Relaxed);
    }
}

struct Ours {
    signature: ID3D12RootSignature,
    set: ID3D12PipelineState,
    restore: ID3D12PipelineState,
    saved: ID3D12Resource,
    next: AtomicU32,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Ours {}
// SAFETY: as above.
unsafe impl Sync for Ours {}

impl Ours {
    fn new(device: &ID3D12Device) -> Result<Ours, String> {
        if SET_CODE.is_empty() || RESTORE_CODE.is_empty() {
            return Err("shader binaries not built yet (run native/tools/grass-depth.ps1)".into());
        }
        // SAFETY: plain creation from our embedded DXIL with an embedded root signature.
        let signature: ID3D12RootSignature =
            unsafe { device.CreateRootSignature(0, SET_CODE) }.map_err(err("grass depth root signature"))?;
        let set = compute_pso(device, &signature, SET_CODE)?;
        let restore = compute_pso(device, &signature, RESTORE_CODE)?;
        let saved = own_buffer(device, u64::from(RUNS * EACH))?;
        Ok(Ours { signature, set, restore, saved, next: AtomicU32::new(0) })
    }

    fn barrier(
        sync_before: D3D12_BARRIER_SYNC,
        sync_after: D3D12_BARRIER_SYNC,
        access_before: D3D12_BARRIER_ACCESS,
        access_after: D3D12_BARRIER_ACCESS,
    ) -> D3D12_GLOBAL_BARRIER {
        D3D12_GLOBAL_BARRIER {
            SyncBefore: sync_before,
            SyncAfter: sync_after,
            AccessBefore: access_before,
            AccessAfter: access_after,
        }
    }

    /// Records the leading shading->compute barrier, `grass_depth_set`, and the UAV->SRV/UAV barrier ahead of `CS_Grass_BatchCull`.
    ///
    /// # Safety
    /// Open compute/direct command list; `jobs_va`, `sib_va`, and `records_va` are live 4-byte-aligned buffer GPU VAs.
    unsafe fn record_set(
        &self,
        list: &ID3D12GraphicsCommandList7,
        jobs_va: u64,
        sib_va: Option<u64>,
        records_va: u64,
        records_len: u32,
        fallback: (u32, u32),
    ) -> Bracket {
        let run = self.next.fetch_add(1, Relaxed) % RUNS;
        let slot_byte = run * EACH;
        let (has_sib, sib_bind) = match sib_va {
            Some(va) => (1u32, va),
            None => (0u32, jobs_va),
        };
        let words = [slot_byte, records_len, has_sib, fallback.0, fallback.1, 0u32, 0u32, 0u32];
        let before = Self::barrier(
            D3D12_BARRIER_SYNC_ALL_SHADING,
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        );
        let after = Self::barrier(
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        );
        let g_before = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &before },
        };
        let g_after = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &after },
        };
        // SAFETY: caller's open command list; our PSO, root signature, and `saved` buffer live for the process.
        unsafe {
            list.Barrier(&[g_before]);
            list.SetComputeRootSignature(&self.signature);
            list.SetPipelineState(&self.set);
            list.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
            list.SetComputeRootShaderResourceView(1, jobs_va);
            list.SetComputeRootShaderResourceView(2, sib_bind);
            list.SetComputeRootUnorderedAccessView(3, records_va);
            list.SetComputeRootUnorderedAccessView(4, self.saved.GetGPUVirtualAddress());
            list.Dispatch(1, 1, 1);
            list.Barrier(&[g_after]);
        }
        Bracket { slot_byte, records_len, jobs_va, sib_va: sib_bind, records_va }
    }

    /// Records the barrier, `grass_depth_restore`, and trailing UAV->shading barrier right after `CS_Grass_BatchCull`.
    ///
    /// # Safety
    /// Open command list right after the matching `record_set` (and optional `CS_Grass_BatchCull` dispatch).
    unsafe fn record_restore(&self, list: &ID3D12GraphicsCommandList7, b: Bracket) {
        let words = [b.slot_byte, b.records_len, 0u32, 0u32, 0u32, 0u32, 0u32, 0u32];
        let before = Self::barrier(
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        );
        let after = Self::barrier(
            D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            D3D12_BARRIER_SYNC_ALL_SHADING,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        );
        let g_before = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &before },
        };
        let g_after = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &after },
        };
        // SAFETY: caller's open command list; buffers match `record_set`.
        unsafe {
            list.Barrier(&[g_before]);
            list.SetComputeRootSignature(&self.signature);
            list.SetPipelineState(&self.restore);
            list.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
            list.SetComputeRootShaderResourceView(1, b.jobs_va);
            list.SetComputeRootShaderResourceView(2, b.sib_va);
            list.SetComputeRootUnorderedAccessView(3, b.records_va);
            list.SetComputeRootUnorderedAccessView(4, self.saved.GetGPUVirtualAddress());
            list.Dispatch(1, 1, 1);
            list.Barrier(&[g_after]);
        }
    }
}

static OURS: OnceLock<Option<Ours>> = OnceLock::new();

fn ours(device: &ID3D12Device) -> Option<&'static Ours> {
    OURS.get_or_init(|| {
        Ours::new(device)
            .inspect_err(|e| tracing::warn!("the ground's plants: grass_depth inactive: {e}"))
            .ok()
    })
    .as_ref()
}

/// Ensures the helper pipelines are compiled and ready; increments `SKIP_SHADER` on failure.
pub(super) fn ready(device: &ID3D12Device) -> bool {
    if ours(device).is_some() {
        true
    } else {
        SKIP_SHADER.fetch_add(1, Relaxed);
        false
    }
}

/// Emits `grass_depth_set` before a single-queue `CS_Grass_BatchCull` dispatch. Returns `Some(Bracket)` iff `record_restore` must follow.
///
/// # Safety
/// Open graphics-queue command list behind `CS_Grass_BatchCull`'s barriers; VAs are live 4-byte-aligned buffer GPU addresses.
pub(super) unsafe fn begin_bracket(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList7,
    jobs_va: u64,
    sib_va: Option<u64>,
    records_va: u64,
    records_len: u32,
    fallback: (u32, u32),
    groups_x: u32,
) -> Option<Bracket> {
    let o = ours(device)?;
    // SAFETY: caller's open command list and validated buffer VAs.
    let bracket = unsafe { o.record_set(list, jobs_va, sib_va, records_va, records_len, fallback) };
    BRACKETED.fetch_add(1, Relaxed);
    BRACKETED_GROUPS.fetch_add(u64::from(groups_x), Relaxed);
    Some(bracket)
}

/// Emits `grass_depth_restore` right after the matching `begin_bracket`.
///
/// # Safety
/// Open command list right after the matching `begin_bracket`.
pub(super) unsafe fn end_bracket(list: &ID3D12GraphicsCommandList7, bracket: Bracket) {
    if let Some(o) = OURS.get().and_then(Option::as_ref) {
        // SAFETY: caller's open command list; buffers match `begin_bracket`.
        unsafe { o.record_restore(list, bracket) };
    }
}

/// For the log: since the last time.
pub(super) fn line() -> Option<String> {
    let look_part = said_look(
        LOOKS.each_ref().map(|n| n.swap(0, Relaxed)),
        FOUND.each_ref().map(|n| n.load(Relaxed)),
        RAW_WORDS.each_ref().map(|n| n.load(Relaxed)),
        SIB_LOOKS.each_ref().map(|n| n.swap(0, Relaxed)),
        SIB_FOUND.each_ref().map(|n| n.load(Relaxed)),
    );
    let depth_part = if GRASS_DEPTH.is_in_place() {
        Some(said_depth(
            BRACKETED.swap(0, Relaxed),
            BRACKETED_GROUPS.swap(0, Relaxed),
            HELD.swap(0, Relaxed),
            HELD_GROUPS.swap(0, Relaxed),
            [
                SKIP_ASYNC.swap(0, Relaxed),
                SKIP_PLAN.swap(0, Relaxed),
                SKIP_BIND.swap(0, Relaxed),
                SKIP_SHADER.swap(0, Relaxed),
            ],
            GRASS_DEPTH.on(),
        ))
    } else {
        None
    };
    match (look_part, depth_part) {
        (Some(a), Some(b)) => Some(format!("{a}; {b}")),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

fn named_tex(id: u32) -> String {
    match id {
        0 => "none".to_owned(),
        u32::MAX => "one nobody knows".to_owned(),
        id => format!("tex{}", id - 1),
    }
}

fn said_look(
    [on, off, not]: [u32; 3],
    [voff, asks, scale_bits, first, second, groups]: [u32; 6],
    [ra, rb, rc, rcount]: [u32; 4],
    [s_on, s_off, s_not]: [u32; 3],
    [svoff, sasks, sfirst, ssecond]: [u32; 4],
) -> Option<String> {
    if on + off + not + s_on + s_off + s_not == 0 {
        return None;
    }
    let scale = f32::from_bits(scale_bits);
    let raw_text = if rcount > 0 {
        format!(
            ", r0.16=({:.4},{:.4},{:.4})",
            f32::from_bits(ra),
            f32::from_bits(rb),
            f32::from_bits(rc)
        )
    } else {
        String::new()
    };
    let sib_text = if s_on + s_off + s_not > 0 {
        format!(
            "; siblings on={s_on} off={s_off} none={s_not} view={svoff:#x} asks={sasks:#x} pyr={}/{}",
            named_tex(sfirst),
            named_tex(ssecond)
        )
    } else {
        String::new()
    };
    Some(format!(
        "the ground's plants: the title's own test against the depth was on in {on} looks and off in {off}, and {not} found no view; \
         last view {voff:#x} ({groups} groups) asks {asks:#x} scale {scale:.4} with the pyramids {} and {}{raw_text}{sib_text} ({LOOK_SWITCH})",
        named_tex(first),
        named_tex(second),
    ))
}

fn said_depth(
    bracketed: u64,
    bracketed_groups: u64,
    held: u64,
    held_groups: u64,
    skips: [u64; 4],
    on: bool,
) -> String {
    let mode = if on { "grass_depth: active" } else { "held off just now" };
    format!(
        "the ground's plants depth test: {bracketed} dispatches ({bracketed_groups} groups) bracketed, \
         {held} held off ({held_groups} groups), skipped [async={} plan={} bind={} shader={}] ({mode})",
        skips[0], skips[1], skips[2], skips[3],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::plan::{Run, SlotIndex, StagePlan, TableView};

    const FLAG_SHADOW: u32 = 2;
    const FLAG_FRUSTUM: u32 = 4;
    const AT: [u64; 2] = [0x1000, 0x2_8470_0000];
    const REC_LEN: u64 = 0x10_0000;

    /// Synthetic title memory with one job pointing to a view with these words.
    fn seen(asks: u32, scale: f32, pyramids: [u32; 2]) -> Option<View> {
        let (job, of) = (0x4_0000, 0x900);
        let words = [
            (AT[0], job),
            (AT[1] + u64::from(job), of),
            (AT[1] + u64::from(of) + ASKS, asks),
            (AT[1] + u64::from(of) + SCALE, scale.to_bits()),
            (AT[1] + u64::from(of) + PYRAMIDS[0], pyramids[0]),
            (AT[1] + u64::from(of) + PYRAMIDS[1], pyramids[1]),
        ];
        view(AT[0], 4, AT[1], REC_LEN, |at| words.iter().find(|(p, _)| *p == at).map(|(_, w)| *w))
    }

    #[test]
    fn a_view_says_whether_the_depth_is_asked_and_which() {
        assert_eq!(
            seen(0x124, 1.0, [0, 0x8000_0123]),
            Some(View { offset: 0x900, asks: 0x124, scale: 1.0, pyramids: [None, Some(0x123)] })
        );
        // Bit 31 (tested via `sgt -1` at `grass.txt:368`) must NOT be rejected.
        assert_eq!(
            seen(0x8000_0004, 1.5, [7, 0]),
            Some(View { offset: 0x900, asks: 0x8000_0004, scale: 1.5, pyramids: [Some(7), None] })
        );
    }

    #[test]
    fn what_is_no_view_is_not_taken_for_one() {
        for (asks, scale) in [(4, 0.0), (4, -1.0), (4, 1000.0), (4, f32::NAN), (4, f32::INFINITY)] {
            assert_eq!(seen(asks, scale, [0, 1]), None, "{asks:#x} {scale}");
        }
        // Short job buffer, short records buffer, unreadable memory, or overflow.
        assert_eq!(view(AT[0], 3, AT[1], REC_LEN, |_| Some(0)), None);
        assert_eq!(view(AT[0], 4, AT[1], 512, |_| Some(0)), None);
        assert_eq!(view(AT[0], 4, AT[1], REC_LEN, |_| None), None);
        assert_eq!(view(AT[0], 4, u64::MAX, REC_LEN, |_| Some(8)), None);
    }

    #[test]
    fn sampled_frame_captures_multiple_dispatches_and_siblings() {
        let next = AtomicU64::new(0);
        let sampled = AtomicU64::new(u64::MAX);
        // Frame 10 triggers a sample and stays open for every dispatch in frame 10.
        assert!(should_sample_frame(&next, &sampled, 10));
        assert!(should_sample_frame(&next, &sampled, 10));
        assert!(should_sample_frame(&next, &sampled, 10));
        // Frames 11..73 are skipped; frame 74 starts the next sample window.
        assert!(!should_sample_frame(&next, &sampled, 11));
        assert!(!should_sample_frame(&next, &sampled, 73));
        assert!(should_sample_frame(&next, &sampled, 74));
        assert!(should_sample_frame(&next, &sampled, 74));
    }

    #[test]
    fn nobody_looks_who_was_not_asked() {
        assert!(!of(0, 100) && !of(BATCH_MESHLETS, 100));
        if std::env::var_os(LOOK_SWITCH).is_none() {
            assert!(!of(CULLS, 100));
            assert!(!of(TREE_CULL, 100));
            assert!(!of(PROP_CULL, 100));
        }
    }

    #[test]
    fn fallback_pyramid_env_parser_accepts_only_924_and_928() {
        assert_eq!(parse_fallback_offset(None), 0);
        assert_eq!(parse_fallback_offset(Some("")), 0);
        assert_eq!(parse_fallback_offset(Some("0")), 0);
        assert_eq!(parse_fallback_offset(Some("920")), 0);
        assert_eq!(parse_fallback_offset(Some("924")), 924);
        assert_eq!(parse_fallback_offset(Some(" 928 ")), 928);
    }

    #[test]
    fn resolve_fallback_enforces_liveness_size_and_once_per_frame() {
        let went = AtomicU64::new(7);
        let slot = AtomicU64::new((0x63u64 << 32) | 58);
        let frame_seen = AtomicU64::new(u64::MAX);
        let tex_ok = |s: u32| (s == 0x63).then_some(58);
        // Off, small secondary view, stale heap generation, or changed texture id all return (0, 0).
        assert_eq!(resolve_fallback(0, 10, 64, 7, &went, &slot, &frame_seen, tex_ok), (0, 0));
        assert_eq!(resolve_fallback(928, 10, 11, 7, &went, &slot, &frame_seen, tex_ok), (0, 0));
        assert_eq!(resolve_fallback(928, 10, 64, 8, &went, &slot, &frame_seen, tex_ok), (0, 0));
        assert_eq!(resolve_fallback(928, 10, 64, 7, &went, &slot, &frame_seen, |_| Some(99)), (0, 0));
        // First main-sized dispatch in frame 10 succeeds; second in frame 10 is refused; frame 11 succeeds again.
        assert_eq!(resolve_fallback(928, 10, 64, 7, &went, &slot, &frame_seen, tex_ok), (0x63, 928));
        assert_eq!(resolve_fallback(928, 10, 64, 7, &went, &slot, &frame_seen, tex_ok), (0, 0));
        assert_eq!(resolve_fallback(928, 11, 64, 7, &went, &slot, &frame_seen, tex_ok), (0x63, 928));
    }

    fn make_plan(srvs: &[(u8, u32)], uavs: &[(u8, u32)]) -> Plan {
        let to_run = |items: &[(u8, u32)]| Run {
            param: 1,
            count: items.len() as u32,
            views: items
                .iter()
                .enumerate()
                .map(|(i, &(slot, entry))| (i as u32, TableView { shift_index: 0xff, slot, entry, shape: 11 }))
                .collect(),
            is_half: vec![false; items.len()],
        };
        Plan {
            slot_entries: Vec::new(),
            slot_ranges: Vec::new(),
            slot_index: SlotIndex::default(),
            system: None,
            heap_views: None,
            stages: vec![StagePlan {
                stage: Stage::Compute,
                words: None,
                root_srvs: Vec::new(),
                root_uavs: Vec::new(),
                root_cbvs: Vec::new(),
                cbvs: Vec::new(),
                raw_srvs: Vec::new(),
                structures: Vec::new(),
                pool: None,
                srvs: vec![to_run(srvs)],
                uavs: vec![to_run(uavs)],
                samplers: Vec::new(),
                halves: Vec::new(),
                half_ranges: Vec::new(),
                halves_index: SlotIndex::default(),
            }],
            dwords: 4,
        }
    }

    #[test]
    fn binds_requires_records_jobs_and_uav_on_compute_plan() {
        assert!(binds(&make_plan(&[RECORDS, JOBS], &[RECORDS_UAV])));
        assert!(!binds(&make_plan(&[RECORDS], &[RECORDS_UAV])));
        assert!(!binds(&make_plan(&[JOBS], &[RECORDS_UAV])));
        assert!(!binds(&make_plan(&[RECORDS, JOBS], &[])));
    }

    /// Exact pure-Rust mirror of `shaders/grass_depth.hlsl` `set` + `restore` for game-free testing.
    fn sim_set(
        jobs: &[u32],
        sib_jobs: Option<&[u32]>,
        records: &mut [u32],
        fallback: (u32, u32),
    ) -> [u32; 5] {
        let limit = (records.len() * 4) as u32;
        let valid = |off: u32, need: u32| (off & 3) == 0 && off <= limit && need <= limit - off;
        let load = |buf: &[u32], off: u32| buf[(off / 4) as usize];
        let mut saved = [0u32; 5];
        let Some(&job) = jobs.first() else { return saved };
        if !valid(job, 12) {
            return saved;
        }
        let view = load(records, job);
        if !valid(view, VIEW_MIN_BYTES as u32) {
            return saved;
        }
        let asks = load(records, view + ASKS as u32);
        let scale = f32::from_bits(load(records, view + SCALE as u32));
        if (asks & DEPTH) != 0 || (asks & FLAG_SHADOW) != 0 || (asks & FLAG_FRUSTUM) == 0 {
            return saved;
        }
        if !scale.is_finite() || !(scale > 0.0 && scale < 1000.0) || scale == 1.0 {
            return saved;
        }
        let p924 = load(records, view + PYRAMIDS[0] as u32);
        let p928 = load(records, view + PYRAMIDS[1] as u32);
        let (mut n924, mut n928) = (p924, p928);
        if (n924 & PLACE) == 0 && (n928 & PLACE) == 0 {
            if let Some(sjobs) = sib_jobs
                && let Some(&sjob) = sjobs.first()
                && valid(sjob, 12)
            {
                let sview = load(records, sjob);
                if sview != view && valid(sview, VIEW_MIN_BYTES as u32) {
                    let sasks = load(records, sview + ASKS as u32);
                    let sscale = f32::from_bits(load(records, sview + SCALE as u32));
                    if (sasks & FLAG_SHADOW) == 0 && sscale == scale {
                        let sp924 = load(records, sview + PYRAMIDS[0] as u32);
                        let sp928 = load(records, sview + PYRAMIDS[1] as u32);
                        if (sp924 & PLACE) != 0 || (sp928 & PLACE) != 0 {
                            (n924, n928) = (sp924, sp928);
                        }
                    }
                }
            }
            if (n924 & PLACE) == 0 && (n928 & PLACE) == 0 && (fallback.0 & PLACE) != 0 {
                if fallback.1 == PYRAMIDS[0] as u32 {
                    n924 = fallback.0 & PLACE;
                } else if fallback.1 == PYRAMIDS[1] as u32 {
                    n928 = fallback.0 & PLACE;
                }
            }
        }
        if (n924 & PLACE) == 0 && (n928 & PLACE) == 0 {
            return saved;
        }
        saved = [1, view, asks, p924, p928];
        records[((view + PYRAMIDS[0] as u32) / 4) as usize] = n924;
        records[((view + PYRAMIDS[1] as u32) / 4) as usize] = n928;
        records[((view + ASKS as u32) / 4) as usize] = asks | DEPTH;
        saved
    }

    fn sim_restore(records: &mut [u32], saved: &mut [u32; 5]) {
        if saved[0] == 0 {
            return;
        }
        let view = saved[1];
        records[((view + ASKS as u32) / 4) as usize] = saved[2];
        records[((view + PYRAMIDS[0] as u32) / 4) as usize] = saved[3];
        records[((view + PYRAMIDS[1] as u32) / 4) as usize] = saved[4];
        saved[0] = 0;
    }

    #[test]
    fn gpu_bracket_simulation_matches_shader_guards_and_restores_verbatim() {
        let mut records = vec![0u32; 1024]; // 4096 bytes
        // Grass job at +0 -> grass view at +64; sibling job at +16 -> sibling view at +1024.
        records[0] = 64;
        records[4] = 1024;
        let put_view = |rec: &mut [u32], base: usize, asks: u32, scale: f32, p924: u32, p928: u32| {
            rec[(base + 276) / 4] = asks;
            rec[(base + 280) / 4] = scale.to_bits();
            rec[(base + 924) / 4] = p924;
            rec[(base + 928) / 4] = p928;
        };

        // 1) Already has DEPTH on -> untouched no-op.
        put_view(&mut records, 64, 0x24, 6.667, 0, 0x58);
        let snap = records.clone();
        assert_eq!(sim_set(&[0], None, &mut records, (0, 0))[0], 0);
        assert_eq!(records, snap);

        // 2) Shadow view (bit 1) or ortho view (scale == 1.0) -> untouched.
        put_view(&mut records, 64, 0x6, 6.667, 0, 0x58);
        assert_eq!(sim_set(&[0], None, &mut records, (0, 0))[0], 0);
        put_view(&mut records, 64, 0x4, 1.0, 0, 0x58);
        assert_eq!(sim_set(&[0], None, &mut records, (0, 0))[0], 0);

        // 3) No pyramid anywhere and no fallback -> refuses to set DEPTH (never reads HEAP[0]).
        put_view(&mut records, 64, 0x4, 6.667, 0, 0);
        assert_eq!(sim_set(&[0], None, &mut records, (0, 0))[0], 0);
        assert_eq!(records[(64 + 276) / 4], 0x4);

        // 4) View already has pyramid at +928 -> sets DEPTH only, restores verbatim.
        put_view(&mut records, 64, 0x4, 6.667, 0, 0x8000_0058);
        let snap = records.clone();
        let mut saved = sim_set(&[0], None, &mut records, (0, 0));
        assert_eq!(saved[0], 1);
        assert_eq!(records[(64 + 276) / 4], 0x24);
        assert_eq!(records[(64 + 928) / 4], 0x8000_0058);
        sim_restore(&mut records, &mut saved);
        assert_eq!(records, snap);

        // 5) Copies pyramid from same-list sibling main view and restores both words verbatim.
        put_view(&mut records, 64, 0x4, 6.667, 0, 0);
        put_view(&mut records, 1024, 0x24, 6.667, 0, 0x58);
        let snap = records.clone();
        let mut saved = sim_set(&[0], Some(&[16]), &mut records, (0, 0));
        assert_eq!(saved[0], 1);
        assert_eq!(records[(64 + 276) / 4], 0x24);
        assert_eq!(records[(64 + 928) / 4], 0x58);
        sim_restore(&mut records, &mut saved);
        assert_eq!(records, snap);

        // 6) Explicit fallback slot injects into chosen offset and restores verbatim.
        put_view(&mut records, 64, 0x4, 6.667, 0, 0);
        let snap = records.clone();
        let mut saved = sim_set(&[0], None, &mut records, (0x63, 928));
        assert_eq!(saved[0], 1);
        assert_eq!(records[(64 + 276) / 4], 0x24);
        assert_eq!(records[(64 + 928) / 4], 0x63);
        sim_restore(&mut records, &mut saved);
        assert_eq!(records, snap);
    }

    #[test]
    fn the_line_says_what_was_found() {
        assert_eq!(said_look([0; 3], [0; 6], [0; 4], [0; 3], [0; 4]), None);
        let line = said_look(
            [7, 0, 1],
            [0x900, 0x24, 6.667f32.to_bits(), 0, 59, 2768],
            [0; 4],
            [1, 0, 0],
            [0x900, 0x24, 0, 59],
        )
        .unwrap();
        assert!(
            line.contains("on in 7 looks and off in 0, and 1 found no view")
                && line.contains("asks 0x24")
                && line.contains("none and tex58")
                && line.contains("siblings on=1"),
            "{line}"
        );
        let dline = said_depth(12, 30_000, 4, 8_000, [1, 0, 0, 0], true);
        assert!(dline.contains("12 dispatches (30000 groups) bracketed") && dline.contains("async=1") && dline.contains("grass_depth: active"), "{dline}");
    }
}
