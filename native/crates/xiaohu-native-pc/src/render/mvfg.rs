//! Our own frame generation, the fourth generator of [`super::generate`]: from the engine's movements and depth alone, by programs of ours
//! (`shaders/mvfg.hlsl`, `shaders/mvfg_depth.hlsl`). It needs no library of anybody's, so it runs on every card, and makes one to five pictures to each
//! of the engine's. From Classic's `mvfg.rs` (GPL-3.0-or-later), and the same passes: B's texels are carried to the time that is made (the nearest wins a
//! place), the gaps that leaves get their movement from a pyramid checked against A's own, and each pixel comes from A and B where both see it, from the
//! one that does where only one does, and from the same place in both where the movements do not say what is shown.
//!
//! It is given each frame's picture without the interface, and keeps the frame before's itself, with its depth and movements. Everything rests at home
//! ([`generate::Lie::Home`]) between lists. Only by name (`frame_generator = mvfg`): nobody who leaves it open gets it.
//!
//! The finer form of the passes makes the pictures; `XIAOHU_NATIVE_MVFG_FINE=0`: the plain one, as Classic has it. `XIAOHU_NATIVE_MVFG_FEWER_PASSES=1`: a picture in 6 passes in the place of 16, the same
//! picture. `XIAOHU_NATIVE_MVFG_OFF`: rules left out for comparing ([`rules`]). `XIAOHU_NATIVE_MVFG_MENDS=1`: what is mended and not yet proven in play
//! ([`mends`]). `XIAOHU_NATIVE_MVFG_SHOTS=<n>`: what it makes, as files ([`shots`]); with `XIAOHU_NATIVE_MVFG_SHOTS_TWIN=1` with and without the mends.
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::dlssg::For;
use super::generate::{self, Inputs, Lie, MOST, Said};
use super::passes::{self, Pass};
use crate::d3d::err;

#[path = "mvfg_shots.rs"]
pub(super) mod shots;

macro_rules! code {
    ($name:literal) => {
        include_bytes!(concat!("../../shaders/", $name, ".dxil"))
    };
}

/// Levels of the pyramid below the movements' size (7 textures in all).
const LEVELS: usize = 6;
/// The views of one picture's table: t0 to t6, then u0 (movement widened), u1 (keys), u2 to u8 (the levels), u9 (the picture).
const TABLE: u32 = 17;
const READS: u32 = 7;
/// Lists that may be on their way at once, and one more: the window has eight at the most (`screen.rs`), and waits for the oldest of them.
const RUNS: u32 = 9;
/// Words behind the keys, by which the finer form knows a cut.
const COUNTERS: u32 = 2;

// The passes, by the program's PASS.
const CLEAR: usize = 0;
const PREP: usize = 1;
const KEYS: usize = 2;
const SCATTER: usize = 3;
const DOWN: usize = 4;
const UP: usize = 5;
const RESOLVE: usize = 6;
/// In the place of three of [`DOWN`], and of all of [`UP`] and [`RESOLVE`].
const DOWN3: usize = 8;
const RESOLVE_FILL: usize = 9;
const DOWN_STEP: usize = 3;
const _: () = assert!(LEVELS.is_multiple_of(DOWN_STEP));

static PLAIN: [&[u8]; 7] = [code!("mvfg_0"), code!("mvfg_1"), code!("mvfg_2"), code!("mvfg_3"), code!("mvfg_4"), code!("mvfg_5"), code!("mvfg_6")];
static FINE: [(usize, &[u8]); 4] = [(CLEAR, code!("mvfg_0_fine")), (KEYS, code!("mvfg_2_fine")), (SCATTER, code!("mvfg_3_fine")), (RESOLVE, code!("mvfg_6_fine"))];
static FEWER: [(usize, &[u8]); 2] = [(DOWN3, code!("mvfg_8")), (RESOLVE_FILL, code!("mvfg_9"))];
const FILL_FINE: &[u8] = code!("mvfg_9_fine");
/// The last pass of the finer form with [`LIGHT`]. (That one is a quarter of its code, so whoever goes without it has a program without it.)
static LIT: [(usize, &[u8]); 2] = [(RESOLVE, code!("mvfg_6_light")), (RESOLVE_FILL, code!("mvfg_9_light"))];
const DEPTH: &[u8] = code!("mvfg_depth");

