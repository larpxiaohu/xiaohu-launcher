//! Filters of our own behind steps of the engine's, for pictures it makes of a few rays a frame: its fog and smoke ([`fog`]), what water
//! mirrors ([`water`]), and what surfaces and windows do ([`mirrored`]). After NOTICE#08's `external/{fog,water}` (GPL-3.0-or-later).
//!
//! The engine's own step runs as ever and ours goes over what it wrote. Where something is not as it has to be, its picture stays, and the log
//! says once why. The first is off until the player asks (F1, `crate::rows`), the second is on by default (`XIAOHU_NATIVE_WATER_FILTER=0` off;
//! skipped under Ray Reconstruction), and both count from the next frame on; the third is a part (`XIAOHU_NATIVE_CALM_REFLECTIONS=1`, [`CALM_REFLECTIONS`]).
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};

use super::engine::Pipe;
use super::recorder::Recorder;
use super::rr;
use super::textures::Tex;
use crate::engine::parts::CALM_REFLECTIONS;

mod fog;
mod mirrored;
mod water;

/// All pictures of ours here, for [`super::reset`]: the next frame has them made anew.
pub(super) fn takes() -> Vec<windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
    [fog::takes(), water::takes(), mirrored::takes()].concat()
}

static FOG: AtomicBool = AtomicBool::new(false);
static WATER: AtomicBool = AtomicBool::new(true);

/// The player wants the pattern in fog and smoke evened out, or not.
pub(crate) fn ask_fog(on: bool) {
    FOG.store(on, Relaxed);
}

/// The player wants what water mirrors gathered by us, or not.
pub(crate) fn ask_water(on: bool) {
    WATER.store(on, Relaxed);
}

#[cfg(test)]
pub(crate) fn water_asked() -> bool {
    WATER.load(Relaxed)
}

#[cfg(test)]
pub(crate) fn test_lock() -> MutexGuard<'static, ()> {
    held(&tests::ONE)
}

fn held<T>(lock: &'static Mutex<T>) -> MutexGuard<'static, T> {
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

fn size(tex: &Tex) -> [u32; 2] {
    [tex.title.width as u32, tex.title.height]
}

/// Says once that it went well, and once why it did not.
fn said(once: &AtomicU8, what: &str, done: Result<(), String>) {
    match done {
        Ok(()) if once.fetch_or(1, Relaxed) & 1 == 0 => tracing::info!("{what}: filtered"),
        Err(why) if once.fetch_or(2, Relaxed) & 2 == 0 => tracing::warn!("{what}: left as the game made it: {why}"),
        _ => {}
    }
}

impl Recorder {
    /// Behind a dispatch: was it one of those steps, ours follows it.
    ///
    /// # Safety
    /// As [`Recorder::dispatch`], right behind it, with nothing more to come into its list: that ends here.
    pub(super) unsafe fn smooth(&mut self, pipe: Pipe) {
        static SAID: [AtomicU8; 4] = [const { AtomicU8::new(0) }; 4];
        let [fog, water] = [&FOG, &WATER].map(|on| on.load(Relaxed));
        let calm = CALM_REFLECTIONS.on() && mirrored::may();
        let early_dots = fog::early_dots();
        if !(fog || water || calm || early_dots) {
            return;
        }
        let Some(hash) = self.hashes()[0] else { return };
        // SAFETY: the caller's.
        unsafe {
            if early_dots && fog::traced(hash) {
                said(&SAID[3], "dots in fog", self.undot_fog(pipe));
            } else if fog && let Some(moved) = fog::after(hash) {
                said(&SAID[0], "fog and smoke", self.even_fog(pipe, moved));
            } else if water && water::after(hash) && !rr::makes() {
                // (Ray Reconstruction wants the rays as they are, and does this itself.)
                said(&SAID[1], "what water mirrors", self.gather_water(pipe));
            } else if calm && let Some(step) = mirrored::after(hash) && !rr::makes() {
                // (Ray Reconstruction has the rays before any of this.)
                if let Some(done) = self.hold_mirrored(pipe, step) {
                    said(&SAID[2], "what surfaces mirror", done);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "smooth_tests.rs"]
pub(super) mod tests;
