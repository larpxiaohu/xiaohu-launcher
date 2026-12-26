//! Typed buffer accesses as the console's buffer unit makes them, after
//! cool_fox 9a6c829d6 (whose `valu_tests` these follow):
//!
//! - Normalized buffer codes load as the float nearest their quotient
//!   (`lower.rs` `norm_quotient`, `exact_norm`; VIctory da82e444). The
//!   method itself is checked for every code of every width it takes, on
//!   the CPU, by a model of the emitted arithmetic (`u32` integers,
//!   conversions of integers below 2^24 to `f32`).
//! - d16 data through a typed view of an integer format the program picks
//!   from the view heap keeps its 16 bits (`lower.rs` `integer_view`,
//!   `shader.rs` `VIEW_INTEGER`; VIctory 4243a96a).
//!
//! On Windows, synthetic console programs are translated and run on the
//! host GPU and on WARP, their results compared bit for bit.

// The test program's Agility SDK exports: here, not in lib.rs, which
// feeds the translator's cache key (`crate::sources`).
xiaohu_core::agility_for_tests!();

/// `(Q, r)`: `Q = floor(a * 2^32 / d)` as the translation computes it in
/// 32 bits, `d = 2^w - 1`, and the remainder of `a * (2^32 mod d)` by `d`.
fn quotient(a: u32, w: u32) -> (u32, u32) {
    let d = (1u64 << w) - 1;
    let (kk, r) = ((1u64 << 32) / d, (1u64 << 32) % d);
    let mut q = a.wrapping_mul(kk as u32);
    let mut rem = a;
    if r != 1 {
        let t = a.wrapping_mul(r as u32);
        q = q.wrapping_add(t / d as u32);
        rem = t % d as u32;
    }
    (q, rem)
}

/// A model of `Lower::norm_quotient` (widths but 11 and 12).
fn model_quotient(a: u32, w: u32) -> u32 {
    let (q, _) = quotient(a, w);
    let top = ((q >> 8) as f32).to_bits();
    let e = top >> 23;
    let shift = if q < 1 << 24 { 0 } else { e.wrapping_sub(127 + 15) };
    let up = (q << 1) >> shift & 1;
    let m = (q >> shift) + up;
    let scale = f32::from_bits((shift + 127 - 32) << 23);
    (m as f32 * scale).to_bits()
}

/// A model of `Lower::exact_norm`.
fn model_exact(a: u32, w: u32) -> u32 {
    let d = (1u64 << w) - 1;
    let kk = (1u64 << 32) / d;
    let (mut q, mut rem) = quotient(a, w);
    let mut bias = 127 + 23 - 32u32;
    if kk < 1 << 24 && q < 1 << 24 {
        let t = rem << 8;
        q = (q << 8) | (t / d as u32);
        rem = t % d as u32;
        bias = 127 + 23 - 40;
    }
    let shift = 1 + (25..32).filter(|&bit| q >= 1 << bit).count() as u32;
    let mant = q >> shift;
    let half = q >> (shift - 1) & 1;
    let rest = (q & ((1 << (shift - 1)) - 1)) | rem;
    let up = half & if rest != 0 { 1 } else { mant & 1 };
    let mant = mant + up;
    let carry = mant >> 24;
    let mant = mant >> carry;
    let bits = (bias + shift + carry) << 23 | (mant & 0x7F_FFFF);
    if a == 0 { 0 } else { bits }
}

/// The bits of the float nearest to `a / d`, ties to even, by exact
/// integer comparison of the candidates around the host's quotient.
fn nearest(a: u32, d: u32) -> u32 {
    if a == 0 {
        return 0;
    }
    let f = (f64::from(a) / f64::from(d)) as f32;
    // |m * 2^e * d - a| as an exact rational over 2^-e: compare
    // |m * d - a * 2^-e| at a common scale (the floats here lie in (0, 1)).
    let error = |bits: u32| -> u128 {
        let (exp, frac) = (bits >> 23 & 0xFF, bits & 0x7F_FFFF);
        let m = u128::from(frac | 0x80_0000);
        let k = 150 - exp; // value = m / 2^k
        let lhs = m * u128::from(d);
        let rhs = u128::from(a) << k;
        lhs.abs_diff(rhs)
    };
    let b = f.to_bits();
    let mut best = b;
    for c in [b - 1, b + 1] {
        let (ec, eb) = (error(c), error(best));
        if ec < eb || (ec == eb && c & 1 == 0) {
            best = c;
        }
    }
    best
}

/// Runs a GPU test on the hardware adapter and WARP, skipping a backend whose
/// device cannot be opened or does not report SM 6.6.
///
/// Only opening the device may skip: once a backend has yielded a host,
/// `execute` must run its assertions. An error from it (pipeline creation,
/// dispatch, validation) is returned with the backend's name, and the caller
/// panics on it as it does on an assertion.
pub(super) fn run_on_capable_backends<H>(
    mut open: impl FnMut(bool) -> Result<H, String>,
    mut execute: impl FnMut(&str, &H) -> Result<(), String>,
) -> Result<(), String> {
    let mut ran = false;
    for (label, warp) in [("hardware", false), ("warp", true)] {
        let host = match open(warp) {
            Ok(host) => host,
            Err(e) => {
                eprintln!("no SM 6.6 {label} device ({e}); skipped");
                continue;
            }
        };
        execute(label, &host).map_err(|e| format!("{label}: {e}"))?;
        ran = true;
    }
    if !ran {
        eprintln!("no SM 6.6 device; skipped");
    }
    Ok(())
}

/// The list word the host writes in the user data for entry `entry` of a view table
/// ([`super::USER_TABLE_WORD`], `XIAOHU_USER_TABLE_WORDS`): the word `t<SLOT_TABLES>` holds for
/// that entry (`lists`, from the buffer's first dword, zero past its end) where the table's
/// user data are `table` (bytes). A harness fills list words from the list it binds, so a
/// translation with them reads the views the same translation without them reads.
pub(super) fn list_word(lists: &[u32], table: u32, entry: u32) -> u32 {
    lists.get(((table + 32 * entry) >> 5) as usize).copied().unwrap_or(0)
}

/// An unsupported backend is skipped, a capable backend runs its assertions,
/// and a capable backend's execution or validation error is still a failure.
#[test]
fn unsupported_backends_skip_but_capable_backend_failures_do_not() {
    run_on_capable_backends(
        |_| Err::<(), _>("SM 0x65 only".to_owned()),
        |_, ()| unreachable!("no backend opened"),
    )
    .expect("two unsupported backends skip cleanly");

    let mut executed = 0;
    run_on_capable_backends(
        |warp| {
            if warp {
                Err("SM 0x62 only".to_owned())
            } else {
                Ok(())
            }
        },
        |label, ()| {
            assert_eq!(label, "hardware");
            executed += 1;
            Ok(())
        },
    )
    .expect("the supported backend runs");
    assert_eq!(executed, 1);

    // The flag picks the backend: only WARP opens, and only WARP runs.
    let mut warp_runs = 0;
    run_on_capable_backends(
        |warp| {
            if warp {
                Ok(())
            } else {
                Err("SM 0x65 only".to_owned())
            }
        },
        |label, ()| {
            assert_eq!(label, "warp");
            warp_runs += 1;
            Ok(())
        },
    )
    .expect("the supported backend runs");
    assert_eq!(warp_runs, 1);

    let failed = run_on_capable_backends(
        |_| Ok::<(), String>(()),
        |_, ()| Err("pipeline creation failed".to_owned()),
    );
    assert_eq!(
        failed,
        Err("hardware: pipeline creation failed".to_owned()),
        "a capable backend's failure must not become a skip"
    );

    // The first backend passing does not hide a failure on the second.
    let late = run_on_capable_backends(
        |_| Ok::<(), String>(()),
        |label, ()| {
            if label == "warp" {
                Err("validation failed".to_owned())
            } else {
                Ok(())
            }
        },
    );
    assert_eq!(
        late,
        Err("warp: validation failed".to_owned()),
        "a failure on the second backend must not be hidden by the first passing"
    );
}

/// How a wait on a fence for one submission ended.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum FenceWait {
    /// The fence reached its value: the submission's resources may be read and released.
    Done,
    /// The device was removed: it no longer uses the resources, which may be released but
    /// hold nothing to read.
    Removed,
    /// Neither, in the time allowed: the GPU may still use the resources, so they are kept.
    TimedOut,
}

/// Polls a fence until it reaches `target`, the device is removed, or `timed_out` says to
/// stop. `poll` returns the fence's completed value and whether the device reports its
/// removal. A removed device's fence reads `u64::MAX` (D3D12 `GetCompletedValue`), so that
/// value counts as removal, never as done; `target` is below it.
pub(super) fn wait_fence(
    target: u64,
    mut poll: impl FnMut() -> (u64, bool),
    mut timed_out: impl FnMut() -> bool,
) -> FenceWait {
    debug_assert!(target < u64::MAX, "u64::MAX is the removed device's value");
    loop {
        let (completed, removed) = poll();
        if removed || completed == u64::MAX {
            return FenceWait::Removed;
        }
        if completed >= target {
            return FenceWait::Done;
        }
        if timed_out() {
            return FenceWait::TimedOut;
        }
        std::thread::yield_now();
    }
}

/// A wait over the scripted polls `seen`, timing out once they run out.
fn wait_over(seen: &[(u64, bool)]) -> FenceWait {
    let mut polls = seen.iter().copied();
    let mut left = seen.len();
    wait_fence(
        1,
        || polls.next().expect("polled past the script"),
        || {
            left -= 1;
            left == 0
        },
    )
}

/// Only a fence seen reaching its value allows readback: a fence still short of it when time
/// runs out, and a removed device's `u64::MAX`, do not.
#[test]
fn a_fence_wait_reads_back_only_once_the_fence_is_reached() {
    use FenceWait::{Done, Removed, TimedOut};
    let cases: [(&[(u64, bool)], FenceWait, &str); 6] = [
        (&[(0, false), (0, false)], TimedOut, "0, then time runs out"),
        (&[(u64::MAX, false)], Removed, "u64::MAX is removal"),
        (&[(0, false), (1, false)], Done, "0, then 1"),
        (&[(0, false), (2, false)], Done, "past the value"),
        (&[(0, false), (1, true)], Removed, "removal wins over 1"),
        (&[(0, false), (0, true)], Removed, "removal before 1"),
    ];
    for (seen, want, why) in cases {
        assert_eq!(wait_over(seen), want, "{why}");
    }
}

/// Every code of every width from 2 to 16 gives the nearest float by the
/// method `norm_quotient` takes for its width, and by `exact_norm` for any.
#[test]
fn normalized_quotients_are_nearest_for_every_code() {
    for w in 2..=16u32 {
        let d = (1u32 << w) - 1;
        for a in 0..d {
            let want = nearest(a, d);
            let exact = model_exact(a, w);
            assert_eq!(exact, want, "exact_norm: {w}-bit code {a}: {exact:#010x}, want {want:#010x}");
            if !matches!(w, 11 | 12) {
                let got = model_quotient(a, w);
                assert_eq!(got, want, "norm_quotient: {w}-bit code {a}: {got:#010x}, want {want:#010x}");
            }
        }
    }
}

#[cfg(windows)]
pub(super) mod gpu {
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::Win32::Graphics::Dxgi::*;
    use windows::core::Interface;

    use super::super::host::Host;
    use super::super::{HostShader, lower, validator};
    use super::run_on_capable_backends;
    use crate::native::{ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};
    use crate::{ShaderError, io, ir, resource, structure};

    const S_ENDPGM: u32 = 0xBF81_0000;

    /// SOPC `op ssrc0, ssrc1`.
    const fn sopc(op: u8, ssrc0: u8, ssrc1: u8) -> u32 {
        0xBF00_0000 | (op as u32 & 0x7F) << 16 | (ssrc1 as u32) << 8 | ssrc0 as u32
    }

    /// SOPP `op simm16` (signed branch offset in 32-bit words from PC+4).
    const fn sopp(op: u8, simm16: i16) -> u32 {
        0xBF80_0000 | (op as u32 & 0x7F) << 16 | (simm16 as u16) as u32
    }

    /// SOP1 `s_mov_b32 sdst, src0`.
    const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
        0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
    }

    fn validate_dxil(dxil: &[u8], what: &str) {
        match validator::Validator::load(validator::Validator::default_path().as_deref()) {
            Ok(mut v) => {
                let mut copy = dxil.to_vec();
                if let Err(e) = v.validate(&mut copy) {
                    panic!("{what}: DXIL validation failed: {e}");
                }
            }
            Err(e) => assert!(
                std::env::var_os("XIAOHU_DXIL").is_none(),
                "{what}: XIAOHU_DXIL is set but its validator does not load: {e}"
            ),
        }
    }

    /// SMEM `s_load_dwordx4 s[dst:dst+3], s[base:base+1], 0` (soffset = null).
    const fn s_load_dwordx4(dst: u8, base: u8) -> [u32; 2] {
        [0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1), 125 << 25]
    }

    /// VOP1 `op vdst, src0` (`src0`: 0..105 = SGPR, 256..511 = VGPR).
    const fn vop1(op: u16, vdst: u8, src0: u16) -> u32 {
        0x7E00_0000 | (vdst as u32) << 17 | (op as u32) << 9 | (src0 as u32 & 0x1FF)
    }

    /// MUBUF `buffer_store_dword vdata, off, s[srsrc:srsrc+3], 0 offset:byte_off`.
    const fn buffer_store_dword(vdata: u8, srsrc: u8, byte_off: u16) -> [u32; 2] {
        [
            0x38 << 26 | 0x1C << 18 | (byte_off as u32 & 0xFFF),
            0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8,
        ]
    }

    /// MTBUF `op vdata, off, s[srsrc:srsrc+3], 0 format:format` (at byte 0).
    const fn mtbuf(op: u8, vdata: u8, srsrc: u8, format: u8) -> [u32; 2] {
        [
            0x3A << 26 | (format as u32 & 0x7F) << 19 | (op as u32 & 7) << 16,
            0x80 << 24 | (op as u32 >> 3 & 1) << 21 | (srsrc as u32 >> 2 & 0x1F) << 16 | (vdata as u32) << 8,
        ]
    }

    const fn sgpr(n: u8) -> u16 {
        n as u16
    }

    const fn vgpr(n: u8) -> u16 {
        256 + n as u16
    }

    /// MUBUF `op vdata, vaddr, s[srsrc:srsrc+3], 0 [idxen] offset:byte_off`
    /// (soffset the inline constant 0).
    const fn mubuf(op: u8, vdata: u8, vaddr: u8, srsrc: u8, idxen: bool, byte_off: u16) -> [u32; 2] {
        [
            0x38 << 26 | (op as u32 >> 7 & 1) << 25 | (op as u32 & 0x7F) << 18 | (idxen as u32) << 13 | (byte_off as u32 & 0xFFF),
            0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8 | vaddr as u32,
        ]
    }

    /// SMEM `s_load_dwordx4 s[dst:dst+3], s[base:base+1], s<soffset>`.
    const fn s_load_dwordx4_at(dst: u8, base: u8, soffset: u8) -> [u32; 2] {
        [0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1), (soffset as u32) << 25]
    }

    /// A one-thread console compute program: 4 dwords of root constants in
    /// `s0..s3` (copied to `v1..v4`), the descriptor of a raw buffer from a
    /// table (user data `s4`) in `s[8:11]`; runs `body`, then stores `v0` to
    /// byte 0 of the buffer. Translated, and validated where `dxil.dll` is.
    fn build_valu_cs(body: &[u32]) -> HostShader {
        build_cs(body, false)
    }

    /// [`build_valu_cs`], with `heap` the view heap's address in `s6` (a
    /// `ResourceHeap` parameter; the body sets `s7`), for descriptors the
    /// body picks from it.
    fn build_cs(body: &[u32], heap: bool) -> HostShader {
        build_cs_full(body, heap, test_cs_io([1, 1, 1]), false, false, None, 0, |_| {})
    }

    /// [`build_cs`] for `threads`, a wave64 program with `wave64`; `emitted`: through
    /// [`super::super::emit`] (its retries included, such as taking per-lane branches
    /// wave-wide), else lowered once.
    fn build_cs_with(body: &[u32], heap: bool, threads: [u32; 3], wave64: bool, emitted: bool) -> HostShader {
        build_cs_full(body, heap, test_cs_io(threads), wave64, emitted, None, 0, |_| {})
    }

    fn build_cs_with_table_entry(
        body: &[u32],
        heap: bool,
        extra_uav: Option<u32>,
        check: impl FnOnce(&lower::Lowered),
    ) -> HostShader {
        build_cs_full(body, heap, test_cs_io([1, 1, 1]), false, false, extra_uav, 0, check)
    }

    // A barrier can order global memory without using LDS. Only fixtures
    // accessing shared memory should request it in COMPUTE_PGM_RSRC2.
    fn test_cs_io(threads: [u32; 3]) -> ComputeIo {
        ComputeIo { rsrc2: 5 << 1, threads } // user SGPRs s0..s4
    }

    /// The console program [`build_cs_full`] translates: user data in `s0..s4`, `body`, then
    /// every lane stores `v0`. `lds_bytes` of group memory.
    fn cs_native(
        body: &[u32],
        heap: bool,
        compute: ComputeIo,
        wave64: bool,
        extra_uav: Option<u32>,
        lds_bytes: u32,
    ) -> NativeProgram {
        let lds = lds_bytes.div_ceil(512) << 15;
        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        for i in 0..4u8 {
            words.push(vop1(0x001, i + 1, sgpr(i)));
        }
        words.extend_from_slice(body);
        words.extend_from_slice(&buffer_store_dword(0, 8, 0));
        words.push(S_ENDPGM);
        let mut native = NativeProgram {
            stage: HwStage::Cs,
            wave64,
            vgprs: 8,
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
                rsrc2: compute.rsrc2 | lds,
                ..compute
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        if let Some(table_offset_dwords) = extra_uav {
            native.used.push(UsedResource { table_offset_dwords, ..native.used[0] });
        }
        if heap {
            native.layout.push(RootParam {
                root: RootType::ResourceHeap,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 6,
                slot: 2,
            });
            native.io = StageIo::Cs(ComputeIo {
                rsrc2: (compute.rsrc2 & !(0x1f << 1)) | (8 << 1) | lds, // user SGPRs s0..s7
                ..compute
            });
        }
        native
    }

    /// A container with no parts, for translating a program built here.
    fn no_container() -> crate::dxbc::Container<'static> {
        crate::dxbc::Container {
            digest: [0; 16],
            version: (0, 0),
            size: 0,
            parts: Vec::new(),
            raw: &[],
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_cs_full(
        body: &[u32],
        heap: bool,
        compute: ComputeIo,
        wave64: bool,
        emitted: bool,
        extra_uav: Option<u32>,
        lds_bytes: u32,
        check: impl FnOnce(&lower::Lowered),
    ) -> HostShader {
        let native = cs_native(body, heap, compute, wave64, extra_uav, lds_bytes);
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        if emitted {
            let shader =
                super::super::emit(&no_container(), &native, &p, &st, &io, &res).expect("emit");
            if let Ok(mut v) =
                validator::Validator::load(validator::Validator::default_path().as_deref())
            {
                let mut copy = shader.dxil.clone();
                v.validate(&mut copy).expect("DXIL validation failed");
            }
            return shader;
        }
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
        .expect("lower");
        check(&l);
        let shader = HostShader {
            stage: HwStage::Cs,
            dxil: l.dxil,
            user_data: l.user_data,
            static_samplers: Vec::new(),
            samplers: l.samplers,
            root_cbvs: l.root_cbvs,
            root_srvs: l.root_srvs,
            root_uavs: l.root_uavs,
            root_indexed_views: res.root_indexed_views.clone(),
            half_views: l.half_views,
            half_accesses: l.half_accesses,
            lds_meetings: l.lds_meetings,
            constant_reads: l.constant_reads,
            slot_views: l.slot_views,
            packed_shifts: l.packed_shifts,
            promoted_cbvs: l.promoted_cbvs,
            promoted_srvs: l.promoted_srvs,
        };
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        shader
    }

    /// Stores `v1` to the buffer, then reads it back into `v0` with the
    /// tbuffer load `op` in buffer format `format`.
    fn tbuffer_load_of_v1(op: u8, format: u8) -> HostShader {
        let mut body = buffer_store_dword(1, 8, 0).to_vec();
        body.extend(mtbuf(op, 0, 8, format));
        build_valu_cs(&body)
    }

    #[test]
    fn scalar_uint_table_uav_emits_integer_load_and_full_mask_store() {
        use super::super::by_hash::{Lowering, enter_lowering};

        let _lowering = enter_lowering(Lowering {
            uint_buffer: Some((4, 480)),
            ..Lowering::default()
        });
        for (dword, format, ty) in [(480, 0x105, "i32"), (484, 0x409, "f32")] {
            let mut body = vec![vop1(0x001, 5, 128)]; // element 0
            let mut descriptor = s_load_dwordx4(12, 4);
            descriptor[1] |= dword * 4;
            body.extend(descriptor);
            body.extend(mubuf(0x07, 1, 5, 12, true, 0));
            body.extend(mubuf(0x00, 0, 5, 12, true, 0));
            // Put the next descriptor inside the same declared UAV range; it is not the UINT view.
            build_cs_with_table_entry(&body, false, Some(480), |lowered| {
                assert_eq!(
                    lowered.typed_buffer_accesses,
                    [
                        (format!("dx.op.bufferStore.{ty}"), [0x100a, format], Some(15)),
                        (format!("dx.op.bufferLoad.{ty}"), [0x100a, format], None),
                    ],
                    "table dword {dword}"
                );
            });
        }
    }

    pub(in crate::emit) fn device(warp: bool) -> Result<Host, String> {
        let err = |e: windows::core::Error| e.message().to_string();
        // SAFETY: plain D3D12/DXGI calls with valid out pointers.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(err)?;
            let mut device: Option<ID3D12Device> = None;
            if warp {
                let adapter = Host::warp_adapter(&factory)?;
                D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
            } else {
                D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
                if let Some(made) = &device
                    && let Ok(adapter) = factory.EnumAdapterByLuid::<IDXGIAdapter1>(made.GetAdapterLuid())
                    && let Ok(desc) = adapter.GetDesc1()
                    && (desc.Flags & 2 != 0 || (desc.VendorId == 0x1414 && desc.DeviceId == 0x8c))
                {
                    return Err("the default device is the software adapter".to_owned());
                }
            }
            let device = device.ok_or("no device")?;
            let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_6 };
            device
                .CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut sm).cast(), size_of_val(&sm) as u32)
                .map_err(err)?;
            if sm.HighestShaderModel.0 < D3D_SHADER_MODEL_6_6.0 {
                return Err(format!("SM {:#x} only", sm.HighestShaderModel.0));
            }
            Ok(Host { device })
        }
    }

    /// Held by the loop-exit GPU tests (`loop_exit_tests.rs`) while they dispatch: two of
    /// them at once on WARP can hang or crash the test process.
    pub(in crate::emit) static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

    pub(in crate::emit) fn buffer(device: &ID3D12Device, bytes: u64, heap: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
        let props = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: if heap == D3D12_HEAP_TYPE_DEFAULT {
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_FLAG_NONE
            },
            ..Default::default()
        };
        let mut r: Option<ID3D12Resource> = None;
        // SAFETY: valid descriptions and out pointer.
        unsafe { device.CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut r) }
            .expect("CreateCommittedResource");
        r.expect("a buffer")
    }

    pub(in crate::emit) fn transition(r: &ID3D12Resource, from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
        D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: a borrowed pointer the barrier never releases.
                    pResource: unsafe { std::mem::transmute_copy(r) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: from,
                    StateAfter: to,
                }),
            },
        }
    }

    /// Runs the closed `list` on `queue` and waits for it to finish. `keep` holds a reference
    /// to every object the list uses (allocator, heaps, resources, the list, queue and fence); they
    /// are released once the fence shows the list finished or the device is removed, and
    /// leaked on any other path (a failed signal, a timeout), where the GPU may still use
    /// them. `Ok` only when the list finished, so its results may be read.
    pub(in crate::emit) fn execute_and_wait(
        device: &ID3D12Device,
        queue: &ID3D12CommandQueue,
        list: &ID3D12GraphicsCommandList,
        keep: Vec<windows::core::IUnknown>,
    ) -> Result<(), String> {
        let e = |e: windows::core::Error| e.to_string();
        // SAFETY: D3D12 calls on live objects. Nothing runs on the GPU before
        // ExecuteCommandLists, so an early return before it drops nothing in flight; after
        // it, `keep` is dropped only on `Done` or `Removed`, and forgotten otherwise.
        unsafe {
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(e)?;
            let mut keep = keep;
            keep.push(fence.cast::<windows::core::IUnknown>().map_err(e)?);
            let lists = [Some(list.cast::<ID3D12CommandList>().map_err(e)?)];
            queue.ExecuteCommandLists(&lists);
            if let Err(err) = queue.Signal(&fence, 1) {
                std::mem::forget(keep);
                return Err(format!(
                    "signal failed ({err}); the submission's objects are leaked"
                ));
            }
            let start = std::time::Instant::now();
            let ended = super::wait_fence(
                1,
                || {
                    (
                        fence.GetCompletedValue(),
                        device.GetDeviceRemovedReason().is_err(),
                    )
                },
                || start.elapsed() > std::time::Duration::from_secs(60),
            );
            match ended {
                super::FenceWait::Done => Ok(()),
                super::FenceWait::Removed => Err(format!(
                    "device removed: {:?}",
                    device.GetDeviceRemovedReason()
                )),
                super::FenceWait::TimedOut => {
                    std::mem::forget(keep);
                    Err("the list did not finish in 60 s; its objects are leaked".to_owned())
                }
            }
        }
    }

    /// What the view heap holds besides the raw view of the buffer at slot
    /// 0: at `slot`, a view of `format` (`view` says which), and the host's
    /// table of strides by slot ([`super::super::SLOT_STRIDES`]) its
    /// `stride` there.
    #[derive(Clone, Copy)]
    struct Typed {
        slot: u32,
        format: DXGI_FORMAT,
        stride: u32,
        view: TestView,
    }

    /// The view at [`Typed::slot`].
    #[derive(Clone, Copy)]
    enum TestView {
        /// An unordered view of 4 elements of the buffer from byte 64 (for
        /// stores; the translation reads a view the program picks from the
        /// heap and does not write as a shader resource).
        Store,
        /// A shader resource view of 4 elements of other memory whose first
        /// two dwords are these.
        Read([u32; 2]),
        /// A raw shader resource view of other memory that begins with these dwords.
        Raw([u32; 6]),
        /// A shader resource view of a one-row texture `width` wide at level
        /// 0, with `levels` levels, whose texel x holds x at every level (so a
        /// sample tells which texel it read).
        Texture { width: u32, levels: u16 },
    }

    /// Runs `shader` once per case (the case in its root constants) on
    /// `host`; the dword it stores, per case. The table's list (t252), the
    /// shifts (t253) and every other root view the translation declares
    /// read zeros (the table's descriptor is the raw view at heap slot 0),
    /// but the table of strides, which holds `typed`'s.
    fn run(host: &Host, shader: &HostShader, cases: &[[u32; 4]], typed: Option<Typed>) -> Result<Vec<u32>, String> {
        run_and_read(host, shader, cases, typed, 1)
    }

    pub(in crate::emit) fn wave_hosts(width: u32) -> Vec<(String, Host)> {
        let mut hosts = Vec::new();
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(Default::default()).unwrap();
            for index in 0.. {
                let Ok(adapter) = factory.EnumAdapters1(index) else { break };
                let desc = adapter.GetDesc1().unwrap();
                if desc.Flags & 2 != 0 { continue; }
                if let Some(host) = wave_host(&adapter, width) {
                    hosts.push(host);
                }
            }
        }
        hosts
    }

    /// [`wave_hosts`], or WARP when no hardware adapter runs waves of `width` lanes and WARP
    /// does (none when neither does).
    pub(in crate::emit) fn wave_hosts_or_warp(width: u32) -> Vec<(String, Host)> {
        let hosts = wave_hosts(width);
        if !hosts.is_empty() {
            return hosts;
        }
        // SAFETY: plain DXGI calls with valid out pointers.
        unsafe {
            let Ok(factory) = CreateDXGIFactory2::<IDXGIFactory4>(Default::default()) else {
                return Vec::new();
            };
            match Host::warp_adapter(&factory) {
                Ok(adapter) => wave_host(&adapter, width).into_iter().collect(),
                Err(e) => {
                    eprintln!("no WARP adapter: {e}");
                    Vec::new()
                }
            }
        }
    }

    /// A device on `adapter` with SM 6.6 and waves of `width` lanes, named by the adapter.
    fn wave_host(adapter: &IDXGIAdapter1, width: u32) -> Option<(String, Host)> {
        // SAFETY: plain D3D12/DXGI calls with valid out pointers.
        unsafe {
            let desc = adapter.GetDesc1().ok()?;
            let end = desc.Description.iter().position(|&unit| unit == 0).unwrap_or(desc.Description.len());
            let name = String::from_utf16_lossy(&desc.Description[..end]);
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(adapter, D3D_FEATURE_LEVEL_12_0, &mut device).ok()?;
            let device = device?;
            let mut caps = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
            let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_6 };
            if device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut caps).cast(), size_of_val(&caps) as u32).is_err()
                || !caps.WaveOps.as_bool()
                || !(caps.WaveLaneCountMin..=caps.WaveLaneCountMax).contains(&width)
            {
                eprintln!("{name}: no waves of {width} lanes ({}..{})", caps.WaveLaneCountMin, caps.WaveLaneCountMax);
                return None;
            }
            if device.CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut sm).cast(), size_of_val(&sm) as u32).is_err()
                || sm.HighestShaderModel.0 < D3D_SHADER_MODEL_6_6.0
            {
                eprintln!("{name}: no SM 6.6");
                return None;
            }
            Some((name, Host { device }))
        }
    }

    pub(in crate::emit) fn run_words(host: &Host, shader: &HostShader, case: [u32; 4], words: usize) -> Result<Vec<u32>, String> {
        run_and_read(host, shader, &[case], None, words)
    }

    fn run_and_read(host: &Host, shader: &HostShader, cases: &[[u32; 4]], typed: Option<Typed>, words: usize) -> Result<Vec<u32>, String> {
        assert!((1..=1024).contains(&words));
        let bytes = 4 * words as u64;
        let (root, pso) = host.compute_pipeline(shader)?;
        let device = &host.device;
        let n = cases.len() as u64;
        // SAFETY: D3D12 calls on live objects with valid descriptions; the
        // list's resources outlive its execution (waited for below).
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .map_err(|e| e.to_string())?;
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(|e| e.to_string())?;
            let list: ID3D12GraphicsCommandList = device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                .map_err(|e| e.to_string())?;
            let target = buffer(device, bytes.max(256), D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let zeros = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
            let back = buffer(device, bytes * n.max(1), D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 16,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| e.to_string())?;
            let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: words.max(64) as u32,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            device.CreateUnorderedAccessView(&target, None, Some(&uav), cpu);
            for k in 1..16 {
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + k * step };
                device.CreateUnorderedAccessView(&target, None, Some(&uav), at);
            }
            let strides = buffer(device, 1 << 16, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut p = std::ptr::null_mut();
            strides.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            std::ptr::write_bytes(p.cast::<u8>(), 0, 1 << 16);
            let mut _source = Vec::new();
            if let Some(t) = typed {
                p.cast::<u32>().add(t.slot as usize).write(t.stride);
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + t.slot as usize * step };
                match t.view {
                    TestView::Texture { width, levels } => {
                        let desc = D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                            Width: u64::from(width),
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: levels,
                            Format: t.format,
                            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            ..Default::default()
                        };
                        let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
                        let mut tex: Option<ID3D12Resource> = None;
                        device
                            .CreateCommittedResource(&props, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut tex)
                            .map_err(|e| e.to_string())?;
                        let tex = tex.ok_or("a texture")?;
                        for mip in 0..levels {
                            let width = (width >> mip).max(1);
                            let pitch = (4 * width).next_multiple_of(256);
                            let up = buffer(device, u64::from(pitch), D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                            let mut q = std::ptr::null_mut();
                            up.Map(0, None, Some(&mut q)).map_err(|e| e.to_string())?;
                            for x in 0..width {
                                q.cast::<f32>().add(x as usize).write(x as f32);
                            }
                            up.Unmap(0, None);
                            let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                                Offset: 0,
                                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                    Format: t.format,
                                    Width: width,
                                    Height: 1,
                                    Depth: 1,
                                    RowPitch: pitch,
                                },
                            };
                            let src = D3D12_TEXTURE_COPY_LOCATION {
                                // SAFETY: borrowed pointers the copy never releases.
                                pResource: std::mem::transmute_copy(&up),
                                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
                            };
                            let dst = D3D12_TEXTURE_COPY_LOCATION {
                                // SAFETY: as above.
                                pResource: std::mem::transmute_copy(&tex),
                                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: mip.into() },
                            };
                            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                            _source.push(up);
                        }
                        list.ResourceBarrier(&[transition(
                            &tex,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                        )]);
                        device.CreateShaderResourceView(&tex, None, at);
                        _source.push(tex);
                    }
                    TestView::Store => {
                        let view = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                            Format: t.format,
                            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_UAV { FirstElement: 8, NumElements: 4, ..Default::default() },
                            },
                        };
                        device.CreateUnorderedAccessView(&target, None, Some(&view), at);
                    }
                    TestView::Raw(words) => {
                        let b = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                        let mut q = std::ptr::null_mut();
                        b.Map(0, None, Some(&mut q)).map_err(|e| e.to_string())?;
                        std::ptr::write_bytes(q.cast::<u8>(), 0, 256);
                        std::ptr::copy_nonoverlapping(words.as_ptr(), q.cast::<u32>(), words.len());
                        b.Unmap(0, None);
                        let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                            Format: t.format,
                            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_SRV {
                                    FirstElement: 0,
                                    NumElements: 64,
                                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                                    ..Default::default()
                                },
                            },
                        };
                        device.CreateShaderResourceView(&b, Some(&view), at);
                        _source.push(b);
                    }
                    TestView::Read(words) => {
                        let b = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                        let mut q = std::ptr::null_mut();
                        b.Map(0, None, Some(&mut q)).map_err(|e| e.to_string())?;
                        std::ptr::write_bytes(q.cast::<u8>(), 0, 256);
                        std::ptr::copy_nonoverlapping(words.as_ptr(), q.cast::<u32>(), 2);
                        b.Unmap(0, None);
                        let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                            Format: t.format,
                            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: 4, ..Default::default() },
                            },
                        };
                        device.CreateShaderResourceView(&b, Some(&view), at);
                        _source.push(b);
                    }
                }
            }
            strides.Unmap(0, None);
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            // Root views after the user data, by slot then kind, as
            // `Host::root_signature_for` declares them.
            let mut views: Vec<(u8, u8)> = shader
                .root_cbvs
                .iter()
                .map(|&r| (r, 0))
                .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
                .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
                .collect();
            views.sort_unstable();
            views.dedup();
            let zero_va = zeros.GetGPUVirtualAddress();
            let mut scratch = Vec::new();
            for (k, &(slot, kind)) in views.iter().enumerate() {
                let param = 1 + k as u32;
                match kind {
                    0 => list.SetComputeRootConstantBufferView(param, zero_va),
                    // (With shift words the joined table is bound for the shifts.)
                    1 if slot == super::super::SLOT_STRIDES
                        || (slot == super::super::SLOT_SHIFTS && shader.packed_shifts) =>
                    {
                        list.SetComputeRootShaderResourceView(param, strides.GetGPUVirtualAddress())
                    }
                    1 if slot == super::super::SLOT_MEMORY => {
                        // Map guest page zero to the target UAV in slot 1, byte zero.
                        let pages = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                        let mut data = std::ptr::null_mut();
                        pages.Map(0, None, Some(&mut data)).map_err(|e| e.to_string())?;
                        data.cast::<[u32; 2]>().write([1, 0]);
                        pages.Unmap(0, None);
                        list.SetComputeRootShaderResourceView(param, pages.GetGPUVirtualAddress());
                        scratch.push(pages);
                    }
                    1 => list.SetComputeRootShaderResourceView(param, zero_va),
                    _ => {
                        let b = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                        list.SetComputeRootUnorderedAccessView(param, b.GetGPUVirtualAddress());
                        scratch.push(b);
                    }
                }
            }
            let dwords = shader.user_data_dwords().max(1) as usize;
            for (i, case) in cases.iter().enumerate() {
                let mut ud = vec![0u32; dwords];
                for u in &shader.user_data {
                    ud[u.index as usize] = match (u.root, u.slot) {
                        (RootType::Constants, 0) => case[u.dword as usize],
                        (RootType::Table, 1) | (RootType::ResourceHeap, 2) => 0,
                        (RootType::Other(crate::emit::USER_MEMORY_BASE), 0) => 0,
                        (RootType::Other(crate::emit::USER_ZERO), 0) => 0,
                        // (`t<SLOT_TABLES>` is zeros here, and so is every list word)
                        (RootType::Other(crate::emit::USER_TABLE_WORD), _) => 0,
                        other => return Err(format!("unexpected user data {other:?}")),
                    };
                }
                list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                list.Dispatch(1, 1, 1);
                list.ResourceBarrier(&[transition(
                    &target,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.CopyBufferRegion(&back, bytes * i as u64, &target, 0, bytes);
                list.ResourceBarrier(&[transition(
                    &target,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
            }
            list.Close().map_err(|e| e.to_string())?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(|e| e.to_string())?)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| e.to_string())?;
            queue.Signal(&fence, 1).map_err(|e| e.to_string())?;
            let start = std::time::Instant::now();
            while fence.GetCompletedValue() < 1 {
                if let Err(e) = device.GetDeviceRemovedReason() {
                    return Err(format!("device removed: {e}"));
                }
                if start.elapsed().as_secs() > 60 {
                    return Err("the dispatches did not complete".to_owned());
                }
                std::thread::yield_now();
            }
            let mut p = std::ptr::null_mut();
            back.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            let out = std::slice::from_raw_parts(p.cast::<u32>(), words * cases.len()).to_vec();
            back.Unmap(0, None);
            Ok(out)
        }
    }

    /// [`run`] on the hardware adapter and WARP (those there are), checking
    /// each result with `check(backend, case, result)`.
    fn run_cases(shader: &HostShader, cases: &[[u32; 4]], check: impl FnMut(&str, [u32; 4], u32)) {
        run_cases_with(shader, cases, None, check);
    }

    /// [`run_cases`] with a typed view in the heap ([`Typed`]).
    fn run_cases_with(
        shader: &HostShader,
        cases: &[[u32; 4]],
        typed: Option<Typed>,
        mut check: impl FnMut(&str, [u32; 4], u32),
    ) {
        let _one = super::super::host::GPU_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        run_on_capable_backends(device, |label, host| {
            let got = run(host, shader, cases, typed)?;
            for (case, got) in cases.iter().zip(got) {
                check(label, *case, got);
            }
            Ok(())
        })
        .unwrap_or_else(|e| panic!("{e}"));
    }

    fn integer_median_words(signed: bool, sources: [u16; 3]) -> [u32; 2] {
        let opcode = if signed { 0x158 } else { 0x159 };
        let [a, b, c] = sources.map(u32::from);
        [0x35 << 26 | opcode << 16, a | b << 9 | c << 18]
    }

    #[test]
    fn integer_median_with_one_extreme_matches_the_median_of_three() {
        let cases = [
            [0, u32::MAX, 0x8000_0000, 0], [0x7fff_ffff, 0x8000_0000, 1, 0],
            [5, 5, 3, 0], [3, 5, 5, 0], [5, 3, 5, 0], [u32::MAX; 4],
        ];
        for signed in [false, true] {
            let (floor, ceiling) = if signed { (i32::MIN as u32, i32::MAX as u32) } else { (0, u32::MAX) };
            for wave64 in [false, true] {
                for (slot, literal) in [
                    (0, None), (1, Some(11)), (0, Some(floor)), (1, Some(floor)), (2, Some(floor)),
                    (0, Some(ceiling)), (1, Some(ceiling)), (2, Some(ceiling)),
                ] {
                    let mut sources = [vgpr(1), vgpr(2), vgpr(3)];
                    if literal.is_some() {
                        sources[slot] = 255; // VOP3 literal follows the instruction.
                    }
                    let mut body = integer_median_words(signed, sources).to_vec();
                    body.extend(literal);
                    let shader = build_cs_with(&body, false, [1, 1, 1], wave64, false);
                    run_cases(&shader, &cases, |backend, [a, b, c, _], got| {
                        let mut values = [a, b, c];
                        if let Some(k) = literal {
                            values[slot] = k;
                        }
                        values.sort_by_key(|&v| if signed { i64::from(v as i32) } else { i64::from(v) });
                        assert_eq!(got, values[1], "{backend} signed={signed} sources={sources:?} wave64={wave64}");
                    });
                }
            }
        }
    }

    #[test]
    fn integer_median_folds_constant_bounds_in_every_position() {
        let cases = [0x8000_0000, u32::MAX, 0, 3, 4, 5, 0x7fff_ffff].map(|x| [x, 0, 0, 0]);
        let (x, four, minus_one) = (vgpr(1), 132, 193);
        for wave64 in [false, true] {
            for signed in [false, true] {
                for sources in [
                    [x, four, minus_one], [x, minus_one, four], [four, x, minus_one],
                    [minus_one, x, four], [four, minus_one, x], [minus_one, four, x],
                ] {
                    let body = integer_median_words(signed, sources);
                    let shader = build_cs_with(&body, false, [1, 1, 1], wave64, false);
                    run_cases(&shader, &cases, |backend, [value, ..], got| {
                        let want = if signed { (value as i32).clamp(-1, 4) as u32 } else { value.max(4) };
                        assert_eq!(got, want, "{backend} signed={signed} sources={sources:?} wave64={wave64}");
                    });
                }
                for (sources, expected) in [
                    ([four, x, four], 4), ([four, minus_one, four], 4),
                    ([four, minus_one, 128], if signed { 0 } else { 4 }),
                ] {
                    let body = integer_median_words(signed, sources);
                    let shader = build_cs_with(&body, false, [1, 1, 1], wave64, false);
                    run_cases(&shader, &cases, |backend, _, got| {
                        assert_eq!(got, expected, "{backend} signed={signed} sources={sources:?} wave64={wave64}");
                    });
                }
                let body = integer_median_words(signed, [x, 128, minus_one]);
                let shader = build_cs_with(&body, false, [1, 1, 1], wave64, false);
                run_cases(&shader, &cases, |backend, [value, ..], got| {
                    let expected = if signed { (value as i32).clamp(-1, 0) as u32 } else { value };
                    assert_eq!(got, expected, "{backend} signed={signed} wave64={wave64}");
                });
            }
        }
    }

    /// Codes of the normalized formats sampled below: every code of up to
    /// 10 bits; for 16 bits a stride, the RX 6700 XT's division misses
    /// (257, 261, ...) and the ends.
    fn normalized_codes(bits: u32) -> Vec<u32> {
        if bits <= 10 {
            return (0..1 << bits).collect();
        }
        let edges = [1, 2, 3, 255, 256, 257, 261, 265, 269, 511, 512, 1000, 0x7FFF, 0x8000, 0x8001, 0xFFFE, 0xFFFF];
        (0..=0xFFFF).step_by(257).chain(edges).collect()
    }

    /// A normalized format's ends load as exactly 1.0 and -1.0, the signed
    /// formats' two lowest codes both -1.0.
    #[test]
    fn normalized_buffer_formats_load_their_ends_exactly() {
        // tbuffer_load_format_x; (format, dword stored, value loaded).
        let cases: &[(u8, u32, f32)] = &[
            (1, 0xFF, 1.0),   // 8_UNORM
            (7, 0xFFFF, 1.0), // 16_UNORM
            (2, 0x7F, 1.0),   // 8_SNORM: the top, the one above the lowest, the lowest
            (2, 0x81, -1.0),
            (2, 0x80, -1.0),
            (8, 0x7FFF, 1.0), // 16_SNORM
            (8, 0x8001, -1.0),
            (8, 0x8000, -1.0),
        ];
        for &(format, stored, want) in cases {
            let shader = tbuffer_load_of_v1(0, format);
            run_cases(&shader, &[[stored, 0, 0, 0]], |backend, _, got| {
                assert_eq!(got, want.to_bits(), "{backend}: format {format} of {stored:#x} = {got:#010x}, want {want}");
            });
        }
    }

    /// Every normalized code loads as the float nearest its exact quotient,
    /// as the console's buffer unit converts it, not as the host divides:
    /// unsigned and signed, 8, 10 (the x channel of 2_10_10_10) and 16
    /// bits, the signed formats' two lowest codes -1.0.
    #[test]
    fn normalized_buffer_formats_load_correctly_rounded_quotients() {
        // (format, bits, signed): 8_UNORM, 16_UNORM, 8_SNORM, 16_SNORM,
        // 2_10_10_10_UNORM and _SNORM.
        for (format, bits, signed) in [(1u8, 8u32, false), (7, 16, false), (2, 8, true), (8, 16, true), (50, 10, false), (51, 10, true)] {
            let shader = tbuffer_load_of_v1(0, format);
            let cases: Vec<[u32; 4]> = normalized_codes(bits).iter().map(|&a| [a, 0, 0, 0]).collect();
            run_cases(&shader, &cases, |backend, [a, ..], got| {
                // The magnitude's nearest quotient, its sign; the ends 1.0
                // and -1.0 (and the lowest code -1.0 too).
                let (m, d, negative) = if signed {
                    let top = (1i32 << (bits - 1)) - 1;
                    let s = (((a << (32 - bits)) as i32) >> (32 - bits)).max(-top);
                    (s.unsigned_abs(), top as u32, s < 0)
                } else {
                    (a, (1u32 << bits) - 1, false)
                };
                let q = if m == d { 1.0f32.to_bits() } else { super::nearest(m, d) };
                let want = if negative { q | 0x8000_0000 } else { q };
                let sign = if signed { "signed" } else { "unsigned" };
                assert_eq!(got, want, "{backend}: {bits}-bit {sign} normalized {a:#x} loads as {got:#010x}, want {want:#010x}");
            });
        }
    }

    /// A title truncates `x * (2^n - 1)` back to the code it stored (a
    /// material index read from a vertex colour's alpha, as
    /// `v_mul_legacy_f32` by 255.0 then `v_cvt_u32_f32`): every code comes
    /// back as itself, which a quotient one ulp low breaks.
    #[test]
    fn normalized_codes_truncate_back_to_themselves() {
        for (format, bits) in [(1u8, 8u32), (7, 16)] {
            let scale = (((1u32 << bits) - 1) as f32).to_bits();
            let mut body = buffer_store_dword(1, 8, 0).to_vec();
            body.extend(mtbuf(0, 0, 8, format));
            // v_mul_legacy_f32 v0, literal, v0; v_cvt_u32_f32 v0, v0.
            body.extend([0x07 << 25 | 0xFF, scale]);
            body.push(vop1(0x07, 0, vgpr(0)));
            let shader = build_valu_cs(&body);
            let cases: Vec<[u32; 4]> = normalized_codes(bits).iter().map(|&a| [a, 0, 0, 0]).collect();
            run_cases(&shader, &cases, |backend, [a, ..], got| {
                assert_eq!(got, a, "{backend}: {bits}-bit code {a} comes back as {got}");
            });
        }
    }

    /// d16 data through a typed view the program picks from the view heap,
    /// as the face network keeps its tensors (`R16G16B16A16_UINT`): stored
    /// (`buffer_store_format_d16_xyzw` at element 0 of the unordered view at
    /// slot 1, then the memory read back raw) and loaded
    /// (`buffer_load_format_d16_xyzw` of the view at slot 2), each channel's
    /// 16 bits through a view of an integer format, unsigned or signed, as
    /// they are; through a float view (`R16G16B16A16_FLOAT`) halves, as
    /// before.
    #[test]
    fn d16_data_of_integer_views_picked_from_the_heap_keeps_its_bits() {
        use super::super::{VIEW_INTEGER, VIEW_SIGNED};
        // s7 = 0, the heap address's high half; v_mov_b32 v5, 0: element 0;
        // s[12:15] the descriptor at byte s3 of the view heap.
        let program = |access: [u32; 2], out: [u32; 2]| {
            let mut body = vec![s_mov_b32(7, 0x80), vop1(0x001, 5, 128)];
            body.extend(s_load_dwordx4_at(12, 6, 3));
            body.extend(access);
            // The stored bytes are read back raw through another view of the
            // same memory: an s_barrier (a UAV fence on the host) makes the
            // typed view's store visible to it, as the console's waits before
            // a barrier do. Without it the read is unordered, and
            // vkd3d-proton (Proton, NVIDIA and RADV) returns the old bytes.
            body.push(S_BARRIER);
            body.extend(out);
            build_cs(&body, true)
        };
        // buffer_store_format_d16_xyzw v[1:2], v5, s[12:15] idxen, then
        // buffer_load_dword v0, off, s[8:11] offset:64 / 68.
        let store = mubuf(0x87, 1, 5, 12, true, 0);
        let stores = [mubuf(0x0C, 0, 0, 8, false, 64), mubuf(0x0C, 0, 0, 8, false, 68)];
        // buffer_load_format_d16_xyzw v[6:7], v5, s[12:15] idxen, then
        // v_mov_b32 v0, v6 / v7 (and once more, for two words).
        let load = mubuf(0x83, 6, 5, 12, true, 0);
        let loads = [6, 7].map(|r| [vop1(0x001, 0, vgpr(r)), vop1(0x001, 0, vgpr(r))]);
        // (format, the table's dword, two dwords of data)
        let views = [
            (DXGI_FORMAT_R16G16B16A16_UINT, 8 | VIEW_INTEGER, [0xBEEF_1234u32, 0x8001_7FFF]),
            (DXGI_FORMAT_R16G16B16A16_SINT, 8 | VIEW_INTEGER | VIEW_SIGNED, [0xBEEF_1234, 0x8001_7FFF]),
            (DXGI_FORMAT_R16G16B16A16_FLOAT, 8, [0x4000_3C00, 0x3555_C200]),
        ];
        let mut wrong = Vec::new();
        for (format, stride, data) in views {
            for k in 0..2 {
                for (what, slot, access, out, view) in [
                    ("stored", 1u32, store, stores[k], TestView::Store),
                    ("loaded", 2, load, loads[k], TestView::Read(data)),
                ] {
                    let typed = Typed { slot, format, stride, view };
                    let case = [data[0], data[1], 0, 32 * slot];
                    run_cases_with(&program(access, out), &[case], Some(typed), |backend, _, got| {
                        let want = data[k];
                        if got != want {
                            wrong.push(format!(
                                "{backend}: {format:?} ({stride:#x}), dword {k} {what}: {got:#010x}, want {want:#010x}"
                            ));
                        }
                    });
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// [`d16_data_of_integer_views_picked_from_the_heap_keeps_its_bits`] with the dense layout
    /// and list words in the user data, whatever the environment says: the root constants, the
    /// table's list word and the view heap's base at the places the dense layout gives them.
    #[test]
    fn d16_data_of_integer_views_picked_from_the_heap_keeps_its_bits_in_the_dense_layout() {
        lower::with_user_data_layout(true, true, d16_data_of_integer_views_picked_from_the_heap_keeps_its_bits);
    }

    /// The same with shift words: the format's marks come from the joined table, bound
    /// where the table of shifts was.
    #[test]
    fn d16_data_of_integer_views_picked_from_the_heap_keeps_its_bits_with_shift_words() {
        lower::with_shift_words(true, d16_data_of_integer_views_picked_from_the_heap_keeps_its_bits);
    }

    /// With shift words a raw read through a buffer picked from the heap takes its stride and
    /// its shift from one dword of the joined table: `buffer_load_dword` at element 1 of a view
    /// of 4-byte elements that begins 0, 4, 8 or 12 bytes into the host's raw view.
    #[test]
    fn shift_words_read_a_picked_buffer_through_one_dword_of_the_joined_table() {
        use super::super::joined_shift;
        let mut body = vec![s_mov_b32(7, 0x80), vop1(0x001, 5, 129)];
        body.extend(s_load_dwordx4_at(12, 6, 3));
        body.extend(mubuf(0x0C, 0, 5, 12, true, 0));
        let shader = lower::with_shift_words(true, || build_cs(&body, true));
        assert!(shader.packed_shifts);
        for slot in [super::super::SLOT_SHIFTS, super::super::SLOT_STRIDES] {
            assert!(shader.root_srvs.contains(&slot), "t{slot}: {:?}", shader.root_srvs);
        }
        let words = [10u32, 11, 12, 13, 14, 15];
        for shift in [0u32, 4, 8, 12] {
            let typed = Typed {
                slot: 2,
                format: DXGI_FORMAT_R32_TYPELESS,
                stride: 4 | joined_shift(shift),
                view: TestView::Raw(words),
            };
            run_cases_with(&shader, &[[0, 0, 0, 64]], Some(typed), |backend, _, got| {
                assert_eq!(got, words[shift as usize / 4 + 1], "{backend}: shift {shift}");
            });
        }
    }

    #[test]
    fn gather4_l_honors_border_address_mode_and_clamps_mip() {
        let typed = Typed {
            slot: 1,
            format: DXGI_FORMAT_R32_FLOAT,
            stride: 0,
            view: TestView::Texture { width: 8, levels: 2 },
        };
        // (address_xy_bits, border_type, dmask, lod, u, expected_v0_x)
        let cases_spec = [
            // BORDER transparent black (0.0) out-of-bounds left & right
            (0x36u32, 0u32, 0x1u32, 0.0f32, -0.25f32, 0.0f32),
            (0x36, 0, 0x1, 0.0, 1.25, 0.0),
            // BORDER opaque white (1.0) out-of-bounds
            (0x36, 2, 0x1, 0.0, 1.25, 1.0),
            // BORDER opaque black: R=0.0, A(ch=3, dmask=0x8)=1.0
            (0x36, 1, 0x1, 0.0, 1.25, 0.0),
            (0x36, 1, 0x8, 0.0, 1.25, 1.0),
            // CLAMP inversion: out-of-bounds right clamps to texel 7 (mip 0) or 3 (mip 1, lod=20.0 clamped)
            (0x12, 0, 0x1, 0.0, 1.25, 7.0),
            (0x12, 0, 0x1, 20.0, 1.25, 3.0),
        ];
        for (addr, border, dmask, lod, u, expected) in cases_spec {
            let mut body = vec![s_mov_b32(7, 0x80)];
            body.extend([0x3D << 26 | 0x03 << 18 | 12 << 6 | 6 >> 1, 3 << 25]);
            let words = [
                (20, addr),
                (21, 12u32 << 20), // min_lod=0, max_lod=12
                (22, 1 << 26),     // mip point filter
                (23, border << 30),
            ];
            for (reg, word) in words {
                body.extend([s_mov_b32(reg, 0xFF), word]);
            }
            // image_gather4_l v[4..7], v1, s[12:19], s[20:23] dmask:<dmask>
            // v4 receives (u0,v1); run_cases_with returns v0, so move v4 -> v0 after s_waitcnt.
            body.extend([
                0x3C << 26 | 0x44 << 18 | (dmask << 8) | 0x8,
                1 | (4 << 8) | (3 << 16) | (5 << 21),
                0xBF8C_0F70, // s_waitcnt vmcnt(0)
                0x7E00_0304, // v_mov_b32 v0, v4
            ]);
            let shader = build_cs_full(
                &body,
                true,
                test_cs_io([1, 1, 1]),
                false,
                true,
                None,
                0,
                |_| {},
            );
            let cases = [[u.to_bits(), 0.5f32.to_bits(), lod.to_bits(), 32]];
            run_cases_with(&shader, &cases, Some(typed), |backend, _, got| {
                assert_eq!(
                    got,
                    expected.to_bits(),
                    "{backend}: addr={addr:#x} border={border} dmask={dmask:#x} lod={lod} u={u}: got {}, expected {expected}",
                    f32::from_bits(got)
                );
            });
        }
    }
    mod host_float_tests {
        use super::*;

        struct ResetFloatBits(Option<u32>);
        impl Drop for ResetFloatBits {
            fn drop(&mut self) {
                crate::emit::lower::set_test_host_float_bits(self.0);
            }
        }

        fn with_float_bits<R>(bits: u32, f: impl FnOnce() -> R) -> R {
            let prev = crate::emit::lower::set_test_host_float_bits(Some(bits));
            let _guard = ResetFloatBits(prev);
            f()
        }

        pub(super) const fn vop2(op: u32, vdst: u8, vsrc1: u8, src0: u16) -> u32 {
            (op << 25) | ((vdst as u32) << 17) | ((vsrc1 as u32) << 9) | (src0 as u32 & 0x1FF)
        }

        const fn v_mov_lit(vdst: u8, lit: u32) -> [u32; 2] {
            [vop1(0x01, vdst, 0xFF), lit]
        }

        const fn vop3_med3(vdst: u8, src0: u16, src1: u16, src2: u16) -> [u32; 2] {
            [
                (0x35 << 26) | (0x157 << 16) | (vdst as u32),
                ((src2 as u32) << 18) | ((src1 as u32) << 9) | (src0 as u32),
            ]
        }

        pub(super) fn eval_shader(bits: u32, body: &[u32], cases: &[[u32; 4]]) -> Vec<(&'static str, Vec<u32>)> {
            let shader = with_float_bits(bits, || build_valu_cs(body));
            let mut by_backend: Vec<(&'static str, Vec<u32>)> = Vec::new();
            run_cases(&shader, cases, |label, _, got| {
                let static_label: &'static str = match label {
                    "hardware" => "hardware",
                    "warp" => "warp",
                    other => panic!("unexpected backend {other}"),
                };
                if let Some((_, vec)) = by_backend.iter_mut().find(|(l, _)| *l == static_label) {
                    vec.push(got);
                } else {
                    let mut vec = Vec::with_capacity(cases.len());
                    vec.push(got);
                    by_backend.push((static_label, vec));
                }
            });
            by_backend
        }

        const EDGE_F32: [u32; 13] = [
            0x0000_0000, // +0.0
            0x8000_0000, // -0.0
            0x3F80_0000, // 1.0
            0xBF80_0000, // -1.0
            0x3F00_0000, // 0.5
            0x4000_0000, // 2.0
            f32::MIN_POSITIVE.to_bits(),
            0x0000_0001, // +subnormal
            0x8000_0001, // -subnormal
            f32::INFINITY.to_bits(),
            f32::NEG_INFINITY.to_bits(),
            0x7FC0_0000, // +qNaN
            0xFFC0_0001, // -qNaN
        ];

        fn bits_match_nan_aware(got: u32, want: u32) -> bool {
            if f32::from_bits(got).is_nan() && f32::from_bits(want).is_nan() {
                true
            } else {
                got == want
            }
        }

        #[test]
        fn bitmask_isolates_each_fast_path_in_emitted_dxil() {
            // 1. FMax/FMin: only bit 0 changes emitted DXIL.
            let max_body = [vop2(0x10, 0, 2, vgpr(1))];
            let dxil_0 = with_float_bits(0, || build_valu_cs(&max_body).dxil);
            let dxil_1 = with_float_bits(1, || build_valu_cs(&max_body).dxil);
            let dxil_2 = with_float_bits(2, || build_valu_cs(&max_body).dxil);
            let dxil_4 = with_float_bits(4, || build_valu_cs(&max_body).dxil);
            assert_ne!(dxil_0, dxil_1, "bit 0 must affect v_max_f32 lowering");
            assert_eq!(dxil_0, dxil_2, "bit 1 must not affect v_max_f32 lowering");
            assert_eq!(dxil_0, dxil_4, "bit 2 must not affect v_max_f32 lowering");

            // 2. legacy_mul (dynamic): bit 1 only optimizes constant factors; two dynamic operands stay unchanged.
            let mul_body = [vop2(0x07, 0, 2, vgpr(1))];
            let m0 = with_float_bits(0, || build_valu_cs(&mul_body).dxil);
            let m1 = with_float_bits(1, || build_valu_cs(&mul_body).dxil);
            let m2 = with_float_bits(2, || build_valu_cs(&mul_body).dxil);
            let m4 = with_float_bits(4, || build_valu_cs(&mul_body).dxil);
            assert_eq!(m0, m1, "bit 0 must not affect v_mul_legacy_f32 lowering");
            assert_eq!(m0, m2, "bit 1 must leave dynamic v_mul_legacy_f32 unchanged");
            assert_eq!(m0, m4, "bit 2 must not affect v_mul_legacy_f32 lowering");

            // 3. legacy_mul with inline normal constant vs subnormal literal:
            // normal constant skips its own zero check; subnormal literal must NOT.
            let sub_const_body = [vop2(0x07, 0, 1, 0xFF), 0x0000_0001];
            let norm_const_body = [vop2(0x07, 0, 1, 244)]; // 2.0 inline float
            let sub_dxil = with_float_bits(2, || build_valu_cs(&sub_const_body).dxil);
            let norm_base = with_float_bits(0, || build_valu_cs(&norm_const_body).dxil);
            let norm_dxil = with_float_bits(2, || build_valu_cs(&norm_const_body).dxil);
            assert_ne!(sub_dxil, norm_dxil, "subnormal constant must not use normal-constant shortcut");
            assert!(norm_dxil.len() <= norm_base.len(), "bit 1 constant shortcut must not bloat DXIL");

            // 4. med3 with two non-NaN inline constants in all 3 permutations: only bit 2 changes emitted DXIL.
            for perm in [
                [vgpr(1), 128u16, 242u16], // (v, 0.0, 1.0)
                [128u16, vgpr(1), 242u16], // (0.0, v, 1.0)
                [128u16, 242u16, vgpr(1)], // (0.0, 1.0, v)
            ] {
                let med_body = vop3_med3(0, perm[0], perm[1], perm[2]);
                let d0 = with_float_bits(0, || build_valu_cs(&med_body).dxil);
                let d1 = with_float_bits(1, || build_valu_cs(&med_body).dxil);
                let d2 = with_float_bits(2, || build_valu_cs(&med_body).dxil);
                let d4 = with_float_bits(4, || build_valu_cs(&med_body).dxil);
                assert_eq!(d0, d1, "bit 0 must not affect med3 lowering");
                assert_eq!(d0, d2, "bit 1 must not affect med3 lowering");
                assert_ne!(d0, d4, "bit 2 must affect two-constant med3 lowering");
            }

            // 5. med3 with a NaN constant or 3 dynamic operands stays byte-identical under bit 2.
            let mut nan_med = v_mov_lit(2, 0x7FC0_0000).to_vec();
            nan_med.extend_from_slice(&v_mov_lit(3, 1.0f32.to_bits()));
            nan_med.extend_from_slice(&vop3_med3(0, vgpr(1), vgpr(2), vgpr(3)));
            assert_eq!(
                with_float_bits(0, || build_valu_cs(&nan_med).dxil),
                with_float_bits(4, || build_valu_cs(&nan_med).dxil),
                "NaN constant in med3 must fall back to baseline lowering"
            );
            let dyn_med = vop3_med3(0, vgpr(1), vgpr(2), vgpr(3));
            assert_eq!(
                with_float_bits(0, || build_valu_cs(&dyn_med).dxil),
                with_float_bits(4, || build_valu_cs(&dyn_med).dxil),
                "dynamic med3 must fall back to baseline lowering"
            );
        }

        #[test]
        fn fmax_fmin_bit0_matches_baseline_across_edge_cases() {
            let mut cases = Vec::new();
            for &a in &EDGE_F32 {
                for &b in &EDGE_F32 {
                    cases.push([a, b, 0, 0]);
                }
            }
            for (op, name) in [(0x10u32, "v_max_f32"), (0x0F, "v_min_f32")] {
                let body = [vop2(op, 0, 2, vgpr(1))];
                let base = eval_shader(0, &body, &cases);
                let fast = eval_shader(1, &body, &cases);
                for ((label_b, b_res), (label_f, f_res)) in base.iter().zip(fast.iter()) {
                    assert_eq!(label_b, label_f);
                    for (idx, (&[a, b, ..], (&g0, &g1))) in cases.iter().zip(b_res.iter().zip(f_res.iter())).enumerate() {
                        let both_zero = (a & 0x7FFF_FFFF) == 0 && (b & 0x7FFF_FFFF) == 0;
                        if both_zero && *label_f == "warp" {
                            // DXIL FMax/FMin leaves +0 vs -0 sign unspecified when both inputs are zero;
                            // verify both results are zero.
                            assert_eq!(g1 & 0x7FFF_FFFF, 0, "warp {name} case {idx} ({a:#010x}, {b:#010x}): got {g1:#010x}");
                        } else {
                            assert!(
                                bits_match_nan_aware(g1, g0),
                                "{label_f} {name} mismatch at ({a:#010x}, {b:#010x}): fast={g1:#010x}, base={g0:#010x}"
                            );
                        }
                    }
                }
            }
        }

        /// The console orders -0 below +0 (RDNA2 ISA, `v_max_f32` / `v_min_f32`): the max of
        /// two zeros is +0 unless both are -0, the min -0 unless both are +0. A reciprocal of
        /// the max carries that sign into an infinity, so a max that gives -0 where the console
        /// gives +0 turns +inf into -inf.
        ///
        /// Under `bits = 0` (the emulated form), every backend must match the console's exact
        /// signed bits. Under `bits = 1` (native DXIL `FMax`/`FMin`), DXIL leaves the zero sign
        /// of two zeros open on any driver, so only the magnitude is guaranteed.
        #[test]
        fn fmax_fmin_bit0_signed_zero_and_rcp_match_rdna2_contract() {
            const P: u32 = 0x0000_0000; // +0.0
            const N: u32 = 0x8000_0000; // -0.0
            const PINF: u32 = 0x7F80_0000;
            const NINF: u32 = 0xFF80_0000;
            let cases = [[P, P, 0, 0], [P, N, 0, 0], [N, P, 0, 0], [N, N, 0, 0]];
            // v0 = op(v1, v2); for the reciprocal, v0 = v_rcp_f32(v_max_f32(v1, v2)).
            let max = [vop2(0x10, 0, 2, vgpr(1))];
            let min = [vop2(0x0F, 0, 2, vgpr(1))];
            let rcp_of_max = [vop2(0x10, 0, 2, vgpr(1)), vop1(0x2A, 0, vgpr(0))];
            // (name, body, the console's result per case, the result's magnitude)
            let programs: [(&str, &[u32], [u32; 4], u32); 3] = [
                ("v_max_f32", &max, [P, P, P, N], 0),
                ("v_min_f32", &min, [P, N, N, N], 0),
                ("v_rcp_f32(v_max_f32)", &rcp_of_max, [PINF, PINF, PINF, NINF], PINF),
            ];
            for bits in [0, 1] {
                for (name, body, want, magnitude) in programs {
                    for (label, got) in eval_shader(bits, body, &cases) {
                        for ((&[a, b, ..], &g), &w) in cases.iter().zip(&got).zip(&want) {
                            if bits == 1 {
                                // DXIL leaves the sign of FMax / FMin of two zeros open on any
                                // driver, so only the magnitude is the contract for the native form.
                                assert_eq!(
                                    g & 0x7FFF_FFFF,
                                    magnitude,
                                    "{label} bits={bits} {name} ({a:#010x}, {b:#010x}): got {g:#010x}"
                                );
                            } else {
                                assert_eq!(
                                    g, w,
                                    "{label} bits={bits} {name} ({a:#010x}, {b:#010x}): got {g:#010x}, console {w:#010x}"
                                );
                            }
                        }
                    }
                }
            }
        }

        #[test]
        fn legacy_mul_bit1_matches_baseline_across_edge_cases_and_constants() {
            let mut pair_cases = Vec::new();
            for &a in &EDGE_F32 {
                for &b in &EDGE_F32 {
                    pair_cases.push([a, b, 0, 0]);
                }
            }
            let dyn_body = [vop2(0x07, 0, 2, vgpr(1))];
            let base = eval_shader(0, &dyn_body, &pair_cases);
            let fast = eval_shader(2, &dyn_body, &pair_cases);
            for ((label_b, b_res), (label_f, f_res)) in base.iter().zip(fast.iter()) {
                assert_eq!(label_b, label_f);
                for (&[a, b, ..], (&g0, &g1)) in pair_cases.iter().zip(b_res.iter().zip(f_res.iter())) {
                    assert!(
                        bits_match_nan_aware(g1, g0),
                        "{label_f} dynamic legacy_mul ({a:#010x}, {b:#010x}): fast={g1:#010x}, base={g0:#010x}"
                    );
                }
            }

            let single_cases: Vec<[u32; 4]> = EDGE_F32.iter().map(|&a| [a, 0, 0, 0]).collect();
            for (cname, cbits) in [
                ("normal +2.0", 2.0f32.to_bits()),
                ("normal -0.5", (-0.5f32).to_bits()),
                ("subnormal", 0x0000_0001),
                ("zero", 0.0f32.to_bits()),
                ("inf", f32::INFINITY.to_bits()),
                ("qNaN", 0x7FC0_0000),
            ] {
                let body = [vop2(0x07, 0, 1, 0xFF), cbits];
                let base_c = eval_shader(0, &body, &single_cases);
                let fast_c = eval_shader(2, &body, &single_cases);
                for ((_, b_res), (label_f, f_res)) in base_c.iter().zip(fast_c.iter()) {
                    for (&[a, ..], (&g0, &g1)) in single_cases.iter().zip(b_res.iter().zip(f_res.iter())) {
                        assert!(
                            bits_match_nan_aware(g1, g0),
                            "{label_f} const({cname}) legacy_mul ({a:#010x}): fast={g1:#010x}, base={g0:#010x}"
                        );
                    }
                }
            }
        }

        #[test]
        fn med3_ieee_observes_signaling_nan_order_and_ignores_omod() {
            let snan = 0x7F81_2345;
            let neg_snan = 0xFF82_3456;
            let neg_one = (-1.0f32).to_bits();
            let neg_two = (-2.0f32).to_bits();
            let (zero, quarter, half, one) = (0, 0.25f32.to_bits(), 0.5f32.to_bits(), 1.0f32.to_bits());

            // Raw operands, IEEE-off results [unscaled, mul:2], and the IEEE-on result.
            // Native MED3 quiets a signaling NaN in src2 while retaining its sign and payload.
            let samples = [
                ([snan, neg_one, one, 0], [neg_one, neg_two], one),
                ([neg_one, snan, one, 0], [neg_one, neg_two], one),
                ([neg_one, one, snan, 0], [neg_one, neg_two], 0x7FC1_2345),
                ([neg_snan, neg_one, one, 0], [neg_one, neg_two], one),
                ([neg_one, neg_snan, one, 0], [neg_one, neg_two], one),
                ([neg_one, one, neg_snan, 0], [neg_one, neg_two], 0xFFC2_3456),
                ([neg_one, quarter, one, 0], [quarter, half], quarter),
                ([neg_one, zero, one, 0], [zero, zero], zero),
            ];
            let inputs = samples.map(|(input, _, _)| input);
            let [op, sources] = vop3_med3(0, vgpr(1), vgpr(2), vgpr(3));
            // The single-thread shader has no wave operations. Both guest wave sizes
            // can use the normal arithmetic path on any SM 6.6 device, including WARP.
            for (guest_wave, wave64) in [(32, false), (64, true)] {
                for (scale, omod) in [0, 1 << 27].into_iter().enumerate() {
                    for ieee in [0, 1] {
                        // s_setreg_imm32_b32 hwreg(HW_REG_MODE, 9, 1), ieee; s_nop 7; v_med3_f32.
                        let body = [0xBA80_0241, ieee, 0xBF80_0007, op, sources | omod];
                        let shader = with_float_bits(0, || build_cs_with(&body, false, [1, 1, 1], wave64, true));
                        run_cases(&shader, &inputs, |backend, input, actual| {
                            let &(_, off, on) = samples.iter().find(|(bits, _, _)| *bits == input).unwrap();
                            let expected = if ieee == 0 { off[scale] } else { on };
                            assert_eq!(
                                actual, expected,
                                "{backend} guest wave{guest_wave} MODE.IEEE={ieee} scale={} inputs {input:08x?}: got {actual:08x}, expected {expected:08x}",
                                1 << scale,
                            );
                        });
                    }
                }
            }
        }

        #[test]
        fn med3_ieee_result_classes_with_fixed_denorm_mode() {
            let snan = 0x7F81_2345;
            let qnan = f32::NAN.to_bits();
            let inf = f32::INFINITY.to_bits();
            let neg_inf = f32::NEG_INFINITY.to_bits();
            let neg_zero = (-0.0f32).to_bits();
            let one = 1.0f32.to_bits();
            let neg_one = (-1.0f32).to_bits();
            // Raw operands and results for IEEE clear/set, checked on native RDNA2.
            let cases = [
                ([snan, neg_inf, inf], [neg_inf, inf]),
                ([neg_inf, snan, inf], [neg_inf, inf]),
                ([neg_inf, inf, snan], [neg_inf, qnan]),
                ([snan, neg_one, one], [neg_one, one]),
                ([snan, neg_inf, neg_zero], [neg_inf, neg_zero]),
                ([snan, neg_inf, 0], [neg_inf, 0]),
                ([inf, neg_zero, neg_inf], [neg_zero, neg_zero]),
                ([inf, 0, neg_inf], [0, 0]),
                ([snan, one, qnan], [one, qnan]),
            ];
            let [op, sources] = vop3_med3(0, vgpr(1), vgpr(2), vgpr(3));
            for (guest_wave, wave64) in [(32, false), (64, true)] {
                for ieee in [0, 1] {
                    // Set FP_DENORM32=0 and then IEEE, waiting after each register write.
                    let body = [
                        0xBA80_0901, 0, 0xBF80_0007, 0xBA80_0241, ieee, 0xBF80_0007, op, sources,
                    ];
                    let shader = with_float_bits(0, || {
                        build_cs_with(&body, false, [1, 1, 1], wave64, true)
                    });
                    let inputs = cases.map(|([a, b, c], expected)| [a, b, c, expected[ieee as usize]]);
                    run_cases(&shader, &inputs, |backend, [a, b, c, expected], actual| {
                        assert!(
                            bits_match_nan_aware(actual, expected),
                            "{backend} guest wave{guest_wave} IEEE={ieee} \
                             ({a:08x}, {b:08x}, {c:08x}): got {actual:08x}, expected {expected:08x}",
                        );
                    });
                }
            }
        }

        #[test]
        fn med3_ieee_follows_sgpr_mode_writes() {
            let one = 1.0f32.to_bits();
            let neg_one = (-1.0f32).to_bits();
            let snan = 0x7F81_2345;
            let neg_snan = 0xFF82_3456;
            // s3 holds the requested bit. Exercise 0 -> 1 -> 0 on the same
            // pipeline, then check that writes of 2 and 3 use only the low bit.
            let samples = [
                ([snan, neg_one, one, 0], neg_one),
                ([snan, neg_one, one, 1], one),
                ([snan, neg_one, one, 0], neg_one),
                ([snan, neg_one, one, 2], neg_one),
                ([snan, neg_one, one, 3], one),
                ([neg_one, one, neg_snan, 0], neg_one),
                ([neg_one, one, neg_snan, 1], 0xFFC2_3456),
            ];
            let inputs = samples.map(|(input, _)| input);
            let [med3, sources] = vop3_med3(0, vgpr(1), vgpr(2), vgpr(3));
            // s_setreg_b32 hwreg(HW_REG_MODE, 9, 1), s3; s_nop 7.
            let write_ieee = 0xB983_0241;
            let wait = 0xBF80_0007;
            let arithmetic = [write_ieee, wait, med3, sources];
            // s_getreg_b32 s6, hwreg(HW_REG_MODE, 9, 1); v_mov_b32 v0, s6.
            let read_ieee = [write_ieee, wait, 0xB906_0241, vop1(0x001, 0, sgpr(6))];

            // These single-thread shaders require no physical wave size.
            for (guest_wave, wave64) in [(32, false), (64, true)] {
                let build = |body: &[u32]| with_float_bits(0, || build_cs_with(body, false, [1, 1, 1], wave64, true));
                run_cases(&build(&arithmetic), &inputs, |backend, input, actual| {
                    let &(_, expected) = samples.iter().find(|(bits, _)| *bits == input).unwrap();
                    assert_eq!(
                        actual, expected,
                        "{backend} guest wave{guest_wave} MED3 inputs {input:08x?}: got {actual:08x}, expected {expected:08x}",
                    );
                });
                run_cases(&build(&read_ieee), &inputs, |backend, input, actual| {
                    assert_eq!(
                        actual, input[3] & 1,
                        "{backend} guest wave{guest_wave} MODE.IEEE read after writing s3={:08x}", input[3],
                    );
                });
            }
        }

        #[test]
        fn med3_bit2_matches_baseline_for_all_permutations_and_edge_cases() {
            let single_cases: Vec<[u32; 4]> = EDGE_F32.iter().map(|&a| [a, 0, 0, 0]).collect();
            let configs: [(&str, u32, u32, [u32; 2]); 5] = [
                ("perm0 (v, 0, 1)", 0.0f32.to_bits(), 1.0f32.to_bits(), vop3_med3(0, vgpr(1), 128, 242)),
                ("perm1 (0, v, 1)", 0.0f32.to_bits(), 1.0f32.to_bits(), vop3_med3(0, 128, vgpr(1), 242)),
                ("perm2 (0, 1, v)", 0.0f32.to_bits(), 1.0f32.to_bits(), vop3_med3(0, 128, 242, vgpr(1))),
                ("reversed (v, 1, -1)", 1.0f32.to_bits(), (-1.0f32).to_bits(), vop3_med3(0, vgpr(1), 242, 243)),
                ("signed zeros (v, -0, +0)", 0x8000_0000, 0x0000_0000, vop3_med3(0, vgpr(1), 240, 128)),
            ];
            for (label, c1, c2, body) in configs {
                // For the signed-zeros check use v_mov_lit(-0.0) + inline +0.0 (`128`);
                // for the first four inline-constant configs, emit `vop3_med3` directly.
                let body_vec: Vec<u32> = if c1 == 0x8000_0000 {
                    let mut v = v_mov_lit(2, 0x8000_0000).to_vec();
                    v.extend_from_slice(&vop3_med3(0, vgpr(1), vgpr(2), 128));
                    v
                } else {
                    body.to_vec()
                };
                let base = eval_shader(0, &body_vec, &single_cases);
                let fast = eval_shader(4, &body_vec, &single_cases);
                let lo_bits = if f32::from_bits(c1).total_cmp(&f32::from_bits(c2)).is_le() { c1 } else { c2 };
                for ((_, b_res), (backend, f_res)) in base.iter().zip(fast.iter()) {
                    for (&[a, ..], (&g0, &g1)) in single_cases.iter().zip(b_res.iter().zip(f_res.iter())) {
                        if f32::from_bits(a).is_nan() {
                            if (c1 & 0x7FFF_FFFF) == 0 && (c2 & 0x7FFF_FFFF) == 0 {
                                // The clamp ends in FMin(-0.0, +0.0), whose zero sign DXIL leaves open:
                                // WARP and hardware (RX 6950 XT: +0.0) may return either.
                                assert_eq!(g1 & 0x7FFF_FFFF, 0, "{backend} med3 {label} NaN input {a:#010x}: got {g1:#010x}");
                            } else {
                                // For med3(NaN, lo, hi), clamp yields lo (the non-NaN minimum), matching RDNA2.
                                assert_eq!(
                                    g1, lo_bits,
                                    "{backend} med3 {label} NaN input {a:#010x}: expected lo={lo_bits:#010x}, got {g1:#010x}"
                                );
                            }
                        } else if (g0 & 0x7FFF_FFFF) == 0
                            && (g1 & 0x7FFF_FFFF) == 0
                            && (*backend == "warp" || ((c1 & 0x7FFF_FFFF) == 0 && (c2 & 0x7FFF_FFFF) == 0))
                        {
                            // WARP's DXIL FMax/FMin and raw hardware FMin(FMax)/FMax(FMin) on (-0.0, +0.0)
                            // may differ in zero sign.
                        } else {
                            assert_eq!(
                                g1, g0,
                                "{backend} med3 {label} input {a:#010x}: fast={g1:#010x}, base={g0:#010x}"
                            );
                        }
                    }
                }
            }
        }

        /// The console's median of three floats outside MODE.IEEE, as the operand it gives (its
        /// index): the median, or with a NaN among them the least of the others (none for three
        /// NaNs). Zeros order -0 below +0.
        fn console_median(values: [f32; 3]) -> Option<usize> {
            let mut numbers: Vec<usize> = (0..3).filter(|&k| !values[k].is_nan()).collect();
            numbers.sort_by(|&x, &y| values[x].total_cmp(&values[y]));
            match numbers.len() {
                0 => None,
                3 => Some(numbers[1]),
                _ => Some(numbers[0]),
            }
        }

        /// Whether `got` is `want` but for what a host's `FMin` and `FMax` leave open: the payload
        /// of a NaN, and where `loose` (two operands are zeros of either sign, or one is a
        /// denormal the host may flush), which zero-like value (`zeroish`) a tie gives.
        fn same_median(got: u32, want: u32, loose: bool, zeroish: impl Fn(u32) -> bool, nan: impl Fn(u32) -> bool) -> bool {
            got == want || (nan(got) && nan(want)) || (loose && zeroish(got) && zeroish(want))
        }

        /// `XIAOHU_FAST_MED3`'s form of `v_med3_f32`, on the hardware and WARP, for every triple
        /// of [`EDGE_F32`]: what the console gives, NaN in any place included (the median of a
        /// clamp whose bound is a NaN is the other bound's side, the least: `med3(1, 2, NaN)`
        /// is 1 and `med3(NaN, 1, 0)` is 0), and what the default form gives. Only a tie of
        /// two zeros, or a denormal the host flushes, can give another zero-like value.
        #[test]
        fn fast_med3_gives_the_console_median_with_a_nan_anywhere() {
            let body = vop3_med3(0, vgpr(1), vgpr(2), vgpr(3));
            let build = |fast| with_float_bits(0, || crate::emit::lower::with_fast_med3(fast, || build_valu_cs(&body)));
            let (default, fast) = (build(false), build(true));
            assert_eq!(default.dxil, with_float_bits(0, || build_valu_cs(&body)).dxil, "the switch is off by default");
            assert_ne!(default.dxil, fast.dxil, "the switch reaches v_med3_f32");
            validate_dxil(&fast.dxil, "fast v_med3_f32");
            let mut cases = Vec::new();
            for &a in &EDGE_F32 {
                for &b in &EDGE_F32 {
                    for &c in &EDGE_F32 {
                        cases.push([a, b, c, 0]);
                    }
                }
            }
            let (one, two, nan) = (1.0f32.to_bits(), 2.0f32.to_bits(), 0x7FC0_0000);
            cases.extend([[one, two, nan, 0], [nan, one, 0, 0]]);
            let zeroish = |w: u32| w & 0x7F80_0000 == 0;
            let nan_bits = |w: u32| w & 0x7FFF_FFFF > 0x7F80_0000;
            let console = |[a, b, c, _]: [u32; 4]| {
                let words = [a, b, c];
                let loose = words.iter().filter(|&&w| zeroish(w)).count() >= 2
                    || words.iter().any(|&w| zeroish(w) && w & 0x7FFF_FFFF != 0);
                let want = console_median(words.map(f32::from_bits)).map_or(nan, |k| words[k]);
                (words, want, loose)
            };
            // The default form is the reference the model is checked against.
            let mut defaults = Vec::new();
            run_cases(&default, &cases, |backend, case, got| {
                let (words, want, loose) = console(case);
                assert!(
                    same_median(got, want, loose, zeroish, nan_bits),
                    "{backend} default med3{words:08x?}: got {got:#010x}, the console gives {want:#010x}"
                );
                defaults.push((backend.to_owned(), case, got));
            });
            let mut at = 0;
            run_cases(&fast, &cases, |backend, case, got| {
                let (words, want, loose) = console(case);
                assert!(
                    same_median(got, want, loose, zeroish, nan_bits),
                    "{backend} fast med3{words:08x?}: got {got:#010x}, the console gives {want:#010x}"
                );
                let (ref label, at_case, base) = defaults[at];
                assert_eq!((label.as_str(), at_case), (backend, case));
                assert!(
                    same_median(got, base, loose, zeroish, nan_bits),
                    "{backend} med3{words:08x?}: fast {got:#010x}, default {base:#010x}"
                );
                at += 1;
            });
            assert_eq!(at, defaults.len());
        }

        /// `v_med3_f16` takes `XIAOHU_FAST_MED3`'s form too (in f32, as without it): the console's
        /// median for every triple of halves, a NaN in any place included, on the hardware and WARP.
        #[test]
        fn fast_med3_gives_the_console_median_of_halves() {
            let body = [(0x35 << 26) | (0x357 << 16), (vgpr(3) as u32) << 18 | (vgpr(2) as u32) << 9 | vgpr(1) as u32];
            let build = |fast| with_float_bits(0, || crate::emit::lower::with_fast_med3(fast, || build_valu_cs(&body)));
            let fast = build(true);
            assert_ne!(build(false).dxil, fast.dxil, "the switch reaches v_med3_f16");
            validate_dxil(&fast.dxil, "fast v_med3_f16");
            const HALVES: [u32; 13] = [
                0x0000, 0x8000, 0x3C00, 0xBC00, 0x3800, 0x4000, 0x0001, 0x8001, 0x7BFF, 0x7C00, 0xFC00, 0x7E00, 0xFE01,
            ];
            let value = |h: u32| {
                let (e, m) = (h >> 10 & 0x1F, h & 0x3FF);
                let x = match e {
                    0 => m as f32 * 2f32.powi(-24),
                    31 if m == 0 => f32::INFINITY,
                    31 => f32::NAN,
                    _ => (1024 + m) as f32 * 2f32.powi(e as i32 - 25),
                };
                if h & 0x8000 != 0 { -x } else { x }
            };
            let mut cases = Vec::new();
            for &a in &HALVES {
                for &b in &HALVES {
                    for &c in &HALVES {
                        cases.push([a, b, c, 0]);
                    }
                }
            }
            // Halves are widened to f32 normals, so only zeros tie.
            let zero = |h: u32| h & 0x7FFF == 0;
            let nan = |h: u32| h & 0x7FFF > 0x7C00;
            run_cases(&fast, &cases, |backend, [a, b, c, _], got| {
                let words = [a, b, c];
                let want = console_median(words.map(value)).map_or(0x7E00, |k| words[k]);
                let got = got & 0xFFFF;
                let loose = words.iter().filter(|&&h| zero(h)).count() >= 2;
                assert!(
                    same_median(got, want, loose, zero, nan),
                    "{backend} fast v_med3_f16({a:#06x}, {b:#06x}, {c:#06x}): got {got:#06x}, the console gives {want:#06x}"
                );
            });
        }

        /// With MODE.IEEE known only at run time, `XIAOHU_FAST_MED3` takes the branch that runs
        /// with it clear, which gives the console's NaN rule, and leaves the IEEE branch as it is.
        #[test]
        fn fast_med3_takes_the_runtime_mode_branch_with_ieee_clear() {
            let one = 1.0f32.to_bits();
            let neg_one = (-1.0f32).to_bits();
            let snan = 0x7F81_2345;
            let neg_snan = 0xFF82_3456;
            let samples = [
                ([snan, neg_one, one, 0], neg_one),
                ([snan, neg_one, one, 1], one),
                ([neg_one, one, neg_snan, 0], neg_one),
                ([neg_one, one, neg_snan, 1], 0xFFC2_3456),
                ([one, 0x7FC0_0000, neg_one, 2], neg_one),
                ([neg_one, 0.5f32.to_bits(), one, 0], 0.5f32.to_bits()),
            ];
            let inputs = samples.map(|(input, _)| input);
            let [med3, sources] = vop3_med3(0, vgpr(1), vgpr(2), vgpr(3));
            // s_setreg_b32 hwreg(HW_REG_MODE, 9, 1), s3; s_nop 7; v_med3_f32.
            let body = [0xB983_0241, 0xBF80_0007, med3, sources];
            for (guest_wave, wave64) in [(32, false), (64, true)] {
                let build = |fast| {
                    with_float_bits(0, || {
                        crate::emit::lower::with_fast_med3(fast, || build_cs_with(&body, false, [1, 1, 1], wave64, true))
                    })
                };
                let fast = build(true);
                assert_ne!(build(false).dxil, fast.dxil, "the switch reaches the branch with MODE.IEEE clear");
                run_cases(&fast, &inputs, |backend, input, actual| {
                    let &(_, expected) = samples.iter().find(|(bits, _)| *bits == input).unwrap();
                    assert_eq!(
                        actual, expected,
                        "{backend} guest wave{guest_wave} fast MED3 inputs {input:08x?}: got {actual:08x}, expected {expected:08x}",
                    );
                });
            }
        }

        #[test]
        fn all_bitmask_combinations_match_baseline_on_combined_shader() {
            // Exercises v_max_f32, v_min_f32, v_mul_legacy_f32, and med3(x, -1.0, 1.0) together.
            let body = [
                vop2(0x10, 5, 2, vgpr(1)), // v5 = max(v1, v2)
                vop2(0x0F, 6, 2, vgpr(1)), // v6 = min(v1, v2)
                vop2(0x07, 7, 6, vgpr(5)), // v7 = legacy_mul(v5, v6)
                vop3_med3(0, vgpr(7), 243, 242)[0], // v0 = med3(v7, -1.0, 1.0)
                vop3_med3(0, vgpr(7), 243, 242)[1],
            ];

            let mut cases = Vec::new();
            for &a in &EDGE_F32 {
                for &b in &EDGE_F32 {
                    cases.push([a, b, 0, 0]);
                }
            }
            let base = eval_shader(0, &body, &cases);
            for mask in 1..=7u32 {
                let fast = eval_shader(mask, &body, &cases);
                for ((_, b_res), (backend, f_res)) in base.iter().zip(fast.iter()) {
                    for (&[a, b, ..], (&g0, &g1)) in cases.iter().zip(b_res.iter().zip(f_res.iter())) {
                        // When bit 2 is set and v7 is NaN, clamp produces -1.0 while baseline returns min = -1.0 too;
                        // if WARP leaves +/-0 sign unspecified under bit 0, check magnitude for all-zero pairs.
                        let both_zero = (a & 0x7FFF_FFFF) == 0 && (b & 0x7FFF_FFFF) == 0;
                        if both_zero && *backend == "warp" && (mask & 1 != 0) {
                            assert_eq!(g1 & 0x7FFF_FFFF, 0);
                        } else if f32::from_bits(g0).is_nan() && (mask & 4 != 0) {
                            assert_eq!(g1, (-1.0f32).to_bits());
                        } else {
                            assert!(
                                bits_match_nan_aware(g1, g0),
                                "{backend} combined mask={mask} ({a:#010x}, {b:#010x}): fast={g1:#010x}, base={g0:#010x}"
                            );
                        }
                    }
                }
            }
        }

        #[test]
        fn wave32_non_nvidia_keeps_host_float_disabled_while_nvidia_enables_it() {
            assert_eq!(crate::emit::lower::resolve_host_float_bits(0b111, false), 0);
            assert_eq!(crate::emit::lower::resolve_host_float_bits(0b111, true), 0b111);
            assert_eq!(crate::emit::lower::resolve_host_float_bits(0b101, true), 0b101);

            let max_body = [vop2(0x10, 0, 2, vgpr(1))];
            let prev_wave = crate::emit::lower::TEST_HOST_WAVE32.replace(Some(true));
            let base_w32 = with_float_bits(0, || build_valu_cs(&max_body).dxil);
            let non_nv_w32 = with_float_bits(
                crate::emit::lower::resolve_host_float_bits(0b111, false),
                || build_valu_cs(&max_body).dxil,
            );
            let nv_w32 = with_float_bits(
                crate::emit::lower::resolve_host_float_bits(0b111, true),
                || build_valu_cs(&max_body).dxil,
            );
            crate::emit::lower::TEST_HOST_WAVE32.set(prev_wave);

            assert_eq!(base_w32, non_nv_w32, "wave32 non-NVIDIA must match baseline DXIL");
            assert_ne!(base_w32, nv_w32, "wave32 NVIDIA with XIAOHU_HOST_FLOAT must emit optimized DXIL");
        }
    }

    const VCC_LO: u32 = 106;
    const EXEC_LO: u32 = 126;
    /// VOPC `v_cmp_eq_u32 vcc_lo, k, v0` (`k` an inline constant 0..=64; v0: the thread's id).
    const fn v_cmp_eq_v0(k: u32) -> u32 {
        0x7C00_0000 | 0xC2 << 17 | (128 + k)
    }
    /// SOP1 `s_and_saveexec_b32 s<sdst>, vcc_lo`.
    const fn s_and_saveexec_vcc(sdst: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | 0x3C << 8 | VCC_LO
    }
    /// SOP2 `s_or_b32 exec_lo, exec_lo, s<s>`.
    const fn s_or_exec(s: u32) -> u32 {
        0x8000_0000 | 0x10 << 23 | EXEC_LO << 16 | s << 8 | EXEC_LO
    }
    /// SOPP `s_cbranch_execz` `skip` dwords ahead of the next instruction.
    const fn s_cbranch_execz(skip: u32) -> u32 {
        0xBF80_0000 | 8 << 16 | skip
    }

    /// SOPP `s_barrier`.
    const S_BARRIER: u32 = 0xBF8A_0000;
    /// SOP1 `s_and_saveexec_b64 s[sdst:sdst+1], vcc`.
    const fn s_and_saveexec_vcc64(sdst: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | 0x24 << 8 | VCC_LO
    }
    /// SOP2 `s_or_b64 exec, exec, s[s:s+1]`.
    const fn s_or_exec64(s: u32) -> u32 {
        0x8000_0000 | 0x11 << 23 | EXEC_LO << 16 | s << 8 | EXEC_LO
    }

    #[test]
    fn entry_barrier_then_scalar_join_is_not_a_loop() {
        // The first EXECZ guards only a barrier. Its appended meeting block jumps
        // back in storage order, not in control flow. The second guards an SGPR.
        let words = [v_cmp_eq_v0(0), s_and_saveexec_vcc64(20), s_cbranch_execz(1),
            S_BARRIER, s_or_exec64(20), s_mov_b32(16, 129), v_cmp_eq_v0(32),
            s_and_saveexec_vcc64(20), s_cbranch_execz(1), s_mov_b32(16, 130),
            s_or_exec64(20), vop1(1, 0, 16)];
        let code = words.iter().copied().chain([S_ENDPGM]).flat_map(u32::to_le_bytes).collect::<Vec<_>>();
        let p = ir::build(&code, true, 8).unwrap();
        let mut rewritten = ir::reconverge_entry_barrier(&p).unwrap();
        let st = structure::structure(&rewritten).unwrap();
        let wide = lower::escaping_execz_branches(&rewritten, &st);
        assert_eq!(wide.len(), 1);
        assert!(!lower::unsafe_scalar_widening(&rewritten, &wide));
        // A real back edge to the entry must still fail closed.
        let end = rewritten.blocks.iter_mut().find(|b| b.exit == ir::Exit::End).unwrap();
        end.exit = ir::Exit::Jump(0);
        assert!(lower::unsafe_scalar_widening(&rewritten, &wide));
        for wave32 in [true, false] {
            let was = lower::TEST_HOST_WAVE32.replace(Some(wave32));
            build_cs_with(&words, false, [128, 1, 1], true, true);
            lower::TEST_HOST_WAVE32.set(was);
        }
    }

    #[test]
    fn non_entry_scalar_join_cannot_widen_over_a_group_barrier() {
        // The first (scalar) branch puts the EXECZ in a non-entry block. The
        // scalar is live at the join; only the fallthrough arm has the barrier.
        let words = [s_mov_b32(16, 129), 0xbf06_8000, 0xbf84_0001, vop1(1, 2, 128),
            v_cmp_eq_v0(0), s_and_saveexec_vcc64(20), s_cbranch_execz(2),
            s_mov_b32(16, 130), S_BARRIER, s_or_exec64(20), vop1(1, 5, 16), S_ENDPGM];
        let native = NativeProgram { stage: HwStage::Cs, wave64: true, vgprs: 8, layout: vec![], used: vec![],
            io: StageIo::Cs(ComputeIo { threads: [128, 1, 1], rsrc2: 1 << 15 }),
            code: words.into_iter().flat_map(u32::to_le_bytes).collect() };
        let p = ir::build(&native.code, true, 8).unwrap();
        assert!(ir::reconverge_entry_barrier(&p).is_none());
        let st = structure::structure(&p).unwrap();
        let wide = lower::escaping_execz_branches(&p, &st);
        assert_eq!(wide.len(), 1);
        assert!(!wide.contains(&0));
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let io = io::raise(&p, &native).unwrap();
        let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
        for host_wave32 in [true, false] {
            let was = lower::TEST_HOST_WAVE32.replace(Some(host_wave32));
            let result = super::super::emit(&c, &native, &p, &st, &io, &res);
            lower::TEST_HOST_WAVE32.set(was);
            assert!(matches!(result, Err(crate::ShaderError::Unsupported { what: "a wave-wide EXECZ branch can bypass a group barrier", .. })), "host_wave32={host_wave32}: {:?}", result.err());
        }
    }

    /// Where the two host waves of a console wave meet for LDS, a program
    /// `by_hash::FENCED_MEETINGS` names also fences its buffer writes: at the accesses every lane
    /// runs, and around a region only some lanes run. On a host of 64-lane waves nothing changes.
    #[test]
    fn the_lds_meetings_of_a_listed_program_fence_buffers_too() {
        use super::super::by_hash::{Lowering, enter_lowering};
        let write = [0xD834_0000, 0x0000_0506]; // ds_write_b32 v6, v5
        let read = [0xD8D8_0000, 0x0900_0006]; // ds_read_b32 v9, v6
        let straight = [vop1(1, 5, 128), vop1(1, 6, 128), write[0], write[1], read[0], read[1]];
        // lane 0 alone writes, every lane reads
        let region = [
            vop1(1, 5, 128), vop1(1, 6, 128), v_cmp_eq_v0(0), s_and_saveexec_vcc64(20), s_cbranch_execz(2),
            write[0], write[1], s_or_exec64(20), read[0], read[1],
        ];
        let modes = |body: &[u32], listed: bool, host_wave32: bool| {
            let _in = enter_lowering(Lowering { fenced_meetings: listed, ..Lowering::default() });
            let was = lower::TEST_HOST_WAVE32.replace(Some(host_wave32));
            let mut modes = Vec::new();
            let shader = build_cs_full(
                body,
                false,
                test_cs_io([64, 1, 1]),
                true,
                false,
                None,
                256,
                |l: &lower::Lowered| modes = l.barrier_modes.clone(),
            );
            lower::TEST_HOST_WAVE32.set(was);
            (modes, shader.lds_meetings[0] as usize)
        };
        for body in [&straight[..], &region[..]] {
            let (plain, meetings) = modes(body, false, true);
            assert!(meetings > 0 && plain.iter().all(|&m| m == 1 | 8), "{plain:?}");
            let (fenced, same) = modes(body, true, true);
            assert_eq!((same, fenced.len()), (meetings, plain.len()), "no meeting more or less");
            assert_eq!(fenced.iter().filter(|&&m| m == 1 | 2 | 8).count(), meetings, "{fenced:?}");
            assert_eq!(modes(body, true, false), modes(body, false, false), "a host of 64-lane waves");
        }
    }

    /// A console wave that goes around an exchange on its own count of lanes: in a group of two
    /// console waves it gets the exchange's barriers on its side ([`crate::emit::even_barriers`]);
    /// a group of one wave, whose two host waves count alike, is left as it is.
    #[test]
    fn a_wave_of_several_goes_around_an_exchange_with_its_barriers() {
        // SOP1 `s_bcnt1_i32_b64 s<sdst>, vcc`, SOPP `s_cbranch_scc0`.
        const fn s_bcnt1_vcc64(sdst: u32) -> u32 {
            0xBE80_0000 | sdst << 16 | 0x10 << 8 | VCC_LO
        }
        const fn s_cbranch_scc0(skip: u32) -> u32 {
            0xBF80_0000 | 4 << 16 | skip
        }
        let body = [
            v_cmp_eq_v0(5), s_bcnt1_vcc64(16), s_cbranch_scc0(3),
            v_cmp_eq_v0(6), s_bcnt1_vcc64(17), vop1(1, 0, 17), S_BARRIER,
        ];
        let was = lower::TEST_HOST_WAVE32.replace(Some(true));
        let made = |threads: u32, on: bool| {
            crate::emit::with_even_barriers(on, || {
                build_cs_with(&body, false, [threads, 1, 1], true, true).dxil
            })
        };
        let (two, two_off) = (made(128, true), made(128, false));
        let (one, one_off) = (made(64, true), made(64, false));
        lower::TEST_HOST_WAVE32.set(was);
        assert_ne!(two, two_off, "two console waves");
        assert_eq!(one, one_off, "one console wave");
    }

    #[test]
    fn single_guard_scalar_and_barrier_preserve_both_wave_decisions() {
        let body = [
            s_mov_b32(16, 129), v_cmp_eq_v0(32), s_and_saveexec_vcc64(20), s_cbranch_execz(2),
            s_mov_b32(16, 130), S_BARRIER, s_or_exec64(20), vop1(1, 0, 16),
        ];
        // Both the original guard and the retest after the unconditional
        // meeting must be wide. Neither is an independent scalar join now.
        for host_wave32 in [true, false] {
            let (_, widened) = translated(&body, 128, true, host_wave32);
            assert_eq!(widened, 2, "host_wave32={host_wave32}");
        }
    }

    #[test]
    fn execz_scalar_and_group_barrier_readback() {
        if xiaohu_core::agility::tests_lack_shader_model_6_6() {
            return;
        }
        let _lock = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for width in [32, 64] {
            let hosts = wave_hosts(width);
            if hosts.is_empty() {
                eprintln!("EXECZ readback skipped: no D3D12 adapter supporting wave{width}");
                continue;
            }
            let previous = lower::TEST_HOST_WAVE32.replace(Some(width == 32));
            for (adapter, host) in hosts {
                for (selected, barrier) in [0, 32, 64, 255].into_iter().flat_map(|lane| [(lane, false), (lane, true)]) {
                    let compare = if selected == 255 { 0x7d84_00c1 } else { v_cmp_eq_v0(selected) };
                    let mut words = vec![s_mov_b32(16, 129), compare, s_and_saveexec_vcc64(20), s_cbranch_execz(1 + u32::from(barrier)), s_mov_b32(16, 130)];
                    if barrier { words.push(S_BARRIER); }
                    words.extend([s_or_exec64(20), vop1(1, 5, 16), 0x340c_0082]);
                    let mut store = mubuf(0x1c, 5, 6, 8, false, 4);
                    store[0] |= 1 << 12;
                    words.extend(store);
                    let shader = build_cs_with(&words, false, [128, 1, 1], true, true);
                    let result = run_words(&host, &shader, [0; 4], 129).unwrap();
                    for lane in 0..128 { assert_eq!(result[lane+1], if lane as u32 / 64 == selected / 64 {2} else {1}, "{adapter} {width} selected {selected} barrier {barrier} lane {lane}"); }
                }
                let mut body = vec![0x340c_0082, 0x3a0e_00c0, 0x340e_0e82, 0xd834_0000, 0x0000_0006, 0x360a_0081, 0x7d84_0a80,
                    s_and_saveexec_vcc64(20), s_cbranch_execz(1), S_BARRIER, s_or_exec64(20), 0xd8d8_0000, 0x0500_0007, 0xbf8c_c07f];
                let mut store = mubuf(0x1c, 5, 6, 8, false, 4);
                store[0] |= 1 << 12;
                body.extend(store);
                let mut compute = test_cs_io([128, 1, 1]);
                compute.rsrc2 |= 1 << 15; // 128 LDS dwords for the cross-wave exchange
                let shader = build_cs_full(&body, false, compute, true, true, None, 0, |_| {});
                let result = run_words(&host, &shader, [0;4], 129).unwrap();
                for lane in 0..128 { assert_eq!(result[lane+1], (lane ^ 64) as u32, "{adapter} {width} lane {lane}"); }
                eprintln!("EXECZ scalar and group barrier readbacks passed: {adapter}, wave{width} target");
            }
            lower::TEST_HOST_WAVE32.set(previous);
        }
    }

    /// The heap handles (`(sampler, nonuniform)`) that translating `body` (a wave64 program
    /// with `wave64`) in a group of `threads` as `emit` does makes, and how many branches it
    /// took wave-wide. `host_wave32`: on a host whose widest wave is 32 lanes.
    fn translated(body: &[u32], threads: u32, wave64: bool, host_wave32: bool) -> (Vec<(bool, bool)>, usize) {
        super::super::shader::HEAP_HANDLES.with(|h| h.borrow_mut().clear());
        super::super::WIDENED.set(0);
        let was = lower::TEST_HOST_WAVE32.replace(Some(host_wave32));
        build_cs_with(body, false, [threads, 1, 1], wave64, true);
        lower::TEST_HOST_WAVE32.set(was);
        let handles = super::super::shader::HEAP_HANDLES.with(|h| h.take());
        assert!(!handles.is_empty(), "no heap handle made");
        (handles, super::super::WIDENED.get())
    }

    /// [`translated`] for a wave32 program in a group of 32 threads.
    fn handles_of(body: &[u32]) -> (Vec<(bool, bool)>, usize) {
        translated(body, 32, false, false)
    }

    fn all_uniform(handles: &[(bool, bool)]) -> bool {
        handles.iter().all(|&(_, nonuniform)| !nonuniform)
    }

    fn all_non_uniform(handles: &[(bool, bool)]) -> bool {
        handles.iter().all(|&(_, nonuniform)| nonuniform)
    }

    /// A descriptor loaded again in a region that lanes skip on their own (`s_and_saveexec`
    /// of a per-lane compare, `s_cbranch_execz`), used after the join: a phi of two edges,
    /// the skip's and the region's.
    fn per_lane_skip() -> Vec<u32> {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(2)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.push(s_or_exec(20));
        body
    }

    /// [`per_lane_skip`] in wave64 form (`s_and_saveexec_b64`, `s_or_b64 exec`).
    fn per_lane_skip64() -> Vec<u32> {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc64(20), s_cbranch_execz(2)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.push(s_or_exec64(20));
        body
    }

    /// [`per_lane_skip`]: the descriptor phi joins the skip's edge and the region's. On the
    /// console the region's scalar load runs once for the wave; the lowering asks for the skip
    /// to be the wave's, the retry takes that one branch wave-wide, and the joined descriptor
    /// is the wave's one, a uniform handle.
    #[test]
    fn a_descriptor_joined_from_two_edges_after_a_per_lane_skip_takes_the_skip_wave_wide() {
        let (handles, widened) = handles_of(&per_lane_skip());
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// Per-lane skips one inside the other, each loading the descriptor: both taken
    /// wave-wide, uniform.
    #[test]
    fn a_descriptor_joined_after_nested_per_lane_skips_takes_both_wave_wide() {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(8)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.extend([v_cmp_eq_v0(1), s_and_saveexec_vcc(21), s_cbranch_execz(2)]);
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.extend([s_or_exec(21), s_or_exec(20)]);
        let (handles, widened) = handles_of(&body);
        assert_eq!(widened, 2, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// A wave32 program on a wave32 host in a group of one wave: the console wave is the
    /// host's, the skip is taken wave-wide.
    #[test]
    fn a_wave32_join_on_a_wave32_host_takes_the_skip_wave_wide() {
        let (handles, widened) = translated(&per_lane_skip(), 32, false, true);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// A wave64 program on a host of 64-lane waves in a group of one wave: the console wave is
    /// the host's, the skip is taken wave-wide.
    #[test]
    fn a_wave64_join_on_a_wave64_host_takes_the_skip_wave_wide() {
        let (handles, widened) = translated(&per_lane_skip64(), 64, true, false);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// The same joins in groups of several console waves (four of 32 lanes, on either host;
    /// two of 64 on a wave64 host): each wave would take the skip on its own, so it is not
    /// taken wave-wide. Each lane keeps its own descriptor (non-uniform), nothing is asked of
    /// the retry, and the program is still translated.
    #[test]
    fn a_join_in_a_group_of_several_waves_falls_back_to_non_uniform() {
        for (body, threads, wave64, host_wave32) in [
            (per_lane_skip(), 128, false, true),
            (per_lane_skip(), 128, false, false),
            (per_lane_skip64(), 128, true, false),
        ] {
            let (handles, widened) = translated(&body, threads, wave64, host_wave32);
            let case = format!("{threads} threads, wave64 {wave64}, wave32 host {host_wave32}");
            assert_eq!(widened, 0, "{case}: {handles:?}");
            assert!(all_non_uniform(&handles), "{case}: {handles:?}");
        }
    }

    /// [`per_lane_skip`] with a group barrier (`s_barrier`) in the skipped region, in a group of
    /// four waves: taking the skip wave-wide would leave the barrier to the waves with a lane
    /// in the region, and the group would wait for the others forever. Not widened: each
    /// lane's own descriptor, non-uniform, and still a translation.
    #[test]
    fn a_join_after_a_skip_holding_a_group_barrier_in_several_waves_falls_back_to_non_uniform() {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(3)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.extend([S_BARRIER, s_or_exec(20)]);
        for host_wave32 in [true, false] {
            let (handles, widened) = translated(&body, 128, false, host_wave32);
            assert_eq!(widened, 0, "wave32 host {host_wave32}: {handles:?}");
            assert!(all_non_uniform(&handles), "wave32 host {host_wave32}: {handles:?}");
        }
    }

    /// Exercise the real process-wide switch and the same program hash at emission and cache lookup.
    #[test]
    fn wide_joins_any_group() {
        use super::super::{WIDENED, WIDEN_PASSES, by_hash, shader::HEAP_HANDLES, translate_structured};
        const EXPECT: &str = "TEST_WIDE_JOINS_EXPECT";
        const SWITCH: &str = "XIAOHU_WIDE_JOINS_ANY_GROUP";
        let Ok(expected) = std::env::var(EXPECT) else {
            for value in [None, Some("0"), Some("all"), Some("1")] {
                let mut cmd = std::process::Command::new(std::env::current_exe().expect("test binary"));
                cmd.args(["--exact", "emit::buffer_tests::gpu::wide_joins_any_group"])
                    .env(EXPECT, if value == Some("1") { "on" } else { "off" })
                    .env_remove(SWITCH);
                if let Some(value) = value {
                    cmd.env(SWITCH, value);
                }
                let out = cmd.output().expect("run the isolated switch test");
                let stdout = String::from_utf8_lossy(&out.stdout);
                assert!(
                    out.status.success() && stdout.contains("test result: ok. 1 passed;"),
                    "{SWITCH}={value:?}: {stdout}{}", String::from_utf8_lossy(&out.stderr)
                );
            }
            return;
        };

        let enabled = expected == "on";
        let check = |hash, body: &[u32], wave64, host_wave32, wide: bool| {
            let native = cs_native(body, false, test_cs_io([128, 1, 1]), wave64, None, 0);
            let p = ir::build(&native.code, wave64, native.vgprs).expect("build join");
            lower::TEST_HOST_WAVE32.set(Some(host_wave32));
            WIDENED.set(0);
            WIDEN_PASSES.set(0);
            let prev_hash = by_hash::TEST_HASH.replace(Some(hash));
            let shader = translate_structured(&no_container(), &native, &p).expect("translate join");
            by_hash::TEST_HASH.set(prev_hash);
            let handles = HEAP_HANDLES.take();
            let case = format!("{hash:016x}, wave64 {wave64}, host_wave32 {host_wave32}");
            assert_eq!(WIDENED.get(), usize::from(wide), "{case}: {handles:?}");
            assert!(!handles.is_empty(), "{case}: no handle");
            assert!(if wide { all_uniform(&handles) } else { all_non_uniform(&handles) }, "{case}: {handles:?}");
            validate_dxil(&shader.dxil, &case);
        };
        const SKY: u64 = 0x5451_38fd_b1d9_4e1b;
        for hash in [SKY, 0x8cb2_7ccf_2d50_c606, 0xc309_eb1b_2234_e63c, SKY ^ 1] {
            let wide = enabled && hash != (SKY ^ 1);
            check(hash, &per_lane_skip(), false, true, wide);
            check(hash, &per_lane_skip(), false, false, wide);
            check(hash, &per_lane_skip64(), true, false, wide);
            let key = if wide { *blake3::hash(&40u64.to_le_bytes()).as_bytes() } else { by_hash::NO_RULES };
            let plain = cs_native(&per_lane_skip(), false, test_cs_io([128, 1, 1]), false, None, 0);
            assert_eq!(
                by_hash::rules_digest(hash, Some(&plain), by_hash::Rules::default(), true, None),
                key,
                "{hash:016x}"
            );
        }
        check(SKY, &per_lane_skip64(), true, true, false);
        assert_eq!(WIDEN_PASSES.get(), 0, "split wave64 must not request widening");
        // Keep the skip out of the entry block: reconverge_entry_barrier would move
        // the barrier out of the skipped region before the widening check.
        for barrier in [false, true] {
            let mut guarded = vec![
                sopc(6, 0, 128), sopp(4, 1), vop1(1, 2, 128),
                v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(2 + u32::from(barrier)),
            ];
            guarded.extend(s_load_dwordx4(8, 4));
            if barrier {
                guarded.push(S_BARRIER);
            }
            guarded.push(s_or_exec(20));
            check(SKY, &guarded, false, true, enabled && !barrier);
            assert_eq!(WIDEN_PASSES.get() > 0, enabled, "barrier {barrier}: retry attempted");
        }
        lower::with_split_joins(|| check(SKY, &per_lane_skip(), false, true, false));

        // An indirect exit itself cannot be emitted. Check the join's request before the
        // terminator fails, with the same direct exit as a positive control.
        let _hash = by_hash::enter_hash(SKY);
        let native = cs_native(&per_lane_skip(), false, test_cs_io([128, 1, 1]), false, None, 0);
        let p = ir::build(&native.code, false, native.vgprs).expect("build join");
        let mut st = structure::structure(&p).expect("structure join");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("track descriptor");
        let io = io::raise(&p, &native).expect("raise IO");
        for indirect in [false, true] {
            if indirect {
                *st.exits.last_mut().expect("exit after store") = structure::LaneExit::Indirect;
            }
            lower::take_needs();
            let result = lower::lower(&lower::Parts {
                native: &native, p: &p, st: &st, io: &io, res: &res,
                inputs: Vec::new(), outputs: Vec::new(), prims: Vec::new(), mesh_stride: 0,
            });
            assert_eq!(!lower::take_needs().is_empty(), !indirect && enabled);
            if indirect {
                assert!(matches!(result, Err(ShaderError::Unsupported { what: "an indirect jump", .. })));
            }
        }
    }

    /// A panic inside [`lower::with_split_joins`] (caught, as a compile worker does) leaves the
    /// setting it found: the next program on the thread is widened again, and inside an outer
    /// `with_split_joins` it stays per-lane.
    #[test]
    fn a_panic_inside_with_split_joins_restores_the_setting_before() {
        let caught = std::panic::catch_unwind(|| lower::with_split_joins(|| panic!("a lowering that panics")));
        assert!(caught.is_err());
        let (handles, widened) = handles_of(&per_lane_skip());
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
        lower::with_split_joins(|| {
            let caught = std::panic::catch_unwind(|| lower::with_split_joins(|| panic!("a lowering that panics")));
            assert!(caught.is_err());
            let (handles, widened) = handles_of(&per_lane_skip());
            assert_eq!(widened, 0, "{handles:?}");
            assert!(all_non_uniform(&handles), "{handles:?}");
        });
    }

    /// A loop each lane leaves on its own. It reads a dword of group memory and adds to another
    /// one, like the slot ring of CS_Emit_Dynamic_Model_Skinned (ae0deeafe219c15c) at
    /// 0x1c00-0x1c5c. The first round skips the loop's head, and a lane leaves when the dword it
    /// read is below the one its add found.
    fn slot_ring_loop() -> Vec<u32> {
        let mut body = vec![
            vop1(0x001, 5, 128), // v_mov_b32 v5, 0
            0xBE8E_047E,         // s_mov_b64 s[14:15], exec
            0xBE8C_047E,         // s_mov_b64 s[12:13], exec
            0xBF82_0001,         // s_branch past the head
            0x87FE_0C00,         // head: s_and_b64 exec, s[0:1], s[12:13]
        ];
        body.extend([0xD8D8_0014, 0x0600_0005]); // ds_read_b32 v6, v5 offset:20
        body.extend([0xD880_0040, 0x0700_0005]); // ds_add_rtn_u32 v7, v5, v0 offset:64
        let below = 0x7C00_0000 | 0xC1 << 17 | 7 << 9 | vgpr(6) as u32;
        body.extend([
            0xBF8C_C07F,             // s_waitcnt lgkmcnt(0)
            below,                   // v_cmp_lt_u32 vcc, v6, v7
            s_and_saveexec_vcc64(0), // s_and_saveexec_b64 s[0:1], vcc
            0x8A8C_7E0C,             // s_andn2_b64 s[12:13], s[12:13], exec
            0xBF85_FFF6,             // s_cbranch_scc1 head
            0xBEFE_040E,             // s_mov_b64 exec, s[14:15]
        ]);
        body
    }

    /// [`slot_ring_loop`] in a group of 64 lanes with 68 bytes of group memory. With `emitted`,
    /// `emit` builds it and tries its forms. Without, it is lowered once.
    fn slot_ring(emitted: bool) -> HostShader {
        let body = slot_ring_loop();
        build_cs_full(
            &body,
            false,
            test_cs_io([64, 1, 1]),
            true,
            emitted,
            None,
            68,
            |_| {},
        )
    }

    /// [`slot_ring_loop`] in a group of one console wave on a host of 32-lane waves. Lowered once
    /// as two host waves, the loop keeps a barrier for each access inside it. `emit` takes the
    /// program as lane pairs instead, so the group is one host wave and makes no LDS meeting.
    #[test]
    fn group_memory_in_a_loop_each_lane_leaves_on_its_own_takes_lane_pairs() {
        let was = lower::TEST_HOST_WAVE32.replace(Some(true));
        lower::take_loop_barriers();
        let split = slot_ring(false);
        let kept = lower::take_loop_barriers();
        let paired = slot_ring(true);
        lower::TEST_HOST_WAVE32.set(was);
        let meetings = split.lds_meetings;
        assert!(kept, "split meetings {meetings:?}");
        assert!(meetings[0] > 0, "split meetings {meetings:?}");
        assert_eq!(paired.lds_meetings, [0, 0]);
    }

    /// Through `emit` on a host of 32-lane waves, lane pairs are taken only for the shape above:
    /// a group of one console wave whose group memory accesses are in no loop each lane leaves
    /// on its own keeps the form of two host waves, which meet at its group memory accesses.
    #[test]
    fn group_memory_outside_such_a_loop_keeps_two_host_waves() {
        let straight = [
            0xD765_0005,
            126 | 128 << 9, // v_mbcnt_lo_u32_b32 v5, exec_lo, 0
            0xD766_0005,
            127 | 261 << 9, // v_mbcnt_hi_u32_b32 v5, exec_hi, v5
            0x340C_0A82,    // v_lshlrev_b32 v6, 2, v5
            0xD834_0000,
            0x0000_0506, // ds_write_b32 v6, v5
            0xD8D8_0000,
            0x0900_0006, // ds_read_b32 v9, v6
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
        ];
        let was = lower::TEST_HOST_WAVE32.replace(Some(true));
        let shader = build_cs_full(
            &straight,
            false,
            test_cs_io([64, 1, 1]),
            true,
            true,
            None,
            256,
            |_| {},
        );
        lower::TEST_HOST_WAVE32.set(was);
        assert!(
            shader.lds_meetings[0] > 0,
            "meetings {:?}",
            shader.lds_meetings
        );
    }

    /// A loop each lane leaves on its own whose test counts the lanes still going around below
    /// each lane (`v_mbcnt` of `exec`). The lowest of them leaves each round, so console lanes
    /// 0..31 are gone after 32 rounds and lanes 32..63 go around 32 more.
    fn rank_loop() -> Vec<u32> {
        let mut body = vec![
            0xBE8E_047E, // s_mov_b64 s[14:15], exec
            0xBE8C_047E, // s_mov_b64 s[12:13], exec
            0xBF82_0001, // s_branch past the head
            0x87FE_0C00, // head: s_and_b64 exec, s[0:1], s[12:13]
        ];
        body.extend([0xD765_0008, 126 | 128 << 9]); // v_mbcnt_lo_u32_b32 v8, exec_lo, 0
        body.extend([0xD766_0008, 127 | 264 << 9]); // v_mbcnt_hi_u32_b32 v8, exec_hi, v8
        let first = 0x7C00_0000 | 0xC2 << 17 | 8 << 9 | 128;
        body.extend([
            first,                   // v_cmp_eq_u32 vcc, 0, v8
            s_and_saveexec_vcc64(0), // s_and_saveexec_b64 s[0:1], vcc
            0x8A8C_7E0C,             // s_andn2_b64 s[12:13], s[12:13], exec
            0xBF85_FFF7,             // s_cbranch_scc1 head
            0xBEFE_040E,             // s_mov_b64 exec, s[14:15]
        ]);
        body
    }

    /// [`rank_loop`] in a group of one console wave on a host of 32-lane waves. Lowered once as
    /// two host waves, the halves exchange their lane masks in the loop's test behind a group
    /// barrier. `emit` takes the program as lane pairs instead.
    #[test]
    fn a_lane_count_in_a_loop_each_lane_leaves_on_its_own_takes_lane_pairs() {
        let body = rank_loop();
        let threads = [64, 1, 1];
        let was = lower::TEST_HOST_WAVE32.replace(Some(true));
        lower::take_loop_barriers();
        build_cs_full(
            &body,
            false,
            test_cs_io(threads),
            true,
            false,
            None,
            0,
            |l| assert_eq!(l.wave_size, Some(32)),
        );
        let kept = lower::take_loop_barriers();
        let emitted = build_cs_full(
            &body,
            false,
            test_cs_io(threads),
            true,
            true,
            None,
            0,
            |_| {},
        );
        lower::TEST_HOST_WAVE32.set(was);
        let native = cs_native(&body, false, test_cs_io(threads), true, None, 0);
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let (paired, wave, _) =
            super::super::lane_pairs(&no_container(), &native, &p, None, None).expect("lane pairs");
        assert!(kept);
        assert_eq!(wave, Some(32));
        assert_eq!(emitted.dxil, paired.dxil);
    }

    /// [`rank_loop`] as above, with its lane pairs refused. The form `emit` chose runs the
    /// console wave as two host waves that meet in the loop's test, which can hang the GPU, so
    /// the program is refused, and the error names the program and both causes. Each refusal
    /// is given as the lowering returns it: the one `pair_lanes` gives a write to memory other
    /// than the group's (`OTHER_MEMORY` in `bitcode/pairs.rs`), and resource tracking's of a
    /// per-lane descriptor written where some lanes may keep the old one. The controls: the
    /// same form with the pairing that succeeds gives the paired form, a paired form of 64-lane
    /// waves is refused too, and without a pairing (no loop barriers kept) the chosen form is
    /// kept. On a 64-lane host's retry with the forms for 32 lanes, a pairing that succeeds
    /// gives the paired form, and one that is refused, or asks for 64-lane waves, gives the
    /// chosen form. The test gives the forms to [`super::super::paired_or_refused`] rather than
    /// building programs `emit` refuses for each reason.
    #[test]
    fn a_loop_barrier_form_whose_lane_pairs_are_refused_is_refused() {
        const OTHER_MEMORY: &str = "lane pairs: a write to memory other than the thread group's";
        const PER_LANE_DESCRIPTOR: &str =
            "a per-lane descriptor written where some lanes may keep the old one";
        let body = rank_loop();
        let threads = [64, 1, 1];
        let was = lower::TEST_HOST_WAVE32.replace(Some(true));
        lower::take_loop_barriers();
        let split = build_cs_full(
            &body,
            false,
            test_cs_io(threads),
            true,
            false,
            None,
            0,
            |_| {},
        );
        let kept = lower::take_loop_barriers();
        lower::TEST_HOST_WAVE32.set(was);
        assert!(kept, "the split form keeps a group barrier in the loop");
        let native = cs_native(&body, false, test_cs_io(threads), true, None, 0);
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let paired = super::super::lane_pairs(&no_container(), &native, &p, None, None)
            .map(|(shader, wave, _)| (shader, wave));
        let hash = 0x0123_4567_89ab_cdef;
        let refusal = ShaderError::Unsupported {
            offset: 0,
            what: OTHER_MEMORY,
        };

        let descriptor = ShaderError::Unsupported {
            offset: 0,
            what: PER_LANE_DESCRIPTOR,
        };
        let split_chosen = (split.clone(), Some(32));
        for (refusal, reason) in [(refusal, OTHER_MEMORY), (descriptor, PER_LANE_DESCRIPTOR)] {
            let got = super::super::paired_or_refused(
                Ok(split_chosen.clone()),
                Some(Err(refusal)),
                hash,
                true,
            );
            let Err(ShaderError::Unsupported { what, .. }) = &got else {
                panic!(
                    "{reason}: expected a refusal, got {:?}",
                    got.map(|(s, _)| (s.dxil.len(), s.lds_meetings))
                );
            };
            for cause in [
                "0123456789abcdef",
                "a loop each lane leaves on its own",
                "32-lane",
                reason,
            ] {
                assert!(what.contains(cause), "{cause:?} not in {what:?}");
            }
        }

        let (pairs, wave) = paired.expect("lane pairs");
        assert_eq!(wave, Some(32));
        let paired = Some(Ok((pairs.clone(), wave)));
        let got = super::super::paired_or_refused(Ok(split_chosen.clone()), paired, hash, true);
        assert_eq!(got.map(|(s, _)| s.dxil), Ok(pairs.dxil.clone()));
        let wide = Some(Ok((pairs.clone(), Some(64))));
        let got = super::super::paired_or_refused(Ok(split_chosen.clone()), wide, hash, true);
        assert!(
            matches!(&got, Err(ShaderError::Unsupported { what, .. }) if what.contains("64-lane waves")),
            "a paired form of 64-lane waves: {:?}",
            got.map(|(s, _)| s.dxil.len())
        );
        let kept_form = super::super::paired_or_refused(Ok(split_chosen.clone()), None, hash, true);
        assert_eq!(kept_form, Ok(split_chosen.clone()));

        // A 64-lane host's retry with the forms for 32 lanes keeps a pairing that succeeded, and
        // falls back to the chosen form where the pairing is refused or asks for 64-lane waves;
        // the 32-lane host's refusals above are its own.
        let retry = |paired| {
            super::super::paired_or_refused(Ok(split_chosen.clone()), Some(paired), hash, false)
        };
        let refused = ShaderError::Unsupported {
            offset: 0,
            what: OTHER_MEMORY,
        };
        assert_eq!(
            retry(Ok((pairs.clone(), Some(32)))).map(|(s, _)| s.dxil),
            Ok(pairs.dxil.clone()),
            "a successful pairing gives the paired form"
        );
        assert_eq!(retry(Err(refused)), Ok(split_chosen.clone()), "a refused pairing");
        let wide = (split.clone(), Some(64));
        assert_eq!(
            retry(Ok(wide)),
            Ok(split_chosen.clone()),
            "a pairing of 64-lane waves"
        );
    }

    /// [`rank_loop`] with the program's own `s_barrier` at the top of the loop's head, a block of
    /// the loop other than its test. Lowered as two host waves, the barrier waits there while
    /// lanes 32..63 go around 32 rounds after lanes 0..31 have left; `emit` takes the program as
    /// lane pairs instead.
    #[test]
    fn a_barrier_in_a_loop_each_lane_leaves_on_its_own_takes_lane_pairs() {
        let mut body = vec![
            0xBE8E_047E, // s_mov_b64 s[14:15], exec
            0xBE8C_047E, // s_mov_b64 s[12:13], exec
            0xBF82_0001, // s_branch past the head
            0x87FE_0C00, // head: s_and_b64 exec, s[0:1], s[12:13]
            0xBF8A_0000, // s_barrier
            0xBF82_0000, // s_branch to the next instruction (the barrier keeps a block of its own)
        ];
        body.extend([0xD765_0008, 126 | 128 << 9]); // v_mbcnt_lo_u32_b32 v8, exec_lo, 0
        body.extend([0xD766_0008, 127 | 264 << 9]); // v_mbcnt_hi_u32_b32 v8, exec_hi, v8
        let first = 0x7C00_0000 | 0xC2 << 17 | 8 << 9 | 128;
        body.extend([
            first,                   // v_cmp_eq_u32 vcc, 0, v8
            s_and_saveexec_vcc64(0), // s_and_saveexec_b64 s[0:1], vcc
            0x8A8C_7E0C,             // s_andn2_b64 s[12:13], s[12:13], exec
            0xBF85_FFF5,             // s_cbranch_scc1 head
            0xBEFE_040E,             // s_mov_b64 exec, s[14:15]
        ]);
        let threads = [64, 1, 1];
        let was = lower::TEST_HOST_WAVE32.replace(Some(true));
        let emitted = build_cs_full(
            &body,
            false,
            test_cs_io(threads),
            true,
            true,
            None,
            0,
            |_| {},
        );
        lower::TEST_HOST_WAVE32.set(was);
        let native = cs_native(&body, false, test_cs_io(threads), true, None, 0);
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let (paired, wave, _) =
            super::super::lane_pairs(&no_container(), &native, &p, None, None).expect("lane pairs");
        assert_eq!(wave, Some(32));
        assert_eq!(emitted.dxil, paired.dxil);
    }

    fn counter_forms_for(body: &[u32], threads: [u32; 3], wave32: bool) -> (HostShader, HostShader) {
        let build = |emitted| {
            let mut compute = test_cs_io(threads);
            if threads[1] > 1 {
                compute.rsrc2 |= 1 << 11;
            }
            let mut native = cs_native(body, false, compute, true, None, 16);
            if threads[1] > 1 {
                let clobber_v1 = vop1(0x001, 1, sgpr(0)).to_le_bytes();
                assert_eq!(&native.code[12..16], &clobber_v1);
                native.code.drain(12..16);
            }
            let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
            let st = structure::structure(&p).expect("structure");
            let res = resource::track(&p, &native.layout, native.stage, Some(&st))
                .expect("resource::track");
            let io = io::raise(&p, &native).expect("io::raise");
            if emitted {
                let shader =
                    super::super::emit(&no_container(), &native, &p, &st, &io, &res).expect("emit");
                if let Ok(mut v) =
                    validator::Validator::load(validator::Validator::default_path().as_deref())
                {
                    let mut copy = shader.dxil.clone();
                    v.validate(&mut copy).expect("DXIL validation failed");
                }
                return shader;
            }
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
            .expect("lower");
            let shader = HostShader {
                stage: HwStage::Cs,
                dxil: l.dxil,
                user_data: l.user_data,
                static_samplers: Vec::new(),
                samplers: l.samplers,
                root_cbvs: l.root_cbvs,
                root_srvs: l.root_srvs,
                root_uavs: l.root_uavs,
                packed_shifts: l.packed_shifts,
                promoted_cbvs: l.promoted_cbvs,
                promoted_srvs: l.promoted_srvs,
                root_indexed_views: res.root_indexed_views.clone(),
                half_views: l.half_views,
                half_accesses: l.half_accesses,
                lds_meetings: l.lds_meetings,
                constant_reads: l.constant_reads,
                slot_views: l.slot_views,
            };
            if let Ok(mut v) =
                validator::Validator::load(validator::Validator::default_path().as_deref())
            {
                let mut copy = shader.dxil.clone();
                v.validate(&mut copy).expect("DXIL validation failed");
            }
            shader
        };
        let was = lower::TEST_HOST_WAVE32.replace(Some(wave32));
        let forms = (build(false), build(true));
        lower::TEST_HOST_WAVE32.set(was);
        forms
    }

    fn counter_forms(body: &[u32], wave32: bool) -> (HostShader, HostShader) {
        counter_forms_for(body, [64, 1, 1], wave32)
    }

    #[test]
    fn multiple_returning_lds_counter_atomics_take_lane_pairs() {
        let body = &[
            0x7E0A_0280, // v_mov_b32 v5, 0
            0x4A0C_0181, // v_add_nc_u32 v6, 1, v0
            0xD880_0008,
            0x0700_0005, // ds_add_rtn_u32 v7, v5, v0 offset:8
            0xD880_000C,
            0x0800_0605, // ds_add_rtn_u32 v8, v5, v6 offset:12
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            0x4A00_1107, // v_add_nc_u32 v0, v7, v8
        ];
        let (split, emitted) = counter_forms(body, true);
        let (wide, wide_emitted) = counter_forms(body, false);
        assert_eq!(wide.dxil, wide_emitted.dxil);
        assert_ne!(split.dxil, emitted.dxil);
        let native = cs_native(body, false, test_cs_io([64, 1, 1]), true, None, 16);
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("IR");
        let (paired, wave, _) =
            super::super::lane_pairs(&no_container(), &native, &p, None, None).expect("lane pairs");
        assert_eq!(wave, Some(32));
        assert_eq!(emitted.dxil, paired.dxil);
    }

    #[test]
    fn lane_private_returning_lds_atomics_with_float_min_keep_split_form() {
        let body = &[
            0x340E_0082, // v_lshlrev_b32 v7, 2, v0 (4 * tid.x)
            0x7E0A_0280, // v_mov_b32 v5, 0 (unrelated intervening instruction)
            0xD880_0000,
            0x0800_0007, // ds_add_rtn_u32 v8, v7, v0
            0x7E0A_0280, // v_mov_b32 v5, 0
            0xD880_0000,
            0x0900_0607, // ds_add_rtn_u32 v9, v7, v6
            0xD848_0000,
            0x0000_0507, // ds_min_f32 v7, v5 (emits CAS loop refused by lane_pairs)
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            0x4A00_1308, // v_add_nc_u32 v0, v8, v9
        ];
        let (split, emitted) = counter_forms(body, true);
        assert_eq!(emitted.dxil, split.dxil);
    }

    #[test]
    fn shared_same_address_returning_lds_atomics_still_take_lane_pairs() {
        let body = &[
            0x7E0A_0280, // v_mov_b32 v5, 0 (shared counter address)
            0xD880_0008,
            0x0700_0005, // ds_add_rtn_u32 v7, v5, v0 offset:8
            0xD880_0008,
            0x0800_0605, // ds_add_rtn_u32 v8, v5, v6 offset:8
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            0x4A00_1107, // v_add_nc_u32 v0, v7, v8
        ];
        let (split, emitted) = counter_forms(body, true);
        assert_ne!(emitted.dxil, split.dxil);
    }

    #[test]
    fn shared_distinct_high_byte_offset_lds_atomics_still_take_lane_pairs() {
        let body = &[
            0x7E0A_0280, // v_mov_b32 v5, 0 (shared base)
            0xD880_0000,
            0x0700_0005, // ds_add_rtn_u32 v7, v5, v0 offset:0
            0xD880_0100,
            0x0800_0605, // ds_add_rtn_u32 v8, v5, v6 offset:256
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            0x4A00_1107, // v_add_nc_u32 v0, v7, v8
        ];
        let (split, emitted) = counter_forms(body, true);
        assert_ne!(emitted.dxil, split.dxil);
    }

    #[test]
    fn same_address_after_a_register_redefinition_still_takes_lane_pairs() {
        let body = &[
            0x7E0A_0200, // v_mov_b32 v5, v0 (lane-private address)
            0xD880_0008,
            0x0700_0005, // ds_add_rtn_u32 v7, v5, v0 offset:8
            0x7E0A_0201, // v_mov_b32 v5, v1
            0xD880_0008,
            0x0800_0605, // ds_add_rtn_u32 v8, v5, v6 offset:8
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            0x4A00_1107, // v_add_nc_u32 v0, v7, v8
        ];
        let (split, emitted) = counter_forms(body, true);
        assert_ne!(emitted.dxil, split.dxil);
    }

    #[test]
    fn single_returning_lds_counter_atomic_keeps_two_host_waves() {
        let body = &[
            0x7E0A_0280, // v_mov_b32 v5, 0
            0xD880_0008,
            0x0700_0005, // ds_add_rtn_u32 v7, v5, v0 offset:8
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            0x7E00_0307, // v_mov_b32 v0, v7
        ];
        let (split, emitted) = counter_forms(body, true);
        assert_eq!(emitted.dxil, split.dxil);
    }

    #[test]
    fn shared_row_strided_counters_in_32x2x1_and_32x1x2_take_lane_pairs() {
        let body = &[
            0x340E_0082, // v_lshlrev_b32 v7, 2, v0 (4 * tid.x; repeats across rows)
            0xD880_0000,
            0x0800_0007, // ds_add_rtn_u32 v8, v7, v0
            0xD880_0080,
            0x0900_0607, // ds_add_rtn_u32 v9, v7, v6 offset:128
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            0x4A00_1308, // v_add_nc_u32 v0, v8, v9
        ];
        for threads in [[32, 2, 1], [32, 1, 2]] {
            let (split, emitted) = counter_forms_for(body, threads, true);
            assert_ne!(emitted.dxil, split.dxil, "threads={threads:?} must pair shared 4*x counters");
        }
    }

    #[test]
    fn private_y_strided_counters_in_1x64x1_keep_split_form() {
        let body = &[
            0x340E_0282, // v_lshlrev_b32 v7, 2, v1 (4 * tid.y)
            0x7E0A_0280, // v_mov_b32 v5, 0
            0xD880_0000,
            0x0800_0007, // ds_add_rtn_u32 v8, v7, v0
            0xD880_0000,
            0x0900_0607, // ds_add_rtn_u32 v9, v7, v6
            0xD848_0000,
            0x0000_0507, // ds_min_f32 v7, v5 (emits CAS loop refused by lane_pairs)
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            0x4A00_1308, // v_add_nc_u32 v0, v8, v9
        ];
        let (split, emitted) = counter_forms_for(body, [1, 64, 1], true);
        assert_eq!(emitted.dxil, split.dxil);
    }

    #[test]
    fn private_flattened_32x2x1_counters_keep_split_form() {
        let body = &[
            0x340A_0285, // v_lshlrev_b32 v5, 5, v1 (32 * tid.y)
            0x4A0A_0B00, // v_add_nc_u32 v5, v0, v5 (x + 32 * y)
            0x340E_0A82, // v_lshlrev_b32 v7, 2, v5 (4 * (x + 32 * y))
            0x7E0A_0280, // v_mov_b32 v5, 0
            0xD880_0000,
            0x0800_0007, // ds_add_rtn_u32 v8, v7, v0
            0xD880_0000,
            0x0900_0607, // ds_add_rtn_u32 v9, v7, v6
            0xD848_0000,
            0x0000_0507, // ds_min_f32 v7, v5 (emits CAS loop refused by lane_pairs)
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            0x4A00_1308, // v_add_nc_u32 v0, v8, v9
        ];
        let (split, emitted) = counter_forms_for(body, [32, 2, 1], true);
        assert_eq!(emitted.dxil, split.dxil);
    }

    #[test]
    fn private_flattened_32x2x1_v_add_lshl_counters_keep_split_form_and_shared_refuses() {
        // v_add_lshl_u32 v7, v0, v11, 2 with v11 = 32 * tid.y -> 4 * (x + 32 * y).
        let private_body = &[
            0x3416_0285, // v_lshlrev_b32 v11, 5, v1 (32 * tid.y)
            0xD747_0007,
            (256u32) | (267u32 << 9) | (130u32 << 18), // v_add_lshl_u32 v7, v0, v11, 2
            0x7E0A_0280, // v_mov_b32 v5, 0
            0xD880_0000,
            0x0800_0007, // ds_add_rtn_u32 v8, v7, v0
            0xD880_0000,
            0x0900_0607, // ds_add_rtn_u32 v9, v7, v6
            0xD848_0000,
            0x0000_0507, // ds_min_f32 v7, v5 (CAS loop refused by lane_pairs)
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            0x4A00_1308, // v_add_nc_u32 v0, v8, v9
        ];
        let (split, emitted) = counter_forms_for(private_body, [32, 2, 1], true);
        assert_eq!(emitted.dxil, split.dxil);

        // Shared flat index (4 * (x + x) = 8 * x, collides across y=0/1) must still pair and refuse ds_min_f32.
        let shared_body = &[
            0xD747_0007,
            (256u32) | (256u32 << 9) | (130u32 << 18), // v_add_lshl_u32 v7, v0, v0, 2
            0x7E0A_0280, // v_mov_b32 v5, 0
            0xD880_0000,
            0x0800_0007, // ds_add_rtn_u32 v8, v7, v0
            0xD880_0000,
            0x0900_0607, // ds_add_rtn_u32 v9, v7, v6
            0xD848_0000,
            0x0000_0507, // ds_min_f32 v7, v5
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            0x4A00_1308, // v_add_nc_u32 v0, v8, v9
        ];
        let native = cs_native(shared_body, false, test_cs_io([32, 2, 1]), true, None, 16);
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st))
            .expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        let was = lower::TEST_HOST_WAVE32.replace(Some(true));
        let shared_res = super::super::emit(&no_container(), &native, &p, &st, &io, &res);
        lower::TEST_HOST_WAVE32.set(was);
        assert!(matches!(shared_res, Err(ShaderError::Unsupported { .. })));
    }

    #[test]
    fn exec_masked_lds_address_and_move_take_lane_pairs() {
        let v_cmp_lt_u32_vcc_v1_v10 = 0x7C00_0000 | (0xC1 << 17) | (10 << 9) | 257;
        let s_and_saveexec_s20_vcc = 0xBE80_0000 | (20 << 16) | (0x24 << 8) | 106;
        let s_mov_exec_s20 = 0xBEFE_0414;

        // Masked v_lshlrev_b32 v7, 2, v1 under y < 32.
        let masked_shift = &[
            0x7E0E_0280, // v_mov_b32 v7, 0
            0x7E14_02A0, // v_mov_b32 v10, 32
            v_cmp_lt_u32_vcc_v1_v10,
            s_and_saveexec_s20_vcc,
            0x340E_0282, // v_lshlrev_b32 v7, 2, v1 (guarded 4*y)
            s_mov_exec_s20,
            0xD880_0000,
            0x0800_0007, // ds_add_rtn_u32 v8, v7, v0
            0xD880_0100,
            0x0900_0607, // ds_add_rtn_u32 v9, v7, v6 offset:256
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            0x4A00_1308, // v_add_nc_u32 v0, v8, v9
        ];
        let (split, emitted) = counter_forms_for(masked_shift, [1, 64, 1], true);
        assert_ne!(emitted.dxil, split.dxil, "masked address write must pair");

        // Masked v_mov_b32 v7, v11 after computing v11 = 4*y unconditionally.
        let masked_move = &[
            0x7E0E_0280, // v_mov_b32 v7, 0
            0x3416_0282, // v_lshlrev_b32 v11, 2, v1 (4*y)
            0x7E14_02A0, // v_mov_b32 v10, 32
            v_cmp_lt_u32_vcc_v1_v10,
            s_and_saveexec_s20_vcc,
            0x7E0E_030B, // v_mov_b32 v7, v11 (guarded move)
            s_mov_exec_s20,
            0xD880_0000,
            0x0800_0007, // ds_add_rtn_u32 v8, v7, v0
            0xD880_0100,
            0x0900_0607, // ds_add_rtn_u32 v9, v7, v6 offset:256
            0xBF8C_C07F, // s_waitcnt lgkmcnt(0)
            0x4A00_1308, // v_add_nc_u32 v0, v8, v9
        ];
        let (split_mv, emitted_mv) = counter_forms_for(masked_move, [1, 64, 1], true);
        assert_ne!(emitted_mv.dxil, split_mv.dxil, "masked address move must pair");
    }

    /// Lane `n` of a console wave writes `n + v2` to its dword of group memory under a mask, and
    /// the next instruction, under the same mask, reads the dword of its peer: the lane that
    /// `peer` leaves in `v8`, from the lane's own number in `v5`. The mask holds the lanes below
    /// `v1`. `v1` and `v2` are the first two root constants. Then every lane leaves in `v0` the
    /// number of lanes that did not read their peer's number plus `v2`.
    fn peer_exchange(peer: &[u32]) -> Vec<u32> {
        let mut body = Vec::new();
        body.extend([0xD765_0005, 126 | 128 << 9]); // v_mbcnt_lo_u32_b32 v5, exec_lo, 0
        body.extend([0xD766_0005, 127 | 261 << 9]); // v_mbcnt_hi_u32_b32 v5, exec_hi, v5
        let in_mask = 0x7C00_0000 | 0xC1 << 17 | 1 << 9 | vgpr(5) as u32;
        let wrong = 0x7C00_0000 | 0xC5 << 17 | 10 << 9 | vgpr(9) as u32;
        body.extend([
            0x340C_0A82, // v_lshlrev_b32 v6, 2, v5
            0x4A0E_0B02, // v_add_nc_u32 v7, v2, v5
        ]);
        body.extend_from_slice(peer);
        body.extend([
            0x4A14_1102,              // v_add_nc_u32 v10, v2, v8
            0x3410_1082,              // v_lshlrev_b32 v8, 2, v8
            in_mask,                  // v_cmp_lt_u32 vcc, v5, v1
            s_and_saveexec_vcc64(12), // s_and_saveexec_b64 s[12:13], vcc
        ]);
        body.extend([0xD834_0000, 0x0000_0706]); // ds_write_b32 v6, v7
        body.extend([0xD8D8_0000, 0x0900_0008]); // ds_read_b32 v9, v8
        body.extend([
            0xBF8C_C07F,              // s_waitcnt lgkmcnt(0)
            0xBEFE_040C,              // s_mov_b64 exec, s[12:13]
            wrong,                    // v_cmp_ne_u32 vcc, v9, v10
            0xBE90_106A,              // s_bcnt1_i32_b64 s16, vcc
            vop1(0x001, 0, sgpr(16)), // v_mov_b32 v0, s16
        ]);
        body
    }

    /// Whether `host` runs waves of `lanes` lanes (between its `WaveLaneCountMin` and
    /// `WaveLaneCountMax`).
    fn takes_waves_of(host: &Host, lanes: u32) -> bool {
        let mut o = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        // SAFETY: a plain feature query with a valid out pointer.
        let asked = unsafe {
            host.device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS1,
                (&raw mut o).cast(),
                size_of_val(&o) as u32,
            )
        };
        asked.is_ok() && (o.WaveLaneCountMin..=o.WaveLaneCountMax).contains(&lanes)
    }

    /// [`peer_exchange`] with `peer` in a group of one console wave, as lane pairs, run with
    /// every lane in the mask on the devices that run waves of 32. A host thread holds console
    /// lanes `n` and `n + 32`, and the mask guards the write and the read each on its own, once
    /// per lane of the pair. Every write must land before any lane reads, and each lane that
    /// read too early counts. The second dispatch writes other values, so a read of what the
    /// first one left in group memory counts too.
    fn exchange_on_waves_of_32(peer: &[u32]) {
        let body = peer_exchange(peer);
        let native = cs_native(&body, false, test_cs_io([64, 1, 1]), true, None, 256);
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let (paired, wave, _) =
            super::super::lane_pairs(&no_container(), &native, &p, None, None).expect("lane pairs");
        assert_eq!(wave, Some(32));
        if let Ok(mut v) =
            validator::Validator::load(validator::Validator::default_path().as_deref())
        {
            let mut copy = paired.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        let _one = super::super::host::GPU_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // (a device that runs no waves of 32 cannot take the paired form: skipped)
        let open = |warp| {
            let host = device(warp)?;
            if takes_waves_of(&host, 32) {
                Ok(host)
            } else {
                Err("it runs no waves of 32".to_owned())
            }
        };
        run_on_capable_backends(open, |label, host| {
            let got = run(host, &paired, &[[64, 1000, 0, 0], [64, 2000, 0, 0]], None)?;
            assert_eq!(
                got,
                [0, 0],
                "{label}: lanes that did not read their peer's write"
            );
            Ok(())
        })
        .unwrap_or_else(|e| panic!("{e}"));
    }

    /// The peer is lane `n ^ 32`, in the other half of the wave. It runs on the same host thread
    /// as lane `n`, so the pair's two writes must both land before either of its reads.
    #[test]
    fn a_masked_group_memory_write_reaches_the_other_half_before_the_next_read() {
        exchange_on_waves_of_32(&[0x3A10_0AA0]); // v_xor_b32 v8, 32, v5
    }

    /// The peer is lane `(n + 1) & 63`, which always runs on another host thread. The paired form
    /// has no barrier between the write and the read, as the console has none in a group of one
    /// wave, so the other thread's write must reach group memory while the host wave runs as one.
    #[test]
    fn a_masked_group_memory_write_reaches_a_lane_on_another_host_thread_before_the_next_read() {
        exchange_on_waves_of_32(&[
            0x4A10_0A81, // v_add_nc_u32 v8, 1, v5
            0x3610_10BF, // v_and_b32 v8, 63, v8
        ]);
    }

    /// A console mesh program of one wave of 32 lanes with a raw buffer view in its table (user
    /// data 0, so `s8` after the 8 system SGPRs: [`HwStage::user_sgpr`]): `s[12:15]` holds the
    /// view's descriptor, the lane's number is in `v0`, then `body` runs and every lane stores
    /// `v0` through `s[12:15]`. It exports nothing. Translated as `emit` does, and validated
    /// where `dxil.dll` is. The heap handles it made.
    fn mesh_handles_of(body: &[u32]) -> Vec<(bool, bool)> {
        let mut words = vec![s_mov_b32(9, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(12, 8));
        // v_mbcnt_lo_u32_b32 v0, -1, 0
        words.extend([0xD765_0000, 193 | 128 << 9]);
        words.extend_from_slice(body);
        words.extend_from_slice(&buffer_store_dword(0, 12, 0));
        words.push(S_ENDPGM);
        let native = NativeProgram {
            stage: HwStage::Ms,
            wave64: false,
            vgprs: 8,
            layout: vec![RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 0,
                slot: 0,
            }],
            used: vec![UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 0,
                slot: 0,
            }],
            io: StageIo::Ms(crate::native::MeshIo {
                outputs: Vec::new(),
                clip_cntl: 0,
                threads: 32,
                max_vertices: 3,
                max_primitives: 1,
                topology: 2,
                lds_bytes: 0,
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
        super::super::shader::HEAP_HANDLES.with(|h| h.borrow_mut().clear());
        super::super::WIDENED.set(0);
        let shader = super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit");
        assert_eq!(shader.stage, HwStage::Ms);
        assert_eq!(super::super::WIDENED.get(), 0, "a mesh program is not widened");
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        let handles = super::super::shader::HEAP_HANDLES.with(|h| h.take());
        assert!(!handles.is_empty(), "no heap handle made");
        handles
    }

    /// [`per_lane_skip`] in a mesh program (the descriptor `s[12:15]`, loaded again in the
    /// region from the table at `s[8:9]`): only compute programs take a skip wave-wide, so each
    /// lane keeps its own descriptor (non-uniform) and the mesh program still translates.
    #[test]
    fn a_descriptor_joined_after_a_per_lane_skip_in_a_mesh_program_is_non_uniform() {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(2)];
        body.extend_from_slice(&s_load_dwordx4(12, 8));
        body.push(s_or_exec(20));
        let handles = mesh_handles_of(&body);
        assert!(all_non_uniform(&handles), "{handles:?}");
    }

    /// The control for [`a_descriptor_joined_after_a_per_lane_skip_in_a_mesh_program_is_non_uniform`]:
    /// the same mesh program without the skip makes a uniform handle.
    #[test]
    fn a_descriptor_loaded_once_in_a_mesh_program_is_uniform() {
        let handles = mesh_handles_of(&[]);
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// A wave64 program on a wave32 host, in a group of one console wave and of two: each
    /// console wave is two host waves, and such programs go through the forms of their own
    /// (`emit_forms`), so the skip is not taken wave-wide. Each lane keeps its own descriptor
    /// (non-uniform), nothing is asked of the retry, and the program is still translated.
    #[test]
    fn a_wave64_join_split_across_wave32_halves_falls_back_to_non_uniform() {
        for threads in [64, 128] {
            let (handles, widened) = translated(&per_lane_skip64(), threads, true, true);
            assert_eq!(widened, 0, "{threads} threads: {handles:?}");
            assert!(all_non_uniform(&handles), "{threads} threads: {handles:?}");
        }
    }

    /// [`per_lane_skip`] where the skip is not taken wave-wide (the form after the retry
    /// failed): each lane's own descriptor, a non-uniform handle, and still a translation.
    #[test]
    fn a_descriptor_joined_after_a_skip_left_per_lane_falls_back_to_non_uniform() {
        let (handles, widened) = lower::with_split_joins(|| handles_of(&per_lane_skip()));
        assert_eq!(widened, 0, "{handles:?}");
        assert!(all_non_uniform(&handles), "{handles:?}");
    }

    /// The same join after a branch on SCC of a scalar compare: the whole wave goes one way;
    /// uniform, nothing asked.
    #[test]
    fn a_descriptor_joined_after_a_scalar_branch_stays_uniform() {
        let mut body = vec![
            // s_cmp_eq_u32 s0, 0
            0xBF00_0000 | 0x06 << 16 | 128 << 8,
            // s_cbranch_scc0 over the load
            0xBF80_0000 | 4 << 16 | 2,
        ];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        let (handles, widened) = handles_of(&body);
        assert_eq!(widened, 0, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// [`per_lane_skip`] with another scalar the region writes (`s12`) read past the join: with
    /// the skip the wave's, every lane holds the wave's `s12` as on the console; uniform.
    #[test]
    fn a_descriptor_joined_beside_another_escaping_scalar_is_uniform_once_the_skip_is_the_waves() {
        let mut body = vec![s_mov_b32(12, 128), v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(3)];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.extend([s_mov_b32(12, 133), s_or_exec(20), vop1(0x001, 0, sgpr(12))]);
        let (handles, widened) = handles_of(&body);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// [`per_lane_skip`] taken by `s_cbranch_execnz` (the region runs only when no lane is left
    /// in the mask): wave-wide too, uniform.
    #[test]
    fn a_descriptor_joined_after_an_execnz_skip_is_uniform_once_the_skip_is_the_waves() {
        let mut body = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), 0xBF80_0000 | 9 << 16 | 2];
        body.extend_from_slice(&s_load_dwordx4(8, 4));
        body.push(s_or_exec(20));
        let (handles, widened) = handles_of(&body);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// VOP3 `op dst, src0, src1, src2`.
    const fn vop3(op: u16, vdst: u8, src0: u16, src1: u16, src2: u16) -> [u32; 2] {
        [
            0xD400_0000 | (op as u32 & 0x3FF) << 16 | vdst as u32,
            src0 as u32 & 0x1FF | (src1 as u32 & 0x1FF) << 9 | (src2 as u32 & 0x1FF) << 18,
        ]
    }

    /// A scalar `s_cbranch_scc0` on a uniform root constant, `v_readfirstlane_b32`, or
    /// `v_readlane_b32` with a uniform lane selector inside an outer per-lane skip resolves to
    /// one wave-wide descriptor at its join without widening the outer skip or marking the
    /// handle non-uniform (across one-wave compute, multi-wave compute, and mesh).
    #[test]
    fn a_scalar_branch_inside_an_outer_per_lane_skip_stays_uniform_without_widening() {
        let mut cs_body = Vec::new();
        cs_body.extend_from_slice(&s_load_dwordx4(12, 4));
        cs_body.extend([
            v_cmp_eq_v0(0),
            s_and_saveexec_vcc(20),
            s_cbranch_execz(6),
            // s_cmp_eq_u32 s0, 0; s_cbranch_scc0 +2
            0xBF00_0000 | 0x06 << 16 | 128 << 8,
            0xBF80_0000 | 4 << 16 | 2,
        ]);
        cs_body.extend_from_slice(&s_load_dwordx4(12, 4));
        cs_body.extend_from_slice(&buffer_store_dword(0, 12, 4));
        cs_body.push(s_or_exec(20));

        for threads in [32, 128] {
            let (handles, widened) = translated(&cs_body, threads, false, true);
            assert_eq!(widened, 0, "{threads} threads: {handles:?}");
            assert!(all_uniform(&handles), "{threads} threads: {handles:?}");
        }

        let mut ms_body = Vec::new();
        ms_body.extend_from_slice(&s_load_dwordx4(16, 8));
        ms_body.extend([
            v_cmp_eq_v0(0),
            s_and_saveexec_vcc(20),
            s_cbranch_execz(6),
            // s_cmp_eq_u32 s8, 0; s_cbranch_scc0 +2
            0xBF00_0000 | 0x06 << 16 | 128 << 8 | 8,
            0xBF80_0000 | 4 << 16 | 2,
        ]);
        ms_body.extend_from_slice(&s_load_dwordx4(16, 8));
        ms_body.extend_from_slice(&buffer_store_dword(0, 16, 4));
        ms_body.push(s_or_exec(20));
        let ms_handles = mesh_handles_of(&ms_body);
        assert!(all_uniform(&ms_handles), "{ms_handles:?}");

        // Also test a `v_readfirstlane_b32` scalar test with an unrelated inner per-lane skip
        // inside the taken arm before the descriptor join.
        let mut rf_body = Vec::new();
        rf_body.extend_from_slice(&s_load_dwordx4(12, 4));
        rf_body.extend([
            v_cmp_eq_v0(0),
            s_and_saveexec_vcc(20),
            s_cbranch_execz(12),
            // v_readfirstlane_b32 s16, v0; s_cmp_eq_u32 s16, 0; s_cbranch_scc0 +7
            0x7E00_0000 | 16 << 17 | 0x02 << 9 | u32::from(vgpr(0)),
            0xBF00_0000 | 0x06 << 16 | 128 << 8 | 16,
            0xBF80_0000 | 4 << 16 | 7,
            // inner unrelated per-lane skip that rejoins before the outer scalar join
            v_cmp_eq_v0(1),
            s_and_saveexec_vcc(21),
            s_cbranch_execz(1),
            vop1(0x001, 2, 129),
            s_or_exec(21),
        ]);
        rf_body.extend_from_slice(&s_load_dwordx4(12, 4));
        rf_body.extend_from_slice(&buffer_store_dword(0, 12, 4));
        rf_body.push(s_or_exec(20));
        for threads in [32, 128] {
            let (handles, widened) = translated(&rf_body, threads, false, true);
            assert_eq!(widened, 0, "readfirstlane {threads} threads: {handles:?}");
            assert!(all_uniform(&handles), "readfirstlane {threads} threads: {handles:?}");
        }

        // Also test `v_readlane_b32` with a constant (uniform) lane selector in compute.
        let mut rl_body = Vec::new();
        rl_body.extend_from_slice(&s_load_dwordx4(12, 4));
        rl_body.extend([
            v_cmp_eq_v0(0),
            s_and_saveexec_vcc(20),
            s_cbranch_execz(8),
        ]);
        // v_readlane_b32 s16, v0, 0
        rl_body.extend_from_slice(&vop3(0x360, 16, vgpr(0), 128, 0));
        rl_body.extend([
            // s_cmp_eq_u32 s16, 0; s_cbranch_scc0 +2
            0xBF00_0000 | 0x06 << 16 | 128 << 8 | 16,
            0xBF80_0000 | 4 << 16 | 2,
        ]);
        rl_body.extend_from_slice(&s_load_dwordx4(12, 4));
        rl_body.extend_from_slice(&buffer_store_dword(0, 12, 4));
        rl_body.push(s_or_exec(20));
        for threads in [32, 128] {
            let (handles, widened) = translated(&rl_body, threads, false, true);
            assert_eq!(widened, 0, "readlane {threads} threads: {handles:?}");
            assert!(all_uniform(&handles), "readlane {threads} threads: {handles:?}");
        }
    }

    /// Soundness guard: if an `s_cbranch_scc0` inside an outer per-lane skip tests an SGPR that
    /// escaped from an earlier per-lane skip (`s16`), lanes can disagree on SCC at that branch,
    /// so its descriptor join must NOT be treated as wave-uniform.
    #[test]
    fn a_branch_on_an_escaping_per_lane_scalar_is_not_mistaken_for_a_uniform_join() {
        let mut body = Vec::new();
        body.extend_from_slice(&s_load_dwordx4(12, 4));
        body.extend([
            s_mov_b32(16, 128),
            v_cmp_eq_v0(0),
            s_and_saveexec_vcc(20),
            s_cbranch_execz(1),
            s_mov_b32(16, 129),
            s_or_exec(20),
            v_cmp_eq_v0(1),
            s_and_saveexec_vcc(21),
            s_cbranch_execz(6),
            // s_cmp_eq_u32 s16, 0; s_cbranch_scc0 +2
            0xBF00_0000 | 0x06 << 16 | 128 << 8 | 16,
            0xBF80_0000 | 4 << 16 | 2,
        ]);
        body.extend_from_slice(&s_load_dwordx4(12, 4));
        body.extend_from_slice(&buffer_store_dword(0, 12, 4));
        body.push(s_or_exec(21));

        let (handles_1w, widened_1w) = translated(&body, 32, false, true);
        assert!(widened_1w >= 1, "expected widening on 1-wave CS: {handles_1w:?}");
        assert!(all_uniform(&handles_1w), "{handles_1w:?}");

        let (handles_4w, widened_4w) = translated(&body, 128, false, true);
        assert_eq!(widened_4w, 0, "{handles_4w:?}");
        assert!(
            handles_4w.iter().any(|&(_, nonuniform)| nonuniform),
            "expected non-uniform handle on multi-wave CS: {handles_4w:?}"
        );
    }

    /// Several independent per-lane descriptor joins in one compute shader gather all split-join
    /// predecessors in a single lowering scan and widen together in one `widen` iteration.
    #[test]
    fn multiple_sequential_per_lane_descriptor_joins_widen_in_a_single_pass() {
        let mut body = Vec::new();
        for k in 0..4u32 {
            body.extend([v_cmp_eq_v0(k), s_and_saveexec_vcc(20), s_cbranch_execz(2)]);
            body.extend_from_slice(&s_load_dwordx4(8, 4));
            body.push(s_or_exec(20));
            body.extend_from_slice(&buffer_store_dword(0, 8, (4 * (k + 1)) as u16));
        }
        super::super::WIDEN_PASSES.set(0);
        let (handles, widened) = handles_of(&body);
        assert_eq!(widened, 4, "{handles:?}");
        assert_eq!(super::super::WIDEN_PASSES.get(), 1, "expected 1 widened pass");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// A one-wave compute program that both joins a descriptor across a per-lane skip and needs
    /// `threading::constant_edges` to separate an unsupported SGPR on a mutually exclusive path
    /// widens cleanly on the threaded form without falling back to non-uniform handles.
    #[test]
    fn a_per_lane_descriptor_join_widens_cleanly_after_constant_edge_threading() {
        let mut body = per_lane_skip();
        body.extend([
            // v6 = 0; v7 = 0
            vop1(0x001, 6, 128),
            vop1(0x001, 7, 128),
            // s_cmp_eq_u32 s0, 0; s_cbranch_scc0 +2
            0xBF00_0000 | 0x06 << 16 | 128 << 8,
            0xBF80_0000 | 4 << 16 | 2,
            // taken arm: v6 = 1; v7 = s30 (unsupported hardware SGPR unless threaded away)
            vop1(0x001, 6, 129),
            vop1(0x001, 7, sgpr(30)),
            // join: if (v6 == 0) v0 = v7
            0x7C00_0000 | 0xC2 << 17 | 6 << 9 | 128,
            s_and_saveexec_vcc(22),
            s_cbranch_execz(1),
            vop1(0x001, 0, vgpr(7)),
            s_or_exec(22),
        ]);
        let (handles, widened) = handles_of(&body);
        assert_eq!(widened, 1, "{handles:?}");
        assert!(all_uniform(&handles), "{handles:?}");
    }

    /// Negative control (bug 1): lane-mask reads (`vcc_lo` ballot mask and `exec_lo`) must fail
    /// closed as non-uniform in `UniformJoins` rather than proving an inner scalar join uniform.
    #[test]
    fn a_lane_mask_read_branch_is_not_treated_as_a_uniform_join() {
        // Case A: ballot-popcount on `vcc_lo` inside an outer per-lane skip.
        let mut vcc_body = Vec::new();
        vcc_body.extend_from_slice(&s_load_dwordx4(12, 4));
        vcc_body.extend([
            v_cmp_eq_v0(0),
            s_and_saveexec_vcc(20),
            s_cbranch_execz(8),
            v_cmp_eq_v0(0),
            // s_bcnt1_i32_b32 s16, vcc_lo; s_cmp_eq_u32 s16, 0; s_cbranch_scc0 +2
            0xBE80_0000 | 16 << 16 | 0x0F << 8 | VCC_LO,
            0xBF00_0000 | 0x06 << 16 | 128 << 8 | 16,
            0xBF80_0000 | 4 << 16 | 2,
        ]);
        vcc_body.extend_from_slice(&s_load_dwordx4(12, 4));
        vcc_body.extend_from_slice(&buffer_store_dword(0, 12, 4));
        vcc_body.push(s_or_exec(20));

        // Case B: direct `exec_lo` popcount inside an outer per-lane skip.
        let mut exec_body = Vec::new();
        exec_body.extend_from_slice(&s_load_dwordx4(12, 4));
        exec_body.extend([
            v_cmp_eq_v0(0),
            s_and_saveexec_vcc(20),
            s_cbranch_execz(7),
            // s_bcnt1_i32_b32 s16, exec_lo; s_cmp_eq_u32 s16, 0; s_cbranch_scc0 +2
            0xBE80_0000 | 16 << 16 | 0x0F << 8 | EXEC_LO,
            0xBF00_0000 | 0x06 << 16 | 128 << 8 | 16,
            0xBF80_0000 | 4 << 16 | 2,
        ]);
        exec_body.extend_from_slice(&s_load_dwordx4(12, 4));
        exec_body.extend_from_slice(&buffer_store_dword(0, 12, 4));
        exec_body.push(s_or_exec(20));

        for (label, body) in [("vcc_lo", &vcc_body), ("exec_lo", &exec_body)] {
            let (handles_4w, widened_4w) = translated(body, 128, false, true);
            assert_eq!(widened_4w, 0, "{label} 128t: {handles_4w:?}");
            assert!(
                handles_4w.iter().any(|&(_, nonuniform)| nonuniform),
                "{label} 128t: lane-mask read must fail closed as non-uniform: {handles_4w:?}"
            );

            let (handles_1w, widened_1w) = translated(body, 32, false, true);
            assert!(
                widened_1w >= 1,
                "{label} 32t: lane-mask read must not bypass widening: {handles_1w:?}"
            );
        }
    }

    /// A minimal pixel shader (wave32) with root constants `s0..s3`, table UAV at `s4`,
    /// per-lane `v0` from `v_mbcnt_lo_u32_b32`, initial descriptor in `s[8:11]`, running `body`
    /// and exporting `mrt0`. Returns the heap handles emitted.
    fn pixel_handles_of(body: &[u32]) -> Vec<(bool, bool)> {
        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        // v_mbcnt_lo_u32_b32 v0, -1, 0 (per-lane value, not in `vgpr_uniform`)
        words.extend([0xD765_0000, 193 | 128 << 9]);
        words.extend_from_slice(body);
        words.extend_from_slice(&[0xF800_180F, 0x0000_0000, S_ENDPGM]);
        let native = NativeProgram {
            stage: HwStage::Ps,
            wave64: false,
            vgprs: 8,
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
            io: StageIo::Ps {
                inputs: Vec::new(),
                rsrc2: 0,
                input_addr: 0,
                db_shader_control: 0,
                patches: Vec::new(),
            },
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
        super::super::shader::HEAP_HANDLES.with(|h| h.borrow_mut().clear());
        super::super::WIDENED.set(0);
        let shader = super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit");
        assert_eq!(shader.stage, HwStage::Ps);
        assert_eq!(super::super::WIDENED.get(), 0, "a pixel program is not widened");
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        let handles = super::super::shader::HEAP_HANDLES.with(|h| h.take());
        assert!(!handles.is_empty(), "no heap handle made");
        handles
    }

    /// Negative controls (bug 2): in a pixel shader, BOTH `v_readfirstlane_b32` and
    /// `v_readlane_b32` on a per-lane VGPR (`v0`) must fail closed due to helper-lane divergence,
    /// and `v_readlane_b32` with a non-uniform lane selector must fail closed in compute too.
    #[test]
    fn pixel_shader_readfirstlane_and_readlane_on_per_lane_vgpr_are_not_uniform_joins() {
        // PS control: uniform root constant `s0` inside an outer per-lane skip stays uniform.
        let mut ps_uniform = Vec::new();
        ps_uniform.extend_from_slice(&s_load_dwordx4(12, 4));
        ps_uniform.extend([
            v_cmp_eq_v0(0),
            s_and_saveexec_vcc(20),
            s_cbranch_execz(6),
            0xBF00_0000 | 0x06 << 16 | 128 << 8,
            0xBF80_0000 | 4 << 16 | 2,
        ]);
        ps_uniform.extend_from_slice(&s_load_dwordx4(12, 4));
        ps_uniform.extend_from_slice(&buffer_store_dword(0, 12, 4));
        ps_uniform.push(s_or_exec(20));
        let ctrl = pixel_handles_of(&ps_uniform);
        assert!(all_uniform(&ctrl), "PS uniform root-constant control: {ctrl:?}");

        // PS negative control A: `v_readfirstlane_b32 s16, v0` on per-lane `v0`.
        let mut ps_rf = Vec::new();
        ps_rf.extend_from_slice(&s_load_dwordx4(12, 4));
        ps_rf.extend([
            v_cmp_eq_v0(0),
            s_and_saveexec_vcc(20),
            s_cbranch_execz(7),
            // v_readfirstlane_b32 s16, v0; s_cmp_eq_u32 s16, 0; s_cbranch_scc0 +2
            0x7E00_0000 | 16 << 17 | 0x02 << 9 | u32::from(vgpr(0)),
            0xBF00_0000 | 0x06 << 16 | 128 << 8 | 16,
            0xBF80_0000 | 4 << 16 | 2,
        ]);
        ps_rf.extend_from_slice(&s_load_dwordx4(12, 4));
        ps_rf.extend_from_slice(&buffer_store_dword(0, 12, 4));
        ps_rf.push(s_or_exec(20));
        let rf_handles = pixel_handles_of(&ps_rf);
        assert!(
            rf_handles.iter().any(|&(_, nonuniform)| nonuniform),
            "PS v_readfirstlane_b32 on per-lane VGPR must fail closed: {rf_handles:?}"
        );

        // PS negative control B: `v_readlane_b32 s16, v0, s0` on per-lane `v0` with wave-uniform
        // dynamic lane selector `s0` (lowers to `WaveReadLaneAt` in PS; helper lanes can diverge).
        let mut ps_rl = Vec::new();
        ps_rl.extend_from_slice(&s_load_dwordx4(12, 4));
        ps_rl.extend([
            v_cmp_eq_v0(0),
            s_and_saveexec_vcc(20),
            s_cbranch_execz(8),
        ]);
        ps_rl.extend_from_slice(&vop3(0x360, 16, vgpr(0), sgpr(0), 0));
        ps_rl.extend([
            0xBF00_0000 | 0x06 << 16 | 128 << 8 | 16,
            0xBF80_0000 | 4 << 16 | 2,
        ]);
        ps_rl.extend_from_slice(&s_load_dwordx4(12, 4));
        ps_rl.extend_from_slice(&buffer_store_dword(0, 12, 4));
        ps_rl.push(s_or_exec(20));
        let rl_handles = pixel_handles_of(&ps_rl);
        assert!(
            rl_handles.iter().any(|&(_, nonuniform)| nonuniform),
            "PS v_readlane_b32 on per-lane VGPR must fail closed: {rl_handles:?}"
        );

        // CS negative control C: `v_readlane_b32 s16, v0, s17` with non-uniform escaping `s17`.
        let mut cs_rl_nonuniform = Vec::new();
        cs_rl_nonuniform.extend_from_slice(&s_load_dwordx4(12, 4));
        cs_rl_nonuniform.extend([
            s_mov_b32(17, 128),
            v_cmp_eq_v0(0),
            s_and_saveexec_vcc(20),
            s_cbranch_execz(1),
            s_mov_b32(17, 129),
            s_or_exec(20),
            v_cmp_eq_v0(1),
            s_and_saveexec_vcc(21),
            s_cbranch_execz(8),
        ]);
        cs_rl_nonuniform.extend_from_slice(&vop3(0x360, 16, vgpr(0), sgpr(17), 0));
        cs_rl_nonuniform.extend([
            0xBF00_0000 | 0x06 << 16 | 128 << 8 | 16,
            0xBF80_0000 | 4 << 16 | 2,
        ]);
        cs_rl_nonuniform.extend_from_slice(&s_load_dwordx4(12, 4));
        cs_rl_nonuniform.extend_from_slice(&buffer_store_dword(0, 12, 4));
        cs_rl_nonuniform.push(s_or_exec(21));
        let (handles_4w, widened_4w) = translated(&cs_rl_nonuniform, 128, false, true);
        assert_eq!(widened_4w, 0, "{handles_4w:?}");
        assert!(
            handles_4w.iter().any(|&(_, nonuniform)| nonuniform),
            "CS v_readlane_b32 with non-uniform lane selector must fail closed: {handles_4w:?}"
        );
    }

    /// Negative controls (bug 4): `UniformJoins` must be disabled for wave64-on-wave32,
    /// `LOCAL_WAVES`, and `LANE_PAIRS` forms (matching the `split_join` comment 100%).
    #[test]
    fn wave64_on_wave32_local_waves_and_lane_pairs_disable_uniform_joins() {
        // Wave64 uniform-join body.
        let mut body64 = Vec::new();
        body64.extend_from_slice(&s_load_dwordx4(12, 4));
        body64.extend([
            v_cmp_eq_v0(0),
            s_and_saveexec_vcc64(20),
            s_cbranch_execz(6),
            0xBF00_0000 | 0x06 << 16 | 128 << 8,
            0xBF80_0000 | 4 << 16 | 2,
        ]);
        body64.extend_from_slice(&s_load_dwordx4(12, 4));
        body64.extend_from_slice(&buffer_store_dword(0, 12, 4));
        body64.push(s_or_exec64(20));

        // Control: wave64 on wave64 host keeps the join uniform with 0 widening.
        for threads in [64, 128] {
            let (handles, widened) = translated(&body64, threads, true, false);
            assert_eq!(widened, 0, "w64/w64 {threads}t: {handles:?}");
            assert!(all_uniform(&handles), "w64/w64 {threads}t: {handles:?}");
        }
        // Negative control: wave64 on wave32 host excludes `UniformJoins` -> non-uniform.
        for threads in [64, 128] {
            let (handles, widened) = translated(&body64, threads, true, true);
            assert_eq!(widened, 0, "w64/w32 {threads}t: {handles:?}");
            assert!(
                handles.iter().any(|&(_, nonuniform)| nonuniform),
                "w64/w32 {threads}t must disable UniformJoins: {handles:?}"
            );
        }

        // Wave32 uniform-join body under `with_local_waves` and `with_lane_pairs`.
        let mut body32 = Vec::new();
        body32.extend_from_slice(&s_load_dwordx4(12, 4));
        body32.extend([
            v_cmp_eq_v0(0),
            s_and_saveexec_vcc(20),
            s_cbranch_execz(6),
            0xBF00_0000 | 0x06 << 16 | 128 << 8,
            0xBF80_0000 | 4 << 16 | 2,
        ]);
        body32.extend_from_slice(&s_load_dwordx4(12, 4));
        body32.extend_from_slice(&buffer_store_dword(0, 12, 4));
        body32.push(s_or_exec(20));

        let (local_handles, local_widened) =
            lower::with_local_waves(|| translated(&body32, 32, false, true));
        assert_eq!(local_widened, 0, "local_waves: {local_handles:?}");
        assert!(
            local_handles.iter().any(|&(_, nonuniform)| nonuniform),
            "with_local_waves must disable UniformJoins: {local_handles:?}"
        );

        // Lane-pairs control: wave64 on wave64 host (`wave64 && host_uses_wave32()` is false, so
        // ONLY `LANE_PAIRS` disables `UniformJoins`), with `v_mbcnt_lo` so `wave_size == Some(64)`.
        let mut body64_pairs = vec![0xD765_0005, 193 | 128 << 9];
        body64_pairs.extend_from_slice(&body64);
        let (pair_ctrl_handles, pair_ctrl_widened) = translated(&body64_pairs, 64, true, false);
        assert_eq!(pair_ctrl_widened, 0, "lane_pairs control: {pair_ctrl_handles:?}");
        assert!(all_uniform(&pair_ctrl_handles), "lane_pairs control: {pair_ctrl_handles:?}");

        let (pair_handles, pair_widened) =
            lower::with_lane_pairs(|| translated(&body64_pairs, 64, true, false));
        assert_eq!(pair_widened, 0, "lane_pairs: {pair_handles:?}");
        assert!(
            pair_handles.iter().any(|&(_, nonuniform)| nonuniform),
            "with_lane_pairs must disable UniformJoins: {pair_handles:?}"
        );
    }

    /// Negative controls: a barrier inside a per-lane skip in multi-wave compute and a
    /// waterfall-loop descriptor load inside a per-lane/uniform region must stay non-uniform.
    #[test]
    fn barrier_and_waterfall_inside_per_lane_region_are_not_uniform_joins() {
        // Barrier negative control: outer per-lane skip + inner per-lane skip holding `s_barrier`
        // + descriptor load in 128-thread (4-wave) compute.
        let mut barrier_body = Vec::new();
        barrier_body.extend_from_slice(&s_load_dwordx4(12, 4));
        barrier_body.extend([
            v_cmp_eq_v0(0),
            s_and_saveexec_vcc(20),
            s_cbranch_execz(9),
            v_cmp_eq_v0(1),
            s_and_saveexec_vcc(21),
            s_cbranch_execz(3),
        ]);
        barrier_body.extend_from_slice(&s_load_dwordx4(12, 4));
        barrier_body.extend([S_BARRIER, s_or_exec(21)]);
        barrier_body.extend_from_slice(&buffer_store_dword(0, 12, 4));
        barrier_body.push(s_or_exec(20));
        for host_wave32 in [true, false] {
            let (handles, widened) = translated(&barrier_body, 128, false, host_wave32);
            assert_eq!(widened, 0, "barrier host32={host_wave32}: {handles:?}");
            assert!(
                handles.iter().any(|&(_, nonuniform)| nonuniform),
                "barrier host32={host_wave32} must stay non-uniform: {handles:?}"
            );
        }

        // Waterfall negative control: outer per-lane skip + inner uniform branch whose arm
        // runs a single-block waterfall loop (`v_readfirstlane_b32`, `v_cmp_eq_u32`,
        // `s_and_saveexec_b32`, `s_load_dwordx4`, `buffer_store_dword`, `s_xor_b32`,
        // `s_cbranch_execnz`) indexing the table per lane (`v5 = v0 << 5`).
        let mut wf_body = Vec::new();
        wf_body.extend([
            // v5 = v0 << 5 (v_lshlrev_b32 v5, 5, v0)
            0x1A << 25 | 5 << 17 | (128 + 5),
            v_cmp_eq_v0(0),
            s_and_saveexec_vcc(20),
            s_cbranch_execz(14),
            // s_cmp_eq_u32 s0, 0; s_cbranch_scc0 +11
            0xBF00_0000 | 0x06 << 16 | 128 << 8,
            0xBF80_0000 | 4 << 16 | 11,
            // s_mov_b32 s22, exec_lo
            s_mov_b32(22, EXEC_LO as u8),
            // waterfall loop block (9 dwords):
            // 0: v_readfirstlane_b32 s17, v5
            0x7E00_0000 | 17 << 17 | 0x02 << 9 | u32::from(vgpr(5)),
            // 1: v_cmp_eq_u32 vcc_lo, s17, v5
            0x7C00_0000 | 0xC2 << 17 | 5 << 9 | 17,
            // 2: s_and_saveexec_b32 s23, vcc_lo
            s_and_saveexec_vcc(23),
        ]);
        // 3..5: s_load_dwordx4 s[12:15], s[4:5], s17
        wf_body.extend_from_slice(&s_load_dwordx4_at(12, 4, 17));
        // 5..7: buffer_store_dword v0, 0, s[12:15], 0 offset:4
        wf_body.extend_from_slice(&buffer_store_dword(0, 12, 4));
        wf_body.extend([
            // 7: s_xor_b32 exec_lo, exec_lo, s23
            0x8000_0000 | 0x12 << 23 | EXEC_LO << 16 | 23 << 8 | EXEC_LO,
            // 8: s_cbranch_execnz -9 (back to v_readfirstlane_b32)
            0xBF80_0000 | 9 << 16 | ((-9i16) as u16 as u32),
            // restore exec_lo from s22
            s_mov_b32(EXEC_LO as u8, 22),
            // close outer skip
            s_or_exec(20),
        ]);

        // Verify `resource::track` actually recognized the waterfall load in this shader.
        let mut wf_words = vec![s_mov_b32(5, 0x80)];
        wf_words.extend_from_slice(&s_load_dwordx4(8, 4));
        for i in 0..4u8 {
            wf_words.push(vop1(0x001, i + 1, sgpr(i)));
        }
        wf_words.extend_from_slice(&wf_body);
        wf_words.extend_from_slice(&buffer_store_dword(0, 8, 0));
        wf_words.push(S_ENDPGM);
        let wf_code: Vec<u8> = wf_words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let wf_p = ir::build(&wf_code, false, 8).expect("ir::build");
        let wf_st = structure::structure(&wf_p).expect("structure");
        let wf_layout = vec![
            RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
            RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 4, slot: 1 },
        ];
        let wf_res = resource::track(&wf_p, &wf_layout, HwStage::Cs, Some(&wf_st)).expect("resource::track");
        assert!(
            !wf_res.waterfall.loads.is_empty(),
            "test setup: expected a proved waterfall load"
        );

        for threads in [32, 128] {
            let (handles, widened) = translated(&wf_body, threads, false, true);
            assert_eq!(widened, 0, "waterfall {threads}t: {handles:?}");
            assert!(
                handles.iter().any(|&(_, nonuniform)| nonuniform),
                "waterfall {threads}t must emit a non-uniform handle: {handles:?}"
            );
        }
    }

    /// Negative control (bug 5): an internal cycle inside one arm of a dominator hammock that
    /// does NOT touch `dom` or `join` violates the acyclic-hammock invariant and must fail closed.
    #[test]
    fn internal_hammock_loop_cycle_not_touching_dom_or_join_is_not_uniform() {
        let build_body = |with_internal_cycle: bool| {
            let mut body = Vec::new();
            body.extend_from_slice(&s_load_dwordx4(12, 4));
            body.extend([
                v_cmp_eq_v0(0),
                s_and_saveexec_vcc(20),
                s_cbranch_execz(10),
                // dom: s_cmp_eq_u32 s0, 0; s_cbranch_scc0 +6 (to join)
                0xBF00_0000 | 0x06 << 16 | 128 << 8,
                0xBF80_0000 | 4 << 16 | 6,
                // arm entry (separate from dom so the internal loop touches neither dom nor join):
                // s_mov_b32 s16, 1
                s_mov_b32(16, 129),
                // internal loop L (3 dwords): s_sub_u32 s16, s16, 1; s_cmp_lg_u32 s16, 0; s_cbranch_scc1 -3
                0x8000_0000 | 0x01 << 23 | 16 << 16 | 129 << 8 | 16,
                0xBF00_0000 | 0x07 << 16 | 128 << 8 | 16,
                if with_internal_cycle {
                    // s_cbranch_scc1 -3 (back to s_sub_u32, not touching dom or join)
                    0xBF80_0000 | 5 << 16 | ((-3i16) as u16 as u32)
                } else {
                    // s_nop 0 (acyclic control)
                    0xBF80_0000
                },
                // post-loop load before join (2 dwords):
            ]);
            body.extend_from_slice(&s_load_dwordx4(12, 4));
            // join:
            body.extend_from_slice(&buffer_store_dword(0, 12, 4));
            body.push(s_or_exec(20));
            body
        };

        // Acyclic control: stays uniform with 0 widening on both 32 and 128 threads.
        let acyclic = build_body(false);
        for threads in [32, 128] {
            let (handles, widened) = translated(&acyclic, threads, false, true);
            assert_eq!(widened, 0, "acyclic control {threads}t: {handles:?}");
            assert!(all_uniform(&handles), "acyclic control {threads}t: {handles:?}");
        }

        // Internal cycle: must be rejected by strict 3-color DFS acyclicity check!
        let cyclic = build_body(true);
        let (handles_4w, widened_4w) = translated(&cyclic, 128, false, true);
        assert_eq!(widened_4w, 0, "cyclic 128t: {handles_4w:?}");
        assert!(
            handles_4w.iter().any(|&(_, nonuniform)| nonuniform),
            "cyclic hammock (not touching dom/join) must fail closed on 128t: {handles_4w:?}"
        );
        let (handles_1w, widened_1w) = translated(&cyclic, 32, false, true);
        assert!(
            widened_1w >= 1,
            "cyclic hammock (not touching dom/join) must widen on 32t instead of being proved uniform: {handles_1w:?}"
        );
    }

    /// Negative control (bug 6): a genuine `Stop::Fail` after a deferred split-join must be
    /// preserved with its real error and non-zero byte offset, NEVER rewritten to `LANE_MASK`
    /// at offset `0`.
    #[test]
    fn genuine_stop_fail_after_deferred_split_join_is_not_rewritten_to_lane_mask() {
        // Construct a 1-wave (32-thread) CS where:
        // 1. `per_lane_skip()` + `buffer_store_dword` triggers `split_join` (`split_join_needed = true`).
        // 2. A subsequent effect instruction reads an unsupported hardware SGPR (`s108` / `ttmp0`
        //    -> `v2` -> `buffer_store_dword`), triggering a genuine `Stop::Fail` at
        //    `expected_offset > 0` with `what == "a hardware SGPR input"`.
        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        words.extend_from_slice(&per_lane_skip());
        words.extend_from_slice(&buffer_store_dword(0, 8, 4));
        words.push(vop1(0x001, 2, sgpr(108)));
        let expected_offset = words.len() * 4;
        words.extend_from_slice(&buffer_store_dword(2, 8, 8));
        words.push(S_ENDPGM);

        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![
                RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
                RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 4, slot: 1 },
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
            io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [32, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };

        // Direct `lower::lower` check:
        lower::take_needs();
        let lower_err = lower::lower(&lower::Parts {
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
        .err()
        .expect("expected genuine failure from lower::lower");
        assert!(
            !lower::take_needs().is_empty(),
            "test setup: split_join must have recorded needs before the genuine failure"
        );
        match lower_err {
            crate::ShaderError::Unsupported { offset, what } => {
                assert_eq!(offset, expected_offset, "real failure offset must not be zeroed");
                assert_ne!(what, lower::LANE_MASK, "real Stop::Fail must not be rewritten to LANE_MASK");
                assert_eq!(what, "a hardware SGPR input");
            }
            other => panic!("unexpected error variant: {other:?}"),
        }

        // End-to-end `emit` check:
        let emit_err = super::super::emit(&c, &native, &p, &st, &io, &res)
            .expect_err("expected genuine failure from emit");
        match emit_err {
            crate::ShaderError::Unsupported { offset, what } => {
                assert_eq!(offset, expected_offset, "emit must preserve real failure offset");
                assert_ne!(what, lower::LANE_MASK, "emit must not rewrite Stop::Fail to LANE_MASK");
                assert_eq!(what, "a hardware SGPR input");
            }
            other => panic!("unexpected error variant: {other:?}"),
        }
    }

    /// GPU + WARP output-equivalence test: a compute shader with an outer per-lane skip
    /// (`v0 < 16`) and two inner wave-uniform scalar descriptor joins (`s0 == 0` -> View B,
    /// `s0 == 1` -> stays View A) produces bit-for-bit identical output across:
    /// 1. `UniformJoins` fast-path (`widened == 0`, uniform handles)
    /// 2. Widened fallback (`TEST_DISABLE_UNIFORM_JOINS = true`, `widened >= 1`, uniform handles)
    /// 3. Split-joins non-uniform fallback (`TEST_DISABLE_UNIFORM_JOINS = true` + `with_split_joins`)
    ///
    /// Runs on both hardware D3D12 and WARP, checking exact expected View A / View B contents.
    #[test]
    fn uniform_join_matches_widened_fallback_bit_for_bit_on_gpu_and_warp() {
        if xiaohu_core::agility::tests_lack_shader_model_6_6() {
            return;
        }
        let gbv = std::env::var_os("XIAOHU_TEST_GBV").is_some();
        let body = [
            // Copy initial View A descriptor s[8:11] -> s[12:15] (by loading View A into s[12:15])
            // and prepare table offset s13 = 32 (View B).
            s_mov_b32(13, 128 + 32),
            // v1 = (v0 + 1) * 4 (byte offset for lane v0)
            0x1A << 25 | 1 << 17 | (128 + 2),          // v_lshlrev_b32 v1, 2, v0
            0x25 << 25 | 1 << 17 | 1 << 9 | (128 + 4), // v_add_nc_u32 v1, 4, v1
            // Outer per-lane skip: only lanes 0..15 enter (`v_cmp_gt_u32 vcc_lo, 16, v0`).
            0x7C00_0000 | 0xC4 << 17 | (128 + 16),
            s_and_saveexec_vcc(20),
            s_cbranch_execz(17),
            // First inner uniform scalar branch: `s0 == 0` is true (root constant 0 is 0),
            // so fallthrough loads View B (offset 32) into s[8:11].
            0xBF00_0000 | 0x06 << 16 | 128 << 8, // s_cmp_eq_u32 s0, 0
            0xBF80_0000 | 4 << 16 | 2,           // s_cbranch_scc0 +2
            s_load_dwordx4_at(8, 4, 13)[0],      // s_load_dwordx4 s[8:11], s[4:5], s13 (View B)
            s_load_dwordx4_at(8, 4, 13)[1],
            // v2 = v0 + 17; store v2 through joined s[8:11] (View B) at byte `v1`
            0x25 << 25 | 2 << 17 | (128 + 17), // v_add_nc_u32 v2, 17, v0
            0x38 << 26 | 0x1C << 18 | 1 << 12, // buffer_store_dword v2, v1, s[8:11], 0 offen
            0x80 << 24 | (8 >> 2) << 16 | 2 << 8 | 1,
            // Reload View A into s[8:11] for the second uniform join test.
            s_load_dwordx4(8, 4)[0],
            s_load_dwordx4(8, 4)[1],
            // Second inner uniform scalar branch: `s0 == 1` is false, so branch skips loading
            // View B and keeps View A.
            0xBF00_0000 | 0x06 << 16 | 129 << 8, // s_cmp_eq_u32 s0, 1
            0xBF80_0000 | 4 << 16 | 2,           // s_cbranch_scc0 +2
            s_load_dwordx4_at(8, 4, 13)[0],      // skipped
            s_load_dwordx4_at(8, 4, 13)[1],
            // v3 = v0 + 49; store v3 through joined s[8:11] (View A) at byte `v1`
            0x25 << 25 | 3 << 17 | (128 + 49), // v_add_nc_u32 v3, 49, v0
            0x38 << 26 | 0x1C << 18 | 1 << 12, // buffer_store_dword v3, v1, s[8:11], 0 offen
            0x80 << 24 | (8 >> 2) << 16 | 3 << 8 | 1,
            // Rejoin outer per-lane skip.
            s_or_exec(20),
        ];

        // 1. Uniform-join path (`widened == 0`, uniform handles).
        super::super::shader::HEAP_HANDLES.with(|h| h.borrow_mut().clear());
        super::super::WIDENED.set(0);
        let uniform_shader = build_two_view_cs(&body);
        let uniform_handles = super::super::shader::HEAP_HANDLES.with(|h| h.take());
        assert_eq!(super::super::WIDENED.get(), 0, "uniform-join path must not widen");
        assert!(all_uniform(&uniform_handles), "uniform-join handles: {uniform_handles:?}");

        // 2. Widened-fallback path (`UniformJoins` disabled -> widens outer skip).
        // 3. Split-joins non-uniform fallback path (`UniformJoins` disabled + `with_split_joins`).
        // Restore `TEST_DISABLE_UNIFORM_JOINS` via a `Drop` guard so panics cannot leak it.
        let (widened_shader, widened_handles, widened_count, split_shader, split_handles, split_widened) = {
            struct DisableUniformJoinsGuard(bool);
            impl Drop for DisableUniformJoinsGuard {
                fn drop(&mut self) {
                    lower::TEST_DISABLE_UNIFORM_JOINS.set(self.0);
                }
            }
            let _guard = DisableUniformJoinsGuard(lower::TEST_DISABLE_UNIFORM_JOINS.replace(true));
            super::super::shader::HEAP_HANDLES.with(|h| h.borrow_mut().clear());
            super::super::WIDENED.set(0);
            let widened_shader = build_two_view_cs(&body);
            let widened_handles = super::super::shader::HEAP_HANDLES.with(|h| h.take());
            let widened_count = super::super::WIDENED.get();

            super::super::shader::HEAP_HANDLES.with(|h| h.borrow_mut().clear());
            super::super::WIDENED.set(0);
            let split_shader = lower::with_split_joins(|| build_two_view_cs(&body));
            let split_handles = super::super::shader::HEAP_HANDLES.with(|h| h.take());
            let split_widened = super::super::WIDENED.get();
            (widened_shader, widened_handles, widened_count, split_shader, split_handles, split_widened)
        };

        assert!(widened_count >= 1, "widened fallback must widen: {widened_handles:?}");
        assert!(all_uniform(&widened_handles), "widened fallback handles: {widened_handles:?}");
        assert_eq!(split_widened, 0, "split-joins fallback must not widen");
        assert!(
            split_handles.iter().any(|&(_, nonuniform)| nonuniform),
            "split-joins fallback must emit non-uniform handles: {split_handles:?}"
        );

        let mut expected = vec![0u32; 128];
        for lane in 0..16u32 {
            expected[(lane + 1) as usize] = lane + 49; // View A
            expected[(64 + lane + 1) as usize] = lane + 17; // View B
        }

        let mut wrong = Vec::new();
        let mut ran = Vec::new();
        let mut skipped = Vec::new();
        for (backend, warp) in [("hardware", false), ("WARP", true)] {
            let _one = super::super::host::GPU_TEST_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let host = match checked_device(warp) {
                Ok(host) => host,
                Err(e) => {
                    eprintln!("{backend}: no device: {e}");
                    skipped.push(format!("{backend}: no device: {e}"));
                    continue;
                }
            };
            clear_debug_messages(&host);
            let uniform_out = match run_two_views(&host, &uniform_shader) {
                Ok(out) => out,
                Err(e) => {
                    eprintln!("{backend}: uniform_shader failed/refused: {e}");
                    skipped.push(format!("{backend}: uniform: {e}"));
                    continue;
                }
            };
            let widened_out = match run_two_views(&host, &widened_shader) {
                Ok(out) => out,
                Err(e) => {
                    // WARP may refuse WaveSize(32) required by widened_shader; still verify
                    // uniform_shader vs expected and split_shader on WARP!
                    eprintln!("{backend}: widened_shader refused (e.g. wave size on WARP): {e}");
                    let split_out = run_two_views(&host, &split_shader)
                        .unwrap_or_else(|se| panic!("{backend}: split_shader failed: {se}"));
                    if uniform_out != expected {
                        wrong.push(format!("{backend}: uniform_out != expected"));
                    }
                    if uniform_out != split_out {
                        wrong.push(format!("{backend}: uniform_out != split_out"));
                    }
                    ran.push(backend);
                    continue;
                }
            };
            let split_out = run_two_views(&host, &split_shader)
                .unwrap_or_else(|e| panic!("{backend}: split_shader failed: {e}"));
            let messages = match debug_messages(&host) {
                Ok(messages) => messages,
                Err(e) if gbv => panic!("{backend}: XIAOHU_TEST_GBV: {e}"),
                Err(_) => Vec::new(),
            };
            for (severity, m) in messages {
                eprintln!("{backend} debug layer ({severity}): {m}");
                if gbv && severity <= 2 {
                    wrong.push(format!("{backend}: debug layer message of severity {severity}: {m}"));
                }
            }
            ran.push(backend);
            if uniform_out != expected {
                wrong.push(format!("{backend}: uniform_out != expected"));
            }
            if uniform_out != widened_out {
                wrong.push(format!("{backend}: uniform_out != widened_out"));
            }
            if uniform_out != split_out {
                wrong.push(format!("{backend}: uniform_out != split_out"));
            }
        }
        assert!(
            !ran.is_empty(),
            "expected at least one GPU/WARP backend to execute ({})",
            skipped.join("; ")
        );
        if gbv {
            assert!(
                ran.contains(&"hardware"),
                "XIAOHU_TEST_GBV: hardware backend did not run ({})",
                skipped.join("; ")
            );
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// Regression test (Critical #1): a hammock with a side-exit cycle `B -> y -> dom`
    /// (`y ∉ masks`, `y != join`) must be rejected by `hammock_is_uniform` even when every
    /// branch inside `masks` is uniform, `masks` itself is acyclic, and `join` cannot reach `dom`.
    #[test]
    fn hammock_side_exit_cycle_back_to_dom_is_not_uniform() {
        let build_body = |side_exit_loops_to_dom: bool| {
            let mut body = Vec::new();
            body.extend_from_slice(&s_load_dwordx4(12, 4));
            body.extend([
                v_cmp_eq_v0(0),
                s_and_saveexec_vcc(20),
                // Outer skip jumps over indices 0..11 to `s_or_exec(20)` at 11.
                s_cbranch_execz(11),
                // 0 (dom): s_cmp_eq_u32 s0, 0
                0xBF00_0000 | 0x06 << 16 | 128 << 8,
                // 1: s_cbranch_scc0 +7 (-> join at 9)
                0xBF80_0000 | 4 << 16 | 7,
                // 2 (B): s_cmp_eq_u32 s1, 0
                0xBF00_0000 | 0x06 << 16 | 128 << 8 | 1,
                // 3: s_cbranch_scc0 +3 (-> side-exit y at 7)
                0xBF80_0000 | 4 << 16 | 3,
            ]);
            // 4..6 (B2): s_load_dwordx4 s[12:15], s[4:5], 0
            body.extend_from_slice(&s_load_dwordx4(12, 4));
            body.extend([
                // 6: s_branch +2 (-> join at 9)
                0xBF80_0000 | 2 << 16 | 2,
                // 7 (y): s_nop 0
                0xBF80_0000,
                // 8: s_branch -9 (back to dom at 0) OR s_branch +2 (forward to s_or_exec at 11)
                if side_exit_loops_to_dom {
                    0xBF80_0000 | 2 << 16 | ((-9i16) as u16 as u32)
                } else {
                    0xBF80_0000 | 2 << 16 | 2
                },
            ]);
            // 9..11 (join): buffer_store_dword v0, 0, s[12:15], 0 offset:4
            body.extend_from_slice(&buffer_store_dword(0, 12, 4));
            // 11: s_or_exec(20)
            body.push(s_or_exec(20));
            body
        };

        // Positive control: forward side exit `B -> y -> after_join` stays uniform with 0 widening.
        let acyclic = build_body(false);
        for threads in [32, 128] {
            let (handles, widened) = translated(&acyclic, threads, false, true);
            assert_eq!(widened, 0, "acyclic side-exit {threads}t: {handles:?}");
            assert!(all_uniform(&handles), "acyclic side-exit {threads}t: {handles:?}");
        }

        // Negative control: side-exit cycle `B -> y -> dom` must fail closed.
        let cyclic = build_body(true);
        let (handles_4w, widened_4w) = translated(&cyclic, 128, false, true);
        assert_eq!(widened_4w, 0, "side-exit cycle 128t: {handles_4w:?}");
        assert!(
            handles_4w.iter().any(|&(_, nonuniform)| nonuniform),
            "side-exit cycle B -> y -> dom must fail closed on 128t: {handles_4w:?}"
        );
        let (handles_1w, widened_1w) = translated(&cyclic, 32, false, true);
        assert!(
            widened_1w >= 1,
            "side-exit cycle B -> y -> dom must widen on 32t: {handles_1w:?}"
        );
    }

    /// Regression test (High #2): in a pixel shader, copying a non-uniform SGPR (from a rejected
    /// `v_readfirstlane_b32` or a lane-mask `s_bcnt1_i32_b32`) into a VGPR via `v_mov_b32 v2, s16`
    /// and reading it back via `v_readfirstlane_b32 s17, v2` must NOT bypass `ps_src0_is_uniform`
    /// and enter `wave_uniform`, while copying a genuine uniform SGPR (`s0`) stays uniform.
    #[test]
    fn pixel_shader_nonuniform_sgpr_copied_through_vgpr_is_not_uniform() {
        // Positive control: uniform root constant `s0` -> `v_mov_b32 v2, s0` -> `v_readfirstlane_b32 s17, v2`.
        let mut ps_uniform = Vec::new();
        ps_uniform.extend_from_slice(&s_load_dwordx4(12, 4));
        ps_uniform.extend([
            v_cmp_eq_v0(0),
            s_and_saveexec_vcc(20),
            s_cbranch_execz(8),
            vop1(0x001, 2, sgpr(0)),
            0x7E00_0000 | 17 << 17 | 0x02 << 9 | u32::from(vgpr(2)),
            0xBF00_0000 | 0x06 << 16 | 128 << 8 | 17,
            0xBF80_0000 | 4 << 16 | 2,
        ]);
        ps_uniform.extend_from_slice(&s_load_dwordx4(12, 4));
        ps_uniform.extend_from_slice(&buffer_store_dword(0, 12, 4));
        ps_uniform.push(s_or_exec(20));
        let ctrl = pixel_handles_of(&ps_uniform);
        assert!(all_uniform(&ctrl), "PS uniform s0 -> v2 -> s17 control: {ctrl:?}");

        // Negative control A: rejected `v_readfirstlane_b32 s16, v0` -> `v_mov_b32 v2, s16` -> `v_readfirstlane_b32 s17, v2`.
        let mut ps_rf_bounce = Vec::new();
        ps_rf_bounce.extend_from_slice(&s_load_dwordx4(12, 4));
        ps_rf_bounce.extend([
            v_cmp_eq_v0(0),
            s_and_saveexec_vcc(20),
            s_cbranch_execz(9),
            0x7E00_0000 | 16 << 17 | 0x02 << 9 | u32::from(vgpr(0)),
            vop1(0x001, 2, sgpr(16)),
            0x7E00_0000 | 17 << 17 | 0x02 << 9 | u32::from(vgpr(2)),
            0xBF00_0000 | 0x06 << 16 | 128 << 8 | 17,
            0xBF80_0000 | 4 << 16 | 2,
        ]);
        ps_rf_bounce.extend_from_slice(&s_load_dwordx4(12, 4));
        ps_rf_bounce.extend_from_slice(&buffer_store_dword(0, 12, 4));
        ps_rf_bounce.push(s_or_exec(20));
        let rf_handles = pixel_handles_of(&ps_rf_bounce);
        assert!(
            rf_handles.iter().any(|&(_, nonuniform)| nonuniform),
            "PS rejected v_readfirstlane -> v_mov -> v_readfirstlane must fail closed: {rf_handles:?}"
        );

        // Negative control B: lane-mask `s_bcnt1_i32_b32 s16, vcc_lo` -> `v_mov_b32 v2, s16` -> `v_readfirstlane_b32 s17, v2`.
        let mut ps_bcnt_bounce = Vec::new();
        ps_bcnt_bounce.extend_from_slice(&s_load_dwordx4(12, 4));
        ps_bcnt_bounce.extend([
            v_cmp_eq_v0(0),
            s_and_saveexec_vcc(20),
            s_cbranch_execz(10),
            v_cmp_eq_v0(0),
            0xBE80_0000 | 16 << 16 | 0x0F << 8 | VCC_LO,
            vop1(0x001, 2, sgpr(16)),
            0x7E00_0000 | 17 << 17 | 0x02 << 9 | u32::from(vgpr(2)),
            0xBF00_0000 | 0x06 << 16 | 128 << 8 | 17,
            0xBF80_0000 | 4 << 16 | 2,
        ]);
        ps_bcnt_bounce.extend_from_slice(&s_load_dwordx4(12, 4));
        ps_bcnt_bounce.extend_from_slice(&buffer_store_dword(0, 12, 4));
        ps_bcnt_bounce.push(s_or_exec(20));
        let bcnt_handles = pixel_handles_of(&ps_bcnt_bounce);
        assert!(
            bcnt_handles.iter().any(|&(_, nonuniform)| nonuniform),
            "PS s_bcnt1(vcc_lo) -> v_mov -> v_readfirstlane must fail closed: {bcnt_handles:?}"
        );
    }

    /// Regression test (High #3): an escaping per-lane scalar (`s16`) driving a whole-wave
    /// `s_cbranch_scc0` around `s_mov_b32 s17, 1` must NOT let `s17_phi` enter `wave_uniform`
    /// even though both incoming values are constants and `all_lane_blocks` marks both
    /// predecessors `whole`.
    #[test]
    fn escaping_per_lane_scalar_branch_does_not_poison_whole_wave_scalar_phi() {
        let build_body = |use_escaping_scalar: bool| {
            let mut body = Vec::new();
            body.extend_from_slice(&s_load_dwordx4(12, 4));
            body.extend([
                s_mov_b32(16, 128),
                v_cmp_eq_v0(0),
                s_and_saveexec_vcc(20),
                s_cbranch_execz(1),
                s_mov_b32(16, 129),
                s_or_exec(20),
                s_mov_b32(17, 128),
                0xBF00_0000 | 0x06 << 16 | 128 << 8 | if use_escaping_scalar { 16 } else { 0 },
                0xBF80_0000 | 4 << 16 | 1,
                s_mov_b32(17, 129),
                v_cmp_eq_v0(1),
                s_and_saveexec_vcc(21),
                s_cbranch_execz(6),
                0xBF00_0000 | 0x06 << 16 | 128 << 8 | 17,
                0xBF80_0000 | 4 << 16 | 2,
            ]);
            body.extend_from_slice(&s_load_dwordx4(12, 4));
            body.extend_from_slice(&buffer_store_dword(0, 12, 4));
            body.push(s_or_exec(21));
            body
        };

        // Positive control: uniform `s0` driving `s_cbranch_scc0` around `s_mov_b32 s17, 1`.
        let uniform = build_body(false);
        for threads in [32, 128] {
            let (handles, widened) = translated(&uniform, threads, false, true);
            assert_eq!(widened, 0, "uniform scalar phi {threads}t: {handles:?}");
            assert!(all_uniform(&handles), "uniform scalar phi {threads}t: {handles:?}");
        }

        // Negative control: escaping per-lane `s16` driving `s_cbranch_scc0` around `s_mov_b32 s17, 1`.
        let poisoned = build_body(true);
        let (handles_4w, widened_4w) = translated(&poisoned, 128, false, true);
        assert_eq!(widened_4w, 0, "poisoned scalar phi 128t: {handles_4w:?}");
        assert!(
            handles_4w.iter().any(|&(_, nonuniform)| nonuniform),
            "escaping per-lane s16 branch must not put s17_phi into wave_uniform on 128t: {handles_4w:?}"
        );
        let (handles_1w, widened_1w) = translated(&poisoned, 32, false, true);
        assert!(
            widened_1w >= 1,
            "escaping per-lane s16 branch must widen on 32t: {handles_1w:?}"
        );
    }

    /// Regression test (Medium #4, end-to-end): a standalone `Source::Select { scc, .. }` inside
    /// a per-lane skip (`!whole[at_block]`) with a non-uniform `scc` must emit a non-uniform
    /// handle, while the same `Source::Select` with a uniform `scc` stays uniform. (Nested
    /// `Source::Select` inside `Source::Phi` is also tested directly on `Lower::joined_alike_at`
    /// in `lower::tests::source_select_with_nonuniform_scc_inside_phi_is_rejected_by_joined_alike_at`.)
    #[test]
    fn source_select_with_nonuniform_scc_inside_per_lane_skip_is_nonuniform() {
        const fn s_cselect_b64(sdst: u8, src0: u8, src1: u8) -> u32 {
            0x8000_0000 | 0x0B << 23 | (sdst as u32) << 16 | (src1 as u32) << 8 | src0 as u32
        }
        let build_body = |nonuniform_scc: bool| {
            let mut body = Vec::new();
            body.push(s_mov_b32(23, 128 + 32));
            body.extend_from_slice(&s_load_dwordx4(12, 4));
            body.extend_from_slice(&s_load_dwordx4_at(16, 4, 23));
            body.extend([
                s_mov_b32(22, 128),
                v_cmp_eq_v0(0),
                s_and_saveexec_vcc(20),
                s_cbranch_execz(1),
                s_mov_b32(22, 129),
                s_or_exec(20),
                v_cmp_eq_v0(1),
                s_and_saveexec_vcc(21),
                s_cbranch_execz(5),
                // Select condition inside per-lane skip (`!whole[at_block]`): non-uniform `s22` vs uniform `s1`.
                0xBF00_0000 | 0x06 << 16 | 128 << 8 | if nonuniform_scc { 22 } else { 1 },
                s_cselect_b64(12, 16, 12),
                s_cselect_b64(14, 18, 14),
            ]);
            body.extend_from_slice(&buffer_store_dword(0, 12, 4));
            body.push(s_or_exec(21));
            body
        };

        // Both descriptor loads are read as operands of `s_cselect_b64`, so `size_view_handle`
        // emits two non-uniform size-query handles regardless; the `Source::Select` store handle
        // itself is uniform for `s1` (2 uniform handles total) and non-uniform for `s22` (1 total).
        let uniform = build_body(false);
        let nonuniform = build_body(true);
        for threads in [32, 128] {
            let (u_handles, u_widened) = translated(&uniform, threads, false, true);
            assert_eq!(u_widened, 0, "uniform standalone select {threads}t: {u_handles:?}");
            let (nu_handles, nu_widened) = translated(&nonuniform, threads, false, true);
            assert_eq!(nu_widened, 0, "nonuniform standalone select {threads}t: {nu_handles:?}");
            let u_uniform_count = u_handles.iter().filter(|&&(_, nu)| !nu).count();
            let nu_uniform_count = nu_handles.iter().filter(|&&(_, nu)| !nu).count();
            assert_eq!(
                u_uniform_count, 2,
                "uniform standalone Source::Select must emit a uniform store handle on {threads}t: {u_handles:?}"
            );
            assert_eq!(
                nu_uniform_count, 1,
                "non-uniform standalone Source::Select must emit a non-uniform store handle on {threads}t: {nu_handles:?}"
            );
        }
    }

    /// Regression test (Medium #5): `SMEM` loads with `cache.glc`, loads targeting writable
    /// `MEMORY` UAVs (`Address::param == MEMORY`), and `s_buffer_load_*` reading a `ResourceType::Uav`
    /// must be excluded from `wave_uniform`, while non-`glc` read-only `CODE` and `ResourceType::Srv`
    /// `SMEM` loads remain uniform.
    #[test]
    fn smem_glc_memory_and_uav_loads_are_excluded_from_wave_uniform() {
        const fn s_getpc_b64(sdst: u8) -> u32 {
            0xBE80_0000 | (sdst as u32) << 16 | 0x1F << 8
        }
        const fn s_load_dword(dst: u8, base: u8, glc: bool) -> [u32; 2] {
            [
                0x3D << 26 | (glc as u32) << 16 | (dst as u32) << 6 | (base as u32 >> 1),
                125 << 25,
            ]
        }
        const fn s_buffer_load_dword(dst: u8, base: u8, glc: bool) -> [u32; 2] {
            [
                0x3D << 26
                    | 0x08 << 18
                    | (glc as u32) << 16
                    | (dst as u32) << 6
                    | (base as u32 >> 1),
                125 << 25,
            ]
        }

        let wrap_branch_on_s16 = |load_s16: &[u32]| {
            let mut body = Vec::new();
            body.extend_from_slice(&s_load_dwordx4(12, 4));
            body.extend_from_slice(load_s16);
            body.extend([
                v_cmp_eq_v0(0),
                s_and_saveexec_vcc(20),
                s_cbranch_execz(6),
                0xBF00_0000 | 0x06 << 16 | 128 << 8 | 16,
                0xBF80_0000 | 4 << 16 | 2,
            ]);
            body.extend_from_slice(&s_load_dwordx4(12, 4));
            body.extend_from_slice(&buffer_store_dword(0, 12, 4));
            body.push(s_or_exec(20));
            body
        };

        // 1. Read-only CODE `s_load_dword` without `glc` (positive control) vs with `glc` (rejected).
        let mut code_no_glc = vec![s_getpc_b64(24)];
        code_no_glc.extend_from_slice(&s_load_dword(16, 24, false));
        let body_code_ok = wrap_branch_on_s16(&code_no_glc);
        for threads in [32, 128] {
            let (handles, widened) = translated(&body_code_ok, threads, false, true);
            assert_eq!(widened, 0, "CODE s_load_dword no-glc {threads}t: {handles:?}");
            assert!(all_uniform(&handles), "CODE s_load_dword no-glc {threads}t: {handles:?}");
        }

        let mut code_glc = vec![s_getpc_b64(24)];
        code_glc.extend_from_slice(&s_load_dword(16, 24, true));
        let body_code_glc = wrap_branch_on_s16(&code_glc);
        let (glc_4w, glc_w4) = translated(&body_code_glc, 128, false, true);
        assert_eq!(glc_w4, 0, "CODE s_load_dword glc 128t: {glc_4w:?}");
        assert!(
            glc_4w.iter().any(|&(_, nu)| nu),
            "SMEM cache.glc must be excluded from wave_uniform on 128t: {glc_4w:?}"
        );
        let (glc_1w, glc_w1) = translated(&body_code_glc, 32, false, true);
        assert!(glc_w1 >= 1, "SMEM cache.glc must widen on 32t: {glc_1w:?}");

        // 2. Writable MEMORY UAV `s_load_dword s16, s[0:1], 0` (`s[0:1]` are root constants -> `MEMORY`).
        let body_memory = wrap_branch_on_s16(&s_load_dword(16, 0, false));
        let mut mem_words = vec![s_mov_b32(5, 0x80)];
        mem_words.extend_from_slice(&s_load_dwordx4(8, 4));
        mem_words.extend_from_slice(&body_memory);
        mem_words.extend_from_slice(&buffer_store_dword(0, 8, 0));
        mem_words.push(S_ENDPGM);
        let mem_code: Vec<u8> = mem_words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let mem_p = ir::build(&mem_code, false, 8).expect("ir::build");
        let mem_st = structure::structure(&mem_p).expect("structure");
        let mem_layout = vec![
            RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
            RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 4, slot: 1 },
        ];
        let mem_res =
            resource::track(&mem_p, &mem_layout, HwStage::Cs, Some(&mem_st)).expect("resource::track");
        assert!(
            mem_res.scalar.iter().any(|&(_, a)| a.param == crate::resource::MEMORY),
            "test setup: expected s_load_dword targeting MEMORY"
        );
        let (mem_4w, mem_w4) = translated(&body_memory, 128, false, true);
        assert_eq!(mem_w4, 0, "MEMORY s_load_dword 128t: {mem_4w:?}");
        assert!(
            mem_4w.iter().any(|&(_, nu)| nu),
            "MEMORY s_load_dword must be excluded from wave_uniform on 128t: {mem_4w:?}"
        );
        let (mem_1w, mem_w1) = translated(&body_memory, 32, false, true);
        assert!(mem_w1 >= 1, "MEMORY s_load_dword must widen on 32t: {mem_1w:?}");

        // 3. `s_buffer_load_dword` from `ResourceType::Srv` (no-glc uniform, glc rejected) vs
        //    `ResourceType::Uav` (rejected even without glc).
        let run_sbuf = |kind: ResourceType, glc: bool, threads: u32| -> (Vec<(bool, bool)>, usize) {
            let mut load = vec![s_mov_b32(23, 128 + 32)];
            load.extend_from_slice(&s_load_dwordx4_at(24, 4, 23));
            load.extend_from_slice(&s_buffer_load_dword(16, 24, glc));
            let body = wrap_branch_on_s16(&load);
            let mut words = vec![s_mov_b32(5, 0x80)];
            words.extend_from_slice(&s_load_dwordx4(8, 4));
            words.extend_from_slice(&body);
            words.extend_from_slice(&buffer_store_dword(0, 8, 0));
            words.push(S_ENDPGM);
            let native = NativeProgram {
                stage: HwStage::Cs,
                wave64: false,
                vgprs: 8,
                layout: vec![
                    RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
                    RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 4, slot: 1 },
                ],
                used: vec![
                    UsedResource { kind: ResourceType::Uav, root: RootType::Table, table_offset_dwords: 0, lower_bound: 0, stride: 0, dwords: 4, user_data: 4, slot: 1 },
                    UsedResource { kind, root: RootType::Table, table_offset_dwords: 8, lower_bound: 1, stride: 0, dwords: 4, user_data: 4, slot: 1 },
                ],
                io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [threads, 1, 1] }),
                code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
            };
            let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
            let st = structure::structure(&p).expect("structure");
            let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
            let io = io::raise(&p, &native).expect("io::raise");
            let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
            super::super::shader::HEAP_HANDLES.with(|h| h.borrow_mut().clear());
            super::super::WIDENED.set(0);
            let shader = super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit");
            if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
                let mut copy = shader.dxil.clone();
                v.validate(&mut copy).expect("DXIL validation failed");
            }
            (super::super::shader::HEAP_HANDLES.with(|h| h.take()), super::super::WIDENED.get())
        };

        for threads in [32, 128] {
            let (srv_h, srv_w) = run_sbuf(ResourceType::Srv, false, threads);
            assert_eq!(srv_w, 0, "SRV s_buffer_load no-glc {threads}t: {srv_h:?}");
            assert!(all_uniform(&srv_h), "SRV s_buffer_load no-glc {threads}t: {srv_h:?}");
        }
        let (srv_glc_h, srv_glc_w) = run_sbuf(ResourceType::Srv, true, 128);
        assert_eq!(srv_glc_w, 0, "SRV s_buffer_load glc 128t: {srv_glc_h:?}");
        assert!(
            srv_glc_h.iter().any(|&(_, nu)| nu),
            "SRV s_buffer_load with glc must fail closed on 128t: {srv_glc_h:?}"
        );
        let (uav_4w, uav_w4) = run_sbuf(ResourceType::Uav, false, 128);
        assert_eq!(uav_w4, 0, "UAV s_buffer_load 128t: {uav_4w:?}");
        assert!(
            uav_4w.iter().any(|&(_, nu)| nu),
            "UAV s_buffer_load must be excluded from wave_uniform on 128t: {uav_4w:?}"
        );
        let (uav_1w, uav_w1) = run_sbuf(ResourceType::Uav, false, 32);
        assert!(uav_w1 >= 1, "UAV s_buffer_load must widen on 32t: {uav_1w:?}");
    }

    /// A one-group console compute program of 32 threads (wave32) with two raw buffer views in
    /// its table, at table bytes 0 and 32 (`s4` the table, `s0..s3` root constants): `s[8:11]`
    /// holds the first view's descriptor, then `body` runs. Translated as `emit` does, and
    /// validated where `dxil.dll` is.
    fn build_two_view_cs(body: &[u32]) -> HostShader {
        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        words.extend_from_slice(body);
        words.push(S_ENDPGM);
        let used = |at: u32| UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: at,
            lower_bound: at / 8,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        };
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 8,
            layout: vec![
                RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
                RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 4, slot: 1 },
            ],
            used: vec![used(0), used(8)],
            io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [32, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        // (as `emit` translates it, its retries included)
        let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
        let shader = super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit");
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
        shader
    }

    /// A device as [`device`] makes it, with the debug layer and GPU-based validation on when
    /// `XIAOHU_TEST_GBV` is set: then an error if either cannot be turned on or the device has no
    /// info queue (no debug layer on it), rather than a device without them.
    fn checked_device(warp: bool) -> Result<Host, String> {
        let gbv = std::env::var_os("XIAOHU_TEST_GBV").is_some();
        if gbv {
            // SAFETY: a plain D3D12 call with a valid out pointer, before any device is made.
            unsafe {
                let mut debug: Option<ID3D12Debug1> = None;
                D3D12GetDebugInterface(&mut debug)
                    .map_err(|e| format!("XIAOHU_TEST_GBV: no debug interface: {}", e.message()))?;
                let d = debug.ok_or("XIAOHU_TEST_GBV: no ID3D12Debug1 for GPU-based validation")?;
                d.EnableDebugLayer();
                d.SetEnableGPUBasedValidation(true);
            }
        }
        let host = device(warp)?;
        if gbv {
            host.device
                .cast::<ID3D12InfoQueue>()
                .map_err(|e| format!("XIAOHU_TEST_GBV: the device has no info queue: {}", e.message()))?;
        }
        Ok(host)
    }

    /// Forgets the debug layer's stored messages on `host`'s device.
    fn clear_debug_messages(host: &Host) {
        if let Ok(queue) = host.device.cast::<ID3D12InfoQueue>() {
            // SAFETY: a plain call on a live info queue.
            unsafe { queue.ClearStoredMessages() };
        }
    }

    /// The debug layer's stored messages on `host`'s device (none without it), each with its
    /// severity (`D3D12_MESSAGE_SEVERITY`: 0 corruption, 1 error, 2 warning, 3 info, 4 message).
    /// An error if the device has no info queue (no debug layer).
    fn debug_messages(host: &Host) -> Result<Vec<(i32, String)>, String> {
        let queue = host.device.cast::<ID3D12InfoQueue>().map_err(|e| format!("no info queue: {}", e.message()))?;
        let mut out = Vec::new();
        // SAFETY: the message is read into a buffer of the length the queue reports.
        unsafe {
            for i in 0..queue.GetNumStoredMessages() {
                let mut len = 0usize;
                let _ = queue.GetMessage(i, None, &mut len);
                let mut buffer = vec![0u64; len.div_ceil(8)];
                let m = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if queue.GetMessage(i, Some(m), &mut len).is_ok() {
                    let m = &*m;
                    let b = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength.saturating_sub(1));
                    out.push((m.Severity.0, String::from_utf8_lossy(b).into_owned()));
                }
            }
        }
        Ok(out)
    }

    /// Runs `shader` (from [`build_two_view_cs`]) as one group of 32 threads on `host`, the
    /// table's first view the raw buffer view of bytes 0..256 of a buffer (heap slot 0), the
    /// second that of bytes 256..512 (slot 1); the table's list (t252) names them. The buffer's
    /// 128 dwords after the run.
    fn run_two_views(host: &Host, shader: &HostShader) -> Result<Vec<u32>, String> {
        let (root, pso) = host.compute_pipeline(shader)?;
        let device = &host.device;
        // SAFETY: D3D12 calls on live objects with valid descriptions; the list's resources
        // outlive its execution (waited for below).
        unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .map_err(|e| e.to_string())?;
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(|e| e.to_string())?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).map_err(|e| e.to_string())?;
            let target = buffer(device, 512, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
            let zeros = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
            let back = buffer(device, 512, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 2,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| e.to_string())?;
            // (the root signature indexes the sampler heap too: one must be bound)
            let samplers: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
                    NumDescriptors: 1,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| e.to_string())?;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let cpu = heap.GetCPUDescriptorHandleForHeapStart();
            for k in 0..2u64 {
                let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            FirstElement: 64 * k,
                            NumElements: 64,
                            Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + k as usize * step };
                device.CreateUnorderedAccessView(&target, None, Some(&uav), at);
            }
            // the table's list: the descriptor at table byte b is the view at the slot in dword b / 32
            const LIST: [u32; 2] = [0, 1];
            let lists = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
            let mut p = std::ptr::null_mut();
            lists.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            std::ptr::write_bytes(p.cast::<u8>(), 0, 256);
            std::ptr::copy_nonoverlapping(LIST.as_ptr(), p.cast::<u32>(), LIST.len());
            lists.Unmap(0, None);
            list.SetDescriptorHeaps(&[Some(heap.clone()), Some(samplers.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            let mut views: Vec<(u8, u8)> = shader
                .root_cbvs
                .iter()
                .map(|&r| (r, 0))
                .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
                .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
                .collect();
            views.sort_unstable();
            views.dedup();
            let zero_va = zeros.GetGPUVirtualAddress();
            let mut scratch = Vec::new();
            for (k, &(slot, kind)) in views.iter().enumerate() {
                let param = 1 + k as u32;
                match kind {
                    0 => list.SetComputeRootConstantBufferView(param, zero_va),
                    1 if slot == super::super::SLOT_TABLES => list.SetComputeRootShaderResourceView(param, lists.GetGPUVirtualAddress()),
                    1 => list.SetComputeRootShaderResourceView(param, zero_va),
                    _ => {
                        let b = buffer(device, 1 << 16, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
                        list.SetComputeRootUnorderedAccessView(param, b.GetGPUVirtualAddress());
                        scratch.push(b);
                    }
                }
            }
            let dwords = shader.user_data_dwords().max(1) as usize;
            let mut ud = vec![0u32; dwords];
            for u in &shader.user_data {
                ud[u.index as usize] = match (u.root, u.slot) {
                    (RootType::Constants, 0) | (RootType::Table, 1) => 0,
                    (RootType::Other(crate::emit::USER_ZERO), 0) => 0,
                    (RootType::Other(crate::emit::USER_TABLE_WORD), 1) => super::list_word(&LIST, 0, u.dword),
                    other => return Err(format!("unexpected user data {other:?}")),
                };
            }
            list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
            list.Dispatch(1, 1, 1);
            list.ResourceBarrier(&[transition(&target, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.CopyBufferRegion(&back, 0, &target, 0, 512);
            list.Close().map_err(|e| e.to_string())?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(|e| e.to_string())?)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| e.to_string())?;
            queue.Signal(&fence, 1).map_err(|e| e.to_string())?;
            let start = std::time::Instant::now();
            while fence.GetCompletedValue() < 1 {
                if let Err(e) = device.GetDeviceRemovedReason() {
                    return Err(format!("device removed: {e}"));
                }
                if start.elapsed().as_secs() > 60 {
                    return Err("the dispatch did not complete".to_owned());
                }
                std::thread::yield_now();
            }
            let mut p = std::ptr::null_mut();
            back.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
            let out = std::slice::from_raw_parts(p.cast::<u32>(), 128).to_vec();
            back.Unmap(0, None);
            Ok(out)
        }
    }

    /// Lanes 0..7 of a wave of 32 load the table's second descriptor in a region the others
    /// skip (`s_and_saveexec` of `v_cmp_gt_u32 8, v0`, `s_cbranch_execz`), and after the join
    /// every lane stores 1 at byte `4 * (lane + 1)` through `s[8:11]`. On the console the
    /// region's scalar load runs once for the wave, so every lane stores through the second
    /// view. Per backend (hardware, WARP): the view each lane stored through. With
    /// `XIAOHU_TEST_GBV` (the debug layer and GPU-based validation) the hardware backend must run
    /// and the debug layer must report no corruption, error or warning; WARP may refuse the
    /// console's wave size.
    #[test]
    fn lanes_that_skipped_a_region_store_through_the_descriptor_it_loaded() {
        let gbv = std::env::var_os("XIAOHU_TEST_GBV").is_some();
        const VCC_LO: u32 = 106;
        const EXEC_LO: u32 = 126;
        let body = [
            // v_cmp_gt_u32 vcc_lo, 8, v0
            0x7C00_0000 | 0xC4 << 17 | (128 + 8),
            // s_mov_b32 s13, 32
            s_mov_b32(13, 128 + 32),
            // s_and_saveexec_b32 s20, vcc_lo
            0xBE80_0000 | 20 << 16 | 0x3C << 8 | VCC_LO,
            // s_cbranch_execz over the load
            0xBF80_0000 | 8 << 16 | 2,
            // s_load_dwordx4 s[8:11], s[4:5], s13 (the table's second descriptor)
            s_load_dwordx4_at(8, 4, 13)[0],
            s_load_dwordx4_at(8, 4, 13)[1],
            // s_or_b32 exec_lo, exec_lo, s20
            0x8000_0000 | 0x10 << 23 | EXEC_LO << 16 | 20 << 8 | EXEC_LO,
            // v_lshlrev_b32 v1, 2, v0; v_add_nc_u32 v1, 4, v1; v_mov_b32 v2, 1
            0x1A << 25 | 1 << 17 | (128 + 2), // (vsrc1 v0: 0 in bits 9..17)
            0x25 << 25 | 1 << 17 | 1 << 9 | (128 + 4),
            vop1(0x001, 2, 128 + 1),
            // buffer_store_dword v2, v1, s[8:11], 0 offen
            0x38 << 26 | 0x1C << 18 | 1 << 12,
            0x80 << 24 | (8 >> 2) << 16 | 2 << 8 | 1,
        ];
        let shader = build_two_view_cs(&body);
        // With list words in the user data (`XIAOHU_USER_TABLE_WORDS`) the region's load, at a
        // fixed entry (1, byte 32), takes its view's word from there: the harness writes it from
        // the list, and the lanes must find the same view through it.
        if lower::user_table_words() {
            let words: Vec<_> = shader
                .user_data
                .iter()
                .filter(|u| u.root == RootType::Other(crate::emit::USER_TABLE_WORD))
                .map(|u| (u.slot, u.dword))
                .collect();
            assert!(words.contains(&(1, 1)), "the region's load takes a list word: {:?}", shader.user_data);
        }
        let mut wrong = Vec::new();
        let mut ran = Vec::new();
        let mut skipped = Vec::new();
        for (backend, warp) in [("hardware", false), ("WARP", true)] {
            let _one = super::super::host::GPU_TEST_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let host = match checked_device(warp) {
                Ok(host) => host,
                Err(e) => {
                    eprintln!("{backend}: no device: {e}");
                    skipped.push(format!("{backend}: no device: {e}"));
                    continue;
                }
            };
            // (what the debug layer said of making the device, such as CheckFeatureSupport being
            // superseded under the Agility SDK, is not this program's)
            clear_debug_messages(&host);
            // (WARP's waves are not of 32 lanes: a pipeline that keeps the console's wave of 32
            // is refused there)
            if let Err(e) = host.compute_pipeline(&shader) {
                eprintln!("{backend}: no pipeline: {e}");
                skipped.push(format!("{backend}: no pipeline: {e}"));
                continue;
            }
            let got = run_two_views(&host, &shader);
            let messages = match debug_messages(&host) {
                Ok(messages) => messages,
                Err(e) if gbv => panic!("{backend}: XIAOHU_TEST_GBV: {e}"),
                Err(_) => Vec::new(),
            };
            for (severity, m) in messages {
                eprintln!("{backend} debug layer ({severity}): {m}");
                if gbv && severity <= 2 {
                    wrong.push(format!("{backend}: debug layer message of severity {severity}: {m}"));
                }
            }
            ran.push(backend);
            let words = match got {
                Ok(words) => words,
                Err(e) => panic!("{backend}: {e}"),
            };
            let by: Vec<char> = (0..32)
                .map(|lane| match (words[lane + 1], words[64 + lane + 1]) {
                    (0, 1) => 'B',
                    (1, 0) => 'A',
                    (0, 0) => '-',
                    _ => '?',
                })
                .collect();
            let by: String = by.into_iter().collect();
            eprintln!("{backend}: lanes 0..31 stored through {by}");
            if by != "B".repeat(32) {
                wrong.push(format!("{backend}: a lane that skipped the region stored through another view: {by}"));
            }
        }
        if gbv {
            assert!(ran.contains(&"hardware"), "XIAOHU_TEST_GBV: the hardware backend did not run ({})", skipped.join("; "));
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// [`lanes_that_skipped_a_region_store_through_the_descriptor_it_loaded`] with the dense
    /// layout and list words in the user data, whatever the environment says: a list word that
    /// is not zero (the second view's slot) read from the root constants on the GPU.
    #[test]
    fn lanes_that_skipped_a_region_store_through_the_list_word_it_loaded() {
        lower::with_user_data_layout(true, true, lanes_that_skipped_a_region_store_through_the_descriptor_it_loaded);
    }

    /// Reference CPU model of the console's f32 -> f16 conversion (RTZ or RTNE),
    /// as `Lower::f16_bits` emits it.
    pub(in crate::emit) fn ref_f16_bits(x: u32, rtz: bool) -> u32 {
        let sign = (x >> 16) & 0x8000;
        let a = x & 0x7FFF_FFFF;
        let infinity = 0x7F80_0000u32;
        if a > infinity {
            return sign | 0x7E00 | ((a >> 13) & 0x3FF);
        }
        if a == infinity {
            return sign | 0x7C00;
        }
        let min_normal = 0x3880_0000u32;
        if a < min_normal {
            let e = a >> 23;
            let s = 126u32.wrapping_sub(e).min(31);
            let mant = if e == 0 { 0 } else { (a & 0x7F_FFFF) | 0x80_0000 };
            let q = mant >> s;
            let den = if rtz {
                q
            } else {
                let s1 = s.wrapping_sub(1);
                let half = (mant >> s1) & 1;
                let below = (1u32 << s1).wrapping_sub(1);
                let rest = u32::from((mant & below) != 0);
                let lsb = q & 1;
                q + (half & (rest | lsb))
            };
            return sign | den;
        }
        let rebased = a.wrapping_sub(0x3800_0000);
        let normal = if rtz {
            rebased >> 13
        } else {
            let lsb = (rebased >> 13) & 1;
            (rebased.wrapping_add(0xFFF).wrapping_add(lsb)) >> 13
        };
        let big = if rtz { 0x7BFF } else { 0x7C00 };
        let r = if normal >= 0x7C00 { big } else { normal };
        sign | r
    }

    /// `XIAOHU_HOST_F32TOF16` reaches the narrowings toward zero only, and keeps constants on the
    /// integer code; off, the DXIL is the default's.
    #[test]
    fn host_f32tof16_converts_toward_zero_only_and_never_a_constant() {
        let built = |on: bool, body: &[u32]| super::super::shader::recording(|| lower::with_host_f32tof16(on, || build_valu_cs(body)));
        let conversions = |ops: &[String]| ops.iter().filter(|o| *o == "legacyF32ToF16").count();
        // `v_cvt_pkrtz_f16_f32 v0, v1, v2`; the same with the inline constant 0.5 as src0;
        // `v_cvt_f16_f32 v0, v1`, to nearest even.
        let pk = [host_float_tests::vop2(0x2F, 0, 2, vgpr(1))];
        let half_constant = [host_float_tests::vop2(0x2F, 0, 2, 240)];
        let nearest = [vop1(0x00A, 0, vgpr(1))];
        let (on, on_ops) = built(true, &pk);
        validate_dxil(&on.dxil, "v_cvt_pkrtz_f16_f32 by legacyF32ToF16");
        assert_eq!(conversions(&on_ops), 2);
        let (off, off_ops) = built(false, &pk);
        assert_eq!(conversions(&off_ops), 0);
        assert_eq!(off.dxil, build_valu_cs(&pk).dxil, "the switch is off by default");
        assert_ne!(off.dxil, on.dxil);
        assert_eq!(conversions(&built(true, &half_constant).1), 1, "a constant stays on the integer code");
        let (rne, rne_ops) = built(true, &nearest);
        assert_eq!(conversions(&rne_ops), 0, "to nearest even never uses the host's conversion");
        assert_eq!(rne.dxil, build_valu_cs(&nearest).dxil);
    }

    /// With the host's conversion, `v_cvt_pkrtz_f16_f32` still gives the console's bits, on each
    /// backend whose conversion passes the check at start (`fp16_probe::check_f32tof16`): past
    /// the largest half the largest half (the high bits of 16-bit HDR colour), denormal halves,
    /// signed zeros, and NaN payloads, each half on its own.
    #[test]
    fn host_f32tof16_packs_the_console_bits_where_the_device_passes_the_check() {
        let edge: &[u32] = &[
            0x0000_0000, 0x8000_0000, 0x0000_0001, 0x8000_0001, 0x3300_0000, 0x3380_0000, 0x33C0_0000, 0x387F_FFFF,
            0x3880_0000, 0x3F7F_FFFF, 0x3F80_0000, 0xBF80_3000, 0x3EAA_AAAB, 0x477F_E000, 0x477F_EF00, 0x477F_F000,
            0x4780_0000, 0xC780_0000, 0x5015_02F9, 0xD015_02F9, 0x7F7F_FFFF, 0x7F80_0000, 0xFF80_0000, 0x7FC0_0000,
            0xFFC0_0001, 0x7F80_0001, 0x7FBF_E000,
        ];
        // Each value against another, so a high half spoiled by the low one shows.
        let cases: Vec<[u32; 4]> = edge.iter().zip(edge.iter().rev()).map(|(&x, &y)| [x, y, 0, 0]).collect();
        let shader = lower::with_host_f32tof16(true, || build_valu_cs(&[host_float_tests::vop2(0x2F, 0, 2, vgpr(1))]));
        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        run_on_capable_backends(device, |label, host| {
            if let Err(why) = super::super::fp16_probe::check_f32tof16(&host.device, None) {
                eprintln!("{label}: its f32tof16 fails the check ({why}); the conversion is not used there");
                return Ok(());
            }
            let got = run(host, &shader, &cases, None)?;
            for (&[x, y, ..], got) in cases.iter().zip(got) {
                let want = ref_f16_bits(x, true) | ref_f16_bits(y, true) << 16;
                if got != want {
                    return Err(format!("pkrtz({x:#010x}, {y:#010x}): got {got:#010x}, want {want:#010x}"));
                }
            }
            Ok(())
        })
        .unwrap_or_else(|e| panic!("{e}"));
    }

    /// `v_mul_legacy_f32`, `v_mac_legacy_f32` and `v_mad_legacy_f32` with a zero factor:
    /// the product is +0 whatever the other factor (infinite, NaN) and whatever the signs,
    /// so a -0 accumulator gives +0 back, with and without `XIAOHU_HOST_FLOAT`'s bits. A
    /// plain product gives NaN for each of the first and -0 for each of the second.
    #[test]
    fn legacy_products_of_a_zero_factor_are_plus_zero_in_every_form() {
        let (p0, n0) = (0.0f32.to_bits(), (-0.0f32).to_bits());
        let (inf, ninf) = (f32::INFINITY.to_bits(), f32::NEG_INFINITY.to_bits());
        let (nan, nnan) = (0x7FC0_0000, 0xFFC0_0001);
        let f = |x: f32| x.to_bits();
        // v0 = v1 * v2.
        let mul = [host_float_tests::vop2(0x07, 0, 2, vgpr(1))];
        let mul_cases = [
            ([p0, inf, 0, 0], p0),
            ([n0, inf, 0, 0], p0),
            ([ninf, n0, 0, 0], p0),
            ([p0, nan, 0, 0], p0),
            ([nnan, n0, 0, 0], p0),
            ([f(-3.0), p0, 0, 0], p0),
            ([f(3.0), n0, 0, 0], p0),
            ([n0, n0, 0, 0], p0),
            ([f(-3.0), f(2.0), 0, 0], f(-6.0)),
            ([inf, f(-2.0), 0, 0], ninf),
        ];
        // v0 = v3, then v0 += v1 * v2 (`v_mac_legacy_f32`); v0 = v1 * v2 + v3 (`v_mad_legacy_f32`).
        let mac = [vop1(0x01, 0, vgpr(3)), host_float_tests::vop2(0x06, 0, 2, vgpr(1))];
        let mad = vop3(0x140, 0, vgpr(1), vgpr(2), vgpr(3));
        let add_cases = [
            ([p0, inf, n0, 0], p0),
            ([ninf, n0, n0, 0], p0),
            ([f(-3.0), p0, n0, 0], p0),
            ([n0, f(3.0), n0, 0], p0),
            ([nan, p0, f(2.0), 0], f(2.0)),
            ([n0, nnan, f(-1.0), 0], f(-1.0)),
            ([f(2.0), f(3.0), f(1.0), 0], f(7.0)),
        ];
        for bits in [0, 7] {
            for (what, body, cases) in [
                ("v_mul_legacy_f32", &mul[..], &mul_cases[..]),
                ("v_mac_legacy_f32", &mac[..], &add_cases[..]),
                ("v_mad_legacy_f32", &mad[..], &add_cases[..]),
            ] {
                let inputs: Vec<[u32; 4]> = cases.iter().map(|&(case, _)| case).collect();
                for (backend, got) in host_float_tests::eval_shader(bits, body, &inputs) {
                    for (&(case, want), g) in cases.iter().zip(got) {
                        assert_eq!(
                            g, want,
                            "{backend} XIAOHU_HOST_FLOAT={bits} {what} {case:x?}: got {g:#010x}, want {want:#010x}"
                        );
                    }
                }
            }
        }
    }

    /// `XIAOHU_IEEE_MUL` and `XIAOHU_IEEE_MUL_KEEP` change no legacy multiply: the tests of
    /// their zero products pass, in a process of their own, with every program asked for
    /// a plain product (the switches are read from the environment).
    #[test]
    fn ieee_mul_switches_leave_legacy_products_as_the_console_gives_them() {
        const TESTS: [&str; 1] = [
            "emit::buffer_tests::gpu::legacy_products_of_a_zero_factor_are_plus_zero_in_every_form",
        ];
        // Outside a program's translation the hash is 0, which the list names.
        for switches in [
            &[("XIAOHU_IEEE_MUL", "1")][..],
            &[("XIAOHU_IEEE_MUL", "0x0,191ecaed66eea3b1"), ("XIAOHU_IEEE_MUL_KEEP", "c4183d3cbee28e8e")][..],
        ] {
            let mut cmd = std::process::Command::new(std::env::current_exe().expect("test binary"));
            cmd.arg("--exact").args(TESTS).env_remove("XIAOHU_IEEE_MUL").env_remove("XIAOHU_IEEE_MUL_KEEP");
            cmd.envs(switches.iter().copied());
            let out = cmd.output().expect("run the legacy multiply tests with the switches set");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && stdout.contains("test result: ok. 1 passed;"),
                "{switches:?}: {stdout}{}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    /// MUBUF `buffer_atomic_add` (0x32) or `buffer_atomic_cmpswap` (0x31)
    /// `vdata, vaddr, s[srsrc:srsrc+3], 0 [idxen]`, returning the memory's
    /// value with `glc`.
    const fn buffer_atomic(op: u8, vdata: u8, vaddr: u8, srsrc: u8, idxen: bool, glc: bool) -> [u32; 2] {
        let [w0, w1] = mubuf(op, vdata, vaddr, srsrc, idxen, 0);
        [w0 | (glc as u32) << 14, w1]
    }

    /// A buffer atomic (`op`) through a view picked from the heap, at
    /// element 1 of the slot in root constant 3, or at byte 0 of the
    /// table's raw view (`heap` false): the `dx.op` calls and handles it
    /// emits.
    fn atomic_ops(op: u8, heap: bool) -> Vec<String> {
        // s7 = 0 (the heap's high dword), v5 = 1 (the element), v0 = 7, v1 = 3.
        let mut body = vec![s_mov_b32(7, 0x80), vop1(0x001, 5, 129), vop1(0x001, 0, 135), vop1(0x001, 1, 131)];
        let srsrc = if heap {
            body.extend(s_load_dwordx4_at(12, 6, 3));
            12
        } else {
            8
        };
        body.extend(buffer_atomic(op, 0, 5, srsrc, heap, true));
        let (_, ops) = super::super::shader::recording(|| build_cs(&body, heap));
        ops
    }

    fn after<'a>(ops: &'a [String], handle: &str) -> Vec<&'a str> {
        let at = ops.iter().position(|o| o == handle).unwrap_or_else(|| panic!("no {handle} in {ops:?}"));
        ops[at + 1..].iter().map(String::as_str).collect()
    }

    /// An atomic through a view the program picks from the heap is a typed
    /// one at the element where the host's table marks the slot's view as
    /// one of a 32-bit integer format (a typed view on the host, unsigned
    /// or signed as the table says), raw
    /// elsewhere; one through the table's view stays raw alone.
    #[test]
    fn heap_atomics_go_typed_through_integer_views_and_raw_elsewhere() {
        for (op, name) in [(0x32, "atomicBinOp.i32"), (0x31, "atomicCompareExchange.i32")] {
            let ops = atomic_ops(op, true);
            for handle in ["handle 0x100a 0x105", "handle 0x100a 0x104"] {
                let typed = after(&ops, handle);
                assert_eq!(typed.iter().find(|o| o.starts_with("atomic")), Some(&name), "{handle}: {ops:?}");
            }
            assert_eq!(ops.iter().filter(|o| *o == name).count(), 3, "two typed and a raw {name}: {ops:?}");
            assert!(ops.iter().any(|o| o == "handle 0x100b 0x0"), "the raw handle: {ops:?}");

            let ops = atomic_ops(op, false);
            assert!(!ops.iter().any(|o| o.starts_with("handle 0x100a")), "no typed handle: {ops:?}");
            assert_eq!(ops.iter().filter(|o| *o == name).count(), 1, "{ops:?}");
        }
    }

    /// With the Intel form for tables' views (`lower::table_atomics`), an atomic through the
    /// table's view is typed where the host's table marks the slot's view as one of a 32-bit
    /// integer format, as one through a view picked from the heap is everywhere; a program
    /// that picks from the heap is lowered as without the form.
    #[test]
    fn table_atomics_go_typed_through_integer_views_with_the_intel_form() {
        use super::super::lower::{INTEL_TABLE_ATOMICS, TEST_INTEL_FORMS};
        for (op, name) in [(0x32, "atomicBinOp.i32"), (0x31, "atomicCompareExchange.i32")] {
            let was = TEST_INTEL_FORMS.replace(Some(0));
            let (plain_heap, plain_table) = (atomic_ops(op, true), atomic_ops(op, false));
            TEST_INTEL_FORMS.set(Some(INTEL_TABLE_ATOMICS));
            let (heap, table) = (atomic_ops(op, true), atomic_ops(op, false));
            TEST_INTEL_FORMS.set(was);
            assert_eq!(plain_table.iter().filter(|o| *o == name).count(), 1, "{plain_table:?}");
            for handle in ["handle 0x100a 0x105", "handle 0x100a 0x104"] {
                let typed = after(&table, handle);
                assert_eq!(typed.iter().find(|o| o.starts_with("atomic")), Some(&name), "{handle}: {table:?}");
            }
            assert_eq!(table.iter().filter(|o| *o == name).count(), 3, "two typed and a raw {name}: {table:?}");
            assert!(table.iter().any(|o| o == "handle 0x100b 0x0"), "the raw handle: {table:?}");
            assert_eq!(heap.iter().filter(|o| *o == name).count(), plain_heap.iter().filter(|o| *o == name).count());
        }
    }

    /// With `TableAtomicsScope::Exposure` (or a `Named` hash list), typed table atomics are
    /// emitted only for shaders whose hash is in scope; all other shaders stay on the raw path.
    #[test]
    fn table_atomics_scope_limits_typed_branch_to_matching_hashes() {
        use super::super::by_hash;
        use super::super::lower::{TEST_TABLE_ATOMICS_SCOPE, TableAtomicsScope};

        let prev = TEST_TABLE_ATOMICS_SCOPE.with(|s| s.replace(Some(TableAtomicsScope::Exposure)));
        let exposure_ops = {
            let _h = by_hash::enter_hash(0x214c_ae4f_6e1e_f745);
            atomic_ops(0x32, false)
        };
        let other_ops = {
            let _h = by_hash::enter_hash(0x7188_3e40_620a_567a);
            atomic_ops(0x32, false)
        };

        TEST_TABLE_ATOMICS_SCOPE.with(|s| {
            s.replace(Some(TableAtomicsScope::Named(vec![0x7188_3e40_620a_567a])))
        });
        let named_hit = {
            let _h = by_hash::enter_hash(0x7188_3e40_620a_567a);
            atomic_ops(0x32, false)
        };
        let named_miss = {
            let _h = by_hash::enter_hash(0x214c_ae4f_6e1e_f745);
            atomic_ops(0x32, false)
        };
        TEST_TABLE_ATOMICS_SCOPE.with(|s| s.replace(prev));

        assert_eq!(exposure_ops.iter().filter(|o| *o == "atomicBinOp.i32").count(), 3, "{exposure_ops:?}");
        assert!(exposure_ops.iter().any(|o| o == "handle 0x100a 0x105"), "{exposure_ops:?}");
        assert!(exposure_ops.iter().any(|o| o == "handle 0x100a 0x104"), "{exposure_ops:?}");

        assert_eq!(other_ops.iter().filter(|o| *o == "atomicBinOp.i32").count(), 1, "{other_ops:?}");
        assert!(!other_ops.iter().any(|o| o.starts_with("handle 0x100a")), "{other_ops:?}");

        assert_eq!(named_hit.iter().filter(|o| *o == "atomicBinOp.i32").count(), 3, "{named_hit:?}");
        assert_eq!(named_miss.iter().filter(|o| *o == "atomicBinOp.i32").count(), 1, "{named_miss:?}");
    }

    #[test]
    fn scoped_reachability_witness() {
        let plain: Vec<u32> = Vec::new();
        let skip32 = per_lane_skip();
        let skip64 = per_lane_skip64();
        // `v_mbcnt_lo_u32_b32 v1, -1, 0`: crosses 32-lane halves so wave64>32 on a
        // wave32 host enters split-wave lowering and calls `own_bits::find`.
        let cross_half = [0xD765_0001u32, 193 | (128 << 9)];
        let mut saw_own_positive = false;
        for wave64 in [false, true] {
            let skip = if wave64 { &skip64 } else { &skip32 };
            let bodies: [(&str, &[u32]); 3] = [
                ("plain", &plain),
                ("per_lane_skip", skip),
                ("cross_half", &cross_half),
            ];
            for threads in [32u32, 64, 128] {
                for host_wave32 in [false, true] {
                    for (label, body) in bodies {
                        super::super::own_bits::FIND_HITS.set(0);
                        super::super::alike::FIND_HITS.set(0);
                        lower::rayquery::SYNTHETIC_HITS.set(0);
                        let was = lower::TEST_HOST_WAVE32.replace(Some(host_wave32));
                        let _ = build_cs_with(body, false, [threads, 1, 1], wave64, true);
                        lower::TEST_HOST_WAVE32.set(was);

                        let program = NativeProgram {
                            stage: HwStage::Cs,
                            wave64,
                            vgprs: 8,
                            layout: Vec::new(),
                            used: Vec::new(),
                            io: StageIo::Cs(ComputeIo { rsrc2: 0, threads: [threads, 1, 1] }),
                            code: Vec::new(),
                        };
                        let gate13 = super::super::by_hash::tag13_gate(&program, host_wave32);
                        let own_hits = super::super::own_bits::FIND_HITS.get();
                        let alike_hits = super::super::alike::FIND_HITS.get();
                        let syn_hits = lower::rayquery::SYNTHETIC_HITS.get();
                        assert!(
                            own_hits == 0 || gate13,
                            "own_bits ran without tag 13 gate ({label}, wave64={wave64}, threads={threads}, host32={host_wave32})"
                        );
                        if own_hits > 0 {
                            saw_own_positive = true;
                        }
                        assert_eq!(alike_hits, 0, "alike ran for unlisted shader");
                        assert_eq!(syn_hits, 0, "synthetic ran for unlisted shader");
                    }
                }
            }
        }
        assert!(saw_own_positive, "expected at least one wave64>32 on wave32-host case to run own_bits::find");
    }

    /// The console's integer dot product of four signed bytes: `acc` plus the
    /// products of the bytes of `a` and `b`, wrapping at 32 bits.
    fn dot4_i8_reference(a: u32, b: u32, acc: u32) -> u32 {
        let byte = |x: u32, i: u32| i32::from((x >> (8 * i)) as u8 as i8);
        (0..4).fold(acc as i32, |s, i| s.wrapping_add(byte(a, i) * byte(b, i))) as u32
    }

    /// `v_dot4c_i32_i8` (VOP2: the destination is the accumulator) and
    /// `v_dot4_i32_i8` (VOP3P) add the four signed byte products of the two
    /// sources, wrapping at 32 bits: the float form is exact here (the sum
    /// reaches 2^16), including the halves `op_sel`/`op_sel_hi` pick.
    #[test]
    fn integer_dot4_adds_signed_byte_products_with_wraparound() {
        // v_mov_b32 v0, v3; v_dot4c_i32_i8 v0, v1, v2 (VOP2 opcode 0x0D: the
        // destination is the accumulator).
        let dot4c = build_valu_cs(&[vop1(0x001, 0, vgpr(3)), 0x1A00_0501]);
        // v_dot4_i32_i8 v0, v1, v2, v3 (VOP3P opcode 0x16, op_sel_hi:[1,1,1]).
        let dot4 = build_valu_cs(&[0xCC16_4000, 0x1C0E_0501]);
        // The same, op_sel:[0,1,0] op_sel_hi:[1,0,1]: the halves of v2 swapped.
        let swapped = build_valu_cs(&[0xCC16_5000, 0x0C0E_0501]);
        // The same, op_sel_hi:[1,0,1]: the low half of v2 twice.
        let low_twice = build_valu_cs(&[0xCC16_4000, 0x0C0E_0501]);
        let cases: &[[u32; 4]] = &[
            [0x0102_0304, 0x0506_0708, 10, 0],
            [0x80FF_7F01, 0x80FF_7F01, 0, 0],
            [0x7F7F_7F7F, 0x7F7F_7F7F, 0x7FFF_FFFF, 0],
            [0x8080_8080, 0x7F7F_7F7F, 5, 0],
            [0x12F3_C47A, 0xE5D6_0B91, 0xFFFF_FF00, 0],
            // The largest sum, 4 x (-128 x -128) = 2^16, the exactness limit
            // of the float path.
            [0x8080_8080, 0x8080_8080, 0, 0],
            [0x8080_8080, 0x8080_8080, 0x7FFF_FFFF, 0],
            [0x8000_0080, 0x80FF_8001, 0xFFFF_0000, 0],
        ];
        let shaders: [(&str, &HostShader, fn(u32) -> u32); 4] = [
            ("v_dot4c_i32_i8", &dot4c, |b| b),
            ("v_dot4_i32_i8", &dot4, |b| b),
            ("v_dot4_i32_i8 swapped", &swapped, |b| b.rotate_left(16)),
            ("v_dot4_i32_i8 low twice", &low_twice, |b| b & 0xFFFF | b << 16),
        ];
        for (label, shader, src1) in shaders {
            run_cases(shader, cases, |backend, [a, b, acc, _], got| {
                let want = dot4_i8_reference(a, src1(b), acc);
                assert_eq!(
                    got, want,
                    "{backend}: {label}({a:#010x}, {b:#010x}, {acc:#010x}) = {got:#010x}, want {want:#010x}",
                );
            });
        }
    }

    /// `v_cvt_f16_f32` (to nearest even) through the emitter, on the hardware adapter and
    /// WARP: the conversion-free lowering (`lower.rs` `f16_bits_rne`) gives the bits of its
    /// CPU model (which `rne_tests` holds to the bit path) for every f16 tie and its
    /// neighbours over a stride of halves, both signs, the denormal, overflow and FTZ
    /// edges, infinity and NaN payloads.
    #[test]
    fn f16_narrowing_to_nearest_even_matches_its_model_on_the_gpu() {
        let mut inputs = vec![
            0x0000_0000, 0x0000_0001, 0x007F_FFFF, 0x0080_0000, 0x3300_0000, 0x3300_0001,
            0x3380_0000, 0x387F_E000, 0x387F_F000, 0x3880_0000, 0x3F80_0000, 0x477F_E000,
            0x477F_EFFF, 0x477F_F000, 0x4780_0000, 0x7F7F_FFFF, 0x7F80_0000, 0x7F80_0001,
            0x7FC0_0000, 0x7FBF_E000, 0x7FFF_FFFF, 0x7FA0_2000,
        ];
        for h in (0u32..0x7C00).step_by(37).chain([0x3FF, 0x400, 0x7BFF]) {
            // The f32 value of half h and the tie above it, with their f32 neighbours.
            let v = if h < 0x400 {
                (h as f32 * 2f32.powi(-24)).to_bits()
            } else {
                (h & 0x3FF | 0x400) << 13 & 0x7F_FFFF | ((h >> 10) + 112) << 23
            };
            let tie = ((f32::from_bits(v) as f64 + 2f64.powi(((h >> 10).max(1) as i32) - 26)) as f32).to_bits();
            for b in [v, tie] {
                inputs.extend([b.wrapping_sub(1), b, b + 1]);
            }
        }
        let inputs: Vec<u32> = inputs.iter().flat_map(|&x| [x, x | 0x8000_0000]).collect();
        let cases: Vec<[u32; 4]> = inputs.iter().map(|&x| [x, 0, 0, 0]).collect();
        let shader = build_valu_cs(&[vop1(0x0A, 0, vgpr(1))]);
        let mut wrong = Vec::new();
        run_cases(&shader, &cases, |label, [x, ..], got| {
            let want = crate::emit::lower::f16_bits_rne_model(x, false);
            if got & 0xFFFF != want && wrong.len() < 20 {
                wrong.push(format!("{label}: {x:#010x} -> {:#06x}, want {want:#06x}", got & 0xFFFF));
            }
        });
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    /// `v_readfirstlane_b32` after the guard's ballot is already cached (`s_bcnt1_i32_b64 vcc`
    /// first, so the lowering takes the `wave64_ballots` hit, not the paired exchange): the
    /// console lane of the first lane in EXEC, lane 0's value when EXEC is empty in both
    /// 32-lane halves, in the other half's lane only when the lower half has none.
    /// (This tree has no ballot cache: the lowering takes the plain exchange here, so the
    /// test covers the same rewritten select on that path.)
    #[test]
    fn p4_4_wave64_readfirstlane_cached_ballot_exec_halves() {
        let _gpu_lock = super::super::host::GPU_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let sop1 = |op: u32, sdst: u8, src0: u8| -> u32 {
            0xBE80_0000 | (u32::from(sdst) << 16) | (op << 8) | u32::from(src0)
        };
        let sop2 = |op: u32, sdst: u8, src0: u8, src1: u8| -> u32 {
            (2u32 << 30)
                | (op << 23)
                | (u32::from(sdst) << 16)
                | (u32::from(src1) << 8)
                | u32::from(src0)
        };
        let vopc = |op: u32, vsrc1: u8, src0: u16| -> u32 {
            0x7C00_0000 | (op << 17) | (u32::from(vsrc1) << 9) | (u32::from(src0) & 0x1FF)
        };
        // `vcc` = `cmp` of s0 and v0; the count of vcc first (caches the ballot), then the
        // first lane's v0 under that EXEC; result = first | count << 8.
        let body = |cmp: u32| -> Vec<u32> {
            vec![
                vopc(cmp, 0, 0),              // v_cmp_?_u32 vcc, s0, v0
                s_and_saveexec_vcc64(20),     // s_and_saveexec_b64 s[20:21], vcc
                sop1(0x10, 23, 106),          // s_bcnt1_i32_b64 s23, vcc (fills the ballot cache)
                vop1(0x002, 22, vgpr(0)),     // v_readfirstlane_b32 s22, v0 (cache hit)
                sop1(0x04, 126, 20),          // s_mov_b64 exec, s[20:21]
                sop2(0x1E, 23, 23, 128 + 8),  // s_lshl_b32 s23, s23, 8
                sop2(0x10, 22, 22, 23),       // s_or_b32 s22, s22, s23
                vop1(0x001, 0, sgpr(22)),     // v_mov_b32 v0, s22
            ]
        };
        struct ResetWave32(Option<bool>);
        impl Drop for ResetWave32 {
            fn drop(&mut self) {
                lower::TEST_HOST_WAVE32.set(self.0);
            }
        }
        let _wave_reset = ResetWave32(lower::TEST_HOST_WAVE32.replace(Some(true)));
        // s0 <= v0 (0xC3): lanes s0..63; s0 > v0 (0xC4): lanes 0..s0-1.
        let ge = super::super::shader::recording(|| {
            build_cs_with(&body(0xC3), false, [64, 1, 1], true, false)
        })
        .0;
        let lt = super::super::shader::recording(|| {
            build_cs_with(&body(0xC4), false, [64, 1, 1], true, false)
        })
        .0;
        let ge_cases = [[10u32, 0, 0, 0], [40, 0, 0, 0], [64, 0, 0, 0]];
        // both halves: lane 10, 54 lanes; upper half only: lane 40, 24 lanes; none: lane 0
        let ge_expected = [10u32 | (54 << 8), 40 | (24 << 8), 0];
        let lt_cases = [[20u32, 0, 0, 0], [0, 0, 0, 0], [64, 0, 0, 0]];
        // lower half only: lane 0, 20 lanes; none: lane 0, 0 lanes; all: lane 0, 64 lanes
        let lt_expected = [20u32 << 8, 0, 64 << 8];
        let host = match device(false) {
            Ok(h) => h,
            Err(_) => return,
        };
        let mut opts1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        let supports_wave32 = unsafe {
            host.device
                .CheckFeatureSupport(
                    D3D12_FEATURE_D3D12_OPTIONS1,
                    std::ptr::from_mut(&mut opts1).cast(),
                    std::mem::size_of::<D3D12_FEATURE_DATA_D3D12_OPTIONS1>() as u32,
                )
                .is_ok()
        } && opts1.WaveLaneCountMin <= 32
            && opts1.WaveLaneCountMax >= 32;
        if !supports_wave32 {
            return;
        }
        let got = run(&host, &ge, &ge_cases, None).expect("cached readfirstlane, s0 <= v0");
        assert_eq!(got, ge_expected, "cached-ballot readfirstlane, lanes s0..63");
        let got = run(&host, &lt, &lt_cases, None).expect("cached readfirstlane, s0 > v0");
        assert_eq!(got, lt_expected, "cached-ballot readfirstlane, lanes 0..s0");
    }

    #[test]
    fn global_float_atomic_batch_preserves_bits_and_shrinks_cfg() {
        // v[1:2] = page zero, v3 = initial bits, v4 = operand. Alternate
        // min/max with one repeated address to exercise source ordering.
        let build = |separate: bool, wave64: bool| {
            let mut body = Vec::new();
            for off in [4, 8, 12, 16] {
                body.extend(buffer_store_dword(3, 8, off));
            }
            body.push(0xBF8A_0000); // s_barrier
            for (op, off, src) in [(63, 4, 4), (64, 8, 4), (63, 12, 4), (64, 16, 4), (64, 12, 3)] {
                if separate {
                    body.push(vop1(0x001, 4, sgpr(3))); // reload v4 between operations
                }
                body.extend([(0x37 << 26) | (op << 18) | (2 << 14) | off, (125 << 16) | (src << 8) | 1]);
            }
            let mut counts = (0, 0);
            let (shader, ops) = super::super::shader::recording(|| {
                build_cs_full(&body, false, test_cs_io([1, 1, 1]), wave64, false, None, 0, |l| counts = l.blocks_and_phis)
            });
            let sites = ops.iter().filter(|op| *op == "atomicCompareExchange.i32").count();
            assert_eq!(sites, if separate { 5 } else { 1 });
            (shader, counts)
        };
        // Compare raw output words to the scalar DXIL operations on the
        // same backend, including both NaN payloads and signed-zero ties.
        let values = [0, 0x80000000, 0x40400000, 0xc0000000, 0x7f800000,
                      0xff800000, 1, 0x80000001, 0x7fc01234, 0xff801234];
        let cases: Vec<_> = values.into_iter()
            .flat_map(|a| values.into_iter().map(move |b| [0, 0, a, b]))
            .collect();
        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        for wave64 in [false, true] {
            let (single, before) = build(true, wave64);
            let (batch, after) = build(false, wave64);
            assert!(after.0 < before.0 && after.1 < before.1, "{before:?} -> {after:?}");

            run_on_capable_backends(device, |label, host| {
                let expected = run_and_read(host, &single, &cases, None, 5)?;
                let actual = run_and_read(host, &batch, &cases, None, 5)?;
                for ((case, a), b) in cases.iter().zip(expected.chunks_exact(5)).zip(actual.chunks_exact(5)) {
                    assert_eq!(&a[1..], &b[1..], "{label} {case:x?}");
                    if case[2..] == [0x40400000, 0xc0000000] {
                        assert_eq!(&b[1..], &[case[3], case[2], case[2], case[2]]);
                    }
                }
                Ok(())
            }).unwrap();
        }
    }

    #[test]
    fn table_raw_views_take_the_t253_shift_not_the_packed_bits() {
        table_raw_views_shift_from(false);
    }

    /// With shift words (`XIAOHU_SHIFT_WORDS`) the same program takes the shifts of a raw
    /// shader view and of a raw unordered one from bits 28..29 of their list words, and
    /// names no table of shifts.
    #[test]
    fn shift_words_give_table_raw_views_their_shift_without_t253() {
        table_raw_views_shift_from(true);
    }

    fn table_raw_views_shift_from(words_hold_it: bool) {
        use super::super::direct::{DirectBindings, with_direct_bindings};
        // Table at s4 (slot 1): entry 0 = raw SRV, entry 1 = raw UAV.
        // Thread 0 loads dword 0 from the raw SRV and stores it to dword 0 of the raw UAV.
        const fn s_load_dwordx4_off(dst: u8, base: u8, off_bytes: u32) -> [u32; 2] {
            [
                (0x3D << 26) | (0x02 << 18) | ((dst as u32) << 6) | ((base as u32) >> 1),
                (125 << 25) | (off_bytes & 0x1F_FFFF),
            ]
        }
        const fn buffer_load_dword(vdata: u8, srsrc: u8, byte_off: u16) -> [u32; 2] {
            [
                (0x38 << 26) | (0x0C << 18) | (byte_off as u32 & 0xFFF),
                (0x80 << 24) | (((srsrc as u32 >> 2) & 0x1F) << 16) | ((vdata as u32) << 8),
            ]
        }
        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx4_off(8, 4, 0)); // SRV in s[8:11]
        words.extend_from_slice(&s_load_dwordx4_off(12, 4, 32)); // UAV in s[12:15]
        words.extend_from_slice(&buffer_load_dword(2, 8, 0)); // v2 = srv[0]
        words.extend_from_slice(&buffer_store_dword(2, 12, 0)); // uav[0] = v2
        words.push(S_ENDPGM);
        let used = vec![
            UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 1,
            },
            UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 8,
                lower_bound: 1,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 1,
            },
        ];
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 4,
            layout: vec![
                RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
                RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 4, slot: 1 },
            ],
            used,
            io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [32, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };

        let emit = || super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit");
        let shader = if words_hold_it {
            with_direct_bindings(DirectBindings::Off, || lower::with_shift_words(true, emit))
        } else {
            with_direct_bindings(DirectBindings::PhaseA, emit)
        };
        assert!(shader.packed_shifts);
        assert_eq!(
            shader.root_srvs.contains(&super::super::SLOT_SHIFTS),
            !words_hold_it,
            "Phase A tabled raw views must still bind SLOT_SHIFTS (t253): {:?}",
            shader.root_srvs
        );
        if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
            let mut copy = shader.dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }

        // Execute on D3D12 (hardware and/or WARP): put a stale shift in bits 28..29 of the
        // t252 table words and a different real shift in t253, and verify the shader uses t253
        // for both raw SRV (shifts 0, 4, 8, 12) and raw UAV (shift 8 under stale packed 4).
        let run_case = |host: &Host, t252_words: &[u32], t253_words: &[u32]| -> Result<[u32; 4], String> {
            let (root, pso) = host.compute_pipeline(&shader)?;
            let device = &host.device;
            // SAFETY: plain D3D12 test dispatch; all resources outlive execution.
            unsafe {
                let queue: ID3D12CommandQueue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                    .map_err(|e| e.to_string())?;
                let alloc: ID3D12CommandAllocator =
                    device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(|e| e.to_string())?;
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).map_err(|e| e.to_string())?;

                let src = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                let mut p = std::ptr::null_mut();
                src.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
                std::ptr::write_bytes(p.cast::<u8>(), 0, 256);
                let src_data: [u32; 8] = [
                    0x1111_0000, 0x2222_0004, 0x3333_0008, 0x4444_000C,
                    0x5555_0010, 0x6666_0014, 0x7777_0018, 0x8888_001C,
                ];
                std::ptr::copy_nonoverlapping(src_data.as_ptr(), p.cast::<u32>(), src_data.len());
                src.Unmap(0, None);

                let dst = buffer(device, 256, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
                let zero_init = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                zero_init.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
                std::ptr::write_bytes(p.cast::<u8>(), 0, 256);
                zero_init.Unmap(0, None);
                let back = buffer(device, 256, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);

                let lists = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                lists.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
                std::ptr::write_bytes(p.cast::<u8>(), 0, 256);
                std::ptr::copy_nonoverlapping(t252_words.as_ptr(), p.cast::<u32>(), t252_words.len());
                lists.Unmap(0, None);

                let shifts = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                shifts.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
                std::ptr::write_bytes(p.cast::<u8>(), 0, 256);
                std::ptr::copy_nonoverlapping(t253_words.as_ptr(), p.cast::<u32>(), t253_words.len());
                shifts.Unmap(0, None);

                let heap: ID3D12DescriptorHeap = device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 2,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .map_err(|e| e.to_string())?;
                let samplers: ID3D12DescriptorHeap = device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
                        NumDescriptors: 1,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .map_err(|e| e.to_string())?;
                let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
                let cpu = heap.GetCPUDescriptorHandleForHeapStart();

                let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_SRV {
                            FirstElement: 0,
                            NumElements: 64,
                            Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                device.CreateShaderResourceView(&src, Some(&srv), cpu);

                let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            FirstElement: 0,
                            NumElements: 64,
                            Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                device.CreateUnorderedAccessView(
                    &dst,
                    None,
                    Some(&uav),
                    D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + step },
                );

                list.CopyBufferRegion(&dst, 0, &zero_init, 0, 256);
                list.ResourceBarrier(&[transition(&dst, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
                list.SetDescriptorHeaps(&[Some(heap.clone()), Some(samplers.clone())]);
                list.SetComputeRootSignature(&root);
                list.SetPipelineState(&pso);
                let mut views: Vec<(u8, u8)> = shader
                    .root_cbvs
                    .iter()
                    .map(|&r| (r, 0))
                    .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
                    .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
                    .collect();
                views.sort_unstable();
                views.dedup();
                for (k, &(slot, kind)) in views.iter().enumerate() {
                    let param = 1 + k as u32;
                    match kind {
                        1 if slot == super::super::SLOT_TABLES => {
                            list.SetComputeRootShaderResourceView(param, lists.GetGPUVirtualAddress());
                        }
                        1 if slot == super::super::SLOT_SHIFTS => {
                            list.SetComputeRootShaderResourceView(param, shifts.GetGPUVirtualAddress());
                        }
                        _ => return Err(format!("unexpected root view ({slot}, {kind})")),
                    }
                }
                let dwords = shader.user_data_dwords().max(1) as usize;
                let ud = vec![0u32; dwords];
                list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                list.Dispatch(1, 1, 1);
                list.ResourceBarrier(&[transition(&dst, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                list.CopyBufferRegion(&back, 0, &dst, 0, 256);
                list.Close().map_err(|e| e.to_string())?;
                queue.ExecuteCommandLists(&[Some(list.cast().map_err(|e| e.to_string())?)]);
                let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| e.to_string())?;
                queue.Signal(&fence, 1).map_err(|e| e.to_string())?;
                let start = std::time::Instant::now();
                while fence.GetCompletedValue() < 1 {
                    if let Err(e) = device.GetDeviceRemovedReason() {
                        return Err(format!("device removed: {e}"));
                    }
                    if start.elapsed().as_secs() > 60 {
                        return Err("the dispatch did not complete".to_owned());
                    }
                    std::thread::yield_now();
                }
                let mut out = [0u32; 4];
                back.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
                std::ptr::copy_nonoverlapping(p.cast::<u32>(), out.as_mut_ptr(), 4);
                back.Unmap(0, None);
                Ok(out)
            }
        };

        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if words_hold_it {
            run_on_capable_backends(device, |label, host| {
                for (k, want) in [0x1111_0000u32, 0x2222_0004, 0x3333_0008, 0x4444_000C].into_iter().enumerate() {
                    // (dword 0 of the view goes to the dword of the target its shift names)
                    for to in 0..4u32 {
                        let out = run_case(host, &[(k as u32) << 28, to << 28 | 1], &[])?;
                        let mut wants = [0u32; 4];
                        wants[to as usize] = want;
                        assert_eq!(out, wants, "{label}: raw SRV shift {}, raw UAV shift {}", 4 * k, 4 * to);
                    }
                }
                Ok(())
            })
            .unwrap();
            return;
        }
        run_on_capable_backends(device, |label, host| {
            // Raw SRV shifts 0, 4, 8, 12 from t253 under a stale packed shift in t252 bits 28..29.
            for (shift, want) in [
                (0u32, 0x1111_0000u32),
                (4, 0x2222_0004),
                (8, 0x3333_0008),
                (12, 0x4444_000C),
            ] {
                let stale = (shift + 4) % 16;
                let word = ((stale >> 2) << 28) | 0;
                let out = run_case(host, &[word, 1], &[shift, 0, 12, 12])?;
                assert_eq!(out[0], want, "{label}: raw SRV shift={shift} under packed {stale}");
            }
            // Raw UAV shift = 8 from t253 under stale packed 4 (writes byte 8 -> out[2]).
            let out = run_case(host, &[0, (1 << 28) | 1], &[0, 8, 12, 12])?;
            assert_eq!(out[0], 0, "{label}: raw UAV shift=8 must not write byte 0");
            assert_eq!(out[1], 0, "{label}: raw UAV shift=8 must not take stale packed 4");
            assert_eq!(out[2], 0x1111_0000, "{label}: raw UAV shift=8 must write byte 8");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn bytes_in_heap_reads_bytes_place_offsets_for_every_width() {
        use super::super::direct::{DirectBindings, with_direct_bindings};

        const fn s_load_dwordx4_off(dst: u8, base: u8, off_bytes: u32) -> [u32; 2] {
            [
                (0x3D << 26) | (0x02 << 18) | ((dst as u32) << 6) | ((base as u32) >> 1),
                (125 << 25) | (off_bytes & 0x1F_FFFF),
            ]
        }
        const fn smem_buf(op: u32, sdata: u8, sbase: u8, offset: u32) -> [u32; 2] {
            [
                (0x3Du32 << 26) | (op << 18) | ((sdata as u32) << 6) | ((sbase as u32) >> 1),
                (125u32 << 25) | (offset & 0x1F_FFFF),
            ]
        }
        const SRC_DATA: [u32; 8] = [
            0x1111_0000,
            0x2222_0004,
            0x3333_0008,
            0x4444_000C,
            0x5555_0010,
            0x6666_0014,
            0x7777_0018,
            0x8888_001C,
        ];
        let src_dword = |byte: u32| SRC_DATA.get(byte as usize / 4).copied().unwrap_or(0);

        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let heap_slot = super::super::heap_view_slot();
        assert!(heap_slot >= 1, "heap_view_slot must leave slot 0 free for the UAV");

        let emit_reading = |mode: DirectBindings, shift_words: bool, load: &[u32], dwords: u8| -> HostShader {
            let mut words = vec![s_mov_b32(5, 0x80)];
            words.extend_from_slice(&s_load_dwordx4_off(8, 4, 0)); // SRV in s[8:11]
            words.extend_from_slice(&s_load_dwordx4_off(12, 4, 32)); // UAV in s[12:15]
            words.extend_from_slice(load);
            words.extend((0..dwords).flat_map(|k| buffer_store_dword(k, 12, 4 * u16::from(k))));
            words.push(S_ENDPGM);
            let native = NativeProgram {
                stage: HwStage::Cs,
                wave64: false,
                vgprs: 4,
                layout: vec![
                    RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
                    RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 4, slot: 1 },
                ],
                used: vec![
                    UsedResource { kind: ResourceType::Srv, root: RootType::Table, table_offset_dwords: 0, lower_bound: 0, stride: 0, dwords: 4, user_data: 4, slot: 1 },
                    UsedResource { kind: ResourceType::Uav, root: RootType::Table, table_offset_dwords: 8, lower_bound: 1, stride: 0, dwords: 4, user_data: 4, slot: 1 },
                ],
                io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [1, 1, 1] }),
                code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
            };
            let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
            let st = structure::structure(&p).expect("structure");
            let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
            let io = io::raise(&p, &native).expect("io::raise");
            let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };
            let shader = with_direct_bindings(mode, || {
                lower::with_shift_words(shift_words, || {
                    super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit")
                })
            });
            if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
                let mut copy = shader.dxil.clone();
                v.validate(&mut copy).expect("DXIL validation failed");
            }
            shader
        };

        let scalar_x1_load = {
            let mut load = smem_buf(0x08, 16, 8, 0).to_vec();
            load.push(vop1(0x001, 0, sgpr(16)));
            load
        };
        let scalar_x4_load = {
            let mut load = smem_buf(0x0A, 16, 8, 0).to_vec();
            load.extend((0..4u8).map(|k| vop1(0x001, k, sgpr(16 + k))));
            load
        };
        let vector_x4_load = mubuf(0x0E, 0, 0, 8, false, 0).to_vec();
        let narrow_load = [mubuf(0x08, 0, 0, 8, false, 0), mubuf(0x0A, 1, 0, 8, false, 2)].concat();

        let run_case = |host: &Host, shader: &HostShader, word: u32| -> Result<[u32; 4], String> {
            let (root, pso) = host.compute_pipeline(shader)?;
            let device = &host.device;
            // SAFETY: plain D3D12 test dispatch; all resources outlive execution.
            unsafe {
                let queue: ID3D12CommandQueue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                    .map_err(|e| e.to_string())?;
                let alloc: ID3D12CommandAllocator =
                    device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(|e| e.to_string())?;
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).map_err(|e| e.to_string())?;

                let src = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                let mut p = std::ptr::null_mut();
                src.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
                std::ptr::write_bytes(p.cast::<u8>(), 0, 256);
                std::ptr::copy_nonoverlapping(SRC_DATA.as_ptr(), p.cast::<u32>(), SRC_DATA.len());
                src.Unmap(0, None);

                let dst = buffer(device, 256, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
                let zero_init = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                zero_init.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
                std::ptr::write_bytes(p.cast::<u8>(), 0, 256);
                zero_init.Unmap(0, None);
                let back = buffer(device, 256, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);

                let lists = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                lists.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
                std::ptr::write_bytes(p.cast::<u8>(), 0, 256);
                let t252 = [word, 0u32];
                std::ptr::copy_nonoverlapping(t252.as_ptr(), p.cast::<u32>(), t252.len());
                lists.Unmap(0, None);

                let shifts = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                shifts.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
                std::ptr::write_bytes(p.cast::<u8>(), 0, 256);
                let poison_t253 = [0u32, 12, 12, 12];
                std::ptr::copy_nonoverlapping(poison_t253.as_ptr(), p.cast::<u32>(), poison_t253.len());
                shifts.Unmap(0, None);

                let heap: ID3D12DescriptorHeap = device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: heap_slot + 1,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .map_err(|e| e.to_string())?;
                let samplers: ID3D12DescriptorHeap = device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
                        NumDescriptors: 1,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .map_err(|e| e.to_string())?;
                let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
                let cpu = heap.GetCPUDescriptorHandleForHeapStart();

                let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            FirstElement: 0,
                            NumElements: 64,
                            Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                device.CreateUnorderedAccessView(&dst, None, Some(&uav), cpu);

                let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_SRV {
                            FirstElement: 0,
                            NumElements: 64,
                            Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                device.CreateShaderResourceView(
                    &src,
                    Some(&srv),
                    D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + step * heap_slot as usize },
                );

                list.CopyBufferRegion(&dst, 0, &zero_init, 0, 256);
                list.ResourceBarrier(&[transition(&dst, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
                list.SetDescriptorHeaps(&[Some(heap.clone()), Some(samplers.clone())]);
                list.SetComputeRootSignature(&root);
                list.SetPipelineState(&pso);
                let mut views: Vec<(u8, u8)> = shader
                    .root_cbvs
                    .iter()
                    .map(|&r| (r, 0))
                    .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
                    .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
                    .collect();
                views.sort_unstable();
                views.dedup();
                for (k, &(slot, kind)) in views.iter().enumerate() {
                    let param = 1 + k as u32;
                    match kind {
                        1 if slot == super::super::SLOT_TABLES => {
                            list.SetComputeRootShaderResourceView(param, lists.GetGPUVirtualAddress());
                        }
                        1 if slot == super::super::SLOT_SHIFTS => {
                            list.SetComputeRootShaderResourceView(param, shifts.GetGPUVirtualAddress());
                        }
                        _ => return Err(format!("unexpected root view ({slot}, {kind})")),
                    }
                }
                let dwords = shader.user_data_dwords().max(1) as usize;
                let ud = vec![0u32; dwords];
                list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                list.Dispatch(1, 1, 1);
                list.ResourceBarrier(&[transition(&dst, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                list.CopyBufferRegion(&back, 0, &dst, 0, 256);
                list.Close().map_err(|e| e.to_string())?;
                queue.ExecuteCommandLists(&[Some(list.cast().map_err(|e| e.to_string())?)]);
                let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| e.to_string())?;
                queue.Signal(&fence, 1).map_err(|e| e.to_string())?;
                let start = std::time::Instant::now();
                while fence.GetCompletedValue() < 1 {
                    if let Err(e) = device.GetDeviceRemovedReason() {
                        return Err(format!("device removed: {e}"));
                    }
                    if start.elapsed().as_secs() > 60 {
                        return Err("the dispatch did not complete".to_owned());
                    }
                    std::thread::yield_now();
                }
                let mut out = [0u32; 4];
                back.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
                std::ptr::copy_nonoverlapping(p.cast::<u32>(), out.as_mut_ptr(), 4);
                back.Unmap(0, None);
                Ok(out)
            }
        };

        for (mode_name, mode, shift_words) in [
            ("off", DirectBindings::Off, false),
            ("phase_a", DirectBindings::PhaseA, false),
            ("shift_words", DirectBindings::Off, true),
        ] {
            let scalar_x1 = emit_reading(mode, shift_words, &scalar_x1_load, 1);
            let scalar_x4 = emit_reading(mode, shift_words, &scalar_x4_load, 4);
            let vector_x4 = emit_reading(mode, shift_words, &vector_x4_load, 4);
            let narrow = emit_reading(mode, shift_words, &narrow_load, 2);

            run_on_capable_backends(device, |label, host| {
                for (units, place) in [(0u32, 0u32), (0, 1), (0, 2), (0, 3), (1, 0), (1, 1), (1, 3)] {
                    let word = super::super::BYTES_IN_HEAP | (place << 28) | units;
                    let byte = 16 * units + 4 * place;
                    let case = format!("{label} {mode_name} BYTES_IN_HEAP units {units} place {place}");
                    assert_eq!(run_case(host, &scalar_x1, word)?[0], src_dword(byte), "{case}: scalar dword");
                    let want4 = [
                        src_dword(byte),
                        src_dword(byte + 4),
                        src_dword(byte + 8),
                        src_dword(byte + 12),
                    ];
                    assert_eq!(run_case(host, &scalar_x4, word)?, want4, "{case}: scalar dwordx4");
                    assert_eq!(run_case(host, &vector_x4, word)?, want4, "{case}: vector dwordx4");
                    let out = run_case(host, &narrow, word)?;
                    assert_eq!(out[0], src_dword(byte) & 0xFF, "{case}: ubyte at byte 0");
                    assert_eq!(out[1], src_dword(byte) >> 16, "{case}: ushort at byte 2");
                }
                Ok(())
            })
            .unwrap();
        }
    }

    #[test]
    fn dxil_opt_mul_is_bit_exact_on_zero_denorm_inf_and_nan_across_warp_and_gpu() {
        let values: [u32; 12] = [
            0x0000_0000, // +0.0
            0x8000_0000, // -0.0
            0x0000_0001, // +denorm
            0x8000_0001, // -denorm
            0x3f80_0000, // +1.0
            0xbf80_0000, // -1.0
            0x4040_0000, // +3.0
            0xc000_0000, // -2.0
            0x7f80_0000, // +Inf
            0xff80_0000, // -Inf
            0x7fc0_0000, // qNaN
            0x7f80_0001, // sNaN
        ];
        let cases: Vec<[u32; 4]> = values
            .into_iter()
            .flat_map(|a| values.into_iter().map(move |b| [a, b, 0, 0]))
            .collect();

        // 1) Relaxed case: v_mul_legacy_f32_e64 v0, v1, v2 clamp -> saturate(legacy_mul(v1, v2)).
        // DXIL_MUL relaxes the guard because saturate maps +0.0, -0.0, and NaN to +0.0.
        let clamped_body = [
            0xD400_0000 | (0x107 << 16) | (1 << 15) | 0, // v_mul_legacy_f32_e64 v0, v1, v2 clamp
            (u32::from(vgpr(2)) << 9) | u32::from(vgpr(1)),
        ];
        // 2) Preserved case: v_mul_legacy_f32 v0, v1, v2 stored directly (observable raw bits).
        // DXIL_MUL MUST keep the guard so 0 * Inf == +0.0 and 0 * NaN == +0.0 stay bit-exact.
        let raw_body = [
            (0x07 << 25) | (0 << 17) | (2 << 9) | u32::from(vgpr(1)), // v_mul_legacy_f32 v0, v1, v2
        ];

        let build_with = |body: &[u32], mask: u32| -> (HostShader, String) {
            let prev = super::super::TEST_DXIL_OPT.replace(Some(mask));
            let shader = build_valu_cs(body);
            let listing = super::super::shader::LISTING.with(|s| s.take());
            super::super::TEST_DXIL_OPT.set(prev);
            (shader, listing)
        };

        let (clamped_off, clamped_off_ir) = build_with(&clamped_body, 0);
        let (clamped_on, clamped_on_ir) = build_with(&clamped_body, super::super::bitcode::opt::DXIL_MUL);
        assert!(
            clamped_on_ir.matches("Select(").count() < clamped_off_ir.matches("Select(").count(),
            "clamped v_mul_legacy_f32 must relax its select guard under DXIL_MUL:\noff:\n{clamped_off_ir}\non:\n{clamped_on_ir}"
        );

        let (raw_off, raw_off_ir) = build_with(&raw_body, 0);
        let (raw_on, raw_on_ir) = build_with(&raw_body, super::super::bitcode::opt::DXIL_MUL);
        assert_eq!(
            raw_off_ir.matches("Select(").count(),
            raw_on_ir.matches("Select(").count(),
            "raw bit-observed v_mul_legacy_f32 must keep its guard under DXIL_MUL"
        );

        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        run_on_capable_backends(device, |label, host| {
            let exp_clamped = run(host, &clamped_off, &cases, None)?;
            let got_clamped = run(host, &clamped_on, &cases, None)?;
            for ((case, a), b) in cases.iter().zip(&exp_clamped).zip(&got_clamped) {
                assert_eq!(a, b, "{label} clamped mismatch for a={:#010x} b={:#010x}", case[0], case[1]);
            }
            let exp_raw = run(host, &raw_off, &cases, None)?;
            let got_raw = run(host, &raw_on, &cases, None)?;
            for ((case, a), b) in cases.iter().zip(&exp_raw).zip(&got_raw) {
                assert_eq!(a, b, "{label} raw mismatch for a={:#010x} b={:#010x}", case[0], case[1]);
            }
            // Spot-check exact console legacy semantics on 0 * Inf and 0 * NaN.
            let idx_zero_inf = 0 * values.len() + 8;
            let idx_zero_nan = 0 * values.len() + 10;
            assert_eq!(got_raw[idx_zero_inf], 0x0000_0000, "{label}: 0 * Inf must stay +0.0");
            assert_eq!(got_raw[idx_zero_nan], 0x0000_0000, "{label}: 0 * NaN must stay +0.0");
            assert_eq!(got_clamped[idx_zero_inf], 0x0000_0000, "{label}: saturate(0 * Inf) == +0.0");
            assert_eq!(got_clamped[idx_zero_nan], 0x0000_0000, "{label}: saturate(0 * NaN) == +0.0");
            Ok(())
        }).unwrap();
    }

    #[test]
    fn shader_fp_clean_and_known_bits_are_bit_exact_across_warp_and_gpu() {
        let values: [u32; 12] = [
            0x0000_0000, // +0.0
            0x8000_0000, // -0.0
            0x0000_0001, // +denorm
            0x8000_0001, // -denorm
            0x3f80_0000, // +1.0
            0xbf80_0000, // -1.0
            0x3f00_0000, // +0.5
            0x4000_0000, // +2.0
            0x7f80_0000, // +Inf
            0xff80_0000, // -Inf
            0x7fc0_0000, // qNaN
            0x7f80_0001, // sNaN
        ];
        let cases: Vec<[u32; 4]> = values
            .into_iter()
            .flat_map(|a| values.into_iter().map(move |b| [a, b, 0, 0]))
            .collect();

        let vop2 = |op: u32, vdst: u32, src0: u32, vsrc1: u32| (op << 25) | (vdst << 17) | (vsrc1 << 9) | src0;
        let vop3 = |op: u32, vdst: u32, s0: u32, s1: u32, s2: u32| -> [u32; 2] {
            [0xD400_0000 | (op << 16) | vdst, (s2 << 18) | (s1 << 9) | s0]
        };

        // 1) FP_CLEAN: `max(v1, v2)` followed by `med3(v0, 0.5, 2.0)` + `add(v0, 1.0)`.
        //    - `max` zero-sign fixup is elided because `med3(_, 0.5, 2.0)` and `+ 1.0` absorb zero-sign.
        //    - `med3(v0, 0.5, 2.0)` collapses to `FMin(FMax(v0, 0.5), 2.0)` even on NaN/Inf/±0.0/denorm.
        let [m0, m1] = vop3(0x157, 0, u32::from(vgpr(0)), 240, 244); // v_med3_f32 v0, v0, 0.5, 2.0
        let fp_body = [
            vop2(0x10, 0, u32::from(vgpr(1)), 2), // v_max_f32 v0, v1, v2
            m0,
            m1,
            vop2(0x03, 0, 242, 0), // v_add_f32 v0, 1.0, v0
        ];

        // 2) FP_CLEAN observed zero-sign: `max(v1, 0.0)` stored raw -> MUST keep fixup so max(-0, +0) == +0!
        let fp_obs_body = [
            vop2(0x10, 0, 128, 1), // v_max_f32 v0, 0.0, v1
        ];

        // 3) KNOWN_BITS: `(v1 & 15) & 31`, shifted by `(v2 & 7) & 31` -> redundant `& 31` masks elided.
        let kb_body = [
            vop2(0x1b, 3, 143, 1), // v_and_b32 v3, 15, v1
            vop2(0x1b, 3, 159, 3), // v_and_b32 v3, 31, v3 (redundant!)
            vop2(0x1b, 4, 135, 2), // v_and_b32 v4, 7, v2
            vop2(0x1a, 0, u32::from(vgpr(4)), 3), // v_lshlrev_b32 v0, v4, v3 (emits v4 & 31, redundant!)
        ];

        let build_fp = |body: &[u32], on: bool| -> (HostShader, String) {
            super::super::with_shader_fp_clean(on, || {
                let shader = build_valu_cs(body);
                let listing = super::super::shader::LISTING.with(|s| s.take());
                (shader, listing)
            })
        };
        let build_kb = |body: &[u32], on: bool| -> (HostShader, String) {
            super::super::with_shader_known_bits(on, || {
                let shader = build_valu_cs(body);
                let listing = super::super::shader::LISTING.with(|s| s.take());
                (shader, listing)
            })
        };

        let (fp_off, fp_off_ir) = build_fp(&fp_body, false);
        let (fp_on, fp_on_ir) = build_fp(&fp_body, true);
        assert!(
            fp_on_ir.matches("Select(").count() < fp_off_ir.matches("Select(").count(),
            "FP_CLEAN must elide max_min and med3 selects:\noff:\n{fp_off_ir}\non:\n{fp_on_ir}"
        );
        assert!(
            fp_on_ir.lines().count() < fp_off_ir.lines().count(),
            "FP_CLEAN must reduce IR instruction count"
        );

        let (obs_off, obs_off_ir) = build_fp(&fp_obs_body, false);
        let (obs_on, obs_on_ir) = build_fp(&fp_obs_body, true);
        assert_eq!(
            obs_off_ir.matches("Select(").count(),
            obs_on_ir.matches("Select(").count(),
            "observed max(0.0, v1) must keep zero-sign fixup"
        );

        let (kb_off, kb_off_ir) = build_kb(&kb_body, false);
        let (kb_on, kb_on_ir) = build_kb(&kb_body, true);
        assert!(
            kb_on_ir.lines().count() < kb_off_ir.lines().count(),
            "KNOWN_BITS must eliminate redundant masks and bounded buffer clamps:\noff:\n{kb_off_ir}\non:\n{kb_on_ir}"
        );

        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        run_on_capable_backends(device, |label, host| {
            let exp_fp = run(host, &fp_off, &cases, None)?;
            let got_fp = run(host, &fp_on, &cases, None)?;
            for ((case, a), b) in cases.iter().zip(&exp_fp).zip(&got_fp) {
                assert_eq!(a, b, "{label} fp_clean mismatch for a={:#010x} b={:#010x}", case[0], case[1]);
            }
            let exp_obs = run(host, &obs_off, &cases, None)?;
            let got_obs = run(host, &obs_on, &cases, None)?;
            for ((case, a), b) in cases.iter().zip(&exp_obs).zip(&got_obs) {
                assert_eq!(a, b, "{label} fp_obs mismatch for a={:#010x} b={:#010x}", case[0], case[1]);
            }
            let exp_kb = run(host, &kb_off, &cases, None)?;
            let got_kb = run(host, &kb_on, &cases, None)?;
            for ((case, a), b) in cases.iter().zip(&exp_kb).zip(&got_kb) {
                assert_eq!(a, b, "{label} known_bits mismatch for a={:#010x} b={:#010x}", case[0], case[1]);
            }
            Ok(())
        }).unwrap();
    }

    #[test]
    fn shader_fp_class_is_bit_exact_across_warp_and_gpu() {
        // Every class of f32 bit pattern the exponent and NaN tests tell apart,
        // both signs, and the edges between them.
        let values: [u32; 24] = [
            0x0000_0000, // +0.0
            0x8000_0000, // -0.0
            0x0000_0001, // least +subnormal
            0x8000_0001, // least -subnormal
            0x007f_ffff, // greatest +subnormal
            0x807f_ffff, // greatest -subnormal
            0x0080_0000, // least +normal (2^-126)
            0x8080_0000, // least -normal
            0x0080_0001, // just above the least normal
            0x3f80_0000, // +1.0
            0xbf80_0000, // -1.0
            0x4040_0000, // +3.0
            0x7f7f_ffff, // greatest finite
            0xff7f_ffff, // least finite
            0x7f80_0000, // +Inf
            0xff80_0000, // -Inf
            0x7fc0_0000, // qNaN
            0xffc0_0000, // -qNaN
            0x7f80_0001, // sNaN
            0xff80_0001, // -sNaN
            0x7fff_ffff, // NaN, every payload bit
            0x1e3c_ce02, // small normal (squares to a subnormal)
            0x5f00_0000, // 2^63 (squares past the greatest finite)
            0xa000_0000, // -2^-63
        ];
        let cases: Vec<[u32; 4]> = values
            .into_iter()
            .flat_map(|a| values.into_iter().map(move |b| [a, b, 0, 0]))
            .collect();
        let v1 = u32::from(vgpr(1));
        let vop2 = |op: u32, vdst: u32, src0: u32, vsrc1: u32| (op << 25) | (vdst << 17) | (vsrc1 << 9) | src0;
        let vop3 = |op: u32, vdst: u32, s0: u32, s1: u32, s2: u32| -> [u32; 2] {
            [0xD400_0000 | (op << 16) | vdst, (s2 << 18) | (s1 << 9) | s0]
        };
        // 1) Two-sided legacy multiply: v_mul_legacy_f32 v0, v1, v2.
        let mul2 = vec![vop2(0x07, 0, v1, 2)];
        // 2) One-sided legacy multiply by a constant: v_mul_legacy_f32 v0, 2.0 (inline 244), v1.
        let mul1 = vec![vop2(0x07, 0, 244, 1)];
        // 3) Legacy multiply-add: v_mad_legacy_f32 v0, v1, v2, v1.
        let [a0, a1] = vop3(0x140, 0, v1, u32::from(vgpr(2)), v1);
        let mad = vec![a0, a1];
        // 4) Median of three with one constant (NaN guards): v_med3_f32 v0, v1, v2, 1.0.
        let [m0, m1] = vop3(0x157, 0, v1, u32::from(vgpr(2)), 242);
        let med = vec![m0, m1];
        // 5) Greatest of three: v_max3_f32 v0, v1, v2, v1.
        let [x0, x1] = vop3(0x154, 0, v1, u32::from(vgpr(2)), v1);
        let max3 = vec![x0, x1];

        let build = |body: &[u32], on: bool| -> (HostShader, String) {
            super::super::with_shader_fp_class(on, || {
                let shader = build_valu_cs(body);
                let listing = super::super::shader::LISTING.with(|s| s.take());
                (shader, listing)
            })
        };
        let bodies = [("mul2", mul2), ("mul1", mul1), ("mad", mad), ("med3", med), ("max3", max3)];
        let mut built = Vec::new();
        let mut rewritten = 0usize;
        for (name, body) in &bodies {
            let (off, off_ir) = build(body, false);
            let (on, on_ir) = build(body, true);
            let masks = |ir: &str| ir.matches("Int(2139095040)").count() + ir.matches("Int(2147483647)").count();
            assert!(masks(&on_ir) <= masks(&off_ir), "{name}: FP_CLASS must not add integer masks");
            if masks(&on_ir) < masks(&off_ir) {
                rewritten += 1;
                assert!(on_ir.contains("Float(8388608)") || on_ir.contains("Cmp(8,"), "{name}:\n{on_ir}");
            }
            built.push((*name, off, on));
        }
        assert!(rewritten >= 3, "FP_CLASS must rewrite the legacy-multiply guards at least");

        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        run_on_capable_backends(device, |label, host| {
            for (name, off, on) in &built {
                let exp = run(host, off, &cases, None)?;
                let got = run(host, on, &cases, None)?;
                for ((case, a), b) in cases.iter().zip(&exp).zip(&got) {
                    assert_eq!(
                        a, b,
                        "{label} {name}: fp_class mismatch for a={:#010x} b={:#010x}",
                        case[0], case[1]
                    );
                }
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn dxil_opt_wave_fast_skip_is_bit_exact_on_warp_and_gpu() {
        let vop1 = |op: u32, vdst: u32, src0: u32| 0x7E00_0000 | (vdst << 17) | (op << 9) | src0;
        let vop2 = |op: u32, vdst: u32, src0: u32, vsrc1: u32| (op << 25) | (vdst << 17) | (vsrc1 << 9) | src0;
        let vopc = |op: u32, src0: u32, vsrc1: u32| 0x7C00_0000 | (op << 17) | (vsrc1 << 9) | src0;
        // Root constants arrive in v1..v4:
        //   v1 = gate value, v2 = light intensity, v3 = threshold, v4 = fallback.
        //   cond = (v1 > v3); result = cond ? expensive_cone(v2, v3) : v4
        let body = [
            vopc(0x04, u32::from(vgpr(1)), 3),           // v_cmp_gt_f32 vcc, v1, v3
            vop1(0x2E, 5, u32::from(vgpr(2))),           // v_rsq_f32 v5, v2
            vop1(0x33, 6, u32::from(vgpr(5))),           // v_sqrt_f32 v6, v5
            vop1(0x27, 7, u32::from(vgpr(6))),           // v_log_f32 v7, v6
            vop1(0x25, 8, u32::from(vgpr(7))),           // v_exp_f32 v8, v7
            vop2(0x08, 9, u32::from(vgpr(8)), 2),        // v_mul_f32 v9, v8, v2
            vop2(0x03, 10, u32::from(vgpr(9)), 3),       // v_add_f32 v10, v9, v3
            vop2(0x08, 11, u32::from(vgpr(10)), 5),      // v_mul_f32 v11, v10, v5
            vop2(0x03, 12, u32::from(vgpr(11)), 6),      // v_add_f32 v12, v11, v6
            vop2(0x01, 0, u32::from(vgpr(4)), 12),       // v_cndmask_b32 v0, v4, v12 (vcc ? v12 : v4)
        ];

        let build_with = |mask: u32, is_nvidia: bool| -> (HostShader, String) {
            let prev_opt = super::super::TEST_DXIL_OPT.replace(Some(mask));
            let prev_nv = super::super::lower::TEST_HOST_NVIDIA.replace(Some(is_nvidia));
            let shader = build_valu_cs(&body);
            let listing = super::super::shader::LISTING.with(|s| s.take());
            super::super::lower::TEST_HOST_NVIDIA.set(prev_nv);
            super::super::TEST_DXIL_OPT.set(prev_opt);
            (shader, listing)
        };

        let (off_shader, off_ir) = build_with(0, true);
        let (amd_shader, amd_ir) = build_with(super::super::bitcode::opt::DXIL_WAVE, false);
        let (nv_shader, nv_ir) = build_with(super::super::bitcode::opt::DXIL_WAVE, true);

        // Non-NVIDIA must keep `wave` disabled (byte-identical to off).
        assert_eq!(off_shader.dxil, amd_shader.dxil, "wave pass must stay NVIDIA-only");
        assert!(!amd_ir.contains("[Int(113), "));
        // NVIDIA must wrap the cone in dx.op.waveAnyTrue (113).
        assert!(!off_ir.contains("[Int(113), "));
        assert!(
            nv_ir.contains("[Int(113), "),
            "NVIDIA wave pass must emit dx.op.waveAnyTrue(113):\n{nv_ir}"
        );

        let f = |x: f32| x.to_bits();
        let cases: [[u32; 4]; 8] = [
            // All-false (takes waveAnyTrue fast-skip path), including NaN/Inf in unused v2:
            [f(-1.0), 0x7fc0_0000, f(0.0), f(42.0)],
            [f(0.0), 0x7f80_0000, f(0.0), f(-7.5)],
            [0x8000_0000, f(0.0), f(0.0), 0xdead_beef],
            [0x7fc0_0000, f(2.0), f(0.0), f(3.25)],
            // True cases (enters cone_bb and evaluates cone):
            [f(1.0), f(4.0), f(0.0), f(42.0)],
            [f(2.5), f(9.0), f(1.0), f(-1.0)],
            [0x7f80_0000, f(16.0), f(0.0), f(0.0)],
            [f(0.25), f(0.5), f(-0.5), f(1.0)],
        ];

        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        run_on_capable_backends(device, |label, host| {
            let exp = run(host, &off_shader, &cases, None)?;
            let got = run(host, &nv_shader, &cases, None)?;
            for ((case, a), b) in cases.iter().zip(&exp).zip(&got) {
                assert_eq!(a, b, "{label} wave fast-skip mismatch for case={case:08x?}");
            }
            Ok(())
        }).unwrap();
    }

    #[test]
    fn dxil_opt_regs_and_all_are_bit_exact_on_warp_and_gpu() {
        let vop2 = |op: u32, vdst: u32, src0: u32, vsrc1: u32| (op << 25) | (vdst << 17) | (vsrc1 << 9) | src0;
        // Build a long single-block chain where `v5 = v1 + 7` is computed early,
        // 16 independent arithmetic instructions intervene, and `v5` is consumed at the end.
        let mut body = vec![
            vop2(0x25, 5, 128 + 7, 1), // v5 = v1 + 7 (early, long span > 12 -> sunk by DXIL_REGS)
        ];
        // Chain v6..v21 from v2, v3, v4 so there is a >12-instruction span before v5 is used.
        body.push(vop2(0x25, 6, u32::from(vgpr(2)), 3));
        for r in 7..22u8 {
            body.push(vop2(0x1D, u32::from(r), u32::from(vgpr(r - 1)), 4)); // v_xor_b32 vr, v(r-1), v4
            body.push(vop2(0x25, u32::from(r), u32::from(vgpr(r)), 2));     // v_add_nc_u32 vr, vr, v2
        }
        // Final consumer of both v5 and v21.
        body.push(vop2(0x25, 0, u32::from(vgpr(21)), 5)); // v0 = v21 + v5

        let build_with = |mask: u32| -> HostShader {
            let prev_opt = super::super::TEST_DXIL_OPT.replace(Some(mask));
            let prev_nv = super::super::lower::TEST_HOST_NVIDIA.replace(Some(true));
            let shader = build_valu_cs(&body);
            super::super::lower::TEST_HOST_NVIDIA.set(prev_nv);
            super::super::TEST_DXIL_OPT.set(prev_opt);
            shader
        };

        let off_shader = build_with(0);
        let regs_shader = build_with(super::super::bitcode::opt::DXIL_REGS);
        let all_shader = build_with(super::super::bitcode::opt::DXIL_ALL);
        assert_ne!(off_shader.dxil, regs_shader.dxil, "regs pass must reorder long-span pure op");

        let cases: [[u32; 4]; 4] = [
            [0, 1, 2, 3],
            [0x1234_5678, 0x9abc_def0, 0x0fed_cba9, 0x8765_4321],
            [u32::MAX, u32::MAX, 1, 0x8000_0000],
            [42, 17, 99, 13],
        ];
        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        run_on_capable_backends(device, |label, host| {
            let exp = run(host, &off_shader, &cases, None)?;
            let got_regs = run(host, &regs_shader, &cases, None)?;
            let got_all = run(host, &all_shader, &cases, None)?;
            for ((case, a), b) in cases.iter().zip(&exp).zip(&got_regs) {
                assert_eq!(a, b, "{label} regs mismatch for case={case:08x?}");
            }
            for ((case, a), b) in cases.iter().zip(&exp).zip(&got_all) {
                assert_eq!(a, b, "{label} all mismatch for case={case:08x?}");
            }
            Ok(())
        }).unwrap();
    }

    #[test]
    fn neon_t252_switch_parsers_default_off_and_cached() {
        for name in [
            "XIAOHU_T252_ONCE",
            "VICTORY_T252_ONCE",
            "XIAOHU_SHIFT_MAX",
            "VICTORY_SHIFT_MAX",
            "XIAOHU_NATIVE_BFE",
            "VICTORY_NATIVE_BFE",
        ] {
            assert!(
                crate::SWITCHES.contains(&name),
                "{name} must be in xiaohu_shader::SWITCHES for shader cache identity"
            );
        }
        assert!(!super::super::parse_opt_in_flag(None, None));
        assert!(!super::super::parse_opt_in_flag(Some("0"), Some("1")));
        assert!(!super::super::parse_opt_in_flag(Some("off"), Some("on")));
        assert!(super::super::parse_opt_in_flag(Some("1"), None));
        assert!(super::super::parse_opt_in_flag(Some(" true "), None));
        assert!(super::super::parse_opt_in_flag(Some("YES"), None));
        assert!(super::super::parse_opt_in_flag(Some(""), Some("on")));
        assert!(super::super::parse_opt_in_flag(None, Some("1")));
    }

    #[test]
    fn neon_t252_once_hoists_across_branches_and_matches_warp_and_gpu() {
        // s[8:11] is loaded from RootType::Table (s4) in block 0.
        // Branch on s0 == 0:
        //   then arm: store v2 to byte 4 of s[8:11], v0 = v2
        //   else arm: store v3 to byte 8 of s[8:11], v0 = v3
        //   join:     load byte 4 into v5, load byte 8 into v6, v0 = v0 ^ v5 ^ v6
        //             (followed by build_valu_cs's store of v0 to byte 0 of s[8:11])
        const fn s_cmp_eq_u32_zero(src0: u8) -> u32 {
            0xBF00_0000 | (0x06 << 16) | (0x80 << 8) | (src0 as u32)
        }
        const fn s_cbranch_scc0(rel: i16) -> u32 {
            0xBF80_0000 | (0x04 << 16) | (rel as u16 as u32)
        }
        const fn s_branch(rel: i16) -> u32 {
            0xBF80_0000 | (0x02 << 16) | (rel as u16 as u32)
        }
        const fn buffer_load_dword(vdata: u8, srsrc: u8, byte_off: u16) -> [u32; 2] {
            [
                (0x38 << 26) | (0x0C << 18) | (byte_off as u32 & 0xFFF),
                (0x80 << 24) | (((srsrc as u32 >> 2) & 0x1F) << 16) | ((vdata as u32) << 8),
            ]
        }
        let vop2 = |op: u32, vdst: u32, src0: u32, vsrc1: u32| {
            (op << 25) | (vdst << 17) | (vsrc1 << 9) | src0
        };
        let mut body = Vec::new();
        body.push(s_cmp_eq_u32_zero(0)); // scc = (s0 == 0)
        // If s0 != 0 (scc == 0), skip then arm (4 dwords: store(2) + mov(1) + branch(1)).
        body.push(s_cbranch_scc0(4));
        // then arm (4 dwords):
        body.extend_from_slice(&buffer_store_dword(2, 8, 4));
        body.push(vop1(0x001, 0, vgpr(2))); // v0 = v2
        body.push(s_branch(3)); // skip else arm (3 dwords: store(2) + mov(1))
        // else arm (3 dwords):
        body.extend_from_slice(&buffer_store_dword(3, 8, 8));
        body.push(vop1(0x001, 0, vgpr(3))); // v0 = v3
        // join: also read back from s[8:11] in the join block
        body.extend_from_slice(&buffer_load_dword(5, 8, 4));
        body.extend_from_slice(&buffer_load_dword(6, 8, 8));
        body.push(vop2(0x1D, 0, u32::from(vgpr(0)), 5)); // v0 = v0 ^ v5
        body.push(vop2(0x1D, 0, u32::from(vgpr(0)), 6)); // v0 = v0 ^ v6

        let build_with = |on: bool| -> (HostShader, String) {
            super::super::with_t252_once(on, || {
                let shader = build_valu_cs(&body);
                let listing = super::super::shader::LISTING.with(|s| s.take());
                (shader, listing)
            })
        };

        let (off_shader, off_ir) = build_with(false);
        let (on_shader, on_ir) = build_with(true);

        // Off creates a separate handle per use block (then, else, join -> 3);
        // On hoists the t252 read, handle, and t253 shift once to the load's block (-> 1).
        let off_handles = off_ir.matches("[Int(218), ").count();
        let on_handles = on_ir.matches("[Int(218), ").count();
        assert!(
            off_handles >= 3,
            "expected >=3 heap handles without T252_ONCE, got {off_handles}:\n{off_ir}"
        );
        assert_eq!(
            on_handles, 1,
            "expected 1 hoisted heap handle with T252_ONCE, got {on_handles}:\n{on_ir}"
        );
        let off_raw_loads = off_ir.matches("[Int(139), ").count();
        let on_raw_loads = on_ir.matches("[Int(139), ").count();
        assert!(
            on_raw_loads < off_raw_loads,
            "expected fewer rawBufferLoads with T252_ONCE ({on_raw_loads} vs {off_raw_loads}):\noff:\n{off_ir}\non:\n{on_ir}"
        );

        let cases: [[u32; 4]; 4] = [
            [0, 0x1122_3344, 0x5566_7788, 0],
            [1, 0x1122_3344, 0x5566_7788, 0],
            [0, 0xDEAD_BEEF, 0xCAFE_BABE, 0],
            [7, 0x0000_0001, 0x8000_0000, 0],
        ];
        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        run_on_capable_backends(device, |label, host| {
            let exp = run(host, &off_shader, &cases, None)?;
            let got = run(host, &on_shader, &cases, None)?;
            for ((case, a), b) in cases.iter().zip(&exp).zip(&got) {
                assert_eq!(a, b, "{label} T252_ONCE mismatch for case={case:08x?}");
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn neon_t252_shift_max_exact_cpu_model_and_gpu_warp() {
        // Exhaustive edge-case CPU proof for `UMax(off + shift, off)` vs
        // `select(off + shift < shift, off, off + shift)`.
        let shifts: [u32; 16] = [
            0, 1, 2, 4, 8, 12, 16, 31, 32, 64, 0x1000, 0x7FFF_FFFF, 0x8000_0000,
            0xFFFF_FFF0, 0xFFFF_FFFC, 0xFFFF_FFFF,
        ];
        let base_offs: [u32; 19] = [
            0, 1, 2, 3, 4, 8, 12, 16, 31, 32, 0x7FFF_FFC0, 0x7FFF_FFFF, 0x8000_0000,
            0xFFFF_FFF0, 0xFFFF_FFF4, 0xFFFF_FFF8, 0xFFFF_FFFC, 0xFFFF_FFFE, 0xFFFF_FFFF,
        ];
        for &shift in &shifts {
            let wrap_edge = u32::MAX.wrapping_sub(shift);
            let extra = [
                wrap_edge.wrapping_sub(1),
                wrap_edge,
                wrap_edge.wrapping_add(1),
                wrap_edge.wrapping_add(2),
            ];
            for &off in base_offs.iter().chain(&extra) {
                let biased = off.wrapping_add(shift);
                let old = if biased < shift { off } else { biased };
                let new = biased.max(off);
                assert_eq!(old, new, "mismatch for off={off:#010x} shift={shift:#010x}");
            }
        }

        // Shader reading a raw SRV (table entry 0) at dynamic byte offset `v1` (`offen`),
        // writing the result to a raw UAV (table entry 1) at byte 0.
        const fn s_load_dwordx4_off(dst: u8, base: u8, off_bytes: u32) -> [u32; 2] {
            [
                (0x3D << 26) | (0x02 << 18) | ((dst as u32) << 6) | ((base as u32) >> 1),
                (125 << 25) | (off_bytes & 0x1F_FFFF),
            ]
        }
        let buffer_load_offen = |vdata: u8, vaddr: u8, srsrc: u8| -> [u32; 2] {
            [
                (0x38 << 26) | (0x0C << 18) | (1 << 12),
                (0x80 << 24) | (((srsrc as u32 >> 2) & 0x1F) << 16) | ((vdata as u32) << 8) | (vaddr as u32),
            ]
        };
        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx4_off(8, 4, 0)); // SRV in s[8:11]
        words.extend_from_slice(&s_load_dwordx4_off(12, 4, 32)); // UAV in s[12:15]
        words.push(vop1(0x001, 1, sgpr(0))); // v1 = s0 (byte offset)
        words.extend_from_slice(&buffer_load_offen(2, 1, 8)); // v2 = srv[v1]
        words.extend_from_slice(&buffer_store_dword(2, 12, 0)); // uav[0] = v2
        words.push(S_ENDPGM);
        let used = vec![
            UsedResource {
                kind: ResourceType::Srv,
                root: RootType::Table,
                table_offset_dwords: 0,
                lower_bound: 0,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 1,
            },
            UsedResource {
                kind: ResourceType::Uav,
                root: RootType::Table,
                table_offset_dwords: 8,
                lower_bound: 1,
                stride: 0,
                dwords: 4,
                user_data: 4,
                slot: 1,
            },
        ];
        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 4,
            layout: vec![
                RootParam { root: RootType::Constants, table_offset_dwords: 0, sgprs: 4, base_register: 0, user_data: 0, slot: 0 },
                RootParam { root: RootType::Table, table_offset_dwords: 0, sgprs: 1, base_register: 0, user_data: 4, slot: 1 },
            ],
            used,
            io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [1, 1, 1] }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, &native).expect("io::raise");
        let c = crate::dxbc::Container { digest: [0; 16], version: (0, 0), size: 0, parts: Vec::new(), raw: &[] };

        let build_with = |on: bool| -> (HostShader, String) {
            super::super::with_shift_max(on, || {
                let shader = super::super::emit(&c, &native, &p, &st, &io, &res).expect("emit");
                let listing = super::super::shader::LISTING.with(|s| s.take());
                if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
                    let mut copy = shader.dxil.clone();
                    v.validate(&mut copy).expect("DXIL validation failed");
                }
                (shader, listing)
            })
        };

        let (off_shader, off_ir) = build_with(false);
        let (on_shader, on_ir) = build_with(true);

        assert!(!off_ir.contains("[Int(39), "), "UMax must not appear with SHIFT_MAX=0");
        assert!(
            on_ir.contains("[Int(39), "),
            "SHIFT_MAX=1 must emit dx.op.binary.i32 UMax (39):\n{on_ir}"
        );
        assert!(
            on_ir.matches("Select(").count() < off_ir.matches("Select(").count(),
            "SHIFT_MAX=1 must reduce Select count:\noff:\n{off_ir}\non:\n{on_ir}"
        );

        let run_shifted = |host: &Host, shader: &HostShader, byte_off: u32, t253_shift: u32| -> Result<u32, String> {
            let (root, pso) = host.compute_pipeline(shader)?;
            let device = &host.device;
            // SAFETY: self-contained D3D12 test dispatch; all resources outlive execution.
            unsafe {
                let queue: ID3D12CommandQueue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                    .map_err(|e| e.to_string())?;
                let alloc: ID3D12CommandAllocator =
                    device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(|e| e.to_string())?;
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).map_err(|e| e.to_string())?;

                let src = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                let mut ptr = std::ptr::null_mut();
                src.Map(0, None, Some(&mut ptr)).map_err(|e| e.to_string())?;
                let src_data: [u32; 8] = [
                    0x1010_0000, 0x2020_0004, 0x3030_0008, 0x4040_000C,
                    0x5050_0010, 0x6060_0014, 0x7070_0018, 0x8080_001C,
                ];
                std::ptr::write_bytes(ptr.cast::<u8>(), 0, 256);
                std::ptr::copy_nonoverlapping(src_data.as_ptr(), ptr.cast::<u32>(), src_data.len());
                src.Unmap(0, None);

                let dst = buffer(device, 256, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON);
                let back = buffer(device, 256, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
                let lists = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                lists.Map(0, None, Some(&mut ptr)).map_err(|e| e.to_string())?;
                std::ptr::write_bytes(ptr.cast::<u8>(), 0, 256);
                std::ptr::copy_nonoverlapping([0u32, 1u32].as_ptr(), ptr.cast::<u32>(), 2);
                lists.Unmap(0, None);

                let shifts_buf = buffer(device, 256, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
                shifts_buf.Map(0, None, Some(&mut ptr)).map_err(|e| e.to_string())?;
                std::ptr::write_bytes(ptr.cast::<u8>(), 0, 256);
                std::ptr::copy_nonoverlapping([t253_shift, 0u32].as_ptr(), ptr.cast::<u32>(), 2);
                shifts_buf.Unmap(0, None);

                let heap: ID3D12DescriptorHeap = device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 2,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .map_err(|e| e.to_string())?;
                let samplers: ID3D12DescriptorHeap = device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
                        NumDescriptors: 1,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .map_err(|e| e.to_string())?;
                let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
                let cpu = heap.GetCPUDescriptorHandleForHeapStart();
                device.CreateShaderResourceView(
                    &src,
                    Some(&D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: DXGI_FORMAT_R32_TYPELESS,
                        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Buffer: D3D12_BUFFER_SRV {
                                FirstElement: 0,
                                NumElements: 8,
                                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                                ..Default::default()
                            },
                        },
                    }),
                    cpu,
                );
                device.CreateUnorderedAccessView(
                    &dst,
                    None,
                    Some(&D3D12_UNORDERED_ACCESS_VIEW_DESC {
                        Format: DXGI_FORMAT_R32_TYPELESS,
                        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                            Buffer: D3D12_BUFFER_UAV {
                                FirstElement: 0,
                                NumElements: 64,
                                Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                                ..Default::default()
                            },
                        },
                    }),
                    D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr + step },
                );

                list.ResourceBarrier(&[transition(&dst, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
                list.SetDescriptorHeaps(&[Some(heap.clone()), Some(samplers.clone())]);
                list.SetComputeRootSignature(&root);
                list.SetPipelineState(&pso);
                let mut views: Vec<(u8, u8)> = shader
                    .root_cbvs.iter().map(|&r| (r, 0))
                    .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
                    .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
                    .collect();
                views.sort_unstable();
                views.dedup();
                for (k, &(slot, kind)) in views.iter().enumerate() {
                    let param = 1 + k as u32;
                    match kind {
                        1 if slot == super::super::SLOT_TABLES => {
                            list.SetComputeRootShaderResourceView(param, lists.GetGPUVirtualAddress());
                        }
                        1 if slot == super::super::SLOT_SHIFTS => {
                            list.SetComputeRootShaderResourceView(param, shifts_buf.GetGPUVirtualAddress());
                        }
                        _ => return Err(format!("unexpected root view ({slot}, {kind})")),
                    }
                }
                let mut ud = vec![0u32; shader.user_data_dwords().max(4) as usize];
                ud[0] = byte_off;
                list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                list.Dispatch(1, 1, 1);
                list.ResourceBarrier(&[transition(&dst, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                list.CopyBufferRegion(&back, 0, &dst, 0, 16);
                list.Close().map_err(|e| e.to_string())?;
                queue.ExecuteCommandLists(&[Some(list.cast().map_err(|e| e.to_string())?)]);
                let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(|e| e.to_string())?;
                queue.Signal(&fence, 1).map_err(|e| e.to_string())?;
                let start = std::time::Instant::now();
                while fence.GetCompletedValue() < 1 {
                    if let Err(e) = device.GetDeviceRemovedReason() {
                        return Err(format!("device removed: {e}"));
                    }
                    if start.elapsed().as_secs() > 60 {
                        return Err("dispatch timeout".to_owned());
                    }
                    std::thread::yield_now();
                }
                let mut out = 0u32;
                back.Map(0, None, Some(&mut ptr)).map_err(|e| e.to_string())?;
                std::ptr::copy_nonoverlapping(ptr.cast::<u32>(), &mut out, 1);
                back.Unmap(0, None);
                Ok(out)
            }
        };

        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        run_on_capable_backends(device, |label, host| {
            for shift in [0u32, 4, 8, 12] {
                for off in [0u32, 4, 8, 0xFFFF_FFF4, 0xFFFF_FFF8, 0xFFFF_FFFC, 0xFFFF_FFFF] {
                    let exp = run_shifted(host, &off_shader, off, shift)?;
                    let got = run_shifted(host, &on_shader, off, shift)?;
                    assert_eq!(exp, got, "{label}: SHIFT_MAX mismatch at off={off:#010x} shift={shift}");
                    // Wrapped negative-like offsets must never wrap back onto byte 0..12!
                    if off >= 0xFFFF_FFF0 {
                        assert_eq!(got, 0, "{label}: wrapped off={off:#010x} shift={shift} must read 0");
                    }
                }
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn neon_t252_native_bfe_exact_cpu_model_and_gpu_warp() {
        // 1) Exhaustive CPU model proof: compare exact `Lower::bfe` semantics
        // against DXIL `Ubfe`/`Ibfe` + width >= 32 handling across all edge cases.
        let model_old = |a: u32, off: u32, width: u32, signed: bool| -> u32 {
            let o = off & 31;
            let shifted = if signed { ((a as i32) >> o) as u32 } else { a >> o };
            let full = width >= 32;
            let w = width & 31;
            let mask = if full { u32::MAX } else { (1u32 << w).wrapping_sub(1) };
            let r = shifted & mask;
            if !signed {
                return r;
            }
            let left = 32u32.wrapping_sub(w) & 31;
            let t = (((r << left) as i32) >> left) as u32;
            if full || w == 0 { r } else { t }
        };
        let dxil_bfe = |a: u32, off: u32, width: u32, signed: bool| -> u32 {
            let o = off & 31;
            let w = width & 31;
            if w == 0 {
                0
            } else if w + o < 32 {
                let shl = a << (32 - w - o);
                if signed {
                    ((shl as i32) >> (32 - w)) as u32
                } else {
                    shl >> (32 - w)
                }
            } else if signed {
                ((a as i32) >> o) as u32
            } else {
                a >> o
            }
        };
        let model_new = |a: u32, off: u32, width: u32, width_mod32: bool, signed: bool| -> u32 {
            let w = if width_mod32 { width & 31 } else { width };
            if w >= 32 {
                let o = off & 31;
                if signed { ((a as i32) >> o) as u32 } else { a >> o }
            } else {
                dxil_bfe(a, off, w, signed)
            }
        };

        let mut samples = vec![
            0u32, 1, 2, 0x7FFF_FFFF, 0x8000_0000, 0x8000_0001, 0xFFFF_FFFF,
            0x0000_0800, 0xFFFF_F7FF, 0xAAAA_5555, 0x5555_AAAA, 0x1234_5678, 0x8765_4321,
        ];
        for bit in 0..32u32 {
            samples.push(1u32 << bit);
            samples.push(!(1u32 << bit));
        }
        let offs = (0..=35u32).chain([0xFFFF_FFE0, 0xFFFF_FFFF]);
        for &a in &samples {
            for off in offs.clone() {
                for width in 0..=127u32 {
                    for signed in [false, true] {
                        // s_bfe (width 0..=127)
                        assert_eq!(
                            model_old(a, off, width, signed),
                            model_new(a, off, width, false, signed),
                            "s_bfe mismatch: a={a:#010x} off={off:#x} w={width} signed={signed}"
                        );
                        // v_bfe (width mod 32)
                        assert_eq!(
                            model_old(a, off, width & 31, signed),
                            model_new(a, off, width, true, signed),
                            "v_bfe mismatch: a={a:#010x} off={off:#x} w={width} signed={signed}"
                        );
                    }
                }
            }
        }

        // 2) Hardware (RTX 4070) + WARP bit-exactness across all 4 console BFE ops
        // (dynamic and constant src1/off/width), plus DXIL opcode assertions.
        const fn sop2(op: u8, sdst: u8, ssrc0: u8, ssrc1: u8) -> u32 {
            0x8000_0000 | ((op as u32) << 23) | ((sdst as u32) << 16) | ((ssrc1 as u32) << 8) | (ssrc0 as u32)
        }
        let build_pair = |body: &[u32]| -> (HostShader, String, HostShader, String) {
            let (off_s, off_ir) = super::super::with_native_bfe(false, || {
                let s = build_valu_cs(body);
                let ir = super::super::shader::LISTING.with(|l| l.take());
                (s, ir)
            });
            let (on_s, on_ir) = super::super::with_native_bfe(true, || {
                let s = build_valu_cs(body);
                let ir = super::super::shader::LISTING.with(|l| l.take());
                (s, ir)
            });
            (off_s, off_ir, on_s, on_ir)
        };

        // Dynamic s_bfe_u32 (s0, s1) and s_bfe_i32 (s0, s1):
        let s_u_dyn = [sop2(0x27, 6, 0, 1), vop1(0x001, 0, sgpr(6))];
        let s_i_dyn = [sop2(0x28, 6, 0, 1), vop1(0x001, 0, sgpr(6))];
        // Dynamic v_bfe_u32 (v1, v2, v3) and v_bfe_i32 (v1, v2, v3):
        let v_u_dyn = vop3(0x148, 0, vgpr(1), vgpr(2), vgpr(3));
        let v_i_dyn = vop3(0x149, 0, vgpr(1), vgpr(2), vgpr(3));

        let (su_off, su_off_ir, su_on, su_on_ir) = build_pair(&s_u_dyn);
        let (si_off, si_off_ir, si_on, si_on_ir) = build_pair(&s_i_dyn);
        let (vu_off, vu_off_ir, vu_on, vu_on_ir) = build_pair(&v_u_dyn);
        let (vi_off, vi_off_ir, vi_on, vi_on_ir) = build_pair(&v_i_dyn);

        assert!(!su_off_ir.contains("[Int(52), ") && su_on_ir.contains("[Int(52), "), "s_bfe_u32 must emit Ubfe(52):\n{su_on_ir}");
        assert!(!si_off_ir.contains("[Int(51), ") && si_on_ir.contains("[Int(51), "), "s_bfe_i32 must emit Ibfe(51):\n{si_on_ir}");
        assert!(!vu_off_ir.contains("[Int(52), ") && vu_on_ir.contains("[Int(52), "), "v_bfe_u32 must emit Ubfe(52):\n{vu_on_ir}");
        assert!(!vi_off_ir.contains("[Int(51), ") && vi_on_ir.contains("[Int(51), "), "v_bfe_i32 must emit Ibfe(51):\n{vi_on_ir}");

        // Constant s_bfe_u32 / s_bfe_i32 edge cases: w=0, o=4/w=8 (Ubfe/Ibfe), o=20/w=20 (o+w>32), o=5/w=32 (w>=32).
        let const_specs: [(u32, u32, bool); 5] = [
            (4, 0, false),  // w == 0 -> 0
            (0, 8, false),  // o == 0 -> And (unsigned) / Ibfe (signed)
            (4, 8, true),   // o + w < 32 -> Ubfe/Ibfe
            (20, 20, false),// o + w > 32 -> LShr/AShr
            (5, 32, false), // w >= 32 -> LShr/AShr
        ];
        let mut const_shaders = Vec::new();
        for &(o, w, expect_bfe_u) in &const_specs {
            let packed = (o & 31) | ((w & 0x7F) << 16);
            for signed in [false, true] {
                let op = if signed { 0x28 } else { 0x27 };
                let body = [sop2(op, 6, 0, 0xFF), packed, vop1(0x001, 0, sgpr(6))];
                let (off_s, _, on_s, on_ir) = build_pair(&body);
                if signed && w > 0 && o + w < 32 {
                    assert!(on_ir.contains("[Int(51), "), "const s_bfe_i32 o={o} w={w} must emit Ibfe:\n{on_ir}");
                }
                if !signed && expect_bfe_u {
                    assert!(on_ir.contains("[Int(52), "), "const s_bfe_u32 o={o} w={w} must emit Ubfe:\n{on_ir}");
                }
                const_shaders.push((signed, o, w, off_s, on_s));
            }
        }

        let test_vals: [u32; 8] = [
            0x0000_0000, 0x0000_0001, 0x7FFF_FFFF, 0x8000_0000,
            0xFFFF_FFFF, 0x0000_0800, 0xFFFF_F7FF, 0xA55A_5AA5,
        ];
        let mut s_cases = Vec::new();
        for &a in &test_vals {
            for &(off, width) in &[
                (0u32, 0u32), (17, 0), (0, 1), (31, 1), (4, 8), (0, 31),
                (20, 20), (31, 31), (0, 32), (5, 32), (0, 33), (7, 63), (31, 127),
                (32, 8), (0xFFFF_FFFF, 16), // off >= 32 and negative off
            ] {
                let packed = (off & 31) | ((width & 0x7F) << 16) | (off & 0xFFE0_0000);
                s_cases.push([a, packed, 0, 0]);
            }
        }
        let mut v_cases = Vec::new();
        for &a in &test_vals {
            for &(off, width) in &[
                (0u32, 0u32), (17, 0), (0, 1), (31, 1), (4, 8), (0, 31),
                (20, 20), (31, 31), (0, 32), (5, 33), (32, 8),
                (0xFFFF_FFFF, 8), (4, 0xFFFF_FFFF), (0xFFFF_FFE0, 0xFFFF_FFE0),
            ] {
                v_cases.push([a, off, width, 0]);
            }
        }
        let const_cases: Vec<[u32; 4]> = test_vals.iter().map(|&a| [a, 0, 0, 0]).collect();

        let _one = super::super::host::GPU_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        run_on_capable_backends(device, |label, host| {
            for (tag, off_s, on_s, cases) in [
                ("s_bfe_u32 dyn", &su_off, &su_on, &s_cases),
                ("s_bfe_i32 dyn", &si_off, &si_on, &s_cases),
                ("v_bfe_u32 dyn", &vu_off, &vu_on, &v_cases),
                ("v_bfe_i32 dyn", &vi_off, &vi_on, &v_cases),
            ] {
                let exp = run(host, off_s, cases, None)?;
                let got = run(host, on_s, cases, None)?;
                for ((case, a), b) in cases.iter().zip(&exp).zip(&got) {
                    assert_eq!(a, b, "{label} {tag} mismatch for case={case:08x?}");
                }
            }
            for (signed, o, w, off_s, on_s) in &const_shaders {
                let exp = run(host, off_s, &const_cases, None)?;
                let got = run(host, on_s, &const_cases, None)?;
                for ((case, a), b) in const_cases.iter().zip(&exp).zip(&got) {
                    assert_eq!(a, b, "{label} const s_bfe signed={signed} o={o} w={w} mismatch for a={:#010x}", case[0]);
                }
            }
            Ok(())
        })
        .unwrap();
    }
}

/// Regression, DXIL op-budget, and hardware/WARP execution tests for
/// [`crate::emit::lower::perm`] (`indexed_read` bit-mask select tree and bounded `M0` elision).
///
/// Kept in this auxiliary test module (`aux_sources`) rather than inside `emit/lower/perm.rs`
/// (`SCOPED_PERM`) so editing or expanding test coverage does not change the per-program
/// translator digest or trigger avoidable shader-cache misses.
mod perm_indexed_read_tests {
    const S_ENDPGM: u32 = 0xBF81_0000;

    const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
        0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
    }

    const fn s_load_dwordx4(dst: u8, base: u8) -> [u32; 2] {
        [
            0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
            125 << 25,
        ]
    }

    const fn sop2(op: u8, sdst: u8, src0: u8, src1: u16) -> u32 {
        0x8000_0000
            | (op as u32) << 23
            | (sdst as u32) << 16
            | (src1 as u32 & 0xFF) << 8
            | src0 as u32
    }

    const fn vop1(op: u16, vdst: u8, src0: u16) -> u32 {
        0x7E00_0000 | (vdst as u32) << 17 | (op as u32) << 9 | (src0 as u32 & 0x1FF)
    }

    const fn vop2(op: u8, vdst: u8, src0: u16, vsrc1: u8) -> u32 {
        (op as u32 & 0x3F) << 25 | (vdst as u32) << 17 | (vsrc1 as u32) << 9 | (src0 as u32 & 0x1FF)
    }

    const fn vgpr(n: u8) -> u16 {
        256 + n as u16
    }

    #[derive(Clone, Copy)]
    enum RegPattern {
        Distinct,
        TailRepeated(u8),
        AllZero,
    }

    fn indexed_read_cs_program(
        pattern: RegPattern,
        m0_setup: &[u32],
        per_lane_store: bool,
    ) -> crate::native::NativeProgram {
        use crate::native::{
            ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo,
            UsedResource,
        };
        let vgprs = 20u32;
        let last = vgprs - 1;
        let mut words = vec![s_mov_b32(5, 0x80)];
        words.extend_from_slice(&s_load_dwordx4(8, 4));
        for r in 1..last as u8 {
            match pattern {
                RegPattern::Distinct => words.push(vop2(0x25, r, 128 + r as u16, 0)),
                RegPattern::TailRepeated(k) if r >= 9 => words.push(vop1(0x01, r, 128 + k as u16)),
                RegPattern::TailRepeated(_) => words.push(vop2(0x25, r, 128 + r as u16, 0)),
                RegPattern::AllZero => words.push(vop1(0x01, r, 128)),
            }
        }
        words.extend_from_slice(m0_setup);
        words.push(vop1(0x43, last as u8, vgpr(1))); // v_movrels_b32 v19, v1
        if per_lane_store {
            words.push(vop2(0x1A, 1, 130, 0));
            words.extend_from_slice(&[0xE070_1000, 0x8002_0000 | last << 8 | 1]);
        } else {
            words.extend_from_slice(&[
                0x38 << 26 | 0x1C << 18,
                0x80 << 24 | ((8u32 >> 2) & 0x1F) << 16 | last << 8,
            ]);
        }
        words.push(S_ENDPGM);
        NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: vgprs as u16,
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
                    slot: 0,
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
                slot: 0,
            }],
            io: StageIo::Cs(ComputeIo {
                rsrc2: 5 << 1,
                threads: [64, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        }
    }

    fn lower_native_dxil(native: &crate::native::NativeProgram) -> Vec<u8> {
        use crate::{io, ir, resource, structure};
        let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
        let st = structure::structure(&p).expect("structure");
        let res =
            resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
        let io = io::raise(&p, native).expect("io::raise");
        crate::emit::lower::lower(&crate::emit::lower::Parts {
            native,
            p: &p,
            st: &st,
            io: &io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        })
        .expect("lower")
        .dxil
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct DxilOpCounts {
        insts: usize,
        lshrs: usize,
        ands: usize,
        cmp_ne: usize,
        cmp_iult: usize,
        selects: usize,
        bytes: usize,
    }

    fn dxil_records(dxil: &[u8], mut record: impl FnMut(Option<u64>, u64, &[u64])) {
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
                    record(stack.last().map(|s| s.0), code, &ops);
                }
                _ => break,
            }
        }
    }

    fn count_dxil_ops(dxil: &[u8]) -> DxilOpCounts {
        let mut c = DxilOpCounts {
            bytes: dxil.len(),
            ..Default::default()
        };
        dxil_records(dxil, |blk, code, ops| {
            if blk == Some(12) {
                if code != 1 {
                    c.insts += 1;
                }
                if code == 2 && ops.get(2) == Some(&8) {
                    c.lshrs += 1;
                } else if code == 2 && ops.get(2) == Some(&10) {
                    c.ands += 1;
                } else if code == 28 && ops.get(2) == Some(&33) {
                    c.cmp_ne += 1;
                } else if code == 28 && ops.get(2) == Some(&36) {
                    c.cmp_iult += 1;
                } else if code == 29 {
                    c.selects += 1;
                }
            }
        });
        c
    }

    #[test]
    fn indexed_read_uses_bit_masks_without_shifts_and_elides_bounded_checks() {
        let emit = |m0_setup: &[u32]| {
            let native = indexed_read_cs_program(RegPattern::Distinct, m0_setup, false);
            lower_native_dxil(&native)
        };

        // Constant M0 (3): direct register pick, 0 tree selects and 0 bitops beyond setup.
        let const_dxil = emit(&[s_mov_b32(124, 128 + 3)]);
        let const_ops = count_dxil_ops(&const_dxil);

        // Unbounded M0 (`m0 = s1`): 18 registers -> 5 levels (1..=16), 0 extra `LShr` ops, 5 `And` bit tests.
        let unbounded_dxil = emit(&[s_mov_b32(124, 1)]);
        let unb_ops = count_dxil_ops(&unbounded_dxil);
        assert_eq!(
            unb_ops.lshrs, const_ops.lshrs,
            "indexed_read must test M0 bits with `& (1 << bit)` instead of `lshr`: {} vs {}",
            unb_ops.lshrs, const_ops.lshrs
        );
        assert_eq!(
            unb_ops.ands,
            const_ops.ands + 5,
            "18 regs -> 5 bit-mask `and`s: {} vs {}",
            unb_ops.ands,
            const_ops.ands
        );
        assert!(unb_ops.selects > const_ops.selects);

        // Bounded M0 (`m0 = s1 & 7`): truncated to 8 active regs -> 3 levels + no bounds check select.
        // `s_and_b32 m0, s1, 7` adds 1 `And` for the instruction itself plus 3 tree bit-mask `And`s.
        let masked_dxil = emit(&[sop2(0x0E, 124, 1, 128 + 7)]);
        let msk_ops = count_dxil_ops(&masked_dxil);
        assert_eq!(
            msk_ops.lshrs, const_ops.lshrs,
            "masked M0 must emit no extra `lshr`"
        );
        assert_eq!(
            msk_ops.ands,
            const_ops.ands + 4,
            "m0 = s1 & 7 must emit 1 mask + 3 bit tests: {} vs {}",
            msk_ops.ands,
            const_ops.ands
        );
        assert_eq!(
            msk_ops.selects,
            const_ops.selects + 7,
            "8 active regs with bounded M0 <= 7 must emit exactly 7 tree selects and no bounds check: {} vs {}",
            msk_ops.selects,
            const_ops.selects
        );
        assert_eq!(
            msk_ops.cmp_iult, const_ops.cmp_iult,
            "bounded m0 = s1 & 7 must omit `m0 < span` IULT bounds check"
        );

        // Bounded non-power-of-two M0 (`m0 = s1 & 5`): truncated to 6 active regs -> 3 levels,
        // 6 tree selects (`(0,1),(2,3),(4,5)` -> `(01,23),(45,0)` -> `(0123,450)`), no bounds check.
        let non_pow2_dxil = emit(&[sop2(0x0E, 124, 1, 128 + 5)]);
        let np2_ops = count_dxil_ops(&non_pow2_dxil);
        assert_eq!(np2_ops.lshrs, const_ops.lshrs);
        assert_eq!(np2_ops.ands, const_ops.ands + 4);
        assert_eq!(np2_ops.selects, const_ops.selects + 6);
        assert_eq!(np2_ops.cmp_iult, const_ops.cmp_iult);

        // Bounded M0 exceeding `regs.len()` yet < `span` (`m0 = s1 & 21`, 18 regs, span 32):
        // keeps all 18 regs in 5-level tree and still omits the `m0 < 32` bounds check.
        let padded_dxil = emit(&[sop2(0x0E, 124, 1, 128 + 21)]);
        let pad_ops = count_dxil_ops(&padded_dxil);
        assert_eq!(pad_ops.lshrs, const_ops.lshrs);
        assert_eq!(pad_ops.cmp_iult, const_ops.cmp_iult);
        assert_eq!(pad_ops.selects, unb_ops.selects - 1);
    }

    #[test]
    fn indexed_read_emitted_dxil_op_budgets() {
        // The budgets of the default layout, whatever the environment says: list words in the
        // user data (`XIAOHU_USER_TABLE_WORDS`) take loads away.
        let _layout = crate::emit::lower::TestUserDataLayout::set(false, false);
        #[derive(Clone, Copy)]
        struct Delta {
            insts: isize,
            lshrs: isize,
            ands: isize,
            cmp_ne: isize,
            cmp_iult: isize,
            selects: isize,
        }

        // Measure exact deltas relative to `const_in_m0_3` so the test asserts every
        // `indexed_read` instruction budget independently of the buffer-store wrapper's
        // direct-binding baseline (Phase A packed shifts remove the wrapper's slot clamp).
        let base_native = indexed_read_cs_program(RegPattern::Distinct, &[s_mov_b32(124, 128 + 3)], true);
        let base_opt = count_dxil_ops(&lower_native_dxil(&base_native));
        let base_unopt = crate::emit::with_shader_opt(0, || {
            count_dxil_ops(&lower_native_dxil(&base_native))
        });
        assert_eq!(base_opt.cmp_ne, 0, "const_in_m0_3 cmp_ne");
        assert_eq!(base_unopt.cmp_ne, 0, "const_in_m0_3 unopt cmp_ne");

        let cases: [(&str, RegPattern, [u32; 1], Delta, Option<Delta>); 10] = [
            (
                "const_in_m0_3",
                RegPattern::Distinct,
                [s_mov_b32(124, 128 + 3)],
                Delta { insts: 0, lshrs: 0, ands: 0, cmp_ne: 0, cmp_iult: 0, selects: 0 },
                Some(Delta { insts: 0, lshrs: 0, ands: 0, cmp_ne: 0, cmp_iult: 0, selects: 0 }),
            ),
            (
                "const_oob_m0_25",
                RegPattern::Distinct,
                [s_mov_b32(124, 128 + 25)],
                Delta { insts: -1, lshrs: 0, ands: 0, cmp_ne: 0, cmp_iult: 0, selects: 0 },
                Some(Delta { insts: 0, lshrs: 0, ands: 0, cmp_ne: 0, cmp_iult: 0, selects: 0 }),
            ),
            (
                "bounded_and_3",
                RegPattern::Distinct,
                [sop2(0x0E, 124, 1, 128 + 3)],
                Delta { insts: 13, lshrs: 0, ands: 3, cmp_ne: 2, cmp_iult: 0, selects: 3 },
                None,
            ),
            (
                "bounded_and_5",
                RegPattern::Distinct,
                [sop2(0x0E, 124, 1, 128 + 5)],
                Delta { insts: 20, lshrs: 0, ands: 4, cmp_ne: 3, cmp_iult: 0, selects: 6 },
                None,
            ),
            (
                "bounded_and_7",
                RegPattern::Distinct,
                [sop2(0x0E, 124, 1, 128 + 7)],
                Delta { insts: 23, lshrs: 0, ands: 4, cmp_ne: 3, cmp_iult: 0, selects: 7 },
                None,
            ),
            (
                "bounded_and_15",
                RegPattern::Distinct,
                [sop2(0x0E, 124, 1, 128 + 15)],
                Delta { insts: 41, lshrs: 0, ands: 5, cmp_ne: 4, cmp_iult: 0, selects: 15 },
                None,
            ),
            (
                "bounded_and_21_padded",
                RegPattern::Distinct,
                [sop2(0x0E, 124, 1, 128 + 21)],
                Delta { insts: 50, lshrs: 0, ands: 6, cmp_ne: 5, cmp_iult: 0, selects: 20 },
                None,
            ),
            (
                "unbounded_distinct_18",
                RegPattern::Distinct,
                [s_mov_b32(124, 1)],
                Delta { insts: 51, lshrs: 0, ands: 5, cmp_ne: 5, cmp_iult: 1, selects: 21 },
                None,
            ),
            (
                "unbounded_repeated_tail",
                RegPattern::TailRepeated(42),
                [s_mov_b32(124, 1)],
                Delta { insts: 33, lshrs: 0, ands: 5, cmp_ne: 5, cmp_iult: 1, selects: 13 },
                Some(Delta { insts: 16, lshrs: 0, ands: 5, cmp_ne: 5, cmp_iult: 1, selects: 13 }),
            ),
            (
                "unbounded_all_zero",
                RegPattern::AllZero,
                [s_mov_b32(124, 1)],
                Delta { insts: -1, lshrs: 0, ands: 0, cmp_ne: 0, cmp_iult: 0, selects: 0 },
                Some(Delta { insts: -16, lshrs: 0, ands: 0, cmp_ne: 0, cmp_iult: 0, selects: 0 }),
            ),
        ];

        for (name, pattern, m0_setup, opt_want, unopt_want) in cases {
            let native = indexed_read_cs_program(pattern, &m0_setup, true);
            let got = count_dxil_ops(&lower_native_dxil(&native));
            eprintln!(
                "indexed_read dxil [{name}]: insts={}, lshr={}, and={}, ne={}, iult={}, select={}, bytes={}",
                got.insts, got.lshrs, got.ands, got.cmp_ne, got.cmp_iult, got.selects, got.bytes,
            );
            assert_eq!(got.insts as isize - base_opt.insts as isize, opt_want.insts, "{name} insts");
            assert_eq!(got.lshrs as isize - base_opt.lshrs as isize, opt_want.lshrs, "{name} lshrs");
            assert_eq!(got.ands as isize - base_opt.ands as isize, opt_want.ands, "{name} ands");
            assert_eq!(got.cmp_ne as isize - base_opt.cmp_ne as isize, opt_want.cmp_ne, "{name} cmp_ne");
            assert_eq!(got.cmp_iult as isize - base_opt.cmp_iult as isize, opt_want.cmp_iult, "{name} cmp_iult");
            assert_eq!(got.selects as isize - base_opt.selects as isize, opt_want.selects, "{name} selects");

            if let Some(u_want) = unopt_want {
                let u_got = crate::emit::with_shader_opt(0, || {
                    count_dxil_ops(&lower_native_dxil(&native))
                });
                eprintln!(
                    "  unoptimized IR [{name}]: insts={}, lshr={}, and={}, ne={}, iult={}, select={}",
                    u_got.insts, u_got.lshrs, u_got.ands, u_got.cmp_ne, u_got.cmp_iult, u_got.selects,
                );
                assert_eq!(u_got.insts as isize - base_unopt.insts as isize, u_want.insts, "{name} unopt insts");
                assert_eq!(u_got.lshrs as isize - base_unopt.lshrs as isize, u_want.lshrs, "{name} unopt lshrs");
                assert_eq!(u_got.ands as isize - base_unopt.ands as isize, u_want.ands, "{name} unopt ands");
                assert_eq!(u_got.cmp_ne as isize - base_unopt.cmp_ne as isize, u_want.cmp_ne, "{name} unopt cmp_ne");
                assert_eq!(u_got.cmp_iult as isize - base_unopt.cmp_iult as isize, u_want.cmp_iult, "{name} unopt cmp_iult");
                assert_eq!(u_got.selects as isize - base_unopt.selects as isize, u_want.selects, "{name} unopt selects");
            }
        }
    }

    #[cfg(windows)]
    mod gpu {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        use windows::Win32::Graphics::Dxgi::*;
        use windows::core::Interface;

        use super::{RegPattern, indexed_read_cs_program, s_mov_b32, sop2};
        use crate::emit::HostShader;
        use crate::emit::host::Host;
        use crate::emit::validator;
        use crate::native::{HwStage, NativeProgram, RootType};
        use crate::{io, ir, resource, structure};

        fn lower_validated(native: NativeProgram) -> HostShader {
            let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
            let st = structure::structure(&p).expect("structure");
            let res =
                resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
            let io = io::raise(&p, &native).expect("io::raise");
            let l = crate::emit::lower::lower(&crate::emit::lower::Parts {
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
            .expect("lower");
            let mut dxil = l.dxil;
            if let Ok(mut v) =
                validator::Validator::load(validator::Validator::default_path().as_deref())
            {
                v.validate(&mut dxil).expect("DXIL validation failed");
            }
            HostShader {
                stage: HwStage::Cs,
                dxil,
                user_data: l.user_data,
                static_samplers: Vec::new(),
                samplers: l.samplers,
                root_cbvs: l.root_cbvs,
                root_srvs: l.root_srvs,
                root_uavs: l.root_uavs,
                root_indexed_views: res.root_indexed_views.clone(),
                half_views: l.half_views,
                half_accesses: l.half_accesses,
                lds_meetings: l.lds_meetings,
                constant_reads: l.constant_reads,
                slot_views: l.slot_views,
                packed_shifts: l.packed_shifts,
                promoted_cbvs: l.promoted_cbvs,
                promoted_srvs: l.promoted_srvs,
            }
        }

        fn buffer(
            device: &ID3D12Device,
            bytes: u64,
            heap: D3D12_HEAP_TYPE,
            state: D3D12_RESOURCE_STATES,
        ) -> ID3D12Resource {
            let props = D3D12_HEAP_PROPERTIES {
                Type: heap,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: if heap == D3D12_HEAP_TYPE_DEFAULT {
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
                } else {
                    D3D12_RESOURCE_FLAG_NONE
                },
                ..Default::default()
            };
            let mut r: Option<ID3D12Resource> = None;
            // SAFETY: valid descriptions and out pointer.
            unsafe {
                device.CreateCommittedResource(
                    &props,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    state,
                    None,
                    &mut r,
                )
            }
            .expect("CreateCommittedResource");
            r.expect("a buffer")
        }

        fn transition(
            r: &ID3D12Resource,
            from: D3D12_RESOURCE_STATES,
            to: D3D12_RESOURCE_STATES,
        ) -> D3D12_RESOURCE_BARRIER {
            D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        // SAFETY: a borrowed pointer the barrier never releases.
                        pResource: unsafe { std::mem::transmute_copy(r) },
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: from,
                        StateAfter: to,
                    }),
                },
            }
        }

        fn run_dwords(
            host: &Host,
            shader: &HostShader,
            cases: &[[u32; 4]],
            dwords_per_case: usize,
        ) -> Result<Vec<Vec<u32>>, String> {
            let (root, pso) = host.compute_pipeline(shader)?;
            let device = &host.device;
            let case_bytes = (4 * dwords_per_case) as u64;
            let out_bytes = case_bytes * cases.len() as u64;
            let target_bytes = case_bytes.max(256);
            // SAFETY: valid D3D12 calls; buffers live until the fence completes.
            unsafe {
                let queue: ID3D12CommandQueue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                        Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                        ..Default::default()
                    })
                    .map_err(|e| e.to_string())?;
                let alloc: ID3D12CommandAllocator = device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .map_err(|e| e.to_string())?;
                let list: ID3D12GraphicsCommandList = device
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                    .map_err(|e| e.to_string())?;
                let target = buffer(
                    device,
                    target_bytes,
                    D3D12_HEAP_TYPE_DEFAULT,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                );
                let back = buffer(
                    device,
                    out_bytes.max(256),
                    D3D12_HEAP_TYPE_READBACK,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                );
                let zeros = buffer(
                    device,
                    256,
                    D3D12_HEAP_TYPE_DEFAULT,
                    D3D12_RESOURCE_STATE_COMMON,
                );
                let heap: ID3D12DescriptorHeap = device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 16,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .map_err(|e| e.to_string())?;
                let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            FirstElement: 0,
                            NumElements: (target_bytes / 4) as u32,
                            Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                device.CreateUnorderedAccessView(
                    &target,
                    None,
                    Some(&uav),
                    heap.GetCPUDescriptorHandleForHeapStart(),
                );
                let tables = buffer(
                    device,
                    256,
                    D3D12_HEAP_TYPE_UPLOAD,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                );
                let mut p = std::ptr::null_mut();
                tables.Map(0, None, Some(&mut p)).map_err(|e| e.to_string())?;
                std::ptr::write_bytes(p.cast::<u8>(), 0, 256);
                tables.Unmap(0, None);
                list.SetDescriptorHeaps(&[Some(heap.clone())]);
                list.SetComputeRootSignature(&root);
                list.SetPipelineState(&pso);
                let mut views: Vec<(u8, u8)> = shader
                    .root_cbvs
                    .iter()
                    .map(|&r| (r, 0))
                    .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
                    .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
                    .collect();
                views.sort_unstable();
                views.dedup();
                let zero_va = zeros.GetGPUVirtualAddress();
                for (k, &(slot, kind)) in views.iter().enumerate() {
                    let param = 1 + k as u32;
                    match kind {
                        0 => list.SetComputeRootConstantBufferView(param, zero_va),
                        1 if slot == crate::emit::SLOT_STRIDES => {
                            list.SetComputeRootShaderResourceView(param, tables.GetGPUVirtualAddress())
                        }
                        1 => list.SetComputeRootShaderResourceView(param, zero_va),
                        _ => list.SetComputeRootUnorderedAccessView(param, zero_va),
                    }
                }
                let dwords = shader.user_data_dwords().max(1) as usize;
                for (i, case) in cases.iter().enumerate() {
                    let mut ud = vec![0u32; dwords];
                    for u in &shader.user_data {
                        ud[u.index as usize] = match (u.root, u.slot) {
                            (RootType::Constants, 0) => case[u.dword as usize],
                            (RootType::Table, _) => 0,
                            (RootType::Other(crate::emit::USER_ZERO), 0) => 0,
                            // (`t<SLOT_TABLES>` is zeros here, and so is every list word)
                            (RootType::Other(crate::emit::USER_TABLE_WORD), _) => 0,
                            other => return Err(format!("unexpected user data {other:?}")),
                        };
                    }
                    list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                    list.Dispatch(1, 1, 1);
                    list.ResourceBarrier(&[transition(
                        &target,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    )]);
                    list.CopyBufferRegion(&back, case_bytes * i as u64, &target, 0, case_bytes);
                    list.ResourceBarrier(&[transition(
                        &target,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    )]);
                }
                list.Close().map_err(|e| e.to_string())?;
                queue.ExecuteCommandLists(&[Some(list.cast().map_err(|e| e.to_string())?)]);
                let fence: ID3D12Fence = device
                    .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                    .map_err(|e| e.to_string())?;
                queue.Signal(&fence, 1).map_err(|e| e.to_string())?;
                let start = std::time::Instant::now();
                while fence.GetCompletedValue() < 1 {
                    if let Err(e) = device.GetDeviceRemovedReason() {
                        return Err(format!("device removed: {e}"));
                    }
                    if start.elapsed().as_secs() > 60 {
                        return Err("the dispatches did not complete".to_owned());
                    }
                    std::thread::yield_now();
                }
                let mut out_ptr = std::ptr::null_mut();
                back.Map(0, None, Some(&mut out_ptr))
                    .map_err(|e| e.to_string())?;
                let flat = std::slice::from_raw_parts(
                    out_ptr.cast::<u32>(),
                    cases.len() * dwords_per_case,
                );
                let out = flat.chunks(dwords_per_case).map(|c| c.to_vec()).collect();
                back.Unmap(0, None);
                Ok(out)
            }
        }

        fn adapter_label(host: &Host) -> String {
            // SAFETY: plain DXGI lookup for the device's own adapter LUID.
            unsafe {
                let Ok(factory) = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
                else {
                    return "unknown".to_owned();
                };
                let Ok(adapter) =
                    factory.EnumAdapterByLuid::<IDXGIAdapter1>(host.device.GetAdapterLuid())
                else {
                    return "unknown".to_owned();
                };
                let Ok(desc) = adapter.GetDesc1() else {
                    return "unknown".to_owned();
                };
                let end = desc
                    .Description
                    .iter()
                    .position(|&unit| unit == 0)
                    .unwrap_or(desc.Description.len());
                format!(
                    "{} ({:04x}:{:04x})",
                    String::from_utf16_lossy(&desc.Description[..end]),
                    desc.VendorId,
                    desc.DeviceId
                )
            }
        }

        /// Verifies masked, bounded, and constant `M0` lowering against the translator's `v_movrels`
        /// model (`regs[m0]` or `0` out of range) on both hardware GPU and WARP.
        #[test]
        fn indexed_read_masked_and_constant_m0_match_translator_model() {
            let build_indexed = |pattern: RegPattern, m0_setup: &[u32]| {
                lower_validated(indexed_read_cs_program(pattern, m0_setup, true))
            };

            let masked_7 = [sop2(0x0E, 124, 1, 128 + 7)];
            let masked_5 = [sop2(0x0E, 124, 1, 128 + 5)];
            let masked_21 = [sop2(0x0E, 124, 1, 128 + 21)];
            let const_in_3 = [s_mov_b32(124, 128 + 3)];
            let const_oob_25 = [s_mov_b32(124, 128 + 25)];
            let unb_tail = [s_mov_b32(124, 1)];

            let masked_7_shader = build_indexed(RegPattern::Distinct, &masked_7);
            let masked_5_shader = build_indexed(RegPattern::Distinct, &masked_5);
            let masked_21_shader = build_indexed(RegPattern::Distinct, &masked_21);
            let const_in_shader = build_indexed(RegPattern::Distinct, &const_in_3);
            let const_oob_shader = build_indexed(RegPattern::Distinct, &const_oob_25);
            let tail_rep_shader = build_indexed(RegPattern::TailRepeated(42), &unb_tail);

            let m0_inputs = [
                0u32,
                1,
                5,
                7,
                8,
                15,
                0x0001_0002,
                0xDEAD_0005,
                0xFFFF_0006,
                0x8000_0000,
                u32::MAX,
            ];
            let m0_cases: Vec<[u32; 4]> = m0_inputs.iter().map(|&m| [0, m, 0, 0]).collect();

            let padded_inputs = [0u32, 5, 17, 21, 0xDEAD_0015, 0xFFFF_0005, u32::MAX];
            let padded_cases: Vec<[u32; 4]> = padded_inputs.iter().map(|&m| [0, m, 0, 0]).collect();

            let tail_inputs = [0u32, 7, 8, 17, 18, 0x0001_0002, u32::MAX];
            let tail_cases: Vec<[u32; 4]> = tail_inputs.iter().map(|&m| [0, m, 0, 0]).collect();

            let _one = crate::emit::host::GPU_TEST_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            super::super::run_on_capable_backends(super::super::gpu::device, |label, host| {
                let adapter = adapter_label(host);

                // 1) Masked M0 (`s_and_b32 m0, s1, 7`) with dirty upper-half bits.
                let got_7 = run_dwords(host, &masked_7_shader, &m0_cases, 64)?;
                for (i, row) in got_7.iter().enumerate() {
                    let eff = m0_inputs[i] & 7;
                    let want: Vec<u32> = (0..64).map(|t| t + 1 + eff).collect();
                    assert_eq!(row, &want, "{label} masked &7 m0={:#x}", m0_inputs[i]);
                }

                // 2) Masked non-power-of-two M0 (`s_and_b32 m0, s1, 5`).
                let got_5 = run_dwords(host, &masked_5_shader, &m0_cases, 64)?;
                for (i, row) in got_5.iter().enumerate() {
                    let eff = m0_inputs[i] & 5;
                    let want: Vec<u32> = (0..64).map(|t| t + 1 + eff).collect();
                    assert_eq!(row, &want, "{label} masked &5 m0={:#x}", m0_inputs[i]);
                }

                // 3) Bounded M0 > regs.len() yet < span (`s_and_b32 m0, s1, 21`): 18..=21 return 0.
                let got_21 = run_dwords(host, &masked_21_shader, &padded_cases, 64)?;
                for (i, row) in got_21.iter().enumerate() {
                    let eff = padded_inputs[i] & 21;
                    let want: Vec<u32> = (0..64)
                        .map(|t| if eff < 18 { t + 1 + eff } else { 0 })
                        .collect();
                    assert_eq!(row, &want, "{label} masked &21 m0={:#x}", padded_inputs[i]);
                }

                // 4) Constant in-bounds M0 (`s_mov_b32 m0, 3`) and constant OOB M0 (`s_mov_b32 m0, 25`).
                let got_in = run_dwords(host, &const_in_shader, &[[0; 4]], 64)?;
                let want_3: Vec<u32> = (0..64).map(|t| t + 1 + 3).collect();
                assert_eq!(got_in[0], want_3, "{label} const m0=3");

                let got_oob = run_dwords(host, &const_oob_shader, &[[0; 4]], 64)?;
                let zeros = [0u32; 64];
                assert_eq!(got_oob[0].as_slice(), &zeros, "{label} const m0=25 OOB");

                // 5) Unbounded M0 with repeated tail registers and dirty upper-half OOB inputs.
                let got_tail = run_dwords(host, &tail_rep_shader, &tail_cases, 64)?;
                for (i, row) in got_tail.iter().enumerate() {
                    let m = tail_inputs[i];
                    let want: Vec<u32> = (0..64)
                        .map(|t| match m {
                            0..=7 => t + 1 + m,
                            8..=17 => 42,
                            _ => 0,
                        })
                        .collect();
                    assert_eq!(row, &want, "{label} tail repeated m0={m:#x}");
                }

                eprintln!(
                    "indexed_read translator-model readbacks passed: {label} ({adapter}), {} masked/&21/const/tail cases",
                    m0_cases.len() * 2 + padded_cases.len() + 2 + tail_cases.len()
                );
                Ok(())
            })
            .unwrap_or_else(|e| panic!("{e}"));
        }
    }
}
