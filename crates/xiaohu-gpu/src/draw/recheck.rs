//! `XIAOHU_RECORDER_FAST_CHECK`: of the answers the bind path gives without
//! asking again, one in so many is asked for the slow way as well, and the two
//! are compared.
//!
//! What is looked at:
//! - a placed view a list's own cache answered (`XIAOHU_RECORDER_FAST`,
//!   `State::lookup_placed_cached`), against the view found under its lock;
//! - a table's list that stands with nothing owed: each entry the stage reads,
//!   against the record in the slot now, the view found for it, what a making
//!   of that view would find now, and whether the host list holds its copy;
//! - a repeated read left out (`XIAOHU_DEDUP_READABLE`), by doing it: it must
//!   hold nothing the list did not hold, note no use, and answer the same;
//! - a stage's own list of a table kept (`XIAOHU_OWN_LIST_KEEP`), by making it;
//! - a whole stage left out (`XIAOHU_BIND_STAGE_SKIP`), as its `verify` does.
//!
//! The commands recorded are those of the fast answer; a difference is counted
//! by its cause, and the first few are said. A change made while an answer is
//! looked at is no difference: it is passed over, and counted so.
//!
//! The check works with the other switches off as well. What it finds then is
//! not theirs.

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use super::{Built, HostList, OWED, Own, Reads, Steady, unpack_table_slot};
use crate::descriptor::stage::{self, Live, Taken};
use crate::descriptor::{DecodedRecord, Record};

/// Which kind of answer was looked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(super) enum Of {
    Placed,
    Standing,
    Repeated,
    Direct,
    OwnList,
}

const KINDS: usize = Of::OwnList as usize + 1;
const KIND_WORDS: [&str; KINDS] =
    ["placed view", "standing table", "repeated read", "repeated direct read", "stage's own list"];

/// What is different.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(super) enum Why {
    /// The table's slot holds another record than its list was built from.
    Record,
    /// The record's view is found in another slot, or nowhere.
    Slot,
    /// The buffer copy at the view's address is another one.
    Copy,
    /// A texture view has another host side.
    HostSide,
    /// The host list does not hold the copy.
    NotHeld,
    /// The host list has no use of the texture noted, or another one.
    NotUsed,
    /// The read done again answers otherwise.
    Answer,
}

const CAUSES: usize = Why::Answer as usize + 1;
const CAUSE_WORDS: [&str; CAUSES] = [
    "another record in the slot",
    "the view in another slot",
    "another buffer copy",
    "another host side of the texture",
    "a copy the list does not hold",
    "a use of a texture the list has not noted",
    "another answer",
];

static LOOKED: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
static PASSED: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
static DIFFERENT: [[AtomicU64; CAUSES]; KINDS] = [const { [const { AtomicU64::new(0) }; CAUSES] }; KINDS];
/// Differences said, and waited for ([`told_meanwhile`]).
static SAID: AtomicU64 = AtomicU64::new(0);
const SAID_MOST: u64 = 32;

thread_local! {
    /// The answers the thread gives before the next one looked at.
    static UNTIL_NEXT: Cell<u32> = const { Cell::new(0) };
}

/// Whether the answer about to be given is one to look at.
#[inline]
pub(super) fn due() -> bool {
    let every = crate::perf_flags::recorder_fast_check();
    every != 0 && UNTIL_NEXT.with(|until| one_in(until, every))
}

fn one_in(until: &Cell<u32>, every: u32) -> bool {
    match until.get() {
        0 => {
            until.set(every - 1);
            true
        }
        n => {
            until.set(n - 1);
            false
        }
    }
}

/// The placed view `taken`, which the cache of a list gave for `r` under the
/// count `moved` (`crate::descriptor::stage::moved`).
#[cold]
pub(super) fn placed(r: &Record, live: &Live, moved: u64, taken: &Taken) {
    let why = match stage::find(r, live) {
        Some(slow) if slow.index() == taken.index() => shows_another(taken),
        // A view of per-frame memory another thread made, or this one in the
        // set before: found by its thread in its set alone, and as good.
        _ if stage::framed_slot(taken.index()) => shows_another(taken),
        _ => Some(Why::Slot),
    };
    let changed = stage::moved() != moved || (why.is_some() && told_meanwhile(taken));
    note(Of::Placed, why, changed, format_args!("record {:#x} {:#x}, slot {:#x}", r.i, r.generation, taken.index()));
}

