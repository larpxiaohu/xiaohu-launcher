//! Hair of strands one drawn pixel wide where DLSS makes the picture, and no blur over it close by: on by itself (`XIAOHU_NATIVE_FINE_HAIR=0` off).
//!
//! The engine draws no strand narrower than two pixels of its own picture, thins them out by an even pattern of dots, and blurs all hair behind its
//! upscaler, for the dots of that one. DLSS makes soft hair with small waves of it. So the two programs that do it (`emit/strands.rs` in the converter)
//! are told here how wide a strand is to be at least, as a part of those two pixels. For the engine's own upscaler, and FSR, all stays as the title
//! has it. Who found that out and measured it stands in NOTICE.md.
//!
//! Both programs ask for it in an NVIDIA card's pack alone, from number 9 on; with an older pack, or on another card, nobody asks and nothing changes.
use crate::engine::parts::FINE_HAIR;

/// One pixel of two.
const NARROW: f32 = 0.5;

/// Live F1 override (`0` = unset / follow [`FINE_HAIR`], `1` = off, `2` = on).
static LIVE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Switches finer hair live from F1 without a restart (`VS_HairStrandGeometry` and `PS_SingleDrawBlurLowMaskUpscale2x`
/// read [`strands`] on every draw when the NVIDIA pack is in use).
pub(crate) fn set(on: bool) {
    LIVE.store(if on { 2 } else { 1 }, std::sync::atomic::Ordering::Relaxed);
}

fn enabled() -> bool {
    if FINE_HAIR.turns() {
        return FINE_HAIR.on();
    }
    match LIVE.load(std::sync::atomic::Ordering::Relaxed) {
        1 => false,
        2 => FINE_HAIR.works(),
        _ => FINE_HAIR.on(),
    }
}

/// The word both programs ask for: nought is the title's own way.
pub(super) fn strands() -> u32 {
    word(enabled(), super::upscaler::is_dlss())
}

fn word(fine: bool, dlss: bool) -> u32 {
    if dlss && fine { NARROW.to_bits() } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strands_are_narrow_with_dlss_alone_and_on_by_default() {
        assert_eq!(f32::from_bits(word(true, true)), 0.5);
        assert_eq!([word(false, false), word(false, true), word(true, false)], [0; 3]);
        LIVE.store(0, std::sync::atomic::Ordering::Relaxed);
        if std::env::var_os("XIAOHU_NATIVE_FINE_HAIR").is_none() && std::env::var_os("XIAOHU_NATIVE_PC_PARTS").is_none() {
            assert!(enabled());
        }
        set(false);
        assert!(!enabled());
        set(true);
        assert!(enabled());
        LIVE.store(0, std::sync::atomic::Ordering::Relaxed);
    }
}