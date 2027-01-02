//! The title's own compute beside its draws, on a queue of the card of its own, with more recording threads than the title was built with
//! (`XIAOHU_NATIVE_SECOND_QUEUE`; ours, from the translating engine, GPL-3.0-or-later).
//!
//! The title can record some of a frame's dispatches into lists for compute queues, and the renderer has those queues ([`crate::render`],
//! `submit.rs`). But [`super::threads`] gives the title more recording threads, and each would have a second context for such lists: its tables have
//! places for twelve contexts, eight threads and the render thread need seventeen. So the title's switch for all of it was turned off. Here the tables
//! get eighteen places and the switch stays on.
//!
//! Our classic engine has the same (`XIAOHU_SECOND_QUEUE`, by itself on NVIDIA cards from 10 GB on): 1.24 ms less of a frame of 22 on an RTX 4070, turning on the
//! spot, 27 Dec 2026. An older form of it, with waits between the two queues that were that engine's own, had cost the even pace (10 Dec: the
//! slowest hundredth of the frames 28 to 30 ms instead of 24 to 26). Those waits were never here: the queues wait for each other where the title says so.
//! **In this engine it won nothing at first** ([`BY_ITSELF`]). 30 Dec 2026, RTX 4070, 1440p with rays, 300 s: 49.5 frames a second with it,
//! 49.4 to 49.7 without. Beware of turns: in one run in which it goes on and off, frames are 1.0 to 1.4 ms shorter with it, but there the frames without
//! it are slower than where it was never put in place. Only whole runs tell.
//! One reason: where these queues are, our lists ended at every change of kind of the engine's own, also in frames in which nothing went to the queues. Since
//! 30 Dec 2026 they can go on there (`render/hooks.rs`, `lists_go_on`), and by themselves since 31 Dec: 56.0 frames a second with that and four parts more, 55.1 without them.
//! So it is on by itself on the PCs of [`is_for`], and there alone.
//! F1 > Picture has a row for who wants to try it, a beta.
//!
//! **After a bad end** that row goes off, and stays off until the player turns it on again: a run that has the queue because of the row or by itself leaves a
//! note as the game begins, and a good end takes it away ([`begins`], [`ended`], [`ended_badly`]). The rows of [`super::far_detail`] and
//! [`super::light_halves`] go by the same note.
//!
//! `XIAOHU_NATIVE_PC_PARTS=second_queue` has it take turns in one run ([`taken_over`]).
//!
//! The places and why each is changed are in [`xiaohu_native_game::subrender_async::AsyncSlots`]; the order here:
//!
//! 1. Before anything is written, every byte this relies on is compared with the image ([`checked`]); one differs and async compute
//!    stays off as before.
//! 2. The arrays by context index and by compute id are moved with the recording threads' own (`threads`, step 1: one `move_data`, which
//!    recounts their references over the whole image and refuses on a count the table does not give); a canary follows each one's last
//!    element ([`moved_in`]).
//! 3. [`keep`]: the takers and givers of indices and compute ids become ours (eighteen indices, ids 5 to 13, the lowest free first; none
//!    free stops the process with a line saying so, never -1), the state records get eighteen rows, the compute-id tests take 5 to 13. The
//!    async queue's rows are made nine when the title makes the queue ([`queue_made`]).
//!
//! A state record is longer then, and whoever looks for what lies behind its rows asks [`row_bytes`].

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use xiaohu_native_game::subrender_async::{AsyncSlots, ByContext, async_slots};

use super::parts::{Part, QUEUE_MORE_4, QUEUE_MORE_8, QUEUE_MORE_200, QUEUE_MORE_400, QUEUE_MORE_8000, SECOND_QUEUE};

const SWITCH: &str = "XIAOHU_NATIVE_SECOND_QUEUE";

/// Where nobody chose the row in F1, it is on on the PCs of [`is_for`]. `XIAOHU_NATIVE_SECOND_QUEUE_BY_ITSELF=0`: nowhere.
const BY_ITSELF: &str = "XIAOHU_NATIVE_SECOND_QUEUE_BY_ITSELF";

/// A card of 10 GB says some 10,050 MB, one of 8 GB at most 8,200: the least it was measured with.
const LEAST_MB: u64 = 9_500;
const NVIDIA: u32 = 0x10de;

/// What the rule goes by. All of it is known before there is a device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Pc {
    /// The maker and the megabytes of the card that will draw.
    card: Option<(u32, u64)>,
    rtx_40: bool,
    /// Twelve fast processors or fewer: there they hold most frames back, and the queue costs them time.
    few: bool,
    /// The player wants rays. Without them hardly anything is left for the queue to do.
    rays: bool,
    /// The player wants pictures generated. What shows them has the same high rank on the card as the title's compute.
    generates: bool,
    /// The menu has mods switched on. Some look for the title's queue by the first list that goes out.
    mods: bool,
    /// [`FEW_TOO`] is said: few processors do not keep it away.
    few_too: bool,
    /// [`GENERATED_TOO`] is said: generated pictures do not.
    generated_too: bool,
    /// [`MODS_TOO`] is said: mods switched on in the menu do not (with the [`LOOKS_FOR`]-frame guard).
    mods_too: bool,
    /// An RTX 30 and an RTX 50, by name.
    rtx_30: bool,
    rtx_50: bool,
    /// [`RTX_30_TOO`] / [`RTX_50_TOO`] are active (on by themselves from [`LEAST_MB`] on, `=0` takes each series back out).
    rtx_30_too: bool,
    rtx_50_too: bool,
    /// What [`MORE_PCS`] says.
    also: Also,
}

/// `XIAOHU_NATIVE_SECOND_QUEUE_FOR=<words>`: the rule holds for these PCs too, so that the queue is on by itself there if all the rest of it holds. Words with
/// commas between: `mods`, `rtx30`, `rtx50` (both from [`LEAST_MB`] on, as the RTX 40; on by themselves since 4.3.3 via [`RTX_30_TOO`]/[`RTX_50_TOO`]),
/// `rayless`. Nothing by itself.
///
/// * `mods`: they were left out because some look for the title's queue by a list that goes out, and might find one for compute. So with them no pass goes
///   there before the world has been drawn for [`LOOKS_FOR`] frames, and again for as long after a mod came in play ([`mod_came`]).
/// * `rayless`: they were left out because hardly anything was thought to be left to do. On 1 Jan 2027 (RTX 4070, 1704x960, rays on) the passes there came to
///   1.7 ms a frame, and 0.8 of them had to do with the structures for rays: finding out what is seen, skin, hair and wind are there without rays as well.
const MORE_PCS: &str = "XIAOHU_NATIVE_SECOND_QUEUE_FOR";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Also {
    mods: bool,
    rtx_30: bool,
    rtx_50: bool,
    rayless: bool,
}

impl Also {
    /// The words it knows, and those it does not.
    fn of(text: &str) -> (Also, Vec<&str>) {
        let (mut also, mut unknown) = (Also::default(), Vec::new());
        for word in text.split(',').map(str::trim).filter(|word| !word.is_empty()) {
            match word.to_ascii_lowercase().as_str() {
                "mods" => also.mods = true,
                "rtx30" => also.rtx_30 = true,
                "rtx50" => also.rtx_50 = true,
                "rayless" => also.rayless = true,
                _ => unknown.push(word),
            }
        }
        (also, unknown)
    }
}

fn also() -> Also {
    static ALSO: OnceLock<Also> = OnceLock::new();
    *ALSO.get_or_init(|| {
        let said = std::env::var(MORE_PCS).unwrap_or_default();
        let (mut also, unknown) = Also::of(&said);
        also.rayless |= RAYLESS_HAVE_IT;
        if !unknown.is_empty() {
            tracing::warn!("recording threads: {MORE_PCS} knows mods, rtx30, rtx50 and rayless, not {}", unknown.join(", "));
        }
        also
    })
}

/// `XIAOHU_NATIVE_SECOND_QUEUE_FEW=1`: a PC with twelve fast processors or fewer has it by itself too, if the rest of the rule holds. Off by itself: it
/// was measured with sixteen, where the card is the limit; with few the processors may be, and there the queue cost time. For the day a drive with twelve
/// (`XIAOHU_NATIVE_PC_PARTS=second_queue,nothing:60`, rays on) has shown that it wins there as well: then this becomes the rule.
const FEW_TOO: &str = "XIAOHU_NATIVE_SECOND_QUEUE_FEW";

/// `XIAOHU_NATIVE_SECOND_QUEUE_GENERATED=0`: turns off the second queue by itself when generated pictures are on. On by itself with rays on
/// ([`GENERATED_HAVE_IT`]): rays off stays excluded because [`RAYLESS_HAVE_IT`] is `false` (on 1 Jan 2027 rays-off + 2x FG was 0.13 ms worse).
/// With rays on, the compute queues offload 2+ ms; if generated pictures come less evenly beside the high-priority compute queues,
/// `XIAOHU_NATIVE_SECOND_QUEUE_RANK=usual` lowers compute queue priority.
const GENERATED_TOO: &str = "XIAOHU_NATIVE_SECOND_QUEUE_GENERATED";

/// `XIAOHU_NATIVE_SECOND_QUEUE_MODS=0`: turns off the second queue by itself when the menu's mods are on. On by itself ([`MODS_HAVE_IT`]) with the
/// [`LOOKS_FOR`]-frame quiet window (`keep`, `mod_came`) so mods that hook `ExecuteCommandLists` see only graphics lists while capturing the queue.
const MODS_TOO: &str = "XIAOHU_NATIVE_SECOND_QUEUE_MODS";

/// `XIAOHU_NATIVE_SECOND_QUEUE_RTX30=0`: takes RTX 30 cards (`>= LEAST_MB`, incl. 10 GB RTX 3080 at ~10,053 MB) back out of automatic second-queue selection.
/// On by itself ([`RTX_30_HAVE_IT`]) with rays on and the same bad-end safety net (`runs-beside.txt`, `lost_lately`) as RTX 40.
const RTX_30_TOO: &str = "XIAOHU_NATIVE_SECOND_QUEUE_RTX30";

/// `XIAOHU_NATIVE_SECOND_QUEUE_RTX50=0`: takes RTX 50 cards (`>= LEAST_MB`) back out of automatic second-queue selection.
/// On by itself ([`RTX_50_HAVE_IT`]) with rays on and the same bad-end safety net (`runs-beside.txt`, `lost_lately`) as RTX 40.
const RTX_50_TOO: &str = "XIAOHU_NATIVE_SECOND_QUEUE_RTX50";

/// `RAYLESS_HAVE_IT` stays `false` (measured 1 Jan 2027, 4.3.1, RTX 4070: rays off + 2x was 55.5/55.7 vs 56.1/55.9 real fps; rays off alone 0.04 ms).
/// `GENERATED_HAVE_IT` and `MODS_HAVE_IT` each have their own switch (`=0` strikes each independently); both still require rays on and the measured card class.
/// `RTX_30_HAVE_IT` and `RTX_50_HAVE_IT` extend that class to RTX 30 and RTX 50 from [`LEAST_MB`] on (`=0` takes each series out independently).
const RAYLESS_HAVE_IT: bool = false;
const GENERATED_HAVE_IT: bool = true;
const MODS_HAVE_IT: bool = true;
const RTX_30_HAVE_IT: bool = true;
const RTX_50_HAVE_IT: bool = true;

/// `XIAOHU_NATIVE_SECOND_QUEUE_RANK=usual`: the queues for the title's compute have the rank of the one for its draws, and no more the higher one of the window's own queue
/// (`render/screen.rs`, `Front`), for the case that generated pictures come less evenly beside them. By itself they go first, and only so were they measured.
const RANK: &str = "XIAOHU_NATIVE_SECOND_QUEUE_RANK";

/// Whether they go in front of the draws where both have work.
pub(crate) fn goes_first() -> bool {
    static FIRST: OnceLock<bool> = OnceLock::new();
    *FIRST.get_or_init(|| {
        let first = ranks_first(std::env::var(RANK).ok().as_deref());
        if !first {
            tracing::info!("recording threads: the queues for the title's compute have the usual rank ({RANK}=usual)");
        }
        first
    })
}

fn ranks_first(said: Option<&str>) -> bool {
    !said.is_some_and(|word| word.trim().eq_ignore_ascii_case("usual"))
}

/// The PCs on which it is on by itself once [`BY_ITSELF`] says so: RTX 30, 40 and 50 from [`LEAST_MB`] on, with rays.
fn is_for(pc: Pc) -> bool {
    let kind = pc.rtx_40 || (pc.rtx_30 && (pc.rtx_30_too || pc.also.rtx_30)) || (pc.rtx_50 && (pc.rtx_50_too || pc.also.rtx_50));
    let card = kind && pc.card.is_some_and(|(maker, memory)| maker == NVIDIA && memory >= LEAST_MB);
    card && (!pc.few || pc.few_too) && (pc.rays || pc.also.rayless) && (!pc.generates || pc.generated_too) && (!pc.mods || pc.mods_too || pc.also.mods)
}

/// Why it is on or off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    Said(bool),
    /// It takes turns in this run.
    Turns,
    /// By itself: whether it is a PC it was measured on ([`is_for`]).
    Card(bool),
    /// Nobody chose, and it is to be nowhere on by itself ([`BY_ITSELF`]).
    Unmeasured,
    Wine,
    /// The card was lost in the last run (one thing less to look for), or in an earlier one of this version while it was on.
    Lost,
}

impl Why {
    fn on(self) -> bool {
        matches!(self, Why::Said(true) | Why::Turns | Why::Card(true))
    }
}

/// `said`: the switch; `turns`: whether it is one of the parts that take turns; `by_itself`: [`BY_ITSELF`]; `pc`: what the rule goes by.
fn decide(said: Option<&str>, turns: bool, by_itself: bool, pc: Pc, wine: bool, lost: bool) -> Why {
    match said.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => Why::Said(true),
        Some("0" | "off" | "false" | "no") => Why::Said(false),
        // (Nothing, `auto`, or no word it knows.)
        _ if turns => Why::Turns,
        _ if !by_itself => Why::Unmeasured,
        _ if wine => Why::Wine,
        _ if lost => Why::Lost,
        _ => Why::Card(is_for(pc)),
    }
}

static MODS: AtomicBool = AtomicBool::new(false);

/// Whether the menu's file has mods switched on, as it is read.
pub(crate) fn beside_mods(on: bool) {
    MODS.store(on, Ordering::Relaxed);
}

