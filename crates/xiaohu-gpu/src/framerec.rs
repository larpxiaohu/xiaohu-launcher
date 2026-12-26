//! Diagnostics: the frame recorder (`XIAOHU_FRAME_RECORD=<frames>`, off unless set).
//!
//! A complete, ordered recording of some frames in a row, for tools that plan the frame
//! outside the game: one text file, one line an event, in the order things are recorded
//! and submitted. Started by the capture folder's `now` file (`crate::capture`) at the next
//! present, it runs for that many presents and then writes the tables a reader needs.
//!
//! Every line begins `<n> t<thread> <kind> `:
//! - `T <list> <text>`: a line of the frame listing (`crate::capture::op`): what the title
//!   asked for, with every binding. `<list>` is the title-side list.
//! - `L <list> <host list>`: the title-side list records into this host list from here on.
//! - `H <host list> <call>`: a call on a host command list, by anyone (`crate::passes`): the
//!   title's work, our own passes, the upscaler. A draw, dispatch, copy or build ends with
//!   `op=<n>`, the last `T` line of that thread, and `from=`, the return addresses in our
//!   program (offsets from its start) that made the call.
//! - `Q <host queue> <call>`: a submission, a fence signalled or waited for.
//! - `R <resource> ...`: a host resource, where it is first named.
//! - `P <program> ...`: a program, where it first runs: what it reads by table, by root, by
//!   index and by address, and whether it may store.
//! - `PRESENT <frame>`: the title's present.
//!
//! After the last frame: `TEX` (the title's textures and their memory), `BUF` (the title's
//! buffers and their host copies), `SLOT` (the bound view heap's slots that hold a view).
//!
//! Nothing is recorded on the card: what the title and the layer record is as without it.
//! A list recorded before the start is submitted without its lines, so the first frame is
//! not whole; those behind it are.

use std::collections::HashSet;
use std::ffi::c_void;
use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

static ON: AtomicBool = AtomicBool::new(false);
static ARMED: AtomicBool = AtomicBool::new(false);
static LEFT: AtomicU32 = AtomicU32::new(0);
/// The title's bound view heap, as the last command recorded had it.
static HEAP: AtomicUsize = AtomicUsize::new(0);

struct Out {
    file: std::io::BufWriter<std::fs::File>,
    lines: u64,
    resources: HashSet<usize>,
    programs: HashSet<String>,
    lists: std::collections::HashMap<usize, usize>,
}
static OUT: Mutex<Option<Out>> = Mutex::new(None);

thread_local! {
    static LAST: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The frames asked for; 0: the recorder is off.
fn frames(value: Option<&str>) -> u32 {
    value.and_then(|v| v.trim().parse().ok()).map_or(0, |n: u32| n.min(16))
}

fn asked() -> u32 {
    static ASKED: OnceLock<u32> = OnceLock::new();
    *ASKED.get_or_init(|| frames(std::env::var("XIAOHU_FRAME_RECORD").ok().as_deref()))
}

/// Whether lines are taken now.
#[inline]
pub(crate) fn on() -> bool {
    ON.load(Relaxed)
}

/// The capture folder's `now` file was there: the recording starts at the next present.
pub(crate) fn arm() {
    if asked() > 0 && !on() {
        ARMED.store(true, Relaxed);
    }
}

fn line(kind: &str, text: &str) -> u64 {
    let mut out = OUT.lock().unwrap_or_else(|e| e.into_inner());
    let Some(out) = out.as_mut() else { return 0 };
    out.put(kind, text)
}

impl Out {
    fn put(&mut self, kind: &str, text: &str) -> u64 {
        self.lines += 1;
        // SAFETY: no preconditions.
        let thread = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        // One event, one line: a view's debug text may be on several.
        let text = text.replace(['\r', '\n'], " ");
        let _ = writeln!(self.file, "{} t{thread} {kind} {text}", self.lines);
        self.lines
    }
}

/// A line of the frame listing of title-side list `list`.
pub(crate) fn title(list: usize, text: &str) {
    let n = line("T", &format!("{list:#x} {text}"));
    LAST.set(n);
}

/// Title-side list `list` records into `host`.
pub(crate) fn list(list: usize, host: usize) {
    let mut out = OUT.lock().unwrap_or_else(|e| e.into_inner());
    let Some(out) = out.as_mut() else { return };
    if out.lists.insert(list, host) != Some(host) {
        out.put("L", &format!("{list:#x} {host:#x}"));
    }
}

/// The view heap a command is recorded with.
pub(crate) fn heap(heap: usize) {
    if heap != 0 {
        HEAP.store(heap, Relaxed);
    }
}

/// Program `hash` runs; `what` describes it, the first time.
pub(crate) fn program(hash: &str, what: impl FnOnce() -> String) {
    let mut out = OUT.lock().unwrap_or_else(|e| e.into_inner());
    let Some(out) = out.as_mut() else { return };
    if out.programs.insert(hash.to_owned()) {
        let what = what();
        out.put("P", &format!("{hash} {what}"));
    }
}

/// A call on host list `this`.
pub(crate) fn host(this: *mut c_void, text: &str) {
    line("H", &format!("{this:p} {text}"));
}

/// As [`host`], for a call that is work of the card: with what it was made for and who made it.
pub(crate) fn work(this: *mut c_void, text: &str) {
    line("H", &format!("{this:p} {text} op={} from={}", LAST.get(), callers()));
}

/// A call on host queue `this`.
pub(crate) fn queue(this: *mut c_void, text: &str) {
    line("Q", &format!("{this:p} {text}"));
}

fn base() -> usize {
    static BASE: OnceLock<usize> = OnceLock::new();
    // SAFETY: the program's own module.
    *BASE.get_or_init(|| unsafe {
        windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null()) as usize
    })
}

