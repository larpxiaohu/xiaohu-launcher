//! What runs faster on this PC, found out while somebody plays: the rule alone,
//! without a card, a clock or a file (`xiaohu_gpu::tuner` has those).
//!
//! Licensed under GPL-3.0-or-later.
//!
//! A switch of the layer that changes no picture is on for a short stretch of
//! play and off for the one beside it. Such a pair says little: from one second
//! to the next the scene moves the frame time by more than any switch does. So:
//!
//! - **The order of each pair is drawn by lot.** A switch that does nothing is
//!   then as likely to look faster as slower, whatever the camera, the scene,
//!   the heat or other programs do. No model of the noise is needed.
//! - **Bets, not averages** ([`Bets`]). On the sign of each pair a part of a stake
//!   is bet, more on a clear pair than on a small one. If the switch gives
//!   nothing this is a fair game, and nobody makes 1,000 out of 1 in it more
//!   often than once in 1,000 times, however often one looks. A switch is kept
//!   at [`KEEP`], and dropped as soon as the opposite bet (against a gain worth
//!   having, [`WORTH`]) stands at [`DROP`].
//! - **Twice.** One stretch a second finds a gain soonest ([`QUICK`]), but would
//!   take a switch whose OFF is slow for a second behind each change for a fast
//!   one: that cost is always on one side, and no lot helps. So what looks
//!   faster is proven anew in longer stretches that leave out more ([`CALM`]).
//! - **By turns.** The switches share the play in rounds of a minute, so the
//!   proof stands on several places and times of day; each third of it must say
//!   the same ([`Evidence::everywhere`]).
//! - **Not only the average.** More long frames or less even pictures with the
//!   switch on: it is not kept, however fast.
//! - What is kept stays on while the others are tried, and is tried once more
//!   in a later session.
//!
//! What is found holds for the card, the driver, the version and the place it
//! was found in: ray tracing, upscaler, frame generation, the picture's size
//! ([`Tuner::enter`]).
//!
//! What was on trial when the game ended without saying so is never tried
//! again ([`Tuner::read`]): its name is in the file before its first frame.

/// How the pairs of a switch are played.
#[derive(Clone, Copy, Debug)]
struct Pace {
    /// Left out behind each change: lists already recorded, frames still on
    /// their way, caches that fill.
    skip_us: u64,
    /// At least so many frames, too.
    skip_frames: u32,
    /// The whole stretch.
    stretch_us: u64,
    /// Pairs in one go, a minute or so.
    round: u32,
    /// The least rounds behind a verdict for it.
    rounds: usize,
    /// Without a verdict after so many pairs it makes no difference to be seen.
    most: u32,
    /// The stake it must win.
    enough: f64,
}

const QUICK: Pace = Pace {
    skip_us: 300_000,
    skip_frames: 8,
    stretch_us: 1_000_000,
    round: 30,
    rounds: 1,
    most: 600,
    enough: KEEP,
};
const CALM: Pace = Pace {
    skip_us: 1_500_000,
    skip_frames: 60,
    stretch_us: 2_700_000,
    round: 12,
    rounds: 3,
    most: 240,
    enough: DROP,
};
/// The least frames that count in a stretch.
const LEAST_FRAMES: usize = 16;
/// Frames kept of a stretch at most (it ends by the clock all the same).
const MOST_FRAMES: usize = 512;
/// A frame this long is no frame rate: the pair does not count.
const BROKEN_US: u64 = 250_000;
/// Play must have gone on for so long before a pair begins.
const SETTLED_US: u64 = 1_000_000;
/// And stood still for so long before the file no longer names a switch.
const LEFT_US: u64 = 3_000_000;
/// Pairs of a switch in a session that do not count: programs are made, caches fill.
const WARM_PAIRS: u32 = 3;
/// The same for its long frames.
const WARM_LONG: u32 = 10;
/// Pairs that make a round one: fewer, and the next one goes on with it.
const WHOLE: u32 = 8;
/// With one switch left, so long between two of its rounds.
const PAUSE_US: u64 = 60_000_000;
/// A gain worth having.
const WORTH: f64 = 0.005;
/// The stakes, as logarithms: 1,000 to 1 that it is faster, 20 to 1 that it is
/// not, and 20 to 1 each time it is proven anew.
const KEEP: f64 = 6.907_755;
const DROP: f64 = 2.995_732;
/// The part of the gain that must be there in the later half of the stretches.
const LATE: f64 = 0.3;
/// Frames are of one length within this part of it, and two stretches of one rate
/// within that.
const ONE_LENGTH: f32 = 0.03;
const SAME_RATE: f64 = 0.01;
/// Part of the steps from picture to picture that may be uneven more than before.
const UNEVEN: f64 = 0.03;
/// Where nobody counts the pictures' steps, those of the frames: uneven are two
/// that differ by more than this and by a quarter.
const JUMP_MS: f32 = 3.0;

