//! A mesh pipeline is never left bound behind its own draws on an Intel card.
//!
//! Intel Arc cards (Alchemist / Battlemage) can hit `DXGI_ERROR_DEVICE_HUNG`
//! (`0x887A0006`) whenever a mesh pipeline stays bound on a command list while
//! copies, clears, dispatches, barriers, non-mesh draws, queries, or list close
//! are recorded after it.
//!
//! To prevent that, a list that currently has a mesh pipeline bound gets a
//! trivial plain vertex pipeline (the "rest" pipeline) bound before anything
//! else is recorded into it and before it closes (`HostList::leave_mesh`). A
//! run of mesh dispatches with only state changes between them keeps its single
//! bind.
//!
//! Switch: `XIAOHU_INTEL_MESH_REST` (aliases `VICTORY_INTEL_MESH_REST`,
//! `VICTORY_MESH_REST`):
//! - `off`: disabled (never binds the rest pipeline)
//! - `bind`: binds the rest pipeline and its empty root signature
//! - `draw`: binds the rest pipeline and draws one clipped-away point, for a
//!   driver that only commits a pipeline state change on a draw
//!
//! Default: `draw` on Intel adapters (`VendorId == 0x8086` or
//! `XIAOHU_TEST_VENDOR=intel`), `off` on every other card.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{D3D_PRIMITIVE_TOPOLOGY_POINTLIST, ID3DBlob};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::s;

/// What [`record`] does when leaving a bound mesh pipeline.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    Off,
    Bind,
    Draw,
}

impl Mode {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Bind => "bind",
            Mode::Draw => "draw",
        }
    }
}

/// Kind of pipeline currently bound on a host command list.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum BoundPipeline {
    None,
    Vertex,
    Compute,
    Mesh,
    Rest,
}

/// Kind of command about to be recorded onto a host command list.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RecordOp {
    /// State-only command (viewports, scissors, targets, topology, roots, heaps, VB/IB, set_pipeline).
    SetState,
    /// Mesh dispatch or indirect mesh execution with no pre-pass compute work.
    MeshWork,
    /// Non-mesh graphics draw (vertex/pixel pipeline).
    VertexDraw,
    /// Compute dispatch (title or internal clamp/sanitize/ambient/RT/sharpen/upscaler pass).
    ComputeDispatch,
    /// Copy, resolve, or immediate buffer write.
    CopyOrResolve,
    /// Render target, depth-stencil, or unordered access clear.
    Clear,
    /// Resource barrier or enhanced barrier.
    Barrier,
    /// Query begin/end/resolve command.
    Query,
    /// Closing the command list.
    Close,
}

/// Pure decision: whether the rest pipeline must be bound before recording `op`
/// when `bound` is currently on the command list under `mode`.
pub(crate) fn needs_rest(mode: Mode, bound: BoundPipeline, op: RecordOp) -> bool {
    if mode == Mode::Off || bound != BoundPipeline::Mesh {
        return false;
    }
    !matches!(op, RecordOp::SetState | RecordOp::MeshWork)
}

/// Parses a single `XIAOHU_INTEL_MESH_REST` value (`off`, `bind`, `draw`, or
/// boolean/numeric equivalents). Returns `None` for empty or unrecognized values.
fn parse_mode_token(raw: &str) -> Option<Mode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" => None,
        "off" | "0" | "false" | "no" => Some(Mode::Off),
        "bind" | "1" | "on" | "true" | "yes" => Some(Mode::Bind),
        "draw" | "2" => Some(Mode::Draw),
        _ => None,
    }
}

/// Pure parser for `XIAOHU_INTEL_MESH_REST` and its aliases
/// (`VICTORY_INTEL_MESH_REST`, `VICTORY_MESH_REST`), returning `(mode, why)`.
pub(crate) fn parse_mode_with_reason(
    xiaohu: Option<&str>,
    victory_intel: Option<&str>,
    victory_legacy: Option<&str>,
    is_intel: bool,
    test_vendor: bool,
) -> (Mode, &'static str) {
    if let Some(m) = xiaohu.and_then(parse_mode_token) {
        return (m, "XIAOHU_INTEL_MESH_REST");
    }
    if let Some(m) = victory_intel.and_then(parse_mode_token) {
        return (m, "VICTORY_INTEL_MESH_REST");
    }
    if let Some(m) = victory_legacy.and_then(parse_mode_token) {
        return (m, "VICTORY_MESH_REST");
    }
    if is_intel {
        let why = if test_vendor {
            "default (XIAOHU_TEST_VENDOR=intel)"
        } else {
            "default (Intel)"
        };
        // `draw` is the form a tester's Arc A750 ran with for 15 minutes where it hung at two;
        // `bind` alone is not confirmed on a card yet, so it is the choice to try, not the default.
        (Mode::Draw, why)
    } else {
        (Mode::Off, "default (non-Intel)")
    }
}