/// The return addresses in our program above this call, as offsets from its start.
fn callers() -> String {
    let mut at = [std::ptr::null_mut::<c_void>(); 24];
    // SAFETY: room for as many frames as asked for.
    let n = unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace(
            2,
            at.len() as u32,
            at.as_mut_ptr(),
            std::ptr::null_mut(),
        )
    };
    let mut text = String::new();
    for a in at.iter().take(usize::from(n)) {
        let off = (*a as usize).wrapping_sub(base());
        if off < 1 << 30 {
            let _ = write!(text, "{}{off:x}", if text.is_empty() { "" } else { "," });
        }
    }
    text
}

/// The name of a host resource in the recording (its address), described where it is first named.
///
/// # Safety
/// `at` is null or a live `ID3D12Resource`.
pub(crate) unsafe fn resource(at: *mut c_void) -> String {
    if at.is_null() {
        return "0".to_owned();
    }
    {
        let mut out = OUT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(out) = out.as_mut()
            && out.resources.insert(at as usize)
        {
            // SAFETY: a live resource by the contract; borrowed, not counted.
            let text = unsafe {
                let r = windows::core::Interface::from_raw_borrowed(&at);
                r.map(|r: &ID3D12Resource| {
                    let d = r.GetDesc();
                    let va = if d.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER { r.GetGPUVirtualAddress() } else { 0 };
                    format!(
                        "{at:p} dim {} {}x{}x{} mips {} f{} flags {:#x} va {va:#x}",
                        d.Dimension.0, d.Width, d.Height, d.DepthOrArraySize, d.MipLevels, d.Format.0, d.Flags.0
                    )
                })
            };
            out.put("R", &text.unwrap_or_default());
        }
    }
    format!("{at:p}")
}

