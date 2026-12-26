//! Steadies the ray-traced indirect light where the title has no history of it: the ground a person or a car has just
//! left, and the moving thing itself (`XIAOHU_GI_FRESH`, off by default; the menu's "Steadier shadows on moving things").
//!
//! Licensed under GPL-3.0-or-later.
//!
//! With ray tracing on, every pixel's indirect light is darkened by an occlusion the title works out on the screen
//! (`CS_ScreenSpaceBentConesCheckerboard`, `117143a278e9a631`): two slices with four depths each, turned at random for
//! every pixel and frame, for one pixel in two. The final gather takes a mean of five pixels of it and leaves the rest
//! of the cleaning to the temporal resolve (`CS_ScreenProbes_TemporalResolve`, `34fb51b8a0312e82`), which blends up to
//! some fifteen frames and has no filter over the picture at all. Where it drops the history (a pixel that was hidden a
//! frame ago, a person's body while it turns, a place whose occlusion changes) the one raw frame goes through to the
//! picture. In the bench's dumps of a person moving beside a car (17 Dec 2026) that is every pixel in the wake and most
//! of the body, with a grain of about a fifth of the occlusion's value, darkest right beside the mover: the "after
//! shadow". The title's own temporal anti-aliasing blurs it; DLSS keeps it as detail. `crate::gi_fill` does not reach
//! it: it takes out pixels that are empty or far off their neighbours, not grain of a fifth.
//!
//! Here, behind that resolve, every pixel with few frames gathered takes the weighted mean of the 9 x 9 pixels around it
//! (25 of them) that lie on the same surface (depth along the surface's slope), face the same way (normal) and are of
//! the same kind. The resolve reads the diffuse result as its history in the next frame, so what it gathers starts from
//! the mean and not from the grain. Pixels with a longer history are left bit for bit as they are, and cost one read.
//!
//! Only the resolve above is followed, the one all the bench's recordings hold. With another one, or images of another
//! kind, nothing is recorded.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_R8_TYPELESS, DXGI_FORMAT_R8_UINT, DXGI_FORMAT_R8G8B8A8_TYPELESS, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_FORMAT_R16_FLOAT, DXGI_FORMAT_R16_TYPELESS,
};
use windows::core::s;

use crate::gi_fill::Pass;
use crate::host::{HostList, host};

/// The resolve's packed diffuse light: table 1, dword 184 (a UAV).
pub(crate) const DIFFUSE: (u8, u32) = (1, 184);
/// Its light of the probes for rough surfaces, `R11G11B10_FLOAT`: table 1, dword 192 (a UAV). Written at those pixels
/// alone, and its contents are given up before every use: [`FAR`] tells which pixels hold light.
pub(crate) const GLOW: (u8, u32) = (1, 192);
/// The frames it has gathered and the kind of surface, `R8_UINT`: table 1, dword 136 (a UAV).
pub(crate) const SEEN: (u8, u32) = (1, 136);
/// How far each pixel is, `R16_FLOAT`, below zero where the resolve wrote [`GLOW`]: table 1, dword 128 (a UAV).
pub(crate) const FAR: (u8, u32) = (1, 128);
/// The surface's normal and roughness as the resolve reads them: table 1, dword 16 (an SRV).
pub(crate) const SURFACE: (u8, u32) = (1, 16);

/// The temporal resolve this runs behind.
#[inline]
pub(crate) fn is_resolve(hash: &str) -> bool {
    hash == "34fb51b8a0312e82"
}

/// Not asked for in the game: the switch decides.
const AUTO: u8 = u8::MAX;
static MODE: AtomicU8 = AtomicU8::new(AUTO);

fn mode_from(raw: Option<&str>) -> u8 {
    match raw.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => 1,
        Some("2" | "strong") => 2,
        None | Some("") => u8::from(xiaohu_core::menu_defaults::GI_FRESH),
        _ => 0,
    }
}

/// The switch as the game was started with it.
fn switch() -> u8 {
    static ASKED: OnceLock<u8> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let raw = ["XIAOHU_GI_FRESH", "VICTORY_GI_FRESH"]
            .into_iter()
            .filter_map(|name| std::env::var(name).ok())
            .find(|v| !v.trim().is_empty());
        let mode = mode_from(raw.as_deref());
        tracing::info!(mode, "GI: light without a history steadied (XIAOHU_GI_FRESH: 0 off, 1 on, 2 for longer)");
        mode
    })
}

