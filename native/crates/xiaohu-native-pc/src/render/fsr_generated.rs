//! AMD's frame generation, the second generator of [`super::super::generate`], through the library [`super`] loads: its part for this is
//! `amd_fidelityfx_framegeneration_dx12.dll` beside the loader (`ffx_framegeneration.h`). It makes one picture between two of the engine's.
//!
//! AMD's own swap chain is not used: every call is told so (`NO_SWAPCHAIN_CONTEXT_NOTIFY`), and the window shows the pictures as it shows DLSS's. A
//! frame is given to the library in three calls, all recorded in one list: what is wanted; the frame's depth, movements and camera; and its picture,
//! with the place for the one before it. The three bear one number, which has to be one more than the last frame's.
//!
//! The library changes the picture's and the place's states by barriers of the older kind. Between those and ours a texture has to be at home, or
//! Direct3D's debug layer complains: so all of them are given to it, and taken back, by the older kind here ([`old`]). From Xiaohu Native's `fsrfg.rs`
//! (GPL-3.0-or-later).
use std::sync::{LazyLock, Mutex};

static ACTIVE_VERSION: Mutex<Option<String>> = Mutex::new(None);

/// The active FSR frame generation version string reported by the library when the context was created.
pub(super) fn active_version() -> Option<String> {
    ACTIVE_VERSION.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

use super::super::dlssg::For;
use super::super::generate::{self, Copies, Inputs, Said, View};
use super::super::mvfg::shots;
use super::super::passes::{self, Is, Pass};
use super::*;

/// `XIAOHU_NATIVE_FSR_SHOTS=<n>`: writes a set of PNGs (`fsr-<frame>-0-real.png`, `fsr-<frame>-1-made-of-1.png`, `fsr-<frame>-2-real.png`)
/// every `n` frames (four sets at the most) into `XIAOHU_NATIVE_CAPTURE`. Off by default (zero cost).
const FSR_SHOTS_SWITCH: &str = "XIAOHU_NATIVE_FSR_SHOTS";
/// Lists that may be on their way at once, and one more: the window has eight at the most (`screen.rs`), and waits for the oldest of them.
const SHOTS_RUNS: u32 = 9;

/// How many it makes to a frame.
pub(super) const MOST: u32 = 1;
pub(in super::super) const PART: &str = "amd_fidelityfx_framegeneration_dx12.dll";

pub(super) const CREATE: u64 = 0x2_0001;
const CONFIGURE: u64 = 0x2_0002;
const GENERATE: u64 = 0x2_0003;
const MEMORY: u64 = 0x2_0007;
const PREPARE: u64 = 0x2_000C;
const VERSION: u64 = 0x2_000E;
/// The headers these descriptions are from: 4.0.2.
const HEADERS: u32 = 4 << 22 | 2;

// What a context is made for.
const VECTORS_AT_OUTPUT: u32 = 1 << 1;
const VECTORS_JITTERED: u32 = 1 << 2;
const DEPTH_INVERTED: u32 = 1 << 3;
const HDR: u32 = 1 << 5;

const NO_SWAP_CHAIN: u32 = 1 << 3;

// How a picture's colours are kept.
const SRGB: u32 = 0;
const PQ: u32 = 1;
const SCRGB: u32 = 2;

#[repr(C)]
struct Create {
    header: Header,
    flags: u32,
    display: [u32; 2],
    render: [u32; 2],
    format: u32,
}

#[repr(C)]
struct Configure {
    header: Header,
    swap_chain: *mut c_void,
    /// Two functions of the caller's, each with what it is called with: none.
    calls: [*mut c_void; 4],
    enabled: bool,
    aside: bool,
    without_interface: Named,
    flags: u32,
    only_generated: bool,
    part: [i32; 4],
    frame: u64,
}

#[repr(C)]
struct Prepare {
    header: Header,
    frame: u64,
    flags: u32,
    list: *mut c_void,
    render: [u32; 2],
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    milliseconds: f32,
    reset: bool,
    planes: [f32; 2],
    fov: f32,
    meters: f32,
    depth: Named,
    vectors: Named,
    at: [f32; 3],
    up: [f32; 3],
    right: [f32; 3],
    forward: [f32; 3],
}

#[repr(C)]
struct Generate {
    header: Header,
    list: *mut c_void,
    picture: Named,
    into: [Named; 4],
    count: u32,
    reset: bool,
    colours: u32,
    nits: [f32; 2],
    part: [i32; 4],
    frame: u64,
}

#[repr(C)]
struct Memory {
    header: Header,
    /// All of it, and what of that could be shared.
    bytes: *mut [u64; 2],
}

const _: () = assert!(size_of::<Create>() == 40 && size_of::<Configure>() == 144 && size_of::<Prepare>() == 232 && size_of::<Generate>() == 312);

/// Which versions are tried, one after the other, by their numbers (`None`: the library chooses), as `XIAOHU_NATIVE_FSR_FG_VERSION` says: `3.1`: that one
/// alone; `auto`: the library's own choice and 3.1 behind it, but 3.1 alone for a picture of half floats, for which Classic never takes FSR 4 either.
/// Not set, or anything else, or a library without 3.1: the library chooses.
fn order(said: Option<&str>, format: DXGI_FORMAT, all: &[(u64, String)]) -> Vec<Option<u64>> {
    order_with(said, format, all, None, false)
}

/// As [`order`], preferring FSR 3.1 on RX 6000 and RX 7000 when `said` is unset and `default_card` (`XIAOHU_NATIVE_RADEON_FSR31_DEFAULT`) is on.
fn order_with(said: Option<&str>, format: DXGI_FORMAT, all: &[(u64, String)], card: Option<Radeon>, default_card: bool) -> Vec<Option<u64>> {
    let Some(three) = newest_three(all).map(|v| v.0) else { return vec![None] };
    if said.is_none() && default_card && matches!(card, Some(Radeon::Rdna2 | Radeon::Rdna3)) {
        return if all.first().is_some_and(|v| v.0 == three) { vec![None] } else { vec![Some(three), None] };
    }
    let said = said.map(str::trim).unwrap_or_default();
    if matches!(said, "3" | "3.1") {
        return vec![Some(three)];
    }
    if !said.eq_ignore_ascii_case("auto") {
        return vec![None];
    }
    if format == DXGI_FORMAT_R16G16B16A16_FLOAT {
        return vec![Some(three)];
    }
    // (Where 3.1 is the newest, the library's choice was that already.)
    if all.first().is_some_and(|v| v.0 == three) { vec![None] } else { vec![None, Some(three)] }
}

/// How the picture's colours are kept, and from how dark to how bright they go in nits. `bright`: it is made for a screen in HDR.
fn colours(format: DXGI_FORMAT, bright: bool) -> (u32, [f32; 2]) {
    match format {
        // (1.0 is 80 nits there: so the numbers stay as they are.)
        DXGI_FORMAT_R16G16B16A16_FLOAT => (SCRGB, [0.0, 80.0]),
        DXGI_FORMAT_R10G10B10A2_UNORM if bright => (PQ, [0.0, 10_000.0]),
        _ => (SRGB, [0.0; 2]),
    }
}

/// What a context has to be made for besides sizes and format.
pub(in super::super) fn marks(said: &Said, format: DXGI_FORMAT, bright: bool) -> u32 {
    [
        // (Movements as large as the output are never as large as what was drawn, unless that is the output's size too.)
        (said.vectors_size != said.render, VECTORS_AT_OUTPUT),
        (said.vectors_jittered, VECTORS_JITTERED),
        (said.inverted, DEPTH_INVERTED),
        (colours(format, bright).0 != SRGB, HDR),
    ]
    .iter()
    .map(|&(on, mark)| if on { mark } else { 0 })
    .sum()
}

/// Textures go from one state to another by the older kind of barriers.
///
/// # Safety
/// An open list; the textures are in `from`, and live until it has run.
pub(super) unsafe fn old(list: &ID3D12GraphicsCommandList7, textures: &[&ID3D12Resource], from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES) {
    let one = |texture: &&ID3D12Resource| D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer the barrier never releases.
                pResource: unsafe { std::mem::transmute_copy(*texture) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: from,
                StateAfter: to,
            }),
        },
    };
    let all: Vec<_> = textures.iter().map(one).collect();
    // SAFETY: the caller's.
    unsafe { list.ResourceBarrier(&all) };
}

