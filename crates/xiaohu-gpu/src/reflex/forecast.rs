//! `XIAOHU_BRAIN_NEURAL` ("Neural forecast" in the menu; off by default): when
//! will the card be done with the frame of the tick that is about to begin? The
//! hold ([`super::hold`]) starts the tick by that.
//!
//! Licensed under GPL-3.0-or-later.
//!
//! The card is two or three frames behind a tick. The hold's own answer is the
//! usual time of a frame for each of them. Here a small neural network gives it,
//! from the times of the last frames, how long each waited at the card, how
//! many lists it had, and which of those under way have been sent by when
//! ([`Forecast::inputs`]). It was taught outside the game, from traces
//! (`tools/neural/forecast.py`, `forecast.md`). A last layer behind it learns while
//! the game runs how far it is off here ([`super::learns`]).
//!
//! **It can only be used where it is the better one.** At each tick both answers
//! are written down, and when the card is done with that frame, how far each
//! was off ([`Trial`]). The hold goes by the network only while it was nearer over
//! the last [`TRIED`] frames, with checks for uneven ticks and large errors
//! ([`Trial::add`]). Otherwise it uses its own answer, as without the switch.
//! The network's answer is held to a band
//! around that one ([`EARLIER`], [`LATER`]).
//!
//! Another network takes this one's place with its file alone (`forecast.bin`), as
//! long as it takes the same inputs and gives the same outputs. One that remembers
//! (gated recurrent, a convolution over frames) is asked once a tick, the
//! others again when the card finishes a frame while the tick waits.
//!
//! Nothing here is locked, allocated ([`Forecast::new`] once) or waited for.

use super::learns::Learns;
use crate::brain::net::Net;

static WEIGHTS: &[u8] = include_bytes!("forecast.bin");
/// `inputs` in `tools/neural/forecast.py` is their list.
const INPUTS: usize = 43;
/// The time of this tick's frame, the next, the 4th and the 8th, one that means
/// nothing yet, and [`UNTIL`].
const OUTPUTS: usize = 6;
/// Until the card is done with this tick's frame: by so many of the usual times
/// of a frame later than the hold's own answer.
const UNTIL: usize = 5;
/// The network is believed so far, in usual times of a frame.
const EARLIER: f32 = 0.5;
const LATER: f32 = 1.0;

const KEPT: usize = 256;
/// Frames whose times go in one by one.
const LAST: usize = 16;
/// The median is taken over so long, and of so many frames at least.
const WINDOW_US: u64 = 2_000_000;
const WINDOW_LEAST: usize = 30;
/// A longer time between two frames is a hitch or a load, a shorter one none.
const LONG_US: u64 = 60_000;
const SHORT_US: u64 = 500;
/// No frame for so long is a load.
const LOAD_US: u64 = 500_000;

/// Frames the two answers are compared over.
const TRIED: usize = 256;
/// With fewer the network is not used yet.
const TRIED_LEAST: usize = 128;
/// So much is badly off.
const BADLY_US: u16 = 3_000;

/// A frame, by its number; times in us, 0: not yet.
#[derive(Clone, Copy, Default)]
struct Frame {
    number: u64,
    ticked: u64,
    sent: u64,
    landed: u64,
    /// From the end of the frame before it to its own, at the card; 0: not known.
    took: u64,
    lists: u32,
    bet: Option<Bet>,
}

/// When the card would be done with a frame, as its tick began.
#[derive(Clone, Copy)]
struct Bet {
    /// By the hold's own answer.
    usual: u64,
    said: Said,
}

/// What the last layer goes by: 1, the beats of two and of four frames, and the
/// network's own answer.
const SEEN: usize = 5;

/// The network's last answer.
#[derive(Clone, Copy)]
struct Said {
    number: u64,
    /// The newest frame the card had finished then.
    landed: u64,
    /// With what the last layer added.
    end: u64,
    /// The usual time of a frame then, in us.
    usual: u64,
    /// The network's own answer: so many usual times later than the hold's.
    share: f32,
    seen: [f32; SEEN],
}

/// What is seen where the network says `share` for frame `number`; all of about one size.
fn seen(number: u64, share: f32) -> [f32; SEEN] {
    let (two, four, off) = match number % 4 {
        0 => (0.3, 0.3, 0.0),
        1 => (-0.3, 0.0, 0.3),
        2 => (0.3, -0.3, 0.0),
        _ => (-0.3, 0.0, -0.3),
    };
    [0.3, two, four, off, share.clamp(-0.3, 0.3) * 10.0]
}

