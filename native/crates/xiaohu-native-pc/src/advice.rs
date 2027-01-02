//! What the start says about the PC (Xiaohu Native's "Start-up advice", `advisor.rs`): only what costs frames or ends the game, and only what the player can
//! change. Nothing is changed here.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use windows_sys::Win32::System::SystemInformation::{GetSystemFirmwareTable, RSMB};

use crate::settings::Held;

/// The driver keeps little room for programs.
static LITTLE_ROOM: AtomicBool = AtomicBool::new(false);

/// The driver's profile for this program.
static PROFILE: OnceLock<String> = OnceLock::new();

pub(crate) fn driver_profile(name: String) {
    let _ = PROFILE.set(name);
}

/// The notice names the profile the driver goes by: a player who set the value may have done so in another one. (How much there is stands in the log.)
fn little_room(profile: Option<&str>) -> String {
    let named = profile.map(|name| format!(" in its profile \"{}\"", name.chars().take(32).collect::<String>())).unwrap_or_default();
    format!("Its room for shaders{named} is small. The launcher's tool for the shader heap raises it.")
}

pub(crate) fn driver_keeps_little_room() {
    LITTLE_ROOM.store(true, Relaxed);
}

/// Windows does not let the game read the driver's profiles.
static CLOSED: AtomicBool = AtomicBool::new(false);

pub(crate) fn driver_profiles_closed() {
    CLOSED.store(true, Relaxed);
}

/// The driver is told to keep none of the programs it compiled on disk: every start takes minutes longer, and the game stutters.
static NO_FILES: AtomicBool = AtomicBool::new(false);

pub(crate) fn driver_keeps_no_files() {
    NO_FILES.store(true, Relaxed);
}

/// What a small card has in the place of what the launcher's mode asks: it is told, and where to choose otherwise.
fn small_card(held: &[Held], memory: u64, picture: Option<(u32, u32)>) -> Option<(String, String)> {
    use xiaohu_native_core::i18n::{format, text};
    let word = |held: &Held| match held {
        Held::Console => "Series S".to_owned(),
        Held::Resolution => picture.map_or_else(|| "1920x1080".to_owned(), |(w, h)| format!("{w}x{h}")),
        Held::FrameGeneration => text("advice.small_card.no_frame_generation").to_owned(),
        Held::Rays => text("advice.small_card.no_rays").to_owned(),
    };
    let words = held.iter().map(word).collect::<Vec<_>>().join(", ");
    // (A card "of 8 GB" says a little less.)
    let gigabytes = (memory + (1 << 29)) >> 30;
    (!words.is_empty()).then(|| (text("advice.small_card.head").to_owned(), format("advice.small_card.text", &[&gigabytes, &words])))
}

/// DLSS made no picture for so long that `instead` takes its place. (Told at once, and whatever the notices of the start are set to: the picture changes.)
pub(crate) fn dlss_is_given_up(instead: String) {
    crate::panels::notice("DLSS", xiaohu_native_core::i18n::format("advice.dlss.refused", &[&instead]));
}

/// What a card lacks for the DLSS it could have. The player who has just come would see a softer picture and no reason.
fn without_dlss(lacks: Option<(crate::render::Lack, String)>) -> Option<String> {
    use crate::render::Lack;
    let (lack, instead) = lacks?;
    let key = match lack {
        Lack::File => "advice.dlss.missing",
        Lack::Driver => "advice.dlss.old_driver",
    };
    Some(xiaohu_native_core::i18n::format(key, &[&instead]))
}

