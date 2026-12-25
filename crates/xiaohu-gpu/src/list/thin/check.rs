//! What a late translation could read or leave out, counted
//! (`XIAOHU_THIN_CHECK=1`, for test runs; nothing without it).
//!
//! Between a call and its translation the title goes on. The module's rules
//! say that nothing the call reads changes meanwhile, or that whoever changes
//! it waits. With this on, what can be told cheaply is looked at again when the
//! recording is translated, and what changed is counted as stale ([`Stale`])
//! and said: the title's persistent tables and the tables it filled, before
//! each draw and dispatch that may read them; the refreshes of the heap passes,
//! against a list of its own of what each pass asked; and that no closed list
//! is submitted untranslated. `stale=0` in the last line of a run, with
//! `draws`, `fills` and `submissions` well above it, is the proof for these and
//! that run.
//!
//! Not looked at ([`NOT_LOOKED_AT`], in the log's line too):
//! - View slots a shader picks by an index it computes: no call says which.
//! - Sampler tables: a bind does not say how many slots there are.
//! - The bytes of constants and of vertex, index, indirect and upload memory.
//!   The console's card reads them after the submission, so what the title
//!   writes before it is meant; a sum would call that stale.
//!
//! It changes nothing but time: marks stand before the draws, indirect draws
//! are not merged, the tables are read twice.

use super::*;

/// What the check does not cover, for its line in the log.
const NOT_LOOKED_AT: &str = "view slots picked by index in a shader, sampler tables, and the bytes of constants, vertex, index, \
     indirect and upload memory";

/// Set with the threads ([`start`]).
static ON: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
thread_local! {
    /// Tests: this thread checks.
    pub(super) static FORCE: Cell<bool> = const { Cell::new(false) };
}

#[inline]
pub(crate) fn on() -> bool {
    #[cfg(test)]
    if FORCE.get() {
        return true;
    }
    ON.load(Ordering::Relaxed)
}

/// Reads the switch, before the first list is written down.
pub(crate) fn start() -> bool {
    let asked = xiaohu_core::switch::asked_either("XIAOHU_THIN_CHECK", "VICTORY_THIN_CHECK").unwrap_or(false);
    ON.store(asked, Ordering::Relaxed);
    asked
}

/// What must never be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Stale {
    /// A persistent table was rewritten between a draw's call and its
    /// translation, which reads the new views.
    Table,
    /// A table the title filled for one bind held other views when a draw or
    /// dispatch behind that bind was translated: its memory was written again.
    Fill,
    /// Lists went to the card without the refresh of the heap pass they rely
    /// on, neither with them nor before them.
    Pass,
    /// A submission took the turn of a heap pass without asking the refresh of
    /// all of its copies ([`Ledger`]).
    Refresh,
    /// A closed list was submitted before its close was translated.
    Unfinished,
}

/// What was looked at, and what is no fault by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Seen {
    /// Draws and dispatches of recordings with a persistent table bound.
    Draws,
    /// Tables just filled that such a call may read, at each call.
    Fills,
    /// Submissions whose lists rely on a heap pass.
    Submissions,
    /// Pieces of recordings translated after the frame count had moved.
    LatePieces,
    /// Heap passes made while an earlier one's refresh had not gone up.
    PassesMet,
    /// Copies only the earlier of two such passes asked for.
    CopiesOfOne,
}

struct Counts {
    stale: [AtomicU64; 5],
    seen: [AtomicU64; 6],
    /// The most frames a piece was late.
    most_late: AtomicU64,
}

static COUNTS: Counts = Counts {
    stale: [const { AtomicU64::new(0) }; 5],
    seen: [const { AtomicU64::new(0) }; 6],
    most_late: AtomicU64::new(0),
};

pub(crate) fn seen(what: Seen, n: u64) {
    COUNTS.seen[what as usize].fetch_add(n, Ordering::Relaxed);
}

/// Counts one that must not be: the first eight are said, then each power of
/// two.
pub(crate) fn stale(what: Stale, detail: std::fmt::Arguments) {
    let times = COUNTS.stale[what as usize].fetch_add(1, Ordering::Relaxed) + 1;
    if times <= 8 || times.is_power_of_two() {
        tracing::warn!(?what, times, frame = crate::frame::current(), "deferred lists check: STALE: {detail}");
    }
}

#[cfg(test)]
pub(super) fn stale_so_far(what: Stale) -> u64 {
    COUNTS.stale[what as usize].load(Ordering::Relaxed)
}

