//! Gives `xiaohu_gpu::moment` and `xiaohu_gpu::guard` what the title knows of
//! the moment: from its game tick (`crate::settings::asking`) and from its
//! render thread as it begins a frame ([`render_frame_begins`]). It only reads
//! the title (but for lowered detail that it gives back), build 1.0.2.1 only,
//! and only while something wants it.
//!
//! The image's place is kept here whatever the player holds in the hands: the
//! mouse's own hooks (`crate::mousehook`, `crate::mapmouse`) are not placed
//! for a controller alone, and with their base a menu would be missed there.
//!
//! The title's "game tick" here is the condition of a job of its frame, on
//! whatever thread takes that job. So on neither of the two threads anything
//! the title could let go of is read as it is: the pauses, the cameras, the
//! scenes and the fade lie in the image itself, the HUD, the input contexts and
//! the player are copied through the kernel. That costs a call each, so the
//! render thread looks at the last three only when no tick came since its last
//! frame ([`guard::ticked`]); else it has what the tick saw.
//!
//! `XIAOHU_MOMENT_PROBE=1` logs each change of what is read, on both threads.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use xiaohu_gpu::guard::{self, sign};
use xiaohu_gpu::moment;

use crate::namehash::joaat;

/// The image, once it is known to be build 1.0.2.1 (0: not).
static BASE: AtomicUsize = AtomicUsize::new(0);

/// What is read, a bit each, before it is taken for a [`sign`].
mod raw {
    pub const FRONTEND: u32 = 1 << 0;
    pub const USER_PAUSE: u32 = 1 << 1;
    pub const MENU_PAUSE: u32 = 1 << 2;
    pub const SYS_PAUSE: u32 = 1 << 3;
    pub const NO_PLAYER: u32 = 1 << 4;
    pub const OVERLAY: u32 = 1 << 5;
    pub const HUD_PAUSE: u32 = 1 << 6;
    pub const HUD_SHOP: u32 = 1 << 7;
    /// The HUD's own "map" part. Only for the probe: whether it is also shown
    /// in play, as the small map, is not known.
    pub const HUD_MAP: u32 = 1 << 8;
    pub const MOUSE_MAP: u32 = 1 << 9;
    pub const OTHER_CAMERA: u32 = 1 << 10;
    pub const CONTEXT_PHOTO: u32 = 1 << 11;
    pub const CONTEXT_FEED: u32 = 1 << 12;
    pub const CONTEXT_MAP: u32 = 1 << 13;
    pub const CONTEXT_FRONTEND: u32 = 1 << 14;
    pub const CONTEXT_CUTSCENE: u32 = 1 << 15;
    pub const CONTEXT_AIM: u32 = 1 << 16;
    pub const CONTEXT_LOCK_ON: u32 = 1 << 17;
    /// A screen by our input rules (`crate::inputrules`).
    pub const CONTEXT_MENU: u32 = 1 << 18;
    pub const CONTEXT_NO_CONTROL: u32 = 1 << 19;
    pub const CONTEXT_PHONE_CAMERA: u32 = 1 << 20;
    pub const SCENE: u32 = 1 << 21;
    pub const CUT: u32 = 1 << 22;
    pub const FADE: u32 = 1 << 23;
    /// The HUD, or any input context, is not there or could not be read,
    /// though there is a player and nothing is paused.
    pub const NO_HUD: u32 = 1 << 24;
    pub const NO_CONTEXT: u32 = 1 << 25;
    /// Beside `FADE`: it covers nothing. Only for the log.
    pub const FADE_BARE: u32 = 1 << 26;

    pub const NAMES: [&str; 27] = [
        "front end",
        "user pause",
        "menu pause",
        "system pause",
        "no player",
        "our menu",
        "HUD pause menu",
        "HUD shop menu",
        "HUD map",
        "map by the mouse's hook",
        "another camera",
        "PhotoMode",
        "PhotoFeed",
        "map",
        "FrontendMenu",
        "CUTSCENE",
        "PrecisionAimContext",
        "InteractionLockOn",
        "context of a screen",
        "NoPlayerControl",
        "the phone's camera",
        "scene plays",
        "camera cut",
        "fade",
        "no HUD",
        "no context",
        "fade that covers nothing",
    ];
}

