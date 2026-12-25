//! Start-time `in effect:` log block for diagnostic reports (`scripts/report.ps1`).
//!
//! Emits one compact block of `INFO` lines once startup settings are final,
//! stating each setting's effective value and source (`default`, `card default`,
//! `settings.ini`, `F1 menu / settings.ini`, `environment / launcher`, or
//! `forced by profile`), with zero folder paths or personal names.

use std::collections::BTreeMap;
use std::path::Path;

use crate::advisor::VramTier;
use crate::{Console, HardwareSummary};

/// Pure data snapshot formatted into the `in effect:` startup block.
#[derive(Debug, Clone, Default)]
pub struct InEffectInput {
    pub console: String,
    pub console_source: String,
    pub launcher_mode: Option<String>,
    pub output: String,
    pub output_source: String,
    pub render: String,
    pub upscaler: String,
    pub upscaler_source: String,
    pub fg: String,
    pub fg_source: String,
    pub fps_cap: String,
    pub fps_cap_source: String,
    pub sync_interval: String,
    pub sync_interval_source: String,
    pub tearing: String,
    pub window: String,
    pub hdr: String,

    pub rt_asked: bool,
    pub rt_asked_source: String,
    pub rt_in_effect: bool,
    pub rt_why_not: Option<String>,
    pub rt_shaders_active: usize,
    pub rt_shaders_total: usize,
    pub rt_shaders_note: Option<String>,
    pub picture_switches: Vec<(String, String, String)>,

    pub card_profile: String,
    pub card_profile_source: String,
    pub ram_16gb: bool,
    pub ram_16gb_source: String,
    pub card_budget: String,
    pub stream_budget: String,
    pub card_mapped: String,
    pub pipeline_cap: String,

    pub reflex: String,
    pub reflex_source: String,
    pub reflex_fps_limit: Option<u32>,

    pub pads: String,
    pub kbm: String,
    pub kbm_source: String,
    pub adaptive_triggers: String,
    pub adaptive_triggers_source: String,

    pub shader_key: String,
    pub blobs_at_start: Option<usize>,
    pub cold_start: String,

    pub no_mods: bool,
    pub no_mods_source: String,
    pub mods_loaded: Vec<String>,
    pub mfg_external_file: Option<String>,
    pub winmm_proxy_file: Option<String>,

    pub cpu_fast: String,
    pub weather: String,

    pub user_switches: Vec<(String, String)>,
    pub unknown_settings: Vec<String>,

    pub title_build: String,
    pub title_hash_prefix: String,
    pub title_id: String,
}

/// Replaces any path-like environment value (or any key whose name indicates a path
/// or command-line argument string) with `"<path>"`. Also strips control characters
/// and caps non-path values at 64 bytes, including any trailing ellipsis.
pub fn mask_path_value(key: &str, value: &str) -> String {
    let upper_key = key.to_ascii_uppercase();
    const PATH_KEY_SUFFIXES: &[&str] = &[
        "_DIR", "_PATH", "_FILE", "_HOME", "_DLL", "_INI", "_CAPTURE", "_SCRIPT", "_REPLACE",
        "_PLAY", "_ARGS", "_FOLDER", "_ROOT", "_BIN", "_EXE", "_LOG_FILE",
    ];
    if PATH_KEY_SUFFIXES.iter().any(|s| upper_key.ends_with(s)) {
        return "<path>".to_owned();
    }
    let clean: String = value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = clean.trim();
    if looks_like_path(trimmed) {
        return "<path>".to_owned();
    }
    if trimmed.len() > 64 {
        let mut s = trimmed[..trimmed.floor_char_boundary(61)].to_owned();
        s.push_str("...");
        s
    } else {
        trimmed.to_owned()
    }
}

/// Returns true when `v` looks like a Windows, UNC, POSIX, or relative file path.
pub fn looks_like_path(v: &str) -> bool {
    if v.is_empty() {
        return false;
    }
    if v.contains('\\') || v.contains('/') || v.contains("://") {
        return true;
    }
    let bytes = v.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }
    false
}

/// Keys that are pure launcher/internal wiring (paths, menu restart metadata, etc.)
/// and are never listed as user non-default switches.
fn is_internal_wiring_key(key: &str) -> bool {
    matches!(
        key,
        "XIAOHU_GAME_DIR"
            | "VICTORY_GAME_DIR"
            | "XIAOHU_DATA_DIR"
            | "VICTORY_DATA_DIR"
            | "XIAOHU_CACHE_DIR"
            | "VICTORY_CACHE_DIR"
            | "XIAOHU_LOGS_DIR"
            | "VICTORY_LOGS_DIR"
            | "XIAOHU_LOG_FILE"
            | "VICTORY_LOG_FILE"
            | "XIAOHU_DLSS_PATH"
            | "VICTORY_DLSS_PATH"
            | "VICTORY_STREAMLINE_DIR"
            | "XIAOHU_FSR_PATH"
            | "VICTORY_FSR_PATH"
            | "VICTORY_FSR_DIR"
            | "XIAOHU_SETTINGS_FILE"
            | "VICTORY_SETTINGS_FILE"
            | "XIAOHU_SHADER_REPLACE"
            | "VICTORY_SHADER_REPLACE"
            | "VICTORY_HOME"
            | "XIAOHU_HOME"
            | "VICTORY_MENU_PLAY"
            | "VICTORY_MENU_FILE"
            | "VICTORY_MENU_ARGS"
            | "VICTORY_MENU_CONSOLE"
            | "VICTORY_MENU_RES"
            | "VICTORY_MENU_DLSS"
            | "VICTORY_MENU_FRAMEGEN"
            | "VICTORY_MENU_FG_TYPE"
            | "VICTORY_MENU_FPS"
            | "VICTORY_MENU_RESTART"
            | "VICTORY_LAUNCHER_MODE"
            | "XIAOHU_LAUNCHER_MODE"
            | "XIAOHU_AMD_TRY_FILLED"
            | "XIAOHU_START_FILLED"
    )
}

