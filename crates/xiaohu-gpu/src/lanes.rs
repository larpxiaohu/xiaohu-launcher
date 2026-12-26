//! `XIAOHU_LANES=1`: named stretches of the title's compute, out of the middle
//! of its graphics lists, on the compute queue beside what the graphics queue
//! does next.
//!
//! The title runs its frame as one line. A [`Plan`] names stretches that need
//! nothing of what follows them for a while: a lane, with the pieces it is made
//! of, the place it may start behind (its fork) and the place that needs it
//! (its join).
//!
//! - Recording ([`Track`], `crate::list`): the title list is cut in front of a
//!   piece and goes on in a host list of the compute type, behind the piece in
//!   one of the direct type again. A call the compute type cannot take, or a
//!   program the piece does not name, ends the piece where it stands.
//! - Submission ([`Route`], `crate::host`): a piece goes to the compute queue
//!   behind the fork. The graphics queue goes on, and waits for the piece ahead
//!   of the first list that touches what the piece touches (one of them writing
//!   it), at the plan's join, at a value another queue or the title waits for,
//!   and at the submission's end, whichever comes first. So a submission has
//!   run when the graphics queue's fence says so, as without lanes.
//!
//! What a program reaches through a view it picks from a heap by a computed
//! index, and buffers in memory the card owns, are not seen here: that no such
//! use lies between a piece and its join is what the plan says, and what was
//! looked up when it was written. Everything else the layer checks itself.
//!
//! Only on an NVIDIA card. Without a piece in it, a submission goes the way it
//! always went.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};

const SWITCH: &str = "XIAOHU_LANES";
const ALIAS: &str = "VICTORY_LANES";

/// The most lanes of a plan; the place behind them is the layer's own
/// ([`LAYER`]).
const MOST: usize = 7;
/// The lane of the layer's own work (`crate::list::beside`).
pub(crate) const LAYER: u8 = MOST as u8;

/// A program, by the first 8 hex digits of its hash.
type Program = u32;
/// A program of a title list and the how manieth of it there, from 1.
pub(crate) type Nth = (Program, u16);

/// The lanes known to be independent of what they pass.
///
/// `sun`: the sun's shadow, one program for each class of tile. No barrier
/// stands between them; they write two images and a buffer of tiles that the
/// list beginning with `5741294c` is the first to name.
///
/// `cacheb`: the front of the second light cache (marks, jobs, arguments),
/// beside the light culling. `cachea`: the same of the first, beside the masks
/// of the materials; short, so only taken when a word asks for it. Both write
/// buffers in the card's memory alone: their joins are needed as they stand.
/// Their list begins with the water's program `a9291095`, or where no water is
/// seen with `14264103`.
///
/// `body`: the graphs that move the faces, then the skinning, beside the clouds
/// and the sky; the first surface list, which begins with `9146291b`, reads the
/// vertices. The title submits 32 lists at a time, whatever they are: that list is
/// the next submission's first in one scene and in the same submission in another.
///
/// `air` and `wind`: beside the first surface draws. Lights and fog volumes into
/// clusters, the strands' simulation and two curves; the wind's fields, which
/// need nothing of the others and go last, so that the skinning is done early.
/// `f1687692` to `e30970f1` are the programs of the list behind the surface that
/// makes the geometry for ray tracing: it reads the strands, and begins with
/// whichever of them has work in the scene. `dede4add`, `e060e184` and `5af5bbc0`
/// begin the lists behind that one. The wind's images are named by the draws that
/// read them.
const BUILT_IN: &str = "
lane sun
piece 570f1473 191ecaed#1 .. abd7a221#1 only 65de113e be6ce5d8 804b342c ab5455fc 922e1d0e 31d70320 240cb516 1d44a723 ce79e9eb 466ec41d 20b78ee1 56f3bf2d d7db5773 f133e35e fa0bd10a b4b04272 191ecaed
join 5741294c
lane cacheb
fork a9291095 117143a2#1
piece a9291095 e07a678d#1 .. 3ead96ab#1 only 7f29f243 b1317a69 5ff1c28e 00e6aef2 29cb081b
fork 14264103 117143a2#1
piece 14264103 e07a678d#1 .. 3ead96ab#1 only 7f29f243 b1317a69 5ff1c28e 00e6aef2 29cb081b
join 570f1473
lane cachea asked
piece a9291095 14264103#1 .. e947e7be#1 only 75b2d419 b1317a69 715da27a dd300c5b 321cc098
join a9291095 b538852f#1
piece 14264103 14264103#1 .. e947e7be#1 only 75b2d419 b1317a69 715da27a dd300c5b 321cc098
join 14264103 b538852f#1
lane body
over
piece 0aa79340 0aa79340#1 .. call any
piece 970c4fbb 970c4fbb#1 .. ^0e45e59e#1 any
join 9146291b
join f1687692
join 3cf39f44
join 904e7a51
join cb90a66c
join e06a21f3
join 8f9eb68d
join 4518151a
join 48426bae
join 72f552f4
join 969c1cef
join e30970f1
join dede4add
join e060e184
join 5af5bbc0
lane air
over
piece 0aa79340 d3e5b737#1 .. d3e5b737#1 only
piece fd3c748e 7ddd1b51#1 .. end any
piece 970c4fbb 0e45e59e#1 .. end any
join f1687692
join 3cf39f44
join 904e7a51
join cb90a66c
join e06a21f3
join 8f9eb68d
join 4518151a
join 48426bae
join 72f552f4
join 969c1cef
join e30970f1
join dede4add
join e060e184
join 5af5bbc0
lane wind
over
late
piece 5bb23d33 5bb23d33#1 .. end any
join f1687692
join 3cf39f44
join 904e7a51
join cb90a66c
join e06a21f3
join 8f9eb68d
join 4518151a
join 48426bae
join 72f552f4
join 969c1cef
join e30970f1
join dede4add
join e060e184
join 5af5bbc0
";

/// A place in a title list, which is named by the first compute program it
/// dispatches: at a program, or (`None`) the list's begin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Place {
    list: Program,
    at: Option<Nth>,
}

