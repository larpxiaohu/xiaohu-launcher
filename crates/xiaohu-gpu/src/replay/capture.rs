//! One-frame live compute dispatch capture (`XIAOHU_REPLAY_CAPTURE` /
//! `VICTORY_REPLAY_CAPTURE`, default OFF).
//!
//! When unset, hot paths in `draw.rs`, `host.rs`, and `queue.rs` execute only a
//! single `Ordering::Relaxed` atomic load (`CAPTURING` / `ENABLED`) and never
//! allocate, lock, or touch D3D12 state.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::format::{
    self, BufferViewData, DispatchRecord, FLAG_INCOMPLETE_INPUT, FLAG_INCOMPLETE_OUTPUT,
    FLAG_SPLIT_PARTS, FLAG_TRUNCATED_BUFFER, FLAG_USES_DYNAMIC_HEAP, FLAG_USES_MEMORY,
    FLAG_USES_RTAS, Manifest, ProgramEntry, RootBuffer, RootConstants, SamplerData,
    SubresourceData, TableEntry, TableEntryKind, TextureViewData,
};
use crate::descriptor::View;
use crate::host::HostList;
use crate::object::This;
use crate::pipeline::host::HostPipeline;
use crate::resource::HostTexture;
use crate::shadow::Shadow;

/// Default delay after entering the world (`>= 500` draws/frame) before arming capture.
const DEFAULT_WORLD_DELAY_SECS: u64 = 60;
/// Placed texture footprint alignment required by D3D12.
const FOOTPRINT_ALIGN: u64 = 512;
/// Buffer copy alignment in readback chunks.
const BUFFER_ALIGN: u64 = 16;
/// Size of each readback chunk allocated on demand during the single captured frame.
const CHUNK_BYTES: u64 = 64 << 20;
/// Total readback budget for the single captured frame (freed right after writing).
const MAX_POOL_BYTES: u64 = 1024 << 20;
/// Per-buffer capture cap (prevents multi-hundred-MB sizeless slabs from blowing the pool).
const MAX_BUFFER_BYTES: u64 = 16 << 20;
/// Maximum subresources captured per texture view.
const MAX_SUBRESOURCES_PER_VIEW: usize = 16;
/// Number of frames after target frame close before forcing flush if an ordinal never retires.
const DRAIN_TIMEOUT_FRAMES: u64 = 120;
/// Draw count threshold matching `capture.rs::frame_drew` for "entered the world".
const WORLD_DRAW_THRESHOLD: u64 = 500;

/// Fast-path gate: `true` only while `XIAOHU_REPLAY_CAPTURE` is configured and
/// the single capture has not finished flushing.
static ENABLED: AtomicBool = AtomicBool::new(false);
/// Hot-path gate checked inside `draw::State::dispatch`: `true` ONLY during the
/// single armed target frame.
static CAPTURING: AtomicBool = AtomicBool::new(false);

/// Zero-overhead check used by `host.rs` and `queue.rs`.
#[inline(always)]
pub(crate) fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Zero-overhead check used by `draw.rs::State::dispatch`.
#[inline(always)]
pub(crate) fn is_capturing() -> bool {
    CAPTURING.load(Ordering::Relaxed)
}

/// Which frame to capture when `XIAOHU_REPLAY_CAPTURE` is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameSelector {
    /// First frame recorded after `secs` seconds in the world (`>= 500` draws/frame).
    AfterWorldSeconds(u64),
    /// Exact 1-based frame number (`queue::presented() + 1 == frame`).
    ExactFrame(u64),
}

impl fmt::Display for FrameSelector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AfterWorldSeconds(s) => write!(f, "first frame after {s}s in world"),
            Self::ExactFrame(n) => write!(f, "frame {n}"),
        }
    }
}

fn pick_env<'a>(xiaohu: Option<&'a OsStr>, victory: Option<&'a OsStr>) -> Option<&'a OsStr> {
    xiaohu
        .filter(|v| !v.to_string_lossy().trim().is_empty())
        .or_else(|| victory.filter(|v| !v.to_string_lossy().trim().is_empty()))
}

pub(crate) fn parse_capture_folder(
    xiaohu: Option<&OsStr>,
    victory: Option<&OsStr>,
) -> Option<PathBuf> {
    let raw = pick_env(xiaohu, victory)?;
    let trimmed = raw.to_string_lossy().trim().to_owned();
    if trimmed.is_empty()
        || trimmed == "0"
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("false")
    {
        return None;
    }
    Some(PathBuf::from(trimmed))
}

pub(crate) fn parse_frame_selector(
    xiaohu: Option<&OsStr>,
    victory: Option<&OsStr>,
) -> Result<FrameSelector, String> {
    let Some(raw) = pick_env(xiaohu, victory) else {
        return Ok(FrameSelector::AfterWorldSeconds(DEFAULT_WORLD_DELAY_SECS));
    };
    let text = raw.to_string_lossy();
    let trimmed = text.trim();
    if let Some(secs_str) = trimmed
        .strip_suffix('s')
        .or_else(|| trimmed.strip_suffix('S'))
    {
        let secs = secs_str
            .trim()
            .parse::<u64>()
            .map_err(|_| format!("invalid seconds value {trimmed:?}"))?;
        return Ok(FrameSelector::AfterWorldSeconds(secs));
    }
    let frame = trimmed
        .parse::<u64>()
        .map_err(|_| format!("expected positive frame number or <N>s, got {trimmed:?}"))?;
    if frame == 0 {
        return Err("frame number must be >= 1".to_owned());
    }
    Ok(FrameSelector::ExactFrame(frame))
}

struct Config {
    folder: PathBuf,
    selector: FrameSelector,
}

static CONFIG: OnceLock<Option<Config>> = OnceLock::new();

fn read_config() -> Option<Config> {
    let folder = parse_capture_folder(
        std::env::var_os("XIAOHU_REPLAY_CAPTURE").as_deref(),
        std::env::var_os("VICTORY_REPLAY_CAPTURE").as_deref(),
    )?;
    let selector = match parse_frame_selector(
        std::env::var_os("XIAOHU_REPLAY_CAPTURE_FRAME").as_deref(),
        std::env::var_os("VICTORY_REPLAY_CAPTURE_FRAME").as_deref(),
    ) {
        Ok(sel) => sel,
        Err(why) => {
            tracing::warn!(
                reason = %why,
                default_secs = DEFAULT_WORLD_DELAY_SECS,
                "XIAOHU_REPLAY_CAPTURE_FRAME / VICTORY_REPLAY_CAPTURE_FRAME invalid; using default"
            );
            FrameSelector::AfterWorldSeconds(DEFAULT_WORLD_DELAY_SECS)
        }
    };
    Some(Config { folder, selector })
}

