//! Xiaohu startup hardware & driver health advisor.
//!
//! Checks (read-only, sub-millisecond, no admin required):
//! 1. Physical RAM and primary hardware GPU VRAM detection (for automatic
//!    `<20 GB` RAM and `<8.5 GB` / `10 GB` VRAM safe defaults, leaving
//!    `32 GB` / `12+ GB` PCs completely untouched).
//! 2. Whether an NVIDIA GPU still has the default 512 MiB shader heap (`0x001ABC0F`),
//!    which can cause `0x887A0005` Device Lost crashes.
//! 3. Whether desktop RAM is running below its SMBIOS rated speed (XMP/EXPO off).
//! 4. Whether Windows has less than 2 GiB of available commit headroom (RAM + pagefile).
//!
//! Set `XIAOHU_NO_ADVISOR=1` (or `on` / `true` / `yes`; alias `VICTORY_NO_ADVISOR`) to silence advisor warnings.

/// PCs with less than 20 GiB physical RAM automatically enable safe 16 GB RAM defaults.
pub const RAM_16GB_BELOW_MB: u64 = 20_480;

/// GPUs with less than 7,000 MiB dedicated VRAM (~6.8 GiB) are in the 6 GB class
/// (e.g. RTX 4050 / 3060 / 2060 6 GB, GTX 1660), distinct from 8 GB cards (~7.8-8.0 GiB).
pub const VRAM_6GB_BELOW_MB: u64 = 7_000;

/// GPUs with less than 8.5 GiB dedicated VRAM (6 GB / 8 GB cards) enable 8 GB safe defaults.
pub const VRAM_8GB_BELOW_MB: u64 = 8_704;

/// Upper bound (inclusive) for 10 GB VRAM cards (e.g. RTX 3080 10 GB), leaving
/// 12 GB+ cards (e.g. RTX 4070 12,010 MB) completely untouched.
pub const VRAM_10GB_MAX_MB: u64 = 10_500;

/// Warn at startup when Windows has less than 2 GiB of available commit headroom
/// (RAM + pagefile left, `MEMORYSTATUSEX::ullAvailPageFile`).
#[cfg_attr(not(windows), allow(dead_code))]
pub const COMMIT_HEADROOM_WARN_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Hardware snapshot detected at startup.
#[derive(Debug, Default, Clone)]
pub struct HardwareInfo {
    /// Total physical system RAM in MiB.
    pub ram_mb: Option<u64>,
    /// Primary discrete/hardware GPU adapter name.
    pub gpu_name: Option<String>,
    /// Primary hardware GPU dedicated VRAM in MiB.
    pub vram_mb: Option<u64>,
}

/// GPU VRAM tier classification for safe defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VramTier {
    /// 12 GB+ (or unknown) VRAM: untouched Xiaohu defaults.
    Standard,
    /// 10 GB VRAM tier (`8.5..=10.5 GB`, e.g. RTX 3080 10 GB).
    Card10Gb,
    /// `<8.5 GB` VRAM tier (6 GB / 8 GB cards, or `--card-8gb`).
    Card8Gb,
}

/// Whether 16 GB RAM safe defaults should activate:
/// `--no-ram-16gb` always disables, `--ram-16gb` always enables, otherwise
/// auto-enables strictly when detected RAM is `< 20,480 MB` (leaving 32 GB+ untouched).
pub fn ram_16gb_active(force_on: bool, force_off: bool, ram_mb: Option<u64>) -> bool {
    !force_off && (force_on || ram_mb.is_some_and(|mb| mb > 0 && mb < RAM_16GB_BELOW_MB))
}

/// Classifies the GPU VRAM tier:
/// `--no-card-8gb` always yields `Standard`; `--card-8gb` yields `Card8Gb`;
/// otherwise `< 8,704 MB` -> `Card8Gb`, `8,704..=10,500 MB` -> `Card10Gb`,
/// and `> 10,500 MB` (12+ GB) -> `Standard`.
pub fn vram_tier(force_8gb: bool, force_off: bool, vram_mb: Option<u64>) -> VramTier {
    if force_off {
        return VramTier::Standard;
    }
    if force_8gb {
        return VramTier::Card8Gb;
    }
    match vram_mb {
        Some(mb) if mb > 0 && mb < VRAM_8GB_BELOW_MB => VramTier::Card8Gb,
        Some(mb) if (VRAM_8GB_BELOW_MB..=VRAM_10GB_MAX_MB).contains(&mb) => VramTier::Card10Gb,
        _ => VramTier::Standard,
    }
}

/// Parses the opt-in `XIAOHU_CARD6_PROFILE` / `VICTORY_CARD6_PROFILE` switch value.
/// Default is OFF (`false`); only `1`, `on`, `true`, `yes` enable it.
pub fn parse_card6_profile_value(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "on" | "true" | "yes"
        )
    })
}

/// Resolves `XIAOHU_CARD6_PROFILE` (alias `VICTORY_CARD6_PROFILE`) from an env map.
pub fn card6_profile_from_map(env: &std::collections::BTreeMap<String, String>) -> bool {
    let raw = env
        .get("XIAOHU_CARD6_PROFILE")
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            env.get("VICTORY_CARD6_PROFILE")
                .filter(|v| !v.trim().is_empty())
        })
        .map(String::as_str);
    parse_card6_profile_value(raw)
}

/// Reads `XIAOHU_CARD6_PROFILE` (alias `VICTORY_CARD6_PROFILE`) once at startup
/// and logs its state once. Default OFF; nothing changes when unset or off.
pub fn card6_profile_enabled() -> bool {
    static CARD6_PROFILE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CARD6_PROFILE.get_or_init(|| {
        let raw = std::env::var("XIAOHU_CARD6_PROFILE")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_CARD6_PROFILE")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        let enabled = parse_card6_profile_value(raw.as_deref());
        tracing::info!(
            "card6_profile: {} (XIAOHU_CARD6_PROFILE)",
            if enabled { "on" } else { "off" }
        );
        enabled
    })
}

/// Recommended NVIDIA driver shader heap (`0x001ABC0F`) in MiB:
/// `1024` MiB on 6 GB cards (`< 7000 MB` dedicated VRAM) to avoid wasting ~1 GiB
/// of scarce VRAM/commit while still preventing 512 MiB `0x887A0005` crashes;
/// `2048` MiB on 8 GB+ or unknown cards.
pub fn recommended_nv_heap_mb(vram_mb: Option<u64>) -> u32 {
    if vram_mb.is_some_and(|mb| mb > 0 && mb < VRAM_6GB_BELOW_MB) {
        1024
    } else {
        2048
    }
}

/// Cards under this many MB are of the 4 GB class: the game needs about 2 GB
/// more than Windows leaves it there.
const VRAM_4GB_BELOW_MB: u64 = 5_000;
/// Under this many MB it is no graphics card the game starts on (they begin at
/// 4 GB) but a processor's graphics, which take the rest from the PC's memory:
/// what Windows leaves a card says nothing about them.
const VRAM_OWN_BELOW_MB: u64 = 3_000;
/// What the game needs on the card as a Series S at 1080p with DLSS at 0.5,
/// ray tracing and frame generation off, standing in the city, in MB.
const NEEDS_1080P_MB: u64 = 5_400;

