//! The screen: what the engine shows goes into the buffer its window shows next (`docs/PC_RENDER.md`, "Present").
//!
//! The engine presents its picture and, in most modes, a second one over it: the interface, in a size of its own, its colours multiplied by how
//! much they cover. The console's display lays one over the other. Here a draw does, straight into the swap chain's buffer, when the engine's
//! thread that feeds the queues comes to the present: what drew the pictures is on its way by then, on the same queue, and it is certain which
//! buffer is next.
//!
//! Over both lie the panels of ours that are open ([`crate::panels`]): the draw reads their texels from ordinary memory, as they were painted.
//!
//! The window is the engine's own ([`crate::system`] makes it); [`frames`] counts what it shows, and [`pictures`] of it are for whoever asks.
use std::cell::Cell;
use std::collections::BTreeMap;
use std::mem::ManuallyDrop;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, DXGI_STATUS_OCCLUDED, HWND, RECT};
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{BOOL, Interface};

use super::canvas::{self, Canvas};
use super::laid::Wanted;
use super::slow::{self, On};
use super::submit::lock;
use super::textures::{Tex, Textures};
use super::{frames, generate, hdr, pictures, reflex, refresh, sharpen, streamline, warp, xess};
use crate::d3d::err;
use crate::panels::Pane;
use crate::system::{self, window};
use crate::title::get;

#[path = "screen_generated.rs"]
mod generated;
#[path = "screen_moved.rs"]
mod moved;
#[path = "screen_over.rs"]
mod over;
use generated::{Engines, Generated};
use moved::{Moved, MovedPass};

/// So many frames one after the other may find the window's buffers in the way of another size before they are made anew.
const PATIENT: u32 = 20;
/// Buffers of the window: one is on the screen, one waits for it, one is drawn into.
const BUFFERS: u32 = 3;
/// Lists of a present the card may not be through with. The next one waits.
const IN_THE_AIR: usize = 8;
/// At most so many pictures one list of the engine's lays (the generated ones and the real one).
const PASS_PER_LIST: usize = generate::MOST as usize + 1;
/// Where the window's own queue has its view pairs in [`Pass::views`], apart from the engine's.
const FRONT_PASS_PAIR: usize = IN_THE_AIR * PASS_PER_LIST;
/// Where the window's own queue draws its plain (no-interface) copy for Streamline or XeSS.
const FRONT_PLAIN_PASS_PAIR: usize = FRONT_PASS_PAIR + IN_THE_AIR;
const PASS_PAIRS: usize = FRONT_PLAIN_PASS_PAIR + IN_THE_AIR;

/// The view pair in [`Pass::views`] for picture `picture` of the engine's list `flight`.
pub(super) fn pass_pair(flight: usize, picture: usize) -> u32 {
    (flight * PASS_PER_LIST + picture) as u32
}
const CORNER: &[u8] = include_bytes!("../../shaders/screen_corner.dxil");
const TEXEL: &[u8] = include_bytes!("../../shaders/screen_texel.dxil");
const PANE: &[u8] = include_bytes!("../../shaders/screen_pane.dxil");
/// As [`TEXEL`], and it sharpens the picture ([`sharpen::last`]).
const SHARP: &[u8] = include_bytes!("../../shaders/screen_sharp_texel.dxil");
/// [`TEXEL`] and [`SHARP`] made with `KEEPS_BLACK` ([`keeps_black`]); empty until somebody compiles them.
const TEXEL_BLACK: &[u8] = include_bytes!("../../shaders/screen_texel_black.dxil");
const SHARP_BLACK: &[u8] = include_bytes!("../../shaders/screen_sharp_texel_black.dxil");
/// [`TEXEL`] and [`SHARP`] made with `GRADE=1` ([`grades_picture`]); empty until compiled by `build.ps1`.
const TEXEL_GRADE: &[u8] = include_bytes!("../../shaders/screen_texel_grade.dxil");
const SHARP_GRADE: &[u8] = include_bytes!("../../shaders/screen_sharp_texel_grade.dxil");
/// [`TEXEL`] and [`SHARP`] made with `UI_CRISP=1` ([`ui_crisp`]); empty until compiled by `build.ps1`.
const TEXEL_CRISP: &[u8] = include_bytes!("../../shaders/screen_texel_crisp.dxil");
const SHARP_CRISP: &[u8] = include_bytes!("../../shaders/screen_sharp_texel_crisp.dxil");
/// [`TEXEL`] and [`SHARP`] made with `DEBAND=1` ([`debands`]); used only when `XIAOHU_NATIVE_DEBAND=1`.
const TEXEL_DEBAND: &[u8] = include_bytes!("../../shaders/screen_texel_deband.dxil");
const SHARP_DEBAND: &[u8] = include_bytes!("../../shaders/screen_sharp_texel_deband.dxil");

/// Whether all three programs for that are there: a generated picture and a sharpened one have to look as every other.
fn has_black() -> bool {
    [TEXEL_BLACK, SHARP_BLACK, moved::TEXEL_BLACK].iter().all(|code| !code.is_empty())
}

fn has_grade() -> bool {
    [TEXEL_GRADE, SHARP_GRADE, moved::TEXEL_GRADE].iter().all(|code| !code.is_empty())
}

fn has_crisp() -> bool {
    [TEXEL_CRISP, SHARP_CRISP, moved::TEXEL_CRISP].iter().all(|code| !code.is_empty())
}

fn has_deband() -> bool {
    [TEXEL_DEBAND, SHARP_DEBAND].iter().all(|code| !code.is_empty())
}

/// `XIAOHU_NATIVE_UI_CRISP=1` (off by default): 4-tap area downsampling of the 4K interface plane when downscaled and linear-light HDR UI compositing
/// that keeps additive hold glows from washing out.
fn ui_crisp() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        const NAME: &str = "XIAOHU_NATIVE_UI_CRISP";
        if !xiaohu_native_core::switch::on(NAME) {
            return false;
        }
        if !has_crisp() {
            tracing::warn!("the present: {NAME} does nothing: not all of shaders/screen_*texel_crisp.dxil were compiled");
            return false;
        }
        tracing::info!("the present: 4-tap interface downsampling and linear HDR interface blend active ({NAME})");
        true
    })
}

/// Whether live SDR/HDR picture grading is active ([`super::laid::PICTURE_GRADE`], off by default).
fn grades_picture() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let name = super::laid::PICTURE_GRADE;
        if !xiaohu_native_core::switch::on(name) {
            return false;
        }
        if !has_grade() {
            tracing::warn!("the present: {name} does nothing: not all of shaders/screen_*texel_grade.dxil were compiled");
            return false;
        }
        tracing::info!("the present: live SDR/HDR picture grading active ({name})");
        true
    })
}

/// Whether the lift of dark parts leaves black black ([`super::laid::LIFT_KEEPS_BLACK`]).
fn keeps_black() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let name = super::laid::LIFT_KEEPS_BLACK;
        if !xiaohu_native_core::switch::on(name) {
            return false;
        }
        if !has_black() {
            tracing::warn!("the present: {name} does nothing: not all of shaders/screen_*texel_black.dxil were compiled");
            return false;
        }
        tracing::info!("the present: the shadow lift leaves black black ({name})");
        true
    })
}

/// `XIAOHU_NATIVE_DEBAND=1` (off by default): uses separate `DEBAND=1` present shaders (ordinary and sharpened) with static `±1`-step
/// triangular dither on 8- and 10-bit output, keeping black black and white white (`shaders/screen.hlsl`). Falls back to today's shaders
/// for `MOVED`, `GRADE`, `UI_CRISP`, `KEEPS_BLACK`, full-float targets, frame-generator inputs, captures, and pre-laid resize fallbacks.
fn debands() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        const NAME: &str = "XIAOHU_NATIVE_DEBAND";
        if !xiaohu_native_core::switch::on(NAME) {
            return false;
        }
        if !has_deband() {
            tracing::warn!("the present: {NAME} does nothing: not all of shaders/screen_*texel_deband.dxil were compiled");
            return false;
        }
        tracing::info!("the present: static per-pixel deband dither active on 8- and 10-bit output ({NAME}=1)");
        true
    })
}

/// Whether `format` is an 8- or 10-bit UNORM output that [`debands`] dithers.
fn deband_format(format: DXGI_FORMAT) -> bool {
    matches!(format, DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_R10G10B10A2_UNORM)
}

/// One of the pictures of a present, as the engine describes it. (Each covers the whole screen: it asks for nothing else.)
#[repr(C)]
pub(crate) struct Plane {
    token: u64,
    count: u32,
    resources: *const usize,
    part: [usize; 2],
    colours: u32,
    rest: [u32; 7],
}
const _: () = assert!(size_of::<Plane>() == 72);
/// The colours of a picture for a screen in HDR (`DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020`).
const BRIGHT: u32 = 12;

/// Somebody who wants to have what the window shows.
pub(crate) trait Shots: Send {
    fn wants(&self, frame: u64) -> bool;
    /// Whether that is to be the game's picture alone, without our panels.
    fn bare(&self, _frame: u64) -> bool {
        false
    }
    fn take(&self, frame: u64, shot: Shot);
    /// Takes a queued readback off the present thread; `None` if handled, `Some(pending)` to fall back to synchronous settle.
    fn take_async(&self, _frame: u64, pending: PendingShot) -> Option<PendingShot> {
        Some(pending)
    }
    /// There is none of this frame, and that is why. Whoever waits for it is told, and the next frames are not held up by it.
    fn fails(&self, _frame: u64, _why: String) {}
}

/// A readback already queued on the card, waiting for `fence` to reach `until`.
pub(crate) struct PendingShot {
    fence: ID3D12Fence,
    until: u64,
    bytes: ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
    pitch: usize,
    white: f32,
}

/// What the window showed.
pub(crate) struct Shot {
    pub(crate) size: [u32; 2],
    pub(crate) format: DXGI_FORMAT,
    /// From one row to the next.
    pub(crate) pitch: usize,
    pub(crate) rows: Vec<u8>,
    /// As [`Laid::white`].
    pub(crate) white: f32,
}

pub(crate) struct Screen(Arc<Mutex<State>>);

struct State {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    textures: Arc<Textures>,
    shots: Box<dyn Shots>,
    /// The window for pictures of a size, once there is one.
    window: fn([u32; 2]) -> Option<usize>,
    /// What of ours lies over a picture of a size.
    over: fn([u32; 2]) -> Vec<Arc<Pane>>,
    sheets: Vec<Sheet>,
    pass: Pass,
    air: Air,
    /// While we make pictures: what the window shows goes to the card by a queue of its own ([`Front`]).
    front: Option<Front>,
    chain: Option<Chain>,
    generated: Generated,
    /// The picture without what lies over it, for Streamline, and whether that wanted anything of the frame before.
    plain: Option<Plain>,
    gathered: bool,
    /// What the generated pictures last looked like, for [`super::guard::they_are`].
    like: Option<super::guard::Like>,
    /// How large the window is inside.
    inside: Option<[u32; 2]>,
    /// So often one after the other its buffers did not take another size.
    unchanged: u32,
    warp: warp::Warp,
    /// The window is gone, and the run ends.
    lost: bool,
    shown: u64,
    covered: u64,
    microseconds: u64,
    whys: BTreeMap<String, u64>,
    /// The engine's objects the window showed last: the picture, and what lies over it.
    last: [usize; 2],
    /// Those the engine draws into in turn alias one texture (`XIAOHU_NATIVE_SHOWN_IN_ONE=1`, off by default).
    shares: bool,
}

impl Screen {
    /// `queue`: the one the engine's graphics lists run on.
    pub(crate) fn new(
        device: &ID3D12Device,
        queue: ID3D12CommandQueue,
        textures: Arc<Textures>,
        shots: Box<dyn Shots>,
        window: fn([u32; 2]) -> Option<usize>,
        over: fn([u32; 2]) -> Vec<Arc<Pane>>,
    ) -> Result<Screen, String> {
        Ok(Screen(Arc::new(Mutex::new(State {
            device: device.clone(),
            queue,
            textures,
            shots,
            window,
            over,
            sheets: Vec::new(),
            pass: Pass::new(device)?,
            air: Air::new(device)?,
            front: None,
            chain: None,
            generated: Generated::default(),
            plain: None,
            gathered: false,
            like: None,
            inside: None,
            unchanged: 0,
            warp: warp::Warp::default(),
            lost: false,
            shown: 0,
            covered: 0,
            microseconds: 0,
            whys: BTreeMap::new(),
            last: [0; 2],
            shares: !cfg!(test) && shown_in_one(),
        }))))
    }

