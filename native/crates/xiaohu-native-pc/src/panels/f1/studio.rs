//! F1 tools. Everything except an explicitly started measurement sleeps outside the menu.
use super::*;
use crate::panels::f1::{extra, picture, share, tools};
use crate::panels::f1::mine;
use crate::panels::f1::base::gpu::overlay::{display, perf};
use std::{fs, path::PathBuf, time::Instant};

type Snapshot = Vec<(Item, usize)>;
const GOALS: [&str; 7] = [
    "Best quality at stable 30 FPS",
    "Maximum FPS",
    "Balanced",
    "Maximum quality",
    "Native quality",
    "Low latency",
    "Best quality at stable 60 FPS",
];
const MODES: [&str; 6] = [
    "native",
    "ultra quality",
    "quality",
    "balanced",
    "performance",
    "ultra performance",
];
#[derive(Clone, Copy, PartialEq)]
enum PageId {
    Home,
    Advisor,
    Profiles,
    /// One of them: load, overwrite, rename, delete.
    Mine,
    Changes,
    About,
    Rename,
    /// The benchmark's plan for a goal: console profile, steps, time; Start.
    Plan,
    /// The last benchmark's results.
    Results,
    /// "Tune my PC": the goals, and whether the player's own choices may be lowered too.
    Tune,
}
#[derive(Default)]
pub(super) struct Studio {
    page: Option<PageId>,
    pub(super) phase: u8,
    motion: Option<Instant>,
    cursor: usize,
    armed: Option<usize>,
    pub(super) initial: Snapshot,
    pub(super) last: Snapshot,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    pins: Vec<Item>,
    pub(super) result: String,
    preview: Option<Snapshot>,
    hidden: bool,
    slot: usize,
    /// When all six settings slots are in use: the one a benchmark result replaces
    /// (Left / Right on the plan page's Replaces row picks it).
    replace: usize,
    /// The plan page's goal and console profile (Series S: true).
    plan_goal: usize,
    plan_s: bool,
    /// The plan page's ray tracing choice (on: hardware).
    plan_rt: bool,
    /// The plan page's Ray Reconstruction choice (with ray tracing on).
    plan_rr: bool,
    /// The plan page's resolution (of the setting's choices; `None`: as it is set now).
    plan_res: Option<usize>,
    /// The plan page's DLSS 5 choice.
    plan_nr: bool,
    /// The results page's rows and the slot the result was saved to.
    results: Vec<(String, String)>,
    results_slot: Option<usize>,
    /// The results are the card of "Tune my PC"; true: the settings from before it can be put back.
    results_tune: Option<crate::panels::f1::tune::Kind>,
    /// Its page: the player's own choices may be lowered too; the screen's rate (0: not known), and whether that was asked.
    tune_hand: bool,
    tune_hz: u32,
    tune_asked: bool,
    /// What its last run came to and when, in words, and what the way back from it would change; empty where there is none.
    tune_last: String,
    tune_back: String,
    /// The profiles there are, by their slots, and their names.
    mine: Vec<usize>,
    names: Vec<String>,
    typing: String,
    gpu: String,
    recommended: usize,
    origin: Option<Item>,
    section: Vec<Item>,
    baseline: Option<f64>,
    pub(super) graph: Vec<[f32; 3]>,
    pub(super) scale: u32,
}
/// The selection's ease-in (the tab underline growing, the row's highlight fading in) is
/// off: each of its steps painted the whole box again, three extra paints on every move,
/// which cost frames while scrolling (owner, 2026-12-15). The box is drawn finished at once.
pub(in crate::panels::f1) fn animate(s: &mut State, begin: bool) -> bool {
    let u = edit(s);
    if begin {
        u.motion = None;
        u.phase = 3;
        return false;
    }
    if u.hidden {
        return false;
    }
    if let Some(start) = u.motion {
        let phase = (start.elapsed().as_millis() / 50).min(3) as u8;
        if phase == 3 {
            u.motion = None;
        }
        if phase != u.phase {
            u.phase = phase;
            return true;
        }
    }
    false
}
fn ui(s: &State) -> &Studio {
    &s.menu.look.studio
}
fn edit(s: &mut State) -> &mut Studio {
    &mut s.menu.look.studio
}
pub(in crate::panels::f1) fn active(s: &State) -> bool {
    ui(s).page.is_some()
}
/// Whether a row asks for a second press.
pub(in crate::panels::f1) fn asks(s: &State) -> bool {
    ui(s).armed.is_some()
}
pub(super) fn pins(s: &State) -> &[Item] {
    &ui(s).pins
}