/// How bold the bets are, as parts of the usual size of a pair.
const BOLD: [f64; 5] = [0.06, 0.12, 0.25, 0.5, 1.0];
/// At most this part of the stake.
const MOST_BET: f64 = 0.9;

/// A stake for each of [`BOLD`], as logarithms.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Bets([f64; BOLD.len()]);

impl Bets {
    /// Bets on `x` over nought, `scale` being the usual size of what came
    /// before (never of `x` itself).
    fn add(&mut self, x: f64, scale: f64) {
        for (stake, bold) in self.0.iter_mut().zip(BOLD) {
            *stake += (bold * x / scale).tanh().clamp(-MOST_BET, MOST_BET).ln_1p();
        }
    }

    /// The logarithm of what one stake shared out among all has become.
    fn worth(&self) -> f64 {
        let most = self.0.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let sum: f64 = self.0.iter().map(|s| (s - most).exp()).sum();
        most + (sum / BOLD.len() as f64).ln()
    }
}

/// How many of the last sizes say what is usual, and what counts before there are any.
const SIZES: usize = 31;
const FIRST_SIZE: f32 = 0.025;
const FIRST_SIZES: usize = 7;

/// The usual size of a pair's difference: the median of the last ones.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Usual {
    last: [f32; SIZES],
    have: usize,
    next: usize,
}

impl Usual {
    fn new(size: f32) -> Self {
        Self { last: [size; SIZES], have: FIRST_SIZES, next: FIRST_SIZES }
    }

    fn value(&self) -> f64 {
        let mut last = self.last;
        f64::from(middle(&mut last[..self.have])).max(1e-4)
    }

    fn add(&mut self, size: f64) {
        self.last[self.next] = size as f32;
        self.next = (self.next + 1) % SIZES;
        self.have = (self.have + 1).min(SIZES);
    }
}

/// The median; the order of `values` is lost. 0 for none.
fn middle(values: &mut [f32]) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    let at = values.len() / 2;
    *values.select_nth_unstable_by(at, f32::total_cmp).1
}

/// The mean frame time of a stretch, a single long frame counting as one and
/// a half usual ones.
fn mean(frames: &mut [f32]) -> f64 {
    let most = 1.5 * middle(frames);
    frames.iter().map(|&ms| f64::from(ms.min(most))).sum::<f64>() / frames.len().max(1) as f64
}

/// Whether something other than the work holds the frames to a rate: the middle
/// eight of ten are of one length. The order of `frames` is lost.
fn held(frames: &mut [f32]) -> bool {
    frames.sort_unstable_by(f32::total_cmp);
    let at = |tenths: usize| frames[frames.len() * tenths / 10];
    !frames.is_empty() && at(9) - at(1) <= ONE_LENGTH * at(5)
}

/// The part of the steps from frame to frame that are uneven, `frames` being in
/// their order.
fn jumps(frames: &[f32]) -> f64 {
    let uneven = |pair: &[f32]| {
        let (short, long) = (pair[0].min(pair[1]), pair[0].max(pair[1]));
        long - short > JUMP_MS && short * 4.0 < long * 3.0
    };
    let count = frames.windows(2).filter(|pair| uneven(pair)).count();
    count as f64 / frames.len().saturating_sub(1).max(1) as f64
}

/// What is known of one switch.
#[derive(Clone, Debug, PartialEq)]
pub struct Evidence {
    faster: Bets,
    not_worth: Bets,
    usual: Usual,
    pairs: u32,
    /// Of each round: the sum of its gains and its pairs.
    rounds: Vec<(f64, u32)>,
    /// The sum of the gains in the later half of the stretches.
    late: f64,
    /// Stretches with a long frame, the switch on and off, and the pairs looked at.
    long: [u32; 3],
    /// Uneven steps more with it on: the sum over the pairs, that of the
    /// squares, how many.
    uneven: [f64; 3],
}

impl Default for Evidence {
    fn default() -> Self {
        Self {
            faster: Bets::default(),
            not_worth: Bets::default(),
            usual: Usual::new(FIRST_SIZE),
            pairs: 0,
            rounds: Vec::new(),
            late: 0.0,
            long: [0; 3],
            uneven: [0.0; 3],
        }
    }
}

impl Evidence {
    fn new_round(&mut self) {
        // (One that a menu or a film cut short is gone on with.)
        if self.rounds.last().is_none_or(|r| r.1 >= WHOLE) {
            self.rounds.push((0.0, 0));
        }
    }

