//! Both frame generators (FSR and MVFG) judged against the true middle picture of three road scenes: day, building shade, and night.
//! Built on `Road` of [`super::fsr::generated`]'s tests, with optional PNG dumps (`XIAOHU_NATIVE_TRUTH_SHOTS=<folder>`).
use std::path::{Path, PathBuf};
use std::sync::Arc;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::dlssg::For;
use super::fsr;
use super::generate::{self, Copies, Inputs, Lie, Said, View};
use super::mvfg;
use super::pictures;
use super::testgpu::{Gpu, committed};

const SIZE: [u32; 2] = [1280, 720];
const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R10G10B10A2_UNORM;
const HIGH: f32 = 1.6;
const PLANES: [f32; 2] = [10_000.0, 0.05];
const DEGREES: f32 = 50.0;
const ASPECT: f32 = 16.0 / 9.0;
/// Bit 22 (`F_NO_LVL0_CLEAR` in `shaders/mvfg.hlsl`).
const NO_LVL0_CLEAR: u32 = 1 << 22;

#[derive(Clone, Copy)]
enum Kind {
    Day,
    Shade,
    Night,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Day => "day",
            Kind::Shade => "shade",
            Kind::Night => "night",
        }
    }
}

#[derive(Clone, Copy)]
enum Surface {
    Sky,
    Car,
    Passer,
    Road { under: bool, side: bool },
}

struct Sample {
    rgb: [f32; 3],
    far: f32,
    surface: Surface,
}

/// A road under a camera that drives forward, a car with two wheels before it, and its 1.5 m shadow cast to the left and toward the camera.
struct Scene {
    kind: Kind,
    /// Camera distance along the road: now and the frame before.
    at: [f32; 2],
    /// Optional passing foreground car (`[now_x, prev_x]`) to move disocclusion holes from frame to frame.
    passer_x: Option<[f32; 2]>,
}

fn hash2(ix: i32, iz: i32) -> f32 {
    let mut h = (ix as u32).wrapping_mul(0x27d4_eb2d) ^ (iz as u32).wrapping_mul(0x1656_67b1);
    h ^= h >> 15;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    (h & 0xFFFF) as f32 * (2.0 / 65535.0) - 1.0
}

fn value_noise(x: f32, z: f32) -> f32 {
    let (fx, fz) = (x.floor(), z.floor());
    let (ix, iz) = (fx as i32, fz as i32);
    let (tx, tz) = (x - fx, z - fz);
    let (ux, uz) = (tx * tx * (3.0 - 2.0 * tx), tz * tz * (3.0 - 2.0 * tz));
    let a = hash2(ix, iz) + (hash2(ix + 1, iz) - hash2(ix, iz)) * ux;
    let b = hash2(ix, iz + 1) + (hash2(ix + 1, iz + 1) - hash2(ix, iz + 1)) * ux;
    a + (b - a) * uz
}

fn asphalt_grain(wx: f32, wz: f32) -> f32 {
    0.65 * value_noise(wx * 7.0, wz * 7.0) + 0.35 * value_noise(wx * 21.0 + 13.7, wz * 21.0 - 5.3)
}

