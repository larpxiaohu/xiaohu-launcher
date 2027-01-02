//! The recorder's part of [`super::super::rays`]: structures are built, brought up to date, made smaller, and bound.
use super::super::careful::{self, Part};
use super::super::rays::{self, ALLOW_COMPACTION, ALLOW_UPDATE, Built, Geometry, Inputs, NOWHERE, PACKED_HEAD, Place, Program as Step, SMALL_HEAD, TOP, Waits};
use super::super::records;
use super::*;
use crate::engine::parts::{RAY_BUILDS_FAST, RAY_FAR_BEAT, RAY_LENGTHS_KEPT, RAY_REFIT_CULL};
use crate::system::pieces;

/// Room for builds to work in, at first. A build that needs more gets it.
const BENCH: u64 = 32 << 20;
/// The same with [`rays::small_bench`].
const SMALL: u64 = 8 << 20;
/// A larger one, made for one large build, goes when none has asked for so much in that time (`XIAOHU_NATIVE_RAY_BENCH_SHRINK=1`, off by default).
const LARGE_FOR: Duration = Duration::from_secs(20);
/// Threads of a group of our programs, and what one thread of the unpacking of triangles does.
const THREADS: u32 = 64;
const TRIANGLES_A_THREAD: u32 = 2;

fn shrink_bench() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_RAY_BENCH_SHRINK");
        if on {
            tracing::info!("PC renderer: oversized ray build buffers shrink back after {} s (XIAOHU_NATIVE_RAY_BENCH_SHRINK=1)", LARGE_FOR.as_secs());
        }
        on
    })
}

/// Pure predicate for whether a bench of capacity `cap` with `used` bytes should be replaced for a build of `bytes`.
fn bench_is_over(bytes: u64, used: u64, cap: u64, base: u64, large: Instant, now: Instant, shrink: bool) -> bool {
    bytes > cap || (shrink && used == 0 && cap > base && bytes <= base && now.saturating_duration_since(large) >= LARGE_FOR)
}

/// Memory of the card's for what lies between the engine's data and a structure: unpacked triangles and corners, the builder's own notes, and
/// the sizes structures can be made smaller to. What one build wrote there is of no use to the next.
pub(super) struct Bench {
    buffer: ID3D12Resource,
    va: u64,
    bytes: u64,
    used: u64,
    /// When a build asked for more than the baseline bench size last.
    large: Instant,
}

impl Bench {
    /// Whether another buffer should take its place for a build of `bytes`.
    fn is_over(&self, bytes: u64, base: u64, now: Instant, shrink: bool) -> bool {
        bench_is_over(bytes, self.used, self.bytes, base, self.large, now, shrink)
    }
}

/// A structure the engine wants built.
struct Job {
    of: Inputs,
    to: u64,
    /// It is there already and its corners moved.
    again: bool,
    /// The engine's buffer that takes the size it can be made smaller to (0: none).
    size_to: usize,
    of_file: bool,
}

/// One of our programs, with what it reads and writes.
struct Run {
    step: Step,
    words: Vec<u32>,
    from: [u64; 2],
    to: u64,
    /// The second thing it writes, if it does.
    beside: u64,
    groups: u32,
}

/// Builds that can run beside each other, and what has to run before them.
#[derive(Default)]
struct Batch {
    unpacking: Vec<Run>,
    /// What reads the same as the builds.
    beside: Vec<Run>,
    builds: Vec<Build>,
    /// With [`unpacks_once`]: which of `unpacking` reads from an address first.
    unpacked: HashMap<u64, usize>,
}

/// `XIAOHU_NATIVE_RAY_UNPACK_ONCE=1` (off until it is measured): what builds beside each other read alike is unpacked once, and all triangles before all
/// corners, so that the card changes our program once and not for every buffer. The builds get the same bytes.
fn unpacks_once() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_RAY_UNPACK_ONCE");
        if on {
            tracing::info!("PC renderer: what structures for rays are built of is unpacked once for all that read it (XIAOHU_NATIVE_RAY_UNPACK_ONCE)");
        }
        on
    })
}

impl Batch {
    /// Where the same bytes are unpacked in the same way already, for a build of this batch. (What comes out depends on the program, its words and where it
    /// reads, and on nothing else; the bench does not begin anew before the batch is through.)
    fn unpacked_at(&self, step: Step, words: &[u32], from: u64) -> Option<u64> {
        let run = &self.unpacking[*self.unpacked.get(&from)?];
        (run.step == step && run.from == [from; 2] && run.words == words).then_some(run.to)
    }

    /// Has `run` unpack, and with `once` for others of this batch, too.
    fn unpack(&mut self, run: Run, once: bool) {
        if once {
            self.unpacked.entry(run.from[0]).or_insert(self.unpacking.len());
        }
        self.unpacking.push(run);
    }
}

/// Those of one program behind each other. (Each writes room of its own and none reads what another wrote: any order will do.)
fn in_rows(runs: &mut [Run]) {
    runs.sort_by_key(|run| run.step as u8);
}

struct Build {
    to: u64,
    /// Where it lies. (`to` may be a name: [`rays::Rays::lies`].)
    at: u64,
    of: Inputs,
    /// Resolved D3D12 build flags for this build (after any live-toggle room fallback).
    flags: u32,
    again: bool,
    /// The engine does not know of it ([`Recorder::again`]).
    ours: bool,
    /// Instances, where they are on the card.
    instances: u64,
    geometries: Vec<D3D12_RAYTRACING_GEOMETRY_DESC>,
    notes: u64,
    /// Where on the bench its smaller size goes, and who reads it.
    size: Option<(u64, SizeTo)>,
}

/// Who reads how small a structure can be.
#[derive(Clone)]
enum SizeTo {
    /// The engine: a buffer object of its own.
    Engine(usize),
    /// We ([`rays::Rays::asks_small`]): a buffer, and where in it.
    Us(ID3D12Resource, u64),
}

/// What the clock calls builds that run beside each other: for each whether it is of instances, and whether it is there already. (`parts`: [`clock::in_parts`].)
fn called(builds: impl Iterator<Item = (bool, bool)>, parts: bool) -> (u64, &'static str) {
    if !parts {
        return (clock::STRUCTURES, "structures for rays");
    }
    let (mut tops, mut new, mut moved) = (false, false, false);
    for (top, again) in builds {
        *(if top {
            &mut tops
        } else if again {
            &mut moved
        } else {
            &mut new
        }) = true;
    }
    match (tops, new, moved) {
        (true, false, false) => (clock::TOPS, "structures for rays: of instances"),
        (false, true, false) => (clock::NEW_ONES, "structures for rays: new ones"),
        (false, false, true) => (clock::MOVED_ONES, "structures for rays: brought up to date"),
        (false, true, true) => (clock::NEW_AND_MOVED, "structures for rays: new ones and others brought up to date"),
        // (The engine asks for those of instances by themselves.)
        _ => (clock::STRUCTURES, "structures for rays"),
    }
}

/// An address on the card as our programs take one: on 16 bytes, and what is left of it.
fn split(va: u64) -> (u64, u32) {
    (va & !15, (va & 15) as u32)
}

impl Recorder {
    /// The engine builds structures: for each its record (its sizes, the buffer for its smaller size, what it is made of), where it goes, and
    /// whether it is there already (empty: none of them).
    ///
    /// # Safety
    /// As [`Recorder::begin`]; records of the engine's.
    pub(crate) unsafe fn build(&mut self, records: &[usize], to: &[u64], again: &[u8]) {
        if records.is_empty() || !self.shared().rays.on() {
            return;
        }
        let job = |(i, (&record, &to)): (usize, (&usize, &u64))| {
            let again = again.get(i).is_some_and(|&a| a != 0);
            // SAFETY: the caller's.
            let (of, size_to) = unsafe { (get::<Inputs>(record + 0x28), get::<usize>(record + 0x20)) };
            let small = !again && of.kind != TOP && of.flags & ALLOW_COMPACTION != 0;
            Job { of, to, again, size_to: if small { size_to } else { 0 }, of_file: false }
        };
        let jobs: Vec<Job> = records.iter().zip(to).enumerate().map(job).collect();
        // SAFETY: the caller's.
        unsafe { self.structures(&jobs) };
    }