/// The input contexts looked for (`keymap_context_actions.tsv`).
const PHOTO_MODE: u32 = joaat("PhotoMode");
/// Full screens of the title's photo page, not Photo Mode.
const PHOTO_FEED: [u32; 3] = [
    joaat("PhotoFeed"),
    joaat("PhotoFeedFullscreen"),
    joaat("PhotoFeedOptions"),
];
const MAP: u32 = joaat("map");
const FRONTEND_MENU: u32 = joaat("FrontendMenu");
const AIM: u32 = joaat("PrecisionAimContext");
const LOCK_ON: u32 = joaat("InteractionLockOn");
/// A script has taken the controls away. In every set of contexts seen in play
/// one of the player's own is on instead (`OnFoot`, `InVehicle`), so walking,
/// driving, aiming and shooting do not show it.
const NO_CONTROL: u32 = joaat("NoPlayerControl");
/// The picture is the phone's, taken by the player: as good as Photo Mode.
const PHONE_CAMERA: [u32; 2] = [
    joaat("CellPhoneCamera"),
    joaat("CellPhoneCameraThirdPerson"),
];
/// The contexts of the title's group `CUTSCENE`. (`0xD454DC2B` is the group:
/// no context has that hash.)
const CUTSCENES: [u32; 4] = [0xC7F3_B67E, 0xE4CC_AC93, 0x06A2_084F, 0x7191_72B0];

fn raw_of_contexts(contexts: &[u32]) -> u32 {
    contexts.iter().fold(0, |bits, context| {
        bits | match *context {
            PHOTO_MODE => raw::CONTEXT_PHOTO,
            MAP => raw::CONTEXT_MAP,
            FRONTEND_MENU => raw::CONTEXT_FRONTEND,
            AIM => raw::CONTEXT_AIM,
            LOCK_ON => raw::CONTEXT_LOCK_ON,
            c if PHOTO_FEED.contains(&c) => raw::CONTEXT_FEED,
            c if CUTSCENES.contains(&c) => raw::CONTEXT_CUTSCENE,
            NO_CONTROL => raw::CONTEXT_NO_CONTROL,
            c if PHONE_CAMERA.contains(&c) => raw::CONTEXT_PHONE_CAMERA,
            // What lets the mouse go: the shops, the wardrobe, the cash
            // machine, documents, warnings... A context of play that did so
            // would leave the player without a camera.
            c if crate::inputrules::ui_menu_context(c)
                || crate::inputrules::menu_cursor_data(c).is_some() =>
            {
                raw::CONTEXT_MENU
            }
            _ => 0,
        }
    })
}

/// A context under another one of its stack. A cutscene or Photo Mode is not
/// over because a warning lies on it; whether anything else goes on there is
/// not known (the base of a stack may stay for ever).
fn raw_of_covered(context: u32) -> u32 {
    raw_of_contexts(&[context]) & (raw::CONTEXT_PHOTO | raw::CONTEXT_CUTSCENE)
}

fn signs_of(raw: u32) -> u32 {
    let mut signs = 0;
    for (bits, sign) in [
        (
            raw::FRONTEND | raw::USER_PAUSE | raw::MENU_PAUSE | raw::SYS_PAUSE,
            sign::PAUSED,
        ),
        (raw::NO_PLAYER, sign::LOADING),
        (raw::OVERLAY, sign::OVERLAY),
        (
            raw::HUD_PAUSE
                | raw::HUD_SHOP
                | raw::CONTEXT_FRONTEND
                | raw::CONTEXT_FEED
                | raw::CONTEXT_MENU,
            sign::MENU,
        ),
        (raw::MOUSE_MAP | raw::CONTEXT_MAP, sign::MAP),
        (raw::CONTEXT_PHOTO | raw::CONTEXT_PHONE_CAMERA, sign::PHOTO),
        (
            raw::OTHER_CAMERA | raw::CONTEXT_CUTSCENE | raw::SCENE | raw::CONTEXT_NO_CONTROL,
            sign::CUTSCENE,
        ),
        (raw::CUT, sign::CUT),
        (raw::FADE, sign::FADE),
        (raw::NO_HUD | raw::NO_CONTEXT, sign::UNKNOWN),
        (raw::CONTEXT_AIM, sign::AIM),
        (raw::CONTEXT_LOCK_ON, sign::LOCK_ON),
    ] {
        if raw & bits != 0 {
            signs |= sign;
        }
    }
    signs
}

