//! `XIAOHU_FG_HOLD` (off by default): with our own frame generation the
//! game's tick waits until the card's queue has drained to a target.
//!
//! With frame generation the driver's low latency mode mostly holds no tick
//! back ([`super::band`] says why). The title then runs ahead until the
//! submitting thread stands before a full queue, and what a player presses is
//! read a good half frame too early and then waits behind 20 ms of card work.
//! Here the tick waits by our own account, which needs no driver at all: the
//! same for DLSS, FSR and MVFG, for any number of pictures, on every card.
//!
//! What is steered by is the fence behind the list that generates a frame's
//! pictures, the end of the frame's own work ([`sent`]). From the last one the
//! card reached and the time between two of them follows when the frame of the
//! coming tick will be done; the tick starts that much before it as the way
//! from a tick to that fence's sending takes, and the target. So the time is
//! set from the card's own ends each time and no error adds up: there is no
//! loop that could swing. What is learned is learned slowly, and the time a
//! tick starts ahead of its frame's end moves by half a millisecond a frame.
//!
//! The target ([`Hold::target`]) is what lies in front of the card when a
//! frame has been sent whole. By itself it is the largest of three: the share
//! of a frame [`asked_us`] says, and what the card was seen to need while the
//! title sends nothing in the middle of a frame ([`Hold::learn_need`]); what the
//! even-show pacer needs to put a
//! picture between the lists ([`pacer_needs`]); and the time until the title
//! sends the first list of the next frame, or the card would stand meanwhile.
//!
//! It is always a little less than what the queue held before the hold. What
//! waits too long need not wait at the card: with even frames on it was seen
//! that 48 of the 60 ms from a tick to its picture went by before the frame was
//! sent, and only 11 behind that. As long as frames wait on the title's side a
//! later tick shortens that way and leaves the queue as it is, so the ticks go
//! on moving back until the queue itself gives way or the card has stood once
//! ([`Hold::goal`], [`Hold::floor`]). What the queue held is taken low, as nine
//! of ten frames had it: with a goal above what it holds on average the frames
//! would wait on the title's side for good, each a little longer.
//!
//! Every microsecond the card stands with nothing to do is counted
//! ([`card_stood`]). In a frame that was held it moves the ticks forward by as
//! much; with a title that is itself the limit it ends the hold, and one that
//! always was never gets one. The hold also ends at a long frame, while no
//! pictures are generated (a loading screen), while the window cannot be seen,
//! with a frame rate limit that binds, with V-Sync once the shown pictures reach
//! what the screen follows, and where the driver sleeps by itself.
//!
//! After a card that stood the hold keeps a floor under the queue
//! ([`Hold::floor`]), and there are two rules for it (`XIAOHU_HOLD_RULE`,
//! [`Rule`]). By the old one a frame in which the title was late nails the queue
//! to what it held at that moment, which behind a long frame is just what the
//! hold came to drain, and it then sinks by 6 us a frame: in heavy scenes the
//! floor steers for half a minute and the goal does not. By the new one it
//! starts from the goal.
//!
//! With `XIAOHU_BRAIN_NEURAL` a small network says when the frame of the coming tick
//! will be done, as long as it was nearer lately than the time between two ends
//! ([`super::forecast`]). Nothing else of the hold goes by it.

use std::sync::atomic::Ordering::AcqRel;
use std::time::Duration;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D12::ID3D12Fence;
use windows::Win32::Graphics::Dxgi::IDXGISwapChain3;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::IsIconic;

use super::forecast::Forecast;
use super::*;
use crate::dlssfg::{FsrKeptTimer, FsrWaitOutcome};
use crate::host::{instant_for_us, now_us};

const OFF: u32 = 0;
/// The target follows from the frames. Any other value is a target in us.
const AUTO: u32 = 1;
/// The environment has not been read yet.
const UNREAD: u32 = u32::MAX;
static MODE: AtomicU32 = AtomicU32::new(UNREAD);

/// A target in ms that is taken.
const TARGETS_MS: std::ops::RangeInclusive<f64> = 2.0..=30.0;

fn parse(text: &str) -> Option<u32> {
    let text = xiaohu_core::switch::unquoted(text);
    if text.eq_ignore_ascii_case("auto") {
        return Some(AUTO);
    }
    if let Some(on) = xiaohu_core::switch::on_off(text) {
        return Some(if on { AUTO } else { OFF });
    }
    let ms: f64 = text.parse().ok()?;
    TARGETS_MS
        .contains(&ms)
        .then(|| (ms * 1000.0).round() as u32)
}

fn mode() -> u32 {
    match MODE.load(Relaxed) {
        UNREAD => read(),
        mode => mode,
    }
}

#[cold]
fn read() -> u32 {
    let asked = env_var("VICTORY_FG_HOLD", "XIAOHU_FG_HOLD");
    let mode = asked.as_deref().map_or(OFF, |text| {
        parse(text).unwrap_or_else(|| {
            tracing::warn!(
                "XIAOHU_FG_HOLD: {text:?} is neither on, off nor a target of 2 to 30 ms; off"
            );
            OFF
        })
    });
    match MODE.compare_exchange(UNREAD, mode, Relaxed, Relaxed) {
        Ok(_) => {
            if mode != OFF {
                let target = if mode == AUTO {
                    "by itself".to_owned()
                } else {
                    format!("{:.1} ms", f64::from(mode) / 1000.0)
                };
                tracing::info!(
                    target_ms = %target,
                    "tick hold: the game's tick waits for the card with frame generation on (XIAOHU_FG_HOLD)"
                );
                // (For what tells a cutscene or a menu from play: [`titles_own`].)
                crate::moment::want();
            }
            mode
        }
        Err(set) => set,
    }
}

/// How the floor is found, and what else goes with it (`XIAOHU_HOLD_RULE`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    /// From the lead of the moment in which the card stood. What stands teaches
    /// the target too ([`Hold::learn_need`]).
    Old = 1,
    /// From the goal, or the floor there is ([`Hold::raise`]). The target goes
    /// by the title's usual pause alone.
    New = 2,
}

/// 0: the environment has not been read yet.
static RULE: AtomicU32 = AtomicU32::new(0);

fn parse_rule(text: &str) -> Option<Rule> {
    let text = xiaohu_core::switch::unquoted(text);
    [("old", Rule::Old), ("new", Rule::New)]
        .into_iter()
        .find_map(|(word, rule)| text.eq_ignore_ascii_case(word).then_some(rule))
}

fn rule() -> Rule {
    #[cfg(test)]
    if let Some(rule) = tests::RULE_HERE.get() {
        return rule;
    }
    match RULE.load(Relaxed) {
        0 => read_rule(),
        rule if rule == Rule::New as u32 => Rule::New,
        _ => Rule::Old,
    }
}

#[cold]
fn read_rule() -> Rule {
    let asked = env_var("VICTORY_HOLD_RULE", "XIAOHU_HOLD_RULE");
    let rule = asked.as_deref().map_or(Rule::New, |text| {
        parse_rule(text).unwrap_or_else(|| {
            tracing::warn!("XIAOHU_HOLD_RULE: {text:?} is neither old nor new; new");
            Rule::New
        })
    });
    // (Whoever set it meanwhile is right.)
    match RULE.compare_exchange(0, rule as u32, Relaxed, Relaxed) {
        Err(set) if set == Rule::New as u32 => Rule::New,
        Err(_) => Rule::Old,
        Ok(_) => rule,
    }
}

/// Changes the rule while the game runs; false for a word that is none. The hold
/// then begins from nothing, as with [`ask`]: what one rule learned must not
/// steer by the other. Asked for the rule there is, it goes on as it was.
pub fn ask_rule(text: &str) -> bool {
    let Some(asked) = parse_rule(text) else {
        return false;
    };
    if rule() != asked {
        RULE.store(asked as u32, Relaxed);
        anew();
    }
    true
}

/// Changes the switch while the game runs, by the words the environment takes.
/// False for any other word.
pub fn ask(text: &str) -> bool {
    let Some(mode) = parse(text) else {
        return false;
    };
    MODE.store(mode, Relaxed);
    if mode != OFF {
        crate::moment::want();
    }
    anew();
    true
}

/// The hold begins from nothing. The frames' numbers go on ([`Chain`]): one
/// under way then is told from those that follow, and the newest the card is
/// done with is never newer than the next.
fn anew() {
    let anew = Hold::new(mode());
    STOOD.store(0, Relaxed);
    *state() = anew;
    news();
}

#[inline]
pub(crate) fn on() -> bool {
    mode() != OFF || crate::brain::may_hold()
}

/// How deep the queue is to stay, with frames of `period` us; None: no hold now.
/// The one place that says so: with the switch off the brain's answer counts
/// (`crate::brain::hold_target_us`; none while the brain is off).
fn asked_us(mode: u32, period: u64) -> Option<u64> {
    match mode {
        OFF => crate::brain::hold_target_us(),
        AUTO => Some((period * 3 / 5).clamp(LEAST_US, MOST_US)),
        us => Some(u64::from(us)),
    }
}

/// The share of a frame asked for stays between these. (What the pacer or the
/// title's own pause needs can be more: [`Hold::target`].)
///
/// From the traces of 25 Dec, frames of 17 to 25 ms. The title sends 85 of its
/// 180 lists, nothing for some 12 ms, and the rest. With 6 to 10 ms in front of
/// the card a frame took 0.2 to 0.5 ms longer than those around it and 6 to 14 %
/// of them were uneven; with 12 to 14 ms 0.0 to 0.1 ms and 1 to 7 %; above that
/// little more was gained. And less was no shorter way: once the queue is under
/// what the pause needs the frames wait on the title's side instead (65 to 72 ms
/// from tick to picture with 9 ms in the queue, 55 to 62 with 14 to 16), and it
/// stays so for seconds.
const LEAST_US: u64 = 12_000;
const MOST_US: u64 = 16_000;
/// The longest a tick is held, beside three quarters of a frame. (Not 14 ms: a
/// tick of 8.6 ms in a frame of 22.9 is held for 14 in the steady state, the
/// driver's own sleep without frame generation is 12 to 16, and a full queue
/// only drains while the hold is longer than the steady one.)
const HELD_MOST_US: u64 = 25_000;
/// Beyond this many frames the hold cannot use either prediction.
pub(super) const AHEAD: std::ops::RangeInclusive<u64> = 1..=5;
/// So long after the last tick the title or the PC stood still: this tick is not
/// held, and the hold begins anew.
const GAP_US: u64 = 250_000;
/// Frames looked at before the first hold, and after one was ended by a long
/// frame.
const LEARN: u32 = 24;
/// A tick starts at most this much later or earlier than the last one did,
/// against its frame's end. (But at once where the card stood.)
const SLEW_US: u64 = 500;
/// A tick held no more is held that much less than the one before, where the
/// game goes on: with none at all it came 13 ms after the last one, where the
/// frames around it were 22 apart, and the world moved by less than half a step.
const FADE_US: u64 = 3_000;
/// The card stood this long in a frame: more than the count's own error.
const STOOD_US: u64 = 400;
/// A stand from this long to this long says how deep the queue has to be: less
/// is the count's own error, more a stall and not the title's usual pause.
const NEED_FROM_US: u64 = 200;
const NEED_TO_US: u64 = 8_000;
/// The queue is to be this much shorter than it was without a hold, at least.
const UNDER_US: u64 = 1_000;
/// Shorter than this without a hold there is nothing to take away.
const SHORT_US: u64 = 6_000;
/// Frames in a row that would not have been held, until all is learned anew.
const UNHELD: u32 = 120;
/// As many, until a lead that is longer than the frames took ends.
const TOO_LONG: u32 = 16;
/// A longer time between two frames is a hitch or a loading screen.
const LONG_US: u64 = 60_000;
/// What the thread that sees the card's ends may need to say so.
const SEEN_US: u64 = 300;
/// How long a frame's end that is late is waited for.
const LATE_US: u64 = 4_000;
/// Kept in front of the card beyond the time the title sends nothing.
const SLACK_US: u64 = 1_000;
/// The driver holds the ticks itself where it sleeps this long on average, and
/// leaves it to us again under the second. (With frame generation and our even
/// frames it sleeps 1 to 3 ms, now and then 8 to 11: far from enough, and
/// nothing to give way to. The tick's time is one on the clock, so a sleep
/// before it shortens our wait and never adds to it.)
const DRIVER_US: u64 = 6_000;
const DRIVER_LITTLE_US: u64 = 3_500;
const RETRY_US: u64 = 2_000_000;
/// Frames held since the title was the limit, after which that no longer counts.
const SETTLED: u32 = 600;
/// So many frames after the card stood, the depth it asked for goes down by a
/// quarter of a millisecond, and again every few: a single stall of the title's
/// is not to cost delay for minutes, and 6 us a frame find a new end gently.
const QUIET: u32 = 120;
const QUIET_EVERY: u32 = 40;
const LEAST_DOWN_US: u64 = 250;
/// By the new rule it goes down by this in every frame in which the card did not
/// stand: a little faster, and at once.
const DOWN_US: u64 = 8;
/// By the new rule a stand by itself moves the floor by a quarter of it, and by
/// no more than this; one with another in the 16 frames before it by all of it,
/// and by no more than that, with a minimum for consecutive stands below.
/// (A late frame says little of the next: at most 12 % of the lateness
/// could be foreseen from the last ones.)
const ALONE_MOST_US: u64 = 1_500;
const AGAIN_MOST_US: u64 = 4_000;
const FRAMES: usize = 16;
const INTERVALS: usize = 16;
const LAST: usize = 16;
const DEPTHS: usize = 32;