impl Scene {
    fn sees(&self, x: f32, y: f32, at: f32) -> Sample {
        let tan = (DEGREES.to_radians() / 2.0).tan();
        let (right, up) = ((x * 2.0 - 1.0) * tan * ASPECT, (1.0 - y * 2.0) * tan);
        if let Some([px, _]) = self.passer_x {
            let (wx, wy) = (right * 4.6, HIGH + up * 4.6);
            if (wx - px).abs() < 0.75 && (0.25..1.30).contains(&wy) {
                let shade = 0.85 + 0.15 * ((wx - px) * 3.0 + wy * 2.0).sin();
                return Sample { rgb: [0.22 * shade, 0.48 * shade, 0.78 * shade], far: 4.6, surface: Surface::Passer };
            }
        }
        // Car body at far = 5.0 m, rear bumper at wy = 0.35 m, roof at wy = 1.35 m.
        let (cx, cy) = (right * 5.0, HIGH + up * 5.0);
        let body = cx.abs() < 0.95 && (0.35..0.95).contains(&cy);
        let cabin = cx.abs() < 0.74 && (0.95..1.35).contains(&cy);
        if body || cabin {
            let paint = match self.kind {
                Kind::Day => [0.70, 0.20, 0.16],
                Kind::Shade => [0.28, 0.09, 0.08],
                Kind::Night => [0.16, 0.05, 0.05],
            };
            let rgb = if cabin && cx.abs() < 0.62 && (1.00..1.28).contains(&cy) {
                match self.kind {
                    Kind::Night => [0.04, 0.05, 0.07],
                    _ => [0.10, 0.14, 0.18],
                }
            } else if body && (0.58..0.88).contains(&cx.abs()) && (0.68..0.84).contains(&cy) {
                match self.kind {
                    Kind::Night => [0.75, 0.10, 0.06],
                    _ => [0.92, 0.14, 0.10],
                }
            } else if body && cx.abs() < 0.22 && (0.50..0.63).contains(&cy) {
                match self.kind {
                    Kind::Day => [0.86, 0.86, 0.82],
                    Kind::Shade => [0.30, 0.30, 0.28],
                    Kind::Night => [0.18, 0.18, 0.16],
                }
            } else if body && cy < 0.45 {
                match self.kind {
                    Kind::Night => [0.05, 0.05, 0.06],
                    _ => [0.18, 0.18, 0.20],
                }
            } else {
                let grad = 0.85 + 0.25 * (cy - 0.35);
                paint.map(|c| c * grad)
            };
            return Sample { rgb, far: 5.0, surface: Surface::Car };
        }
        // Two rear wheels at far = 5.05 m.
        let (tx, ty) = (right * 5.05, HIGH + up * 5.05);
        if (0.56..0.92).contains(&tx.abs()) && (0.0..0.42).contains(&ty) {
            let tread = 0.015 * (ty * 40.0).sin();
            let base = if matches!(self.kind, Kind::Night) { 0.03 } else { 0.07 };
            return Sample { rgb: [base + tread, base + tread, base + 0.01 + tread], far: 5.05, surface: Surface::Car };
        }
        if up >= -0.008 {
            let sky = match self.kind {
                Kind::Day => [0.46, 0.56, 0.72],
                Kind::Shade => [0.36, 0.44, 0.58],
                Kind::Night => [0.025, 0.030, 0.045],
            };
            return Sample { rgb: sky, far: PLANES[0], surface: Surface::Sky };
        }
        let far = -HIGH / up;
        let (wx, wz) = (right * far, at + far);
        let grain = asphalt_grain(wx, wz);
        let dashed = (-1.60..-1.40).contains(&wx) && wz.rem_euclid(4.0) < 2.0;
        let kerb = wx >= 2.40 || wx <= -3.60;
        let joint = kerb && wz.rem_euclid(1.5) < 0.08;
        // Under-car shadow directly beneath footprint, and 1.5 m shadow cast left and toward the camera: (-1.35, -0.65) m.
        let under = wx.abs() <= 1.05 && (4.95..8.85).contains(&far);
        let s_lo = ((-0.95 - wx) / 1.35).max((5.0 - far) / 0.65).max(0.0);
        let s_hi = ((0.95 - wx) / 1.35).min((8.8 - far) / 0.65).min(1.0);
        let side = s_lo <= s_hi && !under;
        let shadowed = under || side;
        let rgb = match self.kind {
            Kind::Day | Kind::Shade => {
                let mut base = if dashed {
                    [0.88, 0.88, 0.86]
                } else if kerb {
                    if joint { [0.50, 0.49, 0.47] } else { [0.64, 0.63, 0.60] }
                } else {
                    let g = 0.045 * grain;
                    [0.42 + g, 0.42 + g, 0.43 + g]
                };
                if matches!(self.kind, Kind::Shade) {
                    let in_strip = wz.rem_euclid(14.0) < 2.5;
                    let building = if in_strip { 1.0 } else { 0.30 };
                    let car = if !shadowed { 1.0 } else if in_strip { 0.18 } else { 0.55 };
                    base = base.map(|c| c * building * car);
                } else if shadowed {
                    base = base.map(|c| c * 0.18);
                }
                base
            }
            Kind::Night => {
                let k = if shadowed { 5.0 / 15.0 } else { 1.0 };
                if dashed {
                    let v = (42.0 / 255.0) * k;
                    [v, v, v]
                } else if kerb {
                    let v = (24.0 / 255.0) * k;
                    [v, v, v * 0.96]
                } else {
                    let v = if shadowed { (5.0 + 0.5 * grain) / 255.0 } else { (15.0 + 1.5 * grain) / 255.0 };
                    [v, v, v * 1.02]
                }
            }
        };
        Sample { rgb, far, surface: Surface::Road { under, side } }
    }