    /// Everything is made anew in another size ([`super::reset`]): the generated pictures, what makes them, and what lists of ours kept go first. Whether they did.
    /// (Whoever has the screen may wait for the one who asks: that is not waited for.)
    pub(crate) fn makes_room(&self) -> bool {
        const LONGEST: Duration = Duration::from_millis(20);
        let began = Instant::now();
        loop {
            match self.0.try_lock() {
                Ok(mut s) => return s.makes_room(),
                Err(std::sync::TryLockError::Poisoned(s)) => return s.into_inner().makes_room(),
                Err(std::sync::TryLockError::WouldBlock) if began.elapsed() < LONGEST => std::thread::sleep(Duration::from_micros(200)),
                Err(std::sync::TryLockError::WouldBlock) => return false,
            }
        }
    }

    /// The engine shows a frame of `count` pictures.
    ///
    /// # Safety
    /// So many of them are at `first`, as the engine describes them. What draws them was given to the queue.
    pub(crate) unsafe fn show(&self, count: u32, first: *const Plane) {
        // (From before the lock on: the thread that shows generated pictures may have it.)
        let began = Instant::now();
        let mut s = lock(&self.0);
        let stood = began.elapsed();
        slow::extra(slow::Extra::ScreenLock, stood);
        if s.lost || count == 0 || first.is_null() {
            return;
        }
        // (Before a library for generated pictures is asked for one on a card that is gone. That ends here, not in its driver: see `crash::is_gone`.)
        if super::card::is_amds() {
            ends_if_gone(&s.device, "the card had stopped before it");
        }
        let mut noted = false;
        // SAFETY: the caller's.
        let done = s.show(unsafe { std::slice::from_raw_parts(first, count as usize) }, began, &mut noted);
        s.has_pacer(&self.0);
        // SAFETY: as above.
        s.last_shown(unsafe { std::slice::from_raw_parts(first, count as usize) }, done.is_ok());
        s.microseconds += began.elapsed().as_micros() as u64;
        if !noted {
            slow::spent(On::Screen, began.elapsed());
        }
        s.generated.handed(stood, began.elapsed());
        if let Err(why) = done {
            super::neural::not_run();
            ends_if_gone(&s.device, &why);
            note(&mut s.whys, why);
        }
    }

    pub(crate) fn line(&self) -> String {
        let s = lock(&self.0);
        let chain = s.chain.as_ref().map_or("no window yet".into(), |c| {
            let white = if c.white > 0.0 { format!(", in HDR with white at {} nits", c.white) } else { String::new() };
            format!("{}x{} of format {}{}{white}", c.size[0], c.size[1], c.format.0, if c.tears { ", not held by the screen's refresh" } else { "" })
        });
        format!(
            "screen: {} frames shown, {} with something laid over the picture ({chain}); {:.1} ms in that; {} lists; not shown: {:?}",
            s.shown,
            s.covered,
            s.microseconds as f64 / 1000.0,
            s.air.all.len(),
            s.whys
        ) + &s.chain.as_ref().and_then(|c| c.intel.as_ref()).map_or(String::new(), |intel| format!("; {}", intel.line()))
    }
}

fn is_gone(device: &ID3D12Device) -> bool {
    // SAFETY: a plain query.
    unsafe { device.GetDeviceRemovedReason() }.is_err()
}

/// Something was not shown. If the card's device is gone, the game ends: it does not come back, and nothing would be seen of what runs on.
fn ends_if_gone(device: &ID3D12Device, why: &str) {
    if is_gone(device) {
        let told = super::crash::told(device);
        super::neural::lost();
        system::lost(&format!("a present: {why}{told}"));
    }
}

/// Something was not shown. The log has it once.
fn note(whys: &mut BTreeMap<String, u64>, why: String) {
    if !whys.contains_key(&why) {
        tracing::warn!("PC renderer: not shown: {why}");
    }
    *whys.entry(why).or_default() += 1;
}

/// The formats a window shows, without what they say of how colours are kept: what the display is given is what lies in the texture.
fn shown_as(format: u32) -> Option<DXGI_FORMAT> {
    Some(match format {
        27..=29 => DXGI_FORMAT_R8G8B8A8_UNORM,
        87 | 90 | 91 => DXGI_FORMAT_B8G8R8A8_UNORM,
        23 | 24 => DXGI_FORMAT_R10G10B10A2_UNORM,
        9 | 10 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        _ => return None,
    })
}

/// `XIAOHU_NATIVE_SHOWN_IN_ONE=1` (off by default): alias the double-buffered presentation and interface targets
/// onto one GPU texture each to save ~46 MiB VRAM at 1440p (~100 MiB at 4K) on 8-12 GB cards.
fn shown_in_one() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_SHOWN_IN_ONE");
        if on {
            tracing::info!("PC renderer: double-buffered window and interface targets share one texture each (XIAOHU_NATIVE_SHOWN_IN_ONE=1)");
        }
        on
    })
}

#[cfg(test)]
mod shown_in_one_tests {
    use super::shown_in_one;

    #[test]
    fn shown_in_one_is_off_by_default() {
        if std::env::var_os("XIAOHU_NATIVE_SHOWN_IN_ONE").is_none() {
            assert!(!shown_in_one());
        }
    }
}

/// Which plane is the main picture: the bright-screen plane if present, else the first.
fn under(planes: &[Plane]) -> usize {
    planes.iter().position(|p| p.colours == BRIGHT).unwrap_or(0)
}

impl State {
    /// Records the last shown picture and overlay objects and aliases matching pairs onto one texture when enabled.
    fn last_shown(&mut self, planes: &[Plane], done: bool) {
        if !self.shares || planes.is_empty() {
            return;
        }
        let under = under(planes);
        // SAFETY: the engine passes an array of `p.count` resources.
        let object = |p: &Plane| if p.count == 0 || p.resources.is_null() { 0 } else { unsafe { get::<usize>(p.resources as usize) } };
        let over = planes.iter().enumerate().find(|&(i, _)| i != under).map_or(0, |(_, p)| object(p));
        let now = [object(&planes[under]), over];
        for (before, now) in std::mem::replace(&mut self.last, now).into_iter().zip(now) {
            if done && before != 0 && now != 0 && before != now {
                self.textures.share(before, now);
            }
        }
    }

