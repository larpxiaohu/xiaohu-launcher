//! The engine's own work on mirrored light, which would take from Ray Reconstruction what it is to see: off while that makes the pictures, and back
//! when it does not, for whatever reason. Only a start with it chosen prepares that.
//!
//! * Its two **filters** follow two values. The engine writes them when it reads its settings; those writes go to memory of ours instead
//!   ([`KeptValue`]), so that what it wants is known, and the value its frames read is ours to set.
//! * What it keeps of **earlier frames**, and rays of **screen space**: one instruction each, which lies in eight bytes that are written at once.
//! * **A ray for each pixel**: numbers of its presets, which it reads when it likes. They stay until the game ends.
//!
//! That ray for each pixel is up to four times what the engine traces without it. With `XIAOHU_NATIVE_RR_RAYS=half` or `=quarter` ([`thin`]) a kind of surface
//! that fills the picture gives only some of its points a ray, by the engine's own bound; the points left out are taken care of as those it leaves out
//! already. Small mirrors keep all. Off by itself.
//!
//! That finer grid stays when the filters come back, and the engine's resolve for water with them on is made for the coarse grid alone: water would keep the
//! light it had. With `XIAOHU_NATIVE_RR_WATER_RESOLVE` it takes the one it has for either grid ([`water_goes_on`]). Off by itself.
//!
//! With `XIAOHU_NATIVE_RR_KEEP_FILTERS` nothing of all this is done, as if it had been switched on during play: the filters spread a lone bright ray.
//!
//! The change is made where the engine ended a frame ([`frame`]). (Classic never puts any of it back.)
use std::sync::OnceLock;

use xiaohu_native_game::{CodePatch, KeptValue, KnownBuild};

use super::*;

/// How it stands: 0, nobody has touched them; or they are off, they could not be prepared, they are back.
static NOW: AtomicU8 = AtomicU8::new(0);
pub(super) const OFF: u8 = 1;
pub(super) const STAY: u8 = 2;
pub(super) const BACK: u8 = 3;
/// Frames since a picture was made with it, or since the player asked.
static UNUSED: AtomicU32 = AtomicU32::new(0);
/// After so many without one the engine has its filters back.
const PATIENCE: u32 = 300;

/// A value of the engine's, and where its own writes go.
struct Value {
    value: usize,
    ours: usize,
    bytes: usize,
    /// The instructions that were aimed anew: where, as they are now, as they were.
    aimed: Vec<(usize, Vec<u8>, &'static [u8])>,
}

struct Placed {
    values: Vec<Value>,
    /// Instructions as the engine has them and as they are for the raw rays: where, and both.
    swaps: Vec<(usize, &'static [u8], &'static [u8])>,
    /// Everything there is to it could be done.
    all: bool,
}

static PLACED: OnceLock<Placed> = OnceLock::new();

/// Switch to disable glass-ray incidence/budget decimation while Ray Reconstruction is active (off by default).
const GLASS_RAYS_SWITCH: &str = "XIAOHU_NATIVE_RR_GLASS_RAYS";
/// Switch to hold `cb5504_d(19)` (`eval_rt_stochastic` angle+roughness curve) at `>= [1.0, 2.0]` while RR is active (on by default; `=0` reverts to stock).
const ANGLE_CURVE_SWITCH: &str = "XIAOHU_NATIVE_RR_HOLD_ANGLE";

struct GlassRead {
    engine: usize,
    ours: usize,
    raw: f32,
    aimed: Vec<(usize, Vec<u8>, &'static [u8])>,
}

impl GlassRead {
    fn set(&self, active: bool) {
        // SAFETY: `engine` lies in mapped image data and `ours` is permanent near_data memory (aligned 4B float).
        unsafe {
            let engine = (*(self.engine as *const AtomicU32)).load(Relaxed);
            (*(self.ours as *const AtomicU32)).store(if active { self.raw.to_bits() } else { engine }, Relaxed);
        }
    }

