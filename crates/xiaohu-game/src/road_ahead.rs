//! The part of the city the player will be in soon, asked for early
//! (`XIAOHU_ROAD_AHEAD`).
//!
//! How the title asks for models (build 1.0.2.1, read in its code):
//! - It has one focus: the player, an entity or a point a script set
//!   (`0xAB56F20`: 0, 1, 2), or a place that overrides it (`0xAB56F70` not 0).
//!   `0x4F8C5C0` gives the place, `0x548A60` the velocity in metres a second;
//!   `0x5489F0` puts both down once a frame at `0x7C32920` and `0x7C32930`.
//! - Once a frame it searches what is loaded of the world for objects whose
//!   models it wants. Each search is one entry of 0xB50 bytes in a list of 56
//!   (`0x8528500`, their number at `0x854FE80`, taken by `0x544D820`).
//!   `0xF2D140` makes the wide one: a sphere round the focus as far as the
//!   camera sees, all the way round, and the level of detail of each object by
//!   its distance from the focus. The velocity is not in it: nothing is asked
//!   for before the player is near enough.
//! - Scripts have two spheres of their own for places the player will be put
//!   (`0xF2D8C0`): one more entry with another middle. So more than one entry
//!   is the title's own way.
//! - An object found by an entry gets the entry's bit (+0x718), and the
//!   requests are ranked by the distance from the camera (`0x4E7CD20`), so
//!   what is far ahead comes after what is near.
//!
//! So we add one entry: a copy of the wide one, small, with its middle where
//! the player will be. It asks for the near models there while the player is
//! still on the way. Nothing is taken from the title's own searches.

use crate::hooks::Function;