fn this_pc() -> Pc {
    static PC: OnceLock<Pc> = OnceLock::new();
    *PC.get_or_init(|| {
        let [rays, generates] = crate::render::rays_and_pictures_wanted();
        let name = crate::render::card_to_be().map(|(_, name, _)| name).unwrap_or_default();
        let (rtx_40, rtx_30) = (crate::render::is_rtx_40(&name), crate::render::is_rtx_30(&name));
        let rtx_50 = !rtx_40 && crate::render::is_rtx_40_or_50(&name);
        let few_too = xiaohu_native_core::switch::on(FEW_TOO);
        let generated_too = if GENERATED_HAVE_IT { xiaohu_native_core::switch::default_on(GENERATED_TOO) } else { xiaohu_native_core::switch::on(GENERATED_TOO) };
        let mods_too = if MODS_HAVE_IT { xiaohu_native_core::switch::default_on(MODS_TOO) } else { xiaohu_native_core::switch::on(MODS_TOO) };
        let rtx_30_too = if RTX_30_HAVE_IT { xiaohu_native_core::switch::default_on(RTX_30_TOO) } else { xiaohu_native_core::switch::on(RTX_30_TOO) };
        let rtx_50_too = if RTX_50_HAVE_IT { xiaohu_native_core::switch::default_on(RTX_50_TOO) } else { xiaohu_native_core::switch::on(RTX_50_TOO) };
        let pc = Pc { card: crate::render::first_card(), rtx_40, few: super::parts::few(), rays, generates, mods: MODS.load(Ordering::Relaxed), few_too, generated_too, mods_too, rtx_30, rtx_50, rtx_30_too, rtx_50_too, also: also() };
        let here = if is_for(pc) { "on this PC" } else { "but not on this PC" };
        tracing::info!("recording threads: where nobody chose, the title's compute goes beside its draws, {here} ({pc:?}; {BY_ITSELF}=0: nowhere)");
        if is_for(pc) {
            if pc.rtx_30 && (pc.rtx_30_too || pc.also.rtx_30) {
                tracing::info!("recording threads: the title's compute goes beside its draws on this RTX 30 ({RTX_30_TOO}=0: not)");
            }
            if pc.rtx_50 && (pc.rtx_50_too || pc.also.rtx_50) {
                tracing::info!("recording threads: the title's compute goes beside its draws on this RTX 50 ({RTX_50_TOO}=0: not)");
            }
            if pc.generates && pc.generated_too {
                tracing::info!("recording threads: the title's compute goes beside its draws with generated pictures and rays on ({GENERATED_TOO}=0: not; {RANK}=usual: usual queue rank)");
            }
            if pc.mods && (pc.mods_too || pc.also.mods) {
                tracing::info!("recording threads: the title's compute goes beside its draws with mods on, after {LOOKS_FOR} frames of the world ({MODS_TOO}=0: not)");
            }
        }
        pc
    })
}

fn decided(said: Option<&str>) -> Why {
    let lost = crate::render::lost_lately() || crate::settings::was_lost_beside_draws();
    let by_itself = xiaohu_native_core::switch::default_on(BY_ITSELF);
    let pc = if by_itself { this_pc() } else { Pc::default() };
    decide(said, SECOND_QUEUE.turns(), by_itself, pc, crate::panels::on_wine(), lost)
}

/// Why it is on or off in this run, asked once at the start, before there is a device.
fn why() -> Why {
    static WHY: OnceLock<Why> = OnceLock::new();
    *WHY.get_or_init(|| {
        let why = decided(std::env::var(SWITCH).ok().as_deref());
        tracing::info!("recording threads: the title's compute on a queue of its own: {} ({why:?}; {SWITCH})", if why.on() { "wanted" } else { "no" });
        why
    })
}

/// Whether it is wanted.
pub(crate) fn asked() -> bool {
    why().on()
}

/// Whether it is on here where nobody chose: then the row in F1 says so.
pub(crate) fn by_itself() -> bool {
    static HERE: OnceLock<bool> = OnceLock::new();
    *HERE.get_or_init(|| xiaohu_native_core::switch::default_on(BY_ITSELF) && decided(None) == Why::Card(true))
}

// ---- After a bad end ----------------------------------------------------------------------------------------------------------------------

/// The rows and auto-enabled features that go off after a bad end: `second_queue`, "More detail far away" ([`super::far_detail`]),
/// "Lighting on two threads" ([`super::light_halves`]), and automatic Intel hybrid thread placement ([`INTEL_TRY`], cleared after [`INTEL_PROBATION`]).
pub(crate) const BESIDE: &str = "second_queue";
pub(crate) const FAR_DETAIL: &str = "far_detail";
pub(crate) const LIGHT_HALVES: &str = "light_halves";
pub(crate) const INTEL_TRY: &str = "intel_try";
/// First-minutes probation window for automatic Intel hybrid placement: a crash, hang, or device loss during this window turns it off for this version;
/// surviving past it removes [`INTEL_TRY`] from `runs-beside.txt` so later unrelated exits do not disable it.
const INTEL_PROBATION: Duration = Duration::from_secs(300);
/// Beside the settings: this version's number and under it those rows, while a run goes on that has one because of the row or by itself. Where the file is still
/// there at the next start, that run was cut short: a crash, a lost card, a picture that stood still, a PC that went down, or somebody who ended the process by force. (Nobody can tell
/// the last of these from the ones before.)
const RUNS: &str = "runs-beside.txt";
const VERSION: &str = include_str!("../../../../../VERSION");
/// That file, once this run has written it, and the rows still in it.
static NOTED: Mutex<Option<(PathBuf, Vec<&'static str>)>> = Mutex::new(None);
/// True while automatic Intel hybrid placement is still inside its first-minutes probation window.
static INTEL_IN_PROBATION: AtomicBool = AtomicBool::new(false);
/// The rows that went off at this start.
static LEFT_OUT: OnceLock<Vec<&str>> = OnceLock::new();

/// `data`: the folder with the player's settings.
pub(crate) fn notes(data: &Path, rows: &[&str]) -> std::io::Result<PathBuf> {
    let file = data.join(RUNS);
    std::fs::write(&file, note(rows)).map(|()| file)
}

fn note(rows: &[&str]) -> String {
    [&[VERSION.trim()][..], rows].concat().join("\n")
}

/// Whether automatic Intel hybrid thread placement is still inside its first-minutes probation window (for `render/crash.rs`).
pub(crate) fn intel_in_probation() -> bool {
    INTEL_IN_PROBATION.load(Ordering::Relaxed)
}

fn clear_intel_note() {
    INTEL_IN_PROBATION.store(false, Ordering::Relaxed);
    let mut guard = NOTED.lock().unwrap_or_else(PoisonError::into_inner);
    let Some((file, rows)) = guard.as_mut() else { return };
    let before = rows.len();
    rows.retain(|&row| row != INTEL_TRY);
    if rows.len() == before {
        return;
    }
    if rows.is_empty() {
        let _ = std::fs::remove_file(file.as_path());
        *guard = None;
    } else {
        let _ = std::fs::write(file.as_path(), note(rows));
    }
    tracing::info!("processors: Intel hybrid placement ran cleanly past its first {} s", INTEL_PROBATION.as_secs());
}

/// The game begins. (Who asks for it outside, or has it take turns, is trying something: such a run leaves no note.)
pub(crate) fn begins(data: &Path) {
    let by_row = crate::panels::set_by_rows();
    let chosen = match why() {
        Why::Said(true) => by_row.contains(&SWITCH),
        Why::Card(true) => true,
        _ => false,
    };
    let far = super::far_detail::bundled() && by_row.contains(&super::far_detail::BUNDLE);
    // (Where it is on by itself its variable comes from the menu, too: `panels/f1/base/begin.rs`, `rows`.)
    let halves = super::light_halves::are_there() && by_row.contains(&super::light_halves::SWITCH);
    let intel = xiaohu_native_core::processors::intel_try_by_itself();
    let rows: Vec<_> = [(kept() && chosen, BESIDE), (far, FAR_DETAIL), (halves, LIGHT_HALVES), (intel, INTEL_TRY)]
        .into_iter()
        .filter_map(|(has, row)| has.then_some(row))
        .collect();
    if rows.is_empty() {
        return;
    }
    match notes(data, &rows) {
        Ok(file) => {
            *NOTED.lock().unwrap_or_else(PoisonError::into_inner) = Some((file, rows));
            if intel {
                INTEL_IN_PROBATION.store(true, Ordering::Relaxed);
                let _ = std::thread::Builder::new().name("pc-intel-watch".into()).spawn(|| {
                    std::thread::sleep(INTEL_PROBATION);
                    clear_intel_note();
                });
            }
        }
        Err(e) => tracing::warn!("menu: the next start will not know how a run with {} ended: {e}", rows.join(" and ")),
    }
}

/// The process ends with this code. A good end is the game's own, the window's, the console's, or Windows signing out.
pub(crate) fn ended(code: u32) {
    const BY_THE_CONSOLE: u32 = 0xC000_013A;
    if [0, BY_THE_CONSOLE].contains(&code) {
        INTEL_IN_PROBATION.store(false, Ordering::Relaxed);
        if let Some((file, _)) = NOTED.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = std::fs::remove_file(file);
        }
    }
}

/// The run ends, and the title's compute beside its draws is not why, nor is the lighting on two threads or Intel hybrid placement: they go out of the note.
/// (Behind a crash too, so nothing is waited for.) More detail far away stays in it: some of these ends are for want of memory, and it takes more of that.
pub(crate) fn has_no_part_in_it() {
    INTEL_IN_PROBATION.store(false, Ordering::Relaxed);
    let Ok(mut guard) = NOTED.try_lock() else { return };
    if let Some((file, rows)) = guard.as_mut() {
        if rows.contains(&FAR_DETAIL) {
            rows.retain(|&row| row == FAR_DETAIL);
            let _ = std::fs::write(file.as_path(), note(rows));
        } else {
            let _ = std::fs::remove_file(file.as_path());
            *guard = None;
        }
    }
}

/// The rows the last run had, if it was cut short. That is asked once, before the menu's rows are read, and the note goes with it. (What another version has noted
/// says nothing: this one may have mended it.)
pub(crate) fn ended_badly(settings: &Path) -> Vec<&'static str> {
    let file = settings.with_file_name(RUNS);
    let Ok(noted) = std::fs::read_to_string(&file) else { return Vec::new() };
    if let Err(e) = std::fs::remove_file(&file) {
        // (Else the row would go off at every start, whatever the player chooses.)
        tracing::warn!("recording threads: {} cannot be taken away, so nobody listens to it: {e}", file.display());
        return Vec::new();
    }
    let mut lines = noted.lines().map(str::trim);
    if lines.next() != Some(VERSION.trim()) {
        return Vec::new();
    }
    lines.filter_map(|line| [BESIDE, FAR_DETAIL, LIGHT_HALVES, INTEL_TRY].into_iter().find(|row| *row == line)).collect()
}

/// These rows are off since this start.
pub(crate) fn are_left_out(rows: Vec<&'static str>) {
    let _ = LEFT_OUT.set(rows);
}

/// Whether that was at this start: the player is told once.
pub(crate) fn left_out() -> bool {
    is_left_out(BESIDE)
}

/// The same for any of the rows.
pub(crate) fn is_left_out(row: &str) -> bool {
    LEFT_OUT.get().is_some_and(|rows| rows.iter().any(|off| *off == row))
}

/// Whether the title records with it, once the threads are set up.
pub(crate) fn kept() -> bool {
    KEPT.get().is_some()
}

/// The bytes of a subresource's row in a state record of the title's: eight for each context index.
pub(crate) fn row_bytes() -> usize {
    8 * if kept() { AsyncSlots::INDICES } else { AsyncSlots::INDICES_BUILT }
}

/// So many jobs of a frame at most may stand between the oldest that waits and one a thread takes ahead of its turn ([`super::order`]). The title
/// sends the compute lists in the order of its jobs, with a place for each of 64, and a job waits in its place until the one 64 before it is done: a
/// thread that took one further back would stand there.
pub(super) const NEAR: usize = 48;

/// Written after each moved array's last element and checked by the watch.
const CANARY: u64 = 0xDA27_A5C0_C0DE_A5C0;

/// The build's places, if every byte of them is as the table has it in the image at `base`; else the reason is logged and async compute stays off.
pub(super) fn checked(base: usize) -> Option<&'static AsyncSlots> {
    let Some(a) = async_slots(crate::title::BUILD) else {
        tracing::warn!("async compute: no places for this build ({SWITCH}); it stays off");
        return None;
    };
    // SAFETY: offsets of this build's table inside the mapped image; read only.
    let differ = a.mismatched(|rva, len| Some(unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) }.to_vec()));
    if !differ.is_empty() {
        tracing::warn!("async compute: {} places differ ({}); nothing changed for it, it stays off", differ.len(), differ.join(", "));
        return None;
    }
    Some(a)
}

/// Each array's elements in the build and with ours: by context index
/// (the first `by_index.len()`), then by compute id.
fn counts(a: &AsyncSlots, i: usize) -> (usize, usize) {
    if i < a.by_index.len() {
        (AsyncSlots::INDICES_BUILT, AsyncSlots::INDICES)
    } else {
        (AsyncSlots::COMPUTE_FIRST + AsyncSlots::COMPUTE_BUILT, AsyncSlots::COMPUTE_FIRST + AsyncSlots::COMPUTE)
    }
}

fn arrays(a: &AsyncSlots) -> impl Iterator<Item = &ByContext> {
    a.by_index.iter().chain(std::iter::once(&a.by_compute))
}

/// The ranges `move_data` takes for these arrays, behind the recording
/// threads' own: each as long as its elements here and a canary.
pub(super) fn moved(a: &AsyncSlots) -> Vec<xiaohu_native_loader::Moved> {
    arrays(a)
        .enumerate()
        .map(|(i, t)| {
            let (built, all) = counts(a, i);
            xiaohu_native_loader::Moved { rva: t.rva as u32, len: (built * t.stride) as u32, room: (all * t.stride + 8) as u32, sites: t.sites, extra: &[], fields: &[] }
        })
        .collect()
}

struct Live {
    slots: &'static AsyncSlots,
    base: usize,
    /// Where each array of [`arrays`] is now.
    homes: Vec<usize>,
    threads: usize,
}

static LIVE: OnceLock<Live> = OnceLock::new();
/// Set once every place is changed: the queue's rows are grown from then on.
static KEPT: OnceLock<()> = OnceLock::new();

/// Where array `i`'s canary is.
fn canary_at(live: &Live, i: usize) -> usize {
    let t = arrays(live.slots).nth(i).expect("an array of the table");
    live.homes[i] + counts(live.slots, i).1 * t.stride
}

/// After `move_data`: the canaries written, and the compute ids the build
/// does not have set to -1 as the title sets its own. `homes` are where the
/// arrays of [`moved`] went, in its order.
pub(super) fn moved_in(a: &'static AsyncSlots, base: usize, homes: Vec<usize>, threads: usize) {
    let live = LIVE.get_or_init(|| Live { slots: a, base, homes, threads });
    for i in 0..live.homes.len() {
        // SAFETY: the canary's place lies in the block of ours `move_data`
        // made `room` long for the array.
        unsafe { (canary_at(live, i) as *mut u64).write_unaligned(CANARY) };
    }
    let (built, all) = counts(a, a.by_index.len());
    let ids = live.homes[a.by_index.len()];
    // SAFETY: elements of our block, as above.
    unsafe { std::ptr::write_bytes((ids + built * 8) as *mut u8, 0xFF, (all - built) * 8) };
}