// The program's flags.
const DEPTH_INVERTED: u32 = 1;
const LINEAR: u32 = 2;
const SHOW_B: u32 = 4;
/// Pass 0 leaves level 0 alone; readers check `keys != 0` instead (`XIAOHU_NATIVE_MVFG_NO_CLEAR=1`).
const NO_LVL0_CLEAR: u32 = 1 << 22;

/// `Constants` in the program.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Constants {
    size: [u32; 2],
    size_a: [u32; 2],
    picture: [u32; 2],
    scale: [f32; 2],
    /// A's movements in B's pixels.
    scale_a: [f32; 2],
    /// The time of the picture that is made: 0 A's, 1 B's.
    t: f32,
    level: u32,
    flags: u32,
    planes: [f32; 2],
    /// Where the counters are behind the keys. (This and the rest are read by the finer form alone.)
    tail: u32,
    jitter: [f32; 2],
    jitter_a: [f32; 2],
    white: f32,
}
const CONSTANTS: u32 = 21;
const _: () = assert!(size_of::<Constants>() == CONSTANTS as usize * 4);

fn asked(name: &str) -> bool {
    xiaohu_native_core::switch::on(name)
}

/// The finer form, unless somebody wants the plain one: that was made for the one picture in the middle, and at 3x mixes the unmoved picture in along the edges.
fn fine() -> bool {
    const NAME: &str = "XIAOHU_NATIVE_MVFG_FINE";
    std::env::var_os(NAME).is_none() || asked(NAME)
}

/// The rules left out: names with commas between (nogap, noedge, noshade, nocore, noboth, nofringe), and `mvflip` for movements that point the other way.
fn rules(list: &str) -> u32 {
    let of = |name: &str| match name.trim() {
        "nogap" => 8,
        "noedge" => 16,
        "noshade" => 32,
        "nocore" => 64,
        "noboth" => 128,
        "mvflip" => 256,
        "nofringe" => 0x8000_0000,
        _ => 0,
    };
    list.split(',').map(of).fold(0, |all, one| all | one)
}

/// The mends of the last pass, off: `1` for all, or names with commas between. band: no strip of moved road before the line where the newer frame ends.
/// chance: no single unmoved pixels. smear: no dark dashes of a running thing's blur beside it. tried: no bites in its outline. dark: a shadow stays under
/// its car by night. (The last three in the finer form alone.)
/// And two by their names alone (`1,arm,light`), in the finer form: [`ARM`], which costs a pass and memory, and [`LIGHT`].
pub(super) fn mends(said: &str) -> u32 {
    const ALL: [(&str, u32); 5] = [("band", 2048), ("chance", 4096), ("smear", 8192), ("tried", 16384), ("dark", 32768)];
    let said = said.trim().to_ascii_lowercase();
    let has = |name: &str| said.split(',').any(|one| one.trim() == name);
    let every = ["1", "on", "true", "yes"].into_iter().any(has);
    let named = [("arm", ARM), ("light", LIGHT)].into_iter().filter(|(name, _)| has(name)).fold(0, |all, (_, one)| all | one);
    ALL.iter().filter(|(name, _)| every || has(name)).fold(named, |all, (_, one)| all | one)
}

/// A limb that the newer frame hides in part is carried on whole, not cut along the newer frame's outline.
const ARM: u32 = 65536;
/// The shadow and the glow beside a car stay whole at speed; best with band and dark. (Up to some 340 more reads a pixel where the picture moves by more than 24
/// pixels a frame, and beside a person the camera turns round it has not been seen: so not a part of `1`.)
const LIGHT: u32 = 131072;

/// The numbers in `keys`: one to a texel, the counters, and for [`ARM`] one more to a texel: the newer frame's depth where the texel was before.
fn numbers(grid: [u32; 2], mends: u32) -> u32 {
    let texels = grid[0] * grid[1];
    texels + COUNTERS + if mends & ARM != 0 { texels } else { 0 }
}