    /// The engine unpacks structures of the game's files: they are built out of the geometry that came with them.
    ///
    /// # Safety
    /// As [`Self::build`].
    pub(crate) unsafe fn unpack(&mut self, to: &[u64], records: &[usize]) {
        if records.is_empty() || !self.shared().rays.on() {
            return;
        }
        let known = records.iter().zip(to).filter(|(record, to)| **record != 0 && **to != 0);
        let rays = &self.shared().rays;
        // SAFETY: the caller's.
        let jobs: Vec<Job> =
            known.map(|(&record, &to)| Job { of: rays.of_file_at(to, unsafe { get(record + 0x28) }), to, again: false, size_to: 0, of_file: true }).collect();
        // SAFETY: the caller's.
        unsafe { self.structures(&jobs) };
    }

    /// The engine makes structures smaller: from where, to where.
    ///
    /// # Safety
    /// As [`Recorder::begin`].
    pub(crate) unsafe fn make_small(&mut self, from: &[u64], to: &[u64]) {
        // SAFETY: the caller's, all the way down.
        unsafe {
            if from.is_empty() || !self.shared().rays.on() || !self.begin() {
                return;
            }
            self.barriers();
            let r = self.shared();
            let list = self.list();
            let (kind, name) = if clock::in_parts() { (clock::SMALLER, "structures for rays: made smaller") } else { (clock::STRUCTURES, "structures for rays") };
            self.mark(kind, || name.into());
            self.tracker.memory();
            self.tracker.emit(&list);
            let waits = r.rays.effective_waits();
            r.rays.flush_places(&list, waits);
            if rays::exact_barriers() {
                rays::before_build_barrier(&list);
            }
            for (&from, &to) in from.iter().zip(to) {
                let (Some((_, Some(source))), Some((room, _))) = (r.rays.at(from), r.rays.at(to)) else {
                    r.why("a structure to be made smaller that was never built, or has no memory of ours");
                    continue;
                };
                if source.flags & ALLOW_COMPACTION == 0 || source.small {
                    r.why("a structure to be made smaller that was not built for it");
                    self.structures(&[Job { of: Inputs::of_nothing(), to, again: false, size_to: 0, of_file: false }]);
                    continue;
                }
                debug_assert!(room != 0);
                let from_there = r.rays.lies(from).map_or(from, |(at, _)| at);
                list.CopyRaytracingAccelerationStructure(to, from_there, D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT);
                r.rays.made_small(from, to);
                if let Some(watch) = &r.rays.watch {
                    watch.uses(from, self.began, "copies it");
                    watch.builds(to, self.began);
                }
                r.rays.counts.made_small.fetch_add(1, Relaxed);
            }
            let noted = rays::note_with(&list, waits, &to.iter().flat_map(|&to| r.rays.overlaid(to).into_iter().chain(r.rays.noted(to, false))).collect::<Vec<_>>());
            rays::wait(&list, waits, if noted { Place::DoneWithNotes } else { Place::Done });
            self.tracker.memory();
            self.worked = true;
        }
    }

    /// The structure an entry of a table names, and the one a program gets for it: the same, or one we built since. One that was never built is one with
    /// nothing in it.
    ///
    /// # Safety
    /// As [`Recorder::begin`].
    pub(super) unsafe fn structure_of(&mut self, n: usize, i: usize, entry: u32) -> [u64; 2] {
        let r = self.shared();
        // SAFETY: the caller's.
        match unsafe { self.structure_named(n, i, entry) } {
            Some(at) if r.rays.at(at).is_some_and(|(_, built)| built.is_some()) => match r.rays.reads(at, self.number) {
                Some(shown) => {
                    if let Some(watch) = &r.rays.watch {
                        watch.traced(shown, self.began);
                    }
                    [at, shown]
                }
                None => {
                    r.why("a structure of instances from long ago");
                    [r.rays.nothing; 2]
                }
            },
            // (Nothing is shown there, or nobody built it. While a world loads the engine's programs name structures it has memory for and has never
            // had built: there is nothing in them.)
            other => {
                if let Some(at) = other
                    && r.rays.on()
                {
                    if r.rays.at(at).is_some() {
                        r.rays.counts.early.fetch_add(1, Relaxed);
                    } else {
                        r.why_of("a structure for rays where none has memory", || format!("{at:#x}"));
                    }
                }
                [r.rays.nothing; 2]
            }
        }
    }

    /// Combined structure + places lookup with a per-list cache keyed by [`Rays::generation`] (`XIAOHU_NATIVE_PC_FAST_STAGE=1`).
    ///
    /// # Safety
    /// As [`Recorder::begin`].
    pub(super) unsafe fn structure_with_places(&mut self, n: usize, i: usize, entry: u32, want_places: bool) -> (u64, u64, Option<u64>) {
        let r = self.shared();
        // SAFETY: the caller's.
        let Some(at) = (unsafe { self.structure_named(n, i, entry) }) else {
            return (r.rays.nothing, r.rays.nothing, None);
        };
        let generation = r.rays.generation();
        if self.ray_cache.0 == generation {
            let count = usize::from(self.ray_cache.2);
            for &(cached_at, shown, beside) in &self.ray_cache.1[..count] {
                if cached_at == at {
                    return (at, shown, if want_places { beside } else { None });
                }
            }
        } else {
            (self.ray_cache.0, self.ray_cache.2) = (generation, 0);
        }
        let res = r.rays.resolve(at, self.number);
        if res.built {
            return match res.shown {
                Some(shown) => {
                    if let Some(watch) = &r.rays.watch {
                        watch.traced(shown, self.began);
                    }
                    if res.cacheable {
                        let count = usize::from(self.ray_cache.2);
                        if count < self.ray_cache.1.len() {
                            self.ray_cache.1[count] = (at, shown, res.beside);
                            self.ray_cache.2 = (count + 1) as u8;
                        } else {
                            self.ray_cache.1.copy_within(1.., 0);
                            self.ray_cache.1[3] = (at, shown, res.beside);
                        }
                    }
                    (at, shown, if want_places { res.beside } else { None })
                }
                None => {
                    r.why("a structure of instances from long ago");
                    (r.rays.nothing, r.rays.nothing, None)
                }
            };
        }
        if r.rays.on() {
            if res.in_field {
                r.rays.counts.early.fetch_add(1, Relaxed);
            } else {
                r.why_of("a structure for rays where none has memory", || format!("{at:#x}"));
            }
        }
        (r.rays.nothing, r.rays.nothing, None)
    }

