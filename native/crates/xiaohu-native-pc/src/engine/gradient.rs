// SPDX-License-Identifier: GPL-3.0-or-later
//! Smooth mesh-to-mesh LOD transitions (on by itself; `XIAOHU_NATIVE_LOD_GRADIENT=0` turns it off, and [`super::far_detail`] turns it on as ever).
//!
//! Replaces the 5-step static 2x2 dither mask at `+0x4E58060` with a precomputed 16-step rotating
//! mask that slips one phase every 32 pictures so it never phase-locks to DLSS jitter; blends
//! standalone mesh transitions over 400 ms with 3% hysteresis so camera sway does not bounce LODs;
//! and widens group GPU fade bands to 25% of distance (respecting wider authored bands and never
//! crossing the previous LOD boundary).
//!
//! Licence: GPL-3.0-or-later. From **Tequila** 1.0.0 by recompdev (recompdev/tequila, GPL-3.0-or-later), after the native
//! engine of MochaMishu (GPL-3.0-or-later; `native/NOTICE.md` has its name); changed here.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::*};
use std::time::Instant;

const SWITCH: &str = "XIAOHU_NATIVE_LOD_GRADIENT";
const SHARE: f32 = 0.25;
const DURATION_MS: u16 = 400;
const SLACK: f32 = 0.03;
const EXPIRE_FRAMES: u16 = 20;
const FRAME: usize = 0x77A_E494;
const MODELS_IN_FRAME: usize = 0xA15_E128;

struct Site {
    at: usize,
    bytes: &'static [u8],
}

fn matches(base: usize, at: usize, expected: &[u8]) -> bool {
    // SAFETY: mapped retail image checked at startup while idle.
    unsafe { std::slice::from_raw_parts((base + at) as *const u8, expected.len()) == expected }
}

unsafe fn restore(base: usize, at: usize, old: &[u8]) -> Result<(), String> {
    // SAFETY: startup rollback on idle image.
    let live = unsafe { std::slice::from_raw_parts((base + at) as *const u8, old.len()) }.to_vec();
    if live == old {
        return Ok(());
    }
    unsafe { xiaohu_native_loader::patch(base + at, &live, old) }.map_err(|e| e.to_string())
}

/// Band widths in metres. No band crosses the preceding LOD boundary.
fn widths(ends: &[f32; 4], last: usize, share: f32) -> [f32; 3] {
    std::array::from_fn(|i| {
        if i >= last.min(3) {
            return -1.0;
        }
        let step = ends[i] - if i == 0 { 0.0 } else { ends[i - 1] };
        let engines = (if i + 1 == last { 20.0f32 } else { 5.0 }).min(step * 0.5);
        (ends[i] * share).max(engines).min(step)
    })
}

/// Draw the finer model with its neighbour. A fade of -1 draws just one model.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Shown {
    which: u32,
    fade: i32,
}

/// Keep a previously selected coarse mesh just inside its boundary.
fn at_limit(distance: f32, end: f32) -> bool {
    distance < end && distance > end * (1.0 - SLACK)
}

/// One object in one view, packed with a 30-bit tag into a single atomic word.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Transition {
    to: u8,
    from: u8,
    began: u16,
    seen: u16,
}

const FRAME_MASK: u16 = (1 << 14) - 1;

impl Transition {
    fn new(which: u8, seen: u16) -> Transition {
        Transition { to: which, from: which, began: 0, seen: seen & FRAME_MASK }
    }

    fn next(self, choice: u8, slack: bool, frame: u16, now: u16) -> Transition {
        let seen = frame & FRAME_MASK;
        if seen.wrapping_sub(self.seen) & FRAME_MASK > EXPIRE_FRAMES {
            return Transition::new(choice, frame);
        }
        let elapsed = now.wrapping_sub(self.began);
        let current = if self.from != self.to && elapsed >= DURATION_MS {
            Transition { from: self.to, seen, ..self }
        } else {
            Transition { seen, ..self }
        };
        if choice == current.to || (slack && choice + 1 == current.to) || seen == self.seen {
            return current;
        }
        if current.from == current.to {
            let from = if choice > current.to { choice - 1 } else { choice + 1 };
            return Transition { to: choice, from, began: now, seen };
        }
        if choice == current.from {
            Transition { to: current.from, from: current.to, began: now.wrapping_sub(DURATION_MS - elapsed), seen }
        } else {
            current
        }
    }

