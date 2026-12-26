//! `XIAOHU_TICK_TRACE=<file path>` (off by default): one CSV line per game tick,
//! with what is known when the tick begins and nothing of what comes after it.
//! A forecast of the card's time (`crate::reflex::hold`) is made from exactly
//! that, so this is what one can be taught by and tested with.
//!
//! Licensed under GPL-3.0-or-later.
//!
//! `tick_qpc` is the same number as in the present trace
//! (`crate::present_trace`), which has what came of the tick: the two files
//! are joined by it. The sums run from the start of the program and never go back,
//! so a line that is missing loses nothing: the difference between two ticks is what
//! was done in between, mostly of the frame before.
//!
//! - `draws`, `dispatches`: of the lists closed by then.
//! - `structures`: instances in the ray tracing tables built; `builds`: structures
//!   built, refitted and taken from a stored form.
//! - `loaded`: bytes sent to the card by the processor's copies and the copy queue;
//!   `textures`: streamed textures that landed.
//!
//! As they are at the tick: `picked`, the objects the title has picked for drawing, and
//! `batches` of them (its list of the frame it works on; 0: not known); the size
//! rendered; the card's memory in use, in thousandths of what Windows gives; `lists`,
//! the command lists sent so far (a sum too).
//!
//! What may tell of a heavy frame before it is there (behind the columns above):
//!
//! - Sums: `refits` (of `builds`: structures that only move, as people and cars do);
//!   `asked` and `read`, bytes the title has asked its storage for and has got (the
//!   difference waits), `reads`, and `full_us`, the time all readers were busy; `refused`
//!   memory of the streamed pool; pipelines `made`, `waited` for and for how long; heaps
//!   made in a frame and waited for; waits for the card; `evicted` pieces.
//! - As they are: pipelines `queued`; `held` for streaming by the title; `tick_us`, how long
//!   the last tick ran; `frame_us`, how long ago the render thread began the frame it
//!   records, and `frame_draws`, `frame_dispatches`, `frame_lists`, the sums as it did: from
//!   one of its frames to the next they are one frame's own, and `draws` less `frame_draws`
//!   is what is recorded of the one under way.
//! - The place (metres) and the way over the ground (metres a second), the pad as the title
//!   read it last (a turn is asked for before the camera follows), people and vehicles in
//!   the title's pools, the minute of the day, the two weathers mixed, the part of the
//!   object detail in use (thousandths).
//! - `around0..7`: instances in the ray tracing table by where they lie from the player: 0
//!   where x grows, 2 where y grows, an eighth of a circle each; `close0..7` within 40
//!   metres. They are there whether the camera sees them or not, so they may say what a turn
//!   will bring into view. Counted in one frame of eight, `around_at` (0: never, or the
//!   table's list lies in memory of the card).
//!
//! Off, a tick costs one relaxed load. On, the update thread pushes a line into
//! a ring that never blocks; a thread of its own writes them, four times a
//! second, so the last quarter of a second of a run may be missing.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use crate::present_trace::BoundedRing;

pub const CSV_HEADER: &str = "qpc_hz,tick_qpc,slept_us,held_us,known,playing,cinematic,vehicle,drives,aircraft,\
zoomed,jumped,speed,turn,look_off,forward_x,forward_y,forward_z,fov,guard,recording,\
draws,dispatches,structures,builds,loaded,textures,lists,picked,batches,render_width,render_height,memory,\
refits,asked,read,reads,full_us,refused,made,waited,waited_us,heaps,heaps_us,card_waits,card_wait_us,evicted,\
queued,held,tick_us,frame_us,frame_draws,frame_dispatches,frame_lists,\
place_x,place_y,place_z,way_x,way_y,look_x,look_y,move_x,move_y,gas,brake,\
people,vehicles,minute,weather_from,weather_to,detail,\
around_at,around0,around1,around2,around3,around4,around5,around6,around7,\
close0,close1,close2,close3,close4,close5,close6,close7\n";

