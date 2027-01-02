//! "Tune my PC": one button that finds the best-looking settings which reach a frame rate on this PC, puts them on, and shows before and after on one
//! card. `crate::scene::bench::tune` searches, in a game begun anew with a copy of the player's saves and settings, as F1's benchmark does; that game
//! begins the player's again, and here the result is taken.
//!
//! The player's settings are touched in one place only, [`apply`], after the run, and what they were is written down first ([`before_file`]). What is
//! asked for waits in a file of its own ([`job_file`]), which says how far it is: a run that never came back (a crash, a closed window, the power) changes
//! nothing, and one that was cut off while the settings were put on has them put back at the next start ([`Then`]).
use std::path::PathBuf;
use std::time::Duration;

use super::base::core::i18n;
use super::base::game::settings::SETTINGS;
use super::look::studio;
use super::{State, bench_run, menu};
use crate::scene::bench::tune::knows::Cause;
use crate::scene::bench::{self, tune::Change, tune::Found, tune::Limit, tune::Numbers};

fn tr(key: &'static str) -> &'static str {
    i18n::text(key)
}

fn fmt(key: &'static str, args: &[&dyn std::fmt::Display]) -> String {
    i18n::format(key, args)
}

/// The card of a run that was just taken, until the world is drawn: before that the title's first pages want the keys, and a menu that lies open over
/// them keeps the player from getting into the game. (Seen on the bench: the game that came back stood at its first page for good.)
static CARD: std::sync::Mutex<Option<(String, Kind)>> = std::sync::Mutex::new(None);
static CARD_WAITS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// At every look of the menu at its keys: shows the card that waits, once the world is there.
pub(super) fn shows(s: &mut State) {
    use std::sync::atomic::Ordering::Relaxed;
    if !CARD_WAITS.load(Relaxed) || !crate::render::frames::world_drawn() {
        return;
    }
    opens(s);
}

/// Shows the card that waits, if one does.
fn opens(s: &mut State) {
    CARD_WAITS.store(false, std::sync::atomic::Ordering::Relaxed);
    let Some((rows, kind)) = CARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() else { return };
    studio::show_results(s, &rows);
    studio::results_cursor(s, kind);
}

/// What is asked for, until its result is taken: [`RUNS`] or [`APPLIES`].
fn job_file(s: &State) -> PathBuf {
    s.path.with_file_name("tune-job.txt")
}

/// What the settings it changed were before: a line `key = word` for each.
fn before_file(s: &State) -> PathBuf {
    s.path.with_file_name("tune-before.txt")
}

/// What a run found that does not reach the goal, as the run wrote it down. It waits here until the player takes its settings.
fn offer_file(s: &State) -> PathBuf {
    s.path.with_file_name("tune-offer.txt")
}

/// The run is under way, and nothing of the player's is changed.
const RUNS: &str = "run";
/// The settings are being put on: what they were is in [`before_file`] already.
const APPLIES: &str = "apply";

/// How long all of it takes, in minutes, for the player to read before it begins.
pub(super) fn minutes() -> u32 {
    bench::tune::minutes()
}

/// The goals there are, and their frames a second. `hz`: the screen's rate; the goal of that name is there where it is more than 60.
pub(super) fn goals(hz: u32) -> Vec<(String, u32)> {
    let mut goals = vec![(tr("tune.goal.sixty").to_owned(), 60)];
    if (61..=500).contains(&hz) {
        goals.push((fmt("tune.goal.screen", &[&hz]), hz));
    }
    goals.push((tr("tune.goal.picture").to_owned(), 40));
    goals
}

/// What stands beside the page's row `at`.
pub(super) fn help(at: usize, hz: u32) -> String {
    let about = fmt("look.tune.about", &[&minutes()]);
    if at != goals(hz).len() {
        let [rays, _] = crate::render::rays_and_pictures_wanted();
        return with_warning(about, rays && crate::render::rays_are_on_trial());
    }
    let yours = labels(bench::tune::by_hand(bench::tune::own).iter().copied());
    let hand = tr("tune.hand.about").to_owned();
    if yours.is_empty() { hand } else { format!("{hand} {}", fmt("tune.hand.yours", &[&yours])) }
}

/// `trial`: the run would have ray tracing on an RX 9000. The four on record that were lost with it were so 27 to 61 seconds after the start, and a run
/// takes minutes; rays count from a start on, so the run cannot turn them off itself. The player reads it before they press the button, in the words
/// of the row for rays.
fn with_warning(about: String, trial: bool) -> String {
    if trial { format!("{} {about}", tr("look.start.ray_tracing.experimental")) } else { about }
}

/// The settings of these keys as the menu names them.
fn labels<'a>(keys: impl Iterator<Item = &'a str>) -> String {
    let label = |key: &str| SETTINGS.iter().find(|def| def.key == key).map(|def| menu::setting_label(def).to_owned());
    keys.filter_map(label).collect::<Vec<_>>().join(", ")
}

/// Starts it: the game begins anew for the run. `fps`: the goal; `hand`: what the player chose may be lowered too.
pub(super) fn begin(s: &mut State, fps: u32, hand: bool) -> Result<(), String> {
    begin_without(s, fps, hand, Vec::new())
}

/// The same; the game that begins anew, and every one after it, is without the variables `without`.
fn begin_without(s: &mut State, fps: u32, hand: bool, without: Vec<String>) -> Result<(), String> {
    // (Without one the run would wait five minutes for a world that never comes.)
    if bench::has_save() == Some(false) {
        return Err(tr("tune.no_save").to_owned());
    }
    if !crate::system::saves_settle(Duration::from_secs(5)) {
        return Err("The game is still saving. Try again in a moment.".into());
    }
    let with = bench::ready_for_tune(fps, hand)?;
    let copy = bench::copied().ok_or("the game has no data folder yet")?;
    bench_run::hand_on(s, &copy, &super::read_text(&super::menu_path(&s.path)).unwrap_or_default())?;
    super::save(&job_file(s), RUNS).map_err(|e| e.to_string())?;
    tracing::info!("settings       menu: tune my PC for {fps} fps{}", if hand { ", the player's own choices too" } else { "" });
    s.menu.note = Some(tr("bench.run.restarting").to_owned());
    crate::system::again(with, without);
    Ok(())
}

// ---- Asked for by the launcher ------------------------------------------------------------------------------------------------------------

/// `XIAOHU_NATIVE_TUNE_AT_START=<fps> <0|1> [<stamp>]`: the launcher's page "Before you play" asks for a run before the game is played. This start
/// makes the copy of the saves as the button does and begins anew into the run; the game that comes back has the set on and the card open. `1`: what
/// the player chose may be lowered too. The stamp is the asking's own name: the same one is never taken up twice, so a launcher that leaves the
/// variable where it is tunes once and not at every start. Where there is no save yet, nothing is begun and the game is played as it is.
pub(super) const AT_START: &str = "XIAOHU_NATIVE_TUNE_AT_START";

/// What this start and the last run came to, for the launcher to read (`tune-state.txt` beside the settings): lines `key = value`.
/// `asked`: the stamp taken up last; `when`; `goal`; `result` (`reached`, `already`, `offered`, `nearest`, `nothing`, `processor`, `held`, `cut`, `back`,
/// `no-save`, `failed`); `before` and `after` (frames a second, and the 1% low); `changed` (how many settings); `rough` (1: the frame rate moved by
/// itself while it was measured).
fn state_file(s: &State) -> PathBuf {
    s.path.with_file_name("tune-state.txt")
}

/// The state with these lines in the place of those of the same keys.
fn state_with(old: &str, new: &[(&str, String)]) -> String {
    let mut all = super::pairs(old);
    for (key, value) in new {
        // (A value of one line, and never an empty one: the file's reader drops those.)
        let value: String = value.chars().map(|c| if c.is_control() || c == '=' { ' ' } else { c }).collect();
        all.insert((*key).to_owned(), if value.trim().is_empty() { "-".to_owned() } else { value.trim().to_owned() });
    }
    all.iter().map(|(key, value)| format!("{key} = {value}\n")).collect()
}

fn note_state(s: &State, new: &[(&str, String)]) {
    let file = state_file(s);
    let text = state_with(&super::read_text(&file).unwrap_or_default(), new);
    if let Err(e) = super::save(&file, &text) {
        tracing::warn!("settings       menu: tune my PC: {}: {e}", file.display());
    }
}

/// What the last run came to, with the day and the time.
fn note_result(s: &State, result: &str, more: &[(&str, String)]) {
    let mut new = vec![("when", crate::player::save_share::stamp()), ("result", result.to_owned())];
    new.extend(more.iter().cloned());
    note_state(s, &new);
}

/// What the launcher asks for.
#[derive(Clone, Debug, PartialEq)]
struct Asking {
    fps: u32,
    hand: bool,
    stamp: String,
}

fn asking(text: &str) -> Option<Asking> {
    let mut words = text.split_whitespace();
    let fps = words.next()?.parse::<u32>().ok().filter(|fps| (20..=500).contains(fps))?;
    let hand = match words.next() {
        None | Some("0") => false,
        Some("1") => true,
        Some(_) => return None,
    };
    let stamp = words.next().unwrap_or_default();
    let plain = stamp.len() <= 40 && stamp.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    (plain && words.next().is_none()).then(|| Asking { fps, hand, stamp: stamp.to_owned() })
}

/// What this start does about the launcher's asking.
#[derive(Clone, Debug, PartialEq)]
enum AtStart {
    /// Nobody asks, or what is asked cannot be read, or this asking was taken up before.
    Nothing,
    /// Nobody knows the player's folder yet: at the next look.
    Later,
    /// There is no save to measure in: the game is played as it is.
    NoSave(Asking),
    Begin(Asking),
}

/// `asked`: the variable; `taken`: the stamp taken up last; `save`: whether there is a save, if anybody knows; `waited`: since this start first looked.
fn at_start_of(asked: Option<&str>, taken: Option<&str>, save: Option<bool>, waited: Duration) -> AtStart {
    /// So long the player's folder may be unknown. (It is known before the menu first looks at its keys; this is for a start that is not as others.)
    const PATIENCE: Duration = Duration::from_secs(60);
    let Some(asking) = asked.and_then(asking) else { return AtStart::Nothing };
    match save {
        _ if !asking.stamp.is_empty() && taken == Some(asking.stamp.as_str()) => AtStart::Nothing,
        None if waited < PATIENCE => AtStart::Later,
        Some(true) => AtStart::Begin(asking),
        None | Some(false) => AtStart::NoSave(asking),
    }
}