    fn shown(self, now: u16) -> Shown {
        let elapsed = now.wrapping_sub(self.began);
        if self.from == self.to || elapsed >= DURATION_MS {
            return Shown { which: self.to.into(), fade: -1 };
        }
        let done = i32::from(elapsed) * 255 / i32::from(DURATION_MS);
        let finer = self.to < self.from;
        Shown { which: self.to.min(self.from).into(), fade: if finer { done } else { 255 - done }.min(254) }
    }

    fn pack(self, tag: u64) -> u64 {
        tag << 34 | u64::from(self.to & 3) << 32 | u64::from(self.from & 3) << 30 | u64::from(self.began) << 14 | u64::from(self.seen & FRAME_MASK)
    }

    fn unpack(word: u64) -> Transition {
        Transition { to: (word >> 32 & 3) as u8, from: (word >> 30 & 3) as u8, began: (word >> 14) as u16, seen: word as u16 & FRAME_MASK }
    }
}

/// Four slots per bucket, oldest replaced first. Fixed 256 KiB shared by all workers.
const SLOTS: usize = 1 << 15;
static HISTORY: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];

fn place(thing: usize, view: u32) -> (usize, u64) {
    let hash = ((thing as u64 >> 4) ^ u64::from(view).wrapping_mul(0xD6E8_FEB8_6659_FD93)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    ((hash >> 51) as usize * 4 % SLOTS, (hash >> 20 & ((1 << 30) - 1)) | 1)
}

fn resolve(thing: usize, view: u32, choice: u32, slack: bool, frame: u16, now: u16) -> Shown {
    if choice > 3 {
        return Shown { which: choice, fade: -1 };
    }
    let (first, tag) = place(thing, view);
    let four = &HISTORY[first..first + 4];
    let (at, was) = match four.iter().map(|at| (at, at.load(Relaxed))).find(|(_, word)| word >> 34 == tag) {
        Some((at, word)) => (at, Some(word)),
        None => (four.iter().max_by_key(|at| age(at.load(Relaxed), frame)).unwrap_or(&four[0]), None),
    };
    let kept = was.map_or_else(|| Transition::new(choice as u8, frame), |word| Transition::unpack(word).next(choice as u8, slack, frame, now));
    let next = kept.pack(tag);
    if was != Some(next) {
        at.store(next, Relaxed);
    }
    let other = kept.from == kept.to && u32::from(kept.to) != choice && !(slack && choice + 1 == u32::from(kept.to));
    if other { Shown { which: choice, fade: -1 } } else { kept.shown(now) }
}

fn age(word: u64, frame: u16) -> u16 {
    if word == 0 { u16::MAX } else { (frame & FRAME_MASK).wrapping_sub(Transition::unpack(word).seen) & FRAME_MASK }
}

/// Share a monotonic timestamp across all requests in one engine frame.
unsafe fn now(base: usize) -> (u16, u16) {
    static BEGAN: OnceLock<Instant> = OnceLock::new();
    static AT: AtomicU64 = AtomicU64::new(u64::MAX);
    // SAFETY: aligned frame counter in mapped retail image.
    let frame = unsafe { AtomicU32::from_ptr((base + FRAME) as *mut u32) }.load(Relaxed);
    let at = AT.load(Relaxed);
    if (at >> 32) as u32 == frame {
        return (frame as u16, at as u16);
    }
    let ms = BEGAN.get_or_init(Instant::now).elapsed().as_millis() as u32;
    if let Err(other) = AT.compare_exchange(at, u64::from(frame) << 32 | u64::from(ms), Relaxed, Relaxed) {
        if (other >> 32) as u32 == frame {
            return (frame as u16, other as u16);
        }
    }
    (frame as u16, ms as u16)
}

static MASKS: [[u64; 17]; 16] = {
    const ORDER: [[usize; 4]; 4] = [[0, 2, 3, 1], [3, 0, 1, 2], [1, 3, 2, 0], [2, 1, 0, 3]];
    const FINER: [usize; 4] = [0, 2, 1, 3];
    let mut masks = [[0; 17]; 16];
    let mut turn = 0;
    while turn < 16 {
        let mut i = 0;
        while i < 4 {
            let rank = ORDER[turn % 4][i] * 4 + FINER[(turn / 4 + i) % 4];
            let mut n = rank + 1;
            while n <= 16 {
                masks[turn][n] |= 0xffff << (16 * i);
                n += 1;
            }
            i += 1;
        }
        turn += 1;
    }
    masks
};

fn pixels(fade: u32, rest: bool, picture: u32) -> u64 {
    let turn = picture.wrapping_add(picture >> 5) as usize & 15;
    let fade = fade.min(255);
    let amount = if rest { (2 * fade).saturating_sub(255) } else { fade };
    let bits = MASKS[turn][((amount * 16 + 127) / 255) as usize];
    if rest { !bits } else { bits }
}

const PICTURE: usize = 0x4E5_8110;
static BASE: AtomicUsize = AtomicUsize::new(0);

extern "win64" fn mask(fade: u32, rest: u32) -> u64 {
    // SAFETY: verified engine picture-index getter.
    let picture: extern "win64" fn() -> u32 = unsafe { std::mem::transmute(BASE.load(Acquire) + PICTURE) };
    pixels(fade, rest as u8 != 0, picture())
}

type Ptr = *const u8;
type Scalar = unsafe extern "win64" fn(*mut u32, *mut i32, Ptr, u32, u32, u32, f32, u32, u8, f32);
type Finish = unsafe extern "win64" fn(*mut u32, *mut i32, Ptr, u32, u32, u32, u8, u32);
type Levels = unsafe extern "win64" fn(Ptr, Ptr, Ptr, u8, *mut u16);
type Far = unsafe extern "win64" fn(Ptr, f32, Ptr, u32, u32, f32) -> u32;
type Draw = unsafe extern "win64" fn(Ptr, *mut f32, *mut f32) -> u32;
const FINISH: usize = 0xA1_FE20;
const FAR: usize = 0x35A_4BF0;
static SCALAR_ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static LEVELS_ORIGINAL: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
struct Selection {
    output: usize,
    models: usize,
    last: u32,
    distance: f32,
    factor: f32,
    view: u32,
}

thread_local! {
    static SELECTED: Cell<Option<Selection>> = const { Cell::new(None) };
}

fn selected(models: Ptr) -> Option<Selection> {
    SELECTED.try_with(Cell::take).ok().flatten().filter(|s| s.models == models as usize)
}

#[allow(clippy::too_many_arguments)]
unsafe extern "win64" fn select(
    index: *mut u32,
    fade: *mut i32,
    models: Ptr,
    flags: u32,
    shift: u32,
    last: u32,
    distance: f32,
    least: u32,
    fixed: u8,
    factor: f32,
) {
    // SAFETY: forwards original arguments to verified scalar selector.
    unsafe {
        let original: Scalar = std::mem::transmute(SCALAR_ORIGINAL.load(Acquire));
        original(index, fade, models, flags, shift, last, distance, least, fixed, factor);
    }
    let by_distance = flags.checked_shr(shift).is_some_and(|bits| bits & 7 == 7);
    let eligible = by_distance && fixed == 0 && (1..=3).contains(&last) && !models.is_null() && distance.is_finite() && factor.is_finite() && factor > 0.0;
    let _ = SELECTED.try_with(|slot| {
        slot.set(eligible.then_some(Selection {
            output: index as usize,
            models: models as usize,
            last,
            distance,
            factor,
            view: (shift & 15) | (least & 7) << 4,
        }))
    });
}

impl Selection {
    unsafe fn available(self, models: Ptr, i: u32) -> bool {
        i <= self.last && !unsafe { models.add(0x50 + 8 * i as usize).cast::<Ptr>().read_unaligned() }.is_null()
    }

    unsafe fn ends(self, models: Ptr) -> [f32; 4] {
        let base = BASE.load(Acquire);
        let scale = unsafe { AtomicU32::from_ptr((base + MODELS_IN_FRAME) as *mut u32) }.load(Relaxed);
        let ends = unsafe { models.add(0x70).cast::<[f32; 4]>().read_unaligned() };
        ends.map(|end| end * (self.factor * f32::from_bits(scale)))
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "win64" fn finish(
    index: *mut u32,
    fade: *mut i32,
    models: Ptr,
    flags: u32,
    pass: u32,
    shift: u32,
    fixed: u8,
    opacity: u32,
    object: Ptr,
) {
    let base = BASE.load(Acquire);
    // SAFETY: checked calls; object register and selector outputs remain live.
    unsafe {
        if let Some(s) = selected(models).filter(|s| s.output == index as usize) {
            let choice = index.read_unaligned();
            if choice <= s.last {
                let slack = choice < s.last && at_limit(s.distance, s.ends(models)[choice as usize]);
                let (frame, ms) = now(base);
                let key = object as usize ^ s.models.rotate_left(23);
                let shown = resolve(key, s.view, choice, slack, frame, ms);
                if s.available(models, shown.which) && (shown.fade < 0 || s.available(models, shown.which + 1)) {
                    index.write_unaligned(shown.which);
                    fade.write_unaligned(shown.fade);
                }
            }
        }
        let original: Finish = std::mem::transmute(base + FINISH);
        original(index, fade, models, flags, pass, shift, fixed, opacity);
    }
}

fn between(near: f32, far: f32, ends: &[f32; 4], widths: &[f32; 3], last: usize) -> u16 {
    (0..=last)
        .filter(|&i| (i == 0 || far > ends[i - 1] - widths[i - 1]) && (i == last || near < ends[i]))
        .fold(0, |all, i| all | 1 << i)
}

unsafe extern "win64" fn levels(object: Ptr, thing: Ptr, pass: Ptr, all: u8, bits: *mut u16) {
    let _ = SELECTED.try_with(|slot| slot.set(None));
    // SAFETY: group selector reads this object's mesh table and writes pass bits.
    unsafe {
        let original: Levels = std::mem::transmute(LEVELS_ORIGINAL.load(Acquire));
        original(object, thing, pass, all, bits);
        let models = object.add(8).cast::<Ptr>().read_unaligned();
        let Some(s) = selected(models) else { return };
        let was = bits.read_unaligned();
        let first = (was & 15).trailing_zeros();
        if first >= s.last {
            return;
        }
        let radius = object.add(0x2bc).cast::<f32>().read_unaligned();
        let broad = if (0.0..=100.0).contains(&radius) { 2.0 * radius } else { 0.0 };
        let ends = s.ends(models);
        let wide = widths(&ends, s.last as usize, SHARE);
        let needed = between(s.distance, s.distance + broad, &ends, &wide, s.last as usize);
        let mut extra = needed & !was & (u16::MAX << first);
        let mut result = was;
        while extra != 0 {
            let i = extra.trailing_zeros();
            if !s.available(models, i) {
                break;
            }
            result |= 1 << i;
            extra &= extra - 1;
        }
        bits.write_unaligned(result);
    }
}

unsafe extern "win64" fn far(pass: Ptr, distance: f32, models: Ptr, flags: u32, last: u32, scale: f32) -> u32 {
    // SAFETY: far-point call inside `+0x6DFE0`.
    unsafe {
        let original: Far = std::mem::transmute(BASE.load(Acquire) + FAR);
        let i = original(pass, distance, models, flags, last, scale);
        if let Some(s) = selected(models).filter(|s| s.last == last && i < last && s.distance == distance) {
            let ends = s.ends(models);
            let wide = widths(&ends, last as usize, SHARE);
            if distance > ends[i as usize] - wide[i as usize] && s.available(models, i + 1) {
                return i + 1;
            }
        }
        i
    }
}

fn widen(ends: &[f32; 4], fades: &mut [f32; 4], last: usize) {
    let wide = widths(ends, last, SHARE);
    let mut previous = 0.0;
    for i in 0..last {
        let step = ends[i] - previous;
        if step.is_finite() && step > 0.0 {
            fades[i] = fades[i].min(step).max(wide[i]);
        }
        previous = ends[i];
    }
}

unsafe extern "win64" fn batch(object: Ptr, ends: *mut f32, fades: *mut f32, table: usize) -> u32 {
    // SAFETY: checked caller passes its vtable in `r9` and two 4-float outputs.
    unsafe {
        let original = ((table + 0x188) as *const Draw).read_unaligned();
        let last = original(object, ends, fades);
        let class = table.wrapping_sub(BASE.load(Acquire));
        if matches!(class, 0x646_D060 | 0x646_D6D0 | 0x646_DD30) && (1..=3).contains(&last) {
            let ends = ends.cast::<[f32; 4]>().read_unaligned();
            let mut widths = fades.cast::<[f32; 4]>().read_unaligned();
            widen(&ends, &mut widths, last as usize);
            fades.cast::<[f32; 4]>().write_unaligned(widths);
        }
        last
    }
}

const SCALAR: Site = Site { at: 0xB_0760, bytes: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53] };
const LEVELS: Site = Site { at: 0x8_FE30, bytes: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57] };
const ORDINARY: Site = Site { at: 0x5_1CBB, bytes: &[0xE8, 0x60, 0xE1, 0x9C, 0] };
const RESELECT: Site = Site { at: 0x509_3F8C, bytes: &[0xE8, 0x8F, 0xBE, 0x98, 0xFB] };
const FARTHEST: Site = Site { at: 0x6_E14F, bytes: &[0xE8, 0x9C, 0x6A, 0x53, 3] };
const BATCH: Site = Site { at: 0x35A_3FF4, bytes: &[0xFF, 0x90, 0x88, 1, 0, 0] };
const MASK: Site = Site { at: 0x4E5_8060, bytes: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x20, 0x89, 0xD3, 0x89, 0xCE] };

