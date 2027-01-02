//! F1's benchmark: the plan page's run, and what came of it. `crate::scene::bench` measures, in a game begun anew with a copy of the player's saves
//! and settings; that game begins the player's again, where the result goes into a settings slot and onto the results page. Xiaohu Native's job
//! (`base/optimise.rs`) says how a result is judged, named and shown.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

use super::State;
use super::base::core::i18n;
use super::base::game::settings::SETTINGS;
use super::base::optimise::{self, DLSS5_KEY, Job, Measure, Outcome, Trial};
use super::look::studio::{self, Choices};
use super::{file, menu, share};
use crate::scene::bench;

fn tr(key: &'static str) -> &'static str {
    i18n::text(key)
}

fn fmt(key: &'static str, args: &[&dyn std::fmt::Display]) -> String {
    i18n::format(key, args)
}

/// What the player asked for, until its result is taken.
fn job_file(s: &State) -> PathBuf {
    s.path.with_file_name("benchmark-job.ini")
}

/// Starts the run: the game begins anew for it. `replace`: the slot the result may take when all six are full.
pub(super) fn begin(s: &mut State, goal: usize, series_s: bool, c: &Choices, replace: Option<usize>) -> Result<(), String> {
    if !crate::system::saves_settle(Duration::from_secs(5)) {
        return Err("The game is still saving. Try again in a moment.".into());
    }
    let mut job = studio::bench_job(s, goal, series_s, c, super::base::profiles::MAIN);
    job.replace = replace;
    let with = bench::ready(goal)?;
    let copy = bench::copied().ok_or("the game has no data folder yet")?;
    // The copy's files get what every measure has; the player's stay as they are.
    let mut ini = file::File::parse(&super::read_text(&copy.join("settings.ini")).unwrap_or_default());
    let mut own = super::read_text(&super::menu_path(&s.path)).unwrap_or_default();
    for (key, value) in job.settings_for(&job.picks_of(&Trial::Base)) {
        if let Some(row) = key.strip_prefix('+') {
            own = optimise::with_menu_value(&own, row, &value);
            continue;
        }
        let key = if key == DLSS5_KEY { "neural_rendering" } else { &key };
        if let Some(def) = SETTINGS.iter().find(|def| def.key == key) {
            ini.set(def.key, &value, def.page);
        }
    }
    if !menu::console_fixed() {
        own = optimise::with_menu_value(&own, "console", if series_s { "series-s" } else { "series-x" });
    }
    super::save(&copy.join("settings.ini"), &ini.text()).map_err(|e| format!("{}: {e}", copy.display()))?;
    hand_on(s, &copy, &own)?;
    super::save(&job_file(s), &job.render()).map_err(|e| e.to_string())?;
    tracing::info!("settings       menu: benchmark {}", job.name());
    s.menu.note = Some(tr("bench.run.restarting").to_owned());
    crate::system::again(with, Vec::new());
    Ok(())
}

/// Gives the copy the menu's own file (`own`) and that of DLSS 5.
pub(super) fn hand_on(s: &State, copy: &Path, own: &str) -> Result<(), String> {
    let said = |e: std::io::Error| format!("{}: {e}", copy.display());
    super::save(&super::menu_path(&copy.join("settings.ini")), &with_sixty(own, super::base::begin::sixty_runs())).map_err(said)?;
    match std::fs::copy(optimise::dlss5_file(&s.path.with_file_name("")), copy.join("dlss5.ini")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(said(e)),
        _ => Ok(()),
    }
}

/// The menu's file for the run, with "60 fps" as it is now: the steps are for that. A click on it that waits for the next start would count in the run, and
/// hold the upscaler's mode at one value in every measure.
fn with_sixty(own: &str, runs: bool) -> String {
    optimise::with_menu_value(own, "fps60", if runs { "1" } else { "0" })
}

/// In the run itself: F1 or Esc ends it, or a pad's way to open the menu or go back, and the player's keys and pads do nothing else. In the player's game: takes a result that waits, once.
/// Whether the title and the menu get nothing of this poll.
pub(super) fn tick(s: &mut State, fresh_keys: &[u8], fresh_actions: u32) -> bool {
    static BEGUN: AtomicBool = AtomicBool::new(false);
    let first = !BEGUN.swap(true, Relaxed);
    if bench::runs() {
        if first {
            crate::panels::notice("Benchmark", tr("bench.run.loading").to_owned());
        }
        if ends_it(fresh_keys, fresh_actions) {
            bench::cancel();
        }
        return true;
    }
    if first {
        take(s);
        super::bench_mods::take(s);
        super::tune::take(s);
    }
    super::tune::at_start(s);
    super::tune::shows(s);
    false
}

/// Shows how far the run is: the player stands in the city for minutes, and nothing else tells that something happens.
pub(crate) fn goes_on(told: &bench::Told) {
    crate::panels::notice("Benchmark", says(told));
}

fn says(told: &bench::Told) -> String {
    if let Some(with) = told.mods {
        return fmt("mods.compare.progress", &[&told.nth, &told.of, &tr(if with { "mods.compare.with" } else { "mods.compare.without" })]);
    }
    // (Crowd and traffic are one step, as on the plan.)
    let named = |&(key, value): &(&str, &str)| {
        let def = SETTINGS.iter().find(|def| def.key == key)?;
        let label = if key == "crowd_density" { tr("bench.step.density") } else { menu::setting_label(def) };
        Some(format!("{label}: {}", super::display_choice(def.target, value)))
    };
    let crowd = told.tries.iter().any(|(key, _)| *key == "crowd_density");
    // ("Tune my PC" may try two things at once.)
    let tries: Vec<String> = told.tries.iter().filter(|(key, _)| !(crowd && *key == "traffic_density")).filter_map(named).collect();
    let what = match tries.join(", ") {
        what if !what.is_empty() => what,
        _ if told.checks => tr("bench.trial.check").to_owned(),
        _ => tr("bench.trial.base").to_owned(),
    };
    fmt("bench.run.progress", &[&told.nth, &told.of, &what, &told.left_ms.div_ceil(60_000).max(1)])
}

/// Whether the player wants the run to end: keys and actions of the menu's that were not held before.
fn ends_it(keys: &[u8], actions: u32) -> bool {
    const ESC: u8 = 0x1b;
    const F1: u8 = 0x70;
    keys.iter().any(|key| [ESC, F1].contains(key)) || actions & (menu::TOGGLE | menu::BACK) != 0
}

/// What the player is told of a run that did not get to its end.
pub(super) fn told(cut: &bench::Cut) -> String {
    match cut {
        bench::Cut::Cancelled => tr("bench.run.cancelled").to_owned(),
        bench::Cut::NoWorld => tr("bench.run.no_world").to_owned(),
        bench::Cut::Stopped(why) => fmt("bench.run.stopped", &[why]),
    }
}

/// A line's measure: `<fps> fps, 99 of 100 frames within <ms> ms, the longest <ms> ms`.
fn measure(text: &str) -> Option<Measure> {
    let (fps, rest) = text.split_once(" fps, 99 of 100 frames within ")?;
    let (p99, worst) = rest.split_once(" ms, the longest ")?;
    Some(Measure { fps: fps.trim().parse().ok()?, p99: p99.parse().ok()?, worst: worst.trim().strip_suffix(" ms")?.parse().ok()?, frames: 0 })
}

/// Puts what the run measured into its job.
fn record(job: &mut Job, text: &str) {
    let pairs = |line: &str| -> Vec<(String, String)> { line.split(", ").filter_map(|p| p.split_once(" = ")).map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned())).collect() };
    let picked: Vec<_> = text.lines().filter(|line| !line.starts_with('#')).flat_map(pairs).collect();
    let mut check = None;
    for (name, m) in text.lines().filter_map(|line| line.strip_prefix("# ")?.rsplit_once(": ")).filter_map(|(name, m)| Some((name, measure(m)?))) {
        match name {
            "picked" => check = Some(m),
            "the best picture" => job.done.push((Trial::Base, Outcome::Measured(m))),
            _ => {
                let of = pairs(name);
                let at = job.steps.iter().enumerate().find_map(|(i, step)| Some((i, step.values.iter().position(|v| v.settings == of)?)));
                if let Some((i, v)) = at {
                    job.done.push((Trial::Step(i, v), Outcome::Measured(m)));
                }
            }
        }
    }
    if let Some(m) = check {
        let picks = job.steps.iter().map(|step| step.values.iter().position(|v| v.settings.iter().all(|pair| picked.contains(pair))).unwrap_or(0)).collect();
        job.done.push((Trial::Check(picks), Outcome::Measured(m)));
    }
}

