//! BCPack: lossless packing of BC1-BC7 block streams, as the console's
//! DirectStorage hardware unpacks them. Decode only, BC1 through BC7.
//!
//! A packed stream has no header. It is 12, 15 or 16 interleaved rANS *lanes*;
//! each lane is a run of fragments (header byte, length, payload) coded with
//! one of 128 static models, and a fixed schedule decides which lane takes
//! the next input byte. The lanes' symbols form one record per block: two
//! back references (to one of the last 256 blocks, or to a per-format
//! dictionary that stands in for blocks -1 to -255) and the residuals of the
//! endpoints and indices against them. The models, the index rank tables,
//! the BC7 control codes and the dictionaries are constants of the format,
//! kept in `../bcpack-tables.bin` ([`Tables::builtin`]); BC2 constants are in
//! `bc2_tables.rs`. See `docs/bcpack.md` for provenance and checks.

use std::fmt;

#[path = "bc2_tables.rs"]
mod bc2_tables;

#[cfg(target_arch = "x86_64")]
#[path = "avx2.rs"]
mod avx2;

#[cfg(all(test, target_arch = "x86_64"))]
thread_local! {
    /// Per-thread override for unit tests: `0` = default runtime check,
    /// `1` = force scalar rounds, `2` = force AVX2 rounds when supported.
    static AVX2_OVERRIDE: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// Returns whether the 16-lane AVX2 + POPCNT rANS fast path is active.
/// Automatically enabled on supported x86_64 CPUs unless opted out via
/// `XIAOHU_BCPACK_SCALAR=1` or `VICTORY_BCPACK_SCALAR=1`.
#[inline]
fn avx2_enabled() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        #[cfg(test)]
        match AVX2_OVERRIDE.get() {
            1 => return false,
            2 => return avx2::usable(),
            _ => {}
        }
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| {
            let force_scalar = std::env::var("XIAOHU_BCPACK_SCALAR")
                .or_else(|_| std::env::var("VICTORY_BCPACK_SCALAR"))
                .ok()
                .is_some_and(|v| v.trim() == "1");
            !force_scalar && avx2::usable()
        })
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

/// Reports whether the 16-lane AVX2 rANS payload decoder is active on this host.
pub fn vector_lanes() -> bool {
    avx2_enabled()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Error(pub &'static str);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BCPack: {}", self.0)
    }
}

impl std::error::Error for Error {}

const MODELS: usize = 128;
const BUCKETS: usize = 9;
const HISTORY: usize = 256;
const DICTIONARY: usize = 255;
/// Blocks decoded per L1-resident strip.
const STRIP: usize = 256;
/// rANS: decode while the state is above this, read while below.
const LOW: u32 = 1 << 24;
/// Input bytes per schedule round.
const ROUND_BYTES: usize = 8;
/// Sentinel for an absent byte in `Lane::latch` and `Lane::out`.
const NONE: i16 = -1;

/// Bytes of the table file (see [`Tables::parse`]).
pub const TABLES_SIZE: usize = MODELS * BUCKETS * 2
    + 256
    + 64
    + 256
    + 64
    + 64
    + 512 * 2
    + DICTIONARY * (6 + 16 + 8 + 32 + 2 + 16 + 4 + 32 + 25 + 33 + 50 + 66);

/// Spreads 4 bits into even bit positions (0, 2, 4, 6).
const SPREAD4: [u8; 16] = {
    let mut t = [0u8; 16];
    let mut v = 0usize;
    while v < 16 {
        let mut out = 0u8;
        let mut k = 0;
        while k < 4 {
            out |= (((v >> k) & 1) as u8) << (2 * k);
            k += 1;
        }
        t[v] = out;
        v += 1;
    }
    t
};

/// Spreads 8 bits into even bit positions (0, 2, ..., 14).
const SPREAD8: [u16; 256] = {
    let mut t = [0u16; 256];
    let mut v = 0usize;
    while v < 256 {
        let lo = SPREAD4[v & 15] as u16;
        let hi = SPREAD4[v >> 4] as u16;
        t[v] = lo | (hi << 8);
        v += 1;
    }
    t
};

/// For each byte, its `[even, odd]` bit-deinterleaved 4-bit zigzag-decoded residuals (`-8..=7`).
const NIBBLES: [[i8; 2]; 256] = {
    let mut t = [[0i8; 2]; 256];
    let mut b = 0usize;
    while b < 256 {
        let mut even = 0u8;
        let mut odd = 0u8;
        let mut k = 0;
        while k < 4 {
            even |= (((b >> (2 * k)) & 1) as u8) << k;
            odd |= (((b >> (2 * k + 1)) & 1) as u8) << k;
            k += 1;
        }
        let ze = ((even >> 1) as i8) ^ -((even & 1) as i8);
        let zo = ((odd >> 1) as i8) ^ -((odd & 1) as i8);
        t[b] = [ze, zo];
        b += 1;
    }
    t
};

/// SWAR masks for 16 packed 3-bit lanes in bits `0..48` of a `u64`.
const M3_LO2: u64 = 0o3333_3333_3333_3333;
const M3_HI1: u64 = 0o4444_4444_4444_4444;
const M3_LSB: u64 = 0o1111_1111_1111_1111;

/// Per-bucket rANS decode metadata (16 bytes, power-of-2 stride).
///
/// Bucket 0 is folded branchlessly into the general formula:
/// - `b == 0`: `eff_start = 1`, `eff_freq = freq[0] - 1`, `base_sym = 0`, `recip = 0`.
///   Even when `slot == 0`, `offset = slot.wrapping_sub(1) = 0xffff_ffff`,
///   `q = ((offset * 0) >> 32) = 0`, `sym = 0`, `rem = offset = slot.wrapping_sub(1)`.
/// - `b >= 1`: `eff_start = start[b]`, `eff_freq = freq[b]`, `base_sym = 1 << (b - 1)`,
///   `recip = ceil(2^32 / freq[b])`.
#[derive(Clone, Copy, Default)]
#[repr(C)]
struct BucketEntry {
    recip: u64,
    eff_start: u16,
    eff_freq: u16,
    /// `start[b + 1] - 1`, or `65535` for the last used bucket and unused tail.
    last_slot: u16,
    base_sym: u8,
    _pad: u8,
}

/// Cache-packed per-model rANS lookup table (512 bytes, cache-line aligned).
///
/// `buckets` has 16 entries (9 used + 7 sentinel tail) so `(b & 15)` eliminates
/// bounds checks and aligns the whole struct to 512 bytes.
#[derive(Clone, Copy)]
#[repr(C, align(64))]
struct ModelTable {
    buckets: [BucketEntry; 16],
    /// Bucket index of the first slot of each 256-slot window.
    window: [u8; 256],
}

impl Default for ModelTable {
    fn default() -> Self {
        Self {
            buckets: [BucketEntry::default(); 16],
            window: [0; 256],
        }
    }
}

/// Precomputed BC7 control-word metadata (avoids per-block mode/rotation/anchor work).
#[derive(Clone, Copy, Default)]
struct Ctrl7Meta {
    ctrl: u16,
    header_bits: u16,
    anchor_mask: u16,
    header_len: u8,
    mode: u8,
    subsets: u8,
    columns: u8,
    has_pbits: bool,
    idx_bits: [u8; 2],
    prec: [u8; 4],
    order: [u8; 4],
}

/// Packed history/dictionary entries for plain formats.
#[derive(Clone, Copy, Default)]
struct Bc1Entry {
    ep: [u8; 6],
    /// 16 2-bit indices packed in bits `0..32` (`2 * p`).
    ix: u32,
}

#[derive(Clone, Copy, Default)]
struct Bc3Entry {
    ep: [u8; 8],
    /// 16 3-bit alpha indices packed in bits `0..48` (`3 * p`).
    ix_a: u64,
    /// 16 2-bit colour indices packed in bits `0..32` (`2 * p`).
    ix_c: u32,
}

#[derive(Clone, Copy, Default)]
struct Bc4Entry {
    ep: [u8; 2],
    /// 16 3-bit indices packed in bits `0..48` (`3 * p`).
    ix: u64,
}

#[derive(Clone, Copy, Default)]
struct Bc5Entry {
    ep: [u8; 4],
    /// 16 3-bit red indices packed in bits `0..48` (`3 * p`).
    ix0: u64,
    /// 16 3-bit green indices packed in bits `0..48` (`3 * p`).
    ix1: u64,
}

#[derive(Clone, Copy, Default)]
struct Bc6Ep {
    /// Endpoint 0 R G B, then endpoints 1-3, left-aligned and biased.
    e: [[u16; 3]; 4],
}

#[derive(Clone, Copy, Default)]
struct Bc6Ix {
    mode: u8,
    ix: [i16; 16],
}

#[derive(Clone, Copy, Default)]
struct Bc7Ep {
    ctrl: u16,
    /// Per subset: R0 R1 G0 G1 B0 B1 A0 A1, left-aligned.
    rows: [[u16; 8]; 3],
}

#[derive(Clone, Copy, Default)]
struct Bc7Ix {
    bits: [u8; 2],
    ix: [[i16; 16]; 2],
}

/// Allocates a boxed fixed-size array directly on the heap without placing `[T; N]` on the stack.
fn alloc_boxed_array<T: Default, const N: usize>() -> Box<[T; N]> {
    let mut v = Vec::with_capacity(N);
    v.resize_with(N, T::default);
    match v.into_boxed_slice().try_into() {
        Ok(boxed) => boxed,
        Err(_) => unreachable!(),
    }
}

/// The format's constant tables.
pub struct Tables {
    models: Box<[ModelTable; MODELS]>,
    /// Pre-positioned 2x2 quad masks (`bits 0..4` and `bits 8..12`) for BC1/BC3c.
    rank1_quad: [u16; 256],
    /// Pre-packed 2x3-bit pair masks (`bits 0..6`) for BC3a/BC4/BC5.
    rank3a_pair: [u8; 64],
    rank3c_quad: [u16; 256],
    rank4_pair: [u8; 64],
    rank5_pair: [u8; 64],
    ctrl7_meta: Box<[Ctrl7Meta; 512]>,
    bc1: Vec<Bc1Entry>,
    bc3: Vec<Bc3Entry>,
    bc4: Vec<Bc4Entry>,
    bc5: Vec<Bc5Entry>,
    bc6: Vec<(Bc6Ep, Bc6Ix)>,
    bc7: Vec<(Bc7Ep, Bc7Ix)>,
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn bytes<const N: usize>(&mut self) -> [u8; N] {
        let (head, rest) = self.0.split_at(N);
        self.0 = rest;
        head.try_into().unwrap_or([0; N])
    }
    fn u8(&mut self) -> u8 {
        self.bytes::<1>()[0]
    }
    fn u16(&mut self) -> u16 {
        u16::from_le_bytes(self.bytes())
    }
}

#[inline]
fn pack_quad_table(rank: &[u8; 256]) -> [u16; 256] {
    let mut out = [0u16; 256];
    for i in 0..256 {
        let v = rank[i];
        out[i] = u16::from(v & 0x0f) | (u16::from(v & 0xf0) << 4);
    }
    out
}

#[inline]
fn pack_pair_table(rank: &[u8; 64]) -> [u8; 64] {
    let mut out = [0u8; 64];
    for i in 0..64 {
        let v = rank[i];
        out[i] = (v & 7) | ((v >> 4 & 7) << 3);
    }
    out
}

#[inline]
fn pack_ix2(ix: &[u8]) -> u32 {
    let mut out = 0u32;
    for (p, &v) in ix.iter().take(16).enumerate() {
        out |= u32::from(v & 3) << (2 * p);
    }
    out
}

#[inline]
fn pack_ix3(ix: &[u8]) -> u64 {
    let mut out = 0u64;
    for (p, &v) in ix.iter().take(16).enumerate() {
        out |= u64::from(v & 7) << (3 * p);
    }
    out
}

