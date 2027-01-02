//! Pipelines by where the camera is (`XIAOHU_NATIVE_PC_PIPELINES_BY_PLACE=1`, the part `pipelines_by_place`; off until it is measured).
//!
//! No more states may stay than the driver has room for ([`super::pipelines::KEPT`]: 4,096 with NVIDIA's usual 512 MiB), and a trip draws with more than
//! that. So states go and come again, from disk, and a draw that wants one that is not there stands for it. That takes 2 ms as a rule, but 12 to 25 when
//! others are made beside it, and 20 to 135 when Windows is at its file of them (`docs/PC_RENDER.md`, "Pipelines before play"). In the drives of
//! 31 Dec 2026 (4.2.3 and 4.2.4, RTX 4070, 1,017 s in the world at 60 frames a second) that was 25 of the 31 frames of more than 33 ms and all 6 of more
//! than 50: in ten minutes 6,419 states were made again, 278 times a draw stood for one, and all but four of them had been drawn with in runs before.
//!
//! What helps a draw that stands so far comes behind it: those that earlier runs first met beside its pipeline ([`super::ahead::Beside`]), asked for
//! once it stands. Here they are asked for before anybody does. A turn of the pipelines is a second ([`super::pipelines::Pipelines::turn`]); in each, what
//! draws came to want that they had not wanted for [`APART`] turns is written down for the square of the map the camera was in ([`CELL`] metres), and
//! when the camera comes near a square, or is about to by the way it moves ([`LEAD`] seconds), what came to be wanted there before is asked for: only
//! what lies on disk, behind everything a draw waits for, on the threads that make pipelines ahead ([`super::pipelines::Pipelines::prepare_beside`]).
//! So what the driver takes its time for, nobody stands for; and what a place wants goes by where one is, not by what one drew with a minute ago.
//!
//! * **Nothing is compiled for it**, and nothing is made that the PC's own list does not have ([`super::ahead::Drawn`]): what a run draws with for the
//!   first time is learnt for the next run.
//! * **No more than [`MOST_ASKED`] a turn**, and what a draw wanted within the last [`APART`] turns is not asked for: it is there.
//! * **A load, a cut or a journey by taxi is no place**: more than [`MOST_AT_ONCE`] that come in one turn are not learnt, nor anything in a turn in
//!   which the camera was somewhere else all at once ([`JUMP`]).
//! * **The file** (`squares.bin` beside `drawn.bin`; not `places.bin`, which is [`super::sampler_places`]'s in the same folder) has squares and names, [`MOST_CELLS`] squares of [`MOST_OF_A_CELL`] names at the most (16 MB;
//!   a city walked through has some hundred kilobytes). It is written anew every half minute, if something came.
//! * **Held off** ([`crate::engine::parts`]) it asks for nothing and learns on. What it brought before stays, so its turns say little: a drive with it
//!   and one without are what tells.
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::time::Duration;

use super::ahead::{Wanted, name_of};
use super::compiled::Name;
use super::desc::Pipeline;

/// (Until 1 Jan 2027 this was `places.bin`, as the file of [`super::sampler_places`]: each start took the other's for damaged and wrote its own there, so
/// no run ever knew what one before had learnt.)
const FILE: &str = "squares.bin";
/// In front of the file. Behind it each square: where (two i16, in squares), how many names (u32), the names (16 bytes each). The squares nobody came to
/// for longest stand first.
const TAG: &[u8; 8] = b"HPCPLAC1";
/// A square's side, in metres: five seconds on foot, a second and a half in a fast car.
const CELL: f32 = 64.0;
/// What no draw wanted for so many turns may have gone ([`super::pipelines::STAYS`]): wanted again, it came.
const APART: u32 = super::pipelines::STAYS;
/// More than this in one turn is no place but a load or a cut. (One place draws with 1,500; a street corner brings some dozens.)
const MOST_AT_ONCE: usize = 192;
/// So many names a square keeps, the latest.
const MOST_OF_A_CELL: usize = 256;
/// So many squares are kept, those the camera came to last.
const MOST_CELLS: usize = 4096;
/// So many are asked for in a turn. (From disk one takes 2 to 7 ms of a thread, and each takes the place of a state nobody wanted for long.)
const MOST_ASKED: usize = 48;
/// With `XIAOHU_NATIVE_BESIDE_FIRST=1`, each background worker active in play gets at most this many asks per turn (1 worker -> 8/s).
const ASK_PER_WORKER: usize = 8;
/// With `XIAOHU_NATIVE_BESIDE_FIRST=1`, nothing is asked for this long after a draw stood for a pipeline.
pub(super) const COOLDOWN: Duration = Duration::from_secs(2);

