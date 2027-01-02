//! The structures of far people and cars are brought up to date in every second or third frame (`XIAOHU_NATIVE_PC_RAY_FAR_BEAT=1`, off by itself;
//! `engine::parts::RAY_FAR_BEAT`).
//!
//! In every frame the engine has the structure of each moving thing that rays may hit brought up to date: its corners are unpacked, the structure is fitted to
//! them, and its triangles are kept for whoever hits them. That grows with the people around: some 10 to 30 structures a frame on an empty street, 200 to 340
//! in a busy one. Where such a thing stands is not in its structure but in the list of instances, which is built in every frame as ever. So what waits here
//! is a limb's or a wheel's place within the thing and nothing else, and it is seen by rays alone (reflections, indirect light, shadows that rays make): what
//! is drawn does not go by it.
//!
//! **Who waits.** From [`FROM`] metres on a thing has every second turn, from twice that every third, and never more than [`LONGEST`] lies between two turns:
//! under 40 frames a second nobody waits. Only one that was asked for in the frame before too: an update the engine itself asks for now and then is never
//! left out. They do not all wait in the same frame ([`lane`]), so the frames stay alike.
//!
//! **What stays behind.** The engine does not say which update is a thing's last. If that one was left out, the structure keeps the shape of a frame or two
//! before (less than a twentieth of a second of its last movement) until the thing moves again.
//!
//! **How far it is.** The lists of instances give places counted from the camera (the engine's walk takes the camera's place off: `place.rs` of
//! `xiaohu-native-ray-gather`). They may lie in the card's memory, which a processor reads slowly, so [`PIECE`] of them are read in a frame, of the longest
//! list, and a whole one in ten to twenty frames. Whether the places are the camera's is not taken on trust: a round counts only if something lies right at
//! the middle and a good part of all near it ([`Tally::is_the_cameras`]). If not, or for a thing that no round has shown lately, every update is done.
//!
//! Nothing is freed or made here. A structure that waits is the one of the frame before, whole, and its kept triangles are those it was fitted to.
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

/// From so many metres on a thing waits (`XIAOHU_NATIVE_PC_RAY_FAR_BEAT_FROM`, 5 to 200).
const FROM: f32 = 15.0;
/// The longest between two turns of a thing that moves, in seconds.
const LONGEST: f32 = 0.05;
/// So many instances are read in a frame.
pub(in crate::render) const PIECE: usize = 96;
/// A shorter list says nothing of where the camera is.
const LEAST: u32 = 32;
/// A distance is believed for so many rounds after its own, and the rounds while the last look is no longer ago than so many frames.
const ROUNDS: u32 = 2;
const LATELY: u64 = 60;
/// Who was not asked for in so many frames is forgotten.
const FORGOTTEN: u64 = 600;
/// What lies right at the camera, and what lies near it (metres).
const AT_IT: f32 = 12.0;
const NEAR: f32 = 200.0;

/// What one round through a list has shown.
#[derive(Clone, Copy, Debug)]
struct Tally {
    all: u32,
    near: u32,
    nearest: f32,
}

impl Tally {
    const NONE: Tally = Tally { all: 0, near: 0, nearest: f32::INFINITY };

    fn takes(&mut self, apart: f32) {
        self.all += 1;
        self.near += u32::from(apart <= NEAR);
        self.nearest = self.nearest.min(apart);
    }

    /// Whether the places are counted from the camera. (From the map's middle nearly all would be far, and nothing at nought.)
    fn is_the_cameras(&self) -> bool {
        self.all >= LEAST && self.nearest <= AT_IT && self.near * 4 >= self.all
    }
}

/// A structure that is brought up to date.
#[derive(Clone, Copy, Debug)]
struct Moving {
    /// How near an instance of it was in the last round that showed one, and in the one before; and which round that was.
    apart: [f32; 2],
    round: Option<u32>,
    /// The frame it was asked for last, and how many updates in a row were left out.
    asked: u64,
    rested: u32,
}

impl Moving {
    const NEW: Moving = Moving { apart: [f32::INFINITY; 2], round: None, asked: u64::MAX, rested: 0 };

    fn seen(&mut self, apart: f32, round: u32) {
        if self.round == Some(round) {
            self.apart[0] = self.apart[0].min(apart);
            return;
        }
        let before = if self.round.is_some_and(|r| r.wrapping_add(1) == round) { self.apart[0] } else { f32::INFINITY };
        (self.apart, self.round) = ([apart, before], Some(round));
    }

    /// How far it is, if a round has shown it lately. (Of two instances the nearer one counts, also while a round has shown only the other so far.)
    fn distance(&self, round: u32) -> Option<f32> {
        self.round.filter(|&r| round.wrapping_sub(r) <= ROUNDS).map(|_| self.apart[0].min(self.apart[1]))
    }

    /// Whether the update asked for in frame `now` is left out, with a turn in `every` frames.
    fn rests(&mut self, lane: u64, now: u64, every: u32) -> bool {
        let on_the_way = self.asked.checked_add(1) == Some(now);
        self.asked = now;
        let rests = on_the_way && self.rested + 1 < every && (lane + now) % u64::from(every) != 0;
        self.rested = if rests { self.rested + 1 } else { 0 };
        rests
    }
}

/// In how many frames a thing so far away has one turn, where a frame takes `mean` seconds (nought: nobody knows).
fn every(apart: f32, from: f32, mean: f32) -> u32 {
    let wanted = match apart {
        a if a >= 2.0 * from => 3,
        a if a >= from => 2,
        _ => 1,
    };
    // (A hundredth more: 60 frames a second are 59.9 as well.)
    let most = if mean > 0.0 { (LONGEST * 1.01 / mean) as u32 } else { 1 };
    wanted.min(most.max(1))
}

