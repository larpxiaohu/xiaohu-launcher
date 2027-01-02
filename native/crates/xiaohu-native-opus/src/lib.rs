//! The reference Opus decoder (libopus 1.5.2, Xiph.Org, BSD-3-Clause), built from its source folder by `build.rs`,
//! behind a small safe type with the calls `xiaohu_native_hle`'s audio decoder makes: made for a rate and a channel count,
//! a packet decoded into interleaved 32-bit floats, its state reset.

use std::ffi::{c_int, c_uchar, c_void};
#[cfg(target_arch = "x86_64")]
use std::sync::OnceLock;

#[allow(non_camel_case_types)]
type opus_int32 = i32;

unsafe extern "C" {
    fn opus_decoder_create(fs: opus_int32, channels: c_int, error: *mut c_int) -> *mut c_void;
    fn opus_decode_float(
        st: *mut c_void,
        data: *const c_uchar,
        len: opus_int32,
        pcm: *mut f32,
        frame_size: c_int,
        decode_fec: c_int,
    ) -> c_int;
    fn opus_decoder_ctl(st: *mut c_void, request: c_int, ...) -> c_int;
    fn opus_decoder_destroy(st: *mut c_void);
    fn opus_decoder_get_size(channels: c_int) -> c_int;
}

// Ours (`src/choose.c` with plain flags, `src/inverse.c` with AVX2+FMA).
#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    fn xiaohu_mdct_prepare() -> *const c_void;
    fn xiaohu_mdct_use(table: *const c_void);
    #[cfg(test)]
    fn xiaohu_mdct_try(ours: c_int, bands: *mut f32, out: *mut f32, shift: c_int, stride: c_int);
}

/// The library's table pointer if the processor has AVX2+FMA and the library's tables match `src/inverse.c`; null otherwise.
#[cfg(target_arch = "x86_64")]
fn by_eights_table() -> *const c_void {
    static TABLE: OnceLock<usize> = OnceLock::new();
    // SAFETY: once, only on an AVX2+FMA processor, and nobody uses what it fills before it returns non-null.
    *TABLE.get_or_init(|| {
        if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") {
            unsafe { xiaohu_mdct_prepare() as usize }
        } else {
            0
        }
    }) as *const c_void
}

/// Whether every decoder does its inverse transform eight numbers at a time from now on (AVX2 and FMA), and not one by one as the library does. The samples are
/// the same but for the last bits of a float. The answer: whether it does.
///
/// # Safety
/// Nothing decodes while this runs.
pub unsafe fn transform_by_eights(on: bool) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        if !on {
            // SAFETY: by contract; enters only `src/choose.c` (plain flags), never `src/inverse.c`.
            unsafe { xiaohu_mdct_use(std::ptr::null()) };
            return false;
        }
        let table = by_eights_table();
        // SAFETY: by contract.
        unsafe { xiaohu_mdct_use(table) };
        !table.is_null()
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = on;
        false
    }
}

/// `OPUS_RESET_STATE`.
const RESET_STATE: c_int = 4028;

/// A libopus error code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(pub i32);

/// One stream's decoder.
pub struct Decoder {
    st: *mut c_void,
    channels: usize,
    /// The bytes of its one block (`opus_decoder_get_size`).
    size: usize,
}

// SAFETY: a libopus decoder has no thread affinity; it is used by one thread at a time (`&mut self`).
unsafe impl Send for Decoder {}

