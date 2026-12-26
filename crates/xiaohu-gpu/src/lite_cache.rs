//! The title's two world-space light caches look for changed light in half of
//! their cells a frame (`XIAOHU_LITE_CACHE`, default off, live).
//!
//! Licensed under GPL-3.0-or-later.
//!
//! What the title does (read from its programs): each cache holds the light
//! that reaches cells of a grid around the camera, one cache for the points
//! its rays hit (about 20,000 cells in use) and one for the surfaces seen
//! (about 2,200). A cell's light is what the stored hits of its rays give; it
//! is not blended over time: a cell shaded again has the new light at once.
//! Two things have a cell shaded again:
//! - its age: by turns, at most 256 cells a frame of each kind of work
//!   (tracing its rays again, shading its hits again), the oldest first, and
//!   every new cell besides;
//! - a check: one of the cell's 64 (or 256) stored hits, picked at random, is
//!   shaded every frame (`CS_IrradCache_ShadeVerify`, `5a51983c7d66607b`,
//!   and its like for the surfaces' cache, `ba8d7e9186d13c60`), and a cell
//!   whose light there is no longer the stored one is shaded in that same
//!   frame. This is what follows a light that is switched on.
//!
//! The turns are already held to a budget and are left alone: a door that
//! opens is found as soon as before. The check runs over every cell, is the
//! caches' largest single cost, and decides how many cells are shaded beside
//! the turns. Here it covers half of the cells a frame, in a checkerboard of
//! places in the world, each cell exactly every second frame.
//!
//! How: just ahead of the check, two small dispatches of ours put the cells
//! that are due at the front of the title's own list (with the list beside
//! it) and write their group count over the title's (`lite_cache.hlsl`). The
//! title's program, its pipeline and every pass after it are the same: their
//! lists hold the same cells in another order, and that order was never fixed.
//!
//! What keeps the light following:
//! - a change that covers a cell's hits is seen at most one frame later. One
//!   that covers a few of them waits for a check to pick one, here as in the
//!   title, and is checked for half as often: twice the wait on average;
//! - so when the check finds far more changed cells than it lately did, both
//!   caches check all cells for the next six frames, as the title does. The
//!   surfaces' cache, which comes second, does so in that same frame;
//! - a cell that is not due keeps its value. There is one value a cell, so
//!   nothing can alternate between two.
//!
//! Not in a cutscene, a menu or for half a second behind a cut
//! (`crate::rests::open`): there the title's own way. While it is on, no check
//! is left out whole (`crate::light_check`): both together would look at each
//! cell less often than the console does.
//!
//! Only with ray tracing on the card, and only when the tables are laid out
//! as expected and all four buffers lie in memory the GPU owns; else the
//! title's own way for that frame. The pipelines are made on a thread of
//! their own when the switch is first on; until then the title's own way too.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::s;

use crate::host::{HostList, host};

/// Which of the title's caches a check pass is of. The first runs earlier in
/// the frame than the second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cache {
    /// At the points the rays hit.
    Hits,
    /// At the surfaces seen.
    Surfaces,
}

/// The cache whose check the program is.
pub(crate) fn check_of(hash: &str) -> Option<Cache> {
    match hash {
        "5a51983c7d66607b" => Some(Cache::Hits),
        "ba8d7e9186d13c60" => Some(Cache::Surfaces),
        _ => None,
    }
}

/// Where both checks have their buffers: table and dword of the view.
/// The cells to check: cell, cell of the last frame (R32G32).
pub(crate) const CELLS: (u8, u32) = (1, 0);
/// Beside it, by the same index: slot, slot of the last frame (R32G32).
pub(crate) const SLOTS: (u8, u32) = (1, 104);
/// The counters of all the caches' lists.
pub(crate) const COUNTS: (u8, u32) = (1, 120);
/// The caches' constants.
pub(crate) const GRID: (u8, u32) = (1, 144);

/// Bytes of the counters and of the constants the dispatches read.
pub(crate) const COUNTS_BYTES: u64 = 80;
pub(crate) const GRID_BYTES: u64 = 30 * 16;
/// Bytes of a group count.
pub(crate) const ARGS_BYTES: u64 = 12;
/// Bytes of an entry of either list.
const ENTRY: u64 = 8;
/// Cells the copy has room for: those the larger cache's lists have.
const MOST_CELLS: u64 = 32_768;
const WORK_BYTES: u64 = 16 + MOST_CELLS * 16;
const STATE_BYTES: u64 = 64;

