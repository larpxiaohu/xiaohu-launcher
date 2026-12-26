//! Offline deterministic compute replay & GPU timing runner (`victory.exe replay-compute`).
//!
//! Creates a standalone D3D12 device (hardware adapter by default, or WARP via
//! `--warp` / `XIAOHU_WARP=1`), translates each captured console compute program
//! with the current build (honouring `--set NAME=VALUE` shader switches), executes
//! every replayable dispatch `N` times from its captured pre-dispatch inputs,
//! verifies every captured UAV output bit-for-bit, and reports per-program median
//! GPU card time from D3D12 timestamp queries.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::Interface;

use xiaohu_shader::RootType;
use xiaohu_shader::emit::{
    HostShader, ROOT_CBV_SPACE, SAMPLER_SPACE, SLOT_FAULTS, SLOT_MEMORY, SLOT_SHIFTS, SLOT_STRIDES,
    SLOT_TABLES, USER_DATA_SPACE, USER_GROUP_BASE, USER_MEMORY_BASE, USER_QUAD_MASK,
    USER_TABLE_WORD, USER_VIEW_BIAS, USER_ZERO, sites,
};

use super::format::{
    self, BufferViewData, DispatchRecord, FLAG_INCOMPLETE_INPUT, FLAG_INCOMPLETE_OUTPUT, FLAG_ROWS,
    FLAG_USES_DYNAMIC_HEAP, FLAG_USES_MEMORY, FLAG_USES_RTAS, Manifest, ProgramEntry, SamplerData,
    SubresourceData, TableEntryKind, TextureViewData,
};

/// Size of the replay shader-visible CBV/SRV/UAV heap (last slot is the null slot).
const REPLAY_VIEW_HEAP_SIZE: u32 = 4096;
/// Size of the replay shader-visible sampler heap.
const REPLAY_SAMPLER_HEAP_SIZE: u32 = 256;
/// Maximum number of timed runs batched into a single command list.
const RUNS_PER_BATCH: u32 = 32;

/// Options for [`run_replay`].
#[derive(Debug, Clone)]
pub struct ReplayOptions {
    pub folder: PathBuf,
    pub runs: u32,
    pub warp: bool,
    pub filter: Option<String>,
    pub no_replace: bool,
    /// Runs records of one-group dispatches ([`FLAG_ROWS`]) as one dispatch each, as
    /// `XIAOHU_FUSE_GROUPS=1` does in the game.
    pub fuse: bool,
}

impl Default for ReplayOptions {
    fn default() -> Self {
        Self {
            folder: PathBuf::new(),
            runs: 11,
            warp: false,
            filter: None,
            no_replace: false,
            fuse: crate::fuse_groups::enabled(),
        }
    }
}

/// First differing byte detected between replay output and captured ground truth.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ByteDiff {
    pub dispatch_id: u32,
    pub output_name: String,
    pub byte_offset: u64,
    pub expected: u8,
    pub actual: u8,
    pub expected_len: usize,
    pub actual_len: usize,
}

/// Aggregated replay results for one unique compute program hash.
#[derive(Debug, Clone)]
pub struct ProgramReport {
    pub hash: String,
    pub dispatches_total: usize,
    pub dispatches_executed: usize,
    pub dispatches_skipped: usize,
    pub skip_reasons: Vec<String>,
    pub exact: bool,
    pub first_diff: Option<ByteDiff>,
    /// Sum of per-dispatch median card times (microseconds) for all executed
    /// dispatches of this program in the captured frame.
    pub median_us: f64,
    pub compile_error: Option<String>,
}

/// Complete replay summary across all programs in the captured frame.
#[derive(Debug, Clone)]
pub struct ReplayReport {
    pub frame: u64,
    pub adapter_name: String,
    pub runs: u32,
    pub programs: Vec<ProgramReport>,
    pub dispatches_total: usize,
    pub dispatches_executed: usize,
    pub dispatches_skipped: usize,
    pub any_diff: bool,
    pub any_compile_error: bool,
}

/// Formats a [`ReplayReport`] as a concise human- and machine-readable table.
pub fn format_report(report: &ReplayReport) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "replay-compute: frame {} on {} ({} timed run(s) per dispatch)",
        report.frame, report.adapter_name, report.runs
    );
    for p in &report.programs {
        if let Some(err) = &p.compile_error {
            let _ = writeln!(
                out,
                "program {}  dispatches=0/{}  exact=no   median_us=0.00  compile_error={}",
                p.hash, p.dispatches_total, err
            );
            continue;
        }
        let exact_str = if p.dispatches_executed == 0 {
            "skip"
        } else if p.exact {
            "yes "
        } else {
            "no  "
        };
        let _ = write!(
            out,
            "program {}  dispatches={}/{}  exact={}  median_us={:.2}",
            p.hash, p.dispatches_executed, p.dispatches_total, exact_str, p.median_us
        );
        if let Some(diff) = &p.first_diff {
            if diff.expected_len != diff.actual_len && diff.byte_offset == diff.expected_len.min(diff.actual_len) as u64 {
                let _ = write!(
                    out,
                    "  diff=dispatch#{} {} len expected={} got={}",
                    diff.dispatch_id, diff.output_name, diff.expected_len, diff.actual_len
                );
            } else {
                let _ = write!(
                    out,
                    "  diff=dispatch#{} {} byte {} expected=0x{:02x} got=0x{:02x}",
                    diff.dispatch_id, diff.output_name, diff.byte_offset, diff.expected, diff.actual
                );
            }
        }
        if p.dispatches_skipped > 0 {
            let _ = write!(
                out,
                "  skipped={} ({})",
                p.dispatches_skipped,
                p.skip_reasons.join(", ")
            );
        }
        out.push('\n');
    }
    let total_us: f64 = report.programs.iter().map(|p| p.median_us).sum();
    let status = if report.any_diff || report.any_compile_error {
        "FAIL"
    } else {
        "OK"
    };
    let _ = writeln!(
        out,
        "TOTAL: {status} | programs={} dispatches={}/{} skipped={} total_median_us={:.2}",
        report.programs.len(),
        report.dispatches_executed,
        report.dispatches_total,
        report.dispatches_skipped,
        total_us
    );
    out
}

// ----------------------------------------------------------------------------
// Standalone D3D12 device wrapper

struct ReplayDevice {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    allocator: ID3D12CommandAllocator,
    fence: ID3D12Fence,
    fence_val: u64,
    timestamp_freq: u64,
    adapter_name: String,
    view_step: usize,
    sampler_step: usize,
}

impl ReplayDevice {
    fn open(force_warp: bool) -> Result<Self> {
        let use_warp = force_warp || std::env::var("XIAOHU_WARP").is_ok_and(|v| v.trim() == "1");
        // SAFETY: standard D3D12/DXGI initialization.
        unsafe {
            if std::env::var_os("XIAOHU_D3D12_DEBUG").is_some() {
                let mut debug: Option<ID3D12Debug> = None;
                if D3D12GetDebugInterface(&mut debug).is_ok()
                    && let Some(debug) = debug
                {
                    debug.EnableDebugLayer();
                }
            }
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))
                .context("CreateDXGIFactory2 failed")?;
            let mut device_opt: Option<ID3D12Device> = None;
            let adapter: IDXGIAdapter1 = if use_warp {
                let warp: IDXGIAdapter1 = factory
                    .EnumWarpAdapter()
                    .context("EnumWarpAdapter failed")?;
                let desc = warp.GetDesc1().context("WARP adapter GetDesc1 failed")?;
                if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0 {
                    bail!(
                        "WARP unavailable: DXGI returned {:04x}:{:04x} (flags {:#x})",
                        desc.VendorId,
                        desc.DeviceId,
                        desc.Flags
                    );
                }
                D3D12CreateDevice(&warp, D3D_FEATURE_LEVEL_12_0, &mut device_opt)
                    .context("D3D12CreateDevice(WARP) failed")?;
                warp
            } else {
                D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device_opt)
                    .context("D3D12CreateDevice(default) failed")?;
                let dev = device_opt.as_ref().context("D3D12CreateDevice returned null")?;
                factory
                    .EnumAdapterByLuid(dev.GetAdapterLuid())
                    .context("EnumAdapterByLuid failed")?
            };
            let device = device_opt.context("D3D12CreateDevice returned null")?;
            let desc = adapter.GetDesc1().context("GetDesc1 failed")?;
            let nul = desc
                .Description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.Description.len());
            let adapter_name = String::from_utf16_lossy(&desc.Description[..nul]);

            // Verify Shader Model 6.6 support (required for SM 6.6 direct heap indexing).
            let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL {
                HighestShaderModel: D3D_SHADER_MODEL_6_6,
            };
            device
                .CheckFeatureSupport(
                    D3D12_FEATURE_SHADER_MODEL,
                    (&raw mut sm).cast(),
                    size_of_val(&sm) as u32,
                )
                .context("CheckFeatureSupport(SHADER_MODEL) failed")?;
            if sm.HighestShaderModel.0 < D3D_SHADER_MODEL_6_6.0 {
                bail!(
                    "adapter {adapter_name} supports SM {:#x} only (SM 6.6 required)",
                    sm.HighestShaderModel.0
                );
            }

            // Configure translator host capabilities to match the active adapter
            // (honouring explicit XIAOHU_HOST_* overrides when passed via --set).
            let mut opts1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
            let _ = device.CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS1,
                (&raw mut opts1).cast(),
                size_of_val(&opts1) as u32,
            );
            let env_bool = |k: &str| -> Option<bool> {
                std::env::var(k).ok().and_then(|v| {
                    let s = v.trim();
                    if s == "1" || s.eq_ignore_ascii_case("true") || s.eq_ignore_ascii_case("on") {
                        Some(true)
                    } else if s == "0"
                        || s.eq_ignore_ascii_case("false")
                        || s.eq_ignore_ascii_case("off")
                    {
                        Some(false)
                    } else {
                        None
                    }
                })
            };
            let min_wave = opts1.WaveLaneCountMin.max(4);
            let max_wave = std::env::var("XIAOHU_HOST_MAX_WAVE")
                .ok()
                .and_then(|v| v.trim().parse::<u32>().ok())
                .filter(|&n| n == 32 || n == 64)
                .unwrap_or_else(|| opts1.WaveLaneCountMax.max(32));
            let is_nvidia = env_bool("XIAOHU_HOST_NVIDIA").unwrap_or(desc.VendorId == 0x10DE);
            let is_amd = env_bool("XIAOHU_HOST_AMD").unwrap_or(desc.VendorId == 0x1002);
            let is_intel = env_bool("XIAOHU_HOST_INTEL").unwrap_or(desc.VendorId == 0x8086);

            xiaohu_shader::emit::set_wave_lane_count_min(min_wave);
            xiaohu_shader::emit::set_host_max_wave(max_wave);
            xiaohu_shader::emit::set_host_nvidia(is_nvidia);
            xiaohu_shader::emit::set_host_is_amd(is_amd);
            xiaohu_shader::emit::set_host_is_amd_gfx12(
                is_amd && crate::amdgen::generation(desc.DeviceId) == Some(crate::amdgen::AmdGen::Rdna4),
            );
            xiaohu_shader::emit::set_host_intel(is_intel);
            xiaohu_shader::emit::set_view_heap_limit(REPLAY_VIEW_HEAP_SIZE - 1);
            xiaohu_shader::emit::set_view_title_limit(REPLAY_VIEW_HEAP_SIZE - 2);

            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })
                .context("CreateCommandQueue failed")?;
            let allocator: ID3D12CommandAllocator = device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .context("CreateCommandAllocator failed")?;
            let fence: ID3D12Fence = device
                .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                .context("CreateFence failed")?;
            let timestamp_freq = queue
                .GetTimestampFrequency()
                .context("GetTimestampFrequency failed")?
                .max(1);
            let view_step = device
                .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                as usize;
            let sampler_step = device
                .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER)
                as usize;

            Ok(Self {
                device,
                queue,
                allocator,
                fence,
                fence_val: 0,
                timestamp_freq,
                adapter_name,
                view_step,
                sampler_step,
            })
        }
    }

    fn make_buffer(
        &self,
        heap_type: D3D12_HEAP_TYPE,
        bytes: u64,
        flags: D3D12_RESOURCE_FLAGS,
        state: D3D12_RESOURCE_STATES,
    ) -> Result<ID3D12Resource> {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: heap_type,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: bytes.max(256),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: flags,
        };
        let mut res: Option<ID3D12Resource> = None;
        // SAFETY: valid committed buffer creation on live device.
        unsafe {
            self.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut res)
                .with_context(|| format!("CreateCommittedResource(buffer {bytes}B) failed"))?;
        }
        res.context("CreateCommittedResource returned null")
    }

    fn make_upload_with_bytes(&self, data: &[u8], min_size: u64) -> Result<ID3D12Resource> {
        let cap = (data.len() as u64).max(min_size).next_multiple_of(256);
        let buf = self.make_buffer(
            D3D12_HEAP_TYPE_UPLOAD,
            cap,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )?;
        // SAFETY: upload heap buffer mapping and initialization.
        unsafe {
            let mut ptr = std::ptr::null_mut();
            buf.Map(0, None, Some(&mut ptr))
                .context("Map(upload) failed")?;
            std::ptr::write_bytes(ptr.cast::<u8>(), 0, cap as usize);
            if !data.is_empty() {
                std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.cast::<u8>(), data.len());
            }
            buf.Unmap(0, None);
        }
        Ok(buf)
    }

    fn make_texture(
        &self,
        t: &TextureViewData,
        allow_uav: bool,
    ) -> Result<(ID3D12Resource, D3D12_RESOURCE_DESC)> {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let mut flags = D3D12_RESOURCE_FLAG_NONE;
        if allow_uav {
            flags |= D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        }
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION(t.dimension as i32),
            Alignment: 0,
            Width: t.width.max(1),
            Height: t.height.max(1),
            DepthOrArraySize: t.depth_or_array.max(1),
            MipLevels: t.mip_levels.max(1),
            Format: DXGI_FORMAT(t.resource_format as i32),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: flags,
        };
        let mut res: Option<ID3D12Resource> = None;
        // SAFETY: valid committed texture creation on live device.
        unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut res,
                )
                .with_context(|| {
                    format!(
                        "CreateCommittedResource(tex dim={} {}x{}x{} fmt={}) failed",
                        t.dimension, t.width, t.height, t.depth_or_array, t.resource_format
                    )
                })?;
        }
        Ok((res.context("CreateCommittedResource(tex) returned null")?, desc))
    }

    fn run_list(&mut self, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> Result<()> {
        // SAFETY: synchronous single-threaded list submission and fence wait.
        unsafe {
            self.allocator.Reset().context("allocator Reset failed")?;
            let list: ID3D12GraphicsCommandList = self
                .device
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &self.allocator, None)
                .context("CreateCommandList failed")?;
            record(&list);
            list.Close().context("list Close failed")?;
            let cmd_list: ID3D12CommandList = list.cast().context("cast ID3D12CommandList")?;
            self.queue.ExecuteCommandLists(&[Some(cmd_list)]);
            self.fence_val += 1;
            self.queue
                .Signal(&self.fence, self.fence_val)
                .context("queue Signal failed")?;
            let event = CreateEventW(None, false, false, None).context("CreateEventW failed")?;
            self.fence
                .SetEventOnCompletion(self.fence_val, event)
                .context("SetEventOnCompletion failed")?;
            let wait = WaitForSingleObject(event, 60_000);
            let _ = CloseHandle(event);
            if wait != WAIT_OBJECT_0 {
                bail!("GPU fence wait timed out or failed ({wait:?})");
            }
            self.device
                .GetDeviceRemovedReason()
                .context("D3D12 device removed during replay")?;
        }
        Ok(())
    }
}