/// Where a piece ends as foreseen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    /// Behind the program.
    At(Nth),
    /// Ahead of it, where another piece begins with it (else the lane is joined
    /// there: what follows in the list may read what the piece wrote).
    Ahead(Nth),
    /// Ahead of the title's first copy.
    Call,
    /// The list's end.
    List,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Piece {
    list: Program,
    begin: Nth,
    end: End,
    /// What may run in it beside its first and last program; `None`: anything.
    programs: Option<Vec<Program>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Lane {
    name: String,
    /// Not taken until a word asks for it by name.
    asked: bool,
    /// Behind the program there, or ahead of the list.
    forks: Vec<Place>,
    pieces: Vec<Piece>,
    /// Ahead of the program there, or of the list.
    joins: Vec<Place>,
    /// It may still run when its submission has ended: the next graphics
    /// submission joins it, at its own end at the latest.
    over: bool,
    /// Its pieces go behind those of other lanes in their submission, where they
    /// share nothing with what they pass. Only with `over`.
    late: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Plan {
    lanes: Vec<Lane>,
}

fn program(word: &str) -> Option<Program> {
    u32::from_str_radix(word.get(..8)?, 16).ok()
}

/// The first 8 hex digits of a shader's hash.
pub(crate) fn of_hash(hash: &str) -> Option<Program> {
    program(hash)
}

fn nth(word: &str) -> Option<Nth> {
    let (name, n) = word.split_once('#')?;
    Some((program(name)?, n.parse().ok().filter(|n| *n > 0)?))
}

impl Plan {
    /// Lines of words: `lane <name> [asked]`, then for it any number of
    /// `fork <list> [<program>#<n>]`, `join <list> [<program>#<n>]` and
    /// `piece <list> <program>#<n> .. <end> only|any [<program> ..]`, the end a
    /// `<program>#<n>` (behind it), `^<program>#<n>` (ahead of it), `call` or `end`;
    /// and `over`, `late`.
    /// `Err`: the line that says nothing.
    fn read(text: &str) -> Result<Plan, String> {
        let mut plan = Plan::default();
        for line in text.lines().map(|l| l.split("//").next().unwrap_or("").trim()).filter(|l| !l.is_empty()) {
            let words: Vec<&str> = line.split_whitespace().collect();
            plan.line(&words).ok_or_else(|| line.to_owned())?;
        }
        Ok(plan)
    }

    fn line(&mut self, words: &[&str]) -> Option<()> {
        if let ["lane", name, asked @ ..] = words {
            if self.lanes.len() == MOST || !matches!(asked, [] | ["asked"]) {
                return None;
            }
            self.lanes.push(Lane { name: (*name).to_owned(), asked: !asked.is_empty(), ..Lane::default() });
            return Some(());
        }
        let lane = self.lanes.last_mut()?;
        match words {
            [what @ ("fork" | "join"), list, at @ ..] => {
                let at = match at {
                    [] => None,
                    [at] => Some(nth(at)?),
                    _ => return None,
                };
                let place = Place { list: program(list)?, at };
                if *what == "fork" { lane.forks.push(place) } else { lane.joins.push(place) }
            }
            ["piece", list, begin, "..", end, which, named @ ..] => {
                let named = named.iter().map(|p| program(p)).collect::<Option<Vec<_>>>()?;
                let programs = match *which {
                    "only" => Some(named),
                    "any" if named.is_empty() => None,
                    _ => return None,
                };
                let end = match (*end, end.strip_prefix('^')) {
                    ("end", _) => End::List,
                    ("call", _) => End::Call,
                    (_, Some(next)) => End::Ahead(nth(next)?),
                    (at, None) => End::At(nth(at)?),
                };
                lane.pieces.push(Piece { list: program(list)?, begin: nth(begin)?, end, programs });
            }
            ["over"] => lane.over = true,
            ["late"] => lane.late = true,
            _ => return None,
        }
        Some(())
    }

    fn bits(&self, of: impl Fn(&Lane) -> bool) -> u8 {
        self.lanes.iter().enumerate().filter(|(_, l)| of(l)).fold(0, |bits, (i, _)| bits | 1 << i)
    }

    /// The bits of the lanes that may outlast their submission.
    fn over(&self) -> u8 {
        self.bits(|l| l.over)
    }

    /// The bits of the lanes `on` with a place in `of` at `list` and `at`.
    fn at(&self, on: u8, of: impl Fn(&Lane) -> &[Place], list: Program, at: Option<Nth>) -> u8 {
        self.lanes
            .iter()
            .enumerate()
            .filter(|(i, lane)| on >> i & 1 != 0 && of(lane).contains(&Place { list, at }))
            .fold(0, |bits, (i, _)| bits | 1 << i)
    }

    /// The lanes that have a join.
    fn joined(&self) -> u8 {
        self.lanes.iter().enumerate().filter(|(_, l)| !l.joins.is_empty()).fold(0, |bits, (i, _)| bits | 1 << i)
    }

    /// Whether anything of the plan lies in the title list `list`.
    fn names(&self, list: Program) -> bool {
        self.lanes.iter().any(|lane| {
            lane.pieces.iter().any(|p| p.list == list) || lane.forks.iter().chain(&lane.joins).any(|p| p.list == list)
        })
    }
}

fn value() -> Option<&'static str> {
    static VALUE: OnceLock<Option<String>> = OnceLock::new();
    VALUE
        .get_or_init(|| {
            let value = [SWITCH, ALIAS].iter().find_map(|n| std::env::var(n).ok().filter(|v| !v.trim().is_empty()))?;
            Some(value.trim().trim_matches('"').to_owned())
        })
        .as_deref()
}

/// The usual priority for the compute queue instead of the high one.
const NORMAL: &str = "normal";

/// Whether the compute queue is to have the high priority for the lanes' sake.
pub(crate) fn high() -> bool {
    wanted() && value() != Some(NORMAL)
}

/// `XIAOHU_LANES`: `1`, [`NORMAL`], or a file with a plan in place of the
/// built-in one (for measuring). `None`: off.
fn asked() -> Option<&'static Plan> {
    static PLAN: OnceLock<Option<Plan>> = OnceLock::new();
    PLAN.get_or_init(|| {
        let value = value()?;
        let file = std::path::Path::new(value);
        let text = if file.is_file() {
            std::fs::read_to_string(file).ok()?
        } else if value == NORMAL || xiaohu_core::switch::asked_in(SWITCH, Some(value.as_ref())) == Some(true) {
            BUILT_IN.to_owned()
        } else {
            return None;
        };
        if crate::host::host_vendor() != crate::hwrt_policy::NVIDIA_VENDOR_ID {
            tracing::info!("lanes: not taken, only for NVIDIA cards so far ({SWITCH})");
            return None;
        }
        match Plan::read(&text) {
            Ok(plan) => Some(plan),
            Err(line) => {
                tracing::warn!("lanes: not taken, a line of the plan says nothing: {line:?} ({SWITCH})");
                None
            }
        }
    })
    .as_ref()
}

/// Whether the lanes need the native compute queue (`crate::queues`).
pub(crate) fn wanted() -> bool {
    asked().is_some()
}

fn plan() -> Option<&'static Plan> {
    static ON: OnceLock<Option<&'static Plan>> = OnceLock::new();
    *ON.get_or_init(|| {
        let plan = asked()?;
        if !crate::queues::native_compute_queue() || !crate::host::late() {
            tracing::warn!("lanes: not taken, no compute queue beside the graphics queue ({SWITCH})");
            return None;
        }
        NOW.store(all(plan), Relaxed);
        let names: Vec<&str> = plan.lanes.iter().map(|l| l.name.as_str()).collect();
        tracing::info!(lanes = names.join(" "), "lanes: compute of the title's graphics lists beside its draws ({SWITCH})");
        Some(plan)
    })
}

#[inline]
pub(crate) fn on() -> bool {
    plan().is_some()
}

/// The lanes taken now, a bit each ([`LAYER`]'s with them).
static NOW: AtomicU8 = AtomicU8::new(0);
/// Those [`give_up`] was called for: no word brings them back.
static GIVEN_UP: AtomicU8 = AtomicU8::new(0);

fn now() -> u8 {
    NOW.load(Relaxed) & !GIVEN_UP.load(Relaxed)
}

/// What the log calls `lane`.
pub(crate) fn name(lane: u8) -> &'static str {
    plan().map_or("?", |plan| name_in(plan, lane))
}

fn name_in(plan: &Plan, lane: u8) -> &str {
    match plan.lanes.get(usize::from(lane)) {
        Some(lane) => &lane.name,
        None => "layer",
    }
}

/// Whether the layer's own work goes into a lane now.
pub(crate) fn layer() -> bool {
    on() && now() >> LAYER & 1 != 0
}

/// What the run begins with: all but those a word has to ask for.
fn all(plan: &Plan) -> u8 {
    plan.lanes.iter().enumerate().filter(|(_, l)| !l.asked).fold(1 << LAYER, |bits, (i, _)| bits | 1 << i)
}

/// `lanes=` of `XIAOHU_AT`: `0`, `1` ([`all`]), or names with `+` between them
/// (`layer`: the layer's own).
fn word(plan: &Plan, value: &str) -> Option<u8> {
    match value {
        "0" => Some(0),
        "1" => Some(all(plan)),
        _ => value.split('+').try_fold(0, |bits, name| {
            if name == "layer" {
                return Some(bits | 1 << LAYER);
            }
            Some(bits | 1 << plan.lanes.iter().position(|l| l.name == name)?)
        }),
    }
}

pub(crate) fn ask(value: &str) -> bool {
    let Some(bits) = plan().and_then(|plan| word(plan, value)) else { return false };
    NOW.store(bits, Relaxed);
    true
}

