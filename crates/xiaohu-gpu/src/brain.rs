//! `XIAOHU_BRAIN` (off by default): decides once a frame, before anything of
//! the frame is recorded, what may rest in it, and keeps the frames even, short
//! on the way to the screen and as many as the screen can follow.
//!
//! Licensed under GPL-3.0-or-later.
//!
//! [`decide`] runs on the title's render thread as it begins a frame
//! (`crate::turns::frame_begins`). It reads what others noted (atomics alone),
//! works out one set of [`Orders`] and publishes it; everybody else only reads
//! those. No thread waits for it, nothing is read back from the card, and no
//! time stamp is written there. Its parts (`XIAOHU_BRAIN_PARTS`):
//!
//! - **rest**: a frame has a place in a beat of three (`crate::turns`), and
//!   each block of work that may be left out rests in one of the three places,
//!   the blocks shared out so that all frames take the same time. The rates of
//!   the light caches, the faces and the unseen water go with it ([`rate`]).
//! - **hold**: how much work the card should have in front of it when the
//!   title ticks ([`hold_target_us`], `crate::reflex::hold`): less queue is
//!   less delay.
//! - **gear**: 2x or 3x of frame generation ([`gear`]), never more pictures
//!   than the screen can follow.
//! - **detail**: less object detail while driving fast
//!   (`xiaohu_hle::fast_detail`);
//! - **unseen**: draws that left nothing to see when they were last looked at
//!   are left out (`crate::unseen`). Only if it is named; it goes by the guard
//!   and not by [`Orders`];
//! - **tight**: mesh groups that this very frame hides, and that the title's own
//!   test lets through, are left out (`crate::tight_cull`), by the guard too. It has
//!   a switch of its own (`XIAOHU_SKIP_HIDDEN`, "Skip what you can't see" in the
//!   menu), which needs no brain. Where `XIAOHU_BRAIN_PARTS` names the parts, that
//!   says it alone, as for all the others.
//!
//! What it goes by, and what happens without it: the time the card takes for a
//! frame (none for half a second: no rest, no hold, the player's own gear); how long after it was sent
//! the card has a frame's first picture done (no hold, no 3x); the card's busy
//! share (counts as all of it); the screen's rate (2x); the frame rate asked
//! for (none). The guard (`crate::guard`) stands above all of it: not known or
//! closed, everything is the title's own way from that frame on.
//!
//! Nothing rests while there is room: [`Brain::needs`]. With a frame rate asked
//! for the rests end when the card would keep it with everything back, and half
//! as much again to spare, so that nothing swings.
//!
//! It checks itself ([`Learn`]): one block after another sits out for some
//! seconds, and the frame in which it would have rested gets longer against its
//! two neighbours by what it is worth. A block worth nothing never rests again.

use std::sync::atomic::{
    AtomicBool, AtomicU8, AtomicU32, AtomicU64,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};
use std::sync::{Mutex, OnceLock, TryLockError};
use std::time::{Duration, Instant};

use crate::guard::{Generation, Verdict, sign};
use crate::load_governor::Work;
use crate::turns::{self, BEAT, KINDS, Rest};

/// A frame this long is no frame rate: everything runs in full behind it.
pub(crate) const LONG_US: u64 = 60_000;

// ---------------------------------------------------------------- the switch

const UNREAD: u8 = 0;
const OFF: u8 = 1;
const ON: u8 = 2;
/// Something went wrong: off until the next start.
const GONE: u8 = 3;
static SWITCH: AtomicU8 = AtomicU8::new(UNREAD);

/// The parts, a bit each.
const REST: u32 = 1;
const HOLD: u32 = 2;
const GEAR: u32 = 4;
const DETAIL: u32 = 8;
const UNSEEN: u32 = 16;
const TIGHT: u32 = 32;
/// What acts if none is named: not [`UNSEEN`] or [`TIGHT`].
const EVERY_PART: u32 = REST | HOLD | GEAR | DETAIL;
/// What acts where `XIAOHU_BRAIN_PARTS` names nothing: the only part that has
/// shown its worth in play.
const USUAL_PARTS: u32 = HOLD;
const PART_WORDS: [(&str, u32); 6] = [
    ("rest", REST),
    ("hold", HOLD),
    ("gear", GEAR),
    ("detail", DETAIL),
    ("unseen", UNSEEN),
    ("tight", TIGHT),
];
const PARTS_UNREAD: u32 = u32::MAX;
static PARTS: AtomicU32 = AtomicU32::new(PARTS_UNREAD);
/// `XIAOHU_BRAIN_PARTS` named them: [`SKIP_HIDDEN`] says nothing then. Written before
/// [`PARTS`].
static NAMED: AtomicBool = AtomicBool::new(false);
/// "Skip what you can't see" (`XIAOHU_SKIP_HIDDEN`): what [`TIGHT`] stands for, with
/// the brain or without it.
static SKIP_HIDDEN: AtomicU8 = AtomicU8::new(UNREAD);
/// "Neural forecast" (`XIAOHU_BRAIN_NEURAL`): a small network says when the card will be
/// done with a frame, for the hold alone (`crate::reflex::forecast`).
static NEURAL: AtomicU8 = AtomicU8::new(UNREAD);

/// What the first of `names` that says anything says.
fn said(names: [&str; 2]) -> Option<String> {
    names
        .into_iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()))
}

/// Whether the brain was asked for before the title started, with work that
/// rests among its parts: what can only be placed then (`face_net`, `water_rest`,
/// `puddle_map`, the wind) goes by this.
pub fn asked_at_start() -> bool {
    // (The menu's own file can have asked for it already.)
    places_hooks(said_at_start() || on(), parts())
}

/// With the hold or the gear alone nothing of the title's is touched.
const fn places_hooks(asked: bool, parts: u32) -> bool {
    asked && parts & REST != 0
}

/// Whether the brain itself decides on the rates and the detail that
/// `crate::load_governor` has: never two masters.
pub(crate) fn governs() -> bool {
    has(REST) || has(DETAIL)
}

/// What the switch says. Read once.
fn said_at_start() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| {
        on_or_off(["XIAOHU_BRAIN", "VICTORY_BRAIN"], xiaohu_core::menu_defaults::ADAPTIVE_FRAME)
    })
}

/// What the switch `names` says; `unset` if nothing, off if it is no word of a switch.
fn on_or_off(names: [&str; 2], unset: bool) -> bool {
    said(names).map_or(unset, |word| {
        xiaohu_core::switch::on_off(xiaohu_core::switch::unquoted(&word)).unwrap_or_else(|| {
            tracing::warn!("{}: {word:?} is neither on nor off; off", names[0]);
            false
        })
    })
}

/// Whether the brain is on.
#[inline]
pub fn on() -> bool {
    // (Who sees it off sees the cut that came before: [`rests_end`].)
    match SWITCH.load(Acquire) {
        UNREAD => read(),
        now => now == ON,
    }
}

#[cold]
fn read() -> bool {
    let on = said_at_start();
    if SWITCH
        .compare_exchange(UNREAD, if on { ON } else { OFF }, Relaxed, Relaxed)
        .is_ok()
        && on
    {
        crate::moment::want();
        tracing::info!(parts = %part_names(parts()), "brain: on, asked for at the start (XIAOHU_BRAIN)");
    }
    SWITCH.load(Relaxed) == ON
}

/// Reads the switches. Once, before the title runs.
pub fn init() {
    on();
    skip_hidden();
    neural();
    // (Its file and its thread are made here, not on a thread that submits.)
    crate::tick_trace::on();
}

/// Whether "Neural forecast" is on. It does nothing without a hold.
#[inline]
pub(crate) fn neural() -> bool {
    match NEURAL.load(Relaxed) {
        UNREAD => read_neural(),
        now => now == ON,
    }
}

#[cold]
fn read_neural() -> bool {
    let on = on_or_off(
        ["XIAOHU_BRAIN_NEURAL", "VICTORY_BRAIN_NEURAL"],
        xiaohu_core::menu_defaults::NEURAL_FORECAST,
    );
    let to = if on { ON } else { OFF };
    if NEURAL.compare_exchange(UNREAD, to, Relaxed, Relaxed).is_ok() && on {
        tracing::info!("neural forecast: asked for at the start (XIAOHU_BRAIN_NEURAL)");
    }
    NEURAL.load(Relaxed) == ON
}

/// Turns "Neural forecast" on or off, also while the title runs: from its next tick on.
pub fn ask_neural(wanted: bool) {
    if neural() == wanted {
        return;
    }
    NEURAL.store(if wanted { ON } else { OFF }, Relaxed);
    tracing::info!(on = wanted, "neural forecast: asked for while the game runs (XIAOHU_BRAIN_NEURAL)");
}

/// Whether "Skip what you can't see" is on.
fn skip_hidden() -> bool {
    match SKIP_HIDDEN.load(Acquire) {
        UNREAD => read_skip_hidden(),
        now => now == ON,
    }
}

#[cold]
fn read_skip_hidden() -> bool {
    let on = on_or_off(
        ["XIAOHU_SKIP_HIDDEN", "VICTORY_SKIP_HIDDEN"],
        xiaohu_core::menu_defaults::SKIP_HIDDEN,
    );
    let to = if on { ON } else { OFF };
    if SKIP_HIDDEN.compare_exchange(UNREAD, to, AcqRel, Relaxed).is_ok() && on {
        skip_hidden_says("asked for at the start");
    }
    SKIP_HIDDEN.load(Relaxed) == ON
}