/// At every look of the menu at its keys, in the player's game, until it says that it is done with the launcher's asking.
pub(super) fn at_start(s: &mut State) {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    static DONE: AtomicBool = AtomicBool::new(false);
    static SINCE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    if DONE.load(Relaxed) {
        return;
    }
    let asked = std::env::var(AT_START).ok().filter(|asked| !asked.trim().is_empty());
    let taken = asked.as_ref().and_then(|_| super::pairs(&super::read_text(&state_file(s)).unwrap_or_default()).remove("asked"));
    let waited = SINCE.get_or_init(std::time::Instant::now).elapsed();
    let then = at_start_of(asked.as_deref(), taken.as_deref(), asked.as_ref().and_then(|_| bench::has_save()), waited);
    if then == AtStart::Later {
        return;
    }
    DONE.store(true, Relaxed);
    match then {
        AtStart::Nothing | AtStart::Later => {
            if let Some(asked) = asked {
                tracing::info!("settings       menu: tune my PC: {AT_START}={asked}: nothing to do (taken up before, or not `<fps> <0|1> [<stamp>]`)");
            }
        }
        AtStart::NoSave(asking) => {
            note_result(s, "no-save", &[("asked", asking.stamp), ("goal", asking.fps.to_string())]);
            say(s, tr("tune.no_save").to_owned());
        }
        AtStart::Begin(asking) => {
            // (Before anything else: whatever comes of it, this asking is not taken up twice.)
            note_state(s, &[("asked", asking.stamp.clone())]);
            tracing::info!("settings       menu: tune my PC: the launcher asks for {} fps ({AT_START})", asking.fps);
            if let Err(why) = begin_without(s, asking.fps, asking.hand, vec![AT_START.to_owned()]) {
                note_result(s, "failed", &[("goal", asking.fps.to_string())]);
                say(s, why);
            }
        }
    }
}

/// What a start of the player's game does about a job that waits.
#[derive(Clone, Debug, PartialEq)]
enum Then {
    /// Nobody asked for anything.
    Nothing,
    /// The run did not come to its end: nothing was changed and nothing is. Why, where the run said so.
    Unchanged(Option<bench::Cut>),
    /// It was cut off while the settings were put on: they are put back.
    PutBack,
    Apply(Found),
}

/// `job`: the text of [`job_file`]; `results`: what the run left in its copy.
fn then(job: Option<&str>, results: Option<&str>) -> Then {
    match job.map(str::trim) {
        None => Then::Nothing,
        Some(APPLIES) => Then::PutBack,
        Some(_) => match (results.and_then(bench::cut), results.and_then(Found::parse)) {
            (None, Some(found)) => Then::Apply(found),
            (cut, _) => Then::Unchanged(cut),
        },
    }
}

/// In the player's game, once: takes a result that waits. Whatever came of the run has a card, which opens once the world is there and stays under "Last
/// result". (A notice at the title is gone after six seconds, and it was all there was of a run that did not finish.)
pub(super) fn take(s: &mut State) {
    take_with(s, bench::results());
}

/// `results`: what the run left in its copy.
fn take_with(s: &mut State, results: Option<String>) {
    let text = super::read_text(&job_file(s)).ok();
    let done = |s: &State| {
        if let Err(e) = std::fs::remove_file(job_file(s)) {
            tracing::warn!("settings       menu: {}: {e}", job_file(s).display());
        }
    };
    match then(text.as_deref(), results.as_deref()) {
        Then::Nothing => {}
        Then::Unchanged(cut) => {
            done(s);
            note_result(s, "cut", &[]);
            let why = cut.as_ref().map(bench_run::told);
            let why = why.map_or_else(|| tr("tune.cut").to_owned(), |why| format!("{why} {}", tr("tune.cut")));
            say(s, why.clone());
            // (Who ended it themselves knows; the card of the run before stays.)
            if cut != Some(bench::Cut::Cancelled) {
                opens_later(s, card_without_run(&why, &when()), Kind::Plain);
            }
        }
        Then::PutBack => {
            // (The file goes once they are back: a start that is cut off here too does it again.)
            put_back(s);
            done(s);
            note_result(s, "cut", &[]);
            say(s, tr("tune.cut").to_owned());
            opens_later(s, card_without_run(tr("tune.cut"), &when()), Kind::Plain);
        }
        Then::Apply(found) => {
            let planned = plan(s, &found.sets);
            // (A set that does not reach the goal is the player's to take or to leave: nothing is put on before they say so.)
            let kind = match (planned.is_empty(), found.reached) {
                (true, _) => Kind::Plain,
                (false, true) => Kind::Restore,
                (false, false) => Kind::Offer,
            };
            if kind == Kind::Offer {
                if let Err(e) = super::save(&offer_file(s), results.as_deref().unwrap_or_default()) {
                    tracing::warn!("settings       menu: tune my PC: the nearest settings could not be kept: {e}");
                }
            }
            // (Before anything is put on: it says what the player has.)
            let steps = steps_of(s, &found);
            if kind != Kind::Offer
                && let Err(why) = put_on(s, &planned)
            {
                done(s);
                note_result(s, "failed", &[]);
                let why = fmt("tune.not_saved", &[&why]);
                say(s, why.clone());
                return opens_later(s, card_without_run(&why, &when()), Kind::Plain);
            }
            done(s);
            note_result(s, result_word(&found, kind), &numbers_for_state(&found, planned.len()));
            let changes = changes_of(s, &planned);
            let rows = card(&found, &changes, &Around { steps, ..around(s, &found) }, kind);
            tracing::info!("settings       menu: tune my PC: {}", told(&found, kind, changes.len()));
            say(s, format!("{} {}", brief(&found, kind, changes.len()), tr("tune.card_comes")));
            opens_later(s, rows, kind);
        }
    }
}

/// The card is kept at once, for "Last result", and shown once the world is there.
fn opens_later(s: &mut State, rows: String, kind: Kind) {
    studio::keep_results(s, &rows);
    *CARD.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((rows, kind));
    CARD_WAITS.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// The card where there is nothing measured to show: what happened, and that no setting is another one.
fn card_without_run(why: &str, when: &str) -> String {
    format!("{}\n{}\t{}\n{}\t{}\n{}\t{when}\n", first_line(Kind::Plain), tr("tune.result.label"), one_line(why), tr("tune.changed.label"), tr("tune.changed.none"), tr("tune.when"))
}

/// (A row of the card is one line, and its name ends at a tab.)
fn one_line(text: &str) -> String {
    text.split(['\n', '\r', '\t']).filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ")
}

/// The day and the time, to the minute.
fn when() -> String {
    let stamp = crate::player::save_share::stamp();
    let (day, time) = stamp.split_once(' ').unwrap_or((stamp.as_str(), ""));
    format!("{day} {}", time.split('-').take(2).collect::<Vec<_>>().join(":"))
}

/// The word of [`state_file`] for what a run came to.
fn result_word(found: &Found, kind: Kind) -> &'static str {
    match kind {
        Kind::Restore => "reached",
        Kind::Offer => "offered",
        Kind::Plain if found.reached => "already",
        Kind::Plain if is_held(found) => "held",
        Kind::Plain if found.limit == Some(Limit::Processor) => "processor",
        Kind::Plain => "nothing",
    }
}

/// Something lets no more frames through, and nothing was lowered for it: neither the card nor the processor is to be named.
fn is_held(found: &Found) -> bool {
    matches!(found.known.why, Some(Cause::Rate(_))) && found.sets.is_empty() && !found.reached
}

/// What was left as it is, for the card: what the player chose, with the name of the tick that lets it change, and what a variable holds, with the name
/// of the row that does so (`sixty`: "60 fps", where that is on).
fn left(kept: &str, held: &str, sixty: Option<&str>) -> String {
    let kept = (!kept.is_empty()).then(|| format!("{kept} (\u{2192} {})", tr("tune.hand.label")));
    let held = (!held.is_empty()).then(|| sixty.map_or(held.to_owned(), |by| format!("{held} ({by})")));
    kept.into_iter().chain(held).collect::<Vec<_>>().join("; ")
}

/// Its numbers there: the goal, the frames a second and the 1% low before and after, how many settings change, and whether they are rough.
fn numbers_for_state(found: &Found, changed: usize) -> Vec<(&'static str, String)> {
    let of = |n: &Numbers| format!("{:.0} {:.0}", n.fps, n.low);
    vec![("goal", found.goal.to_string()), ("before", of(&found.before)), ("after", of(&found.after)), ("changed", changed.to_string()), ("rough", u8::from(found.unsteady).to_string())]
}

/// What the card is: whether its first row puts the old settings back, puts the nearest ones on, or there is neither.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Kind {
    Plain,
    Restore,
    Offer,
}

/// One setting that gets another value, for the card: its key, its name, what it was and what it is then, as the menu says them.
#[derive(Clone, Debug, PartialEq)]
struct Changed {
    key: String,
    label: String,
    was: String,
    is: String,
}

/// What the card says besides the run and its settings.
#[derive(Clone, Debug, Default)]
struct Around {
    /// What was left as it is ([`left`]), and what of it the tick "Also change what I chose myself" would let the search lower to some use.
    kept: String,
    hand: String,
    /// The next higher goal there is on this screen.
    higher: Option<u32>,
    when: String,
    pc: String,
    /// What each change brought ([`steps_of`]): rows of their own behind all others.
    steps: Vec<(String, String)>,
}

fn around(s: &State, found: &Found) -> Around {
    let sixty = super::base::begin::sixty_runs().then(|| tr("look.start.fps60.label"));
    let (pc, hz) = pc(s);
    Around {
        kept: left(&labels(found.kept.iter().map(String::as_str)), &labels(found.held.iter().map(String::as_str)), sixty),
        hand: labels(found.kept.iter().map(String::as_str).filter(|key| bench::tune::relieves(key, found.limit, &found.known))),
        higher: goals(hz).into_iter().map(|(_, fps)| fps).filter(|&fps| fps > found.goal).min(),
        when: when(),
        pc,
        steps: Vec::new(),
    }
}