/// Returns true when `(key, value)` matches the launcher's standard profile defaults
/// (`scripts/play-foxhound.ps1` / `scripts/play-gta6-framegen.ps1`) or a built-in
/// off/default value, so `Switches:` highlights only user-overridden or unusual switches.
fn is_launcher_profile_default(key: &str, value: &str) -> bool {
    const LAUNCHER_DEFAULTS: &[(&str, &str)] = &[
        ("VICTORY_THIN", "1"),
        ("VICTORY_JOIN_PARTS", "8"),
        ("VICTORY_RELAY", "2"),
        ("VICTORY_RELAY_COPY", "1"),
        ("VICTORY_WIDE_BACK", "1"),
        ("VICTORY_CARD_REHASH_RUNS", "1"),
        ("VICTORY_JOIN_COPIES", "1"),
        ("VICTORY_CARD_STEPS", "2"),
        ("VICTORY_CARD_AWAKE", "0"),
        ("VICTORY_CARD_BUFFERS_MIN_KB", "64"),
        ("VICTORY_INDIRECT_WINDOW", "1"),
        ("VICTORY_INDIRECT_BATCH", "2"),
        ("VICTORY_UPLOAD_AHEAD", "1"),
        ("VICTORY_SHOW_AFTER", "1"),
        ("VICTORY_MAP_THREADS", "1"),
        ("VICTORY_WC_NO_BACK", "1"),
        ("VICTORY_WC_NO_BACK_MIN_KB", "1024"),
        ("VICTORY_SOFT_VIEWS", "copies"),
        ("VICTORY_TEXTURE_POOL", "1"),
        ("VICTORY_RIPE_BLOCKS", "0"),
        ("VICTORY_TEXTURE_NO_WAIT", "1"),
        ("VICTORY_TEXTURE_CATCHUP", "0"),
        ("VICTORY_TEXTURE_STAGE_MS", "32"),
        ("VICTORY_LEVELS_ON_DEMAND", "0"),
        ("VICTORY_PRELUDE_UPLOADS", "1"),
        ("VICTORY_SHOW_NEW_LATER", "1"),
        ("VICTORY_POOL_SMALL", "1"),
        ("VICTORY_TABLED_REREAD", "1"),
        ("VICTORY_QUEUE_HOST_TEXTURES", "0"),
        ("VICTORY_HEAP_SYNC_FIRST", "1"),
        ("VICTORY_SYNC_IN_PLACE", "1"),
        ("VICTORY_SPANS_QUICK", "1"),
        ("VICTORY_SYNC_FINE", "1"),
        ("VICTORY_HEAP_SYNC_AT_SUBMIT", "1"),
        ("VICTORY_DYNAMIC_SLOTS", "393216"),
        ("VICTORY_AMBIENT", "0.8"),
        ("VICTORY_AMBIENT_AIR", "1.5"),
        ("VICTORY_AMBIENT_SPECULAR", "0"),
        ("VICTORY_EARLY_DEPTH", "1"),
        ("VICTORY_PIPELINE_BOOK", "1"),
        ("VICTORY_PIPELINE_LOWEST", "0"),
        ("VICTORY_PIPELINE_SLOW", "0"),
        ("VICTORY_SLOT_EVICT", "0"),
        ("VICTORY_HOST_TEXTURE_SWEEP", "0"),
        ("VICTORY_ALLOCATOR_TRIM", "1"),
        ("VICTORY_BUDGET_PACK", "1"),
        ("VICTORY_ALIAS_DIRECT", "1"),
        ("VICTORY_EARLY_SAVE_S", "60"),
        ("VICTORY_BVH_MISS", "1"),
        ("XIAOHU_BVH_MISS", "1"),
        ("VICTORY_NAN_SCRUB", "1"),
        ("XIAOHU_NAN_SCRUB", "1"),
        ("VICTORY_NAN_SCRUB_ONE", "7684dd778f02c82f,768b3b09838ccf17"),
        ("VICTORY_NAN_SCRUB_ONE_AS", "finite"),
        ("VICTORY_DLSSG_FIX_CONSTANTS", "1"),
        ("VICTORY_PARTLY_CLAMP", "1"),
        ("VICTORY_NEUTRAL_ALL_KINDS", "1"),
        ("VICTORY_STATE_SYNC_FIX", "1"),
        ("VICTORY_SPLIT_HEAP_SYNC", "1"),
        ("VICTORY_DESC_DEFER_CLEAR", "1"),
        ("VICTORY_KEEP_SHOWN_SAFE", "1"),
        ("VICTORY_DESC_PAGE_BOUNDARY", "1"),
        ("VICTORY_TEX_SLOT_SAFE", "1"),
        ("VICTORY_AHEAD_FINISH_SAFE", "1"),
        ("VICTORY_TEXPAR_BATCH_SAFE", "1"),
        ("VICTORY_ALIAS_CACHE_SAFE", "1"),
        ("VICTORY_RES_RETRY_TRANSIENT", "1"),
        ("VICTORY_AMBIENT_FAST", "1"),
        ("VICTORY_AMBIENT_GUARD", "1"),
        ("VICTORY_AMBIENT_AIR_ROOM", "1"),
        ("VICTORY_VEHICLE_STREAM_SAFE", "1"),
        ("VICTORY_RESIDENT_FAST", "1"),
        ("VICTORY_CACHE_DIET", "1"),
        ("VICTORY_NO_MIRROR", "1"),
        ("VICTORY_TEX_COPIES_RELEASE", "1"),
        ("VICTORY_TEXTURE_SUPERSEDED", "1"),
        ("VICTORY_LIST_FAST_V2", "1"),
        ("VICTORY_REFRESH_FAST", "1"),
        ("VICTORY_SUBMIT_STEPS_FAST", "1"),
        ("VICTORY_WIDE_FAST", "1"),
        ("VICTORY_RELAY_HITCH_FIX", "1"),
        ("VICTORY_INPUT_FAST", "1"),
        ("VICTORY_SUBMIT_HOTPATH_V2", "1"),
        ("VICTORY_LIST_WORKERS_SMART", "1"),
        ("VICTORY_HLE_FAST", "1"),
        ("VICTORY_TEX_SIMD_FAST", "1"),
        ("VICTORY_WC_STREAM_FAST", "1"),
        ("VICTORY_SENDER_FAST", "1"),
        ("VICTORY_COMPARE_FETCH_FAST", "1"),
        ("VICTORY_REMAP_FAST", "1"),
        ("VICTORY_WATCH_ASK_FAST", "1"),
        ("VICTORY_PM4_FAST", "1"),
        ("VICTORY_PSO_LOOKUP_FAST", "1"),
        ("VICTORY_INDIRECT_HEAP_FAST", "1"),
        ("VICTORY_DESC_SLOT_FAST", "1"),
        ("VICTORY_REFLEX_BOOST", "1"),
        ("VICTORY_ALIAS_CAST", "1"),
        ("VICTORY_CLAMP_AHEAD", "1"),
        ("VICTORY_HYBRID_PCORE", "fast"),
        ("VICTORY_X3D_CCD_PIN", "1"),
        ("VICTORY_SLOT_EVICT_ON_FULL", "1"),
        ("VICTORY_INDIRECT_POOL", "1"),
        ("VICTORY_RAYMISS_KEEP", "1"),
        ("VICTORY_RT_SHADOW_FIX", "1"),
        ("VICTORY_HWRT_MIN_T", "1"),
        ("XIAOHU_HWRT_MIN_T", "1"),
        ("VICTORY_HW_RT_FAST_LOAD", "1"),
        ("VICTORY_HW_RT_SKIN_SYNC", "1"),
        ("VICTORY_HW_RT_EVICT_SAFE", "1"),
        ("VICTORY_HW_RT_PERF", "1"),
        ("VICTORY_REFLECT_SHADERS", "rt"),
        ("VICTORY_EXACT64", "rt"),
        ("VICTORY_PLACED_ORDER", "1"),
        ("VICTORY_D3D12_DRED", "light"),
        ("VICTORY_SKIP_PIPELINES", "none"),
        ("VICTORY_SLOTS_TOGETHER", "1"),
        // Standard off/default values passed by scripts/run-post.ps1 or launcher
        ("XIAOHU_HW_RT", "0"),
        ("VICTORY_HW_RT", "0"),
        ("XIAOHU_SHARPENING", "off"),
        ("XIAOHU_TEXTURE_DETAIL", "full"),
        ("XIAOHU_CONTROLS", "pad"),
        ("XIAOHU_CORES", "hybrid"),
        ("XIAOHU_NO_ADVISOR", "1"),
        ("XIAOHU_NO_MODS", "1"),
        ("XIAOHU_WEATHER", "game"),
        ("VICTORY_WEATHER", "game"),
    ];
    if LAUNCHER_DEFAULTS
        .iter()
        .any(|&(k, v)| k == key && v.eq_ignore_ascii_case(value.trim()))
    {
        return true;
    }
    // Launcher per-CPU worker pool sizing (`play-gta6-framegen.ps1` / `play-foxhound.ps1`).
    if matches!(
        key,
        "VICTORY_PIPELINE_WORKERS"
            | "VICTORY_THIN_THREADS"
            | "VICTORY_UNDER_THREADS"
            | "VICTORY_LAND_THREADS"
    ) && matches!(value.trim(), "4" | "6" | "8" | "12")
    {
        return true;
    }
    false
}

