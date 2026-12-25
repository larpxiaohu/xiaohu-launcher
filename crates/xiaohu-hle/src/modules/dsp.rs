//! The console's audio DSP (`chad.dll`): streams that convolve blocks of
//! float samples with an impulse response (reverb), or run other block
//! transforms, on a coprocessor.
//!
//! A title connects once with a memory block for the DSP, activates
//! streams, and submits one command per block (gains, an input and an
//! output buffer). Activation hands back a status block whose second word is
//! the ticket of the last completed command and whose fourth is its result;
//! the title checks it one block later and treats a late command as an
//! overrun. Commands complete when submitted here.
//!
//! Mono 1024-sample convolution streams are computed on the CPU using
//! partitioned frequency-domain convolution with a 2048-point radix-2 FFT.
//! Unsupported stream kinds, channel counts, or block sizes output silence,
//! which is counted by form and said in the log ([`say_silent_answers`]).
//!
//! Stereo convolution stays among them on purpose. The title has code for it
//! (two channels, an impulse response of two channels, options 2 and 8), but
//! that code does not fit its own streams: it opens them for blocks of 1024
//! frames, 8 KiB for two channels, while each of its 48 input and output
//! buffers is 4 KiB, and it hands over one mixer round of 256 frames per
//! channel (left, then right, the rest zero) without gathering four of them,
//! as its mono code does. It also connects for one channel at most. Computing
//! such a block would read and write past the buffers.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::xasync::E_INVALIDARG;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;

const CONVOLUTION: u32 = 1;
/// Option bits that need a stereo stream, and one convolution refuses.
const STEREO_OPTIONS: u32 = 2 | 8;
const NOT_FOR_CONVOLUTION: u32 = 4;

const BLOCK_SIZE: usize = 1024;
const FFT_SIZE: usize = 2048;
const HALF_BINS: usize = 1024;
/// Half-size complex FFT length for real-valued 2048-point transforms.
const REAL_FFT_M: usize = FFT_SIZE / 2;
const REAL_FFT_HALF: usize = REAL_FFT_M / 2;
const IR_SENTINEL: u32 = 0xFFFF_ACE1;
const IFFT_SCALE: f32 = 2.0 / (FFT_SIZE as f32);

/// Opt-out switch: `VICTORY_DSP_CONVOLVE=0` or `XIAOHU_DSP_CONVOLVE=0` outputs silence.
fn convolve_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let v = std::env::var("XIAOHU_DSP_CONVOLVE")
            .or_else(|_| std::env::var("VICTORY_DSP_CONVOLVE"))
            .ok();
        !matches!(v.as_deref().map(str::trim), Some("0"))
    })
}

/// Pure waste removal switch (`XIAOHU_DSP_CONV_FAST` / `VICTORY_DSP_CONV_FAST`,
/// default ON): batches 4 active convolution partitions per AVX2+FMA pass with
/// 2x bin unrolling and zero-initialized first batch, producing bit-identical
/// IEEE-754 `f32` output in the same ascending-partition order and rounding points.
fn dsp_conv_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let v = std::env::var("XIAOHU_DSP_CONV_FAST")
            .or_else(|_| std::env::var("VICTORY_DSP_CONV_FAST"))
            .ok();
        !matches!(
            v.as_deref().map(|s| s.trim().to_ascii_lowercase()).as_deref(),
            Some("0" | "off" | "false" | "no")
        )
    })
}

/// Optional extra gain multiplier (`VICTORY_DSP_GAIN` / `XIAOHU_DSP_GAIN`, default 1.0
/// on top of `IFFT_SCALE`, matching baseline output level).
fn extra_gain() -> f32 {
    static GAIN: OnceLock<f32> = OnceLock::new();
    *GAIN.get_or_init(|| {
        std::env::var("XIAOHU_DSP_GAIN")
            .or_else(|_| std::env::var("VICTORY_DSP_GAIN"))
            .ok()
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map(|g| g / 2.0)
            .unwrap_or(1.0)
    })
}

/// Fast 1024-point complex FFT + real-2048 pack/unpack tables with contiguous per-stage
/// twiddles and runtime-dispatched AVX2+FMA butterflies & complex MAC.
#[cfg_attr(test, derive(Clone))]
struct FastFft {
    rev: [u16; REAL_FFT_M],
    rev9: [u16; REAL_FFT_HALF],
    stage_cos: Vec<f32>,
    stage_sin_fwd: Vec<f32>,
    stage_sin_inv: Vec<f32>,
    stage_off: [usize; 10],
    r_cos: [f32; REAL_FFT_HALF],
    r_sin: [f32; REAL_FFT_HALF],
    #[cfg(target_arch = "x86_64")]
    has_avx2_fma: bool,
}

static FAST_FFT: OnceLock<FastFft> = OnceLock::new();

fn fast_fft() -> &'static FastFft {
    FAST_FFT.get_or_init(|| {
        let bits = REAL_FFT_M.trailing_zeros();
        let mut rev = [0u16; REAL_FFT_M];
        for (i, slot) in rev.iter_mut().enumerate() {
            *slot = (i.reverse_bits() >> (usize::BITS - bits)) as u16;
        }
        let bits9 = REAL_FFT_HALF.trailing_zeros();
        let mut rev9 = [0u16; REAL_FFT_HALF];
        for (i, slot) in rev9.iter_mut().enumerate() {
            *slot = (i.reverse_bits() >> (usize::BITS - bits9)) as u16;
        }
        let mut stage_cos = Vec::with_capacity(REAL_FFT_M);
        let mut stage_sin_fwd = Vec::with_capacity(REAL_FFT_M);
        let mut stage_sin_inv = Vec::with_capacity(REAL_FFT_M);
        let mut stage_off = [0usize; 10];
        for (s, off) in stage_off.iter_mut().enumerate() {
            *off = stage_cos.len();
            let len = 2usize << s;
            let half = len / 2;
            for k in 0..half {
                let a = -2.0 * std::f64::consts::PI * k as f64 / len as f64;
                let (s_val, c_val) = a.sin_cos();
                stage_cos.push(c_val as f32);
                stage_sin_fwd.push(s_val as f32);
                stage_sin_inv.push((-s_val) as f32);
            }
        }
        let mut r_cos = [0f32; REAL_FFT_HALF];
        let mut r_sin = [0f32; REAL_FFT_HALF];
        for k in 0..REAL_FFT_HALF {
            let a = -2.0 * std::f64::consts::PI * k as f64 / FFT_SIZE as f64;
            let (s_val, c_val) = a.sin_cos();
            r_cos[k] = c_val as f32;
            r_sin[k] = s_val as f32;
        }
        FastFft {
            rev,
            rev9,
            stage_cos,
            stage_sin_fwd,
            stage_sin_inv,
            stage_off,
            r_cos,
            r_sin,
            #[cfg(target_arch = "x86_64")]
            has_avx2_fma: std::arch::is_x86_feature_detected!("avx2")
                && std::arch::is_x86_feature_detected!("fma"),
        }
    })
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn fft_stage_avx2(
    re: &mut [f32; REAL_FFT_M],
    im: &mut [f32; REAL_FFT_M],
    len: usize,
    w_cos: &[f32],
    w_sin: &[f32],
) {
    use std::arch::x86_64::*;
    let half = len / 2;
    debug_assert!(half >= 8 && half.is_multiple_of(8));
    let mut start = 0;
    while start < REAL_FFT_M {
        let mut k = 0;
        while k < half {
            // SAFETY: `start + k + half + 8 <= REAL_FFT_M` and `k + 8 <= half`.
            unsafe {
                let wr = _mm256_loadu_ps(w_cos.as_ptr().add(k));
                let wi = _mm256_loadu_ps(w_sin.as_ptr().add(k));
                let a = start + k;
                let b = a + half;
                let ar = _mm256_loadu_ps(re.as_ptr().add(a));
                let ai = _mm256_loadu_ps(im.as_ptr().add(a));
                let br = _mm256_loadu_ps(re.as_ptr().add(b));
                let bi = _mm256_loadu_ps(im.as_ptr().add(b));
                let tr = _mm256_sub_ps(_mm256_mul_ps(br, wr), _mm256_mul_ps(bi, wi));
                let ti = _mm256_add_ps(_mm256_mul_ps(br, wi), _mm256_mul_ps(bi, wr));
                _mm256_storeu_ps(re.as_mut_ptr().add(a), _mm256_add_ps(ar, tr));
                _mm256_storeu_ps(im.as_mut_ptr().add(a), _mm256_add_ps(ai, ti));
                _mm256_storeu_ps(re.as_mut_ptr().add(b), _mm256_sub_ps(ar, tr));
                _mm256_storeu_ps(im.as_mut_ptr().add(b), _mm256_sub_ps(ai, ti));
            }
            k += 8;
        }
        start += len;
    }
}

