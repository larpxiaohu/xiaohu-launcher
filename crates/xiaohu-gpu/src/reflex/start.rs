//! `XIAOHU_LIMIT_AT_TICK` (off by default): with a frame rate limit the game's
//! tick waits, and not the finished frame.
//!
//! The title keeps its limit at the end: its submitting thread waits for the
//! flip ([`crate::frame::wait`]) before each present. Whatever is ready sooner
//! queues up behind that wait, one frame in the submitting thread, one in the
//! render thread, one in the tick, and what a player presses is read three
//! frames before it is seen. Measured with a limit of 40 and a card that stood
//! idle for a fifth of the time: 73 ms from a tick to its flip.
//!
//! A wait before the tick that only keeps the rate changes nothing: all stages
//! then run at the same rate, and what lies between them stays what it was. The
//! driver's own sleep is such a wait (24.7 ms of each 33.3 with a limit of 30,
//! and still 71 ms from the tick to the flip). So the tick is kept in step with
//! the flip itself. The flips stand on a clock, and which one a frame will take
//! is known at its tick; the tick starts [`Start::lead`] before that.
//!
//! The wait at the flip stays. It keeps the rate and the even distance of the
//! pictures, as before, only that little is left of it: a frame is whole, and
//! the card is done with it, about three milliseconds before its flip
//! ([`Start::goal`]). The lead comes down while more than that is left, or while
//! frames lie ready behind the one before them, and goes up at once by what was
//! missing when one comes too late. Where the card needs nearly the whole frame,
//! no more than a millisecond was left before; there a frame may lie ready for
//! [`READY_US`], which keeps the card in work.
//!
//! With generated pictures the next frame lies ready a little longer
//! ([`Flip::pictures`]). The second and the third picture find their places by the
//! lists of the next frame, or by the time if the card has little in front of it,
//! and that goes well where those lists are there at the flip, as with a full
//! queue. The card stays done before the flip all the same: more work than that in
//! front of a picture, now and then, would send them from the one way to the other
//! and back.
//!
//! What it costs: three frames in a queue also hide a late one. A frame that
//! takes 30 ms longer than the others is seen as that; before it was not.
//!
//! No wait in cutscenes, menus and loads (from their first tick on they are the
//! title's own), without a limit, where something else holds the ticks
//! ([`barred`]), and where the frames do not reach the limit: that is the hold's
//! part ([`super::hold`]), which in turn stands back where a limit binds.

use super::*;
use crate::host::{instant_for_us, now_us};

const OFF: u32 = 0;
const ON: u32 = 1;
/// On, and the driver's low latency mode rests whenever ticks are held here, not
/// only once its sleep stood in their way ([`Start::in_way`]).
const ALONE: u32 = 2;
/// The environment has not been read yet.
const UNREAD: u32 = u32::MAX;
static MODE: AtomicU32 = AtomicU32::new(UNREAD);

fn parse(text: &str) -> Option<u32> {
    let text = xiaohu_core::switch::unquoted(text);
    if text.eq_ignore_ascii_case("alone") {
        return Some(ALONE);
    }
    xiaohu_core::switch::on_off(text).map(|on| if on { ON } else { OFF })
}

#[inline]
fn mode() -> u32 {
    match MODE.load(Relaxed) {
        UNREAD => read(),
        mode => mode,
    }
}

#[cold]
fn read() -> u32 {
    let asked = env_var("VICTORY_LIMIT_AT_TICK", "XIAOHU_LIMIT_AT_TICK");
    let mode = asked.as_deref().map_or(OFF, |text| {
        parse(text).unwrap_or_else(|| {
            tracing::warn!("XIAOHU_LIMIT_AT_TICK: {text:?} is neither on, off nor alone; off");
            OFF
        })
    });
    match MODE.compare_exchange(UNREAD, mode, Relaxed, Relaxed) {
        Ok(_) => {
            if mode != OFF {
                tracing::info!(
                    driver_rests = mode == ALONE,
                    "limit at the tick: with a frame rate limit the game's tick waits, not the finished frame (XIAOHU_LIMIT_AT_TICK)"
                );
                // (For what tells a cutscene or a menu from play.)
                crate::moment::want();
            }
            mode
        }
        Err(set) => set,
    }
}

