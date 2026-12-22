//! Texture layouts of the console GPU (RDNA2, GFX10.3): a texture's size and
//! alignment, where each mip and array slice starts, the address of each
//! element, and copies between tiled memory and linear rows.
//!
//! Units: an element is a texel, or a 4x4 block of a block-compressed
//! format. Mips of one array slice (or one depth slab of a thick 3D texture)
//! are stored together, smallest first: the mip tail (the small mips sharing
//! one block) at offset 0, mip 0 last.
//!
//! The algorithm follows AMD's address library (addrlib), as shipped in Mesa
//! under `src/amd/addrlib`: block dimensions, mip placement and mip tails
//! from `gfx10addrlib.cpp` and `addrlib2.cpp`
//! (`ComputeSurfaceInfoMacroTiled`, `ComputeThinBlockDimension`,
//! `GetMipTailDim`, `GetMaxNumMipsInTail`, `HwlComputeSurfaceInfoLinear`,
//! `ComputeSurfaceAddrFromCoordMacroTiled`), and the 256-byte micro tile
//! patterns in `MICRO` from `gfx10SwizzlePattern.h` (the RB+ tables, as on
//! RDNA2). addrlib carries this notice:
//!
//! Copyright (C) 2007-2026 Advanced Micro Devices, Inc. All rights reserved.
//! SPDX-License-Identifier: MIT
//!
//! Permission is hereby granted, free of charge, to any person obtaining a
//! copy of this software and associated documentation files (the
//! "Software"), to deal in the Software without restriction, including
//! without limitation the rights to use, copy, modify, merge, publish,
//! distribute, sublicense, and/or sell copies of the Software, and to permit
//! persons to whom the Software is furnished to do so, subject to the
//! following conditions: the above copyright notice and this permission
//! notice shall be included in all copies or substantial portions of the
//! Software. THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
//! EXPRESS OR IMPLIED.

use std::sync::{LazyLock, OnceLock};

fn env_flag_default_on(primary: &str, alias: &str) -> bool {
    let is_off = |k: &str| {
        std::env::var(k).is_ok_and(|v| {
            matches!(
                v.trim(),
                "0" | "false" | "off" | "no" | "FALSE" | "OFF" | "NO"
            )
        })
    };
    !(is_off(primary) || is_off(alias))
}

/// `XIAOHU_DETILE_SIMD` / `VICTORY_DETILE_SIMD` (default ON; `=0` forces the
/// portable 16-byte strip path): AVX2 multi-column strip transpose kernels for
/// `Layout::detile` and `Layout::tile`.
fn detile_simd_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_flag_default_on("XIAOHU_DETILE_SIMD", "VICTORY_DETILE_SIMD"))
}

/// `XIAOHU_DETILE_TAIL_FAST` / `VICTORY_DETILE_TAIL_FAST` (default ON; `=0`
/// restores the thread-local run-discovery tail path): zero-TLS mip-tail path
/// reusing `SwizzleTable` strips and fixed-size small-run copies.
fn detile_tail_fast_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| env_flag_default_on("XIAOHU_DETILE_TAIL_FAST", "VICTORY_DETILE_TAIL_FAST"))
}

/// `XIAOHU_DETILE_LINEAR_FAST` / `VICTORY_DETILE_LINEAR_FAST` (default OFF; `=1`
/// enables single-call bulk copy for tightly-packed `Swizzle::LINEAR` slices):
/// kept opt-in because single multi-MiB `memcpy` crosses MSVC `VCRUNTIME140`
/// ERMS/NT thresholds (0.45x on 2 MiB cached linear R8 vs row-by-row AVX2).
fn detile_linear_fast_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let is_on = |k: &str| {
            std::env::var(k).is_ok_and(|v| {
                matches!(
                    v.trim(),
                    "1" | "true" | "on" | "yes" | "TRUE" | "ON" | "YES"
                )
            })
        };
        is_on("XIAOHU_DETILE_LINEAR_FAST") || is_on("VICTORY_DETILE_LINEAR_FAST")
    })
}

#[derive(Clone, Copy)]
struct WalkOpts {
    simd: bool,
    tail_fast: bool,
    linear_fast: bool,
}

impl WalkOpts {
    #[inline]
    fn from_env() -> Self {
        Self {
            simd: detile_simd_enabled(),
            tail_fast: detile_tail_fast_enabled(),
            linear_fast: detile_linear_fast_enabled(),
        }
    }
}

/// A swizzle mode, by its hardware number (addrlib's `ADDR_SW_*` order).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Swizzle(pub u32);

impl Swizzle {
    pub const LINEAR: Swizzle = Swizzle(0);
    pub const SW_256B_S: Swizzle = Swizzle(1);
    pub const SW_256B_D: Swizzle = Swizzle(2);
    pub const SW_4KB_S: Swizzle = Swizzle(5);
    pub const SW_4KB_D: Swizzle = Swizzle(6);
    pub const SW_64KB_S: Swizzle = Swizzle(9);
    pub const SW_64KB_D: Swizzle = Swizzle(10);
    pub const SW_64KB_S_T: Swizzle = Swizzle(17);
    pub const SW_64KB_D_T: Swizzle = Swizzle(18);
    pub const SW_4KB_S_X: Swizzle = Swizzle(21);
    pub const SW_4KB_D_X: Swizzle = Swizzle(22);
    pub const SW_4KB_R_X: Swizzle = Swizzle(23);
    pub const SW_64KB_Z_X: Swizzle = Swizzle(24);
    pub const SW_64KB_S_X: Swizzle = Swizzle(25);
    pub const SW_64KB_D_X: Swizzle = Swizzle(26);
    pub const SW_64KB_R_X: Swizzle = Swizzle(27);

    /// log2 of the block size in bytes (0 for linear); `None` for modes
    /// GFX10 does not have.
    pub fn block_log2(self) -> Option<u32> {
        Some(match self.0 {
            0 => 0,
            1 | 2 => 8,
            5 | 6 | 21..=23 => 12,
            9 | 10 | 17 | 18 | 24..=27 => 16,
            _ => return None,
        })
    }

    fn standard(self) -> bool {
        matches!(self.0, 1 | 5 | 9 | 17 | 21 | 25)
    }

    fn display(self) -> bool {
        matches!(self.0, 2 | 6 | 10 | 18 | 22 | 26)
    }

    fn z_order(self) -> bool {
        self.0 == 24
    }

    /// Pipe and bank XOR modes (`_T`, `_X`): their addresses depend on the
    /// GPU's pipe configuration.
    pub fn xor(self) -> bool {
        self.0 >= 16
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dimension {
    Tex1d,
    Tex2d,
    Tex3d,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The description makes no texture (zero size, bad element size, a
    /// mode this dimension cannot use, too many mips).
    Invalid,
    /// A valid layout whose addressing is not implemented here.
    Unsupported,
    /// A buffer is smaller than the layout or the rows need.
    TooSmall,
}

/// One plane of a texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Desc {
    pub dimension: Dimension,
    /// In texels.
    pub width: u32,
    pub height: u32,
    /// Depth of a 3D texture, else the array size.
    pub depth: u32,
    pub mips: u32,
    /// 1, 2, 4, 8 or 16.
    pub element_bytes: u32,
    /// Texels per element side: 1, or 4 for block compression.
    pub block: u32,
    pub samples: u32,
    pub swizzle: Swizzle,
}

/// Elements along one side of mip `mip`, as data and copies see it: texels
/// halve rounding down (to at least 1), then round up to whole elements.
fn dim(texels: u32, mip: u32, block: u32) -> u32 {
    (texels >> mip).max(1).div_ceil(block)
}

/// Elements along one side of mip `mip` for placement (padding, tail,
/// offsets): addrlib halves mip 0's elements rounding up, which can be one
/// more than [`dim`] for odd sizes.
fn padded_dim(texels: u32, mip: u32, block: u32) -> u32 {
    texels.max(1).div_ceil(block).div_ceil(1 << mip)
}

/// Where one mip lives inside a slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mip {
    /// Size in elements (depth 1 unless the texture is 3D).
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// Padded size in elements: whole blocks, or the tail's share of one.
    pub pitch: u32,
    pub rows: u32,
    pub depth_pitch: u32,
    /// Byte offset of its first block in the slice (0 in the tail).
    pub offset: u64,
    /// In the mip tail: byte offset inside the tail block and the element
    /// position the mip starts at.
    pub tail: Option<Tail>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tail {
    pub offset: u32,
    pub x: u32,
    pub y: u32,
    pub z: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub desc: Desc,
    /// Block dimensions in elements (linear: the pitch alignment, 1, 1).
    pub block: [u32; 3],
    /// `log2(block[i])` cached for shift/mask coordinate math.
    block_log2: [u8; 3],
    /// 3D blocks span `block[2]` depth slices (GFX10 3D `S` and `D` modes).
    pub thick: bool,
    /// Array slices, depth slabs of `block[2]` slices (thick), or depth
    /// slices (thin and linear 3D).
    pub slices: u32,
    /// Bytes of one slice: its whole mip chain.
    pub slice_size: u64,
    pub size: u64,
    pub alignment: u64,
    /// The first mip in the tail; `mips.len()` without one.
    pub first_tail_mip: u32,
    pub mips: Vec<Mip>,
    /// Precomputed block-local byte offsets and strip plan; `None` for linear
    /// and unsupported modes.
    table: Option<TableRef>,
}

/// Coalesced multi-row strip geometry inside a macro-tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StripKind {
    /// 4 consecutive rows × 16 bytes form one contiguous 64-byte cache line
    /// (all 5 thin Standard `_S` element sizes, plus 2B and 4B Display `_D`).
    Rows4x16,
    /// 2 consecutive rows × 32 bytes form one contiguous 64-byte cache line
    /// (16B Display `_D`).
    Rows2x32,
    /// 2 consecutive rows × 16 bytes form one contiguous 32-byte chunk
    /// (8B Display `_D`).
    Rows2x16,
    /// One row at a time in `run_bytes` chunks.
    SingleRow,
}

/// Precomputed per-axis byte offsets and macro-tile copy plan for one
/// `(kind, element_log2, block_log2)` combination.
struct SwizzleTable {
    /// Byte offsets inside a block for coordinates along X, Y, and Z.
    axes: [Box<[u32]>; 3],
    /// Contiguous X run length in bytes (`4`, `8`, `16`, or `32`).
    run_bytes: usize,
    /// Elements per contiguous X run.
    run_elems: usize,
    /// Aligned X run byte offsets inside a macro-tile divided by `run_bytes`.
    col_runs: Box<[u16]>,
    /// Aligned X run byte offsets inside a macro-tile divided by 64 (`Rows4x16`,
    /// `Rows2x32`) or 32 (`Rows2x16`); empty for `SingleRow`.
    col_strips: Box<[u16]>,
    strip: StripKind,
    /// True when `col_strips` forms aligned groups of 4 consecutive strips
    /// (`[b, b+1, b+2, b+3]`, `b % 4 == 0`) and every strip-aligned Y offset
    /// is also a multiple of `4 * strip_bytes` (so 4 strip columns read/write
    /// one contiguous 256 B or 128 B micro-tile).
    strips_contig4: bool,
}

#[derive(Clone, Copy)]
struct TableRef(&'static SwizzleTable);

impl PartialEq for TableRef {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.0, other.0)
    }
}

impl Eq for TableRef {}

impl std::fmt::Debug for TableRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SwizzleTable")
            .field("run_bytes", &self.0.run_bytes)
            .field("strip", &self.0.strip)
            .finish()
    }
}

impl SwizzleTable {
    fn build(kind: usize, element_log2: u32, block_log2: u32) -> Self {
        let axes =
            pattern(kind, element_log2, block_log2).map(|bits| spread(&bits).into_boxed_slice());
        let elem_bytes = 1usize << element_log2;
        let bw = axes[0].len();
        let bh = axes[1].len();
        let mut run_elems = 1usize;
        while run_elems * 2 <= bw && axes[0][run_elems] as usize == run_elems * elem_bytes {
            run_elems *= 2;
        }
        let mut run_bytes = run_elems * elem_bytes;
        let runs_valid = run_bytes.is_power_of_two()
            && matches!(run_bytes, 4 | 8 | 16 | 32)
            && bw.is_multiple_of(run_elems)
            && (0..bw / run_elems).all(|c| {
                let base = axes[0][c * run_elems];
                (base as usize).is_multiple_of(run_bytes)
                    && (0..run_elems)
                        .all(|k| axes[0][c * run_elems + k] == base + (k * elem_bytes) as u32)
            })
            && axes[1]
                .iter()
                .all(|&o| (o as usize).is_multiple_of(run_bytes))
            && axes[2]
                .iter()
                .all(|&o| (o as usize).is_multiple_of(run_bytes));
        if !runs_valid {
            run_elems = 1;
            run_bytes = elem_bytes;
        }
        let col_runs: Box<[u16]> = (0..bw / run_elems)
            .map(|c| (axes[0][c * run_elems] as usize / run_bytes) as u16)
            .collect();

        let matches_strip = |rows: usize, strip_bytes: usize| {
            runs_valid
                && run_bytes * rows == strip_bytes
                && bh >= rows
                && bh.is_multiple_of(rows)
                && axes[0]
                    .iter()
                    .step_by(run_elems)
                    .all(|&o| (o as usize).is_multiple_of(strip_bytes))
                && (0..bh).step_by(rows).all(|y| {
                    let base = axes[1][y];
                    (base as usize).is_multiple_of(strip_bytes)
                        && (1..rows).all(|k| axes[1][y + k] == base + (k * run_bytes) as u32)
                })
        };
        let (strip, strip_div) = if run_bytes == 16 && matches_strip(4, 64) {
            (StripKind::Rows4x16, 64)
        } else if run_bytes == 32 && matches_strip(2, 64) {
            (StripKind::Rows2x32, 64)
        } else if run_bytes == 16 && matches_strip(2, 32) {
            (StripKind::Rows2x16, 32)
        } else {
            (StripKind::SingleRow, 0)
        };
        let col_strips: Box<[u16]> = if strip_div != 0 {
            (0..bw / run_elems)
                .map(|c| (axes[0][c * run_elems] as usize / strip_div) as u16)
                .collect()
        } else {
            Box::from([])
        };
        let strip_rows = match strip {
            StripKind::Rows4x16 => 4,
            StripKind::Rows2x32 | StripKind::Rows2x16 => 2,
            StripKind::SingleRow => 0,
        };
        let strips_contig4 = strip_div != 0
            && col_strips.len() >= 4
            && col_strips.len().is_multiple_of(4)
            && col_strips.chunks_exact(4).all(|c| {
                c[0].is_multiple_of(4)
                    && c[1] == c[0] + 1
                    && c[2] == c[0] + 2
                    && c[3] == c[0] + 3
            })
            && (0..bh)
                .step_by(strip_rows)
                .all(|y| (axes[1][y] as usize).is_multiple_of(strip_div * 4));
        Self {
            axes,
            run_bytes,
            run_elems,
            col_runs,
            col_strips,
            strip,
            strips_contig4,
        }
    }
}

/// All 3 kinds × 5 element sizes × 3 block sizes (256 B, 4 KiB, 64 KiB).
static SWIZZLE_TABLES: LazyLock<[[[SwizzleTable; 3]; 5]; 3]> = LazyLock::new(|| {
    std::array::from_fn(|kind| {
        std::array::from_fn(|elem_log2| {
            std::array::from_fn(|block_idx| {
                SwizzleTable::build(kind, elem_log2 as u32, 8 + 4 * block_idx as u32)
            })
        })
    })
});

fn swizzle_table(kind: usize, element_log2: u32, block_log2: u32) -> TableRef {
    let block_idx = ((block_log2 - 8) / 4) as usize;
    TableRef(&SWIZZLE_TABLES[kind][element_log2 as usize][block_idx])
}

/// Micro tile (256 bytes) patterns by log2 of the element size: for each
/// address bit, the element coordinate bit it takes (`x0`, `y1`, `z0`...),
/// `--` for the bits inside an element. Thin `S`, thin `D`, thick `S`
/// (also the `D` 3D modes). From addrlib's `GFX10_SW_256_S_RBPLUS`,
/// `GFX10_SW_256_D_RBPLUS` and `GFX10_SW_4K_S3_RBPLUS` patterns; the larger
/// blocks add bits Y, X (thin) or Y, X, Z (thick) in turn.
const MICRO: [[&[u8; 16]; 5]; 3] = [
    [
        b"x0x1x2x3y0y1y2y3",
        b"--x0x1x2y0y1y2x3",
        b"----x0x1y0y1y2x2",
        b"------x0y0y1x1x2",
        b"--------y0y1x0x1",
    ],
    [
        b"x0x1x2y1y0y2x3y3",
        b"--x0x1x2y0y1y2x3",
        b"----x0x1y0y1x2y2",
        b"------x0y0x1x2y1",
        b"--------x0y0x1y1",
    ],
    [
        b"x0x1z0y0z1y1x2z2",
        b"--x0z0y0z1y1x1z2",
        b"----x0y0z0y1x1z1",
        b"------x0z0y0x1z1",
        b"--------z0y0x0z1",
    ],
];

/// For each axis, the address bit each coordinate bit lands on.
fn pattern(kind: usize, element_log2: u32, block_log2: u32) -> [Vec<u32>; 3] {
    let mut axes: [Vec<u32>; 3] = Default::default();
    let micro = MICRO[kind][element_log2 as usize];
    for bit in 0..8u32 {
        let (axis, index) = (micro[2 * bit as usize], micro[2 * bit as usize + 1]);
        let axis = match axis {
            b'x' => 0,
            b'y' => 1,
            b'z' => 2,
            _ => continue,
        };
        let index = usize::from(index - b'0');
        let to = &mut axes[axis];
        if to.len() <= index {
            to.resize(index + 1, 0);
        }
        to[index] = bit;
    }
    let order: &[usize] = if kind == 2 { &[1, 0, 2] } else { &[1, 0] };
    for (bit, axis) in (8..block_log2).zip(order.iter().cycle()) {
        axes[*axis].push(bit);
    }
    axes
}

/// Byte offsets inside a block for coordinates 0..2^bits of one axis.
fn spread(bits: &[u32]) -> Vec<u32> {
    (0..1u32 << bits.len())
        .map(|c| {
            bits.iter()
                .enumerate()
                .map(|(i, &to)| ((c >> i) & 1) << to)
                .sum()
        })
        .collect()
}

const MAX_MIPS: u32 = 16;

/// D3D12_REQ_TEXTURE1D_U_DIMENSION / D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION.
/// Array and 3D limits are smaller. These bounds also keep layout arithmetic
/// within `u64` (and its `u32` steps), which unchecked title values could overflow.
const MAX_EXTENT: u32 = 1 << 14;
// D3D12_REQ_TEXTURE1D_ARRAY_AXIS_DIMENSION / D3D12_REQ_TEXTURE2D_ARRAY_AXIS_DIMENSION.
// D3D12_REQ_TEXTURE3D_U_V_OR_W_DIMENSION has the same 2048 limit.
const MAX_ARRAY_SIZE: u32 = 1 << 11;
const MAX_3D_EXTENT: u32 = 1 << 11;

