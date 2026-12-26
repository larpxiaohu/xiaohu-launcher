//! The layer's own frame generation from the title's motion vectors and depth: the third of [`crate::dlssfg`]'s
//! generators, beside NVIDIA's and AMD's. It needs neither vendor's runtime, so it runs on any card, and it generates
//! one to five frames to each of the title's (2x to 6x).
//!
//! Ported from the frame generator written for the PS5 version of the same title (`mvfg.hlsl` says where from). Its
//! rules were tuned there against real frames: B's texels are carried to the time being generated (the nearest wins a
//! place), the gaps that leaves get their motion from a pyramid fill checked against A's own motion, and each pixel of
//! the generated frame is taken from A and B where both see it, from the one that does where only one does, and from
//! the same place in both where the title's motion does not describe what is shown (shading that stays in place on
//! screen, text outside the interface plane).
//!
//! It is given what FSR's generation is given ([`Frame`]) and keeps the rest itself: the frame before's picture,
//! depth and motion vectors, copied at the end of each generation into textures of its own. The first frame after it
//! is made, or after a reset, has no frame before: the generated frames are the title's picture.
//!
//! The passes are recorded on [`crate::dlssfg`]'s list, with root signatures, pipelines and a shader-visible heap of
//! their own; the shaders are compiled by `D3DCompile` when the first context is made (`crate::host::compile`,
//! cs_5_1). A failure there makes no context, and [`crate::dlssfg`] says why.

use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, Once, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::host::transition;

const SOURCE: &str = include_str!("mvfg.hlsl");

/// The most frames generated to one of the title's.
pub(crate) const MOST: u32 = 5;

/// Pyramid levels below the render size (7 textures in all).
const LEVELS: usize = 6;

/// Descriptors in one generated frame's table: t0-t6, then u0 (dilated motion), u1 (keys), u2-u8 (the levels),
/// u9 (the output).
const TABLE: u32 = 17;
const SRVS: u32 = 7;

/// Tables per ring. A depth pass uses the corresponding slot in the second ring so that
/// adding one never shortens the lifetime of a generated frame's descriptors.
const TABLES: u32 = 96;

/// The tables one generation takes from the ring: [`Context::generate`] one a
/// generated frame, and an interface pass as many again when the picture is
/// without the interface (`bare`).
pub(crate) fn tables_for(outputs: usize, bare: bool) -> u32 {
    let generated = (outputs as u32).min(MOST);
    if bare { generated + outputs as u32 } else { generated }
}

/// Whether the title's picture without its interface (`crate::hudless`) is wanted
/// for MVFG. The finer form ([`fine_asked`]) reads it. The plain one is given the
/// title's own picture by [`crate::dlssfg`], and a copy of the whole picture each
/// frame, with up to four textures of its size, is made for nobody: with
/// `XIAOHU_MVFG_HUDLESS=0` it is not. No run has shown that yet, so by default it
/// is, as before. The capture, the barriers and the memory follow what is said
/// here. It is asked before every draw, so what is asked while the title runs
/// counts too.
pub(crate) fn reads_bare() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    bare_by(fine_asked(), || {
        crate::perf_flags::env_bool_with_alias(
            &ON,
            "XIAOHU_MVFG_HUDLESS",
            "VICTORY_MVFG_HUDLESS",
            "MVFG: the title's picture without its interface is made, though only the finer form reads it",
        )
    })
}

/// [`reads_bare`] by the form asked for and the switch: never the finer form without it.
fn bare_by(fine: bool, switch: impl FnOnce() -> bool) -> bool {
    fine || switch()
}

#[cfg(test)]
#[test]
fn the_finer_form_always_has_the_picture_it_reads() {
    assert!(bare_by(true, || false));
    assert!(bare_by(true, || true));
    assert!(bare_by(false, || true), "the plain form, as 3.6 has it");
    assert!(!bare_by(false, || false), "nobody reads it");
}

/// What one presented frame generates with, by the tables free in the ring:
/// the picture without the interface and both passes, the title's picture and
/// generation only, or nothing (the ring is full).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pick {
    Bare(u32),
    Kept(u32),
    Full,
}

impl Pick {
    /// The tables the frame takes.
    pub(crate) fn tables(self) -> u32 {
        match self {
            Pick::Bare(n) | Pick::Kept(n) => n,
            Pick::Full => 0,
        }
    }

    /// Whether the frame takes the picture without the interface.
    pub(crate) fn bare(self) -> bool {
        matches!(self, Pick::Bare(_))
    }
}

/// Whether the next generation restarts its history, as the presenter decides it:
/// after a frame shown without generated ones (`anew`: the ring was full, the list
/// did not run, the generator stepped aside), when the title resets, or with no
/// frame before (`has_earlier`).
pub(crate) fn starts_anew(anew: bool, title_reset: bool, has_earlier: bool) -> bool {
    anew || title_reset || !has_earlier
}

/// What a frame shown without generated ones (a full ring, a list that did not
/// run, the generator stepping aside) leaves the presenter: the next generation
/// restarts (`anew`) and has no frame before it (`earlier`). [`starts_anew`] reads
/// both back.
pub(crate) fn skipped<T>(anew: &mut bool, earlier: &mut Option<T>) {
    *anew = true;
    *earlier = None;
}

/// [`Pick`] for `outputs` generated frames beside `in_use` tables, with a
/// picture without the interface at hand or not (`bare_ready`).
pub(crate) fn pick(in_use: u32, outputs: usize, bare_ready: bool) -> Pick {
    let both = tables_for(outputs, true);
    if bare_ready && Ledger::fits(in_use, both) {
        return Pick::Bare(both);
    }
    let generation = tables_for(outputs, false);
    if Ledger::fits(in_use, generation) { Pick::Kept(generation) } else { Pick::Full }
}

/// The ring's tables still named by lists that have not finished, each
/// under the fence value signalled behind its list. The ring hands out
/// tables in order and wraps after [`TABLES`], onto the oldest: a list
/// takes tables only when they fit beside those still held, so a table is
/// never rewritten while a list that reads it can still run. Rewriting a
/// descriptor a pending list reads redirects that list's reads and writes;
/// keeping the resource alive does not protect the descriptor.
pub(crate) struct Ledger {
    held: std::collections::VecDeque<(u64, u32)>,
}

impl Default for Ledger {
    fn default() -> Self {
        // A held entry always reserves at least one table, so at most TABLES
        // entries can be outstanding. Allocate once, not while presenting.
        Self {
            held: std::collections::VecDeque::with_capacity(TABLES as usize),
        }
    }
}

impl Ledger {
    /// The tables still held once lists up to `finished` have run.
    pub(crate) fn in_use(&mut self, finished: u64) -> u32 {
        self.held.retain(|&(value, _)| value > finished);
        self.held.iter().map(|&(_, n)| n).sum()
    }

    /// Whether `wanted` tables fit beside `in_use`.
    pub(crate) fn fits(in_use: u32, wanted: u32) -> bool {
        in_use.saturating_add(wanted) <= TABLES
    }

    /// `tables` taken by the list signalled with `value`.
    pub(crate) fn hold(&mut self, value: u64, tables: u32) {
        if tables > 0 {
            self.held.push_back((value, tables));
        }
    }
}

#[cfg(test)]
mod ledger_tests {
    use super::*;

    /// The ring's slots a reservation of `n` from `next` takes.
    fn span(next: u32, n: u32) -> Vec<u32> {
        (0..n).map(|k| (next + k) % TABLES).collect()
    }

    #[test]
    fn five_outputs_with_completion_stalled_never_rewrite_a_pending_table() {
        let mut ledger = Ledger::default();
        let mut next = 0u32;
        let mut pending: Vec<(u64, Vec<u32>)> = Vec::new();
        let mut admitted = Vec::new();
        for frame in 1..=12u64 {
            let in_use = ledger.in_use(0);
            let wanted = [tables_for(5, true), tables_for(5, false)].into_iter().find(|&n| Ledger::fits(in_use, n));
            let Some(n) = wanted else {
                admitted.push((frame, 0));
                continue;
            };
            let taken = span(next, n);
            for (value, theirs) in &pending {
                assert!(taken.iter().all(|t| !theirs.contains(t)), "frame {frame} rewrote tables of pending list {value}");
            }
            next += n;
            ledger.hold(frame, n);
            pending.push((frame, taken));
            admitted.push((frame, n));
        }
        assert_eq!(admitted[..9].iter().map(|&(_, n)| n).sum::<u32>(), 90);
        assert_eq!(admitted[9], (10, 5));
        assert_eq!(admitted[10], (11, 0));
        assert_eq!(admitted[11], (12, 0));

        let in_use = ledger.in_use(1);
        assert_eq!(in_use, 85);
        pending.retain(|(value, _)| *value > 1);
        assert!(Ledger::fits(in_use, tables_for(5, true)));
        let taken = span(next, tables_for(5, true));
        for (value, theirs) in &pending {
            assert!(taken.iter().all(|t| !theirs.contains(t)), "reuse after list 1 hit pending list {value}");
        }
    }

    #[test]
    fn tables_for_counts_both_passes() {
        assert_eq!(tables_for(5, false), 5);
        assert_eq!(tables_for(5, true), 10);
        assert_eq!(tables_for(1, true), 2);
        assert_eq!(tables_for(0, true), 0);
        assert_eq!(tables_for(7, false), MOST);
    }

    #[test]
    fn ledger_preallocates_all_possible_outstanding_reservations() {
        let mut ledger = Ledger::default();
        let capacity = ledger.held.capacity();
        assert!(capacity >= TABLES as usize);

        for value in 1..=TABLES as u64 {
            assert!(Ledger::fits(ledger.in_use(0), 1));
            ledger.hold(value, 1);
        }

        assert_eq!(
            ledger.held.capacity(),
            capacity,
            "holding a frame must not grow the queue"
        );
        assert_eq!(ledger.in_use(0), TABLES);
    }

