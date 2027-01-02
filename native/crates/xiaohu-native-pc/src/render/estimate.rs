//! Light in the place of what rays would find, while nothing is built for them (`docs/PC_RENDER.md`, "Without rays").
//!
//! The engine asks rays for the light that comes from walls and floors, for what is reflected where the screen does not show it, and for the light in
//! the air of a room. Without structures they find nothing, and its programs leave the sky's light everywhere or none. Right after such a program a
//! pass of ours puts an estimate there: the light the surfaces on the screen sent out in the frame before, in 64x36 cells, gathered at 160x90 points
//! by how much of what is around each they cover.
//!
//! All of this, and where the programs have what is needed, is from Xiaohu Native's `ambient.rs`, `mirror.rs` and `light_records.rs` (GPL-3.0-or-later;
//! that a stand-in can be put there is a find of one of its contributors).
use std::sync::OnceLock;
use std::sync::atomic::AtomicU32;

use xiaohu_native_game::settings::Light;

use super::cover::Cover;
use super::estimate_hier::Hier;
use super::estimate_quick::Quick;
use super::*;
use crate::engine::parts::{AIR_LAMPS, ESTIMATE_HALF, ESTIMATE_RAISE_FAST, ESTIMATE_REST, ESTIMATE_SHARED, LIGHT_BEHIND, REFLECT_ROOM, REFLECT_SKY, ROOM_BY_SIGHT, ROOM_CONTRAST, ROOM_GRAINS, ROOM_SHINE, SHINE_ONCE, SKY_GUARD, SKY_LIGHT, SKY_SHADE};
use crate::render::desc::Pipeline;
use crate::render::decode::pc_format;
use crate::render::far_lit;
use crate::render::history_rest;
use crate::render::rays::own_buffer;

/// Pure guard behind [`Recorder::estimate_overwrites_diffuse`].
pub(in crate::render) fn estimate_overwrites(without_rays: bool, share: f32, neutral: f32, keeps_sky: bool, ready: bool, has_passes: bool) -> bool {
    without_rays && share > 0.0 && neutral == 0.0 && !keeps_sky && ready && has_passes
}

/// What a program of the engine's does that something of ours follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    /// Gives each surface the light of the probes, and what it reflects of that where no ray is sent for it.
    Gathers,
    /// Has the light of surfaces that comes from others ready.
    Resolves,
    /// Keeps the light the visible surfaces send out.
    Keeps,
    /// Adds the lamps' light to what the air scatters.
    Air,
    /// The same for what one sees through, and particles.
    Transparent,
    /// Gives rays of reflections that found nothing the sky's light.
    Misses,
    /// Measures light at places of the engine's choosing.
    Measures,
    /// Makes the mask of a mirror's view from its colours.
    MirrorColours,
    /// Draws the sky into a mirror's view, when all else in it is lit.
    MirrorSky,
}

/// By the sums of their programs ([`crate::render::created::hash`]).
pub(super) const ROLES: [(u64, Role); 15] = [
    // (It has two forms for two kinds of tiles of the same pictures, 2dc364df5d3278b8 and this one, which comes right behind the other in every frame.)
    (0x940c_2635_dc13_12f4, Role::Gathers),
    (0x2fc5_d11e_ce80_c884, Role::Resolves),
    (0x34fb_51b8_a031_2e82, Role::Resolves),
    (0x5053_352a_c437_0ca1, Role::Resolves),
    (0x2bed_88a0_3a2f_5558, Role::Resolves),
    (0xcf76_6305_7382_2d04, Role::Resolves),
    (0x3b4f_6eb5_edb7_9848, Role::Resolves),
    (0xe6d8_226a_6870_f577, Role::Keeps),
    (0xb7de_1a80_5fbb_ac3c, Role::Air),
    (0x0b92_2bb7_5dab_88ed, Role::Transparent),
    (0x06bb_6e72_8c7c_99bf, Role::Misses),
    (0xb957_ea3d_2463_8c72, Role::Measures),
    (0x12ac_f5ee_639f_2bd7, Role::MirrorColours),
    (0x61e9_8125_98bd_0254, Role::MirrorColours),
    (0xb40b_64d9_7932_f31d, Role::MirrorSky),
];

pub(crate) fn role_of(of: &Pipeline) -> Option<Role> {
    let hash = of.compute.or(of.pixel)?;
    ROLES.iter().find(|r| r.0 == hash).map(|r| r.1)
}

/// The engine's root parameter and the entry of its table where a program has a view.
type Place = (u8, u32);
/// What the program writes that a pass of ours goes over.
fn written(role: Role) -> Place {
    (1, match role {
        Role::Resolves => 22,
        Role::Keeps => 2,
        Role::Air => 4,
        Role::Transparent | Role::Measures => 3,
        _ => 13,
    })
}
/// What the program of [`Role::Gathers`] writes: the light of the probes, and what is reflected of it, the second for what has two kinds of shine.
const PROBES: Place = (1, 15);
const SHINES: [Place; 2] = [(1, 12), (1, 13)];
/// The picture's depth, for the program of [`Role::Misses`].
const DEPTH_OF_MISSES: Place = (0, 125);
/// What the first root constant of that program says its rays are from; from 2 on it is water, which keeps its sky.
const OPAQUE: u32 = 0;
const SEEN_THROUGH: u32 = 1;
/// The bytes of one place's light, and by how much more than the light around it is lit: with less a phone's screen is dark.
const MEASURED: u64 = 56;
const MEASURED_TIMES: f32 = 3.0;

/// The player's choices, as the bits of floats.
struct Choices {
    share: AtomicU32,
    neutral: AtomicU32,
    reflections: AtomicU32,
    air: AtomicU32,
    mirror: AtomicU32,
}
static CHOICES: Choices = Choices {
    share: AtomicU32::new(0.8f32.to_bits()),
    neutral: AtomicU32::new(0),
    reflections: AtomicU32::new(0),
    air: AtomicU32::new(1f32.to_bits()),
    mirror: AtomicU32::new(1f32.to_bits()),
};

/// The player chooses (nothing: as it usually is). They count from the next frame on, and only without rays.
pub(crate) fn set(of: Light, value: Option<f64>) {
    let (to, usual, most) = match of {
        Light::Estimate => (&CHOICES.share, 0.8, 4.0),
        Light::Neutral => (&CHOICES.neutral, 0.0, 2.0),
        Light::Reflections => (&CHOICES.reflections, 0.0, 1.0),
        Light::Air => (&CHOICES.air, 1.0, 16.0),
        Light::Mirror => (&CHOICES.mirror, 1.0, 16.0),
        _ => return,
    };
    let value = value.filter(|v| v.is_finite()).map_or(usual, |v| v as f32).clamp(0.0, most);
    to.store(value.to_bits(), Relaxed);
}

/// Of one moment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Wanted {
    pub(super) share: f32,
    pub(super) neutral: f32,
    pub(super) reflections: f32,
    pub(super) air: f32,
    pub(super) mirror: f32,
}

impl Wanted {
    pub(super) fn now() -> Wanted {
        let of = |v: &AtomicU32| f32::from_bits(v.load(Relaxed));
        let c = &CHOICES;
        Wanted { share: of(&c.share), neutral: of(&c.neutral), reflections: of(&c.reflections), air: of(&c.air), mirror: of(&c.mirror) }
    }

    /// Whether anything of ours follows the engine's program.
    fn follows(&self, role: Role) -> bool {
        match role {
            Role::Resolves | Role::Transparent | Role::Measures => self.share > 0.0,
            // (With one light everywhere nobody gathers points.)
            Role::Gathers => self.share > 0.0 && self.neutral == 0.0,
            Role::Keeps => self.share > 0.0 || self.reflections > 0.0,
            Role::Air => self.share > 0.0 && self.air > 0.0,
            Role::Misses => self.reflections > 0.0,
            Role::MirrorColours | Role::MirrorSky => self.share > 0.0 && self.mirror > 0.0,
        }
    }
}

/// How much of the sky a reflection keeps with [`REFLECT_ROOM`]; it is made no brighter than the light around first.
const SKY_KEPT: f32 = 0.5;

/// The share of the light around that is reflected in a room with [`REFLECT_SKY`], as Classic has it.
const ROOM_REFLECTED: f32 = 0.75;

/// How much of the light from behind the eye, which the picture does not show, is made up for with [`LIGHT_BEHIND`].
const BEHIND: f32 = 0.6;

/// What goes over what the engine's program of [`Role::Misses`] leaves.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Over {
    /// The light around: its share and that of the sky, and whether the points are gathered for it.
    Light([f32; 2], bool),
    /// The sky where it reaches the place, the light around in rooms (`shaders/estimate_open.hlsl`), with the bits `reflect_open` takes.
    Sky(u32),
}

/// That for the surfaces of `layer`. None: that program is left out, or the sky stays as it is. With `room` ([`REFLECT_ROOM`]) and `sky` ([`REFLECT_SKY`],
/// whose programs are there) the points are those of the last resolve, a frame old at most. What one sees through has the second alone, which leaves the
/// places of its image empty that nothing is in.
fn over_misses(wanted: &Wanted, layer: u32, room: bool, sky: bool) -> Option<Over> {
    let estimated = wanted.share > 0.0 && wanted.neutral == 0.0;
    match layer {
        OPAQUE | SEEN_THROUGH if wanted.reflections > 0.0 => Some(Over::Light([wanted.reflections, 0.0], true)),
        OPAQUE if sky && estimated => Some(Over::Sky(if room { 2 } else { 0 })),
        SEEN_THROUGH if sky && estimated => Some(Over::Sky(1)),
        OPAQUE if room && estimated => Some(Over::Light([wanted.share, SKY_KEPT], false)),
        _ => None,
    }
}

