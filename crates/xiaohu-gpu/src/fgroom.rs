//! The card's memory for frame generation on cards of less than 8.5 GB: when
//! it may take it, when it gives it back, and when it comes back.
//!
//! Without `XIAOHU_FG_COME_BACK` generation steps aside below 64 MB free and
//! goes on at 384 MB free (`crate::dlssfg`). On a full
//! card that was for good. In the logs of a player's RTX 5060 (8 GB, 1080p):
//! - it stepped aside at 41 to 48 MB free and kept its 270 to 319 MB: nothing
//!   was won by it, and with them held the card never had 384 MB free again;
//! - turned off and on by hand, its memory gone, 289 to 374 MB stayed free for
//!   14 minutes, and it was refused all the while for want of 384, though DLSS
//!   takes 270 to 319 there;
//! - it had run on without harm at 38 to 150 MB free, and with the use 29 (DLSS)
//!   and 105 MB (MVFG) past Windows' budget.
//!
//! So [`Room::step`] goes by what a generator takes ([`need_bytes`]). What it has
//! it keeps until the use is [`OVER_MOST`] past the budget for [`OVER_FOR_MS`];
//! then it gives all of it back, which is the room the title is short of, and
//! waits. It comes back by itself when what it takes has been free for
//! [`ROOMY_MS`]. Between the two lie that step past the budget and its own
//! memory, and a rest that doubles when it had to go again soon: making DLSS's
//! feature holds a frame for 0.3 s, so it must not come and go. For the same
//! reason a making that failed is rested after ([`Room::refused`]), and what
//! giving back freed counts where it is more than [`need_bytes`] says: nobody
//! has measured DLSS above 1080p.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::dlssfg::Generator;

const MIB: u64 = 1 << 20;
/// How far past the budget the use may be while frames are generated.
const OVER_MOST: u64 = 128 * MIB;
/// For how long, before its memory is given back.
const OVER_FOR_MS: u64 = 10_000;
/// The rest after that or after a making that failed, doubled up to
/// [`REST_DOUBLINGS`] times when it had come back less than [`SOON_MS`] before.
const REST_MS: u64 = 30_000;
const REST_DOUBLINGS: u32 = 4;
const SOON_MS: u64 = 120_000;
/// How long the room must have been there after a rest.
const ROOMY_MS: u64 = 5_000;
/// When what giving back freed is read off the card's use: the lists that name
/// it have run by then, and the title has not made much of its own yet.
const FREED_AFTER_MS: std::ops::Range<u64> = 3_000..10_000;
/// The most that is believed of it.
const FREED_MOST: u64 = 768 * MIB;
/// Presents between two looks while nothing is to be made.
const LOOK_EVERY: u32 = 30;
/// A wait shorter than this is not logged; a longer one again each minute.
const SAY_AFTER_MS: u64 = 1_000;
const SAY_EVERY_MS: u64 = 60_000;

/// The sets of pictures the generated frames go round in, at most.
const PICTURE_SETS: u64 = 2;

/// What `generator` takes as it starts, with the layer's pictures and copies, up
/// to 1080p and above it. DLSS: 270 to 319 MB measured at 1080p. FSR: its
/// context 118 MB, the layer's textures 105. MVFG: 32 to 65 MB, and pictures of
/// 8 MB each.
fn need_bytes(generator: Generator, size: [u32; 2]) -> u64 {
    let large = u64::from(size[0]) * u64::from(size[1]) > 1920 * 1200;
    let mb = match (generator, large) {
        (Generator::Dlss, false) => 288,
        (Generator::Fsr, false) => 224,
        (Generator::Mvfg, false) => 128,
        (Generator::Dlss | Generator::Fsr, true) => 384,
        (Generator::Mvfg, true) => 224,
    };
    mb * MIB
}

