//! A frame in which the fog, the smoke and the light in the air rest (`engine/fog_rest.rs` says which).
//!
//! The title marches through its fog with some seventy programs, which end in three: two fill volumes of cells with how much is seen through the fog and with
//! its light ([`Of::Veil`], [`Of::Glow`]), and one puts together the fog's pictures ([`Of::Picture`]). In a frame before one at rest, what each of the three
//! wrote is put aside behind it, with the camera it was made for. In a frame at rest none of the seventy is recorded, and in the place of each of the three a
//! program of ours writes what was put aside into the title's own pictures and volumes, looked up where each point and each cell was
//! (`shaders/fog_rest.hlsl`). The history the title goes on from is among them.
//!
//! Nothing rests before one frame had each of the three once and all of it was put aside ([`ready`]); with a quality of the fog that ends in other programs that
//! never happens. If something goes wrong in a frame at rest, nothing rests any more in this run.
//!
//! Which programs these are, what they write and how it is carried over is taken over from another project (`native/NOTICE.md`).
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex, Once, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::engine::Pipe;
use super::passes::{Is, Pass, Seen, plain, turn};
use super::rays;
use super::recorder::Recorder;
use super::records::Says;
use super::textures::Tex;

/// Which of the three.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Of {
    Veil,
    Picture,
    Glow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fog {
    /// One of the three.
    Ends(Of),
    /// One of those before them.
    Marches,
}

const ENDS: [(u64, Of); 3] = [(0x914e_8614_1fa3_b37f, Of::Veil), (0x982f_3ccc_d5c0_4294, Of::Picture), (0xe10b_afd8_8a74_67ad, Of::Glow)];

/// (Rising.)
#[rustfmt::skip]
const MARCHES: [u64; 74] = [
    0x0184_869d_6e47_e5fa, 0x022e_b453_1da1_421b, 0x037b_a4fa_5aec_bf89, 0x0679_6b9a_23b4_a7b1, 0x0a4e_ca09_cad1_51c0, 0x0d6e_8ac9_3cce_a91b,
    0x13f1_8b27_1bfd_aca6, 0x1ac5_f634_86c4_698b, 0x20ab_5ea4_4cad_8dca, 0x26cf_79a8_14c4_a7c8, 0x2862_e80a_e0bf_bd1f, 0x2d1a_812e_23c2_b70f,
    0x2dc1_a067_9103_6e46, 0x34d8_8edf_583f_3778, 0x481d_8caa_494c_661c, 0x4a88_a973_2b2f_30c4, 0x4c97_c2ac_777e_bc3c, 0x4c9c_d93d_98b9_347f,
    0x4fed_4bf6_248d_bea2, 0x5429_17a7_b1af_4dcd, 0x5761_8bcd_8cc9_101e, 0x5b91_9f37_8a79_b1a1, 0x5d31_643f_fcd8_4085, 0x5e19_7ce9_5da2_d6ad,
    0x6697_dff1_5287_e544, 0x690e_2883_f9dd_25d8, 0x6a00_f3f2_f351_8924, 0x7398_df71_d31f_c190, 0x756f_a3f4_e4b4_e935, 0x776d_835d_a5ff_a646,
    0x782e_8e19_cfa2_1ce1, 0x7a07_1f90_6f98_311b, 0x7c14_19b5_888b_6d38, 0x84ea_fa50_504b_c9ef, 0x85f8_e9ab_a7fd_e2a6, 0x87df_9971_1607_dd60,
    0x8a7b_6807_6089_f7a8, 0x8bbc_bda6_008e_aa37, 0x8d08_99ce_5fcf_72a7, 0x90f6_6a7c_e8cd_6085, 0x915e_d81e_a580_a276, 0x919b_afe0_17d5_9512,
    0x9523_3550_c259_a69e, 0x962a_7cfc_5520_cf4f, 0x9c15_f00b_c280_65f6, 0x9c66_37ef_8c1f_1d96, 0xa1bf_269d_5b19_f025, 0xa3d1_a26a_d0c8_c2cd,
    0xa764_02b7_1586_13cf, 0xa998_3f75_e1e9_74a1, 0xab8b_d5a9_904b_af76, 0xb307_7d23_eaff_71b8, 0xb461_7349_31c9_23ed, 0xb493_9788_e50c_1ed7,
    0xb7de_1a80_5fbb_ac3c, 0xb90a_d53e_a8b0_86b0, 0xbba9_0b2f_0ff2_eada, 0xbc6c_a78d_5425_c179, 0xc331_4946_6b53_52ed, 0xc5c4_a7e3_1b5a_a399,
    0xc7fe_ccae_4e01_e454, 0xce30_cb33_0ef3_4306, 0xd193_4235_b4c1_a802, 0xd997_8c76_c746_d809, 0xdafa_edf3_b3cf_3c09, 0xdb18_772f_ff8e_2c62,
    0xdd1a_1a81_67ae_636e, 0xdf3a_ef23_e6df_0b24, 0xe500_8781_a83e_9e6d, 0xe510_f34f_4e2a_badb, 0xe71c_92f2_a86c_8760, 0xede5_9e0c_382b_d4d9,
    0xf4ec_8e2b_4d24_39f8, 0xfb25_1bdc_3c45_0bd3,
];