/// Turns "Skip what you can't see" on or off, also while the title runs: from its next
/// frame on.
pub fn ask_skip_hidden(wanted: bool) {
    if skip_hidden() == wanted {
        return;
    }
    SKIP_HIDDEN.store(if wanted { ON } else { OFF }, Release);
    skip_hidden_says("asked for while the game runs");
}

fn skip_hidden_says(when: &str) {
    let on = skip_hidden();
    if names_parts() {
        tracing::info!(on, "skip hidden: {when}, and does nothing: XIAOHU_BRAIN_PARTS says what acts");
        return;
    }
    if on {
        // The guard goes by it.
        crate::moment::want();
    }
    tracing::info!(on, "skip hidden: {when} (XIAOHU_SKIP_HIDDEN)");
}

/// Turns the brain on or off, also while the title runs. Off gives everything
/// back in the next frame.
pub fn ask(wanted: bool) {
    if on() == wanted {
        return;
    }
    if !wanted {
        rests_end();
    }
    let (from, to) = if wanted { (OFF, ON) } else { (ON, OFF) };
    if SWITCH.compare_exchange(from, to, AcqRel, Relaxed).is_err() {
        if wanted {
            tracing::warn!(
                "brain: it stays off until the next start, something went wrong in this one"
            );
        }
        return;
    }
    gear_home();
    if wanted {
        crate::moment::want();
    } else {
        Orders::NONE.publish();
        crate::rests::follow(false);
    }
    tracing::info!(on = wanted, parts = %part_names(parts()), "brain: asked for while the game runs");
    if wanted && parts() & REST != 0 && !said_at_start() && crate::frame::current() > 0 {
        tracing::info!(
            "brain: if it was off at the start, the faces, the wind, the unseen water and the puddles rest only from the next start on"
        );
    }
}

/// The brain's rests are about to end, said on any thread. Until its next frame
/// begins, what rested by its plan goes on asking, and would be answered by the
/// old turns of `crate::turns`, which know nothing of the beat: everything runs
/// in full for a while. (That comes before the switch changes.) What a decision
/// under way at this moment still publishes, the next one takes back.
fn rests_end() {
    turns::cut();
}

/// The device is lost, or a fault of our own: off until the next start.
pub(crate) fn give_up(why: &str) {
    if !on() {
        return;
    }
    rests_end();
    if SWITCH.swap(GONE, AcqRel) != GONE {
        Orders::NONE.publish();
        crate::rests::follow(false);
        gear_home();
        tracing::warn!("brain: off until the next start: {why}");
    }
}

fn parse_parts(text: &str) -> Option<u32> {
    let mut parts = 0;
    for word in xiaohu_core::switch::unquoted(text)
        .split(',')
        .map(str::trim)
        .filter(|w| !w.is_empty())
    {
        parts |= PART_WORDS
            .iter()
            .find(|(name, _)| word.eq_ignore_ascii_case(name))?
            .1;
    }
    Some(parts)
}

fn part_names(parts: u32) -> String {
    let names: Vec<&str> = PART_WORDS
        .iter()
        .filter(|(_, bit)| parts & bit != 0)
        .map(|(name, _)| *name)
        .collect();
    if names.is_empty() {
        "none".to_owned()
    } else {
        names.join(",")
    }
}

fn parts() -> u32 {
    match PARTS.load(Acquire) {
        PARTS_UNREAD => read_parts(),
        parts => parts,
    }
}

#[cold]
fn read_parts() -> u32 {
    let named = said(["XIAOHU_BRAIN_PARTS", "VICTORY_BRAIN_PARTS"]).and_then(|text| {
        let parts = parse_parts(&text);
        if parts.is_none() {
            tracing::warn!("XIAOHU_BRAIN_PARTS: {text:?} is not a list of rest, hold, gear, detail, unseen and tight; as if it were not set");
        }
        parts
    });
    if named.is_some() {
        NAMED.store(true, Relaxed);
    }
    let _ = PARTS.compare_exchange(PARTS_UNREAD, named.unwrap_or(USUAL_PARTS), Release, Relaxed);
    PARTS.load(Relaxed)
}

/// Whether the player named the parts.
fn names_parts() -> bool {
    parts();
    NAMED.load(Relaxed)
}

fn has(part: u32) -> bool {
    on() && parts() & part != 0
}

/// Whether draws nobody would see may be left out (`crate::unseen`).
pub(crate) fn unseen() -> bool {
    has(UNSEEN)
}

/// Whether that part is named, whether or not the brain is on.
pub(crate) fn names_unseen() -> bool {
    parts() & UNSEEN != 0
}

/// Whether the title's mesh groups may go through a closer test (`crate::tight_cull`).
pub(crate) fn tight() -> bool {
    if names_parts() { has(TIGHT) } else { skip_hidden() }
}

/// Blocks that sit out by `XIAOHU_AT="3000 block=<name>"`.
static BLOCKS_OUT: AtomicU32 = AtomicU32::new(0);
/// The frame plan has a say in what rests: the self-check, which lets blocks
/// sit out of its own accord, keeps out of such a run for good.
static BY_HAND: AtomicBool = AtomicBool::new(false);
/// `XIAOHU_AT="3000 three=2"` or `3`; 0: by the rule.
static FORCED: AtomicU8 = AtomicU8::new(0);

/// A step of the frame plan (`crate::frameplan`); false: not one of ours.
pub(crate) fn ask_word(what: &str, value: &str) -> bool {
    match what {
        "brain" => {
            let Some(wanted) = xiaohu_core::switch::on_off(value) else {
                return false;
            };
            ask(wanted);
        }
        "neural" => {
            let Some(wanted) = xiaohu_core::switch::on_off(value) else {
                return false;
            };
            ask_neural(wanted);
        }
        "three" => {
            let Ok(count @ (0 | 2 | 3)) = value.parse::<u8>() else {
                return false;
            };
            FORCED.store(count, Relaxed);
        }
        "block" => {
            let out = Rest::ALL
                .into_iter()
                .find(|who| who.name() == value)
                .map(Rest::bit);
            if out.is_none() && value != "none" {
                return false;
            }
            BY_HAND.store(true, Relaxed);
            BLOCKS_OUT.store(out.unwrap_or(0), Relaxed);
        }
        _ => {
            let Some((_, bit)) = PART_WORDS.iter().find(|(name, _)| *name == what) else {
                return false;
            };
            let Some(wanted) = xiaohu_core::switch::on_off(value) else {
                return false;
            };
            if *bit == UNSEEN && !crate::unseen::configured() {
                // Its hook is placed at the start only.
                return false;
            }
            if *bit == TIGHT && !names_parts() {
                ask_skip_hidden(wanted);
                return true;
            }
            let have = parts();
            if *bit == REST {
                BY_HAND.store(true, Relaxed);
                if !wanted {
                    rests_end();
                }
            }
            PARTS.store(if wanted { have | bit } else { have & !bit }, Release);
            if *bit == GEAR {
                gear_home();
            }
            if *bit == REST && !wanted {
                turns::publish(0);
                FLAGS.fetch_and(!(flag::RESTS | flag::FACES), Relaxed);
                crate::rests::follow(false);
            }
        }
    }
    true
}

// ------------------------------------------------- what everybody else reads

/// Bits of [`FLAGS`].
mod flag {
    /// Work may rest in these frames, whether or not in this one.
    pub(super) const RESTS: u32 = 1;
    /// The faces too.
    pub(super) const FACES: u32 = 2;
    pub(super) const DETAIL: u32 = 4;
    /// What frame generation may do with its factor (`crate::guard`).
    pub(super) const PLAYERS_GEAR: u32 = 8;
    pub(super) const GEAR_FREE: u32 = 16;
    /// The queue in front of the card has been short for a while.
    pub(super) const SHORT_QUEUE: u32 = 32;
}

/// What is decided for a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Orders {
    /// `crate::turns::plan`'s word.
    plan: u64,
    flags: u32,
    /// 0: no hold.
    hold_us: u32,
}

impl Orders {
    /// The title's own way in everything.
    const NONE: Self = Self {
        plan: 0,
        flags: flag::PLAYERS_GEAR,
        hold_us: 0,
    };

    fn publish(self) {
        turns::publish(self.plan);
        FLAGS.store(self.flags, Relaxed);
        if HOLD_US.swap(self.hold_us, Relaxed) != 0 && self.hold_us == 0 {
            // A tick that waits now looks again.
            crate::reflex::hold::news();
        }
        if self.flags & flag::PLAYERS_GEAR != 0 {
            // Behind it the rule begins from the player's own ([`gear`]).
            RULE.store(RULE_SILENT, Relaxed);
        }
    }
}

static FLAGS: AtomicU32 = AtomicU32::new(Orders::NONE.flags);
static HOLD_US: AtomicU32 = AtomicU32::new(0);

/// The flags in force. None of the orders outlives the frames they are for:
/// when nobody settles a frame any more ([`decide`] comes no more either), all
/// is the title's own way.
fn flags() -> u32 {
    if crate::guard::is_settled() {
        FLAGS.load(Relaxed)
    } else {
        Orders::NONE.flags
    }
}

fn flagged(bit: u32) -> bool {
    on() && flags() & bit != 0
}

/// Whether `crate::turns` goes by the brain's plan.
#[inline]
pub(crate) fn plans() -> bool {
    has(REST)
}

/// Whether work of no use to the picture is left out now.
pub(crate) fn rests() -> bool {
    flagged(flag::RESTS)
}

/// How often a second `who` runs now; `None`: the brain says nothing.
pub(crate) fn rate(who: Work) -> Option<u32> {
    if on() { rate_by(who, flags()) } else { None }
}