/// Whether a call reads the tables bound.
pub(super) fn reads_tables(op: u16) -> bool {
    matches!(op, DRAW | DRAW_INDEXED | DISPATCH | DISPATCH_X | DISPATCH_MESH | DISPATCH_MESH_X | EXECUTE_INDIRECT)
}

/// The words of a `CHECK_TABLES` mark: each persistent table of `bits` and
/// how often it was written so far.
pub(super) fn tables(bits: u128, writes: impl Fn(u32) -> u64) -> Vec<u64> {
    let mut words = Vec::with_capacity(2 * bits.count_ones() as usize);
    let mut left = bits;
    while left != 0 {
        let table = left.trailing_zeros();
        left &= left - 1;
        words.extend_from_slice(&[u64::from(table), writes(table)]);
    }
    words
}

/// The first table of a `CHECK_TABLES` mark that was written since: its
/// number, how often before and how often now.
fn rewritten(words: &[u64], writes: impl Fn(u32) -> u64) -> Option<[u64; 3]> {
    words
        .chunks_exact(2)
        .map(|pair| [pair[0], pair[1], writes(pair[0] as u32)])
        .find(|[_, before, now]| before != now)
}

/// A `CHECK_TABLES` mark is translated: the draw behind it is next.
pub(super) fn tables_now(words: &[u64]) {
    seen(Seen::Draws, 1);
    if let Some([table, before, now]) = rewritten(words, crate::tablefill::writes) {
        stale(
            Stale::Table,
            format_args!("persistent table {table} was written {} times between a draw's call and its translation", now - before),
        );
    }
}

/// The words of a `CHECK_FILL` mark: where a table is bound, the table at
/// `table`, just filled as `layout` lays it out, its slots and what they hold.
/// No slots for one bound without a fill (`layout` none).
pub(super) fn fill(compute: bool, slot: u32, table: u64, layout: Option<u64>) -> [u64; 4] {
    // SAFETY: the layout the title's fill has just read, title data; its slot
    // count (`crate::tablefill`).
    let slots = layout.map_or(0, |layout| u64::from(unsafe { ((layout + 8) as *const u16).read_unaligned() }));
    [u64::from(compute) | u64::from(slot) << 1, table, slots, sum(table, slots)]
}

/// A hash of the records of `slots` view slots from `table` on (what they
/// name; the words behind that a layer's note of its own may change).
fn sum(table: u64, slots: u64) -> u64 {
    (0..slots)
        .flat_map(|slot| crate::descriptor::read_record::<3>(table + 32 * slot))
        .fold(0xcbf2_9ce4_8422_2325, |hash, word| (hash ^ u64::from(word)).wrapping_mul(0x100_0000_01b3))
}

/// A `CHECK_FILL` mark is translated: `bound`, the filled tables bound now,
/// follows it. A table bound again in its place with no fill is the same table
/// (`crate::draw`'s `set_table`), held against what it was filled with.
pub(super) fn bind(bound: &mut Vec<[u64; 4]>, words: &[u64]) {
    let Ok(new) = <[u64; 4]>::try_from(words) else { return };
    bound.retain(|old| old[0] != new[0] || (new[2] == 0 && old[1] == new[1]));
    if new[2] != 0 {
        bound.push(new);
    }
}

/// The call `op` that reads tables is translated next: those of `bound` that
/// are its kind's hold what they held at their bind. (One that does not is said
/// once, and from then on held against what it holds now.)
pub(super) fn fills_now(bound: &mut [[u64; 4]], op: u16) {
    let (compute, graphics) = match op {
        DISPATCH | DISPATCH_X => (true, false),
        EXECUTE_INDIRECT => (true, true),
        _ => (false, true),
    };
    for [place, table, slots, before] in bound {
        if !(if *place & 1 != 0 { compute } else { graphics }) {
            continue;
        }
        seen(Seen::Fills, 1);
        let now = sum(*table, *slots);
        if now != *before {
            *before = now;
            stale(
                Stale::Fill,
                format_args!("the table of {slots} slots at {table:#x} holds other views at a draw than when it was bound"),
            );
        }
    }
}

/// A piece of a recording begins to be translated, its first call made in the
/// frame `made` (plus one).
pub(super) fn piece(made: u64) {
    let late = crate::frame::global_plus_one().saturating_sub(made);
    if late != 0 {
        seen(Seen::LatePieces, 1);
        COUNTS.most_late.fetch_max(late, Ordering::Relaxed);
    }
}

/// A submission's lists rely on the heap pass stamped `need`; the newest whose
/// refresh went up, with this submission or before it, is `sent`.
pub(crate) fn submission(need: u64, sent: u64) {
    seen(Seen::Submissions, 1);
    if need > sent {
        stale(
            Stale::Pass,
            format_args!("lists that rely on heap pass {need} go to the card, and no refresh later than that of {sent} went up"),
        );
    }
}

