//! The default translation of the float instructions with opt-in fast paths (`XIAOHU_FAST_MED3`,
//! `XIAOHU_HOST_F32TOF16`, and `XIAOHU_IEEE_MUL`, which no longer has one): with the switches unset,
//! each program's DXIL is the one the translator gave before they existed, byte for byte. A test
//! binary of its own, so that no other test changes the host settings while it translates.

use xiaohu_shader::dxbc::Container;
use xiaohu_shader::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use xiaohu_shader::{emit, io, ir, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;

const fn vgpr(n: u16) -> u16 {
    256 + n
}

const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
    0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
}

const fn s_load_dwordx4(dst: u8, base: u8) -> [u32; 2] {
    [0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1), 125 << 25]
}

const fn vop1(op: u16, vdst: u8, src0: u16) -> u32 {
    0x7E00_0000 | (vdst as u32) << 17 | (op as u32) << 9 | (src0 as u32 & 0x1FF)
}

const fn vop2(op: u8, vdst: u8, vsrc1: u8, src0: u16) -> u32 {
    (op as u32) << 25 | (vdst as u32) << 17 | (vsrc1 as u32) << 9 | (src0 as u32 & 0x1FF)
}

const fn vop3(op: u16, vdst: u8, src0: u16, src1: u16, src2: u16) -> [u32; 2] {
    [
        0x35 << 26 | (op as u32 & 0x3FF) << 16 | vdst as u32,
        (src2 as u32 & 0x1FF) << 18 | (src1 as u32 & 0x1FF) << 9 | (src0 as u32 & 0x1FF),
    ]
}

const fn buffer_store_dword(vdata: u8, srsrc: u8, byte_off: u16) -> [u32; 2] {
    [
        0x38 << 26 | 0x1C << 18 | (byte_off as u32 & 0xFFF),
        0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8,
    ]
}

