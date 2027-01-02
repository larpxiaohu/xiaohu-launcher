//! Pipelines made before they are drawn with (`docs/PC_RENDER.md`, "Pipelines before play").
//!
//! The engine creates every pipeline it has while it starts, some 84,000, and draws with a few thousand of them. Which, it says when it
//! draws; then it is late, because a first compile takes a fifth of a second and more. So what is drawn with is written down
//! ([`Drawn`]), and the next start makes that at once, as much of it as may stay ([`super::pipelines::KEPT`]), what was drawn with last first.
//! The rest is a step of its own ([`super::prepare`]), as other games of the PC have it: everything is compiled once and kept on disk
//! ([`super::compiled`]), and from there a pipeline takes some thousandths of a second.
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::hash::Hasher;
use std::io::{Seek, SeekFrom, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMPARISON_FUNC_GREATER_EQUAL, D3D12_DEPTH_WRITE_MASK_ALL, D3D12_RT_FORMAT_ARRAY,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_D16_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB};

use super::compiled::{NAMELESS, Name, name};
use super::created;
use super::desc::Pipeline;
use super::fast::Sum;
use super::pipelines::key;
use crate::system::Patience;

const FILE: &str = "drawn.bin";
/// Others may read the file, not write it: two who write each at an end of their own would write over each other.
const SHARE_READ: u32 = 1;
/// In front of the file. Behind it each pipeline: the length of the engine's description (u32), whether it was drawn with the quad mask
/// (u32), a sum of the description (u64), and the description ([`created`]). Between them, in the same form, lists of what was drawn with in the
/// minutes before ([`USED`]).
const TAG: &[u8; 8] = b"HPCDRAW1";
const BEFORE: usize = 16;
/// Where others say whether with the quad mask: this is a list of names, behind [`NAMES`].
const USED: u32 = 2;
/// (No description begins like this: a version of this program that knows no such lists passes over them.)
const NAMES: [u8; 16] = [0xff; 16];
/// With more than this of lists in it the file is written anew at a start: in the order they say, without them.
const LISTS: usize = 256 << 10;

/// A pipeline, and whether in the form that leaves out pixels of each four.
pub(crate) type Wanted = (Pipeline, bool);

/// What a pipeline is called: by all its description says.
pub(super) fn name_of(of: &Pipeline, quad: bool) -> Name {
    name(NAMELESS, &key(of, quad))
}

pub(super) fn sum(words: &[u8]) -> u64 {
    let mut s = Sum::default();
    s.write(words);
    s.finish()
}

/// What was met one after the other: where a player comes into a shop, some dozens are drawn with for the first time within a moment, and the next time
/// again. So a draw that waits for one of them has those beside it made too, all at once instead of one behind the other.
#[derive(Default)]
pub(super) struct Beside {
    met: Vec<Wanted>,
    at: HashMap<Name, usize>,
    /// The turn in which each piece of [`PIECE`] was given out last, nought for never.
    given: Vec<AtomicU32>,
    /// Per-entry cooldown turn for [`Self::beside_near`] (`calm_pipelines`), nought for never.
    given_near: Vec<AtomicU32>,
}

/// `XIAOHU_NATIVE_PC_RENDER_BESIDE=1` (off): a draw that waits brings those beside it. A thread of its own looks them up. Nobody has measured here whether that is
/// worth it.
fn brings_those_beside() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| cfg!(test) || xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_RENDER_BESIDE") || super::programs::complete_at_start())
}

/// So many are made together, and as many again if the one that is waited for stands in the second half of its piece.
const PIECE: usize = 64;
/// With `calm_pipelines`: neighbours on each side of `at` (nearest first, at most `2 * CALM_REACH` = 16, skipping `at` itself).
pub(super) const CALM_REACH: usize = 8;
/// With `drawn_warm` alongside `calm_pipelines` and 1 yielding background worker (`beside_yields`): wider nearest-first radius (at most 48).
pub(super) const WARM_REACH: usize = 24;

impl Beside {
    pub(super) fn of(met: Vec<Wanted>) -> Beside {
        let at = met.iter().enumerate().map(|(i, (of, quad))| (name_of(of, *quad), i)).collect();
        let given = (0..met.len().div_ceil(PIECE)).map(|_| AtomicU32::new(0)).collect();
        let given_near = (0..met.len()).map(|_| AtomicU32::new(0)).collect();
        Beside { met, at, given, given_near }
    }

    pub(super) fn contains(&self, name: Name) -> bool {
        self.at.contains_key(&name)
    }

    /// Those beside one, without what was given out within the last `lately` turns.
    pub(super) fn beside(&self, name: Name, turn: u32, lately: u32) -> impl Iterator<Item = &Wanted> {
        let at = self.at.get(&name).copied();
        let pieces = at.map_or(0..0, |at| at / PIECE..(at + PIECE / 2) / PIECE + 1);
        let fresh = move |piece: &usize| {
            let turn = turn.max(1);
            self.given.get(*piece).is_some_and(|given| {
                let last = given.load(Ordering::Relaxed);
                (last == 0 || turn.saturating_sub(last) > lately) && given.compare_exchange(last, turn, Ordering::Relaxed, Ordering::Relaxed).is_ok()
            })
        };
        pieces.filter(fresh).flat_map(|piece| self.met.iter().skip(piece * PIECE).take(PIECE))
    }

    /// Nearest-first neighbours within [`CALM_REACH`] on either side of `name` (skipping `name` itself),
    /// each gated by its own `lately`-turn cooldown so overlapping misses do not dump 64-128 coarse chunks.
    pub(super) fn beside_near(&self, name: Name, turn: u32, lately: u32) -> Vec<&Wanted> {
        self.beside_near_within(name, turn, lately, CALM_REACH)
    }

    /// As [`Self::beside_near`], with a caller-chosen per-side radius `reach` (`CALM_REACH` or `WARM_REACH`).
    pub(super) fn beside_near_within(&self, name: Name, turn: u32, lately: u32, reach: usize) -> Vec<&Wanted> {
        let Some(&at) = self.at.get(&name) else { return Vec::new() };
        let turn = turn.max(1);
        self.given_near[at].store(turn, Ordering::Relaxed);
        let mut out = Vec::with_capacity(reach * 2);
        let mut take = |i: usize| {
            if let Some(given) = self.given_near.get(i) {
                let last = given.load(Ordering::Relaxed);
                if (last == 0 || turn.saturating_sub(last) > lately)
                    && given.compare_exchange(last, turn, Ordering::Relaxed, Ordering::Relaxed).is_ok()
                {
                    out.push(&self.met[i]);
                }
            }
        };
        for d in 1..=reach {
            if let Some(right) = at.checked_add(d).filter(|&i| i < self.met.len()) {
                take(right);
            }
            if let Some(left) = at.checked_sub(d) {
                take(left);
            }
        }
        out
    }
}

/// What was ever drawn with, in a file.
///
/// A thread of its own writes it. Whoever draws with something for the first time is a thread the frame waits for, and that comes to some thousand times in
/// the first minutes on a PC: a write is quick as a rule, but with a busy disk one has taken half a second and more.
pub(crate) struct Drawn {
    /// What earlier runs met.
    beside: Beside,
    /// The names of what stands in the file, or will soon. (By what the descriptions say: their bytes differ from run to run.)
    known: Arc<Mutex<HashSet<Name>>>,
    /// The file, written at its end. (Only the thread has this lock for longer.)
    #[cfg_attr(not(test), allow(dead_code))]
    file: Arc<Mutex<File>>,
    to_write: Sender<Work>,
    writer: Option<JoinHandle<()>>,
}

/// What the writing thread is given, in its order.
enum Work {
    /// To be written, and the name it stands for.
    Record(Option<Name>, Vec<u8>),
    /// Whoever asks hears when all before this is written. `last`: nothing is written after that, so that the end of the process cuts no record in two.
    All { done: SyncSender<()>, last: bool },
    End,
}

/// The way to the thread of the run's own list, for the end of the process, which lets go of nothing.
static OPEN: Mutex<Option<Sender<Work>>> = Mutex::new(None);

/// What was drawn with so far is written when this comes back, or `most` is over. `last`: and nothing more is. (Whoever ends the process may hold anything: it
/// waits for no lock.)
pub(super) fn written(most: Duration, last: bool) -> bool {
    let to = OPEN.try_lock().ok().and_then(|to| to.clone());
    to.is_some_and(|to| asks(&to, most, last))
}

