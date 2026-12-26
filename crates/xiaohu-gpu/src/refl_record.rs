//! Records what the ray-traced reflections are made of, frame after frame,
//! from a button of the settings menu: to find out off line where a flicker
//! comes from (reflections, diffuse light or upscaler) and to tune
//! [`crate::refl_calm`] on it.
//!
//! [`start`] checks that there is something to record; a thread of its own
//! then measures the images, makes the buffers, asks by a notice on the
//! screen to stand still and later to turn the camera ([`STILL`] and
//! [`TURNING`] frames), and writes each frame's images to a file as soon as
//! the card has made them. Three streams, each from the list the title
//! records it on ([`Stream`]):
//! - the opaque surfaces' reflections: depth, motion vectors, normal and
//!   roughness, the title's image before our pass and after it, the rays'
//!   lengths, and the camera;
//! - the light the screen's probes give: the diffuse, and the glow of
//!   surfaces too rough for rays;
//! - the upscaler's input and output, its jitter and its exposure.
//!
//! The card writes straight into buffers in system memory. A buffer goes to
//! the writer when the list that filled it is reset, thus after it has run,
//! and is used again once written. Where a stream finds no free buffer the
//! frame is left out of it and counted; the title never waits.
//!
//! [`start_picture`] (`XIAOHU_AT="7100 picture=record"`) is the same for the
//! test of the picture inside one run: one part of [`PICTURE_FRAMES`] frames,
//! no notices, no light, and of each frame only what that test reads
//! ([`Kind::keeps`]: depth, vectors, camera, the upscaler's output), about
//! half the bytes. Every line of the index has `turn`, the render thread's
//! own number of the frame (the streams are matched by it: `frame` is the
//! count of the presents, which moves in the middle of a recording), and
//! `brain` and `rest` (`crate::brain_marks`).
//!
//! At most [`MOST_BYTES`] on disk, less where the disk or the memory has
//! less room (fewer frames then), into the folder `XIAOHU_REFL_RECORD_DIR`
//! names or `reflections` in the data folder. Each file starts with
//! [`HEAD`] bytes: the stamps of the passes that ran, and at byte 16 the
//! upscaler's exposure. `index.jsonl` has a line for each with its planes.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, s};

use crate::host::{HostList, host};

/// Frames recorded of a still camera and of a turning one, at most.
const STILL: u32 = 30;
const TURNING: u32 = 60;
/// Fewer frames than this tell nothing.
const LEAST: u32 = 12;
/// Of all files.
const MOST_BYTES: u64 = 3_000_000_000;
/// Left free on the disk, and in memory.
const DISK_SPARE: u64 = 1 << 30;
const MEMORY_SPARE: u64 = 3 << 29;
/// Ahead of the planes in a buffer and its file.
const HEAD: u64 = 256;
/// Frames of [`start_picture`] unless `XIAOHU_REFL_RECORD_FRAMES` says
/// otherwise, and the most it may say.
const PICTURE_FRAMES: u32 = 240;
const PICTURE_FRAMES_MOST: u32 = 900;
/// Left free on the disk by it: other runs need room as well.
const PICTURE_DISK_SPARE: u64 = 40 << 30;

/// What is recorded, and for whom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// All there is of the reflections, for [`crate::refl_calm`].
    Reflections,
    /// What the test of the picture inside one run reads.
    Picture,
}

impl Kind {
    /// Whether `plane` of a stream goes into the file.
    fn keeps(self, plane: &str) -> bool {
        self == Kind::Reflections || matches!(plane, "depth" | "vectors" | "output")
    }

    fn records(self, stream: Stream) -> bool {
        self == Kind::Reflections || stream != Stream::Light
    }
}

/// `XIAOHU_REFL_RECORD_FRAMES`.
fn picture_frames(value: Option<&str>) -> u32 {
    value
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|n| *n > 0)
        .map_or(PICTURE_FRAMES, |n| n.clamp(LEAST, PICTURE_FRAMES_MOST))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
enum Stream {
    Reflections = 0,
    Light = 1,
    Upscaled = 2,
}
const STREAMS: usize = 3;

impl Stream {
    const ALL: [Stream; STREAMS] = [Stream::Reflections, Stream::Light, Stream::Upscaled];

    fn name(self) -> &'static str {
        ["reflections", "light", "upscaled"][self as usize]
    }

    /// Its planes for images of `[w, h, output w, output h]`: name, size.
    /// Four bytes a pixel each.
    fn planes(self, [w, h, ow, oh]: [u32; 4]) -> Vec<(&'static str, [u32; 2])> {
        match self {
            Stream::Reflections => vec![
                ("depth", [w, h]),
                ("vectors", [w, h]),
                ("surface", [w, h]),
                ("before", [w, h]),
                ("lengths", [w.div_ceil(2), h.div_ceil(2)]),
                ("after", [w, h]),
            ],
            Stream::Light => vec![("light", [w, h]), ("glow", [w, h])],
            Stream::Upscaled => vec![("input", [w, h]), ("output", [ow, oh])],
        }
    }

    /// Of a buffer the pieces that go into the file for `kind`: each with
    /// its first byte in the buffer, its length and its first byte there.
    fn pieces(self, size: [u32; 4], kind: Kind) -> Vec<Piece> {
        let (_, starts) = self.layout(size);
        let mut at = HEAD;
        let mut pieces = Vec::new();
        for ((name, size), from) in self.planes(size).into_iter().zip(starts) {
            if kind.keeps(name) {
                let len = 4 * u64::from(size[0]) * u64::from(size[1]);
                pieces.push(Piece { name, size, from, len, at });
                at += len;
            }
        }
        pieces
    }

    /// Bytes of a buffer, and the first byte of each plane.
    fn layout(self, size: [u32; 4]) -> (u64, Vec<u64>) {
        let mut at = HEAD;
        let starts = self
            .planes(size)
            .iter()
            .map(|(_, [w, h])| {
                let start = at;
                at += 4 * u64::from(*w) * u64::from(*h);
                start
            })
            .collect();
        (at, starts)
    }
}

