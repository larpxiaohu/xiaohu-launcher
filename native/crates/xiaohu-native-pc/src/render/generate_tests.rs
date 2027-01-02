use super::*;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// Frames of `each` pictures that the card is through with every `every` ms, seen by one who asks at each time it is told and every tenth of a ms else.
fn shown(each: u32, made: &[Duration]) -> Vec<(u64, One, f64)> {
    shown_by(Pace::default(), each, made)
}

fn shown_by(pace: Pace<u64>, each: u32, made: &[Duration]) -> Vec<(u64, One, f64)> {
    // (The engine hands a frame over two before the card has made it.)
    shown_ahead(pace, each, made, 2)
}

/// The same where the engine is so many frames ahead of the card.
fn shown_ahead(mut pace: Pace<u64>, each: u32, made: &[Duration], frames: usize) -> Vec<(u64, One, f64)> {
    let start = Instant::now();
    let (mut all, mut planned) = (Vec::new(), 0);
    for tick in 0..20_000u32 {
        let now = start + Duration::from_micros(100) * tick;
        while planned < made.len() && (planned < frames || start + made[planned - frames] <= now) {
            pace.plan(planned as u64, each, planned as u64 + 1);
            planned += 1;
        }
        let done = made.iter().filter(|&&at| start + at <= now).count() as u64;
        loop {
            let ahead = pace.ahead();
            let Next::Show(of, one) = pace.next(done, now) else { break };
            // (Later ones of the same frame, if some were late.)
            assert!(ahead.is_some_and(|(frame, first)| frame == of && (first == one || first != One::Real)), "{ahead:?}: {of} {one:?}");
            all.push((of, one, (now - start).as_secs_f64() * 1000.0));
        }
    }
    assert!(matches!(pace.next(u64::MAX, start + ms(5000)), Next::Nothing));
    all
}

#[test]
fn a_frame_s_pictures_come_at_even_steps_and_its_own_last() {
    for each in 0..=3 {
        let all = shown(each, &(1..=30).map(|n| ms(24 * n)).collect::<Vec<_>>());
        let want: Vec<_> = (0..30).flat_map(|n| (0..each).map(move |k| (n, One::Generated(k as usize))).chain([(n, One::Real)])).collect();
        let late: Vec<_> = all.iter().skip(8).map(|&(of, one, _)| (of, one)).collect();
        assert_eq!(late, want[want.len() - late.len()..], "{each}");
        let step = 24.0 / f64::from(each + 1);
        // (The first frames are before anybody knows how long one takes.)
        let far = all.windows(2).skip(8).map(|w| (w[1].2 - w[0].2 - step).abs()).fold(0.0, f64::max);
        assert!(far < 0.5, "{each}: {far}");
    }
}

#[test]
fn frames_that_come_unevenly_are_shown_more_evenly_and_never_out_of_turn() {
    // Three milliseconds early and late in turn.
    let made: Vec<_> = (1..=40u64).map(|n| ms(26 * n + if n % 2 == 0 { 3 } else { 0 })).collect();
    let all = shown(2, &made);
    assert!(all.is_sorted_by_key(|a| (a.0, a.1 == One::Real)));
    assert_eq!(all.iter().filter(|a| a.1 == One::Real).count(), 40, "each of the engine's own");
    let gaps: Vec<_> = all.windows(2).skip(12).map(|w| w[1].2 - w[0].2).collect();
    assert!(gaps.iter().all(|&gap| gap > 26.0 / 6.0), "{gaps:?}");
}