    #[test]
    fn interface_reservation_can_fall_back_without_blocking_generation() {
        let in_use = 90;
        assert!(!Ledger::fits(in_use, tables_for(5, true)));
        assert!(Ledger::fits(in_use, tables_for(5, false)));
        assert!(!Ledger::fits(96, tables_for(5, false)));
    }

    #[test]
    fn a_list_that_took_no_table_holds_none() {
        let mut ledger = Ledger::default();
        ledger.hold(3, 0);
        assert_eq!(ledger.in_use(0), 0);
        ledger.hold(4, 6);
        assert_eq!(ledger.in_use(3), 6);
        assert_eq!(ledger.in_use(4), 0);
    }
}

/// The constants' 32-bit values (`Constants` in the shader).
const CONSTANTS: u32 = 21;

/// The passes, by the shader's PASS number.
const CLEAR: usize = 0;
const PREP: usize = 1;
const KEYS: usize = 2;
const SCATTER: usize = 3;
const DOWN: usize = 4;
const UP: usize = 5;
const RESOLVE: usize = 6;
const SCALE_DEPTH: usize = 7;
const PASSES: usize = 8;
/// In place of three of [`DOWN`], and of [`UP`] and [`RESOLVE`] ([`Fewer`]).
const DOWN3: usize = 8;
const RESOLVE_FILL: usize = 9;

/// The levels one dispatch of [`DOWN3`] writes.
const DOWN_STEP: usize = 3;
const _: () = assert!(LEVELS.is_multiple_of(DOWN_STEP));

/// The passes of one generated frame in order, each with its level: 16, or 6
/// with [`Fewer`].
fn frame_passes(fewer: bool) -> impl Iterator<Item = (usize, usize)> {
    let first = [(CLEAR, 0), (KEYS, 0), (SCATTER, 0)];
    let step = if fewer { DOWN_STEP } else { 1 };
    let down = (0..LEVELS).step_by(step).map(move |l| (if fewer { DOWN3 } else { DOWN }, l));
    let up = (0..if fewer { 0 } else { LEVELS }).rev().map(|l| (UP, l));
    first.into_iter().chain(down).chain(up).chain([(if fewer { RESOLVE_FILL } else { RESOLVE }, 0)])
}

/// The threads of a pass: one to each cell of the coarsest level it writes,
/// or to each pixel.
fn threads_of(pass: usize, level: usize, render: [u32; 2], picture: [u32; 2]) -> [u32; 2] {
    match pass {
        DOWN => level_size(render, level + 1),
        DOWN3 => level_size(render, level + DOWN_STEP),
        UP => level_size(render, level),
        RESOLVE | RESOLVE_FILL => picture,
        _ => render,
    }
}

// DISPLAY_RESOLUTION_MV changes only the motion grid. MVFG loads depth and motion at the same
// integer coordinates, so map depth to that grid once, before both generation and the history copy.
// Point sampling preserves depth discontinuities. The active rectangle can be smaller than the texture.
const SCALE_DEPTH_SOURCE: &str = r#"
cbuffer Sizes : register(b0) { uint2 grid; uint2 depthSize; };
Texture2D<float> depth : register(t0);
RWTexture2D<float> scaled : register(u0);
[numthreads(8, 8, 1)] void main(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= grid)) return;
    uint2 q = ((2u * id.xy + 1u) * depthSize) / (2u * grid);
    scaled[id.xy] = depth.Load(int3(q, 0));
}
"#;

#[cfg(test)]
#[test]
fn display_motion_depth_pass_compiles() {
    let code = crate::host::compile(SCALE_DEPTH_SOURCE, windows::core::s!("main"), windows::core::s!("cs_5_1"))
        .expect("the depth pass must compile for cs_5_1");
    assert!(!code.is_empty());
}

// The shader's flags.
const F_DEPTH_INVERTED: u32 = 1;
const F_HDR: u32 = 2;
const F_SHOW_B: u32 = 4;
const F_BARE: u32 = 512;

/// Words behind the keys: texels found again in the frame before and those asked, by which the finer form knows a cut.
const COUNTERS: u32 = 2;

/// Parses a comma-separated list of MVFG rule overrides (`XIAOHU_MVFG_OFF` / `VICTORY_MVFG_OFF`).
fn parse_switches(list: &str) -> u32 {
    let mut flags = 0;
    for name in list.split(',').map(str::trim) {
        flags |= match name {
            "nogap" => 8,
            "noedge" => 16,
            "noshade" => 32,
            "nocore" => 64,
            "noboth" => 128,
            "mvflip" => 256,
            "nofringe" => 0x8000_0000,
            _ => 0,
        };
    }
    flags
}

/// The rules turned off for comparing, as the shader's flag bits: `XIAOHU_MVFG_OFF`
/// (or Xiaohu alias `VICTORY_MVFG_OFF`), names separated by commas
/// (nogap, noedge, noshade, nocore, noboth, nofringe), and `mvflip` for vectors
/// that point the other way.
fn switches() -> u32 {
    static FLAGS: OnceLock<u32> = OnceLock::new();
    *FLAGS.get_or_init(|| {
        let found = std::env::var("XIAOHU_MVFG_OFF")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(|v| ("XIAOHU_MVFG_OFF", v))
            .or_else(|| {
                std::env::var("VICTORY_MVFG_OFF")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
                    .map(|v| ("VICTORY_MVFG_OFF", v))
            });
        let Some((var, list)) = found else { return 0 };
        let flags = parse_switches(&list);
        if flags != 0 {
            tracing::info!(flags = format_args!("{flags:#x}"), "Xiaohu MVFG frame generation: rules off by {var}={list}");
        }
        flags
    })
}

/// Parses `VICTORY_MVFG` or `VICTORY_VFG_X` into generated frames per title frame
/// (`0` = off, `1` = 2x, `2` = 3x, `3` = 4x, `4` = 5x, `5` = 6x max [`MOST`]).
///
/// Accepts `"0"` / `"off"` / `"false"` / `"no"`, `"1"` / `"on"` / `"true"` / `"yes"` /
/// `"2"` / `"2x"` (2x), `"3"` / `"3x"` (3x), `"4"` / `"4x"` (4x), `"5"` / `"5x"` (5x),
/// and `"6"` / `"6x"` (6x max).
pub(crate) fn parse_multiplier(value: Option<&str>) -> Option<u32> {
    let raw = value?.trim();
    if raw.is_empty() {
        return None;
    }
    let lc = raw.to_ascii_lowercase();
    match lc.as_str() {
        "0" | "off" | "false" | "no" => Some(0),
        "1" | "on" | "true" | "yes" | "2" | "2x" => Some(1),
        "3" | "3x" => Some(2),
        "4" | "4x" => Some(3),
        "5" | "5x" => Some(4),
        "6" | "6x" => Some(MOST),
        _ => {
            let trimmed = lc.strip_suffix('x').unwrap_or(&lc);
            let n = trimmed.parse::<u32>().ok()?;
            if n == 0 {
                Some(0)
            } else if n <= 2 {
                Some(1)
            } else {
                Some((n - 1).min(MOST))
            }
        }
    }
}

/// `Constants` in the shader.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Constants {
    rsz: [u32; 2],
    rsz_a: [u32; 2],
    osz: [u32; 2],
    vscale: [f32; 2],
    vscale_a: [f32; 2], // A's motion vectors in B's render-pixel grid
    t: f32,
    level: u32,
    flags: u32,
    near: f32,
    far: f32,
    /// Where the counters are in the keys. (This and the rest are read by the finer form alone.)
    tail: u32,
    jitter_b: [f32; 2],
    jitter_a: [f32; 2],
    white: f32,
}
const _: () = assert!(size_of::<Constants>() == CONSTANTS as usize * 4);

/// What one generation is given.
pub(crate) struct Frame<'a> {
    /// Our copies of the frame's depth and motion vectors, in the state of a shader's read outside the pixel stage.
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    /// The title's picture, in the same state; and the generated ones' textures, in the state of unordered access.
    /// Each is left as it was.
    pub picture: &'a ID3D12Resource,
    pub outputs: &'a [ID3D12Resource],
    pub size: [u32; 2],
    pub format: DXGI_FORMAT,
    /// The motion grid and the active depth rectangle, equal unless the vectors are at display resolution.
    pub render: [u32; 2],
    pub depth_size: [u32; 2],
    pub vectors_scale: [f32; 2],
    /// The two plane distances, in the title's order.
    pub planes: [f32; 2],
    pub depth_inverted: bool,
    pub reset: bool,
    /// Render pixels that depth and motion are drawn beside the picture.
    pub jitter: [f32; 2],
    /// The finer form of the passes ([`fine_ready`]).
    pub fine: bool,
    /// `picture` is without the interface (`crate::hudless`), and this is it
    /// with: the finer form puts over the generated frames what it adds. In
    /// `picture`'s size, format and state.
    pub with_interface: Option<&'a ID3D12Resource>,
}

/// The interface's white of `nits` as a picture of `format` stores it, for the
/// share the interface has in a picture ([`Frame::with_interface`]): 1, or in
/// HDR far less (150 nits of the 10,000 that 1 is there), which taken for 1
/// left letters nearly clear.
fn interface_white(format: DXGI_FORMAT, hdr10: bool, nits: f32) -> f32 {
    match read_format(format) {
        DXGI_FORMAT_R16G16B16A16_FLOAT => nits / 80.0,
        DXGI_FORMAT_R10G10B10A2_UNORM if hdr10 => crate::hdrshot::nits_to_pq(nits),
        _ => 1.0,
    }
}