/// A plane on its way from a buffer into a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Piece {
    name: &'static str,
    size: [u32; 2],
    from: u64,
    len: u64,
    at: u64,
}

/// What the hooks are to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Phase {
    Idle = 0,
    /// Say what size the images have.
    Measuring = 1,
    /// Between the parts: nothing.
    Waiting = 2,
    Still = 3,
    Turning = 4,
}

static PHASE: AtomicU8 = AtomicU8::new(Phase::Idle as u8);

fn phase() -> Phase {
    match PHASE.load(Relaxed) {
        1 => Phase::Measuring,
        2 => Phase::Waiting,
        3 => Phase::Still,
        4 => Phase::Turning,
        _ => Phase::Idle,
    }
}

/// Whether the hooks have something to do: a load on the draw path.
#[inline]
pub(crate) fn wants() -> bool {
    !matches!(phase(), Phase::Idle | Phase::Waiting)
}

/// A buffer the card writes and the processor reads.
struct Buffer {
    resource: ID3D12Resource,
    data: *mut u8,
    size: u64,
    /// Its place among its stream's: the views of the upscaler's hook.
    number: u32,
}
// SAFETY: D3D12 objects are free-threaded; `data` is the resource's own
// mapping, read only once the card is done with it, by the one thread that
// has the buffer.
unsafe impl Send for Buffer {}

impl Buffer {
    fn make(device: &ID3D12Device, size: u64, number: u32) -> windows::core::Result<Buffer> {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: plain creation of a buffer the processor maps, whole.
        let resource = unsafe {
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)?;
            let made = made.ok_or_else(windows::core::Error::empty)?;
            made.Map(0, None, Some(&mut data))?;
            made
        };
        crate::hostmem::committed(crate::hostmem::Pool::Diagnostics, &heap, &resource);
        Ok(Buffer { resource, data: data.cast(), size, number })
    }

    /// The whole of it.
    ///
    /// # Safety
    /// No list that writes it may still run.
    unsafe fn bytes(&self) -> &[u8] {
        // SAFETY: mapped for the resource's life, `size` bytes; the caller
        // has the rest.
        unsafe { std::slice::from_raw_parts(self.data, self.size as usize) }
    }
}

/// A frame of a stream, on its way through a list.
struct Shot {
    stream: Stream,
    phase: Phase,
    /// Which of the stream's frames, from 1; also the stamp of its passes.
    number: u32,
    /// The present it was recorded for.
    frame: u64,
    /// The render thread's number of the frame, and what the brain did in it.
    turn: u64,
    mark: crate::brain_marks::Mark,
    buffer: Buffer,
    /// Passes that were recorded for it, each with a stamp of its own.
    passes: u32,
    /// More for its line of the index: `, "name": value` for each.
    more: String,
}

/// Held by the list: hands the shot to the writer when the list lets it go.
struct Held {
    shot: Option<Shot>,
    to: Sender<Shot>,
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(shot) = self.shot.take() {
            // (No writer any more: the buffer goes with the shot.)
            let _ = self.to.send(shot);
        }
    }
}

/// The recording under way.
struct Recording {
    sizes: [Option<[u32; 4]>; STREAMS],
    free: [Vec<Buffer>; STREAMS],
    /// Frames still to take in this part, taken so far, and left out for
    /// want of a buffer.
    left: [u32; STREAMS],
    taken: [u32; STREAMS],
    missed: [u32; STREAMS],
    to: Sender<Shot>,
}

static RECORDING: Mutex<Option<Recording>> = Mutex::new(None);

fn recording() -> std::sync::MutexGuard<'static, Option<Recording>> {
    RECORDING.lock().unwrap_or_else(|e| e.into_inner())
}

/// The next shot of `stream`, whose images have `size`. None: not now.
fn take(stream: Stream, size: [u32; 4]) -> Option<(Shot, Sender<Shot>)> {
    let phase = phase();
    let mut recording = recording();
    let r = recording.as_mut()?;
    let at = stream as usize;
    match phase {
        Phase::Measuring => {
            // The largest: another view of another size may be drawn too.
            let area = |s: [u32; 4]| u64::from(s[0]) * u64::from(s[1]);
            if r.sizes[at].is_none_or(|s| area(size) > area(s)) {
                r.sizes[at] = Some(size);
            }
            return None;
        }
        Phase::Still | Phase::Turning => {}
        Phase::Idle | Phase::Waiting => return None,
    }
    if r.left[at] == 0 || r.sizes[at] != Some(size) {
        return None;
    }
    let Some(buffer) = r.free[at].pop() else {
        r.missed[at] += 1;
        return None;
    };
    r.left[at] -= 1;
    r.taken[at] += 1;
    let turn = crate::turns::recording();
    let shot = Shot {
        stream,
        phase,
        number: r.taken[at],
        frame: crate::frame::current(),
        turn,
        mark: crate::brain_marks::of(turn),
        buffer,
        passes: 0,
        more: String::new(),
    };
    Some((shot, r.to.clone()))
}

