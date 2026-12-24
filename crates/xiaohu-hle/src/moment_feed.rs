//! Gives `xiaohu_gpu::moment` what the title knows of the player, once a frame
//! (from `crate::settings::asking`). Reads only, build 1.0.2.1 only, and only
//! while something wants the moment.

use std::sync::atomic::{AtomicUsize, Ordering};

use xiaohu_gpu::moment;

/// The image, once it is known to be build 1.0.2.1 (0: not).
static BASE: AtomicUsize = AtomicUsize::new(0);

/// Keeps the image's place, if it is a build whose player we can read.
///
/// # Safety
/// `base` is the mapped title image.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    if crate::vehicle::knows_build(blake3_hex) {
        BASE.store(base, Ordering::Release);
    } else if moment::wanted() {
        tracing::warn!("moment: not for this build, nothing that follows speed does anything");
    }
}

/// One frame of the title.
pub(crate) fn frame() {
    if !moment::wanted() {
        return;
    }
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return;
    }
    // SAFETY: `BASE` is set only for the build the reads are for.
    moment::sample(unsafe { crate::vehicle::moment_input(base) });
    xiaohu_gpu::load_governor::frame();
}