/// [`need_bytes`] for `each` generated frames to one of the title's. What it says
/// is for 2x: MVFG has a picture more for each frame more, in both of its sets.
/// (DLSS stays at 2x on these cards, FSR makes no more.) So its 4x takes less
/// than DLSS's 2x does, at 1080p as at 4K, and the 2x those cards are held to is
/// for DLSS alone (`crate::dlssfg::cap_by_card_memory`).
///
/// `texel` is what a pixel of the picture takes: 4 bytes, which the table is for, or 8
/// with HDR in 16-bit floats. Then all our pictures are twice as large: the title's and
/// the generated ones in each set, and the one MVFG keeps of the frame before.
fn takes(generator: Generator, size: [u32; 2], each: u32, texel: u64) -> u64 {
    let pixels = u64::from(size[0]) * u64::from(size[1]);
    let mvfg = generator == Generator::Mvfg;
    let more = if mvfg { u64::from(each.saturating_sub(1)) * PICTURE_SETS } else { 0 };
    let pictures = u64::from(each + 1) * PICTURE_SETS + u64::from(mvfg);
    need_bytes(generator, size) + (more * 4 + pictures * texel.saturating_sub(4)) * pixels
}

/// What frame generation is to do at a present.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Say {
    /// Generate, making what is missing.
    Go,
    /// Not now: the title's frame alone.
    Wait,
    /// As [`Say::Wait`], and what it holds of the card is let go.
    GiveBack,
}

/// Where frame generation stands with the card's memory.
#[derive(Debug, Default)]
pub(crate) struct Room {
    /// Since when the use has been too far past the budget.
    over_since: Option<u64>,
    /// No sooner than this after it gave its memory back; 0: no rest.
    rest_until: u64,
    /// Since when there has been room, after a rest.
    roomy_since: Option<u64>,
    /// When it last began to make what it needs.
    made_at: Option<u64>,
    /// How often the next rest is doubled, if it comes soon.
    trips: u32,
    /// When it gave its memory back and the use then, until what that freed
    /// is known.
    gave: Option<(u64, u64)>,
    /// What it freed ([`Room::asks`]), of this generator and size.
    freed: u64,
    of: Option<(Generator, [u32; 2])>,
    presents: u32,
    waiting_since: Option<u64>,
    said_at: Option<u64>,
}

impl Room {
    /// One look at `now` (ms): `budget` and `used` of the card in bytes, `need`
    /// what is still to be made takes (`None`: all is there), `holds` whether it
    /// has a feature, fitting or not.
    fn step(&mut self, now: u64, budget: u64, used: u64, need: Option<u64>, holds: bool) -> Say {
        if budget == 0 {
            self.rest_until = 0;
            return Say::Go;
        }
        let Some(need) = need else {
            if used <= budget + OVER_MOST {
                self.over_since = None;
                return Say::Go;
            }
            if now.saturating_sub(*self.over_since.get_or_insert(now)) < OVER_FOR_MS {
                return Say::Go;
            }
            self.gave = Some((now, used));
            self.rest(now);
            return Say::GiveBack;
        };
        self.over_since = None;
        if let Some((at, had)) = self.gave
            && now.saturating_sub(at) >= FREED_AFTER_MS.start
        {
            self.gave = None;
            if FREED_AFTER_MS.contains(&now.saturating_sub(at)) {
                self.freed = had.saturating_sub(used).min(FREED_MOST);
            }
        }
        let need = self.asks(need);
        // The feature of another generator or size goes first: its memory is
        // room too.
        let wait = if holds { Say::GiveBack } else { Say::Wait };
        if now < self.rest_until || budget.saturating_sub(used) < need {
            self.roomy_since = None;
            return wait;
        }
        if self.rest_until != 0 {
            if now.saturating_sub(*self.roomy_since.get_or_insert(now)) < ROOMY_MS {
                return wait;
            }
            self.rest_until = 0;
            self.roomy_since = None;
        }
        self.made_at = Some(now);
        Say::Go
    }