/// The result that waits: judged, saved to a slot and shown.
fn take(s: &mut State) {
    let path = job_file(s);
    let Ok(text) = std::fs::read_to_string(&path) else { return };
    // (Once: whatever comes of it.)
    if let Err(e) = std::fs::remove_file(&path) {
        tracing::warn!("settings       menu: {}: {e}", path.display());
    }
    let Some(mut job) = Job::parse(&text) else { return };
    let found = bench::results();
    if let Some(cut) = found.as_deref().and_then(bench::cut) {
        let theirs = matches!(cut, bench::Cut::Cancelled);
        return if theirs { say(s, told(&cut)) } else { nothing_saved(s, &job, told(&cut), tr("bench.results.why_cut")) };
    }
    record(&mut job, found.as_deref().unwrap_or_default());
    let name = job.name();
    let Some((picks, m)) = job.winner() else {
        let (note, why) = match job.best_measure() {
            Some(m) if optimise::is_stable(job.goal) => {
                let held = optimise::stable_fps(job.goal);
                (
                    fmt("bench.results.stable_fail", &[&format!("{:.1}", m.fps), &format!("{:.1}", m.p99), &format!("{:.1}", m.worst), &held]),
                    fmt("bench.results.why_goal", &[&held]),
                )
            }
            _ => (fmt("bench.results.no_result", &[&name]), tr("bench.results.why_none").to_owned()),
        };
        return nothing_saved(s, &job, note, &why);
    };
    let summary = fmt("bench.results.fps", &[&format!("{:.1}", m.fps), &format!("{:.0}", m.p99)]);
    let names: [Option<String>; 6] = std::array::from_fn(|i| menu::value(s, &format!("profile_name_{i}")));
    let used: [bool; 6] = std::array::from_fn(|i| studio::slot(s, i).is_file());
    let replaced = optimise::pick_slot(&names, &used, &name).is_none().then(|| job.replace.and_then(|r| names[r].clone())).flatten();
    let profile = profile(s, &job, &picks);
    let (slot, note, saved_as) = match optimise::slot_for(&names, &used, &name, job.replace) {
        Some(n) => match studio::write(s, studio::slot(s, n), &profile) {
            Ok(()) => {
                menu::set_value(s, &format!("profile_name_{n}"), Some(&name));
                let note = match &replaced {
                    Some(old) => fmt("bench.results.replaced", &[&name, &(n + 1), old, &summary]),
                    None => fmt("bench.results.saved", &[&name, &(n + 1), &summary]),
                };
                (Some(n), note, fmt("bench.results.slot", &[&(n + 1), &name]))
            }
            Err(e) => (None, fmt("bench.results.not_saved", &[&name, &summary, &e]), fmt("bench.results.not_saved_short", &[&e])),
        },
        None => (None, fmt("bench.results.full", &[&name, &summary]), tr("bench.results.full_short").to_owned()),
    };
    let rows = results_text(&job, &picks, &m, slot, &saved_as);
    say(s, note.clone());
    studio::show_results(s, &rows);
    s.menu.note = Some(note);
}