/// What Windows leaves the game of a card's `mb`, in MB (84 %, as
/// `XIAOHU_SIMULATE_VRAM_MB` takes it).
fn windows_leaves_mb(mb: u64) -> u64 {
    mb * 84 / 100
}

/// Actionable VRAM advice for 4 GB (`< 5,000 MB`), 6 GB (`< 7,000 MB`) and 8 GB (`7,000..8,704 MB`) cards.
/// Returns `None` for 10 GB+ / 12 GB+ or unknown VRAM.
pub fn vram_tier_advice(vram_mb: Option<u64>, card6_profile: bool) -> Option<String> {
    let mb = vram_mb?;
    if mb == 0 || mb >= VRAM_8GB_BELOW_MB {
        return None;
    }
    if mb < VRAM_6GB_BELOW_MB {
        if card6_profile {
            return Some(format!(
                "6 GB VRAM ({mb} MB): opt-in 6 GB card profile active (Series S, ray tracing off, \
                 frame generation off, texture detail 1 level down, stream budget 2500 MB, \
                 Performance scale 0.5). Use 1024 MiB NVIDIA shader heap (not 2048 MiB)."
            ));
        }
        if mb < VRAM_OWN_BELOW_MB {
            return Some(format!(
                "{mb} MB of graphics memory of its own: integrated graphics take the rest from the PC's \
                 memory. Use 1280x720 output (XIAOHU_RESOLUTION=1280x720), Series S, ray tracing off and \
                 frame generation off."
            ));
        }
        let leaves = windows_leaves_mb(mb);
        if mb < VRAM_4GB_BELOW_MB {
            return Some(format!(
                "4 GB VRAM ({mb} MB): too little for this game. It needs about {NEEDS_1080P_MB} MB at \
                 1080p with everything off, and Windows leaves it about {leaves} MB: expect low and \
                 uneven frame rates. Use 1280x720 output (XIAOHU_RESOLUTION=1280x720), Series S, ray \
                 tracing off, frame generation off, and keep stream budget at 2500 MB (never below \
                 2500)."
            ));
        }
        return Some(format!(
            "6 GB VRAM ({mb} MB): Windows leaves the game about {leaves} MB, and at 1080p it needs \
             about {NEEDS_1080P_MB} MB with ray tracing off and frame generation off. Turn ray \
             tracing off first, then DLSS frame generation (it takes about 500 MB), use Series S, \
             close browsers and other programs that use the card, keep stream budget at 2500 MB \
             (never below 2500), and use 1024 MiB NVIDIA shader heap. Texture detail 1 level down \
             (XIAOHU_TEXTURE_DETAIL=1) frees only about 40 MB. Opt in with XIAOHU_CARD6_PROFILE=1 or \
             the launcher's 6 GB VRAM profile button."
        ));
    }
    Some(format!(
        "8 GB VRAM ({mb} MB): turn ray tracing off first if VRAM fills or stutters, keep frame \
         generation at 2x max (or off if VRAM stays tight), step texture detail down 1 level \
         (F1 > Picture / XIAOHU_TEXTURE_DETAIL=1) if textures sharpen late, and keep stream \
         budget at 2500 MB or default."
    ))
}

/// Returns an actionable startup warning when Windows has less than 2 GiB of available
/// commit headroom (`ullAvailPageFile`), or `None` when headroom is sufficient (or unknown).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn commit_headroom_warning(avail_commit_bytes: Option<u64>) -> Option<String> {
    let bytes = avail_commit_bytes?;
    if bytes >= COMMIT_HEADROOM_WARN_BYTES {
        return None;
    }
    let gib = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    Some(format!(
        "Low Windows commit headroom: only {gib:.1} GiB of RAM + pagefile commit left (under 2.0 GiB). \
         Allocations may fail (0x8007000E) during loading. Close heavy background apps (browsers, overlays) \
         and ensure Windows uses a system-managed pagefile on a drive with at least ~30 GB of free disk space."
    ))
}

/// Detects physical RAM and primary hardware GPU VRAM (read-only, sub-millisecond).
#[cfg(windows)]
pub fn detect_hardware() -> HardwareInfo {
    let ram_mb = query_total_ram_mb();
    let (gpu_name, vram_mb) = query_primary_gpu()
        .map(|(n, mb)| (Some(n), Some(xiaohu_gpu::dxgi::cap_dedicated_mb(mb))))
        .unwrap_or((None, None));
    HardwareInfo {
        ram_mb,
        gpu_name,
        vram_mb,
    }
}

#[cfg(not(windows))]
pub fn detect_hardware() -> HardwareInfo {
    HardwareInfo::default()
}

#[cfg(windows)]
fn query_total_ram_mb() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: properly sized MEMORYSTATUSEX output struct.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 || status.ullTotalPhys == 0 {
        return None;
    }
    Some(xiaohu_core::sim_pc::total_ram(status.ullTotalPhys) >> 20)
}

#[cfg(windows)]
fn query_avail_commit_bytes() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: properly sized MEMORYSTATUSEX output struct.
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 || status.ullTotalPageFile == 0 {
        return None;
    }
    Some(status.ullAvailPageFile)
}

