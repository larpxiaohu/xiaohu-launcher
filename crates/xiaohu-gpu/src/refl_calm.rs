//! A longer, steadier history for the title's ray-traced reflections, laid
//! over its own denoiser's result (`XIAOHU_REFL_CALM`, `strong` on NVIDIA and AMD cards).
//!
//! The title traces about one glossy pixel in eight and one glass pixel in
//! sixteen a frame, at half size, and resolves them over time
//! (`CS_TemporalResolve2_Opaque_FrameStatistics`, `71883e40620a567a`, and
//! `CS_TemporalResolve1_Alpha`, `34992f2b65a789a5`). Both hold the history
//! to the mean and spread of the samples around the pixel, weighed by
//! `1 / (1 + 5 d^2)`: where the pixel's own sample was traced it is nearly
//! all of that mean, the history falls outside it and is dropped to a
//! quarter, and the pixel jumps to one noisy sample, held until the next.
//! With a still camera the reflection crawls: the reflected windows on a
//! wooden floor, car windows and paint (seen since 12 Dec 2026). The
//! title's own TAA averages some of it away; DLSS keeps it as detail.
//!
//! Here each image is blended into a history of ours that is not dropped by
//! one sample ([`Target`]: the opaque surfaces' after the title's last
//! filter of it, the glass's after its resolve). What keeps it from
//! smearing:
//! - it is read where the title's motion vector says the surface was, and
//!   only from pixels of the same surface (depth); between them by
//!   Catmull-Rom, so it is not blurred again every frame;
//! - any motion shortens it at once: from a few pixels a frame on it is the
//!   last frame or two. (Following the mirrored image instead of the
//!   surface, by the reflected ray's length and the surface's bulge, was
//!   tried on recorded frames: seams and leaves came out less sharp.)
//! - around each pixel the mean of the title's image is held against the
//!   mean of the history, over a window that spans several of the blotches
//!   the noise makes: what they differ by more than chance is a change of
//!   what is reflected, and the history is moved along by it at once;
//! - it is held to the spread of the title's image in that window;
//! - it is shorter on mirrors (glass, polished paint), whose image has
//!   edges that move, and longer on rough surfaces, whose image is a broad
//!   glow and the noisiest.
//!
//! A lone dot in the title's image (one sample, held until the next) is
//! first held to the range of the pixels around it.
//!
//! The result goes into the title's image, where the composite reads it.
//! The title's image as it was is kept aside and put back just ahead of the
//! title's next resolve ([`restore`]), which has it as its history: given
//! ours, the resolve keeps it for good, and as it reads its history a pixel
//! off on curved surfaces, what is mirrored there runs (22 Dec 2026: palms
//! in a windscreen smeared into streaks).
//!
//! Three dispatches a target over the picture at the render size, in the
//! title's own descriptor heap; histories of 12 bytes a pixel (16 for the
//! opaque surfaces of `strong`), two a target, and 4 for the title's image,
//! made at the first use and let go when the switch goes off.
//!
//! There are two sets of the passes, with the same pictures and the same
//! histories, so that either goes on where the other stopped ([`Set`]). The
//! quick one (`XIAOHU_REFL_CALM_FAST`, the default, 23 Dec 2026) keeps the
//! title's image aside first and then writes into it from the main pass
//! itself, shares one surround between 16 x 16 pixels, reads four pixels at
//! a time and what it needs of the history side by side, and does next to
//! nothing where there is no surface.
//!
//! `strong` ([`Mode::Strong`], 22 Dec 2026) is for rough surfaces: on a
//! wooden floor few rays find a bright window, and the glow's noise comes in
//! blotches wider than `on`'s window that last for many frames, so its
//! tests go along with them; and any motion of the camera cut the history
//! short. It keeps 120 frames there, reads them where the glow was (which
//! slides over the floor as the camera's place changes), and gives them up
//! only for a change that lasts ([`Rays`], `strong` in the shader). Glass
//! and polished paint stay as short as under `on`.
//!
//! With ray tracing off the title's programs run all the same: a ray that
//! finds nothing on the screen gets the sky's light (`CS_RayMiss`), or the
//! layer's stand-in for it, and goes through the same filters and resolves. On
//! dark paint a few such rays among dark ones are bright specks. The passes
//! hold those too, but are off there unless `XIAOHU_REFL_CALM_RT_OFF=1` asks
//! for them ([`without_rays`]).
//!
//! The pipelines are made on a thread of their own when the switch is first
//! turned on; until they are there the title's images stay as they are.

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, s};

use crate::host::{HostList, host};

/// The title's image a pass runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Target {
    /// Floors, paint, walls: after `CS_Refl_PostFilter_B`, the last pass
    /// that writes the opaque surfaces' reflections.
    Opaque = 0,
    /// Windows: after `CS_TemporalResolve1_Alpha`.
    Glass = 1,
}

impl Target {
    /// The image, packed as R9G9B9E5 in 32 bits: table and dword of the
    /// program's unordered access view.
    pub(crate) fn image(self) -> (u8, u32) {
        match self {
            Target::Opaque => (1, 48),
            Target::Glass => (1, 152),
        }
    }

    /// The surface's depth in the title's table of the frame's targets, and
    /// the channel it is in: the scene's, or the glass's own.
    pub(crate) fn depth(self) -> ((u8, u32), u32) {
        match self {
            Target::Opaque => ((0, 752), 0),
            Target::Glass => ((0, 936), 1),
        }
    }

    fn zone(self) -> &'static str {
        match self {
            Target::Opaque => "layer: calmer reflections",
            Target::Glass => "layer: calmer reflections on glass",
        }
    }
}

/// The motion vectors in the same table: pixels of the render size, from
/// this frame to the last.
pub(crate) const VECTORS: (u8, u32) = (0, 528);
/// The surface's normal and roughness (w) in the opaque resolve's table.
pub(crate) const SURFACES: (u8, u32) = (1, 88);

/// What the dispatch of a program that has just been recorded is to us.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum After {
    /// The opaque surfaces' resolve: its tables hold the roughness the pass
    /// at the end of the chain needs ([`note`]).
    OpaqueResolve,
    /// A target's image is finished.
    Finished(Target),
}

/// The part of a program's dispatch in this, if any.
pub(crate) fn part(hash: &str) -> Option<After> {
    match hash {
        "71883e40620a567a" => Some(After::OpaqueResolve),
        "6fad2980c2774c90" => Some(After::Finished(Target::Opaque)),
        "34992f2b65a789a5" => Some(After::Finished(Target::Glass)),
        _ => None,
    }
}

