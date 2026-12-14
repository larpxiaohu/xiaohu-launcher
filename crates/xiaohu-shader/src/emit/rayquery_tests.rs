//! Synthetic tests for hardware ray tracing (`XIAOHU_HW_RT=1` / `VICTORY_HW_RT=1`,
//! `emit/rayquery.rs`): lifting GFX10 BVH traversal loops to DXR 1.1 `RayQuery`
//! and short-circuiting unlifted `image_bvh*_intersect_ray` tests (`bvh_miss`).
//!
//! - A node test outside a traversal loop is not lifted: it reports why, leaves
//!   no TLAS binding, and falls back to the miss form (without binding
//!   `SLOT_MEMORY` / `SLOT_FAULTS`).
//! - `XIAOHU_HW_RT_LIFT=0` disables lifting while preserving `bvh_miss`.
//! - A synthetic `RayQuery` shader as `rayquery.rs` emits it (allocated in the
//!   entry block, structure at [`SLOT_RTAS`], `Proceed` loop, committed
//!   getters) declares `SFI0` `RAYTRACING_TIER_1_1`, validates with `dxil.dll`
//!   when available, and builds a D3D12 compute pipeline under `--features host`.
//! - `hwrt_min_t` defaults to enabled unless explicitly set to `"0"`, with
//!   `XIAOHU_HWRT_MIN_T` taking precedence over `VICTORY_HWRT_MIN_T`.

use super::bitcode::{Attr, Cast, Term, pred};
use super::shader::{SLOT_FAULTS, SLOT_MEMORY, Shader, rq_op};
use super::sites::SLOT_RTAS;
use super::{HostShader, TEST_HW_RT, TEST_HW_RT_LIFT, lower, validator};
use crate::bvh;
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{io, ir, resource, structure};

const THREADS: u32 = 32;

/// `TEST_HW_RT` and 32-lane host wave size scoped to this test thread.
struct HwRt(Option<bool>, Option<u32>);

impl HwRt {
    fn on(on: bool) -> Self {
        Self(
            TEST_HW_RT.replace(Some(on)),
            lower::TEST_HOST_WAVE.replace(Some(32)),
        )
    }
}

impl Drop for HwRt {
    fn drop(&mut self) {
        TEST_HW_RT.set(self.0);
        lower::TEST_HOST_WAVE.set(self.1);
    }
}

/// `TEST_MISS` scoped to this test thread.
struct Miss(Option<bool>);

impl Miss {
    fn set(on: bool) -> Self {
        Self(lower::intersect::TEST_MISS.replace(Some(on)))
    }
}

impl Drop for Miss {
    fn drop(&mut self) {
        lower::intersect::TEST_MISS.set(self.0);
    }
}