/// The list of what each change brought, for a player who puts together a preset of their own: a row for each one that was measured, with its settings from
/// and to, and the frames a second and the 1% low before it and with it. Asked before the run's settings are put on: what the player has is in it.
fn steps_of(s: &State, found: &Found) -> Vec<(String, String)> {
    let named = |[key, from, to]: &[String; 3]| {
        let Some(opt) = s.opts.iter().find(|o| o.def.key == *key) else { return (key.clone(), format!("{from} \u{2192} {to}")) };
        let value = |text: &str| match super::parse(opt.def, text).flatten() {
            _ if text == bench::tune::OWN => opt.display_text(opt.wanted),
            Some(i) => super::display_choice(opt.def.target, opt.def.choices[i].text),
            None => text.to_owned(),
        };
        (menu::setting_label(opt.def).to_owned(), format!("{} \u{2192} {}", value(from), value(to)))
    };
    let row = |went: &bench::tune::Went| {
        let (label, way) = step_names(&went.what.iter().map(named).collect::<Vec<_>>());
        (label, format!("{way} \u{2022} {}", step_value(found, went)))
    };
    found.went.iter().map(row).collect()
}

/// The settings that were changed together, and the way they went. That stands in the row's value: a name is cut where the menu is a column, a value is
/// broken into lines. Those that went the same way have it said once: the people and the cars.
fn step_names(what: &[(String, String)]) -> (String, String) {
    let mut ways: Vec<(&str, Vec<&str>)> = Vec::new();
    for (label, way) in what {
        match ways.iter_mut().find(|(of, _)| *of == way.as_str()) {
            Some((_, labels)) => labels.push(label.as_str()),
            None => ways.push((way.as_str(), vec![label.as_str()])),
        }
    }
    let names = what.iter().map(|(label, _)| label.as_str()).collect::<Vec<_>>().join(" + ");
    let way = match &ways[..] {
        [(way, _)] => (*way).to_owned(),
        ways => ways.iter().map(|(way, labels)| format!("{}: {way}", labels.join(" + "))).collect::<Vec<_>>().join("; "),
    };
    (names, way)
}

/// What it brought. A difference that two measures of the same settings may have is no gain and no loss, and that is said before the numbers.
fn step_value(found: &Found, went: &bench::tune::Went) -> String {
    let ([fps, low], [fps_to, low_to]) = (went.from, went.to);
    let (rate, slow) = (found.changes(fps, fps_to), found.low_changes(low, low_to));
    let kept = tr(if went.took { "tune.step.kept" } else { "tune.step.back" });
    let pair = |key: &'static str, from: f32, to: f32| fmt(key, &[&format!("{from:.0}"), &format!("{to:.0}")]);
    let (rates, lows) = (pair("tune.step.fps", fps, fps_to), pair("tune.step.low", low, low_to));
    let small = tr("tune.step.same");
    let with = |text: String, change: Change, from: f32, to: f32| match change {
        Change::Same => format!("{text} ({small})"),
        _ => format!("{text} ({:+.0}%)", 100.0 * (to / from - 1.0)),
    };
    let parts = match (rate, slow) {
        (Change::Same, Change::Same) => [small.to_owned(), rates, lows, kept.to_owned()].to_vec(),
        _ => vec![with(rates, rate, fps, fps_to), with(lows, slow, low, low_to), kept.to_owned()],
    };
    parts.join(" \u{2022} ")
}

/// One setting that gets another value: which it is, its new choice, the word that makes it what it was, and for the card its name, what it was and
/// what it is then, as the menu says them.
struct Planned {
    o: usize,
    to: usize,
    back: &'static str,
    label: String,
    was: String,
    is: String,
}

/// What of a run's settings would be another value than the player has now. Changes nothing.
fn plan(s: &State, sets: &[(String, String)]) -> Vec<Planned> {
    let mut planned = Vec::new();
    for (key, value) in sets {
        let Some(o) = s.opts.iter().position(|o| o.def.key == key && o.ready) else { continue };
        let def = s.opts[o].def;
        let Some(to) = super::parse(def, value).flatten() else { continue };
        if s.opts[o].wanted == Some(to) {
            continue;
        }
        let back = s.opts[o].wanted.map_or("default", |i| def.choices[i].text);
        let (was, is) = (s.opts[o].display_text(s.opts[o].wanted), super::display_choice(def.target, def.choices[to].text));
        planned.push(Planned { o, to, back, label: menu::setting_label(def).to_owned(), was, is });
    }
    planned
}

fn changes_of(s: &State, planned: &[Planned]) -> Vec<Changed> {
    planned.iter().map(|p| Changed { key: s.opts[p.o].def.key.to_owned(), label: p.label.clone(), was: p.was.clone(), is: p.is.clone() }).collect()
}

/// Puts them on, for good. What they were is written down before the first of them changes, and [`job_file`] says that it is under way: whoever calls
/// takes that file away once this has come back. An error: they are what they were. (On a full disk a choice counts until the game ends and is in no
/// file: a card that says "on" would be untrue from the next start on.)
fn put_on(s: &mut State, planned: &[Planned]) -> Result<(), String> {
    if planned.is_empty() {
        return Ok(());
    }
    let before: String = planned.iter().map(|p| format!("{} = {}\n", s.opts[p.o].def.key, p.back)).collect();
    super::save(&before_file(s), &before).map_err(|e| e.to_string())?;
    super::save(&job_file(s), APPLIES).map_err(|e| e.to_string())?;
    for p in planned {
        if let Err(why) = super::chosen(s, p.o, Some(p.to), true) {
            put_back(s);
            return Err(why);
        }
        let def = s.opts[p.o].def;
        tracing::info!("settings       menu: tune my PC: {} = {}", def.key, def.choices[p.to].text);
    }
    Ok(())
}

/// The card's button where the goal was not reached: the nearest settings go on now, and the card says so and gets the button that puts the old ones back.
pub(super) fn take_offer(s: &mut State) {
    let file = offer_file(s);
    let Some(found) = super::read_text(&file).ok().and_then(|text| Found::parse(&text)) else {
        s.menu.note = Some(tr("tune.cut").to_owned());
        return;
    };
    let planned = plan(s, &found.sets);
    let changes = changes_of(s, &planned);
    let steps = steps_of(s, &found);
    let went = put_on(s, &planned);
    let _ = std::fs::remove_file(job_file(s));
    if let Err(why) = went {
        s.menu.note = Some(fmt("tune.not_saved", &[&why]));
        return;
    }
    let _ = std::fs::remove_file(file);
    let kind = if planned.is_empty() { Kind::Plain } else { Kind::Restore };
    let rows = card(&found, &changes, &Around { steps, ..around(s, &found) }, kind);
    studio::show_results(s, &rows);
    studio::results_cursor(s, kind);
    note_state(s, &[("result", "nearest".to_owned())]);
    s.menu.note = Some(brief(&found, kind, changes.len()));
}

/// The card's first line, which says what its first row does.
fn first_line(kind: Kind) -> &'static str {
    match kind {
        Kind::Plain => "#tune",
        Kind::Restore => "#tune restore",
        Kind::Offer => "#tune offer",
    }
}

/// The lines of [`before_file`]: the setting and the word that makes it what it was.
fn before_lines(text: &str) -> Vec<(&str, &str)> {
    text.lines().filter_map(|line| line.split_once(" = ")).map(|(key, word)| (key.trim(), word.trim())).filter(|(key, word)| !key.is_empty() && !word.is_empty()).collect()
}

/// Makes the settings what they were before the last run changed them. Whether there was something to put back.
fn put_back(s: &mut State) -> bool {
    let file = before_file(s);
    let Ok(text) = super::read_text(&file) else { return false };
    for (key, word) in before_lines(&text) {
        let Some(o) = s.opts.iter().position(|o| o.def.key == key && o.ready) else { continue };
        if let Some(to) = super::parse(s.opts[o].def, word) {
            super::choose(s, o, to, true);
            tracing::info!("settings       menu: tune my PC: {key} = {word} again");
        }
    }
    if let Err(e) = std::fs::remove_file(&file) {
        tracing::warn!("settings       menu: {}: {e}", file.display());
    }
    true
}

/// What the way back would change now: each setting's name, what it is and what it was before a run changed it. Nothing: there is no way back, or the
/// player has gone it by hand.
fn undoes(s: &State) -> Vec<[String; 3]> {
    let text = super::read_text(&before_file(s)).unwrap_or_default();
    let of = |(key, word): (&str, &str)| {
        let opt = s.opts.iter().find(|o| o.def.key == key && o.ready)?;
        let to = super::parse(opt.def, word).filter(|to| *to != opt.wanted)?;
        Some([menu::setting_label(opt.def).to_owned(), opt.display_text(opt.wanted), opt.display_text(to)])
    };
    before_lines(&text).into_iter().filter_map(of).collect()
}

/// The same in words; empty where there is nothing to put back.
pub(super) fn way_back(s: &State) -> String {
    undoes(s).iter().map(|[label, now, was]| format!("{label}: {now} \u{2192} {was}")).collect::<Vec<_>>().join("; ")
}

/// The button of the card and of the page: the old settings are back, and the card says that and no longer that the others are on.
pub(super) fn restore(s: &mut State) {
    let undone = undoes(s);
    let back = put_back(s);
    let (was, kind) = studio::last_tune(s);
    // (A later run that changed nothing measured something else: its numbers do not go with these settings.)
    let measured: &[(String, String)] = if kind == Some(Kind::Restore) { &was } else { &[] };
    let text = tr(if measured.is_empty() { "tune.restored" } else { "tune.result.back" });
    studio::show_results(s, &card_after_undo(text, &undone, measured));
    studio::results_cursor(s, Kind::Plain);
    if back {
        note_state(s, &[("result", "back".to_owned())]);
    }
    s.menu.note = Some(tr(if back { "tune.restored" } else { "tune.changed.none" }).to_owned());
}

/// `was`: the rows of the card whose settings went back: what was measured stays on it.
fn card_after_undo(text: &str, undone: &[[String; 3]], was: &[(String, String)]) -> String {
    let mut rows = vec![first_line(Kind::Plain).to_owned(), format!("{}\t{text}", tr("tune.result.label"))];
    rows.extend(undone.iter().map(|[label, now, then]| format!("{}\t{now} \u{2192} {then}", fmt("tune.change.back", &[label]))));
    let stays = ["tune.before", "tune.after", "bench.results.goal", "tune.how.label", "tune.when", "tune.pc"].map(tr);
    // (The list of what each change brought is the last of it, and stays whole.)
    let list = was.iter().position(|(label, _)| label == tr("tune.steps.label")).unwrap_or(was.len());
    let (was, list) = was.split_at(list);
    rows.extend(was.iter().filter(|(label, _)| stays.contains(&label.as_str())).chain(list).map(|(label, value)| format!("{label}\t{value}")));
    rows.join("\n") + "\n"
}

fn say(s: &mut State, note: String) {
    tracing::info!("settings       menu: tune my PC: {note}");
    crate::panels::notice(tr("look.tune.label"), note.clone());
    s.menu.note = Some(note);
}