/// The list `built` of the table at `table`, which stands for a stage that
/// reads `reads` of it with nothing owed. `in_heap`: how many of its entries
/// have a record. `persistent`: the title's number of a persistent table.
#[cold]
pub(super) fn standing(
    built: &Built,
    live: &Live,
    list: &HostList,
    table: u64,
    in_heap: u32,
    reads: Reads<'_>,
    persistent: Option<u32>,
) {
    let found = differing_entry(built, live, list, table, in_heap, reads);
    let changed = found.as_ref().is_some_and(|(_, why, taken)| {
        can_change(*why)
            && (stage::moved() != built.counts.moved
                || persistent.is_some_and(|i| crate::tablefill::writes(i) != built.writes)
                || taken.as_ref().is_some_and(told_meanwhile))
    });
    let k = found.as_ref().map_or(0, |f| f.0);
    note(
        Of::Standing,
        found.map(|f| f.1),
        changed,
        format_args!("entry {k} of the table at {table:#x} (persistent: {persistent:?})"),
    );
}

/// Whether a change that came meanwhile can explain `why` of a standing list.
/// The list named the view with its work done: what that left in the host list
/// stays there until its reset, whatever is told of the view's memory.
fn can_change(why: Why) -> bool {
    !matches!(why, Why::NotHeld | Why::NotUsed)
}

/// The first entry of `built` that is not what it stands for: its slot of the
/// table, why, and its view if one was found.
fn differing_entry(
    built: &Built,
    live: &Live,
    list: &HostList,
    table: u64,
    in_heap: u32,
    reads: Reads<'_>,
) -> Option<(u32, Why, Option<Taken>)> {
    for (i, &e) in built.entries.iter().enumerate() {
        let k = e & crate::tablefill::INDEX;
        if e & OWED != 0 || Own::of(e) != Own::None || k >= in_heap || !reads.has(k) {
            continue;
        }
        let (raw, decoded) = crate::descriptor::read_words_and_decode(table + u64::from(k) * 32);
        if built.records.get(i).copied().flatten().is_some_and(|was| was != raw) {
            return Some((k, Why::Record, None));
        }
        // (The null slot is no staged one: its record named no view.)
        let word = unpack_table_slot(built.words[k as usize]);
        if stage::numbered(word).is_none() {
            continue;
        }
        let DecodedRecord::Staged(r) = decoded else {
            return Some((k, Why::Record, None));
        };
        match stage::find(&r, live) {
            Some(taken) if taken.index() == word => {
                if let Some(why) = not_of_the_list(&taken, list).or_else(|| shows_another(&taken)) {
                    return Some((k, why, Some(taken)));
                }
            }
            // A view of per-frame memory another thread made, or this one in
            // the set before.
            _ => match stage::framed_at(word, &r, live) {
                Some(framed) => {
                    if let Some(why) = not_of_the_list(&framed, list).or_else(|| shows_another(&framed)) {
                        return Some((k, why, Some(framed)));
                    }
                }
                None => return Some((k, Why::Slot, None)),
            },
        }
    }
    None
}

/// What a making of `taken`'s view would find another now.
fn shows_another(taken: &Taken) -> Option<Why> {
    let view = taken.view();
    if let Some(((copy, address, len), ..)) = taken.answer() {
        let now = crate::descriptor::host::buffer_copy(view);
        let same = now.is_some_and(|(now, at, bytes)| Arc::ptr_eq(&*now, copy) && (at, bytes) == (address, len));
        return (!same).then_some(Why::Copy);
    }
    let kept = taken.texture()?;
    let now = crate::descriptor::host::texture_use(view);
    let same = now.is_some_and(|now| now.placed == kept.placed && now.side.same(&kept.side));
    (!same).then_some(Why::HostSide)
}