/// The caches turn over as on the console. What rests in single frames gets a
/// lower rate than that: at 30 a second a frame over 31.8 ms would never rest.
const fn rate_by(who: Work, flags: u32) -> Option<u32> {
    if flags & flag::RESTS == 0 {
        return None;
    }
    match who {
        Work::LightCache => Some(30),
        Work::LightCheck | Work::Water => Some(20),
        // (Some of their nets step once a run.)
        Work::Faces if flags & flag::FACES != 0 => Some(30),
        Work::Faces => None,
    }
}

/// Whether "less detail while driving fast" counts as asked for now.
pub fn cuts_detail() -> bool {
    flagged(flag::DETAIL)
}

/// The part of the usual object detail that is left (`f32` bits), as
/// `xiaohu_hle::fast_detail` has it.
static DETAIL_LEFT: AtomicU32 = AtomicU32::new(0x3f80_0000);

/// Tells the brain the part of the usual object detail that is left.
pub fn note_detail(part: f32) {
    DETAIL_LEFT.store(part.to_bits(), Relaxed);
}

/// Whether there can be a hold: its frames are counted from here on.
pub(crate) fn may_hold() -> bool {
    has(HOLD)
}

/// How much work the card should have in front of it when a frame has been
/// sent, in microseconds. `None`: no hold now. Asked before a game tick, which
/// is ahead of the render thread and its [`decide`]: what the last tick saw
/// counts from the very next one on.
pub fn hold_target_us() -> Option<u64> {
    let us = HOLD_US.load(Relaxed);
    (us != 0 && on() && !crate::guard::own_way_before_tick()).then_some(u64::from(us))
}

/// Whether the brain chooses between 2x and 3x.
pub(crate) fn gears() -> bool {
    has(GEAR)
}

/// Whether two pictures are generated to each frame now, not one. `None`: what
/// the player asked for (a cutscene, a menu, the brain or its gear part off).
pub(crate) fn three() -> Option<bool> {
    if !gears() {
        return None;
    }
    three_by(flags(), FORCED.load(Relaxed), by_rule(RULE.load(Relaxed)))
}

const fn three_by(flags: u32, forced: u8, by_rule: Option<bool>) -> Option<bool> {
    if flags & flag::PLAYERS_GEAR != 0 {
        return None;
    }
    match forced {
        2 => Some(false),
        3 => Some(true),
        _ => by_rule,
    }
}

// ------------------------------------------------------- what others note

/// Times of frames at the card, from the threads that see them to the render
/// thread: 24 bits of microseconds, then 32 of the frame's number (0: not
/// known), then the highest bit. A slot is empty when it has been read.
static TIMES: [AtomicU64; 32] = [const { AtomicU64::new(0) }; 32];
static TIMES_NEXT: AtomicU32 = AtomicU32::new(0);
const TIME_BITS: u32 = 24;

fn note_time(begun: u32, us: u64) {
    let word = (1 << 63) | (u64::from(begun) << TIME_BITS) | us.min((1 << TIME_BITS) - 1);
    let at = TIMES_NEXT.fetch_add(1, Relaxed) as usize;
    TIMES[at % TIMES.len()].store(word, Relaxed);
}

/// The next time noted, the reader being at `at`.
fn next_time(at: &mut u32) -> Option<(u32, u32)> {
    let next = TIMES_NEXT.load(Relaxed);
    if *at == next {
        return None;
    }
    if next.wrapping_sub(*at) > TIMES.len() as u32 {
        // The oldest are gone.
        *at = next.wrapping_sub(TIMES.len() as u32);
    }
    let word = TIMES[*at as usize % TIMES.len()].swap(0, Relaxed);
    if word == 0 {
        // Numbered, not written yet.
        return None;
    }
    *at = at.wrapping_add(1);
    Some((
        (word >> TIME_BITS) as u32,
        (word & ((1 << TIME_BITS) - 1)) as u32,
    ))
}

/// The frame of the title each of the last batches of pictures belongs to: the
/// batch's number and the frame's, 32 bits each.
static BATCHES: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];

/// The pictures of `batch` were made to the frame the render thread began as
/// number `begun` (`crate::turns::recording`).
pub(crate) fn note_batch(batch: u64, begun: u64) {
    if on() {
        let word = (batch << 32) | u64::from(begun as u32);
        BATCHES[(batch % BATCHES.len() as u64) as usize].store(word, Relaxed);
    }
}

fn begun_of(batch: u64) -> u32 {
    let word = BATCHES[(batch % BATCHES.len() as u64) as usize].load(Relaxed);
    if (word >> 32) as u32 == batch as u32 {
        word as u32
    } else {
        0
    }
}

/// The card had the first picture of `batch` done `us` after that of the batch
/// before: the time it took for the later one's frame.
pub(crate) fn note_generated(batch: u64, us: u64) {
    if on() {
        note_time(begun_of(batch), us);
    }
}

/// The even-show pacer (`crate::dlssfg`) runs, and says when the card is done.
static PACED: AtomicBool = AtomicBool::new(true);

/// Pictures were generated to a present of the title's, `step` after the one
/// before it. Without the pacer (`paced`; FSR, or even frames turned off)
/// nobody notes the ends at the card, and this is the time for a frame: the
/// same while the card is the limit, but of no use to compare single frames.
pub(crate) fn note_step(step: Duration, paced: bool) {
    if !on() {
        return;
    }
    PACED.store(paced, Relaxed);
    let us = step.as_micros() as u64;
    if !paced && us != 0 && us < SILENT_US {
        note_time(0, us);
    }
}

/// `count` presents of the title's have landed. Without frame generation of
/// ours the time between two is the card's for a frame.
pub(crate) fn note_landed(count: u32) {
    static LAST_US: AtomicU64 = AtomicU64::new(0);
    if count == 0 || !on() || crate::dlssfg::generated_each() != 0 {
        return;
    }
    let now = crate::host::now_us();
    let last = LAST_US.swap(now, Relaxed);
    let took = now.saturating_sub(last);
    if last != 0 && took < SILENT_US {
        note_time(0, took / u64::from(count));
    }
}

// ----------------------------------------------------------------- figures

/// Without a time for this long nothing is known of the frames.
const SILENT_US: u64 = 500_000;

/// The median of `values`, which are few.
fn median(values: &[f32]) -> f32 {
    let mut sorted = [0.0f32; 15];
    let sorted = &mut sorted[..values.len().min(15)];
    let len = sorted.len();
    sorted.copy_from_slice(&values[..len]);
    sorted.sort_unstable_by(f32::total_cmp);
    if len == 0 { 0.0 } else { sorted[len / 2] }
}

/// The card's time for a frame, in ms: a quarter of each new one, which counts
/// as at most a quarter over and a fifth under the median of the last fifteen.
#[derive(Clone, Copy, Debug)]
struct Smooth {
    last: [f32; 15],
    seen: usize,
    median: f32,
    value: f32,
}

impl Smooth {
    /// Times before it says anything.
    const LEAST: usize = 5;

    const fn new() -> Self {
        Self {
            last: [0.0; 15],
            seen: 0,
            median: 0.0,
            value: 0.0,
        }
    }

    fn push(&mut self, ms: f32) {
        self.last[self.seen % self.last.len()] = ms;
        self.seen += 1;
        self.median = median(&self.last[..self.seen.min(self.last.len())]);
        let ms = ms.clamp(self.median * 0.8, self.median * 1.25);
        self.value = if self.seen == 1 {
            ms
        } else {
            self.value * 0.75 + ms * 0.25
        };
    }
}

/// A yes or no that changes only when the other has held for a time.
#[derive(Clone, Copy, Debug, Default)]
struct Slow {
    is: bool,
    against: f32,
}

impl Slow {
    /// `now`: yes, no, or neither (between two limits); `dt` seconds on.
    fn step(&mut self, now: Option<bool>, dt: f32, to_yes: f32, to_no: f32) -> bool {
        if now != Some(!self.is) {
            self.against = 0.0;
            return self.is;
        }
        self.against += dt;
        let long = if self.is { to_no } else { to_yes };
        if self.against >= long {
            *self = Self {
                is: !self.is,
                against: 0.0,
            };
        }
        self.is
    }
}

/// Yes over `over`, no under `under`, neither between them.
fn between(value: f32, over: f32, under: f32) -> Option<bool> {
    if value > over {
        Some(true)
    } else if value < under {
        Some(false)
    } else {
        None
    }
}

/// Sum over the blocks in `mask`.
fn worth_of(mask: u32, worth: &[f32; KINDS]) -> f32 {
    worth
        .iter()
        .enumerate()
        .filter(|(k, _)| mask & (1 << k) != 0)
        .map(|(_, ms)| ms)
        .sum()
}

// --------------------------------------------------------------- the table

/// Which blocks rest in which third of the frames.
#[derive(Clone, Copy, Debug)]
struct Table {
    thirds: [u32; BEAT],
    /// Blocks that ask and are in no third, and for how many frames so.
    others: u32,
    others_for: u32,
    made_us: u64,
    /// Nothing rests before this frame: a block that changed its third could
    /// otherwise rest in two frames that follow each other.
    from: u64,
    made: u32,
}

impl Table {
    /// Frames for which the same blocks have to ask before they get a place.
    const STEADY: u32 = 60;
    const BETWEEN_US: u64 = 10_000_000;
    /// Two thirds this many ms apart are uneven, and a new table has to be
    /// better by this much.
    const UNEVEN: f32 = 0.3;
    const BETTER: f32 = 0.1;