fn transition_barrier(
    res: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: caller ensures `res` outlives the `ResourceBarrier` call.
                pResource: unsafe { std::mem::transmute_copy(res) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

fn uav_barrier() -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER::default()),
        },
    }
}

// ----------------------------------------------------------------------------
// Compute pipeline compilation

struct CompiledProgram {
    container: Vec<u8>,
    console_layout: bool,
    replaced: bool,
    shader: HostShader,
    root_sig: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    user_data_param: Option<(u32, u32)>,
    root_cbvs: Vec<(u8, u32)>,
    root_srvs: Vec<(u8, u32)>,
    root_uavs: Vec<(u8, u32)>,
    /// The form that takes each group's root constants from a row (`crate::fuse_groups`).
    fused: Option<ID3D12PipelineState>,
}

/// The other form of `prog` for records of one-group dispatches.
fn fused_form(dev: &ReplayDevice, prog: &CompiledProgram) -> Result<ID3D12PipelineState> {
    let shader = xiaohu_shader::emit::with_fused_groups(|| xiaohu_shader::emit::translate(&prog.container))
        .map_err(|e| anyhow::anyhow!("fused groups: {e}"))?;
    if !crate::fuse_groups::same_interface(&prog.shader, &shader) || shader.user_data_dwords() as usize > crate::fuse_groups::ROW {
        bail!("fused groups: the other form binds something else");
    }
    // SAFETY: the root signature and the code live through the call.
    unsafe {
        dev.device
            .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&prog.root_sig),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: shader.dxil.as_ptr().cast(),
                    BytecodeLength: shader.dxil.len(),
                },
                ..Default::default()
            })
            .context("fused groups: CreateComputePipelineState")
    }
}

fn compile_program(
    dev: &ReplayDevice,
    folder: &Path,
    entry: &ProgramEntry,
    no_replace: bool,
) -> Result<CompiledProgram> {
    let container = format::read_program(folder, entry)
        .with_context(|| format!("failed to read program {}", entry.hash))?;
    let want_replace = !no_replace && (entry.replaced || std::env::var_os("XIAOHU_SHADER_REPLACE").is_some());
    let console = (want_replace && crate::shader_replace::has(&entry.hash, "compute"))
        || u64::from_str_radix(&entry.hash, 16)
            .is_ok_and(|hash| crate::pipeline::visibility_program_hashes().any(|h| h == hash));
    let mut host_shader = if console {
        xiaohu_shader::emit::with_console_layout(|| xiaohu_shader::emit::translate(&container))
    } else {
        xiaohu_shader::emit::translate(&container)
    }
    .map_err(|e| anyhow::anyhow!("translate failed for {}: {e}", entry.hash))?;
    let replaced = if want_replace {
        crate::shader_replace::apply(&entry.hash, "compute", &mut host_shader, console).is_some()
    } else {
        false
    };

    let mut params: Vec<D3D12_ROOT_PARAMETER1> = Vec::new();
    let mut ranges: Vec<D3D12_DESCRIPTOR_RANGE1> = Vec::new();
    let mut range_fixups: Vec<(usize, usize)> = Vec::new();
    let mut user_data_param = None;
    let mut root_cbvs = Vec::new();
    let mut root_srvs = Vec::new();
    let mut root_uavs = Vec::new();

    let dwords = host_shader.user_data_dwords();
    if dwords > 0 {
        user_data_param = Some((params.len() as u32, dwords));
        params.push(D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: USER_DATA_SPACE,
                    Num32BitValues: dwords,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        });
    }

    for (slots, kind, out) in [
        (&host_shader.root_cbvs, D3D12_ROOT_PARAMETER_TYPE_CBV, &mut root_cbvs),
        (&host_shader.root_srvs, D3D12_ROOT_PARAMETER_TYPE_SRV, &mut root_srvs),
        (&host_shader.root_uavs, D3D12_ROOT_PARAMETER_TYPE_UAV, &mut root_uavs),
    ] {
        for &slot in slots {
            let is_uav = kind == D3D12_ROOT_PARAMETER_TYPE_UAV;
            let tabled = if is_uav {
                !(slot == SLOT_FAULTS
                    || slot == sites::SLOT_RT_COUNTS
                    || crate::rt::is_positions_slot(slot))
            } else {
                kind == D3D12_ROOT_PARAMETER_TYPE_SRV && slot == SLOT_TABLES
            };
            if tabled {
                let r_idx = ranges.len();
                ranges.push(D3D12_DESCRIPTOR_RANGE1 {
                    RangeType: if is_uav {
                        D3D12_DESCRIPTOR_RANGE_TYPE_UAV
                    } else {
                        D3D12_DESCRIPTOR_RANGE_TYPE_SRV
                    },
                    NumDescriptors: 1,
                    BaseShaderRegister: u32::from(slot),
                    RegisterSpace: ROOT_CBV_SPACE,
                    Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE
                        | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
                    OffsetInDescriptorsFromTableStart: 0,
                });
                let p_idx = params.len();
                out.push((slot, p_idx as u32));
                range_fixups.push((p_idx, r_idx));
                params.push(D3D12_ROOT_PARAMETER1 {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                        DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                            NumDescriptorRanges: 1,
                            pDescriptorRanges: std::ptr::null(),
                        },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                });
            } else {
                out.push((slot, params.len() as u32));
                params.push(D3D12_ROOT_PARAMETER1 {
                    ParameterType: kind,
                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                        Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                            ShaderRegister: u32::from(slot),
                            RegisterSpace: ROOT_CBV_SPACE,
                            Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                        },
                    },
                    ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
                });
            }
        }
    }

    for (p_idx, r_idx) in range_fixups {
        // SAFETY: `ranges` is no longer mutated and outlives serialization below.
        params[p_idx].Anonymous.DescriptorTable.pDescriptorRanges =
            unsafe { ranges.as_ptr().add(r_idx) };
    }

    let samplers: Vec<D3D12_STATIC_SAMPLER_DESC> = host_shader
        .static_samplers
        .iter()
        .enumerate()
        .map(|(n, s)| D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER(s.filter as i32),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE(s.address[0] as i32),
            AddressV: D3D12_TEXTURE_ADDRESS_MODE(s.address[1] as i32),
            AddressW: D3D12_TEXTURE_ADDRESS_MODE(s.address[2] as i32),
            MipLODBias: s.mip_lod_bias,
            MaxAnisotropy: s.max_anisotropy,
            ComparisonFunc: D3D12_COMPARISON_FUNC(s.comparison as i32),
            BorderColor: D3D12_STATIC_BORDER_COLOR(s.border as i32),
            MinLOD: s.min_lod,
            MaxLOD: s.max_lod,
            ShaderRegister: n as u32,
            RegisterSpace: SAMPLER_SPACE,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        })
        .collect();

    let rs_desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: samplers.len() as u32,
                pStaticSamplers: samplers.as_ptr(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                    | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED,
            },
        },
    };

    // SAFETY: live device and descriptor arrays; serialized blob is read before drop.
    let (root_sig, pso) = unsafe {
        let mut blob: Option<ID3DBlob> = None;
        let mut err_blob: Option<ID3DBlob> = None;
        if let Err(e) = D3D12SerializeVersionedRootSignature(&rs_desc, &mut blob, Some(&mut err_blob)) {
            let msg = err_blob
                .map(|b| {
                    let s = std::slice::from_raw_parts(
                        b.GetBufferPointer().cast::<u8>(),
                        b.GetBufferSize(),
                    );
                    String::from_utf8_lossy(s).into_owned()
                })
                .unwrap_or_default();
            bail!("D3D12SerializeVersionedRootSignature failed for {}: {e} {msg}", entry.hash);
        }
        let blob = blob.context("root signature blob missing")?;
        let raw = std::slice::from_raw_parts(
            blob.GetBufferPointer().cast::<u8>(),
            blob.GetBufferSize(),
        );
        let root_sig: ID3D12RootSignature = dev
            .device
            .CreateRootSignature(0, raw)
            .with_context(|| format!("CreateRootSignature failed for {}", entry.hash))?;

        let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root_sig),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: host_shader.dxil.as_ptr().cast(),
                BytecodeLength: host_shader.dxil.len(),
            },
            ..Default::default()
        };
        let pso: ID3D12PipelineState = dev
            .device
            .CreateComputePipelineState(&pso_desc)
            .with_context(|| format!("CreateComputePipelineState failed for {}", entry.hash))?;
        (root_sig, pso)
    };

    Ok(CompiledProgram {
        console_layout: console,
        container,
        replaced,
        shader: host_shader,
        root_sig,
        pso,
        user_data_param,
        root_cbvs,
        root_srvs,
        root_uavs,
        fused: None,
    })
}