/// The passes of one picture in order, each with its level: 16, or 6 with fewer.
fn turns(fewer: bool) -> impl Iterator<Item = (usize, usize)> {
    let step = if fewer { DOWN_STEP } else { 1 };
    let down = (0..LEVELS).step_by(step).map(move |l| (if fewer { DOWN3 } else { DOWN }, l));
    let up = (0..if fewer { 0 } else { LEVELS }).rev().map(|l| (UP, l));
    [(CLEAR, 0), (KEYS, 0), (SCATTER, 0)].into_iter().chain(down).chain(up).chain([(if fewer { RESOLVE_FILL } else { RESOLVE }, 0)])
}

/// The part of level `l` that movements of `size` use.
fn level(size: [u32; 2], l: usize) -> [u32; 2] {
    size.map(|n| n.div_ceil(1 << l).max(1))
}

/// The threads of a pass: one to each cell of the coarsest level it writes, or to each pixel.
fn threads(pass: usize, l: usize, size: [u32; 2], picture: [u32; 2]) -> [u32; 2] {
    match pass {
        DOWN => level(size, l + 1),
        DOWN3 => level(size, l + DOWN_STEP),
        UP => level(size, l),
        RESOLVE | RESOLVE_FILL => picture,
        _ => size,
    }
}

/// What a frame is drawn beside the picture by, where depth and movements are of one size. (Movements as large as the output are not drawn so, and the
/// depth is brought to them by whole texels.)
fn jitter(said: &Said) -> [f32; 2] {
    if said.vectors_size != said.render || said.jitter.iter().any(|j| !j.is_finite() || j.abs() > 1.0) { [0.0; 2] } else { said.jitter }
}

/// What makes pixels of a movement.
fn scale(said: &Said) -> [f32; 2] {
    said.vectors_scale.map(|v| if v.is_finite() && v != 0.0 { v } else { 1.0 })
}

/// What a context has to be made for besides sizes and format: the size of the movements, in one word.
pub(super) fn marks(said: &Said) -> u32 {
    said.vectors_size[0].min(0xffff) << 16 | said.vectors_size[1].min(0xffff)
}

fn of_marks(marks: u32) -> [u32; 2] {
    [marks >> 16, marks & 0xffff]
}

// ---- The programs --------------------------------------------------------------------------------------------------------------------------

/// Made once for a device.
pub(super) struct Programs {
    device: ID3D12Device,
    signature: ID3D12RootSignature,
    /// By pass; the finer form has some of its own in their place.
    plain: Vec<ID3D12PipelineState>,
    own: Vec<(usize, ID3D12PipelineState)>,
    fine: bool,
    fewer: bool,
    off: u32,
    mends: u32,
    no_clear: bool,
}

// SAFETY: D3D12's objects are free-threaded.
unsafe impl Send for Programs {}
// SAFETY: as above.
unsafe impl Sync for Programs {}

type Made = Result<Arc<Programs>, String>;
static PROGRAMS: Mutex<Option<(usize, Made)>> = Mutex::new(None);

fn made(device: &ID3D12Device) -> Option<Made> {
    let programs = PROGRAMS.lock().unwrap_or_else(|e| e.into_inner());
    programs.as_ref().filter(|(of, _)| *of == device.as_raw() as usize).map(|(_, made)| made.clone())
}

fn programs(device: &ID3D12Device) -> Made {
    if let Some(made) = made(device) {
        return made;
    }
    let began = std::time::Instant::now();
    let all = Programs::new(device, fine(), asked("XIAOHU_NATIVE_MVFG_FEWER_PASSES")).map(Arc::new);
    match &all {
        Ok(p) => tracing::info!(
            "frame generation: MVFG's programs are made in {} ms: {}, a picture in {} passes{}{}{}",
            began.elapsed().as_millis(),
            if p.fine { "the finer form" } else { "the plain form" },
            turns(p.fewer).count(),
            if p.off == 0 { String::new() } else { format!(", rules left out: {:#x}", p.off) },
            if p.mends == 0 { String::new() } else { format!(", mends: {:#x}", p.mends) },
            if p.no_clear { ", no level-0 clear" } else { "" }
        ),
        Err(why) => tracing::warn!("frame generation: MVFG's programs are not made: {why}"),
    }
    *PROGRAMS.lock().unwrap_or_else(|e| e.into_inner()) = Some((device.as_raw() as usize, all.clone()));
    all
}