/// Who was nearer, and whose ticks would have been the more even ones.
struct Trial {
    /// A frame each: how far the hold's own answer and the network's were off, and by
    /// how much each error differs from the one of the frame before, in us.
    ///
    /// The second pair is what is seen: a tick that comes as much too late as the last
    /// one is even. A network that is nearer on average, but off to the other side each
    /// time, would make the game's steps rougher than the rule does.
    off: [[u16; 4]; TRIED],
    sums: Sums,
    len: usize,
    at: usize,
    /// The last frame compared, and both errors, with their signs.
    last: Option<(u64, [i64; 2])>,
    uses: bool,
}

/// The sums over the frames compared, of the rule and of the network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sums {
    off: [u32; 2],
    uneven: [u32; 2],
    badly: [u32; 2],
}

impl Sums {
    const ZERO: Self = Self {
        off: [0; 2],
        uneven: [0; 2],
        badly: [0; 2],
    };

    fn replace(&mut self, old: [u16; 4], new: [u16; 4]) {
        // Each sum fits even when multiplied by 101 (256 * 60,000 * 101).
        for who in 0..2 {
            self.off[who] = self.off[who] - u32::from(old[who]) + u32::from(new[who]);
            self.uneven[who] =
                self.uneven[who] - u32::from(old[who + 2]) + u32::from(new[who + 2]);
            self.badly[who] = self.badly[who] - u32::from(old[who] > BADLY_US)
                + u32::from(new[who] > BADLY_US);
        }
    }
}

impl Trial {
    const fn new() -> Self {
        Self {
            off: [[0; 4]; TRIED],
            sums: Sums::ZERO,
            len: 0,
            at: 0,
            last: None,
            uses: false,
        }
    }

    /// Frame `number` was done so much later (us) than each had said.
    fn add(&mut self, number: u64, late: [i64; 2]) {
        let before = self
            .last
            .replace((number, late))
            .filter(|&(last, _)| last.checked_add(1) == Some(number))
            .map_or(late, |(_, before)| before);
        let [rule, net] = [0, 1].map(|who| {
            let us = |us: u64| us.min(60_000) as u16;
            (
                us(late[who].unsigned_abs()),
                us(late[who].abs_diff(before[who])),
            )
        });
        let new = [rule.0, net.0, rule.1, net.1];
        let old = std::mem::replace(&mut self.off[self.at], new);
        self.sums.replace(old, new);
        self.at = (self.at + 1) % TRIED;
        self.len = (self.len + 1).min(TRIED);
        let Sums { off, uneven, badly } = self.sums;
        self.uses = if self.uses {
            // (Two frames more, or a hundredth, are chance.)
            off[1] < off[0] && uneven[1] * 100 <= uneven[0] * 101 && badly[1] <= badly[0] + 2
        } else {
            self.len >= TRIED_LEAST
                && off[1] * 100 < off[0] * 98
                && uneven[1] <= uneven[0]
                && badly[1] <= badly[0]
        };
    }

    #[cfg(test)]
    fn counted_again(&self) -> Sums {
        let mut sums = Sums::ZERO;
        for frame in &self.off[..self.len] {
            for who in 0..2 {
                sums.off[who] += u32::from(frame[who]);
                sums.uneven[who] += u32::from(frame[who + 2]);
                sums.badly[who] += u32::from(frame[who] > BADLY_US);
            }
        }
        sums
    }
}

pub(super) struct Forecast {
    net: Net,
    frames: Box<[Frame; KEPT]>,
    /// The newest frame the card is done with; 0: none.
    newest: u64,
    /// Keep this even if ticks without frame generation overwrite the frame's slot.
    last_at: u64,
    /// The newest frame whose time is not known or that took too long: what was
    /// said before it had finished is not compared.
    broken: u64,
    said: Option<Said>,
    learns: Learns<SEEN>,
    /// The network and the last layer are to forget what they remember.
    anew: bool,
    /// The size the title renders at, as one number; 0: not known.
    size: u64,
    trial: Trial,
    /// For the log: ticks since the last line, and those the network was used for.
    ticks: u64,
    used: u64,
    used_this_tick: bool,
}

impl std::fmt::Debug for Forecast {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Forecast")
            .field("newest", &self.newest)
            .field("uses", &self.trial.uses)
            .finish_non_exhaustive()
    }
}

fn ms(us: u64) -> f32 {
    us as f32 / 1000.0
}

/// The middle one, or between the middle two.
fn median(values: &mut [u32]) -> f32 {
    let half = values.len() / 2;
    let odd = values.len() % 2 == 1;
    let (below, &mut middle, _) = values.select_nth_unstable(half);
    match below.iter().max() {
        Some(&other) if !odd => (middle as f32 + other as f32) / 2.0,
        _ => middle as f32,
    }
}

