use super::*;

const EVERY: f64 = 600.0;
const PLAY: Sight = Sight {
    mission: false,
    plain: true,
    rides: false,
    slot_taken: true,
};

/// Looks twice a second from `from` to `to`; the first thing to do, and when.
fn play(w: &mut Watch, from: f64, to: f64, s: Sight) -> Option<(f64, Act)> {
    let mut t = from;
    while t < to {
        match w.step(t, s, true, false, EVERY) {
            Act::Wait => t += LOOK_EVERY,
            act => return Some((t, act)),
        }
    }
    None
}

/// The copy of the slot is made.
fn ready() -> Watch {
    Watch {
        copy: CopyState::There,
        ..Watch::NEW
    }
}

#[test]
fn asks_once_the_last_save_is_old_enough_and_then_waits_for_the_next() {
    let mut w = Watch::NEW;
    assert_eq!(play(&mut w, 0.0, 2000.0, PLAY), Some((60.0, Act::Copy)));
    assert_eq!(play(&mut w, 60.5, 700.0, PLAY), None, "the copy is not there yet");
    w.copy = CopyState::There;
    let ask = |age| Act::Ask { age, pressed: false };
    assert_eq!(play(&mut w, 700.0, 800.0, PLAY), Some((700.0, ask(700.0))));
    assert!(w.saved(702.0, true));
    assert_eq!(play(&mut w, 702.0, 3000.0, PLAY), Some((702.0, Act::Copy)), "this one is kept too");
    w.copied(true);
    assert_eq!(play(&mut w, 702.0, 3000.0, PLAY), Some((1302.0, ask(600.0))));
}

#[test]
fn a_save_of_the_titles_own_counts_too() {
    let mut w = ready();
    assert_eq!(play(&mut w, 0.0, 500.0, PLAY), None);
    assert!(!w.saved(500.0, true), "not the one asked for");
    // It is in the slot now: that is the one to keep.
    assert_eq!(play(&mut w, 500.0, 510.0, PLAY), Some((500.0, Act::Copy)));
    w.copy = CopyState::There;
    assert_eq!(play(&mut w, 500.5, 510.0, PLAY), None);
    assert!(!w.saved(510.0, false));
    assert_eq!(play(&mut w, 510.0, 1110.0, PLAY), None);
    assert!(play(&mut w, 1110.0, 1112.0, PLAY).is_some());
}

#[test]
fn no_autosave_is_written_over_without_a_copy() {
    let mut w = ready();
    assert!(matches!(play(&mut w, 0.0, 700.0, PLAY), Some((_, Act::Ask { .. }))));
    assert!(w.saved(601.0, true));
    assert_eq!(play(&mut w, 601.0, 700.0, PLAY), Some((601.0, Act::Copy)));
    // The title writes its own, as after a mission, while the copy is made.
    assert!(!w.saved(601.5, true));
    w.copied(true);
    assert_eq!(play(&mut w, 602.0, 700.0, PLAY), Some((602.0, Act::Copy)));
    w.copied(true);
    // A manual save leaves the slot as it is.
    assert!(!w.saved(700.0, false));
    assert_eq!(play(&mut w, 700.0, 1299.0, PLAY), None);
    // And its own again, long after our first.
    assert!(!w.saved(1299.0, true));
    assert_eq!(play(&mut w, 1299.0, 5000.0, PLAY), Some((1299.0, Act::Copy)));
    // None to be had: nothing more is asked for.
    w.copied(false);
    assert_eq!(play(&mut w, 1299.5, 5000.0, PLAY), None);
}

#[test]
fn asks_for_nothing_where_the_title_or_the_moment_forbid_it() {
    for s in [
        Sight { plain: false, ..PLAY },
        Sight { slot_taken: false, ..PLAY },
    ] {
        assert_eq!(play(&mut ready(), 0.0, 5000.0, s), None, "{s:?}");
    }
    let mut no_copy = Watch {
        copy: CopyState::Failed,
        ..Watch::NEW
    };
    assert_eq!(play(&mut no_copy, 0.0, 5000.0, PLAY), None);
    let mut off = ready();
    for t in 0..5000 {
        assert_eq!(off.step(f64::from(t), PLAY, false, false, EVERY), Act::Wait);
    }
}