/// The entries of a `Barrier` call.
///
/// # Safety
/// `groups` is `count` barrier groups with their entries, as the host reads them.
pub(crate) unsafe fn barrier_text(cause: &str, count: u32, groups: *const D3D12_BARRIER_GROUP) -> String {
    let mut text = format!("BARRIER [{cause}]");
    if count == 0 || groups.is_null() {
        return text;
    }
    // SAFETY: by the contract, here and below.
    for group in unsafe { std::slice::from_raw_parts(groups, count as usize) } {
        let n = group.NumBarriers as usize;
        if n == 0 {
            continue;
        }
        unsafe {
            match group.Type {
                D3D12_BARRIER_TYPE_GLOBAL => {
                    for b in std::slice::from_raw_parts(group.Anonymous.pGlobalBarriers, n) {
                        let _ = write!(
                            text,
                            "; G sync {:#x}>{:#x} access {:#x}>{:#x}",
                            b.SyncBefore.0, b.SyncAfter.0, b.AccessBefore.0, b.AccessAfter.0
                        );
                    }
                }
                D3D12_BARRIER_TYPE_BUFFER => {
                    for b in std::slice::from_raw_parts(group.Anonymous.pBufferBarriers, n) {
                        let _ = write!(
                            text,
                            "; B {} +{:#x} {:#x} sync {:#x}>{:#x} access {:#x}>{:#x}",
                            resource(b.pResource.as_ref().map_or(std::ptr::null_mut(), windows::core::Interface::as_raw)),
                            b.Offset, b.Size, b.SyncBefore.0, b.SyncAfter.0, b.AccessBefore.0, b.AccessAfter.0
                        );
                    }
                }
                D3D12_BARRIER_TYPE_TEXTURE => {
                    for b in std::slice::from_raw_parts(group.Anonymous.pTextureBarriers, n) {
                        let s = &b.Subresources;
                        let _ = write!(
                            text,
                            "; T {} mips {}+{} slices {}+{} planes {}+{} sync {:#x}>{:#x} access {:#x}>{:#x} layout {}>{} flags {:#x}",
                            resource(b.pResource.as_ref().map_or(std::ptr::null_mut(), windows::core::Interface::as_raw)),
                            s.IndexOrFirstMipLevel, s.NumMipLevels, s.FirstArraySlice, s.NumArraySlices, s.FirstPlane,
                            s.NumPlanes, b.SyncBefore.0, b.SyncAfter.0, b.AccessBefore.0, b.AccessAfter.0,
                            b.LayoutBefore.0, b.LayoutAfter.0, b.Flags.0
                        );
                    }
                }
                _ => {}
            }
        }
    }
    text
}

/// The entries of a `ResourceBarrier` call.
///
/// # Safety
/// `barriers` is `count` entries, as the host reads them.
pub(crate) unsafe fn old_barrier_text(count: u32, barriers: *const D3D12_RESOURCE_BARRIER) -> String {
    let mut text = "RESOURCEBARRIER".to_owned();
    if count == 0 || barriers.is_null() {
        return text;
    }
    let raw = |r: &Option<ID3D12Resource>| r.as_ref().map_or(std::ptr::null_mut(), windows::core::Interface::as_raw);
    // SAFETY: by the contract; the union's part the entry's type names.
    unsafe {
        for b in std::slice::from_raw_parts(barriers, count as usize) {
            match b.Type {
                D3D12_RESOURCE_BARRIER_TYPE_TRANSITION => {
                    let t = &b.Anonymous.Transition;
                    let _ = write!(
                        text,
                        "; T {} sub {} state {:#x}>{:#x}",
                        resource(raw(&t.pResource)), t.Subresource as i32, t.StateBefore.0, t.StateAfter.0
                    );
                }
                D3D12_RESOURCE_BARRIER_TYPE_UAV => {
                    let _ = write!(text, "; U {}", resource(raw(&b.Anonymous.UAV.pResource)));
                }
                _ => {
                    let a = &b.Anonymous.Aliasing;
                    let _ = write!(
                        text,
                        "; A {}>{}",
                        resource(raw(&a.pResourceBefore)),
                        resource(raw(&a.pResourceAfter))
                    );
                }
            }
        }
    }
    text
}

/// One side of a `CopyTextureRegion`.
///
/// # Safety
/// `at` is null or a copy location, as the host reads it.
pub(crate) unsafe fn location_text(at: *const D3D12_TEXTURE_COPY_LOCATION) -> String {
    // SAFETY: by the contract; the union's part the location's type names.
    unsafe {
        let Some(l) = at.as_ref() else { return "0".to_owned() };
        let r = resource(l.pResource.as_ref().map_or(std::ptr::null_mut(), windows::core::Interface::as_raw));
        if l.Type == D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX {
            format!("{r} sub {}", l.Anonymous.SubresourceIndex)
        } else {
            let p = &l.Anonymous.PlacedFootprint;
            let f = &p.Footprint;
            format!("{r} +{:#x} f{} {}x{}x{} pitch {}", p.Offset, f.Format.0, f.Width, f.Height, f.Depth, f.RowPitch)
        }
    }
}