impl Forecast {
    pub fn new() -> Result<Self, &'static str> {
        let net = Net::load(WEIGHTS)?;
        if net.inputs() != INPUTS || net.outputs() != OUTPUTS {
            return Err("it does not take these inputs or gives other outputs");
        }
        Ok(Self {
            net,
            frames: Box::new([Frame::default(); KEPT]),
            newest: 0,
            last_at: 0,
            broken: 0,
            said: None,
            learns: Learns::new(),
            anew: false,
            size: 0,
            trial: Trial::new(),
            ticks: 0,
            used: 0,
            used_this_tick: false,
        })
    }

    fn frame(&self, number: u64) -> Option<&Frame> {
        let frame = &self.frames[(number % KEPT as u64) as usize];
        (frame.number == number && number != 0).then_some(frame)
    }

    fn frame_mut(&mut self, number: u64) -> Option<&mut Frame> {
        let frame = &mut self.frames[(number % KEPT as u64) as usize];
        (frame.number == number && number != 0).then_some(frame)
    }

    /// The tick of frame `number` starts now. `landed`: the newest frame the card
    /// is done with, `usual`: when it will be done with this one by the hold's own
    /// answer.
    pub fn ticked(&mut self, number: u64, now: u64, landed: u64, usual: u64) {
        let said = self.said.filter(|said| {
            said.number == number && (said.landed == landed || self.net.remembers())
        });
        self.ticks += 1;
        self.used += u64::from(std::mem::take(&mut self.used_this_tick));
        self.frames[(number % KEPT as u64) as usize] = Frame {
            number,
            ticked: now,
            bet: said.map(|said| Bet { usual, said }),
            ..Frame::default()
        };
    }

    /// All of frame `number` has gone to the card, in `lists` lists of the title's
    /// (0: not counted).
    pub fn sent(&mut self, number: u64, now: u64, lists: u32) {
        if let Some(frame) = self.frame_mut(number) {
            (frame.sent, frame.lists) = (now, lists);
        }
    }

    /// The card is done with frame `number`.
    pub fn landed(&mut self, number: u64, at: u64) {
        // (Also where frames are missing in between.)
        let last = std::mem::replace(&mut self.last_at, at);
        if last != 0 && at.saturating_sub(last) >= LOAD_US {
            self.rests();
        }
        let took = self
            .frame(number.saturating_sub(1))
            .filter(|before| before.landed != 0)
            .map_or(0, |before| at.saturating_sub(before.landed));
        self.newest = self.newest.max(number);
        if took <= SHORT_US || took >= LONG_US {
            self.broken = number;
        }
        let broken = self.broken;
        let Some(frame) = self.frame_mut(number) else {
            return;
        };
        (frame.landed, frame.took) = (at, took);
        let bet = frame.bet.take().filter(|bet| bet.said.landed >= broken);
        if let Some(Bet { usual, said }) = bet {
            let late = |said: u64| {
                let off = at.abs_diff(said).min(i64::MAX as u64 / 4) as i64;
                if at < said { -off } else { off }
            };
            self.trial.add(number, [late(usual), late(said.end)]);
            if let Some(from) = self.frame(said.landed).map(|frame| frame.landed)
                && said.usual != 0
            {
                let frames = at.saturating_sub(from) as f32 / said.usual as f32;
                let share = frames - number.saturating_sub(said.landed) as f32;
                self.learns
                    .learn(&said.seen, share.clamp(-EARLIER, LATER) - said.share);
            }
        }
    }

    /// The title goes its own way (a cutscene, a menu): nothing is asked, and what
    /// was remembered from before says nothing of what comes after.
    pub fn rests(&mut self) {
        if self.anew {
            return;
        }
        self.said = None;
        self.anew = true;
        // The new last layer has to earn its own verdict. An old frame can finish
        // even after our first new answer, so discard its bet now. Keep the times
        // for the rolling input window. Do this just once while the title rests.
        self.trial = Trial::new();
        for frame in self.frames.iter_mut() {
            frame.bet = None;
        }
    }

    /// The title renders at `size` now: in another one its frames take another time.
    pub fn renders_at(&mut self, size: u64) {
        let before = std::mem::replace(&mut self.size, size);
        if before != 0 && before != size {
            self.rests();
        }
    }

    /// Works out when the card will be done with frame `number`, whose tick waits;
    /// `usual`: the usual time of a frame. Once for what is known: asked again it does
    /// nothing until the card has finished another frame.
    pub fn look(&mut self, number: u64, now: u64, usual: u64) {
        let landed = self.newest;
        if self.said.is_some_and(|said| {
            said.number == number && (said.landed == landed || self.net.remembers())
        }) {
            return;
        }
        self.said = None;
        let Some(at) = self
            .frame(landed)
            .map(|frame| frame.landed)
            .filter(|&at| at != 0)
        else {
            return;
        };
        let Some(inputs) = self.inputs(number, now, usual) else {
            return;
        };
        if std::mem::take(&mut self.anew) {
            self.net.reset();
            self.learns.forget();
        }
        let mut outputs = [0.0; OUTPUTS];
        if !self.net.step(&inputs, &mut outputs) || !outputs[UNTIL].is_finite() {
            return;
        }
        let share = outputs[UNTIL].clamp(-EARLIER, LATER);
        let seen = seen(number, share);
        let whole = (share + self.learns.says(&seen)).clamp(-EARLIER, LATER);
        let frames = number.saturating_sub(landed) as f32 + whole;
        // (A float cast to a whole number stays within its range.)
        let end = at.saturating_add((frames * usual as f32) as u64);
        self.said = Some(Said {
            number,
            landed,
            end,
            usual,
            share,
            seen,
        });
    }

    /// When the card will be done with frame `number`, if the network is to be gone by.
    pub fn end(&self, number: u64) -> Option<u64> {
        self.said
            .filter(|said| self.trial.uses && said.number == number)
            .map(|said| said.end)
    }

    /// Count a tick once, even when a completion wakes it to ask again. Merely
    /// testing the network while the hold is idle does not count as using it.
    pub fn use_end(&mut self, number: u64) -> Option<u64> {
        let end = self.end(number)?;
        self.used_this_tick = true;
        Some(end)
    }

    /// What is known at `now`, before tick `number`; `usual`: the usual time of a frame.
    /// `None` while too little is. All of it as shares of the usual time, so that a
    /// quick card and a slow one look alike.
    fn inputs(&self, number: u64, now: u64, usual: u64) -> Option<[f32; INPUTS]> {
        let k = self.newest;
        let newest = self.frame(k).filter(|frame| frame.landed != 0)?;
        if usual == 0 || !super::hold::AHEAD.contains(&number.saturating_sub(k)) {
            return None;
        }
        let rule = ms(usual);
        let mut window = [0u32; KEPT];
        let mut len = 0;
        for back in 0..KEPT as u64 {
            let Some(frame) = k.checked_sub(back).and_then(|n| self.frame(n)) else {
                break;
            };
            if frame.landed == 0 || frame.landed.saturating_add(WINDOW_US) < newest.landed {
                break;
            }
            if frame.took > SHORT_US && frame.took < LONG_US {
                window[len] = frame.took as u32;
                len += 1;
            }
        }
        if len < WINDOW_LEAST {
            return None;
        }
        let back = |i: usize| (k > i as u64).then(|| self.frame(k - i as u64)).flatten();
        let mut x = [0.0f32; INPUTS];
        let mut at = 0;
        let mut put = |v: f32| {
            // (NaN cannot come up: no number here is divided by 0.)
            x[at] = v.clamp(-8.0, 8.0);
            at += 1;
        };
        // The network was taught with frames whose sending was seen: without it, no answer.
        // (The next ones under way may well not have been sent yet.)
        if (0..4).any(|i| back(i).is_none_or(|frame| frame.sent == 0)) {
            return None;
        }
        let last: [f32; LAST] = std::array::from_fn(|i| match back(i).map_or(0, |f| f.took) {
            0..=SHORT_US => 0.0,
            took => ms(took.min(LONG_US)) / rule - 1.0,
        });
        for v in last {
            put(v.clamp(-0.6, 1.5));
        }
        put(last[..4].iter().sum::<f32>() / 4.0);
        put(last[..8].iter().sum::<f32>() / 8.0);
        put(median(&mut window[..len]) / 1000.0 / rule - 1.0);
        let lists: [f32; 4] = std::array::from_fn(|i| back(i).map_or(0.0, |f| f.lists as f32));
        let mean = (lists.iter().sum::<f32>() / 4.0).max(1.0);
        let counted = lists.iter().all(|&n| n > 0.0);
        let more = |n: f32| if counted { n / mean - 1.0 } else { 0.0 };
        for n in lists {
            put(more(n));
        }
        for q in (1..4).map(|under_way| k.saturating_add(under_way)) {
            let frame = self
                .frame(q)
                .filter(|f| q < number && f.sent != 0 && f.sent <= now);
            put(if frame.is_some() { 1.0 } else { 0.0 });
            put(frame.map_or(0.0, |f| more(f.lists as f32)));
            put(frame.map_or(0.0, |f| (ms(now - f.sent) / rule).min(3.0)));
            put(frame.map_or(0.0, |f| {
                (ms(f.sent.saturating_sub(f.ticked)).min(300.0) / rule).min(6.0)
            }));
        }
        for i in 0..4 {
            put(back(i).filter(|f| f.sent != 0).map_or(0.0, |f| {
                (ms(f.landed.saturating_sub(f.sent)).min(200.0) / rule).min(4.0)
            }));
        }
        put((ms(newest.sent.saturating_sub(newest.ticked)).min(300.0) / rule).min(6.0));
        put((ms(now.saturating_sub(newest.landed)) / rule).min(3.0));
        put((number - k) as f32);
        put(self.frame(number - 1).map_or(0.0, |before| {
            (ms(now.saturating_sub(before.ticked)) / rule - 1.0).clamp(-1.0, 2.0)
        }));
        debug_assert_eq!(at, INPUTS);
        Some(x)
    }

    /// For tests: as if the two answers had been compared and one had won, or never.
    #[cfg(test)]
    pub fn judged(&mut self, uses: Option<bool>) {
        self.trial = Trial::new();
        self.trial.uses = uses == Some(true);
    }

    /// For the log: who is gone by, and how far each was off.
    pub fn says(&mut self) -> String {
        let (ticks, used) = (
            std::mem::take(&mut self.ticks),
            std::mem::take(&mut self.used),
        );
        if self.trial.len == 0 {
            return "rule (nothing to compare yet)".to_owned();
        }
        let Sums { off, uneven, badly } = self.trial.sums;
        let mean = |sum: u32| f64::from(sum) / 1000.0 / self.trial.len as f64;
        format!(
            "{} (network / rule: off by {:.2} / {:.2} ms, uneven by {:.2} / {:.2} ms, over 3 ms off \
             {} / {} of {}; network used for {used} of {ticks} ticks)",
            if self.trial.uses { "network" } else { "rule" },
            mean(off[1]),
            mean(off[0]),
            mean(uneven[1]),
            mean(uneven[0]),
            badly[1],
            badly[0],
            self.trial.len,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Written by `tools/neural/forecast.py`: a stretch of a real run, and what the
    /// Python side makes of 500 questions in it.
    const RUN: &[u8] = include_bytes!("forecast-test.bin");

    struct Bytes<'a>(&'a [u8]);

    impl Bytes<'_> {
        fn take<const N: usize>(&mut self) -> [u8; N] {
            let (now, rest) = self.0.split_first_chunk::<N>().expect("the file is whole");
            self.0 = rest;
            *now
        }

        fn long(&mut self) -> u64 {
            u64::from_le_bytes(self.take())
        }

        fn word(&mut self) -> u32 {
            u32::from_le_bytes(self.take())
        }

        fn floats<const N: usize>(&mut self) -> [f32; N] {
            std::array::from_fn(|_| f32::from_le_bytes(self.take()))
        }
    }

    /// Far enough from 0, which means "not yet", and a frame's number likewise.
    const START: u64 = 10_000_000;

    #[test]
    fn the_same_numbers_as_in_python() {
        let mut file = Bytes(RUN);
        let (frames, moments) = (file.word(), file.word());
        assert_eq!(moments, 500);
        let run: Vec<[u64; 4]> = (0..frames)
            .map(|_| {
                let [tick, sent, done] = std::array::from_fn(|_| file.long());
                [tick, sent, done, u64::from(file.word())]
            })
            .collect();
        let mut forecast = Forecast::new().expect("the weights in the tree");
        // (So the beat of four is the same as there, and no frame has the number 0.)
        const FIRST: u64 = 4;
        let (mut ticked, mut sent, mut landed) = (0, 0, 0);
        let mut added = 0;
        for _ in 0..moments {
            let t = START + file.long();
            let [m, k, rule, is_tick] = std::array::from_fn(|_| u64::from(file.word()));
            let wanted: [f32; INPUTS] =
                std::array::from_fn(|_| f32::from(i16::from_le_bytes(file.take())) / 4000.0);
            let (answers, [whole]) = (file.floats::<OUTPUTS>(), file.floats());
            // What had happened by then, and no more. (The ticks asked about are done below.)
            while ticked < m {
                forecast.ticked(ticked + FIRST, START + run[ticked as usize][0], 0, 0);
                ticked += 1;
            }
            while sent < m && START + run[sent as usize][1] <= t {
                let [_, at, _, lists] = run[sent as usize];
                forecast.sent(sent + FIRST, START + at, lists as u32);
                sent += 1;
            }
            while landed <= k {
                forecast.landed(landed + FIRST, START + run[landed as usize][2]);
                landed += 1;
            }
            let number = m + FIRST;
            let inputs = forecast.inputs(number, t, rule).expect("enough is known");
            for (i, (got, want)) in inputs.iter().zip(wanted).enumerate() {
                assert!(
                    (got - want).abs() < 4e-4,
                    "tick {m}, input {i}: {got} for {want}"
                );
            }
            // (There each question is answered anew, here only behind another frame's end.)
            forecast.said = None;
            forecast.look(number, t, rule);
            let said = forecast.said.expect("an answer");
            let share = answers[UNTIL].clamp(-EARLIER, LATER);
            assert!((said.share - share).abs() < 1e-3, "tick {m}");
            let want = run[k as usize][2] as f32 + ((m - k) as f32 + whole) * rule as f32;
            let off = (said.end - START) as f32 - want;
            assert!(off.abs() < 40.0, "tick {m}: {off} us");
            added += u32::from((whole - share).abs() > 0.005);
            if is_tick != 0 {
                assert_eq!(ticked, m);
                forecast.ticked(number, t, k + FIRST, 0);
                ticked += 1;
            }
        }
        assert!(file.0.is_empty());
        assert!(added > 100, "the last layer hardly learned: {added}");
    }

    #[test]
    fn behind_a_load_a_cutscene_or_another_size_it_begins_anew() {
        let taught = || {
            let mut forecast = Forecast::new().unwrap();
            play(&mut forecast, 1, 400, 20_000, |_| 0);
            // (The frames just played taught it as well, so it is sure of itself by now and a
            // new beat takes it longer: a tenth between the two is 0.060 after 400, 0.097 after 1200.)
            for n in 0..1_200 {
                let off = if n % 2 == 0 { 0.05 } else { -0.05 };
                forecast.learns.learn(&seen(n, 0.0), off);
            }
            forecast
        };
        let learned = |forecast: &Forecast| {
            let [even, odd] = [400, 401].map(|n| forecast.learns.says(&seen(n, 0.0)));
            (even - odd).abs()
        };
        let mut forecast = taught();
        assert!(learned(&forecast) > 0.08, "{}", learned(&forecast));
        // A long frame that is no load: what was learned stays.
        let (next, now) = (forecast.newest + 1, START + 401 * 20_000);
        forecast.landed(next, now + 200_000);
        forecast.look(next + 3, now + 201_000, 20_000);
        assert!(!forecast.anew && learned(&forecast) > 0.08);
        forecast.landed(next + 1, now + 200_000 + LOAD_US);
        assert!(forecast.anew);
        forecast.look(next + 3, now + 201_000 + LOAD_US, 20_000);
        assert!(!forecast.anew && forecast.said.is_some());
        assert_eq!(learned(&forecast), 0.0);
        // And a cutscene, from which frames land that were asked about before it.
        let mut forecast = taught();
        forecast.rests();
        forecast.landed(forecast.newest + 1, START + 401 * 20_000);
        forecast.look(401, START + 401 * 20_000 + 1_000, 20_000);
        assert_eq!(learned(&forecast), 0.0);
        // And a size, but not the first one known.
        forecast.renders_at(7);
        assert!(!forecast.anew);
        forecast.renders_at(7);
        assert!(!forecast.anew);
        forecast.renders_at(8);
        assert!(forecast.anew);
    }

    /// Frames of `period` us; each tick is asked, and each frame lands when `end` says.
    fn play(
        forecast: &mut Forecast,
        from: u64,
        count: u64,
        period: u64,
        wild: impl Fn(u64) -> u64,
    ) {
        for n in from..from + count {
            let now = START + n * period;
            forecast.look(n, now, period);
            let landed = forecast.newest;
            let usual = forecast
                .frame(landed)
                .map_or(0, |f| f.landed + (n - landed) * period);
            forecast.ticked(n, now, landed, usual);
            forecast.sent(n, now + period, 200);
            if n > 2 {
                forecast.landed(n - 2, now + 500 + wild(n));
            }
        }
    }

    #[test]
    fn a_late_frame_cannot_teach_the_new_layer_or_vote_for_it() {
        for resize in [false, true] {
            let mut forecast = Forecast::new().unwrap();
            play(&mut forecast, 1, 400, 20_000, |_| 0);
            assert!(forecast.frame(399).unwrap().bet.is_some());
            forecast.trial.uses = true;
            assert!(forecast.end(400).is_some());
            if resize {
                forecast.renders_at(7);
                forecast.renders_at(8);
            } else {
                forecast.rests();
            }
            assert_eq!(forecast.end(400), None);
            // The first question can have the same frame number as before the
            // change if the title built nothing. It must get a fresh answer.
            let now = START + 401 * 20_000;
            forecast.look(400, now, 20_000);
            assert!(forecast.said.is_some() && !forecast.anew);
            assert_eq!(forecast.end(400), None);
            forecast.landed(399, now + 7_000);
            assert_eq!(forecast.trial.len, 0);
            assert_eq!(forecast.learns.says(&seen(399, 0.1)), 0.0);
        }
    }

    #[test]
    fn a_load_is_seen_even_if_the_last_frame_was_overwritten() {
        let mut forecast = Forecast::new().unwrap();
        play(&mut forecast, 1, 400, 20_000, |_| 0);
        let at = forecast.last_at;
        let next = forecast.newest + KEPT as u64;
        forecast.ticked(next, at + LOAD_US, 0, 0);
        assert!(forecast.frame(forecast.newest).is_none());
        forecast.landed(next, at + LOAD_US);
        assert!(forecast.anew);
        assert_eq!(forecast.trial.len, 0);
    }

    #[test]
    fn nothing_wild_gets_through() {
        let odd = [0, 1, 499, 500, 60_000, 1_000_000, u64::MAX / 4, u64::MAX];
        let mut forecast = Forecast::new().unwrap();
        let mut seed = 1u64;
        for round in 0..20_000u64 {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let pick = |shift: u32| odd[(seed >> shift) as usize % odd.len()];
            let number = if seed & 0x700 == 0 { pick(40) } else { round };
            match seed >> 60 {
                0..=3 => forecast.ticked(number, pick(20), pick(24), pick(28)),
                4..=6 => forecast.sent(number, pick(20), pick(24) as u32),
                7..=10 => forecast.landed(number, pick(20)),
                11 => forecast.rests(),
                _ => forecast.look(number, pick(20), pick(24)),
            }
            if let Some(inputs) = forecast.inputs(number, pick(32), pick(36)) {
                assert!(inputs.iter().all(|x| x.is_finite()));
            }
            let _ = forecast.end(number);
        }
        // Afterwards it works as ever, within the band.
        let mut forecast = Forecast::new().unwrap();
        play(&mut forecast, 1, 400, 20_000, |n| (n * 7_919) % 9_000);
        let said = forecast.said.expect("an answer");
        let at = forecast.frame(said.landed).unwrap().landed;
        let usual = at + (said.number - said.landed) * 20_000;
        assert!((usual - 10_001..=usual + 20_001).contains(&said.end));
    }

    #[test]
    fn the_network_is_not_asked_beyond_the_holds_reach() {
        let mut forecast = Forecast::new().unwrap();
        play(&mut forecast, 1, 60, 20_000, |_| 0);
        let k = forecast.newest;
        let now = START + 61 * 20_000;
        for ahead in [0, 1, 5, 6, 256] {
            forecast.look(k + ahead, now, 20_000);
            assert_eq!(forecast.said.is_some(), (1..=5).contains(&ahead));
        }
    }

    #[test]
    fn a_frame_nobody_saw_being_sent_is_not_asked_about() {
        let mut forecast = Forecast::new().unwrap();
        play(&mut forecast, 1, 60, 20_000, |_| 0);
        let (number, now) = (61, START + 61 * 20_000);
        for back in 0..5 {
            let unseen = forecast.newest - back;
            let sent = std::mem::take(&mut forecast.frame_mut(unseen).unwrap().sent);
            assert_eq!(forecast.inputs(number, now, 20_000).is_some(), back == 4);
            forecast.frame_mut(unseen).unwrap().sent = sent;
        }
        // One still under way that has not been sent is nothing special.
        forecast.frame_mut(60).unwrap().sent = 0;
        assert!(forecast.inputs(number, now, 20_000).is_some());
    }

    #[test]
    fn only_the_last_window_counts() {
        let mut trial = Trial::new();
        for n in 0..(TRIED * 4) as u64 {
            let late = (n as i64 * 7919) % 100_000 - 30_000;
            trial.add(n, [late, late / 7]);
            assert_eq!(trial.sums, trial.counted_again());
        }
    }

    #[test]
    fn only_ticks_that_consulted_the_network_are_counted_once() {
        let mut forecast = Forecast::new().unwrap();
        play(&mut forecast, 1, 60, 20_000, |_| 0);
        forecast.trial.uses = true;
        play(&mut forecast, 61, 1, 20_000, |_| 0);
        assert_eq!(forecast.used, 0);
        forecast.trial.uses = true;
        let now = START + 62 * 20_000;
        forecast.look(62, now, 20_000);
        assert!(forecast.use_end(62).is_some());
        assert!(forecast.use_end(62).is_some());
        forecast.ticked(62, now, forecast.newest, now + 40_000);
        assert_eq!(forecast.used, 1);
    }

    #[test]
    fn the_better_one_is_gone_by_and_no_other() {
        let mut trial = Trial::new();
        let mut number = 0;
        let mut add = |trial: &mut Trial, late: [i64; 2]| {
            number += 1;
            trial.add(number, late);
        };
        // Better from the first frame on, but that has to be seen first.
        for n in 1..TRIED_LEAST {
            add(&mut trial, [800, 600]);
            assert!(!trial.uses, "after {n}");
        }
        add(&mut trial, [800, 600]);
        assert!(trial.uses);
        // It gets worse: over within the frames that are looked at.
        let mut lasted = 0;
        while trial.uses {
            add(&mut trial, [600, 900]);
            lasted += 1;
            assert!(lasted < TRIED);
        }
        // As good as the rule is not enough, nor is a hair better.
        for _ in 0..2 * TRIED {
            add(&mut trial, [600, 595]);
            assert!(!trial.uses);
        }
        // Better on the whole, but more often far off: no.
        for n in 0..2 * TRIED {
            add(
                &mut trial,
                if n % 20 == 0 {
                    [-2_900, 3_100]
                } else {
                    [600, 300]
                },
            );
            assert!(n < TRIED || !trial.uses);
        }
        // And back once it is better in both.
        for _ in 0..TRIED + 1 {
            add(&mut trial, [600, 300]);
        }
        assert!(trial.uses);
        // Nearer, but once too early and once too late, where the rule is off by the
        // same each time: the ticks would be less even.
        for n in 0..2 * TRIED {
            add(&mut trial, [600, if n % 2 == 0 { 300 } else { -300 }]);
            assert!(n < 20 || !trial.uses, "{n}");
        }
        // Errors that do not fit are only large ones.
        for late in [i64::MAX / 4, -i64::MAX / 4, 0] {
            add(&mut trial, [late, -late]);
        }
    }

    #[test]
    fn without_a_verdict_and_behind_a_break_the_rule_stands() {
        let mut forecast = Forecast::new().unwrap();
        play(&mut forecast, 1, 60, 20_000, |_| 0);
        assert!(forecast.said.is_some());
        assert_eq!(forecast.end(60), None, "too few compared");
        forecast.trial.uses = true;
        let said = forecast.said.unwrap();
        assert_eq!(forecast.end(said.number), Some(said.end));
        assert_eq!(forecast.end(said.number + 1), None);
        // A frame that took a second is no frame to be judged by.
        assert!(forecast.trial.len > 0);
        let last = forecast.newest;
        forecast.landed(last + 1, START + 60 * 20_000 + 1_000_000);
        assert_eq!(forecast.trial.len, 0);
        assert_eq!(forecast.end(said.number), None);
        forecast.rests();
        assert_eq!(forecast.end(said.number), None);
    }

    #[test]
    fn the_median_is_numpys() {
        assert_eq!(median(&mut [5]), 5.0);
        assert_eq!(median(&mut [4, 1]), 2.5);
        assert_eq!(median(&mut [9, 1, 5]), 5.0);
        assert_eq!(median(&mut [9, 1, 5, 6]), 5.5);
    }

    /// How long a tick's share takes: `cargo test --release forecast_time -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measurement"]
    fn forecast_time() {
        const PERIOD: u64 = 20_000;
        for retry in [false, true] {
            let mut forecast = Forecast::new().unwrap();
            play(&mut forecast, 1, 400, PERIOD, |n| (n * 7_919) % 3_000);
            let mut times = Vec::with_capacity(2_000);
            for number in 401..2_401 {
                let now = START + number * PERIOD;
                let done = now + 500 + (number * 7_919) % 3_000;
                let started = std::time::Instant::now();
                if retry {
                    forecast.look(number, now, PERIOD);
                    std::hint::black_box(forecast.use_end(number));
                }
                // One completion per tick, including the trial and the last layer.
                forecast.landed(number - 2, done);
                forecast.look(number, done + 100, PERIOD);
                std::hint::black_box(forecast.use_end(number));
                forecast.ticked(number, done + 100, number - 2, done + 2 * PERIOD);
                forecast.sent(number, now + PERIOD, 200);
                times.push(started.elapsed().as_nanos());
            }
            assert_eq!(forecast.trial.len, TRIED);
            assert_eq!(forecast.trial.last.unwrap().0, 2_398);
            times.sort_unstable();
            println!(
                "forecast (retry={retry}): {} ns in the middle, {} ns the 99th of 100",
                times[1_000], times[1_980]
            );
            assert!(times[1_000] < 20_000, "{} ns", times[1_000]);
        }
    }
}