const SITES: &[&Site] = &[
    &SCALAR,
    &LEVELS,
    &ORDINARY,
    &RESELECT,
    &FARTHEST,
    &BATCH,
    &MASK,
    &Site { at: PICTURE, bytes: &[0x56, 0x48, 0x83, 0xEC, 0x20, 0x80, 0x3D] },
    &Site { at: FINISH, bytes: &[0x56, 0x44, 0x8B, 0x54, 0x24, 0x30] },
    &Site { at: FAR, bytes: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54] },
    &Site { at: 0x35A_4CC7, bytes: &[0xE8, 0x94, 0xBA, 0xB0, 0xFC] },
    &Site { at: 0x5_1C91, bytes: &[0x44, 0x0F, 0xB7, 0x4B, 0x14] },
    &Site { at: 0x509_3F4F, bytes: &[0x45, 0x0F, 0xB7, 0x4E, 0x14] },
    &Site { at: 0x5_1C76, bytes: &[0xC7, 0x44, 0x24, 0x48, 0, 0, 0x80, 0x3F] },
    &Site { at: 0x509_3F36, bytes: &[0xC7, 0x44, 0x24, 0x48, 0, 0, 0x80, 0x3F] },
    &Site { at: 0x35A_3FEE, bytes: &[0x49, 0x8B, 0x07, 0xC5, 0xF8, 0x77] },
    &Site { at: 0x267_86C9, bytes: &[0xFF, 0x05, 0xC5, 0x5D, 0x13, 0x05] },
];