/// Maximum place prefetches allowed in this turn.
pub(super) fn ask_limit(beside_first: bool, workers_in_play: usize, cooling: bool) -> usize {
    if !beside_first {
        return MOST_ASKED;
    }
    if cooling {
        return 0;
    }
    workers_in_play.max(1).saturating_mul(ASK_PER_WORKER).min(MOST_ASKED)
}
/// So many wait to be asked for at the most; what comes behind that is met when it is drawn with, as without this.
const MOST_WAITING: usize = 1024;
/// So many seconds ahead of the camera, by how it moved in the last turn, squares count as near.
const LEAD: f32 = 3.0;
/// Further than this in a turn nobody drives (metres): the camera is somewhere else.
const JUMP: f32 = 150.0;
/// After more turns than this without a look, how the camera moved is not known.
const GAP: u32 = 3;
/// The file is written after so many turns, if something came. (A game that ends loses what came since. With 120 a drive of two minutes lost most of it,
/// for the turns count from the start of the game.)
const WRITTEN_EVERY: u32 = 30;
/// The log has a line after so many.
const SAID_EVERY: u32 = 120;

/// A square of the map, counted from its origin.
type Cell = (i16, i16);

/// The square a place lies in. `None`: no place of the map.
fn cell_of(at: [f32; 3]) -> Option<Cell> {
    let one = |v: f32| {
        let n = (v / CELL).floor();
        (v.is_finite() && n.abs() < 32_000.0).then_some(n as i16)
    };
    Some((one(at[0])?, one(at[1])?))
}

/// A square and the eight around it.
fn around((x, y): Cell) -> impl Iterator<Item = Cell> {
    (-1i16..=1).flat_map(move |dx| (-1i16..=1).map(move |dy| (x + dx, y + dy)))
}

/// What came to be wanted in a square, the latest last, and when the camera was last there ([`Places::visits`]).
struct Came {
    names: Vec<Name>,
    visited: u64,
}

/// What came to be wanted where.
#[derive(Default)]
struct Places {
    cells: HashMap<Cell, Came>,
    /// Goes up with each time something came somewhere.
    visits: u64,
}

impl Places {
    /// Draws came to want `names` while the camera was in `cell`. How many of them the square did not have.
    fn came(&mut self, cell: Cell, names: &[Name]) -> usize {
        self.visits += 1;
        let came = self.cells.entry(cell).or_insert_with(|| Came { names: Vec::new(), visited: 0 });
        came.visited = self.visits;
        let mut new = 0;
        for &name in names {
            if !came.names.contains(&name) {
                came.names.push(name);
                new += 1;
            }
        }
        if came.names.len() > MOST_OF_A_CELL {
            let over = came.names.len() - MOST_OF_A_CELL;
            came.names.drain(..over);
        }
        if self.cells.len() > MOST_CELLS
            && let Some(oldest) = self.cells.iter().min_by_key(|(_, came)| came.visited).map(|(&cell, _)| cell)
        {
            self.cells.remove(&oldest);
        }
        new
    }

    /// What came to be wanted in a square.
    fn names(&self, cell: Cell) -> &[Name] {
        self.cells.get(&cell).map_or(&[][..], |came| came.names.as_slice())
    }

    /// How many squares, and names in them.
    fn size(&self) -> (usize, usize) {
        (self.cells.len(), self.cells.values().map(|came| came.names.len()).sum())
    }