/// What came of it in full, and where the frame rate moved by itself while it was measured, that the numbers are rough. `changed`: how many settings are
/// other ones, or would be (`kind` is [`Kind::Offer`]: they are not on, and wait for the player's word).
fn told(found: &Found, kind: Kind, changed: usize) -> String {
    let mut parts = verdict(found, kind, changed);
    if found.unsteady {
        parts.push(tr("tune.unsteady").to_owned());
    }
    parts.join(" ")
}

/// The same in a line or two, for a notice: whether anything was changed, and what it gave.
fn brief(found: &Found, kind: Kind, changed: usize) -> String {
    let most = if changed > 0 && kind != Kind::Offer { 2 } else { 1 };
    verdict(found, kind, changed).into_iter().take(most).collect::<Vec<_>>().join(" ")
}

/// What came of it, sentence by sentence. What matters most is first: a row of the page has room for some fifty letters.
fn verdict(found: &Found, kind: Kind, changed: usize) -> Vec<String> {
    let (before, after) = (format!("{:.0}", found.before.fps), format!("{:.0}", found.after.fps));
    let error = format!("{:.1}", found.error());
    let change = found.changes(found.before.fps, found.after.fps);
    let changes = match change {
        Change::Faster => fmt("tune.result.faster", &[&before, &after, &format!("{:.0}", 100.0 * (found.after.fps / found.before.fps - 1.0))]),
        Change::Same => fmt("tune.result.same", &[&before, &after, &error]),
        Change::Slower => fmt("tune.result.slower", &[&before, &after]),
    };
    // (A frame rate at the goal and "not reached" beside it reads like a mistake.)
    let asked = bench::tune::low_of(found.goal);
    let low = found.low_misses().then(|| fmt("tune.result.low", &[&format!("{:.0}", found.after.low), &asked]));
    let processor = found.limit == Some(Limit::Processor);
    let mut parts = Vec::new();
    match (kind, changed) {
        (Kind::Offer, _) => {
            parts.extend([tr("tune.result.offer").to_owned(), format!("{}: {changes}", tr("tune.nearest"))]);
            parts.extend(low);
            parts.push(tr("tune.result.first_row").to_owned());
        }
        (_, 0) => {
            parts.push(match () {
                _ if is_held(found) => fmt("tune.result.rate", &[&after]),
                _ if found.reached => fmt("tune.result.already", &[&after]),
                _ if processor => fmt("tune.result.processor", &[&after]),
                _ if found.tried == 0 => fmt("tune.result.untried", &[&after]),
                _ => fmt("tune.result.nothing", &[&after, &error]),
            });
            parts.extend(low);
        }
        _ => {
            let goal = tr(if found.reached { "tune.result.reached" } else { "tune.result.missed" }).to_owned();
            // (Where there is no gain, that is said before the goal is: "Goal reached" alone would be taken for one.)
            parts.extend(if change == Change::Faster { [goal, changes] } else { [changes, goal] });
            parts.extend(low);
            parts.push(fmt("tune.result.on", &[&changed]));
        }
    }
    parts
}

/// What a setting's steps brought, where that was measured and is more than the error: nothing else is called a gain. (Two that went together have one
/// number for both, and it says so. Nothing where the check found no gain of all of them.)
fn brought(found: &Found, key: &str) -> Option<String> {
    let steps: Vec<_> = found.won.iter().filter(|(keys, ..)| keys.iter().any(|of| of == key)).collect();
    let (keys, from, _) = steps.first()?;
    let alike = steps.iter().all(|(of, ..)| of == keys);
    let more: f32 = steps.iter().map(|(_, from, to)| to - from).sum();
    let (faster, all) = (found.changes(*from, from + more) == Change::Faster, found.changes(found.before.fps, found.after.fps) == Change::Faster);
    if alike && faster && all && more >= 0.5 {
        return Some(fmt(if keys.len() > 1 { "tune.change.together" } else { "tune.change.fps" }, &[&format!("{more:.0}")]));
    }
    // (Textures that won no frames by the search's own measure were taken for the card's memory: `knows::frees`.)
    let for_memory = steps.iter().all(|(_, from, to)| *to <= from * (1.0 + found.noise / 100.0));
    (for_memory && key == "texture_detail").then(|| tr("tune.change.memory").to_owned())
}

/// The one thing that would help next, if there is one and the result does not say it already.
fn next_step(found: &Found, around: &Around, changed: usize) -> Option<String> {
    if !found.reached {
        let held = matches!(found.known.why, Some(Cause::Rate(_)));
        return (!held && !around.hand.is_empty()).then(|| fmt("tune.next.hand", &[&tr("tune.hand.label"), &around.hand]));
    }
    around.higher.filter(|_| changed == 0).map(|fps| fmt("tune.next.higher", &[&fps]))
}

/// The card's first rows as one text, for the box under the list and for "Last result": what came of it, each setting that was changed, and what would
/// help next.
pub(super) fn whole(rows: &[(String, String)]) -> String {
    // (On a card of 4.3.0 the goal stood before it.)
    let at = rows.iter().position(|(label, _)| label == tr("tune.result.label")).unwrap_or(0);
    let Some(((_, result), rest)) = rows.get(at..).and_then(|rows| rows.split_first()) else { return String::new() };
    let [before, now, next, when] = ["tune.before", "tune.now", "tune.next.label", "tune.when"].map(tr);
    let changes: Vec<String> = rest.iter().take_while(|(label, _)| ![before, now, next, when].contains(&label.as_str())).map(|(label, value)| format!("{label}: {value}")).collect();
    let after = [next, when].into_iter().filter_map(|of| rest.iter().find(|(label, _)| label == of)).map(|(label, value)| format!("{label}: {value}"));
    std::iter::once(result.clone()).chain((!changes.is_empty()).then(|| changes.join("; "))).chain(after).collect::<Vec<_>>().join("\n")
}

fn numbers(n: &Numbers) -> String {
    let (fps, low) = (format!("{:.0}", n.fps), format!("{:.0}", n.low));
    let gb = |mib: u64| format!("{:.1}", mib as f64 / 1024.0);
    if n.used == 0 || n.room == 0 { fmt("tune.numbers_plain", &[&fps, &low]) } else { fmt("tune.numbers", &[&fps, &low, &gb(n.used), &gb(n.room)]) }
}

/// The card's rows (`label<TAB>value` lines after a first line that says what the card's first row does, [`first_line`]), as the results page shows them
/// and the picture has them. Nothing of the player's is in them but the settings' names and values: no name, no folder.
///
/// What came of it is first, then each setting that is another one: nobody has to look for what was changed between the numbers.
fn card(found: &Found, changes: &[Changed], around: &Around, kind: Kind) -> String {
    let mut rows = vec![first_line(kind).to_owned()];
    let mut row = |label: &str, value: String| rows.push(format!("{label}\t{value}"));
    row(tr("tune.result.label"), told(found, kind, changes.len()));
    for Changed { key, label, was, is } in changes {
        let brought = brought(found, key).map_or(String::new(), |brought| format!(" \u{2022} {brought}"));
        row(&fmt(if kind == Kind::Offer { "tune.change.would" } else { "tune.change.did" }, &[label]), format!("{was} \u{2192} {is}{brought}"));
    }
    if changes.is_empty() {
        row(tr("tune.changed.label"), tr("tune.changed.none").to_owned());
        row(tr("tune.now"), numbers(&found.after));
    } else {
        row(tr("tune.before"), numbers(&found.before));
        row(tr(if kind == Kind::Offer { "tune.nearest" } else { "tune.after" }), numbers(&found.after));
    }
    if let Some(next) = next_step(found, around, changes.len()) {
        row(tr("tune.next.label"), next);
    }
    row(tr("bench.results.goal"), fmt("tune.goal_value", &[&found.goal, &bench::tune::low_of(found.goal)]));
    match (found.known.why, found.limit) {
        (Some(Cause::Rate(0)), _) => row(tr("tune.limit.label"), tr("tune.limit.rate").to_owned()),
        (Some(Cause::Rate(most)), _) => row(tr("tune.limit.label"), format!("{} ({most} fps)", tr("tune.limit.rate"))),
        (Some(Cause::Both), _) => row(tr("tune.limit.label"), tr("tune.limit.both").to_owned()),
        (_, Some(limit)) => row(tr("tune.limit.label"), tr(if limit == Limit::Card { "tune.limit.card" } else { "tune.limit.processor" }).to_owned()),
        (_, None) => {}
    }
    if !around.kept.is_empty() {
        row(tr("tune.kept"), around.kept.clone());
    }
    for (label, value) in known_rows(found) {
        row(&label, value);
    }
    row(tr("tune.how.label"), tr("tune.how.value").to_owned());
    for (label, value) in [("tune.when", &around.when), ("tune.pc", &around.pc)] {
        if !value.is_empty() {
            row(tr(label), value.clone());
        }
    }
    if !around.steps.is_empty() {
        row(tr("tune.steps.label"), tr("tune.steps.about").to_owned());
        around.steps.iter().for_each(|(label, value)| row(label, value.clone()));
    }
    rows.join("\n") + "\n"
}

/// The card's rows for what a run knew besides its frames (`scene/bench/tune/knows.rs`): none of a run without those parts.
fn known_rows(found: &Found) -> Vec<(String, String)> {
    let known = &found.known;
    let gb = |mib: u64| format!("{:.1}", mib as f64 / 1024.0);
    let mut rows = Vec::new();
    // (Memory that will do is no row: the run saw one place at noon, and the numbers above say what the game had there.)
    if let Some(mib) = known.short.filter(|&mib| mib > 0) {
        rows.push((tr("tune.memory.label").to_owned(), fmt("tune.memory.short", &[&gb(mib)])));
    }
    // (Generated pictures are the player's to turn on: two to each real frame, and nothing of it was put on.)
    if known.offers.iter().any(|(key, _)| key == "frame_generation") {
        let (shown, real) = (format!("{:.0}", 2.0 * found.after.fps), format!("{:.0}", found.after.fps));
        rows.push((labels(std::iter::once("frame_generation")), fmt("tune.generated", &[&shown, &real])));
    }
    if known.advises.iter().any(|row| row == "eight_gb") {
        rows.push((tr("look.start.eight_gb.label").to_owned(), tr("tune.eight_gb").to_owned()));
    }
    if let Some(mib) = known.other {
        rows.push((tr("tune.note").to_owned(), fmt("tune.other", &[&gb(mib)])));
    }
    if known.battery {
        rows.push((tr("tune.note").to_owned(), tr("tune.battery").to_owned()));
    }
    rows
}