/// Reads `XIAOHU_REPLAY_CAPTURE` / `VICTORY_REPLAY_CAPTURE` (default OFF) and
/// `XIAOHU_REPLAY_CAPTURE_FRAME` / `VICTORY_REPLAY_CAPTURE_FRAME` once at
/// startup and logs the state once.
pub fn init_replay_capture() {
    let cfg = CONFIG.get_or_init(read_config);
    match cfg {
        Some(c) => {
            ENABLED.store(true, Ordering::Release);
            tracing::info!(
                folder = %c.folder.display(),
                trigger = %c.selector,
                "compute replay capture (XIAOHU_REPLAY_CAPTURE): enabled (one-shot)"
            );
        }
        None => {
            tracing::debug!("compute replay capture (XIAOHU_REPLAY_CAPTURE): off");
        }
    }
}

fn config() -> Option<&'static Config> {
    CONFIG.get_or_init(read_config).as_ref()
}

// ----------------------------------------------------------------------------
// Readback chunk pool and pending capture state

struct ReadbackChunk {
    buffer: ID3D12Resource,
    capacity: u64,
    used: u64,
}

// SAFETY: `ID3D12Resource` is free-threaded COM; mapped only after GPU fence retirement.
unsafe impl Send for ReadbackChunk {}

struct ReadbackPool {
    chunks: Vec<ReadbackChunk>,
    total_bytes: u64,
}

impl ReadbackPool {
    fn new() -> Self {
        Self {
            chunks: Vec::new(),
            total_bytes: 0,
        }
    }

    fn alloc(&mut self, len: u64, align: u64) -> Option<(ID3D12Resource, usize, u64)> {
        if len == 0 {
            return None;
        }
        let align = align.max(1);
        if let Some((idx, chunk)) = self.chunks.iter_mut().enumerate().last() {
            let aligned = chunk.used.next_multiple_of(align);
            if aligned.saturating_add(len) <= chunk.capacity {
                chunk.used = aligned + len;
                return Some((chunk.buffer.clone(), idx, aligned));
            }
        }
        let cap = CHUNK_BYTES.max(len.next_multiple_of(FOOTPRINT_ALIGN));
        if self.total_bytes.saturating_add(cap) > MAX_POOL_BYTES {
            return None;
        }
        let host = crate::host::host()?;
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: cap,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_NONE,
        };
        let mut res: Option<ID3D12Resource> = None;
        // SAFETY: committed readback buffer creation on live host device.
        let hr = unsafe {
            host.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut res,
            )
        };
        if let Err(e) = hr {
            tracing::warn!(error = %e, bytes = cap, "replay capture: failed to allocate readback chunk");
            return None;
        }
        let buffer = res?;
        let idx = self.chunks.len();
        self.total_bytes += cap;
        self.chunks.push(ReadbackChunk {
            buffer: buffer.clone(),
            capacity: cap,
            used: len,
        });
        Some((buffer, idx, 0))
    }
}

#[derive(Clone)]
struct TexStrip {
    row_pitch: usize,
    row_bytes: usize,
    num_rows: usize,
    depth: usize,
}

#[derive(Clone)]
enum PayloadRef {
    Inline(Vec<u8>),
    Gpu {
        chunk: usize,
        offset: u64,
        len: usize,
        tex_strip: Option<TexStrip>,
    },
}

struct CapturedRootBuffer {
    slot: u8,
    bias: u32,
    byte_len: u64,
    pre: Option<PayloadRef>,
    post: Option<PayloadRef>,
}

struct CapturedBufferView {
    resource_key: u64,
    format: u32,
    raw: bool,
    stride_word: u32,
    shift: u32,
    first_element: u64,
    num_elements: u32,
    byte_len: u64,
    pre: Option<PayloadRef>,
    post: Option<PayloadRef>,
}

struct CapturedSubresource {
    subresource: u32,
    width: u32,
    height: u32,
    depth: u32,
    row_bytes: u32,
    num_rows: u32,
    footprint_format: u32,
    payload: PayloadRef,
}

struct CapturedTextureView {
    resource_key: u64,
    dimension: u32,
    width: u64,
    height: u32,
    depth_or_array: u16,
    mip_levels: u16,
    resource_format: u32,
    view_desc_words: [u32; 10],
    pre_subresources: Vec<CapturedSubresource>,
    post_subresources: Vec<CapturedSubresource>,
}

enum CapturedTableEntryKind {
    Null,
    Cbv {
        byte_len: u64,
        pre: Option<PayloadRef>,
    },
    BufferSrv(CapturedBufferView),
    BufferUav(CapturedBufferView),
    TextureSrv(CapturedTextureView),
    TextureUav(CapturedTextureView),
    Sampler(SamplerData),
}

struct CapturedTableEntry {
    table_slot: u8,
    entry_index: u32,
    kind: CapturedTableEntryKind,
}

struct CapturedDispatch {
    id: u32,
    program_idx: u32,
    groups: [u32; 3],
    list_id: u64,
    pos_in_list: u32,
    submission: u64,
    in_submission: u32,
    flags: u32,
    root_constants: Vec<RootConstants>,
    root_cbvs: Vec<CapturedRootBuffer>,
    root_srvs: Vec<CapturedRootBuffer>,
    root_uavs: Vec<CapturedRootBuffer>,
    table_entries: Vec<CapturedTableEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Waiting,
    Armed { target_frame: u64 },
    Draining { target_frame: u64, closing_ordinal: u64, closed_at_frame: u64 },
    Done,
}

struct CaptureState {
    phase: Phase,
    last_draws: u64,
    world_started_at: Option<Instant>,
    pool: ReadbackPool,
    programs: Vec<ProgramEntry>,
    program_index: HashMap<[u8; 32], u32>,
    program_containers: BTreeMap<String, Vec<u8>>,
    pending_by_list: HashMap<u64, Vec<CapturedDispatch>>,
    submitted_dispatches: Vec<CapturedDispatch>,
    in_submission: (u64, u32),
}

impl CaptureState {
    fn new() -> Self {
        Self {
            phase: Phase::Waiting,
            last_draws: 0,
            world_started_at: None,
            pool: ReadbackPool::new(),
            programs: Vec::new(),
            program_index: HashMap::new(),
            program_containers: BTreeMap::new(),
            pending_by_list: HashMap::new(),
            submitted_dispatches: Vec::new(),
            in_submission: (0, 0),
        }
    }

    fn intern_program(&mut self, hash: &str, container: &[u8], replaced: bool) -> u32 {
        let full = *blake3::hash(container).as_bytes();
        if let Some(&idx) = self.program_index.get(&full) {
            return idx;
        }
        let idx = self.programs.len() as u32;
        self.programs.push(ProgramEntry {
            hash: hash.to_owned(),
            full_hash: full,
            container_len: container.len() as u64,
            replaced,
        });
        self.program_index.insert(full, idx);
        self.program_containers
            .entry(hash.to_owned())
            .or_insert_with(|| container.to_vec());
        idx
    }
}

static STATE: OnceLock<Mutex<CaptureState>> = OnceLock::new();
static NEXT_DISPATCH_ID: AtomicU32 = AtomicU32::new(0);

fn state() -> &'static Mutex<CaptureState> {
    STATE.get_or_init(|| Mutex::new(CaptureState::new()))
}

// ----------------------------------------------------------------------------
// Inputs passed from `draw.rs`

