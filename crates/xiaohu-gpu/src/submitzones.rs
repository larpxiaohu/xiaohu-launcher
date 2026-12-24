//! The submit path's zones in the profiler (builds that are its client,
//! `xiaohu_tracy::ON`; nothing otherwise): the title's queue calls and
//! present, the frame event wait, the layer's places around a submission
//! ([`enter`]), the stages of a submission one after another inside it
//! ([`submission`], [`to`]), and the waits and host calls inside those
//! ([`within`], [`host`]).
//!
//! A place entered is a zone until its guard goes; a stage is a zone from
//! its [`to`] until the next one or the end of the place it is in. A place
//! entered inside a stage is a zone inside the stage's, its own stages end
//! with it, and the stage goes on after it: zones end in the order they
//! began.
//! A reader of the trace finds the frames by "the title's present".

use std::cell::{Cell, RefCell};
use xiaohu_tracy::Zone;

/// A place or stage that has a zone.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum Place {
    // `Host::submit`, stage by stage.
    /// Waiting for the submission lock.
    Lock,
    /// `plan_card_order`.
    Plan,
    /// `late_blocked` and the settle or wait it asks for.
    Blocked,
    /// The sweep, with the settle made for it.
    Sweep,
    /// `make_waiting`, `shadow::preparing`.
    Begin,
    /// The one write-watch asking, its rechecks and the settles they ask for.
    AskOnce,
    /// `run_deferred` of each list (with its planned fills' wait).
    Steps,
    /// `prelude` of each list.
    Preludes,
    /// `Batch::flush`.
    Flush,
    /// `ask_once_end`, `take_snapshots`, the settle for card results.
    Snapshots,
    #[allow(dead_code)]
    PiecesSend,
    TextureSend,
    SmallSend,
    CardBefore,
    /// The host's `ExecuteCommandLists` of the lists, its `Signal`, the
    /// card clock's signal.
    Execute,
    /// After the send: the ranges the flight declares, until the return.
    After,
    /// A submission that is waited for: from its execute to the return.
    Sync,
    // Outside `Host::submit`.
    /// The title's `ExecuteCommandLists`, outside what is below.
    Queue,
    /// `execute_late` around its submission: joining the line of flights.
    Join,
    /// `execute_late` after the join: the settle or wait it asks for
    /// (fewer than 256 lists in the air; bottom-of-pipe writes).
    Most,
    /// `land`: landed flights' lists reset and kept.
    Land,
    /// `queue::release_held`, outside the submissions it makes.
    Release,
    /// The title's present, outside the above.
    Present,
    /// The title's queue `Signal`.
    Signal,
    /// The title's queue `Wait`.
    Wait,
    /// The frame event wait (`frame::wait`, sleeping to the tick).
    FrameWait,
}

/// A wait or host call inside a place ([`within`]).
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    /// Waiting for flights to land, or for the card.
    Landings,
    /// Waiting for the submission lock outside a submission.
    Lock,
    /// A host call of the layer's own: list resets and closes,
    /// `ExecuteCommandLists`, `UpdateTileMappings`, signals.
    Host,
}

thread_local! {
    /// The zone of the stage this thread is in.
    static STAGE: RefCell<Option<Zone>> = const { RefCell::new(None) };
    /// Whether the innermost enclosing [`Opened`] owns [`STAGE`] transitions.
    static OWNED: Cell<bool> = const { Cell::new(false) };
}

