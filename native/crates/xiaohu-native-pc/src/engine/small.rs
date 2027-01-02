//! The small changes: one function, one jump, one number each.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::*};

use xiaohu_native_game::hooks::{Function, Hooks, Load};
use xiaohu_native_game::settings::ScreenEffect;

/// Environment switches for keeping the nearest (`band 3`) and near (`band 2`) streamed textures sharper than `texture_detail`.
pub(crate) const TEXTURE_NEAREST_SWITCH: &str = "XIAOHU_NATIVE_TEXTURE_NEAREST";
pub(crate) const TEXTURE_NEAR_SWITCH: &str = "XIAOHU_NATIVE_TEXTURE_NEAR";

/// Live per-zone override encoding: 0 = follow environment, 1 = As Texture quality, 2 = Full (0 down), 3 = 1 level down, 4 = 2 levels down.
const ZONE_FOLLOW_ENV: u32 = 0;
const ZONE_AS_BASE: u32 = 1;
const ZONE_FULL: u32 = 2;

/// So many levels coarser than the engine asks for are the textures of the files.
static COARSER: AtomicU32 = AtomicU32::new(0);
/// Live override for the nearest band (`band == 3`: ground under foot, people, player vehicle).
static NEAREST_COARSER: AtomicU32 = AtomicU32::new(ZONE_FOLLOW_ENV);
/// Live override for the near band (`band == 2`: signs, walls, nearby vehicles).
static NEAR_COARSER: AtomicU32 = AtomicU32::new(ZONE_FOLLOW_ENV);
/// Additional automatic mip step-down while VRAM stays over budget (`render::limit`).
static AUTO_COARSER: AtomicU32 = AtomicU32::new(0);

/// The finest `levels` levels of every texture stay in the files, near and far.
pub fn leave_out_levels(levels: u32) {
    COARSER.store(levels.min(3), Relaxed);
}

/// Parses a per-zone texture override (`"0"` / `"full"`, `"1"` / `"1 level down"`, `"2"` / `"2 levels down"`).
/// Empty or `"as"` / `"same"` / `"default"` / `"as texture quality"` returns `None` (follow Texture quality).
pub(crate) fn parse_texture_zone(value: &str) -> Option<u32> {
    match value.trim().to_ascii_lowercase().as_str() {
        "0" | "full" => Some(0),
        "1" | "1 level down" => Some(1),
        "2" | "2 levels down" => Some(2),
        _ => None,
    }
}

fn encode_zone(levels: Option<u32>) -> u32 {
    match levels {
        None => ZONE_AS_BASE,
        Some(n) => ZONE_FULL + n.min(2),
    }
}

fn load_zone(live: &AtomicU32, var: &str, env_cache: &OnceLock<Option<u32>>) -> Option<u32> {
    match live.load(Relaxed) {
        ZONE_FOLLOW_ENV => *env_cache.get_or_init(|| std::env::var(var).ok().and_then(|v| parse_texture_zone(&v))),
        ZONE_AS_BASE => None,
        code => Some(code.saturating_sub(ZONE_FULL).min(2)),
    }
}

fn nearest_override() -> Option<u32> {
    static ENV: OnceLock<Option<u32>> = OnceLock::new();
    load_zone(&NEAREST_COARSER, TEXTURE_NEAREST_SWITCH, &ENV)
}

fn near_override() -> Option<u32> {
    static ENV: OnceLock<Option<u32>> = OnceLock::new();
    load_zone(&NEAR_COARSER, TEXTURE_NEAR_SWITCH, &ENV)
}

/// Sets the live Nearest-textures override (`None`: follow `Texture quality`, `Some(0..=2)`: Full / 1 / 2 levels down).
pub(crate) fn set_nearest_levels(levels: Option<u32>) {
    NEAREST_COARSER.store(encode_zone(levels), Relaxed);
}

/// Sets the live Near-textures override (`None`: follow `Texture quality`, `Some(0..=2)`: Full / 1 / 2 levels down).
pub(crate) fn set_near_levels(levels: Option<u32>) {
    NEAR_COARSER.store(encode_zone(levels), Relaxed);
}

/// Applies an F1 choice string for `texture_nearest` live without a restart.
pub(crate) fn set_nearest_choice(value: &str) {
    set_nearest_levels(parse_texture_zone(value));
}

/// Applies an F1 choice string for `texture_near` live without a restart.
pub(crate) fn set_near_choice(value: &str) {
    set_near_levels(parse_texture_zone(value));
}

/// Sets the automatic VRAM-pressure mip step-down without overwriting the player's setting.
pub(crate) fn set_auto_coarser(levels: u32) {
    AUTO_COARSER.store(levels.min(3), Relaxed);
}

fn effective_coarser(manual: u32, auto: u32) -> u32 {
    manual.saturating_add(auto).min(3)
}

/// Effective manual mip drops `(nearest, near, base)`: never coarser than `Texture quality` (`base`),
/// and `nearest` is never coarser than `near`.
fn effective_zone_drops(manual: u32, nearest: Option<u32>, near: Option<u32>) -> (u32, u32, u32) {
    let base = manual.min(3);
    let near_drop = near.unwrap_or(base).min(base);
    let nearest_drop = nearest.unwrap_or(near_drop).min(near_drop);
    (nearest_drop, near_drop, base)
}

/// Splits a multi-level drop (`prev - cur > 1`) across `[lo, hi]` into geometric sub-bands in squared distance,
/// so walking forward or backward steps by at most one mip level per threshold crossing.
fn soft_step(prev: u32, cur: u32, distance: f32, lo: f32, hi: f32) -> u32 {
    let gap = prev.saturating_sub(cur);
    if gap <= 1 || !distance.is_finite() || !lo.is_finite() || !hi.is_finite() || lo <= 0.0 || hi <= lo {
        return cur;
    }
    let ratio = f64::from(hi) / f64::from(lo);
    let d = f64::from(distance);
    match gap {
        2 => {
            if d < f64::from(lo) * ratio.sqrt() {
                prev - 1
            } else {
                cur
            }
        }
        3 => {
            let step = ratio.cbrt();
            let edge1 = f64::from(lo) * step;
            if d < edge1 {
                prev - 1
            } else if d < edge1 * step {
                prev - 2
            } else {
                cur
            }
        }
        _ => cur,
    }
}

