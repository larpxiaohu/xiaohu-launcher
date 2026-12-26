use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{E_ABORT, E_INVALIDARG, E_OUTOFMEMORY};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED;

use super::{Fallback, GraphicsState, oom_pause, oom_waits, retry_on_oom, with_rect_fallback};

/// A state with one input element per record: `[semantic_index, format,
/// input_slot, aligned_byte_offset, input_slot_class, instance_data_step_rate]`.
fn state_with(fields: &[[u32; 6]]) -> GraphicsState {
    let names: Vec<_> = fields
        .iter()
        .map(|f| std::ffi::CString::new(format!("SEM{}", f[0])).unwrap())
        .collect();
    let mut graphics = GraphicsState::default();
    graphics.set_input_layout(names, fields.iter().copied());
    graphics
}

const PER_VERTEX: u32 = 0;

#[test]
fn elements_keeps_the_offsets_of_valid_records() {
    // A 4-byte format at offset 16, then an appended 4-byte element: the
    // offsets the pre-fix code produced must be the ones it still produces.
    let graphics = state_with(&[
        [0, 41, 0, 16, PER_VERTEX, 0],
        [1, 41, 0, u32::MAX, PER_VERTEX, 0],
    ]);
    let elements = graphics.elements();
    assert_eq!(elements.len(), 2);
    assert_eq!(elements[0].offset, 16);
    assert_eq!(elements[1].offset, 20);
    assert_eq!(elements[0].slot, 0);
    assert_eq!(elements[1].slot, 0);
}

#[test]
fn elements_saturates_the_running_offset_near_u32_max() {
    // A record with AlignedByteOffset = u32::MAX - 1 and a 4-byte format,
    // then an appended element: pre-fix the running offset panicked in
    // debug and wrapped to 2 in release, so the appended element read
    // offset 2; it must now saturate at u32::MAX.
    let graphics = state_with(&[
        [0, 41, 0, u32::MAX - 1, PER_VERTEX, 0],
        [1, 41, 0, u32::MAX, PER_VERTEX, 0],
    ]);
    let elements = graphics.elements();
    assert_eq!(elements.len(), 2);
    assert_eq!(elements[0].offset, u32::MAX - 1);
    assert_eq!(elements[1].offset, u32::MAX);
}

/// What a creation does: made, refused by the host, or passed over
/// because its blob is on disk (`super::super::blobs::unless_on_disk`).
#[derive(Clone, Copy)]
enum Outcome {
    Made,
    Refused,
    OutOfMemory,
    DeviceRemoved,
    TwinLost,
    PassedOver,
}

/// Runs [`with_rect_fallback`] with creations that end as `outcomes`, in
/// order; returns how it ended, the stages asked for, and the retries.
fn run(gs: bool, outcomes: &[Outcome]) -> (Fallback<u32>, Vec<bool>, u32) {
    // Like `super::super::blobs::passed_over`: about the last creation.
    let passed = Cell::new(false);
    let asked = RefCell::new(Vec::new());
    let retries = Cell::new(0);
    let made = with_rect_fallback(
        gs,
        |with_gs| {
            let mut asked = asked.borrow_mut();
            let outcome = outcomes[asked.len()];
            asked.push(with_gs);
            passed.set(matches!(outcome, Outcome::PassedOver));
            match outcome {
                Outcome::Made => Ok(7),
                Outcome::Refused => Err(E_INVALIDARG.into()),
                Outcome::OutOfMemory => Err(E_OUTOFMEMORY.into()),
                Outcome::DeviceRemoved => Err(DXGI_ERROR_DEVICE_REMOVED.into()),
                Outcome::TwinLost => Err(super::super::blobs::TWIN_LOST.into()),
                Outcome::PassedOver => Err(E_ABORT.into()),
            }
        },
        || passed.get(),
        || retries.set(retries.get() + 1),
    );
    (made, asked.into_inner(), retries.get())
}

#[test]
fn the_fallback_without_the_geometry_stage_passed_over_is_not_refused() {
    // The geometry stage refused, the pipeline without it on disk: a warm
    // start, nothing for the host to refuse.
    let (made, asked, retries) = run(true, &[Outcome::Refused, Outcome::PassedOver]);
    assert!(matches!(made, Fallback::PassedOver), "{made:?}");
    assert_eq!(asked, [true, false]);
    assert_eq!(retries, 1);
}

#[test]
fn a_pipeline_passed_over_with_the_geometry_stage_is_not_tried_without_it() {
    let (made, asked, retries) = run(true, &[Outcome::PassedOver]);
    assert!(matches!(made, Fallback::PassedOver), "{made:?}");
    assert_eq!(asked, [true]);
    assert_eq!(retries, 0);
}

#[test]
fn a_geometry_stage_the_host_refuses_falls_back_without_it() {
    let (made, asked, retries) = run(true, &[Outcome::Refused, Outcome::Made]);
    assert!(matches!(made, Fallback::Made(7, false)), "{made:?}");
    assert_eq!(asked, [true, false]);
    assert_eq!(retries, 1);
}

#[test]
fn device_loss_never_drops_the_geometry_stage_to_retry() {
    let (made, asked, retries) = run(true, &[Outcome::DeviceRemoved, Outcome::Made]);
    assert!(matches!(made, Fallback::Refused(e) if e.code() == DXGI_ERROR_DEVICE_REMOVED));
    assert_eq!(asked, [true]);
    assert_eq!(retries, 0);
}

#[test]
fn the_twin_of_a_crashed_compile_never_drops_the_geometry_stage() {
    let (made, asked, retries) = run(true, &[Outcome::TwinLost, Outcome::Made]);
    assert!(matches!(made, Fallback::Refused(_)), "{made:?}");
    assert_eq!(asked, [true]);
    assert_eq!(retries, 0);
}

