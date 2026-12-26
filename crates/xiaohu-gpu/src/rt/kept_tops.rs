//! The title's top levels from one build to the next. The title builds each of them anew every
//! frame, whether anything in it changed or not.
//!
//! - `XIAOHU_RT_KEEP_TOPS=1` (default off): a top level whose build would read what its last
//!   finished build read is left as it stands: neither the instance pass nor the build is
//!   recorded. The same means the same instance descriptions byte for byte, and at every bottom
//!   level they name the same structure, neither built, updated, copied nor moved since
//!   ([`Structure::generation`], which each of these renews). The picture is the same by
//!   construction.
//! - `XIAOHU_RT_CENSUS=1` (default off): what each top level holds, in the log, and with
//!   `XIAOHU_CARD_TIMES` the builds' time by step.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use super::{HostList, InstanceSanitizeClass, Job, MarkReady, Structure, classify_instance_desc, map_read};

static KEEP: OnceLock<bool> = OnceLock::new();
static CENSUS: OnceLock<bool> = OnceLock::new();

/// Reads both switches, on the startup thread.
pub(super) fn configure() {
    crate::perf_flags::env_bool_default_off_with_alias(
        &KEEP,
        "XIAOHU_RT_KEEP_TOPS",
        "VICTORY_RT_KEEP_TOPS",
        "unchanged top-level ray tracing structures are not built again",
    );
    crate::perf_flags::env_bool_default_off_with_alias(
        &CENSUS,
        "XIAOHU_RT_CENSUS",
        "VICTORY_RT_CENSUS",
        "what the ray tracing structures hold, and their builds' time by step",
    );
}

/// Title memory read back so slowly that comparing costs more than it can save.
static SLOW: AtomicBool = AtomicBool::new(false);
static SLOW_READS: AtomicU32 = AtomicU32::new(0);

pub(super) fn keeping() -> bool {
    KEEP.get() == Some(&true) && !SLOW.load(Ordering::Relaxed)
}

pub(super) fn census_on() -> bool {
    CENSUS.get() == Some(&true)
}

pub(super) fn active() -> bool {
    keeping() || census_on()
}

/// Whether the host copy of an instance list may hold bytes different from CPU title memory at
/// recording time (GPU-owned memory, fed graphics heap where shader writes never return to CPU,
/// buffer object with an open CPU write lock, or in-flight GPU writes not yet copied back).
pub(super) const fn instance_copy_unreadable(
    owned: bool,
    fed: bool,
    open_upload_lock: bool,
    writes_pending: bool,
) -> bool {
    owned || fed || open_upload_lock || writes_pending
}

/// A bottom level a top level names: its title address, then the generation and the card
/// address of the structure standing there (zeros: none).
type Bottom = (u64, u64, u64);

type Desc = [u32; 16];

/// What a top-level build reads, taken at the title's call.
pub(super) struct Inputs {
    flags: u32,
    descs: Arc<Vec<Desc>>,
    bottoms: Arc<Vec<Bottom>>,
    /// Set once a submission with a build of exactly these inputs has finished. A list that is
    /// recorded and never submitted leaves it unset, and the top level is built again.
    ran: Arc<AtomicBool>,
}

