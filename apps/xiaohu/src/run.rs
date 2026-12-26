use std::path::Path;

use anyhow::{Context, Result};
use xiaohu_core::host_files::{free_bytes, remove_dir_all};

use crate::{Console, HardwareSummary, Unimplemented};

/// Start banner printed when launching a title.
pub(crate) fn start_banner() -> String {
    format!(
        "{}    Xbox Series native runtime for Windows",
        xiaohu_core::version::brand()
    )
}

/// `error` of reading the game's program, with what the player can do about it.
fn unreadable_game_file(exe: &Path, error: std::io::Error) -> anyhow::Error {
    let advice = match error.raw_os_error() {
        // ERROR_CLOUD_FILE_*: the storage's program is not running, was
        // stopped, has no network, or did not answer in time.
        Some(362 | 386..=398 | 404 | 426 | 475 | 523) => "start.game_file_cloud",
        // No such file or folder: the path beside it says enough.
        Some(2 | 3) => {
            return anyhow::Error::new(error).context(format!("reading {}", exe.display()));
        }
        _ => "start.game_file_unreadable",
    };
    let advice = xiaohu_core::i18n::text(advice);
    anyhow::Error::new(error).context(format!("reading {}. {advice}", exe.display()))
}

#[cfg(test)]
#[test]
fn a_game_file_that_cannot_be_read_says_what_to_do() {
    let said = |code| {
        let error = std::io::Error::from_raw_os_error(code);
        unreadable_game_file(Path::new("game.exe"), error).to_string()
    };
    assert_eq!(said(2), "reading game.exe");
    for code in [362, 388, 395, 426] {
        let text = said(code);
        assert!(text.contains("cloud storage"), "{code}: {text}");
    }
    for code in [5, 23, 32, 1117, 1392] {
        let text = said(code);
        assert!(text.starts_with("reading game.exe. "), "{code}: {text}");
        assert!(text.contains("another drive"), "{code}: {text}");
    }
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

    // `main()` already waited for any relaunched predecessor before opening
    // logs or zone traces (except `Command::Play`, which may still call this).
    crate::outln!("{}", start_banner());
    // Before the title is read, which takes seconds: the player may go elsewhere meanwhile.
    if execute {
        xiaohu_hle::modules::lifecycle::remember_front();
        crate::start_priority::look();
        crate::driver_cache_ahead::begin(exe);
    }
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
    let mut original = std::fs::read(exe).map_err(|error| unreadable_game_file(exe, error))?;
    let exe_bytes = original.len();
    let exe_label = exe
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| exe.display().to_string());
    // The file's buffer is patched itself, not a copy of it: the same bytes for the loader, without
    // a second block of the program's size (114.7 MB) that is read and written once and dropped.
    let reuse_image =
        xiaohu_core::switch::asked_either("XIAOHU_REUSE_TITLE_IMAGE", "VICTORY_REUSE_TITLE_IMAGE")
            .unwrap_or(true);
    let prepared = if reuse_image {
        xiaohu_loader::prepare::prepare_owned(std::mem::take(&mut original))
    } else {
        xiaohu_loader::prepare(&original)
    }
    .with_context(|| {
        let advice = xiaohu_core::i18n::text("start.game_file_bad");
        format!("preparing {exe_label} ({exe_bytes} bytes). {advice}")
    })?;
    let original_hash = prepared.original_hash.clone();
    let hash = prepared.original_hash.to_hex();
    let build = xiaohu_game::identify(&hash);
    match build {
        Some(build) => crate::outln!("build          {} ({hash})", build.label),
        None => crate::outln!("build          unknown ({hash})"),
    }

    let title_dir = exe.parent().unwrap_or(Path::new("."));
    xiaohu_gpu::pipeline::set_game_dir(title_dir.to_path_buf());
    let (mut title, id_from_config) = load_title(title_dir, build);
    // Held until the title ends: a second game on these saves is refused, and an import
    // made by hand meanwhile.
    let _saves_in_use = if execute {
        let held = hold_the_saves(
            &cfg.data_dir,
            title.id,
            xiaohu_hle::one_game::Waits::AT_START,
            std::time::Duration::from_secs(30),
        )
        .map_err(|why| stop_for_the_saves(&why))?;
        put_saves_back_first(&cfg.data_dir, title.id, id_from_config)
            .map_err(|why| stop_for_the_saves(&why))?;
        Some(held)
    } else {
        None
    };
    let mut recovered_now = false;
    if execute && title.id != 0 && zero_id_save_recovery_enabled() {
        let stamp = local_backup_stamp();
        match recover_zero_id_data(&cfg.data_dir, title.id, &stamp) {
            Ok(ZeroIdRecoveryOutcome::Recovered(report)) => {
                recovered_now = true;
                tracing::info!(
                    from = "00000000",
                    to = %format!("{:08X}", title.id),
                    files_copied = report.files_copied,
                    scid_remapped = report.scid_remapped,
                    storage_copied = report.storage_copied,
                    settings_copied = report.settings_copied,
                    backup = %report.backup_name,
                    "saves (XIAOHU_ZERO_ID_SAVE_RECOVERY): recovered zero-ID saves non-destructively (source kept intact)"
                );
                crate::outln!(
                    "saves          recovered {} file(s) from 00000000 -> {:08X} (backup {}, source kept)",
                    report.files_copied,
                    title.id,
                    report.backup_name
                );
            }
            Ok(ZeroIdRecoveryOutcome::RealSavesPresent) => {
                tracing::info!(
                    from = "00000000",
                    to = %format!("{:08X}", title.id),
                    "saves (XIAOHU_ZERO_ID_SAVE_RECOVERY): skipped because real saves already exist"
                );
            }
            Ok(ZeroIdRecoveryOutcome::NoSource) => {}
            Err(err) => {
                tracing::warn!(
                    to = %format!("{:08X}", title.id),
                    error = %err,
                    "saves (XIAOHU_ZERO_ID_SAVE_RECOVERY): recovery skipped due to error; source untouched"
                );
            }
        }
    }
    if !id_from_config && !recovered_now && plays_on_zero_id(&cfg.data_dir, title.id) {
        tracing::warn!(
            title_id = %format!("{:08X}", title.id),
            "saves: MicrosoftGame.config names no title ID and the current saves are in 00000000; keeping that folder"
        );
        crate::outln!("saves          kept in 00000000 (MicrosoftGame.config names no title ID)");
        title.id = 0;
    }
    let settings =std::env::var_os("XIAOHU_SETTINGS_INI")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| cfg.data_dir.join(format!("{:08X}", title.id)).join("settings.ini"));
    // Decide hardware ray tracing ONCE before shader cache keying, replacement
    // loading, warmup key stamping, settings menu load, or BVH hooks.
    // Respect an explicit `VICTORY_HW_RT=` / `XIAOHU_HW_RT=` reset in
    // `victory-settings.txt` over a stale `ray_tracing = on|off` in `settings.ini`,
    // matching `xiaohu_hle::settings::resolve_ray_tracing_menu_idx`.
    let layer_value = xiaohu_hle::settings::layer_reader(&settings);
    let rt_cleared_in_file =
        xiaohu_core::config::settings_file_cleared_any(&["VICTORY_HW_RT", "XIAOHU_HW_RT"]);
    let ini_ray_tracing = if rt_cleared_in_file {
        None
    } else {
        xiaohu_gpu::gtx::ini_choice(layer_value("ray_tracing"))
    };
    let rt_decision = xiaohu_hle::hwrt_policy::init(ini_ray_tracing.as_deref());
    crate::outln!(
        "ray tracing    {} ({})",
        if rt_decision.enabled { "on" } else { "off" },
        rt_decision.reason_short()
    );
    let keep = layer_value("keep_graphics_pipelines");
    let keep_env = env_os_non_blank("XIAOHU_KEEP_GRAPHICS_PIPELINES", "VICTORY_KEEP_GRAPHICS_PIPELINES");
    xiaohu_hle::modules::d3d12x::configure_graphics_pipeline_residency(keep_graphics_pipelines(
        keep_env.as_deref(),
        keep.as_deref(),
    ));
    let threads = layer_value("preload_threads");
    xiaohu_hle::modules::d3d12x::configure_preload_threads(preload_threads_setting(threads.as_deref()));
    let images = cfg.cache_subdir("images")?;
    let pipelines = pipelines_dir(&cfg, &settings, layer_value("pipeline_cache_dir"))?;
    let pipelines_for_report = pipelines.clone();
    xiaohu_hle::modules::d3d12x::use_shader_cache(cfg.cache_subdir("shaders")?, pipelines);
    // Our replacement shaders, before warmup key stamping or the title starts.
    xiaohu_hle::modules::d3d12x::shader_replace::open().map_err(anyhow::Error::msg)?;
    if execute {
        if xiaohu_gpu::init_dred_after_hang(&cfg.data_dir)
            == xiaohu_gpu::DredAfterHangOutcome::ArmedOnce
        {
            crate::outln!(
                "dred           on once (previous run ended in device removal; XIAOHU_DRED_AFTER_HANG=0 to disable)"
            );
        }
        if xiaohu_core::switch::prewarm_opt_in("XIAOHU_PREWARM_PIPELINE_KEYS") {
            xiaohu_gpu::pipeline::prewarm_pipeline_keys();
        }
        if xiaohu_core::switch::prewarm_opt_in("XIAOHU_PREWARM_DSTORAGE") {
            xiaohu_hle::modules::dstorage::prewarm();
        }
        if xiaohu_gpu::prewarm_xma_codebooks() {
            xiaohu_hle::modules::audio::prewarm_codebooks();
        }
        crate::preload::spawn_auto_stamp_after_warmup(pipelines_for_report.clone());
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
    // physical memory: one run's memory map). Keep just the allocator
    // instructions for comparison after the other hooks.
    let record_room = crate::record_room::plan(&prepared);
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
    // Read with the saves held (`hold_the_saves`): nobody changes the choice any more.
    let playthrough = execute
        .then(|| playthrough_to_play(xiaohu_hle::playthroughs::enabled(), &cfg.data_dir, &title_id))
        .transpose()
        .map_err(|why| stop_for_the_saves(&why))?;
    let played_data = playthrough.as_ref().map_or_else(|| cfg.data_dir.clone(), |p| p.data_dir.clone());
    xiaohu_hle::runtime::set_title(xiaohu_hle::runtime::Title {
        storage,
        playthrough: playthrough.as_ref().filter(|p| !p.is_first()).map(|p| p.data_dir.join(&title_id)),
        ..title
    });
    if execute {
        let import = xiaohu_hle::settings::save_share::import_at_start(&played_data, &title_id)
            .map_err(|why| stop_for_the_saves(&why))?;
        if let Some(msg) = import.applied {
            tracing::info!(title_id = %title_id, "{msg}");
            crate::outln!("save_share     {msg}");
        }
        if !import.put_aside.is_empty() {
            let told = import.put_aside.join("\n\n");
            tracing::warn!(title_id = %title_id, "saves: {told}");
            crate::outln!("save_share     WARNING: {told}");
            // The player waits for that import, and would look for it in the game.
            crate::launch_gate::show_message_box(&told);
        }
        if save_backup_enabled() {
            let title_data = played_data.join(&title_id);
            let backups = title_data.join("save-backups");
            let stamp = local_backup_stamp();
            match backup_saves_before_start(&title_data, &backups, &stamp) {
                Ok(Some(dest)) => {
                    let name = dest
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    tracing::info!(backup = %name, "saves: backed up before start");
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(error = %err, "saves: pre-start backup failed; continuing launch");
                }
            }
        }
    }
    let skip_intro_cleared = xiaohu_core::config::settings_file_cleared_any(&[
        "XIAOHU_SKIP_INTRO",
        "VICTORY_SKIP_INTRO",
    ]);
    let ini_skip_intro = if skip_intro_cleared {
        None
    } else {
        layer_value("skip_intro")
    };
    xiaohu_hle::modules::bink::configure_intro(
        ini_skip_intro.as_deref(),
        &xiaohu_hle::runtime::title().saves(),
    );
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
    // The title's files are read and mapped: from here to the title the start mostly waits (NGX).
    crate::in_effect::count_blobs_ahead(&pipelines_for_report);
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
        let prompts_env = std::env::var_os("XIAOHU_PROMPTS")
            .filter(|v| !v.to_string_lossy().trim().is_empty())
            .or_else(|| std::env::var_os("VICTORY_PROMPTS"));
        let live_prompts_on = live_prompts_asked(
            std::env::var_os("XIAOHU_LIVE_PROMPTS").as_deref(),
            std::env::var_os("VICTORY_LIVE_PROMPTS").as_deref(),
        );
        tracing::info!(
            enabled = live_prompts_on,
            "XIAOHU_LIVE_PROMPTS: {}",
            if live_prompts_on { "on" } else { "off (default)" }
        );
        let _ = xiaohu_hle::modules::gameinput::mouse::controls_follow_device();
        let asked = prompts_asked(prompts_env.as_deref());
        let style = match asked {
            PromptsAsked::Auto => auto_prompt_style(),
            PromptsAsked::Xbox => None,
            PromptsAsked::Forced(style) => Some(style),
        };
        xiaohu_game::prompts::set_chosen_style(style);

        let mut live_installed = false;
        if live_prompts_on && asked == PromptsAsked::Auto {
            use_prompt_keys();
            let initial = xiaohu_game::prompts::PromptLook::from_style(style);
            let initial_label = match initial {
                xiaohu_game::prompts::PromptLook::Xbox => "Xbox",
                xiaohu_game::prompts::PromptLook::PlayStation => "PlayStation",
                xiaohu_game::prompts::PromptLook::KeyCaps => "Keyboard key caps",
            };
            if let Some(b) = build {
                // SAFETY: `image` is the recognized mapped build and no title thread runs yet.
                match unsafe {
                    xiaohu_game::prompts::hook::install_live(&image, b.key_prompts, initial)
                } {
                    Ok(()) => {
                        live_installed = true;
                        crate::outln!(
                            "prompts        live switching (initial {initial_label}): hooks placed"
                        );
                        tracing::info!(
                            initial = initial_label,
                            build = b.label,
                            "prompts: live-switching hooks placed"
                        );
                    }
                    Err(refused) => {
                        crate::outln!(
                            "prompts        live switching refused ({refused}); falling back to static prompts"
                        );
                        tracing::warn!(
                            build = b.label,
                            reason = %refused,
                            "prompts: live-switching hooks refused; falling back to static prompts"
                        );
                    }
                }
            } else {
                crate::outln!(
                    "prompts        live switching: unknown game build, the title keeps its Xbox icons"
                );
                tracing::warn!(
                    "prompts: unknown game build, live-switching hooks skipped; the title keeps its Xbox icons"
                );
            }
        } else if live_prompts_on {
            tracing::info!(
                "prompts: XIAOHU_LIVE_PROMPTS=1 inactive because XIAOHU_PROMPTS forces a fixed style"
            );
        }

        if !live_installed
            && let Some(style) = style
        {
            let label = match style {
                xiaohu_game::prompts::Style::PlayStation => "PlayStation symbols",
                xiaohu_game::prompts::Style::KeyCaps => "Keyboard key caps",
            };

            if style == xiaohu_game::prompts::Style::KeyCaps {
                use_prompt_keys();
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
    // Register the binary's mimalloc subprocess commit reader for the periodic memory report.
    xiaohu_gpu::on_allocator_commit(crate::mimalloc_commit);
    // Create the diagnostics worker here (when opt-in XIAOHU_MEM_DIAG / XIAOHU_LOG_MEMORY_MAP
    // is enabled), not lazily from the first present.
    if !xiaohu_gpu::start_memory_diagnostics() {
        tracing::warn!("memory diagnostics: background worker could not start");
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
    // Without a chosen size the title keeps its own pool and planes, at 3840x2160
    // too: that is the way back when it stops at start.
    if let Some(res) = xiaohu_hle::settings::requested_resolution() {
        let series_s = matches!(console, Console::SeriesS);
        let aspect = xiaohu_game::settings::aspect_group(res.0, res.1)
            .map_or("custom", xiaohu_game::settings::Aspect::as_str);
        if uses_native_ultrawide(res) {
            // SAFETY: the mapped image is live and no title thread has started.
            unsafe { crate::hooks::ultrawide_output(&hash, image.base(), series_s, res)? };
            let whole_scene = crate::native_scene::whole_scene_at(series_s);
            if whole_scene {
                xiaohu_gpu::enable_native_scene_fallback();
            }
            let _ = xiaohu_core::NATIVE_OUTPUT.set(res);
            tracing::info!(
                width = res.0,
                height = res.1,
                aspect,
                native_ultrawide = true,
                whole_scene,
                "resolution: explicit output size applied via native SDR display profile (whole_scene: the title's own \
                 upscaler renders all of it; false: two thirds, as on the console)"
            );
            crate::outln!("resolution     native SDR display mode {}x{} ({aspect})", res.0, res.1);
        } else {
            let holds_both = crate::hooks::ui_pool_for_resolution(&hash, image.base(), series_s, res);
            if interface_plane_at_4k(series_s, res, holds_both) {
                xiaohu_hle::settings::interface_plane_at_4k();
            }
            tracing::info!(
                width = res.0,
                height = res.1,
                aspect,
                native_ultrawide = false,
                "resolution: explicit stock output size applied"
            );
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
                // Not for good: a panic may be caught, and the game goes on.
                xiaohu_hle::modules::gameinput::stop_rumble_after_panic();
                prev(info);
            }));
        });
    }
    xiaohu_hle::modules::kernel::report_host_aborts();
    xiaohu_hle::runtime::use_console_timers();
    // Every thread's stack when the title stops for good (the stall observer).
    xiaohu_hle::modules::d3d12x::stacks_at_stall(xiaohu_loader::dump_stacks);
    // And the title's threads in a late frame (`XIAOHU_LATE_FRAMES`, off).
    xiaohu_gpu::late::look_with(xiaohu_gpu::late::Eyes {
        stack_of: xiaohu_loader::stack_of,
        threads: xiaohu_loader::own_threads,
        name_at: xiaohu_loader::name_at,
    });
    #[cfg(feature = "diagnostics")]
    diagnostics();
    // The stack sampler also in release builds (profiling the shipped program): does nothing unless
    // XIAOHU_STACKS / VICTORY_STACKS lists times.
    #[cfg(not(feature = "diagnostics"))]
    xiaohu_loader::dump_stacks_on_schedule();
    // After the settings, which decide what the device it needs is made with (and
    // `init_dred_after_hang`), and after the crash reports: a fault in NVIDIA's core on the thread
    // of its own is written down like one on this thread.
    if upscaler_hooks_fit(&hash, &image) {
        xiaohu_hle::dlss::prepare_ahead();
    }
    // Before any hook: it aims the title's instructions at moved arrays, and a detour's copy of some would not follow.
    crate::subrender::recording_threads(&hash, image.base()).map_err(anyhow::Error::msg)?;
    crate::subrender::keep_one_shot_yields(&hash, image.base());
    bvh_builder(&image, &hash)?;
    let _mainwake = crate::hooks::mainwake(&hash, image.base());
    crate::hooks::constant_uploads(&hash, image.base());
    #[cfg(windows)]
    crate::p1_ops::install(&hash, image.base());
    crate::hooks::fence_wait(&hash, image.base());
    // SAFETY: the mapped title image, never unmapped; no title thread runs yet.
    unsafe { crate::wait_events::install(&hash, image.base()) };
    crate::hooks::capacities(&hash, image.base());
    crate::hooks::range_allocator(&hash, image.base());
    if crate::hooks::record_set_guard_enabled(
        std::env::var_os("XIAOHU_RECORD_SET_GUARD")
            .or_else(|| std::env::var_os("VICTORY_RECORD_SET_GUARD"))
            .as_deref(),
    ) {
        crate::hooks::record_set_guard(&hash, image.base(), image.info().size_of_image as usize);
    }
    crate::hooks::frame_batch_take(&hash, image.base());
    let sections = image.info().sections.iter().map(|s| (s.name.as_str(), s.rva, s.virtual_size));
    // SAFETY: the mapped title image, never unmapped; no title thread runs yet.
    unsafe { crate::stale_job::install(&hash, image.base(), crate::stale_job::constant_data(sections)) };
    // SAFETY: as above.
    unsafe { crate::bare_vehicle::install(&hash, image.base()) };
    crate::hooks::stream_stop(&hash, image.base());
    // SAFETY: as above, for all three.
    unsafe {
        crate::full_pool::install(&hash, image.base());
        crate::phone_light::install(&hash, image.base());
        crate::loading_screen::install(&hash, image.base());
    }
    crate::pieces::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    crate::hooks::stream_pager(&hash, image.base(), stream_budget.map(|mb| mb << 20)).map_err(anyhow::Error::msg)?;
    crate::mips::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    crate::hooks::streamed_final(&hash, image.base());
    crate::hooks::render_phases(&hash, image.base());
    crate::lighting_after_prepass::install(&hash, image.base());
    crate::load_polls::install(&hash, image.base());
    crate::ring_wait::install(&hash, image.base());
    let ini_load_tip = if xiaohu_core::config::settings_file_cleared_any(&["XIAOHU_LOAD_TIP", "VICTORY_LOAD_TIP"]) {
        None
    } else {
        layer_value("load_tip")
    };
    crate::script_natives::install(&hash, image.base(), ini_load_tip.as_deref());
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { crate::test_drive::install(&hash, image.base()) };
    crate::hooks::render_phases_create(&hash, image.base());
    xiaohu_gpu::pipeline::start_listed_early();
    let _tick_ready = crate::hooks::reflex(&hash, image.base());
    crate::hooks::global_tables(&hash, image.base());
    crate::hooks::boot_pool_guard(&hash, image.base());
    crate::hooks::descriptor_tables(&hash, image.base());
    crate::hooks::wcheap_final(&hash, image.base());
    xiaohu_loader::empty_reads::install(&hash, image.base(), image.info().size_of_image as usize);
    dlss(&hash, &image)?;
    {
        let requested_res = xiaohu_hle::settings::requested_resolution();
        let series_s = matches!(console, Console::SeriesS);
        let already_ultrawide = requested_res.is_some_and(uses_native_ultrawide);
        // SAFETY: mapped image is live and no title thread has started yet.
        unsafe {
            crate::native_scene::apply(
                &hash,
                image.base(),
                series_s,
                requested_res,
                already_ultrawide,
            );
        }
    }
    crate::hooks::view_pool_free(&hash, image.base());
    crate::hooks::stream_band_choice(&hash, image.base());
    crate::hooks::settings(&hash, image.base());
    crate::hooks::title_presets(&hash, image.base());
    crate::hooks::lod_scale(&hash, image.base());
    crate::hooks::first_person(&hash, image.base());
    crate::hooks::turn_limit(&hash, image.base());
    crate::hooks::no_letterbox(&hash, image.base(), image.info().size_of_image as usize);
    // The vignette switch (F10), before the title runs.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { xiaohu_hle::screenfx::install(&hash, image.base()) };
    // The gameplay camera's field of view (F10), before the title runs.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { xiaohu_hle::fov::install(&hash, image.base()) };
    // XIAOHU_LOAD_GOVERNOR: before what gives it the moment and what it governs.
    xiaohu_gpu::load_governor::init();
    // XIAOHU_BRAIN, for the same reason.
    xiaohu_gpu::brain::init();
    // What the title knows of the player, for the switches that ask how fast and how hard the moment is.
    // SAFETY: the mapped title image.
    unsafe { xiaohu_hle::moment_feed::install(&hash, image.base()) };
    crate::hooks::viewports(&hash, image.base());
    crate::hooks::rain_height_range(&hash, image.base());
    // Things just made count as standing still, for the smoothing of the ray-traced sun shadows
    // (XIAOHU_FIRST_MOVE, build 1.0.2.1 only), before the title runs.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { xiaohu_hle::first_move::install(&hash, image.base()) };
    // Hair in the sun shadowed as hair at every setting of the ray-traced local shadows
    // (XIAOHU_HAIR_SUN_SHADOWS, build 1.0.2.1 only), before the title runs.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { xiaohu_hle::hair_shadows::install(&hash, image.base()) };
    let weather_status = crate::hooks::weather(&hash, image.base(), image.info().size_of_image as usize);
    let _sun_shadow_status =
        crate::hooks::sun_shadow_rate(&hash, image.base(), image.info().size_of_image as usize);
    crate::hooks::rt_shadow_product(&hash, image.base(), image.info().size_of_image as usize);
    crate::face_net::install(&hash, image.base());
    crate::road_ahead::install(&hash, image.base());
    crate::puddle_map::install(&hash, image.base());
    crate::bvh_batch::install(&hash, image.base(), image.info().size_of_image as usize);
    crate::wind_grid::install(&hash, image.base());
    #[cfg(windows)]
    let _mod_image = crate::mod_api::attach(&hash, image.base(), image.info().size_of_image as usize, _tick_ready);
    // Game time against wall time (`XIAOHU_GAME_CLOCK_LOG` opt-in, `XIAOHU_REAL_GAME_TIME` default on).
    // SAFETY: the mapped title image.
    unsafe { xiaohu_hle::gameclock::install(&hash, image.base(), image.info().size_of_image as usize) };
    // The title's own limits on a frame's work (`XIAOHU_TIMED_CALLS_SHARE`, `XIAOHU_TITLE_LIMIT_COUNTS`).
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { xiaohu_hle::title_limits::install(&hash, image.base()) };
    // The wait for a save's memory, in time instead of frames (`XIAOHU_SAVE_WAIT`, on).
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { xiaohu_hle::save_wait::install(&hash, image.base()) };
    crate::hooks::audio_lock_fix(&hash, image.base());
    crate::hooks::spatial_audio_init(&hash, image.base());
    // The mouse on the world map (build 1.0.2.1 only), before the title runs.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { xiaohu_hle::mapmouse::install(image.base()) };
    // The water disturbers' order against their rotation (XIAOHU_WATER_DISTURBER_ORDER,
    // build 1.0.2.1 only), before the title runs.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { xiaohu_hle::water_order::install(&hash, image.base(), image.info().size_of_image as usize) };
    // After it: both take the same function, and this one then leaves it alone.
    crate::water_rest::install(&hash, image.base());
    // Live Cascade 0 sun shadow sharpness (F1 / XIAOHU_SHADOW_SHARPNESS), before the title runs.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { crate::sunshadow::install(image.base(), image.info().size_of_image as usize) };
    crate::copyback::install(&hash, image.base()).map_err(anyhow::Error::msg)?;
    #[cfg(feature = "diagnostics")]
    crate::hooks::mip_counts(&hash, image.base());
    #[cfg(feature = "diagnostics")]
    crate::hooks::speech(&hash, image.base());
    crate::hooks::video_planes(&hash, image.base());
    if let Some(plan) = record_room {
        // SAFETY: this is the image loaded from the plan's input, before title execution.
        unsafe { plan.install(&image) };
    }
    // Room for materials (`XIAOHU_MATERIAL_POOL_MIB`, off), after the records, whose room it keeps.
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { crate::material_room::install(&hash, image.base()) };
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { crate::texture_room::install(&hash, image.base()) };
    // SAFETY: the mapped title image; no title thread runs yet.
    unsafe { crate::instance_room::install(&hash, image.base(), image.info().size_of_image as usize) };
    crate::heap_events::heap_events(&hash, image.base());
    // Opt-in NVIDIA Reflex Frame Warp startup switch (default off; XIAOHU_FRAME_WARP / VICTORY_FRAME_WARP).
    let _ = xiaohu_gpu::framewarp::init();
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
    // Opt-in Xbox impulse trigger motors (default OFF: XIAOHU_XBOX_TRIGGER_RUMBLE=1).
    // SAFETY: mapped title image; no title thread runs yet.
    unsafe { xiaohu_hle::xbox_triggers::install(&hash, image.base()) };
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
    let _keep_awake = crate::keepawake::start();
    let _title_watchdog = quiet_title_watchdog(image.base(), &original_hash);
    xiaohu_loader::before_thread_teardown(xiaohu_hle::modules::lifecycle::seal_saves_before_exit);
    // SAFETY: imports are bound; from here on we run title code.
    let main =
        unsafe { image.clone().spawn_main(dlls, || {
            xiaohu_gpu::mainwake::mark_main();
            xiaohu_hle::modules::placement::title_thread();
        })? };
    // Once title code can run, a worker or a CRT exit callback can still
    // touch the saves after run returns. Let process teardown close the
    // two file handles so another game or import cannot race those writes.
    std::mem::forget(_saves_in_use);
    let playtime = match playthrough.as_ref().filter(|p| !p.is_first()) {
        Some(other) => other.data_dir.join(&title_id).join("playtime.txt"),
        None => settings.with_file_name("playtime.txt"),
    };
    xiaohu_hle::playtime::track(&main, playtime);
    let joined = main.join();
    xiaohu_hle::modules::lifecycle::finish_saves_before_exit();
    let code = joined.map_err(|_| anyhow::anyhow!("title main thread panicked"))??;
    drop(_title_watchdog);
    drop(_keep_awake);
    crate::outln!("title exited with {code}");
    xiaohu_gpu::present_trace::flush();
    xiaohu_core::logging::flush();
    Ok(())
}