/// For the hold's line in the log (`guard::note_read`): of what was read, that
/// which by itself makes the tick the title's own. A fade is told as one of two.
fn lets_go(raw: u32) -> u32 {
    static BITS: OnceLock<u32> = OnceLock::new();
    let bits = *BITS.get_or_init(|| {
        (0..raw::NAMES.len())
            .map(|i| 1u32 << i)
            .filter(|&bit| signs_of(bit) & guard::OWN_WAY != 0)
            .sum()
    });
    if raw & raw::FADE_BARE != 0 {
        raw & bits & !raw::FADE | raw::FADE_BARE
    } else {
        raw & bits
    }
}

/// Whether the player plays, as `Moment::playing` means it.
fn playing(signs: u32) -> bool {
    signs
        & (sign::UNKNOWN
            | sign::OVERLAY
            | sign::LOADING
            | sign::PAUSED
            | sign::MENU
            | sign::MAP
            | sign::PHOTO)
        == 0
}

/// What one look at the title found.
struct Look {
    raw: u32,
    contexts: [u32; crate::mousehook::CONTEXT_MAX_STACKS],
    count: usize,
}

impl Look {
    fn contexts(&self) -> &[u32] {
        &self.contexts[..self.count]
    }
}

/// `bits` of those that are on.
fn bits_of(on: &[(bool, u32)]) -> u32 {
    on.iter()
        .fold(0, |raw, (on, bit)| raw | if *on { *bit } else { 0 })
}

/// What lies in the image itself: some plain reads.
///
/// # Safety
/// `base` is the mapped 1.0.2.1 image.
unsafe fn look_at_image(base: usize) -> u32 {
    // SAFETY: the caller's.
    let (stops, other_camera, [scene, cut, fade], bare) = unsafe {
        (
            crate::vehicle::stops(base),
            crate::vehicle::other_camera_draws(base),
            crate::vehicle::picture_signs(base),
            crate::vehicle::fade_covers_nothing(base),
        )
    };
    bits_of(&[
        (stops[0], raw::FRONTEND),
        (stops[1], raw::USER_PAUSE),
        (stops[2], raw::MENU_PAUSE),
        (stops[3], raw::SYS_PAUSE),
        (stops[4], raw::NO_PLAYER),
        (crate::settings::is_open(), raw::OVERLAY),
        (crate::mapmouse::is_map_active(), raw::MOUSE_MAP),
        (other_camera, raw::OTHER_CAMERA),
        (scene, raw::SCENE),
        (cut, raw::CUT),
        (fade, raw::FADE),
        (fade && bare, raw::FADE_BARE),
    ])
}

/// What the HUD and the input contexts add to `raw`. Where the front end or a
/// pause is on, or no player is there, the HUD is not looked at: the title may
/// be taking it down, and the answer is known.
fn raw_of_rest(raw: u32, menus: Option<[bool; 3]>, contexts: &[u32]) -> u32 {
    let menus = match menus {
        Some(menus) => bits_of(&[
            (menus[0], raw::HUD_PAUSE),
            (menus[1], raw::HUD_SHOP),
            (menus[2], raw::HUD_MAP),
        ]),
        None if raw & STOPS != 0 => 0,
        None => raw::NO_HUD,
    };
    let none = contexts.is_empty() && raw & STOPS == 0;
    menus | raw_of_contexts(contexts) | if none { raw::NO_CONTEXT } else { 0 }
}

const STOPS: u32 =
    raw::FRONTEND | raw::USER_PAUSE | raw::MENU_PAUSE | raw::SYS_PAUSE | raw::NO_PLAYER;

/// `whole`: the HUD and the input contexts too.
///
/// # Safety
/// `base` is the mapped 1.0.2.1 image.
unsafe fn look(base: usize, whole: bool) -> Look {
    let mut seen = Look {
        // SAFETY: the caller's.
        raw: unsafe { look_at_image(base) },
        contexts: [0u32; crate::mousehook::CONTEXT_MAX_STACKS],
        count: 0,
    };
    if !whole {
        return seen;
    }
    let mut covered = 0;
    // SAFETY: the caller's.
    let menus = unsafe {
        seen.count = crate::mousehook::contexts_on(base, &mut seen.contexts, |context| {
            covered |= raw_of_covered(context);
        });
        if seen.raw & STOPS == 0 {
            crate::mousehook::menus_shown(base)
        } else {
            None
        }
    };
    seen.raw |= covered | raw_of_rest(seen.raw, menus, seen.contexts());
    seen
}