/// Why the hold was let go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    /// The card stands although the ticks are not held: the title is the limit.
    Processor,
    LongFrame,
    /// No pictures are generated.
    NoFrames,
    Hidden,
    /// The driver holds the ticks itself.
    Driver,
    /// A frame rate limit or V-Sync.
    Limit,
    /// Nobody asks for one now ([`asked_us`]).
    NotAsked,
}

const WHYS: usize = 7;

/// One of the last frames, by its number.
#[derive(Clone, Copy, Debug, Default)]
struct Frame {
    number: u64,
    ticked: u64,
    /// How long its tick was held.
    held: u64,
    /// Its first work went to the card; 0: not yet, or not seen.
    started: u64,
    /// All of its work had; 0: not yet.
    sent: u64,
}

/// A time of the last frames.
#[derive(Clone, Copy, Debug, Default)]
struct Last {
    us: [u64; LAST],
    len: usize,
    at: usize,
}

impl Last {
    fn push(&mut self, us: u64) {
        self.us[self.at] = us;
        self.at = (self.at + 1) % LAST;
        self.len = (self.len + 1).min(LAST);
    }

    /// The one in the middle; 0: none yet.
    fn middle(&self) -> u64 {
        self.above(1, 2)
    }

    /// The one with so many `parts` of the `of` under it; 0: none yet.
    fn above(&self, parts: usize, of: usize) -> u64 {
        let mut sorted = self.us;
        let sorted = &mut sorted[..self.len];
        sorted.sort_unstable();
        sorted.get(self.len * parts / of).copied().unwrap_or(0)
    }
}

/// For the log's line.
#[derive(Debug, Default)]
struct Window {
    ticks: u64,
    held: u64,
    held_us: u64,
    held_most: u64,
    frames: u64,
    depth_us: u64,
    depth_least: u64,
    depth_most: u64,
    stood_us: u64,
    /// Ticks started although the frame before them was overdue at the card.
    late: u64,
    let_go: [u64; WHYS],
}

/// What kept the ticks of the last minute from being held, for a line of the
/// log: that of five seconds says how long they were held, and not why not.
#[derive(Debug, Default)]
struct Minute {
    since: u64,
    ticks: u32,
    held: u32,
    /// Asked for, but the queue is short, or what it holds is still being learned.
    short: u32,
    /// By [`Why`]; of `NotAsked` those that are not in `own`.
    not: [u32; WHYS],
    /// The title's own way, and why: each thing read (`crate::guard::note_read`),
    /// in how many ticks it was there and in how many by itself; where none was,
    /// the signs of the render thread; and shortly behind one.
    own: u32,
    read: [[u32; 2]; 32],
    signs: [u32; 32],
    behind: u32,
}

impl Minute {
    const LONG_US: u64 = 60_000_000;

    /// One tick at `now`; `under`: the hold has it; `own`: why it is the title's
    /// own, if it is (`crate::guard::why_own`).
    fn tick(&mut self, now: u64, under: bool, asked: Result<u64, Why>, own: Option<(u32, u32)>) {
        if self.ticks == 0 {
            self.since = now;
        }
        self.ticks += 1;
        if under {
            self.held += 1;
            return;
        }
        let Some((read, signs)) = own else {
            match asked {
                Ok(_) => self.short += 1,
                Err(why) => self.not[why as usize] += 1,
            }
            return;
        };
        self.own += 1;
        let on = |bits: u32| (0..32usize).filter(move |&i| bits & (1u32 << i) != 0);
        for i in on(read) {
            self.read[i][0] += 1;
            self.read[i][1] += u32::from(read.count_ones() == 1);
        }
        if read == 0 {
            for i in on(signs) {
                self.signs[i] += 1;
            }
            self.behind += u32::from(signs == 0);
        }
    }

    /// Itself, once it is over, and how long it was; then the next one begins.
    fn over(&mut self, now: u64) -> Option<(Self, u64)> {
        let long = now.saturating_sub(self.since);
        (self.ticks != 0 && long >= Self::LONG_US).then(|| (std::mem::take(self), long))
    }

    /// The line.
    fn said(&self, long: u64) -> String {
        let minute = self;
        let part = |of: u32| 100.0 * f64::from(of) / f64::from(minute.ticks);
        let mut said = format!(
            "tick hold, the last {} s: held {:.1} % of {} ticks",
            long / 1_000_000,
            part(minute.held),
            minute.ticks
        );
        if minute.own != 0 {
            said += &format!("; the game's own way {:.1} %, by:", part(minute.own));
            for (i, [all, alone]) in minute.read.iter().enumerate().filter(|(_, n)| n[0] != 0) {
                said += &format!(
                    " {} {:.1} ({:.1} alone),",
                    crate::guard::read_name(i),
                    part(*all),
                    part(*alone)
                );
            }
            for (i, n) in minute.signs.iter().enumerate().filter(|(_, n)| **n != 0) {
                said += &format!(
                    " {} as we count {:.1},",
                    crate::guard::sign::text(1 << i),
                    part(*n)
                );
            }
            said += &format!(" shortly behind one {:.1}", part(minute.behind));
        }
        for (why, n) in [
            (Why::Limit, "a frame rate limit or V-Sync"),
            (
                Why::NotAsked,
                "the queue is short enough or the brain asks for none",
            ),
            (Why::NoFrames, "nothing generated"),
            (Why::Hidden, "window hidden"),
        ]
        .map(|(why, name)| (name, minute.not[why as usize]))
        .into_iter()
        .chain([("asked for, but not begun", minute.short)])
        {
            if n != 0 {
                said += &format!("; {why} {:.1} %", part(n));
            }
        }
        said
    }
}

fn minute() -> MutexGuard<'static, Minute> {
    static MINUTE: LazyLock<Mutex<Minute>> = LazyLock::new(|| Mutex::new(Minute::default()));
    MINUTE.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Go,
    /// Wait until then and ask again.
    Until(u64),
}

/// The decision, by times in microseconds and nothing else.
#[derive(Debug)]
struct Hold {
    rule: Rule,
    /// The target is exactly what was asked for, not at least that.
    given: bool,
    /// The target asked for ([`asked_us`]).
    asked_us: u64,
    /// The least the even-show pacer's lists need ([`pacer_needs`]); 0: nothing.
    pacer_us: u64,
    frames: [Frame; FRAMES],
    /// The newest frame the card is done with, and when it was.
    landed: Option<(u64, u64)>,
    last_sent: u64,
    /// When the last tick came.
    came: u64,
    intervals: [u64; INTERVALS],
    intervals_len: usize,
    intervals_at: usize,
    /// Learned: from one frame's end at the card to the next; from a tick to
    /// its frame sent whole; from its first list to the last; what was left in
    /// front of the card then.
    period: u64,
    way: u64,
    span: u64,
    depth: u64,
    /// The last three as the frames had them.
    ways: Last,
    spans: Last,
    lately: Last,
    /// A tick starts this long before its frame's end at the card; 0: when the
    /// title likes.
    lead: u64,
    /// How long the last tick was held, and how long the next one is although
    /// the hold has ended ([`FADE_US`]).
    held: u64,
    fading: u64,
    /// With less than this in front of the card it has stood, when a frame took
    /// `least_way` from its tick until it was sent; 0: it has not ([`Hold::floor`]).
    least: u64,
    least_way: u64,
    /// The last frames' depths, and what the queue holds by itself: nine of ten
    /// of them had more. With a hold as it was before.
    depths: [u64; DEPTHS],
    depths_len: usize,
    depths_at: usize,
    base: u64,
    /// The newest frame the card is done with and that was seen whole, and what
    /// was in front of the card when it had been sent.
    newest: (u64, u64),
    /// Each time the card stood: what would have kept it going ([`Self::learn_need`]),
    /// and what does for three of four of them; 0: not known.
    needs: Last,
    need: u64,
    unheld: u32,
    seen: u32,
    /// The last frames in which the card stood, a bit each.
    stood: u32,
    since_stood: u32,
    /// When `least` was raised: frames ticked before it say nothing new.
    changed: u64,
    /// The driver's sleep before a tick, smoothed.
    driver: u64,
    blocked: bool,
    /// Until then no hold, as the title was the limit at `ended`, or the driver
    /// held the ticks: `exits` times without [`SETTLED`] held frames between.
    retry: u64,
    ended: u64,
    exits: u32,
    active: u32,
    window: Window,
    /// The network's say in when a frame will be done; `None`: turned off.
    forecast: Option<Box<Forecast>>,
}

/// `have` moved an eighth of the way to `new`, a stray value counting as 4 ms off.
fn follow(have: u64, new: u64) -> u64 {
    if have == 0 {
        return new;
    }
    let new = new.clamp(have.saturating_sub(4_000), have + 4_000);
    (have * 7 + new) / 8
}

impl Hold {
    fn new(mode: u32) -> Self {
        Self {
            rule: rule(),
            given: !matches!(mode, OFF | AUTO),
            asked_us: 0,
            pacer_us: 0,
            frames: [Frame::default(); FRAMES],
            landed: None,
            last_sent: 0,
            came: 0,
            intervals: [0; INTERVALS],
            intervals_len: 0,
            intervals_at: 0,
            period: 0,
            way: 0,
            span: 0,
            depth: 0,
            ways: Last::default(),
            spans: Last::default(),
            lately: Last::default(),
            lead: 0,
            held: 0,
            fading: 0,
            least: 0,
            least_way: 0,
            depths: [0; DEPTHS],
            depths_len: 0,
            depths_at: 0,
            base: 0,
            newest: (0, 0),
            needs: Last::default(),
            need: 0,
            unheld: 0,
            seen: 0,
            stood: 0,
            since_stood: 0,
            changed: 0,
            driver: 0,
            blocked: false,
            retry: 0,
            ended: 0,
            exits: 0,
            active: 0,
            window: Window::default(),
            forecast: None,
        }
    }

    /// Prepare the network outside the lock shared with submission and fence waits.
    fn prepare_forecast() -> Option<Box<Forecast>> {
        match Forecast::new() {
            Ok(forecast) => {
                tracing::info!("neural forecast: ready; it has to be the better one before the hold goes by it");
                Some(Box::new(forecast))
            }
            Err(why) => {
                tracing::warn!("neural forecast: its file is no use ({why}); off");
                crate::brain::ask_neural(false);
                None
            }
        }
    }

    fn forecasts(&mut self, wanted: bool, ready: Option<Box<Forecast>>) {
        if wanted != self.forecast.is_some() {
            self.forecast = if wanted { ready } else { None };
        }
    }

    /// When the card will be done with frame `number`, `ahead` after the one it was
    /// done with at `at`.
    fn ends(&mut self, number: u64, at: u64, ahead: u64) -> u64 {
        self.forecast
            .as_mut()
            .and_then(|forecast| forecast.use_end(number))
            .unwrap_or(at + ahead * self.period)
    }

    /// The card work to be left when a frame has been sent whole.
    fn target(&self) -> u64 {
        if self.given {
            return self.asked_us;
        }
        let pacer = if self.pacer_us == 0 {
            0
        } else {
            self.pacer_us + 1_500
        };
        // Both are needed whole: with 14 ms in front of it and 22 until the
        // next frame's first list (30 frames a second) the card stands for 8.
        let quiet = if self.span == 0 {
            0
        } else {
            (self.period.saturating_sub(self.span) + SLACK_US).min(self.period)
        };
        // (Never so much that nothing is left to hold back.)
        // (By the new rule not at all: it is learned from frames in which the
        // title was late, and not from its usual pause, which `quiet` has.)
        let need = if self.need == 0 || self.rule == Rule::New {
            0
        } else {
            (self.need + SLACK_US).min(self.period * 3 / 4)
        };
        self.asked_us.max(pacer).max(quiet).max(need)
    }

    /// The target, or less where the queue never held so much.
    fn goal(&self) -> u64 {
        self.target().min(self.base.saturating_sub(UNDER_US))
    }