    /// The file's bytes.
    fn bytes(&self) -> Vec<u8> {
        let mut cells: Vec<(Cell, &Came)> = self.cells.iter().map(|(&cell, came)| (cell, came)).collect();
        cells.sort_unstable_by_key(|&(cell, came)| (came.visited, cell));
        let mut all = TAG.to_vec();
        for ((x, y), came) in cells {
            all.extend(x.to_le_bytes());
            all.extend(y.to_le_bytes());
            all.extend((came.names.len() as u32).to_le_bytes());
            came.names.iter().for_each(|name| all.extend(name.to_le_bytes()));
        }
        all
    }

    /// What a file says. Half a square at its end, or anything that is no square, ends it there.
    fn of(bytes: &[u8]) -> Places {
        let mut places = Places::default();
        let Some(mut rest) = bytes.strip_prefix(&TAG[..]) else { return places };
        while places.cells.len() < MOST_CELLS
            && let Some((head, behind)) = rest.split_at_checked(8)
        {
            let [x, y] = [0, 2].map(|at| i16::from_le_bytes([head[at], head[at + 1]]));
            let count = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
            if count > MOST_OF_A_CELL {
                break;
            }
            let Some((names, behind)) = behind.split_at_checked(16 * count) else { break };
            places.visits += 1;
            let names: Vec<Name> = names.chunks_exact(16).map(|name| Name::from_le_bytes(name.try_into().unwrap_or_default())).collect();
            places.cells.insert((x, y), Came { names, visited: places.visits });
            rest = behind;
        }
        places
    }
}

/// One queued place prefetch, with the square it came from and whether it has already been counted as held back.
struct Queued {
    cell: Cell,
    name: Name,
    held: bool,
}

/// What a run knows of its turns before.
#[derive(Default)]
struct Walk {
    /// The last turn in which a draw wanted each.
    seen: HashMap<Name, u32>,
    /// Where the camera was at the look before, and in which turn.
    last: Option<([f32; 3], u32)>,
    /// The squares that were near at the look before.
    near: HashSet<Cell>,
    /// To be asked for, when a turn had more than it may ask.
    waiting: VecDeque<Queued>,
}

/// What a turn came to: how many names were new to their square, what is to be asked for, and how many were held back.
#[derive(Debug, Default, PartialEq)]
struct Turned {
    learnt: usize,
    ask: Vec<Name>,
    held_back: usize,
}

impl Walk {
    /// A turn is over. `at`: where the camera is, if anybody knows and the world is drawn. `wanted`: what draws wanted since the look before (more is
    /// no harm). `asks`: whether anything is to be asked for (not while the part is held off). `limit`: cap for this turn (`0` during cooldown).
    fn turn(&mut self, places: &mut Places, turn: u32, at: Option<[f32; 3]>, wanted: &[Name], asks: bool, limit: usize) -> Turned {
        let came: Vec<Name> = wanted.iter().copied().filter(|name| self.seen.get(name).is_none_or(|&last| turn.saturating_sub(last) > APART)).collect();
        wanted.iter().for_each(|&name| _ = self.seen.insert(name, turn));
        let before = self.last.take();
        let Some((at, cell)) = at.and_then(|at| Some((at, cell_of(at)?))) else {
            self.near.clear();
            self.waiting.clear();
            return Turned::default();
        };
        self.last = Some((at, turn));
        // Where it was, and how far it went in a turn since. None: nobody knew then, or it is somewhere else now.
        let moved = before.and_then(|(was, then)| {
            let turns = turn.saturating_sub(then);
            let by = [at[0] - was[0], at[1] - was[1]].map(|d| d / turns.max(1) as f32);
            ((1..=GAP).contains(&turns) && by[0].hypot(by[1]) <= JUMP).then_some((was, by))
        });
        let mut learnt = 0;
        // (To the square it was in when the turn began: that is where the draws began to want them.)
        if let Some((was, _)) = moved
            && !came.is_empty()
            && came.len() <= MOST_AT_ONCE
            && let Some(there) = cell_of(was)
        {
            learnt = places.came(there, &came);
        }
        if !asks {
            self.near.clear();
            self.waiting.clear();
            return Turned { learnt, ask: Vec::new(), held_back: 0 };
        }
        let ahead = moved.and_then(|(_, by)| cell_of([at[0] + by[0] * LEAD, at[1] + by[1] * LEAD, at[2]]));
        let mut near = HashSet::new();
        let cells: Vec<Cell> = ahead.into_iter().chain([cell]).flat_map(around).filter(|&c| near.insert(c)).collect();
        // Drop held-back prefetches whose square is no longer near or that a draw already wanted.
        self.waiting.retain(|w| near.contains(&w.cell) && self.seen.get(&w.name).is_none_or(|&last| turn.saturating_sub(last) > APART));
        // (Where it is going first: that is what comes soonest.)
        for cell in cells {
            if self.near.contains(&cell) {
                continue;
            }
            for &name in places.names(cell) {
                let there = self.seen.get(&name).is_some_and(|&last| turn.saturating_sub(last) <= APART);
                if !there && self.waiting.len() < MOST_WAITING && !self.waiting.iter().any(|w| w.name == name) {
                    self.waiting.push_back(Queued { cell, name, held: false });
                }
            }
        }
        self.near = near;
        let count = self.waiting.len().min(limit);
        let ask = self.waiting.drain(..count).map(|q| q.name).collect();
        let mut held_back = 0;
        for item in &mut self.waiting {
            if !item.held {
                item.held = true;
                held_back += 1;
            }
        }
        Turned { learnt, ask, held_back }
    }
}