fn stub(prefix: &[u8], to: usize) -> Vec<u8> {
    [prefix, &[0xff, 0x25, 0, 0, 0, 0], &to.to_le_bytes()].concat()
}

unsafe fn put_in(base: usize) -> Result<bool, String> {
    if let Some(site) = SITES.iter().find(|s| !matches(base, s.at, s.bytes)) {
        tracing::warn!("LOD gradient: unexpected code at title+{:#x}, keeping original transitions", site.at);
        return Ok(false);
    }
    BASE.store(base, Release);
    let mut saved = Vec::with_capacity(6);
    // SAFETY: displaced entries are whole position-independent instructions; stubs keep the call ABI.
    let result = unsafe {
        (|| {
            for (site, hook, original) in [
                (&SCALAR, select as *const () as usize, &SCALAR_ORIGINAL),
                (&LEVELS, levels as *const () as usize, &LEVELS_ORIGINAL),
            ] {
                xiaohu_native_loader::detour(base + site.at, site.bytes, &[], hook, original)?;
                saved.push(site);
            }
            for (site, code) in [
                (&ORDINARY, stub(&[0x48, 0x89, 0x5c, 0x24, 0x48], finish as *const () as usize)),
                (&RESELECT, stub(&[0x4c, 0x89, 0x74, 0x24, 0x48], finish as *const () as usize)),
                (&FARTHEST, stub(&[], far as *const () as usize)),
                (&BATCH, stub(&[0x49, 0x89, 0xc1], batch as *const () as usize)),
            ] {
                xiaohu_native_loader::call_stub(base + site.at, site.bytes, &code)?;
                saved.push(site);
            }
            xiaohu_native_loader::replace(base + MASK.at, MASK.bytes, mask as *const () as usize)
        })()
    };
    if let Err(why) = result {
        for site in saved.into_iter().rev() {
            // SAFETY: restoring only our own startup writes while title is idle.
            unsafe { restore(base, site.at, site.bytes) }.map_err(|e| format!("LOD gradient: {why}, rollback failed: {e}"))?;
        }
        tracing::warn!("LOD gradient: {why}, keeping original transitions");
        return Ok(false);
    }
    Ok(true)
}