/// What `list` lacks of what a view it reads needs of it.
fn not_of_the_list(taken: &Taken, list: &HostList) -> Option<Why> {
    if let Some(((copy, ..), ..)) = taken.answer() {
        return (copy.only_held() && !list.holds_copy_checked(copy)).then_some(Why::NotHeld);
    }
    let copy = taken.texture()?.side.copy.as_ref()?;
    not_a_read(list.last_use(copy)).then_some(Why::NotUsed)
}

/// Whether the list's last use of a texture is not the read a standing list
/// rests on: none, or a write no read was noted after.
fn not_a_read(last: Option<u32>) -> bool {
    last != Some(crate::host::TEXTURE_READ)
}

/// Whether a change that met `taken`'s memory was told just now. A change is
/// made first and told after: one found made is waited for, a moment.
fn told_meanwhile(taken: &Taken) -> bool {
    let Some(range) = taken.range() else { return false };
    for _ in 0..8 {
        if stage::met_lately(range) {
            return true;
        }
        if SAID.load(Relaxed) >= SAID_MOST {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_micros(100));
    }
    false
}

/// What a host list has of what reads leave in it: how many copies it holds,
/// and how often the last use of a texture it names changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Left {
    copies: usize,
    uses: u64,
}

pub(super) fn left(list: &HostList) -> Left {
    Left { copies: list.copies_held(), uses: list.uses_key().1 }
}

/// A read left out was done after all: the list had `before` of it, and the
/// answer kept was `kept`. `seq`: the count of changes the answer was given
/// under, for one a change ends.
#[cold]
pub(super) fn again(of: Of, list: &HostList, before: Left, kept: Steady, now: Option<Steady>, seq: Option<u64>) {
    let why = left_undone(before, left(list), kept, now);
    let changed = seq.is_some_and(|seq| seq != stage::seq());
    note(of, why, changed, format_args!("kept {kept:?}, now {now:?}"));
}

/// A stage's own list kept of the table at `table` was made after all: its
/// words were `kept`, and are `now`.
#[cold]
pub(super) fn own_list(table: u64, kept: &[u32], now: &[u32]) {
    let why = (kept != now).then_some(Why::Answer);
    note(Of::OwnList, why, false, format_args!("table {table:#x}, kept {kept:x?}, now {now:x?}"));
}

fn left_undone(before: Left, after: Left, kept: Steady, now: Option<Steady>) -> Option<Why> {
    if after.copies != before.copies {
        Some(Why::NotHeld)
    } else if after.uses != before.uses {
        Some(Why::NotUsed)
    } else {
        (now != Some(kept)).then_some(Why::Answer)
    }
}

fn note(of: Of, why: Option<Why>, changed: bool, what: std::fmt::Arguments<'_>) {
    LOOKED[of as usize].fetch_add(1, Relaxed);
    let Some(why) = why else { return };
    if changed {
        PASSED[of as usize].fetch_add(1, Relaxed);
        return;
    }
    DIFFERENT[of as usize][why as usize].fetch_add(1, Relaxed);
    if SAID.fetch_add(1, Relaxed) < SAID_MOST {
        tracing::warn!(
            "recorder fast check: a {} is not what the slow way gives: {} ({what}; the first {SAID_MOST} are said)",
            KIND_WORDS[of as usize],
            CAUSE_WORDS[why as usize],
        );
    }
}

/// What was looked at since the start, for the log. `stage_skips`: stages left
/// out that were bound after all, and those that then sent something.
pub(super) fn line(stage_skips: (u64, u64)) {
    let every = crate::perf_flags::recorder_fast_check();
    if every == 0 {
        return;
    }
    let mut looked = String::new();
    let mut causes = String::new();
    for (k, kind) in KIND_WORDS.iter().enumerate() {
        use std::fmt::Write;
        let different: u64 = DIFFERENT[k].iter().map(|n| n.load(Relaxed)).sum();
        let _ = write!(
            looked,
            "{kind} {}/{different} ({} passed over), ",
            LOOKED[k].load(Relaxed),
            PASSED[k].load(Relaxed),
        );
        for (cause, n) in CAUSE_WORDS.iter().zip(&DIFFERENT[k]) {
            let n = n.load(Relaxed);
            if n != 0 {
                let _ = write!(causes, "; {kind}, {cause}: {n}");
            }
        }
    }
    let (skips, sent) = stage_skips;
    tracing::info!(
        "recorder fast check (XIAOHU_RECORDER_FAST_CHECK, one in {every}), looked at/different since the start: \
         {looked}stage left out {skips}/{sent}{causes}"
    );
}