/// Which of the frames is a structure's own.
fn lane(at: u64) -> u64 {
    (at >> 8).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40
}

/// The metres a word gives, if they are some.
fn from_of(said: Option<&str>) -> f32 {
    said.and_then(|v| v.trim().parse().ok()).filter(|m: &f32| (5.0..=200.0).contains(m)).unwrap_or(FROM)
}

struct State {
    of: HashMap<u64, Moving>,
    round: u32,
    /// Where in the list the next piece begins.
    next: u32,
    tally: Tally,
    /// Whether the last whole round was the camera's, and what it showed.
    sure: bool,
    last: Tally,
    /// The frame of the last look, and the longest list of this frame and of the one before.
    looked: Option<u64>,
    longest: [u32; 2],
    /// When the last frame ended.
    ended: Option<Instant>,
}

impl State {
    fn round_is_over(&mut self) {
        (self.sure, self.last) = (self.tally.is_the_cameras(), self.tally);
        self.tally = Tally::NONE;
        self.round = self.round.wrapping_add(1);
        self.next = 0;
    }
}

/// See the module.
pub(super) struct Beat {
    from: f32,
    state: Mutex<State>,
    /// A frame's mean length in seconds (f32 bits).
    mean: AtomicU32,
    asked: AtomicU64,
    rested: AtomicU64,
}

impl Beat {
    pub(super) fn new() -> Beat {
        Beat::beginning_at(from_of(std::env::var("XIAOHU_NATIVE_PC_RAY_FAR_BEAT_FROM").ok().as_deref()))
    }

    fn beginning_at(from: f32) -> Beat {
        let state = State {
            of: HashMap::new(),
            round: 0,
            next: 0,
            tally: Tally::NONE,
            sure: false,
            last: Tally::NONE,
            looked: None,
            longest: [0; 2],
            ended: None,
        };
        Beat { from, state: Mutex::new(state), mean: AtomicU32::new(0), asked: AtomicU64::new(0), rested: AtomicU64::new(0) }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A list of `count` instances is built in frame `now`: from which on, and how many of them [`Self::sees`] wants to have. One list a frame.
    pub(super) fn window(&self, now: u64, count: u32) -> Option<(u32, usize)> {
        let s = &mut *self.state();
        s.longest[0] = s.longest[0].max(count);
        // (The engine builds several lists, most of them short. The longest is a little shorter or longer from frame to frame.)
        if count < LEAST || count < s.longest[1] - s.longest[1] / 4 || s.looked == Some(now) {
            return None;
        }
        s.looked = Some(now);
        if s.next >= count {
            s.round_is_over();
        }
        Some((s.next, PIECE.min((count - s.next) as usize)))
    }

    /// What a [`Self::window`] of a list of `count` has: descriptions of instances, as Direct3D has them.
    pub(super) fn sees(&self, count: u32, instances: &[[u32; 16]]) {
        let s = &mut *self.state();
        for d in instances {
            let at = u64::from(d[14]) | u64::from(d[15]) << 32;
            let apart = [d[3], d[7], d[11]].into_iter().map(|v| f32::from_bits(v).powi(2)).sum::<f32>().sqrt();
            if at == 0 || !apart.is_finite() {
                continue;
            }
            s.tally.takes(apart);
            let round = s.round;
            if let Some(m) = s.of.get_mut(&at) {
                m.seen(apart, round);
            }
        }
        s.next += instances.len() as u32;
        if s.next >= count {
            s.round_is_over();
        }
    }

    /// Whether the update of the structure at `at`, asked for in frame `now`, is left out.
    pub(super) fn rests(&self, at: u64, now: u64) -> bool {
        let s = &mut *self.state();
        let known = s.sure && s.looked.is_some_and(|l| now.saturating_sub(l) <= LATELY);
        let round = s.round;
        let m = s.of.entry(at).or_insert(Moving::NEW);
        let every = match m.distance(round) {
            Some(apart) if known => every(apart, self.from, f32::from_bits(self.mean.load(Relaxed))),
            _ => 1,
        };
        let rests = m.rests(lane(at), now, every);
        self.asked.fetch_add(1, Relaxed);
        self.rested.fetch_add(u64::from(rests), Relaxed);
        rests
    }

    /// Something is built anew at `at`: it may be of another thing than what was there.
    pub(super) fn anew(&self, at: u64) {
        self.state().of.remove(&at);
    }

    /// A frame is over, and `now` is the next one's number.
    pub(super) fn frame(&self, now: u64) {
        self.frame_at(now, Instant::now());
    }

    fn frame_at(&self, now: u64, at: Instant) {
        let s = &mut *self.state();
        s.longest = [0, s.longest[0]];
        if let Some(before) = s.ended.replace(at) {
            let (took, mean) = (at.saturating_duration_since(before).as_secs_f32().min(0.1), f32::from_bits(self.mean.load(Relaxed)));
            let mean = if mean > 0.0 { mean + (took - mean) * 0.1 } else { took };
            self.mean.store(mean.to_bits(), Relaxed);
        }
        if now % 512 == 0 {
            s.of.retain(|_, m| m.asked.saturating_add(FORGOTTEN) > now);
        }
    }

    /// For the log's line on structures; nothing while nobody was asked.
    pub(super) fn line(&self) -> String {
        let asked = self.asked.load(Relaxed);
        if asked == 0 {
            return String::new();
        }
        let s = self.state();
        format!(
            " (beside {} left out of {asked} asked for, of things {} m away or more; {} move; the last round saw {} instances, {} within {NEAR} m, the nearest at {:.1} m{})",
            self.rested.load(Relaxed),
            self.from,
            s.of.len(),
            s.last.all,
            s.last.near,
            s.last.nearest,
            if s.sure { "" } else { ": not counted from the camera, so nobody waits" }
        )
    }
}

// ---------------------------------------------------------------------------
// Distance-, behind-camera-, and angular-size-aware BLAS refit culling
// (`XIAOHU_NATIVE_PC_RAY_REFIT_CULL=1`, off by itself; `engine::parts::RAY_REFIT_CULL`).
// ---------------------------------------------------------------------------

/// Instances read per frame when [`RefitCull`] scans the longest camera-relative TLAS (~5 frames for 1,230 crowd instances).
pub(in crate::render) const CULL_PIECE: usize = 256;
/// Default behind-camera distance floor (metres; `XIAOHU_NATIVE_PC_RAY_REFIT_CULL_BEHIND`, 3 to 100).
const BEHIND_FROM: f32 = 6.0;
/// Signed distance behind the camera plane (metres) required before an instance counts as behind the camera,
/// keeping anything straddling the camera or the player's own vehicle at full rate.
const BEHIND_MARGIN: f32 = 2.5;
/// Maximum stale intervals (seconds) by tier: near/mid front keeps [`LONGEST`] (0.05 s); far/tiny front and near-behind allow 0.08 s; far-behind allows 0.10 s.
const LONGEST_FAR: f32 = 0.08;
const LONGEST_BEHIND_NEAR: f32 = 0.08;
const LONGEST_BEHIND: f32 = 0.10;
/// Fallback `tan(fov / 2)` (~60 deg vertical FoV) when the camera lens is not yet available.
const DEFAULT_TAN_HALF_FOV: f32 = 0.577_350_26;
/// Angular height factor (`scale / (apart * tan(fov / 2))`) thresholds for small/sub-pixel dynamic BLASes.
const SUBPIXEL_ANGULAR: f32 = 0.004;
const TINY_ANGULAR: f32 = 0.015;
const TINY_SCALE: f32 = 0.45;

/// Why a BLAS refit was skipped on this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reason {
    None,
    Far,
    Behind,
    Tiny,
}