/// Whether the title is to give the interface a plane of its own at Series X's
/// stock output size; at the others the settings turn it on by themselves.
fn interface_plane_at_4k(series_s: bool, chosen: (u32, u32), pool_holds_both: bool) -> bool {
    pool_holds_both && !series_s && chosen == (3840, 2160)
}

#[cfg(test)]
#[test]
fn the_interface_plane_at_4k_needs_series_x_and_the_pool() {
    assert!(interface_plane_at_4k(false, (3840, 2160), true));
    assert!(!interface_plane_at_4k(false, (3840, 2160), false));
    assert!(!interface_plane_at_4k(true, (3840, 2160), true));
    assert!(!interface_plane_at_4k(false, (2560, 1440), true));
}

/// Any offered output resolution that is not in the title's own five-entry 16:9
/// display-mode table uses [`crate::hooks::ultrawide_output`] so the title
/// creates its SDR mode, UI memory pool, and settings copy at that exact size.
fn uses_native_ultrawide(size: (u32, u32)) -> bool {
    if xiaohu_game::settings::title_lists(size.0, size.1) {
        return false;
    }
    xiaohu_game::settings::SETTINGS
        .iter()
        .find(|s| s.env == Some("XIAOHU_RESOLUTION"))
        .is_some_and(|s| {
            s.choices
                .iter()
                .any(|c| xiaohu_game::settings::size_of(c.value) == size)
        })
}