#[test]
fn a_creation_out_of_memory_is_tried_until_the_other_compilers_are_done() {
    let run = |waits: &[u64], fails: usize, error: windows::core::HRESULT| {
        let (mut tries, mut paused) = (0, Vec::new());
        let made = retry_on_oom(
            waits,
            || {
                tries += 1;
                if tries > fails { Ok(7) } else { Err(error.into()) }
            },
            |ms| paused.push(ms),
        );
        (made.map_err(|e| e.code()), paused)
    };
    let worker = oom_waits(30_000);
    // Memory that comes back within the second: made, not missing for the run.
    assert_eq!(run(worker, 3, E_OUTOFMEMORY), (Ok(7), vec![20, 250, 1000]));
    assert_eq!(run(worker, 9, E_OUTOFMEMORY), (Err(E_OUTOFMEMORY), worker.to_vec()));
    // Any other refusal is final at once.
    assert_eq!(run(worker, 1, E_INVALIDARG), (Err(E_INVALIDARG), vec![]));
    assert_eq!(run(worker, 0, E_OUTOFMEMORY), (Ok(7), vec![]));
    // Nobody waits long once a run's patience is spent.
    assert_eq!(oom_waits(3_000), &[20]);
    assert_eq!(oom_waits(0), &[20]);
}

#[test]
fn a_creation_the_title_waits_for_never_pauses_for_seconds() {
    let slept = Cell::new(0u64);
    let sleep = |ms: u64| slept.set(slept.get() + ms);
    // Nobody waits: the whole pause.
    assert_eq!(oom_pause(250, || false, sleep), 250);
    assert_eq!(slept.replace(0), 250);
    // The title stands for it from the start: 80 ms for all the tries.
    let all: u64 = oom_waits(30_000).iter().map(|&ms| oom_pause(ms, || true, sleep)).sum();
    assert_eq!((all, slept.replace(0)), (80, 80));
    // It begins to wait in the middle of a pause: tried again at once.
    assert_eq!(oom_pause(2000, || slept.get() >= 100, sleep), 100);
}

#[test]
fn rectangle_oom_keeps_the_existing_fallback() {
    let (made, asked, retries) = run(true, &[Outcome::OutOfMemory, Outcome::Made]);
    assert!(matches!(made, Fallback::Made(7, false)), "{made:?}");
    assert_eq!(asked, [true, false]);
    assert_eq!(retries, 1);
}

#[test]
fn refused_with_and_without_the_geometry_stage_is_refused() {
    let (made, asked, _) = run(true, &[Outcome::Refused, Outcome::Refused]);
    assert!(
        matches!(made, Fallback::Refused(ref e) if e.code() == E_INVALIDARG),
        "{made:?}"
    );
    assert_eq!(asked, [true, false]);
}

#[test]
fn a_pipeline_made_with_the_geometry_stage_keeps_it() {
    let (made, asked, retries) = run(true, &[Outcome::Made]);
    assert!(matches!(made, Fallback::Made(7, true)), "{made:?}");
    assert_eq!(asked, [true]);
    assert_eq!(retries, 0);
}

#[test]
fn without_a_geometry_stage_a_refusal_is_not_retried() {
    let (made, asked, retries) = run(false, &[Outcome::Refused]);
    assert!(matches!(made, Fallback::Refused(_)), "{made:?}");
    assert_eq!(asked, [false]);
    assert_eq!(retries, 0);
    let (made, ..) = run(false, &[Outcome::PassedOver]);
    assert!(matches!(made, Fallback::PassedOver), "{made:?}");
}
#[test]
fn rt_default_oom_refusal_warns_only_when_rt_was_on_by_default() {
    use crate::hwrt_policy::{HwRtDecision, HwRtSource};

    let default_on = HwRtDecision {
        enabled: true,
        source: HwRtSource::DefaultOnRtx50,
        card_default_on: true,
        forced_rtx50_test: false,
    };
    assert_eq!(super::rt_default_oom_refusal_message(default_on, 0), None);
    assert_eq!(
        super::rt_default_oom_refusal_message(default_on, 3).as_deref(),
        Some("ray tracing was on by default on this card and 3 pipelines were refused: turn it off in the F1 menu")
    );

    let chosen_on = HwRtDecision {
        enabled: true,
        source: HwRtSource::ExplicitEnv,
        card_default_on: true,
        forced_rtx50_test: false,
    };
    assert_eq!(super::rt_default_oom_refusal_message(chosen_on, 3), None);

    let default_off = HwRtDecision {
        enabled: false,
        source: HwRtSource::DefaultOff,
        card_default_on: false,
        forced_rtx50_test: false,
    };
    assert_eq!(super::rt_default_oom_refusal_message(default_off, 3), None);
}

#[test]
fn amd_root_optimizations_stay_off_for_non_amd() {
    assert!(!super::constants_first(false));
    assert!(!super::deny_unused_stages(false));
}

#[test]
fn denied_stages_deny_absent_graphics_stages_and_keep_geometry() {
    use windows::Win32::Graphics::Direct3D12::*;

    let always_denied = D3D12_ROOT_SIGNATURE_FLAG_DENY_HULL_SHADER_ROOT_ACCESS
        | D3D12_ROOT_SIGNATURE_FLAG_DENY_DOMAIN_SHADER_ROOT_ACCESS
        | D3D12_ROOT_SIGNATURE_FLAG_DENY_AMPLIFICATION_SHADER_ROOT_ACCESS;

    let vs_ps = super::denied_stages(&[D3D12_SHADER_VISIBILITY_VERTEX, D3D12_SHADER_VISIBILITY_PIXEL]);
    assert_eq!(
        vs_ps,
        always_denied | D3D12_ROOT_SIGNATURE_FLAG_DENY_MESH_SHADER_ROOT_ACCESS
    );
    assert_eq!(vs_ps & D3D12_ROOT_SIGNATURE_FLAG_DENY_GEOMETRY_SHADER_ROOT_ACCESS, D3D12_ROOT_SIGNATURE_FLAG_NONE);

    let ms_ps = super::denied_stages(&[D3D12_SHADER_VISIBILITY_MESH, D3D12_SHADER_VISIBILITY_PIXEL]);
    assert_eq!(
        ms_ps,
        always_denied | D3D12_ROOT_SIGNATURE_FLAG_DENY_VERTEX_SHADER_ROOT_ACCESS
    );

    let vs_only = super::denied_stages(&[D3D12_SHADER_VISIBILITY_VERTEX]);
    assert_eq!(
        vs_only,
        always_denied
            | D3D12_ROOT_SIGNATURE_FLAG_DENY_MESH_SHADER_ROOT_ACCESS
            | D3D12_ROOT_SIGNATURE_FLAG_DENY_PIXEL_SHADER_ROOT_ACCESS
    );

    let ms_only = super::denied_stages(&[D3D12_SHADER_VISIBILITY_MESH]);
    assert_eq!(
        ms_only,
        always_denied
            | D3D12_ROOT_SIGNATURE_FLAG_DENY_VERTEX_SHADER_ROOT_ACCESS
            | D3D12_ROOT_SIGNATURE_FLAG_DENY_PIXEL_SHADER_ROOT_ACCESS
    );
}