fn build_ctrl7_meta(ctrl: u16) -> Ctrl7Meta {
    if ctrl == 0 {
        return Ctrl7Meta::default();
    }
    let mode = ctrl & 7;
    let subsets = (ctrl & 0xff) >> 6;
    let part = usize::from((ctrl >> 8) & 63);
    let rot = rotation(ctrl);
    let prec = bc7_precision(ctrl);
    let columns = if prec[3] > 0 { 8 } else { 6 };
    let mut order = [0u8, 1, 2, 3];
    if rot != 0 {
        order.swap(3, rot - 1);
    }
    let anchor_mask = match subsets {
        2 => 1u16 | (1u16 << ANCHOR2[part]),
        3 => 1u16 | (1u16 << ANCHOR3A[part]) | (1u16 << ANCHOR3B[part]),
        _ => 1u16,
    };
    let mut header_bits = 1u16 << mode;
    let mut header_len = (mode + 1) as u8;
    match mode {
        0 => {
            header_bits |= ((part as u16) & 0xf) << header_len;
            header_len += 4;
        }
        1 | 2 | 3 | 7 => {
            header_bits |= ((part as u16) & 0x3f) << header_len;
            header_len += 6;
        }
        4 => {
            header_bits |= ((rot as u16) & 3) << header_len;
            header_len += 2;
            header_bits |= ((ctrl >> 5) & 1) << header_len;
            header_len += 1;
        }
        5 => {
            header_bits |= ((rot as u16) & 3) << header_len;
            header_len += 2;
        }
        _ => {}
    }
    Ctrl7Meta {
        ctrl,
        header_bits,
        anchor_mask,
        header_len,
        mode: mode as u8,
        subsets: subsets as u8,
        columns,
        has_pbits: pbits(mode),
        idx_bits: BC7_INDEX[usize::from(mode)],
        prec,
        order,
    }
}

impl Tables {
    /// The tables VIctory ships with.
    pub fn builtin() -> Result<Tables, Error> {
        Tables::parse(include_bytes!("../bcpack-tables.bin"))
    }

    /// Reads the table file: 128 x 9 u16 model frequencies (per bucket, the
    /// frequency of each of its symbols), the rank tables (BC1 256 B, BC3
    /// alpha 64 B and colour 256 B, BC4 64 B, BC5 64 B), 512 u16 BC7 control
    /// words, then 255 dictionary entries per format in format order: BC1
    /// 6 + 16 B, BC3 8 + 32 B, BC4 2 + 16 B, BC5 4 + 32 B, BC6H (u8 mode,
    /// 12 u16, u8 mode, 16 i16), BC7 (u16 control, 24 u16, 2 u8, 2 B,
    /// 16 + 15 i16). Little-endian, no padding. Every model must tile 65536.
    pub fn parse(bytes: &[u8]) -> Result<Tables, Error> {
        if bytes.len() != TABLES_SIZE {
            return Err(Error("table file has the wrong size"));
        }
        let mut r = Reader(bytes);
        let mut models = alloc_boxed_array::<ModelTable, MODELS>();

        for m in 0..MODELS {
            let mut f = [0u32; BUCKETS];
            for v in &mut f {
                *v = u32::from(r.u16());
            }
            // Model 16 g + shape has g + 2 buckets; bucket b > 0 holds 2^(b-1) symbols.
            let used = m / 16 + 2;
            let mut st = [0u32; BUCKETS + 1];
            let mut rec = [0u64; BUCKETS];
            let mut at = 0u32;
            for b in 0..used {
                if f[b] == 0 {
                    return Err(Error("a model has an empty bucket"));
                }
                st[b] = at;
                rec[b] = (1u64 << 32).div_ceil(u64::from(f[b]));
                at += f[b] << b.saturating_sub(1);
            }
            if at != 1 << 16 {
                return Err(Error("a model does not tile 65536"));
            }
            st[used..].fill(1 << 16);

            let mt = &mut models[m];
            // Bucket 0: branchless fold (`eff_start = 1`, `eff_freq = f[0] - 1`, `recip = 0`).
            mt.buckets[0] = BucketEntry {
                recip: 0,
                eff_start: 1,
                eff_freq: (f[0] - 1) as u16,
                last_slot: (st[1] - 1) as u16,
                base_sym: 0,
                _pad: 0,
            };
            for b in 1..used {
                mt.buckets[b] = BucketEntry {
                    recip: rec[b],
                    eff_start: st[b] as u16,
                    eff_freq: f[b] as u16,
                    last_slot: (st[b + 1] - 1) as u16,
                    base_sym: (1u32 << (b - 1)) as u8,
                    _pad: 0,
                };
            }
            for b in used..16 {
                mt.buckets[b].last_slot = u16::MAX;
            }
            for (window, b) in mt.window.iter_mut().enumerate() {
                let first = (window as u32) << 8;
                *b = st[1..].iter().filter(|&&s| s <= first).count() as u8;
            }
        }

        let rank1_quad = pack_quad_table(&r.bytes());
        let rank3a_pair = pack_pair_table(&r.bytes());
        let rank3c_quad = pack_quad_table(&r.bytes());
        let rank4_pair = pack_pair_table(&r.bytes());
        let rank5_pair = pack_pair_table(&r.bytes());

        let mut ctrl7_meta = alloc_boxed_array::<Ctrl7Meta, 512>();
        for meta in ctrl7_meta.iter_mut() {
            *meta = build_ctrl7_meta(r.u16());
        }

        let mut bc1 = Vec::with_capacity(DICTIONARY);
        for _ in 0..DICTIONARY {
            let ep: [u8; 6] = r.bytes();
            let ix: [u8; 16] = r.bytes();
            bc1.push(Bc1Entry {
                ep,
                ix: pack_ix2(&ix),
            });
        }

        let mut bc3 = Vec::with_capacity(DICTIONARY);
        for _ in 0..DICTIONARY {
            let ep: [u8; 8] = r.bytes();
            let ix: [u8; 32] = r.bytes();
            bc3.push(Bc3Entry {
                ep,
                ix_a: pack_ix3(&ix[..16]),
                ix_c: pack_ix2(&ix[16..]),
            });
        }

        let mut bc4 = Vec::with_capacity(DICTIONARY);
        for _ in 0..DICTIONARY {
            let ep: [u8; 2] = r.bytes();
            let ix: [u8; 16] = r.bytes();
            bc4.push(Bc4Entry {
                ep,
                ix: pack_ix3(&ix),
            });
        }

        let mut bc5 = Vec::with_capacity(DICTIONARY);
        for _ in 0..DICTIONARY {
            let ep: [u8; 4] = r.bytes();
            let ix: [u8; 32] = r.bytes();
            bc5.push(Bc5Entry {
                ep,
                ix0: pack_ix3(&ix[..16]),
                ix1: pack_ix3(&ix[16..]),
            });
        }

        let bc6 = (0..DICTIONARY)
            .map(|_| {
                // The endpoint entry's mode byte plays no part in decoding.
                r.u8();
                let mut ep = Bc6Ep::default();
                for v in ep.e.as_flattened_mut() {
                    *v = r.u16();
                }
                let mut ix = Bc6Ix {
                    mode: r.u8(),
                    ..Default::default()
                };
                for v in &mut ix.ix {
                    *v = r.u16() as i16;
                }
                (ep, ix)
            })
            .collect();

        let bc7 = (0..DICTIONARY)
            .map(|_| {
                let mut ep = Bc7Ep {
                    ctrl: r.u16(),
                    ..Default::default()
                };
                for v in ep.rows.as_flattened_mut() {
                    *v = r.u16();
                }
                let mut ix = Bc7Ix {
                    bits: [r.u8(), r.u8()],
                    ..Default::default()
                };
                // Microsoft's decoder takes the word after the widths (the
                // widths again in all entries but the first) as pixel 0's
                // index, so the stored indices land one pixel late and the
                // last spills into set 1, which no entry uses (0 bits).
                for v in ix.ix.as_flattened_mut() {
                    *v = r.u16() as i16;
                }
                (ep, ix)
            })
            .collect();

        Ok(Tables {
            models,
            rank1_quad,
            rank3a_pair,
            rank3c_quad,
            rank4_pair,
            rank5_pair,
            ctrl7_meta,
            bc1,
            bc3,
            bc4,
            bc5,
            bc6,
            bc7,
        })
    }
}

/// Minimum block count to engage 2-stage strip pipelining (8 strips = 2,048 blocks:
/// 16 KiB BC1/BC4, 32 KiB BC2/BC3/BC5/BC6H/BC7). Below this, serial decode is faster.
pub const PIPELINE_MIN_BLOCKS: usize = STRIP * 8;

/// Unpacks `src` (BC number `bc`, 1 through 7) into `dst`, whose length gives
/// the block count. The stream carries no size: zero padding may follow the
/// terminal lane states. Truncation, invalid states and nonzero tails are errors.
/// On error, earlier strips may already have been written to `dst`.
pub fn decode(bc: u8, src: &[u8], dst: &mut [u8], tables: &Tables) -> Result<(), Error> {
    let block = match bc {
        1 | 4 => 8,
        2 | 3 | 5 | 6 | 7 => 16,
        _ => return Err(Error("unsupported BC format")),
    };
    if dst.is_empty() || !dst.len().is_multiple_of(block) {
        return Err(Error("destination is not a whole number of blocks"));
    }
    match bc {
        1 => decode_bc1(src, dst, tables),
        2 => decode_bc2(src, dst, tables),
        3 => decode_bc3(src, dst, tables),
        4 => decode_bc4(src, dst, tables),
        5 => decode_bc5(src, dst, tables),
        6 => decode_bc6(src, dst, tables),
        _ => decode_bc7(src, dst, tables),
    }
}

/// Unpacks `src` using 2-stage strip pipelining (Stage A: rANS lane decode on
/// the calling thread; Stage B: BC1–BC7 block reconstruction on a helper worker)
/// when `dst` holds at least `min_blocks` blocks and `try_dispatch` accepts the
/// Stage B task onto an idle worker thread.
///
/// Output is bit-for-bit identical to [`decode`]. If the texture is smaller than
/// `min_blocks` or `try_dispatch` declines (e.g., all workers are busy on other
/// requests), falls back seamlessly to serial [`decode`] with zero waiting.
pub fn decode_pipelined<F>(
    bc: u8,
    src: &[u8],
    dst: &mut [u8],
    tables: &Tables,
    min_blocks: usize,
    try_dispatch: F,
) -> Result<(), Error>
where
    F: FnOnce(Box<dyn FnOnce() + Send>) -> Result<(), Box<dyn FnOnce() + Send>>,
{
    let block = match bc {
        1 | 4 => 8,
        2 | 3 | 5 | 6 | 7 => 16,
        _ => return Err(Error("unsupported BC format")),
    };
    if dst.is_empty() || !dst.len().is_multiple_of(block) {
        return Err(Error("destination is not a whole number of blocks"));
    }
    let blocks = dst.len() / block;
    if blocks < min_blocks.max(STRIP + 1) {
        return decode(bc, src, dst, tables);
    }
    match bc {
        1 => decode_bc1_pipelined(src, dst, tables, try_dispatch),
        2 => decode_bc2_pipelined(src, dst, tables, try_dispatch),
        3 => decode_bc3_pipelined(src, dst, tables, try_dispatch),
        4 => decode_bc4_pipelined(src, dst, tables, try_dispatch),
        5 => decode_bc5_pipelined(src, dst, tables, try_dispatch),
        6 => decode_bc6_pipelined(src, dst, tables, try_dispatch),
        _ => decode_bc7_pipelined(src, dst, tables, try_dispatch),
    }
}

// Lanes.

const BC1_WIDTHS: [u8; 12] = [7, 7, 4, 5, 4, 4, 5, 4, 7, 7, 7, 7];
const BC2_WIDTHS: [u8; 15] = [3, 3, 3, 3, 3, 3, 3, 3, 3, 3, 4, 5, 4, 7, 7];
const BC3_WIDTHS: [u8; 12] = [3, 3, 7, 5, 5, 5, 5, 4, 5, 4, 7, 7];
const BC4_WIDTHS: [u8; 12] = [7, 7, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5];
const BC5_WIDTHS: [u8; 12] = [3, 3, 7, 7, 5, 5, 5, 5, 5, 5, 5, 5];
const BC6_WIDTHS: [u8; 16] = [3, 3, 7, 7, 7, 4, 4, 4, 5, 5, 5, 7, 7, 7, 7, 4];
const BC7_WIDTHS: [u8; 16] = [3, 3, 7, 7, 7, 7, 7, 6, 6, 4, 5, 7, 7, 7, 7, 4];