/// What one tick is told of.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Tick {
    pub qpc: i64,
    /// The driver's sleep before it, and our own hold behind that.
    pub slept_us: u64,
    pub held_us: u64,
    pub moment: Option<crate::moment::Moment>,
    /// Where the title's camera looked as its last frame was recorded, and its field of view.
    pub view: Option<([f32; 3], f32)>,
    /// `crate::guard::sign`, 0: play. `None`: nobody feeds it.
    pub guard: Option<u32>,
    /// The render thread's number of the frame it records (`crate::turns`).
    pub recording: u64,
    pub draws: u64,
    pub dispatches: u64,
    pub sums: [u64; SUMS],
    pub textures: u64,
    pub picked: u64,
    pub batches: u64,
    pub size: (u32, u32),
    /// Thousandths.
    pub memory: u64,
    pub signs: Signs,
}

/// Sums and figures of loading and waiting: the columns from `read` to `queued`.
const COUNTS: usize = 13;

/// What may tell of a heavy frame before it is there.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Signs {
    pub counts: [u64; COUNTS],
    pub held: bool,
    /// How long the last tick ran.
    pub tick_us: u64,
    /// How long ago the frame being recorded began, and the sums then.
    pub frame_us: u64,
    pub began: [u64; 3],
    pub place: [f32; 3],
    pub way: [f32; 2],
    /// Right stick, left stick, right and left trigger.
    pub pad: [f32; 6],
    pub world: World,
    /// Thousandths.
    pub detail: u32,
    pub around: Around,
}

/// What the title's image says of the world (`xiaohu_hle::moment_feed`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct World {
    pub people: u32,
    pub vehicles: u32,
    /// Of the day.
    pub minute: i32,
    pub weathers: [u32; 2],
}

/// Instances of the ray tracing table by where they lie from the player.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Around {
    /// The frame they were counted in; 0: never.
    pub at: u64,
    pub all: [u32; 8],
    pub close: [u32; 8],
}

impl Around {
    fn total(&self) -> u32 {
        self.all.iter().sum()
    }
}