/// Collects every `XIAOHU_*` / `VICTORY_*` environment variable set to a non-default
/// value that was not set by the launcher's own profile, masking any path-like value
/// as `"<path>"`.
pub fn collect_user_switches<'a>(
    env_vars: impl IntoIterator<Item = (String, String)>,
    profile_keys: &[String],
) -> Vec<(String, String)> {
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in env_vars {
        if !(k.starts_with("XIAOHU_") || k.starts_with("VICTORY_")) {
            continue;
        }
        let trimmed = v.trim();
        if trimmed.is_empty() {
            continue;
        }
        if is_internal_wiring_key(&k) {
            continue;
        }
        if profile_keys.iter().any(|pk| pk == &k) {
            continue;
        }
        if is_launcher_profile_default(&k, trimmed) {
            continue;
        }
        if k.starts_with("XIAOHU_DIAG_")
            || matches!(k.as_str(), "XIAOHU_HITCH_EXPLAIN" | "XIAOHU_REPORT_DIAGNOSTICS")
        {
            let on = xiaohu_core::switch::explicit_on(Some(trimmed.as_ref()));
            map.insert(k, u8::from(on).to_string());
        } else {
            map.insert(k.clone(), mask_path_value(&k, trimmed));
        }
    }
    map.into_iter().collect()
}

/// Reports `fg=off (frame generation needs an upscaler)` in `in effect: mode:`
/// whenever frame generation was requested (`fg != "off"`) while no layer
/// upscaler is active (`needs_upscaler`).
fn resolve_fg_in_effect(fg: String, fg_source: String, needs_upscaler: bool) -> (String, String) {
    if needs_upscaler && !fg.eq_ignore_ascii_case("off") {
        ("off".to_owned(), "frame generation needs an upscaler".to_owned())
    } else {
        (fg, fg_source)
    }
}

/// Formats `input` into the start-time `in effect:` log lines (pure, no I/O, no paths).
pub fn format_block(i: &InEffectInput) -> Vec<String> {
    let mut lines = Vec::with_capacity(11);

    // 1. Mode & presentation settings
    let mut mode_parts = vec![format!("console={} ({})", i.console, i.console_source)];
    if let Some(ref lm) = i.launcher_mode {
        mode_parts.push(format!("launcher_mode={lm} (launcher)"));
    }
    mode_parts.push(format!("output={} ({})", i.output, i.output_source));
    if !i.render.is_empty() {
        mode_parts.push(format!("render={}", i.render));
    }
    mode_parts.push(format!("upscaler={} ({})", i.upscaler, i.upscaler_source));
    mode_parts.push(format!("fg={} ({})", i.fg, i.fg_source));
    mode_parts.push(format!("fps_cap={} ({})", i.fps_cap, i.fps_cap_source));
    mode_parts.push(format!("sync_interval={} ({})", i.sync_interval, i.sync_interval_source));
    mode_parts.push(format!("tearing={}", i.tearing));
    mode_parts.push(format!("window={}", i.window));
    mode_parts.push(format!("hdr={}", i.hdr));
    lines.push(format!("in effect: mode: {}", mode_parts.join("; ")));

    // 2. Hardware ray tracing
    let mut rt_parts = vec![
        format!("asked={} ({})", if i.rt_asked { "yes" } else { "no" }, i.rt_asked_source),
        format!("in_effect={}", if i.rt_in_effect { "yes" } else { "no" }),
    ];
    if let Some(ref why) = i.rt_why_not {
        rt_parts.push(format!("why_not={why}"));
    }
    let shaders_text = match &i.rt_shaders_note {
        Some(note) => format!("{} ({note})", i.rt_shaders_active),
        None => format!("{} active / {} in folder", i.rt_shaders_active, i.rt_shaders_total),
    };
    rt_parts.push(format!("rt_shaders={shaders_text}"));
    lines.push(format!("in effect: ray_tracing: {}", rt_parts.join("; ")));

    // 3. Picture switches that change the look with ray tracing off
    if !i.picture_switches.is_empty() {
        let p: Vec<String> = i
            .picture_switches
            .iter()
            .map(|(k, v, src)| format!("{k}={v} ({src})"))
            .collect();
        lines.push(format!("in effect: picture_switches: {}", p.join("; ")));
    }

    // 4. Memory profile
    lines.push(format!(
        "in effect: memory: card_profile={} ({}); ram_16gb={} ({}); card_budget={}; stream_budget={}; card_mapped={}; pipeline_cap={}",
        i.card_profile,
        i.card_profile_source,
        if i.ram_16gb { "on" } else { "off" },
        i.ram_16gb_source,
        i.card_budget,
        i.stream_budget,
        i.card_mapped,
        i.pipeline_cap,
    ));

    // 5. Latency
    let mut lat = format!("reflex={} ({})", i.reflex, i.reflex_source);
    if let Some(fps) = i.reflex_fps_limit {
        lat.push_str(&format!("; reflex_fps_limit={fps}"));
    }
    lines.push(format!("in effect: latency: {lat}"));

    // 6. Input
    lines.push(format!(
        "in effect: input: pads={}; kbm={} ({}); adaptive_triggers={} ({})",
        i.pads, i.kbm, i.kbm_source, i.adaptive_triggers, i.adaptive_triggers_source
    ));

    // 7. Shaders
    let blobs_str = match i.blobs_at_start {
        Some(n) => n.to_string(),
        None => "unknown".to_owned(),
    };
    lines.push(format!(
        "in effect: shaders: key={}; blobs_at_start={}; cold={}",
        i.shader_key, blobs_str, i.cold_start
    ));

    // 8. Mods
    let mut mod_parts = vec![format!(
        "no_mods={} ({})",
        if i.no_mods { "on" } else { "off" },
        i.no_mods_source
    )];
    if i.mods_loaded.is_empty() {
        mod_parts.push("loaded=0".to_owned());
    } else {
        mod_parts.push(format!(
            "loaded={} ({})",
            i.mods_loaded.len(),
            i.mods_loaded.join(", ")
        ));
    }
    if let Some(ref f) = i.mfg_external_file {
        mod_parts.push(format!("mfg_unlocker={f}"));
    }
    if let Some(ref f) = i.winmm_proxy_file {
        mod_parts.push(format!("winmm_proxy={f}"));
    }
    lines.push(format!("in effect: mods: {}", mod_parts.join("; ")));

    // 9. CPU fast switches (default on, or master off / exceptions)
    if !i.cpu_fast.is_empty() {
        lines.push(format!("in effect: cpu fast: {}", i.cpu_fast));
    }

    // 9b. Weather cycle mode (`XIAOHU_WEATHER=game|varied`)
    if !i.weather.is_empty() {
        lines.push(format!("in effect: weather: {}", i.weather));
    }

    // 10. Non-default environment switches (excluding launcher profile defaults, paths masked)
    let sw_str = if i.user_switches.is_empty() {
        "none".to_owned()
    } else {
        i.user_switches
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    lines.push(format!("in effect: switches: {sw_str}"));

    // 10. Unknown settings.ini / victory-settings.txt keys
    if !i.unknown_settings.is_empty() {
        lines.push(format!(
            "in effect: unknown_settings: {}",
            i.unknown_settings.join(", ")
        ));
    }

    // 11. Title identity
    lines.push(format!(
        "in effect: title: build={}; hash={}; title_id={}",
        i.title_build, i.title_hash_prefix, i.title_id
    ));

    lines
}

fn scale_label(scale: f64) -> &'static str {
    if scale >= 0.95 {
        "native/DLAA"
    } else if scale >= 0.74 {
        "ultra quality"
    } else if scale >= 0.63 {
        "quality"
    } else if scale >= 0.54 {
        "balanced"
    } else if scale >= 0.45 {
        "performance"
    } else {
        "ultra performance"
    }
}

