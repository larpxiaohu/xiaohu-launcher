//! From Windows' first call into our library to the engine's own entry point (`docs/PC_SYSTEM.md`, "The start").
//!
//! The game's program starts like any other: Windows maps it and calls its entry point. In the PC version of the file that one is ours
//! ([`crate::system::program`]), so all the parts of the engine that reached for the console are replaced while nothing of it has run, on the thread
//! its own beginning runs on. Then that thread goes on there.
//!
//! The order counts. What aims the engine's instructions elsewhere comes before what copies some of them; the settings before whom they concern;
//! the card before the renderer; and last the system, which fills in what the program asks others for.
use std::path::PathBuf;

use xiaohu_native_core::Config;
use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE};
use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

use crate::system::{self, Game};
use crate::{achievements, advice, engine, impulse, panels, player, render, rows, scale, scene, script_watch, scripthook, session, settings, title, vise};

/// Everything of ours is in place when this comes back: with where the thread goes on, at the engine's own entry point. If the game cannot start, the
/// process ends here and says why.
pub fn begin() -> usize {
    // (Before anybody else is given an address.)
    render::space::keep_low();
    xiaohu_native_core::logging::init();
    tracing::info!("the game's PC version, build {}", session::build_name());
    let why = match std::panic::catch_unwind(set_up) {
        Ok(Ok(Some(entry))) => return entry,
        // (It was started to do something for the game, and that is done.)
        Ok(Ok(None)) => system::gone(0),
        Ok(Err(why)) => why,
        // (What it was stands in the panic's own message.)
        Err(_) => "something of ours failed while starting".into(),
    };
    tracing::error!("the game cannot start: {why}");
    // (Without what was to be compiled before play it starts all the same, and is waiting.)
    if render::only_compiles().is_none() {
        tell(&why);
    }
    system::gone(1)
}

/// Says it in a window if nobody can read the log.
fn tell(why: &str) {
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
    // SAFETY: plain calls, with texts that have an end.
    unsafe {
        if GetStdHandle(STD_ERROR_HANDLE).is_null() {
            let (text, name) = (wide(&format!("The game cannot start: {why}.")), wide(panels::brand::NAME));
            MessageBoxW(std::ptr::null_mut(), text.as_ptr(), name.as_ptr(), MB_OK | MB_ICONERROR);
        }
    }
}

/// Where everything is.
struct Folders {
    /// The game's own files.
    game: PathBuf,
    /// Ours beside the program.
    program: PathBuf,
    /// What the player would miss: saves, settings, what else the game keeps.
    data: PathBuf,
    /// The one with the saves of the profile that plays.
    own: PathBuf,
    /// What can be made again.
    cache: Config,
}

impl Folders {
    fn find() -> Result<Folders, String> {
        let config = Config::load().map_err(said)?;
        let program = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.to_owned())).ok_or("the program does not know where it is")?;
        // The game's folder is the one named, else that of the program.
        let game = config.game_dir.clone().unwrap_or_else(|| program.clone());
        if !game.join(title::PROGRAM).is_file() {
            return Err(format!("the game files were not found in {}. Set the game folder in the launcher (This PC) or via XIAOHU_NATIVE_GAME_DIR and try again", game.display()));
        }
        let data = config.data_subdir(&format!("{:08X}", title::ID)).map_err(said)?;
        Ok(Folders { game, program, own: data.clone(), data, cache: config })
    }

    /// A folder of the player's, which is there afterwards.
    fn kept(&self, name: &str) -> Result<PathBuf, String> {
        let folder = self.own.join(name);
        std::fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        Ok(folder)
    }

    fn made(&self, name: &str) -> Result<PathBuf, String> {
        self.cache.cache_subdir(name).map_err(said)
    }
}

fn said(why: impl Into<Box<dyn std::error::Error>>) -> String {
    let why = why.into();
    let causes = std::iter::successors(Some(&*why), |e| e.source());
    causes.map(ToString::to_string).collect::<Vec<_>>().join(": ")
}