    /// A rest from `now` on, and a longer one next time if that is soon.
    fn rest(&mut self, now: u64) {
        if self.made_at.is_none_or(|at| now.saturating_sub(at) >= SOON_MS) {
            self.trips = 0;
        }
        self.rest_until = now + (REST_MS << self.trips);
        self.trips = (self.trips + 1).min(REST_DOUBLINGS);
        self.over_since = None;
        self.roomy_since = None;
    }

    /// What it was let make could not be made: a rest as after giving back,
    /// not the same again every five seconds.
    pub(crate) fn refused(&mut self) {
        self.rest(crate::host::now_us() / 1000);
    }

    /// The room asked for where the table says `need`: what giving back freed,
    /// if that was more, less half of [`OVER_MOST`]. Started on that, the use is
    /// 64 MB short of what drives it out again.
    fn asks(&self, need: u64) -> u64 {
        need.max(self.freed.saturating_sub(OVER_MOST / 2))
    }

    /// [`Room::step`] for a present: `fits` if the feature it has is the one
    /// wanted; `holds` if it has any or pictures; `each` the frames generated to one
    /// of the title's and `texel` the bytes of a pixel; `most` is the room asked for
    /// until 3.6, passed only by [`Room::asks`]; `figures` the card's budget
    /// and use.
    pub(crate) fn look(
        &mut self,
        (generator, size): (Generator, [u32; 2]),
        (each, texel): (u32, u64),
        most: u64,
        (fits, holds): (bool, bool),
        figures: impl FnOnce() -> Option<[u64; 2]>,
    ) -> Say {
        // Resting with a feature that fits: what it was to give back is still here
        // (FSR's context, when the card did not come to rest in time). Taken for one
        // in use, it had its pictures made again on the full card at the next present.
        let fits = fits && self.rest_until == 0;
        // While it waits and holds nothing, nothing is lost by a look only now and
        // then: the figures are two calls into the system, under the presenter's lock.
        let waits = !fits && !holds && self.waiting_since.is_some() && self.of == Some((generator, size));
        let due = (!fits && !waits) || self.presents == 0;
        self.presents = (self.presents + 1) % LOOK_EVERY;
        if !due {
            return if waits { Say::Wait } else { Say::Go };
        }
        let Some([budget, used]) = figures() else {
            // It generates: nothing is waited for, and no rest is left to keep.
            self.stop_waiting();
            self.said_at = None;
            self.rest_until = 0;
            return Say::Go;
        };
        if self.of.replace((generator, size)) != Some((generator, size)) {
            self.gave = None;
            self.freed = 0;
        }
        let need = takes(generator, size, each, texel).min(most);
        let now = crate::host::now_us() / 1000;
        let say = self.step(now, budget, used, (!fits).then_some(need), holds);
        self.tell(now, say, fits, generator, [budget, used, self.asks(need)].map(|b| b / MIB));
        say
    }

    /// The original guard uses the same panel and menu word, without the rest policy.
    pub(crate) fn wait_for_headroom(&mut self, free: u64, need: u64) {
        self.waiting_since.get_or_insert_with(|| crate::host::now_us() / 1000);
        publish_wait(free / MIB, need / MIB);
    }

    /// Since when it waited, if it did; from now on it does not.
    pub(crate) fn stop_waiting(&mut self) -> Option<u64> {
        let since = self.waiting_since.take()?;
        WAITING.store(0, Relaxed);
        Some(since)
    }