/// So many levels coarser a texture is that the engine wants as fine as `band` (3: the nearest). With `XIAOHU_NATIVE_ROAD_SHARP_TIGHT=1` what is far is one level
/// coarser on a full card (`thins`, [`super::at_speed::thins_far`]), and the nearest is left out of the automatic step (`keeps`,
/// [`super::at_speed::keeps_road`]), but only as long as nothing in use lies outside the card: where everything is near nothing else could give room.
fn band_drop(band: u32, manual: u32, auto: u32, thins: bool, keeps: bool) -> u32 {
    let auto = if band >= 3 && keeps { 0 } else { auto.max(u32::from(thins && band <= 1)) };
    effective_coarser(manual, auto)
}

fn level_for(
    distance: f32,
    thresholds: &[f32],
    manual: u32,
    nearest: Option<u32>,
    near: Option<u32>,
    auto: u32,
    thins: bool,
    keeps: bool,
    pressure_drop: impl FnOnce(u32) -> u32,
) -> u32 {
    // (What cannot be compared counts as reached, as in the engine's.)
    let passed = thresholds.iter().position(|&t| t > distance).unwrap_or(thresholds.len());
    let band = 3u32.saturating_sub(passed as u32);
    let manual_drop = if nearest.is_none() && near.is_none() {
        manual
    } else {
        let (nearest_drop, near_drop, base) = effective_zone_drops(manual, nearest, near);
        let l3 = 3u32.saturating_sub(nearest_drop);
        let l2 = 2u32.saturating_sub(near_drop);
        let l1 = 1u32.saturating_sub(base);
        let player_level = match band {
            3 => l3,
            2 => match (thresholds.first(), thresholds.get(1)) {
                (Some(&lo), Some(&hi)) => soft_step(l3, l2, distance, lo, hi),
                _ => l2,
            },
            1 => match (thresholds.get(1), thresholds.get(2)) {
                (Some(&lo), Some(&hi)) => soft_step(l2, l1, distance, lo, hi),
                _ => l1,
            },
            _ => 0,
        };
        band.saturating_sub(player_level)
    };
    let drop = band_drop(band, manual_drop, auto, thins, keeps).max(pressure_drop(band));
    band.saturating_sub(drop)
}

/// In place of the engine's choice of how fine a texture is wanted: 3 (the finest) to 0, one less with every threshold that its distance (squared)
/// reaches. Each is one level.
extern "system" fn level(distance: f32, thresholds: *const f32, count: u32, scale: f32) -> u32 {
    let distance = distance * scale;
    let thresholds = if count == 0 {
        &[]
    } else {
        // SAFETY: the engine's own `count` numbers.
        unsafe { std::slice::from_raw_parts(thresholds, count as usize) }
    };
    level_for(
        distance,
        thresholds,
        COARSER.load(Relaxed),
        nearest_override(),
        near_override(),
        AUTO_COARSER.load(Relaxed),
        super::at_speed::thins_far(),
        super::at_speed::keeps_road(),
        crate::render::pressure::band_drop,
    )
}

/// How far each of three kinds of reflected light reaches, for each quality of it: four numbers a kind, of which the engine divides by the difference
/// of the first two. For the finest quality, which neither console has, all of them are 1. It gets the middle one's.
/// (Found by aqu1nex, Nerr and sov87: NOTICE#04, NOTICE#25; GPL-3.0.)
mod reflections {
    pub(super) const TABLE: usize = 0x06B4_D760;
    pub(super) const QUALITY: usize = 0x100;
    pub(super) const KINDS: [usize; 3] = [0x80, 0x90, 0xA0];
    pub(super) const MIDDLE: usize = TABLE + QUALITY;
    pub(super) const FINEST: usize = TABLE + 3 * QUALITY;
    pub(super) const HAS: [f32; 4] = [1.0; 4];
    pub(super) const GETS: [f32; 4] = [0.75, 1.0, 0.75, 0.75];
}

fn bytes(numbers: [f32; 4]) -> [u8; 16] {
    let mut bytes = [0; 16];
    bytes.chunks_exact_mut(4).zip(numbers).for_each(|(to, n)| to.copy_from_slice(&n.to_le_bytes()));
    bytes
}

/// # Safety
/// See [`super::install`].
unsafe fn reflections(base: usize) -> Result<(), String> {
    use reflections::*;
    for kind in KINDS {
        // SAFETY: the engine's own table, which nobody reads yet.
        let there = |at: usize| unsafe { ((base + at + kind) as *const [u8; 16]).read_unaligned() };
        // (A program made by an older version of ours has it already.)
        if there(MIDDLE) == bytes(GETS) && there(FINEST) == bytes(GETS) {
            continue;
        }
        if there(MIDDLE) != bytes(GETS) {
            return Err(format!("the engine: how far reflected light reaches at +{:#x} is another", MIDDLE + kind));
        }
        // SAFETY: by contract.
        unsafe { super::change(base, FINEST + kind, &bytes(HAS), &bytes(GETS), "how far reflected light reaches") }?;
    }
    Ok(())
}

/// The engine keeps the light that bounces about in cells, each a small picture of what comes from every side. How many points wide one is, is the
/// quality's own number (+0xF0): 16 for every quality but the finest, 32 for that, which neither console has. With 32 the mirrors of rooms the sun shines
/// into were pink and blue, by the way a surface faces (issue 1304). One function reads the number, the one that makes the cells' pictures (+0xcd3b40).
/// So the finest quality has 16, too. (Found by NOTICE#05 and NOTICE#11, GPL-3.0; brought here by Zenka.)
mod cells {
    pub(super) const FINESTS: usize = super::reflections::FINEST + 0xF0;
    pub(super) const HAS: u32 = 32;
    pub(super) const GETS: u32 = 16;
}

/// # Safety
/// See [`super::install`].
unsafe fn cells(base: usize) -> Result<(), String> {
    use cells::*;
    // SAFETY: the engine's own table, which nobody reads yet. (Somebody may have mended it before us.)
    if unsafe { ((base + FINESTS) as *const u32).read_unaligned() } == GETS {
        return Ok(());
    }
    // SAFETY: by contract.
    unsafe { super::mend(base, FINESTS, &HAS.to_le_bytes(), &GETS.to_le_bytes(), "how wide the cells of bounced light are") }
}