/// Free context indices (a set bit is free), the most in use at once.
static INDICES: AtomicU32 = AtomicU32::new((1 << AsyncSlots::INDICES) - 1);
static INDICES_PEAK: AtomicU32 = AtomicU32::new(0);
/// Free compute ids, bit `k` for id 5 + k, and the most in use at once.
static COMPUTE_IDS: AtomicU32 = AtomicU32::new((1 << AsyncSlots::COMPUTE) - 1);
static COMPUTE_PEAK: AtomicU32 = AtomicU32::new(0);
/// State records made (bytes, count) and those with more subresources than
/// their 16-bit size holds (written by the size stub).
static RECORDS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The lowest free bit of `free` of `width`, taken; `None` with none free.
fn take_lowest(free: &AtomicU32, peak: &AtomicU32, width: u32) -> Option<u32> {
    let mut seen = free.load(Ordering::Relaxed);
    loop {
        if seen == 0 {
            return None;
        }
        let bit = seen & seen.wrapping_neg();
        match free.compare_exchange_weak(seen, seen & !bit, Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => {
                peak.fetch_max(width - (seen & !bit).count_ones(), Ordering::Relaxed);
                return Some(bit.trailing_zeros());
            }
            Err(now) => seen = now,
        }
    }
}

/// Bit `bit` of `free` given back, if it lies in `width`.
fn give(free: &AtomicU32, bit: u32, width: u32) {
    if bit < width {
        free.fetch_or(1 << bit, Ordering::AcqRel);
    }
}

/// Stops the process with `what` said: the title would index with -1 or run with its records half changed.
fn fatal(what: std::fmt::Arguments<'_>) -> ! {
    crate::system::broken(&format!("async compute: {what} ({SWITCH}=0 runs without it)"))
}

/// In place of `take_index(ctx)` (through `xiaohu_native_async_index_take`).
extern "C" fn take_index(ctx: usize) {
    let Some(live) = LIVE.get() else { fatal(format_args!("a context index asked for before the arrays moved")) };
    let Some(index) = take_lowest(&INDICES, &INDICES_PEAK, AsyncSlots::INDICES as u32) else {
        fatal(format_args!("all {} context indices are in use", AsyncSlots::INDICES))
    };
    // SAFETY: the title's context, whose index field the title's taker
    // writes.
    unsafe { ((ctx + live.slots.index_at) as *mut u32).write(index) };
}

/// In place of `give_index(ctx)` (through `xiaohu_native_async_index_give`).
extern "C" fn give_index(ctx: usize) {
    let Some(live) = LIVE.get() else { return };
    // SAFETY: as in `take_index`.
    unsafe {
        let at = (ctx + live.slots.index_at) as *mut u32;
        give(&INDICES, at.read(), AsyncSlots::INDICES as u32);
        at.write(0x8080_8080);
    }
}

/// In place of `make_compute(owner) -> context`: the title's own steps, the
/// id from ours. The title's takes an id even when its allocation failed
/// (and then initialises at a null context); this one returns null first.
extern "system" fn make_compute(owner: usize) -> usize {
    let Some(live) = LIVE.get() else { fatal(format_args!("a compute context made before the arrays moved")) };
    let (a, base) = (live.slots, live.base);
    // SAFETY: the title's functions the table names (checked by their
    // calls' bytes), with the arguments its maker gives them; `owner` is the
    // maker's argument, whose +8 the maker reads.
    unsafe {
        let alloc: extern "system" fn(usize, usize) -> usize = std::mem::transmute(base + a.compute_alloc);
        let construct: extern "system" fn(usize, usize) -> usize = std::mem::transmute(base + a.compute_construct);
        let init: extern "system" fn(usize, u8) -> u8 = std::mem::transmute(base + a.compute_init);
        let ctx = alloc(a.compute_size, a.compute_align);
        if ctx == 0 {
            return 0;
        }
        construct(ctx, ((owner + 8) as *const usize).read());
        let Some(bit) = take_lowest(&COMPUTE_IDS, &COMPUTE_PEAK, AsyncSlots::COMPUTE as u32) else {
            fatal(format_args!("all {} compute ids are in use", AsyncSlots::COMPUTE))
        };
        if init(ctx + a.compute_id_at, (AsyncSlots::COMPUTE_FIRST as u32 + bit) as u8) != 0 {
            return ctx;
        }
        // The title's destroy: its destructor gives the id back.
        let destroy: extern "system" fn(usize, u32) -> usize = std::mem::transmute(((ctx as *const usize).read() as *const usize).read());
        destroy(ctx, 1);
        0
    }
}

unsafe extern "C" {
    fn xiaohu_native_async_index_take();
    fn xiaohu_native_async_index_give();
    fn xiaohu_native_async_compute_id_give();
    fn xiaohu_native_async_epoch_load_ebx();
    fn xiaohu_native_async_epoch_store_esi();
    fn xiaohu_native_async_epoch_load_r13();
    fn xiaohu_native_async_epoch_store_ebp();
}

// `xiaohu_native_async_index_take` and `xiaohu_native_async_index_give` stand for the title's leaf
// functions: the context in rcx, every register and the flags kept. The
// compute id's give runs in place of `add al, -5; shlx; lock or` with the id
// in al and keeps all but rax and the flags, as they did. The four epoch
// routines run in place of `mov` of an index's epoch: below index 12 the
// instruction itself, else the epoch behind the record's trailer (`rec +
// count * 144 + index * 4 + 0x64`, which is `0x84 + count * 144 + 16 +
// (index - 12) * 4`); they keep every other register and the flags.
std::arch::global_asm!(
    "
    .globl xiaohu_native_async_index_take
xiaohu_native_async_index_take:
    pushfq
    push rbp
    mov rbp, rsp
    push rax
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    lea rsp, [rsp - 0x220]
    and rsp, -16
    vmovups [rsp + 0x20], ymm0
    vmovups [rsp + 0x40], ymm1
    vmovups [rsp + 0x60], ymm2
    vmovups [rsp + 0x80], ymm3
    vmovups [rsp + 0xa0], ymm4
    vmovups [rsp + 0xc0], ymm5
    vmovups [rsp + 0xe0], ymm6
    vmovups [rsp + 0x100], ymm7
    vmovups [rsp + 0x120], ymm8
    vmovups [rsp + 0x140], ymm9
    vmovups [rsp + 0x160], ymm10
    vmovups [rsp + 0x180], ymm11
    vmovups [rsp + 0x1a0], ymm12
    vmovups [rsp + 0x1c0], ymm13
    vmovups [rsp + 0x1e0], ymm14
    vmovups [rsp + 0x200], ymm15
    call {take}
    vmovups ymm0, [rsp + 0x20]
    vmovups ymm1, [rsp + 0x40]
    vmovups ymm2, [rsp + 0x60]
    vmovups ymm3, [rsp + 0x80]
    vmovups ymm4, [rsp + 0xa0]
    vmovups ymm5, [rsp + 0xc0]
    vmovups ymm6, [rsp + 0xe0]
    vmovups ymm7, [rsp + 0x100]
    vmovups ymm8, [rsp + 0x120]
    vmovups ymm9, [rsp + 0x140]
    vmovups ymm10, [rsp + 0x160]
    vmovups ymm11, [rsp + 0x180]
    vmovups ymm12, [rsp + 0x1a0]
    vmovups ymm13, [rsp + 0x1c0]
    vmovups ymm14, [rsp + 0x1e0]
    vmovups ymm15, [rsp + 0x200]
    lea rsp, [rbp - 56]
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rax
    pop rbp
    popfq
    ret

    .globl xiaohu_native_async_index_give
xiaohu_native_async_index_give:
    pushfq
    push rbp
    mov rbp, rsp
    push rax
    push rcx
    push rdx
    push r8
    push r9
    push r10
    push r11
    lea rsp, [rsp - 0x220]
    and rsp, -16
    vmovups [rsp + 0x20], ymm0
    vmovups [rsp + 0x40], ymm1
    vmovups [rsp + 0x60], ymm2
    vmovups [rsp + 0x80], ymm3
    vmovups [rsp + 0xa0], ymm4
    vmovups [rsp + 0xc0], ymm5
    vmovups [rsp + 0xe0], ymm6
    vmovups [rsp + 0x100], ymm7
    vmovups [rsp + 0x120], ymm8
    vmovups [rsp + 0x140], ymm9
    vmovups [rsp + 0x160], ymm10
    vmovups [rsp + 0x180], ymm11
    vmovups [rsp + 0x1a0], ymm12
    vmovups [rsp + 0x1c0], ymm13
    vmovups [rsp + 0x1e0], ymm14
    vmovups [rsp + 0x200], ymm15
    call {give}
    vmovups ymm0, [rsp + 0x20]
    vmovups ymm1, [rsp + 0x40]
    vmovups ymm2, [rsp + 0x60]
    vmovups ymm3, [rsp + 0x80]
    vmovups ymm4, [rsp + 0xa0]
    vmovups ymm5, [rsp + 0xc0]
    vmovups ymm6, [rsp + 0xe0]
    vmovups ymm7, [rsp + 0x100]
    vmovups ymm8, [rsp + 0x120]
    vmovups ymm9, [rsp + 0x140]
    vmovups ymm10, [rsp + 0x160]
    vmovups ymm11, [rsp + 0x180]
    vmovups ymm12, [rsp + 0x1a0]
    vmovups ymm13, [rsp + 0x1c0]
    vmovups ymm14, [rsp + 0x1e0]
    vmovups ymm15, [rsp + 0x200]
    lea rsp, [rbp - 56]
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdx
    pop rcx
    pop rax
    pop rbp
    popfq
    ret

    .globl xiaohu_native_async_compute_id_give
xiaohu_native_async_compute_id_give:
    movzx eax, al
    sub eax, 5
    cmp eax, 9
    jae 1f
    lock bts dword ptr [rip + {ids}], eax
1:  ret

    .globl xiaohu_native_async_epoch_load_ebx
xiaohu_native_async_epoch_load_ebx:
    pushfq
    cmp ebp, 12
    jae 1f
    mov ebx, [r13 + rbp*4 + 0x50]
    popfq
    ret
1:  push rax
    movzx eax, word ptr [r13 + 0x80]
    imul eax, eax, 144
    add rax, r13
    mov ebx, [rax + rbp*4 + 0x64]
    pop rax
    popfq
    ret

    .globl xiaohu_native_async_epoch_store_esi
xiaohu_native_async_epoch_store_esi:
    pushfq
    cmp ebp, 12
    jae 1f
    mov [r13 + rbp*4 + 0x50], esi
    popfq
    ret
1:  push rax
    movzx eax, word ptr [r13 + 0x80]
    imul eax, eax, 144
    add rax, r13
    mov [rax + rbp*4 + 0x64], esi
    pop rax
    popfq
    ret

    .globl xiaohu_native_async_epoch_load_r13
xiaohu_native_async_epoch_load_r13:
    pushfq
    cmp r15d, 12
    jae 1f
    mov r13d, [r14 + r15*4 + 0x50]
    popfq
    ret
1:  push rax
    movzx eax, word ptr [r14 + 0x80]
    imul eax, eax, 144
    add rax, r14
    mov r13d, [rax + r15*4 + 0x64]
    pop rax
    popfq
    ret

    .globl xiaohu_native_async_epoch_store_ebp
xiaohu_native_async_epoch_store_ebp:
    pushfq
    cmp r15d, 12
    jae 1f
    mov [r14 + r15*4 + 0x50], ebp
    popfq
    ret
1:  push rax
    movzx eax, word ptr [r14 + 0x80]
    imul eax, eax, 144
    add rax, r14
    mov [rax + r15*4 + 0x64], ebp
    pop rax
    popfq
    ret
    ",
    take = sym take_index,
    give = sym give_index,
    ids = sym COMPUTE_IDS,
);

/// In place of the record's size (its first run; the second is jumped
/// over): rbx = `AsyncSlots::record_size(edi)`, the bytes and the count
/// made added to `counters` (`RECORDS`), and one more record over 453
/// subresources counted. rax and the flags are dead there.
fn size_stub(counters: usize) -> Vec<u8> {
    let tail = (AsyncSlots::record_size(0) as u32).to_le_bytes();
    let mut stub = vec![0x69, 0xDF, 0x90, 0x00, 0x00, 0x00]; // imul ebx, edi, 144
    stub.extend([0x81, 0xC3]); // add ebx, head + trailer + epochs
    stub.extend(tail);
    stub.extend([0x48, 0xB8]); // mov rax, counters
    stub.extend((counters as u64).to_le_bytes());
    stub.extend([0xF0, 0x48, 0x01, 0x18]); // lock add [rax], rbx
    stub.extend([0xF0, 0x48, 0xFF, 0x40, 0x08]); // lock inc qword [rax + 8]
    stub.extend([0x81, 0xFF]); // cmp edi, the most a 16-bit size holds
    stub.extend((most_subresources() as u32).to_le_bytes());
    stub.extend([0x76, 0x05]); // jbe +5
    stub.extend([0xF0, 0x48, 0xFF, 0x40, 0x10]); // lock inc qword [rax + 16]
    stub.push(0xC3);
    stub
}

/// The most subresources whose record's size fits the title's 16 bits.
const fn most_subresources() -> usize {
    (u16::MAX as usize - AsyncSlots::record_size(0)) / (AsyncSlots::INDICES * 8)
}

/// `jmp [rip]` and an address: a stub that goes on into a routine of ours,
/// which returns to the title.
fn jump_stub(routine: usize) -> Vec<u8> {
    let mut stub = vec![0xFF, 0x25, 0, 0, 0, 0];
    stub.extend((routine as u64).to_le_bytes());
    stub
}

fn with(site: &xiaohu_native_game::subrender::Site, at: usize, new: &[u8]) -> Vec<u8> {
    let mut bytes = site.old.to_vec();
    bytes[at..at + new.len()].copy_from_slice(new);
    bytes
}

