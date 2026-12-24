//! Verified startup hooks for local-light RT shadow unpack and product-mode
//! compositing (`XIAOHU_RT_SHADOW_PRODUCT=1`, default OFF) on Xbox Series
//! retail build 1.0.2.1 (`b99f876b74d4a77f...`).
//!
//! When `rt_local_shadows` is enabled (`g_CRtShadows_Enabled != 0`,
//! `g_CShadowMask_TracePairingEnabled == 0`):
//! - `CShadowMask_Denoise` leaves `g_CShadowMask_BankedFormat3ETargets[idx]`
//!   (`R8_UINT`) in its temporal-history layout: 6-bit `round(sqrt(shadow)*63)`
//!   in bits 0..5 and 2-bit penumbra class in bits 6..7.
//! - `CShadowMask_BindGlobalResources` binds that packed atlas directly to
//!   `t232` (which lighting pixel shaders read as linear `byte / 255`) and
//!   binds only the primary tile map `BankedFormat2ATargets[idx]` to `t231`,
//!   dropping the secondary (hair / non-BVH) shadow pass when enabled.
//!
//! With `XIAOHU_RT_SHADOW_PRODUCT=1`:
//! 1. An epilogue stub at `CShadowMask_Denoise` (`+0x142_bf50`) invokes our
//!    GPU callback after the frame's final denoise pass when RT local shadows
//!    are active and the scene is ready, recording the D3D12 product-mode
//!    composite (or unpack-only fallback) into `TraceResolveFormat3ETarget`
//!    and `DenoiseFormat2ATarget`.
//! 2. A bind stub at `CShadowMask_BindGlobalResources` (`+0x50d_09ad`) hands
//!    `t232` `TraceResolveFormat3ETarget` (and `t231` `DenoiseFormat2ATarget`
//!    when composited) strictly when our pass recorded on the current frame;
//!    otherwise it executes the title's exact stock selection.
//!
//! All seven signature sites are verified against the mapped image before a
//! single byte is written. When the switch is off (default), this module is
//! never called and zero bytes of the title image are touched.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};

/// Retail build 1.0.2.1 BLAKE3 digest.
pub const BUILD_1021_BLAKE3: &str =
    "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// Secondary (hair / non-BVH) shadow pass resources (`ID3D12Resource*` as `usize`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SecondaryTargets {
    /// Primary tile map `g_CShadowMask_BankedFormat2ATargets[idx]` (`R32_UINT`, read-only).
    pub primary_map: usize,
    /// Secondary tile map `g_CShadowMask_DenoiseFormat2ATarget` (`R32_UINT`, overwritten in place).
    pub secondary_map: usize,
    /// Secondary 8-bit linear shadow atlas `g_CShadowMask_RtResolveTarget` (`R8_UINT`, read-only).
    pub secondary_atlas: usize,
}

/// GPU work request handed to the `xiaohu-gpu` composite recorder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompositeRequest {
    /// Title `ID3D12GraphicsCommandList*` currently open in the gfx context.
    pub list: usize,
    /// Packed primary atlas `g_CShadowMask_BankedFormat3ETargets[idx]` (`R8_UINT`).
    pub packed_atlas: usize,
    /// Destination atlas `g_CShadowMask_TraceResolveFormat3ETarget` (`R8_UINT`).
    pub target_atlas: usize,
    /// Present when the secondary (hair / non-BVH) shadow layer is active.
    pub secondary: Option<SecondaryTargets>,
}

/// Result reported by the `xiaohu-gpu` recorder for the current frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompositeOutcome {
    /// Pass did not record (missing/unsupported targets or not active): keep stock binds.
    Skipped,
    /// Unpacked primary atlas written into `TraceResolveFormat3ETarget`; keep `t231` primary.
    Unpacked,
    /// Product-mode composite written into `TraceResolveFormat3ETarget` (`t232`) and
    /// `DenoiseFormat2ATarget` (`t231`).
    Composited,
}

/// Callback implemented by `xiaohu-gpu` to record the D3D12 compute pass.
pub type RecordCallback = fn(&CompositeRequest) -> CompositeOutcome;