fn resolved() -> (Mode, &'static str) {
    static MODE: OnceLock<(Mode, &'static str)> = OnceLock::new();
    *MODE.get_or_init(|| {
        let xiaohu = std::env::var("XIAOHU_INTEL_MESH_REST").ok();
        let victory_intel = std::env::var("VICTORY_INTEL_MESH_REST").ok();
        let victory_legacy = std::env::var("VICTORY_MESH_REST").ok();
        let test_vendor = crate::intelgen::test_vendor_intel();
        let is_intel = crate::intelgen::is_intel_host();
        parse_mode_with_reason(
            xiaohu.as_deref(),
            victory_intel.as_deref(),
            victory_legacy.as_deref(),
            is_intel,
            test_vendor,
        )
    })
}

/// Active [`Mode`], read once from `XIAOHU_INTEL_MESH_REST` (or aliases) or
/// defaulted from the adapter vendor.
pub(crate) fn mode() -> Mode {
    resolved().0
}

/// Logs the startup line naming the effective mode and why it was chosen.
pub(crate) fn log_startup() {
    let (mode, why) = resolved();
    tracing::info!(
        mode = mode.label(),
        why,
        "mesh rest: mode={} ({why}; XIAOHU_INTEL_MESH_REST=off|bind|draw)",
        mode.label()
    );
}

/// Since the last periodic frame line: mesh pipelines bound on host lists
/// (including rebinds after a rest), rest pipelines bound in their place, and
/// rest draws ([`line`]).
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Notes that a mesh pipeline was bound on a host list.
pub(crate) fn note_mesh_bind() {
    COUNTS[0].fetch_add(1, Ordering::Relaxed);
}

/// Periodic log line after the frame-rate line: mesh pipeline binds, rest
/// pipeline binds, and rest draws per frame.
pub(crate) fn line(frames: f64) {
    let [mesh, rests, draws] = [0, 1, 2].map(|i| COUNTS[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if mesh + rests > 0.0 {
        tracing::info!(
            "mesh pipelines per frame (XIAOHU_INTEL_MESH_REST={}): {mesh:.1} bound, {rests:.1} rest pipelines bound in their place before other work ({draws:.1} with a draw)",
            mode().label()
        );
    }
}

/// A vertex shader alone, with an empty root signature; its one point is
/// outside the clip volume so zero pixels are rasterized.
const SOURCE: &str = r#"
[RootSignature("")]
float4 vs(uint id : SV_VertexID) : SV_Position { return float4(2, 2, 2, 1); }
"#;

/// The rest pipeline and its empty root signature.
pub(crate) struct Rest {
    pub(crate) root: ID3D12RootSignature,
    pub(crate) pso: ID3D12PipelineState,
}
// SAFETY: D3D12 COM objects are free-threaded.
unsafe impl Send for Rest {}
// SAFETY: as above.
unsafe impl Sync for Rest {}

/// The rest pipeline, created on first use; `None` if it cannot be created
/// (logged once).
pub(crate) fn rest() -> Option<&'static Rest> {
    static REST: OnceLock<Option<Rest>> = OnceLock::new();
    REST.get_or_init(|| {
        let made = crate::host::host()
            .ok_or_else(windows::core::Error::empty)
            .and_then(|h| make(&h.device));
        match made {
            Ok(rest) => Some(rest),
            Err(e) => {
                tracing::warn!(error = %e, "no rest pipeline: mesh pipelines stay bound");
                None
            }
        }
    })
    .as_ref()
}

fn compile_vs() -> windows::core::Result<ID3DBlob> {
    let mut code: Option<ID3DBlob> = None;
    // SAFETY: `SOURCE` and static entry/target strings live through the call.
    unsafe {
        D3DCompile(
            SOURCE.as_ptr().cast(),
            SOURCE.len(),
            s!("mesh_rest"),
            None,
            None,
            s!("vs"),
            s!("vs_5_1"),
            0,
            0,
            &mut code,
            None,
        )?;
    }
    code.ok_or_else(windows::core::Error::empty)
}

fn make(device: &ID3D12Device) -> windows::core::Result<Rest> {
    let vs = compile_vs()?;
    // SAFETY: `vs` owns the compiled DXBC bytecode and lives through both
    // root-signature creation and `CreateGraphicsPipelineState`; `root` lives
    // through `CreateGraphicsPipelineState`.
    unsafe {
        let bytes = std::slice::from_raw_parts(vs.GetBufferPointer().cast::<u8>(), vs.GetBufferSize());
        let root = crate::root_sig_fallback::create_root_signature_or_text(device, bytes, SOURCE)?;
        let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            VS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: vs.GetBufferPointer(),
                BytecodeLength: vs.GetBufferSize(),
            },
            SampleMask: u32::MAX,
            RasterizerState: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_NONE,
                DepthClipEnable: true.into(),
                ..Default::default()
            },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_POINT,
            NumRenderTargets: 0,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let _igc = crate::intelgen::igc_lock();
        let pso = device.CreateGraphicsPipelineState(&desc)?;
        crate::host::name(&pso, || "layer: mesh rest".to_owned());
        Ok(Rest { root, pso })
    }
}