/// Switch: `XIAOHU_DSP_CONV_TILED` (also `VICTORY_DSP_CONV_TILED`), default ON.
/// Pure waste removal: 32-bin register-tiled AVX2+FMA complex MAC keeping `yr`/`yi`
/// in YMM registers across all active partitions in identical summation order;
/// bit-identical IEEE-754 output.
fn conv_tiled_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let v = std::env::var("XIAOHU_DSP_CONV_TILED")
            .or_else(|_| std::env::var("VICTORY_DSP_CONV_TILED"))
            .ok();
        !v.as_deref().is_some_and(|s| {
            matches!(
                s.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            )
        })
    })
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn mac_all_bins_avx2_tiled(
    yr: &mut [f32; HALF_BINS],
    yi: &mut [f32; HALF_BINS],
    x_re: &[f32],
    x_im: &[f32],
    h_re: &[f32],
    h_im: &[f32],
    active: &[(usize, usize)],
) {
    use std::arch::x86_64::*;
    let xr_base = x_re.as_ptr();
    let xi_base = x_im.as_ptr();
    let hr_base = h_re.as_ptr();
    let hi_base = h_im.as_ptr();
    let yr_ptr = yr.as_mut_ptr();
    let yi_ptr = yi.as_mut_ptr();

    // Stream 4 active partitions per pass sequentially over 0..HALF_BINS:
    // avoids 4 KiB L1D set-associativity conflict thrashing (HALF_BINS * 4 == 4096 B),
    // cuts `yr`/`yi` L1 load/store traffic by 4x, and skips `yr`/`yi` zeroing on chunk 0.
    let mut first = true;
    let mut idx = 0usize;
    while idx + 4 <= active.len() {
        let (x0, h0) = active[idx];
        let (x1, h1) = active[idx + 1];
        let (x2, h2) = active[idx + 2];
        let (x3, h3) = active[idx + 3];
        let mut bin = 0usize;
        while bin < HALF_BINS {
            // SAFETY: `HALF_BINS == 1024`, multiple of 8; every offset + HALF_BINS <= slice.len().
            unsafe {
                let mut yrv = if first {
                    _mm256_setzero_ps()
                } else {
                    _mm256_loadu_ps(yr_ptr.add(bin))
                };
                let mut yiv = if first {
                    _mm256_setzero_ps()
                } else {
                    _mm256_loadu_ps(yi_ptr.add(bin))
                };

                let xr0 = _mm256_loadu_ps(xr_base.add(x0 + bin));
                let xi0 = _mm256_loadu_ps(xi_base.add(x0 + bin));
                let hr0 = _mm256_loadu_ps(hr_base.add(h0 + bin));
                let hi0 = _mm256_loadu_ps(hi_base.add(h0 + bin));
                // The scalar rounding points (no fused multiply-add), as in `mac_bins_avx2`.
                yrv = _mm256_add_ps(yrv, _mm256_sub_ps(_mm256_mul_ps(xr0, hr0), _mm256_mul_ps(xi0, hi0)));
                yiv = _mm256_add_ps(yiv, _mm256_add_ps(_mm256_mul_ps(xr0, hi0), _mm256_mul_ps(xi0, hr0)));

                let xr1 = _mm256_loadu_ps(xr_base.add(x1 + bin));
                let xi1 = _mm256_loadu_ps(xi_base.add(x1 + bin));
                let hr1 = _mm256_loadu_ps(hr_base.add(h1 + bin));
                let hi1 = _mm256_loadu_ps(hi_base.add(h1 + bin));
                // The scalar rounding points (no fused multiply-add), as in `mac_bins_avx2`.
                yrv = _mm256_add_ps(yrv, _mm256_sub_ps(_mm256_mul_ps(xr1, hr1), _mm256_mul_ps(xi1, hi1)));
                yiv = _mm256_add_ps(yiv, _mm256_add_ps(_mm256_mul_ps(xr1, hi1), _mm256_mul_ps(xi1, hr1)));

                let xr2 = _mm256_loadu_ps(xr_base.add(x2 + bin));
                let xi2 = _mm256_loadu_ps(xi_base.add(x2 + bin));
                let hr2 = _mm256_loadu_ps(hr_base.add(h2 + bin));
                let hi2 = _mm256_loadu_ps(hi_base.add(h2 + bin));
                // The scalar rounding points (no fused multiply-add), as in `mac_bins_avx2`.
                yrv = _mm256_add_ps(yrv, _mm256_sub_ps(_mm256_mul_ps(xr2, hr2), _mm256_mul_ps(xi2, hi2)));
                yiv = _mm256_add_ps(yiv, _mm256_add_ps(_mm256_mul_ps(xr2, hi2), _mm256_mul_ps(xi2, hr2)));

                let xr3 = _mm256_loadu_ps(xr_base.add(x3 + bin));
                let xi3 = _mm256_loadu_ps(xi_base.add(x3 + bin));
                let hr3 = _mm256_loadu_ps(hr_base.add(h3 + bin));
                let hi3 = _mm256_loadu_ps(hi_base.add(h3 + bin));
                // The scalar rounding points (no fused multiply-add), as in `mac_bins_avx2`.
                yrv = _mm256_add_ps(yrv, _mm256_sub_ps(_mm256_mul_ps(xr3, hr3), _mm256_mul_ps(xi3, hi3)));
                yiv = _mm256_add_ps(yiv, _mm256_add_ps(_mm256_mul_ps(xr3, hi3), _mm256_mul_ps(xi3, hr3)));

                _mm256_storeu_ps(yr_ptr.add(bin), yrv);
                _mm256_storeu_ps(yi_ptr.add(bin), yiv);
            }
            bin += 8;
        }
        first = false;
        idx += 4;
    }
    while idx < active.len() {
        let (x0, h0) = active[idx];
        let mut bin = 0usize;
        while bin < HALF_BINS {
            // SAFETY: same as above.
            unsafe {
                let mut yrv = if first {
                    _mm256_setzero_ps()
                } else {
                    _mm256_loadu_ps(yr_ptr.add(bin))
                };
                let mut yiv = if first {
                    _mm256_setzero_ps()
                } else {
                    _mm256_loadu_ps(yi_ptr.add(bin))
                };
                let xr0 = _mm256_loadu_ps(xr_base.add(x0 + bin));
                let xi0 = _mm256_loadu_ps(xi_base.add(x0 + bin));
                let hr0 = _mm256_loadu_ps(hr_base.add(h0 + bin));
                let hi0 = _mm256_loadu_ps(hi_base.add(h0 + bin));
                // The scalar rounding points (no fused multiply-add), as in `mac_bins_avx2`.
                yrv = _mm256_add_ps(yrv, _mm256_sub_ps(_mm256_mul_ps(xr0, hr0), _mm256_mul_ps(xi0, hi0)));
                yiv = _mm256_add_ps(yiv, _mm256_add_ps(_mm256_mul_ps(xr0, hi0), _mm256_mul_ps(xi0, hr0)));
                _mm256_storeu_ps(yr_ptr.add(bin), yrv);
                _mm256_storeu_ps(yi_ptr.add(bin), yiv);
            }
            bin += 8;
        }
        first = false;
        idx += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn mac_bins_avx2(
    yr: &mut [f32; HALF_BINS],
    yi: &mut [f32; HALF_BINS],
    xr: &[f32],
    xi: &[f32],
    hr: &[f32],
    hi: &[f32],
) {
    use std::arch::x86_64::*;
    debug_assert!(
        xr.len() == HALF_BINS
            && xi.len() == HALF_BINS
            && hr.len() == HALF_BINS
            && hi.len() == HALF_BINS
    );
    let mut bin = 0;
    while bin < HALF_BINS {
        // SAFETY: all slices have exact length `HALF_BINS = 1024`, a multiple of 8.
        unsafe {
            let xrv = _mm256_loadu_ps(xr.as_ptr().add(bin));
            let xiv = _mm256_loadu_ps(xi.as_ptr().add(bin));
            let hrv = _mm256_loadu_ps(hr.as_ptr().add(bin));
            let hiv = _mm256_loadu_ps(hi.as_ptr().add(bin));
            // Keep the scalar rounding points, including the sum within each partition.
            let real = _mm256_sub_ps(_mm256_mul_ps(xrv, hrv), _mm256_mul_ps(xiv, hiv));
            let imag = _mm256_add_ps(_mm256_mul_ps(xrv, hiv), _mm256_mul_ps(xiv, hrv));
            let yrv = _mm256_add_ps(_mm256_loadu_ps(yr.as_ptr().add(bin)), real);
            let yiv = _mm256_add_ps(_mm256_loadu_ps(yi.as_ptr().add(bin)), imag);
            _mm256_storeu_ps(yr.as_mut_ptr().add(bin), yrv);
            _mm256_storeu_ps(yi.as_mut_ptr().add(bin), yiv);
        }
        bin += 8;
    }
}

/// Packed AoSoA-8 AVX2+FMA complex MAC (`XIAOHU_DSP_CONV_FAST`):
/// Each partition is stored as 128 consecutive 64-byte cache-line blocks of
/// `[re0..re7, im0..im7]` (`2 * HALF_BINS` floats). Pairing `re` and `im` in
/// the same 64-byte cache line cuts input memory streams from 4 to 2, eliminates
/// 4 KB L1d set-aliasing between real and imaginary arrays, and keeps the exact
/// per-bin order and rounding of [`mac_bins_avx2`] (bit-identical `f32::to_bits()`).
/// When `FIRST` is true, starts from `0.0` in registers without zeroing or
/// loading `yr`/`yi`.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn mac_bins_avx2_ri<const FIRST: bool>(
    yr: &mut [f32; HALF_BINS],
    yi: &mut [f32; HALF_BINS],
    x_ri: &[f32],
    h_ri: &[f32],
) {
    use std::arch::x86_64::*;
    debug_assert!(
        HALF_BINS.is_multiple_of(8)
            && x_ri.len() == 2 * HALF_BINS
            && h_ri.len() == 2 * HALF_BINS
    );
    let yr_ptr = yr.as_mut_ptr();
    let yi_ptr = yi.as_mut_ptr();
    let x_ptr = x_ri.as_ptr();
    let h_ptr = h_ri.as_ptr();
    let mut bin = 0usize;
    while bin < HALF_BINS {
        let ri = bin * 2;
        // SAFETY: `x_ri` and `h_ri` have length `2 * HALF_BINS = 2048` and `bin + 8 <= HALF_BINS`.
        unsafe {
            let xrv = _mm256_loadu_ps(x_ptr.add(ri));
            let xiv = _mm256_loadu_ps(x_ptr.add(ri + 8));
            let hrv = _mm256_loadu_ps(h_ptr.add(ri));
            let hiv = _mm256_loadu_ps(h_ptr.add(ri + 8));
            let (mut yrv, mut yiv) = if FIRST {
                (_mm256_setzero_ps(), _mm256_setzero_ps())
            } else {
                (
                    _mm256_loadu_ps(yr_ptr.add(bin)),
                    _mm256_loadu_ps(yi_ptr.add(bin)),
                )
            };
            // The scalar rounding points (no fused multiply-add), as in `mac_bins_avx2`.
            yrv = _mm256_add_ps(yrv, _mm256_sub_ps(_mm256_mul_ps(xrv, hrv), _mm256_mul_ps(xiv, hiv)));
            yiv = _mm256_add_ps(yiv, _mm256_add_ps(_mm256_mul_ps(xrv, hiv), _mm256_mul_ps(xiv, hrv)));
            _mm256_storeu_ps(yr_ptr.add(bin), yrv);
            _mm256_storeu_ps(yi_ptr.add(bin), yiv);
        }
        bin += 8;
    }
}

/// Packs split `re`/`im` arrays of length `HALF_BINS` into AoSoA-8
/// `[re0..re7, im0..im7]` cache-line layout (`2 * HALF_BINS` floats).
#[inline]
fn pack_ri8(re: &[f32], im: &[f32], dst: &mut [f32]) {
    debug_assert!(re.len() == HALF_BINS && im.len() == HALF_BINS && dst.len() == 2 * HALF_BINS);
    let mut bin = 0usize;
    while bin < HALF_BINS {
        let d = bin * 2;
        dst[d..d + 8].copy_from_slice(&re[bin..bin + 8]);
        dst[d + 8..d + 16].copy_from_slice(&im[bin..bin + 8]);
        bin += 8;
    }
}

impl FastFft {
    #[cfg(test)]
    fn run_1024(&self, re: &mut [f32; REAL_FFT_M], im: &mut [f32; REAL_FFT_M], inverse: bool) {
        for i in 0..REAL_FFT_M {
            let j = self.rev[i] as usize;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        self.run_1024_presorted(re, im, inverse);
    }

    fn run_1024_presorted(
        &self,
        re: &mut [f32; REAL_FFT_M],
        im: &mut [f32; REAL_FFT_M],
        inverse: bool,
    ) {
        // Stage 0 (len = 2): twiddle is (1, 0).
        for start in (0..REAL_FFT_M).step_by(2) {
            let (a, b) = (start, start + 1);
            let (ar, ai, br, bi) = (re[a], im[a], re[b], im[b]);
            re[a] = ar + br;
            im[a] = ai + bi;
            re[b] = ar - br;
            im[b] = ai - bi;
        }
        // Stage 1 (len = 4): twiddles are (1, 0) and (0, +-1).
        if inverse {
            for start in (0..REAL_FFT_M).step_by(4) {
                let (r0, i0, r2, i2) = (re[start], im[start], re[start + 2], im[start + 2]);
                re[start] = r0 + r2;
                im[start] = i0 + i2;
                re[start + 2] = r0 - r2;
                im[start + 2] = i0 - i2;

                let (r1, i1, r3, i3) = (re[start + 1], im[start + 1], re[start + 3], im[start + 3]);
                re[start + 1] = r1 - i3;
                im[start + 1] = i1 + r3;
                re[start + 3] = r1 + i3;
                im[start + 3] = i1 - r3;
            }
        } else {
            for start in (0..REAL_FFT_M).step_by(4) {
                let (r0, i0, r2, i2) = (re[start], im[start], re[start + 2], im[start + 2]);
                re[start] = r0 + r2;
                im[start] = i0 + i2;
                re[start + 2] = r0 - r2;
                im[start + 2] = i0 - i2;

                let (r1, i1, r3, i3) = (re[start + 1], im[start + 1], re[start + 3], im[start + 3]);
                re[start + 1] = r1 + i3;
                im[start + 1] = i1 - r3;
                re[start + 3] = r1 - i3;
                im[start + 3] = i1 + r3;
            }
        }
        self.run_1024_from_stage2(re, im, inverse);
    }

    fn run_1024_from_stage2(
        &self,
        re: &mut [f32; REAL_FFT_M],
        im: &mut [f32; REAL_FFT_M],
        inverse: bool,
    ) {
        let stage_sin = if inverse {
            &self.stage_sin_inv
        } else {
            &self.stage_sin_fwd
        };
        // Stage 2 (len = 8, half = 4): scalar contiguous twiddles.
        {
            let off = self.stage_off[2];
            let wc = &self.stage_cos[off..off + 4];
            let ws = &stage_sin[off..off + 4];
            for start in (0..REAL_FFT_M).step_by(8) {
                for k in 0..4 {
                    let (wr, wi) = (wc[k], ws[k]);
                    let (a, b) = (start + k, start + k + 4);
                    let (br, bi) = (re[b] * wr - im[b] * wi, re[b] * wi + im[b] * wr);
                    re[b] = re[a] - br;
                    im[b] = im[a] - bi;
                    re[a] += br;
                    im[a] += bi;
                }
            }
        }
        // Stages 3..10 (len = 16..=1024, half = 8..=512): AVX2+FMA or scalar.
        for s in 3..10 {
            let len = 2usize << s;
            let half = len / 2;
            let off = self.stage_off[s];
            let wc = &self.stage_cos[off..off + half];
            let ws = &stage_sin[off..off + half];
            #[cfg(target_arch = "x86_64")]
            if self.has_avx2_fma {
                // SAFETY: `has_avx2_fma` checked via `is_x86_feature_detected!`.
                unsafe { fft_stage_avx2(re, im, len, wc, ws) };
                continue;
            }
            for start in (0..REAL_FFT_M).step_by(len) {
                for k in 0..half {
                    let (wr, wi) = (wc[k], ws[k]);
                    let (a, b) = (start + k, start + k + half);
                    let (br, bi) = (re[b] * wr - im[b] * wi, re[b] * wi + im[b] * wr);
                    re[b] = re[a] - br;
                    im[b] = im[a] - bi;
                    re[a] += br;
                    im[a] += bi;
                }
            }
        }
    }

    /// Packs `BLOCK_SIZE` real samples (followed by `BLOCK_SIZE` implicit zeros)
    /// into the 1024-point complex FFT's bit-reversed order. Stage 0 is folded by
    /// duplicating each nonzero sample; stage 1 is applied while writing each
    /// four-element group, avoiding a zero-fill, bit-reversal swap, and two passes.
    #[inline]
    fn pack_forward_zero_padded_stage1(
        &self,
        input: &[f32],
        re: &mut [f32; REAL_FFT_M],
        im: &mut [f32; REAL_FFT_M],
    ) {
        #[inline(always)]
        fn finite_or_zero(v: f32) -> f32 {
            if v.is_finite() { v } else { 0.0 }
        }
        for q in (0..REAL_FFT_HALF).step_by(2) {
            let j0 = self.rev9[q] as usize;
            let j1 = self.rev9[q + 1] as usize;
            let a_re = finite_or_zero(input[2 * j0]);
            let a_im = finite_or_zero(input[2 * j0 + 1]);
            let b_re = finite_or_zero(input[2 * j1]);
            let b_im = finite_or_zero(input[2 * j1 + 1]);
            let base = 2 * q;

            let sum_re = a_re + b_re;
            let sum_im = a_im + b_im;
            let diff_re = a_re - b_re;
            let diff_im = a_im - b_im;

            // The second butterfly uses the forward -i twiddle.
            let cross_sum_re = a_re + b_im;
            let cross_sum_im = a_im - b_re;
            let cross_diff_re = a_re - b_im;
            let cross_diff_im = a_im + b_re;

            re[base] = sum_re;
            re[base + 1] = cross_sum_re;
            re[base + 2] = diff_re;
            re[base + 3] = cross_diff_re;
            im[base] = sum_im;
            im[base + 1] = cross_sum_im;
            im[base + 2] = diff_im;
            im[base + 3] = cross_diff_im;
        }
    }

    /// Forward 2048-point real FFT of a zero-padded 1024-sample block, producing bins `0..1024`.
    fn real_forward_2048(
        &self,
        input: &[f32],
        re: &mut [f32; REAL_FFT_M],
        im: &mut [f32; REAL_FFT_M],
        out_re: &mut [f32],
        out_im: &mut [f32],
    ) {
        self.pack_forward_zero_padded_stage1(input, re, im);
        self.run_1024_from_stage2(re, im, false);
        out_re[0] = re[0] + im[0];
        out_im[0] = 0.0;
        out_re[REAL_FFT_HALF] = re[REAL_FFT_HALF];
        out_im[REAL_FFT_HALF] = -im[REAL_FFT_HALF];
        for k in 1..REAL_FFT_HALF {
            let j = REAL_FFT_M - k;
            let (rk, ik, rj, ij) = (re[k], im[k], re[j], im[j]);
            let er = 0.5 * (rk + rj);
            let ei = 0.5 * (ik - ij);
            let or = 0.5 * (ik + ij);
            let oi = 0.5 * (rj - rk);
            let (wr, wi) = (self.r_cos[k], self.r_sin[k]);
            let tr = or * wr - oi * wi;
            let ti = or * wi + oi * wr;
            out_re[k] = er + tr;
            out_im[k] = ei + ti;
            out_re[j] = er - tr;
            out_im[j] = ti - ei;
        }
    }

    /// Packs Hermitian-symmetric lower bins `0..1024` (Nyquist = 0) directly
    /// into bit-reversed order for [`Self::run_1024_presorted`], avoiding a
    /// separate bit-reversal swap pass.
    fn pack_inverse_bitrev(
        &self,
        yr: &[f32; HALF_BINS],
        yi: &[f32; HALF_BINS],
        z_re: &mut [f32; REAL_FFT_M],
        z_im: &mut [f32; REAL_FFT_M],
    ) {
        z_re[0] = 0.5 * yr[0];
        z_im[0] = 0.5 * yr[0];
        z_re[1] = yr[REAL_FFT_HALF];
        z_im[1] = -yi[REAL_FFT_HALF];
        for k in 1..REAL_FFT_HALF {
            let j = REAL_FFT_M - k;
            let (rk, ik, rj, ij) = (yr[k], yi[k], yr[j], yi[j]);
            let er = 0.5 * (rk + rj);
            let ei = 0.5 * (ik - ij);
            let dr = 0.5 * (rk - rj);
            let di = 0.5 * (ik + ij);
            let (wr, wi) = (self.r_cos[k], self.r_sin[k]);
            let or = dr * wr + di * wi;
            let oi = di * wr - dr * wi;
            let dst_k = self.rev[k] as usize;
            let dst_j = self.rev[j] as usize;
            z_re[dst_k] = er - oi;
            z_im[dst_k] = ei + or;
            z_re[dst_j] = er + oi;
            z_im[dst_j] = or - ei;
        }
    }

    /// Inverse 2048-point real FFT from Hermitian-symmetric lower bins `0..1024` (Nyquist = 0),
    /// writing the second half (`1024..2048`) with `IFFT_SCALE` and linear `gains` ramp.
    fn real_inverse_2048_second_half(
        &self,
        yr: &[f32; HALF_BINS],
        yi: &[f32; HALF_BINS],
        z_re: &mut [f32; REAL_FFT_M],
        z_im: &mut [f32; REAL_FFT_M],
        output: &mut [f32],
        gains: [f32; 2],
        scale_mul: f32,
    ) {
        self.pack_inverse_bitrev(yr, yi, z_re, z_im);
        self.run_1024_presorted(z_re, z_im, true);
        // Half-size 1024-pt IFFT produces half the unnormalized 2048-pt sum;
        // multiply by 2.0 * IFFT_SCALE to match the exact 2048-pt IFFT output.
        let base_scale = 2.0 * IFFT_SCALE * scale_mul;
        let gain_start = gains[0];
        let gain_step = (gains[1] - gains[0]) / (BLOCK_SIZE as f32);
        for i in 0..REAL_FFT_HALF {
            let idx = 2 * i;
            let g0 = gain_start + gain_step * (idx as f32);
            let g1 = gain_start + gain_step * ((idx + 1) as f32);
            output[idx] = z_re[REAL_FFT_HALF + i] * base_scale * g0;
            output[idx + 1] = z_im[REAL_FFT_HALF + i] * base_scale * g1;
        }
    }
}

struct Scratch {
    re: [f32; REAL_FFT_M],
    im: [f32; REAL_FFT_M],
    yr: [f32; HALF_BINS],
    yi: [f32; HALF_BINS],
    active: Vec<(usize, usize)>,
}

struct ConvolutionState {
    h_re: Vec<f32>,
    h_im: Vec<f32>,
    h_ri: Vec<f32>,
    h_nonzero: Vec<bool>,
    num_partitions: usize,
    x_re: Vec<f32>,
    x_im: Vec<f32>,
    x_ri: Vec<f32>,
    x_nonzero: Vec<bool>,
    ring_head: usize,
    quiet: usize,
    scratch: Box<Scratch>,
}

impl ConvolutionState {
    /// Parses a partitioned frequency-domain IR for mono 1024-sample convolution.
    fn from_desc(desc: &StreamDesc) -> Option<Self> {
        let (kind, frames, channels, ir_floats, ir) =
            (desc.kind, desc.frames, desc.channels, desc.ir_floats, desc.ir);
        if kind != CONVOLUTION || channels != 1 || frames != BLOCK_SIZE as u32 || ir.is_null() {
            return None;
        }
        let mut num_partitions = (ir_floats as usize) / FFT_SIZE;
        if num_partitions == 0 {
            return None;
        }
        // SAFETY: `ir` is non-null and the title provides at least `ir_floats` f32 values.
        let ir_slice = unsafe { std::slice::from_raw_parts(ir, num_partitions * FFT_SIZE) };
        if ir_slice[(num_partitions - 1) * FFT_SIZE].to_bits() == IR_SENTINEL {
            num_partitions -= 1;
        }
        if num_partitions == 0 {
            return None;
        }
        let mut h_re = vec![0.0f32; num_partitions * HALF_BINS];
        let mut h_im = vec![0.0f32; num_partitions * HALF_BINS];
        let mut h_ri = vec![0.0f32; num_partitions * 2 * HALF_BINS];
        let mut h_nonzero = vec![false; num_partitions];
        for p in 0..num_partitions {
            let part = &ir_slice[p * FFT_SIZE..(p + 1) * FFT_SIZE];
            let base = p * HALF_BINS;
            let mut nz = false;
            for b in 0..HALF_BINS {
                let r = part[2 * b];
                let i = part[2 * b + 1];
                let r = if r.is_finite() { r } else { 0.0 };
                let i = if i.is_finite() { i } else { 0.0 };
                h_re[base + b] = r;
                h_im[base + b] = i;
                nz |= r != 0.0 || i != 0.0;
            }
            pack_ri8(
                &h_re[base..base + HALF_BINS],
                &h_im[base..base + HALF_BINS],
                &mut h_ri[p * 2 * HALF_BINS..(p + 1) * 2 * HALF_BINS],
            );
            h_nonzero[p] = nz;
        }
        Some(Self {
            h_re,
            h_im,
            h_ri,
            h_nonzero,
            num_partitions,
            x_re: vec![0.0f32; num_partitions * HALF_BINS],
            x_im: vec![0.0f32; num_partitions * HALF_BINS],
            x_ri: vec![0.0f32; num_partitions * 2 * HALF_BINS],
            x_nonzero: vec![false; num_partitions],
            ring_head: 0,
            quiet: usize::MAX,
            scratch: Box::new(Scratch {
                re: [0.0; REAL_FFT_M],
                im: [0.0; REAL_FFT_M],
                yr: [0.0; HALF_BINS],
                yi: [0.0; HALF_BINS],
                active: Vec::with_capacity(num_partitions),
            }),
        })
    }

    fn process(&mut self, input: &[f32], output: &mut [f32], gains: [f32; 2]) {
        self.process_with(input, output, gains, conv_tiled_enabled(), dsp_conv_fast(), fast_fft());
    }

    #[cfg(test)]
    fn process_with_fft(&mut self, input: &[f32], output: &mut [f32], gains: [f32; 2], fft: &FastFft) {
        self.process_with(input, output, gains, conv_tiled_enabled(), dsp_conv_fast(), fft);
    }

    fn process_with(
        &mut self,
        input: &[f32],
        output: &mut [f32],
        gains: [f32; 2],
        tiled: bool,
        fast: bool,
        fft: &FastFft,
    ) {
        // Treat subnormals and decaying tails below -300 dBFS as silent so
        // quiet reverb tails hit the fast silent-bypass instead of running
        // 2048-point CPU FFT convolution on denormal noise.
        let silent = input.iter().all(|&v| v.abs() < 1e-15 || !v.is_finite());
        self.quiet = if silent { self.quiet.saturating_add(1) } else { 0 };
        let head = self.ring_head;
        let head_offset = head * HALF_BINS;
        let head_ri_offset = head * 2 * HALF_BINS;
        #[cfg(target_arch = "x86_64")]
        let use_fast = fft.has_avx2_fma && fast;
        #[cfg(not(target_arch = "x86_64"))]
        let use_fast = { let _ = fast; false };
        if silent {
            if self.x_nonzero[head] {
                if use_fast {
                    self.x_ri[head_ri_offset..head_ri_offset + 2 * HALF_BINS].fill(0.0);
                } else {
                    self.x_re[head_offset..head_offset + HALF_BINS].fill(0.0);
                    self.x_im[head_offset..head_offset + HALF_BINS].fill(0.0);
                }
                self.x_nonzero[head] = false;
            }
            if self.quiet >= self.num_partitions {
                self.ring_head = (head + 1) % self.num_partitions;
                output.fill(0.0);
                return;
            }
        } else {
            if use_fast {
                // Use `scratch.yr`/`scratch.yi` as temporary split FFT output
                // before packing into AoSoA-8 `x_ri` (overwritten by MAC below).
                fft.real_forward_2048(
                    input,
                    &mut self.scratch.re,
                    &mut self.scratch.im,
                    &mut self.scratch.yr,
                    &mut self.scratch.yi,
                );
                pack_ri8(
                    &self.scratch.yr,
                    &self.scratch.yi,
                    &mut self.x_ri[head_ri_offset..head_ri_offset + 2 * HALF_BINS],
                );
            } else {
                fft.real_forward_2048(
                    input,
                    &mut self.scratch.re,
                    &mut self.scratch.im,
                    &mut self.x_re[head_offset..head_offset + HALF_BINS],
                    &mut self.x_im[head_offset..head_offset + HALF_BINS],
                );
            }
            self.x_nonzero[head] = true;
        }

        // XIAOHU_DSP_CONV_FAST (AoSoA-8 x_ri/h_ri) first, then XIAOHU_DSP_CONV_TILED
        // (tiled over x_re/x_im), then the per-partition loop; each is bit-identical.
        let mut any_term = false;
        #[cfg(target_arch = "x86_64")]
        let use_tiled = !use_fast && tiled && fft.has_avx2_fma;
        #[cfg(not(target_arch = "x86_64"))]
        let use_tiled = false;
        if use_fast {
            #[cfg(target_arch = "x86_64")]
            {
                const STRIDE: usize = 2 * HALF_BINS;
                let mut first = true;
                let np = self.num_partitions;
                for k in 0..np {
                    if !self.h_nonzero[k] {
                        continue;
                    }
                    let slot = if head >= k { head - k } else { head + np - k };
                    if !self.x_nonzero[slot] {
                        continue;
                    }
                    let x_off = slot * STRIDE;
                    let h_off = k * STRIDE;
                    let x_slice = &self.x_ri[x_off..x_off + STRIDE];
                    let h_slice = &self.h_ri[h_off..h_off + STRIDE];
                    // SAFETY: `has_avx2_fma` checked via `is_x86_feature_detected!`.
                    unsafe {
                        if first {
                            mac_bins_avx2_ri::<true>(&mut self.scratch.yr, &mut self.scratch.yi, x_slice, h_slice);
                            first = false;
                        } else {
                            mac_bins_avx2_ri::<false>(&mut self.scratch.yr, &mut self.scratch.yi, x_slice, h_slice);
                        }
                    }
                }
                any_term = !first;
            }
        } else if use_tiled {
            self.scratch.active.clear();
            let n = self.num_partitions;
            let mut slot = head;
            for k in 0..n {
                if self.h_nonzero[k] && self.x_nonzero[slot] {
                    self.scratch.active.push((slot * HALF_BINS, k * HALF_BINS));
                }
                slot = if slot == 0 { n - 1 } else { slot - 1 };
            }
            if !self.scratch.active.is_empty() {
                any_term = true;
                #[cfg(target_arch = "x86_64")]
                // SAFETY: `has_avx2_fma` checked above; all offsets in `active` are valid partition bases.
                unsafe {
                    mac_all_bins_avx2_tiled(
                        &mut self.scratch.yr,
                        &mut self.scratch.yi,
                        &self.x_re,
                        &self.x_im,
                        &self.h_re,
                        &self.h_im,
                        &self.scratch.active,
                    );
                }
            }
        } else {
            self.scratch.yr.fill(0.0);
            self.scratch.yi.fill(0.0);
            for k in 0..self.num_partitions {
                if !self.h_nonzero[k] {
                    continue;
                }
                let slot = (head + self.num_partitions - k) % self.num_partitions;
                if !self.x_nonzero[slot] {
                    continue;
                }
                any_term = true;
                let x_off = slot * HALF_BINS;
                let h_off = k * HALF_BINS;
                let xr = &self.x_re[x_off..x_off + HALF_BINS];
                let xi = &self.x_im[x_off..x_off + HALF_BINS];
                let hr = &self.h_re[h_off..h_off + HALF_BINS];
                let hi = &self.h_im[h_off..h_off + HALF_BINS];
                #[cfg(target_arch = "x86_64")]
                if fft.has_avx2_fma {
                    // SAFETY: `has_avx2_fma` checked via `is_x86_feature_detected!`.
                    unsafe {
                        mac_bins_avx2(&mut self.scratch.yr, &mut self.scratch.yi, xr, xi, hr, hi);
                    }
                    continue;
                }
                for b in 0..HALF_BINS {
                    self.scratch.yr[b] += xr[b] * hr[b] - xi[b] * hi[b];
                    self.scratch.yi[b] += xr[b] * hi[b] + xi[b] * hr[b];
                }
            }
        };

        self.ring_head = (head + 1) % self.num_partitions;
        if !any_term {
            output.fill(0.0);
            return;
        }
        fft.real_inverse_2048_second_half(
            &self.scratch.yr,
            &self.scratch.yi,
            &mut self.scratch.re,
            &mut self.scratch.im,
            output,
            gains,
            extra_gain(),
        );
    }
}

/// Whether the CPU convolution reverb is enabled. Read once so the audio
/// command path does not query the process environment for every block.
/// On unless an off word turns it off ([`xiaohu_core::switch::asked`]).
fn reverb_enabled_values(
    primary: Option<&std::ffi::OsStr>,
    alias: Option<&std::ffi::OsStr>,
) -> bool {
    xiaohu_core::switch::asked_either_in(
        "XIAOHU_DSP_REVERB",
        primary,
        "VICTORY_DSP_REVERB",
        alias,
    )
    .unwrap_or(true)
}

fn reverb_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let enabled = reverb_enabled_values(
            std::env::var_os("XIAOHU_DSP_REVERB").as_deref(),
            std::env::var_os("VICTORY_DSP_REVERB").as_deref(),
        );
        if !enabled {
            tracing::info!("audio DSP: CPU convolution reverb disabled; passing dry input through");
        }
        enabled
    })
}

