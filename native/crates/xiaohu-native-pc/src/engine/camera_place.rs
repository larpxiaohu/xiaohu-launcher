//! Where the picture's camera is, for whoever wants no more of it than the place (`render/by_place.rs`, the part `pipelines_by_place`).
//!
//! The title has two cameras and a word for the one in use ([`super::probe_rest`], [`super::gather_rest`], which read them on the thread of the title's
//! update). Here any thread reads three numbers of it, once a second: one that is written just then may give a place half of this frame and half of the one
//! before, which lies a step beside both and is as good as either for the square of the map it is in.
//!
//! Nothing is changed in the title, and nothing is read unless its code names the two places as this build's does.
use std::sync::OnceLock;

use super::parts::PIPELINES_BY_PLACE;
use super::probe_rest::{CAMERA, CAMERA_IN_USE, CAMERAS, Title, leads};

/// Of a camera: its back direction (third row of stance), its place (fourth row), and its lens (near, far, angle in degrees, aspect; `gather_rest.rs`).
const BACK: usize = 0xE0;
const PLACE: usize = 0xF0;
const LENS: usize = 0x6D0;
/// Further from the map's middle than this (metres) is no place of the game's.
const FAR: f32 = 100_000.0;

static TITLE: OnceLock<Title> = OnceLock::new();

/// What three numbers are worth as a place. Not one that is none, nor the nought that stands there before a camera is.
fn place_of(at: [f32; 3]) -> Option<[f32; 3]> {
    let is_one = at.into_iter().all(|v| v.is_finite() && v.abs() <= FAR) && at != [0.0; 3];
    is_one.then_some(at)
}

/// Where the camera in use is. `None`: the part is not in place, or there is no camera yet.
pub(crate) fn now() -> Option<[f32; 3]> {
    if !PIPELINES_BY_PLACE.is_in_place() {
        return None;
    }
    let title = *TITLE.get()?;
    // SAFETY: the program is mapped for as long as the process is, and these are data of its own that are only read; its code named them ([`install`]).
    let [x, y, z, _] = unsafe {
        let camera = CAMERAS + (title.read::<u32>(CAMERA_IN_USE) & 1) as usize * CAMERA;
        title.read::<[f32; 4]>(camera + PLACE)
    };
    place_of([x, y, z])
}

/// Camera view direction (`back`), world position (`place`), and vertical field of view in degrees (`fov`).
/// `None`: the title's camera places were not verified, or no camera is valid yet.
pub(crate) fn stance_now() -> Option<([f32; 3], [f32; 3], f32)> {
    let title = *TITLE.get()?;
    // SAFETY: the program is mapped for as long as the process is, and these are data of its own that are only read; its code named them ([`install`]).
    let ([bx, by, bz, _], [px, py, pz, _], [_, _, fov, _]) = unsafe {
        let camera = CAMERAS + (title.read::<u32>(CAMERA_IN_USE) & 1) as usize * CAMERA;
        (title.read::<[f32; 4]>(camera + BACK), title.read::<[f32; 4]>(camera + PLACE), title.read::<[f32; 4]>(camera + LENS))
    };
    let place = place_of([px, py, pz])?;
    let back = [bx, by, bz];
    let len2 = bx * bx + by * by + bz * bz;
    let valid_back = back.into_iter().all(f32::is_finite) && (0.5..=1.5).contains(&len2);
    let valid_fov = fov.is_finite() && (1.0..=179.0).contains(&fov);
    (valid_back && valid_fov).then_some((back, place, fov))
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    let wants_place = PIPELINES_BY_PLACE.wanted();
    // SAFETY: code of the program mapped at `base`, by contract.
    let code = |rva: usize| unsafe { std::slice::from_raw_parts((base + rva) as *const u8, 4) };
    let names = super::gather_rest::shared_names();
    if let Some((place, at, _)) = names.into_iter().find(|&(place, at, after)| leads(at, code(at).try_into().unwrap_or_default(), after) != place) {
        if wants_place {
            PIPELINES_BY_PLACE.is_not(&format!("the code at +{at:#x} does not name +{place:#x}"));
        }
        return;
    }
    let _ = TITLE.set(Title(base));
    if wants_place {
        PIPELINES_BY_PLACE.is_there("what draws came to want at a place of the map is asked for from disk before the camera is there");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_place_of_the_map_is_one() {
        assert_eq!(place_of([-778.9, -192.2, 2.0]), Some([-778.9, -192.2, 2.0]));
        assert_eq!(place_of([0.0, 0.0, 0.0]), None, "before there is a camera");
        assert_eq!(place_of([0.0, 0.0, 0.5]), Some([0.0, 0.0, 0.5]));
        assert_eq!(place_of([f32::NAN, 1.0, 1.0]), None);
        assert_eq!(place_of([1.0, f32::NEG_INFINITY, 1.0]), None);
        assert_eq!(place_of([1.0, 1.0, 2.0e5]), None);
    }
}