/// Goes when the last list that used it has run: whoever records with it keeps it until then. Used by one thread at a time, whoever has the window.
pub(in super::super) struct Generation {
    library: &'static Library,
    context: usize,
    format: DXGI_FORMAT,
    size: [u32; 2],
    /// The next frame's number.
    next: AtomicU64,
    distances: Mutex<Distances>,
    /// `XIAOHU_NATIVE_FSR_SHOTS=<n>`: pictures of what FSR makes, as PNG files; `None` when off (zero cost).
    shots: Option<Mutex<FsrShots>>,
}

/// Captures `[before, generated, picture]` sets for FSR when [`FSR_SHOTS_SWITCH`] is set. Never allocated when off.
struct FsrShots {
    shots: shots::Shots,
    /// The engine's picture of the frame before, kept only on the frame before a set is wanted.
    before: Option<ID3D12Resource>,
    /// Whether `before` holds the immediately preceding frame's picture.
    there: bool,
}

impl FsrShots {
    fn new(shots: shots::Shots) -> FsrShots {
        FsrShots { shots, before: None, there: false }
    }

    /// Records readback copies after `Generation::record` finishes and keeps `picture` only when the next frame wants a set.
    ///
    /// # Safety
    /// `list` is open; `picture` and `into` are at home (`D3D12_RESOURCE_STATE_COMMON`) and live until the list has run.
    unsafe fn record(&mut self, list: &ID3D12GraphicsCommandList7, picture: &ID3D12Resource, into: &[ID3D12Resource], reset: bool, runs: u32) {
        let wanted = self.shots.goes_on();
        let there = std::mem::replace(&mut self.there, false);
        let into = &into[..into.len().min(4)];
        let need_take = wanted && there && !reset && !into.is_empty();
        if !need_take && !self.shots.next_wanted() {
            return;
        }
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: a plain question about a live texture.
        if let Err(e) = unsafe { picture.GetDevice(&mut device) } {
            tracing::warn!("FSR: a set of pictures is not taken: {}", crate::d3d::err("the card of a texture")(e));
            return;
        }
        let Some(device) = device else { return };
        let (home, src, dst) = (D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST);
        if need_take && let Some(before) = &self.before {
            let all: Vec<_> = std::iter::once(before).chain(into).chain([picture]).collect();
            // SAFETY: `list` is open; every texture in `all` is in `COMMON` and lives until the list has run.
            unsafe {
                old(list, &all, home, src);
                self.shots.take(&device, list, &all, runs);
                old(list, &all, src, home);
            }
        }
        if self.shots.next_wanted() {
            // SAFETY: a plain question about a live texture.
            let desc = unsafe { picture.GetDesc() };
            let size = [desc.Width as u32, desc.Height];
            if self.before.is_none() {
                match generate::texture(&device, &generate::plain(size, desc.Format, D3D12_RESOURCE_FLAG_NONE)) {
                    Ok(tex) => self.before = Some(tex),
                    Err(why) => {
                        tracing::warn!("FSR: a set of pictures is not taken: {why}");
                        return;
                    }
                }
            }
            if let Some(before) = &self.before {
                // SAFETY: `list` is open; both textures are in `COMMON`, alike, and live until the list has run.
                unsafe {
                    old(list, &[picture], home, src);
                    old(list, &[before], home, dst);
                    list.CopyResource(before, picture);
                    old(list, &[before], dst, home);
                    old(list, &[picture], src, home);
                }
                self.there = true;
            }
        }
    }
}