/// A run without a result to keep: the page says so. (A notice alone is gone before the world is there, and the page was empty.)
fn nothing_saved(s: &mut State, job: &Job, note: String, why: &str) {
    say(s, note.clone());
    studio::show_results(s, &rows_without_result(job, why));
    s.menu.note = Some(note);
}

/// `why`: in a few words, why there is no profile to load.
fn rows_without_result(job: &Job, why: &str) -> String {
    let measured = job.best_measure().map(|m| format!("{}\t{}\n", tr("bench.results.measured"), numbers(&m)));
    let saved = fmt("bench.results.not_saved_short", &[&why]);
    format!("{}\t{}\n{}\t{saved}\n{}", tr("bench.results.goal"), job.name(), tr("bench.results.saved_as"), measured.unwrap_or_default())
}

fn numbers(m: &Measure) -> String {
    fmt("bench.results.numbers", &[&format!("{:.1}", m.fps), &format!("{:.1}", m.p99), &format!("{:.1}", m.worst)])
}

fn say(s: &mut State, note: String) {
    tracing::info!("settings       menu: benchmark: {note}");
    crate::panels::notice("Benchmark", note.clone());
    studio::set_result(s, &note);
}

/// What a run found good enough at the console's own value is not written down as a choice: a view distance that is chosen, 100% too, turns the optimised
/// set off (`settings/mod.rs`, `draw_scale`), which draws fewer small and far things by itself, and the profile was slower than the settings before it.
/// (GitHub issue 38, 1 January 2027.) For the best picture the 100% is what was asked for.
fn as_it_was(goal: usize, key: &str, value: String) -> String {
    const BEST_PICTURE: usize = 3;
    let own = matches!(key, "draw_distance" | "crowd_density" | "traffic_density") && value == "100%";
    if own && goal != BEST_PICTURE { "default".to_owned() } else { value }
}