/// The probes that light is gathered with have two grids: rays go out from one, and the filters behind them work on another that may be finer. How
/// far apart the second one's are is the quality's own number, but no more than a limit; and the engine writes the outcome over the limit (+0x6b4dc88).
/// The limit is 32, which is what every quality has but the finest, with 8. So once the finest had been chosen the second grid stayed at 8 for good,
/// sixteen times as many probes as rays go out for: shade was dark and dotted, and frames took half as long again. The limit is a number in the code now.
/// (No console lets anybody choose while the game runs.)
///
/// And a ray names its probe with 16 bits (the programs that trace and shade take a ray's word apart as `probe | ray << 16`). At the finest quality,
/// which neither console has, there is a probe for every 8 pixels: 57,600 of them at 2560x1440, the largest picture a console draws, but 76,960 at
/// 2960x1664 and 129,600 at 3840x2160. The rays of all past 65,536 went to the first ones again, and the lower part of the picture had no light but
/// that of lamps: from row 1417 of 1664, from row 1092 of 2160. So there they are 16 pixels apart ([`probes::apart`]): the size of the tiles the
/// engine looks for a probe's place in, and at 3840x2160 as many to the picture as at 1920x1080.
///
/// **Closer probes at medium and high** (the part `probes_16`, `XIAOHU_NATIVE_GI_PROBES_16=1`; off by itself until pictures and the card's clock have spoken).
/// Players praise what the finest quality does to shade: under cars, at furniture, in corners. What does it is its probes, 8 pixels apart and not 32; high has
/// the very same ones as medium and differs in reflections alone. But the finest has four times the places medium has. So here medium and high have them 16
/// pixels apart, one at a place and not up to four behind one another: as many places as before, four times as close. More rays go out, for more of the places
/// are in use. It counts from the next time the engine lays its buffers out (a start, another size of the picture, another quality).
///
/// **Two-layer probes from 2048 drawn pixels wide on** (`XIAOHU_NATIVE_GI_PROBES_2_LAYERS=1`; start-time switch, off by itself).
/// At native 2560x1440, stock `[32, 4]` lays 14,400 probes (2.22x Series X's 6,480 at 1704x960) while each 32x32 tile covers only 45% of its Series X
/// screen area. Setting `[32, 2]` from 2048 drawn pixels wide on gives 7,200 probes (still 11% more than Series X, at 1.5x finer pitch), halving the
/// fixed-grid probe passes and probe buffers. Below 2048 wide, stock `[32, 4]` stays; if `PROBES_16` is active and fits, it takes precedence.
/// Where fewer layers could be seen: thin things before something far inside one 32x32 cell (railings, leaves, wires, a person's outline in front of a
/// street; light leaking round edges).
mod probes {
    use super::*;
    use crate::engine::parts::PROBES_16;

    pub(super) const LIMIT_READ: usize = 0x01EE_803F;
    // mov r15d, [rip + ..]
    pub(super) const HAS: [u8; 7] = [0x44, 0x8B, 0x3D, 0x42, 0x5C, 0xC6, 0x04];
    // mov r15d, 32; nop
    pub(super) const GETS: [u8; 7] = [0x41, 0xBF, 32, 0, 0, 0, 0x90];