fn of(place: Place) -> Zone {
    use xiaohu_tracy::location as at;
    if !xiaohu_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match place {
        Place::Lock => at!("submit: the submission lock"),
        Place::Plan => at!("submit: plan_card_order"),
        Place::Blocked => at!("submit: late_blocked"),
        Place::Sweep => at!("submit: sweep"),
        Place::Begin => at!("submit: make_waiting"),
        Place::AskOnce => at!("submit: the write-watch asking"),
        Place::Steps => at!("submit: steps (copies, refreshes, fills)"),
        Place::Preludes => at!("submit: preludes"),
        Place::Flush => at!("submit: flushes"),
        Place::Snapshots => at!("submit: snapshots"),
        Place::PiecesSend => at!("submit: pieces_send"),
        Place::TextureSend => at!("submit: texture_send"),
        Place::SmallSend => at!("submit: small_send"),
        Place::CardBefore => at!("submit: card_before"),
        Place::Execute => at!("submit: execute and signal"),
        Place::After => at!("submit: after the send"),
        Place::Sync => at!("submit: waited-for submission"),
        Place::Queue => at!("the title's ExecuteCommandLists"),
        Place::Join => at!("execute_late: join the line"),
        Place::Most => at!("execute_late: the wait under flight list cap"),
        Place::Land => at!("land: lists reset"),
        Place::Release => at!("release_held"),
        Place::Present => at!("the title's present"),
        Place::Signal => at!("the title's queue Signal"),
        Place::Wait => at!("the title's queue Wait"),
        Place::FrameWait => at!("frame event wait"),
    })
}

/// A place's zone and the stage it interrupts, until the guard goes.
#[must_use]
pub(crate) struct Opened {
    zone: Option<Zone>,
    outer: Option<Zone>,
    owns: bool,
    prev_owned: bool,
    /// A place of the stage timer's (`XIAOHU_SUBMIT_STAGES`), left at the drop.
    timed: bool,
}

fn enter_if(connected: bool, open: impl FnOnce() -> Zone) -> Opened {
    if !xiaohu_tracy::ON {
        return Opened { zone: None, outer: None, owns: false, prev_owned: false, timed: false };
    }
    if !connected {
        let prev_owned = OWNED.with(|o| o.get() && o.replace(false));
        return Opened { zone: None, outer: None, owns: false, prev_owned, timed: false };
    }
    let prev_owned = OWNED.with(|o| o.replace(true));
    let zone = open();
    let outer = STAGE.with(|s| s.take());
    Opened { zone: Some(zone), outer, owns: true, prev_owned, timed: false }
}

fn submission_if(connected: bool, open_sub: impl FnOnce() -> Zone, open_lock: impl FnOnce() -> Zone) -> Opened {
    if !xiaohu_tracy::ON {
        return Opened { zone: None, outer: None, owns: false, prev_owned: false, timed: false };
    }
    if !connected {
        let prev_owned = OWNED.with(|o| o.get() && o.replace(false));
        return Opened { zone: None, outer: None, owns: false, prev_owned, timed: false };
    }
    let prev_owned = OWNED.with(|o| o.replace(true));
    let zone = open_sub();
    let lock = open_lock();
    let outer = STAGE.with(|s| s.replace(Some(lock)));
    Opened { zone: Some(zone), outer, owns: true, prev_owned, timed: false }
}

fn to_if(connected: bool, open: impl FnOnce() -> Zone) {
    if !xiaohu_tracy::ON || !OWNED.with(Cell::get) {
        return;
    }
    drop(STAGE.with(|s| s.take()));
    if connected {
        let next = open();
        STAGE.with(|s| *s.borrow_mut() = Some(next));
    }
}

/// In `place` until the guard goes.
pub(crate) fn enter(place: Place) -> Opened {
    let timed = stages::enter(place);
    if !xiaohu_tracy::ON {
        return Opened { zone: None, outer: None, owns: false, prev_owned: false, timed };
    }
    let mut opened = enter_if(xiaohu_tracy::connected(), || of(place));
    opened.timed = timed;
    opened
}

/// `Host::submit` until the guard goes: its first stage is the lock.
pub(crate) fn submission() -> Opened {
    let timed = stages::enter(Place::Lock);
    if !xiaohu_tracy::ON {
        return Opened { zone: None, outer: None, owns: false, prev_owned: false, timed };
    }
    let mut opened =
        submission_if(xiaohu_tracy::connected(), || xiaohu_tracy::zone!("submission"), || of(Place::Lock));
    opened.timed = timed;
    opened
}