#[cfg(test)]
#[test]
fn native_ultrawide_modes_are_explicit_startup_choices() {
    use xiaohu_game::settings::{SETTINGS, TITLE_SIZES, When, size_of};

    let setting = SETTINGS.iter().find(|s| s.env == Some("XIAOHU_RESOLUTION")).unwrap();
    assert!(matches!(setting.when, When::Start(_)));
    assert_eq!(setting.choices.len(), 24);
    for (label, size) in [
        ("3840x1200", (3840, 1200)),
        ("3440x1440", (3440, 1440)),
        ("5120x1440", (5120, 1440)),
        ("3840x2400", (3840, 2400)),
        ("3840x1600", (3840, 1600)),
        ("3840x1080", (3840, 1080)),
        ("2880x1920", (2880, 1920)),
        ("2560x1600", (2560, 1600)),
        ("1600x1200", (1600, 1200)),
        ("1280x800", (1280, 800)),
    ] {
        let choice = setting.choices.iter().find(|c| c.text == label);
        assert_eq!(choice.map(|c| size_of(c.value)), Some(size), "{label}");
        assert!(uses_native_ultrawide(size), "{label}");
    }
    for stock in TITLE_SIZES {
        assert!(!uses_native_ultrawide(stock), "{stock:?}");
    }
    assert!(!uses_native_ultrawide((2560, 800)));
    assert!(setting.choices.iter().all(|c| c.text != "2560x800"));
}

/// Returns the first value that is non-empty after trimming UTF-8 whitespace.
/// Non-UTF-8 values are kept verbatim when non-empty.
fn first_non_blank_os<'a>(
    primary: Option<&'a std::ffi::OsStr>,
    alias: Option<&'a std::ffi::OsStr>,
) -> Option<&'a std::ffi::OsStr> {
    let non_blank = |v: &&std::ffi::OsStr| v.to_str().map_or(!v.is_empty(), |s| !s.trim().is_empty());
    primary.filter(non_blank).or_else(|| alias.filter(non_blank))
}

fn env_os_non_blank(primary: &str, alias: &str) -> Option<std::ffi::OsString> {
    let p = std::env::var_os(primary);
    let a = std::env::var_os(alias);
    first_non_blank_os(p.as_deref(), a.as_deref()).map(std::ffi::OsStr::to_os_string)
}

/// The folder compiled pipelines are kept in: `XIAOHU_PIPELINE_CACHE_DIR`,
/// else `pipeline_cache_dir` of the title's settings file (read here, before
/// the title starts), else the cache's `pipelines`. A folder asked for that
/// is inside the source tree or cannot be made is said once, and the
/// cache's is used.
fn pipelines_dir(
    cfg: &xiaohu_core::Config,
    settings: &Path,
    setting: Option<String>,
) -> Result<std::path::PathBuf> {
    use xiaohu_core::config::{PipelinesFrom, cache_dir_at, pipelines_override};
    let env = env_os_non_blank("XIAOHU_PIPELINE_CACHE_DIR", "VICTORY_PIPELINE_CACHE_DIR");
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
    let off = xiaohu_core::switch::asked_either("XIAOHU_PAUSE_SETTINGS", "VICTORY_PAUSE_SETTINGS") == Some(false);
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
    use super::{first_non_blank_os, keep_graphics_pipelines};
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

    #[test]
    fn blank_env_overrides_fall_through_to_alias_and_settings() {
        use xiaohu_core::config::{PipelinesFrom, pipelines_override};

        // Blank or whitespace primary falls through to alias; blank alias falls through to None.
        assert_eq!(first_non_blank_os(None, None), None);
        assert_eq!(first_non_blank_os(Some(OsStr::new("")), None), None);
        assert_eq!(first_non_blank_os(Some(OsStr::new(" \t\r\n")), None), None);
        assert_eq!(first_non_blank_os(None, Some(OsStr::new(""))), None);
        assert_eq!(first_non_blank_os(None, Some(OsStr::new("   "))), None);
        assert_eq!(
            first_non_blank_os(Some(OsStr::new("   ")), Some(OsStr::new("1"))),
            Some(OsStr::new("1"))
        );
        // Correctly-set primary still wins over alias.
        assert_eq!(
            first_non_blank_os(Some(OsStr::new("0")), Some(OsStr::new("1"))),
            Some(OsStr::new("0"))
        );
        assert_eq!(
            first_non_blank_os(Some(OsStr::new(" 1 ")), Some(OsStr::new("0"))),
            Some(OsStr::new(" 1 "))
        );

        // End-to-end with keep_graphics_pipelines: blank/whitespace env preserves settings.ini.
        assert!(keep_graphics_pipelines(
            first_non_blank_os(Some(OsStr::new("   ")), None),
            Some("on")
        ));
        assert!(keep_graphics_pipelines(
            first_non_blank_os(None, Some(OsStr::new(""))),
            Some("on")
        ));
        assert!(keep_graphics_pipelines(
            first_non_blank_os(None, Some(OsStr::new(" \t "))),
            Some("on")
        ));
        assert!(keep_graphics_pipelines(
            first_non_blank_os(Some(OsStr::new("   ")), Some(OsStr::new(" 1 "))),
            Some("off")
        ));
        assert!(!keep_graphics_pipelines(
            first_non_blank_os(Some(OsStr::new("0")), Some(OsStr::new("1"))),
            Some("on")
        ));

        // End-to-end with pipelines_override: whitespace primary falls through to alias.
        let picked = first_non_blank_os(Some(OsStr::new("   ")), Some(OsStr::new(r"D:\pipes")));
        assert_eq!(
            pipelines_override(picked, Some(r"D:\ini")),
            Some((std::path::PathBuf::from(r"D:\pipes"), PipelinesFrom::Env))
        );
        let both_blank = first_non_blank_os(Some(OsStr::new(" ")), Some(OsStr::new("\t")));
        assert_eq!(
            pipelines_override(both_blank, Some(r"D:\ini")),
            Some((std::path::PathBuf::from(r"D:\ini"), PipelinesFrom::Settings))
        );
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
    if hw_rt
        && xiaohu_core::switch::asked_either("XIAOHU_REFL_RAYS_HIGH", "VICTORY_REFL_RAYS_HIGH")
            .unwrap_or(xiaohu_core::menu_defaults::REFL_RAYS_HIGH)
    {
        xiaohu_hle::settings::more_reflection_rays();
        tracing::info!("reflections: more rays, by global illumination quality high unless it is set (XIAOHU_REFL_RAYS_HIGH)");
    }
    if !hw_rt {
        let rt = xiaohu_hle::hwrt_policy::decision();
        crate::outln!(
            "ray tracing    off ({}): builder calls hooked as no-ops; host BLAS/TLAS and 512 MiB positions pool skipped",
            rt.reason_short()
        );
    }
    Ok(())
}

/// The import library the title calls its FidelityFX upscaler through, and
/// the four functions of it that go to the layer.
const FFX_DLL: &str = "amd_fidelityfx_loader_xbox";
const FFX_CALLS: [&str; 4] = ["ffxCreateContext", "ffxDestroyContext", "ffxDispatch", "ffxQuery"];

/// Whether [`dlss`] will come to asking the upscalers: one is wanted, and the
/// title's build has the hooks and the imports.
fn upscaler_hooks_fit(hash: &str, image: &xiaohu_loader::LoadedImage) -> bool {
    xiaohu_hle::dlss::wanted()
        && xiaohu_game::hooks::hooks(hash).is_some_and(|h| h.upscaler_mode.is_some())
        && FFX_CALLS.iter().all(|symbol| image.bound_import(FFX_DLL, symbol).is_some())
}

/// Unless `XIAOHU_UPSCALER=off` (or `0`): the title's FidelityFX upscaler is answered
/// by DLSS or FSR (`xiaohu_gpu::dlss`, `xiaohu_gpu::fsr`): the four
/// FidelityFX imports go to the layer and the title's upscaler pick is
/// detoured to the FidelityFX path. Everything is checked first (the build's
/// hooks, the imports, NGX and AMD's runtime on the host device); each of
/// the two missing is said, and with neither the title is left as it is.
fn dlss(hash: &str, image: &xiaohu_loader::LoadedImage) -> Result<()> {
    use xiaohu_hle::dlss;
    const DLL: &str = FFX_DLL;
    dlss::init_upscaler_reset();
    let mode = xiaohu_game::hooks::hooks(hash).and_then(|h| h.upscaler_mode);
    // The title's own upscaler is in use with the upscaler off and while
    // the settings pick it at a frame reset, so its sizes are hooked
    // whatever is asked at the start.
    if let Some(mode) = mode {
        crate::hooks::own_upscaler_sizes(image.base(), &mode);
    }
    if !dlss::wanted() {
        xiaohu_hle::dlss_rr::note_non_dlss_upscaler("title TAA2 (upscaler off)");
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
    let [create, destroy, dispatch, query] = FFX_CALLS;
    let imports = [
        (create, dlss::create_context as *const () as usize),
        (destroy, dlss::destroy_context as *const () as usize),
        (dispatch, dlss::dispatch as *const () as usize),
        (query, dlss::query as *const () as usize),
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
        apply_rr_shadows_denoiser_bypass(hash, image.base(), image.info().size_of_image as usize);
        apply_reflection_full_grid(hash, image.base(), image.info().size_of_image as usize);
    }
    Ok(())
}

/// `XIAOHU_REFL_FULL_GRID=water` (or `4`; default off): traces and resolves
/// the water's reflections on the full render-resolution grid instead of the
/// title's half grid (up to four times the rays on water). The opaque
/// surfaces and the glass cannot ([`xiaohu_game::FULL_GRID_REFUSED`]): who
/// asks for them is told so. Off, not a byte is touched.
fn apply_reflection_full_grid(hash: &str, base: usize, image_size: usize) {
    let raw = std::env::var("XIAOHU_REFL_FULL_GRID")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| std::env::var("VICTORY_REFL_FULL_GRID").ok());
    let mask = match xiaohu_game::parse_reflection_full_grid(raw.as_deref()) {
        Ok(0) => return,
        Ok(mask) => mask,
        Err(value) => {
            tracing::warn!(value = %value, "XIAOHU_REFL_FULL_GRID: not 'water', a mask 1-7 or 'all'; stock reflection grid kept");
            return;
        }
    };
    if mask & xiaohu_game::FULL_GRID_REFUSED != 0 {
        tracing::warn!(
            mask,
            "XIAOHU_REFL_FULL_GRID: only the water (4) can go to the full grid; the title's programs for opaque surfaces (1) and glass (2) take the half grid alone, theirs stays"
        );
    }
    let sites = xiaohu_game::reflection_full_grid_patches(mask);
    if sites.is_empty() {
        return;
    }
    if xiaohu_game::identify(hash).is_none() {
        crate::outln!("title patch    XIAOHU_REFL_FULL_GRID={mask}: reflection grid not known for this build; stock grid kept");
        return;
    }
    // SAFETY: build hash matches `KNOWN_BUILDS`, `base..base + image_size` is the
    // mapped PE image, every site is verified before writing, and no title thread has started.
    match unsafe { xiaohu_game::apply_rr_patches(base, image_size, sites) } {
        xiaohu_game::RrPatchOutcome::Applied(applied) => {
            xiaohu_gpu::refl_calm::water_on_the_full_grid();
            tracing::info!(mask, applied, "reflections: the water's on the full render-resolution grid (XIAOHU_REFL_FULL_GRID)");
            crate::outln!(
                "title patch    XIAOHU_REFL_FULL_GRID={mask}: the water's reflections on the full grid ({applied} sites)"
            );
        }
        xiaohu_game::RrPatchOutcome::Differs { name, rva } => {
            tracing::warn!(patch = name, rva = format_args!("{rva:#x}"), "XIAOHU_REFL_FULL_GRID: stock bytes differ; stock grid kept");
            crate::outln!("title patch    XIAOHU_REFL_FULL_GRID={mask}: site {name} (+{rva:#x}) did not match; stock grid kept");
        }
        xiaohu_game::RrPatchOutcome::Failed { name, rva, error } => {
            tracing::warn!(patch = name, rva = format_args!("{rva:#x}"), error = %error, "XIAOHU_REFL_FULL_GRID: patch failed and rolled back");
            crate::outln!("title patch    XIAOHU_REFL_FULL_GRID={mask}: site {name} (+{rva:#x}) failed ({error}); rolled back");
        }
    }
}

/// Applies the two verified ray-traced shadow-mask denoiser bypass sites when
/// `XIAOHU_DLSS_RR_SHADOWS=1` is active and NGX + startup VRAM guard checks passed.
/// Leaves every reflection, glass, mirror, water, and SSR site untouched.
/// When `XIAOHU_DLSS_RR_SHADOWS` is off (default), returns immediately without
/// touching a single byte of the title image.
fn apply_rr_shadows_denoiser_bypass(hash: &str, base: usize, image_size: usize) {
    use xiaohu_hle::dlss_rr;
    if !dlss_rr::ready() {
        return;
    }
    let Some(sites) = xiaohu_game::identify(hash)
        .map(|b| b.rr_shadow_patches)
        .filter(|sites| !sites.is_empty())
    else {
        crate::outln!(
            "title patch    XIAOHU_DLSS_RR_SHADOWS=1: shadow denoiser bypass patches are not known for this build"
        );
        return;
    };
    // SAFETY: build hash matches `KNOWN_BUILDS`, `base..base + image_size` is the
    // mapped PE image, both sites are verified before writing, and no title thread has started.
    match unsafe { xiaohu_game::apply_rr_patches(base, image_size, sites) } {
        xiaohu_game::RrPatchOutcome::Applied(applied) => {
            let active = dlss_rr::resolve_bypass_activation(true, applied, sites.len());
            dlss_rr::set_bypass_active(active);
            crate::outln!(
                "title patch    XIAOHU_DLSS_RR_SHADOWS=1: {applied} verified shadow denoiser-bypass patches applied (reflections/glass untouched)"
            );
        }
        xiaohu_game::RrPatchOutcome::Differs { name, rva } => {
            dlss_rr::set_bypass_active(false);
            tracing::warn!(
                patch = name,
                rva = format_args!("{rva:#x}"),
                "DLSS Ray Reconstruction (shadows): title patch verification mismatch; leaving both sites untouched"
            );
            crate::outln!(
                "title patch    XIAOHU_DLSS_RR_SHADOWS=1: site {name} (+{rva:#x}) did not match stock bytes; keeping stock shadow denoisers"
            );
        }
        xiaohu_game::RrPatchOutcome::Failed { name, rva, error } => {
            dlss_rr::set_bypass_active(false);
            tracing::warn!(
                patch = name,
                rva = format_args!("{rva:#x}"),
                error = %error,
                "DLSS Ray Reconstruction (shadows): title patch failed and rolled back; keeping stock shadow denoisers"
            );
            crate::outln!(
                "title patch    XIAOHU_DLSS_RR_SHADOWS=1: site {name} (+{rva:#x}) failed ({error}); rolled back"
            );
        }
    }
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

/// `XIAOHU_LIVE_PROMPTS` (alias `VICTORY_LIVE_PROMPTS`, default OFF): opt-in
/// live button-prompt switching following the last used input device.
/// `XIAOHU_LIVE_PROMPTS` takes precedence over `VICTORY_LIVE_PROMPTS` when set
/// and non-empty.
fn live_prompts_asked(
    xiaohu: Option<&std::ffi::OsStr>,
    victory: Option<&std::ffi::OsStr>,
) -> bool {
    let raw = xiaohu
        .filter(|v| !v.to_string_lossy().trim().is_empty())
        .or(victory);
    let Some(text) = raw.and_then(std::ffi::OsStr::to_str) else {
        return false;
    };
    let trimmed = text.trim();
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .map_or(trimmed, str::trim);
    xiaohu_core::switch::explicit_on(Some(std::ffi::OsStr::new(unquoted)))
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

/// Tells the key caps which keys to show: the ones bound for mouse and keyboard,
/// or with `XIAOHU_MNK=0` those of the pad the keyboard stands in for.
fn use_prompt_keys() {
    use xiaohu_game::prompts::use_bound_keys;
    use xiaohu_hle::modules::gameinput::{self, mouse};
    if mouse::mnk_enabled() {
        use_bound_keys(mouse::binding_revision, mouse::prompt_keys);
    } else {
        gameinput::stand_in_prompts_begin();
        use_bound_keys(gameinput::stand_in_prompt_revision, gameinput::stand_in_prompt_keys);
    }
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
    if xiaohu_core::switch::asked_either("XIAOHU_TITLE_WATCHDOG", "VICTORY_TITLE_WATCHDOG") != Some(false) {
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

    #[test]
    fn live_prompts_switch_defaults_off_and_honors_alias_and_precedence() {
        use super::live_prompts_asked;

        fn os(s: &str) -> Option<&OsStr> {
            Some(OsStr::new(s))
        }
        assert!(!live_prompts_asked(None, None), "default off");
        for off in ["0", "off", "false", "no", "", "typo", "\"0\""] {
            assert!(!live_prompts_asked(os(off), None), "xiaohu={off:?}");
            assert!(!live_prompts_asked(None, os(off)), "victory={off:?}");
        }
        for on in ["1", "on", "true", "yes", " ON ", "\"1\""] {
            assert!(live_prompts_asked(os(on), None), "xiaohu={on:?}");
            assert!(live_prompts_asked(None, os(on)), "victory={on:?}");
        }
        // XIAOHU_LIVE_PROMPTS overrides VICTORY_LIVE_PROMPTS when non-empty.
        assert!(!live_prompts_asked(os("0"), os("1")));
        assert!(live_prompts_asked(os("1"), os("0")));
        // Empty XIAOHU_LIVE_PROMPTS falls back to VICTORY_LIVE_PROMPTS.
        assert!(live_prompts_asked(os(" "), os("1")));
    }
}

/// What a start holds of the saves until its process ends.
type HeldSaves = (
    Option<xiaohu_hle::one_game::OnlyGame>,
    Option<xiaohu_hle::settings::save_share::SavesInUse>,
);

/// Before a start touches the saves of `title_id` (the ID it was found under, also where it
/// then plays on in `00000000`): this game alone, and no import under way. Waits for a game that
/// is closing and for an import to end; the error is a text for the player.
fn hold_the_saves(
    data_dir: &Path,
    title_id: u32,
    game: xiaohu_hle::one_game::Waits,
    import: std::time::Duration,
) -> Result<HeldSaves, String> {
    let alone = xiaohu_hle::one_game::hold(data_dir, title_id, game, |text| {
        tracing::info!("saves: {text}");
        crate::outln!("saves          {text}");
    })?;
    Ok((alone, xiaohu_hle::settings::save_share::play_with_saves(data_dir, import)?))
}

/// Which playthrough this start plays. In doubt none, with a text for the player: the first
/// one in its place would put a new game's autosave over an old one. With the feature off it
/// is the first one, and the player is told before the game begins if they had chosen another.
/// The log has its id and never its name, which is the player's own.
fn playthrough_to_play(
    on: bool,
    data_dir: &Path,
    title_id: &str,
) -> Result<xiaohu_hle::playthroughs::Chosen, String> {
    let chosen = xiaohu_hle::playthroughs::chosen_when(on, data_dir, title_id);
    if on && let Some(why) = &chosen.trouble {
        return Err(format!(
            "The playthrough you chose cannot be used: {why}. None of your saves was changed. \
             Choose a playthrough in the launcher and start again. Without the launcher: \
             victory.exe playthrough choose first"
        ));
    }
    xiaohu_hle::playthroughs::plays(&chosen, data_dir, title_id);
    if let Some(why) = &chosen.trouble {
        tracing::warn!("saves: the first playthrough is played instead of the chosen one: {why}");
        crate::outln!("playthrough    WARNING: the first one, not the chosen one: {why}");
        crate::launch_gate::show_message_box(&xiaohu_core::i18n::format("saves.playthrough_fallback", &[why]));
    } else if !chosen.is_first() {
        tracing::info!(playthrough = %chosen.id, "saves: a playthrough of its own is played");
        crate::outln!("playthrough    {} (its own saves)", chosen.id);
    }
    Ok(chosen)
}

/// Tells the player why the title does not start for the sake of the saves; the error to end with.
fn stop_for_the_saves(why: &str) -> anyhow::Error {
    let why = format!("Xiaohu did not start the game, to keep your saves safe. {why}.");
    tracing::error!("saves: {why}");
    xiaohu_core::logging::flush();
    crate::launch_gate::show_message_box(&why);
    anyhow::anyhow!(why)
}

/// Maximum automatic pre-start save backups retained in `save-backups/`.
const MAX_PRE_START_SAVE_BACKUPS: usize = 5;
/// Maximum total size of `saves` + `storage` copied by automatic pre-start backups (2 GiB).
const MAX_PRE_START_SAVE_BACKUP_BYTES: u64 = 2 << 30;
/// Extra free-space headroom required beyond `2 * backup_bytes` (256 MiB).
const MIN_FREE_DISK_HEADROOM_BYTES: u64 = 256 << 20;
/// Age after which a leftover `.tmp-saves-*` staging directory is considered orphaned
/// even if its trailing PID cannot be proven dead.
const STALE_TMP_BACKUP_AGE: std::time::Duration = std::time::Duration::from_secs(10 * 60);

fn save_backup_enabled_from(xiaohu_val: Option<&str>, victory_val: Option<&str>) -> bool {
    let val = xiaohu_val
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| victory_val.map(str::trim).filter(|s| !s.is_empty()));
    !matches!(
        val.map(|s| s.to_ascii_lowercase()).as_deref(),
        Some("0" | "off" | "false" | "no")
    )
}

fn save_backup_enabled() -> bool {
    let x = std::env::var("XIAOHU_SAVE_BACKUP").ok();
    let v = std::env::var("VICTORY_SAVE_BACKUP").ok();
    save_backup_enabled_from(x.as_deref(), v.as_deref())
}

fn local_backup_stamp() -> String {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut st = SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };
    // SAFETY: `GetLocalTime` writes into our stack `SYSTEMTIME`.
    unsafe { GetLocalTime(&mut st) };
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    )
}

fn dir_has_any_file(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_file() || (ft.is_dir() && dir_has_any_file(&entry.path())) {
            return true;
        }
    }
    false
}