#[test]
fn what_may_wait_longer_is_shown_more_evenly_and_later() {
    // 60 frames a second, five milliseconds early and late in turn, one generated picture to each: more than half a step takes up. (With that one frame is left
    // out at the beginning, before anybody knows how long one takes.)
    let made: Vec<_> = (1..=60u64).map(|n| Duration::from_micros(16_667 * n + if n % 2 == 0 { 5_000 } else { 0 })).collect();
    let [half, whole] = [0.5, 1.0].map(|waits| {
        let all = shown_by(Pace { waits, ..Pace::default() }, 1, &made);
        let real = all.iter().filter(|a| a.1 == One::Real).count();
        assert!(if waits > 0.5 { real == 60 } else { real >= 58 }, "{waits}: {real}");
        let gaps: Vec<_> = all.windows(2).skip(30).map(|w| w[1].2 - w[0].2).collect();
        let uneven = gaps.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f64::max);
        let late: f64 = all.iter().skip(30).filter(|a| a.1 == One::Real).map(|a| a.2 - made[a.0 as usize].as_secs_f64() * 1000.0).sum();
        (uneven, late)
    });
    assert!(whole.0 < half.0 && whole.1 >= half.1, "{half:?} {whole:?}");
}

#[test]
fn an_early_frame_s_pictures_are_spread_and_its_own_is_as_late_as_ever() {
    // 30 ms a frame, and every eighth comes 20 ms late, so that the one behind it follows it after 10 ms. The engine is one frame ahead, as it is where the
    // processor is the limit. (Two ahead, a fourth frame waits as that one comes, and the oldest is left out whole: then none is early any more.)
    let made: Vec<_> = (1..=60u64).map(|n| ms(30 * n + if n % 8 == 0 { 20 } else { 0 })).collect();
    for each in [1, 2, 3] {
        let [as_it_was, spread] = [false, true].map(|spreads| {
            let all = shown_ahead(Pace { waits: 0.5, spreads, ..Pace::default() }, each, &made, 1);
            let gaps: Vec<_> = all.windows(2).skip(20).map(|w| w[1].2 - w[0].2).collect();
            let real: Vec<_> = all.iter().filter(|a| a.1 == One::Real).map(|a| (a.0, a.2)).collect();
            (gaps.iter().copied().fold(f64::MAX, f64::min), real, all.len())
        });
        let step = 30.0 / f64::from(each + 1);
        // (A frame that long also makes the steps behind it a little longer.)
        // (With 4x the frame behind has waited for a step by then, and the engine's own goes at once: there it is better and not good.)
        assert!(each > 2 || spread.0 > step * 0.45, "{each}: {} of {step}", spread.0);
        assert!(as_it_was.0 < spread.0, "{each}: {} {}", as_it_was.0, spread.0);
        assert_eq!((as_it_was.1.len(), as_it_was.2), (spread.1.len(), spread.2), "{each}: nothing more is left out");
        // The engine's own comes no later, but for what the one who asks has missed.
        let later = as_it_was.1.iter().zip(&spread.1).map(|(a, b)| b.1 - a.1).fold(f64::MIN, f64::max);
        assert!(later <= 0.2, "{each}: {later}");
        let [without, with] = [false, true].map(|spreads| shown_by(Pace { waits: 0.5, spreads, ..Pace::default() }, each, &made).len());
        assert_eq!(without, with, "{each}: nor where a frame is left out whole");
    }
}

#[test]
fn whoever_shows_them_late_is_counted() {
    let start = Instant::now();
    let mut pace = Pace::default();
    for n in 1..=10 {
        pace.plan(n, 0, n);
        assert_eq!(pace.next(n, start + ms(24 * n)), Next::Show(n, One::Real));
    }
    assert!(pace.behind_time().is_some_and(|line| line.contains("of 10 pictures 0 were")));
    let now = start + ms(264);
    pace.plan(11, 1, 11);
    assert_eq!(pace.next(11, now), Next::Show(11, One::Generated(0)));
    assert!(matches!(pace.next(11, now), Next::At(_)));
    // Twelve milliseconds were its step, and it is handed over after 17.
    assert_eq!(pace.next(11, now + ms(17)), Next::Show(11, One::Real));
    let line = pace.behind_time().unwrap();
    assert!(line.contains("of 2 pictures 1 were") && line.contains("the longest by 5.0 ms"), "{line}");
    assert_eq!(pace.behind_time(), None);
}