fn variable(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|text| !text.trim().is_empty())
}

/// The folder for unpacked textures, in that for what can be made again.
const UNPACKED: &str = "dstorage";

/// The files with unpacked textures go. (Only those two, by their names: `system::store`.)
fn room_back(folder: &std::path::Path) {
    for file in ["data.bin", "index.bin"].map(|name| folder.join(name)) {
        let Ok(there) = std::fs::metadata(&file) else { continue };
        match std::fs::remove_file(&file) {
            Ok(()) => tracing::info!("files: unpacked textures are not kept: {} is gone, {} MiB", file.display(), there.len() >> 20),
            Err(why) => tracing::warn!("files: unpacked textures are not kept, but {} stays: {why}", file.display()),
        }
    }
}

fn stop_all() {
    xiaohu_native_input::shut_down();
    vise::shut_down();
}

/// The game as the system is told of it.
fn game(at: &Folders) -> Result<Game, String> {
    // The engine has its settings for two consoles, and asks which of them it is on: the larger one's are the usual, `XIAOHU_NATIVE_CONSOLE=series-s` asks for
    // the smaller one's, which cost less.
    let small = variable("XIAOHU_NATIVE_CONSOLE").is_some_and(|which| which.trim().eq_ignore_ascii_case("series-s"));
    // Textures are kept as they are once unpacked, up to so many bytes, if the player gives them room on the disk (F1 > Memory); else what lies there from
    // before goes.
    let gigabytes = variable("XIAOHU_NATIVE_DSTORAGE_CACHE_GB").map_or(0, |text| text.trim().parse::<u64>().unwrap_or(0));
    if gigabytes == 0 {
        room_back(&at.cache.cache_dir.join(UNPACKED));
    }
    Ok(Game {
        id: title::ID,
        folder: at.game.clone(),
        temporary: at.kept("temp")?,
        unpacked: if gigabytes == 0 { None } else { Some((at.made(UNPACKED)?, gigabytes.saturating_mul(1 << 30))) },
        saves: at.kept("saves")?,
        storage: system::by_a_name_that_fits(at.kept("storage")?),
        storage_bytes: title::STORAGE_BYTES,
        model: if small { "Xbox Series S" } else { "Xbox Series X" },
        copies: at.made("images")?,
        answers: xiaohu_native_input::imports().into_iter().chain(xiaohu_native_sound::imports()).collect(),
        messages: |window, message, wparam, lparam| xiaohu_native_input::window_message(window as isize, message, wparam, lparam),
        stop: stop_all,
        says: xiaohu_native_sound::line,
        stream_budget: variable("XIAOHU_NATIVE_STREAM_BUDGET_MB").and_then(|text| text.trim().parse::<u64>().ok()).map(|mb| mb << 20),
    })
}