/// A frame's jitter on the motion grid `grid`. Vectors as large as the
/// output are not drawn with it, and the depth is brought to their grid by
/// whole texels: 0 there, as ever.
fn jitter_on_grid(jitter: [f32; 2], grid: [u32; 2], depth: [u32; 2]) -> [f32; 2] {
    if grid != depth || jitter.iter().any(|j| !j.is_finite() || j.abs() > 1.0) { [0.0; 2] } else { jitter }
}

/// The finer form of the passes, those that differ: the resolve written for
/// 3x as well as for 2x, one winner a texel in the scatter, and the cut
/// check (`mvfg.hlsl`, `MVFG_FINE`).
struct Fine([Option<ID3D12PipelineState>; PASSES]);
const FINE_PASSES: [usize; 4] = [CLEAR, KEYS, SCATTER, RESOLVE];

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Fine {}
// SAFETY: as above.
unsafe impl Sync for Fine {}

/// The finer form once made; None inside if it could not be.
static FINE: OnceLock<Option<Fine>> = OnceLock::new();

/// Neither form asked for: what `XIAOHU_MVFG_FINE` says.
const AUTO: u8 = 255;
static ASKED_FINE: AtomicU8 = AtomicU8::new(AUTO);

/// The finer form or the one before it, from the next frame on that finds it
/// made (`crate::frameplan`).
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn ask_fine(on: bool) {
    ASKED_FINE.store(u8::from(on), Relaxed);
}

fn chosen(asked: u8, switch: impl FnOnce() -> bool) -> bool {
    if asked == AUTO { switch() } else { asked != 0 }
}

/// `XIAOHU_MVFG_FINE=1` (or `VICTORY_MVFG_FINE=1`; off by default), unless
/// asked otherwise since.
fn fine_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    chosen(ASKED_FINE.load(Relaxed), || {
        crate::perf_flags::env_bool_default_off_with_alias(
            &ON,
            "XIAOHU_MVFG_FINE",
            "VICTORY_MVFG_FINE",
            "MVFG frame generation in its finer form",
        )
    })
}

/// Whether the next frame can be generated in the finer form: it is asked
/// for and made. Asked for while the title runs, it is made on a thread of
/// its own, and the frames until then are generated as before.
pub(crate) fn fine_ready() -> bool {
    if !fine_asked() {
        return false;
    }
    static ONCE: Once = Once::new();
    made_or_begun(&FINE, &ONCE, "xiaohu-mvfg-fine", Fine::new)
}

/// Whether `slot` is made. Where nothing has begun to, `make` does on a thread
/// `name`, once, and until then this is false. (Asked for at the start, it is
/// made with the plain form.)
fn made_or_begun<T: Send + Sync>(
    slot: &'static OnceLock<Option<T>>,
    once: &Once,
    name: &'static str,
    make: fn(&ID3D12Device, &ID3D12RootSignature) -> Option<T>,
) -> bool {
    if let Some(made) = slot.get() {
        return made.is_some();
    }
    let Some(Ok(_)) = SHARED.get() else { return false };
    once.call_once(|| {
        let spawned = std::thread::Builder::new().name(name.into()).spawn(move || {
            let (Some(host), Some(Ok(shared))) = (crate::host::host(), SHARED.get()) else { return };
            slot.get_or_init(|| make(&host.device, &shared.root));
        });
        if let Err(error) = spawned {
            tracing::warn!(%error, "MVFG frame generation: no thread {name}; its passes stay as they are");
        }
    });
    false
}

/// A generated frame in 6 passes instead of 16, the same picture
/// (`mvfg.hlsl`, passes 8 and 9): three levels of the pyramid are built in one
/// dispatch, and the resolve looks a hole's motion up in the levels, so the
/// six passes that carried it down are not needed.
struct Fewer {
    down: ID3D12PipelineState,
    /// Of the plain form and of the finer one ([`Fine`]).
    resolve: [ID3D12PipelineState; 2],
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Fewer {}
// SAFETY: as above.
unsafe impl Sync for Fewer {}

/// As [`FINE`].
static FEWER: OnceLock<Option<Fewer>> = OnceLock::new();
static ASKED_FEWER: AtomicU8 = AtomicU8::new(AUTO);

/// 6 passes or 16, from the next frame on that finds them made
/// (`crate::frameplan`).
pub(crate) fn ask_fewer(on: bool) {
    ASKED_FEWER.store(u8::from(on), Relaxed);
}

/// `XIAOHU_MVFG_FEWER_PASSES=1` (or `VICTORY_MVFG_FEWER_PASSES=1`; off by
/// default until a run shows what it saves), unless asked otherwise since.
fn fewer_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    chosen(ASKED_FEWER.load(Relaxed), || {
        crate::perf_flags::env_bool_default_off_with_alias(
            &ON,
            "XIAOHU_MVFG_FEWER_PASSES",
            "VICTORY_MVFG_FEWER_PASSES",
            "MVFG makes a generated frame in 6 passes instead of 16",
        )
    })
}

/// The passes of [`Fewer`] for the next frame, if they are asked for and made.
fn fewer_ready() -> Option<&'static Fewer> {
    static ONCE: Once = Once::new();
    if !fewer_asked() || !made_or_begun(&FEWER, &ONCE, "xiaohu-mvfg-fewer", Fewer::new) {
        return None;
    }
    FEWER.get().and_then(Option::as_ref)
}

/// The root signatures, the pipelines and the heap, made once for the run.
struct Shared {
    root: ID3D12RootSignature,
    depth_root: ID3D12RootSignature,
    pipelines: Vec<ID3D12PipelineState>,
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    owners: [AtomicU64; TABLES as usize],
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

static SHARED: OnceLock<Result<Shared, String>> = OnceLock::new();

pub(crate) fn prewarm(device: &ID3D12Device) -> Result<(), String> {
    crate::upscaler_prewarm::publish(&SHARED, || Shared::new(device).map(Ok))
}

/// Whether the passes are made, or could not be (then [`Context::make`] says
/// why). Where not, a thread of its own makes them, the finer form with them
/// if it is asked for: compiling the 8 to 12 shaders takes some tenths of a
/// second, and on the presenting thread that was one long frame.
pub(crate) fn ready() -> bool {
    if SHARED.get().is_some() {
        return true;
    }
    static MAKING: OnceLock<bool> = OnceLock::new();
    let making = *MAKING.get_or_init(|| {
        let spawned = std::thread::Builder::new().name("xiaohu-mvfg-make".into()).spawn(|| {
            if let Some(host) = crate::host::host() {
                let _ = shared(&host.device);
            }
        });
        spawned.inspect_err(|error| tracing::warn!(%error, "MVFG frame generation: no thread to make its passes")).is_ok()
    });
    // Without the thread they are made where they are first used.
    !making
}

fn shared(device: &ID3D12Device) -> Result<&'static Shared, String> {
    SHARED.get_or_init(|| Shared::new(device)).as_ref().map_err(Clone::clone)
}

/// The shader's text for a pass of either form.
fn source_of(pass: usize, exact_splat: bool, fine: bool) -> String {
    let splat = if exact_splat { "#define MVFG_EXACT_SPLAT 1\n" } else { "" };
    let fine = if fine { "#define MVFG_FINE 1\n" } else { "" };
    format!("#define PASS {pass}\n{splat}{fine}{SOURCE}")
}

fn exact_splat() -> bool {
    std::env::var("XIAOHU_MVFG_EXACT_SPLAT").as_deref() == Ok("1")
}

fn make_pass(device: &ID3D12Device, root: &ID3D12RootSignature, source: &str, pass: usize) -> Result<ID3D12PipelineState, String> {
    let code = crate::host::compile(source, windows::core::s!("main"), windows::core::s!("cs_5_1"))
        .map_err(|e| format!("its pass {pass} did not compile ({e})"))?;
    let _igc = crate::intelgen::igc_lock();
    // SAFETY: the description points at the live code and root signature through the call.
    let made = unsafe {
        device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(root),
            CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
            ..Default::default()
        })
    };
    crate::host::own_pipeline(made, &format!("MVFG frame generation, pass {pass}"))
        .map_err(|e| format!("its pass {pass}'s pipeline ({e})"))
}

impl Fine {
    /// None, said in the log, if a pass cannot be made: the plain form stays.
    fn new(device: &ID3D12Device, root: &ID3D12RootSignature) -> Option<Fine> {
        let started = std::time::Instant::now();
        let mut passes = [const { None }; PASSES];
        for pass in FINE_PASSES {
            match make_pass(device, root, &source_of(pass, exact_splat(), true), pass) {
                Ok(made) => passes[pass] = Some(made),
                Err(why) => {
                    tracing::warn!("MVFG frame generation: no finer form, {why}; the plain one stays");
                    return None;
                }
            }
        }
        tracing::info!(ms = started.elapsed().as_millis() as u64, "MVFG frame generation: the finer form is made (XIAOHU_MVFG_FINE)");
        Some(Fine(passes))
    }
}

impl Fewer {
    /// None, said in the log, if a pass cannot be made: the 16 stay.
    fn new(device: &ID3D12Device, root: &ID3D12RootSignature) -> Option<Fewer> {
        let started = std::time::Instant::now();
        let pass = |pass, fine| make_pass(device, root, &source_of(pass, false, fine), pass);
        let made = pass(DOWN3, false).and_then(|down| {
            Ok(Fewer { down, resolve: [pass(RESOLVE_FILL, false)?, pass(RESOLVE_FILL, true)?] })
        });
        match made {
            Ok(made) => {
                tracing::info!(
                    ms = started.elapsed().as_millis() as u64,
                    "MVFG frame generation: 6 passes a generated frame are made (XIAOHU_MVFG_FEWER_PASSES)"
                );
                Some(made)
            }
            Err(why) => {
                tracing::warn!("MVFG frame generation: 16 passes a generated frame stay, {why}");
                None
            }
        }
    }
}