fn asks(to: &Sender<Work>, most: Duration, last: bool) -> bool {
    let (done, ready) = sync_channel(1);
    to.send(Work::All { done, last }).is_ok() && ready.recv_timeout(most).is_ok()
}

/// A lock whose holder panicked is as good as before.
fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The writing thread's work.
fn write_down(waiting: Receiver<Work>, file: &Mutex<File>, known: &Mutex<HashSet<Name>>) {
    for work in waiting {
        let (name, record) = match work {
            Work::Record(name, record) => (name, record),
            Work::All { done, last } => {
                let _ = done.send(());
                if last {
                    return;
                }
                continue;
            }
            Work::End => return,
        };
        let written = whole_or_not(&mut held(file), |file| file.write_all(&record));
        // (Not written: it is not known, then, and may be noted again.)
        if written.is_err()
            && let Some(name) = name
        {
            held(known).remove(&name);
        }
    }
}

impl Drop for Drawn {
    /// What waits is written first.
    fn drop(&mut self) {
        let _ = self.to_write.send(Work::End);
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

/// What a file says: its pipelines as they were met, with the engine's words for each; how many of them stand before each list of names, and which
/// that names; and how much of the file is whole.
#[derive(Default)]
struct Said<'a> {
    met: Vec<(Wanted, &'a [u8])>,
    lists: Vec<(usize, Vec<usize>)>,
    lists_bytes: usize,
    names: HashMap<Name, usize>,
    whole: usize,
}

impl<'a> Said<'a> {
    fn of(have: &'a [u8]) -> Said<'a> {
        let mut said = Said::default();
        let Some(mut rest) = have.strip_prefix(TAG) else { return said };
        // (The last one may have been cut short: it is written again when it is drawn with.)
        while let Some((words, kind)) = one(rest) {
            rest = &rest[BEFORE + words.len()..];
            if let Some(names) = words.strip_prefix(&NAMES).filter(|_| kind == USED) {
                said.lists_bytes += BEFORE + words.len();
                let known = |n: &[u8]| said.names.get(&Name::from_le_bytes(n.try_into().expect("sixteen bytes"))).copied();
                said.lists.push((said.met.len(), names.as_chunks::<16>().0.iter().filter_map(|n| known(n)).collect()));
            } else if let Ok(of) = created::pipeline(words) {
                let quad = kind != 0;
                said.names.entry(name_of(&of, quad)).or_insert_with(|| {
                    said.met.push(((of, quad), words));
                    said.met.len() - 1
                });
            }
        }
        said.whole = have.len() - rest.len();
        said
    }

    /// The numbers of the pipelines, first what the next run is likely to want: what was drawn with last, which the last list says, and what was met
    /// after it; then what the lists before that say, the later first; and the rest as it was met.
    fn by_use(&self) -> Vec<usize> {
        let all = self.met.len();
        let mut seen = vec![false; all];
        let after = self.lists.last().map_or(all, |l| l.0);
        let listed = self.lists.iter().rev().enumerate().flat_map(|(i, l)| l.1.iter().copied().chain(if i == 0 { after..all } else { 0..0 }));
        listed.chain(0..all).filter(|&i| !std::mem::replace(&mut seen[i], true)).collect()
    }
}

/// The pipelines such a file says, what the next run is likely to want first. (A program carries one, too: [`super::usual`].)
pub(super) fn of_file(have: &[u8]) -> Vec<Wanted> {
    let said = Said::of(have);
    said.by_use().into_iter().map(|i| said.met[i].0.clone()).collect()
}

/// How many of its bytes can be read.
#[cfg(test)]
pub(super) fn whole(have: &[u8]) -> usize {
    Said::of(have).whole
}

fn record(words: &[u8], kind: u32) -> Vec<u8> {
    let mut record = Vec::with_capacity(BEFORE + words.len());
    record.extend((words.len() as u32).to_le_bytes());
    record.extend(kind.to_le_bytes());
    record.extend(sum(words).to_le_bytes());
    record.extend(words);
    record
}

/// Puts another file in the place of one, or leaves that.
fn replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let beside = path.with_extension("new");
    let done = File::create(&beside)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        })
        .and_then(|()| Patience::of(Duration::from_secs(2)).with(|| std::fs::rename(&beside, path)));
    if done.is_err() {
        let _ = std::fs::remove_file(&beside);
    }
    done
}

/// Writes a record at a file's end, whole or not at all: behind half of one (the disk is full) nobody could read those that come later.
pub(super) fn whole_or_not(file: &mut File, write: impl FnOnce(&mut File) -> std::io::Result<()>) -> std::io::Result<()> {
    let end = file.stream_position()?;
    write(file).inspect_err(|_| {
        let _ = file.seek(SeekFrom::Start(end));
        let _ = file.set_len(end);
    })
}

impl Drawn {
    /// What stands in the list of a folder, for a process that draws nothing: the game may be running, and is the one who writes it.
    pub(crate) fn read(folder: &Path) -> Vec<Wanted> {
        std::fs::read(folder.join(FILE)).map_or_else(|_| Vec::new(), |have| of_file(&have))
    }

    /// The list of a folder, and what stands in it: first what this run is likely to draw with. An error: somebody else writes it, or it cannot be.
    pub(crate) fn open(folder: &Path) -> Result<(Drawn, Vec<Wanted>), String> {
        let path = folder.join(FILE);
        let of = |e: std::io::Error| format!("{}: {e}", path.display());
        std::fs::create_dir_all(folder).map_err(of)?;
        // (Whoever looks through new files may have it for a moment.)
        let patience = Patience::of(Duration::from_secs(2));
        let ours = || patience.with(|| OpenOptions::new().write(true).create(true).truncate(false).share_mode(SHARE_READ).open(&path));
        let mut file = ours().map_err(of)?;
        let have = std::fs::read(&path).map_err(of)?;
        let said = Said::of(&have);
        let order = said.by_use();
        let mut whole = said.whole;
        if said.lists_bytes > LISTS {
            let total = TAG.len() + order.iter().map(|&i| BEFORE + said.met[i].1.len()).sum::<usize>();
            let mut anew = Vec::with_capacity(total);
            anew.extend_from_slice(TAG);
            for &i in &order {
                let (of, words) = &said.met[i];
                anew.extend_from_slice(&(words.len() as u32).to_le_bytes());
                anew.extend_from_slice(&u32::from(of.1).to_le_bytes());
                anew.extend_from_slice(&sum(words).to_le_bytes());
                anew.extend_from_slice(words);
            }
            drop(file);
            match replace(&path, &anew) {
                Ok(()) => whole = anew.len(),
                Err(why) => tracing::warn!("PC renderer: {}: {why}; it stays as it is", path.display()),
            }
            file = ours().map_err(of)?;
        }
        file.set_len(whole as u64).and_then(|()| file.seek(SeekFrom::End(0))).map_err(of)?;
        if whole == 0 {
            file.write_all(TAG).map_err(of)?;
        }
        let known: Arc<Mutex<HashSet<Name>>> = Arc::new(Mutex::new(said.names.keys().copied().collect()));
        let file = Arc::new(Mutex::new(file));
        let (to_write, waiting) = channel();
        let writer = {
            let (file, known) = (file.clone(), known.clone());
            std::thread::Builder::new().name("drawn with".into()).spawn(move || write_down(waiting, &file, &known)).map_err(of)?
        };
        *held(&OPEN) = Some(to_write.clone());
        let before = order.iter().map(|&i| said.met[i].0.clone()).collect();
        let beside = if brings_those_beside() { Beside::of(said.met.into_iter().map(|(of, _)| of).collect()) } else { Beside::default() };
        Ok((Drawn { beside, known, file, to_write, writer: Some(writer) }, before))
    }

    /// Whether [`Self::beside`] knows anything.
    pub(crate) fn knows_neighbours(&self) -> bool {
        !self.beside.met.is_empty()
    }

    /// Whether earlier runs met this pipeline (so [`Self::beside`] owns its neighbours, even while its chunk is on cooldown).
    pub(crate) fn knows_neighbour(&self, of: &Pipeline, quad: bool) -> bool {
        self.beside.contains(name_of(of, quad))
    }