    /// The state for the panel and the menu, and a line in the log at each
    /// change of it. In MB. `had_all`: it was generating until now.
    fn tell(&mut self, now: u64, say: Say, had_all: bool, generator: Generator, [budget, used, need]: [u64; 3]) {
        let free = budget.saturating_sub(used);
        if say == Say::Go {
            let Some(since) = self.stop_waiting() else { return };
            if self.said_at.take().is_some() {
                tracing::info!(
                    "frame generation comes back after {} s: {free} MB of the card's memory are free, {} takes about {need}",
                    now.saturating_sub(since) / 1000,
                    generator.name(),
                );
            }
            return;
        }
        let since = *self.waiting_since.get_or_insert(now);
        publish_wait(free, need);
        let due = match self.said_at {
            Some(at) => now.saturating_sub(at) >= SAY_EVERY_MS,
            None => now.saturating_sub(since) >= SAY_AFTER_MS,
        };
        if had_all {
            self.said_at = Some(now);
            tracing::warn!(
                "frame generation VRAM headroom guard: the card is full, {used} MB in use of a budget of {budget}, so \
                 {} frame generation gave its memory back and is off for now; it comes back by itself when {need} MB are free",
                generator.name(),
            );
        } else if due {
            self.said_at = Some(now);
            tracing::warn!(
                "frame generation VRAM headroom guard: {} frame generation has been off for {} s for want of card memory, \
                 {free} MB are free of the {need} it takes ({used} in use of {budget}); it comes back by itself",
                generator.name(),
                now.saturating_sub(since) / 1000,
            );
        }
    }
}

/// Another generator chosen, off, or a new swap chain: what this one waited for
/// is not waited for any more, though no present may look for a while (a menu).
impl Drop for Room {
    fn drop(&mut self) {
        self.stop_waiting();
    }
}

/// [`Room::tell`]'s word for other threads: [`THERE`], the free MB and the MB it
/// waits for; 0 while it waits for nothing.
static WAITING: AtomicU64 = AtomicU64::new(0);
const THERE: u64 = 1 << 63;
const FIELD: u64 = (1 << 31) - 1;

fn publish_wait(free: u64, need: u64) {
    WAITING.store(THERE | (free.min(FIELD) << 31) | need.min(FIELD), Relaxed);
}

/// The free MB and the MB frame generation waits for, while it is off for want
/// of card memory. Counts only while a generator is on
/// ([`crate::dlssfg::generated_each`]).
pub(crate) fn waiting() -> Option<[u64; 2]> {
    let word = WAITING.load(Relaxed);
    (word & THERE != 0).then_some([(word >> 31) & FIELD, word & FIELD])
}

/// Whether this rule holds (`XIAOHU_FG_COME_BACK`, alias
/// `VICTORY_FG_COME_BACK`, off until its run). A headroom the player set by hand
/// (`XIAOHU_FG_VRAM_HEADROOM_MB`) keeps the rule it was set for.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let set = |name| std::env::var_os(name).is_some_and(|v| !v.to_string_lossy().trim().is_empty());
        let on = on_for(
            xiaohu_core::switch::asked_either("XIAOHU_FG_COME_BACK", "VICTORY_FG_COME_BACK"),
            set("XIAOHU_FG_VRAM_HEADROOM_MB") || set("VICTORY_FG_VRAM_HEADROOM_MB"),
        );
        tracing::info!(
            on,
            "frame generation: gives its memory back on a full card and comes back by itself (XIAOHU_FG_COME_BACK)"
        );
        on
    })
}

pub(crate) fn on_for(asked: Option<bool>, headroom_by_hand: bool) -> bool {
    asked.unwrap_or(false) && !headroom_by_hand
}

#[cfg(test)]
mod tests {
    use super::*;

    const HD: [u32; 2] = [1920, 1080];
    /// Held by each test that reads or writes [`WAITING`].
    static TELLS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn tells() -> std::sync::MutexGuard<'static, ()> {
        TELLS.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What DLSS took in those logs.
    const DLSS_MB: u64 = 300;
    /// Second, MB in use, budget in MB.
    type Log = [(u64, u64, u64)];

    /// What came of a log played through the rule.
    struct Played {
        /// Seconds with generated frames.
        generated: u64,
        made: u32,
        gave_back: u32,
        /// The most the use was past the budget while generating, in MB.
        most_over: u64,
    }

    /// Plays `title`, the use without frame generation, at ten looks a second;
    /// what is generated with adds [`DLSS_MB`].
    fn play(room: &mut Room, start: u64, has: bool, title: &Log, seconds: u64) -> Played {
        play_with((HD, DLSS_MB), room, start, has, title, seconds)
    }