/// An acceleration structure build.
///
/// # Safety
/// `desc` is a build description, as the host reads it.
pub(crate) unsafe fn build_text(desc: *const D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC) -> String {
    // SAFETY: by the contract; the unions' parts the types name.
    unsafe {
        let Some(d) = desc.as_ref() else { return "BUILD".to_owned() };
        let i = &d.Inputs;
        let mut text = format!(
            "BUILD {} flags {:#x} n {} dest {:#x} source {:#x} scratch {:#x}",
            if i.Type == D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL { "top" } else { "bottom" },
            i.Flags.0, i.NumDescs, d.DestAccelerationStructureData, d.SourceAccelerationStructureData,
            d.ScratchAccelerationStructureData
        );
        if i.Type == D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_TOP_LEVEL {
            let _ = write!(text, " instances {:#x}", i.Anonymous.InstanceDescs);
            return text;
        }
        for k in 0..i.NumDescs.min(64) as usize {
            let g = if i.DescsLayout == D3D12_ELEMENTS_LAYOUT_ARRAY {
                i.Anonymous.pGeometryDescs.add(k)
            } else {
                *i.Anonymous.ppGeometryDescs.add(k)
            };
            let Some(g) = g.as_ref() else { break };
            if g.Type == D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES {
                let t = &g.Anonymous.Triangles;
                let _ = write!(
                    text,
                    "; tri v {:#x} n {} stride {} f{} i {:#x} n {} f{} at {:#x}",
                    t.VertexBuffer.StartAddress, t.VertexCount, t.VertexBuffer.StrideInBytes, t.VertexFormat.0,
                    t.IndexBuffer, t.IndexCount, t.IndexFormat.0, t.Transform3x4
                );
            } else {
                let _ = write!(
                    text,
                    "; boxes {:#x} n {}",
                    g.Anonymous.AABBs.AABBs.StartAddress, g.Anonymous.AABBs.AABBCount
                );
            }
        }
        text
    }
}

/// The title's present of `frame`.
pub(crate) fn presented(frame: u64) {
    if on() {
        line("PRESENT", &frame.to_string());
        if LEFT.fetch_sub(1, Relaxed) == 1 {
            tables();
            ON.store(false, Relaxed);
            let out = OUT.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(mut out) = out {
                let _ = out.file.flush();
                tracing::info!(frame, lines = out.lines, "frame recorder: the recording is written");
            }
        }
        return;
    }
    if !ARMED.swap(false, Relaxed) {
        return;
    }
    let Some(folder) = crate::capture::folder() else { return };
    begin(&folder.join(format!("rec-{frame}.txt")), frame, asked());
}

/// Takes lines into `path` from here on, to the end of `frames` presents.
fn begin(path: &std::path::Path, frame: u64, frames: u32) {
    match std::fs::File::create(path) {
        Ok(file) => {
            *OUT.lock().unwrap_or_else(|e| e.into_inner()) = Some(Out {
                file: std::io::BufWriter::with_capacity(4 << 20, file),
                lines: 0,
                resources: HashSet::new(),
                programs: HashSet::new(),
                lists: Default::default(),
            });
            LEFT.store(frames, Relaxed);
            ON.store(true, Relaxed);
            line("PRESENT", &frame.to_string());
            tracing::info!(frame, frames, path = %path.display(), "frame recorder: begins");
        }
        Err(error) => tracing::warn!(%error, "frame recorder: no file to write to"),
    }
}