/// A complete lane tracks its output budget independently. Finished lanes must
/// stop asking for bytes while other lanes drain their final symbols.
#[derive(Clone, Copy)]
struct Lane {
    phase: u8, // 0/1/2 header, 3 payload, 4 drain, 5 finished
    model: u8,
    x: u32,
    left: u32,
    remaining: usize,
    reset: bool,
    long: bool,
    zeros: u8,
    latch: i16,
    out: i16,
}

impl Lane {
    const fn new(target: usize) -> Self {
        Self {
            phase: 0,
            model: 0,
            x: 0,
            left: 0,
            remaining: target,
            reset: false,
            long: false,
            zeros: 0,
            latch: NONE,
            out: NONE,
        }
    }

    /// Branchless rANS symbol decode for `x > LOW`.
    #[inline(always)]
    fn decode_symbol(model: &ModelTable, x: u32) -> (u8, u32) {
        let slot16 = x as u16;
        let mut b = usize::from(model.window[(slot16 >> 8) as usize]) & 15;
        while model.buckets[b].last_slot < slot16 {
            b = (b + 1) & 15;
        }
        let entry = &model.buckets[b];
        let offset = u32::from(slot16).wrapping_sub(u32::from(entry.eff_start));
        let q = ((u64::from(offset) * entry.recip) >> 32) as u32;
        let sym = (u32::from(entry.base_sym) + q) as u8;
        let f = u32::from(entry.eff_freq);
        (
            sym,
            (x >> 16)
                .wrapping_sub(q)
                .wrapping_mul(f)
                .wrapping_add(offset),
        )
    }

    #[inline]
    fn step_slow(&mut self, width: u8, t: &Tables) -> Result<(), Error> {
        if self.phase < 3 {
            if self.latch < 0 {
                return Ok(());
            }
            let b = self.latch as u8;
            self.latch = NONE;
            match self.phase {
                0 => {
                    let group = width
                        .checked_sub(b >> 6)
                        .filter(|&g| g < 8)
                        .ok_or(Error("invalid lane alphabet"))?;
                    self.model = group * 16 + (b & 15);
                    self.reset = b & 0x10 != 0;
                    self.long = b & 0x20 != 0;
                    self.zeros = 0;
                    self.left = 0;
                    self.phase = 1;
                }
                1 if self.long => {
                    self.left = b.into();
                    self.phase = 2;
                }
                1 => {
                    self.left = u32::from(b) + 1;
                    self.phase = 3;
                }
                _ => {
                    self.left = (u32::from(b) << 8 | self.left) + 257;
                    self.phase = 3;
                }
            }
            return Ok(());
        }
        if self.phase == 5 {
            return Ok(());
        }
        if self.phase == 3
            && self.x < LOW
            && self.left > 0
            && self.latch >= 0
        {
            self.x = self.x << 8 | self.latch as u32;
            self.latch = NONE;
            self.left -= 1;
        }
        // A flushed fragment can omit up to two terminal zero bytes.
        // These restore the state without consuming the next lane's input.
        if self.reset && self.left == 0 {
            while self.x != 0 && self.x < LOW && self.zeros < 2 {
                self.x <<= 8;
                self.zeros += 1;
            }
        }
        let before = self.x;
        if before > LOW && self.remaining > 0 {
            if before as u16 == 0 {
                return Err(Error("unused rANS slot"));
            }
            let (sym, next) = Self::decode_symbol(&t.models[usize::from(self.model)], before);
            self.x = next;
            self.out = i16::from(sym);
            self.remaining -= 1;
        }
        if self.phase == 3 && self.left == 0 {
            if self.remaining == 0 {
                self.phase = 5;
            } else if before == LOW {
                self.phase = 0;
                self.zeros = 0;
                if self.reset {
                    self.x = 0;
                }
            } else {
                self.phase = 4;
            }
        } else if self.phase == 4 && before <= LOW {
            if self.remaining == 0 {
                self.phase = 5;
            } else {
                if self.reset && before != LOW {
                    return Err(Error("invalid flushed fragment"));
                }
                self.phase = 0;
                self.zeros = 0;
                if self.reset {
                    self.x = 0;
                }
            }
        }
        Ok(())
    }
}

/// Advances the eight-byte schedule in two phases: grant input and publish
/// pending symbols, then step the lanes. A full output slot stalls that lane;
/// a finished lane must stop taking bytes while its neighbours drain.
///
/// Only one 256-block strip is staged. The caller reconstructs directly into
/// its destination and keeps the 256-entry history across strips.
fn lanes_strip<const LANES: usize, const PER: usize, const STRIDE: usize>(
    t: &Tables,
    widths: &[u8; LANES],
    lanes: &mut [Lane; LANES],
    src: &[u8],
    src_pos: &mut usize,
    records: &mut [[u8; STRIDE]],
) -> Result<(), Error> {
    debug_assert!(PER == 1 || PER == 2);
    debug_assert_eq!(STRIDE, LANES * PER);
    if records.is_empty() {
        return Ok(());
    }
    let symbols = records.len() * PER;
    let mut pos = 0;
    let final_strip = records.len() * PER
        == lanes[0].remaining + usize::from(lanes[0].out >= 0);
    let mut slots = 0u32;
    let mut idle = 0;
    loop {
        // While every lane is inside a payload (`phase == 3 && left > 0`) or
        // draining one (`phase == 4`) with symbols remaining, step up to 16
        // lanes in parallel via AVX2. Fragment headers, fragment ends, stream
        // tails (< 16 bytes left), and errors fall through to scalar below.
        #[cfg(target_arch = "x86_64")]
        if pos < symbols && src.len() - *src_pos >= 16 && avx2_enabled() {
            let mut most = usize::MAX;
            for lane in lanes.iter() {
                most = most.min(if lane.phase == 4 || (lane.phase == 3 && lane.left > 0) {
                    lane.remaining
                } else {
                    0
                });
            }
            // SAFETY: `avx2_enabled()` only returns `true` when `avx2::usable()` is true.
            if most > 0
                && unsafe {
                    avx2::rounds::<LANES, PER, STRIDE>(
                        t, lanes, src, src_pos, records, &mut pos, &mut slots, most,
                    )
                }
            {
                idle = 0;
                if !final_strip && pos == symbols {
                    return Ok(());
                }
                continue;
            }
        }
        // Inside payloads, neither headers nor flush transitions can occur
        // for min(left, remaining) - 1 rounds. Fuse the two phases per lane
        // there, retaining the input grant and output-slot backpressure.
        let mut rounds = u32::MAX as usize;
        for lane in lanes.iter() {
            if lane.phase != 3 {
                rounds = 0;
                break;
            }
            rounds = rounds.min(lane.left as usize).min(lane.remaining);
        }
        rounds = rounds.saturating_sub(1);
        while rounds > 0 && src.len() - *src_pos >= ROUND_BYTES {
            let mut taken = 0;
            let mut progress = false;
            for (j, lane) in lanes.iter_mut().enumerate() {
                let bit = 1u32 << j;
                let need = lane.latch < 0;
                if lane.out >= 0 && slots & bit != 0 || need && taken == ROUND_BYTES {
                    continue;
                }
                if need {
                    lane.latch = i16::from(src[*src_pos + taken]);
                    taken += 1;
                    progress = true;
                }
                if lane.out >= 0 {
                    records[pos / PER][j * PER + pos % PER] = lane.out as u8;
                    lane.out = NONE;
                    slots |= bit;
                    progress = true;
                }
                let mut x = lane.x;
                if x < LOW && lane.latch >= 0 {
                    x = (x << 8) | lane.latch as u32;
                    lane.latch = NONE;
                    lane.left -= 1;
                }
                if x > LOW {
                    if x as u16 == 0 {
                        return Err(Error("unused rANS slot"));
                    }
                    let (sym, next) = Lane::decode_symbol(&t.models[usize::from(lane.model)], x);
                    lane.x = next;
                    lane.out = i16::from(sym);
                    lane.remaining -= 1;
                } else {
                    lane.x = x;
                }
            }
            *src_pos += taken;
            if slots == (1 << LANES) - 1 {
                slots = 0;
                pos += 1;
                if !final_strip && pos == symbols {
                    return Ok(());
                }
            }
            idle = if progress { 0 } else { idle + 1 };
            if idle > 64 {
                return Err(Error("the stream ends early or is corrupt"));
            }
            rounds -= 1;
        }
        #[cfg(all(test, target_arch = "x86_64"))]
        avx2::COUNTS[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut taken = 0;
        let mut stalled = 0u32;
        let mut progress = false;
        for (j, lane) in lanes.iter_mut().enumerate() {
            let bit = 1u32 << j;
            let blocked = lane.out >= 0 && slots & bit != 0;
            let need = lane.latch < 0 && (lane.phase < 3 || lane.phase == 3 && lane.left > 0);
            if blocked || need && (taken == ROUND_BYTES || *src_pos == src.len()) {
                stalled |= bit;
                continue;
            }
            if need {
                lane.latch = i16::from(src[*src_pos]);
                *src_pos += 1;
                taken += 1;
                progress = true;
            }
            if lane.out >= 0 {
                if pos >= symbols {
                    return Err(Error("too many lane symbols"));
                }
                records[pos / PER][j * PER + pos % PER] = lane.out as u8;
                lane.out = NONE;
                slots |= bit;
                progress = true;
            }
        }
        let mut finished = true;
        for (j, (lane, &width)) in lanes.iter_mut().zip(widths).enumerate() {
            if stalled & (1 << j) == 0 {
                let phase = lane.phase;
                lane.step_slow(width, t)?;
                progress |= phase != lane.phase;
            }
            finished &= lane.phase == 5 && lane.out < 0;
        }
        if slots == (1 << LANES) - 1 {
            slots = 0;
            pos += 1;
        }
        if !final_strip && pos == symbols {
            return Ok(());
        }
        if finished {
            if pos != symbols || lanes.iter().any(|lane| {
                !matches!(lane.x, LOW | 0x10000 | 0x100) || lane.remaining != 0
            }) {
                return Err(Error("invalid lane terminal state"));
            }
            if src[*src_pos..].iter().any(|&b| b != 0) {
                return Err(Error("nonzero data after the stream"));
            }
            return Ok(());
        }
        idle = if progress { 0 } else { idle + 1 };
        if idle > 64 {
            return Err(Error("the stream ends early or is corrupt"));
        }
    }
}

// Block reconstruction helpers.

/// Two 4-bit symbols, the first on the even bits.
#[inline(always)]
fn interleave(a: u8, b: u8) -> u8 {
    SPREAD4[usize::from(a & 15)] | (SPREAD4[usize::from(b & 15)] << 1)
}

/// Two 8-bit symbols, the first on the even bits.
#[inline(always)]
fn wide(a: u8, b: u8) -> u16 {
    SPREAD8[usize::from(a)] | (SPREAD8[usize::from(b)] << 1)
}

/// The record's endpoint and index references.
#[inline(always)]
fn references_unpaired(s: &[u8]) -> (usize, usize) {
    let d = s[0];
    let ix = s[1];
    let delta = (d >> 1) ^ (d & 1).wrapping_neg();
    (usize::from(ix.wrapping_add(delta)), usize::from(ix))
}

#[inline(always)]
fn references_paired(s: &[u8]) -> (usize, usize) {
    let d = interleave(s[0], s[1]);
    let ix = interleave(s[2], s[3]);
    let delta = (d >> 1) ^ (d & 1).wrapping_neg();
    (usize::from(ix.wrapping_add(delta)), usize::from(ix))
}

/// Block `i`'s reference `r`: 0 none, else `r` blocks back, before the first
/// block into the dictionary.
#[inline(always)]
fn pick<'a, T>(
    i: usize,
    r: usize,
    history: &'a [T; HISTORY],
    dictionary: &'a [T],
    zero: &'a T,
) -> &'a T {
    if r == 0 {
        zero
    } else if r <= i {
        &history[(i - r) & (HISTORY - 1)]
    } else {
        &dictionary[r - i - 1]
    }
}

/// Signed zigzag byte `(0, -1, 1, -2, ...)` in two's complement `u8`.
#[inline(always)]
fn zz_u8(v: u8) -> u8 {
    (v >> 1) ^ (v & 1).wrapping_neg()
}