/// Outcome of installing the verified startup hooks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallOutcome {
    Installed,
    UnsupportedBuild,
    Mismatch { site: &'static str, rva: usize },
    Failed { site: &'static str, error: String },
}

/// Checked byte signature in the mapped title image.
#[derive(Clone, Copy, Debug)]
pub struct CheckSite {
    pub name: &'static str,
    pub rva: usize,
    pub expect: &'static [u8],
}

// Verified title global RVAs for build 1.0.2.1.
const RVA_RT_SHADOWS_ENABLED: usize = 0x8d5_9c29;
const RVA_TRACE_PAIRING: usize = 0x6b5_3208;
const RVA_TARGET_INDEX: usize = 0x8d4_2238;
const RVA_BANKED_ATLAS: usize = 0x8d4_2090;
const RVA_TRACE_RESOLVE: usize = 0x8d4_1ff0;
const RVA_CRT_TLS_INDEX: usize = 0x6e0_8b2c;
const RVA_SECONDARY_PASS: usize = 0x8d7_aae0;
const RVA_BANKED_TILEMAP: usize = 0x8d4_20b0;
const RVA_DENOISE_TILEMAP: usize = 0x8d4_20d0;
const RVA_RT_RESOLVE: usize = 0x8d4_2080;
const CONTEXT_LIST_OFFSET: usize = 0x127c8;

/// Patch target 1: `CShadowMask_Denoise` 18-byte epilogue (`nop; add rsp,0x78; pop x8; ret`).
pub const EPILOGUE_PATCH_RVA: usize = 0x142_bf50;
pub const EPILOGUE_PATCH_LEN: usize = 18;
const EPILOGUE_BYTES: [u8; EPILOGUE_PATCH_LEN] = [
    0x90, 0x48, 0x83, 0xc4, 0x78, 0x5b, 0x5d, 0x5f, 0x5e, 0x41, 0x5c, 0x41, 0x5d, 0x41, 0x5e, 0x41,
    0x5f, 0xc3,
];

/// Patch target 2: `CShadowMask_BindGlobalResources` 17-byte `t232` selection and TLS load.
pub const BIND_PATCH_RVA: usize = 0x50d_09ad;
pub const BIND_PATCH_LEN: usize = 17;
const BIND_BYTES: [u8; BIND_PATCH_LEN] = [
    0x4c, 0x0f, 0x45, 0xc0, 0x8b, 0x05, 0x75, 0x81, 0xd3, 0x01, 0x4d, 0x8b, 0x30, 0x48, 0x8b, 0x04,
    0xc2,
];

const SITE_DENOISE_END: CheckSite = CheckSite {
    name: "CShadowMask_Denoise epilogue",
    rva: 0x142_bef3,
    expect: &[
        0x8b, 0x05, 0x3f, 0x63, 0x91, 0x07, 0x48, 0x8d, 0x0d, 0x90, 0x61, 0x91, 0x07, 0x48, 0x8d,
        0x04, 0xc1, 0xeb, 0x07, 0x48, 0x8d, 0x05, 0xe3, 0x60, 0x91, 0x07, 0x48, 0x8b, 0x00, 0x4c,
        0x8b, 0x40, 0x08, 0x41, 0x0f, 0xb7, 0x48, 0x12, 0xff, 0xc9, 0x66, 0x3b, 0x0d, 0x96, 0x7b,
        0x51, 0x09, 0x73, 0x2c, 0x0f, 0xb7, 0x48, 0x1c, 0x4c, 0x8d, 0x4c, 0x24, 0x30, 0x31, 0xd2,
        0x66, 0x41, 0x89, 0x49, 0x04, 0x48, 0x89, 0xf1, 0x8b, 0x40, 0x18, 0x41, 0x89, 0x01, 0xc6,
        0x86, 0xa4, 0x21, 0x01, 0x00, 0x01, 0x66, 0xc7, 0x44, 0x24, 0x20, 0x03, 0x01, 0xe8, 0xb0,
        0x0e, 0x99, 0x03, 0x90, 0x48, 0x83, 0xc4, 0x78, 0x5b, 0x5d, 0x5f, 0x5e, 0x41, 0x5c, 0x41,
        0x5d, 0x41, 0x5e, 0x41, 0x5f, 0xc3,
    ],
};

const SITE_BIND_PRIMARY: CheckSite = CheckSite {
    name: "CShadowMask_BindGlobalResources primary t232 pick",
    rva: 0x50d_096d,
    expect: &[
        0x8b, 0x05, 0xc5, 0x18, 0xc7, 0x03, 0x83, 0x3d, 0x26, 0x19, 0xc7, 0x03, 0x00, 0x89, 0xcb,
        0x48, 0x8d, 0x0d, 0x2d, 0x17, 0xc7, 0x03, 0x4c, 0x8d, 0x05, 0x96, 0x17, 0xc7, 0x03, 0x48,
        0x8d, 0x15, 0xff, 0x16, 0xc7, 0x03, 0x49, 0x8b, 0x3c, 0xc0, 0x4c, 0x8b, 0x3c, 0xc1, 0x48,
        0x8d, 0x04, 0xc2, 0x4c, 0x8d, 0x05, 0x4c, 0x16, 0xc7, 0x03, 0x65, 0x48, 0x8b, 0x14, 0x25,
        0x58, 0x00, 0x00, 0x00, 0x4c, 0x0f, 0x45, 0xc0, 0x8b, 0x05, 0x75, 0x81, 0xd3, 0x01, 0x4d,
        0x8b, 0x30, 0x48, 0x8b, 0x04, 0xc2,
    ],
};

const SITE_BIND_SECONDARY: CheckSite = CheckSite {
    name: "CShadowMask_BindGlobalResources secondary shadow bindings",
    rva: 0x50d_0b18,
    expect: &[
        0x80, 0x3d, 0x0a, 0x91, 0xc8, 0x03, 0x01, 0x75, 0x09, 0xf6, 0x05, 0xb8, 0x9f, 0xca, 0x03,
        0x01, 0x75, 0x69, 0x84, 0xdb, 0x75, 0x49, 0xe8, 0x2d, 0x01, 0x00, 0x00, 0x0f, 0xb7, 0x15,
        0xb8, 0x12, 0xc7, 0x03, 0x48, 0x85, 0xd2, 0x74, 0x38, 0x89, 0xd7, 0xc1, 0xef, 0x02, 0x48,
        0x39, 0x44, 0xfe, 0x40, 0x74, 0x2c, 0x48, 0x89, 0x44, 0xfe, 0x40, 0x89, 0xd0, 0xb9, 0x01,
        0x00, 0x00, 0x00, 0x45, 0x31, 0xc0, 0x24, 0x03, 0xc4, 0xe2, 0xf9, 0xf7, 0xc1, 0x48, 0x89,
        0xf1, 0x48, 0x09, 0x46, 0x20, 0xe8, 0x43, 0xd1, 0xcc, 0xff, 0x66, 0xc7, 0x84, 0x7e, 0x00,
        0x62, 0x00, 0x00, 0x00, 0x00, 0x48, 0x83, 0xc4, 0x28, 0x5b, 0x5f, 0x5e, 0x41, 0x5c, 0x41,
        0x5e, 0x41, 0x5f, 0xe9, 0xc7, 0x00, 0x00, 0x00, 0xe8, 0x06, 0xae, 0x50, 0x00, 0xe9, 0x38,
        0xfe, 0xff, 0xff, 0x0f, 0xb7, 0x15, 0x8c, 0x12, 0xc7, 0x03, 0x48, 0x85, 0xd2, 0x74, 0x47,
        0x48, 0x8b, 0x05, 0x2a, 0x15, 0xc7, 0x03, 0x89, 0xd7, 0xc1, 0xef, 0x02, 0x48, 0x8b, 0x40,
        0x08, 0x48, 0x8b, 0x40, 0x28, 0x48, 0x39, 0x44, 0xfe, 0x40, 0x74, 0x2c, 0x48, 0x89, 0x44,
        0xfe, 0x40, 0x89, 0xd0, 0xb9, 0x01, 0x00, 0x00, 0x00, 0x45, 0x31, 0xc0, 0x24, 0x03, 0xc4,
        0xe2, 0xf9, 0xf7, 0xc1, 0x48, 0x89, 0xf1, 0x48, 0x09, 0x46, 0x20, 0xe8, 0xd4, 0xd0, 0xcc,
        0xff, 0x66, 0xc7, 0x84, 0x7e, 0x00, 0x62, 0x00, 0x00, 0x00, 0x00, 0x0f, 0xb7, 0x15, 0x3b,
        0x12, 0xc7, 0x03, 0x48, 0x85, 0xd2, 0x0f, 0x84, 0x34, 0xff, 0xff, 0xff, 0x48, 0x8b, 0x05,
        0x83, 0x14, 0xc7, 0x03,
    ],
};

const SITE_ENABLED_WRITE: CheckSite = CheckSite {
    name: "g_CRtShadows_Enabled write",
    rva: 0x5b2_8134,
    expect: &[0x88, 0x0d, 0xef, 0x1a, 0x23, 0x03],
};

const SITE_PAIRING_READ: CheckSite = CheckSite {
    name: "g_CShadowMask_TracePairingEnabled read",
    rva: 0x142_b8d6,
    expect: &[0x0f, 0xb6, 0x05, 0x2b, 0x79, 0x72, 0x05],
};

const SITE_OPEN_LIST: CheckSite = CheckSite {
    name: "gfx context open list offset",
    rva: 0x003_2147,
    expect: &[
        0x48, 0x8b, 0xb9, 0xc8, 0x27, 0x01, 0x00, 0x48, 0x89, 0xd3, 0x48, 0x89, 0xce, 0x4c, 0x8d,
        0xb1, 0x80, 0x27, 0x01, 0x00, 0x48, 0x85, 0xff, 0x75, 0x0f, 0x4c, 0x89, 0xf1, 0xe8, 0xc8,
        0x62, 0x15, 0x00, 0x48, 0x8b, 0xbe, 0xc8, 0x27, 0x01, 0x00,
    ],
};

const SITE_SCENE_READY: CheckSite = CheckSite {
    name: "RtLocalShadows scene-ready check",
    rva: 0x049_be10,
    expect: &[
        0x48, 0x83, 0xec, 0x28, 0x48, 0x8b, 0x0d, 0x3d, 0x2c, 0x03, 0x08, 0x48, 0x85, 0xc9, 0x74,
        0x14, 0x31, 0xd2, 0xe8, 0x49, 0xc7, 0xb3, 0x04, 0x84, 0xc0, 0x74, 0x09, 0x48, 0x83, 0xc4,
        0x28, 0xe9, 0x8c, 0xfb, 0xa0, 0x04, 0x31, 0xc0, 0x48, 0x83, 0xc4, 0x28, 0xc3,
    ],
};

/// All seven verified signature sites checked before patching.
pub const VERIFY_SITES: [CheckSite; 7] = [
    SITE_DENOISE_END,
    SITE_BIND_PRIMARY,
    SITE_BIND_SECONDARY,
    SITE_ENABLED_WRITE,
    SITE_PAIRING_READ,
    SITE_OPEN_LIST,
    SITE_SCENE_READY,
];

/// The two byte spans modified when `XIAOHU_RT_SHADOW_PRODUCT=1` is installed.
pub const PATCH_SPANS: [(&str, usize, usize); 2] = [
    ("rt_local_shadows epilogue", EPILOGUE_PATCH_RVA, EPILOGUE_PATCH_LEN),
    ("rt_local_shadows bind", BIND_PATCH_RVA, BIND_PATCH_LEN),
];

static CALLBACK: OnceLock<RecordCallback> = OnceLock::new();
static IMAGE_BASE: AtomicUsize = AtomicUsize::new(0);
static UNPACKED_ACTIVE: AtomicU8 = AtomicU8::new(0);
static COMPOSITED_ACTIVE: AtomicU8 = AtomicU8::new(0);
static RENDER_FRAME: AtomicU64 = AtomicU64::new(0);
static ACTIVE_FRAME: AtomicU64 = AtomicU64::new(0);

/// Clears per-frame shadow composite active flags at the start of every render
/// frame (`frame_post_frame_token`), preventing stale frame-`N` targets from
/// being bound on frame `N+1` when `CShadowMask_Denoise` is skipped or exits
/// early.
pub fn on_render_frame_begin() {
    RENDER_FRAME.fetch_add(1, Ordering::AcqRel);
    UNPACKED_ACTIVE.store(0, Ordering::Release);
    COMPOSITED_ACTIVE.store(0, Ordering::Release);
}

fn publish_outcome(outcome: CompositeOutcome) {
    let frame = RENDER_FRAME.load(Ordering::Acquire);
    ACTIVE_FRAME.store(frame, Ordering::Release);
    UNPACKED_ACTIVE.store(u8::from(outcome != CompositeOutcome::Skipped), Ordering::Release);
    COMPOSITED_ACTIVE.store(u8::from(outcome == CompositeOutcome::Composited), Ordering::Release);
}

/// Builds a [`CompositeRequest`] from the title state read at the end of
/// `CShadowMask_Denoise`.
///
/// Both `layer == 0` (secondary pass disabled -> unpack-only fallback) and
/// `layer & 1 != 0` (secondary pass enabled -> product composite, falling back
/// to unpack-only if any secondary target is null) are admitted whenever
/// `scene_ready` is true.
fn build_composite_request(
    list: usize,
    index: usize,
    layer: u8,
    scene_ready: bool,
    packed_atlas: usize,
    target_atlas: usize,
    secondary_ptrs: Option<(usize, usize, usize)>,
) -> Option<CompositeRequest> {
    if list == 0 || index >= 2 || !scene_ready || packed_atlas == 0 || target_atlas == 0 {
        return None;
    }
    let secondary = (layer & 1 != 0)
        .then_some(secondary_ptrs)
        .flatten()
        .filter(|&(p, s, a)| p != 0 && s != 0 && a != 0)
        .map(|(primary_map, secondary_map, secondary_atlas)| SecondaryTargets {
            primary_map,
            secondary_map,
            secondary_atlas,
        });
    Some(CompositeRequest {
        list,
        packed_atlas,
        target_atlas,
        secondary,
    })
}

/// Reads `ID3D12Resource*` out of a title `grcRenderTarget*` (`+8 -> texture`, `+0x20 -> resource`).
///
/// # Safety
/// `target` must be null or a valid title `grcRenderTarget` pointer.
#[cfg(windows)]
unsafe fn render_target_resource(target: usize) -> usize {
    if target == 0 {
        return 0;
    }
    // SAFETY: caller guarantees `target` is a live title `grcRenderTarget*`.
    unsafe {
        let texture = *((target + 8) as *const usize);
        if texture == 0 {
            0
        } else {
            *((texture + 0x20) as *const usize)
        }
    }
}

/// Entry called by the epilogue stub after `CShadowMask_Denoise` finishes its
/// final pass of the frame with RT local shadows enabled.
#[cfg(windows)]
extern "win64" fn on_denoised(context: usize) {
    let base = IMAGE_BASE.load(Ordering::Acquire);
    let Some(&record) = CALLBACK.get() else {
        return;
    };
    if base == 0 || context == 0 {
        publish_outcome(CompositeOutcome::Skipped);
        return;
    }
    // SAFETY: `base` is the verified build 1.0.2.1 title image and `context` is
    // the active gfx command context (`rsi`) inside `CShadowMask_Denoise`.
    let outcome = unsafe {
        let list = *((context + CONTEXT_LIST_OFFSET) as *const usize);
        let index = *((base + RVA_TARGET_INDEX) as *const u32) as usize;
        let layer = *((base + RVA_SECONDARY_PASS) as *const u8);
        let scene_ready_fn: extern "win64" fn() -> u8 =
            std::mem::transmute(base + SITE_SCENE_READY.rva);
        let scene_ready = scene_ready_fn() != 0;
        let req = if list == 0 || index >= 2 || !scene_ready {
            None
        } else {
            let packed_atlas =
                render_target_resource(*((base + RVA_BANKED_ATLAS + index * 8) as *const usize));
            let target_atlas =
                render_target_resource(*((base + RVA_TRACE_RESOLVE) as *const usize));
            let secondary_ptrs = (layer & 1 != 0).then(|| {
                (
                    render_target_resource(
                        *((base + RVA_BANKED_TILEMAP + index * 8) as *const usize),
                    ),
                    render_target_resource(*((base + RVA_DENOISE_TILEMAP) as *const usize)),
                    render_target_resource(*((base + RVA_RT_RESOLVE) as *const usize)),
                )
            });
            build_composite_request(
                list,
                index,
                layer,
                scene_ready,
                packed_atlas,
                target_atlas,
                secondary_ptrs,
            )
        };
        match req {
            Some(ref r) => record(r),
            None => CompositeOutcome::Skipped,
        }
    };
    publish_outcome(outcome);
}

/// Emits `mov rax, imm64`.
fn emit_mov_rax_imm64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&[0x48, 0xb8]);
    out.extend_from_slice(&value.to_le_bytes());
}

