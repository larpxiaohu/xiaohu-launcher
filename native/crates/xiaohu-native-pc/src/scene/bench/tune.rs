//! "Tune my PC" (F1): a short search for the best-looking settings that reach a frame rate on this PC. One start of the benchmark, at the first of its
//! places, in the copy of the player's saves as every run of it.
//!
//! It begins from what the player has. Two equal rounds say how far two measures of the same thing are apart here: a set that is better by no more than
//! that is not better, and is put back. One round with fewer pixels says whether the card is the limit or the processor: where the processor is, nothing
//! that only the card has to do with (the size that is drawn, the textures) is lowered, and the result says so. Then one thing after the other goes a step
//! down, what costs the picture least first, until the goal is reached or nothing is left; what was picked is measured once more.
//!
//! Every value here can be changed while the game runs, so there is one start and no more. Nothing is ever turned on: each step is a lower value of a
//! setting that this PC shows and that no variable holds, so it is the same on a GeForce, a Radeon and an Arc. Nothing is written but the results, into the
//! copy: the player's settings are changed by F1 once the game is theirs again (`panels/f1/tune.rs`).
use std::path::Path;
use std::time::Duration;

use super::super::Step;
use super::{BETWEEN, Bench, Measure, TRAVELS, Told};

pub(crate) mod knows;

/// After a change, before it is measured (a new size of the picture counts up to 2.5 s after it is set: `settings::GATHERED_FOR`); how long a round is;
/// the check of what was picked.
const SETTLES: u128 = 5_000;
const MEASURES: u128 = 8_000;
const CHECKS: u128 = 12_000;
/// The two equal rounds of the player's settings are longer: everything after them is held against them.
const BASE: u128 = 10_000;
/// A round is looked at in so many parts of equal length, and the middle one of their frame rates counts ([`steady`]): a second in which the street
/// filled up, a file was read or another program worked is one part among them, and is not the middle one.
const PARTS: usize = 8;
/// Before the first round: the place has only just been reached, and for some seconds more of it is loaded. (On the bench the first round had 46.7
/// frames a second after 5 s and the second, of the same settings, 57.9.)
const WARMS: u128 = 12_000;
/// The most steps down it tries.
const MOST_TRIES: usize = 6;
/// A round with lower settings that is slower by so much than the one before it, or two equal rounds so far apart twice over: the frame rate moves by
/// itself (another program at work, or the street filling up), and the numbers are rough. (On the bench, beside other work, the same settings at the
/// same place had 51, 60 and 69 frames a second in three runs, and a shorter view was once 9 hundredths slower than the full one.)
const UNSTEADY: f32 = 0.08;
/// With fewer pixels the frames are to be so many more before the card is called the limit. (On the bench the round with 44 hundredths fewer pixels
/// had 4 to 13 hundredths more frames at 2560x1440 with rays, and 10 at 1280x720 on six processors, where the processor was to be the limit: a small
/// gain says little, and between it and none at all nothing is said.)
const CARD_GAINS: f32 = 0.08;
/// Two equal rounds are taken for so far apart at the least.
const LEAST_NOISE: f32 = 0.02;
/// From the end of the first round on, no round begins that would not be over, with the check behind it, within so many milliseconds. (The steps have 139 s
/// at the most, and had about a second more for each round on the bench. Where new pipelines are made after every change, a round waits up to half a
/// minute more: such a PC gets fewer tries, and the player the minutes they were told.)
const AT_MOST: u128 = 150_000;
/// What a start of the game takes, about: there is one into the run and one back.
const START: u128 = 60_000;
/// The slowest hundredth of the frames is to reach so much of the goal. (It was 0.8: on the bench 69 frames a second with a 1% low of 44 then
/// missed the goal of 60, and the picture went from Quality to Performance for a 1% low of 48. Nobody who asks for 60 wants that.)
const LOW: f32 = 0.7;

/// The 1% low a goal asks for, in frames a second: for the card to say.
pub(crate) fn low_of(goal: u32) -> u32 {
    (LOW * goal as f32).round() as u32
}
/// The fewest pixels the look at the limit is made with, and the lowest the search goes.
const PROBE: (&str, &str, f64) = ("upscaler_mode", "performance", 0.5);

/// What one of them takes work off.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Limit {
    Card,
    Processor,
}

/// Something that is lowered: the settings it is, its values from the best picture down, and what a step down costs the picture.
struct Lever {
    keys: &'static [&'static str],
    relieves: Limit,
    weight: f32,
    /// A value's text and its number.
    steps: &'static [(&'static str, f64)],
    /// A larger number is the better picture.
    more_is_better: bool,
}

/// What costs the picture least is first. (The weights are those of the benchmark's own steps.)
static LEVERS: [Lever; 4] = [
    Lever { keys: &["crowd_density", "traffic_density"], relieves: Limit::Processor, weight: 0.6, steps: &[("65%", 0.65), ("40%", 0.40)], more_is_better: true },
    Lever { keys: &["draw_distance"], relieves: Limit::Processor, weight: 0.7, steps: &[("80%", 0.80), ("60%", 0.60)], more_is_better: true },
    Lever { keys: &["texture_detail"], relieves: Limit::Card, weight: 0.8, steps: &[("1 level down", 1.0), ("2 levels down", 2.0)], more_is_better: false },
    Lever { keys: &["upscaler_mode"], relieves: Limit::Card, weight: 1.0, steps: &[("quality", 2.0 / 3.0), ("balanced", 0.58), PROBE_STEP], more_is_better: true },
];
const PROBE_STEP: (&str, f64) = (PROBE.1, PROBE.2);

/// What the player has of one setting.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Own {
    /// Its number now; none: nobody knows it, so nobody knows what is lower.
    pub(crate) value: Option<f64>,
    /// The word that makes it what it was again.
    pub(crate) back: String,
    /// The player chose it.
    pub(crate) by_hand: bool,
    /// A variable from outside holds it.
    pub(crate) held: bool,
}

/// Whether a setting changes anything with the upscaler that is chosen, on the card that draws. (The menu shows these three on every PC.) `upscaler`: its
/// number in the settings (0: the title's own, 1: DLSS, 2: FSR; none: the best there is).
fn counts_here(key: &str, upscaler: Option<f64>, nvidia: bool) -> bool {
    match key {
        // (With the title's own chosen by name the size goes by another row. One that only stands in for DLSS or FSR goes by this one:
        // `render/upscaler.rs`, `drawn_for`. Tried all the same, the look at the limit would find no more frames with "fewer pixels" and call the
        // processor the limit, on any PC.)
        "upscaler_mode" => upscaler != Some(0.0),
        // (Both are DLSS's. On another maker's card, and beside FSR, a step of theirs is a round for nothing.)
        "dlss_preset" | "ray_reconstruction" => nvidia && !matches!(upscaler, Some(0.0 | 2.0)),
        _ => true,
    }
}

/// What this PC's settings say of one: none where it is not shown here, or changes nothing ([`counts_here`]).
pub(crate) fn own(key: &str) -> Option<Own> {
    let all = crate::settings::shown();
    let is = all.iter().find(|is| is.def.key == key)?;
    let number_of = |is: &crate::settings::Shown, text: &str| {
        let named = is.def.choices.iter().find(|c| c.text.eq_ignore_ascii_case(text.trim())).map(|c| c.value);
        named.or_else(|| text.trim().strip_suffix('%').and_then(|n| n.trim().parse::<f64>().ok()).map(|n| n / 100.0)).or_else(|| text.trim().parse().ok())
    };
    let upscaler = all.iter().find(|is| is.def.key == "upscaler").and_then(|is| {
        let said = is.fixed.as_ref().map(|(text, _)| text.as_str()).or_else(|| is.pick.map(|i| is.def.choices[i].text)).or(is.classic.as_deref())?;
        number_of(is, said)
    });
    if !counts_here(key, upscaler, crate::panels::nvidia_draws()) {
        return None;
    }
    let number = |text: &str| number_of(is, text);
    let value = match is.pick {
        Some(i) => Some(is.def.choices[i].value),
        None => is.classic.as_deref().and_then(number).or_else(|| number(&is.usual)),
    };
    let back = is.pick.map_or("default", |i| is.def.choices[i].text).to_owned();
    Some(Own { value, back, by_hand: is.pick.is_some(), held: is.fixed.is_some() })
}

/// The settings it would lower but for the player's own choice of them, by their keys: what "Also change what I chose myself" is about. (What a variable
/// holds, "60 fps" among them, stays with the tick too.)
pub(crate) fn by_hand(own: impl Fn(&str) -> Option<Own>) -> Vec<&'static str> {
    LEVERS.iter().flat_map(|lever| lever.keys).copied().filter(|key| own(key).is_some_and(|own| own.by_hand && !own.held)).collect()
}

/// How long all of it takes at the most, in minutes: the two starts, the way there and every round.
pub(crate) fn minutes() -> u32 {
    let round = BETWEEN + SETTLES + MEASURES;
    // (A check that is made again takes the place of a try and lasts as long as the rounds at the beginning; there are two at the most.)
    let run = TRAVELS + (WARMS - SETTLES) + 4 * (BASE - MEASURES) + (3 + MOST_TRIES as u128) * round + BETWEEN + SETTLES + CHECKS;
    (2 * START + run).div_ceil(60_000) as u32
}

/// What a round measured, and what the game had of the card's memory then and might have had (bytes).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Round {
    m: Measure,
    /// The frames a second of the round's middle part ([`steady`]): what one round is held against another by.
    steady: f32,
    memory: Option<[u64; 2]>,
}

/// How many frames a round had, and how many of them took more than twice as long as the middle one: what a player feels as a hitch.
fn hitches(times: &[f32]) -> [usize; 2] {
    let mut sorted: Vec<f32> = times.iter().copied().filter(|t| t.is_finite() && *t > 0.0).collect();
    sorted.sort_unstable_by(f32::total_cmp);
    let Some(&middle) = sorted.get(sorted.len() / 2) else { return [0; 2] };
    [sorted.len(), sorted.len() - sorted.partition_point(|&t| t <= 2.0 * middle)]
}

impl Round {
    /// The slowest hundredth of its frames, in frames a second.
    fn low(&self) -> f32 {
        1000.0 / self.m.p99
    }

