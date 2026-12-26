//! `XIAOHU_HOLD_RULE=new`: the checks of the old rule, three of them with limits
//! of their own and the reason for each, and what the new one is there for.

use super::*;

/// The rule this thread's holds are made with, until it is dropped.
struct By(Option<Rule>);

fn by(rule: Rule) -> By {
    By(RULE_HERE.replace(Some(rule)))
}

impl Drop for By {
    fn drop(&mut self) {
        RULE_HERE.set(self.0);
    }
}

#[test]
fn the_other_checks_of_the_old_rule_hold_as_they_are() {
    let _new = by(Rule::New);
    assert_eq!(Hold::new(AUTO).rule, Rule::New);
    let checks: [fn(); 26] = [
        a_steady_card_gets_a_steady_hold_and_never_stands,
        frames_that_wait_on_the_titles_side_are_drained_too,
        a_queue_of_uneven_depth_is_drained_too,
        a_processor_at_its_limit_never_gets_a_hold,
        a_hitch_of_100_ms_is_let_go_at_once_and_the_hold_comes_back,
        where_the_game_goes_on_a_hold_ends_without_a_short_tick,
        a_pc_that_slept_or_a_stall_never_holds_a_tick,
        a_tick_behind_a_gap_is_not_held,
        what_the_card_stood_in_a_menu_counts_for_no_frame,
        from_a_light_place_into_a_heavy_one_the_hold_does_not_stay_away,
        a_whole_queue_ends_a_long_wait_for_the_next_try,
        a_queue_that_is_short_by_itself_is_left_alone_while_the_card_stands,
        what_the_queue_holds_by_itself_is_not_learned_with_a_hold,
        behind_a_load_the_hold_is_back_within_two_seconds,
        many_hitches_do_not_lower_the_goal,
        from_2x_to_3x_and_back_the_hold_stays,
        a_driver_that_sleeps_by_itself_is_left_alone,
        a_driver_that_sleeps_now_and_then_changes_nothing,
        a_hidden_window_a_limit_and_a_loading_screen_let_go_at_once,
        no_sum_holds_a_tick_for_a_whole_frame,
        a_target_given_is_kept_and_its_own_is_never_under_the_pacers,
        at_30_frames_a_second_the_queue_reaches_over_the_titles_pause,
        a_card_done_early_wakes_the_tick_and_stands_far_less,
        what_was_learned_from_a_card_that_stood_ends_with_the_hold,
        a_hold_turned_on_anew_while_frames_are_under_way_is_back_at_once,
        the_line_says_what_was_held_and_let_go,
    ];
    checks.iter().for_each(|check| check());
}

/// A 20 ms queue cannot cover all of the gap between lists at 30 fps.
/// As it drains, eight short stands in sixteen frames used to be mistaken
/// for a processor at its limit, letting the queue fill again and again.
#[test]
fn consecutive_short_stands_at_30_fps_do_not_end_the_hold() {
    for rule in [Rule::Old, Rule::New] {
        let _rule = by(rule);
        for wake_on_stand in [false, true] {
            for jitter in [0, 100, 500] {
                let mut queue = Queue::new(AUTO);
                queue.pauses = true;
                queue.wake_on_stand = wake_on_stand;
                let load = Load {
                    card: 33_333,
                    jitter,
                    ..CARD
                };
                queue.run(300, load);
                let rows = queue.run(600, load);
                let case = (rule, wake_on_stand, jitter);
                assert_eq!(queue.hold.window.let_go, [0; WHYS], "{case:?}");
                assert!(mean(&rows, |r| r.delay) < 50_000, "{case:?}");
                assert!(mean(&rows, |r| r.stood) < 100, "{case:?}");
            }
        }
    }
}

/// The old limit: no tick held from the sixth frame on. Here from the eighth: a
/// third stand in a row is waited for, and the hold then fades from a longer one.
/// (With two, one rough stretch of the title's ended the hold for seconds.)
#[test]
fn a_title_that_becomes_the_limit_is_let_go_two_frames_later() {
    let _new = by(Rule::New);
    let mut queue = Queue::new(AUTO);
    queue.run(300, CARD);
    assert!(queue.hold.lead != 0);
    let turning = queue.run(8, PROCESSOR);
    assert_eq!(turning[7].held, 0);
    assert_eq!(queue.hold.window.let_go[Why::Processor as usize], 1);
    let after = queue.run(600, PROCESSOR);
    assert_eq!(most(&after, |r| r.held), 0);
    assert!(mean(&after, |r| r.interval) <= PROCESSOR.render);
}