/// Whether the player plays and nothing else goes on: no menu, map, scene, fade,
/// pause, loading or aiming, and all of it could be read. (A fade that covers
/// nothing may stay behind for ever and counts for nothing.)
///
/// # Safety
/// `base` is the mapped 1.0.2.1 image.
pub(crate) unsafe fn plain_play(base: usize) -> bool {
    // SAFETY: the caller's.
    plain(unsafe { look(base, true) }.raw)
}

fn plain(raw: u32) -> bool {
    let bare = if raw & raw::FADE_BARE != 0 { raw::FADE } else { 0 };
    signs_of(raw & !bare) == 0
}

/// Whether one of the switches rests work at a pace of its own, without the
/// load governor (`xiaohu_core::console_pace` and the five it stands for).
fn rests_by_a_switch() -> bool {
    use xiaohu_core::console_pace::{HOLD, HZ, said};
    [
        (["XIAOHU_FACE_NET_HZ", "VICTORY_FACE_NET_HZ"], HZ),
        (["XIAOHU_LIGHT_CHECK_HZ", "VICTORY_LIGHT_CHECK_HZ"], HZ),
        (["XIAOHU_LIGHT_CACHE_HZ", "VICTORY_LIGHT_CACHE_HZ"], HZ),
        (["XIAOHU_WATER_UNSEEN_HZ", "VICTORY_WATER_UNSEEN_HZ"], HZ),
        (["XIAOHU_PUDDLE_MAP_HOLD", "VICTORY_PUDDLE_MAP_HOLD"], HOLD),
    ]
    .into_iter()
    .any(|(names, at_pace)| said(&names, at_pace).is_some_and(|v| !is_off(&v)))
}

fn is_off(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "0" | "off" | "false" | "no"
    )
}

/// Keeps the image's place, if it is a build whose player we can read.
///
/// # Safety
/// `base` is the mapped title image.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    // The guard has to know a cutscene for these too.
    if guard::corrects() && rests_by_a_switch() {
        moment::want();
    }
    if crate::vehicle::knows_build(blake3_hex) {
        BASE.store(base, Ordering::Release);
        // SAFETY: the record lies in the image's own data, which is never unmapped.
        unsafe { xiaohu_gpu::planes::watch_fade(base + crate::vehicle::FADE_RECORD) };
    } else if guard::wanted() {
        tracing::warn!("moment: not for this build, nothing that follows speed does anything");
    }
}

/// For the tick trace: the title's pools of people and vehicles (a pointer to each; how many
/// it holds at [`POOL_HOLDS`]), the hour and minute of its clock, and the two kinds of weather
/// it mixes.
const PEOPLE: usize = 0xABB_6918;
const VEHICLES: usize = 0xABB_E8C8;
const POOL_HOLDS: u64 = 0x10;
const HOUR: usize = 0xAB5_CDC0 + 16;
const WEATHERS: usize = 0xAB4_6190;

/// # Safety
/// `base` is the mapped 1.0.2.1 image.
unsafe fn world(base: usize) -> xiaohu_gpu::tick_trace::World {
    // SAFETY: globals of that image; what the pools' pointers name comes through the kernel.
    unsafe {
        let holds = |pool: usize| {
            let at = ((base + pool) as *const u64).read_volatile();
            if at == 0 {
                return 0;
            }
            crate::process_memory::peek::<true, u32>(at.wrapping_add(POOL_HOLDS)).unwrap_or(0)
        };
        let [hour, minute] = ((base + HOUR) as *const [i32; 2]).read_volatile();
        xiaohu_gpu::tick_trace::World {
            people: holds(PEOPLE),
            vehicles: holds(VEHICLES),
            minute: hour.wrapping_mul(60).wrapping_add(minute),
            weathers: ((base + WEATHERS) as *const [u32; 2]).read_volatile(),
        }
    }
}

/// Game ticks seen, for the probe.
static TICKS: AtomicU32 = AtomicU32::new(0);