/// # Safety
/// Retail image for [`crate::title::BUILD`] mapped at `base`; no title threads running.
pub(super) unsafe fn install(base: usize) -> Result<(), String> {
    if !wanted(std::env::var_os(SWITCH).as_deref()) {
        return Ok(());
    }
    // SAFETY: caller guarantees verified idle image.
    if unsafe { put_in(base) }? {
        tracing::info!("the engine: smooth LOD transitions enabled (16-step masks, {DURATION_MS} ms crossfades, 25% group bands; {SWITCH}=0: off)");
    }
    Ok(())
}

/// On by itself; our own switch (`=0`) goes before `XIAOHU_NATIVE_FAR_DETAIL`.
fn wanted(value: Option<&std::ffi::OsStr>) -> bool {
    xiaohu_native_core::switch::default_on_in(SWITCH, value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gradient_is_on_by_itself_and_its_switch_turns_it_off() {
        let on = |v: Option<&str>| wanted(v.map(std::ffi::OsStr::new));
        assert!(on(None) && on(Some("1")) && on(Some(" on ")));
        assert!(!on(Some("0")) && !on(Some("off")) && !on(Some("false")));
    }

    #[test]
    fn bands_are_proportional_and_never_overlap() {
        assert_eq!(widths(&[36.0, 60.0, 90.0, 9998.0], 3, SHARE), [9.0, 15.0, 22.5]);
        assert_eq!(widths(&[40.0, 45.0, 200.0, 9998.0], 3, SHARE), [10.0, 5.0, 50.0]);
        assert_eq!(widths(&[8.0, 16.0, 0.0, 0.0], 1, SHARE), [4.0, -1.0, -1.0]);
        assert_eq!(widths(&[18.0, 30.0, 45.0, 9998.0], 3, 0.0), [5.0, 5.0, 7.5]);
    }

    fn film(mut choice: impl FnMut(u16) -> (u8, bool), frames: u16) -> Vec<Shown> {
        let mut kept = Transition::new(choice(0).0, 0);
        (0..frames)
            .map(|frame| {
                let (to, slack) = choice(frame);
                kept = kept.next(to, slack, frame, frame * 16);
                kept.shown(frame * 16)
            })
            .collect()
    }

    #[test]
    fn both_directions_blend_for_400_ms_then_draw_one_model() {
        for (from, to) in [(0u8, 1u8), (1, 0)] {
            let film = film(|frame| (if frame < 10 { from } else { to }, false), 60);
            assert!(film[..10].iter().all(|s| *s == Shown { which: from.into(), fade: -1 }));
            let changing: Vec<i32> = film.iter().filter(|s| s.fade >= 0).map(|s| s.fade).collect();
            assert_eq!(changing.len(), usize::from(DURATION_MS) / 16);
            assert!(changing.windows(2).all(|w| if to > from { w[0] >= w[1] } else { w[0] <= w[1] }));
            assert_eq!(film.last(), Some(&Shown { which: to.into(), fade: -1 }));
        }
    }

    #[test]
    fn reversing_mid_transition_preserves_opacity_and_hysteresis_stops_sway() {
        let rev = film(|frame| (u8::from((10..20).contains(&frame)), false), 60);
        let steps: Vec<i32> = rev.iter().map(|s| if s.fade < 0 { 255 } else { s.fade }).collect();
        assert!(steps.windows(2).all(|w| (w[0] - w[1]).abs() <= 12));
        assert_eq!(rev.last(), Some(&Shown { which: 0, fade: -1 }));
        assert_eq!([95.0, 98.0, 100.0, 101.0].map(|d| at_limit(d, 100.0)), [false, true, false, false]);
        let sway = film(
            |frame| {
                let d = if frame % 20 < 10 { 100.5 } else { 99.0 };
                (u8::from(d >= 100.0), at_limit(d, 100.0))
            },
            200,
        );
        assert!(sway[30..].iter().all(|s| *s == Shown { which: 1, fade: -1 }));
    }

    #[test]
    fn masks_rotate_without_gaps_and_do_not_lock_to_dlss_jitter() {
        for picture in 0..200 {
            assert_eq!(
                [pixels(0, false, picture), pixels(255, false, picture), pixels(255, true, picture), pixels(0, true, picture)],
                [0, u64::MAX, 0, u64::MAX]
            );
            for fade in 0..=255 {
                let (one, other) = (pixels(fade, false, picture), pixels(fade, true, picture));
                assert_eq!(one | other, u64::MAX);
                assert!(fade > 128 || other == u64::MAX);
            }
        }
        let seen = |phase: u32| (0..64).filter(|round| pixels(100, false, phase + 32 * round) & 1 != 0).count() as f32 / 64.0;
        assert!((0..32).all(|phase| (seen(phase) - 100.0 / 255.0).abs() < 0.07));
    }

    #[test]
    fn group_bands_keep_custom_widths_and_cover_broad_instances() {
        let ends = [18.0, 30.0, 45.0, 9998.0];
        let wide = widths(&ends, 3, SHARE);
        assert_eq!(
            [(5.0, 5.0), (14.0, 14.0), (14.0, 26.0), (31.0, 31.0), (50.0, 90.0)].map(|(near, far)| between(near, far, &ends, &wide, 3)),
            [1, 3, 7, 4, 8]
        );
        let mut fades = [6.0, 5.0, 70.0, -1.0];
        widen(&ends, &mut fades, 3);
        assert_eq!(fades, [6.0, 7.5, 15.0, -1.0]);
    }
}
