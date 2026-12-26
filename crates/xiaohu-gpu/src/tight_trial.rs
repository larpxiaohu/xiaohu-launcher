//! What a program of ours must show before it is bound in the place of one of
//! the title's culling programs (`crate::tight_cull`).
//!
//! Licensed under GPL-3.0-or-later.
//!
//! The first form of the closer test hung the card: it read the title's
//! constants through the wrong slot of the view heap, took what lay there for
//! numbers of views, and read past the heap's end. Nothing outside the game
//! had shown it. So now each program is on trial at first:
//!
//! In one frame of [`TRY`] the title's own dispatch stands between two short
//! programs of ours. The first notes the title's counts in a buffer of ours.
//! Then the title's program runs, as ever, and behind it ours, with the same
//! arguments and bindings, which writes into that buffer alone what it would
//! have kept by the title's rule. The last holds the counts and the lists the
//! title has written against that, on the card. Nothing of the title's is
//! written, whatever ours makes of its bindings, and no index leaves the heap.
//!
//! Only when enough dispatches of a program have agreed in every draw
//! ([`Tried::verdict`]) is ours bound for the title's. One that differs is
//! refused for the run, and the log says in what.

use std::sync::atomic::{
    AtomicBool, AtomicU8, AtomicU32, AtomicUsize,
    Ordering::{Relaxed, SeqCst},
};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R32_TYPELESS, DXGI_SAMPLE_DESC};

use crate::host::HostList;
use crate::pipeline::host::HostPipeline;
use crate::tight_cull::{Form, PROGRAMS};

/// One frame of so many is a trial. Two sets take turns; one whose lists have not
/// all landed or been dropped sits its turn out ([`Ledger`]).
const TRY: u64 = 12;
/// Dispatches tried in a frame at most.
const PLACES: usize = 32;
/// A dispatch's part of the buffer: what came out, then eight words for each of
/// the title's records (`tight_cull.hlsl`). The counts of single objects are 2,048
/// records, those of batches were up to 4,892 in the recorded frame. More than fit
/// are counted as outside: refused.
const OUT: usize = 192;
const RECORDS: usize = 8192;
/// Where in front of its part the last program leaves the trial's own number.
const STAMP: usize = 13;
/// And there the groups that lay on the edge of a test, where two programs may round
/// differently: those alone may differ.
const EDGES: usize = 14;
/// Why lists differ: its format is none we know (never read), the groups of a draw
/// name different begins, other entries. Then the first such draw of one group, and
/// the first of more: record + 1, groups, begin, begin again, count before, the
/// title's first entry, the sum of its marks, ours.
const CAUSES: usize = 15;
const TOLD: [usize; 2] = [18, 26];
const TELLS: usize = 8;
const PART: usize = OUT + 32 * RECORDS;
/// Thread groups of the programs that go through the records.
const GROUPS: u32 = RECORDS as u32 / 64;

/// On trial; bound for the title's; never.
const TRIAL: u8 = 0;
const PROVEN: u8 = 1;
const REFUSED: u8 = 2;
/// No new trials until the other set has been read, even if it lands late.
const DRAIN: [u8; 2] = [3, 4];
static STAGE: [AtomicU8; 2] = [const { AtomicU8::new(TRIAL) }; 2];

/// Whether program `which` has shown that it reads what the title's reads.
#[inline]
pub(crate) fn proven(which: usize) -> bool {
    STAGE[which].load(Relaxed) == PROVEN
}

/// The buffer the programs of a trial frame write, and where what came out is read.
struct Set {
    ours: ID3D12Resource,
    back: ID3D12Resource,
    at: *const u32,
}
// SAFETY: made once; the pointer is of a buffer that stays mapped, and is read when
// the card is done with it.
unsafe impl Send for Set {}
// SAFETY: as above.
unsafe impl Sync for Set {}

/// Whose lists use the two sets of something the card writes and the processor
/// reads: a set is read and taken again only when each list that has a place in it
/// has landed (its submission's fence is reached) or was dropped. Frames say
/// nothing of that: a list can be sent late, or never.
pub(crate) struct Ledger<const N: usize> {
    /// 1 or 2: what is recorded now goes into that set; 0: nowhere.
    on: AtomicU8,
    /// Lists' places not settled yet, by set.
    open: [AtomicU32; 2],
    taken: [AtomicUsize; 2],
    /// By set and place: 0 nothing; [`RECORDED`] and [`LANDED`] with what the place's
    /// owner says of it (1 to 63).
    state: [[AtomicU8; N]; 2],
}