/// SWAR addition of 16 packed 2-bit lanes modulo 4.
#[inline(always)]
fn swar_add2(a: u32, b: u32) -> u32 {
    let sum_lo = (a & 0x5555_5555) + (b & 0x5555_5555);
    let sum_hi = (a ^ b) & 0xaaaa_aaaa;
    sum_lo ^ sum_hi
}

/// SWAR conversion of 16 packed 2-bit linear indices `[0,1,2,3]` -> BC1 codes `[0,2,3,1]`.
#[inline(always)]
fn swar_bc1_code(ix: u32) -> u32 {
    let lo = (ix >> 1) & 0x5555_5555;
    let hi = (ix ^ (ix << 1)) & 0xaaaa_aaaa;
    lo | hi
}

/// SWAR addition of 16 packed 3-bit lanes modulo 8 (in bits `0..48`).
#[inline(always)]
fn swar_add3(a: u64, b: u64) -> u64 {
    let sum_lo = (a & M3_LO2) + (b & M3_LO2);
    let sum_hi = (a ^ b) & M3_HI1;
    sum_lo ^ sum_hi
}

/// SWAR conversion of 16 packed 3-bit linear indices `[0..=7]` -> BC4 codes `[0,2,3,4,5,6,7,1]`.
#[inline(always)]
fn swar_bc4_code(ix: u64) -> u64 {
    let nz = (ix | (ix >> 1) | (ix >> 2)) & M3_LSB;
    let s7 = (ix & (ix >> 1) & (ix >> 2)) & M3_LSB;
    swar_add3(ix, nz + s7)
}

#[inline(always)]
fn quads_packed(rank_quad: &[u16; 256], s0: u8, s1: u8, s2: u8, s3: u8) -> u32 {
    u32::from(rank_quad[usize::from(s0)])
        | (u32::from(rank_quad[usize::from(s1)]) << 4)
        | (u32::from(rank_quad[usize::from(s2)]) << 16)
        | (u32::from(rank_quad[usize::from(s3)]) << 20)
}

#[inline(always)]
fn pairs_packed(rank_pair: &[u8; 64], s: &[u8]) -> u64 {
    u64::from(rank_pair[usize::from(s[0] & 63)])
        | (u64::from(rank_pair[usize::from(s[1] & 63)]) << 6)
        | (u64::from(rank_pair[usize::from(s[2] & 63)]) << 12)
        | (u64::from(rank_pair[usize::from(s[3] & 63)]) << 18)
        | (u64::from(rank_pair[usize::from(s[4] & 63)]) << 24)
        | (u64::from(rank_pair[usize::from(s[5] & 63)]) << 30)
        | (u64::from(rank_pair[usize::from(s[6] & 63)]) << 36)
        | (u64::from(rank_pair[usize::from(s[7] & 63)]) << 42)
}

#[inline(always)]
fn write_bc1_color(ep: &[u8; 6], ix: u32, out: &mut [u8]) {
    let c0 = (u16::from(ep[0]) << 11) | (u16::from(ep[1]) << 5) | u16::from(ep[2]);
    let c1 = (u16::from(ep[3]) << 11) | (u16::from(ep[4]) << 5) | u16::from(ep[5]);
    let bits = swar_bc1_code(ix);
    let block = u64::from(c0) | (u64::from(c1) << 16) | (u64::from(bits) << 32);
    out[..8].copy_from_slice(&block.to_le_bytes());
}

#[inline(always)]
fn write_bc4_alpha(e0: u8, e1: u8, ix: u64, out: &mut [u8]) {
    let bits = swar_bc4_code(ix);
    let block = u64::from(e0 ^ 0x80) | (u64::from(e1 ^ 0x80) << 8) | (bits << 16);
    out[..8].copy_from_slice(&block.to_le_bytes());
}

// Specialized strip-streaming decoders for BC1, BC3, BC4, BC5.

#[inline(always)]
fn reconstruct_bc1_strip(
    recs: &[[u8; 12]],
    out_strip: &mut [u8],
    block_base: usize,
    history: &mut [Bc1Entry; HISTORY],
    t: &Tables,
) {
    let zero = Bc1Entry::default();
    let dict = &t.bc1;
    let rank1 = &t.rank1_quad;
    for (k, (s, out)) in recs.iter().zip(out_strip.chunks_exact_mut(8)).enumerate() {
        let i = block_base + k;
        let (ep_ref, ix_ref) = references_unpaired(s);
        let er = &pick(i, ep_ref, history, dict, &zero).ep;
        let ir = pick(i, ix_ref, history, dict, &zero).ix;
        let ep = [
            er[0].wrapping_add(zz_u8(s[2])) & 0x1f,
            er[1].wrapping_add(zz_u8(s[3])) & 0x3f,
            er[2].wrapping_add(zz_u8(s[4])) & 0x1f,
            er[3].wrapping_add(zz_u8(s[5])) & 0x1f,
            er[4].wrapping_add(zz_u8(s[6])) & 0x3f,
            er[5].wrapping_add(zz_u8(s[7])) & 0x1f,
        ];
        let ix = swar_add2(ir, quads_packed(rank1, s[8], s[9], s[10], s[11]));
        history[i & (HISTORY - 1)] = Bc1Entry { ep, ix };
        write_bc1_color(&ep, ix, out);
    }
}

#[inline(never)]
fn decode_bc1(src: &[u8], dst: &mut [u8], t: &Tables) -> Result<(), Error> {
    let mut lanes = [Lane::new(dst.len() / 8); 12];
    let mut src_pos = 0usize;
    let mut strip_buf = [[0u8; 12]; STRIP];
    let mut history = [Bc1Entry::default(); HISTORY];
    let mut block_base = 0usize;

    for out_strip in dst.chunks_mut(STRIP * 8) {
        let n = out_strip.len() / 8;
        let recs = &mut strip_buf[..n];
        lanes_strip::<12, 1, 12>(t, &BC1_WIDTHS, &mut lanes, src, &mut src_pos, recs)?;
        reconstruct_bc1_strip(recs, out_strip, block_base, &mut history, t);
        block_base += n;
    }
    Ok(())
}

type Bc2Entry = ([u8; 16], [u8; 6], [u8; 16]);

#[inline(always)]
fn reconstruct_bc2_strip(
    recs: &[[u8; 30]],
    out_strip: &mut [u8],
    block_base: usize,
    history: &mut [Bc2Entry; HISTORY],
) {
    let zero = ([0u8; 16], [0u8; 6], [0u8; 16]);
    for (k, (s, out)) in recs.iter().zip(out_strip.chunks_exact_mut(16)).enumerate() {
        let i = block_base + k;
        let (er, xr) = references_paired(s);
        let ep = *pick(i, er, history, &bc2_tables::DICTIONARY, &zero);
        let ix = *pick(i, xr, history, &bc2_tables::DICTIONARY, &zero);
        let mut state = zero;
        let mut alpha = 0u64;
        for p in 0..16 {
            state.0[p] = ep.0[p].wrapping_add(zz_u8(s[4 + p])) & 15;
            alpha |= u64::from(state.0[p] ^ 8) << (4 * p);
        }
        for c in 0..3 {
            let bits = if c == 1 { 6 } else { 5 };
            for e in 0..2 {
                let p = 3 * e + c;
                state.1[p] = ep.1[p].wrapping_add(zz_u8(s[20 + 2 * c + e])) & ((1 << bits) - 1);
            }
        }
        for q in 0..4 {
            let base = (q >> 1) * 8 + (q & 1) * 2;
            for (k, offset) in [0, 1, 4, 5].into_iter().enumerate() {
                let p = base + offset;
                state.2[p] = ix.2[p].wrapping_add(bc2_tables::RANK[usize::from(s[26 + q])][k]) & 3;
            }
        }
        out[..8].copy_from_slice(&alpha.to_le_bytes());
        write_bc1_color(&state.1, pack_ix2(&state.2), &mut out[8..]);
        history[i & (HISTORY - 1)] = state;
    }
}

/// BC2 has explicit 4-bit alpha, predicted with the endpoints, and an
/// independent colour-index reference. Unlike BC3 it uses fifteen lanes.
#[inline(never)]
fn decode_bc2(src: &[u8], dst: &mut [u8], t: &Tables) -> Result<(), Error> {
    let mut lanes = [Lane::new(dst.len() / 16 * 2); 15];
    let mut src_pos = 0;
    let mut strip_buf = [[0u8; 30]; STRIP];
    let zero = ([0u8; 16], [0u8; 6], [0u8; 16]);
    let mut history = [zero; HISTORY];
    let mut block_base = 0;
    for out_strip in dst.chunks_mut(STRIP * 16) {
        let n = out_strip.len() / 16;
        let recs = &mut strip_buf[..n];
        lanes_strip::<15, 2, 30>(t, &BC2_WIDTHS, &mut lanes, src, &mut src_pos, recs)?;
        reconstruct_bc2_strip(recs, out_strip, block_base, &mut history);
        block_base += n;
    }
    Ok(())
}

#[inline(always)]
fn reconstruct_bc3_strip(
    recs: &[[u8; 24]],
    out_strip: &mut [u8],
    block_base: usize,
    history: &mut [Bc3Entry; HISTORY],
    t: &Tables,
) {
    let zero = Bc3Entry::default();
    let dict = &t.bc3;
    let rank3a = &t.rank3a_pair;
    let rank3c = &t.rank3c_quad;
    for (k, (s, out)) in recs.iter().zip(out_strip.chunks_exact_mut(16)).enumerate() {
        let i = block_base + k;
        let (ep_ref, ix_ref) = references_paired(s);
        let er = &pick(i, ep_ref, history, dict, &zero).ep;
        let ir = pick(i, ix_ref, history, dict, &zero);
        let ep = [
            er[0].wrapping_add(zz_u8(s[14])) & 0x1f,
            er[1].wrapping_add(zz_u8(s[16])) & 0x3f,
            er[2].wrapping_add(zz_u8(s[18])) & 0x1f,
            er[3].wrapping_add(zz_u8(s[15])) & 0x1f,
            er[4].wrapping_add(zz_u8(s[17])) & 0x3f,
            er[5].wrapping_add(zz_u8(s[19])) & 0x1f,
            er[6].wrapping_add(zz_u8(s[4])),
            er[7].wrapping_add(zz_u8(s[5])),
        ];
        let ix_a = swar_add3(ir.ix_a, pairs_packed(rank3a, &s[6..14]));
        let ix_c = swar_add2(ir.ix_c, quads_packed(rank3c, s[20], s[21], s[22], s[23]));
        history[i & (HISTORY - 1)] = Bc3Entry { ep, ix_a, ix_c };
        write_bc4_alpha(ep[6], ep[7], ix_a, &mut out[..8]);
        let ep_c = [ep[0], ep[1], ep[2], ep[3], ep[4], ep[5]];
        write_bc1_color(&ep_c, ix_c, &mut out[8..16]);
    }
}

#[inline(never)]
fn decode_bc3(src: &[u8], dst: &mut [u8], t: &Tables) -> Result<(), Error> {
    let mut lanes = [Lane::new(dst.len() / 16 * 2); 12];
    let mut src_pos = 0usize;
    let mut strip_buf = [[0u8; 24]; STRIP];
    let mut history = [Bc3Entry::default(); HISTORY];
    let mut block_base = 0usize;

    for out_strip in dst.chunks_mut(STRIP * 16) {
        let n = out_strip.len() / 16;
        let recs = &mut strip_buf[..n];
        lanes_strip::<12, 2, 24>(t, &BC3_WIDTHS, &mut lanes, src, &mut src_pos, recs)?;
        reconstruct_bc3_strip(recs, out_strip, block_base, &mut history, t);
        block_base += n;
    }
    Ok(())
}

#[inline(always)]
fn reconstruct_bc4_strip(
    recs: &[[u8; 12]],
    out_strip: &mut [u8],
    block_base: usize,
    history: &mut [Bc4Entry; HISTORY],
    t: &Tables,
) {
    let zero = Bc4Entry::default();
    let dict = &t.bc4;
    let rank4 = &t.rank4_pair;
    for (k, (s, out)) in recs.iter().zip(out_strip.chunks_exact_mut(8)).enumerate() {
        let i = block_base + k;
        let (ep_ref, ix_ref) = references_unpaired(s);
        let er = &pick(i, ep_ref, history, dict, &zero).ep;
        let ir = pick(i, ix_ref, history, dict, &zero).ix;
        let ep = [
            er[0].wrapping_add(zz_u8(s[2])),
            er[1].wrapping_add(zz_u8(s[3])),
        ];
        let ix = swar_add3(ir, pairs_packed(rank4, &s[4..12]));
        history[i & (HISTORY - 1)] = Bc4Entry { ep, ix };
        write_bc4_alpha(ep[0], ep[1], ix, out);
    }
}