/// Snapshot of title compute root state & resolved table entries passed from `draw.rs`.
pub(crate) struct DispatchInput {
    pub(crate) root_constants: Vec<RootConstants>,
    /// `(slot, address, size)` for every `Root::View` bound on compute roots.
    pub(crate) root_views: Vec<(u8, u64, u64)>,
    /// Resolved descriptor table entries: `(table_slot, entry_index, view)`.
    pub(crate) table_views: Vec<(u8, u32, View)>,
}

/// Output handle kept across `list.list.Dispatch(x, y, z)` so [`after`] can
/// copy post-dispatch UAV contents back to the readback pool.
pub(crate) struct ReplayToken {
    list_id: u64,
    dispatch_id: u32,
    root_uav_outputs: Vec<PendingBufferOutput>,
    table_uav_buf_outputs: Vec<(usize, PendingBufferOutput)>,
    table_uav_tex_outputs: Vec<(usize, PendingTextureOutput)>,
}

struct PendingBufferOutput {
    index: usize,
    shadow: Arc<Shadow>,
    offset: u64,
    len: u64,
}

struct PendingTextureOutput {
    tex: Arc<HostTexture>,
    depth_stencil: bool,
    subresources: Vec<u32>,
}

// ----------------------------------------------------------------------------
// GPU copy helpers (called on the recording thread during the single target frame)

fn alloc_readback(len: u64, align: u64) -> Option<(ID3D12Resource, usize, u64)> {
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    st.pool.alloc(len, align)
}

fn record_buffer_copy(
    list: &HostList,
    src: &ID3D12Resource,
    src_offset: u64,
    len: u64,
) -> Option<PayloadRef> {
    if len == 0 {
        return Some(PayloadRef::Inline(Vec::new()));
    }
    let (dst, chunk, dst_offset) = alloc_readback(len, BUFFER_ALIGN)?;
    // SAFETY: live resources, validated ranges, open command list.
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_copy(list);
    unsafe {
        list.list.CopyBufferRegion(&dst, dst_offset, src, src_offset, len);
    }
    Some(PayloadRef::Gpu {
        chunk,
        offset: dst_offset,
        len: len as usize,
        tex_strip: None,
    })
}

fn subresources_for_view(desc: &D3D12_RESOURCE_DESC, view_words: Option<&[u32; 10]>, uav: bool) -> Vec<u32> {
    let mips = u32::from(desc.MipLevels).max(1);
    let array_size = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        1u32
    } else {
        u32::from(desc.DepthOrArraySize).max(1)
    };
    let mut out = Vec::new();
    let Some(words) = view_words else {
        out.push(0);
        return out;
    };
    let dim = words[1];
    if uav {
        let mip = words[2].min(mips - 1);
        match dim {
            // Texture1DArray (3) / Texture2DArray (5)
            3 | 5 => {
                let first = words[3].min(array_size - 1);
                let count = if words[4] == u32::MAX {
                    array_size - first
                } else {
                    words[4].clamp(1, array_size - first)
                };
                for slice in first..(first + count) {
                    out.push(mip + slice * mips);
                    if out.len() >= MAX_SUBRESOURCES_PER_VIEW {
                        break;
                    }
                }
            }
            _ => out.push(mip),
        }
    } else {
        let most_detailed = words[4].min(mips - 1);
        let mip_count = if words[5] == u32::MAX {
            mips - most_detailed
        } else {
            words[5].clamp(1, mips - most_detailed)
        };
        let (first_slice, slice_count) = match dim {
            // Texture1DArray (3) / Texture2DArray (5)
            3 | 5 => {
                let f = words[6].min(array_size - 1);
                let c = words[7].clamp(1, array_size - f);
                (f, c)
            }
            // TextureCube (9)
            9 => (0, array_size.min(6)),
            // TextureCubeArray (10)
            10 => {
                let f = words[6].min(array_size - 1);
                let c = words[7].saturating_mul(6).clamp(1, array_size - f);
                (f, c)
            }
            _ => (0, 1),
        };
        'outer: for slice in first_slice..(first_slice + slice_count) {
            for mip in most_detailed..(most_detailed + mip_count) {
                out.push(mip + slice * mips);
                if out.len() >= MAX_SUBRESOURCES_PER_VIEW {
                    break 'outer;
                }
            }
        }
    }
    if out.is_empty() {
        out.push(0);
    }
    out
}

fn record_texture_subresources(
    list: &HostList,
    tex: &Arc<HostTexture>,
    depth_stencil: bool,
    subresources: &[u32],
) -> Vec<CapturedSubresource> {
    let Some(host_device) = crate::host::host() else {
        return Vec::new();
    };
    // SAFETY: live D3D12 texture resource.
    let desc = unsafe { tex.texture.GetDesc() };
    if desc.SampleDesc.Count > 1 || desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        return Vec::new();
    }
    let last = list.last_use(tex);
    let unsaid = last.and_then(|state_val| crate::barriers::used_in(tex, state_val));
    let exact = crate::poolsrv::there(list, tex, subresources.iter().copied(), unsaid);
    let moved = last
        .filter(|_| !tex.srv_exact())
        .and_then(|state_val| crate::barriers::read_first(&tex.texture, state_val, depth_stencil));
    if let Some([read, _]) = &moved {
        crate::barriers::record_textures(&list.list, std::slice::from_ref(read));
    }
    let mut captured = Vec::with_capacity(subresources.len());
    for &sub in subresources {
        let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut num_rows = 0u32;
        let mut row_bytes = 0u64;
        let mut total = 0u64;
        // SAFETY: standard D3D12 footprint query for one subresource.
        unsafe {
            host_device.device.GetCopyableFootprints(
                &desc,
                sub,
                1,
                0,
                Some(&mut fp),
                Some(&mut num_rows),
                Some(&mut row_bytes),
                Some(&mut total),
            );
        }
        if total == 0 || total == u64::MAX || num_rows == 0 || row_bytes == 0 {
            continue;
        }
        let depth = fp.Footprint.Depth.max(1);
        let pitch = u64::from(fp.Footprint.RowPitch);
        let copy_len = pitch
            .saturating_mul(u64::from(num_rows))
            .saturating_mul(u64::from(depth));
        if copy_len == 0 || copy_len > MAX_BUFFER_BYTES * 4 {
            continue;
        }
        let Some((dst_buf, chunk, dst_offset)) = alloc_readback(copy_len, FOOTPRINT_ALIGN) else {
            break;
        };
        fp.Offset = dst_offset;
        // SAFETY: open list, live resources, valid placed footprint inside `dst_buf`.
        unsafe {
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&dst_buf),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: fp },
            };
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&tex.texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub },
            };
            crate::barriers::drop_covered::work(list);
            crate::barriers::dirty_stages::mark_copy(list);
            list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        }
        captured.push(CapturedSubresource {
            subresource: sub,
            width: fp.Footprint.Width,
            height: fp.Footprint.Height,
            depth,
            row_bytes: row_bytes as u32,
            num_rows,
            footprint_format: fp.Footprint.Format.0 as u32,
            payload: PayloadRef::Gpu {
                chunk,
                offset: dst_offset,
                len: copy_len as usize,
                tex_strip: Some(TexStrip {
                    row_pitch: pitch as usize,
                    row_bytes: row_bytes as usize,
                    num_rows: num_rows as usize,
                    depth: depth as usize,
                }),
            },
        });
    }
    if let Some([_, back]) = &moved {
        crate::barriers::record_textures(&list.list, std::slice::from_ref(back));
    }
    crate::poolsrv::back(list, &exact);
    captured
}