const RECORDED: u8 = 64;
const LANDED: u8 = 128;

impl<const N: usize> Ledger<N> {
    pub(crate) const fn new() -> Self {
        Self {
            on: AtomicU8::new(0),
            open: [const { AtomicU32::new(0) }; 2],
            taken: [const { AtomicUsize::new(0) }; 2],
            state: [const { [const { AtomicU8::new(0) }; N] }; 2],
        }
    }

    #[inline(always)]
    pub(crate) fn on(&self) -> bool {
        self.on.load(Relaxed) != 0
    }

    pub(crate) fn off(&self) {
        self.on.store(0, SeqCst);
    }

    /// Before set `set` is used again (nothing is recorded into either meanwhile):
    /// what its places held, each with what its owner said. None: a list with a place
    /// in it may still run.
    pub(crate) fn settled(&self, set: usize) -> Option<impl Iterator<Item = (usize, u8)> + '_> {
        self.off();
        if self.open[set].load(SeqCst) != 0 {
            return None;
        }
        self.taken[set].store(0, SeqCst);
        Some(
            self.state[set]
                .iter()
                .enumerate()
                .filter_map(|(place, state)| {
                    let state = state.swap(0, SeqCst);
                    (state & LANDED != 0).then_some((place, state & 63))
                }),
        )
    }

    /// What is recorded from now on goes into `set`, which was [`Self::settled`].
    pub(crate) fn begins(&self, set: usize) {
        self.on.store(set as u8 + 1, SeqCst);
    }

    /// A place for something in a list: (set, place). It is open until
    /// [`Self::settles`] is told of it.
    pub(crate) fn takes(&self) -> Option<(usize, usize)> {
        let set = usize::from(self.on.load(SeqCst)).checked_sub(1)?;
        self.open[set].fetch_add(1, SeqCst);
        // Again, now that it is open: either this sees that the set was closed, or who
        // wants to read it sees that it is open.
        if usize::from(self.on.load(SeqCst)) != set + 1 {
            self.open[set].fetch_sub(1, SeqCst);
            return None;
        }
        let place = self.taken[set].fetch_add(1, SeqCst);
        if place >= N {
            self.open[set].fetch_sub(1, SeqCst);
            return None;
        }
        Some((set, place))
    }

    /// All commands of the place stand in the list; `says`: 1 to 63.
    pub(crate) fn recorded(&self, (set, place): (usize, usize), says: u8) {
        self.state[set][place].store(RECORDED | says, SeqCst);
    }

    /// Its list has run (`landed`), or will not.
    fn settles(&self, (set, place): (usize, usize), landed: bool) {
        let state = self.state[set][place].load(SeqCst);
        let now = if landed && state & RECORDED != 0 {
            LANDED | (state & 63)
        } else {
            0
        };
        self.state[set][place].store(now, SeqCst);
        self.open[set].fetch_sub(1, SeqCst);
    }
}

/// What a host list holds: its places in the two ledgers, the trials' and the looks'
/// of `crate::tight_cull`.
#[derive(Default)]
pub(crate) struct OnList {
    used: AtomicBool,
    places: Mutex<Vec<(bool, (usize, usize))>>,
}

impl OnList {
    pub(crate) fn note(&self, look: bool, place: (usize, usize)) {
        self.places
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((look, place));
        self.used.store(true, Relaxed);
    }
}

/// A list that goes without having been reset. A submission holds its lists until they
/// have landed, so nothing of it runs any more, or ever did.
impl Drop for OnList {
    fn drop(&mut self) {
        if *self.used.get_mut() {
            settle(self, false);
        }
    }
}

#[cold]
fn settle(held: &OnList, landed: bool) {
    held.used.store(false, Relaxed);
    let places = std::mem::take(&mut *held.places.lock().unwrap_or_else(|e| e.into_inner()));
    for (look, place) in places {
        if look {
            crate::tight_cull::LOOKED.settles(place, landed);
        } else {
            LEDGER.settles(place, landed);
        }
    }
}

/// The card has run `list`.
#[inline]
pub(crate) fn landed(list: &HostList) {
    if list.tight.used.load(Relaxed) {
        settle(&list.tight, true);
    }
}

