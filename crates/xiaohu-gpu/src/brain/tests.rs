//! Unit tests of the brain's rules: made-up frames, no card and no switch.

use super::*;

/// The blocks the made-up title asks for.
const ASKED: u32 = 0b111;

fn free() -> Verdict {
    Verdict {
        frame: 1,
        signs: 0,
        may_rest: true,
        generation: Generation::Free,
        hold: true,
        own_way: false,
    }
}

/// A title in play at the card's limit with frame generation, a frame at a time.
struct Play {
    brain: Brain,
    begun: u64,
    now_us: u64,
    frame_us: u64,
}

impl Play {
    fn new() -> Self {
        Self {
            brain: Brain::new(),
            begun: 1_000,
            now_us: 10_000_000,
            frame_us: 22_000,
        }
    }

    /// One that has run long enough for everything to be in force.
    fn warm() -> Self {
        let mut play = Self::new();
        for _ in 0..400 {
            play.frame(|_, _| {});
        }
        play
    }

    fn frame(&mut self, change: impl FnOnce(&mut Look, &mut Vec<Took>)) -> Orders {
        self.begun += 1;
        self.now_us += self.frame_us;
        let mut look = Look {
            begun: self.begun,
            now_us: self.now_us,
            mask: Some(0),
            verdict: free(),
            full: false,
            generates: true,
            paced: true,
            // (Never twice the same.)
            queue: Some((9_000.0 + (self.begun % 2) as f32, 6_600.0)),
            busy: 1.0,
            cap: None,
            asked: ASKED,
            parts: EVERY_PART,
            out: 0,
            by_hand: false,
            detail: 1.0,
            keeps_detail: false,
            gears: 0,
        };
        let mut took = vec![((self.begun - 2) as u32, self.frame_us as f32 / 1000.0)];
        change(&mut look, &mut took);
        self.brain.step(&look, &took)
    }

    fn last_of(&mut self, frames: u32, change: impl Fn(&mut Look, &mut Vec<Took>)) -> Orders {
        (0..frames).fold(Orders::NONE, |_, _| self.frame(&change))
    }
}

/// Small numbers that look like chance and are the same in every run.
struct Chance(u64);

impl Chance {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    /// From minus `most` to `most`.
    fn around(&mut self, most: f32) -> f32 {
        ((self.next() % 20_001) as f32 / 10_000.0 - 1.0) * most
    }
}

#[test]
fn the_parts_are_words() {
    assert_eq!(parse_parts("rest, HOLD"), Some(REST | HOLD));
    assert_eq!(parse_parts("\"gear,detail\""), Some(GEAR | DETAIL));
    assert_eq!(parse_parts("rest,sky"), None);
    assert_eq!(part_names(EVERY_PART), "rest,hold,gear,detail");
    // Never without its own word.
    assert_eq!(EVERY_PART & UNSEEN, 0);
    assert_eq!(parse_parts("unseen"), Some(UNSEEN));
    assert_eq!(part_names(HOLD | UNSEEN), "hold,unseen");
    assert_eq!(EVERY_PART & TIGHT, 0);
    assert_eq!(parse_parts("hold,tight"), Some(HOLD | TIGHT));
    assert_eq!(part_names(UNSEEN | TIGHT), "unseen,tight");
    assert_eq!(part_names(0), "none");
}

/// Unset, `XIAOHU_BRAIN` is the hold alone.
#[test]
fn the_usual_parts_place_no_hook() {
    assert_eq!(part_names(USUAL_PARTS), "hold");
    assert!(!places_hooks(true, USUAL_PARTS));
}

/// `XIAOHU_BRAIN_PARTS=hold`: no hook for faces, water, puddles or wind.
#[test]
fn only_what_rests_has_hooks_placed_for_it() {
    for (text, places) in [
        ("hold", false),
        ("gear", false),
        ("hold,gear,detail", false),
        ("unseen", false),
        ("tight", false),
        ("rest", true),
        ("rest,hold", true),
    ] {
        let parts = parse_parts(text).unwrap();
        assert_eq!(places_hooks(true, parts), places, "{text}");
        assert!(!places_hooks(false, parts));
    }
    assert!(places_hooks(true, EVERY_PART));
}