const fn ranges(srvs: u32, uavs: u32) -> [D3D12_DESCRIPTOR_RANGE; 2] {
    let srv = D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: srvs,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let uav = D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        NumDescriptors: uavs,
        OffsetInDescriptorsFromTableStart: srvs,
        ..srv
    };
    [srv, uav]
}

const FRAME_RANGES: [D3D12_DESCRIPTOR_RANGE; 2] = ranges(SRVS, TABLE - SRVS);
// Tier 1 requires every covered view to be populated, Tier 2 every covered UAV.
static DEPTH_RANGES: [D3D12_DESCRIPTOR_RANGE; 2] = ranges(1, 1);
const DEPTH_TABLE: u32 = DEPTH_RANGES[0].NumDescriptors + DEPTH_RANGES[1].NumDescriptors;
const DEPTH_CONSTANTS: u32 = 4;

fn root_params(ranges: &'static [D3D12_DESCRIPTOR_RANGE; 2], constants: u32) -> [D3D12_ROOT_PARAMETER; 2] {
    [
        crate::host::root_param_constants(0, constants),
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: ranges.len() as u32,
                    pDescriptorRanges: ranges.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ]
}

fn depth_params() -> [D3D12_ROOT_PARAMETER; 2] {
    root_params(&DEPTH_RANGES, DEPTH_CONSTANTS)
}

#[cfg(test)]
#[test]
fn scale_depth_table_covers_only_the_two_written_views() {
    // The point load reads t0 and writes u0, with no gaps or unused entries on any binding tier.
    let [sizes, views] = depth_params();
    assert_eq!(sizes.ParameterType, D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS);
    assert_eq!(views.ParameterType, D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE);
    // SAFETY: the tags above select these union members. root_params takes static ranges.
    let (constants, table) = unsafe { (sizes.Anonymous.Constants, views.Anonymous.DescriptorTable) };
    assert_eq!((constants.ShaderRegister, constants.RegisterSpace, constants.Num32BitValues), (0, 0, 4));
    assert_eq!(table.NumDescriptorRanges, 2);
    assert_eq!(DEPTH_TABLE, 2);
    assert_eq!(table.pDescriptorRanges, DEPTH_RANGES.as_ptr());
    let [srv, uav] = DEPTH_RANGES;
    for (range, kind, slot) in [(srv, D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 0), (uav, D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 1)] {
        assert_eq!(range.RangeType, kind);
        assert_eq!((range.RegisterSpace, range.BaseShaderRegister), (0, 0));
        assert_eq!((range.OffsetInDescriptorsFromTableStart, range.NumDescriptors), (slot, 1));
    }
}

impl Shared {
    fn new(device: &ID3D12Device) -> Result<Shared, String> {
        let depth_root = crate::host::root_signature_from_params(device, &depth_params())
            .map_err(|e| format!("its depth root signature ({e})"))?;
        let params = root_params(&FRAME_RANGES, CONSTANTS);
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..Default::default()
        };
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // SAFETY: the description points at the live parameters, ranges and sampler; the blob's bytes are used
        // before it is dropped; plain heap creation and queries.
        let (root, views) = unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)
                .map_err(|e| format!("its root signature ({e})"))?;
            let blob = blob.ok_or("its root signature (no blob)")?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature =
                device.CreateRootSignature(0, bytes).map_err(|e| format!("its root signature ({e})"))?;
            let views: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: (TABLE + DEPTH_TABLE) * TABLES,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| format!("its heap ({e})"))?;
            (root, views)
        };
        let started = std::time::Instant::now();
        let mut pipelines = Vec::with_capacity(PASSES);
        let exact_splat = exact_splat();
        tracing::info!(exact_splat, "MVFG frame generation: scatter footprint");
        for pass in 0..PASSES {
            pipelines.push(if pass == SCALE_DEPTH {
                make_pass(device, &depth_root, SCALE_DEPTH_SOURCE, pass)?
            } else {
                make_pass(device, &root, &source_of(pass, exact_splat, false), pass)?
            });
        }
        tracing::info!(ms = started.elapsed().as_millis() as u64, "MVFG frame generation: {PASSES} passes compiled");
        if fine_asked() {
            FINE.get_or_init(|| Fine::new(device, &root));
        }
        if fewer_asked() {
            FEWER.get_or_init(|| Fewer::new(device, &root));
        }
        // SAFETY: plain queries of a live heap and device.
        unsafe {
            Ok(Shared {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                root,
                depth_root,
                pipelines,
                next: AtomicU32::new(0),
                owners: std::array::from_fn(|_| AtomicU64::new(0)),
            })
        }
    }
}

/// The frame before: our copies of its picture, depth and motion vectors, the part of the latter in use and their
/// scale; `valid` once a generation has copied them.
struct History<T = ID3D12Resource> {
    picture: T,
    inputs: Option<[T; 2]>,
    render: [u32; 2],
    vectors_scale: [f32; 2],
    valid: bool,
    /// [`Frame::jitter`] of it, on its motion grid.
    jitter: [f32; 2],
    /// `picture` was without the interface ([`Frame::with_interface`]).
    bare: bool,
}

// Each context has immutable scratch resources and picture format. Resource
// addresses alone could be recycled after the previous context is dropped.
fn view_owner() -> Option<u64> {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    static NEXT: AtomicU64 = AtomicU64::new(1);
    ENABLED.get_or_init(|| std::env::var("XIAOHU_MVFG_VIEW_CACHE").as_deref() == Ok("1"))
        .then(|| NEXT.fetch_update(Relaxed, Relaxed, |n| n.checked_add(1)).unwrap_or(0))
}

fn fill_context_views(slot: &AtomicU64, owner: Option<u64>, fill: impl FnOnce()) {
    let Some(owner) = owner else {
        fill();
        return;
    };
    // Zero marks an exhausted ID space and always forces a rewrite.
    if owner == 0 || slot.load(Relaxed) != owner {
        fill();
        slot.store(owner, Relaxed);
    }
}

impl<T> History<T> {
    /// Whether a frame whose picture is `bare` or not would be generated
    /// between two pictures of which one has the interface and the other
    /// not: the interface would move in it, half there, so that frame
    /// shows the newer picture as a reset does.
    fn mixes_pictures(&self, bare: bool) -> bool {
        self.valid && self.bare != bare
    }

    /// The frame just generated is the history for the next one.
    fn recorded(&mut self, render: [u32; 2], vectors_scale: [f32; 2], bare: bool) {
        self.render = render;
        self.vectors_scale = vectors_scale;
        self.valid = true;
        self.bare = bare;
    }

    /// Readies the copies of the frame before for a frame whose picture is
    /// `bare` or not. Returns the copies it replaced, whether the frame shows
    /// the newer picture instead of interpolating (no valid history, a
    /// `reset`, or a picture of the other kind than the history's: see
    /// [`History::mixes_pictures`]), and whether that last case applied.
    fn prepare_inputs(
        &mut self,
        [depth, vectors]: [D3D12_RESOURCE_DESC; 2],
        reset: bool,
        bare: bool,
        describe: impl Fn(&T) -> D3D12_RESOURCE_DESC,
        mut make: impl FnMut(&D3D12_RESOURCE_DESC, &str) -> Result<T, String>,
    ) -> Result<(Option<[T; 2]>, bool, bool), String> {
        // Read before the copies are replaced, which invalidates the history.
        let mixed = self.mixes_pictures(bare);
        let like = |mut d: D3D12_RESOURCE_DESC| {
            d.Alignment = 0;
            d.Flags &= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
            d
        };
        // CopyResource copies all subresources even though the shader reads only mip zero.
        // The copies deliberately omit the source's allocation alignment and usage flags.
        let fits = |ours: &T, source: D3D12_RESOURCE_DESC| {
            let copy = describe(ours);
            copy.Dimension == source.Dimension
                && copy.Width == source.Width
                && copy.Height == source.Height
                && copy.DepthOrArraySize == source.DepthOrArraySize
                && copy.MipLevels == source.MipLevels
                && copy.Format == source.Format
                && copy.SampleDesc == source.SampleDesc
        };
        let replaced = if self.inputs.as_ref().is_some_and(|[d, v]| fits(d, depth) && fits(v, vectors)) {
            None
        } else {
            self.replace_inputs(
                make(&like(depth), "the depth before")?,
                make(&like(vectors), "the motion vectors before")?,
            )
        };
        // A reset skips reading the previous frame, but still copies both inputs for the next one.
        Ok((replaced, !self.valid || reset || mixed, mixed))
    }

    fn replace_inputs(&mut self, depth: T, vectors: T) -> Option<[T; 2]> {
        self.valid = false;
        self.inputs.replace([depth, vectors])
    }
}

#[cfg(test)]
#[test]
fn replaced_inputs_live_until_the_list_retires() {
    use std::sync::Arc;
    let depth = Arc::new(1);
    let vectors = Arc::new(2);
    let old = [Arc::downgrade(&depth), Arc::downgrade(&vectors)];
    let mut history = History {
        picture: Arc::new(0),
        inputs: Some([depth, vectors]),
        render: [1280, 720],
        vectors_scale: [1.0; 2],
        valid: true,
        jitter: [0.0; 2],
        bare: false,
    };
    let retired = history.replace_inputs(Arc::new(3), Arc::new(4));
    assert!(!history.valid);
    assert!(old.iter().all(|r| r.upgrade().is_some()));
    drop(retired);
    assert!(old.iter().all(|r| r.upgrade().is_none()));
    assert_eq!(history.inputs.map(|pair| pair.map(|r| *r)), Some([3, 4]));
}

#[cfg(test)]
#[test]
fn a_frame_between_a_picture_with_the_interface_and_one_without_is_not_generated() {
    let mut history = History {
        picture: (),
        inputs: None,
        render: [1, 1],
        vectors_scale: [1.0; 2],
        valid: true,
        jitter: [0.0; 2],
        bare: true,
    };
    assert!(!history.mixes_pictures(true));
    assert!(history.mixes_pictures(false));
    history.bare = false;
    assert!(!history.mixes_pictures(false));
    assert!(history.mixes_pictures(true));
    // Nothing to mix with before a first picture, or after a reset of the history.
    history.valid = false;
    assert!(!history.mixes_pictures(true));
}