fn host_texture_for(resource: usize, uav: bool) -> Option<(Arc<HostTexture>, bool)> {
    const DEPTH_STENCIL: u32 = 0x2;
    let copy = crate::resource::host_copy_made(resource as This)?;
    let is_ds = copy.flags() & DEPTH_STENCIL != 0;
    if uav
        && is_ds
        && let Some((_, Some(twin))) = crate::resource::host_side(resource as This)
    {
        return Some((twin.colour.clone(), false));
    }
    Some((copy, is_ds))
}

fn sampler_data_of(desc: D3D12_SAMPLER_DESC) -> SamplerData {
    SamplerData {
        filter: desc.Filter.0 as u32,
        address: [
            desc.AddressU.0 as u32,
            desc.AddressV.0 as u32,
            desc.AddressW.0 as u32,
        ],
        mip_lod_bias: desc.MipLODBias,
        max_anisotropy: desc.MaxAnisotropy,
        comparison_func: desc.ComparisonFunc.0 as u32,
        border_color: desc.BorderColor,
        min_lod: desc.MinLOD,
        max_lod: desc.MaxLOD,
    }
}

fn resolve_root_buffer(
    list: &HostList,
    address: u64,
    size: u64,
    bias_allowed: bool,
    flags: &mut u32,
    want_shadow: bool,
) -> (u32, u64, Option<PayloadRef>, Option<(Arc<Shadow>, u64, u64)>) {
    if let Some(shadow) = crate::descriptor::host::find_in_list(address, 1) {
        let raw_offset = shadow.offset(address);
        let bias = if bias_allowed { (raw_offset & 15) as u32 } else { 0 };
        let aligned_offset = raw_offset - u64::from(bias);
        let avail = shadow.left(address).saturating_add(u64::from(bias));
        let wanted = if size > 0 {
            size.saturating_add(u64::from(bias)).min(avail)
        } else {
            avail
        };
        let len = if wanted > MAX_BUFFER_BYTES {
            *flags |= FLAG_TRUNCATED_BUFFER;
            MAX_BUFFER_BYTES
        } else {
            wanted
        };
        let payload = record_buffer_copy(list, &shadow.buffer, aligned_offset, len);
        if payload.is_none() {
            *flags |= FLAG_INCOMPLETE_INPUT;
        }
        let out_ref = want_shadow.then_some((shadow, aligned_offset, len));
        return (bias, len, payload, out_ref);
    }
    // Fallback to CPU title memory read (e.g. upload blocks / inline CBVs).
    let len = if size > 0 {
        size.min(MAX_BUFFER_BYTES)
    } else {
        4096
    };
    let mut cpu = vec![0u8; len as usize];
    if crate::host::read_title(address as *const u8, &mut cpu) {
        (0, len, Some(PayloadRef::Inline(cpu)), None)
    } else {
        *flags |= FLAG_INCOMPLETE_INPUT;
        (0, 0, None, None)
    }
}

// ----------------------------------------------------------------------------
// Hooks called from `draw.rs`, `host.rs`, and `queue.rs`