/// The tables behind the last frame.
fn tables() {
    crate::resource::frame_record(|text| {
        line("TEX", &text);
    });
    crate::shadow::frame_record(|text| {
        line("BUF", &text);
    });
    let heap = HEAP.load(Relaxed);
    if heap != 0
        && let Some(host) = crate::descriptor::heap(heap as crate::object::This).host()
    {
        let mut index = 0;
        while let Some(slot) = host.describe_slot(index) {
            if slot != "null" {
                line("SLOT", &format!("{index} {slot}"));
            }
            index += 1;
        }
        line("SLOTS", &format!("{index} in heap {heap:#x}"));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_recorder_is_off_unless_a_number_of_frames_is_named() {
        for off in [None, Some(""), Some("0"), Some("on"), Some("-1")] {
            assert_eq!(super::frames(off), 0, "{off:?}");
        }
        assert_eq!(super::frames(Some("4")), 4);
        assert_eq!(super::frames(Some(" 2 ")), 2);
        assert_eq!(super::frames(Some("99")), 16);
    }

    /// A list, a queue and a present on a device of its own: every call is in the file, once,
    /// in its order, and nothing after the last present.
    #[test]
    fn a_frame_is_taken_whole_and_in_order() {
        use windows::Win32::Graphics::{Direct3D::D3D_FEATURE_LEVEL_11_0, Direct3D12::*, Dxgi::*};
        use windows::core::Interface;
        // Dropped last, behind every object of the software device.
        let _one = crate::warp_test_lock();
        assert!(!super::on());
        assert_eq!(super::line("T", "x"), 0);
        // SAFETY: a device, lists and buffers of the test's own, alive to its end; nothing runs
        // after the last present.
        unsafe {
            let Ok(factory) = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0)) else { return };
            let Ok(adapter) = factory.EnumWarpAdapter::<IDXGIAdapter>() else { return };
            let mut device: Option<ID3D12Device> = None;
            if D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).is_err() {
                return;
            }
            let device = device.unwrap();
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).unwrap();
            let buffer = || {
                let mut made: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                            Width: 4096,
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                            ..Default::default()
                        },
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut made,
                    )
                    .unwrap();
                made.unwrap()
            };
            let (from, to) = (buffer(), buffer());
            let kinds = [D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_LIST_TYPE_COMPUTE];
            let lists = kinds.map(|kind| {
                let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(kind).unwrap();
                let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, kind, &allocator, None).unwrap();
                crate::passes::watch(&list);
                (allocator, list)
            });
            crate::passes::watch_queue(&queue);
            let path = std::env::temp_dir().join(format!("framerec-{}.txt", std::process::id()));
            super::begin(&path, 7, 1);
            for (_, list) in &lists {
                super::title(0x1000, "copy one\nof two lines");
                list.CopyBufferRegion(&to, 16, &from, 32, 64);
                list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                    ..Default::default()
                }]);
                list.Close().unwrap();
            }
            queue.ExecuteCommandLists(&[Some(lists[0].1.cast().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 5).unwrap();
            super::presented(8);
            assert!(!super::on());
            queue.Signal(&fence, 6).unwrap();
            for _ in 0..1000 {
                if fence.GetCompletedValue() >= 6 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(fence.GetCompletedValue() >= 6, "the list did not finish");
            let text = std::fs::read_to_string(&path).unwrap();
            let _ = std::fs::remove_file(&path);
            // Other tests' devices may record at the same time: only the lines of this one's objects.
            let mine = [lists[0].1.as_raw(), lists[1].1.as_raw(), queue.as_raw(), from.as_raw(), to.as_raw()].map(|p| format!(" {p:p}"));
            let lines: Vec<&str> = text
                .lines()
                .filter(|l| l.contains("PRESENT") || l.contains(" T 0x1000 ") || mine.iter().any(|m| l.contains(m.as_str())))
                .collect();
            let (a, b, q, f, t) = (&mine[0], &mine[1], &mine[2], &mine[3], &mine[4]);
            let wanted = [
                "PRESENT 7".to_owned(),
                "T 0x1000 copy one of two lines".to_owned(),
                format!("R{t} dim 1 4096x1x1"),
                format!("R{f} dim 1 4096x1x1"),
                format!("H{a} COPYBUFFER{t} +0x10 from{f} +0x20 bytes 0x40 op="),
                format!("H{a} RESOURCEBARRIER; U 0"),
                format!("H{a} CLOSE"),
                "T 0x1000 copy one of two lines".to_owned(),
                format!("H{b} COPYBUFFER{t} +0x10 from{f} +0x20 bytes 0x40 op="),
                format!("H{b} RESOURCEBARRIER; U 0"),
                format!("H{b} CLOSE"),
                format!("Q{q} EXECUTE [{}]", a.trim()),
                format!("Q{q} SIGNAL {:p} 5", fence.as_raw()),
                "PRESENT 8".to_owned(),
            ];
            assert_eq!(lines.len(), wanted.len(), "{lines:#?}");
            for (line, wanted) in lines.iter().zip(&wanted) {
                assert!(line.contains(wanted.as_str()), "{line} is not {wanted}");
            }
        }
    }
}