/// Self-contained synthetic GFX10 compute shader executing a single
/// `image_bvh64_intersect_ray` (`wide = true`) or `image_bvh_intersect_ray`
/// (`wide = false`) outside any loop, storing the 4 result dwords to a UAV.
fn single_bvh_program(wide: bool) -> Vec<u32> {
    let mut w = vec![
        0xBE85_0380, // s_mov_b32 s5, 0
        0xF408_0202,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5], 0x0
        0xF408_0302,
        0xFA00_0020, // s_load_dwordx4 s[12:15], s[4:5], 0x20
        0x3428_0086, // v_lshlrev_b32 v20, 6, v0
        0xE038_1000,
        0x8002_0114, // buffer_load_dwordx4 v[1:4], v20, s[8:11], 0 offen
        0xE038_1010,
        0x8002_0514, // buffer_load_dwordx4 v[5:8], v20, s[8:11], 0 offen offset:16
        0xE038_1020,
        0x8002_0914, // buffer_load_dwordx4 v[9:12], v20, s[8:11], 0 offen offset:32
        0xE030_1030,
        0x8002_1114, // buffer_load_dword v17, v20, s[8:11], 0 offen offset:48
    ];
    for k in 0..4u32 {
        // v_mov_b32 v13+k, 1+k
        w.push(0x7E00_0200 | (13 + k) << 17 | (0x81 + k));
    }
    // Memory-backed BVH descriptor covering the whole address space with
    // box sorting and barycentric return mode set.
    debug_assert_eq!(1u32.reverse_bits(), bvh::BOX_SORT);
    w.extend([
        0xBE98_03FF,
        0x0000_0000, // s_mov_b32 s24, 0
        0xBE99_0B81, // s_brev_b32 s25, 1 (bvh::BOX_SORT)
        0xBE9A_03C1, // s_mov_b32 s26, -1
        0xBE9B_03FF,
        0x8900_03FF, // s_mov_b32 s27, 0x890003ff
        0xBE94_037E, // s_mov_b32 s20, exec_lo
        0x7DAA_2280, // v_cmpx_ne_u32 exec_lo, 0, v17
    ]);
    let rsrc = 24u32;
    let first = 0x0000_0D01 | (rsrc >> 2) << 16;
    if wide {
        // image_bvh64_intersect_ray v[13:16], [v1 .. v12], s[24:27]
        w.extend([0xF19C_9F07, first, 0x0504_0302, 0x0908_0706, 0x000C_0B0A]);
    } else {
        // image_bvh_intersect_ray v[13:16], [v1, v3 .. v12], s[24:27]
        w.extend([0xF198_9F07, first, 0x0605_0403, 0x0A09_0807, 0x0000_0C0B]);
    }
    w.extend([
        0xBEFE_0314, // s_mov_b32 exec_lo, s20
        0x342A_0084, // v_lshlrev_b32 v21, 4, v0
        0xE078_1000,
        0x8003_0D15, // buffer_store_dwordx4 v[13:16], v21, s[12:15], 0 offen
        0xBF81_0000, // s_endpgm
    ]);
    w
}

fn synthetic_native(words: &[u32]) -> NativeProgram {
    let table = |kind, at| UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords: at,
        lower_bound: 0,
        stride: 4,
        dwords: 4,
        user_data: 4,
        slot: 1,
    };
    NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 22,
        layout: vec![
            RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
            RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 4,
                slot: 1,
            },
        ],
        used: vec![table(ResourceType::Srv, 0), table(ResourceType::Uav, 8)],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1,
            threads: [THREADS, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

fn lowered(words: &[u32]) -> lower::Lowered {
    let native = synthetic_native(words);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resources");
    let io = io::raise(&p, &native).expect("io::raise");
    let l = lower::lower(&lower::Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    })
    .expect("lowered");
    assert!(l.ray_queries.tlas_srvs.is_empty() || l.ray_queries.lifted() > 0);
    l
}

#[test]
fn a_node_test_outside_a_traversal_loop_falls_back_to_miss_and_says_why() {
    let words = single_bvh_program(true);
    let walk = {
        let _g = HwRt::on(false);
        let _m = Miss::set(false);
        lowered(&words)
    };
    assert_eq!(
        walk.ray_queries,
        super::RayQueries::default(),
        "nothing is counted when HW RT is off"
    );
    assert!(
        walk.root_srvs.contains(&SLOT_MEMORY),
        "software walk reads title memory when bvh_miss is explicitly off"
    );

    let on = {
        let _g = HwRt::on(true);
        lowered(&words)
    };
    assert_eq!(on.ray_queries.found, [1, 0], "the one bvh64 site is found");
    assert_eq!(on.ray_queries.lifted, [0, 0], "and not lifted");
    assert!(on.ray_queries.tlas_srvs.is_empty());
    let why = on.ray_queries.why.as_deref().expect("a skip reason");
    assert!(why.contains("not inside a natural loop"), "{why}");
    assert!(
        !on.root_srvs.contains(&SLOT_MEMORY) && !on.root_uavs.contains(&SLOT_FAULTS),
        "fallback miss form binds neither SLOT_MEMORY nor SLOT_FAULTS"
    );

    let missed = {
        let _g = HwRt::on(false);
        let _m = Miss::set(true);
        lowered(&words)
    };
    assert_ne!(missed.dxil, walk.dxil, "the miss form differs from the full software walk");
    assert_eq!(on.dxil, missed.dxil, "unlifted HW RT falls back to the miss form");
}