#[test]
fn late_pictures_are_left_out_but_never_the_engine_s_own() {
    let start = Instant::now();
    let mut pace = Pace::default();
    // The card takes 24 ms a frame.
    for n in 1..=10 {
        pace.plan(n, 0, n);
        assert_eq!(pace.next(n, start + ms(24 * n)), Next::Show(n, One::Real));
    }
    let now = start + ms(264);
    pace.plan(11, 3, 11);
    assert_eq!(pace.next(10, now), Next::Card);
    assert_eq!(pace.ahead(), Some((11, One::Generated(0))));
    assert_eq!(pace.next(11, now), Next::Show(11, One::Generated(0)));
    assert_eq!(pace.ahead(), Some((11, One::Generated(1))));
    assert_eq!(pace.next(11, now + ms(5)), Next::At(now + ms(6)));
    assert_eq!(pace.next(11, now + ms(13)), Next::Show(11, One::Generated(2)));
    // The next one is there and waits: no more of this one's.
    pace.plan(12, 3, 12);
    assert_eq!(pace.next(12, now + ms(14)), Next::At(now + ms(18)));
    assert_eq!(pace.next(12, now + ms(22)), Next::Show(11, One::Real));
}

#[test]
fn too_many_frames_that_wait_leave_the_oldest_out_and_the_last_is_shown_when_it_is_over() {
    let mut pace = Pace::default();
    (1..=5).for_each(|n| pace.plan(n, 1, n));
    assert_eq!((pace.waiting().copied().collect::<Vec<_>>(), pace.makes()), (vec![3, 4, 5], true));
    assert_eq!((pace.over(), pace.over()), (Some(5), None));
    assert!(matches!(pace.next(9, Instant::now()), Next::Nothing));
}

#[test]
fn what_is_asked_for_is_what_the_card_offers_at_the_most() {
    let none = |why: &str| Err::<u32, _>(why.to_owned());
    assert_eq!(allowed(3, Generator::Dlss, 1, &[Ok(1), Ok(1), Ok(1), Ok(5)]), Ok(1));
    assert_eq!(allowed(2, Generator::Dlss, 0, &[Ok(3), none("no library"), Ok(1), Ok(5)]), Ok(2));
    assert_eq!(allowed(3, Generator::Fsr, 2, &[Ok(3), Ok(1), Ok(3), Ok(5)]), Ok(1));
    assert_eq!(allowed(3, Generator::Xess, 5, &[Ok(3), Ok(1), Ok(1), Ok(5)]), Ok(1));
    let neither = [none("an old card"), none("no library"), none("no files"), Ok(5)];
    // Ours is there on every card, but nobody who names none gets it.
    assert_eq!((allowed(3, Generator::Mvfg, 3, &neither), allowed(9, Generator::Mvfg, 3, &neither)), (Ok(3), Ok(5)));
    assert_eq!(allowed(1, Generator::Xess, 5, &neither), none("XeSS: no files"));
    assert_eq!(allowed(0, Generator::Dlss, 1, &neither), Ok(0));
    assert_eq!(allowed(1, Generator::Dlss, 1, &neither), none("DLSS: an old card"));
    assert_eq!(allowed(1, Generator::Fsr, 2, &neither), none("FSR: no library"));
    assert_eq!(allowed(1, Generator::Dlss, 0, &neither), none("DLSS: an old card; FSR: no library"));
    let nobody = [none("an old card"), none("no library"), none("no files"), none("no memory")];
    assert_eq!(allowed(1, Generator::Mvfg, 0, &nobody), none("MVFG: no memory"));
}

