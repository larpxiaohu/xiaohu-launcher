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

/// The seconds ahead that `1` or `on` stand for.
const SECONDS: f32 = 3.0;

/// Reads the switch: the seconds to look ahead, 2 to 4; `1` or `on` for 3.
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
/// A bend goes on as it is for this long, then the road is straight (seconds).
const BEND_SECONDS: f32 = 1.0;
/// The turn is smoothed over this, and never taken for more than this.
const TURN_SECONDS: f32 = 0.4;
const TURN_MOST: f32 = 1.2;
const BEND_MOST: f32 = 0.6;
/// Up and down hill, at most (metres).
const CLIMB_MOST: f32 = 20.0;
/// How long until all of the room is used, and until none is (seconds).
const MORE_SECONDS: f32 = 3.0;
const LESS_SECONDS: f32 = 0.5;

const MB: u64 = 1 << 20;
/// With this much of the card's memory free nothing is asked for, and with
/// this much all of it.
const FREE_NONE: u64 = 700 * MB;
const FREE_ALL: u64 = 1_500 * MB;

/// The part (0 to 1) of our search the card has room for. `memory` is what is
/// used and what may be used, in bytes; `pressure` is not 0 while the title's
/// own pool turns textures away.
pub fn room(memory: Option<(u64, u64)>, pressure: u32) -> f32 {
    let Some((used, budget)) = memory.filter(|_| pressure == 0) else { return 0.0 };
    let free = budget.saturating_sub(used);
    (free.saturating_sub(FREE_NONE) as f32 / (FREE_ALL - FREE_NONE) as f32).min(1.0)
}

/// Where to search beside the title's own search.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sphere {
    pub middle: [f32; 3],
    pub radius: f32,
}

/// What the way of the last frames says about the next seconds.
#[derive(Debug, Clone, Copy, Default)]
pub struct Way {
    heading: Option<f32>,
    /// Radians a second, to the left.
    turn: f32,
    /// The part of the room we use now, 0 to 1.
    share: f32,
}

impl Way {
    pub const fn new() -> Self {
        Way { heading: None, turn: 0.0, share: 0.0 }
    }