fn locked<T>(of: &'static Mutex<T>) -> MutexGuard<'static, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

// What other threads leave for the next tick. Each lock is held for the copy of some words,
// and taken with the trace on alone.
static WORLD: Mutex<World> = Mutex::new(World {
    people: 0,
    vehicles: 0,
    minute: 0,
    weathers: [0; 2],
});
static PAD: Mutex<[f32; 6]> = Mutex::new([0.0; 6]);
/// The player's place, and the way over the ground.
static PLACE: Mutex<([f32; 3], [f32; 2])> = Mutex::new(([0.0; 3], [0.0; 2]));
/// When the frame being recorded began (QPC), and the sums then.
static BEGAN: Mutex<(i64, [u64; 3])> = Mutex::new((0, [0; 3]));
static AROUND: Mutex<Around> = Mutex::new(Around {
    at: 0,
    all: [0; 8],
    close: [0; 8],
});
/// When the tick under way began (QPC), and how long the last one ran.
static TICK_AT: AtomicU64 = AtomicU64::new(0);
static TICK_US: AtomicU64 = AtomicU64::new(0);

/// Whether the title's state is to be read for it.
#[inline]
pub fn wanted() -> bool {
    on()
}

pub fn note_world(world: World) {
    *locked(&WORLD) = world;
}

/// The pad as the title read it: right stick, left stick, right and left trigger.
pub fn note_pad(axes: [f32; 6]) {
    if on() {
        *locked(&PAD) = axes;
    }
}

pub(crate) fn note_place(place: Option<[f64; 3]>, way: [f32; 3]) {
    if let (true, Some(place)) = (on(), place) {
        *locked(&PLACE) = (place.map(|v| v as f32), [way[0], way[1]]);
    }
}

/// The title asked its storage for `bytes`, as they will lie in its memory.
pub fn asked_storage(bytes: u64) {
    add(Sum::Asked, bytes);
}

/// The render thread began a frame.
pub(crate) fn frame_began() {
    if on() {
        let sums = [
            crate::draw::drawn(),
            crate::draw::dispatched(),
            TOTALS[Sum::Lists as usize].load(Relaxed),
        ];
        *locked(&BEGAN) = (crate::present_trace::qpc_now(), sums);
    }
}

/// 0 where nothing has begun yet.
fn micros(from: i64, to: i64) -> u64 {
    if from == 0 {
        return 0;
    }
    let hz = crate::present_trace::qpc_frequency().max(1) as u64;
    (to.saturating_sub(from).max(0) as u64).saturating_mul(1_000_000) / hz
}

/// The tick has returned.
pub(crate) fn tick_ended() {
    if on() {
        let from = TICK_AT.load(Relaxed) as i64;
        TICK_US.store(micros(from, crate::present_trace::qpc_now()), Relaxed);
    }
}

/// Metres: what lies nearer is `close`.
const CLOSE: f32 = 40.0;
/// Metres: whose instances lie further than this from a point was not made around it.
const NEAR_CENTRE: f32 = 300.0;
/// One frame of so many is counted.
const AROUND_EVERY: u64 = 8;

/// Whether the instances of a table recorded now are to be counted.
pub(crate) fn counts_around() -> bool {
    on() && crate::turns::recording().is_multiple_of(AROUND_EVERY)
}

/// The instance descriptions of a table (`D3D12_RAYTRACING_INSTANCE_DESC`) of the frame
/// being recorded. Of the frame's tables the fullest counts.
pub(crate) fn note_around(descs: &[[u32; 16]]) {
    let (place, _) = *locked(&PLACE);
    let found = Around {
        at: crate::turns::recording(),
        ..around(descs, place)
    };
    let mut last = locked(&AROUND);
    if last.at != found.at || last.total() < found.total() {
        *last = found;
    }
}

/// By the eighths of a circle around the player at `place`. The table may be in the world's
/// metres or around a point near the camera: whichever of the two has more of it near.
fn around(descs: &[[u32; 16]], place: [f32; 3]) -> Around {
    // (Without a structure or a mask an instance is off.)
    let stand = descs
        .iter()
        .filter(|d| (d[14] | d[15]) != 0 && (d[12] >> 24) != 0)
        .map(|d| (f32::from_bits(d[3]), f32::from_bits(d[7])));
    let near = |x: f32, y: f32| {
        let far = |p: &(f32, f32)| (p.0 - x).hypot(p.1 - y);
        stand.clone().filter(|p| far(p) < NEAR_CENTRE).count()
    };
    let centre = if near(place[0], place[1]) > near(0.0, 0.0) {
        (place[0], place[1])
    } else {
        (0.0, 0.0)
    };
    let mut found = Around::default();
    for p in stand {
        let (dx, dy) = (p.0 - centre.0, p.1 - centre.1);
        let far = dx.hypot(dy);
        if !far.is_finite() {
            continue;
        }
        let eighth = (dy.atan2(dx) / std::f32::consts::FRAC_PI_4).round() as i32;
        let eighth = eighth.rem_euclid(8) as usize;
        found.all[eighth] += 1;
        found.close[eighth] += u32::from(far < CLOSE);
    }
    found
}

fn signs(qpc: i64) -> Signs {
    let seen = crate::hitch_light::Snap::now();
    let [reads, read, full_us] = crate::loadwatch::storage_so_far();
    let (began, sums) = *locked(&BEGAN);
    let (place, way) = *locked(&PLACE);
    Signs {
        counts: [
            read,
            reads,
            full_us,
            crate::pager::refused_so_far(),
            crate::pipeline::finished_so_far(),
            seen.pipelines_waited,
            seen.pipelines_blocked_us,
            seen.heaps_made,
            seen.heaps_us,
            seen.card_waits,
            seen.card_wait_us,
            seen.evict_kept + seen.evict_pool + seen.evict_warm + seen.evict_upload,
            crate::pipeline::waiting_now(),
        ],
        held: crate::pager::held_for_streaming(),
        tick_us: TICK_US.load(Relaxed),
        frame_us: micros(began, qpc),
        began: sums,
        place,
        way,
        pad: *locked(&PAD),
        world: *locked(&WORLD),
        detail: (crate::load_governor::detail() * 1000.0).round() as u32,
        around: *locked(&AROUND),
    }
}

/// A sum that nobody else keeps without taking it back.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum Sum {
    Structures,
    Builds,
    Loaded,
    Lists,
    Refits,
    Asked,
}
const SUMS: usize = 6;
static TOTALS: [AtomicU64; SUMS] = [const { AtomicU64::new(0) }; SUMS];