/// `list` is not sent after all, or is reset: its last run is over.
#[inline]
pub(crate) fn dropped(list: &HostList) {
    if list.tight.used.load(Relaxed) {
        settle(&list.tight, false);
    }
}

static LEDGER: Ledger<PLACES> = Ledger::new();
/// By set and place: the number the trial there must leave ([`STAMP`]).
static STAMPS: [[AtomicU32; PLACES]; 2] = [const { [const { AtomicU32::new(0) }; PLACES] }; 2];
/// And the format of the title's list there.
static FORMATS: [[AtomicU32; PLACES]; 2] = [const { [const { AtomicU32::new(0) }; PLACES] }; 2];
static LAST_STAMP: AtomicU32 = AtomicU32::new(0);

static SETS: [OnceLock<Option<Set>>; 2] = [const { OnceLock::new() }; 2];
static FAILED: AtomicBool = AtomicBool::new(false);
static TRIED: Mutex<[Tried; 2]> = Mutex::new([Tried::NONE; 2]);

/// What came out of the trials of a program.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Tried {
    frames: u32,
    dispatches: u32,
    /// Draws whose groups were counted, and the groups.
    draws: u64,
    groups: u64,
    /// Groups the closer test would keep, and draws it would leave nothing of.
    closer: u64,
    gone: u64,
    edges: u64,
    /// Draws with another count, with another list, whose record is not laid out as
    /// ours thinks; groups counted outside the title's records.
    differs: [u64; 4],
    /// Of the first of those: the record and one more, the title's count, ours, where
    /// the list begins, groups without a place in it.
    first: [u32; 5],
    causes: [u64; 3],
    told: [[u32; TELLS]; 2],
    /// The formats of the title's lists, one or two.
    formats: [u32; 2],
}

impl Tried {
    const NONE: Self = Self {
        frames: 0,
        dispatches: 0,
        draws: 0,
        groups: 0,
        closer: 0,
        gone: 0,
        edges: 0,
        differs: [0; 4],
        first: [0; 5],
        causes: [0; 3],
        told: [[0; TELLS]; 2],
        formats: [0; 2],
    };
    /// So much must have agreed.
    const FRAMES: u32 = 10;
    const DISPATCHES: u32 = 60;
    const DRAWS: u64 = 3000;

    /// One dispatch: the 16 words `tight_cull.hlsl` leaves in front of its part.
    /// `format`: of the title's list.
    fn add(&mut self, out: &[u32; OUT / 4], format: u32) {
        self.dispatches += 1;
        if !self.formats.contains(&format)
            && let Some(free) = self.formats.iter_mut().find(|f| **f == 0)
        {
            *free = format;
        }
        for (sum, word) in self.causes.iter_mut().zip(&out[CAUSES..]) {
            *sum += u64::from(*word);
        }
        for (told, at) in self.told.iter_mut().zip(TOLD) {
            if told[0] == 0 {
                told.copy_from_slice(&out[at..at + TELLS]);
            }
        }
        for (sum, word) in [
            &mut self.draws,
            &mut self.groups,
            &mut self.closer,
            &mut self.gone,
        ]
        .into_iter()
        .zip(&out[..4])
        {
            *sum += u64::from(*word);
        }
        self.edges += u64::from(out[EDGES]);
        for (sum, word) in self.differs.iter_mut().zip(&out[4..8]) {
            *sum += u64::from(*word);
        }
        if self.first[0] == 0 {
            self.first.copy_from_slice(&out[8..13]);
        }
    }

    /// [`TRIAL`]: not enough yet.
    fn verdict(&self) -> u8 {
        if self.differs != [0; 4] {
            REFUSED
        } else if self.frames >= Self::FRAMES
            && self.dispatches >= Self::DISPATCHES
            && self.draws >= Self::DRAWS
            // Where much lies on an edge, little was compared.
            && self.edges * 20 <= self.groups
        {
            PROVEN
        } else {
            TRIAL
        }
    }

    /// Called only after reading all landed places of `set`. The other set
    /// may already contain a difference, or still be on its way to the card.
    fn after_set(&mut self, stage: u8, set: usize, told: bool) -> u8 {
        if stage != TRIAL && stage != DRAIN[set] {
            return stage;
        }
        if told {
            self.frames += 1;
        }
        match self.verdict() {
            PROVEN if stage == TRIAL => DRAIN[1 - set],
            verdict => verdict,
        }
    }