    /// The engine's function that makes the probes' buffers for a picture's size and a quality. It takes one pointer and answers nothing.
    pub(super) const SETUP: Function = Function { rva: 0x01EE_7BC0, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] };
    /// What it asks for the picture's two sides, with the same pointer.
    const SIDES: [usize; 2] = [0x007B_4DC0, 0x007B_4D80];
    /// The finest quality's own numbers: how many pixels apart the probes are, and how many lie at one place, one behind the other.
    pub(super) const HOW_FAR: usize = reflections::FINEST;
    pub(super) const OWN: [u32; 2] = [8, 1];
    /// The same of medium and of high, as the engine has them, with [`PROBES_16`], and with [`TWO_LAYERS_SWITCH`].
    pub(super) const MIDDLES: [usize; 2] = [reflections::MIDDLE, reflections::MIDDLE + reflections::QUALITY];
    pub(super) const THEIRS: [u32; 2] = [32, 4];
    pub(super) const CLOSER: [u32; 2] = [16, 1];
    pub(super) const TWO_LAYERS: [u32; 2] = [32, 2];
    pub(super) const TWO_LAYERS_FROM_WIDTH: u32 = 2048;
    pub(super) const TWO_LAYERS_SWITCH: &str = "XIAOHU_NATIVE_GI_PROBES_2_LAYERS";
    /// So many can be told apart.
    const MOST: u64 = 1 << 16;

    pub(super) static ENGINES: AtomicUsize = AtomicUsize::new(0);
    static BASE: AtomicUsize = AtomicUsize::new(0);
    static TWO_LAYERS_ON: AtomicBool = AtomicBool::new(false);

    /// Total probe slots for `[spacing, layers]` in a picture with these drawn `sides`.
    pub(super) fn places([by, deep]: [u32; 2], sides: [u32; 2]) -> u64 {
        sides.iter().map(|side| u64::from(side.div_ceil(by))).product::<u64>() * u64::from(deep)
    }

    /// How far apart they are in a picture with these sides: what the quality asks for, or the next of the engine's distances with which a ray can
    /// name every one.
    pub(super) fn apart([own, deep]: [u32; 2], sides: [u32; 2]) -> u32 {
        [own, 16, 32].into_iter().find(|&by| by >= own && places([by, deep], sides) <= MOST).unwrap_or(32)
    }

    /// What medium and high get for a picture with these drawn sides. `closer` (`PROBES_16`) takes precedence where a ray can name all of them;
    /// otherwise `two_layers` (`XIAOHU_NATIVE_GI_PROBES_2_LAYERS=1`) uses `[32, 2]` from [`TWO_LAYERS_FROM_WIDTH`] wide on.
    pub(super) fn middle_for(closer: bool, two_layers: bool, sides: [u32; 2]) -> [u32; 2] {
        if closer && apart(CLOSER, sides) == CLOSER[0] {
            CLOSER
        } else if two_layers && sides[0] >= TWO_LAYERS_FROM_WIDTH {
            TWO_LAYERS
        } else {
            THEIRS
        }
    }

    /// What medium and high get for a picture with these sides. (Where a ray could not name all of the closer ones they stay as they are.)
    #[cfg(test)]
    pub(super) fn middle(closer: bool, sides: [u32; 2]) -> [u32; 2] {
        middle_for(closer, false, sides)
    }

    pub(super) fn format_middle_line(now: [u32; 2], sides: [u32; 2]) -> String {
        let count = places(now, sides);
        let stock = places(THEIRS, sides);
        if count != stock {
            format!(
                "the engine: at medium and high the light's probes are {} pixels apart, {} at a place ({count} probes, stock {stock}), for a picture of {} by {}",
                now[0], now[1], sides[0], sides[1]
            )
        } else {
            format!(
                "the engine: at medium and high the light's probes are {} pixels apart, {} at a place ({count} probes), for a picture of {} by {}",
                now[0], now[1], sides[0], sides[1]
            )
        }
    }

    extern "system" fn made(reset: usize) {
        let base = BASE.load(Acquire);
        // SAFETY: the engine's functions with the pointer it gave, as it calls them itself first thing; its own number, on a page it writes to, which
        // only the function below reads.
        let (sides, far) = unsafe {
            let side = |at: usize| std::mem::transmute::<usize, extern "system" fn(usize) -> u32>(base + at)(reset);
            (SIDES.map(side), &*((base + HOW_FAR) as *const AtomicU32))
        };
        let by = apart(OWN, sides);
        if far.swap(by, Relaxed) != by {
            tracing::info!("the engine: at the finest quality the light's probes are {by} pixels apart now, for a picture of {} by {}", sides[0], sides[1]);
        }
        let closer_in = PROBES_16.is_in_place();
        let two_in = TWO_LAYERS_ON.load(Acquire);
        if closer_in || two_in {
            let now = middle_for(closer_in && PROBES_16.works(), two_in, sides);
            for row in MIDDLES {
                for (n, value) in now.into_iter().enumerate() {
                    // SAFETY: as above; `install` has found the engine's own numbers there.
                    unsafe { &*((base + row + n * 4) as *const AtomicU32) }.store(value, Relaxed);
                }
            }
            tracing::info!("{}", format_middle_line(now, sides));
        }
        // SAFETY: the function whose place this took, with its own argument.
        unsafe { std::mem::transmute::<usize, extern "system" fn(usize)>(ENGINES.load(Acquire))(reset) }
    }

    /// # Safety
    /// See [`super::super::install`].
    pub(super) unsafe fn install(base: usize) -> Result<(), String> {
        const WHAT: &str = "how far apart the light's probes are";
        // SAFETY: the engine's code and its own table, which nobody runs or reads yet.
        unsafe {
            super::super::change(base, LIMIT_READ, &HAS, &GETS, WHAT)?;
            let there = ((base + HOW_FAR) as *const [u32; 2]).read_unaligned();
            if there != OWN {
                return Err(format!("the engine: {WHAT} at +{HOW_FAR:#x} is another: {there:?}"));
            }
            BASE.store(base, Release);
            super::super::before(base, &SETUP, made as *const () as usize, &ENGINES, WHAT)?;
            let middles_ok = MIDDLES.iter().all(|&row| ((base + row) as *const [u32; 2]).read_unaligned() == THEIRS);
            if PROBES_16.wanted() {
                if !crate::render::finds_with_rays() {
                    PROBES_16.is_not("ray tracing is off, and there our own estimate writes over this light");
                } else if !middles_ok {
                    PROBES_16.is_not("the engine's own numbers for medium and high are others");
                } else {
                    PROBES_16.is_there("at medium and high the light's probes are 16 pixels apart, one at a place");
                }
            }
            if xiaohu_native_core::switch::on(TWO_LAYERS_SWITCH) {
                if !crate::render::finds_with_rays() {
                    tracing::info!("the engine: two-layer probes left out: ray tracing is off, and there our own estimate writes over this light ({TWO_LAYERS_SWITCH}=1)");
                } else if !middles_ok {
                    tracing::warn!("the engine: two-layer probes left out: the engine's own numbers for medium and high are others ({TWO_LAYERS_SWITCH}=1)");
                } else {
                    TWO_LAYERS_ON.store(true, Release);
                    tracing::info!(
                        "the engine: at medium and high from {TWO_LAYERS_FROM_WIDTH} drawn pixels wide on, the light's probes are 32 pixels apart, 2 at a place ({TWO_LAYERS_SWITCH}=0: not)"
                    );
                }
            }
            Ok(())
        }
    }
}

/// The sun's shadows are drawn in four layers around the camera, which end some 3, 11, 40 and 160 metres from it. The hour and the weather ask for all
/// four, but the consoles' profiles (both) allow three. Buildings were not drawn into the last one then, and whatever was more than 40 metres away
/// stood in the sun: the shadow of a tall building ended in a line across the road. With `XIAOHU_NATIVE_SUN_SHADOW_LAYERS=1` there are all four without rays.
/// (With rays, which can trace the sun's shadows instead, the profile's number stays.) Off by itself: the fourth is drawn on the very cards that go without
/// rays to be fast enough, and nobody has measured what it takes. Where a mod has changed the place, its change stays.
///
/// # Safety
/// See [`super::install`].
unsafe fn sun_layers(base: usize, profiles: &Load, all: bool) -> Result<(), String> {
    if !all {
        return Ok(());
    }
    // SAFETY: by contract.
    unsafe { super::mend(base, profiles.rva, profiles.old, profiles.new, "how far the sun's shadows reach") }
}

/// Keeps directional sun shadows (CSM) on the already-allocated full-resolution target instead of
/// dropping to half width (e.g. 2048 -> 1024 at High) in busy scenes and right after entering the
/// world (`XIAOHU_NATIVE_FULL_SUN_SHADOWS=1`, off by itself).
///
/// Every address and byte sequence below is proved for retail build 1.0.2.1 (`b99f876b...`) in our
/// Classic `apps/xiaohu/src/sharp_shadows.rs`: `+0x0146_E483` is the sole call (`call +0x0328_2450`)
/// asking whether to fall back to half-res sun shadows, returning a boolean in `al`. Replacing that
/// 5-byte call with `xor eax, eax; nop dword ptr [rax]` keeps full resolution without a detour. All
/// four surrounding/callee sites are checked first; any mismatch refuses the patch and logs a warning.
///
/// `XIAOHU_NATIVE_HALF_SUN_SHADOWS=1` is for tests alone and does the opposite: the answer is always yes. In that form the title draws the sun's maps at
/// half width and filters them for every other pixel, by programs of their own (`be6ce5d849d51127`, `922e1d0ee1e19a85`). Some players have it for
/// minutes; on our bench a drive by day has it hardly ever, so what is wrong in it does not show there.
mod full_sun_shadows {
    const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";
    pub(super) const SWITCH: &str = "XIAOHU_NATIVE_FULL_SUN_SHADOWS";
    pub(super) const ALWAYS_HALF: &str = "XIAOHU_NATIVE_HALF_SUN_SHADOWS";