fn dir_tree_bytes(dir: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_file() {
            let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
            total = total.saturating_add(len);
        } else if ft.is_dir() {
            total = total.saturating_add(dir_tree_bytes(&entry.path()));
        }
    }
    total
}

fn is_pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    const ERROR_ACCESS_DENIED: u32 = 5;
    const STILL_ACTIVE: u32 = 259;
    if pid == 0 {
        return false;
    }
    // SAFETY: querying liveness of `pid` with minimal rights and closing handle.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(handle, &mut code);
        CloseHandle(handle);
        ok != 0 && code == STILL_ACTIVE
    }
}

/// Parses an orphaned `.tmp-saves-*` or `.tmp-zero-id-*` staging folder name,
/// returning `Some(Some(pid))` if it ends with `-<pid>`, `Some(None)` if it
/// starts with one of our temp prefixes without a numeric PID suffix, or `None`
/// for all other folder names.
fn parse_tmp_save_backup_pid(name: &str) -> Option<Option<u32>> {
    let rest = name
        .strip_prefix(".tmp-saves-")
        .or_else(|| name.strip_prefix(".tmp-zero-id-"))?;
    let pid = rest
        .rsplit_once('-')
        .and_then(|(_, tail)| {
            if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) {
                tail.parse::<u32>().ok().filter(|&p| p > 0)
            } else {
                None
            }
        });
    Some(pid)
}

/// Removes orphaned `.tmp-saves-*` staging directories in `backups_dir` whose
/// owning PID is no longer alive or whose modification time is older than `max_age`.
/// Completed `saves-*` backups and user-named folders are never touched.
fn cleanup_orphan_tmp_backups_with<F>(
    backups_dir: &Path,
    now: std::time::SystemTime,
    max_age: std::time::Duration,
    mut is_alive: F,
) -> usize
where
    F: FnMut(u32) -> bool,
{
    if !backups_dir.is_dir() {
        return 0;
    }
    let Ok(rd) = std::fs::read_dir(backups_dir) else {
        return 0;
    };
    let my_pid = std::process::id();
    let mut removed = 0usize;
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(maybe_pid) = parse_tmp_save_backup_pid(&name) else {
            continue;
        };
        let stale = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age >= max_age);
        let dead_pid = maybe_pid.is_some_and(|pid| pid != my_pid && !is_alive(pid));
        if stale || dead_pid {
            if remove_dir_all(&entry.path()).is_ok() {
                removed += 1;
            }
        }
    }
    removed
}

fn check_save_backup_budget(
    total_bytes: u64,
    free_bytes: Option<u64>,
    max_total_bytes: u64,
    min_headroom_bytes: u64,
) -> Result<(), String> {
    if total_bytes > max_total_bytes {
        return Err(format!(
            "save data size ({total_bytes} bytes, {} MiB) exceeds cap ({max_total_bytes} bytes, {} MiB)",
            total_bytes >> 20,
            max_total_bytes >> 20
        ));
    }
    let required_free = total_bytes
        .saturating_mul(2)
        .saturating_add(min_headroom_bytes);
    match free_bytes {
        Some(free) if free < required_free => Err(format!(
            "free disk space ({free} bytes, {} MiB) is below required 2x save size + headroom ({required_free} bytes, {} MiB)",
            free >> 20,
            required_free >> 20
        )),
        None => Err("could not query free disk space on backup drive".to_owned()),
        Some(_) => Ok(()),
    }
}

fn copy_tree_for_backup(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        let src = entry.path();
        let dst = to.join(entry.file_name());
        if ft.is_dir() {
            copy_tree_for_backup(&src, &dst)?;
        } else if ft.is_file() {
            std::fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}

/// Parses only automatic backup folder names produced by
/// [`backup_saves_before_start`]: `saves-YYYYMMDD-HHMMSS` or
/// `saves-YYYYMMDD-HHMMSS-<N>` (where `<N>` is a positive decimal integer with
/// no leading zero). User folders (e.g. `saves-000-favorite`, `saves-100pct`)
/// return `None` and are never pruned.
fn parse_auto_save_backup_name(name: &str) -> Option<(&str, &str, u32)> {
    let rest = name.strip_prefix("saves-")?;
    let bytes = rest.as_bytes();
    if bytes.len() < 15 || bytes[8] != b'-' {
        return None;
    }
    let date = &rest[0..8];
    let time = rest.get(9..15)?;
    if !date.bytes().all(|b| b.is_ascii_digit()) || !time.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let tail = &rest[15..];
    let seq = if tail.is_empty() {
        0
    } else {
        let digits = tail.strip_prefix('-')?;
        if digits.is_empty()
            || digits.starts_with('0')
            || !digits.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        digits.parse::<u32>().ok()?
    };
    Some((date, time, seq))
}

/// Copies the title's `saves` and `storage` folders into a temporary folder
/// under `backups_dir` and renames it atomically to `<backups_dir>/saves-<stamp>`
/// before starting the game, then prunes the oldest automatic backup directories
/// beyond [`MAX_PRE_START_SAVE_BACKUPS`] (leaving user folders and manual `.zip`
/// backups untouched). Returns `Ok(None)` when neither folder has any files yet.
fn backup_saves_before_start(
    title_data_dir: &Path,
    backups_dir: &Path,
    stamp: &str,
) -> std::io::Result<Option<std::path::PathBuf>> {
    backup_saves_before_start_with_limits(
        title_data_dir,
        backups_dir,
        stamp,
        MAX_PRE_START_SAVE_BACKUP_BYTES,
        MIN_FREE_DISK_HEADROOM_BYTES,
        STALE_TMP_BACKUP_AGE,
        free_bytes,
        is_pid_alive,
        copy_tree_for_backup,
    )
}

#[cfg(test)]
fn backup_saves_before_start_with<F>(
    title_data_dir: &Path,
    backups_dir: &Path,
    stamp: &str,
    copy_fn: F,
) -> std::io::Result<Option<std::path::PathBuf>>
where
    F: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    backup_saves_before_start_with_limits(
        title_data_dir,
        backups_dir,
        stamp,
        MAX_PRE_START_SAVE_BACKUP_BYTES,
        MIN_FREE_DISK_HEADROOM_BYTES,
        STALE_TMP_BACKUP_AGE,
        free_bytes,
        is_pid_alive,
        copy_fn,
    )
}