#[inline]
pub(crate) fn on() -> bool {
    mode() != OFF
}

/// A frame is to be whole, and the card done with it, so long before its flip.
const RESERVE_US: i64 = 3_000;
/// Or less, where less than that was left by itself: by this much, but never
/// under the second.
const UNDER_US: i64 = 500;
const FEW_US: i64 = 700;
/// A frame that lay ready for so long before the submitting thread took it would
/// have been no sooner with an earlier tick.
const READY_US: i64 = 5_000;
/// With generated pictures a frame lies ready for as long as they need, but no
/// longer than this.
const PICTURES_MOST_US: i64 = 8_000;
/// More than wanted by this is taken away in steps of an eighth.
const ROOM_US: i64 = 1_000;
/// The lead comes down by no more than this in a frame while frames lie ready,
/// by the second while too much is left before the flip, and else by the third.
const DRAIN_US: i64 = 500;
const DOWN_MOST_US: i64 = 1_000;
const DOWN_US: i64 = 10;
/// It goes up by so much at least and at most for one late frame.
const UP_LEAST_US: i64 = 500;
const UP_MOST_US: i64 = 4_000;
/// What a frame counts as that the card was not done with at its flip: nobody
/// says how long it still took.
const BUSY_US: i64 = -500;
/// A tick was held if it waited so long.
const HELD_US: u64 = 300;
/// So many ticks not held, and the lead is the one the title has by itself.
const UNHELD: u32 = 16;
/// As many late frames of the last 16, and the limit is not what the frames keep to.
const NOT_REACHED: u32 = 12;
/// A tick and the newest flip are at most so many frames apart.
const AHEAD: std::ops::RangeInclusive<u64> = 1..=5;
/// So many of the last 16 ticks that the driver slept past, and it rests: it lets
/// no tick begin sooner than a frame behind the last one, and a lead that has to
/// go up never could.
const IN_WAY: u32 = 3;
/// It is back where the frames miss the limit all the same for so many flips in a
/// row: then it is the card or the title. (Fewer say little: with a card that has not
/// much to spare the frames need a second or two to be on time again.)
const MISSED: u32 = 96;
/// Then nothing is tried for the first of these, and twice as long each time, up to
/// the second, until a rest has brought the frames back to the limit.
const PAUSE_US: u64 = 4_000_000;
const PAUSE_MOST_US: u64 = 64_000_000;
/// And only while flips come: none for so long, and it is back. (Longer than a late
/// frame, or the mode would be changed twice around each.)
const STALE_US: u64 = 500_000;
/// Limits a tick is held for: 10 to 1000 frames a second.
const INTERVALS_US: std::ops::RangeInclusive<u64> = 1_000..=100_000;
const TICKS: usize = 16;

/// The newest `N` of a row of times.
#[derive(Debug)]
struct Newest<const N: usize> {
    us: [i64; N],
    len: usize,
    at: usize,
}

impl<const N: usize> Newest<N> {
    const fn new() -> Self {
        Self { us: [0; N], len: 0, at: 0 }
    }

    fn push(&mut self, us: i64) {
        self.us[self.at] = us;
        self.at = (self.at + 1) % N;
        self.len = (self.len + 1).min(N);
    }

    fn all(&self) -> &[i64] {
        &self.us[..self.len]
    }

    fn least(&self) -> i64 {
        self.all().iter().copied().min().unwrap_or(0)
    }