    fn show(&mut self, planes: &[Plane], began: Instant, noted: &mut bool) -> Result<(), String> {
        let frame = frames::so_far() + 1;
        let under = under(planes);
        let texture = |p: &Plane| -> Result<(Arc<Tex>, DXGI_FORMAT), String> {
            if p.count == 0 || p.resources.is_null() {
                return Err("a present without a picture".into());
            }
            // SAFETY: the engine's array of as many resources.
            let object = unsafe { get::<usize>(p.resources as usize) };
            let tex = self.textures.get(object).ok_or("nothing was drawn into its picture")?;
            let format = shown_as(tex.format).ok_or_else(|| format!("no window shows format {}", tex.format))?;
            Ok((tex, format))
        };
        let (picture, format) = texture(&planes[under])?;
        // (More than one over the picture never comes.)
        let over = planes.iter().enumerate().find(|&(i, _)| i != under).map(|(_, p)| texture(p).map(|(t, f)| (t, f, p.colours == BRIGHT))).transpose()?;
        if super::hudless::wanted() {
            let planes_info: Vec<(u32, u32, u32, u32)> =
                planes.iter().filter_map(|p| texture(p).ok().map(|(t, f)| (p.colours, f.0 as u32, t.title.width as u32, t.title.height))).collect();
            super::hudless::note_present(&picture.resource, &planes_info, under, over.is_some());
        }
        let size = [picture.title.width as u32, picture.title.height];
        super::figures::shows(size);
        let shown = hdr::buffers(format);
        // (While it is put away, a window has no size: it keeps the one it had.)
        self.inside = window::inside().or(self.inside);
        let meant = canvas::meant_for(size);
        let canvas = canvas::choose(size, meant, window::screens_size(), self.inside, canvas::full_picture_swapchain());
        let picture_is = size;
        let size = canvas.size;
        if let Some(chain) = &self.chain {
            if super::present_hook::should_snapshot(frame) {
                super::present_hook::note_swapchain(&chain.swap);
            }
            super::present_hook::apply_pending_care(chain.through, chain.intel.is_some());
        }
        if self.chain.as_ref().is_some_and(|c| c.through) && let Some(who) = generate::another_chosen() {
            streamline::retire(format!("{who} is to make the pictures now (DLSS's come without Streamline from here on)"));
        }
        if self.chain.as_ref().is_some_and(|c| c.through) && streamline::is_over() {
            // (A window has one set of buffers at a time: these go first.)
            self.settle()?;
            streamline::gives_back();
            self.let_go();
            self.plain = None;
        }
        if self.chain.as_ref().is_some_and(|c| c.targets.is_empty()) {
            // (They were lost with a change of size: there is nothing to draw into, and they are made anew.)
            self.settle()?;
            streamline::off();
            self.let_go();
        }
        self.has_front()?;
        let window = match &self.chain {
            Some(chain) => chain.window,
            None => {
                let window = (self.window)(meant).ok_or("there is no window")?;
                window::shows(meant);
                let chain = Chain::new(&self.device, self.front.as_ref().map_or(&self.queue, |f| &f.queue), window, size, shown, self.intels())?;
                super::present_hook::note_swapchain(&chain.swap);
                self.chain = Some(chain);
                window
            }
        };
        if !window::lives(window) {
            self.lost = true;
            system::end("its window is gone");
            return Ok(());
        }
        self.generated.worked = None;
        let intels = self.chain.as_ref().is_some_and(|c| c.intel.is_some());
        reflex::by_intel(self.chain.as_ref().and_then(|c| c.intel.as_ref()).map(xess::Proxy::latency));
        if let Some(chain) = self.chain.as_mut()
            && let Some(white) = hdr::again(&chain.swap, chain.white)
        {
            chain.white = white;
        }
        // (The menu changes it while the game runs.)
        if let Some(chain) = self.chain.as_mut().filter(|c| c.white > 0.0) {
            chain.white = hdr::white();
        }
        if self.chain.as_ref().is_some_and(|c| (c.size, c.format) != (size, shown)) {
            self.catch_up()?;
            self.settle()?;
            let chain = self.chain.as_mut().ok_or("there is no window")?;
            window::shows(meant);
            if chain.through {
                streamline::off();
            }
            if let Some(intel) = &chain.intel {
                intel.off();
            }
            if let Err(why) = chain.change(&self.device, size, shown) {
                // (Windows may be at the screen's mode, as after a sleep, or an overlay at the buffers: the next frame asks again.)
                let through = chain.through;
                self.unchanged += 1;
                if self.unchanged >= PATIENT {
                    self.unchanged = 0;
                    if through { streamline::retire(why.clone()) } else { self.let_go() }
                }
                return Err(why);
            }
            self.unchanged = 0;
            self.generated.drop_ready();
        }
        if let (Some(chain), Some(inside)) = (&self.chain, self.inside) {
            chain.fills(inside);
        }
        // (Streamline makes them at the present, or we do, never both.)
        let through = self.chain.as_ref().is_some_and(|c| c.through);
        crate::panels::brand::picture_lies(canvas.at, canvas.picture);
        let panes = if crate::mod_api::picture_filmed() { Vec::new() } else { (self.over)(size) };
        let engines = Engines { picture: &picture, bright: planes[under].colours == BRIGHT, over: over.as_ref(), size: picture_is, canvas, format, panes: &panes };
        // (Intel's makes and shows them itself, at the present.)
        let each = if intels { self.each() } else { 0 };
        if !through
            && !intels
            && !crate::mod_api::picture_changed()
            && !crate::mod_api::picture_filmed()
            && !crate::mod_api::has_present_subscribers()
            && self.generates(&engines, self.shots.wants(frame))?
        {
            self.shown += 1;
            self.covered += u64::from(over.is_some());
            if slow::more() || super::stages::on() || super::defer::on() {
                slow::spent(On::Screen, began.elapsed());
                *noted = true;
            }
            frames::shown();
            return Ok(());
        }
        self.catch_up()?;
        if !self.generated.on() {
            // (Those lists are not used again for now, and still have the pictures and who made them.)
            self.lets_go_lists();
        }
        let gathers = through && self.gathers();
        if !gathers && each == 0 {
            self.plain = None;
        }
        if gathers || (intels && each > 0) {
            let texel = if shown == DXGI_FORMAT_R16G16B16A16_FLOAT { 8 } else { 4 };
            let pixels = u64::from(size[0]) * u64::from(size[1]);
            self.note_like(super::guard::Like { pixels, texel, over: 0, ready: 0, dlss: gathers });
        }
        let wants_mod_depth = crate::mod_api::wants_depth();
        let inputs = if gathers || each > 0 || wants_mod_depth { generate::take() } else { None };
        // (Apart from it, if there is something apart. Intel's wants it in any case.)
        let apart = (gathers || each > 0) && inputs.is_some() && (intels || over.is_some() || !panes.is_empty());
        // (A frame is not to be lost for it. Without memory for it nobody is given up: it is tried again later.)
        let plain = apart.then(|| self.plain(size, shown).map_err(|why| match () {
            () if generate::no_memory(&why) => {}
            () if intels => generate::give_up(generate::Generator::Xess, why),
            () => streamline::retire(why),
        }).ok()).flatten();
        // (Made of a picture with the interface in it they would be smeared.)
        let inputs = inputs.filter(|_| !apart || plain.is_some() || wants_mod_depth);
        let chain = self.chain.as_ref().ok_or("there is no window")?;
        // (By the window's own queue, if there is one: behind what the engine drew until now, and before what it draws next, maybe into the same pictures.)
        if let Some(front) = &self.front {
            let n = self.air.mark(&self.queue)?;
            self.air.before(&front.queue, n)?;
        }
        let sheet_which = usize::from(self.front.is_some());
        let mut sheets_done = [self.air.done(), self.front.as_ref().map_or(0, |f| f.air.done())];
        let (air, queue) = match &mut self.front {
            Some(front) => (&mut front.air, &front.queue),
            None => (&mut self.air, &self.queue),
        };
        let n = air.open(&self.device)?;
        sheets_done[sheet_which] = air.done();
        let flight = &mut air.all[n];
        let list = flight.list.clone();
        // SAFETY: a plain query.
        let turn = unsafe { chain.swap.GetCurrentBackBufferIndex() } as usize;
        let (buffer, view) = &chain.targets[turn];
        let mut field = None;
        // SAFETY: an open list of ours; the buffer, the pictures (kept with the list) and the panels' sheets live until it has run.
        let read = unsafe {
            let bright = planes[under].colours == BRIGHT;
            let allow_neural = self.generated.worked.is_none() && super::neural::asked();
            let allow_warp = (gathers || !self.generated.on()) && warp::wanted();
            let opened = self.generated.worked.is_none() && (allow_neural || allow_warp);
            if opened {
                super::layouts::lay_open(&list, &picture, true);
            }
            // (Before the interface and the panels come over it.)
            let worked = match self.generated.worked.take() {
                Some(worked) => {
                    flight.keeps.push(Box::new(worked.0.clone()));
                    Some(worked)
                }
                None => super::neural::over(&self.device, &list, &picture.resource, bright.then_some(chain.white), allow_neural, &mut flight.keeps),
            };
            let (texture, format_of_it) = worked.as_ref().map_or((&picture.resource, format), |(t, f)| (t, *f));
            let turned = if gathers {
                let of = warp::Picture { texture, size: picture_is, format: format_of_it };
                let turned = self.warp.before_streamline(&self.device, &list, of, inputs.as_ref(), size, allow_warp, &mut flight.keeps);
                turned.map(|(texture, said)| {
                    field = Some(said);
                    texture
                })
            } else if self.generated.on() {
                if intels {
                    self.warp.stands_aside();
                }
                None
            } else {
                self.warp.shows(&self.device, &list, warp::Picture { texture, size: picture_is, format: format_of_it }, allow_warp, &mut flight.keeps)
            };
            if opened {
                super::layouts::lay_open(&list, &picture, false);
            }
            let under = || Part { texture: turned.as_ref().unwrap_or(texture), format: format_of_it, bright };
            if let Some((plain, view)) = &plain {
                let laid = Laid { under: under(), over: None, moved: None, white: chain.white };
                target(&list, plain, true);
                let plain_pair = if sheet_which == 1 { (FRONT_PLAIN_PASS_PAIR + n) as u32 } else { pass_pair(n, 0) };
                // (HUD-less copy fed to Streamline or XeSS frame generation: never dither.)
                self.pass.skip_dither = true;
                self.pass.draw(&self.device, &list, plain_pair, *view, canvas, picture_is, shown, &laid, false)?;
                target(&list, plain, false);
                flight.keeps.push(Box::new(plain.clone()));
            }
            barrier(&list, buffer, Use::Shown, Use::Target);
            // (A frame without generated ones between others with them is as sharp as those.)
            let alone = !gathers && !intels && (!self.generated.on() || self.generated.sharpens_last()) && !allow_neural && !allow_warp;
            let texel_for_pixel = texel_for_pixel(canvas, picture_is, format_of_it);
            // (Without a second picture the interface may be in this one: it is not to be sharpened.)
            self.pass.sharp = sharpen::last::takes(alone && texel_for_pixel && !bright && chain.white <= 0.0 && over.is_some());
            // (Nor while Photo Mode is open: `scene/hud.rs`.)
            let show_over = !crate::mod_api::hides_title_ui() && !crate::scene::hud::hidden();
            let laid = Laid {
                under: under(),
                over: show_over.then_some(over.as_ref()).flatten().map(|(t, f, bright)| Part { texture: &t.resource, format: *f, bright: *bright }),
                moved: None,
                white: chain.white,
            };
            let pair = if sheet_which == 1 { (FRONT_PASS_PAIR + n) as u32 } else { pass_pair(n, 1) };
            // (Skip dither whenever the drawn picture goes on into Streamline/XeSS frame generation or into a capture.)
            let skip_dither = gathers
                || (intels && each > 0)
                || self.shots.bare(frame)
                || self.shots.wants(frame)
                || crate::mod_api::picture_filmed()
                || crate::mod_api::has_present_subscribers()
                || crate::mod_api::picture_changed();
            self.pass.skip_dither = skip_dither;
            self.pass.draw(&self.device, &list, pair, *view, canvas, picture_is, shown, &laid, true)?;
            // (The game's own photo is the game's picture: what of ours lies over it comes after.)
            let bare = if self.shots.bare(frame) {
                barrier(&list, buffer, Use::Target, Use::CopiedFrom);
                let read = read_back(&self.device, &list, buffer);
                barrier(&list, buffer, Use::CopiedFrom, Use::Target);
                // (The frame is shown all the same.)
                read.map_err(|why| self.shots.fails(frame, why)).ok()
            } else {
                None
            };
            for pane in &panes {
                let sheet = Sheet::of(&mut self.sheets, &self.device, pane, sheets_done, sheet_which);
                let laid = sheet.and_then(|at| self.pass.lay(&self.device, &list, shown, pane, at, chain.white));
                // (The picture is shown without it, then.)
                if let Err(why) = laid {
                    note(&mut self.whys, format!("a panel: {why}"));
                }
            }
            let mut now = Use::Target;
            let read = if bare.is_some() {
                bare
            } else if self.shots.wants(frame) {
                barrier(&list, buffer, now, Use::CopiedFrom);
                now = Use::CopiedFrom;
                read_back(&self.device, &list, buffer).map_err(|why| self.shots.fails(frame, why)).ok()
            } else {
                None
            };
            barrier(&list, buffer, now, Use::Shown);
            let color_space = if chain.white > 0.0 {
                DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020.0 as u32
            } else {
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709.0 as u32
            };
            let mod_depth = if wants_mod_depth {
                inputs.as_ref().map(|inp| {
                    flight.keeps.push(Box::new(inp.copies.clone()));
                    let near = inp.said.planes[0].min(inp.said.planes[1]);
                    let far = inp.said.planes[0].max(inp.said.planes[1]);
                    crate::mod_api::PresentDepth {
                        resource: inp.copies.depth.as_raw(),
                        width: inp.said.render[0],
                        height: inp.said.render[1],
                        near,
                        far,
                        flags: u32::from(inp.said.inverted),
                        vertical_fov: inp.said.fov,
                    }
                })
            } else {
                None
            };
            crate::mod_api::on_present(
                self.device.as_raw(),
                queue.as_raw(),
                buffer.as_raw(),
                list.as_raw(),
                size[0],
                size[1],
                shown.0 as u32,
                turn as u32,
                frame,
                color_space,
                picture_is[0],
                picture_is[1],
                mod_depth,
            );
            if let Some(intel) = &chain.intel {
                let of = inputs.as_ref().zip(plain.as_ref());
                // (Its buffers may be new since the frame began.)
                reflex::by_intel(Some(intel.latency()));
                intel.tells(&list, reflex::next_present(), of.map(|(inputs, plain)| xess::Work { inputs, plain: &plain.0, canvas, each }));
                flight.keeps.extend(inputs.as_ref().map(|i| Box::new(i.copies.clone()) as _));
            }
            read
        };
        flight.pictures.push(picture);
        self.covered += u64::from(over.is_some());
        flight.pictures.extend(over.map(|(t, ..)| t));
        if let Some((bytes, _)) = &read {
            flight.keeps.push(Box::new(bytes.clone()));
        }
        match air.fly(n, queue) {
            Ok(()) => {
                crate::mod_api::on_submitted(frame, queue.as_raw());
                crate::mod_api::on_retired(frame, true);
            }
            Err(why) => {
                crate::mod_api::on_retired(frame, false);
                self.sheets.iter_mut().filter(|s| s.until[sheet_which] == u64::MAX).for_each(|s| s.until[sheet_which] = air.n);
                return Err(why);
            }
        }
        self.sheets.iter_mut().filter(|s| s.until[sheet_which] == u64::MAX).for_each(|s| s.until[sheet_which] = air.n);
        if let Some((bytes, footprint)) = read {
            let white = chain.white;
            let pending = PendingShot { fence: air.fence.clone(), until: air.n, bytes, size, format: shown, pitch: footprint.RowPitch as usize, white };
            if let Some(pending) = self.shots.take_async(frame, pending) {
                match air.settle(queue).and_then(|()| mapped(&pending.bytes)) {
                    Ok(rows) => self.shots.take(frame, Shot { size, format: shown, pitch: pending.pitch, rows, white }),
                    Err(why) => self.shots.fails(frame, why),
                }
            }
        }
        if let Some(front) = &self.front {
            front.air.before(&self.queue, front.air.n)?;
        }
        let marked = reflex::present_begin();
        if through {
            let plain = plain.as_ref().map(|p| &p.0);
            streamline::before_present(&streamline::Shows { frame: marked, size, inputs: inputs.as_ref(), plain, field: field.as_ref(), canvas });
            // SAFETY: a plain fence query.
            let card = match &self.front {
                Some(front) => [front.air.n, unsafe { front.air.fence.GetCompletedValue() }],
                None => [self.air.n, unsafe { self.air.fence.GetCompletedValue() }],
            };
            streamline::rested(card);
        }
        // (Who sees to the times of generated pictures wants no wait here.)
        if let Some(intel) = &chain.intel {
            intel.present_begins();
        }
        let done = chain.present(if through { streamline::on() } else { intels || self.generated.on() });
        reflex::present_end(marked);
        let by_intel = chain.intel.as_ref().map_or(0, xess::Proxy::present_ends);
        if intels && let Err(why) = &done {
            generate::give_up(generate::Generator::Xess, why.clone());
        }
        if through && let Err(why) = &done {
            streamline::retire(why.clone());
        }
        super::lead::whole(marked);
        super::gaps::whole();
        done?;
        if super::delay::on() {
            let air = self.front.as_ref().map_or(&self.air, |front| &front.air);
            super::delay::shown(&air.fence, air.n);
        }
        let between = if through { streamline::after_present() } else { by_intel };
        (0..between).for_each(|_| frames::given(true));
        frames::given(false);
        self.shown += 1;
        if slow::more() || super::stages::on() || super::defer::on() {
            slow::spent(On::Screen, began.elapsed());
            *noted = true;
        }
        frames::shown();
        Ok(())
    }
}

impl State {
    /// Lets completed command lists release the pictures and generators they held.
    pub(super) fn lets_go_lists(&mut self) {
        self.air.lets_go();
        if let Some(front) = &mut self.front {
            front.air.lets_go();
        }
    }

    /// Tells [`super::guard`] what the generated pictures look like whenever that changes.
    fn note_like(&mut self, like: super::guard::Like) {
        if self.like != Some(like) {
            self.like = Some(like);
            super::guard::they_are(like);
        }
    }

    /// See [`Screen::makes_room`].
    fn makes_room(&mut self) -> bool {
        // (The engine's lists are over, so these are soon. If they are not, all stays as it is.)
        const SOON: Duration = Duration::from_millis(500);
        if self.air.settle_in(&self.queue, SOON).is_err() {
            return false;
        }
        if let Some(front) = &mut self.front
            && front.air.settle_in(&front.queue, SOON).is_err()
        {
            return false;
        }
        self.air.lets_go();
        self.front.iter_mut().for_each(|front| front.air.lets_go());
        self.generated.lets_go()
    }

    /// Until the card is through with all of ours.
    fn settle(&mut self) -> Result<(), String> {
        self.air.settle(&self.queue)?;
        self.front.as_mut().map_or(Ok(()), |front| front.air.settle(&front.queue))
    }

    /// The window's buffers go: a window has one set at a time, and other ones are to come. (The card is through with every present.)
    fn let_go(&mut self) {
        let Some(mut chain) = self.chain.take() else { return };
        chain.targets.clear();
        // (Programs that draw into the window's buffers, as overlays do, hold them until these change their size, and hold them for good if they
        // never do.)
        // SAFETY: nobody of ours has a buffer any more.
        if let Err(e) = unsafe { chain.swap.ResizeBuffers(chain.buffers, 8, 8, chain.format, flags(chain.tears)) } {
            tracing::info!("PC renderer: the window's old buffers go as they are: {e}");
        }
    }