#[inline(never)]
fn decode_bc4(src: &[u8], dst: &mut [u8], t: &Tables) -> Result<(), Error> {
    let mut lanes = [Lane::new(dst.len() / 8); 12];
    let mut src_pos = 0usize;
    let mut strip_buf = [[0u8; 12]; STRIP];
    let mut history = [Bc4Entry::default(); HISTORY];
    let mut block_base = 0usize;

    for out_strip in dst.chunks_mut(STRIP * 8) {
        let n = out_strip.len() / 8;
        let recs = &mut strip_buf[..n];
        lanes_strip::<12, 1, 12>(t, &BC4_WIDTHS, &mut lanes, src, &mut src_pos, recs)?;
        reconstruct_bc4_strip(recs, out_strip, block_base, &mut history, t);
        block_base += n;
    }
    Ok(())
}

#[inline(always)]
fn reconstruct_bc5_strip(
    recs: &[[u8; 24]],
    out_strip: &mut [u8],
    block_base: usize,
    history: &mut [Bc5Entry; HISTORY],
    t: &Tables,
) {
    let zero = Bc5Entry::default();
    let dict = &t.bc5;
    let rank5 = &t.rank5_pair;
    for (k, (s, out)) in recs.iter().zip(out_strip.chunks_exact_mut(16)).enumerate() {
        let i = block_base + k;
        let (ep_ref, ix_ref) = references_paired(s);
        let er = &pick(i, ep_ref, history, dict, &zero).ep;
        let ir = pick(i, ix_ref, history, dict, &zero);
        let ep = [
            er[0].wrapping_add(zz_u8(s[4])),
            er[1].wrapping_add(zz_u8(s[5])),
            er[2].wrapping_add(zz_u8(s[6])),
            er[3].wrapping_add(zz_u8(s[7])),
        ];
        let ix0 = swar_add3(ir.ix0, pairs_packed(rank5, &s[8..16]));
        let ix1 = swar_add3(ir.ix1, pairs_packed(rank5, &s[16..24]));
        history[i & (HISTORY - 1)] = Bc5Entry { ep, ix0, ix1 };
        write_bc4_alpha(ep[0], ep[1], ix0, &mut out[..8]);
        write_bc4_alpha(ep[2], ep[3], ix1, &mut out[8..16]);
    }
}

#[inline(never)]
fn decode_bc5(src: &[u8], dst: &mut [u8], t: &Tables) -> Result<(), Error> {
    let mut lanes = [Lane::new(dst.len() / 16 * 2); 12];
    let mut src_pos = 0usize;
    let mut strip_buf = [[0u8; 24]; STRIP];
    let mut history = [Bc5Entry::default(); HISTORY];
    let mut block_base = 0usize;

    for out_strip in dst.chunks_mut(STRIP * 16) {
        let n = out_strip.len() / 16;
        let recs = &mut strip_buf[..n];
        lanes_strip::<12, 2, 24>(t, &BC5_WIDTHS, &mut lanes, src, &mut src_pos, recs)?;
        reconstruct_bc5_strip(recs, out_strip, block_base, &mut history, t);
        block_base += n;
    }
    Ok(())
}

/// Fast two-word little-endian bit writer for one 128-bit block.
#[derive(Default)]
struct Bits {
    lo: u64,
    hi: u64,
    at: u32,
}

impl Bits {
    #[inline(always)]
    fn put(&mut self, value: u64, n: u32) {
        if n > 0 {
            let masked = value & ((1u64 << n) - 1);
            self.put_unmasked(masked, n);
        }
    }

    /// Writes `value` assuming all bits at and above `n` are already zero (`n < 64`).
    #[inline(always)]
    fn put_unmasked(&mut self, value: u64, n: u32) {
        let at = self.at;
        if at < 64 {
            self.lo |= value << at;
            self.hi |= (value >> 1) >> (63 - at);
        } else if at < 128 {
            self.hi |= value << (at - 64);
        }
        self.at = at + n;
    }

    #[inline(always)]
    fn write_to(&self, out: &mut [u8]) {
        out[..8].copy_from_slice(&self.lo.to_le_bytes());
        out[8..16].copy_from_slice(&self.hi.to_le_bytes());
    }
}

/// Reconstructs 16 signed index values from 8 packed nibble bytes (first 6 bytes
/// odd-first, last 2 bytes even-first) plus the reference indices.
#[inline(always)]
fn decode_index_set(
    bytes: [u8; 8],
    bits: u8,
    ref_ix: &[i16; 16],
    ref_bits: u8,
    dst: &mut [i16; 16],
) {
    let sh = 16 - u32::from(bits);
    let mut raw = [0i16; 16];
    for k in 0..6 {
        let [e, o] = NIBBLES[usize::from(bytes[k])];
        raw[2 * k] = i16::from(o);
        raw[2 * k + 1] = i16::from(e);
    }
    for k in 6..8 {
        let [e, o] = NIBBLES[usize::from(bytes[k])];
        raw[2 * k] = i16::from(e);
        raw[2 * k + 1] = i16::from(o);
    }
    if ref_bits == 0 || ref_bits > 16 {
        for p in 0..16 {
            dst[p] = ((raw[p] as u16) << sh) as i16 >> sh;
        }
    } else if ref_bits == bits {
        for p in 0..16 {
            let sum = (raw[p] as u16).wrapping_add(ref_ix[p] as u16) << sh;
            dst[p] = (sum as i16) >> sh;
        }
    } else {
        let ref_sh = 16 - u32::from(ref_bits);
        for p in 0..16 {
            let sum = ((raw[p] as u16) << sh).wrapping_add((ref_ix[p] as u16) << ref_sh);
            dst[p] = (sum as i16) >> sh;
        }
    }
}

// BC7.

/// Public BC7 anchor indices: second subset of two; second and third of three.
const ANCHOR2: [u8; 64] = [
    15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 2, 8, 2, 2, 8, 8, 15, 2, 8,
    2, 2, 8, 8, 2, 2, 15, 15, 6, 8, 2, 8, 15, 15, 2, 8, 2, 2, 2, 15, 15, 6, 6, 2, 6, 8, 15, 15, 2,
    2, 15, 15, 15, 15, 15, 2, 2, 15,
];
const ANCHOR3A: [u8; 64] = [
    3, 3, 15, 15, 8, 3, 15, 15, 8, 8, 6, 6, 6, 5, 3, 3, 3, 3, 8, 15, 3, 3, 6, 10, 5, 8, 8, 6, 8, 5,
    15, 15, 8, 15, 3, 5, 6, 10, 8, 15, 15, 3, 15, 5, 15, 15, 15, 15, 3, 15, 5, 5, 5, 8, 5, 10, 5,
    10, 8, 13, 15, 12, 3, 3,
];
const ANCHOR3B: [u8; 64] = [
    15, 8, 8, 3, 15, 15, 3, 8, 15, 15, 15, 15, 15, 15, 15, 8, 15, 8, 15, 3, 15, 8, 15, 8, 3, 15, 6,
    10, 15, 15, 10, 8, 15, 3, 15, 10, 10, 8, 9, 10, 6, 15, 8, 15, 3, 6, 6, 8, 15, 3, 15, 15, 15,
    15, 15, 15, 15, 15, 15, 15, 3, 15, 15, 8,
];

/// Endpoint bits of R G B A per mode (public), before p-bits and rotation.
const BC7_BITS: [[u8; 4]; 8] = [
    [4, 4, 4, 0],
    [6, 6, 6, 0],
    [5, 5, 5, 0],
    [7, 7, 7, 0],
    [5, 5, 5, 6],
    [7, 7, 7, 8],
    [7, 7, 7, 7],
    [5, 5, 5, 5],
];
/// Index bits of the primary and secondary sets per mode.
const BC7_INDEX: [[u8; 2]; 8] = [
    [3, 0],
    [3, 0],
    [2, 0],
    [2, 0],
    [3, 2],
    [2, 2],
    [4, 0],
    [2, 0],
];

const fn pbits(mode: u16) -> bool {
    matches!(mode, 0 | 1 | 3 | 6 | 7)
}

/// Channel rotation bits; only BC7 modes 4 and 5 have a rotation field.
const fn rotation(ctrl: u16) -> usize {
    if matches!(ctrl & 7, 4 | 5) {
        ((ctrl >> 3) & 3) as usize
    } else {
        0
    }
}

/// Channel precisions: the p-bit is red's lowest bit; rotation swaps alpha
/// with the rotated channel.
fn bc7_precision(ctrl: u16) -> [u8; 4] {
    let (mode, rot) = (ctrl & 7, rotation(ctrl));
    let mut p = BC7_BITS[usize::from(mode)];
    if rot != 0 {
        p.swap(3, rot - 1);
    } else if pbits(mode) {
        p[0] += 1;
    }
    p
}

#[inline(always)]
fn zz_u16(v: u8) -> u16 {
    u16::from(v >> 1) ^ u16::from(v & 1).wrapping_neg()
}

thread_local! {
    /// Per-thread BC7 history ring (~21.5 KiB) reused across decode calls so
    /// DirectStorage texture requests never pay per-call heap allocation or
    /// zero-initialisation. [`pick`] only reads slots `i - r` (`1 <= r <= i`)
    /// written earlier in the same decode call.
    static BC7_HISTORY: std::cell::RefCell<Box<[(Bc7Ep, Bc7Ix); HISTORY]>> =
        std::cell::RefCell::new(alloc_boxed_array());
}

#[inline(never)]
fn decode_bc7(src: &[u8], dst: &mut [u8], t: &Tables) -> Result<(), Error> {
    BC7_HISTORY.with_borrow_mut(|history| {
        let history: &mut [(Bc7Ep, Bc7Ix); HISTORY] = history;
        decode_bc7_with(src, dst, t, history)
    })
}