impl Decoder {
    /// A decoder of `channels` (1 or 2) at `rate` (8, 12, 16, 24 or 48 kHz).
    pub fn new(rate: u32, channels: usize) -> Result<Decoder, Error> {
        let mut error = 0;
        // SAFETY: plain arguments and a place for the error.
        let st = unsafe { opus_decoder_create(rate as opus_int32, channels as c_int, &mut error) };
        if st.is_null() || error != 0 {
            if !st.is_null() {
                // SAFETY: the decoder just made.
                unsafe { opus_decoder_destroy(st) };
            }
            return Err(Error(error));
        }
        // SAFETY: a number of channels the library has just taken.
        let size = unsafe { opus_decoder_get_size(channels as c_int) }.max(0) as usize;
        Ok(Decoder { st, channels, size })
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Decodes `packet` into `pcm` (interleaved, room for `max_frames` frames of every channel): the frames
    /// decoded per channel.
    pub fn decode(&mut self, packet: &[u8], max_frames: usize, pcm: &mut [f32]) -> Result<usize, Error> {
        let frames = max_frames.min(pcm.len() / self.channels.max(1));
        // SAFETY: a live decoder; the packet and the output hold what is passed.
        let n = unsafe {
            opus_decode_float(self.st, packet.as_ptr(), packet.len() as opus_int32, pcm.as_mut_ptr(), frames as c_int, 0)
        };
        if n < 0 { Err(Error(n)) } else { Ok(n as usize) }
    }

    /// Back to the state of a decoder just made.
    pub fn reset_state(&mut self) -> Result<(), Error> {
        // SAFETY: a live decoder and a request without arguments.
        let r = unsafe { opus_decoder_ctl(self.st, RESET_STATE) };
        if r < 0 { Err(Error(r)) } else { Ok(()) }
    }

    /// All of the decoder: what it makes of the packets to come goes by these bytes and the packets, and by nothing else. ("The decoder state is always
    /// continuous in memory and only a shallow copy is sufficient to copy it", `opus.h`.)
    pub fn state(&self) -> &[u8] {
        // SAFETY: a live decoder is one block of this size, and all of it was written when it was made (`opus_decoder_init` clears the whole first).
        unsafe { std::slice::from_raw_parts(self.st.cast(), self.size) }
    }

    /// Becomes the decoder whose [`state`](Decoder::state) this was, with its rate: from here on it makes of every packet what that one would have.
    /// `false`, and nothing done, if that one had another number of channels.
    pub fn go_on_from(&mut self, state: &[u8]) -> bool {
        let fits = state.len() == self.size;
        if fits {
            // SAFETY: as long as this decoder's own block, and the block of a decoder of the same library: beside numbers it has only addresses of
            // the library's constant tables, which are the same for all.
            unsafe { self.st.cast::<u8>().copy_from_nonoverlapping(state.as_ptr(), state.len()) };
        }
        fits
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: the decoder this owns.
        unsafe { opus_decoder_destroy(self.st) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `OPUS_BAD_ARG`, `OPUS_BUFFER_TOO_SMALL`, `OPUS_INVALID_PACKET`.
    const BAD_ARG: Error = Error(-1);
    const BUFFER_TOO_SMALL: Error = Error(-2);
    const INVALID_PACKET: Error = Error(-4);

    /// Packets nobody encoded: the first byte says what they are (20 ms of CELT in stereo, mostly), the rest is dice. The decoder takes any bytes for a
    /// packet, and these go through more of it than tones do.
    fn any_packets(count: usize) -> Vec<Vec<u8>> {
        let mut dice = 0x2545_F491_4F6C_DD1Du64;
        let mut one = |n: usize| {
            // (10 ms of CELT, 20 ms of both layers, 20 ms of SILK: one each in sixteen.)
            let first = match n % 16 {
                5 => 0xF4,
                9 => 0x7C,
                13 => 0x4C,
                _ => 0xFC,
            };
            let mut packet = vec![first];
            for _ in 0..30 + n * 37 % 300 {
                dice = dice.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                packet.push((dice >> 56) as u8);
            }
            packet
        };
        (0..count).map(&mut one).collect()
    }

    /// The samples' bits and what the decoder answered, in one number.
    fn digest(of: &mut u64, answer: Result<usize, Error>, pcm: &[f32]) {
        let mut byte = |b: u8| *of = (*of ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01B3);
        let answer = answer.map_or_else(|e| i64::from(e.0), |frames| frames as i64);
        answer.to_le_bytes().into_iter().for_each(&mut byte);
        pcm.iter().flat_map(|sample| sample.to_bits().to_le_bytes()).for_each(&mut byte);
    }

    /// What the library is built for must not be heard: it makes these samples to the last bit, built for SSE2 (as it is) or for AVX2
    /// (`XIAOHU_NATIVE_OPUS_FOR_AVX2=1` when it is built, `build.rs`). `-- --nocapture` says the number.
    #[test]
    fn the_samples_are_the_same_to_the_bit_whatever_the_library_is_built_for() {
        /// (`None` until a build has said it.)
        const AS_BUILT_FOR_SSE2: Option<u64> = None;
        let mut all = 0xCBF2_9CE4_8422_2325;
        for channels in [2, 1] {
            let mut d = Decoder::new(48_000, channels).unwrap();
            let mut pcm = vec![0.0f32; 960 * channels];
            for packet in any_packets(160) {
                pcm.fill(0.0);
                let answer = d.decode(&packet, 960, &mut pcm);
                digest(&mut all, answer, &pcm);
            }
        }
        println!("libopus: the samples of the packets nobody encoded: {all:#018x}");
        if let Some(known) = AS_BUILT_FOR_SSE2 {
            assert_eq!(all, known, "this build of libopus makes other samples than the one for SSE2: {all:#018x}");
        }
    }

    #[test]
    fn a_decoder_goes_on_from_another_ones_state() {
        let packets = any_packets(48);
        let new = || Decoder::new(48_000, 2).unwrap();
        let (mut first, mut second, mut alone) = (new(), new(), new());
        let (mut a, mut b) = (vec![0.0f32; 1920], vec![0.0f32; 1920]);
        // The second one had other packets before: nothing of that is left.
        for packet in packets[40..].iter().rev() {
            let _ = second.decode(packet, 960, &mut b);
        }
        for (n, packet) in packets.iter().enumerate() {
            let made = first.decode(packet, 960, &mut a);
            a.fill(0.0);
            assert_eq!((alone.decode(packet, 960, &mut a), n), (made, n));
            if n >= 20 {
                b.fill(0.0);
                assert_eq!((second.decode(packet, 960, &mut b), n), (made, n));
                assert!(a == b, "packet {n}");
            }
            if n == 19 {
                assert!(second.go_on_from(first.state()));
            }
            // (Two that had the same packets are the same block of bytes.)
            assert!(first.state() == alone.state() && (n < 19 || first.state() == second.state()), "packet {n}");
        }
        // One of another number of channels is another size, and is left as it is.
        let mut mono = Decoder::new(48_000, 1).unwrap();
        let before = mono.state().to_vec();
        assert!(!mono.go_on_from(first.state()) && mono.state() == before.as_slice() && mono.state().len() < first.state().len());
        assert!(!first.go_on_from(&[]) && first.state() == alone.state());
    }

    #[test]
    fn decoders_are_made_for_opus_rates_and_one_or_two_channels() {
        for rate in [8_000, 12_000, 16_000, 24_000, 48_000] {
            for channels in [1, 2] {
                assert_eq!(
                    Decoder::new(rate, channels).map(|d| d.channels()),
                    Ok(channels)
                );
            }
        }
        for (rate, channels) in [(44_100, 2), (0, 1), (48_000, 0), (48_000, 3)] {
            assert_eq!(
                Decoder::new(rate, channels).err(),
                Some(BAD_ARG),
                "{rate} Hz, {channels}"
            );
        }
    }

    #[test]
    fn packets_decode_to_their_frames_or_an_error() {
        // A table-of-contents byte alone: one empty 20 ms CELT fullband stereo frame, which is silence.
        let silence = [0xfc];
        for (rate, frames) in [(48_000, 960), (16_000, 320)] {
            let mut d = Decoder::new(rate, 2).unwrap();
            let mut pcm = vec![1.0f32; 2 * 960 + 2];
            assert_eq!(d.decode(&silence, 960, &mut pcm), Ok(frames));
            assert!(pcm[..2 * frames].iter().all(|&s| s == 0.0));
            // No more than the frames decoded is written.
            assert!(pcm[2 * frames..].iter().all(|&s| s == 1.0));
            // Room for fewer frames than the packet holds, by the count or by the output's length.
            assert_eq!(
                d.decode(&silence, frames - 1, &mut pcm),
                Err(BUFFER_TOO_SMALL)
            );
            assert_eq!(
                d.decode(&silence, 960, &mut pcm[..2 * frames - 1]),
                Err(BUFFER_TOO_SMALL)
            );
            assert_eq!(d.decode(&silence, 960, &mut []), Err(BAD_ARG));
            // Code 3 (a frame count follows) without its count, then with a count of zero.
            assert_eq!(d.decode(&[0xff], 960, &mut pcm), Err(INVALID_PACKET));
            assert_eq!(d.decode(&[0xff, 0x00], 960, &mut pcm), Err(INVALID_PACKET));
            assert_eq!(d.reset_state(), Ok(()));
            pcm.fill(1.0);
            assert_eq!(d.decode(&silence, 960, &mut pcm), Ok(frames));
            assert!(pcm[..2 * frames].iter().all(|&s| s == 0.0));
        }
    }

    /// All lengths the decoder uses: whole pieces of 20, 10, 5 and 2.5 ms, and short ones two, four and eight at a time.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn the_transform_by_eights_gives_the_librarys_samples() {
        if !(is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma")) {
            return;
        }
        assert!(!by_eights_table().is_null(), "the library's tables are others than src/inverse.c expects");
        let mut dice = 7u32;
        let mut number = || {
            dice = dice.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (dice >> 8) as f32 / (1 << 23) as f32 - 1.0
        };
        for (shift, stride) in [(0, 1), (1, 1), (2, 1), (3, 1), (3, 2), (3, 4), (3, 8)] {
            let samples = 960usize >> shift;
            let bands: Vec<f32> = (0..samples * stride as usize).map(|_| number()).collect();
            // (What the piece before left at the beginning goes into the seam. The last ten must stay as they are.)
            let before: Vec<f32> = (0..samples + 60 + 10).map(|_| number()).collect();
            let [library, ours] = [0, 1].map(|ours| {
                let (mut bands, mut out) = (bands.clone(), before.clone());
                // SAFETY: as long as the transform needs them, and it is prepared.
                unsafe { xiaohu_mdct_try(ours, bands.as_mut_ptr(), out.as_mut_ptr(), shift, stride) };
                out
            });
            let largest = library.iter().fold(0.0f32, |most, n| most.max(n.abs()));
            let apart = library.iter().zip(&ours).fold(0.0f32, |most, (a, b)| most.max((a - b).abs()));
            assert!(largest > 1.0 && apart < largest * 5e-6, "shift {shift}, {stride} at a time: {apart} of {largest}");
            assert_eq!(ours[samples + 60..], before[samples + 60..], "shift {shift}: it wrote past its end");
        }
    }
}