/// Conservative summary of all instances of one BLAS seen within a single TLAS scan round.
///
/// Merges conservatively so a shared BLAS with any instance near, in front, or large keeps the stricter rate:
/// `apart` takes the minimum, `all_behind` takes logical AND, and `max_scale` takes the maximum.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Seen {
    apart: f32,
    all_behind: bool,
    max_scale: f32,
}

impl Seen {
    const NONE: Seen = Seen { apart: f32::INFINITY, all_behind: true, max_scale: 0.0 };

    fn takes(&mut self, apart: f32, behind: bool, scale: f32) {
        self.apart = self.apart.min(apart);
        self.all_behind = self.all_behind && behind;
        self.max_scale = self.max_scale.max(scale);
    }

    fn merge(self, other: Seen) -> Seen {
        Seen {
            apart: self.apart.min(other.apart),
            all_behind: self.all_behind && other.all_behind,
            max_scale: self.max_scale.max(other.max_scale),
        }
    }
}

/// Per-BLAS tracking entry for [`RefitCull`].
#[derive(Clone, Copy, Debug)]
struct CullMoving {
    seen: [Seen; 2],
    round: Option<u32>,
    asked: u64,
    rested: u32,
}

impl CullMoving {
    const NEW: CullMoving = CullMoving { seen: [Seen::NONE; 2], round: None, asked: u64::MAX, rested: 0 };

    fn observe(&mut self, apart: f32, behind: bool, scale: f32, round: u32) {
        if self.round == Some(round) {
            self.seen[0].takes(apart, behind, scale);
            return;
        }
        let before = if self.round.is_some_and(|r| r.wrapping_add(1) == round) { self.seen[0] } else { Seen::NONE };
        let mut fresh = Seen::NONE;
        fresh.takes(apart, behind, scale);
        (self.seen, self.round) = ([fresh, before], Some(round));
    }

    /// Most conservative observation across the latest and prior round, if seen within [`ROUNDS`].
    fn latest(&self, round: u32) -> Option<Seen> {
        let merged = self.round.filter(|&r| round.wrapping_sub(r) <= ROUNDS).map(|_| self.seen[0].merge(self.seen[1]))?;
        merged.apart.is_finite().then_some(merged)
    }

