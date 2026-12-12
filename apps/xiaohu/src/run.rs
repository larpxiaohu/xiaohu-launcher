use std::path::Path;

use anyhow::{Context, Result};

use crate::{Console, HardwareSummary, Unimplemented};

/// Start banner printed when launching a title.
pub(crate) fn start_banner() -> String {
    format!(
        "{}    Xbox Series native runtime for Windows",
        xiaohu_core::version::brand()
    )
}

pub fn run(
    exe: &Path,
    unimplemented: Unimplemented,
    strict: bool,
    execute: bool,
    console: Console,
    stream_budget: Option<u64>,
    card_budget: Option<u64>,
    hardware: Option<&HardwareSummary>,
    log_path: Option<&Path>,
    title_args: &[String],
) -> Result<()> {
    use std::sync::Arc;
    use xiaohu_hle::{HleResolver, HostPolicy};
    use xiaohu_loader::{BindReport, UnimplementedPolicy, WithTitleDlls};

    // A title that relaunched itself: the old process must be gone first.
    xiaohu_hle::modules::lifecycle::wait_for_previous();
    crate::outln!("{}", start_banner());
    if let Some(log) = log_path {
        crate::outln!("log            {}", log.display());
    }
    if let Some(hw) = hardware {
        hw.print_lines();
    }
    // Set console model and explicit card-memory budget BEFORE anything can
    // initialize the D3D12 host (such as `shader_replace::open` /
    // `spawn_auto_stamp_after_warmup` -> `probe_view_limit` -> `host()`),
    // so `cardmem::init_card12_profile` decides against the real console mode
    // and `--card-budget`.
    xiaohu_hle::console::set(match console {
        Console::SeriesX => xiaohu_hle::console::Console::SeriesX,
        Console::SeriesS => xiaohu_hle::console::Console::SeriesS,
    });
    crate::outln!("console        {}", xiaohu_hle::console::current().name());
    xiaohu_hle::cardmem::ask(card_budget.map(|mb| mb << 20));
    let cfg = xiaohu_core::Config::load()?;
    let mut original = std::fs::read(exe).with_context(|| format!("reading {}", exe.display()))?;
    let reuse_image = std::env::var("XIAOHU_REUSE_TITLE_IMAGE")
        .is_ok_and(|value| crate::launch_gate::is_truthy(&value));
    let prepared = if reuse_image {
        xiaohu_loader::prepare::prepare_owned(std::mem::take(&mut original))?
    } else {
        xiaohu_loader::prepare(&original)?
    };
    let original_hash = prepared.original_hash.clone();
    let hash = prepared.original_hash.to_hex();
    let build = xiaohu_game::identify(&hash);
    match build {
        Some(build) => crate::outln!("build          {} ({hash})", build.label),
        None => crate::outln!("build          unknown ({hash})"),
    }

    let title_dir = exe.parent().unwrap_or(Path::new("."));
    // A missing manifest leaves id 0 and no storage quota.
    let manifest =
        std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();
    let title = xiaohu_hle::runtime::Title::from_manifest(&manifest);
    let settings = std::env::var_os("XIAOHU_SETTINGS_INI")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| cfg.data_dir.join(format!("{:08X}", title.id)).join("settings.ini"));
    // Decide hardware ray tracing ONCE before shader cache keying, replacement
    // loading, warmup key stamping, settings menu load, or BVH hooks.
    // Respect an explicit `VICTORY_HW_RT=` / `XIAOHU_HW_RT=` reset in
    // `victory-settings.txt` over a stale `ray_tracing = on|off` in `settings.ini`,
    // matching `xiaohu_hle::settings::resolve_ray_tracing_menu_idx`.
    let rt_cleared_in_file =
        xiaohu_core::config::settings_file_cleared_any(&["VICTORY_HW_RT", "XIAOHU_HW_RT"]);
    let ini_ray_tracing = if rt_cleared_in_file {
        None
    } else {
        xiaohu_hle::settings::layer_value(&settings, "ray_tracing")
    };
    let rt_decision = xiaohu_hle::hwrt_policy::init(ini_ray_tracing.as_deref());
    crate::outln!(
        "ray tracing    {} ({})",
        if rt_decision.enabled { "on" } else { "off" },
        rt_decision.reason_short()
    );
    let keep = xiaohu_hle::settings::layer_value(&settings, "keep_graphics_pipelines");
    let keep_env = std::env::var_os("XIAOHU_KEEP_GRAPHICS_PIPELINES")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("VICTORY_KEEP_GRAPHICS_PIPELINES"));
    xiaohu_hle::modules::d3d12x::configure_graphics_pipeline_residency(keep_graphics_pipelines(
        keep_env.as_deref(),
        keep.as_deref(),
    ));
    let threads = xiaohu_hle::settings::layer_value(&settings, "preload_threads");
    xiaohu_hle::modules::d3d12x::configure_preload_threads(preload_threads_setting(threads.as_deref()));
    let images = cfg.cache_subdir("images")?;
    let pipelines = pipelines_dir(&cfg, &settings)?;
    let pipelines_for_report = pipelines.clone();
    xiaohu_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?, pipelines);
    // Our replacement shaders, before warmup key stamping or the title starts.
    xiaohu_hle::modules::d3d12x::shader_replace::open().map_err(anyhow::Error::msg)?;
    if execute {
        if xiaohu_core::switch::prewarm_opt_in("XIAOHU_PREWARM_PIPELINE_KEYS") {
            xiaohu_gpu::pipeline::prewarm_pipeline_keys();
        }
        if xiaohu_core::switch::prewarm_opt_in("XIAOHU_PREWARM_DSTORAGE") {
            xiaohu_hle::modules::dstorage::prewarm();
        }
        if xiaohu_gpu::prewarm_xma_codebooks() {
            xiaohu_hle::modules::audio::prewarm_codebooks();
        }
        crate::preload::spawn_auto_stamp_after_warmup(cfg.cache_dir.clone());
    }
    // DirectStorage's decoded results, beside the translations.
    xiaohu_hle::modules::dstorage::use_cache(cfg.cache_subdir("dstorage")?);
    // Keep an owner in this scope until the watchdog guard has joined its worker.
    let image = Arc::new(xiaohu_loader::load(&prepared, &images)?);
    // The title's watchdog is fed while a draw or dispatch waits for its
    // pipeline (`xiaohu_gpu::pipeline`, "wait for every pipeline").
    if let Some(heartbeat) = xiaohu_loader::watchdog_heartbeat(image.base(), &original_hash) {
        xiaohu_hle::modules::d3d12x::feed_watchdog_at(heartbeat);
    }
    // The program is mapped from the copy `load` wrote: the file's bytes
    // and their patched copy are not read again, and were held for the
    // whole run (two blocks of 114.7 MB each for the title, in
    // physical memory: one run's memory map).
    drop(prepared);
    drop(original);
    xiaohu_hle::runtime::set_main_image(image.base());
    xiaohu_hle::runtime::set_image_path(image.base(), exe);
    xiaohu_hle::modules::kernel::set_title_args(exe, title_args);
    crate::outln!(
        "mapped at      {:#x} (preferred {:#x})",
        image.base(),
        image.info().image_base
    );
    let resolver = HleResolver::new(if strict {
        HostPolicy::none()
    } else {
        HostPolicy::default()
    });
    let wanted = |dll: &str| title_dll(&resolver.host, dll);
    let title_id = format!("{:08X}", title.id);
    let storage = cfg.data_subdir(&format!("{title_id}/storage"))?;
    crate::outln!(
        "title          {title_id}, storage {} ({} MB)",
        storage.display(),
        title.storage_bytes >> 20
    );
    // The console's fixed drives: the package as `G:`, temporary files `T:`.
    xiaohu_hle::modules::files::mount_at('G', title_dir);
    let temp = cfg.data_subdir(&format!("{title_id}/temp"))?;
    xiaohu_hle::modules::files::mount_at('T', &temp);
    xiaohu_hle::runtime::set_title(xiaohu_hle::runtime::Title { storage, ..title });
    if execute {
        match xiaohu_hle::settings::save_share::apply_pending_import(&cfg.data_dir, &title_id) {
            Ok(Some(msg)) => {
                tracing::info!(title_id = %title_id, "{msg}");
                crate::outln!("save_share     {msg}");
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(title_id = %title_id, error = %err, "pending save import failed");
                crate::outln!("save_share     WARNING: pending save import failed: {err}");
            }
        }
    }
    let dlls = xiaohu_loader::load_title_dlls(image.info(), title_dir, &images, &wanted)?;
    for (name, dll) in &dlls {
        crate::outln!("title dll      {name} at {:#x}", dll.base());
        xiaohu_hle::runtime::set_image_path(dll.base(), &title_dir.join(name));
    }

    let policy = match unimplemented {
        Unimplemented::Trap => UnimplementedPolicy::Trap,
        Unimplemented::Zero => UnimplementedPolicy::ReturnZero,
    };
    let with_dlls = WithTitleDlls {
        inner: &resolver,
        dlls: &dlls,
    };
    // The title's Bink exports go through the movie skipper when
    // XIAOHU_SKIP_BINK / XIAOHU_SKIP_INTRO ask for it (bound as before otherwise).
    let with_dlls = xiaohu_hle::modules::bink::SkipMovies { inner: &with_dlls };
    let show = |name: &str, report: BindReport| {
        crate::outln!(
            "bound          {name}: {} hle, {} host, {} title, {} missing",
            report.hle,
            report.host,
            report.title,
            report.missing.len()
        );
        for m in &report.missing {
            crate::outln!("  missing      {}!{}", m.dll, m.symbol);
        }
    };
    for (name, dll) in &dlls {
        show(name, dll.bind_imports(&with_dlls, policy)?);
    }
    let exe_name = exe.file_name().unwrap_or_default().to_string_lossy();
    show(&exe_name, image.bind_imports(&with_dlls, policy)?);
    if !execute {
        crate::outln!("not executing (pass --execute to start the title)");
        return Ok(());
    }
    // Native PlayStation button prompts (Cross / Circle / Square / Triangle / L1-R2 / Touchpad)
    // and PC Keyboard key-cap prompts:
    //   XIAOHU_PROMPTS=auto (default), chosen once at start:
    //     M&K enabled (VICTORY_MNK=1|foxhound|mapper / XIAOHU_CONTROLS=mnk) -> keyboard key caps
    //     a DualSense/DS4 pad is connected                                  -> PlayStation prompts
    //     controller mode (default) or an XInput pad                        -> stock Xbox prompts
    //   XIAOHU_PROMPTS=playstation|ps|dualsense: force PlayStation prompts
    //   XIAOHU_PROMPTS=keys|keycaps|keyboard|kb: force PC keyboard key-cap prompts
    //   XIAOHU_PROMPTS=xbox: keep stock Xbox prompts
    {
        let prompts_env = std::env::var_os("VICTORY_PROMPTS")
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .or_else(|| std::env::var_os("XIAOHU_PROMPTS"));
        let style = match prompts_asked(prompts_env.as_deref()) {
            PromptsAsked::Auto => auto_prompt_style(),
            PromptsAsked::Xbox => None,
            PromptsAsked::Forced(style) => Some(style),
        };
        xiaohu_game::prompts::set_chosen_style(style);
        if let Some(style) = style {
            let label = match style {
                xiaohu_game::prompts::Style::PlayStation => "PlayStation symbols",
                xiaohu_game::prompts::Style::KeyCaps => "Keyboard key caps",
            };
            
            if style == xiaohu_game::prompts::Style::KeyCaps
                && xiaohu_hle::modules::gameinput::mouse::mnk_enabled()
            {
                use xiaohu_hle::modules::gameinput::mouse;
                xiaohu_game::prompts::use_bound_keys(mouse::binding_revision, mouse::prompt_keys);
            }
            
            // The outcome also goes to the log file, so a player's report shows why
            // the title kept its own Xbox icons (an unknown game build said nothing before).
            if let Some(b) = build {
                match unsafe { xiaohu_game::prompts::hook::install(&image, b.key_prompts, style) } {
                    Ok(()) => {
                        crate::outln!("prompts        {label}: hook placed");
                        tracing::info!(style = label, build = b.label, "prompts: icon hook placed");
                    }
                    Err(refused) => {
                        crate::outln!("prompts        {label}: {refused}");
                        tracing::warn!(style = label, build = b.label, reason = %refused, "prompts: icon hook refused; the title keeps its Xbox icons");
                    }
                }
            } else {
                crate::outln!("prompts        {label}: unknown game build, the title keeps its Xbox icons");
                tracing::warn!(style = label, "prompts: unknown game build, no icon hook; the title keeps its Xbox icons");
            }
        }
        xiaohu_hle::modules::gameinput::install_dualsense_triggers();
    }
    if build.is_some_and(|build| build.blake3 == xiaohu_game::KNOWN_BUILDS[0].blake3)
        && pause_settings_wanted()
    {
        // The one script-event hook, before any module registers a receiver.
        // SAFETY: the recognized title image is mapped and has not started yet.
        let events = unsafe { xiaohu_hle::scriptevents::install(&image) };
        if let Err(why) = install_pause_after_dispatcher(events, || {
            // SAFETY: the recognized title image is mapped and has not started yet.
            unsafe { xiaohu_hle::settings::pause::install(&image) }
        }) {
            tracing::warn!(why, "pause menu: installation skipped");
        }
    }
    // Release any active DualSense adaptive triggers if `run` returns normally or unwinds.
    struct PadReleaseGuard;
    impl Drop for PadReleaseGuard {
        fn drop(&mut self) {
            xiaohu_hle::modules::gameinput::stop_rumble();
        }
    }
    let _pad_release = PadReleaseGuard;
    // Which processors title threads run on, before anything starts one.
    xiaohu_hle::modules::placement::start();
    // The settings file before the hooks that read it.
    xiaohu_hle::settings::load(xiaohu_hle::runtime::title().settings_file());
    xiaohu_gpu::frame::prewarm_present();
    crate::outln!(
        "vsync          {}",
        xiaohu_gpu::dxgi::vsync_status_line(xiaohu_gpu::dxgi::vsync_requested())
    );
    if let Some(res) = xiaohu_hle::settings::requested_resolution() {
        let series_s = matches!(console, Console::SeriesS);
        if uses_native_ultrawide(res) {
            // SAFETY: the mapped image is live and no title thread has started.
            unsafe { crate::hooks::ultrawide_output(&hash, image.base(), series_s, res)? };
            let _ = xiaohu_core::NATIVE_OUTPUT.set(res);
            crate::outln!("resolution     native SDR display mode {}x{}", res.0, res.1);
        } else {
            crate::hooks::ui_pool_for_resolution(&hash, image.base(), series_s, res);
        }
    } else if matches!(console, Console::SeriesS) && series_s_output_cap() {
        // Opt-in: without it the display takes the size of the title's largest
        // plane (its 4K interface) as before, so the interface stays sharp.
        xiaohu_hle::modules::d3d12x::set_default_present_cap(1920, 1080);
        crate::outln!("resolution     small-console display capped at 1920x1080 (XIAOHU_SERIES_S_OUTPUT_CAP=1)");
    }
    xiaohu_loader::report_crashes();
    xiaohu_loader::log_crashes_to(temp.with_file_name("crashes.log"));
    {
        static PANIC_PAD_RELEASE: std::sync::Once = std::sync::Once::new();
        PANIC_PAD_RELEASE.call_once(|| {
            let prev = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                xiaohu_hle::modules::gameinput::stop_rumble();
                prev(info);
            }));
        });
    }
    xiaohu_hle::modules::kernel::report_host_aborts();
    xiaohu_hle::runtime::use_console_timers();
    // Every thread's stack when the title stops for good (the stall observer).
    xiaohu_hle::modules::d3d12x::stacks_at_stall(xiaohu_loader::dump_stacks);
    #[cfg(feature = "diagnostics")]
    diagnostics();
    // The stack sampler also in release builds (profiling the shipped program): does nothing unless
    // XIAOHU_STACKS / VICTORY_STACKS lists times.
    #[cfg(not(feature = "diagnostics"))]
    xiaohu_loader::dump_stacks_on_schedule();
    // Before any hook: it aims the title's instructions at moved arrays, and a detour's copy of some would not follow.
    crate::subrender::recording_threads(&hash, image.base());
    bvh_builder(&image, &hash)?;
    let _mainwake = crate::hooks::mainwake(&hash, image.base());
    crate::hooks::constant_uploads(&hash, image.base());
    #[cfg(windows)]
    crate::p1_ops::install(&hash, image.base());
    crate::hooks::fence_wait(&hash, image.base());
    crate::hooks::capacities(&hash, image.base());
    crate::hooks::range_allocator(&hash, image.base());
    crate::pieces::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    crate::hooks::stream_pager(&hash, image.base(), stream_budget.map(|mb| mb << 20)).map_err(anyhow::Error::msg)?;
    crate::mips::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    crate::hooks::streamed_final(&hash, image.base());
    crate::hooks::render_phases(&hash, image.base());
    crate::lighting_after_prepass::install(&hash, image.base());
    crate::hooks::render_phases_create(&hash, image.base());
    xiaohu_gpu::pipeline::start_listed_early();
    let _tick_ready = crate::hooks::reflex(&hash, image.base());
    crate::hooks::global_tables(&hash, image.base());
    crate::hooks::descriptor_tables(&hash, image.base());
    crate::hooks::wcheap_final(&hash, image.base());
    dlss(&hash, &image)?;
    crate::hooks::view_pool_free(&hash, image.base());
    crate::hooks::stream_band_choice(&hash, image.base());
    crate::hooks::settings(&hash, image.base());
    crate::hooks::lod_scale(&hash, image.base());
    crate::hooks::first_person(&hash, image.base());
    // The vignette switch (F10), before the title runs.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { xiaohu_hle::screenfx::install(&hash, image.base()) };
    // The gameplay camera's field of view (F10), before the title runs.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { xiaohu_hle::fov::install(&hash, image.base()) };
    crate::hooks::rain_height_range(&hash, image.base());
    let weather_status = crate::hooks::weather(&hash, image.base(), image.info().size_of_image as usize);
    #[cfg(windows)]
    let _mod_image = crate::mod_api::attach(&hash, image.base(), image.info().size_of_image as usize, _tick_ready);
    // Game time against wall time (`XIAOHU_GAME_CLOCK_LOG` opt-in, `XIAOHU_REAL_GAME_TIME` default on).
    // SAFETY: the mapped title image.
    unsafe { xiaohu_hle::gameclock::install(&hash, image.base(), image.info().size_of_image as usize) };
    crate::hooks::audio_lock_fix(&hash, image.base());
    crate::hooks::spatial_audio_init(&hash, image.base());
    // The mouse on the world map (build 1.0.2.1 only), before the title runs.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { xiaohu_hle::mapmouse::install(image.base()) };
    crate::copyback::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    #[cfg(feature = "diagnostics")]
    crate::hooks::mip_counts(&hash, image.base());
    #[cfg(feature = "diagnostics")]
    crate::hooks::speech(&hash, image.base());
    crate::hooks::video_planes(&hash, image.base());
    crate::heap_events::heap_events(&hash, image.base());
    // Direct 1:1 mouse camera (default ON when M&K is enabled; opt-out XIAOHU_MOUSE_CAMERA=stick).
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { xiaohu_hle::mousehook::install(&hash, image.base()) };
    // Vehicle keyboard driving, auto-center camera hook, and weapon-state helper (M&K only, build 1.0.2.1).
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { xiaohu_hle::vehicle::install(&hash, image.base()) };
    if xiaohu_hle::modules::gameinput::dualsense_triggers_or_trace_enabled() {
        // SAFETY: read-only telemetry base for build 1.0.2.1 (no hooks).
        unsafe { xiaohu_hle::vehicle::enable_telemetry(&hash, image.base()) };
    }
    let late = LateDlls {
        host: resolver.host.clone(),
        title_dir: title_dir.to_owned(),
        cache_dir: images,
        policy,
        mapped: std::sync::Mutex::new(dlls.clone()),
        lock: LoaderLock::default(),
    };
    xiaohu_hle::runtime::set_title_dll_loader(Box::new(move |file| {
        late.load(file, show).map_err(|e| format!("{e:#}"))
    }));
    // Emit the start-time `in effect:` summary block once every setting and hook is final.
    crate::in_effect::log_startup(
        console,
        stream_budget,
        card_budget,
        hardware,
        &pipelines_for_report,
        build.map_or("unknown", |b| b.label),
        &hash,
        &title_id,
        weather_status,
    );
    // Start only after setup succeeds, immediately before title code can run.
    // The guard joins its worker before the mapped image is released.
    let _achievements = xiaohu_hle::achievements::start();
    let _title_watchdog = quiet_title_watchdog(image.base(), &original_hash);
    // SAFETY: imports are bound; from here on we run title code.
    let main =
        unsafe { image.clone().spawn_main(dlls, || {
            xiaohu_gpu::mainwake::mark_main();
            xiaohu_hle::modules::placement::title_thread();
        })? };
    xiaohu_hle::playtime::track(&main, settings.with_file_name("playtime.txt"));
    let code = main
        .join()
        .map_err(|_| anyhow::anyhow!("title main thread panicked"))??;
    drop(_title_watchdog);
    crate::outln!("title exited with {code}");
    xiaohu_core::logging::flush();
    Ok(())
}