impl Inputs {
    /// Same recorded inputs, with a fresh completion flag for a new build list.
    fn for_rebuild(self) -> Self {
        Self {
            flags: self.flags,
            descs: self.descs,
            bottoms: self.bottoms,
            ran: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// A top level kept this many builds in a row is built once more, so that the bottom levels it
/// holds since its last build ([`super::Holds`]) go back when the title is done with them.
const MOST_KEPT: u32 = 32;

#[derive(Default)]
struct Top {
    /// The last recorded build: the generation of its structure, and what it read.
    built: Option<(u64, Inputs)>,
    /// Builds left out in a row.
    kept: u32,
    /// Comparisons in a row that found a change.
    changes: u32,
    /// Builds to let pass before looking again.
    wait: u32,
}

/// What becomes of a build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Next {
    /// The structure stands: no build.
    Stands,
    /// A build of the same inputs once more.
    Again,
    /// A build whose inputs are noted.
    Note,
    /// A build whose inputs are not looked at.
    Pass,
}

impl Top {
    /// `same`: whether the inputs are the last build's (`None`: no last build to compare with);
    /// `ran`: whether a build of them has finished. A top level that changes from build to build
    /// is looked at less and less: twice in at most 34 builds.
    fn next(&mut self, same: Option<bool>, ran: bool) -> Next {
        match same {
            Some(true) => {
                self.changes = 0;
                if ran && self.kept < MOST_KEPT {
                    self.kept += 1;
                    Next::Stands
                } else {
                    self.kept = 0;
                    Next::Again
                }
            }
            Some(false) => {
                self.kept = 0;
                self.changes = self.changes.saturating_add(1);
                if self.changes >= 2 {
                    self.wait = 1 << self.changes.min(5);
                    Next::Pass
                } else {
                    Next::Note
                }
            }
            None => {
                self.kept = 0;
                Next::Note
            }
        }
    }
}

/// By the top level's title address. An entry is taken out while it is worked on, so that no
/// other lock of this module is taken under this one.
static TOPS: Mutex<Option<HashMap<u64, Top>>> = Mutex::new(None);

fn tops() -> MutexGuard<'static, Option<HashMap<u64, Top>>> {
    TOPS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether `bytes` in `micros` is far below what ordinary memory gives (over 1 ms, and under
/// 300 MB/s).
fn slow(bytes: u64, micros: u64) -> bool {
    micros > 1000 && bytes / micros < 300
}

/// The instance descriptions at `at`, as the CPU wrote them.
fn descs(at: u64, count: u32) -> Option<Vec<Desc>> {
    if count > 1 << 16 {
        return None;
    }
    let mut d = vec![[0u32; 16]; count as usize];
    let started = std::time::Instant::now();
    // SAFETY: plain data of that many bytes.
    let bytes = unsafe { std::slice::from_raw_parts_mut(d.as_mut_ptr().cast::<u8>(), d.len() * 64) };
    let len = bytes.len() as u64;
    if !crate::host::read_title(at as *const u8, bytes) {
        return None;
    }
    if slow(len, started.elapsed().as_micros() as u64) && SLOW_READS.fetch_add(1, Ordering::Relaxed) == 7 {
        SLOW.store(true, Ordering::Relaxed);
        tracing::warn!(
            bytes = len,
            "host ray tracing: the title's instance lists read back slowly; top levels are built every time \
             (XIAOHU_RT_KEEP_TOPS has no effect from here on)"
        );
    }
    Some(d)
}

/// The instances of the top level `job` would build, for the tick trace
/// (`crate::tick_trace`): only a list that lies in title memory alone.
pub(super) fn trace_around(job: &Job) {
    if !job.top || job.count == 0 || !crate::tick_trace::counts_around() {
        return;
    }
    if let Some((at, false)) = job.listed
        && let Some(descs) = descs(at, job.count)
    {
        crate::tick_trace::note_around(&descs);
    }
}

fn bottom_of(d: &Desc) -> u64 {
    u64::from(d[14]) | u64::from(d[15]) << 32
}

/// The bottom levels `descs` name, each once, in the order of their addresses.
fn names(descs: &[Desc]) -> Vec<u64> {
    let mut names: Vec<u64> = descs.iter().map(bottom_of).filter(|&a| a != 0).collect();
    names.sort_unstable();
    names.dedup();
    names
}

fn noted(names: Vec<u64>, m: Option<&BTreeMap<u64, Structure>>) -> Vec<Bottom> {
    names
        .into_iter()
        .map(|at| m.and_then(|m| m.get(&at)).filter(|s| !s.top).map_or((at, 0, 0), |s| (at, s.generation, s.gpu)))
        .collect()
}

/// Whether what stands `now` (every bottom level in the range of `was`, by address) is what
/// stood at each address of `was` (by address too).
fn same_bottoms(was: &[Bottom], now: impl Iterator<Item = Bottom>) -> bool {
    let mut now = now.peekable();
    was.iter().all(|&(at, generation, gpu)| {
        while now.next_if(|n| n.0 < at).is_some() {}
        now.next_if(|n| n.0 == at).map_or((0, 0), |n| (n.1, n.2)) == (generation, gpu)
    })
}

fn bottoms_stand(was: &[Bottom], m: &BTreeMap<u64, Structure>) -> bool {
    let (Some(first), Some(last)) = (was.first(), was.last()) else { return true };
    let now = m.range(first.0..=last.0).filter(|(_, s)| !s.top).map(|(&at, s)| (at, s.generation, s.gpu));
    same_bottoms(was, now)
}

static KEPT: AtomicU64 = AtomicU64::new(0);
static KEPT_INSTANCES: AtomicU64 = AtomicU64::new(0);
static AGAIN: AtomicU64 = AtomicU64::new(0);
static CHANGED: AtomicU64 = AtomicU64::new(0);
static PASSED: AtomicU64 = AtomicU64::new(0);
static NOT_READ: AtomicU64 = AtomicU64::new(0);

/// Whether the top level `job` would build stands as it is and needs no build. If not, `job` may
/// carry its inputs to [`recorded`]. `earlier`: the call's jobs before it. Called with no lock of
/// the parent module held.
pub(super) fn stands(list: usize, job: &mut Job, earlier: &[Job]) -> bool {
    if !keeping() || !job.top || job.count == 0 {
        return false;
    }
    // An update, a build that is asked for its size, one behind a bottom level of the same call
    // (not in the map yet) or behind a build of the same place: always made.
    if job.flags & 0x20 != 0 || !job.posts.is_empty() || earlier.iter().any(|j| !j.top || j.dest == job.dest) {
        return false;
    }
    // Only descriptions that lie in title memory alone with no GPU or deferred write to them:
    // the card could have written others over GPU-owned/fed buffers or pending/same-list writes.
    let Some((at, false)) = job.listed else {
        NOT_READ.fetch_add(1, Ordering::Relaxed);
        return false;
    };
    if crate::list::has_deferred_write_to(list as crate::object::This, at, u64::from(job.count) * 64) {
        NOT_READ.fetch_add(1, Ordering::Relaxed);
        return false;
    }
    let mut top = tops().get_or_insert_with(HashMap::new).remove(&job.dest).unwrap_or_default();
    let next = if top.wait > 0 {
        top.wait -= 1;
        top.built = None;
        Next::Pass
    } else if let Some(list) = descs(at, job.count) {
        let same = top.built.as_ref().map(|(generation, was)| {
            was.flags == job.flags && *was.descs == list && {
                let m = map_read();
                m.as_ref().is_some_and(|m| {
                    m.get(&job.dest).is_some_and(|s| s.top && s.generation == *generation)
                        && bottoms_stand(&was.bottoms, m)
                })
            }
        });
        let ran = top.built.as_ref().is_some_and(|(_, was)| was.ran.load(Ordering::Acquire));
        if same == Some(false) {
            CHANGED.fetch_add(1, Ordering::Relaxed);
        }
        let next = top.next(same, ran);
        match next {
            Next::Stands => {}
            Next::Again => {
                job.inputs = top.built.take().map(|(_, was)| was.for_rebuild());
            }
            Next::Note => {
                top.built = None;
                // Before the build is recorded: a bottom level that changes from here on makes
                // the next comparison fail.
                let named = names(&list);
                let bottoms = {
                    let m = map_read();
                    noted(named, m.as_ref())
                };
                job.inputs = Some(Inputs {
                    flags: job.flags,
                    descs: Arc::new(list),
                    bottoms: Arc::new(bottoms),
                    ran: Arc::new(AtomicBool::new(false)),
                });
            }
            Next::Pass => top.built = None,
        }
        next
    } else {
        top.built = None;
        Next::Pass
    };
    match next {
        Next::Stands => {
            KEPT.fetch_add(1, Ordering::Relaxed);
            KEPT_INSTANCES.fetch_add(u64::from(job.count), Ordering::Relaxed);
        }
        Next::Again => {
            AGAIN.fetch_add(1, Ordering::Relaxed);
        }
        Next::Note => {}
        Next::Pass => {
            PASSED.fetch_add(1, Ordering::Relaxed);
        }
    }
    tops().get_or_insert_with(HashMap::new).insert(job.dest, top);
    next == Next::Stands
}

/// The build of the top level `job` is on `l`: its inputs are the ones to compare with.
pub(super) fn recorded(l: &HostList, job: &mut Job) {
    let Some(inputs) = job.inputs.take() else { return };
    let ran = inputs.ran.clone();
    tops().get_or_insert_with(HashMap::new).entry(job.dest).or_default().built = Some((job.generation, inputs));
    l.defer_host(move || crate::host::retire(MarkReady(ran.clone())));
}

fn format_status([kept, instances, again, changed, passed, not_read]: [u64; 6]) -> String {
    format!(
        "  host ray tracing, unchanged top levels (XIAOHU_RT_KEEP_TOPS), since the start: {kept} builds left out \
         ({instances} instances); built again unchanged {again}, found changed {changed}, not looked at {passed}, \
         instance list in the card's own memory {not_read}"
    )
}

/// Every report, while the switch is on and something happened.
pub(crate) fn status_line() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    if KEEP.get() != Some(&true) {
        return;
    }
    let now = [&KEPT, &KEPT_INSTANCES, &AGAIN, &CHANGED, &PASSED, &NOT_READ].map(|c| c.load(Ordering::Relaxed));
    let total = now[0] + now[2] + now[3] + now[4] + now[5];
    if total != LAST.swap(total, Ordering::Relaxed) {
        tracing::info!("{}", format_status(now));
    }
}

// ---- the census ----

/// A top level is written to the log once in this many of its builds.
const CENSUS_EVERY: u32 = 256;

/// A top level's instance descriptions and the bottom levels they name.
type Held = (Vec<Desc>, Vec<Bottom>);

#[derive(Default)]
struct Seen {
    builds: u32,
    before: Option<Held>,
}

static SEEN: Mutex<Option<HashMap<u64, Seen>>> = Mutex::new(None);
/// Bindings of each top level to a program since its last line.
static BOUND: Mutex<Option<HashMap<u64, u64>>> = Mutex::new(None);

fn seen() -> MutexGuard<'static, Option<HashMap<u64, Seen>>> {
    SEEN.lock().unwrap_or_else(|e| e.into_inner())
}

fn bindings() -> MutexGuard<'static, Option<HashMap<u64, u64>>> {
    BOUND.lock().unwrap_or_else(|e| e.into_inner())
}