/// A console compute program in waves of 32: the 4 dwords of root constants in `s0..s3`, copied
/// to `v1..v4`, then `body`, then `v0` stored to byte 0 of a raw buffer from a table.
fn program(body: &[u32]) -> NativeProgram {
    let mut words = vec![s_mov_b32(5, 0x80)];
    words.extend_from_slice(&s_load_dwordx4(8, 4));
    for i in 0..4u8 {
        words.push(vop1(0x001, i + 1, u16::from(i)));
    }
    words.extend_from_slice(body);
    words.extend_from_slice(&buffer_store_dword(0, 8, 0));
    words.push(S_ENDPGM);
    NativeProgram {
        stage: HwStage::Cs,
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
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1,
            threads: [64, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

fn translate(native: &NativeProgram) -> Vec<u8> {
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, native).expect("io::raise");
    let c = Container {
        digest: [0; 16],
        version: (0, 0),
        size: 0,
        parts: Vec::new(),
        raw: &[],
    };
    emit::emit(&c, native, &p, &st, &io, &res).expect("emit").dxil
}

/// Each program's DXIL with every switch unset, for a host of each kind:
/// - `XIAOHU_FAST_MED3` and `XIAOHU_HOST_F32TOF16` are off by default, and `XIAOHU_HOST_FLOAT`
///   defaults to 0 on NVIDIA as well in this build, so `nvidia=true` matches `nvidia=false`.
/// - `v_mac_legacy_f32` and `v_mad_legacy_f32` lower to identical DXIL.
/// - Setting `XIAOHU_FAST_MED3=0`, `XIAOHU_HOST_F32TOF16=0`, `XIAOHU_IEEE_MUL=1`, and
///   `XIAOHU_IEEE_MUL_KEEP=1` in a child process produces the exact same 20 `(len, blake3)`
///   digests byte-for-byte.
#[test]
fn float_fast_paths_unset_translate_as_before_them() {
    let dump_only = std::env::var_os("XIAOHU_TEST_FLOAT_DXIL_DUMP").is_some();
    if !dump_only {
        let mut names = xiaohu_shader::SWITCHES.iter().chain(&["XIAOHU_HOST_FLOAT"]);
        if let Some(name) = names.find(|&&name| std::env::var_os(name).is_some()) {
            eprintln!("{name} is set, and these digests are of the default translation; skipped");
            return;
        }
    }
    assert!(!emit::host_f32tof16_asked(), "XIAOHU_HOST_F32TOF16 must be off by default");
    assert!(!emit::host_f32tof16(), "host_f32tof16 must be off by default");

    let [med3, sources] = vop3(0x157, 0, vgpr(1), vgpr(2), vgpr(3));
    // Inline constants: 242 is 1.0, 243 -1.0, 244 2.0.
    let programs: [(&str, &[u32]); 10] = [
        ("v_mul_legacy_f32", &[vop2(0x07, 0, 2, vgpr(1))]),
        ("v_mul_legacy_f32 by 2.0", &[vop2(0x07, 0, 1, 244)]),
        ("v_mac_legacy_f32", &[vop1(0x001, 0, vgpr(3)), vop2(0x06, 0, 2, vgpr(1))]),
        ("v_mad_legacy_f32", &vop3(0x140, 0, vgpr(1), vgpr(2), vgpr(3))),
        ("v_med3_f32", &[med3, sources]),
        ("v_med3_f32 to -1.0 and 1.0", &vop3(0x157, 0, vgpr(1), 243, 242)),
        // s_setreg_b32 hwreg(HW_REG_MODE, 9, 1), s3; s_nop 7: MODE.IEEE known at run time only.
        ("v_med3_f32, MODE.IEEE from s3", &[0xB983_0241, 0xBF80_0007, med3, sources]),
        ("v_med3_f16", &vop3(0x357, 0, vgpr(1), vgpr(2), vgpr(3))),
        ("v_cvt_pkrtz_f16_f32", &[vop2(0x2F, 0, 2, vgpr(1))]),
        ("v_cvt_f16_f32", &[vop1(0x00A, 0, vgpr(1))]),
    ];
    emit::set_host_max_wave(32);
    let mut digests = Vec::with_capacity(20);
    for nvidia in [false, true] {
        emit::set_host_nvidia(nvidia);
        for (name, body) in programs {
            let dxil = translate(&program(body));
            let hex = blake3::hash(&dxil).to_hex().to_string();
            let line = format!("DIGEST|{name}|{nvidia}|{}|{hex}", dxil.len());
            if dump_only {
                println!("{line}");
            }
            digests.push((name, nvidia, dxil.len(), hex, line));
        }
    }
    emit::set_host_nvidia(false);
    if dump_only {
        return;
    }

    // With XIAOHU_HOST_FLOAT defaulting to 0 on NVIDIA too, nvidia=true matches nvidia=false.
    for i in 0..10 {
        assert_eq!(
            (digests[i].2, &digests[i].3),
            (digests[10 + i].2, &digests[10 + i].3),
            "{}: nvidia=true drifted from nvidia=false with default switches",
            digests[i].0
        );
    }
    // v_mac_legacy_f32 and v_mad_legacy_f32 emit byte-identical DXIL.
    assert_eq!((digests[2].2, &digests[2].3), (digests[3].2, &digests[3].3));

    // Explicit off + legacy no-op mul switches must produce byte-identical DXIL for all 20 cases.
    let out = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", "float_fast_paths_unset_translate_as_before_them", "--nocapture"])
        .env("XIAOHU_TEST_FLOAT_DXIL_DUMP", "1")
        .env("XIAOHU_FAST_MED3", "0")
        .env("XIAOHU_HOST_F32TOF16", "0")
        .env("XIAOHU_IEEE_MUL", "1")
        .env("XIAOHU_IEEE_MUL_KEEP", "1")
        .output()
        .expect("run child process with explicit off / no-op float switches");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "child failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let child_lines: Vec<&str> = stdout.lines().filter(|l| l.starts_with("DIGEST|")).collect();
    let expected_lines: Vec<&str> = digests.iter().map(|d| d.4.as_str()).collect();
    assert_eq!(child_lines, expected_lines, "DXIL changed under explicit-off / no-op switches");
}