    /// What is known of lists that differ.
    fn lists(&self) -> String {
        let [one, more] = self.told;
        format!(
            "format {:?}; {} not read for their format, {} with groups that name different begins, {} with other \
             entries; first of one group: record + 1 {}, begin {} / {}, count before {}, the title's entry {:#x}, ours \
             {:#x}; first of more: record + 1 {}, {} groups, begin {} / {}, count before {}, the title's first entry \
             {:#x}, sum {:#x}, ours {:#x}",
            self.formats,
            self.causes[0],
            self.causes[1],
            self.causes[2],
            one[0],
            one[2],
            one[3],
            one[4],
            one[5],
            unmark(one[7]),
            more[0],
            more[1],
            more[2],
            more[3],
            more[4],
            more[5],
            more[6],
            more[7],
        )
    }

    fn line(&self, name: &str) -> String {
        let share =
            100.0 * self.groups.saturating_sub(self.closer) as f64 / self.groups.max(1) as f64;
        let tried = format!(
            "tight cull: trial of the program for {name}: {} dispatches in {} frames, {} draws with {} mesh groups, {} of them on an edge",
            self.dispatches, self.frames, self.draws, self.groups, self.edges
        );
        match self.verdict() {
            REFUSED => format!(
                "{tried}: NOT as the title's: {} draws with another count, {} with another list, {} records laid out \
                 otherwise, {} groups counted outside; the first (record + 1, the title's count, ours, begin of its \
                 list, groups without a place): {:?}. Of the lists: {}. The title's own stays for this run",
                self.differs[0],
                self.differs[1],
                self.differs[2],
                self.differs[3],
                self.first,
                self.lists()
            ),
            verdict => format!(
                "{tried}: all as the title's{}; the closer test would leave out {share:.1} % of the groups and {} draws \
                 whole",
                if verdict == PROVEN {
                    ", proven"
                } else {
                    " so far"
                },
                self.gone
            ),
        }
    }
}

/// The entry whose mark (`Mark` in `tight_cull.hlsl`) is `mark`.
const fn unmark(mark: u32) -> u32 {
    const TIMES: u32 = 0x9E37_79B1;
    // Its inverse: each step doubles the bits that are right.
    let mut inverse = TIMES;
    let mut step = 0;
    while step < 5 {
        inverse = inverse.wrapping_mul(2u32.wrapping_sub(TIMES.wrapping_mul(inverse)));
        step += 1;
    }
    let mixed = mark.wrapping_sub(1).wrapping_mul(inverse);
    mixed ^ (mixed >> 15) ^ (mixed >> 30)
}

/// Frame `begun` begins; `wanted`: programs may be tried in it (`crate::tight_cull`
/// knows the moment and which). Reads what the set in turn has to say first.
pub(crate) fn frame_begins(begun: u64, wanted: bool) {
    if !wanted || !begun.is_multiple_of(TRY) || FAILED.load(Relaxed) {
        LEDGER.off();
        return;
    }
    let set = (begun / TRY % 2) as usize;
    let Some(room) = SETS[set].get_or_init(make_set).as_ref() else {
        FAILED.store(true, Relaxed);
        LEDGER.off();
        return;
    };
    let Some(landed) = LEDGER.settled(set) else {
        // Its lists are under way: no trial in this frame.
        return;
    };
    {
        let mut tried = TRIED.lock().unwrap_or_else(|e| e.into_inner());
        let mut told = [false; 2];
        for (place, says) in landed {
            let which = usize::from(says) - 1;
            // SAFETY: it lies in the mapped buffer; the list that wrote it has landed, and
            // no other has this place.
            let out = unsafe {
                room.at
                    .add(place * OUT / 4)
                    .cast::<[u32; OUT / 4]>()
                    .read_volatile()
            };
            if out[STAMP] != STAMPS[set][place].load(Relaxed) {
                // Not what this trial wrote: it says nothing.
                continue;
            }
            tried[which].add(&out, FORMATS[set][place].load(Relaxed));
            told[which] = true;
        }
        for which in 0..2 {
            let stage = STAGE[which].load(Relaxed);
            let verdict = tried[which].after_set(stage, set, told[which]);
            if stage == verdict {
                continue;
            }
            STAGE[which].store(verdict, SeqCst);
            let line = tried[which].line(PROGRAMS[which].name);
            match verdict {
                REFUSED => tracing::warn!("{line}"),
                PROVEN => tracing::info!("{line}"),
                _ => {}
            }
        }
    }
    LEDGER.begins(set);
}