/// Patches a short `rel8` branch displacement written as a 0 placeholder at `disp_at`.
fn patch_rel8(out: &mut [u8], disp_at: usize, target: usize) {
    let delta = target as isize - (disp_at + 1) as isize;
    assert!(
        i8::try_from(delta).is_ok(),
        "stub rel8 branch overflow: delta={delta} at {disp_at}->{target}"
    );
    out[disp_at] = (delta as i8) as u8;
}

/// Builds the x86-64 epilogue trampoline for `CShadowMask_Denoise` (`+0x142_bf50`).
///
/// Preserves `rax` and Win64 stack alignment (`rsp % 16 == 0` before `call`),
/// runs `hook_fn(rsi)` only on the frame's final pass when RT local shadows are
/// active and unpaired, and finishes with the original 17-byte epilogue.
pub fn build_epilogue_stub(
    secondary_pass_addr: u64,
    rt_enabled_addr: u64,
    trace_pairing_addr: u64,
    hook_fn_addr: u64,
) -> Vec<u8> {
    let mut code = Vec::with_capacity(96);
    let mut jumps_to_restore = Vec::with_capacity(3);

    // push rax
    code.push(0x50);
    // mov rax, secondary_pass_addr; movzx eax, byte ptr [rax]; and eax, 1; cmp al, bpl; jne restore
    emit_mov_rax_imm64(&mut code, secondary_pass_addr);
    code.extend_from_slice(&[0x0f, 0xb6, 0x00, 0x83, 0xe0, 0x01, 0x40, 0x38, 0xe8, 0x75, 0x00]);
    jumps_to_restore.push(code.len() - 1);

    // mov rax, rt_enabled_addr; cmp byte ptr [rax], 0; je restore
    emit_mov_rax_imm64(&mut code, rt_enabled_addr);
    code.extend_from_slice(&[0x80, 0x38, 0x00, 0x74, 0x00]);
    jumps_to_restore.push(code.len() - 1);

    // mov rax, trace_pairing_addr; cmp byte ptr [rax], 0; jne restore
    emit_mov_rax_imm64(&mut code, trace_pairing_addr);
    code.extend_from_slice(&[0x80, 0x38, 0x00, 0x75, 0x00]);
    jumps_to_restore.push(code.len() - 1);

    // mov rcx, rsi; mov rax, hook_fn_addr; sub rsp, 0x28; call rax; add rsp, 0x28
    code.extend_from_slice(&[0x48, 0x89, 0xf1]);
    emit_mov_rax_imm64(&mut code, hook_fn_addr);
    code.extend_from_slice(&[0x48, 0x83, 0xec, 0x28, 0xff, 0xd0, 0x48, 0x83, 0xc4, 0x28]);

    let restore = code.len();
    for disp_at in jumps_to_restore {
        patch_rel8(&mut code, disp_at, restore);
    }

    // pop rax + original epilogue (`add rsp, 0x78; pop rbx..r15; ret`)
    code.push(0x58);
    code.extend_from_slice(&EPILOGUE_BYTES[1..]);
    code
}