#[cfg(test)]
mod tests {
    use super::super::{LASTS_SHIFT, Lasts, ResourceType};
    use super::*;

    #[test]
    fn one_answer_in_so_many_is_looked_at() {
        let until = Cell::new(0);
        let due: Vec<bool> = (0..7).map(|_| one_in(&until, 3)).collect();
        assert_eq!(due, [true, false, false, true, false, false, true]);
        assert!((0..4).all(|_| one_in(&Cell::new(0), 1)));
    }

    #[test]
    fn a_read_done_again_must_leave_the_list_as_it_was() {
        let (list, _log) = crate::host::pix_test_support::mock_host_list();
        let texture = crate::resource::copyback_tests::mock_resting_texture(0x8C0, 0x4);
        let before = left(&list);
        let said = Steady::Texture;
        assert_eq!(left_undone(before, left(&list), said, Some(said)), None);
        assert_eq!(left_undone(before, left(&list), said, None), Some(Why::Answer));
        assert_eq!(left_undone(before, left(&list), said, Some(Steady::Placed)), Some(Why::Answer));
        // The list had not noted the use: the read left out was owed.
        assert!(list.uses(std::ptr::null(), &texture, 0x40));
        assert_eq!(left_undone(before, left(&list), said, Some(said)), Some(Why::NotUsed));
        let held = Left { copies: before.copies + 1, ..before };
        assert_eq!(left_undone(before, held, said, Some(said)), Some(Why::NotHeld));
    }

    #[test]
    fn a_missing_hold_or_read_is_never_passed_over() {
        for why in [Why::NotHeld, Why::NotUsed] {
            assert!(!can_change(why), "{why:?}");
        }
        for why in [Why::Record, Why::Slot, Why::Copy, Why::HostSide] {
            assert!(can_change(why), "{why:?}");
        }
        let (list, _log) = crate::host::pix_test_support::mock_host_list();
        let texture = crate::resource::copyback_tests::mock_resting_texture(0x8C0, 0x4);
        assert!(not_a_read(list.last_use(&texture)));
        list.uses(std::ptr::null(), &texture, 0x40);
        assert!(!not_a_read(list.last_use(&texture)));
        assert!(not_a_read(Some(0x4)), "a target written after the read");
    }

    #[test]
    fn a_slot_written_behind_a_standing_list_is_found() {
        #[repr(align(32))]
        struct Table([[u64; 4]; 2]);
        let (list, _log) = crate::host::pix_test_support::mock_host_list();
        let mut table = Box::new(Table([[0; 4]; 2]));
        let mut live = Live::default();
        live.begin();
        let entry = |k: u32| k | (Lasts::Counts as u32) << LASTS_SHIFT;
        let built = Built {
            words: vec![5, 5],
            entries: vec![entry(0), entry(1)],
            records: vec![Some([0; 4]); 2],
            ..Default::default()
        };
        let named = [Some(ResourceType::Srv); 2];
        let reads = |bits0| Reads { named: &named, bits: &[], bits0, picks: &[] };
        let look = |table: &Table, reads: Reads<'_>, in_heap| {
            let at = std::ptr::from_ref(table) as u64;
            differing_entry(&built, &live, &list, at, in_heap, reads).map(|(k, why, _)| (k, why))
        };
        assert_eq!(look(&table, reads(3), 2), None);
        table.0[1] = [7; 4];
        assert_eq!(look(&table, reads(3), 2), Some((1, Why::Record)));
        assert_eq!(look(&table, reads(3), 1), None, "an entry past the heap has no record");
        if crate::perf_flags::bind_owing_inline() {
            assert_eq!(look(&table, reads(1), 2), None, "the stage does not read it");
        }
    }
}
