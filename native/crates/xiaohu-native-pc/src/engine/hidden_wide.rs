//! What the title draws on the processor to know what is hidden, with wider registers (`XIAOHU_NATIVE_PC_HIDDEN_WIDE=1`; off until it is measured).
//!
//! The title draws the big things near the eye into a small picture of depth, twelve tiles of 32 x 24 pixels with four samples each, on its workers
//! (`+0x52834D0`, one tile a call), and leaves out what lies behind them. Two functions of it do the drawing, eight samples at a time: one for triangles that
//! fit into 4 x 4 pixels, one for all others. Here they are again:
//!
//! * [`sixteen`] with AVX-512, sixteen samples at a time: AMD's Zen 4 and Zen 5, Intel's 11th generation and its servers;
//! * [`eight`] with AVX2 and FMA, eight at a time as the title's own: every other processor the game runs on.
//!
//! Both do the title's arithmetic lane by lane (the same fused forms, the same sums one after the other, the same order in every `max`), so that every sample
//! comes out the same bit for bit; the bits inside a value that is no number are the one thing that is not held to. The tests compare both with a plain copy,
//! and, where the title's program is at hand, with the title's own code.
//!
//! `XIAOHU_NATIVE_PC_HIDDEN_CHECK=1` with it, for one run: the title's function draws the tile and ours a copy, both are timed, and every sample is compared;
//! the log's line "what is hidden:" says what came out. (It costs what both cost.)
//!
//! `XIAOHU_NATIVE_PC_HIDDEN_EIGHT=1` with either: [`eight`] also where [`sixteen`] could run, to see on such a PC what the form for all others takes.
//!
//! Taken over from another project and changed; whose it is stands in `native/NOTICE.md`.
mod eight;
#[cfg(test)]
mod plain;
mod sixteen;
#[cfg(test)]
mod tests;

use std::mem::MaybeUninit;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use super::hot_loops::same;
use super::parts::HIDDEN_WIDE;

const CHECK: &str = "XIAOHU_NATIVE_PC_HIDDEN_CHECK";
const EIGHT: &str = "XIAOHU_NATIVE_PC_HIDDEN_EIGHT";

/// The samples of a tile's row, 32 pixels of four, and those of a tile, 24 rows.
const ROW: usize = 128;
const TILE: usize = 24 * ROW;

/// A triangle as the title keeps it: three edges and the depth, each `a` + row * `b` - column * `c`; and `d`, its least and greatest column, then row.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Record {
    a: [f32; 4],
    b: [f32; 4],
    c: [f32; 4],
    d: [f32; 4],
}

/// The two functions, and the two calls of them, the only ones there are.
const SMALL: usize = 0x528_36E0;
const LARGE: usize = 0x528_3BF0;
const CALLS: [(usize, [u8; 5], usize); 2] = [(0x528_35CF, [0xE8, 0x0C, 0x01, 0x00, 0x00], SMALL), (0x528_3601, [0xE8, 0xEA, 0x05, 0x00, 0x00], LARGE)];
/// What has to be the code this was written after: the first function whole; the second from where it has seen to its table of cells to the end (in front of
/// that it asks for the thread's data, which the loader changes).
const SAME: [(usize, usize, &str); 2] = [
    (SMALL, 0x528_3BE7 - SMALL, "2c1513fe106d87684cff0f0fd1d89b337a91724190962615d2a794e794b12137"),
    (0x528_3C8F, 0x528_4BBD - 0x528_3C8F, "42a5309e9e7dd7186263f7212936e8e58bbba5c1621c7f13989b2d73367048e8"),
];

/// `(list, count, records, tile, origin)`: the numbers of the triangles, how many, all triangles, the tile, and its first column and row (two numbers of four).
type Draws = unsafe extern "system" fn(*const u16, u32, *const Record, *mut f32, *const [f32; 2]) -> usize;

static TITLES: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static CHECKS: AtomicBool = AtomicBool::new(false);