    /// The least lead: with a shorter one the card has stood. It goes along when
    /// the title gets faster. When the title gets slower it does not: the frames
    /// then wait on its side, and a lead that grew with that would let them wait
    /// longer still.
    fn floor(&self) -> u64 {
        if self.least == 0 {
            0
        } else {
            self.least + self.way.min(self.least_way)
        }
    }

    /// The queue the floor keeps, to be read beside the goal; 0: there is none.
    fn floor_us(&self) -> u64 {
        self.floor().saturating_sub(self.way)
    }

    /// No hold, and nothing kept of what was learned with it: what comes behind a
    /// hitch, a load or a menu can be another scene, and the depths of the queue
    /// it had drained would pass for what the queue holds by itself, a little
    /// less after each time.
    fn forget(&mut self) {
        self.lead = 0;
        self.least = 0;
        self.base = 0;
        (self.depths_len, self.depths_at) = (0, 0);
    }

    fn let_go(&mut self, why: Why, now: u64) {
        // A menu can open while a tick waits, after arrive checked the switch.
        if matches!(why, Why::NotAsked | Why::Hidden | Why::Limit)
            && let Some(forecast) = &mut self.forecast
        {
            forecast.rests();
        }
        self.unheld = 0;
        // (Behind a hitch or a load there is no even step to keep, and a cutscene
        // or a menu is the title's own at once.)
        let fades = matches!(why, Why::Processor | Why::Limit | Why::Driver);
        if self.lead == 0 {
            if !fades {
                self.fading = 0;
            }
            return;
        }
        self.forget();
        self.fading = if fades {
            self.held.min(HELD_MOST_US).saturating_sub(FADE_US)
        } else {
            0
        };
        self.window.let_go[why as usize] += 1;
        if matches!(why, Why::Processor | Why::Driver) {
            // Not back at once, and later each time. (A hitch, a menu or a
            // cutscene says nothing about that: the frames held go on counting.)
            self.active = 0;
            self.ended = now;
            self.retry = now + (RETRY_US << self.exits.min(4));
            self.exits += 1;
        }
    }

    fn frame(&mut self, number: u64) -> Option<&mut Frame> {
        let frame = &mut self.frames[(number % FRAMES as u64) as usize];
        (frame.number == number && number != 0).then_some(frame)
    }

    /// The title is about to tick; `slept`: the driver's sleep just before;
    /// `asked`: the target, or why there is to be no hold.
    fn arrive(&mut self, now: u64, slept: u64, asked: Result<u64, Why>) {
        let came = std::mem::replace(&mut self.came, now);
        if came != 0 && now.saturating_sub(came) > GAP_US {
            self.let_go(Why::LongFrame, now);
            self.fading = 0;
            self.seen = 0;
        }
        self.driver = (self.driver * 7 + slept) / 8;
        self.blocked = asked.is_err();
        match asked {
            Ok(us) => self.asked_us = us,
            Err(why) => {
                // Frame generation is off, which no hitch says here ([`asked_now`]).
                if matches!(why, Why::NoFrames)
                    && let Some(forecast) = &mut self.forecast
                {
                    forecast.rests();
                }
                return self.let_go(why, now);
            }
        }
        if self.last_sent != 0 && self.quiet(self.last_sent, now) {
            self.let_go(Why::NoFrames, now);
            self.seen = 0;
        } else if self.driver >= DRIVER_US {
            self.let_go(Why::Driver, now);
        }
    }

    /// From `last` to `now` is too long for two frames of play.
    fn quiet(&self, last: u64, now: u64) -> bool {
        now.saturating_sub(last) > LONG_US.max(self.period * 5 / 2)
    }

    /// What the tick of frame `number` does at `now`, having come at `arrived`.
    fn step(&mut self, now: u64, number: u64, arrived: u64) -> Step {
        if !self.blocked
            && let Some(forecast) = &mut self.forecast
        {
            forecast.look(number, now, self.period);
        }
        if self.lead == 0 {
            // A late wake can make the preceding tick look held longer
            // than requested. Never ask for that much on the next tick.
            let most = if self.period == 0 { HELD_MOST_US } else { HELD_MOST_US.min(self.period * 3 / 4) };
            let until = arrived + self.fading.min(most);
            return if now < until {
                Step::Until(until)
            } else {
                Step::Go
            };
        }
        let Some((landed, at)) = self.landed else {
            return Step::Go;
        };
        let ahead = number.saturating_sub(landed);
        if !AHEAD.contains(&ahead) {
            return Step::Go;
        }
        let due = self.ends(number, at, ahead).saturating_sub(self.lead);
        let next = at + self.period;
        let mut until = due;
        if due > next {
            // Another frame ends before that, and the time is taken from its end.
            if now < next + SEEN_US {
                until = next + SEEN_US;
            } else if now < next + LATE_US {
                until = (now + 1_000).min(next + LATE_US);
            } else {
                self.window.late += 1;
                return Step::Go;
            }
        }
        // Never longer than that, whatever the sums say.
        let until = until.min(arrived + (self.period * 3 / 4).min(HELD_MOST_US));
        if now < until {
            Step::Until(until)
        } else {
            Step::Go
        }
    }

    /// The tick of frame `number` starts now.
    fn ticked(&mut self, number: u64, now: u64, arrived: u64) {
        let under = self.lead != 0;
        let held = if under || self.fading != 0 {
            now.saturating_sub(arrived)
        } else {
            0
        };
        // (The PC can have slept meanwhile, or the thread been left out: what the
        // next ticks fade from is a hold of ours, not that.)
        self.held = held.min(HELD_MOST_US);
        self.fading = if under {
            0
        } else {
            self.fading.saturating_sub(FADE_US)
        };
        self.frames[(number % FRAMES as u64) as usize] = Frame {
            number,
            ticked: now,
            held,
            started: 0,
            sent: 0,
        };
        if let Some(forecast) = &mut self.forecast {
            let (landed, at) = self.landed.unwrap_or_default();
            let ahead = number.saturating_sub(landed);
            forecast.ticked(number, now, landed, at.saturating_add(ahead.saturating_mul(self.period)));
        }
        self.active = self.active.saturating_add(u32::from(under));
        self.window.ticks += 1;
        self.window.held += u64::from(under);
        self.window.held_us += held;
        self.window.held_most = self.window.held_most.max(held);
    }

    /// The first work of frame `number` goes to the card.
    fn started(&mut self, number: u64, now: u64) {
        if let Some(frame) = self.frame(number)
            && frame.started == 0
        {
            frame.started = now;
        }
    }

    /// All of frame `number` has gone to the card, which stood for `stood`
    /// since the frame before.
    fn sent(&mut self, number: u64, now: u64, stood: u64) {
        // (Behind a menu, a load or with no pictures generated that is the sum of
        // all of it, and says nothing of this frame.)
        let last = std::mem::replace(&mut self.last_sent, now);
        let stood = if last == 0 || self.quiet(last, now) {
            0
        } else {
            stood
        };
        self.window.stood_us += stood;
        let Some(frame) = self.frame(number) else {
            return;
        };
        frame.sent = now;
        let (ticked, held) = (frame.ticked, frame.held);
        self.learn_need(number, stood);
        let before = self.stood & 0xFFFF;
        self.stood = (self.stood << 1) | u32::from(stood >= STOOD_US);
        if stood < STOOD_US {
            self.since_stood += 1;
            if self.since_stood >= QUIET {
                self.since_stood -= QUIET_EVERY;
                if self.rule == Rule::Old {
                    self.least = self.least.saturating_sub(LEAST_DOWN_US);
                }
            }
            if self.rule == Rule::New {
                self.least = self.least.saturating_sub(DOWN_US);
            }
            return;
        }
        self.since_stood = 0;
        if self.lead == 0 {
            return;
        }
        if held >= 300 && ticked >= self.changed {
            match self.rule {
                Rule::Old => {
                    // So much earlier the tick had to be, and no more.
                    let more = stood.clamp(500, 4_000);
                    self.lead += more;
                    self.least = self.lead.saturating_sub(self.way);
                    self.least_way = self.way;
                }
                Rule::New => self.raise(stood, before),
            }
            self.changed = now;
        }
        // In a row: two, or three by the new rule, which has more of the short ones.
        let row = match self.rule {
            Rule::Old => 0b11,
            Rule::New => 0b111,
        };
        if (self.stood & row == row && stood >= 2_000) || (self.stood & 0xFFFF).count_ones() >= 8 {
            self.let_go(Why::Processor, now);
        }
    }

    /// The new rule's answer to a card that stood for `stood` in a frame that was
    /// held; `before`: a bit for each of the previous 16 frames, newest first.
    ///
    /// The floor goes up from the goal or from where it is, never from the lead of
    /// the moment: that can still be on its way down from a full queue. The lead
    /// goes up at once by as much, but not beyond the floor.
    fn raise(&mut self, stood: u64, before: u32) {
        let up = if before == 0 {
            (stood / 4).min(ALONE_MOST_US)
        } else if before & 1 != 0 && self.least != 0 && self.way < self.least_way {
            // The card stood again as the tick-to-send time fell, taking
            // the floor with it. Cover one more step down and leave the
            // usual slack, or eight short stands can end the hold.
            stood.clamp(SLEW_US + SLACK_US, AGAIN_MOST_US)
        } else {
            stood.min(AGAIN_MOST_US)
        };
        self.least = self.goal().max(self.floor_us()) + up;
        self.least_way = self.way;
        self.lead = self.lead.max((self.lead + up).min(self.way + self.least));
    }

    /// The card is done with frame `number`.
    fn landed(&mut self, number: u64, at: u64) {
        let before = self.landed;
        if before.is_some_and(|(newest, _)| number <= newest) {
            return;
        }
        self.landed = Some((number, at));
        if let Some(forecast) = &mut self.forecast {
            forecast.landed(number, at);
        }
        let Some(frame) = self
            .frame(number)
            .map(|frame| *frame)
            .filter(|frame| frame.sent != 0)
        else {
            return;
        };
        let depth = at.saturating_sub(frame.sent);
        self.newest = (number, depth);
        let first = self.window.frames == 0;
        self.window.frames += 1;
        self.window.depth_us += depth;
        self.window.depth_least = if first {
            depth
        } else {
            self.window.depth_least.min(depth)
        };
        self.window.depth_most = self.window.depth_most.max(depth);
        let Some((_, last_at)) = before.filter(|&(last, _)| last + 1 == number) else {
            self.seen = 0;
            return;
        };
        let interval = at.saturating_sub(last_at);
        if interval > LONG_US.max(self.period * 2) {
            self.let_go(Why::LongFrame, at);
            self.seen = 0;
            return;
        }
        self.learn_period(interval);
        let way = frame.sent.saturating_sub(frame.ticked);
        self.ways.push(way);
        self.lately.push(depth);
        self.way = follow(self.way, way);
        self.depth = follow(self.depth, depth);
        self.learn_base(depth);
        if frame.started != 0 {
            let span = frame.sent.saturating_sub(frame.started);
            self.spans.push(span);
            self.span = follow(self.span, span);
        }
        if self.lead == 0 {
            // Behind a load the way is at 300 ms, from the frames that waited
            // for the world, and would come down by half a millisecond a frame.
            // With such a lead every tick is late: no hold for 5 to 12 s.
            self.way = self.way.min(self.ways.middle());
            self.depth = self.depth.min(self.lately.middle());
            self.span = self.span.min(self.spans.middle());
        }
        self.seen = self.seen.saturating_add(1);
        let want = (self.way + self.goal()).max(self.floor());
        if self.lead != 0 {
            self.lead = want.clamp(self.lead.saturating_sub(SLEW_US), self.lead + SLEW_US);
            if self.active >= SETTLED {
                self.exits = 0;
            }
            self.unheld = if frame.held < 300 { self.unheld + 1 } else { 0 };
            let took = self.ways.middle() + self.lately.middle();
            if self.unheld >= TOO_LONG && self.lead > took + self.period / 2 {
                // The same where frames that waited were still under way when it began.
                self.way = self.ways.middle();
                self.depth = self.lately.middle();
                self.lead = took;
                self.unheld = 0;
            } else if self.unheld >= UNHELD {
                // What was learned holds no more (another scene, another setting).
                self.forget();
                self.seen = 0;
                self.unheld = 0;
            }
            return;
        }
        if self.stood == 0 && self.depth * 10 >= self.period * 8 {
            // A whole frame's work in front of a card that has not stood for 32
            // frames: the card is the limit now, whatever it was before. (In a
            // heavy place the queue was 1.0 of a frame deep, in a light one 0.5.)
            self.retry = self.retry.min(self.ended + RETRY_US);
        }
        if self.seen >= LEARN
            && self.depths_len >= LEARN as usize
            && !self.blocked
            && at >= self.retry
            && self.stood.count_ones() <= 1
            && self.driver < DRIVER_LITTLE_US
            && self.depth >= SHORT_US + UNDER_US
            // A queue that is short by itself is left alone unless the card has not
            // stood for some seconds: the title is at its limit there, and a hold
            // would end again after a few stands.
            && (self.depth >= self.target() || self.since_stood >= QUIET - QUIET_EVERY)
        {
            // From how it is without a hold.
            self.lead = want.max(self.way + self.depth);
        }
    }