/// The target whose image a resolve reads as its history, by its program,
/// and where (table and dword of the shader resource view).
pub(crate) fn history_of(hash: &str) -> Option<(Target, (u8, u32))> {
    match hash {
        "71883e40620a567a" => Some((Target::Opaque, (1, 64))),
        "34992f2b65a789a5" => Some((Target::Glass, (1, 72))),
        _ => None,
    }
}

/// The reflected rays' lengths in the opaque resolve's table: an image of
/// the render size, of which they fill the upper left quarter (the title
/// traces them at half size). Zero where nothing was traced: only surfaces
/// smoother than about 0.4 get rays.
pub(crate) const HITS: (u8, u32) = (1, 16);
/// The opaque resolve's view of the camera's constants: the title's
/// matrices of this frame and the last ([`Camera::of`]).
pub(crate) const CAMERA: (u8, u32) = (1, 152);
/// Bytes of the camera's constants.
pub(crate) const CAMERA_BYTES: usize = 480;

/// What takes a pixel and a distance to where the last frame's camera saw
/// that point, as the shader has it.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub(crate) struct Camera {
    /// Distance along the view = x / (depth + y).
    linear_z: [f32; 2],
    /// The view ray of a pixel in the last frame's clip space (x, y, w), by
    /// 1, ndc x and ndc y; in w the way between the two cameras.
    rows: [[f32; 4]; 3],
    /// The view ray's own x and y at distance 1: ndc * xy + zw.
    lens: [f32; 4],
}

impl Camera {
    const NONE: Camera = Camera { linear_z: [1.0, 0.0], rows: [[0.0; 4]; 3], lens: [0.0; 4] };

    /// From the title's constants: row vectors, the world relative to this
    /// frame's camera. The projection at byte 64, the inverse view at 128,
    /// the last frame's view and projection in one at 416 (with this
    /// frame's jitter). None if they are not a perspective camera's.
    pub(crate) fn of(bytes: &[u8; CAMERA_BYTES]) -> Option<Camera> {
        let word = |at: usize| f32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"));
        let matrix = |at: usize| -> [[f32; 4]; 4] {
            std::array::from_fn(|i| std::array::from_fn(|j| word(at + 16 * i + 4 * j)))
        };
        let (p, inverse, last) = (matrix(64), matrix(128), matrix(416));
        if p[2][3] != -1.0 || p[3][3] != 0.0 || p[0][0] <= 0.0 || p[1][1] <= 0.0 || p[3][2] <= 0.0 {
            return None;
        }
        // A view axis of this frame in the last frame's clip space: x, y, w.
        let axis = |a: usize| -> [f32; 3] {
            [0, 1, 3].map(|c| (0..3).map(|k| inverse[a][k] * last[k][c]).sum())
        };
        let (right, up, back) = (axis(0), axis(1), axis(2));
        let way = [last[3][0], last[3][1], last[3][3]];
        let lens = [1.0 / p[0][0], 1.0 / p[1][1], p[2][0] / p[0][0], p[2][1] / p[1][1]];
        let row = |f: &dyn Fn(usize) -> f32, w: f32| [f(0), f(1), f(2), w];
        let camera = Camera {
            linear_z: [p[3][2], p[2][2]],
            rows: [
                row(&|c| lens[2] * right[c] + lens[3] * up[c] - back[c], way[0]),
                row(&|c| lens[0] * right[c], way[1]),
                row(&|c| lens[1] * up[c], way[2]),
            ],
            lens,
        };
        let finite = camera.rows.iter().flatten().chain(&camera.lens).chain(&camera.linear_z).all(|v| v.is_finite());
        finite.then_some(camera)
    }

    /// All of it in a row, for the recorder ([`crate::refl_record`]).
    pub(crate) fn numbers(&self) -> Vec<f32> {
        self.linear_z.iter().chain(self.rows.iter().flatten()).chain(&self.lens).copied().collect()
    }
}

/// What the opaque resolve's tables tell of its rays: handles in the
/// title's heap, good while the list that made them is recorded and runs.
#[derive(Clone, Copy, Default)]
pub(crate) struct Rays {
    /// The surface's normal, and its roughness in w.
    pub(crate) surfaces: Option<D3D12_GPU_DESCRIPTOR_HANDLE>,
    /// That texture's size, pixels.
    pub(crate) surfaces_size: [u32; 2],
    /// The rays' lengths and the camera (`strong` follows the glow by them).
    pub(crate) lengths: Option<(D3D12_GPU_DESCRIPTOR_HANDLE, Camera)>,
}

/// What the shaders are told of `rays` (their `known`).
pub(crate) fn known(rays: &Rays) -> u32 {
    (if rays.surfaces.is_some() { KNOWN_ROUGHNESS } else { 0 }) | (if rays.lengths.is_some() { KNOWN_CAMERA } else { 0 })
}

/// The opaque resolve's, for the pass at the end of its chain on the same
/// list (by the recording's number).
static NOTED: Mutex<Option<(u64, Rays)>> = Mutex::new(None);

pub(crate) fn note(list: u64, rays: Rays) {
    *NOTED.lock().unwrap_or_else(|e| e.into_inner()) = Some((list, rays));
}

pub(crate) fn noted(list: u64) -> Rays {
    let noted = NOTED.lock().unwrap_or_else(|e| e.into_inner()).take();
    if noted.as_ref().is_some_and(|(of, _)| *of != list) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                "calmer reflections: the title's resolve and the end of its chain are on different lists, so the pass does without the surfaces' roughness (said once)"
            );
        });
    }
    noted.filter(|(of, _)| *of == list).map(|(_, rays)| rays).unwrap_or_default()
}

/// What the settings ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    /// The title's reflections as they are.
    Off = 0,
    On = 1,
    Strong = 3,
}

/// Diagnostics: the passes run and keep their history, the title's image
/// stays (to time them).
const WATCH: u8 = 2;

impl Mode {
    pub const DEFAULT: Mode = Mode::Strong;

    /// The mode of a setting's value (0 off, 1 on, 2 strong); unset and any
    /// other number: the default.
    pub fn of_value(value: Option<f64>) -> Mode {
        match value {
            Some(0.0) => Mode::Off,
            Some(1.0) => Mode::On,
            Some(2.0) => Mode::Strong,
            _ => Mode::DEFAULT,
        }
    }

    /// Its name, as the settings write it.
    pub fn name(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::On => "on",
            Mode::Strong => "strong",
        }
    }
}

/// The mode asked for; diagnostics also ask [`WATCH`], and numbers past
/// `strong`'s for trials of its shader.
static MODE: AtomicU8 = AtomicU8::new(AUTO);

/// Nobody asked: [`default_mode`] once the card is known.
const AUTO: u8 = u8::MAX;