    /// What earlier runs met beside a pipeline, but for what was asked for that way within the last `lately` turns ([`Beside`]).
    pub(crate) fn beside(&self, of: &Pipeline, quad: bool, turn: u32, lately: u32) -> impl Iterator<Item = &Wanted> {
        self.beside.beside(name_of(of, quad), turn, lately)
    }

    /// Narrow nearest-first variant of [`Self::beside`] for `calm_pipelines`.
    pub(crate) fn beside_near(&self, of: &Pipeline, quad: bool, turn: u32, lately: u32) -> Vec<&Wanted> {
        self.beside.beside_near(name_of(of, quad), turn, lately)
    }

    /// Nearest-first variant of [`Self::beside`] with an explicit per-side radius `reach` (`drawn_warm`).
    pub(crate) fn beside_near_within(&self, of: &Pipeline, quad: bool, turn: u32, lately: u32, reach: usize) -> Vec<&Wanted> {
        self.beside.beside_near_within(name_of(of, quad), turn, lately, reach)
    }

    /// Something is drawn with a pipeline. `words`: how the engine described it. Returns `true` if nobody had drawn with it yet.
    pub(crate) fn note(&self, of: &Pipeline, quad: bool, words: &[u8]) -> bool {
        let name = name_of(of, quad);
        if held(&self.known).insert(name) {
            self.put(Some(name), record(words, u32::from(quad)));
            true
        } else {
            false
        }
    }

    fn put(&self, name: Option<Name>, record: Vec<u8>) {
        let _ = self.to_write.send(Work::Record(name, record));
    }

    /// These were drawn with in the last minutes, the latest first: the next start makes them before others.
    pub(crate) fn lately(&self, names: &[Name]) {
        if !names.is_empty() {
            let words: Vec<u8> = NAMES.into_iter().chain(names.iter().flat_map(|n| n.to_le_bytes())).collect();
            self.put(None, record(&words, USED));
        }
    }

    pub(crate) fn len(&self) -> usize {
        held(&self.known).len()
    }
}

/// The description or list the bytes begin with, if it is whole, and what stands beside its length.
fn one(rest: &[u8]) -> Option<(&[u8], u32)> {
    let word = |at: usize| Some(u32::from_le_bytes(rest.get(at..at + 4)?.try_into().ok()?));
    let words = rest.get(BEFORE..BEFORE.checked_add(word(0)? as usize)?)?;
    let want = u64::from_le_bytes(rest[8..BEFORE].try_into().ok()?);
    (sum(words) == want).then_some((words, word(4)?))
}

/// What a pipeline's draws are like: a mesh program or not, a pixel program or not, and the formats they draw into. What fades in and out
/// (the engine does that by the quad mask) goes by this: the world's own passes, not shadows, light or the screen's.
fn kind(p: &Pipeline) -> Option<(bool, bool, Vec<i32>, i32)> {
    let g = p.graphics.as_ref()?;
    let targets = g.targets.RTFormats.iter().take(g.targets.NumRenderTargets as usize).map(|f| f.0).collect();
    Some((p.mesh.is_some(), p.pixel.is_some(), targets, g.depth_format.0))
}

/// The targets of the world's own passes over the depth of format [`WORLD_DEPTH`]: only into these did the engine ever draw with the quad mask (12-23:
/// 191 pipelines). So these fade also where nothing was drawn yet: a first start has no list to learn it from, and would leave them all to play.
const WORLD: [&[i32]; 3] = [&[29, 28, 28, 28, 34, 28], &[29, 28, 28, 28, 28, 28], &[29, 28, 34]];
const WORLD_DEPTH: i32 = 20;

/// What else fades over that depth: a mesh program or not, a pixel program or not, the targets. (12-24: 22 of the 308 pipelines one PC ever drew with
/// the quad mask, each compiled in the middle of play, for up to 0.8 s. The game's list has 3,797 of these kinds.)
const FADES: [(bool, bool, &[i32]); 4] = [(true, true, &[10]), (true, true, &[41, 61, 61]), (true, false, &[]), (false, true, &[3])];

fn of_the_world((mesh, pixel, targets, depth): &(bool, bool, Vec<i32>, i32)) -> bool {
    *depth == WORLD_DEPTH && (*pixel && WORLD.contains(&&**targets) || FADES.contains(&(*mesh, *pixel, &**targets)))
}

/// Whether what is drawn with it may fade in and out.
pub(super) fn fades(p: &Pipeline) -> bool {
    kind(p).is_some_and(|k| of_the_world(&k))
}

/// Whether it draws the world's colours ([`WORLD`]), not its depth alone and nothing else.
pub(super) fn is_world_colour(p: &Pipeline) -> bool {
    kind(p).is_some_and(|(_, pixel, targets, depth)| pixel && depth == WORLD_DEPTH && WORLD.contains(&&*targets))
}

/// The single-target pass (`phase 45: meshlet flush`) draws the G-buffer's mesh and pixel pairs into one sRGB colour target over a 16-bit depth
/// buffer, with the same fixed-function state as in [`WORLD`]`[0]` (`[29, 28, 28, 28, 34, 28]`, depth 20). The engine creates none of these pipelines
/// while it starts, so every pair met in play for the first time would otherwise be compiled on the frame's thread (12-31: four in one frame, 1.9 s).
const SINGLE_TARGET: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM_SRGB;
const SINGLE_DEPTH: DXGI_FORMAT = DXGI_FORMAT_D16_UNORM;

/// The single-target form of a G-buffer pipeline, if `p` is one of those that the meshlet flush pass draws with.
fn single_target(p: &Pipeline) -> Option<Pipeline> {
    if !matches!((p.compute, p.mesh, p.vertex, p.pixel), (None, Some(_), None, Some(_))) {
        return None;
    }
    let g = p.graphics.as_ref()?;
    let is_gbuffer = g.targets.NumRenderTargets as usize == WORLD[0].len()
        && g.targets.RTFormats[..WORLD[0].len()].iter().zip(WORLD[0]).all(|(f, &want)| f.0 == want)
        && g.depth_format.0 == WORLD_DEPTH;
    if !is_gbuffer || g.samples.Count != 1 || g.samples.Quality != 0 {
        return None;
    }
    let d = &g.depth;
    if !d.DepthEnable.as_bool()
        || d.DepthWriteMask != D3D12_DEPTH_WRITE_MASK_ALL
        || d.DepthFunc != D3D12_COMPARISON_FUNC_GREATER_EQUAL
        || !d.StencilEnable.as_bool()
        || d.StencilReadMask != 0xff
        || d.StencilWriteMask != 0xff
    {
        return None;
    }
    let mut of = p.clone();
    let g = of.graphics.as_mut().expect("graphics pipeline checked above");
    let mut targets = D3D12_RT_FORMAT_ARRAY { NumRenderTargets: 1, ..Default::default() };
    targets.RTFormats[0] = SINGLE_TARGET;
    g.targets = targets;
    g.depth_format = SINGLE_DEPTH;
    Some(of)
}

/// `XIAOHU_NATIVE_PC_RENDER_SINGLE_TARGET=0`: do not compile the G-buffer's single-target form before play.
const SINGLE_TARGET_SWITCH: &str = "XIAOHU_NATIVE_PC_RENDER_SINGLE_TARGET";

/// `XIAOHU_NATIVE_RADEON_SINGLE_TARGET=1` (off by itself: no Radeon has run it): a Radeon under Windows has the single-target form compiled before play
/// too, for the pairs of `drawn` alone, however many threads and however much memory the PC has. AMD's compiler takes 400 to 600 MB a thread and the
/// first start of an RX 9060 XT took 19.8 minutes as it was (`docs/RADEON.md`), so never all of them. Without it each pair the meshlet flush meets in
/// play is compiled while the frame waits, as on every card before 4.2.3. `XIAOHU_NATIVE_PC_RENDER_SINGLE_TARGET=0` goes before it.
const RADEON_SINGLE_TARGET_SWITCH: &str = "XIAOHU_NATIVE_RADEON_SINGLE_TARGET";

/// Which G-buffer pipelines get their single-target form compiled before play ([`single_target`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SingleTarget {
    /// None: nothing changes against 4.2.2 (non-NVIDIA cards but a Radeon that asks, Wine, or the switch is off).
    None,
    /// Only those whose mesh and pixel pair stands in `drawn` (which includes [`super::usual`]).
    Drawn,
    /// Every G-buffer pipeline in the lists.
    All,
}