/// A place in a table: the root's parameter and the entry.
type Place = (u8, u32);

/// What each of the three is given that ours need too: the camera, how the volumes' cells lie, how bright the picture is made, where the camera stands.
const EYE_OF_A_VOLUME: Place = (1, 0);
const EYE_OF_THE_PICTURE: Place = (1, 2);
const GRID: Place = (0, 101);
const SCALES: Place = (0, 6);
const VIEW: Place = (1, 27);
/// What they write: a volume; or the pictures of the veil and its light for the next frame, for this one, and as far as the glass.
const VOLUME: Place = (1, 5);
const PICTURES: [(Place, DXGI_FORMAT); 6] = [
    ((1, 17), VEIL),
    ((1, 23), LIGHT),
    ((1, 25), VEIL),
    ((1, 19), LIGHT),
    ((1, 20), VEIL),
    ((1, 18), LIGHT),
];
/// How far away the scene and the nearest glass are.
const FAR: [Place; 2] = [(1, 15), (1, 6)];
const VEIL: DXGI_FORMAT = DXGI_FORMAT_R10G10B10A2_UNORM;
const LIGHT: DXGI_FORMAT = DXGI_FORMAT_R32_UINT;
const GLOW: DXGI_FORMAT = DXGI_FORMAT_R11G11B10_FLOAT;

/// KEEPS and CARRIES, of each.
static PROGRAMS: [[&[u8]; 2]; 3] = [
    [include_bytes!("../../shaders/fog_rest_keeps_veil.dxil"), include_bytes!("../../shaders/fog_rest_carries_veil.dxil")],
    [include_bytes!("../../shaders/fog_rest_keeps.dxil"), include_bytes!("../../shaders/fog_rest_carries.dxil")],
    [include_bytes!("../../shaders/fog_rest_keeps_glow.dxil"), include_bytes!("../../shaders/fog_rest_carries_glow.dxil")],
];
/// Bit-identical faster KEEPS and CARRIES (`shaders/fog_rest_fast.hlsl`, `XIAOHU_NATIVE_PC_FOG_CARRY_FAST=1`).
/// Placeholders are 0 bytes until compiled with `dxc`; [`fast_ready`] guards against empty blobs.
static FAST_PROGRAMS: [[&[u8]; 2]; 3] = [
    [include_bytes!("../../shaders/fog_rest_fast_keeps_veil.dxil"), include_bytes!("../../shaders/fog_rest_fast_carries_veil.dxil")],
    [include_bytes!("../../shaders/fog_rest_fast_keeps.dxil"), include_bytes!("../../shaders/fog_rest_fast_carries.dxil")],
    [include_bytes!("../../shaders/fog_rest_fast_keeps_glow.dxil"), include_bytes!("../../shaders/fog_rest_fast_carries_glow.dxil")],
];
/// The constants of `fog_rest.hlsl`: two sizes, a depth, and where four buffers begin.
const WORDS: u32 = 9;
/// Bytes behind the points or cells for the camera and what else belongs to it.
const LOOKED_THROUGH: u64 = 64;

/// What the engine's update chose for the frame that is recorded next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Chosen {
    /// The title's fog and nothing else.
    Runs,
    /// The title's, put aside for the next frame.
    Keeps,
    Rests,
}

static ASKED: AtomicBool = AtomicBool::new(false);
static CHOSEN: AtomicU8 = AtomicU8::new(Chosen::Runs as u8);
/// Counts the title's updates, so that lists know which frame they are of.
static NUMBER: AtomicU64 = AtomicU64::new(0);
static STOPPED: AtomicBool = AtomicBool::new(false);

struct Room {
    bytes: u64,
    buffer: ID3D12Resource,
}

/// Telemetry for `XIAOHU_NATIVE_PC_FOG_CARRY_FAST`: `[fast_keeps, fast_carries, stock_keeps, stock_carries]`.
static FAST_STATS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn valid_dxil(code: &[u8]) -> bool {
    code.len() >= 28 && code.starts_with(b"DXBC") && u32::from_le_bytes(code[24..28].try_into().unwrap_or([0; 4])) as usize == code.len()
}