/// What the part needs of the renderer and the engine.
pub(super) struct Hands<'a> {
    /// Where the camera is. `None`: nobody knows, or the world is not drawn.
    pub(super) at: &'a dyn Fn() -> Option<[f32; 3]>,
    /// The pipelines' turn that goes on now.
    pub(super) turn: &'a dyn Fn() -> u32,
    /// The names of what draws wanted since a turn.
    pub(super) wanted_since: &'a dyn Fn(u32) -> Vec<Name>,
    /// Whether the PC has the memory for more just now. Asked once a turn.
    pub(super) room: &'a dyn Fn() -> bool,
    /// Asks for one from disk, behind all that draws wait for. Whether it was not there and lies on disk.
    pub(super) ask: &'a dyn Fn(&Pipeline, bool) -> bool,
    /// Whether the part is not held off just now.
    pub(super) works: &'a dyn Fn() -> bool,
    /// Maximum pipelines to ask for in this turn (`0` during cooldown behind a draw wait).
    pub(super) limit: &'a dyn Fn() -> usize,
}

/// How much there was since the log's last line.
#[derive(Debug, Default, PartialEq)]
struct Counts {
    learnt: usize,
    asked: usize,
    made: usize,
    unknown: usize,
    held_back: usize,
}

/// A run's places and its walk through them.
struct Run {
    places: Places,
    walk: Walk,
    /// What this PC drew with in runs before, by name: only that can be asked for.
    known: HashMap<Name, Wanted>,
    /// The turn of the look before.
    turn: u32,
    counts: Counts,
    /// Something came since the file was written.
    new: bool,
}

impl Run {
    fn new(places: Places, before: Vec<Wanted>, turn: u32) -> Run {
        let known = before.into_iter().map(|(of, quad)| (name_of(&of, quad), (of, quad))).collect();
        Run { places, walk: Walk::default(), known, turn, counts: Counts::default(), new: false }
    }

    /// A look, a turn or so after the one before.
    fn look(&mut self, hands: &Hands<'_>) {
        let now = (hands.turn)();
        if now == self.turn {
            return;
        }
        let at = (hands.at)();
        // (Without a place nothing is learnt: then nobody is asked what was wanted either. When there is one again, all of it comes at once, which is no place.)
        let wanted = if at.is_some() { (hands.wanted_since)(self.turn) } else { Vec::new() };
        self.turn = now;
        let turned = self.walk.turn(&mut self.places, now, at, &wanted, (hands.works)(), (hands.limit)());
        self.new |= turned.learnt > 0;
        self.counts.learnt += turned.learnt;
        self.counts.held_back += turned.held_back;
        if turned.ask.is_empty() || !(hands.room)() {
            return;
        }
        for name in turned.ask {
            self.counts.asked += 1;
            match self.known.get(&name) {
                Some((of, quad)) => self.counts.made += usize::from((hands.ask)(of, *quad)),
                None => self.counts.unknown += 1,
            }
        }
    }