#[test]
fn root_signature_hash_distinguishes_deny_flags() {
    use windows::Win32::Graphics::Direct3D12::*;

    let none = super::root_signature_hash(&[], &[], false, D3D12_ROOT_SIGNATURE_FLAG_NONE);
    let vs_only = super::root_signature_hash(
        &[],
        &[],
        false,
        super::denied_stages(&[D3D12_SHADER_VISIBILITY_VERTEX]),
    );
    let vs_ps = super::root_signature_hash(
        &[],
        &[],
        false,
        super::denied_stages(&[D3D12_SHADER_VISIBILITY_VERTEX, D3D12_SHADER_VISIBILITY_PIXEL]),
    );
    assert_ne!(none, vs_only);
    assert_ne!(vs_only, vs_ps);
}

#[test]
fn root_cost_counts_constants_tables_and_views_per_stage() {
    use windows::Win32::Graphics::Direct3D12::*;

    let range = D3D12_DESCRIPTOR_RANGE1 {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        NumDescriptors: 1,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_NONE,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let params = [
        // 4 dwords for VS
        super::user_data_param(4, D3D12_SHADER_VISIBILITY_VERTEX),
        // 2 dwords (root SRV) for VS
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_VERTEX,
        },
        // 6 dwords for PS
        super::user_data_param(6, D3D12_SHADER_VISIBILITY_PIXEL),
        // 1 dword (descriptor table) for PS
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: &range,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        },
        // 2 dwords (root CBV) visible to ALL
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: 1,
                    RegisterSpace: 0,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    // Total = 4 + 2 + 6 + 1 + 2 = 15.
    // Max stage = ALL (2) + max(VS=6, PS=7) = 9.
    assert_eq!(super::root_cost(&params), (15, 9));
}

#[test]
fn user_data_param_targets_user_data_space_b0_with_stage_visibility() {
    use windows::Win32::Graphics::Direct3D12::*;

    let p = super::user_data_param(8, D3D12_SHADER_VISIBILITY_PIXEL);
    assert_eq!(p.ParameterType, D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS);
    assert_eq!(p.ShaderVisibility, D3D12_SHADER_VISIBILITY_PIXEL);
    // SAFETY: `ParameterType` is `32BIT_CONSTANTS`.
    let c = unsafe { p.Anonymous.Constants };
    assert_eq!(c.ShaderRegister, 0);
    assert_eq!(c.RegisterSpace, xiaohu_shader::emit::USER_DATA_SPACE);
    assert_eq!(c.Num32BitValues, 8);
}

#[test]
fn hoisted_user_data_takes_the_first_root_indices_in_stage_order() {
    use windows::Win32::Graphics::Direct3D12::*;

    let mut params = Vec::new();
    let at = super::hoist_user_data(
        &mut params,
        &[(4, D3D12_SHADER_VISIBILITY_VERTEX), (0, D3D12_SHADER_VISIBILITY_PIXEL), (6, D3D12_SHADER_VISIBILITY_PIXEL)],
    );
    assert_eq!(at, [Some((0, 4)), None, Some((1, 6))]);
    assert_eq!(params.len(), 2);
    for (p, (dwords, visibility)) in params.iter().zip([(4, D3D12_SHADER_VISIBILITY_VERTEX), (6, D3D12_SHADER_VISIBILITY_PIXEL)]) {
        assert_eq!(p.ParameterType, D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS);
        assert_eq!(p.ShaderVisibility, visibility);
        // SAFETY: `ParameterType` is `32BIT_CONSTANTS`.
        assert_eq!(unsafe { p.Anonymous.Constants.Num32BitValues }, dwords);
    }
}

/// A translation of `stage` in the dense layout whose user data take places 0 to
/// `n - 1`, in an order a program might first read them: a root constant, the
/// base of the table at root parameter 1, then (`n` past 2) list words of that
/// table (`USER_TABLE_WORD`) and a host word last.
fn dense(stage: xiaohu_shader::HwStage, n: u32) -> xiaohu_shader::emit::HostShader {
    use xiaohu_shader::RootType;
    use xiaohu_shader::emit::{USER_GROUP_BASE, USER_TABLE_WORD, USER_ZERO, UserData};
    let host_word = if stage == xiaohu_shader::HwStage::Cs { USER_GROUP_BASE } else { USER_ZERO };
    let user_data = (0..n)
        .map(|index| {
            let (root, slot, dword) = match index {
                0 => (RootType::Constants, 0, 6),
                1 => (RootType::Table, 1, 0),
                i if i + 1 == n => (RootType::Other(host_word), 0, 0),
                i => (RootType::Other(USER_TABLE_WORD), 1, i - 2),
            };
            UserData { index, slot, root, dword }
        })
        .collect();
    xiaohu_shader::emit::HostShader {
        stage,
        dxil: Vec::new(),
        user_data,
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        lds_meetings: [0; 2],
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
        packed_shifts: false,
        promoted_cbvs: Vec::new(),
        promoted_srvs: Vec::new(),
    }
}

/// The stages a pipeline is made of, with their root parameters' visibility: a
/// graphics pipeline has two at most, vertex or mesh and pixel.
const STAGES: [(xiaohu_shader::HwStage, windows::Win32::Graphics::Direct3D12::D3D12_SHADER_VISIBILITY); 4] = {
    use windows::Win32::Graphics::Direct3D12::*;
    [
        (xiaohu_shader::HwStage::Vs, D3D12_SHADER_VISIBILITY_VERTEX),
        (xiaohu_shader::HwStage::Ms, D3D12_SHADER_VISIBILITY_MESH),
        (xiaohu_shader::HwStage::Ps, D3D12_SHADER_VISIBILITY_PIXEL),
        (xiaohu_shader::HwStage::Cs, D3D12_SHADER_VISIBILITY_ALL),
    ]
};

