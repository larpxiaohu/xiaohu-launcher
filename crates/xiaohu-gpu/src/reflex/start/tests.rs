use super::*;

/// Frames that were measured, one a line: from its tick to its flip, and the
/// card's time for it, in us. 25 Dec, frame generation 2x, the card the limit,
/// ticks held: a camera that turns on the spot, and a walk.
const TURN: &str = include_str!("turn.txt");
const WALK: &str = include_str!("walk.txt");

fn recorded(text: &str) -> Vec<(u64, u64)> {
    let frames: Vec<_> = text
        .lines()
        .map(|line| {
            let (way, card) = line.split_once(' ').expect("two numbers");
            (way.parse().expect("us"), card.parse().expect("us"))
        })
        .collect();
    assert_eq!(frames.len(), 1200);
    frames
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Keeps {
    /// As the title does it: only the finished frame waits.
    Flip,
    /// The tick too, an interval behind the last one: the rate and nothing else.
    Rate,
    /// The tick in step with its flip.
    Step,
}

#[derive(Clone, Copy, Debug)]
struct Row {
    tick: u64,
    flip: u64,
    /// The card is done with the picture that is made behind the flip.
    shown: u64,
    /// The driver's sleep rested at the tick.
    rests: bool,
}

/// The frames `FREE` first ones go as the title has them: all stages are full then.
const FREE: usize = 300;
/// From here on what is measured is the steady state.
const FROM: usize = 600;

/// The title's three threads one behind the other, each with one frame, a card,
/// and the flip's clock. The tick takes 8.4 ms, the rest of the way is the render
/// thread's; the picture that is made behind the flip takes the card 1.1 ms.
fn play(frames: &[(u64, u64)], interval: u64, keeps: Keeps) -> (Vec<Row>, Start) {
    play_with(frames, interval, keeps, 0, Driver::Off)
}

/// The driver's sleep before each tick: none sooner than so many us behind the last.
/// It sleeps in the first frames too, and those are a cutscene then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Driver {
    Off,
    /// It rests where it is asked to, as [`ask_driver`] does it, and only there.
    Asked(u64),
    /// It goes on whatever is asked.
    Sleeps(u64),
}

/// `pictures`: what the pacer of generated pictures asks for.
fn play_with(
    frames: &[(u64, u64)],
    interval: u64,
    keeps: Keeps,
    pictures: u64,
    driver: Driver,
) -> (Vec<Row>, Start) {
    const TICK: u64 = 8_400;
    let zero = 1_000_000;
    let mut start = Start::new();
    let (mut built, mut taken, mut rendered, mut sent, mut done) = (zero, zero, zero, zero, zero);
    let (mut last, mut slot) = (0, 0);
    let mut told: Vec<Flip> = Vec::new();
    let mut rows = Vec::new();
    for (n, &(way, card)) in frames.iter().enumerate() {
        let number = n as u64 + 1;
        let film = n < FREE;
        let keeps = if film && driver == Driver::Off { Keeps::Flip } else { keeps };
        let came = built.max(taken);
        let mut rests = false;
        let tick = match keeps {
            Keeps::Flip => came,
            Keeps::Rate => came.max(last + interval),
            Keeps::Step => {
                // (What was at its flip by now is known.)
                told.retain(|&flip| {
                    if flip.now <= came {
                        start.flipped(flip, interval);
                    }
                    flip.now > came
                });
                let woke = match driver {
                    Driver::Off => came,
                    Driver::Sleeps(apart) => came.max(last + apart),
                    Driver::Asked(apart) => {
                        rests = start.driver_to_rest(came, false);
                        if rests { came } else { came.max(last + apart) }
                    }
                };
                let tick = start.until(number, woke, film, woke - came);
                start.ticked(number, tick, woke);
                tick
            }
        };
        last = tick;
        let posted = (tick + TICK).max(rendered);
        taken = posted;
        built = posted + 200;
        let begun = posted.max(sent);
        let first = (posted + 1_500).max(sent);
        rendered = (posted + way.saturating_sub(TICK + 1_000).max(3_000)).max(sent);
        let whole = rendered + 800;
        let own = (first.max(done) + card).max(whole + 1_500);
        // As `frame::wait`: the next tick of the clock, or at once if one has passed.
        let next = ((whole - zero) / interval + 1).max(slot + 1);
        let passed = next > slot + 1;
        slot = next - u64::from(passed);
        let due = zero + slot * interval;
        let flip = if passed { whole } else { whole.max(due) };
        sent = flip + 400;
        if keeps == Keeps::Step {
            let done = (own <= flip).then_some(own);
            told.push(Flip { number, came: whole, due, now: flip, done, ready: begun - posted, pictures });
        }
        done = own.max(flip) + 1_100;
        rows.push(Row { tick, flip, shown: done, rests });
    }
    (rows, start)
}