    /// Whether a program of `plan` names a structure that was never built, on a card that must not begin a ray for it then
    /// ([`Rays::waits_for_the_first_build`]). It is counted as in [`Self::structure_of`], which is not asked for it any more.
    ///
    /// # Safety
    /// As [`Recorder::begin`]; the tables are up to date.
    pub(super) unsafe fn asks_too_early(&mut self, n: usize, roots: &Roots, plan: &Plan) -> bool {
        let r = self.shared();
        if !r.rays.waits_for_the_first_build() || runs_unbuilt(self.hashes()[0], careful::on(Part::Unbuilt)) {
            return false;
        }
        for v in plan.stages.iter().flat_map(|stage| &stage.structures) {
            let Some(i) = roots.table_at(v.slot) else { continue };
            // SAFETY: the caller's.
            let Some(at) = (unsafe { self.structure_named(n, i, v.entry) }) else { continue };
            if matches!(r.rays.at(at), Some((_, None))) {
                r.rays.counts.early.fetch_add(1, Relaxed);
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    tracing::info!(
                        "PC renderer: {} is left out, for the structure for rays at {at:#x} was not built yet; so is every pass before a first build \
                         (XIAOHU_NATIVE_RADEON_UNBUILT=0: they run)",
                        self.program.as_ref().map(|(_, p)| p.names()).unwrap_or_default()
                    );
                });
                return true;
            }
        }
        false
    }

    /// The address in the record there, whether something is built at it or not.
    ///
    /// # Safety
    /// As [`Recorder::begin`].
    pub(super) unsafe fn structure_named(&mut self, n: usize, i: usize, entry: u32) -> Option<u64> {
        // SAFETY: the caller's; a record of ours has eight words.
        let at = unsafe {
            let record = self.cell(n, i, entry).record;
            if record == 0 { None } else { records::structure_of(&get::<records::Words>(record as usize)) }
        };
        at.filter(|&at| at != 0)
    }

    unsafe fn structures(&mut self, jobs: &[Job]) {
        // SAFETY: the caller's, all the way down.
        unsafe {
            if jobs.is_empty() || !self.shared().rays.on() || !self.begin() {
                return;
            }
            self.ray_cache.2 = 0;
            self.barriers();
            self.puts_together(true);
            let r = self.shared();
            self.move_small();
            let mut batch = Batch::default();
            for job in jobs {
                if let Err(why) = self.prepare(&mut batch, job) {
                    if r.rays.at(job.to).is_none() {
                        r.why_of(&why, || format!("{}: {} of {}{}", r.rays.whereabouts(job.to), if job.of.kind == TOP { "instances" } else { "geometries" }, job.of.count, if job.again { ", again" } else { "" }));
                    } else {
                        r.why(&why);
                    }
                    // Rays may come to it nevertheless: then there is nothing in it.
                    if empty_instead(&job.of, r.rays.at(job.to), r.rays.least) {
                        let _ = self.prepare(&mut batch, &Job { of: Inputs::of_nothing(), to: job.to, again: false, size_to: 0, of_file: false });
                    }
                }
            }
            self.finish(&mut batch);
            // (Behind the wait for all that is built here: builds of one batch run beside each other, and what these name may be among them.)
            self.again(&mut batch);
            self.finish(&mut batch);
            if listing::rays() {
                for job in jobs.iter().filter(|j| j.of.kind == TOP) {
                    let mut instances = vec![0u8; 64 * job.of.count as usize];
                    if r.space.read(r.space.title_address(job.of.at), instances.as_mut_ptr(), instances.len() as u64) {
                        listing::lay(format!("-top-{:x}.bin", job.to), instances);
                    }
                }
            }
            if listing::on() {
                let pipe = if self.compute_queue { Pipe::Async } else { Pipe::Compute };
                let what: Vec<String> = jobs.iter().map(|j| format!("{:#x}{} of {}", j.to, if j.again { " again" } else { "" }, j.of.count)).collect();
                self.write_down(pipe, &format!("structures {}", what.join(", ")), None, None, None);
            }
        }
    }

    /// Structures of files that were built some frames ago and whose smaller size is known are copied to where they stay.
    ///
    /// # Safety
    /// As [`Recorder::begin`], behind it.
    unsafe fn move_small(&mut self) {
        let moves = self.shared().rays.moves(self.number);
        if moves.is_empty() {
            return;
        }
        let r = self.shared();
        let list = self.list();
        self.mark(clock::STRUCTURES, || "structures for rays".into());
        self.tracker.memory();
        self.tracker.emit(&list);
        if rays::exact_barriers() {
            rays::before_build_barrier(&list);
        }
        for (from, to) in moves {
            // SAFETY: the caller's list; a structure built for it by a list that ran, and memory of the size the card said.
            unsafe { list.CopyRaytracingAccelerationStructure(to, from, D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT) };
        }
        rays::wait(&list, r.rays.effective_waits(), Place::Done);
        self.tracker.memory();
        self.worked = true;
    }

    /// Structures of instances the engine no longer has built are built again of what is kept of them: files have moved since, and their old places wait for
    /// these. Programs get the new one some frames after its list was handed over ([`rays::Rays::reads`]).
    ///
    /// # Safety
    /// As [`Recorder::begin`], behind it.
    unsafe fn again(&mut self, batch: &mut Batch) {
        let r = self.shared();
        let all = &r.rays;
        for stale in all.stale() {
            let Some(of) = all.kept_of(stale) else { continue };
            let [bytes, notes, _] = all.sizes(&of, &[]);
            let descriptions = 64 * u64::from(of.count);
            // SAFETY: the caller's. (Nothing else is built where this one goes.)
            if unsafe { self.make_room(batch, notes + 512 + descriptions, 0) }.is_err() {
                continue;
            }
            let Some((kept, to)) = all.again_at(stale, bytes, self.number) else { continue };
            let instances = self.bench(descriptions);
            batch.unpacking.push(self.descriptions(&kept.of, all.pool() + kept.place, descriptions, NOWHERE, instances, true));
            let notes = self.bench(notes);
            all.tells_of_ours(&kept, to, self.began);
            batch.builds.push(Build { to, at: to, of: kept.of, flags: kept.of.wanted(), again: false, ours: true, instances, geometries: Vec::new(), notes, size: None });
        }
    }

    /// The addresses of the structures some instances name, as the engine wrote them. `None`: they cannot be read.
    ///
    /// # Safety
    /// As [`Self::prepare`].
    unsafe fn named_by(&self, of: &Inputs) -> Option<Vec<u64>> {
        let r = self.shared();
        let mut all = vec![[0u32; 16]; of.count as usize];
        // SAFETY: our own words, as many as are asked for; the engine is through with the descriptions.
        let there = unsafe { r.space.read(r.space.title_address(of.at), all.as_mut_ptr().cast(), 64 * u64::from(of.count)) };
        there.then(|| all.iter().map(|d| u64::from(d[14]) | u64::from(d[15]) << 32).collect())
    }

    /// Our program that copies descriptions of instances to `to`, without those of structures nobody built. `place`: where in the pool each one's triangles are
    /// said to be. `there`: with where each structure lies, for a build, or else with its name. `from_bytes`: backed bytes readable from `from` on.
    fn descriptions(&self, of: &Inputs, from: u64, from_bytes: u64, place: u32, to: u64, there: bool) -> Run {
        let all = &self.shared().rays;
        let (table, [low, high, entries, names]) = all.places();
        let (from, at) = split(from);
        let end = end_of_shown(at, 64 * u64::from(of.count), from_bytes);
        let words = vec![of.count, at, place, low, high, entries, if there { names } else { 0 }, end];
        // (Where nobody asks for the places the program writes nothing into the first of its two. The pool is not bound there then: it may be what is read, and
        // Direct3D does not take one buffer for both at once.)
        let first = if place == NOWHERE { to } else { all.pool() };
        Run { step: Step::Instances, words, from: [from, table], to: first, beside: to, groups: of.count.div_ceil(THREADS) }
    }

    /// Keeps all that rays can hit for files beside the frame's list, if it is wanted ([`listing::rays`]).
    ///
    /// # Safety
    /// As [`Recorder::begin`].
    pub(crate) unsafe fn keep_rays(&mut self) {
        // SAFETY: the caller's; buffers that live as long as the renderer.
        unsafe {
            if !listing::rays() || !self.begin() {
                return;
            }
            self.barriers();
            let (list, r) = (self.list(), self.shared());
            self.tracker.memory();
            self.tracker.emit(&list);
            for (end, buffer, bytes) in r.rays.all() {
                listing::keep(&list, &r.device, end.into(), buffer, 0, bytes);
            }
            listing::lay("-structures.txt".into(), r.rays.text().into_bytes());
            listing::lay("-past.txt".into(), r.rays.past().into_bytes());
            self.tracker.memory();
            self.worked = true;
        }
    }

    /// The card's address and contiguous backed length of bytes of the engine's (`(0, 0)`: they are nowhere or incomplete).
    fn on_card(&self, address: u64, len: u64) -> (u64, u64) {
        let space = &self.shared().space;
        let address = space.title_address(address);
        if address == 0 || len == 0 {
            return (0, 0);
        }
        // (Vertices that rest come back as for a draw. Without this they would be copied for now, below, for every build again, and never come back.)
        if space.rests.reached(address, len) {
            super::super::buffers::wakes(space, address, len);
        }
        if (!space.backed(address, len) || space.is_copy(address, len)) && (pieces::around(address as usize).is_none() || space.is_window_backed(address)) {
            // (Streamed memory, or crossing past card-backed window granules: see [`Space::copy_for_now`](super::super::space::Space::copy_for_now).)
            if let Err(why) = space.copy_for_now(address, len) {
                self.shared().why_of("a ray structure's input is gone", || why.clone());
                return (0, 0);
            }
        } else {
            self.reach("a ray structure's input", address, len);
        }
        // Round up to 4 bytes within the same 64 KiB tile so dword-aligned shader loads can read the tail cleanly.
        let pad_len = address.saturating_add(len).next_multiple_of(4).saturating_sub(address);
        let backed = space.backed_len(address, pad_len);
        if backed < len {
            self.shared().why_of("a ray structure's input goes past what the card is shown", || format!("{len} bytes at {address:#x} ({backed} backed)"));
            return (0, 0);
        }
        let va = space.va(address);
        if va == 0 { (0, 0) } else { (va, backed) }
    }

    /// True (or safely upper-bounded) byte length of a `PACKED` index buffer before showing it to the card, and whether it is the true one
    /// ([`Geometry::packed_length`]). (Dear, for each geometry in every frame: the title's buffers are looked through for the one it lies in, among 84,000 of
    /// them, and where that one ends before the bound does, through all the large ones and all that are shown in place; its head and blocks are read.)
    fn packed_input_bytes(&self, g: &Geometry) -> (u64, bool) {
        let space = &self.shared().space;
        let address = space.title_address(g.numbers_at());
        if address == 0 {
            return (g.bytes()[0], false);
        }
        let cap = |enough| super::super::hooks::buffer_room(address, enough)
            .or_else(|| pieces::around(address as usize).map(|p| (p.to as u64).saturating_sub(address)))
            .or_else(|| {
                if space.backed(address, PACKED_HEAD) && !super::super::files::copied(address, &mut [0]) {
                    Some(space.backed_len(address, super::super::space::STEP))
                } else {
                    committed_room(address)
                }
            });
        g.packed_length(
            address,
            |at, buf| {
                // SAFETY: `buf` has room for `buf.len()` bytes; `space.read` and `files::copied` validate readability.
                let from_space = unsafe { space.read(at, buf.as_mut_ptr(), buf.len() as u64) };
                from_space || super::super::files::copied(at, buf)
            },
            cap,
        )
    }

    /// Room on the bench, which was seen to have it.
    fn bench(&mut self, bytes: u64) -> u64 {
        let b = self.bench.as_mut().expect("a bench");
        let at = b.used;
        b.used = (at + bytes).next_multiple_of(256);
        debug_assert!(b.used <= b.bytes);
        b.va + at
    }

    /// Adds a job to those that can run beside each other. What is in the way of it runs first.
    unsafe fn prepare(&mut self, batch: &mut Batch, job: &Job) -> Result<(), String> {
        let r = self.shared();
        let all = &r.rays;
        let (room, before) = all.at(job.to).ok_or("a structure without memory of ours")?;
        if job.of_file && all.gets_small(job.to) {
            return Err("a structure of a file that is there already".into());
        }
        let top = job.of.kind == TOP;
        // SAFETY: the caller's: geometry the engine has described.
        let geometries = unsafe { job.of.geometries() };
        let raw_flags = job.of.wanted_raw();
        let mut flags = job.of.wanted();
        let mut promoted = !top && !job.of_file && flags != raw_flags;
        let mut sum = job.of.sum_with(flags, &geometries);
        let again = job.again
            && before.is_some_and(|b| {
                b.sum == sum
                    && b.flags & ALLOW_UPDATE != 0
                    && all.may_be_updated(top, b.flags, flags)
                    && (top || all.source_submitted(job.to, self.number))
            });
        // (Far away, behind the camera, or tiny: every second to fourth time. What is there is whole and is what its kept triangles are of.)
        let skip_refit = if !top && again {
            if RAY_REFIT_CULL.on() {
                !crate::script_watch::cutscene_plays() && all.cull_rests(job.to)
            } else if RAY_FAR_BEAT.on() {
                all.rests(job.to)
            } else {
                false
            }
        } else {
            false
        };
        if skip_refit {
            return Ok(());
        }
        // Skip `GetRaytracingAccelerationStructurePrebuildInfo` on identical bottom-level `PERFORM_UPDATE` refits when enabled:
        // for `!top`, `before.sum == sum` guarantees geometry count, flags, formats, and vertex/index counts match.
        let scratch_cache_on = all.scratch_cache();
        let cache_on = all.refit_cache();
        let (update_scratch, notes) = if scratch_cache_on && !top && again && let Some(b) = before && b.update_scratch != 0 {
            (b.update_scratch, b.update_scratch.max(256).next_multiple_of(256))
        } else {
            // (Asked now: what the engine was told once may have been for fewer instances.)
            let mut sizes = all.sizes_with(&job.of, flags, &geometries);
            if !again && sizes[0] > room && promoted {
                // Engine sized this allocation before a live `ray_still_trace` turn began; keep its original flags.
                flags = raw_flags;
                promoted = false;
                sum = job.of.sum_with(flags, &geometries);
                all.counts.still_trace_fallback.fetch_add(1, Relaxed);
                sizes = all.sizes_with(&job.of, flags, &geometries);
            }
            if !again && sizes[0] > room {
                return Err("a structure that takes more than its memory".into());
            }
            (if top { 0 } else { sizes[2] }, sizes[if again { 2 } else { 1 }].max(256).next_multiple_of(256))
        };

        // Where everything is, before anything is written down of it.
        let (instances, instances_backed) = if top && job.of.count != 0 {
            self.on_card(job.of.at, 64 * u64::from(job.of.count))
        } else {
            (0, 0)
        };
        if top && job.of.count != 0 && instances == 0 {
            return Err("a structure whose instances are nowhere".into());
        }
        if top && RAY_REFIT_CULL.on() && let Some((first, many)) = all.cull_window(job.of.count) {
            let mut these = [[0u32; 16]; rays::FAR_CULL_PIECE];
            let from = r.space.title_address(job.of.at + 64 * u64::from(first));
            // SAFETY: our own words, as many as are asked for; the engine is through with the descriptions.
            if unsafe { r.space.read(from, these.as_mut_ptr().cast(), 64 * many as u64) } {
                all.cull_seen(job.of.count, &these[..many]);
            }
        }
        if top && !RAY_REFIT_CULL.on() && RAY_FAR_BEAT.on() && let Some((first, many)) = all.far_window(job.of.count) {
            let mut these = [[0u32; 16]; rays::FAR_PIECE];
            let from = r.space.title_address(job.of.at + 64 * u64::from(first));
            // SAFETY: our own words, as many as are asked for; the engine is through with the descriptions.
            if unsafe { r.space.read(from, these.as_mut_ptr().cast(), 64 * many as u64) } {
                all.far_seen(job.of.count, &these[..many]);
            }
        }
        // (From the first update on and not from the build: what is not all there yet when a structure is built is looked at once more. The switch is asked
        // only where there is something to keep, and costs nothing where it is off.)
        let has_packed = !top && geometries.iter().any(|g| g.packed() && g.counts().0 != 0);
        let use_ib_cache = cache_on && !top && (job.of.wanted() & ALLOW_UPDATE) != 0;
        let pre_hits = if use_ib_cache && again && has_packed {
            all.cached_ib_hits(job.to, &geometries, self.number)
        } else {
            Vec::new()
        };
        let keeps_lengths = has_packed && again && RAY_LENGTHS_KEPT.on();
        let mut lengths = Lengths::new(if keeps_lengths { all.packed_before(job.to) } else { Vec::new() });
        let mut places = Vec::with_capacity(geometries.len());
        for (i, g) in geometries.iter().enumerate() {
            if !g.of_triangles() {
                // (No program here takes one for a hit, and `XIAOHU_NATIVE_RADEON_NO_BOXES` counts on there being none.)
                r.why("a geometry of boxes for rays");
            }
            let [base_numbers, corners] = g.bytes();
            let (numbers, numbers_at, numbers_backed) = if let Some(va) = pre_hits.get(i).copied().flatten() {
                if keeps_lengths {
                    let _ = lengths.known(g.packed_key());
                }
                (0, va, 0)
            } else {
                let numbers = if !g.packed() || g.counts().0 == 0 {
                    base_numbers
                } else if let Some(bytes) = lengths.known(g.packed_key()) {
                    all.counts.lengths_kept.fetch_add(1, Relaxed);
                    bytes
                } else {
                    let (bytes, read) = self.packed_input_bytes(g);
                    if keeps_lengths && read {
                        lengths.learned(g.packed_key(), bytes);
                    }
                    bytes
                };
                let (numbers_at, numbers_backed) = if g.counts().0 != 0 && numbers != 0 { self.on_card(g.numbers_at(), numbers) } else { (0, 0) };
                (numbers, numbers_at, numbers_backed)
            };
            // (What says how to read small corners lies in front of them.)
            let head = if g.small() { SMALL_HEAD } else { 0 };
            let (corners_at, corners_backed) = if corners != 0 {
                let Some(from_addr) = g.corners_at().checked_sub(head) else {
                    return Err("a structure whose triangles are nowhere".into());
                };
                match self.on_card(from_addr, head + corners) {
                    (0, _) => (0, 0),
                    (at, backed) => (at + head, backed),
                }
            } else {
                (0, 0)
            };
            if numbers != 0 && g.counts().0 != 0 && numbers_at == 0 || corners != 0 && corners_at == 0 {
                return Err("a structure whose triangles are nowhere".into());
            }
            places.push([numbers_at, numbers, numbers_backed, corners_at, corners, corners_backed]);
        }

        if top && crash::asked() {
            // SAFETY: the caller's.
            unsafe { self.look_at(job) };
        }
        let descriptions = if top { 64 * u64::from(job.of.count) } else { 0 };
        let needs = notes
            + 512
            + descriptions
            + geometries
                .iter()
                .enumerate()
                .map(|(i, g)| {
                    let [numbers, corners] = g.unpacked();
                    (if pre_hits.get(i).copied().flatten().is_some() { 0 } else { numbers }) + corners
                })
                .sum::<u64>();
        // SAFETY: the caller's.
        unsafe { self.make_room(batch, needs, job.to) }?;
        let at = all.lies(job.to).map_or(job.to, |(at, _)| at);
        let mut build = Build { to: job.to, at, of: job.of, flags, again, ours: false, instances, geometries: Vec::with_capacity(geometries.len()), notes: 0, size: None };
        let triangles: u32 = geometries.iter().map(Geometry::triangles).sum();
        let (keeping, beside) = all.keeps(geometries.len() as u64, triangles.into());
        let kept = if top { 4 * u64::from(job.of.count) } else { beside };
        let is = Built { flags, sum, small: again && before.is_some_and(|b| b.small), update_scratch };
        let place = all.built_with(job.to, is, kept, top.then_some((self.number, job.of.count)));
        if !top && !again {
            all.built_on(job.to, self.number);
            if RAY_FAR_BEAT.is_in_place() {
                all.far_anew(job.to);
            }
            if RAY_REFIT_CULL.is_in_place() {
                all.cull_anew(job.to);
            }
        }
        if keeps_lengths {
            if let Some(now) = lengths.changed() {
                all.packed_are(job.to, now);
            }
        } else if !top && !again && RAY_LENGTHS_KEPT.is_in_place() {
            // (Built anew: of other lists, of none, or of the same ones filled anew. Also in a turn in which nothing is kept.)
            all.packed_are(job.to, Vec::new());
        }
        if let Some(watch) = &all.watch {
            if top && watch.looks_into(job.of.count) {
                // SAFETY: the caller's.
                watch.scene(job.to, unsafe { self.named_by(&job.of) }.unwrap_or_default().into_iter(), self.began);
            } else {
                watch.builds(job.to, self.began);
            }
        }
        if all.has_ib_cache() && !top && (!again || !use_ib_cache) {
            all.clear_cached_ibs(job.to);
        }

        let once = unpacks_once() || RAY_BUILDS_FAST.on();
        let mut first = 0;
        for (i, (g, &[mut numbers_at, numbers_len, mut numbers_backed, mut corners_at, corners_len, mut corners_backed])) in geometries.iter().zip(&places).enumerate() {
            let [numbers, corners] = g.unpacked();
            let mut numbers_shown = numbers_len;
            let mut corners_shown = corners_len;
            if numbers != 0 {
                if let Some(va) = pre_hits.get(i).copied().flatten() {
                    numbers_at = va;
                    all.counts.ib_cached.fetch_add(1, Relaxed);
                } else {
                    let (from, at) = split(numbers_at);
                    let end = end_of_shown(at, numbers_len, numbers_backed);
                    let words = vec![g.triangles(), at, end, g.counts().1, u32::from(g.turned())];
                    let key = (g.numbers_at(), g.triangles(), g.counts().1, g.turned());
                    let cached = use_ib_cache.then(|| all.cached_ib(job.to, i, key, numbers, again, self.number)).flatten();
                    numbers_at = match cached {
                        Some((va, true)) => {
                            all.counts.ib_cached.fetch_add(1, Relaxed);
                            va
                        }
                        Some((va, false)) => {
                            let groups = g.triangles().div_ceil(THREADS * TRIANGLES_A_THREAD);
                            batch.unpack(Run { step: Step::Triangles, words, from: [from; 2], to: va, beside: 0, groups }, once);
                            va
                        }
                        None => match batch.unpacked_at(Step::Triangles, &words, from) {
                            Some(there) => {
                                all.counts.unpacked_shared.fetch_add(1, Relaxed);
                                there
                            }
                            None => {
                                let to = self.bench(numbers);
                                let groups = g.triangles().div_ceil(THREADS * TRIANGLES_A_THREAD);
                                batch.unpack(Run { step: Step::Triangles, words, from: [from; 2], to, beside: 0, groups }, once);
                                to
                            }
                        },
                    };
                }
                numbers_shown = 12 * u64::from(g.triangles().div_ceil(2));
                numbers_backed = numbers;
            } else if g.turned() {
                r.why("a geometry whose triangles are turned and not packed");
            }
            if corners != 0 {
                let (from, at) = split(corners_at - SMALL_HEAD);
                let end = end_of_shown(at, SMALL_HEAD + corners_len, corners_backed);
                let words = vec![g.counts().1, at, end, g.stride() as u32, 0];
                corners_at = match batch.unpacked_at(Step::Corners, &words, from) {
                    Some(there) => {
                        all.counts.unpacked_shared.fetch_add(1, Relaxed);
                        there
                    }
                    None => {
                        let to = self.bench(corners);
                        batch.unpack(Run { step: Step::Corners, words, from: [from; 2], to, beside: 0, groups: g.counts().1.div_ceil(THREADS) }, once);
                        to
                    }
                };
                corners_shown = 12 * u64::from(g.counts().1);
                corners_backed = corners;
            }
            // (Rows of four floats, in the record itself.)
            let rows = match g.transform() {
                0 => [1.0f32, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
                // SAFETY: the caller's.
                at => unsafe { get(at as usize) },
            };
            let moved = if g.transform() == 0 {
                0
            } else {
                let (at, to) = self.room(48, 16);
                if !self.had_room() {
                    return Err("no room for where a geometry lies".into());
                }
                // SAFETY: room for them.
                unsafe { to.cast::<[f32; 12]>().write_unaligned(rows) };
                r.views.tables.va + at
            };
            build.geometries.push(g.for_card([moved, numbers_at, corners_at]));
            if place != NOWHERE {
                let ((from, at), (others, numbers_from)) = (split(corners_at), split(numbers_at));
                let here = if g.counts().1 == 0 { 0 } else { g.triangles() };
                let corners_end = if corners_at == 0 { 0 } else { end_of_shown(at, corners_shown, corners_backed) };
                let numbers_end = if numbers_at == 0 || g.number_bytes() == 0 { 0 } else { end_of_shown(numbers_from, numbers_shown, numbers_backed) };
                let mut words: Vec<u32> = rows.iter().map(|f| f.to_bits()).collect();
                words.extend([here, first, i as u32, geometries.len() as u32]);
                words.extend([g.corners_format(), if g.small() { 12 } else { g.stride() as u32 }, at, g.counts().1]);
                words.extend([g.number_bytes(), numbers_from, place, triangles, corners_end, numbers_end]);
                let of_nothing = r.nothing.va;
                let from = [if from == 0 { of_nothing } else { from }, if others == 0 { of_nothing } else { others }];
                batch.beside.push(Run { step: keeping, words, from, to: all.pool(), beside: 0, groups: here.div_ceil(THREADS).max(1) });
            }
            first += g.triangles();
        }
        if top && job.of.count != 0 {
            build.instances = self.bench(descriptions);
            batch.unpacking.push(self.descriptions(&job.of, instances, instances_backed, place, build.instances, true));
            // SAFETY: the caller's.
            if let Some(kept) = all.keeps_instances(&job.of, || unsafe { self.named_by(&job.of) }) {
                batch.unpacking.push(self.descriptions(&job.of, instances, instances_backed, NOWHERE, all.pool() + kept.place, false));
                all.keeps_these(job.to, kept);
            }
        }
        build.notes = self.bench(notes);
        if job.size_to != 0 {
            build.size = Some((self.bench(8), SizeTo::Engine(job.size_to)));
        } else if job.of_file
            && let Some((buffer, to)) = all.asks_small(job.to, self.number)
        {
            build.size = Some((self.bench(8), SizeTo::Us(buffer, to)));
        }
        batch.builds.push(build);

        let c = &all.counts;
        if top {
            c.of_instances.fetch_add(1, Relaxed);
            c.instances.fetch_add(job.of.count.into(), Relaxed);
        } else {
            if again { &c.updated } else { &c.built }.fetch_add(1, Relaxed);
            c.anew.fetch_add(u64::from(job.again && !again), Relaxed);
            c.of_files.fetch_add(u64::from(job.of_file), Relaxed);
            c.triangles.fetch_add(triangles.into(), Relaxed);
            if !again && !job.of_file && is.flags & ALLOW_UPDATE == 0 {
                c.still[rays::made_for(is.flags)].fetch_add(1, Relaxed);
                if promoted {
                    c.still_trace_promoted.fetch_add(1, Relaxed);
                }
            }
        }
        Ok(())
    }

    /// What the instances of a structure name that the builder must not see ([`crash`]): read from the card's memory, slowly.
    unsafe fn look_at(&self, job: &Job) {
        let r = self.shared();
        for i in 0..job.of.count {
            let mut d = [0u32; 16];
            // SAFETY: our own words; memory that was seen to be there.
            if !unsafe { r.space.read(r.space.title_address(job.of.at + 64 * u64::from(i)), d.as_mut_ptr().cast(), 64) } {
                r.why("instances that cannot be read");
                return;
            }
            let at = u64::from(d[14]) | u64::from(d[15]) << 32;
            let bad = match r.rays.at(at) {
                Some((_, Some(built))) if built.flags & !0x3f == 0 => None,
                Some((_, Some(_))) => Some("an instance of a structure with odd flags"),
                Some((_, None)) => Some("an instance of a structure nobody built"),
                None if at == 0 => Some("an instance of no structure"),
                None if r.rays.holds(at) => Some("an instance of a structure that was given back or never taken"),
                None => Some("an instance of a structure that is not ours"),
            };
            if let Some(why) = bad {
                r.why_of(why, || format!("{i} of {} for {:#x}: {d:x?}", job.of.count, job.to));
            }
            if d[..12].iter().any(|f| f & 0x7f80_0000 == 0x7f80_0000) {
                r.why_of("an instance that lies nowhere", || format!("{i} of {} for {:#x}: {d:x?}", job.of.count, job.to));
            }
        }
    }

    /// Sees to it that the bench has room for a build. (`to`: what is built there twice is built one after the other.)
    unsafe fn make_room(&mut self, batch: &mut Batch, bytes: u64, to: u64) -> Result<(), String> {
        let (small, needs) = (rays::small_bench(), bytes);
        let full = self.bench.as_ref().is_none_or(|b| b.used + bytes > b.bytes);
        if small {
            let counts = &self.shared().rays.counts;
            counts.bench_most.fetch_max(needs, Relaxed);
            counts.bench_full.fetch_add(u64::from(full && !batch.builds.is_empty()), Relaxed);
        }
        if full || batch.builds.iter().any(|b| b.to == to) {
            // SAFETY: the caller's.
            unsafe { self.finish(batch) };
        }
        let (base, now, shrink) = (if small { SMALL } else { BENCH }, Instant::now(), shrink_bench());
        if self.bench.as_ref().is_none_or(|b| b.is_over(bytes, base, now, shrink)) {
            let r = self.shared();
            let bytes = bench_of(needs, small);
            let began = Instant::now();
            // (A structure of the game's files is built once: where there is no memory just now, some is waited for. Large ones were rare, small ones grow in play.)
            let buffer = if small { crate::render::promise::again_in_words(|| rays::own_buffer(&r.device, bytes), || ()) } else { rays::own_buffer(&r.device, bytes) }?;
            // SAFETY: a plain query.
            let va = unsafe { buffer.GetGPUVirtualAddress() };
            careful::lies(va, bytes, careful::BENCH, 0);
            let counts = &r.rays.counts;
            counts.bench_bytes.fetch_add(bytes, Relaxed);
            if let Some(old) = self.bench.replace(Bench { buffer, va, bytes, used: 0, large: now }) {
                counts.bench_bytes.fetch_sub(old.bytes, Relaxed);
                if bytes > old.bytes {
                    if small {
                        counts.bench_grew.fetch_add(1, Relaxed);
                        tracing::info!("PC renderer: a build for rays needs {} KiB: its buffer grows from {} to {} MiB, in {:.2} ms", needs >> 10, old.bytes >> 20, bytes >> 20, began.elapsed().as_secs_f32() * 1e3);
                    }
                } else {
                    tracing::info!("PC renderer: ray build buffer shrinks from {} to {} MiB after {} s idle", old.bytes >> 20, bytes >> 20, LARGE_FOR.as_secs());
                }
                careful::gone(old.va);
                r.rays.no_longer(old.buffer);
            } else {
                counts.benches.fetch_add(1, Relaxed);
            }
        } else if bytes > base
            && let Some(b) = &mut self.bench
        {
            b.large = now;
        }
        Ok(())
    }

    /// Records everything of a batch.
    unsafe fn finish(&mut self, batch: &mut Batch) {
        let mut batch = std::mem::take(batch);
        if unpacks_once() || RAY_BUILDS_FAST.on() {
            in_rows(&mut batch.unpacking);
        }
        if let Some(b) = &mut self.bench {
            b.used = 0;
        }
        if batch.builds.is_empty() {
            return;
        }
        let r = self.shared();
        let list = self.list();
        let (kind, name) = called(batch.builds.iter().map(|b| (b.of.kind == TOP, b.again)), clock::in_parts());
        self.mark(kind, || name.into());
        let waits = r.rays.effective_waits();
        if !self.compute_queue && waits == Waits::Beside && super::super::card::is_nvidias() {
            self.tracker.wait(Wait::but_targets(true));
            self.tracker.emit_said(&list);
        } else {
            self.tracker.memory();
            self.tracker.emit(&list);
        }
        // SAFETY: the caller's list; buffers that live as long as it runs; programs of ours, whose root signature has these parameters.
        unsafe {
            let run = |runs: &[Run]| {
                let mut last = None;
                for step in runs {
                    if last != Some(step.step) {
                        last = Some(step.step);
                        list.SetPipelineState(r.rays.program(step.step));
                    }
                    list.SetComputeRoot32BitConstants(0, step.words.len() as u32, step.words.as_ptr().cast(), 0);
                    list.SetComputeRootShaderResourceView(1, step.from[0]);
                    list.SetComputeRootShaderResourceView(2, step.from[1]);
                    list.SetComputeRootUnorderedAccessView(3, step.to);
                    list.SetComputeRootUnorderedAccessView(4, if step.beside != 0 { step.beside } else { step.to });
                    list.Dispatch(step.groups, 1, 1);
                }
            };
            if !batch.unpacking.is_empty() || !batch.beside.is_empty() {
                list.SetComputeRootSignature(&r.rays.signature);
                self.state = 0;
                self.sets[1] = Set::default();
            }
            if !batch.unpacking.is_empty() {
                r.rays.flush_places(&list, waits);
                run(&batch.unpacking);
                rays::wait(&list, waits, Place::Unpacked);
                r.rays.counts.unpacked.fetch_add(batch.unpacking.iter().filter(|r| r.step != Step::Instances).count() as u64, Relaxed);
            } else {
                r.rays.flush_places(&list, waits);
            }
            run(&batch.beside);
            let at_once = r.rays.at_once();
            if at_once.is_some() && !batch.beside.is_empty() {
                rays::wait(&list, waits, Place::Unpacked);
            }
            if rays::exact_barriers() {
                rays::before_build_barrier(&list);
            }
            for (i, b) in batch.builds.iter().enumerate() {
                if at_once.is_some_and(|most| i != 0 && i % most == 0) {
                    rays::wait(&list, waits, Place::Row);
                }
                self.crumb(|| format!("build {:#x} kind {} of {} flags {:#x}{}", b.to, b.of.kind, b.of.count, b.flags, if b.again { " again" } else { "" }));
                let flags = if b.again { r.rays.again(b.flags) } else { b.flags };
                let count = if b.of.kind == TOP { b.of.count } else { b.geometries.len() as u32 };
                let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                    DestAccelerationStructureData: b.at,
                    Inputs: rays::inputs(b.of.kind, flags, count, b.instances, &b.geometries),
                    SourceAccelerationStructureData: if b.again { b.at } else { 0 },
                    ScratchAccelerationStructureData: b.notes,
                };
                let size = b.size.as_ref().map(|&(at, _)| D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                    DestBuffer: at,
                    InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
                });
                list.BuildRaytracingAccelerationStructure(&desc, size.as_ref().map(std::slice::from_ref));
            }
            let noted = rays::note_with(
                &list,
                waits,
                &batch.builds.iter().flat_map(|b| r.rays.overlaid(b.to).into_iter().chain(r.rays.noted(b.to, b.of.kind == TOP))).collect::<Vec<_>>(),
            );
            rays::wait(&list, waits, if noted { Place::DoneWithNotes } else { Place::Done });
            let mut taken = false;
            for b in batch.builds.iter().filter(|b| b.of.kind == TOP && !b.ours) {
                if self.take_instances(&list, b.to, b.instances, b.of.count) {
                    taken = true;
                    self.state = 0;
                    self.sets[1] = Set::default();
                }
            }
            // The engine's processor reads the sizes some frames from now. Until then they say nothing.
            let mut copied = false;
            for (at, reader) in batch.builds.iter().filter_map(|b| b.size.clone()) {
                let object = match (reader, &self.bench) {
                    (SizeTo::Engine(object), _) => object,
                    (SizeTo::Us(buffer, to), Some(bench)) => {
                        list.CopyBufferRegion(&buffer, to, &bench.buffer, at - bench.va, 8);
                        copied = true;
                        continue;
                    }
                    (SizeTo::Us(..), None) => continue,
                };
                let address = r.space.title_address(self.arguments_in(object, 0));
                self.reach("a ray structure's size", address, 8);
                crate::render::porter::nothing_in(address, 8);
                crate::render::changed::by_card(address, 8);
                r.space.card_writes(address, 8);
                if let Some(p) = r.space.pointer(address) {
                    p.cast::<u64>().write_unaligned(0);
                }
                let (Some((buffer, to)), Some(bench)) = (r.space.place(address), &self.bench) else {
                    r.why("a structure's smaller size has nowhere to go");
                    continue;
                };
                list.CopyBufferRegion(buffer, to, &bench.buffer, at - bench.va, 8);
                copied = true;
            }
            match waits {
                Waits::All => {
                    if copied {
                        rays::barrier(&list);
                    }
                    self.tracker.memory();
                }
                // (It ends with a wait for everything, in front of what comes next: also for the sizes, and for what was kept of instances.)
                Waits::Own => self.tracker.memory(),
                // (Who may touch what was built was told to wait above. The sizes are for the processor, some frames from now.)
                Waits::Beside if taken => self.tracker.memory(),
                Waits::Beside if copied => self.tracker.wait(Wait::COPIED),
                Waits::Beside => {}
            }
        }
        self.worked = true;
    }
}