#[cfg(test)]
mod history_tests {
    use super::*;
    use std::sync::Arc;

    const GRID: [u32; 2] = [1920, 1080];

    fn inputs(mips: u16) -> [D3D12_RESOURCE_DESC; 2] {
        let mut depth = texture_desc(GRID, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE);
        depth.MipLevels = mips;
        [depth, texture_desc(GRID, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE)]
    }

    fn previous(mips: u16) -> History<Arc<D3D12_RESOURCE_DESC>> {
        History {
            picture: Arc::new(texture_desc(GRID, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE)),
            inputs: Some(inputs(mips).map(Arc::new)),
            render: GRID,
            vectors_scale: [1.0; 2],
            valid: true,
            jitter: [0.0; 2],
            bare: false,
        }
    }

    #[test]
    fn context_counts_all_levels_and_current_history_inputs() {
        let mut history = previous(1);
        let pixels = 1920u64 * 1080;
        let motion = |size| Arc::new(texture_desc(size, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D12_RESOURCE_FLAG_NONE));
        let levels: Vec<_> = (0..=LEVELS).map(|l| motion(level_size(GRID, l))).collect();
        let dilated = motion(GRID);
        let keys = Arc::new(D3D12_RESOURCE_DESC { Width: (pixels + u64::from(COUNTERS)) * 4, ..Default::default() });
        let bytes = |d: &Arc<D3D12_RESOURCE_DESC>| {
            if d.Format == DXGI_FORMAT_UNKNOWN { return d.Width; }
            let stride = if d.Format == DXGI_FORMAT_R16G16B16A16_FLOAT { 8 } else { 4 };
            let base = stride * d.Width * u64::from(d.Height);
            base + if d.MipLevels == 2 { base / 4 } else { 0 }
        };
        let expected = bytes(&dilated) + bytes(&keys) + levels.iter().map(bytes).sum::<u64>() + 12 * pixels;
        assert_eq!(context_memory([&dilated, &keys], &levels, None, &history, bytes), expected);
        history.picture = motion(GRID);
        history.inputs = Some(inputs(2).map(Arc::new));
        let scaled = Arc::new(inputs(1)[0]);
        assert_eq!(context_memory([&dilated, &keys], &levels, Some(&scaled), &history, bytes), expected + 9 * pixels);
    }

    #[derive(Clone, Copy)]
    struct Step {
        offer_bare: bool,
        ran: bool,
        finished: u64,
    }

    fn steps(offer_bare: bool, fences: &[u64]) -> Vec<Step> {
        fences.iter().map(|&finished| Step { offer_bare, ran: true, finished }).collect()
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    struct Seen {
        in_use: u32,
        shown: Option<(bool, bool)>,
    }

    fn run(frames: &[Step]) -> Vec<Seen> {
        let mut ledger = Ledger::default();
        let mut history: History<Arc<D3D12_RESOURCE_DESC>> = History {
            picture: Arc::new(texture_desc(GRID, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE)),
            inputs: None,
            render: GRID,
            vectors_scale: [1.0; 2],
            valid: false,
            jitter: [0.0; 2],
            bare: false,
        };
        let (mut anew, mut earlier) = (true, None::<()>);
        let mut seen = Vec::new();
        for (frame, step) in (1u64..).zip(frames) {
            let in_use = ledger.in_use(step.finished);
            let pick = pick(in_use, 5, step.offer_bare);
            if pick == Pick::Full || !step.ran {
                skipped(&mut anew, &mut earlier);
                seen.push(Seen { in_use, shown: None });
                continue;
            }
            let reset = starts_anew(anew, false, earlier.is_some());
            let bare = pick.bare();
            let (_, show_b, _) = history.prepare_inputs(inputs(1), reset, bare, |r| **r, |d, _| Ok(Arc::new(*d))).unwrap();
            history.recorded(GRID, [1.0; 2], bare);
            (anew, earlier) = (false, Some(()));
            ledger.hold(frame, pick.tables());
            seen.push(Seen { in_use, shown: Some((bare, show_b)) });
        }
        seen
    }

    #[test]
    fn mixed_pictures_never_blend_across_a_change_either_way() {
        let seen = run(&steps(true, &[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2]));
        let shown: Vec<_> = seen.iter().map(|s| s.shown.unwrap()).collect();
        let bare: Vec<_> = shown.iter().map(|s| s.0).collect();
        assert_eq!(bare, [true, true, true, true, true, true, true, true, true, false, true, true]);
        let restarted: Vec<_> = shown.iter().map(|s| s.1).collect();
        assert_eq!(restarted, [true, false, false, false, false, false, false, false, false, true, true, false]);
        let in_use: Vec<_> = seen.iter().map(|s| s.in_use).collect();
        assert_eq!(in_use, [0, 10, 20, 30, 40, 50, 60, 70, 80, 90, 85, 85]);
    }

    #[test]
    fn a_full_ring_shows_the_kept_frame_and_restarts_history() {
        let mut fences = vec![0; 21];
        fences.extend([1, 2]);
        let seen = run(&steps(false, &fences));
        assert!(seen[..19].iter().all(|s| s.shown.is_some_and(|(bare, _)| !bare)));
        assert_eq!(seen[0].shown, Some((false, true)));
        assert!(seen[1..19].iter().all(|s| s.shown == Some((false, false))));
        let in_use: Vec<_> = seen[18..].iter().map(|s| s.in_use).collect();
        assert_eq!(in_use, [90, 95, 95, 90, 90], "frames 19 to 23");
        assert_eq!(&seen[19..21].iter().map(|s| s.shown).collect::<Vec<_>>(), &[None, None]);
        assert_eq!(seen[21].shown, Some((false, true)), "the first frame after the full ring restarts");
        assert_eq!(seen[22].shown, Some((false, false)), "and the next interpolates");
    }

    #[test]
    fn a_list_that_did_not_run_holds_nothing_and_restarts_history() {
        let mut frames = steps(false, &[0, 0, 0, 0]);
        frames[1].ran = false;
        let seen = run(&frames);
        let in_use: Vec<_> = seen.iter().map(|s| s.in_use).collect();
        assert_eq!(in_use, [0, 5, 5, 10]);
        assert_eq!(seen.iter().map(|s| s.shown).collect::<Vec<_>>(), [Some((false, true)), None, Some((false, true)), Some((false, false))]);
    }

    fn transition_to(old_mips: u16, new_mips: u16, reset: bool) {
        let mut history = previous(old_mips);
        let old = history.inputs.as_ref().unwrap().each_ref().map(Arc::downgrade);
        let mut sources = inputs(new_mips);
        if new_mips == 1 {
            // Scaling the active depth rectangle to the unchanged motion grid produces a one-mip UAV.
            sources[0] = texture_desc(GRID, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        }
        let (retired, show_b, _) = history.prepare_inputs(sources, reset, false, |r| **r, |d, _| Ok(Arc::new(*d))).unwrap();
        let copies = history.inputs.as_ref().unwrap();
        assert_eq!((sources[0].MipLevels, copies[0].MipLevels), (new_mips, new_mips));
        assert_eq!(*copies[1], sources[1]);
        let changed = old_mips != new_mips;
        assert_eq!(show_b, reset || changed);
        assert_eq!(history.valid, !changed);
        assert_eq!(retired.is_some(), changed);
        for (weak, resource) in old.iter().zip(retired.as_ref().unwrap_or(copies)) {
            assert!(Arc::ptr_eq(&weak.upgrade().unwrap(), resource));
        }
        drop(retired);
        assert!(old.iter().all(|r| r.upgrade().is_none() == changed));
    }

    #[test]
    fn depth_mips_2_to_1() {
        transition_to(2, 1, false);
    }

    #[test]
    fn depth_mips_2_to_1_on_reset() {
        transition_to(2, 1, true);
    }

    #[test]
    fn depth_mips_1_to_2() {
        transition_to(1, 2, false);
    }

    #[test]
    fn depth_mips_1_to_2_on_reset() {
        transition_to(1, 2, true);
    }

    #[test]
    fn depth_mips_1_to_1_reuses_both_copies() {
        transition_to(1, 1, false);
        transition_to(1, 1, true);
    }

    #[test]
    fn vector_layout_change_replaces_the_pair() {
        let [depth, vectors] = inputs(1);
        for source in [
            D3D12_RESOURCE_DESC { MipLevels: 2, ..vectors },
            D3D12_RESOURCE_DESC { DepthOrArraySize: 2, ..vectors },
            D3D12_RESOURCE_DESC { SampleDesc: DXGI_SAMPLE_DESC { Count: 2, Quality: 0 }, ..vectors },
        ] {
            let mut history = previous(1);
            let (retired, show_b, _) = history.prepare_inputs([depth, source], false, false, |r| **r, |d, _| Ok(Arc::new(*d))).unwrap();
            assert!(retired.is_some() && show_b);
            assert_eq!(*history.inputs.unwrap()[1], source);
        }
    }

    #[test]
    fn failed_vector_allocation_keeps_both_old_copies() {
        let mut history = previous(2);
        let old = history.inputs.clone().unwrap();
        let mut allocations = 0;
        let result = history.prepare_inputs(inputs(1), true, false, |r| **r, |d, _| {
            allocations += 1;
            if allocations == 2 { Err("allocation failed".into()) } else { Ok(Arc::new(*d)) }
        });
        assert!(result.unwrap_err().contains("allocation"));
        assert!(history.valid);
        assert!(history.inputs.unwrap().iter().zip(&old).all(|(a, b)| Arc::ptr_eq(a, b)));
    }
}

fn scaled_depth<T>(slot: &OnceLock<T>, make: impl FnOnce() -> Result<T, String>) -> Result<&T, String> {
    if let Some(depth) = slot.get() {
        return Ok(depth);
    }
    // Allocate before taking the initialization lock. Only publish a success, so the next frame can retry.
    let depth = make()?;
    Ok(slot.get_or_init(|| depth))
}

#[cfg(test)]
#[test]
fn scaled_depth_retries_after_allocation_failure_and_reuses_success() {
    let slot = OnceLock::new();
    assert!(scaled_depth(&slot, || Err("out of memory".into())).unwrap_err().contains("memory"));
    assert_eq!(scaled_depth(&slot, || Ok(42)), Ok(&42));
    assert_eq!(scaled_depth(&slot, || panic!("already allocated")), Ok(&42));
}

/// The part of pyramid level `l` in use for motion of `render` texels: a
/// context's textures can be larger ([`Context::make`]). As `level_of` in the
/// shader.
fn level_size(render: [u32; 2], l: usize) -> [u32; 2] {
    render.map(|n| n.div_ceil(1 << l).max(1))
}

/// A frame generation context: for pictures of one size and format, and inputs of one render size at most.
pub(crate) struct Context {
    view_owner: Option<u64>,
    size: [u32; 2],
    format: DXGI_FORMAT,
    render: [u32; 2],
    scaled_depth: OnceLock<ID3D12Resource>,
    dilated: ID3D12Resource,
    keys: ID3D12Resource,
    levels: Vec<ID3D12Resource>,
    history: Mutex<History>,
}

// SAFETY: D3D12 objects are free-threaded; the history is behind its lock.
unsafe impl Send for Context {}
// SAFETY: as above.
unsafe impl Sync for Context {}

fn heap_default() -> D3D12_HEAP_PROPERTIES {
    D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }
}

fn make_resource(desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES, what: &str) -> Result<ID3D12Resource, String> {
    let host = crate::host::host().ok_or("no host device")?;
    let heap = heap_default();
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a resource.
    unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) }
        .map_err(|e| format!("{what} could not be made ({e})"))?;
    let made = made.ok_or_else(|| format!("{what} could not be made"))?;
    crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, &made);
    crate::residency::set_resource(&host.device, &made, crate::residency::Priority::Critical);
    Ok(made)
}

