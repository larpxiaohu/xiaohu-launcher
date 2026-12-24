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