#[test]
fn whoever_can_does_it_unless_one_is_named() {
    use Generator::{Dlss, Fsr, Mvfg, Xess};
    let can = |dlss, fsr| Can { dlss, fsr, xess: Some(1), mvfg: true, amds: false };
    let four = [(Some(1), Some(1)), (Some(1), None), (None, Some(1)), (None, None)];
    // As it was: by name alone, and if nobody is named DLSS before AMD's.
    let who = |number| four.map(|(dlss, fsr)| chosen(2, number, can(dlss, fsr), false));
    assert_eq!(who(0), [Dlss, Dlss, Fsr, Dlss]);
    assert_eq!((who(1), who(2), who(3), who(5)), ([Dlss; 4], [Fsr; 4], [Mvfg; 4], [Xess; 4]));
    // 2x, then 3x: DLSS where it makes any, also fewer; who has none of it has ours at 3x, and at 2x without AMD's library.
    let who = |count, number| four.map(|(dlss, fsr)| chosen(count, number, can(dlss, fsr), true));
    assert_eq!((who(1, 0), who(2, 0)), ([Dlss, Dlss, Fsr, Mvfg], [Dlss, Dlss, Mvfg, Mvfg]));
    // Whoever is named does it as far as he can; where he makes none it is as if nobody were.
    assert_eq!((who(1, 1), who(2, 1)), ([Dlss, Dlss, Fsr, Mvfg], [Dlss, Dlss, Mvfg, Mvfg]));
    assert_eq!((who(1, 2), who(2, 2)), ([Fsr, Dlss, Fsr, Mvfg], [Fsr, Dlss, Fsr, Mvfg]));
    assert_eq!((who(3, 3), who(1, 5)), ([Mvfg; 4], [Xess; 4]));
    // A Radeon keeps to AMD's as an RTX 40 to DLSS, and has ours without its library.
    let radeon = |fsr| [1, 2, 3].map(|count| chosen(count, 0, Can { amds: true, ..can(None, fsr) }, true));
    assert_eq!((radeon(Some(1)), radeon(None)), ([Fsr; 3], [Mvfg; 3]));
    // Ours was given up: whoever else can goes on, by name or not.
    let over = |number| four.map(|(dlss, fsr)| chosen(2, number, Can { mvfg: false, ..can(dlss, fsr) }, true));
    assert_eq!((over(0), over(3)), ([Dlss, Dlss, Fsr, Mvfg], [Dlss, Dlss, Fsr, Mvfg]));
}

/// XeSS is strictly opt-in on NVIDIA and AMD cards even when its files are present and every other generator is absent.
#[test]
fn xess_is_never_chosen_by_itself_on_nvidia_or_amd() {
    use Generator::Xess;
    for amds in [false, true] {
        for dlss in [None, Some(1), Some(3)] {
            for fsr in [None, Some(1)] {
                for mvfg in [false, true] {
                    for by_count in [false, true] {
                        for count in 1..=5 {
                            let can = Can { dlss, fsr, xess: Some(3), mvfg, amds };
                            assert_ne!(chosen(count, 0, can, by_count), Xess, "{amds} {dlss:?} {fsr:?} {mvfg} {by_count} {count}");
                        }
                    }
                }
            }
        }
    }
}

/// Before any library has said anything, whoever is named is waited for, and if nobody is, DLSS: Streamline is loaded by that, or not. (Of the answers
/// themselves nothing counts then. In the process of the tests some may have been given.)
#[test]
fn before_anybody_is_asked_the_one_that_is_named_may_be_there() {
    if OFFERED.iter().any(|o| o.get().is_some()) || GAVE_UP[0].get().is_some() || super::super::streamline::has_reflex() {
        return;
    }
    let can = Can::of(&std::array::from_fn(|_| Err("nobody was asked".into())));
    assert_eq!([0, 1, 2, 5].map(|number| chosen(1, number, can, true)), [Generator::Dlss, Generator::Dlss, Generator::Fsr, Generator::Xess]);
}