struct DepthPair {
    written: [ID3D12Resource; 2],
    /// Plain (non-UAV) copies handed to the library unless `XIAOHU_NATIVE_FSR_FG_SAFE=0`.
    given: Option<[ID3D12Resource; 2]>,
}

/// A frame's depth as the camera of the frame before saw it, which is what the library takes it for (`shaders/earlier_depth.hlsl`): with a frame's
/// own, the back of a car that drives on is drawn once more on the road that has just come out from under it.
#[derive(Default)]
struct Distances {
    pass: Option<Pass>,
    /// Depth and movements, one pair for each size there was: a list on its way may still use one of another.
    depths: Vec<([u32; 2], DepthPair)>,
    /// The picture of the frame before, by size and format, and whether the last frame left one.
    pictures: Vec<([u32; 2], DXGI_FORMAT, ID3D12Resource)>,
    left: Option<usize>,
    /// None are to be had.
    broken: bool,
    /// There was no memory for them: it is not tried again before that.
    again: Option<std::time::Instant>,
    /// See [`night_shadows`]: made with [`EARLIER_DEPTH_NIGHT`].
    by_night: bool,
    /// See [`wide_shadows`]: made with [`EARLIER_DEPTH_WIDE`].
    wide: bool,
}

/// Whether FSR frame generation hands over plain (non-UAV) earlier-depth copies and skips earlier-depth on output-sized vectors.
/// On by default; `XIAOHU_NATIVE_FSR_FG_SAFE=0` restores the previous behaviour.
fn fg_safe() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        const NAME: &str = "XIAOHU_NATIVE_FSR_FG_SAFE";
        std::env::var_os(NAME).is_none() || xiaohu_native_core::switch::on(NAME)
    })
}

fn no_earlier_depth() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    *OFF.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_FSR_NO_EARLIER_DEPTH"))
}