/// Once, when everything is in place.
pub(crate) fn begins() {
    // (Told whatever the notices of the start are set to: the player's own choice is another one now.)
    if let Some((head, text)) = crate::settings::tries::notice() {
        crate::panels::notice(head, text);
    }
    // (And that it has something on that nobody chose.)
    if let Some((head, text)) = crate::panels::extra_fps_notice() {
        crate::panels::notice(head, text);
    }
    // (And that Reflex was turned off: it is said this once.)
    if crate::settings::reflex_went_off() {
        use xiaohu_native_core::i18n::text;
        crate::panels::notice(text("setting.reflex.label"), text("notice.reflex_off"));
    }
    if !crate::rows::advice() {
        return;
    }
    if let Some((head, text)) = crate::safe_start::notice() {
        crate::panels::notice(head, text);
    }
    if crate::engine::threads_async::left_out() {
        use xiaohu_native_core::i18n::text;
        crate::panels::notice(text("look.start.second_queue.label"), text("look.start.second_queue.left_out"));
    }
    if crate::engine::threads_async::is_left_out(crate::engine::threads_async::LIGHT_HALVES) {
        use xiaohu_native_core::i18n::text;
        // (The same words: they name no row.)
        crate::panels::notice(text("look.start.light_halves.label"), text("look.start.second_queue.left_out"));
    }
    if (crate::engine::threads_async::is_left_out(crate::engine::threads_async::INTEL_TRY)
        || crate::settings::was_lost_intel_try())
        && !xiaohu_native_core::processors::intel_try()
    {
        crate::panels::notice(
            "Intel hybrid threads",
            "Off for this version after a run did not end well. Set XIAOHU_NATIVE_INTEL_TRY=1 to turn it back on.",
        );
    }
    if let Some((head, text)) = small_card(&crate::settings::held(), crate::render::card_memory(), crate::settings::output()) {
        crate::panels::notice(head, text);
    }
    if let Some((head, text)) = crate::panels::memory_notice() {
        crate::panels::notice(head, text);
    }
    // (With a Radeon: ray tracing that is off since the card stopped with it. The words are the menu's, where "here" is the row.)
    if crate::render::is_a_radeon()
        && let Some((head, text)) = crate::settings::trouble()
    {
        crate::panels::notice(head, text.replace(" here.", " in the F1 menu."));
    }
    if let Some(text) = without_dlss(crate::render::lacks_dlss()) {
        crate::panels::notice("DLSS", text);
    }
    if LITTLE_ROOM.load(Relaxed) {
        crate::panels::notice("Graphics driver", little_room(PROFILE.get().map(String::as_str)));
    }
    if CLOSED.load(Relaxed) {
        crate::panels::notice("Graphics driver", "Could not check the NVIDIA shader heap without admin rights. Run Fix-NVIDIA-ShaderHeap.cmd if you hit Device Lost crashes.");
    }
    if NO_FILES.load(Relaxed) {
        crate::panels::notice("Graphics driver", "NVIDIA's shader cache is off, so every start is slow. NVIDIA Control Panel > Manage 3D settings > Shader Cache Size: Driver Default.");
    }
    if let Some((runs, made_for)) = slow_memory() {
        crate::panels::notice("Memory", format!("It runs at {runs} MT/s and is made for {made_for}: XMP or EXPO is off in the BIOS."));
    }
}

/// The PC's memory is slower than it is made for: what it runs at, and what it is made for (million transfers a second).
pub(crate) fn slow_memory() -> Option<(u16, u16)> {
    static SAID: OnceLock<Option<(u16, u16)>> = OnceLock::new();
    *SAID.get_or_init(|| {
        // SAFETY: a question that writes no more than there is room for.
        let size = unsafe { GetSystemFirmwareTable(RSMB, 0, std::ptr::null_mut(), 0) } as usize;
        let mut table = vec![0; size.min(4 << 20)];
        // SAFETY: as above.
        let size = unsafe { GetSystemFirmwareTable(RSMB, 0, table.as_mut_ptr(), table.len() as u32) } as usize;
        // (Eight bytes about the table come first.)
        slower(table.get(8..size.min(table.len()))?)
    })
}