#[test]
fn the_menu_says_why_another_makes_them() {
    let none = |why: &str| Err::<u32, _>(why.to_owned());
    let why = |count, number, answers: [Result<u32, String>; 4], amds| {
        let [dlss, fsr, xess, mvfg] = answers.each_ref().map(|a| a.as_ref().ok().copied());
        let can = Can { dlss, fsr, xess, mvfg: mvfg.is_some(), amds };
        let who = chosen(count, number, can, true);
        (who, because(count, number, who, can, &answers))
    };
    let old = || [none("it needs an RTX 40 or 50"), none("no library"), none("no files"), Ok(MOST)];
    let newer = || [Ok(1), none("no library"), none("no files"), Ok(MOST)];
    let radeon = |fsr| [none("no such card"), fsr, none("no files"), Ok(MOST)];
    for number in [0, 1] {
        assert_eq!(why(2, number, old(), false), (Generator::Mvfg, Some("DLSS: it needs an RTX 40 or 50".into())));
    }
    assert_eq!(why(1, 0, radeon(none("no library")), true), (Generator::Mvfg, Some("FSR: no library".into())));
    assert_eq!(why(1, 2, newer(), false), (Generator::Dlss, Some("FSR: no library".into())));
    let over = [Ok(1), none("no library"), none("no files"), none("no memory")];
    assert_eq!(why(2, 3, over, false), (Generator::Dlss, Some("MVFG: no memory".into())));
    assert_eq!(why(1, 0, [none("DLSS is not to be had here"), Ok(1), none("no files"), Ok(MOST)], false), (Generator::Fsr, Some("DLSS is not to be had here".into())));
    // Whoever was meant does it: there is nothing to say.
    for (count, number, answers, amds) in [(1, 0, newer(), false), (2, 0, newer(), false), (2, 1, newer(), false), (2, 0, radeon(Ok(1)), true), (2, 3, newer(), false), (0, 0, old(), false)] {
        assert_eq!(why(count, number, answers, amds).1, None, "{count} {number}");
    }
}

#[test]
fn streamline_goes_for_another_that_was_chosen_and_can() {
    let none = || Err::<u32, String>("no library".into());
    let answers = [Ok(1), none(), Ok(1), Ok(MOST)];
    let can = Can { dlss: Some(1), fsr: None, xess: Some(1), mvfg: true, amds: false };
    let who = |count, number| another(count, number, can, &answers, true);
    assert_eq!([0, 1, 2, 3, 5].map(|number| who(1, number)), [None, None, None, Some(Generator::Mvfg), Some(Generator::Xess)]);
    assert_eq!(who(0, 3), None, "no pictures are asked for");
    // Also where more are asked for than DLSS makes.
    assert_eq!([0, 1].map(|number| who(2, number)), [None, None]);
}

#[test]
fn the_menu_says_what_is_made_or_why_not() {
    let said = |asked, who, wanted, refused| told(&(asked, who, wanted), refused);
    assert_eq!(said(0, Generator::Fsr, Ok(0), false), "Frame generation is off");
    assert_eq!(said(1, Generator::Fsr, Ok(1), false), "Frame generation: 2x by FSR");
    assert_eq!(said(3, Generator::Xess, Ok(1), false), "Frame generation: 2x by XeSS, the most it makes here");
    assert!(said(2, Generator::Fsr, Ok(1), false).ends_with("With MVFG as the frame generator this card makes 3x"));
    assert_eq!(
        said(3, Generator::Dlss, Ok(1), false),
        "Frame generation: 2x by DLSS, the most it makes here. With MVFG as the frame generator this card makes 4x"
    );
    assert_eq!(said(1, Generator::Dlss, Ok(1), false), "Frame generation: 2x by DLSS");
    assert_eq!(said(1, Generator::Dlss, Ok(0), false), "Frame generation rests while a cutscene plays");
    assert!(said(1, Generator::Fsr, Ok(1), true).starts_with("No frame generation: FSR refuses"));
    assert_eq!(said(1, Generator::Fsr, Err("FSR: no library".into()), true), "No frame generation: FSR: no library");
    // Who would have it by Streamline hears why that is not there, too.
    let none = said(1, Generator::Dlss, Err("DLSS: this card has none".into()), false);
    assert_eq!(with_aside(none.clone(), None), "No frame generation: DLSS: this card has none");
    assert_eq!(
        with_aside(none, Some("its last start ended early".into())),
        "No frame generation: DLSS: this card has none. Streamline is not used in this start: its last start ended early"
    );
    // The row's tag is there with each "No frame generation", and with nothing else.
    for (asked, wanted, refused) in
        [(0, Ok(0), false), (0, Err("no library".into()), false), (1, Ok(1), false), (1, Ok(0), true), (1, Ok(1), true), (1, Err("no library".into()), false)]
    {
        let stands: (u32, Generator, Result<u32, String>) = (asked, Generator::Fsr, wanted);
        assert_eq!(missing(&stands, refused), told(&stands, refused).starts_with("No frame generation"), "{stands:?} {refused}");
    }
}