/// Where the title makes the wide search, and what we read of it.
#[derive(Debug, Clone, Copy)]
pub struct RoadAhead {
    /// `wide_search(renderer, all: u8)`: adds one entry, or none.
    pub wide_search: Function,
    /// The place in it that gives the entry its options, and the place that
    /// writes the sphere: offsets and bytes.
    pub checks: [(usize, &'static [u8]); 2],
    /// The first entry, and the word with the number of entries.
    pub entries: usize,
    pub count: usize,
    /// The dword that says what the focus is (0: the player), and the one that
    /// is not 0 while a place overrides it.
    pub focus_kind: usize,
    pub focus_override: usize,
    /// The focus's velocity of this frame: three floats, metres a second.
    pub velocity: usize,
}

/// The bytes of an entry.
pub const ENTRY_SIZE: usize = 0xB50;
/// No entry is added when the list has this many: it holds 56, and the title
/// adds some after us.
pub const ENTRIES_MOST: u16 = 44;
/// The sphere in an entry: x, y, z, radius, then each of them four times.
pub const ENTRY_SPHERE: usize = 0x570;
pub const ENTRY_SPHERE_WIDE: usize = 0x580;
/// The place the levels of detail go by: x, y, z.
pub const ENTRY_DETAIL_PLACE: usize = 0x610;
/// The entry's options (8 bytes), and what they are for the wide search when
/// the player does not aim.
pub const ENTRY_OPTIONS: usize = 0x708;
pub const WIDE_OPTIONS: u64 = 0x180_100A;

const BUILD_1021: RoadAhead = RoadAhead {
    // push r15; push r14; push r12.
    wide_search: Function { rva: 0xF2_D140, entry: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x54], rip_relative: &[] },
    checks: [
        // or rax, 180100Ah; mov [rsi+708h], rax.
        (0xF2_D22F, &[0x48, 0x0D, 0x0A, 0x10, 0x80, 0x01, 0x48, 0x89, 0x86, 0x08, 0x07, 0x00, 0x00]),
        // vmovaps [rsi+570h], xmm1; vmovaps [rsi+580h], xmm3.
        (
            0xF2_D375,
            &[0xC5, 0xF8, 0x29, 0x8E, 0x70, 0x05, 0x00, 0x00, 0xC5, 0xF8, 0x29, 0x9E, 0x80, 0x05, 0x00, 0x00],
        ),
    ],
    entries: 0x852_8500,
    count: 0x854_FE80,
    focus_kind: 0xAB5_6F20,
    focus_override: 0xAB5_6F70,
    velocity: 0x7C3_2930,
};

/// The table for the build with this BLAKE3 hash, if there is one.
pub fn build(blake3_hex: &str) -> Option<RoadAhead> {
    blake3_hex
        .eq_ignore_ascii_case("b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93")
        .then_some(BUILD_1021)
}

/// The seconds ahead that `1` or `on` stand for. On the three recorded drives
/// through the city at 40 m/s a straight line of 2 s ends in the sphere round
/// it in 99 of 100 frames, one of 3 s, with 1.4 times the ground to search, in
/// 92 to 97; going on with the bend for a second was no better than straight.
const SECONDS: f32 = 2.0;

/// Reads the switch: the seconds to look ahead, 2 to 4; `1` or `on` for 2.
/// Nothing, `0`, `off` or anything else leaves the title as it is.
pub fn parse_seconds(raw: &str) -> Option<f32> {
    let raw = raw.trim();
    if ["1", "on", "true", "yes"].iter().any(|word| raw.eq_ignore_ascii_case(word)) {
        return Some(SECONDS);
    }
    raw.parse::<f32>().ok().filter(|s| (2.0..=4.0).contains(s))
}

/// At this speed (m/s) we begin to look ahead, and at this one we look all the
/// way: 36 and 65 km/h.
const SPEED_FROM: f32 = 10.0;
const SPEED_FULL: f32 = 18.0;
/// Faster than anything on a road: a place that was set, or a wrong reading.
const SPEED_MOST: f32 = 120.0;
/// Never further ahead than this, and never for less (metres).
const WAY_MOST: f32 = 140.0;
const WAY_LEAST: f32 = 20.0;
/// The sphere: this and half the way ahead (metres).
const RADIUS_LEAST: f32 = 60.0;
/// Up and down hill, at most (metres).
const CLIMB_MOST: f32 = 20.0;
/// So many metres a second the way grows, only while the player drives: 80 m
/// take 5 s. (Until 26 Dec 2026 a share was charged at a stand, and the first
/// frame at speed asked for all of 140 m at once: in both runs of it one frame
/// 5 s into the drive had 729 and 751 reads, against 53 to 695 without.)
const WAY_UP: f32 = 15.0;
/// And so many it shrinks, when the player slows down or the room gets less.
const WAY_DOWN: f32 = 160.0;
/// A frame longer than this lets the way grow no more than one of this length.
const STEP_MOST: f32 = 0.1;

const MB: u64 = 1 << 20;
/// With this much of the card's memory free, or a tenth of what may be used if
/// that is more, nothing is asked for: the card is nearly full...
const FREE_NONE: u64 = 700 * MB;
/// ...and with this much on top of it all of it is.
const FREE_MORE: u64 = 800 * MB;

/// The part (0 to 1) of our search the card has room for. `memory` is what is
/// used and what may be used, in bytes; `pressure` is not 0 while the title's
/// own pool turns textures away.
pub fn room(memory: Option<(u64, u64)>, pressure: u32) -> f32 {
    let Some((used, budget)) = memory.filter(|_| pressure == 0) else { return 0.0 };
    let free = budget.saturating_sub(used);
    (free.saturating_sub(FREE_NONE.max(budget / 10)) as f32 / FREE_MORE as f32).min(1.0)
}

/// Where to search beside the title's own search.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sphere {
    pub middle: [f32; 3],
    pub radius: f32,
}

/// How far ahead we look now.
#[derive(Debug, Clone, Copy, Default)]
pub struct Way {
    metres: f32,
}

impl Way {
    pub const fn new() -> Self {
        Way { metres: 0.0 }
    }