/// `0` off, `1` the first four frames, `2` the first eight.
fn mode() -> u8 {
    match MODE.load(Relaxed) {
        AUTO => switch(),
        asked => asked,
    }
}

/// The mode for the menu's "on": the one the switch asked for, if it asked for one.
fn on_mode(switch: u8) -> u8 {
    switch.max(1)
}

/// The menu's choice, from the title's next resolve on. Off costs nothing and leaves nothing behind: the title's own
/// history takes over. On makes the pass first, on a thread of its own, and starts once it is there.
pub fn ask_on(on: bool) {
    let mode = if on { on_mode(switch()) } else { 0 };
    if MODE.swap(mode, Relaxed) == mode {
        return;
    }
    tracing::info!(
        mode,
        ray_tracing = xiaohu_shader::emit::hw_rt(),
        "GI: light without a history: asked for by the settings (0 off, 1 on, 2 for longer; off without ray tracing)"
    );
    if let Some(host) = crate::host::host_if_initialized() {
        prewarm(&host.device);
    }
}

/// Diagnostics (`crate::frameplan`): `mode` from the next resolve on.
#[cfg(any(test, feature = "diagnostics"))]
pub(crate) fn ask(mode: u8) {
    MODE.store(mode.min(2), Relaxed);
}

/// Whether the pass runs. (Without ray tracing the title's images hold the layer's stand-ins.)
#[inline]
pub(crate) fn on() -> bool {
    mode() != 0 && xiaohu_shader::emit::hw_rt()
}

/// Up to how many gathered frames a pixel is steadied, for a [`mode`].
fn frames_of(mode: u8) -> u32 {
    if mode == 2 { 8 } else { 4 }
}

/// Whether `desc` is the image of gathered frames, for light of `light`'s size.
pub(crate) fn fits_seen(desc: &D3D12_RESOURCE_DESC, light: &D3D12_RESOURCE_DESC) -> bool {
    beside(desc, light) && matches!(desc.Format, DXGI_FORMAT_R8_UINT | DXGI_FORMAT_R8_TYPELESS)
}

/// Whether `desc` is the image of distances, for light of `light`'s size.
pub(crate) fn fits_far(desc: &D3D12_RESOURCE_DESC, light: &D3D12_RESOURCE_DESC) -> bool {
    beside(desc, light) && matches!(desc.Format, DXGI_FORMAT_R16_FLOAT | DXGI_FORMAT_R16_TYPELESS)
}

/// Whether `desc` is the image of normals, for light of `light`'s size.
pub(crate) fn fits_surface(desc: &D3D12_RESOURCE_DESC, light: &D3D12_RESOURCE_DESC) -> bool {
    beside(desc, light) && matches!(desc.Format, DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_TYPELESS)
}

fn beside(desc: &D3D12_RESOURCE_DESC, light: &D3D12_RESOURCE_DESC) -> bool {
    desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && (desc.Width, desc.Height) == (light.Width, light.Height)
        && desc.SampleDesc.Count == 1
}

/// The root signature's text; the tables in the order [`after`] sets them.
const RS: &str = "RootConstants(num32BitConstants=4, b0), DescriptorTable(UAV(u0)), DescriptorTable(UAV(u1)), \
                  DescriptorTable(UAV(u2)), DescriptorTable(UAV(u3)), DescriptorTable(SRV(t0)), DescriptorTable(SRV(t1))";

/// The title's packed light: as in `gi_fill_quick.hlsl` (a test holds the two together).
const PACKING: &str = r#"
float3 unpack(uint v) {
    float s = exp2(float(int(v >> 27) - 24));
    return float3(float(v & 511u), float((v >> 9) & 511u), float((v >> 18) & 511u)) * s;
}
uint pack(float3 c) {
    c = max(c, 0.0);
    float peak = max(c.r, max(c.g, c.b));
    if (peak <= 0.0) return 0u;
    int exponent = max(-16, int(floor(log2(peak)))) + 1;
    float scale = exp2(float(exponent - 9));
    uint3 m = uint3(floor(c / scale + 0.5));
    if (max(m.r, max(m.g, m.b)) > 511u) { exponent++; scale *= 2.0; m = uint3(floor(c / scale + 0.5)); }
    exponent = min(exponent, 16);
    m = min(m, 511u);
    return (uint(exponent + 15) << 27) | m.r | (m.g << 9) | (m.b << 18);
}
"#;