    fn add(&mut self, gain: f64, late: f64) {
        let usual = self.usual.value();
        self.faster.add(gain, usual);
        self.not_worth.add(WORTH - gain, usual);
        self.usual.add(gain.abs());
        self.pairs += 1;
        // For the figure said, a pair far out counts as one a little out.
        let far = 4.0 * usual;
        let gain = gain.clamp(-far, far);
        self.late += late.clamp(-far, far);
        if self.rounds.is_empty() {
            self.new_round();
        }
        if let Some(round) = self.rounds.last_mut() {
            *round = (round.0 + gain, round.1 + 1);
        }
    }

    /// By how much a frame is shorter with it, as a part of it.
    pub fn gain(&self) -> f64 {
        self.rounds.iter().map(|r| r.0).sum::<f64>() / f64::from(self.pairs.max(1))
    }

    /// Whether each third of the rounds, in the order they were played, says
    /// faster.
    fn everywhere(&self) -> bool {
        let n = self.rounds.len();
        n >= 3
            && (0..3).all(|k| {
                let third = &self.rounds[k * n / 3..(k + 1) * n / 3];
                third.iter().map(|r| r.0).sum::<f64>() > 0.0
            })
    }

    /// Whether there are more long frames with it, by so many times what
    /// chance does.
    fn more_long_frames(&self, times: f64) -> bool {
        let [on, off, _] = self.long.map(f64::from);
        on - off > (times * (on + off).sqrt()).max(3.0)
    }

    /// Whether it is as good as sure that there are not many more long frames
    /// with it: not a quarter more, or in less than one stretch in 25.
    fn no_more_long_frames(&self) -> bool {
        let [on, off, pairs] = self.long.map(f64::from);
        on - off + 1.64 * (on + off + 1.0).sqrt() <= (off / 4.0).max(pairs / 25.0)
    }

    fn less_even(&self) -> bool {
        let [sum, squares, n] = self.uneven;
        if n < 10.0 {
            return false;
        }
        let mean = sum / n;
        let error = ((squares / n - mean * mean).max(0.0) / n).sqrt();
        mean > UNEVEN && mean > 2.0 * error
    }

    /// What the pairs say of a switch that stood at `is`, if they say anything.
    fn verdict(&self, is: Is) -> Option<Is> {
        if self.not_worth.worth() >= DROP {
            return Some(Is::Out(Why::NotFaster));
        }
        if self.more_long_frames(4.0) {
            return Some(Is::Out(Why::LongFrames));
        }
        let pace = is.pace();
        let calm = is != Is::Open;
        let won = self.faster.worth() >= pace.enough
            && self.rounds.iter().filter(|r| r.1 >= WHOLE).count() >= pace.rounds
            && (!calm || self.everywhere())
            // (Not yet, that is: more pairs show it, or the last of them.)
            && (is != Is::Likely || self.pairs >= pace.most || self.no_more_long_frames());
        if !won && self.pairs < pace.most {
            return None;
        }
        // (One proven before stays, unless it looks slower now.)
        Some(if !won && !(is.on() && self.gain() > 0.0) {
            Is::Out(Why::NoDifference)
        } else if calm && self.late < LATE * self.gain() * f64::from(self.pairs) {
            // What is saved, is saved only just behind the change.
            Is::Out(Why::NotFaster)
        } else if self.more_long_frames(2.0) {
            Is::Out(Why::LongFrames)
        } else if self.less_even() {
            Is::Out(Why::LessEven)
        } else {
            match is {
                Is::Open => Is::Likely,
                Is::Likely => Is::Kept,
                _ => Is::Sure,
            }
        })
    }

    fn write(&self) -> String {
        fn list(values: &[f64]) -> String {
            let words: Vec<String> = values.iter().map(|v| format!("{v:.5}")).collect();
            words.join(",")
        }
        let rounds: Vec<String> = self.rounds.iter().map(|r| format!("{:.5}:{}", r.0, r.1)).collect();
        format!(
            "usual={:.5} faster={} not={} late={:.5} long={},{},{} uneven={} rounds={}",
            self.usual.value(),
            list(&self.faster.0),
            list(&self.not_worth.0),
            self.late,
            self.long[0],
            self.long[1],
            self.long[2],
            list(&self.uneven),
            rounds.join(","),
        )
    }

    /// `None`: not what [`Self::write`] writes; the switch then begins anew.
    fn read(line: &str) -> Option<Self> {
        fn number(text: &str) -> Option<f64> {
            text.parse::<f64>().ok().filter(|v| v.is_finite())
        }
        fn list<const N: usize>(text: &str) -> Option<[f64; N]> {
            text.split(',').map(number).collect::<Option<Vec<f64>>>()?.try_into().ok()
        }
        let of = |key: &str| {
            line.split_whitespace().find_map(|w| w.strip_prefix(key)?.strip_prefix('='))
        };
        let mut rounds = Vec::new();
        for round in of("rounds")?.split(',').filter(|r| !r.is_empty()) {
            let (sum, count) = round.split_once(':')?;
            rounds.push((number(sum)?, count.parse::<u32>().ok().filter(|&n| n <= QUICK.most)?));
        }
        let long: [f64; 3] = list(of("long")?)?;
        Some(Self {
            faster: Bets(list(of("faster")?)?),
            not_worth: Bets(list(of("not")?)?),
            usual: Usual::new(number(of("usual")?)?.clamp(0.0, 1.0) as f32),
            pairs: rounds.iter().map(|r| r.1).fold(0, u32::saturating_add),
            rounds,
            late: number(of("late")?)?,
            long: long.map(|n| n as u32),
            uneven: list(of("uneven")?)?,
        })
    }
}