    fn rests(&mut self, lane: u64, now: u64, every: u32) -> bool {
        let on_the_way = self.asked.checked_add(1) == Some(now);
        self.asked = now;
        let rests = on_the_way && self.rested + 1 < every && (lane + now) % u64::from(every) != 0;
        self.rested = if rests { self.rested + 1 } else { 0 };
        rests
    }
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn row_len(a: u32, b: u32, c: u32) -> f32 {
    let [x, y, z] = [a, b, c].map(f32::from_bits);
    (x * x + y * y + z * z).sqrt()
}

/// Maximum row length of the 3x3 upper-left transform of a D3D12 instance descriptor.
/// Falls back to `1.0` when zero or non-finite so malformed or identity-less descriptors never trigger tiny culling.
fn instance_scale(d: &[u32; 16]) -> f32 {
    let rows = [row_len(d[0], d[1], d[2]), row_len(d[4], d[5], d[6]), row_len(d[8], d[9], d[10])];
    if !rows.into_iter().all(f32::is_finite) {
        return 1.0;
    }
    let s = rows[0].max(rows[1]).max(rows[2]);
    if s > 0.0 { s } else { 1.0 }
}

/// Extracts `(blas_va, distance_m, is_behind_camera, linear_scale)` from a D3D12 instance descriptor.
/// Instance translations are camera-relative in world axes (`xiaohu-native-ray-gather/src/place.rs`),
/// and `back` is the unit camera-back axis in world space (`engine/gather_rest.rs`), so `dot(pos, back) > BEHIND_MARGIN`
/// means strictly behind the camera plane.
fn instance_metrics(d: &[u32; 16], back: Option<[f32; 3]>) -> Option<(u64, f32, bool, f32)> {
    let at = u64::from(d[14]) | u64::from(d[15]) << 32;
    let pos = [f32::from_bits(d[3]), f32::from_bits(d[7]), f32::from_bits(d[11])];
    let apart = (pos[0] * pos[0] + pos[1] * pos[1] + pos[2] * pos[2]).sqrt();
    if at == 0 || !apart.is_finite() {
        return None;
    }
    let behind = back.is_some_and(|b| dot3(pos, b) > BEHIND_MARGIN);
    Some((at, apart, behind, instance_scale(d)))
}

/// Refit period (`1..=4`) and primary reason for a BLAS with conservative summary `seen`.
fn cull_every(seen: Seen, from: f32, behind_from: f32, tan_half_fov: f32, mean: f32) -> (u32, Reason) {
    if !seen.apart.is_finite() {
        return (1, Reason::None);
    }
    let fov_tan = if tan_half_fov.is_finite() && tan_half_fov > 0.05 { tan_half_fov } else { DEFAULT_TAN_HALF_FOV };
    let angular = if seen.apart > 0.0 && seen.max_scale.is_finite() && seen.max_scale > 0.0 {
        seen.max_scale / (seen.apart * fov_tan)
    } else {
        f32::INFINITY
    };
    let (wanted, cap_secs, reason) = if seen.all_behind && seen.apart >= behind_from {
        if seen.apart >= 2.0 * behind_from {
            (4, LONGEST_BEHIND, Reason::Behind)
        } else {
            (3, LONGEST_BEHIND_NEAR, Reason::Behind)
        }
    } else if seen.apart < from {
        (1, LONGEST, Reason::None)
    } else if seen.apart >= 3.5 * from {
        (4, LONGEST_FAR, Reason::Far)
    } else if angular < SUBPIXEL_ANGULAR {
        (4, LONGEST_FAR, Reason::Tiny)
    } else if seen.max_scale < TINY_SCALE && angular < TINY_ANGULAR {
        (3, LONGEST, Reason::Tiny)
    } else if seen.apart >= 2.0 * from {
        (3, LONGEST, Reason::Far)
    } else {
        (2, LONGEST, Reason::Far)
    };
    let most = if mean > 0.0 { (cap_secs * 1.01 / mean) as u32 } else { 1 };
    let every = wanted.min(most.max(1));
    (every, if every > 1 { reason } else { Reason::None })
}

fn behind_from_of(said: Option<&str>) -> f32 {
    said.and_then(|v| v.trim().parse().ok()).filter(|m: &f32| (3.0..=100.0).contains(m)).unwrap_or(BEHIND_FROM)
}

/// Cosine of ~20 degrees: a single-frame camera turn past this clears cached `all_behind` flags immediately.
const TURN_COS: f32 = 0.94;
/// Squared camera jump (3 m)^2: a camera cut or teleport clears cached `all_behind` flags immediately.
const CUT_DIST_SQ: f32 = 9.0;

struct CullState {
    of: HashMap<u64, CullMoving>,
    round: u32,
    next: u32,
    tally: Tally,
    sure: bool,
    last: Tally,
    looked: Option<u64>,
    longest: [u32; 2],
    tan_half_fov: f32,
    ended: Option<Instant>,
    last_back: Option<[f32; 3]>,
    last_place: Option<[f32; 3]>,
}

impl CullState {
    fn round_is_over(&mut self) {
        (self.sure, self.last) = (self.tally.is_the_cameras(), self.tally);
        self.tally = Tally::NONE;
        self.round = self.round.wrapping_add(1);
        self.next = 0;
    }
}

/// Distance-, behind-camera-, and angular-size-aware BLAS refit throttler (`engine::parts::RAY_REFIT_CULL`).
pub(super) struct RefitCull {
    from: f32,
    behind_from: f32,
    state: Mutex<CullState>,
    mean: AtomicU32,
    asked: AtomicU64,
    rested_far: AtomicU64,
    rested_behind: AtomicU64,
    rested_tiny: AtomicU64,
}

impl RefitCull {
    pub(super) fn new() -> RefitCull {
        let from = from_of(std::env::var("XIAOHU_NATIVE_PC_RAY_REFIT_CULL_FROM").ok().as_deref());
        let behind_from = behind_from_of(std::env::var("XIAOHU_NATIVE_PC_RAY_REFIT_CULL_BEHIND").ok().as_deref());
        RefitCull::beginning_at(from, behind_from)
    }

    fn beginning_at(from: f32, behind_from: f32) -> RefitCull {
        let state = CullState {
            of: HashMap::new(),
            round: 0,
            next: 0,
            tally: Tally::NONE,
            sure: false,
            last: Tally::NONE,
            looked: None,
            longest: [0; 2],
            tan_half_fov: DEFAULT_TAN_HALF_FOV,
            ended: None,
            last_back: None,
            last_place: None,
        };
        RefitCull {
            from,
            behind_from,
            state: Mutex::new(state),
            mean: AtomicU32::new(0),
            asked: AtomicU64::new(0),
            rested_far: AtomicU64::new(0),
            rested_behind: AtomicU64::new(0),
            rested_tiny: AtomicU64::new(0),
        }
    }