/// One game tick of the title.
pub(crate) fn frame() {
    if !guard::wanted() {
        return;
    }
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return;
    }
    let from = Instant::now();
    // SAFETY: `BASE` is set only for the build the reads are for.
    let seen = unsafe { look(base, true) };
    let took = from.elapsed();
    let signs = signs_of(seen.raw);
    guard::note_tick(signs);
    guard::note_read(lets_go(seen.raw), &raw::NAMES);
    if guard::probe() {
        TICKS.fetch_add(1, Ordering::Relaxed);
        static LAST: Mutex<Last> = Mutex::new(Last::NEW);
        say("game tick", &LAST, &seen, guard::now().frame, took);
    }
    if !moment::wanted() {
        return;
    }
    // SAFETY: as above.
    let mut input = unsafe { crate::vehicle::moment_input(base, playing(signs)) };
    if guard::corrects() {
        input.cinematic |= input.playing && signs & (sign::CUTSCENE | sign::FADE) != 0;
        input.aims = signs & (sign::AIM | sign::LOCK_ON) != 0;
    }
    moment::sample(input);
    if xiaohu_gpu::tick_trace::wanted() {
        // SAFETY: as above.
        xiaohu_gpu::tick_trace::note_world(unsafe { world(base) });
    }
    xiaohu_gpu::load_governor::frame();
}

/// The title's render thread begins a frame: `cameras` gives the camera record
/// its render threads use now and the other one. Before
/// `xiaohu_gpu::turns::frame_begins`, which goes by what is settled here.
pub fn render_frame_begins(cameras: impl FnOnce() -> [Option<crate::dlssfg::Camera>; 2]) {
    if !guard::wanted() {
        return;
    }
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        guard::frame_begins(sign::UNKNOWN, [None; 2]);
        return;
    }
    let from = Instant::now();
    // (The probe compares the two threads, so there both look at all.)
    let whole = !guard::ticked() || guard::probe();
    // SAFETY: `BASE` is set only for the build the reads are for.
    let seen = unsafe { look(base, whole) };
    let took = from.elapsed();
    let verdict = guard::frame_begins(signs_of(seen.raw), cameras());
    if verdict.own_way && guard::corrects() {
        // The title's tick may stand still now, and it alone lowers detail.
        crate::settings::detail_home();
    }
    if guard::probe() {
        static LAST: Mutex<Last> = Mutex::new(Last::NEW);
        say("render frame", &LAST, &seen, verdict.frame, took);
    }
}

/// What the probe said last of one of the two threads.
struct Last {
    raw: u32,
    contexts: Vec<u32>,
    looks: u32,
    longest_us: u128,
    all_us: u128,
}

impl Last {
    const NEW: Self = Self {
        raw: 0,
        contexts: Vec::new(),
        looks: 0,
        longest_us: 0,
        all_us: 0,
    };
}

/// The probe's line about a change of what is read, and every 600 looks one
/// about what looking costs.
fn say(at: &str, last: &Mutex<Last>, seen: &Look, frame: u32, took: std::time::Duration) {
    let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
    let us = took.as_micros();
    last.looks += 1;
    last.all_us += us;
    last.longest_us = last.longest_us.max(us);
    if last.looks == 600 {
        tracing::info!(
            at,
            frame,
            ticks = TICKS.load(Ordering::Relaxed),
            mean_us = format_args!("{:.1}", last.all_us as f64 / 600.0),
            longest_us = last.longest_us as u64,
            contexts = seen.count,
            "moment probe: what 600 looks at the title cost"
        );
        (last.looks, last.longest_us, last.all_us) = (0, 0, 0);
    }
    if last.raw == seen.raw && last.contexts == seen.contexts() {
        return;
    }
    if guard::may_say() {
        tracing::info!(
            at,
            frame,
            ticks = TICKS.load(Ordering::Relaxed),
            on = sign::named(&raw::NAMES, seen.raw & !last.raw).as_str(),
            off = sign::named(&raw::NAMES, last.raw & !seen.raw).as_str(),
            contexts = contexts_text(seen.contexts()).as_str(),
            "moment probe: read"
        );
    }
    last.raw = seen.raw;
    last.contexts.clear();
    last.contexts.extend_from_slice(seen.contexts());
}