/// Dry bypass for a convolution stream, preserving the DSP command's gain ramp.
fn dry_passthrough(input: &[f32], output: &mut [f32], gains: [f32; 2]) {
    let gain_step = (gains[1] - gains[0]) / (BLOCK_SIZE as f32);
    for i in 0..BLOCK_SIZE {
        output[i] = input[i] * (gains[0] + gain_step * i as f32);
    }
}

/// How a stream was described, for the count of silent answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Form {
    kind: u8,
    options: u8,
    channels: u8,
    frames: u16,
    /// Came with an impulse response.
    response: bool,
}

impl Form {
    fn of(desc: &StreamDesc) -> Self {
        let (kind, options, frames, channels) =
            (desc.kind, desc.options, desc.frames, desc.channels);
        let (ir_floats, ir) = (desc.ir_floats, desc.ir);
        let byte = |v: u32| u8::try_from(v).unwrap_or(u8::MAX);
        Self {
            kind: byte(kind),
            options: byte(options),
            channels: byte(channels),
            frames: u16::try_from(frames).unwrap_or(u16::MAX),
            response: ir_floats != 0 && !ir.is_null(),
        }
    }

    /// Never 0, which marks a free place.
    fn pack(self) -> u64 {
        (1u64 << 63)
            | (u64::from(self.response) << 40)
            | (u64::from(self.frames) << 24)
            | (u64::from(self.channels) << 16)
            | (u64::from(self.options) << 8)
            | u64::from(self.kind)
    }