/// A heap pass is made while an earlier one waits for its refresh, `alone` of
/// whose copies the new one does not ask for.
pub(crate) fn passes_met(alone: usize) {
    seen(Seen::PassesMet, 1);
    seen(Seen::CopiesOfOne, alone as u64);
}

/// `copies` that a heap pass asks for were not asked by the submission that took
/// its turn ([`Ledger::went_up`]).
pub(crate) fn refresh_missed(copies: usize) {
    if copies != 0 {
        stale(
            Stale::Refresh,
            format_args!("{copies} copies of heap passes whose turn this submission took are not refreshed with it"),
        );
    }
}

/// A copy and the range of it that a heap pass asks for.
type Span<T> = (Arc<T>, u64, u64);

/// How many of the copies in `before` are not asked for in `after`, or not
/// over all of their range at once.
pub(crate) fn left_out<T>(before: &[Span<T>], after: &[Span<T>]) -> usize {
    let mut ranges: std::collections::HashMap<*const T, Vec<(u64, u64)>> = std::collections::HashMap::new();
    for (copy, from, to) in after {
        ranges.entry(Arc::as_ptr(copy)).or_default().push((*from, *to));
    }
    before
        .iter()
        .filter(|(copy, from, to)| {
            !ranges.get(&Arc::as_ptr(copy)).is_some_and(|all| all.iter().any(|(a, b)| a <= from && to <= b))
        })
        .count()
}

/// What each heap pass asks for, noted when it is made and struck off when a
/// submission took its turn. It knows nothing of how the passes wait for that
/// (`crate::host`'s `HeapPassLate`), so it finds what gets lost there.
pub(crate) struct Ledger<T>(Vec<(u64, Vec<Span<T>>)>);

/// Passes kept at most. (None goes up where no list ever picks a view.)
const LEDGER_MOST: usize = 64;

impl<T> Ledger<T> {
    pub(crate) const fn new() -> Self {
        Self(Vec::new())
    }

    /// The pass stamped `stamp` asks for `copies`.
    pub(crate) fn made(&mut self, stamp: u64, copies: Vec<Span<T>>) {
        if self.0.last().is_some_and(|last| last.0 >= stamp) {
            return;
        }
        if self.0.len() == LEDGER_MOST {
            self.0.remove(0);
        }
        self.0.push((stamp, copies));
    }

    /// A submission asked for `asked`, and the passes up to `sent` have had
    /// their turn: how many of their copies are not among it.
    pub(crate) fn went_up(&mut self, sent: u64, asked: &[Span<T>]) -> usize {
        let mut missed = 0;
        self.0.retain(|(stamp, copies)| {
            if *stamp > sent {
                return true;
            }
            missed += left_out(copies, asked);
            false
        });
        missed
    }
}

/// The submission's lists are translated.
pub(super) fn submitted(lists: &[This]) {
    for &list in lists {
        let Some(front) = front_of(list) else { continue };
        let Some(rec) = front.rec.as_ref() else { continue };
        if !front.open && !rec.done.load(Ordering::Acquire) {
            stale(Stale::Unfinished, format_args!("a closed list of {} words was submitted untranslated", front.written));
        }
    }
}