/// Ours, in the order of [`CODE`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Keep,
    Mean,
    Place,
    Gather,
    GatherMore,
    Raise,
    Air,
    Reflect,
    Bound,
    Neutral,
    Nothing,
    Measured,
    RaiseShared,
    OpenSky,
    SkyMeter,
    ReflectOpen,
    RaiseOpen,
    TellRooms,
    HoldShine,
    SkyCover,
    SkyCoverWide,
    TellInside,
    HoldInside,
    TellPicture,
    HoldShineOnce,
    GatherHalf,
    HoldGrains,
    RaiseSharedFast,
}
const CODE: [&[u8]; 12] = [
    include_bytes!("../../shaders/estimate_keep.dxil"),
    include_bytes!("../../shaders/estimate_mean.dxil"),
    include_bytes!("../../shaders/estimate_place.dxil"),
    include_bytes!("../../shaders/estimate_gather.dxil"),
    include_bytes!("../../shaders/estimate_gather_more.dxil"),
    include_bytes!("../../shaders/estimate_raise.dxil"),
    include_bytes!("../../shaders/estimate_clear_air.dxil"),
    include_bytes!("../../shaders/estimate_reflect_light.dxil"),
    include_bytes!("../../shaders/estimate_bound_light.dxil"),
    include_bytes!("../../shaders/estimate_neutral.dxil"),
    include_bytes!("../../shaders/estimate_nothing.dxil"),
    include_bytes!("../../shaders/estimate_measured.dxil"),
];
/// Compiled from `raise_shared` in `shaders/estimate.hlsl`; empty until somebody compiles it.
const CODE_SHARED: &[u8] = include_bytes!("../../shaders/estimate_raise_shared.dxil");
/// Compiled from `shaders/estimate_open.hlsl`, in the order of [`OPEN`]; empty until somebody compiles them.
const CODE_OPEN: [&[u8]; 4] = [
    include_bytes!("../../shaders/estimate_open_sky.dxil"),
    include_bytes!("../../shaders/estimate_sky_meter.dxil"),
    include_bytes!("../../shaders/estimate_reflect_open.dxil"),
    include_bytes!("../../shaders/estimate_raise_open.dxil"),
];
const OPEN: [Part; 4] = [Part::OpenSky, Part::SkyMeter, Part::ReflectOpen, Part::RaiseOpen];
/// Compiled from `shaders/estimate_shine.hlsl`, in the order of [`SHINE`].
const CODE_SHINE: [&[u8]; 2] = [include_bytes!("../../shaders/estimate_tell_rooms.dxil"), include_bytes!("../../shaders/estimate_hold_shine.dxil")];
const SHINE: [Part; 2] = [Part::TellRooms, Part::HoldShine];
/// Compiled from `shaders/estimate_inside.hlsl`, in the order of [`SIGHT`]; empty until somebody compiles them.
const CODE_SIGHT: [&[u8]; 2] = [include_bytes!("../../shaders/estimate_tell_inside.dxil"), include_bytes!("../../shaders/estimate_hold_inside.dxil")];
const SIGHT: [Part; 2] = [Part::TellInside, Part::HoldInside];
/// Compiled from `sky_cover` and `sky_cover_wide` in `shaders/estimate_open.hlsl`, in the order of [`COVER`]: whether the picture shows a broad cover over each
/// point, and that made wide among the points and held over the frames ([`SKY_GUARD`]).
const CODE_COVER: [&[u8]; 2] = [include_bytes!("../../shaders/estimate_sky_cover.dxil"), include_bytes!("../../shaders/estimate_sky_cover_wide.dxil")];
const COVER: [Part; 2] = [Part::SkyCover, Part::SkyCoverWide];
/// The same pictures for less: `tell_picture` and `hold_shine_once` of `shaders/estimate_shine.hlsl` ([`SHINE_ONCE`]), and `gather_half` of `shaders/estimate.hlsl`
/// ([`ESTIMATE_HALF`]), in the order of [`LEAN`]. Empty until somebody compiles them.
const CODE_LEAN: [&[u8]; 3] = [
    include_bytes!("../../shaders/estimate_tell_picture.dxil"),
    include_bytes!("../../shaders/estimate_hold_shine_once.dxil"),
    include_bytes!("../../shaders/estimate_gather_half.dxil"),
];
const LEAN: [Part; 3] = [Part::TellPicture, Part::HoldShineOnce, Part::GatherHalf];
/// Compiled from `shaders/estimate_grains.hlsl` ([`ROOM_GRAINS`]); empty until somebody compiles it.
const CODE_GRAINS: &[u8] = include_bytes!("../../shaders/estimate_hold_grains.dxil");
/// Compiled from `shaders/estimate_raise_fast.hlsl` ([`ESTIMATE_RAISE_FAST`]); empty until somebody compiles it.
const CODE_RAISE_FAST: &[u8] = include_bytes!("../../shaders/estimate_raise_shared_fast.dxil");
/// The bit of the fifth word that has `gather_half` take the other half of the points (`OTHER_HALF` in `shaders/estimate.hlsl`).
const OTHER_HALF: u32 = 2;
/// One thread a point, eight by eight in a group.
const COVER_GROUPS: [u32; 2] = [20, 12];
/// The bit of the fifth word that has `reflect_open` and `raise_open` hold the sky's part down under a cover (`GUARDS` in that file).
const GUARDS: u32 = 1;
/// The bit of the fifth word that selects the guarded, hemisphere-weighted sky shade path (`SHADE_GUARDED` in `shaders/estimate_open.hlsl`).
const SHADE_GUARDED: u32 = 4;
/// The bit of the fifth word telling `raise_open` in `SKY_SHADE` mode that `34fb51b8.rested` ran on this frame (`RESTED_SKY` in `shaders/estimate_open.hlsl`).
const RESTED_SKY: u32 = 8;
/// Strength switch for [`SKY_SHADE`] (`0.0` to `1.0`; default `0.35`, about half of `OPEN_KEPT` in `SKY_LIGHT`).
const SKY_SHADE_STRENGTH: &str = "XIAOHU_NATIVE_SKY_SHADE_STRENGTH";
const SKY_SHADE_DEFAULT: f32 = 0.35;
/// Telemetry for [`SKY_SHADE`] since the last log line: `[frames, rested]`.
static SKY_SHADE_COUNTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
const CORNER: &[u8] = include_bytes!("../../shaders/estimate_corner.dxil");
const MIRROR: &[u8] = include_bytes!("../../shaders/estimate_mirror.dxil");

const GATHERED: [(Part, [u32; 2], u32); 3] = [(Part::Place, [8, 9], 1), (Part::Gather, [5, 90], 1), (Part::GatherMore, [450, 1], 1)];

const SKIP_GATHER_MORE: &str = "XIAOHU_NATIVE_ESTIMATE_SKIP_GATHER_MORE";

/// `XIAOHU_NATIVE_ESTIMATE_SKIP_GATHER_MORE=1` (off by default): omit `Part::GatherMore` when
/// gathering points for [`Part::Reflect`], which only reads the base points written by `Place` and
/// `Gather` and never reads the extra-depth slots populated by `GatherMore` (`OTHERS` in
/// `shaders/estimate.hlsl`).
fn skip_gather_more() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on(SKIP_GATHER_MORE))
}

/// Passes to run behind [`Role::Misses`] when the reflection depth buffer is known.
fn reflection_parts(groups: [u32; 2], gathers: bool, skip_gather_more: bool) -> ([(Part, [u32; 2], u32); 4], usize) {
    let reflect = (Part::Reflect, groups, 1);
    match (gathers, skip_gather_more) {
        (false, _) => ([reflect, reflect, reflect, reflect], 1),
        (true, true) => ([GATHERED[0], GATHERED[1], reflect, reflect], 3),
        (true, false) => ([GATHERED[0], GATHERED[1], GATHERED[2], reflect], 4),
    }
}

/// Passes to run behind [`Role::Misses`] for [`Over::Sky`]: `SkyMeter` runs only on the opaque layer of a traced reflection frame. On a frame where
/// `mirror_rest` rests, opaque reflections only list one corner of the screen, so skipping `SkyMeter` keeps the last traced frame's ratio in
/// `points[SKY_SAID].x` instead of collapsing it to zero.
fn sky_miss_parts(layer: u32, groups: [u32; 2], mirror_rests: bool) -> ([(Part, [u32; 2], u32); 2], usize) {
    let reflect = (Part::ReflectOpen, groups, 1);
    if layer == OPAQUE && !mirror_rests {
        ([(Part::SkyMeter, [1, 1], 1), reflect], 2)
    } else {
        ([reflect, reflect], 1)
    }
}

/// Fifth root constant (`count`) bit for [`SKY_GUARD`]: enabled while `guards` is active, except for `RaiseOpen` on a rested screen-probe gather frame
/// (`34fb51b8.rested`). On traced frames `34fb51b8` blends `BLEND` of fresh sky light into `pastLightTex` and `raise_open` scales `was` by
/// `share / (BLEND + (1 - BLEND) * share)` so the fixed point equals `share`; on rested frames `34fb51b8.rested` reprojects `pastLightTex` without adding
/// `BLEND` of new sky light, so re-applying the factor would compound and darken sky light with the rest ratio. `ReflectOpen` always keeps `GUARDS`.
fn guard_bits(guards: bool, raise_open: bool, gather_rested: bool) -> u32 {
    if guards && !(raise_open && gather_rested) { GUARDS } else { 0 }
}

/// Parses `XIAOHU_NATIVE_SKY_SHADE_STRENGTH`: finite values clamped to `0.0..=1.0`, missing or invalid falls back to [`SKY_SHADE_DEFAULT`].
fn parse_sky_shade_strength(raw: Option<&str>) -> f32 {
    raw.and_then(|s| s.trim().parse::<f32>().ok()).filter(|v| v.is_finite()).unwrap_or(SKY_SHADE_DEFAULT).clamp(0.0, 1.0)
}

/// Active strength for [`SKY_SHADE`], read once from [`SKY_SHADE_STRENGTH`].
fn sky_shade_strength() -> f32 {
    static STRENGTH: OnceLock<f32> = OnceLock::new();
    *STRENGTH.get_or_init(|| parse_sky_shade_strength(std::env::var(SKY_SHADE_STRENGTH).ok().as_deref()))
}

/// Fifth root constant (`count`) bits for [`SKY_SHADE`]-only `RaiseOpen`: keeps `GUARDS` on every frame so `covered()` still suppresses newly-covered
/// pixels immediately, and sets `RESTED_SKY` on rested gather frames so `raise_open` does not re-apply the per-traced-frame `BLEND` attenuation.
fn shade_guard_bits(gather_rested: bool) -> u32 {
    GUARDS | SHADE_GUARDED | if gather_rested { RESTED_SKY } else { 0 }
}