/// `XIAOHU_NATIVE_FSR_NIGHT_SHADOWS=1`: a car's shadow is kept under it on a dark road, too, where the step from road to shadow is less than what counts by
/// day. Off by itself until it was seen in play.
fn night_shadows() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        const NAME: &str = "XIAOHU_NATIVE_FSR_NIGHT_SHADOWS";
        if !xiaohu_native_core::switch::on(NAME) {
            return false;
        }
        if EARLIER_DEPTH_NIGHT.is_empty() {
            tracing::warn!("frame generation: {NAME} does nothing: shaders/earlier_depth_night.dxil was never compiled");
            return false;
        }
        tracing::info!("frame generation: FSR's keeps the shadows of cars on dark roads, too ({NAME})");
        true
    })
}

/// `XIAOHU_NATIVE_FSR_WIDE_SHADOWS=1`: searches upward along a fan for side-cast car shadows, reaches deeper toward the lower edge, and leaves
/// sunlit disoccluded road behind a car untouched. Off by default until verified in play.
fn wide_shadows() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        const NAME: &str = "XIAOHU_NATIVE_FSR_WIDE_SHADOWS";
        if !xiaohu_native_core::switch::on(NAME) {
            return false;
        }
        if EARLIER_DEPTH_WIDE.is_empty() {
            tracing::warn!("frame generation: {NAME} does nothing: shaders/earlier_depth_wide.dxil was never compiled");
            return false;
        }
        tracing::info!("frame generation: FSR's follows side-cast and long vehicle shadows ({NAME})");
        true
    })
}

fn distances_wanted(said: &Said, safe: bool, no_earlier: bool) -> bool {
    !no_earlier && (!safe || said.vectors_size == said.render)
}

const EARLIER_DEPTH: &[u8] = include_bytes!("../../shaders/earlier_depth.dxil");
/// The same made with `NIGHT` ([`night_shadows`]); empty until somebody compiles it.
const EARLIER_DEPTH_NIGHT: &[u8] = include_bytes!("../../shaders/earlier_depth_night.dxil");
/// The same made with `WIDE` ([`wide_shadows`]); empty until compiled by `build.ps1`.
const EARLIER_DEPTH_WIDE: &[u8] = include_bytes!("../../shaders/earlier_depth_wide.dxil");
const EARLIER_DEPTH_WORDS: usize = 24;

/// What the program is told of the way from `view` to the camera before it; none: that is nowhere to be reckoned with.
fn distance_words(said: &Said, view: &View, earlier: &View) -> Option<[u32; EARLIER_DEPTH_WORDS]> {
    let to_earlier = generate::single(&view.to(earlier));
    if !to_earlier.iter().flatten().all(|v| v.is_finite()) {
        return None;
    }
    let mut words = [0; EARLIER_DEPTH_WORDS];
    words.iter_mut().zip(to_earlier.iter().flatten()).for_each(|(w, v)| *w = v.to_bits());
    words[16..18].copy_from_slice(&said.render);
    words[18..20].copy_from_slice(&said.vectors_size);
    words[20..22].copy_from_slice(&scale(said).map(f32::to_bits));
    Some(words)
}

/// What makes pixels of a movement.
fn scale(said: &Said) -> [f32; 2] {
    said.vectors_scale.map(|v| if v == 0.0 { 1.0 } else { v })
}

impl Distances {
    /// Records both. All is at home, before it and behind it.
    fn record(&mut self, list: &ID3D12GraphicsCommandList7, copies: &Copies, picture: &ID3D12Resource, words: &[u32], render: [u32; 2]) -> Result<[ID3D12Resource; 2], String> {
        self.record_with(list, copies, picture, words, render, fg_safe())
    }