    /// What the player's list says of it.
    fn both(&self) -> [f32; 2] {
        [self.steady, self.low()]
    }
}

/// In [`Went::what`]: as the player had it.
pub(crate) const OWN: &str = "own";

/// One change that was measured: for the player's list of what each brought. It came on top of those that were kept before it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Went {
    /// The settings that were changed together: the key, the value before ([`OWN`]: the player's) and the value that was tried.
    pub(crate) what: Vec<[String; 3]>,
    /// The frames a second and the slowest hundredth, as frames a second too, before it and with it.
    pub(crate) from: [f32; 2],
    pub(crate) to: [f32; 2],
    /// It was kept.
    pub(crate) took: bool,
}

impl Went {
    /// In the results: `step kept 50.00 41.00 52.00 43.00 = crowd_density:own>65%;traffic_density:own>65%`.
    fn line(&self) -> String {
        let what: Vec<String> = self.what.iter().map(|[key, from, to]| format!("{key}:{from}>{to}")).collect();
        let ([a, b], [c, d]) = (self.from, self.to);
        format!("step {} {a:.2} {b:.2} {c:.2} {d:.2} = {}\n", if self.took { "kept" } else { "back" }, what.join(";"))
    }

    /// The same read, behind `step `.
    fn parse(text: &str) -> Option<Went> {
        let (numbers, what) = text.split_once(" = ")?;
        let (took, numbers) = numbers.split_once(' ')?;
        let numbers: Vec<f32> = numbers.split_whitespace().filter_map(|n| n.parse().ok()).filter(|n: &f32| n.is_finite() && *n > 0.0).collect();
        let [a, b, c, d] = numbers[..] else { return None };
        let one = |text: &str| {
            let (key, values) = text.split_once(':')?;
            let (from, to) = values.split_once('>')?;
            Some([key, from, to].map(|word| word.trim().to_owned()))
        };
        Some(Went { what: what.split(';').map(one).collect::<Option<_>>()?, from: [a, b], to: [c, d], took: took == "kept" })
    }
}

/// The frame rate of the middle one of a round's [`PARTS`] parts of equal length (between the two middle ones). Long frames, and a second that was
/// slower or faster than the others, do not move it as they move the mean. (`times`: how long each frame took, in milliseconds, in their order.)
fn steady(times: &[f32]) -> Option<f32> {
    let whole: f32 = times.iter().filter(|t| t.is_finite() && **t > 0.0).sum();
    if whole <= 0.0 {
        return None;
    }
    let (mut frames, mut long, mut begun) = ([0u32; PARTS], [0f32; PARTS], 0f32);
    for &t in times.iter().filter(|t| t.is_finite() && **t > 0.0) {
        // (A frame counts where it began.)
        let part = ((begun / whole * PARTS as f32) as usize).min(PARTS - 1);
        frames[part] += 1;
        long[part] += t;
        begun += t;
    }
    let mut rates: Vec<f32> = frames.iter().zip(long).filter(|(_, long)| *long > 0.0).map(|(&frames, long)| 1000.0 * frames as f32 / long).collect();
    rates.sort_unstable_by(f32::total_cmp);
    let n = rates.len();
    (n > 0).then(|| (rates[(n - 1) / 2] + rates[n / 2]) / 2.0)
}

/// The middle one of some frame rates (between the two middle ones).
fn middle(rates: &[f32]) -> Option<f32> {
    let mut sorted = rates.to_vec();
    sorted.sort_unstable_by(f32::total_cmp);
    let n = sorted.len();
    (n > 0).then(|| (sorted[(n - 1) / 2] + sorted[n / 2]) / 2.0)
}

/// One lever as this run has it: the steps that are lower than what the player has, and how many of them count.
struct Has {
    lever: &'static Lever,
    steps: Vec<(&'static str, f64)>,
    /// The words that make its settings what they were.
    back: Vec<String>,
    taken: usize,
    /// How many the game has now: one more while a step is tried.
    set: usize,
    /// A step of it was no better: no further one is tried.
    over: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Rounds,
    Search,
    Check,
}

pub(crate) struct Tune {
    goal: u32,
    has: Vec<Has>,
    /// Left as they are, since the player chose them: their keys.
    kept: Vec<&'static str>,
    /// Left as they are, since a variable holds them (F1's "60 fps" does): their keys.
    held: Vec<&'static str>,
    /// How long ago the first round ended ([`AT_MOST`]).
    lasts: Duration,
    /// The look at the limit can be made, and what the size is set back to after it.
    probe: Option<String>,
    phase: Phase,
    rounds: [Option<Round>; 2],
    probed: Option<Round>,
    tried: Option<Round>,
    checked: Option<Round>,
    /// The levers that are measured now, and how many steps of each: one, or two at once ([`Tune::pair`]).
    trying: Vec<(usize, usize)>,
    /// How many rounds the tries took, those among them that were a check made again, and the pairs; what was tried last.
    spent: usize,
    checks: usize,
    pairs: usize,
    tried_last: Vec<usize>,
    /// The size the player has, and whether the one that will do was looked for already ([`Tune::jump`]).
    size: Option<f64>,
    jumped: bool,
    /// What was tried: the lever, its step, the frames a second, and whether it was taken.
    tries: Vec<(usize, usize, f32, bool)>,
    /// What each step that was taken changed: the levers it was of (two, where two went at once), the frames a second before it and with it.
    won: Vec<(Vec<usize>, f32, f32)>,
    /// Every change that was measured, for the player's list. And one behind a check, which the next check measures: what it is, and what was before it.
    went: Vec<Went>,
    goes: Option<(Vec<[String; 3]>, [f32; 2])>,
    /// The slowest hundredth of each round in `same`, in frames a second, and how far those of the two equal rounds were apart, in hundredths.
    lows: Vec<f32>,
    low_spread: f32,
    /// Of all rounds: how many frames, and how many of them hitched ([`hitches`]).
    frames: [usize; 2],
    before: Option<Round>,
    now: Option<Round>,
    noise: f32,
    limit: Option<Limit>,
    /// The frame rate moved by itself while it was measured ([`UNSTEADY`]).
    unsteady: bool,
    /// The rounds of the settings that count now, by their steady frame rates: the two equal ones, and every step that was put back. (Lower settings
    /// never cost frames: a step that gave none was a round of what counts, as far as anybody can tell. Their middle one goes with the street as it
    /// fills and empties, where the first two alone would stand still.)
    same: Vec<f32>,
    /// What is on of [`knows`], and what it has: what the two equal rounds knew besides their frames, what the last round did, what holds the
    /// frames by that, and whether generated pictures may be offered.
    parts: knows::Parts,
    base: Vec<knows::Signs>,
    last: Option<knows::Signs>,
    cause: Option<knows::Cause>,
    /// Milliseconds the card works for a frame with what counts now.
    card_ms: Option<f32>,
    offers_generated: bool,
}

impl Tune {
    /// `goal`: frames a second. `hand`: what the player chose may be lowered too. `own`: what the player has of a setting.
    #[cfg(test)]
    pub(crate) fn new(goal: u32, hand: bool, own: impl Fn(&str) -> Option<Own>) -> Tune {
        Tune::of(goal, hand, own, knows::Parts::default())
    }

    /// The same, with the parts of [`knows`] that are on.
    pub(crate) fn of(goal: u32, hand: bool, own: impl Fn(&str) -> Option<Own>, parts: knows::Parts) -> Tune {
        let (mut has, mut kept, mut held) = (Vec::new(), Vec::new(), Vec::new());
        let more: &'static [Lever] = if parts.steps { &knows::MORE } else { &[] };
        for lever in LEVERS.iter().chain(more) {
            let owns: Vec<Option<Own>> = lever.keys.iter().map(|key| own(key)).collect();
            // (One that is not shown here, or whose value nobody knows, is not for this PC.)
            let Some(owns) = owns.into_iter().collect::<Option<Vec<Own>>>() else { continue };
            let Some(values) = owns.iter().map(|own| own.value).collect::<Option<Vec<f64>>>() else { continue };
            // (Of two that go together the lower one says where it begins: none of them is ever raised.)
            let (first, lowest): (f64, fn(f64, f64) -> f64) = if lever.more_is_better { (f64::INFINITY, f64::min) } else { (f64::NEG_INFINITY, f64::max) };
            let from = values.iter().copied().fold(first, lowest);
            let lower = |&&(_, value): &&(&str, f64)| if lever.more_is_better { value < from - 1e-4 } else { value > from + 1e-4 };
            let steps: Vec<_> = lever.steps.iter().filter(lower).copied().collect();
            if steps.is_empty() {
                continue;
            }
            if owns.iter().any(|own| own.held || (own.by_hand && !hand)) {
                held.extend(lever.keys.iter().zip(&owns).filter(|(_, own)| own.held).map(|(key, _)| *key));
                kept.extend(lever.keys.iter().zip(&owns).filter(|(_, own)| own.by_hand && !own.held).map(|(key, _)| *key));
                continue;
            }
            has.push(Has { lever, steps, back: owns.into_iter().map(|own| own.back).collect(), taken: 0, set: 0, over: false });
        }
        // (With fewer pixels than the player has, where nothing holds the size: else nobody can tell which of the two the limit is.)
        let probe = own(PROBE.0).filter(|own| !own.held && own.value.is_some_and(|value| value > PROBE.2 + 1e-4)).map(|own| own.back);
        let size = own(PROBE.0).and_then(|own| own.value);
        // (Asked here, of the player's own settings: the run itself has them off.)
        let offers_generated = knows::offers_generated(parts, false, f32::INFINITY, own("frame_generation").as_ref());
        Tune { goal, has, kept, held, lasts: Duration::ZERO, probe, phase: Phase::Rounds, rounds: [None; 2], probed: None, tried: None, checked: None, trying: Vec::new(), spent: 0, checks: 0, pairs: 0, tried_last: Vec::new(), size, jumped: false, tries: Vec::new(), won: Vec::new(), went: Vec::new(), goes: None, lows: Vec::new(), low_spread: 0.0, frames: [0; 2], before: None, now: None, noise: LEAST_NOISE, limit: None, unsteady: false, same: Vec::new(), parts, base: Vec::new(), last: None, cause: None, card_ms: None, offers_generated }
    }