/// The lengths of a structure's packed lists of triangles from one update to the next (`engine::parts::RAY_LENGTHS_KEPT`): those kept at the update before
/// that are met again, and those looked up now.
struct Lengths {
    before: Vec<[u64; 3]>,
    now: Vec<[u64; 3]>,
    /// One was looked up, or one from before was not met again.
    new: bool,
}

impl Lengths {
    fn new(before: Vec<[u64; 3]>) -> Lengths {
        Lengths { now: Vec::with_capacity(before.len()), before, new: false }
    }

    /// The bytes kept for the list that goes by `key` ([`Geometry::packed_key`]): the same place and the same counts, or nothing is known of it.
    fn known(&mut self, key: [u64; 2]) -> Option<u64> {
        let kept = *self.before.iter().find(|k| k[..2] == key)?;
        if !self.now.contains(&kept) {
            self.now.push(kept);
        }
        Some(kept[2])
    }

    /// It was looked up, and what came out is what the list itself says.
    fn learned(&mut self, key: [u64; 2], bytes: u64) {
        self.now.retain(|k| k[..2] != key);
        self.now.push([key[0], key[1], bytes]);
        self.new = true;
    }

    /// What is to be kept from here on, if that is not what was kept before. (A list that is no longer where it was is not kept for the day another lies there.)
    fn changed(self) -> Option<Vec<[u64; 3]>> {
        (self.new || self.now.len() != self.before.len()).then_some(self.now)
    }
}