fn upscaler_quality_summary(console: Console, up_mode_val: &str, scale: f64) -> String {
    let native_requested = up_mode_val.eq_ignore_ascii_case("native")
        || up_mode_val.eq_ignore_ascii_case("dlaa")
        || up_mode_val.parse::<f64>().ok().is_some_and(|v| v > 0.99);
    if console == Console::SeriesS && native_requested && scale < 0.99 {
        "quality (native clamped on Series S; Series X allows native)".to_owned()
    } else if up_mode_val != "default" {
        up_mode_val.to_owned()
    } else {
        scale_label(scale).to_owned()
    }
}

/// The count [`count_blobs_ahead`] began.
static BLOB_COUNT: std::sync::Mutex<Option<std::thread::JoinHandle<usize>>> = std::sync::Mutex::new(None);

/// Counts the pipelines on disk for the start's report beside the rest of the start
/// (`XIAOHU_BLOB_COUNT_AHEAD=0`: in the report, on the main thread). It only reads. Listing the
/// folders of a long used cache takes 0.1 to 0.8 s, longer than all else of the report. To be
/// called once the title's own files are read, so that a drive with moving heads has not both to
/// do; the report waits for it, so nothing of it is left when the title starts.
pub fn count_blobs_ahead(pipelines_dir: &Path) {
    if !xiaohu_core::switch::asked_either("XIAOHU_BLOB_COUNT_AHEAD", "VICTORY_BLOB_COUNT_AHEAD")
        .unwrap_or(true)
        || only_old_blobs(pipelines_dir)
    {
        return;
    }
    let dir = pipelines_dir.to_owned();
    // Without the thread the report counts, as before.
    let count = std::thread::Builder::new()
        .name("xiaohu-blob-count".into())
        .spawn(move || xiaohu_hle::modules::d3d12x::count_blobs_in_cache(&dir))
        .ok();
    *BLOB_COUNT.lock().unwrap_or_else(|e| e.into_inner()) = count;
}

/// Whether the only pipelines on disk are in the folder of an older version (`blobs`). The first
/// use of the cache gives that one its new name, which Windows refuses while it is being listed.
fn only_old_blobs(pipelines_dir: &Path) -> bool {
    pipelines_dir.join("blobs").is_dir()
        && !std::fs::read_dir(pipelines_dir).is_ok_and(|entries| {
            entries
                .flatten()
                .any(|e| e.file_name().to_str().is_some_and(|n| n.starts_with("blobs-windows-v1-")))
        })
}

/// The pipelines on disk, from the count begun ahead where there is one.
fn blobs_on_disk(pipelines_dir: &Path) -> usize {
    let ahead = BLOB_COUNT.lock().unwrap_or_else(|e| e.into_inner()).take();
    ahead
        .and_then(|count| count.join().ok())
        .unwrap_or_else(|| xiaohu_hle::modules::d3d12x::count_blobs_in_cache(pipelines_dir))
}

fn check_preloaded_key(pipelines_dir: &Path, full_key: &str) -> bool {
    let path = pipelines_dir.join("preloaded-keys.txt");
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    text.lines()
        .any(|l| l.trim().eq_ignore_ascii_case(full_key))
}

/// Formats the `in effect: weather: ...` value from the setting's source and patch status.
pub fn format_weather_in_effect(status: crate::hooks::WeatherStatus, source: &str) -> String {
    match status {
        crate::hooks::WeatherStatus::Game => format!("game ({source})"),
        crate::hooks::WeatherStatus::StoryApplied => format!("story ({source}); hooked=yes"),
        crate::hooks::WeatherStatus::VariedApplied => format!("varied ({source}); patched=yes"),
        crate::hooks::WeatherStatus::UnsupportedBuild(mode) => {
            format!("{} asked ({source}); in_effect=game (unsupported build)", mode.as_str())
        }
        crate::hooks::WeatherStatus::Differs(mode) => {
            format!("{} asked ({source}); in_effect=game (title bytes differ)", mode.as_str())
        }
        crate::hooks::WeatherStatus::Failed(mode) => {
            format!("{} asked ({source}); in_effect=game (patch failed, reverted)", mode.as_str())
        }
    }
}

/// The upscaler that answers (`answers`: `xiaohu_gpu::dlss::upscaler`) where the
/// row says `chosen`, any but off: another stands in for one that is not there.
/// The title's own as an error, for it has neither quality nor preset of ours.
fn upscaler_in_effect(chosen: &str, answers: u32) -> Result<&'static str, String> {
    use xiaohu_gpu::dlss::{DLSS, FSR, XESS};
    match answers {
        XESS => Ok("XeSS"),
        FSR => Ok("FSR"),
        DLSS => Ok("DLSS"),
        _ => match chosen.to_ascii_lowercase().as_str() {
            "dlss" => Err("the title's own (DLSS is not there)".to_owned()),
            "fsr" => Err("the title's own (FSR is not there)".to_owned()),
            "xess" => Err("the title's own (XeSS is not there)".to_owned()),
            _ => Ok("auto"),
        },
    }
}