fn source() -> String {
    format!("#define RS \"{RS}\"\n{PACKING}{}", include_str!("gi_fresh.hlsl"))
}

static PASS: OnceLock<Option<Pass>> = OnceLock::new();

fn build(device: &ID3D12Device) -> Option<Pass> {
    crate::gi_fill::make_named(device, &source(), s!("steady"), "layer: GI without a history")
        .inspect_err(|error| tracing::warn!(%error, "GI: no pass to steady light without a history; it stays as it is"))
        .ok()
}

/// The pass, if it is made. If not, its making is started and this frame's light stays the title's: the thread that
/// records does not wait for a compiler while the game is played.
fn ready() -> Option<&'static Pass> {
    match PASS.get() {
        Some(made) => made.as_ref(),
        None => {
            prewarm(&host()?.device);
            None
        }
    }
}

/// Builds the pass on a thread of its own if it is on, once.
pub(crate) fn prewarm(device: &ID3D12Device) {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if !on() || STARTED.swap(true, Relaxed) {
        return;
    }
    let here = device;
    struct Device(ID3D12Device);
    // SAFETY: D3D12 devices are free-threaded.
    unsafe impl Send for Device {}
    let device = Device(device.clone());
    let spawned = std::thread::Builder::new().name("xiaohu-gi-fresh".into()).spawn(move || {
        let device = device;
        PASS.get_or_init(|| build(&device.0));
    });
    if let Err(error) = spawned {
        tracing::warn!(%error, "GI: the thread that builds a pass ahead did not start; it is built here");
        PASS.get_or_init(|| build(here));
    }
}

/// The images, in the heap the list has set.
pub(crate) struct Views {
    pub(crate) diffuse: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) glow: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) seen: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) far: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) depth: D3D12_GPU_DESCRIPTOR_HANDLE,
    pub(crate) surface: D3D12_GPU_DESCRIPTOR_HANDLE,
}