    const fn new() -> Self {
        Self {
            thirds: [0; BEAT],
            others: 0,
            others_for: 0,
            made_us: 0,
            from: 0,
            made: 0,
        }
    }

    /// Each block of `asked`, the heaviest first, into the lightest third.
    fn shared_out(asked: u32, worth: &[f32; KINDS]) -> [u32; BEAT] {
        let mut left = asked;
        let mut thirds = [0u32; BEAT];
        let mut weight = [0.0f32; BEAT];
        while let Some(heaviest) = (0..KINDS)
            .filter(|k| left & (1 << k) != 0)
            .reduce(|a, b| if worth[b] > worth[a] { b } else { a })
        {
            let lightest = (1..BEAT).fold(0, |a, b| if weight[b] < weight[a] { b } else { a });
            thirds[lightest] |= 1 << heaviest;
            weight[lightest] += worth[heaviest].max(0.001);
            left &= !(1 << heaviest);
        }
        thirds
    }

    /// Between the heaviest third and the lightest, in ms, of what `asked`.
    fn spread(thirds: &[u32; BEAT], asked: u32, worth: &[f32; KINDS]) -> f32 {
        let weight = thirds.map(|mask| worth_of(mask & asked, worth));
        weight.iter().fold(0.0f32, |a, b| a.max(*b))
            - weight.iter().fold(f32::MAX, |a, b| a.min(*b))
    }

    fn all(&self) -> u32 {
        self.thirds.iter().fold(0, |all, mask| all | mask)
    }

    /// One frame in which work may rest; `asked` lately. True: another table.
    /// One that has left keeps its place: it costs nothing there.
    fn step(&mut self, asked: u32, worth: &[f32; KINDS], begun: u64, now_us: u64) -> bool {
        let others = asked & !self.all();
        self.others_for = if others != 0 && others == self.others {
            self.others_for + 1
        } else {
            0
        };
        self.others = others;
        if begun % BEAT as u64 != 0 {
            return false;
        }
        let newcomers = others != 0 && self.others_for >= Self::STEADY;
        let spread = Self::spread(&self.thirds, asked, worth);
        let rested = self.made == 0 || now_us.saturating_sub(self.made_us) >= Self::BETWEEN_US;
        if !rested || !(newcomers || spread > Self::UNEVEN) {
            return false;
        }
        let thirds = Self::shared_out(asked, worth);
        if thirds == self.thirds
            || (!newcomers && Self::spread(&thirds, asked, worth) > spread - Self::BETTER)
        {
            return false;
        }
        self.thirds = thirds;
        (self.others, self.others_for) = (0, 0);
        self.made_us = now_us;
        self.from = begun + BEAT as u64;
        self.made += 1;
        true
    }

    /// The thirds without the blocks in `out`.
    fn without(&self, out: u32) -> [u32; BEAT] {
        self.thirds.map(|mask| mask & !out)
    }
}

// ---------------------------------------------------------- the self-check

/// What a frame was good for in a try.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Nothing,
    /// The block of the try rests in its third.
    Rests,
    /// It sits out.
    Out,
}

/// One phase of a try: by how much the block's frames differed from those
/// beside them.
#[derive(Clone, Copy, Debug)]
struct Figures {
    values: [f32; Figures::MOST],
    n: usize,
}

impl Figures {
    /// More than a phase has.
    const MOST: usize = 96;

    const fn new() -> Self {
        Self {
            values: [0.0; Self::MOST],
            n: 0,
        }
    }

    fn add(&mut self, v: f32) {
        if let Some(place) = self.values.get_mut(self.n) {
            *place = v;
            self.n += 1;
        }
    }

    /// The mean without the lowest and the highest fifth, and the square of
    /// its error. A frame's end at the card comes milliseconds early or late
    /// now and then. In real traces a limit on each value took a quarter off a
    /// block's worth; this one is off by 0.02 ms at most, and no less sure.
    fn middle(&self) -> (f32, f32) {
        let mut sorted = self.values;
        let sorted = &mut sorted[..self.n];
        if sorted.is_empty() {
            return (0.0, f32::MAX);
        }
        sorted.sort_unstable_by(f32::total_cmp);
        let n = self.n as f32;
        let cut = self.n / 5;
        let middle = &sorted[cut..self.n - cut];
        let mean = middle.iter().sum::<f32>() / middle.len() as f32;
        // (The error by the values with those cut off put to the edges.)
        let (low, high) = (middle[0], middle[middle.len() - 1]);
        let mut around = 0.0;
        for v in sorted.iter() {
            around += v.clamp(low, high) / n;
        }
        let mut spread = 0.0;
        for v in sorted.iter() {
            let off = v.clamp(low, high) - around;
            spread += off * off / (n - 1.0).max(1.0);
        }
        let part = middle.len() as f32 / n;
        (mean, spread / (part * part * n))
    }
}

const _: () = assert!(Learn::FRAMES as usize / BEAT <= Figures::MOST);

/// One try of one block.
#[derive(Clone, Copy, Debug)]
struct Try {
    who: usize,
    third: u64,
    /// Frames counted so far.
    frames: u32,
    rests: Figures,
    out: Figures,
}

/// What each block is worth, found while the game is played. No stamps at the
/// card: a frame is compared with the frame before and the one after, which
/// have other places in the beat, so that neither the scene nor the time of day
/// is in it.
#[derive(Debug)]
struct Learn {
    /// What a frame in which the block rests is shorter by, in ms: the
    /// estimate, then what was found.
    worth: [f32; KINDS],
    /// Worth nothing: they never rest again in this run.
    dropped: u32,
    tries: [u32; KINDS],
    /// Each try by the inverse of its error's square: summed, and the weights.
    sums: [(f32, f32); KINDS],
    last: [[f32; 4]; KINDS],
    trying: Option<Try>,
    /// The next frame that may count, and when the next late try is due.
    quiet_to: u64,
    next_us: u64,
    phases: [(u64, Phase); Learn::KEPT],
    took: [(u64, f32); Learn::KEPT],
}

/// A block the self-check has thrown out.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Dropped {
    who: usize,
    worth: f32,
    error: f32,
}

impl Learn {
    const KEPT: usize = 64;
    /// Frames a block rests, and then sits out, in a try.
    const FRAMES: u32 = 240;
    /// The card is so many frames behind at most.
    const TAIL: u32 = 8;
    /// Tries before anything is decided, and as many at most until it is.
    const FIRST_TRIES: u32 = 4;
    const MOST_TRIES: u32 = 40;
    /// Known this well a block's worth is settled, whatever it is.
    const SURE_MS: f32 = 0.03;
    const LATER_US: u64 = 600_000_000;
    /// Behind another table or gear nothing counts for so many frames.
    const QUIET: u64 = 60;
    const LEAST_MS: f32 = 0.10;

    fn new() -> Self {
        Self {
            worth: Rest::ALL.map(Rest::prior_ms),
            dropped: 0,
            tries: [0; KINDS],
            sums: [(0.0, 0.0); KINDS],
            last: [[0.0; 4]; KINDS],
            trying: None,
            quiet_to: 0,
            next_us: 0,
            phases: [(0, Phase::Nothing); Self::KEPT],
            took: [(0, 0.0); Self::KEPT],
        }
    }

    /// Something else changes the frames' time now.
    fn quiet(&mut self, begun: u64) {
        self.quiet_to = begun + Self::QUIET;
        self.trying = None;
    }

    /// What block `k` is worth by all of its tries, and the error of that.
    fn found(&self, k: usize) -> (f32, f32) {
        let (sum, weight) = self.sums[k];
        (sum / weight, weight.recip().sqrt())
    }

    /// Whether more tries would change nothing: the block is surely worth its
    /// rest, or its worth is known as well as it needs to be. (One that is
    /// surely worth nothing is thrown out.)
    fn settled(&self, k: usize) -> bool {
        if self.tries[k] < Self::FIRST_TRIES {
            return false;
        }
        let (worth, error) = self.found(k);
        self.tries[k] >= Self::MOST_TRIES
            || error <= Self::SURE_MS
            || worth - 2.0 * error > Self::LEAST_MS
    }

    fn choose(&mut self, thirds: &[u32; BEAT], asked: u32, now_us: u64) {
        let placed = thirds.iter().fold(0, |all, mask| all | mask);
        let there = |k: &usize| placed & asked & !self.dropped & (1 << k) != 0;
        let fewest = |all: bool| {
            (0..KINDS)
                .filter(there)
                .filter(|&k| all || !self.settled(k))
                .min_by_key(|&k| self.tries[k])
        };
        // Those not settled one after the other, then one now and again.
        let late = now_us >= self.next_us;
        let Some(who) = fewest(false).or_else(|| late.then(|| fewest(true)).flatten()) else {
            return;
        };
        let Some(third) = thirds.iter().position(|mask| mask & (1 << who) != 0) else {
            return;
        };
        self.phases = [(0, Phase::Nothing); Self::KEPT];
        self.trying = Some(Try {
            who,
            third: third as u64,
            frames: 0,
            rests: Figures::new(),
            out: Figures::new(),
        });
    }