/// 256-byte micro tile dimensions by log2 element size, 2D and 3D.
const BLOCK_256_2D: [[u32; 2]; 5] = [[16, 16], [16, 8], [8, 8], [8, 4], [4, 4]];
const BLOCK_256_3D: [[u32; 3]; 5] = [[8, 4, 8], [4, 4, 8], [4, 4, 4], [4, 2, 4], [2, 2, 4]];
const BLOCK_1K_3D: [[u32; 3]; 5] = [[16, 8, 8], [8, 8, 8], [8, 8, 4], [8, 4, 4], [4, 4, 4]];

#[inline]
const fn align_up_pow2(value: u32, align: u32) -> u32 {
    let mask = align - 1;
    (value + mask) & !mask
}

impl Layout {
    fn validate(d: &Desc) -> Result<u32, Error> {
        let block_log2 = d.swizzle.block_log2().ok_or(Error::Invalid)?;
        let dimensions_valid = match d.dimension {
            Dimension::Tex1d => {
                (1..=MAX_EXTENT).contains(&d.width)
                    && d.height == 1
                    && d.block == 1 // BC blocks are 4x4 texels and aren't valid for 1D textures.
                    && (1..=MAX_ARRAY_SIZE).contains(&d.depth)
            }
            Dimension::Tex2d => {
                (1..=MAX_EXTENT).contains(&d.width)
                    && (1..=MAX_EXTENT).contains(&d.height)
                    && (1..=MAX_ARRAY_SIZE).contains(&d.depth)
            }
            Dimension::Tex3d => {
                (1..=MAX_3D_EXTENT).contains(&d.width)
                    && (1..=MAX_3D_EXTENT).contains(&d.height)
                    && (1..=MAX_3D_EXTENT).contains(&d.depth)
            }
        };
        let max_dimension = match d.dimension {
            Dimension::Tex1d => d.width,
            Dimension::Tex2d => d.width.max(d.height),
            Dimension::Tex3d => d.width.max(d.height).max(d.depth),
        };
        let max_mips = 32 - max_dimension.max(1).leading_zeros();
        let valid = dimensions_valid
            && (1..=MAX_MIPS).contains(&d.mips)
            && d.mips <= max_mips
            && d.element_bytes.is_power_of_two()
            && d.element_bytes <= 16
            && matches!(d.block, 1 | 4)
            && d.samples.is_power_of_two()
            && d.samples <= 8
            && (d.samples == 1 || (d.dimension == Dimension::Tex2d && d.mips == 1))
            && (d.dimension != Dimension::Tex3d
                || matches!(d.swizzle.0, 0 | 5 | 9 | 17 | 21 | 24..=27));
        if !valid {
            return Err(Error::Invalid);
        }
        Ok(block_log2)
    }

    pub fn new(desc: &Desc) -> Result<Layout, Error> {
        let d = *desc;
        let block_log2 = Self::validate(&d)?;
        if block_log2 == 0 {
            Ok(Layout::linear(d))
        } else {
            Ok(Layout::tiled(d, block_log2))
        }
    }

    /// Allocation-free computation of `(size, alignment)` matching
    /// `Layout::new(desc).map(|l| (l.size, l.alignment))` bit-for-bit.
    pub fn footprint(desc: &Desc) -> Result<(u64, u64), Error> {
        let d = *desc;
        let block_log2 = Self::validate(&d)?;
        if block_log2 == 0 {
            let bpe = u64::from(d.element_bytes);
            let align = 256 / d.element_bytes;
            let mut offset = 0u64;
            for i in 0..d.mips {
                let h = padded_dim(d.height, i, d.block);
                let pitch = align_up_pow2(padded_dim(d.width, i, d.block), align);
                offset += u64::from(pitch) * u64::from(h) * bpe;
            }
            return Ok((offset * u64::from(d.depth), 256));
        }
        let element_log2 = d.element_bytes.trailing_zeros();
        let bpe = u64::from(d.element_bytes);
        let block_bytes = 1u64 << block_log2;
        let thick = d.dimension == Dimension::Tex3d && (d.swizzle.standard() || d.swizzle.display());
        let block = if thick {
            let amp = (block_log2 - 10) / 3;
            let rest = (block_log2 - 10) % 3;
            let b = BLOCK_1K_3D[element_log2 as usize];
            [b[0] << amp, b[1] << (amp + rest / 2), b[2] << (amp + u32::from(rest != 0))]
        } else {
            let samples_log2 = d.samples.trailing_zeros();
            let elements_log2 = block_log2 - element_log2 - samples_log2;
            let wide = samples_log2 & 1 == 0 || block_log2 & 1 != 0;
            let w = (elements_log2 + u32::from(wide)) / 2;
            [1 << w, 1 << (elements_log2 - w), 1]
        };
        let slices = align_up_pow2(d.depth, block[2]);
        // One slab's (thick) or one slice's whole chain, as `Layout::tiled`.
        let slice_size = if d.mips == 1 {
            let pitch = align_up_pow2(dim(d.width, 0, d.block), block[0]);
            let rows = align_up_pow2(dim(d.height, 0, d.block), block[1]);
            u64::from(pitch) * u64::from(rows) * bpe * u64::from(d.samples)
        } else {
            let mut tail_max = block;
            if thick {
                match block_log2 % 3 {
                    0 => tail_max[1] >>= 1,
                    1 => tail_max[0] >>= 1,
                    _ => tail_max[2] >>= 1,
                }
            } else {
                tail_max[0] >>= 1;
            }
            let effective = if thick { block_log2 - (block_log2 - 8) / 3 } else { block_log2 };
            let max_in_tail = match effective {
                8 => 0,
                9..=11 => 1 + (1 << (effective - 9)),
                _ => effective - 4,
            };
            let mut fixed = tail_max;
            if d.swizzle.z_order() && element_log2 <= 1 {
                let b = BLOCK_256_2D[element_log2 as usize];
                fixed[0] /= b[0] / BLOCK_256_2D[2][0];
                fixed[1] /= b[1] / BLOCK_256_2D[2][1];
            }
            let mut size_acc = 0u64;
            for i in 0..d.mips {
                let w = padded_dim(d.width, i, d.block);
                let h = padded_dim(d.height, i, d.block);
                // IsInMipTail: width, height and mip count only, also for
                // thick layouts.
                if w <= fixed[0] && h <= fixed[1] && d.mips - i <= max_in_tail {
                    size_acc += block_bytes / u64::from(block[2]);
                    break;
                }
                let pitch = align_up_pow2(w, block[0]);
                let rows = align_up_pow2(h, block[1]);
                size_acc += u64::from(pitch) * u64::from(rows) * bpe;
            }
            size_acc
        };
        // Each depth slab holds the whole chain (`Layout::tiled`).
        let slice_size = slice_size * u64::from(block[2]);
        Ok((slice_size * u64::from(slices / block[2]), block_bytes))
    }

    /// `HwlComputeSurfaceInfoLinear`: rows aligned to 256 bytes, mips packed
    /// smallest first, a 3D texture's depth slices each hold the chain.
    fn linear(d: Desc) -> Layout {
        let bpe = u64::from(d.element_bytes);
        let align = 256 / d.element_bytes;
        let three_d = d.dimension == Dimension::Tex3d;
        let mut mips = vec![];
        let mut offset = 0;
        for i in (0..d.mips).rev() {
            let h = padded_dim(d.height, i, d.block);
            let pitch = padded_dim(d.width, i, d.block).next_multiple_of(align);
            mips.push(Mip {
                width: dim(d.width, i, d.block),
                height: dim(d.height, i, d.block),
                depth: if three_d { dim(d.depth, i, 1) } else { 1 },
                pitch,
                rows: h,
                depth_pitch: if three_d { d.depth } else { 1 },
                offset,
                tail: None,
            });
            offset += u64::from(pitch) * u64::from(h) * bpe;
        }
        mips.reverse();
        Layout {
            desc: d,
            block: [align, 1, 1],
            block_log2: [align.trailing_zeros() as u8, 0, 0],
            thick: false,
            slices: d.depth,
            slice_size: offset,
            size: offset * u64::from(d.depth),
            alignment: 256,
            first_tail_mip: d.mips,
            mips,
            table: None,
        }
    }

    fn tiled(d: Desc, block_log2: u32) -> Layout {
        let element_log2 = d.element_bytes.trailing_zeros();
        let bpe = u64::from(d.element_bytes);
        let block_bytes = 1u64 << block_log2;
        let thick = d.dimension == Dimension::Tex3d && (d.swizzle.standard() || d.swizzle.display());
        let block = if thick {
            // ComputeThickBlockDimension
            let amp = (block_log2 - 10) / 3;
            let rest = (block_log2 - 10) % 3;
            let b = BLOCK_1K_3D[element_log2 as usize];
            [b[0] << amp, b[1] << (amp + rest / 2), b[2] << (amp + u32::from(rest != 0))]
        } else {
            // ComputeThinBlockDimension
            let samples_log2 = d.samples.trailing_zeros();
            let elements_log2 = block_log2 - element_log2 - samples_log2;
            let wide = samples_log2 & 1 == 0 || block_log2 & 1 != 0;
            let w = (elements_log2 + u32::from(wide)) / 2;
            [1 << w, 1 << (elements_log2 - w), 1]
        };
        let slices = align_up_pow2(d.depth, block[2]);
        let three_d = d.dimension == Dimension::Tex3d;
        // Mip depths placed by a thick layout (thin ones store depth as
        // slices).
        let mip_depth = |i: u32| if thick { padded_dim(d.depth, i, 1) } else { 1 };
        let depth_of = |i: u32| if three_d { dim(d.depth, i, 1) } else { 1 };
        let (width, height) = (|i| dim(d.width, i, d.block), |i| dim(d.height, i, d.block));
        let padded = |i| (padded_dim(d.width, i, d.block), padded_dim(d.height, i, d.block));
        let addressable = !d.swizzle.xor() && d.samples == 1;
        let table = addressable.then(|| {
            let kind = if thick {
                2
            } else {
                usize::from(d.swizzle.display())
            };
            swizzle_table(kind, element_log2, block_log2)
        });
        let mut mips = Vec::with_capacity(d.mips as usize);
        let mut first_tail_mip = d.mips;
        let mut slice_size = 0u64;
        if d.mips == 1 {
            let pitch = align_up_pow2(width(0), block[0]);
            let rows = align_up_pow2(height(0), block[1]);
            mips.push(Mip {
                width: width(0),
                height: height(0),
                depth: depth_of(0),
                pitch,
                rows,
                depth_pitch: if three_d { slices } else { 1 },
                offset: 0,
                tail: None,
            });
            slice_size = u64::from(pitch) * u64::from(rows) * bpe * u64::from(d.samples);
        } else {
            // GetMipTailDim: the largest mip the tail takes.
            let mut tail_max = block;
            if thick {
                match block_log2 % 3 {
                    0 => tail_max[1] >>= 1,
                    1 => tail_max[0] >>= 1,
                    _ => tail_max[2] >>= 1,
                }
            } else {
                tail_max[0] >>= 1;
            }
            // GetMaxNumMipsInTail; 256-byte blocks have no tail
            // (`ComputeSurfaceInfoMicroTiled`).
            let effective = if thick {
                block_log2 - (block_log2 - 8) / 3
            } else {
                block_log2
            };
            let max_in_tail = match effective {
                8 => 0,
                9..=11 => 1 + (1 << (effective - 9)),
                _ => effective - 4,
            };
            // dsMipmapHtileFix: 8- and 16-bit depth enter the tail as 32-bit.
            let mut fixed = tail_max;
            if d.swizzle.z_order() && element_log2 <= 1 {
                let b = BLOCK_256_2D[element_log2 as usize];
                fixed[0] /= b[0] / BLOCK_256_2D[2][0];
                fixed[1] /= b[1] / BLOCK_256_2D[2][1];
            }
            let mut sizes = [0u64; MAX_MIPS as usize];
            for i in 0..d.mips {
                let (w, h) = padded(i);
                // IsInMipTail: width, height and mip count only, also for
                // thick layouts (a deep tail mip spans several slabs).
                if w <= fixed[0] && h <= fixed[1] && d.mips - i <= max_in_tail {
                    first_tail_mip = i;
                    slice_size += block_bytes / u64::from(block[2]);
                    break;
                }
                let pitch = align_up_pow2(w, block[0]);
                let rows = align_up_pow2(h, block[1]);
                let depth = align_up_pow2(mip_depth(i), block[2]);
                let one = u64::from(pitch) * u64::from(rows) * bpe;
                slice_size += one;
                // mipSliceSize: one slab of this mip.
                sizes[i as usize] = one * u64::from(block[2]);
                mips.push(Mip {
                    width: width(i),
                    height: height(i),
                    depth: depth_of(i),
                    pitch,
                    rows,
                    depth_pitch: if three_d { depth } else { 1 },
                    offset: 0,
                    tail: None,
                });
            }
            // Standard mips from the smallest up, after the tail block.
            let mut offset = if first_tail_mip < d.mips {
                block_bytes
            } else {
                0
            };
            for i in (0..first_tail_mip as usize).rev() {
                mips[i].offset = offset;
                offset += sizes[i];
            }
            let micro = if thick {
                let b = BLOCK_256_3D[element_log2 as usize];
                [b[0], b[1]]
            } else {
                BLOCK_256_2D[element_log2 as usize]
            };
            let (mut pitch, mut rows) = (tail_max[0], tail_max[1]);
            for i in first_tail_mip..d.mips {
                let m = max_in_tail - 1 - (i - first_tail_mip);
                let offset = if m > 6 { 16 << m } else { m << 8 };
                // Address bits 8.. of the offset, odd ones x, even ones y.
                let bits = |from: u32| (0..6).map(|b| ((offset >> (from + 2 * b)) & 1) << b).sum();
                let (mut x, mut y): (u32, u32) = (bits(9), bits(8));
                if block_log2 & 1 != 0 {
                    std::mem::swap(&mut x, &mut y);
                    if element_log2 & 1 != 0 {
                        y = (y << 1) | (x & 1);
                        x >>= 1;
                    }
                }
                let tx = x * micro[0];
                let ty = y * micro[1];
                let tz = 0;
                let tail_offset = if thick {
                    if let Some(t) = table {
                        let axes = &t.0.axes;
                        axes[0][tx as usize] | axes[1][ty as usize] | axes[2][tz as usize]
                    } else {
                        (0..6)
                            .map(|b| (((y >> b) & 1) << (8 + 3 * b)) | (((x >> b) & 1) << (9 + 3 * b)))
                            .sum()
                    }
                } else {
                    offset
                };
                mips.push(Mip {
                    width: width(i),
                    height: height(i),
                    depth: depth_of(i),
                    pitch,
                    rows,
                    depth_pitch: if thick {
                        mip_depth(i).next_multiple_of(BLOCK_256_3D[element_log2 as usize][2])
                    } else {
                        1
                    },
                    offset: 0,
                    tail: Some(Tail {
                        offset: tail_offset,
                        x: tx,
                        y: ty,
                        z: tz,
                    }),
                });
                pitch = (pitch >> 1).max(micro[0]);
                rows = (rows >> 1).max(micro[1]);
            }
        }
        // Thick layouts store each depth slab's whole chain together
        // (addrlib: `sliceSize * blockSlices` per slab, #3845).
        // `Mip::offset` is addrlib's `macroBlockOffset`; the mip-major
        // `ADDR2_MIP_INFO::offset` is not used for addressing.
        let slice_size = slice_size * u64::from(block[2]);
        let slices = slices / block[2];
        Layout {
            desc: d,
            block,
            block_log2: [
                block[0].trailing_zeros() as u8,
                block[1].trailing_zeros() as u8,
                block[2].trailing_zeros() as u8,
            ],
            thick,
            slices,
            slice_size,
            size: slice_size * u64::from(slices),
            alignment: block_bytes,
            first_tail_mip,
            mips,
            table,
        }
    }

    /// Whether [`Layout::offset`] and the copies work for this layout:
    /// linear and the modes without pipe or bank XOR, single-sampled.
    ///
    /// shortcut: no addressing for the XOR modes (`_X`, `_T`) and MSAA;
    /// they need the GPU's pipe and bank configuration (Series X and S
    /// differ). Titles use them for render targets and depth, which the
    /// host renders; add them when a title copies into or out of one.
    pub fn addressable(&self) -> bool {
        self.desc.swizzle == Swizzle::LINEAR || self.table.is_some()
    }

    /// The slice and the depth inside it for `z` (an array slice or a 3D
    /// depth slice).
    fn split(&self, z: u32) -> (u32, u32) {
        if self.thick {
            let bz = self.block_log2[2];
            (z >> bz, z & ((1 << bz) - 1))
        } else {
            (z, 0)
        }
    }

    /// Byte offset of element (`x`, `y`) of mip `mip` in array slice or
    /// depth slice `z`. Coordinates must lie inside the mip.
    pub fn offset(&self, mip: u32, x: u32, y: u32, z: u32) -> Result<u64, Error> {
        let m = self.mips.get(mip as usize).ok_or(Error::Invalid)?;
        let depth = if self.desc.dimension == Dimension::Tex3d {
            m.depth
        } else {
            self.slices
        };
        let inside = x < m.width && y < m.height && z < depth;
        if !inside || !self.addressable() {
            return Err(if inside {
                Error::Unsupported
            } else {
                Error::Invalid
            });
        }
        let (slice, z) = self.split(z);
        let base = u64::from(slice) * self.slice_size + m.offset;
        if self.desc.swizzle == Swizzle::LINEAR {
            let row = u64::from(y) * u64::from(m.pitch) + u64::from(x);
            return Ok(base + row * u64::from(self.desc.element_bytes));
        }
        Ok(base + self.row(m, y, z) + self.column(m, x))
    }

    /// The part of an address that depends on the row (and depth in a
    /// thick block).
    fn row(&self, m: &Mip, y: u32, z: u32) -> u64 {
        let axes = &self.table.expect("addressable tiled layout").0.axes;
        let [bw_l2, bh_l2, _] = self.block_log2;
        let log2 = self.alignment.trailing_zeros();
        // In the tail the pattern of the shifted position gives the mip's
        // offset inside the tail block.
        let y = y + m.tail.map_or(0, |t| t.y);
        let z = z + m.tail.map_or(0, |t| t.z);
        let blocks = u64::from(y >> bh_l2) * u64::from(m.pitch >> bw_l2);
        (blocks << log2) + u64::from(axes[1][(y & ((1 << bh_l2) - 1)) as usize] | axes[2][z as usize])
    }

    /// The part of an address that depends on the column.
    fn column(&self, m: &Mip, x: u32) -> u64 {
        let axes = &self.table.expect("addressable tiled layout").0.axes;
        let bw_l2 = self.block_log2[0];
        let x = x + m.tail.map_or(0, |t| t.x);
        (u64::from(x >> bw_l2) << self.alignment.trailing_zeros())
            + u64::from(axes[0][(x & ((1 << bw_l2) - 1)) as usize])
    }

    /// Depth slices a subresource of mip `mip` covers: the mip's depth for
    /// 3D textures, else 1 (one array slice).
    pub fn subresource_depth(&self, mip: u32) -> u32 {
        self.mips.get(mip as usize).map_or(0, |m| m.depth)
    }