/// Records the pass over light of `desc`'s size. Replaces the list's compute root signature and pipeline; false if it
/// recorded nothing.
pub(crate) fn after(list: &HostList, desc: &D3D12_RESOURCE_DESC, views: &Views) -> bool {
    let mode = mode();
    if mode == 0 {
        return false;
    }
    let Some(pass) = ready() else {
        return false;
    };
    let (width, height, frames) = (desc.Width as u32, desc.Height, frames_of(mode));
    let words = [width, height, frames, 0u32];
    let tables = [views.diffuse, views.glow, views.seen, views.far, views.depth, views.surface];
    let l = &list.list;
    crate::cardzones::own(list, "layer: GI without a history");
    crate::barriers::uav_wait(list);
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_compute(list);
    // SAFETY: the title's resolve just wrote the first four and read the others; its heap remains set.
    unsafe {
        l.SetComputeRootSignature(&pass.root);
        l.SetComputeRoot32BitConstants(0, words.len() as u32, words.as_ptr().cast(), 0);
        for (at, table) in (1u32..).zip(tables) {
            l.SetComputeRootDescriptorTable(at, table);
        }
        l.SetPipelineState(&pass.pipeline);
        l.Dispatch(width.div_ceil(8), height.div_ceil(8), 1);
    }
    crate::barriers::uav_wait(list);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| tracing::info!(width, height, frames, "GI: light without a history steadied (first time)"));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R32_UINT, DXGI_SAMPLE_DESC};

    #[test]
    fn the_switch_is_off_unless_asked_for() {
        assert_eq!([None, Some(""), Some(" ")].map(mode_from), [u8::from(xiaohu_core::menu_defaults::GI_FRESH); 3]);
        assert_eq!([Some("0"), Some("off"), Some("7")].map(mode_from), [0; 3]);
        assert_eq!([Some("1"), Some(" ON "), Some("true")].map(mode_from), [1; 3]);
        assert_eq!([Some("2"), Some("strong")].map(mode_from), [2; 2]);
        assert!(frames_of(1) < frames_of(2) && frames_of(2) < 15, "a full history is never touched");
    }

    /// (The one test that asks: the mode is the process's.)
    #[test]
    fn it_changes_while_running_and_only_with_ray_tracing() {
        ask(2);
        assert_eq!(mode(), 2);
        assert_eq!(on(), xiaohu_shader::emit::hw_rt());
        ask(0);
        assert!(!on());
        // The menu's row: on is the switch's mode where it has one, and off is off.
        ask_on(true);
        assert_eq!(mode(), on_mode(switch()));
        ask_on(false);
        assert!(!on());
        assert_eq!([0, 1, 2].map(on_mode), [1, 1, 2]);
        MODE.store(AUTO, Relaxed);
    }

    #[test]
    fn it_follows_the_temporal_resolve_alone() {
        assert!(is_resolve("34fb51b8a0312e82"));
        for other in ["2dc364df5d3278b8", "940c2635dc1312f4", "ff6fdf23ce0b9048", "71883e40620a567a"] {
            assert!(!is_resolve(other), "{other}");
        }
    }

    #[test]
    fn the_text_compiles() {
        assert!(crate::host::compile(&source(), s!("steady"), s!("cs_5_1")).is_ok());
    }

    #[test]
    fn the_light_is_packed_as_the_fill_packs_it() {
        let plain = |text: &str| text.replace("\r\n", "\n");
        assert!(plain(include_str!("gi_fill_quick.hlsl")).contains(plain(PACKING).trim()));
    }

    #[test]
    fn images_of_another_size_or_kind_are_refused() {
        let image = |width: u64, format: DXGI_FORMAT| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width,
            Height: 624,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let light = image(1120, DXGI_FORMAT_R32_UINT);
        assert!(fits_seen(&image(1120, DXGI_FORMAT_R8_UINT), &light));
        assert!(!fits_seen(&image(560, DXGI_FORMAT_R8_UINT), &light));
        assert!(!fits_seen(&image(1120, DXGI_FORMAT_R8G8B8A8_UNORM), &light));
        assert!(fits_surface(&image(1120, DXGI_FORMAT_R8G8B8A8_UNORM), &light));
        assert!(!fits_surface(&image(1120, DXGI_FORMAT_R8_UINT), &light));
        assert!(fits_far(&image(1120, DXGI_FORMAT_R16_FLOAT), &light));
        assert!(!fits_far(&image(1120, DXGI_FORMAT_R32_UINT), &light));
    }

    /// On the software device: a wall whose left half has just been uncovered, a tile on it the title left out, and
    /// glow that was written in the upper half alone.
    #[test]
    fn new_pixels_take_their_surfaces_mean_and_no_other_changes() {
        use crate::ambient::tests::{WarpHarness, pack_rgb9e5, unpack_rgb9e5};
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R11G11B10_FLOAT, DXGI_FORMAT_R32_FLOAT};
        const W: usize = 64;
        const H: usize = 32;
        let every = |of: &dyn Fn(usize, usize) -> u32| -> Vec<u32> { (0..W * H).map(|at| of(at % W, at / W)).collect() };
        let left_out = |x: usize, y: usize| (8..16).contains(&x) && y < 16;
        let written = |x: usize, y: usize| y < 16 && !left_out(x, y);
        // The grain changes every two pixels, as the title's does: half and whole light, 0.75 in the mean.
        let grain = [pack_rgb9e5([0.5; 3]), pack_rgb9e5([1.0; 3])];
        let diffuse_in = every(&|x, y| if left_out(x, y) { 0 } else { grain[(x / 2 + y / 2) % 2] });
        // R11G11B10_FLOAT of 0.25, and of the 1024 that the memory held.
        let glow_in = every(&|x, y| {
            let exponent = if written(x, y) { 13u32 } else { 25 };
            (exponent << 6) | (exponent << 17) | (exponent << 27)
        });
        let seen_in: Vec<u8> = every(&|x, _| if x < 32 { 1 } else { 15 }).into_iter().map(|v| v as u8).collect();
        // Halves: 2 metres, below zero where there is glow; far off where the title left a tile out.
        let far_in: Vec<u16> = every(&|x, y| if left_out(x, y) { 0x7b53 } else if written(x, y) { 0xc000 } else { 0x4000 })
            .into_iter()
            .map(|v| v as u16)
            .collect();

        let mut warp = WarpHarness::new();
        let pass = crate::gi_fill::make_from(&warp.device, &source(), s!("steady")).expect("the pass");
        let (writes, reads) = (D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
        let made = |warp: &WarpHarness, format, written: bool| {
            let flags = if written { D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS } else { D3D12_RESOURCE_FLAG_NONE };
            warp.make_tex2d(W as u32, H as u32, format, flags, D3D12_RESOURCE_STATE_COPY_DEST)
        };
        let (diffuse, diffuse_desc) = made(&warp, DXGI_FORMAT_R32_UINT, true);
        let (glow, glow_desc) = made(&warp, DXGI_FORMAT_R11G11B10_FLOAT, true);
        let (seen, seen_desc) = made(&warp, DXGI_FORMAT_R8_UINT, true);
        let (far, far_desc) = made(&warp, DXGI_FORMAT_R16_FLOAT, true);
        let (depth, depth_desc) = made(&warp, DXGI_FORMAT_R32_FLOAT, false);
        let (surface, surface_desc) = made(&warp, DXGI_FORMAT_R8G8B8A8_UNORM, false);
        let from = D3D12_RESOURCE_STATE_COPY_DEST;
        warp.upload_tex(&diffuse, &diffuse_desc, &diffuse_in, from, writes);
        warp.upload_tex(&glow, &glow_desc, &glow_in, from, writes);
        warp.upload_tex(&seen, &seen_desc, &seen_in, from, writes);
        warp.upload_tex(&far, &far_desc, &far_in, from, writes);
        warp.upload_tex(&depth, &depth_desc, &[0.05f32; W * H], from, reads);
        // The normal towards the eye, twelve bits each of x and y; a roughness of a half.
        warp.upload_tex(&surface, &surface_desc, &[0x4080_0800u32; W * H], from, reads);
        warp.set_uav_2d(0, &diffuse, DXGI_FORMAT_R32_UINT);
        warp.set_uav_2d(1, &glow, DXGI_FORMAT_R11G11B10_FLOAT);
        warp.set_uav_2d(2, &seen, DXGI_FORMAT_R8_UINT);
        warp.set_uav_2d(3, &far, DXGI_FORMAT_R16_FLOAT);
        warp.set_srv_2d(4, &depth, DXGI_FORMAT_R32_FLOAT);
        warp.set_srv_2d(5, &surface, DXGI_FORMAT_R8G8B8A8_UNORM);
        let heap = warp.heap.clone();
        let tables = [0, 1, 2, 3, 4, 5].map(|slot| warp.gpu(slot));
        let words = [W as u32, H as u32, frames_of(1), 0];
        // SAFETY: an open list; the views, the heap and the pass outlive the wait at its end.
        warp.run_list(|list| unsafe {
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&pass.root);
            list.SetComputeRoot32BitConstants(0, 4, words.as_ptr().cast(), 0);
            for (at, table) in (1u32..).zip(tables) {
                list.SetComputeRootDescriptorTable(at, table);
            }
            list.SetPipelineState(&pass.pipeline);
            list.Dispatch(W.div_ceil(8) as u32, H.div_ceil(8) as u32, 1);
        });
        let light: Vec<u32> = warp.read_tex(&diffuse, &diffuse_desc, writes);
        let shine: Vec<u32> = warp.read_tex(&glow, &glow_desc, writes);
        for at in 0..W * H {
            let (x, y) = (at % W, at / W);
            if x >= 32 || left_out(x, y) {
                assert_eq!(light[at], diffuse_in[at], "light with a history, or none at all, at {x} {y}");
            } else {
                let level = unpack_rgb9e5(light[at])[0];
                assert!((0.6..0.9).contains(&level), "a new pixel's light at {x} {y}: {level}");
            }
            if x >= 32 || !written(x, y) {
                assert_eq!(shine[at], glow_in[at], "glow that is not a new pixel's at {x} {y}");
            } else {
                // (Red alone; a step of its eleven bits for the rounding.)
                let red = |v: u32| v & 0x7ff;
                assert!(red(shine[at]).abs_diff(red(glow_in[at])) <= 1, "glow at {x} {y}: {:#x}", shine[at]);
            }
        }
    }
}