#[test]
fn with_hw_rt_lift_0_the_program_is_the_fallback_miss_form() {
    for wide in [true, false] {
        let words = single_bvh_program(wide);
        let missed = {
            let _g = HwRt::on(false);
            let _m = Miss::set(true);
            lowered(&words).dxil
        };
        let unlifted = {
            let _g = HwRt::on(true);
            let old = TEST_HW_RT_LIFT.replace(Some(false));
            let out = lowered(&words);
            TEST_HW_RT_LIFT.set(old);
            out
        };
        assert_eq!(unlifted.ray_queries.lifted, [0, 0], "wide={wide}: nothing lifted");
        assert!(unlifted.ray_queries.tlas_srvs.is_empty(), "wide={wide}: no TLAS bound");
        assert_eq!(unlifted.dxil, missed, "wide={wide}: matches the fallback miss form");
    }
}

#[test]
fn with_hw_rt_enabled_fallback_misses_even_when_bvh_miss_is_disabled() {
    for wide in [true, false] {
        let words = single_bvh_program(wide);
        let walk = {
            let _g = HwRt::on(false);
            let _m = Miss::set(false);
            lowered(&words).dxil
        };
        let missed = {
            let _g = HwRt::on(false);
            let _m = Miss::set(true);
            lowered(&words).dxil
        };
        let _m = Miss::set(false);
        let _g = HwRt::on(true);
        assert!(super::bvh_miss(), "wide={wide}: HW RT always forces bvh_miss");
        let fallback = lowered(&words);
        assert_eq!(fallback.ray_queries.lifted, [0, 0], "wide={wide}: not lifted");
        assert_ne!(fallback.dxil, walk, "wide={wide}: does not emit software walk");
        assert_eq!(fallback.dxil, missed, "wide={wide}: emits miss form");
    }
}

#[test]
fn a_node_test_of_the_32_bit_form_alone_is_not_lifted_either() {
    let words = single_bvh_program(false);
    let _g = HwRt::on(true);
    let out = lowered(&words);
    assert_eq!(out.ray_queries.found, [0, 1]);
    assert_eq!(out.ray_queries.lifted, [0, 0]);
    assert!(out.ray_queries.why.is_some());
}