const SAID: Said =
    Said { render: [64, 32], vectors_size: [64, 32], vectors_scale: [1.0; 2], jitter: [0.0; 2], reset: false, planes: [900.0, 0.2], fov: 1.0, inverted: true, vectors_jittered: false };

#[test]
fn inputs_reach_the_present_after_their_list_and_keep_a_reset() {
    let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
    let one = || texture(&gpu.device, &plain([64, 32], DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE)).unwrap();
    let copies = Arc::new(Copies { depth: one(), vectors: one(), of: [(64, 32, 34); 2] });
    let inputs = |x: f32, reset| Inputs { copies: copies.clone(), said: Said { reset, jitter: [x, 0.0], ..SAID }, view: None, consumed: Default::default() };
    let mut way = Way { pending: Vec::new(), ran: None };
    let x = |i: &Option<Inputs>| i.as_ref().map(|i| (i.said.jitter[0], i.said.reset));
    way.recorded(10, inputs(1.0, true));
    way.recorded(11, inputs(2.0, false));
    way.ran(9);
    assert_eq!(x(&way.ran), None, "another list");
    way.ran(10);
    assert_eq!(x(&way.ran), Some((1.0, true)));
    way.ran(11);
    assert_eq!(x(&way.ran.take()), Some((2.0, true)), "nobody showed the first");
    way.ran(11);
    assert_eq!(x(&way.ran), None);
    (0..50).for_each(|n| way.recorded(n, inputs(0.0, false)));
    assert_eq!(way.pending.len(), 8);
}

fn camera_at(at: [f32; 3], yaw: f32) -> Camera {
    let (s, c) = yaw.sin_cos();
    Camera { matrix: [[c, 0.0, -s, 0.0], [0.0, 1.0, 0.0, 0.0], [s, 0.0, c, 0.0], [at[0], at[1], at[2], 1.0]], near: 0.2, far: 900.0, degrees: 60.0, aspect: 1.5 }
}

/// For whoever turns a picture.
pub(in super::super) const SAID_SMALL: Said = Said { render: [640, 360], vectors_size: [640, 360], ..SAID };

/// For whoever tries the window with it.
pub(in super::super) const SAID_LARGE: Said = Said { render: [1280, 720], vectors_size: [1280, 720], ..SAID };

pub(in super::super) fn view_with(at: [f32; 3], near: f32, far: f32, degrees: f32, aspect: f32) -> View {
    View::of(&Camera { near, far, degrees, aspect, ..camera_at(at, 0.0) }, [far, near], degrees.to_radians(), true).unwrap()
}

pub(in super::super) fn view_at(x: f32) -> View {
    View::of(&camera_at([x, 0.0, 0.0], 0.0), [900.0, 0.2], 60f32.to_radians(), true).unwrap()
}

#[test]
fn a_point_is_where_the_other_camera_sees_it() {
    let fov = 60f32.to_radians();
    let view = |at, yaw| View::of(&camera_at(at, yaw), [900.0, 0.2], fov, true).unwrap();
    let (a, b) = (view([10.0, 2.0, 5.0], 0.1), view([10.5, 2.0, 4.0], 0.15));
    let through = |p: [f64; 4], m: &M4| -> [f64; 4] { std::array::from_fn(|j| (0..4).map(|i| p[i] * m[i][j]).sum()) };
    let flat = |p: [f64; 4]| [p[0] / p[3], p[1] / p[3], p[2] / p[3]];
    let sees = |v: &View, p| flat(through(through(p, &v.from_world), &v.to_clip));
    let point = [12.0, 3.0, -20.0, 1.0];
    let (from, want) = (sees(&a, point), sees(&b, point));
    assert!(from[2] > 0.0 && from[2] < 1.0);
    let got = flat(through([from[0], from[1], from[2], 1.0], &a.to(&b)));
    assert!(got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-5), "{got:?} {want:?}");
    // Not the upscaler's camera, or none at all.
    assert!(View::of(&camera_at([0.0; 3], 0.0), [900.0, 0.1], fov, true).is_none());
    assert!(View::of(&camera_at([0.0; 3], 0.0), [900.0, 0.2], fov * 1.1, true).is_none());
    assert!(View::of(&camera_at([f32::NAN; 3], 0.0), [900.0, 0.2], fov, true).is_none());
}