#[test]
fn dense_user_data_at_the_cap_fit_their_root_constants() {
    // Draws, mesh draws and dispatches set a stage's user data at their places
    // (`UserData::index`) in root constants of `user_data_dwords()` dwords, which also
    // size the buffer the shader declares. A program with list words stops at its
    // stage's cap (`user_words_cap`).
    for (stage, visibility) in STAGES {
        let cap = xiaohu_shader::emit::user_words_cap(stage);
        let host = dense(stage, cap);
        assert_eq!(host.user_data_dwords(), cap, "{stage:?}");
        let mut params = Vec::new();
        let placed = super::hoist_user_data(&mut params, &[(host.user_data_dwords(), visibility)]);
        let (param, dwords) = placed[0].expect("user data");
        // SAFETY: `hoist_user_data` makes root constants.
        assert_eq!(unsafe { params[param as usize].Anonymous.Constants.Num32BitValues }, dwords);
        assert!(host.user_data.iter().all(|u| u.index < dwords), "{stage:?}");
    }
}

#[test]
fn the_largest_root_signatures_stay_within_their_budget() {
    use windows::Win32::Graphics::Direct3D12::*;
    use xiaohu_shader::emit::{
        SLOT_FAULTS, SLOT_MEMORY, SLOT_SHIFTS, SLOT_STRIDES, SLOT_TABLES,
        sites::{SLOT_RT_COUNTS, SLOT_RTAS},
    };
    use crate::rt::{SLOT_INSTANCES, SLOT_POOL};

    // The most a stage's root parameters take: its user data at its cap (or 20 for VS),
    // and every view a stage declares (the most of the layer's own a stage reads), each
    // a one-view table or a root descriptor as a pipeline makes it (`tabled`). Budget:
    // 56 dwords for a graphics pair (40 constants, two tables and seven descriptors),
    // 49 for compute; D3D12 allows 64.
    let range = D3D12_DESCRIPTOR_RANGE1::default();
    let most = |stage, visibility| {
        let cap = xiaohu_shader::emit::user_words_cap(stage);
        let (words, srvs, uavs): (u32, &[u8], &[u8]) = match visibility {
            D3D12_SHADER_VISIBILITY_ALL => (
                24,
                &[SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES, SLOT_MEMORY, 3, SLOT_RTAS, SLOT_RTAS + 1, SLOT_RTAS + 2],
                &[SLOT_FAULTS, SLOT_INSTANCES, SLOT_INSTANCES + 1, SLOT_RT_COUNTS, SLOT_POOL],
            ),
            D3D12_SHADER_VISIBILITY_VERTEX => (20, &[SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES, 2, 3, 0], &[]),
            D3D12_SHADER_VISIBILITY_MESH => (20, &[SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES, 2, 3], &[]),
            D3D12_SHADER_VISIBILITY_PIXEL => (20, &[SLOT_TABLES, SLOT_SHIFTS, SLOT_STRIDES], &[]),
            _ => unreachable!(),
        };
        let mut params = vec![super::user_data_param(words.max(cap), visibility)];
        for (slots, kind) in [(srvs, D3D12_ROOT_PARAMETER_TYPE_SRV), (uavs, D3D12_ROOT_PARAMETER_TYPE_UAV)] {
            for &slot in slots {
                params.push(if super::tabled(kind, slot) {
                    D3D12_ROOT_PARAMETER1 {
                        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                        Anonymous: D3D12_ROOT_PARAMETER1_0 {
                            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                                NumDescriptorRanges: 1,
                                pDescriptorRanges: &range,
                            },
                        },
                        ShaderVisibility: visibility,
                    }
                } else {
                    D3D12_ROOT_PARAMETER1 {
                        ParameterType: kind,
                        Anonymous: D3D12_ROOT_PARAMETER1_0 {
                            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                                ShaderRegister: u32::from(slot),
                                RegisterSpace: xiaohu_shader::emit::ROOT_CBV_SPACE,
                                Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                            },
                        },
                        ShaderVisibility: visibility,
                    }
                });
            }
        }
        params
    };
    let [vs, ms, ps, cs] = STAGES.map(|(stage, visibility)| most(stage, visibility));
    let mut largest = 0;
    for first in [&vs, &ms] {
        let pair: Vec<_> = first.iter().chain(&ps).copied().collect();
        let (total, _) = super::root_cost(&pair);
        assert!(total <= 56, "a graphics pair takes {total} root dwords, past its budget of 56");
        largest = largest.max(total);
    }
    let (compute, _) = super::root_cost(&cs);
    assert!(compute <= 49, "compute takes {compute} root dwords, past its budget of 49");
    assert!(largest.max(compute) <= D3D12_MAX_ROOT_COST);
    // The vertex and pixel pair is the largest: 20 + 20 constants, two tables, seven
    // descriptors.
    assert_eq!((largest, compute), (56, 49));
}

/// `XIAOHU_INTEL_SHARED_ROOTS`: a stage takes the shared layout only where all it binds is in
/// it, and a pipeline only where each of its stages does.
#[test]
fn a_shared_root_layout_holds_all_a_stage_binds_or_is_not_taken() {
    use windows::Win32::Graphics::Direct3D12::*;
    use xiaohu_shader::emit::{SLOT_FAULTS, SLOT_STRIDES, SLOT_TABLES, user_words_cap};

    for (stage, visibility) in STAGES {
        let cap = user_words_cap(stage);
        let mut host = dense(stage, cap);
        host.root_srvs = vec![SLOT_STRIDES, SLOT_TABLES];
        let shared = super::shared_root(visibility, &host).expect("fits");
        assert!(shared.words >= cap, "{stage:?}: every place of its user data");
        // One thing more than the layout has, and the program keeps a root signature of its own.
        host.root_srvs.push(17);
        assert!(super::shared_root(visibility, &host).is_none(), "{stage:?}: another view");
        host.root_srvs.pop();
        host.root_cbvs.push(0);
        assert!(super::shared_root(visibility, &host).is_none(), "{stage:?}: a constant view");
        host.root_cbvs.clear();
        let words = dense(stage, shared.words + 4);
        assert!(super::shared_root(visibility, &words).is_none(), "{stage:?}: more user data");
        // Shader-written views: compute alone has places for them.
        host.root_uavs.push(SLOT_FAULTS);
        assert_eq!(
            super::shared_root(visibility, &host).is_some(),
            visibility == D3D12_SHADER_VISIBILITY_ALL,
            "{stage:?}"
        );
    }

    let [(vs, vertex), _, (ps, pixel), (cs, all)] = STAGES;
    let (vs, ps, cs) = (dense(vs, 4), dense(ps, 4), dense(cs, 4));
    assert!(super::shared_roots(false, &[(vertex, &vs), (pixel, &ps)]).is_some());
    assert!(super::shared_roots(true, &[(all, &cs)]).is_some());
    assert!(super::shared_roots(false, &[(vertex, &vs)]).is_none(), "depth alone: its own");
    let mut other = dense(xiaohu_shader::HwStage::Ps, 4);
    other.root_cbvs.push(0);
    assert!(super::shared_roots(false, &[(vertex, &vs), (pixel, &other)]).is_none());
}