/// Second root constant (`other`) passed to `raise_open` behind [`Role::Resolves`]: `1.0` for full [`SKY_LIGHT`]/[`REFLECT_SKY`], the configured strength
/// for [`SKY_SHADE`] alone, and `0.0` otherwise.
fn resolve_sky_other(full_sky: bool, shade_sky: bool, shade_strength: f32) -> f32 {
    if full_sky {
        1.0
    } else if shade_sky {
        shade_strength.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn format_sky_shade_line(frames: u64, rested: u64, strength: f32) -> Option<String> {
    (frames > 0).then(|| {
        format!("sky shade without rays: {frames} frames ({rested} on rested gather) at strength {strength:.2} ({SKY_SHADE_STRENGTH})")
    })
}

/// For the periodic log: how often [`SKY_SHADE`] ran and at what strength.
pub(in crate::render) fn sky_shade_line() -> Option<String> {
    let frames = SKY_SHADE_COUNTS[0].swap(0, Relaxed);
    let rested = SKY_SHADE_COUNTS[1].swap(0, Relaxed);
    format_sky_shade_line(frames, rested, sky_shade_strength())
}

/// What each part is called where the card's time goes by names ([`clock`]): without one it counted as the engine's program in front of it.
const NAMES: [&str; 28] = [
    "light estimate: keep", "light estimate: mean", "light estimate: place", "light estimate: gather", "light estimate: gather more", "light estimate: raise",
    "light estimate: air", "light estimate: reflect", "light estimate: bound", "light estimate: neutral", "light estimate: nothing", "light estimate: measured",
    "light estimate: raise, shared", "light estimate: open sky", "light estimate: sky meter", "light estimate: reflect, open sky",
    "light estimate: raise, open sky", "light estimate: tell rooms", "light estimate: hold shine", "light estimate: sky cover",
    "light estimate: sky cover, wide", "light estimate: tell inside", "light estimate: hold shine, inside", "light estimate: tell picture",
    "light estimate: hold shine, once", "light estimate: gather half", "light estimate: hold shine, grains",
    "light estimate: raise, shared fast",
];

/// Whether the light of each pixel may be worked out once for four at one depth (`raise_shared` in `shaders/estimate.hlsl`, [`ESTIMATE_SHARED`]): only without
/// rays, and only with a program of its own (its file is empty until somebody compiles it).
fn shares(rays: bool) -> bool {
    if rays || !ESTIMATE_SHARED.wanted() {
        return false;
    }
    if !has_shared() {
        ESTIMATE_SHARED.is_not("shaders/estimate_raise_shared.dxil was never compiled");
        return false;
    }
    ESTIMATE_SHARED.is_there("our own light around is worked out once for four pixels at one depth");
    true
}

/// Whether rooms are lit by what is near each surface more than by the mean of the whole picture, without a shade of ours in creases ([`ROOM_CONTRAST`]): that
/// is `raise_shared` with its second number above 0, so it needs that program too.
fn contrasts(rays: bool) -> bool {
    if rays || !ROOM_CONTRAST.wanted() {
        return false;
    }
    if !has_shared() {
        ROOM_CONTRAST.is_not("shaders/estimate_raise_shared.dxil was never compiled");
        return false;
    }
    ROOM_CONTRAST.is_there("the light around goes by what is near a surface, a fifth of it by the whole picture and not half, and creases have no shade of ours");
    true
}

/// Whether the sky is reflected where it reaches and the light around in rooms ([`REFLECT_SKY`]): only without rays, and only with programs of its own.
fn tells_the_sky(rays: bool) -> bool {
    if rays || !REFLECT_SKY.wanted() {
        return false;
    }
    if !has_open() {
        REFLECT_SKY.is_not("shaders/estimate_open_sky.dxil and those that go with it were never compiled");
        return false;
    }
    REFLECT_SKY.is_there("paint, floors and windows reflect the sky where it reaches them, and the light around in rooms");
    true
}

/// Whether the engine's own light stays where it is brighter than ours, which is under the open sky ([`SKY_LIGHT`]): as [`tells_the_sky`].
fn keeps_the_sky(rays: bool) -> bool {
    if rays || !SKY_LIGHT.wanted() {
        return false;
    }
    if !has_open() {
        SKY_LIGHT.is_not("shaders/estimate_raise_open.dxil and the three that go with it were never compiled");
        return false;
    }
    SKY_LIGHT.is_there("shade under the open sky keeps the sky's light, and rooms are lit by what is near");
    true
}

/// Whether the sky's light and its reflection are held down under a roof ([`SKY_GUARD`]): only without rays, and only with its program. (It does something
/// where [`keeps_the_sky`] or [`tells_the_sky`] does: else there is no sky's part to hold down.)
fn guards_the_sky(rays: bool) -> bool {
    if rays || !SKY_GUARD.wanted() {
        return false;
    }
    if CODE_COVER.iter().any(|code| code.is_empty()) {
        SKY_GUARD.is_not("shaders/estimate_sky_cover.dxil and estimate_sky_cover_wide.dxil were never compiled");
        return false;
    }
    SKY_GUARD.is_there("under a roof, a bridge or a house on stilts the sky's light and its reflection are held down");
    true
}

/// Whether open-sky shade keeps a lower-strength, cover-guarded share of the engine's sky light ([`SKY_SHADE`]): only without rays, and only when both
/// `raise_open` and the two cover passes are compiled. Leaves `REFLECT_SKY` and `GLASS_SEES` off.
fn shades_the_sky(rays: bool) -> bool {
    if rays || !SKY_SHADE.wanted() {
        return false;
    }
    if CODE_OPEN[3].is_empty() || CODE_COVER.iter().any(|code| code.is_empty()) {
        SKY_SHADE.is_not("shaders/estimate_raise_open.dxil, estimate_sky_cover.dxil and estimate_sky_cover_wide.dxil were never compiled");
        return false;
    }
    let strength = sky_shade_strength();
    SKY_SHADE.is_there(&format!(
        "shade under the open sky keeps a cover-guarded share of the sky's light (strength {strength:.2}, {SKY_SHADE_STRENGTH}); roofs and reflections untouched"
    ));
    true
}

/// What follows the engine's resolve of its light, in order: the points (`half` of them), then what tells the open sky from a room (`tells`), what looks how much of the sky is
/// covered (`guards`, and only in front of the program that keeps the sky's light), and the program that writes the light.
fn resolve_parts(half: bool, tells: bool, guards: bool, raise: (Part, [u32; 2], u32)) -> ([(Part, [u32; 2], u32); 7], usize) {
    let mut parts = [raise; 7];
    parts[..3].copy_from_slice(&GATHERED);
    if half {
        // (Two rows of points to a row of groups. What they list for the third is half as long by itself.)
        parts[1] = (Part::GatherHalf, [5, 45], 1);
    }
    let mut len = 3;
    if tells {
        parts[len] = (Part::OpenSky, [8, 9], 1);
        len += 1;
    }
    if guards && raise.0 == Part::RaiseOpen {
        for part in COVER {
            parts[len] = (part, COVER_GROUPS, 1);
            len += 1;
        }
    }
    parts[len] = raise;
    (parts, len + 1)
}

/// What runs over the light of the probes, in order, and what then goes over each picture of what is reflected of it. `rooms`: the probes' light is looked at
/// anew (not where half of its points were left out just now, `half_gather.rs`: what was told last stays). `once`: what the picture is like is asked in a
/// program of its own ([`SHINE_ONCE`]). `sight`: the picture says too whether it is a room ([`ROOM_BY_SIGHT`]), whose program always asks once. `grains`: the sky
/// by night and single points of it are held too ([`ROOM_GRAINS`]), by a program that asks once as well; beside `sight` that one goes first.
fn shine_parts(rooms: bool, once: bool, sight: bool, grains: bool) -> (Vec<(Part, [u32; 2], u32)>, Part) {
    let all = [(rooms, (Part::TellRooms, [20, 12], 1)), (once || sight || grains, (Part::TellPicture, [1, 1], 1)), (sight, (Part::TellInside, [1, 1], 1))];
    let hold = if sight {
        Part::HoldInside
    } else if grains {
        Part::HoldGrains
    } else if once {
        Part::HoldShineOnce
    } else {
        Part::HoldShine
    };
    (all.into_iter().filter(|one| one.0).map(|one| one.1).collect(), hold)
}

/// Whether what faces the eye gets some of the light from behind it ([`LIGHT_BEHIND`]): `raise_open` does it, so rooms are lit as with [`ROOM_CONTRAST`] then.
fn makes_up_behind(rays: bool) -> bool {
    if rays || !LIGHT_BEHIND.wanted() {
        return false;
    }
    if !has_open() {
        LIGHT_BEHIND.is_not("shaders/estimate_raise_open.dxil and the three that go with it were never compiled");
        return false;
    }
    LIGHT_BEHIND.is_there("what faces the eye gets some of the light from behind it, which the picture does not show, and rooms are lit by what is near");
    true
}

/// Whether what things reflect of the probes' light is held to the light around in rooms ([`ROOM_SHINE`]): only without rays, for with them the probes see the
/// walls, and only with programs of its own.
fn holds_shine(rays: bool) -> bool {
    if rays || !ROOM_SHINE.wanted() {
        return false;
    }
    if !has_shine() {
        ROOM_SHINE.is_not("shaders/estimate_tell_rooms.dxil and estimate_hold_shine.dxil were never compiled");
        return false;
    }
    ROOM_SHINE.is_there("doors and people in a room do not reflect a sky that is not there");
    true
}

/// Whether what the whole picture is like is worked out once for [`ROOM_SHINE`], in a program of its own ([`SHINE_ONCE`]).
fn tells_once(rays: bool) -> bool {
    if rays || !SHINE_ONCE.wanted() {
        return false;
    }
    if CODE_LEAN[..2].iter().any(|code| code.is_empty()) {
        SHINE_ONCE.is_not("shaders/estimate_tell_picture.dxil and estimate_hold_shine_once.dxil were never compiled");
        return false;
    }
    SHINE_ONCE.is_there("what doors and people in a room reflect asks once what the picture is like, and not in each of its groups");
    true
}

/// Whether the sky by night and single points of it are held in rooms too ([`ROOM_GRAINS`]): only where [`holds_shine`], and only with its programs.
fn holds_grains(rays: bool) -> bool {
    if rays || !ROOM_GRAINS.wanted() || !ROOM_SHINE.wanted() {
        return false;
    }
    if !has_grains() {
        ROOM_GRAINS.is_not("shaders/estimate_hold_grains.dxil and estimate_tell_picture.dxil were never compiled");
        return false;
    }
    ROOM_GRAINS.is_there("nothing in a room reflects the sky by night either, nor single points of a sky");
    true
}

pub(super) fn has_grains() -> bool {
    // (Its program goes by what `tell_picture` says.)
    !CODE_GRAINS.is_empty() && !CODE_LEAN[0].is_empty()
}

/// Whether half of the points are gathered anew in a frame ([`ESTIMATE_HALF`]).
fn gathers_half(rays: bool) -> bool {
    if rays || !ESTIMATE_HALF.wanted() {
        return false;
    }
    if CODE_LEAN[2].is_empty() {
        ESTIMATE_HALF.is_not("shaders/estimate_gather_half.dxil was never compiled");
        return false;
    }
    ESTIMATE_HALF.is_there("our own light around is gathered at half of its points in a frame, and at the others in the next");
    true
}

#[cfg(test)]
pub(super) fn has_shine_once() -> bool {
    CODE_LEAN[..2].iter().all(|code| !code.is_empty())
}

#[cfg(test)]
pub(super) fn has_half() -> bool {
    !CODE_LEAN[2].is_empty()
}

/// Whether a room is known by what the picture shows too, for that ([`ROOM_BY_SIGHT`]): only where [`holds_shine`], and only with programs of its own.
fn knows_by_sight(rays: bool) -> bool {
    if rays || !ROOM_BY_SIGHT.wanted() || !ROOM_SHINE.wanted() {
        return false;
    }
    if !has_sight() {
        ROOM_BY_SIGHT.is_not("shaders/estimate_tell_inside.dxil, estimate_hold_inside.dxil and estimate_tell_picture.dxil were never compiled");
        return false;
    }
    ROOM_BY_SIGHT.is_there("a room is known by what the picture shows, and nothing in it reflects a sky, though the engine takes it for outdoors");
    true
}

pub(super) fn has_sight() -> bool {
    // (Its program goes by what `tell_picture` says.)
    CODE_SIGHT.iter().chain(&CODE_LEAN[..1]).all(|code| !code.is_empty())
}

pub(super) fn has_shine() -> bool {
    CODE_SHINE.iter().all(|code| !code.is_empty())
}

pub(super) fn has_open() -> bool {
    CODE_OPEN.iter().all(|code| !code.is_empty())
}

/// Whether the lamps' light in the air stays whole ([`AIR_LAMPS`], [`Recorder::hold_air`]): only without rays, for with them nothing of ours follows.
fn keeps_lamps(rays: bool) -> bool {
    if rays || !AIR_LAMPS.wanted() {
        return false;
    }
    AIR_LAMPS.is_there("what is in the air is held to the light around before the lamps' light is added to it, not after");
    true
}

pub(super) fn has_shared() -> bool {
    !CODE_SHARED.is_empty()
}

/// Whether the program that works the light out for four pixels at once may be the one that reads each depth once ([`ESTIMATE_RAISE_FAST`]).
fn raises_fast(rays: bool) -> bool {
    if rays || !ESTIMATE_RAISE_FAST.wanted() {
        return false;
    }
    if !has_raise_fast() {
        ESTIMATE_RAISE_FAST.is_not("shaders/estimate_raise_shared_fast.dxil was never compiled");
        return false;
    }
    ESTIMATE_RAISE_FAST.is_there("our own light around reads each depth once, and is not worked out for the sky");
    true
}

pub(super) fn has_raise_fast() -> bool {
    !CODE_RAISE_FAST.is_empty()
}

/// The bytes of what is kept from frame to frame, as `shaders/estimate.hlsl` has it: the cells and the points. (Behind the cells four times 16x9 are those of
/// `shaders/estimate_hier.hlsl`.)
const CELLS: u64 = 64 * 36;
pub(super) const CELL_BYTES: u64 = (79 * CELLS + 2 + 4 * 16 * 9) * 16;
/// (Behind the points one place for each cell and one more are those of `shaders/estimate_open.hlsl`, and the last, one for each point, those of
/// `shaders/estimate_shine.hlsl`, and behind them one for each point again, what covers the sky there: `sky_cover`. The very last says whether the eye is in a
/// room: `shaders/estimate_inside.hlsl`.)
const POINT_BYTES: u64 = (160 * 90 * 16 + 2 + CELLS + 1 + 2 * 160 * 90 + 1) * 16;

pub(super) struct Passes {
    signature: ID3D12RootSignature,
    parts: Vec<ID3D12PipelineState>,
    /// Created on first use when `ESTIMATE_SHARED` is active; failure here never breaks the other passes.
    raise_shared: OnceLock<Option<ID3D12PipelineState>>,
    /// The same for [`OPEN`] and, behind them, [`SHINE`], [`COVER`], [`SIGHT`], [`LEAN`], [`Part::HoldGrains`] and [`Part::RaiseSharedFast`].
    open: [OnceLock<Option<ID3D12PipelineState>>; 15],
    /// For a mirror's view, by the format of what is drawn into.
    mirror: Mutex<Vec<(u32, Option<ID3D12PipelineState>)>>,
    cells: ID3D12Resource,
    points: ID3D12Resource,
}

/// The colours of a mirror's view as its mask was made from them: the texture's object, its description, its number, the view, and the frame.
#[derive(Clone, Copy)]
struct Colours {
    object: usize,
    shape: [u32; 14],
    id: u32,
    words: Option<[u32; 10]>,
    frame: u64,
}

/// What the renderer keeps for it.
pub(super) struct Estimate {
    /// Nothing is built for rays in this run.
    pub(super) without_rays: AtomicBool,
    /// See [`shares`].
    pub(super) shared: AtomicBool,
    /// See [`contrasts`].
    pub(super) contrast: AtomicBool,
    /// See [`tells_the_sky`].
    pub(super) open: AtomicBool,
    /// See [`keeps_the_sky`].
    pub(super) sky: AtomicBool,
    /// See [`makes_up_behind`].
    pub(super) behind: AtomicBool,
    /// See [`holds_shine`].
    pub(super) shine: AtomicBool,
    /// See [`knows_by_sight`].
    pub(super) sight: AtomicBool,
    /// See [`guards_the_sky`].
    pub(super) guard: AtomicBool,
    /// See [`shades_the_sky`].
    pub(super) shade: AtomicBool,
    /// See [`tells_once`].
    pub(super) once: AtomicBool,
    /// See [`holds_grains`].
    pub(super) grains: AtomicBool,
    /// See [`gathers_half`].
    pub(super) half: AtomicBool,
    /// How many times half of the points were gathered.
    halves: AtomicU32,
    /// See [`keeps_lamps`].
    pub(super) lamps_whole: AtomicBool,
    /// What lies over each place ([`super::cover`]).
    pub(super) cover: Cover,
    /// The points gathered in less time ([`super::estimate_quick`]).
    pub(super) quick: Quick,
    /// The same from cells in two levels ([`super::estimate_hier`]).
    pub(super) hier: Hier,
    /// See [`raises_fast`].
    pub(super) raise_fast: AtomicBool,
    passes: OnceLock<Option<Passes>>,
    colours: Mutex<Option<Colours>>,
    /// The roles somebody followed already (for the log).
    said: AtomicU32,
}

impl Default for Estimate {
    fn default() -> Estimate {
        let rays = crate::render::light::rays();
        Estimate {
            without_rays: AtomicBool::new(!rays),
            shared: AtomicBool::new(shares(rays)), lamps_whole: AtomicBool::new(keeps_lamps(rays)),
            contrast: AtomicBool::new(contrasts(rays)),
            open: AtomicBool::new(tells_the_sky(rays)),
            sky: AtomicBool::new(keeps_the_sky(rays)),
            behind: AtomicBool::new(makes_up_behind(rays)),
            shine: AtomicBool::new(holds_shine(rays)),
            sight: AtomicBool::new(knows_by_sight(rays)),
            guard: AtomicBool::new(guards_the_sky(rays)),
            shade: AtomicBool::new(shades_the_sky(rays)),
            once: AtomicBool::new(tells_once(rays)),
            grains: AtomicBool::new(holds_grains(rays)),
            half: AtomicBool::new(gathers_half(rays)),
            halves: AtomicU32::new(0),
            cover: Cover::new(rays),
            quick: Quick::new(rays),
            hier: Hier::new(rays),
            raise_fast: AtomicBool::new(raises_fast(rays)),
            passes: OnceLock::new(),
            colours: Mutex::default(),
            said: AtomicU32::new(0),
        }
    }
}

// SAFETY: D3D12 objects are free-threaded; the rest is behind locks.
unsafe impl Send for Estimate {}
// SAFETY: as above.
unsafe impl Sync for Estimate {}

fn code(bytes: &[u8]) -> D3D12_SHADER_BYTECODE {
    D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() }
}

pub(in crate::render) fn compute_pso(device: &ID3D12Device, signature: &ID3D12RootSignature, bytes: &[u8]) -> Result<ID3D12PipelineState, String> {
    // SAFETY: plain creation; a program of ours, whose root signature stands in it.
    unsafe {
        let mut desc =
            D3D12_COMPUTE_PIPELINE_STATE_DESC { pRootSignature: std::mem::ManuallyDrop::new(Some(signature.clone())), CS: code(bytes), ..Default::default() };
        let made = device.CreateComputePipelineState::<ID3D12PipelineState>(&desc);
        std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
        made.map_err(err("a program of the light estimate"))
    }
}

impl Passes {
    fn new(device: &ID3D12Device) -> Result<Passes, String> {
        // SAFETY: plain creation; programs of ours, whose root signature stands in each of them.
        let signature: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, CODE[0]) }.map_err(err("the light estimate's root signature"))?;
        let parts = CODE.iter().map(|bytes| compute_pso(device, &signature, bytes)).collect::<Result<Vec<_>, _>>()?;
        // (New memory of the card's is nought: nothing is kept yet, which the programs ask first.)
        Ok(Passes { signature, parts, raise_shared: OnceLock::new(), open: Default::default(), mirror: Mutex::default(), cells: own_buffer(device, CELL_BYTES)?, points: own_buffer(device, POINT_BYTES)? })
    }

    /// The cells and the points, for programs of others that have them at the same registers ([`super::cover`]).
    pub(super) fn kept(&self) -> [&ID3D12Resource; 2] {
        [&self.cells, &self.points]
    }

    /// The shared-quad `raise` pipeline, built once on first use; `None` if uncompiled or refused by the driver.
    fn raise_shared(&self, device: &ID3D12Device) -> Option<&ID3D12PipelineState> {
        self.raise_shared
            .get_or_init(|| {
                if CODE_SHARED.is_empty() {
                    return None;
                }
                compute_pso(device, &self.signature, CODE_SHARED)
                    .inspect_err(|e| tracing::warn!("light estimate: raise_shared unavailable, falling back to raise: {e}"))
                    .ok()
            })
            .as_ref()
    }

    /// One of [`OPEN`], [`SHINE`], [`COVER`], [`SIGHT`], [`LEAN`], [`Part::HoldGrains`] or [`Part::RaiseSharedFast`], built once on first use; `None` if it was never compiled or the driver
    /// refuses it.
    fn open(&self, device: &ID3D12Device, part: Part) -> Option<&ID3D12PipelineState> {
        let n = OPEN.iter().chain(&SHINE).chain(&COVER).chain(&SIGHT).chain(&LEAN).chain(&[Part::HoldGrains, Part::RaiseSharedFast]).position(|&one| one as usize == part as usize)?;
        let code = match n.checked_sub(OPEN.len()) {
            None => CODE_OPEN[n],
            Some(shine) if shine < SHINE.len() => CODE_SHINE[shine],
            Some(cover) if cover < SHINE.len() + COVER.len() => CODE_COVER[cover - SHINE.len()],
            Some(sight) if sight < SHINE.len() + COVER.len() + SIGHT.len() => CODE_SIGHT[sight - SHINE.len() - COVER.len()],
            Some(lean) => match lean - SHINE.len() - COVER.len() - SIGHT.len() {
                lean if lean < LEAN.len() => CODE_LEAN[lean],
                lean if lean == LEAN.len() => CODE_GRAINS,
                _ => CODE_RAISE_FAST,
            },
        };
        self.open[n]
            .get_or_init(|| {
                if code.is_empty() {
                    return None;
                }
                compute_pso(device, &self.signature, code).inspect_err(|e| tracing::warn!("{} is not to be had, the sky is not told from a room: {e}", NAMES[part as usize])).ok()
            })
            .as_ref()
    }

    /// The pipeline that adds light into a target of `format`.
    fn mirror(&self, device: &ID3D12Device, format: u32) -> Option<ID3D12PipelineState> {
        let mut made = self.mirror.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, p)) = made.iter().find(|m| m.0 == format) {
            return p.clone();
        }
        let mut blend = D3D12_BLEND_DESC::default();
        blend.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            SrcBlend: D3D12_BLEND_ONE,
            DestBlend: D3D12_BLEND_ONE,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ZERO,
            DestBlendAlpha: D3D12_BLEND_ONE,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            RenderTargetWriteMask: 0xf,
            ..Default::default()
        };
        let mut formats = [DXGI_FORMAT_UNKNOWN; 8];
        formats[0] = DXGI_FORMAT(format as i32);
        let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(self.signature.clone())),
            VS: code(CORNER),
            PS: code(MIRROR),
            BlendState: blend,
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE, DepthClipEnable: true.into(), ..Default::default() },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: 1,
            RTVFormats: formats,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        // SAFETY: the description names programs and a signature that live for the call.
        let p = unsafe { device.CreateGraphicsPipelineState::<ID3D12PipelineState>(&desc) };
        // SAFETY: made above, and not used again.
        unsafe { std::mem::ManuallyDrop::drop(&mut desc.pRootSignature) };
        let p = p.inspect_err(|e| tracing::warn!("mirror light: none into format {format}: {e}")).ok();
        made.push((format, p.clone()));
        p
    }
}