const SHADER: &str = include_str!("refl_record.hlsl");

/// The shader's constants (`cbuffer Constants`).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Constants {
    size: [u32; 2],
    first: u32,
    stamp: u32,
    stamp_at: u32,
    known: u32,
    unused: [u32; 2],
}
const CONSTANTS: u32 = (size_of::<Constants>() / 4) as u32;
const _: () = assert!(CONSTANTS == 8);
/// The shader's `known` where it reads the upscaler's input (over the
/// reflections it is [`crate::refl_calm::known`]).
const KNOWN_EXPOSURE: u32 = 1;

/// The root parameters after the constants and the four images read.
const IMAGE: u32 = 5;
const RECORD: u32 = 6;

/// The upscaler's hook's own views, for each buffer of its stream.
const VIEWS: u32 = 3;

struct Pass {
    root: ID3D12RootSignature,
    before: ID3D12PipelineState,
    image: ID3D12PipelineState,
    written: ID3D12PipelineState,
    given: ID3D12PipelineState,
    /// [`VIEWS`] a buffer of the upscaler's stream.
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

static PASS: OnceLock<Option<Pass>> = OnceLock::new();

fn made() -> Option<&'static Pass> {
    PASS.get().and_then(Option::as_ref)
}

fn make(device: &ID3D12Device) -> windows::core::Result<Pass> {
    let compile = |entry| crate::host::compile(SHADER, entry, s!("cs_5_1"));
    let before = compile(s!("before"))?;
    let root = crate::root_sig_fallback::create_root_signature_or_text(device, &before, SHADER)?;
    let pipeline = |code: &[u8]| {
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the description never releases.
            pRootSignature: unsafe { std::mem::transmute_copy(&root) },
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        };
        let _igc = crate::intelgen::igc_lock();
        // SAFETY: `root` and `code` live through the call.
        crate::host::own_pipeline(unsafe { device.CreateComputePipelineState(&desc) }, "recording the reflections")
    };
    let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
    // SAFETY: plain creation of a heap, and queries of it.
    let (views, cpu, gpu, step) = unsafe {
        let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: kind,
            NumDescriptors: (STILL + TURNING) * VIEWS,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        })?;
        let (cpu, gpu) = (views.GetCPUDescriptorHandleForHeapStart().ptr, views.GetGPUDescriptorHandleForHeapStart().ptr);
        (views, cpu, gpu, device.GetDescriptorHandleIncrementSize(kind))
    };
    Ok(Pass {
        before: pipeline(&before)?,
        image: pipeline(&compile(s!("image"))?)?,
        written: pipeline(&compile(s!("written"))?)?,
        given: pipeline(&compile(s!("given"))?)?,
        root,
        views,
        cpu,
        gpu,
        step,
    })
}

/// Records one of our passes for `shot` over images of `size`, into the
/// planes from byte `first`. The list has our heap or the title's set.
fn run(
    list: &HostList,
    pass: &Pass,
    pipeline: &ID3D12PipelineState,
    shot: &mut Shot,
    (size, first, known): ([u32; 2], u64, u32),
    tables: &[(u32, D3D12_GPU_DESCRIPTOR_HANDLE)],
) {
    let constants =
        Constants { size, first: first as u32, stamp: shot.number, stamp_at: 4 * shot.passes, known, unused: [0; 2] };
    shot.passes += 1;
    let l = &list.list;
    crate::cardzones::own(list, "layer: recording the reflections");
    crate::barriers::uav_wait(list);
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_compute(list);
    // SAFETY: an open list; our root signature with every table the entry
    // reads set to live views; the buffer has room for the planes
    // (`Stream::layout`) and lives until the list lets the shot go.
    unsafe {
        l.SetComputeRootSignature(&pass.root);
        l.SetPipelineState(pipeline);
        l.SetComputeRoot32BitConstants(0, CONSTANTS, (&raw const constants).cast(), 0);
        for (at, table) in tables {
            l.SetComputeRootDescriptorTable(*at, *table);
        }
        l.SetComputeRootUnorderedAccessView(RECORD, shot.buffer.resource.GetGPUVirtualAddress());
        l.Dispatch(size[0].div_ceil(8), size[1].div_ceil(8), 1);
    }
    crate::barriers::uav_wait(list);
}

/// A shot of the reflections between its two passes.
pub(crate) struct Between {
    held: Held,
    size: [u32; 4],
    image: D3D12_GPU_DESCRIPTOR_HANDLE,
}