/// The contexts by name, those without one by hash.
fn contexts_text(contexts: &[u32]) -> String {
    contexts
        .iter()
        .map(|&hash| match crate::inputrules::context(hash) {
            Some(c) if !c.name.is_empty() => c.name.to_owned(),
            _ => format!("{hash:08X}"),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_contexts_are_those_of_the_titles_table() {
        for (hash, name) in [
            (PHOTO_MODE, "PhotoMode"),
            (PHOTO_FEED[0], "PhotoFeed"),
            (PHOTO_FEED[1], "PhotoFeedFullscreen"),
            (PHOTO_FEED[2], "PhotoFeedOptions"),
            (MAP, "map"),
            (FRONTEND_MENU, "FrontendMenu"),
            (AIM, "PrecisionAimContext"),
            (LOCK_ON, "InteractionLockOn"),
        ] {
            assert_eq!(crate::inputrules::context(hash).map(|c| c.name), Some(name));
        }
        assert_eq!(PHOTO_MODE, 0xE1B6_886F);
        for hash in CUTSCENES {
            assert_eq!(
                crate::inputrules::context(hash).map(|c| c.group),
                Some(joaat("CUTSCENE")),
                "{hash:08X}"
            );
        }
        assert!(
            crate::inputrules::context(joaat("CUTSCENE")).is_none(),
            "the group is no context"
        );
    }

    #[test]
    fn plain_play_is_play_with_nothing_on_it() {
        for raw in [0, raw::HUD_MAP, raw::FADE | raw::FADE_BARE] {
            assert!(plain(raw), "{raw:#x}");
        }
        for raw in [
            raw::FADE,
            raw::SCENE,
            raw::NO_PLAYER,
            raw::MENU_PAUSE,
            raw::OVERLAY,
            raw::MOUSE_MAP,
            raw::CONTEXT_MENU,
            raw::CONTEXT_NO_CONTROL,
            raw::CONTEXT_AIM,
            raw::NO_HUD,
        ] {
            assert!(!plain(raw), "{raw:#x}");
        }
    }

    #[test]
    fn contexts_of_play_are_no_sign() {
        // All that was seen on in play without a screen (`crate::inputrules`),
        // but for the lock-on and the aim, which are signs that stop no rest.
        let play = [
            joaat("OnFoot"),
            joaat("InVehicle"),
            joaat("PARACHUTE"),
            joaat("AnimalControlSet"),
            joaat("HudQuickSelectMenu"),
            0x9914_3149,
            0x3053_af51,
            0xf4fd_c93b,
            0xd8f9_e406,
            0x632d_f0af,
            0xc13c_308e,
            0x44b3_5e8f,
            0x7b73_cede,
            0xa1d3_a97d,
        ];
        for context in play {
            assert_eq!(raw_of_contexts(&[context]), 0, "{context:08X}");
        }
        assert_eq!(
            raw_of_contexts(&[joaat("OnFoot"), PHOTO_MODE]),
            raw::CONTEXT_PHOTO
        );
        assert_eq!(
            raw_of_contexts(&[joaat("InVehicle"), LOCK_ON, AIM]),
            raw::CONTEXT_LOCK_ON | raw::CONTEXT_AIM
        );
        assert_eq!(raw_of_contexts(&[CUTSCENES[2]]), raw::CONTEXT_CUTSCENE);
        for context in CUTSCENES.into_iter().chain([PHOTO_MODE]) {
            assert_ne!(raw_of_covered(context), 0, "{context:08X}");
        }
        assert_eq!(
            raw_of_covered(NO_CONTROL) | raw_of_covered(FRONTEND_MENU),
            0
        );
    }

    #[test]
    fn screens_and_what_a_script_does_are_the_titles_own_way() {
        for (screen, sign) in [
            ("ShopCatalogue", sign::MENU),
            ("ShopMenu", sign::MENU),
            ("Wardrobe", sign::MENU),
            ("ATM_UI", sign::MENU),
            ("LaptopUI", sign::MENU),
            ("TaskLogMenu", sign::MENU),
            ("InspectItem", sign::MENU),
            ("GameMenu", sign::MENU),
            ("StatusFeedMessage", sign::MENU),
            ("FrontendMenu", sign::MENU),
            ("PhotoFeed", sign::MENU),
            ("map", sign::MAP),
            ("PhotoMode", sign::PHOTO),
            ("CellPhoneCamera", sign::PHOTO),
            ("NoPlayerControl", sign::CUTSCENE),
        ] {
            assert_eq!(
                signs_of(raw_of_contexts(&[joaat(screen)])),
                sign,
                "{screen}"
            );
        }
        // A shop on foot: the context of play below stays on.
        let shop = raw_of_contexts(&["OnFoot", "NoPlayerControl", "ShopCatalogue"].map(joaat));
        assert!(!playing(signs_of(shop)));
    }

    /// No HUD and no context in play is not "no menu"; in a pause or a load,
    /// where the HUD is left alone, it says nothing.
    #[test]
    fn what_cannot_be_read_closes_and_a_pause_is_only_a_pause() {
        let foot = [joaat("OnFoot")];
        assert_eq!(raw_of_rest(0, Some([false; 3]), &foot), 0);
        assert_eq!(raw_of_rest(0, None, &foot), raw::NO_HUD);
        assert_eq!(raw_of_rest(0, Some([false; 3]), &[]), raw::NO_CONTEXT);
        assert_eq!(signs_of(raw::NO_HUD), sign::UNKNOWN);
        assert_eq!(
            raw_of_rest(0, Some([true, true, false]), &foot),
            raw::HUD_PAUSE | raw::HUD_SHOP
        );
        for stop in 0..5 {
            assert_eq!(raw_of_rest(1 << stop, None, &[]), 0);
        }
    }

    #[test]
    fn off_is_off_however_it_is_written() {
        for off in ["0", "off", "OFF", " Off ", "False", "NO"] {
            assert!(is_off(off), "{off}");
        }
        assert!(!is_off("30") && !is_off("on"));
    }

    #[test]
    fn each_thing_read_is_the_sign_it_stands_for() {
        assert_eq!(raw::FADE_BARE, 1 << (raw::NAMES.len() - 1));
        for i in 0..raw::NAMES.len() {
            let bit = 1u32 << i;
            let signs = signs_of(bit);
            match bit {
                // Not known to be more than the small map of play.
                // The other is only ever there beside the fade itself.
                raw::HUD_MAP | raw::FADE_BARE => assert_eq!(signs, 0),
                raw::CONTEXT_AIM | raw::CONTEXT_LOCK_ON => {
                    assert!(signs != 0 && signs & guard::OWN_WAY == 0 && playing(signs));
                }
                raw::OTHER_CAMERA
                | raw::CONTEXT_CUTSCENE
                | raw::SCENE
                | raw::CONTEXT_NO_CONTROL => {
                    assert_eq!(signs, sign::CUTSCENE);
                    assert!(playing(signs), "a cutscene is `cinematic`, not a pause");
                }
                raw::FADE => assert!(signs & guard::OWN_WAY != 0 && playing(signs)),
                // A frame, not a state.
                raw::CUT => assert!(signs == sign::CUT && playing(signs)),
                _ => assert!(
                    signs & guard::OWN_WAY != 0 && !playing(signs),
                    "{}",
                    raw::NAMES[i]
                ),
            }
        }
        assert_eq!(signs_of(0), 0);
        assert!(playing(0) && !playing(sign::UNKNOWN));
    }

    #[test]
    fn the_log_is_told_what_lets_go_and_a_fade_once() {
        for raw in [
            raw::OTHER_CAMERA,
            raw::SCENE,
            raw::CONTEXT_NO_CONTROL,
            raw::CONTEXT_CUTSCENE,
            raw::FADE,
            raw::USER_PAUSE,
        ] {
            assert_eq!(lets_go(raw), raw);
        }
        assert_eq!(
            lets_go(raw::FADE | raw::FADE_BARE | raw::SCENE),
            raw::FADE_BARE | raw::SCENE
        );
        // Aiming, a cut and the small map let nothing go.
        assert_eq!(
            lets_go(raw::CONTEXT_AIM | raw::CONTEXT_LOCK_ON | raw::CUT | raw::HUD_MAP),
            0
        );
    }

    #[test]
    fn contexts_are_named_where_the_table_has_a_name() {
        assert_eq!(
            contexts_text(&[PHOTO_MODE, CUTSCENES[0]]),
            "PhotoMode C7F3B67E"
        );
    }
}