#[allow(clippy::too_many_arguments)]
fn backup_saves_before_start_with_limits<FreeFn, AliveFn, CopyFn>(
    title_data_dir: &Path,
    backups_dir: &Path,
    stamp: &str,
    max_total_bytes: u64,
    min_headroom_bytes: u64,
    stale_tmp_age: std::time::Duration,
    mut disk_free_fn: FreeFn,
    is_alive_fn: AliveFn,
    mut copy_fn: CopyFn,
) -> std::io::Result<Option<std::path::PathBuf>>
where
    FreeFn: FnMut(&Path) -> Option<u64>,
    AliveFn: FnMut(u32) -> bool,
    CopyFn: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    // Sweep orphaned `.tmp-saves-*` staging folders from prior crashes first so
    // they neither leak permanently nor waste free space before the budget check.
    let orphans_removed = cleanup_orphan_tmp_backups_with(
        backups_dir,
        std::time::SystemTime::now(),
        stale_tmp_age,
        is_alive_fn,
    );
    if orphans_removed > 0 {
        tracing::info!(
            removed = orphans_removed,
            "saves: cleaned orphaned .tmp-saves-* staging folder(s)"
        );
    }
    let parts: Vec<&str> = ["saves", "storage"]
        .into_iter()
        .filter(|p| {
            let dir = title_data_dir.join(p);
            dir.is_dir() && dir_has_any_file(&dir)
        })
        .collect();
    if parts.is_empty() {
        return Ok(None);
    }
    let total_bytes: u64 = parts
        .iter()
        .map(|p| dir_tree_bytes(&title_data_dir.join(p)))
        .fold(0u64, u64::saturating_add);
    std::fs::create_dir_all(backups_dir)?;
    if let Err(reason) = check_save_backup_budget(
        total_bytes,
        disk_free_fn(backups_dir),
        max_total_bytes,
        min_headroom_bytes,
    ) {
        tracing::warn!(
            total_bytes,
            reason = %reason,
            "saves: skipping pre-start backup"
        );
        return Ok(None);
    }
    let mut dest_name = format!("saves-{stamp}");
    let mut dest = backups_dir.join(&dest_name);
    if dest.exists() {
        let mut found = false;
        for n in 1u32..1000 {
            let cand_name = format!("saves-{stamp}-{n}");
            let cand = backups_dir.join(&cand_name);
            if !cand.exists() {
                dest_name = cand_name;
                dest = cand;
                found = true;
                break;
            }
        }
        if !found {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("save backup destination already exists for stamp {stamp}"),
            ));
        }
    }
    let tmp = backups_dir.join(format!(".tmp-{dest_name}-{}", std::process::id()));
    if tmp.exists() {
        let _ = remove_dir_all(&tmp);
    }
    let staged = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(&tmp)?;
        for part in &parts {
            copy_fn(&title_data_dir.join(part), &tmp.join(part))?;
        }
        std::fs::rename(&tmp, &dest)?;
        Ok(())
    })();
    if let Err(err) = staged {
        let _ = remove_dir_all(&tmp);
        return Err(err);
    }
    let mut kept: Vec<((String, String, u32), std::path::PathBuf)> =
        std::fs::read_dir(backups_dir)?
            .filter_map(Result::ok)
            .filter_map(|e| {
                let ft = e.file_type().ok()?;
                if !ft.is_dir() {
                    return None;
                }
                let name = e.file_name().to_string_lossy().into_owned();
                let (d, t, seq) = parse_auto_save_backup_name(&name)?;
                Some(((d.to_owned(), t.to_owned(), seq), e.path()))
            })
            .collect();
    kept.sort_by(|a, b| a.0.cmp(&b.0));
    while kept.len() > MAX_PRE_START_SAVE_BACKUPS {
        let (_, oldest) = kept.remove(0);
        let _ = remove_dir_all(&oldest);
    }
    Ok(Some(dest))
}

const ZERO_TITLE_DIR: &str = "00000000";
/// How the backup folder of a zero-ID recovery begins.
const ZERO_ID_BACKUP: &str = "zero-id-recovery-";
const ZERO_SCID_DIR: &str = "00000000-0000-0000-0000-000000000000";

/// Resolves the title manifest (`MicrosoftGame.config` case-insensitively,
/// falling back to `MicrosoftGame.Config.txt`, and finally to `build.title_id`
/// if the manifest is missing or lacks a valid `TitleId`). The second value
/// says whether the ID is the one `MicrosoftGame.config` names: earlier
/// versions read only that file and ran every other player on ID 0
/// ([`plays_on_zero_id`]).
fn load_title(
    title_dir: &Path,
    build: Option<&'static xiaohu_game::KnownBuild>,
) -> (xiaohu_hle::runtime::Title, bool) {
    let mut from_txt = false;
    let manifest = xiaohu_game::manifest::find_title_manifest(title_dir)
        .and_then(|path| match std::fs::read_to_string(&path) {
            Ok(text) => {
                if path
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"))
                {
                    from_txt = true;
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    tracing::info!(manifest = %name, "manifest: loaded fallback .txt manifest");
                    crate::outln!("manifest       {name} (fallback)");
                }
                Some(text)
            }
            Err(error) => {
                tracing::warn!(?path, %error, "manifest: could not read title manifest");
                None
            }
        })
        .unwrap_or_default();
    let mut title = xiaohu_hle::runtime::Title::from_manifest(&manifest);
    let from_config = title.id != 0 && !from_txt;
    if title.id == 0
        && let Some(known) = build.filter(|b| b.title_id != 0)
    {
        title.id = known.title_id;
        tracing::info!(
            title_id = %format!("{:08X}", title.id),
            build = known.label,
            "manifest: missing or lacked TitleId; using known build fallback"
        );
    }
    (title, from_config)
}

/// The title's `settings.ini` under `data_dir`, as [`run`] picks it, without saying or moving
/// anything: `preload` and `shader-key` must decide on ray tracing as the game will. The launcher asks
/// before it knows the game's folder: then it is the known title's.
pub(crate) fn settings_ini_in(data_dir: &Path, title_dir: Option<&Path>) -> std::path::PathBuf {
    let known = xiaohu_game::KNOWN_BUILDS.first().map_or(0, |build| build.title_id);
    let id = match title_dir {
        None => known,
        Some(dir) => {
            let manifest = xiaohu_game::manifest::find_title_manifest(dir);
            let named = manifest
                .as_deref()
                .and_then(|path| std::fs::read_to_string(path).ok())
                .map_or(0, |text| xiaohu_hle::runtime::Title::from_manifest(&text).id);
            let from_txt = manifest
                .and_then(|path| path.extension().map(|ext| ext.eq_ignore_ascii_case("txt")))
                .unwrap_or(false);
            let id = if named != 0 { named } else { known };
            if (named == 0 || from_txt) && plays_on_zero_id(data_dir, id) { 0 } else { id }
        }
    };
    data_dir.join(format!("{id:08X}")).join("settings.ini")
}

/// Whether a player whose `MicrosoftGame.config` names no title ID still has
/// the current saves in `00000000`, where earlier versions put them. Moving
/// that player to `title_id` without the saves would look like lost progress.
///
/// False once a recovery has brought them over: it leaves `00000000` as it
/// was, and what was played since is in `title_id`. A backup alone does not
/// prove that (the copy behind it may have failed), saves beside it do.
fn plays_on_zero_id(data_dir: &Path, title_id: u32) -> bool {
    if title_id == 0 || !dir_has_any_file(&data_dir.join(ZERO_TITLE_DIR).join("saves")) {
        return false;
    }
    !recovered_from_zero_id(data_dir, title_id)
}

/// Whether the player would not find saves an import beside the game put under
/// `title_id`: the next start plays on in `00000000`, or would have brought the
/// saves from there and does not with others in place. Without the game's folder
/// (`title_dir`) nobody knows whether its manifest names the ID; then it counts as
/// not named.
pub(crate) fn import_would_go_unseen(data_dir: &Path, title_dir: Option<&Path>, title_id: u32) -> bool {
    if !plays_on_zero_id(data_dir, title_id) {
        return false;
    }
    let named = title_dir
        .and_then(xiaohu_game::manifest::find_title_manifest)
        .filter(|path| !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("txt")))
        .and_then(|path| std::fs::read_to_string(path).ok())
        .is_some_and(|text| xiaohu_hle::runtime::Title::from_manifest(&text).id == title_id);
    !named || !dest_dir_is_occupied(&data_dir.join(format!("{title_id:08X}")).join("saves"))
}

/// Whether a recovery has brought the saves of `00000000` to `title_id` before.
fn recovered_from_zero_id(data_dir: &Path, title_id: u32) -> bool {
    let real_dir = data_dir.join(format!("{title_id:08X}"));
    dest_dir_is_occupied(&real_dir.join("saves"))
        && std::fs::read_dir(real_dir.join("save-backups")).is_ok_and(|entries| {
            entries.flatten().any(|e| e.file_name().to_string_lossy().starts_with(ZERO_ID_BACKUP))
        })
}

/// Puts the saves an import was cut off with back in their place, before the
/// recovery and [`plays_on_zero_id`] look which folder has the player's saves:
/// the emptied one would be filled from `00000000`, or left for the other.
/// Fails with a text for the player when they cannot be put back.
///
/// `00000000` counts too where the title would run on it or take its saves
/// over: nothing is saved under `title_id`, or the manifest names no ID and the
/// player has not saved under `title_id` since that import was cut off.
fn put_saves_back_first(data_dir: &Path, title_id: u32, id_from_config: bool) -> Result<(), String> {
    use xiaohu_hle::settings::save_share::{saves_aside_since, saves_in_place};
    let zero_dir = data_dir.join(ZERO_TITLE_DIR);
    if title_id != 0 {
        let real_dir = data_dir.join(format!("{title_id:08X}"));
        saves_in_place(&real_dir)?;
        let Some(aside_since) = saves_aside_since(&zero_dir) else { return Ok(()) };
        let real_saves = real_dir.join("saves");
        if dest_dir_is_occupied(&real_saves)
            && (id_from_config
                || recovered_from_zero_id(data_dir, title_id)
                || newest_file_time(&real_saves).is_some_and(|saved| saved > aside_since))
        {
            tracing::warn!(
                "saves: an import into 00000000 was cut off once; its saves stay in .import-apply-*, those of {title_id:08X} are played"
            );
            return Ok(());
        }
    }
    saves_in_place(&zero_dir).map(drop)
}

/// When the newest file below `dir` was written.
fn newest_file_time(dir: &Path) -> Option<std::time::SystemTime> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            if entry.file_type().ok()?.is_dir() {
                newest_file_time(&entry.path())
            } else {
                entry.metadata().ok()?.modified().ok()
            }
        })
        .max()
}

fn parse_zero_id_recovery_switch(primary: Option<&str>, alias: Option<&str>) -> bool {
    let raw = primary
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| alias.map(str::trim).filter(|s| !s.is_empty()));
    !raw.is_some_and(|v| {
        let v = v.trim_matches('"').trim();
        ["0", "off", "false", "no"]
            .iter()
            .any(|off| v.eq_ignore_ascii_case(off))
    })
}

/// Strictly non-destructive zero-ID save auto-recovery (`00000000` -> real
/// title ID). Default ON because it only triggers when the real save folder is
/// missing/empty, backs up `00000000` first, uses `File::create_new`, and never
/// deletes anything. Opt out via `XIAOHU_ZERO_ID_SAVE_RECOVERY=0` (alias
/// `VICTORY_ZERO_ID_SAVE_RECOVERY=0`).
fn zero_id_save_recovery_enabled() -> bool {
    let p = std::env::var("XIAOHU_ZERO_ID_SAVE_RECOVERY").ok();
    let a = std::env::var("VICTORY_ZERO_ID_SAVE_RECOVERY").ok();
    parse_zero_id_recovery_switch(p.as_deref(), a.as_deref())
}

#[derive(Debug, PartialEq, Eq)]
struct ZeroIdRecoveryReport {
    files_copied: u64,
    scid_remapped: u64,
    storage_copied: u64,
    settings_copied: bool,
    backup_name: String,
}

#[derive(Debug, PartialEq, Eq)]
enum ZeroIdRecoveryOutcome {
    NoSource,
    RealSavesPresent,
    Recovered(ZeroIdRecoveryReport),
}

/// Fail-closed check for whether a recovery destination directory (`saves` or
/// `storage`) already holds any real data, symlink, file, or unreadable entry.
/// Returns `false` ONLY when `dir` does not exist or is a readable directory
/// tree containing zero files, zero symlinks, and zero read errors.
fn dest_dir_is_occupied(dir: &Path) -> bool {
    let meta = match std::fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    if !meta.file_type().is_dir() {
        return true;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return true;
    };
    for entry in rd {
        let Ok(entry) = entry else {
            return true;
        };
        let Ok(ft) = entry.file_type() else {
            return true;
        };
        if !ft.is_dir() || dest_dir_is_occupied(&entry.path()) {
            return true;
        }
    }
    false
}

/// Returns `true` if `a` and `b` both exist and resolve to the same canonical
/// filesystem path (e.g., a user-created directory junction `00000000 -> ID`).
fn same_existing_path(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn copy_file_create_new(src: &Path, dst: &Path) -> std::io::Result<bool> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut dst_file = match std::fs::File::create_new(dst) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
        Err(e) => return Err(e),
    };
    let mut src_file = match std::fs::File::open(src) {
        Ok(f) => f,
        Err(e) => {
            drop(dst_file);
            let _ = std::fs::remove_file(dst);
            return Err(e);
        }
    };
    if let Err(e) = std::io::copy(&mut src_file, &mut dst_file).and_then(|_| dst_file.sync_all()) {
        drop(dst_file);
        let _ = std::fs::remove_file(dst);
        return Err(e);
    }
    Ok(true)
}

fn copy_tree_create_new_with<F>(
    from: &Path,
    to: &Path,
    remap_scid_to: Option<&str>,
    files_copied: &mut u64,
    scid_remapped: &mut u64,
    created_files: &mut Vec<std::path::PathBuf>,
    created_dirs: &mut Vec<std::path::PathBuf>,
    copy_file: &mut F,
) -> std::io::Result<()>
where
    F: FnMut(&Path, &Path) -> std::io::Result<bool>,
{
    if std::fs::symlink_metadata(to).is_err() {
        std::fs::create_dir_all(to)?;
        created_dirs.push(to.to_path_buf());
    }
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        let src = entry.path();
        let name = entry.file_name();
        let dst = if ft.is_dir()
            && let Some(target_scid) = remap_scid_to
            && name.to_string_lossy().eq_ignore_ascii_case(ZERO_SCID_DIR)
        {
            *scid_remapped += 1;
            to.join(target_scid)
        } else {
            to.join(name)
        };
        if ft.is_dir() {
            copy_tree_create_new_with(
                &src,
                &dst,
                remap_scid_to,
                files_copied,
                scid_remapped,
                created_files,
                created_dirs,
                copy_file,
            )?;
        } else if ft.is_file() && copy_file(&src, &dst)? {
            created_files.push(dst);
            *files_copied += 1;
        }
    }
    Ok(())
}