    /// # Safety
    /// Image mapped at startup, nothing executes the patched sites.
    unsafe fn as_it_was(self) {
        for (at, new, old) in self.aimed {
            // SAFETY: bytes verified before restoring.
            let _ = unsafe { xiaohu_native_loader::patch(at, &new, old) };
        }
    }
}

struct AngleRead {
    engine: usize,
    ours: usize,
    min: [f32; 2],
    aimed: Vec<(usize, Vec<u8>, &'static [u8])>,
}

fn held_pair(engine: [f32; 2], min: [f32; 2], active: bool) -> [f32; 2] {
    if !active {
        return engine;
    }
    let lo = if engine[0].is_finite() { engine[0].max(min[0]) } else { min[0] };
    let hi_base = if engine[1].is_finite() { engine[1].max(min[1]) } else { min[1] };
    [lo, hi_base.max(lo + 1.0)]
}

impl AngleRead {
    fn set(&self, active: bool) {
        // SAFETY: `engine` lies in mapped 4-byte-aligned image data (two `f32`s) and `ours` is 8-byte-aligned `near_data`.
        unsafe {
            let a = f32::from_bits((*(self.engine as *const AtomicU32)).load(Relaxed));
            let b = f32::from_bits((*((self.engine + 4) as *const AtomicU32)).load(Relaxed));
            let [lo, hi] = held_pair([a, b], self.min, active);
            let packed = u64::from(lo.to_bits()) | (u64::from(hi.to_bits()) << 32);
            (*(self.ours as *const AtomicU64)).store(packed, Relaxed);
        }
    }

