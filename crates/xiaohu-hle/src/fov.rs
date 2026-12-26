//! The gameplay camera's field of view, build 1.0.2.1 only: the settings'
//! four `fov_*` rows (third and first person, on foot and in a vehicle).
//!
//! The title keeps the frame of the camera it renders (matrix, then at
//! `+0x50` the vertical field of view in degrees, near and far), copies it
//! each tick and makes the main viewport from the copy. The one call that
//! does that is redirected and the copy's field of view widened: the
//! projection, culling, the upscaler's and frame generation's camera all
//! follow from the viewport, and the title's own frame is not written, so
//! nothing compounds. Cutscenes and cinematic cameras are left alone, and with
//! `XIAOHU_FOV_PLAY_ONLY=1` the scenes of loading screens and of the main menu.
//!
//! A value chosen is the horizontal field of view at 16:9 that the title's
//! normal view ([`TITLE_VERTICAL`]) becomes; other views are widened by the
//! same factor on the tangent of the half angle, less the more the title
//! has zoomed in (none from [`ZOOM_VERTICAL`] down, a weapon's scope). A
//! choice never narrows the title's view.

use std::cell::Cell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::Instant;

use xiaohu_game::settings::FovView;
use xiaohu_loader::callhook::{self, Regs};

use crate::vehicle::{self, GameplayState, Seat};

/// The first 16 hex digits of build 1.0.2.1's BLAKE3 hash.
const BUILD_1_0_2_1: &str = "b99f876b74d4a77f";

/// `0x144a24896: call 0x140874e80`, the viewport made from a camera frame
/// (`rcx` the viewport, `rdx` the frame).
const VIEWPORT_CALL_SITE: usize = 0x04a2_4896;
const VIEWPORT_FROM_FRAME: usize = 0x0087_4e80;
/// The vertical field of view in a camera frame, degrees (`f32`).
const FRAME_FOV: usize = 0x50;

/// The title's normal gameplay field of view, vertical degrees: third person
/// on foot (49.6 read in play). First person reads about 54 on foot and 43 in
/// a vehicle, so a value chosen comes out wider or narrower there.
const TITLE_VERTICAL: f32 = 50.0;
/// At and below this the title is zoomed in: not widened.
const ZOOM_VERTICAL: f32 = 20.0;
/// No view is made wider than this, vertical degrees.
const WIDEST_VERTICAL: f32 = 130.0;
/// The time constant of the change from one view's factor to another's.
const EASE_SECONDS: f32 = 0.15;

/// The horizontal degrees chosen for each view, `f32` bits; 0 the title's.
static CHOSEN: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// Address of the `callhook` thunk installed at [`VIEWPORT_CALL_SITE`], or 0.
static VIEWPORT_THUNK: AtomicUsize = AtomicUsize::new(0);

fn slot(view: FovView) -> usize {
    match view {
        FovView::ThirdOnFoot => 0,
        FovView::ThirdVehicle => 1,
        FovView::FirstOnFoot => 2,
        FovView::FirstVehicle => 3,
    }
}

/// The option's value for `view` (`crate::settings`); `None` the title's.
pub fn set(view: FovView, horizontal: Option<f32>) {
    CHOSEN[slot(view)].store(horizontal.map_or(0, f32::to_bits), Ordering::Release);
}

/// The factor on the tangent of the half angle that makes the title's
/// normal view `horizontal` degrees wide at 16:9; at least 1.
fn factor_of(horizontal: f32) -> f32 {
    if horizontal <= 0.0 {
        return 1.0;
    }
    let wanted = (horizontal.to_radians() / 2.0).tan() * 9.0 / 16.0;
    (wanted / (TITLE_VERTICAL.to_radians() / 2.0).tan()).max(1.0)
}

/// The title's vertical `fov` widened by `factor`.
fn widened(fov: f32, factor: f32) -> f32 {
    if factor <= 1.0 || !(1.0..WIDEST_VERTICAL).contains(&fov) {
        return fov;
    }
    let weight = ((fov - ZOOM_VERTICAL) / (TITLE_VERTICAL - ZOOM_VERTICAL)).clamp(0.0, 1.0);
    if weight == 0.0 {
        return fov;
    }
    let factor = 1.0 + (factor - 1.0) * weight;
    let wide = 2.0 * ((fov.to_radians() / 2.0).tan() * factor).atan();
    wide.to_degrees().min(WIDEST_VERTICAL)
}

fn view_of(first_person: bool, seat: Seat) -> FovView {
    match (first_person, seat != Seat::None) {
        (false, false) => FovView::ThirdOnFoot,
        (false, true) => FovView::ThirdVehicle,
        (true, false) => FovView::FirstOnFoot,
        (true, true) => FovView::FirstVehicle,
    }
}

#[derive(Clone, Copy)]
struct Eased {
    /// The view in play last seen, held while a menu or pause is up over it.
    view: Option<FovView>,
    factor: f32,
    at: Option<Instant>,
}

