//! Live trim of ray-traced reflection roughness cutoff and per-layer ray budget shares
//! (`XIAOHU_NATIVE_PC_REFL_RAYS=1`, part `refl_rays`; off by default).
//!
//! Build 1.0.2.1 (`b99f876b`) reflection table (`crates/xiaohu-game/src/reflections.rs`):
//! - Static table at `0x6b4_d760`, row stride `0x100`, rows 0=Low (no RT reflections), 1=Medium
//!   (console default on both Series X and Series S), 2=High. Active row index at `0x6b4_def4`.
//! - On each image/quality reset (`0x1ee_a9e0` -> `0x1ee_d687`), the title copies the active row
//!   into live running globals uploaded every frame at `0x358_dfb0`:
//!   - `+0x60` -> `0x6b4_df70` & `0x6b4_df80` (`[f32; 2]`): roughness fadeout `[start, end]`.
//!     Stock Medium ships `[0.5, 1.0]` even though Screen Probes (`+0x70` -> `0x6b4_df90`) already
//!     take over 100% by roughness `0.75` (`[0.25, 0.75]`), tracing matte surfaces unnecessarily.
//!   - `+0xb0` -> `0x6b4_dff8` (`[f32; 3]`): per-layer ray budget shares `[opaque, glass, water]`.
//!     Stock ships `[1.0, 1.0, 1.0]` (unbounded). `CS_RayBudgeting_Cull_RayBinning` (`03e3e26783a5799b`)
//!     caps dense 128x128 tiles filling the screen to `floor(4 * f * f)` while keeping 100% of rays
//!     on small reflective surfaces (mirrors, car windows, puddles covering `< 0.75 * f` of a cell).
//!
//! The static table at `0x6b4_d760` is verified at startup and never mutated, so the exact stock
//! (or `XIAOHU_NATIVE_RR_RAYS`) baseline for any active row is always read back cleanly when the
//! part is toggled off live (`XIAOHU_NATIVE_PC_PARTS`), during cutscenes, on close look, or in
//! Photo Mode. If running globals differ from both baseline and trimmed values (e.g. before the
//! first reset or when overridden by another setting), they are left untouched.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

use super::parts::REFL_RAYS;

/// Proved RVAs for build `b99f876b` (`crates/xiaohu-game/src/reflections.rs`).
const TABLE: usize = 0x6B4_D760;
const ROW: usize = 0x100;
const ROWS: usize = 3;
const IN_USE: usize = 0x6B4_DEF4;
const ROUGH_OFF: usize = 0x60;
const PROBE_OFF: usize = 0x70;
const SHARES_OFF: usize = 0xB0;
const RUN_ROUGH: [usize; 2] = [0x6B4_DF70, 0x6B4_DF80];
const RUN_SHARES: usize = 0x6B4_DFF8;

/// Stock table entries for rows 0..3 (Low, Medium, High).
const STOCK_ROUGH: [[f32; 2]; ROWS] = [[0.5, 1.0], [0.5, 1.0], [1.0, 2.0]];
const STOCK_PROBE: [[f32; 2]; ROWS] = [[0.25, 0.75], [0.25, 0.75], [0.5, 0.75]];
/// Allowed table share values at startup: stock (`1.0`) or `XIAOHU_NATIVE_RR_RAYS=half|quarter` (`0.55`, `0.4`).
const KNOWN_SHARES: [f32; 3] = [1.0, 0.55, 0.4];

/// Trimmed roughness fadeout `[start, end]`: keeps glossy surfaces (`< 0.35` on Medium, `< 0.45` on High)
/// at 100%, fades smoothly across the Screen Probes takeover band without touching `+0x70` (`0x6b4_df90`),
/// and stops tracing rays on matte surfaces (`>= 0.70` / `>= 0.75`).
const TRIM_ROUGH_Q1: [f32; 2] = [0.35, 0.70];
const TRIM_ROUGH_Q2: [f32; 2] = [0.45, 0.75];
/// Trimmed per-layer ray budget shares `[opaque, glass, water]` (clamped via `min(baseline, trim)`).
const TRIM_SHARES: [f32; 3] = [0.70, 0.55, 0.60];

static BASE: OnceLock<usize> = OnceLock::new();
/// Telemetry since the last log line: `[trimmed, stock, skipped_row, foreign]`.
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static LAST_ROW: AtomicU32 = AtomicU32::new(u32::MAX);