    fn view(&self, which: usize) -> View {
        generate::tests::view_with([0.0, HIGH, -self.at[which]], PLANES[1], PLANES[0], DEGREES, ASPECT)
    }

    /// Renders RGB (`R10G10B10A2`), reversed-Z depth (`R32F`), and B-to-A motion vectors (`R16G16F`).
    fn gives(&self, [wide, high]: [u32; 2]) -> [Vec<u32>; 3] {
        let tan = (DEGREES.to_radians() / 2.0).tan();
        let depth = |far: f32| ((PLANES[1] * PLANES[0] / far - PLANES[1]) / (PLANES[0] - PLANES[1])).to_bits();
        let n = (wide * high) as usize;
        let (mut rgb, mut dep, mut mov) = (Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n));
        for py in 0..high {
            let y = (py as f32 + 0.5) / high as f32;
            for px in 0..wide {
                let x = (px as f32 + 0.5) / wide as f32;
                let s = self.sees(x, y, self.at[0]);
                let moved = match s.surface {
                    Surface::Road { .. } => {
                        let was = s.far + self.at[0] - self.at[1];
                        [(x - 0.5) * (s.far / was - 1.0) * wide as f32, (y - 0.5) * (s.far / was - 1.0) * high as f32]
                    }
                    Surface::Passer => {
                        let [now_x, prev_x] = self.passer_x.unwrap_or([0.0; 2]);
                        [(prev_x - now_x) / (2.0 * 4.6 * tan * ASPECT) * wide as f32, 0.0]
                    }
                    Surface::Car | Surface::Sky => [0.0; 2],
                };
                rgb.push(pack(s.rgb));
                dep.push(depth(s.far));
                mov.push(half(moved[0]) | (half(moved[1]) << 16));
            }
        }
        [rgb, dep, mov]
    }

    /// True midpoint picture and per-pixel region tag: 0 side, 1 under, 2 behind, 3 low, 4 else.
    fn truth(&self, [wide, high]: [u32; 2]) -> (Vec<u32>, Vec<u8>) {
        let mid = 0.5 * (self.at[0] + self.at[1]);
        let low_y = (high * 92) / 100;
        let behind_y0 = low_y.saturating_sub(high / 10);
        let (car_x0, car_x1) = ((wide * 493) / 1280, (wide * 787) / 1280);
        let n = (wide * high) as usize;
        let (mut rgb, mut reg) = (Vec::with_capacity(n), Vec::with_capacity(n));
        for py in 0..high {
            let y = (py as f32 + 0.5) / high as f32;
            for px in 0..wide {
                let x = (px as f32 + 0.5) / wide as f32;
                let s = self.sees(x, y, mid);
                let r = if py >= low_y {
                    3
                } else {
                    match s.surface {
                        Surface::Road { under: true, .. } => 1,
                        Surface::Road { side: true, .. } => 0,
                        Surface::Road { .. } if py >= behind_y0 && (car_x0..=car_x1).contains(&px) => 2,
                        _ => 4,
                    }
                };
                rgb.push(pack(s.rgb));
                reg.push(r);
            }
        }
        (rgb, reg)
    }
}

fn pack(rgb: [f32; 3]) -> u32 {
    let c = |v: f32| (v.clamp(0.0, 1.0) * 1023.0).round() as u32;
    c(rgb[0]) | (c(rgb[1]) << 10) | (c(rgb[2]) << 20) | (3 << 30)
}

fn rgb255(word: u32) -> [f64; 3] {
    [0, 10, 20].map(|shift| f64::from((word >> shift) & 1023) * (255.0 / 1023.0))
}

fn half(v: f32) -> u32 {
    let bits = v.to_bits();
    let power = (bits >> 23 & 0xFF) as i32 - 112;
    (bits >> 16 & 0x8000) | if power > 0 { (power as u32) << 10 | bits >> 13 & 0x3FF } else { 0 }
}