#[test]
fn a_mission_is_told_once_and_nothing_is_asked_until_a_minute_after_it() {
    let mission = Sight { mission: true, ..PLAY };
    let mut w = ready();
    assert_eq!(play(&mut w, 0.0, 590.0, PLAY), None);
    assert_eq!(play(&mut w, 590.0, 600.0, mission), Some((590.0, Act::MissionBegins(590.0))));
    assert_eq!(play(&mut w, 590.5, 2000.0, mission), None);
    let (at, act) = play(&mut w, 2000.0, 3000.0, PLAY).unwrap();
    assert_eq!(at, 2060.0);
    assert!(matches!(act, Act::Ask { pressed: false, .. }));
}

#[test]
fn leaving_a_vehicle_after_a_ride_brings_it_forward() {
    let rides = Sight { rides: true, ..PLAY };
    let mut w = ready();
    assert_eq!(play(&mut w, 0.0, 300.0, rides), None);
    assert_eq!(play(&mut w, 300.0, 400.0, PLAY).unwrap().0, 300.0);
    // Soon after a save, or after a hop of a few seconds: the usual time.
    w.saved(301.0, true);
    w.copy = CopyState::There;
    assert_eq!(play(&mut w, 301.0, 400.0, rides), None);
    assert_eq!(play(&mut w, 400.0, 890.0, PLAY), None);
    assert_eq!(play(&mut w, 890.0, 895.0, rides), None);
    assert_eq!(play(&mut w, 895.0, 2000.0, PLAY).unwrap().0, 901.0);
}

#[test]
fn a_script_that_is_loaded_brings_it_forward_for_a_second() {
    let mut w = ready();
    assert_eq!(play(&mut w, 0.0, 200.0, PLAY), None);
    w.starts = Some(200.0);
    assert_eq!(play(&mut w, 200.0, 250.0, PLAY), None, "the last save is too young");
    w.starts = Some(250.0);
    assert_eq!(play(&mut w, 250.0, 260.0, PLAY).unwrap().0, 250.0);
    let mut w = ready();
    assert_eq!(play(&mut w, 0.0, 300.0, PLAY), None);
    w.starts = Some(300.0);
    assert_eq!(play(&mut w, 301.5, 400.0, PLAY), None, "too late");
}

#[test]
fn a_no_and_a_lost_request_are_followed_by_a_rest() {
    let mut w = ready();
    assert!(play(&mut w, 0.0, 601.0, PLAY).is_some());
    w.refused(600.0);
    assert_eq!(play(&mut w, 600.5, 2000.0, PLAY).unwrap().0, 660.0);
    assert_eq!(play(&mut w, 660.5, 2000.0, PLAY), Some((720.0, Act::Lost)));
    assert_eq!(play(&mut w, 720.5, 2000.0, PLAY).unwrap().0, 780.0);
}

#[test]
fn a_time_without_looks_starts_the_waits_anew() {
    let mut w = ready();
    assert_eq!(play(&mut w, 0.0, 500.0, PLAY), None);
    assert_eq!(play(&mut w, 900.0, 2000.0, PLAY).unwrap().0, 960.0);
}