/// What our programs wrote is there for the next; with `all` what anybody did before is over (a mirror's pixels read our cells).
pub(super) fn barrier(list: &ID3D12GraphicsCommandList7, all: bool) {
    let (sync, access) = if all {
        (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON)
    } else {
        (D3D12_BARRIER_SYNC_COMPUTE_SHADING, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS)
    };
    let all = D3D12_GLOBAL_BARRIER { SyncBefore: sync, SyncAfter: sync, AccessBefore: access, AccessAfter: access };
    let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &all } };
    // SAFETY: a list of the caller's; the barrier lives for the call.
    unsafe { list.Barrier(&[group]) };
}

/// The formats of a depth texture; 32 bits of depth alone if `whole`.
fn is_depth(format: u32, whole: bool) -> bool {
    matches!(pc_format(format), 19 | 20 | 39 | 40) || !whole && matches!(pc_format(format), 44 | 45)
}

/// A texture at an entry.
struct Seen {
    slot: u32,
    record: u64,
    object: usize,
    tex: Arc<Tex>,
    words: Option<[u32; 10]>,
}

impl Seen {
    fn size(&self) -> [u32; 2] {
        [self.tex.title.width as u32, self.tex.title.height]
    }
    /// It is the depth of a depth texture, not its stencil.
    fn shows_depth(&self, whole: bool) -> bool {
        let t = &self.tex.title;
        is_depth(t.format, whole) && !t.volume() && t.samples == 1 && self.tex.view(self.words.as_ref(), false).is_some_and(|(w, part)| part.plane == 0 && w[1] == 4)
    }
}

impl Recorder {
    /// What the program of the last draw or dispatch does that something of ours follows, while nothing is built for rays.
    #[inline]
    pub(super) fn role(&self) -> Option<Role> {
        let role = self.program.as_ref()?.1.role?;
        self.r.estimate.without_rays.load(Relaxed).then_some(role)
    }

    /// What a program of the engine's has at an entry, if it is a texture of the card's.
    ///
    /// # Safety
    /// Behind [`Recorder::arguments`] for it.
    unsafe fn seen(&mut self, n: usize, roots: &Roots, (param, entry): Place) -> Option<Seen> {
        let i = roots.table_at(param)?;
        // SAFETY: the caller's: the records are bound now.
        let (slot, record, says) = unsafe {
            let record = self.cell(n, i, entry).record;
            if record == 0 {
                return None;
            }
            // (First what it is: with a slot given, nothing goes past the question for room.)
            let says = self.r.views.read(record)?;
            (self.slot_of(n, i, entry), record, says)
        };
        if !self.had_room() {
            return None;
        }
        let (object, words) = match says {
            Says::Shader { resource, desc } | Says::Unordered { resource, desc } => (resource.object, desc),
            Says::Placed { resource, desc, .. } if resource[0] != D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32 => {
                let address = self.r.space.title_address(u64::from(desc[10]) | u64::from(desc[11]) << 32);
                let object = self.r.textures.target_at(address).or_else(|| self.r.textures.copied_at(address))?;
                (object, desc[..10].try_into().ok())
            }
            _ => return None,
        };
        Some(Seen { slot, record, object, tex: self.r.textures.get(object)?, words })
    }

    /// The first texture a program reads (two dimensions, no whole numbers) that `fits`; else the first that does of what it takes from the heap by
    /// its number alone. Programs of ours without a form with registers take all their textures so, and only `fits` tells what those are.
    ///
    /// # Safety
    /// As [`Self::seen`].
    unsafe fn read_by(&mut self, n: usize, roots: &Roots, plan: &Plan, fits: impl Fn(&Seen) -> bool) -> Option<Seen> {
        const FLAT: u8 = 2;
        let views = plan.stages.iter().flat_map(|s| &s.srvs).flat_map(|run| &run.views).filter(|(_, v)| v.shape == FLAT).map(|(_, v)| (v.slot, v.entry));
        for place in views.chain(plan.slot_entries.iter().copied()) {
            // SAFETY: the caller's.
            if let Some(seen) = unsafe { self.seen(n, roots, place) }.filter(&fits) {
                return Some(seen);
            }
        }
        None
    }

    pub(super) fn passes<'a>(&self) -> Option<&'a Passes> {
        let r = self.shared();
        let make = || Passes::new(&r.device).inspect_err(|e| tracing::warn!("light estimate: none: {e}")).ok();
        r.estimate.passes.get_or_init(make).as_ref()
    }