fn compile_specialized_pso(
    dev: &ReplayDevice,
    prog: &CompiledProgram,
    rc_map: &HashMap<u8, &[u32]>,
) -> Option<ID3D12PipelineState> {
    if !crate::perf_flags::compute_spec() || prog.replaced {
        return None;
    }
    let watched = crate::pipeline::spec::watched_constants(&prog.shader)?;
    let assumptions: Vec<(u8, u32, u32)> = watched
        .into_iter()
        .map(|(slot, dword)| {
            let val = rc_map
                .get(&slot)
                .and_then(|dw| dw.get(usize::from(dword)))
                .copied()
                .unwrap_or(0);
            (slot, u32::from(dword), val)
        })
        .collect();
    let translate = || xiaohu_shader::emit::translate_assuming(&prog.container, &assumptions);
    let spec_shader = if prog.console_layout {
        xiaohu_shader::emit::with_console_layout(translate)
    } else {
        translate()
    }.ok()?;
    if !crate::pipeline::spec::compatible_interface(&prog.shader, &spec_shader)
        || spec_shader.dxil == prog.shader.dxil
    {
        return None;
    }
    // SAFETY: live device, borrowed root signature outliving `pso_desc`, and valid DXIL slice.
    unsafe {
        let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&prog.root_sig),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: spec_shader.dxil.as_ptr().cast(),
                BytecodeLength: spec_shader.dxil.len(),
            },
            ..Default::default()
        };
        dev.device.CreateComputePipelineState(&pso_desc).ok()
    }
}

// ----------------------------------------------------------------------------
// Per-dispatch replay & verification

/// The same replay heap slots packed into SLOT_TABLES, with no read past
/// the end of a short list into the next table.
fn replay_table_word(tables: &BTreeMap<u8, BTreeMap<u32, u32>>, slot: u8, entry: u32, null: u32) -> u32 {
    tables.get(&slot).and_then(|words| words.get(&entry)).copied().unwrap_or(null)
}

/// Shift words (`XIAOHU_SHIFT_WORDS`) in a replay: each list word takes its slot's shift, as
/// `State::stand` packs them, and the table bound for the shifts is the joined one
/// (`xiaohu_shader::emit::JOINED_SHIFT`), returned.
fn replay_shift_words(tables: &mut BTreeMap<u8, BTreeMap<u32, u32>>, shifts: &[u32], strides: &[u32]) -> Vec<u32> {
    for word in tables.values_mut().flat_map(|words| words.values_mut()) {
        *word = crate::draw::pack_table_word(*word, shifts.get(*word as usize).copied().unwrap_or(0));
    }
    strides
        .iter()
        .zip(shifts)
        .map(|(stride, &shift)| stride & !xiaohu_shader::emit::JOINED_SHIFT | xiaohu_shader::emit::joined_shift(shift))
        .collect()
}

fn skip_reason(d: &DispatchRecord) -> Option<&'static str> {
    if d.flags & FLAG_USES_RTAS != 0 {
        return Some("uses ray-tracing structures");
    }
    if d.flags & FLAG_USES_MEMORY != 0 {
        return Some("uses raw memory directory");
    }
    if d.flags & FLAG_USES_DYNAMIC_HEAP != 0 {
        return Some("uses dynamic heap indexing");
    }
    if d.flags & FLAG_INCOMPLETE_INPUT != 0 {
        return Some("incomplete input capture");
    }
    if d.flags & FLAG_INCOMPLETE_OUTPUT != 0 {
        return Some("incomplete output capture");
    }
    if d.groups.contains(&0) {
        return Some("zero dispatch size");
    }
    None
}

struct ReplayBuffer {
    upload: ID3D12Resource,
    default: ID3D12Resource,
    byte_len: u64,
    is_uav: bool,
}

struct SubUpload {
    subresource: u32,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    upload: ID3D12Resource,
}

struct ReplayTexture {
    default: ID3D12Resource,
    desc: D3D12_RESOURCE_DESC,
    uploads: Vec<SubUpload>,
    is_uav: bool,
}

struct ExpectedBufferOutput {
    name: String,
    default: ID3D12Resource,
    readback: ID3D12Resource,
    expected: Vec<u8>,
}

struct ExpectedTextureOutput {
    name: String,
    default: ID3D12Resource,
    subresource: u32,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    row_bytes: usize,
    num_rows: usize,
    depth: usize,
    readback: ID3D12Resource,
    expected: Vec<u8>,
}

struct DispatchOutcome {
    first_diff: Option<ByteDiff>,
    median_us: f64,
}

fn load_opt_blob(folder: &Path, blob: Option<[u8; 32]>, byte_len: u64) -> Result<Vec<u8>> {
    match blob {
        Some(h) => format::read_blob(folder, &h).map_err(anyhow::Error::from),
        None => Ok(vec![0u8; byte_len as usize]),
    }
}

fn first_byte_diff(
    dispatch_id: u32,
    output_name: &str,
    expected: &[u8],
    actual: &[u8],
) -> Option<ByteDiff> {
    let common = expected.len().min(actual.len());
    for i in 0..common {
        if expected[i] != actual[i] {
            return Some(ByteDiff {
                dispatch_id,
                output_name: output_name.to_owned(),
                byte_offset: i as u64,
                expected: expected[i],
                actual: actual[i],
                expected_len: expected.len(),
                actual_len: actual.len(),
            });
        }
    }
    if expected.len() != actual.len() {
        return Some(ByteDiff {
            dispatch_id,
            output_name: output_name.to_owned(),
            byte_offset: common as u64,
            expected: expected.get(common).copied().unwrap_or(0),
            actual: actual.get(common).copied().unwrap_or(0),
            expected_len: expected.len(),
            actual_len: actual.len(),
        });
    }
    None
}

fn median(mut values: Vec<f64>) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        0.5 * (values[mid - 1] + values[mid])
    }
}

fn make_sub_upload(
    dev: &ReplayDevice,
    desc: &D3D12_RESOURCE_DESC,
    sub: &SubresourceData,
    packed_bytes: &[u8],
) -> Result<SubUpload> {
    let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut num_rows = 0u32;
    let mut row_bytes = 0u64;
    let mut total = 0u64;
    // SAFETY: valid footprint query.
    unsafe {
        dev.device.GetCopyableFootprints(
            desc,
            sub.subresource,
            1,
            0,
            Some(&mut fp),
            Some(&mut num_rows),
            Some(&mut row_bytes),
            Some(&mut total),
        );
    }
    let pitch = fp.Footprint.RowPitch as usize;
    let rbytes = row_bytes as usize;
    let nrows = num_rows as usize;
    let depth = fp.Footprint.Depth.max(1) as usize;
    let total_rows = nrows.saturating_mul(depth);
    let upload_size = (pitch.saturating_mul(total_rows) as u64).max(256);
    let upload = dev.make_buffer(
        D3D12_HEAP_TYPE_UPLOAD,
        upload_size,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_GENERIC_READ,
    )?;
    // SAFETY: copy tightly packed rows into row-pitch-aligned upload staging buffer.
    unsafe {
        let mut ptr = std::ptr::null_mut();
        upload.Map(0, None, Some(&mut ptr)).context("Map(tex upload)")?;
        let dst = ptr.cast::<u8>();
        std::ptr::write_bytes(dst, 0, upload_size as usize);
        let src_row_bytes = (sub.row_bytes as usize).min(rbytes);
        for r in 0..total_rows {
            let s_off = r.saturating_mul(sub.row_bytes as usize);
            let d_off = r.saturating_mul(pitch);
            if s_off + src_row_bytes <= packed_bytes.len() {
                std::ptr::copy_nonoverlapping(
                    packed_bytes.as_ptr().add(s_off),
                    dst.add(d_off),
                    src_row_bytes,
                );
            }
        }
        upload.Unmap(0, None);
    }
    fp.Offset = 0;
    Ok(SubUpload {
        subresource: sub.subresource,
        footprint: fp,
        upload,
    })
}