/// The old rule learns here how much the pause needs, and the card stands no
/// more. The new one does not learn it: 48 stands in 1,800 frames, none of a
/// whole millisecond, 40 us a frame, for 1.7 ms less in the queue. (Learned from
/// frames in which the title was late, it asked for more than the pause in play.)
#[test]
fn what_the_titles_pause_needs_is_found_by_the_floor_alone() {
    let _new = by(Rule::New);
    let mut queue = Queue::new(AUTO);
    (queue.ahead, queue.pauses, queue.asked) = (24_000, true, Some(8_000));
    let load = Load {
        render: 14_000,
        ..CARD
    };
    queue.run(600, load);
    let rows = queue.run(1_800, load);
    let stands = rows.iter().filter(|r| r.stood >= STOOD_US).count();
    assert!(stands <= 60, "{stands}");
    assert!(most(&rows, |r| r.stood) < 1_000 && mean(&rows, |r| r.stood) < 50);
    assert!(mean(&rows, |r| r.held) > 12_000 && mean(&rows, |r| r.depth) < 14_000);
    assert_eq!(queue.hold.window.let_go, [0; WHYS]);

    let mut hold = Hold::new(AUTO);
    (hold.asked_us, hold.period, hold.need) = (8_000, 22_900, 11_000);
    assert_eq!(hold.target(), 8_000);
}

/// The old limit: 2 ms and more of delay behind the stall, and back at 1,460
/// frames. Here it costs 1.1 ms, and is gone within 360: that is what the rule
/// is for.
#[test]
fn a_single_stall_of_the_titles_costs_little_and_not_for_long() {
    let _new = by(Rule::New);
    let mut queue = Queue::new(AUTO);
    queue.run(300, CARD);
    let before = mean(&queue.rows[250..], |r| r.delay);
    queue.frame(Load {
        stall: 14_000,
        ..CARD
    });
    let behind = queue.run(60, CARD);
    assert!(queue.hold.least > 12_000, "it is kept from standing again");
    assert_eq!(most(&behind, |r| r.stood), 0);
    let cost = mean(&behind[20..], |r| r.delay).saturating_sub(before);
    assert!((500..2_000).contains(&cost), "{cost}");
    let later = queue.run(300, CARD);
    assert!(mean(&later[200..], |r| r.delay) < before + 700);
    assert_eq!(queue.hold.window.let_go, [0; WHYS]);
}

/// A hold at 28 ms a frame whose tick is held each time: from a tick to its
/// frame sent 34 ms, a goal of 16.
fn heavy(lead: u64) -> Hold {
    let mut hold = Hold::new(AUTO);
    (hold.period, hold.way, hold.base) = (28_000, 34_000, 25_000);
    (hold.asked_us, hold.lead) = (16_000, lead);
    assert_eq!(hold.goal(), 16_000);
    // (The first of all says nothing of a stand.)
    frame(&mut hold, 1, 0);
    hold
}

fn frame(hold: &mut Hold, number: u64, stood: u64) {
    let now = 1_000_000 + number * 28_000;
    hold.ticked(number, now, now - 10_000);
    hold.sent(number, now + 10_000, stood);
}

#[test]
fn a_stand_moves_the_floor_from_the_goal_and_never_from_a_lead_not_yet_down() {
    // 26 ms in the queue, still to be drained to 16.
    let old = {
        let _old = by(Rule::Old);
        let mut hold = heavy(60_000);
        frame(&mut hold, 2, 6_000);
        hold
    };
    assert_eq!((old.lead, old.floor_us()), (64_000, 30_000));

    let _new = by(Rule::New);
    let mut hold = heavy(60_000);
    frame(&mut hold, 2, 6_000);
    assert_eq!(
        (hold.lead, hold.floor_us()),
        (60_000, 17_500),
        "1.5 ms at most"
    );
    // It sinks from the next frame on, and nothing steps down behind it.
    (3..13).for_each(|number| frame(&mut hold, number, 0));
    assert_eq!(hold.floor_us(), 17_420);
    // Another within 16 frames counts whole, from where the floor is.
    frame(&mut hold, 13, 3_000);
    assert_eq!((hold.lead, hold.floor_us()), (60_000, 20_420));
    frame(&mut hold, 14, 0);
    frame(&mut hold, 15, 30_000);
    assert_eq!(hold.floor_us(), 20_412 + 4_000, "4 ms at most");
    // Sixteen frames on it is one by itself again.
    (16..32).for_each(|number| frame(&mut hold, number, 0));
    let floor = hold.floor_us();
    assert_eq!(floor, 24_412 - 16 * 8);
    frame(&mut hold, 32, 2_000);
    assert_eq!(hold.floor_us(), floor + 500);

    // A lead that is down goes up at once, by as much as the floor.
    let mut hold = heavy(50_000);
    frame(&mut hold, 2, 2_000);
    assert_eq!((hold.lead, hold.floor_us()), (50_500, 16_500));
    // In a long quiet time the floor is gone and the goal steers.
    (3..2_100).for_each(|number| frame(&mut hold, number, 0));
    assert_eq!((hold.least, hold.floor_us()), (0, 0));
    assert!(
        hold.since_stood < QUIET,
        "what the beginning of a hold goes by"
    );
}