    /// The program of [`Role::Misses`] is left out: nearly every ray comes to it, and floors seen at a slant would be white with the sky. With the
    /// estimate for reflections it runs, and the estimate goes over it. (Without, a road's far end that mirrors is black where the screen has
    /// nothing for it: [`REFLECT_ROOM`] is for that.)
    pub(super) fn misses_nothing(&self, pipe: Pipe) -> bool {
        let layer = ctx!(self, pipe.values().1, u32);
        layer <= SEEN_THROUGH && over_misses(&Wanted::now(), layer, REFLECT_ROOM.on(), self.tells_the_sky()).is_none()
    }

    /// What the first constant of the program of [`Role::Misses`] says its rays are from: [`OPAQUE`], [`SEEN_THROUGH`], or water.
    pub(in crate::render) fn whose_misses(&self, pipe: Pipe) -> u32 {
        ctx!(self, pipe.values().1, u32)
    }

    /// Whether the sky is told from rooms just now. (All of its programs or none: with one of them missing the sky's light would stay in rooms.)
    fn tells_the_sky(&self) -> bool {
        self.r.estimate.open.load(Relaxed) && REFLECT_SKY.works() && self.has(&OPEN)
    }

    /// Whether full [`SKY_LIGHT`] or [`REFLECT_SKY`] keeps the engine's own light at full open-sky strength.
    fn keeps_full_sky(&self) -> bool {
        self.tells_the_sky() || self.r.estimate.sky.load(Relaxed) && SKY_LIGHT.works() && self.has(&[Part::RaiseOpen])
    }

    /// Whether [`SKY_SHADE`] is active just now (cover-guarded, hemisphere-weighted open-sky shade without `REFLECT_SKY`).
    fn shades_the_sky(&self) -> bool {
        self.r.estimate.shade.load(Relaxed) && SKY_SHADE.works() && self.has(&[Part::RaiseOpen]) && self.has(&COVER)
    }

    /// Whether the engine's own light stays where it is brighter, just now. What tells the sky from rooms brings it with it: the engine blends its light into what we
    /// wrote the frame before, so with ours over all of it there would be no sky left to tell.
    fn keeps_the_sky(&self) -> bool {
        self.keeps_full_sky() || self.shades_the_sky()
    }

    /// Whether what faces the eye gets some of the light from behind it, just now.
    fn makes_up_behind(&self) -> bool {
        self.r.estimate.behind.load(Relaxed) && LIGHT_BEHIND.works()
    }

    /// Whether the sky's part is held down under a cover, just now: only where something keeps or reflects the sky (always on for [`SKY_SHADE`]).
    fn guards_the_sky(&self) -> bool {
        self.r.estimate.guard.load(Relaxed) && SKY_GUARD.works() && self.keeps_the_sky() && self.has(&COVER) || self.shades_the_sky()
    }

    /// Whether these of [`OPEN`] or [`SHINE`] can run.
    fn has(&self, parts: &[Part]) -> bool {
        self.passes().is_some_and(|p| parts.iter().all(|&part| p.open(&self.r.device, part).is_some()))
    }

    /// In place of that program: what its rays reflect is nothing.
    ///
    /// # Safety
    /// As [`Self::follow`].
    pub(super) unsafe fn reflect_nothing(&mut self, list: &ID3D12GraphicsCommandList7, pipe: Pipe) {
        // SAFETY: the caller's.
        unsafe {
            let Some(roots) = pipe.roots(self.ctx) else { return };
            let image = self.seen(1, &roots, written(Role::Misses));
            match image.filter(|i| pc_format(i.tex.title.format) == 26 && !i.tex.title.volume()) {
                Some(image) => self.run_passes(list, &image, image.slot, [0.0; 2], [0; 2], &[(Part::Nothing, image.size().map(|s| s.div_ceil(8)), 1)]),
                None => self.r.why("reflections without rays: no picture to clear"),
            }
        }
    }