fn uses_native_ultrawide(size: (u32, u32)) -> bool {
    matches!(size, (3440, 1440) | (3840, 1200) | (5120, 1440))
}

#[cfg(test)]
#[test]
fn native_ultrawide_modes_are_explicit_startup_choices() {
    use xiaohu_game::settings::{SETTINGS, When, size_of};

    let setting = SETTINGS.iter().find(|s| s.env == Some("XIAOHU_RESOLUTION")).unwrap();
    assert!(matches!(setting.when, When::Start(_)));
    for (label, size) in [
        ("3840x1200", (3840, 1200)),
        ("3440x1440", (3440, 1440)),
        ("5120x1440", (5120, 1440)),
    ] {
        let choice = setting.choices.iter().find(|c| c.text == label);
        assert_eq!(choice.map(|c| size_of(c.value)), Some(size), "{label}");
        assert!(uses_native_ultrawide(size), "{label}");
    }
    assert!(!uses_native_ultrawide((3840, 2160)));
    assert!(!uses_native_ultrawide((2560, 800)));
    assert!(setting.choices.iter().all(|c| c.text != "2560x800"));
}

/// The folder compiled pipelines are kept in: `XIAOHU_PIPELINE_CACHE_DIR`,
/// else `pipeline_cache_dir` of the title's settings file (read here, before
/// the title starts), else the cache's `pipelines`. A folder asked for that
/// is inside the source tree or cannot be made is said once, and the
/// cache's is used.
fn pipelines_dir(cfg: &xiaohu_core::Config, settings: &Path) -> Result<std::path::PathBuf> {
    use xiaohu_core::config::{PipelinesFrom, cache_dir_at, pipelines_override};
    let setting = xiaohu_hle::settings::layer_value(settings, "pipeline_cache_dir");
    let env = std::env::var_os("XIAOHU_PIPELINE_CACHE_DIR")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("VICTORY_PIPELINE_CACHE_DIR"));
    if let Some((dir, from)) = pipelines_override(env.as_deref(), setting.as_deref()) {
        let by = match from {
            PipelinesFrom::Env => "XIAOHU_PIPELINE_CACHE_DIR".to_owned(),
            PipelinesFrom::Settings => format!("pipeline_cache_dir in {}", settings.display()),
        };
        match cache_dir_at(&dir) {
            Ok(dir) => {
                let fixed = from == PipelinesFrom::Env && pipelines_override(None, setting.as_deref()).is_some();
                crate::outln!(
                    "pipelines      kept in {} (from {by}){}",
                    dir.display(),
                    if fixed { "; fixed by the environment: pipeline_cache_dir (XIAOHU_PIPELINE_CACHE_DIR)" } else { "" }
                );
                return Ok(dir);
            }
            Err(e) => tracing::warn!(
                "pipeline cache: {} (from {by}) cannot be used ({e:#}); the cache's pipelines folder is used",
                dir.display()
            ),
        }
    }
    cfg.cache_subdir("pipelines")
}