fn texture_desc(size: [u32; 2], format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0].max(1)),
        Height: size[1].max(1),
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    }
}

/// The state our history copies rest in: a shader's read outside the pixel stage, as the inputs.
const HISTORY_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// A format a shader can read a texture of `format` through: depth formats and typeless ones by their data.
pub(crate) fn read_format(format: DXGI_FORMAT) -> DXGI_FORMAT {
    match format {
        DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_TYPELESS => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_R32G8X24_TYPELESS => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_R24G8_TYPELESS => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        DXGI_FORMAT_D16_UNORM | DXGI_FORMAT_R16_TYPELESS => DXGI_FORMAT_R16_UNORM,
        DXGI_FORMAT_R16G16_TYPELESS => DXGI_FORMAT_R16G16_FLOAT,
        DXGI_FORMAT_R32G32_TYPELESS => DXGI_FORMAT_R32G32_FLOAT,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_TYPELESS => DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
        other => other,
    }
}

/// A format the generated pictures can be written through (no sRGB storage).
pub(crate) fn write_format(format: DXGI_FORMAT) -> DXGI_FORMAT {
    match read_format(format) {
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => DXGI_FORMAT_B8G8R8A8_UNORM,
        other => other,
    }
}

pub(crate) fn vector_history_rect_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_default_off(&ON, "XIAOHU_MVFG_VECTOR_HISTORY_RECT", "MVFG vector history rectangle")
}

// mA in mvfg.hlsl clamps every history load to the previous render size.
fn vector_history_box(desc: &D3D12_RESOURCE_DESC, render: [u32; 2]) -> Option<D3D12_BOX> {
    let [w, h] = render;
    let width = u64::from(w);
    (desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.DepthOrArraySize == 1
        && desc.MipLevels == 1
        && desc.SampleDesc.Count == 1
        && desc.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL.0 == 0
        && matches!(desc.Format, DXGI_FORMAT_R16G16_FLOAT | DXGI_FORMAT_R16G16_TYPELESS
            | DXGI_FORMAT_R32G32_FLOAT | DXGI_FORMAT_R32G32_TYPELESS)
        && w > 0 && h > 0 && width <= desc.Width && h <= desc.Height
        && (width < desc.Width || h < desc.Height))
        .then_some(D3D12_BOX { left: 0, top: 0, front: 0, right: w, bottom: h, back: 1 })
}

fn context_memory<T>(fixed: [&T; 2], levels: &[T], depth: Option<&T>, history: &History<T>, bytes: impl Fn(&T) -> u64) -> u64 {
    fixed.into_iter()
        .chain(levels)
        .chain(depth)
        .chain([&history.picture])
        .chain(history.inputs.iter().flatten())
        .map(bytes)
        .sum()
}

