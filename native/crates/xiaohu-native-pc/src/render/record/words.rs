//! What may stand in a record ([`super`]). Strangers send these files, so nothing that comes from outside goes into one: no sentence of a driver's or of
//! Windows', no name another program gave, no path, no value of a variable as somebody wrote it. It is not cleaned: there is no way for it.
//!
//! A line is a [`Said`], and that is made of words that stand in this program and of numbers alone: [`said`] takes nothing else (a `String` does not
//! compile). For what our own functions have put into a text already there is [`listed`]: each word of it is on [`WORDS`] or a number, or a "?" stands
//! there. Everything else is looked up in one of the lists here, and what is written is the list's own word.
use std::fmt::{self, Display, Formatter, LowerHex};

/// A text of a record.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(in crate::render) struct Said(String);

impl Display for Said {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Said {
    /// (For [`said`] alone.)
    pub(in crate::render) fn by_the_macro(text: fmt::Arguments<'_>) -> Said {
        Said(text.to_string())
    }

    pub(super) fn joined(all: impl IntoIterator<Item = Said>, between: &'static str) -> Said {
        Said(all.into_iter().map(|one| one.0).collect::<Vec<_>>().join(between))
    }
}

/// What may stand in a line: numbers, words of this program, and what is made of them.
pub(in crate::render) trait Ours: Display {}
macro_rules! ours {
    ($($of:ty)*) => { $(impl Ours for $of {})* };
}
ours!(u8 u16 u32 u64 u128 usize i32 i64 f32 f64 bool &'static str Said);

/// (For [`said`] alone.)
pub(in crate::render) struct Shown<T>(pub(in crate::render) T);
impl<T: Ours> Display for Shown<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.0, f)
    }
}
impl<T: Ours + LowerHex> LowerHex for Shown<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        LowerHex::fmt(&self.0, f)
    }
}

/// Whether every `{}` of a form is empty before its colon: a variable named in there would go round [`Ours`].
pub(in crate::render) const fn is_bare(form: &str) -> bool {
    let form = form.as_bytes();
    let mut i = 0;
    while i < form.len() {
        if form[i] == b'{' {
            i += 1;
            if i == form.len() || !matches!(form[i], b'{' | b'}' | b':') {
                return false;
            }
        }
        i += 1;
    }
    true
}

/// `format!` for a record: what stands in the braces is [`Ours`], or it does not compile.
macro_rules! said {
    ($form:literal $(, $what:expr)* $(,)?) => {{
        const { assert!($crate::render::record::words::is_bare($form), "a record's text names nothing in its braces") };
        $crate::render::record::words::Said::by_the_macro(format_args!($form $(, $crate::render::record::words::Shown($what))*))
    }};
}
pub(in crate::render) use said;

// ---- What our own functions say ----------------------------------------------------------------------------------------------------------

/// The words of the lines that are put together elsewhere: how far the queues are, what the card was at, its memory, its time.
const WORDS: &[&str] = &[
    "6th", "DLSS", "FSR", "HERE", "MiB", "PC", "Ray", "Reconstruction", "Windows", "XeSS", "a", "address", "addresses", "again", "alone", "an", "and", "another", "as", "at",
    "back", "barriers", "before", "begins", "begun", "behind", "beside", "between", "bright", "broken", "build", "busy", "by", "bytes", "can", "card", "card's", "clears",
    "clock", "come", "command", "commands", "compute", "copies", "could", "data", "does", "done", "draw", "draws", "each", "early", "end", "ended", "endless", "evened",
    "every", "flags", "fog", "for", "frame", "frames", "frames'", "free", "game's", "gathered", "generated", "give", "glass", "gone", "good", "granules", "graphics",
    "groups", "guides", "had", "handing", "have", "heap", "held", "how", "in", "is", "it", "its", "just", "keeps", "kind", "kinds", "lately", "later",
    "layouts", "light", "list", "lists", "marks", "mask", "memory", "mesh", "mirrored", "mirrors", "more", "moved", "moves", "ms", "much", "no", "not",
    "nothing", "now", "nowhere", "number", "of", "on", "one", "ones", "only", "op", "ops", "or", "other", "our", "out", "over", "own", "per", "picture", "pictures", "piece",
    "pieces", "pixel", "place", "play", "point's", "processor", "quad", "queue", "queues", "ray", "rays", "read", "refused", "renderer", "rows", "runtime", "samplers",
    "say", "sharpening", "shown", "signal", "size", "skin", "smoke", "somebody", "something", "sparks", "stopped", "structures", "than", "that", "the",
    "there", "these", "things", "threads", "tile", "time", "title's", "to", "under", "vertex", "views", "wait", "was", "water", "way", "were", "what",
    "which", "window", "window's", "windows", "with", "without", "work", "worked", "x", "yet",
];
/// The programs of a pipeline, by the letters in front of their hashes, and how a picture is used.
const STAGES: [&str; 4] = ["cs", "ms", "vs", "ps"];
const LAYOUTS: [&str; 5] = ["Home", "Written", "Target", "Depth", "DepthRead"];

/// A text of our own functions, word by word: one that is not on the list, and is no number and no program's hash, is a "?".
pub(in crate::render) fn listed(text: &str) -> Said {
    let mut out = String::with_capacity(text.len());
    let (mut unknown, mut before) = (false, "");
    for word in text.split_whitespace() {
        let core = word.trim_matches(['(', ')', '[', ']', '"', ',', ';', ':', '.', '|']);
        // (The number of a build of ours, as `broken.rs` writes it, and in no other place.)
        let is_build = before == "(build" && core.len() == 8 && core.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        before = word;
        let is = word.len() <= core.len() + 4 && (core.is_empty() || is_build || is_listed(core));
        if is || !unknown {
            out.push_str(if out.is_empty() { "" } else { " " });
            out.push_str(if is { word } else { "?" });
        }
        if !is && word.ends_with(';') && !out.ends_with(';') {
            out.push(';');
        }
        unknown = !is;
    }
    Said(out)
}

fn is_listed(word: &str) -> bool {
    let digits = |s: &str, most: usize| (1..=most).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    let hex = |s: &str| !s.is_empty() && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    let any_hex = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit());
    let number = |s: &str| s.split_once('.').map_or_else(|| digits(s, 12), |(whole, part)| digits(whole, 9) && digits(part, 3));
    if let Some((stage, hash)) = word.split_once('=') {
        return STAGES.contains(&stage) && hash.len() == 16 && hex(hash);
    }
    if let Some((picture, layout)) = word.split_once(':') {
        return picture.strip_prefix("tex").is_some_and(|n| digits(n, 9)) && LAYOUTS.contains(&layout);
    }
    WORDS.contains(&word)
        || number(word.strip_suffix('x').unwrap_or(word))
        || word.strip_prefix("0x").is_some_and(|n| n.len() <= 16 && any_hex(n))
        || matches!(word.len(), 16 | 32) && hex(word)
}

/// The code in an error's text: all that is kept of it.
pub(super) fn code(why: &str) -> Option<u32> {
    why.match_indices("0x").find_map(|(at, _)| {
        let digits = why.get(at + 2..at + 10)?;
        let ends = !why.as_bytes().get(at + 10).is_some_and(u8::is_ascii_hexdigit);
        (ends && digits.bytes().all(|b| b.is_ascii_hexdigit())).then(|| u32::from_str_radix(digits, 16).ok())?
    })
}

// ---- Switches and settings ---------------------------------------------------------------------------------------------------------------