fn replay_dispatch(
    dev: &mut ReplayDevice,
    folder: &Path,
    prog: &CompiledProgram,
    d: &DispatchRecord,
    runs: u32,
) -> Result<DispatchOutcome> {
    let null_slot = REPLAY_VIEW_HEAP_SIZE - 1;
    // Create per-dispatch shader-visible descriptor heaps.
    let (view_heap, sampler_heap) = unsafe {
        let vh: ID3D12DescriptorHeap = dev
            .device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: REPLAY_VIEW_HEAP_SIZE,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
            .context("CreateDescriptorHeap(CBV_SRV_UAV)")?;
        let sh: ID3D12DescriptorHeap = dev
            .device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
                NumDescriptors: REPLAY_SAMPLER_HEAP_SIZE,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
            .context("CreateDescriptorHeap(SAMPLER)")?;
        (vh, sh)
    };
    let view_cpu0 = unsafe { view_heap.GetCPUDescriptorHandleForHeapStart().ptr };
    let view_gpu0 = unsafe { view_heap.GetGPUDescriptorHandleForHeapStart().ptr };
    let sampler_cpu0 = unsafe { sampler_heap.GetCPUDescriptorHandleForHeapStart().ptr };

    let view_step = dev.view_step;
    let sampler_step = dev.sampler_step;
    let view_cpu = |slot: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: view_cpu0 + (slot as usize) * view_step,
    };
    let view_gpu = |slot: u32| D3D12_GPU_DESCRIPTOR_HANDLE {
        ptr: view_gpu0 + u64::from(slot) * (view_step as u64),
    };
    let sampler_cpu = |slot: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: sampler_cpu0 + (slot as usize) * sampler_step,
    };

    // Zero buffer for unset root views & null descriptors.
    let zero_buf = dev.make_buffer(
        D3D12_HEAP_TYPE_DEFAULT,
        4096,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COMMON,
    )?;
    let null_srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                FirstElement: 0,
                NumElements: 64,
                StructureByteStride: 0,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
            },
        },
    };
    unsafe {
        dev.device
            .CreateShaderResourceView(None::<&ID3D12Resource>, Some(&null_srv_desc), view_cpu(0));
        dev.device.CreateShaderResourceView(
            None::<&ID3D12Resource>,
            Some(&null_srv_desc),
            view_cpu(null_slot),
        );
        let default_samp = D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        for i in 0..REPLAY_SAMPLER_HEAP_SIZE {
            dev.device.CreateSampler(&default_samp, sampler_cpu(i));
        }
    }

    let mut next_view_slot = 1u32;
    let mut alloc_view_slot = || -> Result<u32> {
        if next_view_slot >= null_slot {
            bail!("replay view heap exhausted (>{null_slot} views in one dispatch)");
        }
        let s = next_view_slot;
        next_view_slot += 1;
        Ok(s)
    };

    let mut shifts = vec![0u32; REPLAY_VIEW_HEAP_SIZE as usize];
    let mut strides = vec![0u32; REPLAY_VIEW_HEAP_SIZE as usize];

    let mut buffers: Vec<ReplayBuffer> = Vec::new();
    let mut textures: Vec<ReplayTexture> = Vec::new();
    let mut expected_buffers: Vec<ExpectedBufferOutput> = Vec::new();
    let mut expected_textures: Vec<ExpectedTextureOutput> = Vec::new();

    // Root CBVs, SRVs, UAVs.
    let mut root_cbv_va: HashMap<u8, u64> = HashMap::new();
    for rb in &d.root_cbvs {
        let data = load_opt_blob(folder, rb.pre_blob, rb.byte_len)?;
        let cap = (data.len() as u64).max(rb.byte_len).max(256).next_multiple_of(256);
        let upload = dev.make_upload_with_bytes(&data, cap)?;
        let default = dev.make_buffer(
            D3D12_HEAP_TYPE_DEFAULT,
            cap,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )?;
        let va = unsafe { default.GetGPUVirtualAddress() };
        root_cbv_va.insert(rb.slot, va);
        buffers.push(ReplayBuffer {
            upload,
            default,
            byte_len: cap,
            is_uav: false,
        });
    }

    let mut root_srv_va: HashMap<u8, (u64, u32)> = HashMap::new();
    for rb in &d.root_srvs {
        let data = load_opt_blob(folder, rb.pre_blob, rb.byte_len)?;
        let cap = (data.len() as u64).max(rb.byte_len).max(256).next_multiple_of(16);
        let upload = dev.make_upload_with_bytes(&data, cap)?;
        let default = dev.make_buffer(
            D3D12_HEAP_TYPE_DEFAULT,
            cap,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )?;
        let va = unsafe { default.GetGPUVirtualAddress() };
        root_srv_va.insert(rb.slot, (va, rb.bias));
        buffers.push(ReplayBuffer {
            upload,
            default,
            byte_len: cap,
            is_uav: false,
        });
    }

    let mut root_uav_gpu: HashMap<u8, (D3D12_GPU_DESCRIPTOR_HANDLE, u32)> = HashMap::new();
    for rb in &d.root_uavs {
        let data = load_opt_blob(folder, rb.pre_blob, rb.byte_len)?;
        let cap = (data.len() as u64).max(rb.byte_len).max(256).next_multiple_of(16);
        let upload = dev.make_upload_with_bytes(&data, cap)?;
        let default = dev.make_buffer(
            D3D12_HEAP_TYPE_DEFAULT,
            cap,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )?;
        let slot = alloc_view_slot()?;
        let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: 0,
                    NumElements: (cap / 4) as u32,
                    StructureByteStride: 0,
                    CounterOffsetInBytes: 0,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                },
            },
        };
        unsafe {
            dev.device.CreateUnorderedAccessView(
                &default,
                None::<&ID3D12Resource>,
                Some(&uav_desc),
                view_cpu(slot),
            );
        }
        root_uav_gpu.insert(rb.slot, (view_gpu(slot), rb.bias));
        if let Some(post_hash) = rb.post_blob {
            let expected = format::read_blob(folder, &post_hash)?;
            let rb_len = (expected.len() as u64).max(16);
            let readback = dev.make_buffer(
                D3D12_HEAP_TYPE_READBACK,
                rb_len,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )?;
            expected_buffers.push(ExpectedBufferOutput {
                name: format!("root_uav[{}]", rb.slot),
                default: default.clone(),
                readback,
                expected,
            });
        }
        buffers.push(ReplayBuffer {
            upload,
            default,
            byte_len: cap,
            is_uav: true,
        });
    }

    // Pre-scan table entries to identify shared resource keys that need UAV flags.
    let mut buf_key_is_uav: HashMap<u64, bool> = HashMap::new();
    let mut tex_key_is_uav: HashMap<u64, bool> = HashMap::new();
    for te in &d.table_entries {
        match &te.kind {
            TableEntryKind::BufferUav(b) if b.resource_key != 0 => {
                buf_key_is_uav.insert(b.resource_key, true);
            }
            TableEntryKind::TextureUav(t) if t.resource_key != 0 => {
                tex_key_is_uav.insert(t.resource_key, true);
            }
            _ => {}
        }
    }

    let mut shared_bufs: HashMap<u64, usize> = HashMap::new();
    let mut shared_texs: HashMap<u64, usize> = HashMap::new();
    let mut view_tables: BTreeMap<u8, BTreeMap<u32, u32>> = BTreeMap::new();
    let mut sampler_tables: BTreeMap<u8, BTreeMap<u32, SamplerData>> = BTreeMap::new();

    for te in &d.table_entries {
        match &te.kind {
            TableEntryKind::Null => {
                view_tables
                    .entry(te.table_slot)
                    .or_default()
                    .insert(te.entry_index, null_slot);
            }
            TableEntryKind::Sampler(s) => {
                sampler_tables
                    .entry(te.table_slot)
                    .or_default()
                    .insert(te.entry_index, *s);
            }
            TableEntryKind::Cbv { byte_len, pre_blob } => {
                let data = load_opt_blob(folder, *pre_blob, *byte_len)?;
                let cap = (data.len() as u64).max(*byte_len).max(16).next_multiple_of(16);
                let upload = dev.make_upload_with_bytes(&data, cap)?;
                let default = dev.make_buffer(
                    D3D12_HEAP_TYPE_DEFAULT,
                    cap,
                    D3D12_RESOURCE_FLAG_NONE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )?;
                let slot = alloc_view_slot()?;
                let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_SRV {
                            FirstElement: 0,
                            NumElements: (cap / 4) as u32,
                            StructureByteStride: 0,
                            Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                        },
                    },
                };
                unsafe {
                    dev.device
                        .CreateShaderResourceView(&default, Some(&srv), view_cpu(slot));
                }
                buffers.push(ReplayBuffer {
                    upload,
                    default,
                    byte_len: cap,
                    is_uav: false,
                });
                view_tables
                    .entry(te.table_slot)
                    .or_default()
                    .insert(te.entry_index, slot);
            }
            TableEntryKind::BufferSrv(b) | TableEntryKind::BufferUav(b) => {
                let is_uav_view = matches!(te.kind, TableEntryKind::BufferUav(_));
                let need_uav_flag = is_uav_view
                    || (b.resource_key != 0
                        && buf_key_is_uav.get(&b.resource_key).copied().unwrap_or(false));
                let buf_idx = if b.resource_key != 0
                    && let Some(&existing) = shared_bufs.get(&b.resource_key)
                {
                    existing
                } else {
                    let data = load_opt_blob(folder, b.pre_blob, b.byte_len)?;
                    let cap = (data.len() as u64)
                        .max(b.byte_len)
                        .max(16)
                        .next_multiple_of(16);
                    let upload = dev.make_upload_with_bytes(&data, cap)?;
                    let flags = if need_uav_flag {
                        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
                    } else {
                        D3D12_RESOURCE_FLAG_NONE
                    };
                    let default = dev.make_buffer(
                        D3D12_HEAP_TYPE_DEFAULT,
                        cap,
                        flags,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )?;
                    let idx = buffers.len();
                    buffers.push(ReplayBuffer {
                        upload,
                        default,
                        byte_len: cap,
                        is_uav: need_uav_flag,
                    });
                    if b.resource_key != 0 {
                        shared_bufs.insert(b.resource_key, idx);
                    }
                    idx
                };
                let slot = alloc_view_slot()?;
                shifts[slot as usize] = b.shift;
                strides[slot as usize] = b.stride_word;
                let res = &buffers[buf_idx].default;
                if is_uav_view {
                    let uav = make_buffer_uav_desc(b, buffers[buf_idx].byte_len);
                    unsafe {
                        dev.device.CreateUnorderedAccessView(
                            res,
                            None::<&ID3D12Resource>,
                            Some(&uav),
                            view_cpu(slot),
                        );
                    }
                    if let Some(post_hash) = b.post_blob {
                        let expected = format::read_blob(folder, &post_hash)?;
                        let rb_len = (expected.len() as u64).max(16);
                        let readback = dev.make_buffer(
                            D3D12_HEAP_TYPE_READBACK,
                            rb_len,
                            D3D12_RESOURCE_FLAG_NONE,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                        )?;
                        expected_buffers.push(ExpectedBufferOutput {
                            name: format!("t{}+{} buffer_uav", te.table_slot, te.entry_index),
                            default: res.clone(),
                            readback,
                            expected,
                        });
                    }
                } else {
                    let srv = make_buffer_srv_desc(b, buffers[buf_idx].byte_len);
                    unsafe {
                        dev.device
                            .CreateShaderResourceView(res, Some(&srv), view_cpu(slot));
                    }
                }
                view_tables
                    .entry(te.table_slot)
                    .or_default()
                    .insert(te.entry_index, slot);
            }
            TableEntryKind::TextureSrv(t) | TableEntryKind::TextureUav(t) => {
                let is_uav_view = matches!(te.kind, TableEntryKind::TextureUav(_));
                let need_uav_flag = is_uav_view
                    || (t.resource_key != 0
                        && tex_key_is_uav.get(&t.resource_key).copied().unwrap_or(false));
                let tex_idx = if t.resource_key != 0
                    && let Some(&existing) = shared_texs.get(&t.resource_key)
                {
                    existing
                } else {
                    let (default, desc) = dev.make_texture(t, need_uav_flag)?;
                    let mut uploads = Vec::with_capacity(t.pre_subresources.len());
                    for sub in &t.pre_subresources {
                        let packed = format::read_blob(folder, &sub.blob)?;
                        uploads.push(make_sub_upload(dev, &desc, sub, &packed)?);
                    }
                    let idx = textures.len();
                    textures.push(ReplayTexture {
                        default,
                        desc,
                        uploads,
                        is_uav: need_uav_flag,
                    });
                    if t.resource_key != 0 {
                        shared_texs.insert(t.resource_key, idx);
                    }
                    idx
                };
                let slot = alloc_view_slot()?;
                let rt = &textures[tex_idx];
                if is_uav_view {
                    let desc_opt = if t.view_desc_words == [0; 10] {
                        None
                    } else {
                        // SAFETY: 10 host-layout dwords matching `D3D12_UNORDERED_ACCESS_VIEW_DESC`.
                        Some(unsafe {
                            std::ptr::from_ref(&t.view_desc_words)
                                .cast::<D3D12_UNORDERED_ACCESS_VIEW_DESC>()
                                .read_unaligned()
                        })
                    };
                    unsafe {
                        dev.device.CreateUnorderedAccessView(
                            &rt.default,
                            None::<&ID3D12Resource>,
                            desc_opt.as_ref().map(std::ptr::from_ref),
                            view_cpu(slot),
                        );
                    }
                    for sub in &t.post_subresources {
                        let expected = format::read_blob(folder, &sub.blob)?;
                        let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
                        let mut num_rows = 0u32;
                        let mut row_bytes = 0u64;
                        let mut total = 0u64;
                        unsafe {
                            dev.device.GetCopyableFootprints(
                                &rt.desc,
                                sub.subresource,
                                1,
                                0,
                                Some(&mut fp),
                                Some(&mut num_rows),
                                Some(&mut row_bytes),
                                Some(&mut total),
                            );
                        }
                        let depth = fp.Footprint.Depth.max(1) as usize;
                        let rb_len = u64::from(fp.Footprint.RowPitch)
                            .saturating_mul(u64::from(num_rows))
                            .saturating_mul(depth as u64)
                            .max(256);
                        let readback = dev.make_buffer(
                            D3D12_HEAP_TYPE_READBACK,
                            rb_len,
                            D3D12_RESOURCE_FLAG_NONE,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                        )?;
                        fp.Offset = 0;
                        expected_textures.push(ExpectedTextureOutput {
                            name: format!(
                                "t{}+{} tex_uav[sub={}]",
                                te.table_slot, te.entry_index, sub.subresource
                            ),
                            default: rt.default.clone(),
                            subresource: sub.subresource,
                            footprint: fp,
                            row_bytes: row_bytes as usize,
                            num_rows: num_rows as usize,
                            depth,
                            readback,
                            expected,
                        });
                    }
                } else {
                    let desc_opt = if t.view_desc_words == [0; 10] {
                        None
                    } else {
                        // SAFETY: 10 host-layout dwords matching `D3D12_SHADER_RESOURCE_VIEW_DESC`.
                        Some(unsafe {
                            std::ptr::from_ref(&t.view_desc_words)
                                .cast::<D3D12_SHADER_RESOURCE_VIEW_DESC>()
                                .read_unaligned()
                        })
                    };
                    unsafe {
                        dev.device.CreateShaderResourceView(
                            &rt.default,
                            desc_opt.as_ref().map(std::ptr::from_ref),
                            view_cpu(slot),
                        );
                    }
                }
                view_tables
                    .entry(te.table_slot)
                    .or_default()
                    .insert(te.entry_index, slot);
            }
        }
    }

    // Populate sampler tables sequentially in the sampler heap.
    let mut sampler_bases: HashMap<u8, u32> = HashMap::new();
    let mut next_sampler_slot = 0u32;
    for (slot, entries) in &sampler_tables {
        let max_idx = entries.keys().next_back().copied().unwrap_or(0);
        let needed = max_idx.saturating_add(1);
        if next_sampler_slot.saturating_add(needed) > REPLAY_SAMPLER_HEAP_SIZE {
            bail!("replay sampler heap exhausted");
        }
        let base = next_sampler_slot;
        next_sampler_slot += needed;
        sampler_bases.insert(*slot, base);
        for (&idx, s) in entries {
            let desc = D3D12_SAMPLER_DESC {
                Filter: D3D12_FILTER(s.filter as i32),
                AddressU: D3D12_TEXTURE_ADDRESS_MODE(s.address[0] as i32),
                AddressV: D3D12_TEXTURE_ADDRESS_MODE(s.address[1] as i32),
                AddressW: D3D12_TEXTURE_ADDRESS_MODE(s.address[2] as i32),
                MipLODBias: s.mip_lod_bias,
                MaxAnisotropy: s.max_anisotropy,
                ComparisonFunc: D3D12_COMPARISON_FUNC(s.comparison_func as i32),
                BorderColor: s.border_color,
                MinLOD: s.min_lod,
                MaxLOD: s.max_lod,
            };
            unsafe {
                dev.device.CreateSampler(&desc, sampler_cpu(base + idx));
            }
        }
    }

    // (As the layer binds a stage whose program has shift words: `State::view_shifts`.)
    if prog.shader.packed_shifts && xiaohu_shader::emit::shift_words_asked() {
        shifts = replay_shift_words(&mut view_tables, &shifts, &strides);
    }

    // Pack view table lists into `SLOT_TABLES` buffer.
    let mut table_byte_offsets: HashMap<u8, u32> = HashMap::new();
    let mut table_list_words: Vec<u32> = Vec::new();
    for (slot, entries) in &view_tables {
        let byte_off = (table_list_words.len() * 4) as u32;
        table_byte_offsets.insert(*slot, byte_off);
        let len = entries.keys().next_back().copied().unwrap_or(0) as usize + 1;
        let start = table_list_words.len();
        table_list_words.resize(start + len, null_slot);
        for (&idx, &heap_slot) in entries {
            table_list_words[start + idx as usize] = heap_slot;
        }
    }
    if table_list_words.is_empty() {
        table_list_words.push(null_slot);
    }

    let words_to_bytes = |ws: &[u32]| -> Vec<u8> {
        ws.iter().flat_map(|w| w.to_le_bytes()).collect()
    };
    let table_list_bytes = words_to_bytes(&table_list_words);
    let table_list_cap = (table_list_bytes.len() as u64).max(256).next_multiple_of(16);
    let table_list_upload = dev.make_upload_with_bytes(&table_list_bytes, table_list_cap)?;
    let table_list_buf = dev.make_buffer(
        D3D12_HEAP_TYPE_DEFAULT,
        table_list_cap,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    )?;
    let slot_tables_idx = alloc_view_slot()?;
    let slot_tables_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                FirstElement: 0,
                NumElements: (table_list_cap / 4) as u32,
                StructureByteStride: 0,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
            },
        },
    };
    unsafe {
        dev.device.CreateShaderResourceView(
            &table_list_buf,
            Some(&slot_tables_srv),
            view_cpu(slot_tables_idx),
        );
    }
    let slot_tables_gpu = view_gpu(slot_tables_idx);

    let shifts_bytes = words_to_bytes(&shifts);
    let shifts_upload = dev.make_upload_with_bytes(&shifts_bytes, shifts_bytes.len() as u64)?;
    let shifts_buf = dev.make_buffer(
        D3D12_HEAP_TYPE_DEFAULT,
        shifts_bytes.len() as u64,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    )?;
    let strides_bytes = words_to_bytes(&strides);
    let strides_upload = dev.make_upload_with_bytes(&strides_bytes, strides_bytes.len() as u64)?;
    let strides_buf = dev.make_buffer(
        D3D12_HEAP_TYPE_DEFAULT,
        strides_bytes.len() as u64,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    )?;

    // Build user_data dwords dynamically from the newly translated `HostShader::user_data`.
    let rc_map: HashMap<u8, &[u32]> = d
        .root_constants
        .iter()
        .map(|rc| (rc.slot, rc.dwords.as_slice()))
        .collect();
    let ud_dwords = prog.shader.user_data_dwords() as usize;
    let mut user_data = vec![0u32; ud_dwords];
    let mut group_base_word: Option<u32> = None;
    for u in &prog.shader.user_data {
        let idx = u.index as usize;
        if idx >= user_data.len() {
            continue;
        }
        user_data[idx] = match u.root {
            RootType::Constants => rc_map
                .get(&u.slot)
                .and_then(|dw| dw.get(u.dword as usize))
                .copied()
                .unwrap_or(0),
            RootType::Table => {
                if let Some(&byte_off) = table_byte_offsets.get(&u.slot) {
                    byte_off.wrapping_mul(8)
                } else if let Some(&sbase) = sampler_bases.get(&u.slot) {
                    sbase.wrapping_mul(16)
                } else {
                    0
                }
            }
            RootType::Other(USER_TABLE_WORD) => replay_table_word(&view_tables, u.slot, u.dword, null_slot),
            RootType::Other(USER_VIEW_BIAS) => root_srv_va
                .get(&u.slot)
                .map(|&(_, bias)| bias)
                .or_else(|| root_uav_gpu.get(&u.slot).map(|&(_, bias)| bias))
                .unwrap_or(0),
            RootType::Other(USER_GROUP_BASE) => {
                group_base_word = Some(u.index);
                0
            }
            RootType::Other(USER_ZERO | USER_MEMORY_BASE | USER_QUAD_MASK) => 0,
            _ => 0,
        };
    }

    // One-group dispatches: the user data of each, and for their other form the rows in upload
    // memory, as in the game.
    let one_group_each = d.flags & FLAG_ROWS != 0;
    let mut rows = vec![user_data.clone()];
    if one_group_each {
        for r in 1..d.groups[0] as usize {
            let mut row = user_data.clone();
            for u in prog.shader.user_data.iter().filter(|u| u.root == RootType::Constants) {
                if let (Some(word), Some(dw)) = (row.get_mut(u.index as usize), rc_map.get(&u.slot)) {
                    *word = dw.get(r * (dw.len() / d.groups[0] as usize) + u.dword as usize).copied().unwrap_or(0);
                }
            }
            rows.push(row);
        }
    }
    let fused = if one_group_each && let Some(pso) = &prog.fused {
        let size = crate::fuse_groups::ROW;
        let mut words = vec![0u32; rows.len() * size];
        for (to, row) in words.chunks_mut(size).zip(&rows) {
            to[..row.len()].copy_from_slice(row);
        }
        let bytes = words_to_bytes(&words);
        let buffer = dev.make_upload_with_bytes(&bytes, bytes.len() as u64)?;
        let slot = alloc_view_slot()?;
        let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: 0,
                    NumElements: words.len() as u32,
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                },
            },
        };
        // SAFETY: a live buffer and a slot of the heap made above.
        unsafe { dev.device.CreateShaderResourceView(&buffer, Some(&view), view_cpu(slot)) };
        Some((pso.clone(), slot, buffer))
    } else {
        None
    };

    let zero_va = unsafe { zero_buf.GetGPUVirtualAddress() };
    let shifts_va = unsafe { shifts_buf.GetGPUVirtualAddress() };
    let strides_va = unsafe { strides_buf.GetGPUVirtualAddress() };

    let specialized_pso = compile_specialized_pso(dev, prog, &rc_map);
    let active_pso = specialized_pso.as_ref().unwrap_or(&prog.pso);

    let bind_and_dispatch = |list: &ID3D12GraphicsCommandList| unsafe {
        list.SetDescriptorHeaps(&[Some(view_heap.clone()), Some(sampler_heap.clone())]);
        list.SetComputeRootSignature(&prog.root_sig);
        list.SetPipelineState(active_pso);
        if let Some((param, dwords)) = prog.user_data_param {
            list.SetComputeRoot32BitConstants(param, dwords, user_data.as_ptr().cast(), 0);
        }
        for &(slot, param) in &prog.root_cbvs {
            let va = root_cbv_va.get(&slot).copied().unwrap_or(zero_va);
            list.SetComputeRootConstantBufferView(param, va);
        }
        for &(slot, param) in &prog.root_srvs {
            if slot == SLOT_TABLES {
                list.SetComputeRootDescriptorTable(param, slot_tables_gpu);
            } else if slot == SLOT_SHIFTS {
                list.SetComputeRootShaderResourceView(param, shifts_va);
            } else if slot == SLOT_STRIDES {
                list.SetComputeRootShaderResourceView(param, strides_va);
            } else if slot == SLOT_MEMORY || sites::is_rtas_slot(slot) {
                list.SetComputeRootShaderResourceView(param, zero_va);
            } else {
                let va = root_srv_va.get(&slot).map_or(zero_va, |&(va, _)| va);
                list.SetComputeRootShaderResourceView(param, va);
            }
        }
        for &(slot, param) in &prog.root_uavs {
            if slot == SLOT_FAULTS
                || slot == sites::SLOT_RT_COUNTS
                || crate::rt::is_positions_slot(slot)
            {
                list.SetComputeRootUnorderedAccessView(param, zero_va);
            } else {
                let handle = root_uav_gpu
                    .get(&slot)
                    .map_or(view_gpu(null_slot), |&(h, _)| h);
                list.SetComputeRootDescriptorTable(param, handle);
            }
        }
        let [gx, gy, gz] = d.groups;
        if one_group_each && let Some((param, dwords)) = prog.user_data_param {
            if let Some((pso, slot, _)) = &fused {
                list.SetPipelineState(pso);
                list.SetComputeRoot32BitConstants(param, 2, [*slot, 0].as_ptr().cast(), 0);
                list.Dispatch(gx, 1, 1);
            } else {
                for row in &rows {
                    list.SetComputeRoot32BitConstants(param, dwords, row.as_ptr().cast(), 0);
                    list.Dispatch(1, 1, 1);
                }
            }
        } else if gx > crate::indirect::PART
            && let (Some((ud_param, _)), Some(gb_word)) = (prog.user_data_param, group_base_word)
        {
            let mut base = 0u32;
            while base < gx {
                list.SetComputeRoot32BitConstant(ud_param, base, gb_word);
                list.Dispatch((gx - base).min(crate::indirect::PART), gy, gz);
                base = base.saturating_add(crate::indirect::PART);
            }
        } else {
            list.Dispatch(gx, gy, gz);
        }
    };

    // Timestamp query heap (2 timestamps per timed run).
    let runs = runs.max(1);
    let ts_slots = runs * 2;
    let ts_heap: ID3D12QueryHeap = {
        let mut heap_opt: Option<ID3D12QueryHeap> = None;
        unsafe {
            dev.device
                .CreateQueryHeap(
                    &D3D12_QUERY_HEAP_DESC {
                        Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                        Count: ts_slots,
                        NodeMask: 0,
                    },
                    &mut heap_opt,
                )
                .context("CreateQueryHeap(TIMESTAMP)")?;
        }
        heap_opt.context("CreateQueryHeap returned null")?
    };
    let ts_readback = dev.make_buffer(
        D3D12_HEAP_TYPE_READBACK,
        u64::from(ts_slots) * 8,
        D3D12_RESOURCE_FLAG_NONE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    )?;

    // Pass 1: Upload all static & initial UAV resources, run dispatch once, and read back UAV outputs.
    dev.run_list(|list| unsafe {
        // Upload static lookup buffers.
        list.CopyBufferRegion(&table_list_buf, 0, &table_list_upload, 0, table_list_cap);
        list.CopyBufferRegion(&shifts_buf, 0, &shifts_upload, 0, shifts_bytes.len() as u64);
        list.CopyBufferRegion(&strides_buf, 0, &strides_upload, 0, strides_bytes.len() as u64);

        // Upload all buffers.
        for b in &buffers {
            list.CopyBufferRegion(&b.default, 0, &b.upload, 0, b.byte_len);
        }
        // Upload all textures.
        for t in &textures {
            for u in &t.uploads {
                let dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&t.default),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: u.subresource,
                    },
                };
                let src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&u.upload),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: u.footprint,
                    },
                };
                list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
            }
        }

        // Transition everything to shader states.
        let mut bars = Vec::with_capacity(3 + buffers.len() + textures.len());
        bars.push(transition_barrier(
            &table_list_buf,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        ));
        bars.push(transition_barrier(
            &shifts_buf,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        ));
        bars.push(transition_barrier(
            &strides_buf,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        ));
        for b in &buffers {
            let to = if b.is_uav {
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
                    | D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER
            };
            bars.push(transition_barrier(&b.default, D3D12_RESOURCE_STATE_COPY_DEST, to));
        }
        for t in &textures {
            let to = if t.is_uav {
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
            };
            bars.push(transition_barrier(&t.default, D3D12_RESOURCE_STATE_COPY_DEST, to));
        }
        list.ResourceBarrier(&bars);

        if runs == 1 {
            list.EndQuery(&ts_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0);
        }
        bind_and_dispatch(list);
        list.ResourceBarrier(&[uav_barrier()]);
        if runs == 1 {
            list.EndQuery(&ts_heap, D3D12_QUERY_TYPE_TIMESTAMP, 1);
            list.ResolveQueryData(&ts_heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, 2, &ts_readback, 0);
        }

        // Copy UAV outputs to readback buffers.
        let mut to_copy = Vec::new();
        for b in &buffers {
            if b.is_uav {
                to_copy.push(transition_barrier(
                    &b.default,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                ));
            }
        }
        for t in &textures {
            if t.is_uav {
                to_copy.push(transition_barrier(
                    &t.default,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                ));
            }
        }
        if !to_copy.is_empty() {
            list.ResourceBarrier(&to_copy);
        }
        for out in &expected_buffers {
            if !out.expected.is_empty() {
                list.CopyBufferRegion(
                    &out.readback,
                    0,
                    &out.default,
                    0,
                    out.expected.len() as u64,
                );
            }
        }
        for out in &expected_textures {
            let dst = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&out.readback),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: out.footprint,
                },
            };
            let src = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&out.default),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: out.subresource,
                },
            };
            list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
        }
        // Leave UAV resources in UNORDERED_ACCESS for subsequent timed runs.
        let mut to_uav = Vec::new();
        for b in &buffers {
            if b.is_uav {
                to_uav.push(transition_barrier(
                    &b.default,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                ));
            }
        }
        for t in &textures {
            if t.is_uav {
                to_uav.push(transition_barrier(
                    &t.default,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                ));
            }
        }
        if !to_uav.is_empty() {
            list.ResourceBarrier(&to_uav);
        }
    })?;

    // Verify all captured UAV outputs bit-for-bit.
    let mut first_diff: Option<ByteDiff> = None;
    for out in &expected_buffers {
        if first_diff.is_some() {
            break;
        }
        if out.expected.is_empty() {
            continue;
        }
        let actual = unsafe {
            let mut ptr = std::ptr::null_mut();
            let range = D3D12_RANGE {
                Begin: 0,
                End: out.expected.len(),
            };
            out.readback
                .Map(0, Some(&range), Some(&mut ptr))
                .context("Map(readback buf)")?;
            let slice = std::slice::from_raw_parts(ptr.cast::<u8>(), out.expected.len()).to_vec();
            let empty = D3D12_RANGE { Begin: 0, End: 0 };
            out.readback.Unmap(0, Some(&empty));
            slice
        };
        first_diff = first_byte_diff(d.dispatch_id, &out.name, &out.expected, &actual);
    }
    for out in &expected_textures {
        if first_diff.is_some() {
            break;
        }
        let pitch = out.footprint.Footprint.RowPitch as usize;
        let total_bytes = pitch * out.num_rows * out.depth;
        let actual = unsafe {
            let mut ptr = std::ptr::null_mut();
            let range = D3D12_RANGE {
                Begin: 0,
                End: total_bytes,
            };
            out.readback
                .Map(0, Some(&range), Some(&mut ptr))
                .context("Map(readback tex)")?;
            let raw = std::slice::from_raw_parts(ptr.cast::<u8>(), total_bytes);
            let packed =
                format::strip_row_pitch(raw, pitch, out.row_bytes, out.num_rows, out.depth);
            let empty = D3D12_RANGE { Begin: 0, End: 0 };
            out.readback.Unmap(0, Some(&empty));
            packed
        };
        first_diff = first_byte_diff(d.dispatch_id, &out.name, &out.expected, &actual);
    }

    // Pass 2 (when `runs > 1`): N timed runs, resetting UAV inputs before each run.
    if runs > 1 {
        let mut run_idx = 0u32;
        while run_idx < runs {
            let batch_end = (run_idx + RUNS_PER_BATCH).min(runs);
            dev.run_list(|list| unsafe {
                for r in run_idx..batch_end {
                    // Reset mutable UAV buffers and textures to captured pre-dispatch contents.
                    let mut to_dst = Vec::new();
                    for b in &buffers {
                        if b.is_uav {
                            to_dst.push(transition_barrier(
                                &b.default,
                                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                                D3D12_RESOURCE_STATE_COPY_DEST,
                            ));
                        }
                    }
                    for t in &textures {
                        if t.is_uav {
                            to_dst.push(transition_barrier(
                                &t.default,
                                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                                D3D12_RESOURCE_STATE_COPY_DEST,
                            ));
                        }
                    }
                    if !to_dst.is_empty() {
                        list.ResourceBarrier(&to_dst);
                        for b in &buffers {
                            if b.is_uav {
                                list.CopyBufferRegion(&b.default, 0, &b.upload, 0, b.byte_len);
                            }
                        }
                        for t in &textures {
                            if t.is_uav {
                                for u in &t.uploads {
                                    let dst = D3D12_TEXTURE_COPY_LOCATION {
                                        pResource: std::mem::transmute_copy(&t.default),
                                        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                                            SubresourceIndex: u.subresource,
                                        },
                                    };
                                    let src = D3D12_TEXTURE_COPY_LOCATION {
                                        pResource: std::mem::transmute_copy(&u.upload),
                                        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                                        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                                            PlacedFootprint: u.footprint,
                                        },
                                    };
                                    list.CopyTextureRegion(&dst, 0, 0, 0, &src, None);
                                }
                            }
                        }
                        let mut back_uav = Vec::new();
                        for b in &buffers {
                            if b.is_uav {
                                back_uav.push(transition_barrier(
                                    &b.default,
                                    D3D12_RESOURCE_STATE_COPY_DEST,
                                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                                ));
                            }
                        }
                        for t in &textures {
                            if t.is_uav {
                                back_uav.push(transition_barrier(
                                    &t.default,
                                    D3D12_RESOURCE_STATE_COPY_DEST,
                                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                                ));
                            }
                        }
                        list.ResourceBarrier(&back_uav);
                    }

                    list.EndQuery(&ts_heap, D3D12_QUERY_TYPE_TIMESTAMP, 2 * r);
                    bind_and_dispatch(list);
                    list.ResourceBarrier(&[uav_barrier()]);
                    list.EndQuery(&ts_heap, D3D12_QUERY_TYPE_TIMESTAMP, 2 * r + 1);
                }
                if batch_end == runs {
                    list.ResolveQueryData(
                        &ts_heap,
                        D3D12_QUERY_TYPE_TIMESTAMP,
                        0,
                        ts_slots,
                        &ts_readback,
                        0,
                    );
                }
            })?;
            run_idx = batch_end;
        }
    }

    // Read resolved timestamps and compute median card time in microseconds.
    let times_us = unsafe {
        let mut ptr = std::ptr::null_mut();
        let bytes = (ts_slots as usize) * 8;
        let range = D3D12_RANGE {
            Begin: 0,
            End: bytes,
        };
        ts_readback
            .Map(0, Some(&range), Some(&mut ptr))
            .context("Map(ts_readback)")?;
        let ticks = std::slice::from_raw_parts(ptr.cast::<u64>(), ts_slots as usize);
        let mut us = Vec::with_capacity(runs as usize);
        for r in 0..runs as usize {
            let dt = ticks[2 * r + 1].saturating_sub(ticks[2 * r]);
            us.push((dt as f64) * 1_000_000.0 / (dev.timestamp_freq as f64));
        }
        let empty = D3D12_RANGE { Begin: 0, End: 0 };
        ts_readback.Unmap(0, Some(&empty));
        us
    };

    Ok(DispatchOutcome {
        first_diff,
        median_us: median(times_us),
    })
}