fn fill_bytes(gpu: &Gpu, texture: &ID3D12Resource, format: DXGI_FORMAT, size: [u32; 2], pitch: u32, bytes: &[u8]) {
    let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes.len() as u64, D3D12_RESOURCE_FLAG_NONE);
    gpu.write_buffer(&buffer, 0, bytes);
    // SAFETY: an open list; a texture that is there, at home before and behind it.
    gpu.run(|list| unsafe {
        generate::turn(list, &[texture], Lie::Home, Lie::CopiedInto);
        Gpu::records_rows(list, texture, &buffer, format, size, pitch, true);
        generate::turn(list, &[texture], Lie::CopiedInto, Lie::Home);
    });
}

fn fill(gpu: &Gpu, texture: &ID3D12Resource, format: DXGI_FORMAT, size: [u32; 2], all: &[u32]) {
    let bytes: Vec<u8> = all.iter().flat_map(|v| v.to_le_bytes()).collect();
    fill_bytes(gpu, texture, format, size, size[0] * 4, &bytes);
}

fn words(gpu: &Gpu, texture: &ID3D12Resource, format: DXGI_FORMAT, size: [u32; 2]) -> Vec<u32> {
    let bytes = u64::from(size[0] * size[1] * 4);
    let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_FLAG_NONE);
    gpu.copy_rows(texture, &buffer, format, size, size[0] * 4, false);
    gpu.read_buffer(&buffer, 0, bytes).chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
}

fn means(got: &[u32], truth: &[u32], regions: &[u8]) -> [f64; 5] {
    let (mut sum, mut count) = ([0.0f64; 5], [0u64; 5]);
    for ((&g, &t), &r) in got.iter().zip(truth).zip(regions) {
        let (a, b) = (rgb255(g), rgb255(t));
        sum[r as usize] += ((a[0] - b[0]).abs() + (a[1] - b[1]).abs() + (a[2] - b[2]).abs()) / 3.0;
        count[r as usize] += 1;
    }
    std::array::from_fn(|i| if count[i] > 0 { sum[i] / count[i] as f64 } else { 0.0 })
}

fn write_png(path: &Path, size: [u32; 2], pixels: &[u32]) {
    let mut bytes = Vec::with_capacity((size[0] * size[1] * 3) as usize);
    for &w in pixels {
        for c in rgb255(w) {
            bytes.push(c.round().clamp(0.0, 255.0) as u8);
        }
    }
    std::fs::write(path, pictures::png(size, &bytes)).unwrap();
}

fn write_diff_png(path: &Path, size: [u32; 2], got: &[u32], truth: &[u32]) {
    let mut bytes = Vec::with_capacity((size[0] * size[1] * 3) as usize);
    for (&g, &t) in got.iter().zip(truth) {
        let (a, b) = (rgb255(g), rgb255(t));
        for i in 0..3 {
            bytes.push(((a[i] - b[i]).abs() * 8.0).round().clamp(0.0, 255.0) as u8);
        }
    }
    std::fs::write(path, pictures::png(size, &bytes)).unwrap();
}