/// Whether all six compiled `fog_rest_fast_*.dxil` blobs are present (non-placeholder DXBC containers).
pub(crate) fn fast_ready() -> bool {
    FAST_PROGRAMS.iter().flatten().all(|code| valid_dxil(code))
}

/// Background compilation state for the 6 `FAST_PROGRAMS` compute PSOs (avoids first-use recording-thread hitches).
static FAST_WARM_STARTED: AtomicBool = AtomicBool::new(false);
static FAST_WARM_READY: AtomicBool = AtomicBool::new(false);

struct WarmDevice(ID3D12Device);
// SAFETY: D3D12 devices are free-threaded.
unsafe impl Send for WarmDevice {}

fn start_fast_warm(device: &ID3D12Device) {
    if FAST_WARM_READY.load(Acquire) || FAST_WARM_STARTED.swap(true, AcqRel) {
        return;
    }
    let device = WarmDevice(device.clone());
    let spawned = std::thread::Builder::new().name("fog carry fast".into()).spawn(move || {
        let WarmDevice(device) = device;
        let mut built: [[Option<Pass>; 2]; 3] = [const { [const { None }; 2] }; 3];
        for (i, pair) in FAST_PROGRAMS.iter().enumerate() {
            for (j, code) in pair.iter().enumerate() {
                match Pass::with_buffers(&device, code, WORDS, 2, 6, [4, 2]) {
                    Ok(pass) => built[i][j] = Some(pass),
                    Err(why) => {
                        tracing::warn!("the fog's fast carry: failed to precompile program ({i},{j}): {why}");
                        return;
                    }
                }
            }
        }
        let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
        kept.fast_passes = built;
        drop(kept);
        FAST_WARM_READY.store(true, Release);
        tracing::info!("the fog's fast carry: all 6 programs precompiled off-thread");
    });
    if let Err(e) = spawned {
        tracing::warn!("the fog's fast carry: no thread to precompile programs: {e}");
    }
}

fn fast_wanted_with(in_place: bool, works: bool, dxil_ready: bool, warm_ready: bool) -> bool {
    in_place && works && dxil_ready && warm_ready
}

fn fast_wanted(device: &ID3D12Device) -> bool {
    if !fast_wanted_with(
        crate::engine::parts::FOG_CARRY_FAST.is_in_place(),
        crate::engine::parts::FOG_CARRY_FAST.works(),
        fast_ready(),
        true,
    ) {
        return false;
    }
    let ready = FAST_WARM_READY.load(Acquire);
    if !ready {
        start_fast_warm(device);
    }
    fast_wanted_with(true, true, true, ready)
}

/// Periodic status line for `XIAOHU_NATIVE_PC_FOG_CARRY_FAST`.
pub(crate) fn carry_fast_line() -> Option<String> {
    format_carry_fast_line(
        crate::engine::parts::FOG_CARRY_FAST.is_in_place(),
        FAST_STATS.each_ref().map(|n| n.swap(0, Relaxed)),
    )
}

fn format_carry_fast_line(in_place: bool, [fk, fc, sk, sc]: [u64; 4]) -> Option<String> {
    if !in_place || fk + fc + sk + sc == 0 {
        return None;
    }
    Some(format!(
        "the fog's fast carry: {fc} fast carries, {fk} fast keeps ({sc} stock carries, {sk} stock keeps; XIAOHU_NATIVE_PC_FOG_CARRY_FAST)"
    ))
}

struct Kept {
    passes: [[Option<Pass>; 2]; 3],
    fast_passes: [[Option<Pass>; 2]; 3],
    /// Of the pictures, and of the volumes.
    rooms: [Option<Room>; 2],
    left: Vec<(Instant, Room)>,
    /// How large what lies in each was.
    sizes: [[u32; 3]; 2],
    /// The last frame something was put aside in, whether it used the interleaved fast layout, and how often each of the three was kept.
    frame: u64,
    frame_fast: bool,
    ends: [u32; 3],
}
// SAFETY: D3D12's objects are free-threaded.
unsafe impl Send for Kept {}

static KEPT: Mutex<Kept> = Mutex::new(Kept {
    passes: [const { [const { None }; 2] }; 3],
    fast_passes: [const { [const { None }; 2] }; 3],
    rooms: [const { None }; 2],
    left: Vec::new(),
    sizes: [[0; 3]; 2],
    frame: 0,
    frame_fast: false,
    ends: [0; 3],
});

/// Somebody will want frames to rest.
pub(crate) fn asks() {
    ASKED.store(true, Release);
}