/// What runs where nobody asked: [`Mode::DEFAULT`] on NVIDIA and AMD cards;
/// elsewhere the title's reflections stay as they are.
fn default_mode() -> Mode {
    default_on(crate::intelgen::rules_vendor(crate::device::adapter_vendor_id()))
}

/// The default on a card of `vendor` (its PCI number; 0 not known yet).
fn default_on(vendor: u32) -> Mode {
    if matches!(vendor, 0x10DE | 0x1002) { Mode::DEFAULT } else { Mode::Off }
}

/// The title traces its water's reflections on the full grid from now on
/// (`XIAOHU_REFL_FULL_GRID`): their dispatches may ask for more groups than the
/// host runs in one and are split then (`crate::indirect`).
pub fn water_on_the_full_grid() {
    crate::indirect::water_on_the_full_grid();
}

/// Asks for a setting's value (0 off, 1 on, 2 strong), None for the default.
pub fn ask_value(value: Option<f64>) {
    ask_number(value.map_or(AUTO, |v| Mode::of_value(Some(v)) as u8));
}

/// Asks for `mode`, taken at the next dispatch. Off also lets the histories
/// go (the lists still running keep theirs).
pub fn ask(mode: Mode) {
    ask_number(mode as u8);
}

pub(crate) fn ask_number(mode: u8) {
    if MODE.swap(mode, Relaxed) == mode {
        return;
    }
    tracing::info!(
        mode,
        ray_tracing = xiaohu_shader::emit::hw_rt(),
        without_ray_tracing = without_rays(),
        "calmer ray-traced reflections (XIAOHU_REFL_CALM): 0 off, 1 on, 3 strong, 255 the card's default; off without ray tracing unless XIAOHU_REFL_CALM_RT_OFF=1"
    );
    let mut histories = HISTORIES.lock().unwrap_or_else(|e| e.into_inner());
    if mode == 0 {
        // A history whose picture is in the title's image goes once the
        // title's own is back in it ([`restore`]): its next resolve would
        // take ours for good.
        for slot in histories.iter_mut() {
            if slot.as_ref().is_some_and(|h| h.ours_in == 0 || !follows(h.frame, crate::frame::current())) {
                *slot = None;
            }
        }
    }
    LEAVING.store(mode == 0 && histories.iter().any(Option::is_some), Relaxed);
    drop(histories);
    if mode != 0 && on() && let Some(host) = crate::host::host_if_initialized() {
        make_ahead(&host.device);
    }
}

fn mode() -> u8 {
    match MODE.load(Relaxed) {
        AUTO => default_mode() as u8,
        asked => asked,
    }
}

/// The number of the mode asked for, for the recorder.
pub(crate) fn asked() -> u8 {
    mode()
}

/// `XIAOHU_REFL_CALM_RT_OFF=1` (or `VICTORY_REFL_CALM_RT_OFF=1`, default OFF):
/// the passes run with ray tracing off as well. The images' formats, sizes and
/// places are the same there; the lengths of rays that found nothing are the
/// title's 10,000 m.
fn without_rays() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::on_either("XIAOHU_REFL_CALM_RT_OFF", "VICTORY_REFL_CALM_RT_OFF");
        tracing::info!(on, "calmer reflections with ray tracing off (XIAOHU_REFL_CALM_RT_OFF)");
        on
    })
}

/// Whether the title's reflections as they are now (`rays`: ray-traced) are
/// ones the passes may run on.
#[inline]
fn fit(rays: bool, without_rays: impl FnOnce() -> bool) -> bool {
    rays || without_rays()
}

/// Whether the passes may run at all, whatever the mode; the recorder
/// ([`crate::refl_record`]) goes by it too.
#[inline]
pub(crate) fn may_run() -> bool {
    fit(xiaohu_shader::emit::hw_rt(), without_rays)
}

/// Whether the passes run. (Without ray tracing the title's images hold the
/// screen's and the layer's stand-ins, not rays: only if asked for.)
#[inline]
pub(crate) fn on() -> bool {
    mode() != 0 && may_run()
}

/// Switched off with a picture of ours still in an image of the title's.
static LEAVING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a resolve may have to have the title's image put back
/// ([`holds_ours`]): while the passes run, and for a frame after.
#[inline]
pub(crate) fn puts_back() -> bool {
    on() || LEAVING.load(Relaxed)
}

/// Whether `mode` runs `strong` on `target`.
fn is_strong(mode: u8, target: Target) -> bool {
    mode >= Mode::Strong as u8 && target == Target::Opaque
}

/// For the settings menu: what it does, or why nothing.
pub fn status() -> String {
    let text = |key| xiaohu_core::i18n::text(key).to_owned();
    match mode() {
        0 => text("status.refl_calm_off"),
        _ if !on() => text("status.refl_calm_no_rt"),
        _ if ready().is_some() => text("status.refl_calm_running"),
        _ if READY[Set::Plain as usize].get().is_some() => text("status.refl_calm_failed"),
        _ => text("status.refl_calm_making"),
    }
}

const SHADER: &str = include_str!("refl_calm.hlsl");

const COLOUR: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;
const META: DXGI_FORMAT = DXGI_FORMAT_R32_UINT;
const PACKED: DXGI_FORMAT = DXGI_FORMAT_R32_UINT;

/// Which set of the passes (the shader's `QUICK`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
enum Set {
    Plain = 0,
    Quick = 1,
}

impl Set {
    fn source(self, source: &str) -> std::borrow::Cow<'_, str> {
        match self {
            Set::Plain => source.into(),
            Set::Quick => format!("#define QUICK 1\n{source}").into(),
        }
    }

    /// From the set's own root signature on in the shader's text, which has
    /// both (the quick one's first): for a compiler that leaves it out of
    /// the code.
    fn root_text(self, source: &str) -> &str {
        let at = match self {
            Set::Plain => source.rfind("#define RS "),
            Set::Quick => source.find("#define RS "),
        };
        &source[at.unwrap_or(0)..]
    }

    /// Pixels a side of the main pass's groups (the shader's `GROUP`).
    fn group(self) -> u32 {
        match self {
            Set::Plain => 8,
            Set::Quick => 16,
        }
    }
}

