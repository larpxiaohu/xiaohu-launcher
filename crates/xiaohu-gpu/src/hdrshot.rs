//! Captured frames of an HDR10 swap chain made viewable: the back buffer then
//! holds 10-bit PQ (SMPTE ST 2084) code values in BT.2020 primaries, which an
//! 8-bit PNG viewer would read as sRGB (a grey, washed-out picture). Here the
//! codes are decoded to light, converted to BT.709, tone-mapped on luminance
//! so the UI's paper white lands near SDR white and brighter light rolls off
//! into the top of the range (no hard clip), and sRGB-encoded.
//!
//! Plain maths, no GPU work: it runs on the capture thread, only for frames
//! that are saved, only while HDR10 output is active.

/// SMPTE ST 2084 constants.
const M1: f32 = 2610.0 / 16384.0;
const M2: f32 = 2523.0 / 4096.0 * 128.0;
const C1: f32 = 3424.0 / 4096.0;
const C2: f32 = 2413.0 / 4096.0 * 32.0;
const C3: f32 = 2392.0 / 4096.0 * 32.0;

/// PQ code value (0..=1) to light in nits (0..=10000).
pub(crate) fn pq_to_nits(e: f32) -> f32 {
    let e = e.clamp(0.0, 1.0);
    let p = e.powf(1.0 / M2);
    let y = ((p - C1).max(0.0) / (C2 - C3 * p)).powf(1.0 / M1);
    10_000.0 * y
}

/// Light in nits to its PQ code value (0..=1); the inverse of [`pq_to_nits`].
pub(crate) fn nits_to_pq(nits: f32) -> f32 {
    let y = (nits / 10_000.0).clamp(0.0, 1.0).powf(M1);
    ((C1 + C2 * y) / (1.0 + C3 * y)).powf(M2)
}

/// Linear BT.2020 RGB to linear BT.709 RGB (ITU-R BT.2087).
const BT2020_TO_BT709: [[f32; 3]; 3] = [
    [1.660_491, -0.587_641_1, -0.072_849_9],
    [-0.124_550_5, 1.132_899_9, -0.008_349_4],
    [-0.018_150_8, -0.100_578_9, 1.118_729_7],
];

/// Where the shoulder starts, as a part of SDR white: light below it is kept
/// as it is.
const KNEE: f32 = 0.8;

/// The tone curve on luminance relative to paper white (1.0 = paper white):
/// straight up to [`KNEE`], then a Reinhard-style shoulder with the same
/// slope at the knee that approaches 1.0 (SDR white) and never passes it.
/// Paper white lands at 0.9 (sRGB 243 of 255).
pub(crate) fn shoulder(x: f32) -> f32 {
    if x <= KNEE {
        return x.max(0.0);
    }
    let a = 1.0 - KNEE;
    let d = x - KNEE;
    KNEE + a * d / (d + a)
}