/// `n` more of `what`; nothing with the trace off.
#[inline]
pub(crate) fn add(what: Sum, n: u64) {
    if on() {
        TOTALS[what as usize].fetch_add(n, Relaxed);
    }
}

/// The size the title renders at: the width above 32 bits of height.
static SIZE: AtomicU64 = AtomicU64::new(0);

pub(crate) fn note_size(width: i32, height: i32) {
    if width > 0 && height > 0 {
        SIZE.store(
            (u64::from(width as u32) << 32) | u64::from(height as u32),
            Relaxed,
        );
    }
}

/// The same as one number; 0: not known yet.
pub(crate) fn size() -> u64 {
    SIZE.load(Relaxed)
}

/// The title's list of the objects it has picked: the first entry, where the pointer
/// behind the last one lies, the size of an entry, and where the count of batches lies.
static PICKED: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];

/// # Safety
/// `end_at` (8 bytes) and `batches_at` (4) lie in the title's image, which stays mapped.
pub unsafe fn picks_at(first: usize, end_at: usize, entry: usize, batches_at: usize) {
    for (at, value) in PICKED[1..].iter().zip([end_at, entry, batches_at]) {
        at.store(value, Relaxed);
    }
    PICKED[0].store(first, std::sync::atomic::Ordering::Release);
}

fn picked() -> (u64, u64) {
    let first = PICKED[0].load(std::sync::atomic::Ordering::Acquire);
    if first == 0 {
        return (0, 0);
    }
    let [end_at, entry, batches_at] = [1, 2, 3].map(|i| PICKED[i].load(Relaxed));
    // SAFETY: by the contract of [`picks_at`]; the title writes them while we read.
    let (end, batches) = unsafe {
        (
            (end_at as *const usize).read_volatile(),
            (batches_at as *const u32).read_volatile(),
        )
    };
    (
        (end.saturating_sub(first) / entry.max(1)) as u64,
        u64::from(batches),
    )
}

fn write_line(out: &mut impl Write, hz: i64, tick: &Tick) -> std::io::Result<()> {
    let m = tick.moment.unwrap_or_default();
    let ([x, y, z], fov) = tick.view.unwrap_or_default();
    write!(
        out,
        "{hz},{},{},{},{}",
        tick.qpc,
        tick.slept_us,
        tick.held_us,
        u8::from(tick.moment.is_some())
    )?;
    for on in [
        m.playing,
        m.cinematic,
        m.vehicle,
        m.drives,
        m.aircraft,
        m.zoomed,
        m.jumped,
    ] {
        write!(out, ",{}", u8::from(on))?;
    }
    write!(
        out,
        ",{:.2},{:.1},{:.0}",
        m.speed,
        m.turn,
        m.look_off.unwrap_or(-1.0)
    )?;
    write!(out, ",{x:.5},{y:.5},{z:.5},{fov:.2}")?;
    let guard = tick.guard.map_or(-1, i64::from);
    write!(
        out,
        ",{guard},{},{},{}",
        tick.recording, tick.draws, tick.dispatches
    )?;
    let [structures, builds, loaded, lists, refits, asked] = tick.sums;
    for n in [
        structures,
        builds,
        loaded,
        tick.textures,
        lists,
        tick.picked,
        tick.batches,
    ] {
        write!(out, ",{n}")?;
    }
    write!(
        out,
        ",{},{},{},{refits},{asked}",
        tick.size.0, tick.size.1, tick.memory
    )?;
    let s = &tick.signs;
    for n in s.counts {
        write!(out, ",{n}")?;
    }
    write!(out, ",{},{},{}", u8::from(s.held), s.tick_us, s.frame_us)?;
    for n in s.began {
        write!(out, ",{n}")?;
    }
    for metres in s.place.iter().chain(&s.way) {
        write!(out, ",{metres:.2}")?;
    }
    for axis in s.pad {
        write!(out, ",{axis:.3}")?;
    }
    let w = &s.world;
    write!(out, ",{},{},{}", w.people, w.vehicles, w.minute)?;
    let [from, to] = w.weathers;
    write!(out, ",{from},{to},{},{}", s.detail, s.around.at)?;
    for n in s.around.all.iter().chain(&s.around.close) {
        write!(out, ",{n}")?;
    }
    writeln!(out)
}

