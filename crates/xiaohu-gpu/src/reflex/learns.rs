//! The last layer of the neural forecast ([`super::forecast`]), the one part of it
//! that learns while the game runs.
//!
//! Licensed under GPL-3.0-or-later.
//!
//! The network was taught outside the game, on other places and another card. How far
//! it is off here has a pattern: the card's time beats with two and four frames, and
//! how high that beat is depends on the scene. So a few numbers known at each question
//! are weighed, their sum is added to the network's answer, and when the card is done
//! with the frame the weights are moved towards what would have been right.
//!
//! It is a Kalman filter for weights that drift ([`DRIFT`] a frame): `spread` says how
//! unsure each weight still is, and so how far one frame may move it.
//!
//! - **It cannot run away.** What it adds is held to [`MOST`], a weight to [`HEAVIEST`],
//!   the doubt to what it was at the start ([`UNSURE`]), and a frame that is off by more
//!   than [`USUAL`] counts for less the more it is off.
//! - **It starts from nothing** and forgets all of it at a load, a cutscene or a menu
//!   ([`Learns::forget`]): then the network's answer stands as it is.
//! - Nothing is kept from run to run, written or sent.
//!
//! `tools/neural/learns.py` is the same in Python; a test holds the two against each other.

/// What is added at most, in usual times of a frame.
const MOST: f32 = 0.15;
const HEAVIEST: f32 = 2.0;
/// The variance of a weight at the start, and the most it ever is.
const UNSURE: f32 = 0.2;
/// By so much it grows with each frame.
const DRIFT: f32 = 1e-4;
/// A frame off by more than that (usual times of a frame) counts for less.
const USUAL: f32 = 0.02;
/// The largest feature is the clipped answer times ten. Both ends of the
/// residual are held to [-0.5, 1]. Reject even finite values outside the
/// contract before a product can overflow and poison later answers.
const MAX_FEATURE: f32 = 3.0;
const MAX_ERROR: f32 = 1.5;

pub(super) struct Learns<const D: usize> {
    weights: [f32; D],
    /// The weights' covariance: always symmetric.
    spread: [[f32; D]; D],
}

fn dot<const D: usize>(a: &[f32; D], b: &[f32; D]) -> f32 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

impl<const D: usize> Learns<D> {
    pub fn new() -> Self {
        Self {
            weights: [0.0; D],
            spread: std::array::from_fn(|i| {
                std::array::from_fn(|j| if i == j { UNSURE } else { 0.0 })
            }),
        }
    }

    pub fn forget(&mut self) {
        *self = Self::new();
    }

    /// What to add to the network's answer where `seen` was known.
    pub fn says(&self, seen: &[f32; D]) -> f32 {
        let answer = dot(&self.weights, seen);
        if answer.is_finite() {
            answer.clamp(-MOST, MOST)
        } else {
            0.0
        }
    }

    /// Where `seen` was known, the network was `off` by so much: the frame was done so
    /// much later than it had said.
    pub fn learn(&mut self, seen: &[f32; D], off: f32) {
        if !(-MAX_ERROR..=MAX_ERROR).contains(&off)
            || !seen.iter().all(|x| x.abs() <= MAX_FEATURE)
        {
            return;
        }
        let rest = off - dot(&self.weights, seen);
        let trust = (USUAL / rest.abs().max(1e-9)).min(1.0);
        let doubt: [f32; D] = std::array::from_fn(|i| dot(&self.spread[i], seen));
        let whole = 1.0 + trust * dot(seen, &doubt).max(0.0);
        let gain = doubt.map(|d| d * trust / whole);
        for (weight, gain) in self.weights.iter_mut().zip(gain) {
            *weight = (*weight + gain * rest).clamp(-HEAVIEST, HEAVIEST);
        }
        // (Joseph's form of the update: rounding cannot make a variance negative.)
        let mut less = self.spread;
        for i in 0..D {
            for j in 0..D {
                less[i][j] -= gain[i] * doubt[j];
            }
        }
        let left: [f32; D] = std::array::from_fn(|i| dot(&less[i], seen));
        let noise = trust / (whole * whole);
        for i in 0..D {
            for j in 0..D {
                less[i][j] += noise * doubt[i] * doubt[j] - left[i] * gain[j];
            }
            less[i][i] += DRIFT;
        }
        // No variance over the one at the start; the correlations stay as they are.
        let by: [f32; D] =
            std::array::from_fn(|i| (UNSURE / less[i][i].max(1e-12)).min(1.0).sqrt());
        for i in 0..D {
            for j in 0..D {
                self.spread[i][j] = (less[i][j] + less[j][i]) / 2.0 * (by[i] * by[j]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A beat of two frames, and noise of a few thousandths.
    fn frame(n: u32) -> ([f32; 3], f32) {
        let beat = if n % 2 == 0 { 0.3 } else { -0.3 };
        let noise = ((n * 7_919) % 13) as f32 / 1000.0 - 0.006;
        ([0.3, beat, 0.1], 0.02 + beat / 3.0 * 0.4 + noise)
    }

    #[test]
    fn it_learns_a_beat_and_forgets_it() {
        let mut learns = Learns::<3>::new();
        for n in 0..600 {
            let (seen, off) = frame(n);
            learns.learn(&seen, off);
        }
        for n in 600..620 {
            let (seen, off) = frame(n);
            assert!((learns.says(&seen) - off).abs() < 0.012, "{n}");
            // One frame that is far off (the title was late) moves it little.
            let before = learns.says(&seen);
            learns.learn(&seen, 1.5);
            assert!((learns.says(&seen) - before).abs() < 0.02, "{n}");
        }
        learns.forget();
        assert_eq!(learns.says(&frame(0).0), 0.0);
    }

    #[test]
    fn nothing_makes_it_run_away() {
        let mut learns = Learns::<5>::new();
        let mut seed = 1u64;
        for round in 0..200_000 {
            let mut next = || {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                (seed >> 40) as f32 / (1u64 << 23) as f32 - 1.0
            };
            // Long stretches in which the same is seen again and again, and jumps.
            let seen = match round / 5_000 % 4 {
                0 => std::array::from_fn(|_| 3.0 * next()),
                1 => [0.3, 0.3, 0.0, 0.3, 3.0],
                2 => [0.0; 5],
                _ => [0.3, 0.3 * next().signum(), 0.0, 0.0, 1e-20],
            };
            learns.learn(&seen, 1.5 * next());
            assert!(learns.says(&seen).abs() <= MOST);
            for i in 0..5 {
                let own = learns.spread[i][i];
                assert!(own > 0.0 && own <= UNSURE * 1.0001, "{round}: {own}");
                assert!(learns.weights[i].abs() <= HEAVIEST);
                for j in 0..5 {
                    let both = learns.spread[i][j];
                    assert_eq!(both, learns.spread[j][i]);
                    let most = (own * learns.spread[j][j]).sqrt();
                    assert!(both.abs() <= most * 1.001 + 1e-6, "{round}");
                }
            }
        }
        let before = learns.weights;
        let spread = learns.spread;
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX, f32::MIN] {
            learns.learn(&[bad; 5], 0.0);
            learns.learn(&[0.1; 5], bad);
            assert!(learns.says(&[bad; 5]).abs() <= MOST);
        }
        assert_eq!(learns.weights, before);
        assert_eq!(learns.spread, spread);
    }
}