#[inline(always)]
fn reconstruct_bc7_strip(
    recs: &[[u8; 32]],
    out_strip: &mut [u8],
    block_base: usize,
    history: &mut [(Bc7Ep, Bc7Ix); HISTORY],
    t: &Tables,
) -> Result<(), Error> {
    let zero = (Bc7Ep::default(), Bc7Ix::default());
    let dict = &t.bc7;
    let ctrl7_meta = &t.ctrl7_meta;
    for (k, (s, block)) in recs.iter().zip(out_strip.chunks_exact_mut(16)).enumerate() {
        let i = block_base + k;
        let (ep_ref, ix_ref) = references_paired(s);
        let meta = &ctrl7_meta[usize::from(s[31] & 15) << 5 | usize::from(s[30] & 31)];
        if meta.ctrl == 0 {
            return Err(Error("unused BC7 control code"));
        }
        let subsets = usize::from(meta.subsets);
        let prec = meta.prec;
        let columns = usize::from(meta.columns);
        let r = &pick(i, ep_ref, history, dict, &zero).0;
        let mut ep = Bc7Ep {
            ctrl: meta.ctrl,
            rows: [[0; 8]; 3],
        };
        // Rows the reference lacks build on its first row.
        let common = subsets.min(usize::from((r.ctrl & 0xff) >> 6));

        match subsets {
            1 => {
                for c in 0..columns {
                    let p = prec[c / 2];
                    if p == 0 {
                        continue;
                    }
                    let sh = 16 - u32::from(p);
                    let mask = 0xffffu16 << sh;
                    ep.rows[0][c] = (r.rows[0][c] & mask).wrapping_add(zz_u16(s[4 + c]) << sh);
                }
            }
            2 => {
                let r1 = usize::from(common >= 2);
                for c in 0..columns {
                    let p = prec[c / 2];
                    if p == 0 {
                        continue;
                    }
                    let sh = 16 - u32::from(p);
                    let mask = 0xffffu16 << sh;
                    ep.rows[0][c] = (r.rows[0][c] & mask).wrapping_add(zz_u16(s[4 + c]) << sh);
                    ep.rows[1][c] =
                        (r.rows[r1][c] & mask).wrapping_add(zz_u16(s[12 + c]) << sh);
                }
            }
            3 => {
                let r1 = usize::from(common >= 2);
                let r2 = if common >= 3 { 2 } else { 0 };
                let s0 = [s[4], s[5], s[6], s[7], s[8], s[9], 0, 0];
                let s1 = [s[12], s[13], s[14], s[15], s[16], s[17], 0, 0];
                let s2 = [s[20], s[21], s[10], s[11], s[18], s[19], 0, 0];
                for c in 0..columns {
                    let p = prec[c / 2];
                    if p == 0 {
                        continue;
                    }
                    let sh = 16 - u32::from(p);
                    let mask = 0xffffu16 << sh;
                    ep.rows[0][c] = (r.rows[0][c] & mask).wrapping_add(zz_u16(s0[c]) << sh);
                    ep.rows[1][c] = (r.rows[r1][c] & mask).wrapping_add(zz_u16(s1[c]) << sh);
                    ep.rows[2][c] = (r.rows[r2][c] & mask).wrapping_add(zz_u16(s2[c]) << sh);
                }
            }
            _ => {}
        }

        let bits = meta.idx_bits;
        let rx = &pick(i, ix_ref, history, dict, &zero).1;
        let mut ix = Bc7Ix {
            bits,
            ix: [[0; 16]; 2],
        };
        if bits[0] != 0 {
            decode_index_set(
                [s[22], s[23], s[24], s[25], s[26], s[27], s[28], s[29]],
                bits[0],
                &rx.ix[0],
                rx.bits[0],
                &mut ix.ix[0],
            );
        }
        if bits[1] != 0 {
            decode_index_set(
                [s[12], s[13], s[14], s[15], s[16], s[17], s[20], s[21]],
                bits[1],
                &rx.ix[1],
                rx.bits[1],
                &mut ix.ix[1],
            );
        }
        let dst_slot = &mut history[i & (HISTORY - 1)];
        dst_slot.0.ctrl = ep.ctrl;
        match subsets {
            0 => dst_slot.0.rows[0] = [0; 8],
            1 => dst_slot.0.rows[0] = ep.rows[0],
            2 => {
                dst_slot.0.rows[0] = ep.rows[0];
                dst_slot.0.rows[1] = ep.rows[1];
            }
            _ => dst_slot.0.rows = ep.rows,
        }
        dst_slot.1.bits = ix.bits;
        if bits[0] != 0 {
            dst_slot.1.ix[0] = ix.ix[0];
        }
        if bits[1] != 0 {
            dst_slot.1.ix[1] = ix.ix[1];
        }
        bc7_pack(&ep, &ix, meta, block);
    }
    Ok(())
}

#[inline(always)]
fn decode_bc7_with(
    src: &[u8],
    dst: &mut [u8],
    t: &Tables,
    history: &mut [(Bc7Ep, Bc7Ix); HISTORY],
) -> Result<(), Error> {
    let mut lanes = [Lane::new(dst.len() / 16 * 2); 16];
    let mut src_pos = 0usize;
    let mut strip_buf = [[0u8; 32]; STRIP];
    let mut block_base = 0usize;

    for out_strip in dst.chunks_mut(STRIP * 16) {
        let n = out_strip.len() / 16;
        let recs = &mut strip_buf[..n];
        lanes_strip::<16, 2, 32>(t, &BC7_WIDTHS, &mut lanes, src, &mut src_pos, recs)?;
        reconstruct_bc7_strip(recs, out_strip, block_base, history, t)?;
        block_base += n;
    }
    Ok(())
}

#[inline(always)]
fn bc7_pack_indices(w: &mut Bits, ix: &[i16; 16], bits: u32, anchor_mask: u16) {
    let mask_full = (1u64 << bits) - 1;
    let mask_short = mask_full >> 1;
    if w.at >= 64 && w.at + 15 * bits < 128 {
        let mut hi = w.hi;
        let mut shift = w.at - 64;
        for p in 0..16usize {
            let short = (anchor_mask >> p) & 1;
            let n = bits - u32::from(short);
            let mask = if short != 0 { mask_short } else { mask_full };
            hi |= (u64::from(ix[p] as u16) & mask) << shift;
            shift += n;
        }
        w.hi = hi;
        w.at = shift + 64;
    } else {
        for p in 0..16usize {
            let short = (anchor_mask >> p) & 1;
            let n = bits - u32::from(short);
            let mask = if short != 0 { mask_short } else { mask_full };
            w.put_unmasked(u64::from(ix[p] as u16) & mask, n);
        }
    }
}

#[inline(always)]
fn bc7_pack(ep: &Bc7Ep, ix: &Bc7Ix, meta: &Ctrl7Meta, out: &mut [u8]) {
    let subsets = usize::from(meta.subsets);
    let mut w = Bits {
        lo: u64::from(meta.header_bits),
        hi: 0,
        at: u32::from(meta.header_len),
    };
    for &ch_u8 in &meta.order {
        let ch = usize::from(ch_u8);
        let p = u32::from(meta.prec[ch]);
        if p == 0 {
            continue;
        }
        let drop = u32::from(ch == 0 && meta.has_pbits);
        let shift = 16 - p + drop;
        let n = p - drop;
        let col = 2 * ch;
        for row in 0..subsets {
            w.put_unmasked(u64::from(ep.rows[row][col] >> shift), n);
            w.put_unmasked(u64::from(ep.rows[row][col + 1] >> shift), n);
        }
    }
    if meta.mode == 1 {
        let sh0 = 16 - u32::from(meta.prec[0]);
        for row in 0..subsets {
            w.put_unmasked(u64::from((ep.rows[row][0] >> sh0) & 1), 1);
        }
    } else if meta.has_pbits {
        let sh0 = 16 - u32::from(meta.prec[0]);
        for row in 0..subsets {
            w.put_unmasked(u64::from((ep.rows[row][0] >> sh0) & 1), 1);
            w.put_unmasked(u64::from((ep.rows[row][1] >> sh0) & 1), 1);
        }
    }
    let anchor_mask = meta.anchor_mask;
    match meta.mode {
        4 => {
            bc7_pack_indices(&mut w, &ix.ix[1], u32::from(ix.bits[1]), anchor_mask);
            bc7_pack_indices(&mut w, &ix.ix[0], u32::from(ix.bits[0]), anchor_mask);
        }
        5 => {
            bc7_pack_indices(&mut w, &ix.ix[0], u32::from(ix.bits[0]), anchor_mask);
            bc7_pack_indices(&mut w, &ix.ix[1], u32::from(ix.bits[1]), anchor_mask);
        }
        _ => {
            bc7_pack_indices(&mut w, &ix.ix[0], u32::from(ix.bits[0]), anchor_mask);
        }
    }
    w.write_to(out);
}

// BC6H.

/// Bits of endpoint 0, then of the other endpoints' R, G, B, per mode 1-14.
const BC6_BITS: [[u8; 4]; 15] = [
    [0; 4],
    [10, 5, 5, 5],
    [7, 6, 6, 6],
    [11, 5, 4, 4],
    [11, 4, 5, 4],
    [11, 4, 4, 5],
    [9, 5, 5, 5],
    [8, 6, 5, 5],
    [8, 5, 6, 5],
    [8, 5, 5, 6],
    [6, 6, 6, 6],
    [10, 10, 10, 10],
    [11, 9, 9, 9],
    [12, 8, 8, 8],
    [16, 4, 4, 4],
];
/// Mode code and its width, modes 1-14.
const BC6_CODE: [(u64, u32); 15] = [
    (0, 0),
    (0, 2),
    (1, 2),
    (2, 5),
    (6, 5),
    (10, 5),
    (14, 5),
    (18, 5),
    (22, 5),
    (26, 5),
    (30, 5),
    (3, 5),
    (7, 5),
    (11, 5),
    (15, 5),
];

/// A run of the public BC6H layout: `len` bits of channel `ch` (0-2; 3 is
/// the partition) of endpoint `ep`, from bit `first` up.
#[derive(Clone, Copy)]
struct Run {
    ch: u8,
    ep: u8,
    first: u8,
    len: u8,
}

const fn r(ch: u8, ep: u8, first: u8, len: u8) -> Run {
    Run { ch, ep, first, len }
}

const R: u8 = 0;
const G: u8 = 1;
const B: u8 = 2;
const D: Run = r(3, 0, 0, 5);

/// The header after the mode bits, per mode 1-14. Modes 13 and 14 write the
/// high base bits in ascending order (what the console's packer does).
#[rustfmt::skip]
const BC6_LAYOUT: [&[Run]; 15] = [
    &[],
    &[
        r(G, 2, 4, 1), r(B, 2, 4, 1), r(B, 3, 4, 1), r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10),
        r(R, 1, 0, 5), r(G, 3, 4, 1), r(G, 2, 0, 4), r(G, 1, 0, 5), r(B, 3, 0, 1), r(G, 3, 0, 4),
        r(B, 1, 0, 5), r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 5), r(B, 3, 2, 1), r(R, 3, 0, 5),
        r(B, 3, 3, 1), D,
    ],
    &[
        r(G, 2, 5, 1), r(G, 3, 4, 1), r(G, 3, 5, 1), r(R, 0, 0, 7), r(B, 3, 0, 1), r(B, 3, 1, 1),
        r(B, 2, 4, 1), r(G, 0, 0, 7), r(B, 2, 5, 1), r(B, 3, 2, 1), r(G, 2, 4, 1), r(B, 0, 0, 7),
        r(B, 3, 3, 1), r(B, 3, 5, 1), r(B, 3, 4, 1), r(R, 1, 0, 6), r(G, 2, 0, 4), r(G, 1, 0, 6),
        r(G, 3, 0, 4), r(B, 1, 0, 6), r(B, 2, 0, 4), r(R, 2, 0, 6), r(R, 3, 0, 6), D,
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 5), r(R, 0, 10, 1), r(G, 2, 0, 4),
        r(G, 1, 0, 4), r(G, 0, 10, 1), r(B, 3, 0, 1), r(G, 3, 0, 4), r(B, 1, 0, 4), r(B, 0, 10, 1),
        r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 5), r(B, 3, 2, 1), r(R, 3, 0, 5), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 4), r(R, 0, 10, 1), r(G, 3, 4, 1),
        r(G, 2, 0, 4), r(G, 1, 0, 5), r(G, 0, 10, 1), r(G, 3, 0, 4), r(B, 1, 0, 4), r(B, 0, 10, 1),
        r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 4), r(B, 3, 0, 1), r(B, 3, 2, 1), r(R, 3, 0, 4),
        r(G, 2, 4, 1), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 4), r(R, 0, 10, 1), r(B, 2, 4, 1),
        r(G, 2, 0, 4), r(G, 1, 0, 4), r(G, 0, 10, 1), r(B, 3, 0, 1), r(G, 3, 0, 4), r(B, 1, 0, 5),
        r(B, 0, 10, 1), r(B, 2, 0, 4), r(R, 2, 0, 4), r(B, 3, 1, 1), r(B, 3, 2, 1), r(R, 3, 0, 4),
        r(B, 3, 4, 1), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 9), r(B, 2, 4, 1), r(G, 0, 0, 9), r(G, 2, 4, 1), r(B, 0, 0, 9), r(B, 3, 4, 1),
        r(R, 1, 0, 5), r(G, 3, 4, 1), r(G, 2, 0, 4), r(G, 1, 0, 5), r(B, 3, 0, 1), r(G, 3, 0, 4),
        r(B, 1, 0, 5), r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 5), r(B, 3, 2, 1), r(R, 3, 0, 5),
        r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 8), r(G, 3, 4, 1), r(B, 2, 4, 1), r(G, 0, 0, 8), r(B, 3, 2, 1), r(G, 2, 4, 1),
        r(B, 0, 0, 8), r(B, 3, 3, 1), r(B, 3, 4, 1), r(R, 1, 0, 6), r(G, 2, 0, 4), r(G, 1, 0, 5),
        r(B, 3, 0, 1), r(G, 3, 0, 4), r(B, 1, 0, 5), r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 6),
        r(R, 3, 0, 6), D,
    ],
    &[
        r(R, 0, 0, 8), r(B, 3, 0, 1), r(B, 2, 4, 1), r(G, 0, 0, 8), r(G, 2, 5, 1), r(G, 2, 4, 1),
        r(B, 0, 0, 8), r(G, 3, 5, 1), r(B, 3, 4, 1), r(R, 1, 0, 5), r(G, 3, 4, 1), r(G, 2, 0, 4),
        r(G, 1, 0, 6), r(G, 3, 0, 4), r(B, 1, 0, 5), r(B, 3, 1, 1), r(B, 2, 0, 4), r(R, 2, 0, 5),
        r(B, 3, 2, 1), r(R, 3, 0, 5), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 8), r(B, 3, 1, 1), r(B, 2, 4, 1), r(G, 0, 0, 8), r(B, 2, 5, 1), r(G, 2, 4, 1),
        r(B, 0, 0, 8), r(B, 3, 5, 1), r(B, 3, 4, 1), r(R, 1, 0, 5), r(G, 3, 4, 1), r(G, 2, 0, 4),
        r(G, 1, 0, 5), r(B, 3, 0, 1), r(G, 3, 0, 4), r(B, 1, 0, 6), r(B, 2, 0, 4), r(R, 2, 0, 5),
        r(B, 3, 2, 1), r(R, 3, 0, 5), r(B, 3, 3, 1), D,
    ],
    &[
        r(R, 0, 0, 6), r(G, 3, 4, 1), r(B, 3, 0, 1), r(B, 3, 1, 1), r(B, 2, 4, 1), r(G, 0, 0, 6),
        r(G, 2, 5, 1), r(B, 2, 5, 1), r(B, 3, 2, 1), r(G, 2, 4, 1), r(B, 0, 0, 6), r(G, 3, 5, 1),
        r(B, 3, 3, 1), r(B, 3, 5, 1), r(B, 3, 4, 1), r(R, 1, 0, 6), r(G, 2, 0, 4), r(G, 1, 0, 6),
        r(G, 3, 0, 4), r(B, 1, 0, 6), r(B, 2, 0, 4), r(R, 2, 0, 6), r(R, 3, 0, 6), D,
    ],
    &[r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 10), r(G, 1, 0, 10), r(B, 1, 0, 10)],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 9), r(R, 0, 10, 1), r(G, 1, 0, 9),
        r(G, 0, 10, 1), r(B, 1, 0, 9), r(B, 0, 10, 1),
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 8), r(R, 0, 10, 2), r(G, 1, 0, 8),
        r(G, 0, 10, 2), r(B, 1, 0, 8), r(B, 0, 10, 2),
    ],
    &[
        r(R, 0, 0, 10), r(G, 0, 0, 10), r(B, 0, 0, 10), r(R, 1, 0, 4), r(R, 0, 10, 6), r(G, 1, 0, 4),
        r(G, 0, 10, 6), r(B, 1, 0, 4), r(B, 0, 10, 6),
    ],
];