    fn state(&self) -> MutexGuard<'_, CullState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Slice of `count` TLAS instances to inspect in frame `now` (up to [`CULL_PIECE`] per frame, one list a frame).
    pub(super) fn window(&self, now: u64, count: u32) -> Option<(u32, usize)> {
        let s = &mut *self.state();
        s.longest[0] = s.longest[0].max(count);
        if count < LEAST || count < s.longest[1] - s.longest[1] / 4 || s.looked == Some(now) {
            return None;
        }
        s.looked = Some(now);
        if s.next >= count {
            s.round_is_over();
        }
        Some((s.next, CULL_PIECE.min((count - s.next) as usize)))
    }

    /// Wakes all behind-camera BLAS entries immediately when the camera turns sharply or cuts to a new place.
    fn check_camera_cut(s: &mut CullState, back: Option<[f32; 3]>, place: Option<[f32; 3]>) {
        let turned = match (s.last_back, back) {
            (Some(a), Some(b)) => dot3(a, b) < TURN_COS,
            _ => false,
        };
        let jumped = match (s.last_place, place) {
            (Some(a), Some(b)) => {
                let d = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
                dot3(d, d) > CUT_DIST_SQ
            }
            _ => false,
        };
        let lost_or_found = s.last_back.is_some() != back.is_some();
        if turned || jumped || lost_or_found {
            for m in s.of.values_mut() {
                m.seen[0].all_behind = false;
                m.seen[1].all_behind = false;
            }
        }
        s.last_back = back;
        s.last_place = place;
    }

    /// Notes the live camera stance once per frame so turns and cuts wake behind-camera BLASes even on frames without a TLAS scan.
    pub(super) fn note_camera(&self, camera: Option<([f32; 3], [f32; 3], f32)>) {
        let back = camera.map(|(b, _, _)| b);
        let place = camera.map(|(_, p, _)| p);
        let tan_half_fov = camera.map(|(_, _, fov_deg)| (0.5 * fov_deg).to_radians().tan()).filter(|t| t.is_finite() && *t > 0.05);
        let s = &mut *self.state();
        Self::check_camera_cut(s, back, place);
        if let Some(t) = tan_half_fov {
            s.tan_half_fov = t;
        }
    }

    /// Inspects a window of D3D12 instance descriptors using the live camera stance if available.
    pub(super) fn sees(&self, count: u32, instances: &[[u32; 16]], camera: Option<([f32; 3], [f32; 3], f32)>) {
        self.sees_with_camera(count, instances, camera);
    }

    fn sees_with_camera(&self, count: u32, instances: &[[u32; 16]], camera: Option<([f32; 3], [f32; 3], f32)>) {
        let back = camera.map(|(b, _, _)| b);
        let place = camera.map(|(_, p, _)| p);
        let tan_half_fov = camera.map(|(_, _, fov_deg)| (0.5 * fov_deg).to_radians().tan()).filter(|t| t.is_finite() && *t > 0.05);
        let s = &mut *self.state();
        Self::check_camera_cut(s, back, place);
        if let Some(t) = tan_half_fov {
            s.tan_half_fov = t;
        }
        for d in instances {
            let Some((at, apart, behind, scale)) = instance_metrics(d, back) else {
                continue;
            };
            s.tally.takes(apart);
            let round = s.round;
            if let Some(m) = s.of.get_mut(&at) {
                m.observe(apart, behind, scale, round);
            }
        }
        s.next += instances.len() as u32;
        if s.next >= count {
            s.round_is_over();
        }
    }

    /// Whether the BLAS `PERFORM_UPDATE` refit at `at` in frame `now` should be skipped.
    pub(super) fn rests(&self, at: u64, now: u64) -> bool {
        let s = &mut *self.state();
        let known = s.sure && s.looked.is_some_and(|l| now.saturating_sub(l) <= LATELY);
        let (round, tan_half_fov) = (s.round, s.tan_half_fov);
        let m = s.of.entry(at).or_insert(CullMoving::NEW);
        let (every, reason) = match m.latest(round) {
            Some(seen) if known => cull_every(seen, self.from, self.behind_from, tan_half_fov, f32::from_bits(self.mean.load(Relaxed))),
            _ => (1, Reason::None),
        };
        let rests = m.rests(lane(at), now, every);
        self.asked.fetch_add(1, Relaxed);
        if rests {
            match reason {
                Reason::Far => {
                    self.rested_far.fetch_add(1, Relaxed);
                }
                Reason::Behind => {
                    self.rested_behind.fetch_add(1, Relaxed);
                }
                Reason::Tiny => {
                    self.rested_tiny.fetch_add(1, Relaxed);
                }
                Reason::None => {}
            }
        }
        rests
    }

    /// A BLAS is built anew at `at`: forget its previous distance/visibility history.
    pub(super) fn anew(&self, at: u64) {
        self.state().of.remove(&at);
    }

    /// Advances frame timing and prunes stale entries.
    pub(super) fn frame(&self, now: u64) {
        self.frame_at(now, Instant::now());
    }

    fn frame_at(&self, now: u64, at: Instant) {
        let s = &mut *self.state();
        s.longest = [0, s.longest[0]];
        if let Some(before) = s.ended.replace(at) {
            let (took, mean) = (at.saturating_duration_since(before).as_secs_f32().min(0.1), f32::from_bits(self.mean.load(Relaxed)));
            let mean = if mean > 0.0 { mean + (took - mean) * 0.1 } else { took };
            self.mean.store(mean.to_bits(), Relaxed);
        }
        if now % 512 == 0 {
            s.of.retain(|_, m| m.asked.saturating_add(FORGOTTEN) > now);
        }
    }