/// Why a switch is out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    NotFaster,
    NoDifference,
    LongFrames,
    LessEven,
}

/// Where a switch stands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Is {
    /// Not known yet.
    #[default]
    Open,
    /// Faster in quick pairs, off, and to be proven in calm ones.
    Likely,
    /// On; looked at once more in a later session.
    Kept,
    /// On for good.
    Sure,
    Out(Why),
    /// The game ended without saying so while it was tried: never again.
    Wrong,
}

/// The words of [`Is`] in the file.
const STANDINGS: [(&str, Is); 9] = [
    ("open", Is::Open),
    ("likely", Is::Likely),
    ("kept", Is::Kept),
    ("sure", Is::Sure),
    ("not-faster", Is::Out(Why::NotFaster)),
    ("no-difference", Is::Out(Why::NoDifference)),
    ("long-frames", Is::Out(Why::LongFrames)),
    ("less-even", Is::Out(Why::LessEven)),
    ("wrong", Is::Wrong),
];

impl Is {
    /// Its word in the file and the log.
    pub fn word(self) -> &'static str {
        STANDINGS.iter().find(|(_, is)| *is == self).map_or("open", |(word, _)| word)
    }

    fn of(word: &str) -> Option<Self> {
        STANDINGS.iter().find(|(w, _)| *w == word).map(|(_, is)| *is)
    }

    /// Whether the switch is on.
    pub fn on(self) -> bool {
        matches!(self, Self::Kept | Self::Sure)
    }

    /// Whether nothing is settled yet.
    fn unknown(self) -> bool {
        matches!(self, Self::Open | Self::Likely)
    }

    fn pace(self) -> Pace {
        if self == Self::Open { QUICK } else { CALM }
    }
}

/// What holds the frame rate where a switch can show what it is worth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    Card,
    Processor,
}

/// A switch that may be tried.
#[derive(Clone, Copy, Debug)]
pub struct Candidate {
    pub name: &'static str,
    pub limit: Limit,
    /// Frames left out behind a change, if more than the usual.
    pub skip_frames: u32,
}

impl Candidate {
    /// So many frames behind a change say nothing at all.
    fn behind(&self) -> u32 {
        self.skip_frames.max(QUICK.skip_frames)
    }
}

/// What a present shows of the moment.
#[derive(Clone, Copy, Debug, Default)]
pub struct Look {
    pub now_us: u64,
    /// In play, the window in front, and no limit on the frame rate.
    pub open: bool,
    /// The card is full; else the processor holds the frames up.
    pub card_full: bool,
    /// What must not change within a pair: frame generation, the picture's size.
    pub setting: u64,
    /// Steps from picture to picture so far, and the uneven ones of them.
    pub steps: u64,
    pub uneven: u64,
    /// How often the switch on trial ([`Tuner::trying`]) has done something so far.
    pub did: u64,
    /// The newest state of [`Tuner::text`] that is on the disk ([`Act::Save`]).
    pub saved: u32,
}

/// What is to be done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// Turn the candidate of that number on or off.
    Set(usize, bool),
    /// Write [`Tuner::text`] to the disk; [`Look::saved`] is this number then.
    Save(u32),
    /// A verdict, for the log.
    Said(usize),
}

#[derive(Clone, Debug)]
struct Entry {
    switch: Candidate,
    may: bool,
    is: Is,
    evidence: Evidence,
    /// Kept in an earlier session, and not looked at again yet.
    again: bool,
    /// Pairs of this session.
    pairs: u32,
    rested_us: u64,
    /// [`Look::did`] before its first pair of this session.
    did: u64,
    /// It had nothing to do here in this session.
    idle: bool,
}

impl Entry {
    /// Its line in the file, found in `place`.
    fn line(&self, place: &str) -> String {
        format!(
            "{} {} in={place} gain={:.2}% pairs={} {}",
            self.switch.name,
            self.is.word(),
            100.0 * self.evidence.gain(),
            self.evidence.pairs,
            self.evidence.write()
        )
    }
}

/// The stretch that runs.
#[derive(Clone, Copy, Debug)]
struct Stretch {
    on: bool,
    second: bool,
    since_us: u64,
    /// Presents since the change.
    behind: u32,
    /// [`Look::steps`] and [`Look::uneven`] as its frames began to count.
    steps: Option<(u64, u64)>,
}