/// The switches whose names a record has, without `XIAOHU_NATIVE_`. Of any other it only says how many there are.
const SWITCHES: &[&str] = &[
    "LESS_WORK",
    "FAR_RATES",
    "FASTER_RAYS",
    "LEANER_OBJECTS",
    "PC_GAP", "PC_GAP_AWAKE",
    "MENU_CARD_LINE",
    "PC_LIGHT_HALVES", "PC_LIGHT_PARTS", "PC_LONG_JOB_US", "PC_SCRIBE_LIGHT",
    "ABI_WIDE_LOADS", "ACCESS_KEYS_GUARD", "ACHIEVEMENTS", "ACH_TROPHY", "ADAPTER", "ADS_SENS", "ADVISOR", "AIM_RANGE", "AIM_VIGNETTE", "AIR_LAMPS", "AMBIENT", "AMBIENT_AIR",
    "AMBIENT_CHROMA_SCRUB", "AMBIENT_RT", "AMBIENT_SPECULAR", "ANISO", "ANISO_ALL", "ANISO_BY_CARD", "ANISO_CAP", "ANISO_CAP_MAX", "ANISO_SEEN", "ANISO_SEEN_BUT", "ANTILAG2", "ANY_CARD", "ARENA_PLACEHOLDER", "ASPECT", "ASYNC_SUBMIT", "AS_TRANSLATED", "AUDIO_FALLBACK",
    "AUDIO_HEAP_LOCK", "BAKE_FLUSH_NARROW", "BARE_VEHICLE_GUARD", "BCPACK_OLD_BC7", "BENCHMARK", "BENCHMARK_BACK", "BENCH_PART", "BINDINGS_ONLY", "BODY_BY_SCREEN", "BODY_COUNTS",
    "BODY_CROWD",
    "BODY_DETAIL", "BODY_DETAIL_SHARE", "BODY_JOINTS", "BODY_LOOKS", "BONED_THINGS", "BUILD_ID", "CACHED_LASTING_DIFF", "CACHED_LASTING_WATCH", "CACHE_DIR", "CALM_MIP", "CALM_MIP_BY", "CALM_TEXTURES", "CAPTURE", "CARD10_WHOLE", "CARD8_PICKS", "CARD8_SET", "CARD_BUDGET_MB", "CARD_BUFFERS_MIN_KB", "CARD_GUARD", "CARD_SET", "CARD_STEPS", "CARS_BY_DRAWN",
    "CBUF_DWORD", "CLASSIC", "CLASSIC_INI", "CLASSIC_LINES", "CLASSIC_PLAY", "CLASS_CONE", "CLZERO_STATS", "COMMIT", "CONSOLE", "CONTROLS", "CONTROLS_INI",
    "COPY_BARRIERS", "CORES", "CROWD_BODIES", "CROWD_BODIES_FROM", "CROWD_DENSITY", "CULL_READS", "CUTOUT_SHADOWS_NEAR", "CUTSCENE_BARS", "CUTSCENE_GATE", "CVV", "D3D12_DEBUG", "D3D12_DRED", "D3D_DEBUG", "DARKENING_STRENGTH",
    "DARK_EDGES", "DARK_TITLE", "DEAD_BY_PAGES", "DATA_DIR", "DEFLATE_BMI2", "DEFLATE_SRC", "DEPTH_ENLARGED", "DEPTH_OF_FIELD", "DIRECT_TABLES", "DISPLAY_MODE", "DISTANT_RT_SHADOWS", "DLSSG", "DLSSG_EACH",
    "DEAD_WHOLE",
    "POOL_CLEAN",
    "DLSSG_LOAD", "DLSSG_LONG", "DLSS_PATH", "DLSS_PRESET", "DRAWN_FLUSH", "DRAW_DISTANCE", "DSP_GAIN", "DSTORAGE_CACHE_GB", "DS_BT_BUFFER", "DS_HAPTICS", "DS_LIGHTBAR",
    "DS_LINK", "DS_SPEAKER", "DS_SPEAKER_GAIN_DB", "DS_SPEAKER_VOLUME", "DS_TOUCHPAD", "DS_TRIGGERS", "DS_TRIGGER_STRENGTH", "DS_TRIGGER_STRENGTH_LEFT",
    "DS_TRIGGER_STRENGTH_RIGHT", "DUALSENSE", "DXIL", "EACH", "EARLY_DEPTH", "EMBED_ACH_ICONS_DIR", "ENTRY_TYPE_GUARD", "ESTIMATE_HALF", "FASTER_RAYLESS", "ESTIMATE_SHARED", "EXPOSURE", "FARTHER", "FAR_LEAVES", "FAR_LEAVES_SHARE", "FAR_PLANTS_WAIT", "FAST_FP", "FAST_SIM", "FAST_SUN_ALPHA", "ANISO_AT_SPEED", "BODY_AT_SPEED", "PC_PUDDLE_AT_SPEED", "CARS_AT_SPEED", "PC_DAY_LAMPS_AT_SPEED", "PC_FACES_AT_SPEED", "TREES_AT_SPEED", "TREES_AT_SPEED_SHARE", "TREES_AT_SPEED_NEAR", "PC_RAY_SIMPLER_FROM", "SHADOW_SIMPLER", "SHADOW_SIMPLER_LAMPS", "SHADOW_SIMPLER_NEAR", "SHADOW_SIMPLER_SHARE", "PC_RAY_SIMPLER", "SAMPLERS", "SAMPLERS_ANISO", "SAMPLERS_CALM", "PC_SKY_SLOW", "PC_EXPOSURE_DIRECT", "PC_FACES_OFFSCREEN", "PC_FOG_DRIVE_OUTDOORS", "ANISO_SPEED_FREE", "RR_LIGHTER", "RR_OWN_LEAN", "FAST_SUN_CHEQUERED", "FEW_CORES", "FEW_CORES_SET",
    "FG_ALL_TOLD", "FG_BACKEND", "FG_COMPUTE", "FG_DIAG", "FG_EVEN", "FG_FRONT_PLAIN", "FG_HUDLESS", "FG_LIGHTER", "FG_ONE_AT_RESET", "FG_OWN_WAITS", "FG_PRESENT_APART", "FG_RECT", "FG_ROOM", "FG_SHARPEN_LAST", "FG_SLEEPS", "FG_SPREAD", "FEW_BY_FAST", "FG_READY",
    "FG_ROOM_TAKEN",
    "FG_SPARE", "FG_SPARE_BACK", "FG_TIMES", "FG_TRY", "FG_WORLD_ICONS", "FG_WORLD_ICONS_TEST", "FG_WORTH", "FIGHT_CARS", "FIGHT_CARS_DRAWS", "FINER_AT_SPEED", "FIRST_PERSON", "FIXED_ROOM_SMALL", "FLIGHT_MOUSE", "FOG_FILTER", "FOG_MARCH", "FOG_TWO_ROUNDS", "FORMS_CARD", "FORMS_EVERY", "FORMS_FROM",
    "FORMS_HEAP", "FORMS_KEEP", "FORMS_TO", "FPS60", "FPS60_CLEVER", "FPS60_RAYLESS", "FPS60_RR_RESTS", "FPS60_SHARP", "FPS60_SMALL_SOONER", "FPS60_WOULD", "FPS_LINE", "FRAME_GENERATION", "FRAME_GENERATOR", "FRAME_RATE", "FRAME_RATE_BY_SCREEN", "FRAME_WARP",
    "FRAME_WARP_MAX_DEG", "FREE_OLD_TARGETS", "FSR4_INT8", "FSR_FG_VERSION", "FSR_PATH", "FSR_REACTIVE_MASK", "FSR_VERSION", "FULLEST_HEAP_FIRST", "FULL_CARD_1440P", "FULL_POOL_GUARD", "FULL_SUN_SHADOWS", "GAME_DIR", "GAME_KEYBOARD", "GAME_LANGUAGE", "GENERIC_PADS",
    "GFX_REG_OPT", "GI_CACHE_HZ", "GI_PROBES_16", "GI_PROBES_2_LAYERS", "GI_CHECK_HZ", "GI_CONSOLE_PACE", "GI_HALF_GATHER", "GI_HALF_GATHER_RAYLESS", "GI_SURFACE_CELLS", "GLASS_SEES", "GPU_UPLOAD", "GRASS_LOOK", "GRASS_NEAR", "GRASS_NEAR_METRES", "GROUND_PLANTS", "GROUP_VOTE", "GUARDED_SELECTS", "HALF_SUN_SHADOWS", "HAPTICS_GAIN_DB", "HAPTICS_LOG", "HDR", "HDR_MAX_NITS", "HDR_MIN_NITS",
    "HDR_PAPER_WHITE", "HEAT_HAZE", "HID_PADS", "HOME", "HOST_FLOAT", "HUD_PLACEMENT", "HUD_SCALE", "HUD_SIDE", "IDLE_TARGETS_BESIDE", "IME_ENGLISH", "IMPOSTER_SHADOWS_NEAR", "IMPULSE_GAIN", "IMPULSE_TEST",
    "IMPULSE_TRIGGERS", "IMPULSE_WHEELS", "INDIRECT_BATCH", "INPLACE_VIEW", "INPUT_SCRIPT", "KEEP_LIGHT_GRIDS", "JOIN_PARTS", "KEEP_AWAKE", "KEEP_GRAPHICS_PIPELINES", "KEPT_GIVE_WAY", "KEPT_TIGHT",
    "KEY_PLACES", "KEY_STICK_MENU", "KIND", "LAMPS_BY_SETTING", "LAMPS_NOT_BY_CLASSIC", "LAMP_STRUCTURES", "LANGUAGE", "LATEWARP", "LATE_TWINS", "LEAD_EARLY", "LEAD_LEAN", "LEAD_LIMIT", "LEAD_PICTURES", "LEAVES", "LEAVE_OUT",
    "LANE_STEER_SKIP", "LENS_FLARE", "LICM_CBUF", "LIMIT_AT_TICK", "LIST", "LIVE_MIP_BIAS", "LMB_MELEE", "LOG", "LOGS_MB", "LOG_FILE", "LOG_FRAME_TIMES", "LOOP_ALIKE", "LOOP_REPORT", "MAP_DRAG_INVERT",
    "MAP_DRAG_SENS", "MEMORY_AGAIN", "MEMORY_BLAME", "MEMORY_WORKERS", "MENU_CONSOLE", "MENU_DLSS", "MENU_FG_TYPE", "MENU_FPS", "MENU_FRAMEGEN",
    "MENU_GRAPHS", "MENU_LAYOUT", "MENU_MOUSE", "MENU_PRESET", "MENU_RES", "MENU_RT", "MENU_S_RES", "MESH_EDGE_FLAGS", "MESH_EXACT", "MINIMISED_FPS",
    "MIP_BIAS", "MIRROR_AMBIENT", "MNK", "MNK_BINDINGS", "MODS", "MOUSE_CAMERA", "MOUSE_CAMERA_SMOOTH_MS", "MOUSE_CAPTURE", "MOUSE_INVERT_Y", "MOUSE_LINEAR_LOOK",
    "MOUSE_RAW_THREAD", "MOUSE_SENS", "MOVIE_GATE", "MOVREL_WATERFALL", "MVFG_FEWER_PASSES", "MVFG_FINE", "MVFG_MENDS", "MVFG_NO_CLEAR", "MVFG_OFF", "MVFG_SHOTS", "MVFG_SHOTS_TWIN", "NARROW_BARRIERS", "NARROW_INTERFACE",
    "NATIVE_MOUSE", "NEURAL_FORECAST", "NGX_PRIORITY", "NO_ADVISOR", "NO_AIM_VIGNETTE", "NO_DOF", "NO_FILM_GRAIN", "NO_HEAT_HAZE", "NO_IMPOSTER_SHADOWS", "NO_LENS_FLARE", "NO_MODS", "NO_PADS",
    "NO_SCREEN_GRADIENT", "NO_SCREEN_OVERLAY", "NO_TEARING", "NO_VIGNETTE", "NR_PASSES", "NR_SECONDS", "NR_WINDOW", "NR_WORK", "OPTIMISED", "OPT_MORE", "OPUS_SRC", "OPUS_FAST",
    "OUTPUT", "OVER_60", "PACE", "PACK_TABLES", "PAD_BUTTONS", "PAD_EFFECTS_LOG", "PAD_FOCUS_ONLY", "PAD_HOTKEYS", "PAD_LOG", "PAD_SECONDS", "PAD_WRITES_WAIT", "PAINTED_EVERY",
    "PAIRED_LANE_READS", "PAIR_PACK", "PANEL_COLOR", "PANEL_CORNER", "PANEL_COST", "PANEL_CPU", "PANEL_FPS", "PANEL_GAME", "PANEL_GPU", "PANEL_GPU_TEMP",
    "PANEL_GRAPHS", "PANEL_MEMORY", "PANEL_OPACITY", "PANEL_PICTURE", "PANEL_SCALE", "PANEL_SEE", "PANEL_SMALL_DETAIL", "PANEL_SPECS", "PARACHUTE_GUARD",
    "PART", "PATCH_CLZERO", "PAUSE_BARS", "PAUSE_ENTRIES", "PAUSE_IDLE_SECS", "PE_STRICT_BOUNDS", "PC_RESET_GATHERS", "PC_START_ROWS_WAIT", "PC_CASCADE_REST", "PC_CASCADE_REST_FAST", "PC_CASCADE_REST_STILL", "PC_CASCADE_REST_STILL_PX", "PC_CASCADE_SPEED", "PC_CASCADE_SPEED_PX", "PC_CASCADE_RAYS_REST", "PC_CENSUS", "PC_CHANGED_BYTES", "PC_CLEAR_VALUES", "PC_CONSOLE_ONLY", "PC_CONTROLS", "PC_CORONAS_BATCH", "PC_DISCARDS", "PC_BACKDROP_NEAR", "PC_ASIDE_INLINE",
    "PC_EXACT_WAITS", "PC_FAST_CORES", "PC_FEWER_CHANGES", "PC_FEW_AWAKE", "PC_FEW_AWAKE_MOST", "PC_FEW_LOOK", "PC_FILES", "PC_FILES_RANDOM", "PC_FOG_REST", "PC_FOG_REST_RAYLESS", "PC_FOG_DRIVE", "PC_FOG_DAY_REST", "PC_FOG_CARRY_FAST", "PC_FOG_NATIVE_CAP", "PC_GATHER_REST", "PC_GATHER_REST_RR", "PC_FRAME_HEAP_FAST", "PC_HEAP_CHECK", "PC_HITS_REST", "PC_INSTANCE_BATCH", "PC_JOB_LOOK", "PC_JOB_ORDER", "PC_JOBS_AHEAD", "PC_KEEP_YIELD", "PC_LARGE_RESERVE", "PC_LOCK_LOOP", "PC_LONG_FRAME_STAGES", "PC_LOOK_FREE", "PC_MIRROR_REST", "PC_MIRROR_REST_RAYLESS", "PC_MIRROR_TARGETS_AHEAD", "PC_MPMC_PAUSE", "PC_NOREBAR_WINDOW", "PC_NOTHING", "PC_EMPTY_MESH", "PC_FEWER_LOCKS", "PC_FULL_PC", "PC_FAR_BEAT", "PC_FAR_LIT", "PC_PIPELINES_BY_PLACE", "PC_FEWER_LAMP_MAPS", "PC_GATHER_REST_RAYLESS", "PC_PROBES_SLOW", "ESTIMATE_REST", "PC_PROBES_A_SECOND", "PC_HISTORY_REST", "PC_FRAME_HEAP_PLAIN", "ESTIMATE_HIER", "ESTIMATE_RAISE_FAST",
    "PC_ONE_WAIT", "PC_PACE_SLEEPS", "PC_PARTS", "PC_PARTS_CARD", "PC_PIECES_AFTER_LOSS", "PC_PORTER", "PC_POST_REST", "PC_PROBE_REST", "PC_GI_CHECK_REST", "PC_QUEUE_TURN", "PC_RAY_AHEAD", "PC_RAY_GATHER", "PC_RAY_REST", "PC_RECORDING_BLOCKS", "PC_RENDER_AGAIN", "PC_RENDER_AHEAD_COMPLETE", "PC_RENDER_AHEAD_STAYS", "PC_RENDER_BUFFER_HEAP",
    "PC_NARROW_CASTS", "PC_LAYOUT_LEDGER",
    "PC_FEWER_CLOCKS",
    "PC_TWIN_PLANES", "PC_TWIN_ANEW", "PC_MASKS_WHOLE", "PC_TWIN_PLANES_LATE", "PC_ROWS_LEDGER",
    "PC_WRITTEN_LATE", "PC_WRITTEN_NAMED", "PC_GAPS", "PC_RENDER_NAMED", "PC_DELAY", "LEAD_STANDS", "LEAD_GAPS", "LEAD_GUARD", "REFLEX_MIN_QUEUE",
    "REFLEX_UNMARKED", "REFLEX_QUEUES", "REFLEX_FRAMES",
    "PC_RENDER_CACHED_CHECK", "PC_RENDER_COMPILE", "PC_RENDER_DEFER", "PC_RENDER_EVERY", "PC_RENDER_GPU_UPLOAD", "PC_RENDER_KEEP", "PC_RENDER_LABELS", "PC_RENDER_LATE_FILES",
    "PC_RENDER_LATE_FRAMES", "PC_RENDER_LEARN", "PC_RENDER_LOOK", "PC_RENDER_LOOKS", "PC_RENDER_NEAR", "PC_RENDER_NEAR_WRITTEN", "PC_RENDER_OWN_DRAWN", "PC_RENDER_PACK", "PC_RENDER_PIPELINES",
    "PC_RENDER_PREPARE", "PC_RENDER_RAYS", "REFLEX_SLEEP_GUARD", "PC_RENDER_RAY_SHADOWS_AHEAD", "PC_RENDER_SINGLE_TARGET", "PC_RENDER_SPACE", "PC_RENDER_SWAP", "PC_RENDER_TIMES", "PC_RENDER_TIMES_NAMED", "PC_RENDER_TIMES_PARTS", "PC_RENDER_TOP_BUILD",
    "PC_RENDER_TRY", "PC_RENDER_TRY_FROM", "PC_RENDER_TRY_LIBRARY", "PC_RENDER_TRY_MOST", "PC_RENDER_TRY_PART", "PC_RENDER_TRY_WAITS", "PC_RENDER_WAIT",
    "PC_RENDER_WATCH", "PC_RINGS", "PC_ROWS_ASKED", "PC_ROWS_NET", "PC_SCALE", "PC_SCRIBE", "PC_SECONDS_BACK", "PC_SECONDS_LOW", "PC_SKY_REST", "PC_SMOKE_LIGHT", "PC_REST_TURN", "PC_REST_SLOW", "PC_REST_BY_ROOMS", "PC_SORTS_REST", "PC_SOUND_RECORD", "PC_STEADY_SUN_SHADOWS", "PC_SUN_EVERY_OTHER", "PC_SUN_CHEQUERED_LEAN", "PC_SUN_TILED_QUEUE", "PC_MATERIAL_MASKS_LEAN", "PC_PROJ_DECAL_FAST", "PC_EMPTY_DRAW", "PC_TEXTURE_WAITS", "PC_THREAD_TIMES", "PC_WAITS_BUT_TARGETS", "PC_WAITS_SPARED", "PC_WAKES", "PC_WATER_REST", "PC_WAVE_REST", "PC_WORLD_JOBS",
    "PC_REST_SLOW_LESS",
    "PC_REST_SLOW_EVEN",
    "PERF_OVERLAY", "PHONE_PHOTOS", "PHOTO_CAMERA_CHECK", "PHOTO_FLASH", "PHOTO_KEY", "PHOTO_MODE", "PHOTO_TEST", "PIPELINE_CACHE_DIR", "PIPELINE_RELEASE", "PIPELINE_WORKERS", "PLACED_FILLS", "PLAY_WHEN_USUAL", "POOL_PAGES", "PORT_CONSTANTS",
    "POSTFX_GRID", "POSTFX_GUIDE", "POSTFX_SAVED", "PRELOAD_JOBS", "PREPARED_SOONER", "PRETEND_RAM_MB", "PROBE_NEUTRAL", "PROCESS_PRIORITY", "PROFILE", "PROFILE_TRAIN", "PROMPTS",
    "PS_CREATE_SELECT", "QUAD", "QUICKER_CONTROLS", "RADEON_BROKEN_POINTS", "RADEON_CABLES", "RADEON_CABLES_ALL", "RADEON_CABLES_DRAIN", "RADEON_COMPILER_GUARD", "RADEON_CURES", "RADEON_FSR31_DEFAULT", "RADEON_GATHERS", "RADEON_GLASS", "RADEON_JOINS",
    "RADEON_KEEPS_HEAPS", "RADEON_KEPT", "RADEON_KILLS_GO_ON", "RADEON_LEAVE_OUT", "RADEON_LONGER", "RADEON_MESH", "RADEON_NO_BOXES", "RADEON_OWN", "RADEON_PIECES_ALL", "RADEON_PLANTS", "RADEON_QUICK", "RADEON_SKIP_SEATS", "RADEON_TAILS", "RADEON_TEST", "RADEON_UNBUILT", "RADEON_WAVES", "RADEON_WRAPS", "RAIN_FIX",
    "RADEON_BUILDS", "RADEON_CARRY_QUEUE",
    "RADEON_FILES_WATCH",
    "RAIN_RANGE", "RAM_TRIM", "RATE_PROBE", "RAW_BY", "RAYLESS_PROBES", "RAYLESS_SMALL", "RAYS_READY", "RAY_BENCH_SMALL", "RAY_BLOCK_KB", "RAY_JOBS", "RAY_LIST_SHORT", "RAY_NORMALS", "RAY_REFIT_SUBMITTED", "RAY_SIZES_KEPT", "RAY_TRACING", "RAY_UNPACK_ONCE", "REAL_GAME_TIME", "RECORD", "RECORDING_THREADS", "RECORD_GUARD", "RECORD_SIDE", "RECT_SKIP", "REFLECT_ROOM", "REFLECT_SKY", "REFLEX", "REFLEX_OWN_LEAD", "RELAY",
    "RESIDENCY_RANK", "RESOLUTION", "ROAD_SHARP_TIGHT", "ROOM_CONTRAST", "ROOM_SHINE", "ROOT_CONSTANTS", "ROOT_LISTS", "RR", "RRB", "RR_AT_START", "RR_HOLD_SPARKS", "RR_KEEP_FILTERS", "RR_OWN_NUMBERS", "RR_PRESET", "RR_RAW", "RR_RAW_NO_SPARK_MASK", "RR_RAW_SOFT_MASK", "RR_RAYS", "RR_ROUGH_NEAR", "RR_SSS_GUIDE", "RT_STAYS_MAPPED", "RX9000_HITS", "RX9000_INPUTS", "RX9000_NOTHING", "RX9000_PIECES",
    "RX9000_PLACES", "RX9000_RECORD", "RX9000_UNBUILT", "SAFE_START", "TRY_CHOICES", "SAMPLER_PLACES",
    "SAVE_BACKUP", "SAVE_WAIT", "SAY_LAMP_RAYS", "SCENE", "SCENE_END", "SCENE_SHOTS", "SCREENSHOT_DIR", "SCREEN_OVERLAY", "SCRIPT_NULL", "SCRIPT_RATE_REAL", "SDL_PATH", "SECOND_QUEUE",
    "SHADER_LOOP_LIMIT", "SHADER_NONUNIFORM_HELPER", "SHADER_OPT", "SHADER_SAVE", "SHADOW_LIFT", "SHADOW_LIFT_KEEPS_BLACK", "SHARPENER", "SHARPENING", "SHARPEN_LAST", "SHINE_ONCE", "SHORT_STEPS", "SIX_AS_FOUR", "SIZE", "SKIN_CODE", "SKIP_BINK", "SKIP_HIDDEN", "SKIP_HIDDEN_PLANTS",
    "RADEON_NEIGHBOURS",
    "SKIP_INTRO", "SKIP_START", "SKIP_TITLE_ASSERTS", "SKIP_UNFILLED_MOVE", "SMALL_CARD", "SMALL_MESHLETS", "SMALL_MESHLETS_PX", "SMALL_PC", "SMEM_VEC", "SOFT_VIEWS", "SOUND_TILES", "SOUND_QUIET_COUNT", "STACKS", "STALE_JOB_GUARD",
    "STREAMLINE_DIR", "STREAMLINE_LOG", "STREAM_BUDGET_MB", "STREAM_STOP_GUARD", "STRETCH", "STRUCTURE_WAITS", "SUBRENDER_WORKERS", "SUN_RAYS_NOT_BY_CLASSIC", "SUN_SHADOWS_UNPAIRED", "SUN_TILE_BITS", "SUPERSAMPLING", "SUPERSAMPLING_MAX",
    "SUPERSAMPLING_STREAMLINE", "TEARING", "TEXSPK_PASS_MS", "TEXTURE_DETAIL", "TEXTURE_HOST_BY_RULE", "TEXTURE_HOST_LONGER", "TEXTURE_NO_WAIT", "TEXTURE_QUALITY", "TEXTURE_ROOM_PERCENT", "THIN",
    "TILES_CODE", "TIMER_CARRY", "TITLE_DENOISERS", "TITLE_ENDS", "TITLE_PRIORITIES", "TITLE_PRIORITY_MAX", "TRACE_FOV", "TRACY_FINE", "TRACY_WAIT", "TRAFFIC_DENSITY", "TREE_FADE", "TROPHIES",
    "TROPHY_NOTICE", "TROPHY_PLACE", "TROPHY_SAMPLE", "TROPHY_SIZE", "TROPHY_VOLUME", "TUNE_AT_START", "TUNE_KNOWS", "TUNE_STEPS", "UI_PCT", "UI_PLANE_4K", "UPSCALER", "UPSCALER_SCALE", "USUAL_LIST",
    "VEHICLE_AUTO_CENTER", "VIEW_HEAP_SIZE", "VIGNETTE", "VISE", "VISE_DIR", "VISE_INPUT", "VOLUMES_STAY", "VSYNC", "WAIT_EVENTS", "WAIT_TPAUSE", "WALK_KEY", "WALK_SCALE", "WARP", "WATER_FILTER", "WATER_LIGHT",
    "WAVE_UNIFORM_OPT", "WC_NO_BACK", "WEATHER", "WEATHER_FIX", "WHAT_LIMITS_FPS", "WHEEL_HOLD", "WHEEL_SCROLL_INVERT", "WHEEL_SENS", "WIDE_LOADS",
    "XBOX_GUN_IMPULSE", "XESS_PATH", "XINPUT_BESIDE",
    "CARD_LINE",
    // (New with 4.2.)
    "ANTILAG2_FG", "DRIVER_EFFICIENCY", "PC_RENDER_FOG_DOTS_EARLY", "RT_LOW_CORNER_ROOM", "VIEWS_RACE_FIX",
    "TEST_STRANDS",
    "RADEON_PEOPLE",
    "HANDHELD",
    "AUTO_TEXTURE_STEP", "BLAS_REFIT_CACHE", "CACHE_SETTLE", "EARLY_FLUSH", "ESTIMATE_SKIP_GATHER_MORE", "FADE_IN", "FAST_SHARED_PAGES",
    "FILES_ZERO_PAST_EOF", "HOTSPOT_AVX2_SCAN", "HOTSPOT_DIV4", "LIGHT_PROBES_LOOP", "LONG_NOISE", "PARTS_GUARD", "REBIND_PANEL_KEYS",
    "REFLEX_LEAD", "RR_SKIN_PER_PICTURE", "RR_WATER_RESOLVE", "RAY_STILL_TRACED", "RT_BUDGET_500MB", "RT_SMALL_FILES",
    "RT_EMPTY_FAR", "SAVES_BROKEN_KEEP", "SHADER_LOOP_LEAVE",
    "SOUND_51_BEHIND", "SOUND_BACK", "SOUND_NOT_ON_PAD", "STREAMED_KEPT_LRU", "STREAMLINE_OWN_LEAD",
    "SLFG_DELAYED_RELEASE", "TASKS_END_LOCK", "TASKS_END_WAKE", "TEST_PART",
    "VRAM_GUARD", "VRAM_RESERVE", "WATER_CLOCK", "WINDOW_KEEP_SCREEN",
    "SHOWN_IN_ONE",
    // (These were read by the game and missing here until 4.1.3. The test below asks for every name the sources read.)
    "AGILITY", "AIM_RECOVER", "BACKGROUND_FPS", "CALLHOOK_ALIGN", "CARD_AWAKE", "CULL_AREA", "CVV_OOM_RETRY", "DLSS_CLEAN_INPUTS", "DLSS_JITTER",
    "DLSS_LIGHTER", "DLSS_MIN_PHASES", "DLSS_MODEL_BY_CARD", "DLSS_SDK_PRESET", "DRIVER_THREADS", "DRIVER_THREADS_ASIDE", "FLIP_TRACKER_ASIDE", "EARLY_TEXTURE_RANK", "FENCE_RETRY", "FETCH_BACK", "FG_BY_COUNT",
    "FG_FIT_SCREEN", "FG_KEEP_FULL", "FG_PASS", "FG_RESETS", "FG_SHOW", "FIRST_MOVE", "FLARE_FLOOR", "FP_CYCLE_EXIT", "FOUR_THREAD_WORKERS", "FREE_DEAD_FRAMES",
    "FREE_DEAD_TARGETS", "FSR_FG_SAFE", "FSR_NIGHT_SHADOWS", "FSR_NO_EARLIER_DEPTH", "FSR_SHOTS", "FSR_WIDE_SHADOWS", "HAIR_SUN_SHADOWS", "HDR_SHADOW_LIFT", "KEPT_TEXTURES_MB", "LEAD", "LEAD_DEPTH", "LEAD_GROWS",
    "HOST_CACHE_EASED",
    "HDR_FOLLOWS",
    "PC_OWN_CORE", "PC_LOOK_RESTS",
    "PC_BEHIND_ELSEWHERE",
    "LEVEL_BIAS_RESTS", "LIGHT_FORMS", "MENU_KEY", "MESH_TRIM", "PC_CAPTURE_ASYNC", "PC_FILES_HEAP_MEND", "PC_JOB_TAIL",
    "PC_BESIDE_YIELDS", "BESIDE_FIRST",
    "PC_DRAW_FAST", "PC_LONG_FRAME_ALL", "PC_LONG_FRAME_MORE", "PC_READS_WAITS",
    "PC_LOST_PIPELINES", "PC_MORE_PROGRAMS", "PC_PIECES_STAY", "PC_PIPELINE_THREADS", "PC_RENDER_AHEAD_FULL", "PC_RENDER_AHEAD_OWN", "PC_RENDER_BESIDE", "PC_RENDER_DRAIN",
    "PC_RENDER_LET_GO", "PC_RENDER_MET_AHEAD", "PC_RENDER_MIRRORS_AHEAD", "PC_RENDER_RELATIVES", "PC_RENDER_RESET_ROOM", "PC_RENDER_START_MOST",
    "PC_RING_BLOCKS", "PC_SAME_VIEWS", "PC_SAMPLER_CLAMP", "PC_SECONDS_HURRY", "PC_SECONDS_NONE", "PC_SHORT_FIRST", "PC_SHORT_JOBS_FIRST", "PC_SHORT_TEXTURE_LISTS", "PC_SOFT_MEMORY",
    "PC_JOB_SLEEP_SMALL",
    "PACE_HOLDS",
    "PC_HOT_LOOPS", "PC_USED_COUNTS",
    "PC_HIDDEN_WIDE", "PC_HIDDEN_CHECK", "PC_HIDDEN_EIGHT", "PC_EMPTY_EFFECTS", "PC_ENLARGED_REST", "PC_ENLARGED_WHOLE", "PC_LAMP_MAPS_WHOLE", "PC_TABLES_REST", "AFTER_PICTURE", "PC_WRITES_THROUGH", "PC_NOTED_SLOTS",
    "PC_TABLE_PIECES", "PHONE_LIGHT", "QUEUE_RETRY", "READS_BURST", "READS_NO_STARVE", "SCRIPT_RATE", "SECOND_QUEUE_FEWER", "SECOND_QUEUE_WITHOUT", "SKY_LIGHT", "SL_REFUSED_ONCE", "SMALL_CARD_FLOOR",
    "SECOND_QUEUE_LISTS_GO_ON", "SECOND_QUEUE_BY_ITSELF", "PC_LISTS_OVER_NOTES",
    "SECOND_QUEUE_WATER_STAYS", "SECOND_QUEUE_MORE", "SECOND_QUEUE_MORE_4", "SECOND_QUEUE_MORE_8", "SECOND_QUEUE_MORE_200", "SECOND_QUEUE_MORE_8000", "SECOND_QUEUE_MORE_400", "SECOND_QUEUE_MORE_ANY_CARD", "SECOND_QUEUE_FACES", "SECOND_QUEUE_FEW", "SECOND_QUEUE_FOR", "SECOND_QUEUE_RANK", "PC_REST_WALK", "PC_REST_WALK_EDGE",
    "PC_REST_LEAN",
    "SECOND_QUEUE_BY_CORES", "SECOND_QUEUE_SIX_CORES", "SECOND_QUEUE_CPU_GUARD",
    "SOUND_APART", "SOUND_ONCE", "OPUS_FOR_AVX2", "STALE_RESCUE", "STREAM_THREAD_NORMAL", "STRETCH_FINITE", "SUBRENDER_BY_FAST", "SUN_SHADOW_LAYERS", "TEXTURES_RANK", "THREADS_OF_PROCESS",
    "VRAM_HEADROOM", "WATER_GLASS", "WHOLE_SUN_RAYS", "WIDE_PAIRS", "WORK_SPLIT_BUFFERS",
    "SPACE_PACED_FREE", "SPACE_HEAPS_OUTSIDE", "SPACE_FILL_FIRST", "SOUND_GENTLE",
    "WINDOW_FITS",
    "EIGHT_AS_FOUR",
    "SHADOW_SHARPNESS",
    "LAMP_MAPS",
    "SHARP_SHADOWS",
    "PC_UNPACK_COST", "PC_AHEAD_MEASURE",
    "FINE_HAIR",
    "CALM_REFLECTIONS",
    "RAY_WATCH",
    "RT_FASTER",
    "RT_OFF_LOOK",
    "LIGHT_BEHIND",
    "RAYLESS_LIGHT", "RAYLESS_LEAN", "SKY_GUARD", "SKY_SHADE", "SKY_SHADE_STRENGTH", "ROOM_BY_SIGHT", "LOCAL_COVER",
    "ROOM_GRAINS",
    "ESTIMATE_QUICK",
    "RADEON_UNBOUND", "XMA_FAST",
    "RTX50_SKIP_BROKEN_GLASS",
    "KEEP_SMALL_STREAMS",
    "EXTRA_CRASH_GUARDS", "MODS_SMART_ORDER", "MODS_CONTROLS", "MODS_HELPERS", "RAISE_VEHICLE_POOLS", "MODS_REFUSE", "FULL_PICTURE_SWAPCHAIN",
    "PICTURE_GRADE", "CONTRAST", "SATURATION", "HIGHLIGHTS", "SHADOWS",
    "R3_HOLD_MS", "R3_LOG", "STICKS", "UI_CRISP",
    "MAP_MARKERS", "EXIT_GAME", "DISPLAY",
    "PRESENT_HOOK_CARE", "PRESENT_QUEUE_LAST",
    "MOD_TEXTURES", "MOD_TEXTURES_PACKAGES", "MOD_TEXTURES_OTHER_POOLS",
    "EMPTY_DRAWS",
    "THREADS_READ_BEFORE",
    "PIPELINE_BLOB_GUARD",
    "SPACE_ZERO_COPY",
    "CRAWL_STRAYED_GUARD",
    "CRAWL_WELL_GUARD",
    "BOOKS_APART", "BOOKS_PORTIONS", "COARSER_FROM_CARD", "FILES_CENSUS", "KEPT_COMES_BACK",
    "TEXTURES_AHEAD", "TEXTURES_AHEAD_DIR", "TEXTURES_AHEAD_FILL",
    "TEN_GB_SAVES", "TEXTURE_HEAT",
    "RAYS_WAIT",
    "RAY_BENCH_SHRINK",
    "TEXTURES_AHEAD_PAST",
    "SHARP_AT_SPEED",
    "FAR_DETAIL", "TREE_CHANGE", "TREE_GAP", "TREE_REACH", "TREE_DISTANCE", "MODEL_DETAIL", "NEAR_BUILDINGS", "PEOPLE_DETAIL", "LOD_GRADIENT",
    "TEXTURES_AT_SPEED",
    "BENCH_DRIVING",
    "LISTS_OF_RETURNS", "MANY_DOORS", "SOUND_EFFECTS",
    "WRITTEN_PARTS",
    "RENDER_APART",
    "TITLE_IN_PLACE",
    "PC_BARRIERS_IN_PLACE", "PC_FAST_STAGE", "PC_FAST_TABLES", "PC_PROGRAM_BOOK", "PC_RECORDER_V2", "PC_VIEWS_V2", "PC_WARM_WAKES", "PC_WARM_WAKES_GLANCES", "PC_JOB_WAKE_GRADED",
    "TEXTURES_LEAVE",
    "EIGHT_GB_MODE",
    "TEXTURES_AHEAD_WHOLE", "TEXTURES_AHEAD_WHY",
    "FAULT_GUARD", "FAULT_GUARD_SKIP", "CLOCK_GUARD",
    "TEXTURES_AHEAD_RPF",
    "TEXTURES_AHEAD_PACKED",
    "RPF_RAM_MB",
    "ARCHIVES_ASKED",
    "ARCHIVES_LIST",
    "RAY_NEW_FILES_CAP",
    "READS_BATCH",
    "CHOSEN",
    "MAKE_AGAIN",
    "PC_REST_DRIVE",
    "FIVE_RECORDERS",
    "SCRIPT_TIME", "SCRIPT_TIME_WITHOUT",
    "PC_COMPUTE_WAITS", "PC_RAY_BUILDS_FAST",
    "PC_SLOT_INDEX", "PC_TEX_SHARD", "SHADER_KIN", "PC_AVX512",
    "CRISP_SHADOWS", "SUN_SHADOW_DETAIL", "SUN_SHADOW_REACH", "SUN_SHADOW_CHEQUERED", "SUN_SHADOW_BUBBLE", "STEADY_INDIRECT_LIGHT", "SUN_BIAS_HIGH",
    "ASTRAY_UPLOAD", "CHILD_PART_GUARD", "COMPILED_READ_ONLY", "DRAWN_STEPS", "FINER_GLIDE", "JUNCTION_GUARD", "KEEP_REFLECTION_DEPTH", "KEPT_BY_ROOM",
    "PREPARE_STOP_REFUSED", "RADEON_HOLD_FREED", "RADEON_LAMPS_CAP", "RADEON_LAMP_WAVES", "RADEON_PLACES", "RR_GLASS_RAYS", "RR_HOLD_ANGLE", "RR_NO_WATER", "RR_PRESET_D",
    "RR_RAW_GLASS", "RT_EXACT_BARRIERS", "RT_PLACED", "STEADY_LEAVES", "STREET_LAMPS", "VEH_CONTACTS", "VRAM_PRESSURE", "VRAM_TIERS", "WHEEL_GUARD",
    "PC_REPORT_APART", "PC_CONTIGUOUS_TILES", "PC_RING_SEEN_ONLY", "PC_SUBMIT_BATCH", "PC_RPF_OFTEN", "PC_TEXTURES_AGAIN", "PC_LISTS_ONCE", "PC_KEPT_VIEWS", "PC_KEPT_RUNS", "PC_KEEP_TABLE_CELLS", "PC_RAY_LENGTHS_KEPT", "PC_RAY_FAR_BEAT", "PC_RAY_FAR_BEAT_FROM", "PC_RAY_REFIT_CULL", "PC_RAY_REFIT_CULL_FROM", "PC_RAY_REFIT_CULL_BEHIND", "PC_RAY_STILL_TRACE",
    "EIGHT_GB_PACK", "FREE_DEAD_PROACTIVE", "LAZY_COPIES", "LAZY_UAV_BIRTH", "SPACE_TIGHT_HEAPS", "TARGET_ALIASING", "TEXTURE_CENSUS", "SPACE_AHEAD_GO_BACK", "SPARSE_FRAMES_COPY",
    "NORMALS_AHEAD", "SAVINGS_WIDER", "SAVINGS_WIDEST", "RR_GUIDES_GO", "VRAM_PRESSURE_STEADY",
    "PC_EMPTY_DISPATCH",
    "PC_COLD_DOUBLES", "PC_PIECES_OUT",
    "PC_HEAP_PARTS",
    "PC_TAIL_FIRST", "PC_EARLY_LONG",
    "SAVINGS_WITH_GENERATED", "SECOND_QUEUE_GENERATED", "SECOND_QUEUE_MODS", "SECOND_QUEUE_RTX30", "SECOND_QUEUE_RTX50",
    "EXTRA_FPS", "OPTIMISED_FURTHER", "OWN_DEFAULTS",
    "PC_JOB_WAITS", "PC_WIDE_SPARE",
    "RADEON_SINGLE_TARGET",
    "PC_LIGHT_WATCH",
    "CLEAR_CENSUS",
    "RADEON_SAVINGS",
    "PC_CALL_COST",
    "CARD_BALLAST_MB", "CARD_BALLAST_MORE_MB",
    "PACK_WITH_SIXTY", "VRAM_PRESSURE_NEAR_STAYS", "CARD_RULE",
    "VERTICES_REST", "VERTICES_REST_AFTER",
    "BUFFERS_CENSUS",
    "PC_PUDDLE_REST",
    "PC_BEATS_APART", "PC_LAMP_SQUARES", "PC_TILED_NOLAMP", "PC_LAMP_SQUARES_FAST",
    "YOUNG_LIGHT",
    "PC_STATES_BY_ROOM", "RAM_TRIM_TELLS", "PC_FRAMES_OLD_BLOCK", "STALE_SWEEP", "VIEWS_NAMED_PORTIONS", "PACK_READ_AHEAD", "ROOTSIG_UNLOCKED", "MODELS_BY_PIXELS", "MODELS_BY_PIXELS_AREA", "MODELS_BY_PIXELS_MAX_PX",
    "PC_RAYLESS_REFL",
    "SHORT_LEAVES",
    "PC_LAMPS_HIDDEN",
    "PC_DEPTH_COPY_DIRECT",
    "PC_EXPOSURE_REST",
    "PC_BEATS_EVEN",
    "PC_BEATS_BALANCE",
    "SUN_PROP_CULL",
    "PC_WATER_FAR",
    "PC_ALPHA_GI_REST",
    "FG_FINE_SLEEP",
    "PC_PROBES_SHINE",
    "PC_FACE_REACH", "PC_FACE_REACH_LOD", "PC_FACE_REACH_M",
    "PC_CALM_PIPELINES",
    "PC_RANK_CACHE",
    "PC_CACHED_SLOTS",
    "PC_FOUND_DIRECT",
    "PC_PIPELINE_KEYS",
    "PC_WATER_HIDDEN",
    "GRASS_DEPTH", "GRASS_DEPTH_PYRAMID",
    "PC_MESHLET_CULL_LAZY",
    "SAVINGS",
    "PC_WATER_CALM",
    "PC_DRAWN_WARM",
    "DEBAND",
    "FAR_CAR_SHADOWS",
    "PC_MOTION_REST", "PC_STILL_REST",
    "ANISO_SPEED_MAX",
    "ANISO_SPEED_ON",
    "ANISO_SPEED_OFF",
    "ANISO_SPEED_FREE_MAX",
    "SMALL_PARTS_AT_SPEED", "SMALL_PARTS_SPEED_PX", "MIRROR_DECALS_AT_SPEED",
    "PC_GATHER_DRIVE",
    "PC_GATHER_PACE",
    "PC_MIRROR_DRIVE",
    "PC_MIRROR_TURN",
    "PC_MIRROR_WIDE",
    "PC_MIRROR_RESOLVE_FAST",
    "PC_MIRROR_REST_DEAD",
    "FAST_ALPHA_BLUR",
    "PC_STREAM_YIELD",
    "SMALL_CULL_AT_SPEED", "SMALL_CULL_SPEED_TO", "DETAIL_AT_SPEED", "DETAIL_SPEED_TO",
    "PC_POST_AT_SPEED", "PC_MIRROR_DRY_AT_SPEED",
    "SKY_WITH_REST",
    "PC_REFL_RAYS", "PC_ALPHA_GI_RAYS", "PC_RESTED_HIT_BINS",
    "PC_GI_CACHE_SPREAD", "GI_SPREAD_CELLS", "PC_GATHER_1440_REST", "FAST_SHADER_BINS",
    "PC_GATHER_QUARTER", "PC_GATHER_REST_DEAD", "PC_GATHER_WIDE_REST", "PC_GATHER_ACTIVE_FAST",
    "PC_PIPELINES_ROOM", "PC_LEAD_EVEN", "PC_LEAD_SHORT", "PC_LEAD_TIGHT", "PC_GPU_BOUND_REST",
    "PC_FOG_KEEP_WAKE",
    "PC_LEAF_PIXELS_FAST", "PC_TRUNK_DRY_FAST", "PC_TRUNK_FAR_WIND_FAST", "PC_LEAF_FAR_WIND_FAST",
    "TINY_SOONER", "TINY_SMALL_CULL", "TINY_GRASS",
    "HYBRID_CORES", "INTEL_TRY",
    "FAST_SPATIAL_FILTER", "FAST_BENT_CONES", "FAST_EVAL_RAYS", "PC_GI_BARRIERS",
    "FAST_BILATERAL_GRID",
    "PAIR_PACK_ACTORS",
    "PC_MAPPER_DEDUP",
    "PC_WORKERS_YIELD_RECORD",
    "PC_DRAW_FAST_STATE",
    "PC_RECORD_LEAN",
    "FIELD_PACED_FREE",
    "FILES_PACED_TRIM",
    "VRAM_DRAW_STEP",
    "PC_LOOK_QUIET",
    "PC_DRIVER_KEEPS",
    "TEXTURE_NEAREST",
    "TEXTURE_NEAR",
];
/// The words that a switch's value may be. For any other text it only says that the switch is set.
const VALUES: [&str; 53] = [
    "on", "off", "yes", "no", "true", "false", "auto", "all", "none", "own", "unlimited", "series-x", "series-s", "quality", "balanced", "performance", "ultra", "native", "dlaa",
    "dlss", "fsr", "xess", "low", "medium", "high", "look", "clear", "once", "one", "turns", "faults", "split", "ccd",
    "rays-on", "rays-off", "test", "half", "quarter", "always", "watch", "swap", "small", "now", "card", "cars", "people", "cutscenes", "far", "farther", "game",
    "faster", "sharper", "hybrid",
];