/// Builds the x86-64 bind trampoline for `CShadowMask_BindGlobalResources` (`+0x50d_09ad`).
///
/// Executes the title's original `cmovne r8, rax` first, then redirects `r8` (`t232`)
/// to `&TraceResolveFormat3ETarget` when our pass recorded on the current frame and
/// redirects `r15` (`t231`) to `DenoiseFormat2ATarget` when composited, before
/// executing the original TLS + resource loads and returning.
#[allow(clippy::too_many_arguments)]
pub fn build_bind_stub(
    rt_enabled_addr: u64,
    trace_pairing_addr: u64,
    unpacked_flag_addr: u64,
    composited_flag_addr: u64,
    denoise_tilemap_addr: u64,
    crt_tls_index_addr: u64,
) -> Vec<u8> {
    let mut code = Vec::with_capacity(144);
    let mut jumps_to_tail = Vec::with_capacity(5);

    // mov r14, r8 (save &TraceResolve without touching flags); cmovne r8, rax
    code.extend_from_slice(&[0x4d, 0x89, 0xc6, 0x4c, 0x0f, 0x45, 0xc0]);

    // Gate 1: RT local shadows enabled != 0
    emit_mov_rax_imm64(&mut code, rt_enabled_addr);
    code.extend_from_slice(&[0x80, 0x38, 0x00, 0x74, 0x00]);
    jumps_to_tail.push(code.len() - 1);

    // Gate 2: trace pairing == 0
    emit_mov_rax_imm64(&mut code, trace_pairing_addr);
    code.extend_from_slice(&[0x80, 0x38, 0x00, 0x75, 0x00]);
    jumps_to_tail.push(code.len() - 1);

    // Gate 3: our pass recorded on this frame (`UNPACKED_ACTIVE != 0`)
    emit_mov_rax_imm64(&mut code, unpacked_flag_addr);
    code.extend_from_slice(&[0x80, 0x38, 0x00, 0x74, 0x00]);
    jumps_to_tail.push(code.len() - 1);

    // Gate 4: TraceResolve pointer is non-null (`mov rax, [r14]; test rax, rax; je tail`)
    code.extend_from_slice(&[0x49, 0x8b, 0x06, 0x48, 0x85, 0xc0, 0x74, 0x00]);
    jumps_to_tail.push(code.len() - 1);

    // Redirect t232 to &TraceResolve (`mov r8, r14`)
    code.extend_from_slice(&[0x4d, 0x89, 0xf0]);

    // Gate 5: if composited (`COMPOSITED_ACTIVE != 0`), redirect t231 (`r15`) to DenoiseFormat2ATarget
    emit_mov_rax_imm64(&mut code, composited_flag_addr);
    code.extend_from_slice(&[0x80, 0x38, 0x00, 0x74, 0x00]);
    jumps_to_tail.push(code.len() - 1);

    // mov rax, denoise_tilemap_addr; mov rax, [rax]; test rax, rax; je +3; mov r15, rax
    emit_mov_rax_imm64(&mut code, denoise_tilemap_addr);
    code.extend_from_slice(&[0x48, 0x8b, 0x00, 0x48, 0x85, 0xc0, 0x74, 0x03, 0x49, 0x89, 0xc7]);

    let tail = code.len();
    for disp_at in jumps_to_tail {
        patch_rel8(&mut code, disp_at, tail);
    }

    // Original loads: mov rax, crt_tls_index_addr; mov eax, [rax]; mov r14, [r8]; mov rax, [rdx+rax*8]; ret
    emit_mov_rax_imm64(&mut code, crt_tls_index_addr);
    code.extend_from_slice(&[0x8b, 0x00, 0x4d, 0x8b, 0x30, 0x48, 0x8b, 0x04, 0xc2, 0xc3]);
    code
}