    fn unpack(key: u64) -> Self {
        Self {
            kind: key as u8,
            options: (key >> 8) as u8,
            channels: (key >> 16) as u8,
            frames: (key >> 24) as u16,
            response: (key >> 40) & 1 != 0,
        }
    }
}

/// What came of the streams of one [`Form`] that is not computed here.
struct SilentForm {
    key: AtomicU64,
    /// Streams opened, and streams refused.
    opened: AtomicU32,
    refused: AtomicU32,
    /// Blocks answered with silence, and those of them with sound in them.
    blocks: AtomicU32,
    with_sound: AtomicU32,
}

impl SilentForm {
    const fn new() -> Self {
        Self {
            key: AtomicU64::new(0),
            opened: AtomicU32::new(0),
            refused: AtomicU32::new(0),
            blocks: AtomicU32::new(0),
            with_sound: AtomicU32::new(0),
        }
    }

    /// One block answered with silence. The title's sound thread calls this:
    /// it counts, and leaves the log to another thread.
    fn block(&self, input: &[f32]) {
        self.blocks.fetch_add(1, Ordering::Relaxed);
        // About -120 dB.
        if input.iter().any(|v| v.abs() > 1e-6) {
            self.with_sound.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn events(&self) -> u32 {
        [&self.opened, &self.refused, &self.blocks]
            .into_iter()
            .fold(0u32, |sum, count| {
                sum.wrapping_add(count.load(Ordering::Relaxed))
            })
    }
}

/// The forms seen; a title uses very few, and those past the last are not counted.
struct SilentForms([SilentForm; 8]);

static SILENT: SilentForms = SilentForms::new();

impl SilentForms {
    const fn new() -> Self {
        Self([const { SilentForm::new() }; 8])
    }

    fn of(&self, form: Form) -> Option<&SilentForm> {
        let key = form.pack();
        self.0.iter().find(|place| {
            place
                .key
                .compare_exchange(0, key, Ordering::AcqRel, Ordering::Acquire)
                .map_or_else(|found| found == key, |_| true)
        })
    }

    fn seen(&self) -> impl Iterator<Item = (Form, &SilentForm)> {
        self.0.iter().filter_map(|place| {
            let key = place.key.load(Ordering::Acquire);
            (key != 0).then(|| (Form::unpack(key), place))
        })
    }

    fn events(&self) -> u32 {
        self.0
            .iter()
            .fold(0u32, |sum, place| sum.wrapping_add(place.events()))
    }
}

/// Says how many streams and blocks were answered with silence so far, a line
/// per form: at once the first time, then at most every 30 s and only if there
/// were more. For a thread that is not the title's.
pub(crate) fn say_silent_answers(now: Instant) {
    const EVERY: Duration = Duration::from_secs(30);
    static SAID: Mutex<Option<(Instant, u32)>> = Mutex::new(None);
    let events = SILENT.events();
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if !silent_answers_due(*said, now, events, EVERY) {
            return;
        }
        *said = Some((now, events));
    }
    for (form, place) in SILENT.seen() {
        tracing::info!(
            kind = form.kind,
            options = form.options,
            frames = form.frames,
            channels = form.channels,
            impulse_response = form.response,
            streams = place.opened.load(Ordering::Relaxed),
            refused = place.refused.load(Ordering::Relaxed),
            silent_blocks = place.blocks.load(Ordering::Relaxed),
            with_sound = place.with_sound.load(Ordering::Relaxed),
            "audio DSP: silence given for a kind of stream that is not computed (totals so far; with_sound: blocks that were not silent before)"
        );
    }
}

fn silent_answers_due(
    said: Option<(Instant, u32)>,
    now: Instant,
    events: u32,
    every: Duration,
) -> bool {
    match said {
        None => events != 0,
        Some((at, before)) => events != before && now.saturating_duration_since(at) >= every,
    }
}

/// Whether a silent answer stays within the title's 4 KiB output buffers
/// (`XIAOHU_DSP_SILENT_FIT` / `VICTORY_DSP_SILENT_FIT`, on unless an off word
/// is given). One block of a stereo stream as described is 8 KiB, and zeroing
/// all of it clears the input of the buffer pair behind.
fn silent_fit() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_DSP_SILENT_FIT", "VICTORY_DSP_SILENT_FIT")
            .unwrap_or(true)
    })
}

/// The samples a silent answer writes for a stream's block.
fn silent_samples(frames: u32, channels: u32, fit: bool) -> usize {
    let block = frames as usize * channels as usize;
    if fit { block.min(BLOCK_SIZE) } else { block }
}

pub struct Dsp {
    max_streams: u32,
    active: Arc<AtomicU32>,
    /// Handle shells stay allocated until disconnect so a stale stream pointer
    /// cannot be recycled into a different live stream.
    handles: Mutex<Vec<Box<StreamHandle>>>,
}

/// Opaque title-owned handle. The title passes this pointer back to the DSP
/// exports; it never dereferences it. Its small shell outlives its stream.
pub struct StreamHandle {
    active: Arc<AtomicU32>,
    live: AtomicBool,
    stream: Mutex<Option<Box<Stream>>>,
}

/// Only live handles are registered. Retired shells stay in their owning Dsp's
/// handle vector, while this table stays bounded by the number of live streams.
#[derive(Default)]
struct Registry {
    active: HashMap<usize, usize>,
}

static LIVE: LazyLock<Mutex<Registry>> = LazyLock::new(Default::default);

fn register(dsp: &Dsp, raw: *mut StreamHandle) -> bool {
    let address = raw as usize;
    let owner = dsp as *const Dsp as usize;
    let mut registry = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    if registry.active.contains_key(&address) {
        return false;
    }
    registry.active.insert(address, owner);
    true
}

/// Removes one live handle before touching its shell. Disconnect removes all
/// of its handles from LIVE before freeing any shell, so a stale or unknown
/// pointer is rejected without being dereferenced.
fn retire(raw: *mut StreamHandle) -> Option<Box<Stream>> {
    let mut registry = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    registry.active.remove(&(raw as usize))?;
    // SAFETY: this address was registered by XDspActivate and its Box remains
    // in the owning Dsp's handles vector until disconnect. LIVE is held, so
    // disconnect cannot free the shell between the lookup and this access.
    let handle = unsafe { &*raw };
    handle.live.store(false, Ordering::Release);
    let stream = handle.stream.lock().unwrap_or_else(|e| e.into_inner()).take();
    if stream.is_some() {
        handle.active.fetch_sub(1, Ordering::AcqRel);
    } else {
        tracing::error!("audio DSP: registered handle had no live stream");
    }
    stream
}

/// What activation describes.
#[repr(C, packed)]
pub struct StreamDesc {
    kind: u32,
    options: u32,
    frames: u32,
    channels: u32,
    ir_floats: u32,
    ir: *const f32,
}

/// The status block a stream's owner polls.
#[repr(C)]
pub struct Status {
    submitted: AtomicU32,
    completed: AtomicU32,
    reserved: u32,
    result: HRESULT,
}

struct BlockJob {
    mode: u32,
    convolution: std::sync::Arc<std::sync::Mutex<ConvolutionState>>,
    input: Box<[f32; BLOCK_SIZE]>,
    output: usize,
    gains: [f32; 2],
    status: std::sync::Arc<Status>,
    ticket: u32,
    recycle: std::sync::mpsc::SyncSender<Box<[f32; BLOCK_SIZE]>>,
}

fn spawn_block_worker() -> Option<std::sync::mpsc::Sender<BlockJob>> {
    let (tx, rx) = std::sync::mpsc::channel::<BlockJob>();
    std::thread::Builder::new()
        .name("xiaohu-dsp".into())
        .spawn(move || {
            for job in rx {
                super::placement::apply_audio_float_mode(job.mode);
                // SAFETY: caller retains the output buffer until the completed
                // ticket is published below.
                let output =
                    unsafe { std::slice::from_raw_parts_mut(job.output as *mut f32, BLOCK_SIZE) };
                job.convolution
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .process(&*job.input, output, job.gains);
                job.status.completed.store(job.ticket, Ordering::Release);
                let _ = job.recycle.send(job.input);
            }
        })
        .ok()?;
    Some(tx)
}

fn dsp_ahead_enabled() -> bool {
    let is_one = |k: &str| std::env::var_os(k).is_some_and(|v| v == "1");
    is_one("XIAOHU_DSP_AHEAD") || is_one("VICTORY_DSP_AHEAD")
}

fn block_worker() -> Option<&'static std::sync::mpsc::Sender<BlockJob>> {
    static TX: OnceLock<Option<std::sync::mpsc::Sender<BlockJob>>> = OnceLock::new();
    TX.get_or_init(|| {
        if !dsp_ahead_enabled() {
            return None;
        }
        spawn_block_worker()
    })
    .as_ref()
}

struct Ahead {
    tx: std::sync::mpsc::Sender<BlockJob>,
    convolution: std::sync::Arc<std::sync::Mutex<ConvolutionState>>,
    input: Option<Box<[f32; BLOCK_SIZE]>>,
    recycle: std::sync::mpsc::SyncSender<Box<[f32; BLOCK_SIZE]>>,
    done: std::sync::mpsc::Receiver<Box<[f32; BLOCK_SIZE]>>,
}

impl Ahead {
    fn wait(&mut self) {
        if self.input.is_none() {
            self.input = Some(self.done.recv().expect("DSP worker exited"));
        }
    }
}

struct Stream {
    frames: u32,
    channels: u32,
    status: std::sync::Arc<Status>,
    ahead: Option<Ahead>,
    convolution: Option<ConvolutionState>,
    /// Where silent answers are counted, for a form that is not computed.
    silent: Option<&'static SilentForm>,
}

/// One block of work.
#[repr(C)]
pub struct Command {
    gains: [f32; 2],
    input: *const f32,
    output: *mut f32,
    reserved: u64,
}

pub extern "system" fn XDspConnectWithMaximumStreamLimit(
    base: *mut c_void,
    base_length: u32,
    ir_seconds: u32,
    max_streams: u32,
    max_channels: u32,
    out: *mut *mut Dsp,
) -> HRESULT {
    if base.is_null()
        || !(0x1_0000..=0x1F40_0000).contains(&base_length)
        || ir_seconds > 0x80
        || max_streams > 0x100
        || max_channels > 2
    {
        return E_INVALIDARG;
    }
    if out.is_null() {
        return E_POINTER;
    }
    tracing::info!(
        base_length,
        ir_seconds,
        max_streams,
        max_channels,
        "audio DSP: connected (streams answered with silence would be counted in a line of their own)"
    );
    let dsp = Box::new(Dsp {
        max_streams,
        active: Arc::new(AtomicU32::new(0)),
        handles: Mutex::new(Vec::new()),
    });
    // SAFETY: checked non-null.
    unsafe { out.write(Box::into_raw(dsp)) };
    S_OK
}

pub extern "system" fn XDspDisconnect(dsp: *mut Dsp) -> HRESULT {
    if dsp.is_null() {
        return E_INVALIDARG;
    }
    let dsp_key = dsp as usize;
    {
        // SAFETY: a live connection from XDspConnectWithMaximumStreamLimit.
        let dsp_ref = unsafe { &*dsp };
        {
            let mut registry = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            registry.active.retain(|_, owner| *owner != dsp_key);
        }
        let handles = dsp_ref.handles.lock().unwrap_or_else(|e| e.into_inner());
        for handle in handles.iter() {
            handle.live.store(false, Ordering::Release);
            let stream = handle.stream.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(mut stream) = stream {
                if let Some(ahead) = &mut stream.ahead {
                    ahead.wait();
                }
                handle.active.fetch_sub(1, Ordering::AcqRel);
                drop(stream);
            }
        }
        debug_assert_eq!(dsp_ref.active.load(Ordering::Acquire), 0);
    }
    // SAFETY: made by XDspConnectWithMaximumStreamLimit; disconnected once.
    drop(unsafe { Box::from_raw(dsp) });
    S_OK
}

fn valid(desc: &StreamDesc) -> bool {
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    let shape = if kind == CONVOLUTION {
        (1..=2).contains(&channels)
            && matches!(frames, 0x200 | 0x400)
            && options & NOT_FOR_CONVOLUTION == 0
    } else {
        channels == 1 && matches!(frames, 0x200 | 0x400 | 0x800)
    };
    shape && (options & STEREO_OPTIONS == 0 || channels == 2)
}

pub extern "system" fn XDspActivate(
    dsp: *mut Dsp,
    desc: *const StreamDesc,
    status: *mut *const Status,
    stream: *mut *mut StreamHandle,
) -> HRESULT {
    if status.is_null() || stream.is_null() {
        return E_POINTER;
    }
    if dsp.is_null() || desc.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes its description and connection.
    let (dsp, desc) = unsafe { (&*dsp, &*desc) };
    if !valid(desc) {
        if let Some(form) = SILENT.of(Form::of(desc)) {
            form.refused.fetch_add(1, Ordering::Relaxed);
        }
        return E_INVALIDARG;
    }
    let (kind, options, frames, channels) = (desc.kind, desc.options, desc.frames, desc.channels);
    tracing::trace!(
        kind,
        options,
        frames,
        channels,
        "audio DSP stream: activated"
    );
    // Reserve the live slot before allocating the impulse response and FFT state.
    if dsp
        .active
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |active| {
            (active < dsp.max_streams).then_some(active + 1)
        })
        .is_err()
    {
        return E_OUTOFMEMORY;
    }
    let mut convolution = convolve_enabled()
        .then(|| ConvolutionState::from_desc(desc))
        .flatten();
    // Silence that was asked for (`XIAOHU_DSP_CONVOLVE=0`) is not counted.
    let silent = (convolution.is_none() && convolve_enabled())
        .then(|| SILENT.of(Form::of(desc)))
        .flatten();
    let ahead = if convolution.is_some() && reverb_enabled() {
        block_worker().map(|tx| {
            let (recycle, done) = std::sync::mpsc::sync_channel(1);
            Ahead {
                tx: tx.clone(),
                convolution: std::sync::Arc::new(std::sync::Mutex::new(
                    convolution.take().unwrap(),
                )),
                input: Some(Box::new([0.0; BLOCK_SIZE])),
                recycle,
                done,
            }
        })
    } else {
        None
    };
    let new = Box::new(Stream {
        frames: desc.frames,
        channels: desc.channels,
        status: std::sync::Arc::new(Status {
            submitted: AtomicU32::new(0),
            completed: AtomicU32::new(0),
            reserved: 0,
            result: S_OK,
        }),
        ahead,
        convolution,
        silent,
    });
    let status_ptr = Arc::as_ptr(&new.status);
    let handle = Box::new(StreamHandle {
        active: Arc::clone(&dsp.active),
        live: AtomicBool::new(true),
        stream: Mutex::new(Some(new)),
    });
    let raw = (&*handle) as *const StreamHandle as *mut StreamHandle;
    if !register(dsp, raw) {
        dsp.active.fetch_sub(1, Ordering::AcqRel);
        return E_OUTOFMEMORY;
    }
    dsp.handles.lock().unwrap_or_else(|e| e.into_inner()).push(handle);
    if let Some(form) = silent {
        form.opened.fetch_add(1, Ordering::Relaxed);
    }
    // SAFETY: both out pointers were checked; the status allocation and handle
    // shell are stable in their Boxes until stream deactivation / disconnect.
    unsafe {
        status.write(status_ptr);
        stream.write(raw);
    }
    S_OK
}