fn make_buffer_srv_desc(b: &BufferViewData, cap: u64) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    if b.raw {
        D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: b.first_element,
                    NumElements: b.num_elements.max((cap / 4) as u32),
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                },
            },
        }
    } else {
        D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT(b.format as i32),
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: b.first_element,
                    NumElements: b.num_elements.max(1),
                    StructureByteStride: 0,
                    Flags: D3D12_BUFFER_SRV_FLAG_NONE,
                },
            },
        }
    }
}

fn make_buffer_uav_desc(b: &BufferViewData, cap: u64) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    if b.raw {
        D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: b.first_element,
                    NumElements: b.num_elements.max((cap / 4) as u32),
                    StructureByteStride: 0,
                    CounterOffsetInBytes: 0,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                },
            },
        }
    } else {
        D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT(b.format as i32),
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: b.first_element,
                    NumElements: b.num_elements.max(1),
                    StructureByteStride: 0,
                    CounterOffsetInBytes: 0,
                    Flags: D3D12_BUFFER_UAV_FLAG_NONE,
                },
            },
        }
    }
}

// ----------------------------------------------------------------------------
// Public replay entry point

/// Loads an `XRC1` capture folder, compiles each captured compute program with
/// the active build/env settings, replays each dispatch `opts.runs` times, and
/// returns the per-program verification and timing report.
pub fn run_replay(opts: &ReplayOptions) -> Result<ReplayReport> {
    let manifest: Manifest = format::read_manifest(&opts.folder)
        .with_context(|| format!("failed to load {}", opts.folder.display()))?;
    if !opts.no_replace {
        let _ = crate::shader_replace::open();
    }
    let mut dev = ReplayDevice::open(opts.warp)?;

    let filter = opts
        .filter
        .as_deref()
        .map(|s| s.trim().trim_start_matches("0x").to_ascii_lowercase());

    // Group dispatch indices by program index.
    let mut by_prog: BTreeMap<usize, Vec<&DispatchRecord>> = BTreeMap::new();
    for d in &manifest.dispatches {
        let p_idx = d.program_idx as usize;
        if let Some(entry) = manifest.programs.get(p_idx) {
            if let Some(ref pref) = filter
                && !entry.hash.to_ascii_lowercase().starts_with(pref)
            {
                continue;
            }
            by_prog.entry(p_idx).or_default().push(d);
        }
    }

    let mut programs = Vec::with_capacity(by_prog.len());
    let mut total_dispatches = 0usize;
    let mut total_executed = 0usize;
    let mut total_skipped = 0usize;
    let mut any_diff = false;
    let mut any_compile_error = false;

    for (p_idx, dispatches) in by_prog {
        let entry = &manifest.programs[p_idx];
        total_dispatches += dispatches.len();

        let rows = opts.fuse && dispatches.iter().any(|d| d.flags & FLAG_ROWS != 0);
        let compiled = match compile_program(&dev, &opts.folder, entry, opts.no_replace).and_then(|mut c| {
            if rows {
                c.fused = Some(fused_form(&dev, &c)?);
            }
            Ok(c)
        }) {
            Ok(c) => c,
            Err(e) => {
                any_compile_error = true;
                programs.push(ProgramReport {
                    hash: entry.hash.clone(),
                    dispatches_total: dispatches.len(),
                    dispatches_executed: 0,
                    dispatches_skipped: 0,
                    skip_reasons: Vec::new(),
                    exact: false,
                    first_diff: None,
                    median_us: 0.0,
                    compile_error: Some(format!("{e:#}")),
                });
                continue;
            }
        };

        let mut executed = 0usize;
        let mut skipped = 0usize;
        let mut skip_reasons: Vec<String> = Vec::new();
        let mut exact = true;
        let mut first_diff: Option<ByteDiff> = None;
        let mut median_us = 0.0f64;

        for d in dispatches {
            if let Some(why) = skip_reason(d) {
                skipped += 1;
                if !skip_reasons.iter().any(|r| r == why) {
                    skip_reasons.push(why.to_owned());
                }
                continue;
            }
            let outcome = replay_dispatch(&mut dev, &opts.folder, &compiled, d, opts.runs)?;
            executed += 1;
            median_us += outcome.median_us;
            if let Some(diff) = outcome.first_diff {
                exact = false;
                if first_diff.is_none() {
                    first_diff = Some(diff);
                }
            }
        }

        total_executed += executed;
        total_skipped += skipped;
        if !exact {
            any_diff = true;
        }
        programs.push(ProgramReport {
            hash: entry.hash.clone(),
            dispatches_total: executed + skipped,
            dispatches_executed: executed,
            dispatches_skipped: skipped,
            skip_reasons,
            exact,
            first_diff,
            median_us,
            compile_error: None,
        });
    }

    // Sort heaviest programs first for fast triage, breaking ties by hash.
    programs.sort_by(|a, b| {
        b.median_us
            .total_cmp(&a.median_us)
            .then_with(|| a.hash.cmp(&b.hash))
    });

    Ok(ReplayReport {
        frame: manifest.frame,
        adapter_name: dev.adapter_name,
        runs: opts.runs.max(1),
        programs,
        dispatches_total: total_dispatches,
        dispatches_executed: total_executed,
        dispatches_skipped: total_skipped,
        any_diff,
        any_compile_error,
    })
}