    /// One frame, `dt` seconds after the last. `None`: search nothing more.
    ///
    /// The line is straight: the place, and the velocity for the time the way
    /// takes. The way grows by [`WAY_UP`] however fast the speed or the room
    /// came, so that what is asked for comes a little at a time.
    pub fn step(&mut self, place: [f32; 3], velocity: [f32; 3], seconds: f32, room: f32, dt: f32) -> Option<Sphere> {
        let speed = velocity[0].hypot(velocity[1]);
        if !place.iter().chain(&velocity).all(|v| v.is_finite()) || speed > SPEED_MOST || !(0.0..=1.0).contains(&dt) {
            *self = Way::new();
            return None;
        }
        // A card that is nearly full: at once, and from the start when there is room again.
        if room <= 0.0 {
            *self = Way::new();
            return None;
        }
        let eager = ((speed - SPEED_FROM) / (SPEED_FULL - SPEED_FROM)).clamp(0.0, 1.0);
        let whole = (speed * seconds * eager * room.min(1.0)).min(WAY_MOST);
        // (Slower than `SPEED_FROM` the whole is nothing: a stand charges nothing.)
        self.metres += (whole - self.metres).clamp(-dt * WAY_DOWN, dt.min(STEP_MOST) * WAY_UP);
        if speed < SPEED_FROM || self.metres < WAY_LEAST {
            return None;
        }
        let lead = self.metres / speed;
        let climb = (velocity[2] * lead).clamp(-CLIMB_MOST, CLIMB_MOST);
        Some(Sphere {
            middle: [place[0] + velocity[0] * lead, place[1] + velocity[1] * lead, place[2] + climb],
            radius: RADIUS_LEAST + self.metres / 2.0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1.0 / 45.0;

    /// `frames` frames at one velocity, all room, the last answer.
    fn drive(way: &mut Way, velocity: [f32; 3], seconds: f32, frames: usize) -> Option<Sphere> {
        (0..frames).map(|_| way.step([100.0, 200.0, 5.0], velocity, seconds, 1.0, DT)).last().flatten()
    }

    /// How far ahead of the origin.
    fn ahead(sphere: Option<Sphere>) -> f32 {
        sphere.map_or(0.0, |s| s.middle[0].hypot(s.middle[1]))
    }

    #[test]
    fn the_switch_takes_two_to_four_seconds() {
        assert_eq!(parse_seconds(" 1 "), Some(2.0));
        assert_eq!(parse_seconds("on"), Some(2.0));
        assert_eq!(parse_seconds("True"), Some(2.0));
        assert_eq!(parse_seconds("2.5"), Some(2.5));
        for off in ["", "0", "off", "1.9", "4.1", "-3", "NaN", "inf"] {
            assert_eq!(parse_seconds(off), None, "{off}");
        }
    }

    #[test]
    fn standing_and_walking_search_nothing_more() {
        let mut way = Way::new();
        assert_eq!(drive(&mut way, [0.0; 3], 2.0, 400), None);
        assert_eq!(drive(&mut way, [7.0, 0.0, 0.0], 2.0, 400), None);
        assert_eq!(way.metres, 0.0, "nothing is saved up for later");
    }

    /// The fault of 24 Dec 2026: 0 to 140 m in the first frame at speed, after
    /// a stand in which the share was charged.
    #[test]
    fn from_a_stand_to_full_speed_the_way_grows_slowly() {
        let mut way = Way::new();
        assert_eq!(drive(&mut way, [0.0; 3], 2.0, 900), None);
        let (mut last, mut first, mut full) = (0.0f32, None, None);
        for frame in 0..400u16 {
            let now = ahead(way.step([0.0; 3], [40.0, 0.0, 0.0], 2.0, 1.0, DT));
            if now > 0.0 && first.is_none() {
                assert!(now < WAY_LEAST + 1.0, "{now}");
                first = Some(frame);
            } else {
                assert!(now - last <= WAY_UP * DT + 0.01, "{last} to {now}");
            }
            if now > 79.9 && full.is_none() {
                full = Some(frame);
            }
            last = now;
        }
        assert!((55..=65).contains(&first.unwrap()), "{first:?}: 20 m after 1.3 s");
        assert!((235..=245).contains(&full.unwrap()), "{full:?}: 80 m after 5.3 s");
        assert!((last - 80.0).abs() < 0.1, "{last}");
    }

    #[test]
    fn a_long_frame_does_not_make_up_for_the_ramp() {
        let mut way = Way::new();
        way.step([0.0; 3], [40.0, 0.0, 0.0], 2.0, 1.0, 1.0);
        assert!((way.metres - WAY_UP * STEP_MOST).abs() < 0.001, "{}", way.metres);
    }

    #[test]
    fn a_straight_road_is_searched_where_the_player_will_be() {
        let mut way = Way::new();
        let s = drive(&mut way, [0.0, 30.0, 0.0], 2.0, 400).unwrap();
        assert!((s.middle[0] - 100.0).abs() < 0.1 && (s.middle[1] - 260.0).abs() < 0.5, "{s:?}");
        assert!((s.radius - 90.0).abs() < 0.5, "{s:?}");
    }

    #[test]
    fn it_never_goes_further_than_the_most() {
        let mut way = Way::new();
        let s = drive(&mut way, [80.0, 0.0, 0.0], 4.0, 600).unwrap();
        assert!((s.middle[0] - 240.0).abs() < 0.5, "{s:?}");
        assert!((s.radius - 130.0).abs() < 0.5, "{s:?}");
    }

    #[test]
    fn the_line_is_straight_also_in_a_bend_and_no_steeper_than_the_most() {
        let mut way = Way::new();
        let (mut last, mut angle) = (None, 3.1f32);
        for _ in 0..400 {
            angle += 0.3 * DT;
            last = way.step([0.0; 3], [30.0 * angle.cos(), 30.0 * angle.sin(), 0.0], 2.0, 1.0, DT);
        }
        let m = last.unwrap().middle;
        assert!((m[0] - 60.0 * angle.cos()).abs() < 0.5 && (m[1] - 60.0 * angle.sin()).abs() < 0.5, "{m:?}");
        let s = drive(&mut way, [30.0, 0.0, 6.0], 2.0, 10).unwrap();
        assert!((s.middle[2] - 17.0).abs() < 0.1, "{s:?}");
        let s = drive(&mut way, [30.0, 0.0, -25.0], 2.0, 10).unwrap();
        assert!((s.middle[2] + 15.0).abs() < 0.1, "{s:?}");
    }

    #[test]
    fn it_shrinks_with_the_room_and_a_full_card_ends_it_at_once() {
        let mut way = Way::new();
        assert!((ahead(drive(&mut way, [30.0, 0.0, 0.0], 2.0, 400).map(|s| Sphere {
            middle: [s.middle[0] - 100.0, s.middle[1] - 200.0, 0.0],
            ..s
        })) - 60.0)
            .abs()
            < 0.5);
        let v = [30.0, 0.0, 0.0];
        for _ in 0..20 {
            way.step([0.0; 3], v, 2.0, 0.5, DT);
        }
        assert!((way.metres - 30.0).abs() < 0.1, "{}", way.metres);
        assert_eq!(way.step([0.0; 3], v, 2.0, 0.0, DT), None);
        // Room again: from the start, not from where it was.
        assert_eq!(way.step([0.0; 3], v, 2.0, 1.0, DT), None);
        assert!(way.metres < 1.0, "{}", way.metres);
    }

    #[test]
    fn a_short_stop_costs_the_ramp_but_a_slow_corner_does_not() {
        let mut way = Way::new();
        drive(&mut way, [30.0, 0.0, 0.0], 2.0, 400);
        assert_eq!(drive(&mut way, [9.0, 0.0, 0.0], 2.0, 4), None);
        assert!(way.metres > 40.0, "{}", way.metres);
        drive(&mut way, [0.0; 3], 2.0, 45);
        assert_eq!(way.metres, 0.0);
    }

    #[test]
    fn a_wrong_reading_starts_anew() {
        for wrong in [[f32::NAN, 0.0, 0.0], [500.0, 0.0, 0.0], [0.0, 0.0, f32::INFINITY]] {
            let mut way = Way::new();
            assert!(drive(&mut way, [30.0, 0.0, 0.0], 2.0, 400).is_some());
            assert_eq!(way.step([0.0; 3], wrong, 2.0, 1.0, DT), None);
            assert_eq!(way.step([0.0; 3], [30.0, 0.0, 0.0], 2.0, 1.0, DT), None);
        }
    }

    #[test]
    fn a_full_card_or_a_pool_that_turns_away_has_no_room() {
        let gb = 1024 * MB;
        assert_eq!(room(None, 0), 0.0);
        assert_eq!(room(Some((7 * gb, 7 * gb + 500 * MB)), 0), 0.0);
        assert_eq!(room(Some((9 * gb, 8 * gb)), 0), 0.0);
        assert_eq!(room(Some((6 * gb, 11 * gb)), 0), 1.0);
        assert_eq!(room(Some((6 * gb, 11 * gb)), 1), 0.0);
        // The 700 MB count up to a budget of 7,000 MB...
        assert!((room(Some((5_000 * MB, 6_100 * MB)), 0) - 0.5).abs() < 0.01);
        // ...and a tenth from there on: 9,203 of 10,203 MB used is nearly full.
        assert_eq!(room(Some((9_203 * MB, 10_203 * MB)), 0), 0.0);
        assert!((room(Some((7_783 * MB, 10_203 * MB)), 0) - 1.0).abs() < 0.01);
    }
    #[test]
    fn only_the_known_build_has_a_table() {
        assert!(build("00").is_none());
        let t = build("B99F876B74D4A77F03AF5F878223B27BD647B5C35A79D5DECD9F716504239E93").unwrap();
        // The number of entries lies right behind the list of 56.
        assert_eq!(t.entries + 56 * ENTRY_SIZE, t.count);
        assert!(t.wide_search.entry.len() >= 5);
    }
}
