//! The sun's shadow is filtered for every other pixel once our hand-written checkerboard programs are ready (`XIAOHU_NATIVE_PC_SUN_EVERY_OTHER=1`; off by itself
//! until turns and blind pairs at 2560x1440 have shown what it saves and how soft edges look under DLAA).
//!
//! The title has two forms of the programs that filter the sun's shadow in screen tiles: full-res (`CS_ShadowRenderTiledCascades`) and checkerboard
//! (`CS_ShadowRenderTiledCascadesCB`, `CS_ShadowRenderTiledCascadesAlphaCB`). Which form a frame takes stands in one byte of the picture's profile (`[to+0x0C]`),
//! and by day in the city the title asks for full-res. Here we set that byte to 1 **without** changing `ShouldUseHalfResShadows` (so the cascade shadow maps keep
//! their full `2048x8192` width), and **only** while [`crate::render::sun_chequered::is_ready`] is true — guaranteeing both hand-written Wave32 checkerboard programs
//! (`be6ce5d849d51127` and `922e1d0ee1e19a85`) are compiled and active on a supported NVIDIA driver, so non-NVIDIA cards, excluded drivers, and frame-1 before PSO
//! compilation never fall back to the slow translated checkerboard shaders.
//!
//! Cutscenes (`script_watch::cutscene_plays()`), close-up views (`is_looked_at_closely()`), Photo Mode (`PHOTO_PARTS`), and runs asking for per-pixel sun shadows
//! (`crisp_shadows::filters_every_pixel()`) are left untouched.
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::*};

use super::crisp_shadows;
use super::parts::SUN_EVERY_OTHER;

const RETAIL_BUILD: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// Once a frame, where the sun's maps are worked out, the title has the profile's numbers for this frame written down ([`PROFILE`]) and takes one byte of them
/// ([`EVERY_OTHER`]) for the filter. This is that call.
const CALL: (usize, [u8; 5]) = (0x97_EDE4, [0xE8, 0x47, 0x1A, 0, 0]);
/// `numbers(profile, to)`; nobody reads what it gives back.
const PROFILE: usize = 0x98_0830;
const EVERY_OTHER: usize = 0x0C;
/// What stands around the call: what it is given, and that the byte goes where the filter's form is chosen (`mov al, [r14+0Ch]; mov [rdi+109h], al`).
#[rustfmt::skip]
const AROUND: [(usize, &[u8]); 3] = [
    (0x97_EDDE, &[0x48, 0x89, 0xD9, 0x4C, 0x89, 0xF2]),
    (0x97_EDE9, &[0x41, 0x8A, 0x46, 0x0C, 0x88, 0x87, 0x09, 0x01, 0x00, 0x00]),
    (PROFILE, &[0x80, 0xB9, 0x8F, 0x01, 0x00, 0x00, 0x01]),
];

static BASE: AtomicUsize = AtomicUsize::new(0);
/// Since the last line: `[asked, own, ours, waiting]` (waiting = part active outside held scenes, but hand-written CB programs not ready yet).
static FRAMES: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];

/// Whether this frame takes the checkerboard sun-shadow filter. `own`: the title's own answer.
fn every_other(own: bool, works: bool, chequered_ready: bool, held_scene: bool) -> bool {
    own || works && chequered_ready && !held_scene
}

unsafe extern "system" fn numbers(profile: usize, to: usize) {
    // SAFETY: the function the title called here, with its arguments; `to` is room on the caller's stack that it just filled, this byte with it.
    let byte = unsafe {
        std::mem::transmute::<usize, unsafe extern "system" fn(usize, usize)>(BASE.load(Acquire) + PROFILE)(profile, to);
        &mut *((to + EVERY_OTHER) as *mut u8)
    };
    let own = *byte != 0;
    let works = SUN_EVERY_OTHER.works();
    let chequered_ready = crate::render::sun_chequered::is_ready();
    let held_scene = crate::script_watch::cutscene_plays() || super::is_looked_at_closely();
    let has = every_other(own, works, chequered_ready, held_scene);
    let waiting = !own && works && !held_scene && !chequered_ready;
    if has && !own {
        *byte = 1;
    }
    for (count, is) in FRAMES.iter().zip([true, own, has && !own, waiting]) {
        count.fetch_add(u32::from(is), Relaxed);
    }
}