/// Whether warmed graphics pipelines stay resident: `XIAOHU_KEEP_GRAPHICS_PIPELINES`
/// when set, else `keep_graphics_pipelines` in settings.ini. The variable is read
/// trimmed, as `XIAOHU_PRELOAD` is: cmd's `set XIAOHU_KEEP_GRAPHICS_PIPELINES=1 && ...`
/// leaves `1 `, which was read as off with no word. Any value but `0` or `1` is
/// still off, and is now said.
fn keep_graphics_pipelines(env: Option<&std::ffi::OsStr>, setting: Option<&str>) -> bool {
    let Some(value) = env else {
        return setting == Some("on");
    };
    match value.to_str().map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => {
            tracing::warn!(
                value = ?value,
                "XIAOHU_KEEP_GRAPHICS_PIPELINES: not 0 or 1, graphics pipelines are not kept resident"
            );
            false
        }
    }
}

/// The "Settings PC" row in the title's pause menu (opens the F1 settings menu, so a
/// pad reaches it). On by default; `XIAOHU_PAUSE_SETTINGS=0` (or
/// `VICTORY_PAUSE_SETTINGS=0`) leaves the title's pause menu and its script-event
/// dispatcher untouched.
fn pause_settings_wanted() -> bool {
    let off = std::env::var("XIAOHU_PAUSE_SETTINGS")
        .or_else(|_| std::env::var("VICTORY_PAUSE_SETTINGS"))
        .is_ok_and(|v| v.trim() == "0");
    if off {
        tracing::info!("XIAOHU_PAUSE_SETTINGS=0: no settings row in the pause menu");
    }
    !off
}