struct Pass {
    set: Set,
    root: ID3D12RootSignature,
    /// Makes the next history: for `on` and for `strong`. The quick set's
    /// also writes it into the title's image.
    calm: [ID3D12PipelineState; 2],
    /// The plain set's, behind it: keeps the title's image aside and writes
    /// the history into it, for `on` and for `strong`. The quick set's,
    /// ahead of it: keeps the title's image aside, one for both.
    copy: [ID3D12PipelineState; 2],
    /// Writes the title's image back.
    back: ID3D12PipelineState,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

/// The pipelines of each [`Set`], once made ([`make_ahead`]); None inside if
/// they could not be.
static READY: [OnceLock<Option<Pass>>; 2] = [const { OnceLock::new() }; 2];

/// The set asked for while the title runs ([`ask_quick`]); past 1: what
/// `XIAOHU_REFL_CALM_FAST` says.
static ASKED_QUICK: AtomicU8 = AtomicU8::new(AUTO);

/// Diagnostics (`crate::frameplan`): the quick set or the plain one from the
/// next dispatch on that finds it made.
#[cfg(feature = "diagnostics")]
pub(crate) fn ask_quick(quick: bool) {
    ASKED_QUICK.store(u8::from(quick), Relaxed);
}

/// The set asked for.
fn asked_set() -> Set {
    static ON: OnceLock<bool> = OnceLock::new();
    let quick = match ASKED_QUICK.load(Relaxed) {
        AUTO => crate::perf_flags::env_bool_alias(
            &ON,
            "XIAOHU_REFL_CALM_FAST",
            "VICTORY_REFL_CALM_FAST",
            "calmer reflections with less work, the same picture",
        ),
        asked => asked != 0,
    };
    if quick { Set::Quick } else { Set::Plain }
}

/// The set that runs: the one asked for, the other while that is not there.
fn ready() -> Option<&'static Pass> {
    let asked = asked_set() as usize;
    [asked, 1 - asked].into_iter().find_map(|set| READY[set].get()?.as_ref())
}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    if READY[asked_set() as usize].get().is_none_or(Option::is_none) {
        make_ahead(device);
    }
    ready()
}

/// The shader's source: in diagnostics builds a file's instead, if
/// `XIAOHU_REFL_CALM_SOURCE` names one, to tune it without a build.
fn source() -> std::borrow::Cow<'static, str> {
    #[cfg(feature = "diagnostics")]
    if let Some(path) = std::env::var_os("XIAOHU_REFL_CALM_SOURCE") {
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                tracing::info!(path = %path.display(), "calmer reflections: shader source from a file");
                return text.into();
            }
            Err(error) => tracing::warn!(%error, path = %path.display(), "calmer reflections: no such source; the built-in one"),
        }
    }
    SHADER.into()
}

fn make(device: &ID3D12Device, source: &str, set: Set) -> windows::core::Result<Pass> {
    let source = set.source(source);
    let compile = |entry| crate::host::compile(&source, entry, s!("cs_5_1"));
    let calm = compile(s!("calm"))?;
    let root = crate::root_sig_fallback::create_root_signature_or_text(device, &calm, set.root_text(&source))?;
    let pipeline = |code: &[u8], what: &str| {
        let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the description never releases.
            pRootSignature: unsafe { std::mem::transmute_copy(&root) },
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        };
        let _igc = crate::intelgen::igc_lock();
        // SAFETY: `root` and `code` live through the call.
        crate::host::own_pipeline(unsafe { device.CreateComputePipelineState(&desc) }, what)
    };
    let copy = match set {
        Set::Plain => [
            pipeline(&compile(s!("put"))?, "calmer reflections, put")?,
            pipeline(&compile(s!("put_strong"))?, "calmer reflections, put (strong)")?,
        ],
        Set::Quick => {
            let keep = pipeline(&compile(s!("keep"))?, "calmer reflections, the title's image kept")?;
            [keep.clone(), keep]
        }
    };
    Ok(Pass {
        set,
        calm: [
            pipeline(&calm, "calmer reflections (glass, or on)")?,
            pipeline(&compile(s!("strong"))?, "calmer reflections (strong)")?,
        ],
        copy,
        back: pipeline(&compile(s!("back"))?, "calmer reflections, the title's image put back")?,
        root,
    })
}

/// Makes the pipelines of the set asked for on a background thread, once:
/// the compiler takes a second or more, and the switch can be turned while
/// the title runs. The plain set if the quick one cannot be made.
fn make_ahead(device: &ID3D12Device) {
    use std::sync::atomic::AtomicBool;
    static STARTED: [AtomicBool; 2] = [const { AtomicBool::new(false) }; 2];
    let mut set = asked_set();
    if set == Set::Quick && READY[set as usize].get().is_some_and(Option::is_none) {
        set = Set::Plain;
    }
    if STARTED[set as usize].swap(true, Relaxed) {
        return;
    }
    struct Device(ID3D12Device);
    // SAFETY: D3D12 devices are free-threaded.
    unsafe impl Send for Device {}
    let device = Device(device.clone());
    let spawned = std::thread::Builder::new().name("xiaohu-refl-calm".into()).spawn(move || {
        let device = device;
        let start = std::time::Instant::now();
        let made = make(&device.0, &source(), set)
            .inspect_err(|error| tracing::warn!(%error, ?set, "calmer reflections: a set of the passes is unavailable"))
            .ok();
        tracing::info!(ms = start.elapsed().as_millis() as u64, made = made.is_some(), ?set, "calmer reflections: pipelines made");
        let _ = READY[set as usize].set(made);
    });
    if let Err(error) = spawned {
        tracing::warn!(%error, "calmer reflections: no thread to make them on; the title's stay as they are");
        let _ = READY[set as usize].set(None);
    }
}

/// Makes the pipelines ahead of their first use if the switch is on.
pub(crate) fn prewarm(device: &ID3D12Device) {
    if on() {
        make_ahead(device);
    }
}

/// A target's two histories, the colour and the depth with the frames held
/// (and for `strong` the noise), and the title's image as it made it. They
/// rest in the common layout, which holds a shader's reads; what a pass uses
/// through unordered access views is taken to that layout around it
/// ([`written`]): the common one does not hold it (D3D12's enhanced barriers;
/// NVIDIA cards do not mind, others may).
struct Textures {
    size: [u32; 2],
    colour: [ID3D12Resource; 2],
    meta: [ID3D12Resource; 2],
    noise: Option<[ID3D12Resource; 2]>,
    kept: ID3D12Resource,
}
// SAFETY: D3D12 objects are free-threaded; the fields are never changed.
unsafe impl Send for Textures {}
// SAFETY: as above.
unsafe impl Sync for Textures {}

impl Textures {
    fn make(device: &ID3D12Device, size: [u32; 2], strong: bool) -> windows::core::Result<Textures> {
        let make = |format| {
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(size[0]),
                Height: size[1],
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: plain creation of a texture.
            unsafe {
                device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)?;
            }
            let made = made.ok_or_else(windows::core::Error::empty)?;
            crate::hostmem::committed(crate::hostmem::Pool::Stabilise, &heap, &made);
            // (Read and written every frame, as a render target is.)
            crate::residency::set_resource(device, &made, crate::residency::Priority::Critical);
            Ok::<_, windows::core::Error>(made)
        };
        Ok(Textures {
            size,
            colour: [make(COLOUR)?, make(COLOUR)?],
            meta: [make(META)?, make(META)?],
            noise: if strong { Some([make(META)?, make(META)?]) } else { None },
            kept: make(PACKED)?,
        })
    }
}