fn middle(rows: &[Row], of: impl Fn(&Row) -> u64) -> u64 {
    let mut all: Vec<u64> = rows.iter().map(of).collect();
    all.sort_unstable();
    all[all.len() / 2]
}

fn delay(rows: &[Row]) -> u64 {
    middle(rows, |row| row.shown - row.tick)
}

/// Of 1,000 pictures, those that came more than 2 ms off their distance.
fn uneven(rows: &[Row], interval: u64) -> usize {
    let off = rows.windows(2).filter(|two| (two[1].shown - two[0].shown).abs_diff(interval) > 2_000);
    off.count() * 1000 / (rows.len() - 1)
}

#[test]
fn a_frame_waits_before_its_tick_and_not_behind_it() {
    // (Recorded frames, interval; the delay today; at most: the delay in step, pictures of 1,000 off their distance.)
    for (name, text, interval, today, most, off) in [
        ("turn, 40", TURN, 25_000, 75_000..76_000, 41_000, 7),
        ("walk, 40", WALK, 25_000, 75_000..76_000, 46_000, 15),
        ("turn, 30", TURN, 33_333, 100_000..101_000, 41_000, 3),
        ("walk, 30", WALK, 33_333, 100_000..101_000, 45_000, 3),
    ] {
        let frames = recorded(text);
        let (before, _) = play(&frames, interval, Keeps::Flip);
        let (after, start) = play(&frames, interval, Keeps::Step);
        let (before, after) = (&before[FROM..], &after[FROM..]);
        assert!(today.contains(&delay(before)), "{name}: {}", delay(before));
        assert!(delay(after) < most, "{name}: {} us, {start:?}", delay(after));
        let (was, is) = (uneven(before, interval), uneven(after, interval));
        assert!(is <= was + off, "{name}: {is} of 1,000 pictures uneven, {was} before");
        // The rate is the same: over 600 frames within one interval.
        let took = |rows: &[Row]| rows[rows.len() - 1].flip - rows[0].flip;
        assert!(took(after).abs_diff(took(before)) <= interval, "{name}");
    }
}

#[test]
fn with_generated_pictures_the_next_frame_lies_ready() {
    // (The pacer asks for three fifths of half a frame.)
    for (name, text, interval, pictures, most) in [
        ("turn, 40", TURN, 25_000, 7_500, 43_500),
        ("walk, 40", WALK, 25_000, 7_500, 47_500),
        ("turn, 30", TURN, 33_333, 10_000, 51_000),
        ("walk, 30", WALK, 33_333, 10_000, 52_000),
    ] {
        let frames = recorded(text);
        let (before, _) = play(&frames, interval, Keeps::Flip);
        let (bare, _) = play(&frames, interval, Keeps::Step);
        let (after, start) = play_with(&frames, interval, Keeps::Step, pictures, Driver::Off);
        let [before, bare, after] = [&before, &bare, &after].map(|rows| &rows[FROM..]);
        assert!(start.ready.least() > 5_000, "{name}: {start:?}");
        assert!(delay(after) < most, "{name}: {}", delay(after));
        assert!(delay(after) > delay(bare));
        assert!(uneven(after, interval) <= uneven(bare, interval).max(uneven(before, interval)), "{name}");
    }
}

#[test]
fn a_wait_that_only_keeps_the_rate_leaves_the_delay() {
    let frames = recorded(TURN);
    for interval in [25_000, 33_333] {
        let (flip, _) = play(&frames, interval, Keeps::Flip);
        let (rate, _) = play(&frames, interval, Keeps::Rate);
        assert!(delay(&flip[FROM..]) - delay(&rate[FROM..]) < 3_000);
    }
}

#[test]
fn it_takes_no_more_than_three_seconds() {
    let (rows, _) = play(&recorded(TURN), 25_000, Keeps::Step);
    assert!(delay(&rows[FREE + 120..FREE + 145]) < 45_000);
    // And no tick is far from the one before: the world moves by even steps.
    let steps = rows[FREE..].windows(2).map(|two| two[1].tick - two[0].tick);
    assert!(steps.clone().max().unwrap() < 30_000 && steps.min().unwrap() > 20_000);
}

#[test]
fn a_late_frame_is_over_after_a_few() {
    let mut frames = recorded(WALK);
    frames[700].0 += 60_000;
    let (before, _) = play(&frames, 33_333, Keeps::Flip);
    let (after, _) = play(&frames, 33_333, Keeps::Step);
    let longest = |rows: &[Row]| rows[690..720].windows(2).map(|two| two[1].shown - two[0].shown).max().unwrap();
    // The price: the queue hid a part of it.
    assert!(longest(&before) < 60_000);
    assert!((80_000..95_000).contains(&longest(&after)), "{}", longest(&after));
    assert!(delay(&after[710..740]) < 55_000);
}