/// Where the game begins; nothing: this process is not for playing.
fn set_up() -> Result<Option<usize>, String> {
    system::after_the_one_before();
    system::process();
    // (Where our own code finds no memory, those who only keep some give it back, as for the game's and the card's.)
    xiaohu_native_core::refused::gives(render::promise::refused);
    let own = system::program::own().ok_or("this is not the game's PC program (`xiaohu-native-maker pc-program` makes it)")?;
    let is = own.hash.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    if is != title::BUILD {
        return Err(format!("the program was made from another build of the game ({is})"));
    }
    if !own.name.is_empty() {
        tracing::info!("this version: {}", own.name);
    }
    let mut at = Folders::find()?;
    tracing::info!("the game's files: {}; the player's: {}; what can be made again: {}", at.game.display(), at.data.display(), at.cache.cache_dir.display());
    let places = render::Places {
        programs: variable("XIAOHU_NATIVE_PC_RENDER_PACK").map_or_else(|| at.program.join("render.pack"), PathBuf::from),
        pipelines: at.made("pipelines")?,
    };
    settings::begin_with_classics();
    if let Some(threads) = render::only_compiles() {
        system::somebody_waits();
        settings::of_the_card(&at.data.join("settings.ini"));
        render::card()?;
        return render::compile_everything(&places, threads).map(|()| None);
    }
    if !system::alone(&at.data)? {
        tracing::warn!("the game runs already, with what is in {}: it is in front now", at.data.display());
        return Ok(None);
    }
    // (Before anything is read or written of the player's saves.)
    system::keep_classic_out(&xiaohu_native_core::config::classics(), title::ID)?;
    tracing::info!("the PC: {}", panels::pc());
    at.own = player::begins(&at.data, &at.game)?;
    render::begins_again(&places);
    render::streamline::remembers_in(&places.pipelines);
    // (Libraries of others are not loaded, from no folder. What came with an overlay is looked for all the same.)
    system::file_reads::look();
    let image = xiaohu_native_loader::own_program(own.info, at.game.join(title::PROGRAM)).map_err(said)?;
    let base = image.base();
    // SAFETY: the program of this build, and nothing of it has run.
    unsafe { xiaohu_native_input::look_for_others(base) };
    settings::load(at.data.join("settings.ini"));
    rows::begins(base, image.info().size_of_image as usize);
    xiaohu_native_core::i18n::initialize(None);
    panels::load(at.data.join("settings.ini"));
    crashes(&at, base);
    let game = game(&at)?;
    crate::phone_photos::begins(&game.storage);
    session::begins(&game, &at.data);
    let host = xiaohu_native_input::Host { image: image.clone(), game: at.game.clone(), frame: render::frames::now, world_drawn: render::frames::world_drawn, held_out: panels::open, first_look: achievements::pause::first_look, ask: panels::asked, tell: panels::brief, controls_ready: script_watch::controls_ready, hold: script_watch::hold_controls };
    // SAFETY: the program of this build, by the hash of the file it was made from; nothing of it has run, and this is its first thread.
    unsafe {
        engine::threads::recording_threads(base);
        render::card()?;
        scale::install(base)?;
        let hooks = xiaohu_native_game::hooks::hooks(title::BUILD).ok_or("the engine: there is no table for this build")?;
        render::upscaler::install(base, hooks, settings::upscaler_kept())?;
        render::reflex::install(base, hooks);
        xiaohu_native_sound::install(base, xiaohu_native_sound::Host::from_env())?;
        engine::install(base)?;
        render::watch_scene_bars(base);
        settings::install(base)?;
        render::install(base, &places)?;
        panels::install();
        advice::begins();
        achievements::install(base, &at.data);
        achievements::pause::install(base);
        // (Only with `XIAOHU_NATIVE_SCENE`: a test's.)
        scene::install(base, image.info(), &game.temporary);
        // (Only with `XIAOHU_TEST_SCENE`: the bench's.)
        crate::test_drive::install(base);
        system::install(title::BUILD, base, game)?;
        xiaohu_native_input::install(base, host)?;
        achievements::tell_of_steps();
        scripthook::install(title::BUILD, base);
        script_watch::install();
        impulse::install();
    }
    let libraries = system::libraries();
    let programs: Vec<_> = std::iter::once((title::PROGRAM, &image)).chain(libraries.iter().map(|(name, library)| (&**name, library))).collect();
    // (Only with `XIAOHU_NATIVE_PC_CENSUS`.)
    system::census::install(&programs)?;
    tracing::info!("everything is in place; the game begins");
    xiaohu_native_core::logging::write_behind();
    let (original_size_of_image, original_timestamp) = (image.info().size_of_image, image.info().timestamp);
    // SAFETY: all that the program and its libraries ask for is filled in.
    let entry = unsafe { image.enter(libraries, || {}) }.map_err(said)?;
    vise::start(&at.program, &at.game, base, own.hash, original_size_of_image, original_timestamp);
    Ok(Some(entry))
}

