//! GPU-side skipping of empty indirect `DrawInstanced` (kind 0) and `DrawIndexedInstanced` (kind 1)
//! calls using the title's own argument count (`XIAOHU_NATIVE_PC_EMPTY_DRAW=1`, `empty_draw` among the
//! parts that take turns; off by itself until measured).
//!
//! By D3D12 spec, `ExecuteIndirect` with `MaxCommandCount = 1` and a `CountBuffer` pointing at a
//! 4-byte-aligned count word inside the argument struct runs `min(count, 1)` commands:
//! * For `D3D12_DRAW_ARGUMENTS` (`[VertexCount, InstanceCount, StartVertex, StartInstance]`) and
//!   `D3D12_DRAW_INDEXED_ARGUMENTS` (`[IndexCount, InstanceCount, StartIndex, BaseVertex, StartInstance]`),
//!   `InstanceCount` sits at byte offset `+4`. When `InstanceCount == 0`, the draw emits zero primitives
//!   and zero pixels, so gating on `+4` is bit-exact unconditionally: it skips 54 to 58 of 64
//!   `TiledWeathering` draws, 142 to 159 of 192 `TiledLighting` draws, 8 to 10 of 12 `SSSResolve`
//!   draws, and 37 to 183 empty `VS_Octa*` imposter draws per frame in the GPU command processor.
//! * `VS_Decal_79789b56_Wrapped` (`5d81780e36bf1a03`) writes `[VertexCount, 1, 0, 0]` instead, so its
//!   empty draws have `VertexCount == 0` at byte offset `+0` and `InstanceCount == 1`; gating that
//!   program on `+0` is likewise bit-exact unconditionally and skips it whenever no dynamic decals run.
//!
//! Works on NVIDIA, AMD, Intel, and Wine/vkd3d (unlike indirect dispatch count buffers, draw count
//! buffers are supported in vkd3d).
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::engine::parts::EMPTY_DRAW;

/// `VS_Decal_79789b56_Wrapped`: indirect `DrawInstanced` writes `[VertexCount, 1, 0, 0]`.
pub(super) const VS_DECAL: u64 = 0x5d81_780e_36bf_1a03;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bucket {
    Weathering = 0,
    Lighting = 1,
    Decal = 2,
    OtherDraw = 3,
    Indexed = 4,
}

static GATED: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
static UNGATED: AtomicU64 = AtomicU64::new(0);

fn bucket(kind: usize, vertex: Option<u64>, title: &str) -> Bucket {
    if kind == 1 {
        return Bucket::Indexed;
    }
    if vertex == Some(VS_DECAL) {
        return Bucket::Decal;
    }
    if title.contains("Weathering") {
        return Bucket::Weathering;
    }
    if title.contains("Lighting") || title.contains("PBR_MATERIAL") || title.contains("SSS") {
        return Bucket::Lighting;
    }
    Bucket::OtherDraw
}

/// Byte offset inside the indirect argument buffer whose 32-bit word serves as `ExecuteIndirect`'s
/// `CountBuffer` when `EMPTY_DRAW` is active (`+4` for `InstanceCount`, `+0` for `VS_Decal`'s
/// `VertexCountPerInstance`).
#[inline]
pub(super) fn count_offset(kind: usize, vertex: Option<u64>, on: bool) -> Option<u64> {
    if !on {
        return None;
    }
    match kind {
        0 => Some(if vertex == Some(VS_DECAL) { 0 } else { 4 }),
        1 => Some(4),
        _ => None,
    }
}

/// Count-buffer byte offset for an indirect `DrawInstanced` (`kind == 0`) or `DrawIndexedInstanced`
/// (`kind == 1`), recording telemetry for the periodic log line.
#[inline]
pub(super) fn count_for(kind: usize, vertex: Option<u64>, title: &str) -> Option<u64> {
    if !matches!(kind, 0 | 1) || !EMPTY_DRAW.is_asked_for() {
        return None;
    }
    if !EMPTY_DRAW.on() {
        UNGATED.fetch_add(1, Relaxed);
        return None;
    }
    let offset = count_offset(kind, vertex, true)?;
    GATED[bucket(kind, vertex, title) as usize].fetch_add(1, Relaxed);
    Some(offset)
}

/// For the log: since the last time.
pub(super) fn line() -> Option<String> {
    said(GATED.each_ref().map(|n| n.swap(0, Relaxed)), UNGATED.swap(0, Relaxed))
}

fn said([weathering, lighting, decal, other_draw, indexed]: [u64; 5], ungated: u64) -> Option<String> {
    let gated = weathering + lighting + decal + other_draw + indexed;
    (gated + ungated > 0).then(|| {
        format!(
            "empty indirect draws: {gated} gated by the card's own count ({weathering} weathering, {lighting} tiled lighting/SSS, {decal} decal vertex-count, {other_draw} other draw, {indexed} indexed; {ungated} ungated; XIAOHU_NATIVE_PC_EMPTY_DRAW=0: off)"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_offset_picks_instance_count_except_vs_decal() {
        assert_eq!(count_offset(0, None, true), Some(4));
        assert_eq!(count_offset(0, Some(0x25eb_c920_0000_0000), true), Some(4));
        assert_eq!(count_offset(0, Some(VS_DECAL), true), Some(0));
        assert_eq!(count_offset(1, None, true), Some(4));
        assert_eq!(count_offset(1, Some(VS_DECAL), true), Some(4));
        assert_eq!(count_offset(2, None, true), None);
        assert_eq!(count_offset(3, None, true), None);
        for kind in 0..=3 {
            assert_eq!(count_offset(kind, Some(VS_DECAL), false), None);
            assert_eq!(count_offset(kind, None, false), None);
        }
    }

    #[test]
    fn off_by_default_gates_nothing() {
        if std::env::var_os("XIAOHU_NATIVE_PC_EMPTY_DRAW").is_none()
            && std::env::var_os("XIAOHU_NATIVE_PC_PARTS").is_none()
        {
            assert_eq!(count_for(0, None, "PS_TiledWeathering"), None);
            assert_eq!(count_for(0, Some(VS_DECAL), "VS_Decal"), None);
            assert_eq!(count_for(1, None, "VS_Octa"), None);
        }
    }

    #[test]
    fn buckets_classify_weathering_lighting_decal_and_indexed() {
        assert_eq!(bucket(0, None, "PS_TiledWeathering_0"), Bucket::Weathering);
        assert_eq!(bucket(0, None, "PS_PBR_MATERIAL_STANDARD"), Bucket::Lighting);
        assert_eq!(bucket(0, None, "VS_TiledLighting"), Bucket::Lighting);
        assert_eq!(bucket(0, None, "PS_SSSResolve"), Bucket::Lighting);
        assert_eq!(bucket(0, Some(VS_DECAL), "VS_Decal"), Bucket::Decal);
        assert_eq!(bucket(0, None, "VS_FlareMaskSingleStar"), Bucket::OtherDraw);
        assert_eq!(bucket(1, None, "VS_Octa"), Bucket::Indexed);
    }

    #[test]
    fn log_line_formats_and_stays_silent_when_unused() {
        assert_eq!(said([0; 5], 0), None);
        let line = said([640, 1920, 10, 20, 840], 120).unwrap();
        assert!(line.contains("3430 gated by the card's own count"), "{line}");
        assert!(line.contains("640 weathering, 1920 tiled lighting/SSS, 10 decal vertex-count, 20 other draw, 840 indexed; 120 ungated"), "{line}");
    }
}