    /// Frame `begun`; `counts`: work rests as planned. The blocks that sit out
    /// in it, and one that has just been thrown out.
    fn step(
        &mut self,
        begun: u64,
        now_us: u64,
        counts: bool,
        thirds: &[u32; BEAT],
        asked: u32,
    ) -> (u32, Option<Dropped>) {
        let counts = counts && begun >= self.quiet_to;
        if counts && self.trying.is_none() {
            self.choose(thirds, asked, now_us);
        }
        let mut phase = Phase::Nothing;
        let mut out = 0;
        let mut found = None;
        if let Some(mut now) = self.trying.take() {
            now.frames += u32::from(counts);
            let left_out = (Self::FRAMES + 1..=2 * Self::FRAMES).contains(&now.frames);
            if counts && left_out {
                out = 1 << now.who;
            }
            if counts && now.frames <= 2 * Self::FRAMES {
                phase = if left_out { Phase::Out } else { Phase::Rests };
            }
            if now.frames >= 2 * Self::FRAMES + Self::TAIL {
                found = self.finish(now, now_us);
            } else if asked & (1 << now.who) != 0 {
                self.trying = Some(now);
            }
            // (One that has stopped asking: the try says nothing.)
        }
        self.phases[(begun % Self::KEPT as u64) as usize] = (begun, phase);
        (out, found)
    }

    /// The card took `ms` for frame `begun`; `usual`: the median.
    fn took(&mut self, begun: u64, ms: f32, usual: f32) {
        self.took[(begun % Self::KEPT as u64) as usize] = (begun, ms);
        let Some(first) = begun.checked_sub(2) else {
            return;
        };
        let Some(now) = &mut self.trying else { return };
        let frames = [first, first + 1, first + 2];
        if frames[1] % BEAT as u64 != now.third {
            return;
        }
        let place = |frame: u64| (frame % Self::KEPT as u64) as usize;
        let took = frames.map(|frame| self.took[place(frame)]);
        let phases = frames.map(|frame| self.phases[place(frame)]);
        let whole = (0..BEAT).all(|i| {
            took[i].0 == frames[i]
                && phases[i].0 == frames[i]
                && phases[i].1 != Phase::Nothing
                && took[i].1 <= usual * 1.4
        });
        if !whole {
            return;
        }
        let against = took[1].1 - (took[0].1 + took[1].1 + took[2].1) / 3.0;
        match phases[1].1 {
            Phase::Rests => now.rests.add(against),
            Phase::Out => now.out.add(against),
            Phase::Nothing => {}
        }
    }

    fn finish(&mut self, done: Try, now_us: u64) -> Option<Dropped> {
        let who = done.who;
        let least = Self::FRAMES as usize / BEAT / 2;
        if done.rests.n < least || done.out.n < least {
            // Too few frames in a row to say anything: tried again.
            return None;
        }
        let ((out, out_error2), (rests, rests_error2)) = (done.out.middle(), done.rests.middle());
        // (A third of the difference is in the mean of the three frames.)
        let worth = 1.5 * (out - rests);
        let error2 = (2.25 * (out_error2 + rests_error2)).max(1e-5);
        let (sum, weight) = &mut self.sums[who];
        *sum += worth / error2;
        *weight += 1.0 / error2;
        let (worth_now, error) = self.found(who);
        self.last[who][(self.tries[who] % 4) as usize] = worth;
        self.tries[who] += 1;
        self.next_us = now_us + Self::LATER_US;
        if self.tries[who] < Self::FIRST_TRIES {
            return None;
        }
        if worth_now + 2.0 * error < Self::LEAST_MS {
            self.dropped |= 1 << who;
            return Some(Dropped {
                who,
                worth: worth_now,
                error,
            });
        }
        self.worth[who] = worth_now.max(0.02);
        None
    }
}

// ----------------------------------------------------------------- the hold

/// How deep the card's queue is to stay, as a share of a frame.
#[derive(Clone, Copy, Debug)]
struct Share {
    part: f32,
    /// When it last changed.
    changed_us: u64,
    /// Since when the queue has been too short for the even pictures; 0: not.
    lacks_us: u64,
    /// The last frames in which the card nearly ran dry.
    dry: [u64; 3],
    /// Since when the queue has been short; 0: not.
    short_us: u64,
}

impl Share {
    /// Under some 12 ms the card stands in the title's pause in the middle of a
    /// frame, and the frames wait on the title's side instead
    /// (`crate::reflex::hold`, `LEAST_US`).
    const START: f32 = 0.60;
    const MOST: f32 = 0.75;
    const UP: f32 = 0.05;
    const DOWN: f32 = 0.01;
    const DOWN_US: u64 = 5_000_000;
    const TARGET_US: [f32; 2] = [12_000.0, 16_000.0];
    const DRY_US: f32 = 3_000.0;
    /// Under this part of a frame the hold is seen to work. (Without one the
    /// queue is nearly a whole frame deep.)
    const SHORT: f32 = 0.85;
    const SHORT_FOR_US: u64 = 2_000_000;

    const fn new() -> Self {
        Self {
            part: Self::START,
            changed_us: 0,
            lacks_us: 0,
            dry: [0; 3],
            short_us: 0,
        }
    }

    /// The target for frames of `ms`, in microseconds.
    fn target_us(&self, ms: f32) -> u32 {
        (self.part * ms * 1000.0).clamp(Self::TARGET_US[0], Self::TARGET_US[1]) as u32
    }

    /// Whether the queue has been short for long enough, at frames of `ms`.
    fn short(&mut self, depth: Option<Depth>, ms: f32, now_us: u64) -> bool {
        let short = depth.is_some_and(|d| d.us <= Self::SHORT * ms * 1000.0);
        if !short {
            self.short_us = 0;
            return false;
        }
        if self.short_us == 0 {
            self.short_us = now_us;
        }
        now_us - self.short_us >= Self::SHORT_FOR_US
    }

    /// A frame with (`held`) or without a hold.
    fn step(&mut self, depth: Depth, held: bool, begun: u64, now_us: u64) {
        if !held {
            self.lacks_us = 0;
            self.dry = [0; 3];
            return;
        }
        if depth.last_us >= depth.least_us {
            self.lacks_us = 0;
        } else if self.lacks_us == 0 {
            self.lacks_us = now_us;
        }
        if depth.new && depth.last_us < Self::DRY_US {
            self.dry = [self.dry[1], self.dry[2], begun];
        }
        let dry = self.dry[0] != 0 && begun.saturating_sub(self.dry[0]) <= 60;
        let since = now_us.saturating_sub(self.changed_us);
        if since >= 1_000_000
            && (dry || (self.lacks_us != 0 && now_us - self.lacks_us >= 1_000_000))
        {
            self.part = (self.part + Self::UP).min(Self::MOST);
            self.changed_us = now_us;
            self.lacks_us = 0;
            self.dry = [0; 3];
        } else if self.part > Self::START && since >= Self::DOWN_US {
            self.part = (self.part - Self::DOWN).max(Self::START);
            self.changed_us = now_us;
        }
    }
}

/// The queue in front of the card (`crate::dlssfg::queue_ahead`).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Depth {
    /// Seen since the last frame began: what stands there from before is read
    /// again in every frame.
    new: bool,
    /// Smoothed, and as last seen.
    us: f32,
    last_us: f32,
    /// With less than this the pictures cannot be shown evenly behind lists.
    least_us: f32,
}

// ------------------------------------------------------------ the decision

/// What a frame begins with.
#[derive(Clone, Copy, Debug)]
struct Look {
    begun: u64,
    now_us: u64,
    /// `crate::moment::guard` and `crate::guard::now`.
    mask: Option<u32>,
    verdict: Verdict,
    /// `crate::turns::full_rate`.
    full: bool,
    /// Our own frame generation runs, and the even-show pacer with it.
    generates: bool,
    paced: bool,
    /// How long after it was sent the card had the last first picture done, and
    /// how long it should at least take, in microseconds.
    queue: Option<(f32, f32)>,
    /// The card's busy share of the last second, 0 to 1.
    busy: f32,
    /// The frame rate asked for.
    cap: Option<f32>,
    /// The blocks that asked lately.
    asked: u32,
    /// The parts that are on.
    parts: u32,
    /// Blocks that sit out by the frame plan, and whether it has a say in what
    /// rests at all: then no block is tried.
    out: u32,
    by_hand: bool,
    /// The part of the object detail that is left.
    detail: f32,
    /// This card is never to get less detail.
    keeps_detail: bool,
    /// Changes of the gear so far.
    gears: u32,
}

/// A frame's time at the card: its number (the low bits; 0 not known) and ms.
type Took = (u32, f32);

struct Brain {
    /// Where the next of [`TIMES`] is read.
    read: u32,
    last_us: u64,
    generates: bool,
    frame: Smooth,
    frame_us: u64,
    depth: Option<Depth>,
    depth_us: u64,
    /// The last reading of the queue ([`Look::queue`]).
    queue: Option<(f32, f32)>,
    /// Closed before this frame.
    closed_to: u64,
    /// The card is the limit; and there is a queue in front of it, which is
    /// what a hold can shorten: `crate::reflex::hold` sees for itself whether
    /// the card stands.
    bound: Slow,
    queued: Slow,
    need: Slow,
    /// When there was last room for everything, and how many times longer than
    /// usual there has to be room for it again: it was not for long.
    room_us: u64,
    patience: f32,
    faces: bool,
    table: Table,
    learn: Learn,
    share: Share,
    gears: u32,
    dropped: Option<Dropped>,
    said: Said,
}

impl Brain {
    /// "Less detail while driving fast" takes at most this from a frame, in ms,
    /// at this part of the usual detail.
    const DETAIL_WORTH: (f32, f32) = (1.4, 0.7);
    /// From this share of the time on the card is the limit, and under the
    /// second it is not. (Heavy places of our runs: 99 and 100 %; light ones 88
    /// to 95.)
    const BUSY: (f32, f32) = (0.96, 0.93);
    /// What goes with the rests and has no place in the beat, in ms a frame:
    /// the turnover of the light caches, their limits, the puddles.
    const BESIDE_MS: f32 = 0.30;
    /// Room that lasted no longer than this was none.
    const SOON_US: u64 = 60_000_000;
    const PATIENCE: f32 = 20.0;