/// Four frames wait where three may: the oldest is never shown, and that is said once, when it is time.
#[test]
fn what_is_left_out_is_counted() {
    let start = Instant::now();
    let mut pace = Pace::<u64>::default();
    assert_eq!(pace.left_out(start), None);
    (1..=4).for_each(|n| pace.plan(n, 1, n));
    assert_eq!(pace.left_out(start + Duration::from_secs(9)), None);
    assert_eq!(pace.left_out(start + Duration::from_secs(10)), Some([1, 0]));
    assert_eq!(pace.left_out(start + Duration::from_secs(20)), None);
}

#[test]
fn a_cut_is_a_jump_no_camera_makes_in_a_frame() {
    let at = |x: f32, turned: f32, degrees: f32| {
        let camera = Camera { degrees, ..camera_at([x, 0.0, 0.0], turned.to_radians()) };
        View::of(&camera, [900.0, 0.2], degrees.to_radians(), true).unwrap()
    };
    let here = at(0.0, 0.0, 50.0);
    assert!(cut_between(&here, &here).is_none() && cut_between(&here, &at(5.0, 20.0, 45.0)).is_none(), "a fast car in a turn");
    assert!(cut_between(&here, &at(40.0, 0.0, 50.0)).is_some() && cut_between(&here, &at(0.0, 0.0, 25.0)).is_some(), "another place, and a scope");
    let (_, degrees) = cut_between(&here, &at(0.0, 90.0, 50.0)).unwrap();
    assert!((degrees - 90.0).abs() < 0.1, "{degrees}");
}

#[test]
fn a_gap_is_one_beside_what_is_usual() {
    let ms = Duration::from_millis;
    for (usual, limit) in [(16, 100), (33, 100), (50, 150)] {
        let (mut cadence, mut now) = (Cadence::default(), Instant::now());
        assert!(!cadence.gap(now, false), "nothing came before it");
        for _ in 0..60 {
            now += ms(usual);
            assert!(!cadence.gap(now, false));
        }
        for _ in 0..2 {
            now += ms(limit + 1);
            assert!(cadence.gap(now, false), "{usual} ms");
        }
        assert!(!cadence.gap(now + ms(limit), false));
    }
    // A game that has become that slow has no gaps any more after the third; one of a second is always one.
    let (mut cadence, mut now) = (Cadence::default(), Instant::now());
    let mut gap = |took| {
        now += ms(took);
        cadence.gap(now, false)
    };
    assert_eq!([0, 16, 16, 200, 210, 220, 210, 1000, 1000, 1000, 200].map(&mut gap), [false, false, false, true, true, false, false, true, true, true, false]);
}

#[test]
fn frames_with_nothing_made_before_them_are_counted_by_their_reason() {
    let (mut resets, start) = (Resets::default(), Instant::now());
    let ms = |n| start + Duration::from_millis(n);
    let (here, there) = (view_at(0.0), view_at(99.0));
    assert_eq!(resets.line(start, true), None);
    assert!(!resets.one(ms(0), false, None, &here) && !resets.one(ms(20), true, Some(&here), &there));
    assert!(!resets.one(ms(40), false, Some(&there), &there), "a frame like any");
    assert!(resets.one(ms(60), false, Some(&there), &here), "a cut");
    assert!(!resets.one(ms(80), false, Some(&here), &here) && resets.one(ms(280), false, Some(&here), &here), "a gap");
    let line = resets.line(ms(10_000), true).unwrap();
    assert!(line.contains("1 where the game says so, 1 behind one") && line.ends_with("1 cuts it did not name and 1 gaps"), "{line}");
    assert_eq!(resets.line(ms(20_000), true), None, "there were none");
}

