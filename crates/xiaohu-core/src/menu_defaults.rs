//! What some rows of the settings menu do while nobody has chosen, one line each. The code behind the switch, the F1
//! menu and the launcher's list all take it from here: change the line and all three follow. (The table in
//! `docs/environment-variables.md` names the defaults too.)

/// "Even frames" (`XIAOHU_FG_EVEN_SHOW`). While nobody has chosen, true holds for DLSS frame generation alone: FSR and
/// MVFG have it once it is chosen (`xiaohu_gpu::dlssfg`).
pub const FG_EVEN_SHOW: bool = true;
/// "Steadier shadows on moving things" (`XIAOHU_GI_FRESH`).
pub const GI_FRESH: bool = false;
/// "Reflection rays" (`XIAOHU_REFL_RAYS_HIGH`): true is "more".
pub const REFL_RAYS_HIGH: bool = false;
/// "Window mode" on Automatic fills the screen on a monitor of the picture's own size too, so on every 16:9 one up to
/// 4K (`XIAOHU_FLIP_COVER_EQUAL`). True also gives the menu's and the launcher's row their fuller words.
pub const WINDOW_FILLS_SCREEN: bool = false;
/// "Room light" (`XIAOHU_AMBIENT_ROOM_NEAR`).
pub const AMBIENT_ROOM_NEAR: bool = false;
/// "2x or 3x by load" (`XIAOHU_FG_AUTO`): true is by the monitor's rate.
pub const FG_BY_LOAD: bool = false;
/// "Steady frame rate" (`XIAOHU_LOAD_GOVERNOR`).
pub const LOAD_GOVERNOR: bool = false;
/// "Less detail while driving fast" (`XIAOHU_FAST_DETAIL`).
pub const FAST_DETAIL: bool = false;
/// "Load ahead while driving" (`XIAOHU_ROAD_AHEAD`).
pub const ROAD_AHEAD: bool = false;
/// "Console pace for hidden work" (`XIAOHU_CONSOLE_PACE`, `crate::console_pace`).
pub const CONSOLE_PACE: bool = false;
/// "Stand where I saved (experimental)" (`XIAOHU_SAVED_PLACE`, `apps/xiaohu` `saved_place.rs`).
pub const SAVED_PLACE: bool = false;
/// "Quicker controls (experimental)" (`XIAOHU_BRAIN`, `xiaohu_gpu::brain`).
pub const ADAPTIVE_FRAME: bool = false;
/// "Neural forecast (experimental)" (`XIAOHU_BRAIN_NEURAL`, `xiaohu_gpu::brain`).
pub const NEURAL_FORECAST: bool = false;
/// "Skip what you can't see (experimental)" (`XIAOHU_SKIP_HIDDEN`, `xiaohu_gpu::brain`).
pub const SKIP_HIDDEN: bool = false;
/// "Tune for this PC (experimental)" (`XIAOHU_TUNE`, `xiaohu_gpu::tuner`).
pub const TUNE_PC: bool = false;
/// "Phone photos as files" (`XIAOHU_PHONE_PHOTOS`, `xiaohu_hle::phone_photos`).
pub const PHONE_PHOTOS: bool = false;
/// "Fresh autosave before missions (experimental)" (`XIAOHU_FRESH_AUTOSAVE`, `xiaohu_hle::fresh_autosave`).
pub const FRESH_AUTOSAVE: bool = false;