fn install_pause_after_dispatcher(
    dispatcher: Result<(), &'static str>,
    install_pause: impl FnOnce() -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    dispatcher.and_then(|()| install_pause())
}

#[cfg(test)]
#[test]
fn pause_hooks_are_not_installed_without_the_dispatcher() {
    assert_eq!(
        install_pause_after_dispatcher(Err("slot write failed"), || panic!("pause hooks ran")),
        Err("slot write failed"),
    );
    assert_eq!(install_pause_after_dispatcher(Ok(()), || Ok(())), Ok(()));
}

/// The pipeline worker count `preload_threads` in settings.ini asks for:
/// its trimmed value, or none where it is empty or `default` (the count by
/// processors and memory). Read here, before the title starts, as
/// `keep_graphics_pipelines` is; `XIAOHU_PRELOAD_THREADS` (else
/// `XIAOHU_PRELOAD_CPU`) still wins over it in `xiaohu_gpu`.
fn preload_threads_setting(setting: Option<&str>) -> Option<String> {
    let value = setting?.trim();
    (!value.is_empty() && !value.eq_ignore_ascii_case("default")).then(|| value.to_owned())
}

#[cfg(test)]
mod pipeline_residency_tests {
    use super::keep_graphics_pipelines;
    use std::ffi::OsStr;