impl Eased {
    /// The factor for this tick: eased from one view to another, at once
    /// into and out of a camera that is not ours (a cut).
    fn step(&mut self, view: Option<FovView>, wanted: f32, seconds: f32) -> f32 {
        let cut = self.view.is_none() || view.is_none();
        self.view = view;
        let part = if cut { 1.0 } else { 1.0 - (-seconds / EASE_SECONDS).exp() };
        self.factor += (wanted - self.factor) * part;
        if (self.factor - wanted).abs() < 0.001 {
            self.factor = wanted;
        }
        self.factor
    }
}

thread_local! {
    static EASED: Cell<Eased> = const { Cell::new(Eased { view: None, factor: 1.0, at: None }) };
}

/// `XIAOHU_FOV_PLAY_ONLY=1` (off by default): the field of view chosen for play is
/// not kept on loading screens and in the main menu. Off until a run has shown
/// what the title's camera and player are there ([`vehicle::play_stands_behind`]
/// says it in the log): let go in the middle of a scene the view would jump.
fn play_only() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::on_either("XIAOHU_FOV_PLAY_ONLY", "VICTORY_FOV_PLAY_ONLY")
    })
}

/// The view the title renders now; `None` for a cutscene or cinematic
/// camera, before the first tick in play, or on a loading screen ([`play_only`]).
fn current_view(held: Option<FovView>) -> Option<FovView> {
    // (Asked either way, for the log.)
    let behind = || vehicle::play_stands_behind() || !play_only();
    let state = vehicle::gameplay_state();
    view_now(state, crate::firstperson::in_view, held, behind)
}

/// [`current_view`] of `state`. Out of play the view `held` stays as long as play
/// stands behind what is shown (`behind`): a pause changes nothing in the picture.
fn view_now(
    state: GameplayState,
    first_person: impl FnOnce() -> bool,
    held: Option<FovView>,
    behind: impl FnOnce() -> bool,
) -> Option<FovView> {
    if !state.in_play {
        return held.filter(|_| behind());
    }
    if state.cinematic {
        return None;
    }
    Some(view_of(first_person(), state.seat))
}

fn adjusted(fov: f32) -> f32 {
    let mut eased = EASED.get();
    let view = current_view(eased.view);
    let wanted = view.map_or(1.0, |v| factor_of(f32::from_bits(CHOSEN[slot(v)].load(Ordering::Acquire))));
    let now = Instant::now();
    let seconds = eased.at.replace(now).map_or(0.0, |was| now.duration_since(was).as_secs_f32());
    let factor = eased.step(view, wanted, seconds);
    EASED.set(eased);
    widened(fov, factor)
}

/// Before the viewport is made: the camera frame's field of view widened.
unsafe extern "C" fn making_viewport(regs: *mut Regs) {
    if CHOSEN.iter().all(|choice| choice.load(Ordering::Acquire) == 0) {
        return;
    }
    // SAFETY: `callhook`'s saved registers.
    let frame = unsafe { (*regs).rdx } as usize;
    if frame == 0 {
        return;
    }
    let at = (frame + FRAME_FOV) as *mut f32;
    // SAFETY: the call's second argument, the title's local copy of the camera frame.
    let fov = unsafe { at.read_unaligned() };
    if let Ok(made) = std::panic::catch_unwind(|| adjusted(fov))
        && made != fov
    {
        // SAFETY: as above.
        unsafe { at.write_unaligned(made) };
    }
}

/// The thunk installed at `0x04a2_4896` by [`install`], or 0 if not hooked.
pub fn viewport_hook_thunk() -> usize {
    VIEWPORT_THUNK.load(Ordering::Acquire)
}

/// The vertical field of view that [`making_viewport`] would currently
/// produce for `fov`, without advancing the easing timer. Used when the
/// opt-in editor title camera chains in front of this hook so its native
/// pose check matches the widened viewport CBV.
pub fn peek_widened(fov: f32) -> f32 {
    if CHOSEN.iter().all(|choice| choice.load(Ordering::Acquire) == 0) {
        return fov;
    }
    let mut eased = EASED.get();
    let view = current_view(eased.view);
    let wanted = view.map_or(1.0, |v| factor_of(f32::from_bits(CHOSEN[slot(v)].load(Ordering::Acquire))));
    let factor = eased.step(view, wanted, 0.0);
    widened(fov, factor)
}