/// A piece of `lane` went wrong in a way that can only be told afterwards: no
/// more of that lane in this run. The others go on.
pub(crate) fn give_up(lane: u8, why: &str) {
    if add(&GIVEN_UP, lane) {
        tracing::error!("lanes: {} taken off for the rest of the run: {why} ({SWITCH})", name(lane));
    }
}

/// Whether `lane` was not among `lanes` yet.
fn add(lanes: &AtomicU8, lane: u8) -> bool {
    let bit = 1 << (lane & 7);
    lanes.fetch_or(bit, Relaxed) & bit == 0
}

/// A piece of `lane` uses `texture` (its host copy, and how to describe it), first
/// in `program`, which stands in a layout of the graphics queue's own. `taken`: it
/// is taken to one that both queues know around the piece; else no program can
/// read or write it there, and it is left.
pub(crate) fn foreign_layout(lane: u8, program: Option<u32>, texture: (usize, impl FnOnce() -> String), taken: bool) {
    static TOLD: std::sync::Mutex<Vec<(u8, usize)>> = std::sync::Mutex::new(Vec::new());
    COUNTS[7].fetch_add(u64::from(taken), Relaxed);
    let (copy, describe) = texture;
    let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
    if told.len() < 24 && !told.contains(&(lane, copy)) {
        told.push((lane, copy));
        let texture = describe();
        let program = program.map_or("a program not known".to_owned(), |p| format!("{p:08x}"));
        let what = if taken { "taken to one of both queues around the piece" } else { "no program reads it so: left" };
        tracing::info!(
            "lanes: {}: {program} names a texture in a layout of the graphics queue's own, {what}: {texture} (each told \
             once, 24 at most)",
            name(lane)
        );
    }
}

// ---------------------------------------------------------------------------
// Recording.

/// What to do ahead of a dispatch, in the order of the fields.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Before {
    /// The list just told its name: lanes forked and joined ahead of all of it.
    pub(crate) list_forks: u8,
    pub(crate) list_joins: u8,
    /// The piece ends here, unforeseen.
    pub(crate) leave: bool,
    /// The piece ends here as foreseen, and `enter` is the next one.
    pub(crate) ends: bool,
    /// Lanes joined ahead of the dispatch.
    pub(crate) joins: u8,
    /// A piece of this lane begins with the dispatch.
    pub(crate) enter: Option<u8>,
}

/// What to do behind it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct After {
    pub(crate) leave: bool,
    pub(crate) forks: u8,
}

/// Where a title list stands in the plan since its reset.
#[derive(Debug, Default)]
pub(crate) struct Track {
    /// The first program dispatched (0: none yet).
    list: Program,
    /// The plan names the list.
    named: bool,
    seen: Vec<Nth>,
    /// The piece being recorded: its lane, and the place in the lane's pieces.
    piece: Option<(u8, usize)>,
}

impl Track {
    pub(crate) fn reset(&mut self) {
        self.list = 0;
        self.named = false;
        self.seen.clear();
        self.piece = None;
    }

    /// The piece ended, or could not begin.
    pub(crate) fn left(&mut self) {
        self.piece = None;
    }

    /// Whether a copy ends the piece as foreseen.
    pub(crate) fn ends_with_copy(&self) -> bool {
        plan().is_some_and(|plan| self.ends_with_call_in(plan))
    }

    fn ends_with_call_in(&self, plan: &Plan) -> bool {
        self.piece.is_some_and(|(lane, at)| {
            plan.lanes.get(usize::from(lane)).and_then(|l| l.pieces.get(at)).is_some_and(|p| p.end == End::Call)
        })
    }

    /// Ahead of a dispatch of `program` (`None`: not known, or it does not
    /// run): what to do, and what the dispatch is called.
    pub(crate) fn before(&mut self, program: Option<Program>) -> (Before, Option<Nth>) {
        plan().map_or_else(Default::default, |plan| self.before_with(plan, now(), program))
    }

    fn before_with(&mut self, plan: &Plan, on: u8, program: Option<Program>) -> (Before, Option<Nth>) {
        let mut todo = Before::default();
        let Some(program) = program else {
            todo.leave = self.piece.take().is_some();
            return (todo, None);
        };
        if self.list == 0 {
            self.list = program;
            self.named = plan.names(program);
            if self.named {
                todo.list_forks = plan.at(on, |l| &l.forks, program, None);
                todo.list_joins = plan.at(on, |l| &l.joins, program, None);
            }
        }
        if !self.named {
            return (todo, None);
        }
        let n = match self.seen.iter_mut().find(|(p, _)| *p == program) {
            Some((_, n)) => {
                *n = n.saturating_add(1);
                *n
            }
            None => {
                self.seen.push((program, 1));
                1
            }
        };
        let here = (program, n);
        let mut foreseen = false;
        if let Some((lane, at)) = self.piece {
            foreseen = plan.lanes.get(usize::from(lane)).and_then(|l| l.pieces.get(at)).is_some_and(|p| p.end == End::Ahead(here));
            let known = plan.lanes.get(usize::from(lane)).and_then(|l| l.pieces.get(at)).is_some_and(|piece| {
                piece.end != End::Ahead(here)
                    && (piece.end == End::At(here)
                        || piece.programs.as_ref().is_none_or(|named| named.contains(&program)))
            });
            if !known {
                todo.leave = true;
                self.piece = None;
            }
        }
        todo.joins = plan.at(on, |l| &l.joins, self.list, Some(here));
        if self.piece.is_none() {
            self.piece = plan.lanes.iter().enumerate().filter(|(i, _)| on >> i & 1 != 0).find_map(|(i, lane)| {
                let at = lane.pieces.iter().position(|p| p.list == self.list && p.begin == here)?;
                Some((i as u8, at))
            });
            todo.enter = self.piece.map(|(lane, _)| lane);
            // From one piece into the next: the compute queue runs them in order.
            if todo.leave && foreseen && todo.enter.is_some() {
                (todo.leave, todo.ends) = (false, true);
            }
        }
        (todo, Some(here))
    }

    /// Behind the dispatch that [`Track::before`] called `here`.
    pub(crate) fn after(&mut self, here: Nth) -> After {
        plan().map_or_else(Default::default, |plan| self.after_with(plan, now(), here))
    }

    fn after_with(&mut self, plan: &Plan, on: u8, here: Nth) -> After {
        let ends = self.piece.is_some_and(|(lane, at)| {
            plan.lanes.get(usize::from(lane)).and_then(|l| l.pieces.get(at)).is_some_and(|p| p.end == End::At(here))
        });
        if ends {
            self.piece = None;
        }
        After { leave: ends, forks: plan.at(on, |l| &l.forks, self.list, Some(here)) }
    }
}

/// What a host list is told of the lanes at its recording. The bits are places
/// ahead of it.
#[derive(Debug, Default)]
pub(crate) struct Tag {
    /// The lane it is a piece of, plus one; 0: none.
    lane: AtomicU8,
    forks: AtomicU8,
    joins: AtomicU8,
    /// Of a piece: the program it runs now (0: none yet), and for each texture it
    /// names the one that did first. Only for the log.
    program: AtomicU32,
    users: std::sync::Mutex<Vec<(usize, Program)>>,
}