/// What a crash leaves behind for whoever looks for its cause.
fn crashes(at: &Folders, base: usize) {
    xiaohu_native_loader::report_crashes();
    xiaohu_native_loader::log_crashes_to(at.data.join("crashes.log"));
    if variable("XIAOHU_NATIVE_PARACHUTE_GUARD").is_some_and(|on| on.trim() == "1") {
        // (A mission in which the engine reads past the end of what a parachute has.)
        let on = xiaohu_native_loader::enable_parachute_guard(title::BUILD, base);
        tracing::info!("the parachute mission's guard is {}", if on { "on" } else { "not for this program" });
    }
    // (A mission's script that calls on something already gone.)
    let on = xiaohu_native_loader::answer_gone_objects(base);
    tracing::info!("a script's call on an object that is gone is {}", if on { "answered (XIAOHU_NATIVE_SCRIPT_NULL=0: not)" } else { "left to crash" });
    // (A mission's script that lets go of what it never had, and a search that finds no model.)
    let on = xiaohu_native_loader::guard_scripts(base);
    tracing::info!("a script's clean-up and a search without their data are {}", if on { "answered (XIAOHU_NATIVE_SCRIPT_NULL=0: not)" } else { "left to crash" });
    // (A frame so long that its jobs find the ones before still at work.)
    if !xiaohu_native_loader::wait_for_contexts(base) {
        tracing::warn!("jobs that find no context free are left to crash: another program");
    }
    // (A thread that asks for a frame's memory before another has set its pools up: a few starts in a hundred.)
    if !xiaohu_native_loader::wait_for_pools(base) {
        tracing::warn!("a frame pool asked before it is set up is left to crash: another program");
    }
    // (An entry of a game file that none of the engine's tables has a type for.)
    let on = xiaohu_native_loader::answer_entries_without_a_type(base);
    tracing::info!("an entry of the game's files without a type is {}", if on { "passed over (XIAOHU_NATIVE_ENTRY_TYPE_GUARD=0: not)" } else { "left to crash" });
    // (The engine's own stop over streamed memory it takes for stuck.)
    let on = xiaohu_native_loader::go_on_with_a_full_pool(base, system::more_streamed_memory);
    tracing::info!("the game's stop over a full pool of streamed memory is {}", if on { "stepped over for a while (XIAOHU_NATIVE_STREAM_STOP_GUARD=0: not)" } else { "left to crash" });
    // An end the C library brings about (a library's own check that failed, an exception nobody took) passes every handler of crashes by.
    extern "C" fn aborted(_: i32) {
        let mut callers = [std::ptr::null_mut(); 40];
        // SAFETY: room for so many callers.
        let n = unsafe { RtlCaptureStackBackTrace(0, callers.len() as u32, callers.as_mut_ptr(), std::ptr::null_mut()) };
        let callers: Vec<_> = callers[..usize::from(n)].iter().map(|&at| xiaohu_native_loader::locate(at as usize)).collect();
        xiaohu_native_loader::log_crash(&format!("the process ends itself (exit code 3), called for by: {}", callers.join(" < ")));
        system::before_an_abort();
    }
    unsafe extern "C" {
        fn signal(which: i32, handler: extern "C" fn(i32)) -> usize;
    }
    const ABORT: i32 = 22;
    // SAFETY: the C library's own function, with a handler as it wants it.
    unsafe { signal(ABORT, aborted) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_room_of_unpacked_textures_comes_back_and_nothing_else_goes() {
        let folder = std::env::temp_dir().join(format!("xiaohu-native-room-{}", std::process::id()));
        room_back(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        for name in ["data.bin", "index.bin", "other.bin"] {
            std::fs::write(folder.join(name), b"x").unwrap();
        }
        room_back(&folder);
        let left: Vec<_> = std::fs::read_dir(&folder).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(left, ["other.bin"]);
    }

    #[test]
    fn an_error_is_said_with_its_causes() {
        let inner = std::io::Error::other("the disk is full");
        #[derive(Debug)]
        struct Outer(std::io::Error);
        impl std::fmt::Display for Outer {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("making the folder")
            }
        }
        impl std::error::Error for Outer {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }
        assert_eq!(said(Outer(inner)), "making the folder: the disk is full");
        assert_eq!(said("plain"), "plain");
    }
}