    /// In place of the program that says what was hidden a frame ago ([`history_rest`]): nothing was. Whether its picture was there; if not, nothing was done.
    ///
    /// # Safety
    /// As [`Self::follow`], but in front of the dispatch and behind its barriers.
    pub(super) unsafe fn was_hidden_nowhere(&mut self, list: &ID3D12GraphicsCommandList7, pipe: Pipe) -> bool {
        // SAFETY: the caller's.
        unsafe {
            let image = match pipe.roots(self.ctx) {
                Some(roots) => self.seen(1, &roots, history_rest::ANSWER),
                None => None,
            };
            let image = image.filter(|i| pc_format(i.tex.title.format) == history_rest::ANSWERS_FORMAT && !i.tex.title.volume());
            let there = if let Some(image) = image {
                let uav_is_unorm = image.words.is_none_or(|w| w[0] == 0 || pc_format(w[0]) == history_rest::ANSWERS_FORMAT);
                if uav_is_unorm && !self.r.views.has_plain(image.slot) {
                    self.r.views.ensure_plain(image.slot, image.record, false);
                }
                if uav_is_unorm && self.r.views.has_plain(image.slot) {
                    // (`barrier(list, false)` only syncs `COMPUTE_SHADING`, not `CLEAR_UNORDERED_ACCESS_VIEW`; `barrier(list, true)` syncs both sides.)
                    // Hardware UAV clear avoids initializing `Passes::new` (12 compute PSOs + ~7 MiB buffers) mid-play when rays are on.
                    barrier(list, true);
                    let ok = self.r.views.clear_float(list, image.slot, &image.tex.resource, [0.0; 4]);
                    if ok {
                        barrier(list, true);
                        self.waits_for_ours();
                    }
                    ok
                } else if self.passes().is_some() {
                    self.run_passes(list, &image, image.slot, [0.0; 2], [0; 2], &[(Part::Nothing, image.size().map(|s| s.div_ceil(8)), 1)]);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            history_rest::counts(there);
            there
        }
    }

    /// Without rays, in place of the far lights' five shadow passes ([`far_lit`]): fills the mask at table 1, entry 10 with 255 on [`far_lit::Step::First`],
    /// and leaves out the other four in the same frame on this thread. `false` if the mask was not found or could not be filled (the title's program runs).
    /// Unlike [`Self::run_passes`], `ClearUnorderedAccessViewUint` touches neither pipeline nor root signature, so nothing has to be forgotten.
    ///
    /// # Safety
    /// As [`Self::was_hidden_nowhere`]: behind [`Recorder::arguments`] and the barriers in front of the dispatch, on the context's thread.
    pub(super) unsafe fn far_is_lit(&mut self, list: &ID3D12GraphicsCommandList7, pipe: Pipe, step: far_lit::Step) -> bool {
        let frame = self.r.space.frames();
        match step {
            far_lit::Step::First => {
                // SAFETY: the caller's.
                let filled = unsafe {
                    let image = match pipe.roots(self.ctx) {
                        Some(roots) => self.seen(1, &roots, far_lit::MASK),
                        None => None,
                    };
                    let image = image.filter(|i| pc_format(i.tex.title.format) == far_lit::MASK_FORMAT && !i.tex.title.volume());
                    if let Some(image) = image {
                        if !self.r.views.has_plain(image.slot) {
                            self.r.views.ensure_plain(image.slot, image.record, false);
                        }
                        if self.r.views.has_plain(image.slot) {
                            // (`barrier(list, false)` only syncs `COMPUTE_SHADING`, not `CLEAR_UNORDERED_ACCESS_VIEW`; `barrier(list, true)` syncs both sides.)
                            barrier(list, true);
                            let ok = self.r.views.fill(list, image.slot, &image.tex.resource, far_lit::LIT);
                            if ok {
                                barrier(list, true);
                                self.waits_for_ours();
                            }
                            ok
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                };
                if filled {
                    far_lit::note_filled(frame);
                }
                far_lit::counts(filled);
                filled
            }
            far_lit::Step::Later | far_lit::Step::Depth => {
                let ok = far_lit::was_filled(frame);
                if ok {
                    far_lit::counts(true);
                }
                ok
            }
        }
    }

    /// Passes of ours over `image`, with `depth` (a slot) and its size. The list's state for dispatches is ours then.
    unsafe fn run_passes(&mut self, list: &ID3D12GraphicsCommandList7, image: &Seen, depth: u32, [level, other]: [f32; 2], size: [u32; 2], parts: &[(Part, [u32; 2], u32)]) {
        let Some(p) = self.passes() else { return };
        let views = self.r.views.clone();
        // (The last is for `raise_open` alone.)
        let behind = if self.makes_up_behind() { BEHIND } else { 0.0 };
        // (The fifth is bits for `reflect_open` and `raise_open`; nothing else that runs from here reads it.)
        let raise_open = parts.iter().any(|one| one.0 == Part::RaiseOpen);
        let gather_rested = raise_open && self.hashes()[0] == Some(super::super::gather_rest::MIXES) && super::super::gather_rest::rests();
        let shade_only = raise_open && !self.keeps_full_sky() && self.shades_the_sky();
        let guards = self.guards_the_sky();
        let bits = if shade_only {
            SKY_SHADE_COUNTS[0].fetch_add(1, Relaxed);
            if gather_rested {
                SKY_SHADE_COUNTS[1].fetch_add(1, Relaxed);
            }
            shade_guard_bits(gather_rested)
        } else {
            if guards && raise_open && gather_rested {
                crate::engine::gather_rest::note_sky_guard_held();
            }
            guard_bits(guards, raise_open, gather_rested)
        };
        // (Or for `gather_half`, whose turn it is: counted by itself, for the engine's program may rest in every other frame.)
        let halves = parts.iter().any(|one| one.0 == Part::GatherHalf);
        let bits = if halves && self.r.estimate.halves.fetch_add(1, Relaxed) & 1 != 0 { bits | OTHER_HALF } else { bits };
        let words = [level.to_bits(), other.to_bits(), size[0], size[1], bits, behind.to_bits()];
        // SAFETY: a list with the views' heap; the engine's program has just used what the two slots show, in the layouts they need; buffers and
        // programs that live as long as the renderer.
        unsafe {
            barrier(list, true);
            list.SetComputeRootSignature(&p.signature);
            list.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
            list.SetComputeRootDescriptorTable(1, views.card(depth));
            list.SetComputeRootDescriptorTable(2, views.card(image.slot));
            list.SetComputeRootUnorderedAccessView(3, p.cells.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(4, p.points.GetGPUVirtualAddress());
            for &(part, [x, y], z) in parts {
                // (The high bits keep these apart from the engine's objects and from draws and passes.)
                self.timed(1 << 61 | part as u64, || format!("our own: {}", NAMES[part as usize]));
                let pso = match part {
                    Part::RaiseShared => match p.raise_shared(&self.r.device) {
                        Some(pso) => pso,
                        None => continue,
                    },
                    Part::OpenSky | Part::SkyMeter | Part::ReflectOpen | Part::RaiseOpen | Part::TellRooms | Part::HoldShine | Part::SkyCover | Part::SkyCoverWide | Part::TellInside | Part::HoldInside | Part::TellPicture | Part::HoldShineOnce | Part::GatherHalf | Part::HoldGrains | Part::RaiseSharedFast => match p.open(&self.r.device, part) {
                        Some(pso) => pso,
                        None => continue,
                    },
                    _ => &p.parts[part as usize],
                };
                list.SetPipelineState(pso);
                list.Dispatch(x, y, z);
                barrier(list, false);
            }
        }
        self.forget_state(1);
        self.waits_for_ours();
    }

    /// The pipeline and the arguments of one kind are set anew for the engine's next work.
    pub(super) fn forget_state(&mut self, n: usize) {
        self.state = 0;
        self.sets[n].anew(0);
    }

    fn say_once(&self, role: Role, size: [u32; 2], with: f32) {
        let bit = 1 << role as u32;
        if self.r.estimate.said.fetch_or(bit, Relaxed) & bit == 0 {
            tracing::info!("light estimate: follows the engine's program that {role:?}, {}x{}, at {with}", size[0], size[1]);
        }
    }

    /// Whether the light may be written by the program that leaves the sky's pixels out ([`ESTIMATE_RAISE_FAST`]): only behind the one of the engine's that is
    /// known to have set those to nought ([`super::super::gather_rest::MIXES`], at rest too). Of the others of [`Role::Resolves`] nobody has read it.
    fn raises_fast_here(&self) -> bool {
        self.r.estimate.raise_fast.load(Relaxed)
            && ESTIMATE_RAISE_FAST.works()
            && self.hashes()[0] == Some(super::super::gather_rest::MIXES)
            && self.has(&[Part::RaiseSharedFast])
    }

    /// Whether our own estimate overwrites the diffuse light written by [`super::super::gather_rest::MIXES`] unread on every non-sky pixel in this frame:
    /// ray tracing is off, the estimate is active (not neutral), the sky's own light is not kept, its pipelines are ready, and both [`Role::Keeps`] and
    /// [`Role::Resolves`] have already populated the cells and points.
    pub(in crate::render) fn estimate_overwrites_diffuse(&self) -> bool {
        const READY: u32 = (1 << Role::Keeps as u32) | (1 << Role::Resolves as u32);
        let wanted = Wanted::now();
        estimate_overwrites(
            self.r.estimate.without_rays.load(Relaxed),
            wanted.share,
            wanted.neutral,
            self.keeps_the_sky(),
            self.r.estimate.said.load(Relaxed) & READY == READY,
            self.passes().is_some(),
        )
    }

    /// Whether the points our own light is gathered at rest in this frame ([`ESTIMATE_REST`], `engine/gather_rest.rs`), behind the program of
    /// [`Role::Resolves`]: those of a frame or two ago are used again. What is written from them goes by this frame's depth all the same, with the shade in
    /// creases, and the light the surfaces send out is kept in every frame. Not where the engine's own light is told from ours.
    fn our_points_rest(&self) -> bool {
        use super::super::gather_rest::{MIXES, ours_rests};
        ours_rests() && ESTIMATE_REST.on() && !self.keeps_the_sky() && self.hashes()[0] == Some(MIXES)
    }

    /// Behind a dispatch of the engine's program of `role`, with nothing built for rays.
    ///
    /// # Safety
    /// The dispatch was recorded just now, with [`Recorder::arguments`]; the context's thread.
    pub(super) unsafe fn follow(&mut self, list: &ID3D12GraphicsCommandList7, pipe: Pipe, plan: &Plan, role: Role) {
        let wanted = Wanted::now();
        let layer = ctx!(self, pipe.values().1, u32);
        let over = if role == Role::Misses { over_misses(&wanted, layer, REFLECT_ROOM.on(), self.tells_the_sky()) } else { None };
        if over.is_none() && (role == Role::Misses || !wanted.follows(role)) {
            return;
        }

        // SAFETY: the caller's.
        unsafe {
            let Some(roots) = pipe.roots(self.ctx) else { return };
            if role == Role::Measures {
                return self.light_measured(list, pipe, &roots, wanted.share);
            }
            if role == Role::Gathers {
                return self.hold_shine(list, &roots, plan, wanted.share);
            }
            let volume = matches!(role, Role::Air | Role::Transparent);
            let format = if role == Role::Resolves { 42 } else { 26 };
            let image = self.seen(1, &roots, written(role));
            let Some(image) = image.filter(|i| pc_format(i.tex.title.format) == format && i.tex.title.volume() == volume) else {
                return self.r.why(&format!("light estimate: not where the engine {role:?}: another picture"));
            };
            let size = image.size();
            let groups = size.map(|s| s.div_ceil(8));
            match role {
                Role::Resolves if wanted.neutral > 0.0 => {
                    self.run_passes(list, &image, image.slot, [wanted.neutral, 0.0], size, &[(Part::Neutral, groups, 1)]);
                }
                Role::Resolves => {
                    let Some(depth) = self.read_by(1, &roots, plan, |s| s.shows_depth(false) && s.size() == size) else {
                        return self.r.why("light estimate: no depth of the picture's size where the engine resolves its light");
                    };
                    let contrast = self.r.estimate.contrast.load(Relaxed) && ROOM_CONTRAST.works();
                    // (Not in a cutscene: faces from near, and there is time.)
                    let four = self.r.estimate.shared.load(Relaxed) && ESTIMATE_SHARED.works() && !crate::script_watch::cutscene_plays();
                    let use_shared = (contrast || four) && self.passes().is_some_and(|p| p.raise_shared(&self.r.device).is_some());
                    // (With the contrast of rooms, too, where it is there: it holds a room's light as its lamp leaves the view, which `raise_shared` does not.)
                    let full_sky = self.keeps_full_sky();
                    let shade_sky = !full_sky && self.shades_the_sky();
                    let sky = full_sky || shade_sky;
                    let (raise, second) = if sky || (contrast || self.makes_up_behind()) && self.has(&[Part::RaiseOpen]) {
                        ((Part::RaiseOpen, groups, 1), resolve_sky_other(full_sky, shade_sky, sky_shade_strength()))
                    } else if use_shared && self.raises_fast_here() {
                        ((Part::RaiseSharedFast, size.map(|s| s.div_ceil(16)), 1), if contrast { 1.0 } else { 0.0 })
                    } else if use_shared {
                        ((Part::RaiseShared, size.map(|s| s.div_ceil(16)), 1), if contrast { 1.0 } else { 0.0 })
                    } else {
                        ((Part::Raise, groups, 1), 0.0)
                    };
                    // (The engine's own light tells where the sky is seen from; `raise` writes over it.)
                    // (Half of the points keep the light of the frame before, so not where that is another place's.)
                    let halves = self.r.estimate.half.load(Relaxed) && ESTIMATE_HALF.works();
                    let half = halves && crate::engine::gather_rest::our_light_goes_on() && self.has(&[Part::GatherHalf]);
                    let (parts, len) = resolve_parts(half, self.tells_the_sky(), self.guards_the_sky(), raise);
                    // (Whose turn it is of the two halves is counted in the same place, whoever gathers.)
                    let turn = half.then(|| if self.r.estimate.halves.load(Relaxed) & 1 != 0 { OTHER_HALF } else { 0 });
                    let rest = self.our_points_rest();
                    let quick = !rest && (self.gather_hier(list, depth.slot, image.slot, size, turn) || self.gather_quickly(list, depth.slot, image.slot, size, turn));
                    if quick && half {
                        self.r.estimate.halves.fetch_add(1, Relaxed);
                    }
                    // (At rest: where the cells are, for the keep of this frame, and the light itself.)
                    let at_rest = [parts[0], parts[len - 1]];
                    let parts = if rest { &at_rest[..] } else { &parts[if quick { GATHERED.len() } else { 0 }..len] };
                    // (The second number: see `raise_shared` and `raise_open`. `raise` and what gathers do not read it.)
                    self.run_passes(list, &image, depth.slot, [wanted.share, second], size, parts);
                }
                Role::Keeps => {
                    self.run_passes(list, &image, image.slot, [wanted.share, 0.0], size, &[(Part::Keep, [64, 36], 1), (Part::Mean, [1, 1], 1)]);
                    self.make_coarse(list, image.slot, size);
                }
                Role::Air | Role::Transparent => {
                    let most = if role == Role::Air { wanted.air } else { 1.0 };
                    self.hold_down(list, &image, wanted.share, most);
                }
                _ => {
                    let Some(over) = over else { return };
                    // (Its picture is half the scene's.)
                    let twice = |s: &Seen| s.shows_depth(true) && (0..2).all(|i| s.size()[i].abs_diff(2 * size[i]) <= 1);
                    let depth = match self.seen(1, &roots, DEPTH_OF_MISSES).filter(&twice) {
                        None => self.read_by(1, &roots, plan, twice),
                        there => there,
                    };
                    match (over, depth) {
                        (Over::Sky(how), Some(depth)) => {
                            // (How bright the sky is that comes in is asked of the first layer alone, on traced reflection frames; at rest `points[SKY_SAID].x` keeps the last traced frame's value.)
                            let mirror_rests = super::super::mirror_rest::rests();
                            if layer == OPAQUE && mirror_rests {
                                crate::engine::gather_rest::note_sky_meter_kept();
                            }
                            let (parts, len) = sky_miss_parts(layer, groups, mirror_rests);
                            self.run_passes(list, &image, depth.slot, [ROOM_REFLECTED, how as f32], depth.size(), &parts[..len]);
                        }
                        // Without it nobody can say what the sky reaches: nothing, as without all this.
                        (Over::Sky(_), None) => {
                            self.r.why("reflections without rays: no depth of twice their size, so nothing in place of the sky");
                            self.run_passes(list, &image, image.slot, [0.0; 2], size, &[(Part::Nothing, groups, 1)]);
                        }
                        (Over::Light(shares, gathers), Some(depth)) => {
                            let (parts, len) = reflection_parts(groups, gathers, skip_gather_more());
                            self.run_passes(list, &image, depth.slot, shares, depth.size(), &parts[..len]);
                        }
                        (Over::Light(shares, _), None) => self.run_passes(list, &image, image.slot, shares, size, &[(Part::Bound, groups, 1)]),
                    }
                }
            }
            self.say_once(role, size, wanted.share);
        }
    }

    /// With [`ROOM_SHINE`], behind the last form of the program of [`Role::Gathers`]: in a room, what things reflect of the probes' light is the light around where it
    /// is a sky's (`shaders/estimate_shine.hlsl`). The points are those of the last resolve, a frame old. With [`ROOM_BY_SIGHT`] the picture says too whether it
    /// is a room (`shaders/estimate_inside.hlsl`), and the second of the two programs is the one that asks for that. (Held off, what was known of the room
    /// stays as it is, and it goes on from there.)
    ///
    /// # Safety
    /// As [`Self::follow`].
    unsafe fn hold_shine(&mut self, list: &ID3D12GraphicsCommandList7, roots: &Roots, plan: &Plan, share: f32) {
        if !self.r.estimate.shine.load(Relaxed) || !ROOM_SHINE.works() || !self.has(&SHINE) {
            return;
        }
        // SAFETY: the caller's.
        unsafe {
            // (All of them first: behind a pass of ours the program's tables are no longer there.)
            let probes = self.seen(1, roots, PROBES).filter(|i| pc_format(i.tex.title.format) == 42 && !i.tex.title.volume());
            let shines = SHINES.map(|place| self.seen(1, roots, place).filter(|i| pc_format(i.tex.title.format) == 26 && !i.tex.title.volume()));
            let Some(probes) = probes else {
                return self.r.why("light estimate: no light of the probes where the engine gathers it");
            };
            let size = probes.size();
            let Some(depth) = self.read_by(1, roots, plan, |s| s.shows_depth(false) && s.size() == size) else {
                return self.r.why("light estimate: no depth of the picture's size where the engine gathers the probes' light");
            };
            let once = self.r.estimate.once.load(Relaxed) && SHINE_ONCE.works() && self.has(&LEAN[..2]);
            // (With what lies over each place known, one number for all of the picture is not asked for.)
            let cover = self.r.estimate.cover.works();
            let sight = !cover && self.r.estimate.sight.load(Relaxed) && ROOM_BY_SIGHT.works() && self.has(&SIGHT) && self.has(&LEAN[..1]);
            // (Where the gather left every other point out just now, `XIAOHU_NATIVE_GI_HALF_GATHER_RAYLESS`, the others hold no light of this frame: the rooms
            // stay as the last frame told them that lit every point, one in eight.)
            let whole = !crate::render::half_gather::left_out_just_now();
            // (That goes on in such frames too: whether a point stands alone is asked of its own half of them.)
            let grains = self.r.estimate.grains.load(Relaxed) && ROOM_GRAINS.works() && self.has(&[Part::TellPicture, Part::HoldGrains]);
            let (first, hold) = shine_parts(whole, once, sight, grains);
            if !first.is_empty() {
                self.run_passes(list, &probes, depth.slot, [share, 0.0], size, &first);
            }
            for shine in shines.iter().flatten().filter(|i| i.size() == size) {
                self.run_passes(list, shine, depth.slot, [share, 0.0], size, &[(hold, size.map(|s| s.div_ceil(8)), 1)]);
            }
            if cover {
                let slots: Vec<u32> = shines.iter().flatten().filter(|i| i.size() == size).map(|i| i.slot).collect();
                self.hold_cover(list, depth.slot, &slots, size);
            }
            self.say_once(Role::Gathers, size, share);
        }
    }

    /// The light in a volume is no more than `most` times the light around.
    ///
    /// # Safety
    /// As [`Self::follow`].
    unsafe fn hold_down(&mut self, list: &ID3D12GraphicsCommandList7, image: &Seen, share: f32, most: f32) {
        let size = image.size();
        let deep = image.tex.title.depth.div_ceil(2);
        // SAFETY: the caller's.
        unsafe { self.run_passes(list, image, image.slot, [share, most], size, &[(Part::Air, size.map(|s| s.div_ceil(8)), deep)]) };
    }

    /// With [`AIR_LAMPS`], right before the engine's program of [`Role::Air`]. By then the volume has the light of the sun, the sky and clouds along each line
    /// of sight, which is too much in a room without rays; that is held down here, and the lamps' light is added whole behind it. (Held down behind that
    /// program, as without the switch, the haze round a lamp at night is no brighter than the mean of a dark picture.) Whether something was recorded: the
    /// engine's pipeline and arguments have to be set again, and [`Self::follow`] has nothing left to do. If the volume is not as it should be, that says so.
    ///
    /// # Safety
    /// Behind [`Recorder::arguments`] for that dispatch and the barriers in front of it; the context's thread.
    pub(super) unsafe fn hold_air(&mut self, list: &ID3D12GraphicsCommandList7, pipe: Pipe) -> bool {
        let wanted = Wanted::now();
        if !self.r.estimate.lamps_whole.load(Relaxed) || !AIR_LAMPS.works() || !wanted.follows(Role::Air) {
            return false;
        }
        // SAFETY: the caller's.
        unsafe {
            let Some(roots) = pipe.roots(self.ctx) else { return false };
            let image = self.seen(1, &roots, written(Role::Air));
            let Some(image) = image.filter(|i| pc_format(i.tex.title.format) == 26 && i.tex.title.volume()) else { return false };
            self.hold_down(list, &image, wanted.share, wanted.air);
            self.say_once(Role::Air, image.size(), wanted.share);
        }
        true
    }

    /// The light the engine measured is no less than the light around.
    unsafe fn light_measured(&mut self, list: &ID3D12GraphicsCommandList7, pipe: Pipe, roots: &Roots, share: f32) {
        // SAFETY: the caller's: the engine's program wrote these bytes just now.
        unsafe {
            let (param, entry) = written(Role::Measures);
            let Some(i) = roots.table_at(param) else { return };
            let record = self.cell(1, i, entry).record;
            let Some((address, bytes)) = (record != 0).then(|| self.r.views.bytes_shown(record)).flatten() else {
                return self.r.why("light estimate: no bytes where the engine measures light");
            };
            let count = ctx!(self, pipe.values().1, u32).min(u32::try_from(bytes / MEASURED).unwrap_or(u32::MAX));
            let at = self.r.space.va(address);
            let Some(p) = self.passes().filter(|_| count != 0 && at != 0) else { return };
            let words = [(share * MEASURED_TIMES).to_bits(), 0, 0, 0, count, 0];
            barrier(list, true);
            list.SetComputeRootSignature(&p.signature);
            list.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
            list.SetComputeRootUnorderedAccessView(3, p.cells.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(4, at);
            list.SetPipelineState(&p.parts[Part::Measured as usize]);
            list.Dispatch(count.div_ceil(32), 1, 1);
            barrier(list, false);
            self.forget_state(1);
            self.waits_for_ours();
            self.say_once(Role::Measures, [count, 1], share);
        }
    }

    /// Behind the draw that makes the mask of a mirror's view: which texture its colours are.
    ///
    /// # Safety
    /// As [`Self::follow`], for a draw.
    pub(super) unsafe fn note_mirror(&mut self, plan: &Plan) {
        // SAFETY: the caller's.
        unsafe {
            let Some(roots) = Pipe::Graphics.roots(self.ctx) else { return };
            let colours = self.read_by(0, &roots, plan, |s| matches!(pc_format(s.tex.title.format), 27..=29));
            let Some(c) = colours else { return self.r.why("mirror light: a mask without colours") };
            let Some(What::Texture { desc, .. }) = resources::what(c.object) else { return };
            let noted = Colours { object: c.object, shape: desc, id: c.tex.id, words: c.words, frame: self.r.space.frames() };
            *self.r.estimate.colours.lock().unwrap_or_else(|e| e.into_inner()) = Some(noted);
        }
    }

    /// Before the sky is drawn into a mirror's view, which is lit by then: the light around on its colours, within the sky's viewport and scissor.
    /// Whether something was recorded: the engine's targets, state and arguments have to be set again.
    ///
    /// # Safety
    /// Behind [`Recorder::bind_targets`] and [`Recorder::fixed_state`] for the sky's draw.
    pub(super) unsafe fn light_mirror(&mut self, list: &ID3D12GraphicsCommandList7) -> bool {
        let wanted = Wanted::now();
        if !wanted.follows(Role::MirrorSky) {
            return false;
        }
        let r = self.shared();
        let noted = *r.estimate.colours.lock().unwrap_or_else(|e| e.into_inner());
        let Some(c) = noted.filter(|c| c.frame == r.space.frames()) else {
            r.why("mirror light: no colours of the view in this frame");
            return false;
        };
        let Some(from) = r.textures.get(c.object).filter(|t| t.id == c.id) else { return false };
        let view = ctx!(self, at::TARGETS, usize);
        if view == 0 {
            return false;
        }
        // SAFETY: the target the engine has bound.
        let Ok((to, target)) = (unsafe { self.targets.get(&r.textures, view, false) }) else { return false };
        let (handle, format) = (target.at, target.format());
        let decode = match from.view(c.words.as_ref(), false).map(|(w, _)| w[0]) {
            Some(28) => 1.0f32,
            Some(29) => 0.0,
            _ => return false,
        };
        let flat = |t: &Tex| t.title.samples == 1 && !t.title.volume();
        if to.id == from.id || (to.title.width, to.title.height) != (from.title.width, from.title.height) || !flat(&to) || !flat(&from) {
            r.why("mirror light: the lit picture and the colours do not match");
            return false;
        }
        let Some((p, pipeline)) = self.passes().and_then(|p| Some((p, p.mirror(&r.device, format)?))) else { return false };
        self.puts_together(false);
        let slot = self.ring_slots(1);
        if !self.had_room() {
            return false;
        }
        r.views.own(slot, c.object, &c.shape, c.words.as_ref(), false);
        if r.textures.has_widen_copies() || r.textures.has_widen_rebinds() {
            self.flush_widened(list);
        }
        self.tracker.visit(&from, Range::whole(&from));
        self.tracker.memory();
        self.tracker.emit(list);
        let words = [(wanted.share * wanted.mirror).to_bits(), 0, 0, 0, 0, decode.to_bits()];
        // SAFETY: an open list with the views' heap; the colours are at home, the target is one; buffers and programs that live as long as the renderer.
        unsafe {
            list.SetGraphicsRootSignature(&p.signature);
            list.SetPipelineState(&pipeline);
            list.SetGraphicsRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
            list.SetGraphicsRootDescriptorTable(1, r.views.card(slot));
            list.SetGraphicsRootUnorderedAccessView(3, p.cells.GetGPUVirtualAddress());
            list.SetGraphicsRootUnorderedAccessView(4, p.points.GetGPUVirtualAddress());
            list.OMSetRenderTargets(1, Some(&handle), false, None);
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            list.DrawInstanced(3, 1, 0, 0);
        }
        self.tracker.after_visit(&from, Range::whole(&from));
        self.waits_for_ours();
        self.targets_of = None;
        self.fixed.topology = None;
        self.forget_state(0);
        self.say_once(Role::MirrorSky, [to.title.width as u32, to.title.height], wanted.share * wanted.mirror);
        true
    }
}

#[cfg(test)]
mod over {
    use super::*;

    /// (Written the other way round it would not have compiled, and an empty program only makes its switch do nothing: nobody would have seen why.)
    #[test]
    fn the_program_for_the_sky_has_its_bits_before_it_asks_for_them() {
        let text = include_str!("../../shaders/estimate_open.hlsl");
        assert_eq!(text.matches("uint how =").count(), 1);
        assert!(text.find("uint how =").unwrap() < text.find("(how &").unwrap());
    }

    #[test]
    fn what_rays_without_a_hit_reflect() {
        let usual = Wanted { share: 0.8, neutral: 0.0, reflections: 0.0, air: 1.0, mirror: 1.0 };
        // Without the switch and the setting: nothing, for whatever surface.
        assert!((0..4).all(|layer| over_misses(&usual, layer, false, false).is_none()));
        // With the switch the light around on what is opaque alone, from points that are there already.
        assert_eq!(over_misses(&usual, OPAQUE, true, false), Some(Over::Light([0.8, SKY_KEPT], false)));
        assert!((1..4).all(|layer| over_misses(&usual, layer, true, false).is_none()));
        // With the sky told from rooms: windows too, and both switches together on what is opaque.
        assert_eq!([false, true].map(|room| over_misses(&usual, OPAQUE, room, true)), [Some(Over::Sky(0)), Some(Over::Sky(2))]);
        assert_eq!([false, true].map(|room| over_misses(&usual, SEEN_THROUGH, room, true)), [Some(Over::Sky(1)); 2]);
        assert!((2..4).all(|layer| over_misses(&usual, layer, true, true).is_none()));
        for (room, sky) in [(false, false), (false, true), (true, false), (true, true)] {
            // Nobody gathers points then.
            assert_eq!(over_misses(&Wanted { share: 0.0, ..usual }, OPAQUE, room, sky), None);
            assert_eq!(over_misses(&Wanted { neutral: 0.3, ..usual }, OPAQUE, room, sky), None);
            // The player's setting goes first, and is what it was. Water keeps its sky.
            let set = Wanted { reflections: 1.0, ..usual };
            assert!([OPAQUE, SEEN_THROUGH].iter().all(|&layer| over_misses(&set, layer, room, sky) == Some(Over::Light([1.0, 0.0], true))));
            assert_eq!(over_misses(&set, 2, room, sky), None);
        }
    }

    #[test]
    fn the_cover_is_looked_for_only_in_front_of_what_keeps_the_sky() {
        let kinds = |tells, guards, raise| {
            let (parts, len) = resolve_parts(false, tells, guards, (raise, [160, 90], 1));
            parts[..len].iter().map(|p| p.0).collect::<Vec<_>>()
        };
        let points = [Part::Place, Part::Gather, Part::GatherMore];
        // Without the guard, as it always was.
        assert_eq!(kinds(false, false, Part::Raise), [&points[..], &[Part::Raise][..]].concat());
        assert_eq!(kinds(true, false, Part::RaiseOpen), [&points[..], &[Part::OpenSky, Part::RaiseOpen][..]].concat());
        // With it: behind what tells the sky, in front of the program that keeps its light, and nowhere else (the other two keep none).
        assert_eq!(kinds(true, true, Part::RaiseOpen), [&points[..], &[Part::OpenSky, Part::SkyCover, Part::SkyCoverWide, Part::RaiseOpen][..]].concat());
        assert_eq!(kinds(false, true, Part::RaiseOpen), [&points[..], &[Part::SkyCover, Part::SkyCoverWide, Part::RaiseOpen][..]].concat());
        for other in [Part::Raise, Part::RaiseShared] {
            assert_eq!(kinds(false, true, other), [&points[..], &[other][..]].concat());
        }
        // One thread a point, and the program is there, with the bit the two others go by.
        assert!(COVER_GROUPS[0] * 8 >= 160 && COVER_GROUPS[1] * 8 >= 90 && CODE_COVER.iter().all(|code| !code.is_empty()));
        let text = include_str!("../../shaders/estimate_open.hlsl");
        // The points' buffer has room for what the two keep: one more place a point, behind those of the shine.
        assert!(text.contains("#define GUARD_AT (MORE + 1 + 3 * PX * PY + CELLS + 1 + PX * PY)"));
        assert_eq!(POINT_BYTES, (16 * 160 * 90 + 2 + CELLS + 1 + 2 * 160 * 90 + 1) * 16);
        assert!(text.contains(&format!("#define GUARDS {GUARDS}u")) && text.matches("(count & GUARDS) != 0").count() == 2);
        assert_eq!(NAMES[Part::SkyCover as usize], "light estimate: sky cover");
        assert_eq!(NAMES.len(), Part::RaiseSharedFast as usize + 1);
    }

    #[test]
    fn what_is_leaner_runs_in_the_place_of_the_same() {
        let raise = (Part::Raise, [160, 90], 1);
        let (all, half) = (resolve_parts(false, false, false, raise), resolve_parts(true, false, false, raise));
        assert_eq!((all.1, half.1), (4, 4));
        assert_eq!((all.0[1], half.0[1]), ((Part::Gather, [5, 90], 1), (Part::GatherHalf, [5, 45], 1)));
        assert!([0, 2, 3].iter().all(|&i| all.0[i] == half.0[i]));
        // Both halves together are every point once.
        let points = |odd: u32| (0..45).flat_map(move |y| (0..160).map(move |x| (x, y * 2 + ((x + odd) & 1))));
        let both: std::collections::HashSet<(u32, u32)> = points(0).chain(points(1)).collect();
        assert!(both.len() == 160 * 90 && both.iter().all(|&(x, y)| x < 160 && y < 90));
        // The bits are the shaders', and no two share one.
        assert!(include_str!("../../shaders/estimate.hlsl").contains(&format!("#define OTHER_HALF {OTHER_HALF}u")) && OTHER_HALF & GUARDS == 0);
        let names = LEAN.map(|part| NAMES[part as usize]);
        assert_eq!(names, ["light estimate: tell picture", "light estimate: hold shine, once", "light estimate: gather half"]);
    }

    #[test]
    fn a_room_is_known_by_sight_only_when_asked_for() {
        let kinds = |rooms, once, sight| {
            let (first, hold) = shine_parts(rooms, once, sight, false);
            (first.iter().map(|p| p.0).collect::<Vec<_>>(), hold)
        };
        assert_eq!(kinds(true, false, false), (vec![Part::TellRooms], Part::HoldShine));
        assert_eq!(kinds(true, true, false), (vec![Part::TellRooms, Part::TellPicture], Part::HoldShineOnce));
        // Its program asks once, whatever that part's own switch says, and behind `tell_rooms`, which empties the place.
        for once in [false, true] {
            assert_eq!(kinds(true, once, true), (vec![Part::TellRooms, Part::TellPicture, Part::TellInside], Part::HoldInside));
        }
        // Where the probes' light has holes in this frame only that one is left out.
        assert_eq!(kinds(false, false, false), (vec![], Part::HoldShine));
        assert_eq!(kinds(false, true, true), (vec![Part::TellPicture, Part::TellInside], Part::HoldInside));
        assert_eq!((NAMES[Part::TellInside as usize], NAMES[Part::HoldInside as usize]), ("light estimate: tell inside", "light estimate: hold shine, inside"));
        // Its one place is the last of the points, behind what covers the sky.
        let text = include_str!("../../shaders/estimate_inside.hlsl");
        assert!(text.contains("#define INSIDE_AT (MORE + 1 + 3 * PX * PY + CELLS + 1 + 2 * PX * PY)\n"));
        // (Without that name the program that is there by itself is made from the same text as before.)
        assert_eq!(include_str!("../../shaders/estimate_shine.hlsl").matches("#ifdef INSIDE_AT").count(), 2);
    }

    #[test]
    fn single_points_of_a_sky_are_held_only_when_asked_for() {
        let kinds = |once, sight| {
            let (first, hold) = shine_parts(true, once, sight, true);
            (first.iter().map(|p| p.0).collect::<Vec<_>>(), hold)
        };
        // Its program asks once what the picture is like, whatever that part's own switch says; where a room is known by sight that one's goes first.
        for once in [false, true] {
            assert_eq!(kinds(once, false), (vec![Part::TellRooms, Part::TellPicture], Part::HoldGrains));
            assert_eq!(kinds(once, true).1, Part::HoldInside);
        }
        // Where the gather left every other point out, too, and then the rooms stay as the last whole frame told them.
        assert_eq!(shine_parts(false, false, false, true), (vec![(Part::TellPicture, [1, 1], 1)], Part::HoldGrains));
        assert_eq!(NAMES[Part::HoldGrains as usize], "light estimate: hold shine, grains");
        // (Without that word the programs that are there are made from the same text as before, and what they pass over stands in both forms.)
        let text = include_str!("../../shaders/estimate_shine.hlsl");
        assert_eq!((text.matches("#ifdef GRAINS").count(), text.matches("    if (has <= 0.02) return;").count()), (3, 1));
        let grains = include_str!("../../shaders/estimate_grains.hlsl");
        assert!(grains.find("#define GRAINS\n").unwrap() < grains.find("#include \"estimate_shine.hlsl\"").unwrap());
    }

    #[test]
    fn reflection_passes_skip_gather_more_only_when_switched_on() {
        let groups = [20, 11];
        let of = |gathers, skip| {
            let (parts, len) = reflection_parts(groups, gathers, skip);
            parts[..len].iter().map(|p| p.0).collect::<Vec<_>>()
        };
        assert_eq!(of(true, false), [Part::Place, Part::Gather, Part::GatherMore, Part::Reflect]);
        assert_eq!(of(true, true), [Part::Place, Part::Gather, Part::Reflect]);
        assert_eq!(of(false, false), [Part::Reflect]);
        assert_eq!(of(false, true), [Part::Reflect]);
    }

    #[test]
    fn sky_meter_is_skipped_on_rested_reflection_frames_and_keeps_its_slot() {
        let groups = [93, 52];
        let of = |layer, mirror_rests| {
            let (parts, len) = sky_miss_parts(layer, groups, mirror_rests);
            parts[..len].iter().map(|p| p.0).collect::<Vec<_>>()
        };
        assert_eq!(of(OPAQUE, false), [Part::SkyMeter, Part::ReflectOpen]);
        assert_eq!(of(OPAQUE, true), [Part::ReflectOpen]);
        assert_eq!(of(SEEN_THROUGH, false), [Part::ReflectOpen]);
        assert_eq!(of(SEEN_THROUGH, true), [Part::ReflectOpen]);
        // Only `sky_meter` writes `points[SKY_SAID].x`; `open_sky` writes `.w` alone, so skipping `sky_meter` preserves `.x` across rested frames.
        let text = include_str!("../../shaders/estimate_open.hlsl");
        assert_eq!(text.matches("points[SKY_SAID].x = ").count(), 1);
        assert_eq!(text.matches("points[SKY_SAID].w = ").count(), 1);
    }

    #[test]
    fn sky_guard_omits_blend_attenuation_on_rested_gather_frames_to_keep_fixed_point() {
        assert_eq!(guard_bits(false, true, false), 0);
        assert_eq!(guard_bits(false, false, false), 0);
        assert_eq!(guard_bits(true, true, false), GUARDS);
        assert_eq!(guard_bits(true, true, true), 0);
        // `ReflectOpen` does not feed back into `34fb51b8` and always keeps `GUARDS`.
        assert_eq!(guard_bits(true, false, true), GUARDS);
        assert_eq!(guard_bits(true, false, false), GUARDS);

        // Steady-state check against `estimate_open.hlsl` (`BLEND = 0.04`, `OPEN_KEPT = 0.8`, `GUARD = 0.9`):
        // skipping `GUARDS` on rested frames holds the exact fixed point `share` for every rest cadence `k`.
        const BLEND: f64 = 0.04;
        const OPEN_KEPT: f64 = 0.8;
        const GUARD: f64 = 0.9;
        for covered in [0.0f64, 0.5, 1.0] {
            let share = OPEN_KEPT * (1.0 - GUARD * covered);
            let factor = share / (BLEND + (1.0 - BLEND) * share);
            for k in [1usize, 2, 3, 5] {
                let mut fixed = share;
                let mut drifted = share;
                for frame in 0..4000 {
                    let traced = frame % k == 0;
                    fixed = if traced { (1.0 - BLEND) * fixed + BLEND } else { fixed };
                    if guard_bits(true, true, !traced) != 0 {
                        fixed *= factor;
                    }
                    drifted = (if traced { (1.0 - BLEND) * drifted + BLEND } else { drifted }) * factor;
                }
                assert!((fixed - share).abs() < 1e-4, "covered={covered}, k={k}: fixed={fixed}, share={share}");
                if k > 1 {
                    assert!(drifted < share * 0.9, "covered={covered}, k={k}: unfixed would drift to {drifted} vs {share}");
                }
            }
        }
    }

    #[test]
    fn sky_shade_strength_bits_and_fixed_point() {
        // Strength switch parses finite values clamped to [0, 1] and defaults to 0.35.
        assert_eq!(parse_sky_shade_strength(None), SKY_SHADE_DEFAULT);
        assert_eq!(parse_sky_shade_strength(Some("")), SKY_SHADE_DEFAULT);
        assert_eq!(parse_sky_shade_strength(Some("abc")), SKY_SHADE_DEFAULT);
        assert_eq!(parse_sky_shade_strength(Some("NaN")), SKY_SHADE_DEFAULT);
        assert_eq!(parse_sky_shade_strength(Some("inf")), SKY_SHADE_DEFAULT);
        assert_eq!(parse_sky_shade_strength(Some("-0.2")), 0.0);
        assert_eq!(parse_sky_shade_strength(Some("0")), 0.0);
        assert_eq!(parse_sky_shade_strength(Some(" 0.25 ")), 0.25);
        assert_eq!(parse_sky_shade_strength(Some("1.5")), 1.0);
        assert_eq!(resolve_sky_other(false, false, 0.35), 0.0);
        assert_eq!(resolve_sky_other(true, false, 0.35), 1.0);
        assert_eq!(resolve_sky_other(true, true, 0.35), 1.0);
        assert_eq!(resolve_sky_other(false, true, 0.35), 0.35);
        assert_eq!(resolve_sky_other(false, true, 0.0), 0.0);

        // Count flag bits are pairwise disjoint and match `shaders/estimate_open.hlsl`.
        let flags = [GUARDS, OTHER_HALF, SHADE_GUARDED, RESTED_SKY];
        for i in 0..flags.len() {
            assert!(flags[i].is_power_of_two());
            for j in (i + 1)..flags.len() {
                assert_eq!(flags[i] & flags[j], 0);
            }
        }
        assert_eq!(shade_guard_bits(false), GUARDS | SHADE_GUARDED);
        assert_eq!(shade_guard_bits(true), GUARDS | SHADE_GUARDED | RESTED_SKY);
        let text = include_str!("../../shaders/estimate_open.hlsl");
        assert!(text.contains(&format!("#define SHADE_GUARDED {SHADE_GUARDED}u")));
        assert!(text.contains(&format!("#define RESTED_SKY {RESTED_SKY}u")));
        assert!(text.contains("if (df <= 0.5) continue;"));
        assert!(text.contains("if (wall ? z_here < foot.z - near_slack : abs(z_here - foot.z) > near_slack) return -1.0;"));
        assert_eq!(format_sky_shade_line(0, 0, 0.35), None);
        assert_eq!(
            format_sky_shade_line(300, 120, 0.35).as_deref(),
            Some("sky shade without rays: 300 frames (120 on rested gather) at strength 0.35 (XIAOHU_NATIVE_SKY_SHADE_STRENGTH)")
        );

        // Steady-state check: `SKY_SHADE` holds exact fixed point `share = strength * hemi * (1 - cov)` for every rest cadence `k`,
        // and drops to exact 0.0 under full cover (`cov = 1`) or downward ceilings (`hemi = 0`) even on a fresh disoccluded pixel.
        const BLEND: f64 = 0.04;
        for strength in [0.2f64, 0.35, 0.6] {
            for hemi in [0.0f64, 0.55, 1.0] {
                for cov in [0.0f64, 0.5, 1.0] {
                    let share = strength * hemi * (1.0 - cov);
                    let factor = share / (BLEND + (1.0 - BLEND) * share);
                    if cov == 1.0 || hemi == 0.0 {
                        assert_eq!(factor, 0.0);
                    }
                    for k in [1usize, 2, 3, 5] {
                        let mut val = 1.0f64;
                        for frame in 0..4000 {
                            let traced = frame % k == 0;
                            val = if traced { ((1.0 - BLEND) * val + BLEND) * factor } else if share <= 0.0 { 0.0 } else { val };
                        }
                        assert!((val - share).abs() < 1e-4, "strength={strength}, hemi={hemi}, cov={cov}, k={k}: val={val} vs {share}");
                    }
                }
            }
        }
    }
}