/// Behind the title's last pass over the opaque surfaces' reflections, ahead
/// of ours: `image` as the title made it, with what [`crate::refl_calm`]
/// reads. `slot`: a free one of the title's `heap`, which the list has set.
/// Replaces the list's compute root signature and pipeline if it returns
/// something, which [`after`] then takes.
pub(crate) fn before(
    list: &HostList,
    heap: &crate::descriptor::host::HostHeap,
    image: &ID3D12Resource,
    [depth, vectors]: [D3D12_GPU_DESCRIPTOR_HANDLE; 2],
    rays: &crate::refl_calm::Rays,
    slot: u32,
) -> Option<Between> {
    let pass = made()?;
    // SAFETY: a live resource.
    let desc = unsafe { image.GetDesc() };
    let size = [desc.Width as u32, desc.Height, 0, 0];
    let (mut shot, to) = take(Stream::Reflections, size)?;
    heap.uav_2d_at(slot, image, DXGI_FORMAT_R32_UINT, 0);
    let image = heap.gpu_handle(slot);
    let known = crate::refl_calm::known(rays);
    let _ = write!(shot.more, r#", "known": {known}, "calm": {}"#, crate::refl_calm::asked());
    if let Some((_, camera)) = &rays.lengths {
        let _ = write!(shot.more, r#", "camera": {:?}"#, camera.numbers());
    }
    let (_, starts) = Stream::Reflections.layout(size);
    let tables = [
        (1, depth),
        (2, vectors),
        (3, rays.surfaces.unwrap_or(depth)),
        (4, rays.lengths.as_ref().map_or(depth, |(lengths, _)| *lengths)),
        (IMAGE, image),
    ];
    run(list, pass, &pass.before, &mut shot, ([size[0], size[1]], starts[0], known), &tables);
    Some(Between { held: Held { shot: Some(shot), to }, size, image })
}

/// Behind our pass (or where it would have run): the image as the title's
/// composite will read it.
pub(crate) fn after(list: &HostList, between: Between) {
    let Between { mut held, size, image } = between;
    if let (Some(pass), Some(shot)) = (made(), held.shot.as_mut()) {
        let (_, starts) = Stream::Reflections.layout(size);
        run(list, pass, &pass.image, shot, ([size[0], size[1]], starts[5], 0), &[(IMAGE, image)]);
    }
    list.hold(Box::new(held));
}

/// Behind the gather of the screen's probes: the diffuse `light` and the
/// `glow` (packed as the reflections), views of the title's heap, which the
/// list has set. False if it recorded nothing.
pub(crate) fn light(
    list: &HostList,
    desc: &D3D12_RESOURCE_DESC,
    light: D3D12_GPU_DESCRIPTOR_HANDLE,
    glow: D3D12_GPU_DESCRIPTOR_HANDLE,
) -> bool {
    let Some(pass) = made() else { return false };
    let size = [desc.Width as u32, desc.Height, 0, 0];
    let Some((mut shot, to)) = take(Stream::Light, size) else { return false };
    let (_, starts) = Stream::Light.layout(size);
    run(list, pass, &pass.written, &mut shot, ([size[0], size[1]], starts[0], 0), &[(IMAGE, light)]);
    run(list, pass, &pass.image, &mut shot, ([size[0], size[1]], starts[1], 0), &[(IMAGE, glow)]);
    list.hold(Box::new(Held { shot: Some(shot), to }));
    true
}

/// An evaluation of the upscaler, in the layouts it takes and leaves its
/// images in (read by compute shaders; the output written by them).
pub(crate) struct Upscaled {
    pub(crate) input: *mut std::ffi::c_void,
    pub(crate) output: *mut std::ffi::c_void,
    /// Null without one.
    pub(crate) exposure: *mut std::ffi::c_void,
    pub(crate) render: [u32; 2],
    pub(crate) jitter: [f32; 2],
    pub(crate) vectors_scale: [f32; 2],
    pub(crate) pre_exposure: f32,
    pub(crate) frame_ms: f32,
    pub(crate) reset: bool,
}

/// Behind an evaluation of the upscaler.
pub(crate) fn upscaled(list: &HostList, state: &mut crate::draw::State, frame: &Upscaled) {
    let (Some(pass), Some(host)) = (made(), host()) else { return };
    // SAFETY: the host textures of the images the title named, alive while
    // the title's resources are, through this call.
    let (input, output, exposure) = unsafe {
        (
            ID3D12Resource::from_raw_borrowed(&frame.input),
            ID3D12Resource::from_raw_borrowed(&frame.output),
            ID3D12Resource::from_raw_borrowed(&frame.exposure),
        )
    };
    let (Some(input), Some(output)) = (input, output) else { return };
    // SAFETY: live resources.
    let (from, into) = unsafe { (input.GetDesc(), output.GetDesc()) };
    let plain = |d: &D3D12_RESOURCE_DESC| {
        d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.DepthOrArraySize == 1 && d.SampleDesc.Count == 1
    };
    if !plain(&from) || !plain(&into) {
        return;
    }
    let Some(into_format) = crate::stabilise::shader_format(&host.device, into.Format) else { return };
    let render = [frame.render[0].min(from.Width as u32), frame.render[1].min(from.Height)];
    let size = [render[0], render[1], into.Width as u32, into.Height];
    if size.contains(&0) {
        return;
    }
    let Some((mut shot, to)) = take(Stream::Upscaled, size) else { return };
    let _ = write!(
        shot.more,
        r#", "jitter": {:?}, "vectors_scale": {:?}, "pre_exposure": {:?}, "frame_ms": {:?}, "reset": {}, "exposure": {}"#,
        frame.jitter,
        frame.vectors_scale,
        frame.pre_exposure,
        frame.frame_ms,
        frame.reset,
        exposure.is_some()
    );
    let first = shot.buffer.number * VIEWS;
    let cpu = |at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + ((first + at) * pass.step) as usize };
    let gpu = |at: u32| D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from((first + at) * pass.step) };
    let read_view = |format| D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: crate::mvfg::read_format(format),
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
    };
    let write_view = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: into_format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
    };
    crate::indirect_coalesce::flush(list);
    // SAFETY: the buffer's own views, which no list still runs with (the
    // buffer was free); live textures; an open list.
    unsafe {
        host.device.CreateShaderResourceView(input, Some(&read_view(from.Format)), cpu(0));
        crate::shows::wrote(cpu(0), Some(input), "as the recorder's view of the upscaler's input");
        let format = exposure.map_or(DXGI_FORMAT_R32_FLOAT, |e| e.GetDesc().Format);
        host.device.CreateShaderResourceView(exposure, Some(&read_view(format)), cpu(1));
        crate::shows::wrote(cpu(1), exposure, "as the recorder's view of the exposure");
        host.device.CreateUnorderedAccessView(output, None::<&ID3D12Resource>, Some(&write_view), cpu(2));
        crate::shows::wrote(cpu(2), Some(output), "as the recorder's view of the upscaled picture");
        list.list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
    }
    let (_, starts) = Stream::Upscaled.layout(size);
    let known = if exposure.is_some() { KNOWN_EXPOSURE } else { 0 };
    run(list, pass, &pass.given, &mut shot, (render, starts[0], known), &[(1, gpu(0)), (2, gpu(1))]);
    run(list, pass, &pass.written, &mut shot, ([size[2], size[3]], starts[1], 0), &[(IMAGE, gpu(2))]);
    list.hold(Box::new(Held { shot: Some(shot), to }));
    state.after_foreign(list);
}