/// Every place changed (all checked by [`checked`] before the arrays
/// moved). An error before the first write: `Err`, and the caller turns
/// async compute off as before. After it: the process stops, the title
/// would run half changed.
pub(super) fn keep(base: usize) -> Result<(), String> {
    let Some(live) = LIVE.get() else { return Err("the arrays did not move".into()) };
    let a = live.slots;
    let mut written = false;
    let mut step = |what: &str, rva: usize, result: Result<(), xiaohu_native_loader::DetourError>| -> Result<(), String> {
        match result {
            Ok(()) => {
                written = true;
                Ok(())
            }
            Err(e) if !written => Err(format!("{what} at title+{rva:#x} not changed: {e}")),
            Err(e) => fatal(format_args!("{what} at title+{rva:#x} not changed after others were: {e}")),
        }
    };
    // SAFETY (every call below): the table is for this exact image, mapped
    // at `base`, and every place's bytes were compared before anything was
    // written; each routine does what the bytes it stands for did, for the
    // indices and ids the title has, and the same for the added ones; no
    // title code runs yet.
    unsafe {
        for (what, site, routine) in [
            ("the context index's taker", &a.index_take, xiaohu_native_async_index_take as *const () as usize),
            ("the context index's giver", &a.index_give, xiaohu_native_async_index_give as *const () as usize),
            ("the compute context's maker", &a.compute_make, make_compute as *const () as usize),
        ] {
            step(what, site.rva, xiaohu_native_loader::replace(base + site.rva, site.old, routine))?;
        }
        let g = &a.compute_give;
        step("the compute id's give", g.rva, xiaohu_native_loader::call_stub(base + g.rva, g.old, &jump_stub(xiaohu_native_async_compute_id_give as *const () as usize)))?;
        let epochs: [unsafe extern "C" fn(); 4] = [xiaohu_native_async_epoch_load_ebx, xiaohu_native_async_epoch_store_esi, xiaohu_native_async_epoch_load_r13, xiaohu_native_async_epoch_store_ebp];
        for (site, routine) in a.record_epochs.iter().zip(epochs) {
            step("a record's epoch", site.rva, xiaohu_native_loader::call_stub(base + site.rva, site.old, &jump_stub(routine as usize)))?;
        }
        let [first, rest] = &a.record_size;
        step("the record's size", first.rva, xiaohu_native_loader::call_stub(base + first.rva, first.old, &size_stub(RECORDS.as_ptr() as usize)))?;
        // `jmp short` over the rest of the old computation.
        let mut over = vec![0x90; rest.old.len()];
        over[..2].copy_from_slice(&[0xEB, (rest.old.len() - 2) as u8]);
        step("the record's size", rest.rva, xiaohu_native_loader::patch(base + rest.rva, rest.old, &over))?;
        // lea rdx, [r8 + r8*8]; shl edx, 4: the body's bytes, 144 a
        // subresource.
        let [lea, shl] = &a.record_fill;
        step("the record's fill", lea.rva, xiaohu_native_loader::patch(base + lea.rva, lea.old, &with(lea, 3, &[0xC0])))?;
        step("the record's fill", shl.rva, xiaohu_native_loader::patch(base + shl.rva, shl.old, &with(shl, 2, &[0x04])))?;
        // lea reg, [reg + reg*8]; shl reg32, 4: the trailer behind 144 a
        // subresource (the SIB's scale bits 01 -> 11).
        for site in &a.record_trailer {
            let new = with(site, 3, &[site.old[3] | 0xC0]);
            step("a record's trailer", site.rva, xiaohu_native_loader::patch(base + site.rva, site.old, &with_last(&new, 0x04)))?;
        }
        // lea ecx, [rax - 14]; cmp ecx, -10: ids 5 to 13.
        for site in &a.compute_ranges {
            step("a compute id's test", site.rva, xiaohu_native_loader::patch(base + site.rva, site.old, &[0x8D, 0x48, 0xF2, 0x83, 0xF9, 0xF6]))?;
        }
    }
    // (In every run: [`stops`] works by it too.)
    {
        // (All of it is compared, and the jump goes over its first four instructions: it is as long as it may be replaced.)
        // SAFETY: as above, a place in the mapped image. A refusal changes nothing: then it is on all the time.
        let made = unsafe {
            let same = std::slice::from_raw_parts((base + TAKES_OVER) as *const u8, TAKES_OVER_CODE.len()) == TAKES_OVER_CODE;
            if same { xiaohu_native_loader::replace(base + TAKES_OVER, &TAKES_OVER_CODE[..17], taken_over as *const () as usize).map_err(|e| e.to_string()) } else { Err("other code".into()) }
        };
        match made {
            Ok(()) => SECOND_QUEUE.is_there(match (SECOND_QUEUE.turns(), without()) {
                (true, _) => "the title's compute on queues of its own takes turns",
                (_, Some(_)) => "some passes of the title's stay beside its draws",
                _ => "the title's compute is on queues of its own as long as nothing goes wrong there",
            }),
            Err(e) => SECOND_QUEUE.is_not(&format!("the passes of a frame at title+{TAKES_OVER:#x} not taken over: {e}; it is on all the time")),
        }
    }
    if MODS.load(Ordering::Relaxed) {
        LOOKS.store(LOOKS_FOR, Ordering::Relaxed);
        tracing::info!("async compute: mods are on: nothing goes there before the world has been drawn for {LOOKS_FOR} frames ({MODS_TOO}=0: without it)");
    }
    let _ = KEPT.set(());
    tracing::info!(
        "async compute kept on with {} threads: indices {}, compute ids {}-{}, records [{}][n] ({SWITCH})",
        live.threads,
        AsyncSlots::INDICES,
        AsyncSlots::COMPUTE_FIRST,
        AsyncSlots::COMPUTE_FIRST + AsyncSlots::COMPUTE - 1,
        AsyncSlots::INDICES
    );
    watch();
    Ok(())
}

fn with_last(bytes: &[u8], last: u8) -> Vec<u8> {
    let mut bytes = bytes.to_vec();
    *bytes.last_mut().expect("an instruction") = last;
    bytes
}

/// The title's function that takes the passes with compute queues over for the frame that is recorded next, once a frame: which may go there
/// ([`ALLOWED`]) becomes which do ([`GO`]), if there is asynchronous compute at all ([`THERE`]).
const TAKES_OVER: usize = 0x262_9530;
/// All of it: `xor eax, eax; cmp byte [THERE], 0; je +6; mov eax, [ALLOWED]; mov [GO], eax; ret`.
const TAKES_OVER_CODE: [u8; 24] =
    [0x31, 0xC0, 0x80, 0x3D, 0x20, 0xA4, 0x31, 0x08, 0x00, 0x74, 0x06, 0x8B, 0x05, 0x9F, 0xFA, 0x08, 0x05, 0x89, 0x05, 0x9D, 0xFA, 0x08, 0x05, 0xC3];
/// A bit for each kind of pass. The threads that record read the second (`+0x522dda0`), all others the first: they prepare the frame after.
const ALLOWED: usize = 0x76B_8FE0;
const GO: usize = 0x76B_8FE4;
/// A byte.
const THERE: usize = 0xA94_3959;

/// The passes that may go there while the part is held off.
static HELD_BACK: AtomicU32 = AtomicU32::new(0);

/// So many frames of the world a mod has to find the title's queue by the lists that go out, while only those with draws do: 10 s at 60 frames a second.
/// (The one mod whose code was read for this keeps the last queue that draws, and lost the card some 2 s after it began where that was the wrong one.)
const LOOKS_FOR: u32 = 600;
/// Those that are left.
static LOOKS: AtomicU32 = AtomicU32::new(0);

/// A mod has been switched on or loaded in play: it looks now, so compute stays on the graphics queue for [`LOOKS_FOR`] world frames.
pub(crate) fn mod_came() {
    if kept() {
        LOOKS.store(LOOKS_FOR, Ordering::Relaxed);
        tracing::info!("async compute: a mod came: the title's compute stays beside its draws for {LOOKS_FOR} frames ({MODS_TOO}=0: without it)");
    }
}

/// Whether a mod may still look in the frame that is prepared now. A frame counts once the world has been drawn: a mod may wait for it.
fn still_looks(left: &AtomicU32, world: bool) -> bool {
    if left.load(Ordering::Relaxed) == 0 {
        return false;
    }
    if world && left.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1)) == Ok(1) {
        tracing::info!("async compute: mods have had their time to look for the title's queue: its compute goes to its own from here on");
    }
    true
}

/// None goes there any more in this run ([`stops`]).
static STOPPED: AtomicBool = AtomicBool::new(false);

/// `XIAOHU_NATIVE_SECOND_QUEUE_CPU_GUARD` (unset: on by itself **only** for processors admitted by the six-core rule [`super::parts::by_six_cores`],
/// off everywhere else so `fast > 12` and 8-fast-core hybrids that already had the second queue are untouched; `=0`: always off; `=1`: force on).
/// When recording finishes late (the processor is the limit, not the card), [`taken_over`] holds title compute passes on the graphics queue;
/// widened hysteresis (`5.0 ms` hold / `7.0 ms` rest) exceeds the ~2.3 ms Q2-off feedback shift, and repeated re-trips latch off for the rest of the run.
const CPU_GUARD: &str = "XIAOHU_NATIVE_SECOND_QUEUE_CPU_GUARD";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CpuEdge {
    SteppedBack,
    Resumed,
    Latched,
}

struct CpuGuard {
    last_seq: u64,
    ema_done_ms: f32,
    ema_span_ms: f32,
    paused: bool,
    latched: bool,
    streak: u32,
    backoff: u32,
    trips_in_window: u32,
    since_resume: u32,
}

impl CpuGuard {
    const MIN_SPAN_MS: f32 = 2.0;
    const MAX_SAMPLE_MS: f32 = 60.0;
    const HOLD_GPU_BOUND_MS: f32 = 2.0;
    /// Must exceed the ~2.3 ms shift in `hold` caused by stepping compute back (+1.3 ms GPU, -1.0 ms CPU).
    const HOLD_RESUME_MS: f32 = 5.0;
    const LATE_REST_MS: f32 = 3.0;
    const LATE_SHARE: f32 = 0.65;
    const DOMINANT_SHARE: f32 = 0.72;
    /// Must exceed the ~2.3 ms shift in `rest` caused by stepping compute back.
    const CALM_REST_MS: f32 = 7.0;
    const CALM_SHARE: f32 = 0.50;
    const TRIP_FRAMES: u32 = 60;
    const RESUME_FRAMES: u32 = 300;
    const MAX_BACKOFF: u32 = 8;
    const CALM_RESET_FRAMES: u32 = 3600;
    /// Re-tripping this many times within `CALM_RESET_FRAMES` latches compute beside draws for the rest of the run to prevent periodic swinging.
    const LATCH_TRIPS: u32 = 3;

    const fn new() -> CpuGuard {
        CpuGuard {
            last_seq: 0,
            ema_done_ms: 0.0,
            ema_span_ms: 0.0,
            paused: false,
            latched: false,
            streak: 0,
            backoff: 1,
            trips_in_window: 0,
            since_resume: Self::CALM_RESET_FRAMES,
        }
    }

    fn step(&mut self, world: bool, sample: Option<(u64, u32, u32)>, hold_ms: Option<f32>) -> (bool, Option<CpuEdge>) {
        if self.latched {
            return (true, None);
        }
        if !world {
            self.streak = 0;
            return (self.paused, None);
        }
        let Some((seq, done_us, span_us)) = sample else {
            return (self.paused, None);
        };
        if seq == self.last_seq {
            return (self.paused, None);
        }
        self.last_seq = seq;
        let span_ms = (span_us as f32 / 1000.0).min(Self::MAX_SAMPLE_MS);
        if span_ms < Self::MIN_SPAN_MS {
            return (self.paused, None);
        }
        let done_ms = (done_us as f32 / 1000.0).min(span_ms);
        if self.ema_span_ms == 0.0 {
            self.ema_done_ms = done_ms;
            self.ema_span_ms = span_ms;
        } else {
            self.ema_done_ms += (done_ms - self.ema_done_ms) * (1.0 / 16.0);
            self.ema_span_ms += (span_ms - self.ema_span_ms) * (1.0 / 16.0);
        }
        let rest_ms = (self.ema_span_ms - self.ema_done_ms).max(0.0);
        let share = self.ema_done_ms / self.ema_span_ms.max(1.0);
        let hold = hold_ms.filter(|h| h.is_finite() && *h >= 0.0);
        if !self.paused {
            self.since_resume = self.since_resume.saturating_add(1);
            if self.since_resume >= Self::CALM_RESET_FRAMES {
                self.backoff = 1;
                self.trips_in_window = 0;
            }
            let gpu_held = hold.is_some_and(|h| h >= Self::HOLD_GPU_BOUND_MS);
            let late = !gpu_held && ((rest_ms <= Self::LATE_REST_MS && share >= Self::LATE_SHARE) || share >= Self::DOMINANT_SHARE);
            if late {
                self.streak += 1;
                if self.streak >= Self::TRIP_FRAMES {
                    self.paused = true;
                    self.streak = 0;
                    if self.since_resume < Self::CALM_RESET_FRAMES {
                        self.trips_in_window = self.trips_in_window.saturating_add(1);
                        self.backoff = (self.backoff * 2).min(Self::MAX_BACKOFF);
                    } else {
                        self.trips_in_window = 1;
                    }
                    if self.trips_in_window >= Self::LATCH_TRIPS {
                        self.latched = true;
                        return (true, Some(CpuEdge::Latched));
                    }
                    return (true, Some(CpuEdge::SteppedBack));
                }
            } else {
                self.streak = self.streak.saturating_sub(1);
            }
        } else {
            let calm = hold.is_some_and(|h| h >= Self::HOLD_RESUME_MS) || (rest_ms >= Self::CALM_REST_MS && share <= Self::CALM_SHARE);
            if calm {
                self.streak += 1;
                if self.streak >= Self::RESUME_FRAMES * self.backoff {
                    self.paused = false;
                    self.streak = 0;
                    self.since_resume = 0;
                    return (false, Some(CpuEdge::Resumed));
                }
            } else {
                self.streak = self.streak.saturating_sub(1);
            }
        }
        (self.paused, None)
    }
}

static CPU_GUARD_STATE: Mutex<CpuGuard> = Mutex::new(CpuGuard::new());
static CPU_PAUSED_FRAMES: AtomicU64 = AtomicU64::new(0);
static CPU_STEP_BACKS: AtomicU64 = AtomicU64::new(0);

const fn cpu_guard_wanted_with(explicit: Option<bool>, by_six_cores: bool) -> bool {
    match explicit {
        Some(on) => on,
        None => by_six_cores,
    }
}

fn cpu_guard_wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let explicit = std::env::var_os(CPU_GUARD).is_some().then(|| xiaohu_native_core::switch::on(CPU_GUARD));
        cpu_guard_wanted_with(explicit, super::parts::by_six_cores())
    })
}

fn cpu_guard_paused(world: bool) -> bool {
    if !cpu_guard_wanted() || SECOND_QUEUE.turns() {
        return false;
    }
    let mut guard = CPU_GUARD_STATE.lock().unwrap_or_else(PoisonError::into_inner);
    let (paused, edge) = guard.step(world, super::order::last_recording(), crate::render::reflex::holds());
    let (done, span) = (guard.ema_done_ms, guard.ema_span_ms);
    drop(guard);
    if paused {
        CPU_PAUSED_FRAMES.fetch_add(1, Ordering::Relaxed);
    }
    match edge {
        Some(CpuEdge::SteppedBack) => {
            CPU_STEP_BACKS.fetch_add(1, Ordering::Relaxed);
            tracing::info!(
                "async compute: recording is late (done {done:.1} ms of {span:.1}, {:.1} ms free): compute stays beside draws until the card is the limit again ({CPU_GUARD}=0: keep on)",
                (span - done).max(0.0)
            );
        }
        Some(CpuEdge::Resumed) => {
            tracing::info!(
                "async compute: recording has room again (done {done:.1} ms of {span:.1}, {:.1} ms free): compute goes back to its own queues",
                (span - done).max(0.0)
            );
        }
        Some(CpuEdge::Latched) => {
            CPU_STEP_BACKS.fetch_add(1, Ordering::Relaxed);
            tracing::info!(
                "async compute: recording stayed near the limit across retries (done {done:.1} ms of {span:.1}): compute stays beside draws for the rest of this run ({CPU_GUARD}=0: keep on)"
            );
        }
        None => {}
    }
    paused
}

fn cpu_guard_said(paused: u64, trips: u64) -> String {
    if trips == 0 {
        String::new()
    } else {
        format!("; cpu guard: stepped back {paused} frames ({trips} times)")
    }
}