impl SingleTarget {
    /// A PC needs at least so many fast threads and more than 16 GiB of memory to compile every G-buffer single-target pipeline before play.
    /// (A PC with 16 GB says 16 GiB or a little less.)
    const THREADS: usize = 8;
    const MEMORY: u64 = (16 << 30) + (1 << 29);

    /// By card, Wine, fast threads, memory and switch.
    pub(super) fn of(nvidia: bool, wine: bool, fast_threads: usize, memory: u64, on: bool) -> SingleTarget {
        if !on || !nvidia || wine {
            SingleTarget::None
        } else if fast_threads >= Self::THREADS && memory > Self::MEMORY {
            SingleTarget::All
        } else {
            SingleTarget::Drawn
        }
    }

    /// The same for a Radeon. `asked`: [`RADEON_SINGLE_TARGET_SWITCH`]; `on`: the switch for every card, which goes first. Only what was drawn with,
    /// never all.
    fn of_a_radeon(asked: bool, wine: bool, on: bool) -> SingleTarget {
        if asked && on && !wine { SingleTarget::Drawn } else { SingleTarget::None }
    }

    /// For this PC, once the card is known ([`super::card`]).
    pub(super) fn for_this_pc() -> SingleTarget {
        let (wine, on) = (crate::panels::on_wine(), crate::system::ram::on(SINGLE_TARGET_SWITCH));
        if super::card::is_amds() {
            // (Read for a Radeon alone: with any other card the word is never looked at.)
            let asked = xiaohu_native_core::switch::on(RADEON_SINGLE_TARGET_SWITCH);
            let single = Self::of_a_radeon(asked, wine, on);
            static SAID: std::sync::Once = std::sync::Once::new();
            if asked {
                SAID.call_once(|| match single {
                    SingleTarget::None => tracing::info!(
                        "PC renderer: the G-buffer's single-target form is not compiled before play on this Radeon: {} ({RADEON_SINGLE_TARGET_SWITCH}=1)",
                        if wine { "not under Wine" } else { "XIAOHU_NATIVE_PC_RENDER_SINGLE_TARGET=0 goes first" }
                    ),
                    _ => tracing::info!(
                        "PC renderer: the G-buffer's single-target form is compiled before play for what was drawn with (a Radeon, {RADEON_SINGLE_TARGET_SWITCH}=1): a pair the meshlet flush draws with does not wait for the driver in play"
                    ),
                });
            }
            return single;
        }
        Self::of(super::card::is_nvidias(), wine, xiaohu_native_core::processors::fast(), crate::system::ram::all(), on)
    }
}