/// Whether its programs are made, or cannot be (then [`Context::new`] says why). The first time a thread of its own makes them, and until then frames are
/// shown as they are: on the thread that shows them it would be one long frame.
pub(super) fn ready(device: &ID3D12Device) -> bool {
    static MAKING: AtomicBool = AtomicBool::new(false);
    if cfg!(test) || made(device).is_some() {
        return true;
    }
    if MAKING.swap(true, Relaxed) {
        return false;
    }
    let device = device.clone();
    let begun = std::thread::Builder::new().name("pc-mvfg".into()).spawn(move || drop(programs(&device)));
    // (Without the thread they are made where they are first used.)
    begun.is_err()
}

/// Its programs are not to be had on this card, whatever the pictures are like.
pub(super) fn never(device: &ID3D12Device) -> bool {
    made(device).is_some_and(|made| made.is_err())
}

impl Programs {
    fn new(device: &ID3D12Device, fine: bool, fewer: bool) -> Result<Programs, String> {
        let mut made = Programs::with(device, fine, fewer, std::env::var("XIAOHU_NATIVE_MVFG_MENDS").map_or(0, |list| mends(&list)))?;
        made.no_clear = asked("XIAOHU_NATIVE_MVFG_NO_CLEAR");
        Ok(made)
    }

    fn with(device: &ID3D12Device, fine: bool, fewer: bool, mends: u32) -> Result<Programs, String> {
        let mut can = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        // SAFETY: a plain question with the structure it is for.
        unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut can).cast(), size_of_val(&can) as u32) }.map_err(err("what the card can"))?;
        if !can.TypedUAVLoadAdditionalFormats.as_bool() {
            return Err("this card's programs do not read what they write in four numbers a texel".into());
        }
        let signature = signature(device)?;
        let make = |code: &[u8]| pipeline(device, &signature, code);
        let plain = PLAIN.iter().map(|code| make(code)).collect::<Result<_, _>>()?;
        let mut own = Vec::new();
        for (pass, code) in FINE.iter().filter(|_| fine).chain(FEWER.iter().filter(|_| fewer)) {
            let lit = LIT.iter().find(|(of, _)| fine && mends & LIGHT != 0 && of == pass);
            let code = match lit {
                Some((_, code)) => *code,
                None if fine && *pass == RESOLVE_FILL => FILL_FINE,
                None => *code,
            };
            own.push((*pass, make(code)?));
        }
        let off = std::env::var("XIAOHU_NATIVE_MVFG_OFF").map_or(0, |list| rules(&list));
        Ok(Programs { device: device.clone(), signature, plain, own, fine, fewer, off, mends, no_clear: false })
    }

    fn of(&self, pass: usize) -> Option<&ID3D12PipelineState> {
        self.own.iter().find(|(of, _)| *of == pass).map(|(_, p)| p).or_else(|| self.plain.get(pass))
    }
}

/// The constants, a table of what is read and written, and one sampler that goes from texel to texel evenly and stops at the edges.
fn signature(device: &ID3D12Device) -> Result<ID3D12RootSignature, String> {
    let range = |kind, count, at| D3D12_DESCRIPTOR_RANGE1 {
        RangeType: kind,
        NumDescriptors: count,
        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
        OffsetInDescriptorsFromTableStart: at,
        ..Default::default()
    };
    let ranges = [range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, READS, 0), range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, TABLE - READS, READS)];
    let parameters = [
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 { Constants: D3D12_ROOT_CONSTANTS { Num32BitValues: CONSTANTS, ..Default::default() } },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER1_0 { DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 { NumDescriptorRanges: 2, pDescriptorRanges: ranges.as_ptr() } },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    let sampler = D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
        MaxLOD: f32::MAX,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        ..Default::default()
    };
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: parameters.len() as u32,
                pParameters: parameters.as_ptr(),
                NumStaticSamplers: 1,
                pStaticSamplers: &sampler,
                ..Default::default()
            },
        },
    };
    // SAFETY: descriptions that live for the calls.
    unsafe {
        let mut blob = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).map_err(err("MVFG's root signature"))?;
        let blob = blob.ok_or("no root signature for MVFG")?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature(0, bytes).map_err(err("MVFG's root signature"))
    }
}