fn snapshot(s: &State) -> Snapshot {
    let mut out = Vec::new();
    for (i, o) in s.opts.iter().enumerate() {
        if matches!(o.def.page, Page::Picture | Page::Untested) && o.env.is_none() {
            out.push((Item::Opt(i), menu::index(o.wanted)));
        }
    }
    for (i, o) in extra::STARTS.iter().enumerate() {
        if o.store == extra::Store::Menu && !extra::fixed(i) {
            out.push((Item::Start(i), extra::current(s, i)));
        }
    }
    for k in neural::rows() {
        out.push((Item::Neural(k), neural::row(k).at));
    }
    if !menu::console_fixed() {
        out.push((Item::Console, menu::series_s(s) as usize));
    }
    out
}
fn assign(s: &mut State, dest: &Snapshot) {
    let now = snapshot(s);
    for &(i, v) in dest {
        if now.iter().any(|&(a, b)| a == i && v != b) {
            match i {
                // (A place among all choices, while the row's list leaves some out: every percent of the render scale that is no mode.)
                Item::Opt(o) => menu::change(s, o, menu::pick(v)),
                _ => set_to(s, i, v),
            }
        }
    }
    picture::set_pending(None);
}
fn push(stack: &mut Vec<Snapshot>, snap: Snapshot) {
    if stack.len() >= 40 {
        stack.remove(0);
    }
    stack.push(snap);
}
pub(in crate::panels::f1) fn remember(s: &mut State) {
    if ui(s).hidden || ui(s).last.is_empty() {
        return;
    }
    let now = snapshot(s);
    let u = edit(s);
    if now != u.last {
        push(&mut u.undo, std::mem::replace(&mut u.last, now));
        u.redo.clear();
    }
}
fn history(s: &mut State, undo: bool) {
    let u = edit(s);
    let target = if undo { u.undo.pop() } else { u.redo.pop() };
    if let Some(target) = target {
        let prev = snapshot(s);
        assign(s, &target);
        let now = snapshot(s);
        let u = edit(s);
        u.last = now;
        push(if undo { &mut u.redo } else { &mut u.undo }, prev);
        s.menu.note = Some(
            if undo {
                "Change undone"
            } else {
                "Change restored"
            }
            .into(),
        );
    } else {
        s.menu.note = Some("No further changes in this session".into());
    }
}
#[cfg(test)]
pub(in crate::panels::f1) fn undo(s: &mut State) {
    history(s, true);
}
fn dir(s: &State) -> PathBuf {
    s.path.with_file_name("GraphicsProfiles")
}
pub(in crate::panels::f1) fn slot(s: &State, n: usize) -> PathBuf {
    dir(s).join(format!("profile-{}.ini", n + 1))
}
pub(in crate::panels::f1) fn write(s: &State, path: PathBuf, text: &str) -> std::io::Result<()> {
    fs::create_dir_all(dir(s))?;
    let tmp = path.with_extension("ini.new");
    fs::write(&tmp, text)?;
    fs::rename(tmp, path)
}
pub(in crate::panels::f1) fn profile(s: &State) -> String {
    share::render(&share::snapshot(s))
}
fn key(s: &State, item: Item) -> String {
    match item {
        Item::Opt(i) => s.opts[i].def.key.into(),
        Item::Start(i) => format!("+{}", extra::STARTS[i].key),
        Item::Neural(k) => format!("nr.{k}"),
        Item::Console => "console".into(),
        _ => String::new(),
    }
}
pub(in crate::panels::f1) fn opened(s: &mut State) {
    let snap = snapshot(s);
    if ui(s).initial.is_empty() {
        backup(s);
        let list = menu::value(s, "quick_pins").unwrap_or_default();
        let pins = snap
            .iter()
            .filter_map(|&(i, _)| list.split(',').any(|k| k == key(s, i)).then_some(i))
            .collect();
        let scale = menu::value(s, "menu_scale")
            .and_then(|x| x.parse().ok())
            .unwrap_or(100u32)
            .clamp(80, 125);
        let u = edit(s);
        u.initial = snap.clone();
        u.pins = pins;
        u.scale = scale;
    }
    let fps = display::rates().map(|r| r.fps);
    let u = edit(s);
    u.last = snap;
    u.baseline = fps;
    u.page = None;
    u.phase = 3;
    u.motion = None;
    u.hidden = false;
    u.graph.clear();
    if !u.result.is_empty() {
        s.menu.note = Some(u.result.clone());
    }
}
pub(in crate::panels::f1) fn tick(s: &mut State) {
    let (rates, busy, mem) = perf::live();
    let u = edit(s);
    if u.graph.len() >= 48 {
        u.graph.remove(0);
    }
    u.graph.push([
        rates
            .filter(|r| r.fps > 0.0)
            .map_or(0., |r| (1000. / r.fps) as f32),
        busy.unwrap_or(0.) as f32,
        mem.map_or(0., |(a, b)| 100. * a as f32 / b.max(1) as f32),
    ]);
}
pub(in crate::panels::f1) fn option(s: &State, k: &str, val: &str) -> Option<(Item, usize)> {
    let i = s
        .opts
        .iter()
        .position(|o| o.def.key == k && o.env.is_none())?;
    let n = if val == "default" {
        0
    } else {
        1 + s.opts[i].def.choices.iter().position(|c| c.text == val)?
    };
    Some((Item::Opt(i), n))
}
/// A goal's settings as the settings file's keys and values, with `mode` (of [`MODES`]) as the
/// upscaler mode for the 30 FPS goal.
fn plan_pairs(s: &State, goal: usize, mode: usize) -> Vec<(&'static str, &'static str)> {
    let mut pairs = match goal {
        0 => vec![
            ("frame_rate", "30"),
            ("frame_generation", "off"),
            ("upscaler_mode", MODES[mode]),
        ],
        1 => vec![
            ("frame_rate", "unlimited"),
            ("upscaler_mode", "performance"),
            ("texture_detail", "1 level down"),
        ],
        2 => vec![
            ("upscaler_mode", MODES[ui(s).recommended]),
            ("texture_detail", "default"),
        ],
        3 => vec![
            ("upscaler_mode", "native"),
            ("texture_detail", "default"),
            ("frame_generation", "off"),
        ],
        4 => vec![
            ("upscaler", "off"),
            ("frame_generation", "off"),
            ("scaling_mode", "1/1"),
        ],
        // Stable 60 without a test: capped at 60 real frames, the suggested upscaler mode.
        6 => vec![
            ("frame_rate", "60"),
            ("frame_generation", "off"),
            ("upscaler_mode", MODES[ui(s).recommended]),
        ],
        _ => vec![
            ("frame_generation", "off"),
            ("frame_rate", "unlimited"),
        ],
    };
    if (goal < 4 || goal == 6) && !upscaler_on(s) {
        pairs.push(("upscaler", "default"));
    }
    pairs
}
fn plan(s: &State, goal: usize, mode: usize) -> Snapshot {
    let mut out: Snapshot = plan_pairs(s, goal, mode)
        .into_iter()
        .filter_map(|(k, v)| option(s, k, v))
        .collect();
    if goal == 4 || goal == 1 {
        out.push((Item::Neural("enabled"), 0));
    }
    out
}
fn tr(key: &str) -> &str {
    crate::panels::f1::base::core::i18n::text(key)
}
fn fmt(key: &str, args: &[&dyn std::fmt::Display]) -> String {
    crate::panels::f1::base::core::i18n::format(key, args)
}
/// Whole minutes, at least one.
fn mins(secs: f32) -> u32 {
    ((secs.max(0.0) / 60.0).ceil() as u32).max(1)
}
/// A step over a setting of the title's (or the layer's) with `values` from the best down;
/// only values this build offers and the environment does not fix; none with fewer than two.
fn opt_step(s: &State, key: &str, weight: f32, values: &[&str]) -> Option<crate::panels::f1::base::optimise::Step> {
    let (Item::Opt(o), _) = option(s, key, values[0])? else { return None };
    let values: Vec<crate::panels::f1::base::optimise::Candidate> = values
        .iter()
        .filter_map(|v| {
            let (_, n) = option(s, key, v)?;
            Some(crate::panels::f1::base::optimise::Candidate {
                label: s.opts[o].display_text(menu::pick(n)),
                settings: vec![(key.to_owned(), (*v).to_owned())],
            })
        })
        .collect();
    (values.len() >= 2).then(|| crate::panels::f1::base::optimise::Step {
        key: key.to_owned(),
        label: menu::setting_label(s.opts[o].def).to_owned(),
        weight,
        values,
    })
}
/// What the player chose on the plan page besides the goal and the console profile, each
/// `None` where the run leaves it as it is (not choosable here). These are never tuned: every
/// flight runs with them and the saved profile keeps them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::panels::f1) struct Choices {
    pub rays: Option<bool>,
    pub rr: Option<bool>,
    pub resolution: Option<&'static str>,
    pub dlss5: Option<bool>,
}
impl Choices {
    /// Whether the run needs DLSS as the upscaler (DLSS 5 or Ray Reconstruction on).
    fn dlss(&self) -> bool {
        self.dlss5 == Some(true) || (self.rr == Some(true) && self.rays != Some(false))
    }
}
/// Whether the player can choose start row `key` for the run: the row is in this build and
/// neither the environment nor the command line fixes it.
fn start_choosable(key: &str) -> bool {
    extra::start(key).is_some_and(|i| !extra::fixed(i) && !crate::panels::f1::lighting::locked(key))
}
fn rays_choosable() -> bool {
    start_choosable("ray_tracing")
}
/// DLSS 5 needs DLSS as the upscaler, which the run must be able to set.
fn dlss5_choosable(s: &State) -> bool {
    option(s, "upscaler", "dlss").is_some()
}
/// The resolution setting's choices, where the run can set it (no variable fixes it).
fn resolutions(s: &State) -> Option<(usize, Vec<&'static str>)> {
    let Some((Item::Opt(i), _)) = option(s, "resolution", "default") else { return None };
    Some((i, s.opts[i].def.choices.iter().map(|c| c.text).collect()))
}
/// The plan's choices to begin with: what the player runs now.
fn choices_now(s: &State) -> (bool, bool, Option<usize>, bool) {
    let rr = menu::value(s, "ray_reconstruction").is_some_and(|v| v == "1");
    let res = resolutions(s).and_then(|(i, _)| s.opts[i].wanted);
    let nr = super::super::neural::row("enabled").at == 1;
    (rays_now(s), rr, res, nr)
}
/// The plan's ray tracing to begin with: what the player runs now (the row's kept value, else
/// the card's default: off on AMD RX 6000 and 8 GB cards).
fn rays_now(s: &State) -> bool {
    match menu::value(s, "ray_tracing").as_deref() {
        Some(v) => v != "off",
        None => !crate::panels::f1::base::gpu::ray_tracing_off(),
    }
}
/// The benchmark's steps for `goal`, those measured without a restart first: upscaler mode
/// (not for Native), texture detail, draw distance, crowd and traffic: what `scene::bench`
/// measures. Each step's values go from the best picture down; the weight is what a step down
/// costs the picture in the pick.
pub(in crate::panels::f1) fn bench_steps(s: &State, goal: usize) -> Vec<crate::panels::f1::base::optimise::Step> {
    let mut steps = Vec::new();
    if goal != 4 {
        let modes: &[&str] = if goal == 3 {
            &["native", "quality", "balanced", "performance"]
        } else {
            &["quality", "balanced", "performance", "ultra performance"]
        };
        steps.extend(opt_step(s, "upscaler_mode", 1.0, modes));
    }
    steps.extend(opt_step(s, "texture_detail", 0.8, &["full", "1 level down", "2 levels down"]));
    steps.extend(opt_step(s, "draw_distance", 0.7, &["100%", "80%", "60%"]));
    // Crowd and traffic as one step: both take load off the CPU in the same streets.
    let crowd = opt_step(s, "crowd_density", 0.6, &["100%", "65%", "40%"]);
    let traffic = opt_step(s, "traffic_density", 0.6, &["100%", "65%", "40%"]);
    match (crowd, traffic) {
        (Some(mut people), Some(cars)) if people.values.len() == cars.values.len() => {
            for (a, b) in people.values.iter_mut().zip(cars.values) {
                a.settings.extend(b.settings);
            }
            people.key = "density".into();
            people.label = tr("bench.step.density").to_owned();
            steps.push(people);
        }
        (people, cars) => steps.extend(people.or(cars)),
    }
    steps
}
/// Settings every flight of `goal` has: the frame rate uncapped and no generated frames (the
/// numbers say what the card renders); Reflex stays as the player has it, also for Low latency; Native with the upscaler off
/// at the full render size; the others with an upscaler for the upscaler step. Ray tracing
/// and the plan's other choices (`c`) as the player made them, for every flight.
fn bench_fixed(s: &State, goal: usize, c: &Choices) -> Vec<(String, String)> {
    let mut pairs = vec![("frame_rate", "unlimited"), ("frame_generation", "off")];
    pairs.extend(upscaler_pairs(s, goal, c));
    let mut out = known(s, pairs);
    out.extend(chosen(c));
    out
}
/// The upscaler a run of `goal` measures and saves with: Native with none at the full render
/// size (DLAA where DLSS 5 or Ray Reconstruction needs DLSS); the others with DLSS where those
/// need it, else an upscaler where the player runs none.
fn upscaler_pairs(s: &State, goal: usize, c: &Choices) -> Vec<(&'static str, &'static str)> {
    match (goal, c.dlss()) {
        (4, true) => vec![("upscaler", "dlss"), ("upscaler_mode", "native")],
        (4, false) => vec![("upscaler", "off"), ("scaling_mode", "1/1")],
        (_, true) => vec![("upscaler", "dlss")],
        _ if !upscaler_on(s) => vec![("upscaler", "default")],
        _ => vec![],
    }
}
/// The plan's choices as the job's settings: the resolution, the start rows and DLSS 5's key.
fn chosen(c: &Choices) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(size) = c.resolution {
        out.push(("resolution".to_owned(), size.to_owned()));
    }
    if let Some(on) = c.rays {
        out.push(("+ray_tracing".into(), if on { "hardware" } else { "off" }.into()));
    }
    if let Some(on) = c.rr {
        out.push(("+ray_reconstruction".into(), if on { "1" } else { "0" }.into()));
    }
    if let Some(on) = c.dlss5 {
        out.push((crate::panels::f1::base::optimise::DLSS5_KEY.into(), if on { "on" } else { "off" }.into()));
    }
    out
}
/// Settings the saved profile of `goal` gets on top of the run's picks: the goal's own, the
/// upscaler it measured with and the resolution chosen (the start rows and DLSS 5 the run set
/// are in the profile already).
fn bench_keep(s: &State, goal: usize, c: &Choices) -> Vec<(String, String)> {
    let mut pairs = match goal {
        0 => vec![("frame_rate", "30"), ("frame_generation", "off")],
        6 => vec![("frame_rate", "60"), ("frame_generation", "off")],
        1 => vec![("frame_rate", "unlimited")],
        3 | 4 => vec![("frame_generation", "off")],
        5 => vec![("frame_generation", "off"), ("frame_rate", "unlimited")],
        _ => vec![],
    };
    pairs.extend(upscaler_pairs(s, goal, c));
    if let Some(size) = c.resolution {
        pairs.push(("resolution", size));
    }
    known(s, pairs)
}
fn known(s: &State, pairs: Vec<(&str, &str)>) -> Vec<(String, String)> {
    pairs
        .into_iter()
        .filter(|(k, v)| option(s, k, v).is_some())
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}
/// The benchmark job for `goal` on a console profile with the plan's other choices (`c`; each
/// taken only where the player can choose it), as the plan page shows it and Start writes it
/// (its estimate counts the first start).
pub(in crate::panels::f1) fn bench_job(
    s: &State,
    goal: usize,
    series_s: bool,
    c: &Choices,
    back_to: &str,
) -> crate::panels::f1::base::optimise::Job {
    let rays = c.rays.filter(|_| rays_choosable());
    let rays_on = rays.unwrap_or_else(|| rays_now(s));
    let c = Choices {
        rays,
        rr: c.rr.filter(|_| rays_on && start_choosable("ray_reconstruction")),
        resolution: c
            .resolution
            .filter(|v| resolutions(s).is_some_and(|(_, all)| all.contains(v))),
        dlss5: c.dlss5.filter(|_| dlss5_choosable(s)),
    };
    let mut job = crate::panels::f1::base::optimise::Job::new(
        goal,
        series_s,
        back_to,
        bench_fixed(s, goal, &c),
        bench_keep(s, goal, &c),
        bench_steps(s, goal),
    );
    // Three places, each with six seconds to settle and ten measured.
    job.live_secs = 50.0;
    job.restart_began = Some(0);
    job
}
/// The results screen with `rows` (`label<TAB>value` lines, a first `#slot N`), kept as the
/// last results ([`last_file`]) and shown with the menu opened.
pub(in crate::panels::f1) fn show_results(s: &mut State, rows: &str) {
    keep_results(s, rows);
    read_results(s, rows);
    menu::open_now(s);
    open(s, PageId::Results);
    super::show(s);
}
/// Where the last results are kept: those of "Tune my PC" in a file of their own, so that a benchmark does not take their place.
fn last_file(s: &State, tune: bool) -> PathBuf {
    dir(s).join(if tune { "last-tune.txt" } else { "last-benchmark.txt" })
}
/// Keeps `rows` as the last results, for the results page to read whenever it is opened.
pub(in crate::panels::f1) fn keep_results(s: &mut State, rows: &str) {
    if let Err(e) = write(s, last_file(s, rows.starts_with("#tune")), rows) {
        tracing::warn!("benchmark results not kept: {e}");
    }
    // (What the page had read before is not the last any more.)
    edit(s).results.clear();
}
/// The last card of "Tune my PC". (Up to 4.3.0 it was in the benchmark's file. One of those that only offers its settings is left out: what it offers was
/// written down in another way.)
fn last_card(s: &State) -> String {
    let old = || fs::read_to_string(last_file(s, false)).ok().filter(|rows| rows.starts_with("#tune") && !rows.starts_with("#tune offer"));
    fs::read_to_string(last_file(s, true)).ok().or_else(old).unwrap_or_default()
}
/// The same, read: its rows, and what its first row does (none: there is no card).
pub(in crate::panels::f1) fn last_tune(s: &mut State) -> (Vec<(String, String)>, Option<crate::panels::f1::tune::Kind>) {
    let rows = last_card(s);
    read_results(s, &rows);
    (ui(s).results.clone(), ui(s).results_tune)
}
fn read_results(s: &mut State, rows: &str) {
    let mut slot = None;
    let mut tune = None;
    let mut list = Vec::new();
    for line in rows.lines() {
        if let Some(rest) = line.strip_prefix("#tune") {
            tune = Some(match rest.trim() {
                "restore" => crate::panels::f1::tune::Kind::Restore,
                "offer" => crate::panels::f1::tune::Kind::Offer,
                _ => crate::panels::f1::tune::Kind::Plain,
            });
        } else if let Some(n) = line.strip_prefix("#slot ") {
            slot = n.trim().parse::<usize>().ok().filter(|n| *n < 6);
        } else if let Some((a, b)) = line.split_once('\t') {
            list.push((a.to_owned(), b.to_owned()));
        }
    }
    let u = edit(s);
    u.results = list;
    u.results_slot = slot;
    u.results_tune = tune;
}
/// The results page's rows, and whether they are the card of "Tune my PC".
pub(in crate::panels::f1) fn results(s: &State) -> (&[(String, String)], bool) {
    (&ui(s).results, ui(s).results_tune.is_some())
}
/// The rows of the card of "Tune my PC" that do something, before its other rows: what its kind's first row does, if anything, and the picture.
fn tune_actions(kind: crate::panels::f1::tune::Kind) -> usize {
    1 + usize::from(kind != crate::panels::f1::tune::Kind::Plain)
}
/// The card is shown: the cursor stands on the row that says what came of it, below the ones that do something, so that a key pressed too early does
/// nothing and the result is read in full below the list.
pub(in crate::panels::f1) fn results_cursor(s: &mut State, kind: crate::panels::f1::tune::Kind) {
    edit(s).cursor = tune_actions(kind);
}
/// The page of "Tune my PC" behind its card: on "Last result", so that a key pressed once too often starts no run.
fn back_to_tune(s: &mut State) {
    open(s, PageId::Tune);
    on_tune_row(s, 1);
}
/// (For a test.) The cursor goes to row `n` of the page.
#[cfg(test)]
pub(in crate::panels::f1) fn on_row(s: &mut State, n: usize) {
    edit(s).cursor = n;
}
/// The cursor of that page goes to its row `n` behind the goals: the tick, the last result, the way back.
pub(in crate::panels::f1) fn on_tune_row(s: &mut State, n: usize) {
    edit(s).cursor = crate::panels::f1::tune::goals(ui(s).tune_hz).len() + n;
}
/// Opens the page of "Tune my PC".
pub(in crate::panels::f1) fn launch_tune(s: &mut State) {
    open(s, PageId::Tune);
}
/// The plan page's rows.
#[derive(Clone, Copy, PartialEq, Debug)]
enum PlanRow {
    Goal,
    Console,
    Resolution,
    Rays,
    Rr,
    Dlss5,
    Base,
    Step(usize),
    Check,
    Total,
    Replace,
    Name,
    Start,
    Back,
}
fn on_off(on: bool) -> String {
    t(if on { "menu.choice.on" } else { "menu.choice.off" }).to_owned()
}
/// The plan's choices, where the player can make them.
fn plan_choices(s: &State) -> Choices {
    let u = ui(s);
    let rays = rays_choosable().then_some(u.plan_rt);
    Choices {
        rays,
        rr: (rays.unwrap_or_else(|| rays_now(s)) && start_choosable("ray_reconstruction"))
            .then_some(u.plan_rr),
        resolution: u.plan_res.and_then(|n| resolutions(s).and_then(|(_, all)| all.get(n).copied())),
        dlss5: dlss5_choosable(s).then_some(u.plan_nr),
    }
}
fn plan_job(s: &State) -> crate::panels::f1::base::optimise::Job {
    bench_job(s, ui(s).plan_goal, ui(s).plan_s, &plan_choices(s), crate::panels::f1::base::profiles::MAIN)
}
fn plan_rows(s: &State, job: &crate::panels::f1::base::optimise::Job) -> Vec<PlanRow> {
    let mut rows = vec![PlanRow::Goal, PlanRow::Console];
    let c = plan_choices(s);
    if resolutions(s).is_some() {
        rows.push(PlanRow::Resolution);
    }
    if c.rays.is_some() {
        rows.push(PlanRow::Rays);
    }
    if c.rr.is_some() {
        rows.push(PlanRow::Rr);
    }
    if c.dlss5.is_some() {
        rows.push(PlanRow::Dlss5);
    }
    rows.push(PlanRow::Base);
    rows.extend((0..job.steps.len()).map(PlanRow::Step));
    rows.extend([PlanRow::Check, PlanRow::Total]);
    if slots_full(s, ui(s).plan_goal) {
        rows.push(PlanRow::Replace);
    }
    rows.extend([PlanRow::Name, PlanRow::Start, PlanRow::Back]);
    rows
}
/// A step's values, best first.
fn chain(step: &crate::panels::f1::base::optimise::Step) -> String {
    step.values.iter().map(|v| v.label.as_str()).collect::<Vec<_>>().join(" → ")
}
fn plan_entries(s: &State) -> Vec<(String, String)> {
    let job = plan_job(s);
    let u = ui(s);
    let n = job.steps.len();
    plan_rows(s, &job)
        .into_iter()
        .map(|r| match r {
            PlanRow::Goal => (tr("bench.plan.goal").to_owned(), GOALS[u.plan_goal].to_owned()),
            PlanRow::Console => {
                let mut v = console_name(u.plan_s).to_owned();
                if menu::console_fixed() {
                    v = format!("{v} ({})", tr("bench.plan.console_fixed"));
                }
                (tr("bench.plan.console").to_owned(), v)
            }
            PlanRow::Resolution => (
                t("setting.resolution.label").to_owned(),
                match u.plan_res.and_then(|n| resolutions(s).and_then(|(_, all)| all.get(n).copied())) {
                    Some(size) => size.to_owned(),
                    None => tr("bench.plan.as_now").to_owned(),
                },
            ),
            PlanRow::Rays => (t("look.start.ray_tracing.label").to_owned(), on_off(u.plan_rt)),
            PlanRow::Rr => (t("look.start.ray_reconstruction.label").to_owned(), on_off(u.plan_rr)),
            PlanRow::Dlss5 => (tr("bench.plan.dlss5").to_owned(), on_off(u.plan_nr)),
            PlanRow::Base => (
                format!("1. {}", tr("bench.trial.base")),
                fmt("bench.plan.base_value", &[&mins(job.restart_secs)]),
            ),
            PlanRow::Step(i) => {
                let step = &job.steps[i];
                let more = step.values.len() - 1;
                let value = if step.restarts() {
                    fmt("bench.plan.restarts", &[&more, &mins(more as f32 * job.restart_secs)])
                } else {
                    fmt("bench.plan.flights", &[&more, &mins(more as f32 * job.live_secs)])
                };
                (format!("{}. {}", i + 2, step.label), value)
            }
            PlanRow::Check => (
                format!("{}. {}", n + 2, tr("bench.plan.check")),
                fmt("bench.plan.minutes", &[&mins(job.live_secs + crate::panels::f1::base::optimise::CHECK_EXTRA_SECS)]),
            ),
            PlanRow::Total => (
                tr("bench.plan.total").to_owned(),
                fmt("bench.plan.about", &[&mins(job.estimate_secs())]),
            ),
            PlanRow::Replace => {
                let (names, _) = slot_names(s);
                let r = u.replace;
                let name = names[r].clone().unwrap_or_else(|| format!("Profile {}", r + 1));
                (tr("bench.plan.replace").to_owned(), fmt("bench.results.slot", &[&(r + 1), &name]))
            }
            PlanRow::Name => (tr("bench.results.saved_as").to_owned(), job.name()),
            PlanRow::Start => (tr("bench.plan.start").to_owned(), tr("bench.plan.start_value").to_owned()),
            PlanRow::Back => (tr("bench.plan.back").to_owned(), String::new()),
        })
        .collect()
}
/// The variable that fixes the frame-rate cap, if one does: the flights cannot run uncapped.
fn capped_by(s: &State) -> Option<&'static str> {
    s.opts
        .iter()
        .find(|o| o.def.key == "frame_rate" && o.env.is_some())
        .and_then(|o| o.def.env)
}
/// The plan page's help for row `at`.
fn plan_help(s: &State, at: usize) -> String {
    let job = plan_job(s);
    let row = plan_rows(s, &job).get(at).copied().unwrap_or(PlanRow::Start);
    let text = match row {
        PlanRow::Console => tr("bench.plan.console_help").to_owned(),
        PlanRow::Rays => tr("bench.plan.rays_help").to_owned(),
        PlanRow::Rr => tr("bench.plan.rr_help").to_owned(),
        PlanRow::Resolution => tr("bench.plan.resolution_help").to_owned(),
        PlanRow::Dlss5 => tr("bench.plan.dlss5_help").to_owned(),
        PlanRow::Base => tr("bench.plan.base_help").to_owned(),
        PlanRow::Step(i) => {
            let step = &job.steps[i];
            let mut x = fmt("bench.plan.step_help", &[&chain(step)]);
            if step.restarts() {
                x = format!("{x} {}", tr("bench.plan.restart_help"));
            }
            x
        }
        PlanRow::Check => tr("bench.plan.check_help").to_owned(),
        PlanRow::Total => tr("bench.plan.total_help").to_owned(),
        PlanRow::Replace => tr("bench.plan.replace_help").to_owned(),
        _ => tr("bench.plan.help").to_owned(),
    };
    // Flights run uncapped unless a variable fixes the cap: then the numbers stop at it.
    match (row, capped_by(s)) {
        (PlanRow::Base | PlanRow::Start | PlanRow::Goal, Some(var)) => {
            format!("{text}\n{}", fmt("bench.plan.capped", &[&var]))
        }
        _ => text,
    }
}
fn plan_act(s: &mut State, a: u32, i: usize) {
    let job = plan_job(s);
    let Some(row) = plan_rows(s, &job).get(i).copied() else { return };
    let turn = a & (LEFT | RIGHT | CONFIRM) != 0;
    match row {
        PlanRow::Console if turn => {
            if menu::console_fixed() {
                s.menu.note = Some(t("look.console.cli").to_owned());
            } else {
                let u = edit(s);
                u.plan_s = !u.plan_s;
            }
        }
        PlanRow::Rays if turn => {
            let u = edit(s);
            u.plan_rt = !u.plan_rt;
        }
        PlanRow::Rr if turn => {
            let u = edit(s);
            u.plan_rr = !u.plan_rr;
        }
        PlanRow::Dlss5 if turn => {
            let u = edit(s);
            u.plan_nr = !u.plan_nr;
        }
        PlanRow::Resolution if turn => {
            // As now, then each size of the setting's list, round and round.
            let n = resolutions(s).map_or(0, |(_, all)| all.len());
            let at = ui(s).plan_res.map_or(0, |i| i + 1);
            let next = if a & LEFT != 0 { (at + n) % (n + 1) } else { (at + 1) % (n + 1) };
            edit(s).plan_res = next.checked_sub(1);
        }
        PlanRow::Replace if turn => {
            let r = ui(s).replace;
            edit(s).replace = if a & LEFT != 0 { (r + 5) % 6 } else { (r + 1) % 6 };
        }
        PlanRow::Start if a & CONFIRM != 0 => {
            let goal = ui(s).plan_goal;
            let replace = slots_full(s, goal).then(|| ui(s).replace);
            let c = plan_choices(s);
            if let Err(why) = super::super::bench_run::begin(s, goal, ui(s).plan_s, &c, replace) {
                s.menu.note = Some(why);
            }
        }
        PlanRow::Back if a & CONFIRM != 0 => open(s, PageId::Advisor),
        _ => {}
    }
}
/// Shows `msg` as the advisor's last result (About page, the next F1 opening).
pub(in crate::panels::f1) fn set_result(s: &mut State, msg: &str) {
    edit(s).result = msg.to_owned();
}
fn temporary(s: &mut State, settings: &Snapshot) {
    for &(item, n) in settings {
        if let Item::Opt(i) = item {
            menu::temporary(s, i, menu::pick(n));
        }
    }
}
const PAGES: [PageId; 5] = [
    PageId::Home,
    PageId::Advisor,
    PageId::Profiles,
    PageId::Changes,
    PageId::About,
];
const TITLES: [&str; 5] = [
    "Quick tools",
    "Settings advisor",
    "Profiles",
    "Changed settings",
    "About",
];
fn open(s: &mut State, page: PageId) {
    if !active(s) {
        let list = tabs(s);
        let tab = s.menu.look.tab.min(list.len() - 1);
        let row = s.menu.look.row.get(tab).copied().unwrap_or(0);
        let item = rows(&list[tab]).get(row).copied();
        let sec = list[tab]
            .sections
            .iter()
            .find(|c| item.is_some_and(|i| c.items.contains(&i)))
            .map(|c| c.items.clone())
            .unwrap_or_default();
        // (A row of the first page stands for one of the others.)
        let real = |item: Item| super::front::real(s, item).unwrap_or(item);
        let (item, sec) = (item.map(real), sec.into_iter().map(real).collect());
        edit(s).origin = item;
        edit(s).section = sec;
    }
    if page == PageId::Advisor && ui(s).gpu.is_empty() {
        #[cfg(windows)]
        let gpu = crate::panels::f1::base::rig::detect_in_game().gpu;
        #[cfg(not(windows))]
        let gpu: Option<crate::panels::f1::base::rig::Gpu> = None;
        let mb = gpu.as_ref().map(|g| g.budget_or_estimate().0).unwrap_or(0);
        let tier = suggested_tier(output_size(s).1, mb << 20);
        edit(s).recommended = match tier {
            "veryhigh" => 1,
            "high" => 2,
            "medium" => 3,
            _ => 4,
        };
        edit(s).gpu = gpu
            .map(|g| format!("{} • {} MB", g.name, mb))
            .unwrap_or("GPU unknown".into());
    }
    if page == PageId::Tune && !ui(s).tune_asked {
        #[cfg(windows)]
        let hw = crate::panels::f1::base::rig::detect_in_game();
        #[cfg(not(windows))]
        let hw = crate::panels::f1::base::rig::Hardware::default();
        edit(s).tune_hz = hw.monitor.map_or(0, |m| m.refresh_hz);
        edit(s).tune_asked = true;
    }
    if matches!(page, PageId::Tune | PageId::Results) {
        edit(s).tune_back = crate::panels::f1::tune::way_back(s);
    }
    if page == PageId::Tune {
        let (rows, _) = last_tune(s);
        edit(s).tune_last = crate::panels::f1::tune::whole(&rows);
    }
    if page == PageId::Profiles {
        let slots = mine::there(s);
        edit(s).names = slots.iter().map(|&n| mine::name(s, n)).collect();
        edit(s).mine = slots;
    }
    s.menu.look.shortcut = None;
    s.menu.look.bar = None;
    s.menu.look.open = None;
    s.menu.look.choosing = None;
    s.menu.note = None;
    let u = edit(s);
    u.page = Some(page);
    u.cursor = 0;
    u.armed = None;
}
fn leave(s: &mut State) {
    edit(s).page = None;
    edit(s).armed = None;
    s.menu.note = None;
}
fn changes(s: &State) -> Snapshot {
    let data = snapshot(s);
    ui(s)
        .initial
        .iter()
        .copied()
        .filter(|x| !data.contains(x))
        .collect()
}
fn describe(s: &State, (i, n): (Item, usize)) -> String {
    let value = match i {
        Item::Opt(o) => s.opts[o].display_text(menu::pick(n)),
        Item::Start(x) => t(extra::STARTS[x].values[n].1).to_owned(),
        Item::Neural(k) => neural::in_words(k).values[n].clone(),
        Item::Console => console_name(n == 1).into(),
        _ => String::new(),
    };
    format!("{} = {value}", label_of(s, i))
}
fn entries(s: &State, page: PageId) -> Vec<(String, String)> {
    let u = ui(s);
    let row = |a: &str, b: &str| (a.to_string(), b.to_string());
    match page {
        PageId::Home => vec![
            row("Settings advisor", "Choose a goal"),
            row("Undo", "Ctrl + Z"),
            row("Redo", "Ctrl + Y"),
            row("Pin or unpin selected setting", "P"),
            row("Revert selected setting", "Opening value"),
            row("Reset selected section", "Defaults"),
            row("Changed settings", "Review"),
            row("Settings profiles", "Manage"),
            row("Menu scale", &format!("{}%", u.scale.max(80))),
            row("More actions", "Original toolbar"),
            row("Return to settings", "Back"),
        ],
        PageId::Advisor => GOALS
            .iter()
            .map(|g| row(g, "Run benchmark"))
            .chain(GOALS.iter().map(|g| row(g, "Apply now")))
            .chain(std::iter::once(row(tr("bench.results.open"), tr("bench.results.open_value"))))
            .collect(),
        PageId::Plan => plan_entries(s),
        PageId::Results => {
            // (The card of "Tune my PC" has what it can do first: nobody has to look for the way back.)
            let mut list = Vec::new();
            if let Some(kind) = u.results_tune {
                match kind {
                    crate::panels::f1::tune::Kind::Restore => list.push(row(tr("tune.restore"), "")),
                    crate::panels::f1::tune::Kind::Offer => list.push(row(tr("tune.offer"), "")),
                    crate::panels::f1::tune::Kind::Plain => {}
                }
                list.push(row(tr("tune.save"), ""));
            }
            list.extend(u.results.iter().cloned());
            if u.results.is_empty() {
                list.push(row(tr("bench.results.none"), ""));
            }
            if u.results_slot.is_some() {
                list.push(row(tr("bench.results.load"), tr("bench.results.load_value")));
            }
            list.push(row(tr("bench.plan.back"), ""));
            list
        }
        PageId::Tune => {
            let start = fmt("tune.start", &[&crate::panels::f1::tune::minutes()]);
            let mut list: Vec<_> = crate::panels::f1::tune::goals(u.tune_hz).iter().map(|(label, _)| row(label, &start)).collect();
            list.push(row(tr("tune.hand.label"), &on_off(u.tune_hand)));
            // (What it came to is on the row itself: nobody has to open anything to see whether it worked.)
            list.push(row(tr("tune.last"), u.tune_last.lines().next().unwrap_or(tr("tune.last.none"))));
            if !u.tune_back.is_empty() {
                list.push(row(tr("tune.restore"), ""));
            }
            list.push(row(tr("bench.plan.back"), ""));
            list
        }
        PageId::Profiles => {
            let mut list = vec![row(tr("look.mine.save_new"), "")];
            list.extend(u.names.iter().map(|name| row(name, tr("look.keybinds.value"))));
            list.extend([
                row("Restore session backup", "Restore"),
                row("Restore pre-test settings", "Restore"),
                row("Restore earlier session", "Restore"),
                row("Import settings", "Choose file"),
                row("Export settings", "Save file"),
            ]);
            list
        }
        PageId::Mine => ["look.mine.load", "look.auto.undo", "look.mine.overwrite", "look.mine.rename", "look.keybinds.delete", "look.list.back"]
            .iter()
            .map(|key| row(tr(key), ""))
            .collect(),
        PageId::Changes => {
            let mut list: Vec<_> = changes(s)
                .into_iter()
                .map(|x| row(&describe(s, x), "Revert"))
                .collect();
            if list.is_empty() {
                list.push(row("No changes since first opening F1", "Back"));
            }
            list
        }
        PageId::About => vec![
            row("Xiaohu Native", crate::panels::f1::base::gpu::build_name()),
            row("Made of the work of many", "native/NOTICE.md"),
            row("Back", ""),
        ],
        PageId::Rename => vec![row(tr("look.mine.rename"), &format!("{}|", u.typing))],
    }
}
fn pin(s: &mut State) {
    let Some(item) = ui(s)
        .origin
        .filter(|i| ui(s).initial.iter().any(|x| x.0 == *i))
    else {
        s.menu.note = Some("Select a graphics setting first".into());
        return;
    };
    let pins = &mut edit(s).pins;
    if pins.contains(&item) {
        pins.retain(|i| *i != item);
    } else {
        pins.push(item);
    }
    let text = ui(s)
        .pins
        .iter()
        .map(|&i| key(s, i))
        .collect::<Vec<_>>()
        .join(",");
    menu::set_value(s, "quick_pins", Some(&text));
    s.menu.note = Some("Quick Settings favorites updated".into());
}
/// The six settings slots' names and whether each has a file.
fn slot_names(s: &State) -> ([Option<String>; 6], [bool; 6]) {
    (
        std::array::from_fn(|i| menu::value(s, &format!("profile_name_{i}"))),
        std::array::from_fn(|i| slot(s, i).is_file()),
    )
}

