//! Clean-room structural tests for shader translation fixes:
//! - `v_mul_legacy_f32` and `v_cube*_f32` denormal-as-zero lowering
//! - Double back-edge `LaneExit::Branch` loop counter guarding
//! - Structural POPS / ROV support (`SPI_SHADER_PGM_RSRC2_PS` bit 25 + `DB_SHADER_CONTROL` bit 16)
//! - Strictly finite-only colour-MRT export scrub (`NaN -> +0.0`, `±Inf -> ±65504.0`, toggleable)
//! - 32 KiB D3D12 LDS Wave32 budget enforcement (`OWN_BARRIERS`, `local_waves`, `batch_slots`)
//! - Structural negated `ds_add[_rtn]_u32` CAS-loop lowering (`lds_exchanged_add`)
//! - Guarded `ds_read`, `ds_swizzle_b32`, and `first_thread_init`
//! - Structural path-sensitive phi liveness pruning dead `valid = 0` edges
//! - Wave64-on-Wave32 structural promotion (`wave_local`, `lane_pairs`, single-wave `widen` safety)

use super::container::SigElement;
use super::{lower, validator};
use crate::dxbc::{Container, FourCC};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{io, ir, resource, structure};

const EXEC_LO: u32 = 126;
const EXEC_HI: u32 = 127;
const CONST_0: u32 = 128;
const CONST_NEG1: u32 = 193;
const SRC_POPS_EXITING_WAVE_ID: u32 = 239;

fn vgpr(n: u32) -> u32 {
    256 + n
}
fn sop1(op: u32, sdst: u32, src0: u32) -> u32 {
    0xBE80_0000 | (sdst << 16) | (op << 8) | src0
}
fn sop2(op: u32, sdst: u32, src0: u32, src1: u32) -> u32 {
    0x8000_0000 | (op << 23) | (sdst << 16) | (src1 << 8) | src0
}
fn sopc(op: u32, src0: u32, src1: u32) -> u32 {
    0xBF00_0000 | (op << 16) | (src1 << 8) | src0
}
fn sopk(op: u32, sdst: u32, imm16: u16) -> u32 {
    0xB000_0000 | (op << 23) | (sdst << 16) | u32::from(imm16)
}
fn sopp(op: u32, imm16: i16) -> u32 {
    0xBF80_0000 | (op << 16) | u32::from(imm16 as u16)
}
fn vop1(op: u32, vdst: u32, src0: u32) -> u32 {
    0x7E00_0000 | (vdst << 17) | (op << 9) | src0
}
fn vop2(op: u32, vdst: u32, src0: u32, vsrc1: u32) -> u32 {
    (op << 25) | (vdst << 17) | (vsrc1 << 9) | src0
}
fn vopc(op: u32, src0: u32, vsrc1: u32) -> u32 {
    0x7C00_0000 | (op << 17) | (vsrc1 << 9) | src0
}
fn vop3(op: u32, vdst: u32, src0: u32, src1: u32, src2: u32) -> [u32; 2] {
    [
        0xD400_0000 | (op << 16) | vdst,
        (src2 << 18) | (src1 << 9) | src0,
    ]
}
fn ds_inst(op: u32, vdst: u32, vaddr: u32, vdata0: u32, vdata1: u32, off0: u8, off1: u8) -> [u32; 2] {
    [
        0xD800_0000 | (op << 18) | (u32::from(off1) << 8) | u32::from(off0),
        (vdst << 24) | (vdata1 << 16) | (vdata0 << 8) | vaddr,
    ]
}
fn exp_inst(target: u32, en: u32, done: bool, vm: bool, v: [u32; 4]) -> [u32; 2] {
    [
        0xF800_0000
            | (u32::from(vm) << 12)
            | (u32::from(done) << 11)
            | (target << 4)
            | (en & 0xF),
        (v[3] << 24) | (v[2] << 16) | (v[1] << 8) | v[0],
    ]
}
fn buffer_store_dword(vdata: u32, vaddr: u32, srsrc: u32) -> [u32; 2] {
    [
        0xE070_1000, // buffer_store_dword ... offen offset:0
        (CONST_0 << 24) | ((srsrc >> 2) << 16) | (vdata << 8) | vaddr,
    ]
}
fn buffer_store_dwordx4(vdata: u32, vaddr: u32, srsrc: u32) -> [u32; 2] {
    [
        0xE078_1000, // buffer_store_dwordx4 ... offen offset:0
        (CONST_0 << 24) | ((srsrc >> 2) << 16) | (vdata << 8) | vaddr,
    ]
}
fn buffer_load_dword(vdst: u32, vaddr: u32, srsrc: u32) -> [u32; 2] {
    [
        0xE030_1000, // buffer_load_dword ... offen offset:0
        (CONST_0 << 24) | ((srsrc >> 2) << 16) | (vdst << 8) | vaddr,
    ]
}

struct HostWave(Option<u32>);
impl HostWave {
    fn set(w: u32) -> Self {
        Self(lower::TEST_HOST_WAVE.replace(Some(w)))
    }
}
impl Drop for HostWave {
    fn drop(&mut self) {
        lower::TEST_HOST_WAVE.set(self.0);
    }
}

fn validate_dxil(dxil: &mut Vec<u8>) {
    match validator::Validator::load(validator::Validator::default_path().as_deref()) {
        Ok(mut v) => v.validate(dxil).expect("dxil.dll accepts emitted DXIL"),
        Err(e) => eprintln!("no dxil.dll ({e}): skipped validation"),
    }
}

fn empty_container() -> Container<'static> {
    Container {
        digest: [0; 16],
        version: (1, 0),
        size: 0,
        parts: Vec::new(),
        raw: &[],
    }
}