/// Something went wrong that would leave a pass out in every frame: from the next frame on all of them are on the graphics queue, for the rest of the run.
/// (`why` is said once. Without queues of its own there is nothing to stop.)
pub(crate) fn stops(why: &str) {
    if kept() && !STOPPED.swap(true, Ordering::Relaxed) {
        tracing::warn!("async compute: {why}: from here on the title's compute runs on the graphics queue ({SWITCH}=0: from the start)");
    }
}

/// In place of that function, where this takes turns. The turn is made behind the taking over: the frame that is recorded next goes as it was prepared, and
/// the one that is prepared from here on, and recorded behind the next call, goes the other way whole.
extern "system" fn taken_over() {
    let Some(live) = LIVE.get() else { return };
    // SAFETY: three variables of the title's, which it reads and writes as this does, on the same thread at the same time.
    unsafe {
        let (allowed, go) = ((live.base + ALLOWED) as *mut u32, (live.base + GO) as *mut u32);
        let now = allowed.read();
        // (The faces' network goes only if its signals are there now, and the byte phase 58 goes by says the same, before any job of the frame begins.)
        let faces = super::faces::ready(live.base);
        let goes = super::faces::with(if ((live.base + THERE) as *const u8).read() != 0 { now } else { 0 }, faces && now & super::faces::KIND != 0);
        go.write(goes);
        super::faces::goes(live.base, goes & super::faces::KIND != 0);
        // (Whether it goes next is said at the end: it is never held back and given again.)
        let now = super::faces::with(now, false);
        let world = crate::render::frames::world_drawn();
        let looks = still_looks(&LOOKS, world);
        let cpu_late = cpu_guard_paused(world);
        let next = allowed_next(now, &HELD_BACK, SECOND_QUEUE.works() && !STOPPED.load(Ordering::Relaxed) && !looks && !cpu_late);
        // (What stays back is held back too: it may go again when its turn is over.)
        let next = match without() {
            Some(w) if next != 0 => {
                let (stands, runs) = more_now();
                let more = more_goes(stands, runs, made(live.base), world);
                if world && runs & !more != 0 {
                    tell_of_unmade(runs & !more);
                }
                // (What goes before there is a world to see is no more than the title's setting up: it is not counted.)
                if world && more & WATER != 0 && super::water_rest::goes_beside(live.base) {
                    WATER_FRAMES.fetch_add(1, Ordering::Relaxed);
                }
                let (goes, back) = shared_out(next, w.now(FRAMES.fetch_add(1, Ordering::Relaxed), next), more);
                HELD_BACK.fetch_or(back, Ordering::Relaxed);
                if world && more != 0 {
                    for ((_, kind), frames) in MORE.iter().zip(&MORE_FRAMES) {
                        if goes & more & kind != 0 {
                            frames.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                goes
            }
            _ => next,
        };
        allowed.write(super::faces::with(next, faces));
    }
}

/// Frames recorded with some passes kept back.
static FRAMES: AtomicU32 = AtomicU32::new(0);

/// Passes that stay on the graphics queue, for finding the one a fault comes from: `XIAOHU_NATIVE_SECOND_QUEUE_WITHOUT=<bits>[,<bits>...][:<frames>]`, in
/// numbers to the base of sixteen, as [`ALLOWED`] has them. Several take turns of so many frames (600), and the log says when which begins: a picture of
/// each turn, and one run tells which pass it is. `each[:<frames>]`: first none of them, then all, then each there is alone.
#[derive(Debug, PartialEq)]
struct Without {
    bits: Vec<u32>,
    frames: u32,
}

impl Without {
    fn of(text: &str) -> Option<Without> {
        let (bits, frames) = text.trim().split_once(':').map_or((text.trim(), Some(600)), |(bits, frames)| (bits, frames.trim().parse().ok()));
        if bits.trim() == "each" {
            return frames.filter(|&frames| frames > 0).map(|frames| Without { bits: Vec::new(), frames });
        }
        let bits = bits.split(',').map(|b| u32::from_str_radix(b.trim().trim_start_matches("0x"), 16).ok()).collect::<Option<Vec<_>>>()?;
        frames.filter(|&frames| frames > 0).map(|frames| Without { bits, frames })
    }

    /// What stays back in frame `n`, of the passes `all`.
    fn now(&self, n: u32, all: u32) -> u32 {
        let turn = n / self.frames;
        let bits = if !self.bits.is_empty() {
            self.bits[turn as usize % self.bits.len()]
        } else {
            match turn % (2 + all.count_ones()) {
                0 => 0,
                1 => all,
                // (The lowest that is left without those before it.)
                alone => {
                    let left = (2..alone).fold(all, |left, _| left & left.wrapping_sub(1));
                    left & left.wrapping_neg()
                }
            }
        };
        if n.is_multiple_of(self.frames) && (n == 0 || self.bits.len() != 1) {
            tracing::info!("async compute: from frame {n} of these on the passes {bits:#x} of {all:#x} stay beside the draws");
        }
        bits
    }
}

/// These stay beside the draws (`XIAOHU_NATIVE_SECOND_QUEUE_FEWER=0`: they go, too): another engine from the same root found that the others alone make
/// frames shorter, and only so was it tried here at length (30 Dec 2026).
/// (0x5c43 of 0xde4f. Who found that out: CREDITS.md.)
const NOT_SHORTER: u32 = 0xde4f & !0x5c43;

/// The pass that lights the water. It stays beside the draws, too, until a run by the sea has shown both ways (`XIAOHU_NATIVE_SECOND_QUEUE_WATER_STAYS=0`: it
/// goes with the others): another engine gives these passes queues of their own from the start, saw the card hang in this one there, never found out why, and
/// has left it with the draws since. That was a Radeon, so it says little about other cards. (Whose finding: NOTICE.md.)
const LIGHTS_WATER: u32 = 0x400;

/// `said`: which passes stay, in words. Where nothing is said, `fewer`: those of [`NOT_SHORTER`]; `water`: [`LIGHTS_WATER`].
fn stays(said: Option<&str>, fewer: bool, water: bool) -> Option<Without> {
    let of = |asked: bool, passes: u32| if asked { passes } else { 0 };
    let bits = of(fewer, NOT_SHORTER) | of(water, LIGHTS_WATER);
    said.map_or_else(|| (bits != 0).then(|| Without { bits: vec![bits], frames: 600 }), Without::of)
}

fn without() -> Option<&'static Without> {
    static WITHOUT: OnceLock<Option<Without>> = OnceLock::new();
    WITHOUT
        .get_or_init(|| {
            let fewer = !std::env::var("XIAOHU_NATIVE_SECOND_QUEUE_FEWER").is_ok_and(|v| v.trim() == "0");
            let water = !std::env::var("XIAOHU_NATIVE_SECOND_QUEUE_WATER_STAYS").is_ok_and(|v| v.trim() == "0");
            stays(std::env::var("XIAOHU_NATIVE_SECOND_QUEUE_WITHOUT").ok().as_deref(), fewer, water)
        })
        .as_ref()
}

/// The kinds of passes that stay beside the draws by themselves ([`NOT_SHORTER`], [`LIGHTS_WATER`]), each with the part that lets it go to the queues after all
/// (`XIAOHU_NATIVE_PC_PARTS=queue_more_4,queue_more_8,queue_more_200,queue_more_8000,nothing:60` says in one run what each is worth). Nothing new goes
/// there: every one of them is in the title's own word of what may ([`ALLOWED`]), and went there in every run before `XIAOHU_NATIVE_SECOND_QUEUE_FEWER`.
///
/// What each is, and where the title waits for it (read in its code, build 1.0.2.1, 1 Jan 2027; [`WATER`] has the longest story):
/// * `4`, the particles are moved on, made and sorted: sent by the last pass of the g-buffer, or by a shadow pass, and waited for in the lighting behind the
///   shadow maps (`+0x3375C50`, `+0x3375FD0`).
/// * `8`, the light on the particles' pictures: sent at the end of the lighting, waited for as the see-through things begin (`+0x3373CE0`, `+0x3373EB0`).
/// * `8000`, which of the far glowing windows are seen: sent as the lighting begins, waited for in it in front of their draws (`+0x35D4C60`, `+0x35D5180`).
///
/// `4`, `8` and `200` need things the title makes only as it sets itself up ([`Needs`]).
static MORE: [(&Part, u32); 5] = [(&QUEUE_MORE_4, 0x4), (&QUEUE_MORE_8, 0x8), (&QUEUE_MORE_200, 0x200), (&QUEUE_MORE_8000, 0x8000), (&QUEUE_MORE_400, LIGHTS_WATER)];
/// Frames prepared with each of them gone there.
static MORE_FRAMES: [AtomicU32; 5] = [const { AtomicU32::new(0) }; 5];
/// Of these the working out of the water (`queue_more_200`): the waves, the shallow water around what stirs it, and the sea's.
///
/// **The order is the title's own, also by the sea** (read in its code, build 1.0.2.1, 1 Jan 2027). Once a frame it writes down whether this kind may go
/// (`+0xF6AFE0`, the byte `super::water_rest` calls `SECOND_QUEUE`), and all that follows goes by that byte:
/// 1. Render phase 17 draws what stirs the water, signals, and has the dispatches recorded for a queue of its compute, behind a wait for that signal
///    (`+0x2623BD0`); they end in a signal of their own.
/// 2. Render phase 66, the first of the g-buffer, waits for it before anything that could read the water (`+0x2624040`), and only then lets particles and
///    the processor's heights be made from it (`+0x2623DB0`), on the graphics queue. So no surface is drawn beside it.
/// 3. Phase 82, the last of the g-buffer, sends what the drawing of the water needs the same way (`+0x2623A60`) while water is in the picture, and the
///    lighting, phase 1, waits for that in front of it (`+0x26229F0`).
///
/// Inside a building without water both sides are left out by one byte. So it needs no queue of ours.
const WATER: u32 = 0x200;
/// Frames in which it went there and there was water to work out. ([`MORE_FRAMES`] counts those in which it might.)
static WATER_FRAMES: AtomicU32 = AtomicU32::new(0);
/// `XIAOHU_NATIVE_SECOND_QUEUE_MORE_ANY_CARD=1`: those parts on a card that is not NVIDIA's, too.
const MORE_ANY_CARD: &str = "XIAOHU_NATIVE_SECOND_QUEUE_MORE_ANY_CARD";
/// `XIAOHU_NATIVE_SECOND_QUEUE_MORE` (on by itself on NVIDIA cards with queues of their own; `=0` takes all four back; `XIAOHU_NATIVE_SAVINGS=0`
/// takes them back too; each kind's own `XIAOHU_NATIVE_SECOND_QUEUE_MORE_<hex>=0` takes that kind back alone): lets the four safe remaining kinds
/// of the title's own [`ALLOWED`] word (`0x4` particles, `0x8` particle light, `0x200` water simulation, `0x8000` distant glowing windows) go to
/// the title's compute queues beside draws and shadow maps. Never enables [`LIGHTS_WATER`] (`0x400`, which hung a Radeon in another engine), and
/// stays off whenever `XIAOHU_NATIVE_SECOND_QUEUE_WITHOUT` is set so per-kind bisecting is unchanged.
const MORE_SWITCH: &str = "XIAOHU_NATIVE_SECOND_QUEUE_MORE";
/// Whether those four safe kinds of [`MORE`] go by themselves on NVIDIA cards where the second queue is on.
const MORE_BY_ITSELF: bool = true;

/// Parses an on/off switch with `default` when unset or empty.
fn more_switch_on(said: Option<&str>, default: bool) -> bool {
    match said.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") => default,
        Some("1" | "on" | "true" | "yes") => true,
        _ => false,
    }
}

/// Whether `kind` of [`MORE`] is wanted, and whether it was asked for solely by [`MORE_BY_ITSELF`].
/// `own`: `Some(on)` when the kind's own switch is set; `turns`: the kind is in `XIAOHU_NATIVE_PC_PARTS`.
fn more_kind_wanted(kind: u32, own: Option<bool>, turns: bool, more_on: bool, savings_on: bool, explicit_without: bool) -> (bool, bool) {
    if turns {
        return (true, false);
    }
    if let Some(on) = own {
        return (on, false);
    }
    if kind == LIGHTS_WATER {
        return (false, false);
    }
    let auto = more_on && savings_on && !explicit_without;
    (auto, auto)
}

/// Why such a part is not put in place. `queues`: the title's compute has queues of its own in this run.
fn more_may_not(queues: bool, nvidia: bool, any_card: bool) -> Option<&'static str> {
    match (queues, nvidia || any_card) {
        (false, _) => Some("the title's compute has no queues of its own in this run (XIAOHU_NATIVE_SECOND_QUEUE)"),
        (_, false) => Some("it is for NVIDIA's cards until it has been driven there (XIAOHU_NATIVE_SECOND_QUEUE_MORE_ANY_CARD=1: here, too)"),
        _ => None,
    }
}

/// Those of them that somebody asks for (or [`MORE_BY_ITSELF`] brings on NVIDIA cards with queues) are put in place, or say why not. Once, when the recording threads are set up.
pub(super) fn puts_more(queues: bool) {
    if super::faces::asked() {
        let nvidia = crate::render::first_card().is_some_and(|(maker, _)| maker == NVIDIA);
        let not = more_may_not(queues, nvidia, xiaohu_native_core::switch::on(MORE_ANY_CARD));
        super::faces::begins(LIVE.get().map(|live| live.base), not, SECOND_QUEUE.turns());
    }
    let more_on = more_switch_on(std::env::var(MORE_SWITCH).ok().as_deref(), MORE_BY_ITSELF);
    let savings_on = more_switch_on(std::env::var(super::parts::SAVINGS_SWITCH).ok().as_deref(), super::parts::SAVINGS_BY_ITSELF);
    let explicit_without = std::env::var("XIAOHU_NATIVE_SECOND_QUEUE_WITHOUT").ok().is_some_and(|v| !v.trim().is_empty());
    let wanted: Vec<_> = MORE
        .iter()
        .filter_map(|(part, kind)| {
            let own = std::env::var_os(part.switch).is_some().then(|| xiaohu_native_core::switch::on(part.switch));
            let (yes, by_itself) = more_kind_wanted(*kind, own, part.turns(), more_on, savings_on, explicit_without);
            yes.then_some((*part, *kind, by_itself))
        })
        .collect();
    if wanted.is_empty() {
        return;
    }
    let nvidia = crate::render::first_card().is_some_and(|(maker, _)| maker == NVIDIA);
    let not = more_may_not(queues, nvidia, xiaohu_native_core::switch::on(MORE_ANY_CARD));
    for (part, kind, by_itself) in wanted {
        match not {
            None => part.is_there(&format!(
                "the title's passes of kind {kind:#x}{} go to the queues of its compute too, not beside the draws{}",
                if kind == WATER { " (the water is worked out)" } else { "" },
                if by_itself { format!(" ({MORE_SWITCH}=0: none)") } else { String::new() },
            )),
            Some(why) if !by_itself => part.is_not(why),
            Some(_) => {}
        }
    }
}