    /// The card stood for `stood` before frame `number` had been sent whole: with
    /// so much more in front of it when the frame before had been, it would not
    /// have. That is the pause in the middle of the title's sending, less the
    /// work it sends of a frame before that.
    fn learn_need(&mut self, number: u64, stood: u64) {
        let (newest, depth) = self.newest;
        if newest + 1 == number && (NEED_FROM_US..NEED_TO_US).contains(&stood) {
            self.needs.push(depth + stood);
            if self.needs.len >= 4 {
                self.need = self.needs.above(3, 4);
            }
        }
    }

    fn learn_base(&mut self, depth: u64) {
        self.depths[self.depths_at] = depth;
        self.depths_at = (self.depths_at + 1) % DEPTHS;
        self.depths_len = (self.depths_len + 1).min(DEPTHS);
        let mut sorted = self.depths;
        let sorted = &mut sorted[..self.depths_len];
        sorted.sort_unstable();
        // (Not with a hold: while it has not drained the queue yet, a few deeper
        // frames would put the goal above what the queue holds on average.)
        if self.lead == 0 {
            self.base = sorted[self.depths_len / 10];
        }
    }

    fn learn_period(&mut self, interval: u64) {
        self.intervals[self.intervals_at] = interval;
        self.intervals_at = (self.intervals_at + 1) % INTERVALS;
        self.intervals_len = (self.intervals_len + 1).min(INTERVALS);
        let mut sorted = self.intervals;
        let sorted = &mut sorted[..self.intervals_len];
        sorted.sort_unstable();
        let middle = sorted[self.intervals_len / 2];
        self.period = if self.period == 0 {
            middle
        } else {
            (self.period * 7 + interval.clamp(middle * 4 / 5, middle * 5 / 4)) / 8
        };
    }
}

/// The frames' numbers from the tick to the present, by the places Reflex's
/// numbers go through (see the parent's text), whether or not Reflex runs.
///
/// They are counted with the hold off too, and never from the start again. A
/// hold turned on while the title runs would otherwise not know how many
/// frames are under way: each would carry the number of a later one as long
/// as the render thread is ahead of the submitting one, which behind a full
/// queue is always.
#[derive(Debug)]
struct Chain {
    /// The frame the tick under way builds, and whether it has.
    tick: u64,
    flipped: bool,
    built: u64,
    posted: VecDeque<u64>,
    submitting: u64,
}

impl Chain {
    const fn new() -> Self {
        Self {
            tick: 1,
            flipped: false,
            built: 0,
            posted: VecDeque::new(),
            submitting: 0,
        }
    }

    /// A tick that built nothing leaves its number to the next.
    fn tick(&mut self) -> u64 {
        self.tick += u64::from(std::mem::take(&mut self.flipped));
        self.tick
    }

    fn built(&mut self) {
        if !std::mem::replace(&mut self.flipped, true) {
            self.built = self.tick;
        }
    }

    fn posted(&mut self, token: u64) {
        let built = std::mem::take(&mut self.built);
        if token == 0 {
            self.posted.push_back(built);
            if self.posted.len() > POSTED {
                self.posted.pop_front();
            }
        }
    }

    fn submit_begins(&mut self) {
        self.submitting = self.posted.pop_front().unwrap_or(0);
    }
}

/// Never held while anything else is locked or waited for.
fn chain() -> MutexGuard<'static, Chain> {
    static CHAIN: Mutex<Chain> = Mutex::new(Chain::new());
    CHAIN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The number of the frame whose tick comes next, for [`super::start`].
pub(super) fn next_number() -> u64 {
    chain().tick()
}

/// The number of the frame the submit thread is in; 0: not known.
pub(super) fn submitting() -> u64 {
    chain().submitting
}

/// What the even-show pacer asks for ([`pacer_needs`]); 0: it does not run.
pub(super) fn pictures_need() -> u64 {
    PACER.load(Relaxed)
}

/// Whether that tick is the title's own ([`titles_own`]).
pub(super) fn next_is_titles_own() -> bool {
    titles_own()
}

/// Never held while anything else is locked or waited for.
fn state() -> MutexGuard<'static, Hold> {
    static STATE: LazyLock<Mutex<Hold>> = LazyLock::new(|| Mutex::new(Hold::new(mode())));
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The submit thread is in a frame whose first work has not gone out.
static UNSTARTED: AtomicBool = AtomicBool::new(false);
static STOOD: AtomicU64 = AtomicU64::new(0);
/// Count only within one submission. A frame without generated pictures may
/// never reach sent(), so the next frame must start from zero either way.
#[derive(Default)]
struct Lists {
    counting: AtomicBool,
    total: AtomicU32,
}

impl Lists {
    fn begin(&self, wanted: bool) {
        if wanted {
            self.total.store(0, Relaxed);
        }
        if self.counting.load(Relaxed) != wanted {
            self.counting.store(wanted, Release);
        }
    }

    #[inline]
    fn add(&self, lists: usize) {
        if self.counting.load(Acquire) {
            self.total.fetch_add(lists as u32, Relaxed);
        }
    }

    fn count(&self) -> u32 {
        if self.counting.load(Acquire) {
            self.total.load(Relaxed)
        } else {
            0
        }
    }
}

static LISTS: Lists = Lists {
    counting: AtomicBool::new(false),
    total: AtomicU32::new(0),
};

fn wants_forecast() -> bool {
    crate::brain::neural() && crate::dlssfg::generated_each() != 0
}

static PACER: AtomicU64 = AtomicU64::new(0);
static HIDDEN: AtomicBool = AtomicBool::new(false);
/// The rate of the window's screen, as `f32` bits; 0: not known. Kept while
/// pictures wait for the screen ([`waits_for_screen`]).
static SCREEN_HZ: AtomicU32 = AtomicU32::new(0);

/// The update thread flips the frame heaps ([`super::frame_built`]).
pub(super) fn frame_built() {
    chain().built();
}

/// The render thread posts a frame ([`super::frame_posted`]).
pub(super) fn frame_posted(token: u64) {
    chain().posted(token);
}

/// The submit thread begins a frame ([`super::submit_begin`]).
pub(super) fn submit_begin() {
    chain().submit_begins();
    let enabled = on();
    LISTS.begin(enabled && wants_forecast());
    if enabled {
        UNSTARTED.store(true, Release);
    }
}

/// Work of a frame goes to the card, maybe its first ([`super::submit_started`]).
#[inline]
pub(super) fn submit_started() {
    if on() && UNSTARTED.load(Relaxed) && UNSTARTED.swap(false, AcqRel) {
        let now = now_us();
        let number = chain().submitting;
        state().started(number, now);
    }
}

/// The card stood for `us` with nothing sent to it by us (the card's clock).
#[inline]
pub(crate) fn card_stood(us: u64) {
    if on() {
        STOOD.fetch_add(us, Relaxed);
    }
}

/// The submitting thread has sent `lists` of the title's command lists.
#[inline]
pub(crate) fn lists_sent(lists: usize) {
    LISTS.add(lists);
}

/// For the brain's line in the log: who says when the card will be done, and how far
/// each was off. (Only asked with the network on.)
pub(crate) fn forecast_says() -> String {
    let mut hold = state();
    match &mut hold.forecast {
        Some(forecast) => forecast.says(),
        None => "none (no hold runs)".to_owned(),
    }
}

/// What the even-show pacer needs in front of the card at a frame's end to put
/// pictures between the title's lists; 0: it does not run.
#[inline]
pub(crate) fn pacer_needs(us: u64) {
    PACER.store(us, Relaxed);
    if us == 0 && crate::dlssfg::generated_each() == 0 {
        news();
    }
}

/// After a present that gave `result`: whether anybody can see the window, and
/// what its screen follows.
pub(crate) fn window_shown(swap_chain: &IDXGISwapChain3, result: windows::core::HRESULT) {
    if on() {
        // SAFETY: a live swap chain and a plain query of its window.
        let window = unsafe { swap_chain.GetHwnd() }.ok();
        // SAFETY: a plain query; a window that is gone is not minimized.
        let minimized = window.is_some_and(|window| unsafe { IsIconic(window) }.as_bool());
        HIDDEN.store(minimized || crate::dxgi::is_occluded_hr(result), Relaxed);
        if waits_for_screen() {
            // (Asked of Windows once, and again when the window or the screen changes.)
            let hz = window
                .and_then(|window| crate::outputrate::monitor_refresh(window.0 as usize))
                .map_or(0.0, |rate| rate.num as f32 / rate.den.max(1) as f32);
            SCREEN_HZ.store(hz.to_bits(), Relaxed);
        }
    }
}

/// No picture is shown before the screen is ready for it: V-Sync, or Windows
/// gives no tearing.
fn waits_for_screen() -> bool {
    crate::dxgi::vsync_requested() || crate::dxgi::present_tearing_refused()
}

/// Whether frames of `period` us with `pictures` shown for each reach what a
/// screen of `hz` (0: not known) follows one by one: less than its own rate,
/// where the driver holds them with a variable refresh rate. Under that V-Sync
/// holds nobody up. With a hold under way a little less counts, as in
/// [`cap_binds`].
fn screen_binds(hz: f64, pictures: u32, period: u64, held: bool) -> bool {
    if hz <= 0.0 || period == 0 {
        return true;
    }
    let least_us = f64::from(pictures) * 1e6 / crate::dlssfg::screen_follows(hz);
    least_us * if held { 1.02 } else { 1.05 } >= period as f64
}

/// Whether a limit of `cap` us a frame is what the frames keep to. With a hold
/// under way a little less counts, so that it does not come and go.
fn cap_binds(cap: Option<u64>, period: u64, held: bool) -> bool {
    let part = if held { 102 } else { 110 };
    cap.is_some_and(|cap| cap != 0 && (period == 0 || cap * part / 100 >= period))
}

/// Whether the tick is the title's own: a cutscene, a menu, the map, Photo Mode,
/// a load, our menu. By the last tick's signs, whoever asks for the hold; our
/// menu can have come since.
fn titles_own() -> bool {
    crate::overlay::middle_shown() || crate::guard::own_way_before_tick()
}

/// The target now, or why there is none.
fn asked_now(period: u64, held: bool) -> Result<u64, Why> {
    if crate::dlssfg::generated_each() == 0 {
        return Err(Why::NoFrames);
    }
    let asked = asked_us(mode(), period)
        .filter(|_| !titles_own())
        .ok_or(Why::NotAsked)?;
    if HIDDEN.load(Relaxed) {
        return Err(Why::Hidden);
    }
    let cap = crate::frame::active_cap_interval()
        .max(crate::frame::fps_cap_interval())
        .map(|cap| cap.as_micros() as u64);
    let limited = cap_binds(cap, period, held)
        || (waits_for_screen()
            && screen_binds(
                f64::from(f32::from_bits(SCREEN_HZ.load(Relaxed))),
                crate::dlssfg::generated_each() + 1,
                period,
                held,
            ))
        || crate::perf_flags::vsync_divisor_hold()
        || crate::frame::adaptive_holding()
        // Without the card's clock nobody would say that it stands. With a queue
        // of its own for the presents it says so falsely: the pictures are made
        // there, where it does not look, while the graphics queue waits.
        || !crate::host::card_clock_watched()
        || crate::presentq::asked();
    if limited { Err(Why::Limit) } else { Ok(asked) }
}

/// The timer a waiting tick sleeps on, and the event that wakes it. Nothing
/// before the first wait, or where Windows gives none.
static WAKE: OnceLock<Option<FsrKeptTimer>> = OnceLock::new();
/// The last part of a wait is spun, as in `crate::frame::wait_finely`.
const SPUN: Duration = Duration::from_micros(600);

/// What a waiting tick goes by has changed: the card is done with a frame, the
/// card stood, the switch was moved, or the brain asks for no hold any more. The tick asks [`Hold::step`] again. (With
/// none waiting the next wait ends at once and is asked for again.)
pub(crate) fn news() {
    if let Some(Some(timer)) = WAKE.get() {
        timer.wake();
    }
}

/// Waits until `at` or until there is [`news`]: a card that is done with a
/// frame much earlier than the ones before would else stand until `at`.
fn wait_or_news(at: u64) {
    let at = instant_for_us(at);
    if let Some(timer) = WAKE.get_or_init(FsrKeptTimer::new)
        && let Some(slept) = at.checked_sub(SPUN)
        && timer.wait_until(slept) == FsrWaitOutcome::Interrupted
    {
        return;
    }
    crate::frame::wait_finely(at);
}