#[derive(Clone, Copy, Debug, PartialEq)]
struct Values {
    rough: [f32; 2],
    shares: [f32; 3],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Apply {
    Trimmed(u32),
    Stock(u32),
    Skipped(u32),
    Foreign(u32),
}

trait Mem {
    fn read_u32(&self, rva: usize) -> u32;
    fn write_u32(&self, rva: usize, value: u32);
}

struct Live(usize);

impl Mem for Live {
    fn read_u32(&self, rva: usize) -> u32 {
        // SAFETY: `self.0` is the verified title image base; every accessed RVA is an aligned 4-byte global
        // in the static reflection table or the running reflection parameter block.
        unsafe { (*((self.0 + rva) as *const AtomicU32)).load(Relaxed) }
    }

    fn write_u32(&self, rva: usize, value: u32) {
        // SAFETY: as above; single aligned 32-bit float word uploaded per frame by `0x358_dfb0`.
        unsafe { (*((self.0 + rva) as *const AtomicU32)).store(value, Relaxed) }
    }
}

fn read_f32x2(mem: &impl Mem, rva: usize) -> [f32; 2] {
    [f32::from_bits(mem.read_u32(rva)), f32::from_bits(mem.read_u32(rva + 4))]
}

fn read_f32x3(mem: &impl Mem, rva: usize) -> [f32; 3] {
    [f32::from_bits(mem.read_u32(rva)), f32::from_bits(mem.read_u32(rva + 4)), f32::from_bits(mem.read_u32(rva + 8))]
}

fn write_f32x2(mem: &impl Mem, rva: usize, cur: [f32; 2], want: [f32; 2]) {
    for i in 0..2 {
        if cur[i].to_bits() != want[i].to_bits() {
            mem.write_u32(rva + 4 * i, want[i].to_bits());
        }
    }
}

fn write_f32x3(mem: &impl Mem, rva: usize, cur: [f32; 3], want: [f32; 3]) {
    for i in 0..3 {
        if cur[i].to_bits() != want[i].to_bits() {
            mem.write_u32(rva + 4 * i, want[i].to_bits());
        }
    }
}

fn f32s_eq<const N: usize>(a: [f32; N], b: [f32; N]) -> bool {
    (0..N).all(|i| a[i].to_bits() == b[i].to_bits())
}

fn table_known(mem: &impl Mem) -> bool {
    (0..ROWS).all(|row| {
        let at = TABLE + row * ROW;
        let rough_ok = f32s_eq(read_f32x2(mem, at + ROUGH_OFF), STOCK_ROUGH[row]);
        let probe_ok = f32s_eq(read_f32x2(mem, at + PROBE_OFF), STOCK_PROBE[row]);
        let shares = read_f32x3(mem, at + SHARES_OFF);
        let shares_ok = KNOWN_SHARES.iter().any(|&v| f32s_eq(shares, [v; 3]));
        rough_ok && probe_ok && shares_ok
    })
}

fn baseline_for(mem: &impl Mem, row: usize) -> Option<Values> {
    if row != 1 && row != 2 {
        return None;
    }
    let at = TABLE + row * ROW;
    Some(Values { rough: read_f32x2(mem, at + ROUGH_OFF), shares: read_f32x3(mem, at + SHARES_OFF) })
}

fn trimmed_for(row: usize, baseline: Values) -> Option<Values> {
    let rough = match row {
        1 => TRIM_ROUGH_Q1,
        2 => TRIM_ROUGH_Q2,
        _ => return None,
    };
    let shares = [
        baseline.shares[0].min(TRIM_SHARES[0]),
        baseline.shares[1].min(TRIM_SHARES[1]),
        baseline.shares[2].min(TRIM_SHARES[2]),
    ];
    Some(Values { rough, shares })
}

fn apply(mem: &impl Mem, active: bool) -> Apply {
    let row = mem.read_u32(IN_USE);
    let Some(baseline) = baseline_for(mem, row as usize) else {
        return Apply::Skipped(row);
    };
    let Some(trimmed) = trimmed_for(row as usize, baseline) else {
        return Apply::Skipped(row);
    };
    let r0 = read_f32x2(mem, RUN_ROUGH[0]);
    let r1 = read_f32x2(mem, RUN_ROUGH[1]);
    let sh = read_f32x3(mem, RUN_SHARES);
    let known_running = (f32s_eq(r0, baseline.rough) || f32s_eq(r0, trimmed.rough))
        && (f32s_eq(r1, baseline.rough) || f32s_eq(r1, trimmed.rough))
        && (f32s_eq(sh, baseline.shares) || f32s_eq(sh, trimmed.shares));
    if !known_running {
        return Apply::Foreign(row);
    }
    let want = if active { trimmed } else { baseline };
    write_f32x2(mem, RUN_ROUGH[0], r0, want.rough);
    write_f32x2(mem, RUN_ROUGH[1], r1, want.rough);
    write_f32x3(mem, RUN_SHARES, sh, want.shares);
    if active { Apply::Trimmed(row) } else { Apply::Stock(row) }
}

/// Applies or restores the live reflection globals according to `REFL_RAYS` and current scene guards.
pub(crate) fn sync() {
    let Some(&base) = BASE.get() else { return };
    let active = REFL_RAYS.works()
        && crate::render::finds_with_rays()
        && !crate::script_watch::cutscene_plays()
        && !super::is_looked_at_closely();
    match apply(&Live(base), active) {
        Apply::Trimmed(row) => {
            COUNTS[0].fetch_add(1, Relaxed);
            LAST_ROW.store(row, Relaxed);
        }
        Apply::Stock(row) => {
            COUNTS[1].fetch_add(1, Relaxed);
            LAST_ROW.store(row, Relaxed);
        }
        Apply::Skipped(_) => {
            COUNTS[2].fetch_add(1, Relaxed);
        }
        Apply::Foreign(_) => {
            COUNTS[3].fetch_add(1, Relaxed);
        }
    }
}

fn said([trimmed, stock, skipped, foreign]: [u64; 4], row: u32) -> Option<String> {
    let total = trimmed + stock + skipped + foreign;
    (total > 0).then(|| {
        let which = match row {
            1 => "Q1 [0.35..0.70]",
            2 => "Q2 [0.45..0.75]",
            _ => "none",
        };
        format!(
            "reflection rays: trimmed in {trimmed} of {total} frames ({which}, shares 0.70/0.55/0.60; stock {stock}, skipped {skipped}, foreign {foreign}; XIAOHU_NATIVE_PC_REFL_RAYS=0: not)"
        )
    })
}

/// For the periodic log.
pub(crate) fn line() -> Option<String> {
    BASE.get()?;
    said(COUNTS.each_ref().map(|c| c.swap(0, Relaxed)), LAST_ROW.load(Relaxed))
}

/// Verifies the build's static reflection table and enables live trimming when [`REFL_RAYS`] is wanted.
///
/// # Safety
/// See [`super::install`].
pub(super) unsafe fn install(base: usize) {
    if !REFL_RAYS.wanted() {
        return;
    }
    if !table_known(&Live(base)) {
        REFL_RAYS.is_not("the reflection table at +0x6b4d760 does not match this build");
        return;
    }
    let _ = BASE.set(base);
    REFL_RAYS.is_there("reflection roughness cutoff and per-layer ray budget shares are trimmed live");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    struct Fake(RefCell<BTreeMap<usize, u32>>);

    impl Mem for Fake {
        fn read_u32(&self, rva: usize) -> u32 {
            self.0.borrow().get(&rva).copied().unwrap_or(0)
        }
        fn write_u32(&self, rva: usize, value: u32) {
            self.0.borrow_mut().insert(rva, value);
        }
    }

    fn fake_title(row: u32, init_running: bool, share: f32) -> Fake {
        let mem = Fake(RefCell::default());
        for q in 0..ROWS {
            let at = TABLE + q * ROW;
            for i in 0..2 {
                mem.write_u32(at + ROUGH_OFF + 4 * i, STOCK_ROUGH[q][i].to_bits());
                mem.write_u32(at + PROBE_OFF + 4 * i, STOCK_PROBE[q][i].to_bits());
            }
            for i in 0..3 {
                mem.write_u32(at + SHARES_OFF + 4 * i, share.to_bits());
            }
        }
        mem.write_u32(IN_USE, row);
        if init_running && (row as usize) < ROWS {
            let q = row as usize;
            for &at in &RUN_ROUGH {
                for i in 0..2 {
                    mem.write_u32(at + 4 * i, STOCK_ROUGH[q][i].to_bits());
                }
            }
            for i in 0..3 {
                mem.write_u32(RUN_SHARES + 4 * i, share.to_bits());
            }
        }
        mem
    }

    #[test]
    fn table_verification_accepts_stock_and_rr_rays_and_rejects_unknown() {
        for share in KNOWN_SHARES {
            assert!(table_known(&fake_title(1, true, share)), "{share}");
        }
        let bad = fake_title(1, true, 1.0);
        bad.write_u32(TABLE + ROW + ROUGH_OFF, 0.99f32.to_bits());
        assert!(!table_known(&bad));
    }

    #[test]
    fn trims_and_restores_q1_and_q2_live_without_mutating_table() {
        for (row, want_rough) in [(1u32, TRIM_ROUGH_Q1), (2u32, TRIM_ROUGH_Q2)] {
            let mem = fake_title(row, true, 1.0);
            assert_eq!(apply(&mem, true), Apply::Trimmed(row));
            assert_eq!(read_f32x2(&mem, RUN_ROUGH[0]), want_rough);
            assert_eq!(read_f32x2(&mem, RUN_ROUGH[1]), want_rough);
            assert_eq!(read_f32x3(&mem, RUN_SHARES), TRIM_SHARES);
            // Static table stays untouched.
            assert_eq!(read_f32x2(&mem, TABLE + row as usize * ROW + ROUGH_OFF), STOCK_ROUGH[row as usize]);
            assert_eq!(read_f32x3(&mem, TABLE + row as usize * ROW + SHARES_OFF), [1.0; 3]);
            // Live toggle off restores exact baseline.
            assert_eq!(apply(&mem, false), Apply::Stock(row));
            assert_eq!(read_f32x2(&mem, RUN_ROUGH[0]), STOCK_ROUGH[row as usize]);
            assert_eq!(read_f32x2(&mem, RUN_ROUGH[1]), STOCK_ROUGH[row as usize]);
            assert_eq!(read_f32x3(&mem, RUN_SHARES), [1.0; 3]);
        }
    }

    #[test]
    fn clamps_below_rr_rays_quarter_and_skips_low_ultra_uninit_and_foreign() {
        // Never raises XIAOHU_NATIVE_RR_RAYS=quarter (0.40) above 0.40.
        let quarter = fake_title(1, true, 0.4);
        assert_eq!(apply(&quarter, true), Apply::Trimmed(1));
        assert_eq!(read_f32x3(&quarter, RUN_SHARES), [0.4, 0.4, 0.4]);
        assert_eq!(apply(&quarter, false), Apply::Stock(1));
        assert_eq!(read_f32x3(&quarter, RUN_SHARES), [0.4, 0.4, 0.4]);
        // Low (0) and Ultra (3) rows are skipped.
        assert_eq!(apply(&fake_title(0, true, 1.0), true), Apply::Skipped(0));
        assert_eq!(apply(&fake_title(3, false, 1.0), true), Apply::Skipped(3));
        // Uninitialized running globals before first SR_RESET are left untouched.
        let uninit = fake_title(1, false, 1.0);
        assert_eq!(apply(&uninit, true), Apply::Foreign(1));
        assert_eq!(read_f32x2(&uninit, RUN_ROUGH[0]), [0.0, 0.0]);
        // Externally modified running globals (e.g. XIAOHU_REFL_RAYS_HIGH=better) are left untouched.
        let foreign = fake_title(1, true, 1.0);
        foreign.write_u32(RUN_ROUGH[0], 1.0f32.to_bits());
        foreign.write_u32(RUN_ROUGH[0] + 4, 2.0f32.to_bits());
        assert_eq!(apply(&foreign, true), Apply::Foreign(1));
        assert_eq!(read_f32x2(&foreign, RUN_ROUGH[0]), [1.0, 2.0]);
    }

    #[test]
    fn trimmed_ranges_are_non_degenerate_and_log_line_formats() {
        assert!(TRIM_ROUGH_Q1[0] > 0.0 && TRIM_ROUGH_Q1[0] < TRIM_ROUGH_Q1[1] && TRIM_ROUGH_Q1[1] <= 0.75);
        assert!(TRIM_ROUGH_Q2[0] > 0.0 && TRIM_ROUGH_Q2[0] < TRIM_ROUGH_Q2[1] && TRIM_ROUGH_Q2[1] <= 0.75);
        assert!(TRIM_SHARES.iter().all(|&s| s > 0.0 && s < 1.0));
        assert_eq!(said([0; 4], 1), None);
        let line = said([120, 180, 0, 0], 1).unwrap();
        assert!(line.contains("trimmed in 120 of 300 frames") && line.contains("XIAOHU_NATIVE_PC_REFL_RAYS=0: not"), "{line}");
    }
}