/// The pipelines of `all` and `drawn`, those that the game will most likely want first, each with a number for that: what was drawn with (0), what is
/// made of programs something was drawn with, what has one of them, the rest; then, with the quad mask, all of a kind that something was drawn with so,
/// and of the world's ([`WORLD`], [`FADES`]), and where `single_mode` asks for them the single-target form of the G-buffer's ([`single_target`]).
pub(super) fn in_order(all: Vec<Pipeline>, drawn: Vec<Wanted>, single_mode: SingleTarget) -> Vec<(u8, Wanted)> {
    let programs = |p: &Pipeline| [p.compute, p.mesh, p.vertex, p.pixel].into_iter().flatten().collect::<Vec<u64>>();
    let seen: HashSet<u64> = drawn.iter().flat_map(|(p, _)| programs(p)).collect();
    let mut known: HashSet<Name> = drawn.iter().map(|(p, quad)| name_of(p, *quad)).collect();
    let mut rest: Vec<(u8, Pipeline)> = all
        .into_iter()
        .filter(|p| known.insert(name_of(p, false)))
        .map(|p| {
            let of = programs(&p);
            let among = of.iter().filter(|h| seen.contains(h)).count();
            (if among == of.len() { 1 } else if among > 0 { 2 } else { 3 }, p)
        })
        .collect();
    rest.sort_by_key(|r| r.0);
    let fading: HashSet<_> = drawn.iter().filter(|(_, quad)| *quad).filter_map(|(p, _)| kind(p)).collect();
    let drawn_pairs: HashSet<(u64, u64)> = match single_mode {
        SingleTarget::Drawn => drawn.iter().filter_map(|(p, _)| p.mesh.zip(p.pixel)).collect(),
        SingleTarget::None | SingleTarget::All => HashSet::new(),
    };
    let whole = drawn.iter().filter(|(_, quad)| !quad).map(|(p, _)| p).chain(rest.iter().map(|(_, p)| p));
    let (mut masked, mut single) = (Vec::new(), Vec::new());
    for p in whole {
        if kind(p).is_some_and(|k| of_the_world(&k) || fading.contains(&k)) && known.insert(name_of(p, true)) {
            masked.push((4, (p.clone(), true)));
        }
        let wants_single = match single_mode {
            SingleTarget::None => false,
            SingleTarget::Drawn => p.mesh.zip(p.pixel).is_some_and(|pair| drawn_pairs.contains(&pair)),
            SingleTarget::All => true,
        };
        if wants_single
            && let Some(one) = single_target(p)
            && known.insert(name_of(&one, false))
        {
            single.push((4, (one, false)));
        }
    }
    drawn.into_iter().map(|of| (0, of)).chain(rest.into_iter().map(|(when, p)| (when, (p, false)))).chain(masked).chain(single).collect()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::render::compiled::tests::folder;
    use crate::render::pipelines::{KEPT, Pipelines, STAYS};
    use std::time::Instant;

    /// A compute pipeline's description, as the engine's are written down; and one of a vertex and a pixel program.
    pub(in crate::render) fn compute(hash: u64) -> Vec<u8> {
        let mut words = vec![1, 5];
        words.extend(hash.to_le_bytes());
        words.push(0);
        words
    }
    pub(in crate::render) fn pair(vertex: u64, pixel: u64) -> Vec<u8> {
        let mut words = vec![2, 0];
        words.extend(vertex.to_le_bytes());
        words.push(1);
        words.extend(pixel.to_le_bytes());
        words.push(1);
        words
    }
    pub(in crate::render) fn of(words: &[u8]) -> Pipeline {
        created::pipeline(words).expect("a description")
    }
    fn hashes(all: &[Wanted]) -> Vec<(u64, u64, bool)> {
        all.iter().map(|(p, quad)| (p.compute.or(p.vertex).unwrap(), p.pixel.unwrap_or(0), *quad)).collect()
    }

    /// What this process has in ordinary memory and on the card, in MiB.
    fn memory(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device) -> (f64, f64) {
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIFactory4};
        use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
        use windows::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: plain queries.
        unsafe {
            let mut of = PROCESS_MEMORY_COUNTERS_EX::default();
            let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
            K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut of).cast::<PROCESS_MEMORY_COUNTERS>(), size).expect("this process' memory");
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).expect("DXGI");
            let adapter: IDXGIAdapter3 = factory.EnumAdapterByLuid(device.GetAdapterLuid()).expect("the card");
            let mut card = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
            adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut card).expect("the card's memory");
            (of.PrivateUsage as f64 / f64::from(1 << 20), card.CurrentUsage as f64 / f64::from(1 << 20))
        }
    }

    /// The pipelines, and what a run drew with. `XIAOHU_NATIVE_TEST_KEPT`: the folder of a run's kept pipelines. Only the list of what it drew with is read
    /// there. The compiled ones are the tests' own, in a folder that stays: a process with another build of Direct3D than the game's would empty the
    /// game's ([`super::super::compiled`]). The first run compiles them, the next has them from disk.
    fn of_a_run(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device) -> (Pipelines, Vec<Wanted>) {
        let of_run = std::path::PathBuf::from(std::env::var("XIAOHU_NATIVE_TEST_KEPT").unwrap_or_else(|_| r"WORK\xiaohu-native\cache-h5g\pipelines\pc".into()));
        let folder = std::env::temp_dir().join("xiaohu-native-kept-alive");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::copy(of_run.join(FILE), folder.join(FILE)).expect("the list of a run");
        let head = crate::render::compiled::card(device).unwrap();
        let compiled = crate::render::compiled::Compiled::open(&folder, head).unwrap();
        let (_, drawn) = Drawn::open(&folder).unwrap();
        let pack = std::sync::Arc::new(crate::render::pack::Pack::open(&crate::render::pack::tests::real()).unwrap());
        (Pipelines::with(device, pack, 8, Some(compiled)).unwrap(), drawn)
    }

    /// `XIAOHU_NATIVE_TEST_MOST`: so many pipelines, 500 after the other; `XIAOHU_NATIVE_TEST_ALIVE`: so many states stay. (See [`of_a_run`].)
    #[test]
    #[ignore = "needs the pack and the list a run of the game kept"]
    fn what_a_pipeline_costs_that_is_kept_alive() {
        let number = |name: &str, or: usize| std::env::var(name).map_or(or, |v| v.parse().expect("a number"));
        let gpu = crate::render::testgpu::Gpu::get().expect("a card");
        let (pipelines, drawn) = of_a_run(&gpu.device);
        let pipelines = pipelines.at_most(number("XIAOHU_NATIVE_TEST_ALIVE", KEPT));
        let before = memory(&gpu.device);
        println!("{} drawn with, {} may stay; before: {:.0} MiB of ordinary memory, {:.0} on the card", drawn.len(), pipelines.most(), before.0, before.1);
        let mut count = 0;
        for some in drawn[..drawn.len().min(number("XIAOHU_NATIVE_TEST_MOST", 500))].chunks(500) {
            let began = Instant::now();
            let made: Vec<_> = some.iter().map(|(p, quad)| pipelines.get(p, *quad)).collect();
            made.iter().for_each(|m| {
                m.wait(Duration::from_secs(60));
            });
            let took = began.elapsed().as_secs_f64() * 1000.0;
            gpu.run(|list| {
                made.iter().for_each(|m| {
                    pipelines.want(m);
                    m.set(list);
                });
            });
            // (A minute without them.)
            // SAFETY: the list that had them is through.
            (0..=STAYS).for_each(|_| _ = unsafe { pipelines.turn(&|_| true) });
            count += some.len();
            let (now, s) = (memory(&gpu.device), pipelines.stats());
            let there = s.made - s.gone;
            println!(
                "{count:5} made, the last in {took:6.0} ms; {there:5} there: {:.0} MiB of ordinary memory, {:.3} for each; {:.0} on the card",
                now.0 - before.0,
                (now.0 - before.0) / there as f64,
                now.1 - before.1
            );
        }
        let s = pipelines.stats();
        println!("{} made, {} of them from disk, {} failed; {}", s.made, s.from_disk, s.failed, pipelines.kept());
        drop(pipelines);
        let after = memory(&gpu.device);
        println!("gone: {:.0} MiB of ordinary memory, {:.0} on the card", after.0 - before.0, after.1 - before.1);
    }

    /// How long draws stand that want 64 pipelines one after the other, all of them from disk: each asked for when its draw comes, or all of them at
    /// once with the first (then they are made beside each other). `XIAOHU_NATIVE_TEST_MOST`: so many of the list. (See [`of_a_run`]; the first run compiles.)
    #[test]
    #[ignore = "needs the pack and the list a run of the game kept"]
    fn what_draws_wait_for_pipelines_that_are_wanted_together() {
        const GROUP: usize = 64;
        let most = std::env::var("XIAOHU_NATIVE_TEST_MOST").map_or(1024, |v| v.parse().expect("a number"));
        let gpu = crate::render::testgpu::Gpu::get().expect("a card");
        let (pipelines, drawn) = of_a_run(&gpu.device);
        let mut took = [Vec::new(), Vec::new()];
        for (n, group) in drawn[..drawn.len().min(most)].chunks_exact(GROUP).enumerate() {
            let together = n % 2 == 1;
            let began = Instant::now();
            for (i, (p, quad)) in group.iter().enumerate() {
                let made = pipelines.get(p, *quad);
                if i == 0 && together {
                    // (As `Programs::beside` does it.)
                    let kept = |p: &Pipeline, quad| pipelines.missing(p, quad).is_ok_and(|(what, _)| what == crate::render::pipelines::Missing::Nothing);
                    group[1..].iter().filter(|(p, quad)| kept(p, *quad)).for_each(|(p, quad)| drop(pipelines.prepare(p, *quad)));
                }
                made.wait(Duration::from_secs(60));
            }
            took[usize::from(together)].push(began.elapsed().as_secs_f64() * 1000.0);
        }
        for (how, mut all) in ["one after the other", "all with the first"].into_iter().zip(took) {
            all.sort_by(f64::total_cmp);
            println!("{how}: {} groups of {GROUP}, half of them within {:.0} ms, the longest {:.0}", all.len(), all[all.len() / 2], all[all.len() - 1]);
        }
        let s = pipelines.stats();
        println!("{} made, {} of them from disk, {} failed", s.made, s.from_disk, s.failed);
    }

    /// How many of the pipelines a list met last (`XIAOHU_NATIVE_TEST_LAST`) others had (`XIAOHU_NATIVE_TEST_DRAWN`: files, with `;` between them).
    #[test]
    #[ignore = "needs lists of what runs drew with"]
    fn what_other_runs_drew_with_has_what_the_next_one_wants() {
        let files = std::env::var("XIAOHU_NATIVE_TEST_DRAWN").expect("lists");
        let last: usize = std::env::var("XIAOHU_NATIVE_TEST_LAST").expect("a number").parse().expect("a number");
        let read = |path: &str| Said::of(&std::fs::read(path).expect("a list")).met.into_iter().map(|((p, quad), _)| name_of(&p, quad)).collect::<Vec<_>>();
        let lists: Vec<(&str, Vec<Name>)> = files.split(';').map(|f| (f, read(f))).collect();
        for (i, (file, names)) in lists.iter().enumerate() {
            let others: HashSet<Name> = lists.iter().enumerate().filter(|(j, _)| *j != i).flat_map(|(_, l)| l.1.iter().copied()).collect();
            let late = &names[names.len().saturating_sub(last)..];
            let had = late.iter().filter(|n| others.contains(n)).count();
            println!("{file}: {} in all; of the last {} the others, {} together, have {had}", names.len(), late.len(), others.len());
        }
        println!("all together: {}", lists.iter().flat_map(|l| l.1.iter()).collect::<HashSet<_>>().len());
    }

    /// How well [`in_order`] knows beforehand what a run will draw with: of all that was ever met (`XIAOHU_NATIVE_TEST_KEPT`: the folder of a run) it is told
    /// the first `XIAOHU_NATIVE_TEST_MET`, and has to have the others early.
    #[test]
    #[ignore = "needs the lists a run of the game kept"]
    fn what_is_drawn_with_next_stands_early_in_the_order() {
        let folder = std::path::PathBuf::from(std::env::var("XIAOHU_NATIVE_TEST_KEPT").unwrap_or_else(|_| r"WORK\xiaohu-native\cache-h5g\pipelines\pc".into()));
        let file = std::fs::read(folder.join(FILE)).expect("the list of a run");
        let met: Vec<Wanted> = Said::of(&file).met.into_iter().map(|(of, _)| of).collect();
        let mut all = Vec::new();
        for list in [crate::render::pack::tests::real().with_extension("pipelines"), folder.join("created.bin"), folder.join("../created-pipelines.bin")] {
            all.extend(created::pipelines(&list).unwrap_or_default());
        }
        let known = std::env::var("XIAOHU_NATIVE_TEST_MET").map_or(met.len() * 9 / 10, |n| n.parse().expect("a number")).min(met.len());
        let order = in_order(all, met[..known].to_vec(), SingleTarget::for_this_pc());
        let mut kinds = [0usize; 5];
        order.iter().for_each(|(kind, _)| kinds[usize::from(*kind)] += 1);
        let at: HashMap<Name, (usize, u8)> = order.iter().enumerate().map(|(n, (kind, (p, quad)))| (name_of(p, *quad), (n, *kind))).collect();
        let (mut found, mut of_kind, mut nowhere) = (Vec::new(), [0usize; 5], 0);
        for (p, quad) in &met[known..] {
            match at.get(&name_of(p, *quad)) {
                Some(&(n, kind)) => {
                    found.push(n);
                    of_kind[usize::from(kind)] += 1;
                }
                None => nowhere += 1,
            }
        }
        found.sort_unstable();
        println!("{known} known of {}; the order has {}: {kinds:?} by kind", met.len(), order.len());
        println!("{} came later: {of_kind:?} by kind, {nowhere} not in it", met.len() - known);
        for most in [8_000, 12_000, 16_000, 24_000, 32_000, 48_000, 64_000, 100_000] {
            println!("  among the first {most:6}: {}", found.partition_point(|&n| n < most));
        }
    }

    /// The kinds of pipelines ([`kind`]) in the game's list, and how many of each were drawn with, whole and with the quad mask (`XIAOHU_NATIVE_TEST_KEPT`).
    #[test]
    #[ignore = "needs the lists a run of the game kept"]
    fn what_fades_by_kind() {
        let folder = std::path::PathBuf::from(std::env::var("XIAOHU_NATIVE_TEST_KEPT").expect("the folder of a run"));
        let file = std::fs::read(folder.join(FILE)).expect("the list of a run");
        let real = crate::render::pack::tests::real();
        let pack = crate::render::pack::Pack::open(&real).unwrap();
        let mut kinds = HashMap::<_, [usize; 5]>::new();
        for p in created::pipelines(&real.with_extension("pipelines")).unwrap() {
            let Some(k) = kind(&p) else { continue };
            let n = kinds.entry(k).or_default();
            n[0] += 1;
            n[1] += usize::from(p.pixel.is_none_or(|h| pack.has(h, crate::render::desc::Stage::Quad)));
            n[2] += usize::from(p.graphics.as_ref().is_some_and(|g| g.samples.Count == 4));
        }
        for ((p, quad), _) in Said::of(&file).met {
            if let Some(k) = kind(&p) {
                kinds.entry(k).or_default()[3 + usize::from(quad)] += 1;
            }
        }
        let mut kinds: Vec<_> = kinds.into_iter().collect();
        kinds.sort_by_key(|(_, n)| std::cmp::Reverse((n[4], n[0])));
        println!("(mesh, pixel, targets, depth): listed, with a program for the mask, of four samples, drawn whole, drawn with the mask");
        kinds.iter().for_each(|(k, n)| println!("{k:?}: {n:?}"));
    }

    #[test]
    fn what_was_drawn_with_is_known_the_next_time() {
        let at = folder("drawn");
        let (drawn, before) = Drawn::open(&at).expect("a list");
        assert!(before.is_empty() && drawn.len() == 0);
        for (words, quad) in [(compute(7), false), (pair(1, 2), false), (pair(1, 2), true), (compute(7), false)] {
            drawn.note(&of(&words), quad, &words);
        }
        assert_eq!(drawn.len(), 3);
        drop(drawn);
        let all = [(7, 0, false), (1, 2, false), (1, 2, true)];
        let (drawn, before) = Drawn::open(&at).expect("a list");
        assert_eq!(hashes(&before), all);
        // What is known is not written again.
        drawn.note(&of(&compute(7)), false, &compute(7));
        drop(drawn);
        let path = at.join(FILE);
        let len = std::fs::metadata(&path).unwrap().len();
        // Killed while it wrote the last one: the others stay, and what comes goes behind them.
        OpenOptions::new().write(true).open(&path).unwrap().set_len(len - 1).unwrap();
        let (drawn, before) = Drawn::open(&at).expect("a list");
        assert_eq!(hashes(&before), all[..2]);
        drawn.note(&of(&pair(1, 2)), true, &pair(1, 2));
        drop(drawn);
        assert_eq!((hashes(&Drawn::open(&at).expect("a list").1), std::fs::metadata(&path).unwrap().len()), (all.to_vec(), len));
        // Something else under its name begins anew.
        std::fs::write(&path, b"something else").unwrap();
        assert!(Drawn::open(&at).expect("a list").1.is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), TAG);
        let _ = std::fs::remove_dir_all(&at);
    }

    /// The disk is full for a while: what comes when there is room again is read the next time.
    #[test]
    fn half_a_record_does_not_stay_in_front_of_the_next_ones() {
        let at = folder("half");
        let path = at.join(FILE);
        let (drawn, _) = Drawn::open(&at).expect("a list");
        let note = |hash: u64| _ = drawn.note(&of(&compute(hash)), false, &compute(hash));
        // (Until the thread has written what was said so far. A failed write is seen by what it leaves: the name is gone.)
        let until = |is: &dyn Fn() -> bool| {
            let began = Instant::now();
            while !is() {
                assert!(began.elapsed() < Duration::from_secs(20));
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let len = || std::fs::metadata(&path).unwrap().len() as usize;
        note(1);
        until(&|| len() == TAG.len() + record(&compute(1), 0).len());
        let half = record(&compute(2), 0);
        let written = whole_or_not(&mut held(&drawn.file), |file| {
            file.write_all(&half[..half.len() / 2])?;
            Err(std::io::ErrorKind::StorageFull.into())
        });
        assert!(written.is_err());
        // One that could not be written is not known.
        let ours = std::mem::replace(&mut *held(&drawn.file), File::open(&path).unwrap());
        drawn.lately(&[name_of(&of(&compute(1)), false)]);
        note(3);
        until(&|| drawn.len() == 1);
        *held(&drawn.file) = ours;
        note(3);
        note(4);
        drop(drawn);
        assert_eq!(hashes(&Drawn::open(&at).expect("a list").1), [(1, 0, false), (3, 0, false), (4, 0, false)]);
        let _ = std::fs::remove_dir_all(&at);
    }

    #[test]
    fn whoever_draws_does_not_stand_for_the_file() {
        let at = folder("behind");
        let (drawn, _) = Drawn::open(&at).expect("a list");
        {
            // (The disk is busy: nobody gets at the file. That nobody stands here shows in that this ends at all.)
            let _busy = held(&drawn.file);
            (1..=50).for_each(|hash| _ = drawn.note(&of(&compute(hash)), false, &compute(hash)));
            drawn.lately(&[name_of(&of(&compute(7)), false)]);
            assert_eq!(drawn.len(), 50);
            // The process ends: it does not wait for ever for such a disk.
            assert!(!asks(&drawn.to_write, Duration::from_millis(20), false));
        }
        // The process ends, which lets go of nothing: all is in the file even so.
        assert!(asks(&drawn.to_write, Duration::from_secs(20), false));
        assert_eq!(Drawn::read(&at).len(), 50);
        // The very last time: what comes behind that is not begun.
        assert!(asks(&drawn.to_write, Duration::from_secs(20), true));
        drawn.note(&of(&compute(51)), false, &compute(51));
        assert!(!asks(&drawn.to_write, Duration::from_millis(200), true));
        // And all of it is there when the run is over.
        drop(drawn);
        let all = hashes(&Drawn::open(&at).expect("a list").1);
        assert_eq!((all.len(), all[0].0), (50, 7));
        let _ = std::fs::remove_dir_all(&at);
    }

    /// The step that compiles for later may run beside the game.
    #[test]
    fn only_one_writes_the_list_and_others_read_it() {
        let at = folder("alone");
        assert!(Drawn::read(&at).is_empty(), "there is none yet");
        let (drawn, _) = Drawn::open(&at).expect("a list");
        drawn.note(&of(&compute(1)), false, &compute(1));
        assert!(asks(&drawn.to_write, Duration::from_secs(20), false));
        assert!(Drawn::open(&at).is_err());
        assert_eq!(hashes(&Drawn::read(&at)), [(1, 0, false)]);
        drawn.note(&of(&compute(2)), false, &compute(2));
        drop(drawn);
        assert_eq!(hashes(&Drawn::open(&at).expect("a list").1), [(1, 0, false), (2, 0, false)]);
        let _ = std::fs::remove_dir_all(&at);
    }

    #[test]
    fn what_was_drawn_with_last_comes_first() {
        let at = folder("lately");
        let names = |all: &[u64]| all.iter().map(|&h| name_of(&of(&compute(h)), false)).collect::<Vec<_>>();
        let open = || {
            let (drawn, all) = Drawn::open(&at).expect("a list");
            (drawn, all.iter().map(|(p, _)| p.compute.unwrap()).collect::<Vec<_>>())
        };
        let note = |d: &Drawn, all: &[u64]| all.iter().for_each(|&h| _ = d.note(&of(&compute(h)), false, &compute(h)));
        let (drawn, _) = open();
        note(&drawn, &[1, 2, 3, 4, 5]);
        drawn.lately(&[]);
        drawn.lately(&names(&[5, 2]));
        note(&drawn, &[6]);
        // (Nobody described 99.)
        drawn.lately(&names(&[3, 99, 6]));
        note(&drawn, &[7]);
        drop(drawn);
        let path = at.join(FILE);
        let have = std::fs::read(&path).unwrap();
        assert_eq!(open().1, [3, 6, 7, 5, 2, 1, 4]);
        assert_eq!(std::fs::read(&path).unwrap(), have, "nothing was to be done");
        // A version that knows no lists reads each record as a description, and passes over what is none.
        let (mut rest, mut kinds) = (&have[TAG.len()..], Vec::new());
        while let Some((words, kind)) = one(rest) {
            rest = &rest[BEFORE + words.len()..];
            kinds.push((kind, created::pipeline(words).is_ok()));
        }
        assert!(rest.is_empty() && kinds.iter().all(|(kind, reads)| (*kind != USED) == *reads), "{kinds:?}");
        // Too much of lists: the file is written anew in the order they say. What was met then and not drawn with since goes behind.
        let (drawn, _) = open();
        drawn.lately(&vec![names(&[3])[0]; LISTS / 16 + 1]);
        drop(drawn);
        assert!(std::fs::metadata(&path).unwrap().len() > LISTS as u64);
        let order = [3, 6, 5, 2, 1, 4, 7];
        let (drawn, all) = open();
        assert_eq!(all, order);
        assert!(std::fs::metadata(&path).unwrap().len() < 1000 && !path.with_extension("new").exists());
        note(&drawn, &[8, 3]);
        drop(drawn);
        assert_eq!(open().1, [&order[..], &[8]].concat());
        let _ = std::fs::remove_dir_all(&at);
    }

    #[test]
    fn what_is_near_to_what_was_drawn_with_is_compiled_first() {
        let all = [pair(8, 9), pair(1, 9), compute(7), pair(1, 4), pair(1, 2), pair(3, 4)].map(|w| of(&w));
        let drawn = vec![(of(&pair(1, 2)), true), (of(&pair(3, 4)), false)];
        // (In one form drawn with, in the other not yet.)
        let whole = [(1, 2, true), (3, 4, false), (1, 4, false), (1, 2, false), (1, 9, false), (8, 9, false), (7, 0, false)];
        // One faded, so all of its kind may; a compute program draws nothing.
        let masked = [(3, 4, true), (1, 4, true), (1, 9, true), (8, 9, true)];
        let came = in_order(all.to_vec(), drawn, SingleTarget::All);
        assert!(came.is_sorted_by_key(|(when, _)| *when));
        let hashes = |came: Vec<(u8, Wanted)>| hashes(&came.into_iter().map(|(_, of)| of).collect::<Vec<_>>());
        assert_eq!(hashes(came), [&whole[..], &masked].concat());
        // Nothing did, or only what draws into something else.
        assert_eq!(hashes(in_order(vec![of(&pair(1, 2))], Vec::new(), SingleTarget::All)), [(1, 2, false)]);
        let mut other = of(&pair(3, 4));
        other.graphics.as_mut().unwrap().depth_format.0 = 20;
        assert_eq!(hashes(in_order(vec![of(&pair(1, 2))], vec![(other, true)], SingleTarget::All)), [(3, 4, true), (1, 2, false)]);
        // The world's fade in a first start, too.
        let mut world = of(&pair(5, 6));
        let g = world.graphics.as_mut().unwrap();
        g.targets.NumRenderTargets = 3;
        g.targets.RTFormats[..3].iter_mut().zip(WORLD[2]).for_each(|(to, f)| to.0 = *f);
        g.depth_format.0 = WORLD_DEPTH;
        assert_eq!(hashes(in_order(vec![of(&pair(1, 2)), world], Vec::new(), SingleTarget::All)), [(1, 2, false), (5, 6, false), (5, 6, true)]);
        // And what else fades, but only of its own kind: with a mesh program where it is one that does.
        for (mesh, pixel, targets) in FADES {
            let mut p = of(&pair(7, 8));
            if mesh {
                p.mesh = p.vertex.take();
            }
            if !pixel {
                p.pixel = None;
            }
            let g = p.graphics.as_mut().unwrap();
            g.targets.NumRenderTargets = targets.len() as u32;
            g.targets.RTFormats.iter_mut().zip(targets).for_each(|(to, f)| to.0 = *f);
            g.depth_format.0 = WORLD_DEPTH;
            let quads = |p: Pipeline| in_order(vec![p], Vec::new(), SingleTarget::All).iter().filter(|(_, (_, quad))| *quad).count();
            assert_eq!(quads(p.clone()), 1, "{targets:?}");
            (p.mesh, p.vertex) = (p.vertex, p.mesh);
            assert_eq!(quads(p.clone()), 0, "{targets:?}");
            (p.mesh, p.vertex) = (p.vertex, p.mesh);
            p.graphics.as_mut().unwrap().depth_format.0 = 0;
            assert_eq!(quads(p), 0, "{targets:?}");
        }
    }

    #[test]
    fn a_gbuffer_pipeline_also_makes_its_single_target_form() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_COMPARISON_FUNC_LESS, D3D12_CULL_MODE_BACK, D3D12_CULL_MODE_FRONT, D3D12_CULL_MODE_NONE, D3D12_DEPTH_WRITE_MASK_ZERO,
        };
        let mut g = created::plain();
        g.blend.IndependentBlendEnable = true.into();
        g.blend.RenderTarget[4].RenderTargetWriteMask = 3;
        g.blend.RenderTarget[5].RenderTargetWriteMask = 0;
        g.rasterizer.CullMode = D3D12_CULL_MODE_BACK;
        g.depth.DepthEnable = true.into();
        g.depth.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ALL;
        g.depth.DepthFunc = D3D12_COMPARISON_FUNC_GREATER_EQUAL;
        g.depth.StencilEnable = true.into();
        g.depth.StencilReadMask = 0xff;
        g.depth.StencilWriteMask = 0xff;
        g.targets.NumRenderTargets = WORLD[0].len() as u32;
        g.targets.RTFormats[..WORLD[0].len()].iter_mut().zip(WORLD[0]).for_each(|(to, &f)| to.0 = f);
        g.depth_format = DXGI_FORMAT(WORLD_DEPTH);
        let gbuf = Pipeline { compute: None, mesh: Some(0xcac6_0377_6ac9_5242), vertex: None, pixel: Some(0xaa94_c88d_8b9b_6ae6), graphics: Some(g) };

        // The description the engine itself builds for the single-target pass: only targets and depth format differ,
        // and the unused target slots are zeroed so the key and kept name match byte for byte.
        let mut expected = gbuf.clone();
        let eg = expected.graphics.as_mut().unwrap();
        eg.targets = D3D12_RT_FORMAT_ARRAY { NumRenderTargets: 1, ..Default::default() };
        eg.targets.RTFormats[0] = SINGLE_TARGET;
        eg.depth_format = SINGLE_DEPTH;

        let derived = single_target(&gbuf).expect("single-target form");
        assert_eq!(key(&derived, false), key(&expected, false));
        assert_eq!(name_of(&derived, false), name_of(&expected, false));
        assert!(derived.graphics.as_ref().unwrap().targets.RTFormats[1..].iter().all(|f| f.0 == 0));

        // `in_order` adds both the fading form and the single-target form, never a fading copy of the single-target form.
        let order = in_order(vec![gbuf.clone()], Vec::new(), SingleTarget::All);
        assert!(order.is_sorted_by_key(|(when, _)| *when));
        let names: Vec<(u8, Name, bool)> = order.iter().map(|(when, (p, quad))| (*when, name_of(p, *quad), *quad)).collect();
        assert_eq!(
            names,
            [
                (3, name_of(&gbuf, false), false),
                (4, name_of(&gbuf, true), true),
                (4, name_of(&expected, false), false),
            ]
        );

        // Already in `all` or `drawn`: kept once, not added a second time.
        let count_of = |order: &[(u8, Wanted)], want: Name| order.iter().filter(|(_, (p, quad))| name_of(p, *quad) == want).count();
        assert_eq!(count_of(&in_order(vec![gbuf.clone(), expected.clone()], Vec::new(), SingleTarget::All), name_of(&expected, false)), 1);
        assert_eq!(count_of(&in_order(vec![gbuf.clone()], vec![(expected.clone(), false)], SingleTarget::All), name_of(&expected, false)), 1);

        // `SingleTarget::None` adds none; `SingleTarget::Drawn` adds only pairs that stand in `drawn` (also from another pass or quad form).
        assert_eq!(count_of(&in_order(vec![gbuf.clone()], Vec::new(), SingleTarget::None), name_of(&expected, false)), 0);
        assert_eq!(count_of(&in_order(vec![gbuf.clone()], Vec::new(), SingleTarget::Drawn), name_of(&expected, false)), 0);
        assert_eq!(count_of(&in_order(Vec::new(), vec![(gbuf.clone(), false)], SingleTarget::Drawn), name_of(&expected, false)), 1);
        assert_eq!(count_of(&in_order(vec![gbuf.clone()], vec![(gbuf.clone(), true)], SingleTarget::Drawn), name_of(&expected, false)), 1);
        let mut unseen = gbuf.clone();
        unseen.pixel = Some(0x1111_2222_3333_4444);
        let unseen_single = single_target(&unseen).unwrap();
        let mut other_pass = gbuf.clone();
        other_pass.graphics.as_mut().unwrap().depth_format = DXGI_FORMAT(0);
        let drawn_order = in_order(vec![gbuf.clone(), unseen], vec![(other_pass, false)], SingleTarget::Drawn);
        assert_eq!(count_of(&drawn_order, name_of(&expected, false)), 1);
        assert_eq!(count_of(&drawn_order, name_of(&unseen_single, false)), 0);

        // Front-culled and unculled G-buffer pipelines are also drawn in the pass.
        for cull in [D3D12_CULL_MODE_BACK, D3D12_CULL_MODE_FRONT, D3D12_CULL_MODE_NONE] {
            let mut p = gbuf.clone();
            p.graphics.as_mut().unwrap().rasterizer.CullMode = cull;
            assert!(single_target(&p).is_some(), "{cull:?}");
        }

        // Everything outside that G-buffer state stays as it is.
        let changes: &[fn(&mut Pipeline)] = &[
            |p| (p.vertex, p.mesh) = (p.mesh, None),
            |p| p.pixel = None,
            |p| (p.compute, p.mesh, p.pixel, p.graphics) = (Some(1), None, None, None),
            |p| p.graphics.as_mut().unwrap().targets.RTFormats[4] = DXGI_FORMAT(28),
            |p| p.graphics.as_mut().unwrap().targets.NumRenderTargets = 3,
            |p| p.graphics.as_mut().unwrap().depth_format = SINGLE_DEPTH,
            |p| p.graphics.as_mut().unwrap().samples.Count = 4,
            |p| p.graphics.as_mut().unwrap().samples.Quality = 1,
            |p| p.graphics.as_mut().unwrap().depth.DepthEnable = false.into(),
            |p| p.graphics.as_mut().unwrap().depth.DepthWriteMask = D3D12_DEPTH_WRITE_MASK_ZERO,
            |p| p.graphics.as_mut().unwrap().depth.DepthFunc = D3D12_COMPARISON_FUNC_LESS,
            |p| p.graphics.as_mut().unwrap().depth.StencilEnable = false.into(),
            |p| p.graphics.as_mut().unwrap().depth.StencilReadMask = 0x80,
            |p| p.graphics.as_mut().unwrap().depth.StencilWriteMask = 0x4f,
        ];
        for change in changes {
            let mut p = gbuf.clone();
            change(&mut p);
            assert!(single_target(&p).is_none());
        }
    }

    #[test]
    fn single_target_rule_goes_by_card_threads_memory_and_switch() {
        const MIB: u64 = 1 << 20;
        const GIB: u64 = 1 << 30;
        // Non-NVIDIA, Wine, or the switch off: none, whatever threads and memory the PC has.
        assert_eq!(SingleTarget::of(false, false, 16, 64 * GIB, true), SingleTarget::None);
        assert_eq!(SingleTarget::of(true, true, 16, 64 * GIB, true), SingleTarget::None);
        assert_eq!(SingleTarget::of(true, false, 16, 64 * GIB, false), SingleTarget::None);
        // NVIDIA on Windows: needs 8 fast threads or more and more than 16 GiB for all; else only pairs in `drawn`/`usual`.
        for threads in [1, 4, 6, 7] {
            assert_eq!(SingleTarget::of(true, false, threads, 32 * GIB, true), SingleTarget::Drawn, "{threads} threads");
        }
        for threads in [8, 12, 16] {
            assert_eq!(SingleTarget::of(true, false, threads, 32 * GIB, true), SingleTarget::All, "{threads} threads");
        }
        for memory in [0, 8 * GIB, 12 * GIB, 16_000 * MIB, 16 * GIB, 16 * GIB + 512 * MIB] {
            assert_eq!(SingleTarget::of(true, false, 8, memory, true), SingleTarget::Drawn, "{memory} bytes");
        }
        for memory in [20 * GIB, 24 * GIB, 32 * GIB, 64 * GIB] {
            assert_eq!(SingleTarget::of(true, false, 8, memory, true), SingleTarget::All, "{memory} bytes");
        }
        assert_eq!(SingleTarget::of(true, false, 4, 8 * GIB, true), SingleTarget::Drawn);
    }

    #[test]
    fn a_radeon_gets_the_single_target_forms_of_what_was_drawn_only_when_asked() {
        // Asked for, under Windows, and the switch for every card not off: what was drawn with, never all.
        assert_eq!(SingleTarget::of_a_radeon(true, false, true), SingleTarget::Drawn);
        // Not asked for: nothing, as before. Under Wine, or with the switch for every card off: nothing either.
        for (asked, wine, on) in [(false, false, true), (false, true, true), (false, false, false), (true, true, true), (true, false, false), (true, true, false)] {
            assert_eq!(SingleTarget::of_a_radeon(asked, wine, on), SingleTarget::None, "{asked} {wine} {on}");
        }
        // (The rule for the other cards is as it was: another maker's card gets none, whatever the PC has.)
        assert_eq!(SingleTarget::of(false, false, 16, 64 << 30, true), SingleTarget::None);
    }

    #[test]
    fn beside_near_is_bounded_nearest_first_and_cools_down_per_entry() {
        let list: Vec<Wanted> = (1..=140u64).map(|h| (of(&compute(h)), false)).collect();
        let beside = Beside::of(list.clone());
        let id = |(p, _): &Wanted| p.compute.unwrap();
        // Centered around index 63 (a 64-chunk boundary where stock `beside` returns 128): returns at most 16 nearest, skipping index 63 itself.
        let at63 = name_of(&list[63].0, false);
        let first: Vec<u64> = beside.beside_near(at63, 1, 60).into_iter().map(id).collect();
        assert_eq!(first.len(), CALM_REACH * 2);
        assert_eq!(&first[..4], &[65, 63, 66, 62]);
        assert!(!first.contains(&64));
        // An overlapping miss 3 entries away within cooldown only yields the 3 newly reached entries (and skips already-missed index 63).
        let at66 = name_of(&list[66].0, false);
        let overlap: Vec<u64> = beside.beside_near(at66, 2, 60).into_iter().map(id).collect();
        assert_eq!(overlap, vec![73, 74, 75]);
        // Past cooldown (turn 63 > 2 + 60), the window opens again; unknown name yields nothing.
        assert_eq!(beside.beside_near(at63, 63, 60).len(), CALM_REACH * 2);
        assert!(beside.beside_near(name_of(&of(&compute(999)), false), 63, 60).is_empty());
    }

    #[test]
    fn beside_near_within_widens_nearest_first_with_per_entry_cooldown() {
        let list: Vec<Wanted> = (1..=140u64).map(|h| (of(&compute(h)), false)).collect();
        let beside = Beside::of(list.clone());
        let id = |(p, _): &Wanted| p.compute.unwrap();
        let at63 = name_of(&list[63].0, false);
        let wide: Vec<u64> = beside.beside_near_within(at63, 1, 60, WARM_REACH).into_iter().map(id).collect();
        assert_eq!(wide.len(), WARM_REACH * 2);
        assert_eq!(&wide[..4], &[65, 63, 66, 62]);
        assert!(!wide.contains(&64));
        // Edge index 0 clamps cleanly without underflow.
        let at0 = name_of(&list[0].0, false);
        assert_eq!(beside.beside_near_within(at0, 1, 60, WARM_REACH).len(), WARM_REACH);
    }
}