#[cfg(test)]
#[test]
fn the_length_of_a_packed_list_is_kept_for_the_same_list_alone() {
    let (a, b, c) = ([0x1000, 300], [0x2000, 300], [0x3000, 90]);
    // Nothing is known at the first update: each is looked up, and what was read is kept.
    let mut first = Lengths::new(Vec::new());
    assert_eq!([first.known(a), first.known(b)], [None, None]);
    first.learned(a, 348);
    first.learned(b, 512);
    let kept = first.changed().expect("two new ones");
    assert_eq!(kept, [[0x1000, 300, 348], [0x2000, 300, 512]]);
    // The next one finds both, in any order, and has nothing to say.
    let mut second = Lengths::new(kept.clone());
    assert_eq!([second.known(b), second.known(a), second.known(a)], [Some(512), Some(348), Some(348)]);
    assert!(second.changed().is_none());
    // Another place or other counts are another list: looked up, and the one that is gone is forgotten.
    let mut third = Lengths::new(kept.clone());
    assert_eq!([third.known(a), third.known([0x2000, 301]), third.known([0x2008, 300]), third.known(c)], [Some(348), None, None, None]);
    third.learned(c, 96);
    assert_eq!(third.changed(), Some(vec![[0x1000, 300, 348], [0x3000, 90, 96]]));
    // One that could not be read is not kept, and is asked for again next time; one that is gone goes from what is kept even when nothing is new.
    let mut fourth = Lengths::new(kept.clone());
    assert_eq!([fourth.known(a), fourth.known(c)], [Some(348), None]);
    assert_eq!(fourth.changed(), Some(vec![[0x1000, 300, 348]]));
    // Where nothing is kept (the switch is off, or it is a build) nothing is found and nothing is written.
    let mut off = Lengths::new(Vec::new());
    assert_eq!(off.known(a), None);
    assert!(off.changed().is_none());
}