    /// Whether a measure reaches the goal: the frames a second, and the slowest hundredth near them. (Two hundredths are noise.)
    fn passes(&self, m: &Measure) -> bool {
        const SLACK: f32 = 1.02;
        let goal = self.goal as f32;
        m.fps * SLACK >= goal && m.p99 <= SLACK * 1000.0 / (LOW * goal)
    }

    /// How long ago the first round ended.
    pub(super) fn lasts(&mut self, lasts: Duration) {
        self.lasts = lasts;
    }

    /// Whether there is time for a round of so many milliseconds, and for `then` behind it.
    fn has_time(&self, round: u128, then: u128) -> bool {
        self.lasts.as_millis() + BETWEEN + SETTLES + round + then <= AT_MOST
    }

    /// Whether the card's memory will be short in play with what counts now ([`knows::short_by`]); none: that part is off, or nobody knows the memory.
    fn short(&self) -> Option<bool> {
        let memory = self.now.filter(|_| self.parts.margin)?.memory?;
        Some(knows::short_by(Some(memory)) > 0)
    }

    /// What the round that was just taken knew besides its frames: behind every [`Tune::takes`].
    pub(super) fn knows(&mut self, name: &str, signs: knows::Signs) {
        if matches!(name, "a" | "b") {
            self.base.push(signs);
        }
        self.last = Some(signs);
    }

    /// Has the game take so many steps of each lever: what the player has where none is. Only what is another value than now is set: a size of the
    /// picture that is set again, to what it is, has all pictures made anew all the same.
    fn sets(&mut self, want: &[usize]) -> Vec<Step> {
        let mut sets = Vec::new();
        for (has, &want) in self.has.iter_mut().zip(want) {
            if has.set == want {
                continue;
            }
            has.set = want;
            for (key, back) in has.lever.keys.iter().zip(&has.back) {
                let value = want.checked_sub(1).map_or(back.as_str(), |step| has.steps[step].0);
                sets.push(Step::Set((*key).into(), value.into()));
            }
        }
        sets
    }

    fn taken(&self) -> Vec<usize> {
        self.has.iter().map(|has| has.taken).collect()
    }

    /// How many rounds there are at the most, and what the player reads before the `nth`.
    fn told(&self, nth: usize, tries: Vec<(&'static str, &'static str)>, checks: bool) -> Step {
        let of = 2 + usize::from(self.probe.is_some()) + MOST_TRIES + 1;
        let left = of.saturating_sub(nth.saturating_sub(1)) as u128;
        Step::Tell(Told { nth, of, tries, checks, mods: None, left_ms: left * (BETWEEN + SETTLES + MEASURES) + START })
    }

    /// The steps up to where it first decides: the two equal rounds, and the look at the limit.
    pub(super) fn steps(&self) -> Vec<Step> {
        let mut steps = vec![Bench::go(0), Step::Ready(120_000)];
        steps.extend([self.told(1, Vec::new(), false), Step::Wait(WARMS), Step::Measure("a".into(), BASE)]);
        steps.extend([self.told(2, Vec::new(), false), Step::Wait(SETTLES / 2), Step::Measure("b".into(), BASE)]);
        if let Some(back) = &self.probe {
            steps.extend([self.told(3, vec![(PROBE.0, PROBE.1)], false), Step::Set(PROBE.0.into(), PROBE.1.into()), Step::Ready(30_000), Step::Wait(SETTLES)]);
            steps.extend([Step::Measure("probe".into(), MEASURES), Step::Set(PROBE.0.into(), back.clone())]);
        }
        steps.push(Step::Decide);
        steps
    }

    /// The frames of one round. `memory`: what the game has of the card's memory now, and may have.
    pub(super) fn takes(&mut self, name: &str, times: &[f32], memory: Option<[u64; 2]>) {
        let round = Measure::of(times).zip(steady(times)).map(|(m, steady)| Round { m, steady, memory });
        let [all, hitched] = hitches(times);
        self.frames = [self.frames[0] + all, self.frames[1] + hitched];
        match name {
            "a" => self.rounds[0] = round,
            "b" => self.rounds[1] = round,
            "probe" => self.probed = round,
            "try" => self.tried = round,
            _ => self.checked = round,
        }
    }

    /// What the next step of a lever costs the picture, with what [`knows`] adds to it; none: it may not go, or there is none. `over`: also one whose
    /// last step was no better.
    fn costs(&self, i: usize, over: bool) -> Option<f32> {
        let has = &self.has[i];
        let in_the_way = knows::in_the_way(self.card_ms, self.goal as f32);
        // (With none of its parts on, nought for every one.)
        let add = knows::turn(has.lever, self.parts, self.cause, self.short(), in_the_way)?;
        // (A step that is for memory which runs out goes whatever holds the frames.)
        let helps = add < 0.0 || self.limit != Some(Limit::Processor) || has.lever.relieves == Limit::Processor;
        (helps && (over || !has.over) && has.taken < has.steps.len()).then(|| has.lever.weight * (has.taken + 1) as f32 + add)
    }

    fn cheapest(&self, costs: impl Fn(usize) -> Option<f32>) -> Option<usize> {
        let all = (0..self.has.len()).filter_map(|i| costs(i).map(|cost| (i, cost)));
        all.min_by(|a, b| a.1.total_cmp(&b.1)).map(|(i, _)| i)
    }

    /// The lever whose next step costs the picture least, of those that may go on.
    fn next(&self) -> Option<usize> {
        self.cheapest(|i| self.costs(i, false))
    }

    /// Two levers at once, where no single step is left: one for the card and one for the processor, or the two that cost least where only one side may
    /// go. (Where both are near the limit each step alone gains one to three hundredths, which is what two equal rounds differ by, and is put back.)
    fn pair(&self) -> Option<[usize; 2]> {
        // (Textures win no frames.)
        let costs = |i: usize| self.costs(i, true).filter(|_| !knows::for_memory(self.has[i].lever));
        let of = |side| self.cheapest(|i| costs(i).filter(|_| self.has[i].lever.relieves == side));
        if let (Some(one), Some(other)) = (of(Limit::Processor), of(Limit::Card)) {
            return Some([one, other]);
        }
        let first = self.cheapest(costs)?;
        Some([first, self.cheapest(|i| costs(i).filter(|_| i != first))?])
    }

    /// The size that will do, as the look at the limit has measured it: the lever, and how many of its steps. Where the card is the limit, a frame takes
    /// what it took with the fewest pixels, and for the pixels above that a part of what they cost then. The largest size whose frames reach the goal by
    /// that, or the smallest there is. None: it was looked for before, or the card is not the limit.
    fn jump(&self) -> Option<(usize, usize)> {
        let (before, now, probed, own) = (self.before?, self.now?, self.probed?, self.size?);
        if self.jumped || self.limit != Some(Limit::Card) || probed.steady <= before.steady || own <= PROBE.2 + 1e-4 {
            return None;
        }
        let i = self.has.iter().position(|has| has.lever.keys == [PROBE.0] && !has.over && has.taken < has.steps.len())?;
        // (What costs the picture less than any size and is for the card goes before it: the DLSS model, far shadows.)
        if self.parts.steps && self.next().is_some_and(|next| !knows::for_memory(self.has[next].lever) && self.has[next].lever.relieves == Limit::Card && self.has[next].lever.weight < self.has[i].lever.weight) {
            return None;
        }
        let (least, all) = (1000.0 / probed.steady, 1000.0 / before.steady);
        let pixels = |size: f64| ((size * size - PROBE.2 * PROBE.2) / (own * own - PROBE.2 * PROBE.2)) as f32;
        let reaches = |&(_, size): &(&str, f64)| {
            let part = (least + (all - least) * pixels(size)) / all;
            self.passes(&Measure { fps: now.steady / part, p99: now.m.p99 * part, worst: now.m.worst })
        };
        let steps = &self.has[i].steps;
        let to = steps.iter().position(reaches).map_or(steps.len(), |at| at + 1);
        (to > self.has[i].taken).then_some((i, to))
    }

    /// What is measured next: levers, and how many steps of each. Nothing: the search is at its end.
    fn chooses(&mut self) -> Vec<(usize, usize)> {
        if self.spent >= MOST_TRIES || !self.has_time(MEASURES, BETWEEN + SETTLES + CHECKS) {
            return Vec::new();
        }
        let single = self.next();
        // (What reaches the goal and will not have the memory for it in play is not there yet, while a step is left that frees some.)
        let frees = single.filter(|&i| self.short() == Some(true) && knows::for_memory(self.has[i].lever));
        if frees.is_none() && self.now.is_some_and(|now| self.passes(&now.m)) {
            return Vec::new();
        }
        if frees.is_none() && self.parts.reach && let Some(to) = self.jump() {
            self.jumped = true;
            return vec![to];
        }
        if let Some(i) = single {
            return vec![(i, self.has[i].taken + 1)];
        }
        const MOST_PAIRS: usize = 2;
        // (A pair that gave nothing is not measured once more: nothing else was changed since.)
        let in_vain = |pair: &[usize; 2]| self.tried_last == *pair && self.tries.last().is_some_and(|(.., took)| !took);
        if self.parts.reach && self.pairs < MOST_PAIRS && let Some(pair) = self.pair().filter(|pair| !in_vain(pair)) {
            self.pairs += 1;
            return pair.map(|i| (i, self.has[i].taken + 1)).to_vec();
        }
        Vec::new()
    }

    /// The check of what counts now, which lasts so long.
    fn checks(&mut self, lasts: u128) -> Vec<Step> {
        self.phase = Phase::Check;
        let taken = self.taken();
        let mut steps = self.sets(&taken);
        let nth = 3 + usize::from(self.probe.is_some()) + self.spent;
        steps.extend([self.told(nth, Vec::new(), true), Step::Ready(30_000), Step::Wait(SETTLES), Step::Measure("check".into(), lasts), Step::Decide]);
        steps
    }