/// What the frame that is recorded next does. (Said by the title's update before it has the frame recorded.)
pub(crate) fn frame(chosen: Chosen) {
    CHOSEN.store(chosen as u8, Release);
    NUMBER.fetch_add(1, AcqRel);
}

/// How many frames what was put aside is good for.
const OLDEST: u64 = 16;

fn whole(ends: [u32; 3], frame: u64, now: u64) -> bool {
    ends == [1; 3] && now.wrapping_sub(frame) <= OLDEST
}

/// Whether the next frame could rest.
pub(crate) fn ready() -> bool {
    let kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    whole(kept.ends, kept.frame, NUMBER.load(Acquire)) && !STOPPED.load(Relaxed)
}

/// Whether a failure in a frame at rest stopped the fog from resting for the remainder of this run.
pub(crate) fn stopped() -> bool {
    STOPPED.load(Relaxed)
}

pub(super) fn chosen() -> Chosen {
    [Chosen::Runs, Chosen::Keeps, Chosen::Rests][usize::from(CHOSEN.load(Acquire)).min(2)]
}

/// Whether the program of this sum is of the fog. (None is, while nobody asks.)
pub(super) fn of(hash: u64) -> Option<Fog> {
    if ASKED.load(Relaxed) { known(hash) } else { None }
}

fn known(hash: u64) -> Option<Fog> {
    match ENDS.iter().find(|(of, _)| *of == hash) {
        Some((_, of)) => Some(Fog::Ends(*of)),
        None => MARCHES.binary_search(&hash).is_ok().then_some(Fog::Marches),
    }
}

fn stops(why: &str) {
    if !STOPPED.swap(true, Relaxed) {
        tracing::warn!("the fog rests no more in this run: {why}");
    }
}

/// Bytes for what lies in the room of the pictures (`fog_rest.hlsl` has eight words for each point), and in that of the volumes (two for each cell).
fn bytes_for(picture: bool, [width, height, deep]: [u32; 3]) -> u64 {
    let each: u64 = if picture { 32 } else { 8 };
    each * u64::from(width) * u64::from(height) * u64::from(deep) + LOOKED_THROUGH
}

/// Whether the card's programs may read what they write in these formats.
fn reads_what_it_writes(device: &ID3D12Device) -> bool {
    [VEIL, LIGHT, GLOW].into_iter().all(|format| {
        let mut says = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: format, ..Default::default() };
        // SAFETY: a plain question, with room for its answer.
        let asked = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut says).cast(), size_of_val(&says) as u32) };
        asked.is_ok() && says.Support2.0 & D3D12_FORMAT_SUPPORT2_UAV_TYPED_LOAD.0 != 0
    })
}

/// What one of the three has bound.
struct Bound {
    size: [u32; 3],
    reads: Vec<Arc<Tex>>,
    writes: Vec<(Arc<Tex>, DXGI_FORMAT)>,
    buffers: [u64; 4],
}

/// Why a fog pass could not run: a render-size change invalidates what was kept without stopping the whole run.
enum Failed {
    Resized(String),
    Other(String),
}

impl Failed {
    fn into_string(self) -> String {
        match self {
            Failed::Resized(why) | Failed::Other(why) => why,
        }
    }
}

/// Invalidates `ends` when a carry sees a different texture size than what was kept, returning `true` on mismatch.
fn invalidate_on_resize(ends: &mut [u32; 3], kept: [u32; 3], now: [u32; 3]) -> bool {
    if kept != now {
        *ends = [0; 3];
        true
    } else {
        false
    }
}