pub(super) fn switches(all: impl Iterator<Item = (String, String)>) -> Said {
    let (mut set, mut others) = (Vec::new(), 0u32);
    for (name, value) in all {
        let Some(short) = name.strip_prefix("XIAOHU_NATIVE_") else { continue };
        match SWITCHES.iter().find(|known| **known == short) {
            Some(&known) if is_somebodys(known) => set.push((known, if value.trim().is_empty() { said!("nothing") } else { said!("(set)") })),
            Some(&known) => set.push((known, value_of(&value))),
            None => others += 1,
        }
    }
    set.sort_by_key(|one| one.0);
    let mut all: Vec<Said> = set.into_iter().map(|(name, value)| said!("{}={}", name, value)).collect();
    all.extend((others != 0).then(|| said!("{} others", others)));
    if all.is_empty() { said!("none") } else { Said::joined(all, "; ") }
}

/// Whether a switch names a folder, a file or somebody's profile: of those a record only says that they are set, also where the value is a number.
fn is_somebodys(switch: &str) -> bool {
    ["_DIR", "_PATH", "_FILE", "_SRC", "_INI", "_LINES", "_PLAY"].iter().any(|end| switch.ends_with(end)) || ["PROFILE", "HOME", "DATA_DIR", "CACHE_DIR", "INPUT_SCRIPT", "FORMS_FROM", "FORMS_TO"].contains(&switch)
}