/// Whether a view's format is that of the lists: two 32-bit numbers.
pub(crate) fn fits_format(format: u32) -> bool {
    // DXGI_FORMAT_R32G32_TYPELESS, _FLOAT, _UINT, _SINT.
    matches!(format, 15..=18)
}

/// The cells two lists of these sizes have room for, if they are lists as
/// the dispatches take them.
pub(crate) fn room(cells_bytes: u64, slots_bytes: u64) -> Option<u32> {
    let cells = cells_bytes / ENTRY;
    (cells_bytes == slots_bytes
        && cells_bytes.is_multiple_of(ENTRY)
        && cells > 0
        && cells <= MOST_CELLS
        && cells.is_multiple_of(64))
    .then_some(cells as u32)
}

const OFF: u8 = 0;
const ON: u8 = 1;
const UNASKED: u8 = 2;
static ASKED: AtomicU8 = AtomicU8::new(UNASKED);

/// Turns it on or off, on any frame.
pub fn ask(on: bool) {
    if on {
        crate::moment::want();
    }
    let was = ASKED.swap(if on { ON } else { OFF }, Relaxed);
    if was != if on { ON } else { OFF } {
        tracing::info!(on, "light caches: check for changed light in half of the cells a frame (XIAOHU_LITE_CACHE)");
    }
}

/// Whether it is asked for.
pub fn on() -> bool {
    match ASKED.load(Relaxed) {
        UNASKED => {
            let on = switch(|name| std::env::var(name).ok());
            let _ = ASKED.compare_exchange(UNASKED, if on { ON } else { OFF }, Relaxed, Relaxed);
            if on {
                crate::moment::want();
                tracing::info!("light caches: check for changed light in half of the cells a frame (XIAOHU_LITE_CACHE)");
            }
            ASKED.load(Relaxed) == ON
        }
        asked => asked == ON,
    }
}

fn switch(read: impl Fn(&str) -> Option<String>) -> bool {
    ["XIAOHU_LITE_CACHE", "VICTORY_LITE_CACHE"]
        .into_iter()
        .filter_map(read)
        .find(|v| !v.trim().is_empty())
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

const SOURCE: &str = include_str!("lite_cache.hlsl");

struct Pass {
    root: ID3D12RootSignature,
    pick: ID3D12PipelineState,
    put: ID3D12PipelineState,
    work: ID3D12Resource,
    state: ID3D12Resource,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

static READY: OnceLock<Option<Pass>> = OnceLock::new();

fn make() -> windows::core::Result<Pass> {
    let host = host().ok_or_else(windows::core::Error::empty)?;
    let device = &host.device;
    let pick = crate::host::compile(SOURCE, s!("pick"), s!("cs_5_1"))?;
    let put = crate::host::compile(SOURCE, s!("put"), s!("cs_5_1"))?;
    let root = crate::root_sig_fallback::create_root_signature_or_text(device, &pick, SOURCE)?;
    let pipeline = |code: &[u8]| -> windows::core::Result<ID3D12PipelineState> {
        // SAFETY: `root` and `code` live through the call.
        unsafe {
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            let _igc = crate::intelgen::igc_lock();
            crate::host::own_pipeline(device.CreateComputePipelineState(&desc), "light caches, halves")
        }
    };
    let (pick, put) = (pipeline(&pick)?, pipeline(&put)?);
    // Both begin as zeros, which is what the dispatches expect.
    let buffer = |bytes| host.uav_buffer(crate::hostmem::Pool::Bind, bytes).ok_or_else(windows::core::Error::empty);
    Ok(Pass { root, pick, put, work: buffer(WORK_BYTES)?, state: buffer(STATE_BYTES)? })
}

/// The pipelines and buffers, if made. The first ask starts making them on a
/// thread of their own: the compiler takes long enough to be seen as a hitch.
fn pass() -> Option<&'static Pass> {
    if let Some(made) = READY.get() {
        return made.as_ref();
    }
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !STARTED.swap(true, Relaxed) {
        let spawned = std::thread::Builder::new().name("xiaohu-lite-cache".into()).spawn(|| {
            let made = make()
                .inspect_err(|error| tracing::warn!(%error, "light caches: no halves; the title checks all cells"))
                .ok();
            let _ = READY.set(made);
        });
        if let Err(error) = spawned {
            tracing::warn!(%error, "light caches: no thread to make the halves on; the title checks all cells");
            let _ = READY.set(None);
        }
    }
    None
}

/// Whether the pipelines are there (asks for them if not).
pub(crate) fn ready() -> bool {
    pass().is_some()
}

/// The title's buffers for one check, as addresses on the card.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Buffers {
    pub(crate) cells: u64,
    pub(crate) slots: u64,
    pub(crate) counts: u64,
    pub(crate) args: u64,
    pub(crate) grid: u64,
    /// Cells the lists have room for ([`room`]).
    pub(crate) room: u32,
}