/// The card as Windows names it and the size of the game's picture: what a card that is shown to others is for. (Not the screen's size: the bench's
/// screen has 3440x1440, and the game drew 2560x1440.)
///
/// And the screen's rate (0: not known).
fn pc(s: &State) -> (String, u32) {
    #[cfg(windows)]
    let hw = super::base::rig::detect_in_game();
    #[cfg(not(windows))]
    let hw = super::base::rig::Hardware::default();
    let (w, h) = super::look::output_size(s);
    (hw.gpu.as_ref().map_or(String::new(), |gpu| format!("{} \u{2022} {w}x{h}", gpu.name)), hw.monitor.map_or(0, |m| m.refresh_hz))
}

// ---- The card as a picture ---------------------------------------------------------------------------------------------------------------

/// The card as text, to be sent to somebody or read again.
fn as_text(title: &str, rows: &[(String, String)]) -> String {
    let rows: String = rows.iter().map(|(label, value)| format!("{label}: {value}\r\n")).collect();
    format!("{title}, Xiaohu Native {}\r\n\r\n{rows}", crate::panels::brand::version())
}

/// The card's rows for a file that goes to others. An ordinary card has nothing of the player's; that of a run that stopped has the error's own words, and
/// those may name a folder, with the player's Windows name in it.
fn for_others(rows: &[(String, String)]) -> Vec<(String, String)> {
    rows.iter().map(|(label, value)| (label.clone(), without_folders(value))).collect()
}

/// The text with "..." in the place of every folder and file with its drive. A name may have spaces, commas and strokes in it, so such a place goes on to a
/// mark that Windows lets into no name, which a colon with a space behind it is too, as errors are put together; else to the end. Rather too much goes.
fn without_folders(text: &str) -> String {
    let begins = |at: usize| {
        let rest = &text.as_bytes()[at..];
        let alone = at == 0 || !text.as_bytes()[at - 1].is_ascii_alphanumeric();
        rest.starts_with(br"\\") || (alone && rest.len() > 2 && rest[0].is_ascii_alphabetic() && rest[1] == b':' && matches!(rest[2], b'\\' | b'/'))
    };
    let (mut out, mut at) = (String::new(), 0);
    while let Some(letter) = text[at..].chars().next() {
        if !begins(at) {
            out.push(letter);
            at += letter.len_utf8();
            continue;
        }
        out += "...";
        // (Behind the drive, or the two strokes: that colon is the place's own. "\\?\C:\" has one more.)
        let behind = at + 2;
        let ends = |(n, c): (usize, char)| {
            let here = &text[behind + n..];
            (matches!(c, '"' | '<' | '>' | '|' | '*') || here.starts_with(": ")).then_some(behind + n)
        };
        at = text[behind..].char_indices().find_map(ends).unwrap_or(text.len());
    }
    out
}

/// The card's button: the card as a PNG file beside the settings, and the same as a text file of the same name.
pub(super) fn save_picture(s: &mut State) {
    let rows = for_others(studio::results(s).0);
    let stamp: String = crate::player::save_share::stamp().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let file = s.path.with_file_name(format!("tune-my-pc-{stamp}.png"));
    let text = std::fs::write(file.with_extension("txt"), as_text(tr("look.tune.label"), &rows)).map_err(|e| e.to_string());
    let saved = picture(tr("look.tune.label"), &rows).ok_or_else(|| "no picture".to_owned()).and_then(|(size, texels)| std::fs::write(&file, crate::render::pictures::png(size, &texels)).map_err(|e| e.to_string()));
    s.menu.note = Some(match saved.and(text) {
        Ok(()) => fmt("tune.saved", &[&format!("{} (+ .txt)", file.display())]),
        Err(why) => fmt("tune.not_saved", &[&why]),
    });
}

/// The words of `text` in lines that are at most `room` pixels wide.
fn wrapped(canvas: &mut super::overlay::dfont::Canvas, text: &str, face: super::overlay::dfont::Face, room: i32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut rest = text.trim();
    while !rest.is_empty() && lines.len() < 6 {
        let fits = canvas.fitted(rest, face, room).len();
        // (At a space where there is one; a text without spaces is cut where it ends.)
        let at = if fits >= rest.len() { rest.len() } else { rest[..fits].rfind(' ').filter(|at| *at > 0).unwrap_or(fits.max(rest.chars().next().map_or(1, char::len_utf8))) };
        lines.push(rest[..at].trim().to_owned());
        rest = rest[at..].trim();
    }
    lines
}

/// The card: its size, and its pixels as red, green and blue. Only what is given is drawn, and a line that names the program.
fn picture(title: &str, rows: &[(String, String)]) -> Option<([u32; 2], Vec<u8>)> {
    use super::overlay::dfont::{Canvas, Face};
    const WIDTH: u32 = 1200;
    const EDGE: i32 = 56;
    const GROUND: (u8, u8, u8) = (17, 19, 24);
    let (head, label, value, small) = (Face::ui(44, true), Face::ui(20, false), Face::ui(26, true), Face::ui(20, false));
    let room = WIDTH as i32 - 2 * EDGE;
    // (Measured on a small one first: how high it is depends on how the values break.)
    let mut measure = Canvas::new(8, 8)?;
    let rows: Vec<(&str, Vec<String>)> = rows.iter().map(|(name, text)| (name.as_str(), wrapped(&mut measure, text, value, room))).collect();
    let lines: i32 = rows.iter().map(|(_, lines)| lines.len().max(1) as i32).sum();
    let height = EDGE + 64 + 16 + rows.len() as i32 * 44 + lines * 34 + 50 + EDGE;
    let mut canvas = Canvas::new(WIDTH, height as u32)?;
    canvas.clear(GROUND);
    canvas.fill_rect(0, 0, WIDTH, 10, (90, 170, 255));
    canvas.text(EDGE, EDGE, title, head, (255, 255, 255), 0);
    let mut y = EDGE + 64 + 16;
    for (name, lines) in &rows {
        canvas.text(EDGE, y, name, label, (120, 180, 250), 0);
        y += 28;
        for line in lines {
            canvas.text(EDGE, y, line, value, (240, 242, 246), 0);
            y += 34;
        }
        y += 16 + if lines.is_empty() { 34 } else { 0 };
    }
    canvas.text(EDGE, height - EDGE - 6, &format!("Xiaohu Native {}", crate::panels::brand::version()), small, (150, 160, 175), 0);
    let texels = canvas.rgba(GROUND, 255).into_iter().flat_map(|[r, g, b, _]| [r, g, b]).collect();
    Some(([WIDTH, height as u32], texels))
}