#[test]
fn consecutive_stands_get_extra_room_only_while_the_floor_is_falling() {
    let _new = by(Rule::New);
    let mut hold = heavy(50_000);
    frame(&mut hold, 2, 400);
    assert_eq!(hold.floor_us(), 16_100);
    frame(&mut hold, 3, 400);
    assert_eq!(hold.floor_us(), 16_500);
    hold.way -= 500;
    frame(&mut hold, 4, 400);
    assert_eq!(hold.floor_us(), 18_000);
    frame(&mut hold, 5, 0);
    hold.way -= 500;
    frame(&mut hold, 6, 400);
    assert_eq!(hold.floor_us(), 18_392);
}

#[test]
fn frames_ticked_before_the_floor_moved_do_not_move_it_again() {
    let _new = by(Rule::New);
    let mut hold = heavy(50_000);
    // Two are under way when the card stands.
    for number in [2, 3] {
        hold.ticked(number, 1_050_000 + number, 1_040_000);
    }
    hold.sent(2, 1_070_000, 2_000);
    hold.sent(3, 1_090_000, 1_900);
    assert_eq!((hold.lead, hold.floor_us()), (50_500, 16_500));
    // Nor does one that was not held.
    hold.ticked(4, 1_100_000, 1_099_800);
    hold.sent(4, 1_110_000, 1_900);
    assert_eq!((hold.lead, hold.floor_us()), (50_500, 16_500));
}

#[test]
fn three_long_stands_in_a_row_end_the_hold_and_two_do_not() {
    let _new = by(Rule::New);
    let let_go = |stands: &[u64]| {
        let mut hold = heavy(50_000);
        for (number, &stood) in (2..).zip(stands) {
            frame(&mut hold, number, stood);
        }
        assert_eq!(
            hold.lead == 0,
            hold.window.let_go[Why::Processor as usize] == 1
        );
        hold.lead == 0
    };
    assert!(!let_go(&[5_000, 5_000]));
    assert!(!let_go(&[5_000, 5_000, 0, 5_000, 5_000]));
    assert!(let_go(&[5_000, 5_000, 5_000]));
    assert!(let_go(&[500, 500, 2_000]));
    assert!(!let_go(&[5_000, 5_000, 1_999]), "the last one long");
    // Half of 16 frames, however short.
    let half = [0, 500].repeat(8);
    assert!(let_go(&half) && !let_go(&half[..15]));
}

/// The times of 1,100 real frames of a heavy scene: what the card took, and from
/// a tick to its frame sent where nothing waited. In us.
const HEAVY: &str = include_str!("heavy.txt");