/// The player's settings with the run's picks and the goal's own on top. What was fixed for measuring only stays as the player has it.
fn profile(s: &State, job: &Job, picks: &[usize]) -> String {
    let steps = |key: &str| job.steps.iter().any(|step| step.values.iter().any(|v| v.settings.iter().any(|pair| pair.0 == key)));
    let chosen = job.settings_for(picks).into_iter().filter(|(key, _)| steps(key) || key.starts_with(['+', '~']));
    let console = (!menu::console_fixed()).then(|| ("+console".to_owned(), if job.series_s { "series-s" } else { "series-x" }.to_owned()));
    let mut entries = share::snapshot(s);
    let chosen = chosen.map(|(key, value)| {
        let value = as_it_was(job.goal, &key, value);
        (key, value)
    });
    for (key, value) in chosen.chain(job.keep.iter().cloned()).chain(console) {
        let (section, key) = match key.strip_prefix('+') {
            Some(row) => (share::MENU_SECTION, row),
            None if key == DLSS5_KEY => (share::SETTINGS_SECTION, "neural_rendering"),
            None => (share::SETTINGS_SECTION, key.as_str()),
        };
        match entries.iter_mut().find(|e| e.section == section && e.key == key) {
            Some(e) => e.value = value,
            None => entries.push(share::Entry { section, key: key.to_owned(), value }),
        }
    }
    share::render(&entries)
}