impl Tag {
    pub(crate) fn clear(&self) {
        for bits in [&self.lane, &self.forks, &self.joins] {
            bits.store(0, Relaxed);
        }
        if self.program.swap(0, Relaxed) != 0 {
            self.users.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
    }

    /// The list goes on with the piece of the list `before` it, if that is one.
    pub(crate) fn go_on(&self, before: &Tag) {
        self.set_lane(before.lane());
        self.program.store(before.program.load(Relaxed), Relaxed);
    }

    /// A piece runs `program` next.
    pub(crate) fn runs(&self, program: Program) {
        if self.lane().is_some() {
            self.program.store(program, Relaxed);
        }
    }

    /// The list names the texture at `copy`.
    #[inline]
    pub(crate) fn uses(&self, copy: usize) {
        let program = self.program.load(Relaxed);
        if program != 0 {
            let mut users = self.users.lock().unwrap_or_else(|e| e.into_inner());
            if !users.iter().any(|(c, _)| *c == copy) {
                users.push((copy, program));
            }
        }
    }

    pub(crate) fn user(&self, copy: usize) -> Option<Program> {
        let users = self.users.lock().unwrap_or_else(|e| e.into_inner());
        users.iter().find(|(c, _)| *c == copy).map(|(_, program)| *program)
    }

    pub(crate) fn lane(&self) -> Option<u8> {
        self.lane.load(Relaxed).checked_sub(1)
    }

    pub(crate) fn set_lane(&self, lane: Option<u8>) {
        self.lane.store(lane.map_or(0, |lane| lane + 1), Relaxed);
    }

    pub(crate) fn fork(&self, lanes: u8) {
        self.forks.fetch_or(lanes, Relaxed);
    }

    pub(crate) fn join(&self, lanes: u8) {
        self.joins.fetch_or(lanes, Relaxed);
    }

    /// The forks and joins ahead of it, for [`Node::carry`].
    pub(crate) fn places(&self, ahead: &mut [u8; 2]) {
        ahead[0] |= self.forks.load(Relaxed);
        ahead[1] |= self.joins.load(Relaxed);
    }
}

// ---------------------------------------------------------------------------
// Submission.

/// A host list on its way to the queues, in the order the title gave.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Node {
    /// The run (place in the submission) whose doing it is; `None`: the layer's
    /// for all of it, which everything is taken to need.
    pub(crate) run: Option<usize>,
    /// It is of the compute type.
    pub(crate) compute: bool,
    pub(crate) lane: u8,
    pub(crate) forks: u8,
    pub(crate) joins: u8,
    /// It may outlast the submission: its planned join need not be in it.
    stays: bool,
}

impl Node {
    pub(crate) fn of(run: usize, compute: bool, tag: &Tag) -> Node {
        Node { run: Some(run), compute, lane: tag.lane().unwrap_or(LAYER), ..Node::default() }
    }

    /// Work of the layer's on the graphics queue for the run `run` alone, or for
    /// more than one (`None`).
    pub(crate) fn for_run(run: Option<usize>) -> Node {
        Node { run, lane: LAYER, ..Node::default() }
    }

    /// With the forks and joins told since the last list that is sent: a run may
    /// be left out, or have a list of the layer's ahead of its own.
    pub(crate) fn carry(mut self, ahead: &mut [u8; 2]) -> Node {
        let [forks, joins] = std::mem::take(ahead);
        self.forks |= forks;
        self.joins |= joins;
        self
    }
}

/// For each node, of the nodes of the other queue the one it has to run behind,
/// plus one. 0: for a graphics node none, for a compute node all that the
/// graphics queue was given ahead of the submission's lists.
///
/// `conflict(a, b)` of two runs: one writes what the other touches. Each queue
/// runs its nodes in order, so being behind one is being behind all before it.
/// `planned`: the lanes with a join in the plan. Where a piece of one has none
/// behind it here (another scene, a submission cut elsewhere), what the plan
/// says of it does not hold, and it is joined where it ends; one an earlier
/// submission left open ahead of the first graphics list here.
fn arrange(nodes: &[Node], planned: u8, mut conflict: impl FnMut(usize, usize) -> bool) -> Vec<usize> {
    let mut meets = |a: &Node, b: &Node| match (a.run, b.run) {
        // (A list and what is sent ahead of it for it alone are one run.)
        (Some(a), Some(b)) => a == b || conflict(a, b),
        _ => true,
    };
    // Per lane, the graphics nodes ahead of its fork.
    let mut forks: [Option<usize>; 8] = [None; 8];
    let mut last_graphics = 0;
    // Per lane, up to where its joins so far hold: for the pieces ahead of them.
    let mut joined = [0usize; 8];
    // Per node, the joins from it on.
    let mut to_come = vec![0u8; nodes.len() + 1];
    for (i, node) in nodes.iter().enumerate().rev() {
        to_come[i] = to_come[i + 1] | node.joins;
    }
    // The furthest node of the other queue each queue is behind so far.
    let (mut graphics_behind, mut compute_behind) = (0, 0);
    let mut behind = Vec::with_capacity(nodes.len());
    for (i, node) in nodes.iter().enumerate() {
        for (lane, (fork, join)) in forks.iter_mut().zip(&mut joined).enumerate() {
            // (A join ends what its fork was for: a piece behind it needs its own.)
            if node.joins >> lane & 1 != 0 {
                *join = i;
                *fork = None;
            }
            if node.forks >> lane & 1 != 0 {
                *fork = Some(last_graphics);
            }
        }
        let lane = usize::from(node.lane & 7);
        if node.compute && !node.stays && planned >> lane & 1 != 0 && to_come[i + 1] >> lane & 1 == 0 {
            joined[lane] = i + 1;
            missed(node.lane);
        }
        let of = if node.compute { &mut compute_behind } else { &mut graphics_behind };
        let mut need = *of;
        if node.compute {
            need = need.max(forks[usize::from(node.lane & 7)].unwrap_or(last_graphics));
        }
        // From the newest back: the first that matters covers the rest.
        for j in (need..i).rev() {
            let other = &nodes[j];
            if other.compute == node.compute {
                continue;
            }
            let ends = !node.compute && j < joined[usize::from(other.lane & 7)];
            if ends || meets(other, node) {
                need = j + 1;
                break;
            }
        }
        *of = need;
        behind.push(need);
        if !node.compute {
            last_graphics = i + 1;
        }
    }
    behind
}

/// The way of a submission's lists with pieces of lanes among them.
#[derive(Debug)]
pub(crate) struct Route<L> {
    /// In the order they go: the title's, but for pieces of a `late` lane.
    nodes: Vec<Node>,
    behind: Vec<usize>,
    /// The fence value behind so many nodes (0: none yet); the first place is
    /// that of what was sent ahead of the submission's lists.
    marks: Vec<u64>,
    /// Where a value is needed.
    marked: Vec<bool>,
    /// The next node to go.
    next: usize,
    /// How many nodes at the front are lanes an earlier submission left open.
    open: usize,
    /// Something was sent.
    begun: bool,
    /// So many lists of the submission were given to [`Route::send`]; the places
    /// among them of late pieces, and those lists until their turn comes.
    given: usize,
    late: std::ops::Range<usize>,
    put_off: Vec<usize>,
    kept: Vec<L>,
    /// The lanes that may stay open behind this submission.
    over: u8,
    /// The graphics queue was told to be behind the pieces among so many nodes.
    joined: usize,
}

/// A lane whose submission ended without a wait for it: the compute queue's
/// value behind its last piece.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Open {
    pub(crate) lane: u8,
    pub(crate) value: u64,
}

/// The lanes taken now that may outlast their submission.
pub(crate) fn over() -> u8 {
    plan().map_or(0, |plan| plan.over() & now())
}

/// Of those, the ones that go behind the other lanes of their submission.
pub(crate) fn late() -> u8 {
    plan().map_or(0, |plan| plan.bits(|l| l.over && l.late) & now())
}

/// Whether `lane` may outlast its submission by the plan, taken now or not.
pub(crate) fn planned_over(lane: u8) -> bool {
    plan().is_some_and(|plan| plan.over() >> (lane & 7) & 1 != 0)
}