impl Context {
    /// A context for pictures of `size` and `format`, from inputs of `render` at most.
    pub(crate) fn make(size: [u32; 2], format: DXGI_FORMAT, render: [u32; 2]) -> Result<Context, String> {
        let host = crate::host::host().ok_or("no host device")?;
        shared(&host.device)?;
        let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let state = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let dilated = make_resource(&texture_desc(render, DXGI_FORMAT_R16G16B16A16_FLOAT, uav), state, "the dilated motion")?;
        let elements = u64::from(render[0].max(1)) * u64::from(render[1].max(1));
        let keys_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: (elements + u64::from(COUNTERS)) * 4,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: uav,
            ..Default::default()
        };
        let keys = make_resource(&keys_desc, D3D12_RESOURCE_STATE_COMMON, "the scatter keys")?;
        let mut levels = Vec::with_capacity(LEVELS + 1);
        for l in 0..=LEVELS {
            let s = level_size(render, l);
            levels.push(make_resource(&texture_desc(s, DXGI_FORMAT_R16G16B16A16_FLOAT, uav), state, "a motion level")?);
        }
        let picture = make_resource(&texture_desc(size, format, D3D12_RESOURCE_FLAG_NONE), HISTORY_REST, "the picture before")?;
        Ok(Context {
            view_owner: view_owner(),
            size,
            format,
            render,
            scaled_depth: OnceLock::new(),
            dilated,
            keys,
            levels,
            history: Mutex::new(History {
                picture,
                inputs: None,
                render: [0, 0],
                vectors_scale: [0.0, 0.0],
                valid: false,
                jitter: [0.0; 2],
                bare: false,
            }),
        })
    }

    /// Queried for the creation log after generation, when the history copies exist.
    pub(crate) fn memory(&self) -> u64 {
        let history = self.history.lock().unwrap_or_else(|e| e.into_inner());
        context_memory([&self.dilated, &self.keys], &self.levels, self.scaled_depth.get(), &history, |resource| {
            // SAFETY: the context and history lock keep each committed resource alive.
            crate::dlssfg::texture_alloc_bytes(&unsafe { resource.GetDesc() })
        })
    }

    /// Records the generation of `f.outputs.len()` frames between the frame before and `f`'s picture on `list`,
    /// at even steps. The caller retires any replaced depth and motion copies with the list.
    pub(crate) fn generate(&self, list: &ID3D12GraphicsCommandList, f: &Frame) -> Result<Option<[ID3D12Resource; 2]>, String> {
        if f.render.contains(&0) || f.depth_size.contains(&0) {
            return Err(format!(
                "motion {}x{} and depth {}x{} must have non-zero dimensions",
                f.render[0], f.render[1], f.depth_size[0], f.depth_size[1]
            ));
        }
        let host = crate::host::host().ok_or("no host device")?;
        let device = &host.device;
        let shared = shared(device)?;
        if f.size != self.size || f.format != self.format || f.render[0] > self.render[0] || f.render[1] > self.render[1] {
            return Err(format!(
                "the frame ({}x{} format {}, render {}x{}) does not fit the context",
                f.size[0], f.size[1], f.format.0, f.render[0], f.render[1]
            ));
        }
        let count = f.outputs.len().min(MOST as usize);
        if count == 0 {
            return Ok(None);
        }
        let scale_depth = f.depth_size != f.render;
        let depth = if scale_depth {
            scaled_depth(&self.scaled_depth, || {
                let desc = texture_desc(self.render, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
                make_resource(&desc, HISTORY_REST, "the depth at motion resolution")
            })?
        } else {
            f.depth
        };
        let mut history = self.history.lock().unwrap_or_else(|e| e.into_inner());
        let fine = if f.fine { FINE.get().and_then(Option::as_ref) } else { None };
        let fewer = fewer_ready();
        // Only the finer form puts the interface back.
        let bare = f.with_interface.is_some();
        if bare && fine.is_none() {
            return Err("a picture without its interface and no pass to put it back".to_owned());
        }
        // SAFETY: the frame and context keep the resources alive throughout generation.
        let describe = |r: &ID3D12Resource| unsafe { r.GetDesc() };
        let (replaced, show_b, _mixed) = history.prepare_inputs(
            [describe(depth), describe(f.vectors)],
            f.reset,
            bare,
            describe,
            |desc, what| make_resource(desc, HISTORY_REST, what),
        )?;
        let Some([depth_a, vectors_a]) = history.inputs.as_ref() else {
            return Err("no copies of the frame before".to_owned());
        };
        let mut flags = switches();
        if f.depth_inverted {
            flags |= F_DEPTH_INVERTED;
        }
        if read_format(f.format) == DXGI_FORMAT_R16G16B16A16_FLOAT {
            flags |= F_HDR;
        }
        if show_b {
            flags |= F_SHOW_B;
        }
        if bare {
            flags |= F_BARE;
        }
        let vscale = f.vectors_scale.map(|v| if v.is_finite() && v != 0.0 { v } else { 1.0 });
        let a_render = if history.valid { history.render } else { f.render };
        let a_scale = if history.valid { history.vectors_scale } else { vscale };
        // The shader compares A and B motion in B's render-pixel units.
        let a_scale = motion_scale_to_render_grid(a_scale, a_render, f.render);
        let jitter = jitter_on_grid(f.jitter, f.render, f.depth_size);
        let base = Constants {
            rsz: f.render,
            rsz_a: a_render,
            osz: f.size,
            vscale,
            vscale_a: a_scale,
            t: 0.5,
            level: 0,
            flags,
            near: f.planes[0],
            far: f.planes[1],
            tail: self.render[0].max(1) * self.render[1].max(1),
            jitter_b: jitter,
            jitter_a: if history.valid { history.jitter } else { jitter },
            white: interface_white(f.format, crate::hdr::hdr_active(), crate::hdr::paper_white()),
        };

        // The tables: one per generated frame, alike but for the output.
        let first = shared.next.fetch_add(count as u32, Relaxed);
        let srv = |resource: &ID3D12Resource, format: DXGI_FORMAT, at: D3D12_CPU_DESCRIPTOR_HANDLE| {
            let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: read_format(format),
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
                },
            };
            // SAFETY: a live resource and a slot of our heap.
            unsafe { device.CreateShaderResourceView(resource, Some(&desc), at) };
        };
        let uav_tex = |resource: &ID3D12Resource, format: DXGI_FORMAT, at: D3D12_CPU_DESCRIPTOR_HANDLE| {
            let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
            };
            // SAFETY: a live resource and a slot of our heap.
            unsafe { device.CreateUnorderedAccessView(resource, None::<&ID3D12Resource>, Some(&desc), at) };
        };
        let format_of = |r: &ID3D12Resource| {
            // SAFETY: a live resource.
            unsafe { r.GetDesc() }.Format
        };
        let cpu_at = |slot: u32, at: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: shared.cpu + ((slot + at) * shared.step) as usize };
        let gpu_at = |slot: u32| D3D12_GPU_DESCRIPTOR_HANDLE { ptr: shared.gpu + u64::from(slot * shared.step) };
        let mut tables = Vec::with_capacity(count);
        for k in 0..count {
            let table = first.wrapping_add(k as u32) % TABLES;
            let slot = table * TABLE;
            let cpu = |at| cpu_at(slot, at);
            srv(f.picture, f.format, cpu(1));
            srv(depth, format_of(depth), cpu(2));
            srv(f.vectors, format_of(f.vectors), cpu(3));
            srv(depth_a, format_of(depth_a), cpu(4));
            srv(vectors_a, format_of(vectors_a), cpu(5));
            srv(f.with_interface.unwrap_or(f.picture), f.format, cpu(6));
            fill_context_views(&shared.owners[table as usize], self.view_owner, || {
                srv(&history.picture, f.format, cpu(0));
                uav_tex(&self.dilated, DXGI_FORMAT_R16G16B16A16_FLOAT, cpu(SRVS));
                let keys = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_UINT,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            FirstElement: 0,
                            NumElements: self.render[0].max(1) * self.render[1].max(1) + COUNTERS,
                            ..Default::default()
                        },
                    },
                };
                // SAFETY: a live buffer and a slot of our heap.
                unsafe { device.CreateUnorderedAccessView(&self.keys, None::<&ID3D12Resource>, Some(&keys), cpu(SRVS + 1)) };
                for (l, level) in self.levels.iter().enumerate() {
                    uav_tex(level, DXGI_FORMAT_R16G16B16A16_FLOAT, cpu(SRVS + 2 + l as u32));
                }
            });
            uav_tex(&f.outputs[k], write_format(f.format), cpu(TABLE - 1));
            tables.push(gpu_at(slot));
        }

        let groups = |s: [u32; 2]| (s[0].div_ceil(8), s[1].div_ceil(8));
        let all_uav = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
            },
        };
        // SAFETY: an open list; our heap, root signature and pipelines, live for the run; tables written above;
        // resources that live at least as long as the list (the context's, kept by the caller until its lists have
        // run; the caller's inputs and pictures, likewise).
        unsafe {
            let reuse_bindings = crate::perf_flags::mvfg_bind_reuse();
            let mut last_pass = None;
            let mut last_table = None;
            let mut dispatch = |pass: usize, table: D3D12_GPU_DESCRIPTOR_HANDLE, c: &Constants, size: [u32; 2]| {
                if !reuse_bindings || last_pass != Some(pass) {
                    let pipeline = match (pass, fewer) {
                        (DOWN3, Some(fewer)) => &fewer.down,
                        (RESOLVE_FILL, Some(fewer)) => &fewer.resolve[usize::from(fine.is_some())],
                        _ => fine.and_then(|fine| fine.0[pass].as_ref()).unwrap_or(&shared.pipelines[pass]),
                    };
                    list.SetPipelineState(pipeline);
                    last_pass = Some(pass);
                }
                list.SetComputeRoot32BitConstants(0, CONSTANTS, (c as *const Constants).cast(), 0);
                if !reuse_bindings || last_table != Some(table.ptr) {
                    list.SetComputeRootDescriptorTable(1, table);
                    last_table = Some(table.ptr);
                }
                let (x, y) = groups(size);
                list.Dispatch(x, y, 1);
                list.ResourceBarrier(std::slice::from_ref(&all_uav));
            };
            list.SetDescriptorHeaps(&[Some(shared.views.clone())]);
            if scale_depth {
                let slot = TABLES * TABLE + first % TABLES * DEPTH_TABLE;
                let [input, output] = DEPTH_RANGES;
                srv(f.depth, format_of(f.depth), cpu_at(slot, input.OffsetInDescriptorsFromTableStart));
                uav_tex(depth, DXGI_FORMAT_R32_FLOAT, cpu_at(slot, output.OffsetInDescriptorsFromTableStart));
                let sizes = [f.render, f.depth_size];
                let write = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
                list.ResourceBarrier(&[transition(depth, HISTORY_REST, write)]);
                list.SetComputeRootSignature(&shared.depth_root);
                list.SetPipelineState(&shared.pipelines[SCALE_DEPTH]);
                list.SetComputeRoot32BitConstants(0, DEPTH_CONSTANTS, sizes.as_ptr().cast(), 0);
                list.SetComputeRootDescriptorTable(1, gpu_at(slot));
                let (x, y) = groups(f.render);
                list.Dispatch(x, y, 1);
                list.ResourceBarrier(&[transition(depth, write, HISTORY_REST)]);
            }
            list.SetComputeRootSignature(&shared.root);
            if !show_b {
                dispatch(PREP, tables[0], &base, f.render);
            }
            for (k, &table) in tables.iter().enumerate() {
                let mut c = base;
                c.t = (k + 1) as f32 / (count + 1) as f32;
                if show_b {
                    dispatch(RESOLVE, table, &c, f.size);
                    continue;
                }
                for (pass, level) in frame_passes(fewer.is_some()) {
                    c.level = level as u32;
                    dispatch(pass, table, &c, threads_of(pass, level, f.render, f.size));
                }
            }
            // This frame becomes the frame before.
            let copy = |from: &ID3D12Resource, to: &ID3D12Resource, region: Option<D3D12_BOX>| {
                list.ResourceBarrier(&[
                    transition(from, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE),
                    transition(to, HISTORY_REST, D3D12_RESOURCE_STATE_COPY_DEST),
                ]);
                if let Some(region) = region {
                    let location = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
                        // Borrow the live resource through this command.
                        pResource: std::mem::transmute_copy(r),
                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                    };
                    list.CopyTextureRegion(&location(to), 0, 0, 0, &location(from), Some(&region));
                } else {
                    list.CopyResource(to, from);
                }
                list.ResourceBarrier(&[
                    transition(from, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                    transition(to, D3D12_RESOURCE_STATE_COPY_DEST, HISTORY_REST),
                ]);
            };
            copy(f.picture, &history.picture, None);
            copy(depth, depth_a, None);
            let region = if vector_history_rect_enabled() {
                vector_history_box(&f.vectors.GetDesc(), f.render)
                    .and_then(|_| vector_history_box(&vectors_a.GetDesc(), f.render))
            } else {
                None
            };
            copy(f.vectors, vectors_a, region);
        }
        history.recorded(f.render, vscale, bare);
        history.jitter = jitter;
        Ok(replaced)
    }
}

