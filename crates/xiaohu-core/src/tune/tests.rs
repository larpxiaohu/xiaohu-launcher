//! The rule on made-up play: hours of it in a moment.

use super::*;

const PC: &str = "A card | 1.2.3 | 9.9";
const HERE: &str = "rays/DLSS/1920x1080";

fn switch(name: &'static str) -> Candidate {
    Candidate { name, limit: Limit::Card, skip_frames: 0 }
}

/// What a switch does in made-up play.
#[derive(Clone, Copy, Default)]
struct Does {
    /// The part of a frame it saves.
    gain: f64,
    /// Added to the first frames behind it being turned OFF, in ms, fading.
    slow_off: f64,
    /// Long frames in a thousand while it is on.
    long: f64,
    /// Uneven steps in a hundred while it is on.
    uneven: f64,
    /// It finds nothing to do.
    idle: bool,
}

/// A game of its own: frame times that wander as real ones do.
struct Play {
    now: u64,
    dice: u64,
    /// How the scene stands against the usual one, and where it is going.
    scene: f64,
    steps: u64,
    uneven: u64,
    on: Vec<bool>,
    since_off: Vec<u32>,
    did: Vec<u64>,
    saved: u32,
    saves: u32,
    said: Vec<(&'static str, Is)>,
    open: bool,
    card_full: bool,
    /// No frame is shorter than this, in ms.
    least: f64,
    place: &'static str,
    /// Nobody counts the pictures' steps.
    no_steps: bool,
}

impl Play {
    fn new(seed: u64, switches: usize) -> Self {
        Self {
            now: 1_000_000,
            dice: seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1,
            scene: 0.0,
            steps: 0,
            uneven: 0,
            on: vec![false; switches],
            since_off: vec![1000; switches],
            did: vec![0; switches],
            saved: 0,
            saves: 0,
            said: Vec::new(),
            open: true,
            card_full: true,
            least: 0.0,
            place: HERE,
            no_steps: false,
        }
    }

    /// Evenly in 0 to 1.
    fn even(&mut self) -> f64 {
        self.dice ^= self.dice << 13;
        self.dice ^= self.dice >> 7;
        self.dice ^= self.dice << 17;
        (self.dice >> 11) as f64 / (1u64 << 53) as f64
    }

    fn about(&mut self) -> f64 {
        (0..6).map(|_| self.even()).sum::<f64>() - 3.0
    }

    fn frame(&mut self, tuner: &mut Tuner, does: &[Does]) {
        // Places a second or two apart differ by some percent, as in the recordings.
        self.scene = self.scene * 0.995 + 0.006 * self.about();
        let camera = 0.08 * (self.now as f64 / 1e6 * std::f64::consts::TAU / 20.0).sin();
        let mut ms = 20.0 * (self.scene + camera + 0.04 * self.about()).exp();
        let mut uneven = 0.02;
        for (k, does) in does.iter().enumerate() {
            if self.on[k] {
                self.did[k] += u64::from(!does.idle);
                ms *= 1.0 - does.gain;
                uneven += does.uneven / 100.0;
                if self.even() < does.long / 1000.0 {
                    ms += 40.0;
                }
            } else {
                ms += does.slow_off * (1.0 - f64::from(self.since_off[k].min(60)) / 60.0);
            }
            self.since_off[k] += 1;
        }
        if ms < self.least {
            ms = self.least + 0.1 * self.about().abs();
        }
        self.now += (ms * 1000.0) as u64;
        self.steps += 2;
        self.uneven += u64::from(self.even() < uneven);
        let look = Look {
            now_us: self.now,
            open: self.open,
            card_full: self.card_full,
            setting: 0,
            steps: if self.no_steps { 0 } else { self.steps },
            uneven: self.uneven,
            did: tuner.trying().map_or(0, |k| self.did[k]),
            saved: self.saved,
        };
        let mut acts = Vec::new();
        tuner.enter(self.place, &mut acts);
        tuner.step(&look, &mut acts);
        for act in acts {
            match act {
                Act::Set(k, on) => {
                    if self.on[k] && !on {
                        self.since_off[k] = 0;
                    }
                    self.on[k] = on;
                }
                Act::Save(number) => {
                    self.saved = number;
                    self.saves += 1;
                }
                Act::Said(k) => {
                    let (name, is, ..) = tuner.about(k);
                    self.said.push((name, is));
                }
            }
        }
    }