#[cfg(windows)]
fn query_primary_gpu() -> Option<(String, u64)> {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::FreeLibrary;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

    #[repr(C)]
    struct DxgiAdapterDesc1 {
        description: [u16; 128],
        vendor_id: u32,
        device_id: u32,
        sub_sys_id: u32,
        revision: u32,
        dedicated_video_memory: usize,
        dedicated_system_memory: usize,
        shared_system_memory: usize,
        adapter_luid: [u32; 2],
        flags: u32,
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(std::mem::size_of::<DxgiAdapterDesc1>() == 312);

    const DXGI_ADAPTER_FLAG_SOFTWARE: u32 = 2;
    // IID_IDXGIFactory1 = {770aae78-f26f-4dba-a829-253c83d1b387}
    const IID_IDXGIFACTORY1: [u8; 16] = [
        0x78, 0xae, 0x0a, 0x77, 0x6f, 0xf2, 0xba, 0x4d, 0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3,
        0x87,
    ];

    type CreateDxgiFactory1Fn =
        unsafe extern "system" fn(*const [u8; 16], *mut *mut c_void) -> i32;
    type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;
    type EnumAdapters1Fn = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
    type GetDesc1Fn = unsafe extern "system" fn(*mut c_void, *mut DxgiAdapterDesc1) -> i32;

    let dll_name: Vec<u16> = "dxgi.dll".encode_utf16().chain(Some(0)).collect();
    // SAFETY: NUL-terminated system DLL name.
    let module = unsafe { LoadLibraryW(dll_name.as_ptr()) };
    if module.is_null() {
        return None;
    }

    let preferred = std::env::var("XIAOHU_ADAPTER")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var("VICTORY_ADAPTER")
                .ok()
                .filter(|v| !v.trim().is_empty())
        })
        .map(|s| s.trim().to_ascii_lowercase());

    let result = (|| -> Option<(String, u64)> {
        // SAFETY: standard dxgi.dll export.
        let proc = unsafe { GetProcAddress(module, c"CreateDXGIFactory1".as_ptr().cast()) }?;
        let create_factory: CreateDxgiFactory1Fn = unsafe { std::mem::transmute(proc) };

        let mut factory: *mut c_void = std::ptr::null_mut();
        if unsafe { create_factory(&IID_IDXGIFACTORY1, &mut factory) } < 0 || factory.is_null() {
            return None;
        }

        let factory_vtbl = unsafe { *(factory as *const *const *const c_void) };
        let factory_release: ReleaseFn = unsafe { std::mem::transmute(*factory_vtbl.add(2)) };
        let enum_adapters1: EnumAdapters1Fn =
            unsafe { std::mem::transmute(*factory_vtbl.add(12)) };

        let mut best: Option<(String, u64)> = None;
        let mut matched: Option<(String, u64)> = None;

        for idx in 0..32u32 {
            let mut adapter: *mut c_void = std::ptr::null_mut();
            let hr = unsafe { enum_adapters1(factory, idx, &mut adapter) };
            if hr < 0 || adapter.is_null() {
                break;
            }
            let adapter_vtbl = unsafe { *(adapter as *const *const *const c_void) };
            let adapter_release: ReleaseFn = unsafe { std::mem::transmute(*adapter_vtbl.add(2)) };
            let get_desc1: GetDesc1Fn = unsafe { std::mem::transmute(*adapter_vtbl.add(10)) };

            let mut desc: DxgiAdapterDesc1 = unsafe { std::mem::zeroed() };
            let ok = unsafe { get_desc1(adapter, &mut desc) } >= 0;
            unsafe { adapter_release(adapter) };

            if !ok || (desc.flags & DXGI_ADAPTER_FLAG_SOFTWARE) != 0 {
                continue;
            }
            let end = desc
                .description
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(desc.description.len());
            let name = String::from_utf16_lossy(&desc.description[..end])
                .trim()
                .to_owned();
            let vram_mb = (desc.dedicated_video_memory as u64) >> 20;
            if let Some(ref want) = preferred
                && matched.is_none()
                && name.to_ascii_lowercase().contains(want)
            {
                matched = Some((name.clone(), vram_mb));
            }
            if best.as_ref().is_none_or(|(_, mb)| vram_mb > *mb) {
                best = Some((name, vram_mb));
            }
        }

        unsafe { factory_release(factory) };
        matched.or(best)
    })();

    // SAFETY: balanced FreeLibrary for our LoadLibraryW handle after all COM objects were released.
    unsafe { FreeLibrary(module) };
    result
}

/// The exit code of `victory nv-profile` when it refused to modify an NVIDIA
/// profile that is not ours because `--allow-existing-profile` was not given.
/// Other failures end with 1, and command-line errors with 2.
pub const NV_PROFILE_EXISTING_PROFILE_EXIT: u32 = 3;

/// Whether `victory nv-profile --mb`, which writes by executable name, can
/// change the NVIDIA profile the driver applies to this executable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeapTarget {
    /// Our own profile applies (current or legacy), or none yet: the command can.
    Ours,
    /// Another program's NVIDIA profile applies, by its name. The command changes
    /// it only with `--allow-existing-profile`, for every program in that profile,
    /// and `victory nv-profile --remove` will not undo it.
    Existing(String),
    /// The driver matches this executable by its full launch path to a different
    /// profile than its basename finds: the command's basename write does not reach it.
    ByPath,
}

/// NVIDIA's shader heap for this executable, as read at startup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeapRead {
    /// The effective profile's size in MiB; `None` when unset (the driver's 512 MiB).
    pub mb: Option<u32>,
    /// Whether `victory nv-profile --mb` reaches the effective profile.
    pub target: HeapTarget,
}

/// Startup log line for NVIDIA's driver shader heap (`None`: no NVIDIA driver,
/// nothing to say).
#[cfg_attr(not(windows), allow(dead_code))]
fn nvidia_shader_heap_line(read: Option<Option<u32>>) -> Option<String> {
    Some(match read? {
        None => "shader heap: 512 MiB, the driver's default".to_owned(),
        Some(mb) => format!("shader heap: {mb} MiB, from the driver profile"),
    })
}

/// Whether `XIAOHU_NO_ADVISOR` (or its `VICTORY_NO_ADVISOR` alias when primary
/// is unset or blank) silences [`check`], read through [`xiaohu_core::switch`].
#[cfg(any(windows, test))]
fn silenced() -> bool {
    silenced_for(
        std::env::var_os("XIAOHU_NO_ADVISOR").as_deref(),
        std::env::var_os("VICTORY_NO_ADVISOR").as_deref(),
    )
}

/// `XIAOHU_NO_ADVISOR` / `VICTORY_NO_ADVISOR` already read: the shared switch
/// policy decides, with `XIAOHU_NO_ADVISOR` beating `VICTORY_NO_ADVISOR`.
#[cfg(any(windows, test))]
fn silenced_for(primary: Option<&std::ffi::OsStr>, alias: Option<&std::ffi::OsStr>) -> bool {
    xiaohu_core::switch::on_either_in("XIAOHU_NO_ADVISOR", primary, "VICTORY_NO_ADVISOR", alias)
}

#[cfg(windows)]
pub fn check(
    read: Option<&HeapRead>,
    own_exe: Option<&std::path::Path>,
    vram_mb: Option<u64>,
) {
    // Always tell the device-removal report what the driver profile held at
    // startup, even if console advisor warnings are silenced.
    if let Some(read) = read {
        xiaohu_gpu::nvheap::shader_heap_is(read.mb, removal_target(&read.target, own_exe));
    }
    let card6_on = card6_profile_enabled();
    if silenced() {
        return;
    }

    // 1. NVIDIA shader heap check. A profile matched by the full path that
    // `nv-profile` does not write gets no command: the start's NVIDIA line
    // already says so.
    if let Some(line) = nvidia_shader_heap_line(read.map(|r| r.mb)) {
        crate::outln!("nvidia         {line}");
        tracing::info!("nvidia: {line}");
    }
    if let Some(read) = read
        && read.mb.is_none_or(|mb| mb < 1024)
    {
        let fix = heap_fix_for_vram(own_exe, &read.target, vram_mb);
        if !fix.is_empty() {
            eprintln!("[Xiaohu advisor] {}", xiaohu_core::i18n::text("advisor.nv_heap_warn"));
            for line in fix {
                eprintln!("[Xiaohu advisor] {line}");
            }
        }
    }

    // 2. SMBIOS Type 17 RAM speed vs rated speed check (XMP/EXPO off detection)
    if let Some((configured, rated)) = check_ram_below_rated() {
        eprintln!(
            "[Xiaohu advisor] {}",
            xiaohu_core::i18n::format("advisor.ram_below_rated", &[&configured, &rated])
        );
    }

    // 3. Windows available commit / pagefile headroom check (< 2 GiB)
    if let Some(warning) = commit_headroom_warning(query_avail_commit_bytes()) {
        tracing::warn!("{warning}");
        eprintln!("[Xiaohu advisor] {warning}");
    }

    // 3b. Page-file drive free space and total commit headroom counting page-file growth
    let system_drive = std::env::var("SystemDrive")
        .ok()
        .and_then(|d| xiaohu_core::commit::drive_of(&d));
    let pf_advice = page_file_advice(
        xiaohu_core::commit::system_commit(),
        xiaohu_core::commit::page_files().as_deref(),
        system_drive,
        xiaohu_core::commit::drive_free,
    );
    if let Some(low) = pf_advice.low_disk {
        eprintln!(
            "{}",
            xiaohu_core::i18n::format(
                "advisor.page_file_disk_low",
                &[
                    &char::from(low.drive),
                    &low.free_mib,
                    &(DISK_RESERVE_MIB >> 10)
                ]
            )
        );
    }
    if let Some(tight) = pf_advice.tight {
        eprintln!(
            "{}",
            xiaohu_core::i18n::format(
                "advisor.commit_low",
                &[
                    &tight.used_mib,
                    &tight.limit_mib,
                    &tight.free_mib,
                    &(RUN_COMMIT_MIB >> 10)
                ]
            )
        );
        let fix = match pf_advice.disk_fix {
            Some(drive) => {
                xiaohu_core::i18n::format("advisor.commit_low_fix_disk", &[&char::from(drive)])
            }
            None => xiaohu_core::i18n::format("advisor.commit_low_fix", &[&tight.short_gib]),
        };
        eprintln!("{fix}");
    }

    // 4. 6 GB / 8 GB VRAM guidance (advice only; never changes settings unless opted in)
    if let Some(advice) = vram_tier_advice(vram_mb, card6_on) {
        tracing::info!("advisor: {advice}");
        eprintln!("[Xiaohu advisor] {advice}");
    }
}