    /// [`play`] for a picture of `size`, where DLSS takes `takes` MB.
    fn play_with(
        (size, takes): ([u32; 2], u64),
        room: &mut Room,
        start: u64,
        mut has: bool,
        title: &Log,
        seconds: u64,
    ) -> Played {
        let mut p = Played { generated: 0, made: 0, gave_back: 0, most_over: 0 };
        for second in 0..seconds {
            let &(_, used, budget) = title.iter().rev().find(|s| s.0 <= second).unwrap_or(&title[0]);
            for tenth in 0..10 {
                let now = (start + second) * 1000 + tenth * 100;
                let all = used + if has { takes } else { 0 };
                let need = (!has).then_some(need_bytes(Generator::Dlss, size));
                match room.step(now, budget * MIB, all * MIB, need, has) {
                    Say::Go => {
                        p.made += u32::from(!has);
                        has = true;
                    }
                    Say::GiveBack => {
                        p.gave_back += 1;
                        has = false;
                    }
                    Say::Wait => {}
                }
            }
            if has {
                p.generated += 1;
                p.most_over = p.most_over.max((used + takes).saturating_sub(budget));
            }
        }
        p
    }

    /// 11 Dec, 13:33:55 on: turned off and on by hand, nothing held; of 168 looks
    /// the fullest of each nine. No frame was generated in these 14 minutes.
    #[rustfmt::skip]
    const REFUSED: &Log = &[
        (10, 6730, 7090), (82, 6751, 7096), (128, 6773, 7062), (169, 6803, 7096), (184, 6797, 7096),
        (235, 6762, 7096), (306, 6739, 7095), (322, 6737, 7096), (388, 6753, 7096), (428, 6752, 7095),
        (484, 6752, 7093), (534, 6754, 7096), (570, 6762, 7096), (611, 6749, 7095), (652, 6750, 7096),
        (728, 6753, 7095), (733, 6753, 7096), (789, 6753, 7095), (845, 6753, 7093),
    ];
    /// 11 Dec, 12:32:50 on, DLSS's memory held and counted: off from 12:32:53 to
    /// the end of the session.
    #[rustfmt::skip]
    const HELD: &Log = &[
        (5, 7067, 7102), (56, 7083, 7102), (61, 7083, 7102), (112, 7086, 7102), (143, 7102, 7102),
        (168, 7094, 7068), (188, 7097, 7068), (239, 7107, 7068), (269, 7113, 7068), (275, 7118, 7068),
        (315, 7108, 7099), (341, 7101, 7102), (392, 7097, 7102), (413, 7112, 7102), (454, 7135, 7102),
    ];
    /// 12 Dec, 11:57:26 on, as above: the fullest that player's card ever was.
    #[rustfmt::skip]
    const FULLEST: &Log = &[
        (0, 7099, 7081), (26, 7227, 7083), (31, 7238, 7083), (36, 7255, 7083), (62, 7267, 7083),
        (72, 7261, 7050), (77, 7261, 7067), (82, 7261, 7050), (92, 7267, 7050), (102, 7260, 7050),
        (123, 7249, 7083), (128, 7265, 7083),
    ];

    #[test]
    fn mvfgs_3x_and_4x_take_less_than_dlss_at_2x() {
        for size in [HD, [2560, 1440], [3440, 1440], [3840, 2160]] {
            for each in [2, 3] {
                assert!(takes(Generator::Mvfg, size, each, 4) < takes(Generator::Dlss, size, 1, 4), "{size:?}, {}x", each + 1);
            }
        }
        // Counted, not by the generator's name: 6x at 4K takes more.
        assert!(takes(Generator::Mvfg, [3840, 2160], 5, 4) > takes(Generator::Dlss, [3840, 2160], 1, 4));
        // 2x asks for what it asked for.
        for generator in [Generator::Dlss, Generator::Fsr, Generator::Mvfg] {
            assert_eq!(takes(generator, HD, 1, 4), need_bytes(generator, HD));
        }
        // Two more pictures of 8 MB in each of two sets.
        assert_eq!(takes(Generator::Mvfg, HD, 3, 4) - need_bytes(Generator::Mvfg, HD), 4 * 1920 * 1080 * 4);
    }