    fn record_with(
        &mut self,
        list: &ID3D12GraphicsCommandList7,
        copies: &Copies,
        picture: &ID3D12Resource,
        words: &[u32],
        render: [u32; 2],
        plain_outputs: bool,
    ) -> Result<[ID3D12Resource; 2], String> {
        let reads = [&copies.depth, &copies.vectors];
        // SAFETY: plain questions.
        let descs = reads.map(|t| unsafe { t.GetDesc() });
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: a plain question.
        unsafe { copies.depth.GetDevice(&mut device) }.map_err(crate::d3d::err("the card of a texture"))?;
        let device = device.ok_or("a texture without a card")?;
        let size = [descs[0].Width as u32, descs[0].Height];
        if self.pass.is_none() {
            let code = if self.wide { EARLIER_DEPTH_WIDE } else if self.by_night { EARLIER_DEPTH_NIGHT } else { EARLIER_DEPTH };
            self.pass = Some(Pass::new(&device, code, EARLIER_DEPTH_WORDS as u32, 4, 2)?);
        }
        let make_given = || -> Result<[ID3D12Resource; 2], String> {
            Ok([
                generate::texture(&device, &generate::plain(size, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE))?,
                generate::texture(&device, &generate::plain(size, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE))?,
            ])
        };
        let slot = match self.depths.iter().position(|(of, _)| *of == size) {
            Some(i) => i,
            None => {
                let written = [passes::texture(&device, size, DXGI_FORMAT_R32_FLOAT)?, passes::texture(&device, size, DXGI_FORMAT_R16G16_FLOAT)?];
                let given = if plain_outputs { Some(make_given()?) } else { None };
                self.depths.push((size, DepthPair { written, given }));
                self.depths.len() - 1
            }
        };
        if plain_outputs && self.depths[slot].1.given.is_none() {
            self.depths[slot].1.given = Some(make_given()?);
        }
        // SAFETY: a plain question.
        let shown = unsafe { picture.GetDesc() };
        let of = ([shown.Width as u32, shown.Height], shown.Format);
        let before = self.left.take().map(|i| &self.pictures[i]).filter(|p| (p.0, p.1) == of);
        let mut words = words.to_vec();
        if before.is_some() {
            words[22..].copy_from_slice(&of.0);
        }
        let pictures: Vec<_> = std::iter::once(picture).chain(before.map(|p| &p.2)).collect();
        let Some(pass) = &mut self.pass else { return Err("no texture for it".into()) };
        let pair = &self.depths[slot].1;
        let into = &pair.written;
        let [a, b] = [0, 1].map(|i| Some((reads[i], passes::plain(descs[i].Format))));
        let seen = [a, b, Some((picture, passes::plain(of.1))), before.map(|p| (&p.2, passes::plain(of.1)))];
        reads.iter().chain(&pictures).for_each(|t| passes::turn(list, t, Is::Home, Is::Read));
        into.iter().for_each(|t| passes::turn(list, t, Is::Home, Is::Written));
        pass.run(&device, list, &words, &seen, &[(&into[0], DXGI_FORMAT_R32_FLOAT), (&into[1], DXGI_FORMAT_R16G16_FLOAT)], render.map(|n| n.div_ceil(8)));
        into.iter().for_each(|t| passes::turn(list, t, Is::Written, Is::Home));
        reads.iter().chain(&pictures).for_each(|t| passes::turn(list, t, Is::Read, Is::Home));
        if plain_outputs && let Some(given) = &pair.given {
            let to = [&given[0], &given[1]];
            // SAFETY: an open list; both pairs are at home, where copies read, and live until the list has run.
            unsafe {
                // (The library's barriers for these are of the older kind: keep `given` on those alone.)
                old(list, &to, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST);
                list.CopyResource(&given[0], &into[0]);
                list.CopyResource(&given[1], &into[1]);
                old(list, &to, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON);
            }
            return Ok(given.clone());
        }
        Ok(into.clone())
    }

    /// Keeps the picture for the next frame.
    fn keep(&mut self, list: &ID3D12GraphicsCommandList7, picture: &ID3D12Resource) -> Result<(), String> {
        // SAFETY: a plain question.
        let shown = unsafe { picture.GetDesc() };
        let of = ([shown.Width as u32, shown.Height], shown.Format);
        let there = self.pictures.iter().position(|p| (p.0, p.1) == of);
        let i = match there {
            Some(i) => i,
            None => {
                let mut device: Option<ID3D12Device> = None;
                // SAFETY: a plain question.
                unsafe { picture.GetDevice(&mut device) }.map_err(crate::d3d::err("the card of a texture"))?;
                let made = generate::texture(&device.ok_or("a texture without a card")?, &generate::plain(of.0, of.1, D3D12_RESOURCE_FLAG_NONE))?;
                self.pictures.push((of.0, of.1, made));
                self.pictures.len() - 1
            }
        };
        let kept = &self.pictures[i].2;
        // SAFETY: an open list; both are at home, where copies read, and live until the list has run.
        unsafe {
            // (The library's barriers for the picture are of the older kind: so is this one.)
            old(list, &[picture], D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_SOURCE);
            generate::turn(list, &[kept], generate::Lie::Home, generate::Lie::CopiedInto);
            list.CopyResource(kept, picture);
            generate::turn(list, &[kept], generate::Lie::CopiedInto, generate::Lie::Home);
            old(list, &[picture], D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COMMON);
        }
        self.left = Some(i);
        Ok(())
    }
}