    #[test]
    fn residency_is_opt_in_and_environment_overrides_the_settings_file() {
        assert!(!keep_graphics_pipelines(None, None));
        assert!(!keep_graphics_pipelines(None, Some("default")));
        assert!(!keep_graphics_pipelines(None, Some("off")));
        assert!(keep_graphics_pipelines(None, Some("on")));
        assert!(keep_graphics_pipelines(Some(OsStr::new("1")), Some("off")));
        assert!(!keep_graphics_pipelines(Some(OsStr::new("0")), Some("on")));
        assert!(!keep_graphics_pipelines(Some(OsStr::new("invalid")), Some("on")));
    }

    #[test]
    fn the_environment_value_is_read_trimmed() {
        // cmd's `set NAME=1 && xiaohu ...` keeps the space before `&&`.
        assert!(keep_graphics_pipelines(Some(OsStr::new("1 ")), None));
        assert!(keep_graphics_pipelines(Some(OsStr::new(" 1\t")), Some("off")));
        assert!(!keep_graphics_pipelines(Some(OsStr::new("0 ")), Some("on")));
        assert!(!keep_graphics_pipelines(Some(OsStr::new("")), Some("on")));
        assert!(!keep_graphics_pipelines(Some(OsStr::new("11")), None));
    }
}

#[cfg(test)]
mod preload_threads_tests {
    use super::preload_threads_setting;

    #[test]
    fn the_settings_value_is_asked_for_unless_it_is_default() {
        assert_eq!(preload_threads_setting(None), None);
        assert_eq!(preload_threads_setting(Some("default")), None);
        assert_eq!(preload_threads_setting(Some(" DEFAULT ")), None);
        assert_eq!(preload_threads_setting(Some("")), None);
        assert_eq!(preload_threads_setting(Some("low")), Some("low".to_owned()));
        assert_eq!(preload_threads_setting(Some(" 3 ")), Some("3".to_owned()));
    }
}

/// The title's calls into the console's ray-tracing structure builder
/// (`XboxBvhBuilder.dll`) go to `xiaohu_gpu::bvh`, which answers the prebuild with the host's
/// sizes and the build, rehydrate and copy calls with host structures alone (the prebuild with
/// the DLL's own when the host has no ray tracing), and the title's structure memory is the
/// layer's buffers (`crate::hooks::bvh_memory`). Only if all four imports are there and both
/// memory functions are detoured; else no import is touched (a detour placed runs the function
/// as it was), and nothing builds the title's structures.
fn bvh_builder(image: &xiaohu_loader::LoadedImage, hash: &str) -> Result<()> {
    use xiaohu_hle::bvh;
    const DLL: &str = "xboxbvhbuilder";
    const PREBUILD: &str = "?GetRaytracingAccelerationStructurePrebuildInfo@XboxBvhBuilder@@";
    let imports = [
        (PREBUILD, bvh::prebuild as *const () as usize),
        ("?BuildRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@", bvh::build as *const () as usize),
        ("?RehydrateRaytracingAccelerationStructureBatched2X@XboxBvhBuilder@@", bvh::rehydrate as *const () as usize),
        ("?CopyRaytracingAccelerationStructure@XboxBvhBuilder@@", bvh::copy as *const () as usize),
    ];
    let hw_rt = xiaohu_shader::emit::hw_rt();
    // All four first: one missing, or bound to nothing (the prebuild's is called without host
    // ray tracing), leaves every slot as it was.
    let bound = |symbol: &str| image.bound_import(DLL, symbol).is_some_and(|(_, at)| at != 0);
    if let Some((missing, _)) = imports.iter().find(|(symbol, _)| !bound(symbol)) {
        tracing::warn!("hook: none for the ray-tracing structure builder: no bound import {missing}");
        return Ok(());
    }
    if hw_rt && !crate::hooks::bvh_memory(hash, image.base()) {
        tracing::warn!("hook: none for the ray-tracing structure builder: its structure memory's functions are not detoured");
        return Ok(());
    }
    let mut console_prebuild = 0;
    for (symbol, entry) in imports {
        let original = image.hook_import(DLL, symbol, entry)?;
        if symbol == PREBUILD {
            console_prebuild = original.unwrap_or(0);
        }
        tracing::debug!(hw_rt, "hook: {symbol} (ray-tracing structure builder)");
    }
    bvh::now_hooked(console_prebuild);
    if !hw_rt {
        let rt = xiaohu_hle::hwrt_policy::decision();
        crate::outln!(
            "ray tracing    off ({}): builder calls hooked as no-ops; host BLAS/TLAS and 512 MiB positions pool skipped",
            rt.reason_short()
        );
    }
    Ok(())
}

/// Unless `XIAOHU_UPSCALER=off` (or `0`): the title's FidelityFX upscaler is answered
/// by DLSS or FSR (`xiaohu_gpu::dlss`, `xiaohu_gpu::fsr`): the four
/// FidelityFX imports go to the layer and the title's upscaler pick is
/// detoured to the FidelityFX path. Everything is checked first (the build's
/// hooks, the imports, NGX and AMD's runtime on the host device); each of
/// the two missing is said, and with neither the title is left as it is.
fn dlss(hash: &str, image: &xiaohu_loader::LoadedImage) -> Result<()> {
    use xiaohu_hle::dlss;
    const DLL: &str = "amd_fidelityfx_loader_xbox";
    let mode = xiaohu_game::hooks::hooks(hash).and_then(|h| h.upscaler_mode);
    if !dlss::wanted() {
        if let Some(mode) = mode {
            crate::hooks::upscaler_mode_pick_only(image.base(), &mode);
        }
        return Ok(());
    }
    let not_used = |why: &str| {
        crate::outln!("dlss           not used: {why}");
        dlss::not_used(why);
        if let Some(mode) = mode {
            crate::hooks::upscaler_mode_pick_only(image.base(), &mode);
        }
    };
    let Some(mode) = mode else {
        crate::outln!("dlss           not used: no hooks for this build (the upscaler's pick)");
        dlss::not_used("no hooks for this build (the upscaler's pick)");
        return Ok(());
    };
    let imports = [
        ("ffxCreateContext", dlss::create_context as *const () as usize),
        ("ffxDestroyContext", dlss::destroy_context as *const () as usize),
        ("ffxDispatch", dlss::dispatch as *const () as usize),
        ("ffxQuery", dlss::query as *const () as usize),
    ];
    if let Some((missing, _)) = imports.iter().find(|(symbol, _)| image.bound_import(DLL, symbol).is_none()) {
        not_used(&format!("no import {missing}"));
        return Ok(());
    }
    // Each upscaler readied by itself: one missing leaves the others.
    let mut ready = false;
    for (upscaler, name, prepared) in [
        (dlss::DLSS, "DLSS", dlss::prepare()),
        (dlss::FSR, "FSR", xiaohu_hle::fsr::prepare()),
        (dlss::XESS, "XeSS", xiaohu_hle::xess::prepare()),
    ] {
        match prepared {
            Ok(line) => {
                crate::outln!("dlss           {name}: {line}");
                ready = true;
            }
            Err(why) => {
                crate::outln!("dlss           {name} not there: {why}");
                dlss::missing(upscaler, &why);
            }
        }
    }
    if !ready {
        not_used("neither DLSS, FSR nor XeSS is there");
        // Frame generation goes by the layer's upscaler, and the menu still
        // takes it; say so here along with a hint when no runtime folder is found.
        crate::outln!("dlss           no frame generation in this run either: it goes by the layer's upscaler");
        if let Some(hint) = std::env::current_exe().ok().as_deref().and_then(Path::parent).and_then(runtimes_hint) {
            crate::outln!("dlss           {hint}");
        }
        return Ok(());
    }
    // The imports first: only the FidelityFX path calls them, and it is not
    // taken until the pick is detoured. The console's FidelityFX code is
    // never called.
    for (symbol, entry) in imports {
        image.hook_import(DLL, symbol, entry)?;
        tracing::debug!("hook: {symbol} (XIAOHU_UPSCALER)");
    }
    if crate::hooks::upscaler_mode(image.base(), &mode) {
        // Frame generation goes by the upscaler dispatch's inputs.
        crate::hooks::camera_source(hash, image.base());
        // Each generator's answer: NGX's where DLSS's prepare made it
        // ready, AMD's where its runtime loads (`xiaohu_hle::ffx::prepare`).
        for line in xiaohu_hle::dlssfg::prepare() {
            crate::outln!("dlss           {line}");
        }
    }
    Ok(())
}