    /// Whether the window's buffers are to be Intel's, which makes the pictures between then ([`xess`]).
    fn intels(&self) -> bool {
        if super::present_hook::avoid_proxy_fg() {
            return false;
        }
        let has = self.chain.as_ref().is_some_and(|c| c.intel.is_some());
        let (asked, who, wanted) = generate::stands();
        // (Not for every film without generated pictures.)
        who == generate::Generator::Xess && !streamline::live() && wanted.is_ok_and(|each| each > 0 || has && asked > 0)
    }

    /// The window has a queue of its own for as long as we make pictures and show them. Its buffers belong to one queue, so they are made anew when that changes.
    fn has_front(&mut self) -> Result<(), String> {
        // (Before the first buffers they are Streamline's already where it is ready: else they would be made for a queue of ours, and anew a frame later.)
        let through = self.chain.as_ref().is_some_and(|c| c.through) || self.chain.is_none() && streamline::has_reflex();
        // (Not for every film without generated pictures.)
        let intels = self.intels();
        // (Nor for every time the card's memory is full: that would have the card drained and the buffers made anew twice, for no memory at all.)
        let aside = super::guard::stands_aside() && generate::is_made();
        let needs = !through && !intels && !super::present_hook::hold_back_fg() && needs_front(self.front.is_some(), &generate::stands(), aside);
        // (A mod that draws into the window's buffers goes on with the queue it has found. On another it would write into one that is shown, and the card is lost.)
        // (Whatever was shown before counts, too: Streamline's buffers and Intel's go first, and then there are none here for a moment.)
        let has = self.front.is_some() || self.shown > 0 || self.chain.as_ref().is_some_and(|c| c.intel.is_none());
        let stays = !through && !intels && has && super::present_hook::keeps_queue();
        super::present_hook::stay_out(stays && self.front.is_none());
        let wanted = if stays { self.front.is_some() } else { needs };
        if wanted == self.front.is_some() && self.chain.as_ref().is_none_or(|c| c.intel.is_some() == intels) {
            if stays {
                reflex::generates(needs && wanted);
            }
            return Ok(());
        }
        self.catch_up()?;
        self.settle()?;
        self.let_go();
        // (Numbers of the other queue's.)
        self.sheets.iter_mut().for_each(|s| s.until = [0; 2]);
        self.generated.anew();
        if wanted != self.front.is_some() {
            let rank = if generated::ready_mode() == generated::ReadyMode::Plain { D3D12_COMMAND_QUEUE_PRIORITY_NORMAL } else { D3D12_COMMAND_QUEUE_PRIORITY_HIGH };
            self.front = if wanted { Some(Front::new(&self.device, rank)?) } else { None };
        }
        reflex::generates(wanted);
        Ok(())
    }
}

/// Whether the window needs a queue of its own. `there`: it has one; `aside`: pictures would be made but for the card's memory.
fn needs_front(there: bool, (asked, _, each): &(u32, generate::Generator, Result<u32, String>), aside: bool) -> bool {
    match each {
        Ok(0) => there && *asked > 0,
        Ok(_) => true,
        Err(_) => there && aside,
    }
}

/// A picture of the window's size and format, and the view it is drawn into by.
struct Plain {
    texture: ID3D12Resource,
    views: ID3D12DescriptorHeap,
    of: ([u32; 2], DXGI_FORMAT),
}

impl State {
    /// Whether pictures are wanted of Streamline now. What was gathered for them goes when they are not.
    fn gathers(&mut self) -> bool {
        generate::sweep();
        let wants = streamline::wants() > 0;
        if std::mem::replace(&mut self.gathered, wants) && !wants {
            self.plain = None;
            generate::let_go();
        }
        wants
    }

    /// The texture for what the window would show without the interface and the panels, at home.
    fn plain(&mut self, size: [u32; 2], format: DXGI_FORMAT) -> Result<(ID3D12Resource, D3D12_CPU_DESCRIPTOR_HANDLE), String> {
        if self.plain.as_ref().is_none_or(|p| p.of != (size, format)) {
            let texture = generate::texture(&self.device, &generate::plain(size, format, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET))?;
            let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: 1, ..Default::default() };
            // SAFETY: a plain creation, and a view of a live texture in a heap with room for it.
            let views: ID3D12DescriptorHeap = unsafe {
                let views: ID3D12DescriptorHeap = self.device.CreateDescriptorHeap(&desc).map_err(err("a view of a picture of ours"))?;
                self.device.CreateRenderTargetView(&texture, None, views.GetCPUDescriptorHandleForHeapStart());
                views
            };
            self.plain = Some(Plain { texture, views, of: (size, format) });
        }
        let plain = self.plain.as_ref().ok_or("no picture of ours")?;
        // SAFETY: a plain question.
        Ok((plain.texture.clone(), unsafe { plain.views.GetCPUDescriptorHandleForHeapStart() }))
    }
}

/// Our own picture is drawn into, or at home again.
///
/// # Safety
/// As [`barrier`].
unsafe fn target(list: &ID3D12GraphicsCommandList7, picture: &ID3D12Resource, begins: bool) {
    let home = (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_COMMON);
    // SAFETY: the caller's.
    unsafe { if begins { turn(list, picture, home, Use::Target.api()) } else { turn(list, picture, Use::Target.api(), home) } };
}

impl Drop for State {
    fn drop(&mut self) {
        // (Nothing goes while the card has it. Of a device that is gone nobody has anything.)
        let _ = self.settle();
    }
}

/// What a buffer of the window's is used for.
#[derive(Clone, Copy)]
enum Use {
    Shown,
    Target,
    CopiedFrom,
    CopiedInto,
}

impl Use {
    fn api(self) -> (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS, D3D12_BARRIER_LAYOUT) {
        match self {
            Use::Shown => (D3D12_BARRIER_SYNC_NONE, D3D12_BARRIER_ACCESS_NO_ACCESS, D3D12_BARRIER_LAYOUT_PRESENT),
            Use::Target => (D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_ACCESS_RENDER_TARGET, D3D12_BARRIER_LAYOUT_RENDER_TARGET),
            Use::CopiedFrom => (D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_COPY_SOURCE, D3D12_BARRIER_LAYOUT_COPY_SOURCE),
            Use::CopiedInto => (D3D12_BARRIER_SYNC_COPY, D3D12_BARRIER_ACCESS_COPY_DEST, D3D12_BARRIER_LAYOUT_COPY_DEST),
        }
    }
}

/// # Safety
/// An open list; `buffer` lives until it has run.
unsafe fn barrier(list: &ID3D12GraphicsCommandList7, buffer: &ID3D12Resource, from: Use, to: Use) {
    // SAFETY: the caller's.
    unsafe { turn(list, buffer, from.api(), to.api()) };
}

type How = (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS, D3D12_BARRIER_LAYOUT);

/// # Safety
/// As [`barrier`].
unsafe fn turn(list: &ID3D12GraphicsCommandList7, buffer: &ID3D12Resource, (sync, access, layout): How, (next, wants, then): How) {
    let one = [D3D12_TEXTURE_BARRIER {
        SyncBefore: sync,
        SyncAfter: next,
        AccessBefore: access,
        AccessAfter: wants,
        LayoutBefore: layout,
        LayoutAfter: then,
        // SAFETY: a borrowed pointer the barrier never releases.
        pResource: unsafe { std::mem::transmute_copy(buffer) },
        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    }];
    let group = [D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_TEXTURE,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: one.as_ptr() },
    }];
    // SAFETY: the caller's.
    unsafe { list.Barrier(&group) };
}

/// Copies a finished picture (`source`, at home) into the window's `buffer`, leaving both as they were.
///
/// # Safety
/// An open list; both textures have the same size and format and live until it has run.
unsafe fn copy_into(list: &ID3D12GraphicsCommandList7, source: &ID3D12Resource, buffer: &ID3D12Resource) {
    let barrier = |r: &ID3D12Resource, (sync, access, layout): How, (next, wants, then): How| D3D12_TEXTURE_BARRIER {
        SyncBefore: sync,
        SyncAfter: next,
        AccessBefore: access,
        AccessAfter: wants,
        LayoutBefore: layout,
        LayoutAfter: then,
        // SAFETY: a borrowed pointer the barrier never releases.
        pResource: unsafe { std::mem::transmute_copy(r) },
        Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    };
    let home = (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_COMMON);
    let shown = (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_PRESENT);
    let before = [barrier(source, home, Use::CopiedFrom.api()), barrier(buffer, shown, Use::CopiedInto.api())];
    let after = [barrier(source, Use::CopiedFrom.api(), home), barrier(buffer, Use::CopiedInto.api(), Use::Shown.api())];
    let group = |b: &[D3D12_TEXTURE_BARRIER; 2]| [D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_TEXTURE,
        NumBarriers: 2,
        Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: b.as_ptr() },
    }];
    // SAFETY: the caller's.
    unsafe {
        list.Barrier(&group(&before));
        list.CopyResource(buffer, source);
        list.Barrier(&group(&after));
    }
}

/// Records a copy of `buffer`, which is to be copied from, into memory of the processor's.
///
/// # Safety
/// As [`barrier`].
unsafe fn read_back(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList7,
    buffer: &ID3D12Resource,
) -> Result<(ID3D12Resource, D3D12_SUBRESOURCE_FOOTPRINT), String> {
    let (mut at, mut bytes) = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(), 0);
    let mut to: Option<ID3D12Resource> = None;
    // SAFETY: questions about a live texture, a plain creation, and a copy of all of it into a buffer made for that.
    unsafe {
        device.GetCopyableFootprints(&buffer.GetDesc(), 0, 1, 0, Some(&mut at), None, None, Some(&mut bytes));
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut to)
            .map_err(err("memory for a picture of the window"))?;
        let to = to.as_ref().ok_or("no memory for a picture of the window")?;
        let place = |r: &ID3D12Resource, kind, what| D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(r),
            Type: kind,
            Anonymous: what,
        };
        let from = place(buffer, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 });
        let into = place(to, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: at });
        list.CopyTextureRegion(&into, 0, 0, 0, &from, None);
    }
    Ok((to.ok_or("no memory for a picture of the window")?, at.Footprint))
}

/// What is in memory of the processor's that the card wrote.
fn mapped(from: &ID3D12Resource) -> Result<Vec<u8>, String> {
    let began = slow::more().then(Instant::now);
    let mut p = std::ptr::null_mut();
    // SAFETY: the card is through with it (the caller waited); read within its size.
    let result = unsafe {
        from.Map(0, None, Some(&mut p)).map_err(err("a picture of the window"))?;
        let bytes = std::slice::from_raw_parts(p.cast::<u8>(), from.GetDesc().Width as usize).to_vec();
        from.Unmap(0, None);
        Ok(bytes)
    };
    if let Some(began) = began {
        slow::extra(slow::Extra::ShotMap, began.elapsed());
    }
    result
}

// ---------------------------------------------------------------------------
// The panels
// ---------------------------------------------------------------------------

/// Memory of the processor's that the card reads a panel from.
struct Sheet {
    buffer: ID3D12Resource,
    /// Where it lies for the processor, and how many texels fit.
    at: *mut u32,
    texels: usize,
    has: Arc<Pane>,
    /// The last list of each queue (`[0]` the engine's, `[1]` the window's) that read it; [`u64::MAX`]: the one that is made now.
    until: [u64; 2],
}

// SAFETY: `at` is the buffer's own memory, which anybody may write who has the sheet.
unsafe impl Send for Sheet {}

impl Sheet {
    /// Whether both queues are through with the sheet.
    fn is_free(until: [u64; 2], done: [u64; 2]) -> bool {
        until[0] <= done[0] && until[1] <= done[1]
    }

    /// Where the card finds `pane`; each queue is through up to `done`, and `which` (`0` engine, `1` window) reads it now. A sheet has a panel for as
    /// long as that is shown; then another gets it.
    fn of(all: &mut Vec<Sheet>, device: &ID3D12Device, pane: &Arc<Pane>, done: [u64; 2], which: usize) -> Result<u64, String> {
        // (The card reads as many as the size says, whether they are there or not.)
        if pane.texels.len() != pane.size.iter().map(|&n| n as usize).product::<usize>() {
            return Err(format!("{} texels for {:?}", pane.texels.len(), pane.size));
        }
        let i = match all.iter().position(|s| Arc::ptr_eq(&s.has, pane)) {
            Some(i) => i,
            None => {
                let texels = pane.texels.len();
                let free = all.iter().position(|s| Self::is_free(s.until, done) && s.texels >= texels);
                let i = match free {
                    Some(i) => i,
                    None => {
                        // (One that is too small is of no use any more.)
                        all.retain(|s| !Self::is_free(s.until, done));
                        all.push(Sheet::new(device, texels, pane.clone())?);
                        all.len() - 1
                    }
                };
                // SAFETY: there is room for as many; nobody reads it now.
                unsafe { std::ptr::copy_nonoverlapping(pane.texels.as_ptr(), all[i].at, texels) };
                all[i].has = pane.clone();
                i
            }
        };
        all[i].until[which] = u64::MAX;
        // SAFETY: a plain question.
        Ok(unsafe { all[i].buffer.GetGPUVirtualAddress() })
    }