/// Verifies all seven signature sites against `image` without modifying a byte.
/// `image` is as the loader left it: the TLS array load inside the `t232` pick
/// is its call by then (`xiaohu_loader::title_code_matches`). The bytes
/// written over start behind that load.
pub fn verify_image(image: &[u8]) -> Result<(), (&'static str, usize)> {
    for site in VERIFY_SITES {
        let matched = site
            .rva
            .checked_add(site.expect.len())
            .and_then(|end| image.get(site.rva..end))
            .is_some_and(|found| xiaohu_loader::title_code_matches(found, site.expect));
        if !matched {
            return Err((site.name, site.rva));
        }
    }
    Ok(())
}

/// Verifies all signature sites against the mapped title image (`base..base + size`)
/// and installs the epilogue and bind trampolines for `XIAOHU_RT_SHADOW_PRODUCT=1`.
///
/// # Safety
/// `base..base + size` must be the mapped title PE image and no title thread may
/// be executing yet.
#[cfg(windows)]
pub unsafe fn install(
    blake3_hex: &str,
    base: usize,
    size: usize,
    callback: RecordCallback,
) -> InstallOutcome {
    if !blake3_hex.eq_ignore_ascii_case(BUILD_1021_BLAKE3) {
        return InstallOutcome::UnsupportedBuild;
    }
    // SAFETY: caller promises `base..base + size` is the readable mapped PE image.
    let image = unsafe { std::slice::from_raw_parts(base as *const u8, size) };
    if let Err((site, rva)) = verify_image(image) {
        return InstallOutcome::Mismatch { site, rva };
    }
    let _ = CALLBACK.set(callback);
    IMAGE_BASE.store(base, Ordering::Release);
    RENDER_FRAME.store(0, Ordering::Release);
    ACTIVE_FRAME.store(0, Ordering::Release);
    UNPACKED_ACTIVE.store(0, Ordering::Release);
    COMPOSITED_ACTIVE.store(0, Ordering::Release);

    let epilogue_stub = build_epilogue_stub(
        (base + RVA_SECONDARY_PASS) as u64,
        (base + RVA_RT_SHADOWS_ENABLED) as u64,
        (base + RVA_TRACE_PAIRING) as u64,
        on_denoised as *const () as usize as u64,
    );
    let bind_stub = build_bind_stub(
        (base + RVA_RT_SHADOWS_ENABLED) as u64,
        (base + RVA_TRACE_PAIRING) as u64,
        UNPACKED_ACTIVE.as_ptr() as usize as u64,
        COMPOSITED_ACTIVE.as_ptr() as usize as u64,
        (base + RVA_DENOISE_TILEMAP) as u64,
        (base + RVA_CRT_TLS_INDEX) as u64,
    );

    // SAFETY: verified instruction boundaries; no title threads running yet.
    if let Err(err) = unsafe {
        xiaohu_loader::call_stub_sized(
            base + EPILOGUE_PATCH_RVA,
            &EPILOGUE_BYTES,
            &epilogue_stub,
            true,
        )
    } {
        return InstallOutcome::Failed {
            site: "CShadowMask_Denoise epilogue",
            error: err.to_string(),
        };
    }

    // SAFETY: verified instruction boundaries; roll back epilogue patch on failure.
    if let Err(err) = unsafe {
        xiaohu_loader::call_stub_sized(base + BIND_PATCH_RVA, &BIND_BYTES, &bind_stub, false)
    } {
        let mut patched = [0u8; EPILOGUE_PATCH_LEN];
        // SAFETY: readable mapped code just patched above.
        unsafe {
            std::ptr::copy_nonoverlapping(
                (base + EPILOGUE_PATCH_RVA) as *const u8,
                patched.as_mut_ptr(),
                EPILOGUE_PATCH_LEN,
            );
            let _ = xiaohu_loader::patch(base + EPILOGUE_PATCH_RVA, &patched, &EPILOGUE_BYTES);
        }
        return InstallOutcome::Failed {
            site: "CShadowMask_BindGlobalResources pick",
            error: err.to_string(),
        };
    }

    InstallOutcome::Installed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rip_target(site: &CheckSite, insn_off: usize, disp_off: usize, insn_len: usize) -> usize {
        let raw = &site.expect[insn_off + disp_off..insn_off + disp_off + 4];
        let disp = i32::from_le_bytes(raw.try_into().unwrap()) as isize;
        ((site.rva + insn_off + insn_len) as isize + disp) as usize
    }

    #[test]
    fn checked_sites_resolve_exact_title_global_rvas() {
        assert_eq!(rip_target(&SITE_DENOISE_END, 0, 2, 6), RVA_TARGET_INDEX);
        assert_eq!(rip_target(&SITE_DENOISE_END, 6, 3, 7), RVA_BANKED_ATLAS);
        assert_eq!(rip_target(&SITE_DENOISE_END, 19, 3, 7), RVA_TRACE_RESOLVE);
        assert_eq!(rip_target(&SITE_BIND_PRIMARY, 15, 3, 7), RVA_BANKED_TILEMAP);
        assert_eq!(rip_target(&SITE_BIND_PRIMARY, 29, 3, 7), RVA_BANKED_ATLAS);
        assert_eq!(rip_target(&SITE_BIND_PRIMARY, 48, 3, 7), RVA_TRACE_RESOLVE);
        assert_eq!(rip_target(&SITE_BIND_PRIMARY, 68, 2, 6), RVA_CRT_TLS_INDEX);
        assert_eq!(rip_target(&SITE_ENABLED_WRITE, 0, 2, 6), RVA_RT_SHADOWS_ENABLED);
        assert_eq!(rip_target(&SITE_PAIRING_READ, 0, 3, 7), RVA_TRACE_PAIRING);
        assert_eq!(rip_target(&SITE_BIND_SECONDARY, 9, 2, 7), RVA_SECONDARY_PASS);
        assert_eq!(rip_target(&SITE_BIND_SECONDARY, 0x87, 3, 7), RVA_DENOISE_TILEMAP);
        assert_eq!(rip_target(&SITE_BIND_SECONDARY, 0xde, 3, 7), RVA_RT_RESOLVE);
    }

    #[test]
    fn patch_slices_match_checked_signatures_exactly() {
        let ep_off = EPILOGUE_PATCH_RVA - SITE_DENOISE_END.rva;
        assert_eq!(
            &SITE_DENOISE_END.expect[ep_off..ep_off + EPILOGUE_PATCH_LEN],
            &EPILOGUE_BYTES
        );
        let bind_off = BIND_PATCH_RVA - SITE_BIND_PRIMARY.rva;
        assert_eq!(
            &SITE_BIND_PRIMARY.expect[bind_off..bind_off + BIND_PATCH_LEN],
            &BIND_BYTES
        );
    }

    #[test]
    fn epilogue_stub_preserves_alignment_and_original_epilogue() {
        let stub = build_epilogue_stub(0x1111, 0x2222, 0x3333, 0x4444);
        assert!(stub.len() <= 256, "stub len {}", stub.len());
        assert_eq!(stub[0], 0x50, "starts with push rax");
        let tail_start = stub.len() - (EPILOGUE_PATCH_LEN - 1);
        assert_eq!(&stub[tail_start..], &EPILOGUE_BYTES[1..]);
        let restore = tail_start - 1;
        assert_eq!(stub[restore], 0x58, "pop rax precedes original epilogue");

        // Stack alignment: 1 push (8 B) + sub rsp, 0x28 (40 B) == 48 B == 3 * 16.
        assert_eq!((8 + 0x28) % 16, 0);
        let sub_pos = stub.windows(4).position(|w| w == [0x48, 0x83, 0xec, 0x28]).unwrap();
        let add_pos = stub.windows(4).position(|w| w == [0x48, 0x83, 0xc4, 0x28]).unwrap();
        assert!(sub_pos < add_pos);
        assert_eq!(add_pos + 4, restore);
    }

    #[test]
    fn bind_stub_runs_original_pick_and_tail_loads() {
        let stub = build_bind_stub(0x1111, 0x2222, 0x3333, 0x4444, 0x5555, 0x6666);
        assert!(stub.len() <= 256, "stub len {}", stub.len());
        assert_eq!(&stub[..7], &[0x4d, 0x89, 0xc6, 0x4c, 0x0f, 0x45, 0xc0]);
        assert_eq!(
            &stub[stub.len() - 10..],
            &[0x8b, 0x00, 0x4d, 0x8b, 0x30, 0x48, 0x8b, 0x04, 0xc2, 0xc3]
        );
        let tail = stub.len() - 20;
        assert_eq!(&stub[tail..tail + 2], &[0x48, 0xb8]);
        assert_eq!(u64::from_le_bytes(stub[tail + 2..tail + 10].try_into().unwrap()), 0x6666);
    }

    #[test]
    fn mismatching_image_fails_verification_and_writes_nothing() {
        let zeros = vec![0u8; 0x600_0000];
        let err = verify_image(&zeros).unwrap_err();
        assert_eq!(err.1, SITE_DENOISE_END.rva);
    }

    #[test]
    fn the_sites_match_the_title_as_the_loader_leaves_it() {
        let mut image = vec![0u8; 0x600_0000];
        for site in VERIFY_SITES {
            image[site.rva..site.rva + site.expect.len()].copy_from_slice(site.expect);
        }
        assert_eq!(verify_image(&image), Ok(()), "as in the file");
        assert_eq!(xiaohu_loader::rewrite_as_loaded(&mut image), 1, "the pick's TLS load");
        assert_eq!(verify_image(&image), Ok(()), "as in the game");
        // What is written over still stands as checked at the write.
        assert_eq!(image[BIND_PATCH_RVA..BIND_PATCH_RVA + BIND_PATCH_LEN], BIND_BYTES);
        assert_eq!(image[EPILOGUE_PATCH_RVA..EPILOGUE_PATCH_RVA + EPILOGUE_PATCH_LEN], EPILOGUE_BYTES);
        image[BIND_PATCH_RVA - 1] = 0x90;
        assert_eq!(verify_image(&image), Err((SITE_BIND_PRIMARY.name, SITE_BIND_PRIMARY.rva)));
    }

    #[test]
    fn patch_spans_are_disjoint_from_rr_and_sun_shadow_patches() {
        for &(name, rva, len) in &PATCH_SPANS {
            let end = rva + len;
            for rr in crate::KNOWN_BUILDS[0].rr_shadow_patches {
                let rr_end = rr.rva + rr.expect.len();
                assert!(
                    end <= rr.rva || rr_end <= rva,
                    "{name} ({rva:#x}..{end:#x}) overlaps RR patch {} ({:#x}..{rr_end:#x})",
                    rr.name,
                    rr.rva
                );
            }
            for sun in crate::sun_shadow::RATE_1_SITES
                .iter()
                .chain(crate::sun_shadow::RATE_2_SITES.iter())
            {
                let sun_end = sun.rva + sun.len();
                assert!(
                    end <= sun.rva || sun_end <= rva,
                    "{name} ({rva:#x}..{end:#x}) overlaps sun_shadow site ({:#x}..{sun_end:#x})",
                    sun.rva
                );
            }
        }
    }

    #[test]
    fn layer_zero_reaches_unpack_only_and_layer_one_selects_composite() {
        // layer == 0 (secondary pass disabled): must reach unpack-only, not skip.
        let unpack = build_composite_request(0x100, 0, 0, true, 0x200, 0x300, None)
            .expect("layer == 0 with ready scene must reach unpack-only");
        assert_eq!(unpack.list, 0x100);
        assert_eq!(unpack.packed_atlas, 0x200);
        assert_eq!(unpack.target_atlas, 0x300);
        assert_eq!(unpack.secondary, None);

        // layer == 1 with all secondary targets present: selects product composite.
        let comp = build_composite_request(
            0x100,
            1,
            1,
            true,
            0x200,
            0x300,
            Some((0x400, 0x500, 0x600)),
        )
        .expect("layer == 1 with valid secondary targets must composite");
        assert_eq!(
            comp.secondary,
            Some(SecondaryTargets {
                primary_map: 0x400,
                secondary_map: 0x500,
                secondary_atlas: 0x600,
            })
        );

        // layer == 1 with any null secondary target: falls back to unpack-only.
        let fallback = build_composite_request(
            0x100,
            1,
            1,
            true,
            0x200,
            0x300,
            Some((0x400, 0, 0x600)),
        )
        .expect("null secondary pointer should fall back to unpack-only");
        assert_eq!(fallback.secondary, None);

        // Scene not ready, null list/atlas, or bad target index: skipped.
        assert_eq!(build_composite_request(0x100, 0, 0, false, 0x200, 0x300, None), None);
        assert_eq!(build_composite_request(0, 0, 1, true, 0x200, 0x300, None), None);
        assert_eq!(build_composite_request(0x100, 2, 1, true, 0x200, 0x300, None), None);
        assert_eq!(build_composite_request(0x100, 0, 0, true, 0, 0x300, None), None);
        assert_eq!(build_composite_request(0x100, 0, 0, true, 0x200, 0, None), None);
    }

    #[test]
    fn frame_begin_clears_active_flags_preventing_cross_frame_staleness() {
        on_render_frame_begin();
        assert_eq!(UNPACKED_ACTIVE.load(Ordering::Acquire), 0);
        assert_eq!(COMPOSITED_ACTIVE.load(Ordering::Acquire), 0);

        // Frame N composites: flags stay active for all binds in frame N.
        publish_outcome(CompositeOutcome::Composited);
        assert_eq!(UNPACKED_ACTIVE.load(Ordering::Acquire), 1);
        assert_eq!(COMPOSITED_ACTIVE.load(Ordering::Acquire), 1);
        let frame_n = RENDER_FRAME.load(Ordering::Acquire);
        assert_eq!(ACTIVE_FRAME.load(Ordering::Acquire), frame_n);

        // Frame N+1 starts and denoise is skipped: flags must already be 0.
        on_render_frame_begin();
        assert_eq!(UNPACKED_ACTIVE.load(Ordering::Acquire), 0);
        assert_eq!(COMPOSITED_ACTIVE.load(Ordering::Acquire), 0);
        assert_eq!(RENDER_FRAME.load(Ordering::Acquire), frame_n + 1);

        // Frame N+2 runs unpack-only: only UNPACKED_ACTIVE is 1.
        on_render_frame_begin();
        publish_outcome(CompositeOutcome::Unpacked);
        assert_eq!(UNPACKED_ACTIVE.load(Ordering::Acquire), 1);
        assert_eq!(COMPOSITED_ACTIVE.load(Ordering::Acquire), 0);

        // Clean up global flags for any subsequent tests.
        on_render_frame_begin();
    }
}