/// The barriers that take `textures` of ours to unordered access and back.
fn written<const N: usize>(textures: [&ID3D12Resource; N]) -> [[crate::barriers::Texture; N]; 2] {
    let one = |t: &ID3D12Resource, at: usize| {
        let [there, back] =
            crate::barriers::around(t, [0; 6], crate::barriers::LAYOUT_COMMON, crate::barriers::ACCESS_UNORDERED_ACCESS);
        if at == 0 { there } else { back }
    };
    [textures.map(|t| one(t, 0)), textures.map(|t| one(t, 1))]
}

struct History {
    textures: Arc<Textures>,
    /// The one of the two the last pass wrote.
    written: usize,
    /// The frame of the last pass, and when it was (`crate::host::coarse_ms`).
    frame: u64,
    used_ms: u64,
    /// The host texture of the title's image that holds ours (0: none).
    ours_in: usize,
    /// The mode it was written in: another reads it otherwise.
    mode: u8,
}

static HISTORIES: Mutex<[Option<History>; 2]> = Mutex::new([const { None }; 2]);

/// Frames without a pass after which stale reflection histories are retired
/// ([`reclaim_idle`]): ~4 s at 60 fps, matching `stabilise::IDLE_FRAMES`. A
/// loading screen begins as many in 0.2 s, so the clock is asked as well
/// (`crate::over_loads`).
const IDLE_FRAMES: u64 = 240;

/// Whether a history held in `HISTORIES` can be retired as idle: no pass has
/// touched it for more than [`IDLE_FRAMES`], nor for `rest_ms` (`idle_ms`: how
/// long none has), and its `ours_in` is no longer live for [`restore`].
fn should_reclaim_idle(last_frame: u64, ours_in: usize, now: u64, idle_ms: u64, rest_ms: u64) -> bool {
    last_frame != u64::MAX
        && now.saturating_sub(last_frame) > IDLE_FRAMES
        && idle_ms >= rest_ms
        && (ours_in == 0 || !follows(last_frame, now))
}

/// Releases stale reflection histories (43–225 MiB at typical render sizes)
/// once no pass has run for [`IDLE_FRAMES`] and `crate::over_loads`'s rest
/// (menus, cutscenes; not a reload with room on the card).
/// Lists still in flight hold their `Arc<Textures>` via `list.hold`, and
/// resources are retired outside `HISTORIES` via `host::retire_references`.
pub(crate) fn reclaim_idle() {
    let now = crate::frame::current();
    let now_ms = crate::host::coarse_ms();
    // (Switched off: nothing takes them again soon.)
    let rest_ms = if mode() == 0 { 0 } else { crate::over_loads::rest_ms() };
    let Ok(mut histories) = HISTORIES.try_lock() else { return };
    let mut retired = Vec::new();
    for slot in histories.iter_mut() {
        let idle = slot.as_ref().is_some_and(|h| {
            should_reclaim_idle(h.frame, h.ours_in, now, now_ms.saturating_sub(h.used_ms), rest_ms)
        });
        if idle && let Some(h) = slot.take() {
            retired.push(h.textures);
        }
    }
    if !retired.is_empty() && mode() == 0 {
        LEAVING.store(histories.iter().any(Option::is_some), Relaxed);
    }
    drop(histories);
    if !retired.is_empty() {
        crate::host::retire(retired);
    }
}

/// The textures of a pass over an image of `size` recorded for `frame`, the
/// one of the two to read, and whether it holds the frame before.
/// `image`: the host texture of the title's image the pass will write.
fn turn(
    device: &ID3D12Device,
    target: Target,
    size: [u32; 2],
    frame: u64,
    image: usize,
    mode: u8,
) -> Option<(Arc<Textures>, usize, bool)> {
    let mut histories = HISTORIES.lock().unwrap_or_else(|e| e.into_inner());
    let slot = &mut histories[target as usize];
    // Another view of another size in the same frames: the first one keeps
    // the history (a new render size takes it a few frames later).
    if slot.as_ref().is_some_and(|h| h.textures.size != size && follows(h.frame, frame)) {
        return None;
    }
    let strong = is_strong(mode, target);
    if slot.as_ref().is_none_or(|h| h.textures.size != size || (strong && h.textures.noise.is_none())) {
        // (Its memory is short for a moment at most, as a save loads or the
        // resolution changes: tried again later, not given up for the run.)
        static FAILED: [crate::later::Later; 2] = [const { crate::later::Later::new() }; 2];
        let failed = &FAILED[target as usize];
        if failed.waits(frame) {
            return None;
        }
        // A history of another size holds nothing for this one, and no image
        // of the title's holds a picture of it ([`History::is_in`]): its
        // memory goes first, once the lists that use it have run.
        if slot.as_ref().is_some_and(|h| h.textures.size != size) {
            *slot = None;
        }
        let textures = Textures::make(device, size, strong)
            .inspect_err(|error| {
                if failed.failed(frame) {
                    tracing::warn!(%error, ?target, "calmer reflections: no memory for a history; the title's stay as they are until there is");
                }
            })
            .ok()?;
        failed.made();
        tracing::info!(?target, width = size[0], height = size[1], "calmer reflections: history made");
        *slot = Some(History { textures: Arc::new(textures), written: 0, frame: u64::MAX, used_ms: 0, ours_in: 0, mode });
    }
    let h = slot.as_mut()?;
    let read = h.written;
    let follows = follows(h.frame, frame) && is_strong(h.mode, target) == strong;
    h.mode = mode;
    h.written = 1 - read;
    h.frame = frame;
    h.used_ms = crate::host::coarse_ms();
    h.ours_in = image;
    Some((Arc::clone(&h.textures), read, follows))
}

/// Whether a history last written in `last` holds the frame before `now`.
/// (A list may be recorded a present ahead of the one that shows it, so
/// two frames' passes can carry the same number, or skip one.)
fn follows(last: u64, now: u64) -> bool {
    last != u64::MAX && now >= last && now - last <= 2
}

/// The shader's constants (`cbuffer Constants`), in its packing.
#[repr(C)]
#[derive(Clone, Copy)]
struct Constants {
    size: [u32; 2],
    follows: u32,
    channel: u32,
    known: u32,
    mode: u32,
    camera: Camera,
}
const CONSTANTS: u32 = (size_of::<Constants>() / 4) as u32;
const _: () = assert!(CONSTANTS == 24);
/// The shader's `known`.
const KNOWN_ROUGHNESS: u32 = 1;
const KNOWN_CAMERA: u32 = 2;