#[test]
fn a_driver_that_sleeps_in_the_way_rests() {
    for (text, interval) in [(TURN, 25_000), (WALK, 25_000), (WALK, 33_333)] {
        let frames = recorded(text);
        for pictures in [0, 7_500] {
            let (all, _) = play_with(&frames, interval, Keeps::Step, pictures, Driver::Off);
            // (The second: its sleep alone makes the frames miss the limit, as in some
            // logs of 26 Dec 2026: 25.7 ms with a limit of 25, and the card stood for 6.)
            for apart in [interval, interval * 106 / 100] {
                let (rows, _) = play_with(&frames, interval, Keeps::Step, pictures, Driver::Asked(apart));
                // Never in the cutscene, and always from two seconds behind it on.
                assert!(rows[..=FREE].iter().all(|row| !row.rests));
                assert!(rows[400..].iter().all(|row| row.rests), "{interval} {pictures} {apart}");
                let (rows, all) = (&rows[FROM..], &all[FROM..]);
                assert!(delay(rows).abs_diff(delay(all)) < 2_000, "{} {}", delay(rows), delay(all));
                assert!(uneven(rows, interval) <= uneven(all, interval) + 3);
            }
        }
    }
    // Were it not asked to, the lead could not go up again: this is what it is for.
    let frames = recorded(WALK);
    let (rows, start) = play_with(&frames, 25_000, Keeps::Step, 0, Driver::Sleeps(25_000));
    assert!(start.in_way && uneven(&rows[FROM..], 25_000) > 40);
}

#[test]
fn the_driver_is_back_where_the_card_misses_the_limit() {
    for card in [26_900, 32_000] {
        let frames = vec![(card + 6_000, card); 3_600];
        let (rows, start) = play_with(&frames, 25_000, Keeps::Step, 7_500, Driver::Asked(card + 1_100));
        assert!(!start.binds());
        // A try is over after some three seconds, and they grow rare.
        let rested = |rows: &[Row]| rows.iter().filter(|row| row.rests).count();
        assert!((1..=700).contains(&rested(&rows[FREE..])), "{}", rested(&rows[FREE..]));
        assert!(rested(&rows[2_400..]) <= 240, "{}", rested(&rows[2_400..]));
    }
    // And a stretch of 60 such frames leaves nothing behind.
    let mut frames = recorded(TURN);
    for frame in &mut frames[600..660] {
        *frame = (frame.0 + 6_000, 30_000);
    }
    let (rows, _) = play_with(&frames, 25_000, Keeps::Step, 7_500, Driver::Asked(26_500));
    assert!(rows[1_000..].iter().all(|row| row.rests));
    assert!(delay(&rows[1_000..]) < 45_000, "{}", delay(&rows[1_000..]));
}

#[test]
fn alone_the_driver_rests_while_flips_come_and_never_in_a_cutscene() {
    let mut start = held();
    let (number, due) = start.flip.unwrap();
    assert!(!start.driver_to_rest(due + 10_000, false), "it never was in the way");
    assert!(start.driver_to_rest(due + 10_000, true));
    // A frame that takes 300 ms does not change its mode; flips that end do.
    assert!(start.driver_to_rest(due + 300_000, true));
    assert!(!start.driver_to_rest(due + STALE_US, true));
    start.until(number + 1, due + 10_000, true, 0);
    assert!(!start.driver_to_rest(due + 10_000, true));
}

#[test]
fn a_frame_30_ms_late_at_40() {
    let mut frames = recorded(WALK);
    frames[800].0 += 30_000;
    let (before, _) = play(&frames, 25_000, Keeps::Flip);
    let (after, _) = play_with(&frames, 25_000, Keeps::Step, 7_500, Driver::Asked(25_000));
    let longest = |rows: &[Row]| rows[790..820].windows(2).map(|two| two[1].shown - two[0].shown).max().unwrap();
    // The price: the queue hid more of it.
    assert!(longest(&before) < 52_000, "{}", longest(&before));
    assert!(longest(&after) < 60_000, "{}", longest(&after));
    assert!(uneven(&after[820..940], 25_000) <= uneven(&before[820..940], 25_000) + 35);
    // One of 150 ms: nothing hides that, and nothing piles up behind it.
    frames[800].0 += 120_000;
    let (before, _) = play(&frames, 25_000, Keeps::Flip);
    let (after, _) = play_with(&frames, 25_000, Keeps::Step, 7_500, Driver::Asked(25_000));
    assert!(longest(&after) < longest(&before) + 10_000, "{} {}", longest(&after), longest(&before));
    assert!(after[790..940].iter().all(|row| row.rests), "its mode stays as it is");
    assert!(delay(&after[830..870]) < 52_000 && uneven(&after[820..940], 25_000) < 35);
}