    /// # Safety
    /// Image mapped at startup, nothing executes the patched sites.
    unsafe fn as_it_was(self) {
        for (at, new, old) in self.aimed {
            // SAFETY: bytes verified before restoring.
            let _ = unsafe { xiaohu_native_loader::patch(at, &new, old) };
        }
    }
}

static GLASS_RAYS: OnceLock<Vec<GlassRead>> = OnceLock::new();
static ANGLE_CURVE: OnceLock<Vec<AngleRead>> = OnceLock::new();

fn glass_rays_wanted_from(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

fn angle_curve_wanted_from(raw: Option<&str>) -> bool {
    !raw.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

/// Redirects glass-ray decimation parameter reads to near-data slots so they can toggle live with Ray Reconstruction.
///
/// # Safety
/// The program of this build is mapped at `base` and nothing of it runs yet.
unsafe fn install_glass_rays(base: usize, build: &KnownBuild) -> Result<Vec<GlassRead>, String> {
    let mut all = Vec::new();
    for v in build.glass_rays {
        let engine = base + v.rva;
        let ours = match xiaohu_native_loader::near_data(engine, 8) {
            Ok(at) => at,
            Err(e) => {
                // SAFETY: by contract.
                all.into_iter().for_each(|g: GlassRead| unsafe { g.as_it_was() });
                return Err(format!("{}: {e}", v.name));
            }
        };
        let mut one = GlassRead { engine, ours, raw: v.raw, aimed: Vec::new() };
        for p in v.places {
            let at = base + p.rva;
            let placed = aimed(p.expect, p.address, at, ours).ok_or_else(|| "out of reach".to_owned()).and_then(|new| {
                // SAFETY: by contract; original bytes verified before patching.
                unsafe { xiaohu_native_loader::patch(at, p.expect, &new) }.map_err(|e| e.to_string())?;
                one.aimed.push((at, new, p.expect));
                Ok(())
            });
            if let Err(e) = placed {
                // SAFETY: by contract.
                unsafe { one.as_it_was() };
                // SAFETY: by contract.
                all.into_iter().for_each(|g: GlassRead| unsafe { g.as_it_was() });
                return Err(format!("{} at +{:#x}: {e}", v.name, p.rva));
            }
        }
        one.set(false);
        all.push(one);
    }
    Ok(all)
}

/// Redirects `cb5504_d(19)` (`eval_rt_stochastic` angle+roughness curve) `vmovsd` loads to 8-byte near-data slots.
///
/// # Safety
/// The program of this build is mapped at `base` and nothing of it runs yet.
unsafe fn install_angle_curve(base: usize, build: &KnownBuild) -> Result<Vec<AngleRead>, String> {
    let mut all = Vec::new();
    for v in build.reflection_angle_curve {
        let engine = base + v.rva;
        let ours = match xiaohu_native_loader::near_data(engine, 8) {
            Ok(at) => at,
            Err(e) => {
                // SAFETY: by contract.
                all.into_iter().for_each(|g: AngleRead| unsafe { g.as_it_was() });
                return Err(format!("{}: {e}", v.name));
            }
        };
        let mut one = AngleRead { engine, ours, min: v.min, aimed: Vec::new() };
        for p in v.places {
            let at = base + p.rva;
            let placed = aimed(p.expect, p.address, at, ours).ok_or_else(|| "out of reach".to_owned()).and_then(|new| {
                // SAFETY: by contract; original bytes verified before patching.
                unsafe { xiaohu_native_loader::patch(at, p.expect, &new) }.map_err(|e| e.to_string())?;
                one.aimed.push((at, new, p.expect));
                Ok(())
            });
            if let Err(e) = placed {
                // SAFETY: by contract.
                unsafe { one.as_it_was() };
                // SAFETY: by contract.
                all.into_iter().for_each(|g: AngleRead| unsafe { g.as_it_was() });
                return Err(format!("{} at +{:#x}: {e}", v.name, p.rva));
            }
        }
        one.set(false);
        all.push(one);
    }
    Ok(all)
}

/// Syncs redirected glass-ray parameters between all-4-rays (when RR is active) and the engine's own values.
pub(super) fn sync_glass_rays() {
    if let Some(glass) = GLASS_RAYS.get() {
        let active = on() && super::super::upscaler::is_dlss();
        glass.iter().for_each(|r| r.set(active));
    }
}

/// Syncs redirected `cb5504_d(19)` angle+roughness curve pairs between `[1.0, 2.0]` floor (when raw reflections run) and stock.
pub(super) fn sync_angle_curve() {
    if let Some(curve) = ANGLE_CURVE.get() {
        // (Only beside the raw form of the program that says which points get a ray: it gives none at all where the curve ends, and the usual one fades.)
        let active = on() && super::super::upscaler::is_dlss() && super::takes_raw(Some(super::MATERIAL_MASK));
        curve.iter().for_each(|r| r.set(active));
    }
}

pub(super) fn now() -> u8 {
    NOW.load(Relaxed)
}

/// The engine's reflections are the raw ones of this frame, of a ray for each pixel.
pub(super) fn raw() -> bool {
    now() == OFF && PLACED.get().is_some_and(|p| p.all)
}

/// A picture was made with it, or the player asks for it now.
pub(super) fn used() {
    UNUSED.store(0, Relaxed);
}

/// Has the engine write a value into memory of ours.
///
/// # Safety
/// The program of this build is mapped at `base` and nothing of it runs yet.
unsafe fn keep(base: usize, v: &KeptValue) -> Result<Value, String> {
    let at = base + v.rva;
    let ours = xiaohu_native_loader::near_data(at, 8).map_err(|e| e.to_string())?;
    // SAFETY: the value lies in the program's own data, and there is room for it at `ours`.
    unsafe { std::ptr::copy_nonoverlapping(at as *const u8, ours as *mut u8, v.bytes) };
    let mut value = Value { value: at, ours, bytes: v.bytes, aimed: Vec::new() };
    for p in v.places {
        let at = base + p.rva;
        let placed = aimed(p.expect, p.address, at, ours).ok_or_else(|| "out of reach".to_owned()).and_then(|new| {
            // SAFETY: by contract; the bytes are compared.
            unsafe { xiaohu_native_loader::patch(at, p.expect, &new) }.map_err(|e| e.to_string())?;
            value.aimed.push((at, new, p.expect));
            Ok(())
        });
        if let Err(e) = placed {
            // SAFETY: by contract.
            unsafe { value.as_it_was() };
            return Err(format!("+{:#x}: {e}", p.rva));
        }
    }
    Ok(value)
}

/// An instruction at `at` that names its memory by the way from its own end, four bytes from `address` on, for memory at `to`.
pub(super) fn aimed(instruction: &[u8], address: usize, at: usize, to: usize) -> Option<Vec<u8>> {
    let way = i32::try_from(to as i64 - (at + instruction.len()) as i64).ok()?;
    let mut new = instruction.to_vec();
    new.get_mut(address..address + 4)?.copy_from_slice(&way.to_le_bytes());
    Some(new)
}

impl Value {
    /// The engine writes it itself again.
    ///
    /// # Safety
    /// As [`keep`].
    unsafe fn as_it_was(self) {
        for (at, new, old) in self.aimed {
            // SAFETY: by contract; the bytes are compared.
            let _ = unsafe { xiaohu_native_loader::patch(at, &new, old) };
        }
    }

    /// The engine's frames find nothing there, or what the engine wrote last.
    fn set(&self, off: bool) {
        // SAFETY: both stay for as long as the program does. The engine's threads read the value while it is written: it is one number, on its own size.
        unsafe {
            match self.bytes {
                1 => (*(self.value as *const AtomicU8)).store(if off { 0 } else { (*(self.ours as *const AtomicU8)).load(Relaxed) }, Relaxed),
                _ => (*(self.value as *const AtomicU32)).store(if off { 0 } else { (*(self.ours as *const AtomicU32)).load(Relaxed) }, Relaxed),
            }
        }
    }
}

/// Which part of its points a kind of surface may give a ray where it fills the picture. The engine takes `4 * part * part`, whole, of four steps: none is one
/// point in four, one is every second.
fn part(word: &str) -> Option<f32> {
    match word {
        "half" => Some(0.55),
        "quarter" => Some(0.4),
        _ => None,
    }
}

/// Bounds the rays in all presets, or in none of them.
///
/// # Safety
/// The program of this build is mapped at `base` and nothing of it runs yet.
unsafe fn thin(base: usize, shares: &[usize], part: f32) -> Result<(), String> {
    let three = |v: f32| [v; 3].map(f32::to_le_bytes).concat();
    let (all, some) = (three(1.0), three(part));
    for (i, &rva) in shares.iter().enumerate() {
        // SAFETY: by contract; the bytes are compared.
        if let Err(e) = unsafe { xiaohu_native_loader::patch(base + rva, &all, &some) } {
            for &rva in &shares[..i] {
                // SAFETY: as above.
                let _ = unsafe { xiaohu_native_loader::patch(base + rva, &some, &all) };
            }
            return Err(format!("+{rva:#x}: {e}"));
        }
    }
    Ok(())
}

/// The switch for [`water_goes_on`]. Off if not set.
const WATER: &str = "XIAOHU_NATIVE_RR_WATER_RESOLVE";

/// Has water take its resolve for either grid, whether the filters are on or off. It stays, as the finer grid does; while Ray Reconstruction makes the
/// pictures it changes nothing, for the filters are off then.
///
/// # Safety
/// The program of this build is mapped at `base` and nothing of it runs yet.
unsafe fn water_goes_on(base: usize, p: &CodePatch) -> Result<(), String> {
    // SAFETY: by contract; the bytes are compared.
    unsafe { xiaohu_native_loader::patch(base.wrapping_add(p.rva), p.expect, p.write) }.map_err(|e| format!("+{:#x}: {e}", p.rva))
}

/// Gets it all ready and off, before the engine runs.
///
/// # Safety
/// The program of this build is mapped at `base` and nothing of it runs yet.
pub(in crate::render) unsafe fn off(base: usize) {
    NOW.store(STAY, Relaxed);
    if xiaohu_native_core::switch::on("XIAOHU_NATIVE_RR_KEEP_FILTERS") {
        tracing::info!("Ray Reconstruction: the engine's reflections stay as they are, with its filters (XIAOHU_NATIVE_RR_KEEP_FILTERS=1)");
        return;
    }
    let Some(build) = xiaohu_native_game::identify(crate::title::BUILD) else { return };
    if glass_rays_wanted_from(std::env::var(GLASS_RAYS_SWITCH).ok().as_deref()) {
        // SAFETY: by contract.
        match unsafe { install_glass_rays(base, build) } {
            Ok(glass) if !glass.is_empty() => {
                tracing::info!("Ray Reconstruction: glass-ray decimation disabled while RR is active ({GLASS_RAYS_SWITCH}=1)");
                let _ = GLASS_RAYS.set(glass);
                sync_glass_rays();
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("Ray Reconstruction: glass-ray decimation stays enabled ({e})"),
        }
    }
    if angle_curve_wanted_from(std::env::var(ANGLE_CURVE_SWITCH).ok().as_deref()) {
        // SAFETY: by contract.
        match unsafe { install_angle_curve(base, build) } {
            Ok(curve) if !curve.is_empty() => {
                tracing::info!("Ray Reconstruction: holding reflection angle curve at >= [1.0, 2.0] while raw reflections run ({ANGLE_CURVE_SWITCH}=0: off)");
                let _ = ANGLE_CURVE.set(curve);
                sync_angle_curve();
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("Ray Reconstruction: reflection angle curve stays stock ({e})"),
        }
    }
    // SAFETY: by contract.
    if let Some(placed) = unsafe { place(base, build) } {
        placed.values.iter().for_each(|v| v.set(true));
        NOW.store(OFF, Relaxed);
        if placed.all {
            if xiaohu_native_core::switch::on(WATER) {
                // SAFETY: by contract.
                match unsafe { water_goes_on(base, &build.water_resolve) } {
                    Ok(()) => tracing::info!("Ray Reconstruction: water goes on mirroring when it is switched off during play ({WATER}=1)"),
                    Err(e) => tracing::warn!("Ray Reconstruction: water may keep old mirrored light when it is switched off during play: the engine's code is another ({e})"),
                }
            }
            tracing::info!("Ray Reconstruction: the engine's reflections: no filters, a ray for each pixel as far as its budget goes, none of screen space, nothing of earlier frames");
            if let Some((word, part)) = xiaohu_native_core::switch::word("XIAOHU_NATIVE_RR_RAYS", &["off", "half", "quarter"]).and_then(|w| Some((w, part(w)?))) {
                // SAFETY: by contract.
                match unsafe { thin(base, build.reflection_shares, part) } {
                    Ok(()) if RAW.load(Relaxed) => tracing::info!("Ray Reconstruction: XIAOHU_NATIVE_RR_RAYS={word} does nothing beside raw reflections, whose programs keep every ray"),
                    Ok(()) => tracing::info!("Ray Reconstruction: a {word} of the points gets a ray where one kind of mirror fills the picture, small ones keep all (XIAOHU_NATIVE_RR_RAYS={word})"),
                    Err(e) => tracing::warn!("Ray Reconstruction: as many rays as ever, the engine's bound is another ({e})"),
                }
            }
        }
        _ = PLACED.set(placed);
    }
}

unsafe fn place(base: usize, build: &KnownBuild) -> Option<Placed> {
    let mut placed = Placed { values: Vec::new(), swaps: Vec::new(), all: true };
    for v in build.denoiser_filters {
        // SAFETY: the caller's.
        match unsafe { keep(base, v) } {
            Ok(value) => placed.values.push(value),
            Err(e) => {
                tracing::warn!("Ray Reconstruction: the engine's filters stay ({}): {e}", v.name);
                // SAFETY: the caller's.
                placed.values.into_iter().for_each(|v| unsafe { v.as_it_was() });
                return None;
            }
        }
    }
    let mut one = |p: &'static CodePatch| {
        // SAFETY: the caller's; the bytes are compared.
        let done = unsafe { xiaohu_native_loader::patch(base + p.rva, p.expect, p.write) };
        if let Err(e) = &done {
            placed.all = false;
            tracing::warn!("Ray Reconstruction: the engine's stays ({} at +{:#x}): {e}", p.name, p.rva);
        }
        done.is_ok()
    };
    let swaps: Vec<_> = build.raw_reflections.iter().filter(|p| one(p)).map(|p| (base + p.rva, p.expect, p.write)).collect();
    build.full_reflections.iter().for_each(|p| _ = one(p));
    placed.swaps = swaps;
    Some(placed)
}

/// The engine ended a frame: they go off or come back, if that is due.
pub(in crate::render) fn frame() {
    sync_glass_rays();
    sync_angle_curve();
    let Some(placed) = PLACED.get() else { return };
    let was = now();
    let off = on() && super::super::upscaler::is_dlss() && UNUSED.fetch_add(1, Relaxed) < PATIENCE;
    placed.values.iter().for_each(|v| v.set(off));
    if off == (was == OFF) {
        return;
    }
    for (at, engine, raw) in &placed.swaps {
        let (old, new) = if off { (engine, raw) } else { (raw, engine) };
        // SAFETY: an instruction of the engine's in eight bytes that are written at once; both of it are whole and as long.
        if let Err(e) = unsafe { xiaohu_native_loader::swap(*at, old, new) } {
            tracing::warn!("Ray Reconstruction: a switch of the engine's at {at:#x} stays: {e}");
        }
    }
    NOW.store(if off { OFF } else { BACK }, Relaxed);
    static SAID: AtomicU32 = AtomicU32::new(0);
    if SAID.fetch_add(1, Relaxed) < 20 {
        tracing::info!("Ray Reconstruction: the engine's own filters of reflections are {}", if off { "off again" } else { "back, as it makes no pictures" });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_is_the_engines_again() {
        let (value, ours) = (AtomicU32::new(4), AtomicU32::new(4));
        let v = Value { value: &raw const value as usize, ours: &raw const ours as usize, bytes: 4, aimed: Vec::new() };
        v.set(true);
        assert_eq!(value.load(Relaxed), 0);
        // (The engine reads its settings meanwhile.)
        ours.store(7, Relaxed);
        v.set(true);
        assert_eq!(value.load(Relaxed), 0);
        v.set(false);
        assert_eq!(value.load(Relaxed), 7);
        // One of a byte leaves its neighbours alone.
        let (value, ours) = (AtomicU32::new(0x0505_0501), AtomicU32::new(1));
        let v = Value { value: &raw const value as usize, ours: &raw const ours as usize, bytes: 1, aimed: Vec::new() };
        v.set(true);
        assert_eq!(value.load(Relaxed), 0x0505_0500);
        v.set(false);
        assert_eq!(value.load(Relaxed), 0x0505_0501);
    }

    /// In a process of its own that has the switch set: nothing of the program is touched. (There is none at 0.)
    #[test]
    fn the_filters_stay_if_asked() {
        const KEEP: &str = "XIAOHU_NATIVE_RR_KEEP_FILTERS";
        if std::env::var(KEEP).is_ok_and(|v| v == "1") {
            // SAFETY: it comes back before it looks at the program.
            unsafe { off(0) };
            assert!(now() == STAY && !raw() && PLACED.get().is_none());
            // (Nor does the end of a frame change that.)
            frame();
            assert!(now() == STAY && !raw());
            return;
        }
        let test = concat!(module_path!(), "::the_filters_stay_if_asked");
        let test = test.split_once("::").unwrap().1;
        let ran = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", test, "--nocapture"]).env(KEEP, "1").output().unwrap();
        let said = String::from_utf8_lossy(&ran.stdout);
        assert!(ran.status.success() && said.contains("1 passed"), "{said}{}", String::from_utf8_lossy(&ran.stderr));
    }

    /// The engine's writes go elsewhere, and the instruction is otherwise the same.
    #[test]
    fn the_engines_writes_are_aimed_anew() {
        let build = xiaohu_native_game::identify(crate::title::BUILD).unwrap();
        let base = 0x1_4000_0000usize;
        for (v, p) in build.denoiser_filters.iter().flat_map(|v| v.places.iter().map(move |p| (v, p))) {
            let at = base + p.rva;
            assert_eq!(aimed(p.expect, p.address, at, base + v.rva).as_deref(), Some(p.expect), "{}", v.name);
            let to = base - 0x1_0000;
            let new = aimed(p.expect, p.address, at, to).unwrap();
            let way = i32::from_le_bytes(new[p.address..p.address + 4].try_into().unwrap());
            assert_eq!((at + new.len()).wrapping_add_signed(way as isize), to);
            assert_eq!((&new[..p.address], &new[p.address + 4..]), (&p.expect[..p.address], &p.expect[p.address + 4..]));
            assert_eq!(aimed(p.expect, p.address, at, at + (1 << 32)), None);
        }
    }

    /// In memory laid out as the program is: all of it gets ready, and what does not fit leaves the engine's as it was.
    #[test]
    fn it_gets_ready_whole_or_leaves_the_filters_alone() {
        use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_NOACCESS, VirtualAlloc};
        let build = xiaohu_native_game::identify(crate::title::BUILD).unwrap();
        // SAFETY: a range of our own, which stays.
        let base = unsafe { VirtualAlloc(None, 0x700_0000, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(base, 0);
        let write = |rva: usize, bytes: &[u8]| {
            let at = (base + rva) as *mut u8;
            // SAFETY: within the range; committing it again keeps what is there.
            unsafe {
                assert!(!VirtualAlloc(Some(at as _), bytes.len(), MEM_COMMIT, PAGE_EXECUTE_READWRITE).is_null());
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), at, bytes.len());
            }
        };
        // SAFETY: of what was written so.
        let read = |rva: usize, len: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) }.to_vec();
        let places = || build.denoiser_filters.iter().flat_map(|v| v.places);
        for v in build.denoiser_filters {
            write(v.rva, &[1, 0, 0, 0][..v.bytes]);
        }
        places().for_each(|p| write(p.rva, p.expect));
        build.raw_reflections.iter().chain(build.full_reflections).for_each(|p| write(p.rva, p.expect));

        // The last place is not as it should be: those before it are the engine's again.
        let last = places().last().unwrap();
        write(last.rva, &vec![0xCC; last.expect.len()]);
        // SAFETY: nothing of it runs.
        assert!(unsafe { place(base, build) }.is_none());
        write(last.rva, last.expect);
        assert!(places().all(|p| read(p.rva, p.expect.len()) == p.expect));
        assert!(build.raw_reflections.iter().all(|p| read(p.rva, p.expect.len()) == p.expect));

        // SAFETY: as above.
        let placed = unsafe { place(base, build) }.unwrap();
        assert!(placed.all && placed.values.len() == build.denoiser_filters.len() && placed.swaps.len() == build.raw_reflections.len());
        assert!(build.raw_reflections.iter().chain(build.full_reflections).all(|p| read(p.rva, p.write.len()) == p.write));
        for (v, at) in placed.values.iter().zip(build.denoiser_filters) {
            v.set(true);
            assert!(read(at.rva, at.bytes).iter().all(|b| *b == 0), "{}", at.name);
            v.set(false);
            assert_eq!(read(at.rva, 1), [1], "{}", at.name);
        }
        for (at, engine, raw) in &placed.swaps {
            // SAFETY: as above.
            unsafe { xiaohu_native_loader::swap(*at, raw, engine) }.unwrap();
        }
        assert!(build.raw_reflections.iter().all(|p| read(p.rva, p.expect.len()) == p.expect));
    }

    /// All presets get the bound, or none where one is not as it should be; and the bounds are the engine's steps that the words say.
    #[test]
    fn the_rays_are_bounded_in_all_presets_or_in_none() {
        use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc};
        let step = |word: &str| part(word).map(|p| (4.0 * p * p) as u32);
        assert_eq!([step("quarter"), step("half"), step("off")], [Some(0), Some(1), None]);
        let shares = xiaohu_native_game::identify(crate::title::BUILD).unwrap().reflection_shares;
        // SAFETY: a range of our own, which stays.
        let base = unsafe { VirtualAlloc(None, 0x700_0000, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(base, 0);
        for &rva in shares {
            // SAFETY: within the range; committing it again keeps what is there.
            assert!(!unsafe { VirtualAlloc(Some((base + rva) as _), 12, MEM_COMMIT, PAGE_READWRITE) }.is_null());
        }
        let at = |rva: usize| (base + rva) as *mut [f32; 3];
        // SAFETY: within that memory, all the way down.
        unsafe {
            shares.iter().for_each(|&rva| at(rva).write([1.0; 3]));
            at(*shares.last().unwrap()).write([1.0, 1.0, 0.9]);
            assert!(thin(base, shares, 0.55).is_err());
            assert!(shares[..shares.len() - 1].iter().all(|&rva| at(rva).read() == [1.0; 3]));
            at(*shares.last().unwrap()).write([1.0; 3]);
            thin(base, shares, 0.55).unwrap();
            assert!(shares.iter().all(|&rva| at(rva).read() == [0.55; 3]));
        }
    }

    /// The jump is the other one afterwards, or nothing is touched.
    #[test]
    fn water_takes_the_resolve_for_either_grid() {
        use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc};
        let p = &xiaohu_native_game::identify(crate::title::BUILD).unwrap().water_resolve;
        // SAFETY: a page of our own, which stays; `base` is only counted from, and nothing of it runs.
        unsafe {
            let page = VirtualAlloc(None, 4096, MEM_RESERVE | MEM_COMMIT, PAGE_EXECUTE_READWRITE).cast::<u8>();
            assert!(!page.is_null());
            let base = (page as usize).wrapping_sub(p.rva);
            let code = || std::slice::from_raw_parts(page, p.expect.len()).to_vec();
            std::ptr::copy_nonoverlapping(p.expect.as_ptr(), page, p.expect.len());
            // Another place for the resolve: left alone.
            page.add(8).write(0x11);
            let was = code();
            assert!(water_goes_on(base, p).is_err());
            assert_eq!(code(), was);
            page.add(8).write(p.expect[8]);
            water_goes_on(base, p).unwrap();
            assert_eq!(code(), p.write);
        }
    }

    #[test]
    fn the_menu_says_whose_filters_run() {
        assert_eq!(behind(&State::Makes, OFF), "");
        assert_eq!(behind(&State::Off, 0), "");
        assert!(behind(&State::Off, BACK).contains("restart with it off"));
        assert!(behind(&State::Not("ray tracing is off".into()), OFF).contains("come back"));
    }

    #[test]
    fn glass_rays_switch_defaults_off_and_opt_in_enables_it() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("false"), Some("no")] {
            assert!(!glass_rays_wanted_from(off), "{off:?}");
        }
        for on in [Some("1"), Some("on"), Some(" ON "), Some("true"), Some("yes")] {
            assert!(glass_rays_wanted_from(on), "{on:?}");
        }
    }