    fn minutes(&mut self, minutes: u64, tuner: &mut Tuner, does: &[Does]) {
        let end = self.now + minutes * 60_000_000;
        while self.now < end {
            self.frame(tuner, does);
        }
    }
}

fn stands(tuner: &Tuner, k: usize) -> Is {
    tuner.about(k).1
}

fn one(does: Does, seed: u64, minutes: u64) -> Is {
    let mut tuner = Tuner::new(&[(switch("a"), true)], PC, seed + 77);
    let mut play = Play::new(seed + 1, 1);
    play.minutes(minutes, &mut tuner, &[does]);
    stands(&tuner, 0)
}

#[test]
fn a_switch_that_does_nothing_or_harm_is_not_kept() {
    for seed in 0..20 {
        for gain in [0.0, -0.01] {
            let is = one(Does { gain, ..Does::default() }, seed, 20);
            assert!(!is.on(), "seed {seed}, gain {gain}: {is:?}");
        }
    }
}

#[test]
fn a_switch_worth_having_is_kept_within_the_hour() {
    let kept = |gain: f64| {
        (0..10).filter(|&seed| one(Does { gain, ..Does::default() }, seed, 45).on()).count()
    };
    assert!(kept(0.03) >= 9, "3 %: {}", kept(0.03));
    assert!(kept(0.02) >= 7, "2 %: {}", kept(0.02));
}

#[test]
fn a_switch_whose_off_is_slow_behind_the_change_is_no_gain() {
    let kept = (0..10)
        .filter(|&seed| one(Does { slow_off: 4.0, ..Does::default() }, seed, 40).on())
        .count();
    assert!(kept <= 2, "{kept} of 10");
}

#[test]
fn long_frames_and_uneven_pictures_outweigh_a_gain() {
    for seed in 0..5 {
        let is = one(Does { gain: 0.03, long: 8.0, ..Does::default() }, seed, 40);
        assert!(!is.on(), "long frames, seed {seed}: {is:?}");
        let is = one(Does { gain: 0.03, uneven: 20.0, ..Does::default() }, seed, 40);
        assert!(!is.on(), "uneven, seed {seed}: {is:?}");
    }
}

#[test]
fn a_limit_on_the_frame_rate_says_nothing_of_a_switch() {
    let mut tuner = Tuner::new(&[(switch("a"), true)], PC, 3);
    let mut play = Play::new(3, 1);
    play.least = 33.3;
    let does = [Does { gain: 0.05, ..Does::default() }];
    play.minutes(20, &mut tuner, &does);
    assert_eq!(tuner.about(0), ("a", Is::Open, 0.0, 0));
    play.least = 0.0;
    play.minutes(30, &mut tuner, &does);
    assert!(stands(&tuner, 0).on());
}

#[test]
fn the_fair_game_is_fair() {
    // Whatever the size, heads and tails give back the stake on average.
    for x in [0.0001, 0.01, 0.4, 30.0] {
        let (mut up, mut down) = (Bets::default(), Bets::default());
        up.add(x, 0.02);
        down.add(-x, 0.02);
        for (u, d) in up.0.iter().zip(down.0) {
            assert!(((u.exp() + d.exp()) / 2.0 - 1.0).abs() < 1e-9);
        }
        assert!(up.worth() > 0.0 && down.worth() < 0.0);
    }
}

#[test]
fn nothing_is_on_before_the_disk_knows_it_nor_out_of_play() {
    let mut tuner = Tuner::new(&[(switch("a"), true)], PC, 5);
    let mut play = Play::new(5, 1);
    let does = [Does::default()];
    // The disk never answers.
    for _ in 0..2000 {
        play.frame(&mut tuner, &does);
        play.saved = 0;
        assert!(!play.on[0] && !tuner.runs());
    }
    let mut tuner = Tuner::new(&[(switch("a"), true)], PC, 5);
    let mut play = Play::new(6, 1);
    play.minutes(1, &mut tuner, &does);
    assert!(tuner.runs());
    assert!(tuner.text(true).contains("\ntrying=a\n"));
    // A menu: off in that very present, and out of the file after a while.
    while !play.on[0] {
        play.frame(&mut tuner, &does);
    }
    play.open = false;
    play.frame(&mut tuner, &does);
    assert!(!play.on[0] && !tuner.runs());
    play.minutes(1, &mut tuner, &does);
    assert!(tuner.text(true).contains("\ntrying=-\n"));
    assert!(!play.on[0]);
    // The processor holds the frames up: nothing for a switch of the card's.
    play.open = true;
    play.card_full = false;
    let saves = play.saves;
    play.minutes(2, &mut tuner, &does);
    assert!(!tuner.runs() && play.saves == saves);
}

#[test]
fn what_was_on_trial_in_a_crash_is_never_tried_again() {
    let switches = [(switch("a"), true), (switch("b"), true)];
    let does = [Does::default(); 2];
    let mut tuner = Tuner::new(&switches, PC, 5);
    let mut play = Play::new(7, 2);
    play.minutes(1, &mut tuner, &does);
    let crashed = tuner.text(true);
    let mut next = Tuner::new(&switches, PC, 6);
    assert_eq!(next.read(&crashed), Some("a"));
    assert_eq!(stands(&next, 0), Is::Wrong);
    // Nor with another driver, nor after an end as it should be.
    let mut other = Tuner::new(&switches, "A card | 2.0.0 | 9.9", 6);
    assert_eq!(other.read(&next.ends()), None);
    assert_eq!(stands(&other, 0), Is::Wrong);
    let mut play = Play::new(8, 2);
    play.minutes(5, &mut other, &does);
    assert!(play.said.iter().all(|(name, _)| *name != "a"));
    assert_eq!(other.about(0).3, 0);
    // A build without the switch hands the word on.
    let mut without = Tuner::new(&switches[1..], PC, 6);
    without.read(&next.text(false));
    let mut back = Tuner::new(&switches, PC, 6);
    back.read(&without.text(false));
    assert_eq!(stands(&back, 0), Is::Wrong);
}

#[test]
fn what_is_kept_comes_back_and_answers_for_two_crashes() {
    let switches = [(switch("a"), true)];
    let does = [Does { gain: 0.05, ..Does::default() }];
    let mut tuner = Tuner::new(&switches, PC, 9);
    let mut play = Play::new(9, 1);
    play.minutes(30, &mut tuner, &does);
    assert_eq!(stands(&tuner, 0), Is::Kept);
    assert_eq!(play.said, [("a", Is::Likely), ("a", Is::Kept)]);
    assert!(play.on[0] && tuner.counts() == (1, 1, 1));
    assert!((0.03..0.07).contains(&tuner.about(0).2), "{}", tuner.about(0).2);
    // On from the first presents of the next session, and proven once more.
    let ended = tuner.ends();
    let mut tuner = Tuner::new(&switches, PC, 10);
    assert_eq!(tuner.read(&ended), None);
    let mut play = Play::new(10, 1);
    (0..4).for_each(|_| play.frame(&mut tuner, &does));
    assert!(play.on[0]);
    play.minutes(30, &mut tuner, &does);
    assert_eq!(stands(&tuner, 0), Is::Sure);
    // Turned off by the player: off; turned on again: on.
    let mut acts = Vec::new();
    tuner.leave(&mut acts);
    assert!(acts.contains(&Act::Set(0, false)));
    // One crash says little, a second one is enough.
    assert!(tuner.text(true).contains("
run=ended
"), "nothing of it is on");
    (0..4).for_each(|_| play.frame(&mut tuner, &does));
    let mut text = tuner.text(true);
    for (seed, guilty) in [(1, None), (2, Some("a"))] {
        let mut tuner = Tuner::new(&switches, PC, seed);
        assert_eq!(tuner.read(&text), guilty);
        tuner.enter(HERE, &mut acts);
        text = tuner.text(true);
    }
    // Another driver begins anew, and so do other settings; back with the first
    // ones, what was found with them is there again.
    let mut acts = Vec::new();
    let mut other = Tuner::new(&switches, "A card | 2 | 9.9", 1);
    other.read(&ended);
    other.enter(HERE, &mut acts);
    assert_eq!(stands(&other, 0), Is::Open);
    let mut same = Tuner::new(&switches, PC, 1);
    same.read(&ended);
    same.enter("DLSS/3840x2160", &mut acts);
    assert_eq!(stands(&same, 0), Is::Open);
    let mut later = Tuner::new(&switches, PC, 1);
    later.read(&same.ends());
    later.enter(HERE, &mut acts);
    assert_eq!(stands(&later, 0), Is::Kept);
}

#[test]
fn other_settings_take_back_what_was_kept_while_the_game_runs() {
    let switches = [(switch("a"), true)];
    let does = [Does { gain: 0.05, ..Does::default() }];
    let mut tuner = Tuner::new(&switches, PC, 9);
    let mut play = Play::new(9, 1);
    play.minutes(30, &mut tuner, &does);
    assert!(play.on[0] && stands(&tuner, 0) == Is::Kept);
    play.place = "FSR/1920x1080";
    play.frame(&mut tuner, &does);
    assert!(!play.on[0] && stands(&tuner, 0) == Is::Open);
    play.place = HERE;
    (0..4).for_each(|_| play.frame(&mut tuner, &does));
    assert!(play.on[0] && stands(&tuner, 0) == Is::Kept);
}

#[test]
fn a_menu_costs_no_minute_and_makes_no_round() {
    let mut tuner = Tuner::new(&[(switch("a"), true)], PC, 5);
    let mut play = Play::new(6, 1);
    let does = [Does::default()];
    for _ in 0..5 {
        // Some seconds of play, some of a menu.
        let end = play.now + 9_000_000;
        while play.now < end {
            play.frame(&mut tuner, &does);
        }
        assert!(tuner.runs(), "on again at once");
        assert!(tuner.waits(true) && !tuner.waits(false));
        play.open = false;
        let end = play.now + 5_000_000;
        while play.now < end {
            play.frame(&mut tuner, &does);
        }
        assert!(!tuner.runs() && tuner.trying().is_none());
        play.open = true;
    }
    assert!(tuner.about(0).3 >= 8);
    assert_eq!(tuner.entries[0].evidence.rounds.len(), 1);
}

#[test]
fn frames_by_turns_long_and_short_are_uneven() {
    assert_eq!(jumps(&[20.0, 21.0, 20.0, 22.0]), 0.0);
    assert_eq!(jumps(&[15.0, 25.0, 15.0, 25.0]), 1.0);
    assert_eq!(jumps(&[]), 0.0);
    // Where nobody counts the pictures, a run says so by its frames.
    let mut tuner = Tuner::new(&[(switch("a"), true)], PC, 5);
    let mut play = Play::new(6, 1);
    play.no_steps = true;
    play.minutes(2, &mut tuner, &[Does::default()]);
    assert!(tuner.entries[0].evidence.uneven[2] > 20.0);
}

#[test]
fn a_switch_with_nothing_to_do_costs_no_play() {
    let switches = [(switch("a"), true), (switch("b"), true)];
    let does = [Does { idle: true, ..Does::default() }, Does { gain: 0.05, ..Does::default() }];
    let mut tuner = Tuner::new(&switches, PC, 21);
    let mut play = Play::new(21, 2);
    play.minutes(1, &mut tuner, &does);
    assert_eq!((stands(&tuner, 0), tuner.about(0).3), (Is::Open, 0));
    // (Whether it is on trial at this very moment or rests between two rounds.)
    assert!(tuner.entries[1].pairs > 0, "the play went to the other one");
    play.minutes(30, &mut tuner, &does);
    assert_eq!(tuner.counts(), (1, 1, 1));
    assert_eq!(play.on, [false, true]);
}

#[test]
fn the_file_says_all_and_junk_does_no_harm() {
    let switches = [(switch("a"), true), (switch("b"), false)];
    let mut tuner = Tuner::new(&switches, PC, 5);
    let mut play = Play::new(11, 2);
    play.minutes(2, &mut tuner, &[Does::default(); 2]);
    let text = tuner.ends();
    let mut again = Tuner::new(&switches, PC, 5);
    assert_eq!(again.read(&text), None);
    // (Ended before anybody played: nothing is lost.)
    let text = again.ends();
    let mut again = Tuner::new(&switches, PC, 5);
    assert_eq!(again.read(&text), None);
    again.enter(HERE, &mut Vec::new());
    // (The figures are rounded in the file: the text is the same, not the last bit.)
    assert_eq!(again.about(0).3, tuner.about(0).3);
    assert!(tuner.about(0).3 > 20);
    for (word, is) in STANDINGS {
        assert_eq!((is.word(), Is::of(word)), (word, Some(is)));
    }
    let cut = &text[..text.len() / 2];
    for junk in ["", "\0\0\0", "run=open\ntrying=zebra", "switch a kept faster=NaN", "switch", cut] {
        let mut tuner = Tuner::new(&switches, PC, 5);
        assert_eq!(tuner.read(junk), None, "{junk:?}");
        tuner.enter(HERE, &mut Vec::new());
        assert!(!stands(&tuner, 0).on(), "{junk:?}");
    }
}