    fn new(device: &ID3D12Device, texels: usize, has: Arc<Pane>) -> Result<Sheet, String> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 4 * texels.max(1) as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
        let (mut buffer, mut at): (Option<ID3D12Resource>, _) = (None, std::ptr::null_mut());
        // SAFETY: a plain creation; it stays mapped as long as it lives.
        unsafe {
            device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut buffer)
                .map_err(err("memory for a panel"))?;
            let buffer = buffer.ok_or("no memory for a panel")?;
            buffer.Map(0, Some(&D3D12_RANGE::default()), Some(&mut at)).map_err(err("memory for a panel"))?;
            Ok(Sheet { buffer, at: at.cast(), texels, has, until: [0; 2] })
        }
    }
}

// ---------------------------------------------------------------------------
// The lists
// ---------------------------------------------------------------------------

/// One list, and what it needs until it has run.
struct Flight {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList7,
    /// It was begun and did not go to the card (yet). If an error came in between, nobody knows how it stands: another takes its place.
    begun: bool,
    until: u64,
    pictures: Vec<Arc<Tex>>,
    keeps: Vec<Box<dyn std::any::Any + Send>>,
}

/// The window's own queue, and its lists. On the engine's a picture whose time has come would wait for all the engine has drawn since: with a card that has
/// all it can do that is a frame or two, and the pictures between two frames would come out right behind one another. This one goes first.
struct Front {
    queue: ID3D12CommandQueue,
    air: Air,
}

impl Front {
    fn new(device: &ID3D12Device, priority: D3D12_COMMAND_QUEUE_PRIORITY) -> Result<Front, String> {
        let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, Priority: priority.0, ..Default::default() };
        // SAFETY: a plain creation.
        let queue = unsafe { device.CreateCommandQueue(&desc) }.map_err(err("a queue for the window"))?;
        Ok(Front { queue, air: Air::new(device)? })
    }
}

/// The present's lists.
struct Air {
    fence: ID3D12Fence,
    n: u64,
    all: Vec<Flight>,
}

/// A list that is closed, and its memory. (A new one is open; it is closed so that all begin alike.)
fn new_list(device: &ID3D12Device) -> Result<(ID3D12CommandAllocator, ID3D12GraphicsCommandList7), String> {
    // SAFETY: plain creations.
    unsafe {
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(err("memory for the present's list"))?;
        let list: ID3D12GraphicsCommandList =
            device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).map_err(err("the present's list"))?;
        list.Close().map_err(err("the present's list"))?;
        Ok((allocator, list.cast::<ID3D12GraphicsCommandList7>().map_err(err("a list that knows barriers"))?))
    }
}

/// How long the card may take to a present before nobody waits for it any more. (A card that is lost says that it has come to everything.)
const LONGEST: Duration = Duration::from_secs(10);

impl Air {
    fn new(device: &ID3D12Device) -> Result<Air, String> {
        // SAFETY: a plain creation.
        let fence = unsafe { device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.map_err(err("a fence for the present"))?;
        Ok(Air { fence, n: 0, all: Vec::new() })
    }

    /// The last signal the card has come to.
    fn done(&self) -> u64 {
        // SAFETY: a plain query.
        unsafe { self.fence.GetCompletedValue() }
    }

    /// What `queue` is given from now on runs once the card has come to `n`, whose signal is on its way. (0: nothing was ever sent.)
    fn before(&self, queue: &ID3D12CommandQueue, n: u64) -> Result<(), String> {
        if n == 0 {
            return Ok(());
        }
        // SAFETY: a fence of ours.
        unsafe { queue.Wait(&self.fence, n) }.map_err(err("a present"))
    }

    /// Until the card has come to `n`, but not for ever: whoever waits here has the screen's lock.
    fn wait(&self, n: u64) -> Result<(), String> {
        self.wait_for(n, LONGEST)
    }

    fn wait_for(&self, n: u64, longest: Duration) -> Result<(), String> {
        // SAFETY: a fence of ours, and an event of this call's own (Direct3D holds on to it by itself, should it be told after that).
        unsafe {
            if self.fence.GetCompletedValue() >= n {
                return Ok(());
            }
            let event = CreateEventW(None, false, false, None).map_err(err("an event for a present"))?;
            let done = self.fence.SetEventOnCompletion(n, event).map_err(err("a present"));
            if done.is_ok() {
                let _ = WaitForSingleObject(event, longest.as_millis() as u32);
            }
            let _ = CloseHandle(event);
            done?;
            if self.fence.GetCompletedValue() >= n { Ok(()) } else { Err(format!("the card has not come to a present in {} s", longest.as_secs())) }
        }
    }

    /// Until the card is through with all, the last present as well: it comes after its list, and has the window's buffer until it is done.
    fn settle(&mut self, queue: &ID3D12CommandQueue) -> Result<(), String> {
        let began = slow::more().then(Instant::now);
        let n = self.mark(queue)?;
        let done = self.wait(n);
        if done.is_ok() {
            self.lets_go();
        }
        if let Some(began) = began {
            slow::extra(slow::Extra::ScreenSettle, began.elapsed());
        }
        done
    }

    /// The same, but no longer than so long.
    fn settle_in(&mut self, queue: &ID3D12CommandQueue, longest: Duration) -> Result<(), String> {
        let n = self.mark(queue)?;
        self.wait_for(n, longest)
    }

    /// What lists have that the card is through with goes now, and not when each is used again. (One that is open keeps its own.)
    fn lets_go(&mut self) {
        let done = self.done();
        for f in self.all.iter_mut().filter(|f| !f.begun && f.until <= done) {
            f.pictures.clear();
            f.keeps.clear();
        }
    }

    /// A signal behind all the queue was given: its number.
    fn mark(&mut self, queue: &ID3D12CommandQueue) -> Result<u64, String> {
        // (Counted once it is on its way: nobody may wait for one that is not.)
        // SAFETY: a fence of ours.
        unsafe { queue.Signal(&self.fence, self.n + 1) }.map_err(err("a present"))?;
        self.n += 1;
        Ok(self.n)
    }

    /// An open list: its place.
    fn open(&mut self, device: &ID3D12Device) -> Result<usize, String> {
        // SAFETY: a plain query.
        let done = unsafe { self.fence.GetCompletedValue() };
        if done == u64::MAX {
            return Err("the card is gone".into());
        }
        let oldest = (0..self.all.len()).min_by_key(|&i| self.all[i].until);
        let i = match oldest {
            Some(i) if self.all[i].until <= done || self.all.len() >= IN_THE_AIR => i,
            _ => {
                let (allocator, list) = new_list(device)?;
                self.all.push(Flight { allocator, list, begun: false, until: 0, pictures: Vec::new(), keeps: Vec::new() });
                self.all.len() - 1
            }
        };
        self.wait(self.all[i].until)?;
        let f = &mut self.all[i];
        if f.begun {
            (f.allocator, f.list) = new_list(device)?;
        }
        f.pictures.clear();
        f.keeps.clear();
        f.begun = true;
        // SAFETY: the card is through with both.
        unsafe {
            f.allocator.Reset().map_err(err("the present's list again"))?;
            f.list.Reset(&f.allocator, None).map_err(err("the present's list again"))?;
        }
        Ok(i)
    }

    /// The list at `i` goes to the card.
    fn fly(&mut self, i: usize, queue: &ID3D12CommandQueue) -> Result<(), String> {
        let f = &mut self.all[i];
        // SAFETY: a list of ours, closed here; what it uses is kept with it.
        unsafe {
            let list = f.list.cast().map_err(err("the present's list"))?;
            f.list.Close().map_err(err("the present's list closes"))?;
            queue.ExecuteCommandLists(&[Some(list)]);
            // (From here on the card has it. Without its own signal it is over with the next one that gets through.)
            (f.begun, f.until) = (false, self.n + 1);
            queue.Signal(&self.fence, self.n + 1).map_err(err("a present"))?;
        }
        self.n += 1;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// The window's buffers
// ---------------------------------------------------------------------------

/// Bytes of card memory currently held by the window's swap chain back buffers.
static SWAP_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Bytes of card memory currently held by frame-generation frame sets ([`screen_generated::Pictures`]).
static FG_BYTES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Card memory held by the swap chain (`[0]`) and frame-generation frame sets (`[1]`).
pub(super) fn bytes_on_card() -> [u64; 2] {
    [SWAP_BYTES.load(std::sync::atomic::Ordering::Relaxed), FG_BYTES.load(std::sync::atomic::Ordering::Relaxed)]
}

impl Drop for Chain {
    fn drop(&mut self) {
        SWAP_BYTES.store(0, std::sync::atomic::Ordering::Relaxed);
    }
}

struct Chain {
    swap: IDXGISwapChain3,
    window: usize,
    size: [u32; 2],
    format: DXGI_FORMAT,
    /// A present need not wait for the screen's refresh (one of variable refresh follows it).
    tears: bool,
    views: ID3D12DescriptorHeap,
    targets: Vec<(ID3D12Resource, D3D12_CPU_DESCRIPTOR_HANDLE)>,
    /// As [`Laid::white`].
    white: f32,
    buffers: u32,
    /// They are Streamline's, which generates at their present ([`streamline`]).
    through: bool,
    /// They lie on the window and are not its own: it still has others that somebody holds.
    _lies: Option<over::Over>,
    /// The window they were last made to fill, and their size then.
    filled: Cell<([u32; 2], [u32; 2])>,
    /// Presents so far; what the last answered; how Windows brought them to the screen.
    presents: Cell<u64>,
    answered: Cell<i32>,
    brought: Cell<i32>,
    /// They are Intel's, which makes pictures at their present. (Last: everything else of the chain's goes first.)
    intel: Option<xess::Proxy>,
}

impl Chain {
    fn new(device: &ID3D12Device, queue: &ID3D12CommandQueue, window: usize, size: [u32; 2], format: DXGI_FORMAT, intels: bool) -> Result<Chain, String> {
        // SAFETY: a plain creation.
        let factory: IDXGIFactory5 = unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }.map_err(err("a window's buffers"))?;
        if let Ok(base) = factory.cast::<IDXGIFactory2>() {
            super::present_hook::note_factory(&base);
        }
        let by_streamline = |rests| streamline::makes_buffers(&factory, rests).map(|by| by.and_then(|(front, queue)| Chain::made(device, &factory, (&front, &queue, streamline::BUFFERS), window, size, format)));
        match by_streamline(false) {
            Some(Ok(mut chain)) => {
                streamline::buffers_made();
                chain.through = true;
                return Ok(chain);
            }
            Some(Err(why)) => streamline::retire(why),
            None => {}
        }
        let own = factory.cast().map_err(err("a window's buffers"))?;
        if intels {
            match Chain::by_intel(device, &factory, (&own, queue), window, size, format) {
                Ok(chain) => return Ok(chain),
                Err(why) => generate::give_up(generate::Generator::Xess, why),
            }
        }
        let plain = Chain::made(device, &factory, (&own, queue, BUFFERS), window, size, format);
        let Err(why) = &plain else { return plain };
        if let Some(Ok(chain)) = by_streamline(true) {
            // (What it had of the window did not go: its buffers show pictures all the same, and it makes none.)
            tracing::warn!("PC renderer: the window's buffers stay Streamline's, which does nothing with them");
            return Ok(chain);
        }
        // (Somebody holds the ones before, and nothing would be seen any more but the last picture in them.)
        match Chain::lies_on(device, &factory, (&own, queue), window, size, format) {
            Ok(chain) => {
                tracing::warn!("PC renderer: the window has buffers already that another program holds ({why}): ours lie on it");
                Ok(chain)
            }
            Err(also) => {
                static ONCE: std::sync::Once = std::sync::Once::new();
                ONCE.call_once(|| tracing::warn!("PC renderer: buffers on the window: {also}"));
                plain
            }
        }
    }

    fn by_intel(device: &ID3D12Device, factory: &IDXGIFactory5, (own, queue): (&IDXGIFactory2, &ID3D12CommandQueue), window: usize, size: [u32; 2], format: DXGI_FORMAT) -> Result<Chain, String> {
        let tears = can_tear(factory);
        let (swap, intel) = xess::Proxy::new(device, own, queue, HWND(window as *mut _), &described(size, format, BUFFERS, tears))?;
        let mut chain = Chain::with(device, factory, swap, window, (size, format, BUFFERS, tears), None)?;
        chain.intel = Some(intel);
        Ok(chain)
    }

    /// Buffers that Windows' desktop lays on a window which has others.
    fn lies_on(device: &ID3D12Device, factory: &IDXGIFactory5, (front, queue): (&IDXGIFactory2, &ID3D12CommandQueue), window: usize, size: [u32; 2], format: DXGI_FORMAT) -> Result<Chain, String> {
        let desc = described(size, format, BUFFERS, false);
        // SAFETY: a plain creation.
        let swap = unsafe { front.CreateSwapChainForComposition(queue, &desc, None) }.map_err(err("a window's buffers"))?;
        let lies = over::Over::new(window, &swap)?;
        Chain::with(device, factory, swap, window, (size, format, BUFFERS, false), Some(lies))
    }

    /// `by`: whose factory and queue make them, and how many.
    fn made(device: &ID3D12Device, factory: &IDXGIFactory5, by: (&IDXGIFactory2, &ID3D12CommandQueue, u32), window: usize, size: [u32; 2], format: DXGI_FORMAT) -> Result<Chain, String> {
        let (front, queue, buffers) = by;
        // SAFETY: plain creations for a window of this process.
        let (tears, swap) = unsafe {
            let tears = can_tear(factory);
            let desc = described(size, format, buffers, tears);
            (tears, front.CreateSwapChainForHwnd(queue, HWND(window as *mut _), &desc, None, None).map_err(err("a window's buffers"))?)
        };
        Chain::with(device, factory, swap, window, (size, format, buffers, tears), None)
    }

    fn with(device: &ID3D12Device, factory: &IDXGIFactory5, swap: IDXGISwapChain1, window: usize, what: ([u32; 2], DXGI_FORMAT, u32, bool), lies: Option<over::Over>) -> Result<Chain, String> {
        let (size, format, buffers, tears) = what;
        // SAFETY: plain creations for a window of this process.
        let mut chain = unsafe {
            // (Alt+Enter is the window's own affair: what DXGI makes of it shows nothing of a chain like this.)
            if let Err(e) = factory.MakeWindowAssociation(HWND(window as *mut _), DXGI_MWA_NO_ALT_ENTER) {
                tracing::warn!("PC renderer: DXGI still handles Alt+Enter: {e}");
            }
            let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: buffers, ..Default::default() };
            let views = device.CreateDescriptorHeap(&desc).map_err(err("views of a window's buffers"))?;
            let swap = swap.cast::<IDXGISwapChain3>().map_err(err("a window's buffers"))?;
            Chain { swap, window, size, format, tears, views, targets: Vec::new(), white: 0.0, buffers, through: false, intel: None, _lies: lies, filled: Default::default(), presents: Cell::new(0), answered: Cell::new(0), brought: Cell::new(-1) }
        };
        chain.take(device)?;
        tracing::info!(
            "PC renderer: the window shows {}x{} of format {}, {buffers} buffers, on a screen of {:?}{}",
            size[0],
            size[1],
            format.0,
            window::screens_size().unwrap_or_default(),
            if chain.past_refresh() { ", not held by the screen's refresh" } else { "" }
        );
        Ok(chain)
    }

    /// The buffers as they are now; after an error there are none.
    fn take(&mut self, device: &ID3D12Device) -> Result<(), String> {
        self.targets.clear();
        let mut targets = Vec::new();
        // SAFETY: views of live buffers in a heap that has room for them.
        unsafe {
            let first = self.views.GetCPUDescriptorHandleForHeapStart().ptr;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
            for i in 0..self.buffers {
                let buffer: ID3D12Resource = self.swap.GetBuffer(i).map_err(err("a window's buffer"))?;
                let view = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: first + step * i as usize };
                let desc = D3D12_RENDER_TARGET_VIEW_DESC { Format: self.format, ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2D, ..Default::default() };
                device.CreateRenderTargetView(&buffer, Some(&desc), view);
                targets.push((buffer, view));
            }
        }
        self.targets = targets;
        let swap_bytes: u64 = self
            .targets
            .iter()
            .map(|(buffer, _)| {
                // SAFETY: plain query on a live swap-chain back buffer.
                unsafe { device.GetResourceAllocationInfo(0, &[buffer.GetDesc()]) }.SizeInBytes
            })
            .sum();
        SWAP_BYTES.store(swap_bytes, std::sync::atomic::Ordering::Relaxed);
        self.white = hdr::dress(&self.swap);
        Ok(())
    }