fn pipeline(device: &ID3D12Device, signature: &ID3D12RootSignature, code: &[u8]) -> Result<ID3D12PipelineState, String> {
    let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        pRootSignature: std::mem::ManuallyDrop::new(Some(signature.clone())),
        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
        ..Default::default()
    };
    // SAFETY: a description that lives for the call, with a program of ours; the reference it took goes once.
    unsafe {
        let made = device.CreateComputePipelineState(&desc);
        std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
        made.map_err(err("a program of MVFG's"))
    }
}

// ---- A generator --------------------------------------------------------------------------------------------------------------------------

/// The frame before: its picture, and its depth and movements once there was one.
struct Before {
    picture: ID3D12Resource,
    inputs: Option<[ID3D12Resource; 2]>,
    /// Those there were for textures of another kind: a list on its way may still use them.
    left: Vec<[ID3D12Resource; 2]>,
    scale: [f32; 2],
    jitter: [f32; 2],
    /// The last list left one that the next can go by.
    there: bool,
    /// The place of the next list among [`RUNS`].
    run: u32,
    /// Brings the depth to the movements' size, where those are as large as the output.
    depth: Option<(Pass, ID3D12Resource)>,
    shots: Option<shots::Shots>,
}

/// For pictures of one size and format, and movements of one size. It goes when the last list that used it has run: whoever records with it keeps it until
/// then. Used by one thread at a time, whoever has the window.
pub(super) struct Context {
    programs: Arc<Programs>,
    views: ID3D12DescriptorHeap,
    step: u32,
    size: [u32; 2],
    format: DXGI_FORMAT,
    /// The movements' size.
    grid: [u32; 2],
    /// How many [`numbers`] there are.
    room: u32,
    widened: ID3D12Resource,
    keys: ID3D12Resource,
    levels: Vec<ID3D12Resource>,
    before: Mutex<Before>,
}

/// What one frame's pictures are made of. All of it is at home.
pub(super) struct Work<'a> {
    /// The engine's picture without the interface, and where the generated ones go.
    pub(super) picture: &'a ID3D12Resource,
    pub(super) into: &'a [ID3D12Resource],
    pub(super) inputs: &'a Inputs,
    /// Nothing is made between this frame and the one before: it is only kept for the next.
    pub(super) reset: bool,
}

const MOVES: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;

/// A texture for what one of `like`'s kind holds, that programs read.
fn kept(device: &ID3D12Device, like: &ID3D12Resource) -> Result<ID3D12Resource, String> {
    // SAFETY: a plain question.
    let d = unsafe { like.GetDesc() };
    let desc = generate::plain([d.Width as u32, d.Height], d.Format, d.Flags & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL);
    generate::texture(device, &D3D12_RESOURCE_DESC1 { DepthOrArraySize: d.DepthOrArraySize, MipLevels: d.MipLevels, ..desc })
}

fn alike(a: &ID3D12Resource, b: &ID3D12Resource) -> bool {
    // SAFETY: plain questions.
    let [a, b] = [a, b].map(|t| unsafe { t.GetDesc() });
    (a.Width, a.Height, a.Format, a.DepthOrArraySize, a.MipLevels) == (b.Width, b.Height, b.Format, b.DepthOrArraySize, b.MipLevels)
}

impl Context {
    pub(super) fn new(device: &ID3D12Device, of: For, marks: u32) -> Result<Context, String> {
        Context::with(programs(device)?, of, marks)
    }