/// Slots of the title's heap a pass needs: the image, whose view the title
/// has in a format of its own, and the histories; the last for the quick
/// set alone.
pub(crate) const SLOTS: usize = 9;

/// The root parameters of the image and what comes after it.
const IMAGE: u32 = 5;
const KEPT: u32 = IMAGE + 5;

/// One of our pipelines, in groups of `group` pixels a side, over a picture
/// of `size`, and the wait behind it.
fn run(list: &HostList, pipeline: &ID3D12PipelineState, group: u32, size: [u32; 2]) {
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_compute(list);
    // SAFETY: an open list with our root signature and everything the
    // pipeline reads set.
    unsafe {
        list.list.SetPipelineState(pipeline);
        list.list.Dispatch(size[0].div_ceil(group), size[1].div_ceil(group), 1);
    }
    crate::barriers::uav_wait(list);
}

/// Slots of the title's heap [`restore`] needs.
pub(crate) const RESTORE_SLOTS: usize = 2;

/// Whether `image`, which the title's resolve of `target` is about to read
/// as its history, holds ours ([`restore`] then).
pub(crate) fn holds_ours(target: Target, image: &ID3D12Resource) -> bool {
    let histories = HISTORIES.lock().unwrap_or_else(|e| e.into_inner());
    histories[target as usize].as_ref().is_some_and(|h| h.is_in(image))
}

impl History {
    /// Whether ours is in `image`, from the last frame's pass: not after a
    /// pause (a menu, a loading screen), nor in a new image of another size
    /// that has the old one's address.
    fn is_in(&self, image: &ID3D12Resource) -> bool {
        if self.ours_in != image.as_raw() as usize || !follows(self.frame, crate::frame::current()) {
            return false;
        }
        // SAFETY: a live resource.
        let desc = unsafe { image.GetDesc() };
        [desc.Width as u32, desc.Height] == self.textures.size
    }
}

/// Puts the title's image back as it made it, ahead of the title's resolve
/// that reads it as its history. `layout`: the image's now. Replaces the
/// list's compute root signature and pipeline; false if it recorded nothing.
pub(crate) fn restore(
    list: &HostList,
    heap: &crate::descriptor::host::HostHeap,
    target: Target,
    image: &ID3D12Resource,
    layout: u32,
    slots: [u32; RESTORE_SLOTS],
) -> bool {
    let Some(host) = host() else { return false };
    let Some(pass) = pass(&host.device) else { return false };
    let textures = {
        let mut histories = HISTORIES.lock().unwrap_or_else(|e| e.into_inner());
        let slot = &mut histories[target as usize];
        // (Asked again: another list may have put it back since.)
        let Some(h) = slot.as_mut().filter(|h| h.is_in(image)) else { return false };
        h.ours_in = 0;
        let textures = Arc::clone(&h.textures);
        if mode() == 0 {
            // The last one after the switch went off.
            *slot = None;
            LEAVING.store(histories.iter().any(Option::is_some), Relaxed);
        }
        textures
    };
    let size = textures.size;
    heap.uav_2d_at(slots[0], image, PACKED, 0);
    heap.uav_2d_at(slots[1], &textures.kept, PACKED, 0);
    let mut constants = [0u32; CONSTANTS as usize];
    constants[..2].copy_from_slice(&size);
    let [there, again] =
        crate::barriers::around(image, [0; 6], layout, crate::barriers::ACCESS_UNORDERED_ACCESS);
    let [[kept_there], [kept_back]] = written([&textures.kept]);
    crate::cardzones::own(list, target.zone());
    crate::indirect_coalesce::flush(list);
    crate::barriers::drop_covered::opaque(list);
    crate::barriers::record_global(list, None, &[there, kept_there]);
    let l = &list.list;
    // SAFETY: an open list with the title's heap set; the image is in the
    // unordered access layout until `again`.
    unsafe {
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, CONSTANTS, constants.as_ptr().cast(), 0);
        l.SetComputeRootDescriptorTable(IMAGE, heap.gpu_handle(slots[0]));
        l.SetComputeRootDescriptorTable(KEPT, heap.gpu_handle(slots[1]));
    }
    run(list, &pass.back, 8, size);
    crate::barriers::record_global(list, None, &[again, kept_back]);
    list.hold(Box::new(textures));
    static SAID: [std::sync::Once; 2] = [const { std::sync::Once::new() }; 2];
    SAID[target as usize].call_once(|| tracing::info!(?target, layout, "calmer reflections: the title's own image put back for its next resolve"));
    true
}