/// Puts the pieces of the lanes `late` behind the last other piece: the places
/// they had, none if they must stay (they share something with a list they would
/// pass, a fork or a join stands at them, or one for their lane at a list they
/// would pass). They now stand right ahead of place `end`, the second given back.
fn put_off(nodes: &mut Vec<Node>, late: u8, mut conflict: impl FnMut(usize, usize) -> bool) -> (Vec<usize>, usize) {
    let is_late = |n: &Node| n.compute && late >> (n.lane & 7) & 1 != 0;
    let none = (Vec::new(), 0);
    let Some(last) = nodes.iter().rposition(|n| n.compute && !is_late(n)) else { return none };
    let places: Vec<usize> = (0..last).filter(|&i| is_late(&nodes[i])).collect();
    let stays = places.iter().any(|&i| {
        let node = nodes[i];
        (node.forks | node.joins) != 0
            || nodes[i + 1..=last].iter().any(|n| (n.forks | n.joins) >> (node.lane & 7) & 1 != 0)
            || nodes[i + 1..=last].iter().filter(|n| !is_late(n)).any(|n| match (node.run, n.run) {
                (Some(a), Some(b)) => a == b || conflict(a, b),
                _ => true,
            })
    });
    if stays || places.is_empty() {
        return none;
    }
    let pieces: Vec<Node> = places.iter().map(|&i| nodes[i]).collect();
    for &i in places.iter().rev() {
        nodes.remove(i);
    }
    let end = last + 1;
    nodes.splice(end - pieces.len()..end - pieces.len(), pieces);
    (places, end)
}

/// What the route asks of the host's queues.
pub(crate) trait Queues<L> {
    fn send(&mut self, compute: bool, lists: &[L]);
    /// The value of the queue's fence behind all it was sent.
    fn signal(&mut self, compute: bool) -> u64;
    /// `compute`'s queue goes behind `value` of the other's fence.
    fn wait(&mut self, compute: bool, value: u64);
}

impl<L: Clone> Route<L> {
    /// `None`: no piece among `nodes`, and none `open` from an earlier
    /// submission: `conflict` is asked about those as the runs `first_open` and up.
    /// `over`: the lanes that may stay open behind this one; `late` of them go
    /// behind the others.
    pub(crate) fn of(
        mut nodes: Vec<Node>,
        open: &[Open],
        first_open: usize,
        over: u8,
        late: u8,
        mut conflict: impl FnMut(usize, usize) -> bool,
    ) -> Option<Route<L>> {
        if open.is_empty() && !nodes.iter().any(|n| n.compute) {
            return None;
        }
        let (put_off, end) = put_off(&mut nodes, late & over, &mut conflict);
        let late = open.len() + end - put_off.len()..open.len() + end;
        let ahead = |(i, o): (usize, &Open)| Node {
            run: Some(first_open + i),
            compute: true,
            lane: o.lane,
            ..Node::default()
        };
        nodes.splice(0..0, open.iter().enumerate().map(ahead));
        for node in nodes[open.len()..].iter_mut().filter(|n| n.compute) {
            node.stays = over >> (node.lane & 7) & 1 != 0;
        }
        let behind = arrange(&nodes, plan().map_or(0, Plan::joined), conflict);
        let mut marks = vec![0; nodes.len() + 1];
        let mut marked = vec![false; nodes.len() + 1];
        for (mark, o) in marks[1..].iter_mut().zip(open) {
            *mark = o.value;
        }
        for (i, (node, &need)) in nodes.iter().zip(&behind).enumerate().skip(open.len()) {
            if node.compute {
                marked[need] = true;
                marked[i + 1] = true;
            }
        }
        count(&nodes, &behind, open.len());
        Some(Route {
            nodes,
            behind,
            marks,
            marked,
            next: open.len(),
            open: open.len(),
            begun: false,
            given: 0,
            late,
            put_off,
            kept: Vec::new(),
            over,
            joined: 0,
        })
    }

    /// The next `lists` of the submission go to their queues.
    pub(crate) fn send(&mut self, lists: &[L], queues: &mut impl Queues<L>) {
        if !std::mem::replace(&mut self.begun, true) && self.marked[0] {
            self.marks[0] = queues.signal(false);
        }
        let mut rest = lists;
        while !rest.is_empty() {
            if self.put_off.contains(&self.given) {
                self.kept.push(rest[0].clone());
                self.given += 1;
                rest = &rest[1..];
                continue;
            }
            let most = self.put_off.iter().find(|&&p| p > self.given).map_or(rest.len(), |p| rest.len().min(p - self.given));
            let sent = self.send_next(&rest[..most], queues);
            self.given += sent;
            rest = &rest[sent..];
            if self.next == self.late.start && !self.kept.is_empty() {
                for list in std::mem::take(&mut self.kept) {
                    self.send_next(&[list], queues);
                }
            }
        }
    }

    /// As many of `lists` as go on with nothing between: how many.
    fn send_next(&mut self, lists: &[L], queues: &mut impl Queues<L>) -> usize {
        let first = self.next;
        let Some(node) = self.nodes.get(first).copied() else {
            // (Not reached: there is a node for every list.)
            self.join_to(self.nodes.len(), queues);
            queues.send(false, lists);
            return lists.len();
        };
        let need = self.behind[first];
        if !node.compute {
            self.join_to(need, queues);
        } else if self.marks[need] != 0 {
            queues.wait(true, self.marks[need]);
        }
        let mut to = 1;
        while !node.compute
            && to < lists.len()
            && !self.marked[first + to]
            && self.nodes.get(first + to).is_some_and(|n| !n.compute)
            && self.behind[first + to] == need
        {
            to += 1;
        }
        queues.send(node.compute, &lists[..to]);
        if self.marked[first + to] {
            self.marks[first + to] = queues.signal(node.compute);
        }
        self.next = first + to;
        to
    }

    /// The graphics queue goes behind the pieces among the first `to` nodes.
    fn join_to(&mut self, to: usize, queues: &mut impl Queues<L>) {
        let last = (self.joined..to).rev().find(|&i| self.nodes[i].compute && self.marks[i + 1] != 0);
        self.joined = self.joined.max(to);
        if let Some(i) = last {
            queues.wait(false, self.marks[i + 1]);
        }
    }

    /// The graphics queue goes behind every piece sent so far but those of lanes
    /// that may outlast their submission. `end`: the submission ends, and those an
    /// earlier one left open end with it.
    ///
    /// At a value another queue waits for they need not be joined: the title's
    /// compute runs behind them on their own queue, and what the title is told on
    /// the CPU comes when they have landed (`crate::host`).
    pub(crate) fn join(&mut self, end: bool, queues: &mut impl Queues<L>) {
        let stays = |i: usize, n: &Node| (i < self.open && !end) || (i >= self.open && self.over >> (n.lane & 7) & 1 != 0);
        let sent = self.next.min(self.nodes.len());
        let last = (0..sent).rev().find(|&i| self.nodes[i].compute && !stays(i, &self.nodes[i]));
        self.join_to(last.map_or(0, |i| i + 1), queues);
    }

    /// At the submission's end, the pieces the graphics queue was not told to wait
    /// for, by lane: the runs with the value behind the last of them.
    pub(crate) fn left(&self) -> Vec<(Open, Vec<usize>)> {
        let mut left: Vec<(Open, Vec<usize>)> = Vec::new();
        for i in self.joined.max(self.open)..self.nodes.len() {
            let (node, value) = (&self.nodes[i], self.marks[i + 1]);
            let (true, Some(run)) = (node.compute && value != 0, node.run) else { continue };
            match left.iter_mut().find(|(o, _)| o.lane == node.lane) {
                Some((open, runs)) => {
                    open.value = value;
                    runs.push(run);
                }
                None => left.push((Open { lane: node.lane, value }, vec![run])),
            }
        }
        // As the queue runs them: being behind one is being behind those before it.
        left.sort_by_key(|(open, _)| open.value);
        left
    }
}

// ---------------------------------------------------------------------------
// What came of it.