#[inline(always)]
const fn bc6_index_bits(mode: u8) -> u8 {
    match mode {
        1..=10 => 3,
        11..=14 => 4,
        _ => 0,
    }
}

thread_local! {
    /// Per-thread BC6H history ring (~11 KiB) reused across decode calls.
    static BC6_HISTORY: std::cell::RefCell<Box<[(Bc6Ep, Bc6Ix); HISTORY]>> =
        std::cell::RefCell::new(alloc_boxed_array());
}

#[inline(never)]
fn decode_bc6(src: &[u8], dst: &mut [u8], t: &Tables) -> Result<(), Error> {
    BC6_HISTORY.with_borrow_mut(|history| {
        let history: &mut [(Bc6Ep, Bc6Ix); HISTORY] = history;
        decode_bc6_with(src, dst, t, history)
    })
}

#[inline(always)]
fn reconstruct_bc6_strip(
    recs: &[[u8; 32]],
    out_strip: &mut [u8],
    block_base: usize,
    history: &mut [(Bc6Ep, Bc6Ix); HISTORY],
    t: &Tables,
) -> Result<(), Error> {
    let zero = (
        Bc6Ep::default(),
        Bc6Ix {
            mode: 11,
            ix: [0; 16],
        },
    );
    let dict = &t.bc6;
    let z = |v: u16| (v >> 1) ^ (v & 1).wrapping_neg();
    for (k, (s, block)) in recs.iter().zip(out_strip.chunks_exact_mut(16)).enumerate() {
        let i = block_base + k;
        let (ep_ref, ix_ref) = references_paired(s);
        let mode = s[30].wrapping_add(1);
        if !(1..=14).contains(&mode) {
            return Err(Error("BC6H mode out of range"));
        }
        let two = mode < 11;
        let shift = BC6_BITS[usize::from(mode)].map(|b| 16 - u32::from(b));
        let e0 = [wide(s[4], s[5]), wide(s[6], s[7]), wide(s[8], s[9])].map(z);
        let e1 = [wide(s[10], s[11]), wide(s[12], s[13]), wide(s[14], s[15])].map(z);
        let r = &pick(i, ep_ref, history, dict, &zero).0;
        let mut ep = Bc6Ep::default();
        let m0 = 0xffffu16 << shift[0];
        let m1 = [
            0xffffu16 << shift[1],
            0xffffu16 << shift[2],
            0xffffu16 << shift[3],
        ];
        for c in 0..3 {
            ep.e[0][c] = r.e[0][c].wrapping_add(e0[c] << shift[0]) & m0;
            ep.e[1][c] = r.e[1][c].wrapping_add(e1[c] << shift[1 + c]) & m1[c];
        }
        if two {
            let e2 = [
                z(u16::from(s[16])),
                z(u16::from(s[18])),
                z(u16::from(s[20])),
            ];
            let e3 = [
                z(u16::from(s[17])),
                z(u16::from(s[19])),
                z(u16::from(s[21])),
            ];
            for c in 0..3 {
                ep.e[2][c] = r.e[2][c].wrapping_add(e2[c] << shift[1 + c]) & m1[c];
                ep.e[3][c] = r.e[3][c].wrapping_add(e3[c] << shift[1 + c]) & m1[c];
            }
        } else {
            for c in 0..3 {
                ep.e[2][c] = (ep.e[0][c] >> shift[0]) << shift[1];
            }
            ep.e[3] = ep.e[1];
        }

        let rx = &pick(i, ix_ref, history, dict, &zero).1;
        let bits = bc6_index_bits(mode);
        let mut ix = Bc6Ix { mode, ix: [0; 16] };
        decode_index_set(
            [s[22], s[23], s[24], s[25], s[26], s[27], s[28], s[29]],
            bits,
            &rx.ix,
            bc6_index_bits(rx.mode),
            &mut ix.ix,
        );
        history[i & (HISTORY - 1)] = (ep, ix);

        // Precompute shifted & unbiased endpoint fields.
        let f = [
            [
                u64::from((ep.e[0][0] ^ 0x8000) >> shift[0]),
                u64::from((ep.e[0][1] ^ 0x8000) >> shift[0]),
                u64::from((ep.e[0][2] ^ 0x8000) >> shift[0]),
            ],
            [
                u64::from((ep.e[1][0] ^ 0x8000) >> shift[1]),
                u64::from((ep.e[1][1] ^ 0x8000) >> shift[2]),
                u64::from((ep.e[1][2] ^ 0x8000) >> shift[3]),
            ],
            [
                u64::from((ep.e[2][0] ^ 0x8000) >> shift[1]),
                u64::from((ep.e[2][1] ^ 0x8000) >> shift[2]),
                u64::from((ep.e[2][2] ^ 0x8000) >> shift[3]),
            ],
            [
                u64::from((ep.e[3][0] ^ 0x8000) >> shift[1]),
                u64::from((ep.e[3][1] ^ 0x8000) >> shift[2]),
                u64::from((ep.e[3][2] ^ 0x8000) >> shift[3]),
            ],
        ];
        let (code, code_len) = BC6_CODE[usize::from(mode)];
        let mut w = Bits {
            lo: code,
            hi: 0,
            at: code_len,
        };
        let part = s[31] & 31;
        for run in BC6_LAYOUT[usize::from(mode)] {
            if run.ch == 3 {
                w.put_unmasked(u64::from(part), 5);
            } else {
                w.put(
                    f[usize::from(run.ep)][usize::from(run.ch)] >> run.first,
                    u32::from(run.len),
                );
            }
        }
        // In all BC6H modes 1..=14, `w.at` is 82 (two-subset) or 65 (one-subset),
        // so every index lands strictly in `w.hi`.
        let anchor_mask = if two {
            1u16 | (1u16 << ANCHOR2[usize::from(part)])
        } else {
            1u16
        };
        let bias = 1u16 << (bits - 1);
        let bits_u32 = u32::from(bits);
        let mut hi = w.hi;
        let mut sh = w.at - 64;
        for p in 0..16usize {
            let n = bits_u32 - u32::from((anchor_mask >> p) & 1);
            let v = u64::from((ix.ix[p] as u16).wrapping_add(bias)) & ((1u64 << n) - 1);
            hi |= v << sh;
            sh += n;
        }
        w.hi = hi;
        w.write_to(block);
    }
    Ok(())
}

