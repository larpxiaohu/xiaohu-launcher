//! Shader bin offset compaction (`8dd8d739047fe557`, `CS_GenerateShaderBinOffsets`, `render/shader_bins.rs`),
//! on the real card: made-up bin-count arrays across sizes (single group, odd sizes, full 16,386 bins),
//! occupancies (all bins empty, one bin filled including `num_bins - 1` and `num_bins - 2`, sparse across
//! 257 groups, all bins filled), `has_second = 0/1`, `first_group_x > 0`, non-zero `raw_shifts` with
//! poison words, pre-seeded counters, and large counts, against the pack's own `8dd8d739047fe557` (and
//! the pack's own against itself as the noise).
use std::mem::ManuallyDrop;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::super::shader_bins::{OFFSETS, PROGRAM};
use super::super::testgpu::{Gpu, committed};

const OFFSET_SENTINEL: u32 = 0x5a5a_a5a5;
const LIST_SENTINEL: u16 = 0xbeef;
const POISON: u32 = 0xdead_beef;

/// Deterministic xorshift32 PRNG (same family as `bilateral_grid.rs`).
fn numbers(mut seed: u32) -> impl FnMut() -> u32 {
    move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    }
}

struct Case {
    label: String,
    num_shader_types: u32,
    wave_tile: u32,
    has_second: bool,
    num_bins: u32,
    first_group_x: u32,
    /// Number of 64-thread groups to dispatch.
    dispatch_groups: u32,
    /// Leading poison dwords (0..=3) for `[t_meta, u_totals, u_args0, u_args1]`.
    shifts: [u32; 4],
    /// Initial `[total0, total1]` in `u_totals` before dispatch (normally `[0, 0]`; non-zero tests early-exit counter preservation).
    init_totals: [u32; 2],
    /// Shader type (`0..num_shader_types`) per bin (`len == num_bins`).
    meta_types: Vec<u32>,
    counts0: Vec<u32>,
    counts1: Vec<u32>,
}

#[derive(Debug)]

struct RunOut {
    totals: [u32; 2],
    /// Per shader type: `[max_groups_x, bin_count, z]`.
    args0: Vec<[u32; 3]>,
    args1: Vec<[u32; 3]>,
    offsets0: Vec<u32>,
    offsets1: Vec<u32>,
    bin_list0: Vec<u16>,
    bin_list1: Vec<u16>,
    /// Poison words before each shifted raw view, to verify nothing wrote before the shift.
    poison_ok: bool,
}

fn turn_buf(list: &ID3D12GraphicsCommandList7, res: &ID3D12Resource, from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES) {
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: borrowed pointer kept alive by caller until list finishes.
                pResource: unsafe { std::mem::transmute_copy(res) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: from,
                StateAfter: to,
            }),
        },
    };
    // SAFETY: valid buffer resource state transition.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

fn u32_bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

fn u16_bytes(words: &[u16]) -> Vec<u8> {
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

fn bytes_to_u32(bytes: &[u8]) -> Vec<u32> {
    bytes.chunks_exact(4).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect()
}

fn bytes_to_u16(bytes: &[u8]) -> Vec<u16> {
    bytes.chunks_exact(2).map(|c| u16::from_le_bytes(c.try_into().unwrap())).collect()
}

fn make_default_buf(gpu: &Gpu, bytes: &[u8], flags: D3D12_RESOURCE_FLAGS) -> ID3D12Resource {
    let len = bytes.len().max(16).next_multiple_of(16) as u64;
    let buf = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, len, flags);
    let mut padded = bytes.to_vec();
    padded.resize(len as usize, 0);
    gpu.write_buffer(&buf, 0, &padded);
    buf
}

struct Harness {
    signature: ID3D12RootSignature,
    heap: ID3D12DescriptorHeap,
    step: usize,
}