/// How far a program of ours may read from the 16-byte-aligned root view (`at` bytes before the data),
/// never beyond the contiguous backed bytes (`backed`) or the shown span (`shown`).
fn end_of_shown(at: u32, shown: u64, backed: u64) -> u32 {
    let want = u64::from(at).saturating_add(shown).next_multiple_of(4);
    let cap = u64::from(at).saturating_add(backed);
    want.min(cap).min(0xfff0_0000) as u32 & !3
}

/// Contiguous committed readable bytes from `address` to the end of its OS allocation, if any.
fn committed_room(address: u64) -> Option<u64> {
    use windows::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, PAGE_PROTECTION_FLAGS, VirtualQuery};
    let mut at = address;
    let mut alloc = None;
    let mut total = 0u64;
    while total < super::super::space::STEP {
        let mut m = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: plain OS query into our own stack struct.
        if unsafe { VirtualQuery(Some(at as *const _), &mut m, size_of_val(&m)) } == 0 {
            break;
        }
        let readable = m.State == MEM_COMMIT && m.Protect & (PAGE_NOACCESS | PAGE_GUARD) == PAGE_PROTECTION_FLAGS(0);
        if !readable || *alloc.get_or_insert(m.AllocationBase) != m.AllocationBase {
            break;
        }
        let end = (m.BaseAddress as u64).saturating_add(m.RegionSize as u64);
        if end <= at {
            break;
        }
        total = total.saturating_add(end - at);
        at = end;
    }
    (total != 0).then_some(total.min(super::super::space::STEP))
}