    #[test]
    fn pictures_of_eight_bytes_a_pixel_are_counted_whole() {
        let hd = 1920 * 1080;
        // The title's and the generated one, twice; MVFG keeps one more.
        let more = |generator, each| takes(generator, HD, each, 8) - takes(generator, HD, each, 4);
        assert_eq!(more(Generator::Dlss, 1), 4 * 4 * hd);
        assert_eq!(more(Generator::Fsr, 1), 4 * 4 * hd);
        assert_eq!(more(Generator::Mvfg, 1), 5 * 4 * hd);
        assert_eq!(more(Generator::Mvfg, 3), 9 * 4 * hd);
        // The generated pictures beyond the first at twice the size.
        assert_eq!(takes(Generator::Mvfg, HD, 3, 8) - takes(Generator::Mvfg, HD, 1, 8), 4 * 8 * hd);
    }

    fn without_dlss(log: &Log) -> Vec<(u64, u64, u64)> {
        log.iter().map(|&(t, used, budget)| (t, used - DLSS_MB, budget)).collect()
    }

    #[test]
    fn the_players_sessions_would_have_kept_their_generated_frames() {
        assert!(REFUSED.iter().all(|&(_, used, budget)| budget - used < 384), "why it was refused");
        let p = play(&mut Room::default(), 1_000, false, REFUSED, 850);
        assert_eq!((p.generated, p.made, p.gave_back), (850, 1, 0));
        assert!(p.most_over < 32, "{} MB", p.most_over);

        let p = play(&mut Room::default(), 1_000, true, &without_dlss(HELD), 530);
        assert_eq!((p.generated, p.made, p.gave_back), (530, 0, 0));

        // Too full: it goes once, and nothing comes and goes after that.
        let p = play(&mut Room::default(), 1_000, true, &without_dlss(FULLEST), 135);
        assert_eq!((p.generated, p.made, p.gave_back), (36, 0, 1));
    }

    #[test]
    fn it_comes_back_soon_after_there_is_room() {
        // Full for a minute, then a quieter place.
        let mut room = Room::default();
        let p = play(&mut room, 1_000, true, &[(0, 6_950, 7_083)], 60);
        assert_eq!((p.gave_back, p.generated), (1, 10), "then 133 MB are free, too few");
        let p = play(&mut room, 1_060, false, &[(0, 6_700, 7_083)], 60);
        assert_eq!((p.made, p.generated), (1, 55), "after five seconds");
    }

    #[test]
    fn it_does_not_come_and_go() {
        // The title fills the card for 20 s of each minute, for an hour.
        let title: Vec<(u64, u64, u64)> =
            (0..60).flat_map(|m| [(m * 60, 6_700, 7_083), (m * 60 + 40, 7_000, 7_083)]).collect();
        let p = play(&mut Room::default(), 1_000, false, &title, 3_600);
        assert!((1..=12).contains(&p.gave_back), "{} times in an hour", p.gave_back);
        // Less than 128 MB past the budget, or for less than ten seconds: never.
        let title = [(0, 6_900, 7_083), (100, 7_050, 7_083), (108, 6_900, 7_083)];
        let p = play(&mut Room::default(), 1_000, true, &title, 300);
        assert_eq!((p.gave_back, p.generated), (0, 300));
    }