/// Pieces sent; of them those with nothing beside them; graphics lists between
/// a piece's fork and the wait for it; pieces ended ahead of their end; pairs of
/// a piece and a list beside it that both name memory the card owns; lanes left
/// open by an earlier submission; graphics lists ahead of the first wait for them;
/// textures taken to a layout of both queues around a piece.
static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
static MISSED: AtomicU64 = AtomicU64::new(0);

fn count(nodes: &[Node], behind: &[usize], open: usize) {
    if open > 0 {
        let until = (open..nodes.len()).find(|&j| !nodes[j].compute && behind[j] > 0).unwrap_or(nodes.len());
        COUNTS[5].fetch_add(open as u64, Relaxed);
        COUNTS[6].fetch_add((until - open) as u64, Relaxed);
    }
    for (i, _) in nodes.iter().enumerate().skip(open).filter(|(_, n)| n.compute) {
        let until = (i + 1..nodes.len()).find(|&j| !nodes[j].compute && behind[j] > i).unwrap_or(nodes.len());
        let beside = nodes[behind[i]..until].iter().filter(|n| !n.compute).count() as u64;
        COUNTS[0].fetch_add(1, Relaxed);
        COUNTS[1].fetch_add(u64::from(beside == 0), Relaxed);
        COUNTS[2].fetch_add(beside, Relaxed);
    }
}

/// A piece without its planned join behind it in its submission.
fn missed(lane: u8) {
    let n = MISSED.fetch_add(1, Relaxed) + 1;
    if n.is_power_of_two() {
        tracing::info!(
            "lanes: {}: a piece whose planned join is not in its submission is waited for at once; of all lanes since the start: {n}",
            name(lane)
        );
    }
}

/// A piece and a graphics list that nothing seen orders both name memory the card
/// owns, read or written: not told apart, the plan answers for it.
pub(crate) fn shares() {
    COUNTS[4].fetch_add(1, Relaxed);
}

/// A piece ended ahead of the plan's end, for `why`.
pub(crate) fn cut_short(why: &'static str) {
    static TOLD: AtomicU64 = AtomicU64::new(0);
    COUNTS[3].fetch_add(1, Relaxed);
    if TOLD.fetch_add(1, Relaxed) < 16 {
        tracing::info!("lanes: a piece ends ahead of its end: {why} (told 16 times at most)");
    }
}