/// A word of [`VALUES`], a number of a few digits, a size; else that something is set.
fn value_of(value: &str) -> Said {
    let value = value.trim();
    let short = |s: &str| (1..=5).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    let whole = |s: &str| short(s).then(|| s.parse::<u32>().ok()).flatten();
    if value.is_empty() {
        return said!("nothing");
    }
    if let Some(known) = VALUES.iter().find(|known| known.eq_ignore_ascii_case(value)) {
        return said!("{}", *known);
    }
    if let Some(n) = whole(value) {
        return said!("{}", n);
    }
    if let Some(n) = value.strip_prefix('#').and_then(whole) {
        return said!("#{}", n);
    }
    if let Some((w, h)) = value.split_once('x').and_then(|(w, h)| Some((whole(w)?, whole(h)?))) {
        return said!("{}x{}", w, h);
    }
    let (sign, rest) = value.strip_prefix('-').map_or((1.0, value), |rest| (-1.0, rest));
    let parts = rest.split_once('.').map_or(short(rest), |(a, b)| short(a) && short(b));
    match rest.parse::<f64>() {
        Ok(n) if parts => said!("{}", sign * n),
        _ => said!("(set)"),
    }
}

/// The player's settings: the names are those of the table of options, and so are the words of their values.
pub(super) fn settings<'a>(all: impl Iterator<Item = &'a (&'a str, String)>) -> Said {
    let known = all.filter_map(|(key, value)| {
        let def = xiaohu_native_game::settings::SETTINGS.iter().find(|def| def.key == *key)?;
        let value = def.choices.iter().find(|choice| choice.text == value).map_or_else(|| value_of(value), |choice| said!("{}", choice.text));
        Some(said!("{}={}", def.key, value))
    });
    Said::joined(known, "; ")
}