/// (Part of the menu's own test, which has the settings and the menu there once in a program; the menu is open, and is again behind it.) Runs as the
/// player's game takes them, from the file the run left to the page, and back.
#[cfg(test)]
pub(super) fn runs_are_taken_kept_and_undone(output: [u32; 2], pictures: Option<&std::path::Path>) {
    fn with(act: &mut dyn FnMut(&mut State)) {
        act(super::state().as_mut().unwrap());
    }
    let on = |key: &str| super::state().as_ref().unwrap().opts.iter().find(|o| o.def.key == key).and_then(|o| o.wanted.map(|i| o.def.choices[i].text));
    let takes = |text: Option<&str>| with(&mut |s| {
        super::save(&job_file(s), RUNS).unwrap();
        take_with(s, text.map(str::to_owned));
        assert!(!job_file(s).exists());
        opens(s);
    });
    let rows = || super::state().as_ref().map(|s| studio::results(s).0.to_vec()).unwrap();
    let act = |what| with(&mut |s| super::look::act_on(s, what));
    let paints = |name: &str| {
        with(&mut |s| menu::show(s));
        let pane = super::overlay::painted((output[0], output[1])).expect("the page can be painted");
        if let Some(to) = pictures {
            super::tests::png(&to.join(format!("tune-{name}.png")), output, &pane);
        }
    };
    let head = |reached: &str, before: &str, after: &str| format!("# tune 60\nlimit = card\nnoise = 2.00\nreached = {reached}\nsteady = yes\nbefore = {before} 24.00 30.00 6100 7300\nafter = {after} 19.00 25.00 5300 7300\nspread = 2.10\n");
    // It worked: both settings are on, the card names them, and the button puts them back.
    takes(Some(&format!("{}set upscaler_mode = performance\nset draw_distance = 60%\nlow_spread = 4.00\nstep back 48.00 41.00 48.50 41.50 = crowd_density:own>65%;traffic_density:own>65%\nstep kept 48.00 41.00 52.00 42.00 = draw_distance:own>60%\nstep kept 52.00 42.00 62.00 52.00 = upscaler_mode:own>performance\nwon draw_distance = 48.00 52.00\nwon upscaler_mode = 52.00 62.00\ntried draw_distance = 60%: 52.00 taken\ntried upscaler_mode = performance: 62.00 taken\n", head("yes", "48.00", "62.00"))));
    assert_eq!((on("upscaler_mode"), on("draw_distance")), (Some("performance"), Some("60%")));
    let worked = rows();
    assert!(worked[0].1.contains("48") && worked[0].1.contains("62") && worked[0].1.contains(&fmt("tune.result.on", &[&2])), "{worked:?}");
    assert!(worked[1].1.contains(&fmt("tune.change.fps", &[&"10"])) && worked[2].1.contains(&fmt("tune.change.fps", &[&"4"])), "{worked:?}");
    paints("1-worked");
    // The list stands last, with what the player had: written before the settings were put on.
    let list = worked.iter().position(|row| row.0 == tr("tune.steps.label")).expect("the card has the list");
    let list = &worked[list + 1..];
    assert!(list.len() == 3 && list[1].0 == labels(std::iter::once("draw_distance")) && list[1].1.contains("\u{2192} 60% \u{2022} "), "{list:?}");
    assert!(!list[1].1.starts_with("60%") && list[2].1.contains("(+19%)"), "{list:?}");
    with(&mut |s| {
        let last = studio::results(s).0.len() + 1;
        studio::on_row(s, last);
    });
    paints("1-worked-list");
    // A benchmark's results do not take its place, and a later start reads it from its file, with the way back.
    with(&mut |s| {
        studio::keep_results(s, "#slot 1\nGoal\tStable 30\n");
        let (again, kind) = studio::last_tune(s);
        assert!(again == worked && kind == Some(Kind::Restore) && way_back(s).contains("60%"));
    });
    // Back from the card is the page, with the result and the way back on it: below the goals, the tick and "Last result".
    act(menu::BACK);
    paints("2-page");
    with(&mut |s| studio::on_tune_row(s, 2));
    // It asks first, and another row in between takes the question back.
    let note = || super::state().as_ref().unwrap().menu.note.clone();
    act(menu::CONFIRM);
    assert_eq!((on("upscaler_mode"), note().as_deref()), (Some("performance"), Some(tr("tune.restore_again"))));
    act(menu::UP);
    act(menu::DOWN);
    act(menu::CONFIRM);
    assert_eq!((on("upscaler_mode"), note().as_deref()), (Some("performance"), Some(tr("tune.restore_again"))));
    act(menu::CONFIRM);
    assert_eq!((on("upscaler_mode"), on("draw_distance")), (None, None));
    let back = rows();
    assert!(back[0].1 == tr("tune.result.back") && back.len() > 3 && back.ends_with(list) && super::state().as_ref().is_some_and(|s| way_back(s).is_empty()), "{back:?}");
    paints("3-put-back");
    // Nothing was changed, and why.
    takes(Some(&format!("{}kept draw_distance\ntried upscaler_mode = performance: 50.10 put back\n", head("no", "50.00", "50.00"))));
    assert!(rows()[0].1.starts_with(&fmt("tune.result.nothing", &[&"50", &"4.0"])) && rows().iter().any(|row| row.0 == tr("tune.next.label")));
    paints("4-nothing");
    // The goal is missed: nothing is on until the player says so, and then the card says that it is.
    takes(Some(&format!("{}set upscaler_mode = performance\nwon upscaler_mode = 40.00 48.00\ntried upscaler_mode = performance: 48.00 taken\n", head("no", "40.00", "48.00"))));
    assert_eq!(on("upscaler_mode"), None);
    assert!(rows()[0].1.starts_with(tr("tune.result.offer")) && rows()[1].0 == fmt("tune.change.would", &[&labels(std::iter::once("upscaler_mode"))]));
    paints("5-not-reached");
    with(&mut |s| take_offer(s));
    assert_eq!(on("upscaler_mode"), Some("performance"));
    assert!(rows()[0].1.starts_with(tr("tune.result.missed")) && rows()[0].1.contains(&fmt("tune.result.on", &[&1])));
    // A run that changes nothing leaves the way back of the one before it on the page.
    takes(Some(&head("yes", "62.00", "62.00")));
    assert!(rows()[0].1.starts_with(&fmt("tune.result.already", &[&"62"])));
    // So does one that did not finish, which says so on a card of its own.
    takes(None);
    assert_eq!((rows()[0].1.as_str(), rows()[1].1.as_str()), (tr("tune.cut"), tr("tune.changed.none")));
    with(&mut |s| {
        assert!(!way_back(s).is_empty());
        restore(s);
    });
    assert_eq!(on("upscaler_mode"), None);
    act(menu::BACK);
    act(menu::BACK);
    assert!(!super::state().as_ref().is_some_and(super::look::tools_open) && super::menu_open());
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHOLE: &str = "# tune 60\nlimit = card\nnoise = 2.00\nreached = yes\nbefore = 50.00 24.00 30.00 4096 8192\nafter = 62.50 16.00 16.00 3900 8192\nset upscaler_mode = balanced\nkept draw_distance\ntried upscaler_mode = quality: 55.00 taken\n";

    #[test]
    fn a_run_that_never_came_back_changes_nothing() {
        assert_eq!(then(None, Some(WHOLE)), Then::Nothing, "nobody asked");
        // A crash, a closed window, the power: the copy has no results, or half of them, or an older benchmark's.
        for results in [None, Some(""), Some(&WHOLE[..60]), Some("# Stable 30: reached\n# picked: 30.0 fps\n")] {
            assert_eq!(then(Some(RUNS), results), Then::Unchanged(None), "{results:?}");
        }
        // The player ended it, or it stopped: nothing either, and the reason is known.
        assert_eq!(then(Some("run\n"), Some("# cancelled\n")), Then::Unchanged(Some(bench::Cut::Cancelled)));
        assert_eq!(then(Some(RUNS), Some("# no world\n")), Then::Unchanged(Some(bench::Cut::NoWorld)));
        // Cut off while the settings were put on: they go back, whatever the results say.
        for results in [None, Some(WHOLE), Some("# cancelled\n")] {
            assert_eq!(then(Some(APPLIES), results), Then::PutBack);
        }
        assert!(matches!(then(Some(RUNS), Some(WHOLE)), Then::Apply(found) if found.sets == [("upscaler_mode".to_owned(), "balanced".to_owned())]));
    }

    #[test]
    fn the_launcher_asks_once_and_a_start_without_a_save_plays_on() {
        let none = Duration::ZERO;
        let a = |fps, hand, stamp: &str| Asking { fps, hand, stamp: stamp.to_owned() };
        assert_eq!(["60 0 1dc0ffee", "144 1", " 40 ", "60 1 a-b_C9"].map(asking), [Some(a(60, false, "1dc0ffee")), Some(a(144, true, "")), Some(a(40, false, "")), Some(a(60, true, "a-b_C9"))]);
        for bad in ["", "sixty", "10 0", "60 2", "60 0 a b", "60 0 ..\\x", "60 0 a=b"] {
            assert_eq!(asking(bad), None, "{bad}");
        }
        // Nobody asks: nothing. Asked, and a save is there: it begins. No save, or nobody ever knows of one: the game is played as it is.
        assert_eq!(at_start_of(None, None, Some(true), none), AtStart::Nothing);
        assert_eq!(at_start_of(Some("60 0 s1"), None, Some(true), none), AtStart::Begin(a(60, false, "s1")));
        assert_eq!(at_start_of(Some("60 0 s1"), Some("s0"), Some(false), none), AtStart::NoSave(a(60, false, "s1")));
        assert_eq!(at_start_of(Some("60 0 s1"), None, None, none), AtStart::Later);
        assert_eq!(at_start_of(Some("60 0 s1"), None, None, Duration::from_secs(61)), AtStart::NoSave(a(60, false, "s1")));
        // The same asking is never taken up twice: the game that comes back, and a launcher that leaves the variable where it is.
        assert_eq!(at_start_of(Some("60 0 s1"), Some("s1"), Some(true), none), AtStart::Nothing);
        assert_eq!(at_start_of(Some("60 0 s2"), Some("s1"), Some(true), none), AtStart::Begin(a(60, false, "s2")));
        // (Without a stamp it is asked for at every start that has the variable; the start into the run and those after it are without it.)
        assert_eq!(at_start_of(Some("60 1"), Some(""), Some(true), none), AtStart::Begin(a(60, true, "")));
        assert_eq!(at_start_of(Some("what"), None, Some(true), none), AtStart::Nothing);
    }

    #[test]
    fn the_launcher_reads_what_came_of_it() {
        let found = Found::parse(WHOLE).unwrap();
        assert_eq!([Kind::Restore, Kind::Offer, Kind::Plain].map(|kind| result_word(&found, kind)), ["reached", "offered", "already"]);
        let short = Found { reached: false, ..found.clone() };
        assert_eq!((result_word(&short, Kind::Plain), result_word(&Found { limit: Some(Limit::Processor), ..short.clone() }, Kind::Plain)), ("nothing", "processor"));
        // Lines of key and value; a later word of the same key takes the earlier one's place, and the others stay.
        let first = state_with("", &[("asked", "s1".to_owned())]);
        assert_eq!(first, "asked = s1\n");
        let mut new = vec![("when", "2027-01-01 08-30-00".to_owned()), ("result", "reached".to_owned())];
        new.extend(numbers_for_state(&found, 1));
        let whole = state_with(&first, &new);
        assert_eq!(whole, "after = 62 62\nasked = s1\nbefore = 50 42\nchanged = 1\ngoal = 60\nresult = reached\nrough = 0\nwhen = 2027-01-01 08-30-00\n");
        let back = state_with(&whole, &[("result", "back".to_owned())]);
        assert!(back.contains("result = back\n") && back.contains("asked = s1\n") && !back.contains("reached"));
        // Nothing that would break a line or a pair, and no folder's name.
        assert_eq!(state_with("", &[("result", "a=b\nc".to_owned()), ("asked", String::new())]), "asked = -\nresult = a b c\n");
        assert!(!whole.contains('\\') && !whole.contains('/'));
    }

    #[test]
    fn rays_on_trial_are_named_before_a_run() {
        let _words = crate::panels::WORDS.read();
        assert_eq!(with_warning("About.".into(), false), "About.");
        let warned = with_warning("About.".into(), true);
        assert!(warned.starts_with(tr("look.start.ray_tracing.experimental")) && warned.ends_with(" About."), "{warned}");
        assert!(i18n::lookup("look.start.ray_tracing.experimental").is_some());
    }

    #[test]
    fn what_60_fps_holds_is_not_called_the_players_choice() {
        let _words = crate::panels::WORDS.read();
        let tick = format!("Draw distance (\u{2192} {})", tr("tune.hand.label"));
        assert_eq!((left("", "", Some("60 fps")), left("Draw distance", "", None)), (String::new(), tick.clone()));
        assert_eq!(left("", "Render scale", Some("60 fps")), "Render scale (60 fps)", "the tick does not free it, so it is not named");
        assert_eq!(left("Draw distance", "Render scale", None), format!("{tick}; Render scale"));
    }

    #[test]
    fn what_the_settings_were_is_read_again() {
        assert_eq!(before_lines("upscaler_mode = default\ncrowd_density = 100%\n\n = x\nhalf\n"), [("upscaler_mode", "default"), ("crowd_density", "100%")]);
        assert!(before_lines("").is_empty());
    }

    fn changed(key: &str, label: &str, was: &str, is: &str) -> Changed {
        Changed { key: key.into(), label: label.into(), was: was.into(), is: is.into() }
    }

    fn rows_of(card: &str) -> Vec<(String, String)> {
        card.lines().skip(1).map(|line| line.split_once('\t').map(|(label, value)| (label.to_owned(), value.to_owned())).unwrap()).collect()
    }

    #[test]
    fn the_card_says_first_what_came_of_it_and_what_was_changed() {
        let _words = crate::panels::WORDS.read();
        let found = Found::parse(&format!("{WHOLE}won upscaler_mode = 50.00 62.00\n")).unwrap();
        let changes = [changed("upscaler_mode", "Render scale", "Quality", "Balanced")];
        let around = Around { kept: "Draw distance".into(), when: "2027-01-01 13:05".into(), pc: "A card \u{2022} 2560x1440".into(), ..Around::default() };
        let text = card(&found, &changes, &around, Kind::Restore);
        let rows = rows_of(&text);
        assert_eq!(text.lines().next(), Some("#tune restore"));
        let did = fmt("tune.change.did", &[&"Render scale"]);
        let names = ["tune.result.label", "", "tune.before", "tune.after", "bench.results.goal", "tune.limit.label", "tune.kept", "tune.how.label", "tune.when", "tune.pc"];
        assert_eq!(rows.iter().map(|row| row.0.as_str()).collect::<Vec<_>>(), names.map(|key| if key.is_empty() { &*did } else { tr(key) }));
        // The goal, the frame rate before and after, and how many settings changed are in the result itself.
        assert_eq!(rows[0].1, [tr("tune.result.reached").to_owned(), fmt("tune.result.faster", &[&"50", &"62", &"25"]), fmt("tune.result.on", &[&1])].join(" "));
        assert_eq!(rows[1].1, format!("Quality \u{2192} Balanced \u{2022} {}", fmt("tune.change.fps", &[&"12"])));
        // Frames a second, the slowest hundredth as frames a second, and the card's memory in GB.
        assert!(["50", "42", "4.0", "8.0"].iter().all(|part| rows[2].1.contains(part)), "{}", rows[2].1);
        assert!(rows[3].1.contains("3.8"), "{}", rows[3].1);
        // No folder: nothing but what was given.
        assert!(!text.contains('\\') && !text.contains(":\\"), "{text}");
        assert_eq!([Kind::Plain, Kind::Restore, Kind::Offer].map(first_line), ["#tune", "#tune restore", "#tune offer"]);
        // The box under the list has all of that at once.
        let whole = whole(&rows);
        assert!(whole.starts_with(&rows[0].1) && whole.contains(&format!("{did}: {}", rows[1].1)) && whole.contains("2027-01-01 13:05") && !whole.contains("8.0"), "{whole}");
        // Without the card's memory the numbers stand alone.
        assert_eq!(numbers(&Numbers { fps: 59.6, low: 47.4, used: 0, room: 0 }), fmt("tune.numbers_plain", &[&"60", &"47"]));
    }

    #[test]
    fn each_change_has_a_row_with_what_it_brought() {
        let _words = crate::panels::WORDS.read();
        let found = Found::parse(WHOLE).unwrap();
        let went = |from, to, took| bench::tune::Went { what: Vec::new(), from, to, took };
        let (kept, back, small) = (tr("tune.step.kept"), tr("tune.step.back"), tr("tune.step.same"));
        let fps = |a: &str, b: &str| fmt("tune.step.fps", &[&a, &b]);
        let low = |a: &str, b: &str| fmt("tune.step.low", &[&a, &b]);
        // Both are more than two measures of the same settings may differ by; one is; neither.
        assert_eq!(step_value(&found, &went([50.0, 40.0], [55.0, 48.0], true)), format!("{} (+10%) \u{2022} {} (+20%) \u{2022} {kept}", fps("50", "55"), low("40", "48")));
        // In a run with hitches the 1% low says nothing in any row.
        let hitchy = Found { hitches: 0.5, ..found.clone() };
        assert_eq!(step_value(&hitchy, &went([50.0, 40.0], [55.0, 48.0], true)), format!("{} (+10%) \u{2022} {} ({small}) \u{2022} {kept}", fps("50", "55"), low("40", "48")));
        assert_eq!(step_value(&found, &went([50.0, 40.0], [55.0, 41.0], true)), format!("{} (+10%) \u{2022} {} ({small}) \u{2022} {kept}", fps("50", "55"), low("40", "41")));
        assert_eq!(step_value(&found, &went([50.0, 40.0], [51.0, 42.0], false)), format!("{small} \u{2022} {} \u{2022} {} \u{2022} {back}", fps("50", "51"), low("40", "42")));
        assert!(step_value(&found, &went([50.0, 40.0], [45.0, 40.0], false)).contains("(-10%)"));
        // The people and the cars go together, and the way they go is said once; another setting beside them has its own. The names stand alone.
        let one = |label: &str, way: &str| (label.to_owned(), way.to_owned());
        assert_eq!(step_names(&[one("Crowd", "100% > 65%"), one("Traffic", "100% > 65%")]), one("Crowd + Traffic", "100% > 65%"));
        assert_eq!(step_names(&[one("Crowd", "100% > 65%"), one("Traffic", "100% > 65%"), one("Scale", "a > b")]), one("Crowd + Traffic + Scale", "Crowd + Traffic: 100% > 65%; Scale: a > b"));
        // On the card they come last, and the box under the result has none of them; a run without them has no such rows.
        let steps = vec![one("Crowd", "100% > 65%: nothing")];
        let rows = rows_of(&card(&found, &[], &Around { steps: steps.clone(), ..Around::default() }, Kind::Plain));
        assert!(rows.ends_with(&steps) && rows[rows.len() - 2].0 == tr("tune.steps.label") && !whole(&rows).contains("Crowd"));
        assert!(rows_of(&card(&found, &[], &Around::default(), Kind::Plain)).iter().all(|row| row.0 != tr("tune.steps.label")));
        // As text: the program's name, and a line for each row.
        let text = as_text("Tune my PC", &rows);
        assert!(text.starts_with("Tune my PC, Xiaohu Native ") && text.ends_with("Crowd: 100% > 65%: nothing\r\n") && text.lines().count() == rows.len() + 2);
    }

    #[test]
    fn what_goes_to_others_names_no_folder() {
        let none = |text: &str| without_folders(text);
        assert_eq!(none(r"The run stopped: C:\Users\Some Body\AppData\x y.txt: Access is denied. Nothing was changed."), "The run stopped: ...: Access is denied. Nothing was changed.");
        assert_eq!(none(r#"reading "D:/My Games/a.bin" (2)"#), r#"reading "..." (2)"#);
        assert_eq!(none(r"\\?\C:\Users\Some Body\a.txt"), "...");
        assert_eq!(none(r"no room at \\server\O'Body, Some (1)\x: full, and C:\x"), "no room at ...: full, and ...");
        // Everything else on a card stays as it is.
        for text in ["", "100% \u{2192} 65% \u{2022} 50 \u{2192} 55 fps (+10%)", "F1 > Tune my PC: 2027-01-01 13:05", "a: b", "https://example.org/x", "\u{5df2}\u{66f4}\u{6539}\u{ff1a}C"] {
            assert_eq!(none(text), text);
        }
        let rows = for_others(&[("Result".to_owned(), r"E:\Some Body".to_owned())]);
        assert_eq!(rows, [("Result".to_owned(), "...".to_owned())]);
    }

    #[test]
    fn what_is_within_the_error_is_never_called_a_gain() {
        let _words = crate::panels::WORDS.read();
        let small = WHOLE.replace("before = 50.00", "before = 61.00").replace("noise = 2.00", "noise = 4.00") + "won upscaler_mode = 58.00 64.00\n";
        let found = Found::parse(&small).unwrap();
        let text = card(&found, &[changed("upscaler_mode", "Render scale", "Quality", "Balanced")], &Around::default(), Kind::Restore);
        let rows = rows_of(&text);
        // "No real change" comes before "Goal reached", and the setting's row has no number of frames.
        assert!(rows[0].1.starts_with(&fmt("tune.result.same", &[&"61", &"62", &"6.0"])), "{}", rows[0].1);
        assert!(rows[0].1.contains(tr("tune.result.reached")) && rows[0].1.contains(&fmt("tune.result.on", &[&1])));
        assert_eq!(rows[1].1, "Quality \u{2192} Balanced");
        // Two that went together have one number, and it says so; steps of one setting alone are added; textures that gave nothing went for the memory.
        let steps = "won crowd_density traffic_density = 50.00 54.00\nwon upscaler_mode = 54.00 58.00\nwon upscaler_mode = 58.00 62.00\nwon texture_detail = 62.00 62.10\n";
        let found = Found::parse(&format!("{WHOLE}{steps}")).unwrap();
        let together = Some(fmt("tune.change.together", &[&"4"]));
        assert_eq!(["crowd_density", "traffic_density"].map(|key| brought(&found, key)), [together.clone(), together]);
        assert_eq!(brought(&found, "upscaler_mode"), Some(fmt("tune.change.fps", &[&"8"])));
        assert_eq!((brought(&found, "texture_detail"), brought(&found, "draw_distance")), (Some(tr("tune.change.memory").to_owned()), None));
        // Measured slower: that is said, and no gain of any setting.
        let slower = Found::parse(&WHOLE.replace("before = 50.00", "before = 80.00")).unwrap();
        assert_eq!(verdict(&slower, Kind::Restore, 1)[0], fmt("tune.result.slower", &[&"80", &"62"]));
    }

    #[test]
    fn where_nothing_was_changed_the_card_says_so_and_why() {
        let _words = crate::panels::WORDS.read();
        let short = WHOLE.replace("reached = yes", "reached = no").replace("after = 62.50", "after = 50.00").replace("set upscaler_mode = balanced\n", "");
        let short = Found::parse(&short).unwrap();
        let text = card(&short, &[], &Around::default(), Kind::Plain);
        let rows = rows_of(&text);
        assert!(text.starts_with("#tune\n"));
        assert_eq!(rows[0].1, fmt("tune.result.nothing", &[&"50", &"4.0"]));
        assert_eq!((rows[1].0.as_str(), rows[1].1.as_str()), (tr("tune.changed.label"), tr("tune.changed.none")));
        // One row of numbers: "before" and "after" of nothing would be two of the same.
        assert!(rows[2].0 == tr("tune.now") && rows.iter().all(|row| row.0 != tr("tune.before") && row.0 != tr("tune.after")));
        let of = |found: &Found| verdict(found, Kind::Plain, 0)[0].clone();
        assert_eq!(of(&Found { limit: Some(Limit::Processor), ..short.clone() }), fmt("tune.result.processor", &[&"50"]));
        assert_eq!(of(&Found { tried: 0, ..short.clone() }), fmt("tune.result.untried", &[&"50"]));
        let already = Found { reached: true, ..short.clone() };
        assert_eq!(of(&already), fmt("tune.result.already", &[&"50"]));
        // The next step: the tick, where it would free something; a higher goal, where there is one and this one is reached.
        let around = Around { hand: "Draw distance".into(), higher: Some(144), ..Around::default() };
        assert_eq!(next_step(&short, &around, 0), Some(fmt("tune.next.hand", &[&tr("tune.hand.label"), &"Draw distance"])));
        assert_eq!(next_step(&already, &around, 0), Some(fmt("tune.next.higher", &[&144])));
        assert_eq!((next_step(&already, &around, 1), next_step(&short, &Around::default(), 0)), (None, None));
        // At the goal by the mean and missed by the slowest frames: it says which.
        let low = Found { goal: 50, before: Numbers { low: 33.9, ..short.before }, after: Numbers { low: 33.9, ..short.after }, ..short.clone() };
        assert_eq!(verdict(&low, Kind::Plain, 0)[1], fmt("tune.result.low", &[&34, &35]));
        // A run that did not finish has a card of its own.
        let cut = rows_of(&card_without_run("It stopped:\n\tx", "now"));
        assert_eq!((cut[0].1.as_str(), cut[1].1.as_str(), cut[2].1.as_str()), ("It stopped: x", tr("tune.changed.none"), "now"));
    }

    #[test]
    fn nearest_settings_that_wait_are_not_called_changed() {
        let _words = crate::panels::WORDS.read();
        let short = Found::parse(&WHOLE.replace("reached = yes", "reached = no")).unwrap();
        let changes = [changed("upscaler_mode", "Render scale", "Quality", "Balanced")];
        let text = card(&short, &changes, &Around::default(), Kind::Offer);
        let rows = rows_of(&text);
        assert_eq!(text.lines().next(), Some("#tune offer"));
        assert!(rows[0].1.starts_with(tr("tune.result.offer")) && rows[0].1.contains(tr("tune.result.first_row")), "{}", rows[0].1);
        assert_eq!((rows[1].0.clone(), rows[3].0.as_str()), (fmt("tune.change.would", &[&"Render scale"]), tr("tune.nearest")));
        // The notice at the title names no list and no row: there is none there yet.
        assert_eq!(brief(&short, Kind::Offer, 1), tr("tune.result.offer"));
        // Taken: they are on, and the goal is still said to be missed.
        let on = rows_of(&card(&short, &changes, &Around::default(), Kind::Restore));
        assert!(on[0].1.starts_with(tr("tune.result.missed")) && on[0].1.contains(&fmt("tune.result.on", &[&1])) && on[1].0 == fmt("tune.change.did", &[&"Render scale"]));
        // Where the frame rate moved by itself, the result says that the numbers are rough; else it says nothing of it.
        assert!(!told(&short, Kind::Offer, 1).contains(tr("tune.unsteady")));
        assert!(told(&Found { unsteady: true, ..short }, Kind::Offer, 1).ends_with(tr("tune.unsteady")));
        // Put back: the card no longer says that they are on, and keeps what was measured.
        let back = rows_of(&card_after_undo(tr("tune.result.back"), &[["Render scale".into(), "Balanced".into(), "Quality".into()]], &on));
        assert_eq!((back[0].1.as_str(), back[1].0.clone(), back[1].1.as_str()), (tr("tune.result.back"), fmt("tune.change.back", &[&"Render scale"]), "Balanced \u{2192} Quality"));
        assert!(back.iter().any(|row| row.0 == tr("tune.before")) && back.iter().all(|row| row.0 != on[1].0));
    }

    #[test]
    fn the_card_says_what_the_run_knew() {
        use crate::scene::bench::tune::knows::Known;
        let _words = crate::panels::WORDS.read();
        let found = Found::parse(WHOLE).unwrap();
        // A run without those parts: no row more, and the limit as it was.
        assert!(known_rows(&found).is_empty());
        let names = |text: &str| text.lines().skip(1).map(|line| line.split_once('\t').unwrap().0.to_owned()).collect::<Vec<_>>();
        let value = |text: &str, label: &str| text.lines().filter_map(|line| line.split_once('\t')).find(|row| row.0 == label).map(|row| row.1.to_owned());
        let none = Around::default();
        let plain = card(&found, &[], &none, Kind::Plain);
        assert_eq!(value(&plain, tr("tune.limit.label")).as_deref(), Some(tr("tune.limit.card")));
        // A limit of the frame rate: the card names it with its frames a second, and the result says that no setting helps.
        let held = Found { reached: false, sets: Vec::new(), limit: None, known: Known { why: Some(Cause::Rate(138)), ..Known::default() }, ..found.clone() };
        let text = card(&held, &[], &none, Kind::Plain);
        assert_eq!(value(&text, tr("tune.limit.label")), Some(format!("{} (138 fps)", tr("tune.limit.rate"))));
        assert_eq!((verdict(&held, Kind::Plain, 0)[0].clone(), result_word(&held, Kind::Plain)), (fmt("tune.result.rate", &[&"62"]), "held"));
        assert_eq!(next_step(&held, &Around { hand: "Crowd density".into(), ..Around::default() }, 0), None, "the result says what to do");
        assert_eq!(value(&card(&Found { known: Known { why: Some(Cause::Rate(0)), ..Known::default() }, ..held.clone() }, &[], &none, Kind::Plain), tr("tune.limit.label")).as_deref(), Some(tr("tune.limit.rate")));
        // Where it reaches the goal under such a limit, the result is the usual one.
        assert_eq!(verdict(&Found { reached: true, ..held.clone() }, Kind::Plain, 0), [fmt("tune.result.already", &[&"62"])]);
        assert_eq!(value(&card(&Found { known: Known { why: Some(Cause::Both), ..Known::default() }, ..found.clone() }, &[], &none, Kind::Plain), tr("tune.limit.label")).as_deref(), Some(tr("tune.limit.both")));
        // Memory that will be short in play, in GB; what would free some; generated pictures as an offer, with what they would show; the rest as notes.
        let known = Known { short: Some(812), other: Some(2048), battery: true, offers: vec![("frame_generation".into(), "2x".into())], advises: vec!["eight_gb".into()], ..Known::default() };
        let all = Found { known, ..found.clone() };
        let rows = known_rows(&all);
        let labels: Vec<&str> = rows.iter().map(|row| row.0.as_str()).collect();
        assert_eq!(labels[0], tr("tune.memory.label"));
        assert_eq!((labels[2], labels[3], labels[4]), (tr("look.start.eight_gb.label"), tr("tune.note"), tr("tune.note")));
        assert!(rows[0].1.contains("0.8") && rows[3].1.contains("2.0"), "{rows:?}");
        assert!(rows[1].1.contains("125") && rows[1].1.contains("62"), "twice the real frames of 62.5: {}", rows[1].1);
        assert!(known_rows(&Found { known: Known { short: Some(0), ..Known::default() }, ..found.clone() }).is_empty(), "one place at noon is no promise for the city");
        // They stand before the PC's row, and nothing of the player is in them.
        let text = card(&all, &[], &Around { pc: "A card \u{2022} 2560x1440".into(), ..Around::default() }, Kind::Plain);
        assert_eq!(names(&text).last().map(String::as_str), Some(tr("tune.pc")));
        assert!(!text.contains('\\') && !text.contains(":\\"), "{text}");
    }

    #[test]
    fn the_goals_and_the_time_are_told_before_it_begins() {
        let _words = crate::panels::WORDS.read();
        assert_eq!(goals(0).iter().map(|goal| goal.1).collect::<Vec<_>>(), [60, 40]);
        assert_eq!(goals(60).len(), 2, "the screen's rate is the first goal there");
        assert_eq!(goals(144).iter().map(|goal| goal.1).collect::<Vec<_>>(), [60, 144, 40]);
        assert!(goals(165)[1].0.contains("165"));
        assert!((1..=5).contains(&minutes()));
        // (The launcher's page says the same number of minutes.)
        assert!(include_str!("../../../../../../scripts/launcher-native.ps1").contains(&format!("$NativeTuneMinutes = {}", minutes())));
        assert!(help(0, 144).contains(&minutes().to_string()));
        let keys = [
            "look.tune.label", "look.tune.value", "look.tune.about", "tune.goal.sixty", "tune.goal.screen", "tune.goal.picture", "tune.start", "tune.hand.label", "tune.hand.about", "tune.hand.yours",
            "tune.last", "tune.result.label", "tune.result.reached", "tune.result.already", "tune.result.processor", "tune.result.nothing", "tune.before", "tune.after",
            "tune.numbers", "tune.numbers_plain", "tune.goal_value", "tune.limit.label", "tune.limit.card", "tune.limit.processor", "tune.kept", "tune.restore", "tune.restored", "tune.save", "tune.saved",
            "tune.not_saved", "tune.cut", "tune.pc", "tune.result.offer", "tune.offer", "tune.nearest", "tune.unsteady", "look.section.tune", "tune.no_save",
            "tune.limit.both", "tune.limit.rate", "tune.result.rate", "tune.memory.label", "tune.memory.short", "look.start.fps60.label", "tune.note", "tune.other", "tune.battery", "tune.generated",
            "tune.eight_gb", "look.start.eight_gb.label",
            "tune.result.missed", "tune.result.faster", "tune.result.same", "tune.result.slower", "tune.result.on", "tune.result.low", "tune.result.untried", "tune.result.first_row", "tune.result.back",
            "tune.change.did", "tune.change.would", "tune.change.back", "tune.change.fps", "tune.change.together", "tune.change.memory", "tune.changed.label", "tune.changed.none", "tune.now",
            "tune.when", "tune.how.label", "tune.how.value", "tune.next.label", "tune.next.hand", "tune.next.higher", "tune.card_comes", "tune.card_stays", "tune.last.none", "tune.restore_again",
            "tune.steps.label", "tune.steps.about", "tune.step.fps", "tune.step.low", "tune.step.same", "tune.step.kept", "tune.step.back",
        ];
        for key in keys {
            assert!(i18n::lookup(key).is_some(), "{key}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_picture_has_the_rows_and_breaks_long_ones() {
        use super::super::overlay::dfont::{Canvas, Face};
        let rows = [("Goal".to_owned(), "60 fps".to_owned()), ("Result".to_owned(), "word ".repeat(80))];
        let Some(([w, h], texels)) = picture("Tune my PC", &rows) else { return };
        assert_eq!(texels.len(), (w * h * 3) as usize);
        assert!(w == 1200 && h > 300);
        let png = crate::render::pictures::png([w, h], &texels);
        assert!(png.starts_with(b"\x89PNG"));
        let mut canvas = Canvas::new(8, 8).unwrap();
        let lines = wrapped(&mut canvas, &"word ".repeat(80), Face::ui(26, true), 1088);
        assert!(lines.len() > 1 && lines.iter().all(|line| !line.is_empty() && !line.starts_with(' ')));
        assert_eq!(wrapped(&mut canvas, "short", Face::ui(26, true), 1088), ["short"]);
    }
}