/// Converts a motion-vector multiplier from the source frame's render grid to the current frame's grid.
/// MVFG compares A's and B's motion in B's render-pixel units.
fn motion_scale_to_render_grid(scale: [f32; 2], source: [u32; 2], target: [u32; 2]) -> [f32; 2] {
    // Avoid divisions on the steady-state path; render grids usually remain unchanged.
    if source == target {
        return scale;
    }
    [
        scale[0] * target[0] as f32 / source[0].max(1) as f32,
        scale[1] * target[1] as f32 / source[1].max(1) as f32,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previous_motion_scale_is_converted_to_current_render_grid() {
        assert_eq!(motion_scale_to_render_grid([1.0, 1.0], [1280, 720], [1920, 1080]), [1.5, 1.5]);
        assert_eq!(motion_scale_to_render_grid([0.5, 2.0], [1280, 720], [2560, 720]), [1.0, 2.0]);
        assert_eq!(motion_scale_to_render_grid([1.5, 1.5], [1920, 1080], [1280, 720]), [1.0, 1.0]);
        assert_eq!(motion_scale_to_render_grid([1.25, 0.5], [1920, 1080], [1920, 1080]), [1.25, 0.5]);
    }

    #[test]
    fn every_pass_of_both_forms_compiles_and_the_finer_ones_differ() {
        let compile = |pass, exact, fine| {
            crate::host::compile(&source_of(pass, exact, fine), windows::core::s!("main"), windows::core::s!("cs_5_1"))
                .unwrap_or_else(|e| panic!("pass {pass}, exact splat {exact}, fine {fine}: {e}"))
        };
        for exact in [false, true] {
            for pass in CLEAR..=RESOLVE {
                let plain = compile(pass, exact, false);
                if FINE_PASSES.contains(&pass) {
                    assert_ne!(plain, compile(pass, exact, true), "pass {pass}, exact splat {exact}");
                }
            }
        }
        // Those of the six.
        assert!(!compile(DOWN3, false, false).is_empty());
        for fine in [false, true] {
            assert_ne!(compile(RESOLVE_FILL, false, fine), compile(RESOLVE, false, fine), "it reads the levels, fine {fine}");
        }
    }

    #[test]
    fn six_passes_do_the_work_of_the_sixteen() {
        let old: Vec<_> = frame_passes(false).collect();
        assert_eq!(old.len(), 16);
        assert_eq!(old[..3], [(CLEAR, 0), (KEYS, 0), (SCATTER, 0)]);
        assert_eq!(old[3..9], [0, 1, 2, 3, 4, 5].map(|l| (DOWN, l)));
        assert_eq!(old[9..15], [5, 4, 3, 2, 1, 0].map(|l| (UP, l)));
        assert_eq!(old[15], (RESOLVE, 0));
        let new: Vec<_> = frame_passes(true).collect();
        assert_eq!(new, [(CLEAR, 0), (KEYS, 0), (SCATTER, 0), (DOWN3, 0), (DOWN3, 3), (RESOLVE_FILL, 0)]);
    }

    /// A thread of the pass writes the 4x4, 2x2 and 1 cells above its place: with every size's rounding,
    /// the threads reach each cell the sixteen passes write.
    #[test]
    fn three_levels_at_once_reach_every_cell() {
        for render in [[1120, 624], [1083, 601], [1, 1], [65, 9], [1920, 1080]] {
            for (pass, level) in frame_passes(true).filter(|&(pass, _)| pass == DOWN3) {
                let threads = threads_of(pass, level, render, [0, 0]);
                for step in 1..=DOWN_STEP {
                    let cells = level_size(render, level + step);
                    assert_eq!(cells, threads_of(DOWN, level + step - 1, render, [0, 0]));
                    let shift = DOWN_STEP - step;
                    assert_eq!(cells.map(|n| ((n - 1) >> shift) + 1), threads, "{render:?}, level {}", level + step);
                }
            }
        }
        assert_eq!(threads_of(RESOLVE_FILL, 0, [1120, 624], [1920, 1080]), [1920, 1080]);
        assert_eq!(threads_of(KEYS, 0, [1120, 624], [1920, 1080]), [1120, 624]);
    }

    /// The level a hole's motion comes from: carried down level by level, or looked up in the finest that has any.
    #[test]
    fn a_holes_motion_is_the_one_carried_down() {
        let render = [83, 41];
        // Which cells have motion of their own, thinner on finer levels; none at all in some places.
        let own = |l: usize, [x, y]: [u32; 2]| (x * 7 + y * 13 + l as u32 * 5).is_multiple_of(17 - 2 * l as u32);
        let mut carried: Vec<Vec<Option<usize>>> = Vec::new();
        for l in (0..=LEVELS).rev() {
            let [w, h] = level_size(render, l);
            let coarser = level_size(render, l + 1);
            let row = |y| (0..w).map(move |x| (x, y));
            let cells = (0..h).flat_map(row).map(|(x, y)| {
                let from = || carried.last().and_then(|above| above[((y / 2) * coarser[0] + x / 2) as usize]);
                if own(l, [x, y]) { Some(l) } else { from() }
            });
            let cells = cells.collect();
            carried.push(cells);
        }
        let filled = carried.last().unwrap();
        let mut holes = 0;
        for y in 0..render[1] {
            for x in 0..render[0] {
                let looked_up = (0..=LEVELS).find(|&l| own(l, [x >> l, y >> l]));
                assert_eq!(looked_up, filled[(y * render[0] + x) as usize], "{x}, {y}");
                holes += usize::from(looked_up != Some(0));
            }
        }
        assert!(holes > 1000);
    }

    #[test]
    fn a_level_in_use_is_half_the_one_before_and_fits_a_larger_contexts_textures() {
        for render in [[1120, 624], [1083, 601], [1, 1], [1920, 1080]] {
            assert_eq!(level_size(render, 0), render);
            for l in 0..LEVELS {
                let [finer, coarser] = [level_size(render, l), level_size(render, l + 1)];
                assert_eq!(coarser, finer.map(|n| n.div_ceil(2)));
                let made = level_size([2560, 1440], l);
                assert!(finer[0] <= made[0] && finer[1] <= made[1]);
            }
        }
    }

    #[test]
    fn what_is_asked_while_the_title_runs_wins_over_the_switch() {
        assert!(chosen(AUTO, || true));
        assert!(!chosen(AUTO, || false));
        assert!(chosen(1, || panic!("asked already")));
        assert!(!chosen(0, || panic!("asked already")));
    }

    #[test]
    fn jitter_is_used_on_the_grid_it_belongs_to_only() {
        let render = [1120, 624];
        assert_eq!(jitter_on_grid([0.25, -0.4], render, render), [0.25, -0.4]);
        assert_eq!(jitter_on_grid([0.25, -0.4], [1920, 1080], render), [0.0; 2], "vectors at the output's size");
        assert_eq!(jitter_on_grid([f32::NAN, 0.0], render, render), [0.0; 2]);
        assert_eq!(jitter_on_grid([3.0, 0.0], render, render), [0.0; 2], "no jitter is that large");
    }

    #[test]
    fn the_constants_lie_as_the_shader_reads_them() {
        assert_eq!(std::mem::offset_of!(Constants, t), 40);
        assert_eq!(std::mem::offset_of!(Constants, tail), 60);
        assert_eq!(std::mem::offset_of!(Constants, jitter_b), 64, "a register of its own: no float2 crosses one");
        assert_eq!(std::mem::offset_of!(Constants, jitter_a), 72);
        assert_eq!(std::mem::offset_of!(Constants, white), 80);
    }

    #[test]
    fn the_white_of_the_interface_is_far_below_one_in_hdr() {
        let hdr10 = interface_white(DXGI_FORMAT_R10G10B10A2_UNORM, true, 150.0);
        assert!((0.5..0.6).contains(&hdr10), "{hdr10}");
        assert_eq!(interface_white(DXGI_FORMAT_R10G10B10A2_UNORM, false, 150.0), 1.0, "ten bits without HDR");
        assert_eq!(interface_white(DXGI_FORMAT_R8G8B8A8_UNORM, true, 150.0), 1.0);
        assert_eq!(interface_white(DXGI_FORMAT_R16G16B16A16_FLOAT, false, 160.0), 2.0, "80 nits are 1");
    }

    #[test]
    fn view_cache_refreshes_on_context_changes() {
        let slot = AtomicU64::new(0);
        let mut writes = 0;
        for (owner, expected) in [(1, 1), (1, 1), (2, 2), (1, 3), (0, 4), (0, 5), (1, 6)] {
            fill_context_views(&slot, Some(owner), || writes += 1);
            assert_eq!(writes, expected);
        }
    }

    #[test]
    fn vector_history_rect_keeps_render_edges_and_rejects_unsupported_shapes() {
        let mut d = texture_desc([17, 11], DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE);
        for size in [[1, 1], [13, 9], [17, 9], [13, 11]] {
            let b = vector_history_box(&d, size).unwrap();
            assert_eq!([b.left, b.top, b.front, b.back], [0, 0, 0, 1]);
            assert_eq!([b.right, b.bottom], size);
        }
        for size in [[17, 11], [0, 1], [1, 0], [18, 9], [13, 12]] {
            assert!(vector_history_box(&d, size).is_none());
        }
        d.MipLevels = 2;
        assert!(vector_history_box(&d, [13, 9]).is_none());
        d.MipLevels = 1;
        d.Format = DXGI_FORMAT_D32_FLOAT;
        assert!(vector_history_box(&d, [13, 9]).is_none());
    }

    #[test]
    fn parse_victory_mvfg_and_vfg_x_aliases() {
        assert_eq!(parse_multiplier(None), None);
        assert_eq!(parse_multiplier(Some("")), None);
        assert_eq!(parse_multiplier(Some("0")), Some(0));
        assert_eq!(parse_multiplier(Some("off")), Some(0));
        assert_eq!(parse_multiplier(Some("false")), Some(0));
        assert_eq!(parse_multiplier(Some("1")), Some(1));
        assert_eq!(parse_multiplier(Some("on")), Some(1));
        assert_eq!(parse_multiplier(Some("2")), Some(1));
        assert_eq!(parse_multiplier(Some("2x")), Some(1));
        assert_eq!(parse_multiplier(Some("3")), Some(2));
        assert_eq!(parse_multiplier(Some("3X")), Some(2));
        assert_eq!(parse_multiplier(Some("4")), Some(3));
        assert_eq!(parse_multiplier(Some("4x")), Some(3));
        assert_eq!(parse_multiplier(Some("5")), Some(4));
        assert_eq!(parse_multiplier(Some("5x")), Some(4));
        assert_eq!(parse_multiplier(Some("6")), Some(5));
        assert_eq!(parse_multiplier(Some("6x")), Some(5));
        assert_eq!(parse_multiplier(Some("8")), Some(5));
        assert_eq!(parse_multiplier(Some("bogus")), None);
    }

    #[test]
    fn parse_mvfg_off_switches() {
        assert_eq!(parse_switches(""), 0);
        assert_eq!(parse_switches("nogap, mvflip, nofringe"), 8 | 256 | 0x8000_0000);
    }
}