/// Runs both FSR (when `XIAOHU_NATIVE_FSR_PATH` holds AMD's library) and MVFG across three road scenes and three speeds, printing mean errors vs the
/// midpoint truth for five regions and failing only where a mend worsens "all else" by more than 0.3 of 255.
#[test]
fn truth_table_for_fsr_and_mvfg() {
    let Some(gpu) = Gpu::get() else { return };
    let shots_dir = std::env::var_os("XIAOHU_NATIVE_TRUTH_SHOTS").map(PathBuf::from).filter(|p| !p.as_os_str().is_empty());
    if let Some(dir) = &shots_dir {
        std::fs::create_dir_all(dir).unwrap();
    }
    let fsr_lib: Option<&'static fsr::Library> = std::env::var_os("XIAOHU_NATIVE_FSR_PATH")
        .map(PathBuf::from)
        .filter(|f| f.join(fsr::generated::PART).is_file())
        .map(|f| Box::leak(Box::new(fsr::load(&f).unwrap().0)) as &'static fsr::Library);
    let texture = |format, flags| generate::texture(&gpu.device, &generate::plain(SIZE, format, flags)).unwrap();
    let copies = Arc::new(Copies::for_tests(texture(DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE), texture(DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE)));
    let picture = texture(FORMAT, D3D12_RESOURCE_FLAG_NONE);
    let into = [texture(FORMAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)];
    let said = Said { render: SIZE, vectors_size: SIZE, planes: PLANES, fov: DEGREES.to_radians(), ..generate::tests::SAID_LARGE };
    let of = For { size: SIZE, format: FORMAT, render: SIZE };
    let mvfg_variants = [("none", ""), ("band", "band"), ("light", "light"), ("band,dark,light", "band,dark,light")];
    let mvfg_progs: Vec<_> = mvfg_variants.iter().map(|&(_, spec)| Arc::new(mvfg::Programs::for_tests(&gpu.device, true, false, mvfg::mends(spec)).unwrap())).collect();
    println!("{:<6} {:>4}  {:<5} {:<16} {:>6} {:>6} {:>6} {:>6} {:>6}", "scene", "step", "maker", "variant", "side", "under", "behind", "low", "else");
    let mut worse = Vec::new();
    for kind in [Kind::Day, Kind::Shade, Kind::Night] {
        for step in [0.4f32, 0.8, 1.6] {
            let step_tag = format!("{step:.1}").replace('.', "p");
            let frames: Vec<_> = (0..5)
                .map(|n| {
                    let scene = Scene { kind, at: [n as f32 * step, (n as f32 - 1.0) * step], passer_x: None };
                    (scene.gives(SIZE), scene.view(0), scene.view(1))
                })
                .collect();
            let last_scene = Scene { kind, at: [4.0 * step, 3.0 * step], passer_x: None };
            let (truth, regions) = last_scene.truth(SIZE);
            if let Some(dir) = &shots_dir {
                write_png(&dir.join(format!("{}-{step_tag}-truth.png", kind.name())), SIZE, &truth);
            }
            if let Some(library) = fsr_lib {
                let mut fsr_variants: Vec<(&str, bool)> = vec![("stock", false)];
                if fsr::generated::has_wide() {
                    fsr_variants.push(("wide", true));
                }
                let mut base_else = 0.0f64;
                for (label, wide) in fsr_variants {
                    let made = fsr::generated::Generation::of(library, &gpu.device, of, fsr::generated::marks(&said, FORMAT, false)).unwrap();
                    made.with_wide(wide);
                    for (n, ([rgb, dep, mov], view, prev)) in frames.iter().enumerate() {
                        fill(&gpu, &copies.depth, DXGI_FORMAT_R32_FLOAT, SIZE, dep);
                        fill(&gpu, &copies.vectors, DXGI_FORMAT_R16G16_FLOAT, SIZE, mov);
                        fill(&gpu, &picture, FORMAT, SIZE, rgb);
                        let inputs = Inputs { copies: copies.clone(), said, view: Some(*view), consumed: Default::default() };
                        let work = fsr::generated::Work {
                            swap_chain: std::ptr::null_mut(),
                            picture: &picture,
                            hudless: None,
                            into: &into,
                            inputs: &inputs,
                            view,
                            earlier: Some(prev),
                            milliseconds: 25.0,
                            reset: n == 0,
                            bright: false,
                        };
                        let mut done = Ok(());
                        // SAFETY: an open list; everything lives until it has run.
                        gpu.run(|list| done = unsafe { made.record(list, &work) });
                        done.unwrap();
                    }
                    let got = words(&gpu, &into[0], FORMAT, SIZE);
                    let m = means(&got, &truth, &regions);
                    println!("{:<6} {:>4.1}  {:<5} {:<16} {:>6.2} {:>6.2} {:>6.2} {:>6.2} {:>6.2}", kind.name(), step, "fsr", label, m[0], m[1], m[2], m[3], m[4]);
                    if let Some(dir) = &shots_dir {
                        write_png(&dir.join(format!("{}-{step_tag}-fsr-{label}-gen.png", kind.name())), SIZE, &got);
                        write_diff_png(&dir.join(format!("{}-{step_tag}-fsr-{label}-diff8.png", kind.name())), SIZE, &got, &truth);
                    }
                    if !wide {
                        base_else = m[4];
                    } else if m[4] > base_else + 0.3 {
                        worse.push(format!("{} {step:.1} fsr/{label}: else {:.2} vs {:.2}", kind.name(), m[4], base_else));
                    }
                }
            }
            let mut base_else = 0.0f64;
            for ((label, _), progs) in mvfg_variants.iter().zip(&mvfg_progs) {
                let context = mvfg::Context::for_tests(progs.clone(), of, mvfg::marks(&said)).unwrap();
                for (n, ([rgb, dep, mov], view, _)) in frames.iter().enumerate() {
                    fill(&gpu, &copies.depth, DXGI_FORMAT_R32_FLOAT, SIZE, dep);
                    fill(&gpu, &copies.vectors, DXGI_FORMAT_R16G16_FLOAT, SIZE, mov);
                    fill(&gpu, &picture, FORMAT, SIZE, rgb);
                    let inputs = Inputs { copies: copies.clone(), said, view: Some(*view), consumed: Default::default() };
                    // SAFETY: a list that has run before anything goes.
                    gpu.run(|list| unsafe { context.record(list, &mvfg::Work { picture: &picture, into: &into, inputs: &inputs, reset: n == 0 }) }.unwrap());
                }
                let got = words(&gpu, &into[0], FORMAT, SIZE);
                let m = means(&got, &truth, &regions);
                println!("{:<6} {:>4.1}  {:<5} {:<16} {:>6.2} {:>6.2} {:>6.2} {:>6.2} {:>6.2}", kind.name(), step, "mvfg", label, m[0], m[1], m[2], m[3], m[4]);
                if let Some(dir) = &shots_dir {
                    let tag = label.replace(',', "_");
                    write_png(&dir.join(format!("{}-{step_tag}-mvfg-{tag}-gen.png", kind.name())), SIZE, &got);
                    write_diff_png(&dir.join(format!("{}-{step_tag}-mvfg-{tag}-diff8.png", kind.name())), SIZE, &got, &truth);
                }
                if *label == "none" {
                    base_else = m[4];
                } else if m[4] > base_else + 0.3 {
                    worse.push(format!("{} {step:.1} mvfg/{label}: else {:.2} vs {:.2}", kind.name(), m[4], base_else));
                }
            }
        }
    }
    assert!(worse.is_empty(), "mends worsened else by > 0.3:\n{}", worse.join("\n"));
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "{}", complaints.join(" | "));
}