#[test]
fn a_program_with_list_words_has_the_lists_built_that_they_come_from() {
    use xiaohu_shader::emit::SLOT_TABLES;

    // A bind fills list words (`USER_TABLE_WORD`) from the lists it builds for the
    // program's tables (`State::bind`): a program that reads its list words alone,
    // without `t<SLOT_TABLES>`, still has them built.
    let meta = super::super::NativeMeta {
        used: Vec::new(),
        stores: false,
        stores_by_address: false,
        stores_images: false,
        picks_views: false,
        threads: None,
    };
    let translated = |mut host: xiaohu_shader::emit::HostShader| super::super::Translated {
        code: super::super::Code::take(&mut host),
        host,
        replaced: false,
        plan: std::sync::OnceLock::new(),
    };
    for (stage, _) in STAGES {
        let words = super::Plan::of(&translated(dense(stage, 8)), &meta);
        assert!(words.words && words.lists, "{stage:?}");
        let mut listed = dense(stage, 2);
        listed.root_srvs.push(SLOT_TABLES);
        let listed = super::Plan::of(&translated(listed), &meta);
        assert!(!listed.words && listed.lists, "{stage:?}");
        let neither = super::Plan::of(&translated(dense(stage, 2)), &meta);
        assert!(!neither.words && !neither.lists, "{stage:?}");
        // The structure view a program traces is no list word: each has a code of its own.
        let mut traces = dense(stage, 2);
        traces.user_data.push(xiaohu_shader::emit::UserData {
            index: 2,
            slot: 1,
            root: xiaohu_shader::RootType::Other(xiaohu_shader::emit::sites::USER_RTAS),
            dword: 8,
        });
        let traces = super::Plan::of(&translated(traces), &meta);
        assert!(!traces.words && !traces.lists, "{stage:?}");
        assert_eq!(traces.structure_user[0], Some((1, 8)), "{stage:?}");

        // A list word before the first structure must not hide it.
        let mut mixed = dense(stage, 4);
        mixed.user_data.push(xiaohu_shader::emit::UserData {
            index: 4,
            slot: 3,
            root: xiaohu_shader::RootType::Other(xiaohu_shader::emit::sites::USER_RTAS),
            dword: 24,
        });
        let mixed = super::Plan::of(&translated(mixed), &meta);
        assert!(mixed.words && mixed.lists, "{stage:?}");
        assert_eq!(mixed.structure_user[0], Some((3, 24)), "{stage:?}");
    }
}

/// Only the programs that read the scene's records of 68 and of 116 bytes get a view of their
/// own for each list of 64-byte records.
#[test]
fn programs_that_look_up_ray_hits_get_an_end_on_their_64_byte_records() {
    use xiaohu_shader::ResourceType::{Srv, Uav};
    let list = |kind, slot, entry: u32, stride| xiaohu_shader::UsedResource {
        kind,
        root: xiaohu_shader::RootType::Table,
        table_offset_dwords: entry * 8,
        lower_bound: entry,
        stride,
        dwords: 8,
        user_data: 0,
        slot,
    };
    let bits = |used: &[xiaohu_shader::UsedResource], slot_views: &[(u8, u32)]| {
        let mut host = dense(xiaohu_shader::HwStage::Cs, 8);
        host.slot_views = slot_views.to_vec();
        let translated = super::super::Translated {
            code: super::super::Code::take(&mut host),
            host,
            replaced: false,
            plan: std::sync::OnceLock::new(),
        };
        let meta = super::super::NativeMeta {
            used: used.to_vec(),
            stores: false,
            stores_by_address: false,
            stores_images: false,
            picks_views: false,
            threads: None,
        };
        let plan = super::Plan::of(&translated, &meta);
        let mut entries: Vec<(u8, usize)> = Vec::new();
        for table in &plan.tables {
            assert!(!table.every_slot);
            for (at, word) in table.slot_bits.iter().enumerate() {
                entries.extend((0..64).filter(|k| word & 1 << k != 0).map(|k| (table.slot, at * 64 + k)));
            }
        }
        entries
    };
    let lookup = [
        list(Srv, 2, 7, 64),
        list(Srv, 2, 13, 4),
        list(Srv, 2, 28, 116),
        list(Srv, 2, 29, 68),
        list(Srv, 2, 70, 64),
        list(Uav, 2, 31, 64),
        list(Srv, 3, 5, 64),
    ];
    assert_eq!(bits(&lookup, &[]), [(2, 7), (2, 70), (3, 5)]);
    // The entries the program itself takes as slots stay beside them.
    assert_eq!(bits(&lookup, &[(2, 13), (2, 7)]), [(2, 7), (2, 13), (2, 70), (3, 5)]);
    // Without one of the two lists the program looks no hit up, though it reads the same paint.
    for left_out in [2, 3] {
        let mut draw = lookup.to_vec();
        draw.remove(left_out);
        assert_eq!(bits(&draw, &[]), []);
        assert_eq!(bits(&draw, &[(2, 13)]), [(2, 13)]);
    }
    // A written list of the right size is not one of the scene's.
    let mut written = lookup;
    written[2].kind = Uav;
    assert_eq!(bits(&written, &[]), []);
}

