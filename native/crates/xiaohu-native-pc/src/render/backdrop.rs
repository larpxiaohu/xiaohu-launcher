//! The blurred picture behind the radar is made only where the radar is (`XIAOHU_NATIVE_PC_BACKDROP_NEAR=1`; off until it is measured and looked at).
//!
//! Behind the last pass over the picture the engine blurs all of it once more for its interface: a copy of the drawn size, five steps down to 80x45 and five up
//! again, 1.55 times the screen's points in all. In 502 whole frames that were written down nothing but the interface read that while one played: the
//! radar in every one, 5.5 % of the screen, and in six of them one or two boxes more (a hint, a message).
//!
//! So the eleven draws get a scissor: the radar's corner, and round it what the steps behind still take from ([`Watch::near`]). What lies outside keeps what was
//! blurred last. All of it is made
//! * in every eighth frame, so that what a new box shows in its first frame is no older than that;
//! * until the radar alone has read it, from the same place, for half a second, and again as soon as anybody else does;
//! * if the radar does not show it where it lies on the screen, if a step takes from further away than was thought, and on a picture that is not 16:9.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::engine::Pipe;
use super::laid;
use super::records::Says;
use super::recorder::Recorder;
use crate::engine::parts::{BACKDROP_NEAR, DISCARDS};

/// `PS_PassthroughCopy`, `PS_GaussianPyramidAnalysis`, `PS_GaussianPyramidSynthesis`, and the interface's program for a shape with a picture on it.
const COPIES: u64 = 0x8653_e7e2_dc1e_88dc;
const DOWN: u64 = 0xdfa5_3500_ff12_2e4e;
const UP: u64 = 0x488b_c9fa_4573_23b5;
const SHOWS: u64 = 0x4644_7d58_f495_4cd1;

/// The radar and what belongs to it lie left of the one and below the other, of the screen. (Measured in two pictures of 1 Jan 2027, 2560x1440: its shape goes
/// from 0.017 to 0.174 across and from 0.818 to 0.974 down. `CORNER` in `shaders/screen.hlsl` is for another question and begins a little lower.)
const CORNER: [f32; 2] = [0.25, 0.72];
/// So many frames the radar has to have been the only one.
const CALM: u32 = 30;
/// All of it is made in every so manieth frame.
const WHOLE: u64 = 8;
/// A step takes from no further than so many texels of what it reads, the filter's half included.
const REACH: f32 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Copies,
    Down,
    Up,
}

pub(super) fn step_of(pixel: u64) -> Option<Step> {
    of(pixel)
}

/// Whether a `Step::Copies` draw into `(target, size)` in `frame` belongs to the radar-only backdrop blur
/// (`laid::draws_radar()`, 16:9, radar alone in corner for `CALM` frames, non-whole-refresh check bypassed for speed resting).
pub(super) fn is_radar_only_copy(target: u32, size: [u32; 2], frame: u64) -> bool {
    laid::draws_radar() && watch().radar_only_copy(target, size, frame)
}

fn of(pixel: u64) -> Option<Step> {
    match pixel {
        COPIES => Some(Step::Copies),
        DOWN => Some(Step::Down),
        UP => Some(Step::Up),
        _ => None,
    }
}

/// The interface is recorded beside the picture's last passes, by another thread: what is known is of the frame before, or of this one.
struct Watch {
    /// The texture that is copied into first and blurred into last.
    picture: Option<u32>,
    /// Between those two: the size of what the next step reads (none: the whole picture), and the smallest so far.
    steps: Option<([u32; 2], [u32; 2])>,
    /// The smallest step of the last time.
    smallest: [u32; 2],
    /// The last frame in which somebody showed it, how many did, and where.
    frame: u64,
    shown: u32,
    place: [u32; 16],
    before: [u32; 16],
    /// Frames in a row with the same one.
    calm: u32,
    /// Why that began anew, since the last line: somebody else showed it or one from elsewhere, the radar moved, a frame had none, a wider step.
    anew: [u32; 4],
}