/// Whether a dispatch recorded now is asked about.
#[inline(always)]
pub(crate) fn now() -> bool {
    LEDGER.on()
}

/// A dispatch on trial.
pub(crate) struct Trial {
    which: usize,
    set: usize,
    place: usize,
    stamp: u32,
    /// The programs before the title's, for ours, and behind both.
    programs: [&'static ID3D12PipelineState; 3],
}

/// Whether a dispatch of `p` recorded into `list` now is tried, and where. (Asked
/// with [`now`].) The list holds the place from here on, whatever becomes of it. Not
/// in a list for the second queue: the buffers are used on one queue alone.
#[inline(never)]
pub(crate) fn asks(
    list: &HostList,
    p: &HostPipeline,
    wanted: impl Fn(usize) -> bool,
) -> Option<Trial> {
    if list.is_compute() {
        return None;
    }
    let hash = p.stages.first()?.shader.hash_u64;
    let which = PROGRAMS.iter().position(|q| q.hash == hash)?;
    if STAGE[which].load(Relaxed) != TRIAL || !wanted(which) {
        return None;
    }
    // (All three are asked for, so that all are made at once.)
    let [before, ours, behind] = [Form::Before, Form::Trial, Form::Compare]
        .map(|form| crate::tight_cull::made(which, form, p));
    let programs = [before?, ours?, behind?];
    let (set, place) = LEDGER.takes()?;
    // The set may have reopened while the pipelines were being made.
    if STAGE[which].load(SeqCst) != TRIAL {
        LEDGER.settles((set, place), false);
        return None;
    }
    list.tight.note(false, (set, place));
    SETS[set].get()?.as_ref()?;
    // (Never 0, which an empty buffer holds.)
    let stamp = LAST_STAMP.fetch_add(1, Relaxed) | 1 << 31;
    STAMPS[set][place].store(stamp, Relaxed);
    Some(Trial {
        which,
        set,
        place,
        stamp,
        programs,
    })
}

/// All compute writes before are there for all that follows.
fn wait(list: &HostList) {
    crate::barriers::wait(list, crate::barriers::Wait::WindowVisibility);
}

fn mark(list: &HostList) {
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_compute(list);
}

impl Trial {
    /// Which entry of the program's table is the list the title writes.
    pub(crate) fn list_entry(&self) -> u64 {
        // `Word(BATCH ? 4 : 3)` in the source.
        3 + self.which as u64
    }