/// The counts since the start, with the line of the waits.
pub(super) fn report() {
    if !on() {
        return;
    }
    let [table, fill, pass, refresh, unfinished] = COUNTS.stale.each_ref().map(|n| n.load(Ordering::Relaxed));
    let [draws, fills, submissions, late_pieces, passes_met, copies_of_one] =
        COUNTS.seen.each_ref().map(|n| n.load(Ordering::Relaxed));
    tracing::info!(
        stale = table + fill + pass + refresh + unfinished,
        table,
        fill,
        pass,
        refresh,
        unfinished,
        draws,
        fills,
        submissions,
        late_pieces,
        most_frames_late = COUNTS.most_late.load(Ordering::Relaxed),
        passes_met,
        copies_of_one,
        "deferred lists check (XIAOHU_THIN_CHECK): since the start; not looked at: {NOT_LOOKED_AT}"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_written_between_a_call_and_its_translation_is_found() {
        let at_the_call = |table: u32| u64::from(table) * 10;
        let words = tables((1 << 3) | (1 << 70) | (1 << 127), at_the_call);
        assert_eq!(words, [3, 30, 70, 700, 127, 1270]);
        assert_eq!(rewritten(&words, at_the_call), None);
        let later = |table: u32| at_the_call(table) + u64::from(table == 70);
        assert_eq!(rewritten(&words, later), Some([70, 700, 701]));
        assert_eq!(rewritten(&[], later), None);
    }

    #[test]
    fn a_table_filled_again_has_another_sum() {
        let mut slots = [[0u32; 8]; 4];
        for (i, slot) in slots.iter_mut().enumerate() {
            slot[..3].copy_from_slice(&[7, i as u32, 9]);
        }
        let mut layout = [0u64; 4];
        layout[1] = 4; // the slot count, at byte 8
        let table = slots.as_mut_ptr();
        let before = fill(true, 5, table as u64, Some(layout.as_ptr() as u64));
        assert_eq!(before[..3], [11, table as u64, 4]);
        // The words behind what a record names are not looked at.
        // SAFETY: inside `slots`.
        unsafe { (*table.add(1))[5] = 1 };
        assert_eq!(sum(table as u64, 4), before[3]);
        // SAFETY: as above.
        unsafe { (*table.add(3))[1] = 1 };
        assert_ne!(sum(table as u64, 4), before[3]);
    }

    #[test]
    fn the_filled_tables_bound_follow_the_binds() {
        let slots = [[3u32; 8]; 2];
        let layout = [0u64, 2, 0, 0];
        let at = |compute, slot, filled: bool| fill(compute, slot, slots.as_ptr() as u64, filled.then_some(layout.as_ptr() as u64));
        let mut bound = Vec::new();
        for (compute, slot, filled) in [(false, 1, true), (true, 1, true), (false, 1, true), (false, 2, false)] {
            bind(&mut bound, &at(compute, slot, filled));
        }
        assert_eq!(bound.iter().map(|b| b[0]).collect::<Vec<_>>(), [3, 2], "one in each place, none for a table not filled");
        // The same table again with no fill: still the filled one.
        let was = bound.clone();
        bind(&mut bound, &at(true, 1, false));
        assert_eq!(bound, was);
        // Another in its place, a persistent one: gone.
        bind(&mut bound, &fill(true, 1, 0x4000, None));
        assert_eq!(bound.iter().map(|b| b[0]).collect::<Vec<_>>(), [2]);
        // Only the calls that read graphics tables look at it.
        bound[0][3] ^= 1;
        let wrong = bound[0][3];
        for op in [DISPATCH, DISPATCH_X] {
            fills_now(&mut bound, op);
            assert_eq!(bound[0][3], wrong);
        }
        fills_now(&mut bound, DRAW);
        assert_eq!(bound[0][3], wrong ^ 1, "looked at, and held against what is there now");
    }

    #[test]
    fn the_ledger_finds_a_pass_whose_copies_nobody_asked() {
        let copies: Vec<Arc<u32>> = (0..3).map(Arc::new).collect();
        let of = |i: usize| (copies[i].clone(), 0u64, 8u64);
        let mut ledger = Ledger::new();
        for (stamp, asks) in [(6, vec![of(0), of(1)]), (7, vec![of(0), of(1)]), (8, vec![of(0), of(2)])] {
            ledger.made(stamp, asks);
        }
        // Frame 5's submission asks only the newest one's: copy 1 is missing.
        assert_eq!(ledger.went_up(6, &[of(0), of(2)]), 1);
        assert_eq!(ledger.went_up(6, &[]), 0, "its turn is over");
        assert_eq!(ledger.went_up(8, &[of(0), of(1), of(0), of(2)]), 0);
        // Not again for a stamp that was, and never more than so many.
        ledger.made(9, vec![of(0)]);
        ledger.made(9, vec![of(1)]);
        assert_eq!(ledger.went_up(9, &[of(0)]), 0);
        for stamp in 10..200 {
            ledger.made(stamp, vec![of(0)]);
        }
        assert_eq!(ledger.went_up(200, &[]), LEDGER_MOST);
    }

    #[test]
    fn copies_only_one_of_two_passes_asks_for_are_counted() {
        let copies: Vec<Arc<u32>> = (0..4).map(Arc::new).collect();
        let of = |i: usize, from: u64, to: u64| (copies[i].clone(), from, to);
        let before = [of(0, 0, 8), of(1, 4, 8), of(2, 0, 4)];
        assert_eq!(left_out(&before, &before), 0);
        // More of one, all of another, nothing of the third.
        assert_eq!(left_out(&before, &[of(1, 0, 16), of(0, 0, 8), of(3, 0, 4)]), 1);
        // A part of the first.
        assert_eq!(left_out(&before, &[of(0, 0, 6), of(1, 4, 8), of(2, 0, 4)]), 1);
        assert_eq!(left_out(&before, &[]), 3);
    }
}