// ---- The card, the pack, modules ---------------------------------------------------------------------------------------------------------

const CARDS: [&str; 40] = [
    "AMD", "Radeon", "Radeon(TM)", "(TM)", "RX", "XT", "XTX", "GRE", "Pro", "PRO", "Vega", "Graphics", "GPU", "Laptop", "Mobile", "M", "S", "D", "Series", "W", "Custom", "NVIDIA",
    "GeForce", "GTX", "RTX", "Ti", "SUPER", "Super", "Max-Q", "Quadro", "Ada", "Generation", "Intel", "Intel(R)", "Arc", "Arc(TM)", "Iris(R)", "Xe", "UHD", "Microsoft",
];

/// The card's name if every word of it is one of a card's name. (An adapter another program made may be called anything; the numbers beside it say what it is.)
pub(super) fn card(name: &str) -> Said {
    let word = |word: &str| {
        if let Some(known) = CARDS.iter().find(|known| **known == word) {
            return Some(said!("{}", *known));
        }
        // (A model: three or four digits, with a letter in front or behind.)
        const FRONT: [&str; 4] = ["", "A", "B", "W"];
        const BEHIND: [&str; 6] = ["", "M", "S", "D", "G", "X"];
        FRONT.into_iter().flat_map(|front| BEHIND.map(|behind| (front, behind))).find_map(|(front, behind)| {
            let digits = word.strip_prefix(front)?.strip_suffix(behind)?;
            let n = digits.parse::<u32>().ok().filter(|_| matches!(digits.len(), 3 | 4) && !digits.starts_with(['+', '0']))?;
            Some(said!("{}{}{}", front, n, behind))
        })
    };
    // (One number at the most: more of them are no card's name.)
    let numbers = name.split_whitespace().filter(|word| word.bytes().filter(u8::is_ascii_digit).count() >= 3).count();
    let all: Option<Vec<Said>> = name.split_whitespace().map(word).collect::<Option<_>>().filter(|_| numbers <= 1);
    all.filter(|all| !all.is_empty()).map_or_else(|| said!("a name that is not on the list"), |all| Said::joined(all, " "))
}