#[test]
fn first_bind_lock_switch_defaults_off_and_honors_opt_in() {
    use super::parse_first_bind_lock;
    for off in [None, Some(""), Some("  "), Some("0"), Some("off"), Some("FALSE"), Some("No"), Some("\"0\"")] {
        assert!(!parse_first_bind_lock(off, None), "primary={off:?}");
        assert!(!parse_first_bind_lock(None, off), "alias={off:?}");
    }
    for on in [Some("1"), Some("on"), Some("TRUE"), Some("Yes"), Some("\"1\"")] {
        assert!(parse_first_bind_lock(on, None), "primary={on:?}");
        assert!(parse_first_bind_lock(None, on), "alias={on:?}");
    }
    // Primary XIAOHU_ overrides VICTORY_ alias.
    assert!(parse_first_bind_lock(Some("1"), Some("0")));
    assert!(!parse_first_bind_lock(Some("0"), Some("1")));
}

#[test]
fn first_bind_stripes_spread_aligned_pointers() {
    use super::{FIRST_BIND_STRIPES, first_bind_stripe};
    let used: std::collections::HashSet<usize> = (0..256usize)
        .map(|i| first_bind_stripe(0x1_2340_0000 + i * 0x100))
        .collect();
    assert!(used.iter().all(|&s| s < FIRST_BIND_STRIPES));
    assert!(used.len() > FIRST_BIND_STRIPES / 2, "only {} stripes used", used.len());
}

#[test]
fn first_bind_serializes_once_then_runs_lockless() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    use super::{FIRST_BIND_LOCKS, FirstBind, first_bind_stripe};

    let gate = FirstBind::default();
    let active = AtomicUsize::new(0);
    let peak = AtomicUsize::new(0);
    let stripe_free_after_first = AtomicBool::new(false);
    let key = 0x7ff0_1234_5670;
    let stripe = &FIRST_BIND_LOCKS[first_bind_stripe(key)];
    let barrier = std::sync::Barrier::new(8);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                barrier.wait();
                gate.run_when_enabled(key, || {
                    if !gate.done() {
                        let cur = active.fetch_add(1, SeqCst) + 1;
                        peak.fetch_max(cur, SeqCst);
                        std::thread::sleep(std::time::Duration::from_millis(2));
                        active.fetch_sub(1, SeqCst);
                    } else if stripe.try_lock().is_ok() {
                        stripe_free_after_first.store(true, SeqCst);
                    }
                });
            });
        }
    });
    assert!(gate.done());
    assert_eq!(peak.load(SeqCst), 1, "first binds must not overlap");
    assert!(
        stripe_free_after_first.load(SeqCst),
        "already-initialized waiter must release stripe lock before calling bind"
    );
    // Once completed, binds must not touch the stripe lock even if it is held.
    let _held = stripe.lock().unwrap();
    assert_eq!(gate.run_when_enabled(key, || 42), 42);
}

#[test]
fn first_bind_lock_switch_does_not_affect_warm_manifest() {
    assert!(!super::super::blobs::affects_warm_manifest("XIAOHU_PSO_FIRST_BIND_LOCK"));
    assert!(!super::super::blobs::affects_warm_manifest("VICTORY_PSO_FIRST_BIND_LOCK"));
}

#[test]
fn entry_binds_serializes_first_bind_only_while_active() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use super::{
        BindLockMode, ENTRY_BINDS_ACTIVE, EntryBindsGuard, FirstBind, bind_lock_mode_of,
        serialize_pso_bind_if,
    };

    assert_eq!(bind_lock_mode_of(false, false), BindLockMode::Off);
    assert_eq!(bind_lock_mode_of(false, true), BindLockMode::DuringEntryBinds);
    assert_eq!(bind_lock_mode_of(true, false), BindLockMode::Always);
    assert_eq!(bind_lock_mode_of(true, true), BindLockMode::Always);

    assert!(!ENTRY_BINDS_ACTIVE.load(SeqCst));
    {
        let _guard = EntryBindsGuard::enter();
        assert!(ENTRY_BINDS_ACTIVE.load(SeqCst));
    }
    assert!(!ENTRY_BINDS_ACTIVE.load(SeqCst));

    let gate = FirstBind::default();
    let active = AtomicUsize::new(0);
    let peak = AtomicUsize::new(0);
    let key = 0x7ff0_9876_5430;
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            barrier.wait();
            serialize_pso_bind_if(true, key, || {
                let cur = active.fetch_add(1, SeqCst) + 1;
                peak.fetch_max(cur, SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(2));
                active.fetch_sub(1, SeqCst);
            });
        });
        scope.spawn(|| {
            barrier.wait();
            gate.run_when_enabled(key, || {
                let cur = active.fetch_add(1, SeqCst) + 1;
                peak.fetch_max(cur, SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(2));
                active.fetch_sub(1, SeqCst);
            });
        });
    });
    assert_eq!(peak.load(SeqCst), 1, "entry bind and first real bind must not overlap");
}