impl Harness {
    fn new(gpu: &Gpu) -> Harness {
        // SAFETY: exact `8dd8d739047fe557` root signature (`b0 space0` 12 dwords; `t0..t2` + `u0..u6` in `space2`).
        unsafe {
            let heap: ID3D12DescriptorHeap = gpu
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 10,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .unwrap();
            let step = gpu.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
            let ranges = [
                D3D12_DESCRIPTOR_RANGE {
                    RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                    NumDescriptors: 3,
                    BaseShaderRegister: 0,
                    RegisterSpace: 2,
                    OffsetInDescriptorsFromTableStart: 0,
                },
                D3D12_DESCRIPTOR_RANGE {
                    RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                    NumDescriptors: 7,
                    BaseShaderRegister: 0,
                    RegisterSpace: 2,
                    OffsetInDescriptorsFromTableStart: 3,
                },
            ];
            let parameters = [
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 12 },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                },
                D3D12_ROOT_PARAMETER {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                    Anonymous: D3D12_ROOT_PARAMETER_0 {
                        DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 2, pDescriptorRanges: ranges.as_ptr() },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                },
            ];
            let desc = D3D12_ROOT_SIGNATURE_DESC {
                NumParameters: parameters.len() as u32,
                pParameters: parameters.as_ptr(),
                NumStaticSamplers: 0,
                pStaticSamplers: std::ptr::null(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED,
            };
            let mut blob = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None).unwrap();
            let blob = blob.unwrap();
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let signature: ID3D12RootSignature = gpu.device.CreateRootSignature(0, bytes).unwrap();
            Harness { signature, heap, step }
        }
    }

    fn pipeline(&self, gpu: &Gpu, code: &[u8]) -> ID3D12PipelineState {
        // SAFETY: `self.signature` and `code` stay alive for the PSO creation call.
        unsafe {
            let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: ManuallyDrop::new(Some(self.signature.clone())),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            };
            let pso = gpu.device.CreateComputePipelineState(&desc).unwrap();
            ManuallyDrop::drop(&mut desc.pRootSignature);
            pso
        }
    }

    fn run_all(&self, gpu: &Gpu, case: &Case, psos: &[&ID3D12PipelineState], u32_fmt: DXGI_FORMAT) -> Vec<RunOut> {
        let [meta_s, tot_s, args0_s, args1_s] = case.shifts.map(|s| (s & 3) as usize);
        let n_bins = case.num_bins as usize;
        let n_types = case.num_shader_types as usize;

        // Build `t_meta` (stride 116 B = 29 dwords; shader_type in bits 22..31 of word 0, non-zero noise in low bits).
        let mut meta_words = vec![POISON; meta_s + n_bins * 29 + 4];
        for (bin, &ty) in case.meta_types.iter().enumerate() {
            let base = meta_s + bin * 29;
            meta_words[base] = (ty << 22) | ((bin as u32 * 0x1357) & 0x003f_ffff);
            for k in 1..29 {
                meta_words[base + k] = 0x1000_0000 | ((bin as u32) << 8) | k as u32;
            }
        }
        let t_meta = make_default_buf(gpu, &u32_bytes(&meta_words), D3D12_RESOURCE_FLAG_NONE);
        let t_counts0 = make_default_buf(gpu, &u32_bytes(&case.counts0), D3D12_RESOURCE_FLAG_NONE);
        let t_counts1 = make_default_buf(gpu, &u32_bytes(&case.counts1), D3D12_RESOURCE_FLAG_NONE);

        let totals_len = (tot_s + 4) * 4;
        let args_words = n_types * 8 + 4;
        let args0_len = (args0_s + args_words) * 4;
        let args1_len = (args1_s + args_words) * 4;
        let list_elems = (n_types * n_bins).max(4);
        let offsets_elems = n_bins.max(4);

        let mut init_totals_words = vec![POISON; tot_s + 4];
        init_totals_words[tot_s] = case.init_totals[0];
        init_totals_words[tot_s + 1] = case.init_totals[1];

        let mut init_args0_words = vec![0u32; args0_s + args_words];
        init_args0_words[..args0_s].fill(POISON);
        for ty in 0..n_types {
            init_args0_words[args0_s + ty * 8 + 2] = 1; // Z = 1 (cleared by CS_ClearShaderBins)
        }
        let mut init_args1_words = vec![0u32; args1_s + args_words];
        init_args1_words[..args1_s].fill(POISON);
        for ty in 0..n_types {
            init_args1_words[args1_s + ty * 8 + 2] = 1;
        }
        let init_offsets = vec![OFFSET_SENTINEL; offsets_elems];
        let init_list = vec![LIST_SENTINEL; list_elems];

        let raw_shifts = ((case.shifts[0] & 3) << 30)
            | ((case.shifts[1] & 3) << 28)
            | ((case.shifts[2] & 3) << 26)
            | ((case.shifts[3] & 3) << 24);
        let ud = [
            0u32,
            0,
            0,
            0,
            0,
            0,
            case.num_shader_types,
            case.wave_tile.max(1),
            u32::from(case.has_second),
            case.num_bins,
            case.first_group_x,
            raw_shifts,
        ];

        let mut results = Vec::with_capacity(psos.len());
        for &pso in psos {
            let u_totals = make_default_buf(gpu, &u32_bytes(&init_totals_words), D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            let u_args0 = make_default_buf(gpu, &u32_bytes(&init_args0_words), D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            let u_args1 = make_default_buf(gpu, &u32_bytes(&init_args1_words), D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            let u_bin_list1 = make_default_buf(gpu, &u16_bytes(&init_list), D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            let u_offsets1 = make_default_buf(gpu, &u32_bytes(&init_offsets), D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            let u_offsets0 = make_default_buf(gpu, &u32_bytes(&init_offsets), D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            let u_bin_list0 = make_default_buf(gpu, &u16_bytes(&init_list), D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);

            // SAFETY: all buffers live through `gpu.run` and match the view formats of `render.pack`.
            unsafe {
                let base = self.heap.GetCPUDescriptorHandleForHeapStart().ptr;
                let at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base + i * self.step };

                let raw_srv = |res: &ID3D12Resource| D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_SRV {
                            NumElements: (res.GetDesc().Width / 4) as u32,
                            Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                let u32_srv = |count: u32| D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: u32_fmt,
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_SRV { NumElements: count, ..Default::default() },
                    },
                };
                let raw_uav = |res: &ID3D12Resource| D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            NumElements: (res.GetDesc().Width / 4) as u32,
                            Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                let typed_uav = |format: DXGI_FORMAT, count: u32| D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: format,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV { NumElements: count, ..Default::default() },
                    },
                };

                // t0..t2 (space2)
                gpu.device.CreateShaderResourceView(&t_meta, Some(&raw_srv(&t_meta)), at(0));
                if case.has_second {
                    gpu.device.CreateShaderResourceView(&t_counts1, Some(&u32_srv(case.num_bins.max(1))), at(1));
                } else {
                    // Null SRV descriptor when `has_second == 0`, matching the engine's null view.
                    gpu.device.CreateShaderResourceView(None, Some(&u32_srv(0)), at(1));
                }
                gpu.device.CreateShaderResourceView(&t_counts0, Some(&u32_srv(case.num_bins.max(1))), at(2));

                // u0..u6 (space2)
                gpu.device.CreateUnorderedAccessView(&u_totals, None, Some(&raw_uav(&u_totals)), at(3));
                gpu.device.CreateUnorderedAccessView(&u_args0, None, Some(&raw_uav(&u_args0)), at(4));
                let null_raw_uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV { NumElements: 0, Flags: D3D12_BUFFER_UAV_FLAG_RAW, ..Default::default() },
                    },
                };
                if case.has_second {
                    gpu.device.CreateUnorderedAccessView(&u_args1, None, Some(&raw_uav(&u_args1)), at(5));
                    gpu.device.CreateUnorderedAccessView(&u_bin_list1, None, Some(&typed_uav(DXGI_FORMAT_R16_UINT, list_elems as u32)), at(6));
                    gpu.device.CreateUnorderedAccessView(&u_offsets1, None, Some(&typed_uav(u32_fmt, offsets_elems as u32)), at(7));
                } else {
                    gpu.device.CreateUnorderedAccessView(None, None, Some(&null_raw_uav), at(5));
                    gpu.device.CreateUnorderedAccessView(None, None, Some(&typed_uav(DXGI_FORMAT_R16_UINT, 0)), at(6));
                    gpu.device.CreateUnorderedAccessView(None, None, Some(&typed_uav(u32_fmt, 0)), at(7));
                }
                gpu.device.CreateUnorderedAccessView(&u_offsets0, None, Some(&typed_uav(u32_fmt, offsets_elems as u32)), at(8));
                gpu.device.CreateUnorderedAccessView(&u_bin_list0, None, Some(&typed_uav(DXGI_FORMAT_R16_UINT, list_elems as u32)), at(9));
            }

            gpu.run(|l| {
                for r in [&t_meta, &t_counts0, &t_counts1] {
                    turn_buf(l, r, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE);
                }
                for r in [&u_totals, &u_args0, &u_args1, &u_bin_list1, &u_offsets1, &u_offsets0, &u_bin_list0] {
                    turn_buf(l, r, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
                }
                // SAFETY: all bound views, root signature, and PSO outlive `gpu.run`.
                unsafe {
                    l.SetDescriptorHeaps(&[Some(self.heap.clone())]);
                    l.SetComputeRootSignature(&self.signature);
                    l.SetPipelineState(pso);
                    l.SetComputeRoot32BitConstants(0, 12, ud.as_ptr().cast(), 0);
                    l.SetComputeRootDescriptorTable(1, self.heap.GetGPUDescriptorHandleForHeapStart());
                    l.Dispatch(case.dispatch_groups, 1, 1);
                }
                for r in [&u_totals, &u_args0, &u_args1, &u_bin_list1, &u_offsets1, &u_offsets0, &u_bin_list0] {
                    turn_buf(l, r, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
                }
                for r in [&t_meta, &t_counts0, &t_counts1] {
                    turn_buf(l, r, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON);
                }
            });

            let tot_words = bytes_to_u32(&gpu.read_buffer(&u_totals, 0, totals_len as u64));
            let a0_words = bytes_to_u32(&gpu.read_buffer(&u_args0, 0, args0_len as u64));
            let a1_words = bytes_to_u32(&gpu.read_buffer(&u_args1, 0, args1_len as u64));
            let offsets0 = bytes_to_u32(&gpu.read_buffer(&u_offsets0, 0, (n_bins * 4) as u64));
            let offsets1 = bytes_to_u32(&gpu.read_buffer(&u_offsets1, 0, (n_bins * 4) as u64));
            let bin_list0 = bytes_to_u16(&gpu.read_buffer(&u_bin_list0, 0, (list_elems * 2) as u64));
            let bin_list1 = bytes_to_u16(&gpu.read_buffer(&u_bin_list1, 0, (list_elems * 2) as u64));

            let poison_ok = tot_words[..tot_s].iter().all(|&w| w == POISON)
                && a0_words[..args0_s].iter().all(|&w| w == POISON)
                && a1_words[..args1_s].iter().all(|&w| w == POISON);

            let parse_args = |words: &[u32], shift: usize| -> Vec<[u32; 3]> {
                (0..n_types)
                    .map(|ty| [words[shift + ty * 8], words[shift + ty * 8 + 1], words[shift + ty * 8 + 2]])
                    .collect()
            };

            results.push(RunOut {
                totals: [tot_words[tot_s], tot_words[tot_s + 1]],
                args0: parse_args(&a0_words, args0_s),
                args1: parse_args(&a1_words, args1_s),
                offsets0,
                offsets1,
                bin_list0,
                bin_list1,
                poison_ok,
            });
        }
        results
    }
}

/// CPU reference expectations for a [`Case`].
struct Expected {
    totals: [u32; 2],
    args0: Vec<[u32; 3]>,
    args1: Vec<[u32; 3]>,
    /// Sorted list of active bin IDs per shader type for list 0 and list 1.
    bins0: Vec<Vec<u16>>,
    bins1: Vec<Vec<u16>>,
}

fn compute_expected(case: &Case) -> Expected {
    let n_types = case.num_shader_types as usize;
    let wave_tile = case.wave_tile.max(1);
    let mut totals = case.init_totals;
    let mut args0 = vec![[0u32, 0u32, 1u32]; n_types];
    let mut args1 = vec![[0u32, 0u32, 1u32]; n_types];
    let mut bins0 = vec![Vec::new(); n_types];
    let mut bins1 = vec![Vec::new(); n_types];

    let start_bin = (case.first_group_x * 64) as usize;
    let end_bin = ((case.first_group_x + case.dispatch_groups) * 64).min(case.num_bins) as usize;
    for bin in start_bin..end_bin {
        let c0 = case.counts0[bin];
        let c1 = if case.has_second { case.counts1[bin] } else { 0 };
        if c0 == 0 && c1 == 0 {
            continue;
        }
        let st = if bin as u32 == case.num_bins - 1 {
            (case.num_shader_types - 1) as usize
        } else if bin as u32 == case.num_bins - 2 {
            (case.num_shader_types - 2) as usize
        } else {
            case.meta_types[bin] as usize
        };
        if c0 != 0 {
            totals[0] = totals[0].wrapping_add(c0);
            let gx = (c0 - 1) / wave_tile + 1;
            args0[st][0] = args0[st][0].max(gx);
            args0[st][1] += 1;
            bins0[st].push(bin as u16);
        }
        if c1 != 0 {
            totals[1] = totals[1].wrapping_add(c1);
            let gx = (c1 - 1) / wave_tile + 1;
            args1[st][0] = args1[st][0].max(gx);
            args1[st][1] += 1;
            bins1[st].push(bin as u16);
        }
    }
    Expected { totals, args0, args1, bins0, bins1 }
}

/// Validates a run's outputs against `exp` (and checks that active `[offset, offset + count)` ranges
/// partition `[init_total, final_total)` cleanly with intra-group prefix monotonicity).
fn verify_run(case: &Case, exp: &Expected, out: &RunOut, require_empty_written: bool, tag: &str) -> Result<(), String> {
    if !out.poison_ok {
        return Err(format!("{tag}: wrote before raw_shifts into poison words"));
    }
    if out.totals != exp.totals {
        return Err(format!("{tag}: totals {:?} != expected {:?}", out.totals, exp.totals));
    }
    if out.args0 != exp.args0 {
        return Err(format!("{tag}: args0 {:?} != expected {:?}", out.args0, exp.args0));
    }
    if case.has_second && out.args1 != exp.args1 {
        return Err(format!("{tag}: args1 {:?} != expected {:?}", out.args1, exp.args1));
    }

    let n_bins = case.num_bins as usize;
    let start_bin = (case.first_group_x * 64) as usize;
    let end_bin = ((case.first_group_x + case.dispatch_groups) * 64).min(case.num_bins) as usize;

    let check_stream = |stream: usize,
                        counts: &[u32],
                        offsets: &[u32],
                        args: &[[u32; 3]],
                        bin_list: &[u16],
                        exp_bins: &[Vec<u16>],
                        init_total: u32,
                        final_total: u32|
     -> Result<(), String> {
        // 1. Check bin_list multiset equality per shader type and untouched sentinels past `bin_count`.
        for (st, want) in exp_bins.iter().enumerate() {
            let count = args[st][1] as usize;
            let base = st * n_bins;
            let mut got: Vec<u16> = bin_list[base..base + count].to_vec();
            got.sort_unstable();
            if got != *want {
                return Err(format!("{tag} stream{stream} st{st}: bin_list {got:?} != expected {want:?}"));
            }
            // Check first untouched slot past `count` still holds sentinel.
            if count < n_bins && bin_list[base + count] != LIST_SENTINEL {
                return Err(format!(
                    "{tag} stream{stream} st{st}: slot {count} clobbered ({:#x})",
                    bin_list[base + count]
                ));
            }
        }

        // 2. Check active-bin `[offset, offset + count)` partition & intra-group prefix order.
        let mut ranges: Vec<(u64, u64, usize)> = Vec::new();
        for g in 0..case.dispatch_groups as usize {
            let g_start = ((case.first_group_x as usize + g) * 64).min(n_bins);
            let g_end = (g_start + 64).min(n_bins);
            let mut prev_end: Option<u64> = None;
            for bin in g_start..g_end {
                let c = counts[bin];
                if c == 0 {
                    if require_empty_written && (offsets[bin] == OFFSET_SENTINEL || offsets[bin] > final_total) {
                        return Err(format!(
                            "{tag} stream{stream}: empty bin {bin} offset stale or out of range ({:#x}, final_total={final_total})",
                            offsets[bin]
                        ));
                    }
                    continue;
                }
                let off = u64::from(offsets[bin]);
                if let Some(pe) = prev_end
                    && off != pe
                {
                    return Err(format!(
                        "{tag} stream{stream}: group {g} bin {bin} offset {off} != previous end {pe}"
                    ));
                }
                prev_end = Some(off + u64::from(c));
                ranges.push((off, off + u64::from(c), bin));
            }
        }
        // Bins outside dispatched range must remain untouched.
        for bin in (0..start_bin).chain(end_bin..n_bins) {
            if offsets[bin] != OFFSET_SENTINEL {
                return Err(format!(
                    "{tag} stream{stream}: out-of-dispatch bin {bin} clobbered ({:#x})",
                    offsets[bin]
                ));
            }
        }

        ranges.sort_unstable_by_key(|r| r.0);
        let mut cursor = u64::from(init_total);
        for (lo, hi, bin) in ranges {
            if lo != cursor {
                return Err(format!(
                    "{tag} stream{stream}: partition gap/overlap at bin {bin}: [{lo}, {hi}), expected start {cursor}"
                ));
            }
            cursor = hi;
        }
        if cursor != u64::from(final_total) {
            return Err(format!(
                "{tag} stream{stream}: partition end {cursor} != total {final_total}"
            ));
        }
        Ok(())
    };

    check_stream(0, &case.counts0, &out.offsets0, &out.args0, &out.bin_list0, &exp.bins0, case.init_totals[0], exp.totals[0])?;
    if case.has_second {
        check_stream(1, &case.counts1, &out.offsets1, &out.args1, &out.bin_list1, &exp.bins1, case.init_totals[1], exp.totals[1])?;
    }
    Ok(())
}

/// Compares `a` and `b` directly: exact equality on `totals`, `args0/1`, sorted `bin_list0/1`, and
/// bit-exact active `offsets0/1` on single-group dispatches (where atomic ordering is unique).
fn compare_outputs(case: &Case, a: &RunOut, b: &RunOut, tag: &str) -> Result<(), String> {
    if a.totals != b.totals {
        return Err(format!("{tag}: totals differ: theirs={:?} ours={:?}", a.totals, b.totals));
    }
    if a.args0 != b.args0 {
        return Err(format!("{tag}: args0 differ: theirs={:?} ours={:?}", a.args0, b.args0));
    }
    if case.has_second && a.args1 != b.args1 {
        return Err(format!("{tag}: args1 differ: theirs={:?} ours={:?}", a.args1, b.args1));
    }
    if case.dispatch_groups == 1 {
        let start = (case.first_group_x * 64) as usize;
        let end = ((case.first_group_x + 1) * 64).min(case.num_bins) as usize;
        for bin in start..end {
            if case.counts0[bin] != 0 && a.offsets0[bin] != b.offsets0[bin] {
                return Err(format!(
                    "{tag}: single-group active bin {bin} offset0 theirs={} ours={}",
                    a.offsets0[bin], b.offsets0[bin]
                ));
            }
            if case.has_second && case.counts1[bin] != 0 && a.offsets1[bin] != b.offsets1[bin] {
                return Err(format!(
                    "{tag}: single-group active bin {bin} offset1 theirs={} ours={}",
                    a.offsets1[bin], b.offsets1[bin]
                ));
            }
        }
    }
    Ok(())
}

fn build_cases() -> Vec<Case> {
    let mut rng = numbers(0x8dd8_d739);
    let rand_meta = |n: usize, types: u32, rng: &mut dyn FnMut() -> u32| -> Vec<u32> {
        let usable = types.saturating_sub(2).max(1);
        (0..n).map(|_| rng() % usable).collect()
    };

    let mut cases = Vec::new();

    // 1. All bins empty at full game size (16,386 bins, 257 groups, has_second=0 and 1, pre-seeded counters).
    cases.push(Case {
        label: "16386 all_empty s1=off seeded_totals".into(),
        num_shader_types: 12,
        wave_tile: 64,
        has_second: false,
        num_bins: 16_386,
        first_group_x: 0,
        dispatch_groups: 257,
        shifts: [1, 2, 3, 0],
        init_totals: [77, 88],
        meta_types: rand_meta(16_386, 12, &mut rng),
        counts0: vec![0; 16_386],
        counts1: vec![0; 16_386],
    });
    cases.push(Case {
        label: "16386 all_empty s1=on seeded_totals".into(),
        num_shader_types: 12,
        wave_tile: 32,
        has_second: true,
        num_bins: 16_386,
        first_group_x: 0,
        dispatch_groups: 257,
        shifts: [3, 1, 2, 3],
        init_totals: [123, 456],
        meta_types: rand_meta(16_386, 12, &mut rng),
        counts0: vec![0; 16_386],
        counts1: vec![0; 16_386],
    });

    // 2. One bin filled: normal bin, num_bins - 2 (CS_RayMiss), num_bins - 1 (CS_ResolveScreenSpace), plus odd num_bins=17.
    for (label, num_bins, bin, has_second) in [
        ("64 one_filled_lane0", 64u32, 0usize, false),
        ("64 one_filled_lane63", 64, 63, true),
        ("17 odd_one_filled_penultimate", 17, 15, true),
        ("17 odd_one_filled_last", 17, 16, false),
        ("16386 rays_off_last_two_only", 16_386, 16_384, false),
    ] {
        let mut c0 = vec![0u32; num_bins as usize];
        let mut c1 = vec![0u32; num_bins as usize];
        c0[bin] = 321;
        if label == "16386 rays_off_last_two_only" {
            c0[16_385] = 1_234_567;
        }
        if has_second {
            c1[bin] = 99;
        }
        cases.push(Case {
            label: label.into(),
            num_shader_types: 8,
            wave_tile: 64,
            has_second,
            num_bins,
            first_group_x: 0,
            dispatch_groups: num_bins.div_ceil(64),
            shifts: [2, 1, 3, 1],
            init_totals: [0, 0],
            meta_types: rand_meta(num_bins as usize, 8, &mut rng),
            counts0: c0,
            counts1: c1,
        });
    }

    // 3. Single group mixed (exact bit-for-bit offset comparison between pack and ours) + large counts near u32::MAX / 4.
    {
        let mut c0 = vec![0u32; 64];
        let mut c1 = vec![0u32; 64];
        for i in [0, 1, 15, 31, 32, 33, 47, 62, 63] {
            c0[i] = 1 + (rng() % 5000);
        }
        for i in [0, 16, 31, 32, 61, 63] {
            c1[i] = 1 + (rng() % 4000);
        }
        cases.push(Case {
            label: "64 single_group_mixed_wave_boundaries".into(),
            num_shader_types: 10,
            wave_tile: 32,
            has_second: true,
            num_bins: 64,
            first_group_x: 0,
            dispatch_groups: 1,
            shifts: [3, 3, 1, 2],
            init_totals: [0, 0],
            meta_types: rand_meta(64, 10, &mut rng),
            counts0: c0,
            counts1: c1,
        });
    }
    {
        let mut c0 = vec![0u32; 64];
        c0[5] = 0xffff_ffe0; // would overflow 32-bit `(c0 + wave_tile - 1)` when `wave_tile = 64`!
        c0[37] = 1;
        cases.push(Case {
            label: "64 large_count_no_overflow".into(),
            num_shader_types: 6,
            wave_tile: 64,
            has_second: false,
            num_bins: 64,
            first_group_x: 0,
            dispatch_groups: 1,
            shifts: [0, 0, 0, 0],
            init_totals: [0, 0],
            meta_types: rand_meta(64, 6, &mut rng),
            counts0: c0,
            counts1: vec![0; 64],
        });
    }

    // 4. All bins filled: exact multiple (128 = 2 groups) and odd size (197 = 4 groups, partial tail of 5 lanes).
    for (label, num_bins, has_second, wave_tile) in [
        ("128 all_filled s1=off", 128u32, false, 64u32),
        ("197 odd_all_filled s1=on", 197, true, 32),
    ] {
        let c0: Vec<u32> = (0..num_bins).map(|i| 1 + (i * 17 + (rng() % 512)) % 2048).collect();
        let c1: Vec<u32> = (0..num_bins).map(|i| if has_second { 1 + (i * 23 + (rng() % 512)) % 2048 } else { 0 }).collect();
        cases.push(Case {
            label: label.into(),
            num_shader_types: 16,
            wave_tile,
            has_second,
            num_bins,
            first_group_x: 0,
            dispatch_groups: num_bins.div_ceil(64),
            shifts: [1, 3, 2, 1],
            init_totals: [0, 0],
            meta_types: rand_meta(num_bins as usize, 16, &mut rng),
            counts0: c0,
            counts1: c1,
        });
    }

    // 5. Non-zero `first_group_x`: dispatch middle window of 3 groups starting at group 2 (bins 128..320).
    {
        let num_bins = 333u32;
        let c0: Vec<u32> = (0..num_bins).map(|i| if i % 5 == 0 { 1 + (rng() % 700) } else { 0 }).collect();
        let c1: Vec<u32> = (0..num_bins).map(|i| if i % 7 == 0 { 1 + (rng() % 700) } else { 0 }).collect();
        cases.push(Case {
            label: "333 first_group_x=2 groups=3".into(),
            num_shader_types: 9,
            wave_tile: 64,
            has_second: true,
            num_bins,
            first_group_x: 2,
            dispatch_groups: 3,
            shifts: [2, 2, 1, 3],
            init_totals: [0, 0],
            meta_types: rand_meta(num_bins as usize, 9, &mut rng),
            counts0: c0,
            counts1: c1,
        });
    }

    // 6. Full game scale (16,386 bins, 257 groups, ~2% sparse hits + last two bins), has_second=1.
    {
        let num_bins = 16_386u32;
        let mut c0 = vec![0u32; num_bins as usize];
        let mut c1 = vec![0u32; num_bins as usize];
        for i in 0..num_bins as usize {
            if rng() % 53 == 0 {
                c0[i] = 1 + (rng() % 4096);
            }
            if rng() % 61 == 0 {
                c1[i] = 1 + (rng() % 4096);
            }
        }
        c0[16_384] = 8192;
        c0[16_385] = 16384;
        c1[16_384] = 4096;
        cases.push(Case {
            label: "16386 sparse_2pct_rays_on s1=on".into(),
            num_shader_types: 24,
            wave_tile: 64,
            has_second: true,
            num_bins,
            first_group_x: 0,
            dispatch_groups: 257,
            shifts: [1, 2, 3, 1],
            init_totals: [0, 0],
            meta_types: rand_meta(num_bins as usize, 24, &mut rng),
            counts0: c0,
            counts1: c1,
        });
    }

    cases
}

/// Analytical GPU sanity check without `render.pack`: verifies our stand-in against the CPU reference
/// across all empty, single-bin, sparse, all-filled, odd-sized, and shifted cases.
#[test]
fn ours_matches_cpu_reference_on_the_card() {
    if PROGRAM.is_empty() {
        return;
    }
    let Some(gpu) = Gpu::get() else { return };
    let h = Harness::new(&gpu);
    let pso = h.pipeline(&gpu, PROGRAM);
    let cases = build_cases();
    for case in &cases {
        let exp = compute_expected(case);
        let [out] = h.run_all(&gpu, case, &[&pso], DXGI_FORMAT_R32_FLOAT).try_into().unwrap();
        verify_run(case, &exp, &out, true, &case.label).unwrap();
    }
    let complaints = gpu.complaints();
    assert!(complaints.is_empty(), "D3D12 debug complaints:\n{}", complaints.join("\n"));
}

/// Runs the pack's own `8dd8d739047fe557` (twice, for its own noise) and ours on identical made-up
/// inputs on the real card across all occupancy, counter, shift, and size regimes.
///
/// `XIAOHU_NATIVE_TEST_PACK=<render.pack>`.
#[test]
#[ignore = "needs the pack (a player's own, NVIDIA's) and compiled 8dd8d739047fe557.fast.dxil"]
fn they_say_what_the_titles_own_program_says() {
    use super::super::desc::Stage;
    use super::super::pack::{Pack, tests::real};
    let Some(gpu) = Gpu::get() else { return };
    assert!(!PROGRAM.is_empty(), "8dd8d739047fe557.fast.dxil is empty; run native/tools/h3-standins.ps1 first");
    let pack = Pack::open(&real()).unwrap();
    let theirs = pack.program(OFFSETS, Stage::Compute).unwrap().code;
    assert!(*theirs != *PROGRAM, "8dd8d739047fe557: this is ours already");
    assert_eq!(super::declared(&theirs), super::declared(PROGRAM), "8dd8d739047fe557: this pack's binds something else, and stays");

    let h = Harness::new(&gpu);
    let pso_theirs = h.pipeline(&gpu, &theirs);
    let pso_ours = h.pipeline(&gpu, PROGRAM);
    let cases = build_cases();

    let mut faults = Vec::new();
    let mut self_offset_reorder = 0usize;
    for case in &cases {
        let exp = compute_expected(case);
        let [a, a2, b]: [RunOut; 3] = h.run_all(&gpu, case, &[&pso_theirs, &pso_theirs, &pso_ours], DXGI_FORMAT_R32_FLOAT).try_into().unwrap();

        if let Err(e) = verify_run(case, &exp, &a, true, &format!("{} [pack-1]", case.label)) {
            faults.push(e);
        }
        if let Err(e) = verify_run(case, &exp, &a2, true, &format!("{} [pack-2]", case.label)) {
            faults.push(e);
        }
        if let Err(e) = verify_run(case, &exp, &b, true, &format!("{} [ours]", case.label)) {
            faults.push(e);
        }
        if let Err(e) = compare_outputs(case, &a, &a2, &format!("{} [pack self-noise]", case.label)) {
            faults.push(e);
        }
        if let Err(e) = compare_outputs(case, &a, &b, &format!("{} [pack vs ours]", case.label)) {
            faults.push(e);
        }
        let reordered = a
            .offsets0
            .iter()
            .zip(&a2.offsets0)
            .enumerate()
            .filter(|&(i, (x, y))| case.counts0[i] != 0 && x != y)
            .count();
        self_offset_reorder += reordered;
        println!(
            "{}: totals={:?}, active0={}, active1={}, pack self-reorder={reordered}",
            case.label,
            b.totals,
            b.args0.iter().map(|a| a[1]).sum::<u32>(),
            b.args1.iter().map(|a| a[1]).sum::<u32>(),
        );
    }
    println!("8dd8d739047fe557: {} cases checked; pack-vs-pack multi-group offset reorder count={self_offset_reorder}", cases.len());
    let complaints = gpu.complaints();
    if !complaints.is_empty() {
        faults.push(format!("D3D12 debug complaints:\n{}", complaints.join("\n")));
    }
    assert!(faults.is_empty(), "{} faults:\n{}", faults.len(), faults.join("\n"));
}