/// Tests `XIAOHU_NATIVE_MVFG_NO_CLEAR` (`F_NO_LVL0_CLEAR`) across 4+ consecutive frames with moving holes in one context (16 and 6 passes, 2x and 3x),
/// on the three truth scenes, and with level 0 poisoned with rubbish so old `.dxil` files cannot pass vacuously.
#[test]
fn no_level_0_clear_matches_with_moving_holes_and_rubbish() {
    let Some(gpu) = Gpu::get() else { return };
    let run_seq = |size: [u32; 2], frames: &[[Vec<u32>; 3]], fine: bool, fewer: bool, mends: u32, each: usize, poison_at: Option<usize>| -> (Vec<Vec<u32>>, usize) {
        let texture = |format, flags| generate::texture(&gpu.device, &generate::plain(size, format, flags)).unwrap();
        let copies = Arc::new(Copies::for_tests(texture(DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_NONE), texture(DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE)));
        let picture = texture(FORMAT, D3D12_RESOURCE_FLAG_NONE);
        let into: Vec<_> = (0..each).map(|_| texture(FORMAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)).collect();
        let said = Said { render: size, vectors_size: size, planes: PLANES, fov: DEGREES.to_radians(), ..generate::tests::SAID_LARGE };
        let of = For { size, format: FORMAT, render: size };
        let programs = Arc::new(mvfg::Programs::for_tests(&gpu.device, fine, fewer, mends).unwrap());
        let context = mvfg::Context::for_tests(programs, of, mvfg::marks(&said)).unwrap();
        // Rubbish texel in R16G16B16A16_FLOAT: (500.0, -500.0, 0.001, 1.0) -> w=1.0 and tiny depth win if read without checking keys.
        let rubbish_texel: [u8; 8] = [0xd0, 0x5f, 0xd0, 0xdf, 0x18, 0x14, 0x00, 0x3c];
        let mut outs = Vec::new();
        let mut rubbish_kept = 0usize;
        for (n, [rgb, dep, mov]) in frames.iter().enumerate() {
            fill(&gpu, &copies.depth, DXGI_FORMAT_R32_FLOAT, size, dep);
            fill(&gpu, &copies.vectors, DXGI_FORMAT_R16G16_FLOAT, size, mov);
            fill(&gpu, &picture, FORMAT, size, rgb);
            if poison_at == Some(n) {
                let rubbish: Vec<u8> = std::iter::repeat_n(rubbish_texel, (size[0] * size[1]) as usize).flatten().collect();
                fill_bytes(&gpu, context.level0(), DXGI_FORMAT_R16G16B16A16_FLOAT, size, size[0] * 8, &rubbish);
            }
            let inputs = Inputs { copies: copies.clone(), said, view: None, consumed: Default::default() };
            // SAFETY: a list that has run before anything goes.
            gpu.run(|list| unsafe { context.record(list, &mvfg::Work { picture: &picture, into: &into, inputs: &inputs, reset: n == 0 }) }.unwrap());
            if n > 0 {
                for t in &into {
                    outs.push(words(&gpu, t, FORMAT, size));
                }
            }
            if poison_at == Some(n) && fewer {
                let bytes = u64::from(size[0] * size[1] * 8);
                let buf = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, bytes, D3D12_RESOURCE_FLAG_NONE);
                gpu.copy_rows(context.level0(), &buf, DXGI_FORMAT_R16G16B16A16_FLOAT, size, size[0] * 8, false);
                rubbish_kept = gpu.read_buffer(&buf, 0, bytes).chunks_exact(8).filter(|c| *c == rubbish_texel).count();
            }
        }
        (outs, rubbish_kept)
    };
    // 1. Moving holes across 4 consecutive frames in ONE context: 16 & 6 passes, 2x & 3x, plus plain form and band,dark,light.
    const SMALL: [u32; 2] = [640, 360];
    let xs = [-1.50f32, -0.85, -0.20, 0.45, 1.10];
    let moving: Vec<_> = (0..5)
        .map(|n| {
            let prev_x = if n == 0 { xs[0] } else { xs[n - 1] };
            Scene { kind: Kind::Day, at: [n as f32 * 0.8, (n as f32 - 1.0) * 0.8], passer_x: Some([xs[n], prev_x]) }.gives(SMALL)
        })
        .collect();
    let cases = [
        (true, false, 0, 1),
        (true, false, 0, 2),
        (true, true, 0, 1),
        (true, true, 0, 2),
        (false, true, 0, 2),
        (true, true, mvfg::mends("band,dark,light"), 2),
    ];
    for (fine, fewer, mends, each) in cases {
        let (off, _) = run_seq(SMALL, &moving, fine, fewer, mends, each, None);
        let (on, _) = run_seq(SMALL, &moving, fine, fewer, mends | NO_LVL0_CLEAR, each, None);
        assert!(off == on, "moving holes differ: fine={fine} fewer={fewer} mends={mends:#x} each={each}");
    }
    // 2. Rubbish poisoned into level 0 before frame 2: must match off in both 6-pass and 16-pass, and 6-pass must leave rubbish in hole texels.
    for fewer in [true, false] {
        let (off, _) = run_seq(SMALL, &moving, true, fewer, 0, 2, None);
        let (on, kept) = run_seq(SMALL, &moving, true, fewer, NO_LVL0_CLEAR, 2, Some(2));
        assert!(off == on, "rubbish leaked into output: fewer={fewer}");
        if fewer {
            assert!(kept > 0, "level 0 was cleared by PASS 0 (kept=0): rebuild mvfg*.dxil with H2-mvfg-no-clear.patch");
        }
    }
    // 3. The three truth scenes at 1280x720 with no_clear on vs off (16 and 6 passes).
    for kind in [Kind::Day, Kind::Shade, Kind::Night] {
        let frames: Vec<_> = (0..5).map(|n| Scene { kind, at: [n as f32 * 0.8, (n as f32 - 1.0) * 0.8], passer_x: None }.gives(SIZE)).collect();
        for fewer in [false, true] {
            let (off, _) = run_seq(SIZE, &frames, true, fewer, 0, 1, None);
            let (on, _) = run_seq(SIZE, &frames, true, fewer, NO_LVL0_CLEAR, 1, None);
            assert!(off == on, "truth scene {} differs with no_clear: fewer={fewer}", kind.name());
        }
    }
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "{}", complaints.join(" | "));
}