pub(crate) fn line(frames: usize) -> Option<String> {
    if !on() || frames == 0 {
        return None;
    }
    let [pieces, alone, beside, short, shared, open, passed, foreign] = COUNTS.each_ref().map(|n| n.swap(0, Relaxed) as f64 / frames as f64);
    Some(format!(
        "lanes: per frame over {frames} frames ({SWITCH}, taken {:#04x}): pieces on the compute queue {pieces:.2}, of \
         them with nothing beside them {alone:.2}; graphics lists beside a piece {beside:.2}; pieces cut short {short:.2}; \
         pairs of the two that both name memory the card owns {shared:.2}; lanes open into the next submission \
         {open:.2}, its lists ahead of the first wait for one {passed:.2}; textures taken to a layout of both queues \
         {foreign:.2}",
        now()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAN: &str = "
        lane one // a word
        fork aaaaaaaa 00000002#1
        piece aaaaaaaa 00000003#2 .. 00000005#1 only 00000004
        join bbbbbbbb
        lane two
        fork bbbbbbbb
        piece bbbbbbbb bbbbbbbb#1 .. end any
        join aaaaaaaa 00000006#1
    ";

    #[test]
    fn a_plan_is_read_and_a_line_that_says_nothing_refuses_it() {
        let plan = Plan::read(PLAN).expect("a plan");
        assert_eq!(plan.lanes.len(), 2);
        assert_eq!(plan.lanes[0].forks, [Place { list: 0xaaaa_aaaa, at: Some((2, 1)) }]);
        assert_eq!(plan.lanes[0].pieces[0].programs, Some(vec![4]));
        assert_eq!([plan.lanes[0].pieces[0].end, plan.lanes[1].pieces[0].end], [End::At((5, 1)), End::List]);
        let ends = "lane a\nover\npiece aaaaaaaa 00000001#1 .. ^00000002#1 any\npiece aaaaaaaa 00000003#1 .. call any";
        let ends = Plan::read(ends).expect("a plan");
        assert_eq!([ends.lanes[0].pieces[0].end, ends.lanes[0].pieces[1].end], [End::Ahead((2, 1)), End::Call]);
        assert_eq!((ends.over(), plan.over()), (1, 0));
        // Into the next piece without a join; where none begins there, with one.
        let next = "lane a\npiece aaaaaaaa 00000001#1 .. ^00000002#1 any\nlane b\npiece aaaaaaaa 00000002#1 .. end any";
        let next = Plan::read(next).expect("a plan");
        for (on, leave, ends, enter) in [(3, false, true, Some(1)), (1, true, false, None)] {
            let mut track = Track::default();
            let first = |track: &mut Track, p| track.before_with(&next, on, Some(p)).0;
            first(&mut track, 0xaaaa_aaaa);
            assert_eq!(first(&mut track, 1).enter, Some(0));
            assert_eq!(first(&mut track, 7), Before::default());
            assert_eq!(first(&mut track, 2), Before { leave, ends, enter, ..Before::default() });
        }
        // An end that was not foreseen is one, whatever begins there.
        let next = "lane a\npiece aaaaaaaa 00000001#1 .. 00000003#1 only 00000007\nlane b\npiece aaaaaaaa 00000002#1 .. end any";
        let next = Plan::read(next).expect("a plan");
        let mut track = Track::default();
        for p in [0xaaaa_aaaa, 1, 7] {
            track.before_with(&next, 3, Some(p));
        }
        let here = track.before_with(&next, 3, Some(2)).0;
        assert_eq!(here, Before { leave: true, enter: Some(1), ..Before::default() });
        for bad in [
            "piece aaaaaaaa",
            "lane a\npiece aaaaaaaa 1#1 .. end any",
            "lane a\nfork aaaaaaaa bbbbbbbb#0",
            "lane a\njoin aaaaaaaa bbbbbbbb",
            "lane a\nstop",
            "lane a b",
        ] {
            assert!(Plan::read(bad).is_err(), "{bad}");
        }
        let built_in = Plan::read(BUILT_IN).expect("the built-in plan");
        assert_eq!(built_in.lanes[0].pieces[0].programs.as_ref().map(Vec::len), Some(17));
        assert_eq!((plan.joined(), built_in.joined()), (3, 0b11_1111));
        // With water in sight and without, the same pieces of the same list.
        for lane in &built_in.lanes[1..3] {
            let [water, none] = &lane.pieces[..] else { panic!("two names of one list: {lane:?}") };
            assert_eq!((water.list, none.list), (0xa929_1095, 0x1426_4103));
            assert_eq!(Piece { list: water.list, ..none.clone() }, *water);
        }
        assert_eq!([word(&built_in, "1"), word(&built_in, "cachea+sun")], [Some(0xbb), Some(5)]);
        // Whichever of its programs the ray tracing geometry begins with, it is behind
        // the strands; the first surface list is behind the skinning.
        for first in [0xf168_7692, 0x3cf3_9f44, 0x72f5_52f4, 0xe309_70f1] {
            assert_eq!(built_in.at(u8::MAX, |l| &l.joins, first, None), 0b11_1000, "{first:08x}");
        }
        assert_eq!(built_in.at(u8::MAX, |l| &l.joins, 0x9146_291b, None), 0b1000);
        assert_eq!((built_in.over(), built_in.bits(|l| l.late)), (0b11_1000, 0b10_0000));
        assert_eq!([word(&plan, "0"), word(&plan, "two"), word(&plan, "one+layer")], [Some(0), Some(2), Some(0x81)]);
        assert_eq!(word(&plan, "three"), None);
        assert!(Plan::read(&"lane a\n".repeat(MOST + 1)).is_err());
    }

    /// What a list of these programs does: `(`, `)`: a piece begins ahead of,
    /// ends behind a program; `!`: it ends ahead of it; `f`, `j`: a fork
    /// behind, a join ahead of it; `F`, `J`: ahead of the list.
    fn told(on: u8, programs: &[u32]) -> String {
        let plan = Plan::read(PLAN).expect("a plan");
        let mut track = Track::default();
        let mut said = String::new();
        for &p in programs {
            let (b, here) = track.before_with(&plan, on, (p != 0).then_some(p));
            let marks = [
                (b.list_forks != 0, 'F'),
                (b.list_joins != 0, 'J'),
                (b.leave, '!'),
                (b.joins != 0, 'j'),
                (b.enter.is_some(), '('),
            ];
            said.extend(marks.iter().filter(|(yes, _)| *yes).map(|(_, c)| *c));
            said.push(char::from_digit(p & 0xf, 16).unwrap_or('?'));
            let a = here.map(|h| track.after_with(&plan, on, h)).unwrap_or_default();
            said.extend([(a.leave, ')'), (a.forks != 0, 'f')].iter().filter(|(yes, _)| *yes).map(|(_, c)| *c));
        }
        said
    }

    #[test]
    fn a_list_is_followed_from_its_first_program() {
        const A: u32 = 0xaaaa_aaaa;
        const B: u32 = 0xbbbb_bbbb;
        assert_eq!(told(3, &[A, 2, 3, 4, 3, 4, 5, 6]), "a2f34(345)j6");
        assert_eq!(told(3, &[A, 3, 3, 9, 5]), "a3(3!95", "a program the piece does not name");
        assert_eq!(told(3, &[A, 3, 3, 0, 5]), "a3(3!05", "one that does not run");
        assert_eq!(told(3, &[B, 9, B]), "FJ(b9b", "to the list's end");
        assert_eq!(told(0, &[A, 2, 3, 3, 4, 5, 6]), "a233456", "taken off");
        assert_eq!(told(3, &[7, A, 3, 3]), "7a33", "another list");
    }

    fn random(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    /// Two queues that note what the route sends and waits for.
    #[derive(Default)]
    struct Model {
        /// Per queue, in order: a list, or a wait for so many steps of the
        /// other queue.
        sent: [Vec<Result<usize, usize>>; 2],
        /// Behind how many steps of its queue each value stands.
        signals: [Vec<usize>; 2],
        calls: usize,
    }

    impl Queues<usize> for Model {
        fn send(&mut self, compute: bool, lists: &[usize]) {
            self.calls += 1;
            self.sent[usize::from(compute)].extend(lists.iter().map(|&l| Ok(l)));
        }

        fn signal(&mut self, compute: bool) -> u64 {
            let q = usize::from(compute);
            self.signals[q].push(self.sent[q].len());
            self.signals[q].len() as u64
        }

        fn wait(&mut self, compute: bool, value: u64) {
            let steps = self.signals[usize::from(!compute)][value as usize - 1];
            self.sent[usize::from(compute)].push(Err(steps));
        }
    }

    impl Model {
        /// Which lists have run whenever `list` begins.
        fn before(&self, list: usize) -> std::collections::BTreeSet<usize> {
            let mut done = std::collections::BTreeSet::new();
            let q = usize::from(self.sent[1].contains(&Ok(list)));
            let at = self.sent[q].iter().position(|s| *s == Ok(list)).expect("a list that was sent");
            let mut open = vec![(q, at)];
            let mut reached = [0; 2];
            while let Some((q, to)) = open.pop() {
                for i in reached[q]..to {
                    match self.sent[q][i] {
                        Ok(l) => {
                            done.insert(l);
                        }
                        Err(steps) => open.push((1 - q, steps)),
                    }
                }
                reached[q] = reached[q].max(to);
            }
            done
        }
    }

    /// Lists that read and write a few things at random go their way: how many
    /// pairs that touch the same, one writing, are left without an order.
    /// `blind`: a planted fault, a thing the check does not see.
    fn unordered(seed: &mut u64, blind: Option<u32>) -> usize {
        let n = 2 + (random(seed) % 14) as usize;
        let few = |seed: &mut u64| (random(seed) & random(seed) & random(seed)) as u32 & 0xff;
        let uses: Vec<[u32; 2]> = (0..n).map(|_| [few(seed), few(seed)]).collect();
        let meets = |a: usize, b: usize, seen: u32| {
            ((uses[a][1] & (uses[b][0] | uses[b][1])) | (uses[b][1] & uses[a][0])) & seen != 0
        };
        let nodes: Vec<Node> = (0..n)
            .map(|i| Node {
                run: Some(i),
                compute: random(seed).is_multiple_of(3),
                lane: (random(seed) % 2) as u8,
                forks: if random(seed).is_multiple_of(4) { (random(seed) % 4) as u8 } else { 0 },
                ..Node::default()
            })
            .collect();
        let seen = !blind.map_or(0, |b| 1 << b);
        let Some(mut route) = Route::of(nodes, &[], n, 0, 0, |a, b| meets(a, b, seen)) else { return 0 };
        let mut model = Model::default();
        let lists: Vec<usize> = (0..n).collect();
        // In calls of any length, as the scopes cut them.
        let mut rest = &lists[..];
        while !rest.is_empty() {
            let (now, then) = rest.split_at(1 + random(seed) as usize % rest.len());
            route.send(now, &mut model);
            rest = then;
        }
        route.join(true, &mut model);
        model.send(false, &[n]);
        assert_eq!(model.before(n).len(), n, "everything has run at the submission's end");
        (0..n)
            .flat_map(|b| (0..b).map(move |a| (a, b)))
            .filter(|&(a, b)| meets(a, b, u32::MAX) && !model.before(b).contains(&a))
            .count()
    }

    #[test]
    fn whatever_the_lists_share_keeps_the_titles_order() {
        let mut seed = 0x9e37_79b9_7f4a_7c15;
        assert_eq!((0..4000).map(|_| unordered(&mut seed, None)).sum::<usize>(), 0);
        // The test can tell: with a thing the check is blind for, some pair races.
        assert!((0..4000).map(|_| unordered(&mut seed, Some(3))).sum::<usize>() > 0);
    }

    /// Two submissions one behind the other, where lanes may outlast the first and
    /// go behind the others: as [`unordered`], with how many lanes stayed open and
    /// how many pieces were put off.
    fn unordered_across(seed: &mut u64, blind: Option<u32>) -> [usize; 3] {
        let first = 2 + (random(seed) % 12) as usize;
        let n = first + 1 + (random(seed) % 8) as usize;
        let few = |seed: &mut u64| (random(seed) & random(seed) & random(seed)) as u32 & 0xff;
        let uses: Vec<[u32; 2]> = (0..n).map(|_| [few(seed), few(seed)]).collect();
        let meets = |a: usize, b: usize, seen: u32| {
            ((uses[a][1] & (uses[b][0] | uses[b][1])) | (uses[b][1] & uses[a][0])) & seen != 0
        };
        let seen = !blind.map_or(0, |b| 1 << b);
        let nodes = |seed: &mut u64, n: usize| -> Vec<Node> {
            (0..n)
                .map(|i| Node {
                    run: Some(i),
                    compute: random(seed).is_multiple_of(3),
                    lane: (random(seed) % 3) as u8,
                    forks: 0,
                    joins: if random(seed).is_multiple_of(9) { (random(seed) % 8) as u8 } else { 0 },
                    stays: false,
                })
                .collect()
        };
        let mut model = Model::default();
        let give = |route: Option<Route<usize>>, model: &mut Model, seed: &mut u64, lists: Vec<usize>| {
            let Some(mut route) = route else {
                model.send(false, &lists);
                return (Vec::new(), 0);
            };
            let mut rest = &lists[..];
            while !rest.is_empty() {
                let (now, then) = rest.split_at(1 + random(seed) as usize % rest.len());
                route.send(now, model);
                rest = then;
                if random(seed).is_multiple_of(3) {
                    route.join(false, model);
                }
            }
            route.join(true, model);
            assert!(route.kept.is_empty());
            (route.left(), route.put_off.len())
        };
        let (over, late) = (0b110, 0b100);
        let route = Route::of(nodes(seed, first), &[], first, over, late, |a, b| meets(a, b, seen));
        let (left, put_off) = give(route, &mut model, seed, (0..first).collect());
        let open: Vec<Open> = left.iter().map(|(o, _)| *o).collect();
        let second = n - first;
        let route = Route::of(nodes(seed, second), &open, second, over, late, |a, b| {
            if a < second {
                return meets(first + a, first + b, seen);
            }
            left[a - second].1.iter().any(|&run| meets(run, first + b, seen))
        });
        // What the second leaves open is ended by a third that names nothing.
        let (last, _) = give(route, &mut model, seed, (first..n).collect());
        let open: Vec<Open> = last.iter().map(|(o, _)| *o).collect();
        let stayed = left.len();
        give(Route::of(Vec::new(), &open, 0, over, late, |_, _| false), &mut model, seed, Vec::new());
        model.send(false, &[n]);
        assert_eq!(model.before(n).len(), n, "everything has run when the next submission has ended");
        let pairs = (0..n).flat_map(|b| (0..b).map(move |a| (a, b)));
        [pairs.filter(|&(a, b)| meets(a, b, u32::MAX) && !model.before(b).contains(&a)).count(), stayed, put_off]
    }

    #[test]
    fn a_lane_that_outlasts_its_submission_keeps_the_titles_order() {
        let mut seed = 0x2545_f491_4f6c_dd1d;
        let mut all = |blind| {
            (0..6000).fold([0; 3], |sum: [usize; 3], _| {
                let one = unordered_across(&mut seed, blind);
                std::array::from_fn(|i| sum[i] + one[i])
            })
        };
        let [races, stayed, put_off] = all(None);
        assert_eq!(races, 0);
        assert!(stayed > 500 && put_off > 100, "{stayed} lanes stayed open, {put_off} pieces were put off");
        assert!(all(Some(3))[0] > 0, "a planted fault is seen");
    }

    #[test]
    fn a_late_piece_does_not_pass_its_own_join() {
        let of = |joins: u8, forks: u8| {
            // The late piece, graphics, the other lane's piece.
            let node = |run, compute, lane| Node { run: Some(run), compute, lane, ..Node::default() };
            let mut nodes = vec![node(0, true, 2), node(1, false, 0), node(2, true, 1)];
            (nodes[1].joins, nodes[1].forks) = (joins, forks);
            let places = put_off(&mut nodes, 0b100, |_, _| false);
            (places, nodes.iter().map(|n| n.run.unwrap()).collect::<Vec<_>>())
        };
        assert_eq!(of(0, 0), ((vec![0], 3), vec![1, 2, 0]));
        assert_eq!(of(0b010, 0b010), ((vec![0], 3), vec![1, 2, 0]), "another lane's");
        for (joins, forks) in [(0b100, 0), (0, 0b100)] {
            assert_eq!(of(joins, forks), ((vec![], 0), vec![0, 1, 2]));
        }
    }

    fn nodes(kinds: &str) -> Vec<Node> {
        let node = |(i, k)| Node { run: Some(i), compute: k == 'c', ..Node::default() };
        kinds.chars().enumerate().map(node).collect()
    }

    #[test]
    fn a_piece_runs_beside_what_follows_until_something_needs_it() {
        // Graphics, the piece, two that share nothing, the one that reads it, one more.
        let lists = nodes("gcgggg");
        let reads = |a: usize, b: usize| (a.min(b), a.max(b)) == (1, 4);
        assert_eq!(arrange(&lists, 0, reads), [0, 1, 0, 0, 2, 2]);
        // The plan's join comes first.
        let mut joined = lists.clone();
        joined[3] = joined[3].carry(&mut [0, 1]);
        assert_eq!(arrange(&joined, 0, reads), [0, 1, 0, 2, 2, 2]);
        // A join the plan has and the submission has not: at once.
        assert_eq!(arrange(&lists, 1, reads), [0, 1, 2, 2, 2, 2]);
        assert_eq!(arrange(&joined, 1, reads), [0, 1, 0, 2, 2, 2]);
        // Two pieces of one lane, a fork ahead of all and a join between them: the
        // second starts behind what came before it, and the join is not for it.
        let mut twice = nodes("gcggcg");
        twice[0].forks = 1;
        assert_eq!(arrange(&twice, 0, |_, _| false), [0; 6]);
        twice[3].joins = 1;
        assert_eq!(arrange(&twice, 0, |_, _| false), [0, 0, 0, 2, 4, 2]);
        // Unless its lane may outlast the submission.
        let mut over = lists.clone();
        over[1].stays = true;
        assert_eq!(arrange(&over, 1, reads), [0, 1, 0, 0, 2, 2]);
        // Its fork ahead of the first list, unless that one makes what it reads.
        let mut forked = lists.clone();
        forked[0].forks = 1;
        assert_eq!(arrange(&forked, 0, reads)[1], 0);
        assert_eq!(arrange(&forked, 0, |a, b| a + b == 1)[1], 1);
        // The layer's own list for the whole submission needs all, and all need it.
        let mut own = lists.clone();
        own[2].run = None;
        assert_eq!(arrange(&own, 0, |_, _| false), [0, 1, 2, 2, 2, 2]);
        // What is sent ahead of a piece for it alone comes before it.
        let mut fed = lists.clone();
        (fed[0].run, fed[0].forks) = (Some(1), 1);
        assert_eq!(arrange(&fed, 0, |_, _| false)[1], 1);

        let mut route = Route::of(lists, &[], 6, 0, 0, reads).expect("a piece");
        let mut model = Model::default();
        route.send(&[0, 1, 2, 3, 4, 5], &mut model);
        route.join(true, &mut model);
        assert_eq!(model.calls, 4, "one call for each stretch with nothing between");
        assert_eq!(model.before(3), [0, 2].into());
        assert_eq!(model.before(4), [0, 1, 2, 3].into());
        assert!(Route::<usize>::of(nodes("gg"), &[], 2, 0, 0, |_, _| true).is_none());
    }

    #[test]
    fn one_lanes_fault_takes_no_other() {
        let plan = Plan::read(BUILT_IN).expect("the built-in plan");
        let given_up = AtomicU8::new(0);
        assert!(add(&given_up, 0) && !add(&given_up, 0), "told once");
        assert_eq!(all(&plan) & !given_up.load(Relaxed), all(&plan) & !1);
        assert!(add(&given_up, LAYER));
        assert_eq!(all(&plan) & !given_up.load(Relaxed), all(&plan) & 0x7e);
        assert_eq!([name_in(&plan, 0), name_in(&plan, LAYER)], ["sun", "layer"]);
    }

    #[test]
    fn a_piece_remembers_which_program_named_a_texture_first() {
        let tag = Tag::default();
        tag.runs(5);
        tag.uses(1);
        assert_eq!(tag.user(1), None, "a list that is no piece notes nothing");
        tag.set_lane(Some(0));
        tag.runs(5);
        tag.uses(1);
        tag.runs(6);
        tag.uses(1);
        tag.uses(2);
        assert_eq!([tag.user(1), tag.user(2), tag.user(3)], [Some(5), Some(6), None]);
        let next = Tag::default();
        next.go_on(&tag);
        next.uses(3);
        assert_eq!((next.lane(), next.user(3), next.user(1)), (Some(0), Some(6), None));
        tag.clear();
        assert_eq!((tag.lane(), tag.user(1)), (None, None));
    }

    #[test]
    fn off_unless_asked() {
        assert!(!on() && !layer() && !wanted() && !ask("1"));
        assert!(line(100).is_none());
    }
}