    /// One frame, `dt` seconds after the last. `None`: search nothing more.
    pub fn step(&mut self, place: [f32; 3], velocity: [f32; 3], seconds: f32, room: f32, dt: f32) -> Option<Sphere> {
        let speed = velocity[0].hypot(velocity[1]);
        if !place.iter().chain(&velocity).all(|v| v.is_finite()) || speed > SPEED_MOST || !(0.0..=1.0).contains(&dt) {
            *self = Way::new();
            return None;
        }
        let limit = if room > self.share { dt / MORE_SECONDS } else { dt / LESS_SECONDS };
        self.share += (room - self.share).clamp(-limit, limit);
        if speed < SPEED_FROM {
            self.heading = None;
            self.turn = 0.0;
            return None;
        }
        let heading = velocity[1].atan2(velocity[0]);
        if let Some(before) = self.heading.replace(heading)
            && dt > 0.0
        {
            let turned = (heading - before + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
            let now = (turned / dt).clamp(-TURN_MOST, TURN_MOST);
            self.turn += (now - self.turn) * (1.0 - (-dt / TURN_SECONDS).exp());
        }
        let eager = ((speed - SPEED_FROM) / (SPEED_FULL - SPEED_FROM)).min(1.0);
        let lead = seconds * eager * self.share;
        let way = (speed * lead).min(WAY_MOST);
        if way < WAY_LEAST {
            return None;
        }
        // The time that way takes; the bend's mean over it.
        let lead = way / speed;
        let bent = if lead <= BEND_SECONDS { lead / 2.0 } else { BEND_SECONDS - BEND_SECONDS * BEND_SECONDS / (2.0 * lead) };
        let toward = heading + (self.turn * bent).clamp(-BEND_MOST, BEND_MOST);
        let climb = (velocity[2] * lead.min(BEND_SECONDS)).clamp(-CLIMB_MOST, CLIMB_MOST);
        Some(Sphere {
            middle: [place[0] + way * toward.cos(), place[1] + way * toward.sin(), place[2] + climb],
            radius: RADIUS_LEAST + way / 2.0,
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

    #[test]
    fn the_switch_takes_two_to_four_seconds() {
        assert_eq!(parse_seconds(" 1 "), Some(3.0));
        assert_eq!(parse_seconds("on"), Some(3.0));
        assert_eq!(parse_seconds("True"), Some(3.0));
        assert_eq!(parse_seconds("2.5"), Some(2.5));
        for off in ["", "0", "off", "1.9", "4.1", "-3", "NaN", "inf"] {
            assert_eq!(parse_seconds(off), None, "{off}");
        }
    }

    #[test]
    fn standing_and_walking_search_nothing_more() {
        let mut way = Way::new();
        assert_eq!(drive(&mut way, [0.0; 3], 3.0, 400), None);
        assert_eq!(drive(&mut way, [7.0, 0.0, 0.0], 3.0, 400), None);
    }

    #[test]
    fn a_straight_road_is_searched_where_the_player_will_be() {
        let mut way = Way::new();
        let s = drive(&mut way, [0.0, 30.0, 0.0], 3.0, 400).unwrap();
        assert!((s.middle[0] - 100.0).abs() < 0.1 && (s.middle[1] - 290.0).abs() < 0.5, "{s:?}");
        assert!((s.radius - 105.0).abs() < 0.5, "{s:?}");
    }

    #[test]
    fn it_never_goes_further_than_the_most() {
        let mut way = Way::new();
        let s = drive(&mut way, [80.0, 0.0, 0.0], 4.0, 400).unwrap();
        assert!((s.middle[0] - 240.0).abs() < 0.5, "{s:?}");
        assert!((s.radius - 130.0).abs() < 0.5, "{s:?}");
    }

    #[test]
    fn a_bend_moves_it_to_the_inside_and_across_the_seam_of_the_angle() {
        for start in [0.0f32, 3.1] {
            let mut way = Way::new();
            let mut last = None;
            let mut angle = start;
            for _ in 0..400 {
                angle += 0.3 * DT;
                last = way.step([0.0; 3], [30.0 * angle.cos(), 30.0 * angle.sin(), 0.0], 3.0, 1.0, DT);
            }
            let m = last.unwrap().middle;
            let off = m[1].atan2(m[0]) - angle;
            let off = (off + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
            assert!((0.2..0.3).contains(&off), "{off}");
        }
    }

    #[test]
    fn it_grows_slowly_with_the_room_and_goes_at_once_without() {
        let mut way = Way::new();
        assert_eq!(way.step([0.0; 3], [30.0, 0.0, 0.0], 3.0, 1.0, DT), None);
        assert!(drive(&mut way, [30.0, 0.0, 0.0], 3.0, 400).is_some());
        let left = (0..200).filter(|_| way.step([0.0; 3], [30.0, 0.0, 0.0], 3.0, 0.0, DT).is_some()).count();
        assert!((10..=24).contains(&left), "{left}");
    }

    #[test]
    fn a_wrong_reading_starts_anew() {
        for wrong in [[f32::NAN, 0.0, 0.0], [500.0, 0.0, 0.0], [0.0, 0.0, f32::INFINITY]] {
            let mut way = Way::new();
            assert!(drive(&mut way, [30.0, 0.0, 0.0], 3.0, 400).is_some());
            assert_eq!(way.step([0.0; 3], wrong, 3.0, 1.0, DT), None);
            assert_eq!(way.step([0.0; 3], [30.0, 0.0, 0.0], 3.0, 1.0, DT), None);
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
        assert!((room(Some((6 * gb, 6 * gb + 1_100 * MB)), 0) - 0.5).abs() < 0.01);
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