/// Stages a recovery tree into a sibling `.tmp-*` directory first so any source
/// read error or disk-full error leaves the real destination completely
/// untouched. When `to` does not exist yet, publishes via atomic `rename`; when
/// `to` already exists as an empty directory, copies via `File::create_new` and
/// rolls back ONLY newly created files/dirs on error (never deleting
/// pre-existing files or directories).
#[allow(clippy::too_many_arguments)]
fn stage_and_publish_tree<F>(
    from: &Path,
    to: &Path,
    stage_parent: &Path,
    stage_prefix: &str,
    remap_scid_to: Option<&str>,
    files_copied: &mut u64,
    scid_remapped: &mut u64,
    copy_file: &mut F,
) -> std::io::Result<()>
where
    F: FnMut(&Path, &Path) -> std::io::Result<bool>,
{
    let stage = stage_parent.join(format!(".tmp-{stage_prefix}-{}", std::process::id()));
    if stage.exists() {
        let _ = remove_dir_all(&stage);
    }
    let mut staged_files = 0u64;
    let mut staged_scid = 0u64;
    let mut stage_created_files = Vec::new();
    let mut stage_created_dirs = Vec::new();
    let staged_res = copy_tree_create_new_with(
        from,
        &stage,
        remap_scid_to,
        &mut staged_files,
        &mut staged_scid,
        &mut stage_created_files,
        &mut stage_created_dirs,
        copy_file,
    );
    if let Err(err) = staged_res {
        let _ = remove_dir_all(&stage);
        return Err(err);
    }

    let dest_missing = match std::fs::symlink_metadata(to) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        _ => false,
    };
    if dest_missing {
        if let Err(err) = std::fs::rename(&stage, to) {
            let _ = remove_dir_all(&stage);
            return Err(err);
        }
        *files_copied += staged_files;
        *scid_remapped += staged_scid;
        return Ok(());
    }

    // `to` already existed as a verified-empty directory: swap it out of the
    // way and publish `stage` with a single atomic directory rename so a hard
    // kill or power cut can never leave a half-copied destination tree that
    // permanently blocks future recovery.
    if dest_dir_is_occupied(to) {
        let _ = remove_dir_all(&stage);
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "recovery destination became occupied before publish",
        ));
    }
    let aside = stage_parent.join(format!(".tmp-zero-id-empty-{stage_prefix}-{}", std::process::id()));
    if aside.exists() {
        let _ = remove_dir_all(&aside);
    }
    if let Err(err) = std::fs::rename(to, &aside) {
        let _ = remove_dir_all(&stage);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&stage, to) {
        let _ = std::fs::rename(&aside, to);
        let _ = remove_dir_all(&stage);
        return Err(err);
    }
    let _ = remove_dir_all(&aside);
    *files_copied += staged_files;
    *scid_remapped += staged_scid;
    Ok(())
}

/// Non-destructively recovers stranded saves from `<data_dir>/00000000` into
/// `<data_dir>/<title_id:08X>` ONLY when `<title_id>/saves` is missing or empty.
/// Backs up `00000000` into `<title_id>/save-backups/zero-id-recovery-<stamp>`
/// first, remaps the zero-SCID folder to the real title's SCID, stages
/// atomically with `File::create_new` (rolling back partial copies on error),
/// and never deletes anything from `00000000`.
fn recover_zero_id_data(
    data_dir: &Path,
    title_id: u32,
    stamp: &str,
) -> std::io::Result<ZeroIdRecoveryOutcome> {
    recover_zero_id_data_with(data_dir, title_id, stamp, copy_file_create_new)
}

fn recover_zero_id_data_with<F>(
    data_dir: &Path,
    title_id: u32,
    stamp: &str,
    mut copy_file: F,
) -> std::io::Result<ZeroIdRecoveryOutcome>
where
    F: FnMut(&Path, &Path) -> std::io::Result<bool>,
{
    if title_id == 0 {
        return Ok(ZeroIdRecoveryOutcome::NoSource);
    }
    let zero_dir = data_dir.join(ZERO_TITLE_DIR);
    let zero_saves = zero_dir.join("saves");
    if !zero_saves.is_dir() || !dir_has_any_file(&zero_saves) {
        return Ok(ZeroIdRecoveryOutcome::NoSource);
    }
    let real_dir = data_dir.join(format!("{title_id:08X}"));
    let real_saves = real_dir.join("saves");
    if same_existing_path(&zero_dir, &real_dir)
        || same_existing_path(&zero_saves, &real_saves)
        || dest_dir_is_occupied(&real_saves)
    {
        return Ok(ZeroIdRecoveryOutcome::RealSavesPresent);
    }

    // 1. Sweep orphaned `.tmp-zero-id-*` staging folders from prior interrupted
    //    attempts, then back up `00000000` into
    //    `<real_dir>/save-backups/zero-id-recovery-<stamp>` before writing
    //    anything into `<real_dir>/saves`.
    let backups_dir = real_dir.join("save-backups");
    std::fs::create_dir_all(&backups_dir)?;
    let _ = cleanup_orphan_tmp_backups_with(
        &backups_dir,
        std::time::SystemTime::now(),
        STALE_TMP_BACKUP_AGE,
        is_pid_alive,
    );
    let _ = cleanup_orphan_tmp_backups_with(
        &real_dir,
        std::time::SystemTime::now(),
        STALE_TMP_BACKUP_AGE,
        is_pid_alive,
    );
    let backup_parts: Vec<&str> = ["saves", "storage"]
        .into_iter()
        .filter(|part| {
            let p = zero_dir.join(part);
            p.is_dir() && dir_has_any_file(&p)
        })
        .collect();
    let total_bytes: u64 = backup_parts
        .iter()
        .map(|p| dir_tree_bytes(&zero_dir.join(p)))
        .fold(0u64, u64::saturating_add);
    if let Err(reason) = check_save_backup_budget(
        total_bytes,
        free_bytes(&backups_dir),
        MAX_PRE_START_SAVE_BACKUP_BYTES,
        MIN_FREE_DISK_HEADROOM_BYTES,
    ) {
        return Err(std::io::Error::other(format!(
            "pre-recovery backup refused: {reason}"
        )));
    }
    let mut backup_name = format!("zero-id-recovery-{stamp}");
    let mut backup_dest = backups_dir.join(&backup_name);
    if backup_dest.exists() {
        let mut found = false;
        for n in 1u32..1000 {
            let cand_name = format!("zero-id-recovery-{stamp}-{n}");
            let cand = backups_dir.join(&cand_name);
            if !cand.exists() {
                backup_name = cand_name;
                backup_dest = cand;
                found = true;
                break;
            }
        }
        if !found {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("recovery backup destination already exists for stamp {stamp}"),
            ));
        }
    }
    let tmp = backups_dir.join(format!(".tmp-{backup_name}-{}", std::process::id()));
    if tmp.exists() {
        let _ = remove_dir_all(&tmp);
    }
    let staged = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(&tmp)?;
        for part in &backup_parts {
            copy_tree_for_backup(&zero_dir.join(part), &tmp.join(part))?;
        }
        let zero_ini = zero_dir.join("settings.ini");
        if zero_ini.is_file() {
            std::fs::copy(&zero_ini, tmp.join("settings.ini"))?;
        }
        std::fs::rename(&tmp, &backup_dest)?;
        Ok(())
    })();
    if let Err(err) = staged {
        let _ = remove_dir_all(&tmp);
        return Err(err);
    }

    // 2. Non-destructively stage & publish saves (remapping zero-SCID folder),
    //    storage, and settings.ini using `File::create_new`. Never delete `00000000`.
    let target_scid = format!("00000000-0000-0000-0000-0000{title_id:08x}");
    let mut files_copied = 0u64;
    let mut scid_remapped = 0u64;
    stage_and_publish_tree(
        &zero_saves,
        &real_saves,
        &real_dir,
        "zero-id-saves",
        Some(&target_scid),
        &mut files_copied,
        &mut scid_remapped,
        &mut copy_file,
    )?;

    let mut storage_copied = 0u64;
    let zero_storage = zero_dir.join("storage");
    let real_storage = real_dir.join("storage");
    if zero_storage.is_dir()
        && dir_has_any_file(&zero_storage)
        && !same_existing_path(&zero_storage, &real_storage)
        && !dest_dir_is_occupied(&real_storage)
    {
        // The saves are across: from here on a failure must not read as "not
        // recovered", or the player would go back to `00000000` with them there.
        let mut unused_scid = 0u64;
        if let Err(error) = stage_and_publish_tree(
            &zero_storage,
            &real_storage,
            &real_dir,
            "zero-id-storage",
            None,
            &mut storage_copied,
            &mut unused_scid,
            &mut copy_file,
        ) {
            storage_copied = 0;
            tracing::warn!(%error, "saves: recovered, but the title's storage folder was not copied from 00000000");
        }
        files_copied += storage_copied;
    }

    let zero_ini = zero_dir.join("settings.ini");
    let real_ini = real_dir.join("settings.ini");
    let real_ini_absent = matches!(
        std::fs::symlink_metadata(&real_ini),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
    );
    let settings_copied = if zero_ini.is_file() && real_ini_absent {
        copy_file(&zero_ini, &real_ini).unwrap_or_else(|error| {
            tracing::warn!(%error, "saves: recovered, but settings.ini was not copied from 00000000");
            false
        })
    } else {
        false
    };
    if settings_copied {
        files_copied += 1;
    }

    Ok(ZeroIdRecoveryOutcome::Recovered(ZeroIdRecoveryReport {
        files_copied,
        scid_remapped,
        storage_copied,
        settings_copied,
        backup_name,
    }))
}

#[cfg(test)]
mod hold_the_saves_tests {
    use super::{hold_the_saves, playthrough_to_play};
    use std::time::Duration;
    use xiaohu_hle::one_game::Waits;