/// A compute shader shaped like `emit_ray_query`: handle allocated in the entry
/// block, `TraceRayInline` on the TLAS at [`SLOT_RTAS`], a `Proceed` loop
/// committing non-opaque triangles, and committed state getters stored to `u0`.
fn ray_query_program() -> HostShader {
    let mut s = Shader::new(false);
    s.threads = Some([32, 1, 1]);
    let entry = s.entry;
    let tlas = s.rtas_handle(SLOT_RTAS);
    let uav = s.root_uav_handle(0);
    let rq = s.allocate_ray_query(entry, 0);
    let zero = s.m.i32(0);
    let mask = s.m.i32(0xFF);
    let f = |s: &mut Shader, x: f32| s.m.f32(x.to_bits());
    let (ox, oy, oz) = (f(&mut s, 0.25), f(&mut s, 0.25), f(&mut s, -2.0));
    let (dx, dy, dz) = (f(&mut s, 0.0), f(&mut s, 0.0), f(&mut s, 1.0));
    let (tmin, tmax) = (f(&mut s, 0.001), f(&mut s, 100.0));
    s.ray_query_trace_inline(entry, rq, tlas, zero, mask, [ox, oy, oz], tmin, [dx, dy, dz], tmax);
    let (head, body, commit, latch, done) = (
        s.m.new_block(),
        s.m.new_block(),
        s.m.new_block(),
        s.m.new_block(),
        s.m.new_block(),
    );
    s.m.terminate(entry, Term::Br(head));
    let more = s.ray_query_proceed(head, rq);
    s.m.terminate(head, Term::CondBr(more, body, done));
    let kind = s.ray_query_state_i32(body, rq, rq_op::CANDIDATE_TYPE);
    let triangle = s.m.cmp(body, pred::EQ, kind, zero);
    s.m.terminate(body, Term::CondBr(triangle, commit, latch));
    s.ray_query_commit_non_opaque(commit, rq);
    s.m.terminate(commit, Term::Br(latch));
    s.m.terminate(latch, Term::Br(head));
    let i32t = s.t.i32;
    let void = s.t.void;
    let status = s.ray_query_state_i32(done, rq, rq_op::COMMITTED_STATUS);
    let t = s.ray_query_state_f32(done, rq, rq_op::COMMITTED_RAY_T);
    let t = s.m.cast(done, Cast::Bitcast, t, i32t);
    let u = s.ray_query_state_vec_f32(done, rq, rq_op::COMMITTED_TRIANGLE_BARYCENTRICS, 0);
    let u = s.m.cast(done, Cast::Bitcast, u, i32t);
    let front = s.ray_query_state_i1(done, rq, rq_op::COMMITTED_TRIANGLE_FRONT_FACE);
    let front = s.m.cast(done, Cast::ZExt, front, i32t);
    let instance = s.ray_query_state_i32(done, rq, rq_op::COMMITTED_INSTANCE_ID);
    let row = s.ray_query_state_matrix_f32(done, rq, rq_op::COMMITTED_OBJ_TO_WORLD_3X4, 0, 3);
    let row = s.m.cast(done, Cast::Bitcast, row, i32t);
    let undef = s.m.undef(i32t);
    let (mask4, align) = (s.m.i8(15), s.m.i32(4));
    let (at0, at16) = (s.m.i32(0), s.m.i32(16));
    s.op(
        done,
        "rawBufferStore.i32",
        Attr::NoUnwind,
        void,
        140,
        &[uav, at0, undef, status, t, u, front, mask4, align],
    );
    s.op(
        done,
        "rawBufferStore.i32",
        Attr::NoUnwind,
        void,
        140,
        &[uav, at16, undef, instance, row, zero, zero, mask4, align],
    );
    s.m.terminate(done, Term::Ret);
    HostShader {
        stage: HwStage::Cs,
        dxil: s.finish(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: vec![SLOT_RTAS],
        root_uavs: vec![0],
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

#[test]
fn a_ray_query_program_declares_inline_ray_tracing() {
    let cs = ray_query_program();
    let c = crate::dxbc::Container::parse(&cs.dxil).expect("a container");
    let sfi0 = c.part(crate::dxbc::FourCC(*b"SFI0")).expect("SFI0");
    let features = u64::from_le_bytes(sfi0.data[..8].try_into().expect("8 bytes"));
    assert_ne!(features & 0x10_0000, 0, "SFI0 declares Raytracing_Tier_1_1");
}

#[test]
fn a_ray_query_program_validates_and_makes_a_pipeline_on_host() {
    let mut cs = ray_query_program();
    match validator::Validator::load(validator::Validator::default_path().as_deref()) {
        Ok(mut v) => v
            .validate(&mut cs.dxil)
            .expect("dxil.dll accepts the RayQuery program"),
        Err(e) => eprintln!("no dxil.dll ({e}): not validated"),
    }
    #[cfg(feature = "host")]
    {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_FEATURE_D3D12_OPTIONS5, D3D12_FEATURE_DATA_D3D12_OPTIONS5,
            D3D12_RAYTRACING_TIER_1_1,
        };
        let host = match super::host::Host::new() {
            Ok(h) => h,
            Err(e) => {
                eprintln!("no D3D12 host device ({e}): pipeline not made");
                return;
            }
        };
        let mut o5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        // SAFETY: the query writes the structure of the given size.
        let tier = unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS5,
                (&raw mut o5).cast(),
                size_of_val(&o5) as u32,
            )
        }
        .is_ok()
            && o5.RaytracingTier.0 >= D3D12_RAYTRACING_TIER_1_1.0;
        if !tier {
            eprintln!("D3D12 host without DXR 1.1 here: pipeline not made");
            return;
        }
        host.compute_pipeline(&cs)
            .expect("a compute pipeline with the structure as root SRV");
    }
}