/// Redirects the call that makes the main viewport, if the image is build
/// 1.0.2.1 (`blake3_hex`).
///
/// # Safety
/// `base` is the mapped title image and no title thread runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    if !blake3_hex.to_ascii_lowercase().starts_with(BUILD_1_0_2_1) {
        tracing::warn!("field of view: not for this build, the FOV options do nothing");
        return;
    }
    // SAFETY: the caller's promise; the bytes are checked to be that call first.
    match unsafe { callhook::redirect_call_thunk(base + VIEWPORT_CALL_SITE, base + VIEWPORT_FROM_FRAME, making_viewport) } {
        Ok(thunk) => {
            VIEWPORT_THUNK.store(thunk, Ordering::Release);
            // SAFETY: the caller's image, of the build checked above.
            unsafe { vehicle::enable_telemetry(blake3_hex, base) };
            tracing::info!("field of view: hook installed (F10, the four FOV rows)");
        }
        Err(e) => tracing::warn!(error = %e, "field of view: not hooked, the FOV options do nothing"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn horizontal_at_16_by_9(vertical: f32) -> f32 {
        (2.0 * ((vertical.to_radians() / 2.0).tan() * 16.0 / 9.0).atan()).to_degrees()
    }

    #[test]
    fn the_titles_normal_view_becomes_the_width_chosen() {
        for chosen in [80.0, 100.0, 120.0] {
            let made = widened(TITLE_VERTICAL, factor_of(chosen));
            assert!((horizontal_at_16_by_9(made) - chosen).abs() < 0.01, "{chosen}: {made}");
        }
    }

    #[test]
    fn the_titles_view_is_untouched_by_default_and_never_narrowed() {
        assert_eq!(widened(TITLE_VERTICAL, factor_of(0.0)), TITLE_VERTICAL);
        assert_eq!(widened(TITLE_VERTICAL, factor_of(60.0)), TITLE_VERTICAL);
    }

    #[test]
    fn a_zoomed_view_is_widened_less_and_a_scope_not_at_all() {
        let factor = factor_of(120.0);
        assert_eq!(widened(ZOOM_VERTICAL, factor), ZOOM_VERTICAL);
        assert_eq!(widened(8.0, factor), 8.0);
        let aiming = widened(35.0, factor);
        assert!(aiming > 35.0 && aiming < widened(TITLE_VERTICAL, factor), "{aiming}");
        assert!(widened(100.0, factor) <= WIDEST_VERTICAL);
    }

    #[test]
    fn the_factor_eases_between_views_and_cuts_to_a_cutscene() {
        let mut eased = Eased { view: None, factor: 1.0, at: None };
        assert_eq!(eased.step(Some(FovView::ThirdOnFoot), 1.5, 0.0), 1.5);
        let next = eased.step(Some(FovView::ThirdVehicle), 2.0, 0.016);
        assert!(next > 1.5 && next < 2.0, "{next}");
        assert_eq!(eased.step(None, 1.0, 0.016), 1.0);
    }

    /// Played with a view of one's own, then paused, then a save is loaded.
    #[test]
    fn the_view_of_play_stays_under_a_pause_and_goes_on_a_loading_screen() {
        let state = |in_play, cinematic| GameplayState {
            valid: true,
            in_play,
            seat: Seat::None,
            cinematic,
        };
        let (play, stopped) = (state(true, false), state(false, false));
        let mut eased = Eased {
            view: None,
            factor: 1.0,
            at: None,
        };
        let mut factor = |state, behind: bool| {
            let view = view_now(state, || false, eased.view, || behind);
            eased.step(view, if view.is_some() { 1.5 } else { 1.0 }, 0.016)
        };
        assert_eq!(factor(play, true), 1.5);
        assert_eq!(factor(stopped, true), 1.5, "the pause menu");
        assert_eq!(factor(stopped, false), 1.0, "the loading screen, at once");
        // The picture behind a menu there is not of play either.
        assert_eq!(factor(stopped, true), 1.0);
        assert_eq!(factor(play, true), 1.5, "in play again");
        assert_eq!(factor(state(true, true), true), 1.0);
    }

    #[test]
    fn port2512_camera_threads_have_independent_easing_history() {
        std::thread::spawn(|| {
            EASED.set(Eased { view: Some(FovView::ThirdVehicle), factor: 1.5, at: None });
            assert!(std::thread::spawn(|| EASED.get().view.is_none()).join().unwrap());
            assert_eq!(EASED.get().factor, 1.5);
        }).join().unwrap();
    }

    #[test]
    fn each_view_has_its_own_slot() {
        assert_eq!(view_of(false, Seat::None), FovView::ThirdOnFoot);
        assert_eq!(view_of(false, Seat::Passenger), FovView::ThirdVehicle);
        assert_eq!(view_of(true, Seat::None), FovView::FirstOnFoot);
        assert_eq!(view_of(true, Seat::AircraftPilot), FovView::FirstVehicle);
        let slots = [FovView::ThirdOnFoot, FovView::ThirdVehicle, FovView::FirstOnFoot, FovView::FirstVehicle].map(slot);
        assert_eq!(slots, [0, 1, 2, 3]);
    }

    #[test]
    fn peek_widened_leaves_default_fov_unchanged_without_mutating_eased_state() {
        assert_eq!(viewport_hook_thunk(), 0);
        assert_eq!(peek_widened(49.55), 49.55);
        assert!(EASED.get().at.is_none());
    }
}