/// What a stretch came to: the logarithms of its mean and of that of its later
/// half, whether it had a long frame, whether something holds its frames to a
/// rate, the uneven part of its steps.
#[derive(Clone, Copy, Debug)]
struct Came {
    mean: f64,
    late: f64,
    long: bool,
    held: bool,
    uneven: f64,
}

/// So many ends without a word in a row, and the switch kept last is out.
const STRIKES: u32 = 2;
/// Lines kept of what was found with other settings, the latest first.
const MOST_ELSEWHERE: usize = 40;

/// The rule, fed once a present ([`Self::step`]).
#[derive(Debug)]
pub struct Tuner {
    entries: Vec<Entry>,
    /// Card, driver and version, as the file says them.
    pc: String,
    /// The settings played with, and what was found with others: their name and
    /// the line of the file.
    place: Option<String>,
    elsewhere: Vec<(String, String)>,
    /// What the file says of switches this build does not have, if they went wrong.
    strangers: Vec<String>,
    /// Who is tried now, and the pairs of this round.
    trying: Option<usize>,
    round: u32,
    /// Who was, before a menu, and goes on behind it.
    resume: Option<usize>,
    stretch: Option<Stretch>,
    first: Option<Came>,
    /// The frames of the stretch that count, and those before them: a long one
    /// counts among these too, but not among the first behind the change.
    frames: Vec<f32>,
    early: Vec<f32>,
    last_us: u64,
    /// Since when play goes on (0: it does not), and since when it does not.
    open_us: u64,
    closed_us: u64,
    setting: u64,
    /// The number of the last state to be saved.
    save: u32,
    /// Ends without a word in a row, while something was kept.
    strikes: u32,
    /// The one kept last.
    newest: Option<usize>,
    dice: u64,
    /// What was kept is on.
    kept_on: bool,
    /// The player turned it all off ([`Self::leave`]).
    left: bool,
}

impl Tuner {
    /// The switches, each with whether it may be tried on this PC (its maker's
    /// card, not set by the player). `seed`: for the lots.
    pub fn new(switches: &[(Candidate, bool)], pc: &str, seed: u64) -> Self {
        let entries = switches
            .iter()
            .map(|&(switch, may)| Entry {
                switch,
                may,
                is: Is::Open,
                evidence: Evidence::default(),
                again: false,
                pairs: 0,
                rested_us: 0,
                did: 0,
                idle: false,
            })
            .collect();
        Self {
            entries,
            pc: pc.split_whitespace().collect::<Vec<_>>().join(" "),
            place: None,
            elsewhere: Vec::new(),
            strangers: Vec::new(),
            trying: None,
            round: 0,
            resume: None,
            stretch: None,
            first: None,
            frames: Vec::with_capacity(MOST_FRAMES),
            early: Vec::with_capacity(MOST_FRAMES),
            last_us: 0,
            open_us: 0,
            closed_us: 0,
            setting: 0,
            save: 0,
            strikes: 0,
            newest: None,
            dice: seed | 1,
            kept_on: false,
            left: false,
        }
    }