static WATCH: Mutex<Watch> = Mutex::new(Watch::new());
/// Copies with the scissor and without, since the last line.
static NEAR: AtomicU64 = AtomicU64::new(0);
static ALL: AtomicU64 = AtomicU64::new(0);

fn watch() -> MutexGuard<'static, Watch> {
    WATCH.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Watch {
    const fn new() -> Watch {
        Watch { picture: None, steps: None, smallest: [0; 2], frame: 0, shown: 0, place: [0; 16], before: [0; 16], calm: 0, anew: [0; 4] }
    }

    /// Whether `target` is the confirmed radar-only backdrop texture ready for speed-gated resting in `frame`.
    fn radar_only_copy(&self, target: u32, size: [u32; 2], frame: u64) -> bool {
        let alone = self.calm >= CALM && self.shown <= 1 && self.place == self.before;
        alone && frame.abs_diff(self.frame) <= 2 && !frame.is_multiple_of(WHOLE) && is_wide(size) && !self.smallest.contains(&0) && self.picture == Some(target)
    }

    /// Where a step has to draw into a target of this size (left, top, right, bottom). `None`: everywhere. Changes nothing: a draw may ask twice.
    fn near(&self, step: Step, target: u32, size: [u32; 2], frame: u64) -> Option<[i32; 4]> {
        let alone = self.calm >= CALM && self.shown <= 1 && self.place == self.before;
        let known = alone && frame.abs_diff(self.frame) <= 2 && !frame.is_multiple_of(WHOLE);
        if !known || !is_wide(size) || self.smallest.contains(&0) {
            return None;
        }
        // In parts of the picture. Each step back takes from twice as fine a texture, so all of them together take from less than twice as far as the last.
        let texels = |n: f32, of: [u32; 2]| of.map(|s| n / s as f32);
        let round = match step {
            _ if self.picture == Some(target) => texels(2.0, size),
            Step::Copies => return None,
            _ if self.steps.is_none() => return None,
            Step::Up => texels(2.0 * REACH, size),
            // (As far as the way up takes from the smallest, and what each step down to that took from: each half as far as the next.)
            Step::Down => {
                let ([far, deep], [x, y]) = (texels(3.0 * REACH, self.smallest), texels(REACH, size));
                [far - x, deep - y]
            }
        };
        let [right, top] = [(CORNER[0] + round[0]).min(1.0) * size[0] as f32, (CORNER[1] - round[1]).max(0.0) * size[1] as f32];
        // (A hundredth of a texel is the sums' own.)
        Some([0, (top + 0.01).floor() as i32, (right - 0.01).ceil() as i32, size[1] as i32])
    }

    /// A step was drawn. `offset`: how far from each other it takes its samples, in parts of the picture; `None`: nobody could say.
    fn drew(&mut self, step: Step, target: u32, size: [u32; 2], offset: Option<[f32; 2]>) {
        if step == Step::Copies {
            if self.picture != Some(target) {
                self.calm = 0;
            }
            self.picture = Some(target);
            self.steps = Some(([0; 2], size));
            return;
        }
        let Some((reads, smallest)) = self.steps else { return };
        let reads = if reads == [0; 2] { size.map(|s| 2 * s) } else { reads };
        // (Down it takes three quarters of that at the most; half a texel is the filter's.)
        let part = if step == Step::Down { 0.75 } else { 1.0 };
        let fits = offset.is_some_and(|o| (0..2).all(|i| (o[i] * part).abs() * reads[i] as f32 <= REACH - 0.5));
        if !fits {
            self.calm = 0;
            self.anew[3] += 1;
        }
        if self.picture == Some(target) {
            self.steps = None;
            if self.smallest != smallest {
                (self.smallest, self.calm) = (smallest, 0);
            }
        } else {
            self.steps = Some((size, if size[1] < smallest[1] { size } else { smallest }));
        }
    }

    /// Somebody shows it, at this place ([`lies_still`]).
    fn is_shown(&mut self, frame: u64, place: [f32; 16]) {
        if frame != self.frame {
            let why = if self.shown != 1 {
                Some(0)
            } else if self.place != self.before {
                Some(1)
            } else {
                (frame != self.frame + 1).then_some(2)
            };
            self.calm = if why.is_none() { self.calm.saturating_add(1) } else { 0 };
            if let Some(why) = why {
                self.anew[why] += 1;
            }
            (self.before, self.frame, self.shown) = (self.place, frame, 0);
        }
        self.place = place.map(f32::to_bits);
        self.shown += if lies_still(&place) && in_the_corner(&place) { 1 } else { 2 };
    }
}