/// CLI entrypoint invoked by `victory.exe replay-compute`.
/// Prints the per-program verification and timing report and returns an error
/// (non-zero exit code) if any output differs or fails to compile.
pub fn run_cli(opts: ReplayOptions) -> Result<()> {
    let report = run_replay(&opts)?;
    for line in format_report(&report).lines() {
        println!("{line}");
    }
    if report.any_compile_error {
        bail!("replay-compute: one or more compute programs failed to translate or compile");
    }
    if report.any_diff {
        bail!("replay-compute: one or more compute dispatch outputs differed from captured output");
    }
    Ok(())
}

// ----------------------------------------------------------------------------
// WARP end-to-end replay unit tests

#[cfg(test)]
mod tests {
    use super::super::format::{RootConstants, TableEntry};
    use super::*;

    #[test]
    fn replay_list_words_use_the_remapped_slot_or_the_null_view() {
        let tables = BTreeMap::from([
            (1, BTreeMap::from([(0, 17), (2, 23)])),
            (2, BTreeMap::from([(0, 37)])),
        ]);
        assert_eq!(replay_table_word(&tables, 1, 2, 4095), 23);
        assert_eq!(replay_table_word(&tables, 2, 0, 4095), 37);
        for (slot, entry) in [(1, 1), (1, 3), (3, 0)] {
            assert_eq!(replay_table_word(&tables, slot, entry, 4095), 4095);
        }
    }