/// The results page's rows (`label<TAB>value` lines; a first `#slot N` line names the slot saved to), as Xiaohu Native has them.
fn results_text(job: &Job, picks: &[usize], m: &Measure, slot: Option<usize>, saved_as: &str) -> String {
    let mut rows = Vec::new();
    if let Some(n) = slot {
        rows.push(format!("#slot {n}"));
    }
    rows.push(format!("{}\t{}", tr("bench.results.goal"), job.name()));
    rows.push(format!("{}\t{saved_as}", tr("bench.results.saved_as")));
    rows.push(format!("{}\t{}", tr("bench.results.measured"), numbers(m)));
    if let Some(b) = job.base() {
        rows.push(format!("{}\t{}", tr("bench.results.baseline"), fmt("bench.results.baseline_value", &[&format!("{:.1}", b.fps)])));
    }
    for (i, (step, &p)) in job.steps.iter().zip(picks).enumerate() {
        let value = &step.values[p].label;
        let text = match job.ratio(i, p) {
            _ if p == 0 => fmt("bench.results.best", &[value]),
            Some((f, ..)) => fmt("bench.results.gain", &[value, &format!("{:+.0}%", (f - 1.0) * 100.0)]),
            None => value.clone(),
        };
        rows.push(format!("{}\t{text}", step.label));
    }
    rows.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_on_60_fps_that_waits_for_a_start_does_not_count_in_the_run() {
        assert_eq!(with_sixty("console = series-x\nfps60 = 1\n", false), "console = series-x\nfps60 = 0\n");
        assert_eq!(with_sixty("console = series-x\n", true), "console = series-x\nfps60 = 1\n");
    }

    #[test]
    fn what_was_not_lowered_is_no_choice_but_for_the_best_picture() {
        let is = |goal, key, value: &str| as_it_was(goal, key, value.to_owned());
        for key in ["draw_distance", "crowd_density", "traffic_density"] {
            for goal in [0, 1, 2, 5, 6] {
                assert_eq!(is(goal, key, "100%"), "default", "{goal} {key}");
            }
            assert_eq!((is(3, key, "100%"), is(1, key, "60%")), ("100%".to_owned(), "60%".to_owned()), "{key}");
            // The word is one the settings have.
            assert_eq!(crate::settings::named(key, "default"), Ok(None), "{key}");
        }
        assert_eq!((is(1, "texture_detail", "full"), is(1, "upscaler_mode", "quality")), ("full".to_owned(), "quality".to_owned()));
    }

    #[test]
    fn keys_and_pads_end_the_run() {
        assert!(ends_it(&[0x1b], 0) && ends_it(&[0x41, 0x70], 0) && ends_it(&[], menu::TOGGLE) && ends_it(&[], menu::BACK));
        assert!(!ends_it(&[], 0) && !ends_it(&[0x41], menu::UP));
    }

    #[test]
    fn the_player_reads_what_is_tried_and_how_long_it_takes() {
        let told = |nth, tries: &[(&'static str, &'static str)], checks, left_ms| says(&bench::Told { nth, of: 33, tries: tries.to_vec(), checks, mods: None, left_ms });
        let crowd = [("crowd_density", "65%"), ("traffic_density", "65%")];
        assert!(told(3, &[("draw_distance", "80%")], false, 61_000).contains("80%"));
        assert!(told(12, &crowd, false, 60_000).contains(tr("bench.step.density")));
        let two = told(9, &[crowd[0], crowd[1], ("upscaler_mode", "balanced")], false, 60_000);
        assert!(two.contains(tr("bench.step.density")) && two.matches("65%").count() == 1 && two.contains(", "), "{two}");
        let mods = |with| says(&bench::Told { nth: 2, of: 4, tries: Vec::new(), checks: false, mods: Some(with), left_ms: 0 });
        assert!(mods(true).contains(tr("mods.compare.with")) && mods(false).contains(tr("mods.compare.without")));
        assert_eq!(told(1, &[], false, 0), fmt("bench.run.progress", &[&1, &33, &tr("bench.trial.base"), &1]));
        assert_eq!(told(33, &[], true, 61_000), fmt("bench.run.progress", &[&33, &33, &tr("bench.trial.check"), &2]));
    }

    #[test]
    fn the_player_hears_why_a_run_ended() {
        let said = told(&bench::Cut::Stopped("go stop1: never started".into()));
        assert!(said.contains("go stop1: never started"), "{said}");
        assert_ne!(told(&bench::Cut::NoWorld), told(&bench::Cut::Cancelled));
    }

    #[test]
    fn a_run_without_a_result_has_a_page_too() {
        let mut job = Job::new(0, false, "", Vec::new(), Vec::new(), Vec::new());
        let of = |job: &Job| rows_without_result(job, "too slow").lines().map(|l| l.split_once('\t').unwrap().0.to_owned()).collect::<Vec<_>>();
        assert_eq!(of(&job), [tr("bench.results.goal"), tr("bench.results.saved_as")]);
        job.done.push((Trial::Base, Outcome::Measured(Measure { fps: 34.7, p99: 39.7, worst: 49.5, frames: 0 })));
        assert_eq!(of(&job), [tr("bench.results.goal"), tr("bench.results.saved_as"), tr("bench.results.measured")]);
        let page = rows_without_result(&job, "too slow");
        assert!(page.contains("34.7") && page.contains("too slow"), "{page}");
    }
}