    /// The bytes from the texture's start that mip `first` and the smaller
    /// ones take: the smaller a mip, the nearer the start it lies, so a
    /// title that streams textures has memory for the smaller mips only and
    /// another texture right behind them. All of the layout where slices
    /// follow each other (each holds its whole chain).
    pub fn bytes_from(&self, first: u32) -> u64 {
        let whole = first == 0
            || self.slices != 1
            || self.thick
            || self.desc.dimension == Dimension::Tex3d
            || self.desc.samples != 1
            || first >= self.desc.mips;
        if whole {
            return self.size;
        }
        self.mips[first as usize..]
            .iter()
            .map(|m| match m.tail {
                Some(_) => self.alignment,
                None => m.offset + u64::from(m.pitch) * u64::from(m.rows) * u64::from(self.desc.element_bytes),
            })
            .max()
            .unwrap_or(self.size)
            .min(self.size)
    }

    /// Copies one subresource out of tiled memory (the whole texture,
    /// [`Layout::size`] bytes, or the [`Layout::bytes_from`] of the mip)
    /// into linear rows: mip `mip` of array slice
    /// `slice` (3D: every depth slice of the mip, `slice` 0). Rows are
    /// `row_pitch` bytes apart, depth slices `depth_pitch`.
    pub fn detile(
        &self,
        tiled: &[u8],
        mip: u32,
        slice: u32,
        linear: &mut [u8],
        row_pitch: usize,
        depth_pitch: usize,
    ) -> Result<(), Error> {
        self.walk_with::<true>(tiled, linear, mip, slice, row_pitch, depth_pitch, WalkOpts::from_env())
    }

    /// The reverse of [`Layout::detile`]: linear rows into tiled memory.
    pub fn tile(
        &self,
        tiled: &mut [u8],
        mip: u32,
        slice: u32,
        linear: &[u8],
        row_pitch: usize,
        depth_pitch: usize,
    ) -> Result<(), Error> {
        self.walk_with::<false>(linear, tiled, mip, slice, row_pitch, depth_pitch, WalkOpts::from_env())
    }

    /// Copies contiguous runs in one direction between the two layouts.
    #[allow(clippy::too_many_arguments)]
    fn walk_with<const DETILE: bool>(
        &self,
        src: &[u8],
        dst: &mut [u8],
        mip: u32,
        slice: u32,
        row_pitch: usize,
        depth_pitch: usize,
        opts: WalkOpts,
    ) -> Result<(), Error> {
        let m = self.mips.get(mip as usize).ok_or(Error::Invalid)?;
        let depth = m.depth;
        let first = if self.desc.dimension == Dimension::Tex3d {
            if slice != 0 {
                return Err(Error::Invalid);
            }
            0
        } else {
            slice
        };
        if first >= self.slices {
            return Err(Error::Invalid);
        }
        if !self.addressable() {
            return Err(Error::Unsupported);
        }
        let n = self.desc.element_bytes as usize;
        let bytes = m.width as usize * n;
        let slice_len = (m.height as usize - 1)
            .checked_mul(row_pitch)
            .and_then(|offset| offset.checked_add(bytes))
            .ok_or(Error::TooSmall)?;
        if row_pitch < bytes || (depth > 1 && depth_pitch < slice_len) {
            return Err(Error::TooSmall);
        }
        let need = (depth as usize - 1)
            .checked_mul(depth_pitch)
            .and_then(|offset| offset.checked_add(slice_len))
            .ok_or(Error::TooSmall)?;
        let (tiled_len, linear_len) = if DETILE {
            (src.len(), dst.len())
        } else {
            (dst.len(), src.len())
        };
        if tiled_len < self.bytes_from(mip) as usize || linear_len < need {
            return Err(Error::TooSmall);
        }
        if self.desc.swizzle == Swizzle::LINEAR {
            let tiled_row_pitch = m.pitch as usize * n;
            if opts.linear_fast {
                if bytes == row_pitch && tiled_row_pitch == row_pitch {
                    let full_slice = m.height as usize * row_pitch;
                    if depth > 1
                        && !self.thick
                        && depth_pitch == full_slice
                        && self.slice_size as usize == full_slice
                        && m.offset == 0
                    {
                        let base = (u64::from(first) * self.slice_size) as usize;
                        copy_run::<DETILE>(src, dst, base, 0, depth as usize * full_slice);
                        return Ok(());
                    }
                    for z in 0..depth {
                        let (s, _) = self.split(first + z);
                        let base = (u64::from(s) * self.slice_size + m.offset) as usize;
                        copy_run::<DETILE>(src, dst, base, z as usize * depth_pitch, full_slice);
                    }
                    return Ok(());
                }
                let h = m.height as usize;
                for z in 0..depth {
                    let (s, _) = self.split(first + z);
                    let base = (u64::from(s) * self.slice_size + m.offset) as usize;
                    let linear_z = z as usize * depth_pitch;
                    let tiled_end = base + (h - 1) * tiled_row_pitch + bytes;
                    let linear_end = linear_z + (h - 1) * row_pitch + bytes;
                    assert!(tiled_end <= tiled_len && linear_end <= linear_len);
                    // SAFETY: `tiled_end <= tiled_len` and `linear_end <= linear_len`
                    // guarantee every row copy `y * step .. y * step + bytes` is in bounds,
                    // and `src`/`dst` are distinct slices so they cannot overlap.
                    unsafe {
                        let (src_base, dst_base, s_step, d_step) = if DETILE {
                            (
                                src.as_ptr().add(base),
                                dst.as_mut_ptr().add(linear_z),
                                tiled_row_pitch,
                                row_pitch,
                            )
                        } else {
                            (
                                src.as_ptr().add(linear_z),
                                dst.as_mut_ptr().add(base),
                                row_pitch,
                                tiled_row_pitch,
                            )
                        };
                        for y in 0..h {
                            std::ptr::copy_nonoverlapping(
                                src_base.add(y * s_step),
                                dst_base.add(y * d_step),
                                bytes,
                            );
                        }
                    }
                }
                return Ok(());
            }
            for z in 0..depth {
                let (s, _) = self.split(first + z);
                let base = u64::from(s) * self.slice_size + m.offset;
                for y in 0..m.height {
                    let linear_row = z as usize * depth_pitch + y as usize * row_pitch;
                    let tiled_row = (base + u64::from(y) * u64::from(m.pitch) * n as u64) as usize;
                    copy_run::<DETILE>(src, dst, tiled_row, linear_row, bytes);
                }
            }
            return Ok(());
        }

        let table = self.table.ok_or(Error::Unsupported)?.0;
        let block_log2 = self.alignment.trailing_zeros();
        let block_bytes = self.alignment as usize;

        if let Some(tail) = m.tail {
            let [tx, ty, tz] = [tail.x as usize, tail.y as usize, tail.z as usize];
            let w = m.width as usize;
            let h = m.height as usize;
            if opts.tail_fast
                && tx.is_multiple_of(table.run_elems)
                && tx + w <= self.block[0] as usize
                && ty + h <= self.block[1] as usize
            {
                // Tiny single-run tail mips (`w <= run_elems`, `bytes <= 32`):
                // every row is one contiguous chunk starting at `axes[0][tx]`.
                if w <= table.run_elems {
                    let x_off = table.axes[0][tx] as usize;
                    if depth == 1 && h == 1 {
                        let (s, inner) = self.split(first);
                        let base = (u64::from(s) * self.slice_size + m.offset) as usize;
                        let off = base
                            + (x_off
                                | (table.axes[1][ty] as usize)
                                | (table.axes[2][tz + inner as usize] as usize));
                        copy_small::<DETILE>(src, dst, off, 0, bytes);
                        return Ok(());
                    }
                    let strip_4x16 = bytes == 16
                        && table.strip == StripKind::Rows4x16
                        && ty.is_multiple_of(4)
                        && h >= 4;
                    for z in 0..depth {
                        let (s, inner) = self.split(first + z);
                        let base = (u64::from(s) * self.slice_size + m.offset) as usize;
                        let z_off = table.axes[2][tz + inner as usize] as usize;
                        let linear_z = z as usize * depth_pitch;
                        let mut y = 0usize;
                        if strip_4x16 && z_off.is_multiple_of(64) {
                            let end = h & !3;
                            while y < end {
                                let off = base + (x_off | (table.axes[1][ty + y] as usize) | z_off);
                                let lin = linear_z + y * row_pitch;
                                if DETILE {
                                    let line = &src[off..off + 64];
                                    dst[lin..lin + 16].copy_from_slice(&line[0..16]);
                                    dst[lin + row_pitch..lin + row_pitch + 16]
                                        .copy_from_slice(&line[16..32]);
                                    dst[lin + 2 * row_pitch..lin + 2 * row_pitch + 16]
                                        .copy_from_slice(&line[32..48]);
                                    dst[lin + 3 * row_pitch..lin + 3 * row_pitch + 16]
                                        .copy_from_slice(&line[48..64]);
                                } else {
                                    let line = &mut dst[off..off + 64];
                                    line[0..16].copy_from_slice(&src[lin..lin + 16]);
                                    line[16..32]
                                        .copy_from_slice(&src[lin + row_pitch..lin + row_pitch + 16]);
                                    line[32..48].copy_from_slice(
                                        &src[lin + 2 * row_pitch..lin + 2 * row_pitch + 16],
                                    );
                                    line[48..64].copy_from_slice(
                                        &src[lin + 3 * row_pitch..lin + 3 * row_pitch + 16],
                                    );
                                }
                                y += 4;
                            }
                        }
                        while y < h {
                            let off = base + (x_off | (table.axes[1][ty + y] as usize) | z_off);
                            copy_small::<DETILE>(src, dst, off, linear_z + y * row_pitch, bytes);
                            y += 1;
                        }
                    }
                    return Ok(());
                }
                // Multi-run tail mips: reuse the zero-TLS `copy_block` strip/run
                // kernels directly inside the single tail block.
                let col_offset = tx / table.run_elems;
                for z in 0..depth {
                    let (s, inner) = self.split(first + z);
                    let base = (u64::from(s) * self.slice_size + m.offset) as usize;
                    let z_off = table.axes[2][tz + inner as usize] as usize;
                    let block = BlockCopy {
                        block_start: base,
                        block_bytes,
                        lin_base: z as usize * depth_pitch,
                        row_pitch,
                        elem_bytes: n,
                        z_off,
                        x_offset: tx,
                        col_offset,
                        y_offset: ty,
                        table,
                        simd: opts.simd,
                    };
                    copy_block::<DETILE>(src, dst, &block, w, h, block_log2);
                }
                return Ok(());
            }

            // Legacy thread-local run-discovery fallback (`XIAOHU_DETILE_TAIL_FAST=0`).
            thread_local! {
                static TAIL_RUNS: std::cell::RefCell<Vec<(usize, usize, usize)>> =
                    const { std::cell::RefCell::new(Vec::new()) };
            }
            TAIL_RUNS.with(|runs| {
                let mut runs = runs.borrow_mut();
                runs.clear();
                let mut x = 0;
                while x < w {
                    let o = table.axes[0][tx + x] as usize;
                    let mut k = 1;
                    while x + k < w && table.axes[0][tx + x + k] as usize == o + k * n {
                        k += 1;
                    }
                    runs.push((o, x * n, k * n));
                    x += k;
                }
                // A mip can end partway through the last run. Check the other
                // runs once so each row can copy them as fixed-size chunks.
                let (body, last) = runs.split_at(runs.len().saturating_sub(1));
                let chunk_size = body.first().map(|run| run.2).filter(|&size| {
                    body.iter().all(|&(offset, _, len)| len == size && offset.is_multiple_of(size))
                });
                for z in 0..depth {
                    let (s, inner) = self.split(first + z);
                    let base = (u64::from(s) * self.slice_size + m.offset) as usize;
                    let z_off = table.axes[2][tz + inner as usize] as usize;
                    let linear_z = z as usize * depth_pitch;
                    for y in 0..m.height as usize {
                        let tiled_row = base + ((table.axes[1][ty + y] as usize) | z_off);
                        let linear_row = linear_z + y * row_pitch;
                        match chunk_size {
                            Some(8) if tiled_row.is_multiple_of(8) => {
                                copy_runs::<8, DETILE>(src, dst, body, tiled_row, linear_row)
                            }
                            Some(16) if tiled_row.is_multiple_of(16) => {
                                copy_runs::<16, DETILE>(src, dst, body, tiled_row, linear_row)
                            }
                            Some(32) if tiled_row.is_multiple_of(32) => {
                                copy_runs::<32, DETILE>(src, dst, body, tiled_row, linear_row)
                            }
                            Some(64) if tiled_row.is_multiple_of(64) => {
                                copy_runs::<64, DETILE>(src, dst, body, tiled_row, linear_row)
                            }
                            Some(128) if tiled_row.is_multiple_of(128) => {
                                copy_runs::<128, DETILE>(src, dst, body, tiled_row, linear_row)
                            }
                            _ => copy_runs::<0, DETILE>(src, dst, body, tiled_row, linear_row),
                        }
                        copy_runs::<0, DETILE>(src, dst, last, tiled_row, linear_row);
                    }
                }
            });
            return Ok(());
        }

        // Process one macro-tile at a time so each block stays hot in L1/L2
        // cache, bounds are checked once per block, and adjacent rows sharing
        // a 64-byte cache line are copied together in a single pass.
        let bw = self.block[0] as usize;
        let bh = self.block[1] as usize;
        let blocks_per_row = (m.pitch >> self.block_log2[0]) as usize;
        let tile_rows = (m.height as usize).div_ceil(bh);
        let tile_cols = (m.width as usize).div_ceil(bw);

        for z in 0..depth {
            let (s, inner) = self.split(first + z);
            let base = (u64::from(s) * self.slice_size + m.offset) as usize;
            let z_off = table.axes[2][inner as usize] as usize;
            let linear_z = z as usize * depth_pitch;

            for by in 0..tile_rows {
                let y0 = by * bh;
                let tile_h = (m.height as usize - y0).min(bh);
                let tile_row_base = base + ((by * blocks_per_row) << block_log2);

                for bx in 0..tile_cols {
                    let x0 = bx * bw;
                    let tile_w = (m.width as usize - x0).min(bw);
                    let block_start = tile_row_base + (bx << block_log2);
                    let lin_base = linear_z + y0 * row_pitch + x0 * n;

                    let block = BlockCopy {
                        block_start,
                        block_bytes,
                        lin_base,
                        row_pitch,
                        elem_bytes: n,
                        z_off,
                        x_offset: 0,
                        col_offset: 0,
                        y_offset: 0,
                        table,
                        simd: opts.simd,
                    };
                    copy_block::<DETILE>(src, dst, &block, tile_w, tile_h, block_log2);
                }
            }
        }
        Ok(())
    }
}

struct BlockCopy<'a> {
    block_start: usize,
    block_bytes: usize,
    lin_base: usize,
    row_pitch: usize,
    elem_bytes: usize,
    z_off: usize,
    x_offset: usize,
    col_offset: usize,
    y_offset: usize,
    table: &'a SwizzleTable,
    simd: bool,
}

fn copy_run<const DETILE: bool>(
    src: &[u8],
    dst: &mut [u8],
    tiled: usize,
    linear: usize,
    len: usize,
) {
    let (from, to) = if DETILE {
        (tiled, linear)
    } else {
        (linear, tiled)
    };
    dst[to..][..len].copy_from_slice(&src[from..][..len]);
}

#[inline(always)]
fn copy_small<const DETILE: bool>(
    src: &[u8],
    dst: &mut [u8],
    tiled: usize,
    linear: usize,
    len: usize,
) {
    let (from, to) = if DETILE {
        (tiled, linear)
    } else {
        (linear, tiled)
    };
    match len {
        1 => dst[to] = src[from],
        2 => dst[to..to + 2].copy_from_slice(&src[from..from + 2]),
        4 => dst[to..to + 4].copy_from_slice(&src[from..from + 4]),
        8 => dst[to..to + 8].copy_from_slice(&src[from..from + 8]),
        16 => dst[to..to + 16].copy_from_slice(&src[from..from + 16]),
        32 => dst[to..to + 32].copy_from_slice(&src[from..from + 32]),
        _ => dst[to..to + len].copy_from_slice(&src[from..from + len]),
    }
}