    fn new() -> Self {
        Self {
            read: 0,
            last_us: 0,
            generates: false,
            frame: Smooth::new(),
            frame_us: 0,
            depth: None,
            depth_us: 0,
            queue: None,
            closed_to: 0,
            bound: Slow::default(),
            queued: Slow::default(),
            need: Slow::default(),
            room_us: 0,
            patience: 1.0,
            faces: false,
            table: Table::new(),
            learn: Learn::new(),
            share: Share::new(),
            gears: 0,
            dropped: None,
            said: Said::new(),
        }
    }

    /// The brain is turned on (again): what it has found of the blocks stays.
    fn starts(&mut self, begun: u64, now_us: u64) {
        self.last_us = 0;
        self.frame = Smooth::new();
        self.frame_us = 0;
        self.depth = None;
        self.closed_to = begun + BEAT as u64;
        self.bound = Slow::default();
        self.queued = Slow::default();
        self.need = Slow::default();
        self.table.from = self.closed_to;
        self.learn.quiet(begun);
        self.share = Share::new();
        self.said = Said {
            since_us: now_us,
            gears: self.gears,
            ..Said::new()
        };
    }

    /// What the card says of the frames and its queue. The time of a frame, if
    /// it is known.
    fn sees(&mut self, look: &Look, took: &[Took]) -> Option<f32> {
        if look.generates != self.generates {
            // Another way of counting.
            self.generates = look.generates;
            self.frame = Smooth::new();
            self.depth = None;
        }
        for &(begun, ms) in took {
            self.frame.push(ms);
            self.frame_us = look.now_us;
            let behind = (look.begun as u32).wrapping_sub(begun);
            if begun != 0 && u64::from(behind) < look.begun.min(Learn::KEPT as u64) {
                self.learn
                    .took(look.begun - u64::from(behind), ms, self.frame.median);
            }
        }
        // (Times in microseconds: two that follow each other are never the
        // same for long.)
        let queue = look.queue.filter(|_| look.generates);
        let new = queue.filter(|_| queue != self.queue);
        self.queue = queue;
        self.depth = match new {
            Some((us, least_us)) => {
                self.depth_us = look.now_us;
                Some(Depth {
                    new: true,
                    us: self.depth.map_or(us, |d| d.us * 0.75 + us * 0.25),
                    last_us: us,
                    least_us,
                })
            }
            None => self
                .depth
                .filter(|_| look.now_us.saturating_sub(self.depth_us) < SILENT_US)
                .map(|depth| Depth {
                    new: false,
                    ..depth
                }),
        };
        let known = self.frame.seen >= Smooth::LEAST
            && look.now_us.saturating_sub(self.frame_us) < SILENT_US;
        known.then_some(self.frame.value)
    }

    /// Whether the frames need what the brain can save: the card is the limit,
    /// or it would not keep the frame rate asked for with everything back.
    fn needs(&mut self, look: &Look, ms: f32, dt: f32) -> bool {
        // A queue in front of the card is not enough: in a light walk there are
        // 9 ms of it, and still the card stands for 1 to 3 ms of each frame,
        // waiting for the title. What it is spared then nobody gets.
        let busy = between(look.busy, Self::BUSY.0, Self::BUSY.1);
        let queued = self.depth.map(|depth| between(depth.us, 5_000.0, 3_000.0));
        self.queued.step(queued.unwrap_or(busy), dt, 1.0, 3.0);
        let limits = match (busy, queued) {
            (Some(false), _) | (_, Some(Some(false))) => Some(false),
            (Some(true), None | Some(Some(true))) => Some(true),
            _ => None,
        };
        // (The share comes once a second: two of them say no.)
        let to_no = if busy == Some(false) { 1.5 } else { 3.0 };
        let bound = self.bound.step(limits, dt, 1.0, to_no);
        let before = self.need.is;
        let now = match look.cap.filter(|fps| *fps > 0.0).map(|fps| 1000.0 / fps) {
            // The rate asked for is reached, or nearly.
            Some(asked) if ms <= asked * 1.08 => {
                let card = ms * look.busy;
                let most = asked * 0.92;
                if card > most {
                    Some(true)
                } else if card + 1.5 * self.saves(look) < most {
                    Some(false)
                } else {
                    None
                }
            }
            // (The card's limit has its own delay.)
            _ => {
                if bound || limits == Some(false) {
                    self.need = Slow {
                        is: bound,
                        against: 0.0,
                    };
                }
                None
            }
        };
        let need = self.need.step(now, dt, 1.0, 3.0 * self.patience);
        if before && !need {
            self.room_us = look.now_us;
        } else if need && !before {
            let soon = self.room_us != 0 && look.now_us - self.room_us < Self::SOON_US;
            self.patience = if soon {
                (self.patience * 2.0).min(Self::PATIENCE)
            } else {
                1.0
            };
        }
        need
    }

    /// What a frame is shorter by on average through the brain, in ms.
    fn saves(&self, look: &Look) -> f32 {
        let (most, at) = Self::DETAIL_WORTH;
        let detail = ((1.0 - look.detail) / (1.0 - at)).clamp(0.0, 1.0) * most;
        if look.parts & REST == 0 {
            return detail;
        }
        let blocks = worth_of(self.table.all() & !self.learn.dropped, &self.learn.worth);
        blocks / BEAT as f32 + Self::BESIDE_MS + detail
    }

    fn step(&mut self, look: &Look, took: &[Took]) -> Orders {
        let dt = if self.last_us == 0 {
            0.0
        } else {
            look.now_us.saturating_sub(self.last_us) as f32 / 1e6
        };
        let dt = dt.min(0.1);
        self.last_us = look.now_us;
        let ms = self.sees(look, took);
        // The guard. One closed frame closes three: a whole beat, so that
        // whatever rested is made anew.
        if look.mask != Some(0) || look.full {
            self.closed_to = self.closed_to.max(look.begun + BEAT as u64);
        }
        let open = look.begun >= self.closed_to;
        let mut flags = match look.verdict.generation {
            Generation::Asked => flag::PLAYERS_GEAR,
            Generation::Keep => 0,
            Generation::Free => flag::GEAR_FREE,
        };
        if look.mask.is_none() {
            flags = flag::PLAYERS_GEAR;
        }
        if ms.is_none() {
            // Without the frames' time nobody can say that 3x is right.
            flags = flag::PLAYERS_GEAR;
        }
        if look.gears != self.gears {
            self.gears = look.gears;
            self.learn.quiet(look.begun);
        }
        if ms.is_none() && open && look.verdict.generation != Generation::Asked {
            self.said.blind += 1;
        }
        let Some(ms) = ms.filter(|_| flags & flag::PLAYERS_GEAR == 0) else {
            // Nothing is known, or the title is left to itself.
            self.learn.step(
                look.begun,
                look.now_us,
                false,
                &self.table.thirds,
                look.asked,
            );
            self.share.short_us = 0;
            return Orders {
                plan: 0,
                flags,
                hold_us: 0,
            };
        };
        let need = self.needs(look, ms, dt);
        self.faces = if self.faces { ms <= 24.0 } else { ms < 23.0 };

        // Rest.
        let rests = open && need && look.parts & REST != 0;
        let mut plan = 0;
        if rests {
            flags |= flag::RESTS;
            if self.faces {
                flags |= flag::FACES;
            }
            let asked = look.asked & !self.learn.dropped;
            if self
                .table
                .step(asked, &self.learn.worth, look.begun, look.now_us)
            {
                self.learn.quiet(look.begun);
            }
        }
        let planned = rests && look.begun >= self.table.from && self.table.all() != 0;
        if look.by_hand || look.out != 0 {
            // A try under way would leave out a block of its own beside those.
            self.learn.quiet(look.begun);
        }
        let (out, dropped) = self.learn.step(
            look.begun,
            look.now_us,
            planned,
            &self.table.thirds,
            look.asked,
        );
        self.dropped = self.dropped.or(dropped);
        if planned {
            plan = turns::plan(self.table.without(out | look.out | self.learn.dropped));
        }

        // Less detail.
        if open && need && look.parts & DETAIL != 0 && !look.keeps_detail {
            flags |= flag::DETAIL;
        }

        // The queue.
        let depth = self.depth;
        if self.share.short(depth, ms, look.now_us) {
            flags |= flag::SHORT_QUEUE;
        }
        let mut hold_us = 0;
        let holds = look.parts & HOLD != 0 && look.verdict.hold && self.queued.is;
        if look.generates && !look.paced {
            // Nobody here knows the queue, and no picture goes behind a list:
            // the usual share, and `crate::reflex::hold` sees to the rest by
            // the ends it knows from every generator.
            if holds {
                hold_us = self.share.target_us(ms);
            }
        } else if let Some(depth) = depth {
            self.share.step(depth, holds, look.begun, look.now_us);
            if holds {
                hold_us = self.share.target_us(ms);
            }
        }
        Orders {
            plan,
            flags,
            hold_us,
        }
    }
}