/// The preparation (`HostPipeline::preload_meta`) and the creation (`HostPipeline::build_once`)
/// must know a pipeline by one name: with two, the preparation can take a pipeline for ready
/// that the game then compiles in the middle of a frame.
mod names_of_the_preparation {
    use std::sync::Arc;

    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_UNKNOWN};
    use xiaohu_shader::HwStage;

    use super::super::super::{Shader, Translated, blobs, isolated_pipeline_test};
    use super::super::{
        BARYCENTRIC_KIND, CABLE_MESH, HostPipeline, MeshRules, RECTANGLE_KIND, RECTANGLES,
        cached_rect_list_gs, graphics_name, mesh_state, translation_ids,
    };
    use super::GraphicsState;

    const OTHER_MESH: &str = "8f690b0f5dbbce02";
    const POSITION: (&str, u32, u32) = ("SV_Position", 1, 0);

    /// A DXBC container whose signature `part` has `elements` (name, system value, register) of
    /// four floats each. No program is in it: it has a name, and no host would take it.
    fn container(part: &[u8; 4], elements: &[(&str, u32, u32)]) -> Vec<u8> {
        let mut body = Vec::new();
        let mut names = Vec::new();
        let names_at = 8 + 32 * elements.len();
        for word in [elements.len() as u32, 8] {
            body.extend_from_slice(&word.to_le_bytes());
        }
        for &(name, system_value, register) in elements {
            let name_at = (names_at + names.len()) as u32;
            for word in [0, name_at, 0, system_value, 3, register, 0xf, 0] {
                body.extend_from_slice(&u32::to_le_bytes(word));
            }
            names.extend_from_slice(name.as_bytes());
            names.push(0);
        }
        body.extend_from_slice(&names);
        body.resize(body.len().next_multiple_of(4), 0);
        let mut out = b"DXBC".to_vec();
        out.extend_from_slice(&[0; 16]);
        for word in [1, 0x24 + 8 + body.len() as u32, 1, 0x24] {
            out.extend_from_slice(&u32::to_le_bytes(word));
        }
        out.extend_from_slice(part);
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    fn translated(stage: HwStage, dxil: Vec<u8>) -> Translated {
        let mut host = super::dense(stage, 0);
        host.dxil = dxil;
        Translated {
            code: super::super::super::Code::take(&mut host),
            host,
            replaced: false,
            plan: std::sync::OnceLock::new(),
        }
    }

    fn state(topology: i32, conservative: bool) -> GraphicsState {
        let mut g = GraphicsState::default();
        g.topology = D3D12_PRIMITIVE_TOPOLOGY_TYPE(topology);
        g.depth_format = DXGI_FORMAT_D32_FLOAT;
        if conservative {
            g.rasterizer.ConservativeRaster = D3D12_CONSERVATIVE_RASTERIZATION_MODE_ON;
        }
        g
    }

    /// The name every pipeline had before the two shared their rules, written out: prepared
    /// pipelines of all cards are found again.
    #[test]
    fn the_names_on_disk_are_those_of_before_on_every_card() {
        let rules = |empty_pixels, conservative, rdna3| MeshRules { empty_pixels, conservative, rdna3 };
        // Marks of: the cables with and without a pixel program, another mesh likewise. All
        // four ask for conservative rasterization and write depth.
        let (plain, off, empty) = ("", " conservative off", " empty pixels");
        let both = " empty pixels conservative off";
        for (card, rules, marks) in [
            ("NVIDIA; RDNA 1, 2 and 4; Arc B; built-in graphics", rules(false, None, false), [plain; 4]),
            ("RDNA 3", rules(false, None, true), [off, off, plain, plain]),
            ("RDNA 3, kept as asked", rules(false, Some(true), true), [plain; 4]),
            ("Arc A, Meteor and Arrow Lake", rules(true, None, false), [plain, empty, plain, empty]),
            ("any, left out as asked", rules(false, Some(false), false), [off; 4]),
            ("Arc A, left out as asked", rules(true, Some(false), false), [off, both, off, both]),
        ] {
            let g = state(3, true);
            for (i, mark) in marks.into_iter().enumerate() {
                let (mesh, stages) = ([CABLE_MESH, OTHER_MESH][i / 2], 2 - i % 2);
                for (quad, quad_mark) in [(false, ""), (true, " quad mask")] {
                    let made = mesh_state(&g, quad, mesh, stages, rules);
                    assert_eq!(made.text, format!("{}{quad_mark}{mark}", g.describe()), "{card}: {mesh}, {stages}");
                    assert_eq!(made.empty_pixels, mark.contains(empty), "{card}");
                    assert_eq!(made.conservative_off, mark.contains(off), "{card}");
                    let on = made.raster.ConservativeRaster == D3D12_CONSERVATIVE_RASTERIZATION_MODE_ON;
                    assert_eq!(on, !made.conservative_off, "{card}");
                }
            }
            // One that asks for neither has the title's state alone, everywhere.
            let mut g = state(3, false);
            g.depth_format = DXGI_FORMAT_UNKNOWN;
            assert_eq!(mesh_state(&g, false, CABLE_MESH, 1, rules).text, g.describe(), "{card}");
        }

        let codes: [Arc<[u8]>; 2] = [Arc::from(&b"vs"[..]), Arc::from(&b"ps"[..])];
        let prefix = blobs::name_prefix("graphics", b"root", &[b"vs", b"ps"]);
        assert_eq!(
            graphics_name(&prefix, b"root", &codes, None, "state"),
            blobs::name_key("graphics", b"root", &[b"vs", b"ps"], "state")
        );
        for (kind, was) in [(RECTANGLE_KIND, "graphics rectangles"), (BARYCENTRIC_KIND, "graphics barycentrics")] {
            assert_eq!(
                graphics_name(&prefix, b"root", &codes, Some((kind, &b"gs"[..])), "state"),
                blobs::name_key(was, b"root", &[b"vs", b"ps", b"gs"], "state")
            );
            assert_eq!(
                graphics_name(&prefix, b"root", &codes[..1], Some((kind, &b"gs"[..])), "state"),
                blobs::name_key(was, b"root", &[b"vs", b"", b"gs"], "state"),
                "no pixel program: an empty part"
            );
        }
    }

    /// Whether a row of [`check`] is made only on a card with mesh shaders.
    fn needs_meshes(what: &str) -> bool {
        what.starts_with("mesh") || what.starts_with("cables")
    }

    /// Every kind of pipeline on the device here, set up as another card with `env`, `rdna3` and
    /// `emulated` (no `SV_Barycentrics`): the name the preparation gives it is put among those on
    /// disk, and the creation, allowed to look there only, then finds it ready or does not.
    /// `differ`: the ones it does not find, where the card here makes them.
    fn check(env: &[(&str, &str)], rdna3: bool, emulated: bool, differ: &[&str]) {
        isolated_pipeline_test(env, || {
            let Some(host) = crate::host::host() else {
                eprintln!("skipped: no D3D12 host here");
                return;
            };
            // (After the device is made, which sets both.)
            if rdna3 {
                crate::host::pose_as_windows_rdna3();
            }
            xiaohu_shader::emit::set_emulate_barycentrics(emulated);

            let vertex_code = || container(b"OSG1", &[POSITION, ("TEXCOORD", 0, 1)]);
            let shader = |stage: &'static str, hash: &str, code: Vec<u8>, quad: Option<Vec<u8>>| {
                let hw = match stage {
                    "vertex" => HwStage::Vs,
                    "mesh" => HwStage::Ms,
                    "compute" => HwStage::Cs,
                    _ => HwStage::Ps,
                };
                let quad = quad.map(|code| translated(hw, code));
                Shader::for_test_with_lean(stage, hash, translated(hw, code), quad, None, None)
            };
            let vs = shader("vertex", "0000000000000001", vertex_code(), None);
            // (Other code than the other mesh program's: the name holds the code, not the hash.)
            let cable_code = container(b"OSG1", &[POSITION, ("NORMAL", 0, 1)]);
            let cables = shader("mesh", CABLE_MESH, cable_code, None);
            let mesh = shader("mesh", OTHER_MESH, vertex_code(), None);
            let ps = shader(
                "pixel",
                "0000000000000002",
                container(b"ISG1", &[POSITION, ("TEXCOORD", 0, 1)]),
                Some(container(b"ISG1", &[POSITION])),
            );
            let corners = [POSITION, (xiaohu_shader::emit::EMULATED_BARYCENTRICS, 0, 2)];
            let weights = shader(
                "pixel",
                "0000000000000003",
                container(b"ISG1", &corners),
                Some(container(b"ISG1", &corners[1..])),
            );
            let cs = shader("compute", "0000000000000004", vec![1, 2, 3], None);

            let (triangles, asks) = (state(3, false), state(3, true));
            let mut differed = Vec::new();
            for (what, shaders, g, quad) in [
                ("compute", vec![&cs], None, false),
                ("vertex", vec![&vs], Some(&triangles), false),
                ("vertex, quad mask", vec![&vs], Some(&triangles), true),
                ("vertex and pixel", vec![&vs, &ps], Some(&triangles), false),
                ("vertex and pixel, quad mask", vec![&vs, &ps], Some(&triangles), true),
                ("weights", vec![&vs, &weights], Some(&triangles), false),
                ("weights, quad mask", vec![&vs, &weights], Some(&triangles), true),
                ("weights, lines", vec![&vs, &weights], Some(&state(2, false)), false),
                ("mesh", vec![&mesh, &ps], Some(&triangles), false),
                ("mesh, depth only", vec![&mesh], Some(&triangles), false),
                ("mesh, depth only, quad mask", vec![&mesh], Some(&triangles), true),
                ("mesh, conservative", vec![&mesh, &ps], Some(&asks), false),
                ("cables", vec![&cables, &ps], Some(&asks), false),
                ("cables, quad mask", vec![&cables, &ps], Some(&asks), true),
                ("cables, depth only", vec![&cables], Some(&asks), false),
            ] {
                if needs_meshes(what) && !host.mesh_shaders() {
                    continue;
                }
                let shaders: Vec<Arc<Shader>> = shaders.into_iter().cloned().collect();
                let found = || {
                    let make = || HostPipeline::preload_one(&shaders, g, quad, "0");
                    blobs::run_with_mode(true, true, true, true, make).1.passed
                };
                assert!(!found(), "{what}: ready before it was put there");
                let meta = HostPipeline::preload_meta(&shaders, g, quad).expect(what);
                let name = meta.blob_key.expect(what);
                blobs::put_there(name, blobs::build_record(b"ready"));
                if !found() {
                    differed.push(what);
                }
            }
            let tried = |what: &&str| host.mesh_shaders() || !needs_meshes(what);
            assert_eq!(differed, differ.iter().copied().filter(tried).collect::<Vec<_>>());

            // Rectangles have two names, with their geometry stage and (refused) without: the
            // preparation says that it does not know which, and leaves it to the creation.
            let rectangles = state(RECTANGLES, false);
            let meta = HostPipeline::preload_meta(&[vs.clone(), ps.clone()], Some(&rectangles), false);
            assert!(meta.expect("rectangles").blob_key.is_none());
        });
    }

    #[test]
    fn are_the_creations_on_nvidia_rdna_2_and_rdna_4() {
        check(&[], false, false, &[]);
    }

    #[test]
    fn are_the_creations_without_barycentrics_as_on_rdna_1_and_gtx_10() {
        check(&[], false, true, &[]);
    }

    #[test]
    fn are_the_creations_on_rdna_3() {
        check(&[], true, false, &[]);
    }

    #[test]
    fn are_the_creations_on_arc_a() {
        let env = [("XIAOHU_TEST_VENDOR", "intel"), ("XIAOHU_DEPTH_ONLY_PIXELS", "1")];
        check(&env, false, true, &[]);
    }

    #[test]
    fn are_the_creations_on_arc_b_and_with_shared_roots() {
        let env = [("XIAOHU_TEST_VENDOR", "intel"), ("XIAOHU_INTEL_SHARED_ROOTS", "1")];
        check(&env, false, false, &[]);
    }

    #[test]
    fn are_the_creations_with_conservative_raster_kept_or_left_out() {
        check(&[("XIAOHU_MESH_CONSERVATIVE", "0")], false, false, &[]);
    }

    /// What was named wrongly before, on RDNA 3 and without barycentrics.
    #[test]
    fn were_others_for_cables_and_weights_before() {
        let differ =
            ["weights", "weights, quad mask", "cables", "cables, quad mask", "cables, depth only"];
        check(&[("XIAOHU_PREPARE_SAME_NAMES", "0")], true, true, &differ);
    }

    /// A shader that is let go leaves its place in memory to the next one, which must not get
    /// what was kept for it.
    #[test]
    fn a_translation_in_the_place_of_another_gets_nothing_of_it() {
        let good = container(b"OSG1", &[POSITION]);
        let shader = Shader::for_test("vertex", "0000000000000001", translated(HwStage::Vs, vec![1]), None);
        let mut slot = Box::new(translated(HwStage::Vs, vec![1, 2, 3]));
        let place = std::ptr::from_ref::<Translated>(&slot);
        let ids = |t: &Translated| translation_ids(&[(&shader, D3D12_SHADER_VISIBILITY_VERTEX, false, t)]);
        let first = ids(&slot);
        assert!(cached_rect_list_gs(&slot, &[1, 2, 3], None, None, &[]).is_none(), "no program");

        *slot = translated(HwStage::Vs, good.clone());
        assert!(std::ptr::eq(place, &*slot));
        assert!(cached_rect_list_gs(&slot, &good, None, None, &[]).is_some(), "the answer of the one before it");
        let second = ids(&slot);
        assert_ne!(first.0, second.0);
        assert_eq!((first.1, second.1), (0, 0), "no second stage");
        assert_eq!(ids(&slot), second, "the same one keeps its number");
    }
}