/// The driver's version: four numbers.
pub(super) fn version(text: &str) -> Said {
    let all: Option<Vec<Said>> = text.split('.').map(|n| Some(said!("{}", n.parse::<u16>().ok()?))).collect();
    all.filter(|all| all.len() == 4).map_or_else(|| said!("unknown"), |all| Said::joined(all, "."))
}

/// What a pack was made for (`render.pack.from`: a sum, the word for the card, a version, the bytes).
pub(super) fn pack(from: &str) -> Said {
    const PARTS: [&str; 13] = ["amd", "nvidia", "intel", "other", "rdna2", "rdna3", "rdna4", "later", "without", "rays", "16", "32", "64"];
    let part = |part: &str| {
        let own = part.strip_prefix("other").filter(|n| (1..=8).contains(&n.len()));
        match PARTS.iter().find(|known| **known == part) {
            Some(&known) => said!("{}", known),
            None => own.and_then(|n| u32::from_str_radix(n, 16).ok()).map_or_else(|| said!("?"), |n| said!("other{:x}", n)),
        }
    };
    let mut words = from.split_whitespace().skip(1);
    let card = Said::joined(words.next().unwrap_or_default().split('-').take(8).map(part), "-");
    let numbers = words.take(2).map(|n| n.parse::<u64>().map_or_else(|_| said!("?"), |n| said!("{}", n)));
    Said::joined(std::iter::once(card).chain(numbers), " ")
}