/// Linear light (0..=1) to its sRGB code value (0..=1).
pub(crate) fn srgb_encode(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.003_130_8 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

/// Lookup tables for [`Tonemap::pixel`], made once per saved picture.
pub(crate) struct Tonemap {
    /// 10-bit PQ code to linear light relative to paper white.
    light: Vec<f32>,
    /// Linear 0..=1 in 4096 steps to its 8-bit sRGB value.
    encode: Vec<u8>,
}

const ENCODE_STEPS: usize = 4096;

impl Tonemap {
    /// `paper_white`: the nits SDR white (the UI's white) is shown at.
    pub(crate) fn new(paper_white: f32) -> Self {
        let pw = if paper_white.is_finite() && paper_white > 0.0 { paper_white } else { 150.0 };
        let light = (0..1024u32).map(|code| pq_to_nits(code as f32 / 1023.0) / pw).collect();
        let encode = (0..ENCODE_STEPS)
            .map(|i| (srgb_encode(i as f32 / (ENCODE_STEPS - 1) as f32) * 255.0 + 0.5) as u8)
            .collect();
        Self { light, encode }
    }

    /// One pixel's three 10-bit PQ BT.2020 codes to 8-bit sRGB.
    pub(crate) fn pixel(&self, codes: [u32; 3]) -> [u8; 3] {
        let c = codes.map(|v| self.light[(v & 0x3ff) as usize]);
        let m = &BT2020_TO_BT709;
        let mut rgb = [0.0f32; 3];
        for (out, row) in rgb.iter_mut().zip(m) {
            // Colours outside BT.709 come out negative: cut to 0.
            *out = (row[0] * c[0] + row[1] * c[1] + row[2] * c[2]).max(0.0);
        }
        let lum = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
        if lum <= 0.0 {
            return [0; 3];
        }
        let scale = shoulder(lum) / lum;
        let mut top = 0.0f32;
        for v in &mut rgb {
            *v *= scale;
            top = top.max(*v);
        }
        // A saturated colour can still pass 1.0 in one channel: scale the
        // pixel down whole so its hue stays.
        if top > 1.0 {
            for v in &mut rgb {
                *v /= top;
            }
        }
        rgb.map(|v| self.encode[((v.clamp(0.0, 1.0) * (ENCODE_STEPS - 1) as f32) + 0.5) as usize])
    }
}

/// The three colour codes of one `R10G10B10A2` pixel (red in the low bits).
pub(crate) fn unpack_1010102(word: u32) -> [u32; 3] {
    [word & 0x3ff, (word >> 10) & 0x3ff, (word >> 20) & 0x3ff]
}

/// A 10-bit code widened to 16 bits (the top bits repeated in the bottom).
pub(crate) fn widen_10_to_16(v: u32) -> u16 {
    let v = v & 0x3ff;
    ((v << 6) | (v >> 4)) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32, rel: f32) -> bool {
        (a - b).abs() <= rel * b.abs().max(1e-6)
    }

    #[test]
    fn pq_decodes_the_known_points() {
        assert_eq!(pq_to_nits(0.0), 0.0);
        assert!(close(pq_to_nits(1.0), 10_000.0, 1e-4), "{}", pq_to_nits(1.0));
        // Reference code values (ITU-R BT.2100 / BT.2408 tables).
        for (code, nits) in [(0.508_078, 100.0), (0.580_689, 203.0), (0.751_827, 1000.0), (0.902_572, 4000.0)] {
            let got = pq_to_nits(code);
            assert!(close(got, nits, 2e-3), "PQ {code} gave {got} nits, want {nits}");
        }
    }

    #[test]
    fn pq_round_trips() {
        for nits in [0.01f32, 1.0, 80.0, 150.0, 400.0, 1000.0, 2000.0, 9000.0] {
            let back = pq_to_nits(nits_to_pq(nits));
            assert!(close(back, nits, 1e-3), "{nits} -> {back}");
        }
        assert!(close(nits_to_pq(10_000.0), 1.0, 1e-5));
    }

    #[test]
    fn shoulder_is_straight_then_rolls_off_below_white() {
        assert_eq!(shoulder(0.0), 0.0);
        assert_eq!(shoulder(0.5), 0.5);
        assert_eq!(shoulder(KNEE), KNEE);
        assert!(close(shoulder(1.0), 0.9, 1e-6));
        let mut last = 0.0;
        for i in 0..2000 {
            let y = shoulder(i as f32 * 0.05);
            assert!(y >= last && y < 1.0, "monotonic and below white at {i}");
            last = y;
        }
        // 1000 nits over 150 nits paper white: near, not at, white.
        assert!(shoulder(1000.0 / 150.0) > 0.98);
    }

    fn grey(nits: f32) -> [u32; 3] {
        let code = (nits_to_pq(nits) * 1023.0).round() as u32;
        [code; 3]
    }

    #[test]
    fn known_pq_greys_map_to_the_expected_srgb() {
        let t = Tonemap::new(150.0);
        assert_eq!(t.pixel([0; 3]), [0; 3]);
        // Paper white: 0.9 linear = sRGB 243 (10-bit quantisation of the PQ code: +-2).
        let [r, g, b] = t.pixel(grey(150.0));
        assert!(r.abs_diff(g) <= 1 && g.abs_diff(b) <= 1 && (241..=245).contains(&r), "paper white gave {r} {g} {b}");
        // Half of paper white is kept linear: 0.5 -> sRGB 188.
        let [r, ..] = t.pixel(grey(75.0));
        assert!((186..=190).contains(&r), "75 nits gave {r}");
        // The brightest code: just under white, no wrap.
        let [r, ..] = t.pixel([1023; 3]);
        assert!(r >= 253, "10000 nits gave {r}");
        // A brighter paper white shows the same light darker.
        let [dim, ..] = Tonemap::new(300.0).pixel(grey(75.0));
        assert!(dim < 150, "75 nits at 300 paper white gave {dim}");
    }

    #[test]
    fn tone_map_is_monotonic_on_greys() {
        let t = Tonemap::new(200.0);
        let mut last = 0u8;
        for code in 0..1024u32 {
            let [r, g, b] = t.pixel([code; 3]);
            assert!(r.abs_diff(g) <= 1 && g.abs_diff(b) <= 1, "a grey stays grey at {code}");
            assert!(r >= last, "monotonic at {code}");
            last = r;
        }
    }

    #[test]
    fn saturated_bt2020_colours_keep_their_hue() {
        let t = Tonemap::new(150.0);
        // Pure BT.2020 red at 1000 nits: red stays the strongest channel and
        // green / blue are cut at 0 rather than wrapping.
        let code = (nits_to_pq(1000.0) * 1023.0).round() as u32;
        let [r, g, b] = t.pixel([code, 0, 0]);
        assert!(r == 255 && g == 0 && b == 0, "{r} {g} {b}");
        // A BT.709 grey-green stays green-dominant.
        let [r, g, b] = t.pixel([grey(50.0)[0], grey(120.0)[0], grey(50.0)[0]]);
        assert!(g > r && g > b, "{r} {g} {b}");
    }

    #[test]
    fn packing_helpers() {
        let word = 0x3ff | (0x200 << 10) | (0x001 << 20) | (0b11 << 30);
        assert_eq!(unpack_1010102(word), [0x3ff, 0x200, 0x001]);
        assert_eq!(widen_10_to_16(0), 0);
        assert_eq!(widen_10_to_16(0x3ff), 0xffff);
        assert_eq!(widen_10_to_16(0x200), 0x8020);
    }
}