/// 16:9, to a hundredth. (On another the interface lies in the middle, and the radar's corner is not the picture's.)
fn is_wide([w, h]: [u32; 2]) -> bool {
    h != 0 && (w as f32 * 9.0 / (h as f32 * 16.0) - 1.0).abs() < 0.01
}

/// Four rows of the interface's program: across and down on the screen (-1 to 1, up is more), and the same in the picture (0 to 1, down is more), each from a
/// corner's x, y, nothing, and 1. Whether the shape shows of the picture what lies behind it.
fn lies_still(rows: &[f32; 16]) -> bool {
    let row = |n: usize| [rows[4 * n], rows[4 * n + 1], rows[4 * n + 3]];
    let same = |screen: [f32; 3], picture: [f32; 3], sign: f32| {
        let want = [screen[0] * 0.5 * sign, screen[1] * 0.5 * sign, screen[2] * 0.5 * sign + 0.5];
        // (Of what a corner is multiplied by, a fiftieth; of the place, two thousandths of the screen. The engine cuts the piece of the picture to whole points:
        // a box 464 points wide had 0.4 % more across and 0.6 % less down than it covers (1 Jan 2027), 1.3 points of the 1704 that were drawn. The radar's shape is a
        // sixth of the screen each way, so as much is up to 0.9 % of it there and more where fewer points are drawn. A fiftieth of it is 0.003 of the screen, and
        // between the shape and the ends of [`CORNER`] there is more than twenty times that.)
        let most = want[0].abs().max(want[1].abs());
        most > 0.0 && (0..2).all(|i| (want[i] - picture[i]).abs() <= most * 2e-2) && (want[2] - picture[2]).abs() <= 2e-3
    };
    same(row(0), row(2), 1.0) && same(row(1), row(3), -1.0)
}

/// Whether the shape is the radar's by its place: where a corner of nought, its middle or its first corner, comes to lie in the picture.
fn in_the_corner(rows: &[f32; 16]) -> bool {
    (0.0..CORNER[0]).contains(&rows[11]) && (CORNER[1]..1.0).contains(&rows[15])
}

/// What both allow.
pub(super) fn within(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
    let [left, top] = [a[0].max(b[0]), a[1].max(b[1])];
    [left, top, a[2].min(b[2]).max(left), a[3].min(b[3]).max(top)]
}

impl Recorder {
    /// Where the draw that is being recorded has to draw, if it is one of those that blur for the radar.
    pub(super) fn backdrop_near(&self) -> Option<[i32; 4]> {
        let step = self.hashes()[2].and_then(of)?;
        let t = self.bound_colour()?;
        // (What is thrown away between frames, or lies where others draw too, does not keep what was blurred last.)
        let keeps = t.alias_slot.is_none() && !DISCARDS.on();
        let near = (keeps && laid::draws_radar()).then(|| watch().near(step, t.id, [t.title.width as u32, t.title.height], self.shared().space.frames())).flatten();
        if step == Step::Copies {
            let of = if near.is_some() { &NEAR } else { &ALL };
            of.fetch_add(1, Relaxed);
        }
        near
    }