    #[test]
    fn glass_rays_install_redirects_reads_switches_live_and_rolls_back_on_mismatch() {
        use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_NOACCESS, VirtualAlloc};
        let build = xiaohu_native_game::identify(crate::title::BUILD).unwrap();
        // SAFETY: isolated reserved virtual range owned by this test.
        let base = unsafe { VirtualAlloc(None, 0x0B00_0000, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(base, 0);
        let write = |rva: usize, bytes: &[u8]| {
            let at = (base + rva) as *mut u8;
            // SAFETY: within the reserved range.
            unsafe {
                assert!(!VirtualAlloc(Some(at as _), bytes.len(), MEM_COMMIT, PAGE_EXECUTE_READWRITE).is_null());
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), at, bytes.len());
            }
        };
        // SAFETY: reads bytes written into our test image.
        let read = |rva: usize, len: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) }.to_vec();
        let places = || build.glass_rays.iter().flat_map(|v| v.places);
        for (i, v) in build.glass_rays.iter().enumerate() {
            write(v.rva, &(0.25f32 + i as f32).to_le_bytes());
        }
        places().for_each(|p| write(p.rva, p.expect));

        // Corrupt the last load site: earlier redirected sites must roll back cleanly.
        let last = places().last().unwrap();
        write(last.rva, &vec![0xCC; last.expect.len()]);
        // SAFETY: nothing executes in this mock image.
        assert!(unsafe { install_glass_rays(base, build) }.is_err());
        write(last.rva, last.expect);
        assert!(places().all(|p| read(p.rva, p.expect.len()) == p.expect));