impl Drop for Generation {
    fn drop(&mut self) {
        if super::super::crash::is_gone() {
            return;
        }
        let mut context = self.context as *mut c_void;
        // SAFETY: made by the library, and no list uses it any more.
        let said = unsafe { (self.library.destroy)(&mut context, std::ptr::null()) };
        if said != 0 {
            tracing::warn!("frame generation: FSR's does not go ({said})");
        }
    }
}

/// Where on the picture new ones are made: left, top, width, height. All of it, or between the rows `XIAOHU_NATIVE_FG_RECT` names
/// (`<top>,<bottom>`, each in pixels or `%` of the height), for a picture with bars.
fn part(size: [u32; 2]) -> [i32; 4] {
    static BETWEEN: LazyLock<Option<[Edge; 2]>> = LazyLock::new(|| {
        let said = std::env::var("XIAOHU_NATIVE_FG_RECT").ok()?;
        between(&said).unwrap_or_else(|| {
            tracing::warn!("frame generation: XIAOHU_NATIVE_FG_RECT is not <top>,<bottom>: \"{said}\"; it takes the whole picture");
            None
        })
    });
    rows(*BETWEEN, size)
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Edge {
    Row(u32),
    Percent(f32),
}

/// None: it says nothing that is known; `Some(None)`: the whole picture.
fn between(said: &str) -> Option<Option<[Edge; 2]>> {
    let edge = |text: &str| match text.trim().strip_suffix('%') {
        Some(n) => n.trim().parse().ok().filter(|n| (0.0..=100.0).contains(n)).map(Edge::Percent),
        None => text.trim().parse().ok().map(Edge::Row),
    };
    let said = said.trim();
    if said.is_empty() || said == "0" || said.eq_ignore_ascii_case("off") {
        return Some(None);
    }
    let (top, bottom) = said.split_once(',')?;
    Some(Some([edge(top)?, edge(bottom)?]))
}

fn rows(between: Option<[Edge; 2]>, [wide, high]: [u32; 2]) -> [i32; 4] {
    let row = |edge| match edge {
        Edge::Row(n) => high.min(n),
        Edge::Percent(n) => (n / 100.0 * high as f32).round() as u32,
    };
    let [top, bottom] = between.map(|edges| edges.map(row)).filter(|[top, bottom]| top < bottom).unwrap_or([0, high]);
    [0, top as i32, wide as i32, (bottom - top) as i32]
}

/// What one frame's picture is made of.
pub(in super::super) struct Work<'a> {
    pub(in super::super) swap_chain: *mut c_void,
    /// The engine's picture (may include baked UI), optional pre-UI HUD-less copy, and where the generated ones go.
    pub(in super::super) picture: &'a ID3D12Resource,
    pub(in super::super) hudless: Option<&'a ID3D12Resource>,
    pub(in super::super) into: &'a [ID3D12Resource],
    pub(in super::super) inputs: &'a Inputs,
    pub(in super::super) view: &'a View,
    /// The camera of the frame before; none: this one begins anew.
    pub(in super::super) earlier: Option<&'a View>,
    /// Since the engine's last frame.
    pub(in super::super) milliseconds: f32,
    pub(in super::super) reset: bool,
    pub(in super::super) bright: bool,
}

impl Generation {
    pub(in super::super) fn new(device: &ID3D12Device, of: For, marks: u32) -> Result<Generation, String> {
        super::super::crash::here()?;
        Generation::of(FSR.get().ok_or("AMD's library is not there")?, device, of, marks)
    }

    pub(in super::super) fn of(library: &'static Library, device: &ID3D12Device, of: For, marks: u32) -> Result<Generation, String> {
        let said = std::env::var("XIAOHU_NATIVE_FSR_FG_VERSION").ok();
        let default_card = fsr31_default();
        let all = if said.is_some() || default_card { versions(library, device, CREATE) } else { Vec::new() };
        let mut refused = String::new();
        for id in order_with(said.as_deref(), of.format, &all, card::radeon(), default_card) {
            match Generation::by(library, device, of, marks, id) {
                Ok(made) => return Ok(made),
                Err(why) => refused = why,
            }
            if said.is_some() {
                let name = id.and_then(|id| all.iter().find(|v| v.0 == id)).map_or("the library's own choice", |v| v.1.as_str());
                tracing::warn!("frame generation: {refused}, by {name} (XIAOHU_NATIVE_FSR_FG_VERSION)");
            }
        }
        Err(refused)
    }