    /// A draw was recorded: a step of the blur, or somebody who shows it.
    ///
    /// # Safety
    /// As [`Recorder::says`].
    pub(super) unsafe fn backdrop_drew(&mut self) {
        let Some(pixel) = self.hashes()[2] else { return };
        // SAFETY: the caller's.
        unsafe {
            if let Some(step) = of(pixel) {
                let Some(t) = self.bound_colour() else { return };
                let offset = match step {
                    Step::Copies => None,
                    Step::Down => self.numbers_said::<2>(6, 0),
                    Step::Up => self.numbers_said::<2>(1, 0),
                };
                watch().drew(step, t.id, [t.title.width as u32, t.title.height], offset);
            } else if pixel == SHOWS {
                let Some(t) = self.picture_said(Pipe::Graphics, (0, 0)) else { return };
                if watch().picture != Some(t.id) {
                    return;
                }
                // (Behind two colours. Whoever does not say where it is counts as one who is elsewhere.)
                let place = self.numbers_said::<16>(1, 32).unwrap_or([0.0; 16]);
                if !(lies_still(&place) && in_the_corner(&place)) {
                    // (Counted apart where the radar is: else a hint that stands for four frames takes all the lines, and the radar's own numbers are never said.)
                    static SAID: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
                    if SAID[usize::from(in_the_corner(&place))].fetch_add(1, Relaxed) < 4 {
                        tracing::info!("the blur behind the radar: somebody shows it elsewhere or from another place, so all of it is made ({place:?})");
                    }
                }
                watch().is_shown(self.shared().space.frames(), place);
            }
        }
    }

    /// Numbers of the constants at an entry of the last draw's first table.
    ///
    /// # Safety
    /// As [`Recorder::says`].
    unsafe fn numbers_said<const N: usize>(&mut self, entry: u32, at: u64) -> Option<[f32; N]> {
        // SAFETY: the caller's; room for as many bytes as are asked for, and any bytes are a number.
        unsafe {
            let Some(Says::Constant { address, size }) = self.says(Pipe::Graphics, 0, entry) else { return None };
            let bytes = 4 * N as u64;
            let mut numbers = [0f32; N];
            let space = &self.shared().space;
            (u64::from(size) >= at + bytes && space.read(space.title_address(address) + at, numbers.as_mut_ptr().cast(), bytes)).then_some(numbers)
        }
    }
}