    /// What these levers have now and would have with so many steps, for the player's list ([`Went::what`]).
    fn what(&self, next: &[(usize, usize)]) -> Vec<[String; 3]> {
        let of = |i: usize, steps: usize| steps.checked_sub(1).map_or(OWN, |step| self.has[i].steps[step].0).to_owned();
        next.iter().flat_map(|&(i, to)| self.has[i].lever.keys.iter().map(move |key| [(*key).to_owned(), of(i, self.has[i].taken), of(i, to)])).collect()
    }

    /// The check says that the goal is missed, though the round that picked the set had reached it: one step more, and the check once more. (In a quarter
    /// of the paper PCs' runs that gave up, a lucky round had ended the search: `tune/paper.rs`.)
    fn goes_on(&mut self) -> Option<Vec<Step>> {
        const MOST_CHECKS: usize = 2;
        // (The step behind the check before this one was measured by this one.)
        if let (true, Some(checked), Some(tried)) = (self.checks > 0, self.checked, self.tries.last_mut()) {
            self.won.push((vec![tried.0], tried.2, checked.steady));
            tried.2 = checked.steady;
        }
        if let (Some(checked), Some((what, from))) = (self.checked, self.goes.take()) {
            self.went.push(Went { what, from, to: checked.both(), took: true });
        }
        let checked = self.checked.filter(|_| self.parts.reach && self.checks < MOST_CHECKS && self.spent < MOST_TRIES && self.has_time(BASE, 0))?;
        if self.passes(&checked.m) {
            return None;
        }
        self.now = Some(checked);
        self.card_ms = self.last.and_then(|signs| signs.card_ms).or(self.card_ms);
        // (What was tried last may go on: that it gave nothing, or enough, was one round's word. Textures win no frames: only where memory is short.)
        let wins = |i: usize| !knows::for_memory(self.has[i].lever) || self.short() == Some(true);
        let i = self.cheapest(|i| self.costs(i, self.tried_last.contains(&i)).filter(|_| wins(i)))?;
        self.tries.push((i, self.has[i].taken, checked.steady, true));
        self.goes = Some((self.what(&[(i, self.has[i].taken + 1)]), checked.both()));
        self.has[i].taken += 1;
        (self.spent, self.checks, self.tried_last) = (self.spent + 1, self.checks + 1, vec![i]);
        Some(self.checks(BASE))
    }

    /// A round was measured: what is measured next, or nothing, and the results are written to `file`.
    pub(super) fn decide(&mut self, file: &Path) -> Result<Vec<Step>, String> {
        match self.phase {
            Phase::Rounds => {
                let (Some(a), Some(b)) = (self.rounds[0], self.rounds[1]) else { return Err("the tuning has too few frames of the player's settings".into()) };
                let mean = |x: f32, y: f32| (x + y) / 2.0;
                let m = Measure { fps: mean(a.m.fps, b.m.fps), p99: mean(a.m.p99, b.m.p99), worst: a.m.worst.max(b.m.worst) };
                let steady = mean(a.steady, b.steady);
                self.noise = ((a.steady - b.steady).abs() / steady).max(LEAST_NOISE);
                self.unsteady = self.noise > 2.0 * UNSTEADY || self.probed.is_some_and(|probed| probed.steady < steady * (1.0 - UNSTEADY.max(2.0 * self.noise)));
                self.same = vec![a.steady, b.steady];
                self.lows = vec![a.low(), b.low()];
                self.low_spread = 200.0 * (a.low() - b.low()).abs() / (a.low() + b.low());
                // (The look at the limit is a change that was measured too: for the player's list it is one, and it went back.)
                if let Some(probed) = self.probed {
                    let what = vec![[PROBE.0, OWN, PROBE.1].map(str::to_owned)];
                    self.went.push(Went { what, from: [steady, mean(a.low(), b.low())], to: probed.both(), took: false });
                }
                // (Fewer pixels and no more frames than two equal rounds differ by: the card was waiting. Clearly fewer frames with fewer pixels cannot
                // be: such a round says nothing, and nothing is said of the limit.)
                self.limit = self.probed.and_then(|probed| match probed.steady / steady - 1.0 {
                    gain if gain >= CARD_GAINS.max(2.0 * self.noise) => Some(Limit::Card),
                    // (No more frames than two equal rounds differ by, where those are near each other.)
                    gain if gain.abs() <= self.noise && self.noise <= UNSTEADY => Some(Limit::Processor),
                    _ => None,
                });
                if self.parts.knows {
                    // (What is read off goes before what one round with fewer pixels let guess.)
                    let signs = knows::Signs::of(&self.base);
                    self.cause = signs.and_then(|signs| knows::cause(steady, &signs, self.limit));
                    self.card_ms = signs.and_then(|signs| signs.card_ms);
                    if let Some(cause) = self.cause {
                        // (The card is busy and fewer pixels gave nothing: what it works on is not a matter of the picture's size, and the
                        // lowest size was just measured. No step of the size is tried.)
                        let no_size = cause == knows::Cause::Card && self.limit == Some(Limit::Processor);
                        self.has.iter_mut().filter(|has| no_size && has.lever.keys == [PROBE.0]).for_each(|has| has.over = true);
                        self.limit = cause.limit();
                    }
                    let (card, held) = (signs.and_then(|signs| signs.card_ms), signs.and_then(|signs| signs.held_ms));
                    let (most, screen) = (signs.and_then(|signs| signs.most), signs.and_then(|signs| signs.screen));
                    tracing::info!("benchmark: what holds the frames: {:?} (the card worked {card:?} ms of a frame of {:.1} ms, held back {held:?} ms, at most {most:?} fps, the screen shows {screen:?})", self.cause, 1000.0 / steady);
                }
                self.before = Some(Round { m, steady, memory: b.memory.or(a.memory) });
                self.now = self.before;
                self.phase = Phase::Search;
                tracing::info!("benchmark: tuning for {} fps: {:.1} and {:.1} fps in two equal rounds ({:.1} and {:.1} by their middle parts, noise {:.1}%), the limit is {:?}", self.goal, a.m.fps, b.m.fps, a.steady, b.steady, self.noise * 100.0, self.limit);
            }
            Phase::Search => {
                let (tried_now, Some(now)) = (std::mem::take(&mut self.trying), self.now) else { return Err("the tuning decides without a round".into()) };
                let Some(&(first, _)) = tried_now.first() else { return Err("the tuning decides without a round".into()) };
                // (What a step is held against: the middle one of the rounds of what counts now.)
                let against = middle(&self.same).unwrap_or(now.steady);
                // (A step that is for the card's memory counts by what it frees, where that will be short: `knows::frees`.)
                let frees = self.parts.margin && knows::for_memory(self.has[first].lever) && self.tried.is_some_and(|tried| knows::frees(now.memory, tried.memory));
                // (Too few frames of it: it is not taken.)
                let better = self.tried.filter(|tried| frees || tried.steady > against * (1.0 + self.noise));
                // (Lower settings never cost frames: a round that says so tells of something else.)
                self.unsteady |= self.tried.is_some_and(|tried| tried.steady < against * (1.0 - UNSTEADY.max(2.0 * self.noise)));
                let rate = self.tried.map_or(0.0, |tried| tried.steady);
                if let Some(tried) = self.tried {
                    let from = [against, middle(&self.lows).unwrap_or(now.low())];
                    self.went.push(Went { what: self.what(&tried_now), from, to: tried.both(), took: better.is_some() });
                }
                self.tries.extend(tried_now.iter().map(|&(i, to)| (i, to - 1, rate, better.is_some())));
                self.spent += 1;
                self.tried_last = tried_now.iter().map(|&(i, _)| i).collect();
                match (better, self.tried) {
                    (Some(tried), _) => {
                        tried_now.iter().for_each(|&(i, to)| self.has[i].taken = to);
                        self.won.push((self.tried_last.clone(), against, tried.steady));
                        self.now = Some(tried);
                        self.same = vec![tried.steady];
                        self.lows = vec![tried.low()];
                        self.card_ms = self.last.and_then(|signs| signs.card_ms).or(self.card_ms);
                    }
                    (None, tried) => {
                        tried_now.iter().for_each(|&(i, _)| self.has[i].over = true);
                        self.same.extend(tried.map(|tried| tried.steady));
                        self.lows.extend(tried.map(|tried| tried.low()));
                    }
                }
                self.tried = None;
            }
            Phase::Check => {
                return match self.goes_on() {
                    Some(steps) => Ok(steps),
                    None => self.write(file).map(|()| Vec::new()),
                };
            }
        }
        let nth = 3 + usize::from(self.probe.is_some()) + self.spent;
        let next = self.chooses();
        if next.is_empty() {
            if self.taken().iter().all(|&taken| taken == 0) {
                // (Nothing is changed, so there is nothing to check.)
                return self.write(file).map(|()| Vec::new());
            }
            return Ok(self.checks(CHECKS));
        }
        let mut with = self.taken();
        next.iter().for_each(|&(i, to)| with[i] = to);
        let has = &self.has;
        let words = next.iter().flat_map(move |&(i, to)| {
            let value = has[i].steps[to - 1].0;
            has[i].lever.keys.iter().map(move |key| (*key, value))
        });
        let words: Vec<(&'static str, &'static str)> = words.collect();
        self.trying = next;
        let mut steps = vec![self.told(nth, words, false)];
        steps.extend(self.sets(&with));
        steps.extend([Step::Ready(30_000), Step::Wait(SETTLES), Step::Measure("try".into(), MEASURES), Step::Decide]);
        Ok(steps)
    }