    /// Takes in the file of the sessions before; what it found comes back with
    /// [`Self::enter`]. What it says of another card, driver or version counts for
    /// nothing but this: a switch that went wrong stays out. The name of a switch
    /// found now to have gone wrong.
    pub fn read(&mut self, text: &str) -> Option<&'static str> {
        let value = |key: &str| {
            text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).map(str::trim)
        };
        let same = value("pc") == Some(self.pc.as_str());
        for line in text.lines().filter_map(|l| l.strip_prefix("switch ")) {
            let mut words = line.split_whitespace();
            let (Some(name), Some(is)) = (words.next(), words.next().and_then(Is::of)) else {
                continue;
            };
            let Some(entry) = self.entries.iter_mut().find(|e| e.switch.name == name) else {
                if is == Is::Wrong {
                    self.strangers.push(line.trim().to_owned());
                }
                continue;
            };
            if is == Is::Wrong {
                entry.is = is;
            } else if same && let Some(place) = words.find_map(|w| w.strip_prefix("in=")) {
                self.elsewhere.push((place.to_owned(), line.trim().to_owned()));
            }
        }
        self.elsewhere.truncate(MOST_ELSEWHERE);
        let number =
            |name: Option<&str>| self.entries.iter().position(|e| Some(e.switch.name) == name);
        let (trying, newest) = (number(value("trying")), number(value("newest")));
        self.newest = newest.filter(|_| same);
        if value("run") != Some("open") {
            return None;
        }
        // The game went down. While one was tried: that one. Else what is kept
        // answers for it only if it happens again.
        let place = value("place");
        let guilty = trying.or_else(|| {
            // What was on in the place it went down in.
            let on = |k: &usize| {
                let entry = &self.entries[*k];
                let kept = |line: &str| {
                    let mut words = line.split_whitespace();
                    words.next() == Some(entry.switch.name)
                        && words.next().and_then(Is::of).is_some_and(Is::on)
                };
                entry.is != Is::Wrong
                    && self.elsewhere.iter().any(|(at, line)| Some(at.as_str()) == place && kept(line))
            };
            let last = self.newest.filter(on).or_else(|| (0..self.entries.len()).rev().find(on))?;
            self.strikes = value("strikes").and_then(|s| s.parse().ok()).unwrap_or(0) + 1;
            (self.strikes >= STRIKES).then_some(last)
        })?;
        self.strikes = 0;
        let entry = &mut self.entries[guilty];
        (entry.is, entry.again) = (Is::Wrong, false);
        Some(entry.switch.name)
    }

    /// The game is played with these settings (one word): everything found with
    /// others goes back, and what was found with these comes on.
    pub fn enter(&mut self, place: &str, acts: &mut Vec<Act>) {
        if self.place.as_deref() == Some(place) {
            return;
        }
        self.all_off(acts);
        if let Some(old) = self.place.replace(place.to_owned()) {
            for e in self.entries.iter().filter(|e| e.is != Is::Wrong) {
                self.elsewhere.insert(0, (old.clone(), e.line(&old)));
            }
        }
        for e in self.entries.iter_mut().filter(|e| e.is != Is::Wrong) {
            let name = e.switch.name;
            let here = self.elsewhere.iter().position(|(at, line)| {
                at == place && line.split_whitespace().next() == Some(name)
            });
            let line = here.map(|at| self.elsewhere.remove(at).1).unwrap_or_default();
            let is = line.split_whitespace().nth(1).and_then(Is::of);
            let (is, evidence) = is.zip(Evidence::read(&line)).unwrap_or_default();
            (e.is, e.evidence, e.again) = (is, evidence, is == Is::Kept);
            (e.pairs, e.rested_us, e.idle) = (0, 0, false);
        }
        self.elsewhere.truncate(MOST_ELSEWHERE);
        // Before anything of ours is on: the run is written down as open.
        self.save(acts);
    }

    /// The file. `running`: while the game runs; the last one of a run that ends
    /// as it should says so.
    pub fn text(&self, running: bool) -> String {
        // (Before the first play nothing of this is on.)
        let running = running && !self.left && self.place.is_some();
        let name = |k: Option<usize>| k.map_or("-", |k| self.entries[k].switch.name);
        let mut text = format!(
            "# Which speed switches this PC runs faster with (XIAOHU_TUNE). Delete this file to begin again.\n\
             pc={}\nplace={}\nrun={}\ntrying={}\nstrikes={}\nnewest={}\n",
            self.pc,
            self.place.as_deref().unwrap_or("-"),
            if running { "open" } else { "ended" },
            name(self.trying.filter(|_| running)),
            if running { self.strikes } else { 0 },
            name(self.newest),
        );
        let place = self.place.as_deref();
        let here = self.entries.iter().filter(|e| place.is_some() || e.is == Is::Wrong);
        let lines = here.map(|e| e.line(place.unwrap_or("-")));
        let others = self.elsewhere.iter().map(|(_, line)| line).chain(&self.strangers);
        for line in lines.chain(others.cloned()) {
            text.push_str(&format!("switch {line}\n"));
        }
        text
    }

    /// One present. What is to be done is added to `acts`.
    pub fn step(&mut self, look: &Look, acts: &mut Vec<Act>) {
        let last = std::mem::replace(&mut self.last_us, look.now_us);
        if self.place.is_none() {
            return;
        }
        if std::mem::take(&mut self.left) {
            // As in [`Self::enter`].
            self.save(acts);
        }
        if last == 0 {
            self.closed_us = look.now_us;
            return;
        }
        if look.saved != self.save {
            // Nothing changes before the disk has it.
            return;
        }
        let took_us = look.now_us.saturating_sub(last);
        if !self.kept_on {
            self.kept_on = true;
            acts.extend((0..self.entries.len()).filter(|&k| self.holds(k)).map(|k| Act::Set(k, true)));
        }
        if !look.open || took_us >= BROKEN_US || look.setting != self.setting {
            self.setting = look.setting;
            if self.open_us != 0 {
                (self.open_us, self.closed_us) = (0, look.now_us);
            }
            if look.open
                && took_us >= BROKEN_US
                && let Some((k, stretch)) = self.trying.zip(self.stretch)
                && self.entries[k].pairs > WARM_LONG
                && stretch.behind >= self.entries[k].switch.behind()
            {
                // No pair, but not forgotten either.
                self.entries[k].evidence.long[usize::from(!stretch.on)] += 1;
            }
            self.stop(acts);
            if !look.open
                && look.now_us.saturating_sub(self.closed_us) >= LEFT_US
                && let Some(k) = self.trying.take()
            {
                // Out of a menu the game is often closed for good. (Else the
                // round goes on behind it: it is no other place.)
                self.resume = Some(k);
                self.save(acts);
            }
            return;
        }
        if self.open_us == 0 {
            self.open_us = look.now_us;
        }
        if look.now_us - self.open_us < SETTLED_US {
            return;
        }
        let Some(k) = self.trying else {
            self.stop(acts);
            self.next(look, acts);
            return;
        };
        let Some(stretch) = self.stretch.as_mut() else {
            let on = self.lot();
            self.begin(k, on, false, look, acts);
            return;
        };
        stretch.behind += 1;
        let since = look.now_us - stretch.since_us;
        let pace = self.entries[k].is.pace();
        if stretch.behind <= self.entries[k].switch.behind() {
            return;
        }
        if stretch.behind <= pace.skip_frames || since < pace.skip_us {
            if self.early.len() < MOST_FRAMES {
                self.early.push(took_us as f32 / 1000.0);
            }
            return;
        }
        let steps = *stretch.steps.get_or_insert((look.steps, look.uneven));
        let (on, second) = (stretch.on, stretch.second);
        if self.frames.len() < MOST_FRAMES {
            self.frames.push(took_us as f32 / 1000.0);
        }
        // (An even number: a frame with work every second time is in both
        // stretches alike.)
        let count = self.frames.len();
        if since < pace.stretch_us || count < LEAST_FRAMES || !count.is_multiple_of(2) {
            return;
        }
        let jumps = jumps(&self.frames);
        let held = held(&mut self.frames.clone());
        // (Before the frames lose their order.)
        let late = mean(&mut self.frames[count / 2..].to_vec()).max(1e-3).ln();
        let limit = 1.5 * middle(&mut self.frames) + 8.0;
        let shown = look.steps.saturating_sub(steps.0);
        let uneven = look.uneven.saturating_sub(steps.1) as f64 / shown.max(1) as f64;
        let came = Came {
            mean: mean(&mut self.frames).max(1e-3).ln(),
            late,
            long: self.early.iter().chain(&self.frames).any(|&ms| ms > limit),
            held,
            uneven: if shown >= 8 { uneven } else { jumps },
        };
        let Some(before) = self.first.take().filter(|_| second) else {
            self.first = Some(came);
            self.begin(k, !on, true, look, acts);
            return;
        };
        self.stretch = None;
        let [with, without] = if on { [came, before] } else { [before, came] };
        let done = self.pair(k, with, without, look);
        if done || self.round >= pace.round {
            self.home(k, acts);
            if done {
                acts.push(Act::Said(k));
            }
            self.next(look, acts);
        } else {
            let on = self.lot();
            self.begin(k, on, false, look, acts);
        }
    }

    /// The game ends as it should: the file's last state. Nothing is on trial
    /// any more.
    pub fn ends(&mut self) -> String {
        self.trying = None;
        self.text(false)
    }

    /// Everything this has turned on is to be turned off, as the player turns
    /// the whole thing off; the next [`Self::step`] begins from what is kept.
    pub fn leave(&mut self, acts: &mut Vec<Act>) {
        self.all_off(acts);
        if self.place.is_some() {
            self.left = true;
            self.save(acts);
        }
    }

    fn all_off(&mut self, acts: &mut Vec<Act>) {
        let tried = self.trying.filter(|_| self.stretch.is_some());
        let on = |k: &usize| (self.kept_on && self.holds(*k)) || tried == Some(*k);
        acts.extend((0..self.entries.len()).filter(on).map(|k| Act::Set(k, false)));
        (self.stretch, self.first, self.trying, self.resume) = (None, None, None, None);
        (self.last_us, self.open_us, self.round, self.kept_on) = (0, 0, 0, false);
    }

    /// How many were tried to an end, of how many, and how many are on.
    pub fn counts(&self) -> (usize, usize, usize) {
        let mut counts = (0, 0, 0);
        for e in self.entries.iter().filter(|e| e.may && !e.idle) {
            counts.0 += usize::from(!e.is.unknown());
            counts.1 += 1;
            counts.2 += usize::from(e.is.on());
        }
        counts
    }

    /// Which switch is on trial.
    pub fn trying(&self) -> Option<usize> {
        self.trying
    }

    /// Whether a switch is being tried at this very moment.
    pub fn runs(&self) -> bool {
        self.stretch.is_some()
    }

    /// Whether there is something to try, as soon as the game is played.
    pub fn waits(&self, card_full: bool) -> bool {
        (0..self.entries.len()).any(|k| self.wants(k, card_full))
    }

    /// Name, standing, gain and pairs of a candidate, for the log.
    pub fn about(&self, k: usize) -> (&'static str, Is, f64, u32) {
        let e = &self.entries[k];
        (e.switch.name, e.is, e.evidence.gain(), e.evidence.pairs)
    }

    /// Whether it is on while nobody tries it.
    fn holds(&self, k: usize) -> bool {
        self.entries[k].may && self.entries[k].is.on()
    }

    /// Whether there is something to find out about it, now.
    fn wants(&self, k: usize, card_full: bool) -> bool {
        let e = &self.entries[k];
        e.may
            && !e.idle
            && (e.is.unknown() || (e.is == Is::Kept && e.again))
            && card_full == (e.switch.limit == Limit::Card)
    }

    /// Goes to the next one that wants play, those not known yet first, of
    /// them the one that rested longest.
    fn next(&mut self, look: &Look, acts: &mut Vec<Act>) {
        if let Some(k) = self.resume.take().filter(|&k| self.wants(k, look.card_full)) {
            self.trying = Some(k);
            self.save(acts);
            return;
        }
        let was = self.trying.take();
        if let Some(k) = was {
            self.entries[k].rested_us = look.now_us;
        }
        self.round = 0;
        let next = (0..self.entries.len())
            .filter(|&k| self.wants(k, look.card_full))
            .min_by_key(|&k| (!self.entries[k].is.unknown(), self.entries[k].rested_us, k))
            .filter(|&k| {
                let rested = self.entries[k].rested_us;
                was.is_some_and(|w| w != k) || rested == 0 || look.now_us - rested >= PAUSE_US
            });
        self.trying = next;
        if let Some(k) = next {
            let e = &mut self.entries[k];
            if e.again && e.pairs == 0 {
                // Looked at with fresh eyes.
                e.evidence = Evidence::default();
            }
            e.evidence.new_round();
        }
        if next != was {
            self.save(acts);
        }
    }

    fn begin(&mut self, k: usize, on: bool, second: bool, look: &Look, acts: &mut Vec<Act>) {
        self.frames.clear();
        self.early.clear();
        if self.entries[k].pairs == 0 && !second {
            self.entries[k].did = look.did;
        }
        self.stretch = Some(Stretch { on, second, since_us: look.now_us, behind: 0, steps: None });
        acts.push(Act::Set(k, on));
    }

    /// The pair that runs counts for nothing, and the switch goes back.
    fn stop(&mut self, acts: &mut Vec<Act>) {
        self.first = None;
        if self.stretch.take().is_some()
            && let Some(k) = self.trying
        {
            self.home(k, acts);
        }
    }

    fn home(&mut self, k: usize, acts: &mut Vec<Act>) {
        acts.push(Act::Set(k, self.holds(k)));
    }

    /// A whole pair, with the switch and without; whether that settles it.
    fn pair(&mut self, k: usize, with: Came, without: Came, look: &Look) -> bool {
        self.round += 1;
        if with.held && without.held && (with.mean - without.mean).abs() < SAME_RATE {
            // A limit of the driver's or another program's: nothing can be
            // faster here, and that says nothing of the switch.
            return false;
        }
        let e = &mut self.entries[k];
        e.pairs += 1;
        if e.pairs <= WARM_PAIRS {
            // Nothing to do for it here: no play is spent on it.
            e.idle = e.pairs == WARM_PAIRS && look.did == e.did;
            return e.idle;
        }
        if e.pairs > WARM_LONG {
            e.evidence.long[0] += u32::from(with.long);
            e.evidence.long[1] += u32::from(without.long);
            e.evidence.long[2] += 1;
        }
        let more = with.uneven - without.uneven;
        let [sum, squares, n] = &mut e.evidence.uneven;
        (*sum, *squares, *n) = (*sum + more, *squares + more * more, *n + 1.0);
        e.evidence.add(without.mean - with.mean, without.late - with.late);
        let Some(is) = e.evidence.verdict(e.is) else { return false };
        (e.is, e.again) = (is, false);
        if is == Is::Likely {
            let Evidence { long, uneven, .. } = e.evidence;
            e.evidence = Evidence { long, uneven, ..Evidence::default() };
        }
        if is == Is::Kept {
            self.newest = Some(k);
        }
        true
    }

    fn save(&mut self, acts: &mut Vec<Act>) {
        self.save = self.save.wrapping_add(1).max(1);
        acts.push(Act::Save(self.save));
    }

    /// Heads or tails (xorshift64*, its highest bit).
    fn lot(&mut self) -> bool {
        self.dice ^= self.dice >> 12;
        self.dice ^= self.dice << 25;
        self.dice ^= self.dice >> 27;
        self.dice.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 63 != 0
    }
}

#[cfg(test)]
#[path = "tune/tests.rs"]
mod tests;