/// The slowest stick that runs clearly below what it is made for. (System Management BIOS, structures of kind 17.)
fn slower(table: &[u8]) -> Option<(u16, u16)> {
    const STICK: u8 = 17;
    let (mut rest, mut slowest) = (table, None::<(u16, u16)>);
    while let [kind, len, ..] = *rest {
        let len = usize::from(len);
        if len < 4 || len > rest.len() {
            break;
        }
        let word = |at: usize| u16::from_le_bytes([rest[at], rest[at + 1]]);
        if kind == STICK && len >= 0x22 {
            let (size, made_for, runs) = (word(0x0c), word(0x15), word(0x20));
            // (Nought: an empty place; all ones: not known.)
            let known = size != 0 && size != 0xffff && (2400..20000).contains(&made_for) && runs >= 1600;
            if known && runs.saturating_add(200) < made_for && slowest.is_none_or(|(least, _)| runs < least) {
                slowest = Some((runs, made_for));
            }
        }
        // Its texts follow, and two noughts.
        let Some(end) = rest[len..].windows(2).position(|two| two == [0, 0]) else { break };
        rest = &rest[len + end + 2..];
    }
    slowest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stick(size: u16, made_for: u16, runs: u16, texts: &[u8]) -> Vec<u8> {
        let mut s = vec![0; 0x28];
        (s[0], s[1]) = (17, 0x28);
        for (at, value) in [(0x0c, size), (0x15, made_for), (0x20, runs)] {
            s[at..at + 2].copy_from_slice(&u16::to_le_bytes(value));
        }
        [&s, texts, &[0, 0]].concat()
    }

    #[test]
    fn a_small_card_is_told_what_it_has_instead() {
        assert_eq!(small_card(&[], 8151 << 20, None), None);
        let (_, text) = small_card(&[Held::Console, Held::Resolution, Held::FrameGeneration, Held::Rays], 8151 << 20, Some((2560, 1080))).unwrap();
        assert!(text.contains("8 GB") && text.contains("Series S, 2560x1080, ") && !text.contains('{') && !text.contains("advice."), "{text}");
        assert!(small_card(&[Held::Rays], 6141 << 20, None).unwrap().1.contains("6 GB"));
    }

    #[test]
    fn a_card_that_could_have_dlss_is_told_what_it_lacks() {
        use crate::render::Lack;
        assert_eq!(without_dlss(None), None);
        let [file, driver] = [Lack::File, Lack::Driver].map(|lack| without_dlss(Some((lack, "FSR".into()))).unwrap());
        assert!(file.contains("Get-NVIDIA-DLSS.cmd") && file.contains("FSR") && !file.contains('{'), "{file}");
        assert!(driver.contains("FSR") && driver != file && !driver.contains("advice."), "{driver}");
        for key in ["advice.dlss.refused", "advice.dlss.own"] {
            assert!(xiaohu_native_core::i18n::lookup(key).is_some(), "{key}");
        }
    }

    #[test]
    fn little_room_names_the_profile_the_driver_goes_by() {
        assert_eq!(little_room(Some("Some game")), "Its room for shaders in its profile \"Some game\" is small. The launcher's tool for the shader heap raises it.");
        assert_eq!(little_room(Some(&"x".repeat(2000))), little_room(Some(&"x".repeat(32))));
        assert_eq!(little_room(None), "Its room for shaders is small. The launcher's tool for the shader heap raises it.");
    }

    #[test]
    fn the_slowest_stick_that_could_be_faster_is_named() {
        let bios = [&[0, 5, 0, 0, 9][..], b"maker\0one", &[0, 0]].concat();
        let all = [bios.clone(), stick(16384, 6000, 4800, b"A1"), stick(16384, 6000, 3600, b""), stick(0, 6000, 1600, b"")].concat();
        assert_eq!(slower(&all), Some((3600, 6000)));
        assert_eq!(slower(&[bios, stick(16384, 3200, 3200, b"A1"), stick(0xffff, 6000, 3200, b"")].concat()), None);
        assert_eq!((slower(&all[..20]), slower(&[17, 2])), (None, None));
    }
}