/// Whether goal `goal`'s result with the plan's console profile and ray tracing would find
/// no slot: all six in use, none named after it.
fn slots_full(s: &State, goal: usize) -> bool {
    let (names, used) = slot_names(s);
    let c = plan_choices(s);
    let name = crate::panels::f1::base::optimise::slot_name(goal, ui(s).plan_s, c.resolution, c.rays);
    crate::panels::f1::base::optimise::pick_slot(&names, &used, &name).is_none()
}

fn confirm(s: &mut State, index: usize) -> bool {
    if ui(s).armed == Some(index) {
        edit(s).armed = None;
        true
    } else {
        edit(s).armed = Some(index);
        s.menu.note = Some("Select again to confirm, or Back to cancel".into());
        false
    }
}
/// Row `index` puts back what "Tune my PC" changed: at the second press, as there is no way forward again but a new run.
fn put_back_tune(s: &mut State, index: usize) {
    if confirm(s, index) {
        crate::panels::f1::tune::restore(s);
    } else {
        s.menu.note = Some(tr("tune.restore_again").to_owned());
    }
}
fn restore_file(s: &mut State, path: PathBuf) {
    if !path.is_file() {
        s.menu.note = Some("No saved settings here yet".into());
        return;
    }
    s.menu.note = Some(share::import_file(s, &path));
}
/// The page of all profiles: save as new, the profiles, and what was there before a change.
fn profile_action(s: &mut State, i: usize) {
    let slots = ui(s).mine.clone();
    if i == 0 {
        let saved = mine::save_new(s);
        open(s, PageId::Profiles);
        s.menu.note = Some(match saved {
            Ok((n, rows)) => {
                // (The cursor goes to it: Enter opens it.)
                let at = ui(s).mine.iter().position(|&slot| slot == n);
                edit(s).cursor = at.map_or(0, |at| at + 1);
                fmt("look.mine.saved", &[&mine::name(s, n), &rows])
            }
            Err(why) => why,
        });
    } else if let Some(&n) = slots.get(i - 1) {
        edit(s).slot = n;
        open(s, PageId::Mine);
    } else {
        match i - 1 - slots.len() {
            at @ 0..=2 if confirm(s, i) => {
                let file = dir(s).join(["previous.ini", "before-trial.ini", "earlier.ini"][at]);
                restore_file(s, file);
            }
            at @ (3 | 4) => {
                leave(s);
                run_action(s, if at == 3 { Item::Import } else { Item::Export }, false);
            }
            _ => {}
        }
    }
}
/// The page of one profile.
fn mine_action(s: &mut State, i: usize) {
    let n = ui(s).slot;
    let (name, file) = (mine::name(s, n), slot(s, n));
    let said = match i {
        0 => match mine::load(s, &file) {
            Ok(done) => told(s, &name, &done),
            Err(why) => fmt("look.mine.broken", &[&why]),
        },
        1 => return history(s, true),
        2 | 4 if !confirm(s, i) => fmt(if i == 2 { "look.mine.overwrite_again" } else { "look.mine.delete_again" }, &[&name]),
        2 => match mine::overwrite(s, n) {
            Ok(rows) => fmt("look.mine.saved", &[&name, &rows]),
            Err(why) => why,
        },
        3 => {
            edit(s).typing = String::new();
            return open(s, PageId::Rename);
        }
        4 => match mine::delete(s, n) {
            Ok(()) => {
                open(s, PageId::Profiles);
                fmt("look.mine.deleted", &[&name])
            }
            Err(why) => why,
        },
        _ => return open(s, PageId::Profiles),
    };
    s.menu.note = Some(said);
}
/// What loading a profile did, with the rows' names.
fn told(s: &State, name: &str, done: &mine::Loaded) -> String {
    const NAMED: usize = 6;
    let names = |items: &[Item]| {
        let mut names: Vec<String> = items.iter().take(NAMED).map(|&item| label_of(s, item)).collect();
        if items.len() > NAMED {
            names.push(format!("+{}", items.len() - NAMED));
        }
        names.join(", ")
    };
    let mut said = fmt("look.mine.loaded", &[&name, &done.changed]);
    for (key, items) in [("look.mine.held", &done.held), ("look.mine.left", &done.left), ("look.mine.next", &done.next)] {
        if !items.is_empty() {
            said.push(' ');
            said.push_str(&fmt(key, &[&names(items)]));
        }
    }
    said
}
/// Opens the page of all profiles.
pub(in crate::panels::f1) fn my_profiles(s: &mut State) {
    open(s, PageId::Profiles);
}
/// Whether a name is being typed.
pub(in crate::panels::f1) fn types(s: &State) -> bool {
    ui(s).page == Some(PageId::Rename)
}
/// Words the player's input method has finished, for the name.
pub(super) fn typed(s: &mut State, text: &str) -> bool {
    for c in text.chars().filter(|c| !c.is_control()) {
        into_search(&mut edit(s).typing, c);
    }
    true
}
/// The letter a key puts in a name: the search's, but a large one stays large.
fn name_letter(vk: u8) -> Option<char> {
    let small = search_letter(vk)?;
    let own = if matches!(vk, 0x41..=0x5A | 0xBA..=0xC0 | 0xDB..=0xDF | 0xE2) { letter_typed(vk) } else { None };
    Some(own.filter(|c| c.is_alphanumeric()).unwrap_or(small))
}
pub(super) fn act(s: &mut State, a: u32) {
    let Some(page) = ui(s).page else { return };
    if a & BACK != 0 {
        match page {
            PageId::Rename => open(s, PageId::Mine),
            PageId::Mine => open(s, PageId::Profiles),
            PageId::Results if ui(s).results_tune.is_some() => back_to_tune(s),
            PageId::Plan | PageId::Results => open(s, PageId::Advisor),
            _ => leave(s),
        }
        return;
    }
    if page == PageId::Rename {
        let (n, name) = (ui(s).slot, ui(s).typing.clone());
        if a & CONFIRM != 0 && mine::rename(s, n, &name) {
            open(s, PageId::Mine);
        }
        return;
    }
    if a & (NEXT_PAGE | PREV_PAGE) != 0 {
        let i = PAGES.iter().position(|p| *p == page).unwrap_or(0);
        open(s, PAGES[(i + if a & NEXT_PAGE != 0 { 1 } else { 4 }) % 5]);
        return;
    }
    let len = entries(s, page).len();
    let i = ui(s).cursor.min(len - 1);
    if a & (UP | DOWN) != 0 {
        edit(s).cursor = (i + if a & UP != 0 { len - 1 } else { 1 }) % len;
        edit(s).armed = None;
        s.menu.note = None;
        return;
    }
    if page == PageId::Plan {
        plan_act(s, a, i);
        return;
    }
    if a & CONFIRM == 0
        && !(a & (LEFT | RIGHT) != 0
            && page == PageId::Home && i == 8)
    {
        return;
    }
    match page {
        PageId::Home => match i {
            0 => open(s, PageId::Advisor),
            1 | 2 => history(s, i == 1),
            3 => pin(s),
            4 => {
                if let Some(&x) = ui(s).initial.iter().find(|x| Some(x.0) == ui(s).origin) {
                    assign(s, &vec![x]);
                    s.menu.note = Some("Restored opening value".into())
                }
            }
            5 if confirm(s, i) => {
                let dest = ui(s)
                    .section
                    .iter()
                    .filter_map(|&i| match i {
                        Item::Opt(_) | Item::Start(_) => Some((i, 0)),
                        Item::Neural(k) => Some((i, neural::default_index(k))),
                        _ => None,
                    })
                    .collect();
                assign(s, &dest);
                s.menu.note = Some("Section reset. Ctrl + Z to undo.".into());
            }
            6 => open(s, PageId::Changes),
            7 => open(s, PageId::Profiles),
            8 => {
                let scale = ui(s).scale;
                let next = if a & LEFT != 0 {
                    if scale <= 80 { 125 } else { scale - 5 }
                } else if scale >= 125 {
                    80
                } else {
                    scale + 5
                };
                edit(s).scale = next;
                menu::set_value(s, "menu_scale", Some(&next.to_string()));
            }
            9 => {
                leave(s);
                enter_full_bar(s, false);
            }
            10 => leave(s),
            _ => {}
        },
        PageId::Advisor if i < GOALS.len() => {
            // The plan first: what the run tests, on which console profile, how long.
            let series_s = menu::series_s(s);
            let (rays, rr, res, nr) = choices_now(s);
            let u = edit(s);
            u.plan_goal = i;
            u.plan_s = series_s;
            u.plan_rt = rays;
            u.plan_rr = rr;
            u.plan_res = res;
            u.plan_nr = nr;
            u.replace = 5;
            open(s, PageId::Plan);
        }
        PageId::Advisor if i == 2 * GOALS.len() => {
            let rows = fs::read_to_string(last_file(s, false)).unwrap_or_default();
            read_results(s, &rows);
            open(s, PageId::Results);
        }
        PageId::Advisor if confirm(s, i) => {
            let i = i - GOALS.len();
            let dest = plan(s, i, 0);
            assign(s, &dest);
            leave(s);
            s.menu.note = Some(format!(
                "{} applied • Check restart indicators • Ctrl + Z to undo",
                GOALS[i]
            ));
        }
        PageId::Profiles => profile_action(s, i),
        PageId::Mine => mine_action(s, i),
        PageId::Changes => {
            if let Some(&x) = changes(s).get(i) {
                assign(s, &vec![x]);
                edit(s).cursor = 0;
            } else {
                leave(s)
            }
        }
        PageId::About => leave(s),
        PageId::Results if ui(s).results_tune.is_some() => {
            use crate::panels::f1::tune::{self, Kind};
            let kind = ui(s).results_tune.unwrap_or(Kind::Plain);
            let (save, back) = (tune_actions(kind) - 1, tune_actions(kind) + ui(s).results.len().max(1));
            match (kind, i) {
                (Kind::Restore, 0) => put_back_tune(s, 0),
                (Kind::Offer, 0) => tune::take_offer(s),
                (_, i) if i == save => tune::save_picture(s),
                (_, i) if i >= back => back_to_tune(s),
                _ => {}
            }
        }
        PageId::Results => {
            let n = ui(s).results.len().max(1);
            match (ui(s).results_slot, i.checked_sub(n)) {
                (Some(slot_n), Some(0)) => restore_file(s, slot(s, slot_n)),
                (_, Some(_)) => open(s, PageId::Advisor),
                _ => {}
            }
        }
        PageId::Tune => {
            let goals = crate::panels::f1::tune::goals(ui(s).tune_hz);
            match i.checked_sub(goals.len()) {
                None => {
                    let hand = ui(s).tune_hand;
                    if let Err(why) = crate::panels::f1::tune::begin(s, goals[i].1, hand) {
                        s.menu.note = Some(why);
                    }
                }
                Some(0) => edit(s).tune_hand = !ui(s).tune_hand,
                Some(1) => {
                    if let (_, Some(kind)) = last_tune(s) {
                        open(s, PageId::Results);
                        results_cursor(s, kind);
                    }
                }
                Some(2) if !ui(s).tune_back.is_empty() => put_back_tune(s, i),
                Some(_) => leave(s),
            }
        }
        _ => {}
    }
}
pub(super) fn click(s: &mut State, hit: dmenu::Hit) {
    match hit {
        dmenu::Hit::Tab(i) if i < PAGES.len() => open(s, PAGES[i]),
        dmenu::Hit::Row { row, .. } if row > 0 && row <= entries(s, ui(s).page.unwrap()).len() => {
            if ui(s).cursor != row - 1 {
                edit(s).armed = None;
            }
            edit(s).cursor = row - 1;
            act(s, CONFIRM);
        }
        dmenu::Hit::More => leave(s),
        _ => {}
    }
}
pub(super) fn launch(s: &mut State, advisor: bool) {
    open(
        s,
        if advisor {
            PageId::Advisor
        } else {
            PageId::Home
        },
    );
}
pub(super) fn decorate(s: &State, v: &mut View) {
    let u = ui(s);
    if let Some(r) = display::rates()
        && let Some(base) = u.baseline
        && base > 0.
        && r.fps > 0.
        && let Some(live) = &mut v.live
    {
        live.line = format!(
            "FPS  {:+.1}   {:.1} ms ({:+.1})",
            r.fps - base,
            1000. / r.fps,
            1000. / r.fps - 1000. / base
        );
    }
    let Some(page) = u.page else { return };
    decorate_page(s, v, page);
    // (These pages are written in English here.)
    v.help_title = said(&v.help_title);
    v.help_text = said(&v.help_text);
    v.tabs.iter_mut().for_each(|name| *name = said(name));
    v.options.iter_mut().for_each(|(name, _)| *name = said(name));
    for line in &mut v.lines {
        match line {
            Line::Heading(name) => *name = said(name),
            Line::Row { label, value, .. } => (*label, *value) = (said(label), said(value)),
        }
    }
}