/// A row of equal runs is contiguous in linear memory. Treat it as a
/// slice of arrays so only the tiled chunk needs a bounds check per copy.
/// Use the byte ranges for irregular runs and the last run of each row.
fn copy_runs<const N: usize, const DETILE: bool>(
    src: &[u8],
    dst: &mut [u8],
    runs: &[(usize, usize, usize)],
    tiled_row: usize,
    linear_row: usize,
) {
    if N == 0 {
        for &(tiled, linear, len) in runs {
            copy_run::<DETILE>(src, dst, tiled_row + tiled, linear_row + linear, len);
        }
    } else if DETILE {
        let tiled = src.as_chunks::<N>().0;
        let linear = dst[linear_row..][..runs.len() * N].as_chunks_mut::<N>().0;
        for (out, &(offset, ..)) in linear.iter_mut().zip(runs) {
            *out = tiled[(tiled_row + offset) / N];
        }
    } else {
        let tiled = dst.as_chunks_mut::<N>().0;
        let linear = src[linear_row..][..runs.len() * N].as_chunks::<N>().0;
        for (input, &(offset, ..)) in linear.iter().zip(runs) {
            tiled[(tiled_row + offset) / N] = *input;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn has_avx2() -> bool {
    #[cfg(target_feature = "avx2")]
    {
        true
    }
    #[cfg(not(target_feature = "avx2"))]
    {
        std::arch::is_x86_feature_detected!("avx2")
    }
}

fn copy_block<const DETILE: bool>(
    src: &[u8],
    dst: &mut [u8],
    block: &BlockCopy<'_>,
    tile_w: usize,
    tile_h: usize,
    block_log2: u32,
) {
    let table = block.table;
    let full_cols = tile_w / table.run_elems;
    let rem_start = full_cols * table.run_elems;
    let mut ly = 0usize;

    if full_cols > 0 {
        let strip_rows = match table.strip {
            StripKind::Rows4x16 => 4,
            StripKind::Rows2x32 | StripKind::Rows2x16 => 2,
            StripKind::SingleRow => 0,
        };
        let strip_ok = strip_rows != 0
            && block.y_offset.is_multiple_of(strip_rows)
            && block.col_offset + full_cols <= table.col_strips.len()
            && match table.strip {
                StripKind::Rows4x16 | StripKind::Rows2x32 => block.z_off.is_multiple_of(64),
                StripKind::Rows2x16 => block.z_off.is_multiple_of(32),
                StripKind::SingleRow => false,
            };
        if strip_ok {
            let col_strips = &table.col_strips[block.col_offset..block.col_offset + full_cols];
            ly = match block_log2 {
                16 => copy_strips::<1024, 2048, DETILE>(src, dst, block, tile_h, col_strips),
                12 => copy_strips::<64, 128, DETILE>(src, dst, block, tile_h, col_strips),
                8 => copy_strips::<4, 8, DETILE>(src, dst, block, tile_h, col_strips),
                _ => 0,
            };
        }

        // Remaining rows (bottom edge or SingleRow patterns) in `run_bytes` chunks.
        let col_runs = &table.col_runs[block.col_offset..block.col_offset + full_cols];
        let row_bytes = full_cols * table.run_bytes;
        if ly < tile_h {
            match table.run_bytes {
                32 => copy_rows_runs::<32, 5, DETILE>(src, dst, block, col_runs, ly, tile_h, row_bytes),
                16 => copy_rows_runs::<16, 4, DETILE>(src, dst, block, col_runs, ly, tile_h, row_bytes),
                8 => copy_rows_runs::<8, 3, DETILE>(src, dst, block, col_runs, ly, tile_h, row_bytes),
                4 => copy_rows_runs::<4, 2, DETILE>(src, dst, block, col_runs, ly, tile_h, row_bytes),
                // `swizzle_tables_select_coalesced_strips_for_all_thin_patterns`
                // checks every table a layout can select.
                other => unreachable!("run_bytes {other} is not 4, 8, 16 or 32"),
            }
        }
    }

    // Trailing partial-run elements on the rightmost column of an unaligned width.
    if rem_start < tile_w {
        for y in 0..tile_h {
            let yz = (table.axes[1][block.y_offset + y] as usize) | block.z_off;
            let lin_row = block.lin_base + y * block.row_pitch;
            for x in rem_start..tile_w {
                let off = block.block_start + ((table.axes[0][block.x_offset + x] as usize) | yz);
                copy_small::<DETILE>(
                    src,
                    dst,
                    off,
                    lin_row + x * block.elem_bytes,
                    block.elem_bytes,
                );
            }
        }
    }
}

fn copy_strips<const LINES64: usize, const CHUNKS32: usize, const DETILE: bool>(
    src: &[u8],
    dst: &mut [u8],
    block: &BlockCopy<'_>,
    tile_h: usize,
    col_strips: &[u16],
) -> usize {
    let table = block.table;
    let block_end = block.block_start + block.block_bytes;
    let mut ly = 0;
    #[cfg(target_arch = "x86_64")]
    let use_avx2 = block.simd && has_avx2();

    match table.strip {
        StripKind::Rows4x16 => {
            let end = tile_h & !3;
            #[cfg(target_arch = "x86_64")]
            if use_avx2 && end > 0 && col_strips.len() >= 2 {
                let contig4 = table.strips_contig4
                    && block.col_offset.is_multiple_of(4)
                    && block.z_off.is_multiple_of(256);
                if DETILE {
                    let tile64 = src[block.block_start..block_end].as_chunks::<64>().0;
                    // SAFETY: `has_avx2()` checked above.
                    unsafe {
                        if contig4 {
                            detile_strips_4x16_avx2::<LINES64, true>(
                                tile64,
                                col_strips,
                                &table.axes[1][block.y_offset..block.y_offset + end],
                                block.z_off,
                                &mut dst[block.lin_base..],
                                block.row_pitch,
                                end,
                            );
                        } else {
                            detile_strips_4x16_avx2::<LINES64, false>(
                                tile64,
                                col_strips,
                                &table.axes[1][block.y_offset..block.y_offset + end],
                                block.z_off,
                                &mut dst[block.lin_base..],
                                block.row_pitch,
                                end,
                            );
                        }
                    }
                } else {
                    let tile64 = dst[block.block_start..block_end].as_chunks_mut::<64>().0;
                    // SAFETY: `has_avx2()` checked above.
                    unsafe {
                        if contig4 {
                            tile_strips_4x16_avx2::<LINES64, true>(
                                tile64,
                                col_strips,
                                &table.axes[1][block.y_offset..block.y_offset + end],
                                block.z_off,
                                &src[block.lin_base..],
                                block.row_pitch,
                                end,
                            );
                        } else {
                            tile_strips_4x16_avx2::<LINES64, false>(
                                tile64,
                                col_strips,
                                &table.axes[1][block.y_offset..block.y_offset + end],
                                block.z_off,
                                &src[block.lin_base..],
                                block.row_pitch,
                                end,
                            );
                        }
                    }
                }
                return end;
            }
            if DETILE {
                let tile64 = src[block.block_start..block_end].as_chunks::<64>().0;
                while ly < end {
                    let y_line = ((table.axes[1][block.y_offset + ly] as usize) | block.z_off) >> 6;
                    detile_strip_4x16::<LINES64>(
                        tile64,
                        col_strips,
                        y_line,
                        &mut dst[block.lin_base + ly * block.row_pitch..],
                        block.row_pitch,
                    );
                    ly += 4;
                }
            } else {
                let tile64 = dst[block.block_start..block_end].as_chunks_mut::<64>().0;
                while ly < end {
                    let y_line = ((table.axes[1][block.y_offset + ly] as usize) | block.z_off) >> 6;
                    tile_strip_4x16::<LINES64>(
                        tile64,
                        col_strips,
                        y_line,
                        &src[block.lin_base + ly * block.row_pitch..],
                        block.row_pitch,
                    );
                    ly += 4;
                }
            }
        }
        StripKind::Rows2x32 => {
            let end = tile_h & !1;
            #[cfg(target_arch = "x86_64")]
            if use_avx2 && end > 0 {
                if DETILE {
                    let tile64 = src[block.block_start..block_end].as_chunks::<64>().0;
                    // SAFETY: `has_avx2()` checked above.
                    unsafe {
                        detile_strips_2x32_avx2::<LINES64>(
                            tile64,
                            col_strips,
                            &table.axes[1][block.y_offset..block.y_offset + end],
                            block.z_off,
                            &mut dst[block.lin_base..],
                            block.row_pitch,
                            end,
                        );
                    }
                } else {
                    let tile64 = dst[block.block_start..block_end].as_chunks_mut::<64>().0;
                    // SAFETY: `has_avx2()` checked above.
                    unsafe {
                        tile_strips_2x32_avx2::<LINES64>(
                            tile64,
                            col_strips,
                            &table.axes[1][block.y_offset..block.y_offset + end],
                            block.z_off,
                            &src[block.lin_base..],
                            block.row_pitch,
                            end,
                        );
                    }
                }
                return end;
            }
            if DETILE {
                let tile64 = src[block.block_start..block_end].as_chunks::<64>().0;
                while ly < end {
                    let y_line = ((table.axes[1][block.y_offset + ly] as usize) | block.z_off) >> 6;
                    detile_strip_2::<64, 32, LINES64>(
                        tile64,
                        col_strips,
                        y_line,
                        &mut dst[block.lin_base + ly * block.row_pitch..],
                        block.row_pitch,
                    );
                    ly += 2;
                }
            } else {
                let tile64 = dst[block.block_start..block_end].as_chunks_mut::<64>().0;
                while ly < end {
                    let y_line = ((table.axes[1][block.y_offset + ly] as usize) | block.z_off) >> 6;
                    tile_strip_2::<64, 32, LINES64>(
                        tile64,
                        col_strips,
                        y_line,
                        &src[block.lin_base + ly * block.row_pitch..],
                        block.row_pitch,
                    );
                    ly += 2;
                }
            }
        }
        StripKind::Rows2x16 => {
            let end = tile_h & !1;
            #[cfg(target_arch = "x86_64")]
            if use_avx2 && end > 0 && col_strips.len() >= 2 {
                let contig4 = table.strips_contig4
                    && block.col_offset.is_multiple_of(4)
                    && block.z_off.is_multiple_of(128);
                if DETILE {
                    let tile32 = src[block.block_start..block_end].as_chunks::<32>().0;
                    // SAFETY: `has_avx2()` checked above.
                    unsafe {
                        if contig4 {
                            detile_strips_2x16_avx2::<CHUNKS32, true>(
                                tile32,
                                col_strips,
                                &table.axes[1][block.y_offset..block.y_offset + end],
                                block.z_off,
                                &mut dst[block.lin_base..],
                                block.row_pitch,
                                end,
                            );
                        } else {
                            detile_strips_2x16_avx2::<CHUNKS32, false>(
                                tile32,
                                col_strips,
                                &table.axes[1][block.y_offset..block.y_offset + end],
                                block.z_off,
                                &mut dst[block.lin_base..],
                                block.row_pitch,
                                end,
                            );
                        }
                    }
                } else {
                    let tile32 = dst[block.block_start..block_end].as_chunks_mut::<32>().0;
                    // SAFETY: `has_avx2()` checked above.
                    unsafe {
                        if contig4 {
                            tile_strips_2x16_avx2::<CHUNKS32, true>(
                                tile32,
                                col_strips,
                                &table.axes[1][block.y_offset..block.y_offset + end],
                                block.z_off,
                                &src[block.lin_base..],
                                block.row_pitch,
                                end,
                            );
                        } else {
                            tile_strips_2x16_avx2::<CHUNKS32, false>(
                                tile32,
                                col_strips,
                                &table.axes[1][block.y_offset..block.y_offset + end],
                                block.z_off,
                                &src[block.lin_base..],
                                block.row_pitch,
                                end,
                            );
                        }
                    }
                }
                return end;
            }
            if DETILE {
                let tile32 = src[block.block_start..block_end].as_chunks::<32>().0;
                while ly < end {
                    let y_chunk = ((table.axes[1][block.y_offset + ly] as usize) | block.z_off) >> 5;
                    detile_strip_2::<32, 16, CHUNKS32>(
                        tile32,
                        col_strips,
                        y_chunk,
                        &mut dst[block.lin_base + ly * block.row_pitch..],
                        block.row_pitch,
                    );
                    ly += 2;
                }
            } else {
                let tile32 = dst[block.block_start..block_end].as_chunks_mut::<32>().0;
                while ly < end {
                    let y_chunk = ((table.axes[1][block.y_offset + ly] as usize) | block.z_off) >> 5;
                    tile_strip_2::<32, 16, CHUNKS32>(
                        tile32,
                        col_strips,
                        y_chunk,
                        &src[block.lin_base + ly * block.row_pitch..],
                        block.row_pitch,
                    );
                    ly += 2;
                }
            }
        }
        StripKind::SingleRow => {}
    }
    ly
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn detile_strips_4x16_avx2<const BLOCK_LINES: usize, const CONTIG4: bool>(
    tile64: &[[u8; 64]],
    col_strips: &[u16],
    axes_y: &[u32],
    z_off: usize,
    dst: &mut [u8],
    row_pitch: usize,
    end: usize,
) {
    use std::arch::x86_64::{
        __m128i, __m256i, _mm_loadu_si128, _mm_storeu_si128, _mm256_loadu_si256,
        _mm256_permute2x128_si256, _mm256_storeu_si256,
    };
    const { assert!(BLOCK_LINES >= 4 && BLOCK_LINES.is_power_of_two()) };
    let mask = BLOCK_LINES - 1;
    let n = col_strips.len();
    let strip_bytes = n * 16;
    assert!(
        tile64.len() == BLOCK_LINES
            && axes_y.len() >= end
            && end >= 4
            && row_pitch >= strip_bytes
            && dst.len() >= (end - 1) * row_pitch + strip_bytes
    );
    let tile_ptr = tile64.as_ptr().cast::<u8>();
    let dst_base = dst.as_mut_ptr();
    let n4 = n & !3;
    let mut ly = 0usize;
    while ly < end {
        let y_line = ((axes_y[ly] as usize) | z_off) >> 6;
        // SAFETY: `ly + 3 <= end - 1`, `dst.len() >= (end - 1) * row_pitch + strip_bytes`,
        // `row_pitch >= strip_bytes`, so `r0..r3` are valid non-overlapping `strip_bytes` regions.
        unsafe {
            let r0 = dst_base.add(ly * row_pitch);
            let r1 = r0.add(row_pitch);
            let r2 = r1.add(row_pitch);
            let r3 = r2.add(row_pitch);
            let mut i = 0usize;
            while i < n4 {
                let (p0, p1, p2, p3) = if CONTIG4 {
                    let base = (y_line | usize::from(*col_strips.get_unchecked(i))) & mask;
                    debug_assert!(base.is_multiple_of(4) && base + 3 < BLOCK_LINES);
                    let p = tile_ptr.add(base * 64);
                    (p, p.add(64), p.add(128), p.add(192))
                } else {
                    let i0 = (y_line | usize::from(*col_strips.get_unchecked(i))) & mask;
                    let i1 = (y_line | usize::from(*col_strips.get_unchecked(i + 1))) & mask;
                    let i2 = (y_line | usize::from(*col_strips.get_unchecked(i + 2))) & mask;
                    let i3 = (y_line | usize::from(*col_strips.get_unchecked(i + 3))) & mask;
                    (
                        tile_ptr.add(i0 * 64),
                        tile_ptr.add(i1 * 64),
                        tile_ptr.add(i2 * 64),
                        tile_ptr.add(i3 * 64),
                    )
                };
                let a0 = _mm256_loadu_si256(p0.cast::<__m256i>());
                let a1 = _mm256_loadu_si256(p0.add(32).cast::<__m256i>());
                let b0 = _mm256_loadu_si256(p1.cast::<__m256i>());
                let b1 = _mm256_loadu_si256(p1.add(32).cast::<__m256i>());
                let c0 = _mm256_loadu_si256(p2.cast::<__m256i>());
                let c1 = _mm256_loadu_si256(p2.add(32).cast::<__m256i>());
                let d0 = _mm256_loadu_si256(p3.cast::<__m256i>());
                let d1 = _mm256_loadu_si256(p3.add(32).cast::<__m256i>());

                let off = i * 16;
                _mm256_storeu_si256(
                    r0.add(off).cast::<__m256i>(),
                    _mm256_permute2x128_si256::<0x20>(a0, b0),
                );
                _mm256_storeu_si256(
                    r0.add(off + 32).cast::<__m256i>(),
                    _mm256_permute2x128_si256::<0x20>(c0, d0),
                );
                _mm256_storeu_si256(
                    r1.add(off).cast::<__m256i>(),
                    _mm256_permute2x128_si256::<0x31>(a0, b0),
                );
                _mm256_storeu_si256(
                    r1.add(off + 32).cast::<__m256i>(),
                    _mm256_permute2x128_si256::<0x31>(c0, d0),
                );
                _mm256_storeu_si256(
                    r2.add(off).cast::<__m256i>(),
                    _mm256_permute2x128_si256::<0x20>(a1, b1),
                );
                _mm256_storeu_si256(
                    r2.add(off + 32).cast::<__m256i>(),
                    _mm256_permute2x128_si256::<0x20>(c1, d1),
                );
                _mm256_storeu_si256(
                    r3.add(off).cast::<__m256i>(),
                    _mm256_permute2x128_si256::<0x31>(a1, b1),
                );
                _mm256_storeu_si256(
                    r3.add(off + 32).cast::<__m256i>(),
                    _mm256_permute2x128_si256::<0x31>(c1, d1),
                );
                i += 4;
            }
            if i + 2 <= n {
                let p0 = tile_ptr.add(((y_line | usize::from(*col_strips.get_unchecked(i))) & mask) * 64);
                let p1 = tile_ptr.add(((y_line | usize::from(*col_strips.get_unchecked(i + 1))) & mask) * 64);
                let a0 = _mm256_loadu_si256(p0.cast::<__m256i>());
                let a1 = _mm256_loadu_si256(p0.add(32).cast::<__m256i>());
                let b0 = _mm256_loadu_si256(p1.cast::<__m256i>());
                let b1 = _mm256_loadu_si256(p1.add(32).cast::<__m256i>());
                let off = i * 16;
                _mm256_storeu_si256(
                    r0.add(off).cast::<__m256i>(),
                    _mm256_permute2x128_si256::<0x20>(a0, b0),
                );
                _mm256_storeu_si256(
                    r1.add(off).cast::<__m256i>(),
                    _mm256_permute2x128_si256::<0x31>(a0, b0),
                );
                _mm256_storeu_si256(
                    r2.add(off).cast::<__m256i>(),
                    _mm256_permute2x128_si256::<0x20>(a1, b1),
                );
                _mm256_storeu_si256(
                    r3.add(off).cast::<__m256i>(),
                    _mm256_permute2x128_si256::<0x31>(a1, b1),
                );
                i += 2;
            }
            if i < n {
                let p0 = tile_ptr.add(((y_line | usize::from(*col_strips.get_unchecked(i))) & mask) * 64);
                let off = i * 16;
                _mm_storeu_si128(r0.add(off).cast::<__m128i>(), _mm_loadu_si128(p0.cast::<__m128i>()));
                _mm_storeu_si128(r1.add(off).cast::<__m128i>(), _mm_loadu_si128(p0.add(16).cast::<__m128i>()));
                _mm_storeu_si128(r2.add(off).cast::<__m128i>(), _mm_loadu_si128(p0.add(32).cast::<__m128i>()));
                _mm_storeu_si128(r3.add(off).cast::<__m128i>(), _mm_loadu_si128(p0.add(48).cast::<__m128i>()));
            }
        }
        ly += 4;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn tile_strips_4x16_avx2<const BLOCK_LINES: usize, const CONTIG4: bool>(
    tile64: &mut [[u8; 64]],
    col_strips: &[u16],
    axes_y: &[u32],
    z_off: usize,
    src: &[u8],
    row_pitch: usize,
    end: usize,
) {
    use std::arch::x86_64::{
        __m128i, __m256i, _mm_loadu_si128, _mm_storeu_si128, _mm256_loadu_si256,
        _mm256_permute2x128_si256, _mm256_storeu_si256,
    };
    const { assert!(BLOCK_LINES >= 4 && BLOCK_LINES.is_power_of_two()) };
    let mask = BLOCK_LINES - 1;
    let n = col_strips.len();
    let strip_bytes = n * 16;
    assert!(
        tile64.len() == BLOCK_LINES
            && axes_y.len() >= end
            && end >= 4
            && row_pitch >= strip_bytes
            && src.len() >= (end - 1) * row_pitch + strip_bytes
    );
    let tile_ptr = tile64.as_mut_ptr().cast::<u8>();
    let src_base = src.as_ptr();
    let n4 = n & !3;
    let mut ly = 0usize;
    while ly < end {
        let y_line = ((axes_y[ly] as usize) | z_off) >> 6;
        unsafe {
            let s0 = src_base.add(ly * row_pitch);
            let s1 = s0.add(row_pitch);
            let s2 = s1.add(row_pitch);
            let s3 = s2.add(row_pitch);
            let mut i = 0usize;
            while i < n4 {
                let off = i * 16;
                let r0_lo = _mm256_loadu_si256(s0.add(off).cast::<__m256i>());
                let r0_hi = _mm256_loadu_si256(s0.add(off + 32).cast::<__m256i>());
                let r1_lo = _mm256_loadu_si256(s1.add(off).cast::<__m256i>());
                let r1_hi = _mm256_loadu_si256(s1.add(off + 32).cast::<__m256i>());
                let r2_lo = _mm256_loadu_si256(s2.add(off).cast::<__m256i>());
                let r2_hi = _mm256_loadu_si256(s2.add(off + 32).cast::<__m256i>());
                let r3_lo = _mm256_loadu_si256(s3.add(off).cast::<__m256i>());
                let r3_hi = _mm256_loadu_si256(s3.add(off + 32).cast::<__m256i>());

                let (p0, p1, p2, p3) = if CONTIG4 {
                    let base = (y_line | usize::from(*col_strips.get_unchecked(i))) & mask;
                    debug_assert!(base.is_multiple_of(4) && base + 3 < BLOCK_LINES);
                    let p = tile_ptr.add(base * 64);
                    (p, p.add(64), p.add(128), p.add(192))
                } else {
                    let i0 = (y_line | usize::from(*col_strips.get_unchecked(i))) & mask;
                    let i1 = (y_line | usize::from(*col_strips.get_unchecked(i + 1))) & mask;
                    let i2 = (y_line | usize::from(*col_strips.get_unchecked(i + 2))) & mask;
                    let i3 = (y_line | usize::from(*col_strips.get_unchecked(i + 3))) & mask;
                    (
                        tile_ptr.add(i0 * 64),
                        tile_ptr.add(i1 * 64),
                        tile_ptr.add(i2 * 64),
                        tile_ptr.add(i3 * 64),
                    )
                };
                _mm256_storeu_si256(p0.cast::<__m256i>(), _mm256_permute2x128_si256::<0x20>(r0_lo, r1_lo));
                _mm256_storeu_si256(p0.add(32).cast::<__m256i>(), _mm256_permute2x128_si256::<0x20>(r2_lo, r3_lo));
                _mm256_storeu_si256(p1.cast::<__m256i>(), _mm256_permute2x128_si256::<0x31>(r0_lo, r1_lo));
                _mm256_storeu_si256(p1.add(32).cast::<__m256i>(), _mm256_permute2x128_si256::<0x31>(r2_lo, r3_lo));
                _mm256_storeu_si256(p2.cast::<__m256i>(), _mm256_permute2x128_si256::<0x20>(r0_hi, r1_hi));
                _mm256_storeu_si256(p2.add(32).cast::<__m256i>(), _mm256_permute2x128_si256::<0x20>(r2_hi, r3_hi));
                _mm256_storeu_si256(p3.cast::<__m256i>(), _mm256_permute2x128_si256::<0x31>(r0_hi, r1_hi));
                _mm256_storeu_si256(p3.add(32).cast::<__m256i>(), _mm256_permute2x128_si256::<0x31>(r2_hi, r3_hi));
                i += 4;
            }
            if i + 2 <= n {
                let off = i * 16;
                let r0_lo = _mm256_loadu_si256(s0.add(off).cast::<__m256i>());
                let r1_lo = _mm256_loadu_si256(s1.add(off).cast::<__m256i>());
                let r2_lo = _mm256_loadu_si256(s2.add(off).cast::<__m256i>());
                let r3_lo = _mm256_loadu_si256(s3.add(off).cast::<__m256i>());
                let p0 = tile_ptr.add(((y_line | usize::from(*col_strips.get_unchecked(i))) & mask) * 64);
                let p1 = tile_ptr.add(((y_line | usize::from(*col_strips.get_unchecked(i + 1))) & mask) * 64);
                _mm256_storeu_si256(p0.cast::<__m256i>(), _mm256_permute2x128_si256::<0x20>(r0_lo, r1_lo));
                _mm256_storeu_si256(p0.add(32).cast::<__m256i>(), _mm256_permute2x128_si256::<0x20>(r2_lo, r3_lo));
                _mm256_storeu_si256(p1.cast::<__m256i>(), _mm256_permute2x128_si256::<0x31>(r0_lo, r1_lo));
                _mm256_storeu_si256(p1.add(32).cast::<__m256i>(), _mm256_permute2x128_si256::<0x31>(r2_lo, r3_lo));
                i += 2;
            }
            if i < n {
                let off = i * 16;
                let p0 = tile_ptr.add(((y_line | usize::from(*col_strips.get_unchecked(i))) & mask) * 64);
                _mm_storeu_si128(p0.cast::<__m128i>(), _mm_loadu_si128(s0.add(off).cast::<__m128i>()));
                _mm_storeu_si128(p0.add(16).cast::<__m128i>(), _mm_loadu_si128(s1.add(off).cast::<__m128i>()));
                _mm_storeu_si128(p0.add(32).cast::<__m128i>(), _mm_loadu_si128(s2.add(off).cast::<__m128i>()));
                _mm_storeu_si128(p0.add(48).cast::<__m128i>(), _mm_loadu_si128(s3.add(off).cast::<__m128i>()));
            }
        }
        ly += 4;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn detile_strips_2x32_avx2<const BLOCK_LINES: usize>(
    tile64: &[[u8; 64]],
    col_strips: &[u16],
    axes_y: &[u32],
    z_off: usize,
    dst: &mut [u8],
    row_pitch: usize,
    end: usize,
) {
    use std::arch::x86_64::{__m256i, _mm256_loadu_si256, _mm256_storeu_si256};
    const { assert!(BLOCK_LINES >= 4 && BLOCK_LINES.is_power_of_two()) };
    let mask = BLOCK_LINES - 1;
    let n = col_strips.len();
    let strip_bytes = n * 32;
    assert!(
        tile64.len() == BLOCK_LINES
            && axes_y.len() >= end
            && end >= 2
            && row_pitch >= strip_bytes
            && dst.len() >= (end - 1) * row_pitch + strip_bytes
    );
    let tile_ptr = tile64.as_ptr().cast::<u8>();
    let dst_base = dst.as_mut_ptr();
    let n2 = n & !1;
    let mut ly = 0usize;
    while ly < end {
        let y_line = ((axes_y[ly] as usize) | z_off) >> 6;
        unsafe {
            let r0 = dst_base.add(ly * row_pitch);
            let r1 = r0.add(row_pitch);
            let mut i = 0usize;
            while i < n2 {
                let p0 = tile_ptr.add(((y_line | usize::from(*col_strips.get_unchecked(i))) & mask) * 64);
                let p1 = tile_ptr.add(((y_line | usize::from(*col_strips.get_unchecked(i + 1))) & mask) * 64);
                let a0 = _mm256_loadu_si256(p0.cast::<__m256i>());
                let a1 = _mm256_loadu_si256(p0.add(32).cast::<__m256i>());
                let b0 = _mm256_loadu_si256(p1.cast::<__m256i>());
                let b1 = _mm256_loadu_si256(p1.add(32).cast::<__m256i>());
                let off = i * 32;
                _mm256_storeu_si256(r0.add(off).cast::<__m256i>(), a0);
                _mm256_storeu_si256(r0.add(off + 32).cast::<__m256i>(), b0);
                _mm256_storeu_si256(r1.add(off).cast::<__m256i>(), a1);
                _mm256_storeu_si256(r1.add(off + 32).cast::<__m256i>(), b1);
                i += 2;
            }
            if i < n {
                let p0 = tile_ptr.add(((y_line | usize::from(*col_strips.get_unchecked(i))) & mask) * 64);
                let off = i * 32;
                _mm256_storeu_si256(r0.add(off).cast::<__m256i>(), _mm256_loadu_si256(p0.cast::<__m256i>()));
                _mm256_storeu_si256(
                    r1.add(off).cast::<__m256i>(),
                    _mm256_loadu_si256(p0.add(32).cast::<__m256i>()),
                );
            }
        }
        ly += 2;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn tile_strips_2x32_avx2<const BLOCK_LINES: usize>(
    tile64: &mut [[u8; 64]],
    col_strips: &[u16],
    axes_y: &[u32],
    z_off: usize,
    src: &[u8],
    row_pitch: usize,
    end: usize,
) {
    use std::arch::x86_64::{__m256i, _mm256_loadu_si256, _mm256_storeu_si256};
    const { assert!(BLOCK_LINES >= 4 && BLOCK_LINES.is_power_of_two()) };
    let mask = BLOCK_LINES - 1;
    let n = col_strips.len();
    let strip_bytes = n * 32;
    assert!(
        tile64.len() == BLOCK_LINES
            && axes_y.len() >= end
            && end >= 2
            && row_pitch >= strip_bytes
            && src.len() >= (end - 1) * row_pitch + strip_bytes
    );
    let tile_ptr = tile64.as_mut_ptr().cast::<u8>();
    let src_base = src.as_ptr();
    let n2 = n & !1;
    let mut ly = 0usize;
    while ly < end {
        let y_line = ((axes_y[ly] as usize) | z_off) >> 6;
        unsafe {
            let s0 = src_base.add(ly * row_pitch);
            let s1 = s0.add(row_pitch);
            let mut i = 0usize;
            while i < n2 {
                let off = i * 32;
                let a0 = _mm256_loadu_si256(s0.add(off).cast::<__m256i>());
                let b0 = _mm256_loadu_si256(s0.add(off + 32).cast::<__m256i>());
                let a1 = _mm256_loadu_si256(s1.add(off).cast::<__m256i>());
                let b1 = _mm256_loadu_si256(s1.add(off + 32).cast::<__m256i>());
                let p0 = tile_ptr.add(((y_line | usize::from(*col_strips.get_unchecked(i))) & mask) * 64);
                let p1 = tile_ptr.add(((y_line | usize::from(*col_strips.get_unchecked(i + 1))) & mask) * 64);
                _mm256_storeu_si256(p0.cast::<__m256i>(), a0);
                _mm256_storeu_si256(p0.add(32).cast::<__m256i>(), a1);
                _mm256_storeu_si256(p1.cast::<__m256i>(), b0);
                _mm256_storeu_si256(p1.add(32).cast::<__m256i>(), b1);
                i += 2;
            }
            if i < n {
                let off = i * 32;
                let p0 = tile_ptr.add(((y_line | usize::from(*col_strips.get_unchecked(i))) & mask) * 64);
                _mm256_storeu_si256(p0.cast::<__m256i>(), _mm256_loadu_si256(s0.add(off).cast::<__m256i>()));
                _mm256_storeu_si256(
                    p0.add(32).cast::<__m256i>(),
                    _mm256_loadu_si256(s1.add(off).cast::<__m256i>()),
                );
            }
        }
        ly += 2;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn detile_strips_2x16_avx2<const BLOCK_CHUNKS: usize, const CONTIG4: bool>(
    tile32: &[[u8; 32]],
    col_strips: &[u16],
    axes_y: &[u32],
    z_off: usize,
    dst: &mut [u8],
    row_pitch: usize,
    end: usize,
) {
    use std::arch::x86_64::{
        __m128i, __m256i, _mm_loadu_si128, _mm_storeu_si128, _mm256_loadu_si256,
        _mm256_permute2x128_si256, _mm256_storeu_si256,
    };
    const { assert!(BLOCK_CHUNKS >= 8 && BLOCK_CHUNKS.is_power_of_two()) };
    let mask = BLOCK_CHUNKS - 1;
    let n = col_strips.len();
    let strip_bytes = n * 16;
    assert!(
        tile32.len() == BLOCK_CHUNKS
            && axes_y.len() >= end
            && end >= 2
            && row_pitch >= strip_bytes
            && dst.len() >= (end - 1) * row_pitch + strip_bytes
    );
    let tile_ptr = tile32.as_ptr().cast::<u8>();
    let dst_base = dst.as_mut_ptr();
    let n4 = n & !3;
    let mut ly = 0usize;
    while ly < end {
        let y_chunk = ((axes_y[ly] as usize) | z_off) >> 5;
        unsafe {
            let r0 = dst_base.add(ly * row_pitch);
            let r1 = r0.add(row_pitch);
            let mut i = 0usize;
            while i < n4 {
                let (a, b, c, d) = if CONTIG4 {
                    let base = (y_chunk | usize::from(*col_strips.get_unchecked(i))) & mask;
                    debug_assert!(base.is_multiple_of(4) && base + 3 < BLOCK_CHUNKS);
                    let p = tile_ptr.add(base * 32);
                    (
                        _mm256_loadu_si256(p.cast::<__m256i>()),
                        _mm256_loadu_si256(p.add(32).cast::<__m256i>()),
                        _mm256_loadu_si256(p.add(64).cast::<__m256i>()),
                        _mm256_loadu_si256(p.add(96).cast::<__m256i>()),
                    )
                } else {
                    let p0 = tile_ptr.add(((y_chunk | usize::from(*col_strips.get_unchecked(i))) & mask) * 32);
                    let p1 = tile_ptr.add(((y_chunk | usize::from(*col_strips.get_unchecked(i + 1))) & mask) * 32);
                    let p2 = tile_ptr.add(((y_chunk | usize::from(*col_strips.get_unchecked(i + 2))) & mask) * 32);
                    let p3 = tile_ptr.add(((y_chunk | usize::from(*col_strips.get_unchecked(i + 3))) & mask) * 32);
                    (
                        _mm256_loadu_si256(p0.cast::<__m256i>()),
                        _mm256_loadu_si256(p1.cast::<__m256i>()),
                        _mm256_loadu_si256(p2.cast::<__m256i>()),
                        _mm256_loadu_si256(p3.cast::<__m256i>()),
                    )
                };
                let off = i * 16;
                _mm256_storeu_si256(r0.add(off).cast::<__m256i>(), _mm256_permute2x128_si256::<0x20>(a, b));
                _mm256_storeu_si256(
                    r0.add(off + 32).cast::<__m256i>(),
                    _mm256_permute2x128_si256::<0x20>(c, d),
                );
                _mm256_storeu_si256(r1.add(off).cast::<__m256i>(), _mm256_permute2x128_si256::<0x31>(a, b));
                _mm256_storeu_si256(
                    r1.add(off + 32).cast::<__m256i>(),
                    _mm256_permute2x128_si256::<0x31>(c, d),
                );
                i += 4;
            }
            if i + 2 <= n {
                let p0 = tile_ptr.add(((y_chunk | usize::from(*col_strips.get_unchecked(i))) & mask) * 32);
                let p1 = tile_ptr.add(((y_chunk | usize::from(*col_strips.get_unchecked(i + 1))) & mask) * 32);
                let a = _mm256_loadu_si256(p0.cast::<__m256i>());
                let b = _mm256_loadu_si256(p1.cast::<__m256i>());
                let off = i * 16;
                _mm256_storeu_si256(r0.add(off).cast::<__m256i>(), _mm256_permute2x128_si256::<0x20>(a, b));
                _mm256_storeu_si256(r1.add(off).cast::<__m256i>(), _mm256_permute2x128_si256::<0x31>(a, b));
                i += 2;
            }
            if i < n {
                let p0 = tile_ptr.add(((y_chunk | usize::from(*col_strips.get_unchecked(i))) & mask) * 32);
                let off = i * 16;
                _mm_storeu_si128(r0.add(off).cast::<__m128i>(), _mm_loadu_si128(p0.cast::<__m128i>()));
                _mm_storeu_si128(r1.add(off).cast::<__m128i>(), _mm_loadu_si128(p0.add(16).cast::<__m128i>()));
            }
        }
        ly += 2;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn tile_strips_2x16_avx2<const BLOCK_CHUNKS: usize, const CONTIG4: bool>(
    tile32: &mut [[u8; 32]],
    col_strips: &[u16],
    axes_y: &[u32],
    z_off: usize,
    src: &[u8],
    row_pitch: usize,
    end: usize,
) {
    use std::arch::x86_64::{
        __m128i, __m256i, _mm_loadu_si128, _mm_storeu_si128, _mm256_loadu_si256,
        _mm256_permute2x128_si256, _mm256_storeu_si256,
    };
    const { assert!(BLOCK_CHUNKS >= 8 && BLOCK_CHUNKS.is_power_of_two()) };
    let mask = BLOCK_CHUNKS - 1;
    let n = col_strips.len();
    let strip_bytes = n * 16;
    assert!(
        tile32.len() == BLOCK_CHUNKS
            && axes_y.len() >= end
            && end >= 2
            && row_pitch >= strip_bytes
            && src.len() >= (end - 1) * row_pitch + strip_bytes
    );
    let tile_ptr = tile32.as_mut_ptr().cast::<u8>();
    let src_base = src.as_ptr();
    let n4 = n & !3;
    let mut ly = 0usize;
    while ly < end {
        let y_chunk = ((axes_y[ly] as usize) | z_off) >> 5;
        unsafe {
            let s0 = src_base.add(ly * row_pitch);
            let s1 = s0.add(row_pitch);
            let mut i = 0usize;
            while i < n4 {
                let off = i * 16;
                let r0_lo = _mm256_loadu_si256(s0.add(off).cast::<__m256i>());
                let r0_hi = _mm256_loadu_si256(s0.add(off + 32).cast::<__m256i>());
                let r1_lo = _mm256_loadu_si256(s1.add(off).cast::<__m256i>());
                let r1_hi = _mm256_loadu_si256(s1.add(off + 32).cast::<__m256i>());
                let a = _mm256_permute2x128_si256::<0x20>(r0_lo, r1_lo);
                let b = _mm256_permute2x128_si256::<0x31>(r0_lo, r1_lo);
                let c = _mm256_permute2x128_si256::<0x20>(r0_hi, r1_hi);
                let d = _mm256_permute2x128_si256::<0x31>(r0_hi, r1_hi);
                if CONTIG4 {
                    let base = (y_chunk | usize::from(*col_strips.get_unchecked(i))) & mask;
                    debug_assert!(base.is_multiple_of(4) && base + 3 < BLOCK_CHUNKS);
                    let p = tile_ptr.add(base * 32);
                    _mm256_storeu_si256(p.cast::<__m256i>(), a);
                    _mm256_storeu_si256(p.add(32).cast::<__m256i>(), b);
                    _mm256_storeu_si256(p.add(64).cast::<__m256i>(), c);
                    _mm256_storeu_si256(p.add(96).cast::<__m256i>(), d);
                } else {
                    let p0 = tile_ptr.add(((y_chunk | usize::from(*col_strips.get_unchecked(i))) & mask) * 32);
                    let p1 = tile_ptr.add(((y_chunk | usize::from(*col_strips.get_unchecked(i + 1))) & mask) * 32);
                    let p2 = tile_ptr.add(((y_chunk | usize::from(*col_strips.get_unchecked(i + 2))) & mask) * 32);
                    let p3 = tile_ptr.add(((y_chunk | usize::from(*col_strips.get_unchecked(i + 3))) & mask) * 32);
                    _mm256_storeu_si256(p0.cast::<__m256i>(), a);
                    _mm256_storeu_si256(p1.cast::<__m256i>(), b);
                    _mm256_storeu_si256(p2.cast::<__m256i>(), c);
                    _mm256_storeu_si256(p3.cast::<__m256i>(), d);
                }
                i += 4;
            }
            if i + 2 <= n {
                let off = i * 16;
                let r0_lo = _mm256_loadu_si256(s0.add(off).cast::<__m256i>());
                let r1_lo = _mm256_loadu_si256(s1.add(off).cast::<__m256i>());
                let p0 = tile_ptr.add(((y_chunk | usize::from(*col_strips.get_unchecked(i))) & mask) * 32);
                let p1 = tile_ptr.add(((y_chunk | usize::from(*col_strips.get_unchecked(i + 1))) & mask) * 32);
                _mm256_storeu_si256(p0.cast::<__m256i>(), _mm256_permute2x128_si256::<0x20>(r0_lo, r1_lo));
                _mm256_storeu_si256(p1.cast::<__m256i>(), _mm256_permute2x128_si256::<0x31>(r0_lo, r1_lo));
                i += 2;
            }
            if i < n {
                let off = i * 16;
                let p0 = tile_ptr.add(((y_chunk | usize::from(*col_strips.get_unchecked(i))) & mask) * 32);
                _mm_storeu_si128(p0.cast::<__m128i>(), _mm_loadu_si128(s0.add(off).cast::<__m128i>()));
                _mm_storeu_si128(p0.add(16).cast::<__m128i>(), _mm_loadu_si128(s1.add(off).cast::<__m128i>()));
            }
        }
        ly += 2;
    }
}

#[inline(always)]
fn detile_strip_4x16<const BLOCK_LINES: usize>(
    tile64: &[[u8; 64]],
    col_strips: &[u16],
    y_line: usize,
    dst: &mut [u8],
    row_pitch: usize,
) {
    let mask = BLOCK_LINES - 1;
    let n = col_strips.len();
    let strip_bytes = n * 16;
    let (row0, rest) = dst.split_at_mut(row_pitch);
    let (row1, rest) = rest.split_at_mut(row_pitch);
    let (row2, row3) = rest.split_at_mut(row_pitch);
    let d0 = row0[..strip_bytes].as_chunks_mut::<16>().0;
    let d1 = row1[..strip_bytes].as_chunks_mut::<16>().0;
    let d2 = row2[..strip_bytes].as_chunks_mut::<16>().0;
    let d3 = row3[..strip_bytes].as_chunks_mut::<16>().0;
    assert!(tile64.len() == BLOCK_LINES);
    assert!(d0.len() == n && d1.len() == n && d2.len() == n && d3.len() == n);
    for i in 0..n {
        let idx = y_line | usize::from(col_strips[i]);
        debug_assert!(idx < BLOCK_LINES);
        let chunks = tile64[idx & mask].as_chunks::<16>().0;
        d0[i] = chunks[0];
        d1[i] = chunks[1];
        d2[i] = chunks[2];
        d3[i] = chunks[3];
    }
}

#[inline(always)]
fn tile_strip_4x16<const BLOCK_LINES: usize>(
    tile64: &mut [[u8; 64]],
    col_strips: &[u16],
    y_line: usize,
    src: &[u8],
    row_pitch: usize,
) {
    let mask = BLOCK_LINES - 1;
    let n = col_strips.len();
    let strip_bytes = n * 16;
    let s0 = src[..strip_bytes].as_chunks::<16>().0;
    let s1 = src[row_pitch..][..strip_bytes].as_chunks::<16>().0;
    let s2 = src[2 * row_pitch..][..strip_bytes].as_chunks::<16>().0;
    let s3 = src[3 * row_pitch..][..strip_bytes].as_chunks::<16>().0;
    assert!(tile64.len() == BLOCK_LINES);
    assert!(s0.len() == n && s1.len() == n && s2.len() == n && s3.len() == n);
    for i in 0..n {
        let idx = y_line | usize::from(col_strips[i]);
        debug_assert!(idx < BLOCK_LINES);
        let chunks = tile64[idx & mask].as_chunks_mut::<16>().0;
        chunks[0] = s0[i];
        chunks[1] = s1[i];
        chunks[2] = s2[i];
        chunks[3] = s3[i];
    }
}

#[inline(always)]
fn detile_strip_2<const STRIP: usize, const RUN: usize, const BLOCK_CHUNKS: usize>(
    tile: &[[u8; STRIP]],
    col_strips: &[u16],
    y_chunk: usize,
    dst: &mut [u8],
    row_pitch: usize,
) {
    let mask = BLOCK_CHUNKS - 1;
    let n = col_strips.len();
    let strip_bytes = n * RUN;
    let (row0, row1) = dst.split_at_mut(row_pitch);
    let d0 = row0[..strip_bytes].as_chunks_mut::<RUN>().0;
    let d1 = row1[..strip_bytes].as_chunks_mut::<RUN>().0;
    assert!(tile.len() == BLOCK_CHUNKS && d0.len() == n && d1.len() == n);
    for i in 0..n {
        let idx = y_chunk | usize::from(col_strips[i]);
        debug_assert!(idx < BLOCK_CHUNKS);
        let chunks = tile[idx & mask].as_chunks::<RUN>().0;
        d0[i] = chunks[0];
        d1[i] = chunks[1];
    }
}

#[inline(always)]
fn tile_strip_2<const STRIP: usize, const RUN: usize, const BLOCK_CHUNKS: usize>(
    tile: &mut [[u8; STRIP]],
    col_strips: &[u16],
    y_chunk: usize,
    src: &[u8],
    row_pitch: usize,
) {
    let mask = BLOCK_CHUNKS - 1;
    let n = col_strips.len();
    let strip_bytes = n * RUN;
    let s0 = src[..strip_bytes].as_chunks::<RUN>().0;
    let s1 = src[row_pitch..][..strip_bytes].as_chunks::<RUN>().0;
    assert!(tile.len() == BLOCK_CHUNKS && s0.len() == n && s1.len() == n);
    for i in 0..n {
        let idx = y_chunk | usize::from(col_strips[i]);
        debug_assert!(idx < BLOCK_CHUNKS);
        let chunks = tile[idx & mask].as_chunks_mut::<RUN>().0;
        chunks[0] = s0[i];
        chunks[1] = s1[i];
    }
}

#[inline]
fn copy_rows_runs<const N: usize, const SHIFT: u32, const DETILE: bool>(
    src: &[u8],
    dst: &mut [u8],
    block: &BlockCopy<'_>,
    col_runs: &[u16],
    ly_start: usize,
    tile_h: usize,
    row_bytes: usize,
) {
    let table = block.table;
    let block_end = block.block_start + block.block_bytes;
    if DETILE {
        let tiled = src[block.block_start..block_end].as_chunks::<N>().0;
        let mask = tiled.len() - 1;
        for ly in ly_start..tile_h {
            let yz_run = ((table.axes[1][block.y_offset + ly] as usize) | block.z_off) >> SHIFT;
            let lin_row = block.lin_base + ly * block.row_pitch;
            let linear = dst[lin_row..][..row_bytes].as_chunks_mut::<N>().0;
            for (out, &col) in linear.iter_mut().zip(col_runs) {
                let idx = yz_run | usize::from(col);
                debug_assert!(idx < tiled.len());
                *out = tiled[idx & mask];
            }
        }
    } else {
        let tiled = dst[block.block_start..block_end].as_chunks_mut::<N>().0;
        let mask = tiled.len() - 1;
        for ly in ly_start..tile_h {
            let yz_run = ((table.axes[1][block.y_offset + ly] as usize) | block.z_off) >> SHIFT;
            let lin_row = block.lin_base + ly * block.row_pitch;
            let linear = src[lin_row..][..row_bytes].as_chunks::<N>().0;
            for (input, &col) in linear.iter().zip(col_runs) {
                let idx = yz_run | usize::from(col);
                debug_assert!(idx < tiled.len());
                tiled[idx & mask] = *input;
            }
        }
    }
}

/// What a DXGI format stores per element: bytes, texels per element side
/// (4 for block compression), and whether its stencil is a second plane
/// (the GPU keeps depth and stencil apart).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    pub bytes: u32,
    pub block: u32,
    pub stencil: bool,
}

/// By DXGI format number. `None` for 96-bit, 1-bit, packed 4:2:2 and video
/// formats.
///
/// shortcut: those formats have no layout here; add them when a title uses
/// one.
pub fn format(dxgi: u32) -> Option<Format> {
    let (bytes, block, stencil) = match dxgi {
        1..=4 => (16, 1, false),
        9..=18 => (8, 1, false),
        19..=22 | 44..=47 => (4, 1, true),
        23..=43 | 67 | 87..=93 | 116 | 117 => (4, 1, false),
        48..=59 | 85 | 86 | 115 => (2, 1, false),
        118..=120 => (2, 1, true),
        60..=65 => (1, 1, false),
        70..=72 | 79..=81 => (8, 4, false),
        73..=78 | 82..=84 | 94..=99 => (16, 4, false),
        _ => return None,
    };
    Some(Format {
        bytes,
        block,
        stencil,
    })
}

/// A texture as the console allocates it: a D3D12-style description with
/// a swizzle mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextureDesc {
    pub dimension: Dimension,
    /// In texels.
    pub width: u32,
    pub height: u32,
    /// Depth of a 3D texture, else the array size.
    pub depth_or_array: u32,
    /// 0: the full chain.
    pub mips: u32,
    /// DXGI format number.
    pub format: u32,
    pub samples: u32,
    pub swizzle: Swizzle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plane {
    /// From the start of the texture.
    pub offset: u64,
    pub stencil: bool,
    pub layout: Layout,
}

/// Every data plane of a texture (depth, then stencil), placed one after
/// the other.
///
/// shortcut: no compression metadata planes (HTILE, CMASK, FMASK, DCC);
/// the console adds them to render targets and depth buffers unless the
/// description denies them, so those are smaller here than on the console.
/// The host GPU renders them, so nothing reads that memory; add the planes
/// if a title sizes a pool from console sizes and runs out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Texture {
    pub planes: Vec<Plane>,
    pub size: u64,
    pub alignment: u64,
}

impl Texture {
    pub fn new(desc: &TextureDesc) -> Result<Texture, Error> {
        let f = format(desc.format).ok_or(Error::Invalid)?;
        let depth3d = if desc.dimension == Dimension::Tex3d {
            desc.depth_or_array
        } else {
            1
        };
        let mips = match desc.mips {
            0 => 32 - desc.width.max(desc.height).max(depth3d).max(1).leading_zeros(),
            n => n,
        };
        let plane = |bytes| Desc {
            dimension: desc.dimension,
            width: desc.width,
            height: desc.height,
            depth: desc.depth_or_array,
            mips,
            element_bytes: bytes,
            block: f.block,
            samples: desc.samples.max(1),
            swizzle: desc.swizzle,
        };
        let mut planes = vec![Plane {
            offset: 0,
            stencil: false,
            layout: Layout::new(&plane(f.bytes))?,
        }];
        if f.stencil {
            let layout = Layout::new(&plane(1))?;
            let offset = planes[0].layout.size.next_multiple_of(layout.alignment);
            planes.push(Plane {
                offset,
                stencil: true,
                layout,
            });
        }
        let last = &planes[planes.len() - 1];
        let size = last.offset + last.layout.size;
        let alignment = planes.iter().map(|p| p.layout.alignment).max().unwrap_or(1);
        Ok(Texture {
            planes,
            size,
            alignment,
        })
    }

    /// Allocation-free computation of `(size, alignment)` matching
    /// `Texture::new(desc).map(|t| (t.size, t.alignment))` bit-for-bit.
    pub fn footprint(desc: &TextureDesc) -> Result<(u64, u64), Error> {
        let f = format(desc.format).ok_or(Error::Invalid)?;
        let depth3d = if desc.dimension == Dimension::Tex3d {
            desc.depth_or_array
        } else {
            1
        };
        let mips = match desc.mips {
            0 => 32 - desc.width.max(desc.height).max(depth3d).max(1).leading_zeros(),
            n => n,
        };
        let plane = |bytes| Desc {
            dimension: desc.dimension,
            width: desc.width,
            height: desc.height,
            depth: desc.depth_or_array,
            mips,
            element_bytes: bytes,
            block: f.block,
            samples: desc.samples.max(1),
            swizzle: desc.swizzle,
        };
        let (size0, align0) = Layout::footprint(&plane(f.bytes))?;
        if !f.stencil {
            return Ok((size0, align0));
        }
        let (size1, align1) = Layout::footprint(&plane(1))?;
        let offset1 = size0.next_multiple_of(align1);
        Ok((offset1 + size1, align0.max(align1)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_depth_pitch_must_cover_the_last_active_row() {
        let pixels = [1, 2, 0xcc, 0xcc, 3, 4, 5, 6, 0xcc, 0xcc, 7, 8];
        for swizzle in [Swizzle::LINEAR, Swizzle::SW_4KB_S] {
            let layout = Layout::new(&Desc {
                dimension: Dimension::Tex3d,
                depth: 2,
                width: 2,
                height: 2,
                mips: 2,
                element_bytes: 1,
                block: 1,
                samples: 1,
                swizzle,
            })
            .unwrap();
            let mut tiled = vec![0xaa; layout.size as usize];
            let mut back = [0xcc; 12];
            for pitch in [0, 5] {
                assert_eq!(
                    layout.tile(&mut tiled, 0, 0, &pixels, 4, pitch),
                    Err(Error::TooSmall)
                );
                assert!(tiled.iter().all(|&b| b == 0xaa));
                assert_eq!(
                    layout.detile(&tiled, 0, 0, &mut back, 4, pitch),
                    Err(Error::TooSmall)
                );
                assert_eq!(back, [0xcc; 12]);
            }
            // The next slice may start immediately after the last active pixel.
            layout.tile(&mut tiled, 0, 0, &pixels, 4, 6).unwrap();
            layout.detile(&tiled, 0, 0, &mut back, 4, 6).unwrap();
            assert_eq!(back, pixels);
            // Mip 1 has only one slice and needs no depth pitch.
            layout.tile(&mut tiled, 1, 0, &[42], 1, 0).unwrap();
            let mut mip = [0];
            layout.detile(&tiled, 1, 0, &mut mip, 1, 0).unwrap();
            assert_eq!(mip, [42]);
        }
    }

    /// A thick 3D RGBA8 `SW_64KB_S` volume; `mips` 0 is the full chain.
    fn thick_rgba8(width: u32, height: u32, depth: u32, mips: u32) -> Layout {
        let tex = Texture::new(&TextureDesc {
            dimension: Dimension::Tex3d,
            width,
            height,
            depth_or_array: depth,
            mips,
            format: 28,
            samples: 1,
            swizzle: Swizzle(9),
        })
        .unwrap();
        let l = tex.planes[0].layout.clone();
        assert!(l.thick);
        assert_eq!(l.block, [32, 32, 16]);
        l
    }

    #[test]
    fn thick_3d_slabs_repeat_the_whole_chain_like_addrlib() {
        // #3845 (clouds): 64x64x32 has two 16-slice slabs. addrlib
        // (Gfx10Lib::ComputeSurfaceAddrFromCoordMacroTiled) places slab `s`
        // at `s * sliceSize * blockSlices + macroBlockOffset`, where
        // sliceSize is one depth slice of the whole chain: 16 KiB (mip 0)
        // + 4 KiB (mip 1) + 64 KiB / 16 (tail) = 0x6000.
        let l = thick_rgba8(64, 64, 32, 0);
        assert_eq!(l.first_tail_mip, 2);
        assert_eq!(l.slices, 2);
        assert_eq!(l.slice_size, 0x60000);
        assert_eq!(l.size, 0xC0000);
        // macroBlockOffset: the tail block, then one slab of each mip.
        assert_eq!(l.mips[1].offset, 0x10000);
        assert_eq!(l.mips[0].offset, 0x20000);
        // Slab 1 of mip 0 lies one whole chain further, not right after
        // slab 0 of mip 0 (0x60000, as #1436 packed it).
        assert_eq!(l.offset(0, 0, 0, 0).unwrap(), 0x20000);
        assert_eq!(l.offset(0, 0, 0, 16).unwrap(), 0x80000);
        assert_eq!(l.offset(1, 0, 0, 0).unwrap(), 0x10000);
        let tail = l.mips[2].tail.unwrap();
        assert_eq!(l.offset(2, 0, 0, 0).unwrap(), u64::from(tail.offset));
    }

    #[test]
    fn thick_3d_partial_last_slab_takes_a_whole_slab() {
        // Depth 17 rounds up to two 16-slice slabs, like 32.
        let l = thick_rgba8(64, 64, 17, 0);
        assert_eq!(l.first_tail_mip, 2);
        assert_eq!(l.slices, 2);
        assert_eq!(l.slice_size, 0x60000);
        assert_eq!(l.size, 0xC0000);
        assert_eq!(l.mips[0].depth, 17);
        assert_eq!(l.offset(0, 0, 0, 16).unwrap(), 0x80000);
        assert_eq!(l.offset(0, 0, 0, 17), Err(Error::Invalid));
        // One mip: a slab is 16 slices of 64x64 elements.
        let l = thick_rgba8(64, 64, 17, 1);
        assert_eq!((l.slices, l.slice_size, l.size), (2, 0x40000, 0x80000));
        assert_eq!(l.offset(0, 0, 0, 16).unwrap(), 0x40000);
    }

    #[test]
    fn thick_3d_shallower_than_a_block_takes_one_slab() {
        // Depth 8 rounds up to one 16-slice slab.
        let l = thick_rgba8(64, 64, 8, 0);
        assert_eq!(l.first_tail_mip, 2);
        assert_eq!((l.slices, l.slice_size, l.size), (1, 0x60000, 0x60000));
        assert_eq!(l.mips[0].offset, 0x20000);
        let last = l.offset(0, 0, 0, 7).unwrap();
        assert!((0x20000..0x30000).contains(&last) && last != 0x20000);
        assert_eq!(l.offset(0, 0, 0, 8), Err(Error::Invalid));
        let l = thick_rgba8(64, 64, 8, 1);
        assert_eq!((l.slices, l.slice_size, l.size), (1, 0x40000, 0x40000));
    }

    #[test]
    fn thick_3d_deep_tail_repeats_in_every_slab() {
        // IsInMipTail looks at width and height only, so a 16x16x64 volume
        // is all tail, and each of its four slabs holds a tail block.
        let l = thick_rgba8(16, 16, 64, 0);
        assert_eq!(l.first_tail_mip, 0);
        assert_eq!(l.slices, 4);
        assert_eq!(l.slice_size, 0x10000);
        assert_eq!(l.size, 0x40000);
        let first = l.offset(0, 0, 0, 0).unwrap();
        assert!(first < 0x10000);
        for s in 1..4 {
            let slab = first + 0x10000 * u64::from(s);
            assert_eq!(l.offset(0, 0, 0, 16 * s).unwrap(), slab);
        }
    }

    #[test]
    fn thick_3d_mip_chain_shrinks_and_round_trips() {
        // 64KB SW_64KB_S (9), RGBA8 (4 BPE), 128x128x64 full mip chain.
        let tex = Texture::new(&TextureDesc {
            dimension: Dimension::Tex3d,
            width: 128,
            height: 128,
            depth_or_array: 64,
            mips: 0,
            format: 28,
            samples: 1,
            swizzle: Swizzle(9),
        })
        .unwrap();
        let l = &tex.planes[0].layout;
        assert!(l.thick);
        assert_eq!(l.block, [32, 32, 16]);
        assert_eq!(l.first_tail_mip, 3);
        // Each 16-slice slab holds the whole chain: the tail block (64 KiB),
        // then one slab of mip 2 (32x32: 64 KiB), mip 1 (64x64: 256 KiB)
        // and mip 0 (128x128: 1 MiB). Four slabs.
        assert_eq!(l.mips[2].offset, 64 * 1024);
        assert_eq!(l.mips[1].offset, 128 * 1024);
        assert_eq!(l.mips[0].offset, 384 * 1024);
        assert_eq!(l.slice_size, 1408 * 1024);
        assert_eq!(l.size, 4 * 1408 * 1024);

        // Verify distinct offsets and valid tail base offset matching Layout::offset.
        let mut ranges: Vec<(u64, u64)> = Vec::new();
        let mut tiled = vec![0u8; l.size as usize];
        for mip in 0..l.mips.len() as u32 {
            let m = &l.mips[mip as usize];
            if let Some(t) = m.tail {
                assert_eq!(u64::from(t.offset), l.offset(mip, 0, 0, 0).unwrap());
            } else {
                let slab = u64::from(m.pitch) * u64::from(m.rows) * 16 * 4;
                for s in 0..u64::from(m.depth_pitch / 16) {
                    let start = s * l.slice_size + m.offset;
                    ranges.push((start, start + slab));
                }
            }
            let row_pitch = m.width as usize * 4;
            let depth_pitch = m.height as usize * row_pitch;
            let linear_len = m.depth as usize * depth_pitch;
            let src: Vec<u8> = (0..linear_len)
                .map(|i| ((i as u32 + mip * 17) & 0xff) as u8)
                .collect();
            l.tile(&mut tiled, mip, 0, &src, row_pitch, depth_pitch)
                .unwrap();
            let mut roundtrip = vec![0u8; linear_len];
            l.detile(&tiled, mip, 0, &mut roundtrip, row_pitch, depth_pitch)
                .unwrap();
            assert_eq!(roundtrip, src, "mip {mip} 3D round-trip mismatch");
        }
        ranges.sort_by_key(|r| r.0);
        for w in ranges.windows(2) {
            assert!(w[0].1 <= w[1].0, "overlapping mips: {:?} vs {:?}", w[0], w[1]);
        }
        assert!(ranges.iter().all(|&(start, _)| start >= l.alignment));
    }

    #[test]
    fn block_log2_matches_block_and_tile_detile_round_trips() {
        for (dim, swizzle, bpe, width, height, depth) in [
            (Dimension::Tex2d, Swizzle::LINEAR, 4, 37, 19, 1),
            (Dimension::Tex2d, Swizzle::SW_64KB_S, 4, 128, 64, 1),
            (Dimension::Tex2d, Swizzle::SW_64KB_D, 16, 64, 32, 1),
            (Dimension::Tex3d, Swizzle::SW_64KB_S, 4, 32, 16, 12),
        ] {
            let layout = Layout::new(&Desc {
                dimension: dim,
                width,
                height,
                depth,
                mips: 2,
                element_bytes: bpe,
                block: 1,
                samples: 1,
                swizzle,
            })
            .unwrap();
            for i in 0..3 {
                assert_eq!(1u32 << layout.block_log2[i], layout.block[i]);
            }
            let row_pitch = width as usize * bpe as usize;
            let depth_pitch = row_pitch * height as usize;
            let linear: Vec<u8> = (0..(depth_pitch * depth as usize))
                .map(|i| ((i * 31 + 7) & 0xff) as u8)
                .collect();
            let mut tiled = vec![0u8; layout.size as usize];
            layout.tile(&mut tiled, 0, 0, &linear, row_pitch, depth_pitch).unwrap();
            let mut round = vec![0u8; linear.len()];
            layout.detile(&tiled, 0, 0, &mut round, row_pitch, depth_pitch).unwrap();
            assert_eq!(round, linear);
        }
    }

    fn desc(
        dimension: Dimension,
        [width, height, depth]: [u32; 3],
        mips: u32,
        element_bytes: u32,
        block: u32,
        swizzle: Swizzle,
    ) -> Desc {
        Desc {
            dimension,
            width,
            height,
            depth,
            mips,
            element_bytes,
            block,
            samples: 1,
            swizzle,
        }
    }

    #[test]
    fn rejects_dimensions_beyond_d3d12_limits() {
        for (dimension, shape) in [
            (Dimension::Tex1d, [1, 1, MAX_ARRAY_SIZE + 1]),
            (Dimension::Tex2d, [1, 1, MAX_ARRAY_SIZE + 1]),
            (Dimension::Tex3d, [MAX_3D_EXTENT + 1, 1, 1]),
            (Dimension::Tex3d, [1, MAX_3D_EXTENT + 1, 1]),
            (Dimension::Tex3d, [1, 1, MAX_3D_EXTENT + 1]),
        ] {
            let d = desc(dimension, shape, 1, 4, 1, Swizzle::LINEAR);
            assert_eq!(Layout::new(&d), Err(Error::Invalid), "{d:?}");
        }
    }

    #[test]
    fn rejects_1d_block_compressed_textures() {
        let d = desc(Dimension::Tex1d, [64, 1, 1], 1, 16, 4, Swizzle::LINEAR);
        assert_eq!(Layout::new(&d), Err(Error::Invalid));
    }

    #[test]
    fn rejects_mips_past_the_full_dimension_chain() {
        let d = desc(Dimension::Tex2d, [1, 1, 1], 2, 4, 1, Swizzle::LINEAR);
        assert_eq!(Layout::new(&d), Err(Error::Invalid));
    }

    #[test]
    fn accepts_d3d12_array_and_3d_dimension_boundaries() {
        let one_d = desc(
            Dimension::Tex1d,
            [MAX_EXTENT, 1, MAX_ARRAY_SIZE],
            15,
            1,
            1,
            Swizzle::LINEAR,
        );
        assert!(Layout::new(&one_d).is_ok());

        let two_d_array = desc(
            Dimension::Tex2d,
            [1, 1, MAX_ARRAY_SIZE],
            1,
            1,
            1,
            Swizzle::LINEAR,
        );
        assert!(Layout::new(&two_d_array).is_ok());

        let three_d = desc(
            Dimension::Tex3d,
            [MAX_3D_EXTENT, 1, 1],
            12,
            1,
            1,
            Swizzle::LINEAR,
        );
        assert!(Layout::new(&three_d).is_ok());
    }

    fn fill_pattern(buf: &mut [u8], seed: u64) {
        let mut x = seed ^ 0x9e37_79b9_7f4a_7c15;
        for chunk in buf.chunks_mut(8) {
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            let bytes = x.wrapping_mul(0x2545_f491_4f6c_dd1d).to_le_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
    }

    fn verify_layout(d: Desc, extra_row_pad: usize) {
        let layout = Layout::new(&d).expect("valid layout");
        assert!(layout.addressable());
        let mut tiled = vec![0u8; layout.size as usize];
        fill_pattern(&mut tiled, 0x1234_5678);
        let bpe = d.element_bytes as usize;
        let slices = if d.dimension == Dimension::Tex3d {
            1
        } else {
            layout.slices
        };

        for mip in 0..d.mips {
            let m = &layout.mips[mip as usize];
            let row_bytes = m.width as usize * bpe;
            let row_pitch = (row_bytes + extra_row_pad).next_multiple_of(256);
            let depth_pitch = row_pitch * m.height as usize;
            let linear_len = depth_pitch * m.depth as usize;
            let mut linear = vec![0xAAu8; linear_len];

            for slice in 0..slices {
                linear.fill(0xAA);
                layout
                    .detile(&tiled, mip, slice, &mut linear, row_pitch, depth_pitch)
                    .unwrap();
                let mut retiled = vec![0x5Au8; layout.size as usize];
                layout
                    .tile(&mut retiled, mip, slice, &linear, row_pitch, depth_pitch)
                    .unwrap();

                for z in 0..m.depth {
                    let z_arg = if d.dimension == Dimension::Tex3d {
                        z
                    } else {
                        slice
                    };
                    for y in 0..m.height {
                        for x in 0..m.width {
                            let off = layout.offset(mip, x, y, z_arg).unwrap() as usize;
                            let lin = z as usize * depth_pitch
                                + y as usize * row_pitch
                                + x as usize * bpe;
                            assert_eq!(
                                &linear[lin..lin + bpe],
                                &tiled[off..off + bpe],
                                "detile {d:?} m={mip} ({x},{y},{z})"
                            );
                            assert_eq!(
                                &retiled[off..off + bpe],
                                &tiled[off..off + bpe],
                                "tile {d:?} m={mip} ({x},{y},{z})"
                            );
                        }
                    }
                }

                // Also verify detile on a truncated buffer of exact `bytes_from(mip)` length.
                let min_bytes = layout.bytes_from(mip) as usize;
                if min_bytes < tiled.len() {
                    let mut linear_min = vec![0x55u8; linear_len];
                    layout
                        .detile(
                            &tiled[..min_bytes],
                            mip,
                            slice,
                            &mut linear_min,
                            row_pitch,
                            depth_pitch,
                        )
                        .unwrap();
                    for z in 0..m.depth {
                        for y in 0..m.height {
                            let row = z as usize * depth_pitch + y as usize * row_pitch;
                            assert_eq!(
                                &linear_min[row..row + row_bytes],
                                &linear[row..row + row_bytes]
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn detile_and_tile_match_offset_across_2d_swizzles_sizes_and_mips() {
        let swizzles = [
            Swizzle::LINEAR,
            Swizzle::SW_256B_S,
            Swizzle::SW_256B_D,
            Swizzle::SW_4KB_S,
            Swizzle::SW_4KB_D,
            Swizzle::SW_64KB_S,
            Swizzle::SW_64KB_D,
        ];
        // Power-of-two, odd, non-block-aligned, partial/multi macro-tiles, and mip tails.
        let shapes: &[(u32, u32, u32, u32)] = &[
            (1, 1, 1, 1),
            (3, 5, 1, 1),
            (13, 7, 1, 4),
            (65, 67, 1, 7),
            (128, 128, 2, 8),
            (260, 132, 1, 5),
        ];
        for swizzle in swizzles {
            for &bpe in &[1u32, 2, 4, 8, 16] {
                let blk = if bpe >= 8 { 4 } else { 1 };
                for &(w, h, depth, mips) in shapes {
                    verify_layout(
                        desc(
                            Dimension::Tex2d,
                            [w * blk, h * blk, depth],
                            mips,
                            bpe,
                            blk,
                            swizzle,
                        ),
                        0,
                    );
                }
            }
        }
    }

    #[test]
    fn detile_and_tile_match_offset_for_non_minimal_pitch_and_odd_blocks() {
        for swizzle in [
            Swizzle::SW_64KB_S,
            Swizzle::SW_64KB_D,
            Swizzle::SW_4KB_S,
            Swizzle::SW_4KB_D,
        ] {
            for &bpe in &[1u32, 2, 4, 8, 16] {
                verify_layout(
                    desc(Dimension::Tex2d, [197, 131, 1], 4, bpe, 1, swizzle),
                    512,
                );
            }
        }
    }

    #[test]
    fn detile_and_tile_match_offset_for_3d_thick_and_1d() {
        for swizzle in [Swizzle::LINEAR, Swizzle::SW_4KB_S, Swizzle::SW_64KB_S] {
            for &bpe in &[1u32, 2, 4, 8, 16] {
                verify_layout(desc(Dimension::Tex3d, [35, 19, 19], 4, bpe, 1, swizzle), 0);
            }
        }
        for swizzle in [
            Swizzle::LINEAR,
            Swizzle::SW_256B_S,
            Swizzle::SW_4KB_S,
            Swizzle::SW_64KB_S,
        ] {
            for &bpe in &[1u32, 4, 16] {
                verify_layout(desc(Dimension::Tex1d, [137, 1, 3], 3, bpe, 1, swizzle), 0);
            }
        }
    }

    #[test]
    fn detile_and_tile_handle_unaligned_slices_and_tight_pitches() {
        let layout = Layout::new(&desc(
            Dimension::Tex2d,
            [133, 71, 1],
            1,
            4,
            1,
            Swizzle::SW_64KB_S,
        ))
        .unwrap();
        let m = &layout.mips[0];
        let row_pitch = m.width as usize * 4 + 3;
        let depth_pitch = row_pitch * m.height as usize;
        let mut tiled_buf = vec![0u8; layout.size as usize + 3];
        fill_pattern(&mut tiled_buf, 0xABCD_EF01);
        let tiled = &tiled_buf[1..1 + layout.size as usize];
        let mut linear_buf = vec![0xEEu8; depth_pitch + 3];
        let linear = &mut linear_buf[1..1 + depth_pitch];
        let mut retiled_buf = vec![0x33u8; layout.size as usize + 3];
        let retiled = &mut retiled_buf[1..1 + layout.size as usize];

        layout
            .detile(tiled, 0, 0, linear, row_pitch, depth_pitch)
            .unwrap();
        layout
            .tile(retiled, 0, 0, linear, row_pitch, depth_pitch)
            .unwrap();
        for y in 0..m.height {
            for x in 0..m.width {
                let off = layout.offset(0, x, y, 0).unwrap() as usize;
                let lin = y as usize * row_pitch + x as usize * 4;
                assert_eq!(&linear[lin..lin + 4], &tiled[off..off + 4]);
                assert_eq!(&retiled[off..off + 4], &tiled[off..off + 4]);
            }
        }
    }

    #[test]
    fn swizzle_tables_select_coalesced_strips_for_all_thin_patterns() {
        for block_idx in 0..3 {
            for elem_log2 in 0..5 {
                assert_eq!(
                    SWIZZLE_TABLES[0][elem_log2][block_idx].strip,
                    StripKind::Rows4x16
                );
            }
            assert_eq!(SWIZZLE_TABLES[1][0][block_idx].strip, StripKind::SingleRow);
            assert_eq!(SWIZZLE_TABLES[1][1][block_idx].strip, StripKind::Rows4x16);
            assert_eq!(SWIZZLE_TABLES[1][2][block_idx].strip, StripKind::Rows4x16);
            assert_eq!(SWIZZLE_TABLES[1][3][block_idx].strip, StripKind::Rows2x16);
            assert_eq!(SWIZZLE_TABLES[1][4][block_idx].strip, StripKind::Rows2x32);
        }
        // Every table a layout can select copies whole runs (`copy_block`
        // has no per-element row path); thick ones copy a row at a time.
        // Thick tables exist for 4 KiB and 64 KiB blocks only.
        for (kind, by_element) in SWIZZLE_TABLES.iter().enumerate() {
            for by_block in by_element {
                for (block_idx, table) in by_block.iter().enumerate() {
                    if kind == 2 && block_idx == 0 {
                        continue;
                    }
                    assert!(
                        matches!(table.run_bytes, 4 | 8 | 16 | 32),
                        "kind {kind} block {block_idx}: run_bytes {}",
                        table.run_bytes
                    );
                    if kind == 2 {
                        assert_eq!(table.strip, StripKind::SingleRow, "thick block {block_idx}");
                    }
                }
            }
        }
    }

    /// Straightforward element-run walk kept as a test oracle for the
    /// macro-tile copies. Its offsets come from `pattern` and `spread`
    /// directly, not from the swizzle tables, so a wrong table entry shows
    /// up as a difference. Copying equal runs as fixed-size chunks produces
    /// the same bytes as copying every run with `copy_run`, done here.
    fn reference_walk<const DETILE: bool>(
        l: &Layout,
        src: &[u8],
        dst: &mut [u8],
        mip: u32,
        slice: u32,
        row_pitch: usize,
        depth_pitch: usize,
    ) -> Result<(), Error> {
        let m = l.mips.get(mip as usize).ok_or(Error::Invalid)?;
        let depth = m.depth;
        let first = if l.desc.dimension == Dimension::Tex3d {
            if slice != 0 {
                return Err(Error::Invalid);
            }
            0
        } else {
            slice
        };
        if first >= l.slices {
            return Err(Error::Invalid);
        }
        if !l.addressable() {
            return Err(Error::Unsupported);
        }
        let n = l.desc.element_bytes as usize;
        let bytes = m.width as usize * n;
        let need = (depth as usize - 1)
            .checked_mul(depth_pitch)
            .zip((m.height as usize - 1).checked_mul(row_pitch))
            .and_then(|(depth_offset, row_offset)| depth_offset.checked_add(row_offset))
            .and_then(|offset| offset.checked_add(bytes))
            .ok_or(Error::TooSmall)?;
        let (tiled_len, linear_len) = if DETILE {
            (src.len(), dst.len())
        } else {
            (dst.len(), src.len())
        };
        if tiled_len < l.bytes_from(mip) as usize || linear_len < need || row_pitch < bytes {
            return Err(Error::TooSmall);
        }
        if l.desc.swizzle == Swizzle::LINEAR {
            for z in 0..depth {
                let (s, _) = l.split(first + z);
                let base = u64::from(s) * l.slice_size + m.offset;
                for y in 0..m.height {
                    let linear_row = z as usize * depth_pitch + y as usize * row_pitch;
                    let tiled_row = base + u64::from(y) * u64::from(m.pitch) * n as u64;
                    copy_run::<DETILE>(src, dst, tiled_row as usize, linear_row, bytes);
                }
            }
            return Ok(());
        }
        let kind = if l.thick {
            2
        } else {
            usize::from(l.desc.swizzle.display())
        };
        let block_log2 = l.desc.swizzle.block_log2().expect("tiled swizzle");
        let pattern = pattern(kind, l.desc.element_bytes.trailing_zeros(), block_log2)
            .map(|bits| spread(&bits));
        let log2 = l.alignment.trailing_zeros();
        let [bw_l2, bh_l2, _] = l.block_log2;
        let row = |y: u32, z: u32| {
            let y = y + m.tail.map_or(0, |t| t.y);
            let z = z + m.tail.map_or(0, |t| t.z);
            let blocks = u64::from(y >> bh_l2) * u64::from(m.pitch >> bw_l2);
            (blocks << log2)
                + u64::from(pattern[1][(y & ((1 << bh_l2) - 1)) as usize] | pattern[2][z as usize])
        };
        let column = |x: u32| {
            let x = x + m.tail.map_or(0, |t| t.x);
            (u64::from(x >> bw_l2) << log2)
                + u64::from(pattern[0][(x & ((1 << bw_l2) - 1)) as usize])
        };
        let mut runs = Vec::new();
        let mut first_linear = 0;
        let mut first_tiled = column(0) as usize;
        for x in 1..m.width {
            let offset = column(x) as usize;
            let at = x as usize * n;
            if offset != first_tiled + (at - first_linear) {
                runs.push((first_tiled, first_linear, at - first_linear));
                first_tiled = offset;
                first_linear = at;
            }
        }
        runs.push((first_tiled, first_linear, bytes - first_linear));
        for z in 0..depth {
            let (s, inner) = l.split(first + z);
            let base = u64::from(s) * l.slice_size + m.offset;
            for y in 0..m.height {
                let linear_row = z as usize * depth_pitch + y as usize * row_pitch;
                let tiled_row = (base + row(y, inner)) as usize;
                for &(tiled, linear, len) in &runs {
                    copy_run::<DETILE>(src, dst, tiled_row + tiled, linear_row + linear, len);
                }
            }
        }
        Ok(())
    }

    /// Xorshift64: a seeded, reproducible source of test layouts.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }

        fn pick<T: Copy>(&mut self, items: &[T]) -> T {
            items[self.below(items.len() as u64) as usize]
        }
    }

    /// Mips in a full chain for the largest side.
    fn full_chain(sides: &[u32]) -> u32 {
        32 - sides.iter().copied().max().unwrap_or(1).leading_zeros()
    }

    /// Any description, valid or not: `Layout::new` sorts them out.
    fn random_desc(rng: &mut Rng) -> Desc {
        let dimension = rng.pick(&[Dimension::Tex1d, Dimension::Tex2d, Dimension::Tex3d]);
        let width = 1 + rng.below(300) as u32;
        let height = match dimension {
            Dimension::Tex1d => 1,
            _ => 1 + rng.below(300) as u32,
        };
        let depth = match dimension {
            Dimension::Tex3d => 1 + rng.below(40) as u32,
            _ => 1 + rng.below(4) as u32,
        };
        let sides: &[u32] = match dimension {
            Dimension::Tex3d => &[width, height, depth],
            _ => &[width, height],
        };
        let mips = 1 + rng.below(u64::from(full_chain(sides))) as u32;
        let samples = if rng.below(16) == 0 {
            rng.pick(&[2, 4])
        } else {
            1
        };
        Desc {
            samples,
            ..desc(
                dimension,
                [width, height, depth],
                mips,
                rng.pick(&[1, 2, 4, 8, 16]),
                rng.pick(&[1, 4]),
                Swizzle(rng.below(30) as u32),
            )
        }
    }

    /// The first byte where two buffers differ, for a readable failure.
    fn assert_same_bytes(got: &[u8], want: &[u8], what: &str) {
        assert_eq!(got.len(), want.len(), "{what}: length");
        if got == want {
            return;
        }
        if let Some(at) = got.iter().zip(want).position(|(a, b)| a != b) {
            panic!(
                "{what}: first difference at byte {at}: got {:#04x}, want {:#04x}",
                got[at], want[at]
            );
        }
    }

    /// Detiles and tiles every mip (and one past the last) of `l` with the
    /// macro-tile walk and the reference, over random pitches, buffer lengths
    /// (exact, one short, whole texture) and slices (one past the last
    /// included), and compares the results and the whole buffers: bytes
    /// outside the subresource and in row padding must stay untouched.
    fn check_against_reference(l: &Layout, rng: &mut Rng) {
        let n = l.desc.element_bytes as usize;
        let slices = if l.desc.dimension == Dimension::Tex3d {
            1
        } else {
            l.slices
        };
        let mut tiled_full = vec![0u8; l.size as usize];
        fill_pattern(&mut tiled_full, rng.next());
        for mip in 0..=l.desc.mips {
            let (width, height, depth) = l
                .mips
                .get(mip as usize)
                .map_or((1, 1, 1), |m| (m.width, m.height, m.depth));
            let bytes = width as usize * n;
            let from = l.bytes_from(mip) as usize;
            for trial in 0..2 {
                let row_pitch = bytes + rng.pick(&[0, 3, 256]);
                let depth_pitch = row_pitch * height as usize + rng.pick(&[0, 5]);
                let need =
                    (depth as usize - 1) * depth_pitch + (height as usize - 1) * row_pitch + bytes;
                // Trial 0 fits; trial 1 may be short or name a missing slice.
                let (linear_len, tiled_len, slice) = if trial == 0 {
                    let slice = rng.below(u64::from(slices)) as u32;
                    (need, rng.pick(&[from, l.size as usize]), slice)
                } else {
                    let slice = rng.below(u64::from(slices) + 1) as u32;
                    let tiled_len = rng.pick(&[from.saturating_sub(1), from, l.size as usize]);
                    (need - rng.pick(&[0, 1]), tiled_len, slice)
                };
                let ctx = format!(
                    "{:?} mip={mip} slice={slice} row_pitch={row_pitch} \
                     depth_pitch={depth_pitch} linear_len={linear_len} tiled_len={tiled_len}",
                    l.desc
                );
                let tiled = &tiled_full[..tiled_len];

                let mut want = vec![0xAAu8; linear_len];
                let mut got = want.clone();
                let want_result =
                    reference_walk::<true>(l, tiled, &mut want, mip, slice, row_pitch, depth_pitch);
                let got_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    l.detile(tiled, mip, slice, &mut got, row_pitch, depth_pitch)
                }))
                .unwrap_or_else(|_| panic!("detile panicked: {ctx}"));
                assert_eq!(got_result, want_result, "detile result: {ctx}");
                assert_same_bytes(&got, &want, &format!("detile bytes: {ctx}"));

                let mut linear = vec![0u8; linear_len];
                fill_pattern(&mut linear, rng.next());
                let mut want = tiled.to_vec();
                let mut got = want.clone();
                let want_result = reference_walk::<false>(
                    l,
                    &linear,
                    &mut want,
                    mip,
                    slice,
                    row_pitch,
                    depth_pitch,
                );
                let got_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    l.tile(&mut got, mip, slice, &linear, row_pitch, depth_pitch)
                }))
                .unwrap_or_else(|_| panic!("tile panicked: {ctx}"));
                assert_eq!(got_result, want_result, "tile result: {ctx}");
                assert_same_bytes(&got, &want, &format!("tile bytes: {ctx}"));
            }
        }
    }

    #[test]
    fn detile_and_tile_match_reference_walk() {
        const SHAPES_2D: [[u32; 2]; 10] = [
            [1, 1],
            [2, 3],
            [15, 17],
            [16, 16],
            [17, 4],
            [255, 257],
            [256, 256],
            [257, 129],
            [1024, 4],
            [4, 1024],
        ];
        const SHAPES_3D: [[u32; 3]; 4] = [[1, 1, 1], [8, 8, 8], [33, 17, 9], [64, 32, 33]];
        let mut rng = Rng(0x1716_5eed_d00d_f00d);
        let check = |d: Desc, rng: &mut Rng| match Layout::new(&d) {
            Ok(l) => {
                check_against_reference(&l, rng);
                1
            }
            Err(_) => 0,
        };
        let mut checked = 0;
        for swizzle in [0, 1, 2, 5, 6, 9, 10].map(Swizzle) {
            for element_bytes in [1, 2, 4, 8, 16] {
                for block in [1, 4] {
                    for [w, h] in SHAPES_2D {
                        for mips in [1, full_chain(&[w, h])] {
                            let d = desc(
                                Dimension::Tex2d,
                                [w, h, 1],
                                mips,
                                element_bytes,
                                block,
                                swizzle,
                            );
                            checked += check(d, &mut rng);
                        }
                    }
                    for shape in SHAPES_3D {
                        for mips in [1, full_chain(&shape)] {
                            let d =
                                desc(Dimension::Tex3d, shape, mips, element_bytes, block, swizzle);
                            checked += check(d, &mut rng);
                        }
                    }
                }
            }
        }
        // 7 swizzles x 5 sizes x 2 blocks x 10 shapes x 2 chains, plus the
        // 3D shapes of the 3 swizzles 3D textures can use.
        assert_eq!(checked, 7 * 5 * 2 * 10 * 2 + 3 * 5 * 2 * 4 * 2);
        checked = 0;
        for _ in 0..500 {
            let d = random_desc(&mut rng);
            checked += check(d, &mut rng);
        }
        assert!(
            checked > 100,
            "only {checked} random descriptions were valid"
        );
    }

    #[test]
    fn swizzle_tables_contig4_matches_expected_patterns() {
        for block_log2 in [8u32, 12, 16] {
            // Standard BC1 (8B) and BC7 (16B) form contiguous 4x64B = 256B micro-tiles.
            assert!(swizzle_table(0, 3, block_log2).0.strips_contig4);
            assert!(swizzle_table(0, 4, block_log2).0.strips_contig4);
            // Display BC1 (8B) forms contiguous 4x32B = 128B chunks.
            assert!(swizzle_table(1, 3, block_log2).0.strips_contig4);
        }
    }

    #[test]
    fn walk_opts_legacy_and_fast_match_reference_across_all_modes() {
        let legacy = WalkOpts {
            simd: false,
            tail_fast: false,
            linear_fast: false,
        };
        let fast = WalkOpts {
            simd: true,
            tail_fast: true,
            linear_fast: true,
        };
        const SHAPES_2D: [[u32; 2]; 8] = [
            [1, 1],
            [3, 5],
            [17, 19],
            [64, 64],
            [128, 96],
            [256, 256],
            [300, 180],
            [512, 512],
        ];
        let mut rng = Rng(0x2026_1210_cafe_babe);
        for swizzle in [0, 1, 2, 5, 6, 9, 10].map(Swizzle) {
            for element_bytes in [1, 2, 4, 8, 16] {
                for block in [1, 4] {
                    for [w, h] in SHAPES_2D {
                        let d = desc(
                            Dimension::Tex2d,
                            [w, h, 1],
                            full_chain(&[w, h]),
                            element_bytes,
                            block,
                            swizzle,
                        );
                        let l = Layout::new(&d).unwrap();
                        let mut tiled_full = vec![0u8; l.size as usize];
                        fill_pattern(&mut tiled_full, rng.next());
                        for mip in 0..d.mips {
                            let m = &l.mips[mip as usize];
                            let row_bytes = m.width as usize * element_bytes as usize;
                            for extra in [0usize, 7, 256 - (row_bytes % 256)] {
                                let row_pitch = row_bytes + extra;
                                let depth_pitch = row_pitch * m.height as usize;
                                let mut want = vec![0xAAu8; depth_pitch];
                                let mut got_legacy = want.clone();
                                let mut got_fast = want.clone();
                                reference_walk::<true>(
                                    &l,
                                    &tiled_full,
                                    &mut want,
                                    mip,
                                    0,
                                    row_pitch,
                                    depth_pitch,
                                )
                                .unwrap();
                                l.walk_with::<true>(
                                    &tiled_full,
                                    &mut got_legacy,
                                    mip,
                                    0,
                                    row_pitch,
                                    depth_pitch,
                                    legacy,
                                )
                                .unwrap();
                                l.walk_with::<true>(
                                    &tiled_full,
                                    &mut got_fast,
                                    mip,
                                    0,
                                    row_pitch,
                                    depth_pitch,
                                    fast,
                                )
                                .unwrap();
                                assert_same_bytes(
                                    &got_legacy,
                                    &want,
                                    &format!("legacy detile {d:?} mip={mip} pitch={row_pitch}"),
                                );
                                assert_same_bytes(
                                    &got_fast,
                                    &want,
                                    &format!("fast detile {d:?} mip={mip} pitch={row_pitch}"),
                                );

                                // Reverse: tile
                                let mut lin_src = vec![0u8; depth_pitch];
                                fill_pattern(&mut lin_src, rng.next());
                                let mut want_t = tiled_full.clone();
                                let mut got_t_legacy = tiled_full.clone();
                                let mut got_t_fast = tiled_full.clone();
                                reference_walk::<false>(
                                    &l,
                                    &lin_src,
                                    &mut want_t,
                                    mip,
                                    0,
                                    row_pitch,
                                    depth_pitch,
                                )
                                .unwrap();
                                l.walk_with::<false>(
                                    &lin_src,
                                    &mut got_t_legacy,
                                    mip,
                                    0,
                                    row_pitch,
                                    depth_pitch,
                                    legacy,
                                )
                                .unwrap();
                                l.walk_with::<false>(
                                    &lin_src,
                                    &mut got_t_fast,
                                    mip,
                                    0,
                                    row_pitch,
                                    depth_pitch,
                                    fast,
                                )
                                .unwrap();
                                assert_same_bytes(
                                    &got_t_legacy,
                                    &want_t,
                                    &format!("legacy tile {d:?} mip={mip} pitch={row_pitch}"),
                                );
                                assert_same_bytes(
                                    &got_t_fast,
                                    &want_t,
                                    &format!("fast tile {d:?} mip={mip} pitch={row_pitch}"),
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn bench_detile_before_after_ns_per_mb() {
        use std::hint::black_box;
        use std::time::Instant;

        let legacy = WalkOpts {
            simd: false,
            tail_fast: false,
            linear_fast: false,
        };
        let fast = WalkOpts {
            simd: true,
            tail_fast: true,
            linear_fast: true,
        };
        const REPEATS: usize = 15;
        let cases: &[(&str, Desc, Option<u32>, usize)] = &[
            ("4K BC7 64KB_S mip0", desc(Dimension::Tex2d, [4096, 4096, 1], 1, 16, 4, Swizzle::SW_64KB_S), Some(0), 8),
            ("4K BC1 64KB_S mip0", desc(Dimension::Tex2d, [4096, 4096, 1], 1, 8, 4, Swizzle::SW_64KB_S), Some(0), 16),
            ("2K RGBA8 64KB_S mip0", desc(Dimension::Tex2d, [2048, 2048, 1], 1, 4, 1, Swizzle::SW_64KB_S), Some(0), 8),
            ("2K R8 64KB_S mip0", desc(Dimension::Tex2d, [2048, 2048, 1], 1, 1, 1, Swizzle::SW_64KB_S), Some(0), 16),
            ("2K RGBA8 64KB_D mip0", desc(Dimension::Tex2d, [2048, 2048, 1], 1, 4, 1, Swizzle::SW_64KB_D), Some(0), 8),
            ("4K BC7 64KB_D mip0", desc(Dimension::Tex2d, [4096, 4096, 1], 1, 16, 4, Swizzle::SW_64KB_D), Some(0), 8),
            ("4K BC1 64KB_D mip0", desc(Dimension::Tex2d, [4096, 4096, 1], 1, 8, 4, Swizzle::SW_64KB_D), Some(0), 16),
            ("1K BC7 4KB_S mip0", desc(Dimension::Tex2d, [1024, 1024, 1], 1, 16, 4, Swizzle::SW_4KB_S), Some(0), 64),
            ("4K BC7 64KB_S mips 6..12 tail", desc(Dimension::Tex2d, [4096, 4096, 1], 13, 16, 4, Swizzle::SW_64KB_S), Some(6), 2000),
            ("2K RGBA8 64KB_S mips 5..11 tail", desc(Dimension::Tex2d, [2048, 2048, 1], 12, 4, 1, Swizzle::SW_64KB_S), Some(5), 2000),
            ("2048x1024 LINEAR R8 mip0", desc(Dimension::Tex2d, [2048, 1024, 1], 1, 1, 1, Swizzle::LINEAR), Some(0), 64),
            ("1920x1080 LINEAR R8 mip0", desc(Dimension::Tex2d, [1920, 1080, 1], 1, 1, 1, Swizzle::LINEAR), Some(0), 64),
            ("4K BC7 64KB_S all 13 mips", desc(Dimension::Tex2d, [4096, 4096, 1], 13, 16, 4, Swizzle::SW_64KB_S), None, 8),
        ];
        eprintln!(
            "{:<32} {:>10} {:>12} {:>12} {:>8} | {:>12} {:>12} {:>8}",
            "case", "MiB", "detile old", "detile new", "speedup", "tile old", "tile new", "speedup"
        );
        eprintln!(
            "{:<32} {:>10} {:>12} {:>12} {:>8} | {:>12} {:>12} {:>8}",
            "", "", "(ns/MB)", "(ns/MB)", "", "(ns/MB)", "(ns/MB)", ""
        );
        for &(label, d, start_mip, iters) in cases {
            let layout = Layout::new(&d).unwrap();
            let mut tiled = vec![0u8; layout.size as usize];
            fill_pattern(&mut tiled, 0x5555_AAAA);
            let mut mips = Vec::new();
            let mut payload_bytes = 0usize;
            for (i, m) in layout.mips.iter().enumerate() {
                let keep = match start_mip {
                    Some(0) => i == 0,
                    Some(from) => i as u32 >= from,
                    None => true,
                };
                if !keep {
                    continue;
                }
                let row_bytes = m.width as usize * d.element_bytes as usize;
                let row_pitch = row_bytes.next_multiple_of(256);
                let depth_pitch = row_pitch * m.height as usize;
                payload_bytes += row_bytes * m.height as usize;
                mips.push((i as u32, row_pitch, depth_pitch, vec![0u8; depth_pitch]));
            }
            let mb = payload_bytes as f64 / (1024.0 * 1024.0);
            let mut run = |detile: bool, opts: WalkOpts| -> f64 {
                let mut samples = [0f64; REPEATS];
                for s in samples.iter_mut() {
                    let t = Instant::now();
                    for _ in 0..iters {
                        if detile {
                            for (mip, rp, dp, lin) in mips.iter_mut() {
                                layout
                                    .walk_with::<true>(black_box(&tiled), black_box(lin), *mip, 0, *rp, *dp, opts)
                                    .unwrap();
                            }
                        } else {
                            for (mip, rp, dp, lin) in mips.iter() {
                                layout
                                    .walk_with::<false>(black_box(lin), black_box(&mut tiled), *mip, 0, *rp, *dp, opts)
                                    .unwrap();
                            }
                        }
                    }
                    *s = (t.elapsed().as_secs_f64() * 1e9 / iters as f64) / mb;
                }
                samples.sort_by(f64::total_cmp);
                samples[REPEATS / 2]
            };
            let d_old = run(true, legacy);
            let d_new = run(true, fast);
            let t_old = run(false, legacy);
            let t_new = run(false, fast);
            eprintln!(
                "{label:<32} {:>10.4} {:>12.0} {:>12.0} {:>7.2}x | {:>12.0} {:>12.0} {:>7.2}x",
                mb,
                d_old,
                d_new,
                d_old / d_new,
                t_old,
                t_new,
                t_old / t_new
            );
        }
    }

    #[test]
    fn cpuf_texture_footprint_matches_new_and_bench() {
        let formats = [28u32, 61, 71, 98, 10, 40, 45, 20, 2]; // RGBA8, R8, BC1, BC7, RGBA16F, D32F, D24S8, D32FS8, RGBA32F
        let swizzles = [
            Swizzle::LINEAR,
            Swizzle::SW_256B_S,
            Swizzle::SW_4KB_S,
            Swizzle::SW_4KB_D,
            Swizzle::SW_64KB_S,
            Swizzle::SW_64KB_D,
            Swizzle::SW_64KB_R_X,
            Swizzle::SW_64KB_Z_X,
        ];
        for &format in &formats {
            for &swizzle in &swizzles {
                for &(dim, w, h, d, mips, samples) in &[
                    (Dimension::Tex2d, 1024u32, 1024u32, 1u32, 0u32, 1u32),
                    (Dimension::Tex2d, 1920, 1080, 1, 1, 1),
                    (Dimension::Tex2d, 512, 256, 6, 9, 1),
                    (Dimension::Tex2d, 1280, 720, 1, 1, 4),
                    (Dimension::Tex3d, 128, 128, 64, 5, 1),
                    // Thick slabs: two whole slabs, a partial last slab,
                    // shallower than a block, and a deep tail.
                    (Dimension::Tex3d, 64, 64, 32, 0, 1),
                    (Dimension::Tex3d, 64, 64, 17, 1, 1),
                    (Dimension::Tex3d, 128, 128, 8, 0, 1),
                    (Dimension::Tex3d, 16, 16, 64, 0, 1),
                    (Dimension::Tex1d, 256, 1, 4, 4, 1),
                ] {
                    let td = TextureDesc {
                        dimension: dim,
                        width: w,
                        height: h,
                        depth_or_array: d,
                        mips,
                        format,
                        samples,
                        swizzle,
                    };
                    let expected = Texture::new(&td).map(|t| (t.size, t.alignment));
                    let got = Texture::footprint(&td);
                    assert_eq!(got, expected, "mismatch for {td:?}");
                }
            }
        }

        // Microbenchmark: Texture::new vs allocation-free Texture::footprint on 2K BC7 12-mip + 1080p RT.
        let descs = [
            TextureDesc {
                dimension: Dimension::Tex2d,
                width: 2048,
                height: 2048,
                depth_or_array: 1,
                mips: 12,
                format: 98, // BC7
                samples: 1,
                swizzle: Swizzle::SW_64KB_S,
            },
            TextureDesc {
                dimension: Dimension::Tex2d,
                width: 1920,
                height: 1080,
                depth_or_array: 1,
                mips: 1,
                format: 28, // RGBA8
                samples: 1,
                swizzle: Swizzle::SW_64KB_R_X,
            },
        ];
        let iters = 200_000usize;
        let t0 = std::time::Instant::now();
        let mut old_sum = 0u64;
        for i in 0..iters {
            let t = Texture::new(std::hint::black_box(&descs[i & 1])).unwrap();
            old_sum = old_sum.wrapping_add(t.size ^ t.alignment);
        }
        let dt_old = t0.elapsed();

        let t1 = std::time::Instant::now();
        let mut new_sum = 0u64;
        for i in 0..iters {
            let (sz, al) = Texture::footprint(std::hint::black_box(&descs[i & 1])).unwrap();
            new_sum = new_sum.wrapping_add(sz ^ al);
        }
        let dt_new = t1.elapsed();
        assert_eq!(old_sum, new_sum);
        eprintln!(
            "BENCH_CPUF formats::Texture::footprint ({iters} calls): old_new={:.2} ns/call new_footprint={:.2} ns/call speedup={:.2}x",
            dt_old.as_nanos() as f64 / iters as f64,
            dt_new.as_nanos() as f64 / iters as f64,
            dt_old.as_secs_f64() / dt_new.as_secs_f64().max(1e-9),
        );
    }
}