    /// The engine's picture has another size or format. (The card is through with every present.) Refused, the buffers are still those before.
    fn change(&mut self, device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT) -> Result<(), String> {
        self.targets.clear();
        // SAFETY: nobody has a buffer any more.
        let asks = |[width, height]: [u32; 2], format| unsafe { self.swap.ResizeBuffers(self.buffers, width, height, format, flags(self.tears)) };
        let changed = asks(size, format).map_err(err("a window's buffers in another size"));
        if changed.is_err()
            && let Err(e) = asks(self.size, self.format)
        {
            // (Windows may have let go of the ones there were before it said no.)
            tracing::warn!("PC renderer: the window's buffers do not come back in the size they had: {e}");
        }
        if changed.is_ok() {
            (self.size, self.format) = (size, format);
        }
        let taken = self.take(device);
        if let (Err(_), Err(why)) = (&changed, &taken) {
            // (The next frame finds none, and makes new ones.)
            tracing::warn!("PC renderer: the window has no buffers for now: {why}");
        }
        changed.and(taken)?;
        tracing::info!("PC renderer: the window shows {}x{} of format {} now", size[0], size[1], format.0);
        Ok(())
    }

    /// Buffers of the window's own are made as large as it is by Windows. Those that lie on it are not: they would fill a corner of it, or stand out.
    fn fills(&self, inside: [u32; 2]) {
        if self._lies.is_none() || self.filled.replace((inside, self.size)) == (inside, self.size) {
            return;
        }
        let [across, down] = [0, 1].map(|i| inside[i] as f32 / self.size[i].max(1) as f32);
        let larger = DXGI_MATRIX_3X2_F { _11: across, _22: down, ..Default::default() };
        // SAFETY: buffers made for the desktop's composition; the numbers live for the call.
        if let Err(e) = unsafe { self.swap.SetMatrixTransform(&larger) } {
            tracing::warn!("PC renderer: what lies on the window has not its size: {e}");
        }
    }

    /// Whether a present goes past the screen's refresh. Pictures larger than the screen the window is on now are left to the desktop, which makes them
    /// smaller.
    fn past_refresh(&self) -> bool {
        self.tears && !window::larger_than_screen(self.size)
    }

    /// `paced`: a thread of ours or Streamline sees to the time, and nobody waits here.
    fn present(&self, paced: bool) -> Result<(), String> {
        let even = !paced && refresh::wait(&self.swap, frames::drawn());
        let asked = refresh::interval();
        let interval = interval(paced, self.through && streamline::can_wait(), asked, no_tears());
        let ours = paced && !self.through && self.intel.is_none();
        let (interval, how) = (interval, way(interval, !even && self.past_refresh(), ours && asked > 0));
        // SAFETY: the window's own buffers, which nothing draws into now but what was sent.
        let answer = unsafe { self.swap.Present(interval, how) };
        // (Some answers are no failures and yet say that nothing was seen.)
        if answer.is_ok() && self.answered.replace(answer.0) != answer.0 {
            tracing::info!("PC renderer: a present answers {:#010x} now (0: shown; 0x087a0001: nobody sees the window)", answer.0);
        }
        if answer == DXGI_ERROR_MODE_CHANGE_IN_PROGRESS {
            // (After a sleep, or as a screen comes or goes. This picture is not seen; the window and who generates for it stay.)
            return Ok(());
        }
        super::hold::window_shown(interval == 0 && how == DXGI_PRESENT_ALLOW_TEARING, answer == DXGI_STATUS_OCCLUDED);
        self.says_how(interval, how);
        answer.ok().map_err(err("a present"))
    }

    /// Says in the log how Windows brings the pictures to the screen, when that changes.
    fn says_how(&self, interval: u32, how: DXGI_PRESENT) {
        /// It is asked with every so many presents.
        const ASKS: u64 = 64;
        let n = self.presents.get() + 1;
        self.presents.set(n);
        if self.through || self.intel.is_some() || !n.is_multiple_of(ASKS) {
            return;
        }
        let mut now = DXGI_FRAME_STATISTICS_MEDIA::default();
        // SAFETY: a plain question about the window's own buffers. (Without an answer nothing is said.)
        if unsafe { self.swap.cast::<IDXGISwapChainMedia>().and_then(|media| media.GetFrameStatisticsMedia(&mut now)) }.is_err() {
            return;
        }
        let mode = now.CompositionMode;
        if self.brought.replace(mode.0) != mode.0 {
            let by = match mode {
                DXGI_FRAME_PRESENTATION_MODE_COMPOSED => "the desktop composes them",
                DXGI_FRAME_PRESENTATION_MODE_OVERLAY => "the display's own hardware lays them on the screen",
                DXGI_FRAME_PRESENTATION_MODE_NONE => "neither the desktop nor an overlay",
                _ => "Windows could not compose them",
            };
            tracing::info!("PC renderer: how the window's pictures get to the screen: {by} ({}); {}x{}, interval {interval}, flags {:#x}", mode.0, self.size[0], self.size[1], how.0);
        }
    }
}

/// Whether the picture is shown as large as it is, in one of the formats that the sharpening in the last draw is made for.
fn texel_for_pixel(canvas: Canvas, picture: [u32; 2], format: DXGI_FORMAT) -> bool {
    canvas.picture == picture && matches!(format, DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_R10G10B10A2_UNORM)
}

pub(super) fn on(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
}

/// A window's buffers can be shown past the screen's refresh here, and the player has nothing against it.
fn can_tear(factory: &IDXGIFactory5) -> bool {
    let mut can = BOOL(0);
    // SAFETY: a question with a place for its answer.
    let asked = unsafe { factory.CheckFeatureSupport(DXGI_FEATURE_PRESENT_ALLOW_TEARING, (&raw mut can).cast(), size_of::<BOOL>() as u32) };
    asked.is_ok() && can.as_bool() && !no_tears()
}

/// The player wants no picture that begins in the middle of a refresh.
fn no_tears() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| on("XIAOHU_NATIVE_NO_TEARING"))
}

/// How a present goes that waits for so many refreshes. `whole`: the player wants each picture whole, and ours are between them: those wait for none. The
/// thread that shows them has the screen's lock, and the engine's would stand at it until the refresh. Without leave to tear Windows shows the last one it
/// was given at each refresh: nothing tears and nobody waits, and of more pictures than the screen shows some are not seen.
fn way(interval: u32, past_refresh: bool, whole: bool) -> DXGI_PRESENT {
    if interval == 0 && past_refresh && !whole { DXGI_PRESENT_ALLOW_TEARING } else { DXGI_PRESENT(0) }
}

/// How many refreshes a present waits for. `asked`: by the player's own row; `can_wait`: Streamline makes the pictures between and says that they can
/// wait. It shows them itself, and with 0 they go past the refresh whatever the window's buffers are made for; more than 1 it does not know.
fn interval(paced: bool, can_wait: bool, asked: u32, no_tears: bool) -> u32 {
    match (paced, can_wait) {
        (false, _) => asked,
        (true, true) => u32::from(asked > 0 || no_tears),
        (true, false) => 0,
    }
}

/// Whether the finished frames, those between with them, wait for the screen's refresh now.
pub(super) fn pictures_wait() -> bool {
    interval(true, streamline::can_wait(), refresh::interval(), no_tears()) > 0
}

fn described(size: [u32; 2], format: DXGI_FORMAT, buffers: u32, tears: bool) -> DXGI_SWAP_CHAIN_DESC1 {
    DXGI_SWAP_CHAIN_DESC1 {
        Width: size[0],
        Height: size[1],
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: buffers,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        Flags: flags(tears).0 as u32,
        ..Default::default()
    }
}

fn flags(tears: bool) -> DXGI_SWAP_CHAIN_FLAG {
    if tears { DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING } else { DXGI_SWAP_CHAIN_FLAG(0) }
}

// ---------------------------------------------------------------------------
// The draw
// ---------------------------------------------------------------------------

/// A picture of the engine's.
#[derive(Clone, Copy)]
struct Part<'a> {
    texture: &'a ID3D12Resource,
    format: DXGI_FORMAT,
    /// It is made for a screen in HDR.
    bright: bool,
}

/// What the window is to show.
struct Laid<'a> {
    under: Part<'a>,
    over: Option<Part<'a>>,
    /// The pieces of `over` that are to be elsewhere, for a generated picture.
    moved: Option<Moved<'a>>,
    /// On a screen in HDR: how bright white is that nobody made for it (nits). 0: the screen is none.
    white: f32,
}