    /// Right before the title's dispatch, with everything set for it: its counts are
    /// noted. `view`: a free slot of the bound view heap, as the processor writes it;
    /// `param`: the root constants of the user data, `slot` that slot's number;
    /// `title`: the title's pipeline, bound again behind it; `format`: of its list's
    /// typed view, 0 for any other. False: nothing was recorded.
    pub(crate) fn before(
        &self,
        list: &HostList,
        view: D3D12_CPU_DESCRIPTOR_HANDLE,
        (param, slot): (u32, u32),
        title: &ID3D12PipelineState,
        format: u32,
    ) -> bool {
        let (Some(host), Some(set)) = (
            crate::host::host(),
            SETS[self.set].get().and_then(Option::as_ref),
        ) else {
            return false;
        };
        let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: 0,
                    NumElements: (PLACES * PART / 4) as u32,
                    StructureByteStride: 0,
                    CounterOffsetInBytes: 0,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                },
            },
        };
        // SAFETY: a live buffer, and a slot this list alone holds.
        unsafe {
            host.device.CreateUnorderedAccessView(
                &set.ours,
                None::<&ID3D12Resource>,
                Some(&desc),
                view,
            );
        }
        // The title's counts may still be written by what came before.
        wait(list);
        mark(list);
        // SAFETY: an open list with the title's root signature and arguments set; the four
        // dwords lie in the user data (`State::trial_begins` has seen that it is as long),
        // and the title's program does not read them (`crate::tight_cull`, `fits`).
        unsafe {
            list.list.SetComputeRoot32BitConstant(param, slot, 0);
            list.list
                .SetComputeRoot32BitConstant(param, (self.place * PART) as u32, 1);
            list.list.SetComputeRoot32BitConstant(param, self.stamp, 2);
            list.list.SetComputeRoot32BitConstant(param, format, 3);
            list.list.SetPipelineState(self.programs[0]);
            list.list.Dispatch(GROUPS, 1, 1);
        }
        wait(list);
        // SAFETY: an open list and a live pipeline.
        unsafe { list.list.SetPipelineState(title) };
        FORMATS[self.set][self.place].store(format, Relaxed);
        true
    }

    /// Right behind the title's dispatch: ours, by `again`, which records the title's
    /// call once more; then the comparison.
    pub(crate) fn after(self, list: &HostList, title: &ID3D12PipelineState, again: impl FnOnce()) {
        let Some(set) = SETS[self.set].get().and_then(Option::as_ref) else {
            return;
        };
        // The title's program has written counts and lists. Ours reads other parts of the
        // same buffers (the batches' counts lie in the heap its constants lie in).
        wait(list);
        mark(list);
        // SAFETY: an open list and live pipelines of the title's root signature.
        unsafe { list.list.SetPipelineState(self.programs[1]) };
        again();
        wait(list);
        mark(list);
        // SAFETY: as above.
        unsafe {
            list.list.SetPipelineState(self.programs[2]);
            list.list.Dispatch(GROUPS, 1, 1);
        }
        wait(list);
        crate::barriers::copy_buffers_before(list, &[&set.ours], &[]);
        crate::barriers::drop_covered::work(list);
        // SAFETY: an open list and two buffers of ours; the place is this trial's alone.
        unsafe {
            list.list.CopyBufferRegion(
                &set.back,
                (self.place * OUT) as u64,
                &set.ours,
                (self.place * PART) as u64,
                OUT as u64,
            );
        }
        crate::barriers::dirty_stages::mark_copy(list);
        crate::barriers::copy_buffers_after(list, &[&set.ours], &[]);
        // SAFETY: as above.
        unsafe { list.list.SetPipelineState(title) };
        LEDGER.recorded((self.set, self.place), self.which as u8 + 1);
    }
}

fn make_set() -> Option<Set> {
    let device = &crate::host::host()?.device;
    let buffer = |kind, size: usize, flags, state| -> windows::core::Result<ID3D12Resource> {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: kind,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: flags,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain object creation.
        unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                state,
                None,
                &mut made,
            )?;
        }
        made.ok_or_else(windows::core::Error::empty)
    };
    let made = || -> windows::core::Result<Set> {
        let ours = buffer(
            D3D12_HEAP_TYPE_DEFAULT,
            PLACES * PART,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COMMON,
        )?;
        let back = buffer(
            D3D12_HEAP_TYPE_READBACK,
            PLACES * OUT,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )?;
        let mut at = std::ptr::null_mut();
        // SAFETY: a read-back buffer may stay mapped.
        unsafe { back.Map(0, None, Some(&mut at)) }?;
        Ok(Set {
            ours,
            back,
            at: at.cast_const().cast(),
        })
    };
    match made() {
        Ok(set) if !set.at.is_null() => Some(set),
        Ok(_) => None,
        Err(error) => {
            tracing::warn!(%error, "tight cull: no buffers for the trial; the title's own programs stay");
            None
        }
    }
}