#[test]
fn a_limit_the_frames_do_not_reach_costs_no_frame() {
    let frames = recorded(TURN);
    let (before, _) = play(&frames, 16_667, Keeps::Flip);
    let (after, start) = play(&frames, 16_667, Keeps::Step);
    assert!(!start.binds());
    let took = |rows: &[Row]| rows[1199].shown - rows[FREE].shown;
    assert!(took(&after) <= took(&before) + 2_000, "{} {}", took(&after), took(&before));
}

#[test]
fn a_heavier_card_and_a_slower_title_find_a_new_lead() {
    let mut frames = vec![(26_000, 18_000); 700];
    frames.extend([(26_000, 23_500); 300]);
    frames.extend([(33_000, 18_000); 300]);
    let (rows, start) = play(&frames, 25_000, Keeps::Step);
    for part in [600..700, 850..1000, 1150..1300] {
        assert!(delay(&rows[part.clone()]) < 45_000, "{part:?}: {}", delay(&rows[part.clone()]));
        assert!(uneven(&rows[part], 25_000) < 20);
    }
    assert!(start.binds());
}

/// One whose ticks are held, with a limit of 40.
fn held() -> Start {
    let (_, start) = play(&recorded(TURN), 25_000, Keeps::Step);
    assert!(start.lead > 30_000 && start.unheld == 0);
    start
}

#[test]
fn cutscenes_and_menus_are_the_titles_own_from_their_first_tick() {
    let mut start = held();
    let (number, due) = start.flip.unwrap();
    // One that would wait for 17 ms.
    let came = due + 25_000 - start.lead as u64 - 17_000;
    assert_eq!(start.until(number + 1, came, false, 0), came + 17_000);
    assert_eq!(start.until(number + 1, came, true, 0), came);
    start.ticked(number + 1, came, came);
    assert_eq!(start.until(number + 2, came + 8_600, true, 0), came + 8_600);
    assert_eq!((start.lead, start.left.len), (0, 0));
    // Behind it: from where the ticks are then, and nothing kept from before.
    assert_eq!(start.until(number + 2, came + 8_600, false, 0), came + 8_600);
    start.ticked(number + 2, came + 8_600, came + 8_600);
    let due = due + 50_000;
    start.flipped(Flip { number: number + 2, came: due - 9_000, due, now: due, done: Some(due - 8_000), ready: 20_000, pictures: 0 }, 25_000);
    let lead = (due - came - 8_600) as i64;
    assert!((lead - DRAIN_US..=lead).contains(&start.lead), "{} of {lead}", start.lead);
}

#[test]
fn no_wait_is_longer_than_a_frame_and_none_goes_by_old_flips() {
    let mut start = held();
    let (number, due) = start.flip.unwrap();
    assert_eq!(start.until(number + 5, due - 80_000, false, 0), due - 80_000 + 25_000);
    let far = due + 10_000;
    assert_eq!(start.until(number + 6, far, false, 0), far);
    assert_eq!(start.until(number, far, false, 0), far);
    // The driver slept past the tick's time: it starts at once, and that is counted.
    let late = due + 25_000 - start.lead as u64 + 1_000;
    assert_eq!(start.until(number + 1, late, false, 9_000), late);
    assert_eq!(start.window.overslept, 1);
    assert_eq!(start.until(number + 1, late, false, 500), late);
    assert_eq!(start.window.overslept, 1);
}

#[test]
fn another_limit_begins_from_nothing_and_none_at_all_ends_it() {
    let mut start = held();
    let (number, due) = start.flip.unwrap();
    let flip = Flip { number: number + 1, came: due + 1, due: due + 16_667, now: due + 16_667, done: Some(due), ready: 0, pictures: 0 };
    start.flipped(flip, 16_667);
    assert_eq!((start.lead, start.interval, start.left.len), (0, 16_667, 0));
    start.flipped(Flip { number: number + 2, ..flip }, 200_000);
    assert_eq!(start.flip, None);
    assert_eq!(start.until(number + 3, due, false, 0), due);
}

#[test]
fn the_words_of_the_switch() {
    for (word, mode) in [("1", ON), ("on", ON), ("0", OFF), ("off", OFF), ("alone", ALONE), ("\"Alone\"", ALONE)] {
        assert_eq!(parse(word), Some(mode), "{word}");
    }
    assert_eq!(parse("40"), None);
    assert_eq!(parse("tick"), None);
}

#[test]
fn the_logs_line() {
    let mut start = held();
    let window = std::mem::take(&mut start.window);
    let said = start.text(&window).unwrap();
    assert!(said.contains("ticks held") && said.ends_with("at work"), "{said}");
    start.own = true;
    assert!(start.text(&window).unwrap().contains("a cutscene"));
    assert_eq!(start.text(&Window::new()), None);
}