struct Pass {
    signature: ID3D12RootSignature,
    /// Two views for each list.
    views: ID3D12DescriptorHeap,
    /// The pipelines for each format of a window: for the pictures, for a panel (true).
    made: Vec<((DXGI_FORMAT, bool), ID3D12PipelineState)>,
    /// For generated pictures whose interface has pieces that moved.
    moved: Option<MovedPass>,
    /// What the player wants of the picture.
    wanted: fn() -> Wanted,
    /// How much of its most RCAS has in the next draw, and in that alone; 0: that one sharpens nothing.
    sharp: f32,
    /// The pipelines for that, by the window's format.
    sharper: Vec<(DXGI_FORMAT, ID3D12PipelineState)>,
    /// Pipelines for `DEBAND=1` (ordinary `false`, sharpened `true`), created only when [`debands`] is active.
    deband_made: Vec<((DXGI_FORMAT, bool), ID3D12PipelineState)>,
    /// See [`keeps_black`]. (Before the first draw: the pipelines are made by it.)
    black: bool,
    /// See [`grades_picture`]. (Before the first draw: adds 4 live grading root constants.)
    grade: bool,
    /// See [`ui_crisp`]. (Before the first draw: 4-tap UI downsample and linear HDR UI blend.)
    crisp: bool,
    /// See [`debands`].
    deband: bool,
    /// Skips dither for the next draw alone (frame-generator inputs, captures, and `FG_READY` resize fallbacks).
    skip_dither: bool,
}

/// `numbers` at `b0`, a buffer at `t0`, and the views of the heap; `seen`: by which programs.
fn signature(device: &ID3D12Device, numbers: u32, seen: D3D12_SHADER_VISIBILITY) -> Result<ID3D12RootSignature, String> {
    let parameters = [
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 { Constants: D3D12_ROOT_CONSTANTS { Num32BitValues: numbers, ..Default::default() } },
            ShaderVisibility: seen,
        },
        // A panel's texels, or the pieces of an interface that moved.
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 { Descriptor: D3D12_ROOT_DESCRIPTOR1::default() },
            ShaderVisibility: seen,
        },
    ];
    let stretch = [D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        MaxLOD: D3D12_FLOAT32_MAX,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        ..Default::default()
    }];
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: parameters.len() as u32,
                pParameters: parameters.as_ptr(),
                NumStaticSamplers: 1,
                pStaticSamplers: stretch.as_ptr(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED,
            },
        },
    };
    // SAFETY: descriptions that live for the calls.
    unsafe {
        let mut blob = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).map_err(err("the present's root signature"))?;
        let blob = blob.ok_or("no root signature for the present")?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature(0, bytes).map_err(err("the present's root signature"))
    }
}

/// `laid`: what it draws lies over what is there, its colours multiplied by how much it covers.
fn pipeline(device: &ID3D12Device, signature: &ID3D12RootSignature, format: DXGI_FORMAT, corner: &[u8], texel: &[u8], laid: bool) -> Result<ID3D12PipelineState, String> {
    let code = |c: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: c.as_ptr().cast(), BytecodeLength: c.len() };
    let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
        pRootSignature: ManuallyDrop::new(Some(signature.clone())),
        VS: code(corner),
        PS: code(texel),
        SampleMask: u32::MAX,
        RasterizerState: D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE, ..Default::default() },
        PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
        NumRenderTargets: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        ..Default::default()
    };
    desc.RTVFormats[0] = format;
    let blend = &mut desc.BlendState.RenderTarget[0];
    blend.RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
    if laid {
        // (Its colours are multiplied by how much it covers.)
        blend.BlendEnable = true.into();
        (blend.SrcBlend, blend.DestBlend, blend.BlendOp) = (D3D12_BLEND_ONE, D3D12_BLEND_INV_SRC_ALPHA, D3D12_BLEND_OP_ADD);
        (blend.SrcBlendAlpha, blend.DestBlendAlpha, blend.BlendOpAlpha) = (D3D12_BLEND_ZERO, D3D12_BLEND_ONE, D3D12_BLEND_OP_ADD);
    }
    // SAFETY: a description that lives for the call, with programs of ours.
    let made = unsafe { device.CreateGraphicsPipelineState::<ID3D12PipelineState>(&desc) };
    // SAFETY: the reference it took above, once.
    unsafe { ManuallyDrop::drop(&mut desc.pRootSignature) };
    made.map_err(err("the present's pipeline"))
}

impl Pass {
    fn new(device: &ID3D12Device) -> Result<Pass, String> {
        // SAFETY: a plain creation.
        unsafe {
            let heap = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 2 * PASS_PAIRS as u32,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                ..Default::default()
            };
            let grade = grades_picture();
            let crisp = !grade && ui_crisp();
            Ok(Pass {
                signature: signature(device, if grade { 23 } else { 19 }, D3D12_SHADER_VISIBILITY_PIXEL)?,
                views: device.CreateDescriptorHeap(&heap).map_err(err("views for the present"))?,
                made: Vec::new(),
                moved: None,
                wanted: Wanted::now,
                sharp: 0.0,
                sharper: Vec::new(),
                deband_made: Vec::new(),
                black: !grade && !crisp && keeps_black(),
                grade,
                crisp,
                deband: debands(),
                skip_dither: false,
            })
        }
    }

    fn pipeline(&mut self, device: &ID3D12Device, format: DXGI_FORMAT, pane: bool) -> Result<ID3D12PipelineState, String> {
        if let Some((_, p)) = self.made.iter().find(|(of, _)| *of == (format, pane)) {
            return Ok(p.clone());
        }
        let texel = if self.grade { TEXEL_GRADE } else if self.crisp { TEXEL_CRISP } else if self.black { TEXEL_BLACK } else { TEXEL };
        let made = pipeline(device, &self.signature, format, CORNER, if pane { PANE } else { texel }, pane)?;
        self.made.push(((format, pane), made.clone()));
        Ok(made)
    }

    /// As [`Self::pipeline`] for the pictures, with [`SHARP`].
    fn sharper(&mut self, device: &ID3D12Device, format: DXGI_FORMAT) -> Result<ID3D12PipelineState, String> {
        if let Some((_, p)) = self.sharper.iter().find(|(of, _)| *of == format) {
            return Ok(p.clone());
        }
        let sharp_ps = if self.grade { SHARP_GRADE } else if self.crisp { SHARP_CRISP } else if self.black { SHARP_BLACK } else { SHARP };
        let made = pipeline(device, &self.signature, format, CORNER, sharp_ps, false)?;
        self.sharper.push((format, made.clone()));
        Ok(made)
    }

    /// As [`Self::pipeline`] / [`Self::sharper`] for `DEBAND=1` (ordinary `sharp == false`, sharpened `sharp == true`).
    fn deband_pipeline(&mut self, device: &ID3D12Device, format: DXGI_FORMAT, sharp: bool) -> Result<ID3D12PipelineState, String> {
        if let Some((_, p)) = self.deband_made.iter().find(|(of, _)| *of == (format, sharp)) {
            return Ok(p.clone());
        }
        let ps = if sharp { SHARP_DEBAND } else { TEXEL_DEBAND };
        let made = pipeline(device, &self.signature, format, CORNER, ps, false)?;
        self.deband_made.push(((format, sharp), made.clone()));
        Ok(made)
    }

    /// Lays a panel over what [`Self::draw`] has drawn; its texels are at `sheet` for the card. `white`: as [`Laid::white`].
    ///
    /// # Safety
    /// The list [`Self::draw`] was called with last, still open; the sheet lives until it has run.
    unsafe fn lay(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList7,
        format: DXGI_FORMAT,
        pane: &Pane,
        sheet: u64,
        white: f32,
    ) -> Result<(), String> {
        let pipeline = self.pipeline(device, format, true)?;
        let ([x, y], [width, height]) = (pane.at, pane.size);
        let constants = [x, y, width, height, white.to_bits()];
        let room = RECT { left: x as i32, top: y as i32, right: (x + width) as i32, bottom: (y + height) as i32 };
        // SAFETY: the caller's.
        unsafe {
            list.SetPipelineState(&pipeline);
            list.SetGraphicsRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
            list.SetGraphicsRootShaderResourceView(1, sheet);
            list.RSSetScissorRects(&[room]);
            list.DrawInstanced(3, 1, 0, 0);
        }
        Ok(())
    }

    /// Draws it, a picture of the size `picture`, into `target`, a buffer as `canvas` says and of `format`. `n`: the list's place. `shown`: the window shows
    /// this one (what is only for Streamline says nothing of where the interface is).
    ///
    /// # Safety
    /// An open list; the pictures lie as the renderer leaves them (`layouts.rs`), and live until it has run.
    #[allow(clippy::too_many_arguments)]
    unsafe fn draw(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList7,
        n: u32,
        target: D3D12_CPU_DESCRIPTOR_HANDLE,
        canvas: Canvas,
        picture: [u32; 2],
        format: DXGI_FORMAT,
        laid: &Laid,
        shown: bool,
    ) -> Result<(), String> {
        const COVERED: u32 = 1;
        const UNDER_IS_PLAIN: u32 = 2;
        const OVER_IS_PLAIN: u32 = 4;
        const TEN_BITS: u32 = 8;
        let skip_dither = std::mem::take(&mut self.skip_dither);
        let mut sharp = std::mem::take(&mut self.sharp);
        let use_deband = self.deband
            && !skip_dither
            && !self.grade
            && !self.crisp
            && !self.black
            && laid.moved.is_none()
            && deband_format(format);
        let mut pipeline = if use_deband {
            self.deband_pipeline(device, format, false)?
        } else {
            self.pipeline(device, format, false)?
        };
        if sharp > 0.0 {
            let sharper = if use_deband {
                self.deband_pipeline(device, format, true)
            } else {
                self.sharper(device, format)
            };
            match sharper {
                Ok(sharper) => pipeline = sharper,
                Err(why) => {
                    // (The frame is shown all the same.)
                    sharpen::last::breaks(&why);
                    sharp = 0.0;
                }
            }
        }
        let moved = match laid.moved {
            None => None,
            Some(_) => {
                if self.moved.is_none() {
                    self.moved = Some(MovedPass::new(device, self.grade)?);
                }
                let (black, grade, crisp) = (self.black, self.grade, self.crisp);
                self.moved.as_mut().map(|pass| pass.pipelines(device, format, black, grade, crisp)).transpose()?
            }
        };
        let slot = 2 * (n % PASS_PAIRS as u32);
        // SAFETY: the caller's; the slots are this list's alone.
        unsafe {
            let first = self.views.GetCPUDescriptorHandleForHeapStart().ptr;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            for (i, part) in [Some(&laid.under), laid.over.as_ref()].into_iter().enumerate() {
                let Some(part) = part else { continue };
                let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: part.format,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
                };
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: first + step * (slot as usize + i) };
                device.CreateShaderResourceView(part.texture, Some(&desc), at);
            }
            let bright = laid.white > 0.0;
            let mut what = 0;
            if bright && !laid.under.bright {
                what |= UNDER_IS_PLAIN;
            }
            if let Some(over) = &laid.over {
                what |= COVERED | if bright && !over.bright { OVER_IS_PLAIN } else { 0 };
            }
            if use_deband && format == DXGI_FORMAT_R10G10B10A2_UNORM {
                what |= TEN_BITS;
            }
            let wanted = (self.wanted)();
            let size = canvas.picture;
            let own = laid.over.as_ref().map_or(size, |over| {
                let desc = over.texture.GetDesc();
                [desc.Width as u32, desc.Height]
            });
            let places = wanted.places(size, own);
            if shown && laid.over.is_some() && crate::engine::budget::wide() {
                static FIRST_OVERLAY: std::sync::Once = std::sync::Once::new();
                FIRST_OVERLAY.call_once(|| {
                    tracing::info!("Ultrawide: actual output {}x{} interface {}x{} fit={}", size[0], size[1], own[0], own[1], places[0]);
                });
            }
            if shown {
                xiaohu_native_input::interface_at(canvas.interface(places[0]));
            }
            let [fit, radar, edge] = places.map(f32::to_bits);
            let [left, top] = canvas.at.map(|n| (n as f32).to_bits());
            // (Only beside an interface there is something to make black.)
            let beside = if places[0] < 1.0 && laid.over.is_some() { canvas::beside() } else { 0.0 };
            let by = picture[0] as f32 / size[0] as f32;
            let [width, height] = size.map(|n| (n as f32).to_bits());
            let [red, green, blue] = wanted.tint(bright).map(f32::to_bits);
            // (What the engine made for a screen in HDR, on one that is not any more. All else is as bright as `white` already.)
            let times = wanted.times() * if bright && laid.under.bright { hdr::times() } else { 1.0 };
            let lift = if laid.white > 0.0 && !super::laid::lift_in_hdr() { 0.0f32 } else { wanted.lift }.to_bits();
            let grade_words = super::laid::grade().map(f32::to_bits);
            #[rustfmt::skip]
            let constants = [
                slot, slot + 1, what, laid.white.to_bits(),
                width, height, times.to_bits(), fit,
                radar, edge, left, top,
                by.to_bits(), beside.to_bits(), lift, sharp.to_bits(),
                red, green, blue,
            ];
            let mut graded_constants = [0u32; 23];
            graded_constants[..19].copy_from_slice(&constants);
            graded_constants[19..].copy_from_slice(&grade_words);
            list.SetDescriptorHeaps(&[Some(self.views.clone())]);
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            let whole = D3D12_VIEWPORT { Width: canvas.size[0] as f32, Height: canvas.size[1] as f32, MaxDepth: 1.0, ..Default::default() };
            list.RSSetViewports(&[whole]);
            list.RSSetScissorRects(&[RECT { right: canvas.size[0] as i32, bottom: canvas.size[1] as i32, ..Default::default() }]);
            list.OMSetRenderTargets(1, Some(&target), false, None);
            if let (Some((pass, both)), Some(moved)) = (self.moved.as_ref().zip(moved), laid.moved) {
                pass.draw(list, &both, &constants, self.grade.then_some(grade_words), own, canvas, moved);
                // (Panels are placed by the whole buffer.)
                list.RSSetViewports(&[whole]);
            }
            list.SetGraphicsRootSignature(&self.signature);
            if self.grade {
                list.SetGraphicsRoot32BitConstants(0, graded_constants.len() as u32, graded_constants.as_ptr().cast(), 0);
            } else {
                list.SetGraphicsRoot32BitConstants(0, constants.len() as u32, constants.as_ptr().cast(), 0);
            }
            if laid.moved.is_none() {
                list.SetPipelineState(&pipeline);
                list.DrawInstanced(3, 1, 0, 0);
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Pictures of the window for the test scenes
// ---------------------------------------------------------------------------

/// `XIAOHU_NATIVE_PC_CAPTURE_ASYNC=1` (off by default): wait for screenshot readbacks, convert to RGB and encode PNG off the present thread.
fn capture_async() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_CAPTURE_ASYNC"))
}