/// Records pre-dispatch inputs on `list` right before `list.list.Dispatch(x, y, z)`.
/// Must only be called when [`is_capturing`] is `true`.
pub(crate) fn before(
    list: &HostList,
    p: &HostPipeline,
    groups: [u32; 3],
    split_parts: bool,
    input: DispatchInput,
) -> Option<ReplayToken> {
    if !is_capturing() {
        return None;
    }
    let stage = p.stages.first()?;
    let plan = &stage.plan;
    let replaced = stage.translated().replaced;
    let program_idx = {
        let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(st.phase, Phase::Armed { .. }) {
            return None;
        }
        st.intern_program(&stage.shader.hash, stage.shader.container(), replaced)
    };

    let dispatch_id = NEXT_DISPATCH_ID.fetch_add(1, Ordering::Relaxed);
    let mut flags = 0u32;
    if plan.memory {
        flags |= FLAG_USES_MEMORY;
    }
    if plan.structures || stage.walks_listed || stage.heap_structures {
        flags |= FLAG_USES_RTAS;
    }
    if plan.has_strides {
        flags |= FLAG_USES_DYNAMIC_HEAP;
    }
    if split_parts {
        flags |= FLAG_SPLIT_PARTS;
    }

    // Ensure all prior GPU writes are visible before our pre-dispatch snapshot copies.
    crate::barriers::wait(list, crate::barriers::Wait::CopyBefore);

    let root_view_map: HashMap<u8, (u64, u64)> = input
        .root_views
        .into_iter()
        .map(|(slot, addr, size)| (slot, (addr, size)))
        .collect();

    let mut root_cbvs = Vec::new();
    for &(slot, _) in &stage.root_cbvs {
        if let Some(&(addr, size)) = root_view_map.get(&slot) {
            let (bias, byte_len, pre, _) =
                resolve_root_buffer(list, addr, size, false, &mut flags, false);
            root_cbvs.push(CapturedRootBuffer {
                slot,
                bias,
                byte_len,
                pre,
                post: None,
            });
        }
    }

    let mut root_srvs = Vec::new();
    for &(slot, _) in &stage.root_srvs {
        if slot == xiaohu_shader::emit::SLOT_TABLES
            || slot == xiaohu_shader::emit::SLOT_STRIDES
            || slot == xiaohu_shader::emit::SLOT_SHIFTS
            || slot == xiaohu_shader::emit::SLOT_MEMORY
            || xiaohu_shader::emit::sites::is_rtas_slot(slot)
        {
            continue;
        }
        if let Some(&(addr, size)) = root_view_map.get(&slot) {
            let (bias, byte_len, pre, _) =
                resolve_root_buffer(list, addr, size, plan.biased(slot), &mut flags, false);
            root_srvs.push(CapturedRootBuffer {
                slot,
                bias,
                byte_len,
                pre,
                post: None,
            });
        }
    }

    let mut root_uavs = Vec::new();
    let mut root_uav_outputs = Vec::new();
    for &(slot, _) in &stage.root_uavs {
        if slot == xiaohu_shader::emit::SLOT_FAULTS
            || slot == xiaohu_shader::emit::sites::SLOT_RT_COUNTS
            || crate::rt::is_positions_slot(slot)
        {
            continue;
        }
        if let Some(&(addr, size)) = root_view_map.get(&slot) {
            let (bias, byte_len, pre, out_ref) =
                resolve_root_buffer(list, addr, size, true, &mut flags, true);
            let idx = root_uavs.len();
            root_uavs.push(CapturedRootBuffer {
                slot,
                bias,
                byte_len,
                pre,
                post: None,
            });
            if let Some((shadow, offset, len)) = out_ref {
                root_uav_outputs.push(PendingBufferOutput {
                    index: idx,
                    shadow,
                    offset,
                    len,
                });
            } else {
                flags |= FLAG_INCOMPLETE_OUTPUT;
            }
        }
    }

    let mut table_entries = Vec::new();
    let mut table_uav_buf_outputs = Vec::new();
    let mut table_uav_tex_outputs = Vec::new();

    for (table_slot, entry_index, view) in input.table_views {
        let placed_tex = crate::descriptor::host::placed_texture(&view);
        let eff_view = placed_tex.as_ref().unwrap_or(&view);
        let te_idx = table_entries.len();

        let kind = match eff_view {
            View::Constant(addr, size) => {
                let len = u64::from(*size).min(MAX_BUFFER_BYTES);
                let pre = if let Some(shadow) = crate::heapfeed::holding(*addr, len)
                    && let Some(off) = shadow.offset_in(*addr)
                    && shadow.left(*addr) >= len
                {
                    record_buffer_copy(list, &shadow.buffer, off, len)
                } else {
                    let mut cpu = vec![0u8; len as usize];
                    if crate::host::read_title(*addr as *const u8, &mut cpu) {
                        Some(PayloadRef::Inline(cpu))
                    } else {
                        flags |= FLAG_INCOMPLETE_INPUT;
                        None
                    }
                };
                CapturedTableEntryKind::Cbv {
                    byte_len: len,
                    pre,
                }
            }
            View::Sampler(words) => {
                // SAFETY: 13 dwords match `D3D12_SAMPLER_DESC`.
                let desc = unsafe {
                    std::ptr::from_ref(words)
                        .cast::<D3D12_SAMPLER_DESC>()
                        .read_unaligned()
                };
                CapturedTableEntryKind::Sampler(sampler_data_of(desc))
            }
            View::ConsoleSampler(words) => {
                let aniso_point_mip = crate::perf_flags::sampler_sanitize()
                    && crate::host::host()
                        .is_some_and(|h| crate::sampler::aniso_point_mip(&h.device));
                let desc = crate::sampler::console(words, aniso_point_mip);
                CapturedTableEntryKind::Sampler(sampler_data_of(desc))
            }
            View::Shader(r, desc_words) if crate::resource::buffer_bytes(*r as This).is_none() => {
                if let Some((tex, is_ds)) = host_texture_for(*r, false) {
                    // SAFETY: live texture.
                    let d = unsafe { tex.texture.GetDesc() };
                    let host_words = desc_words.as_ref().map(|w| {
                        let srv = crate::descriptor::host::srv_desc(w);
                        crate::descriptor::host::view_words(&srv)
                    });
                    let subs = subresources_for_view(&d, host_words.as_ref(), false);
                    let pre_subresources = record_texture_subresources(list, &tex, is_ds, &subs);
                    if pre_subresources.is_empty() {
                        flags |= FLAG_INCOMPLETE_INPUT;
                    }
                    CapturedTableEntryKind::TextureSrv(CapturedTextureView {
                        resource_key: Arc::as_ptr(&tex) as u64,
                        dimension: d.Dimension.0 as u32,
                        width: d.Width,
                        height: d.Height,
                        depth_or_array: d.DepthOrArraySize,
                        mip_levels: d.MipLevels,
                        resource_format: d.Format.0 as u32,
                        view_desc_words: host_words.unwrap_or([0; 10]),
                        pre_subresources,
                        post_subresources: Vec::new(),
                    })
                } else {
                    flags |= FLAG_INCOMPLETE_INPUT;
                    CapturedTableEntryKind::Null
                }
            }
            View::Unordered(r, _, desc_words)
                if crate::resource::buffer_bytes(*r as This).is_none() =>
            {
                if let Some((tex, is_ds)) = host_texture_for(*r, true) {
                    // SAFETY: live texture.
                    let d = unsafe { tex.texture.GetDesc() };
                    let host_words = desc_words.as_ref().map(|w| {
                        let uav = crate::descriptor::host::uav_desc(w);
                        let mut words = crate::descriptor::host::view_words(&uav);
                        // If a depth texture resolved to its colour twin, replace any
                        // depth format in the UAV desc with the twin's own format.
                        if matches!(words[0], 20 | 40 | 45 | 55) {
                            words[0] = d.Format.0 as u32;
                        }
                        words
                    });
                    let subs = subresources_for_view(&d, host_words.as_ref(), true);
                    let pre_subresources = record_texture_subresources(list, &tex, is_ds, &subs);
                    table_uav_tex_outputs.push((
                        te_idx,
                        PendingTextureOutput {
                            tex: tex.clone(),
                            depth_stencil: is_ds,
                            subresources: subs,
                        },
                    ));
                    CapturedTableEntryKind::TextureUav(CapturedTextureView {
                        resource_key: Arc::as_ptr(&tex) as u64,
                        dimension: d.Dimension.0 as u32,
                        width: d.Width,
                        height: d.Height,
                        depth_or_array: d.DepthOrArraySize,
                        mip_levels: d.MipLevels,
                        resource_format: d.Format.0 as u32,
                        view_desc_words: host_words.unwrap_or([0; 10]),
                        pre_subresources,
                        post_subresources: Vec::new(),
                    })
                } else {
                    flags |= FLAG_INCOMPLETE_OUTPUT;
                    CapturedTableEntryKind::Null
                }
            }
            other => {
                // Buffer SRV / Buffer UAV (object-backed or placed).
                let is_uav = matches!(other, View::Unordered(..) | View::Placed(true, ..));
                let stride_word = crate::descriptor::host::view_stride_word(other);
                let (format, raw, num_elements) = match other {
                    View::Shader(_, Some(w)) => {
                        let d = crate::descriptor::host::srv_desc(w);
                        // SAFETY: buffer SRV union member.
                        let b = unsafe { d.Anonymous.Buffer };
                        let is_raw = d.Format == DXGI_FORMAT_UNKNOWN
                            || (b.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0);
                        (d.Format.0 as u32, is_raw, b.NumElements)
                    }
                    View::Unordered(_, _, Some(w)) => {
                        let d = crate::descriptor::host::uav_desc(w);
                        // SAFETY: buffer UAV union member.
                        let b = unsafe { d.Anonymous.Buffer };
                        let is_raw = d.Format == DXGI_FORMAT_UNKNOWN
                            || (b.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0);
                        (d.Format.0 as u32, is_raw, b.NumElements)
                    }
                    View::Placed(u, _, w) => {
                        let words: &[u32; 10] = w[..10].try_into().unwrap();
                        if *u {
                            let d = crate::descriptor::host::uav_desc(words);
                            let b = unsafe { d.Anonymous.Buffer };
                            let is_raw = d.Format == DXGI_FORMAT_UNKNOWN
                                || (b.Flags.0 & D3D12_BUFFER_UAV_FLAG_RAW.0 != 0);
                            (d.Format.0 as u32, is_raw, b.NumElements)
                        } else {
                            let d = crate::descriptor::host::srv_desc(words);
                            let b = unsafe { d.Anonymous.Buffer };
                            let is_raw = d.Format == DXGI_FORMAT_UNKNOWN
                                || (b.Flags.0 & D3D12_BUFFER_SRV_FLAG_RAW.0 != 0);
                            (d.Format.0 as u32, is_raw, b.NumElements)
                        }
                    }
                    _ => (0, true, 0),
                };
                if let Some((found, view_addr, view_len)) = crate::descriptor::host::buffer_copy(other) {
                    let shadow = found.shared();
                    let raw_off = shadow.offset(view_addr);
                    let shift = if raw { (raw_off & 15) as u32 } else { 0 };
                    let aligned_off = raw_off - u64::from(shift);
                    let wanted = view_len.saturating_add(u64::from(shift));
                    let avail = shadow.left(view_addr).saturating_add(u64::from(shift));
                    let bounded = wanted.min(avail);
                    let copy_len = if bounded > MAX_BUFFER_BYTES {
                        flags |= FLAG_TRUNCATED_BUFFER;
                        MAX_BUFFER_BYTES
                    } else {
                        bounded
                    };
                    let pre = record_buffer_copy(list, &shadow.buffer, aligned_off, copy_len);
                    if pre.is_none() {
                        flags |= FLAG_INCOMPLETE_INPUT;
                    }
                    let eff_num_elements = if raw {
                        (copy_len.div_ceil(4)) as u32
                    } else {
                        num_elements
                    };
                    let bvd = CapturedBufferView {
                        resource_key: (Arc::as_ptr(&shadow) as u64) ^ aligned_off.rotate_left(17),
                        format: if raw { 0 } else { format },
                        raw,
                        stride_word,
                        shift,
                        first_element: 0,
                        num_elements: eff_num_elements,
                        byte_len: copy_len,
                        pre,
                        post: None,
                    };
                    if is_uav {
                        table_uav_buf_outputs.push((
                            te_idx,
                            PendingBufferOutput {
                                index: te_idx,
                                shadow,
                                offset: aligned_off,
                                len: copy_len,
                            },
                        ));
                        CapturedTableEntryKind::BufferUav(bvd)
                    } else {
                        CapturedTableEntryKind::BufferSrv(bvd)
                    }
                } else {
                    if is_uav {
                        flags |= FLAG_INCOMPLETE_OUTPUT;
                    } else {
                        flags |= FLAG_INCOMPLETE_INPUT;
                    }
                    CapturedTableEntryKind::Null
                }
            }
        };

        table_entries.push(CapturedTableEntry {
            table_slot,
            entry_index,
            kind,
        });
    }

    // Complete pre-dispatch copies before the compute shader executes.
    crate::barriers::wait(list, crate::barriers::Wait::CopyAfter);

    let list_id = list.id();
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    let entry = st.pending_by_list.entry(list_id).or_default();
    let pos_in_list = entry.len() as u32;
    entry.push(CapturedDispatch {
        id: dispatch_id,
        program_idx,
        groups,
        list_id,
        pos_in_list,
        submission: 0,
        in_submission: 0,
        flags,
        root_constants: input.root_constants,
        root_cbvs,
        root_srvs,
        root_uavs,
        table_entries,
    });

    Some(ReplayToken {
        list_id,
        dispatch_id,
        root_uav_outputs,
        table_uav_buf_outputs,
        table_uav_tex_outputs,
    })
}