/// Whether bytes end where the buffer they begin in does, or before: the card has no address that serves for the rest.
#[cfg_attr(not(test), allow(dead_code))]
fn lies_whole(space: &Space, address: u64, len: u64) -> bool {
    len <= space.room(address)
}

#[cfg(test)]
#[test]
fn an_input_that_goes_past_a_piece_of_memory_is_seen() {
    let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
    pieces::open_with(&gpu.device).expect("a device that opens memory");
    let space = Space::new(&gpu.device).expect("the space");
    let (bytes, piece) = (1u64 << 20, pieces::new(1 << 20, 0).expect("a piece") as u64);
    space.show(piece, 64, Wants::Always("a test")).expect("shown");
    let last = piece + bytes - 64;
    space.show(last, 64, Wants::Always("a test")).expect("shown");
    assert!(lies_whole(&space, last, 64) && lies_whole(&space, piece, bytes));
    // What is behind it is another piece's, or nobody's: it cannot be shown, and what is there of it has an address all the same.
    assert!(space.show(last, 100, Wants::Always("a test")).is_err() && space.va(last) != 0);
    assert!(!lies_whole(&space, last, 100) && !lies_whole(&space, piece, bytes + 1));
    // In a window there is room behind everything.
    assert!(lies_whole(&space, 70 << 30, 1 << 30));
}