/// The title and the card of the simulator the rule was found with: the title is
/// never more than two frames past the card's last end, and the card has two
/// fifths of a frame early and the rest from 5 ms before it is sent whole. The
/// first 200 frames as they were, then one in which the title takes 35 ms more.
/// A row for each frame.
fn replay(rule: Rule) -> (Hold, Vec<Row>) {
    const TICK: u64 = 8_000;
    const SENDS: u64 = 14_000;
    let _rule = by(rule);
    let mut hold = Hold::new(AUTO);
    let mut to_come: Vec<(u64, u64, What)> = Vec::new();
    let mut rows: Vec<Row> = Vec::new();
    let tell = |hold: &mut Hold, to_come: &mut Vec<(u64, u64, What)>, now: u64| {
        to_come.sort_by_key(|&(at, number, _)| (at, number));
        while to_come.first().is_some_and(|&(at, ..)| at <= now) {
            let (at, number, what) = to_come.remove(0);
            match what {
                What::Started => hold.started(number, at),
                What::Sent(stood) => hold.sent(number, at, stood),
                What::Landed => hold.landed(number, at),
            }
        }
    };
    let frames = HEAVY.lines().map(|line| {
        let (card, way) = line.split_once(' ').unwrap();
        (card.parse::<u64>().unwrap(), way.parse::<u64>().unwrap())
    });
    let first = frames.clone().next().unwrap().0;
    let begin = 10_000_000;
    hold.landed = Some((0, begin));
    // When the card was done with the last frame, and with the one before.
    let (mut done, mut before) = (begin, begin - first);
    let (mut tick_end, mut last_sent) = (begin - 2 * first, begin - first);
    for (number, (card, way)) in (1..).zip(frames) {
        let way = way + if number == 201 { 35_000 } else { 0 };
        let arrived = tick_end;
        let mut now = arrived;
        tell(&mut hold, &mut to_come, now);
        let asked = asked_us(AUTO, hold.period).unwrap();
        hold.arrive(now, 0, Ok(asked));
        while let Step::Until(at) = hold.step(now, number, arrived) {
            let news = to_come.iter().filter_map(|&(done, _, what)| {
                (matches!(what, What::Landed) && now < done && done < at).then_some(done)
            });
            now = news.min().unwrap_or(at);
            tell(&mut hold, &mut to_come, now);
        }
        assert!(now - arrived <= HELD_MOST_US.min(hold.period * 3 / 4 + 1_000));
        hold.ticked(number, now, arrived);
        let flip = (now + TICK).max(before - 1_000);
        tick_end = flip + 400;
        let sent = (flip + (way - TICK).max(2_000))
            .max(last_sent + SENDS)
            .max(done - 1_000);
        let early = card * 42 / 100;
        let rest = (done.max(sent - 17_000) + early).max(sent - 5_000);
        let end = (rest + card - early).max(sent + 1_500);
        let row = Row {
            held: now - arrived,
            depth: end - sent,
            delay: end - now,
            interval: end - done,
            stood: (end - done).saturating_sub(card),
        };
        to_come.extend([
            (sent - 17_000, number, What::Started),
            (sent, number, What::Sent(row.stood)),
            (end, number, What::Landed),
        ]);
        rows.push(row);
        (before, done, last_sent) = (done, end, sent);
    }
    (hold, rows)
}

/// A stretch like one of real play, in which the log said a queue of 27.4, 27.0,
/// 25.5 and 22.8 ms with a goal of 16.7: one long frame, and what follows in
/// windows of five seconds.
#[test]
fn behind_a_long_frame_in_a_heavy_scene_the_queue_comes_down() {
    let near = |got: u64, ms: f64| (got as f64 / 1000.0 - ms).abs() < 0.1;
    let windows = |rows: &[Row]| -> Vec<(u64, u64)> {
        assert_eq!(rows.len(), 1_100);
        rows[200..1_085]
            .chunks(177)
            .map(|five| (mean(five, |r| r.depth), mean(five, |r| r.delay)))
            .collect()
    };
    let (old, old_rows) = replay(Rule::Old);
    let (new, new_rows) = replay(Rule::New);
    let (before, now) = (windows(&old_rows), windows(&new_rows));
    for (got, (queue, delay)) in before.iter().zip([
        (25.8, 68.2),
        (26.6, 64.7),
        (26.3, 64.3),
        (24.3, 61.0),
        (24.0, 63.9),
    ]) {
        assert!(near(got.0, queue) && near(got.1, delay), "old: {before:?}");
    }
    for (got, (queue, delay)) in now.iter().zip([
        (20.3, 62.5),
        (19.3, 56.3),
        (18.5, 55.5),
        (16.6, 52.4),
        (16.5, 52.0),
    ]) {
        assert!(near(got.0, queue) && near(got.1, delay), "new: {now:?}");
    }
    assert!(
        before[1..]
            .iter()
            .zip(&now[1..])
            .all(|(old, new)| new.1 + 8_000 < old.1)
    );
    for (hold, rows) in [(&old, &old_rows), (&new, &new_rows)] {
        assert_eq!(hold.window.let_go, [0; WHYS]);
        // (The long frame itself, and no other of note.)
        assert!(mean(&rows[377..], |r| r.stood) < 10);
    }
}

/// Numbers out of nowhere, the same each time.
struct Dice(u64);

impl Dice {
    fn below(&mut self, most: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % most
    }

    /// About `usual`, and one in forty anything up to twelve days.
    fn about(&mut self, usual: u64) -> u64 {
        if self.below(40) == 0 {
            self.below(1 << 40)
        } else {
            usual / 2 + self.below(usual)
        }
    }
}