impl Recorder {
    /// Behind one of the three, in a frame before one at rest: what it wrote is put aside.
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], right behind it, with nothing more to come into its list.
    pub(super) unsafe fn keeps_fog(&mut self, pipe: Pipe, of: Of) {
        // SAFETY: the caller's.
        if let Err(why) = unsafe { self.fog_goes(pipe, of, false) } {
            static SAID: Once = Once::new();
            SAID.call_once(|| tracing::warn!("the fog does not rest for now: {}", why.into_string()));
        }
    }

    /// In the place of one of the three, in a frame at rest: what was put aside is written where everything is now. (If that cannot be, the fog stays as it was for
    /// this one frame.)
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], behind [`Recorder::arguments`]; nothing more comes into its list.
    pub(super) unsafe fn carries_fog(&mut self, pipe: Pipe, of: Of) {
        // SAFETY: the caller's.
        match unsafe { self.fog_goes(pipe, of, true) } {
            Ok(()) => {}
            Err(Failed::Resized(why)) => {
                tracing::info!("the fog did not carry over on a size change (will keep anew): {why}");
            }
            Err(Failed::Other(why)) => stops(&why),
        }
    }

    /// # Safety
    /// As [`Self::keeps_fog`].
    unsafe fn fog_bound(&mut self, pipe: Pipe, of: Of) -> Result<Bound, String> {
        if pipe != Pipe::Compute {
            return Err("it is recorded for the second queue".into());
        }
        let r = self.shared();
        let mut texture = |(slot, entry): Place| {
            // SAFETY: the caller's.
            match unsafe { self.says(pipe, slot, entry) } {
                Some(Says::Shader { resource, .. } | Says::Unordered { resource, .. }) => r.textures.get(resource.object),
                _ => None,
            }
            .ok_or_else(|| format!("no texture at {slot}, {entry}"))
        };
        let (reads, writes) = match of {
            Of::Picture => {
                let reads = FAR.into_iter().map(&mut texture).collect::<Result<Vec<_>, _>>()?;
                (reads, PICTURES.into_iter().map(|(place, format)| Ok((texture(place)?, format))).collect::<Result<Vec<_>, String>>()?)
            }
            Of::Veil => (Vec::new(), vec![(texture(VOLUME)?, VEIL)]),
            Of::Glow => (Vec::new(), vec![(texture(VOLUME)?, GLOW)]),
        };
        let shape = |t: &Tex| [t.title.width as u32, t.title.height, if t.title.volume() { t.title.depth } else { 1 }];
        let size = shape(&writes[0].0);
        if reads.iter().chain(writes.iter().map(|(t, _)| t)).any(|t| shape(t) != size) || (size[2] > 1) == (of == Of::Picture) {
            return Err(format!("its textures are not of one size: {size:?} and others"));
        }
        if let Some((t, format)) = writes.iter().find(|(t, format)| t.view_format(format.0 as u32, true, 0) != Some(format.0 as u32)) {
            return Err(format!("a texture of format {} is not seen as {}", t.format, format.0));
        }
        let eye = if of == Of::Picture { EYE_OF_THE_PICTURE } else { EYE_OF_A_VOLUME };
        let places = [Some(eye), Some(GRID), (of == Of::Picture).then_some(SCALES), (of == Of::Picture).then_some(VIEW)];
        let mut buffers = [0; 4];
        for (at, place) in buffers.iter_mut().zip(places) {
            if let Some((slot, entry)) = place {
                // SAFETY: the caller's.
                *at = unsafe { self.card_address_said(pipe, slot, entry) }.ok_or_else(|| format!("no buffer at {slot}, {entry}"))?;
            }
        }
        Ok(Bound { size, reads, writes, buffers })
    }

    /// # Safety
    /// As [`Self::keeps_fog`] or [`Self::carries_fog`].
    unsafe fn fog_goes(&mut self, pipe: Pipe, of: Of, carries: bool) -> Result<(), Failed> {
        // SAFETY: the caller's.
        let bound = unsafe { self.fog_bound(pipe, of) }.map_err(Failed::Other)?;
        let device = self.shared().device.clone();
        let all: Vec<_> = bound.reads.iter().chain(bound.writes.iter().map(|(t, _)| t)).cloned().collect();
        let mut done = Err(Failed::Other("there is no list".to_owned()));
        // SAFETY: the caller's.
        unsafe {
            self.aside(&all, |list| {
                done = record(&device, list, of, carries, &bound);
            })
        };
        done
    }
}

/// Global barrier before a fast fog carry/keep dispatch: flushes prior shader UAV writes, UAV clears, and copies
/// into compute reads/writes without mixing layout-exclusive texture accesses (`RENDER_TARGET` / `DEPTH_STENCIL_WRITE`)
/// into a `D3D12_GLOBAL_BARRIER` (which violates Enhanced Barriers rules and makes `list.Close()` fail with `E_INVALIDARG`).
/// Render targets and depth textures are already transitioned to `COMMON` by `Tracker::leave()` + `open()` before `aside()`.
fn fog_global_before() -> D3D12_GLOBAL_BARRIER {
    D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_ALL_SHADING
            | D3D12_BARRIER_SYNC_CLEAR_UNORDERED_ACCESS_VIEW
            | D3D12_BARRIER_SYNC_COPY,
        SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS | D3D12_BARRIER_ACCESS_COPY_DEST,
        AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS | D3D12_BARRIER_ACCESS_SHADER_RESOURCE | D3D12_BARRIER_ACCESS_CONSTANT_BUFFER,
    }
}

/// Global barrier after a fast fog carry/keep dispatch: publishes compute UAV writes to subsequent shaders and copies.
fn fog_global_after() -> D3D12_GLOBAL_BARRIER {
    D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        SyncAfter: D3D12_BARRIER_SYNC_ALL_SHADING | D3D12_BARRIER_SYNC_COPY,
        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        AccessAfter: D3D12_BARRIER_ACCESS_SHADER_RESOURCE
            | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
            | D3D12_BARRIER_ACCESS_COPY_SOURCE
            | D3D12_BARRIER_ACCESS_COPY_DEST,
    }
}