/// Decides for the frame the render thread begins as number `begun`: the last
/// thing in `crate::turns::frame_begins`.
pub(crate) fn decide(begun: u64) {
    static RUNS: AtomicBool = AtomicBool::new(false);
    static BRAIN: Mutex<Option<Box<Brain>>> = Mutex::new(None);
    if !on() {
        if RUNS.load(Relaxed) && RUNS.swap(false, Relaxed) {
            Orders::NONE.publish();
            crate::rests::follow(false);
            turns::cut();
        }
        if tight() {
            // Settled here too, for `crate::tight_cull` to say more of.
            crate::brain_marks::set(begun, false, 0);
        }
        return;
    }
    // The render thread alone comes here: the lock is always free, and if it
    // were not, the orders in force would stay for a frame.
    let mut brain = match BRAIN.try_lock() {
        Ok(brain) => brain,
        Err(TryLockError::WouldBlock) => return,
        Err(TryLockError::Poisoned(_)) => {
            return give_up("a fault in the decision");
        }
    };
    let brain = brain.get_or_insert_with(|| Box::new(Brain::new()));
    let now_us = crate::host::now_us();
    if !RUNS.swap(true, Relaxed) {
        brain.starts(begun, now_us);
        // What was noted before it was turned off says nothing of now.
        brain.read = TIMES_NEXT.load(Relaxed);
    }
    let mut took = [(0u32, 0.0f32); 16];
    let mut count = 0;
    while count < took.len()
        && let Some((number, us)) = next_time(&mut brain.read)
    {
        took[count] = (number, us as f32 / 1000.0);
        count += 1;
    }
    let look = Look {
        begun,
        now_us,
        mask: crate::moment::guard(),
        verdict: crate::guard::now(),
        full: turns::full_rate(),
        generates: crate::dlssfg::generated_each() != 0,
        paced: PACED.load(Relaxed),
        queue: crate::dlssfg::queue_ahead().map(|q| (q.first_done_us as f32, q.least_us as f32)),
        busy: crate::moment::card_share(),
        cap: crate::frame::asked_fps().map(|fps| fps as f32),
        asked: turns::asked_lately(begun),
        parts: parts(),
        out: BLOCKS_OUT.load(Relaxed),
        by_hand: BY_HAND.load(Relaxed),
        detail: f32::from_bits(DETAIL_LEFT.load(Relaxed)),
        keeps_detail: crate::host::is_intel(),
        gears: GEAR_CHANGES.load(Relaxed),
    };
    let orders = brain.step(&look, &took[..count]);
    orders.publish();
    crate::rests::follow(orders.flags & flag::RESTS != 0);
    // For those who measure: whether anything may rest in this frame, and who does.
    let resting = turns::resting_in(orders.plan, begun) & look.asked;
    crate::brain_marks::set(begun, orders.plan != 0, resting);
    if let Some(dropped) = brain.dropped.take() {
        tracing::warn!(
            tries_ms = ?brain.learn.last[dropped.who],
            worth_ms = format_args!("{:.3}", dropped.worth),
            error_ms = format_args!("{:.3}", dropped.error),
            "brain: \"{}\" saves nothing when it rests and does not rest any more in this run",
            Rest::ALL[dropped.who].name()
        );
    }
    brain.says(&look, orders);
}

// ------------------------------------------------------------------ the log

/// What the log line of the last seconds says.
#[derive(Debug, Default)]
struct Said {
    since_us: u64,
    frames: u32,
    /// Frames of play without a time to go by.
    blind: u32,
    /// Frames in which work might rest, and those each block had for it.
    active: u32,
    given: [u32; KINDS],
    /// Frames with a cut or the like, a cutscene, a menu, a load.
    closed: [u32; 4],
    gears: u32,
}

/// The signs counted under each word of the log's `guard=[..]`.
const CLOSED_BY: [u32; 4] = [
    sign::CUT
        | sign::CUT_AHEAD
        | sign::TELEPORT
        | sign::RESET
        | sign::HITCH
        | sign::SWING
        | sign::RIDE,
    sign::CUTSCENE | sign::FADE,
    sign::OVERLAY | sign::SCREENSHOT | sign::PAUSED | sign::MENU | sign::MAP | sign::PHOTO,
    sign::UNKNOWN | sign::LOADING,
];

impl Said {
    const EVERY_US: u64 = 5_000_000;

    const fn new() -> Self {
        Self {
            since_us: 0,
            frames: 0,
            blind: 0,
            active: 0,
            given: [0; KINDS],
            closed: [0; 4],
            gears: 0,
        }
    }
}

impl Brain {
    fn says(&mut self, look: &Look, orders: Orders) {
        let said = &mut self.said;
        said.frames += 1;
        said.active += u32::from(orders.flags & flag::RESTS != 0);
        let resting = turns::resting_in(orders.plan, look.begun) & look.asked;
        for (k, given) in said.given.iter_mut().enumerate() {
            *given += u32::from(resting & (1 << k) != 0);
        }
        for (count, signs) in said.closed.iter_mut().zip(CLOSED_BY) {
            *count += u32::from(look.mask.unwrap_or(sign::UNKNOWN) & signs != 0);
        }
        if look.now_us.saturating_sub(said.since_us) < Said::EVERY_US {
            return;
        }
        let said = std::mem::replace(
            said,
            Said {
                since_us: look.now_us,
                gears: look.gears,
                ..Said::new()
            },
        );
        let blind = said.blind * 2 > said.frames;
        if blind {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(
                    generates = look.generates,
                    paced = look.paced,
                    "brain: on, but it does nothing here: nobody says how long the card takes for a frame (said once)"
                );
            });
        }
        let frames = said.frames.max(1) as f32;
        let mut rest = Vec::new();
        let mut saved = 0.0;
        for (k, given) in said
            .given
            .iter()
            .enumerate()
            .filter(|(_, given)| **given > 0)
        {
            let share = *given as f32 / frames;
            saved += share * self.learn.worth[k];
            rest.push(format!(
                "{} {share:.2} {:.2}ms",
                Rest::ALL[k].name(),
                self.learn.worth[k]
            ));
        }
        let probe = self
            .learn
            .trying
            .map_or("none", |now| Rest::ALL[now.who].name());
        let gear = if look.generates {
            crate::dlssfg::generated_each() + 1
        } else {
            1
        };
        let [cut, scene, menu, load] = said.closed;
        // (With the network on alone: the line is as ever without it.)
        let forecast = if neural() {
            format!(" forecast={}", crate::reflex::hold::forecast_says())
        } else {
            String::new()
        };
        tracing::info!(
            "brain: 5 s active={:.0}% t={} depth={:.1} hold={:.1} gear={gear}x changes={} even_bad={:.0}% \
             rest=[{}] saved={saved:.2} detail={:.2} guard=[cut {cut} scene {scene} menu {menu} load {load}] \
             table={} probe={probe}{forecast}",
            100.0 * said.active as f32 / frames,
            if blind {
                "none".to_owned()
            } else {
                format!("{:.1}", self.frame.value)
            },
            self.depth.map_or(0.0, |d| d.us / 1000.0),
            orders.hold_us as f32 / 1000.0,
            look.gears.wrapping_sub(said.gears),
            EVEN_BAD.load(Relaxed) as f32 / 10.0,
            rest.join(", "),
            look.detail,
            self.table.made,
        );
    }
}

// ----------------------------------------------------------------- the gear

/// What the rule says ([`by_rule`]).
static RULE: AtomicU8 = AtomicU8::new(RULE_SILENT);
/// Nothing since the brain, or its gear part, was turned on, or since the
/// player's own count last went through: that one still.
const RULE_SILENT: u8 = 0;
const RULE_TWO: u8 = 1;
const RULE_THREE: u8 = 2;

const fn by_rule(rule: u8) -> Option<bool> {
    match rule {
        RULE_TWO => Some(false),
        RULE_THREE => Some(true),
        _ => None,
    }
}

/// The gear begins anew from what the player asked for: nothing of an earlier
/// 3x is left when the brain or this part is turned off or on. (Not from
/// [`decide`]: it takes a lock.)
fn gear_home() {
    let mut gearbox = GEARBOX.lock().unwrap_or_else(|e| e.into_inner());
    *gearbox = Gearbox::new();
    RULE.store(RULE_SILENT, Relaxed);
}

/// How often the rule has changed the gear.
static GEAR_CHANGES: AtomicU32 = AtomicU32::new(0);
/// The uneven part of the shown pictures' distances in the last five seconds,
/// in tenths of a percent.
static EVEN_BAD: AtomicU32 = AtomicU32::new(0);
/// Taken by the title's presents and by the thread that sees the card's ends,
/// both under the lock of the presents, and by who turns the brain on or off.
static GEARBOX: Mutex<Gearbox> = Mutex::new(Gearbox::new());

/// What a present of the title's, generated to, says for the gear.
#[derive(Clone, Copy, Debug)]
struct GearLook {
    now_us: u64,
    /// The time between two frames of the title's.
    ms: f64,
    /// The screen's rate.
    hz: Option<f64>,
    /// The pictures of 3x can be made and shown evenly.
    even: bool,
    /// [`flag`]s of the frame.
    flags: u32,
    /// The player asked for 3x.
    asked_three: bool,
}

#[derive(Debug)]
struct Gearbox {
    three: bool,
    last_us: u64,
    ms: Option<f64>,
    /// Since when the other one is the right one; 0: it is not.
    past_us: u64,
    changed_us: u64,
    /// How long after a change 3x may be taken again.
    wait_us: u64,
    /// No 3x before this.
    not_before_us: u64,
    even: Even,
}