    /// For the log, if there was anything since the last time.
    fn line(&mut self) -> Option<String> {
        let Counts { learnt, asked, made, unknown, held_back } = std::mem::take(&mut self.counts);
        let (cells, names) = self.places.size();
        (learnt + asked + held_back > 0).then(|| {
            format!(
                "pipelines by place: {cells} squares of the map with {names} pipelines that came to be wanted there; since the last line {learnt} more, and {asked} \
                 asked for ahead of the camera: {made} were not there and are made from disk, {unknown} this PC's list has only from the next start on, {held_back} held back"
            )
        })
    }
}

/// Writes the file whole: beside it first, then in its place.
fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let beside = path.with_extension("new");
    std::fs::write(&beside, bytes)?;
    std::fs::rename(&beside, path)
}

/// The part's thread, until the process ends: a look every `every`, which is a turn of the pipelines. `before`: what this PC drew with in runs before
/// ([`super::ahead::Drawn::open`]).
pub(super) fn work(folder: &Path, before: Vec<Wanted>, every: Duration, hands: Hands<'_>) -> ! {
    let path = folder.join(FILE);
    let places = std::fs::read(&path).map_or_else(|_| Places::default(), |bytes| Places::of(&bytes));
    let (cells, names) = places.size();
    tracing::info!("PC renderer: pipelines by place: {cells} squares of the map with {names} pipelines are known from runs before ({})", path.display());
    let mut run = Run::new(places, before, (hands.turn)());
    for look in 1u32.. {
        std::thread::sleep(every);
        run.look(&hands);
        if !look.is_multiple_of(WRITTEN_EVERY) {
            continue;
        }
        if look.is_multiple_of(SAID_EVERY)
            && let Some(line) = run.line()
        {
            tracing::info!("PC renderer: {line}");
        }
        if std::mem::take(&mut run.new)
            && let Err(why) = write(&path, &run.places.bytes())
        {
            tracing::warn!("PC renderer: pipelines by place: {}: {why}; what came is kept for the next time", path.display());
            run.new = true;
        }
    }
    unreachable!("the looks do not end")
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell as Now, RefCell};

    use super::*;

    /// On foot as the test drive goes, metres a turn.
    const PACE: f32 = 12.0;

    fn at(x: f32) -> Option<[f32; 3]> {
        Some([x, 100.0, 2.0])
    }

    /// What is drawn with all along the road.
    fn road() -> Vec<Name> {
        (1..=300).collect()
    }

    /// A walk along x from 0, a turn for each [`PACE`] metres; at `corner` metres and from there on draws want `more` besides. What each turn asked
    /// for, by the metres the camera was at, and how many names were learnt in all.
    fn walked(places: &mut Places, turns: u32, corner: f32, more: &[Name], asks: bool) -> (Vec<(f32, Vec<Name>)>, usize) {
        let (mut walk, mut asked, mut learnt) = (Walk::default(), Vec::new(), 0);
        for turn in 1..=turns {
            let x = PACE * turn as f32;
            let mut wanted = road();
            if x >= corner {
                wanted.extend(more);
            }
            let turned = walk.turn(places, turn, at(x), &wanted, asks, MOST_ASKED);
            learnt += turned.learnt;
            asked.push((x, turned.ask));
        }
        (asked, learnt)
    }

    #[test]
    fn what_came_at_a_corner_is_asked_for_before_the_camera_is_there_the_next_time() {
        let (mut places, corner) = (Places::default(), [1001, 1002, 1003, 1004, 1005]);
        // The first run: the road's 300 are there at once, which is a load and no place; the five come at 500 m.
        let (asked, learnt) = walked(&mut places, 60, 500.0, &corner, true);
        assert_eq!(learnt, 5);
        assert!(asked.iter().all(|(_, ask)| ask.is_empty()), "nothing was known yet");
        assert_eq!(places.size(), (1, 5));
        assert_eq!(places.names(cell_of([492.0, 100.0, 0.0]).unwrap()), corner, "in the square the camera was in when the turn began");
        // The next run, from the file: they are asked for once, a square and more before the corner, and not again while the camera goes by.
        let mut places = Places::of(&places.bytes());
        let (asked, learnt) = walked(&mut places, 60, 500.0, &corner, true);
        let asks: Vec<&(f32, Vec<Name>)> = asked.iter().filter(|(_, ask)| !ask.is_empty()).collect();
        assert_eq!(asks.len(), 1, "{asks:?}");
        assert_eq!(asks[0].1, corner);
        assert!(asks[0].0 <= 500.0 - CELL - LEAD * PACE, "at {} m", asks[0].0);
        assert_eq!(learnt, 0, "the square had them");
    }

    #[test]
    fn a_load_a_cut_and_a_jump_are_no_place() {
        let mut places = Places::default();
        let mut walk = Walk::default();
        // More at once than a place brings.
        let many: Vec<Name> = (1..=MOST_AT_ONCE as Name + 1).collect();
        assert_eq!(walk.turn(&mut places, 1, at(0.0), &[], true, MOST_ASKED), Turned::default());
        assert_eq!(walk.turn(&mut places, 2, at(PACE), &many, true, MOST_ASKED).learnt, 0);
        // Somewhere else all at once, and what comes there.
        assert_eq!(walk.turn(&mut places, 3, at(5000.0), &[9001, 9002], true, MOST_ASKED).learnt, 0);
        // From there on it is a place again.
        assert_eq!(walk.turn(&mut places, 4, at(5000.0 + PACE), &[9003], true, MOST_ASKED).learnt, 1);
        // Nobody knows where the camera is: nothing is learnt, and nothing in the turn behind that either.
        assert_eq!(walk.turn(&mut places, 5, None, &[9004], true, MOST_ASKED), Turned::default());
        assert_eq!(walk.turn(&mut places, 6, at(5000.0 + 2.0 * PACE), &[9005], true, MOST_ASKED).learnt, 0);
        // After a long while without a look, too.
        assert_eq!(walk.turn(&mut places, 6 + GAP + 1, at(5000.0 + 3.0 * PACE), &[9006], true, MOST_ASKED).learnt, 0);
        assert_eq!(places.size(), (1, 1));
        // No number is a place, nor one off the map.
        assert_eq!(cell_of([f32::NAN, 0.0, 0.0]), None);
        assert_eq!(cell_of([0.0, f32::INFINITY, 0.0]), None);
        assert_eq!(cell_of([4.0e6, 0.0, 0.0]), None);
        assert_eq!(cell_of([-1.0, 63.9, 0.0]), Some((-1, 0)));
    }

    #[test]
    fn what_is_wanted_all_the_time_never_comes_and_what_was_away_for_long_comes_again() {
        let mut places = Places::default();
        let mut walk = Walk::default();
        let here = |turn: u32| at(PACE * turn as f32);
        walk.turn(&mut places, 1, here(1), &[], true, MOST_ASKED);
        assert_eq!(walk.turn(&mut places, 2, here(2), &[7], true, MOST_ASKED).learnt, 1);
        // Wanted in every turn, and once more after a pause that no state goes in.
        assert!((3..40).all(|turn| walk.turn(&mut places, turn, here(turn), &[7], true, MOST_ASKED).learnt == 0));
        let turn = 40 + APART - 1;
        (40..turn).for_each(|turn| _ = walk.turn(&mut places, turn, here(turn), &[], true, MOST_ASKED));
        assert_eq!(walk.turn(&mut places, turn, here(turn), &[7], true, MOST_ASKED).learnt, 0);
        // Away for longer than states stay: it came again, at another place.
        let back = turn + APART + 1;
        (turn + 1..back).for_each(|turn| _ = walk.turn(&mut places, turn, here(turn), &[], true, MOST_ASKED));
        assert_eq!(walk.turn(&mut places, back, here(back), &[7], true, MOST_ASKED).learnt, 1);
        assert_eq!(places.size(), (2, 2));
    }

    /// Both lie in the folder of `drawn.bin`, and so does what each writes before it is in its place.
    #[test]
    fn the_file_is_nobody_elses() {
        let other = super::super::sampler_places::FILE;
        assert_ne!(FILE, other);
        assert_ne!(Path::new(FILE).with_extension("new"), Path::new(other).with_extension("new"));
        assert!(SAID_EVERY.is_multiple_of(WRITTEN_EVERY), "the line is said in a look in which the file is written");
    }

    #[test]
    fn held_off_it_asks_for_nothing_and_learns_on() {
        let (mut places, corner) = (Places::default(), [1001, 1002]);
        let (asked, learnt) = walked(&mut places, 60, 500.0, &corner, false);
        assert!(learnt == 2 && asked.iter().all(|(_, ask)| ask.is_empty()));
        let (asked, _) = walked(&mut places, 60, 500.0, &corner, false);
        assert!(asked.iter().all(|(_, ask)| ask.is_empty()));
        // Let go in the middle of the square, what is near counts as new: it is asked for then.
        let mut walk = Walk::default();
        assert!(walk.turn(&mut places, 1, at(480.0), &[], false, MOST_ASKED).ask.is_empty());
        assert_eq!(walk.turn(&mut places, 2, at(481.0), &[], true, MOST_ASKED).ask, corner);
    }

    #[test]
    fn no_more_than_so_many_are_asked_for_in_a_turn_and_what_is_there_is_not() {
        let mut places = Places::default();
        let many: Vec<Name> = (1..=2 * MOST_ASKED as Name + 10).collect();
        places.came((0, 0), &many);
        let mut walk = Walk::default();
        // The first ten were wanted a turn ago: they are there.
        walk.turn(&mut places, 1, None, &many[..10], true, MOST_ASKED);
        let first = walk.turn(&mut places, 2, at(1.0), &[], true, MOST_ASKED).ask;
        let second = walk.turn(&mut places, 3, at(2.0), &[], true, MOST_ASKED).ask;
        let third = walk.turn(&mut places, 4, at(3.0), &[], true, MOST_ASKED).ask;
        assert_eq!([first.len(), second.len(), third.len()], [MOST_ASKED, MOST_ASKED, 0]);
        assert_eq!([first, second].concat(), many[10..]);
        // Gone from the camera, what still waits is given up.
        let mut walk = Walk::default();
        assert_eq!(walk.turn(&mut places, 2, at(1.0), &[], true, MOST_ASKED).ask.len(), MOST_ASKED);
        assert!(walk.turn(&mut places, 3, None, &[], true, MOST_ASKED).ask.is_empty() && walk.waiting.is_empty());
    }

    #[test]
    fn the_file_keeps_the_squares_and_half_a_square_ends_it() {
        let mut places = Places::default();
        places.came((3, -4), &[1, 2, 3]);
        places.came((-200, 7), &[u128::MAX, 5]);
        places.came((3, -4), &[2, 9]);
        let bytes = places.bytes();
        assert_eq!(bytes.len(), 8 + 2 * 8 + 6 * 16);
        let again = Places::of(&bytes);
        assert_eq!(again.size(), (2, 6));
        assert_eq!(again.names((3, -4)), [1, 2, 3, 9]);
        assert_eq!(again.names((-200, 7)), [u128::MAX, 5]);
        assert_eq!(again.bytes(), bytes, "in the order they were come to");
        // Cut off in the middle of the second square, and behind a count that cannot be.
        assert_eq!(Places::of(&bytes[..bytes.len() - 5]).size(), (1, 2));
        let mut wrong = bytes.clone();
        wrong[8 + 4..8 + 8].copy_from_slice(&(MOST_OF_A_CELL as u32 + 1).to_le_bytes());
        assert_eq!(Places::of(&wrong).size(), (0, 0));
        assert_eq!(Places::of(b"something else").size(), (0, 0));
        assert_eq!(Places::of(&[]).size(), (0, 0));
    }

    #[test]
    fn a_square_keeps_its_latest_and_the_squares_come_to_last_stay() {
        let mut places = Places::default();
        let many: Vec<Name> = (1..=MOST_OF_A_CELL as Name + 20).collect();
        assert_eq!(places.came((0, 0), &many[..100]), 100);
        assert_eq!(places.came((0, 0), &many), many.len() - 100);
        assert_eq!(places.names((0, 0)), &many[20..]);
        for n in 1..=MOST_CELLS as i16 {
            places.came((n, 0), &[1]);
        }
        assert_eq!(places.size().0, MOST_CELLS);
        assert!(places.names((0, 0)).is_empty() && !places.names((1, 0)).is_empty());
    }

    #[test]
    fn a_run_asks_only_for_what_this_pc_has_in_its_list_and_only_while_there_is_room() {
        let of = |hash: u64| Pipeline { compute: Some(hash), mesh: None, vertex: None, pixel: None, graphics: None };
        let before: Vec<Wanted> = vec![(of(1), false), (of(2), false)];
        let names: Vec<Name> = before.iter().map(|(of, quad)| name_of(of, *quad)).collect();
        let mut places = Places::default();
        places.came((0, 0), &[names[0], names[1], 77]);
        let (turn, room, asked) = (Now::new(1u32), Now::new(false), RefCell::new(Vec::new()));
        let hands = Hands {
            at: &|| at(1.0),
            turn: &|| turn.get(),
            wanted_since: &|_| Vec::new(),
            room: &|| room.get(),
            ask: &|of, quad| {
                asked.borrow_mut().push((of.compute, quad));
                of.compute == Some(1)
            },
            works: &|| true,
            limit: &|| MOST_ASKED,
        };
        let mut run = Run::new(Places::of(&places.bytes()), before, 1);
        // The pipelines' turn has not gone on: no look.
        run.look(&hands);
        assert!(run.walk.last.is_none());
        // No room: what was to be asked for is let go.
        turn.set(2);
        run.look(&hands);
        assert!(asked.borrow().is_empty() && run.line().is_none());
        // With room, from another walk: both of the list are asked for, the third is not known here.
        let mut run = Run::new(places, vec![(of(1), false), (of(2), false)], 1);
        room.set(true);
        run.look(&hands);
        assert_eq!(*asked.borrow(), [(Some(1), false), (Some(2), false)]);
        assert_eq!(run.counts, Counts { learnt: 0, asked: 3, made: 1, unknown: 1, held_back: 0 });
        let line = run.line().unwrap();
        assert!(line.contains("3 asked for ahead of the camera: 1 were not there") && line.contains("1 squares") && line.contains("0 held back"), "{line}");
        assert!(run.line().is_none());
    }

    #[test]
    fn beside_first_pauses_paces_reasks_and_drops_left_squares() {
        assert_eq!(ask_limit(false, 1, true), MOST_ASKED);
        assert_eq!(ask_limit(true, 1, true), 0);
        assert_eq!(ask_limit(true, 1, false), 8);
        assert_eq!(ask_limit(true, 2, false), 16);
        assert_eq!(ask_limit(true, 8, false), MOST_ASKED);
        let mut places = Places::default();
        let items: Vec<Name> = (1..=12).collect();
        places.came((0, 0), &items);
        let mut walk = Walk::default();
        // 2 s cooldown: nothing asked, all 12 held back once (not double-counted on turn 2).
        let t1 = walk.turn(&mut places, 1, at(1.0), &[], true, 0);
        assert_eq!((t1.ask.len(), t1.held_back), (0, 12));
        let t2 = walk.turn(&mut places, 2, at(2.0), &[], true, 0);
        assert_eq!((t2.ask.len(), t2.held_back), (0, 0));
        // Cooldown over with 1 worker (8/s): place still counts -> asks 8, then 4.
        let t3 = walk.turn(&mut places, 3, at(3.0), &[], true, 8);
        let t4 = walk.turn(&mut places, 4, at(4.0), &[], true, 8);
        assert_eq!((t3.ask, t4.ask), (items[..8].to_vec(), items[8..].to_vec()));
        // If the camera leaves the square during cooldown, held-back items are dropped.
        let mut walk2 = Walk::default();
        assert_eq!(walk2.turn(&mut places, 1, at(1.0), &[], true, 0).held_back, 12);
        let far = walk2.turn(&mut places, 2, at(500.0), &[], true, 8);
        assert!(far.ask.is_empty() && walk2.waiting.is_empty());
    }
}