/// How ours can be done here: with sixteen samples at a time (`Some(true)`), with eight, or not at all. (The question asks the system too, whether it keeps
/// the wide registers of a thread.)
fn width() -> Option<bool> {
    let sixteen = is_x86_feature_detected!("avx512f") && is_x86_feature_detected!("avx512vl");
    width_of(sixteen, is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma"), xiaohu_native_core::switch::on(EIGHT))
}

/// `held`: no more than eight, if the processor can do that ([`EIGHT`]).
fn width_of(sixteen: bool, eight: bool, held: bool) -> Option<bool> {
    if sixteen && !(held && eight) { Some(true) } else { eight.then_some(false) }
}

/// The list into the tile, by ours.
///
/// # Safety
/// The arguments are those of a call of the title's, and the processor has what this width needs.
#[inline(always)]
unsafe fn draw<const BIG: bool, const WIDE: bool>(list: *const u16, count: u32, records: *const Record, tile: *mut f32, origin: [f32; 2]) {
    // (The title's second function takes the count for a signed number and does nothing below one; its first is never called with none.)
    let count = if BIG { usize::try_from(count as i32).unwrap_or(0) } else { count as usize };
    // SAFETY: by contract.
    unsafe {
        match (BIG, WIDE) {
            (false, true) => sixteen::small(list, count, records, tile, origin),
            (true, true) => sixteen::large(list, count, records, tile, origin),
            (false, false) => eight::small(list, count, records, tile, origin),
            (true, false) => eight::large(list, count, records, tile, origin),
        }
    }
}

/// In place of the title's call. (What it returns nobody reads.)
///
/// # Safety
/// Called by the title at one of [`CALLS`], on a processor with what this width needs.
unsafe extern "system" fn draws<const BIG: bool, const WIDE: bool>(list: *const u16, count: u32, records: *const Record, tile: *mut f32, origin: *const [f32; 2]) -> usize {
    // SAFETY: the title's own function, kept before the call came here, with its own arguments throughout.
    unsafe {
        let title = || std::mem::transmute::<usize, Draws>(TITLES[usize::from(BIG)].load(Relaxed));
        if CHECKS.load(Relaxed) {
            return both::<BIG, WIDE>(title(), list, count, records, tile, origin);
        }
        if !HIDDEN_WIDE.works() {
            return title()(list, count, records, tile, origin);
        }
        draw::<BIG, WIDE>(list, count, records, tile, origin.read_unaligned());
    }
    count as usize
}

/// A tile of our own.
#[repr(C, align(128))]
struct Tile([f32; TILE]);

/// What the check has counted since the last line, for each of the two: calls, triangles, nanoseconds of the title's and of ours, samples that differ.
static COUNTED: [[AtomicU64; 5]; 2] = [const { [const { AtomicU64::new(0) }; 5] }; 2];
static FRAMES: AtomicU32 = AtomicU32::new(0);

/// How many samples differ. (Two that are no numbers do not.)
fn differ(a: &[f32], b: &[f32]) -> u64 {
    a.iter().zip(b).filter(|(a, b)| a.to_bits() != b.to_bits() && !(a.is_nan() && b.is_nan())).count() as u64
}

/// The title's function draws the tile and ours a copy, each first in every second call, so that neither always finds the triangles in the cache.
///
/// # Safety
/// As [`draws`].
#[cold]
#[inline(never)]
unsafe fn both<const BIG: bool, const WIDE: bool>(title: Draws, list: *const u16, count: u32, records: *const Record, tile: *mut f32, origin: *const [f32; 2]) -> usize {
    static TURN: AtomicU32 = AtomicU32::new(0);
    let mut copy = MaybeUninit::<Tile>::uninit();
    // SAFETY: a tile has so many samples, and nobody else has this one now; the rest as in `draws`.
    let (times, returned, differing) = unsafe {
        std::ptr::copy_nonoverlapping(tile, copy.as_mut_ptr().cast::<f32>(), TILE);
        let copy = copy.assume_init_mut();
        let (mut times, mut returned) = ([0u64; 2], 0);
        let first = TURN.fetch_add(1, Relaxed) & 1;
        for turn in [first, first ^ 1] {
            let began = Instant::now();
            if turn == 0 {
                returned = title(list, count, records, tile, origin);
            } else {
                draw::<BIG, WIDE>(list, count, records, copy.0.as_mut_ptr(), origin.read_unaligned());
            }
            times[turn as usize] = began.elapsed().as_nanos() as u64;
        }
        (times, returned, differ(std::slice::from_raw_parts(tile, TILE), &copy.0))
    };
    let add = [1, u64::from(count), times[0], times[1], differing];
    COUNTED[usize::from(BIG)].iter().zip(add).for_each(|(sum, n)| _ = sum.fetch_add(n, Relaxed));
    returned
}

/// A frame is over.
pub(super) fn frame() {
    if CHECKS.load(Relaxed) {
        FRAMES.fetch_add(1, Relaxed);
    }
}

/// For the log: what the check has found since the last time.
pub(crate) fn line() -> Option<String> {
    let counted: [[u64; 5]; 2] = std::array::from_fn(|n| std::array::from_fn(|k| COUNTED[n][k].swap(0, Relaxed)));
    says(FRAMES.swap(0, Relaxed), counted)
}

fn says(frames: u32, counted: [[u64; 5]; 2]) -> Option<String> {
    if frames == 0 || counted.iter().all(|c| c[0] == 0) {
        return None;
    }
    let a_frame = |n: u64| n as f64 / f64::from(frames);
    let of = |what: &str, [calls, triangles, title, ours, _]: [u64; 5]| {
        let [title, ours] = [title, ours].map(|ns| a_frame(ns) / 1e6);
        format!("{what}: {:.0} calls with {:.0} triangles, {title:.3} ms by the title's and {ours:.3} by ours", a_frame(calls), a_frame(triangles))
    };
    let [small, others] = [of("small ones", counted[0]), of("others", counted[1])];
    let differing = counted[0][4] + counted[1][4];
    Some(format!("what is hidden: a frame of {frames} has {small}; {others}; {differing} samples differ (all threads together, {CHECK}=1)"))
}

/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    if !HIDDEN_WIDE.wanted() {
        return;
    }
    let Some(wide) = width() else {
        HIDDEN_WIDE.is_not("this processor has no AVX2");
        return;
    };
    // SAFETY: code of the program mapped at `base`, by contract.
    if let Some(why) = SAME.iter().find_map(|&(at, len, sum)| unsafe { same(base, at, len, sum) }.err()) {
        HIDDEN_WIDE.is_not(&why);
        return;
    }
    let ours: [Draws; 2] = if wide { [draws::<false, true>, draws::<true, true>] } else { [draws::<false, false>, draws::<true, false>] };
    CHECKS.store(xiaohu_native_core::switch::on(CHECK), Relaxed);
    // (The title's own first: a call that comes to us finds them. One of the two calls alone may be ours: each is whole.)
    for (kept, (_, _, function)) in TITLES.iter().zip(CALLS) {
        kept.store(base + function, Relaxed);
    }
    for ((at, call, _), ours) in CALLS.into_iter().zip(ours) {
        // SAFETY: by contract; the bytes are compared, and ours does what the function does.
        if let Err(e) = unsafe { xiaohu_native_loader::call_site(base + at, &call, ours as usize) } {
            HIDDEN_WIDE.is_not(&format!("+{at:#x}: {e}"));
            return;
        }
    }
    let checked = if CHECKS.load(Relaxed) { ", beside the title's, and every sample is compared" } else { "" };
    HIDDEN_WIDE.is_there(&format!("what is hidden is drawn {} samples at a time{checked}", if wide { "sixteen" } else { "eight" }));
}