impl Gearbox {
    /// What the second generated picture costs the card, in ms.
    const THIRD_MS: f64 = 0.56;
    /// The rate of the title's frames from which 3x is taken, and under which
    /// it is given up.
    const LEAST: f64 = 37.0;
    const LEAST_STAYS: f64 = 33.0;
    /// 3x is taken only under this part of what the screen follows, and only on
    /// a screen that leaves this much room above [`Self::LEAST`].
    const ROOM: f64 = 0.96;
    const WORTH_IT: f64 = 3.0;
    const TO_THREE_US: u64 = 1_500_000;
    const TO_TWO_US: u64 = 3_000_000;
    const WAIT_US: u64 = 10_000_000;
    const WAIT_MOST_US: u64 = 80_000_000;
    /// 3x given up this soon was taken too early: with what is waited for
    /// before it, never more than three changes a minute for long.
    const TOO_SOON_US: u64 = 30_000_000;
    const UNEVEN_US: u64 = 60_000_000;
    const TAU_MS: f64 = 500.0;
    /// Longer than this between two generated frames: the time is counted anew;
    /// and so much longer: the player's own gear.
    const GAP_US: u64 = 250_000;
    const LONG_GAP_US: u64 = 5_000_000;

    const fn new() -> Self {
        Self {
            three: false,
            last_us: 0,
            ms: None,
            past_us: 0,
            changed_us: 0,
            wait_us: 0,
            not_before_us: 0,
            even: Even::new(),
        }
    }

    /// The highest rate of the title's frames a screen of `hz` with a variable
    /// refresh rate follows at 3x: the makers' low latency modes keep this far
    /// under the screen's own rate.
    fn limit(hz: f64) -> f64 {
        (hz - hz * hz / 3600.0) / 3.0
    }

    /// One present. Why the gear changed, if it did.
    fn step(&mut self, look: &GearLook) -> Option<&'static str> {
        let gap = look.now_us.saturating_sub(self.last_us);
        self.last_us = look.now_us;
        let players = look.flags & flag::PLAYERS_GEAR != 0;
        if players || gap > Self::GAP_US {
            self.ms = None;
            self.past_us = 0;
            self.even.anew();
        }
        if players || gap > Self::LONG_GAP_US {
            if self.three == look.asked_three {
                return None;
            }
            // A change as any other: it is counted, and 3x that did not last
            // comes back later each time (a fight or a mission with a short
            // camera of the script every few seconds).
            return self.change(
                look.asked_three,
                look.now_us,
                "the player's own count: a cutscene, a menu, or no time of the frames",
            );
        }
        let ms = match self.ms {
            Some(before) => before + (1.0 - (-look.ms / Self::TAU_MS).exp()) * (look.ms - before),
            None => look.ms,
        };
        self.ms = Some(ms);
        // (3x that the player chose is not taken from him for how it is shown or
        // how few frames there are: turning the brain on makes nothing worse.
        // Only pictures that no screen shows are left out.)
        if self.three && !look.even && !look.asked_three {
            return self.change(
                false,
                look.now_us,
                "the pictures of 3x cannot be shown evenly now",
            );
        }
        if self.three && self.even.bad() && !look.asked_three {
            self.not_before_us = look.now_us + Self::UNEVEN_US;
            return self.change(false, look.now_us, "the pictures of 3x came unevenly");
        }
        let limit = match look.hz {
            _ if !look.asked_three => look.hz.map_or(0.0, Self::limit),
            Some(hz) => hz / 3.0,
            None => f64::INFINITY,
        };
        let (past, hold, why) = if self.three {
            let rate = 1000.0 / ms.max(0.1);
            let why = if rate > limit {
                "more pictures than the screen follows"
            } else {
                "too few frames of the game's own"
            };
            (
                rate > limit || (rate < Self::LEAST_STAYS && !look.asked_three),
                Self::TO_TWO_US,
                why,
            )
        } else {
            let rate = 1000.0 / (ms + Self::THIRD_MS);
            let most = Self::ROOM * limit;
            let waited =
                self.changed_us == 0 || look.now_us.saturating_sub(self.changed_us) >= self.wait_us;
            let may = look.even
                && look.flags & flag::SHORT_QUEUE != 0
                && most >= Self::LEAST + Self::WORTH_IT
                && look.now_us >= self.not_before_us
                && rate >= Self::LEAST;
            (
                waited && rate <= most && (may || look.asked_three),
                Self::TO_THREE_US,
                "the screen follows 3x",
            )
        };
        if !past || look.flags & flag::GEAR_FREE == 0 {
            // (Around a cut, in a fast swing or while the player aims nothing
            // changes: each change shows a few uneven pictures.)
            self.past_us = 0;
            return None;
        }
        if self.past_us == 0 {
            self.past_us = look.now_us;
        }
        if look.now_us.saturating_sub(self.past_us) < hold {
            return None;
        }
        self.change(!self.three, look.now_us, why)
    }

    fn change(&mut self, three: bool, now_us: u64, why: &'static str) -> Option<&'static str> {
        self.wait_us = if three || now_us.saturating_sub(self.changed_us) >= Self::TOO_SOON_US {
            // (3x that lasts makes the next wait the usual one again.)
            if three {
                self.wait_us.max(Self::WAIT_US)
            } else {
                Self::WAIT_US
            }
        } else {
            (self.wait_us.max(Self::WAIT_US) * 2).min(Self::WAIT_MOST_US)
        };
        self.three = three;
        self.changed_us = now_us;
        self.past_us = 0;
        self.even.anew();
        Some(why)
    }
}

/// How even the shown pictures come: a distance under three quarters of its
/// neighbour, and more than 1.5 ms shorter, is uneven.
#[derive(Clone, Copy, Debug)]
struct Even {
    since_us: u64,
    last_us: u64,
    distance_us: u64,
    pairs: u32,
    uneven: u32,
    /// Of the last whole five seconds, in tenths of a percent.
    part: u32,
}

impl Even {
    const EVERY_US: u64 = 5_000_000;
    const LEAST_PAIRS: u32 = 100;
    const BAD: u32 = 100;

    const fn new() -> Self {
        Self {
            since_us: 0,
            last_us: 0,
            distance_us: 0,
            pairs: 0,
            uneven: 0,
            part: 0,
        }
    }

    /// Nothing before now counts. (The first second behind a change neither.)
    fn anew(&mut self) {
        *self = Self::new();
    }

    fn bad(&self) -> bool {
        self.part > Self::BAD
    }

    /// The card had a picture done; `alone`: seen by itself, so that its time
    /// is known.
    fn shown(&mut self, now_us: u64, alone: bool) {
        if self.since_us == 0 {
            self.since_us = now_us + 1_000_000;
        }
        if now_us < self.since_us || !alone {
            (self.last_us, self.distance_us) = (0, 0);
            return;
        }
        let last = std::mem::replace(&mut self.last_us, now_us);
        if last == 0 {
            return;
        }
        let distance = now_us.saturating_sub(last);
        let before = std::mem::replace(&mut self.distance_us, distance);
        if before != 0 && distance.max(before) < SILENT_US {
            let (short, long) = (distance.min(before), distance.max(before));
            self.pairs += 1;
            self.uneven += u32::from(short * 4 < long * 3 && long - short > 1_500);
        }
        if now_us - self.since_us >= Self::EVERY_US {
            self.part = if self.pairs >= Self::LEAST_PAIRS {
                self.uneven * 1000 / self.pairs
            } else {
                0
            };
            (self.since_us, self.pairs, self.uneven) = (now_us, 0, 0);
        }
    }
}

/// A present of the title's was generated to at `now`, `interval` after the
/// one before, on a screen of `hz`. `even`: the pictures of 3x can be had, and
/// shown evenly; `asked_three`: the player asked for 3x. [`three`] says the
/// gear from the next present on.
pub(crate) fn gear(
    now: Instant,
    interval: Duration,
    hz: Option<f64>,
    even: bool,
    asked_three: bool,
) {
    if !gears() {
        return;
    }
    let mut flags = flags();
    if RULE.load(Relaxed) == RULE_SILENT {
        // A menu, a cutscene or no time of the frames since the last one here.
        flags = flag::PLAYERS_GEAR;
    }
    let look = GearLook {
        now_us: crate::host::us_of(now),
        ms: interval.as_secs_f64() * 1000.0,
        hz,
        even,
        flags,
        asked_three,
    };
    let mut gearbox = GEARBOX.lock().unwrap_or_else(|e| e.into_inner());
    let why = gearbox.step(&look);
    let (three, ms) = (gearbox.three, gearbox.ms);
    // (Under the lock: [`gear_home`] does not get lost behind it.)
    RULE.store(if three { RULE_THREE } else { RULE_TWO }, Relaxed);
    drop(gearbox);
    if let Some(why) = why {
        GEAR_CHANGES.fetch_add(1, Relaxed);
        tracing::info!(
            real_fps = format_args!("{:.1}", ms.map_or(0.0, |ms| 1000.0 / ms.max(0.1))),
            screen_follows = format_args!("{:.1}", hz.map_or(0.0, Gearbox::limit)),
            "brain: {}x: {why}",
            if three { 3 } else { 2 }
        );
    }
}

/// The card had one of the shown pictures done at `now`; `alone`: seen by
/// itself, not together with others.
pub(crate) fn note_picture(now: Instant, alone: bool) {
    crate::tuner::note_picture(now, alone);
    if !gears() {
        return;
    }
    let Ok(mut gearbox) = GEARBOX.try_lock() else {
        return;
    };
    gearbox.even.shown(crate::host::us_of(now), alone);
    EVEN_BAD.store(gearbox.even.part, Relaxed);
}

pub mod net;

#[cfg(test)]
mod tests;