    #[test]
    fn replay_shift_words_pack_the_lists_and_join_the_tables() {
        let mut tables = BTreeMap::from([(1, BTreeMap::from([(0, 0), (2, 1), (3, 3)])), (2, BTreeMap::from([(0, 2)]))]);
        let joined = super::replay_shift_words(&mut tables, &[0, 12, 4, 0x80], &[8, 0x8000_0010, 0, 4]);
        assert_eq!(joined, [8, 0x8000_0010 | 12 << 24, 4 << 24, 4]);
        assert_eq!(tables[&1], BTreeMap::from([(0, 0), (2, 3 << 28 | 1), (3, 3)]));
        assert_eq!(tables[&2], BTreeMap::from([(0, 1 << 28 | 2)]));
        assert_eq!(replay_table_word(&tables, 1, 2, 4095), 3 << 28 | 1, "a list word in the user data too");
    }

    /// Packs a minimal valid console DXBC container carrying one wave32 compute
    /// program inside `DXIL` -> `XDAT` -> `XBCH` (zlib) -> `FSSM`.
    fn build_synthetic_compute_cdxil(code_words: &[u32], threads: [u32; 3]) -> Vec<u8> {
        // 1. Build FSSM payload:
        //    +0x00 u64 graphics slot count (6)
        //    +0x08..+0x68 12 u64 slot offsets (compute at +0x60)
        //    +0x80 compute record (0x54 bytes) + stage data (0x38 bytes)
        //    followed by layout (2 * 20B), used (2 * 20B), and GFX10 code.
        let mut payload = vec![0u8; 0x80];
        payload[0..8].copy_from_slice(&6u64.to_le_bytes());
        for off in (0x08..0x68).step_by(8) {
            payload[off..off + 8].copy_from_slice(&0xDEAD_BEEF_DEAD_BEEFu64.to_le_bytes());
        }
        let rec_off = 0x80u64;
        payload[0x60..0x68].copy_from_slice(&rec_off.to_le_bytes());

        // Record (0x54) + CS stage data (0x38: rsrc2 at +0x24, threads at +0x28..0x34).
        let rec_and_stage = 0x54usize + 0x38usize;
        payload.resize(0x80 + rec_and_stage, 0);

        let layout_off = payload.len() as u64;
        // RootParam 0: Constants, slot 0, user_data 0, sgprs 4.
        let mut add_layout = |root: u32, tbl_off: u32, sgprs: u32, base_reg: u32, ud: u8, slot: u8| {
            payload.extend_from_slice(&root.to_le_bytes());
            payload.extend_from_slice(&tbl_off.to_le_bytes());
            payload.extend_from_slice(&sgprs.to_le_bytes());
            payload.extend_from_slice(&base_reg.to_le_bytes());
            payload.extend_from_slice(&[ud, slot, 0, 0]);
        };
        add_layout(0, 0, 4, 0, 0, 0); // RootType::Constants (raw=0)
        add_layout(3, 0, 1, 0, 4, 1); // RootType::Table (raw=3)

        let used_off = payload.len() as u64;
        let mut add_used = |kind: u8, root: u8, tbl_dw: u32, dwords: u8, ud: u8, slot: u8| {
            payload.extend_from_slice(&[kind, root, 0, 0]);
            payload.extend_from_slice(&tbl_dw.to_le_bytes());
            payload.extend_from_slice(&0u32.to_le_bytes()); // lower_bound
            payload.extend_from_slice(&0u32.to_le_bytes()); // stride
            payload.extend_from_slice(&[dwords, ud, slot, 0]);
        };
        add_used(0, 3, 0, 4, 4, 1); // Srv at table 1 entry 0 (dword 0)
        add_used(3, 3, 8, 4, 4, 1); // Uav at table 1 entry 1 (dword 8)

        let code_off = payload.len() as u64;
        for &w in code_words {
            payload.extend_from_slice(&w.to_le_bytes());
        }
        let code_len = (code_words.len() * 4) as u64;

        // Fill record fields at 0x80.
        let r = 0x80usize;
        payload[r..r + 8].copy_from_slice(&code_off.to_le_bytes());
        payload[r + 8..r + 16].copy_from_slice(&code_len.to_le_bytes());
        payload[r + 0x14..r + 0x18].copy_from_slice(&(1u32 << 5).to_le_bytes()); // FLAG_WAVE32
        payload[r + 0x28..r + 0x30].copy_from_slice(&layout_off.to_le_bytes());
        payload[r + 0x30..r + 0x38].copy_from_slice(&used_off.to_le_bytes());
        payload[r + 0x38..r + 0x3c].copy_from_slice(&2u32.to_le_bytes()); // layout count
        payload[r + 0x3c..r + 0x40].copy_from_slice(&2u32.to_le_bytes()); // used count
        payload[r + 0x50..r + 0x54].copy_from_slice(&16u32.to_le_bytes()); // 16 VGPRs

        // CS stage data at r + 0x54.
        let e = r + 0x54;
        payload[e + 0x24..e + 0x28].copy_from_slice(&(5u32 << 1).to_le_bytes()); // 5 user SGPRs
        payload[e + 0x28..e + 0x2c].copy_from_slice(&threads[0].to_le_bytes());
        payload[e + 0x2c..e + 0x30].copy_from_slice(&threads[1].to_le_bytes());
        payload[e + 0x30..e + 0x34].copy_from_slice(&threads[2].to_le_bytes());

        // 2. Wrap FSSM header.
        let mut fssm = Vec::with_capacity(16 + payload.len());
        fssm.extend_from_slice(b"FSSM");
        fssm.extend_from_slice(&0x101u32.to_le_bytes());
        fssm.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        fssm.extend_from_slice(&payload);

        // 3. Zlib-compress FSSM into XBCH blob.
        let mut packed_buf = vec![0u8; zlib_rs::compress_bound(fssm.len())];
        let (packed, rc) =
            zlib_rs::compress_slice(&mut packed_buf, &fssm, zlib_rs::DeflateConfig::new(6));
        assert_eq!(rc, zlib_rs::ReturnCode::Ok);
        let packed = packed.to_vec();

        let mut xbch = Vec::with_capacity(24 + packed.len());
        xbch.extend_from_slice(b"XBCH");
        xbch.extend_from_slice(&3u32.to_le_bytes());
        xbch.extend_from_slice(&(packed.len() as u64).to_le_bytes());
        xbch.extend_from_slice(&(fssm.len() as u64).to_le_bytes());
        xbch.extend_from_slice(&packed);

        // 4. Wrap XBCH inside DXIL part with XDAT index at +0x18.
        let xbch_off = 0x18usize + 12 + 12;
        let mut dxil_part = vec![0u8; xbch_off];
        dxil_part[0x18..0x1c].copy_from_slice(b"XDAT");
        dxil_part[0x1c..0x20].copy_from_slice(&1u32.to_le_bytes()); // 1 entry
        dxil_part[0x20..0x24].copy_from_slice(&0x24u32.to_le_bytes());
        dxil_part[0x24..0x28].copy_from_slice(&0x0du32.to_le_bytes()); // KIND_NATIVE
        dxil_part[0x28..0x2c].copy_from_slice(&(xbch_off as u32).to_le_bytes());
        dxil_part[0x2c..0x30].copy_from_slice(&(xbch.len() as u32).to_le_bytes());
        dxil_part.extend_from_slice(&xbch);

        // 5. Wrap DXIL part inside a DXBC container.
        let header_size = 0x20usize + 4; // header + 1 part offset
        let total_size = header_size + 8 + dxil_part.len();
        let mut dxbc = Vec::with_capacity(total_size);
        dxbc.extend_from_slice(b"DXBC");
        dxbc.extend_from_slice(&[0u8; 16]); // digest
        dxbc.extend_from_slice(&1u16.to_le_bytes());
        dxbc.extend_from_slice(&0u16.to_le_bytes());
        dxbc.extend_from_slice(&(total_size as u32).to_le_bytes());
        dxbc.extend_from_slice(&1u32.to_le_bytes()); // 1 part
        dxbc.extend_from_slice(&(header_size as u32).to_le_bytes());
        dxbc.extend_from_slice(b"DXIL");
        dxbc.extend_from_slice(&(dxil_part.len() as u32).to_le_bytes());
        dxbc.extend_from_slice(&dxil_part);
        dxbc
    }