impl Drop for Opened {
    fn drop(&mut self) {
        if self.timed {
            stages::leave();
        }
        if !xiaohu_tracy::ON || (!self.owns && !self.prev_owned) {
            return;
        }
        if self.owns {
            // Its last stage, then itself, then the stage it interrupted
            // goes on: zones end in the order they began.
            drop(STAGE.with(|s| s.take()));
            drop(self.zone.take());
            let outer = self.outer.take();
            STAGE.with(|s| *s.borrow_mut() = outer);
        }
        OWNED.set(self.prev_owned);
    }
}

/// The next stage of a submission (or the next part of a place).
pub(crate) fn to(place: Place) {
    stages::to(place);
    if !xiaohu_tracy::ON {
        return;
    }
    to_if(xiaohu_tracy::connected(), || of(place));
}

/// A wait or host call, a zone until it goes.
pub(crate) fn within(kind: Kind) -> Zone {
    use xiaohu_tracy::location as at;
    if !xiaohu_tracy::connected() {
        return Zone::off();
    }
    Zone::at(match kind {
        Kind::Landings => at!("wait: landings or the card"),
        Kind::Lock => at!("wait: the submission lock"),
        Kind::Host => at!("host call"),
    })
}

/// Whether the stages are timed (`XIAOHU_SUBMIT_STAGES`).
pub(crate) fn timing() -> bool {
    stages::on()
}

/// With [`timing`]: a thread waited `waited` for its turn at a queue.
pub(crate) fn turn_waited(waited: std::time::Duration) {
    stages::turn_waited(waited);
}

/// `f`, a host call of the layer's own ([`Kind::Host`]).
pub(crate) fn host<R>(f: impl FnOnce() -> R) -> R {
    let _host = within(Kind::Host);
    f()
}

/// `XIAOHU_SUBMIT_STAGES` (alias `VICTORY_SUBMIT_STAGES`, default OFF):
/// processor time of the title's queue calls and present by the places and
/// stages above, in every build (the profiler's zones need its client).
/// Each thread keeps the places it is in; a place's own time stops while a
/// place inside it runs and goes on after (self time, as the profiler's
/// self column). One INFO line about every 5 s, at a title present: ms a
/// frame per place, threads added up. A single stretch of a submission's stage
/// of [`stages::LONG_US`] or more gets a line of its own at once, with how much
/// of the submission the thread was on a processor: a submission that stood for
/// one frame does not show in means of 5 s. Off: one relaxed load per call.
mod stages {
    use super::Place;
    use std::cell::{Cell, RefCell};
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    use std::time::Instant;

    const PLACES: usize = Place::FrameWait as usize + 1;
    static NS: [AtomicU64; PLACES] = [const { AtomicU64::new(0) }; PLACES];
    static COUNT: [AtomicU64; PLACES] = [const { AtomicU64::new(0) }; PLACES];
    static FRAMES: AtomicU64 = AtomicU64::new(0);
    static SINCE: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

    thread_local! {
        /// The places this thread is in, innermost last: (place, when its
        /// current stretch began).
        static STACK: RefCell<Vec<(usize, Instant)>> = const { RefCell::new(Vec::new()) };
        /// This thread at the start of its submission.
        static BEGAN: Cell<Option<Mark>> = const { Cell::new(None) };
    }

    /// From here on a stretch is told by itself.
    pub(super) const LONG_US: u64 = 8_000;
    /// Such lines in a session.
    const MOST_LONG: u32 = 400;
    static LONG_TOLD: AtomicU32 = AtomicU32::new(0);

    /// The clock, the processor's counter, and the calling thread's processor
    /// time in that counter's ticks.
    #[derive(Clone, Copy)]
    struct Mark {
        at: Instant,
        ticks: u64,
        ran: u64,
    }