/// What fits: frames of the still and of the turning part, and buffers a
/// stream. `frame`: bytes of one frame of all streams. Err: what is short.
fn plan(frame: u64, disk: Option<u64>, memory: Option<u64>) -> Result<(u32, u32, u32), &'static str> {
    let whole = STILL + TURNING;
    let room = MOST_BYTES.min(disk.map_or(u64::MAX, |d| d.saturating_sub(DISK_SPARE)));
    let frames = (room / frame.max(1)).min(u64::from(whole)) as u32;
    if frames < LEAST {
        return Err("disk space");
    }
    let memory = memory.map_or(u64::MAX, |m| m.saturating_sub(MEMORY_SPARE));
    let buffers = (memory / frame.max(1)).min(u64::from(frames)) as u32;
    if buffers < LEAST {
        return Err("memory");
    }
    let still = (frames * STILL / whole).max(1);
    Ok((still, frames - still, buffers))
}

/// The same for [`start_picture`]: how many of the `wanted` frames, and the
/// buffers a stream. `buffer`: bytes of one frame's buffers of all streams;
/// `file`: of its files.
fn plan_picture(
    wanted: u32,
    buffer: u64,
    file: u64,
    disk: Option<u64>,
    memory: Option<u64>,
) -> Result<(u32, u32), &'static str> {
    let room = disk.map_or(u64::MAX, |d| d.saturating_sub(PICTURE_DISK_SPARE));
    let frames = (room / file.max(1)).min(u64::from(wanted)) as u32;
    if frames < LEAST {
        return Err("disk space");
    }
    let memory = memory.map_or(u64::MAX, |m| m.saturating_sub(MEMORY_SPARE));
    // (No more than there are views for: [`make`].)
    let buffers = (memory / buffer.max(1)).min(u64::from(frames.min(STILL + TURNING))) as u32;
    if buffers < LEAST {
        return Err("memory");
    }
    Ok((frames, buffers))
}

fn folder() -> Option<PathBuf> {
    match std::env::var_os("XIAOHU_REFL_RECORD_DIR").filter(|v| !v.is_empty()) {
        Some(named) => Some(named.into()),
        None => xiaohu_core::config::home_dir().ok().map(|home| home.join("reflections")),
    }
}