    #[test]
    fn warp_replay_synthetic_capture_proves_exact_and_detects_single_byte_diff() {
        let _serial = crate::warp_test_lock();

        // Check WARP SM 6.6 availability; skip cleanly only if device creation itself fails.
        if let Err(e) = ReplayDevice::open(true) {
            eprintln!("WARP SM 6.6 device unavailable ({e}); skipping WARP replay test");
            return;
        }

        // Tiny wave32 [numthreads(8, 1, 1)] GFX10 compute shader:
        //   s5 = 0
        //   s[8:11]  = table[0] (input raw buffer SRV)
        //   s[12:15] = table[1] (output raw buffer UAV, byte offset 32)
        //   v1 = v0 << 2                    (byte offset = group_thread_id.x * 4)
        //   v2 = buffer_load_dword(s[8:11], v1, offen)
        //   v2 = v2 + s0                    (add root constant 0)
        //   buffer_store_dword(s[12:15], v1, v2, offen)
        //   s_endpgm
        let code: Vec<u32> = vec![
            0xBE85_0380, // s_mov_b32 s5, 0
            (0x3D << 26) | (0x02 << 18) | (8 << 6) | 2,
            125 << 25, // s_load_dwordx4 s[8:11], s[4:5], 0
            (0x3D << 26) | (0x02 << 18) | (12 << 6) | 2,
            (125 << 25) | 32, // s_load_dwordx4 s[12:15], s[4:5], 32
            0x3402_0082, // v_lshlrev_b32 v1, 2, v0
            (0x38 << 26) | (0x0C << 18) | (1 << 12),
            (0x80 << 24) | ((8 >> 2) << 16) | (2 << 8) | 1, // buffer_load_dword v2, v1, s[8:11], 0 offen
            0x4A04_0400, // v_add_nc_u32 v2, s0, v2
            (0x38 << 26) | (0x1C << 18) | (1 << 12),
            (0x80 << 24) | ((12 >> 2) << 16) | (2 << 8) | 1, // buffer_store_dword v2, v1, s[12:15], 0 offen
            0xBF81_0000, // s_endpgm
        ];
        let cdxil = build_synthetic_compute_cdxil(&code, [8, 1, 1]);
        let full_hash = *blake3::hash(&cdxil).as_bytes();
        let short_hash = format::hex32(&full_hash)[..16].to_owned();

        let addend = 0x100u32;
        let input_words: [u32; 8] = [10, 20, 30, 40, 50, 60, 70, 80];
        let expected_words: Vec<u32> = input_words.iter().map(|&x| x.wrapping_add(addend)).collect();
        let in_bytes: Vec<u8> = input_words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let zero_out: Vec<u8> = vec![0u8; 32];
        let out_bytes: Vec<u8> = expected_words.iter().flat_map(|w| w.to_le_bytes()).collect();

        let in_hash = *blake3::hash(&in_bytes).as_bytes();
        let zero_hash = *blake3::hash(&zero_out).as_bytes();
        let out_hash = *blake3::hash(&out_bytes).as_bytes();

        let make_manifest = |post: [u8; 32]| Manifest {
            frame: 42,
            flags: 0,
            programs: vec![ProgramEntry {
                hash: short_hash.clone(),
                full_hash,
                container_len: cdxil.len() as u64,
                replaced: false,
            }],
            dispatches: vec![DispatchRecord {
                dispatch_id: 0,
                program_idx: 0,
                groups: [1, 1, 1],
                submission: 1,
                list_id: 1,
                flags: 0,
                root_constants: vec![RootConstants {
                    slot: 0,
                    dwords: vec![addend, 0, 0, 0],
                }],
                root_cbvs: Vec::new(),
                root_srvs: Vec::new(),
                root_uavs: Vec::new(),
                table_entries: vec![
                    TableEntry {
                        table_slot: 1,
                        entry_index: 0,
                        kind: TableEntryKind::BufferSrv(BufferViewData {
                            resource_key: 1,
                            format: 0,
                            raw: true,
                            stride_word: 4,
                            shift: 0,
                            first_element: 0,
                            num_elements: 8,
                            byte_len: 32,
                            pre_blob: Some(in_hash),
                            post_blob: None,
                        }),
                    },
                    TableEntry {
                        table_slot: 1,
                        entry_index: 1,
                        kind: TableEntryKind::BufferUav(BufferViewData {
                            resource_key: 2,
                            format: 0,
                            raw: true,
                            stride_word: 4,
                            shift: 0,
                            first_element: 0,
                            num_elements: 8,
                            byte_len: 32,
                            pre_blob: Some(zero_hash),
                            post_blob: Some(post),
                        }),
                    },
                ],
            }],
        };

        let tmp_dir = std::env::temp_dir().join(format!(
            "xiaohu-replay-warp-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);

        let mut programs_map = BTreeMap::new();
        programs_map.insert(short_hash.clone(), cdxil.clone());
        let mut blobs_map = BTreeMap::new();
        blobs_map.insert(in_hash, in_bytes);
        blobs_map.insert(zero_hash, zero_out);
        blobs_map.insert(out_hash, out_bytes.clone());

        format::write_bundle(&tmp_dir, &make_manifest(out_hash), &programs_map, &blobs_map)
            .expect("write synthetic bundle");

        let opts = ReplayOptions {
            folder: tmp_dir.clone(),
            runs: 3,
            warp: true,
            filter: None,
            no_replace: true,
            fuse: false,
        };
        let report = run_replay(&opts).expect("WARP replay succeeds");
        assert_eq!(report.dispatches_executed, 1);
        assert_eq!(report.dispatches_skipped, 0);
        assert!(!report.any_diff, "expected bit-exact match: {:?}", report.programs);
        assert!(!report.any_compile_error);
        assert_eq!(report.programs.len(), 1);
        assert!(report.programs[0].exact);
        assert!(report.programs[0].first_diff.is_none());
        assert!(report.programs[0].median_us >= 0.0);

        // Corrupt 1 byte at offset 13 of the expected output and verify replay catches it.
        let mut bad_out = out_bytes;
        let orig_byte = bad_out[13];
        bad_out[13] ^= 0x55;
        let bad_hash = *blake3::hash(&bad_out).as_bytes();
        blobs_map.insert(bad_hash, bad_out.clone());
        format::write_bundle(&tmp_dir, &make_manifest(bad_hash), &programs_map, &blobs_map)
            .expect("write mutated bundle");

        let diff_report = run_replay(&opts).expect("WARP replay with diff returns report");
        assert!(diff_report.any_diff, "corrupted expected byte must be detected");
        assert!(!diff_report.programs[0].exact);
        let diff = diff_report.programs[0]
            .first_diff
            .as_ref()
            .expect("first_diff recorded");
        assert_eq!(diff.byte_offset, 13);
        assert_eq!(diff.expected, orig_byte ^ 0x55);
        assert_eq!(diff.actual, orig_byte);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    /// Five dispatches of one group and the one dispatch that stands for them
    /// (`crate::fuse_groups`) give the same bytes, and those that were asked for.
    #[test]
    fn warp_replay_of_one_group_dispatches_is_the_same_as_one_dispatch() {
        let _serial = crate::warp_test_lock();
        if let Err(e) = ReplayDevice::open(true) {
            eprintln!("WARP SM 6.6 device unavailable ({e}); skipping WARP replay test");
            return;
        }
        // As the program of the test above, but it stores at byte offset s1 of the output:
        // each dispatch has its own addend (s0) and its own place (s1).
        let code: Vec<u32> = vec![
            0xBE85_0380, // s_mov_b32 s5, 0
            (0x3D << 26) | (0x02 << 18) | (8 << 6) | 2,
            125 << 25, // s_load_dwordx4 s[8:11], s[4:5], 0
            (0x3D << 26) | (0x02 << 18) | (12 << 6) | 2,
            (125 << 25) | 32, // s_load_dwordx4 s[12:15], s[4:5], 32
            0x3402_0082, // v_lshlrev_b32 v1, 2, v0
            (0x38 << 26) | (0x0C << 18) | (1 << 12),
            (0x80 << 24) | ((8 >> 2) << 16) | (2 << 8) | 1, // buffer_load_dword v2, v1, s[8:11], 0 offen
            0x4A04_0400, // v_add_nc_u32 v2, s0, v2
            (0x38 << 26) | (0x1C << 18) | (1 << 12),
            (0x01 << 24) | ((12 >> 2) << 16) | (2 << 8) | 1, // buffer_store_dword v2, v1, s[12:15], s1 offen
            0xBF81_0000, // s_endpgm
        ];
        let cdxil = build_synthetic_compute_cdxil(&code, [8, 1, 1]);
        let full_hash = *blake3::hash(&cdxil).as_bytes();
        let short_hash = format::hex32(&full_hash)[..16].to_owned();
        const N: u32 = 5;
        // (the places in another order than the dispatches)
        let constants: Vec<u32> = (0..N).flat_map(|r| [0x100 * (r + 1), 32 * ((r * 2) % N), 0, 0]).collect();
        let input: Vec<u32> = (1..=8).map(|x| x * 10).collect();
        let mut output = vec![0u32; 8 * N as usize];
        for row in constants.chunks(4) {
            for (k, x) in input.iter().enumerate() {
                output[row[1] as usize / 4 + k] = x + row[0];
            }
        }
        let bytes = |words: &[u32]| -> Vec<u8> { words.iter().flat_map(|w| w.to_le_bytes()).collect() };
        let blobs = [bytes(&input), vec![0u8; output.len() * 4], bytes(&output)];
        let [input_hash, zero_hash, output_hash] = [0, 1, 2].map(|k: usize| *blake3::hash(&blobs[k]).as_bytes());
        let view = |key: u64, words: usize, pre: [u8; 32], post: Option<[u8; 32]>| BufferViewData {
            resource_key: key,
            format: 0,
            raw: true,
            stride_word: 4,
            shift: 0,
            first_element: 0,
            num_elements: words as u32,
            byte_len: words as u64 * 4,
            pre_blob: Some(pre),
            post_blob: post,
        };
        let manifest = Manifest {
            frame: 1,
            flags: 0,
            programs: vec![ProgramEntry {
                hash: short_hash.clone(),
                full_hash,
                container_len: cdxil.len() as u64,
                replaced: false,
            }],
            dispatches: vec![DispatchRecord {
                dispatch_id: 0,
                program_idx: 0,
                groups: [N, 1, 1],
                submission: 1,
                list_id: 1,
                flags: FLAG_ROWS,
                root_constants: vec![RootConstants { slot: 0, dwords: constants }],
                root_cbvs: Vec::new(),
                root_srvs: Vec::new(),
                root_uavs: Vec::new(),
                table_entries: vec![
                    TableEntry {
                        table_slot: 1,
                        entry_index: 0,
                        kind: TableEntryKind::BufferSrv(view(1, input.len(), input_hash, None)),
                    },
                    TableEntry {
                        table_slot: 1,
                        entry_index: 1,
                        kind: TableEntryKind::BufferUav(view(2, output.len(), zero_hash, Some(output_hash))),
                    },
                ],
            }],
        };
        let folder = std::env::temp_dir().join(format!("xiaohu-replay-rows-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let programs = BTreeMap::from([(short_hash, cdxil)]);
        let [input_blob, zero_blob, output_blob] = blobs;
        let blobs = BTreeMap::from([(input_hash, input_blob), (zero_hash, zero_blob), (output_hash, output_blob)]);
        format::write_bundle(&folder, &manifest, &programs, &blobs).expect("write synthetic bundle");
        for fuse in [false, true] {
            let opts = ReplayOptions { folder: folder.clone(), runs: 2, warp: true, filter: None, no_replace: true, fuse };
            let report = run_replay(&opts).expect("WARP replay succeeds");
            assert_eq!(report.dispatches_executed, 1);
            assert!(!report.any_compile_error, "fuse {fuse}: {:?}", report.programs);
            assert!(!report.any_diff, "fuse {fuse}: {:?}", report.programs);
        }
        let _ = std::fs::remove_dir_all(&folder);
    }
}