    #[test]
    fn a_start_plays_the_chosen_playthrough_or_nothing() {
        use xiaohu_hle::playthroughs::{FIRST, choose, make};
        const TITLE: &str = "7952987A";
        let data = std::env::temp_dir().join(format!("xiaohu-start-playthrough-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let old = data.join(TITLE).join("saves");
        std::fs::create_dir_all(&old).unwrap();
        // Never used: the saves of always, on or off, and nothing is made.
        for on in [false, true] {
            assert_eq!(playthrough_to_play(on, &data, TITLE).unwrap().data_dir, data);
        }
        assert_eq!(std::fs::read_dir(&data).unwrap().count(), 1);
        assert_eq!(std::fs::read_dir(data.join(TITLE)).unwrap().count(), 1);
        let id = make(&data, TITLE, "Second").unwrap();
        let folder = data.join(TITLE).join("playthroughs");
        assert_eq!(playthrough_to_play(true, &data, TITLE).unwrap().data_dir, folder.join(&id));
        // In doubt never the old saves.
        for text in ["", "\0\0\0\0", "xiaohu playthrough chosen 1\r\nplaythrough=p2026"] {
            std::fs::write(folder.join("chosen.txt"), text).unwrap();
            assert!(playthrough_to_play(true, &data, TITLE).unwrap_err().contains("cannot be used"));
        }
        std::fs::remove_file(folder.join("chosen.txt")).unwrap();
        assert!(playthrough_to_play(true, &data, TITLE).is_err());
        choose(&data, TITLE, &id).unwrap();
        std::fs::rename(folder.join(&id), data.join("moved away")).unwrap();
        assert!(playthrough_to_play(true, &data, TITLE).is_err());
        choose(&data, TITLE, FIRST).unwrap();
        assert_eq!(playthrough_to_play(true, &data, TITLE).unwrap().data_dir, data);
        assert_eq!(std::fs::read_dir(&old).unwrap().count(), 0);
        std::fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn a_second_start_on_the_same_saves_is_refused_until_the_first_has_ended() {
        let root = std::env::temp_dir().join(format!("xiaohu-hold-saves-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let start = |data: &str| {
            let none = Waits { open: Duration::ZERO, closing: Duration::ZERO };
            hold_the_saves(&root.join(data), 0x7952_987A, none, Duration::ZERO)
        };
        let first = start("data").unwrap();
        assert!(first.0.is_some() && first.1.is_some());
        assert!(start("data").is_err());
        // A test run on a data folder of its own goes beside it.
        let beside = start("other").unwrap();
        assert!(beside.0.is_some());
        drop(first);
        assert!(start("data").unwrap().0.is_some());
        drop(beside);
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod save_backup_tests {
    use super::{
        backup_saves_before_start, backup_saves_before_start_with,
        backup_saves_before_start_with_limits, check_save_backup_budget,
        cleanup_orphan_tmp_backups_with, copy_tree_for_backup, parse_auto_save_backup_name,
        parse_tmp_save_backup_pid, save_backup_enabled_from,
    };

    #[test]
    fn save_backup_defaults_on_and_honours_opt_out() {
        assert!(save_backup_enabled_from(None, None));
        assert!(save_backup_enabled_from(Some(""), Some("")));
        assert!(save_backup_enabled_from(Some("1"), None));
        assert!(save_backup_enabled_from(None, Some("on")));
        for off in ["0", "off", "false", "no", " OFF "] {
            assert!(!save_backup_enabled_from(Some(off), None), "{off}");
            assert!(!save_backup_enabled_from(None, Some(off)), "{off}");
        }
    }

    #[test]
    fn auto_save_backup_name_parser_only_matches_our_stamps() {
        assert_eq!(
            parse_auto_save_backup_name("saves-20261212-120000"),
            Some(("20261212", "120000", 0))
        );
        assert_eq!(
            parse_auto_save_backup_name("saves-20261212-120000-2"),
            Some(("20261212", "120000", 2))
        );
        assert_eq!(
            parse_auto_save_backup_name("saves-20261212-120000-10"),
            Some(("20261212", "120000", 10))
        );
        for user_name in [
            "saves-000-favorite",
            "saves-100pct",
            "saves-manual",
            "saves-20261212",
            "saves-20261212-12000",
            "saves-20261225-12345é",
            "saves-20261212-120000-0",
            "saves-20261212-120000-01",
            "saves-20261212-120000-keep",
            ".tmp-saves-20261212-120000-1234",
            "my-backup",
        ] {
            assert_eq!(parse_auto_save_backup_name(user_name), None, "{user_name}");
        }
    }

    #[test]
    fn saves_are_backed_up_before_start_and_newest_five_kept_without_pruning_user_folders() {
        let root = std::env::temp_dir().join(format!(
            "xiaohu-save-backup-dumps-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let data = root.join("7952987A");
        let backups = data.join("save-backups");

        // Missing or empty save folders produce no backup.
        assert_eq!(
            backup_saves_before_start(&data, &backups, "20261212-120000").unwrap(),
            None
        );
        std::fs::create_dir_all(data.join("saves")).unwrap();
        assert_eq!(
            backup_saves_before_start(&data, &backups, "20261212-120001").unwrap(),
            None
        );

        // User-named folders must be kept wherever they sort.
        std::fs::create_dir_all(data.join("saves").join("slot0")).unwrap();
        std::fs::write(data.join("saves").join("slot0").join("data.bin"), b"save-bytes").unwrap();
        std::fs::create_dir_all(data.join("storage")).unwrap();
        std::fs::write(data.join("storage").join("state.bin"), b"storage-bytes").unwrap();
        std::fs::create_dir_all(&backups).unwrap();
        std::fs::write(backups.join("saves-backup-manual.zip"), b"zip").unwrap();
        for user_dir in [
            "saves-000-favorite", "saves-100pct", "saves-20261212-120000-keep",
            "saves-20261225-12345é", "my-saves",
        ] {
            std::fs::create_dir_all(backups.join(user_dir)).unwrap();
            std::fs::write(backups.join(user_dir).join("keep.txt"), b"user").unwrap();
        }

        for i in 0..7 {
            let stamp = format!("20261212-12000{i}");
            let dest = backup_saves_before_start(&data, &backups, &stamp)
                .unwrap()
                .unwrap();
            assert_eq!(
                std::fs::read(dest.join("saves").join("slot0").join("data.bin")).unwrap(),
                b"save-bytes"
            );
            assert_eq!(
                std::fs::read(dest.join("storage").join("state.bin")).unwrap(),
                b"storage-bytes"
            );
        }

        let mut dirs: Vec<String> = std::fs::read_dir(&backups)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|ft| ft.is_dir()))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        dirs.sort();
        assert_eq!(
            dirs,
            [
                "my-saves",
                "saves-000-favorite",
                "saves-100pct",
                "saves-20261212-120000-keep",
                "saves-20261212-120002",
                "saves-20261212-120003",
                "saves-20261212-120004",
                "saves-20261212-120005",
                "saves-20261212-120006",
                "saves-20261225-12345é",
            ]
        );
        assert!(backups.join("saves-backup-manual.zip").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn failed_backup_copy_cleans_up_temp_dir_and_preserves_existing_backups() {
        let root = std::env::temp_dir().join(format!(
            "xiaohu-save-backup-atomic-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let data = root.join("7952987A");
        let backups = data.join("save-backups");

        std::fs::create_dir_all(data.join("saves")).unwrap();
        std::fs::write(data.join("saves").join("slot.bin"), b"save").unwrap();
        std::fs::create_dir_all(data.join("storage")).unwrap();
        std::fs::write(data.join("storage").join("meta.bin"), b"storage").unwrap();

        // Seed 5 complete backups first.
        for i in 0..5 {
            let stamp = format!("20261212-13000{i}");
            backup_saves_before_start(&data, &backups, &stamp)
                .unwrap()
                .unwrap();
        }

        // Simulate a failure partway through copying `storage` after `saves`
        // already wrote into the staging temp folder.
        let mut calls = 0usize;
        let err = backup_saves_before_start_with(&data, &backups, "20261212-130009", |from, to| {
            calls += 1;
            if calls == 1 {
                copy_tree_for_backup(from, to)
            } else {
                std::fs::create_dir_all(to)?;
                std::fs::write(to.join("partial.bin"), b"half")?;
                Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    "simulated disk full",
                ))
            }
        })
        .expect_err("partial copy must fail");
        assert!(err.to_string().contains("simulated disk full"), "{err}");

        // Neither the destination folder nor any `.tmp-*` staging dir remains,
        // and all 5 prior complete backups are intact (none pruned).
        let mut dirs: Vec<String> = std::fs::read_dir(&backups)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|ft| ft.is_dir()))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        dirs.sort();
        assert_eq!(
            dirs,
            [
                "saves-20261212-130000",
                "saves-20261212-130001",
                "saves-20261212-130002",
                "saves-20261212-130003",
                "saves-20261212-130004",
            ]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_backup_skips_when_total_size_exceeds_cap_or_free_disk_below_2x() {
        let root = std::env::temp_dir().join(format!(
            "xiaohu-save-backup-cap-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let data = root.join("7952987A");
        let backups = data.join("save-backups");

        std::fs::create_dir_all(data.join("saves")).unwrap();
        std::fs::write(data.join("saves").join("slot.bin"), vec![0xAAu8; 600]).unwrap();
        std::fs::create_dir_all(data.join("storage")).unwrap();
        std::fs::write(data.join("storage").join("state.bin"), vec![0xBBu8; 400]).unwrap();
        // Total save size = 1000 bytes.

        // Pure budget checks.
        assert!(check_save_backup_budget(1000, Some(5000), 999, 0).is_err());
        assert!(check_save_backup_budget(1000, Some(1999), 2000, 0).is_err());
        assert!(check_save_backup_budget(1000, Some(2000), 2000, 1).is_err());
        assert!(check_save_backup_budget(1000, None, 2000, 0).is_err());
        assert!(check_save_backup_budget(1000, Some(2500), 2000, 500).is_ok());

        // 1. Total size exceeds cap -> skips cleanly without invoking copy_fn.
        let mut copy_calls = 0usize;
        let skipped_cap = backup_saves_before_start_with_limits(
            &data,
            &backups,
            "20261212-140000",
            999,
            0,
            std::time::Duration::from_secs(600),
            |_| Some(100_000),
            |_| false,
            |from, to| {
                copy_calls += 1;
                copy_tree_for_backup(from, to)
            },
        )
        .unwrap();
        assert_eq!(skipped_cap, None);
        assert_eq!(copy_calls, 0);

        // 2. Free disk below 2x save size + headroom -> skips cleanly without copying.
        let skipped_free = backup_saves_before_start_with_limits(
            &data,
            &backups,
            "20261212-140001",
            10_000,
            500,
            std::time::Duration::from_secs(600),
            |_| Some(2499),
            |_| false,
            |from, to| {
                copy_calls += 1;
                copy_tree_for_backup(from, to)
            },
        )
        .unwrap();
        assert_eq!(skipped_free, None);
        assert_eq!(copy_calls, 0);

        // 3. Within cap and free disk >= 2x + headroom -> copies normally.
        let backed_up = backup_saves_before_start_with_limits(
            &data,
            &backups,
            "20261212-140002",
            10_000,
            500,
            std::time::Duration::from_secs(600),
            |_| Some(2500),
            |_| false,
            |from, to| {
                copy_calls += 1;
                copy_tree_for_backup(from, to)
            },
        )
        .unwrap();
        assert!(backed_up.is_some());
        assert_eq!(copy_calls, 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn orphan_tmp_save_backup_folders_are_cleaned_at_start_without_touching_live_or_user_dirs() {
        assert_eq!(
            parse_tmp_save_backup_pid(".tmp-saves-20261212-120000-4242"),
            Some(Some(4242))
        );
        assert_eq!(
            parse_tmp_save_backup_pid(".tmp-saves-20261212-120000-1-99"),
            Some(Some(99))
        );
        assert_eq!(parse_tmp_save_backup_pid(".tmp-saves-nopid"), Some(None));
        assert_eq!(parse_tmp_save_backup_pid("saves-20261212-120000"), None);
        assert_eq!(parse_tmp_save_backup_pid(".tmp-other-123"), None);

        let root = std::env::temp_dir().join(format!(
            "xiaohu-save-backup-orphan-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let data = root.join("7952987A");
        let backups = data.join("save-backups");
        std::fs::create_dir_all(data.join("saves")).unwrap();
        std::fs::write(data.join("saves").join("slot.bin"), b"save").unwrap();
        std::fs::create_dir_all(&backups).unwrap();

        let dead_pid = std::process::id().wrapping_add(50_001).max(2);
        let live_pid = std::process::id().wrapping_add(50_002).max(3);
        let dead_dir = backups.join(format!(".tmp-saves-20261212-120000-{dead_pid}"));
        let live_dir = backups.join(format!(".tmp-saves-20261212-120001-{live_pid}"));
        let kept_backup = backups.join("saves-20261212-110000");
        let user_dir = backups.join("saves-favorite");
        let unrelated_tmp = backups.join(".tmp-other-999");
        for d in [&dead_dir, &live_dir, &kept_backup, &user_dir, &unrelated_tmp] {
            std::fs::create_dir_all(d).unwrap();
            std::fs::write(d.join("f.bin"), b"x").unwrap();
        }

        // Dead PID orphan is removed immediately at backup start; fresh live PID
        // and non-matching folders remain untouched.
        let dest = backup_saves_before_start_with_limits(
            &data,
            &backups,
            "20261212-150000",
            10_000,
            0,
            std::time::Duration::from_secs(600),
            |_| Some(100_000),
            |pid| pid == live_pid,
            copy_tree_for_backup,
        )
        .unwrap();
        assert!(dest.is_some());
        assert!(!dead_dir.exists(), "dead-PID .tmp-saves-* must be cleaned");
        assert!(live_dir.exists(), "fresh live-PID .tmp-saves-* must be preserved");
        assert!(kept_backup.exists());
        assert!(user_dir.exists());
        assert!(unrelated_tmp.exists());

        // When age exceeds max_age (e.g. 15 min later), even live-PID staging dir is cleaned.
        let future = std::time::SystemTime::now() + std::time::Duration::from_secs(15 * 60);
        let removed_stale = cleanup_orphan_tmp_backups_with(
            &backups,
            future,
            std::time::Duration::from_secs(10 * 60),
            |pid| pid == live_pid,
        );
        assert_eq!(removed_stale, 1);
        assert!(!live_dir.exists(), "stale .tmp-saves-* must be cleaned by age");
        assert!(kept_backup.exists());
        assert!(user_dir.exists());
        assert!(unrelated_tmp.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn load_title_tolerates_case_txt_fallback_and_known_build_id() {
        use super::load_title;
        let root = std::env::temp_dir().join(format!("xiaohu-load-title-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let known = xiaohu_game::KNOWN_BUILDS.first();
        assert_eq!(known.map(|b| b.title_id), Some(0x7952_987A));

        // 1. Missing manifest falls back to known build title_id.
        let (t_missing, from_config) = load_title(&root, known);
        assert!(!from_config);
        assert_eq!(t_missing.id, 0x7952_987A);

        // 2. MicrosoftGame.Config.txt fallback is read when .config is absent.
        std::fs::write(
            root.join("MicrosoftGame.Config.txt"),
            "<Game><TitleId>12345678</TitleId></Game>",
        )
        .unwrap();
        let (t_txt, from_config) = load_title(&root, known);
        assert!(!from_config, "earlier versions did not read the .txt");
        assert_eq!(t_txt.id, 0x1234_5678);

        // 3. Case-insensitive MicrosoftGame.config takes precedence over .txt.
        std::fs::write(
            root.join("microsoftgame.config"),
            "<Game><TitleId>7952987A</TitleId></Game>",
        )
        .unwrap();
        let (t_cfg, from_config) = load_title(&root, known);
        assert!(from_config);
        assert_eq!(t_cfg.id, 0x7952_987A);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// The player's folder never changes unless the current saves came along.
    #[test]
    fn a_player_without_a_manifest_id_keeps_the_folder_with_the_current_saves() {
        use super::{ZERO_SCID_DIR, ZeroIdRecoveryOutcome, copy_file_create_new, plays_on_zero_id, recover_zero_id_data_with};
        const ID: u32 = 0x7952_987A;
        let root = std::env::temp_dir().join(format!("xiaohu-zero-keep-{}", std::process::id()));
        let fresh = |zero: bool, real: bool| {
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            for (there, folder) in [(zero, "00000000"), (real, "7952987A")] {
                if there {
                    let dir = root.join(folder).join("saves/0009000000000001").join(ZERO_SCID_DIR);
                    std::fs::create_dir_all(&dir).unwrap();
                    std::fs::write(dir.join("slot0"), folder).unwrap();
                }
            }
        };

        // Nothing in 00000000: the ID is free to change.
        fresh(false, true);
        assert!(!plays_on_zero_id(&root, ID));

        // Older saves under the ID, newer play in 00000000: stay there.
        fresh(true, true);
        let out = recover_zero_id_data_with(&root, ID, "20261222-010000", copy_file_create_new).unwrap();
        assert_eq!(out, ZeroIdRecoveryOutcome::RealSavesPresent);
        assert!(plays_on_zero_id(&root, ID));

        // The copy is refused (disk full, locked file): stay, also with a
        // backup folder left behind, and the next start tries again.
        fresh(true, false);
        let refused = recover_zero_id_data_with(&root, ID, "20261222-010001", |_, _| {
            Err(std::io::Error::other("simulated lock"))
        });
        assert!(refused.is_err());
        assert!(plays_on_zero_id(&root, ID));

        // Storage and settings fail after the saves are across: recovered.
        std::fs::create_dir_all(root.join("00000000/storage")).unwrap();
        std::fs::write(root.join("00000000/storage/cache.dat"), b"storage").unwrap();
        std::fs::write(root.join("00000000/settings.ini"), "a = 1\n").unwrap();
        let out = recover_zero_id_data_with(&root, ID, "20261222-010002", |src, dst| {
            if src.ends_with("slot0") { copy_file_create_new(src, dst) } else { Err(std::io::Error::other("simulated lock")) }
        })
        .unwrap();
        let ZeroIdRecoveryOutcome::Recovered(report) = out else { panic!("expected Recovered, got {out:?}") };
        assert_eq!((report.files_copied, report.storage_copied, report.settings_copied), (1, 0, false));

        // Every later start: 00000000 is still full, yet the player has moved.
        assert!(!plays_on_zero_id(&root, ID));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An import cut off between its renames, for a player with saves in
    /// `00000000` as well: the start finds the saves of before it, not older ones
    /// and not none, and the import can then be made again.
    #[test]
    fn a_cut_import_is_put_back_before_the_zero_id_recovery_looks() {
        use super::{ZeroIdRecoveryOutcome, plays_on_zero_id, put_saves_back_first, recover_zero_id_data};
        use xiaohu_hle::settings::save_share::{default_user, import_at_start, scid_for_title};
        const ID: u32 = 0x7952_987A;
        const SLOT_0: &str = "SARC0000~f3a9b4e1a0576c96";
        const SLOT_15: &str = "SARC0015~f3ad35e1a05a7da0";
        let root = std::env::temp_dir().join(format!("xiaohu-zero-cut-{}", std::process::id()));
        let blob = |title: &str, slot: &str| {
            std::path::Path::new(&default_user()).join(scid_for_title(title)).join(slot).join("v1/0")
        };
        let write = |saves: &std::path::Path, title: &str, slot: &str, text: &str| {
            let file = saves.join(blob(title, slot));
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, text).unwrap();
            let mut manifest = Vec::new();
            for part in [&slot[..8], "", "data"] {
                manifest.extend_from_slice(&(part.len() as u32).to_le_bytes());
                manifest.extend_from_slice(part.as_bytes());
            }
            std::fs::write(file.with_file_name("manifest"), manifest).unwrap();
        };
        let read = |title: &str, slot: &str| {
            std::fs::read_to_string(root.join(title).join("saves").join(blob(title, slot))).unwrap_or_default()
        };
        // The saves in `previous`, the import in `prepared`; what F1 staged still waits.
        let cut = |title: &str, staged: bool| {
            let dir = root.join(title);
            let work = dir.join(".import-apply-77-0");
            write(&work.join("prepared/saves"), title, SLOT_15, "theirs");
            std::fs::create_dir_all(work.join("previous")).unwrap();
            std::fs::rename(dir.join("saves"), work.join("previous/saves")).unwrap();
            if staged {
                write(&dir.join("import-pending/saves"), title, SLOT_15, "theirs");
            }
        };
        let fresh = |folders: &[(&str, &str)]| {
            let _ = std::fs::remove_dir_all(&root);
            for (title, text) in folders {
                write(&root.join(title).join("saves"), title, SLOT_0, text);
            }
        };
        let pause = || std::thread::sleep(std::time::Duration::from_millis(40));

        // The ID is known, 00000000 still holds what was played before that.
        fresh(&[("00000000", "old"), ("7952987A", "mine")]);
        cut("7952987A", false);
        put_saves_back_first(&root, ID, true).unwrap();
        assert_eq!(read("7952987A", SLOT_0), "mine");
        let out = recover_zero_id_data(&root, ID, "20261225-010000").unwrap();
        assert_eq!(out, ZeroIdRecoveryOutcome::RealSavesPresent);
        // The launcher's importer, once more: staged and applied.
        let theirs = root.join("theirs");
        write(&theirs, "7952987A", SLOT_15, "theirs");
        let from = theirs.join(default_user()).join(scid_for_title("7952987A"));
        crate::save_import::import_save(&root, "7952987A", &from).unwrap();
        assert_eq!([read("7952987A", SLOT_0), read("7952987A", SLOT_15)], ["mine", "theirs"]);

        // A player on ID 0, with older saves under the ID and without: stays on 0, with the saves.
        for (folders, id_from_config) in [
            (&[("7952987A", "old"), ("00000000", "mine")][..], false),
            (&[("00000000", "mine")][..], false),
            (&[("00000000", "mine")][..], true),
        ] {
            fresh(folders);
            pause();
            cut("00000000", true);
            put_saves_back_first(&root, ID, id_from_config).unwrap();
            assert_eq!(read("00000000", SLOT_0), "mine");
            assert!(plays_on_zero_id(&root, ID));
            if folders.len() == 1 {
                let out = recover_zero_id_data(&root, ID, "20261225-010001").unwrap();
                assert!(matches!(out, ZeroIdRecoveryOutcome::Recovered(_)), "{out:?}");
                assert_eq!(read("7952987A", SLOT_0), "mine");
                // The game runs under the ID now. What was staged on ID 0 is not for it, and is said once.
                let done = import_at_start(&root, "7952987A").unwrap();
                assert!(done.applied.is_none() && done.put_aside.len() == 1, "{done:?}");
                assert!(!root.join("00000000/import-pending").exists());
                assert_eq!([read("7952987A", SLOT_0), read("7952987A", SLOT_15)], ["mine", ""]);
                assert_eq!(import_at_start(&root, "7952987A").unwrap(), Default::default());
            } else {
                assert!(import_at_start(&root, "00000000").unwrap().applied.is_some());
                assert_eq!([read("00000000", SLOT_0), read("00000000", SLOT_15)], ["mine", "theirs"]);
            }
        }

        // An older version put nothing back, and the player began anew under the ID: that stays the game.
        fresh(&[("00000000", "long ago")]);
        cut("00000000", false);
        pause();
        write(&root.join("7952987A/saves"), "7952987A", SLOT_0, "played since");
        put_saves_back_first(&root, ID, false).unwrap();
        assert!(!plays_on_zero_id(&root, ID));
        assert_eq!([read("7952987A", SLOT_0), read("00000000", SLOT_0)], ["played since", ""]);
        assert!(root.join("00000000/.import-apply-77-0/previous/saves").is_dir());

        // The title without an ID runs on 0.
        fresh(&[("00000000", "mine")]);
        cut("00000000", false);
        put_saves_back_first(&root, 0, false).unwrap();
        assert_eq!(read("00000000", SLOT_0), "mine");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn settings_ini_is_found_where_the_game_reads_it() {
        use super::settings_ini_in;
        let root = std::env::temp_dir().join(format!("xiaohu-ini-in-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (data, game) = (root.join("data"), root.join("game"));
        std::fs::create_dir_all(&game).unwrap();
        let of = |id: &str| data.join(id).join("settings.ini");
        // No game folder known, or one without a manifest: the known title.
        assert_eq!(settings_ini_in(&data, None), of("7952987A"));
        assert_eq!(settings_ini_in(&data, Some(&game)), of("7952987A"));
        // Saves of an early version under 00000000, and no ID named: the game stays there.
        std::fs::create_dir_all(data.join("00000000/saves")).unwrap();
        std::fs::write(data.join("00000000/saves/slot0"), b"x").unwrap();
        assert_eq!(settings_ini_in(&data, Some(&game)), of("00000000"));
        // An ID named in MicrosoftGame.config is always the game's.
        std::fs::write(game.join("MicrosoftGame.config"), "<Game><TitleId>0x01234567</TitleId></Game>").unwrap();
        assert_eq!(settings_ini_in(&data, Some(&game)), of("01234567"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn zero_id_recovery_backs_up_first_remaps_scid_and_never_deletes_source() {
        use super::{
            ZERO_SCID_DIR, ZeroIdRecoveryOutcome, parse_zero_id_recovery_switch,
            recover_zero_id_data,
        };
        assert!(parse_zero_id_recovery_switch(None, None));
        assert!(!parse_zero_id_recovery_switch(Some("0"), None));
        assert!(!parse_zero_id_recovery_switch(None, Some("off")));
        assert!(parse_zero_id_recovery_switch(Some("1"), Some("0")));

        let root = std::env::temp_dir().join(format!("xiaohu-zero-recover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let zero = root.join("00000000");
        let zero_save = zero
            .join("saves")
            .join("0009000000000001")
            .join(ZERO_SCID_DIR)
            .join("slot0");
        std::fs::create_dir_all(zero_save.parent().unwrap()).unwrap();
        std::fs::write(&zero_save, b"save-data").unwrap();
        let zero_storage = zero.join("storage").join("cache.dat");
        std::fs::create_dir_all(zero_storage.parent().unwrap()).unwrap();
        std::fs::write(&zero_storage, b"storage-data").unwrap();
        std::fs::write(zero.join("settings.ini"), "resolution = 1920x1080\n").unwrap();

        // Recover into 7952987A (missing real saves folder).
        let out = recover_zero_id_data(&root, 0x7952_987A, "20261221-150000").unwrap();
        let ZeroIdRecoveryOutcome::Recovered(rep) = out else {
            panic!("expected Recovered, got {out:?}");
        };
        assert_eq!(rep.scid_remapped, 1);
        assert_eq!(rep.storage_copied, 1);
        assert!(rep.settings_copied);
        assert!(rep.backup_name.starts_with("zero-id-recovery-20261221-150000"));

        // Backup exists under data/7952987A/save-backups/zero-id-recovery-...
        let backup_file = root
            .join("7952987A")
            .join("save-backups")
            .join(&rep.backup_name)
            .join("saves")
            .join("0009000000000001")
            .join(ZERO_SCID_DIR)
            .join("slot0");
        assert_eq!(std::fs::read(&backup_file).unwrap(), b"save-data");

        // Destination has remapped SCID, storage, and settings.ini.
        let remapped = root
            .join("7952987A")
            .join("saves")
            .join("0009000000000001")
            .join("00000000-0000-0000-0000-00007952987a")
            .join("slot0");
        assert_eq!(std::fs::read(&remapped).unwrap(), b"save-data");
        assert_eq!(
            std::fs::read(root.join("7952987A/storage/cache.dat")).unwrap(),
            b"storage-data"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("7952987A/settings.ini")).unwrap(),
            "resolution = 1920x1080\n"
        );

        // Source 00000000 is completely untouched (non-destructive).
        assert_eq!(std::fs::read(&zero_save).unwrap(), b"save-data");

        // Running again when real saves exist must skip without modifying anything.
        let second = recover_zero_id_data(&root, 0x7952_987A, "20261221-150001").unwrap();
        assert_eq!(second, ZeroIdRecoveryOutcome::RealSavesPresent);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn zero_id_recovery_never_touches_when_both_folders_exist_and_preserves_partial_state() {
        use super::{ZERO_SCID_DIR, ZeroIdRecoveryOutcome, dest_dir_is_occupied, recover_zero_id_data};

        let root = std::env::temp_dir().join(format!("xiaohu-zero-both-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

        // Case 1: Both 00000000/saves and 7952987A/saves present at once.
        let zero_save = root
            .join("00000000/saves/0009000000000001")
            .join(ZERO_SCID_DIR)
            .join("slot0");
        let real_save = root.join("7952987A/saves/0009000000000001/00000000-0000-0000-0000-00007952987a/slot0");
        std::fs::create_dir_all(zero_save.parent().unwrap()).unwrap();
        std::fs::create_dir_all(real_save.parent().unwrap()).unwrap();
        std::fs::write(&zero_save, b"zero-save").unwrap();
        std::fs::write(&real_save, b"real-save").unwrap();
        std::fs::write(root.join("00000000/settings.ini"), "resolution = 1280x720\n").unwrap();
        std::fs::write(root.join("7952987A/settings.ini"), "resolution = 2560x1440\n").unwrap();

        let out = recover_zero_id_data(&root, 0x7952_987A, "20261221-160000").unwrap();
        assert_eq!(out, ZeroIdRecoveryOutcome::RealSavesPresent);
        assert_eq!(std::fs::read(&zero_save).unwrap(), b"zero-save");
        assert_eq!(std::fs::read(&real_save).unwrap(), b"real-save");
        assert_eq!(
            std::fs::read_to_string(root.join("7952987A/settings.ini")).unwrap(),
            "resolution = 2560x1440\n"
        );
        assert!(!root.join("7952987A/save-backups").exists());

        // Case 2: real_saves absent, but real storage & settings.ini already exist.
        std::fs::remove_dir_all(root.join("7952987A/saves")).unwrap();
        std::fs::create_dir_all(root.join("00000000/storage")).unwrap();
        std::fs::write(root.join("00000000/storage/cache.dat"), b"zero-storage").unwrap();
        std::fs::create_dir_all(root.join("7952987A/storage")).unwrap();
        std::fs::write(root.join("7952987A/storage/real.dat"), b"real-storage").unwrap();

        let out2 = recover_zero_id_data(&root, 0x7952_987A, "20261221-160001").unwrap();
        let ZeroIdRecoveryOutcome::Recovered(rep) = out2 else {
            panic!("expected Recovered, got {out2:?}");
        };
        assert_eq!(rep.storage_copied, 0);
        assert!(!rep.settings_copied);
        assert_eq!(std::fs::read(&real_save).unwrap(), b"zero-save");
        assert_eq!(std::fs::read(root.join("7952987A/storage/real.dat")).unwrap(), b"real-storage");
        assert!(!root.join("7952987A/storage/cache.dat").exists());
        assert_eq!(
            std::fs::read_to_string(root.join("7952987A/settings.ini")).unwrap(),
            "resolution = 2560x1440\n"
        );

        // Case 3: fail-closed check treats a file at real_saves as occupied.
        std::fs::remove_dir_all(root.join("7952987A/saves")).unwrap();
        std::fs::write(root.join("7952987A/saves"), b"not-a-dir").unwrap();
        assert!(dest_dir_is_occupied(&root.join("7952987A/saves")));
        let out3 = recover_zero_id_data(&root, 0x7952_987A, "20261221-160002").unwrap();
        assert_eq!(out3, ZeroIdRecoveryOutcome::RealSavesPresent);
        assert_eq!(std::fs::read(root.join("7952987A/saves")).unwrap(), b"not-a-dir");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn zero_id_recovery_rolls_back_partial_failure_without_leaving_torn_saves() {
        use super::{
            ZERO_SCID_DIR, ZeroIdRecoveryOutcome, copy_file_create_new, dest_dir_is_occupied,
            recover_zero_id_data_with,
        };

        let root = std::env::temp_dir().join(format!("xiaohu-zero-partial-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let scid_dir = root.join("00000000/saves/0009000000000001").join(ZERO_SCID_DIR);
        std::fs::create_dir_all(&scid_dir).unwrap();
        std::fs::write(scid_dir.join("slot0"), b"save-0").unwrap();
        std::fs::write(scid_dir.join("slot1"), b"save-1").unwrap();

        // Fail on the 2nd file copy while real_saves does not exist yet:
        // staging cleans up and real_saves must not exist at all.
        let mut calls = 0usize;
        let err = recover_zero_id_data_with(&root, 0x7952_987A, "20261221-170000", |src, dst| {
            calls += 1;
            if calls == 2 {
                return Err(std::io::Error::other("simulated disk full"));
            }
            copy_file_create_new(src, dst)
        });
        assert!(err.is_err());
        assert!(!root.join("7952987A/saves").exists(), "partial staging must not create real_saves");
        assert!(!dest_dir_is_occupied(&root.join("7952987A/saves")));
        assert_eq!(std::fs::read(scid_dir.join("slot0")).unwrap(), b"save-0");
        assert_eq!(std::fs::read(scid_dir.join("slot1")).unwrap(), b"save-1");

        // Publishing into a pre-existing empty real_saves directory uses a single
        // atomic swap (only 2 staging copies, zero file-by-file copies into real_saves),
        // so a hard kill mid-recovery can never leave half-copied saves behind.
        let real_saves = root.join("7952987A/saves");
        std::fs::create_dir_all(real_saves.join("empty-sub")).unwrap();
        let mut copy_calls = 0usize;
        let ok = recover_zero_id_data_with(&root, 0x7952_987A, "20261221-170001", |src, dst| {
            copy_calls += 1;
            copy_file_create_new(src, dst)
        })
        .unwrap();
        let ZeroIdRecoveryOutcome::Recovered(rep) = ok else {
            panic!("expected Recovered, got {ok:?}");
        };
        assert_eq!(copy_calls, 2, "must stage once and swap atomically without re-copying into real_saves");
        assert_eq!(rep.files_copied, 2);
        assert_eq!(
            std::fs::read(real_saves.join("0009000000000001/00000000-0000-0000-0000-00007952987a/slot0")).unwrap(),
            b"save-0"
        );
        assert_eq!(
            std::fs::read(real_saves.join("0009000000000001/00000000-0000-0000-0000-00007952987a/slot1")).unwrap(),
            b"save-1"
        );
        assert!(
            !root.join("7952987A").read_dir().unwrap().flatten().any(|e| {
                e.file_name().to_string_lossy().starts_with(".tmp-zero-id-")
            }),
            "no leftover .tmp-zero-id-* staging dirs after atomic swap"
        );

        // Orphaned dead-PID `.tmp-zero-id-*` staging folders are also recognized and cleaned.
        assert_eq!(
            super::parse_tmp_save_backup_pid(".tmp-zero-id-recovery-20261221-170001-4242"),
            Some(Some(4242))
        );
        assert_eq!(
            super::parse_tmp_save_backup_pid(".tmp-zero-id-saves-4242"),
            Some(Some(4242))
        );

        let _ = std::fs::remove_dir_all(&root);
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