/// Batched pre-dispatch compute barrier: avoids full `SYNC_ALL` + RTAS stalls and combines unique write-target layout transitions into one call.
fn fog_barrier_before(list: &ID3D12GraphicsCommandList7, writes: &[(Arc<Tex>, DXGI_FORMAT)]) {
    let resources: Vec<&ID3D12Resource> = writes.iter().map(|(t, _)| &t.resource).collect();
    fog_barrier_before_resources(list, &resources);
}

fn fog_barrier_before_resources(list: &ID3D12GraphicsCommandList7, resources: &[&ID3D12Resource]) {
    let global = fog_global_before();
    let mut seen = Vec::with_capacity(resources.len());
    let textures: Vec<D3D12_TEXTURE_BARRIER> = resources
        .iter()
        .copied()
        .filter(|&r| {
            let raw = windows::core::Interface::as_raw(r) as usize;
            if seen.contains(&raw) {
                false
            } else {
                seen.push(raw);
                true
            }
        })
        .map(|r| D3D12_TEXTURE_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_ALL,
            SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
            AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            LayoutBefore: D3D12_BARRIER_LAYOUT_COMMON,
            LayoutAfter: D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
            // SAFETY: each resource lives in `resources` for the duration of `list.Barrier`; `ManuallyDrop` does not release it.
            pResource: unsafe { std::mem::transmute_copy(r) },
            Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
            Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
        })
        .collect();
    let groups = [
        D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &global } },
        D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: textures.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: textures.as_ptr() },
        },
    ];
    let slice = if textures.is_empty() { &groups[..1] } else { &groups[..] };
    // SAFETY: open graphics command list (`Pipe::Compute`); `global` and `textures` stay alive through the call.
    unsafe { list.Barrier(slice) };
}

/// Batched post-dispatch compute barrier: transitions unique write targets back to `COMMON` and publishes UAV writes to subsequent shaders/copies without RTAS sync.
fn fog_barrier_after(list: &ID3D12GraphicsCommandList7, writes: &[(Arc<Tex>, DXGI_FORMAT)]) {
    let resources: Vec<&ID3D12Resource> = writes.iter().map(|(t, _)| &t.resource).collect();
    fog_barrier_after_resources(list, &resources);
}

fn fog_barrier_after_resources(list: &ID3D12GraphicsCommandList7, resources: &[&ID3D12Resource]) {
    let global = fog_global_after();
    let mut seen = Vec::with_capacity(resources.len());
    let textures: Vec<D3D12_TEXTURE_BARRIER> = resources
        .iter()
        .copied()
        .filter(|&r| {
            let raw = windows::core::Interface::as_raw(r) as usize;
            if seen.contains(&raw) {
                false
            } else {
                seen.push(raw);
                true
            }
        })
        .map(|r| D3D12_TEXTURE_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
            SyncAfter: D3D12_BARRIER_SYNC_ALL,
            AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
            LayoutBefore: D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
            LayoutAfter: D3D12_BARRIER_LAYOUT_COMMON,
            // SAFETY: each resource lives in `resources` for the duration of `list.Barrier`; `ManuallyDrop` does not release it.
            pResource: unsafe { std::mem::transmute_copy(r) },
            Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
            Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
        })
        .collect();
    let groups = [
        D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &global } },
        D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: textures.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: textures.as_ptr() },
        },
    ];
    let slice = if textures.is_empty() { &groups[..1] } else { &groups[..] };
    // SAFETY: open graphics command list (`Pipe::Compute`); `global` and `textures` stay alive through the call.
    unsafe { list.Barrier(slice) };
}