fn has_runtime_folder(dir: &Path) -> bool {
    ["fsr", "dlss", "xess", "amd-sdk", "fidelityfx", "nvidia-sdk"]
        .iter()
        .any(|name| dir.join(name).is_dir())
}

/// What to say where none of the runtime folders (`fsr`, `amd-sdk`,
/// `fidelityfx`, `dlss`, `nvidia-sdk`, `xess`) is in `exe_dir` (`victory.exe`'s
/// folder, or the install root two parents up when running from
/// `target\release\`): without them neither the layer's upscaler nor its
/// frame generation can run.
fn runtimes_hint(exe_dir: &Path) -> Option<&'static str> {
    let in_exe = has_runtime_folder(exe_dir);
    let in_root = exe_dir
        .parent()
        .filter(|p| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("target")))
        .and_then(Path::parent)
        .is_some_and(has_runtime_folder);
    (!in_exe && !in_root).then_some(
        "no fsr/amd-sdk, dlss/nvidia-sdk or xess folder is beside victory.exe: place a DLSS, FSR or XeSS runtime folder there (or set XIAOHU_DLSS_PATH / XIAOHU_FSR_PATH / XIAOHU_XESS_PATH)",
    )
}

#[cfg(test)]
mod runtimes_hint_tests {
    #[test]
    fn the_hint_is_given_only_where_runtime_folders_are_missing() {
        let dir = std::env::temp_dir().join(format!("xiaohu-runtimes-hint-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(super::runtimes_hint(&dir).is_some());
        std::fs::create_dir_all(dir.join("fsr")).unwrap();
        assert!(super::runtimes_hint(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);

        let dir2 = std::env::temp_dir().join(format!("xiaohu-runtimes-hint-sdk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir2);
        let release_dir = dir2.join("target").join("release");
        std::fs::create_dir_all(&release_dir).unwrap();
        assert!(super::runtimes_hint(&release_dir).is_some());
        std::fs::create_dir_all(dir2.join("nvidia-sdk")).unwrap();
        assert!(super::runtimes_hint(&release_dir).is_none());
        let _ = std::fs::remove_dir_all(&dir2);

        let dir3 = std::env::temp_dir().join(format!("xiaohu-runtimes-hint-xess-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir3);
        std::fs::create_dir_all(&dir3).unwrap();
        assert!(super::runtimes_hint(&dir3).is_some());
        std::fs::create_dir_all(dir3.join("xess")).unwrap();
        assert!(super::runtimes_hint(&dir3).is_none());
        let _ = std::fs::remove_dir_all(&dir3);
    }
}

/// The debugging aids (README): scheduled stack dumps.
#[cfg(feature = "diagnostics")]
fn diagnostics() {
    xiaohu_loader::dump_stacks_on_schedule();
    xiaohu_hle::modules::audio::timing_probe();
}

/// DLLs the host or our runtime provide are never taken from the title.
fn title_dll(host: &xiaohu_hle::HostPolicy, dll: &str) -> bool {
    !host.allows(dll) && !xiaohu_hle::registry().iter().any(|m| m.serves(dll))
}

/// Title DLLs the title loads itself (`LoadLibrary`) that nothing imports,
/// e.g. The title's upscaler behind its FidelityFX loader.
struct LateDlls {
    host: xiaohu_hle::HostPolicy,
    title_dir: std::path::PathBuf,
    cache_dir: std::path::PathBuf,
    policy: xiaohu_loader::UnimplementedPolicy,
    /// Every title DLL mapped so far, to bind new ones against.
    mapped: std::sync::Mutex<Vec<(String, xiaohu_loader::LoadedImage)>>,
    lock: LoaderLock,
}

impl LateDlls {
    /// Every `LoadLibrary` of the title comes here first. Returns a title
    /// image called `file`, mapping it and the title DLLs it needs first,
    /// binding them and running their `DllMain` on the calling thread, as
    /// the Windows loader would; `None` if `file` is no title image.
    fn load(
        &self,
        file: &str,
        show: impl Fn(&str, xiaohu_loader::BindReport),
    ) -> Result<Option<usize>> {
        use xiaohu_hle::runtime::{forget_image, image_named, set_image_path};
        // Waits while another thread initialises a DLL; a `DllMain` that
        // loads another DLL re-enters.
        self.lock.hold(|| {
            if let Some(base) = image_named(file) {
                return Ok(Some(base));
            }
            let new = {
                let mut mapped = self.mapped.lock().unwrap_or_else(|e| e.into_inner());
                let wanted = |dll: &str| title_dll(&self.host, dll) && image_named(dll).is_none();
                let new = xiaohu_loader::load_title_dll(
                    file,
                    &self.title_dir,
                    &self.cache_dir,
                    &wanted,
                )?;
                let hle = xiaohu_hle::HleResolver::new(self.host.clone());
                let old = xiaohu_loader::WithTitleDlls {
                    inner: &hle,
                    dlls: &mapped,
                };
                let resolver = xiaohu_loader::WithTitleDlls {
                    inner: &old,
                    dlls: &new,
                };
                // As at startup: Bink imports of DLLs loaded later too.
                let resolver = xiaohu_hle::modules::bink::SkipMovies { inner: &resolver };
                for (name, dll) in &new {
                    crate::outln!(
                        "title dll      {name} at {:#x} (loaded by the title)",
                        dll.base()
                    );
                    show(name, dll.bind_imports(&resolver, self.policy)?);
                    set_image_path(dll.base(), &self.title_dir.join(name));
                }
                // Visible before their `DllMain`s run, which may load more.
                mapped.extend(new.iter().cloned());
                new
            };
            let failed = new.iter().enumerate().find_map(|(i, (name, dll))| {
                // SAFETY: bound above, dependencies attached first.
                let attached = unsafe { dll.attach() };
                attached
                    .err()
                    .map(|e| (i, e.context(format!("attaching {name}"))))
            });
            let Some((i, error)) = failed else {
                return Ok(new.last().map(|(_, dll)| dll.base()));
            };
            // As `LoadLibrary` does when a `DllMain` fails: detach what this
            // load attached (the failed one too) and unmap all of it.
            let bases: Vec<_> = new.iter().map(|(_, d)| d.base()).collect();
            self.mapped
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(_, d)| !bases.contains(&d.base()));
            for (_, done) in new[..=i].iter().rev() {
                // SAFETY: attached (or failing to) on this thread just now.
                unsafe { done.detach() };
            }
            for (_, dll) in new {
                forget_image(dll.base());
                // SAFETY: detached, and no title code holds it yet.
                unsafe { dll.unload() };
            }
            Err(error)
        })
    }
}

/// The Windows loader lock's shape: one thread at a time, re-entered by
/// the thread that holds it.
#[derive(Default)]
struct LoaderLock {
    owner: std::sync::Mutex<(Option<std::thread::ThreadId>, usize)>,
    free: std::sync::Condvar,
}

impl LoaderLock {
    fn hold<T>(&self, f: impl FnOnce() -> T) -> T {
        let me = std::thread::current().id();
        let lock = || self.owner.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut owner = lock();
            while owner.0.is_some_and(|o| o != me) {
                owner = self.free.wait(owner).unwrap_or_else(|e| e.into_inner());
            }
            *owner = (Some(me), owner.1 + 1);
        }
        // Released on every path out of `hold`, including a panicking `f`:
        // otherwise a panic inside a DLL load leaves the count at 1 and the
        // owner at a dead thread, and every later `hold` waits forever.
        struct Release<'a>(&'a LoaderLock);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                let mut owner = self.0.owner.lock().unwrap_or_else(|e| e.into_inner());
                owner.1 -= 1;
                if owner.1 == 0 {
                    owner.0 = None;
                    self.0.free.notify_one();
                }
            }
        }
        let _release = Release(self);
        f()
    }
}

#[cfg(test)]
mod loader_lock_tests {
    use super::LoaderLock;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    /// A panicking closure inside `hold` must not leak the lock: later
    /// `hold`s from other threads must still get in (pre-fix they hang,
    /// because the owner stays `Some(dead thread)` and the count at 1).
    #[test]
    fn hold_releases_the_lock_when_the_closure_panics() {
        let lock = Arc::new(LoaderLock::default());
        let panicked = {
            let lock = lock.clone();
            // Keep the panic message out of the test log.
            let hook = std::panic::take_hook();
            std::panic::set_hook(Box::new(|_| {}));
            let result = std::thread::spawn(move || {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| lock.hold(|| panic!("dll load failed"))))
            })
            .join()
            .expect("the worker thread itself must not panic");
            std::panic::set_hook(hook);
            result
        };
        assert!(panicked.is_err(), "the panic must propagate out of hold");

        let counter = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel();
        let worker = {
            let lock = lock.clone();
            let counter = counter.clone();
            std::thread::spawn(move || {
                lock.hold(|| {
                    counter.fetch_add(1, Ordering::SeqCst);
                });
                let _ = tx.send(());
            })
        };
        // Fail rather than hang if the lock leaked.
        assert!(
            rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "hold() deadlocked after a panicking load"
        );
        assert_eq!(counter.load(Ordering::SeqCst), 1);
        let _ = worker.join();
    }
}