fn decorate_page(s: &State, v: &mut View, page: PageId) {
    let u = ui(s);
    v.expert = false;
    // The tools are a page of their own, not the simple view: its title says so (Expert
    // stays as it was underneath; anth_iv, 12-17).
    v.title = upper(t("look.tab.tools"), v.chinese);
    v.graph.clear();
    let data = entries(s, page);
    let at = u.cursor.min(data.len() - 1);
    let tab = match page {
        PageId::Plan | PageId::Results | PageId::Tune => 1,
        _ => PAGES.iter().position(|p| *p == page).unwrap_or(2),
    };
    v.tabs = TITLES.iter().map(|t| t.to_string()).collect();
    v.tabs[2] = tr("look.mine.title").to_owned();
    v.tab = tab;
    v.help_title = data[at].0.clone();
    v.help_text=match page {
        PageId::Advisor=>format!("{}\n{}\n{}",u.gpu,[
            "Caps at 30 real FPS and disables frame generation; the best tier that holds 30 wins.",
            "Lower internal resolution and texture detail for throughput. Removes the FPS limit.",
            "Suggested from graphics memory and output size. Restores default texture detail.",
            "Native render scale and default texture detail. Disables generated frames.",
            "Keep your output resolution. Disable upscaling, neural rendering and generated frames.",
            "Remove the cap and disable generated frames. NVIDIA Reflex, which shortens the delay further, stays as you have it.",
            "Caps at 60 real FPS and disables frame generation; the best tier that holds 60 (never a frame under 30) wins."
        ][at % GOALS.len()], if at < GOALS.len() {
            tr("bench.advisor.run_help_native")
        } else if at == 2 * GOALS.len() {
            tr("bench.results.help")
        } else {
            "Apply now: sets this goal's settings without testing. Ctrl + Z undoes."
        }),
        PageId::Plan=>plan_help(s, at),
        // (The row's own words in full: the box beside it has room for some fifty letters, and a result's sentence is longer. Seen on the bench.)
        // (The row of the result has each setting that was changed below it too, and the one that puts them back what it would change.)
        PageId::Results if u.results_tune.is_some()=>match data[at].1.as_str() {
            "" if at == 0 && u.results_tune == Some(crate::panels::f1::tune::Kind::Restore) && !u.tune_back.is_empty() => u.tune_back.clone(),
            "" => tr("tune.card_stays").to_owned(),
            _ if u.results_tune.is_some_and(|kind| at == tune_actions(kind)) => crate::panels::f1::tune::whole(&u.results),
            whole => whole.to_owned(),
        },
        PageId::Results=>tr("bench.results.help").to_owned(),
        PageId::Tune=>match at.checked_sub(crate::panels::f1::tune::goals(u.tune_hz).len()) {
            Some(1) if !u.tune_last.is_empty() => u.tune_last.clone(),
            Some(2) if !u.tune_back.is_empty() => u.tune_back.clone(),
            _ => crate::panels::f1::tune::help(at, u.tune_hz),
        },
        PageId::Profiles=>tr("look.mine.about").to_owned(),
        PageId::Mine=>tr("look.mine.one_about").to_owned(),
        PageId::Changes=>"Opening values are shown. Select one to restore it without changing other settings.".into(),
        PageId::Rename=>tr("look.mine.rename_about").to_owned(),
        PageId::About=>format!("{}\nUse F1 to return to the game. F3 displays performance statistics.",u.result),
        PageId::Home if s.menu.look.pad => format!("{}\nHold L3 (left stick click) for fullscreen preview. Hold R3 (right stick click) to compare live graphics with the last edit. Undo and Redo are rows in this list. View goes back from these tools.",u.origin.map(|i|label_of(s,i)).unwrap_or_default()),
        PageId::Home=>format!("{}\nHold V for fullscreen preview. Hold B to compare live graphics with the last edit. Ctrl + Z / Y undoes or redoes graphics changes. T opens these tools.",u.origin.map(|i|label_of(s,i)).unwrap_or_default()),
    };
    v.options = match page {
        PageId::Advisor if at < 2 * GOALS.len() => plan(s, at % GOALS.len(), 0)
            .into_iter()
            .map(|x| (describe(s, x), false))
            .collect(),
        // What the run tests: every step with its values, best first.
        PageId::Plan => {
            let job = plan_job(s);
            let now = plan_rows(s, &job).get(at).copied();
            job.steps
                .iter()
                .enumerate()
                .map(|(i, st)| (format!("{}: {}", st.label, chain(st)), now == Some(PlanRow::Step(i))))
                .collect()
        }
        _ => vec![],
    };
    let heading = match page {
        PageId::Plan => tr("bench.plan.title").to_owned(),
        PageId::Results if u.results_tune.is_some() => tr("look.tune.label").to_owned(),
        PageId::Results => tr("bench.results.title").to_owned(),
        PageId::Tune => tr("look.tune.label").to_owned(),
        PageId::Mine | PageId::Rename => mine::name(s, u.slot),
        PageId::Profiles => tr("look.mine.title").to_owned(),
        _ => TITLES[tab].into(),
    };
    v.lines = vec![Line::Heading(heading)];
    for (label, value) in data {
        v.lines.push(Line::Row {
            label,
            value,
            values: vec![],
            control: Control::Choice,
            dim: false,
            pending: false,
        });
    }
    v.picked = at + 1;
    v.front.clear();
    v.explain.clear();
    v.bar = None;
    v.presets = None;
    v.quick = 0;
    v.choosing = None;
    v.top = None;
    v.search = None;
    v.kinds = vec![dmenu::RowKind::Action; v.lines.len()];
    v.tags = vec![vec![]; v.lines.len()];
    v.notes.clear();
    v.waiting = None;
    v.hover_tab = None;
}