/// One run of ours; all textures are at home, before and after.
fn record(device: &ID3D12Device, list: &ID3D12GraphicsCommandList7, of: Of, carries: bool, bound: &Bound) -> Result<(), Failed> {
    super::clock::part(if carries { "the fog, carried over" } else { "the fog, put aside" });
    let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    let kept = &mut *kept;
    kept.left.retain(|(since, _)| since.elapsed() < Duration::from_secs(5));
    let (picture, now) = (of == Of::Picture, NUMBER.load(Acquire));
    let room = usize::from(!picture);
    if carries {
        if invalidate_on_resize(&mut kept.ends, kept.sizes[room], bound.size) {
            return Err(Failed::Resized(format!("it is {:?} large and was {:?}", bound.size, kept.sizes[room])));
        }
    } else {
        if kept.frame != now {
            (kept.frame, kept.ends) = (now, [0; 3]);
            // Latch layout once per kept frame so Picture and Volume always agree even on live `PC_PARTS` toggles.
            kept.frame_fast = fast_wanted(device);
        }
        let bytes = bytes_for(picture, bound.size);
        if kept.rooms[room].as_ref().is_some_and(|room| room.bytes < bytes) {
            kept.left.extend(kept.rooms[room].take().map(|old| (Instant::now(), old)));
        }
        if kept.rooms[room].is_none() {
            if !reads_what_it_writes(device) {
                return Err(Failed::Other("this card's programs cannot read what they write in its formats".into()));
            }
            kept.rooms[room] = Some(Room { bytes, buffer: super::sheet::buffer(device, bytes, D3D12_HEAP_TYPE_DEFAULT).map_err(Failed::Other)? });
        }
        kept.sizes[room] = bound.size;
    }
    let use_fast = kept.frame_fast && fast_ready();
    let (slot, code) = if use_fast {
        (&mut kept.fast_passes[of as usize][usize::from(carries)], FAST_PROGRAMS[of as usize][usize::from(carries)])
    } else {
        (&mut kept.passes[of as usize][usize::from(carries)], PROGRAMS[of as usize][usize::from(carries)])
    };
    if slot.is_none() {
        *slot = Some(Pass::with_buffers(device, code, WORDS, 2, 6, [4, 2]).map_err(Failed::Other)?);
    }
    let Some(pass) = slot else { return Err(Failed::Other("no program".into())) };
    // SAFETY: a live buffer of ours.
    let at = |room: usize| kept.rooms[room].as_ref().map_or(0, |room| unsafe { room.buffer.GetGPUVirtualAddress() });
    let ([width, height, deep], volume) = (bound.size, kept.sizes[1]);
    let begins = bound.buffers.map(|at| (at % 16) as u32);
    // (The volume the picture's fog is looked up in, where the title's march went less far than now.)
    let constants = [width, height, volume[0], volume[1], volume[2], begins[0], begins[1], begins[2], begins[3]];
    let given = bound.buffers.map(|at| at & !15);
    let buffers = [given[0], given[1], given[2], given[3], at(room), if picture && carries { at(1) } else { 0 }];
    let reads: Vec<Option<Seen>> = (0..2).map(|n| bound.reads.get(n).map(|t| (&t.resource, plain(DXGI_FORMAT(t.format as i32))))).collect();
    let writes: Vec<Seen> = (0..6).map(|n| bound.writes.get(n).unwrap_or(&bound.writes[0])).map(|(t, format)| (&t.resource, *format)).collect();
    if use_fast {
        fog_barrier_before(list, &bound.writes);
        pass.run_deep(device, list, &constants, &reads, &writes, &buffers, [width.div_ceil(8), height.div_ceil(8), deep]);
        fog_barrier_after(list, &bound.writes);
    } else {
        rays::barrier(list);
        bound.writes.iter().for_each(|(t, _)| turn(list, &t.resource, Is::Home, Is::Written));
        pass.run_deep(device, list, &constants, &reads, &writes, &buffers, [width.div_ceil(8), height.div_ceil(8), deep]);
        bound.writes.iter().for_each(|(t, _)| turn(list, &t.resource, Is::Written, Is::Home));
        rays::barrier(list);
    }
    let stat = usize::from(!use_fast) * 2 + usize::from(carries);
    FAST_STATS[stat].fetch_add(1, Relaxed);
    if !carries {
        kept.ends[of as usize] += 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_program_is_known_once() {
        assert!(MARCHES.windows(2).all(|two| two[0] < two[1]));
        assert!(ENDS.iter().all(|(hash, _)| MARCHES.binary_search(hash).is_err()));
        assert_eq!(known(ENDS[1].0), Some(Fog::Ends(Of::Picture)));
        // CS_Gather_Classified_2 and _3, the dearest of them on an RTX 4070.
        assert_eq!([0x8bbc_bda6_008e_aa37, 0x915e_d81e_a580_a276].map(known), [Some(Fog::Marches); 2]);
        assert_eq!((known(0x2dc3_64df_5d32_78b8), of(ENDS[0].0)), (None, None));
    }

    #[test]
    fn nothing_rests_before_a_frame_had_each_of_the_three_once_and_not_long_after() {
        assert!(whole([1; 3], 100, 101) && whole([1; 3], 100, 100 + OLDEST) && !whole([1; 3], 100, 100 + OLDEST + 1));
        assert!([[1, 1, 0], [1, 2, 1], [0; 3]].into_iter().all(|ends| !whole(ends, 100, 101)));
        assert!(!ready());
    }

    #[test]
    fn there_is_room_for_every_point_and_cell_and_the_camera_behind_them() {
        assert_eq!(bytes_for(true, [642, 360, 1]), 32 * 642 * 360 + 64);
        assert_eq!(bytes_for(false, [107, 60, 68]), 8 * 107 * 60 * 68 + 64);
        for (n, chosen) in [Chosen::Runs, Chosen::Keeps, Chosen::Rests].into_iter().enumerate() {
            assert_eq!(chosen as usize, n);
        }
    }

    #[test]
    fn our_programs_are_some() {
        for program in PROGRAMS.iter().flatten() {
            assert!(program.starts_with(b"DXBC") && u32::from_le_bytes(program[24..28].try_into().unwrap()) as usize == program.len());
        }
    }

    #[test]
    fn size_mismatch_invalidates_kept_without_stopping() {
        let mut ends = [1; 3];
        assert!(!invalidate_on_resize(&mut ends, [642, 360, 1], [642, 360, 1]));
        assert_eq!(ends, [1; 3]);
        assert!(invalidate_on_resize(&mut ends, [642, 360, 1], [744, 416, 1]));
        assert_eq!(ends, [0; 3]);
        assert!(!whole(ends, 100, 101));
    }

    #[test]
    fn valid_dxil_accepts_compiled_and_rejects_empty_placeholders() {
        assert!(!valid_dxil(&[]));
        assert!(!valid_dxil(b"DXBC"));
        for program in PROGRAMS.iter().flatten() {
            assert!(valid_dxil(program));
        }
        // Fast shader binaries either are all compiled DXBC or contain empty placeholders; `fast_ready` must never panic.
        let all_valid = FAST_PROGRAMS.iter().flatten().all(|code| valid_dxil(code));
        assert_eq!(fast_ready(), all_valid);
    }

    #[test]
    fn carry_fast_line_reports_only_when_in_place_and_active() {
        assert_eq!(format_carry_fast_line(false, [3, 6, 0, 0]), None);
        assert_eq!(format_carry_fast_line(true, [0, 0, 0, 0]), None);
        let s = format_carry_fast_line(true, [12, 24, 3, 6]).unwrap();
        assert!(s.contains("24 fast carries, 12 fast keeps") && s.contains("6 stock carries, 3 stock keeps"), "{s}");
    }

    #[test]
    fn fast_fog_global_barriers_avoid_layout_exclusive_accesses() {
        let exclusive_access = D3D12_BARRIER_ACCESS_RENDER_TARGET
            | D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE
            | D3D12_BARRIER_ACCESS_DEPTH_STENCIL_READ
            | D3D12_BARRIER_ACCESS_RESOLVE_DEST
            | D3D12_BARRIER_ACCESS_RESOLVE_SOURCE
            | D3D12_BARRIER_ACCESS_SHADING_RATE_SOURCE;
        let exclusive_sync = D3D12_BARRIER_SYNC_RENDER_TARGET | D3D12_BARRIER_SYNC_DEPTH_STENCIL;
        let allowed_access = D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
            | D3D12_BARRIER_ACCESS_SHADER_RESOURCE
            | D3D12_BARRIER_ACCESS_COPY_SOURCE
            | D3D12_BARRIER_ACCESS_COPY_DEST
            | D3D12_BARRIER_ACCESS_CONSTANT_BUFFER;
        for b in [fog_global_before(), fog_global_after()] {
            assert_eq!((b.AccessBefore.0 | b.AccessAfter.0) & exclusive_access.0, 0);
            assert_eq!((b.SyncBefore.0 | b.SyncAfter.0) & exclusive_sync.0, 0);
            assert_eq!((b.AccessBefore.0 | b.AccessAfter.0) & !allowed_access.0, 0);
            assert!(b.SyncBefore.0 != 0 && b.SyncAfter.0 != 0 && b.AccessBefore.0 != 0 && b.AccessAfter.0 != 0);
        }
    }

    #[test]
    fn fast_wanted_waits_for_off_thread_precompile() {
        assert!(!fast_wanted_with(true, true, true, false));
        assert!(fast_wanted_with(true, true, true, true));
        assert!(!fast_wanted_with(false, true, true, true));
        assert!(!fast_wanted_with(true, false, true, true));
        assert!(!fast_wanted_with(true, true, false, true));
    }

    #[test]
    fn fast_fog_barriers_close_on_real_command_list() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let tex = crate::render::passes::texture(&gpu.device, [8, 8], VEIL).expect("uav texture");
        gpu.run(|list| {
            fog_barrier_before_resources(list, &[&tex, &tex]);
            fog_barrier_after_resources(list, &[&tex, &tex]);
        });
    }
}