/// The modules a crash may be in that say something.
const MODULES: [&str; 26] = [
    "xiaohu-native.exe", "nxiaohu.exe", "xiaohu_native.dll", "ntdll.dll", "kernel32.dll", "kernelbase.dll", "ucrtbase.dll", "vcruntime140.dll", "msvcp140.dll", "d3d12.dll", "d3d12core.dll", "dxgi.dll",
    "dxcompiler.dll", "amdxc64.dll", "amdxcffx64.dll", "atidxx64.dll", "amdxx64.dll", "nvwgf2umx.dll", "nvgpucomp64.dll", "nvngx_dlss.dll", "amd_fidelityfx_dx12.dll",
    "amd_fidelityfx_loader_dx12.dll", "amd_fidelityfx_upscaler_dx12.dll", "amd_fidelityfx_framegeneration_dx12.dll", "libxess.dll", "sl.interposer.dll",
];

/// Where a crash was, of `<module>+0x<how far>`.
pub(super) fn module(place: &str) -> Said {
    let (path, at) = place.rsplit_once("+0x").unwrap_or((place, ""));
    let name = path.rsplit(['\\', '/']).next().unwrap_or_default();
    let known = MODULES.iter().find(|known| known.eq_ignore_ascii_case(name)).map_or("another module", |known| *known);
    u64::from_str_radix(at, 16).map_or_else(|_| said!("{}", known), |at| said!("{}+{:#x}", known, at))
}