/// Records post-dispatch UAV output copies on `list` right after `list.list.Dispatch`.
pub(crate) fn after(list: &HostList, token: ReplayToken) {
    if token.root_uav_outputs.is_empty()
        && token.table_uav_buf_outputs.is_empty()
        && token.table_uav_tex_outputs.is_empty()
    {
        return;
    }
    // Wait for the compute shader's UAV writes to be visible to copy-source.
    crate::barriers::wait(list, crate::barriers::Wait::CopyBefore);

    let mut root_posts: Vec<(usize, Option<PayloadRef>)> =
        Vec::with_capacity(token.root_uav_outputs.len());
    for out in &token.root_uav_outputs {
        let p = record_buffer_copy(list, &out.shadow.buffer, out.offset, out.len);
        root_posts.push((out.index, p));
    }

    let mut buf_posts: Vec<(usize, Option<PayloadRef>)> =
        Vec::with_capacity(token.table_uav_buf_outputs.len());
    for (te_idx, out) in &token.table_uav_buf_outputs {
        let p = record_buffer_copy(list, &out.shadow.buffer, out.offset, out.len);
        buf_posts.push((*te_idx, p));
    }

    let mut tex_posts: Vec<(usize, Vec<CapturedSubresource>)> =
        Vec::with_capacity(token.table_uav_tex_outputs.len());
    for (te_idx, out) in &token.table_uav_tex_outputs {
        let subs = record_texture_subresources(list, &out.tex, out.depth_stencil, &out.subresources);
        tex_posts.push((*te_idx, subs));
    }

    // Complete post-dispatch copies before subsequent title commands overwrite the UAVs.
    crate::barriers::wait(list, crate::barriers::Wait::CopyAfter);

    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    let Some(disp) = st
        .pending_by_list
        .get_mut(&token.list_id)
        .and_then(|v| v.iter_mut().rev().find(|d| d.id == token.dispatch_id))
    else {
        return;
    };
    for (idx, p) in root_posts {
        if let Some(rb) = disp.root_uavs.get_mut(idx) {
            if p.is_none() {
                disp.flags |= FLAG_INCOMPLETE_OUTPUT;
            }
            rb.post = p;
        }
    }
    for (te_idx, p) in buf_posts {
        if let Some(CapturedTableEntry {
            kind: CapturedTableEntryKind::BufferUav(b),
            ..
        }) = disp.table_entries.get_mut(te_idx)
        {
            if p.is_none() {
                disp.flags |= FLAG_INCOMPLETE_OUTPUT;
            }
            b.post = p;
        }
    }
    for (te_idx, subs) in tex_posts {
        if let Some(CapturedTableEntry {
            kind: CapturedTableEntryKind::TextureUav(t),
            ..
        }) = disp.table_entries.get_mut(te_idx)
        {
            if subs.is_empty() {
                disp.flags |= FLAG_INCOMPLETE_OUTPUT;
            }
            t.post_subresources = subs;
        }
    }
}

/// Called from `HostList::submitted` when `list` is submitted to the GPU.
pub(crate) fn submitted(list: &HostList) {
    if !is_enabled() {
        return;
    }
    let ordinal = crate::host::started();
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    let Some(mut dispatches) = st.pending_by_list.remove(&list.id()) else {
        return;
    };
    if st.in_submission.0 != ordinal {
        st.in_submission = (ordinal, 0);
    }
    let in_sub = st.in_submission.1;
    st.in_submission.1 += 1;
    for d in &mut dispatches {
        d.submission = ordinal;
        d.in_submission = in_sub;
    }
    st.submitted_dispatches.extend(dispatches);
}