    /// The results as F1 reads them ([`Found::parse`]).
    fn results(&self) -> Option<String> {
        let before = self.before?;
        let changed = self.has.iter().any(|has| has.taken > 0);
        // (What was picked and could not be measured once more has the numbers of the round that picked it.)
        let after = if changed { self.checked.or(self.now)? } else { before };
        let line = |round: Round| {
            let [used, room] = round.memory.unwrap_or_default().map(|bytes| bytes >> 20);
            format!("{:.2} {:.2} {:.2} {used} {room}", round.m.fps, round.m.p99, round.m.worst)
        };
        let limit = match self.limit {
            Some(Limit::Card) => "card",
            Some(Limit::Processor) => "processor",
            None => "unknown",
        };
        let mut text = format!("# tune {}\nlimit = {limit}\nnoise = {:.2}\nreached = {}\n", self.goal, self.noise * 100.0, if self.passes(&after.m) { "yes" } else { "no" });
        text += &format!("steady = {}\nbefore = {}\nafter = {}\n", if self.unsteady { "no" } else { "yes" }, line(before), line(after));
        // (The noise is that of the middle parts, which the search goes by; the card says the means, and those of two equal rounds can be further apart.)
        if let [Some(a), Some(b)] = self.rounds {
            text += &format!("spread = {:.2}\n", 200.0 * (a.m.fps - b.m.fps).abs() / (a.m.fps + b.m.fps));
        }
        for has in self.has.iter().filter(|has| has.taken > 0) {
            for key in has.lever.keys {
                text += &format!("set {key} = {}\n", has.steps[has.taken - 1].0);
            }
        }
        for key in &self.kept {
            text += &format!("kept {key}\n");
        }
        for key in &self.held {
            text += &format!("held {key}\n");
        }
        for &(i, step, fps, took) in &self.tries {
            text += &format!("tried {} = {}: {fps:.2} {}\n", self.has[i].lever.keys[0], self.has[i].steps[step].0, if took { "taken" } else { "put back" });
        }
        for (levers, from, to) in &self.won {
            let keys: Vec<&str> = levers.iter().flat_map(|&i| self.has[i].lever.keys).copied().collect();
            text += &format!("won {} = {from:.2} {to:.2}\n", keys.join(" "));
        }
        let [all, hitched] = self.frames;
        text += &format!("low_spread = {:.2}\nhitches = {:.2}\n", self.low_spread, 100.0 * hitched as f32 / all.max(1) as f32);
        self.went.iter().for_each(|went| text += &went.line());
        text += &self.known(after).text();
        Some(text)
    }

    /// What the parts of [`knows`] that are on say of the run, for its results: nothing with none of them.
    fn known(&self, after: Round) -> knows::Known {
        let signs = knows::Signs::of(&self.base);
        let mut known = knows::Known::default();
        if self.parts.knows {
            known.why = self.cause;
            known.card = signs.and_then(|signs| signs.card_ms).zip(self.before.map(|before| 1000.0 / before.steady));
            known.battery = self.last.is_some_and(|signs| signs.battery);
            known.other = self.last.and_then(|signs| knows::others_have(after.memory, signs.card)).map(|bytes| bytes >> 20);
        }
        if self.parts.margin && after.memory.is_some() {
            let short = knows::short_by(after.memory);
            known.short = Some(short.div_ceil(1 << 20));
            // (It counts from a start on, so the run cannot try it. On an NVIDIA card alone: on a Radeon it turns on what `radeon_saves.rs` holds back.)
            if short > 0 && self.last.is_some_and(|signs| !signs.saves && !signs.other_maker) {
                known.advises.push("eight_gb".to_owned());
            }
        }
        // (Whether the player has them off and may turn them on was asked at the beginning.)
        let off = Own { value: Some(0.0), back: String::new(), by_hand: false, held: false };
        let enough = after.m.fps >= knows::worth_generating(self.last.is_some_and(|signs| signs.other_maker));
        if self.offers_generated && enough && knows::offers_generated(self.parts, self.passes(&after.m), after.m.fps, Some(&off)) {
            known.offers.push(("frame_generation".to_owned(), "2x".to_owned()));
        }
        known
    }

    fn write(&self, file: &Path) -> Result<(), String> {
        let text = self.results().ok_or("the tuning has nothing to tell")?;
        text.lines().for_each(|line| tracing::info!("benchmark: {line}"));
        // (The paper PCs' runs have no file: `tune/paper.rs`.)
        if cfg!(test) && file.as_os_str().is_empty() {
            return Ok(());
        }
        // (Whole or not at all: of half a file the goal could be read as reached, with some of its settings missing.)
        xiaohu_native_core::whole::put(file, text.as_bytes()).map_err(|e| format!("{}: {e}", file.display()))
    }
}

/// What a run found, as F1 reads it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Found {
    pub(crate) goal: u32,
    pub(crate) limit: Option<Limit>,
    /// How far two equal rounds were apart, in hundredths.
    pub(crate) noise: f32,
    /// The same of their mean frame rates, which are what the card says (nought: a run from before this was written down).
    pub(crate) spread: f32,
    pub(crate) reached: bool,
    pub(crate) before: Numbers,
    pub(crate) after: Numbers,
    /// The settings that get another value, and the values.
    pub(crate) sets: Vec<(String, String)>,
    /// Those left as they are since the player chose them.
    pub(crate) kept: Vec<String>,
    /// Those left as they are since a variable holds them: "60 fps", or one from outside.
    pub(crate) held: Vec<String>,
    /// How many steps were tried, and how many of them were no better.
    pub(crate) tried: usize,
    pub(crate) put_back: usize,
    /// What the steps that were taken changed: the settings of each (those that went together), the frames a second before it and with it.
    pub(crate) won: Vec<(Vec<String>, f32, f32)>,
    /// Every change that was measured, in its order, and how far the slowest hundredths of the two equal rounds were apart, in hundredths. (Nothing of a
    /// run from before 4.3.2.)
    pub(crate) went: Vec<Went>,
    pub(crate) low_spread: f32,
    /// How many of all frames of the run hitched ([`hitches`]), in hundredths.
    pub(crate) hitches: f32,
    /// The frame rate moved by itself while it was measured: the numbers are rough.
    pub(crate) unsteady: bool,
    /// What the run knew besides ([`knows`]): nothing of a run without those parts.
    pub(crate) known: knows::Known,
}

/// Frames a second, the slowest hundredth's in frames a second, and the card's memory the game had and might have had, in MiB (0: not known).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Numbers {
    pub(crate) fps: f32,
    pub(crate) low: f32,
    pub(crate) used: u64,
    pub(crate) room: u64,
}

impl Numbers {
    fn parse(text: &str) -> Option<Numbers> {
        let mut words = text.split_whitespace();
        let mut number = || words.next()?.parse::<f32>().ok().filter(|n| n.is_finite() && *n >= 0.0);
        let (fps, p99, _worst, used, room) = (number()?, number()?, number()?, number()?, number()?);
        (fps > 0.0 && p99 > 0.0).then(|| Numbers { fps, low: 1000.0 / p99, used: used as u64, room: room as u64 })
    }
}

/// What the settings that were found do to the frame rate, as far as it can be told.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Change {
    Faster,
    /// No more apart than two measures of the same settings may be.
    Same,
    Slower,
}

/// Whether a setting the player chose themselves would be tried if unlocked: matches [`knows::turn`] so the card never tells the player to unlock a
/// setting the search will skip anyway (people and cars when only the card is the limit, textures when card memory has room, or card settings when the
/// processor is the limit).
pub(crate) fn relieves(key: &str, limit: Option<Limit>, known: &knows::Known) -> bool {
    let Some(lever) = LEVERS.iter().chain(&knows::MORE).find(|lever| lever.keys.contains(&key)) else {
        return false;
    };
    if matches!(known.why, Some(knows::Cause::Rate(_))) {
        return false;
    }
    if knows::for_memory(lever) {
        match known.short {
            Some(0) => return false,
            Some(_) => return true,
            None => {}
        }
    }
    match (known.why, limit) {
        (Some(knows::Cause::Card), _) => !knows::for_the_processor_alone(lever),
        (Some(knows::Cause::Processor), _) | (None, Some(Limit::Processor)) => lever.relieves == Limit::Processor,
        _ => true,
    }
}

fn change(from: f32, to: f32, error: f32) -> Change {
    match 100.0 * (to / from - 1.0) {
        gain if gain > error => Change::Faster,
        gain if gain < -error => Change::Slower,
        _ => Change::Same,
    }
}

impl Found {
    /// So far apart two measures of the same settings may be, in hundredths: half as much again as the two equal rounds were, and [`LEAST_ERROR`] at the
    /// least. One pair of rounds can agree by luck. (Where the frame rate moved by itself, they count as at least so far apart as it takes to say so.)
    /// The card goes by this; the search goes by its own noise, as before.
    pub(crate) fn error(&self) -> f32 {
        /// (Runs of one program were 3 to 5 hundredths apart on the bench, 1 Jan 2027.)
        const LEAST_ERROR: f32 = 4.0;
        let apart = self.noise.max(self.spread).max(if self.unsteady { 100.0 * UNSTEADY } else { 0.0 });
        (1.5 * apart).max(LEAST_ERROR)
    }

    /// The same of the slowest hundredth of a round's frames. (It is the fourth to eighth longest frame of the eight seconds of one: so it is a good deal
    /// rougher. Reckoned, not measured: of five changes that change nothing, one or more seemed to do something in 38 of 100 lists with a tenth as the
    /// least, and in 12 with this.)
    pub(crate) fn low_error(&self) -> f32 {
        const LEAST_ERROR: f32 = 15.0;
        (1.5 * self.low_spread).max(LEAST_ERROR).max(self.error())
    }

    /// What became of a frame rate `from` that is `to` now.
    pub(crate) fn changes(&self, from: f32, to: f32) -> Change {
        change(from, to, self.error())
    }

    /// The same of the slowest hundredth. In a run with hitches nobody can tell: which of them fall into a round is chance, and the number goes with them.
    pub(crate) fn low_changes(&self, from: f32, to: f32) -> Change {
        if self.is_hitchy() { Change::Same } else { change(from, to, self.low_error()) }
    }

    /// Whether the run had hitches, one frame in three hundred or more, or its frame rate moved by itself. (Without hitches no frame takes twice as long as the
    /// middle one but by rare chance. With one in two hundred, half of all that falls into the slowest hundredth is theirs.)
    pub(crate) fn is_hitchy(&self) -> bool {
        const HITCHY: f32 = 100.0 / 300.0;
        self.unsteady || self.hitches >= HITCHY
    }

    /// The mean frame rate is there and the slowest hundredth of the frames is not: why a goal can be missed that the frame rate seems to reach.
    pub(crate) fn low_misses(&self) -> bool {
        // (As [`Tune::passes`] has it, with its two hundredths.)
        !self.reached && self.after.fps * 1.02 >= self.goal as f32 && self.after.low * 1.02 < LOW * self.goal as f32
    }