#[test]
fn the_menus_row_asks_once_the_menu_is_closed_or_says_why_not() {
    let menu = Sight { plain: false, ..PLAY };
    let mut w = ready();
    for t in 0..100 {
        w.step(f64::from(t), PLAY, false, false, EVERY);
    }
    assert_eq!(w.step(100.0, menu, false, true, EVERY), Act::Wait);
    assert_eq!(w.step(100.5, PLAY, false, false, EVERY), Act::Wait);
    let asks = Act::Ask {
        age: 101.0,
        pressed: true,
    };
    assert_eq!(w.step(101.0, PLAY, false, false, EVERY), asks);
    w.saved(101.0, true);
    w.step(102.0, PLAY, false, false, EVERY);
    let mut says = |s: Sight| w.step(103.0, s, false, true, EVERY);
    assert_eq!(says(PLAY), Act::Refused(Why::Young));
    assert_eq!(says(Sight { slot_taken: false, ..PLAY }), Act::Refused(Why::NotYet));
    assert_eq!(says(Sight { mission: true, ..PLAY }), Act::Refused(Why::Mission));
    assert_eq!(w.step(103.5, PLAY, false, false, EVERY), Act::Wait, "said once");
    // A menu that stays open.
    w.step(104.0, menu, false, true, EVERY);
    let mut t = 104.5;
    while w.step(t, menu, false, false, EVERY) == Act::Wait {
        t += LOOK_EVERY;
    }
    assert_eq!(t, 164.0);
}

#[test]
fn every_answer_of_the_row_has_its_words() {
    let whys = [
        Why::Mission,
        Why::Young,
        Why::NotYet,
        Why::NoCopy,
        Why::Busy,
        Why::Title,
    ];
    for key in whys.map(Why::text).into_iter().chain(["autosave.asked"]) {
        assert!(xiaohu_core::i18n::lookup(key).is_some(), "{key}");
    }
}

#[test]
fn the_time_between_is_five_minutes_to_two_hours() {
    assert_eq!(minutes_of(None), 10.0);
    assert_eq!(minutes_of(Some(" 15 ")), 15.0);
    for odd in ["0", "1", "500", "soon", "NaN", "-5"] {
        assert_eq!(minutes_of(Some(odd)), 10.0, "{odd}");
    }
}

#[test]
fn the_copy_lies_as_the_saves_do_and_old_ones_go() {
    let title = std::env::temp_dir().join(format!("xiaohu-fresh-autosave-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&title);
    let root = title.join("saves").join("0009000000000001").join("config");
    std::fs::create_dir_all(&root).unwrap();
    let backups = title.join("save-backups");
    // No autosave yet: nothing to keep, and nothing left behind.
    assert_eq!(keep_copy(&root, "2026-12-26_10-00-00").unwrap(), None);
    assert!(!backups.join(COPY_WORK).exists());

    let slot = xgamesave::write_for_test(&root, SLOT, b"the save");
    for own in ["before-autosave-mine", "saves-20261226-100000"] {
        std::fs::create_dir_all(backups.join(own)).unwrap();
    }
    // What a run that was cut off left.
    std::fs::create_dir_all(backups.join(COPY_WORK).join("saves")).unwrap();
    for minute in 0..COPIES_KEPT + 2 {
        let stamp = format!("2026-12-26_10-{minute:02}-00");
        assert_eq!(keep_copy(&root, &stamp).unwrap(), Some(format!("{COPY_PREFIX}{stamp}")));
    }
    // Two in one second: the first is not written over.
    let twice = keep_copy(&root, "2026-12-26_10-02-00").unwrap_err();
    assert_eq!(twice.kind(), std::io::ErrorKind::AlreadyExists);
    let mut names: Vec<_> = std::fs::read_dir(&backups)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names.len(), COPIES_KEPT + 2, "{names:?}");
    let copy_of = |minute: usize| format!("{COPY_PREFIX}2026-12-26_10-{minute:02}-00");
    assert!(!names.contains(&copy_of(1)) && names.contains(&copy_of(2)), "{names:?}");
    let copy = backups
        .join(copy_of(6))
        .join(root.strip_prefix(&title).unwrap())
        .join(slot.file_name().unwrap());
    assert!(xgamesave::holds_a_save(&copy).unwrap());
    assert!(xgamesave::holds_a_save(&slot).unwrap(), "the slot itself is untouched");
    std::fs::remove_dir_all(&title).unwrap();
}