#[inline(always)]
fn decode_bc6_with(
    src: &[u8],
    dst: &mut [u8],
    t: &Tables,
    history: &mut [(Bc6Ep, Bc6Ix); HISTORY],
) -> Result<(), Error> {
    let mut lanes = [Lane::new(dst.len() / 16 * 2); 16];
    let mut src_pos = 0usize;
    let mut strip_buf = [[0u8; 32]; STRIP];
    let mut block_base = 0usize;

    for out_strip in dst.chunks_mut(STRIP * 16) {
        let n = out_strip.len() / 16;
        let recs = &mut strip_buf[..n];
        lanes_strip::<16, 2, 32>(t, &BC6_WIDTHS, &mut lanes, src, &mut src_pos, recs)?;
        reconstruct_bc6_strip(recs, out_strip, block_base, history, t)?;
        block_base += n;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 2-stage strip pipeline (Stage A: rANS lanes_strip, Stage B: BC reconstruct)
// ---------------------------------------------------------------------------

const PIPE_SLOTS: usize = 4;

struct StripPipe<const STRIDE: usize> {
    slots: [std::sync::Mutex<Box<[[u8; STRIDE]; STRIP]>>; PIPE_SLOTS],
    lens: [std::sync::atomic::AtomicUsize; PIPE_SLOTS],
    produced: std::sync::atomic::AtomicUsize,
    consumed: std::sync::atomic::AtomicUsize,
    producer_done: std::sync::atomic::AtomicBool,
    consumer_abort: std::sync::atomic::AtomicBool,
    consumer_err: std::sync::Mutex<Option<Error>>,
    stage_b_done: (std::sync::Mutex<bool>, std::sync::Condvar),
}

impl<const STRIDE: usize> StripPipe<STRIDE> {
    fn new() -> Self {
        Self {
            slots: std::array::from_fn(|_| {
                let boxed: Box<[[u8; STRIDE]; STRIP]> = match vec![[0u8; STRIDE]; STRIP]
                    .into_boxed_slice()
                    .try_into()
                {
                    Ok(b) => b,
                    Err(_) => unreachable!(),
                };
                std::sync::Mutex::new(boxed)
            }),
            lens: std::array::from_fn(|_| std::sync::atomic::AtomicUsize::new(0)),
            produced: std::sync::atomic::AtomicUsize::new(0),
            consumed: std::sync::atomic::AtomicUsize::new(0),
            producer_done: std::sync::atomic::AtomicBool::new(false),
            consumer_abort: std::sync::atomic::AtomicBool::new(false),
            consumer_err: std::sync::Mutex::new(None),
            stage_b_done: (std::sync::Mutex::new(false), std::sync::Condvar::new()),
        }
    }

    fn signal_stage_b_done(&self) {
        self.consumer_abort.store(true, std::sync::atomic::Ordering::Release);
        let mut done = self.stage_b_done.0.lock().unwrap_or_else(|e| e.into_inner());
        *done = true;
        self.stage_b_done.1.notify_all();
    }

    fn wait_stage_b_done(&self) {
        let mut done = self.stage_b_done.0.lock().unwrap_or_else(|e| e.into_inner());
        while !*done {
            done = self.stage_b_done.1.wait(done).unwrap_or_else(|e| e.into_inner());
        }
    }
}

struct StageBDoneSignal<const STRIDE: usize>(std::sync::Arc<StripPipe<STRIDE>>);

impl<const STRIDE: usize> Drop for StageBDoneSignal<STRIDE> {
    fn drop(&mut self) {
        self.0.signal_stage_b_done();
    }
}

struct StageBJoinGuard<const STRIDE: usize> {
    pipe: std::sync::Arc<StripPipe<STRIDE>>,
    dispatched: bool,
}

impl<const STRIDE: usize> Drop for StageBJoinGuard<STRIDE> {
    fn drop(&mut self) {
        if self.dispatched {
            self.pipe.producer_done.store(true, std::sync::atomic::Ordering::Release);
            self.pipe.consumer_abort.store(true, std::sync::atomic::Ordering::Release);
            self.pipe.wait_stage_b_done();
        }
    }
}

/// Runs Stage A (`lanes_strip`) on the calling thread while Stage B (`run_stage_b`)
/// runs concurrently on a helper worker accepted by `try_dispatch`.
///
/// Safety of raw pointers to `dst` and `tables` inside Stage B: `StageBJoinGuard`
/// unconditionally blocks until Stage B drops its `StageBDoneSignal` before this
/// function can return (on `Ok`, `Err`, or unwind). Stage A never touches `dst`.
fn run_strip_pipeline<const LANES: usize, const PER: usize, const STRIDE: usize, const BLOCK: usize, F, B>(
    widths: &[u8; LANES],
    src: &[u8],
    dst: &mut [u8],
    tables: &Tables,
    try_dispatch: F,
    fallback: impl FnOnce(&[u8], &mut [u8], &Tables) -> Result<(), Error>,
    run_stage_b: B,
) -> Result<(), Error>
where
    F: FnOnce(Box<dyn FnOnce() + Send>) -> Result<(), Box<dyn FnOnce() + Send>>,
    B: FnOnce(&StripPipe<STRIDE>, &mut [u8], &Tables) -> Result<(), Error> + Send + 'static,
{
    use std::sync::atomic::Ordering::{Acquire, Release};

    let pipe = std::sync::Arc::new(StripPipe::<STRIDE>::new());
    let pipe_b = std::sync::Arc::clone(&pipe);
    let dst_addr = dst.as_mut_ptr() as usize;
    let dst_len = dst.len();
    let tables_addr = std::ptr::from_ref(tables) as usize;

    let task: Box<dyn FnOnce() + Send> = Box::new(move || {
        let _signal = StageBDoneSignal(std::sync::Arc::clone(&pipe_b));
        // SAFETY: `StageBJoinGuard` in the caller guarantees `dst` and `tables`
        // outlive `_signal` (which is dropped only when this closure exits), and
        // Stage A never reads or writes `dst`.
        let (out_slice, tbl_ref) = unsafe {
            (
                std::slice::from_raw_parts_mut(dst_addr as *mut u8, dst_len),
                &*(tables_addr as *const Tables),
            )
        };
        if let Err(e) = run_stage_b(&pipe_b, out_slice, tbl_ref) {
            *pipe_b.consumer_err.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
            pipe_b.consumer_abort.store(true, Release);
        }
    });

    if try_dispatch(task).is_err() {
        return fallback(src, dst, tables);
    }

    let mut guard = StageBJoinGuard {
        pipe: std::sync::Arc::clone(&pipe),
        dispatched: true,
    };

    let total_blocks = dst_len / BLOCK;
    let mut lanes = [Lane::new(total_blocks * PER); LANES];
    let mut src_pos = 0usize;
    let mut strip_idx = 0usize;
    let mut remaining = total_blocks;
    let mut stage_a_err: Option<Error> = None;

    while remaining > 0 {
        let n = remaining.min(STRIP);
        let mut spins = 0u32;
        while strip_idx.saturating_sub(pipe.consumed.load(Acquire)) >= PIPE_SLOTS {
            if pipe.consumer_abort.load(Acquire) {
                break;
            }
            if spins < 64 {
                std::hint::spin_loop();
                spins += 1;
            } else {
                std::thread::yield_now();
            }
        }
        if pipe.consumer_abort.load(Acquire) {
            break;
        }
        let slot_idx = strip_idx & (PIPE_SLOTS - 1);
        let res = {
            let mut slot = pipe.slots[slot_idx].lock().unwrap_or_else(|e| e.into_inner());
            lanes_strip::<LANES, PER, STRIDE>(tables, widths, &mut lanes, src, &mut src_pos, &mut slot[..n])
        };
        if let Err(e) = res {
            stage_a_err = Some(e);
            break;
        }
        pipe.lens[slot_idx].store(n, Release);
        strip_idx += 1;
        pipe.produced.store(strip_idx, Release);
        remaining -= n;
    }

    // Tell Stage B no more strips will arrive, then wait for it to finish cleanly.
    pipe.producer_done.store(true, Release);
    if stage_a_err.is_some() {
        pipe.consumer_abort.store(true, Release);
    }
    pipe.wait_stage_b_done();
    guard.dispatched = false;

    if let Some(e) = stage_a_err {
        return Err(e);
    }
    if let Some(e) = pipe.consumer_err.lock().unwrap_or_else(|e| e.into_inner()).take() {
        return Err(e);
    }
    Ok(())
}

#[inline(always)]
fn consume_strips<const STRIDE: usize, const BLOCK: usize>(
    pipe: &StripPipe<STRIDE>,
    dst: &mut [u8],
    mut f: impl FnMut(&[[u8; STRIDE]], &mut [u8], usize) -> Result<(), Error>,
) -> Result<(), Error> {
    use std::sync::atomic::Ordering::{Acquire, Release};

    let mut strip_idx = 0usize;
    let mut block_base = 0usize;
    for out_strip in dst.chunks_mut(STRIP * BLOCK) {
        let mut spins = 0u32;
        while strip_idx >= pipe.produced.load(Acquire) {
            if pipe.consumer_abort.load(Acquire) {
                return Ok(());
            }
            if pipe.producer_done.load(Acquire) && strip_idx >= pipe.produced.load(Acquire) {
                return Ok(());
            }
            if spins < 64 {
                std::hint::spin_loop();
                spins += 1;
            } else {
                std::thread::yield_now();
            }
        }
        let slot_idx = strip_idx & (PIPE_SLOTS - 1);
        let n = pipe.lens[slot_idx].load(Acquire);
        {
            let slot = pipe.slots[slot_idx].lock().unwrap_or_else(|e| e.into_inner());
            f(&slot[..n], out_strip, block_base)?;
        }
        strip_idx += 1;
        pipe.consumed.store(strip_idx, Release);
        block_base += n;
    }
    Ok(())
}

fn decode_bc1_pipelined<F>(src: &[u8], dst: &mut [u8], t: &Tables, try_dispatch: F) -> Result<(), Error>
where
    F: FnOnce(Box<dyn FnOnce() + Send>) -> Result<(), Box<dyn FnOnce() + Send>>,
{
    run_strip_pipeline::<12, 1, 12, 8, _, _>(
        &BC1_WIDTHS,
        src,
        dst,
        t,
        try_dispatch,
        decode_bc1,
        |pipe, out, tables| {
            let mut history = [Bc1Entry::default(); HISTORY];
            consume_strips::<12, 8>(pipe, out, |recs, strip, base| {
                reconstruct_bc1_strip(recs, strip, base, &mut history, tables);
                Ok(())
            })
        },
    )
}

fn decode_bc2_pipelined<F>(src: &[u8], dst: &mut [u8], t: &Tables, try_dispatch: F) -> Result<(), Error>
where
    F: FnOnce(Box<dyn FnOnce() + Send>) -> Result<(), Box<dyn FnOnce() + Send>>,
{
    run_strip_pipeline::<15, 2, 30, 16, _, _>(
        &BC2_WIDTHS,
        src,
        dst,
        t,
        try_dispatch,
        decode_bc2,
        |pipe, out, _tables| {
            let zero = ([0u8; 16], [0u8; 6], [0u8; 16]);
            let mut history = [zero; HISTORY];
            consume_strips::<30, 16>(pipe, out, |recs, strip, base| {
                reconstruct_bc2_strip(recs, strip, base, &mut history);
                Ok(())
            })
        },
    )
}

fn decode_bc3_pipelined<F>(src: &[u8], dst: &mut [u8], t: &Tables, try_dispatch: F) -> Result<(), Error>
where
    F: FnOnce(Box<dyn FnOnce() + Send>) -> Result<(), Box<dyn FnOnce() + Send>>,
{
    run_strip_pipeline::<12, 2, 24, 16, _, _>(
        &BC3_WIDTHS,
        src,
        dst,
        t,
        try_dispatch,
        decode_bc3,
        |pipe, out, tables| {
            let mut history = [Bc3Entry::default(); HISTORY];
            consume_strips::<24, 16>(pipe, out, |recs, strip, base| {
                reconstruct_bc3_strip(recs, strip, base, &mut history, tables);
                Ok(())
            })
        },
    )
}

fn decode_bc4_pipelined<F>(src: &[u8], dst: &mut [u8], t: &Tables, try_dispatch: F) -> Result<(), Error>
where
    F: FnOnce(Box<dyn FnOnce() + Send>) -> Result<(), Box<dyn FnOnce() + Send>>,
{
    run_strip_pipeline::<12, 1, 12, 8, _, _>(
        &BC4_WIDTHS,
        src,
        dst,
        t,
        try_dispatch,
        decode_bc4,
        |pipe, out, tables| {
            let mut history = [Bc4Entry::default(); HISTORY];
            consume_strips::<12, 8>(pipe, out, |recs, strip, base| {
                reconstruct_bc4_strip(recs, strip, base, &mut history, tables);
                Ok(())
            })
        },
    )
}

fn decode_bc5_pipelined<F>(src: &[u8], dst: &mut [u8], t: &Tables, try_dispatch: F) -> Result<(), Error>
where
    F: FnOnce(Box<dyn FnOnce() + Send>) -> Result<(), Box<dyn FnOnce() + Send>>,
{
    run_strip_pipeline::<12, 2, 24, 16, _, _>(
        &BC5_WIDTHS,
        src,
        dst,
        t,
        try_dispatch,
        decode_bc5,
        |pipe, out, tables| {
            let mut history = [Bc5Entry::default(); HISTORY];
            consume_strips::<24, 16>(pipe, out, |recs, strip, base| {
                reconstruct_bc5_strip(recs, strip, base, &mut history, tables);
                Ok(())
            })
        },
    )
}

fn decode_bc6_pipelined<F>(src: &[u8], dst: &mut [u8], t: &Tables, try_dispatch: F) -> Result<(), Error>
where
    F: FnOnce(Box<dyn FnOnce() + Send>) -> Result<(), Box<dyn FnOnce() + Send>>,
{
    run_strip_pipeline::<16, 2, 32, 16, _, _>(
        &BC6_WIDTHS,
        src,
        dst,
        t,
        try_dispatch,
        decode_bc6,
        |pipe, out, tables| {
            BC6_HISTORY.with_borrow_mut(|history| {
                let history: &mut [(Bc6Ep, Bc6Ix); HISTORY] = history;
                consume_strips::<32, 16>(pipe, out, |recs, strip, base| {
                    reconstruct_bc6_strip(recs, strip, base, history, tables)
                })
            })
        },
    )
}

fn decode_bc7_pipelined<F>(src: &[u8], dst: &mut [u8], t: &Tables, try_dispatch: F) -> Result<(), Error>
where
    F: FnOnce(Box<dyn FnOnce() + Send>) -> Result<(), Box<dyn FnOnce() + Send>>,
{
    run_strip_pipeline::<16, 2, 32, 16, _, _>(
        &BC7_WIDTHS,
        src,
        dst,
        t,
        try_dispatch,
        decode_bc7,
        |pipe, out, tables| {
            BC7_HISTORY.with_borrow_mut(|history| {
                let history: &mut [(Bc7Ep, Bc7Ix); HISTORY] = history;
                consume_strips::<32, 16>(pipe, out, |recs, strip, base| {
                    reconstruct_bc7_strip(recs, strip, base, history, tables)
                })
            })
        },
    )
}