/// Called once per presented frame from `queue.rs::present`.
pub(crate) fn on_present(frame: u64, total_draws: u64) {
    if !is_enabled() {
        return;
    }
    let Some(cfg) = config() else {
        ENABLED.store(false, Ordering::Relaxed);
        return;
    };

    let flush_job = {
        let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
        let frame_draws = total_draws.saturating_sub(st.last_draws);
        st.last_draws = total_draws;

        if st.world_started_at.is_none() && frame_draws >= WORLD_DRAW_THRESHOLD {
            st.world_started_at = Some(Instant::now());
            tracing::info!(
                frame,
                trigger = %cfg.selector,
                "replay capture: world started (draws >= {WORLD_DRAW_THRESHOLD})"
            );
        }

        match st.phase {
            Phase::Waiting => {
                let next_frame = frame + 1;
                let should_arm = match cfg.selector {
                    FrameSelector::ExactFrame(n) => next_frame >= n,
                    FrameSelector::AfterWorldSeconds(secs) => st
                        .world_started_at
                        .is_some_and(|t| t.elapsed() >= Duration::from_secs(secs)),
                };
                if should_arm {
                    st.phase = Phase::Armed {
                        target_frame: next_frame,
                    };
                    CAPTURING.store(true, Ordering::Release);
                    tracing::info!(
                        target_frame = next_frame,
                        folder = %cfg.folder.display(),
                        "replay capture: armed for frame {next_frame}"
                    );
                }
                None
            }
            Phase::Armed { target_frame } => {
                if frame >= target_frame {
                    CAPTURING.store(false, Ordering::Release);
                    let closing_ordinal = crate::host::started();
                    st.phase = Phase::Draining {
                        target_frame,
                        closing_ordinal,
                        closed_at_frame: frame,
                    };
                    tracing::info!(
                        frame = target_frame,
                        closing_ordinal,
                        submitted = st.submitted_dispatches.len(),
                        "replay capture: frame {target_frame} closed; waiting for GPU readback"
                    );
                }
                None
            }
            Phase::Draining {
                target_frame,
                closing_ordinal,
                closed_at_frame,
            } => {
                let finished = crate::host::finished();
                let timed_out = frame.saturating_sub(closed_at_frame) >= DRAIN_TIMEOUT_FRAMES;
                if finished >= closing_ordinal || timed_out {
                    if timed_out && finished < closing_ordinal {
                        tracing::warn!(
                            finished,
                            closing_ordinal,
                            "replay capture: GPU drain timed out; writing completed submissions"
                        );
                    }
                    st.phase = Phase::Done;
                    ENABLED.store(false, Ordering::Relaxed);
                    let chunks = std::mem::take(&mut st.pool.chunks);
                    st.pool.total_bytes = 0;
                    let programs = std::mem::take(&mut st.programs);
                    let containers = std::mem::take(&mut st.program_containers);
                    let dispatches = std::mem::take(&mut st.submitted_dispatches);
                    st.pending_by_list.clear();
                    Some((cfg.folder.clone(), target_frame, chunks, programs, containers, dispatches))
                } else {
                    None
                }
            }
            Phase::Done => None,
        }
    };

    if let Some((folder, target_frame, chunks, programs, containers, dispatches)) = flush_job {
        let spawn_res = std::thread::Builder::new()
            .name("replay-writer".into())
            .spawn(move || {
                flush_to_disk(folder, target_frame, chunks, programs, containers, dispatches);
            });
        if let Err(e) = spawn_res {
            tracing::warn!(error = %e, "replay capture: failed to spawn writer thread");
        }
    }
}

