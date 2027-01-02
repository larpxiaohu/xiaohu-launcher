//! How what is mirrored moves in the picture. The engine says how surfaces move, and what a mirror shows does not move with it: it lies behind the
//! surface, as far as the ray went, and may move by itself.
//!
//! `shaders/rr_motion.hlsl` puts each point's mirrored one there, looks where the camera of the picture before saw it, and adds the way of the
//! thing the ray hit ([`super::objects`]). Rougher surfaces keep their own movement. With it DLSS is not told how far the rays went: it wants one or
//! the other. From Xiaohu Native's `dlss/rr/specular_motion.rs` (GPL-3.0-or-later).
use super::*;

const PROGRAM: &[u8] = include_bytes!("../../../shaders/rr_motion.dxil");
const WORDS: usize = 44;
pub(super) const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R32G32_FLOAT;
/// From this roughness on a surface's own movement takes over, up to the second, where it is all.
const ROUGH: [f32; 2] = [0.45, 0.65];
/// Tighter transition under `XIAOHU_NATIVE_RR_ROUGH_NEAR=1`: rough cloth and walls follow surface
/// motion instead of noisy single-ray reflection distance while the camera moves.
const ROUGH_NEAR: [f32; 2] = [0.30, 0.50];

fn rough_near_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_RR_ROUGH_NEAR"))
}

fn rough_range_for(near: bool) -> [f32; 2] {
    if near { ROUGH_NEAR } else { ROUGH }
}

static PASS: Mutex<Option<Pass>> = Mutex::new(None);

fn times(a: &Matrix, b: &Matrix) -> Matrix {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..4).map(|k| a[r][k] * b[k][c]).sum()))
}

/// From where a point is in this picture to where it was in the one of `before`. (The pictures are not moved here.)
pub(super) fn to_before(now: &View, before: &View) -> Matrix {
    let p = &now.projection;
    let (near, bias) = (p[3][2], p[2][2]);
    let back = [[1.0 / p[0][0], 0.0, 0.0, 0.0], [0.0, 1.0 / p[1][1], 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / near], [0.0, 0.0, -1.0, bias / near]];
    let mut turned = times(&now.back, &before.turned);
    for (axis, to) in turned[3][..3].iter_mut().enumerate() {
        *to = (0..3).map(|i| (now.eye[i] - before.eye[i]) * before.turned[i][axis]).sum();
    }
    times(&times(&back, &turned), &before.projection)
}

/// `scale`: what DLSS multiplies the engine's movement by to have pixels. `texels`: of how many points it is known what their rays hit.
fn words(render: [u32; 2], now: &View, before: &View, scale: [f32; 2], step: [f32; 3], texels: u32) -> Result<[u32; WORDS], String> {
    let (p, moved) = (&now.projection, to_before(now, before));
    let scale = [0, 1].map(|i| scale[i] / render[i].max(1) as f32);
    if p[3][2] == 0.0 || scale.iter().any(|s| !s.is_finite() || *s == 0.0) || moved.iter().flatten().any(|v| !v.is_finite()) {
        return Err("the camera or the scale of movement is none".into());
    }
    let mut w = [0; WORDS];
    w[..2].copy_from_slice(&render);
    let numbers = scale.into_iter().chain(now.jitter).chain([p[2][2], p[3][2], p[0][0], p[1][1]]).chain(rough_range_for(rough_near_enabled()));
    let numbers = numbers.chain(moved.into_iter().flatten()).chain(now.turned[..3].iter().flatten().copied()).chain(step);
    w[2..43].iter_mut().zip(numbers).for_each(|(w, n)| *w = n.to_bits());
    w[43] = texels;
    Ok(w)
}

/// What it reads: the depth mirrored rays began at and the picture's, how surfaces move, and of the guides the way surfaces face and how far
/// rays went.
pub(super) struct From<'a> {
    pub(super) reflector: Seen<'a>,
    pub(super) depth: Seen<'a>,
    pub(super) vectors: Seen<'a>,
    pub(super) guides: &'a Guides,
    /// Where on the card what the rays hit is (0: nobody knows).
    pub(super) hits: u64,
}

/// Records `rr_motion.hlsl` using precomputed `pairs` (for `rr_own_lean` wave scheduling).
#[allow(clippy::too_many_arguments)]
pub(super) fn record_with_pairs(device: &ID3D12Device, list: &ID3D12GraphicsCommandList7, from: &From, now: &View, before: Option<&View>, scale: [f32; 2], pairs: &objects::Pairs, to: &ID3D12Resource, render: [u32; 2]) -> Result<(), String> {
    clock::part("how mirrored light moves");
    // (Without a picture before nothing moved, whatever its instances say.)
    let hits = if before.is_some() { from.hits } else { 0 };
    let words = words(render, now, before.unwrap_or(now), scale, pairs.step, if hits == 0 { 0 } else { render[0] * render[1] })?;
    let mut pass = held(&PASS);
    if pass.is_none() {
        *pass = Some(Pass::with_buffers(device, PROGRAM, WORDS as u32, 5, 1, [2, 0])?);
    }
    let [_, _, faces, far] = from.guides;
    let reads = [Some(from.reflector), Some(from.vectors), Some((far, FORMATS[3])), Some((faces, FORMATS[2])), Some(from.depth)];
    let buffers = [if hits == 0 { pairs.at } else { hits }, pairs.at];
    pass.as_mut().ok_or("no program")?.run_with(device, list, &words, &reads, &[(to, FORMAT)], &buffers, render.map(|s| s.div_ceil(8)));
    Ok(())
}

/// Records it into `to`, which programs write now; what is read is at home. `before`: the camera of the picture right before this one.
pub(super) fn record(device: &ID3D12Device, list: &ID3D12GraphicsCommandList7, from: &From, now: &View, before: Option<&View>, scale: [f32; 2], to: &ID3D12Resource, render: [u32; 2]) -> Result<(), String> {
    clock::part("how things moved");
    let pairs = objects::pair(device, list, now.eye, before.map(|b| b.eye))?;
    record_with_pairs(device, list, from, now, before, scale, &pairs, to, render)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rough_near_lowers_specular_motion_transition_only_when_enabled() {
        assert_eq!(rough_range_for(false), [0.45, 0.65]);
        assert_eq!(rough_range_for(true), [0.30, 0.50]);
    }
}