/// What `XIAOHU_PROMPTS` / `VICTORY_PROMPTS` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PromptsAsked {
    /// `auto`, and unset, empty or unknown: chosen at start.
    Auto,
    /// `xbox`: the title's own prompts.
    Xbox,
    /// `playstation` (`ps`, `dualsense`) or `keys` (`keycaps`, `keyboard`, `kb`).
    Forced(xiaohu_game::prompts::Style),
}

/// `XIAOHU_PROMPTS`, as [`xiaohu_core::switch::word`] reads it.
fn prompts_asked(value: Option<&std::ffi::OsStr>) -> PromptsAsked {
    use xiaohu_game::prompts::Style;
    let words = [
        "auto",
        "playstation",
        "ps",
        "dualsense",
        "keys",
        "keycaps",
        "keyboard",
        "kb",
        "xbox",
    ];
    match xiaohu_core::switch::word_in("XIAOHU_PROMPTS", value, &words) {
        Some("xbox") => PromptsAsked::Xbox,
        Some("playstation" | "ps" | "dualsense") => PromptsAsked::Forced(Style::PlayStation),
        Some("keys" | "keycaps" | "keyboard" | "kb") => PromptsAsked::Forced(Style::KeyCaps),
        _ => PromptsAsked::Auto,
    }
}

/// The prompt style `XIAOHU_PROMPTS=auto` picks once at start: key caps when
/// M&K is enabled (`ControlsMode::Mnk`), PlayStation symbols for a connected
/// DualSense/DS4, else stock Xbox prompts (`None`) in controller mode.
fn auto_prompt_style() -> Option<xiaohu_game::prompts::Style> {
    use xiaohu_hle::modules::gameinput::{self, mouse::ControlsMode};
    let mut mode = gameinput::mouse::controls_mode();
    // Mouse & keyboard on only by the 3.1.12 default: the prompts follow the connected pad (PlayStation / Xbox),
    // key caps only when no pad is connected.
    if mode == ControlsMode::Mnk && gameinput::mouse::mnk_on_by_default() {
        mode = ControlsMode::Auto;
    }
    let style = pick_prompt_style(
        mode,
        gameinput::playstation_pad_present,
        gameinput::xinput_pad_present,
    );
    tracing::info!(
        controls = match mode {
            ControlsMode::Mnk => "mnk",
            ControlsMode::Pad => "pad",
            ControlsMode::Auto => "auto",
        },
        style = match style {
            Some(xiaohu_game::prompts::Style::KeyCaps) => "key caps",
            Some(xiaohu_game::prompts::Style::PlayStation) => "PlayStation",
            None => "Xbox",
        },
        "prompts: auto picked button style"
    );
    style
}