/// With the other lines of `crate::tight_cull::report`: a trial that goes on.
pub(crate) fn report() {
    let tried = *TRIED.lock().unwrap_or_else(|e| e.into_inner());
    for (which, tried) in tried.iter().enumerate() {
        if STAGE[which].load(Relaxed) == TRIAL && tried.frames != 0 {
            tracing::info!("{}", tried.line(PROGRAMS[which].name));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a dispatch leaves: draws, groups, kept by ours, gone, then what differs.
    fn out(words: [u32; 8]) -> [u32; OUT / 4] {
        let mut out = [0; OUT / 4];
        out[..8].copy_from_slice(&words);
        out
    }

    #[test]
    fn a_program_is_proven_by_enough_that_agrees() {
        let mut tried = Tried::default();
        assert_eq!(tried, Tried::NONE);
        assert_eq!(tried.verdict(), TRIAL);
        for _ in 0..Tried::DISPATCHES {
            tried.add(&out([50, 400, 300, 5, 0, 0, 0, 0]), 42);
        }
        assert_eq!(Tried::DISPATCHES, 60);
        assert_eq!(tried.verdict(), TRIAL, "all in one frame");
        tried.frames = Tried::FRAMES;
        assert_eq!(tried.verdict(), PROVEN);
        assert_eq!(
            (tried.draws, tried.groups, tried.closer, tried.gone),
            (3000, 24_000, 18_000, 300)
        );
        let said = tried.line("objects");
        assert!(said.contains("all as the title's, proven"), "{said}");
        assert!(
            said.contains("25.0 % of the groups and 300 draws"),
            "{said}"
        );
    }

    #[test]
    fn proof_waits_for_the_other_set_even_if_it_lands_late() {
        for late in [false, true] {
            let ledger = Ledger::<1>::new();
            ledger.begins(1);
            let bad = ledger.takes().unwrap();
            ledger.recorded(bad, 1);
            if !late {
                ledger.settles(bad, true);
            }
            let mut tried = Tried {
                frames: Tried::FRAMES - 1,
                dispatches: Tried::DISPATCHES,
                draws: Tried::DRAWS,
                ..Tried::NONE
            };
            let stage = tried.after_set(TRIAL, 0, true);
            assert_eq!(stage, DRAIN[1]);
            let mut clean = tried;
            assert_eq!(clean.after_set(stage, 1, false), PROVEN, "an empty set also drains");
            if late {
                assert!(ledger.settled(1).is_none());
                assert_eq!(tried.after_set(stage, 0, false), stage);
                ledger.settles(bad, true);
            }
            for _ in ledger.settled(1).unwrap() {
                tried.add(&out([1, 9, 8, 0, 0, 1, 0, 0]), 42);
            }
            assert_eq!(tried.after_set(stage, 1, true), REFUSED);
        }
    }

    #[test]
    fn a_set_is_read_only_when_every_list_with_a_place_in_it_is_over() {
        static L: Ledger<2> = Ledger::new();
        assert_eq!(L.takes(), None, "off");
        assert_eq!(L.settled(0).map(Iterator::count), Some(0));
        L.begins(0);
        let (a, b) = (L.takes().unwrap(), L.takes().unwrap());
        assert_eq!((a, b), ((0, 0), (0, 1)));
        assert_eq!(L.takes(), None, "full");
        L.recorded(a, 1);
        L.recorded(b, 2);
        // However many frames later: nothing has landed.
        assert!(L.settled(0).is_none());
        assert_eq!(L.takes(), None, "and nothing is recorded meanwhile");
        L.settles(a, true);
        assert!(L.settled(0).is_none(), "one is still under way");
        // The other set can be used.
        assert_eq!(L.settled(1).map(Iterator::count), Some(0));
        L.begins(1);
        assert_eq!(L.takes(), Some((1, 0)));
        // The second list was dropped: its place says nothing.
        L.settles(b, false);
        assert_eq!(L.settled(0).unwrap().collect::<Vec<_>>(), [(0, 1)]);
        assert_eq!(L.settled(0).unwrap().count(), 0, "read once");
        // Landed, but its commands were never all recorded.
        L.settles((1, 0), true);
        assert_eq!(L.settled(1).unwrap().count(), 0);
    }

    #[test]
    fn too_much_on_the_edge_proves_nothing() {
        let mut tried = Tried {
            frames: 99,
            dispatches: 999,
            draws: 99_999,
            groups: 1000,
            edges: 50,
            ..Tried::NONE
        };
        assert_eq!(tried.verdict(), PROVEN);
        tried.edges = 51;
        assert_eq!(tried.verdict(), TRIAL);
    }

    #[test]
    fn a_mark_gives_its_entry_back() {
        let mark = |e: u32| (e ^ (e >> 15)).wrapping_mul(0x9E37_79B1).wrapping_add(1);
        for entry in [0, 1, 0x35, 0xb3d1_0035, 0x7fa4_87ff, 0x8000_0000, u32::MAX] {
            assert_eq!(unmark(mark(entry)), entry, "{entry:#x}");
        }
    }

    /// The run of 25 Dec: every list differed, and the line did not say why.
    #[test]
    fn the_line_says_why_lists_differ() {
        let mut words = out([2, 11, 11, 0, 0, 2, 0, 0]);
        words[CAUSES..CAUSES + 3].copy_from_slice(&[0, 0, 2]);
        // (0x9e3779b2 is the mark of entry 1.)
        words[18..26].copy_from_slice(&[773, 1, 5440, 5440, 3, 0x77, 5, 0x9e37_79b2]);
        words[26..34].copy_from_slice(&[9, 10, 640, 640, 0, 0x88, 6, 7]);
        let mut tried = Tried::default();
        tried.add(&words, 42);
        tried.add(&words, 42);
        assert_eq!(tried.verdict(), REFUSED);
        let said = tried.line("objects");
        for part in [
            "format [42, 0]; 0 not read for their format, 0 with groups that name different begins, 4 with other entries",
            "record + 1 773, begin 5440 / 5440, count before 3, the title's entry 0x77, ours 0x1;",
            "record + 1 9, 10 groups, begin 640 / 640, count before 0, the title's first entry 0x88, sum 0x6, ours 0x7",
        ] {
            assert!(said.contains(part), "{part}: {said}");
        }
    }

    #[test]
    fn dispatches_that_counted_nothing_prove_nothing() {
        let mut tried = Tried::default();
        for _ in 0..100 {
            tried.add(&out([0; 8]), 42);
            tried.frames += 1;
        }
        assert_eq!(tried.verdict(), TRIAL);
    }

    #[test]
    fn one_difference_of_any_kind_refuses() {
        for kind in 4..8 {
            let mut tried = Tried {
                frames: 99,
                dispatches: 999,
                draws: 99_999,
                ..Tried::NONE
            };
            assert_eq!(tried.verdict(), PROVEN);
            let mut words = out([1, 9, 9, 0, 0, 0, 0, 0]);
            words[kind] = 1;
            words[8..13].copy_from_slice(&[17, 9, 8, 640, 0]);
            tried.add(&words, 42);
            assert_eq!(tried.verdict(), REFUSED, "{kind}");
            // The first stays the first.
            words[8] = 40;
            tried.add(&words, 42);
            assert_eq!(tried.first, [17, 9, 8, 640, 0]);
            assert!(tried.line("batches").contains("NOT as the title's"));
        }
    }

    #[test]
    fn the_parts_lie_where_the_program_looks() {
        // `Out`, `Beside` and `RECORDS` in the source.
        let source = include_str!("tight_cull.hlsl");
        for said in [
            "static const uint RECORDS = 8192u;",
            "return ud[0].y + 4u * word;",
            "return ud[0].y + 192u + 32u * record;",
            "if (i < 48) ours.Store(Out(i), 0);",
            "Word(BATCH ? 4 : 3)), format = ud[0].w;",
        ] {
            assert!(source.contains(said), "{said}");
        }
        assert_eq!((OUT, RECORDS, PART % 64), (192, 8192, 0));
        assert_eq!(GROUPS, 128);

        // The words in front of a part, by their names there: each at the place it is read
        // from here, and none on another's.
        let (_, names) = source.split_once("static const uint JUDGED = 0,").expect("the names of the words");
        let names = format!("JUDGED = 0,{}", names.split_once(';').expect("their end").0);
        let there: Vec<(&str, usize)> = names
            .split(',')
            .map(|word| word.split_once('=').expect("a name and its place"))
            .map(|(name, at)| (name.trim(), at.trim().parse().expect("a number")))
            .collect();
        // As `Tried::add` takes them, with how many words each is.
        let here = [
            ("JUDGED", 0, 1),
            ("GROUPS", 1, 1),
            ("CLOSER", 2, 1),
            ("GONE", 3, 1),
            ("COUNT_DIFFERS", 4, 1),
            ("LIST_DIFFERS", 5, 1),
            ("ODD_RECORD", 6, 1),
            ("OUTSIDE", 7, 1),
            ("FIRST_BAD", 8, 5),
            ("STAMP", STAMP, 1),
            ("EDGES", EDGES, 1),
            ("UNREAD", CAUSES, 1),
            ("BEGINS", CAUSES + 1, 1),
            ("SUMS", CAUSES + 2, 1),
            ("ONE_GROUP", TOLD[0], TELLS),
            ("MORE_GROUPS", TOLD[1], TELLS),
        ];
        assert_eq!(there, here.map(|(name, at, _)| (name, at)));
        for (word, next) in here.iter().zip(&here[1..]) {
            assert!(word.1 + word.2 <= next.1, "{} lies on {}", word.0, next.0);
        }
        assert!(TOLD[1] + TELLS <= OUT / 4);
    }
}
