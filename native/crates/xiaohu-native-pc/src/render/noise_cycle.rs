//! Extends the engine's per-frame dither noise index from an 8-frame cycle to a 64-frame cycle.
//!
//! Shaders for foliage alpha-to-coverage, LOD crossfades, hair strands, and stochastic shadows mask the frame
//! counter with `& 63` (or `& 31`/`& 15`), while the engine wraps the constant-buffer counter every 8 frames.
//! With DLSS 32-phase jitter or Ray Reconstruction, repeating every 8 frames locks dither dots onto identical
//! sub-pixel positions. Extending the counter to 0..63 while keeping its low 3 bits unchanged lets temporal
//! accumulators converge cleanly without disturbing 2x2/4x2 checker shaders.
//!
//! Switch: `XIAOHU_NATIVE_LONG_NOISE` (on by itself; `=0` or `=off` turns it off, `=rr` only while Ray Reconstruction is active, `=1` always on).
//! Whom it is from stands in `native/NOTICE.md`.

use std::sync::{Mutex, OnceLock};

const SWITCH: &str = "XIAOHU_NATIVE_LONG_NOISE";

/// Byte size of the engine's per-frame constant block and offset of its 5 noise-counter words.
pub(super) const FRAME_CB_BYTES: u64 = 0x800;
pub(super) const WORDS_OFFSET: usize = 0x5F0;
pub(super) type CounterWords = [u32; 5];

const ENGINE_PERIOD: u32 = 8;
const EXTENDED_PERIOD: u32 = 64;
const MAX_TRACKED_CBS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Off,
    Always,
    RayReconstructionOnly,
}

fn parse_mode(raw: Option<&str>) -> Mode {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("1" | "on" | "true" | "yes" | "always") => Mode::Always,
        Some("rr") => Mode::RayReconstructionOnly,
        Some("0" | "off" | "false" | "no" | "") => Mode::Off,
        Some(other) => {
            tracing::warn!("{SWITCH}: {other:?} is not a switch word, read as on; use 1 or 0");
            Mode::Always
        }
    }
}

fn active_for(mode: Mode, rr_active: impl FnOnce() -> bool) -> bool {
    match mode {
        Mode::Off => false,
        Mode::Always => true,
        Mode::RayReconstructionOnly => rr_active(),
    }
}

fn is_active() -> bool {
    static MODE: OnceLock<Mode> = OnceLock::new();
    let mode = *MODE.get_or_init(|| parse_mode(std::env::var(SWITCH).ok().as_deref()));
    active_for(mode, super::rr::on)
}

/// Validates that the 5 words at `+0x5f0` encode the same frame index `n < 8` in linear, 4x2, and 3x3 forms.
fn decode_engine_index([n, col4x2, row4x2, mod3, div3]: CounterWords) -> Option<u32> {
    let valid = n < ENGINE_PERIOD
        && col4x2 == ((n & 1) | ((n >> 1) & 2))
        && row4x2 == ((n >> 1) & 1)
        && mod3 == n % 3
        && div3 == n / 3;
    valid.then_some(n)
}

struct CycleTracker {
    buffers: Vec<usize>,
    prev_n: u32,
    epoch: u32,
    logged: bool,
}

impl CycleTracker {
    const fn new() -> Self {
        Self { buffers: Vec::new(), prev_n: 0, epoch: 0, logged: false }
    }

    fn advance(&mut self, object: usize, words: CounterWords) -> Option<u32> {
        let n = decode_engine_index(words)?;
        if !self.buffers.contains(&object) {
            // Require a non-zero counter before adopting a buffer so zero-filled 2 KiB CBs are never touched.
            if n == 0 || self.buffers.len() >= MAX_TRACKED_CBS {
                return None;
            }
            self.buffers.push(object);
        }
        if n < self.prev_n {
            self.epoch = (self.epoch + 1) % (EXTENDED_PERIOD / ENGINE_PERIOD);
        }
        self.prev_n = n;
        Some(n + self.epoch * ENGINE_PERIOD)
    }
}

static TRACKER: Mutex<CycleTracker> = Mutex::new(CycleTracker::new());

/// Returns the replacement 0..63 frame index when `object` is a confirmed per-frame constant block and the switch is active.
pub(super) fn rewrite(object: usize, words: CounterWords) -> Option<u32> {
    if !is_active() {
        return None;
    }
    let mut tracker = TRACKER.lock().unwrap_or_else(|e| e.into_inner());
    let extended = tracker.advance(object, words)?;
    if extended >= ENGINE_PERIOD && !std::mem::replace(&mut tracker.logged, true) {
        tracing::info!("PC renderer: dither noise index extended from {ENGINE_PERIOD} to {EXTENDED_PERIOD} frames ({SWITCH})");
    }
    Some(extended)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(n: u32) -> CounterWords {
        [n, (n & 1) | ((n >> 1) & 2), (n >> 1) & 1, n % 3, n / 3]
    }

    #[test]
    fn default_is_always_and_modes_respect_rr() {
        assert_eq!(parse_mode(None), Mode::Always);
        assert_eq!([Some("0"), Some(" off "), Some(""), Some("false")].map(parse_mode), [Mode::Off; 4]);
        assert_eq!([Some("1"), Some("on"), Some("maybe")].map(parse_mode), [Mode::Always; 3]);
        assert_eq!(parse_mode(Some(" RR ")), Mode::RayReconstructionOnly);

        assert!(!active_for(Mode::Off, || true));
        assert!(active_for(Mode::Always, || false));
        assert!(!active_for(Mode::RayReconstructionOnly, || false));
        assert!(active_for(Mode::RayReconstructionOnly, || true));
    }

    #[test]
    fn validates_five_word_signature_strictly() {
        for n in 0..ENGINE_PERIOD {
            assert_eq!(decode_engine_index(encode(n)), Some(n));
        }
        assert_eq!(decode_engine_index([8, 0, 0, 2, 2]), None);
        assert_eq!(decode_engine_index([5, 3, 0, 2, 2]), None);
        assert_eq!(decode_engine_index([0x3f80_0000, 0, 0, 0, 0]), None);
    }

    #[test]
    fn cycles_zero_to_63_preserving_low_three_bits() {
        let mut tracker = CycleTracker::new();
        // Zero-initialized unrelated block is ignored until a non-zero counter is seen.
        assert_eq!(tracker.advance(0x100, encode(0)), None);
        assert_eq!(tracker.advance(0x100, [42; 5]), None);

        let seq: Vec<u32> = (1..160u32)
            .filter_map(|frame| tracker.advance(0x100 + ((frame & 1) as usize * 0x10), encode(frame % ENGINE_PERIOD)))
            .collect();
        let zero_at = seq.iter().position(|&v| v == 0).expect("wrapped to zero");
        for (i, &val) in seq[zero_at..].iter().enumerate() {
            assert_eq!(val, (i as u32) % EXTENDED_PERIOD);
            assert_eq!(val & 7, (i as u32) & 7);
        }
        // Re-uploading the same frame's block does not advance the epoch.
        let (prev, epoch) = (tracker.prev_n, tracker.epoch);
        assert_eq!(tracker.advance(0x100, encode(prev)), Some(prev + epoch * ENGINE_PERIOD));
        assert_eq!(tracker.epoch, epoch);
    }
}