/// Records the rest pipeline onto `list` (and with [`Mode::Draw`], draws one
/// clipped point). Mutates the list's graphics root signature and pipeline
/// state (and IA primitive topology in [`Mode::Draw`]); callers must invalidate
/// their cached state accordingly. Returns `false` if nothing was recorded.
pub(crate) fn record(list: &ID3D12GraphicsCommandList) -> bool {
    let mode = mode();
    if mode == Mode::Off {
        return false;
    }
    let Some(rest) = rest() else { return false };
    // SAFETY: an open direct command list and process-lifetime D3D12 objects.
    unsafe {
        list.SetGraphicsRootSignature(&rest.root);
        list.SetPipelineState(&rest.pso);
        if mode == Mode::Draw {
            list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_POINTLIST);
            list.DrawInstanced(1, 1, 0, 0);
        }
    }
    COUNTS[1].fetch_add(1, Ordering::Relaxed);
    if mode == Mode::Draw {
        COUNTS[2].fetch_add(1, Ordering::Relaxed);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_parsing_defaults_per_vendor_and_honors_aliases() {
        // Defaults when unset: draw on Intel, off on NVIDIA/AMD.
        assert_eq!(
            parse_mode_with_reason(None, None, None, false, false),
            (Mode::Off, "default (non-Intel)")
        );
        assert_eq!(
            parse_mode_with_reason(None, None, None, true, false),
            (Mode::Draw, "default (Intel)")
        );
        assert_eq!(
            parse_mode_with_reason(None, None, None, true, true),
            (Mode::Draw, "default (XIAOHU_TEST_VENDOR=intel)")
        );

        // Explicit overrides work on any vendor.
        for off in ["off", "0", "false", "no", " OFF "] {
            assert_eq!(
                parse_mode_with_reason(Some(off), None, None, true, false),
                (Mode::Off, "XIAOHU_INTEL_MESH_REST")
            );
            assert_eq!(
                parse_mode_with_reason(Some(off), None, None, false, false),
                (Mode::Off, "XIAOHU_INTEL_MESH_REST")
            );
        }
        for bind in ["bind", "1", "on", "true", "yes", " Bind "] {
            assert_eq!(
                parse_mode_with_reason(Some(bind), None, None, false, false),
                (Mode::Bind, "XIAOHU_INTEL_MESH_REST")
            );
        }
        for draw in ["draw", "2", " DRAW "] {
            assert_eq!(
                parse_mode_with_reason(Some(draw), None, None, false, false),
                (Mode::Draw, "XIAOHU_INTEL_MESH_REST")
            );
            assert_eq!(
                parse_mode_with_reason(Some(draw), None, None, true, false),
                (Mode::Draw, "XIAOHU_INTEL_MESH_REST")
            );
        }

        // Alias precedence: XIAOHU_INTEL_MESH_REST > VICTORY_INTEL_MESH_REST > VICTORY_MESH_REST.
        assert_eq!(
            parse_mode_with_reason(None, Some("draw"), Some("off"), false, false),
            (Mode::Draw, "VICTORY_INTEL_MESH_REST")
        );
        assert_eq!(
            parse_mode_with_reason(None, None, Some("draw"), false, false),
            (Mode::Draw, "VICTORY_MESH_REST")
        );
        assert_eq!(
            parse_mode_with_reason(Some("bind"), Some("draw"), Some("off"), false, false),
            (Mode::Bind, "XIAOHU_INTEL_MESH_REST")
        );

        // Blank or unrecognized values fall through to the next alias / vendor default.
        assert_eq!(
            parse_mode_with_reason(Some("  "), Some("draw"), None, false, false),
            (Mode::Draw, "VICTORY_INTEL_MESH_REST")
        );
        assert_eq!(
            parse_mode_with_reason(Some("bogus"), None, None, true, false),
            (Mode::Draw, "default (Intel)")
        );
        assert_eq!(
            parse_mode_with_reason(Some("bogus"), None, None, false, false),
            (Mode::Off, "default (non-Intel)")
        );
    }

    #[test]
    fn rest_decision_only_triggers_after_mesh_before_non_mesh_work() {
        let all_ops = [
            RecordOp::SetState,
            RecordOp::MeshWork,
            RecordOp::VertexDraw,
            RecordOp::ComputeDispatch,
            RecordOp::CopyOrResolve,
            RecordOp::Clear,
            RecordOp::Barrier,
            RecordOp::Query,
            RecordOp::Close,
        ];
        let all_bound = [
            BoundPipeline::None,
            BoundPipeline::Vertex,
            BoundPipeline::Compute,
            BoundPipeline::Mesh,
            BoundPipeline::Rest,
        ];

        // Mode::Off never triggers a rest.
        for bound in all_bound {
            for op in all_ops {
                assert!(!needs_rest(Mode::Off, bound, op));
            }
        }

        // Mode::Bind and Mode::Draw behave identically for the decision.
        for mode in [Mode::Bind, Mode::Draw] {
            for bound in [
                BoundPipeline::None,
                BoundPipeline::Vertex,
                BoundPipeline::Compute,
                BoundPipeline::Rest,
            ] {
                for op in all_ops {
                    assert!(!needs_rest(mode, bound, op), "{mode:?} {bound:?} {op:?}");
                }
            }
            // When a mesh pipeline is bound, state-only calls and further mesh
            // dispatches do NOT trigger a rest.
            assert!(!needs_rest(mode, BoundPipeline::Mesh, RecordOp::SetState));
            assert!(!needs_rest(mode, BoundPipeline::Mesh, RecordOp::MeshWork));

            // Every other recording operation MUST trigger a rest.
            for op in [
                RecordOp::VertexDraw,
                RecordOp::ComputeDispatch,
                RecordOp::CopyOrResolve,
                RecordOp::Clear,
                RecordOp::Barrier,
                RecordOp::Query,
                RecordOp::Close,
            ] {
                assert!(needs_rest(mode, BoundPipeline::Mesh, op), "{mode:?} {op:?}");
            }
        }
    }

    #[test]
    fn sequence_keeps_consecutive_mesh_dispatches_and_rests_before_other_work() {
        let ops = [
            RecordOp::MeshWork,        // binds mesh
            RecordOp::SetState,        // state only: stays mesh
            RecordOp::MeshWork,        // stays mesh (no rest)
            RecordOp::Barrier,         // rests -> Rest
            RecordOp::CopyOrResolve,   // already Rest -> no second rest
            RecordOp::MeshWork,        // binds mesh again
            RecordOp::VertexDraw,      // rests -> Rest, then binds Vertex
            RecordOp::ComputeDispatch, // Vertex -> no rest, binds Compute
            RecordOp::MeshWork,        // binds mesh again
            RecordOp::Close,           // rests -> Rest
        ];

        for mode in [Mode::Off, Mode::Bind, Mode::Draw] {
            let mut bound = BoundPipeline::None;
            let mut rests = 0u32;
            for op in ops {
                if needs_rest(mode, bound, op) {
                    bound = BoundPipeline::Rest;
                    rests += 1;
                }
                match op {
                    RecordOp::MeshWork => bound = BoundPipeline::Mesh,
                    RecordOp::VertexDraw => bound = BoundPipeline::Vertex,
                    RecordOp::ComputeDispatch => bound = BoundPipeline::Compute,
                    RecordOp::SetState
                    | RecordOp::CopyOrResolve
                    | RecordOp::Clear
                    | RecordOp::Barrier
                    | RecordOp::Query
                    | RecordOp::Close => {}
                }
            }
            let expected_rests = if mode == Mode::Off { 0 } else { 3 };
            assert_eq!(rests, expected_rests, "mode={mode:?}");
        }
    }

    #[test]
    fn rest_vertex_shader_compiles() {
        let blob = compile_vs().expect("rest vertex shader compiles via D3DCompile");
        // SAFETY: live ID3DBlob returned by D3DCompile.
        assert!(unsafe { blob.GetBufferSize() } > 0);
    }
}