    /// Nothing of a run that was cut off, of the benchmark's own results or of half a file.
    pub(crate) fn parse(text: &str) -> Option<Found> {
        let mut lines = text.lines();
        let goal = lines.next()?.strip_prefix("# tune ")?.trim().parse().ok()?;
        let (mut limit, mut noise, mut reached, mut before, mut after) = (None, None, None, None, None);
        let (mut sets, mut kept, mut held, mut tried, mut put_back, mut unsteady) = (Vec::new(), Vec::new(), Vec::new(), 0, 0, false);
        let (mut won, mut spread) = (Vec::new(), 0.0);
        let (mut went, mut low_spread, mut hitches) = (Vec::new(), 0.0, 0.0);
        let mut known = knows::Known::default();
        for line in lines {
            if known.takes(line) {
                continue;
            }
            if let Some(set) = line.strip_prefix("set ") {
                let (key, value) = set.split_once(" = ")?;
                sets.push((key.trim().to_owned(), value.trim().to_owned()));
            } else if let Some(step) = line.strip_prefix("step ") {
                went.extend(Went::parse(step));
            } else if let Some(step) = line.strip_prefix("won ") {
                let (keys, rates) = step.split_once(" = ")?;
                let rates: Vec<f32> = rates.split_whitespace().filter_map(|n| n.parse().ok()).filter(|n: &f32| n.is_finite() && *n > 0.0).collect();
                if let [from, to] = rates[..] {
                    won.push((keys.split_whitespace().map(str::to_owned).collect(), from, to));
                }
            } else if let Some(key) = line.strip_prefix("kept ") {
                kept.push(key.trim().to_owned());
            } else if let Some(key) = line.strip_prefix("held ") {
                held.push(key.trim().to_owned());
            } else if line.starts_with("tried ") {
                tried += 1;
                put_back += usize::from(line.ends_with("put back"));
            } else if let Some((key, value)) = line.split_once(" = ") {
                match key {
                    "limit" => limit = Some(match value { "card" => Some(Limit::Card), "processor" => Some(Limit::Processor), _ => None }),
                    "noise" => noise = value.parse::<f32>().ok(),
                    "spread" => spread = value.parse::<f32>().ok().filter(|n| n.is_finite() && *n >= 0.0).unwrap_or(0.0),
                    "low_spread" => low_spread = value.parse::<f32>().ok().filter(|n| n.is_finite() && *n >= 0.0).unwrap_or(0.0),
                    "hitches" => hitches = value.parse::<f32>().ok().filter(|n| n.is_finite() && *n >= 0.0).unwrap_or(0.0),
                    "reached" => reached = Some(value == "yes"),
                    "steady" => unsteady = value == "no",
                    "before" => before = Numbers::parse(value),
                    "after" => after = Numbers::parse(value),
                    _ => {}
                }
            }
        }
        Some(Found { goal, limit: limit?, noise: noise?, spread, reached: reached?, before: before?, after: after?, sets, kept, held, tried, put_back, won, went, low_spread, hitches, unsteady, known })
    }
}

#[cfg(test)]
mod paper;

#[cfg(test)]
mod tests {
    use super::*;

    /// Everything at its best, and nothing chosen.
    fn fresh(key: &str) -> Option<Own> {
        let value = match key {
            "texture_detail" => 0.0,
            _ => 1.0,
        };
        Some(Own { value: Some(value), back: "default".into(), by_hand: false, held: false })
    }

    /// Frames that all take `ms`.
    fn frames(ms: f32) -> Vec<f32> {
        vec![ms; 200]
    }

    /// Runs it to its end: `ms(sets)` is how long a frame takes with these settings (`probe`: at the look at the limit).
    fn run(tune: &mut Tune, file: &Path, ms: impl Fn(&[(String, String)], bool) -> f32) -> Vec<Step> {
        let mut all = Vec::new();
        let mut steps = tune.steps();
        let mut sets: Vec<(String, String)> = Vec::new();
        for _ in 0..40 {
            let mut more = None;
            for step in &steps {
                match step {
                    Step::Set(key, value) => {
                        sets.retain(|(of, _)| of != key);
                        sets.push((key.clone(), value.clone()));
                    }
                    Step::Measure(name, _) => tune.takes(name, &frames(ms(&sets, name == "probe")), Some([4 << 30, 8 << 30])),
                    Step::Decide => more = Some(tune.decide(file).unwrap()),
                    _ => {}
                }
            }
            all.extend(steps);
            match more {
                Some(more) if !more.is_empty() => steps = more,
                _ => return all,
            }
        }
        panic!("it never ends");
    }