    /// `id`: the number of the version that is to make them; `None`: the library chooses.
    fn by(library: &'static Library, device: &ID3D12Device, of: For, marks: u32, id: Option<u64>) -> Result<Generation, String> {
        let mut backend = Backend { header: alone(BACKEND), device: device.as_raw() };
        let mut version = Version { header: Header { kind: VERSION, next: &mut backend.header }, version: HEADERS };
        let version = &raw mut version.header;
        let mut pinned = Pinned { header: Header { kind: PINNED, next: version }, id: id.unwrap_or(0) };
        let next = if id.is_some() { &raw mut pinned.header } else { version };
        let mut create = Create { header: Header { kind: CREATE, next }, flags: marks, display: of.size, render: of.render, format: number(of.format) };
        let mut context = std::ptr::null_mut();
        // SAFETY: a chain of our descriptions, there for the call.
        let said = unsafe { (library.create)(&mut context, &mut create.header, std::ptr::null()) };
        if said != 0 || context.is_null() {
            return Err(format!("FSR refuses {of:?}, marks {marks:#x} ({said})"));
        }
        let distances = Mutex::new(Distances { by_night: night_shadows(), wide: wide_shadows(), ..Distances::default() });
        let shots = shots::Shots::wanted_for(FSR_SHOTS_SWITCH, "fsr", "FSR").map(|shots| Mutex::new(FsrShots::new(shots)));
        let made = Generation { library, context: context as usize, format: of.format, size: of.size, next: AtomicU64::new(0), distances, shots };
        let (mut provider, mut bytes) = (Provider { header: alone(PROVIDER), id: 0, name: std::ptr::null() }, [0u64; 2]);
        let mut memory = Memory { header: alone(MEMORY), bytes: &mut bytes };
        // SAFETY: the context just made, and places for the answers.
        let named = unsafe {
            (library.query)(&mut context, &mut memory.header);
            (library.query)(&mut context, &mut provider.header) == 0
        };
        let name = text(if named { provider.name } else { std::ptr::null() });
        if named && name != "?" {
            *ACTIVE_VERSION.lock().unwrap_or_else(|e| e.into_inner()) = Some(name.clone());
        }
        tracing::info!("frame generation: FSR's is made for {of:?}, marks {marks:#x}: {name}, {} MB of the card's memory", bytes[0] >> 20);
        Ok(made)
    }