/// Standard compute native setup: s[0..3] root constants, s[4] table with SRV @0 and UAV @8.
fn cs_native(words: &[u32], wave64: bool, threads: [u32; 3], lds_bytes: u32) -> NativeProgram {
    assert_eq!(lds_bytes % 512, 0);
    let lds_blocks = lds_bytes / 512;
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
        wave64,
        vgprs: 24,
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
            rsrc2: (5 << 1) | (lds_blocks << 15),
            threads,
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

/// Preamble loading SRV descriptor into s[8:11] and UAV descriptor into s[12:15].
fn load_srv_uav() -> Vec<u32> {
    vec![
        sop1(0x03, 5, CONST_0), // s_mov_b32 s5, 0
        0xF408_0202,
        0xFA00_0000, // s_load_dwordx4 s[8:11], s[4:5], 0x0
        0xF408_0302,
        0xFA00_0020, // s_load_dwordx4 s[12:15], s[4:5], 0x20
    ]
}

fn lower_native(native: &NativeProgram, outputs: Vec<SigElement>) -> Result<lower::Lowered, crate::ShaderError> {
    let p = ir::build(&native.code, native.wave64, native.vgprs)?;
    let st = structure::structure(&p)?;
    let res = resource::track(&p, &native.layout, native.stage, Some(&st))?;
    let io = io::raise(&p, native)?;
    lower::lower(&lower::Parts {
        native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs,
        prims: Vec::new(),
        mesh_stride: 0,
    })
}

fn ps_native(words: &[u32], rsrc2: u32, db_shader_control: u32) -> NativeProgram {
    NativeProgram {
        stage: HwStage::Ps,
        wave64: false,
        vgprs: 16,
        layout: vec![RootParam {
            root: RootType::Constants,
            table_offset_dwords: 0,
            sgprs: 4,
            base_register: 0,
            user_data: 0,
            slot: 0,
        }],
        used: Vec::new(),
        io: StageIo::Ps {
            inputs: Vec::new(),
            input_addr: 0,
            rsrc2,
            db_shader_control,
            patches: Vec::new(),
        },
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

fn sv_target(cols: u8, comp: u8) -> SigElement {
    SigElement {
        name: "SV_Target".into(),
        index: 0,
        kind: 16,
        comp,
        interp: 0,
        row: Some(0),
        col: 0,
        cols,
        usage: 0,
        half: false,
    }
}

fn sv_depth() -> SigElement {
    SigElement {
        name: "SV_Depth".into(),
        index: 0,
        kind: 17,
        comp: 9,
        interp: 0,
        row: None,
        col: 0,
        cols: 1,
        usage: 0,
        half: false,
    }
}

#[test]
fn v_mul_legacy_f32_flushes_denormals_and_validates() {
    let _hw = HostWave::set(32);
    let mut w = load_srv_uav();
    w.push(vop2(0x1A, 10, CONST_0 + 2, 0)); // v_lshlrev_b32 v10, 2, v0
    w.extend(buffer_load_dword(1, 10, 8)); // v1 = srv[tid]
    w.push(vop2(0x1A, 11, CONST_0 + 3, 0)); // v_lshlrev_b32 v11, 3, v0
    w.extend(buffer_load_dword(2, 11, 8)); // v2 = srv[2*tid]
    w.push(vop2(0x07, 3, vgpr(1), 2)); // v_mul_legacy_f32 v3, v1, v2
    w.extend(buffer_store_dword(3, 10, 12));
    w.push(sopp(0x01, 0)); // s_endpgm

    let native = cs_native(&w, false, [32, 1, 1], 0);
    let mut lowered = lower_native(&native, Vec::new()).expect("v_mul_legacy_f32 lowers");
    validate_dxil(&mut lowered.dxil);
}

#[test]
fn v_cube_ops_flush_denormals_and_validate() {
    let _hw = HostWave::set(32);
    let mut w = load_srv_uav();
    w.push(vop2(0x1A, 10, CONST_0 + 4, 0)); // v_lshlrev_b32 v10, 4, v0
    w.extend(buffer_load_dword(1, 10, 8));
    w.extend(buffer_load_dword(2, 10, 8));
    w.extend(buffer_load_dword(3, 10, 8));
    w.extend(vop3(0x144, 4, vgpr(1), vgpr(2), vgpr(3))); // v_cubeid_f32
    w.extend(vop3(0x145, 5, vgpr(1), vgpr(2), vgpr(3))); // v_cubesc_f32
    w.extend(vop3(0x146, 6, vgpr(1), vgpr(2), vgpr(3))); // v_cubetc_f32
    w.extend(vop3(0x147, 7, vgpr(1), vgpr(2), vgpr(3))); // v_cubema_f32
    w.extend(buffer_store_dwordx4(4, 10, 12));
    w.push(sopp(0x01, 0)); // s_endpgm

    let native = cs_native(&w, false, [32, 1, 1], 0);
    let mut lowered = lower_native(&native, Vec::new()).expect("v_cube*_f32 lowers");
    validate_dxil(&mut lowered.dxil);
}

#[test]
fn double_back_edge_branch_guards_both_edges_and_validates() {
    let _hw = HostWave::set(32);
    // Outer header (b1): s16 += 1
    // Inner header (b2): s17 += 1; s_cmp_lt_u32 s17, s0;
    //   if scc1 -> b2 (inner back-edge), else fall through to b3
    // b3: s_cmp_lt_u32 s16, s1;
    //   wait: to get BOTH taken and not_taken as back-edges from ONE block:
    //   b1 (outer header): s16 += 1; s_cmp_ge_u32 s16, s1; s_cbranch_scc1 exit
    //   b2 (inner header): s17 += 1; s_cmp_lt_u32 s17, s0; s_cbranch_scc1 b2; (fallthrough? no!)
    //   Actually in b2: if s_cmp_lt_u32 s17, s0; s_cbranch_scc1 b2 (taken=b2), else s_branch b1
    //   Wait: `s_cbranch_scc1` falls through to the next instruction, so a direct double back-edge
    //   happens when b1 is the outer header right after b2, OR b2 jumps back to b1 via fallthrough
    //   Wait: in CFG, `taken` and `not_taken` of b2 are BOTH back-edges if b2's fallthrough IS b1
    //   and b2's taken target IS b2 (so entry jumps into b2? No: b0 -> b1 -> b2, where b1 is
    //   before b2 in RPO, and b2 branches to b2 on taken and... fallthrough is always AFTER b2 in
    //   machine code, UNLESS b1 is placed AFTER b2 in machine code while b0 jumps to b1 first!).
    //
    // Layout in machine code:
    //   0: b0 (entry): load descriptors, init s16=0, s17=0, s_branch -> b1 (outer header)
    //   L_inner (b2): s17 += 1; s_cmp_lt_u32 s17, s0; s_cbranch_scc1 L_inner
    //                 (fallthrough IS L_outer == b1! Both taken=b2 and not_taken=b1 have rpo <= rpo[b2]!)
    //   L_outer (b1): s16 += 1; s_cmp_lt_u32 s16, s1; s_cbranch_scc1 L_inner
    //   L_exit  (b3): store s17 to uav; s_endpgm
    let mut w = load_srv_uav();
    w.push(sop1(0x03, 16, CONST_0)); // s16 = 0
    w.push(sop1(0x03, 17, CONST_0)); // s17 = 0
    let br_to_outer = w.len();
    w.push(0); // placeholder: s_branch L_outer

    let l_inner = w.len();
    w.push(sop2(0x00, 17, 17, CONST_0 + 1)); // s_add_u32 s17, s17, 1
    w.push(sopc(0x0A, 17, 0)); // s_cmp_lt_u32 s17, s0
    let br_inner = w.len();
    w.push(sopp(0x05, (l_inner as isize - (br_inner as isize + 1)) as i16)); // s_cbranch_scc1 L_inner

    let l_outer = w.len();
    w[br_to_outer] = sopp(0x02, (l_outer as isize - (br_to_outer as isize + 1)) as i16);
    w.push(sop2(0x00, 16, 16, CONST_0 + 1)); // s_add_u32 s16, s16, 1
    w.push(sopc(0x0A, 16, 1)); // s_cmp_lt_u32 s16, s1
    let br_outer = w.len();
    w.push(sopp(0x05, (l_inner as isize - (br_outer as isize + 1)) as i16)); // s_cbranch_scc1 L_inner

    w.push(vop1(0x01, 1, 17)); // v_mov_b32 v1, s17
    w.push(vop2(0x1A, 10, CONST_0 + 2, 0)); // v_lshlrev_b32 v10, 2, v0
    w.extend(buffer_store_dword(1, 10, 12));
    w.push(sopp(0x01, 0)); // s_endpgm

    let native = cs_native(&w, false, [32, 1, 1], 0);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    // Verify the CFG actually contains a block where BOTH taken and not_taken are distinct back-edges.
    let order = ir::reverse_postorder(&p.blocks);
    let mut rpo = vec![usize::MAX; p.blocks.len()];
    for (i, &b) in order.iter().enumerate() {
        rpo[b] = i;
    }
    let has_double_back = p.blocks.iter().enumerate().any(|(b, blk)| {
        matches!(
            blk.exit,
            ir::Exit::Branch { taken, not_taken }
                if taken != not_taken && rpo[taken] <= rpo[b] && rpo[not_taken] <= rpo[b]
        )
    });
    assert!(has_double_back, "test CFG must exercise a double back-edge branch");

    let mut lowered = lower_native(&native, Vec::new()).expect("double back-edge lowers");
    validate_dxil(&mut lowered.dxil);
}

#[test]
fn pops_rov_pixel_shader_lowers_with_ordered_views_and_rejects_without_flag() {
    let _hw = HostWave::set(32);
    // RDNA2 POPS wait loop reading collision wave-id in s5 (`user_sgprs == 5`, after s[0..3]
    // constants + s[4] table) and `src_pops_exiting_wave_id` (const 239), followed by
    // `s_setreg_b32 hwreg(HW_REG_POPS_PACKER)`, an ordered UAV store, `s_sendmsg(MSG_ORDERED_PS_DONE)`,
    // color export, and `s_endpgm_ordered_ps_done`.
    let mut w = Vec::new();
    w.push(sopc(0x0D, 5, CONST_0 + 31)); // s_bitcmp1_b32 s5, 31
    let br_skip = w.len();
    w.push(0); // placeholder: s_cbranch_scc0 L_body
    let l_wait = w.len();
    w.push(sopc(0x06, 5, SRC_POPS_EXITING_WAVE_ID)); // s_cmp_eq_u32 s5, src_pops_exiting_wave_id
    w.push(sopp(0x0E, 1)); // s_sleep 1
    let br_wait = w.len();
    w.push(sopp(0x04, (l_wait as isize - (br_wait as isize + 1)) as i16)); // s_cbranch_scc0 L_wait
    let l_body = w.len();
    w[br_skip] = sopp(0x04, (l_body as isize - (br_skip as isize + 1)) as i16);
    w.push(sopk(0x13, 5, 25)); // s_setreg_b32 hwreg(HW_REG_POPS_PACKER), s5
    // Load UAV descriptor from table s4 into s[12:15] and store v0 at offset 0 (ROV!)
    w.push(sop1(0x03, 7, CONST_0)); // s_mov_b32 s7, 0
    w.push(sop1(0x03, 6, 4)); // s_mov_b32 s6, s4
    w.extend([0xF408_0303, 0xFA00_0000]); // s_load_dwordx4 s[12:15], s[6:7], 0x0
    w.push(vop1(0x01, 0, 0)); // v_mov_b32 v0, s0
    w.push(vop1(0x01, 1, 1)); // v_mov_b32 v1, s1
    w.push(vop1(0x01, 2, 2)); // v_mov_b32 v2, s2
    w.push(vop1(0x01, 3, 3)); // v_mov_b32 v3, s3
    w.push(vop1(0x01, 4, CONST_0)); // v_mov_b32 v4, 0
    w.extend(buffer_store_dword(0, 4, 12)); // buffer_store_dword v0, v4, s[12:15], 0 offen
    w.push(sopp(0x10, 0x0A)); // s_sendmsg sendmsg(MSG_ORDERED_PS_DONE)
    w.extend(exp_inst(0, 0xF, true, true, [0, 1, 2, 3])); // exp mrt0 v0, v1, v2, v3 done vm
    w.push(sopp(0x1E, 0)); // s_endpgm_ordered_ps_done

    let make_ps = |rsrc2: u32| NativeProgram {
        stage: HwStage::Ps,
        wave64: false,
        vgprs: 16,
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
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 4,
            dwords: 4,
            user_data: 4,
            slot: 1,
        }],
        io: StageIo::Ps {
            inputs: Vec::new(),
            input_addr: 0,
            rsrc2,
            db_shader_control: 0,
            patches: Vec::new(),
        },
        code: w.iter().flat_map(|x| x.to_le_bytes()).collect(),
    };

    // With SPI_SHADER_PGM_RSRC2_PS bit 25 (`LOAD_COLLISION_WAVEID`) + USER_SGPR = 5:
    let mut lowered = lower_native(&make_ps((1 << 25) | (5 << 1)), vec![sv_target(4, 9)])
        .expect("POPS PS lowers");
    assert!(lowered.rovs, "POPS PS with heap UAV must declare rasterizer-ordered views");
    let c = Container::parse(&lowered.dxil).expect("DXBC container");
    let sfi0 = c.part(FourCC(*b"SFI0")).expect("SFI0 part");
    let features = u64::from_le_bytes(sfi0.data[..8].try_into().expect("8 bytes"));
    assert_ne!(features & 0x1000, 0, "SFI0 must set ROVs flag (0x1000)");
    validate_dxil(&mut lowered.dxil);

    // Without POPS flags in rsrc2 or db_shader_control, reading s5 must still fail structurally.
    let err = lower_native(&make_ps(5 << 1), vec![sv_target(4, 9)])
        .err()
        .expect("non-POPS PS must reject unseeded hardware SGPR");
    assert!(
        matches!(err, crate::ShaderError::Unsupported { what, .. } if what == "a hardware SGPR input"),
        "unexpected error for non-POPS PS: {err:?}"
    );
}

struct NanScrub(Option<bool>);
impl NanScrub {
    fn set(on: bool) -> Self {
        Self(super::TEST_NAN_SCRUB.replace(Some(on)))
    }
}
impl Drop for NanScrub {
    fn drop(&mut self) {
        super::TEST_NAN_SCRUB.set(self.0);
    }
}

struct HostMinWave(Option<u32>);
impl HostMinWave {
    fn set(w: u32) -> Self {
        Self(lower::TEST_HOST_MIN_WAVE.replace(Some(w)))
    }
}
impl Drop for HostMinWave {
    fn drop(&mut self) {
        lower::TEST_HOST_MIN_WAVE.set(self.0);
    }
}

#[test]
fn color_mrt_scrub_is_finite_only_and_toggleable() {
    use std::ffi::OsStr;
    let _hw = HostWave::set(32);

    // Env toggle precedence: default ON, `"0"` disables, `XIAOHU_NAN_SCRUB` precedes `VICTORY_NAN_SCRUB`.
    assert!(super::nan_scrub_for(None, None));
    assert!(super::nan_scrub_for(Some(OsStr::new("1")), None));
    assert!(!super::nan_scrub_for(Some(OsStr::new("0")), None));
    assert!(!super::nan_scrub_for(None, Some(OsStr::new("0"))));
    assert!(super::nan_scrub_for(Some(OsStr::new("1")), Some(OsStr::new("0"))));
    assert!(!super::nan_scrub_for(Some(OsStr::new("0")), Some(OsStr::new("1"))));

    let mut w4 = vec![
        vop1(0x01, 0, 0),
        vop1(0x01, 1, 1),
        vop1(0x01, 2, 2),
        vop1(0x01, 3, 3),
    ];
    w4.extend(exp_inst(0, 0xF, true, true, [0, 1, 2, 3]));
    w4.push(sopp(0x01, 0));

    // 1. Default ON: 4-channel float SV_Target0 emits bitwise finite-only NaN/Inf scrub;
    //    4-channel uint SV_Target0 does not.
    {
        let _scrub = NanScrub::set(true);
        let mut l4_f = lower_native(&ps_native(&w4, 4 << 1, 0), vec![sv_target(4, 9)])
            .expect("4-ch float MRT lowers");
        let mut l4_u = lower_native(&ps_native(&w4, 4 << 1, 0), vec![sv_target(4, 1)])
            .expect("4-ch uint MRT lowers");
        assert!(
            l4_f.dxil.len() > l4_u.dxil.len() + 100,
            "4-ch float colour MRT must emit finite-only scrub (len {} vs uint {})",
            l4_f.dxil.len(),
            l4_u.dxil.len()
        );
        validate_dxil(&mut l4_f.dxil);
        validate_dxil(&mut l4_u.dxil);

        // 1-channel float mask MRT must NOT be scrubbed:
        let mut w1 = vec![vop1(0x01, 0, 0)];
        w1.extend(exp_inst(0, 0x1, true, true, [0, 0, 0, 0]));
        w1.push(sopp(0x01, 0));
        let mut l1_f = lower_native(&ps_native(&w1, 4 << 1, 0), vec![sv_target(1, 9)])
            .expect("1-ch float MRT lowers");
        let mut l1_u = lower_native(&ps_native(&w1, 4 << 1, 0), vec![sv_target(1, 1)])
            .expect("1-ch uint MRT lowers");
        assert!(
            l1_f.dxil.len().abs_diff(l1_u.dxil.len()) < 40,
            "1-ch float mask MRT must NOT be scrubbed (len {} vs uint {})",
            l1_f.dxil.len(),
            l1_u.dxil.len()
        );
        validate_dxil(&mut l1_f.dxil);
        validate_dxil(&mut l1_u.dxil);

        // Depth export (`exp mrtd`, target = 8) must NOT be scrubbed:
        let mut wd = vec![vop1(0x01, 0, 0)];
        wd.extend(exp_inst(8, 0x1, true, true, [0, 0, 0, 0]));
        wd.push(sopp(0x01, 0));
        let mut ld = lower_native(&ps_native(&wd, 4 << 1, 1), vec![sv_depth()])
            .expect("depth export lowers");
        assert!(
            ld.dxil.len().abs_diff(l1_u.dxil.len()) < 64,
            "depth export must NOT be scrubbed (len {} vs 1-ch uint {})",
            ld.dxil.len(),
            l1_u.dxil.len()
        );
        validate_dxil(&mut ld.dxil);
    }

    // 2. Toggle OFF (`XIAOHU_NAN_SCRUB=0` / `VICTORY_NAN_SCRUB=0`): passes through directly.
    {
        let _scrub = NanScrub::set(false);
        let mut l4_f = lower_native(&ps_native(&w4, 4 << 1, 0), vec![sv_target(4, 9)])
            .expect("4-ch float MRT lowers without scrub");
        let l4_u = lower_native(&ps_native(&w4, 4 << 1, 0), vec![sv_target(4, 1)])
            .expect("4-ch uint MRT lowers");
        assert!(
            l4_f.dxil.len().abs_diff(l4_u.dxil.len()) < 64,
            "disabled scrub should pass through directly (len {} vs uint {})",
            l4_f.dxil.len(),
            l4_u.dxil.len()
        );
        validate_dxil(&mut l4_f.dxil);
    }
}

#[test]
fn lds_32k_wave64_on_wave32_stays_within_8192_dwords_with_own_barriers() {
    let _hw = HostWave::set(32);
    // Wave64 CS with full 32 KiB (8192 dwords) LDS, allocation idiom reserving from an LDS
    // counter via `ds_add_rtn_u32`, `s_barrier`, and branched LDS write/read.
    let mut w = load_srv_uav();
    w.push(vop2(0x1A, 10, CONST_0 + 2, 0)); // v10 = tid * 4
    w.extend(buffer_load_dword(1, 10, 8)); // v1 = srv[tid]
    // Allocation idiom on LDS counter at offset 0:
    //   s16 = s_bcnt1_i32_b64 exec
    //   s17 = s_ff1_i32_b64 exec
    //   v2 = v_mbcnt_lo_u32_b32 exec_lo, 0
    //   v2 = v_mbcnt_hi_u32_b32 exec_hi, v2
    //   v3 = v_mbcnt_lo_u32_b32 -1, 0
    //   v3 = v_mbcnt_hi_u32_b32 -1, v3
    //   save exec in s[18:19]; v_cmpx_eq_u32 exec, s17, v3
    //   v4 = s16; v5 = 0; v6 = ds_add_rtn_u32 v5, v4
    //   exec = s[18:19]; s20 = v_readfirstlane_b32 v6
    //   v7 = s20 + v2
    //   s_barrier
    //   ds_write_b32 v10, v7; s_barrier; v8 = ds_read_b32 v10
    w.push(sop1(0x10, 16, EXEC_LO)); // s_bcnt1_i32_b64 s16, exec
    w.push(sop1(0x14, 17, EXEC_LO)); // s_ff1_i32_b64 s17, exec
    w.extend(vop3(0x365, 2, EXEC_LO, CONST_0, 0)); // v_mbcnt_lo_u32_b32 v2, exec_lo, 0
    w.extend(vop3(0x366, 2, EXEC_HI, vgpr(2), 0)); // v_mbcnt_hi_u32_b32 v2, exec_hi, v2
    w.extend(vop3(0x365, 3, CONST_NEG1, CONST_0, 0)); // v_mbcnt_lo_u32_b32 v3, -1, 0
    w.extend(vop3(0x366, 3, CONST_NEG1, vgpr(3), 0)); // v_mbcnt_hi_u32_b32 v3, -1, v3
    w.push(sop1(0x04, 18, EXEC_LO)); // s_mov_b64 s[18:19], exec
    w.push(vopc(0xD2, 17, 3)); // v_cmpx_eq_u32 exec, s17, v3
    w.push(vop1(0x01, 4, 16)); // v_mov_b32 v4, s16
    w.push(vop1(0x01, 5, CONST_0)); // v_mov_b32 v5, 0
    w.extend(ds_inst(0x20, 6, 5, 4, 0, 0, 0)); // ds_add_rtn_u32 v6, v5, v4
    w.push(sop1(0x04, EXEC_LO, 18)); // s_mov_b64 exec, s[18:19]
    w.push(vop1(0x02, 20, vgpr(6))); // v_readfirstlane_b32 s20, v6
    w.push(vop2(0x25, 7, 20, 2)); // v_add_nc_u32 v7, s20, v2
    w.push(sopp(0x0A, 0)); // s_barrier
    // Branched LDS store (needs `own_barriers` under `LOCAL_WAVES`)
    w.push(sop1(0x04, 22, EXEC_LO)); // s_mov_b64 s[22:23], exec
    w.push(vopc(0xD5, CONST_0, 1)); // v_cmpx_ne_u32 exec, 0, v1
    w.push(sopp(0x08, 2)); // s_cbranch_execz +2 (skips 2-dword ds_write_b32)
    w.extend(ds_inst(0x0D, 0, 10, 7, 0, 0, 0)); // ds_write_b32 v10, v7
    w.push(sop1(0x04, EXEC_LO, 22)); // s_mov_b64 exec, s[22:23]
    w.push(sopp(0x0A, 0)); // s_barrier
    w.extend(ds_inst(0x36, 8, 10, 0, 0, 0, 0)); // ds_read_b32 v8, v10
    w.extend(buffer_store_dword(8, 10, 12));
    w.push(sopp(0x01, 0)); // s_endpgm

    let native = cs_native(&w, true, [64, 1, 1], 32768);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    assert!(
        lower::wave_local(&p, &st).is_err(),
        "normal wave_local must not hijack LDS-counter shaders before OWN_BARRIERS fallback"
    );
    assert!(
        lower::with_own_barriers(|| lower::wave_local(&p, &st)).is_ok(),
        "wave_local must accept ds_add_rtn_u32 reservation under OWN_BARRIERS fallback"
    );

    let mut lowered = lower::with_own_barriers(|| {
        lower::with_local_waves(|| lower_native(&native, Vec::new()))
    })
    .expect("32 KiB LDS Wave64 shader lowers under local_waves + own_barriers");
    assert_eq!(lowered.wave_size, Some(32));
    assert_eq!(
        lowered.lds_dwords,
        lower::MAX_LDS_DWORDS,
        "must not exceed D3D12's 8192-dword (32 KiB) LDS limit"
    );
    validate_dxil(&mut lowered.dxil);

    // Full `emit` must preserve `split_lds` barriers instead of dropping them via `OWN_BARRIERS`.
    let io = io::raise(&p, &native).expect("io::raise");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resources");
    let c = empty_container();
    let mut emitted = super::emit(&c, &native, &p, &st, &io, &res)
        .expect("emit lowers 32 KiB shader with split_lds barriers intact");
    assert!(
        emitted.lds_meetings[0] > 0,
        "emit must preserve split_lds barriers rather than dropping them"
    );
    validate_dxil(&mut emitted.dxil);

    // Multi-wave `[128, 1, 1]` 32 KiB LDS shader whose non-strippable divergent branch holds
    // both an atomic (`offset:0`) and a disjoint read (`offset:64`): `lds_meetings` fails
    // (`lds_ok == false`), while `lds_barrier_phases_safe` and `with_own_barriers(|| wave_local)`
    // both pass. `emit` MUST NEVER invoke `OWN_BARRIERS` to drop `split_lds` barriers and force
    // `WaveSize(32)`.
    let mut w2 = load_srv_uav();
    w2.push(vop2(0x1A, 10, CONST_0 + 2, 0)); // v10 = tid * 4
    w2.extend(buffer_load_dword(1, 10, 8)); // v1 = srv[tid]
    w2.push(sop1(0x10, 16, EXEC_LO)); // s_bcnt1_i32_b64 s16, exec
    w2.push(sop1(0x14, 17, EXEC_LO)); // s_ff1_i32_b64 s17, exec
    w2.extend(vop3(0x365, 2, EXEC_LO, CONST_0, 0));
    w2.extend(vop3(0x366, 2, EXEC_HI, vgpr(2), 0));
    w2.extend(vop3(0x365, 3, CONST_NEG1, CONST_0, 0));
    w2.extend(vop3(0x366, 3, CONST_NEG1, vgpr(3), 0));
    w2.push(sop1(0x04, 18, EXEC_LO));
    w2.push(vopc(0xD2, 17, 3)); // v_cmpx_eq_u32 exec, s17, v3
    w2.push(vop1(0x01, 4, 16));
    w2.push(vop1(0x01, 5, CONST_0));
    w2.extend(ds_inst(0x20, 6, 5, 4, 0, 0, 0)); // ds_add_rtn_u32 v6, v5, v4
    w2.push(sop1(0x04, EXEC_LO, 18));
    w2.push(vop1(0x02, 20, vgpr(6))); // v_readfirstlane_b32 s20, v6
    w2.push(vop2(0x25, 7, 20, 2)); // v7 = s20 + v2
    w2.push(sopp(0x0A, 0)); // s_barrier
    w2.push(vop1(0x01, 9, CONST_0)); // v9 = 0 (const LDS base)
    w2.push(vop1(0x01, 11, CONST_0 + 1)); // v11 = 1
    w2.push(vop1(0x01, 8, CONST_0)); // v8 = 0
    w2.push(sop1(0x03, 21, CONST_0)); // s21 = 0
    w2.push(sop1(0x04, 22, EXEC_LO));
    w2.push(vopc(0xD5, CONST_0, 1)); // v_cmpx_ne_u32 exec, 0, v1
    let br_skip2 = w2.len();
    w2.push(0); // s_cbranch_execz L_after2
    w2.extend(ds_inst(0x20, 12, 9, 11, 0, 0, 0)); // ds_add_rtn_u32 v12, v9, v11 (offset 0)
    w2.extend(ds_inst(0x36, 8, 9, 0, 0, 64, 0)); // ds_read_b32 v8, v9 offset:64
    w2.push(vop2(0x25, 8, vgpr(12), 8)); // v8 += v12
    w2.push(sop1(0x03, 21, CONST_0 + 1)); // s21 = 1 (escapes join -> blocks without_skips)
    let l_after2 = w2.len();
    w2[br_skip2] = sopp(0x08, (l_after2 as isize - (br_skip2 as isize + 1)) as i16);
    w2.push(sop1(0x04, EXEC_LO, 22));
    w2.push(sopp(0x0A, 0)); // s_barrier
    w2.push(vop2(0x25, 8, 21, 8)); // v8 += s21
    w2.push(vop2(0x25, 8, vgpr(7), 8)); // v8 += v7
    w2.extend(buffer_store_dword(8, 10, 12));
    w2.push(sopp(0x01, 0)); // s_endpgm

    let native2 = cs_native(&w2, true, [128, 1, 1], 32768);
    let p2 = ir::build(&native2.code, native2.wave64, native2.vgprs).expect("ir::build");
    let st2 = structure::structure(&p2).expect("structure");
    let io2 = io::raise(&p2, &native2).expect("io::raise");
    let res2 = resource::track(&p2, &native2.layout, native2.stage, Some(&st2)).expect("resources");
    assert!(lower::wave_local(&p2, &st2).is_err());
    assert!(lower::with_own_barriers(|| lower::wave_local(&p2, &st2)).is_ok());
    assert!(lower::lds_barrier_phases_safe(&p2, &st2, [128, 1, 1]));

    let no_own = lower::with_local_waves(|| lower_native(&native2, Vec::new()))
        .expect("normal local_waves lowers as Wave64 without dropping split_lds");
    assert_eq!(
        no_own.wave_size,
        Some(64),
        "without OWN_BARRIERS, unsynchronizable branched LDS must not drop split_lds"
    );
    let mut with_own = lower::with_own_barriers(|| {
        lower::with_local_waves(|| lower_native(&native2, Vec::new()))
    })
    .expect("explicit with_own_barriers helper lowers to Wave32");
    assert_eq!(with_own.wave_size, Some(32));
    assert_eq!(with_own.lds_dwords, lower::MAX_LDS_DWORDS);
    assert_eq!(with_own.lds_meetings, [0, 0]);
    validate_dxil(&mut with_own.dxil);

    let host2 = super::emit(&c, &native2, &p2, &st2, &io2, &res2)
        .expect("emit succeeds without invoking OWN_BARRIERS");
    let (min_w2, max_w2, _) = psv0_info(&host2.dxil);
    assert_eq!(
        (min_w2, max_w2),
        (64, 64),
        "emit must NEVER invoke OWN_BARRIERS to drop split_lds barriers and force WaveSize(32)"
    );
}

#[test]
fn batch_slots_respects_32k_lds_budget() {
    let _hw = HostWave::set(32);
    // Wave64 CS with 8184 dwords (32736 bytes) of LDS, leaving only 8 dwords free:
    // exchange takes 2 dwords, halves takes 1 dword (8187 total), so batching 6 `v_readlane_b32`
    // reads (6 dwords -> 8193 > 8192) must be skipped instead of overflowing 8192 dwords.
    let mut w = load_srv_uav();
    w.push(vop2(0x1A, 10, CONST_0 + 2, 0)); // v10 = tid * 4
    w.extend(buffer_load_dword(1, 10, 8));
    for k in 0..6u32 {
        w.extend(vop3(0x360, 16 + k, vgpr(1), CONST_0 + 3, 0)); // v_readlane_b32 s(16+k), v1, 3
    }
    w.push(sop2(0x00, 16, 16, 17));
    w.push(sop2(0x00, 16, 16, 18));
    w.push(sop2(0x00, 16, 16, 19));
    w.push(sop2(0x00, 16, 16, 20));
    w.push(sop2(0x00, 16, 16, 21));
    w.push(vop1(0x01, 2, 16));
    w.extend(buffer_store_dword(2, 10, 12));
    w.push(sopp(0x01, 0));

    // 63 * 512 = 32256 bytes = 8064 dwords (leaves 128 dwords -> batch fits within 8192).
    let native_fits = cs_native(&w, true, [64, 1, 1], 63 * 512);
    let mut l_fits = lower_native(&native_fits, Vec::new()).expect("fits lowers");
    assert_eq!(l_fits.wave_size, Some(32));
    assert!(l_fits.lds_dwords <= lower::MAX_LDS_DWORDS);
    validate_dxil(&mut l_fits.dxil);

    // 63 * 512 bytes with 128 threads (2 console waves) and 70 v_readlane_b32s -> 140 extra dwords
    // would overflow 8192 if unguarded; budget guard skips batch_slots and keeps <= 8192.
    let mut w_many = load_srv_uav();
    w_many.push(vop2(0x1A, 10, CONST_0 + 2, 0));
    w_many.extend(buffer_load_dword(1, 10, 8));
    w_many.push(sop1(0x03, 16, CONST_0));
    for _ in 0..70u32 {
        w_many.extend(vop3(0x360, 17, vgpr(1), CONST_0 + 3, 0));
        w_many.push(sop2(0x00, 16, 16, 17));
    }
    w_many.push(vop1(0x01, 2, 16));
    w_many.extend(buffer_store_dword(2, 10, 12));
    w_many.push(sopp(0x01, 0));
    let native_tight = cs_native(&w_many, true, [128, 1, 1], 63 * 512);
    let mut l_tight = lower_native(&native_tight, Vec::new()).expect("tight lowers");
    assert_eq!(l_tight.wave_size, Some(32));
    assert!(
        l_tight.lds_dwords <= lower::MAX_LDS_DWORDS,
        "lds_dwords={} exceeded 8192",
        l_tight.lds_dwords
    );
    validate_dxil(&mut l_tight.dxil);
}

#[test]
fn negated_ds_add_lowers_via_cas_loop_and_validates() {
    let _hw = HostWave::set(32);
    let make = |negate: bool| -> Vec<u32> {
        let mut w = load_srv_uav();
        w.push(vop2(0x1A, 10, CONST_0 + 2, 0)); // v10 = tid * 4
        w.extend(buffer_load_dword(1, 10, 8)); // v1 = srv[tid]
        w.push(vop1(0x01, 2, CONST_0)); // v2 = 0 (LDS addr)
        if negate {
            w.push(vop2(0x26, 3, CONST_0, 1)); // v_sub_nc_u32 v3, 0, v1
        } else {
            w.push(vop2(0x25, 3, CONST_0 + 1, 1)); // v_add_nc_u32 v3, 1, v1
        }
        w.extend(ds_inst(0x00, 0, 2, 3, 0, 0, 0)); // ds_add_u32 v2, v3
        w.push(sopp(0x0A, 0)); // s_barrier
        w.extend(ds_inst(0x36, 4, 2, 0, 0, 0, 0)); // ds_read_b32 v4, v2
        w.extend(buffer_store_dword(4, 10, 12));
        w.push(sopp(0x01, 0));
        w
    };

    let mut plain = lower_native(&cs_native(&make(false), false, [32, 1, 1], 512), Vec::new())
        .expect("plain ds_add_u32 lowers");
    let mut neg = lower_native(&cs_native(&make(true), false, [32, 1, 1], 512), Vec::new())
        .expect("negated ds_add_u32 lowers");
    // The CAS loop adds a loop header/exit block, making the bitcode noticeably larger than plain atomicrmw add.
    assert!(
        neg.dxil.len() > plain.dxil.len(),
        "negated ds_add_u32 must emit CAS loop (len {} vs plain {})",
        neg.dxil.len(),
        plain.dxil.len()
    );
    validate_dxil(&mut plain.dxil);
    validate_dxil(&mut neg.dxil);
}

#[test]
fn guarded_ds_read_swizzle_and_first_thread_init_lower_and_validate() {
    let _hw = HostWave::set(32);
    let mut w = load_srv_uav();
    w.push(vop2(0x1A, 10, CONST_0 + 2, 0)); // v10 = tid * 4
    w.extend(buffer_load_dword(1, 10, 8)); // v1 = srv[tid]
    // First-thread constant LDS init behind `v_cmpx_eq_u32 exec, 0, v0`:
    w.push(sop1(0x03, 16, EXEC_LO));
    w.push(vopc(0xD2, CONST_0, 0)); // v_cmpx_eq_u32 exec_lo, 0, v0
    w.push(vop1(0x01, 2, CONST_0)); // v2 = 0
    w.push(vop1(0x01, 3, CONST_0 + 42)); // v3 = 42
    w.extend(ds_inst(0x0D, 0, 2, 3, 0, 0, 0)); // ds_write_b32 v2, v3
    w.push(sop1(0x03, EXEC_LO, 16));
    w.push(sopp(0x0A, 0)); // s_barrier
    // Guarded ds_read_b32 (idle-lane index protection) and guarded ds_swizzle_b32 (inactive -> 0):
    w.push(sop1(0x03, 17, EXEC_LO));
    w.push(vopc(0xD5, CONST_0, 1)); // v_cmpx_ne_u32 exec_lo, 0, v1
    w.extend(ds_inst(0x36, 4, 1, 0, 0, 0, 0)); // ds_read_b32 v4, v1 (v1 is garbage on idle lanes)
    w.extend(ds_inst(0x35, 5, 4, 0, 0, 0x1B, 0x80)); // ds_swizzle_b32 v5, v4 offset:quad_perm[3,2,1,0]
    w.push(sop1(0x03, EXEC_LO, 17));
    w.extend(buffer_store_dword(5, 10, 12));
    w.push(sopp(0x01, 0));

    let native = cs_native(&w, false, [32, 1, 1], 512);
    let mut lowered = lower_native(&native, Vec::new()).expect("guarded LDS/swizzle lowers");
    validate_dxil(&mut lowered.dxil);
}

#[test]
fn path_sensitive_phi_liveness_prunes_dead_valid_zero_edge() {
    let _hw = HostWave::set(32);
    // Diamond:
    //   if s0 == 0: valid (s16) = 0; s17 = s24 (unseeded hardware SGPR -> Val::Missing)
    //   else:       valid (s16) = 1; s17 = 7
    //   join: if valid != 0: store s17 to UAV
    //   exit: s_endpgm
    // Note: in CS with `rsrc2 = 5 << 1`, initialized_sgprs = 5. Use `StageIo::Ps` (where
    // initialized_sgprs is None so s24 is `Val::Missing("a hardware SGPR input")`) to test
    // that `live_edges` prunes the dead `valid == 0` edge without failing on `Val::Missing`!
    let mut w = Vec::new();
    w.push(sopc(0x06, 0, CONST_0)); // s_cmp_eq_u32 s0, 0
    let br_else = w.len();
    w.push(0); // s_cbranch_scc0 L_else
    // Then branch (valid = 0, s17 = unseeded s24):
    w.push(sop1(0x03, 16, CONST_0)); // s_mov_b32 s16, 0
    w.push(sop1(0x03, 17, 24)); // s_mov_b32 s17, s24 (Missing!)
    let br_join = w.len();
    w.push(0); // s_branch L_join
    // Else branch (valid = 1, s17 = 7):
    let l_else = w.len();
    w[br_else] = sopp(0x04, (l_else as isize - (br_else as isize + 1)) as i16);
    w.push(sop1(0x03, 16, CONST_0 + 1)); // s_mov_b32 s16, 1
    w.push(sop1(0x03, 17, CONST_0 + 7)); // s_mov_b32 s17, 7
    // Join:
    let l_join = w.len();
    w[br_join] = sopp(0x02, (l_join as isize - (br_join as isize + 1)) as i16);
    w.push(sopc(0x07, 16, CONST_0)); // s_cmp_lg_u32 s16, 0
    let br_skip = w.len();
    w.push(0); // s_cbranch_scc0 L_done
    // Use block (only reached when valid != 0):
    w.push(vop1(0x01, 0, 17)); // v_mov_b32 v0, s17
    w.extend(exp_inst(0, 0x1, true, true, [0, 0, 0, 0]));
    w.push(sopp(0x01, 0));
    // Done block (valid == 0):
    let l_done = w.len();
    w[br_skip] = sopp(0x04, (l_done as isize - (br_skip as isize + 1)) as i16);
    w.push(vop1(0x01, 0, CONST_0));
    w.extend(exp_inst(0, 0x1, true, true, [0, 0, 0, 0]));
    w.push(sopp(0x01, 0));

    let native = ps_native(&w, 4 << 1, 0);
    let mut lowered = lower_native(&native, vec![sv_target(1, 9)])
        .expect("path-sensitive phi liveness must prune dead valid==0 edge");
    validate_dxil(&mut lowered.dxil);
}

#[test]
fn wave64_on_wave32_promotes_zero_lds_to_lane_pairs_and_guards_unbounded_widen() {
    let _hw = HostWave::set(32);

    // 1. Zero-LDS Wave64 CS (`threads = [64, 1, 1]`) with a branched `v_readlane_b32`:
    //    - `original` cannot exchange inside the branch (`needs_every_lane`)
    //    - `without_early_outs` / `without_skips` can't strip a non-empty skip? Wait:
    //      put a store on the else path or an asymmetric if/else with `v_readlane_b32` in the
    //      if-arm so `without_skips` cannot strip it; then `emit_forms` promotes to `lane_pairs`!
    let mut w = load_srv_uav();
    w.push(vop2(0x1A, 10, CONST_0 + 2, 0)); // v10 = tid * 4
    w.extend(buffer_load_dword(1, 10, 8)); // v1 = srv[tid]
    w.push(vop1(0x01, 2, CONST_0)); // v2 = 0
    w.push(sop1(0x04, 18, EXEC_LO)); // save exec
    w.push(vopc(0xD5, CONST_0, 1)); // v_cmpx_ne_u32 exec, 0, v1
    let br_else = w.len();
    w.push(0); // s_cbranch_execz L_else
    // if-arm: readlane of lane 40 (upper half!)
    w.extend(vop3(0x360, 20, vgpr(1), CONST_0 + 40, 0)); // v_readlane_b32 s20, v1, 40
    w.push(vop1(0x01, 2, 20)); // v2 = s20
    let l_else = w.len();
    w[br_else] = sopp(0x08, (l_else as isize - (br_else as isize + 1)) as i16);
    // flip exec to else-arm (`s_andn2_b64 exec, s[18:19], exec`)
    w.push(sop2(0x15, EXEC_LO, 18, EXEC_LO)); // s_andn2_b64 exec, s[18:19], exec
    let br_end = w.len();
    w.push(0); // s_cbranch_execz L_end
    w.push(vop2(0x25, 2, CONST_0 + 5, 1)); // v_add_nc_u32 v2, 5, v1
    let l_end = w.len();
    w[br_end] = sopp(0x08, (l_end as isize - (br_end as isize + 1)) as i16);
    w.push(sop1(0x04, EXEC_LO, 18)); // restore exec
    w.extend(buffer_store_dword(2, 10, 12));
    w.push(sopp(0x01, 0));

    let native = cs_native(&w, true, [64, 1, 1], 0);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let io = io::raise(&p, &native).expect("io::raise");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resources");
    let c = empty_container();
    let mut host = super::emit(&c, &native, &p, &st, &io, &res).expect("emit promotes to lane_pairs");
    validate_dxil(&mut host.dxil);

    // 2. Single-wave (`group == 64`) CS WITH LDS (so lane_pairs does not apply) and an unbounded
    //    per-lane loop containing `v_readlane_b32`: `widen(..., true, true)` MUST reject placing a
    //    group barrier inside the unbounded widened loop, while `emit` still succeeds via fallback.
    let mut wu = load_srv_uav();
    wu.push(vop2(0x1A, 10, CONST_0 + 2, 0)); // v10 = tid * 4
    wu.extend(buffer_load_dword(1, 10, 8)); // v1 = loop counter (data-dependent -> unbounded!)
    wu.push(vop1(0x01, 2, CONST_0));
    wu.push(sop1(0x04, 18, EXEC_LO));
    let l_loop = wu.len();
    wu.push(vopc(0xD5, CONST_0, 1)); // v_cmpx_ne_u32 exec, 0, v1
    let br_exit = wu.len();
    wu.push(0); // s_cbranch_execz L_exit
    wu.extend(vop3(0x360, 20, vgpr(1), CONST_0 + 1, 0)); // v_readlane_b32 s20, v1, 1
    wu.push(vop2(0x25, 2, 20, 2)); // v2 += s20
    wu.push(vop2(0x26, 1, vgpr(1), 0)); // v1 = v1 - v0 (unbounded data-dependent decrement)
    let br_back = wu.len();
    wu.push(sopp(0x02, (l_loop as isize - (br_back as isize + 1)) as i16)); // s_branch L_loop
    let l_exit = wu.len();
    wu[br_exit] = sopp(0x08, (l_exit as isize - (br_exit as isize + 1)) as i16);
    wu.push(sop1(0x04, EXEC_LO, 18));
    wu.extend(buffer_store_dword(2, 10, 12));
    wu.push(sopp(0x01, 0));

    let native_u = cs_native(&wu, true, [64, 1, 1], 512);
    let pu = ir::build(&native_u.code, native_u.wave64, native_u.vgprs).expect("ir::build");
    let stu = structure::structure(&pu).expect("structure");
    let iou = io::raise(&pu, &native_u).expect("io::raise");
    let resu = resource::track(&pu, &native_u.layout, native_u.stage, Some(&stu)).expect("resources");
    let widened = super::lower::with_console_branches(|| super::widen(&c, &native_u, &pu, true, true));
    assert!(
        widened.is_err(),
        "safe single-wave widen must reject barriers inside an unbounded per-lane loop"
    );
    let mut host_u = super::emit(&c, &native_u, &pu, &stu, &iou, &resu)
        .expect("emit falls back cleanly to local_waves_any");
    validate_dxil(&mut host_u.dxil);
}

#[test]
fn single_wave_widen_accepts_forward_branch_with_lds_and_validates() {
    let _hw = HostWave::set(32);
    // Single-wave (`group == 64`) Wave64 CS WITH LDS (so lane_pairs does not apply) and a
    // forward if/else branch around `v_readlane_b32`: safe single-wave `widen(..., true, true)`
    // must promote it cleanly with exact 64-lane semantics and pass `dxil.dll` validation.
    let mut w = load_srv_uav();
    w.push(vop2(0x1A, 10, CONST_0 + 2, 0)); // v10 = tid * 4
    w.extend(buffer_load_dword(1, 10, 8)); // v1 = srv[tid]
    w.push(vop1(0x01, 2, CONST_0));
    w.push(sop1(0x04, 18, EXEC_LO));
    w.push(vopc(0xD5, CONST_0, 1)); // v_cmpx_ne_u32 exec, 0, v1
    let br_else = w.len();
    w.push(0); // s_cbranch_execz L_else
    w.extend(vop3(0x360, 20, vgpr(1), CONST_0 + 40, 0)); // v_readlane_b32 s20, v1, 40
    w.push(vop1(0x01, 2, 20));
    let l_else = w.len();
    w[br_else] = sopp(0x08, (l_else as isize - (br_else as isize + 1)) as i16);
    w.push(sop2(0x15, EXEC_LO, 18, EXEC_LO)); // flip exec to else arm
    let br_end = w.len();
    w.push(0);
    w.push(vop2(0x25, 2, CONST_0 + 5, 1));
    let l_end = w.len();
    w[br_end] = sopp(0x08, (l_end as isize - (br_end as isize + 1)) as i16);
    w.push(sop1(0x04, EXEC_LO, 18));
    w.extend(ds_inst(0x0D, 0, 10, 2, 0, 0, 0)); // ds_write_b32 v10, v2
    w.push(sopp(0x0A, 0)); // s_barrier
    w.extend(ds_inst(0x36, 3, 10, 0, 0, 0, 0)); // ds_read_b32 v3, v10
    w.extend(buffer_store_dword(3, 10, 12));
    w.push(sopp(0x01, 0));

    let native = cs_native(&w, true, [64, 1, 1], 512);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let c = empty_container();
    let (mut host, wave, _meets) =
        lower::with_console_branches(|| super::widen(&c, &native, &p, true, true))
            .expect("forward-branch single-wave widen must succeed");
    assert_eq!(wave, Some(32));
    validate_dxil(&mut host.dxil);
}

#[test]
fn prefer_local_waves_uses_zero_extra_lds_for_allocation_idiom() {
    let _hw = HostWave::set(32);
    let mut w = load_srv_uav();
    w.push(vop2(0x1A, 10, CONST_0 + 2, 0));
    w.push(sop1(0x10, 16, EXEC_LO)); // s_bcnt1_i32_b64
    w.push(sop1(0x14, 17, EXEC_LO)); // s_ff1_i32_b64
    w.extend(vop3(0x365, 2, EXEC_LO, CONST_0, 0)); // v_mbcnt_lo
    w.extend(vop3(0x366, 2, EXEC_HI, vgpr(2), 0)); // v_mbcnt_hi
    w.extend(vop3(0x365, 3, CONST_NEG1, CONST_0, 0));
    w.extend(vop3(0x366, 3, CONST_NEG1, vgpr(3), 0));
    w.push(sop1(0x04, 18, EXEC_LO));
    w.push(vopc(0xD2, 17, 3));
    w.push(vop1(0x01, 4, 16));
    w.push(vop1(0x01, 5, CONST_0));
    w.extend(ds_inst(0x20, 6, 5, 4, 0, 0, 0)); // ds_add_rtn_u32
    w.push(sop1(0x04, EXEC_LO, 18));
    w.push(vop1(0x02, 20, vgpr(6)));
    w.push(vop2(0x25, 7, 20, 2));
    w.push(sopp(0x0A, 0)); // s_barrier
    w.extend(buffer_store_dword(7, 10, 12));
    w.push(sopp(0x01, 0));

    let native = cs_native(&w, true, [64, 1, 1], 512);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resources");
    assert!(
        lower::with_own_barriers(|| lower::prefer_local_waves(&p, &st, &res)),
        "allocation idiom must prefer exact local waves before cross-wave exchange under OWN_BARRIERS"
    );
    let mut lowered = lower::with_own_barriers(|| {
        lower::with_local_waves(|| lower_native(&native, Vec::new()))
    })
    .expect("local_waves lowers");
    assert_eq!(lowered.wave_size, Some(32));
    assert_eq!(
        lowered.lds_dwords, 128,
        "local_waves must not allocate exchange or halves scratch dwords"
    );
    validate_dxil(&mut lowered.dxil);
}

fn psv0_info(dxil: &[u8]) -> (u32, u32, [u32; 3]) {
    let c = Container::parse(dxil).expect("parse emitted DXIL");
    let psv = c
        .part(FourCC(*b"PSV0"))
        .expect("emitted DXIL has PSV0 part")
        .data;
    assert!(psv.len() >= 52, "PSV0 too short: {}", psv.len());
    let u32_at = |off: usize| u32::from_le_bytes(psv[off..off + 4].try_into().unwrap());
    (
        u32_at(20),
        u32_at(24),
        [u32_at(40), u32_at(44), u32_at(48)],
    )
}

fn vop3_mod(
    op: u32,
    vdst: u32,
    src0: u32,
    src1: u32,
    src2: u32,
    abs: u32,
    neg: u32,
    opsel: u32,
) -> [u32; 2] {
    [
        0xD400_0000 | (op << 16) | ((opsel & 0xF) << 11) | ((abs & 7) << 8) | vdst,
        ((neg & 7) << 29) | (src2 << 18) | (src1 << 9) | src0,
    ]
}

fn mimg_inst(
    op: u32,
    dmask: u32,
    dim: u32,
    vdata: u32,
    vaddr: u32,
    srsrc: u32,
    ssamp: u32,
) -> [u32; 2] {
    [
        0xF000_0000 | ((op & 0x7F) << 18) | ((dmask & 0xF) << 8) | ((dim & 7) << 3) | ((op >> 7) & 1),
        ((ssamp >> 2) << 21) | ((srsrc >> 2) << 16) | (vdata << 8) | vaddr,
    ]
}

fn mtbuf_load(op: u32, format: u32, vdata: u32, vaddr: u32, srsrc: u32) -> [u32; 2] {
    [
        0xE800_1000 | ((format & 0x7F) << 19) | ((op & 7) << 16), // offen offset:0
        (CONST_0 << 24) | (((op >> 3) & 1) << 21) | ((srsrc >> 2) << 16) | (vdata << 8) | vaddr,
    ]
}

#[test]
fn alike_tracks_rmw_accumulators_and_16bit_partial_writes() {
    let _hw = HostWave::set(32);

    // 1. RMW (`v_fmac_f32`) and 16-bit partial write (`v_cvt_f16_f32`) on a divergent VGPR
    //    must NOT be marked wave-uniform (`holds`), even when their explicit sources are uniform.
    let mut w = load_srv_uav();
    w.push(vop2(0x1A, 10, CONST_0 + 2, 0)); // v10 = tid * 4
    w.push(vop1(0x01, 1, vgpr(0))); // v1 = tid (divergent)
    w.push(vop1(0x01, 2, CONST_0 + 1)); // v2 = 1 (uniform)
    w.push(vop2(0x2B, 1, CONST_0 + 2, 2)); // v_fmac_f32 v1, 2, v2 (explicit srcs uniform, implicit dst v1 divergent!)
    w.push(vop1(0x01, 3, vgpr(0))); // v3 = tid (divergent upper 16 bits)
    w.push(vop1(0x0A, 3, CONST_0 + 1)); // v_cvt_f16_f32 v3, 1 (preserves divergent upper 16 bits of v3!)
    w.extend(buffer_store_dword(1, 10, 12));
    w.extend(buffer_store_dword(3, 10, 12));
    w.push(sopp(0x01, 0));

    let native = cs_native(&w, true, [64, 1, 1], 0);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let al = super::alike::find(&p, &st, &[]).expect("alike::find");

    let find_val = |name: &str| {
        p.blocks
            .iter()
            .enumerate()
            .find_map(|(bi, b)| {
                b.insts
                    .iter()
                    .find(|inst| inst.machine.name() == Some(name))
                    .and_then(|inst| inst.writes.first().map(|(_, v)| (*v, bi)))
            })
            .unwrap_or_else(|| panic!("missing {name}"))
    };
    let (fmac_v, fmac_b) = find_val("v_fmac_f32");
    let (cvt_v, cvt_b) = find_val("v_cvt_f16_f32");
    let (uniform_v, uniform_b) = p
        .blocks
        .iter()
        .enumerate()
        .find_map(|(bi, b)| {
            b.insts
                .iter()
                .find(|inst| {
                    inst.machine.name() == Some("v_mov_b32")
                        && inst.writes.iter().any(|(r, _)| *r == ir::Reg::V(2))
                })
                .map(|inst| (inst.writes[0].1, bi))
        })
        .expect("v2 uniform mov");
    assert!(al.holds(uniform_v, uniform_b), "v2 = 1 must be wave-uniform");
    assert!(
        !al.holds(fmac_v, fmac_b),
        "v_fmac_f32 reading divergent accumulator v1 must NOT be wave-uniform"
    );
    assert!(
        !al.holds(cvt_v, cvt_b),
        "v_cvt_f16_f32 preserving divergent upper 16 bits of v3 must NOT be wave-uniform"
    );

    // 2. Join-edge filtering: an inner per-lane branch that reconverges before an outer
    //    wave-uniform scalar diamond join must NOT poison the outer join's scalar phi or the
    //    subsequent scalar branch!
    let mut wb = load_srv_uav();
    wb.push(vop2(0x1A, 10, CONST_0 + 2, 0)); // v10 = tid * 4
    wb.push(sopc(0x06, 0, CONST_0)); // s_cmp_eq_u32 s0, 0 (wave-uniform!)
    let br_else = wb.len();
    wb.push(0); // s_cbranch_scc0 L_else
    // Then arm: inner per-lane branch that reconverges BEFORE jumping to L_join
    wb.push(sop1(0x04, 18, EXEC_LO));
    wb.push(vopc(0xD5, CONST_0, 0)); // v_cmpx_ne_u32 exec, 0, v0 (divergent!)
    let br_inner = wb.len();
    wb.push(0); // s_cbranch_execz L_inner_join
    wb.push(vop2(0x25, 1, CONST_0 + 1, 0));
    let l_inner_join = wb.len();
    wb[br_inner] = sopp(0x08, (l_inner_join as isize - (br_inner as isize + 1)) as i16);
    wb.push(sop1(0x04, EXEC_LO, 18));
    wb.push(sop1(0x03, 16, CONST_0 + 1)); // s16 = 1 (written after inner reconvergence!)
    let br_join = wb.len();
    wb.push(0); // s_branch L_join
    // Else arm:
    let l_else = wb.len();
    wb[br_else] = sopp(0x04, (l_else as isize - (br_else as isize + 1)) as i16);
    wb.push(sop1(0x03, 16, CONST_0 + 2)); // s16 = 2
    // Outer join:
    let l_join = wb.len();
    wb[br_join] = sopp(0x02, (l_join as isize - (br_join as isize + 1)) as i16);
    wb.push(sopc(0x06, 16, CONST_0 + 1)); // s_cmp_eq_u32 s16, 1 (must stay wave-uniform!)
    let br_post = wb.len();
    wb.push(0); // s_cbranch_scc0 L_end
    wb.push(vop1(0x01, 2, CONST_0 + 7));
    wb.extend(buffer_store_dword(2, 10, 12));
    let l_end = wb.len();
    wb[br_post] = sopp(0x04, (l_end as isize - (br_post as isize + 1)) as i16);
    wb.push(sopp(0x01, 0));

    let native_b = cs_native(&wb, true, [64, 1, 1], 0);
    let pb = ir::build(&native_b.code, native_b.wave64, native_b.vgprs).expect("ir::build");
    let stb = structure::structure(&pb).expect("structure");
    let alb = super::alike::find(&pb, &stb, &[]).expect("alike::find");
    let post_br_block = pb
        .blocks
        .iter()
        .enumerate()
        .find(|(_, b)| {
            b.insts.iter().any(|inst| {
                inst.machine.name() == Some("s_cmp_eq_u32")
                    && inst.reads.iter().any(|(r, _)| *r == ir::Reg::S(16))
            })
        })
        .map(|(idx, _)| idx)
        .expect("post-join scalar compare block");
    assert!(
        alb.together[post_br_block],
        "outer scalar branch after reconverged inner divergent branch must stay wave-uniform"
    );
}

#[test]
fn alike_branches_around_widens_maker_of_divergent_scalar_branch() {
    let _hw = HostWave::set(32);
    // Divergent `s_cbranch_execz` writes `s16 = 1` on its then-arm; the post-join
    // `s_cmp_eq_u32 s16, 1; s_cbranch_scc0 L_end` is therefore a divergent scalar
    // branch (`!al.together[b]`, `st.wave_any[b].is_none()`) enclosing a cross-lane
    // `v_readlane_b32` block. Maker-aware `Alike::branches_around` traces `s16` back
    // to its maker inside `exec_br_block` so widening `exec_br_block` makes the
    // scalar branch wave-uniform.
    let mut w = load_srv_uav();
    w.push(vop2(0x1A, 10, CONST_0 + 2, 0)); // v10 = tid * 4
    w.extend(buffer_load_dword(1, 10, 8)); // v1 = srv[tid] (divergent)
    w.push(sop1(0x03, 16, CONST_0)); // s16 = 0
    w.push(sop1(0x04, 18, EXEC_LO)); // save exec
    w.push(vopc(0xD5, CONST_0, 1)); // v_cmpx_ne_u32 exec, 0, v1
    let br_join = w.len();
    w.push(0); // s_cbranch_execz L_join
    w.push(sop1(0x03, 16, CONST_0 + 1)); // s16 = 1 (inside divergent branch!)
    let l_join = w.len();
    w[br_join] = sopp(0x08, (l_join as isize - (br_join as isize + 1)) as i16);
    w.push(sop1(0x04, EXEC_LO, 18)); // restore exec
    w.push(sopc(0x06, 16, CONST_0 + 1)); // s_cmp_eq_u32 s16, 1 (divergent SCC!)
    let br_end = w.len();
    w.push(0); // s_cbranch_scc0 L_end (non-wave_any divergent scalar branch!)
    w.extend(vop3(0x360, 20, vgpr(1), CONST_0 + 40, 0)); // v_readlane_b32 s20, v1, 40
    w.push(vop1(0x01, 2, 20)); // v2 = s20
    w.extend(buffer_store_dword(2, 10, 12));
    let l_end = w.len();
    w[br_end] = sopp(0x04, (l_end as isize - (br_end as isize + 1)) as i16);
    w.push(sopp(0x01, 0)); // s_endpgm

    let native = cs_native(&w, true, [64, 1, 1], 0);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let al = super::alike::find(&p, &st, &[]).expect("alike::find");

    let exec_br_block = p
        .blocks
        .iter()
        .enumerate()
        .find(|(_, b)| b.insts.last().is_some_and(|i| i.name() == "s_cbranch_execz"))
        .map(|(idx, _)| idx)
        .expect("execz branch block");
    let then_block = match st.exits[exec_br_block] {
        structure::LaneExit::Branch { not_taken, .. } => not_taken,
        _ => panic!("expected branch exit on exec_br_block"),
    };
    let scalar_br_block = p
        .blocks
        .iter()
        .enumerate()
        .find(|(_, b)| {
            b.insts.iter().any(|i| {
                i.name() == "s_cmp_eq_u32" && i.reads.iter().any(|(r, _)| *r == ir::Reg::S(16))
            })
        })
        .map(|(idx, _)| idx)
        .expect("divergent scalar branch block");
    let need_block = p
        .blocks
        .iter()
        .enumerate()
        .find(|(_, b)| b.insts.iter().any(|i| i.name() == "v_readlane_b32"))
        .map(|(idx, _)| idx)
        .expect("v_readlane_b32 need block");

    assert!(!al.together[exec_br_block], "execz branch on v1 must be divergent");
    assert!(st.wave_any[exec_br_block].is_some(), "s_cbranch_execz is a wave_any branch");
    assert_eq!(
        al.branches_around(&p, &st, &[then_block]),
        Some(vec![exec_br_block]),
        "divergent wave_any branch enclosing needs must still be returned"
    );

    assert!(!al.together[scalar_br_block], "scalar branch on joined s16 must be divergent");
    assert!(
        st.wave_any[scalar_br_block].is_none(),
        "s_cbranch_scc0 on s_cmp_eq_u32 is NOT a wave_any branch"
    );
    assert_eq!(
        al.branches_around(&p, &st, &[need_block]),
        Some(vec![exec_br_block]),
        "divergent scalar branch enclosing needs must trace its maker back to exec_br_block"
    );

    let wide: std::collections::HashSet<usize> = [exec_br_block].into_iter().collect();
    let st_wide = structure::structure_wide(&p, &wide).expect("structure_wide");
    let al_wide = super::alike::find(&p, &st_wide, &[]).expect("alike::find widened");
    assert!(
        al_wide.together[scalar_br_block],
        "widening exec_br_block makes the joined s16 scalar branch wave-uniform"
    );
    assert_eq!(
        al_wide.branches_around(&p, &st_wide, &[need_block]),
        Some(vec![]),
        "no further branches need widening once exec_br_block is widened"
    );
}

#[test]
fn single_wave_exact_widen_runs_before_approximate_local_waves_and_prefers_with_gone_false() {
    let _hw = HostWave::set(32);
    // 1. Single-wave `[8, 8, 1]` (64 threads) Wave64 CS with LDS (`512` bytes -> 128 dwords)
    //    and a forward per-lane if/else containing `s_bcnt1_i32_b64` + `v_readlane_b32` lane 40:
    //    - `original` fails (`needs_every_lane` inside the divergent branch);
    //    - `wave_local` rejects it (`s_bcnt1` used as tile data);
    //    - `with_local_waves_any` WOULD accept it as approximate 8x4 half-wave;
    //    - `emit_forms` under `with_gone(false)` MUST pick exact 64-lane lowering BEFORE
    //      approximate half-wave fallback!
    let mut w = load_srv_uav();
    w.push(vop2(0x1A, 10, CONST_0 + 2, 0)); // v10 = tid * 4
    w.extend(buffer_load_dword(1, 10, 8)); // v1 = srv[tid]
    w.push(vop1(0x01, 2, CONST_0));
    w.push(sop1(0x04, 18, EXEC_LO));
    w.push(vopc(0xD5, CONST_0, 1)); // v_cmpx_ne_u32 exec, 0, v1
    let br_else = w.len();
    w.push(0); // s_cbranch_execz L_else
    w.push(sop1(0x10, 20, EXEC_LO)); // s_bcnt1_i32_b64 s20, exec (used as data -> not wave_local!)
    w.extend(vop3(0x360, 21, vgpr(1), CONST_0 + 40, 0)); // v_readlane_b32 s21, v1, 40
    w.push(sop2(0x00, 20, 20, 21)); // s20 += s21
    w.push(vop1(0x01, 2, 20));
    let l_else = w.len();
    w[br_else] = sopp(0x08, (l_else as isize - (br_else as isize + 1)) as i16);
    w.push(sop2(0x15, EXEC_LO, 18, EXEC_LO)); // flip exec to else arm
    let br_end = w.len();
    w.push(0);
    w.push(vop2(0x25, 2, CONST_0 + 3, 1));
    let l_end = w.len();
    w[br_end] = sopp(0x08, (l_end as isize - (br_end as isize + 1)) as i16);
    w.push(sop1(0x04, EXEC_LO, 18));
    w.extend(ds_inst(0x0D, 0, 10, 2, 0, 0, 0)); // ds_write_b32 v10, v2
    w.push(sopp(0x0A, 0)); // s_barrier
    w.extend(ds_inst(0x36, 3, 10, 0, 0, 0, 0)); // ds_read_b32 v3, v10
    w.extend(buffer_store_dword(3, 10, 12));
    w.push(sopp(0x01, 0));

    let native = cs_native(&w, true, [8, 8, 1], 512);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let io = io::raise(&p, &native).expect("io::raise");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resources");
    let c = empty_container();

    // Confirm `original` fails exact lowering and `wave_local` rejects it:
    assert!(
        lower_native(&native, Vec::new()).is_err(),
        "original per-lane lowering must fail on divergent v_readlane_b32"
    );
    assert!(
        lower::wave_local(&p, &st).is_err(),
        "s_bcnt1 used as tile data must NOT pass exact wave_local"
    );

    // Confirm approximate `local_waves_any` WOULD accept it (as approximate 8x4 half-wave):
    let approx = lower::with_local_waves_any(|| lower_native(&native, Vec::new()))
        .expect("local_waves_any accepts divergent s_bcnt1 + v_readlane_b32");

    // Full `emit_forms` under `with_gone(false)` must pick exact Wave64 lowering BEFORE
    // approximate `local_waves_any`:
    let (mut host, wave) =
        ir::with_gone(false, || super::emit_forms(&c, &native, &p, &st, &io, &res))
            .expect("emit_forms succeeds");
    assert_eq!(wave, Some(32));
    assert_ne!(
        host.dxil, approx.dxil,
        "exact Wave64 lowering must emit cross-half exchange rather than approximate 8x4 half-wave"
    );
    validate_dxil(&mut host.dxil);

    // 2. Verify `emit` runs `with_gone(false)` BEFORE `with_gone(true)` (restoring 6cc22cb59):
    //    An early-out `s_cbranch_execz L_end` before `v_readlane_b32` succeeds under both,
    //    with `with_gone(true)` allocating extra `gone` LDS while `with_gone(false)` does not.
    let mut w_eo = load_srv_uav();
    w_eo.push(vop2(0x1A, 10, CONST_0 + 2, 0)); // v10 = tid * 4
    w_eo.extend(buffer_load_dword(1, 10, 8)); // v1 = srv[tid]
    w_eo.push(vopc(0xD5, CONST_0, 1)); // v_cmpx_ne_u32 exec, 0, v1
    let br_eo = w_eo.len();
    w_eo.push(0); // s_cbranch_execz L_eo_end
    w_eo.extend(vop3(0x360, 20, vgpr(1), CONST_0 + 40, 0)); // v_readlane_b32 s20, v1, 40
    w_eo.push(vop1(0x01, 2, 20)); // v2 = s20
    w_eo.extend(buffer_store_dword(2, 10, 12));
    let l_eo_end = w_eo.len();
    w_eo[br_eo] = sopp(0x08, (l_eo_end as isize - (br_eo as isize + 1)) as i16);
    w_eo.push(sopp(0x01, 0)); // s_endpgm

    let native_eo = cs_native(&w_eo, true, [64, 1, 1], 0);
    let p_eo = ir::build(&native_eo.code, native_eo.wave64, native_eo.vgprs).expect("ir::build");
    let st_eo = structure::structure(&p_eo).expect("structure");
    let io_eo = io::raise(&p_eo, &native_eo).expect("io::raise");
    let res_eo =
        resource::track(&p_eo, &native_eo.layout, native_eo.stage, Some(&st_eo)).expect("resources");
    let (gone_false, wf) =
        ir::with_gone(false, || super::emit_forms(&c, &native_eo, &p_eo, &st_eo, &io_eo, &res_eo))
            .expect("with_gone(false) succeeds");
    let (gone_true, wt) =
        ir::with_gone(true, || super::emit_forms(&c, &native_eo, &p_eo, &st_eo, &io_eo, &res_eo))
            .expect("with_gone(true) succeeds");
    assert_eq!(wf, Some(32));
    assert_eq!(wt, Some(32));
    assert_ne!(
        gone_false.dxil, gone_true.dxil,
        "with_gone(true) emits extra gone slot/checks whereas with_gone(false) does not"
    );
    let mut emitted_eo =
        super::emit(&c, &native_eo, &p_eo, &st_eo, &io_eo, &res_eo).expect("emit succeeds");
    assert_eq!(
        emitted_eo.dxil, gone_false.dxil,
        "emit must try with_gone(false) BEFORE with_gone(true)"
    );
    validate_dxil(&mut emitted_eo.dxil);
}

#[test]
fn zero_lds_counted_loop_shadow_shader_uses_exact_lane_pairs() {
    let _hw = HostWave::set(32);
    // Zero-LDS Wave64 CS (`threads = [8, 16, 1]`, 128 threads = 2 console waves) matching the
    // `CS_ShadowRenderTiled*` pattern: an `s_cbranch_execz` skip before a counted scalar loop
    // whose body reads a lane via `v_readlane_b32`.
    // - Under default `stall_guard`, `without_skips` refuses to open the skip;
    // - Restoring v2.5.1's clean Wave64 ladder (no `with_gone(true) + stall_guard_off` override
    //   ahead of `lane_pairs`), `emit_forms` lowers via exact `lane_pairs` (64 host threads =
    //   2 console lanes per host thread, zero body barriers).
    let mut w = load_srv_uav();
    w.push(vop2(0x1A, 10, CONST_0 + 2, 0)); // v10 = tid * 4
    w.extend(buffer_load_dword(1, 10, 8)); // v1 = srv[tid]
    w.push(vop1(0x01, 2, CONST_0)); // v2 = 0
    w.push(sop1(0x04, 18, EXEC_LO)); // save exec
    w.push(vopc(0xD5, CONST_0, 1)); // v_cmpx_ne_u32 exec, 0, v1
    let br_skip = w.len();
    w.push(0); // s_cbranch_execz L_done
    // Counted scalar loop (`s16 = 0 .. s0`) containing `v_readlane_b32` of lane 40:
    w.push(sop1(0x03, 16, CONST_0)); // s16 = 0
    let l_loop = w.len();
    w.extend(vop3(0x360, 20, vgpr(1), CONST_0 + 40, 0)); // v_readlane_b32 s20, v1, 40
    w.push(vop2(0x25, 2, 20, 2)); // v2 += s20
    w.push(sop2(0x00, 16, 16, CONST_0 + 1)); // s16 += 1
    w.push(sopc(0x0A, 16, 0)); // s_cmp_lt_u32 s16, s0
    let br_back = w.len();
    w.push(sopp(0x05, (l_loop as isize - (br_back as isize + 1)) as i16)); // s_cbranch_scc1 L_loop
    let l_done = w.len();
    w[br_skip] = sopp(0x08, (l_done as isize - (br_skip as isize + 1)) as i16);
    w.push(sop1(0x04, EXEC_LO, 18)); // restore exec
    w.extend(buffer_store_dword(2, 10, 12));
    w.push(sopp(0x01, 0));

    let native = cs_native(&w, true, [8, 16, 1], 0);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let io = io::raise(&p, &native).expect("io::raise");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resources");
    let c = empty_container();

    // Confirm default `without_skips` refuses it until `stall_guard_off`:
    assert!(
        ir::without_skips(&p, true).is_none(),
        "default stall guard keeps counted-loop lane-read skip closed"
    );

    let mut host = super::emit(&c, &native, &p, &st, &io, &res).expect("emit succeeds");
    let (_, _, threads) = psv0_info(&host.dxil);
    let total_threads: u32 = threads.iter().product();
    assert_eq!(
        total_threads, 64,
        "zero-LDS counted-loop Wave64 shader must use exact 64-thread lane_pairs (threads={threads:?})"
    );
    validate_dxil(&mut host.dxil);
}

fn make_tex_cs(words: &[u32]) -> NativeProgram {
    let tbl = |kind, at, dwords| UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords: at,
        lower_bound: 0,
        stride: 4,
        dwords,
        user_data: 4,
        slot: 1,
    };
    NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 32,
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
            RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 5,
                slot: 2,
            },
        ],
        used: vec![
            tbl(ResourceType::Srv, 0, 8),  // cube array @0 (s[8:15])
            tbl(ResourceType::Srv, 8, 8),  // 2D shadow @8 (s[16:23])
            tbl(ResourceType::Srv, 16, 8), // 2D array @16 (s[24:31])
            tbl(ResourceType::Srv, 24, 4), // buffer SRV @24 (s[32:35])
            tbl(ResourceType::Uav, 32, 4), // output UAV @32 (s[36:39])
            UsedResource {
                kind: ResourceType::Sampler,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 4,
                dwords: 4,
                user_data: 5,
                slot: 2,
            },
        ],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 6 << 1,
            threads: [32, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

fn texture_table_setup() -> Vec<u32> {
    // SMEM s_load_dwordx8 / s_load_dwordx4 encoding:
    // w0 = 0xF400_0000 | (op << 18) | (sdst << 6) | (sbase >> 1)
    // w1 = 0xFA00_0000 | (byte_offset & 0x1FFFFF)
    // op: 0x02 = s_load_dwordx4, 0x03 = s_load_dwordx8
    let sload = |op: u32, sdst: u32, sbase: u32, off: u32| -> [u32; 2] {
        [
            0xF400_0000 | (op << 18) | (sdst << 6) | (sbase >> 1),
            0xFA00_0000 | (off & 0x1F_FFFF),
        ]
    };

    let mut w = Vec::new();
    // Prepare 64-bit table pointers in s[6:7] (resources) and s[40:41] (sampler):
    w.push(sop1(0x03, 6, 4));
    w.push(sop1(0x03, 7, CONST_0));
    w.push(sop1(0x03, 40, 5));
    w.push(sop1(0x03, 41, CONST_0));
    w.extend(sload(0x03, 8, 6, 0x00));  // s[8:15]  = cube array SRV
    w.extend(sload(0x03, 16, 6, 0x20)); // s[16:23] = 2D shadow SRV
    w.extend(sload(0x03, 24, 6, 0x40)); // s[24:31] = 2D array SRV
    w.extend(sload(0x02, 32, 6, 0x60)); // s[32:35] = buffer SRV
    w.extend(sload(0x02, 36, 6, 0x80)); // s[36:39] = output UAV
    w.extend(sload(0x02, 44, 40, 0x00)); // s[44:47] = sampler
    w
}

#[test]
fn a16_sample_grad_dxil_uses_full_gradients_and_packed_coordinates() {
    let mut w = texture_table_setup();
    // Four distinct f32 gradients and two distinct f16 coordinates in v11.
    for (reg, bits) in [
        (1, 1.0f32.to_bits()), (7, 2.0f32.to_bits()),
        (5, 3.0f32.to_bits()), (9, 4.0f32.to_bits()), (11, 0x4600_4500),
    ] {
        w.extend([vop1(0x01, reg, 255), bits]);
    }
    let [op, operands] = mimg_inst(0x22, 1, 1, 12, 1, 8, 44);
    w.extend([op | 2, operands | (1 << 30), 0x0b09_0507]);
    w.extend(buffer_store_dword(12, 0, 36));
    w.push(sopp(0x01, 0));

    for wave64 in [false, true] {
        let mut native = make_tex_cs(&w);
        native.wave64 = wave64;
        let _host = HostWave::set(if wave64 { 64 } else { 32 });
        lower_native(&native, Vec::new()).expect("lower A16 sample");
        let listing = super::shader::LISTING.with(|l| l.take());
        // The first DXIL argument identifies the intrinsic (63 = sampleGrad).
        let call = listing.lines().find(|line| line.contains(" = Call(") && line.contains("[Int(63), "))
            .expect("sampleGrad call");
        let (_, args) = call.split_once('[').unwrap();
        let args: Vec<_> = args.trim_end_matches("])").split(", ").collect();
        for (slot, gradient) in [(10, 1.0f32), (11, 2.0), (13, 3.0), (14, 4.0)] {
            assert_eq!(args[slot], format!("Float({})", gradient.to_bits()), "{call}");
        }
        for (coord, half) in [(args[3], 0x4500), (args[4], 0x4600)] {
            let definition = format!("{coord} = Call(");
            let conversion = listing.lines().map(str::trim).find(|line| line.starts_with(&definition))
                .expect("coordinate conversion");
            assert!(conversion.ends_with(&format!("[Int(131), Int({half})])")), "{conversion}");
        }
    }
}

#[test]
fn pr638_cube_array_cmp_gather_tbuffer_d16_and_pixel_loop_limit_validate() {
    let _hw = HostWave::set(32);

    // 1. Compute shader exercising PR #638 lowering additions:
    //    - `image_sample` with `dim = 3` (`TextureCubeArray`, `cube_direction` returning `(dir, slice)`)
    //    - `image_sample_c` with `dim = 1` and non-zero `dmask = 0x2` (`channels = vec![0]`)
    //    - `image_gather4_l` with `dim = 5` (`Texture2DArray`)
    //    - `tbuffer_load_format_d16_xyzw` (format 69 = 16_16_16_16_UINT, format 71 = 16_16_16_16_FLOAT)
    //    - `v_cvt_u16_f16` / `v_cvt_i16_f16` (`is_nan_f32` guard)
    let mut w = texture_table_setup();
    // Coordinates in v[1..4]:
    w.push(vop1(0x01, 1, CONST_0 + 1)); // s / u
    w.push(vop1(0x01, 2, CONST_0 + 1)); // t / v
    w.push(vop1(0x01, 3, CONST_0 + 2)); // face / slice
    w.push(vop1(0x01, 4, CONST_0));     // lod / cmp
    w.push(vop2(0x1A, 10, CONST_0 + 4, 0)); // v10 = tid * 16

    // a) TextureCubeArray (`dim = 3`, `image_sample_lz` op = 0x27, dmask = 0xF):
    w.extend(mimg_inst(0x27, 0xF, 3, 12, 1, 8, 44));
    // b) `image_sample_c_lz` (`op = 0x2F`, `dim = 1`, `dmask = 0x2`, addr = [cmp, u, v] in v[1..3]):
    w.extend(mimg_inst(0x2F, 0x2, 1, 16, 1, 16, 44));
    // c) `image_gather4_l` on `Texture2DArray` (`op = 0x44`, `dim = 5`, `dmask = 0x1`, addr = [u, v, slice, lod] in v[1..4]):
    w.extend(mimg_inst(0x44, 0x1, 5, 20, 1, 24, 44));
    // d) `tbuffer_load_format_d16_xyzw` (`op = 0x0B`), format 71 (16_16_16_16_FLOAT) & format 69 (16_16_16_16_UINT):
    w.extend(mtbuf_load(0x0B, 71, 24, 10, 32));
    w.extend(mtbuf_load(0x0B, 69, 26, 10, 32));
    // e) `v_cvt_u16_f16` (0x52) & `v_cvt_i16_f16` (0x53):
    w.push(vop1(0x52, 28, vgpr(24)));
    w.push(vop1(0x53, 29, vgpr(25)));
    // Combine and store:
    w.push(vop2(0x25, 12, vgpr(16), 12));
    w.push(vop2(0x25, 13, vgpr(20), 13));
    w.push(vop2(0x25, 14, vgpr(28), 14));
    w.push(vop2(0x25, 15, vgpr(29), 15));
    w.push(vop2(0x25, 15, vgpr(26), 15));
    w.extend(buffer_store_dwordx4(12, 10, 36));
    w.push(sopp(0x01, 0));

    let native = make_tex_cs(&w);
    let mut lowered = lower_native(&native, Vec::new()).expect("PR #638 compute ops lower");
    validate_dxil(&mut lowered.dxil);

    // 2. Pixel shader with an active scalar loop (tests raised LOOP_LIMIT = 512 compiles & validates):
    let mut wp = Vec::new();
    wp.push(sop1(0x03, 16, CONST_0));
    wp.push(vop1(0x01, 0, CONST_0));
    let l_hdr = wp.len();
    wp.push(vop2(0x25, 0, CONST_0 + 1, 0));
    wp.push(sop2(0x00, 16, 16, CONST_0 + 1));
    wp.push(sopc(0x0A, 16, 0)); // s_cmp_lt_u32 s16, s0
    let br_back = wp.len();
    wp.push(sopp(0x05, (l_hdr as isize - (br_back as isize + 1)) as i16));
    wp.extend(exp_inst(0, 0x1, true, true, [0, 0, 0, 0]));
    wp.push(sopp(0x01, 0));
    let mut ps_low = lower_native(&ps_native(&wp, 4 << 1, 0), vec![sv_target(1, 9)])
        .expect("pixel shader loop lowers");
    validate_dxil(&mut ps_low.dxil);
}

#[test]
fn pr757_fmac_accumulator_abs_and_neg_modifiers_lower_and_validate() {
    let _hw = HostWave::set(32);

    let build = |op: u32, abs: u32, neg: u32, opsel: u32| -> lower::Lowered {
        let mut w = load_srv_uav();
        w.push(vop2(0x1A, 10, CONST_0 + 2, 0)); // v10 = tid * 4
        w.extend(buffer_load_dword(1, 10, 8)); // v1 = a
        w.extend(buffer_load_dword(2, 10, 8)); // v2 = b
        w.extend(buffer_load_dword(3, 10, 8)); // v3 = acc
        w.extend(vop3_mod(op, 3, vgpr(1), vgpr(2), 0, abs, neg, opsel));
        w.extend(buffer_store_dword(3, 10, 12));
        w.push(sopp(0x01, 0));
        lower_native(&cs_native(&w, false, [32, 1, 1], 0), Vec::new())
            .expect("v_fmac/v_mac lowers")
    };

    for (name, op, opsel) in [
        ("v_fmac_f32", 0x12B, 0),
        ("v_mac_f32", 0x11F, 0),
        ("v_mac_legacy_f32", 0x106, 0),
        ("v_fmac_f16_lo", 0x136, 0),
        ("v_fmac_f16_hi", 0x136, 0b1000),
    ] {
        let mut plain = build(op, 0, 0, opsel);
        let mut abs_acc = build(op, 0b100, 0, opsel);
        let mut neg_acc = build(op, 0, 0b100, opsel);
        let mut abs_neg_acc = build(op, 0b100, 0b100, opsel);
        assert_ne!(
            plain.dxil, abs_acc.dxil,
            "{name}: VOP3 abs bit 2 must apply fabs to implicit accumulator"
        );
        assert_ne!(
            plain.dxil, neg_acc.dxil,
            "{name}: VOP3 neg bit 2 must apply fneg to implicit accumulator"
        );
        assert_ne!(
            abs_acc.dxil, abs_neg_acc.dxil,
            "{name}: VOP3 abs+neg bit 2 must apply both to implicit accumulator"
        );
        validate_dxil(&mut plain.dxil);
        validate_dxil(&mut abs_acc.dxil);
        validate_dxil(&mut neg_acc.dxil);
        validate_dxil(&mut abs_neg_acc.dxil);
    }
}

#[test]
fn intel_wave_lane_count_min_emits_wave_size_32_for_lds_and_wave_ops() {
    let _hw = HostWave::set(32);
    assert_eq!(super::wave_lane_count_min(), 32);

    // 1. Wave32 compute shader WITH LDS (`[8, 8, 1]` and `[16, 1, 1]`):
    let mut w_lds = load_srv_uav();
    w_lds.push(vop2(0x1A, 10, CONST_0 + 2, 0)); // v10 = tid * 4
    w_lds.extend(buffer_load_dword(1, 10, 8));
    w_lds.extend(ds_inst(0x0D, 0, 10, 1, 0, 0, 0)); // ds_write_b32 v10, v1
    w_lds.push(sopp(0x0A, 0)); // s_barrier
    w_lds.extend(ds_inst(0x36, 2, 10, 0, 0, 0, 0)); // ds_read_b32 v2, v10
    w_lds.extend(buffer_store_dword(2, 10, 12));
    w_lds.push(sopp(0x01, 0));

    // On a Wave32-min host (NVIDIA), no `[WaveSize(32)]` is needed:
    {
        let _min = HostMinWave::set(32);
        let mut l = lower_native(&cs_native(&w_lds, false, [8, 8, 1], 512), Vec::new())
            .expect("LDS CS lowers on min=32");
        assert_eq!(l.wave_size, None);
        let (min_w, max_w, threads) = psv0_info(&l.dxil);
        assert_eq!((min_w, max_w, threads), (0, u32::MAX, [8, 8, 1]));
        validate_dxil(&mut l.dxil);
    }

    // On a SIMD16-min host (Intel Arc/Xe, `WaveLaneCountMin = 16`), LDS CS MUST emit `[WaveSize(32)]`:
    {
        let _min = HostMinWave::set(16);
        assert_eq!(super::wave_lane_count_min(), 16);
        for (dims, expected_threads) in [([8, 8, 1], [64, 1, 1]), ([16, 1, 1], [16, 1, 1])] {
            let mut l = lower_native(&cs_native(&w_lds, false, dims, 512), Vec::new())
                .expect("LDS CS lowers on min=16");
            assert_eq!(l.wave_size, Some(32), "dims={dims:?}");
            let (min_w, max_w, threads) = psv0_info(&l.dxil);
            assert_eq!(
                (min_w, max_w, threads),
                (32, 32, expected_threads),
                "PSV0 must pin WaveSize(32) on SIMD16 host for dims={dims:?}"
            );
            validate_dxil(&mut l.dxil);
        }
    }

    // 2. Wave32 CS WITHOUT LDS that uses `v_readfirstlane_b32`: pins `[WaveSize(32)]` on min=16.
    let mut w_wave = load_srv_uav();
    w_wave.push(vop2(0x1A, 10, CONST_0 + 2, 0));
    w_wave.extend(buffer_load_dword(1, 10, 8));
    w_wave.push(vop1(0x02, 16, vgpr(1))); // v_readfirstlane_b32 s16, v1
    w_wave.push(vop1(0x01, 2, 16));
    w_wave.extend(buffer_store_dword(2, 10, 12));
    w_wave.push(sopp(0x01, 0));
    {
        let _min = HostMinWave::set(16);
        let mut l = lower_native(&cs_native(&w_wave, false, [32, 1, 1], 0), Vec::new())
            .expect("wave-op CS lowers on min=16");
        assert_eq!(l.wave_size, Some(32));
        let (min_w, max_w, _) = psv0_info(&l.dxil);
        assert_eq!((min_w, max_w), (32, 32));
        validate_dxil(&mut l.dxil);
    }

    // 3. Pure-ALU Wave32 CS (no LDS, no wave ops): stays unpinned even on min=16.
    let mut w_alu = load_srv_uav();
    w_alu.push(vop2(0x1A, 10, CONST_0 + 2, 0));
    w_alu.extend(buffer_load_dword(1, 10, 8));
    w_alu.push(vop2(0x25, 2, CONST_0 + 1, 1));
    w_alu.extend(buffer_store_dword(2, 10, 12));
    w_alu.push(sopp(0x01, 0));
    {
        let _min = HostMinWave::set(16);
        let mut l = lower_native(&cs_native(&w_alu, false, [32, 1, 1], 0), Vec::new())
            .expect("pure-ALU CS lowers on min=16");
        assert_eq!(l.wave_size, None);
        let (min_w, max_w, _) = psv0_info(&l.dxil);
        assert_eq!((min_w, max_w), (0, u32::MAX));
        validate_dxil(&mut l.dxil);
    }

    // 4. Console Wave64 CS with group > 64 + LDS (e.g. 128x1x1 and 16x16x1) and
    //    console Wave64 CS with `v_readfirstlane_b32` (no LDS): on a 32..32 host
    //    (NVIDIA) they stay unpinned (`None`), while on a 16..32 host (Intel Arc)
    //    they MUST pin `[WaveSize(32)]` so the driver never executes them in SIMD16.
    {
        let _min = HostMinWave::set(32);
        let mut l_lds = lower_native(&cs_native(&w_lds, true, [128, 1, 1], 512), Vec::new())
            .expect("Wave64 LDS CS lowers on min=32");
        assert_eq!(l_lds.wave_size, None);
        let (min_w, max_w, threads) = psv0_info(&l_lds.dxil);
        assert_eq!((min_w, max_w, threads), (0, u32::MAX, [128, 1, 1]));
        validate_dxil(&mut l_lds.dxil);

        let mut l_rfl = lower_native(&cs_native(&w_wave, true, [64, 1, 1], 0), Vec::new())
            .expect("Wave64 readfirstlane CS lowers on min=32");
        assert_eq!(l_rfl.wave_size, None);
        validate_dxil(&mut l_rfl.dxil);
    }
    {
        let _min = HostMinWave::set(16);
        for (dims, expected_threads) in [([128, 1, 1], [128, 1, 1]), ([16, 16, 1], [256, 1, 1])] {
            let mut l = lower_native(&cs_native(&w_lds, true, dims, 512), Vec::new())
                .expect("Wave64 LDS CS lowers on min=16");
            assert_eq!(l.wave_size, Some(32), "dims={dims:?}");
            let (min_w, max_w, threads) = psv0_info(&l.dxil);
            assert_eq!((min_w, max_w, threads), (32, 32, expected_threads));
            validate_dxil(&mut l.dxil);
        }
        for (dims, expected_threads) in [([64, 1, 1], [64, 1, 1]), ([8, 8, 1], [64, 1, 1]), ([1, 1, 1], [1, 1, 1])] {
            let mut l = lower_native(&cs_native(&w_wave, true, dims, 0), Vec::new())
                .expect("Wave64 readfirstlane CS lowers on min=16");
            assert_eq!(l.wave_size, Some(32), "dims={dims:?}");
            let (min_w, max_w, threads) = psv0_info(&l.dxil);
            assert_eq!((min_w, max_w, threads), (32, 32, expected_threads));
            validate_dxil(&mut l.dxil);
        }
    }
}

struct EarlyDepthGuard(Option<bool>);

impl EarlyDepthGuard {
    fn set(on: bool) -> Self {
        Self(super::TEST_EARLY_DEPTH_RECOVER.replace(Some(on)))
    }
}

impl Drop for EarlyDepthGuard {
    fn drop(&mut self) {
        super::TEST_EARLY_DEPTH_RECOVER.set(self.0);
    }
}

#[test]
fn gfx10_early_depth_recovery_enables_for_opaque_ps_and_skips_depth_export_ps() {
    let _hw = HostWave::set(32);

    // 1. Opaque PS with db_shader_control = 0 (console did not set DEPTH_BEFORE_SHADER).
    let mut w_opaque = vec![
        vop1(0x01, 0, 0),
        vop1(0x01, 1, 1),
        vop1(0x01, 2, 2),
        vop1(0x01, 3, 3),
    ];
    w_opaque.extend(exp_inst(0, 0xF, true, true, [0, 1, 2, 3]));
    w_opaque.push(sopp(0x01, 0));

    let off = {
        let _g = EarlyDepthGuard::set(false);
        let mut l = lower_native(&ps_native(&w_opaque, 4 << 1, 0), vec![sv_target(4, 9)])
            .expect("opaque PS lowers (off)");
        validate_dxil(&mut l.dxil);
        l.dxil
    };
    let on = {
        let _g = EarlyDepthGuard::set(true);
        let mut l = lower_native(&ps_native(&w_opaque, 4 << 1, 0), vec![sv_target(4, 9)])
            .expect("opaque PS lowers (on)");
        validate_dxil(&mut l.dxil);
        l.dxil
    };
    assert_ne!(
        off, on,
        "opaque GFX10 PS without discard/UAV-writes/depth-write must emit EARLY_DEPTH when enabled"
    );

    // 2. Depth-exporting PS (`exp mrtd`, target = 8, SV_Depth): must stay unchanged (no EARLY_DEPTH).
    let mut w_depth = vec![vop1(0x01, 0, 0)];
    w_depth.extend(exp_inst(8, 0x1, true, true, [0, 0, 0, 0]));
    w_depth.push(sopp(0x01, 0));

    let depth_off = {
        let _g = EarlyDepthGuard::set(false);
        let mut l = lower_native(&ps_native(&w_depth, 4 << 1, 1), vec![sv_depth()])
            .expect("depth PS lowers (off)");
        validate_dxil(&mut l.dxil);
        l.dxil
    };
    let depth_on = {
        let _g = EarlyDepthGuard::set(true);
        let mut l = lower_native(&ps_native(&w_depth, 4 << 1, 1), vec![sv_depth()])
            .expect("depth PS lowers (on)");
        validate_dxil(&mut l.dxil);
        l.dxil
    };
    assert_eq!(
        depth_off, depth_on,
        "depth-exporting GFX10 PS must NOT get EARLY_DEPTH"
    );
}

struct DxilOptGuard(Option<u32>);

impl DxilOptGuard {
    fn set(mask: u32) -> Self {
        Self(super::TEST_DXIL_OPT.replace(Some(mask)))
    }
}

impl Drop for DxilOptGuard {
    fn drop(&mut self) {
        super::TEST_DXIL_OPT.set(self.0);
    }
}

#[test]
fn gfx10_dxil_opt_barriers_dedups_back_to_back_s_barrier_and_validates() {
    let _hw = HostWave::set(32);
    // Compute shader with LDS write, two back-to-back s_barriers, LDS read, and UAV store.
    let mut w = load_srv_uav();
    w.push(vop1(0x01, 1, 128)); // v1 = 0
    w.push(vop1(0x01, 2, 128 + 7)); // v2 = 7
    w.extend(ds_inst(0x0D, 0, 1, 2, 0, 0, 0)); // ds_write_b32 v1, v2
    w.push(sopp(0x0A, 0)); // s_barrier
    w.push(sopp(0x0A, 0)); // duplicate s_barrier
    w.extend(ds_inst(0x36, 3, 1, 0, 0, 0, 0)); // ds_read_b32 v3, v1
    w.extend(buffer_store_dword(3, 1, 12)); // store to UAV
    w.push(sopp(0x0A, 0)); // trailing orphan s_barrier
    w.push(sopp(0x01, 0)); // s_endpgm

    let native = cs_native(&w, false, [32, 1, 1], 512);

    let (off_dxil, off_listing) = {
        let _g = DxilOptGuard::set(0);
        let mut l = lower_native(&native, Vec::new()).expect("cs lowers (off)");
        validate_dxil(&mut l.dxil);
        (l.dxil, super::shader::LISTING.with(|s| s.take()))
    };
    let (on_dxil, on_listing) = {
        let _g = DxilOptGuard::set(super::bitcode::opt::DXIL_BARRIERS);
        let mut l = lower_native(&native, Vec::new()).expect("cs lowers (barriers)");
        validate_dxil(&mut l.dxil);
        (l.dxil, super::shader::LISTING.with(|s| s.take()))
    };
    let count_barriers = |s: &str| {
        s.lines()
            .filter(|l| l.contains(" = Call(") && l.contains("[Int(80), "))
            .count()
    };
    assert!(
        count_barriers(&on_listing) < count_barriers(&off_listing),
        "barriers pass must reduce barrier count:\noff:\n{off_listing}\non:\n{on_listing}"
    );
    assert_ne!(off_dxil, on_dxil);
}

#[test]
fn gfx10_dxil_opt_quad_folds_pixel_fine_derivatives_and_validates() {
    let _hw = HostWave::set(32);
    // ds_swizzle_b32 opcode is 0x35 (offset = 16-bit split across off0/off1).
    let swizzle = |vdst: u32, vsrc: u32, offset: u16| -> [u32; 2] {
        ds_inst(0x35, vdst, vsrc, 0, 0, (offset & 0xFF) as u8, (offset >> 8) as u8)
    };
    let mut w = vec![];
    // Fine X: [1,1,3,3] (0x80F5) - [0,0,2,2] (0x80A0) on v0 -> v4
    w.extend(swizzle(1, 0, 0x80F5));
    w.extend(swizzle(2, 0, 0x80A0));
    w.push(vop2(0x04, 4, vgpr(1), 2)); // v_sub_f32 v4, v1, v2
    // Fine Y: [2,3,2,3] (0x80EE) - [0,1,0,1] (0x8044) on v0 -> v5
    w.extend(swizzle(1, 0, 0x80EE));
    w.extend(swizzle(2, 0, 0x8044));
    w.push(vop2(0x04, 5, vgpr(1), 2)); // v_sub_f32 v5, v1, v2
    w.extend(exp_inst(0, 0xF, true, true, [4, 5, 0, 0]));
    w.push(sopp(0x01, 0));

    let native = ps_native(&w, 4 << 1, 0);
    let (off_dxil, off_listing) = {
        let _g = DxilOptGuard::set(0);
        let mut l = lower_native(&native, vec![sv_target(4, 9)]).expect("ps lowers (off)");
        validate_dxil(&mut l.dxil);
        (l.dxil, super::shader::LISTING.with(|s| s.take()))
    };
    let (on_dxil, on_listing) = {
        let _g = DxilOptGuard::set(super::bitcode::opt::DXIL_QUAD);
        let mut l = lower_native(&native, vec![sv_target(4, 9)]).expect("ps lowers (quad)");
        validate_dxil(&mut l.dxil);
        (l.dxil, super::shader::LISTING.with(|s| s.take()))
    };
    assert!(
        off_listing.contains("[Int(123), "),
        "baseline must emit quadOp (123):\n{off_listing}"
    );
    assert!(
        on_listing.contains("[Int(85), ") && on_listing.contains("[Int(86), "),
        "quad pass must fold to DerivFineX (85) and DerivFineY (86):\n{on_listing}"
    );
    assert!(
        !on_listing.contains("[Int(123), ") && !on_listing.contains("[Int(122), "),
        "quad pass must eliminate all dead quad ops and quad_position:\n{on_listing}"
    );
    assert_ne!(off_dxil, on_dxil);
}

#[test]
fn dxil_opt_all_with_direct_bindings_phase_a_corpus_validates() {
    use super::bitcode::opt::DXIL_ALL;
    use super::direct::{DirectBindings, with_direct_bindings};
    use crate::native::{ResourceType, RootType};

    let candidates = [
        r"E:\vt\tmp\shaderdiff\corpus\created-shaders.bin",
        r"E:\vt\localappdata-victory\cache\pipelines\created-shaders.bin",
    ];
    let Some(data) = candidates.iter().find_map(|p| std::fs::read(p).ok()) else {
        eprintln!("no real title corpus on E:\\vt; skipping direct-bindings + dxil-opt check");
        return;
    };
    if data.len() < 8 || &data[..8] != b"VICPSHD1" {
        return;
    }

    struct NvGuard(Option<bool>);
    impl Drop for NvGuard {
        fn drop(&mut self) {
            super::lower::TEST_HOST_NVIDIA.set(self.0);
        }
    }
    let _hw = HostWave::set(32);
    let _nv = NvGuard(super::lower::TEST_HOST_NVIDIA.replace(Some(true)));

    let mut validator =
        super::validator::Validator::load(super::validator::Validator::default_path().as_deref())
            .ok();

    let mut off = 8usize;
    let mut tested = 0usize;
    let mut promoted_and_opted = 0usize;
    let mut validated = 0usize;
    while off + 4 <= data.len() && tested < 4 {
        let len = u32::from_le_bytes(data[off..off + 4].try_into().unwrap()) as usize;
        off += 4;
        if off + len > data.len() {
            break;
        }
        let blob = &data[off..off + len];
        off += len;

        // Quickly pick corpus shaders that have a table-bound CBV so Phase A promotes bindings.
        let Ok(c) = crate::dxbc::Container::parse(blob) else {
            continue;
        };
        let Ok(parsed) = super::translated_program(&c) else {
            continue;
        };
        if !parsed
            .used
            .iter()
            .any(|u| u.root == RootType::Table && u.kind == ResourceType::Cbv)
        {
            continue;
        }

        let Ok(base) = ({
            let _g = DxilOptGuard::set(0);
            with_direct_bindings(DirectBindings::Off, || super::translate(blob))
        }) else {
            continue;
        };
        let Ok(promoted_only) = ({
            let _g = DxilOptGuard::set(0);
            with_direct_bindings(DirectBindings::PhaseA, || super::translate(blob))
        }) else {
            continue;
        };
        if promoted_only.promoted_cbvs.is_empty() || promoted_only.dxil == base.dxil {
            continue;
        }

        let mut combined = {
            let _g = DxilOptGuard::set(DXIL_ALL);
            with_direct_bindings(DirectBindings::PhaseA, || super::translate(blob))
        }
        .expect("translate with XIAOHU_DIRECT_BINDINGS=a and XIAOHU_DXIL_OPT=all");

        let mut combined_b = {
            let _g = DxilOptGuard::set(DXIL_ALL);
            with_direct_bindings(DirectBindings::PhaseB, || super::translate(blob))
        }
        .expect("translate with XIAOHU_DIRECT_BINDINGS=b and XIAOHU_DXIL_OPT=all");
        assert!(combined_b.packed_shifts);

        assert!(combined.packed_shifts);
        assert_eq!(combined.promoted_cbvs, promoted_only.promoted_cbvs);
        if combined.dxil != promoted_only.dxil {
            promoted_and_opted += 1;
        }
        if let Some(v) = validator.as_mut() {
            let mut base_check = base.dxil.clone();
            if v.validate(&mut base_check).is_ok() {
                v.validate(&mut combined.dxil).unwrap_or_else(|e| {
                    panic!("dxil.dll rejected XIAOHU_DIRECT_BINDINGS=a + XIAOHU_DXIL_OPT=all: {e}")
                });
                v.validate(&mut combined_b.dxil).unwrap_or_else(|e| {
                    panic!("dxil.dll rejected XIAOHU_DIRECT_BINDINGS=b + XIAOHU_DXIL_OPT=all: {e}")
                });
                validated += 1;
            }
        }
        tested += 1;
    }

    assert!(
        tested > 0,
        "expected at least one corpus shader with promoted CBVs"
    );
    assert!(
        promoted_and_opted > 0,
        "expected XIAOHU_DXIL_OPT=all to modify at least one binding-promoted corpus shader"
    );
    if validator.is_some() {
        assert!(
            validated > 0,
            "expected at least one combined shader to validate via dxil.dll"
        );
    }
}

#[test]
#[ignore = "offline corpus coverage measurement on E:\\vt\\tmp\\shaderdiff\\corpus\\created-shaders.bin"]
fn corpus_dxil_opt_coverage() {
    use super::bitcode::opt::{DXIL_ALL, DXIL_BARRIERS, DXIL_MUL, DXIL_QUAD, DXIL_REGS, DXIL_WAVE};
    let path = std::env::var("XIAOHU_CORPUS_FILE")
        .unwrap_or_else(|_| r"E:\vt\tmp\shaderdiff\corpus\created-shaders.bin".to_string());
    let limit: usize = std::env::var("XIAOHU_CORPUS_LIMIT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(usize::MAX);
    let data = std::fs::read(&path).expect("read created-shaders.bin");
    assert_eq!(&data[..8], b"VICPSHD1");
    let mut blobs = Vec::new();
    let mut off = 8usize;
    while off + 4 <= data.len() && blobs.len() < limit {
        let len = u32::from_le_bytes(data[off..off + 4].try_into().unwrap()) as usize;
        off += 4;
        if off + len > data.len() {
            break;
        }
        blobs.push(&data[off..off + len]);
        off += len;
    }

    let _hw = HostWave::set(32);
    let prev_nv = super::lower::TEST_HOST_NVIDIA.replace(Some(true));
    let mut validator =
        super::validator::Validator::load(super::validator::Validator::default_path().as_deref())
            .ok();

    let count_insts = |listing: &str| listing.lines().filter(|l| l.starts_with("  %")).count();

    let passes: &[(&str, u32)] = &[
        ("barriers", DXIL_BARRIERS),
        ("mul", DXIL_MUL),
        ("quad", DXIL_QUAD),
        ("wave", DXIL_WAVE),
        ("regs", DXIL_REGS),
        ("all", DXIL_ALL),
    ];

    let mut translated = 0usize;
    let mut base_insts_total = 0usize;
    let mut touched = [0usize; 6];
    let mut validated_ok = [0usize; 6];
    let mut validated_fail = [0usize; 6];
    let mut base_insts_touched = [0usize; 6];
    let mut opt_insts_touched = [0usize; 6];

    for (idx, blob) in blobs.iter().enumerate() {
        if idx > 0 && idx % 250 == 0 {
            eprintln!("CORPUS progress {idx}/{} (translated={translated})", blobs.len());
        }
        let (base_dxil, base_insts) = {
            let _g = DxilOptGuard::set(0);
            let Ok(hs) = super::translate(blob) else {
                continue;
            };
            let listing = super::shader::LISTING.with(|s| s.take());
            (hs.dxil, count_insts(&listing))
        };
        translated += 1;
        base_insts_total += base_insts;

        for (pi, &(_, mask)) in passes.iter().enumerate() {
            let _g = DxilOptGuard::set(mask);
            let Ok(mut hs) = super::translate(blob) else {
                continue;
            };
            let listing = super::shader::LISTING.with(|s| s.take());
            if hs.dxil != base_dxil {
                let opt_insts = count_insts(&listing);
                touched[pi] += 1;
                base_insts_touched[pi] += base_insts;
                opt_insts_touched[pi] += opt_insts;
                if let Some(v) = validator.as_mut()
                    && validated_ok[pi] + validated_fail[pi] < 64
                {
                    match v.validate(&mut hs.dxil) {
                        Ok(()) => validated_ok[pi] += 1,
                        Err(e) => {
                            eprintln!("VALIDATION FAIL pass={} err={e}", passes[pi].0);
                            validated_fail[pi] += 1;
                        }
                    }
                }
            }
        }
    }

    super::lower::TEST_HOST_NVIDIA.set(prev_nv);
    eprintln!("CORPUS total_blobs={} translated={} base_insts_total={}", blobs.len(), translated, base_insts_total);
    for (pi, &(name, _)) in passes.iter().enumerate() {
        let delta = opt_insts_touched[pi] as isize - base_insts_touched[pi] as isize;
        eprintln!(
            "PASS {name}: touched={}/{translated} base_insts={} opt_insts={} delta={delta:+} validated={}/{}",
            touched[pi],
            base_insts_touched[pi],
            opt_insts_touched[pi],
            validated_ok[pi],
            validated_ok[pi] + validated_fail[pi],
        );
        assert_eq!(validated_fail[pi], 0, "DXIL validation failed for pass {name}");
    }
}