/// The same through the switches, as the process begins, and what else of the
/// brain there is with the hold alone.
#[test]
fn the_hold_alone_is_nothing_but_the_hold() {
    const CHILD: &str = "XIAOHU_TEST_BRAIN_HOLD_ALONE";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().expect("this test binary"))
            .args([
                "--exact",
                "brain::tests::the_hold_alone_is_nothing_but_the_hold",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("XIAOHU_BRAIN", "1")
            .env("XIAOHU_BRAIN_PARTS", "hold")
            .output()
            .expect("a second process");
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && said.contains("1 passed"),
            "{said}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    assert!(on() && may_hold());
    assert!(!asked_at_start() && !crate::rests::brain_at_start());
    assert!(!plans() && !gears() && !governs() && !cuts_detail());
    // A frame at the card's limit asks for the hold and for nothing else.
    let mut play = Play::new();
    let mut orders = Orders::NONE;
    for _ in 0..400 {
        orders = play.frame(|look, _| look.parts = parts());
    }
    assert_ne!(orders.hold_us, 0);
    assert_eq!(orders.plan, 0);
    assert_eq!(orders.flags & (flag::RESTS | flag::FACES | flag::DETAIL), 0);
}

/// "Neural forecast" (`XIAOHU_BRAIN_NEURAL`): off unless somebody asks, and the frame
/// plan's word turns what the row turns.
#[test]
fn the_neural_forecast_is_asked_for() {
    crate::host::alone_in_process::alone(module_path!(), "the_neural_forecast_is_asked_for", &[], || {
        if std::env::var_os("XIAOHU_BRAIN_NEURAL").is_none() && std::env::var_os("VICTORY_BRAIN_NEURAL").is_none() {
            assert!(!neural());
        }
        assert!(crate::frameplan::take("neural", "1") && neural());
        assert!(!crate::frameplan::take("neural", "perhaps") && neural());
        assert!(crate::frameplan::take("neural", "0") && !neural());
        ask_neural(true);
        assert!(neural());
    });
}

/// "Quicker controls" (`XIAOHU_BRAIN`) and "Skip what you can't see" (`XIAOHU_SKIP_HIDDEN`):
/// each alone, both and neither, as the start finds them and turned while the title runs;
/// and `XIAOHU_BRAIN_PARTS` goes before both.
#[test]
fn the_two_rows_act_alone_and_together_and_named_parts_go_before_them() {
    const CHILD: &str = "XIAOHU_TEST_BRAIN_ROWS";
    const FOUR: [(bool, bool); 4] = [(false, false), (true, false), (false, true), (true, true)];
    if std::env::var_os(CHILD).is_none() {
        let word = |on: bool| if on { "1" } else { "0" };
        for parts in [None, Some("hold"), Some("tight"), Some("sky")] {
            for (quicker, skips) in FOUR {
                let mut child = std::process::Command::new(std::env::current_exe().expect("this test binary"));
                child
                    .args([
                        "--exact",
                        "brain::tests::the_two_rows_act_alone_and_together_and_named_parts_go_before_them",
                        "--nocapture",
                    ])
                    .env(CHILD, "1")
                    .env("XIAOHU_BRAIN", word(quicker))
                    .env("XIAOHU_SKIP_HIDDEN", word(skips))
                    .env_remove("XIAOHU_BRAIN_PARTS")
                    .env_remove("VICTORY_BRAIN_PARTS");
                if let Some(parts) = parts {
                    child.env("XIAOHU_BRAIN_PARTS", parts);
                }
                let output = child.output().expect("a second process");
                let said = String::from_utf8_lossy(&output.stdout);
                assert!(
                    output.status.success() && said.contains("1 passed"),
                    "{parts:?} {quicker} {skips}: {said}{}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
        }
        return;
    }
    let is = |name: &str| std::env::var(name).is_ok_and(|v| v == "1");
    let start = (is("XIAOHU_BRAIN"), is("XIAOHU_SKIP_HIDDEN"));
    let named = std::env::var("XIAOHU_BRAIN_PARTS").ok();
    // What must act: the hold, and the closer test.
    let acts = |(quicker, skips): (bool, bool)| match named.as_deref() {
        Some("hold") => (quicker, false),
        Some("tight") => (false, quicker),
        // Not set, or not understood.
        _ => (quicker, skips),
    };
    let now = || (may_hold(), tight());
    init();
    assert_eq!(now(), acts(start), "at the start");
    // Who reads the moment does so only where something needs it.
    assert_eq!(crate::moment::wanted(), start.0 || acts(start).1);
    for from in FOUR {
        for to in FOUR {
            ask(from.0);
            ask_skip_hidden(from.1);
            assert_eq!(now(), acts(from), "{from:?}");
            ask_skip_hidden(to.1);
            ask(to.0);
            assert_eq!(now(), acts(to), "{from:?} to {to:?}");
            // Neither brings anything else with it.
            assert!(!governs() && !plans() && !gears() && !unseen() && !asked_at_start());
        }
    }
    // The frame plan's word turns what the row turns, unless the parts are named.
    ask(false);
    ask_skip_hidden(false);
    assert!(ask_word("tight", "1"));
    assert_eq!(tight(), !matches!(named.as_deref(), Some("hold" | "tight")));
}

#[test]
fn at_the_cards_limit_every_part_is_in_force() {
    let orders = Play::warm().frame(|_, _| {});
    let all = flag::RESTS | flag::FACES | flag::DETAIL | flag::GEAR_FREE | flag::SHORT_QUEUE;
    assert_eq!(orders.flags, all);
    assert_ne!(orders.plan, 0);
    assert!(
        (13_100..13_300).contains(&orders.hold_us),
        "{}",
        orders.hold_us
    );
    // Each part alone goes.
    let orders = Play::warm().frame(|look, _| look.parts = EVERY_PART & !REST);
    assert_eq!((orders.plan, orders.flags & flag::RESTS), (0, 0));
    assert_eq!(
        Play::warm()
            .frame(|look, _| look.parts = EVERY_PART & !HOLD)
            .hold_us,
        0
    );
    let orders = Play::warm().frame(|look, _| look.parts = EVERY_PART & !DETAIL);
    assert_eq!(orders.flags, all & !flag::DETAIL);
    // One maker's cards keep their detail.
    assert_eq!(
        Play::warm().frame(|look, _| look.keeps_detail = true).flags,
        all & !flag::DETAIL
    );
}

/// Every input of the brain, missing: the title's own way in what it was for.
#[test]
fn no_signal_means_the_games_own_way() {
    // The time of the frames, for half a second.
    let mut play = Play::warm();
    let orders = play.last_of(24, |_, took| took.clear());
    assert_eq!(orders, Orders::NONE, "and no 3x that stays from before");

    // The frame's number: nothing is learned, all else goes on.
    let mut play = Play::warm();
    play.brain.learn = Learn::new();
    let orders = play.last_of(3_000, |_, took| took.iter_mut().for_each(|t| t.0 = 0));
    assert_eq!(play.brain.learn.tries, [0; KINDS]);
    assert!(orders.plan != 0 && orders.hold_us != 0);

    // The queue in front of the card.
    let mut play = Play::warm();
    let orders = play.last_of(200, |look, _| look.queue = None);
    assert_eq!(orders.hold_us, 0);
    assert_eq!(orders.flags & flag::SHORT_QUEUE, 0);
    assert_ne!(orders.plan, 0);

    // The guard: from that very frame on, everything.
    let orders = Play::warm().frame(|look, _| {
        look.mask = None;
        look.verdict = Verdict::default();
    });
    assert_eq!(orders, Orders::NONE);

    // The screen's rate: no 3x (the pictures are more than nothing follows).
    let mut gearbox = Gearbox::new();
    let mut now_us = 1;
    ride(&mut gearbox, &mut now_us, 60.0, None, READY, |_| 22.0);
    assert!(!gearbox.three);
}

/// FSR, or even frames turned off: no pacer, so no ends at the card, no queue
/// and no frame's number, only the time between the title's presents. Work rests
/// and the tick is held all the same; 3x and the self-check stay out.
#[test]
fn without_the_even_pacer_it_goes_by_the_presents() {
    let mut play = Play::new();
    let orders = play.last_of(3_000, |look, took| {
        (look.paced, look.queue) = (false, None);
        took[0].0 = 0;
    });
    assert!(orders.plan != 0 && orders.flags & flag::RESTS != 0);
    assert!(
        (13_100..13_300).contains(&orders.hold_us),
        "{}",
        orders.hold_us
    );
    assert_eq!(orders.flags & flag::SHORT_QUEUE, 0);
    assert_eq!(play.brain.learn.tries, [0; KINDS]);
    // Where the card is not the limit: nothing.
    let orders = play.last_of(200, |look, took| {
        (look.paced, look.queue, look.busy) = (false, None, 0.80);
        took[0].0 = 0;
    });
    assert_eq!((orders.plan, orders.hold_us), (0, 0));
    // And without any time it is counted, for the log to say so.
    play.brain.said.blind = 0;
    play.last_of(100, |_, took| took.clear());
    assert!(play.brain.said.blind > 50);
}

/// A closed frame of the guard gives three full ones, in and behind it.
#[test]
fn a_guard_ends_rest_for_a_whole_beat() {
    for closed in [1u64, 2, 3, 7] {
        let mut play = Play::warm();
        for _ in 0..closed {
            let orders = play.frame(|look, _| {
                look.mask = Some(sign::CUT);
                look.verdict.generation = Generation::Keep;
            });
            assert_eq!(orders.plan, 0);
            assert_eq!(
                orders.flags & (flag::RESTS | flag::DETAIL | flag::PLAYERS_GEAR | flag::GEAR_FREE),
                0
            );
            assert_ne!(orders.hold_us, 0, "a cut does not change the delay");
        }
        assert_eq!([0; 2].map(|_: u64| play.frame(|_, _| {}).plan), [0; 2]);
        assert_ne!(play.frame(|_, _| {}).plan, 0);
    }
    // Half a second behind a load, told by `crate::turns`.
    assert_eq!(Play::warm().frame(|look, _| look.full = true).plan, 0);
}

#[test]
fn a_cutscene_is_the_titles_own_from_its_first_frame() {
    let mut play = Play::warm();
    for _ in 0..500 {
        let orders = play.frame(|look, _| {
            look.mask = Some(sign::CUTSCENE);
            look.verdict = Verdict {
                generation: Generation::Asked,
                hold: false,
                own_way: true,
                ..free()
            };
        });
        assert_eq!(orders, Orders::NONE);
    }
}

/// Whatever asks, however heavy it turns out to be and whenever the guard
/// closes: no block is left out of two frames that follow each other, neither
/// one asked for in its frame nor one asked for a frame ahead.
#[test]
fn no_block_rests_twice_in_a_row_over_a_new_table() {
    let mut chance = Chance(7);
    let mut play = Play::new();
    let mut plans = Vec::new();
    for stretch in 0..40u32 {
        let asked = [0b111111, 0b011011, 0b110101, 0b101110, 0b001111, 0b100001]
            [(chance.next() % 6) as usize];
        for ms in &mut play.brain.learn.worth {
            *ms = 0.05 + (chance.next() % 100) as f32 / 100.0;
        }
        for _ in 0..500 + stretch * 7 {
            let closed = chance.next() % 97 == 0;
            let orders = play.frame(|look, took| {
                // (Nothing is to be learned here.)
                took[0].0 = 0;
                look.asked = asked;
                if closed {
                    look.mask = Some(sign::SWING);
                }
            });
            plans.push((play.begun, orders.plan));
        }
    }
    assert!(
        play.brain.table.made > 5,
        "{} tables",
        play.brain.table.made
    );
    for ahead in [0, 1] {
        let mut before = 0;
        let mut rested = 0;
        for &(begun, plan) in &plans {
            let now = turns::resting_in(plan, begun + ahead);
            assert_eq!(now & before, 0, "frame {begun}, asked {ahead} ahead");
            rested |= now;
            before = now;
        }
        assert_eq!(rested, 0b111111);
    }
}

#[test]
fn the_table_shares_out_evenly_and_does_not_change_for_nothing() {
    let mut worth = [0.0; KINDS];
    (worth[0], worth[1], worth[2]) = (0.2, 0.5, 0.3);
    let thirds = Table::shared_out(0b111, &worth);
    assert_eq!(thirds, [0b010, 0b100, 0b001]);
    assert!((Table::spread(&thirds, 0b111, &worth) - 0.3).abs() < 1e-5);
    let mut table = Table::new();
    let mut run = |asked: u32, frames: u64, from: u64| {
        (from..from + frames)
            .filter(|&begun| table.step(asked, &worth, begun, begun * 22_000))
            .count()
    };
    assert_eq!(
        run(0b111, 60, 0),
        0,
        "not before they have asked for a while"
    );
    assert_eq!(run(0b111, 5_000, 60), 1);
    assert_eq!(
        run(0b011, 5_000, 5_060),
        0,
        "one that leaves costs nothing where it was"
    );
    assert_eq!(run(0b111, 5_000, 10_060), 0);
}

/// A title at 45 frames a second asked for, at loads around it: once settled
/// nothing comes and goes, whatever the savings are really worth.
#[test]
fn need_does_not_swing_at_a_cap() {
    for part in [0.3, 1.0, 1.4] {
        for load in 0..26 {
            let load = 19.0 + load as f32 * 0.25;
            let mut play = Play::new();
            let (mut card, mut changes, mut detail) = (load, 0, 1.0);
            let settled = 60_000_000 + play.now_us;
            let end = settled + 60_000_000;
            while play.now_us < end {
                let frame = card.max(1000.0 / 45.0);
                play.frame_us = (frame * 1000.0) as u64;
                let needed = play.brain.need.is;
                let orders = play.frame(|look, took| {
                    took[0].0 = 0;
                    look.generates = false;
                    look.queue = None;
                    look.cap = Some(45.0);
                    look.busy = card / frame;
                    look.detail = detail;
                });
                changes += u32::from(play.now_us > settled && play.brain.need.is != needed);
                detail = if orders.flags & flag::DETAIL != 0 {
                    0.7
                } else {
                    1.0
                };
                let rests = if orders.plan != 0 {
                    worth_of(ASKED, &play.brain.learn.worth) / 3.0
                } else {
                    0.0
                };
                // (The light caches and the puddles go with the rests.)
                let beside = if orders.flags & flag::RESTS != 0 {
                    Brain::BESIDE_MS
                } else {
                    0.0
                };
                card = load - part * (rests + beside + if detail < 1.0 { 1.4 } else { 0.0 });
            }
            assert_eq!(changes, 0, "load {load} part {part}");
            assert_eq!(play.brain.need.is, load > 20.45, "load {load} part {part}");
        }
    }
}

/// Room that does not last is asked for longer and longer.
#[test]
fn room_that_was_none_is_waited_for_longer() {
    let mut play = Play::new();
    let mut frames_on = Vec::new();
    for _ in 0..4 {
        let mut on = 0;
        for busy in [0.97f32, 0.50] {
            for _ in 0..4_000 {
                let before = play.brain.need.is;
                if busy < 0.9 && !before {
                    break;
                }
                play.frame(|look, took| {
                    took[0].0 = 0;
                    look.generates = false;
                    look.queue = None;
                    look.cap = Some(45.0);
                    look.busy = busy;
                });
                on += u32::from(busy < 0.9);
                if busy > 0.9 && play.brain.need.is {
                    break;
                }
            }
        }
        frames_on.push(on);
    }
    assert!(
        frames_on.windows(2).all(|w| w[1] > w[0] * 3 / 2),
        "{frames_on:?}"
    );
}

/// A light walk: 9 ms of work in front of the card, and it still stands for a
/// part of each frame. The shares are those of a run, a second each.
#[test]
fn a_card_that_stands_is_not_the_limit() {
    let light = [0.94, 0.90, 0.94, 0.95, 0.92, 0.94];
    let mut play = Play::new();
    for i in 0..3_000 {
        let orders = play.frame(|look, _| look.busy = light[i / 45 % light.len()]);
        assert_eq!(
            (orders.plan, orders.flags & (flag::RESTS | flag::DETAIL)),
            (0, 0)
        );
        // The hold looks for itself.
        assert!(i < 100 || orders.hold_us != 0);
    }
    // Into a heavy place, and out of it again.
    let orders = play.last_of(200, |look, _| look.busy = 0.99);
    assert!(orders.plan != 0 && orders.flags & flag::DETAIL != 0);
    let orders = play.last_of(300, |look, _| look.busy = 0.95);
    assert_ne!(orders.plan, 0, "between the two it stays");
    let orders = play.last_of(100, |look, _| look.busy = 0.90);
    assert_eq!(orders.plan, 0);
}

#[test]
fn without_a_cap_only_the_cards_limit_counts() {
    let mut play = Play::warm();
    assert!(play.brain.need.is);
    // The processor is the limit: the card has nothing queued.
    let orders = play.last_of(200, |look, _| {
        look.queue = Some((1_000.0 + (look.begun % 2) as f32, 6_600.0))
    });
    assert_eq!((orders.plan, orders.hold_us), (0, 0));
    assert_eq!(orders.flags & (flag::RESTS | flag::DETAIL), 0);
}

// ---------------------------------------------------------------- the gear

/// The flags of a frame in play with a hold that works.
const READY: u32 = flag::GEAR_FREE | flag::SHORT_QUEUE;

/// `seconds` of frames of `ms(t)`, and what the second picture costs; the
/// longest time in seconds with more pictures than the screen follows.
fn ride(
    gearbox: &mut Gearbox,
    now_us: &mut u64,
    seconds: f64,
    hz: Option<f64>,
    flags: u32,
    ms: impl Fn(f64) -> f64,
) -> f64 {
    let (mut t, mut over, mut longest) = (0.0, 0.0, 0.0f64);
    while t < seconds {
        let frame = ms(t)
            + if gearbox.three {
                Gearbox::THIRD_MS
            } else {
                0.0
            };
        t += frame / 1000.0;
        *now_us += (frame * 1000.0) as u64;
        gearbox.step(&GearLook {
            now_us: *now_us,
            ms: frame,
            hz,
            even: true,
            flags,
            asked_three: false,
        });
        let follows = hz.map_or(f64::MAX, |hz| hz - hz * hz / 3600.0);
        over = if gearbox.three && 3000.0 / frame > follows {
            over + frame / 1000.0
        } else {
            0.0
        };
        longest = longest.max(over);
    }
    longest
}

#[test]
fn gear_never_over_the_screen() {
    for hz in [60.0, 120.0, 144.0, 164.0, 240.0] {
        // From 12 to 36 ms and back in forty seconds, for five minutes.
        let road = |t: f64| 24.0 + 12.0 * (t * std::f64::consts::TAU / 40.0).sin();
        let mut gearbox = Gearbox::new();
        let mut now_us = 1;
        let over = ride(&mut gearbox, &mut now_us, 300.0, Some(hz), READY, road);
        assert!(over < 5.0, "{hz} Hz: {over:.1} s");
        // A steady heavy scene: 3x where the screen has room for it.
        let mut gearbox = Gearbox::new();
        ride(&mut gearbox, &mut now_us, 10.0, Some(hz), READY, |_| 23.0);
        assert_eq!(gearbox.three, hz > 120.0, "{hz} Hz");
    }
    assert!((Gearbox::limit(164.0) - 52.2).abs() < 0.1);
    assert!((Gearbox::limit(144.0) - 46.1).abs() < 0.1);
}

#[test]
fn gear_waits_for_the_hold() {
    let mut gearbox = Gearbox::new();
    let mut now_us = 1;
    ride(
        &mut gearbox,
        &mut now_us,
        60.0,
        Some(164.0),
        flag::GEAR_FREE,
        |_| 23.0,
    );
    assert!(!gearbox.three);
    ride(&mut gearbox, &mut now_us, 1.0, Some(164.0), READY, |_| 23.0);
    assert!(!gearbox.three);
    ride(&mut gearbox, &mut now_us, 1.0, Some(164.0), READY, |_| 23.0);
    assert!(gearbox.three);
}

#[test]
fn gear_goes_home_at_once_in_a_cutscene() {
    // Whatever the rule and the frame plan say.
    for forced in [0, 2, 3] {
        assert_eq!(three_by(flag::PLAYERS_GEAR, forced, Some(true)), None);
    }
    assert_eq!(
        [0, 2, 3].map(|forced| three_by(READY, forced, Some(true))),
        [Some(true), Some(false), Some(true)]
    );
    let mut gearbox = Gearbox::new();
    let mut now_us = 1;
    ride(&mut gearbox, &mut now_us, 10.0, Some(164.0), READY, |_| {
        23.0
    });
    assert!(gearbox.three);
    // A cut or a fast swing changes nothing, a cutscene does.
    ride(
        &mut gearbox,
        &mut now_us,
        10.0,
        Some(164.0),
        flag::SHORT_QUEUE,
        |_| 14.0,
    );
    assert!(gearbox.three);
    ride(
        &mut gearbox,
        &mut now_us,
        0.02,
        Some(164.0),
        flag::PLAYERS_GEAR,
        |_| 23.0,
    );
    assert!(!gearbox.three);
}

/// 3x that the player chose, where its pictures cannot go behind lists (V-Sync)
/// and with no short queue: as with the brain off, at any rate the screen shows.
#[test]
fn a_players_own_3x_is_left_alone() {
    let own = |hz: Option<f64>, ms: f64, seconds: f64, gearbox: &mut Gearbox, now_us: &mut u64| {
        for _ in 0..(seconds * 1000.0 / ms) as u32 {
            *now_us += (ms * 1000.0) as u64;
            gearbox.step(&GearLook {
                now_us: *now_us,
                ms,
                hz,
                even: false,
                flags: flag::GEAR_FREE,
                asked_three: true,
            });
        }
        gearbox.three
    };
    for (hz, ms) in [
        (Some(165.0), 20.0),
        (Some(120.0), 26.0),
        (Some(165.0), 40.0),
        (None, 12.0),
    ] {
        let mut now_us = 1;
        assert!(
            own(hz, ms, 60.0, &mut Gearbox::new(), &mut now_us),
            "{hz:?} {ms} ms"
        );
    }
    // Uneven or not.
    let (mut gearbox, mut now_us) = (Gearbox::new(), 1);
    own(Some(165.0), 20.0, 1.0, &mut gearbox, &mut now_us);
    gearbox.even.part = 900;
    assert!(own(Some(165.0), 20.0, 10.0, &mut gearbox, &mut now_us));
    // More than the screen has: 2x, and back when it fits.
    assert!(!own(Some(120.0), 18.0, 10.0, &mut gearbox, &mut now_us));
    assert!(own(Some(120.0), 28.0, 25.0, &mut gearbox, &mut now_us));
}

/// Short cameras of a script, one every so many seconds, for ten minutes: at
/// most three changes a minute, and each of them is counted.
#[test]
fn gear_does_not_flap_with_short_cameras() {
    for every in [8, 12, 15, 20, 25, 30, 35, 45, 60] {
        let mut gearbox = Gearbox::new();
        let (mut now_us, mut changes, mut counted) = (1u64, 0, 0);
        let mut queue_since = 0;
        while now_us < 600_000_000 {
            let was = gearbox.three;
            now_us += 23_000;
            let camera = now_us / 1_000_000 % every == 0;
            if camera {
                queue_since = now_us;
            }
            // (The queue counts as short only two seconds behind a camera.)
            let short = now_us - queue_since >= 2_000_000;
            let flags = match (camera, short) {
                (true, _) => flag::PLAYERS_GEAR,
                (false, false) => flag::GEAR_FREE,
                (false, true) => READY,
            };
            let why = gearbox.step(&GearLook {
                now_us,
                ms: 23.0,
                hz: Some(164.0),
                even: true,
                flags,
                asked_three: false,
            });
            changes += u32::from(gearbox.three != was);
            counted += u32::from(why.is_some());
        }
        assert!(changes <= 30, "every {every} s: {changes} in ten minutes");
        assert_eq!(counted, changes, "every {every} s");
    }
}

/// No time of the frames, or a menu, while at 3x: the player's own at once,
/// and 3x again only after the wait behind any change.
#[test]
fn gear_is_the_players_without_the_frames_time() {
    let mut play = Play::warm();
    let mut flags = flag::GEAR_FREE;
    for _ in 0..24 {
        flags = play.frame(|_, took| took.clear()).flags;
    }
    assert_eq!(flags, flag::PLAYERS_GEAR);
    assert_eq!(three_by(flags, 0, Some(true)), None);
    let mut gearbox = Gearbox::new();
    let mut now_us = 1;
    ride(&mut gearbox, &mut now_us, 10.0, Some(164.0), READY, |_| {
        23.0
    });
    assert!(gearbox.three);
    ride(&mut gearbox, &mut now_us, 0.02, Some(164.0), flags, |_| {
        23.0
    });
    assert!(!gearbox.three);
    ride(&mut gearbox, &mut now_us, 19.0, Some(164.0), READY, |_| {
        23.0
    });
    assert!(!gearbox.three);
    ride(&mut gearbox, &mut now_us, 4.0, Some(164.0), READY, |_| 23.0);
    assert!(gearbox.three);
}

#[test]
fn gear_changes_seldom() {
    // To and fro over the edge every five seconds, for ten minutes.
    let road = |t: f64| {
        if (t / 5.0) as u64 % 2 == 0 {
            23.0
        } else {
            17.0
        }
    };
    let mut gearbox = Gearbox::new();
    let (mut now_us, mut changes) = (1, 0);
    for second in 0..600u32 {
        let was = gearbox.three;
        ride(&mut gearbox, &mut now_us, 1.0, Some(164.0), READY, |t| {
            road(f64::from(second) + t)
        });
        changes += u32::from(gearbox.three != was);
    }
    assert!((2..=20).contains(&changes), "{changes}");
}

#[test]
fn gear_leaves_3x_that_comes_unevenly() {
    let mut gearbox = Gearbox::new();
    let mut now_us = 1;
    ride(&mut gearbox, &mut now_us, 10.0, Some(164.0), READY, |_| {
        23.0
    });
    assert!(gearbox.three);
    let mut at = now_us;
    for distance in [3_000u64, 12_000, 8_000].into_iter().cycle().take(900) {
        at += distance;
        gearbox.even.shown(at, true);
    }
    assert!(gearbox.even.bad());
    ride(&mut gearbox, &mut now_us, 55.0, Some(164.0), READY, |_| {
        23.0
    });
    assert!(!gearbox.three);
    ride(&mut gearbox, &mut now_us, 10.0, Some(164.0), READY, |_| {
        23.0
    });
    assert!(gearbox.three);
    // Even ones do not end it.
    for i in 1..=900u64 {
        gearbox.even.shown(now_us + i * 7_700, true);
    }
    assert!(!gearbox.even.bad());
}

// ----------------------------------------------------------- the self-check

/// Plays `frames` with blocks worth `real`, noise and a scene that changes; one
/// end at the card in ten is up to `jitter` ms early or late;
/// what the blocks were thrown out for.
fn learn(play: &mut Play, frames: u32, real: [f32; 3], jitter: f32) -> Vec<Dropped> {
    let mut chance = Chance(11);
    let mut before = [22.0f32; 2];
    let mut late = 0.0;
    let mut dropped = Vec::new();
    for i in 0..frames {
        let took = before[0];
        let orders = play.frame(|_, noted| noted[0].1 = took);
        dropped.extend(play.brain.dropped.take());
        let resting = turns::resting_in(orders.plan, play.begun);
        let saved: f32 = real
            .iter()
            .enumerate()
            .filter(|(k, _)| resting & (1 << k) != 0)
            .map(|(_, ms)| ms)
            .sum();
        let scene = 22.0 + 1.5 * (i as f32 / 200.0).sin() + chance.around(0.3);
        let later = if chance.next() % 10 == 0 {
            chance.around(jitter)
        } else {
            0.0
        };
        before = [before[1], scene - saved + later - late];
        late = later;
    }
    dropped
}

#[test]
fn worth_is_found_within_0_1() {
    let real = [0.30, 0.26, 0.50];
    let mut play = Play::new();
    // (Estimates that are all wrong.)
    play.brain.learn.worth = [0.15; KINDS];
    assert!(learn(&mut play, 8_000, real, 0.0).is_empty());
    let learned = &play.brain.learn;
    for (k, real) in real.into_iter().enumerate() {
        assert!(
            learned.tries[k] >= Learn::FIRST_TRIES,
            "{k}: {} tries",
            learned.tries[k]
        );
        assert!(
            (learned.worth[k] - real).abs() < 0.1,
            "{k}: {} for {real}",
            learned.worth[k]
        );
    }
}

/// Ends that come milliseconds early or late now and then, as in play: a good
/// block is found for what it is, and one that is worth nothing still goes.
#[test]
fn worth_is_found_among_late_ends() {
    let mut play = Play::new();
    let dropped = learn(&mut play, 25_000, [0.57, 0.0, 0.26], 5.0);
    assert_eq!(dropped.iter().map(|d| d.who).collect::<Vec<_>>(), [1]);
    let worth = play.brain.learn.worth;
    assert!(
        (worth[0] - 0.57).abs() < 0.12 && (worth[2] - 0.26).abs() < 0.12,
        "{worth:?}"
    );
}

/// `XIAOHU_AT="3000 block=sky"` in the middle of a try, and `rest=1|0`: what
/// the frame plan says is left out, nothing else, and nothing is tried.
#[test]
fn a_block_left_out_by_hand_is_the_only_one() {
    let mut play = Play::warm();
    while play.brain.learn.trying.is_none_or(|now| now.frames < 300) {
        play.frame(|_, _| {});
    }
    let who = play.brain.learn.trying.unwrap().who;
    let other = 1 << ((who + 1) % 3);
    for out in [other, 0] {
        let mut rested = 0;
        for _ in 0..600 {
            let orders = play.frame(|look, _| (look.out, look.by_hand) = (out, true));
            rested |= turns::resting_in(orders.plan, play.begun);
            assert!(play.brain.learn.trying.is_none());
        }
        assert_eq!(rested, ASKED & !out);
    }
}

#[test]
fn a_worthless_block_is_dropped() {
    let mut play = Play::new();
    let dropped = learn(&mut play, 8_000, [0.30, 0.0, 0.30], 0.0);
    assert_eq!(dropped.iter().map(|d| d.who).collect::<Vec<_>>(), [1]);
    assert_eq!(play.brain.learn.dropped, 0b010);
    for _ in 0..30 {
        let orders = play.frame(|_, _| {});
        assert_eq!(turns::resting_in(orders.plan, play.begun) & 0b010, 0);
    }
}

// ---------------------------------------------------------------- the hold

#[test]
fn hold_share_rises_when_lists_come_early() {
    let mut share = Share::new();
    let depth = |us: f32| Depth {
        new: true,
        us,
        last_us: us,
        least_us: 6_900.0,
    };
    let (mut begun, mut now_us) = (0, 100_000_000u64);
    let mut run = |share: &mut Share, us: f32, seconds: f32| {
        for _ in 0..(seconds / 0.0229) as u32 {
            begun += 1;
            now_us += 22_900;
            share.step(depth(us), true, begun, now_us);
        }
    };
    run(&mut share, 9_000.0, 10.0);
    assert_eq!(share.part, Share::START);
    assert!((13_730..=13_740).contains(&share.target_us(22.9)));
    // Too little for the pictures to go behind their lists.
    run(&mut share, 5_000.0, 1.3);
    assert!((share.part - 0.65).abs() < 1e-4, "{}", share.part);
    run(&mut share, 5_000.0, 20.0);
    assert_eq!(share.part, Share::MOST);
    // Back slowly once it is enough.
    run(&mut share, 9_000.0, 26.0);
    assert!((share.part - 0.70).abs() < 1e-4, "{}", share.part);
    run(&mut share, 9_000.0, 120.0);
    assert!((share.part - Share::START).abs() < 1e-4);
    // The card nearly ran dry, three times within a second.
    for us in [2_000.0, 9_000.0, 2_000.0, 9_000.0, 2_000.0] {
        run(&mut share, us, 0.03);
    }
    assert!((share.part - 0.65).abs() < 1e-4, "{}", share.part);
    // The same reading over and over is one, and three that lie apart are no
    // sign either.
    let mut share = Share::new();
    for frame in 0..200u64 {
        let new = frame % 70 == 0;
        let depth = Depth {
            new,
            us: 9_000.0,
            last_us: 2_000.0,
            least_us: 1_000.0,
        };
        share.step(depth, true, 1_000 + frame, 100_000_000 + frame * 22_900);
    }
    assert_eq!(share.part, Share::START);
    // Never outside its limits, however long the frames.
    assert_eq!(
        (share.target_us(10.0), share.target_us(60.0)),
        (12_000, 16_000)
    );
}

// ------------------------------------------------------------------- off

#[test]
fn off_gives_everything_back_in_one_frame() {
    assert!(!on(), "nobody asked for it");
    // What was in force says nothing any more, at once and to everybody.
    let everything = flag::RESTS | flag::FACES | flag::DETAIL | READY;
    Orders {
        plan: 0,
        flags: everything,
        hold_us: 9_000,
    }
    .publish();
    assert_eq!(hold_target_us(), None);
    assert_eq!(three(), None);
    assert!(!rests() && !cuts_detail() && !plans() && !may_hold() && !gears());
    let works = [Work::Faces, Work::LightCheck, Work::LightCache, Work::Water];
    for who in works {
        assert_eq!(rate(who), None);
        assert_eq!(rate_by(who, Orders::NONE.flags), None);
    }
    assert_eq!(
        works.map(|who| rate_by(who, everything)),
        [Some(30), Some(20), Some(30), Some(20)]
    );
    assert_eq!(rate_by(Work::Faces, flag::RESTS), None);
    Orders::NONE.publish();
    // Turned on again it begins with nothing.
    let mut play = Play::warm();
    play.brain.starts(play.begun, play.now_us);
    assert_eq!(play.frame(|_, _| {}).plan, 0);
    assert_eq!(play.last_of(4, |_, _| {}).hold_us, 0);
}

/// The switch, the orders and the gear as the whole process has them: turned
/// off, on again and off for good, by the functions the menu and the frame plan
/// call. In a process of its own, since every other test needs the brain off.
#[test]
fn turned_off_everything_ends_and_on_it_begins_anew() {
    const CHILD: &str = "XIAOHU_TEST_BRAIN_SWITCH";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().expect("this test binary"))
            .args([
                "--exact",
                "brain::tests::turned_off_everything_ends_and_on_it_begins_anew",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("XIAOHU_BRAIN", "0")
            .env("XIAOHU_BRAIN_PARTS", "rest,hold,gear,detail")
            .env_remove("VICTORY_BRAIN_PARTS")
            .output()
            .expect("a second process");
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && said.contains("1 passed"),
            "{said}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    // (Orders hold only while somebody settles the frames.)
    let settled = || {
        crate::guard::note_tick(0);
        crate::guard::frame_begins(0, [None, None]);
        assert!(crate::guard::is_settled());
    };
    // As while blocks rest, the tick is held and 3x runs.
    let in_force = || {
        settled();
        let flags = flag::RESTS | flag::FACES | flag::DETAIL | READY;
        Orders {
            plan: turns::plan([0b001, 0b010, 0b100]),
            flags,
            hold_us: 9_000,
        }
        .publish();
        crate::rests::follow(true);
        let mut gearbox = GEARBOX.lock().unwrap();
        (gearbox.three, gearbox.last_us) = (true, crate::host::now_us());
        RULE.store(RULE_THREE, Relaxed);
    };
    let play = |flags| {
        Orders {
            flags,
            ..Orders::NONE
        }
        .publish()
    };
    let asks = || Rest::ALL.into_iter().any(turns::may_rest);
    let present = || {
        gear(
            Instant::now(),
            Duration::from_millis(23),
            Some(164.0),
            true,
            false,
        )
    };

    note_step(Duration::from_millis(22), false);
    assert_eq!(next_time(&mut 0), None, "nothing is noted while it is off");
    assert!(!on());
    ask(true);
    note_step(Duration::from_millis(22), true);
    assert_eq!(next_time(&mut 0), None, "the pacer has the better time");
    note_step(Duration::from_millis(22), false);
    assert_eq!(next_time(&mut 0), Some((0, 22_000)));
    assert!(on() && plans() && may_hold() && gears());
    // Nobody feeds the guard here: the title's own way.
    turns::frame_begins();
    assert_eq!((three(), hold_target_us(), rests()), (None, None, false));

    in_force();
    assert_eq!(
        (three(), hold_target_us(), rests()),
        (Some(true), Some(9_000), true)
    );
    // The next frame's number comes with its own plan.
    turns::frame_begins();
    assert!(!asks() && !crate::rests::follows());

    // Off, on another thread than the render thread's: before its next frame.
    in_force();
    ask(false);
    assert!(!on() && !rests() && !cuts_detail() && !crate::rests::follows());
    assert_eq!((three(), hold_target_us()), (None, None));
    assert!(turns::full_rate(), "nothing rests by the old turns either");
    assert!(!asks());
    turns::frame_begins();
    assert!(!asks());

    // On again: 3x is not where it was left.
    ask(true);
    play(READY);
    assert_eq!(three(), None, "the player's own until the rule has looked");
    present();
    assert_eq!(three(), Some(false));

    // The same for its part alone, and behind a menu or without a time.
    in_force();
    assert!(ask_word("gear", "0") && ask_word("gear", "1"));
    present();
    assert_eq!(three(), Some(false));
    in_force();
    Orders::NONE.publish();
    play(READY);
    assert_eq!(three(), None);
    present();
    assert_eq!(three(), Some(false));

    in_force();
    assert!(ask_word("rest", "0"));
    assert!(!plans() && !rests() && !crate::rests::follows() && !asks());
    assert!(on() && gears());
    assert!(ask_word("rest", "1") && plans());
    assert!(ask_word("block", "sky") && ask_word("block", "none"));
    assert!(!ask_word("block", "clouds") && !ask_word("brain", "maybe") && !ask_word("sky", "1"));

    // A game tick saw a cutscene, a menu or the like: the very next one is the
    // title's own, though the render thread has settled nothing of it yet.
    in_force();
    for own in [
        sign::CUTSCENE,
        sign::FADE,
        sign::PAUSED,
        sign::MENU,
        sign::MAP,
        sign::PHOTO,
        sign::OVERLAY,
        sign::LOADING,
    ] {
        crate::guard::note_tick(0);
        assert_eq!(hold_target_us(), Some(9_000));
        crate::guard::note_tick(own);
        assert!(!crate::guard::now().own_way, "not settled yet");
        assert_eq!(hold_target_us(), None, "{}", sign::text(own));
    }

    // A fault: off, and it stays off.
    in_force();
    give_up("a test");
    assert!(!on() && !crate::rests::follows());
    assert_eq!((three(), hold_target_us()), (None, None));
    ask(true);
    assert!(!on());
}