/// A full card is no reason to be without them until the next start.
#[test]
fn a_want_of_memory_passes_and_other_failures_are_none() {
    let (mut short, start) = (Short::new(), Instant::now());
    let at = |seconds| start + Duration::from_secs(seconds);
    let none = err("a texture of ours")(windows::Win32::Foundation::E_OUTOFMEMORY.into());
    assert!(is_for_memory(&none), "{none}");
    assert_eq!(short.one("a texture of ours: the parameter is incorrect. (0x80070057)", at(0)), None);
    assert!(!short.rests(at(0)));
    assert_eq!(short.one(&none, at(0)), Some(Duration::from_secs(2)));
    assert!(short.rests(at(1)) && !short.rests(at(2)));
    // Again and again: longer each time, five minutes at the most.
    assert_eq!([2, 6, 14, 30, 62, 126, 254, 510, 810].map(|t| short.one(&none, at(t)).unwrap().as_secs()), [4, 8, 16, 32, 64, 128, 256, 300, 300]);
    assert!(short.rests(at(1_109)) && !short.rests(at(1_110)));
    // The player wants them now: it is tried at once, and if there is still none it goes on where it was.
    short.ends(at(900));
    assert!(!short.rests(at(900)));
    assert_eq!(short.one(&none, at(901)), Some(Duration::from_secs(300)));
    // Nothing is put off by that.
    short.ends(at(2_000));
    assert!(!short.rests(at(1_201)));
    // It went well for a minute: from the beginning.
    assert_eq!(short.one(&none, at(1_261)), Some(Duration::from_secs(2)));
}

/// The libraries have words of their own for a full card.
#[test]
fn the_libraries_want_of_memory_is_one_too() {
    let both = |why: &str| [false, true].map(|short| says_no_memory(why, short));
    assert_eq!(both("For { size: [2560, 1440] } is refused (0xbad0000d)"), [true; 2]);
    assert_eq!(both("the library refuses a picture (0xbad0000d)"), [true; 2]);
    // Whatever Direct3D refused them: on a full card alone.
    assert_eq!(both("For { size: [2560, 1440] } is refused (0xbad00002)"), [false, true]);
    assert_eq!(both("FSR refuses For { size: [2560, 1440] }, marks 0x8 (3)"), [false, true]);
    // Anything else is not for memory.
    for why in ["the library refuses a picture (0xbad00005)", "this card or its driver has none (0xbad00001)", "FSR refuses a picture (6)", "movements of [0, 3] (3)"] {
        assert_eq!(both(why), [false; 2], "{why}");
    }
}

/// Of 6x on a screen of 144 Hz: as many as it shows, and no to and fro where a frame takes about so long.
#[test]
fn no_more_are_made_than_the_screen_shows() {
    let mut fits = Fits::default();
    let mut at = |asked: u32, fps: f64, hertz: f64| fits.one(asked, Duration::from_secs_f64(1.0 / fps), hertz);
    // 144 Hz: 60 frames have 2.4 refreshes each, 48 three, 30 almost five, 20 seven.
    assert_eq!([at(5, 60.0, 144.0), at(5, 48.0, 144.0), at(5, 50.0, 144.0), at(5, 60.0, 144.0)], [1, 2, 2, 1]);
    assert_eq!([at(5, 30.0, 144.0), at(5, 20.0, 144.0), at(3, 20.0, 144.0)], [3, 5, 3]);
    // One at the least, and as many as are asked for where nobody knows the screen or how long a frame takes.
    assert_eq!([at(5, 100.0, 60.0), at(2, 60.0, 0.0)], [1, 2]);
    assert_eq!(Fits::default().one(3, Duration::ZERO, 144.0), 3);
}