/// When a tick that came at `arrived` starts at the latest, whatever the sums
/// say; `None`: that is now. By the clock, so a wait the PC slept through is over.
fn latest(arrived: u64, now: u64) -> Option<u64> {
    let end = arrived.saturating_add(HELD_MOST_US);
    (arrived..end).contains(&now).then_some(end)
}

/// The update thread, right before a game tick and behind the driver's sleep
/// of `slept` us: returns when the tick is to start, with how long it was held (us).
pub(super) fn before_tick(slept: u64) -> u64 {
    static RAN: AtomicBool = AtomicBool::new(false);
    let number = chain().tick();
    if !on() {
        // Turned off, by the switch or by the brain: nothing learned before
        // counts when it is turned on again.
        if RAN.load(Relaxed) && RAN.swap(false, Relaxed) {
            anew();
        }
        return 0;
    }
    RAN.store(true, Relaxed);
    let neural = wants_forecast();
    let arrived = now_us();
    let (period, held, loaded) = {
        let hold = state();
        (hold.period, hold.lead != 0, hold.forecast.is_some())
    };
    // (Asked without our lock: it takes others.)
    let mut asked = asked_now(period, held);
    let ready = if neural && !loaded && asked.is_ok() {
        Hold::prepare_forecast()
    } else {
        None
    };
    {
        let mut hold = state();
        hold.forecasts(neural, ready);
        if let Some(forecast) = &mut hold.forecast {
            forecast.renders_at(crate::tick_trace::size());
        }
        hold.pacer_us = PACER.load(Relaxed);
        hold.arrive(arrived, slept, asked);
    }
    loop {
        let now = now_us();
        let Some(latest) = latest(arrived, now) else {
            break;
        };
        if crate::dlssfg::generated_each() == 0 {
            let mut hold = state();
            hold.let_go(Why::NoFrames, now);
            // (Not in `let_go`: a hitch comes there with the same reason, and
            // what the network has shown of itself outlives that.)
            if let Some(forecast) = &mut hold.forecast {
                forecast.rests();
            }
            asked = Err(Why::NoFrames);
            break;
        } else if titles_own() || asked_us(mode(), period).is_none() {
            // Since it began to wait.
            state().let_go(Why::NotAsked, now);
            asked = Err(Why::NotAsked);
            break;
        }
        let step = state().step(now, number, arrived);
        match step {
            Step::Go => break,
            Step::Until(at) => {
                let _zone = xiaohu_tracy::zone!("tick hold: the tick waits for the card");
                let _hitch = crate::hitch::Kind::ReflexSleep.enter();
                wait_or_news(at.min(latest));
            }
        }
    }
    let now = now_us();
    let (held, under) = {
        let mut hold = state();
        let under = hold.lead != 0;
        let held = under || hold.fading != 0;
        hold.ticked(number, now, arrived);
        (held, under)
    };
    let own = (asked == Err(Why::NotAsked) && titles_own()).then(crate::guard::why_own);
    minute().tick(now, under, asked, own);
    if held {
        // (Not work of the processor's, as the driver's sleep is not.)
        crate::loadwatch::reflex_slept(now - arrived);
        now - arrived
    } else {
        0
    }
}

/// A frame's end that the card has not reached yet.
struct Landing {
    fence: ID3D12Fence,
    value: u64,
    number: u64,
    /// When it was sent ([`now_us`]).
    sent: u64,
}

// SAFETY: a fence is free-threaded, the rest are numbers.
unsafe impl Send for Landing {}

struct Landings {
    waiting: Mutex<VecDeque<Landing>>,
    more: Condvar,
}

static LANDINGS: Landings = Landings {
    waiting: Mutex::new(VecDeque::new()),
    more: Condvar::new(),
};

/// The submit thread, at a present with frame generation: the list that makes
/// the frame's pictures has gone to the card, with `value` on `fence` behind it.
/// Nothing of the frame but the showing comes after it.
pub(crate) fn sent(fence: &ID3D12Fence, value: u64) {
    if !on() {
        // Nobody waits for the frame's end then: the relay sees it.
        let (started, finished) = crate::host::submissions();
        crate::freeze::frame_sent(started, finished);
        return;
    }
    let stood = STOOD.swap(0, Relaxed);
    let number = std::mem::take(&mut chain().submitting);
    let sent_at = now_us();
    {
        let mut hold = state();
        let now = now_us();
        hold.sent(number, now, stood);
        if let Some(forecast) = &mut hold.forecast {
            forecast.sent(number, now, LISTS.count());
        }
    }
    if stood >= STOOD_US {
        news();
    }
    if number == 0 {
        return;
    }
    static WATCH: std::sync::Once = std::sync::Once::new();
    WATCH.call_once(|| {
        let thread = std::thread::Builder::new().name("xiaohu-tick-hold".into());
        if let Err(error) = thread.spawn(watch_landings) {
            tracing::warn!(%error, "tick hold: no thread to watch the card; no tick is held");
        }
    });
    let mut waiting = LANDINGS
        .waiting
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if waiting.len() >= FRAMES {
        waiting.pop_front();
    }
    waiting.push_back(Landing {
        fence: fence.clone(),
        value,
        number,
        sent: sent_at,
    });
    drop(waiting);
    LANDINGS.more.notify_one();
}