fn pick_prompt_style(
    mode: xiaohu_hle::modules::gameinput::mouse::ControlsMode,
    playstation_pad: impl FnOnce() -> bool,
    xinput_pad: impl FnOnce() -> bool,
) -> Option<xiaohu_game::prompts::Style> {
    use xiaohu_game::prompts::Style;
    use xiaohu_hle::modules::gameinput::mouse::ControlsMode;
    if mode == ControlsMode::Mnk {
        Some(Style::KeyCaps)
    } else if playstation_pad() {
        Some(Style::PlayStation)
    } else if mode == ControlsMode::Pad || xinput_pad() {
        None
    } else {
        Some(Style::KeyCaps)
    }
}

/// `XIAOHU_TITLE_WATCHDOG=0` (or `VICTORY_TITLE_WATCHDOG=0`): the title's
/// watchdog is told to quit. It ends the process when its heartbeat has not
/// changed for 30 one-second ticks, by writing to address 0 (`+0x23cf683`,
/// which reads as a crash); xiaohu feeds the heartbeat while a draw waits for
/// its pipeline, but a stall elsewhere (stream-in, a long driver call) still
/// trips it. The flag is set again every half second, as the title may clear
/// it while it starts. Off by default: with it a real hang stays a hang
/// instead of ending.
struct QuietTitleWatchdog {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Drop for QuietTitleWatchdog {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(worker) = self.worker.take() {
            // Wake the worker immediately; joining guarantees it can no longer
            // touch the mapped image when run returns and drops it.
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

fn quiet_title_watchdog(base: usize, hash: &blake3::Hash) -> Option<QuietTitleWatchdog> {
    if !std::env::var("XIAOHU_TITLE_WATCHDOG")
        .or_else(|_| std::env::var("VICTORY_TITLE_WATCHDOG"))
        .is_ok_and(|v| v.trim() == "0")
    {
        return None;
    }
    let Some(flag) = xiaohu_loader::watchdog_quit_flag(base, hash) else {
        eprintln!(
            "XIAOHU_TITLE_WATCHDOG=0: the title's watchdog is not where it is in 1.0.2.1; left alone"
        );
        return None;
    };
    eprintln!("XIAOHU_TITLE_WATCHDOG=0: the title's 30 s watchdog is told to quit");
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let worker_stop = std::sync::Arc::clone(&stop);
    let worker = std::thread::Builder::new()
        .name("xiaohu-watchdog-off".to_owned())
        .spawn(move || {
            // SAFETY: the guard joins this worker before the mapped image is
            // dropped, so this writable byte remains valid for the worker's life.
            let byte = unsafe { &*(flag as *const std::sync::atomic::AtomicU8) };
            while !worker_stop.load(std::sync::atomic::Ordering::Acquire) {
                byte.fetch_or(1, std::sync::atomic::Ordering::SeqCst);
                std::thread::park_timeout(std::time::Duration::from_millis(500));
            }
        });
    match worker {
        Ok(worker) => Some(QuietTitleWatchdog {
            stop,
            worker: Some(worker),
        }),
        Err(error) => {
            eprintln!(
                "XIAOHU_TITLE_WATCHDOG=0: the title's watchdog could not be told to quit: {error}"
            );
            None
        }
    }
}

#[cfg(test)]
mod quiet_title_watchdog_tests {
    use super::QuietTitleWatchdog;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    #[test]
    fn dropping_the_guard_stops_and_joins_its_worker() {
        let stop = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker_finished = Arc::clone(&finished);
        let worker = std::thread::spawn(move || {
            while !worker_stop.load(Ordering::Acquire) {
                std::thread::park();
            }
            worker_finished.store(true, Ordering::Release);
        });

        drop(QuietTitleWatchdog {
            stop,
            worker: Some(worker),
        });
        assert!(finished.load(Ordering::Acquire));
    }
}

#[cfg(test)]
mod prompt_style_tests {
    use super::{PromptsAsked, pick_prompt_style, prompts_asked};
    use xiaohu_game::prompts::Style;
    use xiaohu_hle::modules::gameinput::mouse::ControlsMode;
    use std::ffi::OsStr;

    #[test]
    fn prompts_variable_maps_each_word_to_its_style() {
        let asked = |v: &str| prompts_asked(Some(OsStr::new(v)));
        assert_eq!(prompts_asked(None), PromptsAsked::Auto, "unset");
        assert_eq!(asked("auto"), PromptsAsked::Auto);
        assert_eq!(asked("xbox"), PromptsAsked::Xbox);
        for v in ["playstation", "ps", "dualsense", " PS "] {
            assert_eq!(asked(v), PromptsAsked::Forced(Style::PlayStation), "{v:?}");
        }
        for v in ["keys", "keycaps", "keyboard", "kb", "Keys\r"] {
            assert_eq!(asked(v), PromptsAsked::Forced(Style::KeyCaps), "{v:?}");
        }
    }

    #[test]
    fn prompts_variable_reads_empty_and_unknown_as_auto() {
        for v in ["", "key", "playstation5", "1"] {
            let asked = prompts_asked(Some(OsStr::new(v)));
            assert_eq!(asked, PromptsAsked::Auto, "{v:?}");
        }
    }

    #[test]
    fn mnk_enabled_shows_key_caps_even_with_pads() {
        assert_eq!(
            pick_prompt_style(ControlsMode::Mnk, || true, || true),
            Some(Style::KeyCaps)
        );
    }

    #[test]
    fn playstation_pad_shows_playstation_symbols() {
        assert_eq!(
            pick_prompt_style(ControlsMode::Pad, || true, || false),
            Some(Style::PlayStation)
        );
    }

    #[test]
    fn pad_mode_without_ps_keeps_xbox_prompts() {
        assert_eq!(
            pick_prompt_style(ControlsMode::Pad, || false, || false),
            None
        );
    }

    #[test]
    fn mnk_never_queries_pads() {
        let style = pick_prompt_style(
            ControlsMode::Mnk,
            || panic!("PlayStation check asked"),
            || panic!("XInput check asked"),
        );
        assert_eq!(style, Some(Style::KeyCaps));
    }
}

/// Whether the small-console profile's display is capped at 1920x1080 when the
/// user asked for no resolution (`XIAOHU_SERIES_S_OUTPUT_CAP=1` /
/// `VICTORY_SERIES_S_OUTPUT_CAP=1`). Off by default: the display then takes the
/// size of the title's largest plane (its 4K interface), as it always did, so
/// the interface is not drawn at a quarter of its pixels.
fn series_s_output_cap() -> bool {
    ["XIAOHU_SERIES_S_OUTPUT_CAP", "VICTORY_SERIES_S_OUTPUT_CAP"]
        .into_iter()
        .any(|k| std::env::var(k).is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true")))
}