static RING: OnceLock<Option<BoundedRing<Tick>>> = OnceLock::new();

/// Some two minutes of ticks wait at most, should the disk stand.
const KEPT: usize = 8192;

fn ring() -> Option<&'static BoundedRing<Tick>> {
    RING.get_or_init(open).as_ref()
}

#[cold]
fn open() -> Option<BoundedRing<Tick>> {
    let path = ["XIAOHU_TICK_TRACE", "VICTORY_TICK_TRACE"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()))?;
    let path = std::path::PathBuf::from(path.trim());
    let started = File::create(&path).and_then(|file| {
        let mut out = BufWriter::new(file);
        out.write_all(CSV_HEADER.as_bytes())?;
        out.flush()?;
        std::thread::Builder::new()
            .name("xiaohu-tick-trace".into())
            .spawn(move || write_all(out))
    });
    match started {
        Ok(_) => {
            // (What the title's frame says of the player and the camera.)
            crate::moment::want();
            tracing::info!(path = %path.display(), "tick trace: on (XIAOHU_TICK_TRACE)");
            Some(BoundedRing::with_power_of_two_capacity(KEPT))
        }
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "tick trace: could not begin; off (XIAOHU_TICK_TRACE)");
            None
        }
    }
}

fn write_all(mut out: BufWriter<File>) {
    let hz = crate::present_trace::qpc_frequency();
    loop {
        std::thread::sleep(Duration::from_millis(250));
        let Some(Some(ring)) = RING.get() else {
            continue;
        };
        let mut written = Ok(());
        while let Some(tick) = ring.try_pop() {
            written = written.and_then(|()| write_line(&mut out, hz, &tick));
        }
        if let Err(error) = written.and_then(|()| out.flush()) {
            tracing::warn!(%error, "tick trace: could not write; it ends here (XIAOHU_TICK_TRACE)");
            return;
        }
    }
}

/// Whether anybody asked for it. One relaxed load where nobody did.
#[inline]
pub(crate) fn on() -> bool {
    ring().is_some()
}