fn watch_landings() {
    xiaohu_core::threads::stand_with_light_threads();
    xiaohu_core::threads::promote_critical_thread(xiaohu_core::threads::CriticalTier::FrameCore);
    // SAFETY: a plain event of our own, which lives as long as the thread.
    let event = match unsafe { CreateEventW(None, false, false, None) } {
        Ok(event) => event,
        Err(error) => {
            tracing::warn!(%error, "tick hold: no event to wait for the card with; no tick is held");
            return;
        }
    };
    loop {
        let landing = {
            let mut waiting = LANDINGS
                .waiting
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            loop {
                if let Some(landing) = waiting.pop_front() {
                    break landing;
                }
                waiting = LANDINGS
                    .more
                    .wait(waiting)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        if reached(&landing, event) {
            let now = now_us();
            state().landed(landing.number, now);
            news();
            crate::freeze::landed(now.saturating_sub(landing.sent));
        }
    }
}

/// Waits for the card. False where the device is gone or stands for seconds.
fn reached(landing: &Landing, event: HANDLE) -> bool {
    // Looked at once where the card holds it for long (`crate::freeze`): the
    // first wait ends there.
    let held = landing.sent + crate::freeze::HELD.as_micros() as u64;
    let mut looked = false;
    // (The event may still be signalled for a frame given up before.)
    for _ in 0..5 {
        // SAFETY: a live fence and this thread's own event.
        unsafe {
            let done = landing.fence.GetCompletedValue();
            if done >= landing.value {
                return done != u64::MAX;
            }
            if landing
                .fence
                .SetEventOnCompletion(landing.value, event)
                .is_err()
            {
                return false;
            }
            let wait_ms = if looked { 1_000 } else { held.saturating_sub(now_us()).div_ceil(1_000).max(1) };
            WaitForSingleObject(event, wait_ms as u32);
            if !looked && now_us() >= held {
                looked = true;
                if landing.fence.GetCompletedValue() < landing.value {
                    crate::freeze::still_out(landing.sent);
                }
            }
        }
    }
    false
}

/// The log's line, every five seconds.
pub(super) fn line() {
    if !on() {
        return;
    }
    let said = {
        let mut hold = state();
        let window = std::mem::take(&mut hold.window);
        let mut said = text(&hold, &window);
        // (With the brain on, its own line has it: `forecast_says`.)
        if let (Some(said), Some(forecast)) = (&mut said, &mut hold.forecast)
            && !crate::brain::on()
        {
            *said += &format!("; forecast={}", forecast.says());
        }
        said
    };
    if let Some(said) = said {
        tracing::info!("{said}");
    }
    // (Put into words behind the lock: a tick may be waiting for it.)
    let over = minute().over(now_us());
    if let Some((minute, long)) = over {
        tracing::info!("{}", minute.said(long));
    }
}

/// None where nothing was generated and nothing let go.
fn text(hold: &Hold, window: &Window) -> Option<String> {
    let let_go: u64 = window.let_go.iter().sum();
    if window.frames == 0 && let_go == 0 {
        return None;
    }
    let ms = |us: u64| us as f64 / 1000.0;
    let mean = |sum: u64, of: u64| ms(sum) / of.max(1) as f64;
    let [processor, long, none, hidden, driver, limit, not_asked] = window.let_go;
    Some(format!(
        "  tick hold: a tick held {:.1} ms on average ({:.1} the longest), {} of {} under the \
         hold; the card's queue behind a frame {:.1} ms ({:.1} to {:.1}), goal {:.1}, without a \
         hold {:.1} or more; the card stood {:.2} ms a frame; frame {:.1} ms, tick to sent {:.1} ms; let \
         go {let_go} times (processor {processor}, long frame {long}, nothing generated {none}, \
         window hidden {hidden}, driver {driver}, limit {limit}, not asked for {not_asked}), not \
         waited for a late card {} times; floor {:.1} ms, now steered by {}, rule {}",
        mean(window.held_us, window.ticks),
        ms(window.held_most),
        window.held,
        window.ticks,
        mean(window.depth_us, window.frames),
        ms(window.depth_least),
        ms(window.depth_most),
        ms(hold.goal()),
        ms(hold.base),
        mean(window.stood_us, window.frames),
        ms(hold.period),
        ms(hold.way),
        window.late,
        ms(hold.floor_us()),
        // (The queue is kept at the larger of the two.)
        match (hold.lead, hold.floor_us() > hold.goal()) {
            (0, _) => "nothing",
            (_, true) => "the floor",
            (_, false) => "the goal",
        },
        match hold.rule {
            Rule::Old => "old",
            Rule::New => "new",
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    mod new_rule;

    /// Every tick is counted once, each thing that lets go by name, and alone
    /// where it was; the line comes when a minute is over and not before.
    #[test]
    fn a_minute_says_what_let_the_ticks_go() {
        const NAMES: [&str; 2] = ["another camera", "fade"];
        crate::guard::note_read(0, &NAMES);
        let limit = Err(Why::Limit);
        let own = Err(Why::NotAsked);
        let mut minute = Minute::default();
        assert!(minute.over(u64::MAX).is_none(), "no tick");
        let (mut now, mut n) = (5_000_000, 0);
        for (ticks, under, asked, why) in [
            (400, true, Ok(12_000), None),
            (100, false, Ok(12_000), None),
            (200, false, limit, None),
            (100, false, own, None),
            (80, false, own, Some((0b01, crate::guard::sign::CUTSCENE))),
            (40, false, own, Some((0b11, crate::guard::sign::CUTSCENE))),
            (60, false, own, Some((0, crate::guard::sign::LOADING))),
            (20, false, own, Some((0, 0))),
        ] {
            for _ in 0..ticks {
                assert!(minute.over(now).is_none(), "at {n}");
                minute.tick(now, under, asked, why);
                (now, n) = (now + 59_000, n + 1);
            }
        }
        let sum = minute.held + minute.short + minute.own + minute.not.iter().sum::<u32>();
        assert_eq!((sum, minute.ticks), (n, 1_000));
        let (all, long) = minute.over(5_000_000 + Minute::LONG_US).unwrap();
        let said = all.said(long);
        for part in [
            "the last 60 s: held 40.0 % of 1000 ticks",
            "the game's own way 20.0 %",
            " 12.0 (8.0 alone)",
            " 4.0 (0.0 alone)",
            "loading as we count 6.0",
            "shortly behind one 2.0",
            "V-Sync 20.0 %",
            "asks for none 10.0 %",
            "not begun 10.0 %",
        ] {
            assert!(said.contains(part), "{part} is not in: {said}");
        }
        assert!(!said.contains("hidden"));
        assert_eq!(minute.ticks, 0, "the next one begins");
    }

    thread_local! {
        /// The rule for the holds this thread's test makes; none: what the switch says.
        pub(super) static RULE_HERE: Cell<Option<Rule>> = const { Cell::new(Some(Rule::Old)) };
    }

    #[derive(Clone, Copy, Debug)]
    enum What {
        Started,
        Sent(u64),
        Landed,
    }

    /// What one frame of the made-up title and card takes, in us.
    #[derive(Clone, Copy)]
    struct Load {
        card: u64,
        /// The card's time differs by up to this from frame to frame.
        jitter: u64,
        render: u64,
        /// Added to the tick.
        stall: u64,
        slept: u64,
        not_now: Option<Why>,
    }

    /// 44 frames a second, the card the limit.
    const CARD: Load = Load {
        card: 22_900,
        jitter: 500,
        render: 12_000,
        stall: 0,
        slept: 0,
        not_now: None,
    };
    /// 59 frames a second, the title's render thread the limit.
    const PROCESSOR: Load = Load {
        card: 12_000,
        render: 17_000,
        ..CARD
    };

    #[derive(Clone, Copy, Debug)]
    struct Row {
        held: u64,
        depth: u64,
        /// From the tick to the frame's end at the card.
        delay: u64,
        interval: u64,
        stood: u64,
    }

    /// The title's three threads one behind the other, and a card that takes
    /// `ahead` us of work before the submitting thread has to wait.
    struct Queue {
        ahead: u64,
        /// A waiting tick is woken when the card is done with a frame ([`news`]).
        wakes: bool,
        /// Also deliver the wake from `sent` as soon as the card stood.
        wake_on_stand: bool,
        /// The title sends two fifths of a frame, then nothing until 5 ms before
        /// its end.
        pauses: bool,
        /// The target asked for, whatever the frames.
        asked: Option<u64>,
        mode: u32,
        hold: Hold,
        number: u64,
        tick_end: u64,
        rendered: u64,
        sent: u64,
        done: u64,
        seed: u64,
        to_come: Vec<(u64, u64, What)>,
        rows: Vec<Row>,
    }

    impl Queue {
        fn new(mode: u32) -> Self {
            let at = 1_000_000;
            Self {
                ahead: 20_000,
                wakes: true,
                wake_on_stand: false,
                pauses: false,
                asked: None,
                mode,
                hold: Hold::new(mode),
                number: 0,
                tick_end: at,
                rendered: at,
                sent: at,
                done: at,
                seed: 7,
                to_come: Vec::new(),
                rows: Vec::new(),
            }
        }

        fn tell(&mut self, now: u64) {
            self.to_come.sort_by_key(|&(at, ..)| at);
            while self.to_come.first().is_some_and(|&(at, ..)| at <= now) {
                let (at, number, what) = self.to_come.remove(0);
                match what {
                    What::Started => self.hold.started(number, at),
                    What::Sent(stood) => {
                        self.hold.sent(number, at, stood);
                        if let Some(forecast) = &mut self.hold.forecast {
                            forecast.sent(number, at, 200);
                        }
                    }
                    What::Landed => self.hold.landed(number, at),
                }
            }
        }

        fn frame(&mut self, load: Load) {
            self.number += 1;
            let arrived = self.tick_end + load.slept;
            let mut now = arrived;
            self.tell(now);
            let target = self
                .asked
                .unwrap_or_else(|| asked_us(self.mode, self.hold.period).unwrap());
            self.hold
                .arrive(now, load.slept, load.not_now.map_or(Ok(target), Err));
            while let Step::Until(at) = self.hold.step(now, self.number, arrived) {
                assert!(at > now, "a wait that ends in the past");
                let done = self.to_come.iter().filter_map(|&(done, _, what)| {
                    let wake = matches!(what, What::Landed)
                        || (self.wake_on_stand && matches!(what, What::Sent(us) if us >= STOOD_US));
                    (wake && now < done).then_some(done)
                });
                let news = done.min().filter(|_| self.wakes);
                now = news.map_or(at, |news| news.min(at));
                self.tell(now);
            }
            self.hold.ticked(self.number, now, arrived);
            self.seed = (self.seed * 1_103_515_245 + 12_345) & 0x7FFF_FFFF;
            let card = load.card - load.jitter + (self.seed >> 8) % (2 * load.jitter + 1);
            let flip = (now + 8_000 + load.stall).max(self.rendered);
            self.tick_end = flip + 1_000;
            self.rendered = (flip + load.render).max(self.sent);
            let started = (flip + 2_000).max(self.sent);
            self.sent = (self.rendered + 1_000).max((self.done + card).saturating_sub(self.ahead));
            let last = self.done;
            self.done = (last.max(started) + card).max(self.sent + 1_500);
            if self.pauses {
                let first = card * 42 / 100;
                let before = last.max(started + 2_500) + first;
                let rest = before.max(self.sent - 5_000) + card - first;
                self.done = rest.max(self.sent + 1_500);
            }
            let row = Row {
                held: now - arrived,
                depth: self.done - self.sent,
                delay: self.done - now,
                interval: self.done - last,
                stood: (self.done - last).saturating_sub(card),
            };
            self.to_come.extend([
                (started, self.number, What::Started),
                (self.sent, self.number, What::Sent(row.stood)),
                (self.done, self.number, What::Landed),
            ]);
            self.rows.push(row);
        }

        fn run(&mut self, frames: usize, load: Load) -> Vec<Row> {
            let from = self.rows.len();
            (0..frames).for_each(|_| self.frame(load));
            self.rows[from..].to_vec()
        }
    }

    fn mean(rows: &[Row], of: impl Fn(&Row) -> u64) -> u64 {
        rows.iter().map(of).sum::<u64>() / rows.len() as u64
    }

    fn most(rows: &[Row], of: impl Fn(&Row) -> u64) -> u64 {
        rows.iter().map(of).max().unwrap()
    }

    fn spread(rows: &[Row], of: impl Fn(&Row) -> u64) -> u64 {
        most(rows, &of) - rows.iter().map(&of).min().unwrap()
    }

    #[test]
    fn a_steady_card_gets_a_steady_hold_and_never_stands() {
        for jitter in [0, 500] {
            let mut queue = Queue::new(AUTO);
            let free = queue.run(24, Load { jitter, ..CARD });
            assert_eq!(most(&free, |r| r.held), 0, "nothing before it has learned");
            let ramp = queue.run(100, Load { jitter, ..CARD });
            assert!(
                ramp.iter().all(|r| r.stood == 0),
                "the frames come no later for it"
            );
            let steady = queue.run(400, Load { jitter, ..CARD });
            assert!(steady.iter().all(|r| r.held > 12_000 && r.stood < STOOD_US));
            assert!(spread(&steady, |r| r.held) <= 4 * jitter + 200);
            assert!(spread(&steady, |r| r.depth) <= 6 * jitter + 200);
            assert!(mean(&steady, |r| r.depth) < 14_000);
            assert!(mean(&steady, |r| r.delay) + 30_000 < mean(&free[8..], |r| r.delay));
            assert!(mean(&steady, |r| r.interval).abs_diff(CARD.card) < 100);
            assert_eq!(queue.hold.window.let_go, [0; WHYS]);
        }
    }

    #[test]
    fn list_counts_do_not_cross_skipped_frames_or_switches() {
        let lists = Lists::default();
        lists.begin(false);
        lists.add(40);
        assert_eq!(lists.total.load(Relaxed), 0);
        lists.begin(true);
        lists.add(10);
        lists.add(15);
        assert_eq!(lists.count(), 25);
        lists.begin(true);
        lists.add(12);
        assert_eq!(lists.count(), 12);
        lists.begin(false);
        lists.add(9);
        assert_eq!(lists.count(), 0);
        assert_eq!(lists.total.load(Relaxed), 12);
    }

    #[test]
    fn a_network_that_has_not_shown_itself_better_changes_nothing() {
        let load = Load { jitter: 2_000, ..CARD };
        let (mut with, mut without) = (Queue::new(AUTO), Queue::new(AUTO));
        with.hold.forecasts(true, Hold::prepare_forecast());
        without.hold.forecasts(false, None);
        assert!(with.hold.forecast.is_some() && without.hold.forecast.is_none());
        for n in 0..600 {
            with.hold.forecast.as_mut().unwrap().judged(None);
            with.frame(load);
            without.frame(load);
            let [a, b] = [&with, &without].map(|q| {
                let row = q.rows[n];
                (row.held, row.depth, row.delay, row.interval, row.stood)
            });
            assert_eq!(a, b, "frame {n}");
        }
        with.hold.forecasts(false, None);
        assert!(with.hold.forecast.is_none());
    }

    #[test]
    fn a_menu_opened_during_the_wait_cancels_the_forecast() {
        let mut queue = Queue::new(AUTO);
        queue.hold.forecasts(true, Hold::prepare_forecast());
        queue.run(200, CARD);
        let hold = &mut queue.hold;
        let now = queue.tick_end;
        let number = queue.number + 1;
        hold.arrive(now, 0, Ok(12_000));
        hold.forecast.as_mut().unwrap().judged(Some(true));
        hold.step(now, number, now);
        assert!(hold.forecast.as_ref().unwrap().end(number).is_some());
        hold.let_go(Why::NotAsked, now);
        assert_eq!((hold.lead, hold.fading), (0, 0));
        assert_eq!(hold.forecast.as_ref().unwrap().end(number), None);
    }

    #[test]
    fn what_the_network_says_stays_near_what_the_hold_thinks() {
        let mut queue = Queue::new(AUTO);
        queue.hold.forecasts(true, Hold::prepare_forecast());
        let mut said = 0;
        for n in 0..900u64 {
            let card = CARD.card + if n % 200 < 60 { 9_000 } else { 0 };
            queue.frame(Load { card, jitter: 3_000, ..CARD });
            let (number, period) = (queue.number, queue.hold.period);
            let Some((landed, at)) = queue.hold.landed else { continue };
            // A completion during frame() can change the verdict. Check every
            // available answer here, including the ones the rule beat.
            let forecast = queue.hold.forecast.as_mut().unwrap();
            forecast.judged(Some(true));
            let Some(end) = forecast.end(number) else { continue };
            let usual = at + (number - landed) * period;
            assert!(end + period / 2 + 10 >= usual && end <= usual + period + 10, "frame {n}");
            said += 1;
        }
        assert!(said > 700, "{said}");
    }

    #[test]
    fn frames_that_wait_on_the_titles_side_are_drained_too() {
        // As in the traces of 25 Dec: the queue itself is no deeper than 8 to 14 ms.
        for ahead in [8_000, 11_000, 14_000] {
            for jitter in [0, 500, 1_500, 3_000] {
                for render in [9_000, 12_000, 16_000] {
                    let load = Load {
                        jitter,
                        render,
                        ..CARD
                    };
                    let mut queue = Queue::new(AUTO);
                    queue.ahead = ahead;
                    let free = queue.run(24, load);
                    queue.run(276, load);
                    let steady = queue.run(500, load);
                    let before = mean(&free[8..], |r| r.delay);
                    assert!(mean(&steady, |r| r.delay) + 35_000 < before);
                    assert!(mean(&steady, |r| r.stood) < 50, "{ahead} {jitter} {render}");
                    assert_eq!(queue.hold.window.let_go, [0; WHYS]);
                }
            }
        }
    }

    #[test]
    fn a_processor_at_its_limit_never_gets_a_hold() {
        let mut queue = Queue::new(AUTO);
        let rows = queue.run(900, PROCESSOR);
        assert_eq!(most(&rows, |r| r.held), 0);
        assert_eq!(queue.hold.window.held, 0);
    }

    #[test]
    fn a_title_that_becomes_the_limit_is_let_go_within_a_few_frames() {
        let mut queue = Queue::new(AUTO);
        queue.run(300, CARD);
        assert!(queue.hold.lead != 0);
        let turning = queue.run(6, PROCESSOR);
        assert_eq!(turning[5].held, 0);
        assert_eq!(queue.hold.window.let_go[Why::Processor as usize], 1);
        let after = queue.run(600, PROCESSOR);
        assert_eq!(most(&after, |r| r.held), 0);
        assert!(mean(&after, |r| r.interval) <= PROCESSOR.render);
    }

    #[test]
    fn a_hitch_of_100_ms_is_let_go_at_once_and_the_hold_comes_back() {
        for hitch in [
            Load {
                stall: 100_000,
                ..CARD
            },
            Load {
                card: 122_900,
                ..CARD
            },
        ] {
            let mut queue = Queue::new(AUTO);
            let before = queue.run(300, CARD);
            queue.frame(hitch);
            let after = queue.run(100, CARD);
            // The ticks begun before anybody could know, then none.
            assert_eq!(most(&after[2..20], |r| r.held), 0);
            assert_eq!(queue.hold.window.let_go.iter().sum::<u64>(), 1);
            assert_eq!(
                most(&after, |r| r.stood),
                0,
                "the queue is full again before it holds"
            );
            let later = queue.run(200, CARD);
            let (then, now) = (mean(&before[200..], |r| r.held), mean(&later, |r| r.held));
            assert!(then.abs_diff(now) < 1_000, "{then} {now}");
        }
    }

    #[test]
    fn where_the_game_goes_on_a_hold_ends_without_a_short_tick() {
        for (load, why) in [
            (PROCESSOR, Why::Processor),
            (
                Load {
                    not_now: Some(Why::Limit),
                    ..CARD
                },
                Why::Limit,
            ),
        ] {
            let mut queue = Queue::new(AUTO);
            queue.run(300, CARD);
            let last = queue.rows[299].held;
            let rows = queue.run(12, load);
            assert_eq!(queue.hold.window.let_go[why as usize], 1);
            assert_eq!(rows[11].held, 0);
            if why == Why::Limit {
                let mut before = last;
                for row in &rows {
                    assert_eq!(row.held, before.saturating_sub(FADE_US));
                    before = row.held;
                }
            }
        }
        // What is the title's own is so at once, also while a hold fades.
        for why in [Why::NotAsked, Why::Hidden, Why::LongFrame, Why::NoFrames] {
            let mut hold = Hold::new(AUTO);
            (hold.lead, hold.held) = (40_000, 14_000);
            hold.let_go(why, 1_000_000);
            assert_eq!(hold.step(1_000_000, 9, 1_000_000), Step::Go, "{why:?}");
            (hold.lead, hold.held) = (40_000, 14_000);
            hold.let_go(Why::Limit, 1_000_000);
            assert_eq!(
                hold.step(1_000_000, 9, 1_000_000),
                Step::Until(1_000_000 + 14_000 - FADE_US)
            );
            hold.let_go(why, 1_000_000);
            assert_eq!(hold.step(1_000_000, 9, 1_000_000), Step::Go, "{why:?}");
        }
    }

    #[test]
    fn generation_stopping_cancels_an_outstanding_deadline() {
        let mut hold = Hold::new(AUTO);
        (hold.lead, hold.period) = (40_000, 20_000);
        hold.landed = Some((8, 1_000_000));
        let now = 1_001_000;
        assert_eq!(hold.step(now, 11, now), Step::Until(now + 15_000));
        hold.arrive(now, 0, Err(Why::NoFrames));
        assert_eq!(hold.step(now, 11, now), Step::Go);
    }

    #[test]
    fn a_late_wake_cannot_extend_the_next_fade_past_three_quarters() {
        let mut hold = Hold::new(AUTO);
        (hold.lead, hold.period) = (40_000, 16_000);
        hold.ticked(5, 1_020_000, 1_000_000);
        hold.arrive(1_021_000, 0, Err(Why::Limit));
        assert_eq!(hold.step(1_021_000, 6, 1_021_000), Step::Until(1_033_000));
    }

    #[test]
    fn a_pc_that_slept_or_a_stall_never_holds_a_tick() {
        for asleep in [200_000, 300_000_000] {
            // It slept while the tick was held; then the hold fades.
            let mut hold = Hold::new(AUTO);
            (hold.lead, hold.period) = (40_000, 22_900);
            hold.ticked(5, 1_000_000 + asleep, 1_000_000);
            assert!(hold.held <= HELD_MOST_US);
            let now = 1_000_000 + asleep;
            hold.let_go(Why::Processor, now);
            assert!(hold.fading < HELD_MOST_US);
            let most = hold.period * 3 / 4;
            assert_eq!(hold.step(now, 6, now), Step::Until(now + most));
            // And whatever stands there.
            hold.fading = asleep;
            assert_eq!(hold.step(now, 6, now), Step::Until(now + most));
        }
        // The loop's own guard: by the clock, and nothing for a clock gone back.
        let end = 1_000_000 + HELD_MOST_US;
        assert_eq!(latest(1_000_000, 1_000_000), Some(end));
        assert_eq!(latest(1_000_000, end - 1), Some(end));
        assert_eq!(latest(1_000_000, end), None);
        assert_eq!(latest(1_000_000, 400_000_000), None);
        assert_eq!(latest(1_000_000, 999_999), None);
    }

    #[test]
    fn a_tick_behind_a_gap_is_not_held() {
        for fades in [false, true] {
            let mut queue = Queue::new(AUTO);
            queue.run(300, CARD);
            let now = queue.done + GAP_US;
            queue.tell(now);
            // (Something was sent a moment ago: that alone does not say it.)
            queue.hold.last_sent = now;
            if fades {
                queue.hold.let_go(Why::Limit, now);
                assert_ne!(queue.hold.fading, 0);
            }
            let asked = if fades { Err(Why::Limit) } else { Ok(13_740) };
            queue.hold.arrive(now, 0, asked);
            assert_eq!((queue.hold.lead, queue.hold.fading), (0, 0));
            assert_eq!(queue.hold.step(now, queue.number + 1, now), Step::Go);
        }
    }

    #[test]
    fn what_the_card_stood_in_a_menu_counts_for_no_frame() {
        let mut hold = Hold::new(AUTO);
        hold.period = 22_900;
        let mut sent = |number: u64, now: u64, stood: u64| {
            hold.ticked(number, now - 20_000, now - 20_000);
            hold.sent(number, now, stood);
            (hold.stood & 1, std::mem::take(&mut hold.window.stood_us))
        };
        assert_eq!(sent(1, 1_000_000, 900_000), (0, 0), "the first of all");
        assert_eq!(sent(2, 1_023_000, 900), (1, 900), "as it is in play");
        // Ten minutes in the map.
        assert_eq!(sent(3, 601_000_000, 599_000_000), (0, 0));
        assert_eq!(sent(4, 601_023_000, 700), (1, 700));
    }

    #[test]
    fn from_a_light_place_into_a_heavy_one_the_hold_does_not_stay_away() {
        // The title is just the limit there: it is tried, and ends again.
        let light = Load {
            card: 15_000,
            render: 18_500,
            stall: 3_000,
            ..CARD
        };
        let mut queue = Queue::new(AUTO);
        queue.run(200, CARD);
        for _ in 0..7 {
            queue.run(900, light);
            // A cutscene, a menu or a hitch every ten seconds.
            for frame in 0..900 {
                queue.frame(Load {
                    not_now: (frame % 440 < 25).then_some(Why::NotAsked),
                    ..CARD
                });
            }
            let heavy = &queue.rows[queue.rows.len() - 900..];
            let felt = heavy[10..].iter().position(|r| r.delay < 55_000);
            assert!(felt.is_some_and(|frames| frames < 100), "{felt:?}");
            assert!(queue.hold.exits <= 1);
        }
        assert!(queue.hold.window.let_go[Why::Processor as usize] >= 7);
    }

    #[test]
    fn a_whole_queue_ends_a_long_wait_for_the_next_try() {
        let mut queue = Queue::new(AUTO);
        queue.run(10, CARD);
        let now = queue.done;
        (queue.hold.exits, queue.hold.ended) = (5, now);
        queue.hold.retry = now + (RETRY_US << 4);
        let rows = queue.run(200, CARD);
        let first = rows.iter().position(|r| r.held > 300).unwrap() as u64;
        let (waited, frame) = (first * CARD.card, 3 * CARD.card);
        assert!(
            (RETRY_US - frame..RETRY_US + 2 * frame).contains(&waited),
            "{waited}"
        );
        // Half a frame in front of the card says nothing.
        let mut queue = Queue::new(AUTO);
        queue.ahead = 11_000;
        queue.run(10, CARD);
        queue.hold.retry = queue.done + (RETRY_US << 4);
        queue.hold.ended = queue.done;
        assert_eq!(most(&queue.run(200, CARD), |r| r.held), 0);
    }

    #[test]
    fn what_the_titles_pause_needs_is_learned_from_a_card_that_stood() {
        let mut queue = Queue::new(AUTO);
        (queue.ahead, queue.pauses, queue.asked) = (24_000, true, Some(8_000));
        let load = Load {
            render: 14_000,
            ..CARD
        };
        queue.run(600, load);
        // Asked for 8 ms, it found out what the pause takes, and does not go on
        // trying with less.
        let need = queue.hold.need;
        assert!((12_000..15_000).contains(&need), "{need}");
        let rows = queue.run(1_800, load);
        assert_eq!(rows.iter().filter(|r| r.stood >= STOOD_US).count(), 0);
        assert!(mean(&rows, |r| r.held) > 12_000 && mean(&rows, |r| r.depth) < 16_000);

        // Neither the count's error nor a stall says anything, nor a frame that is
        // not the next.
        let mut hold = Hold::new(AUTO);
        hold.newest = (7, 9_000);
        for (number, stood) in [(8, 100), (8, 12_000), (9, 2_000), (7, 2_000)] {
            hold.learn_need(number, stood);
        }
        assert_eq!(hold.needs.len, 0);
        (0..4).for_each(|_| hold.learn_need(8, 2_000));
        assert_eq!(hold.need, 11_000);
        (hold.asked_us, hold.period) = (8_000, 22_900);
        assert_eq!(hold.target(), 12_000);
        hold.need = 30_000;
        assert_eq!(hold.target(), 17_175, "three quarters of a frame at most");
    }

    #[test]
    fn a_queue_that_is_short_by_itself_is_left_alone_while_the_card_stands() {
        let play = |ahead: u64| {
            let mut queue = Queue::new(AUTO);
            queue.ahead = ahead;
            for frame in 0..300 {
                if frame % 30 == 0 {
                    // (It stood a little, now and then.)
                    queue.hold.since_stood = 0;
                }
                queue.frame(CARD);
            }
            queue
        };
        let mut queue = play(9_000);
        assert_eq!(most(&queue.rows, |r| r.held), 0);
        // Two seconds without: the frames that wait on the title's side go.
        assert!(mean(&queue.run(200, CARD)[150..], |r| r.held) > 10_000);
        assert!(
            mean(&play(20_000).rows[200..], |r| r.held) > 12_000,
            "a whole one"
        );
    }

    #[test]
    fn what_the_queue_holds_by_itself_is_not_learned_with_a_hold() {
        let mut hold = Hold::new(AUTO);
        (0..32).for_each(|_| hold.learn_base(9_000));
        hold.lead = 40_000;
        (0..32).for_each(|_| hold.learn_base(14_000));
        assert_eq!(hold.base, 9_000);
        hold.lead = 0;
        hold.learn_base(14_000);
        assert_eq!(hold.base, 14_000);
    }

    #[test]
    fn behind_a_load_the_hold_is_back_within_two_seconds() {
        // As in the logs: 320 ms from a tick until its frame was sent, for the
        // first frames of the world.
        for waited in [10, 30, 60] {
            let mut queue = Queue::new(AUTO);
            for _ in 0..waited {
                queue.frame(CARD);
                let number = queue.number;
                let ticked = &mut queue.hold.frame(number).unwrap().ticked;
                *ticked = ticked.saturating_sub(280_000);
            }
            queue.run(200, CARD);
            let rows = &queue.rows;
            let first = rows.iter().position(|r| r.held > 300).unwrap();
            assert!(first < waited + 25, "{waited}: {first}");
            assert!(rows[waited + 100..].iter().all(|r| r.delay < 55_000));
            assert!(rows[3..].iter().all(|r| r.stood < STOOD_US));
        }
    }

    #[test]
    fn many_hitches_do_not_lower_the_goal() {
        let mut queue = Queue::new(AUTO);
        queue.run(300, CARD);
        let goal = queue.hold.goal();
        for _ in 0..8 {
            queue.frame(Load {
                stall: 100_000,
                ..CARD
            });
            queue.run(250, CARD);
            assert!(
                queue.hold.goal() + 1_500 >= goal,
                "{} {goal}",
                queue.hold.goal()
            );
        }
    }

    #[test]
    fn from_2x_to_3x_and_back_the_hold_stays() {
        let mut queue = Queue::new(AUTO);
        queue.run(300, CARD);
        // One more picture, 1.5 ms more for the card.
        let three = queue.run(
            300,
            Load {
                card: 24_400,
                ..CARD
            },
        );
        let two = queue.run(300, CARD);
        for rows in [three, two] {
            assert!(rows.iter().all(|r| r.held > 9_000 && r.depth >= 9_000));
            assert!(rows.iter().filter(|r| r.stood >= STOOD_US).count() <= 2);
            assert_eq!(rows[50..].iter().filter(|r| r.stood >= STOOD_US).count(), 0);
        }
        assert_eq!(queue.hold.window.let_go, [0; WHYS]);
    }

    #[test]
    fn a_driver_that_sleeps_by_itself_is_left_alone() {
        let mut queue = Queue::new(AUTO);
        queue.run(300, CARD);
        let alone = mean(&queue.rows[200..], |r| r.held);
        let rows = queue.run(
            200,
            Load {
                slept: 9_000,
                ..CARD
            },
        );
        assert!(
            most(&rows[..12], |r| r.held) + 9_000 < alone + 1_500,
            "never on top of it"
        );
        assert_eq!(most(&rows[12..], |r| r.held), 0);
        assert_eq!(queue.hold.window.let_go[Why::Driver as usize], 1);
    }

    #[test]
    fn a_driver_that_sleeps_now_and_then_changes_nothing() {
        // As measured with frame generation: 2 ms on average, 9 at the most.
        let mut queue = Queue::new(AUTO);
        for frame in 0..600 {
            let slept = if frame % 4 == 0 { 8_000 } else { 0 };
            queue.frame(Load { slept, ..CARD });
        }
        assert_eq!(queue.hold.window.let_go, [0; WHYS]);
        let steady = &queue.rows[200..];
        assert!(spread(steady, |r| r.depth) <= 3_200);
        assert!(mean(steady, |r| r.depth) < 14_000);
    }

    #[test]
    fn a_hidden_window_a_limit_and_a_loading_screen_let_go_at_once() {
        for why in [Why::Hidden, Why::Limit, Why::NotAsked] {
            let mut queue = Queue::new(AUTO);
            queue.run(300, CARD);
            let rows = queue.run(
                100,
                Load {
                    not_now: Some(why),
                    ..CARD
                },
            );
            // (With a limit the ticks go back to their own time in steps.)
            let behind = if why == Why::Limit { 5 } else { 0 };
            assert_eq!(most(&rows[behind..], |r| r.held), 0);
            assert_eq!(queue.hold.window.let_go[why as usize], 1);
            assert!(queue.run(100, CARD)[99].held > 12_000, "back by itself");
        }
        let mut queue = Queue::new(AUTO);
        queue.run(300, CARD);
        // (Under the gap that ends a hold by itself: [`GAP_US`].)
        let now = queue.done + 100_000;
        queue.tell(now);
        queue.hold.arrive(now, 0, Ok(9_160));
        assert_eq!(queue.hold.step(now, queue.number + 1, now), Step::Go);
        assert_eq!(queue.hold.window.let_go[Why::NoFrames as usize], 1);
    }

    #[test]
    fn no_sum_holds_a_tick_for_a_whole_frame() {
        let mut queue = Queue::new(AUTO);
        queue.run(300, CARD);
        let now = queue.done;
        queue.tell(now);
        // A number that is off: the end of a frame far ahead.
        let step = queue.hold.step(now, queue.number + 5, now);
        assert!(matches!(step, Step::Until(at) if at - now <= queue.hold.period * 3 / 4));
        assert_eq!(queue.hold.step(now, queue.number + 6, now), Step::Go);
    }

    #[test]
    fn a_target_given_is_kept_and_its_own_is_never_under_the_pacers() {
        let mut queue = Queue::new(14_000);
        queue.run(200, CARD);
        let rows = queue.run(200, CARD);
        assert!(mean(&rows, |r| r.depth).abs_diff(14_000) < 700);
        // More than the queue ever held cannot be asked of it.
        queue.hold.base = 9_000;
        assert_eq!((queue.hold.target(), queue.hold.goal()), (14_000, 8_000));

        // A share of the frame, not one figure for all.
        let share = |period| asked_us(AUTO, period);
        assert_eq!(share(16_000), Some(12_000));
        assert_eq!(share(22_900), Some(13_740));
        assert_eq!(share(25_000), Some(15_000));
        assert_eq!(share(50_000), Some(16_000));
        assert_eq!(
            (asked_us(OFF, 22_900), asked_us(7_500, 22_900)),
            (None, Some(7_500))
        );

        let mut hold = Hold::new(AUTO);
        hold.period = 22_900;
        hold.asked_us = 9_160;
        assert_eq!(hold.target(), 9_160);
        hold.pacer_us = 6_870;
        assert_eq!(hold.target(), 9_160, "above its 0.3 of a frame already");
        hold.pacer_us = 11_450;
        assert_eq!(hold.target(), 12_950);
        // The title sends for 11 ms and then nothing for 11.9.
        hold.pacer_us = 0;
        hold.span = 11_000;
        assert_eq!(hold.target(), 12_900);
        hold.span = 5_000;
        assert_eq!(hold.target(), 18_900, "all of it");
        hold.span = 500;
        assert_eq!(hold.target(), 22_900, "but no more than a frame");
        hold.span = 0;
        hold.pacer_us = 15_000;
        assert_eq!(hold.target(), 16_500);
    }

    #[test]
    fn at_30_frames_a_second_the_queue_reaches_over_the_titles_pause() {
        let mut queue = Queue::new(AUTO);
        queue.ahead = 30_000;
        let load = Load {
            card: 33_333,
            jitter: 0,
            ..CARD
        };
        queue.run(150, load);
        let rows = queue.run(300, load);
        // The title sends for 11 ms of the 33.3.
        assert!(queue.hold.goal() > 23_000 && rows.iter().all(|r| r.depth > 22_300));
        assert_eq!(most(&rows, |r| r.stood), 0);
        assert!(mean(&rows, |r| r.held) > 20_000);
    }

    #[test]
    fn a_card_done_early_wakes_the_tick_and_stands_far_less() {
        // A drained queue, and then another scene, much lighter from one frame to
        // the next. The ticks under way were timed for the old one: some of it the
        // card stands either way.
        for asked in [None, Some(10_000), Some(18_000)] {
            let [woken, asleep] = [true, false].map(|wakes| {
                let mut queue = Queue::new(AUTO);
                (queue.asked, queue.wakes) = (asked, wakes);
                let load = |card| Load {
                    card,
                    jitter: 0,
                    ..CARD
                };
                let before = queue.run(400, load(33_333));
                assert!(before[300..].iter().all(|r| r.held > 20_000));
                let rows = queue.run(60, load(13_000));
                rows.iter().map(|r| r.stood).sum::<u64>()
            });
            assert!(asleep > woken + 20_000, "{asked:?}: {woken} {asleep}");
        }
    }

    #[test]
    fn a_waiting_tick_is_woken_by_news() {
        // (The first wait makes the timer.)
        wait_or_news(now_us());
        let from = Instant::now();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(20));
                news();
            });
            wait_or_news(now_us() + 10_000_000);
        });
        assert!(from.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_queue_of_uneven_depth_is_drained_too() {
        // As in a trace of 25 Dec: 8 to 9 ms, now and then a stretch of 14. With
        // the highest that was seen as what the queue holds, the ticks were held
        // for 4 ms of 14 and nearly all of the frames went on waiting.
        let mut queue = Queue::new(AUTO);
        let mut run = |frames: usize| {
            let from = queue.rows.len();
            for frame in from..from + frames {
                queue.ahead = if frame % 40 < 6 {
                    14_000
                } else {
                    7_500 + (frame as u64 % 3) * 500
                };
                queue.frame(CARD);
            }
            queue.rows[from..].to_vec()
        };
        let free = run(24);
        run(276);
        let steady = run(1_200);
        assert!(mean(&steady, |r| r.delay) + 35_000 < mean(&free[8..], |r| r.delay));
        assert!(mean(&steady, |r| r.held) > 12_000);
        assert!(mean(&steady, |r| r.stood) < 50);
        assert_eq!(queue.hold.window.let_go, [0; WHYS]);
    }

    #[test]
    fn a_single_stall_of_the_titles_does_not_cost_delay_for_long() {
        let mut queue = Queue::new(AUTO);
        queue.run(300, CARD);
        let before = mean(&queue.rows[250..], |r| r.delay);
        queue.frame(Load {
            stall: 14_000,
            ..CARD
        });
        let behind = queue.run(60, CARD);
        assert!(queue.hold.least > 12_000, "it is kept from standing again");
        assert!(mean(&behind[20..], |r| r.delay) > before + 2_000);
        queue.run(1_400, CARD);
        assert!(mean(&queue.run(100, CARD), |r| r.delay) < before + 700);
        assert_eq!(queue.hold.window.let_go, [0; WHYS]);
    }

    #[test]
    fn what_was_learned_from_a_card_that_stood_ends_with_the_hold() {
        for why in [
            Why::Processor,
            Why::LongFrame,
            Why::NoFrames,
            Why::Hidden,
            Why::Driver,
            Why::Limit,
            Why::NotAsked,
        ] {
            let mut hold = Hold::new(AUTO);
            (hold.lead, hold.least, hold.least_way) = (40_000, 14_000, 26_000);
            hold.let_go(why, 1_000_000);
            assert_eq!((hold.lead, hold.least, hold.floor()), (0, 0, 0), "{why:?}");
        }
        let mut hold = Hold::new(AUTO);
        (hold.least, hold.least_way) = (14_000, 26_000);
        hold.way = 20_000;
        assert_eq!(hold.floor(), 34_000, "a faster title");
        hold.way = 40_000;
        assert_eq!(hold.floor(), 40_000, "frames that wait on its side");
    }

    #[test]
    fn a_hold_turned_on_anew_while_frames_are_under_way_is_back_at_once() {
        let mut queue = Queue::new(AUTO);
        queue.run(3_000, CARD);
        // ([`anew`]: the frames under way land in a hold that knows none of them.)
        queue.hold = Hold::new(AUTO);
        assert!(
            queue
                .to_come
                .iter()
                .any(|(.., what)| matches!(what, What::Landed))
        );
        let rows = queue.run(100, CARD);
        assert_eq!(most(&rows[..LEARN as usize], |r| r.held), 0);
        assert!(rows[40..].iter().all(|r| r.held > 12_000));
    }

    #[test]
    fn a_limit_binds_only_where_the_frames_keep_to_it() {
        assert!(!cap_binds(None, 22_900, false));
        assert!(
            !cap_binds(Some(16_667), 22_900, false),
            "60 asked for, 44 reached"
        );
        assert!(cap_binds(Some(25_000), 25_100, false) && cap_binds(Some(25_000), 25_100, true));
        assert!(cap_binds(Some(16_667), 18_000, false) && !cap_binds(Some(16_667), 18_000, true));
        assert!(cap_binds(Some(16_667), 0, false), "not known yet");
    }

    #[test]
    fn v_sync_ends_the_hold_only_at_what_the_screen_follows() {
        // 164 Hz follows 156.5 pictures: 78 frames of the title's at 2x, 52 at 3x.
        for held in [false, true] {
            assert!(!screen_binds(164.0, 2, 22_900, held), "44 at 2x");
            assert!(!screen_binds(164.0, 3, 23_460, held), "43 at 3x");
            assert!(!screen_binds(164.0, 2, 14_300, held), "70 at 2x");
            assert!(screen_binds(164.0, 2, 12_780, held));
            assert!(
                screen_binds(164.0, 2, 12_200, held),
                "the screen's own rate"
            );
            assert!(screen_binds(164.0, 3, 19_100, held));
            // 60 Hz shows no more than 30 frames of the title's at 2x.
            assert!(screen_binds(60.0, 2, 33_333, held) && screen_binds(60.0, 2, 22_900, held));
            assert!(!screen_binds(60.0, 2, 40_000, held));
            assert!(screen_binds(0.0, 2, 22_900, held), "a screen not known");
            assert!(screen_binds(164.0, 2, 0, held), "frames not known yet");
        }
        assert!(screen_binds(164.0, 3, 19_900, false) && !screen_binds(164.0, 3, 19_900, true));
    }

    #[test]
    fn a_real_frame_limit_and_a_screen_limit_count_different_frames() {
        for held in [false, true] {
            for fps in [30, 45, 60, 120] {
                let period = 1_000_000 / fps;
                assert_eq!(cap_binds(Some(16_667), period, held), fps >= 60);
                for pictures in [2, 3, 4] {
                    let shown = fps * u64::from(pictures);
                    assert_eq!(screen_binds(120.0, pictures, period, held), shown >= 120);
                    assert_eq!(screen_binds(165.0, pictures, period, held), shown >= 165);
                }
            }
        }
        // At 135 pictures/s on 144 Hz the hold may continue but cannot start.
        assert!(screen_binds(144.0, 3, 22_222, false));
        assert!(!screen_binds(144.0, 3, 22_222, true));
    }

    #[test]
    fn a_frames_number_goes_from_its_tick_to_its_present() {
        let mut chain = Chain::new();
        let first = chain.tick();
        chain.built();
        chain.built();
        chain.posted(0);
        let second = chain.tick();
        assert_eq!(second, first + 1);
        chain.submit_begins();
        assert_eq!(chain.submitting, first);
        // A tick that builds nothing gives its number on.
        assert_eq!(chain.tick(), second);
        chain.built();
        // The render thread shows the frame before again, then a loading frame.
        chain.posted(5);
        chain.posted(0);
        chain.submit_begins();
        assert_eq!(chain.submitting, 0);
        assert_eq!(chain.tick(), second + 1);
        chain.submit_begins();
        assert_eq!(chain.submitting, 0);
    }

    #[test]
    fn the_switch_takes_words_and_targets() {
        for (text, mode) in [
            ("1", Some(AUTO)),
            ("on", Some(AUTO)),
            (" auto ", Some(AUTO)),
            ("0", Some(OFF)),
            ("off", Some(OFF)),
            ("9", Some(9_000)),
            ("7.5", Some(7_500)),
            ("1.5", None),
            ("31", None),
            ("nan", None),
            ("soon", None),
        ] {
            assert_eq!(parse(text), mode, "{text}");
        }
    }

    #[test]
    fn the_line_says_what_was_held_and_let_go() {
        let mut queue = Queue::new(AUTO);
        assert_eq!(text(&queue.hold, &queue.hold.window), None);
        queue.run(300, CARD);
        queue.hold.let_go(Why::Hidden, 0);
        let said = text(&queue.hold, &queue.hold.window).unwrap();
        assert!(
            said.contains("let go 1 times") && said.contains("window hidden 1"),
            "{said}"
        );
        assert!(!said.contains('\n'));
    }
}