    /// DLSS at 1440p, if it takes 530 MB (1080p's 300 by the pixels; not
    /// measured): 390 MB are free without it and 384 are asked for, but with it
    /// the use is 140 past the budget. By the table alone it came back and went
    /// for ever, each time for 0.3 s.
    #[test]
    fn what_giving_back_freed_is_asked_for_next_time() {
        const LARGE: ([u32; 2], u64) = ([2560, 1440], 530);
        assert!(7_083 - 6_693 >= need_bytes(Generator::Dlss, LARGE.0) / MIB);
        let mut room = Room::default();
        let p = play_with(LARGE, &mut room, 1_000, true, &[(0, 6_693, 7_083)], 3_600);
        assert_eq!((p.made, p.gave_back), (0, 1));
        assert_eq!(room.asks(need_bytes(Generator::Dlss, LARGE.0)), (530 - 64) * MIB);
        // A little less of the title's own, and it comes back and stays.
        let p = play_with(LARGE, &mut room, 4_600, false, &[(0, 6_600, 7_083)], 3_600);
        assert_eq!((p.made, p.gave_back, p.generated), (1, 0, 3_595));
        // At 1080p the measured 270 to 319 MB change nothing.
        let mut room = Room::default();
        play(&mut room, 1_000, true, &[(0, 6_950, 7_083)], 60);
        assert_eq!(room.freed, DLSS_MB * MIB);
        assert_eq!(room.asks(need_bytes(Generator::Dlss, HD)), 288 * MIB);
    }

    /// Memory enough by the figures, and the making fails all the same.
    #[test]
    fn a_making_that_fails_is_tried_less_and_less_often() {
        let (budget, need) = (7_083 * MIB, need_bytes(Generator::Dlss, HD));
        let mut room = Room::default();
        let mut tried = Vec::new();
        for second in 0..3_600 {
            if room.step(second * 1_000, budget, budget - 300 * MIB, Some(need), false) == Say::Go {
                tried.push(second);
                room.rest(second * 1_000);
            }
        }
        assert_eq!(tried, [0, 35, 100, 225, 470, 955, 1_440, 1_925, 2_410, 2_895, 3_380]);
        // The pictures made before it failed go back while it rests.
        assert_eq!(room.step(3_600_000, budget, budget - 300 * MIB, Some(need), true), Say::GiveBack);
    }

    #[test]
    fn what_it_starts_on_does_not_drive_it_out_again() {
        for (generator, takes) in [(Generator::Dlss, 319), (Generator::Fsr, 223), (Generator::Mvfg, 81)] {
            let need = need_bytes(generator, HD);
            assert!(takes * MIB < need + OVER_MOST / 2, "{}", generator.name());
            for size in [HD, [2560, 1440], [3840, 2160]] {
                let asked = need_bytes(generator, size);
                assert!((need..=384 * MIB).contains(&asked), "no more than until 3.6");
            }
        }
    }

    #[test]
    fn a_context_that_serves_a_smaller_grid_needs_no_starting_room() {
        let _tells = tells();
        for generator in [Generator::Fsr, Generator::Mvfg] {
            let mut room = Room::default();
            let mut samples = 0;
            for _ in 0..LOOK_EVERY {
                let say = room.look((generator, HD), (1, 4), 384 * MIB, (true, true), || {
                    samples += 1;
                    Some([7_083 * MIB, 6_983 * MIB])
                });
                assert_eq!(say, Say::Go);
            }
            assert_eq!(samples, 1);
        }
    }

    #[test]
    fn another_generators_memory_goes_first() {
        // DLSS held, MVFG chosen with 100 MB free: DLSS goes, then there is room.
        let (budget, need) = (7_083 * MIB, need_bytes(Generator::Mvfg, HD));
        let mut room = Room::default();
        assert_eq!(room.step(5, budget, budget - 100 * MIB, Some(need), true), Say::GiveBack);
        assert_eq!(room.step(10, budget, budget - 100 * MIB, Some(need), false), Say::Wait);
        assert_eq!(room.step(20, budget, budget - 400 * MIB, Some(need), false), Say::Go);
        assert_eq!(Room::default().step(5, 0, 9_000 * MIB, Some(need), false), Say::Go, "no figures");
    }

    #[test]
    fn the_original_guard_reports_denial_and_clears_on_recovery_or_off() {
        let _tells = tells();
        let mut room = Room::default();
        for _ in 0..100 {
            room.wait_for_headroom(300 * MIB, 384 * MIB);
            assert_eq!(waiting(), Some([300, 384]));
        }
        room.stop_waiting();
        assert_eq!(waiting(), None);
        room.wait_for_headroom(32 * MIB, 384 * MIB);
        assert_eq!(waiting(), Some([32, 384]));
        drop(room);
        assert_eq!(waiting(), None);
    }