/// For the log: how many frames had which form since the last time.
pub(crate) fn line() -> Option<String> {
    let [asked, own, ours, waiting] = FRAMES.each_ref().map(|count| count.swap(0, Relaxed));
    told(asked, own, ours, waiting)
}

fn told(asked: u32, own: u32, ours: u32, waiting: u32) -> Option<String> {
    (asked > 0).then(|| {
        let all = own + ours;
        format!(
            "the sun's shadow: filtered for every other pixel in {all} of {asked} frames, in {own} of them because the engine wanted it, in {ours} by XIAOHU_NATIVE_PC_SUN_EVERY_OTHER (waiting on hand-written programs: {waiting})"
        )
    })
}

/// # Safety
/// See [`super::install`]; before [`super::crisp_shadows`]'s, which may change the code behind the call.
pub(super) unsafe fn install(base: usize) {
    if !SUN_EVERY_OTHER.wanted() {
        return;
    }
    if !crate::title::BUILD.eq_ignore_ascii_case(RETAIL_BUILD) {
        return SUN_EVERY_OTHER.is_not("not for this build (1.0.2.1 only)");
    }
    if crisp_shadows::filters_every_pixel() {
        return SUN_EVERY_OTHER.is_not("this run asks for a sun's shadow that is filtered for every pixel");
    }
    // SAFETY: code of the program mapped at `base`, by contract.
    let other = AROUND.iter().find(|(rva, bytes)| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, bytes.len()) } != *bytes);
    if let Some((rva, _)) = other {
        return SUN_EVERY_OTHER.is_not(&format!("+{rva:#x} is not the code expected"));
    }
    BASE.store(base, Release);
    // SAFETY: by contract; a direct call, compared, and ours takes what that function takes.
    match unsafe { xiaohu_native_loader::call_site(base + CALL.0, &CALL.1, numbers as *const () as usize) } {
        Ok(()) => SUN_EVERY_OTHER.is_there("the sun's shadow is filtered for every other pixel once our hand-written checkerboard programs are ready, outside cutscenes and close-ups"),
        Err(e) => SUN_EVERY_OTHER.is_not(&format!("+{:#x}: {e}", CALL.0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_call_is_the_one_that_writes_the_profiles_numbers_down() {
        let to = i32::from_le_bytes(CALL.1[1..].try_into().unwrap());
        assert_eq!((CALL.0 + 5).wrapping_add_signed(to as isize), PROFILE);
        // What is compared lies right before the call and right behind it, and the byte is the one read there.
        assert_eq!(AROUND[0].0 + AROUND[0].1.len(), CALL.0);
        assert_eq!(AROUND[1].0, CALL.0 + 5);
        assert_eq!(AROUND[1].1[3] as usize, EVERY_OTHER);
    }

    #[test]
    fn the_titles_own_yes_stays_and_requires_hand_written_programs_outside_held_scenes() {
        for own in [false, true] {
            for works in [false, true] {
                for ready in [false, true] {
                    for held in [false, true] {
                        let expected = own || (works && ready && !held);
                        assert_eq!(every_other(own, works, ready, held), expected, "own={own} works={works} ready={ready} held={held}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_line_counts_engine_ours_and_waiting() {
        assert_eq!(told(0, 0, 0, 0), None);
        let line = told(600, 100, 250, 3).unwrap();
        assert!(
            line.contains("in 350 of 600 frames, in 100 of them because the engine wanted it, in 250 by XIAOHU_NATIVE_PC_SUN_EVERY_OTHER (waiting on hand-written programs: 3)"),
            "{line}"
        );
    }
}