/// The advisor's lines that raise the heap for `target`, with the executable
/// resolved for [`nv_heap_fix_for_mb`], preferring `own_exe` captured before
/// `XIAOHU_HOST_NAME` / `VICTORY_HOST_NAME` masks `std::env::current_exe()`.
#[cfg(any(windows, test))]
pub(crate) fn heap_fix_for(
    own_exe: Option<&std::path::Path>,
    target: &HeapTarget,
) -> Vec<String> {
    heap_fix_for_vram(own_exe, target, None)
}

#[cfg(any(windows, test))]
pub(crate) fn heap_fix_for_vram(
    own_exe: Option<&std::path::Path>,
    target: &HeapTarget,
    vram_mb: Option<u64>,
) -> Vec<String> {
    let fallback;
    let exe = match own_exe {
        Some(path) => Some(path),
        None => {
            fallback = std::env::current_exe().ok();
            fallback.as_deref()
        }
    };
    nv_heap_fix_for_mb(exe, target, recommended_nv_heap_mb(vram_mb))
}

/// The shader heap fix with this `victory.exe` named in full (plus the
/// one-click `Fix-NVIDIA-ShaderHeap.cmd` helper). An administrator
/// PowerShell starts in `System32`, where a bare `victory.exe` is not found.
/// An executable in another program's profile gets both choices, since the
/// plain command is refused there; one matched by its full path to a profile
/// the command does not write gets none.
#[cfg(any(windows, test))]
#[allow(dead_code)]
fn nv_heap_fix(exe: Option<&std::path::Path>, target: &HeapTarget) -> Vec<String> {
    nv_heap_fix_for_mb(exe, target, 2048)
}

#[cfg(any(windows, test))]
fn nv_heap_fix_for_mb(
    exe: Option<&std::path::Path>,
    target: &HeapTarget,
    mb: u32,
) -> Vec<String> {
    use xiaohu_core::i18n::format as i18n_format;

    let exe = exe.map_or_else(|| "victory.exe".to_owned(), |path| path.display().to_string());
    let helper = if mb == 1024 {
        "Fix-NVIDIA-ShaderHeap.cmd -MB 1024"
    } else {
        "Fix-NVIDIA-ShaderHeap.cmd"
    };
    let helper_opt_in = if mb == 1024 {
        "Fix-NVIDIA-ShaderHeap.cmd -MB 1024 -AllowExistingProfile"
    } else {
        "Fix-NVIDIA-ShaderHeap.cmd -AllowExistingProfile"
    };
    match target {
        HeapTarget::Ours => {
            let cmd = format!(
                "{} (or double-click {helper})",
                nv_heap_command_for_mb(&exe, mb, false)
            );
            vec![i18n_format("advisor.nv_heap_fix", &[&cmd])]
        }
        HeapTarget::Existing(name) => {
            let reassign_cmd = format!(
                "{} (or double-click {helper})",
                nv_heap_command_for_mb(&exe, mb, false)
            );
            let opt_in_cmd = format!(
                "{} (or {helper_opt_in})",
                nv_heap_command_for_mb(&exe, mb, true)
            );
            vec![
                i18n_format("advisor.nv_heap_existing_profile", &[name]),
                i18n_format("advisor.nv_heap_fix_reassign", &[&reassign_cmd]),
                i18n_format("advisor.nv_heap_fix_existing", &[name, &opt_in_cmd]),
            ]
        }
        HeapTarget::ByPath => Vec::new(),
    }
}

/// `nv-profile --mb <mb>` for `exe` (with `--allow-existing-profile` when
/// `allow_existing_profile`): the bare path when it needs no quoting, which
/// runs in cmd.exe and PowerShell alike; otherwise a PowerShell call with
/// the path as a literal single-quoted string (quotes doubled), so `$` and
/// backticks in a folder name are not expanded.
#[cfg(any(windows, test))]
#[allow(dead_code)]
fn nv_heap_command(exe: &str) -> String {
    nv_heap_command_for_mb(exe, 2048, false)
}

/// The target as the device-removal report keeps it, which offers the plain
/// `nv-profile --mb` only where it raises the heap, and through `own_exe`:
/// the command writes for the name of the executable that runs it, so a
/// renamed copy has to be the one named (as [`nv_heap_command_for_mb`] has it).
#[cfg(any(windows, test))]
fn removal_target(target: &HeapTarget, own_exe: Option<&std::path::Path>) -> xiaohu_gpu::nvheap::Target {
    match target {
        HeapTarget::Ours => xiaohu_gpu::nvheap::Target::Ours(
            own_exe.map(|path| powershell_invocation(&path.display().to_string())),
        ),
        HeapTarget::Existing(name) => xiaohu_gpu::nvheap::Target::Existing(name.clone()),
        HeapTarget::ByPath => xiaohu_gpu::nvheap::Target::ByPath,
    }
}

#[cfg(any(windows, test))]
fn powershell_invocation(exe: &str) -> String {
    let bare = exe
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '\\' | ':' | '.' | '_' | '-'));
    if bare {
        return exe.to_owned();
    }
    let mut quoted = String::with_capacity(exe.len() + 2);
    for c in exe.chars() {
        // PowerShell also reads the typographic single quotes as quotes.
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            quoted.push(c);
        }
        quoted.push(c);
    }
    format!("& '{quoted}'")
}

#[cfg(any(windows, test))]
pub(crate) fn nv_heap_command_for_mb(
    exe: &str,
    mb: u32,
    allow_existing_profile: bool,
) -> String {
    let opt_in = if allow_existing_profile {
        " --allow-existing-profile"
    } else {
        ""
    };
    format!("{} nv-profile --mb {mb}{opt_in}", powershell_invocation(exe))
}

#[cfg(not(windows))]
pub fn check(
    _read: Option<&HeapRead>,
    _own_exe: Option<&std::path::Path>,
    _vram_mb: Option<u64>,
) {
    let _ = card6_profile_enabled();
}