    /// Sole call to `HALF_FN` (`ShouldUseHalfResShadows(view) -> al`).
    pub(super) const HALF_CALL: usize = 0x0146_E483;
    pub(super) const HALF_FN: usize = 0x0328_2450;
    /// `call +0x0328_2450` (`disp32 = 0x0328_2450 - (0x0146_E483 + 5) = 0x01E1_3FC8`).
    pub(super) const HALF_CALL_WAS: [u8; 5] = [0xE8, 0xC8, 0x3F, 0xE1, 0x01];
    /// `xor eax, eax; nop dword ptr [rax]` (returns `false` in `al`, same 5-byte length).
    pub(super) const HALF_CALL_IS: [u8; 5] = [0x31, 0xC0, 0x0F, 0x1F, 0x00];
    /// `mov eax, 1` (returns `true`).
    pub(super) const HALF_CALL_YES: [u8; 5] = [0xB8, 0x01, 0x00, 0x00, 0x00];

    /// Retail 1.0.2.1 sites verified before patching (`apps/xiaohu/src/sharp_shadows.rs`).
    pub(super) const SITES: [(usize, &[u8]); 4] = [
        (0x0146_E480, &[0x48, 0x89, 0xF1]),
        (HALF_CALL, &HALF_CALL_WAS),
        (0x0146_E488, &[0xC5, 0xA2, 0x2A, 0x05]),
        (HALF_FN, &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x58, 0x48, 0x89, 0xCE]),
    ];

    /// Decodes the relative `E8 rel32` target of `call_bytes` at `site`.
    #[cfg(test)]
    pub(super) fn call_target(site: usize, call_bytes: &[u8; 5]) -> Option<usize> {
        if call_bytes[0] != 0xE8 {
            return None;
        }
        let disp = i32::from_le_bytes([call_bytes[1], call_bytes[2], call_bytes[3], call_bytes[4]]);
        Some(site.checked_add(5)?.wrapping_add_signed(disp as isize))
    }

    /// Returns the first site whose bytes differ from `base`, or `None` if all match.
    ///
    /// # Safety
    /// Every `(rva, expected)` in `sites` lies within the mapped image at `base`.
    unsafe fn mismatch(base: usize, sites: &[(usize, &[u8])]) -> Option<usize> {
        sites.iter().find_map(|&(rva, expected)| {
            // SAFETY: inside the mapped image, by contract.
            let actual = unsafe { std::slice::from_raw_parts(base.wrapping_add(rva) as *const u8, expected.len()) };
            (actual != expected).then_some(rva)
        })
    }

    /// Verifies `sites` and patches `patch_rva` from `HALF_CALL_WAS` to `is`.
    /// Refuses and logs on any mismatch or patch error without aborting startup.
    ///
    /// # Safety
    /// `base` maps every site in `sites` and `patch_rva`, and no thread executes `patch_rva`.
    pub(super) unsafe fn apply_sites(base: usize, sites: &[(usize, &[u8])], patch_rva: usize, is: &[u8; 5]) -> bool {
        // SAFETY: by contract.
        if let Some(at) = unsafe { mismatch(base, sites) } {
            tracing::warn!(
                "the engine: full-resolution sun shadows: title+{at:#x} is not the code expected, leaving half-res fallback untouched"
            );
            return false;
        }
        // SAFETY: `HALF_CALL_WAS` was just verified; no title thread runs yet.
        match unsafe { xiaohu_native_loader::patch(base.wrapping_add(patch_rva), &HALF_CALL_WAS, is) } {
            Ok(()) if *is == HALF_CALL_YES => {
                tracing::warn!("the engine: FOR TESTS: sun shadows are always at half resolution and filtered for every other pixel ({ALWAYS_HALF})");
                true
            }
            Ok(()) => {
                tracing::info!("the engine: sun shadows stay at full resolution ({SWITCH}=0: as the title has it)");
                true
            }
            Err(error) => {
                tracing::warn!("the engine: full-resolution sun shadows patch failed ({error}), leaving untouched");
                false
            }
        }
    }

    /// Installs the full-resolution sun-shadow patch when `full` is true on retail 1.0.2.1, else the opposite one for tests when `half` is.
    ///
    /// # Safety
    /// `base` is the mapped image of `crate::title::BUILD` and no title thread runs yet.
    pub(super) unsafe fn install(base: usize, full: bool, half: bool) {
        let is = match (full, half) {
            (true, _) => &HALF_CALL_IS,
            (false, true) => &HALF_CALL_YES,
            (false, false) => return,
        };
        if !crate::title::BUILD.eq_ignore_ascii_case(RETAIL_BUILD) {
            tracing::warn!("the engine: full-resolution sun shadows: unsupported title build, leaving untouched");
            return;
        }
        // SAFETY: by contract.
        let _ = unsafe { apply_sites(base, &SITES, HALF_CALL, is) };
    }
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize, hooks: &'static Hooks) -> Result<(), String> {
    let band = super::known(hooks.stream_band, "the textures' levels")?;
    let turn = super::known(hooks.turn_limit, "the camera's turn")?;
    let layers = super::known(hooks.sun_shadow_layers.as_ref(), "how far the sun's shadows reach")?;
    // SAFETY: by contract.
    unsafe {
        xiaohu_native_loader::replace(base + band.rva, band.entry, level as *const () as usize)
            .map_err(|e| format!("the engine: the textures' levels at +{:#x}: {e}", band.rva))?;
        // It holds the camera's turn between two frames down to a few degrees, so what it says of where things moved is far too little in a fast
        // turn. (Found by SASKOMANDO: NOTICE#22 1.4.2, GPL-3.0.)
        super::change(base, turn.rva, turn.old, turn.new, "the camera's turn")?;
        let layers_env = std::env::var("XIAOHU_NATIVE_SUN_SHADOW_LAYERS").ok().filter(|v| !v.trim().is_empty());
        let want_layers = match layers_env {
            Some(_) => xiaohu_native_core::switch::on("XIAOHU_NATIVE_SUN_SHADOW_LAYERS"),
            None => super::crisp_shadows::wants_sun_layers(),
        };
        sun_layers(base, layers, want_layers && !crate::render::finds_with_rays())?;
        let [full, half] = [full_sun_shadows::SWITCH, full_sun_shadows::ALWAYS_HALF].map(xiaohu_native_core::switch::on);
        full_sun_shadows::install(base, full, half);
        reflections(base)?;
        cells(base)?;
        probes::install(base)?;
    }
    if !crate::settings::screen_effect_kept(ScreenEffect::AimVignette) {
        // The dark edges when the player aims or moves fast: both jumps around them are always taken. (Found by the base's author and ZiZc3, GPL-3.0; `native/NOTICE.md`.)
        let edges = super::known(hooks.aim_vignette.as_ref(), "the dark edges")?;
        for (jump, (rva, code)) in edges.jumps().into_iter().zip(edges.guards) {
            // SAFETY: the engine's code, which nobody runs yet.
            if unsafe { std::slice::from_raw_parts((base + rva) as *const u8, code.len()) } != code {
                return Err(format!("the engine: the dark edges at +{rva:#x} are others"));
            }
            let old = &code[code.len() - 2..];
            // SAFETY: by contract: `jne` becomes `jmp` to the same place.
            unsafe { super::change(base, jump, old, &[0xEB, old[1]], "the dark edges") }?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    static LEVEL_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn textures_are_as_fine_as_the_engine_asks_less_what_the_player_leaves_out() {
        let _guard = LEVEL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let t = [100.0, 400.0, 1600.0];
        let levels = |scale| [0.0, 99.0, 100.0, 400.0, 1e9, f32::NAN].map(|d| level(d, t.as_ptr(), 3, scale));
        assert_eq!(levels(1.0), [3, 3, 2, 1, 0, 0]);
        assert_eq!(levels(4.0), [3, 2, 1, 0, 0, 0]);
        assert_eq!(level(5.0, std::ptr::null(), 0, 1.0), 3);
        leave_out_levels(1);
        assert_eq!(levels(1.0), [2, 2, 1, 0, 0, 0]);
        leave_out_levels(0);
    }

    #[test]
    fn a_ray_can_name_every_probe() {
        let finest = |w, h| probes::apart(probes::OWN, [w, h]);
        for (w, h, by) in [
            (1280, 720, 8),
            (1920, 1080, 8),
            (2560, 1440, 8),
            (2048, 2048, 8),
            (2048, 2049, 16),
            (2960, 1664, 16),
            (3440, 1440, 16),
            (3840, 2160, 16),
            (5120, 2160, 16),
            (7680, 4320, 32),
        ] {
            assert_eq!(finest(w, h), by, "{w} by {h}");
            assert!(w.div_ceil(by) * h.div_ceil(by) <= 65536);
        }
        // What the other qualities ask for stays.
        assert_eq!([[3840, 2160], [7680, 4320]].map(|sides| probes::apart([32, 4], sides)), [32; 2]);
    }

    #[test]
    fn the_suns_shadows_have_all_their_layers_where_that_is_wanted() {
        // (A stand-in for the program, with the jump a little way in.)
        let jump = Load { rva: 0x20, old: &[0x75, 0x1E], new: &[0xEB, 0x1E] };
        let mut image = vec![0x90u8; 0x100];
        image[0x20..0x22].copy_from_slice(jump.old);
        let (before, base) = (image.clone(), image.as_mut_ptr() as usize);
        // SAFETY: this test's own memory.
        unsafe { sun_layers(base, &jump, false) }.unwrap();
        assert!(image == before, "otherwise the profile's number stays");
        // SAFETY: as above.
        unsafe { sun_layers(base, &jump, true) }.unwrap();
        assert_eq!(image[0x20..0x22], *jump.new);
        image[0x20..0x22].copy_from_slice(jump.old);
        assert!(image == before, "nothing else changes");
        // What a mod has put there stays, and the game starts.
        image[0x21] ^= 1;
        let changed = image.clone();
        // SAFETY: as above.
        unsafe { sun_layers(base, &jump, true) }.unwrap();
        assert!(image == changed, "a mod's change stays");
    }

    #[test]
    fn the_finest_reflections_reach_as_far_as_the_middle_ones() {
        // (A stand-in for the program, whose table lies far in.)
        let mut image = vec![0u8; reflections::TABLE + 0x400];
        let base = image.as_mut_ptr() as usize;
        let row = |quality: usize, kind: usize| reflections::TABLE + quality * 0x100 + kind;
        for kind in reflections::KINDS {
            image[row(1, kind)..][..16].copy_from_slice(&bytes(reflections::GETS));
            image[row(3, kind)..][..16].copy_from_slice(&bytes(reflections::HAS));
        }
        let before = image.clone();
        // SAFETY: this test's own memory. (Twice: the second time there is nothing left to do.)
        unsafe { reflections(base).and_then(|()| reflections(base)) }.unwrap();
        for kind in reflections::KINDS {
            assert_eq!(image[row(3, kind)..][..16], bytes(reflections::GETS));
            image[row(3, kind)..][..16].copy_from_slice(&bytes(reflections::HAS));
        }
        assert!(image == before, "nothing else changes");
        // Another table is not touched.
        image[row(3, 0x90)] ^= 1;
        // SAFETY: as above.
        assert!(unsafe { reflections(base) }.is_err());
    }

    #[test]
    fn closer_probes_need_no_more_places_than_the_engine_has() {
        use probes::*;
        for sides in [[1112, 624], [1280, 720], [1488, 832], [1704, 960], [2560, 1440], [3840, 2160]] {
            assert_eq!((middle(true, sides), middle(false, sides)), (CLOSER, THEIRS), "{sides:?}");
            assert!(places(CLOSER, sides) <= places(THEIRS, sides), "{sides:?}");
        }
        // A ray names its probe with 16 bits.
        assert_eq!(middle(true, [7680, 4320]), THEIRS);
        // The rows of the two in the middle: between the coarsest and the finest.
        assert_eq!(MIDDLES, [reflections::TABLE + 0x100, reflections::TABLE + 0x200]);
        assert_eq!(HOW_FAR, reflections::TABLE + 0x300);
    }

    #[test]
    fn two_layer_probes_engage_from_2048_wide_and_report_probe_counts() {
        use probes::*;
        if std::env::var_os(TWO_LAYERS_SWITCH).is_none() {
            assert!(!xiaohu_native_core::switch::on(TWO_LAYERS_SWITCH), "off by itself");
        }
        // Below 2048 drawn pixels wide: stock [32, 4] stays untouched.
        for sides in [[0, 0], [1112, 624], [1280, 720], [1704, 960], [1920, 1080], [2047, 1152]] {
            assert_eq!(middle_for(false, true, sides), THEIRS, "{sides:?}");
            assert_eq!(middle_for(false, false, sides), THEIRS, "{sides:?}");
        }
        // From 2048 drawn pixels wide on: [32, 2] halves probe count while staying within 16-bit probe indices.
        for (sides, want, stock) in [
            ([2048, 1152], 4608, 9216),
            ([2560, 1440], 7200, 14400),
            ([3440, 1440], 9720, 19440),
            ([3840, 2160], 16320, 32640),
        ] {
            assert_eq!(middle_for(false, true, sides), TWO_LAYERS, "{sides:?}");
            assert_eq!(middle_for(false, false, sides), THEIRS, "{sides:?}");
            assert_eq!((places(TWO_LAYERS, sides), places(THEIRS, sides)), (want, stock), "{sides:?}");
            assert!(want <= (1 << 16), "{sides:?}");
        }
        // PROBES_16 takes precedence where it fits; falls back to [32, 2] at 8K where 16 px overflows 16 bits.
        assert_eq!(middle_for(true, true, [2560, 1440]), CLOSER);
        assert_eq!(middle_for(true, true, [3840, 2160]), CLOSER);
        assert_eq!(middle_for(true, true, [7680, 4320]), TWO_LAYERS);
        assert_eq!(places(TWO_LAYERS, [7680, 4320]), 64800);
        // Log line states exact probe count (and stock count when reduced).
        assert_eq!(
            format_middle_line(TWO_LAYERS, [2560, 1440]),
            "the engine: at medium and high the light's probes are 32 pixels apart, 2 at a place (7200 probes, stock 14400), for a picture of 2560 by 1440"
        );
        assert_eq!(
            format_middle_line(THEIRS, [1704, 960]),
            "the engine: at medium and high the light's probes are 32 pixels apart, 4 at a place (6480 probes), for a picture of 1704 by 960"
        );
    }

    #[test]
    fn the_finest_cells_of_light_are_as_wide_as_the_others() {
        let mut image = vec![0u8; reflections::TABLE + 0x400];
        let base = image.as_mut_ptr() as usize;
        let at = |quality: usize| reflections::TABLE + quality * 0x100 + 0xF0;
        let wide = |image: &[u8]| [0, 1, 2, 3].map(|q| u32::from_le_bytes(image[at(q)..][..4].try_into().unwrap()));
        (0..4).for_each(|q| image[at(q)..][..4].copy_from_slice(&[16u32, 16, 16, 32][q].to_le_bytes()));
        let before = image.clone();
        // SAFETY: this test's own memory. (Twice: the second time there is nothing left to do.)
        unsafe { cells(base).and_then(|()| cells(base)) }.unwrap();
        assert_eq!(wide(&image), [16; 4]);
        image[at(3)] = 32;
        assert!(image == before, "nothing else changes");
        // What a mod has put there stays, and the game starts.
        image[at(3)] = 24;
        // SAFETY: as above.
        unsafe { cells(base) }.unwrap();
        assert_eq!(wide(&image), [16, 16, 16, 24]);
    }

    #[test]
    fn full_sun_shadows_call_targets_halfres_predicate_and_verifies_sites() {
        use full_sun_shadows::*;

        // Arithmetic: E8 rel32 at HALF_CALL reaches HALF_FN, and call-site guards are contiguous.
        assert_eq!(call_target(HALF_CALL, &HALF_CALL_WAS), Some(HALF_FN));
        assert_eq!(call_target(HALF_CALL, &HALF_CALL_IS), None);
        assert_eq!(HALF_CALL_WAS.len(), HALF_CALL_IS.len());
        assert_eq!(SITES[0].0 + SITES[0].1.len(), SITES[1].0);
        assert_eq!(SITES[1].0 + SITES[1].1.len(), SITES[2].0);

        // Synthetic image with all four sites packed into 64 bytes.
        let mut image = vec![0xCCu8; 0x40];
        let packed: [(usize, &[u8]); 4] = [
            (0x10, SITES[0].1),
            (0x13, SITES[1].1),
            (0x18, SITES[2].1),
            (0x28, SITES[3].1),
        ];
        for &(off, bytes) in &packed {
            image[off..off + bytes.len()].copy_from_slice(bytes);
        }
        let before = image.clone();

        // Off: touches nothing.
        let base_off = image.as_ptr() as usize;
        // SAFETY: neither is asked for, so `base_off` is never dereferenced.
        unsafe { install(base_off, false, false) };
        assert_eq!(image, before);

        // Mismatch in any site (e.g. callee prologue) refuses and leaves every byte untouched.
        image[0x28] ^= 1;
        let bad = image.clone();
        // SAFETY: this test's own buffer.
        assert!(!unsafe { apply_sites(image.as_mut_ptr() as usize, &packed, 0x13, &HALF_CALL_IS) });
        assert_eq!(image, bad);
        image[0x28] ^= 1;

        // All four sites match: patches only the 5-byte call to `xor eax, eax; nop`.
        // SAFETY: as above.
        assert!(unsafe { apply_sites(image.as_mut_ptr() as usize, &packed, 0x13, &HALF_CALL_IS) });
        assert_eq!(&image[0x13..0x18], &HALF_CALL_IS);
        assert_eq!(&image[0x10..0x13], SITES[0].1);
        assert_eq!(&image[0x18..0x1C], SITES[2].1);
        assert_eq!(&image[0x28..0x28 + SITES[3].1.len()], SITES[3].1);

        // For tests: the same call says yes instead.
        let mut other = before.clone();
        // SAFETY: as above.
        assert!(unsafe { apply_sites(other.as_mut_ptr() as usize, &packed, 0x13, &HALF_CALL_YES) });
        assert_eq!(&other[0x13..0x18], [0xB8, 1, 0, 0, 0]);
        assert!(other[..0x13] == before[..0x13] && other[0x18..] == before[0x18..]);
    }

    #[test]
    fn auto_coarser_composes_with_manual_without_overflow() {
        assert_eq!(effective_coarser(0, 0), 0);
        assert_eq!(effective_coarser(0, 1), 1);
        assert_eq!(effective_coarser(1, 1), 2);
        assert_eq!(effective_coarser(2, 2), 3);
    }

    #[test]
    fn road_sharp_protects_nearest_band_and_thins_far_bands_when_tight() {
        // Off: uniform automatic drop across all bands, including nearest band 3. So it is where something in use lies outside the card.
        assert_eq!([0, 1, 2, 3].map(|b| band_drop(b, 0, 1, false, false)), [1, 1, 1, 1]);
        assert_eq!([0, 1, 2, 3].map(|b| band_drop(b, 0, 1, true, false)), [1, 1, 1, 1]);
        assert_eq!([0, 1, 2, 3].map(|b| band_drop(b, 0, 0, false, false)), [0; 4]);
        // On + auto step: nearest band 3 keeps 0 automatic drop; far/mid bands 0..=2 drop 1.
        assert_eq!([0, 1, 2, 3].map(|b| band_drop(b, 0, 1, false, true)), [1, 1, 1, 0]);
        // On + tight VRAM (even with auto=0): far bands 0..=1 drop 1 to pay for sharp near roads.
        assert_eq!([0, 1, 2, 3].map(|b| band_drop(b, 0, 0, true, true)), [1, 1, 0, 0]);
        // Manual player texture reduction still applies to every band.
        assert_eq!([0, 1, 2, 3].map(|b| band_drop(b, 1, 1, true, true)), [2, 2, 2, 1]);
    }

    #[test]
    fn texture_zone_parser_accepts_numbers_words_and_defaults() {
        assert_eq!(parse_texture_zone(""), None);
        assert_eq!(parse_texture_zone("as"), None);
        assert_eq!(parse_texture_zone("default"), None);
        assert_eq!(parse_texture_zone("as texture quality"), None);
        assert_eq!(parse_texture_zone("0"), Some(0));
        assert_eq!(parse_texture_zone(" Full "), Some(0));
        assert_eq!(parse_texture_zone("1"), Some(1));
        assert_eq!(parse_texture_zone("1 level down"), Some(1));
        assert_eq!(parse_texture_zone("2"), Some(2));
        assert_eq!(parse_texture_zone("2 levels down"), Some(2));
        // Live choice setters round-trip and reset back to following environment.
        let _guard = LEVEL_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_nearest_choice("0");
        set_near_choice("1");
        assert_eq!((nearest_override(), near_override()), (Some(0), Some(1)));
        set_nearest_choice("");
        set_near_choice("");
        assert_eq!((nearest_override(), near_override()), (None, None));
        NEAREST_COARSER.store(ZONE_FOLLOW_ENV, Relaxed);
        NEAR_COARSER.store(ZONE_FOLLOW_ENV, Relaxed);
    }

    #[test]
    fn texture_zone_overrides_clamp_to_texture_quality_and_stay_monotone() {
        // Never coarser than Texture quality itself.
        assert_eq!(effective_zone_drops(0, Some(2), Some(2)), (0, 0, 0));
        assert_eq!(effective_zone_drops(1, Some(2), Some(2)), (1, 1, 1));
        assert_eq!(effective_zone_drops(1, Some(0), Some(2)), (0, 1, 1));
        // Keeping Nearest sharper while Near follows Texture quality (2 down).
        assert_eq!(effective_zone_drops(2, Some(0), None), (0, 2, 2));
        assert_eq!(effective_zone_drops(2, Some(0), Some(1)), (0, 1, 2));
        // Nearest is never blurrier than Near (even if Near is raised while Nearest stays As Texture quality or 1 down).
        assert_eq!(effective_zone_drops(2, None, Some(1)), (1, 1, 2));
        assert_eq!(effective_zone_drops(2, Some(1), Some(0)), (0, 0, 2));
        // Default: all zones match Texture quality.
        assert_eq!(effective_zone_drops(2, None, None), (2, 2, 2));
    }

    #[test]
    fn texture_zone_soft_step_drops_at_most_one_mip_level_per_boundary() {
        let th = [100.0f32, 400.0, 1600.0];
        let at = |d, manual, nearest, near| level_for(d, &th, manual, nearest, near, 0, false, false, |_| 0);

        // Base=2, Nearest=Full(0), Near=As(2): l3=3 -> l2=0 across [100, 400) splits at 100*4^(1/3) (~158.7) and 100*4^(2/3) (~252.0).
        let walk_gap3: Vec<u32> = [50.0, 100.0, 150.0, 170.0, 240.0, 260.0, 399.0, 500.0, 2000.0]
            .into_iter()
            .map(|d| at(d, 2, Some(0), None))
            .collect();
        assert_eq!(walk_gap3, [3, 2, 2, 1, 1, 0, 0, 0, 0]);
        assert!(walk_gap3.windows(2).all(|w| w[0] >= w[1] && w[0] - w[1] <= 1));

        // Base=2, Nearest=Full(0), Near=1 down: l3=3 -> l2=1 across [100, 400) splits at sqrt(100*400) = 200.
        let walk_gap2: Vec<u32> = [50.0, 100.0, 199.0, 201.0, 399.0, 500.0, 2000.0]
            .into_iter()
            .map(|d| at(d, 2, Some(0), Some(1)))
            .collect();
        assert_eq!(walk_gap2, [3, 2, 2, 1, 1, 0, 0]);
        assert!(walk_gap2.windows(2).all(|w| w[0] >= w[1] && w[0] - w[1] <= 1));

        // Base=2, Nearest=Full(0), Near=Full(0): l3=3, l2=2, l1=0 across [400, 1600) splits at sqrt(400*1600) = 800.
        let walk_near_full: Vec<u32> = [50.0, 150.0, 399.0, 400.0, 799.0, 801.0, 1599.0, 2000.0]
            .into_iter()
            .map(|d| at(d, 2, Some(0), Some(0)))
            .collect();
        assert_eq!(walk_near_full, [3, 2, 2, 1, 1, 0, 0, 0]);
        assert!(walk_near_full.windows(2).all(|w| w[0] >= w[1] && w[0] - w[1] <= 1));

        // Degenerate / non-finite thresholds fall back cleanly without NaN/panic.
        assert_eq!(soft_step(3, 0, 150.0, 0.0, 400.0), 0);
        assert_eq!(soft_step(3, 0, f32::NAN, 100.0, 400.0), 0);
        assert_eq!(soft_step(3, 0, 150.0, 400.0, 100.0), 0);
    }

    #[test]
    fn texture_zone_default_matches_plain_band_drop_and_respects_auto_and_pressure() {
        let th = [100.0f32, 400.0, 1600.0];
        for manual in 0..=2 {
            for auto in 0..=2 {
                for (d, band) in [(50.0, 3u32), (200.0, 2), (800.0, 1), (2000.0, 0)] {
                    let expected = band.saturating_sub(band_drop(band, manual, auto, false, false));
                    let got = level_for(d, &th, manual, None, None, auto, false, false, |_| 0);
                    assert_eq!(got, expected, "manual={manual} auto={auto} band={band}");
                }
            }
        }
        // Under VRAM pressure or auto step-down, Nearest=Full still yields so the card stays safe.
        assert_eq!(level_for(50.0, &th, 2, Some(0), None, 1, false, false, |_| 0), 2);
        assert_eq!(level_for(50.0, &th, 2, Some(0), None, 0, false, false, |_| 2), 1);
    }
}