    fn with(programs: Arc<Programs>, of: For, marks: u32) -> Result<Context, String> {
        let device = &programs.device.clone();
        let grid = of_marks(marks);
        if grid.contains(&0) || of.render.contains(&0) {
            return Err(format!("movements of {grid:?} and depth of {:?} are none", of.render));
        }
        let written = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let moves = |size| generate::texture(device, &generate::plain(size, MOVES, written));
        // (The other form of the pictures that are written down may need more.)
        let room = numbers(grid, programs.mends | if shots::twins() || cfg!(test) { ARM } else { 0 });
        let bytes = u64::from(room) * 4;
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: written,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let views = D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: RUNS * MOST * TABLE,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            ..Default::default()
        };
        // SAFETY: plain creations and a question.
        let (keys, views, step) = unsafe {
            let mut keys: Option<ID3D12Resource> = None;
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut keys).map_err(err("MVFG's keys"))?;
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&views).map_err(err("MVFG's views"))?;
            (keys.ok_or("no memory for MVFG's keys")?, views, device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV))
        };
        let depth = if grid == of.render {
            None
        } else {
            Some((Pass::new(device, DEPTH, 4, 1, 1)?, passes::texture(device, grid, DXGI_FORMAT_R32_FLOAT)?))
        };
        let context = Context {
            widened: moves(grid)?,
            keys,
            levels: (0..=LEVELS).map(|l| moves(level(grid, l))).collect::<Result<_, _>>()?,
            before: Mutex::new(Before {
                picture: generate::texture(device, &generate::plain(of.size, of.format, D3D12_RESOURCE_FLAG_NONE))?,
                inputs: None,
                left: Vec::new(),
                scale: [1.0; 2],
                jitter: [0.0; 2],
                there: false,
                run: 0,
                depth,
                shots: shots::Shots::wanted(),
            }),
            programs,
            views,
            step,
            size: of.size,
            format: of.format,
            grid,
            room,
        };
        tracing::info!("frame generation: MVFG is made for {of:?}, movements of {grid:?}");
        Ok(context)
    }

    /// Records the pictures between the frame before and this one, at even steps, and keeps this one.
    ///
    /// # Safety
    /// `list` is open; the textures are at home, where they are left, and live, as does this, until the list has run.
    pub(super) unsafe fn record(&self, list: &ID3D12GraphicsCommandList7, work: &Work) -> Result<(), String> {
        let device = &self.programs.device;
        let (said, copies) = (&work.inputs.said, &work.inputs.copies);
        let into = &work.into[..work.into.len().min(MOST as usize)];
        let mut before = self.before.lock().unwrap_or_else(|e| e.into_inner());
        let before = &mut *before;
        if said.vectors_size != self.grid || (said.render != self.grid) != before.depth.is_some() {
            return Err(format!("movements of {:?} and depth of {:?} are not what it is made for ({:?})", said.vectors_size, said.render, self.grid));
        }
        let wanted = before.shots.as_mut().is_some_and(shots::Shots::goes_on);
        // (Anything that fails from here on leaves no frame before the next.)
        let there = std::mem::replace(&mut before.there, false);
        if let Some((pass, scaled)) = &mut before.depth {
            let scaled = &*scaled;
            let words = [self.grid[0], self.grid[1], said.render[0], said.render[1]];
            // SAFETY: a plain question about a live texture.
            let format = passes::plain(unsafe { copies.depth.GetDesc() }.Format);
            // SAFETY: the caller's list and textures; ours is at home.
            unsafe {
                generate::turn(list, &[&copies.depth], Lie::Home, Lie::Read);
                generate::turn(list, &[scaled], Lie::Home, Lie::Written);
                pass.run(device, list, &words, &[Some((&copies.depth, format))], &[(scaled, DXGI_FORMAT_R32_FLOAT)], self.grid.map(|n| n.div_ceil(8)));
                generate::turn(list, &[scaled], Lie::Written, Lie::Home);
                generate::turn(list, &[&copies.depth], Lie::Read, Lie::Home);
            }
        }
        let depth = before.depth.as_ref().map_or(&copies.depth, |(_, scaled)| scaled);
        let fits = before.inputs.as_ref().is_some_and(|[d, v]| alike(d, depth) && alike(v, &copies.vectors));
        if !fits {
            let made = [kept(device, depth)?, kept(device, &copies.vectors)?];
            before.left.extend(before.inputs.replace(made));
        }
        let there = there && fits;
        let Some([depth_a, vectors_a]) = &before.inputs else { return Err("nothing to keep a frame in".into()) };
        let (scale, jitter) = (scale(said), jitter(said));
        if !work.reset {
            let flags = [
                (said.inverted, DEPTH_INVERTED),
                (self.format == DXGI_FORMAT_R16G16B16A16_FLOAT, LINEAR),
                (!there, SHOW_B),
                (self.programs.no_clear, NO_LVL0_CLEAR),
            ];
            let base = Constants {
                size: self.grid,
                size_a: self.grid,
                picture: self.size,
                scale,
                // (A context has movements of one size, so A's are on B's grid.)
                scale_a: if there { before.scale } else { scale },
                t: 0.5,
                level: 0,
                flags: self.programs.off | self.programs.mends | flags.iter().map(|&(on, flag)| if on { flag } else { 0 }).sum::<u32>(),
                planes: said.planes,
                tail: self.grid[0] * self.grid[1],
                jitter,
                jitter_a: if there { before.jitter } else { jitter },
                // (Only for an interface in the picture: here there is none.)
                white: 1.0,
            };
            let run = before.run * MOST;
            before.run = (before.run + 1) % RUNS;
            for (k, picture) in into.iter().enumerate() {
                self.sees(device, run + k as u32, [&before.picture, work.picture, depth, &copies.vectors, depth_a, vectors_a], picture);
            }
            let reads = [&before.picture, work.picture, depth, &copies.vectors, depth_a, vectors_a];
            let writes: Vec<_> = into.iter().chain([&self.widened]).chain(&self.levels).collect();
            // SAFETY: the caller's; ours are at home and live as long as this.
            unsafe {
                generate::turn(list, &reads, Lie::Home, Lie::Read);
                let mut shots = before.shots.as_mut().filter(|_| wanted && there);
                if let Some((shots, mends)) = shots.as_deref_mut().and_then(|shots| shots.other(self.programs.mends).map(|mends| (shots, mends))) {
                    // (First, for what is made last is what is shown.)
                    let other = Constants { flags: (base.flags & !self.programs.mends) | mends, ..base };
                    generate::turn(list, &writes, Lie::Home, Lie::Written);
                    self.passes(list, run, into.len(), &other, there)?;
                    generate::turn(list, &writes, Lie::Written, Lie::Home);
                    shots.take_twin(device, list, &into.iter().collect::<Vec<_>>(), mends != 0, RUNS);
                }
                generate::turn(list, &writes, Lie::Home, Lie::Written);
                self.passes(list, run, into.len(), &base, there)?;
                generate::turn(list, &writes, Lie::Written, Lie::Home);
                generate::turn(list, &reads, Lie::Read, Lie::Home);
                if let Some(shots) = shots {
                    let all: Vec<_> = std::iter::once(&before.picture).chain(into).chain([work.picture]).collect();
                    shots.take(device, list, &all, RUNS);
                }
            }
        }
        // This frame is the one before the next.
        let to = [&before.picture, depth_a, vectors_a];
        // SAFETY: as above; copies read what is at home, and each pair is alike.
        unsafe {
            generate::turn(list, &to, Lie::Home, Lie::CopiedInto);
            for (from, to) in [work.picture, depth, &copies.vectors].into_iter().zip(to) {
                list.CopyResource(to, from);
            }
            generate::turn(list, &to, Lie::CopiedInto, Lie::Home);
        }
        (before.scale, before.jitter, before.there) = (scale, jitter, true);
        Ok(())
    }

    /// The views of table `n`, for one picture.
    fn sees(&self, device: &ID3D12Device, n: u32, reads: [&ID3D12Resource; 6], picture: &ID3D12Resource) {
        // SAFETY: a heap of ours, live as long as this.
        let start = unsafe { self.views.GetCPUDescriptorHandleForHeapStart() }.ptr;
        let at = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + ((n * TABLE + i) * self.step) as usize };
        // (The last, a picture with the interface, is there for no pass that runs here: the frame's own in its place.)
        for (i, texture) in (0..).zip(reads.into_iter().chain([reads[1]])) {
            // SAFETY: a plain question about a live texture.
            let format = if i < 2 || i == 6 { self.format } else { unsafe { texture.GetDesc() }.Format };
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: passes::plain(format),
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
            };
            // SAFETY: a live texture, and a place of our heap no list on its way reads ([`RUNS`]).
            unsafe { device.CreateShaderResourceView(texture, Some(&desc), at(i)) };
        }
        let writes = [(READS, &self.widened, MOVES), (TABLE - 1, picture, passes::plain(self.format))];
        let levels = (READS + 2..).zip(&self.levels).map(|(i, level)| (i, level, MOVES));
        for (i, texture, format) in writes.into_iter().chain(levels) {
            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: format, ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D, ..Default::default() };
            // SAFETY: as above.
            unsafe { device.CreateUnorderedAccessView(texture, None::<&ID3D12Resource>, Some(&desc), at(i)) };
        }
        let keys = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_UINT,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Buffer: D3D12_BUFFER_UAV { NumElements: self.room, ..Default::default() } },
        };
        // SAFETY: as above.
        unsafe { device.CreateUnorderedAccessView(&self.keys, None::<&ID3D12Resource>, Some(&keys), at(READS + 1)) };
    }

    /// The passes of `count` pictures, whose tables begin at `first`. `there`: there is a frame before.
    ///
    /// # Safety
    /// As [`Self::record`], with what is read there for programs to read, and what is written for them to write.
    unsafe fn passes(&self, list: &ID3D12GraphicsCommandList7, first: u32, count: usize, base: &Constants, there: bool) -> Result<(), String> {
        // SAFETY: the caller's; our heap, programs and views.
        unsafe {
            list.SetDescriptorHeaps(&[Some(self.views.clone())]);
            list.SetComputeRootSignature(&self.programs.signature);
            let start = self.views.GetGPUDescriptorHandleForHeapStart().ptr;
            let run = |pass: usize, k: usize, c: &Constants, over: [u32; 2]| -> Result<(), String> {
                list.SetPipelineState(self.programs.of(pass).ok_or("a pass without a program")?);
                list.SetComputeRoot32BitConstants(0, CONSTANTS, (&raw const *c).cast(), 0);
                let table = start + u64::from((first + k as u32) * TABLE) * u64::from(self.step);
                list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: table });
                list.Dispatch(over[0].div_ceil(8), over[1].div_ceil(8), 1);
                passes::written(list);
                Ok(())
            };
            if there {
                run(PREP, 0, base, self.grid)?;
                if base.flags & ARM != 0 {
                    // (Its second half, told by the level.)
                    run(PREP, 0, &Constants { level: 1, ..*base }, self.grid)?;
                }
            }
            for k in 0..count {
                let mut c = *base;
                c.t = (k + 1) as f32 / (count + 1) as f32;
                if !there {
                    run(RESOLVE, k, &c, self.size)?;
                    continue;
                }
                for (pass, l) in turns(self.programs.fewer) {
                    c.level = l as u32;
                    run(pass, k, &c, threads(pass, l, self.grid, self.size))?;
                }
            }
        }
        Ok(())
    }
}

/// Says once that its programs are not there yet.
pub(super) fn waits() {
    static SAID: OnceLock<()> = OnceLock::new();
    SAID.get_or_init(|| tracing::info!("frame generation: MVFG's programs are being made; frames are shown as they are until then"));
}

#[cfg(test)]
impl Programs {
    pub(super) fn for_tests(device: &ID3D12Device, fine: bool, fewer: bool, mends: u32) -> Result<Programs, String> {
        Programs::with(device, fine, fewer, mends)
    }
}

#[cfg(test)]
impl Context {
    pub(super) fn for_tests(programs: Arc<Programs>, of: For, marks: u32) -> Result<Context, String> {
        Context::with(programs, of, marks)
    }

    pub(super) fn level0(&self) -> &ID3D12Resource {
        &self.levels[0]
    }
}

#[cfg(test)]
#[path = "mvfg_tests.rs"]
mod tests;