/// Records the pass over `image` (the title's), with the surface's `depth`,
/// the motion `vectors` and what is known of its `rays` in the title's
/// `heap`, which the list has set, and free `slots` of that heap. Replaces
/// the list's compute root signature and pipeline; false if it recorded
/// nothing.
pub(crate) fn after(
    list: &HostList,
    heap: &crate::descriptor::host::HostHeap,
    target: Target,
    image: &ID3D12Resource,
    [depth, vectors]: [D3D12_GPU_DESCRIPTOR_HANDLE; 2],
    rays: Rays,
    slots: [u32; SLOTS],
) -> bool {
    let Some(host) = host() else { return false };
    let Some(pass) = pass(&host.device) else { return false };
    if crate::formatviews::casting().is_none() {
        // The title reads its image through a copy in another format then:
        // it could not be put back, and the resolve would keep ours.
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!("calmer reflections: this driver casts no texture formats; the title's reflections stay as they are");
        });
        return false;
    }
    // SAFETY: a live resource.
    let desc = unsafe { image.GetDesc() };
    let size = [desc.Width as u32, desc.Height];
    let mode = mode();
    let writes = mode != WATCH;
    let strong = is_strong(mode, target);
    let ours_in = if writes { image.as_raw() as usize } else { 0 };
    let Some((textures, read, follows)) = turn(&host.device, target, size, crate::frame::current(), ours_in, mode) else {
        return false;
    };
    let write = 1 - read;
    let quick = pass.set == Set::Quick;
    // What a pass only reads: the plain set does it through unordered access.
    let view_read = |slot: u32, texture: &ID3D12Resource| {
        if quick { heap.srv_2d_at(slot, texture, META) } else { heap.uav_2d_at(slot, texture, META, 0) }
    };
    heap.uav_2d_at(slots[0], image, PACKED, 0);
    heap.srv_2d_at(slots[1], &textures.colour[read], COLOUR);
    view_read(slots[2], &textures.meta[read]);
    heap.uav_2d_at(slots[3], &textures.colour[write], COLOUR, 0);
    heap.uav_2d_at(slots[4], &textures.meta[write], META, 0);
    heap.uav_2d_at(slots[5], &textures.kept, PACKED, 0);
    // (`on` reads and writes no noise: any view of its kind.)
    let noise = textures.noise.as_ref().unwrap_or(&textures.meta);
    view_read(slots[6], &noise[read]);
    heap.uav_2d_at(slots[7], &noise[write], META, 0);
    if quick {
        heap.srv_2d_at(slots[8], &textures.kept, PACKED);
    }
    let mut rays = rays;
    if quick && rays.surfaces.is_some() && rays.surfaces_size != size {
        // (The quick set reads it by the place in the picture, not by pixel.)
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(surfaces = ?rays.surfaces_size, image = ?size, "calmer reflections: the surfaces are of another size; every one is held as a mirror");
        });
        rays.surfaces = None;
    }
    let constants = Constants {
        size,
        follows: u32::from(follows),
        channel: target.depth().1,
        known: known(&rays),
        mode: u32::from(mode),
        camera: rays.lengths.map_or(Camera::NONE, |(_, camera)| camera),
    };
    // (What is not known the shader does not read: any view of its kind.)
    let surfaces = rays.surfaces.unwrap_or(depth);
    let hits = rays.lengths.map_or(depth, |(hits, _)| hits);
    let l = &list.list;
    // What the passes use through unordered access views, there and back.
    // (`noise` is `meta` again for `on`: each texture once.)
    let mut used = vec![&textures.meta[write], &textures.colour[write]];
    used.extend(textures.noise.as_ref().map(|n| &n[write]));
    if !quick {
        used.push(&textures.meta[read]);
        used.extend(textures.noise.as_ref().map(|n| &n[read]));
    }
    let (mut there, mut back): (Vec<_>, Vec<_>) = used.into_iter().map(|t| written([t])).map(|[[a], [b]]| (a, b)).unzip();
    let [[kept_there], [kept_back]] = written([&textures.kept]);
    there.push(kept_there);
    crate::cardzones::own(list, target.zone());
    crate::barriers::uav_wait(list);
    crate::barriers::drop_covered::opaque(list);
    crate::barriers::record_global(list, None, &there);
    // SAFETY: the title's passes just wrote this image and read the other
    // textures; its heap remains set; our slots hold live textures the
    // slots keep.
    unsafe {
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, CONSTANTS, (&raw const constants).cast(), 0);
        for (at, table) in [depth, vectors, surfaces, hits].into_iter().enumerate() {
            l.SetComputeRootDescriptorTable(1 + at as u32, table);
        }
        for (at, slot) in slots.into_iter().take(if quick { SLOTS } else { SLOTS - 1 }).enumerate() {
            l.SetComputeRootDescriptorTable(IMAGE + at as u32, heap.gpu_handle(slot));
        }
    }
    let main = &pass.calm[usize::from(strong)];
    let copy = &pass.copy[usize::from(strong)];
    if quick {
        // (Under `WATCH` the shader leaves the title's image alone.)
        run(list, copy, 8, size);
        // The common layout holds the main pass's reads of it.
        crate::barriers::record_global(list, None, &[kept_back]);
        run(list, main, pass.set.group(), size);
    } else {
        run(list, main, pass.set.group(), size);
        if writes {
            run(list, copy, 8, size);
        }
        back.push(kept_back);
    }
    crate::barriers::record_global(list, None, &back);
    list.hold(Box::new(textures));
    static PASSES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    if PASSES[target as usize].fetch_add(1, Relaxed) == 0 {
        tracing::info!(
            ?target,
            width = size[0],
            height = size[1],
            known = constants.known,
            mode,
            ray_tracing = xiaohu_shader::emit::hw_rt(),
            set = ?pass.set,
            "calmer reflections: first pass recorded"
        );
    }
    true
}