#[test]
fn no_wild_input_holds_a_tick_longer_than_the_bound() {
    for rule in [Rule::Old, Rule::New] {
        let _rule = by(rule);
        let mut dice = Dice(0x9E37_79B9_7F4A_7C15);
        let (mut waits, mut raised) = (0, 0);
        for _ in 0..300 {
            let mut hold = Hold::new(AUTO);
            let mut now = 10_000_000;
            for number in 1..=200 {
                now += dice.about(22_000);
                if dice.below(20) == 0 {
                    hold.lead = dice.about(50_000);
                    hold.least = dice.about(14_000);
                    hold.least_way = dice.about(30_000);
                    hold.base = dice.about(20_000);
                }
                if dice.below(20) == 0 {
                    hold.fading = dice.about(9_000);
                }
                let arrived = now;
                hold.pacer_us = dice.about(8_000);
                let (slept, asked) = (dice.about(1_000), dice.about(14_000));
                hold.arrive(now, slept, Ok(asked));
                let most = if hold.period == 0 && hold.lead == 0 {
                    HELD_MOST_US
                } else {
                    HELD_MOST_US.min(hold.period * 3 / 4)
                };
                while let Step::Until(at) = hold.step(now, number, arrived) {
                    assert!(at > now && at - arrived <= most, "{rule:?} {hold:?}");
                    waits += 1;
                    now = at;
                }
                hold.ticked(number, now, arrived);
                assert!(hold.held <= HELD_MOST_US);
                hold.started(number, now + dice.about(2_000));
                let sent = now + dice.about(20_000);
                let stood = if dice.below(8) == 0 {
                    dice.about(5_000)
                } else {
                    0
                };
                let least = hold.least;
                hold.sent(number, sent, stood);
                raised += u32::from(hold.least > least);
                if dice.below(30) != 0 {
                    hold.landed(number, sent + dice.about(14_000));
                }
            }
        }
        assert!(waits > 1_000 && raised > 50, "{rule:?} {waits} {raised}");
    }
}

#[test]
fn the_rule_is_the_old_one_until_asked_and_a_change_begins_from_nothing() {
    for (text, rule) in [
        ("old", Some(Rule::Old)),
        ("new", Some(Rule::New)),
        (" NEW ", Some(Rule::New)),
        ("\"new\"", Some(Rule::New)),
        ("1", None),
        ("on", None),
        ("", None),
    ] {
        assert_eq!(parse_rule(text), rule, "{text:?}");
    }

    // The real switch, and the one hold there is. (Nothing else in a test run
    // touches them.)
    RULE_HERE.set(None);
    RULE.store(Rule::Old as u32, Relaxed);
    let learned = || {
        let mut hold = state();
        (hold.lead, hold.least, hold.least_way) = (60_000, 30_000, 34_000);
        (hold.need, hold.period, hold.held) = (20_000, 28_000, 14_000);
    };
    let has = || {
        let hold = state();
        (hold.rule, hold.lead, hold.floor(), hold.need, hold.held)
    };
    *state() = Hold::new(AUTO);
    learned();
    // No word of ours, or the rule there is: the hold goes on.
    assert!(!ask_rule("soon") && ask_rule("old"));
    assert_eq!(has(), (Rule::Old, 60_000, 30_000, 20_000, 14_000));
    assert!(ask_rule("new"));
    assert_eq!(has(), (Rule::New, 0, 0, 0, 0));
    learned();
    assert!(ask_rule("new"));
    assert_eq!(has().1, 60_000);
    assert!(ask_rule("old"));
    assert_eq!(has(), (Rule::Old, 0, 0, 0, 0));
}

#[test]
fn the_line_says_the_floor_what_steers_and_the_rule() {
    for (rule, name) in [(Rule::Old, "rule old"), (Rule::New, "rule new")] {
        let _rule = by(rule);
        let mut queue = Queue::new(AUTO);
        queue.run(300, CARD);
        let said = |queue: &Queue| text(&queue.hold, &queue.hold.window).unwrap();
        let line = said(&queue);
        assert!(
            line.ends_with(&format!("floor 0.0 ms, now steered by the goal, {name}")),
            "{line}"
        );
        (queue.hold.least, queue.hold.least_way) = (26_400, queue.hold.way);
        let line = said(&queue);
        assert!(
            line.ends_with(&format!("floor 26.4 ms, now steered by the floor, {name}")),
            "{line}"
        );
        queue.hold.let_go(Why::Hidden, 0);
        let line = said(&queue);
        assert!(
            line.contains("floor 0.0 ms, now steered by nothing"),
            "{line}"
        );
    }
}