    impl Mark {
        fn at(at: Instant) -> Option<Mark> {
            Some(Mark { at, ticks: crate::hitch_more::tsc(), ran: crate::hitch_more::own_cycles()? })
        }

        /// The time from `self` to `now`, and how much of it the thread was on
        /// a processor, in microseconds.
        fn until(&self, now: &Mark) -> Option<(u64, u64)> {
            let us = now.at.saturating_duration_since(self.at).as_micros() as u64;
            let ticks = now.ticks.checked_sub(self.ticks).filter(|&t| t > 0)?;
            let ran = now.ran.checked_sub(self.ran)?;
            Some((us, ((us as f64 * ran as f64 / ticks as f64).round() as u64).min(us)))
        }
    }

    fn is_long(place: usize, us: u64) -> bool {
        us >= LONG_US && place <= Place::Sync as usize
    }

    #[cold]
    fn say_long(what: std::fmt::Arguments<'_>, us: u64) {
        if LONG_TOLD.fetch_add(1, Ordering::Relaxed) >= MOST_LONG {
            return;
        }
        let of = BEGAN.with(Cell::get).zip(Mark::at(Instant::now())).and_then(|(from, now)| from.until(&now));
        let (old, ran) = of.unwrap_or_default();
        tracing::info!(
            "submit stages (XIAOHU_SUBMIT_STAGES), a long one: {what} {:.1} ms; the thread's newest submission began \
             {:.1} ms ago and had a processor for {:.1} ms of them; frame {}",
            us as f64 / 1e3,
            old as f64 / 1e3,
            ran as f64 / 1e3,
            crate::frame::current(),
        );
    }

    /// A thread waited this long for a queue's turn.
    pub(super) fn turn_waited(waited: std::time::Duration) {
        let us = waited.as_micros() as u64;
        if us >= LONG_US {
            say_long(format_args!("the wait for a queue call or present of another thread"), us);
        }
    }