#[cfg(test)]
mod replay;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_by_value() {
        assert_eq!(Mode::of_value(None), Mode::Strong);
        assert_eq!(Mode::of_value(Some(0.0)), Mode::Off);
        assert_eq!(Mode::of_value(Some(1.0)), Mode::On);
        assert_eq!(Mode::of_value(Some(2.0)), Mode::Strong);
        assert_eq!(Mode::of_value(Some(7.0)), Mode::Strong);
        assert_eq!([0x10DE, 0x1002].map(default_on), [Mode::Strong; 2], "NVIDIA, AMD");
        assert_eq!([0x8086, 0].map(default_on), [Mode::Off; 2], "Intel, no card yet");
        assert!(![0, 1, WATCH, Mode::Strong as u8].contains(&AUTO));
        assert!(is_strong(Mode::Strong as u8, Target::Opaque));
        assert!(!is_strong(Mode::Strong as u8, Target::Glass), "glass stays as under `on`");
        assert!(!is_strong(Mode::On as u8, Target::Opaque) && !is_strong(WATCH, Target::Opaque));
    }

    #[test]
    fn without_ray_tracing_only_if_asked_for() {
        assert!(fit(true, || unreachable!("not asked with ray tracing on")));
        assert!(!fit(false, || false), "as it was");
        assert!(fit(false, || true));
        assert!(!without_rays(), "off unless set");
        assert_eq!(may_run(), xiaohu_shader::emit::hw_rt());
    }

    #[test]
    fn parts_by_program() {
        assert_eq!(part("71883e40620a567a"), Some(After::OpaqueResolve));
        assert_eq!(part("6fad2980c2774c90"), Some(After::Finished(Target::Opaque)));
        assert_eq!(part("34992f2b65a789a5"), Some(After::Finished(Target::Glass)));
        assert_eq!(part("dce085c07b9414b6"), None);
        assert_eq!(history_of("71883e40620a567a"), Some((Target::Opaque, (1, 64))));
        assert_eq!(history_of("34992f2b65a789a5"), Some((Target::Glass, (1, 72))));
        assert_eq!(history_of("6fad2980c2774c90"), None);
    }

    #[test]
    fn the_rays_are_taken_once_and_by_their_own_list() {
        let rays = Rays { surfaces: Some(D3D12_GPU_DESCRIPTOR_HANDLE { ptr: 7 }), ..Rays::default() };
        note(3, rays);
        assert!(noted(4).surfaces.is_none(), "another list's");
        assert!(noted(3).surfaces.is_none(), "gone with the first asking");
        note(3, rays);
        assert_eq!(noted(3).surfaces.map(|s| s.ptr), Some(7));
        assert!(noted(3).surfaces.is_none());
    }

    /// The title's constants for a camera that has moved by `way` (world,
    /// from the last frame's place to this one's) without turning.
    fn constants(way: [f32; 3], jitter: [f32; 2]) -> [u8; CAMERA_BYTES] {
        let mut bytes = [0u8; CAMERA_BYTES];
        let mut put = |at: usize, m: [[f32; 4]; 4]| {
            for (i, v) in m.iter().flatten().enumerate() {
                bytes[at + 4 * i..at + 4 * i + 4].copy_from_slice(&v.to_le_bytes());
            }
        };
        let p = [[1.0, 0.0, 0.0, 0.0], [0.0, 2.0, 0.0, 0.0], [jitter[0], jitter[1], 0.0, -1.0], [0.0, 0.0, 0.1, 0.0]];
        let one: [[f32; 4]; 4] = std::array::from_fn(|i| std::array::from_fn(|j| f32::from(u8::from(i == j))));
        put(64, p);
        put(128, one);
        // World to the last camera (it stood at -way), then its projection.
        let mut view = one;
        view[3][..3].copy_from_slice(&way);
        put(416, std::array::from_fn(|i| std::array::from_fn(|j| (0..4).map(|k| view[i][k] * p[k][j]).sum())));
        bytes
    }

    /// `seen_before` of the shader.
    fn seen_before(c: &Camera, pixel: [f32; 2], size: [f32; 2], z: f32) -> [f32; 2] {
        let ndc = [(pixel[0] + 0.5) / size[0] * 2.0 - 1.0, 1.0 - (pixel[1] + 0.5) / size[1] * 2.0];
        let clip: [f32; 3] = std::array::from_fn(|k| {
            z * (c.rows[0][k] + c.rows[1][k] * ndc[0] + c.rows[2][k] * ndc[1]) + c.rows[k][3]
        });
        [((clip[0] / clip[2]) * 0.5 + 0.5) * size[0] - 0.5, (0.5 - (clip[1] / clip[2]) * 0.5) * size[1] - 0.5]
    }

    #[test]
    fn the_camera_takes_a_point_to_where_it_was_seen() {
        let size = [960.0, 544.0];
        // Still: every distance stays at its pixel.
        let still = Camera::of(&constants([0.0; 3], [0.01, -0.02])).expect("a camera");
        for z in [0.5, 7.0, 4000.0] {
            let at = seen_before(&still, [100.0, 300.0], size, z);
            assert!((at[0] - 100.0).abs() < 1e-2 && (at[1] - 300.0).abs() < 1e-2, "{z}: {at:?}");
        }
        // Half a metre to the right: what is near was further right by the
        // way over the distance, what is far where it is.
        let moved = Camera::of(&constants([0.5, 0.0, 0.0], [0.0; 2])).expect("a camera");
        let near = seen_before(&moved, [479.5, 271.5], size, 10.0);
        assert!((near[0] - 479.5 - 0.5 / 10.0 * 480.0).abs() < 1e-2 && (near[1] - 271.5).abs() < 1e-2, "{near:?}");
        let far = seen_before(&moved, [479.5, 271.5], size, 1e4);
        assert!((far[0] - 479.5).abs() < 0.05, "{far:?}");
        assert_eq!(moved.linear_z, [0.1, 0.0], "near over depth");
        assert!(Camera::of(&[0u8; CAMERA_BYTES]).is_none(), "no camera");
    }

    #[test]
    fn a_history_follows_the_frame_before_it() {
        assert!(!follows(u64::MAX, 7), "never written");
        assert!(follows(6, 7));
        assert!(follows(7, 7), "recorded a present ahead");
        assert!(follows(5, 7));
        assert!(!follows(4, 7), "frames without a pass");
        assert!(!follows(8, 7));
    }

    #[test]
    fn reclaim_idle_only_retires_stale_histories() {
        // By frames alone (`rest_ms` 0): switched off, or the card is short.
        assert!(!should_reclaim_idle(u64::MAX, 0, 1000, 9999, 0), "unwritten");
        assert!(!should_reclaim_idle(100, 0, 100 + IDLE_FRAMES, 9999, 0), "at boundary");
        assert!(should_reclaim_idle(100, 0, 100 + IDLE_FRAMES + 1, 0, 0), "past idle window");
        assert!(!should_reclaim_idle(100, 0x1234, 101, 9999, 0), "active ours_in must stay for restore");
        assert!(should_reclaim_idle(100, 0x1234, 100 + IDLE_FRAMES + 1, 0, 0), "stale ours_in no longer follows");
    }

    #[test]
    fn a_loading_screens_frames_do_not_retire_the_histories() {
        // 2.1 s at 1,400 frames a second, and a minute in a map at 60.
        assert!(!should_reclaim_idle(100, 0, 100 + 2_940, 2_100, 30_000));
        assert!(should_reclaim_idle(100, 0, 100 + 3_600, 60_000, 30_000));
        // Seconds a frame: not by the clock alone.
        assert!(!should_reclaim_idle(100, 0, 110, 60_000, 30_000));
    }

    #[test]
    fn source_compiles() {
        let plain = [s!("calm"), s!("strong"), s!("put"), s!("put_strong"), s!("back")];
        let quick = [s!("calm"), s!("strong"), s!("keep"), s!("back")];
        for (set, entries) in [(Set::Plain, &plain[..]), (Set::Quick, &quick[..])] {
            for entry in entries {
                let source = set.source(SHADER);
                let code = crate::host::compile(&source, *entry, s!("cs_5_1"));
                assert!(code.is_ok(), "{set:?}: {:?}", code.err());
                // What is made of the text where the compiler leaves the root signature out.
                crate::root_sig_fallback::assert_as_compiled(&code.unwrap(), set.root_text(&source));
            }
        }
    }

    #[test]
    fn the_groups_are_the_shaders() {
        let quick = SHADER.find("#define GROUP 16").expect("the quick set's groups");
        let plain = SHADER.find("#define GROUP 8").expect("the plain set's groups");
        assert!(quick < plain, "in the two arms of `#ifdef QUICK`");
        assert_eq!([Set::Plain, Set::Quick].map(Set::group), [8, 16]);
    }

    #[test]
    fn each_set_has_its_own_root_signature() {
        let line = |set: Set| set.root_text(SHADER).lines().next().unwrap_or_default().to_owned();
        assert!(line(Set::Quick).contains("SRV(t7)") && !line(Set::Quick).contains("UAV(u1)"));
        assert!(line(Set::Plain).contains("UAV(u1)") && !line(Set::Plain).contains("SRV(t7)"));
        // A table for each view: the four images of the title's, then ours.
        assert_eq!(line(Set::Quick).matches("DescriptorTable").count(), 4 + SLOTS);
        assert_eq!(line(Set::Plain).matches("DescriptorTable").count(), 4 + SLOTS - 1);
    }
}