#[test]
fn hwrt_min_t_defaults_on_unless_zero() {
    use std::ffi::OsStr;
    assert!(super::hwrt_min_t_for(None, None), "unset defaults to on");
    assert!(!super::hwrt_min_t_for(Some(OsStr::new("0")), None));
    assert!(!super::hwrt_min_t_for(Some(OsStr::new(" 0 ")), None));
    assert!(!super::hwrt_min_t_for(None, Some(OsStr::new("0"))));
    assert!(super::hwrt_min_t_for(Some(OsStr::new("1")), None));
    assert!(super::hwrt_min_t_for(None, Some(OsStr::new("1"))));
    assert!(
        super::hwrt_min_t_for(Some(OsStr::new("1")), Some(OsStr::new("0"))),
        "XIAOHU_HWRT_MIN_T takes precedence over VICTORY_HWRT_MIN_T"
    );
    assert!(
        !super::hwrt_min_t_for(Some(OsStr::new("0")), Some(OsStr::new("1"))),
        "XIAOHU_HWRT_MIN_T=0 overrides VICTORY_HWRT_MIN_T=1"
    );
}

/// `TEST_SHADE` scoped to this test thread.
struct Shade(Option<bool>);

impl Shade {
    fn set(on: bool) -> Self {
        Self(lower::intersect::TEST_SHADE.replace(Some(on)))
    }
}

impl Drop for Shade {
    fn drop(&mut self) {
        lower::intersect::TEST_SHADE.set(self.0);
    }
}

#[test]
fn bvh_miss_shade_defaults_off_opt_in_when_hw_rt_off_and_always_off_when_hw_rt_on() {
    use std::ffi::OsStr;
    // Strictly opt-in: default OFF when unset or anything other than "1".
    assert!(!lower::intersect::bvh_miss_shade_for(false, None, None));
    assert!(!lower::intersect::bvh_miss_shade_for(false, Some(OsStr::new("0")), None));
    assert!(!lower::intersect::bvh_miss_shade_for(false, Some(OsStr::new(" 0 ")), None));
    assert!(!lower::intersect::bvh_miss_shade_for(false, None, Some(OsStr::new("0"))));
    assert!(!lower::intersect::bvh_miss_shade_for(false, Some(OsStr::new("true")), None));
    // Opt-in via "1" when HW RT is off, with XIAOHU taking precedence over VICTORY.
    assert!(lower::intersect::bvh_miss_shade_for(false, Some(OsStr::new("1")), None));
    assert!(lower::intersect::bvh_miss_shade_for(false, Some(OsStr::new(" 1 ")), None));
    assert!(lower::intersect::bvh_miss_shade_for(false, None, Some(OsStr::new("1"))));
    assert!(lower::intersect::bvh_miss_shade_for(false, Some(OsStr::new("1")), Some(OsStr::new("0"))));
    assert!(!lower::intersect::bvh_miss_shade_for(false, Some(OsStr::new("0")), Some(OsStr::new("1"))));
    // Always OFF whenever hardware ray tracing is enabled, even with "1".
    assert!(!lower::intersect::bvh_miss_shade_for(true, None, None));
    assert!(!lower::intersect::bvh_miss_shade_for(true, Some(OsStr::new("1")), Some(OsStr::new("1"))));
}