/// A folder of its own for this recording, made.
fn make_folder(under: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(under)?;
    for n in 1..1000 {
        let dir = under.join(format!("recording-{n:02}"));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
}

/// Starts a recording. Err: why not, for the menu.
pub fn start() -> Result<(), String> {
    begin(Kind::Reflections)
}

/// Starts a recording for the test of the picture inside one run, without a
/// word on the screen.
pub(crate) fn start_picture() -> Result<(), String> {
    begin(Kind::Picture)
}

fn begin(kind: Kind) -> Result<(), String> {
    if !crate::refl_calm::may_run() {
        return Err("Nothing to record: ray tracing is off.".to_owned());
    }
    let Some(under) = folder() else { return Err("No folder to record into.".to_owned()) };
    let (to, from) = channel();
    {
        let mut now = recording();
        if now.is_some() {
            return Err("A recording is under way.".to_owned());
        }
        *now = Some(Recording {
            sizes: [None; STREAMS],
            free: [const { Vec::new() }; STREAMS],
            left: [0; STREAMS],
            taken: [0; STREAMS],
            missed: [0; STREAMS],
            to,
        });
    }
    let spawned = std::thread::Builder::new().name("xiaohu-refl-record".into()).spawn(move || {
        let said = match record(&under, &from, kind) {
            Ok(said) => {
                tracing::info!("{said}");
                said
            }
            Err(why) => {
                tracing::warn!("{why}");
                why
            }
        };
        PHASE.store(Phase::Idle as u8, Relaxed);
        // The buffers that are free go; one a list still has goes with it.
        *recording() = None;
        if kind == Kind::Reflections {
            crate::overlay::show_notice(said, Duration::from_secs(12));
        }
    });
    spawned.map(|_| ()).map_err(|error| {
        *recording() = None;
        format!("No thread to record on ({error}).")
    })
}

fn say(text: &str, seconds: u64) {
    crate::overlay::show_notice(text, Duration::from_secs(seconds));
}

/// The recording itself, on its own thread: what came of it, in words.
fn record(under: &Path, from: &Receiver<Shot>, kind: Kind) -> Result<String, String> {
    let Some(host) = host() else { return Err("Nothing to record: no picture yet.".to_owned()) };
    if kind == Kind::Reflections {
        say("Recording reflections: getting ready...", 20);
    }
    let made = PASS.get_or_init(|| {
        make(&host.device).inspect_err(|error| tracing::warn!(%error, "the reflections' recorder could not be made")).ok()
    });
    if made.is_none() {
        return Err("Recording failed: its shaders could not be made; see the log.".to_owned());
    }
    PHASE.store(Phase::Measuring as u8, Relaxed);
    // All three come within a few frames where the title draws them at all.
    let begun = Instant::now();
    let mut sizes = loop {
        std::thread::sleep(Duration::from_millis(100));
        let sizes = recording().as_ref().map(|r| r.sizes).unwrap_or_default();
        let waited = begun.elapsed();
        if (sizes.iter().all(Option::is_some) && waited > Duration::from_millis(500)) || waited > Duration::from_secs(3) {
            break sizes;
        }
    };
    PHASE.store(Phase::Waiting as u8, Relaxed);
    if sizes[Stream::Reflections as usize].is_none() {
        return Err("Nothing recorded: no ray-traced reflections are drawn here.".to_owned());
    }
    if kind == Kind::Picture && sizes[Stream::Upscaled as usize].is_none() {
        return Err("Nothing recorded: no upscaler makes the picture.".to_owned());
    }
    for stream in Stream::ALL {
        if !kind.records(stream) {
            sizes[stream as usize] = None;
            // (Then no frame of it is taken: [`take`].)
            if let Some(r) = recording().as_mut() {
                r.sizes[stream as usize] = None;
            }
        }
    }
    let layouts = Stream::ALL.map(|s| sizes[s as usize].map(|size| s.layout(size).0));
    let frame: u64 = layouts.iter().flatten().sum();
    let (disk, memory) = (crate::cache_space::free_bytes(under), crate::host::available_physical_ram());
    let (still, turning, buffers) = match kind {
        Kind::Reflections => plan(frame, disk, memory),
        Kind::Picture => {
            let file: u64 = Stream::ALL
                .iter()
                .filter_map(|s| sizes[*s as usize].map(|size| s.pieces(size, kind)))
                .map(|pieces| HEAD + pieces.iter().map(|p| p.len).sum::<u64>())
                .sum();
            let wanted = picture_frames(std::env::var("XIAOHU_REFL_RECORD_FRAMES").ok().as_deref());
            plan_picture(wanted, frame, file, disk, memory).map(|(frames, buffers)| (0, frames, buffers))
        }
    }
    .map_err(|short| format!("Not recorded: too little free {short}."))?;
    let dir = make_folder(under).map_err(|error| format!("Not recorded: no folder in {} ({error}).", under.display()))?;
    tracing::info!(?sizes, frame, still, turning, buffers, dir = %dir.display(), "recording the reflections");
    for (at, bytes) in layouts.iter().enumerate() {
        let Some(bytes) = *bytes else { continue };
        for number in 0..buffers {
            match Buffer::make(&host.device, bytes, number) {
                Ok(buffer) => {
                    if let Some(r) = recording().as_mut() {
                        r.free[at].push(buffer);
                    }
                }
                // Fewer do too, as long as the writer keeps up.
                Err(error) if number >= LEAST => {
                    tracing::warn!(%error, number, "recording the reflections: no memory for more buffers");
                    break;
                }
                Err(error) => return Err(format!("Not recorded: no memory for the pictures ({error}).")),
            }
        }
    }
    let mut writer = Writer { index: String::new(), dir, sizes, kind, written: [0; STREAMS], empty: 0, bytes: 0 };
    if kind == Kind::Reflections {
        say("Recording: stand still...", 8);
        std::thread::sleep(Duration::from_millis(2500));
        take_part(Phase::Still, still, from, &mut writer)?;
        say("Recording: now turn the camera slowly, and keep turning...", 20);
        std::thread::sleep(Duration::from_millis(2500));
    }
    take_part(Phase::Turning, turning, from, &mut writer)?;
    if kind == Kind::Reflections {
        say("Recorded. Saving...", 60);
    }
    // What lists still hold comes back within a few frames.
    while let Ok(shot) = from.recv_timeout(Duration::from_secs(3)) {
        writer.write(shot)?;
    }
    writer.finish()?;
    let missed = recording().as_ref().map(|r| r.missed).unwrap_or_default();
    tracing::info!(written = ?writer.written, ?missed, empty = writer.empty, "recording the reflections: files");
    Ok(format!(
        "Reflections recorded: {} frames, {:.1} GB, in {}",
        writer.written[Stream::Reflections as usize],
        writer.bytes as f64 / 1e9,
        writer.dir.display()
    ))
}

/// Lets the hooks take `frames` of each stream, and writes what comes back
/// meanwhile, until all are taken or the title draws no more.
fn take_part(phase: Phase, frames: u32, from: &Receiver<Shot>, writer: &mut Writer) -> Result<(), String> {
    if let Some(r) = recording().as_mut() {
        r.left = writer.sizes.map(|s| if s.is_some() { frames } else { 0 });
    }
    PHASE.store(phase as u8, Relaxed);
    let begun = Instant::now();
    loop {
        match from.recv_timeout(Duration::from_millis(20)) {
            Ok(shot) => writer.write(shot)?,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        let done = recording().as_ref().is_none_or(|r| r.left.iter().all(|left| *left == 0));
        // (A frame every tenth of a second at the slowest, over 20 s.)
        if done || begun.elapsed() > Duration::from_secs(20).max(Duration::from_millis(100) * frames) {
            break;
        }
    }
    PHASE.store(Phase::Waiting as u8, Relaxed);
    Ok(())
}

struct Writer {
    kind: Kind,
    dir: PathBuf,
    sizes: [Option<[u32; 4]>; STREAMS],
    index: String,
    written: [u32; STREAMS],
    /// Shots whose list never ran.
    empty: u32,
    bytes: u64,
}

impl Writer {
    /// Writes a shot, and gives its buffer back.
    fn write(&mut self, shot: Shot) -> Result<(), String> {
        // SAFETY: the list that wrote it has let go of it.
        let bytes = unsafe { shot.buffer.bytes() };
        if stamped(bytes, shot.number, shot.passes) {
            let name = format!("{}-{:03}.bin", shot.stream.name(), shot.number);
            let pieces = self.sizes[shot.stream as usize].map_or_else(Vec::new, |size| shot.stream.pieces(size, self.kind));
            if let Err(error) = write_pieces(&self.dir.join(&name), bytes, &pieces) {
                // (What there is of this file is of no use.)
                let _ = std::fs::remove_file(self.dir.join(&name));
                let _ = self.finish();
                return Err(format!("Recording stopped: {} cannot be written ({error}).", self.dir.display()));
            }
            self.bytes += HEAD + pieces.iter().map(|p| p.len).sum::<u64>();
            self.written[shot.stream as usize] += 1;
            self.index.push_str(&line(&shot, &name, &pieces));
        } else {
            self.empty += 1;
        }
        if let Some(r) = recording().as_mut() {
            r.free[shot.stream as usize].push(shot.buffer);
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), String> {
        std::fs::write(self.dir.join("index.jsonl"), &self.index)
            .map_err(|error| format!("Recording incomplete: its index cannot be written ({error})."))
    }
}

/// The head and the pieces of `bytes`, one behind the other.
fn write_pieces(path: &Path, bytes: &[u8], pieces: &[Piece]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut file = std::fs::File::create(path)?;
    let part = |from: u64, len: u64| {
        bytes.get(from as usize..(from + len) as usize).ok_or(std::io::ErrorKind::UnexpectedEof)
    };
    file.write_all(part(0, HEAD)?)?;
    // Neighbours go in one write: all of them do where everything is kept.
    let mut at = 0;
    while let Some(first) = pieces.get(at) {
        let mut len = 0;
        while let Some(next) = pieces.get(at).filter(|p| p.from == first.from + len) {
            len += next.len;
            at += 1;
        }
        file.write_all(part(first.from, len)?)?;
    }
    Ok(())
}

/// Whether the card ran all `passes` that stamp `number` into the buffer.
fn stamped(bytes: &[u8], number: u32, passes: u32) -> bool {
    passes > 0 && bytes.chunks_exact(4).take(passes as usize).all(|word| word == number.to_le_bytes())
}

/// The shot's line of the index.
fn line(shot: &Shot, file: &str, pieces: &[Piece]) -> String {
    let planes: Vec<String> = pieces
        .iter()
        .map(|Piece { name, size: [w, h], at, .. }| format!(r#""{name}": [{at}, {w}, {h}]"#))
        .collect();
    format!(
        "{{\"file\": \"{file}\", \"stream\": \"{}\", \"turning\": {}, \"number\": {}, \"frame\": {}, \"turn\": {}, \"brain\": {}, \"rest\": {}, \"planes\": {{{}}}{}}}\n",
        shot.stream.name(),
        shot.phase == Phase::Turning,
        shot.number,
        shot.frame,
        shot.turn,
        u8::from(shot.mark.on),
        shot.mark.rest,
        planes.join(", "),
        shot.more
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn planes_follow_each_other() {
        let (bytes, starts) = Stream::Reflections.layout([5, 3, 0, 0]);
        // Four whole planes of 60 bytes, the lengths' 3 x 2, a whole one.
        assert_eq!(starts, [256, 316, 376, 436, 496, 520]);
        assert_eq!(bytes, 580);
        assert_eq!(Stream::Upscaled.layout([4, 2, 8, 4]), (256 + 32 + 128, vec![256, 288]));
        assert_eq!(Stream::Light.layout([4, 2, 0, 0]), (320, vec![256, 288]));
    }

    #[test]
    fn the_test_of_the_picture_gets_its_planes_and_no_others() {
        let size = [5, 3, 0, 0];
        let all = Stream::Reflections.pieces(size, Kind::Reflections);
        let (bytes, starts) = Stream::Reflections.layout(size);
        assert_eq!(all.iter().map(|p| p.at).collect::<Vec<_>>(), starts, "the file is the buffer");
        assert_eq!(HEAD + all.iter().map(|p| p.len).sum::<u64>(), bytes);
        let few = Stream::Reflections.pieces(size, Kind::Picture);
        assert_eq!(few.iter().map(|p| (p.name, p.from, p.at)).collect::<Vec<_>>(), [("depth", 256, 256), ("vectors", 316, 316)]);
        // The input ahead of the output is left out: the output moves up.
        let out = Stream::Upscaled.pieces([4, 2, 8, 4], Kind::Picture);
        assert_eq!(out, [Piece { name: "output", size: [8, 4], from: 288, len: 128, at: 256 }]);
        assert!(!Kind::Picture.records(Stream::Light) && Kind::Reflections.records(Stream::Light));
    }

    #[test]
    fn pieces_are_written_as_the_index_says() {
        let dir = std::env::temp_dir().join(format!("xiaohu-refl-record-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("piece.bin");
        for (stream, size) in [(Stream::Reflections, [5, 3, 0, 0]), (Stream::Upscaled, [4, 2, 8, 4])] {
            let bytes: Vec<u8> = (0..stream.layout(size).0).map(|i| (i % 251) as u8).collect();
            for kind in [Kind::Reflections, Kind::Picture] {
                let pieces = stream.pieces(size, kind);
                write_pieces(&path, &bytes, &pieces).unwrap();
                let file = std::fs::read(&path).unwrap();
                assert_eq!(file.len() as u64, HEAD + pieces.iter().map(|p| p.len).sum::<u64>());
                assert_eq!(file[..HEAD as usize], bytes[..HEAD as usize]);
                for p in &pieces {
                    let (at, from, len) = (p.at as usize, p.from as usize, p.len as usize);
                    assert_eq!(file[at..at + len], bytes[from..from + len], "{} of {stream:?}", p.name);
                }
            }
        }
        let beyond = [Piece { name: "output", size: [8, 4], from: 288, len: 128, at: 256 }];
        assert!(write_pieces(&path, &[0; 300], &beyond).is_err(), "no such bytes");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_long_recording_of_the_picture_leaves_room_for_others() {
        const GB: u64 = 1 << 30;
        assert_eq!(picture_frames(None), 240);
        assert_eq!(picture_frames(Some(" 300 ")), 300);
        assert_eq!(picture_frames(Some("0")), 240);
        assert_eq!(picture_frames(Some("5")), LEAST);
        assert_eq!(picture_frames(Some("99999")), PICTURE_FRAMES_MOST);
        let (buffer, file) = (25_800_000, 13_900_000);
        assert_eq!(plan_picture(240, buffer, file, Some(160 * GB), Some(12 * GB)), Ok((240, 90)), "no more than views");
        assert_eq!(plan_picture(240, buffer, file, Some(41 * GB), Some(12 * GB)), Ok((77, 77)));
        assert_eq!(plan_picture(240, buffer, file, Some(40 * GB), Some(12 * GB)), Err("disk space"));
        assert_eq!(plan_picture(240, buffer, file, Some(160 * GB), Some(3 * GB / 2)), Err("memory"));
    }

    #[test]
    fn as_many_frames_as_there_is_room_for() {
        const GB: u64 = 1 << 30;
        let frame = 31_400_000;
        assert_eq!(plan(frame, Some(500 * GB), Some(20 * GB)), Ok((30, 60, 90)), "all of it");
        assert_eq!(plan(frame, None, None), Ok((30, 60, 90)), "not known: tried");
        let (still, turning, buffers) = plan(frame, Some(500 * GB), Some(3 * GB)).expect("little memory");
        assert_eq!((still, turning, buffers), (30, 60, 51), "the buffers go round");
        let (still, turning, _) = plan(frame, Some(2 * GB), Some(20 * GB)).expect("little disk");
        assert!(still + turning == 34 && turning >= 2 * still, "{still} {turning}");
        assert_eq!(plan(frame, Some(GB), Some(20 * GB)), Err("disk space"));
        assert_eq!(plan(frame, Some(500 * GB), Some(3 * GB / 2)), Err("memory"));
        let (still, turning, _) = plan(90_000_000, None, None).expect("large pictures");
        assert!(u64::from(still + turning) * 90_000_000 <= MOST_BYTES && still + turning >= LEAST);
    }

    #[test]
    fn a_shot_counts_only_with_the_stamps_of_all_its_passes() {
        let mut bytes = [0u8; 256];
        assert!(!stamped(&bytes, 3, 1));
        bytes[..4].copy_from_slice(&3u32.to_le_bytes());
        assert!(stamped(&bytes, 3, 1));
        assert!(!stamped(&bytes, 3, 2), "the second did not run");
        assert!(!stamped(&bytes, 4, 1), "an earlier shot's");
        assert!(!stamped(&bytes, 0, 0));
    }

    #[test]
    fn nothing_is_taken_unless_a_recording_runs() {
        assert!(!wants());
        assert!(take(Stream::Light, [4, 2, 0, 0]).is_none());
    }

    #[test]
    fn source_compiles() {
        for entry in [s!("before"), s!("image"), s!("written"), s!("given")] {
            let code = crate::host::compile(SHADER, entry, s!("cs_5_1"));
            assert!(code.is_ok(), "{:?}", code.err());
        }
    }
}