fn flush_to_disk(
    folder: PathBuf,
    frame: u64,
    chunks: Vec<ReadbackChunk>,
    programs: Vec<ProgramEntry>,
    containers: BTreeMap<String, Vec<u8>>,
    mut dispatches: Vec<CapturedDispatch>,
) {
    // Map every readback chunk once (read-only) while extracting payloads.
    let mut mapped: Vec<Option<(*const u8, usize)>> = Vec::with_capacity(chunks.len());
    for ch in &chunks {
        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let range = D3D12_RANGE {
            Begin: 0,
            End: ch.used as usize,
        };
        // SAFETY: GPU work up to `closing_ordinal` has retired; read-only map.
        let ok = unsafe { ch.buffer.Map(0, Some(&range), Some(&mut ptr)) }.is_ok();
        mapped.push(ok.then_some((ptr.cast::<u8>(), ch.used as usize)));
    }

    let mut blobs: BTreeMap<[u8; 32], Vec<u8>> = BTreeMap::new();
    let mut resolve_payload = |pref: Option<PayloadRef>| -> Option<[u8; 32]> {
        let pref = pref?;
        let data = match pref {
            PayloadRef::Inline(v) => v,
            PayloadRef::Gpu {
                chunk,
                offset,
                len,
                tex_strip,
            } => {
                let (base, used) = mapped.get(chunk).and_then(|m| *m)?;
                let start = offset as usize;
                let end = start.checked_add(len)?;
                if end > used {
                    return None;
                }
                // SAFETY: `[start..end]` lies inside the mapped readback range.
                let slice = unsafe { std::slice::from_raw_parts(base.add(start), len) };
                match tex_strip {
                    Some(ts) => format::strip_row_pitch(
                        slice,
                        ts.row_pitch,
                        ts.row_bytes,
                        ts.num_rows,
                        ts.depth,
                    ),
                    None => slice.to_vec(),
                }
            }
        };
        let digest = *blake3::hash(&data).as_bytes();
        blobs.entry(digest).or_insert(data);
        Some(digest)
    };

    dispatches.sort_by_key(|d| (d.submission, d.in_submission, d.pos_in_list));

    let mut records = Vec::with_capacity(dispatches.len());
    for (seq, d) in dispatches.into_iter().enumerate() {
        let root_cbvs = d
            .root_cbvs
            .into_iter()
            .map(|b| RootBuffer {
                slot: b.slot,
                bias: b.bias,
                byte_len: b.byte_len,
                pre_blob: resolve_payload(b.pre),
                post_blob: None,
            })
            .collect();
        let root_srvs = d
            .root_srvs
            .into_iter()
            .map(|b| RootBuffer {
                slot: b.slot,
                bias: b.bias,
                byte_len: b.byte_len,
                pre_blob: resolve_payload(b.pre),
                post_blob: None,
            })
            .collect();
        let root_uavs = d
            .root_uavs
            .into_iter()
            .map(|b| RootBuffer {
                slot: b.slot,
                bias: b.bias,
                byte_len: b.byte_len,
                pre_blob: resolve_payload(b.pre),
                post_blob: resolve_payload(b.post),
            })
            .collect();
        let table_entries = d
            .table_entries
            .into_iter()
            .map(|te| {
                let kind = match te.kind {
                    CapturedTableEntryKind::Null => TableEntryKind::Null,
                    CapturedTableEntryKind::Cbv { byte_len, pre } => TableEntryKind::Cbv {
                        byte_len,
                        pre_blob: resolve_payload(pre),
                    },
                    CapturedTableEntryKind::BufferSrv(b) => {
                        TableEntryKind::BufferSrv(BufferViewData {
                            resource_key: b.resource_key,
                            format: b.format,
                            raw: b.raw,
                            stride_word: b.stride_word,
                            shift: b.shift,
                            first_element: b.first_element,
                            num_elements: b.num_elements,
                            byte_len: b.byte_len,
                            pre_blob: resolve_payload(b.pre),
                            post_blob: None,
                        })
                    }
                    CapturedTableEntryKind::BufferUav(b) => {
                        TableEntryKind::BufferUav(BufferViewData {
                            resource_key: b.resource_key,
                            format: b.format,
                            raw: b.raw,
                            stride_word: b.stride_word,
                            shift: b.shift,
                            first_element: b.first_element,
                            num_elements: b.num_elements,
                            byte_len: b.byte_len,
                            pre_blob: resolve_payload(b.pre),
                            post_blob: resolve_payload(b.post),
                        })
                    }
                    CapturedTableEntryKind::TextureSrv(t) => {
                        let pre_subresources = t
                            .pre_subresources
                            .into_iter()
                            .filter_map(|s| {
                                let blob = resolve_payload(Some(s.payload))?;
                                Some(SubresourceData {
                                    subresource: s.subresource,
                                    width: s.width,
                                    height: s.height,
                                    depth: s.depth,
                                    row_bytes: s.row_bytes,
                                    num_rows: s.num_rows,
                                    footprint_format: s.footprint_format,
                                    blob,
                                })
                            })
                            .collect();
                        TableEntryKind::TextureSrv(TextureViewData {
                            resource_key: t.resource_key,
                            dimension: t.dimension,
                            width: t.width,
                            height: t.height,
                            depth_or_array: t.depth_or_array,
                            mip_levels: t.mip_levels,
                            resource_format: t.resource_format,
                            view_desc_words: t.view_desc_words,
                            pre_subresources,
                            post_subresources: Vec::new(),
                        })
                    }
                    CapturedTableEntryKind::TextureUav(t) => {
                        let pre_subresources = t
                            .pre_subresources
                            .into_iter()
                            .filter_map(|s| {
                                let blob = resolve_payload(Some(s.payload))?;
                                Some(SubresourceData {
                                    subresource: s.subresource,
                                    width: s.width,
                                    height: s.height,
                                    depth: s.depth,
                                    row_bytes: s.row_bytes,
                                    num_rows: s.num_rows,
                                    footprint_format: s.footprint_format,
                                    blob,
                                })
                            })
                            .collect();
                        let post_subresources = t
                            .post_subresources
                            .into_iter()
                            .filter_map(|s| {
                                let blob = resolve_payload(Some(s.payload))?;
                                Some(SubresourceData {
                                    subresource: s.subresource,
                                    width: s.width,
                                    height: s.height,
                                    depth: s.depth,
                                    row_bytes: s.row_bytes,
                                    num_rows: s.num_rows,
                                    footprint_format: s.footprint_format,
                                    blob,
                                })
                            })
                            .collect();
                        TableEntryKind::TextureUav(TextureViewData {
                            resource_key: t.resource_key,
                            dimension: t.dimension,
                            width: t.width,
                            height: t.height,
                            depth_or_array: t.depth_or_array,
                            mip_levels: t.mip_levels,
                            resource_format: t.resource_format,
                            view_desc_words: t.view_desc_words,
                            pre_subresources,
                            post_subresources,
                        })
                    }
                    CapturedTableEntryKind::Sampler(s) => TableEntryKind::Sampler(s),
                };
                TableEntry {
                    table_slot: te.table_slot,
                    entry_index: te.entry_index,
                    kind,
                }
            })
            .collect();

        records.push(DispatchRecord {
            dispatch_id: seq as u32,
            program_idx: d.program_idx,
            groups: d.groups,
            submission: d.submission,
            list_id: d.list_id,
            flags: d.flags,
            root_constants: d.root_constants,
            root_cbvs,
            root_srvs,
            root_uavs,
            table_entries,
        });
    }

    // Unmap and release readback buffers before disk I/O finishes.
    for (ch, m) in chunks.iter().zip(&mapped) {
        if m.is_some() {
            let empty = D3D12_RANGE { Begin: 0, End: 0 };
            // SAFETY: matching `Unmap` for `Map` above (no CPU writes).
            unsafe { ch.buffer.Unmap(0, Some(&empty)) };
        }
    }
    drop(chunks);

    let program_count = programs.len();
    let dispatch_count = records.len();
    let blob_count = blobs.len();
    let blob_bytes: usize = blobs.values().map(Vec::len).sum();
    let manifest = Manifest {
        frame,
        flags: 0,
        programs,
        dispatches: records,
    };

    match format::write_bundle(&folder, &manifest, &containers, &blobs) {
        Ok(()) => {
            tracing::info!(
                frame,
                programs = program_count,
                dispatches = dispatch_count,
                blobs = blob_count,
                blob_mib = format_args!("{:.1}", blob_bytes as f64 / (1024.0 * 1024.0)),
                folder = %folder.display(),
                "replay capture: wrote compute frame bundle"
            );
        }
        Err(e) => {
            tracing::error!(
                error = %e,
                folder = %folder.display(),
                "replay capture: failed to write bundle"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_folder_defaults_off_and_honors_alias() {
        let os = OsStr::new;
        assert_eq!(parse_capture_folder(None, None), None);
        assert_eq!(parse_capture_folder(Some(os("")), None), None);
        assert_eq!(parse_capture_folder(Some(os("0")), None), None);
        assert_eq!(parse_capture_folder(Some(os("off")), None), None);
        assert_eq!(
            parse_capture_folder(Some(os(r"E:\vt\tmp\cap")), None),
            Some(PathBuf::from(r"E:\vt\tmp\cap"))
        );
        assert_eq!(
            parse_capture_folder(None, Some(os(r"E:\vt\tmp\cap2"))),
            Some(PathBuf::from(r"E:\vt\tmp\cap2"))
        );
        // XIAOHU_ takes precedence over VICTORY_.
        assert_eq!(
            parse_capture_folder(Some(os(r"E:\a")), Some(os(r"E:\b"))),
            Some(PathBuf::from(r"E:\a"))
        );
    }

    #[test]
    fn frame_selector_defaults_to_60s_and_parses_frames_and_seconds() {
        let os = OsStr::new;
        assert_eq!(
            parse_frame_selector(None, None).unwrap(),
            FrameSelector::AfterWorldSeconds(60)
        );
        assert_eq!(
            parse_frame_selector(Some(os("1200")), None).unwrap(),
            FrameSelector::ExactFrame(1200)
        );
        assert_eq!(
            parse_frame_selector(None, Some(os("45s"))).unwrap(),
            FrameSelector::AfterWorldSeconds(45)
        );
        assert_eq!(
            parse_frame_selector(Some(os("0S")), None).unwrap(),
            FrameSelector::AfterWorldSeconds(0)
        );
        assert!(parse_frame_selector(Some(os("0")), None).is_err());
        assert!(parse_frame_selector(Some(os("bogus")), None).is_err());
    }
}