/// Collects all finalized startup settings and writes the `in effect:` block via `tracing::info!`.
#[allow(clippy::too_many_arguments)]
pub fn log_startup(
    console: Console,
    stream_budget: Option<u64>,
    card_budget: Option<u64>,
    hardware: Option<&HardwareSummary>,
    pipelines_dir: &Path,
    title_build: &str,
    title_hash: &str,
    title_id: &str,
    weather_status: crate::hooks::WeatherStatus,
) {
    use xiaohu_core::config::{EnvSource, env_source_any};

    let snap = xiaohu_hle::settings::snapshot();
    let get_opt = |key: &str| -> (String, String) {
        snap.get(key)
            .map(|e| (e.value.clone(), e.source.to_owned()))
            .unwrap_or_else(|| ("default".to_owned(), "default".to_owned()))
    };

    let console_str = match console {
        Console::SeriesS => "Series S".to_owned(),
        Console::SeriesX => "Series X".to_owned(),
    };
    let console_src = if env_source_any(&["VICTORY_MENU_CONSOLE"]) == EnvSource::Profile {
        "start under Wine".to_owned()
    } else if env_source_any(&["VICTORY_MENU_CONSOLE"]) != EnvSource::Default {
        "launcher".to_owned()
    } else if std::env::args().any(|a| a == "--console" || a == "--series-s") {
        "launcher / CLI".to_owned()
    } else {
        "default".to_owned()
    };
    let launcher_mode = std::env::var("XIAOHU_LAUNCHER_MODE")
        .or_else(|_| std::env::var("VICTORY_LAUNCHER_MODE"))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && !looks_like_path(s) && s.len() <= 16);

    let (output_val, output_src) = get_opt("resolution");
    let output = if output_val == "default" {
        "title default".to_owned()
    } else {
        output_val.clone()
    };

    let (up_val, up_src) = get_opt("upscaler");
    let (up_mode_val, up_mode_src) = get_opt("upscaler_mode");
    let (preset_val, preset_src) = get_opt("dlss_preset");
    let scale = xiaohu_gpu::dlss::current_scale();
    let active_preset = xiaohu_gpu::dlss::preset_label(xiaohu_gpu::dlss::active_preset());
    let upscaler = if up_val.eq_ignore_ascii_case("off") {
        "off".to_owned()
    } else {
        match upscaler_in_effect(&up_val, xiaohu_gpu::dlss::upscaler()) {
            Err(own) => own,
            Ok(kind) => {
                let quality = upscaler_quality_summary(console, &up_mode_val, scale);
                if kind == "FSR" || kind == "XeSS" {
                    format!("{kind} {quality}")
                } else {
                    let p_label = if preset_val.eq_ignore_ascii_case("auto") {
                        format!("preset {active_preset}")
                    } else {
                        format!("preset {}", preset_val.to_ascii_uppercase())
                    };
                    format!("{kind} {quality} {p_label}")
                }
            }
        }
    };
    let upscaler_source = if up_src != "default" {
        up_src
    } else if up_mode_src != "default" {
        up_mode_src
    } else if preset_src != "default" {
        preset_src
    } else {
        "default".to_owned()
    };

    let render = if !up_val.eq_ignore_ascii_case("off") {
        if let Some((w, h)) = xiaohu_hle::settings::requested_resolution() {
            let (rw, rh) = xiaohu_gpu::dlss::preview_render_size(w as i32, h as i32);
            format!("{rw}x{rh} (scale {scale:.2})")
        } else {
            format!("scale {scale:.2}")
        }
    } else {
        "native".to_owned()
    };

    let (fg_mult_val, fg_mult_src) = get_opt("frame_generation");
    let (fg_gen_val, fg_gen_src) = get_opt("frame_generator");
    let fg = if fg_mult_val.eq_ignore_ascii_case("off") || fg_mult_val == "default" {
        "off".to_owned()
    } else {
        let gen_name = match fg_gen_val.to_ascii_lowercase().as_str() {
            "dlss" => "DLSS",
            "fsr" => "FSR",
            "mvfg" => "MVFG",
            _ => match xiaohu_gpu::dlssfg::offered() {
                Ok((g, _)) => g.name(),
                Err(_) => "auto",
            },
        };
        format!("{gen_name} {fg_mult_val}")
    };
    let fg_source = if fg_mult_src != "default" {
        fg_mult_src
    } else {
        fg_gen_src
    };
    let fg_needs_upscaler = xiaohu_gpu::dlssfg::needs_upscaler()
        || (!fg.eq_ignore_ascii_case("off") && up_val.eq_ignore_ascii_case("off"));
    let (fg, fg_source) = resolve_fg_in_effect(fg, fg_source, fg_needs_upscaler);

    let (fps_val, fps_src) = get_opt("frame_rate");
    let fps_cap = if fps_val == "default" {
        "title default".to_owned()
    } else if fps_val.eq_ignore_ascii_case("uncapped") {
        "uncapped".to_owned()
    } else {
        format!("{fps_val} fps")
    };

    let (sync_val, sync_src) = get_opt("sync_interval");
    let sync_interval = if sync_val == "default" {
        "title default".to_owned()
    } else {
        sync_val
    };

    let tearing = if xiaohu_gpu::dxgi::tearing_env_disabled()
        || std::env::var("XIAOHU_NO_TEARING")
            .or_else(|_| std::env::var("VICTORY_NO_TEARING"))
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true"))
    {
        "off (environment)".to_owned()
    } else {
        "on (default)".to_owned()
    };

    let (win_val, win_src) = get_opt("display_mode");
    let window = format!("{win_val} ({win_src})");

    let hdr = if xiaohu_gpu::hdr::hdr_enabled() {
        let src = env_source_any(&["XIAOHU_HDR", "VICTORY_HDR"]).label();
        format!("asked ({src})")
    } else {
        "off (default)".to_owned()
    };

    // Hardware ray tracing (unified with post/v304 hwrt_policy)
    let (rt_opt_val, rt_opt_src) = get_opt("ray_tracing");
    let rt_decision = xiaohu_hle::hwrt_policy::decision();
    let hw_rt_env = xiaohu_shader::emit::hw_rt();
    let rt_asked = rt_decision.enabled || hw_rt_env || rt_opt_val.eq_ignore_ascii_case("on");
    let rt_asked_source = match rt_decision.source {
        xiaohu_gpu::hwrt_policy::HwRtSource::ExplicitEnv => {
            env_source_any(&["XIAOHU_HW_RT", "VICTORY_HW_RT"])
                .label()
                .to_owned()
        }
        xiaohu_gpu::hwrt_policy::HwRtSource::ExplicitIni => "F1 menu / settings.ini".to_owned(),
        xiaohu_gpu::hwrt_policy::HwRtSource::DefaultOnRtx50 => {
            "this card's default (RTX 50)".to_owned()
        }
        xiaohu_gpu::hwrt_policy::HwRtSource::DefaultDisabledBySwitch => {
            "environment (HW_RT_DEFAULT=0)".to_owned()
        }
        xiaohu_gpu::hwrt_policy::HwRtSource::DefaultOffLowVram
        | xiaohu_gpu::hwrt_policy::HwRtSource::DefaultOff => {
            if rt_opt_src != "default" {
                rt_opt_src
            } else {
                "default".to_owned()
            }
        }
    };
    let dxr_tier = xiaohu_gpu::raytracing_tier_current();
    let bvh_hooked = xiaohu_gpu::bvh::is_hooked();
    let rt_lift = xiaohu_shader::emit::hw_rt_lift();
    let (rt_in_effect, rt_why_not) = if !rt_asked {
        (false, None)
    } else if !hw_rt_env && xiaohu_gpu::gtx::rays_stay_off_here() {
        (false, Some("this card has no ray tracing of tier 1.1".to_owned()))
    } else if !hw_rt_env {
        (
            false,
            Some("set in settings.ini only (needs XIAOHU_HW_RT=1 / restart)".to_owned()),
        )
    } else if !bvh_hooked {
        (false, Some("XboxBvhBuilder hooks not installed".to_owned()))
    } else if !rt_lift {
        (false, Some("XIAOHU_HW_RT_LIFT=0 disabled RayQuery lifting".to_owned()))
    } else {
        match dxr_tier {
            Some(t) if t >= 11 => (true, None),
            Some(t) => (
                false,
                Some(format!(
                    "GPU DXR tier {} below required tier 1.1",
                    xiaohu_gpu::raytracing_tier_text(t)
                )),
            ),
            None => (true, None), // Device not queried yet; host rt::ready() will verify
        }
    };
    let sr = xiaohu_gpu::shader_replace::summary();
    let rt_shaders_note = if sr.switched_off {
        Some("off: XIAOHU_SHADER_REPLACE=0".to_owned())
    } else if !sr.folder_found {
        Some("folder not found".to_owned())
    } else if !rt_in_effect && sr.rt_total > 0 {
        Some(format!("{} in folder, skipped with RT off", sr.rt_total))
    } else {
        None
    };

    let picture_switches = xiaohu_gpu::picture_switches()
        .into_iter()
        .map(|sw| {
            let src = if sw.forced_by_rt {
                "forced by RT on".to_owned()
            } else {
                env_source_any(&[sw.env_keys.0, sw.env_keys.1])
                    .label()
                    .to_owned()
            };
            (sw.name.to_owned(), sw.value, src)
        })
        .collect();

    // Memory profile
    let (card_profile, card_profile_source) = match xiaohu_gpu::dxgi::detected_vram_tier() {
        Some((tier, _)) => {
            let src = if hardware.is_some_and(|h| h.card_8gb_forced) {
                "forced by profile (--card-8gb)"
            } else if xiaohu_gpu::dxgi::simulated_vram_mb().is_some() {
                "simulated (SIMULATE_VRAM_MB)"
            } else if xiaohu_gpu::dxgi::vram_budget_override_mb().is_some() {
                "environment (VRAM_BUDGET_MB)"
            } else {
                "card default"
            };
            let label = if hardware.is_some_and(|h| h.vram_tier == VramTier::Card8Gb) {
                "8GB"
            } else {
                tier.label()
            };
            (label.to_owned(), src.to_owned())
        }
        None => match hardware.map(|h| h.vram_tier) {
            Some(VramTier::Card8Gb) => ("8GB".to_owned(), "forced by profile".to_owned()),
            Some(VramTier::Card10Gb) => ("10GB".to_owned(), "card default".to_owned()),
            _ => ("12GB+".to_owned(), "default".to_owned()),
        },
    };
    let ram_16gb = hardware.is_some_and(|h| h.ram_16gb_on);
    let ram_16gb_source = if ram_16gb {
        if hardware.is_some_and(|h| h.ram_16gb_forced) {
            "forced by profile (--ram-16gb)".to_owned()
        } else {
            "forced by profile (<20 GB RAM)".to_owned()
        }
    } else {
        "default".to_owned()
    };
    let card_budget = if let Some(mb) = card_budget.or_else(xiaohu_gpu::cardmem::asked_budget_mb) {
        format!("{mb} MB (CLI --card-budget)")
    } else if let Some(sim_mb) = xiaohu_gpu::dxgi::simulated_vram_mb() {
        let cap_mb = xiaohu_gpu::dxgi::simulated_dxgi_budget_mb_for(sim_mb);
        let eff_mb = xiaohu_gpu::dxgi_budget_mb().map_or(cap_mb, |b| b.min(cap_mb));
        format!("{eff_mb} MB (simulated {sim_mb} MiB)")
    } else if let Some(mb) = xiaohu_gpu::dxgi::vram_budget_override_mb() {
        format!("{mb} MB (environment)")
    } else if let Some(mb) = xiaohu_gpu::dxgi_budget_mb() {
        format!("{mb} MB (DXGI)")
    } else {
        "system DXGI (default)".to_owned()
    };
    let stream_budget_str = match stream_budget {
        Some(mb) => {
            let src = env_source_any(&["XIAOHU_STREAM_BUDGET", "VICTORY_STREAM_BUDGET"]).label();
            format!("{mb} MB ({src})")
        }
        None => "title default (default)".to_owned(),
    };
    let card_mapped = xiaohu_gpu::card_mapped_path().unwrap_or_else(|| "pending".to_owned());
    let pipe_src = match env_source_any(&["XIAOHU_PIPELINE_LRU_CAP", "VICTORY_PIPELINE_LRU_CAP"]) {
        EnvSource::Default => "default",
        EnvSource::SettingsFile => "settings.ini",
        EnvSource::Profile => "forced by profile",
        EnvSource::EnvOrLauncher => {
            if std::env::var("XIAOHU_LAUNCHED_BY").as_deref() == Ok("xiaohu-launcher") {
                "launcher"
            } else {
                "environment"
            }
        }
    };
    let (_, pipeline_cap) = xiaohu_gpu::pipeline::lru_cap_status_with_source(pipe_src);

    // Latency
    let (_, reflex_opt_src) = get_opt("reflex");
    let reflex_mode = xiaohu_gpu::reflex::current_mode_name().to_owned();
    let reflex_source = if reflex_opt_src != "default" {
        reflex_opt_src
    } else {
        let boost_src = env_source_any(&["VICTORY_REFLEX_BOOST", "XIAOHU_REFLEX_BOOST"]);
        if boost_src != EnvSource::Default {
            boost_src.label().to_owned()
        } else {
            "default".to_owned()
        }
    };

    // Input
    let pads = xiaohu_hle::modules::gameinput::connected_pads_summary();
    let mnk_on = xiaohu_hle::modules::gameinput::mouse::mnk_enabled();
    let (mnk_preset_val, mnk_preset_src) = get_opt("mnk_preset");
    let kbm = if mnk_on {
        let backend = match xiaohu_hle::modules::gameinput::mouse::mnk_backend() {
            xiaohu_hle::modules::gameinput::mouse::MnkBackend::FoxHound => "FoxHound",
            xiaohu_hle::modules::gameinput::mouse::MnkBackend::Mapper => "Mapper",
            xiaohu_hle::modules::gameinput::mouse::MnkBackend::Standard => "standard",
            xiaohu_hle::modules::gameinput::mouse::MnkBackend::Off => "off",
        };
        if backend == "standard" {
            // The preset actually in effect and why: default (never chosen),
            // chosen (controls file / F1 -> Controls) or env (XIAOHU_MNK_PRESET).
            let (preset, why) = xiaohu_hle::modules::gameinput::mouse::active_preset();
            format!("on ({backend}, preset {preset}, {why})")
        } else {
            // FoxHound / Mapper read controls.txt; the preset does not apply.
            format!("on ({backend})")
        }
    } else if !matches!(mnk_preset_val.as_str(), "suggested" | "default") {
        format!("off (preset {mnk_preset_val}, {mnk_preset_src})")
    } else {
        "off".to_owned()
    };
    let (_, mnk_opt_src) = get_opt("mnk_mode");
    let kbm_source = if mnk_opt_src != "default" {
        mnk_opt_src
    } else {
        env_source_any(&["XIAOHU_CONTROLS", "VICTORY_CONTROLS", "VICTORY_MNK"])
            .label()
            .to_owned()
    };
    let (trig_val, trig_src) = get_opt("ds5_triggers");
    let adaptive_triggers_source = if trig_src != "default" {
        trig_src
    } else {
        env_source_any(&[
            "XIAOHU_DS_TRIGGERS",
            "VICTORY_DS5_TRIGGERS",
            "VICTORY_DUALSENSE_TRIGGERS",
        ])
        .label()
        .to_owned()
    };

    // Shaders
    let full_key = crate::preload::compute_shader_key(None);
    let shader_key = full_key[..full_key.len().min(16)].to_owned();
    let blobs_at_start = Some(blobs_on_disk(pipelines_dir));
    let key_recorded = check_preloaded_key(pipelines_dir, &full_key);
    let cold_start = match blobs_at_start {
        Some(0) => "yes (empty cache)".to_owned(),
        Some(_) if !key_recorded => "maybe (key not stamped yet)".to_owned(),
        _ => "no (warm cache)".to_owned(),
    };

    // Mods
    let mods = crate::mods::summary();
    let no_mods_source = env_source_any(&["XIAOHU_NO_MODS", "VICTORY_NO_MODS"])
        .label()
        .to_owned();

    // CPU fast switches: log the one-line per-switch state/source once at start,
    // and include the compact `cpu fast:` summary in the `in effect:` block.
    xiaohu_gpu::log_cpu_fast_switches();
    let cpu_fast = xiaohu_gpu::format_cpu_fast_in_effect(&xiaohu_gpu::cpu_fast_report());
    let (_, weather_src) = get_opt("weather");
    let weather = format_weather_in_effect(weather_status, &weather_src);

    // Non-default user env switches & unknown settings keys
    let profile_keys: Vec<String> = hardware
        .map(|h| h.applied_env.iter().map(|(k, _)| k.clone()).collect())
        .unwrap_or_default();
    let user_switches = collect_user_switches(std::env::vars(), &profile_keys);

    let mut unknown_settings = snap.unknown_keys;
    for k in xiaohu_core::config::startup_ignored_settings_keys() {
        if !unknown_settings.iter().any(|e| e.eq_ignore_ascii_case(&k)) {
            unknown_settings.push(k);
        }
    }

    let input = InEffectInput {
        console: console_str,
        console_source: console_src,
        launcher_mode,
        output,
        output_source: output_src,
        render,
        upscaler,
        upscaler_source,
        fg,
        fg_source,
        fps_cap,
        fps_cap_source: fps_src,
        sync_interval,
        sync_interval_source: sync_src,
        tearing,
        window,
        hdr,
        rt_asked,
        rt_asked_source,
        rt_in_effect,
        rt_why_not,
        rt_shaders_active: sr.rt_active,
        rt_shaders_total: sr.rt_total,
        rt_shaders_note,
        picture_switches,
        card_profile,
        card_profile_source,
        ram_16gb,
        ram_16gb_source,
        card_budget,
        stream_budget: stream_budget_str,
        card_mapped,
        pipeline_cap,
        reflex: reflex_mode,
        reflex_source,
        reflex_fps_limit: xiaohu_gpu::reflex::current_fps_limit(),
        pads,
        kbm,
        kbm_source,
        adaptive_triggers: trig_val,
        adaptive_triggers_source,
        shader_key,
        blobs_at_start,
        cold_start,
        no_mods: mods.no_mods,
        no_mods_source,
        mods_loaded: mods.loaded_files,
        mfg_external_file: mods.mfg_external_file,
        winmm_proxy_file: mods.winmm_proxy_file,
        cpu_fast,
        weather,
        user_switches,
        unknown_settings,
        title_build: title_build.to_owned(),
        title_hash_prefix: title_hash[..title_hash.len().min(16)].to_owned(),
        title_id: title_id.to_owned(),
    };

    for line in format_block(&input) {
        tracing::info!("{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_still_to_be_renamed_is_not_counted_ahead() {
        let dir = std::env::temp_dir().join(format!("xiaohu-old-blobs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!only_old_blobs(&dir), "no cache at all");
        std::fs::create_dir_all(dir.join("blobs")).unwrap();
        assert!(only_old_blobs(&dir));
        std::fs::create_dir_all(dir.join("blobs-windows-v1-0123-plain")).unwrap();
        assert!(!only_old_blobs(&dir));
        std::fs::remove_dir_all(dir.join("blobs")).unwrap();
        assert!(!only_old_blobs(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn path_masking_hides_windows_unix_unc_and_path_keys() {
        assert_eq!(mask_path_value("XIAOHU_CUSTOM", r"C:\Users\Alice\Desktop\test"), "<path>");
        assert_eq!(mask_path_value("XIAOHU_CUSTOM", "D:/Games/Secret/file.bin"), "<path>");
        assert_eq!(mask_path_value("XIAOHU_CUSTOM", r"\\NAS\share\mod.dll"), "<path>");
        assert_eq!(mask_path_value("XIAOHU_CUSTOM", "C:relative"), "<path>");
        assert_eq!(mask_path_value("XIAOHU_CUSTOM", "file:///C:/Users/Alice/x"), "<path>");
        assert_eq!(mask_path_value("XIAOHU_SOME_DIR", "plain_folder_name"), "<path>");
        assert_eq!(mask_path_value("VICTORY_CUSTOM_FILE", "settings.txt"), "<path>");
        assert_eq!(mask_path_value("XIAOHU_SETTINGS_INI", r"E:\vt\post\runs\r2\settings.ini"), "<path>");
        // Non-path values stay intact.
        assert_eq!(mask_path_value("XIAOHU_FRAME_RATE", "uncapped"), "uncapped");
        assert_eq!(mask_path_value("XIAOHU_HW_RT", "1"), "1");
        assert_eq!(mask_path_value("VICTORY_AMBIENT", "0.45"), "0.45");
    }

    #[test]
    fn collect_user_switches_truncates_at_a_utf8_boundary() {
        for (value, expected) in [
            ("界".repeat(22), "界".repeat(20) + "..."),
            ("a".repeat(65), "a".repeat(61) + "..."),
            ("b".repeat(64), "b".repeat(64)),
        ] {
            let env = [("XIAOHU_CUSTOM".to_owned(), value)];
            assert_eq!(collect_user_switches(env, &[]), vec![("XIAOHU_CUSTOM".to_owned(), expected)]);
        }
    }

    #[test]
    fn diagnostic_log_contains_only_effective_booleans() {
        let env = [
            ("XIAOHU_DIAG_TOPOLOGY".into(), "private-fixture".into()),
            ("XIAOHU_HITCH_EXPLAIN".into(), " YeS ".into()),
        ];
        assert_eq!(collect_user_switches(env, &[]), vec![
            ("XIAOHU_DIAG_TOPOLOGY".to_owned(), "0".to_owned()),
            ("XIAOHU_HITCH_EXPLAIN".to_owned(), "1".to_owned()),
        ]);
    }

    #[test]
    fn collect_user_switches_filters_launcher_defaults_and_masks_paths() {
        let env = vec![
            ("VICTORY_THIN".to_owned(), "1".to_owned()),
            ("VICTORY_AMBIENT".to_owned(), "0.8".to_owned()),
            ("VICTORY_AMBIENT_AIR".to_owned(), "2.0".to_owned()),
            ("XIAOHU_GAME_DIR".to_owned(), r"E:\Games\Private".to_owned()),
            ("XIAOHU_HW_RT".to_owned(), "1".to_owned()),
            (xiaohu_hle::settings::START_FILLED.to_owned(), "XIAOHU_LOG_FILE".to_owned()),
            ("XIAOHU_CUSTOM_PATH".to_owned(), r"C:\Users\Jane\foo.bin".to_owned()),
            ("XIAOHU_SETTINGS_INI".to_owned(), r"E:\vt\runs\test\settings.ini".to_owned()),
            ("XIAOHU_STREAM_BUDGET".to_owned(), "2500".to_owned()),
            ("PATH".to_owned(), r"C:\Windows".to_owned()),
        ];
        let profile = vec!["XIAOHU_STREAM_BUDGET".to_owned()];
        let got = collect_user_switches(env, &profile);
        assert_eq!(
            got,
            vec![
                ("VICTORY_AMBIENT_AIR".to_owned(), "2.0".to_owned()),
                ("XIAOHU_CUSTOM_PATH".to_owned(), "<path>".to_owned()),
                ("XIAOHU_HW_RT".to_owned(), "1".to_owned()),
                ("XIAOHU_SETTINGS_INI".to_owned(), "<path>".to_owned()),
            ]
        );
    }

    #[test]
    fn format_block_contains_all_sections_and_no_paths() {
        let input = InEffectInput {
            console: "Series S".to_owned(),
            console_source: "launcher".to_owned(),
            launcher_mode: Some("3".to_owned()),
            output: "1920x1080".to_owned(),
            output_source: "environment / launcher".to_owned(),
            render: "960x544 (scale 0.50)".to_owned(),
            upscaler: "DLSS performance preset M".to_owned(),
            upscaler_source: "environment / launcher".to_owned(),
            fg: "DLSS 2x".to_owned(),
            fg_source: "environment / launcher".to_owned(),
            fps_cap: "title default".to_owned(),
            fps_cap_source: "default".to_owned(),
            sync_interval: "title default".to_owned(),
            sync_interval_source: "default".to_owned(),
            tearing: "on (default)".to_owned(),
            window: "windowed (default)".to_owned(),
            hdr: "off (default)".to_owned(),
            rt_asked: true,
            rt_asked_source: "settings.ini".to_owned(),
            rt_in_effect: false,
            rt_why_not: Some("GPU DXR tier 1.0 below required tier 1.1".to_owned()),
            rt_shaders_active: 0,
            rt_shaders_total: 64,
            rt_shaders_note: Some("64 in folder, skipped with RT off".to_owned()),
            picture_switches: vec![
                ("ambient".to_owned(), "0.8".to_owned(), "default".to_owned()),
                ("bvh_miss".to_owned(), "on".to_owned(), "default".to_owned()),
                ("nan_scrub".to_owned(), "on".to_owned(), "default".to_owned()),
            ],
            card_profile: "12GB".to_owned(),
            card_profile_source: "card default".to_owned(),
            ram_16gb: false,
            ram_16gb_source: "default".to_owned(),
            card_budget: "11242 MB (DXGI)".to_owned(),
            stream_budget: "title default (default)".to_owned(),
            card_mapped: "GPU_UPLOAD".to_owned(),
            pipeline_cap: "off (default)".to_owned(),
            reflex: "boost".to_owned(),
            reflex_source: "environment / launcher".to_owned(),
            reflex_fps_limit: None,
            pads: "DualSense".to_owned(),
            kbm: "off".to_owned(),
            kbm_source: "default".to_owned(),
            adaptive_triggers: "off".to_owned(),
            adaptive_triggers_source: "default".to_owned(),
            shader_key: "0123456789abcdef".to_owned(),
            blobs_at_start: Some(3588),
            cold_start: "no (warm cache)".to_owned(),
            no_mods: false,
            no_mods_source: "default".to_owned(),
            mods_loaded: vec!["camera_fix.asi".to_owned()],
            mfg_external_file: None,
            winmm_proxy_file: None,
            cpu_fast: "on (default)".to_owned(),
            weather: "game (default)".to_owned(),
            user_switches: vec![
                ("XIAOHU_CUSTOM".to_owned(), "42".to_owned()),
                ("XIAOHU_MY_FILE".to_owned(), "<path>".to_owned()),
            ],
            unknown_settings: vec!["ray_traceing".to_owned()],
            title_build: "1.0.2.1".to_owned(),
            title_hash_prefix: "b99f876b74d4a77f".to_owned(),
            title_id: "7952987A".to_owned(),
        };
        let lines = format_block(&input);
        assert!(lines.iter().all(|l| l.starts_with("in effect: ")));
        let joined = lines.join("\n");
        assert!(joined.contains("console=Series S (launcher)"));
        assert!(joined.contains("launcher_mode=3 (launcher)"));
        assert!(joined.contains("asked=yes (settings.ini); in_effect=no; why_not=GPU DXR tier 1.0 below required tier 1.1"));
        assert!(joined.contains("ambient=0.8 (default)"));
        assert!(joined.contains("card_profile=12GB (card default)"));
        assert!(joined.contains("card_mapped=GPU_UPLOAD"));
        assert!(joined.contains("reflex=boost (environment / launcher)"));
        assert!(joined.contains("pads=DualSense; kbm=off (default); adaptive_triggers=off (default)"));
        assert!(joined.contains("key=0123456789abcdef; blobs_at_start=3588; cold=no (warm cache)"));
        assert!(joined.contains("loaded=1 (camera_fix.asi)"));
        assert!(joined.contains("in effect: cpu fast: on (default)"));
        assert!(joined.contains("XIAOHU_CUSTOM=42 XIAOHU_MY_FILE=<path>"));
        assert!(joined.contains("in effect: unknown_settings: ray_traceing"));
        assert!(joined.contains("build=1.0.2.1; hash=b99f876b74d4a77f; title_id=7952987A"));
        assert!(!joined.contains('\\'), "block must never contain backslashes");
    }

    #[test]
    fn format_block_shows_cpu_fast_exceptions_and_master_off() {
        let mut input = InEffectInput::default();
        input.cpu_fast = "on (default); exceptions: XIAOHU_FAST_BARRIERS=off (switch)".to_owned();
        let lines = format_block(&input);
        assert!(lines.iter().any(|l| l == "in effect: cpu fast: on (default); exceptions: XIAOHU_FAST_BARRIERS=off (switch)"));

        input.cpu_fast = "off (master off)".to_owned();
        let lines = format_block(&input);
        assert!(lines.iter().any(|l| l == "in effect: cpu fast: off (master off)"));
    }

    #[test]
    fn the_start_names_the_upscaler_that_answers_not_the_one_that_is_missing() {
        use xiaohu_gpu::dlss::{DLSS, FSR, OWN, XESS};
        for chosen in ["dlss", "DLSS", "fsr", "xess", "default"] {
            assert_eq!(upscaler_in_effect(chosen, DLSS), Ok("DLSS"), "{chosen}");
            assert_eq!(upscaler_in_effect(chosen, FSR), Ok("FSR"), "{chosen}");
            assert_eq!(upscaler_in_effect(chosen, XESS), Ok("XeSS"), "{chosen}");
        }
        // None of ours is there.
        for (chosen, name) in [("dlss", "DLSS"), ("fsr", "FSR"), ("xess", "XeSS")] {
            assert_eq!(upscaler_in_effect(chosen, OWN), Err(format!("the title's own ({name} is not there)")));
        }
        assert_eq!(upscaler_in_effect("default", OWN), Ok("auto"));
    }

    #[test]
    fn resolve_fg_in_effect_reports_stand_down_when_upscaler_is_off() {
        assert_eq!(
            resolve_fg_in_effect(
                "DLSS 2x".to_owned(),
                "environment / launcher".to_owned(),
                false,
            ),
            ("DLSS 2x".to_owned(), "environment / launcher".to_owned())
        );
        assert_eq!(
            resolve_fg_in_effect(
                "off".to_owned(),
                "default".to_owned(),
                true,
            ),
            ("off".to_owned(), "default".to_owned())
        );
        for requested in ["DLSS 2x", "FSR 2x", "MVFG 4x", "auto 2x"] {
            let (fg, src) = resolve_fg_in_effect(
                requested.to_owned(),
                "environment / launcher".to_owned(),
                true,
            );
            assert_eq!(fg, "off", "{requested}");
            assert_eq!(src, "frame generation needs an upscaler", "{requested}");
        }
    }

    #[test]
    fn format_block_shows_weather_in_effect() {
        use xiaohu_game::weather::WeatherMode;
        let mut input = InEffectInput::default();
        input.weather =
            format_weather_in_effect(crate::hooks::WeatherStatus::Game, "default");
        let lines = format_block(&input);
        assert!(lines.iter().any(|l| l == "in effect: weather: game (default)"));

        input.weather = format_weather_in_effect(
            crate::hooks::WeatherStatus::StoryApplied,
            "environment / launcher",
        );
        let lines = format_block(&input);
        assert!(
            lines
                .iter()
                .any(|l| l == "in effect: weather: story (environment / launcher); hooked=yes")
        );

        input.weather = format_weather_in_effect(
            crate::hooks::WeatherStatus::VariedApplied,
            "environment / launcher",
        );
        let lines = format_block(&input);
        assert!(
            lines
                .iter()
                .any(|l| l == "in effect: weather: varied (environment / launcher); patched=yes")
        );

        assert_eq!(
            format_weather_in_effect(
                crate::hooks::WeatherStatus::Differs(WeatherMode::Story),
                "settings.ini"
            ),
            "story asked (settings.ini); in_effect=game (title bytes differ)"
        );
        assert_eq!(
            format_weather_in_effect(
                crate::hooks::WeatherStatus::Differs(WeatherMode::Varied),
                "settings.ini"
            ),
            "varied asked (settings.ini); in_effect=game (title bytes differ)"
        );
    }

    #[test]
    fn scale_label_and_series_s_native_clamp_summary_cover_new_modes() {
        assert_eq!(scale_label(1.0), "native/DLAA");
        assert_eq!(scale_label(0.77), "ultra quality");
        assert_eq!(scale_label(2.0 / 3.0), "quality");
        assert_eq!(scale_label(0.58), "balanced");
        assert_eq!(scale_label(0.5), "performance");
        assert_eq!(scale_label(1.0 / 3.0), "ultra performance");

        let clamped = upscaler_quality_summary(Console::SeriesS, "native", 2.0 / 3.0);
        assert!(clamped.contains("quality") && clamped.contains("Series X"), "{clamped}");
        let clamped_num = upscaler_quality_summary(Console::SeriesS, "1.0", 2.0 / 3.0);
        assert!(clamped_num.contains("quality") && clamped_num.contains("Series X"), "{clamped_num}");
        assert_eq!(upscaler_quality_summary(Console::SeriesX, "native", 1.0), "native");
        assert_eq!(
            upscaler_quality_summary(Console::SeriesS, "ultra quality", 0.77),
            "ultra quality"
        );
    }
}