/// A program is given the top level at `title`.
pub(super) fn bound(title: u64) {
    if census_on() {
        *bindings().get_or_insert_with(HashMap::new).entry(title).or_default() += 1;
    }
}

/// From here on `l`'s time is the builds' step `name`.
pub(super) fn step(l: &HostList, name: &'static str) {
    if census_on() {
        crate::cardzones::own(l, name);
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Tally {
    /// Instances a ray can meet: a usable transform, a host structure, a mask that is not 0.
    live: u32,
    /// Triangles of the live ones, each instance counted.
    triangles: u64,
    /// The title's all-zero placeholders.
    placeholders: u32,
    /// Transforms with no inverse, or not finite.
    broken: u32,
    unnamed: u32,
    /// Naming a bottom level the host has no structure of.
    missing: u32,
    masked: u32,
    /// Live ones with each bit of the mask.
    masks: [u32; 8],
    opaque: u32,
    non_opaque: u32,
    /// Live ones beyond the first of the same bottom level at the same place.
    twins: u32,
}

fn tally(descs: &[Desc], triangles: impl Fn(u64) -> Option<u64>) -> Tally {
    let mut t = Tally::default();
    let mut places: Vec<[u32; 14]> = Vec::with_capacity(descs.len());
    for d in descs {
        match classify_instance_desc(d) {
            InstanceSanitizeClass::ZeroPlaceholder => t.placeholders += 1,
            InstanceSanitizeClass::NonFinite | InstanceSanitizeClass::Singular => t.broken += 1,
            InstanceSanitizeClass::ZeroBlasWithMask => t.unnamed += 1,
            InstanceSanitizeClass::Valid if bottom_of(d) == 0 => t.unnamed += 1,
            InstanceSanitizeClass::Valid => {
                let Some(n) = triangles(bottom_of(d)) else {
                    t.missing += 1;
                    continue;
                };
                let mask = d[12] >> 24;
                if mask == 0 {
                    t.masked += 1;
                    continue;
                }
                t.live += 1;
                t.triangles += n;
                for (bit, count) in t.masks.iter_mut().enumerate() {
                    *count += (mask >> bit) & 1;
                }
                // D3D12_RAYTRACING_INSTANCE_FLAGS: 4 force opaque, 8 force non opaque.
                t.opaque += (d[13] >> 26) & 1;
                t.non_opaque += (d[13] >> 27) & 1;
                let mut place = [0u32; 14];
                place[..12].copy_from_slice(&d[..12]);
                place[12..].copy_from_slice(&d[14..]);
                places.push(place);
            }
        }
    }
    places.sort_unstable();
    t.twins = places.windows(2).filter(|w| w[0] == w[1]).count() as u32;
    t
}

/// How many descriptions, and how many bottom levels, are not what they were a build before.
fn changes(before: &Held, now: &Held) -> (usize, usize) {
    let descs = before.0.iter().zip(&now.0).filter(|(a, b)| a != b).count() + before.0.len().abs_diff(now.0.len());
    let mut was: BTreeMap<u64, (u64, u64)> = before.1.iter().map(|b| (b.0, (b.1, b.2))).collect();
    let bottoms = now.1.iter().filter(|b| was.remove(&b.0) != Some((b.1, b.2))).count();
    (descs, bottoms + was.len())
}

/// Counts a build of the top level `job`, and writes its line when it is due.
pub(super) fn census(job: &Job) {
    if !census_on() || !job.top || job.count == 0 {
        return;
    }
    let Some((at, owned)) = job.listed else { return };
    let mut entry = {
        let mut all = seen();
        let entry = all.get_or_insert_with(HashMap::new).entry(job.dest).or_default();
        entry.builds = entry.builds.wrapping_add(1);
        // The build before the due one is noted, the due one compared with it.
        if !matches!(entry.builds % CENSUS_EVERY, 0 | 255) {
            return;
        }
        std::mem::take(entry)
    };
    if let Some(list) = descs(at, job.count) {
        let named = names(&list);
        let (bottoms, t) = {
            let guard = map_read();
            let m = guard.as_ref();
            let triangles = |at: u64| {
                m.and_then(|m| m.get(&at)).filter(|s| !s.top).map(|s| s.range.as_ref().map_or(0, |r| r.triangles))
            };
            let t = tally(&list, triangles);
            (noted(named, m), t)
        };
        let now = (list, bottoms);
        if entry.builds.is_multiple_of(CENSUS_EVERY) {
            let compared = entry.before.is_some();
            let (moved, rebuilt) = entry.before.take().map_or((0, 0), |before| changes(&before, &now));
            let times = bindings().get_or_insert_with(HashMap::new).remove(&job.dest).unwrap_or(0);
            tracing::info!(
                "  host ray tracing, top level {:#x} (XIAOHU_RT_CENSUS), build {}: {} instances of {} bottom \
                 levels, flags {:#x}, list in the card's own memory: {owned}; a ray can meet {} ({} triangles); \
                 placeholders {}, broken transforms {}, naming nothing {}, without a host structure {}, mask 0 {}; \
                 live ones by mask bit 0-7 {:?}; forced opaque {}, forced non opaque {}; a second time at the same \
                 place {}; against the build before (compared: {compared}): descriptions changed {moved}, bottom \
                 levels changed {rebuilt}; bound to programs {times} times in {CENSUS_EVERY} builds",
                job.dest,
                entry.builds,
                job.count,
                now.1.len(),
                job.flags,
                t.live,
                t.triangles,
                t.placeholders,
                t.broken,
                t.unnamed,
                t.missing,
                t.masked,
                t.masks,
                t.opaque,
                t.non_opaque,
                t.twins,
            );
        } else {
            entry.before = Some(now);
        }
    }
    seen().get_or_insert_with(HashMap::new).insert(job.dest, entry);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desc(x: f32, mask: u32, flags: u32, bottom: u64) -> Desc {
        let one = 1f32.to_bits();
        let mut d = [0u32; 16];
        (d[0], d[5], d[10]) = (one, one, one);
        d[3] = x.to_bits();
        d[12] = (mask << 24) | 7;
        d[13] = flags << 24;
        (d[14], d[15]) = (bottom as u32, (bottom >> 32) as u32);
        d
    }

    #[test]
    fn an_unchanged_top_level_stands_only_after_a_build_of_it_has_run() {
        let mut top = Top::default();
        assert_eq!(top.next(None, false), Next::Note);
        assert_eq!(top.next(Some(true), false), Next::Again);
        for _ in 0..MOST_KEPT {
            assert_eq!(top.next(Some(true), true), Next::Stands);
        }
        assert_eq!(top.next(Some(true), true), Next::Again);
        assert_eq!(top.next(Some(true), true), Next::Stands);
        assert_eq!(top.next(Some(false), true), Next::Note);
        assert_eq!(top.next(Some(true), false), Next::Again);
    }

    #[test]
    fn a_top_level_that_keeps_changing_is_looked_at_less_and_less() {
        let mut top = Top::default();
        assert_eq!(top.next(None, false), Next::Note);
        assert_eq!(top.next(Some(false), true), Next::Note);
        for wait in [4, 8, 16, 32, 32] {
            assert_eq!(top.next(Some(false), true), Next::Pass);
            assert_eq!(top.wait, wait);
            assert_eq!(top.next(None, false), Next::Note);
        }
        assert_eq!(top.next(Some(true), true), Next::Stands);
        assert_eq!(top.changes, 0);
    }

    #[test]
    fn a_bottom_level_built_again_moved_gone_or_come_is_a_change() {
        let was = [(10, 1, 100), (20, 2, 200), (30, 0, 0)];
        let same = |now: &[Bottom]| same_bottoms(&was, now.iter().copied());
        assert!(same(&[(10, 1, 100), (20, 2, 200)]));
        // One the top level does not name may do as it likes.
        assert!(same(&[(5, 9, 9), (10, 1, 100), (15, 9, 9), (20, 2, 200), (25, 9, 9), (40, 9, 9)]));
        assert!(!same(&[(10, 1, 100), (20, 3, 200)]));
        assert!(!same(&[(10, 1, 100), (20, 2, 201)]));
        assert!(!same(&[(10, 1, 100)]));
        assert!(!same(&[(10, 1, 100), (20, 2, 200), (30, 4, 300)]));
        assert!(same_bottoms(&[], [(1, 1, 1)].into_iter()));
    }

    #[test]
    fn names_are_sorted_and_each_once() {
        let high = 0x12_0000_0000u64;
        let list = [desc(0.0, 1, 0, high), desc(1.0, 1, 0, 64), desc(2.0, 1, 0, high), desc(3.0, 1, 0, 0)];
        assert_eq!(names(&list), [64, high]);
        assert_eq!(noted(names(&list), None), [(64, 0, 0), (high, 0, 0)]);
    }

    #[test]
    fn the_census_tells_what_no_ray_can_meet() {
        let list = [
            desc(0.0, 0x81, 4, 64),
            desc(0.0, 0x81, 4, 64),
            desc(5.0, 0x80, 8, 64),
            desc(0.0, 0, 0, 64),
            desc(0.0, 0xFF, 0, 128),
            desc(0.0, 0xFF, 0, 0),
            desc(0.0, 0, 0, 0),
            [0; 16],
            desc(f32::NAN, 0xFF, 0, 64),
        ];
        let t = tally(&list, |at| (at == 64).then_some(12));
        assert_eq!(
            t,
            Tally {
                live: 3,
                triangles: 36,
                placeholders: 1,
                broken: 1,
                unnamed: 2,
                missing: 1,
                masked: 1,
                masks: [2, 0, 0, 0, 0, 0, 0, 3],
                opaque: 2,
                non_opaque: 1,
                twins: 1,
            }
        );
    }

    #[test]
    fn changes_count_descriptions_and_bottom_levels() {
        let a = (vec![desc(0.0, 1, 0, 64), desc(1.0, 1, 0, 128)], vec![(64, 1, 1), (128, 2, 2)]);
        assert_eq!(changes(&a, &a), (0, 0));
        let b = (
            vec![desc(0.0, 1, 0, 64), desc(2.0, 1, 0, 192), desc(3.0, 1, 0, 64)],
            vec![(64, 5, 1), (192, 3, 3)],
        );
        // 64 built again, 192 come, 128 gone.
        assert_eq!(changes(&a, &b), (2, 3));
    }

    #[test]
    fn only_a_read_far_below_ordinary_memory_is_slow() {
        assert!(!slow(491_328, 900));
        assert!(!slow(4 << 20, 2000));
        assert!(slow(491_328, 5000));
    }

    #[test]
    fn the_status_line_names_its_switch() {
        let line = format_status([3, 900, 1, 4, 5, 6]);
        assert!(line.contains("XIAOHU_RT_KEEP_TOPS") && line.contains("3 builds left out (900 instances)"), "{line}");
    }

    #[test]
    fn rebuild_inputs_gets_a_fresh_completion_flag() {
        let old_ran = Arc::new(AtomicBool::new(true));
        let first = Inputs {
            flags: 4,
            descs: Arc::new(vec![desc(0.0, 1, 0, 64)]),
            bottoms: Arc::new(vec![(64, 1, 100)]),
            ran: old_ran.clone(),
        };
        let rebuilt = first.for_rebuild();
        assert_eq!(rebuilt.flags, 4);
        assert!(!rebuilt.ran.load(Ordering::Acquire));
        assert!(old_ran.load(Ordering::Acquire));
        rebuilt.ran.store(true, Ordering::Release);
        assert!(rebuilt.ran.load(Ordering::Acquire));
    }

    #[test]
    fn instance_copy_rejects_card_written_and_in_flight_buffers() {
        assert!(!instance_copy_unreadable(false, false, false, false));
        assert!(instance_copy_unreadable(true, false, false, false));
        assert!(instance_copy_unreadable(false, true, false, false));
        assert!(instance_copy_unreadable(false, false, true, false));
        assert!(instance_copy_unreadable(false, false, false, true));
    }
}