/// The kinds whose part is in place, and those of them that are not held off just now.
fn more_now() -> (u32, u32) {
    MORE.iter().filter(|(part, _)| part.is_in_place()).fold((0, 0), |(stands, runs), (part, kind)| (stands | kind, if part.works() { runs | kind } else { runs }))
}

/// Every kind of [`MORE`].
fn all_more() -> u32 {
    MORE.iter().fold(0, |all, (_, kind)| all | kind)
}

/// What the title makes for a kind **once, as it sets itself up**: a place of its code that makes it, compared before it is believed, and the word it leaves.
/// It makes the four signals of the water and the two marks of the particles only if the kind may go just then. Without the signals its own code would signal
/// with nothing there, without the mark it never sends the kind again. (Of [`MORE`]'s others: the two signals of the glowing windows are made in any case,
/// those of the water's light wherever there is such water.)
struct Needs {
    kind: u32,
    /// `lea rcx, [word]` in front of the making of a signal, or `mov byte ptr [word], al` behind the question.
    code: (usize, &'static [u8]),
    word: usize,
    /// A pointer, or else a byte that is 1.
    pointer: bool,
}
const NEEDS: [Needs; 8] = [
    Needs { kind: 0x4, code: (0x577_9E49, &[0x88, 0x05, 0xE1, 0xF0, 0x65, 0x04]), word: 0x9DD_8F30, pointer: false },
    Needs { kind: 0x8, code: (0x577_9E54, &[0x88, 0x05, 0xD7, 0xF0, 0x65, 0x04]), word: 0x9DD_8F31, pointer: false },
    Needs { kind: WATER, code: (0x262_0A25, &[0x48, 0x8D, 0x0D, 0x24, 0x35, 0x09, 0x05]), word: 0x76B_3F50, pointer: true },
    Needs { kind: WATER, code: (0x262_0A3C, &[0x48, 0x8D, 0x0D, 0x15, 0x35, 0x09, 0x05]), word: 0x76B_3F58, pointer: true },
    Needs { kind: WATER, code: (0x262_0A53, &[0x48, 0x8D, 0x0D, 0x06, 0x35, 0x09, 0x05]), word: 0x76B_3F60, pointer: true },
    Needs { kind: WATER, code: (0x262_0A6A, &[0x48, 0x8D, 0x0D, 0xF7, 0x34, 0x09, 0x05]), word: 0x76B_3F68, pointer: true },
    Needs { kind: LIGHTS_WATER, code: (0x587_52F7, &[0x48, 0x8D, 0x0D, 0x9A, 0x4B, 0x32, 0x02]), word: 0x7B9_9E98, pointer: true },
    Needs { kind: LIGHTS_WATER, code: (0x587_530E, &[0x48, 0x8D, 0x0D, 0x8B, 0x4B, 0x32, 0x02]), word: 0x7B9_9EA0, pointer: true },
];

/// The kinds of `all` that have everything of [`NEEDS`] they need (`there`: whether the one with this number is).
fn made_of(all: u32, there: impl Fn(usize) -> bool) -> u32 {
    NEEDS.iter().enumerate().filter(|(n, _)| !there(*n)).fold(all, |made, (_, needs)| made & !needs.kind)
}

/// The kinds of [`MORE`] for which the title has made what they need, by now. None where its code is not the one expected.
///
/// # Safety
/// `base`: where the title's program is mapped.
unsafe fn made(base: usize) -> u32 {
    static KNOWN: OnceLock<bool> = OnceLock::new();
    // SAFETY: code and data of the program mapped at `base`, by contract; the data are whole words of the title's.
    unsafe {
        if !*KNOWN.get_or_init(|| NEEDS.iter().all(|n| std::slice::from_raw_parts((base + n.code.0) as *const u8, n.code.1.len()) == n.code.1)) {
            return 0;
        }
        made_of(all_more(), |n| {
            let at = base + NEEDS[n].word;
            if NEEDS[n].pointer { (at as *const usize).read_volatile() != 0 } else { (at as *const u8).read_volatile() == 1 }
        })
    }
}

/// The kinds of [`MORE`] that go in the frame prepared next. `stands`: those whose part is in place; `runs`: those of them not held off just now; `made`:
/// those the title has made everything for; `world`: the world has been drawn once in this run.
///
/// Until then a part in place lets its kind go whether it is its turn or not, as the title does by itself: so the title makes what it needs ([`Needs`]).
/// From then on the turns count, and a kind without what it needs never goes.
fn more_goes(stands: u32, runs: u32, made: u32, world: bool) -> u32 {
    if world { stands & runs & made } else { stands }
}

/// Says once in a run of each of these kinds that it stays beside the draws.
fn tell_of_unmade(kinds: u32) {
    static TOLD: AtomicU32 = AtomicU32::new(0);
    let new = kinds & !TOLD.fetch_or(kinds, Ordering::Relaxed);
    for (_, kind) in MORE.iter().filter(|(_, kind)| new & kind != 0) {
        tracing::warn!("async compute: the title has not made what its passes of kind {kind:#x} need: they stay beside the draws, and the part that lets them go is NOT at work");
    }
}

/// Of the passes `next` that may go to the queues, those of `back` stay beside the draws, but for those of `more`: what goes, and what is held back (it may
/// go again in a later frame).
fn shared_out(next: u32, back: u32, more: u32) -> (u32, u32) {
    let back = next & back & !more;
    (next & !back, back)
}

/// What the watch's line says of them: nothing where none is in place.
fn more_said(frames: [u32; 5], in_place: [bool; 5], water: u32) -> String {
    let water = |kind: u32| if kind == WATER { format!(" (with water to work out in {water})") } else { String::new() };
    let each: Vec<_> =
        MORE.iter().zip(frames).zip(in_place).filter(|(_, there)| *there).map(|(((_, kind), frames), _)| format!("{kind:#x} in {frames} frames{}", water(*kind))).collect();
    if each.is_empty() { String::new() } else { format!("; more kinds of passes went to the queues: {}", each.join(", ")) }
}

/// What may go there next, of what may now and what was held back.
fn allowed_next(now: u32, held_back: &AtomicU32, on: bool) -> u32 {
    if on {
        return now | held_back.swap(0, Ordering::Relaxed);
    }
    held_back.fetch_or(now, Ordering::Relaxed);
    0
}

/// After the title's constructor of the async queue (`this`): its rows by
/// compute id made nine, the added ones copies of the build's last (the
/// constructor makes all of them alike).
pub(super) fn queue_made(this: usize) {
    let (Some(live), Some(())) = (LIVE.get(), KEPT.get()) else { return };
    let a = live.slots;
    // SAFETY: the queue the title's constructor just made; its rows' block
    // is the title's, allocated with the title's allocator, which its
    // destructor frees with `queue_free`.
    unsafe {
        let rows = (this + a.queue_rows_at) as *mut usize;
        let first = (this + a.queue_first_at) as *const u8;
        let count = (this + a.queue_count_at) as *mut u32;
        if *first as usize != AsyncSlots::COMPUTE_FIRST || *count as usize != AsyncSlots::COMPUTE_BUILT || rows.read() == 0 {
            fatal(format_args!("the async queue has rows from {} for {}, not 5 for 6", *first, *count));
        }
        let allocate: extern "system" fn(usize) -> usize = std::mem::transmute(live.base + a.queue_allocate);
        let free: extern "system" fn(usize) = std::mem::transmute(live.base + a.queue_free);
        let new = allocate(AsyncSlots::COMPUTE * a.queue_row);
        if new == 0 {
            fatal(format_args!("no memory for the async queue's rows"));
        }
        let old = rows.read();
        std::ptr::copy_nonoverlapping(old as *const u8, new as *mut u8, AsyncSlots::COMPUTE_BUILT * a.queue_row);
        let last = old + (AsyncSlots::COMPUTE_BUILT - 1) * a.queue_row;
        for row in AsyncSlots::COMPUTE_BUILT..AsyncSlots::COMPUTE {
            std::ptr::copy_nonoverlapping(last as *const u8, (new + row * a.queue_row) as *mut u8, a.queue_row);
        }
        rows.write(new);
        count.write(AsyncSlots::COMPUTE as u32);
        free(old);
    }
}

/// A line every 5 s: indices and compute ids in use and at most, the
/// canaries, the records made and those past 16 bits.
fn watch() {
    let spawned = std::thread::Builder::new().name("pc-second-queue".into()).spawn(|| {
        let Some(live) = LIVE.get() else { return };
        loop {
            std::thread::sleep(std::time::Duration::from_secs(5));
            let indices = AsyncSlots::INDICES as u32 - INDICES.load(Ordering::Relaxed).count_ones();
            let ids = AsyncSlots::COMPUTE as u32 - COMPUTE_IDS.load(Ordering::Relaxed).count_ones();
            // SAFETY: the canaries' places in our block, as written.
            let broken: Vec<String> = (0..live.homes.len())
                .filter(|&i| unsafe { (canary_at(live, i) as *const u64).read_unaligned() } != CANARY)
                .map(|i| format!("title+{:#x}", arrays(live.slots).nth(i).map_or(0, |t| t.rva)))
                .collect();
            let mut line = format!(
                "async compute: indices {indices} in use (at most {}), compute ids {ids} in use (at most {}), canaries {}, records {} made ({} KiB), {} past {} subresources{}",
                INDICES_PEAK.load(Ordering::Relaxed),
                COMPUTE_PEAK.load(Ordering::Relaxed),
                if broken.is_empty() { "intact".to_owned() } else { format!("BROKEN at {}", broken.join(", ")) },
                RECORDS[1].load(Ordering::Relaxed),
                RECORDS[0].load(Ordering::Relaxed) / 1024,
                RECORDS[2].load(Ordering::Relaxed),
                most_subresources(),
                more_said(std::array::from_fn(|i| MORE_FRAMES[i].load(Ordering::Relaxed)), std::array::from_fn(|i| MORE[i].0.is_in_place()), WATER_FRAMES.load(Ordering::Relaxed))
            );
            line.push_str(&cpu_guard_said(CPU_PAUSED_FRAMES.load(Ordering::Relaxed), CPU_STEP_BACKS.load(Ordering::Relaxed)));
            line.push_str(&super::faces::said());
            if broken.is_empty() && RECORDS[2].load(Ordering::Relaxed) == 0 {
                tracing::info!("{line}");
            } else {
                tracing::warn!("{line}");
                stops("its tables are not as they should be");
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!("async compute: no watch thread: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_guard_is_bound_to_six_core_rule_and_latches_against_oscillation() {
        // Bound strictly to six-core rule unless explicitly overridden.
        assert!(!cpu_guard_wanted_with(None, false));
        assert!(cpu_guard_wanted_with(None, true));
        assert!(!cpu_guard_wanted_with(Some(false), true));
        assert!(cpu_guard_wanted_with(Some(true), false));

        let mut g = CpuGuard::new();
        let mut seq = 0u64;
        let mut feed = |g: &mut CpuGuard, n: u32, done_us: u32, span_us: u32, hold: Option<f32>| -> (bool, Vec<CpuEdge>) {
            let mut edges = Vec::new();
            let mut paused = false;
            for _ in 0..n {
                seq += 1;
                let (p, edge) = g.step(true, Some((seq, done_us, span_us)), hold);
                paused = p;
                if let Some(e) = edge {
                    edges.push(e);
                }
            }
            (paused, edges)
        };
        // Non-world frames and GPU-bound frames never trip.
        assert_eq!(g.step(false, Some((999, 12_000, 13_000)), Some(0.0)), (false, None));
        assert_eq!(feed(&mut g, 200, 4_800, 22_000, Some(12.5)), (false, vec![]));
        assert_eq!(feed(&mut g, 200, 10_000, 22_000, Some(7.0)), (false, vec![]));
        // Brief 5-frame streaming hitch does not trip.
        assert_eq!(feed(&mut g, 5, 45_000, 46_000, Some(0.0)), (false, vec![]));
        assert_eq!(feed(&mut g, 20, 8_000, 20_000, Some(6.0)), (false, vec![]));
        // Sustained CPU-bound 6C/12T (11.8 ms done of 14.4 ms span, hold 0.2 ms): trips cleanly.
        let (paused, edges) = feed(&mut g, 120, 11_800, 14_400, Some(0.2));
        assert!(paused && edges == [CpuEdge::SteppedBack], "paused={paused} edges={edges:?}");
        // Borderline feedback after stepping back (rest 5.5 ms, hold 4.0 ms — previously resumed and oscillated): stays paused!
        assert_eq!(feed(&mut g, 400, 10_000, 15_500, Some(4.0)), (true, vec![]));
        // Clearly GPU-bound again (rest 14 ms, hold 8.0 ms): resumes after RESUME_FRAMES (300).
        let (paused, edges) = feed(&mut g, 350, 7_000, 21_000, Some(8.0));
        assert!(!paused && edges == [CpuEdge::Resumed], "paused={paused} edges={edges:?}");
        // Second trip within CALM_RESET_FRAMES doubles backoff (300 -> 600).
        let (paused, edges) = feed(&mut g, 160, 22_300, 30_700, Some(0.2));
        assert!(paused && edges == [CpuEdge::SteppedBack] && g.backoff == 2, "backoff={}", g.backoff);
        assert_eq!(feed(&mut g, 300, 6_000, 20_000, Some(9.0)), (true, vec![]));
        let (paused, edges) = feed(&mut g, 350, 6_000, 20_000, None);
        assert!(!paused && edges == [CpuEdge::Resumed], "paused={paused} edges={edges:?}");
        // Third trip within CALM_RESET_FRAMES latches paused for the rest of the run (no endless swinging).
        let (paused, edges) = feed(&mut g, 160, 22_300, 30_700, Some(0.2));
        assert!(paused && edges == [CpuEdge::Latched] && g.latched);
        assert_eq!(feed(&mut g, 1000, 4_000, 24_000, Some(15.0)), (true, vec![]));
        assert_eq!(cpu_guard_said(0, 0), "");
        assert_eq!(cpu_guard_said(420, 2), "; cpu guard: stepped back 420 frames (2 times)");
    }

    /// Without queues of its own nothing is stopped; stopped, no pass goes there, and none that the title allows meanwhile.
    #[test]
    fn after_a_fault_no_pass_goes_there() {
        stops("a test");
        assert!(!kept() && !STOPPED.load(Ordering::Relaxed));
        let held = AtomicU32::new(0);
        assert_eq!([0xDE4F, 0, 0x20, 0xDE4F].map(|now| allowed_next(now, &held, false)), [0; 4]);
        // With nothing wrong the title's own word stays as it is.
        let held = AtomicU32::new(0);
        assert_eq!([0xDE4F, 0, 0x20].map(|now| allowed_next(now, &held, true)), [0xDE4F, 0, 0x20]);
    }

    #[test]
    fn passes_that_stay_take_turns() {
        assert_eq!(Without::of("0x20, 40,FF00:300"), Some(Without { bits: vec![0x20, 0x40, 0xff00], frames: 300 }));
        assert_eq!(Without::of("76b8fe4"), Some(Without { bits: vec![0x76b_8fe4], frames: 600 }));
        assert_eq!(["", "x", "1:0", "1:", "1,,2"].map(Without::of), [None, None, None, None, None]);
        let two = Without::of("1,2:10").unwrap();
        assert_eq!([0, 9, 10, 19, 20].map(|n| two.now(n, 7)), [1, 1, 2, 2, 1]);
        let each = Without::of(" each:10").unwrap();
        assert_eq!([0, 10, 20, 30, 40, 50].map(|n| each.now(n, 0b101_0010)), [0, 0b101_0010, 0b10, 0b1_0000, 0b100_0000, 0]);
        // Those that win nothing, only where nobody says others.
        assert_eq!((stays(None, false, false), stays(Some("20"), true, false), stays(Some("x"), true, true)), (None, Without::of("20"), None));
        assert_eq!(0xde4f & !stays(None, true, false).unwrap().now(0, 0xde4f), 0x5c43);
        // What stayed back may go again.
        let back = AtomicU32::new(0);
        back.fetch_or(0b110 & 0b10, Ordering::Relaxed);
        assert_eq!(allowed_next(0b100, &back, true), 0b110);
    }

    /// With few processors it is on by itself only where somebody says that few may have it, and then by the rest of the rule as ever.
    #[test]
    fn few_processors_have_it_by_itself_only_where_that_is_said() {
        let ours = Pc { card: Some((NVIDIA, 11_994)), rtx_40: true, few: false, rays: true, generates: false, mods: false, few_too: false, ..Pc::default() };
        let few = Pc { few: true, ..ours };
        assert!(is_for(ours) && !is_for(few) && is_for(Pc { few_too: true, ..few }) && is_for(Pc { few_too: true, ..ours }));
        for other in [Pc { rtx_40: false, ..few }, Pc { rays: false, ..few }, Pc { generates: true, ..few }, Pc { mods: true, ..few }, Pc { card: Some((NVIDIA, 8_100)), ..few }] {
            assert!(!is_for(Pc { few_too: true, ..other }), "{other:?}");
        }
        assert_eq!(decide(None, false, true, Pc { few_too: true, ..few }, false, false), Why::Card(true));
        assert_eq!(decide(None, false, true, few, false, false), Why::Card(false));
        assert!(!Pc::default().few_too);
    }

    /// With generated pictures it is on by itself only where somebody says so, and then by the rest of the rule as ever.
    #[test]
    fn generated_pictures_have_it_by_itself_only_where_that_is_said() {
        let ours = Pc { card: Some((NVIDIA, 11_994)), rtx_40: true, rays: true, ..Pc::default() };
        let makes = Pc { generates: true, ..ours };
        assert!(is_for(ours) && !is_for(makes) && is_for(Pc { generated_too: true, ..makes }) && is_for(Pc { generated_too: true, ..ours }));
        for other in [Pc { rtx_40: false, ..makes }, Pc { few: true, ..makes }, Pc { rays: false, ..makes }, Pc { mods: true, ..makes }, Pc { card: Some((NVIDIA, 8_100)), ..makes }] {
            assert!(!is_for(Pc { generated_too: true, ..other }), "{other:?}");
        }
        assert!(!Pc::default().generated_too);
    }

    /// With mods switched on in the menu it is on by itself only where `mods_too` (or `MORE_PCS=mods`) says so, and on the measured card class alone.
    #[test]
    fn mods_have_it_by_itself_only_where_that_is_said() {
        let ours = Pc { card: Some((NVIDIA, 11_994)), rtx_40: true, rays: true, ..Pc::default() };
        let modded = Pc { mods: true, ..ours };
        assert!(is_for(ours) && !is_for(modded) && is_for(Pc { mods_too: true, ..modded }) && is_for(Pc { mods_too: true, ..ours }));
        for other in [
            Pc { rtx_40: false, ..modded },
            Pc { rtx_40: false, rtx_30: true, ..modded },
            Pc { rtx_40: false, rtx_50: true, ..modded },
            Pc { few: true, ..modded },
            Pc { rays: false, ..modded },
            Pc { generates: true, ..modded },
            Pc { card: Some((NVIDIA, 8_100)), ..modded },
            Pc { card: Some((0x1002, 16_384)), ..modded },
        ] {
            assert!(!is_for(Pc { mods_too: true, ..other }), "{other:?}");
        }
        // Both generated pictures and mods on together need both switches, and still require rays on and the measured card class.
        let both = Pc { generates: true, mods: true, ..ours };
        assert!(!is_for(both) && !is_for(Pc { generated_too: true, ..both }) && !is_for(Pc { mods_too: true, ..both }));
        assert!(is_for(Pc { generated_too: true, mods_too: true, ..both }));
        assert!(!is_for(Pc { rays: false, generated_too: true, mods_too: true, ..both }));
        // A lost card turns the second queue off for every one of these groups on the next start.
        for pc in [ours, Pc { generates: true, generated_too: true, ..ours }, Pc { mods: true, mods_too: true, ..ours }, Pc { generated_too: true, mods_too: true, ..both }] {
            assert_eq!(decide(None, false, true, pc, false, false), Why::Card(true), "{pc:?}");
            assert_eq!(decide(None, false, true, pc, false, true), Why::Lost, "{pc:?}");
        }
        assert!(!Pc::default().mods_too);
        // The defaults let generated pictures and mods in with rays on, while rays off stays out.
        assert!(GENERATED_HAVE_IT && MODS_HAVE_IT && !RAYLESS_HAVE_IT);
    }

    /// RTX 30 (including 10 GB RTX 3080 at ~10,053 MB) and RTX 50 from `LEAST_MB` on get the second queue by themselves with rays,
    /// each with its own `=0` opt-out and the same bad-end / lost-card safety net as RTX 40.
    #[test]
    fn rtx_30_and_50_have_it_by_itself_with_per_series_opt_out_and_bad_end_net() {
        assert!(RTX_30_HAVE_IT && RTX_50_HAVE_IT);
        assert!(!Pc::default().rtx_30_too && !Pc::default().rtx_50_too);
        let rtx30_10g = Pc { card: Some((NVIDIA, 10_053)), rtx_30: true, rtx_30_too: true, rays: true, ..Pc::default() };
        let rtx50_12g = Pc { card: Some((NVIDIA, 12_010)), rtx_50: true, rtx_50_too: true, rays: true, ..Pc::default() };
        assert!(is_for(rtx30_10g) && is_for(rtx50_12g));
        // Per-series opt-out (`=0`) removes only that series.
        assert!(!is_for(Pc { rtx_30_too: false, ..rtx30_10g }));
        assert!(!is_for(Pc { rtx_50_too: false, ..rtx50_12g }));
        assert!(is_for(Pc { rtx_30_too: false, ..rtx50_12g }));
        assert!(is_for(Pc { rtx_50_too: false, ..rtx30_10g }));
        // 8 GB cards, RTX 20, rayless, few cores, Radeon and Intel Arc stay out.
        for no in [
            Pc { card: Some((NVIDIA, 8_188)), ..rtx30_10g },
            Pc { card: Some((NVIDIA, 8_188)), ..rtx50_12g },
            Pc { card: Some((NVIDIA, 11_000)), rtx_30: false, ..rtx30_10g },
            Pc { rays: false, ..rtx30_10g },
            Pc { rays: false, ..rtx50_12g },
            Pc { few: true, ..rtx30_10g },
            Pc { few: true, ..rtx50_12g },
            Pc { card: Some((0x1002, 16_384)), ..rtx50_12g },
            Pc { card: Some((0x8086, 12_216)), ..rtx50_12g },
        ] {
            assert!(!is_for(no), "{no:?}");
        }
        // Bad-end / lost-card safety net disables automatic activation on both series.
        for pc in [rtx30_10g, rtx50_12g] {
            assert_eq!(decide(None, false, true, pc, false, false), Why::Card(true), "{pc:?}");
            assert_eq!(decide(None, false, true, pc, false, true), Why::Lost, "{pc:?}");
        }
    }

    /// Whom the launcher sets up anew plays without rays and with generated pictures: it takes both words, and the rest of the rule holds.
    #[test]
    fn a_new_player_has_it_by_both_words_and_by_no_single_one() {
        let new = Pc { card: Some((NVIDIA, 11_994)), rtx_40: true, rays: false, generates: true, ..Pc::default() };
        let rayless = Also { rayless: true, ..Also::default() };
        assert!(!is_for(new) && !is_for(Pc { also: rayless, ..new }) && !is_for(Pc { generated_too: true, ..new }));
        let both = Pc { also: rayless, generated_too: true, ..new };
        assert!(is_for(both));
        for no in [Pc { few: true, ..both }, Pc { mods: true, ..both }, Pc { rtx_40: false, ..both }, Pc { card: Some((NVIDIA, 8_188)), ..both }, Pc { card: Some((0x1002, 16_384)), ..both }] {
            assert!(!is_for(no), "{no:?}");
        }
    }

    #[test]
    fn they_go_first_unless_the_usual_rank_is_said() {
        assert_eq!([None, Some(""), Some("1"), Some("high"), Some(" Usual ")].map(ranks_first), [true, true, true, true, false]);
    }

    /// Each word lets in the PCs it names and no others, and all the rest of the rule holds for them.
    #[test]
    fn more_pcs_have_it_by_itself_only_by_their_word() {
        assert_eq!(Also::of(""), (Also::default(), vec![]));
        assert_eq!(Also::of(" mods,RTX50 ,,rtx20"), (Also { mods: true, rtx_50: true, ..Also::default() }, vec!["rtx20"]));
        let ours = Pc { card: Some((NVIDIA, 11_994)), rtx_40: true, rays: true, ..Pc::default() };
        let all = Also { mods: true, rtx_30: true, rtx_50: true, rayless: true };
        let others = [
            (Pc { mods: true, ..ours }, Also { mods: true, ..Also::default() }),
            (Pc { rtx_40: false, rtx_30: true, ..ours }, Also { rtx_30: true, ..Also::default() }),
            (Pc { rtx_40: false, rtx_50: true, ..ours }, Also { rtx_50: true, ..Also::default() }),
            (Pc { rays: false, ..ours }, Also { rayless: true, ..Also::default() }),
        ];
        for (i, (pc, _)) in others.iter().enumerate() {
            assert!(!is_for(*pc));
            for (j, (_, also)) in others.iter().enumerate() {
                assert_eq!(is_for(Pc { also: *also, ..*pc }), i == j, "{pc:?} {also:?}");
            }
            for no in [Pc { few: true, ..*pc }, Pc { generates: true, ..*pc }, Pc { card: Some((NVIDIA, 8_100)), ..*pc }, Pc { card: Some((0x1002, 16_000)), ..*pc }] {
                assert!(!is_for(Pc { also: all, ..no }), "{no:?}");
            }
        }
        // (The second is an RTX 20, or a card with no name we know.)
        assert!(is_for(Pc { also: all, ..ours }) && !is_for(Pc { rtx_40: false, also: all, ..ours }));
    }

    /// While mods may look nothing goes to the queues; that time begins with the world, ends by itself, and then all that was held back goes.
    #[test]
    fn nothing_goes_there_while_a_mod_may_still_look() {
        let (left, held) = (AtomicU32::new(2), AtomicU32::new(0));
        let mut now = 0xde4f;
        for (world, goes) in [(false, 0), (false, 0), (true, 0), (true, 0), (true, 0xde4f), (false, 0xde4f)] {
            now = allowed_next(now, &held, !still_looks(&left, world));
            assert_eq!(now, goes);
        }
        // Another comes in play.
        left.store(1, Ordering::Relaxed);
        assert!(still_looks(&left, true) && !still_looks(&left, true));
    }

    /// A kind that stays beside the draws goes to the queues while its part works, alone, and stays again in the frame after; what is held back comes back
    /// whole; with nothing held back by itself a part changes nothing; and it is for NVIDIA's cards with queues, or where somebody says so.
    #[test]
    fn one_more_kind_goes_in_its_turn_and_no_other() {
        let stay = stays(None, true, true).unwrap().now(1, 0xde4f);
        assert_eq!(stay, 0x860c);
        assert_eq!(MORE.iter().fold(0, |all, (_, kind)| all | kind), stay, "a part for each kind that stays, and for no other");
        assert_eq!(shared_out(0xde4f, stay, 0), (0x5843, 0x860c));
        let held = AtomicU32::new(0);
        let mut now = 0xde4f;
        for (more, goes) in [(0, 0x5843), (0x8, 0x584b), (0x8, 0x584b), (0, 0x5843), (0x8000 | 0x400, 0xdc43), (0x860c, 0xde4f), (0, 0x5843)] {
            let next = allowed_next(now, &held, true);
            assert_eq!(next, 0xde4f, "what was held back may go again");
            let (went, back) = shared_out(next, stay, more);
            assert_eq!((went, went | back, went & back), (goes, 0xde4f, 0));
            held.fetch_or(back, Ordering::Relaxed);
            now = went;
        }
        // A kind the title does not allow in this frame does not go because of a part; one that is not held back is no part's.
        assert_eq!(shared_out(0x5843, stay, 0x8), (0x5843, 0));
        assert_eq!(shared_out(0xde4f, 0, 0x8), (0xde4f, 0));
        assert_eq!(shared_out(0xde4f, 0x40, 0x8), (0xde0f, 0x40));
        assert!(more_may_not(true, true, false).is_none() && more_may_not(true, false, true).is_none());
        assert!(more_may_not(false, true, true).unwrap().contains("XIAOHU_NATIVE_SECOND_QUEUE"));
        assert!(more_may_not(true, false, false).unwrap().contains(MORE_ANY_CARD));
        assert_eq!(more_said([7; 5], [false; 5], 7), "");
        assert_eq!(more_said([1, 2, 3, 4, 5], [false, true, false, false, true], 9), "; more kinds of passes went to the queues: 0x8 in 2 frames, 0x400 in 5 frames");
        // Of the water it says besides in how many frames there was any.
        assert_eq!(
            more_said([0, 0, 300, 0, 0], [false, false, true, false, false], 280),
            "; more kinds of passes went to the queues: 0x200 in 300 frames (with water to work out in 280)"
        );
    }

    /// The water is the kind the title's own question at the start of a frame is for, it may go there, and it stays with the draws until its part says otherwise.
    #[test]
    fn the_water_is_the_kind_the_title_asks_for() {
        // `mov ecx, 200h`, and on to the question of [`the_light_of_the_water_stays_where_it_is_to`].
        const ASKS: usize = 0x6c_7060;
        const CODE: [u8; 10] = [0xb9, 0x00, 0x02, 0x00, 0x00, 0xe9, 0x36, 0x6d, 0xb6, 0x04];
        let word = |at: usize| u32::from_le_bytes(CODE[at..at + 4].try_into().unwrap());
        assert_eq!((word(1), ASKS + CODE.len() + word(6) as usize), (WATER, 0x522_dda0));
        assert!(MORE.iter().any(|(part, kind)| *kind == WATER && std::ptr::eq(*part, &QUEUE_MORE_200)));
        let back = stays(None, true, true).map_or(0, |w| w.now(0, 0xde4f));
        assert_eq!([shared_out(0xde4f, back, 0).0 & WATER, shared_out(0xde4f, back, WATER).0], [0, 0x5843 | WATER]);
    }

    /// Until the world is there a part in place lets its kind go, also when it is not its turn; from then on only in its turn, and only what the title has made.
    #[test]
    fn what_the_title_has_not_made_never_goes_in_the_world() {
        let (both, all) = (0x8 | WATER, all_more());
        for made in [0, WATER, all] {
            assert_eq!([0, WATER, both].map(|runs| more_goes(both, runs, made, false)), [both; 3]);
        }
        assert_eq!([0, WATER, both].map(|runs| more_goes(both, runs, all, true)), [0, WATER, both]);
        assert_eq!([0, 0x8, WATER].map(|made| more_goes(both, both, made, true)), [0, 0x8, WATER]);
        // No part in place: nothing goes, whatever the title has made.
        assert_eq!([false, true].map(|world| more_goes(0, 0, all, world)), [0; 2]);
    }

    /// One signal of the water's missing, and it stays; the windows need nothing that could be missing.
    #[test]
    fn a_kind_goes_only_with_all_it_needs() {
        let all = all_more();
        assert_eq!((made_of(all, |_| true), made_of(all, |_| false)), (all, 0x8000));
        for (n, needs) in NEEDS.iter().enumerate() {
            assert_eq!(made_of(all, |at| at != n), all & !needs.kind, "{n}");
        }
    }

    /// The four safe remaining kinds (`0x4`, `0x8`, `0x200`, `0x8000`) go by themselves on NVIDIA cards with queues,
    /// while `0x400` (`LIGHTS_WATER`) stays opt-in alone, and `MORE_SWITCH=0`, `SAVINGS=0`, `WITHOUT=...`, and per-kind `=0` each take them back.
    #[test]
    fn safe_more_kinds_go_by_themselves_with_opt_outs_and_water_light_stays_off() {
        assert!(MORE_BY_ITSELF);
        assert_eq!([None, Some(""), Some("1"), Some(" On "), Some("0"), Some("off")].map(|s| more_switch_on(s, true)), [true, true, true, true, false, false]);
        assert_eq!([None, Some(""), Some("1"), Some("0")].map(|s| more_switch_on(s, false)), [false, false, true, false]);
        // Default on: the four safe kinds are wanted by themselves; `LIGHTS_WATER` (`0x400`) is not.
        for kind in [0x4, 0x8, WATER, 0x8000] {
            assert_eq!(more_kind_wanted(kind, None, false, true, true, false), (true, true), "{kind:#x}");
            // Per-kind `=0` opts out that single kind; `MORE_SWITCH=0`, `SAVINGS=0`, and explicit `WITHOUT=...` opt out all four.
            assert_eq!(more_kind_wanted(kind, Some(false), false, true, true, false), (false, false), "{kind:#x} own=0");
            assert_eq!(more_kind_wanted(kind, None, false, false, true, false), (false, false), "{kind:#x} MORE=0");
            assert_eq!(more_kind_wanted(kind, None, false, true, false, false), (false, false), "{kind:#x} SAVINGS=0");
            assert_eq!(more_kind_wanted(kind, None, false, true, true, true), (false, false), "{kind:#x} WITHOUT set");
            // Explicit per-kind `=1` or turns still wins over `MORE=0` / `SAVINGS=0` / `WITHOUT`.
            assert_eq!(more_kind_wanted(kind, Some(true), false, false, false, true), (true, false), "{kind:#x} own=1");
            assert_eq!(more_kind_wanted(kind, None, true, false, false, true), (true, false), "{kind:#x} turns");
        }
        // Water light (`0x400`) is never turned on by `MORE_BY_ITSELF`, only by its own switch or turns.
        assert_eq!(more_kind_wanted(LIGHTS_WATER, None, false, true, true, false), (false, false));
        assert_eq!(more_kind_wanted(LIGHTS_WATER, Some(true), false, true, true, false), (true, false));
        assert_eq!(more_kind_wanted(LIGHTS_WATER, None, true, false, false, false), (true, false));
        // Combined with `stays(None, true, true)` (`0x860c`), enabling the four safe kinds leaves only `0x400` (`LIGHTS_WATER`) held back.
        let stay = stays(None, true, true).unwrap().now(0, 0xde4f);
        assert_eq!(shared_out(0xde4f, stay, 0x4 | 0x8 | WATER | 0x8000), (0xde4f & !LIGHTS_WATER, LIGHTS_WATER));
    }

    /// The code that is compared names the word that is read.
    #[test]
    fn what_a_kind_needs_lies_where_the_code_says() {
        for needs in &NEEDS {
            let (rva, code) = needs.code;
            let (names, way) = code.split_at(code.len() - 4);
            let reached = (rva + code.len()).wrapping_add_signed(i32::from_le_bytes(way.try_into().unwrap()) as isize);
            assert_eq!(reached, needs.word, "{rva:#x}");
            assert_eq!(names, if needs.pointer { &[0x48, 0x8D, 0x0D][..] } else { &[0x88, 0x05][..] });
        }
    }

    /// Its switch leaves the water's light with the draws and nothing else, and what somebody says in words goes first.
    #[test]
    fn the_light_of_the_water_stays_where_it_is_to() {
        // How the title asks for it: `mov ecx, 400h`, and on to the question the threads that record ask of each pass, which reads [`GO`].
        const ASKS: usize = 0xe5_ebe0;
        const CODE: [u8; 10] = [0xb9, 0x00, 0x04, 0x00, 0x00, 0xe9, 0xb6, 0xf1, 0x3c, 0x04];
        let word = |at: usize| u32::from_le_bytes(CODE[at..at + 4].try_into().unwrap());
        assert_eq!((word(1), ASKS + CODE.len() + word(6) as usize), (LIGHTS_WATER, 0x522_dda0));
        let goes = |said, fewer, water| 0xde4f & !stays(said, fewer, water).map_or(0, |w| w.now(0, 0xde4f));
        assert_eq!([goes(None, true, false), goes(None, true, true)], [0x5c43, 0x5843]);
        assert_eq!([goes(None, false, false), goes(None, false, true)], [0xde4f, 0xda4f]);
        assert_eq!([goes(Some("820c"), true, true), goes(Some("400"), true, false)], [0x5c43, 0xda4f]);
    }

    /// What a run leaves behind that was cut short is known to the next start alone, and only what this version has left.
    #[test]
    fn a_run_that_was_cut_short_is_known_once() {
        let at = std::env::temp_dir().join(format!("xiaohu-native-runs-beside-{}", std::process::id()));
        std::fs::create_dir_all(&at).unwrap();
        let settings = at.join("settings.ini");
        assert!(ended_badly(&settings).is_empty(), "there was none");
        let file = notes(&at, &[BESIDE]).unwrap();
        assert_eq!([(); 2].map(|()| ended_badly(&settings)), [vec![BESIDE], vec![]]);
        for rows in [vec![FAR_DETAIL], vec![LIGHT_HALVES], vec![BESIDE, FAR_DETAIL], vec![BESIDE, FAR_DETAIL, LIGHT_HALVES]] {
            notes(&at, &rows).unwrap();
            assert_eq!(ended_badly(&settings), rows);
        }
        std::fs::write(&file, "0.0.1\nsecond_queue\nfar_detail").unwrap();
        assert!(ended_badly(&settings).is_empty() && !file.exists(), "another version's");
        // (This process has begun no such run, so its end takes nothing away.)
        notes(&at, &[BESIDE]).unwrap();
        ended(0);
        assert_eq!(ended_badly(&settings), [BESIDE]);
        std::fs::remove_dir_all(&at).unwrap();
    }

    /// On where somebody asks for it or it takes turns; by itself, once it may be, on the PCs it was measured on alone.
    #[test]
    fn it_is_on_where_it_is_asked_for_or_was_measured() {
        let ours = Pc { card: Some((NVIDIA, 11_994)), rtx_40: true, few: false, rays: true, generates: false, mods: false, few_too: false, ..Pc::default() };
        assert_eq!([None, Some("auto"), Some("")].map(|said| decide(said, false, false, ours, false, false)), [Why::Unmeasured; 3]);
        for (turns, by_itself) in [(false, false), (true, false), (false, true), (true, true)] {
            let of = |said| decide(Some(said), turns, by_itself, Pc::default(), true, true).on();
            assert!(of(" On ") && of("1") && !of("0") && !of("off"));
        }
        assert_eq!([None, Some("auto")].map(|said| decide(said, true, false, Pc::default(), true, true)), [Why::Turns; 2]);
        // By itself.
        let of = |pc, wine, lost| decide(None, false, true, pc, wine, lost);
        assert_eq!([of(ours, false, false), of(Pc { card: Some((NVIDIA, 10_053)), ..ours }, false, false)], [Why::Card(true); 2]);
        let cards = [Some((NVIDIA, 8_188)), Some((0x1002, 16_384)), Some((0x8086, 16_384)), None].map(|card| Pc { card, ..ours });
        let others = [Pc { rtx_40: false, ..ours }, Pc { few: true, ..ours }, Pc { rays: false, ..ours }, Pc { generates: true, ..ours }, Pc { mods: true, ..ours }];
        for pc in cards.into_iter().chain(others) {
            assert!(!of(pc, false, false).on(), "{pc:?}");
        }
        assert!(!of(ours, true, false).on() && !of(ours, false, true).on());
        assert!(Why::Turns.on() && !Why::Unmeasured.on());
    }

    /// What may go to a compute queue goes and comes back whole, and what the title allows meanwhile is not lost.
    #[test]
    fn passes_that_were_held_back_come_back() {
        let held = AtomicU32::new(0);
        assert_eq!(allowed_next(0xDE4F, &held, true), 0xDE4F);
        assert_eq!(allowed_next(0xDE4F, &held, false), 0);
        assert_eq!(allowed_next(0, &held, false), 0);
        assert_eq!(allowed_next(0x20, &held, false), 0);
        assert_eq!(allowed_next(0, &held, true), 0xDE6F);
        assert_eq!(allowed_next(0xDE6F, &held, true), 0xDE6F);
    }

    /// The variables that function names are the ones used here.
    #[test]
    fn the_code_names_these_places() {
        let word = |at: usize| i32::from_le_bytes(TAKES_OVER_CODE[at..at + 4].try_into().unwrap()) as isize;
        let of = |at: usize, end: usize| (TAKES_OVER + end) as isize + word(at);
        assert_eq!([of(4, 9), of(13, 17), of(19, 23)], [THERE, ALLOWED, GO].map(|v| v as isize));
    }

    /// Without it a row of a state record is the title's own.
    #[test]
    fn a_state_record_is_the_titles_without_it() {
        assert_eq!((kept(), row_bytes()), (false, 0x60));
        assert_eq!(8 * AsyncSlots::INDICES, 0x90);
    }

    /// The lowest free bit first, a given bit free again, none left is
    /// `None` (the caller stops the process), the peak kept.
    #[test]
    fn indices_are_taken_lowest_first_and_given_back() {
        let (free, peak) = (AtomicU32::new((1 << 18) - 1), AtomicU32::new(0));
        let taken: Vec<u32> = (0..18).map(|_| take_lowest(&free, &peak, 18).unwrap()).collect();
        assert_eq!(taken, (0..18).collect::<Vec<_>>());
        assert_eq!(take_lowest(&free, &peak, 18), None);
        assert_eq!(peak.load(Ordering::Relaxed), 18);
        give(&free, 7, 18);
        give(&free, 3, 18);
        // Out of range (the title's 0x80808080, an id below 5): ignored.
        give(&free, 0x80, 18);
        assert_eq!(take_lowest(&free, &peak, 18), Some(3));
        assert_eq!(take_lowest(&free, &peak, 18), Some(7));
        assert_eq!(take_lowest(&free, &peak, 18), None);
    }

    /// The size stub fits a stub's room and holds the record's size and the
    /// counters' address where its instructions take them.
    #[test]
    fn the_size_stub_is_the_records_size() {
        let stub = size_stub(0x1122_3344_5566_7788);
        assert!(stub.len() <= 48, "{}", stub.len());
        assert_eq!(stub[..2], [0x69, 0xDF]);
        assert_eq!(u32::from_le_bytes(stub[2..6].try_into().unwrap()), 144);
        assert_eq!(u32::from_le_bytes(stub[8..12].try_into().unwrap()) as usize, AsyncSlots::record_size(0));
        assert_eq!(u64::from_le_bytes(stub[14..22].try_into().unwrap()), 0x1122_3344_5566_7788);
        assert_eq!(u32::from_le_bytes(stub[33..37].try_into().unwrap()), 453);
        assert_eq!(most_subresources(), 453);
        assert_eq!(*stub.last().unwrap(), 0xC3);
        // The jump over the rest: `jmp short +21` lands on `mov rdx, rbx`.
        assert_eq!(async_slots(crate::title::BUILD).map(|a| a.record_size[1].old.len()), Some(23));
    }

    /// A record of `count` subresources as it is laid out here, with
    /// index `index`'s epoch set to a mark through the place's routine,
    /// then read back through the other: the build's epochs at +0x50, the
    /// added ones behind the trailer.
    #[test]
    fn the_epoch_routines_read_and_write_where_the_layout_says() {
        for count in [1usize, 2, 7] {
            for index in [0usize, 11, 12, 17] {
                let mut record = vec![0u32; AsyncSlots::record_size(count) / 4 + 1];
                let rec = record.as_mut_ptr() as usize;
                // SAFETY: the count's field of our record.
                unsafe { ((rec + 0x80) as *mut u16).write(count as u16) };
                let mark = 0x5EED_0000 + index as u32;
                let (mut read_a, mut read_b): (u64, u64);
                // SAFETY: the routines touch the record at the epoch's
                // place and nothing else; rbx and rbp are saved around them.
                unsafe {
                    std::arch::asm!(
                        "push rbx",
                        "push rbp",
                        "mov rbp, {i}",
                        "mov esi, {m:e}",
                        "call {store_a}",
                        "call {load_a}",
                        "mov {ra}, rbx",
                        "pop rbp",
                        "pop rbx",
                        i = in(reg) index,
                        m = in(reg) mark,
                        ra = lateout(reg) read_a,
                        store_a = sym xiaohu_native_async_epoch_store_esi,
                        load_a = sym xiaohu_native_async_epoch_load_ebx,
                        in("r13") rec,
                        out("rsi") _,
                    );
                    let at = AsyncSlots::epoch_at(count, index);
                    assert_eq!(((rec + at) as *const u32).read(), mark, "count {count}, index {index}");
                    ((rec + at) as *mut u32).write(mark ^ 0xFFFF);
                    std::arch::asm!(
                        "push rbp",
                        "mov ebp, {m:e}",
                        "call {store_b}",
                        "pop rbp",
                        "call {load_b}",
                        m = in(reg) mark ^ 0xFFFF,
                        store_b = sym xiaohu_native_async_epoch_store_ebp,
                        load_b = sym xiaohu_native_async_epoch_load_r13,
                        in("r14") rec,
                        in("r15") index,
                        lateout("r13") read_b,
                    );
                }
                assert_eq!(read_a as u32, mark);
                assert_eq!(read_b as u32, mark ^ 0xFFFF);
                // Nothing else of the record written.
                let at = AsyncSlots::epoch_at(count, index) / 4;
                assert!(record.iter().enumerate().all(|(k, &w)| k == at || k == 0x80 / 4 || w == 0));
            }
        }
    }
}