/// Why the game ends in good order: what those who end it say.
const ENDS: [&str; 10] = [
    "the menu starts the game again", "the player chose Exit Game in the pause menu", "the menu closes the game", "the player leaves by the menu", "its window is gone", "the scene has ended", "the window was closed",
    "it begins anew", "the player has it begin again", "a pipeline the driver finds no end with, which could not be put on the list",
];
pub(super) fn end(why: &str) -> &'static str {
    if let Some(known) = ENDS.iter().find(|known| **known == why) {
        return known;
    }
    // (`render/parked.rs`: the count or seconds stand in the log.)
    if why.starts_with("AMD's compiler crashed ") {
        return "AMD's compiler crashed too often";
    }
    if why.starts_with("since AMD's compiler crashed a pipeline has been in hand for ") {
        return "a pipeline stood in AMD's compiler after a crash";
    }
    "the log says why"
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What may come from outside, with somebody's name, folder or address in it, spelt in many ways.
    const OUTSIDE: [&str; 34] = [
        r"C:\Users\Jane Doe\secret", r"cannot open C:\Users\Jane;Secret Folder\file: denied", "open Users/JaneDoe/Private/mod.dll", "open /2026/Private/key.bin", "/_secrets/a",
        r"My Private Folder\sub\a.dll", r"\\JANE-PC\share\x", r"\\?\C:\Jane", "file:///C:/Jane", "~/jane", "peer '192.168.1.5' failed", "192.168.1.5/24", "{192.168.1.5}",
        "192.168.1.5:8080", "fe80::1a2b:3c4d%eth0", "2001:db8::1/64", "::2001:db8:1", "[fe80::1]:80", "jane@mail.example", "Overlay of jane", "JanePC virtual display", "Jane123",
        "_jane", "jane.smith", "JANE-GAMING", "Übel", "Doe,Jane", "jane=1", "cs=jane", "tex1:Jane", "Das Gerät von Jane wurde entfernt", "00:1a:2b:3c:4d:5e", "S-1-5-21-1004336348-1177238915",
        "123456789.987654321",
    ];

    fn is_clean(said: &Said) -> bool {
        let said = said.to_string().to_lowercase();
        ["jane", "doe", "smith", "secret", "private", "folder", "gaming", "übel", "168", "fe80", "2001", "db8", "mail", "share", "2026", "1a", "1004336348", "987654321", "\\", "/", "@"]
            .iter()
            .all(|word| !said.contains(word))
    }

    #[test]
    fn nothing_from_outside_comes_into_a_record() {
        for text in OUTSIDE {
            let place = format!("{text}+0x12");
            let from = format!("0123 {text} 5 {text}");
            let setting = ("no_such_option", text.to_owned());
            let real = (xiaohu_native_game::settings::SETTINGS[0].key, text.to_owned());
            let set = |name: &str| (name.to_owned(), text.to_owned());
            let names = [set("XIAOHU_NATIVE_ADAPTER"), set("XIAOHU_NATIVE_PC_RENDER_PREPARE"), set("XIAOHU_NATIVE_NOT_ONE_OF_OURS"), set("JANE"), (format!("XIAOHU_NATIVE_{text}"), "1".into())];
            let all = [listed(text), listed(&format!("in play: {text} (0x80070057)")), card(text), card(&format!("AMD Radeon {text}")), version(text), pack(&from), module(text), module(&place)];
            let all = all.into_iter().chain([settings([setting, real].iter()), switches(names.into_iter()), value_of(text), said!("{}", end(text))]);
            all.for_each(|said| assert!(is_clean(&said), "{text} -> {said}"));
            assert!(code(text).is_none(), "{text}");
        }
    }

    #[test]
    fn what_a_record_is_for_stays_in_it() {
        let whole = [
            "; a list of the PC renderer was begun and not ended: 16 of its 40 pieces had ended, 17 were begun; it was at the only piece under way, of \"draw ms=da22b2adfd4f76d3 ps=b37565055f2f7d3b\"; there: [17 HERE cs=39f0e9aeb156a61c and later ones]",
            "; 3 lists of which nothing was begun",
            "; by our marks every list of the game's work had ended: it was at something of the window's, at generated pictures, or at nothing",
            "; it could not read 0x1234abcd: the title's 0x12000 in the window of 0x10000 that begins 1 granules early: no memory of its own, held by 0, nothing is shown there, the frames' data",
            "the title's own memory at 0x10, shown in place (0x1 to 0x2)",
            "0x5 bytes before the heap of views; in the heap of samplers, place 5; behind the end of the heap of views, as place 5 of 7",
            "; there now: nothing; gone lately: one (kind 5), one (kind 6)",
            "; no address it could not read; addresses of the card's: the title's own memory at 0x1 to 0x2, 3 more; windows at 0x1 to 0x2",
            "; the runtime keeps nothing; nothing of an address it could not read (0x887a0004)",
            "the card is there, and its queues have come to signal 1 of 1; 0, and somebody is just handing it work; 0 of 0",
            "the card is there, and its queues have come to signal 1 of 1; 6th: 1 of 1; 6th: 0, busy",
            "the card is gone (0x887a0005), and its queues have come to signal 1 of 1",
            "8000 of 15000 MiB on the card, 900 beside it (20 MiB of the card's moved out by Windows)",
            "own 900 MiB, 5000 of 32000 free, Windows can give 9000, 0 threads wait for memory",
            "Windows does not say how much memory there is",
            "the card's time per frame over 32 frames (0 lists had no clock): the graphics queue worked 14.50 ms of 16.10 in 30 lists, 1.20 ms of it in 9 kinds more than these: | 3.000 ms (12.0x) draws ms=da22b2adfd4f76d3 to [tex46:Target tex34:DepthRead] | 0.500 ms (1.0x) lists of our own; the compute queue worked 0.50 ms of 0.60 in 2 lists, 0.00 ms of it in 0 kinds more than these:;",
            "back to the layouts between lists", "structures for rays", "clears", "copies", "rows for the title's processor", "our own: FSR", "our own: DLSS", "our own: Ray Reconstruction",
            "our own: sharpening", "our own: copies for pictures in between", "build 0x10 kind 1 of 5 flags 0x4 again", "draw vs=da22b2adfd4f76d3 of a size the card had not read yet", "of 300 x 2",
            "of 1 x 2 x 3 groups", "for now: in play: mesh da22b2adfd4f76d3 with pixel da22b2adfd4f76d3", "vertex da22b2adfd4f76d3 with the quad mask alone",
            "refused 0x887A0005: compute 0102030405060708 (build deadbeef)",
            "refused without a number: compute 0102030405060708 (build deadbeef)",
            "endless: compute 0102030405060708",
            "refused 0x887A0005: compute 0102030405060708 (build 00c0ffee)",
            "broken: nowhere",
        ];
        whole.iter().for_each(|text| assert_eq!(listed(text).to_string(), **text));
        let elsewhere = ["deadbeef", "build deadbeef", "(build cafe)", "(build jane1234)"].map(|text| listed(text).to_string());
        assert_eq!(elsewhere, ["?", "build ?", "(build ?", "(build ?"]);
        assert_eq!(code("compute 0102: the driver refuses it: Falscher Parameter. (0x80070057)"), Some(0x8007_0057));
        assert_eq!(code("at 0x00007ff812345678"), None);
        assert_eq!(code("at 0x00007ff812345678 (0x80070057)"), Some(0x8007_0057));
        let names = ["AMD Radeon RX 7800 XT", "AMD Radeon(TM) 780M Graphics", "NVIDIA GeForce RTX 4070", "AMD Radeon RX 7900 GRE", "Intel(R) Arc(TM) B580 Graphics", "AMD Radeon RX 6600M"];
        names.iter().for_each(|name| assert_eq!(card(name).to_string(), **name));
        assert_eq!([card("AMD Radeon of somebody"), card("AMD Radeon RX 6800 4829 1038")], [said!("a name that is not on the list"), said!("a name that is not on the list")]);
        let set = [("PROFILE", "48291"), ("DATA_DIR", "test"), ("HOME", " ")].map(|(name, value)| (format!("XIAOHU_NATIVE_{name}"), value.to_owned()));
        assert_eq!(switches(set.into_iter()).to_string(), "DATA_DIR=(set); HOME=nothing; PROFILE=(set)");
        assert_eq!((version("32.0.21013.1000"), version("1.2.3")), (said!("32.0.21013.1000"), said!("unknown")));
        assert_eq!(pack("0123 amd-64-rdna4-other1f0 9 1265410758").to_string(), "amd-64-rdna4-other1f0 9 1265410758");
        assert_eq!([module(r"C:\Windows\amdxc64.dll+0x12"), module("Xiaohu-Native.exe+0xabc"), module("0x55")], [said!("amdxc64.dll+0x12"), said!("xiaohu-native.exe+0xabc"), said!("another module")]);
        assert_eq!(
            [module("xiaohu_native.dll+0x10"), module(r"C:\fsr\amd_fidelityfx_upscaler_dx12.dll+0x20"), module("AMD_FidelityFX_FrameGeneration_DX12.dll+0x30")],
            [said!("xiaohu_native.dll+0x10"), said!("amd_fidelityfx_upscaler_dx12.dll+0x20"), said!("amd_fidelityfx_framegeneration_dx12.dll+0x30")]
        );
        assert_eq!((end("the window was closed"), end("Jane did")), ("the window was closed", "the log says why"));
        assert_eq!(
            (end("AMD's compiler crashed 5 times"), end("since AMD's compiler crashed a pipeline has been in hand for 120 s")),
            ("AMD's compiler crashed too often", "a pipeline stood in AMD's compiler after a crash")
        );
    }

    #[test]
    fn a_switch_has_its_name_and_a_value_of_ours() {
        let set = [("RADEON_TEST", "1"), ("ADAPTER", "#2"), ("SIZE", "2560x1440"), ("CORES", "CCD"), ("UPSCALER_SCALE", "0.58"), ("DATA_DIR", r"C:\x"), ("MIP_BIAS", "-1"), ("HOME", ""), ("NOT_ONE", "1"), ("KIND", "192,168")];
        let said = switches(set.iter().map(|(name, value)| (format!("XIAOHU_NATIVE_{name}"), (*value).to_owned())));
        let want = "ADAPTER=#2; CORES=ccd; DATA_DIR=(set); HOME=nothing; KIND=(set); MIP_BIAS=-1; RADEON_TEST=1; SIZE=2560x1440; UPSCALER_SCALE=0.58; 1 others";
        assert_eq!((said.to_string().as_str(), switches(std::iter::empty())), (want, said!("none")));
        let def = xiaohu_native_game::settings::SETTINGS.iter().find(|def| !def.choices.is_empty()).unwrap();
        assert_eq!(settings([(def.key, def.choices[0].text.to_owned())].iter()), said!("{}={}", def.key, def.choices[0].text));
    }

    /// A record that says "3 others" says nothing: each name the sources read is on the list, or is none a player sets.
    #[test]
    fn every_switch_the_sources_read_has_its_name_here() {
        /// What a process of ours tells another, what is for making a pack, and what tests alone read. (Those that name a file or a process stay out.)
        const NONE_OF_A_PLAYERS: [&str; 15] = [
            "AFTER", "BUILD", "LISTS", "LIST_AGAINST", "LIST_FROM", "LIST_OUT", "MAKE_ALONE", "MAKE_THREADS", "MAKE_WITHOUT", "NOT_ONE_OF_OURS", "RECORD_BEFORE",
            "RESTARTED_FROM", "SHARED", "TEST", "TRUTH_SHOTS",
        ];
        fn look(folder: &std::path::Path, missing: &mut std::collections::BTreeSet<String>) {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    look(&path, missing);
                } else if path.extension().is_some_and(|end| end == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    for rest in text.split("\"XIAOHU_NATIVE_").skip(1) {
                        let name = rest.split(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')).next().unwrap_or_default();
                        let whole = !name.is_empty() && rest[name.len()..].starts_with('"');
                        if whole && !name.starts_with("TEST_") && !NONE_OF_A_PLAYERS.contains(&name) && !SWITCHES.contains(&name) {
                            missing.insert(name.to_owned());
                        }
                    }
                }
            }
        }
        let native = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut missing = std::collections::BTreeSet::new();
        ["crates", "apps"].iter().for_each(|folder| look(&native.join(folder), &mut missing));
        assert!(missing.is_empty(), "{missing:?}");
        assert!(SWITCHES.iter().enumerate().all(|(n, name)| !SWITCHES[..n].contains(name)), "one is there twice");
    }

    #[test]
    fn a_form_names_nothing_in_its_braces() {
        assert!(is_bare("{} of {:.1} {{x}} {:#x}") && !is_bare("{name}") && !is_bare("{0}") && !is_bare("{"));
    }
}