#[test]
fn bvh_miss_shade_occludes_shadow_containers_only_when_opt_in_and_hw_rt_off() {
    assert!(lower::intersect::occlusion_program(b"prefix_CS_RaytraceShadows_Mixed_suffix"));
    assert!(!lower::intersect::occlusion_program(b"prefix_CS_RayPrePass_Opaque_SSR"));

    let shadow_bytes = b"CS_RaytraceShadows_Mixed";
    for wide in [true, false] {
        let words = single_bvh_program(wide);
        let plain_miss = {
            let _g = HwRt::on(false);
            let _m = Miss::set(true);
            lowered(&words)
        };
        let default_off = {
            let _g = HwRt::on(false);
            let _m = Miss::set(true);
            let _s = Shade::set(false);
            let _occ = lower::intersect::with_program(shadow_bytes);
            lowered(&words)
        };
        let mut shaded = {
            let _g = HwRt::on(false);
            let _m = Miss::set(true);
            let _s = Shade::set(true);
            let _occ = lower::intersect::with_program(shadow_bytes);
            lowered(&words)
        };
        let non_shadow = {
            let _g = HwRt::on(false);
            let _m = Miss::set(true);
            let _s = Shade::set(true);
            let _occ = lower::intersect::with_program(b"CS_RayPrePass_Opaque");
            lowered(&words)
        };
        let hw_rt_shadow = {
            let _g = HwRt::on(true);
            let _s = Shade::set(true);
            let _occ = lower::intersect::with_program(shadow_bytes);
            lowered(&words)
        };
        assert_eq!(default_off.dxil, plain_miss.dxil, "wide={wide}: default OFF emits plain miss");
        assert_ne!(shaded.dxil, plain_miss.dxil, "wide={wide}: opt-in shadow program uses occluded fallback");
        assert!(!shaded.root_srvs.contains(&SLOT_MEMORY), "wide={wide}: reads no title memory");
        assert!(!shaded.root_uavs.contains(&SLOT_FAULTS), "wide={wide}: records no faults");
        assert_eq!(non_shadow.dxil, plain_miss.dxil, "wide={wide}: non-shadow container still misses");
        assert_eq!(hw_rt_shadow.dxil, plain_miss.dxil, "wide={wide}: HW RT forces bvh_miss_shade off");
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            v.validate(&mut shaded.dxil)
                .unwrap_or_else(|e| panic!("wide={wide}: shaded DXIL invalid: {e}"));
        }
    }
}

/// Synthetic compute shader that dynamically loads a 4-dword descriptor from
/// the view heap (`RootType::Heap`, `s[6:7]`) at `s0 << 5` and reads its low
/// two dwords (`s28`, `s29`) as numbers, optionally with an `image_bvh` test
/// (`with_bvh = true`, mirroring `CS_TraceShadowRays_*`).
fn heap_descriptor_address_program(with_bvh: bool) -> (NativeProgram, Vec<u32>) {
    let mut w = vec![
        0xBE85_0380, // s_mov_b32 s5, 0 (table base hi)
        0xBE87_0380, // s_mov_b32 s7, 0 (view heap base hi)
        0xF408_0202,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5], 0x0
        0xF408_0302,
        0xFA00_0020, // s_load_dwordx4 s[12:15], s[4:5], 0x20
        0x8F15_8500, // s_lshl_b32 s21, s0, 5 (dynamic heap slot * 32)
        0xF408_0703,
        0x2A00_0000, // s_load_dwordx4 s[28:31], s[6:7], s21
        0x3428_0086, // v_lshlrev_b32 v20, 6, v0
        0xE038_1000,
        0x8002_0114, // buffer_load_dwordx4 v[1:4], v20, s[8:11], 0 offen
        0xE038_1010,
        0x8002_0514, // buffer_load_dwordx4 v[5:8], v20, s[8:11], 0 offen offset:16
        0xE038_1020,
        0x8002_0914, // buffer_load_dwordx4 v[9:12], v20, s[8:11], 0 offen offset:32
        0xE030_1030,
        0x8002_1114, // buffer_load_dword v17, v20, s[8:11], 0 offen offset:48
    ];
    for k in 0..4u32 {
        w.push(0x7E00_0200 | (13 + k) << 17 | (0x81 + k));
    }
    if with_bvh {
        w.extend([
            0xBE98_03FF,
            0x0000_0000, // s_mov_b32 s24, 0
            0xBE99_0B81, // s_brev_b32 s25, 1 (bvh::BOX_SORT)
            0xBE9A_03C1, // s_mov_b32 s26, -1
            0xBE9B_03FF,
            0x8900_03FF, // s_mov_b32 s27, 0x890003ff
            0xBE94_037E, // s_mov_b32 s20, exec_lo
            0x7DAA_2280, // v_cmpx_ne_u32 exec_lo, 0, v17
            // image_bvh64_intersect_ray v[13:16], [v1..v12], s[24:27]
            0xF19C_9F07,
            0x0006_0D01,
            0x0504_0302,
            0x0908_0706,
            0x000C_0B0A,
            0xBEFE_0314, // s_mov_b32 exec_lo, s20
        ]);
    }
    w.extend([
        0x7E1A_021C, // v_mov_b32 v13, s28 (read heap descriptor dword 0 as data)
        0x7E1C_021D, // v_mov_b32 v14, s29 (read heap descriptor dword 1 as data)
        0x342A_0084, // v_lshlrev_b32 v21, 4, v0
        0xE078_1000,
        0x8003_0D15, // buffer_store_dwordx4 v[13:16], v21, s[12:15], 0 offen
        0xBF81_0000, // s_endpgm
    ]);
    let mut native = synthetic_native(&w);
    native.layout.push(RootParam {
        root: RootType::ResourceHeap,
        table_offset_dwords: 0,
        sgprs: 1,
        base_register: 0,
        user_data: 6,
        slot: 0,
    });
    (native, w)
}