/// Reads SMBIOS Type 17 (Memory Device) tables via `GetSystemFirmwareTable('RSMB', 0)`.
/// Returns `Some((configured_mts, rated_mts))` if any populated DIMM is running
/// meaningfully below its rated speed (e.g., 2133 vs 3200 MT/s).
#[cfg(windows)]
fn check_ram_below_rated() -> Option<(u16, u16)> {
    const RSMB: u32 = u32::from_be_bytes(*b"RSMB");
    unsafe extern "system" {
        fn GetSystemFirmwareTable(
            provider: u32,
            id: u32,
            buf: *mut u8,
            size: u32,
        ) -> u32;
    }
    let size = unsafe { GetSystemFirmwareTable(RSMB, 0, std::ptr::null_mut(), 0) };
    if !(16..=4 * 1024 * 1024).contains(&size) {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    let got = unsafe { GetSystemFirmwareTable(RSMB, 0, buf.as_mut_ptr(), size) };
    if got < 16 || got > size {
        return None;
    }
    // RawSMBIOSData header is 8 bytes; table data starts at offset 8.
    parse_smbios_ram_below_rated(&buf[8..got as usize])
}

/// Parses raw SMBIOS table bytes (after the 8-byte `RawSMBIOSData` header)
/// for Type 17 (Memory Device) entries running meaningfully below their rated
/// speed.
fn parse_smbios_ram_below_rated(data: &[u8]) -> Option<(u16, u16)> {
    let mut i = 0usize;
    let mut worst: Option<(u16, u16)> = None;
    while i + 4 <= data.len() {
        let kind = data[i];
        let len = data[i + 1] as usize;
        if len < 4 || i + len > data.len() {
            break;
        }
        // SMBIOS Type 17: Memory Device
        // Offset 0x0C: Size (u16; 0 = empty slot, 0xFFFF = unknown)
        // Offset 0x15: Speed (rated MT/s, u16)
        // Offset 0x20: Configured Memory Speed (MT/s, u16, SMBIOS 2.7+)
        if kind == 17 && len >= 0x22 {
            let mem_size = u16::from_le_bytes([data[i + 0x0C], data[i + 0x0D]]);
            let rated = u16::from_le_bytes([data[i + 0x15], data[i + 0x16]]);
            let configured = u16::from_le_bytes([data[i + 0x20], data[i + 0x21]]);
            if mem_size != 0
                && mem_size != 0xFFFF
                && (2400..20000).contains(&rated)
                && configured >= 1600
                && configured.saturating_add(200) < rated
            {
                worst = Some(match worst {
                    Some((c, r)) if c <= configured => (c, r),
                    _ => (configured, rated),
                });
            }
        }
        // Advance past formatted area + double-NUL string section.
        let mut j = i + len;
        let mut terminated = false;
        while j + 1 < data.len() {
            if data[j] == 0 && data[j + 1] == 0 {
                j += 2;
                terminated = true;
                break;
            }
            j += 1;
        }
        if !terminated {
            break;
        }
        i = j;
    }
    worst
}

#[cfg(any(windows, test))]
const RUN_COMMIT_MIB: u64 = 24 << 10;

/// Free space a page-file drive keeps, in MiB: the reserve left on each drive
/// holding a growable page file, so page file growth into it is not counted,
/// and a drive with less is warned of.
#[cfg(any(windows, test))]
const DISK_RESERVE_MIB: u64 = xiaohu_core::commit::PAGE_FILE_DRIVE_RESERVE >> 20;

/// A drive holding a page file Windows may still grow, with less than
/// [`DISK_RESERVE_MIB`] free.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LowDisk {
    drive: u8,
    free_mib: u64,
}

/// The commit at the start, when it leaves a run too little.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CommitTight {
    used_mib: u64,
    limit_mib: u64,
    free_mib: u64,
    short_gib: u64,
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PageFileAdvice {
    low_disk: Option<LowDisk>,
    tight: Option<CommitTight>,
    disk_fix: Option<u8>,
}

#[cfg(any(windows, test))]
fn disk_capped_drive(
    files: &[xiaohu_core::commit::PageFile],
    free_for: &mut impl FnMut(u8) -> Option<u64>,
) -> Option<u8> {
    let mut per_drive: Vec<(u8, u64)> = Vec::new();
    for file in files {
        let Some(drive) = file.drive else { continue };
        let grows = file.most.saturating_sub(file.size);
        match per_drive.iter_mut().find(|d| d.0 == drive) {
            Some(d) => d.1 = d.1.saturating_add(grows),
            None => per_drive.push((drive, grows)),
        }
    }
    for (drive, grows) in per_drive {
        if grows == 0 {
            continue;
        }
        if free_for(drive).is_some_and(|free| {
            free.saturating_sub(xiaohu_core::commit::PAGE_FILE_DRIVE_RESERVE) < grows
        }) {
            return Some(drive);
        }
    }
    None
}

#[cfg(any(windows, test))]
fn page_file_advice(
    commit: Option<xiaohu_core::commit::SystemCommit>,
    files: Option<&[xiaohu_core::commit::PageFile]>,
    system_drive: Option<u8>,
    mut free_for: impl FnMut(u8) -> Option<u64>,
) -> PageFileAdvice {
    let mut low_disk_on = |drive: u8| {
        let free_mib = free_for(drive)? >> 20;
        (free_mib < DISK_RESERVE_MIB).then_some(LowDisk { drive, free_mib })
    };
    let low_disk = match files {
        Some(files) => files
            .iter()
            .filter(|f| f.most > f.size)
            .find_map(|f| low_disk_on(f.drive?)),
        None => system_drive.and_then(low_disk_on),
    };
    let tight = match (commit, files) {
        (Some(commit), Some(files)) => {
            let growth = xiaohu_core::commit::usable_growth(
                files,
                &mut free_for,
                xiaohu_core::commit::PAGE_FILE_DRIVE_RESERVE,
            );
            page_file_commit_warning(commit, growth)
        }
        _ => None,
    };
    let disk_fix = if tight.is_some() {
        low_disk
            .map(|low| low.drive)
            .or_else(|| files.and_then(|files| disk_capped_drive(files, &mut free_for)))
    } else {
        None
    };
    PageFileAdvice { low_disk, tight, disk_fix }
}