/// For the log: since the last time.
pub(super) fn line() -> Option<String> {
    let [near, all] = [&NEAR, &ALL].map(|n| n.swap(0, Relaxed));
    (near > 0 || all > 0 && BACKDROP_NEAR.is_in_place()).then(|| {
        let [others, moved, gaps, wider] = std::mem::take(&mut watch().anew);
        format!(
            "the blur behind the radar: {near} times only where the radar is, {all} times all of it; the radar was not alone in {others} frames, had moved in {moved}, was missing before {gaps}, and {wider} steps took from further away (XIAOHU_NATIVE_PC_BACKDROP_NEAR=0: always all of it)"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PICTURE: u32 = 622;
    const DRAWN: [u32; 2] = [1704, 960];
    const SIZES: [[u32; 2]; 5] = [[1280, 720], [640, 360], [320, 180], [160, 90], [80, 45]];

    /// The plane the interface is drawn in, and the radar's shape there: its size, and where it begins.
    const PLANE: [f32; 2] = [3840.0, 2160.0];
    const RADAR: [f32; 2] = [602.0, 336.0];
    const AT: [f32; 2] = [64.0, 1767.0];

    /// As the radar's shape would say it if its corners counted in points from its first.
    fn radar() -> [f32; 16] {
        let ([w, h], [x, y]) = (PLANE, AT);
        [
            2.0 / w, 0.0, 0.0, 2.0 * x / w - 1.0, //
            0.0, -2.0 / h, 0.0, 1.0 - 2.0 * y / h, //
            1.0 / w, 0.0, 0.0, x / w, //
            0.0, 1.0 / h, 0.0, y / h,
        ]
    }

    /// The eleven draws of a frame, with how far apart their samples are in texels of what they read; what each was held to.
    fn blurs(w: &mut Watch, frame: u64, apart: f32) -> Vec<Option<[i32; 4]>> {
        let mut out = Vec::new();
        let mut draw = |w: &mut Watch, step, id, size, reads: [u32; 2]| {
            out.push(w.near(step, id, size, frame));
            w.drew(step, id, size, Some(reads.map(|r| apart / r as f32)));
        };
        draw(w, Step::Copies, PICTURE, DRAWN, [2560, 1440]);
        let mut reads = [2560, 1440];
        for (i, size) in SIZES.into_iter().enumerate() {
            draw(w, Step::Down, i as u32, size, reads);
            reads = size;
        }
        for (i, size) in SIZES.into_iter().enumerate().rev().skip(1) {
            draw(w, Step::Up, i as u32, size, reads);
            reads = size;
        }
        draw(w, Step::Up, PICTURE, DRAWN, reads);
        out
    }

    fn calm(apart: f32) -> Watch {
        let mut w = Watch::new();
        for frame in 1..=40 {
            let held = blurs(&mut w, frame, apart);
            assert!(frame > 30 || held.iter().all(Option::is_none), "{frame}");
            w.is_shown(frame, radar());
        }
        w
    }

    #[test]
    fn only_the_corner_is_blurred_once_the_radar_is_alone() {
        let mut w = calm(1.0);
        let held = blurs(&mut w, 41, 1.0);
        assert_eq!(held.len(), 11);
        let held: Vec<[i32; 4]> = held.into_iter().map(Option::unwrap).collect();
        // The first and the last: the corner and two texels.
        assert_eq!(held[0], [0, 689, 428, 960]);
        // The radar's whole shape lies in the corner.
        let (place, [w, h]) = (radar(), PLANE);
        assert!(place[11] + RADAR[0] / w < CORNER[0] && place[15] - 2.0 / h > CORNER[1] && place[15] + RADAR[1] / h < 1.0, "{place:?}");
        assert_eq!(held[10], held[0]);
        // What a step takes from was made, four texels round what it makes.
        let parts = |r: [i32; 4], s: [u32; 2]| [r[2] as f32 / s[0] as f32, r[1] as f32 / s[1] as f32];
        let sizes: Vec<[u32; 2]> = [DRAWN].into_iter().chain(SIZES).chain(SIZES.into_iter().rev().skip(1)).chain([DRAWN]).collect();
        for n in 2..11 {
            let ([right, top], [made_right, made_top]) = (parts(held[n], sizes[n]), parts(held[n - 1], sizes[n - 1]));
            let [x, y] = sizes[n - 1].map(|s| REACH / s as f32);
            // (Each goes to whole texels: one of its own more than it has to.)
            let [own_x, own_y] = sizes[n].map(|s| 1.0 / s as f32);
            assert!(made_right + own_x + 1e-4 >= (right + x).min(1.0) && made_top - own_y - 1e-4 <= (top - y).max(0.0), "{n}: {:?} of {:?}", held[n - 1], sizes[n - 1]);
        }
        // A fifth of the work, or less.
        let area: i64 = held.iter().map(|r| i64::from(r[2] - r[0]) * i64::from(r[3] - r[1])).sum();
        let all: i64 = sizes.iter().map(|s| i64::from(s[0]) * i64::from(s[1])).sum();
        assert!(5 * area < all, "{area} of {all}");
    }

    #[test]
    fn all_of_it_is_made_now_and_then_and_when_anything_changes() {
        // Every eighth frame.
        assert!(blurs(&mut calm(1.0), 40, 1.0).iter().all(Option::is_none));
        // Another box, in this frame already and in those behind it.
        let mut w = calm(1.0);
        w.is_shown(41, radar());
        w.is_shown(41, radar());
        assert!(blurs(&mut w, 41, 1.0).iter().all(Option::is_none));
        w.is_shown(42, radar());
        assert!(blurs(&mut w, 42, 1.0).iter().all(Option::is_none));
        // The radar elsewhere, or showing something else than what is behind it.
        let mut moved = radar();
        moved[3] += 0.1;
        for place in [moved, [0.0; 16]] {
            let mut w = calm(1.0);
            w.is_shown(41, place);
            w.is_shown(42, place);
            w.is_shown(43, place);
            assert!(blurs(&mut w, 43, 1.0).iter().all(Option::is_none));
        }
        // Nobody showed it for a while.
        assert!(blurs(&mut calm(1.0), 45, 1.0).iter().all(Option::is_none));
        // A wider blur than the margins are for.
        assert!(blurs(&mut calm(5.0), 41, 5.0).iter().all(Option::is_none));
    }

    /// The numbers of a run (1 Jan 2027): a box at the upper left, whose corners count to 32767 from its middle, and whose picture is cut to whole points. It shows
    /// what lies behind it, but it is not the radar.
    #[test]
    fn a_shape_cut_to_whole_points_lies_still_and_only_the_radars_is_in_the_corner() {
        let hint = [
            5.5371524e-6, 1.7778177e-13, 0.0, -0.78549474, 0.0, -2.284152e-6, 0.0, 0.39319447, 2.7800832e-6, 8.926033e-14, 0.0, 0.10739435, 0.0, 1.1353245e-6, 0.0, 0.30364585,
        ];
        assert!(lies_still(&hint) && !in_the_corner(&hint));
        assert!(lies_still(&radar()) && in_the_corner(&radar()));
        // The same cut, of the radar's shape: it is alone as before. And the box beside it is somebody else.
        let mut cut = radar();
        (cut[8], cut[13]) = (cut[8] * 1.004, cut[13] * 0.994);
        let mut w = calm(1.0);
        for frame in 41..=80 {
            blurs(&mut w, frame, 1.0);
            w.is_shown(frame, cut);
        }
        assert!(blurs(&mut w, 81, 1.0).iter().all(Option::is_some));
        w.is_shown(81, hint);
        w.is_shown(82, cut);
        assert!(blurs(&mut w, 82, 1.0).iter().all(Option::is_none) && w.anew[0] > 0);
    }

    #[test]
    fn another_blur_with_the_same_programs_stays_whole() {
        let w = calm(1.0);
        // (A menu's: no copy before it. And a copy into something else.)
        assert_eq!(w.near(Step::Down, 7, [1280, 720], 41), None);
        assert_eq!(w.near(Step::Up, 7, [1280, 720], 41), None);
        assert_eq!(w.near(Step::Copies, 7, DRAWN, 41), None);
        assert!(w.near(Step::Copies, PICTURE, DRAWN, 41).is_some());
        assert_eq!(w.near(Step::Copies, PICTURE, [2292, 960], 41), None, "21:9");
    }

    #[test]
    fn a_shape_shows_what_lies_behind_it_or_not() {
        assert!(lies_still(&radar()));
        assert!(!lies_still(&[0.0; 16]));
        let mut whole = radar();
        (whole[8], whole[11]) = (1.0 / RADAR[0], 0.0);
        assert!(!lies_still(&whole), "all of the picture on a small shape");
        // One and a half of 720 points that are drawn is as far as its piece may be cut; a twentieth is another piece.
        let (mut cut, mut other) = (radar(), radar());
        cut[13] *= 1.0 + 1.5 / 720.0 * PLANE[1] / RADAR[1];
        other[13] *= 1.05;
        assert!(lies_still(&cut) && !lies_still(&other));
    }

    #[test]
    fn two_scissors_are_what_both_allow() {
        assert_eq!(within([0, 0, 100, 100], [0, 60, 30, 100]), [0, 60, 30, 100]);
        assert_eq!(within([50, 0, 100, 40], [0, 60, 30, 100]), [50, 60, 50, 60], "nothing, and not less");
    }
}