    /// A quarter of them are under this.
    fn quarter(&self) -> i64 {
        let mut sorted = self.us;
        let sorted = &mut sorted[..self.len];
        sorted.sort_unstable();
        sorted.get(self.len / 4).copied().unwrap_or(0)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Tick {
    number: u64,
    at: u64,
    held: u64,
}

/// A frame at its flip.
#[derive(Clone, Copy, Debug)]
struct Flip {
    number: u64,
    /// The title came to wait for it.
    came: u64,
    /// The clock's time for it, and when it was let go.
    due: u64,
    now: u64,
    /// Since when the card has nothing to do; `None`: it works.
    done: Option<u64>,
    /// How long the frame lay ready before the submitting thread took it.
    ready: u64,
    /// How long it should with generated pictures; 0: there are none.
    pictures: u64,
}

/// For the log's line.
#[derive(Debug, Default)]
struct Window {
    ticks: u64,
    held: u64,
    held_us: u64,
    flips: u64,
    late: u64,
    left_us: i64,
    lead_us: i64,
    ready_us: u64,
    /// Ticks that came too late because the driver slept past their time.
    overslept: u64,
}

impl Window {
    const fn new() -> Self {
        Self {
            ticks: 0,
            held: 0,
            held_us: 0,
            flips: 0,
            late: 0,
            left_us: 0,
            lead_us: 0,
            ready_us: 0,
            overslept: 0,
        }
    }
}

/// The decision, by times in microseconds and nothing else.
#[derive(Debug)]
struct Start {
    interval: u64,
    /// The newest frame at its flip, and that flip's time on the clock.
    flip: Option<(u64, u64)>,
    /// A tick starts this long before its frame's flip; 0: not known yet.
    lead: i64,
    /// What is left before a flip by itself, from frames that lay ready.
    base: i64,
    ticks: [Tick; TICKS],
    left: Newest<64>,
    ready: Newest<16>,
    free: Newest<32>,
    /// The last frames that came too late, a bit each.
    late: u16,
    unheld: u32,
    /// The last ticks whose time the driver slept past, a bit each, and whether
    /// they were too many: then its sleep is to rest ([`Start::judge_driver`]).
    overslept: u16,
    in_way: bool,
    /// Flips in a row at which the frames did not keep to the limit.
    missed: u32,
    /// No rest before the second, and how long that pause was.
    pause: u64,
    again: u64,
    /// When the lead went up: frames ticked before it say nothing new.
    changed: u64,
    /// Cutscenes and the like: nothing is held and nothing learned.
    own: bool,
    window: Window,
}

impl Start {
    const fn new() -> Self {
        Self {
            interval: 0,
            flip: None,
            lead: 0,
            base: RESERVE_US + UNDER_US,
            ticks: [Tick { number: 0, at: 0, held: 0 }; TICKS],
            left: Newest::new(),
            ready: Newest::new(),
            free: Newest::new(),
            late: 0,
            unheld: 0,
            overslept: 0,
            in_way: false,
            missed: 0,
            pause: 0,
            again: 0,
            changed: 0,
            own: false,
            window: Window::new(),
        }
    }

    /// What is to be left before a flip.
    fn goal(&self) -> i64 {
        (self.base - UNDER_US).clamp(FEW_US, RESERVE_US)
    }

    /// The limit is what the frames keep to.
    fn binds(&self) -> bool {
        self.late.count_ones() < NOT_REACHED
    }

    /// The longest lead there is any use for: with it nothing waits.
    fn most(&self) -> i64 {
        self.interval as i64 * 4
    }

    /// No tick is held, at once; the next flips say where the ticks are then.
    fn rest(&mut self) {
        self.lead = 0;
        self.unheld = UNHELD;
        self.late = 0;
        (self.overslept, self.in_way, self.missed) = (0, false, 0);
        (self.pause, self.again) = (0, 0);
        self.left = Newest::new();
        self.ready = Newest::new();
    }

    /// Whether the driver's sleep stands in the way, at a tick that came at `now`.
    fn judge_driver(&mut self, now: u64) {
        if !self.in_way {
            // (Also where the frames miss the limit: its sleep alone can do that.)
            if self.overslept.count_ones() >= IN_WAY {
                self.try_rest(now);
            }
        } else if self.missed >= MISSED {
            (self.overslept, self.in_way) = (0, false);
            self.pause = (self.pause * 2).clamp(PAUSE_US, PAUSE_MOST_US);
            self.again = now + self.pause;
        } else if self.late == 0 {
            self.pause = 0;
        }
    }

    fn try_rest(&mut self, now: u64) {
        if now >= self.again {
            (self.in_way, self.missed) = (true, 0);
        }
    }

    /// Whether the driver's low latency mode is to rest at the tick that comes at
    /// `now`; `alone`: wherever ticks are held, not only once it stood in the way.
    fn driver_to_rest(&mut self, now: u64, alone: bool) -> bool {
        // (Only a flip renews what is known here.)
        let flips = self.flip.is_some_and(|(_, due)| now.saturating_sub(due) < STALE_US);
        if self.own || self.lead == 0 || !flips {
            return false;
        }
        if alone && !self.in_way {
            self.try_rest(now);
        }
        self.in_way
    }

    /// When the tick of frame `number`, which came at `now`, is to start; `own`:
    /// it is the title's own; `slept`: the driver's sleep just before.
    fn until(&mut self, number: u64, now: u64, own: bool, slept: u64) -> u64 {
        self.own = own;
        if own {
            self.rest();
            return now;
        }
        let Some((flipped, due)) = self.flip.filter(|_| self.lead != 0) else {
            return now;
        };
        let ahead = number.saturating_sub(flipped);
        if !AHEAD.contains(&ahead) {
            return now;
        }
        let until = (due + ahead * self.interval).saturating_sub(self.lead as u64);
        let overslept = until + HELD_US < now && slept > now - until;
        self.window.overslept += u64::from(overslept);
        self.overslept = (self.overslept << 1) | u16::from(overslept);
        self.judge_driver(now);
        if !self.binds() {
            return now;
        }
        // Never longer than that, whatever the sums say.
        until.clamp(now, now + self.interval)
    }

    /// The tick of frame `number`, which came at `came`, starts now.
    fn ticked(&mut self, number: u64, now: u64, came: u64) {
        let held = now.saturating_sub(came);
        self.ticks[(number % TICKS as u64) as usize] = Tick { number, at: now, held };
        self.window.ticks += 1;
        self.window.held += u64::from(held >= HELD_US);
        self.window.held_us += held;
    }

    /// A frame at its flip; the flips are `interval` us apart.
    fn flipped(&mut self, frame: Flip, interval: u64) {
        if interval != self.interval {
            let window = std::mem::take(&mut self.window);
            *self = Self { interval, window, ..Self::new() };
        }
        if frame.number == 0 || !INTERVALS_US.contains(&interval) {
            self.flip = None;
            return;
        }
        self.flip = Some((frame.number, frame.due));
        let tick = &mut self.ticks[(frame.number % TICKS as u64) as usize];
        if tick.number != frame.number {
            return;
        }
        let Tick { at, held, .. } = std::mem::take(tick);
        let (due, ready) = (frame.due as i64, frame.ready as i64);
        let lead = due - at as i64;
        // How long before its time the frame was whole and the card was done with it.
        let whole = due - frame.came as i64;
        let left = if whole < 0 {
            whole
        } else {
            frame.done.map_or(BUSY_US, |done| whole.min(due - done as i64))
        };
        self.late = (self.late << 1) | u16::from(left < 0);
        self.missed = if self.binds() { 0 } else { self.missed.saturating_add(1) };
        self.window.flips += 1;
        self.window.late += u64::from(left < 0);
        self.window.left_us += left;
        self.window.lead_us += lead;
        self.window.ready_us += frame.ready;
        if self.own {
            return;
        }
        self.left.push(left);
        self.ready.push(ready);
        self.unheld = if held >= HELD_US { 0 } else { self.unheld.saturating_add(1) };
        let pictures = (frame.pictures as i64).min(PICTURES_MOST_US);
        let enough = READY_US.max(pictures);
        if ready >= enough && left > 0 {
            self.free.push(left);
            self.base = self.free.quarter();
        }
        if self.unheld >= UNHELD {
            self.lead = if self.lead == 0 { lead } else { self.lead.min(lead) }.max(1);
        }
        if self.lead == 0 {
            return;
        }
        let goal = self.goal();
        let short = left < goal;
        if ready < enough && (short || ready < pictures - ROOM_US) {
            if at >= self.changed {
                // One late frame says little of the next.
                let again = self.left.all().iter().filter(|&&left| left < goal).count() > 1;
                let up = match (short, again) {
                    (true, true) => (goal - left).max(UP_LEAST_US),
                    (true, false) => ((goal - left) / 2).max(UP_LEAST_US),
                    _ => 0,
                };
                let up = up.max((pictures - ready) / 2).min(UP_MOST_US);
                self.lead = (self.lead + up).min(self.most());
                self.changed = frame.now;
            }
            return;
        }
        let (least, readiest) = (self.left.least(), self.ready.least());
        let down = if readiest > enough + ROOM_US {
            ((readiest - enough) / 8).min(DRAIN_US)
        } else if pictures != 0 && readiest <= pictures {
            0
        } else if least > goal + ROOM_US {
            ((least - goal) / 8).min(DOWN_MOST_US)
        } else {
            DOWN_US
        };
        self.lead = (self.lead - down).max(1);
    }

    /// None where no frame waited for a flip.
    fn text(&self, window: &Window) -> Option<String> {
        if window.flips == 0 {
            return None;
        }
        let ms = |us: i64| us as f64 / 1000.0;
        let flips = window.flips as f64;
        Some(format!(
            "  limit at the tick: {} of {} ticks held, {:.1} ms on average; from a tick to its flip {:.1} ms (aim {:.1}), \
             the frame done {:.1} ms before it (aim {:.1}); too late {} of {}; a frame lay ready for {:.1} ms; the driver \
             slept too long {} times{}; {}",
            window.held,
            window.ticks,
            ms(window.held_us as i64) / window.ticks.max(1) as f64,
            ms(window.lead_us) / flips,
            ms(self.lead),
            ms(window.left_us) / flips,
            ms(self.goal()),
            window.late,
            window.flips,
            ms(window.ready_us as i64) / flips,
            window.overslept,
            if driver_rests() { " (it rests now)" } else { "" },
            match (self.own, self.binds()) {
                (true, _) => "resting: a cutscene, a menu or a load",
                (_, false) => "resting: the frames do not reach the limit",
                _ => "at work",
            },
        ))
    }
}

/// Never held while anything else is locked or waited for.
fn state() -> MutexGuard<'static, Start> {
    static STATE: Mutex<Start> = Mutex::new(Start::new());
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// When the render thread posted the frames the submitting thread has not begun,
/// and how long the one that thread is in had lain there.
struct Posted {
    at: VecDeque<u64>,
    ready: u64,
}

/// Never held while anything else is locked or waited for.
fn posted() -> MutexGuard<'static, Posted> {
    static POSTS: Mutex<Posted> = Mutex::new(Posted { at: VecDeque::new(), ready: 0 });
    POSTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The render thread posts a frame ([`super::frame_posted`]).
pub(super) fn frame_posted(token: u64) {
    if token == 0 && on() {
        let mut posted = posted();
        posted.at.push_back(now_us());
        if posted.at.len() > POSTED {
            posted.at.pop_front();
        }
    }
}

/// The submit thread begins a frame ([`super::submit_begin`]).
pub(super) fn submit_begin() {
    if on() {
        let mut posted = posted();
        let at = posted.at.pop_front();
        posted.ready = at.map_or(0, |at| now_us().saturating_sub(at));
    }
}

/// The submit thread, behind the title's wait for a flip: it came at `came`, the
/// clock's time for that flip was `due`, and flips are `interval` us apart.
pub(crate) fn flipped(came: u64, due: u64, interval: u64) {
    if !on() {
        return;
    }
    let ready = posted().ready;
    let done = crate::host::card_done_since_us();
    let number = hold::submitting();
    let pictures = hold::pictures_need();
    state().flipped(Flip { number, came, due, now: now_us(), done, ready, pictures }, interval);
}

/// Why no tick can be held here, whatever the frames do.
fn barred() -> Option<&'static str> {
    if !crate::host::card_clock_watched() {
        // (Nobody would say that a frame was late at the card.)
        Some("the card's clock does not watch")
    } else if crate::presentq::asked() {
        // (The pictures are made there, where that clock does not look.)
        Some("the presents have a queue of their own (XIAOHU_FG_PACE_FIX)")
    } else if crate::antilag2::is_active() {
        // (Both sleep behind our wait: the tick would begin later than reckoned.)
        Some("Anti-Lag 2 holds the ticks")
    } else if crate::xell::is_active() {
        Some("XeLL holds the ticks")
    } else {
        None
    }
}

/// The update thread, right before a game tick and behind the driver's sleep of
/// `slept` us: returns when the tick is to start, with how long it was held (us).
pub(super) fn before_tick(slept: u64) -> u64 {
    if !on() {
        return 0;
    }
    if barred().is_some() {
        state().rest();
        return 0;
    }
    let number = hold::next_number();
    // (Asked without our lock: it takes others.)
    let own = hold::next_is_titles_own();
    let came = now_us();
    let until = state().until(number, came, own, slept);
    if until > came {
        let _zone = xiaohu_tracy::zone!("limit at the tick: the tick waits for its time");
        let _hitch = crate::hitch::Kind::ReflexSleep.enter();
        crate::frame::wait_finely(instant_for_us(until));
    }
    let now = now_us();
    state().ticked(number, now, came);
    let held = now.saturating_sub(came);
    if until > came {
        // (Not work of the processor's, as the driver's sleep is not.)
        crate::loadwatch::reflex_slept(held);
        note_paced_us(held);
    }
    held
}

/// Ticks are held, and the driver's low latency mode rests.
static RESTS: AtomicBool = AtomicBool::new(false);

#[inline]
pub(super) fn driver_rests() -> bool {
    RESTS.load(Relaxed)
}

/// The update thread, ahead of the driver's sleep: asks for its low latency mode
/// to rest or for its return, in the way of [`super::rest`]. False with the switch off.
pub(super) fn ask_driver() -> bool {
    let mode = mode();
    if mode == OFF {
        return false;
    }
    let rests = state().driver_to_rest(now_us(), mode == ALONE);
    // (The others that use the pause keep it. And a cutscene has the driver's sleep
    // back at its first tick.)
    let rests = rests
        && !feed::enabled()
        && !rest::on()
        && !crate::perf_flags::reflex_cpu_pause()
        && !hold::next_is_titles_own();
    // (Another change of the mode takes the answer away: then it is asked for again.)
    let anew = RESTS.swap(rests, Relaxed) != rests;
    if anew || (rests && PAUSE_SYNC.generation.load(Relaxed) == 0) {
        let stamp = current_mode_stamp();
        let asks = rests && stamp.active && PAUSE_SYNC.refused_gen.load(Relaxed) != stamp.generation;
        PAUSE_SYNC.generation.store(if asks { stamp.generation } else { 0 }, Relaxed);
    }
    true
}

/// The log's line, every five seconds.
pub(super) fn line() {
    if !on() {
        return;
    }
    if let Some(why) = barred() {
        tracing::info!("  limit at the tick: no tick is held: {why}");
        return;
    }
    let said = {
        let mut state = state();
        let window = std::mem::take(&mut state.window);
        state.text(&window)
    };
    if let Some(said) = said {
        tracing::info!("{said}");
    }
}

#[cfg(test)]
mod tests;