    #[test]
    fn the_panel_is_told_what_it_waits_for() {
        let _tells = tells();
        let mut room = Room::default();
        room.tell(5, Say::Wait, false, Generator::Dlss, [7_083, 6_983, 288]);
        assert_eq!(waiting(), Some([100, 288]));
        room.tell(6, Say::GiveBack, true, Generator::Dlss, [7_083, 7_300, 288]);
        assert_eq!(waiting(), Some([0, 288]));
        // Chosen anew, off, or a new swap chain: the room goes, and before any
        // other present nothing is waited for.
        room = Room::default();
        assert_eq!(waiting(), None);
        // One that never waited leaves another's word alone.
        room.tell(8, Say::Wait, false, Generator::Mvfg, [7_083, 7_000, 128]);
        drop(Room::default());
        assert_eq!(waiting(), Some([83, 128]));
        // The card's figures fail: it generates, so it does not wait.
        assert_eq!(room.look((Generator::Mvfg, HD), (1, 4), 384 * MIB, (false, false), || None), Say::Go);
        assert_eq!(waiting(), None);
    }

    /// A room that has just given back, at the clock [`Room::look`] reads.
    fn gave_back() -> Room {
        let mut room = Room::default();
        let now = crate::host::now_us() / 1000;
        let (budget, used) = (7_083 * MIB, 7_300 * MIB);
        assert_eq!(room.step(now, budget, used, None, true), Say::Go);
        assert_eq!(room.step(now + OVER_FOR_MS, budget, used, None, true), Say::GiveBack);
        room
    }

    /// FSR's context stays when the card does not come to rest in time: it fits
    /// still, and is given back all the same, not used again on the full card.
    #[test]
    fn what_could_not_be_given_back_is_asked_for_again() {
        let _tells = tells();
        let mut room = gave_back();
        let mut look = |fits, holds| {
            room.look((Generator::Fsr, HD), (1, 4), 384 * MIB, (fits, holds), || Some([7_083 * MIB, 6_000 * MIB]))
        };
        for _ in 0..LOOK_EVERY * 2 {
            assert_eq!(look(true, true), Say::GiveBack);
        }
        assert_eq!(look(false, false), Say::Wait, "gone: the rest, though there is room");
    }

    #[test]
    fn a_wait_looks_at_the_card_now_and_then_only() {
        let _tells = tells();
        let mut room = gave_back();
        let asked = std::cell::Cell::new(0);
        let figures = || {
            asked.set(asked.get() + 1);
            Some([7_083 * MIB, 6_900 * MIB])
        };
        for _ in 0..LOOK_EVERY * 4 {
            assert_eq!(room.look((Generator::Dlss, HD), (1, 4), 384 * MIB, (false, false), figures), Say::Wait);
        }
        assert!((4..=5).contains(&asked.get()), "{} looks", asked.get());
        // Another size may have room: asked at once.
        let before = asked.get();
        let _ = room.look((Generator::Dlss, [1280, 720]), (1, 4), 384 * MIB, (false, false), figures);
        assert_eq!(asked.get(), before + 1);
        // While it generates as ever: each thirtieth present.
        let mut room = Room::default();
        asked.set(0);
        for _ in 0..LOOK_EVERY * 4 {
            assert_eq!(room.look((Generator::Dlss, HD), (1, 4), 384 * MIB, (true, true), figures), Say::Go);
        }
        assert_eq!(asked.get(), 4);
    }

    #[test]
    fn the_switch_and_the_headroom_set_by_hand() {
        assert!(!on_for(None, false), "no such card has run with it yet");
        assert!(on_for(Some(true), false));
        assert!(!on_for(Some(false), false));
        assert!(!on_for(Some(true), true));
    }
}