/// At most this many readbacks wait or encode off the present thread at once; excess bursts fall back to synchronous settle.
const MAX_ASYNC_SHOTS: usize = 2;
static ASYNC_SHOTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct AsyncShotSlot;

impl AsyncShotSlot {
    fn try_take() -> Option<Self> {
        use std::sync::atomic::Ordering::{AcqRel, Acquire};
        let mut cur = ASYNC_SHOTS.load(Acquire);
        while cur < MAX_ASYNC_SHOTS {
            match ASYNC_SHOTS.compare_exchange_weak(cur, cur + 1, AcqRel, Acquire) {
                Ok(_) => return Some(Self),
                Err(next) => cur = next,
            }
        }
        None
    }
}

impl Drop for AsyncShotSlot {
    fn drop(&mut self) {
        ASYNC_SHOTS.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Waits for `fence` to reach `n` on a worker thread, failing if the device is gone or `longest` elapses.
fn wait_fence(fence: &ID3D12Fence, n: u64, longest: Duration) -> Result<(), String> {
    // SAFETY: a live fence and an event of this call's own.
    unsafe {
        let mut done = fence.GetCompletedValue();
        if done == u64::MAX {
            return Err("the card's device is gone".into());
        }
        if done >= n {
            return Ok(());
        }
        let event = CreateEventW(None, false, false, None).map_err(err("an event for a picture of the window"))?;
        let asked = fence.SetEventOnCompletion(n, event).map_err(err("a picture of the window"));
        if asked.is_ok() {
            let _ = WaitForSingleObject(event, longest.as_millis() as u32);
        }
        let _ = CloseHandle(event);
        asked?;
        done = fence.GetCompletedValue();
        if done == u64::MAX {
            Err("the card's device is gone".into())
        } else if done >= n {
            Ok(())
        } else {
            Err(format!("the card has not come to a picture in {} s", longest.as_secs()))
        }
    }
}

/// Reads a completed readback buffer straight into packed RGB texels with one allocation.
fn mapped_rgb(from: &ID3D12Resource, size: [u32; 2], format: DXGI_FORMAT, pitch: usize, white: f32) -> Result<([u32; 2], Vec<u8>), String> {
    let mut p = std::ptr::null_mut();
    // SAFETY: the card is through with it (the caller waited); read within its size and unmapped before returning.
    let texels = unsafe {
        from.Map(0, None, Some(&mut p)).map_err(err("a picture of the window"))?;
        let rows = std::slice::from_raw_parts(p.cast::<u8>(), from.GetDesc().Width as usize);
        let texels = rgb_from_rows(size, format, pitch, white, rows);
        from.Unmap(0, None);
        texels
    };
    texels.map(|texels| (size, texels)).ok_or_else(|| format!("a picture of format {} is not written down", format.0))
}

/// Converts raw backbuffer rows directly into packed 8-bit RGB with a single pre-sized allocation.
fn rgb_from_rows(size: [u32; 2], format: DXGI_FORMAT, pitch: usize, white: f32, rows: &[u8]) -> Option<Vec<u8>> {
    if !matches!(format, DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_R10G10B10A2_UNORM) {
        return None;
    }
    let [width, height] = size.map(|n| n as usize);
    if width == 0 || height == 0 {
        return Some(Vec::new());
    }
    let row_bytes = width.checked_mul(4)?;
    if pitch < row_bytes {
        return None;
    }
    let mut out = Vec::with_capacity(width.checked_mul(height)?.checked_mul(3)?);
    match format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM => {
            let order = if format == DXGI_FORMAT_B8G8R8A8_UNORM { [2, 1, 0] } else { [0, 1, 2] };
            let mut seen = 0usize;
            for row in rows.chunks(pitch).take(height) {
                if row.len() < row_bytes {
                    return None;
                }
                seen += 1;
                for t in row[..row_bytes].chunks_exact(4) {
                    out.extend_from_slice(&[t[order[0]], t[order[1]], t[order[2]]]);
                }
            }
            (seen == height).then_some(out)
        }
        DXGI_FORMAT_R10G10B10A2_UNORM => {
            let top = brightest_rows(size, format, pitch, white, rows);
            let mut seen = 0usize;
            for row in rows.chunks(pitch).take(height) {
                if row.len() < row_bytes {
                    return None;
                }
                seen += 1;
                for w in row[..row_bytes].chunks_exact(4) {
                    let c = tenths(w);
                    let rgb = if white > 0.0 { dimmed(c, f64::from(white), top) } else { c }.map(|c| (c * 255.0).round() as u8);
                    out.extend_from_slice(&rgb);
                }
            }
            (seen == height).then_some(out)
        }
        _ => None,
    }
}

/// For whoever asked for one ([`pictures`]).
pub(super) struct Asked;

impl Shots for Asked {
    fn wants(&self, frame: u64) -> bool {
        pictures::wanted(frame)
    }

    fn bare(&self, frame: u64) -> bool {
        pictures::wanted_bare(frame)
    }

    fn take(&self, frame: u64, shot: Shot) {
        let [width, height] = shot.size.map(|n| n as usize);
        let order = if shot.format == DXGI_FORMAT_B8G8R8A8_UNORM { [2, 1, 0] } else { [0, 1, 2] };
        let texels = plain(&shot).map(|rows| {
            let rows = rows.chunks(shot.pitch).take(height).flat_map(|row| row[..4 * width].chunks_exact(4));
            rows.flat_map(|t| order.map(|c| t[c])).collect()
        });
        let why = || format!("a picture of format {} is not written down", shot.format.0);
        pictures::give(frame, texels.map(|texels| (shot.size, texels)).ok_or_else(why));
    }

    fn take_async(&self, frame: u64, pending: PendingShot) -> Option<PendingShot> {
        if !capture_async() {
            return Some(pending);
        }
        let Some(slot) = AsyncShotSlot::try_take() else {
            return Some(pending);
        };
        let paths = pictures::claim(frame);
        if paths.is_empty() {
            return None;
        }
        let fallback = paths.clone();
        let PendingShot { fence, until, bytes, size, format, pitch, white } = pending;
        let work = move || {
            let _slot = slot;
            let result = wait_fence(&fence, until, LONGEST).and_then(|()| mapped_rgb(&bytes, size, format, pitch, white));
            pictures::finish(paths, result);
        };
        if let Err(e) = std::thread::Builder::new().name("pc-picture".into()).spawn(work) {
            tracing::warn!("PC renderer: a picture of the window: {e}");
            pictures::finish(fallback, Err(e.to_string()));
        }
        None
    }

    fn fails(&self, frame: u64, why: String) {
        pictures::give(frame, Err(why));
    }
}

/// The picture with eight bits a colour, as an ordinary screen would show it.
fn plain(shot: &Shot) -> Option<Vec<u8>> {
    plain_up_to(shot, brightest(shot))
}

/// How bright a picture for a screen in HDR gets, as so many times white, leaving out the few brightest places (the sun, sparks). 1: not above white.
fn brightest(shot: &Shot) -> f64 {
    brightest_rows(shot.size, shot.format, shot.pitch, shot.white, &shot.rows)
}

fn brightest_rows(size: [u32; 2], format: DXGI_FORMAT, pitch: usize, white: f32, rows: &[u8]) -> f64 {
    // (Of every 17th texel. More than this much has to share what is left below white with everything else.)
    const MOST: f64 = 6.0;
    if white <= 0.0 || format != DXGI_FORMAT_R10G10B10A2_UNORM || pitch == 0 {
        return 1.0;
    }
    let row = 4 * size[0] as usize;
    if pitch < row {
        return 1.0;
    }
    let texels = rows.chunks(pitch).take(size[1] as usize).filter(|r| r.len() >= row).flat_map(|r| r[..row].chunks_exact(4));
    let mut all: Vec<f64> = texels.step_by(17).map(|w| most(light(tenths(w), f64::from(white)))).collect();
    if all.is_empty() {
        return 1.0;
    }
    let at = (all.len() - 1) * 995 / 1000;
    all.select_nth_unstable_by(at, f64::total_cmp).1.clamp(1.0, MOST)
}

/// A texel of ten bits a colour, each from 0 to 1.
fn tenths(w: &[u8]) -> [f64; 3] {
    let w = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
    [w & 1023, w >> 10 & 1023, w >> 20 & 1023].map(|c| f64::from(c) / 1023.0)
}

fn most(c: [f64; 3]) -> f64 {
    c.into_iter().fold(0.0, f64::max)
}

/// As [`plain`]; `top`: so many times white is what comes out as white ([`dimmed`]).
fn plain_up_to(shot: &Shot, top: f64) -> Option<Vec<u8>> {
    match shot.format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM => Some(shot.rows.clone()),
        DXGI_FORMAT_R10G10B10A2_UNORM => {
            let word = |w: &[u8]| {
                let c = tenths(w);
                let [r, g, b] = if shot.white > 0.0 { dimmed(c, f64::from(shot.white), top) } else { c }.map(|c| (c * 255.0).round() as u8);
                [r, g, b, 255]
            };
            Some(shot.rows.chunks_exact(4).flat_map(word).collect())
        }
        _ => None,
    }
}

/// A colour for a screen in HDR as an ordinary one shows it, where white is `white` nits. What is brighter than that has no place there: for a picture
/// that gets `top` times as bright, all above half of white moves closer together, so that sky and water by day are not one white. The three colours
/// go together, or bright ones would change theirs. With a `top` of 1 all is as it was, and what is brighter is white.
fn dimmed(c: [f64; 3], white: f64, top: f64) -> [f64; 3] {
    const FROM: f64 = 0.5;
    let c = light(c, white);
    let bright = most(c);
    let less = if bright > FROM && top > 1.0 { (bright / FROM).powf(FROM.recip().ln() / (top / FROM).ln() - 1.0) } else { 1.0 };
    c.map(|c| (c * less).clamp(0.0, 1.0).powf(1.0 / 2.2))
}

/// How much light a colour for a screen in HDR is, as so many times white (`white` nits), in the colours of an ordinary one. (Those it has not are below 0.)
fn light(c: [f64; 3], white: f64) -> [f64; 3] {
    let nits = c.map(|c| {
        let p = c.powf(1.0 / 78.84375);
        10000.0 * ((p - 0.8359375).max(0.0) / (18.8515625 - 18.6875 * p)).powf(1.0 / 0.1593017578125)
    });
    // BT.2020 to BT.709.
    const NARROW: [[f64; 3]; 3] = [[1.6604910, -0.5876411, -0.0728499], [-0.1245505, 1.1328999, -0.0083494], [-0.0181508, -0.1005789, 1.1187297]];
    NARROW.map(|row| row.iter().zip(nits).map(|(m, n)| m * n).sum::<f64>() / white)
}

#[cfg(test)]
#[path = "screen_tests.rs"]
mod tests;
