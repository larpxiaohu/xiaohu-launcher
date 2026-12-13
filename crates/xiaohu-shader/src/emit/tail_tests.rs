use super::*;
use crate::native::{ComputeIo, ResourceType, RootParam, StageIo, UsedResource};
const S_ENDPGM: u32 = 0xBF81_0000;

fn native_of(body: &[u32], wave64: bool, threads: u32) -> NativeProgram {
    let mut words = vec![
        0xBE85_0380, // s_mov_b32 s5, 0
        0x3D << 26 | 0x02 << 18 | 8 << 6 | 2,
        125 << 25, // s_load_dwordx4 s[8:11], s[4:5], 0
    ];
    words.extend_from_slice(body);
    words.push(S_ENDPGM);
    NativeProgram {
        stage: HwStage::Cs,
        wave64,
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
            rsrc2: 5 << 1, // 5 user SGPRs: s0..s4
            threads: [threads, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

#[test]
fn partial_wave_sizes_validate_without_changing_group_dimensions() {
    let bytes = container::build(&[]);
    let container = Container::parse(&bytes).unwrap();
    let previous = lower::TEST_HOST_WAVE32.replace(Some(true));
    for threads in [33, 36, 48, 64] {
        let native = native_of(
            &[
                0xD765_0002,
                0x0001_00C1,
                0xD766_0002,
                0x0002_04C1,
                0x3402_0082,
                0xE070_1000,
                0x8002_0201,
            ],
            true,
            threads,
        );
        let program = ir::build(&native.code, true, native.vgprs).unwrap();
        let st = structure::structure(&program).unwrap();
        let io = io::raise(&program, &native).unwrap();
        let res = resource::track(&program, &native.layout, native.stage, Some(&st)).unwrap();
        let (mut shader, width, _) =
            emit_program(&container, &native, &program, &st, &io, &res).unwrap();
        assert_eq!(width, Some(32));
        let psv = Container::parse(&shader.dxil)
            .unwrap()
            .part(FourCC::PSV0)
            .unwrap()
            .data;
        assert_eq!(u32::from_le_bytes(psv[40..44].try_into().unwrap()), threads);
        if let Ok(mut validator) =
            validator::Validator::load(validator::Validator::default_path().as_deref())
        {
            validator.validate(&mut shader.dxil).unwrap();
        }
    }
    lower::TEST_HOST_WAVE32.set(previous);
}
/// Groups that are not whole host waves of 32 (and an 8 x 8 control) on every adapter that
/// runs 32-lane waves, else WARP when it does: each thread stores its console lane + 1 at its
/// flattened thread index, so every one of the group's words must hold its own index + 1 and
/// the words past the group must stay zero. Skips (and says so) without such an adapter or
/// without the DXIL validator.
#[test]
fn partial_wave_covers_a_6_by_6_group_without_writing_past_it() {
    let _serial = super::host::GPU_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let Ok(mut validator) =
        validator::Validator::load(validator::Validator::default_path().as_deref())
    else {
        eprintln!("no DXIL validator; skipped");
        return;
    };
    let hosts = super::buffer_tests::gpu::wave_hosts_or_warp(32);
    if hosts.is_empty() {
        eprintln!("no adapter with 32-lane waves; skipped");
        return;
    }
    for (x, y) in [(6, 6), (12, 3), (33, 1), (7, 7), (8, 8)] {
        let threads = x * y;
        let mut native = native_of(
            &[
                0xD765_0002,
                0x0001_00C1,
                0xD766_0002,
                0x0002_04C1,
                0xD569_0003,
                0x0002_0200,
                0x4A06_0700,
                0x3408_0682,
                0x4A04_0481,
                0xE070_1000,
                0x8002_0204,
            ],
            true,
            threads,
        );
        native.io = StageIo::Cs(ComputeIo {
            rsrc2: (5 << 1) | (1 << 11),
            threads: [x, y, 1],
        });
        let bytes = container::build(&[]);
        let container = Container::parse(&bytes).unwrap();
        let program = ir::build(&native.code, true, native.vgprs).unwrap();
        let previous = lower::TEST_HOST_WAVE32.replace(Some(true));
        let result = translate_built(&container, &native, &program);
        lower::TEST_HOST_WAVE32.set(previous);
        let mut shader = result.unwrap();
        validator.validate(&mut shader.dxil).unwrap();
        let n = threads as usize;
        for (adapter, host) in &hosts {
            let words =
                super::buffer_tests::gpu::run_words(host, &shader, [x, 0, 0, 0], 64).unwrap();
            let want: Vec<u32> = (1..=threads).collect();
            assert_eq!(&words[..n], &want[..], "{adapter}: {x} x {y}");
            assert!(words[n..].iter().all(|&w| w == 0), "{adapter}: {x} x {y} wrote past the group: {:?}", &words[n..]);
            eprintln!("{adapter}: {x} x {y}: all {n} values and {} padding words matched", 64 - n);
        }
    }
}

/// The allocation `wave_base` makes for a group that is not whole host waves of 32, modelled
/// on the CPU for host wave layouts a GPU might choose: full waves count up from 0 in steps of
/// 32 (the counter's low half), partial waves take their active lane count from the top (the
/// high half), each lane adds its rank among its wave's active lanes. In any order of arrival
/// every thread gets a distinct index below the group size; with one partial wave whose lanes
/// start at 0 that is the group's final threads in lane order.
#[test]
fn partial_wave_allocation_is_dense_for_any_wave_layout() {
    fn indices(group: u32, waves: &[u32], order: &[usize]) -> Vec<(usize, u32, u32)> {
        let mut counter = 0u32;
        let mut out = Vec::new();
        for &w in order {
            let lo = waves[w];
            let count = lo.count_ones();
            let add = if count < 32 { count << 16 } else { 32 };
            let old = counter;
            counter += add;
            let base = if count < 32 { group - (old >> 16) - count } else { old & 0xFFFF };
            for lane in 0..32 {
                if lo >> lane & 1 != 0 {
                    let rank = (lo & ((1u32 << lane) - 1)).count_ones();
                    out.push((w, lane, base + rank));
                }
            }
        }
        out
    }
    let low = |n: u32| if n == 32 { u32::MAX } else { (1u32 << n) - 1 };
    let layouts: Vec<(u32, Vec<u32>)> = vec![
        (36, vec![u32::MAX, 0xF]),
        (36, vec![u32::MAX, 0xF0]),
        (36, vec![u32::MAX, 0x8000_0007]),
        (36, vec![low(18), low(18) << 7]),
        (100, vec![u32::MAX, 0b1010_1010, u32::MAX, u32::MAX]),
        (1000, (0..31).map(|_| u32::MAX).chain([low(8)]).collect()),
        (1023, (0..31).map(|_| u32::MAX).chain([low(31) << 1]).collect()),
    ];
    for (group, waves) in layouts {
        assert_eq!(waves.iter().map(|w| w.count_ones()).sum::<u32>(), group);
        let forward: Vec<usize> = (0..waves.len()).collect();
        let backward: Vec<usize> = forward.iter().rev().copied().collect();
        for order in [forward, backward] {
            let got = indices(group, &waves, &order);
            let mut seen: Vec<u32> = got.iter().map(|g| g.2).collect();
            seen.sort_unstable();
            assert_eq!(seen, (0..group).collect::<Vec<_>>(), "{group} {waves:x?} {order:?}");
        }
    }
    // the usual layout: one partial wave, lanes from 0, owns the final threads in lane order
    for order in [[0usize, 1], [1, 0]] {
        let got = indices(36, &[u32::MAX, 0xF], &order);
        for (w, lane, index) in got {
            assert_eq!(index, w as u32 * 32 + lane);
        }
    }
}

/// VOP1 `op vdst, src0` (`src0`: 0..105 an SGPR, 256.. a VGPR).
const fn permlane_vop1(op: u32, vdst: u32, src0: u32) -> u32 {
    0x7E00_0000 | vdst << 17 | op << 9 | src0
}

/// VOP3 `op vdst, src0, src1, src2`.
const fn permlane_vop3(op: u32, vdst: u32, src0: u32, src1: u32, src2: u32) -> [u32; 2] {
    [0xD400_0000 | op << 16 | vdst, src0 | src1 << 9 | src2 << 18]
}

/// MUBUF `buffer_store_dword v<vdata>, off, s[srsrc:srsrc+3], 0`.
const fn permlane_buffer_store_dword(vdata: u32, srsrc: u32) -> [u32; 2] {
    [
        0x38 << 26 | 0x1C << 18,
        0x80 << 24 | (srsrc >> 2 & 0x1F) << 16 | vdata << 8,
    ]
}

/// The DXIL operations (`dx.op.*`) a translation calls.
fn permlane_dxil_ops(dxil: &[u8]) -> Vec<String> {
    let start = dxil
        .windows(4)
        .position(|w| w == b"BC\xc0\xde")
        .expect("BC magic in DXIL");
    let bc = &dxil[start + 4..];
    struct Bits<'a> {
        data: &'a [u8],
        pos: usize,
    }
    impl Bits<'_> {
        fn read(&mut self, n: usize) -> u64 {
            let mut v = 0u64;
            for i in 0..n {
                let byte = self.data[self.pos / 8];
                let bit = (byte >> (self.pos % 8)) & 1;
                v |= u64::from(bit) << i;
                self.pos += 1;
            }
            v
        }
        fn vbr(&mut self, width: usize) -> u64 {
            let mask = (1u64 << (width - 1)) - 1;
            let mut v = 0u64;
            let mut shift = 0;
            loop {
                let chunk = self.read(width);
                v |= (chunk & mask) << shift;
                if chunk >> (width - 1) == 0 {
                    return v;
                }
                shift += width - 1;
            }
        }
        fn align32(&mut self) {
            let rem = self.pos % 32;
            if rem != 0 {
                self.pos += 32 - rem;
            }
        }
    }
    let mut b = Bits { data: bc, pos: 0 };
    let mut stack: Vec<(u64, usize)> = Vec::new();
    let mut names = Vec::new();
    while b.pos + 2 <= bc.len() * 8 {
        let width = stack.last().map_or(2, |s| s.1);
        let abbrev = b.read(width);
        match abbrev {
            0 => {
                b.align32();
                if stack.pop().is_none() {
                    break;
                }
            }
            1 => {
                let id = b.vbr(8);
                let new_width = b.vbr(4) as usize;
                b.align32();
                let _len_words = b.read(32);
                stack.push((id, new_width));
            }
            3 => {
                let code = b.vbr(6);
                let n = b.vbr(6) as usize;
                let mut ops = Vec::with_capacity(n);
                for _ in 0..n {
                    ops.push(b.vbr(6));
                }
                if stack.last().map(|s| s.0) == Some(14) && code == 1 && ops.len() > 1 {
                    let s: String = ops[1..].iter().map(|&c| c as u8 as char).collect();
                    if s.starts_with("dx.op.") {
                        names.push(s);
                    }
                }
            }
            _ => break,
        }
    }
    names.sort();
    names.dedup();
    names
}

/// The wave size range `PSV0` declares (its info block, offsets 16 and 20): the wave size the
/// shader requires of the host's waves, or 0 and the maximum where it requires none. Unlike the
/// debug assert in the cross-lane lowering, a release build keeps this.
fn wave_size_range(dxil: &[u8]) -> (u32, u32) {
    let psv = Container::parse(dxil)
        .expect("the translation emits a DXBC container")
        .part(FourCC::PSV0)
        .expect("the container declares its pipeline state")
        .data;
    (
        u32::from_le_bytes(psv[20..24].try_into().expect("PSV0 holds the minimum")),
        u32::from_le_bytes(psv[24..28].try_into().expect("PSV0 holds the maximum")),
    )
}

/// Translates a wave64 64-thread compute body on a host of 32-lane or 64-lane waves.
fn translate_wave64_on(body: &[u32], host_wave32: bool) -> Result<HostShader, ShaderError> {
    let mut full = body.to_vec();
    full.extend_from_slice(&permlane_buffer_store_dword(1, 8));
    let native = native_of(&full, true, 64);
    let bytes = container::build(&[]);
    let container = Container::parse(&bytes).unwrap();
    let program = ir::build(&native.code, native.wave64, native.vgprs)?;
    let was = lower::TEST_HOST_WAVE32.replace(Some(host_wave32));
    let result = translate_built(&container, &native, &program);
    lower::TEST_HOST_WAVE32.set(was);
    result
}

/// The permlane-only body: a move, the two permlane instructions, and the move of the result.
/// Nothing else in it touches lanes: no DPP row, no `v_readlane_b32`, no mask read as a number.
fn permlane_only() -> Vec<u32> {
    let mut body = vec![permlane_vop1(0x01, 6, 256)]; // v_mov_b32 v6, v0
    body.extend_from_slice(&permlane_vop3(0x377, 7, 256 + 6, 128, 128)); // v_permlane16_b32 v7, v6, 0, 0
    body.extend_from_slice(&permlane_vop3(0x378, 8, 256 + 7, 128, 128)); // v_permlanex16_b32 v8, v7, 0, 0
    body.push(permlane_vop1(0x01, 1, 256 + 8)); // v_mov_b32 v1, v8
    body
}

/// The two permlane instructions read lanes of their own 32-lane half, and nothing else in the
/// body touches lanes, so the classification of `v_permlane16_b32` / `v_permlanex16_b32` alone
/// decides the wave size: on a host of 32-lane waves the wave64 program runs as waves of 32,
/// each host wave one half of a console wave, reading the lane index.
#[test]
fn a_permlane_only_wave64_program_translates_on_a_host_of_32_lane_waves() {
    let shader = translate_wave64_on(&permlane_only(), true).expect("the permlane-only program");
    let names = permlane_dxil_ops(&shader.dxil);
    assert!(
        names.iter().any(|o| o.starts_with("dx.op.waveGetLaneIndex")),
        "{names:?}"
    );
    assert_eq!(
        wave_size_range(&shader.dxil),
        (32, 32),
        "the wave size the container declares"
    );
}

/// The same program where the host's waves have 64 lanes: it runs as the console wrote it, and
/// the classification makes it declare the wave size of 64.
#[test]
fn a_permlane_only_wave64_program_translates_on_a_host_of_64_lane_waves() {
    let shader = translate_wave64_on(&permlane_only(), false).expect("the permlane-only program");
    let names = permlane_dxil_ops(&shader.dxil);
    assert!(
        names.iter().any(|o| o.starts_with("dx.op.waveGetLaneIndex")),
        "{names:?}"
    );
    assert_eq!(
        wave_size_range(&shader.dxil),
        (64, 64),
        "the wave size the container declares"
    );
}