    /// Records a frame.
    ///
    /// # Safety
    /// `list` is open; the textures are at home, where they are left, and live, as does this, until the list has run.
    pub(in super::super) unsafe fn record(&self, list: &ID3D12GraphicsCommandList7, work: &Work) -> Result<(), String> {
        let earlier = self.distances(list, work);
        let copies = &work.inputs.copies;
        let [depth, vectors] = earlier.as_ref().map_or([&copies.depth, &copies.vectors], |[depth, vectors]| [depth, vectors]);
        let (home, read, written) = (D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let mut reads = vec![work.picture, depth, vectors];
        let hudless = work.hudless.filter(|tex| {
            // SAFETY: plain query about a live committed texture.
            let desc = unsafe { tex.GetDesc() };
            let ok = desc.Format == self.format && desc.Width as u32 == self.size[0] && desc.Height == self.size[1];
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                if ok {
                    tracing::info!(
                        format = desc.Format.0,
                        size = ?[desc.Width as u32, desc.Height],
                        "frame generation: passing pre-UI HUD-less texture to FSR FG Configure::without_interface"
                    );
                } else {
                    tracing::info!(
                        hudless_format = desc.Format.0,
                        hudless_size = ?[desc.Width as u32, desc.Height],
                        fg_format = self.format.0,
                        fg_size = ?self.size,
                        "frame generation: HUD-less texture format/size differs from FG backbuffer; skipping"
                    );
                }
            });
            ok
        });
        if let Some(h) = hudless {
            reads.push(h);
        }
        let writes: Vec<_> = work.into.iter().collect();
        // SAFETY: the caller's.
        unsafe {
            old(list, &reads, home, read);
            old(list, &writes, home, written);
            let done = self.calls(list, work, depth, vectors, hudless);
            old(list, &writes, written, home);
            old(list, &reads, read, home);
            if let Some(shots) = &self.shots {
                let mut shots = shots.lock().unwrap_or_else(|e| e.into_inner());
                if done.is_ok() {
                    shots.record(list, work.picture, work.into, work.reset, SHOTS_RUNS);
                } else {
                    shots.there = false;
                }
            }
            done
        }
    }

    /// Records the frame's depth as it was for the camera before, and its movements with those of shadows, at home. None: there was no such camera, or
    /// they are not to be had.
    fn distances(&self, list: &ID3D12GraphicsCommandList7, work: &Work) -> Option<[ID3D12Resource; 2]> {
        let (said, copies) = (&work.inputs.said, &work.inputs.copies);
        if !distances_wanted(said, fg_safe(), no_earlier_depth()) {
            return None;
        }
        let mut distances = self.distances.lock().unwrap_or_else(|e| e.into_inner());
        if distances.broken || distances.again.is_some_and(|at| std::time::Instant::now() < at) {
            return None;
        }
        let words = work.earlier.filter(|_| !work.reset).and_then(|earlier| distance_words(said, work.view, earlier));
        if words.is_none() {
            distances.left = None;
        }
        let made = words.map(|words| distances.record(list, copies, work.picture, &words, said.render)).transpose();
        let made = made.and_then(|made| distances.keep(list, work.picture).map(|()| made));
        if let Err(why) = &made {
            // (A card is full for a time. What was kept is of a frame long gone by then.)
            let for_memory = generate::is_for_memory(why);
            (distances.broken, distances.left) = (!for_memory, None);
            distances.again = for_memory.then(|| std::time::Instant::now() + std::time::Duration::from_secs(60));
            tracing::warn!("frame generation: FSR gets each frame's depth and movements as they are {}: {why}", if for_memory { "for a minute" } else { "from now on" });
        }
        made.ok().flatten()
    }

    /// The three calls.
    ///
    /// # Safety
    /// As [`Self::record`], but what the library reads is there for compute programs to read, and what it writes for them to write.
    unsafe fn calls(&self, list: &ID3D12GraphicsCommandList7, work: &Work, depth: &ID3D12Resource, vectors: &ID3D12Resource, hudless: Option<&ID3D12Resource>) -> Result<(), String> {
        let said = &work.inputs.said;
        let frame = self.next.fetch_add(1, Relaxed);
        let part = part(self.size);
        let mut context = self.context as *mut c_void;
        let well = |what: &str, said: u32| if said == 0 { Ok(()) } else { Err(format!("FSR refuses {what} ({said})")) };
        let configure = Configure {
            header: alone(CONFIGURE),
            swap_chain: work.swap_chain,
            calls: [std::ptr::null_mut(); 4],
            enabled: true,
            aside: false,
            without_interface: hudless.map_or(NONE, |tex| describe(tex, READ)),
            flags: NO_SWAP_CHAIN,
            only_generated: false,
            part,
            frame,
        };
        super::super::crash::here()?;
        // SAFETY: a context of the library's, a description that is there for the call.
        well("what is wanted of a picture", unsafe { (self.library.configure)(&mut context, &configure.header) })?;
        let [right, up, forward, at] = work.view.axes();
        let prepare = Prepare {
            header: alone(PREPARE),
            frame,
            flags: NO_SWAP_CHAIN,
            list: list.as_raw(),
            render: said.render,
            jitter: said.jitter,
            vectors_scale: scale(said),
            milliseconds: work.milliseconds,
            reset: work.reset,
            planes: said.planes,
            fov: said.fov,
            // (The library's own.)
            meters: 0.0,
            depth: describe(depth, READ),
            vectors: describe(vectors, READ),
            at,
            up,
            right,
            forward,
        };
        // SAFETY: as above; the list and the textures are the caller's.
        well("a frame's depth and movements", unsafe { (self.library.dispatch)(&mut context, &prepare.header) })?;
        let mut into = [NONE; 4];
        into.iter_mut().zip(work.into).for_each(|(named, texture)| *named = describe(texture, WRITTEN));
        let (colours, nits) = colours(self.format, work.bright);
        let generate = Generate {
            header: alone(GENERATE),
            list: list.as_raw(),
            picture: describe(work.picture, READ),
            into,
            count: work.into.len().min(4) as u32,
            reset: work.reset,
            colours,
            nits,
            part,
            frame,
        };
        // SAFETY: as above.
        well("a picture", unsafe { (self.library.dispatch)(&mut context, &generate.header) })
    }
}

#[cfg(test)]
pub(in super::super) fn has_wide() -> bool {
    !EARLIER_DEPTH_WIDE.is_empty()
}

#[cfg(test)]
impl Generation {
    /// Switches [`Distances::wide`] for a test context without touching the process environment.
    pub(in super::super) fn with_wide(&self, wide: bool) {
        let mut distances = self.distances.lock().unwrap_or_else(|e| e.into_inner());
        distances.wide = wide;
        distances.pass = None;
    }
}

#[cfg(test)]
#[path = "fsr_generated_tests.rs"]
mod tests;