    fn folder(name: &str) -> std::path::PathBuf {
        let folder = std::env::temp_dir().join(format!("xiaohu-native-tune-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn found(file: &Path) -> Found {
        Found::parse(&std::fs::read_to_string(file).unwrap()).unwrap()
    }

    fn is(sets: &[(String, String)], key: &str, value: &str) -> bool {
        sets.iter().any(|(of, is)| of == key && is == value)
    }

    #[test]
    fn what_reaches_the_goal_already_is_left_alone() {
        let file = folder("reached").join("r.txt");
        let mut tune = Tune::new(60, false, fresh);
        let steps = run(&mut tune, &file, |_, probe| if probe { 10.0 } else { 15.0 });
        // The two equal rounds and the look at the limit, and no more: nothing is tried and nothing checked.
        assert_eq!(steps.iter().filter(|step| matches!(step, Step::Measure(..))).count(), 3);
        let found = found(&file);
        assert_eq!((found.goal, found.reached, found.limit, found.sets.len(), found.tried), (60, true, Some(Limit::Card), 0, 0));
        assert_eq!(found.before, found.after);
        assert_eq!((found.before.used, found.before.room), (4096, 8192));
        // After the look at the limit the size is what it was.
        let sets: Vec<_> = steps.iter().filter_map(|step| if let Step::Set(key, value) = step { Some((key.as_str(), value.as_str())) } else { None }).collect();
        assert_eq!(sets, [("upscaler_mode", "performance"), ("upscaler_mode", "default")]);
        assert!(matches!(&steps[0], Step::Go(stop) if stop.name == "stop1"), "one place, the benchmark's first");
    }

    #[test]
    fn the_cheapest_steps_that_help_are_taken_and_the_others_put_back() {
        let file = folder("card").join("r.txt");
        let mut tune = Tune::new(60, false, fresh);
        // 50 frames a second. The card is the limit: only the size helps, a tenth for each step.
        let ms = |sets: &[(String, String)], probe: bool| match () {
            _ if probe || is(sets, "upscaler_mode", "performance") => 14.0,
            _ if is(sets, "upscaler_mode", "balanced") => 16.0,
            _ if is(sets, "upscaler_mode", "quality") => 18.0,
            _ => 20.0,
        };
        let steps = run(&mut tune, &file, ms);
        let found = found(&file);
        assert_eq!(found.sets, [("upscaler_mode".to_owned(), "balanced".to_owned())], "the first that reaches 60, and no lower");
        assert!(found.reached && found.limit == Some(Limit::Card));
        // Crowd, distance and textures were tried before it, as they cost less, and put back as they gained nothing.
        assert_eq!((found.tried, found.put_back), (5, 3));
        // What each of the two steps gave is written down with the frames before it.
        assert_eq!(found.won.iter().map(|(keys, from, to)| (keys.join(" "), from.round(), to.round())).collect::<Vec<_>>(), [("upscaler_mode".to_owned(), 50.0, 56.0), ("upscaler_mode".to_owned(), 56.0, 63.0)]);
        assert_eq!(found.changes(found.before.fps, found.after.fps), Change::Faster);
        // Every change that was measured is in the list, in its order, with what was before it: the look at the limit, three that went back, two that stayed.
        let list: Vec<_> = found.went.iter().map(|went| (went.what[0].join(" "), went.what.len(), went.from.map(f32::round), went.to.map(f32::round), went.took)).collect();
        let line = |what: &str, n, from: f32, to: f32, took| (what.to_owned(), n, [from; 2], [to; 2], took);
        assert_eq!(list, [
            line("upscaler_mode own performance", 1, 50.0, 71.0, false),
            line("crowd_density own 65%", 2, 50.0, 50.0, false),
            line("draw_distance own 80%", 1, 50.0, 50.0, false),
            line("texture_detail own 1 level down", 1, 50.0, 50.0, false),
            line("upscaler_mode own quality", 1, 50.0, 56.0, true),
            line("upscaler_mode quality balanced", 1, 56.0, 63.0, true),
        ]);
        let tries: Vec<_> = steps.iter().filter_map(|step| if let Step::Tell(told) = step { told.tries.first().copied() } else { None }).collect();
        assert_eq!(tries, [("upscaler_mode", "performance"), ("crowd_density", "65%"), ("draw_distance", "80%"), ("texture_detail", "1 level down"), ("upscaler_mode", "quality"), ("upscaler_mode", "balanced")]);
        // What is checked has everything else as the player had it again.
        let last = |key: &str| steps.iter().rev().find_map(|step| match step {
            Step::Set(of, value) if of == key => Some(value.as_str()),
            _ => None,
        });
        assert_eq!(["crowd_density", "traffic_density", "draw_distance", "texture_detail", "upscaler_mode"].map(last), [Some("default"), Some("default"), Some("default"), Some("default"), Some("balanced")]);
        // Nothing is set to what it is already: the size four times (the look at the limit and back, then two steps), each other one down and back.
        let times = |key: &str| steps.iter().filter(|step| matches!(step, Step::Set(of, _) if of == key)).count();
        assert_eq!(["upscaler_mode", "crowd_density", "draw_distance", "texture_detail"].map(times), [4, 2, 2, 2]);
        assert!((found.after.fps - 62.5).abs() < 0.1 && (found.before.fps - 50.0).abs() < 0.1 && (found.after.low - 62.5).abs() < 0.1);
    }

    #[test]
    fn where_the_processor_is_the_limit_the_picture_stays() {
        let file = folder("processor").join("r.txt");
        let mut tune = Tune::new(60, false, fresh);
        // Fewer pixels give nothing. Fewer people do, a little; a shorter view does not.
        let ms = |sets: &[(String, String)], _: bool| if is(sets, "crowd_density", "40%") { 17.5 } else if is(sets, "crowd_density", "65%") { 18.5 } else { 20.0 };
        let steps = run(&mut tune, &file, ms);
        let found = found(&file);
        assert_eq!(found.limit, Some(Limit::Processor));
        assert!(!found.reached);
        assert_eq!(found.sets, [("crowd_density".to_owned(), "40%".to_owned()), ("traffic_density".to_owned(), "40%".to_owned())]);
        // Fewer pixels and clearly fewer frames: that round is not to be trusted, and nothing is said of the limit.
        let mut odd = Tune::new(60, false, fresh);
        for (name, ms) in [("a", 20.0), ("b", 20.0), ("probe", 25.0)] {
            odd.takes(name, &frames(ms), None);
        }
        odd.decide(&file).unwrap();
        assert_eq!(odd.limit, None);
        // A few frames more with fewer pixels say little: neither is called the limit, and everything may be tried.
        let mut some = Tune::new(60, false, fresh);
        for (name, ms) in [("a", 20.0), ("b", 20.0), ("probe", 19.0)] {
            some.takes(name, &frames(ms), None);
        }
        some.decide(&file).unwrap();
        assert_eq!((some.limit, some.next()), (None, Some(0)));
        // Two equal rounds far apart: nothing is said of the limit either.
        let mut far = Tune::new(60, false, fresh);
        for (name, ms) in [("a", 20.0), ("b", 25.0), ("probe", 22.0)] {
            far.takes(name, &frames(ms), None);
        }
        far.decide(&file).unwrap();
        assert_eq!(far.limit, None);
        // Neither the size nor the textures were ever touched after the look at the limit.
        let sets: Vec<_> = steps.iter().filter_map(|step| if let Step::Set(key, value) = step { Some((key.as_str(), value.as_str())) } else { None }).collect();
        assert!(sets.iter().skip(2).all(|&(key, value)| !matches!(key, "upscaler_mode" | "texture_detail") || value == "default"), "{sets:?}");
        assert!(!steps.iter().any(|step| matches!(step, Step::Tell(told) if told.tries.first().is_some_and(|(key, _)| *key == "texture_detail"))));
    }

    #[test]
    fn a_line_of_the_list_is_read_as_it_was_written() {
        let went = Went { what: vec![["crowd_density", OWN, "65%"].map(str::to_owned), ["texture_detail", "1 level down", "2 levels down"].map(str::to_owned)], from: [50.0, 41.5], to: [52.25, 40.0], took: true };
        assert_eq!(went.line(), "step kept 50.00 41.50 52.25 40.00 = crowd_density:own>65%;texture_detail:1 level down>2 levels down\n");
        assert_eq!(Went::parse(went.line().trim_end().strip_prefix("step ").unwrap()), Some(went.clone()));
        for half in ["", "kept", "kept 50 41 52 = a:b>c", "kept 50 41 52 40 = a", "back 50 41 52 40 = a:b", "kept 50 x 52 40 = a:b>c", "kept 50 0 52 40 = a:b>c"] {
            assert_eq!(Went::parse(half), None, "{half}");
        }
        // The slowest hundredth is the rougher number: 15 hundredths at the least, and more where the two equal rounds were further apart.
        let of = |more: &str| Found::parse(&format!("# tune 60\nlimit = card\nnoise = 2.00\nreached = yes\nbefore = 50 20 30 0 0\nafter = 50 20 30 0 0\n{more}")).unwrap();
        let plain = of("");
        assert_eq!((plain.low_error(), plain.low_changes(40.0, 45.0), plain.low_changes(40.0, 47.0), plain.low_changes(40.0, 33.0)), (15.0, Change::Same, Change::Faster, Change::Slower));
        // With hitches, or where the frame rate moved by itself, no change of it is one; the frames a second are judged as ever.
        for more in ["hitches = 0.50\n", "steady = no\n"] {
            let hitchy = of(more);
            assert!(hitchy.is_hitchy() && hitchy.low_changes(40.0, 80.0) == Change::Same && hitchy.changes(40.0, 80.0) == Change::Faster, "{more}");
        }
        assert!(!of("hitches = 0.20\n").is_hitchy());
        let frames = |long: &[f32]| hitches(&[&[10.0; 100][..], &[14.0; 99], long].concat());
        assert_eq!((frames(&[19.0]), frames(&[40.0, 30.0]), hitches(&[])), ([200, 0], [201, 2], [0, 0]));
        let rough = of(&format!("low_spread = 20.00\n{}", went.line()));
        assert_eq!((rough.low_error(), rough.low_changes(40.0, 50.0), rough.went), (30.0, Change::Same, vec![went]));
    }

    #[test]
    fn a_gain_within_the_error_is_called_none() {
        let text = |noise: &str, after: &str, more: &str| format!("# tune 60\nlimit = card\nnoise = {noise}\nreached = yes\nbefore = 50.00 22.00 30.00 0 0\nafter = {after} 30.00 40.00 0 0\n{more}");
        let of = |noise: &str, after: &str, more: &str| Found::parse(&text(noise, after, more)).map(|found| (found.changes(found.before.fps, found.after.fps), found.error())).unwrap();
        // Two equal rounds that agree are no proof: less than 4 hundredths more is no gain, whatever they say.
        assert_eq!(of("2.00", "51.50", ""), (Change::Same, 4.0));
        assert_eq!(of("2.00", "52.50", ""), (Change::Faster, 4.0));
        // Where they were 4 apart, by either measure, it takes half as much again; and more still where the frame rate moved by itself.
        assert_eq!(of("4.00", "52.50", ""), (Change::Same, 6.0));
        assert_eq!(of("2.00", "52.50", "spread = 4.00\n"), (Change::Same, 6.0));
        assert_eq!(of("4.00", "53.50", ""), (Change::Faster, 6.0));
        assert_eq!(of("2.00", "55.00", "steady = no\n").0, Change::Same);
        let found = Found::parse(&text("2.00", "60.00", "won crowd_density traffic_density = 50.00 52.00\nwon half = x\n")).unwrap();
        assert_eq!(found.won, [(vec!["crowd_density".to_owned(), "traffic_density".to_owned()], 50.0, 52.0)]);
        assert_eq!((found.changes(60.0, 50.0), found.low_misses(), Found { reached: false, ..found.clone() }.low_misses()), (Change::Slower, false, true));
        // The size does nothing for a processor that is the limit; people and the view do.
        let plain = knows::Known::default();
        assert_eq!(["upscaler_mode", "crowd_density", "draw_distance"].map(|key| relieves(key, Some(Limit::Processor), &plain)), [false, true, true]);
        assert!(relieves("upscaler_mode", Some(Limit::Card), &plain) && relieves("upscaler_mode", None, &plain));
        // When only the card is the limit and memory has room, people, cars and textures are skipped; draw distance and render scale remain.
        let card_room = knows::Known { why: Some(knows::Cause::Card), short: Some(0), ..knows::Known::default() };
        assert_eq!(["crowd_density", "traffic_density", "texture_detail", "draw_distance", "upscaler_mode"].map(|key| relieves(key, Some(Limit::Card), &card_room)), [false, false, false, true, true]);
        // Both card and processor near the limit: people and cars can help; textures still wait on memory.
        let both_room = knows::Known { why: Some(knows::Cause::Both), short: Some(0), ..knows::Known::default() };
        assert_eq!(["crowd_density", "texture_detail", "upscaler_mode"].map(|key| relieves(key, None, &both_room)), [true, false, true]);
        // Short on memory: textures are tried even when the processor is the limit; a frame-rate limit skips everything.
        let proc_short = knows::Known { why: Some(knows::Cause::Processor), short: Some(500), ..knows::Known::default() };
        assert_eq!(["texture_detail", "upscaler_mode", "crowd_density"].map(|key| relieves(key, Some(Limit::Processor), &proc_short)), [true, false, true]);
        let rate = knows::Known { why: Some(knows::Cause::Rate(60)), ..knows::Known::default() };
        assert!(!relieves("upscaler_mode", None, &rate));
    }

    #[test]
    fn a_gain_within_the_noise_of_two_equal_rounds_is_none() {
        let file = folder("noise").join("r.txt");
        let mut tune = Tune::new(60, false, fresh);
        // Each step gains a hundredth and a half: less than two equal rounds are taken to differ by.
        let ms = |sets: &[(String, String)], probe: bool| if probe { 10.0 } else if sets.iter().any(|(_, value)| value != "default") { 20.0 / 1.015 } else { 20.0 };
        run(&mut tune, &file, ms);
        let found = found(&file);
        assert!(found.sets.is_empty() && !found.reached, "{found:?}");
        assert_eq!((found.tried, found.put_back), (4, 4), "one step of each, and none after it");
        assert_eq!(found.before, found.after);
        // A round with lower settings that is clearly slower than the one before it: the frame rate moved by itself, and the result says so.
        let mut busy = Tune::new(60, false, fresh);
        let slower = |sets: &[(String, String)], probe: bool| if probe { 10.0 } else if is(sets, "draw_distance", "80%") { 23.0 } else { 20.0 };
        run(&mut busy, &file, slower);
        let read = |file: &Path| Found::parse(&std::fs::read_to_string(file).unwrap()).unwrap();
        assert!(read(&file).unsteady && read(&file).sets.is_empty());
        let mut quiet = Tune::new(60, false, fresh);
        run(&mut quiet, &file, |_, probe| if probe { 10.0 } else { 20.0 });
        assert!(!read(&file).unsteady);
        // Two rounds that are far apart make the noise larger.
        let mut tune = Tune::new(60, false, fresh);
        tune.takes("a", &frames(20.0), None);
        tune.takes("b", &frames(22.0), None);
        tune.decide(&file).unwrap();
        assert!((tune.noise - 0.0952).abs() < 0.001, "{}", tune.noise);
    }

    #[test]
    fn it_begins_from_what_the_player_has_and_leaves_their_own_choices() {
        // Balanced already, by hand; the crowd at 50%; a view that a variable holds.
        let theirs = |key: &str| {
            let own = |value: f64, back: &str, by_hand, held| Some(Own { value: Some(value), back: back.into(), by_hand, held });
            match key {
                "upscaler_mode" => own(0.58, "balanced", true, false),
                "crowd_density" => own(0.5, "default", false, false),
                "traffic_density" => own(1.0, "default", false, false),
                "draw_distance" => own(1.0, "100%", false, true),
                "texture_detail" => None,
                _ => None,
            }
        };
        let tune = Tune::new(60, false, theirs);
        assert!(tune.kept == ["upscaler_mode"] && tune.held == ["draw_distance"]);
        assert_eq!(tune.has.len(), 1);
        assert_eq!(tune.has[0].steps, [("40%", 0.40)], "never more people than they have");
        assert_eq!(by_hand(theirs), ["upscaler_mode"], "the tick does not free what a variable holds");
        // With the tick the size may go down, from where it is; what a variable holds never.
        let ticked = Tune::new(60, true, theirs);
        assert!(ticked.kept.is_empty() && ticked.held == ["draw_distance"]);
        assert_eq!(ticked.has.iter().map(|has| has.steps.clone()).collect::<Vec<_>>(), [vec![("40%", 0.40)], vec![PROBE_STEP]]);
        assert_eq!(ticked.probe.as_deref(), Some("balanced"));
        // Nothing is known of the size: no look at the limit, and everything may be tried.
        let blind = Tune::new(60, false, |key| fresh(key).filter(|_| key != "upscaler_mode"));
        assert!(blind.probe.is_none() && blind.has.len() == 3);
        assert!(!blind.steps().iter().any(|step| matches!(step, Step::Set(..))));
    }

    #[test]
    fn it_never_takes_more_than_five_minutes() {
        assert!(minutes() <= 5, "{}", minutes());
        // The longest run there can be: every step helps a little and the goal is never reached.
        let file = folder("long").join("r.txt");
        let mut tune = Tune::new(240, false, fresh);
        let depth = |value: &str| LEVERS.iter().find_map(|lever| lever.steps.iter().position(|(text, _)| *text == value)).map_or(0, |at| at + 1);
        let steps = run(&mut tune, &file, |sets, _| 30.0 / (1.0 + 0.05 * sets.iter().map(|(_, value)| depth(value)).sum::<usize>() as f32));
        let waits: u128 = steps.iter().map(|step| if let Step::Wait(ms) | Step::Measure(_, ms) = step { *ms } else { 0 }).sum();
        let rounds = steps.iter().filter(|step| matches!(step, Step::Measure(..))).count();
        assert_eq!(rounds, 3 + MOST_TRIES + 1);
        assert!(waits + rounds as u128 * BETWEEN + TRAVELS + 2 * START <= 5 * 60_000, "{waits}");
        assert_eq!(found(&file).tried, MOST_TRIES);
        // The player reads before every round how far it is, and the count never runs over.
        let told: Vec<_> = steps.iter().filter_map(|step| if let Step::Tell(told) = step { Some((told.nth, told.of)) } else { None }).collect();
        let of = 3 + MOST_TRIES + 1;
        assert_eq!(told, (1..=of).map(|nth| (nth, of)).collect::<Vec<_>>());
    }

    #[test]
    fn what_changes_nothing_on_this_card_is_not_tried() {
        // The title's own upscaler by name: no look at the limit by a size that stays as it is, and so nothing is called the limit.
        let size = |upscaler| counts_here("upscaler_mode", upscaler, false);
        assert_eq!([None, Some(0.0), Some(1.0), Some(2.0)].map(size), [true, false, true, true]);
        // DLSS's own rows: with an NVIDIA card alone, and not where another upscaler is chosen.
        for key in ["dlss_preset", "ray_reconstruction"] {
            assert_eq!([None, Some(0.0), Some(1.0), Some(2.0)].map(|upscaler| counts_here(key, upscaler, true)), [true, false, true, false], "{key}");
            assert!([None, Some(0.0), Some(1.0), Some(2.0)].into_iter().all(|upscaler| !counts_here(key, upscaler, false)), "{key}");
        }
        // Everything it lowers is no maker's own.
        for key in LEVERS.iter().flat_map(|lever| lever.keys) {
            assert!(counts_here(key, None, false) && counts_here(key, Some(2.0), false), "{key}");
        }
        // (The numbers above are the settings' own.)
        let upscaler = xiaohu_native_game::settings::SETTINGS.iter().find(|def| def.key == "upscaler").unwrap();
        assert_eq!(upscaler.choices.iter().map(|c| (c.text, c.value)).collect::<Vec<_>>(), [("off", 0.0), ("dlss", 1.0), ("fsr", 2.0)]);
    }

    #[test]
    fn every_value_it_sets_is_one_the_settings_have() {
        use xiaohu_native_game::settings::{SETTINGS, When};
        for lever in &LEVERS {
            for key in lever.keys {
                let def = SETTINGS.iter().find(|def| def.key == *key).unwrap_or_else(|| panic!("{key}"));
                // What the player had comes back by this word, and nothing of it waits for a start of the game.
                assert_eq!(crate::settings::named(key, "default"), Ok(None), "{key}");
                assert!(!matches!(def.when, When::Start(_)), "{key}");
                let mut before = None;
                for &(text, value) in lever.steps {
                    let choice = def.choices.iter().find(|choice| choice.text == text).unwrap_or_else(|| panic!("{key} = {text}"));
                    assert!((choice.value - value).abs() < 1e-4, "{key} = {text}");
                    assert_eq!(crate::settings::named(key, text).map(|pick| pick.is_some()), Ok(true), "{key} = {text}");
                    // Each step is lower than the one before it.
                    assert!(before.is_none_or(|before: f64| if lever.more_is_better { value < before } else { value > before }), "{key} = {text}");
                    before = Some(value);
                }
            }
        }
        // The look at the limit is the lowest step of the size.
        assert!(LEVERS.iter().any(|lever| lever.keys == [PROBE.0] && lever.steps.last() == Some(&PROBE_STEP)));
        assert_eq!(LEVERS.iter().map(|lever| lever.steps.len()).sum::<usize>(), 9);
    }

    #[test]
    fn a_round_counts_by_its_middle_part() {
        // Eight seconds at 100 frames a second, one of them at 25: the mean is moved by it, the middle part is not.
        let mut times = vec![10.0; 300];
        times.extend(vec![40.0; 25]);
        times.extend(vec![10.0; 400]);
        let mean = 1000.0 * times.len() as f32 / times.iter().sum::<f32>();
        assert!((mean - 90.6).abs() < 0.1 && (steady(&times).unwrap() - 100.0).abs() < 0.5, "{mean} {:?}", steady(&times));
        // One frame of a second and a half among them is one part's alone.
        let mut hitch = vec![10.0; 400];
        hitch.insert(200, 1500.0);
        assert!((steady(&hitch).unwrap() - 100.0).abs() < 0.5, "{:?}", steady(&hitch));
        // Even frames: the same as the mean. Nothing: nothing.
        assert!((steady(&frames(20.0)).unwrap() - 50.0).abs() < 0.01);
        assert_eq!((steady(&[]), steady(&[0.0, f32::NAN]), middle(&[])), (None, None, None));
        assert_eq!((middle(&[3.0, 1.0, 2.0]), middle(&[4.0, 1.0, 2.0, 3.0])), (Some(2.0), Some(2.5)));
    }

    #[test]
    fn a_street_that_fills_up_does_not_hide_what_helps() {
        let file = folder("drift").join("r.txt");
        let mut tune = Tune::new(60, false, fresh);
        // 50 frames a second at first. The steps that do nothing here come out a little slower each, as the street fills; a smaller picture then has
        // 49.5, which is less than the first rounds had and more than the street gives now.
        let ms = |sets: &[(String, String)], probe: bool| match () {
            _ if probe => 14.0,
            _ if !is(sets, "upscaler_mode", "default") && sets.iter().any(|(key, _)| key == "upscaler_mode") && !is(sets, "upscaler_mode", "performance") => 20.2,
            _ if is(sets, "crowd_density", "65%") => 21.0,
            _ if is(sets, "draw_distance", "80%") || is(sets, "texture_detail", "1 level down") => 21.5,
            _ => 20.0,
        };
        // (After the look at the limit the size is "default" again, and "performance" is only that look: what is left is a step of the search.)
        run(&mut tune, &file, ms);
        let found = found(&file);
        assert_eq!(found.sets, [("upscaler_mode".to_owned(), "quality".to_owned())], "{found:?}");
        assert_eq!((found.tried, found.put_back), (5, 4));
        assert!(!found.unsteady, "seven hundredths are within what a street does");
    }

    #[test]
    fn the_goal_wants_the_slow_frames_near_it() {
        let tune = Tune::new(60, false, fresh);
        let m = |fps, p99| Measure { fps, p99, worst: 50.0 };
        assert!(tune.passes(&m(60.0, 20.0)) && tune.passes(&m(59.0, 21.0)));
        assert!(!tune.passes(&m(58.0, 17.0)) && !tune.passes(&m(70.0, 25.0)));
        assert!(Tune::new(40, false, fresh).passes(&m(40.0, 31.0)));
    }

    #[test]
    fn only_whole_results_are_read() {
        let whole = "# tune 60\nlimit = card\nnoise = 2.00\nreached = yes\nbefore = 50.00 24.00 30.00 4096 8192\nafter = 62.50 16.00 16.00 3900 8192\nset upscaler_mode = balanced\nkept draw_distance\nheld texture_detail\ntried crowd_density = 65%: 50.10 put back\ntried upscaler_mode = quality: 55.00 taken\n";
        let found = Found::parse(whole).unwrap();
        assert_eq!((found.goal, found.tried, found.put_back, found.kept.len()), (60, 2, 1, 1));
        assert_eq!(found.held, ["texture_detail"]);
        assert!((found.before.low - 41.67).abs() < 0.01 && found.after.used == 3900);
        for cut in ["", "# cancelled\n", "# no world\n", "# stopped: step 3 did not end within 5 minutes\n", "# Stable 30: reached\n# picked: 30.0 fps\n", "# tune 60\nlimit = card\n", &whole[..whole.find("after").unwrap()]] {
            assert_eq!(Found::parse(cut), None, "{cut}");
        }
    }
}