/// The tick that begins now, at `qpc`.
pub(crate) fn tick(qpc: i64, slept_us: u64, held_us: u64) {
    let Some(ring) = ring() else { return };
    TICK_AT.store(qpc as u64, Relaxed);
    let (picked, batches) = picked();
    let size = size();
    ring.try_push(Tick {
        qpc,
        slept_us,
        held_us,
        moment: crate::moment::now(),
        view: crate::moment::view(),
        guard: crate::moment::guard(),
        recording: crate::turns::recording(),
        draws: crate::draw::drawn(),
        dispatches: crate::draw::dispatched(),
        sums: TOTALS.each_ref().map(|sum| sum.load(Relaxed)),
        textures: crate::mips::landings_so_far(),
        picked,
        batches,
        size: ((size >> 32) as u32, size as u32),
        memory: crate::cardmem::last_used_and_budget().map_or(0, |(used, budget)| {
            used.saturating_mul(1000) / budget.max(1)
        }),
        signs: signs(qpc),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_has_as_many_fields_as_the_header() {
        let moment = crate::moment::Moment {
            speed: 12.5,
            turn: 80.0,
            drives: true,
            ..Default::default()
        };
        let full = Tick {
            qpc: 7,
            slept_us: 100,
            held_us: 9_000,
            moment: Some(moment),
            view: Some(([0.0, 1.0, 0.0], 50.0)),
            guard: Some(4),
            recording: 3,
            draws: 11,
            dispatches: 12,
            sums: [1, 2, 3, 4, 5, 6],
            textures: 5,
            picked: 6,
            batches: 7,
            size: (1114, 626),
            memory: 900,
            signs: Signs {
                held: true,
                place: [-1200.5, 33.0, 4.0],
                pad: [-1.0, 0.0, 0.5, 0.0, 1.0, 0.0],
                world: World {
                    people: 40,
                    vehicles: 12,
                    minute: 700,
                    weathers: [1, 2],
                },
                ..Default::default()
            },
        };

        for tick in [Tick::default(), full] {
            let mut line = Vec::new();
            write_line(&mut line, 10_000_000, &tick).unwrap();
            let line = String::from_utf8(line).unwrap();
            assert_eq!(
                line.matches(',').count(),
                CSV_HEADER.matches(',').count(),
                "{line}"
            );
            assert!(line.ends_with('\n') && !line.contains(' '), "{line}");
        }
    }

    #[test]
    fn the_columns_stand_where_the_header_says() {
        let mut close = [0; 8];
        close[7] = 9;
        let tick = Tick {
            sums: [1, 2, 3, 4, 5, 6],
            signs: Signs {
                counts: std::array::from_fn(|i| 100 + i as u64),
                detail: 750,
                around: Around {
                    at: 8,
                    close,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let mut line = Vec::new();
        write_line(&mut line, 1, &tick).unwrap();
        let line = String::from_utf8(line).unwrap();
        let mut names: Vec<_> = CSV_HEADER.trim_end().split(',').collect();
        for (name, value) in [
            ("structures", "1"),
            ("lists", "4"),
            ("refits", "5"),
            ("asked", "6"),
            ("read", "100"),
            ("queued", "112"),
            ("detail", "750"),
            ("around_at", "8"),
            ("close7", "9"),
        ] {
            let at = names.iter().position(|n| *n == name).unwrap();
            assert_eq!(line.trim_end().split(',').nth(at), Some(value), "{name}");
        }
        names.sort_unstable();
        assert!(names.windows(2).all(|two| two[0] != two[1]), "a name twice");
    }

    fn instance(x: f32, y: f32) -> [u32; 16] {
        let mut d = [0u32; 16];
        d[3] = x.to_bits();
        d[7] = y.to_bits();
        d[12] = 0xff00_0000;
        d[14] = 0x1000;
        d
    }

    #[test]
    fn instances_are_counted_where_they_lie_around_the_player() {
        const FAR_OUT: [f32; 3] = [-1500.0, 800.0, 30.0];
        let table = |centre: [f32; 3]| {
            let mut table: Vec<_> = [
                (10.0, 0.0),
                (100.0, 5.0),
                (0.0, 20.0),
                (-30.0, -30.0),
                (3.0, -90.0),
            ]
            .iter()
            .map(|(x, y)| instance(centre[0] + x, centre[1] + y))
            .collect();
            let mut off = instance(centre[0] + 5.0, centre[1]);
            off[12] = 0;
            table.push(off);
            table
        };
        // In the world's metres, and around the camera: the same.
        for centre in [FAR_OUT, [0.0; 3]] {
            let found = around(&table(centre), FAR_OUT);
            assert_eq!(found.all, [2, 0, 1, 0, 0, 1, 1, 0], "{centre:?}");
            assert_eq!(found.close, [1, 0, 1, 0, 0, 0, 0, 0], "{centre:?}");
        }
        let wild = [instance(f32::NAN, 0.0), instance(f32::INFINITY, 1.0)];
        assert_eq!(around(&wild, [0.0; 3]).total(), 0);
        assert_eq!(around(&[], FAR_OUT), Around::default());
    }
}