    #[inline]
    pub(super) fn on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| {
            let on = crate::perf_flags::opt_in_with_alias("XIAOHU_SUBMIT_STAGES", "VICTORY_SUBMIT_STAGES");
            tracing::info!(on, "perf: submit path time by stage (XIAOHU_SUBMIT_STAGES)");
            on
        })
    }

    fn add(place: usize, since: Instant, now: Instant) {
        let took = now.saturating_duration_since(since);
        NS[place].fetch_add(took.as_nanos() as u64, Ordering::Relaxed);
        let us = took.as_micros() as u64;
        if is_long(place, us) {
            say_long(format_args!("{}", name(place)), us);
        }
    }

    /// Entering `place`: whether it is timed (the guard then calls [`leave`]).
    #[inline]
    pub(super) fn enter(place: Place) -> bool {
        if !on() {
            return false;
        }
        let now = Instant::now();
        let place = place as usize;
        if place == Place::Present as usize {
            present(now);
        } else if place == Place::Lock as usize {
            BEGAN.with(|b| b.set(Mark::at(now)));
        }
        STACK.with(|s| {
            let mut s = s.borrow_mut();
            if let Some((outer, since)) = s.last_mut() {
                add(*outer, *since, now);
                *since = now;
            }
            s.push((place, now));
        });
        COUNT[place].fetch_add(1, Ordering::Relaxed);
        true
    }

    /// The innermost place this thread entered is left.
    pub(super) fn leave() {
        let now = Instant::now();
        STACK.with(|s| {
            let mut s = s.borrow_mut();
            if let Some((place, since)) = s.pop() {
                add(place, since, now);
            }
            if let Some((_, since)) = s.last_mut() {
                *since = now;
            }
        });
    }

    /// The innermost place this thread is in goes on as stage `place`.
    #[inline]
    pub(super) fn to(place: Place) {
        if !on() {
            return;
        }
        let now = Instant::now();
        STACK.with(|s| {
            if let Some((current, since)) = s.borrow_mut().last_mut() {
                add(*current, *since, now);
                *current = place as usize;
                *since = now;
                COUNT[place as usize].fetch_add(1, Ordering::Relaxed);
            }
        });
    }

    fn name(i: usize) -> &'static str {
        const NAMES: [&str; PLACES] = [
            "submit: lock",
            "submit: plan",
            "submit: late_blocked",
            "submit: sweep",
            "submit: make_waiting",
            "submit: write-watch asking",
            "submit: steps",
            "submit: preludes and per-list work",
            "submit: flush",
            "submit: snapshots",
            "submit: pieces_send",
            "submit: texture_send",
            "submit: small_send (copy queue)",
            "submit: card_before",
            "submit: execute and signal",
            "submit: after the send",
            "submit: waited-for submission",
            "title ExecuteCommandLists (outside)",
            "execute_late: join",
            "execute_late: list cap wait",
            "land: lists reset",
            "release_held",
            "title present",
            "title queue Signal",
            "title queue Wait",
            "frame event wait",
        ];
        NAMES[i]
    }

    /// At a title present: the line, about every 5 s.
    fn present(now: Instant) {
        let frames = FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
        let mut since = SINCE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(start) = *since else {
            *since = Some(now);
            return;
        };
        if now.saturating_duration_since(start).as_secs() < 5 {
            return;
        }
        *since = Some(now);
        drop(since);
        FRAMES.store(0, Ordering::Relaxed);
        let f = frames.max(1) as f64;
        let mut parts: Vec<(f64, f64, usize)> = (0..PLACES)
            .map(|i| {
                let ms = NS[i].swap(0, Ordering::Relaxed) as f64 / 1e6 / f;
                let n = COUNT[i].swap(0, Ordering::Relaxed) as f64 / f;
                (ms, n, i)
            })
            .filter(|(ms, n, _)| *ms > 0.0 || *n > 0.0)
            .collect();
        let submit_ms: f64 = parts.iter().filter(|p| p.2 <= Place::Sync as usize).map(|p| p.0).sum();
        let title_ecl_ms: f64 = parts
            .iter()
            .filter(|p| p.2 <= Place::Land as usize && p.2 != Place::Release as usize)
            .map(|p| p.0)
            .sum();
        parts.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut text = String::new();
        for (ms, n, i) in parts {
            use std::fmt::Write as _;
            let _ = write!(text, "; {} {:.3} ({:.1})", name(i), ms, n);
        }
        tracing::info!(
            "submit stages (XIAOHU_SUBMIT_STAGES) per frame over {frames} frames, ms of processor time a frame with threads added up (times entered a frame): Host::submit {submit_ms:.3}, the title's ExecuteCommandLists in all {title_ecl_ms:.3}{text}"
        );
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::time::Duration;

        #[test]
        fn a_long_stretch_is_one_of_a_submission_and_not_a_wait_for_the_next_frame() {
            assert!(is_long(Place::Steps as usize, 87_000));
            assert!(is_long(Place::Execute as usize, LONG_US));
            assert!(!is_long(Place::Execute as usize, LONG_US - 1));
            for place in [Place::FrameWait, Place::Wait, Place::Present, Place::Queue] {
                assert!(!is_long(place as usize, 87_000));
            }
        }

        /// A counter of 4.7 GHz: 87 ms passed, the thread ran for 6 of them.
        #[test]
        fn the_share_on_a_processor_comes_from_the_counters_ticks() {
            let at = Instant::now();
            let from = Mark { at, ticks: 1_000, ran: 500 };
            let now = |ticks, ran| Mark { at: at + Duration::from_millis(87), ticks, ran };
            assert_eq!(from.until(&now(1_000 + 87 * 4_700_000, 500 + 6 * 4_700_000)), Some((87_000, 6_000)));
            assert_eq!(from.until(&now(1_000, 500)), None, "no counter on this processor");
            assert_eq!(from.until(&now(1_000 + 4_700_000, 400)), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn stage_some() -> bool {
        STAGE.with(|s| s.borrow().is_some())
    }

    #[test]
    fn connect_mid_submission_leaves_stage_empty_without_borrowing() {
        if !xiaohu_tracy::ON {
            let opened = submission();
            assert!(!opened.owns && !opened.prev_owned && opened.zone.is_none());
            return;
        }
        STAGE.with(|s| {
            let _borrowed = s.borrow_mut();
            let opened = submission_if(false, || panic!("sub"), || panic!("lock"));
            assert!(!opened.owns && !opened.prev_owned);
            assert!(opened.zone.is_none() && opened.outer.is_none());
            assert!(!OWNED.with(Cell::get));

            to_if(true, || panic!("must not open stage without owning scope"));
            assert!(!OWNED.with(Cell::get));

            let inner = enter_if(false, || panic!("enter"));
            assert!(!inner.owns && !inner.prev_owned);
            drop(inner);
            drop(opened);
            assert!(!OWNED.with(Cell::get));
        });
    }

    #[test]
    fn disconnect_mid_submission_drops_stale_stage_and_cleans_on_drop() {
        if !xiaohu_tracy::ON {
            return;
        }
        let opens = Cell::new(0usize);
        let opened = submission_if(
            true,
            || {
                opens.set(opens.get() + 1);
                Zone::off()
            },
            || {
                opens.set(opens.get() + 1);
                Zone::off()
            },
        );
        assert_eq!(opens.get(), 2);
        assert!(opened.owns && !opened.prev_owned && opened.zone.is_some());
        assert!(OWNED.with(Cell::get) && stage_some());

        to_if(false, || panic!("must not open stage while disconnected"));
        assert!(!stage_some(), "stale stage must be dropped on disconnect");
        assert!(OWNED.with(Cell::get));

        drop(opened);
        assert!(!OWNED.with(Cell::get) && !stage_some());

        // Also clean up if drop occurs directly after disconnect without another `to`.
        let direct = submission_if(true, Zone::off, Zone::off);
        assert!(stage_some() && OWNED.with(Cell::get));
        drop(direct);
        assert!(!stage_some() && !OWNED.with(Cell::get));
    }

    #[test]
    fn nested_disconnect_and_reconnect_preserves_outer_stage() {
        if !xiaohu_tracy::ON {
            return;
        }
        let outer = submission_if(true, Zone::off, Zone::off);
        assert!(stage_some() && OWNED.with(Cell::get));

        let disconnected_inner = enter_if(false, || panic!("must not open while disconnected"));
        assert!(!disconnected_inner.owns && disconnected_inner.prev_owned);
        assert!(!OWNED.with(Cell::get) && stage_some());

        // Reconnect inside the non-owning inner scope must not touch outer's STAGE.
        to_if(true, || panic!("non-owning scope must not replace outer stage"));
        assert!(!OWNED.with(Cell::get) && stage_some());

        // Even a new connected inner scope inside the disconnected one restores cleanly.
        let nested_connected = enter_if(true, Zone::off);
        assert!(nested_connected.owns && !nested_connected.prev_owned);
        assert!(nested_connected.outer.is_some() && !stage_some());
        assert!(OWNED.with(Cell::get));
        to_if(true, Zone::off);
        assert!(stage_some());
        drop(nested_connected);
        assert!(!OWNED.with(Cell::get) && stage_some());

        drop(disconnected_inner);
        assert!(OWNED.with(Cell::get) && stage_some());

        let mut outer_to_called = false;
        to_if(true, || {
            outer_to_called = true;
            Zone::off()
        });
        assert!(outer_to_called && stage_some());

        drop(outer);
        assert!(!OWNED.with(Cell::get) && !stage_some());
    }
}