        // SAFETY: all 4 sites match retail bytes.
        let installed = unsafe { install_glass_rays(base, build) }.unwrap();
        assert_eq!(installed.len(), build.glass_rays.len());
        for (i, (g, v)) in installed.iter().zip(build.glass_rays).enumerate() {
            let engine_val = 0.25f32 + i as f32;
            // Starts at engine's own value until RR activates.
            let cur = || f32::from_bits(unsafe { (*(g.ours as *const AtomicU32)).load(Relaxed) });
            assert_eq!(cur(), engine_val);
            g.set(true);
            assert_eq!(cur(), v.raw);
            g.set(false);
            assert_eq!(cur(), engine_val);
        }
    }

    #[test]
    fn angle_curve_switch_defaults_on_and_opt_out_disables_it() {
        for on in [None, Some(""), Some("1"), Some("on"), Some("true"), Some("yes")] {
            assert!(angle_curve_wanted_from(on), "{on:?}");
        }
        for off in [Some("0"), Some("off"), Some(" OFF "), Some("false"), Some("no")] {
            assert!(!angle_curve_wanted_from(off), "{off:?}");
        }
        assert_eq!(held_pair([0.5, 1.0], [1.0, 2.0], true), [1.0, 2.0]);
        assert_eq!(held_pair([0.5, 1.0], [1.0, 2.0], false), [0.5, 1.0]);
        assert_eq!(held_pair([1.0, 1.0], [1.0, 2.0], true), [1.0, 2.0]);
        assert_eq!(held_pair([1.5, 2.0], [1.0, 2.0], true), [1.5, 2.5]);
    }

    #[test]
    fn angle_curve_install_redirects_reads_clamps_to_floor_and_rolls_back_on_mismatch() {
        use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_NOACCESS, VirtualAlloc};
        let build = xiaohu_native_game::identify(crate::title::BUILD).unwrap();
        // SAFETY: isolated reserved virtual range owned by this test.
        let base = unsafe { VirtualAlloc(None, 0x0B00_0000, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(base, 0);
        let write = |rva: usize, bytes: &[u8]| {
            let at = (base + rva) as *mut u8;
            // SAFETY: within the reserved range.
            unsafe {
                assert!(!VirtualAlloc(Some(at as _), bytes.len(), MEM_COMMIT, PAGE_EXECUTE_READWRITE).is_null());
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), at, bytes.len());
            }
        };
        // SAFETY: reads bytes written into our test image.
        let read = |rva: usize, len: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) }.to_vec();
        let places = || build.reflection_angle_curve.iter().flat_map(|v| v.places);
        for v in build.reflection_angle_curve {
            write(v.rva, &[0.5f32, 1.0f32].map(f32::to_le_bytes).concat());
        }
        places().for_each(|p| write(p.rva, p.expect));

        let last = places().last().unwrap();
        write(last.rva, &vec![0xCC; last.expect.len()]);
        // SAFETY: nothing executes in this mock image.
        assert!(unsafe { install_angle_curve(base, build) }.is_err());
        write(last.rva, last.expect);
        assert!(places().all(|p| read(p.rva, p.expect.len()) == p.expect));

        // SAFETY: all 3 sites match retail bytes.
        let installed = unsafe { install_angle_curve(base, build) }.unwrap();
        assert_eq!(installed.len(), build.reflection_angle_curve.len());
        for g in &installed {
            let cur = || {
                let w = unsafe { (*(g.ours as *const AtomicU64)).load(Relaxed) };
                [f32::from_bits(w as u32), f32::from_bits((w >> 32) as u32)]
            };
            assert_eq!(cur(), [0.5, 1.0]);
            g.set(true);
            assert_eq!(cur(), [1.0, 2.0]);
            g.set(false);
            assert_eq!(cur(), [0.5, 1.0]);
        }
    }
}