pub extern "system" fn XDspDeactivate(stream: *mut StreamHandle) -> HRESULT {
    if stream.is_null() {
        return E_INVALIDARG;
    }
    let Some(mut stream) = retire(stream) else {
        return E_INVALIDARG;
    };
    if let Some(ahead) = &mut stream.ahead {
        ahead.wait();
    }
    // Heavy convolution buffers are dropped after releasing LIVE and the handle lock.
    drop(stream);
    S_OK
}

/// Processes one block and publishes completion: mono 1024-sample convolution
/// runs on the CPU; unsupported modes write silence.
pub extern "system" fn XDspSubmitCommand(
    stream: *mut StreamHandle,
    command: *const Command,
    ticket: *mut u32,
) -> HRESULT {
    if stream.is_null() || command.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes a handle returned by XDspActivate. Its small
    // shell remains allocated until XDspDisconnect, including after deactivate.
    let handle = unsafe { &*stream };
    if !handle.live.load(Ordering::Acquire) {
        return E_INVALIDARG;
    }
    let mut slot = handle.stream.lock().unwrap_or_else(|e| e.into_inner());
    if !handle.live.load(Ordering::Acquire) {
        return E_INVALIDARG;
    }
    let Some(stream) = slot.as_deref_mut() else {
        return E_INVALIDARG;
    };
    // SAFETY: the title provides one command for this stream.
    let command = unsafe { &*command };
    let status = &stream.status;
    let next = status.submitted.load(Ordering::Relaxed).wrapping_add(1);
    if let Some(ahead) = &mut stream.ahead {
        ahead.wait();
        if !command.input.is_null() && !command.output.is_null() {
            let mut input = ahead.input.take().unwrap();
            // SAFETY: mono 1024-sample convolution stream; copy before returning
            // the input buffer to the submitter.
            unsafe {
                std::ptr::copy_nonoverlapping(command.input, input.as_mut_ptr(), BLOCK_SIZE);
            }
            status.submitted.store(next, Ordering::Release);
            let job = BlockJob {
                mode: super::placement::audio_float_mode(),
                convolution: ahead.convolution.clone(),
                input,
                output: command.output as usize,
                gains: command.gains,
                status: status.clone(),
                ticket: next,
                recycle: ahead.recycle.clone(),
            };
            ahead.tx.send(job).expect("DSP worker exited");
            if !ticket.is_null() {
                // SAFETY: optional out parameter.
                unsafe { ticket.write(next) };
            }
            return S_OK;
        }
    }
    if !command.output.is_null() {
        if let Some(conv) = stream.convolution.as_mut()
            && !command.input.is_null()
        {
            // SAFETY: the title supplies a readable, aligned mono block. Copy it
            // before borrowing the output, which may overlap any part of it.
            let input = unsafe { command.input.cast::<[f32; BLOCK_SIZE]>().read() };
            // SAFETY: the title supplies a writable, aligned mono block for the
            // command. No borrow of the guest input survives the copy.
            let output = unsafe { std::slice::from_raw_parts_mut(command.output, BLOCK_SIZE) };
            if reverb_enabled() {
                conv.process(&input, output, command.gains);
            } else {
                dry_passthrough(&input, output, command.gains);
            }
        } else {
            let samples = silent_samples(stream.frames, stream.channels, silent_fit());
            if let Some(form) = stream.silent {
                let input: &[f32] = if command.input.is_null() {
                    &[]
                } else {
                    // SAFETY: the title supplies a readable, aligned block; no
                    // more of it than its 4 KiB buffers hold is looked at.
                    unsafe { std::slice::from_raw_parts(command.input, samples.min(BLOCK_SIZE)) }
                };
                form.block(input);
            }
            // SAFETY: the title's output buffer holds this much (see `silent_fit`).
            unsafe { std::ptr::write_bytes(command.output, 0, samples) };
        }
    }
    status.submitted.store(next, Ordering::Relaxed);
    status.completed.store(next, Ordering::Release);
    if !ticket.is_null() {
        // SAFETY: optional out parameter.
        unsafe { ticket.write(next) };
    }
    S_OK
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dsp",
        dlls: &["chad.dll"],
        exports: vec![
            hle_export!(XDspConnectWithMaximumStreamLimit),
            hle_export!(XDspDisconnect),
            hle_export!(XDspActivate),
            hle_export!(XDspDeactivate),
            hle_export!(XDspSubmitCommand),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_desc(kind: u32, frames: u32, channels: u32, ir: &[f32]) -> StreamDesc {
        StreamDesc {
            kind,
            options: 0,
            frames,
            channels,
            ir_floats: ir.len() as u32,
            ir: if ir.is_empty() {
                std::ptr::null()
            } else {
                ir.as_ptr()
            },
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn convolution_simd_matches_scalar_bits_across_partitions() {
        let simd = fast_fft();
        if !simd.has_avx2_fma {
            return;
        }
        let mut scalar = simd.clone();
        scalar.has_avx2_fma = false;
        let mut seed = 123456789u32;
        let mut sample = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed as i32 as f32) / (i32::MAX as f32)
        };
        let ir: Vec<_> = (0..3 * FFT_SIZE).map(|_| sample()).collect();
        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut vector_state = ConvolutionState::from_desc(&desc).unwrap();
        let mut scalar_state = ConvolutionState::from_desc(&desc).unwrap();
        for block in 0..8 {
            let input = std::array::from_fn::<_, BLOCK_SIZE, _>(|_| if block < 5 { sample() } else { 0.0 });
            let mut actual = [0.0; BLOCK_SIZE];
            let mut expected = [0.0; BLOCK_SIZE];
            vector_state.process_with_fft(&input, &mut actual, [0.25, 0.75], simd);
            scalar_state.process_with_fft(&input, &mut expected, [0.25, 0.75], &scalar);
            for (i, (a, b)) in actual.iter().zip(expected).enumerate() {
                assert_eq!(a.to_bits(), b.to_bits(), "block {block}, sample {i}");
            }
        }
    }

    #[test]
    fn convolution_bin_scale_and_gain_ramp() {
        let mut ir = vec![0.0f32; FFT_SIZE];
        ir[2 * 4] = 1.0;

        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut conv = ConvolutionState::from_desc(&desc).expect("mono 1024 convolution");

        let mut input = vec![0.0f32; BLOCK_SIZE];
        input[0] = 1.0;
        let mut output = vec![0.0f32; BLOCK_SIZE];

        conv.process(&input, &mut output, [0.25, 0.75]);

        for (i, &sample) in output.iter().enumerate() {
            let n = (BLOCK_SIZE + i) as f32;
            let gain = 0.25 + 0.5 * (i as f32 / BLOCK_SIZE as f32);
            let expected =
                2.0 * (2.0 * std::f32::consts::PI * 4.0 * n / FFT_SIZE as f32).cos()
                    * IFFT_SCALE
                    * gain;
            assert!(
                (sample - expected).abs() < 1e-5,
                "sample {i}: got {sample}, expected {expected}"
            );
        }
    }

    #[test]
    fn ir_sentinel_skips_final_partition() {
        let mut ir = vec![0.0f32; 2 * FFT_SIZE];
        ir[FFT_SIZE] = f32::from_bits(IR_SENTINEL);
        ir[FFT_SIZE + 2 * 4] = 1.0;

        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut conv = ConvolutionState::from_desc(&desc).expect("1 valid partition remains");
        assert_eq!(conv.num_partitions, 1);

        let mut impulse = vec![0.0f32; BLOCK_SIZE];
        impulse[0] = 1.0;
        let zeros = vec![0.0f32; BLOCK_SIZE];
        let mut output = vec![1.0f32; BLOCK_SIZE];

        conv.process(&impulse, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&s| s.abs() < 1e-6));

        conv.process(&zeros, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&s| s.abs() < 1e-6));

        let mut only_sentinel = vec![0.0f32; FFT_SIZE];
        only_sentinel[0] = f32::from_bits(IR_SENTINEL);
        let empty_desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &only_sentinel);
        assert!(ConvolutionState::from_desc(&empty_desc).is_none());
    }

    #[test]
    fn non_finite_input_is_silence() {
        let mut ir = vec![0.0f32; 2 * FFT_SIZE];
        ir[2 * 4] = 1.0;
        ir[FFT_SIZE + 2 * 7] = 0.5;
        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut dirty = ConvolutionState::from_desc(&desc).unwrap();
        let mut clean = ConvolutionState::from_desc(&desc).unwrap();

        let mut input = vec![0.0f32; BLOCK_SIZE];
        input[0] = 1.0;
        input[100] = 0.25;
        let mut bad = input.clone();
        bad[7] = f32::NAN;
        bad[8] = f32::INFINITY;
        bad[9] = f32::NEG_INFINITY;
        let zeros = vec![0.0f32; BLOCK_SIZE];
        let (mut a, mut b) = (vec![0.0f32; BLOCK_SIZE], vec![0.0f32; BLOCK_SIZE]);
        // The block itself, then the blocks it stays in (the ring, for the
        // second partition).
        let blocks = [
            (&bad, &input),
            (&zeros, &zeros),
            (&zeros, &zeros),
            (&zeros, &zeros),
        ];
        for (block, (d, c)) in blocks.into_iter().enumerate() {
            dirty.process(d, &mut a, [1.0, 1.0]);
            clean.process(c, &mut b, [1.0, 1.0]);
            assert!(a.iter().all(|s| s.is_finite()), "block {block}: not finite");
            assert_eq!(a, b, "block {block}");
        }
    }

    #[test]
    fn spectrum_ring_delays_by_partition() {
        let mut ir = vec![0.0f32; 2 * FFT_SIZE];
        ir[FFT_SIZE + 2 * 4] = 1.0;

        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut conv = ConvolutionState::from_desc(&desc).expect("2-partition convolution");

        let mut impulse = vec![0.0f32; BLOCK_SIZE];
        impulse[0] = 1.0;
        let zeros = vec![0.0f32; BLOCK_SIZE];
        let mut output = vec![0.0f32; BLOCK_SIZE];

        conv.process(&impulse, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&s| s.abs() < 1e-6));

        conv.process(&zeros, &mut output, [1.0, 1.0]);
        for (i, &sample) in output.iter().enumerate() {
            let n = (BLOCK_SIZE + i) as f32;
            let expected =
                2.0 * (2.0 * std::f32::consts::PI * 4.0 * n / FFT_SIZE as f32).cos() * IFFT_SCALE;
            assert!(
                (sample - expected).abs() < 1e-5,
                "delayed sample {i}: got {sample}, expected {expected}"
            );
        }

        conv.process(&zeros, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&s| s.abs() < 1e-6));
    }

    #[test]
    fn reverb_switch_defaults_on_and_accepts_off_values() {
        let enabled = |value: Option<&str>| {
            reverb_enabled_values(value.map(std::ffi::OsStr::new), None)
        };
        assert!(enabled(None));
        assert!(enabled(Some("1")));
        assert!(enabled(Some("true")));
        assert!(!enabled(Some("0")));
        assert!(!enabled(Some("off")));
        assert!(!enabled(Some(" false ")));
        assert!(!enabled(Some("NO")));
        // `set XIAOHU_DSP_REVERB="0"` in cmd stores the quotes.
        assert!(!enabled(Some("\"0\"")));
        // A default-on switch keeps its default for an empty value or a
        // value that is no switch word.
        assert!(enabled(Some("")));
        assert!(enabled(Some("disabled")));
        // XIAOHU_DSP_REVERB wins over VICTORY_DSP_REVERB.
        assert!(reverb_enabled_values(
            Some(std::ffi::OsStr::new("1")),
            Some(std::ffi::OsStr::new("0")),
        ));
        assert!(!reverb_enabled_values(
            None,
            Some(std::ffi::OsStr::new("\"off\"")),
        ));
    }

    #[test]
    fn dry_bypass_preserves_input_and_gain_ramp() {
        let input = vec![1.0f32; BLOCK_SIZE];
        let mut output = vec![0.0f32; BLOCK_SIZE];
        dry_passthrough(&input, &mut output, [0.25, 0.75]);
        assert!((output[0] - 0.25).abs() < 1e-6);
        assert!((output[BLOCK_SIZE - 1] - (0.25 + 0.5 * 1023.0 / 1024.0)).abs() < 1e-6);
    }

    #[test]
    fn silent_answers_stay_within_the_titles_buffers() {
        assert_eq!(silent_samples(1024, 2, true), 1024);
        assert_eq!(silent_samples(1024, 2, false), 2048);
        assert_eq!(silent_samples(1024, 1, true), 1024);
        assert_eq!(silent_samples(512, 1, true), 512);
        assert_eq!(silent_samples(512, 2, true), 1024);
    }

    #[test]
    fn silent_answers_are_counted_by_form() {
        let forms = SilentForms::new();
        let desc = make_desc(CONVOLUTION, 1024, 2, &[1.0]);
        let stereo = Form::of(&desc);
        assert_eq!(
            stereo,
            Form { kind: 1, options: 0, channels: 2, frames: 1024, response: true }
        );
        let transform = Form::of(&make_desc(2, 1024, 1, &[]));
        for form in [stereo, transform] {
            assert_eq!(Form::unpack(form.pack()), form);
        }
        assert_eq!(forms.seen().count(), 0);
        assert_eq!(forms.events(), 0);

        let place = forms.of(stereo).unwrap();
        place.block(&[0.0, 1e-9, f32::NAN]);
        place.block(&[0.0, -0.1]);
        place.block(&[]);
        forms.of(transform).unwrap().refused.fetch_add(1, Ordering::Relaxed);
        assert!(std::ptr::eq(place, forms.of(stereo).unwrap()));
        assert_eq!(place.blocks.load(Ordering::Relaxed), 3);
        assert_eq!(place.with_sound.load(Ordering::Relaxed), 1);
        assert_eq!(forms.seen().map(|(form, _)| form).collect::<Vec<_>>(), [stereo, transform]);
        assert_eq!(forms.events(), 4);

        // A full table counts no further forms, and keeps the ones it has.
        for options in 1..=u8::MAX {
            let _ = forms.of(Form { options, ..stereo });
        }
        assert_eq!(forms.seen().count(), 8);
        assert!(forms.of(Form { options: u8::MAX, ..stereo }).is_none());
        assert!(std::ptr::eq(place, forms.of(stereo).unwrap()));
    }

    #[test]
    fn silent_answers_are_said_at_once_and_then_now_and_again() {
        let every = Duration::from_secs(30);
        let start = Instant::now();
        assert!(!silent_answers_due(None, start, 0, every), "nothing to say");
        assert!(silent_answers_due(None, start, 1, every));
        let said = Some((start, 5));
        assert!(!silent_answers_due(said, start + every / 2, 9, every), "too soon");
        assert!(!silent_answers_due(said, start + every * 2, 5, every), "nothing new");
        assert!(silent_answers_due(said, start + every, 6, every));
    }

    #[test]
    fn unsupported_modes_output_silence_and_publish_completion() {
        let mut dsp_mem = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        let hr = XDspConnectWithMaximumStreamLimit(
            dsp_mem.as_mut_ptr().cast(),
            dsp_mem.len() as u32,
            1,
            4,
            2,
            &mut dsp,
        );
        assert_eq!(hr, S_OK);
        assert!(!dsp.is_null());

        for (kind, channels) in [(CONVOLUTION, 2), (2, 1)] {
            let desc = make_desc(kind, BLOCK_SIZE as u32, channels, &[]);
            let mut status_ptr = std::ptr::null();
            let mut stream = std::ptr::null_mut();
            assert_eq!(
                XDspActivate(dsp, &desc, &mut status_ptr, &mut stream),
                S_OK
            );
            assert!(!status_ptr.is_null());
            assert!(!stream.is_null());

            let samples = BLOCK_SIZE * channels as usize;
            let input = vec![1.0f32; samples];
            let mut output = vec![1.0f32; samples];
            let cmd = Command {
                gains: [1.0, 1.0],
                input: input.as_ptr(),
                output: output.as_mut_ptr(),
                reserved: 0,
            };
            let mut ticket = 0u32;
            assert_eq!(XDspSubmitCommand(stream, &cmd, &mut ticket), S_OK);
            assert_eq!(ticket, 1);
            // Past 4 KiB lies another buffer of the title's.
            let written = silent_samples(BLOCK_SIZE as u32, channels, silent_fit());
            assert!(output[..written].iter().all(|&s| s == 0.0));
            assert!(output[written..].iter().all(|&s| s == 1.0));

            // SAFETY: `status_ptr` points to the stream's live status block until deactivation.
            let status = unsafe { &*status_ptr };
            assert_eq!(status.submitted.load(Ordering::Acquire), 1);
            assert_eq!(status.completed.load(Ordering::Acquire), 1);
            assert_eq!(status.result, S_OK);

            assert_eq!(XDspDeactivate(stream), S_OK);
        }

        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn convolution_submission_matches_inline_pcm_through_teardown() {
        let mut mem = vec![0u8; 0x10000];
        let mut dsp = std::ptr::null_mut();
        assert_eq!(
            XDspConnectWithMaximumStreamLimit(mem.as_mut_ptr().cast(), 0x10000, 1, 1, 1, &mut dsp),
            S_OK
        );
        let mut ir = vec![0.0; FFT_SIZE];
        ir[8] = 1.0;
        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut reference = ConvolutionState::from_desc(&desc).unwrap();
        let mut status = std::ptr::null();
        let mut stream = std::ptr::null_mut();
        assert_eq!(XDspActivate(dsp, &desc, &mut status, &mut stream), S_OK);
        let mut inputs = vec![0.0f32; BLOCK_SIZE];
        let mut expected = vec![[0.0; BLOCK_SIZE]; 8];
        let mut outputs = expected.clone();
        for (index, (out, reference_out)) in outputs.iter_mut().zip(&mut expected).enumerate() {
            inputs.rotate_left(1);
            inputs[index] = 0.75;
            let gains = [0.1, 0.8];
            if convolve_enabled() {
                if reverb_enabled() {
                    reference.process(&inputs, reference_out, gains);
                } else {
                    dry_passthrough(&inputs, reference_out, gains);
                }
            }
            let cmd = Command {
                gains,
                input: inputs.as_ptr(),
                output: out.as_mut_ptr(),
                reserved: 0,
            };
            let mut ticket = 0;
            assert_eq!(XDspSubmitCommand(stream, &cmd, &mut ticket), S_OK);
            assert_eq!(ticket, index as u32 + 1);
        }
        assert_eq!(XDspDeactivate(stream), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
        for (actual, expected) in outputs.iter().flatten().zip(expected.iter().flatten()) {
            assert_eq!(actual.to_bits(), expected.to_bits());
        }
    }

    #[test]
    fn overlapping_mono_buffers_match_disjoint_output() {
        let mut input = [0.0; BLOCK_SIZE];
        input[0] = 1.0;
        input[BLOCK_SIZE - 1] = -0.5;
        let mut reference = [0.0; BLOCK_SIZE];
        submit_mono_block(input.as_ptr(), reference.as_mut_ptr());
        assert!(reference.iter().any(|&sample| sample != 0.0));

        for (src, dst) in [(0, 0), (0, 1), (1, 0)] {
            let mut samples = [0.0; BLOCK_SIZE + 1];
            samples[src..src + BLOCK_SIZE].copy_from_slice(&input);
            let base = samples.as_mut_ptr();
            submit_mono_block(base.wrapping_add(src), base.wrapping_add(dst));
            assert_eq!(
                samples[dst..dst + BLOCK_SIZE],
                reference,
                "input offset {src}, output offset {dst}"
            );
        }
    }

    // Each layout needs a fresh stream so the convolution history starts empty.
    fn submit_mono_block(input: *const f32, output: *mut f32) {
        let mut dsp_mem = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        assert_eq!(
            XDspConnectWithMaximumStreamLimit(
                dsp_mem.as_mut_ptr().cast(),
                dsp_mem.len() as u32,
                1,
                1,
                1,
                &mut dsp,
            ),
            S_OK
        );
        let mut ir = vec![0.0; FFT_SIZE];
        ir[8] = 1.0;
        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut status_ptr = std::ptr::null();
        let mut stream = std::ptr::null_mut();
        assert_eq!(XDspActivate(dsp, &desc, &mut status_ptr, &mut stream), S_OK);

        let cmd = Command {
            gains: [0.25, 0.75],
            input,
            output,
            reserved: 0,
        };
        let mut ticket = 0u32;
        assert_eq!(XDspSubmitCommand(stream, &cmd, &mut ticket), S_OK);
        assert_eq!(ticket, 1);

        // SAFETY: `status_ptr` belongs to the active stream.
        let status = unsafe { &*status_ptr };
        assert_eq!(
            (
                status.submitted.load(Ordering::Relaxed),
                status.completed.load(Ordering::Acquire),
                status.result,
            ),
            (1, 1, S_OK)
        );

        assert_eq!(XDspDeactivate(stream), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn ahead_convolution_matches_inline_pcm_bits() {
        let mut mem = vec![0u8; 0x10000];
        let mut dsp = std::ptr::null_mut();
        assert_eq!(
            XDspConnectWithMaximumStreamLimit(mem.as_mut_ptr().cast(), 0x10000, 1, 1, 1, &mut dsp),
            S_OK
        );
        let mut ir = vec![0.0; FFT_SIZE];
        ir[8] = 1.0;
        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut reference = ConvolutionState::from_desc(&desc).unwrap();
        let mut status = std::ptr::null();
        let mut stream = std::ptr::null_mut();
        assert_eq!(XDspActivate(dsp, &desc, &mut status, &mut stream), S_OK);
        // SAFETY: `stream` is live and idle immediately after activation.
        {
            let mut guard = unsafe { (*stream).stream.lock().unwrap_or_else(|e| e.into_inner()) };
            let inner = guard.as_mut().expect("live stream");
            if let Some(conv) = inner.convolution.take() {
                let tx = spawn_block_worker().expect("spawn dsp worker");
                let (recycle, done) = std::sync::mpsc::sync_channel(1);
                inner.ahead = Some(Ahead {
                    tx,
                    convolution: std::sync::Arc::new(std::sync::Mutex::new(conv)),
                    input: Some(Box::new([0.0; BLOCK_SIZE])),
                    recycle,
                    done,
                });
            }
        }
        let mut inputs = vec![0.0f32; BLOCK_SIZE];
        let mut expected = vec![[0.0; BLOCK_SIZE]; 8];
        let mut outputs = expected.clone();
        for (index, (out, reference_out)) in outputs.iter_mut().zip(&mut expected).enumerate() {
            inputs.rotate_left(1);
            inputs[index] = 0.75;
            let gains = [0.1, 0.8];
            if convolve_enabled() {
                reference.process(&inputs, reference_out, gains);
            }
            let cmd = Command {
                gains,
                input: inputs.as_ptr(),
                output: out.as_mut_ptr(),
                reserved: 0,
            };
            let mut ticket = 0;
            assert_eq!(XDspSubmitCommand(stream, &cmd, &mut ticket), S_OK);
            assert_eq!(ticket, index as u32 + 1);
        }
        assert_eq!(XDspDeactivate(stream), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
        for (actual, expected) in outputs.iter().flatten().zip(expected.iter().flatten()) {
            assert_eq!(actual.to_bits(), expected.to_bits());
        }
    }

    #[test]
    #[ignore]
    fn bench_dsp_ahead_submit_ms_per_frame() {
        let mut mem = vec![0u8; 0x10000];
        let mut dsp = std::ptr::null_mut();
        assert_eq!(
            XDspConnectWithMaximumStreamLimit(mem.as_mut_ptr().cast(), 0x10000, 1, 4, 4, &mut dsp),
            S_OK
        );
        // 8-partition IR typical of game reverb tail (~170 ms at 48 kHz).
        let mut ir = vec![0.0f32; 8 * FFT_SIZE];
        for p in 0..8 {
            ir[p * FFT_SIZE + 8] = 0.5f32.powi(p as i32);
        }
        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut status_in = std::ptr::null();
        let mut s_in = std::ptr::null_mut();
        assert_eq!(XDspActivate(dsp, &desc, &mut status_in, &mut s_in), S_OK);
        let mut status_ah = std::ptr::null();
        let mut s_ah = std::ptr::null_mut();
        assert_eq!(XDspActivate(dsp, &desc, &mut status_ah, &mut s_ah), S_OK);
        // SAFETY: `s_ah` is live and idle.
        {
            let mut slot = unsafe { (*s_ah).stream.lock().unwrap() };
            let stream = slot.as_deref_mut().expect("live stream");
            if let Some(conv) = stream.convolution.take() {
                let tx = spawn_block_worker().expect("spawn dsp worker");
                let (recycle, done) = std::sync::mpsc::sync_channel(1);
                stream.ahead = Some(Ahead {
                    tx,
                    convolution: std::sync::Arc::new(std::sync::Mutex::new(conv)),
                    input: Some(Box::new([0.0; BLOCK_SIZE])),
                    recycle,
                    done,
                });
            }
        }
        let input: Vec<f32> = (0..BLOCK_SIZE).map(|i| (i as f32 * 0.01).sin() * 0.5).collect();
        let mut out_in = vec![0.0f32; BLOCK_SIZE];
        let mut out_ah = vec![0.0f32; BLOCK_SIZE];
        let cmd_in = Command { gains: [0.2, 0.8], input: input.as_ptr(), output: out_in.as_mut_ptr(), reserved: 0 };
        let cmd_ah = Command { gains: [0.2, 0.8], input: input.as_ptr(), output: out_ah.as_mut_ptr(), reserved: 0 };
        // ~4 blocks/frame across active reverb buses at 30 fps (48 kHz / 1024 / 30 â‰ˆ 1.56 blocks/bus/frame).
        const BLOCKS_PER_FRAME: usize = 4;
        const FRAMES: usize = 200;
        let t0 = std::time::Instant::now();
        for _ in 0..(FRAMES * BLOCKS_PER_FRAME) {
            let mut ticket = 0;
            assert_eq!(XDspSubmitCommand(s_in, &cmd_in, &mut ticket), S_OK);
        }
        let inline_ms = t0.elapsed().as_secs_f64() * 1000.0 / FRAMES as f64;
        // Measure submit-only title-thread cost when spaced by normal audio frame work (~100 us).
        let mut ahead_submit_ns = 0u128;
        for _ in 0..(FRAMES * BLOCKS_PER_FRAME) {
            // Wait until previous block completed as happens between audio ticks.
            // SAFETY: live stream status.
            let st = unsafe { &*status_ah };
            while st.completed.load(Ordering::Acquire) != st.submitted.load(Ordering::Acquire) {
                std::hint::spin_loop();
            }
            let mut ticket = 0;
            let ts = std::time::Instant::now();
            assert_eq!(XDspSubmitCommand(s_ah, &cmd_ah, &mut ticket), S_OK);
            ahead_submit_ns += ts.elapsed().as_nanos();
        }
        let ahead_ms = (ahead_submit_ns as f64 / 1e6) / FRAMES as f64;
        assert_eq!(XDspDeactivate(s_in), S_OK);
        assert_eq!(XDspDeactivate(s_ah), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
        println!(
            "BENCH dsp_ahead ({BLOCKS_PER_FRAME} blocks/frame, 8 partitions): inline={inline_ms:.4} ms/frame ahead_title_submit={ahead_ms:.4} ms/frame saved={:.4} ms/frame",
            inline_ms - ahead_ms
        );
    }

    #[test]
    fn subnormal_input_hits_silent_bypass() {
        let mut ir = vec![0.0f32; FFT_SIZE];
        ir[2 * 4] = 1.0;

        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut conv = ConvolutionState::from_desc(&desc).expect("mono 1024 convolution");

        let mut subnormal = vec![f32::from_bits(1); BLOCK_SIZE];
        subnormal[17] = -1e-20;
        subnormal[33] = 1e-40;
        subnormal[64] = f32::NAN;
        let mut output = vec![1.0f32; BLOCK_SIZE];

        conv.process(&subnormal, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&s| s == 0.0));
        assert!(!conv.x_nonzero[0], "subnormal block must bypass FFT ring");
        assert!(conv.quiet >= conv.num_partitions);

        // Audible signal above the silence floor still runs convolution normally.
        let mut quiet_audible = vec![0.0f32; BLOCK_SIZE];
        quiet_audible[0] = 1e-12;
        conv.process(&quiet_audible, &mut output, [1.0, 1.0]);
        assert_eq!(conv.quiet, 0);
        assert!(conv.x_nonzero[0]);

        // Once the input decays back into subnormals, the ring slot clears and
        // silent bypass engages immediately after `num_partitions` quiet blocks.
        output.fill(1.0);
        conv.process(&subnormal, &mut output, [1.0, 1.0]);
        assert!(output.iter().all(|&s| s == 0.0));
        assert!(!conv.x_nonzero[0]);
        assert_eq!(conv.quiet, 1);
    }

    #[test]
    fn hot10_dsp_convolution_tiled_bit_identical_and_microbench() {
        use std::hint::black_box;
        use std::time::Instant;

        // Verify bit-identical IEEE-754 output across varied partition counts and ring wrap.
        for num_parts in [1usize, 7, 32, 64] {
            let mut ir = vec![0.0f32; num_parts * FFT_SIZE];
            for p in 0..num_parts {
                if p % 5 == 3 {
                    continue; // sparse zero partition
                }
                for b in 0..HALF_BINS {
                    let t = (p * HALF_BINS + b) as f32 * 0.0137;
                    ir[p * FFT_SIZE + 2 * b] = t.sin() * 0.25 / (p + 1) as f32;
                    ir[p * FFT_SIZE + 2 * b + 1] = t.cos() * 0.25 / (p + 1) as f32;
                }
            }
            let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
            let mut c_old = ConvolutionState::from_desc(&desc).unwrap();
            let mut c_new = ConvolutionState::from_desc(&desc).unwrap();
            let mut out_old = vec![0.0f32; BLOCK_SIZE];
            let mut out_new = vec![0.0f32; BLOCK_SIZE];
            let mut c_fast = ConvolutionState::from_desc(&desc).unwrap();
            let mut out_fast = vec![0.0f32; BLOCK_SIZE];
            for blk in 0..(num_parts + 4).min(20) {
                let input: Vec<f32> = (0..BLOCK_SIZE)
                    .map(|i| ((blk * 131 + i) as f32 * 0.031).sin() * 0.4)
                    .collect();
                c_old.process_with(&input, &mut out_old, [0.3, 0.7], false, false, fast_fft());
                c_new.process_with(&input, &mut out_new, [0.3, 0.7], true, false, fast_fft());
                let bits_old: Vec<u32> = out_old.iter().map(|v| v.to_bits()).collect();
                let bits_new: Vec<u32> = out_new.iter().map(|v| v.to_bits()).collect();
                assert_eq!(bits_old, bits_new, "bit mismatch parts={num_parts} blk={blk}");
                // XIAOHU_DSP_CONV_FAST path (AoSoA-8) against the same legacy output.
                c_fast.process_with(&input, &mut out_fast, [0.3, 0.7], false, true, fast_fft());
                let bits_fast: Vec<u32> = out_fast.iter().map(|v| v.to_bits()).collect();
                assert_eq!(bits_old, bits_fast, "fast-path bit mismatch parts={num_parts} blk={blk}");
            }
        }

        // Microbenchmark 64-partition reverb convolution (steady-state filled ring).
        let num_parts = 64usize;
        let mut ir = vec![0.0f32; num_parts * FFT_SIZE];
        for p in 0..num_parts {
            for b in 0..HALF_BINS {
                let t = (p * HALF_BINS + b) as f32 * 0.011;
                ir[p * FFT_SIZE + 2 * b] = t.sin() * 0.1;
                ir[p * FFT_SIZE + 2 * b + 1] = t.cos() * 0.1;
            }
        }
        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut c_old = ConvolutionState::from_desc(&desc).unwrap();
        let mut c_new = ConvolutionState::from_desc(&desc).unwrap();
        let input: Vec<f32> = (0..BLOCK_SIZE).map(|i| (i as f32 * 0.02).sin() * 0.5).collect();
        let mut out = vec![0.0f32; BLOCK_SIZE];
        // Prime all 64 ring partitions.
        for _ in 0..num_parts {
            c_old.process_with(&input, &mut out, [0.5, 0.5], false, false, fast_fft());
            c_new.process_with(&input, &mut out, [0.5, 0.5], true, false, fast_fft());
        }

        let iters = 2_000usize;
        let t0 = Instant::now();
        let mut acc_old = 0u64;
        for _ in 0..iters {
            c_old.process_with(black_box(&input), &mut out, [0.4, 0.6], false, false, fast_fft());
            acc_old = acc_old.wrapping_add(black_box(out[512].to_bits() as u64));
        }
        let old_ns = t0.elapsed().as_nanos() as f64 / iters as f64;

        let t1 = Instant::now();
        let mut acc_new = 0u64;
        for _ in 0..iters {
            c_new.process_with(black_box(&input), &mut out, [0.4, 0.6], true, false, fast_fft());
            acc_new = acc_new.wrapping_add(black_box(out[512].to_bits() as u64));
        }
        let new_ns = t1.elapsed().as_nanos() as f64 / iters as f64;
        assert_eq!(acc_old, acc_new);
        eprintln!(
            "hot10 bench dsp::ConvolutionState::process (64 parts): old={old_ns:.1} ns/call -> fast={new_ns:.1} ns/call ({:.2}x)",
            old_ns / new_ns.max(0.01)
        );
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn hot4_dsp_conv_fast_bit_identical_and_microbench() {
        use std::hint::black_box;
        use std::time::Instant;

        let fft = fast_fft();
        if !fft.has_avx2_fma {
            return;
        }
        // Verify exact bit-for-bit (`to_bits()`) equality between batched
        // `mac_bins_avx2_k` and legacy per-partition `mac_bins_avx2` across
        // all remainder sizes (1, 2, 3, 4, 5, 7, 16, 64, 128) and sparse masks.
        for &np in &[1usize, 2, 3, 4, 5, 7, 16, 64, 128] {
            let mut x_re = vec![0.0f32; np * HALF_BINS];
            let mut x_im = vec![0.0f32; np * HALF_BINS];
            let mut h_re = vec![0.0f32; np * HALF_BINS];
            let mut h_im = vec![0.0f32; np * HALF_BINS];
            let mut rng = 0x1234_5678_9ABC_DEF0u64 ^ (np as u64);
            let mut next_f32 = || -> f32 {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                ((rng & 0xFFFF) as f32 / 32768.0) - 1.0
            };
            for i in 0..(np * HALF_BINS) {
                x_re[i] = next_f32();
                x_im[i] = next_f32();
                h_re[i] = next_f32();
                h_im[i] = next_f32();
            }
            let h_nz: Vec<bool> = (0..np).map(|k| k % 5 != 3).collect();
            let x_nz: Vec<bool> = (0..np).map(|k| k % 7 != 4).collect();
            let head = np / 2;

            // Legacy path
            let mut yr_old = [0.0f32; HALF_BINS];
            let mut yi_old = [0.0f32; HALF_BINS];
            for k in 0..np {
                if !h_nz[k] {
                    continue;
                }
                let slot = (head + np - k) % np;
                if !x_nz[slot] {
                    continue;
                }
                let x_off = slot * HALF_BINS;
                let h_off = k * HALF_BINS;
                unsafe {
                    mac_bins_avx2(
                        &mut yr_old,
                        &mut yi_old,
                        &x_re[x_off..x_off + HALF_BINS],
                        &x_im[x_off..x_off + HALF_BINS],
                        &h_re[h_off..h_off + HALF_BINS],
                        &h_im[h_off..h_off + HALF_BINS],
                    );
                }
            }

            // Fast AoSoA-8 batched path (dirty initial buffer to prove `FIRST = true` overwrites cleanly)
            const STRIDE: usize = 2 * HALF_BINS;
            let mut x_ri = vec![0.0f32; np * STRIDE];
            let mut h_ri = vec![0.0f32; np * STRIDE];
            for p in 0..np {
                pack_ri8(
                    &x_re[p * HALF_BINS..(p + 1) * HALF_BINS],
                    &x_im[p * HALF_BINS..(p + 1) * HALF_BINS],
                    &mut x_ri[p * STRIDE..(p + 1) * STRIDE],
                );
                pack_ri8(
                    &h_re[p * HALF_BINS..(p + 1) * HALF_BINS],
                    &h_im[p * HALF_BINS..(p + 1) * HALF_BINS],
                    &mut h_ri[p * STRIDE..(p + 1) * STRIDE],
                );
            }
            let mut yr_new = [12345.0f32; HALF_BINS];
            let mut yi_new = [-98765.0f32; HALF_BINS];
            let mut first = true;
            for k in 0..np {
                if !h_nz[k] {
                    continue;
                }
                let slot = if head >= k { head - k } else { head + np - k };
                if !x_nz[slot] {
                    continue;
                }
                let x_off = slot * STRIDE;
                let h_off = k * STRIDE;
                unsafe {
                    if first {
                        mac_bins_avx2_ri::<true>(
                            &mut yr_new,
                            &mut yi_new,
                            &x_ri[x_off..x_off + STRIDE],
                            &h_ri[h_off..h_off + STRIDE],
                        );
                        first = false;
                    } else {
                        mac_bins_avx2_ri::<false>(
                            &mut yr_new,
                            &mut yi_new,
                            &x_ri[x_off..x_off + STRIDE],
                            &h_ri[h_off..h_off + STRIDE],
                        );
                    }
                }
            }
            if first {
                yr_new.fill(0.0);
                yi_new.fill(0.0);
            }
            for b in 0..HALF_BINS {
                assert_eq!(yr_old[b].to_bits(), yr_new[b].to_bits(), "yr bit mismatch np={np} bin={b}");
                assert_eq!(yi_old[b].to_bits(), yi_new[b].to_bits(), "yi bit mismatch np={np} bin={b}");
            }
        }

        // Microbench on 32-partition (L2) and 128-partition (L3) convolution MAC.
        const STRIDE: usize = 2 * HALF_BINS;
        for (np, iters) in [(32usize, 8_000usize), (128usize, 2_000usize)] {
            let x_re = vec![0.25f32; np * HALF_BINS];
            let x_im = vec![-0.125f32; np * HALF_BINS];
            let h_re = vec![0.5f32; np * HALF_BINS];
            let h_im = vec![0.0625f32; np * HALF_BINS];
            let mut x_ri = vec![0.0f32; np * STRIDE];
            let mut h_ri = vec![0.0f32; np * STRIDE];
            for p in 0..np {
                pack_ri8(
                    &x_re[p * HALF_BINS..(p + 1) * HALF_BINS],
                    &x_im[p * HALF_BINS..(p + 1) * HALF_BINS],
                    &mut x_ri[p * STRIDE..(p + 1) * STRIDE],
                );
                pack_ri8(
                    &h_re[p * HALF_BINS..(p + 1) * HALF_BINS],
                    &h_im[p * HALF_BINS..(p + 1) * HALF_BINS],
                    &mut h_ri[p * STRIDE..(p + 1) * STRIDE],
                );
            }
            let mut yr = [0.0f32; HALF_BINS];
            let mut yi = [0.0f32; HALF_BINS];

            let t_old = Instant::now();
            for _ in 0..iters {
                yr.fill(0.0);
                yi.fill(0.0);
                for k in 0..np {
                    let off = k * HALF_BINS;
                    unsafe {
                        mac_bins_avx2(
                            &mut yr,
                            &mut yi,
                            &x_re[off..off + HALF_BINS],
                            &x_im[off..off + HALF_BINS],
                            &h_re[off..off + HALF_BINS],
                            &h_im[off..off + HALF_BINS],
                        );
                    }
                }
                black_box(yr[0]);
            }
            let dt_old = t_old.elapsed();

            let t_new = Instant::now();
            for _ in 0..iters {
                for g in 0..np {
                    let off = g * STRIDE;
                    unsafe {
                        if g == 0 {
                            mac_bins_avx2_ri::<true>(
                                &mut yr,
                                &mut yi,
                                &x_ri[off..off + STRIDE],
                                &h_ri[off..off + STRIDE],
                            );
                        } else {
                            mac_bins_avx2_ri::<false>(
                                &mut yr,
                                &mut yi,
                                &x_ri[off..off + STRIDE],
                                &h_ri[off..off + STRIDE],
                            );
                        }
                    }
                }
                black_box(yr[0]);
            }
            let dt_new = t_new.elapsed();

            eprintln!(
                "BENCH_HOT4 dsp_conv_fast (np={np}, {iters} blocks): old={:.2} us/block new={:.2} us/block speedup={:.2}x",
                dt_old.as_nanos() as f64 / (iters as f64 * 1000.0),
                dt_new.as_nanos() as f64 / (iters as f64 * 1000.0),
                dt_old.as_secs_f64() / dt_new.as_secs_f64().max(1e-9),
            );
        }
    }

    #[test]
    fn fused_inverse_pack_bitrev_matches_two_pass_bits_for_every_bin() {
        let fft = fast_fft();
        let mut yr = [0.0f32; HALF_BINS];
        let mut yi = [0.0f32; HALF_BINS];
        for bin in 0..HALF_BINS {
            yr[bin] = -0.75;
            yi[bin] = 0.125;

            let mut two_re = [0.0f32; REAL_FFT_M];
            let mut two_im = [0.0f32; REAL_FFT_M];
            two_re[0] = 0.5 * yr[0];
            two_im[0] = 0.5 * yr[0];
            two_re[REAL_FFT_HALF] = yr[REAL_FFT_HALF];
            two_im[REAL_FFT_HALF] = -yi[REAL_FFT_HALF];
            for k in 1..REAL_FFT_HALF {
                let j = REAL_FFT_M - k;
                let (rk, ik, rj, ij) = (yr[k], yi[k], yr[j], yi[j]);
                let er = 0.5 * (rk + rj);
                let ei = 0.5 * (ik - ij);
                let dr = 0.5 * (rk - rj);
                let di = 0.5 * (ik + ij);
                let (wr, wi) = (fft.r_cos[k], fft.r_sin[k]);
                let or = dr * wr + di * wi;
                let oi = di * wr - dr * wi;
                two_re[k] = er - oi;
                two_im[k] = ei + or;
                two_re[j] = er + oi;
                two_im[j] = or - ei;
            }
            for i in 0..REAL_FFT_M {
                let j = fft.rev[i] as usize;
                if i < j {
                    two_re.swap(i, j);
                    two_im.swap(i, j);
                }
            }

            let mut fused_re = [f32::NAN; REAL_FFT_M];
            let mut fused_im = [f32::NAN; REAL_FFT_M];
            fft.pack_inverse_bitrev(&yr, &yi, &mut fused_re, &mut fused_im);
            for i in 0..REAL_FFT_M {
                assert_eq!(
                    (fused_re[i].to_bits(), fused_im[i].to_bits()),
                    (two_re[i].to_bits(), two_im[i].to_bits()),
                    "bin {bin}, slot {i}"
                );
            }

            yr[bin] = 0.0;
            yi[bin] = 0.0;
        }
    }

    #[test]
    fn fused_forward_pack_stage1_matches_full_path_bits() {
        let fft = fast_fft();
        let mut samples: [f32; BLOCK_SIZE] =
            std::array::from_fn(|i| ((i * 23) as f32 * 0.013).sin());
        samples[7] = f32::NAN;
        samples[19] = f32::INFINITY;
        samples[42] = f32::NEG_INFINITY;

        let mut full_re = [0.0f32; REAL_FFT_M];
        let mut full_im = [0.0f32; REAL_FFT_M];
        for k in 0..REAL_FFT_HALF {
            let even = samples[2 * k];
            let odd = samples[2 * k + 1];
            full_re[k] = if even.is_finite() { even } else { 0.0 };
            full_im[k] = if odd.is_finite() { odd } else { 0.0 };
        }
        fft.run_1024(&mut full_re, &mut full_im, false);

        let mut fused_re = [f32::NAN; REAL_FFT_M];
        let mut fused_im = [f32::NAN; REAL_FFT_M];
        fft.pack_forward_zero_padded_stage1(&samples, &mut fused_re, &mut fused_im);
        fft.run_1024_from_stage2(&mut fused_re, &mut fused_im, false);

        for i in 0..REAL_FFT_M {
            assert_eq!(fused_re[i].to_bits(), full_re[i].to_bits(), "re[{i}]");
            assert_eq!(fused_im[i].to_bits(), full_im[i].to_bits(), "im[{i}]");
        }
    }

    fn connect_and_activate(max_streams: u32) -> (*mut Dsp, Vec<*mut StreamHandle>) {
        let mut dsp_mem = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        assert_eq!(
            XDspConnectWithMaximumStreamLimit(
                dsp_mem.as_mut_ptr().cast(),
                dsp_mem.len() as u32,
                1,
                max_streams,
                2,
                &mut dsp,
            ),
            S_OK
        );
        let ir = vec![0.0f32; FFT_SIZE];
        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut streams = Vec::new();
        for _ in 0..max_streams {
            let mut status_ptr = std::ptr::null();
            let mut stream = std::ptr::null_mut();
            assert_eq!(XDspActivate(dsp, &desc, &mut status_ptr, &mut stream), S_OK);
            streams.push(stream);
        }
        (dsp, streams)
    }

    fn activate_one(dsp: *mut Dsp) -> *mut StreamHandle {
        let ir = vec![0.0f32; FFT_SIZE];
        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut status_ptr = std::ptr::null();
        let mut stream = std::ptr::null_mut();
        assert_eq!(XDspActivate(dsp, &desc, &mut status_ptr, &mut stream), S_OK);
        stream
    }

    #[test]
    fn single_deactivate_returns_slot_to_pool() {
        let (dsp, streams) = connect_and_activate(1);
        let stream = streams[0];
        assert_eq!(XDspDeactivate(stream), S_OK);

        let second = activate_one(dsp);
        assert_eq!(XDspDeactivate(second), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn second_deactivate_of_same_stream_is_rejected_and_leaves_other_stream_live() {
        let (dsp, streams) = connect_and_activate(2);
        let (a, b) = (streams[0], streams[1]);

        assert_eq!(XDspDeactivate(a), S_OK);
        let stale_command = Command {
            gains: [1.0, 1.0],
            input: std::ptr::null(),
            output: std::ptr::null_mut(),
            reserved: 0,
        };
        assert_eq!(XDspSubmitCommand(a, &stale_command, std::ptr::null_mut()), E_INVALIDARG);
        assert_eq!(XDspDeactivate(a), E_INVALIDARG);

        assert_eq!(XDspDeactivate(b), S_OK);

        let fresh = [activate_one(dsp), activate_one(dsp)];
        for stream in fresh {
            assert_eq!(XDspDeactivate(stream), S_OK);
        }
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn duplicate_deactivate_keeps_other_stream_playing_and_frees_one_slot_for_replacement() {
        let mut dsp_mem = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        assert_eq!(
            XDspConnectWithMaximumStreamLimit(
                dsp_mem.as_mut_ptr().cast(),
                dsp_mem.len() as u32,
                1,
                2,
                2,
                &mut dsp,
            ),
            S_OK
        );

        let mut ir = vec![0.0f32; FFT_SIZE];
        ir[2 * 4] = 1.0;
        let desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);

        let activate = |dsp: *mut Dsp| -> (*mut StreamHandle, *const Status) {
            let mut status_ptr = std::ptr::null();
            let mut stream = std::ptr::null_mut();
            assert_eq!(XDspActivate(dsp, &desc, &mut status_ptr, &mut stream), S_OK);
            (stream, status_ptr)
        };

        let mut input = vec![0.0f32; BLOCK_SIZE];
        input[0] = 1.0;
        let submit_and_verify =
            |stream: *mut StreamHandle, status_ptr: *const Status, expected_ticket: u32| {
                let mut output = vec![0.0f32; BLOCK_SIZE];
                let cmd = Command {
                    gains: [0.25, 0.75],
                    input: input.as_ptr(),
                    output: output.as_mut_ptr(),
                    reserved: 0,
                };
                let mut ticket = 0u32;
                assert_eq!(XDspSubmitCommand(stream, &cmd, &mut ticket), S_OK);
                assert_eq!(ticket, expected_ticket);
                // SAFETY: `status_ptr` belongs to the live stream until deactivation.
                let status = unsafe { &*status_ptr };
                assert_eq!(
                    (
                        status.submitted.load(Ordering::Acquire),
                        status.completed.load(Ordering::Acquire),
                        status.result,
                    ),
                    (expected_ticket, expected_ticket, S_OK)
                );
                for (i, &sample) in output.iter().enumerate() {
                    let n = (BLOCK_SIZE + i) as f32;
                    let gain = 0.25 + 0.5 * (i as f32 / BLOCK_SIZE as f32);
                    let expected = 2.0
                        * (2.0 * std::f32::consts::PI * 4.0 * n / FFT_SIZE as f32).cos()
                        * IFFT_SCALE
                        * gain;
                    assert!(
                        (sample - expected).abs() < 1e-5,
                        "sample {i}: {sample} vs {expected}"
                    );
                }
            };

        let (a, status_a) = activate(dsp);
        let (b, status_b) = activate(dsp);
        submit_and_verify(a, status_a, 1);
        submit_and_verify(b, status_b, 1);

        assert_eq!(XDspDeactivate(a), S_OK);
        assert_eq!(XDspDeactivate(a), E_INVALIDARG);

        submit_and_verify(b, status_b, 2);

        let (c, status_c) = activate(dsp);
        assert_ne!(c as usize, a as usize, "replacement reused retired stream address");
        let mut extra_status = std::ptr::null();
        let mut extra_stream = std::ptr::null_mut();
        assert_eq!(
            XDspActivate(dsp, &desc, &mut extra_status, &mut extra_stream),
            E_OUTOFMEMORY
        );

        submit_and_verify(c, status_c, 1);
        submit_and_verify(b, status_b, 3);

        assert_eq!(XDspDeactivate(c), S_OK);
        assert_eq!(XDspDeactivate(b), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn stale_handle_cannot_deactivate_its_replacement() {
        let (dsp, streams) = connect_and_activate(2);
        let (a, b) = (streams[0], streams[1]);

        assert_eq!(XDspDeactivate(a), S_OK);
        let c = activate_one(dsp);
        assert_ne!(c as usize, a as usize, "a deactivated stream's address was reused");

        assert_eq!(XDspDeactivate(a), E_INVALIDARG);
        assert_eq!(XDspDeactivate(a), E_INVALIDARG);

        assert_eq!(XDspDeactivate(c), S_OK);
        assert_eq!(XDspDeactivate(b), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn deactivated_handle_addresses_are_never_reused() {
        let mut dsp_mem = vec![0u8; 0x1_0000];
        let mut dsp = std::ptr::null_mut();
        assert_eq!(
            XDspConnectWithMaximumStreamLimit(
                dsp_mem.as_mut_ptr().cast(),
                dsp_mem.len() as u32,
                1,
                2,
                2,
                &mut dsp,
            ),
            S_OK
        );
        let mut seen: Vec<usize> = Vec::new();
        for _ in 0..32 {
            let stream = activate_one(dsp);
            let address = stream as usize;
            assert!(!seen.contains(&address), "address {address:#x} was reused");
            seen.push(address);
            assert_eq!(XDspDeactivate(stream), S_OK);
        }
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn concurrent_deactivate_of_one_stream_retires_it_exactly_once() {
        const CALLERS: usize = 2;
        let (dsp, streams) = connect_and_activate(1);
        let stream = streams[0];

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(CALLERS));
        let handles: Vec<_> = (0..CALLERS)
            .map(|_| {
                let barrier = std::sync::Arc::clone(&barrier);
                let address = stream as usize;
                std::thread::spawn(move || {
                    barrier.wait();
                    XDspDeactivate(address as *mut StreamHandle)
                })
            })
            .collect();
        let results: Vec<HRESULT> = handles.into_iter().map(|h| h.join().unwrap()).collect();

        let ok = results.iter().filter(|&&hr| hr == S_OK).count();
        let invalid = results.iter().filter(|&&hr| hr == E_INVALIDARG).count();
        assert_eq!(
            (ok, invalid),
            (1, CALLERS - 1),
            "exactly one caller may retire the stream, got {results:?}"
        );

        let fresh = activate_one(dsp);
        assert_eq!(XDspDeactivate(fresh), S_OK);
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn disconnect_retires_active_streams() {
        let (dsp, _streams) = connect_and_activate(2);
        assert_eq!(XDspDisconnect(dsp), S_OK);
    }

    #[test]
    fn churn_keeps_active_limit_with_small_handle_retention() {
        const CONV_CYCLES: u32 = 2_000;
        const HIGH_CHURN_CYCLES: u32 = 100_000;
        const MAX_STREAMS: u32 = 4;
        let (dsp, streams) = connect_and_activate(MAX_STREAMS);
        let dsp_key = dsp as usize;
        for stream in streams {
            assert_eq!(XDspDeactivate(stream), S_OK);
        }

        let mut ir = vec![0.0f32; FFT_SIZE];
        ir[0] = 1.0;
        let conv_desc = make_desc(CONVOLUTION, BLOCK_SIZE as u32, 1, &ir);
        let mut status_ptr = std::ptr::null();
        let mut stream = std::ptr::null_mut();
        assert_eq!(
            XDspActivate(dsp, &conv_desc, &mut status_ptr, &mut stream),
            S_OK
        );
        assert_eq!(XDspDeactivate(stream), S_OK);
        for _ in 1..CONV_CYCLES {
            let mut status_ptr = std::ptr::null();
            let mut stream = std::ptr::null_mut();
            assert_eq!(
                XDspActivate(dsp, &conv_desc, &mut status_ptr, &mut stream),
                S_OK
            );
            assert_eq!(XDspDeactivate(stream), S_OK);
        }

        let non_conv_desc = make_desc(NOT_FOR_CONVOLUTION, BLOCK_SIZE as u32, 1, &[]);
        for _ in 0..HIGH_CHURN_CYCLES {
            let mut status_ptr = std::ptr::null();
            let mut stream = std::ptr::null_mut();
            assert_eq!(
                XDspActivate(dsp, &non_conv_desc, &mut status_ptr, &mut stream),
                S_OK
            );
            assert_eq!(XDspDeactivate(stream), S_OK);
        }

        let expected_handles = (CONV_CYCLES + HIGH_CHURN_CYCLES + MAX_STREAMS) as usize;
        let (reserved, handle_capacity, live_for_owner, active, live_flags, retained_streams) = {
            // SAFETY: the connection remains alive until the final disconnect.
            let dsp_ref = unsafe { &*dsp };
            let handles = dsp_ref.handles.lock().unwrap_or_else(|e| e.into_inner());
            let registry = LIVE.lock().unwrap_or_else(|e| e.into_inner());
            let live_for_owner = registry
                .active
                .values()
                .filter(|&&owner| owner == dsp_key)
                .count();
            let live_flags = handles
                .iter()
                .filter(|handle| handle.live.load(Ordering::Acquire))
                .count();
            let retained_streams = handles
                .iter()
                .filter(|handle| {
                    handle
                        .stream
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .is_some()
                })
                .count();
            (
                handles.len(),
                handles.capacity(),
                live_for_owner,
                dsp_ref.active.load(Ordering::Acquire),
                live_flags,
                retained_streams,
            )
        };
        assert_eq!(live_for_owner, 0, "no handle may remain in the live registry");
        assert_eq!(active, 0, "the per-connection active count returns to zero");
        assert_eq!(live_flags, 0, "all retired handle shells are marked dead");
        assert_eq!(retained_streams, 0, "stream/status/convolution allocations are freed");
        assert_eq!(reserved, expected_handles);
        assert!(handle_capacity >= reserved);
        assert!(handle_capacity <= reserved * 2, "Vec capacity grew unexpectedly");

        const HANDLE_STRUCT_BUDGET: usize = 32;
        const ALLOCATOR_OVERHEAD_ESTIMATE: usize = 16;
        let shell_bytes = std::mem::size_of::<StreamHandle>();
        assert!(
            shell_bytes <= HANDLE_STRUCT_BUDGET,
            "handle shell grew: {shell_bytes} B"
        );
        let per_handle_bytes = shell_bytes + ALLOCATOR_OVERHEAD_ESTIMATE;
        let retained_bytes =
            reserved * per_handle_bytes + handle_capacity * std::mem::size_of::<usize>();
        let budget = reserved * (HANDLE_STRUCT_BUDGET + ALLOCATOR_OVERHEAD_ESTIMATE)
            + handle_capacity * std::mem::size_of::<usize>();
        eprintln!(
            "dsp churn: {reserved} handles retain ~{retained_bytes} B (budget {budget} B)"
        );
        assert!(
            retained_bytes <= budget,
            "retained handle footprint {retained_bytes} B exceeds budget {budget} B"
        );

        let mut held = Vec::new();
        for _ in 0..MAX_STREAMS {
            let mut held_status = std::ptr::null();
            let mut held_stream = std::ptr::null_mut();
            assert_eq!(
                XDspActivate(dsp, &conv_desc, &mut held_status, &mut held_stream),
                S_OK
            );
            held.push(held_stream);
        }
        assert_eq!(
            XDspActivate(dsp, &conv_desc, &mut status_ptr, &mut stream),
            E_OUTOFMEMORY
        );
        for held_stream in held {
            assert_eq!(XDspDeactivate(held_stream), S_OK);
        }
        assert_eq!(XDspDisconnect(dsp), S_OK);

        let remaining = LIVE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active
            .values()
            .filter(|&&owner| owner == dsp_key)
            .count();
        assert_eq!(remaining, 0, "XDspDisconnect must release all live handles");
    }
}