    /// Periodic log line for `render/hooks.rs::others_lines`; `None` while unused.
    pub(super) fn line(&self) -> Option<String> {
        let asked = self.asked.load(Relaxed);
        if asked == 0 {
            return None;
        }
        let (far, behind, tiny) = (self.rested_far.load(Relaxed), self.rested_behind.load(Relaxed), self.rested_tiny.load(Relaxed));
        let rested = far + behind + tiny;
        let s = self.state();
        Some(format!(
            "PC renderer: ray refit cull: {rested} of {asked} refits skipped ({far} far, {behind} behind, {tiny} tiny; from {:.1} m, behind {:.1} m; {} moving; last round {} instances, {} within {NEAR} m, nearest {:.1} m{})",
            self.from,
            self.behind_from,
            s.of.len(),
            s.last.all,
            s.last.near,
            s.last.nearest,
            if s.sure { "" } else { ": not counted from the camera, so nobody waits" }
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const A60TH: f32 = 1.0 / 60.0;

    fn instance(at: u64, x: f32) -> [u32; 16] {
        let mut d = [0; 16];
        (d[3], d[14], d[15]) = (x.to_bits(), at as u32, (at >> 32) as u32);
        d
    }

    /// Has a list of `all` seen whole, from frame `now` on; the first frame behind it.
    fn whole(b: &Beat, all: &[[u32; 16]], mut now: u64) -> u64 {
        let round = b.state().round;
        while b.state().round == round {
            let (first, many) = b.window(now, all.len() as u32).expect("a look");
            assert_eq!(b.window(now, all.len() as u32), None, "one a frame");
            b.sees(all.len() as u32, &all[first as usize..first as usize + many]);
            now += 1;
        }
        now
    }

    /// Frames of a 60th of a second; then the structures `of` are asked for once, so that they are known.
    fn ready(of: &[u64]) -> Beat {
        let (b, t) = (Beat::beginning_at(FROM), Instant::now());
        (0..3u8).for_each(|i| b.frame_at(1 + u64::from(i), t + Duration::from_secs_f32(A60TH * f32::from(i))));
        of.iter().for_each(|&at| assert!(!b.rests(at, 0)));
        b
    }

    #[test]
    fn the_turns_go_by_the_distance_and_by_the_frames_length() {
        assert_eq!([0.0, 14.9, 15.0, 29.9, 30.0, 500.0].map(|a| every(a, 15.0, A60TH)), [1, 1, 2, 2, 3, 3]);
        // At 47 frames a second no third frame, under 40 none at all; and none while nobody knows how long a frame takes.
        assert_eq!([1.0 / 47.0, 1.0 / 40.0, 1.0 / 30.0, 0.0].map(|mean| every(99.0, 15.0, mean)), [2, 2, 1, 1]);
        assert_eq!(every(f32::NAN, 15.0, A60TH), 1);
    }

    #[test]
    fn who_moves_in_every_frame_never_waits_longer_than_its_turn() {
        for every in 1..=3u32 {
            for lane in 0..6 {
                let mut m = Moving::NEW;
                let done: Vec<u64> = (0..60).filter(|&now| !m.rests(lane, now, every)).collect();
                assert!(done.windows(2).all(|w| w[1] - w[0] <= u64::from(every)), "{every} {lane}: {done:?}");
                assert!((60 / every as usize..=60 / every as usize + 2).contains(&done.len()), "{every} {lane}: {done:?}");
            }
        }
    }

    #[test]
    fn who_is_not_asked_for_in_each_frame_is_never_left_out() {
        let mut m = Moving::NEW;
        assert!((0..100).step_by(5).all(|now| !m.rests(1, now, 3)));
        // Nor the second time in one frame.
        assert!(m.rests(1, 96, 3) && !m.rests(1, 96, 3));
    }

    #[test]
    fn near_ones_and_unknown_ones_are_done_in_every_frame() {
        let (near, far, unknown) = (0x1000, 0x2000, 0x3000);
        let b = ready(&[near, far, unknown]);
        let mut all: Vec<_> = (0..250u16).map(|i| instance(0x10_0000 + u64::from(i) * 256, f32::from(i))).collect();
        all[200] = instance(near, 6.0);
        all[201] = instance(far, 40.0);
        let from = whole(&b, &all, 1);
        assert_eq!(from, 4, "250 in three frames");
        let left_out = |at| (from..from + 30).filter(|&now| b.rests(at, now)).count();
        assert_eq!([left_out(near), left_out(unknown)], [0, 0]);
        assert!((19..=20).contains(&left_out(far)));
        // It is another thing's now.
        b.anew(far);
        assert_eq!((from + 30..from + 60).filter(|&now| b.rests(far, now)).count(), 0);
    }

    #[test]
    fn places_that_are_not_the_cameras_keep_nobody_waiting() {
        let far = 0x2000;
        // Nothing at the middle; and something there, but nearly all of it far away.
        for (first, rest) in [(300.0, 100.0), (1.0, 3000.0)] {
            let b = ready(&[far]);
            let mut all = vec![instance(0x10_0000, rest); 200];
            (all[0], all[1]) = (instance(0x20_0000, first), instance(far, 50.0));
            let from = whole(&b, &all, 1);
            assert!((from..from + 30).all(|now| !b.rests(far, now)));
            assert!(b.line().contains("nobody waits"));
        }
    }

    #[test]
    fn of_two_instances_the_nearer_counts_and_an_old_look_does_not() {
        let mut m = Moving::NEW;
        assert_eq!(m.distance(0), None);
        m.seen(5.0, 4);
        m.seen(50.0, 4);
        assert_eq!(m.distance(4), Some(5.0));
        // The next round has shown only the far one so far; the one behind it no other.
        m.seen(50.0, 5);
        assert_eq!(m.distance(5), Some(5.0));
        m.seen(50.0, 6);
        assert_eq!([6, 8, 9].map(|round| m.distance(round)), [Some(50.0), Some(50.0), None]);
    }

    #[test]
    fn the_longest_list_is_looked_at() {
        let b = Beat::beginning_at(FROM);
        assert_eq!(b.window(1, LEAST - 1), None);
        assert!(b.window(1, 40).is_some(), "nobody knows a longer one yet");
        assert_eq!(b.window(1, 1000), None, "one a frame");
        b.frame_at(2, Instant::now());
        assert_eq!(b.window(2, 40), None);
        assert!(b.window(2, 900).is_some());
    }

    #[test]
    fn the_metres_are_a_players_within_reason() {
        assert_eq!([None, Some("25"), Some(" 7.5 "), Some("1"), Some("x"), Some("nan")].map(from_of), [FROM, 25.0, 7.5, FROM, FROM, FROM]);
    }

    fn instance_at(at: u64, pos: [f32; 3], scale: f32) -> [u32; 16] {
        let mut d = [0; 16];
        (d[0], d[5], d[10]) = (scale.to_bits(), scale.to_bits(), scale.to_bits());
        (d[3], d[7], d[11]) = (pos[0].to_bits(), pos[1].to_bits(), pos[2].to_bits());
        (d[14], d[15]) = (at as u32, (at >> 32) as u32);
        d
    }

    fn whole_cull(c: &RefitCull, all: &[[u32; 16]], camera: Option<([f32; 3], [f32; 3], f32)>, mut now: u64) -> u64 {
        let round = c.state().round;
        while c.state().round == round {
            let (first, many) = c.window(now, all.len() as u32).expect("a look");
            assert_eq!(c.window(now, all.len() as u32), None, "one a frame");
            c.sees(all.len() as u32, &all[first as usize..first as usize + many], camera);
            now += 1;
        }
        now
    }

    fn ready_cull(of: &[u64]) -> RefitCull {
        let (c, t) = (RefitCull::beginning_at(FROM, BEHIND_FROM), Instant::now());
        (0..3u8).for_each(|i| c.frame_at(1 + u64::from(i), t + Duration::from_secs_f32(A60TH * f32::from(i))));
        of.iter().for_each(|&at| assert!(!c.rests(at, 0)));
        c
    }

    #[test]
    fn cull_every_handles_front_behind_tiny_and_fps_cap() {
        let front = |apart, scale| Seen { apart, all_behind: false, max_scale: scale };
        let behind = |apart| Seen { apart, all_behind: true, max_scale: 1.0 };
        assert_eq!(cull_every(front(10.0, 1.0), 15.0, 6.0, DEFAULT_TAN_HALF_FOV, A60TH), (1, Reason::None));
        assert_eq!(cull_every(front(20.0, 1.0), 15.0, 6.0, DEFAULT_TAN_HALF_FOV, A60TH), (2, Reason::Far));
        assert_eq!(cull_every(front(35.0, 1.0), 15.0, 6.0, DEFAULT_TAN_HALF_FOV, A60TH), (3, Reason::Far));
        assert_eq!(cull_every(front(60.0, 1.0), 15.0, 6.0, DEFAULT_TAN_HALF_FOV, A60TH), (4, Reason::Far));
        assert_eq!(cull_every(front(20.0, 0.1), 15.0, 6.0, DEFAULT_TAN_HALF_FOV, A60TH), (3, Reason::Tiny));
        assert_eq!(cull_every(front(30.0, 0.05), 15.0, 6.0, DEFAULT_TAN_HALF_FOV, A60TH), (4, Reason::Tiny));
        assert_eq!(cull_every(behind(5.0), 15.0, 6.0, DEFAULT_TAN_HALF_FOV, A60TH), (1, Reason::None));
        assert_eq!(cull_every(behind(8.0), 15.0, 6.0, DEFAULT_TAN_HALF_FOV, A60TH), (3, Reason::Behind));
        assert_eq!(cull_every(behind(15.0), 15.0, 6.0, DEFAULT_TAN_HALF_FOV, A60TH), (4, Reason::Behind));
        // Unknown frame time disables all throttling; 30-45 fps stays active on far/behind tiers.
        assert_eq!(cull_every(behind(50.0), 15.0, 6.0, DEFAULT_TAN_HALF_FOV, 0.0), (1, Reason::None));
        assert_eq!(cull_every(front(20.0, 1.0), 15.0, 6.0, DEFAULT_TAN_HALF_FOV, 1.0 / 30.0), (1, Reason::None));
        assert_eq!(cull_every(front(60.0, 1.0), 15.0, 6.0, DEFAULT_TAN_HALF_FOV, 1.0 / 35.0), (2, Reason::Far));
        assert_eq!(cull_every(behind(50.0), 15.0, 6.0, DEFAULT_TAN_HALF_FOV, 1.0 / 30.0), (3, Reason::Behind));
    }

    #[test]
    fn cull_behind_margin_keeps_near_camera_plane_full_rate() {
        let back = [0.0, 0.0, 1.0];
        let straddling = instance_at(0x1000, [8.0, 0.0, 2.0], 1.0);
        let clearly_behind = instance_at(0x2000, [0.0, 0.0, 8.0], 1.0);
        let in_front = instance_at(0x3000, [0.0, 0.0, -8.0], 1.0);
        assert_eq!(instance_metrics(&straddling, Some(back)).map(|m| m.2), Some(false));
        assert_eq!(instance_metrics(&clearly_behind, Some(back)).map(|m| m.2), Some(true));
        assert_eq!(instance_metrics(&in_front, Some(back)).map(|m| m.2), Some(false));
    }

    #[test]
    fn cull_multi_instance_front_overrides_behind_and_large_overrides_tiny() {
        let mut m = CullMoving::NEW;
        m.observe(10.0, true, 0.1, 4);
        m.observe(20.0, false, 1.0, 4);
        assert_eq!(m.latest(4), Some(Seen { apart: 10.0, all_behind: false, max_scale: 1.0 }));
        // Turning to face an object that was behind in the prior round immediately drops `all_behind`.
        let mut turned = CullMoving::NEW;
        turned.observe(10.0, true, 1.0, 4);
        assert_eq!(turned.latest(4).map(|s| s.all_behind), Some(true));
        turned.observe(10.0, false, 1.0, 5);
        assert_eq!(turned.latest(5).map(|s| s.all_behind), Some(false));
    }

    #[test]
    fn cull_invalid_or_zero_scale_never_triggers_tiny_cull() {
        let zero = instance(0x1000, 25.0);
        assert_eq!(instance_scale(&zero), 1.0);
        let mut nan_row = instance_at(0x2000, [25.0, 0.0, 0.0], 0.05);
        nan_row[0] = f32::NAN.to_bits();
        assert_eq!(instance_scale(&nan_row), 1.0);
    }

    #[test]
    fn cull_end_to_end_front_behind_tiny_and_camera_fallback() {
        let (near_front, near_behind, far_front, tiny_front) = (0x1000, 0x2000, 0x3000, 0x4000);
        let c = ready_cull(&[near_front, near_behind, far_front, tiny_front]);
        let cam = Some(([0.0, 0.0, 1.0], [10.0, 20.0, 1.0], 60.0));
        let mut all: Vec<_> = (0..500u16).map(|i| instance_at(0x10_0000 + u64::from(i) * 256, [f32::from(i), 0.0, -5.0], 1.0)).collect();
        all[10] = instance_at(near_front, [0.0, 0.0, -8.0], 1.0);
        all[11] = instance_at(near_behind, [0.0, 0.0, 10.0], 1.0);
        all[12] = instance_at(far_front, [0.0, 0.0, -60.0], 1.0);
        all[13] = instance_at(tiny_front, [0.0, 0.0, -20.0], 0.1);
        let from = whole_cull(&c, &all, cam, 1);
        assert_eq!(from, 3, "500 instances in two 256-instance frames");
        let skipped = |at| (from..from + 24).filter(|&now| c.rests(at, now)).count();
        assert_eq!(skipped(near_front), 0);
        assert!((15..=17).contains(&skipped(near_behind)));
        assert!((17..=19).contains(&skipped(far_front)));
        assert!((15..=17).contains(&skipped(tiny_front)));
        assert!(c.rested_far.load(Relaxed) > 0 && c.rested_behind.load(Relaxed) > 0 && c.rested_tiny.load(Relaxed) > 0);
        let line = c.line().expect("log line");
        assert!(line.contains("behind") && line.contains("far") && line.contains("tiny"), "{line}");
        // Rebuild clears history.
        c.anew(near_behind);
        assert_eq!((from + 24..from + 36).filter(|&now| c.rests(near_behind, now)).count(), 0);

        // Without camera stance, behind-camera object at 10 m stays at full rate.
        let c_nocam = ready_cull(&[near_behind]);
        let from2 = whole_cull(&c_nocam, &all, None, 1);
        assert_eq!((from2..from2 + 24).filter(|&now| c_nocam.rests(near_behind, now)).count(), 0);
    }

    #[test]
    fn cull_wakes_behind_camera_blases_immediately_on_turn_or_cut() {
        let near_behind = 0x2000;
        let c = ready_cull(&[near_behind]);
        let cam = Some(([0.0, 0.0, 1.0], [10.0, 20.0, 1.0], 60.0));
        let mut all: Vec<_> = (0..500u16).map(|i| instance_at(0x10_0000 + u64::from(i) * 256, [f32::from(i), 0.0, -5.0], 1.0)).collect();
        all[11] = instance_at(near_behind, [0.0, 0.0, 10.0], 1.0);
        let from = whole_cull(&c, &all, cam, 1);
        assert!((from..from + 12).filter(|&now| c.rests(near_behind, now)).count() > 0, "behind camera rests while steady");
        // 180-degree flick immediately wakes behind-camera BLASes without waiting for a 5-frame TLAS rescan.
        c.note_camera(Some(([0.0, 0.0, -1.0], [10.0, 20.0, 1.0], 60.0)));
        assert_eq!((from + 12..from + 20).filter(|&now| c.rests(near_behind, now)).count(), 0);

        // Same for a >3 m camera cut/teleport.
        let c2 = ready_cull(&[near_behind]);
        let from2 = whole_cull(&c2, &all, cam, 1);
        assert!((from2..from2 + 12).filter(|&now| c2.rests(near_behind, now)).count() > 0);
        c2.note_camera(Some(([0.0, 0.0, 1.0], [50.0, 20.0, 1.0], 60.0)));
        assert_eq!((from2 + 12..from2 + 20).filter(|&now| c2.rests(near_behind, now)).count(), 0);
    }

    #[test]
    fn cull_thresholds_parse_within_bounds() {
        assert_eq!([None, Some("10"), Some(" 4.5 "), Some("1"), Some("x"), Some("nan")].map(behind_from_of), [BEHIND_FROM, 10.0, 4.5, BEHIND_FROM, BEHIND_FROM, BEHIND_FROM]);
    }
}