/// Whether a pass runs though a structure it names was never built, over the one with nothing in it: it writes then that its rays hit nothing, and what comes
/// behind does not read what lay there before. All but the one that may not come back from there. (`as_classic`: our classic engine has it so on a Radeon,
/// and Native with [`Part::Unbuilt`].)
fn runs_unbuilt(program: Option<u64>, as_classic: bool) -> bool {
    as_classic && program != Some(GATHERS[0])
}

#[cfg(test)]
#[test]
fn every_pass_waits_for_a_first_build_unless_it_is_to_be_as_in_classic() {
    for program in [None, Some(1), Some(GATHERS[0]), Some(GATHERS[1])] {
        assert!(!runs_unbuilt(program, false));
        assert_eq!(runs_unbuilt(program, true), program != Some(0x3592_426e_3e91_42d8));
    }
}

#[cfg(test)]
#[test]
fn what_is_read_alike_is_unpacked_once_and_program_by_program() {
    let run = |step, words: &[u32], from: u64, to| Run { step, words: words.to_vec(), from: [from; 2], to, beside: 0, groups: 1 };
    let mut batch = Batch::default();
    batch.unpack(run(Step::Corners, &[3, 0], 0x100, 0x1000), true);
    batch.unpack(run(Step::Triangles, &[1, 0], 0x200, 0x2000), true);
    batch.unpack(run(Step::Corners, &[4, 0], 0x300, 0x3000), true);
    assert_eq!(batch.unpacked_at(Step::Corners, &[3, 0], 0x100), Some(0x1000));
    assert_eq!(batch.unpacked_at(Step::Triangles, &[1, 0], 0x200), Some(0x2000));
    // Another program, other words or another place: not the same bytes.
    assert_eq!(batch.unpacked_at(Step::Triangles, &[3, 0], 0x100), None);
    assert_eq!(batch.unpacked_at(Step::Corners, &[3, 4], 0x100), None);
    assert_eq!(batch.unpacked_at(Step::Corners, &[3, 0], 0x400), None);
    // The first one stays the one that is found.
    batch.unpack(run(Step::Corners, &[9, 0], 0x100, 0x4000), true);
    assert_eq!(batch.unpacked_at(Step::Corners, &[3, 0], 0x100), Some(0x1000));
    in_rows(&mut batch.unpacking);
    assert_eq!(batch.unpacking.iter().map(|r| r.to).collect::<Vec<_>>(), [0x2000, 0x1000, 0x3000, 0x4000]);
    // Without the switch none is found, and a batch that is recorded leaves nothing for the next.
    let mut off = Batch::default();
    off.unpack(run(Step::Corners, &[3, 0], 0x100, 0x1000), false);
    assert_eq!(off.unpacked_at(Step::Corners, &[3, 0], 0x100), None);
    assert_eq!(std::mem::take(&mut batch).unpacking.len(), 4);
    assert!(batch.unpacked.is_empty() && batch.unpacked_at(Step::Corners, &[3, 0], 0x100).is_none());
}

/// How large a buffer is that is made for a build of `needs` bytes. (Twice as large each time, and it stays so: a recorder makes a few in a whole run.)
fn bench_of(needs: u64, small: bool) -> u64 {
    needs.next_power_of_two().max(if small { SMALL } else { BENCH })
}

#[cfg(test)]
#[test]
fn a_bench_begins_as_large_as_it_is_told_to_and_holds_every_build() {
    if std::env::var_os("XIAOHU_NATIVE_RAY_BENCH_SMALL").is_none() {
        assert!(rays::small_bench());
    }
    assert_eq!([0, 1 << 20, 32 << 20, (32 << 20) + 1].map(|needs| bench_of(needs, false) >> 20), [32, 32, 32, 64]);
    assert_eq!([0, 1 << 20, 8 << 20, (8 << 20) + 1, 20 << 20, 40 << 20].map(|needs| bench_of(needs, true) >> 20), [8, 8, 8, 16, 32, 64]);
}

#[cfg(test)]
#[test]
fn builds_are_told_apart_by_what_is_done_where_that_is_asked_for() {
    let (top, new, moved) = ((true, false), (false, false), (false, true));
    let all: [&[(bool, bool)]; 5] = [&[top, top], &[new], &[moved, moved], &[moved, new], &[top, new]];
    assert_eq!(all.map(|b| called(b.iter().copied(), true).0), [clock::TOPS, clock::NEW_ONES, clock::MOVED_ONES, clock::NEW_AND_MOVED, clock::STRUCTURES]);
    assert!(all.iter().all(|b| called(b.iter().copied(), false) == (clock::STRUCTURES, "structures for rays")));
}

/// (The least a packed buffer is, for a source that says nothing.)
const _: () = assert!(PACKED_HEAD == 12 && NOWHERE == u32::MAX);

/// Whether a structure with nothing in it is built where this one could not be. Not for one of instances: that would be a structure of triangles
/// where rays begin, which takes the card down. Whoever names it gets the empty one of instances ([`Recorder::structure_of`]). `there`: the room at the
/// place and what is built in it; `least`: what one with nothing in it takes.
fn empty_instead(of: &Inputs, there: Option<(u64, Option<Built>)>, least: u64) -> bool {
    of.kind != TOP && of.count != 0 && matches!(there, Some((room, None)) if room >= least)
}

/// Rays that come to a structure that could not be built find nothing, and go on. (Also in place of one of instances there was one of triangles.)
#[cfg(test)]
#[test]
fn only_in_place_of_triangles_is_there_one_with_nothing_in_it() {
    let (triangles, top) = (Inputs::new(TOP + 1, 0, 3, 0), Inputs::new(TOP, 0, 3, 0));
    assert!(empty_instead(&triangles, Some((512, None)), 256));
    assert!(!empty_instead(&top, Some((512, None)), 256));
    // There is no room, one was built there before, or it was to have nothing in it itself.
    let before = Built { flags: 0, sum: 1, small: false, update_scratch: 0 };
    assert!([None, Some((128, None)), Some((512, Some(before)))].into_iter().all(|there| !empty_instead(&triangles, there, 256)));
    assert!(!empty_instead(&Inputs::of_nothing(), Some((512, None)), 256));
}

#[cfg(test)]
#[test]
fn a_large_bench_shrinks_after_large_for_when_enabled() {
    if std::env::var_os("XIAOHU_NATIVE_RAY_BENCH_SHRINK").is_none() {
        assert!(!shrink_bench());
    }
    let began = Instant::now();
    let later = began + LARGE_FOR;
    // Always grows when build exceeds capacity.
    assert!(bench_is_over(4 * BENCH + 1, 0, 4 * BENCH, BENCH, began, began, false));
    assert!(bench_is_over(4 * BENCH + 1, 0, 4 * BENCH, BENCH, began, began, true));
    // Never shrinks when disabled or before LARGE_FOR or when still used or already at baseline.
    assert!(!bench_is_over(BENCH, 0, 4 * BENCH, BENCH, began, later, false));
    assert!(!bench_is_over(BENCH, 0, 4 * BENCH, BENCH, began, began, true));
    assert!(!bench_is_over(BENCH, 256, 4 * BENCH, BENCH, began, later, true));
    assert!(!bench_is_over(1, 0, BENCH, BENCH, began, later, true));
    // Shrinks when enabled, idle, past LARGE_FOR, and request fits baseline.
    assert!(bench_is_over(BENCH, 0, 4 * BENCH, BENCH, began, later, true));
    assert!(!bench_is_over(BENCH + 1, 0, 4 * BENCH, BENCH, began, later, true));
    assert!(bench_is_over(SMALL, 0, 4 * SMALL, SMALL, began, later, true));
}