/// Constants of the dispatches: the cache, then where its counter is, how far
/// its boxes moved and their size (bytes), and the lists' room.
fn words(cache: Cache, room: u32) -> [u32; 6] {
    match cache {
        Cache::Hits => [0, 19 * 4, 25 * 16, 20, room, 0],
        Cache::Surfaces => [1, 7 * 4, 20 * 16, 16, room, 0],
    }
}

/// Records both dispatches ahead of the title's check of `cache`. Replaces
/// the list's compute root signature and pipeline; false if it recorded
/// nothing.
pub(crate) fn before_check(list: &HostList, cache: Cache, at: Buffers) -> bool {
    let Some(pass) = pass() else { return false };
    let words = words(cache, at.room);
    let groups = at.room.div_ceil(64);
    let l = &list.list;
    list.keep(&pass.work);
    list.keep(&pass.state);
    crate::cardzones::own(list, "layer: light caches, halves");
    crate::barriers::uav_wait(list);
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_compute(list);
    // SAFETY: the caller holds the title's buffers for the list and has
    // checked their sizes; ours live as long as the process.
    unsafe {
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
        l.SetComputeRootUnorderedAccessView(1, at.cells);
        l.SetComputeRootUnorderedAccessView(2, at.slots);
        l.SetComputeRootUnorderedAccessView(3, at.counts);
        l.SetComputeRootUnorderedAccessView(4, at.args);
        l.SetComputeRootUnorderedAccessView(5, pass.work.GetGPUVirtualAddress());
        l.SetComputeRootUnorderedAccessView(6, pass.state.GetGPUVirtualAddress());
        l.SetComputeRootShaderResourceView(7, at.grid);
        l.SetPipelineState(&pass.pick);
        l.Dispatch(groups, 1, 1);
    }
    crate::barriers::uav_wait(list);
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_compute(list);
    // SAFETY: as above; the root arguments stay set.
    unsafe {
        l.SetPipelineState(&pass.put);
        l.Dispatch(groups, 1, 1);
    }
    // Ahead of the title's group count fetch as well as of its reads.
    crate::barriers::uav_wait(list);
    static SAID: [std::sync::Once; 2] = [const { std::sync::Once::new() }; 2];
    SAID[words[0] as usize]
        .call_once(|| tracing::info!(?cache, room = at.room, "light caches: half of the cells checked (first time)"));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_compiles() {
        for entry in [s!("pick"), s!("put")] {
            assert!(crate::host::compile(SOURCE, entry, s!("cs_5_1")).is_ok());
        }
    }

    #[test]
    fn off_unless_asked() {
        let set = |v: &'static str| move |name: &str| (name == "XIAOHU_LITE_CACHE").then(|| v.to_owned());
        assert!(!switch(|_| None));
        assert!(switch(set("1")));
        assert!(switch(set("on")));
        assert!(!switch(set("0")));
        assert!(!switch(set("off")));
        assert!(!switch(set(" ")));
        assert!(switch(|name| (name == "VICTORY_LITE_CACHE").then(|| "1".to_owned())));
    }

    #[test]
    fn checks_by_program() {
        assert_eq!(check_of("5a51983c7d66607b"), Some(Cache::Hits));
        assert_eq!(check_of("ba8d7e9186d13c60"), Some(Cache::Surfaces));
        assert_eq!(check_of("a53a7977fe762268"), None);
    }

    #[test]
    fn lists_as_the_title_has_them() {
        assert_eq!(room(262_144, 262_144), Some(32_768));
        assert_eq!(room(32_768, 32_768), Some(4_096));
        assert_eq!(room(262_144, 131_072), None);
        assert_eq!(room(524_288, 524_288), None);
        assert_eq!(room(0, 0), None);
        assert_eq!(room(504, 504), None);
        assert!(fits_format(17));
        assert!(!fits_format(42));
    }

    #[test]
    fn reads_stay_inside_what_is_checked() {
        for cache in [Cache::Hits, Cache::Surfaces] {
            let [_, count_at, shift_at, size_at, ..] = words(cache, 64).map(u64::from);
            assert!(count_at + 4 <= COUNTS_BYTES);
            assert!(shift_at + 4 * 16 + 12 <= GRID_BYTES);
            assert!(size_at + 4 <= GRID_BYTES);
        }
        // The shading list's counter (`SHADED`).
        assert!(72 + 4 <= COUNTS_BYTES);
    }
}