fn try_lower_native(native: &NativeProgram, measured: bool) -> Result<lower::Lowered, crate::ShaderError> {
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resources");
    let io = io::raise(&p, native).expect("io::raise");
    let parts = lower::Parts {
        native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    };
    if measured {
        lower::with_measured_descriptors(|| lower::lower(&parts))
    } else {
        lower::lower(&parts)
    }
}

#[test]
fn heap_structure_descriptor_only_data_resolves_only_on_retry_with_hw_rt_off_and_bvh_miss() {
    let (bvh_native, _) = heap_descriptor_address_program(true);
    let (plain_native, _) = heap_descriptor_address_program(false);
    let expect_only_data = |res: Result<lower::Lowered, crate::ShaderError>, ctx: &str| match res {
        Err(crate::ShaderError::Unsupported { what, .. }) if what == lower::ONLY_DATA => {}
        Err(other) => panic!("{ctx}: expected ONLY_DATA, got {other:?}"),
        Ok(_) => panic!("{ctx}: expected ONLY_DATA, but lowering succeeded"),
    };

    // First pass (MEASURED=false) always refuses with ONLY_DATA so already-translating
    // programs never change a single byte.
    {
        let _g = HwRt::on(false);
        let _m = Miss::set(true);
        expect_only_data(try_lower_native(&bvh_native, false), "first pass");
    }

    // Retry (MEASURED=true) under !hw_rt && bvh_miss translates cleanly on both
    // 32-lane (NVIDIA) and 16-lane-min (Intel Arc) hosts.
    for min_lanes in [32u32, 16u32] {
        let _g = HwRt::on(false);
        let _m = Miss::set(true);
        let prev_min = lower::TEST_HOST_MIN_WAVE.replace(Some(min_lanes));
        let res = try_lower_native(&bvh_native, true);
        lower::TEST_HOST_MIN_WAVE.set(prev_min);
        let mut l = res.unwrap_or_else(|e| panic!("min_lanes={min_lanes}: expected Ok, got {e}"));
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            v.validate(&mut l.dxil)
                .unwrap_or_else(|e| panic!("min_lanes={min_lanes}: invalid DXIL: {e}"));
        }
    }

    // Under hw_rt=true, still refuses with ONLY_DATA so RT-on .interface
    // replacements keep their unchanged path.
    {
        let _g = HwRt::on(true);
        let _m = Miss::set(true);
        expect_only_data(try_lower_native(&bvh_native, true), "hw_rt=true");
    }

    // Under bvh_miss=false, still refuses with ONLY_DATA.
    {
        let _g = HwRt::on(false);
        let _m = Miss::set(false);
        expect_only_data(try_lower_native(&bvh_native, true), "bvh_miss=false");
    }

    // A non-BVH shader reading a heap descriptor as data still refuses with ONLY_DATA.
    {
        let _g = HwRt::on(false);
        let _m = Miss::set(true);
        expect_only_data(try_lower_native(&plain_native, true), "non-BVH shader");
    }
}