pub(in crate::panels::f1) fn shortcuts(s: &mut State, keys: &[u8], fresh: &[u8]) -> bool {
    if ui(s).hidden {
        if !keys.contains(&0x56) && !keys.contains(&0x42) {
            if let Some(snap) = edit(s).preview.take() {
                temporary(s, &snap);
            }
            edit(s).hidden = false;
            mouse::clear_menu_clicks();
            show(s);
        }
        return true;
    }
    if s.menu.look.search.is_some()
        || s.menu.look.open.is_some()
        || s.menu.look.choosing.is_some()
        || s.menu.look.ask_reset
        || s.menu.look.ask_stay.is_some()
        || tools::list_open()
    {
        return false;
    }
    if ui(s).page == Some(PageId::Rename) {
        for &k in fresh {
            match k {
                13 => act(s, CONFIRM),
                27 => act(s, BACK),
                8 => {
                    edit(s).typing.pop();
                }
                _ => {
                    if let Some(c) = name_letter(k) {
                        into_search(&mut edit(s).typing, c);
                    }
                }
            }
        }
        if !fresh.is_empty() {
            show(s);
        }
        return !keys.is_empty() || !fresh.is_empty();
    }
    if fresh.contains(&0x54) {
        if active(s) {
            leave(s)
        } else {
            launch(s, false)
        }
    } else if active(s) {
        return false;
    } else if keys.iter().any(|k| matches!(k, 17 | 162 | 163))
        && (fresh.contains(&90) || fresh.contains(&89))
    {
        history(s, fresh.contains(&90));
    } else if fresh.contains(&80) {
        launch(s, false);
        leave(s);
        pin(s);
    } else if fresh.contains(&86) || fresh.contains(&66) {
        if fresh.contains(&66)
            && let Some(old) = ui(s).undo.last()
        {
            let live:Snapshot=old.iter().copied().filter(|&(i,_)|matches!(i,Item::Opt(o) if matches!(s.opts[o].when(s.live),When::Now))).collect();
            let current = snapshot(s);
            edit(s).preview = Some(
                current
                    .into_iter()
                    .filter(|(i, _)| live.iter().any(|x| x.0 == *i))
                    .collect(),
            );
            temporary(s, &live);
        }
        edit(s).hidden = true;
        crate::panels::f1::base::gpu::overlay::hide();
        return true;
    } else {
        return false;
    }
    show(s);
    true
}
fn backup(s: &State) {
    if !s.path.is_file() {
        return;
    }
    let original = dir(s).join("previous.ini");
    let data = profile(s);
    if let Ok(old) = fs::read_to_string(&original) {
        if old == data {
            return;
        }
        if write(s, dir(s).join("earlier.ini"), &old).is_err() {
            return;
        }
    }
    if let Err(e) = write(s, original, &data) {
        tracing::warn!("F1 backup unavailable: {e}");
    }
}