#[cfg(any(windows, test))]
fn page_file_commit_warning(
    commit: xiaohu_core::commit::SystemCommit,
    growth: u64,
) -> Option<CommitTight> {
    let free_mib = commit
        .limit
        .saturating_add(growth)
        .saturating_sub(commit.used)
        >> 20;
    (free_mib < RUN_COMMIT_MIB).then(|| CommitTight {
        used_mib: commit.used >> 20,
        limit_mib: commit.limit >> 20,
        free_mib,
        short_gib: (RUN_COMMIT_MIB - free_mib).div_ceil(1 << 10),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ram_16gb_detection_leaves_32gb_untouched() {
        assert!(ram_16gb_active(false, false, Some(16_384)));
        assert!(ram_16gb_active(false, false, Some(15_900)));
        assert!(!ram_16gb_active(false, false, Some(20_480)));
        assert!(!ram_16gb_active(false, false, Some(32_768)));
        assert!(!ram_16gb_active(false, false, None));
        assert!(ram_16gb_active(true, false, Some(32_768)));
        assert!(!ram_16gb_active(true, true, Some(16_384)));
    }

    #[test]
    fn vram_tier_classifies_8gb_10gb_and_leaves_12gb_plus_untouched() {
        assert_eq!(vram_tier(false, false, Some(6_144)), VramTier::Card8Gb);
        assert_eq!(vram_tier(false, false, Some(8_151)), VramTier::Card8Gb);
        assert_eq!(vram_tier(false, false, Some(10_076)), VramTier::Card10Gb);
        assert_eq!(vram_tier(false, false, Some(10_240)), VramTier::Card10Gb);
        assert_eq!(vram_tier(false, false, Some(12_010)), VramTier::Standard);
        assert_eq!(vram_tier(false, false, Some(16_384)), VramTier::Standard);
        assert_eq!(vram_tier(false, false, Some(24_576)), VramTier::Standard);
        assert_eq!(vram_tier(false, false, None), VramTier::Standard);
        assert_eq!(vram_tier(true, false, Some(24_576)), VramTier::Card8Gb);
        assert_eq!(vram_tier(true, true, Some(8_151)), VramTier::Standard);
    }

    #[test]
    fn commit_headroom_warns_strictly_below_2_gib() {
        assert_eq!(commit_headroom_warning(None), None);
        assert_eq!(commit_headroom_warning(Some(COMMIT_HEADROOM_WARN_BYTES)), None);
        assert_eq!(
            commit_headroom_warning(Some(12 * 1024 * 1024 * 1024)),
            None
        );

        let low = commit_headroom_warning(Some(300 << 20))
            .expect("expected warning below 2 GiB commit headroom");
        assert!(low.contains("0.3 GiB"), "{low}");
        assert!(low.contains("system-managed pagefile"), "{low}");
        assert!(low.contains("~30 GB"), "{low}");

        let boundary = commit_headroom_warning(Some(COMMIT_HEADROOM_WARN_BYTES - 1));
        assert!(boundary.is_some());

        let zero = commit_headroom_warning(Some(0));
        assert!(zero.is_some());
    }

    fn type17(mem_size: u16, rated: u16, configured: u16, strings: &[u8]) -> Vec<u8> {
        let mut t = vec![0u8; 0x28];
        t[0] = 17;
        t[1] = t.len() as u8;
        t[0x0C..0x0E].copy_from_slice(&mem_size.to_le_bytes());
        t[0x15..0x17].copy_from_slice(&rated.to_le_bytes());
        t[0x20..0x22].copy_from_slice(&configured.to_le_bytes());
        if strings.is_empty() {
            t.extend_from_slice(&[0, 0]);
        } else {
            t.extend_from_slice(strings);
            t.push(0);
        }
        t
    }

    #[test]
    fn detects_xmp_off_and_picks_slowest_populated_dimm() {
        let mut table = Vec::new();
        // Type 0 header with a string section before Type 17 entries.
        table.extend_from_slice(&[0, 8, 0, 0, 0, 0, 0, 0]);
        table.extend_from_slice(b"BIOS\0\0");
        // Populated DIMM at rated speed (3200/3200): no warning.
        table.extend_from_slice(&type17(16384, 3200, 3200, b"DIMM_A1\0"));
        assert_eq!(parse_smbios_ram_below_rated(&table), None);

        // Add two underclocked DIMMs: 2666/3600 and 2133/3200 -> reports slowest (2133, 3200).
        table.extend_from_slice(&type17(16384, 3600, 2666, b"DIMM_A2\0"));
        table.extend_from_slice(&type17(16384, 3200, 2133, b"DIMM_B2\0"));
        assert_eq!(parse_smbios_ram_below_rated(&table), Some((2133, 3200)));
    }

    #[test]
    fn ignores_empty_and_unknown_size_slots() {
        let mut table = Vec::new();
        table.extend_from_slice(&type17(0, 3200, 2133, &[]));
        table.extend_from_slice(&type17(0xFFFF, 3200, 2133, &[]));
        assert_eq!(parse_smbios_ram_below_rated(&table), None);
    }

    #[test]
    fn ignores_out_of_range_configured_speeds_without_overflowing() {
        for configured in [u16::MAX - 100, u16::MAX] {
            let table = type17(16384, 3200, configured, &[]);
            assert_eq!(parse_smbios_ram_below_rated(&table), None);
        }
    }

    #[test]
    fn heap_command_is_the_bare_path_when_no_quoting_is_needed() {
        assert_eq!(
            nv_heap_command(r"D:\Games\Xiaohu\bin\victory.exe"),
            r"D:\Games\Xiaohu\bin\victory.exe nv-profile --mb 2048"
        );
    }

    #[test]
    fn heap_command_single_quotes_a_path_with_a_space() {
        assert_eq!(
            nv_heap_command(r"C:\Games\My Xiaohu\Xiaohu\bin\victory.exe"),
            r"& 'C:\Games\My Xiaohu\Xiaohu\bin\victory.exe' nv-profile --mb 2048"
        );
    }

    #[test]
    fn heap_command_keeps_dollar_literal_and_doubles_single_quotes() {
        assert_eq!(
            nv_heap_command(r"D:\$old\O'Neil\victory.exe"),
            r"& 'D:\$old\O''Neil\victory.exe' nv-profile --mb 2048"
        );
        assert_eq!(
            nv_heap_command("D:\\a`b\\O\u{2019}s\\victory.exe"),
            "& 'D:\\a`b\\O\u{2019}\u{2019}s\\victory.exe' nv-profile --mb 2048"
        );
    }

    #[test]
    fn heap_command_appends_the_existing_profile_opt_in_and_the_size() {
        assert_eq!(
            nv_heap_command_for_mb(r"E:\vt\bench-junc\target\release\victory.exe", 1024, true),
            r"E:\vt\bench-junc\target\release\victory.exe nv-profile --mb 1024 --allow-existing-profile"
        );
        assert_eq!(
            nv_heap_command_for_mb(r"C:\My Games\victory-run\target\release\victory.exe", 2048, true),
            r"& 'C:\My Games\victory-run\target\release\victory.exe' nv-profile --mb 2048 --allow-existing-profile"
        );
    }

    #[test]
    fn heap_fix_without_a_path_still_gives_a_command() {
        let fix = nv_heap_fix(None, &HeapTarget::Ours);
        assert_eq!(fix.len(), 1, "{fix:?}");
        assert!(
            fix[0].ends_with("victory.exe nv-profile --mb 2048 (or double-click Fix-NVIDIA-ShaderHeap.cmd)"),
            "{fix:?}"
        );
    }

    #[test]
    fn heap_fix_names_this_victory_exe_in_full() {
        let exe = std::path::Path::new(r"C:\Games\My Xiaohu\bin\victory.exe");
        let fix = nv_heap_fix(Some(exe), &HeapTarget::Ours);
        assert_eq!(fix.len(), 1, "{fix:?}");
        assert!(
            fix[0].contains(
                r"& 'C:\Games\My Xiaohu\bin\victory.exe' nv-profile --mb 2048 (or double-click Fix-NVIDIA-ShaderHeap.cmd)"
            ),
            "{fix:?}"
        );
    }

    #[test]
    fn heap_fix_for_prefers_pre_alias_path() {
        let own = std::path::Path::new(r"D:\Games\Xiaohu\bin\victory.exe");
        let fix = super::heap_fix_for(Some(own), &HeapTarget::Ours);
        assert_eq!(fix.len(), 1, "{fix:?}");
        assert!(
            fix[0].ends_with(
                r"D:\Games\Xiaohu\bin\victory.exe nv-profile --mb 2048 (or double-click Fix-NVIDIA-ShaderHeap.cmd)"
            ),
            "{fix:?}"
        );
    }

    /// An executable the driver lists in another program's profile: the plain
    /// command is refused there (`nvprofile::install_with`), so the advisor
    /// names the profile and gives the opt-in as a separate choice instead of
    /// only the refused command.
    #[test]
    fn heap_fix_in_an_existing_profile_names_it_and_gives_both_choices() {
        let own = std::path::Path::new(r"E:\vt\bench-junc\target\release\victory.exe");
        let target = HeapTarget::Existing("The Culling".to_owned());
        let fix = nv_heap_fix(Some(own), &target);
        assert_eq!(fix.len(), 3, "{fix:?}");
        assert!(fix[0].contains("\"The Culling\""), "{fix:?}");
        assert!(
            fix[1].contains(r"E:\vt\bench-junc\target\release\victory.exe nv-profile --mb 2048"),
            "the plain command, after a reassignment: {fix:?}"
        );
        assert!(fix[1].contains("NVIDIA Profile Inspector"), "{fix:?}");
        assert!(fix[2].contains("\"The Culling\""), "{fix:?}");
        assert!(
            fix[2].contains(r"E:\vt\bench-junc\target\release\victory.exe nv-profile --mb 2048 --allow-existing-profile"),
            "the opt-in, said as one: {fix:?}"
        );
        assert!(fix[2].contains("Fix-NVIDIA-ShaderHeap.cmd -AllowExistingProfile"), "{fix:?}");
        assert_eq!(
            fix.iter().filter(|line| line.contains("--allow-existing-profile")).count(),
            1,
            "only the explicit choice opts in: {fix:?}"
        );
    }

    /// Our own profile (control): one plain command, no opt-in.
    #[test]
    fn heap_fix_in_our_own_profile_never_opts_in() {
        let own = std::path::Path::new(r"D:\Games\Xiaohu\bin\victory.exe");
        let fix = nv_heap_fix(Some(own), &HeapTarget::Ours);
        assert_eq!(fix.len(), 1, "{fix:?}");
        assert!(!fix[0].contains("--allow-existing-profile"), "{fix:?}");
    }

    /// A full-path match `nv-profile` cannot write gets no command at all.
    #[test]
    fn heap_fix_for_a_profile_matched_by_path_gives_no_command() {
        let own = std::path::Path::new(r"E:\vt\bench-junc\target\release\victory.exe");
        assert!(nv_heap_fix(Some(own), &HeapTarget::ByPath).is_empty());
    }

    #[test]
    fn nvidia_shader_heap_line_says_the_size_and_nothing_without_an_nvidia_driver() {
        assert_eq!(nvidia_shader_heap_line(None), None);
        assert_eq!(
            nvidia_shader_heap_line(Some(None)).as_deref(),
            Some("shader heap: 512 MiB, the driver's default")
        );
        assert_eq!(
            nvidia_shader_heap_line(Some(Some(2048))).as_deref(),
            Some("shader heap: 2048 MiB, from the driver profile")
        );
    }

    #[test]
    fn handles_truncated_and_malformed_tables_without_panicking() {
        assert_eq!(parse_smbios_ram_below_rated(&[]), None);
        assert_eq!(parse_smbios_ram_below_rated(&[17, 2, 0, 0]), None);
        assert_eq!(parse_smbios_ram_below_rated(&[17, 0x28, 0, 0, 0, 0]), None);
        // Valid Type 17 header without double-NUL terminator terminates cleanly.
        let mut unterminated = type17(16384, 3200, 2133, &[]);
        unterminated.pop();
        assert_eq!(parse_smbios_ram_below_rated(&unterminated), Some((2133, 3200)));
    }

    #[test]
    fn card6_profile_parser_defaults_off_and_accepts_opt_in_words() {
        assert!(!parse_card6_profile_value(None));
        assert!(!parse_card6_profile_value(Some("")));
        assert!(!parse_card6_profile_value(Some("0")));
        assert!(!parse_card6_profile_value(Some("off")));
        assert!(!parse_card6_profile_value(Some("false")));
        assert!(parse_card6_profile_value(Some("1")));
        assert!(parse_card6_profile_value(Some(" on ")));
        assert!(parse_card6_profile_value(Some("TRUE")));
        assert!(parse_card6_profile_value(Some("yes")));

        let mut env = std::collections::BTreeMap::new();
        assert!(!card6_profile_from_map(&env));
        env.insert("VICTORY_CARD6_PROFILE".to_owned(), "1".to_owned());
        assert!(card6_profile_from_map(&env));
        env.insert("XIAOHU_CARD6_PROFILE".to_owned(), "0".to_owned());
        assert!(!card6_profile_from_map(&env));
    }

    #[test]
    fn recommended_nv_heap_mb_scales_for_6gb_and_keeps_2048_for_8gb_plus() {
        assert_eq!(recommended_nv_heap_mb(Some(6_144)), 1024);
        assert_eq!(recommended_nv_heap_mb(Some(6_999)), 1024);
        assert_eq!(recommended_nv_heap_mb(Some(7_000)), 2048);
        assert_eq!(recommended_nv_heap_mb(Some(8_192)), 2048);
        assert_eq!(recommended_nv_heap_mb(Some(12_288)), 2048);
        assert_eq!(recommended_nv_heap_mb(Some(0)), 2048);
        assert_eq!(recommended_nv_heap_mb(None), 2048);

        let own = std::path::Path::new(r"D:\Games\Xiaohu\bin\victory.exe");
        let cmd6 = heap_fix_for_vram(Some(own), &HeapTarget::Ours, Some(6_144)).join("\n");
        assert!(cmd6.contains("--mb 1024"), "{cmd6}");
        assert!(cmd6.contains("Fix-NVIDIA-ShaderHeap.cmd -MB 1024"), "{cmd6}");
        let cmd8 = heap_fix_for_vram(Some(own), &HeapTarget::Ours, Some(8_192)).join("\n");
        assert!(cmd8.contains("--mb 2048"), "{cmd8}");

        let existing = HeapTarget::Existing("The Culling".to_owned());
        let cmd6_ex = heap_fix_for_vram(Some(own), &existing, Some(6_144)).join("\n");
        assert!(cmd6_ex.contains("--mb 1024 --allow-existing-profile"), "{cmd6_ex}");
        assert!(cmd6_ex.contains("Fix-NVIDIA-ShaderHeap.cmd -MB 1024 -AllowExistingProfile"), "{cmd6_ex}");
    }

    #[test]
    fn vram_tier_advice_covers_6gb_and_8gb_and_leaves_10gb_plus_silent() {
        let a6_off = vram_tier_advice(Some(6_144), false).expect("6 GB advice");
        assert!(a6_off.contains("tracing off first"), "{a6_off}");
        assert!(a6_off.contains("about 5160 MB"), "{a6_off}");
        assert!(a6_off.contains("frame generation off"), "{a6_off}");
        assert!(a6_off.contains("XIAOHU_TEXTURE_DETAIL=1"), "{a6_off}");
        assert!(a6_off.contains("2500 MB"), "{a6_off}");
        assert!(a6_off.contains("1024 MiB"), "{a6_off}");
        assert!(a6_off.contains("XIAOHU_CARD6_PROFILE=1"), "{a6_off}");

        let a6_on = vram_tier_advice(Some(6_144), true).expect("6 GB active advice");
        assert!(a6_on.contains("opt-in 6 GB card profile active"), "{a6_on}");

        let a4 = vram_tier_advice(Some(4_096), false).expect("4 GB advice");
        assert!(a4.contains("too little for this game"), "{a4}");
        assert!(a4.contains("about 3440 MB"), "{a4}");
        assert!(a4.contains("2500 MB"), "{a4}");

        // Integrated graphics: nothing is said of what Windows leaves a card.
        for mb in [128, 512, 2_048] {
            let own = vram_tier_advice(Some(mb), false).expect("integrated advice");
            assert!(own.contains("integrated graphics") && !own.contains("Windows leaves"), "{own}");
        }

        let a8 = vram_tier_advice(Some(8_151), false).expect("8 GB advice");
        assert!(a8.contains("8 GB VRAM"), "{a8}");
        assert!(a8.contains("ray tracing off first"), "{a8}");
        assert!(a8.contains("2x max"), "{a8}");
        assert!(a8.contains("XIAOHU_TEXTURE_DETAIL=1"), "{a8}");
        assert!(a8.contains("2500 MB"), "{a8}");

        assert_eq!(vram_tier_advice(Some(10_240), false), None);
        assert_eq!(vram_tier_advice(Some(12_010), false), None);
        assert_eq!(vram_tier_advice(Some(0), false), None);
        assert_eq!(vram_tier_advice(None, false), None);
    }

    #[test]
    fn no_advisor_switch_words_silence_the_advisor() {
        use std::ffi::OsStr;
        for word in ["1", "on", "ON", "true", "True", "yes", " YES ", "\"yes\""] {
            assert!(
                silenced_for(Some(OsStr::new(word)), None),
                "{word:?} should silence the advisor"
            );
        }
        for word in ["0", "off", "OFF", "false", "no", "", "\"0\""] {
            assert!(
                !silenced_for(Some(OsStr::new(word)), None),
                "{word:?} should not silence the advisor"
            );
        }
        assert!(
            !silenced_for(None, None),
            "unset should not silence the advisor"
        );
        // XIAOHU_NO_ADVISOR wins over VICTORY_NO_ADVISOR; unset or blank falls back.
        assert!(!silenced_for(Some(OsStr::new("0")), Some(OsStr::new("1"))));
        assert!(!silenced_for(Some(OsStr::new("off")), Some(OsStr::new("on"))));
        assert!(silenced_for(None, Some(OsStr::new("yes"))));
        assert!(silenced_for(Some(OsStr::new("")), Some(OsStr::new("on"))));
    }

    /// The device-removal report keeps whose profile the heap is in, so it
    /// offers the plain command only for xiaohu's own.
    #[test]
    fn the_removal_report_keeps_the_heap_target() {
        use xiaohu_gpu::nvheap::Target;
        let exe = std::path::Path::new(r"D:\Games\Xiaohu\bin\xiaohu.exe");
        assert_eq!(
            removal_target(&HeapTarget::Ours, Some(exe)),
            Target::Ours(Some(r"D:\Games\Xiaohu\bin\xiaohu.exe".to_owned()))
        );
        assert_eq!(removal_target(&HeapTarget::Ours, None), Target::Ours(None));
        assert_eq!(
            removal_target(&HeapTarget::Existing("Some Other Game".to_owned()), Some(exe)),
            Target::Existing("Some Other Game".to_owned())
        );
        assert_eq!(removal_target(&HeapTarget::ByPath, Some(exe)), Target::ByPath);
    }

    #[test]
    fn page_file_commit_and_disk_advice_cases() {
        use xiaohu_core::commit::{PageFile, SystemCommit};
        const MIB: u64 = 1 << 20;
        const GIB: u64 = 1 << 30;
        let commit = |used_mib, limit_mib| SystemCommit {
            used: used_mib * MIB,
            limit: limit_mib * MIB,
        };
        let file = |drive, size, most| PageFile {
            drive: Some(drive),
            size,
            most,
        };
        let advice = |c, f: Option<&[PageFile]>, sys, free: &[(u8, u64)]| {
            page_file_advice(c, f, sys, |d| free.iter().find(|x| x.0 == d).map(|x| x.1))
        };

        // Full C: and tight limit -> both low_disk and tight + disk_fix.
        let files = [file(b'C', 16 * GIB, 48 * GIB)];
        let got = advice(Some(commit(9_200, 31_656)), Some(&files), Some(b'C'), &[(b'C', 0)]);
        assert_eq!(got.low_disk, Some(LowDisk { drive: b'C', free_mib: 0 }));
        assert_eq!(
            got.tight,
            Some(CommitTight {
                used_mib: 9_200,
                limit_mib: 31_656,
                free_mib: 22_456,
                short_gib: 3
            })
        );
        assert_eq!(got.disk_fix, Some(b'C'));

        // System-managed page file with plenty of disk -> quiet.
        let files = [file(b'C', 4 * GIB, 32 * GIB)];
        assert_eq!(
            advice(Some(commit(6 << 10, 20 << 10)), Some(&files), Some(b'C'), &[(b'C', 100 * GIB)]),
            PageFileAdvice::default()
        );

        // Small fixed page file -> tight with no disk_fix.
        let files = [file(b'C', 8 * GIB, 8 * GIB)];
        let got = advice(Some(commit(8 << 10, 24 << 10)), Some(&files), Some(b'C'), &[(b'C', 100 * GIB)]);
        assert_eq!(got.low_disk, None);
        assert_eq!(got.disk_fix, None);
        assert_eq!(got.tight.map(|t| (t.free_mib, t.short_gib)), Some((16 << 10, 8)));

        // Disk-capped growth above 2 GiB reserve -> no low_disk, tight with disk_fix.
        let files = [file(b'C', 4 * GIB, 32 * GIB)];
        let got = advice(Some(commit(8 << 10, 20 << 10)), Some(&files), Some(b'C'), &[(b'C', 4 * GIB)]);
        assert_eq!(got.low_disk, None);
        assert_eq!(got.disk_fix, Some(b'C'));
        assert_eq!(got.tight.map(|t| (t.free_mib, t.short_gib)), Some((14 << 10, 10)));

        // Boundaries & reserve constants.
        assert_eq!(page_file_commit_warning(commit(0, 24 << 10), 0), None);
        assert_eq!(
            page_file_commit_warning(commit(1, 24 << 10), 0).map(|t| (t.free_mib, t.short_gib)),
            Some(((24 << 10) - 1, 1))
        );
        assert_eq!(page_file_commit_warning(commit(1, 24 << 10), MIB), None);
        assert_eq!(DISK_RESERVE_MIB, 2 << 10);
        assert_eq!(RUN_COMMIT_MIB >> 10, 24);
    }
}
