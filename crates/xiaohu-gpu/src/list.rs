//! Command allocators and command lists.
//!
//! The title's inlined code writes packets into a list only while its put
//! pointer is below a limit, and calls the list's method otherwise. Our
//! lists keep the pointer and every limit at zero, so every command reaches
//! the table as a call.
//!
//! Each list records onto a host command list as its methods are called
//! (decision 0007); draw state lives in `crate::draw`. Methods not
//! written yet log once with their caller, so a run lists what to do next.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::mem::offset_of;

use crate::object::{
    self, ALLOCATOR, E_INVALIDARG, HRESULT, Iid, LIST, Object, S_OK, Table, This, guid,
};
use crate::queue::Written;
use crate::resource::PAGEABLE_IIDS;

const ALLOCATOR_IIDS: [Iid; 4] = [
    guid(
        0x6102dee4,
        0xaf59,
        0x4b09,
        [0xb9, 0x99, 0xb4, 0x4d, 0x73, 0xf0, 0x9b, 0x24],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

/// The list interfaces up to `ID3D12GraphicsCommandList6` (the table has
/// all their slots): those whose ids are the same as on PC, the console's
/// own List5 and List6 (the title asks for List6), then the
/// device child's.
const LIST_IIDS: [Iid; 10] = [
    guid(
        0x7116d91c,
        0xe7e4,
        0x47ce,
        [0xb8, 0xc6, 0xec, 0x81, 0x68, 0xf4, 0x37, 0xe5],
    ),
    guid(
        0x5b160d0f,
        0xac1b,
        0x4185,
        [0x8b, 0xa8, 0xb3, 0xae, 0x42, 0xa5, 0xa4, 0x55],
    ),
    guid(
        0x553103fb,
        0x1fe7,
        0x4557,
        [0xbb, 0x38, 0x94, 0x6d, 0x7d, 0x0e, 0x7c, 0xa7],
    ),
    guid(
        0x38c3e585,
        0xff17,
        0x412c,
        [0x91, 0x50, 0x4f, 0xc6, 0xf9, 0xd7, 0x2a, 0x28],
    ),
    guid(
        0x6fda83a7,
        0xb84c,
        0x4e38,
        [0x9a, 0xc8, 0xc7, 0xbd, 0x22, 0x01, 0x6b, 0x3d],
    ),
    guid(
        0x8754318e,
        0xd3a9,
        0x4541,
        [0x98, 0xcf, 0x64, 0x5b, 0x50, 0xdc, 0x48, 0x74],
    ),
    guid(
        0x55050859,
        0x4024,
        0x474c,
        [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74],
    ),
    guid(
        0xc3827890,
        0x4024,
        0x474c,
        [0x98, 0xcf, 0x64, 0x5b, 0x51, 0xdc, 0x48, 0x74],
    ),
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
struct Allocator {
    object: Object,
    kind: u32,
}

/// The layout the title's inlined code reads.
#[repr(C)]
struct List {
    object: Object,
    kind: u32,
    /// The put pointer, then the plain, draw, API and unbiased API limits:
    /// all zero, so every inline check fails.
    put: [u64; 5],
    reserved: [u32; 64],
    /// State the inline code keeps for building packets; unused by us.
    graphics_root_headers: [u32; 128],
    compute_root_headers: [u32; 128],
    pipeline_shadow: [u32; 8],
    /// Newer titles' lists are larger: the title's state flush
    /// (title+0x32786) copies a pipeline's 32 bytes to +0x544..+0x564 and
    /// tests +0x548, so its layout runs past 0x560. Its size is unknown;
    /// this keeps our fields clear of whatever the title writes there.
    newer: [u32; 256],
    /// Ours, after the console layout: memory handed out by
    /// [`allocate_upload`], kept until the list is reset; the host list the
    /// calls record into (decision 0007), and the draw state the title set.
    uploads: std::sync::Mutex<Vec<Vec<u8>>>,
    host: Option<Box<crate::host::HostList>>,
    state: std::sync::Mutex<Box<crate::draw::State>>,
    /// The parts of the recording before `host`, in order, each closed: the
    /// list is cut at its waits for memory values ([`cut`]).
    earlier: Vec<Part>,
    /// The waits recorded before the first work of `host`: the queue stands
    /// at them before it runs `host`.
    gate: Vec<ValueWait>,
    /// A submission took the host side since the title last reset the
    /// list; then whether what it took did work besides the title's
    /// pipeline syncs (`crate::host::HostList::untouched`).
    taken: std::sync::atomic::AtomicBool,
    worked: std::sync::atomic::AtomicBool,
    /// The title's waits for earlier work (pipeline sync 0x420) recorded
    /// since its last reset ([`sync_wait`]).
    syncs: std::sync::atomic::AtomicU32,
    /// The frame of the title's last reset ([`recording_ends`]); 0 before it.
    reset_at: std::sync::atomic::AtomicU64,
    /// Whose the list is ([`Turn`]).
    turn: Turn,
    /// Open PIX `BeginEvent` names and overflow count currently active on this
    /// title list, kept when `pix::forward_enabled()` so host list splits
    /// (`cut` / `end_at_write`) preserve the event stack on the replacement host
    /// list and excess `EndEvent`s consume overflowed `BeginEvent`s first.
    open_events: std::sync::Mutex<OpenEvents>,
    /// Work units recorded into the current host list since its open or last
    /// length cut (`XIAOHU_LIST_CUT`).
    cut_units: u32,
    /// Where the list stands in the row of `crate::long_first`.
    row: crate::long_first::Row,
    /// Where the recording stands in the plan of the lanes (`crate::lanes`), and
    /// while a piece is recorded the closed list of the direct type that goes on
    /// behind it.
    lane: crate::lanes::Track,
    lane_back: Option<Box<crate::host::HostList>>,
    /// The last work recorded is the layer's beside the title's ([`beside`]): the
    /// title recorded nothing but barriers since.
    beside_last: bool,
    /// With `XIAOHU_THIN_LISTS=1`, the stream the title's calls are written
    /// into ([`thin`]); null otherwise.
    thin: std::sync::atomic::AtomicPtr<thin::Front>,
}

#[derive(Default)]
struct OpenEvents {
    names: Vec<String>,
    overflow: u32,
}

impl OpenEvents {
    fn clear(&mut self) {
        self.names.clear();
        self.overflow = 0;
    }
}

/// With `XIAOHU_COMMAND_MEMORY=keep` (the default on an Intel card under Windows,
/// [`keep_command_memory`]): host lists whose recording was never submitted and did not
/// close (or had an open prelude/behind list). D3D12 cannot open such a list again, and
/// releasing it would release command memory while other lists run, so it stays for the
/// run. Every other list the title gives up is closed if open and returned to the idle
/// ones ([`give_up`]). Empty on every other host.
static KEPT_DROPPED: std::sync::Mutex<Vec<Idle>> = std::sync::Mutex::new(Vec::new());

/// Empties the host list of a recording the title gave up (it dropped the list, or reset it
/// without submitting the parts it had been cut into): if it is still open, closes the
/// cancelled recording first so the list and its allocator can be reused, then drops the
/// textures and buffers it held. `Err` with the list as it was if closing fails or a side
/// list (prelude/behind) is still open.
///
/// Nothing on the card uses it: a submission that runs later takes the host list with it
/// ([`Detached`]), and any other is waited for before the title goes on.
fn emptied(mut host: Box<crate::host::HostList>) -> Result<Box<crate::host::HostList>, Box<crate::host::HostList>> {
    if let Err(e) = host.close_cancelled() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                error = %e,
                "command lists: a dropped recording did not close; its list is not used again (said once)"
            );
        });
        return Err(host);
    }
    host.draw_counts.flush();
    crate::cardzones::discard(&host);
    host.clear_compute_fallback();
    host.release();
    Ok(host)
}

/// Where command memory is kept ([`keep_command_memory`]): the host list of a recording the
/// title gave up is used again instead of released. Kept for the run with all it named, as
/// before 24 Dec 2026, each took its command memory, its descriptors and every texture it
/// held (up to a whole pool of render targets) out of use for good.
fn give_up(host: Box<crate::host::HostList>) {
    match emptied(host) {
        Ok(host) => return_idle_host(host),
        Err(open) => KEPT_DROPPED.lock().unwrap_or_else(|e| e.into_inner()).push(Idle(open, 0)),
    }
}

/// The parts of a cut recording that was never submitted go with the title's reset. On an
/// Intel card their host lists must not be released while other lists run
/// ([`keep_command_memory`]), so they are used again.
fn parts_given_up(parts: &mut Vec<Part>) {
    if parts.is_empty() {
        return;
    }
    if !keep_command_memory() {
        parts.clear();
        return;
    }
    for part in parts.drain(..) {
        give_up(part.host);
    }
}

impl Drop for List {
    fn drop(&mut self) {
        // First: [`let_go_of_replaced_pools`] may be at this very list.
        if crate::perf_flags::alias_lists_let_go() {
            MADE.lock().unwrap_or_else(|e| e.into_inner()).remove(&(std::ptr::from_ref(self) as usize));
        }
        // Then, while everything of the list is there: this waits for a thread
        // that translates it still.
        let front = std::mem::replace(self.thin.get_mut(), std::ptr::null_mut());
        if !front.is_null() {
            // SAFETY: made by `new_list` with `Box::into_raw`.
            drop(unsafe { Box::from_raw(front) });
        }
        crate::dlssfg::discard_recording(std::ptr::from_ref(self).cast());
        if keep_command_memory() {
            for host in self.host.take().into_iter().chain(self.lane_back.take()) {
                give_up(host);
            }
            parts_given_up(&mut self.earlier);
        }
    }
}

/// One part of a title list cut at its waits: the waits the queue stands
/// at, then the host list that runs once they are met.
struct Part {
    waits: Vec<ValueWait>,
    host: Box<crate::host::HostList>,
}
const _: () = assert!(offset_of!(List, put) == 0x18);
const _: () = assert!(offset_of!(List, pipeline_shadow) + 32 == 0x560);

mod thin;
#[cfg(feature = "diagnostics")]
pub(crate) use thin::report_routes;

pub(crate) use thin::check as thin_check;

static TRANSLATION_THREAD_START: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Register the placement hook for dedicated deferred command-list workers.
pub fn on_translation_thread(start: fn()) {
    let _ = TRANSLATION_THREAD_START.set(start);
}

/// Threads of ours translate the lists of chosen render phases, so that the
/// word `thin_light` can hold them off and let them go on (`crate::live_words`).
pub(crate) fn phases_deferred() -> bool {
    thin::by_phase() && thin::translates_later()
}

/// Whether `XIAOHU_THIN_LISTS` names render phases, so that a hook around the
/// title's phases must say which one a thread records ([`phase_begins`]).
pub fn deferred_by_phase() -> bool {
    thin::by_phase()
}

/// The title begins to record phase `id` on this thread. What it returns goes
/// to [`phase_ends`] when the phase is recorded.
pub fn phase_begins(id: u32) -> bool {
    thin::phase_begins(id)
}

/// See [`phase_begins`].
pub fn phase_ends(before: bool) {
    thin::phase_ends(before);
}

/// Whether threads of ours translate title lists later than their calls.
pub(crate) fn translated_later() -> bool {
    thin::translates_later()
}

/// With `XIAOHU_THIN_LISTS=1`: before the layer touches title list `this`,
/// what the title recorded into it so far is translated ([`thin`]).
/// Nothing on the thread translating it, nothing with the switch off.
#[inline(always)]
fn settle(this: This) {
    if thin::ACTIVE.load(std::sync::atomic::Ordering::Relaxed) {
        thin::settle_list(this);
    }
}

/// The queue submits `lists` (`crate::queue`): with `XIAOHU_THIN_LISTS=1`
/// each is translated to its end first; nothing otherwise.
#[inline]
pub(crate) fn thin_submitted(lists: &[This]) {
    if thin::ACTIVE.load(std::sync::atomic::Ordering::Relaxed) {
        thin::submitted(lists);
    }
}

/// View descriptors `[dst, dst + len)` are about to be written by the
/// device (no lock of ours held): with `XIAOHU_THIN_LISTS=1`, recordings that
/// bound a persistent table there are translated first ([`thin`]); nothing
/// otherwise.
#[inline]
pub(crate) fn thin_before_view_write(dst: u64, len: u64) {
    if thin::ACTIVE.load(std::sync::atomic::Ordering::Relaxed) {
        thin::before_view_write(dst, len);
    }
}

/// Runs `f` with the host list and draw state of a title list, if there
/// is a host GPU, draining any pending RT ordering first.
#[inline(always)]
pub(crate) fn with_state(this: This, f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State)) {
    with_work(this, f);
}

/// Runs `f` with the host list and draw state of a title list for an
/// upscaler's dispatch: [`list_cut`] counts it as [`UPSCALER_UNITS`].
/// (Title state calls go through `set_state` / `with_state`, which count nothing.)
pub(crate) fn with_state_for_upscaler(this: This, f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State)) {
    lane_leave(this, "an upscaler");
    if list_cut() > 0 {
        settle(this);
        maybe_cut(this, UPSCALER_UNITS);
    }
    with_work(this, f);
}

// State setters do not consume pending writes. Draws, dispatches and
// external upscalers drain them before binding and recording.
#[inline(always)]
fn set_state(this: This, f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State)) {
    with_state_call::<false, false, false>(this, f);
}

#[inline(always)]
fn with_work(this: This, f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State)) {
    with_state_call::<false, true, true>(this, f);
}

#[inline(always)]
fn with_work_indirect(this: This, f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State)) {
    with_state_call::<false, true, false>(this, f);
}

#[inline(always)]
fn with_work_draw(this: This, f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State)) {
    with_state_call::<true, true, true>(this, f);
}

#[inline(always)]
fn with_state_call<const DRAW: bool, const FLUSH: bool, const FLUSH_INDIRECT: bool>(
    this: This,
    f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State),
) {
    if this.is_null() {
        return;
    }
    settle(this);
    #[cfg(feature = "diagnostics")]
    let started = crate::copystat::deep_checks().then(std::time::Instant::now);
    if crate::perf_flags::list_state_unlocked() {
        // SAFETY: the title passes one of our lists; D3D12 command-list recording is
        // strictly single-threaded per list and never overlaps with submission/reset
        // (the same invariant already relied on by `maybe_cut_with`, `cut_with`,
        // `end_at_write_with`, `reset`, `detach`, and `detach_parts`). `host` and
        // `state` are disjoint fields of `List`.
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        if FLUSH {
            list.row.end();
        }
        let Some(host) = list.host.as_deref() else { return };
        // As `host_list_for` does on the locked path: a command recorded here
        // ends the adjacency to the last full barrier, so a later BarrierX must
        // not be skipped as covered by it (18 Dec 2026: this path left the flag
        // set, so buffer read barriers after draws could be dropped).
        host.after_full_barrier.store(false, std::sync::atomic::Ordering::Relaxed);
        if !DRAW {
            crate::drawpairs::interrupt(host);
        }
        if FLUSH_INDIRECT {
            crate::indirect_coalesce::flush(host);
        }
        if FLUSH {
            crate::barriers::flush(host);
        }
        let state = list.state.get_mut().unwrap_or_else(|e| e.into_inner());
        state.mark_dirty();
        f(host, &mut **state);
    } else {
        let Some(list) = host_list_for_inner::<DRAW, FLUSH_INDIRECT>(this) else { return };
        if FLUSH {
            crate::barriers::flush(list);
        }
        // SAFETY: the title passes one of our lists.
        let state = unsafe { &(*this.cast::<List>()).state };
        let mut guard = crate::lockzone::lock_zone_fine!(state, "wait: list state", "hold: list state");
        guard.mark_dirty();
        f(list, &mut **guard);
        drop(guard);
    }
    #[cfg(feature = "diagnostics")]
    if let Some(started) = started {
        crate::copystat::recorded(started);
    }
}
/// The submission of `lists` has run: each gives its descriptor tables'
/// slots back ([`crate::draw::State::tables_done`]). A list cut at waits
/// keeps them: its state goes with its last part.
pub(crate) fn tables_done(lists: &[This]) {
    for &this in lists {
        if this.is_null() {
            continue;
        }
        settle(this);
        // SAFETY: the title passes our lists.
        if crate::perf_flags::list_state_unlocked() {
            let list = unsafe { &mut *this.cast_mut().cast::<List>() };
            if !waits_in(list) {
                list.state.get_mut().unwrap_or_else(|e| e.into_inner()).tables_done();
            }
        } else {
            let list = unsafe { &*this.cast::<List>() };
            if !waits_in(list) {
                crate::lockzone::lock_zone!(&list.state, "wait: list state", "hold: list state").tables_done();
            }
        }
    }
}

/// The host lists a title list was recorded into, as the addresses the
/// host knows them by: its earlier parts, then the one it records in.
#[cfg(feature = "diagnostics")]
pub(crate) fn host_parts(this: This) -> Vec<usize> {
    use windows::core::Interface;
    if this.is_null() {
        return Vec::new();
    }
    settle(this);
    // SAFETY: the title passes one of our lists, closed: nothing records
    // into it.
    let list = unsafe { &*this.cast::<List>() };
    (list.earlier.iter().map(|p| &*p.host).chain(list.host.as_deref()))
        .map(|h| h.list.as_raw() as usize)
        .collect()
}

/// The host list behind a title list, if there is a host GPU.
pub(crate) fn host_list<'a>(this: This) -> Option<&'a crate::host::HostList> {
    host_list_for::<false>(this)
}

#[inline]
fn host_list_for<'a, const DRAW: bool>(this: This) -> Option<&'a crate::host::HostList> {
    host_list_for_inner::<DRAW, true>(this)
}

#[inline]
fn host_list_for_inner<'a, const DRAW: bool, const FLUSH_INDIRECT: bool>(
    this: This,
) -> Option<&'a crate::host::HostList> {
    let host = host_for_barriers_inner::<DRAW>(this)?;
    // Even a hook can record commands. Forget adjacency before handing
    // out the list, without inferring which stages the caller will run.
    host.after_full_barrier.store(false, std::sync::atomic::Ordering::Relaxed);
    if FLUSH_INDIRECT {
        crate::indirect_coalesce::flush(host);
    }
    crate::barriers::flush_work(host);
    Some(host)
}

/// Only copy continuations may leave the preceding copy run open.
#[inline]
fn host_for_state<'a>(this: This) -> Option<&'a crate::host::HostList> {
    let host = host_for_barriers_inner::<false>(this)?;
    host.after_full_barrier.store(false, std::sync::atomic::Ordering::Relaxed);
    crate::indirect_coalesce::flush(host);
    Some(host)
}

/// Only BarrierX can consume the previous command's full synchronization.
fn host_for_barriers<'a>(this: This) -> Option<&'a crate::host::HostList> {
    let host = host_for_barriers_inner::<false>(this)?;
    crate::indirect_coalesce::flush(host);
    Some(host)
}

#[inline]
fn host_for_barriers_inner<'a, const DRAW: bool>(this: This) -> Option<&'a crate::host::HostList> {
    if this.is_null() {
        return None;
    }
    settle(this);
    // SAFETY: the title passes one of our lists.
    let host = unsafe {
        (*this.cast::<List>()).row.end();
        (*this.cast::<List>()).host.as_deref()?
    };
    if !DRAW {
        crate::drawpairs::interrupt(host);
    }
    Some(host)
}

/// All the host lists a closed title list was recorded into, in order: its
/// earlier parts (cut at its value writes and waits), then its current
/// one. For a submission that runs them at once, which takes only lists
/// without waits.
pub(crate) fn host_lists_of<'a>(this: This) -> Vec<&'a crate::host::HostList> {
    if this.is_null() {
        return Vec::new();
    }
    settle(this);
    // SAFETY: the title passes one of our lists, closed: nothing records
    // into it.
    let list = unsafe { &*this.cast::<List>() };
    list.earlier.iter().map(|p| &*p.host).chain(list.host.as_deref()).collect()
}

fn is_recording_table(table: *const ()) -> bool {
    [&LIST_FUNCTIONS, &NEWER_LIST_FUNCTIONS, &CAMERA_LIST, &NEWER_CAMERA_LIST,
        &EDITOR_LIST, &NEWER_EDITOR_LIST]
        .iter()
        .any(|candidate| candidate.0.as_ptr().cast() == table)
        || thin::is_thin_table(table)
}

/// Record RT work on a title list. The one recording thread owns the open
/// command stream. The callback reports whether it replaced the compute
/// bindings, so the state lock is only needed after the host calls.
/// `units`: what [`list_cut`] counts the work as ([`build_units`]). A large batch is recorded in
/// several calls of this, each of which may go on on a fresh host list.
pub(crate) fn with_recording(this: This, units: u32, f: impl FnOnce(&crate::host::HostList) -> bool) -> Option<()> {
    record_work(this, units, false, f)
}

/// [`with_recording`] of compute work alone, on the compute queue beside what the
/// title does next where lanes are taken (`crate::lanes`, [`crate::lanes::LAYER`]):
/// `f` may be given a host list of the compute type
/// ([`crate::host::HostList::is_compute`]). The graphics queue waits for it ahead of
/// the first list that names a texture or a range of a host copy the work names in
/// `f`, or reads a ray-tracing structure if it writes one, and at the submission's
/// end. What else it shares with later lists of the submission (buffers in memory
/// the card owns) nothing here sees: the caller must know there is nothing.
#[allow(dead_code)] // (Its first caller, the structure builds, comes from another branch.)
pub(crate) fn beside(this: This, units: u32, f: impl FnOnce(&crate::host::HostList) -> bool) -> Option<()> {
    record_work(this, units, crate::lanes::layer(), f)
}

fn record_work(
    this: This,
    units: u32,
    beside: bool,
    f: impl FnOnce(&crate::host::HostList) -> bool,
) -> Option<()> {
    if this.is_null() {
        return None;
    }
    // SAFETY: the title passes a command list, ours or not: an object whose first field is
    // its function table.
    let table = unsafe { this.cast::<*const ()>().read() };
    if !is_recording_table(table) {
        return None;
    }
    if thin::ACTIVE.load(std::sync::atomic::Ordering::Relaxed) {
        thin::settle_for_rt(this);
    }
    if crate::lanes::on() {
        lane_leave_now(this, Some("ray tracing work"));
    }
    let entered = beside && {
        // SAFETY: one of our lists, by its table; recording is single-threaded per list.
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        list.kind != 2 && lane_in(list, crate::lanes::LAYER)
    };
    // (A list just begun for this work alone needs no cut.)
    if !entered {
        maybe_cut(this, units);
    }
    let recorded = record_work_here(this, f);
    if beside && !entered {
        // It is on the title's list, behind whatever that holds: the parts so far end with
        // work of an earlier call, which this one has nothing to do with.
        titles_work(this);
    }
    if entered {
        lane_leave_now(this, None);
        // SAFETY: as above.
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        let layers = |p: &Part| p.host.lane.lane() == Some(crate::lanes::LAYER);
        if std::mem::replace(&mut list.beside_last, list.earlier.last().is_some_and(layers)) {
            gather(&mut list.earlier, layers, |passed, p| {
                p.waits.is_empty() && p.host.may_pass_builds(passed.iter().map(|b| &*b.host))
            });
        }
    }
    recorded
}

/// The parts of a title list end with work of the layer's beside the title's, a
/// part of the title's list, and more such work. The part between goes ahead of
/// the first, so that both start behind one cut of the graphics queue's work and
/// not two. `may`: it needs nothing of the parts it passes, nor they of it.
fn gather<T>(parts: &mut [T], layers: impl Fn(&T) -> bool, may: impl Fn(&[T], &T) -> bool) {
    let Some(between) = parts.len().checked_sub(2) else { return };
    if !layers(&parts[between + 1]) || layers(&parts[between]) {
        return;
    }
    let first = parts[..between].iter().rposition(|p| !layers(p)).map_or(0, |at| at + 1);
    if may(&parts[first..between], &parts[between]) {
        parts[first..=between].rotate_right(1);
    }
}

#[test]
fn the_layers_work_of_two_calls_starts_behind_one_cut() {
    let gathered = |parts: &str| {
        let mut parts: Vec<char> = parts.chars().collect();
        // ('x' goes ahead of nothing, 'y' not of 'C'.)
        gather(&mut parts, |p| p.is_ascii_uppercase(), |passed, p| *p != 'x' && !(*p == 'y' && passed.contains(&'C')));
        parts.into_iter().collect::<String>()
    };
    assert_eq!(gathered("aBcD"), "acBD");
    assert_eq!(gathered("acBDeF"), "aceBDF");
    assert_eq!(gathered("BcD"), "cBD");
    assert_eq!([gathered("aByD"), gathered("aBCyD")], ["ayBD", "aBCyD"]);
    // Nothing before it, a part that needs the first, no part between, no work behind.
    for same in ["", "B", "aB", "acD", "aBxD", "aBD", "aBc"] {
        assert_eq!(gathered(same), same);
    }
}

fn record_work_here(this: This, f: impl FnOnce(&crate::host::HostList) -> bool) -> Option<()> {
    if crate::perf_flags::list_state_unlocked() {
        // SAFETY: one of our lists, by its table; recording is single-threaded per list.
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        list.row.end();
        let host = list.host.as_deref()?;
        host.after_full_barrier.store(false, std::sync::atomic::Ordering::Relaxed);
        crate::drawpairs::interrupt(host);
        host.leave_mesh();
        let lost = f(host);
        let state = list.state.get_mut().unwrap_or_else(|e| e.into_inner());
        state.mark_dirty();
        if lost {
            state.host_compute_lost();
        }
        Some(())
    } else {
        // SAFETY: one of our lists, by its table.
        let list = unsafe { &*this.cast::<List>() };
        let host = list.host.as_deref()?;
        host.after_full_barrier.store(false, std::sync::atomic::Ordering::Relaxed);
        crate::drawpairs::interrupt(host);
        host.leave_mesh();
        let lost = f(host);
        let mut state = list.state.lock().unwrap_or_else(|e| e.into_inner());
        state.mark_dirty();
        if lost {
            state.host_compute_lost();
        }
        Some(())
    }
}

/// Whether recording list `this` already queued a deferred GPU write, deferred
/// title copy, or opaque title-writing step overlapping `[address, address + len)`.
/// Conservatively returns `true` when `this` is not one of our recording lists.
pub(crate) fn has_deferred_write_to(this: This, address: u64, len: u64) -> bool {
    if this.is_null() {
        return true;
    }
    // SAFETY: the title passes a command list, ours or not: an object whose first field is
    // its function table.
    let table = unsafe { this.cast::<*const ()>().read() };
    if !is_recording_table(table) {
        return true;
    }
    if thin::ACTIVE.load(std::sync::atomic::Ordering::Relaxed) {
        thin::settle_for_rt(this);
    }
    // SAFETY: one of our lists, by its table; recording is single-threaded per list.
    let list = unsafe { &*this.cast::<List>() };
    list.host.is_none() || parts_write_to(list, address, len)
}

/// Whether any host list title list `list` was recorded into so far queued such a write
/// ([`has_deferred_write_to`]): the parts before a cut ([`cut`], [`end_at_write`], [`maybe_cut`])
/// have not run either while the part after it records, and their writes come first.
fn parts_write_to(list: &List, address: u64, len: u64) -> bool {
    (list.earlier.iter().map(|part| &*part.host).chain(list.host.as_deref()))
        .any(|host| host.has_deferred_write_to(address, len))
}

/// Records an internal host compute pass on a title command list `this` that
/// may bind its own descriptor heaps, root signature, and compute pipeline
/// (such as RT local shadow compositing). Flushes deferred indirect runs and
/// pending RT barriers beforehand, and invalidates cached host bindings via
/// `after_foreign` when the callback reports it recorded GPU work.
pub(crate) fn with_foreign_recording(
    this: This,
    f: impl FnOnce(&crate::host::HostList) -> bool,
) -> Option<()> {
    if this.is_null() {
        return None;
    }
    // SAFETY: the title passes a command list pointer whose first word is its vtable.
    let table = unsafe { this.cast::<*const ()>().read() };
    if !is_recording_table(table) {
        return None;
    }
    settle(this);
    lane_leave(this, "a pass of the layer's");
    if crate::perf_flags::list_state_unlocked() {
        // SAFETY: one of our lists, by its table; recording is single-threaded per list.
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        list.row.end();
        let host = list.host.as_deref()?;
        crate::indirect_coalesce::flush(host);
        crate::barriers::flush(host);
        host.after_full_barrier.store(false, std::sync::atomic::Ordering::Relaxed);
        crate::drawpairs::interrupt(host);
        host.leave_mesh();
        let recorded = f(host);
        let state = list.state.get_mut().unwrap_or_else(|e| e.into_inner());
        state.mark_dirty();
        if recorded {
            state.after_foreign(host);
        }
        Some(())
    } else {
        // SAFETY: one of our lists, by its table.
        let list = unsafe { &*this.cast::<List>() };
        let host = list.host.as_deref()?;
        crate::indirect_coalesce::flush(host);
        crate::barriers::flush(host);
        host.after_full_barrier.store(false, std::sync::atomic::Ordering::Relaxed);
        crate::drawpairs::interrupt(host);
        host.leave_mesh();
        let recorded = f(host);
        let mut state = list.state.lock().unwrap_or_else(|e| e.into_inner());
        state.mark_dirty();
        if recorded {
            state.after_foreign(host);
        }
        Some(())
    }
}

/// The host side of a submitted list, taken from it: a queue that waits
/// for a fence runs it later, and the title may reset the list meanwhile.
/// With it go the upload memory and the dynamic descriptor slots its
/// commands name, kept until it has run.
pub(crate) struct Detached {
    host: Box<crate::host::HostList>,
    _uploads: Vec<Vec<u8>>,
    /// The recording's draw state; none with an earlier part of a list cut
    /// at waits (the state goes with the list's last part).
    _state: Option<Box<crate::draw::State>>,
}

impl Detached {
    #[cfg(test)]
    pub(crate) fn for_test(host: crate::host::HostList) -> Self {
        Self { host: Box::new(host), _uploads: Vec::new(), _state: None }
    }

    pub(crate) fn host(&self) -> &crate::host::HostList {
        &self.host
    }
}

/// A host list that has run and waits to be used again, and the bytes of
/// upload memory it keeps.
struct Idle(Box<crate::host::HostList>, u64);

// SAFETY: D3D12 objects are free-threaded, and an idle list is touched by
// nobody until it is taken out again.
unsafe impl Send for Idle {}

/// Idle host lists split by direct vs compute type so [`idle_list`] pops in O(1)
/// without dereferencing `Box<HostList>` pointers under the `IDLE` mutex, while
/// enforcing the same total count and scratch-byte bounds ([`IDLE_MOST`]).
struct IdlePool {
    direct: Vec<Idle>,
    compute: Vec<Idle>,
    bytes: u64,
}

impl IdlePool {
    const fn new() -> Self {
        Self {
            direct: Vec::new(),
            compute: Vec::new(),
            bytes: 0,
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.direct.len() + self.compute.len()
    }

    #[inline]
    fn push(&mut self, host: Box<crate::host::HostList>, bytes: u64) {
        if host.is_compute() {
            self.compute.push(Idle(host, bytes));
        } else {
            self.direct.push(Idle(host, bytes));
        }
        self.bytes += bytes;
        IDLE_LEN.store(self.len(), std::sync::atomic::Ordering::Relaxed);
    }

    #[inline]
    fn pop(&mut self, compute: bool) -> Option<Box<crate::host::HostList>> {
        let bucket = if compute { &mut self.compute } else { &mut self.direct };
        let Idle(list, bytes) = bucket.pop()?;
        self.bytes -= bytes;
        IDLE_LEN.store(self.len(), std::sync::atomic::Ordering::Relaxed);
        Some(list)
    }
}

struct SendHostList(Box<crate::host::HostList>);

// SAFETY: D3D12 objects are free-threaded, and an idle list is touched by
// nobody until it is taken out again.
unsafe impl Send for SendHostList {}

#[repr(align(64))]
struct SplitIdleBucket<T>(std::sync::Mutex<Vec<(T, u64)>>);

/// Idle host lists split into two independent cache-line-aligned per-queue-type
/// mutexes (`XIAOHU_THIN_POOL_SPLIT`) so direct and compute queues never
/// contend on one shared lock, while enforcing the exact same global count and
/// scratch-byte bounds (`IDLE_MOST`) via lock-free atomic reservation.
struct SplitIdlePool<T> {
    direct: SplitIdleBucket<T>,
    compute: SplitIdleBucket<T>,
    count: std::sync::atomic::AtomicUsize,
    bytes: std::sync::atomic::AtomicU64,
}

impl<T> SplitIdlePool<T> {
    const fn new() -> Self {
        Self {
            direct: SplitIdleBucket(std::sync::Mutex::new(Vec::new())),
            compute: SplitIdleBucket(std::sync::Mutex::new(Vec::new())),
            count: std::sync::atomic::AtomicUsize::new(0),
            bytes: std::sync::atomic::AtomicU64::new(0),
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.count.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(test)]
    fn bytes(&self) -> u64 {
        self.bytes.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[inline]
    fn lock_bucket(&self, compute: bool) -> crate::lockzone::Held<'_, Vec<(T, u64)>> {
        if compute {
            crate::lockzone::lock_zone!(&self.compute.0, "wait: IDLE_COMPUTE", "hold: IDLE_COMPUTE")
        } else {
            crate::lockzone::lock_zone!(&self.direct.0, "wait: IDLE_DIRECT", "hold: IDLE_DIRECT")
        }
    }

    #[inline]
    fn try_reserve(&self, item_bytes: u64, keep_all: bool, max_count: usize, max_bytes: u64) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        if keep_all {
            self.count.fetch_add(1, Relaxed);
            self.bytes.fetch_add(item_bytes, Relaxed);
            return true;
        }
        let mut c = self.count.load(Relaxed);
        loop {
            if c >= max_count {
                return false;
            }
            match self.count.compare_exchange_weak(c, c + 1, Relaxed, Relaxed) {
                Ok(_) => break,
                Err(actual) => c = actual,
            }
        }
        let mut b = self.bytes.load(Relaxed);
        loop {
            let Some(next) = b.checked_add(item_bytes) else {
                self.count.fetch_sub(1, Relaxed);
                return false;
            };
            if next > max_bytes {
                self.count.fetch_sub(1, Relaxed);
                return false;
            }
            match self.bytes.compare_exchange_weak(b, next, Relaxed, Relaxed) {
                Ok(_) => return true,
                Err(actual) => b = actual,
            }
        }
    }

    #[inline]
    fn pop(&self, compute: bool) -> Option<T> {
        use std::sync::atomic::Ordering::Relaxed;
        let (item, item_bytes) = self.lock_bucket(compute).pop()?;
        self.count.fetch_sub(1, Relaxed);
        self.bytes.fetch_sub(item_bytes, Relaxed);
        Some(item)
    }

    #[inline]
    fn pop_batch_into<U>(&self, compute: bool, need: usize, out: &mut Vec<U>, mut unwrap: impl FnMut(T) -> U) {
        use std::sync::atomic::Ordering::Relaxed;
        if need == 0 {
            return;
        }
        let mut popped = 0usize;
        let mut popped_bytes = 0u64;
        {
            let mut bucket = self.lock_bucket(compute);
            for _ in 0..need {
                let Some((item, item_bytes)) = bucket.pop() else { break };
                out.push(unwrap(item));
                popped += 1;
                popped_bytes += item_bytes;
            }
        }
        if popped > 0 {
            self.count.fetch_sub(popped, Relaxed);
            self.bytes.fetch_sub(popped_bytes, Relaxed);
        }
    }

    #[inline]
    fn push_capped(
        &self,
        compute: bool,
        item: T,
        item_bytes: u64,
        keep_all: bool,
        max_count: usize,
        max_bytes: u64,
    ) -> Option<T> {
        if !self.try_reserve(item_bytes, keep_all, max_count, max_bytes) {
            return Some(item);
        }
        self.lock_bucket(compute).push((item, item_bytes));
        None
    }

    /// Pushes a batch of `(item, bytes)` whose queue type is given by
    /// `is_compute(&item)`, never holding both queue mutexes at once. When all
    /// items belong to one queue type (the common case for a landed flight),
    /// takes one bucket lock with zero temporary allocations.
    fn push_batch_capped<U>(
        &self,
        items: &mut Vec<(U, u64)>,
        is_compute: impl Fn(&U) -> bool,
        wrap: impl Fn(U) -> T,
        keep_all: bool,
        max_count: usize,
        max_bytes: u64,
        overflow: &mut Vec<U>,
    ) {
        let Some((first, _)) = items.first() else {
            return;
        };
        let first_compute = is_compute(first);
        let homogeneous = items[1..].iter().all(|(u, _)| is_compute(u) == first_compute);
        if homogeneous {
            let mut bucket = self.lock_bucket(first_compute);
            for (u, bytes) in items.drain(..) {
                if self.try_reserve(bytes, keep_all, max_count, max_bytes) {
                    bucket.push((wrap(u), bytes));
                } else {
                    overflow.push(u);
                }
            }
            return;
        }
        let mut compute_items = Vec::new();
        {
            let mut direct_bucket = self.lock_bucket(false);
            for (u, bytes) in items.drain(..) {
                if is_compute(&u) {
                    compute_items.push((u, bytes));
                } else if self.try_reserve(bytes, keep_all, max_count, max_bytes) {
                    direct_bucket.push((wrap(u), bytes));
                } else {
                    overflow.push(u);
                }
            }
        }
        if !compute_items.is_empty() {
            let mut compute_bucket = self.lock_bucket(true);
            for (u, bytes) in compute_items {
                if self.try_reserve(bytes, keep_all, max_count, max_bytes) {
                    compute_bucket.push((wrap(u), bytes));
                } else {
                    overflow.push(u);
                }
            }
        }
    }
}

static IDLE_SPLIT: SplitIdlePool<SendHostList> = SplitIdlePool::new();

/// Host lists that have run, given back (`crate::host::HostList::release`:
/// closed, holding no allocator): the host side of a list a queue held, or
/// of a part of a list cut at a wait, is taken from the title's list at its
/// submission, and the title's list needs another. Each was made new and
/// thrown away after its run: a hundred a frame in gameplay, each two
/// command allocators and two lists, and for four in ten a budget and an
/// argument buffer (one run: "104 host lists made 21.2 ms" a frame, and the
/// graphics kernel's time to free them).
static IDLE: std::sync::Mutex<IdlePool> = std::sync::Mutex::new(IdlePool::new());

/// Approximate count of idle host lists in [`IDLE`], updated under the `IDLE`
/// lock so [`recycle`] can project pool capacity without a second lock.
static IDLE_LEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The most host lists kept idle, and the most upload memory they may keep
/// between them (a list keeps no scratch chunks over a reset). The count is
/// above what a frame's flights hold at once, not a budget: a list dropped
/// here is made again at the next need, with its prelude's list and its
/// budget and argument buffers, and on Microsoft's runtime each
/// of those is an allocation of the graphics kernel's own, mapped into the
/// card's address space and unmapped again (one run, native Windows, at
/// 128: 45 host lists made a frame, 250 allocations a second, the card
/// running packets 8% of the time; under vkd3d-proton they are pieces of
/// larger allocations and 7 lists a frame were made).
const IDLE_MOST: (usize, u64) = (1024, 256 << 20);

/// Whether host command lists and their command memory are never released
/// (`XIAOHU_COMMAND_MEMORY` / `VICTORY_COMMAND_MEMORY`, default `keep` on an Intel card under
/// Windows, `crate::host::is_intel`, `release` on every other host). On Intel Arc Battlemage
/// (`32.0.101.9175`), releasing command lists or allocators that recorded title draws can
/// cause GPU page faults in other running lists. `crate::allocators` reads it too: its
/// threads' pools of reset allocators then keep every allocator given back.
pub(crate) fn keep_command_memory() -> bool {
    static KEEP: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *KEEP.get_or_init(|| {
        let raw = std::env::var("XIAOHU_COMMAND_MEMORY")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| std::env::var("VICTORY_COMMAND_MEMORY").ok());
        let keep = match raw.as_deref().map(str::trim) {
            Some("release" | "0" | "off") => false,
            Some("keep" | "1" | "on") => true,
            _ => crate::host::is_intel(),
        };
        if keep {
            tracing::warn!(
                "host lists and their command allocators are never released on this card: an Intel Arc card loses its device once command memory the title's draws were recorded into is released (XIAOHU_COMMAND_MEMORY=release: as on other cards)"
            );
        }
        keep
    })
}

/// Default work-unit cap per host list on Intel Battlemage (`XIAOHU_LIST_CUT`).
/// Keeps each host list and its dedicated command allocator inside the first
/// 64 KiB piece of command memory with room for close-time commands.
const CUT_UNITS: u32 = 168;

/// Units of what a cut records into the fresh host list before the title's next call: heaps,
/// targets, viewports and the rest of the state ([`crate::draw::State::replay`]).
const CUT_REPLAY: u32 = 8;

/// The most barriers of one title call recorded at once where lists are cut. A call of more is
/// recorded in parts, each charged for what it holds, with a cut between two where they need one.
const CUT_CALL_MOST: u32 = 64;

/// As [`CUT_CALL_MOST`], the most units of ray tracing builds recorded at once
/// ([`build_units`], `crate::rt::build_part`).
const CUT_BUILDS_MOST: u32 = 96;

/// Units of what a run of ray tracing builds records once: its passes' pipelines and the barriers
/// before, between and after them.
pub(crate) const BUILD_RUN_UNITS: u32 = 16;

/// Units of an upscaler's dispatch: several programs, each with bindings and barriers.
const UPSCALER_UNITS: u32 = 16;

/// [`list_cut`]'s units from `XIAOHU_LIST_CUT` and the host: a set value wins; else [`CUT_UNITS`]
/// on a native-Windows Intel card that is not Alchemist, 0 otherwise.
fn list_cut_for(env: Option<&str>, intel: bool, xe_hpg: bool) -> u32 {
    match env.map(str::trim) {
        Some(v) => v.parse::<u32>().unwrap_or(0),
        None if intel && !xe_hpg => CUT_UNITS,
        None => 0,
    }
}

/// The most units recorded at once under a [`list_cut`] of `limit`: `most`, or less where a fresh
/// list would not hold that many. No bound where lists are not cut.
fn part_most(limit: u32, most: u32) -> u32 {
    if limit == 0 { u32::MAX } else { limit.saturating_sub(CUT_REPLAY + 1).clamp(1, most) }
}

/// [`CUT_BUILDS_MOST`] under this run's [`list_cut`].
pub(crate) fn builds_most() -> u32 {
    part_most(list_cut(), CUT_BUILDS_MOST)
}

/// The units of a host list that holds `held` once `units` more are recorded, or none where they
/// would reach `limit` and the list is to be cut first.
fn units_with(held: u32, units: u32, limit: u32) -> Option<u32> {
    Some(held.saturating_add(units)).filter(|&next| next < limit)
}

/// Units of one ray tracing build with `dispatches` of the layer's passes for it (as a title's
/// dispatch, 4 each) and `sizes` copies of its compacted size.
pub(crate) fn build_units(dispatches: usize, sizes: usize) -> u32 {
    let units = dispatches.saturating_add(1).saturating_mul(4).saturating_add(sizes);
    u32::try_from(units).unwrap_or(u32::MAX)
}

/// A part's most units as the length of a slice's chunks.
fn part_len(most: u32) -> usize {
    usize::try_from(most).unwrap_or(usize::MAX).max(1)
}

/// The units of each host list that `parts`, recorded one after another as [`maybe_cut`] does,
/// make of a title list that holds `held`.
#[cfg(test)]
pub(crate) fn lists_of(held: u32, parts: impl IntoIterator<Item = u32>) -> Vec<u32> {
    let mut lists = vec![held];
    for units in parts {
        let last = lists.last_mut().unwrap();
        match units_with(*last, units, CUT_UNITS) {
            Some(next) => *last = next,
            None => lists.push(CUT_REPLAY + units),
        }
    }
    lists
}

/// A list's units, a barrier part's and a build part's, for the tests of what is recorded in parts.
#[cfg(test)]
pub(crate) const TEST_LIMITS: (u32, u32, u32) = (CUT_UNITS, CUT_CALL_MOST, CUT_BUILDS_MOST);

/// Work-unit cap per host list (`XIAOHU_LIST_CUT` / `VICTORY_LIST_CUT`, [`list_cut_for`];
/// `0` = no cut on every other host) so no host list / allocator runs past the first 64 KiB
/// piece of its command memory. With 0, [`maybe_cut`] returns at once: a title's list is
/// recorded into the host lists it was before.
#[inline(always)]
pub(crate) fn list_cut() -> u32 {
    static UNITS: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *UNITS.get_or_init(|| {
        let raw = std::env::var("XIAOHU_LIST_CUT")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| std::env::var("VICTORY_LIST_CUT").ok().filter(|v| !v.trim().is_empty()));
        let units = list_cut_for(raw.as_deref(), crate::host::is_intel(), crate::host::is_intel_xe_hpg());
        if units > 0 {
            tracing::warn!(
                units,
                mesh = list_cut_mesh(),
                "title lists are cut into host lists of this many units (4 a draw, `mesh` a mesh dispatch, 1 or more another call), so that none runs past the first piece of its command memory (XIAOHU_LIST_CUT=0: not; XIAOHU_LIST_CUT_MESH: a mesh dispatch's units)"
            );
        }
        units
    })
}

fn list_cut_mesh_for(asked: Option<&str>) -> u32 {
    asked.and_then(|v| v.trim().parse::<u32>().ok()).filter(|&n| n > 0).unwrap_or(16)
}

/// Units charged for a mesh dispatch / indirect mesh draw under [`list_cut`]
/// (`XIAOHU_LIST_CUT_MESH` / `VICTORY_LIST_CUT_MESH`, default `16`).
fn list_cut_mesh() -> u32 {
    static UNITS: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *UNITS.get_or_init(|| {
        let raw = std::env::var("XIAOHU_LIST_CUT_MESH")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| std::env::var("VICTORY_LIST_CUT_MESH").ok());
        list_cut_mesh_for(raw.as_deref())
    })
}

/// Charges title list `this` for `units` of small commands about to be recorded (state, waits)
/// without cutting there: the next draw, dispatch, copy or barrier cuts if they filled the list.
#[inline(always)]
fn charge(this: This, units: u32) {
    if list_cut() == 0 || this.is_null() {
        return;
    }
    // SAFETY: as in [`maybe_cut`].
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    list.cut_units = list.cut_units.saturating_add(units);
}

static LONG_CUTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Work units charged by [`maybe_cut`] for an `ExecuteIndirect` call of
/// single-argument `kind` (`10` = `D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH`).
#[inline]
fn indirect_cut_units(kind: u32, mesh_units: u32) -> u32 {
    const MESH: u32 = 10;
    if kind == MESH { mesh_units } else { 4 }
}

/// Cuts title list `this` onto a fresh host list when recording `units` more
/// work would reach [`list_cut`], keeping each host list (and its dedicated
/// allocator under `XIAOHU_ALLOCATOR_PER_LIST`) inside the first piece of its
/// command memory.
#[inline(always)]
fn maybe_cut(this: This, units: u32) {
    if crate::perf_flags::list_hot_inline() {
        let limit = list_cut();
        if limit == 0 || this.is_null() {
            return;
        }
        maybe_cut_slow(this, units, limit);
        return;
    }
    maybe_cut_legacy(this, units);
}

#[cold]
#[inline(never)]
fn maybe_cut_slow(this: This, units: u32, limit: u32) {
    let compute = compute_of(this);
    maybe_cut_with(this, units, limit, crate::pix::forward_enabled(), move || fresh_list_of(compute));
}

#[inline(never)]
fn maybe_cut_legacy(this: This, units: u32) {
    let limit = list_cut();
    if limit == 0 || this.is_null() {
        return;
    }
    let compute = compute_of(this);
    maybe_cut_with(this, units, limit, crate::pix::forward_enabled(), move || fresh_list_of(compute));
}

fn maybe_cut_with(
    this: This,
    units: u32,
    limit: u32,
    forward_pix: bool,
    make_fresh: impl FnOnce() -> Option<Box<crate::host::HostList>>,
) {
    if limit == 0 || this.is_null() {
        return;
    }
    if units_with(CUT_REPLAY, units, limit).is_none() {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                units,
                limit,
                "command lists: one piece of work that is not divided is over the units of a list (said once)"
            );
        });
    }
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time and is not submitted while it records.
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    if let Some(next) = units_with(list.cut_units, units, limit) {
        list.cut_units = next;
        return;
    }
    let Some(current) = list.host.as_ref() else {
        return;
    };
    if current.untouched() {
        list.cut_units = units;
        return;
    }
    let Some(fresh) = make_fresh() else {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!("command lists: no host list for cutting a long list (said once)");
        });
        // Out of memory, most likely: asked for again after another list's worth of work,
        // not at every call from here on.
        list.cut_units = 0;
        return;
    };
    crate::barriers::flush_work(current);
    let open = crate::query::hand_over(current);
    current.close();
    let total = LONG_CUTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if total <= 4 || total.is_power_of_two() {
        tracing::info!(
            parts = list.earlier.len() + 2,
            "a long list is cut into host lists (XIAOHU_LIST_CUT), since the start: {total}"
        );
    }
    fresh.lane.go_on(&current.lane);
    lane_checked(current);
    if let Some(done) = list.host.replace(fresh) {
        let waits = std::mem::take(&mut list.gate);
        list.earlier.push(Part { waits, host: done });
    }
    list.cut_units = CUT_REPLAY.saturating_add(units);
    if let Some(host) = list.host.as_ref() {
        list.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replay(host);
        crate::query::take_over(host, open);
        replay_open_pix_if(list, host, forward_pix);
    }
}

/// Goes on with the recording of `list` in the open host list `fresh`: the one so
/// far is closed and kept as a part of its own ([`Part`]).
fn go_on_in(list: &mut List, fresh: Box<crate::host::HostList>) {
    if let Some(current) = list.host.as_ref() {
        crate::indirect_coalesce::flush(current);
        crate::drawpairs::interrupt(current);
        crate::barriers::flush(current);
        let open = crate::query::hand_over(current);
        current.close();
        if let Some(done) = list.host.replace(fresh) {
            let waits = std::mem::take(&mut list.gate);
            list.earlier.push(Part { waits, host: done });
        }
        list.cut_units = CUT_REPLAY;
        if let Some(host) = list.host.as_ref() {
            list.state.lock().unwrap_or_else(|e| e.into_inner()).replay(host);
            crate::query::take_over(host, open);
            replay_open_pix_if(list, host, crate::pix::forward_enabled());
        }
    }
}

/// A piece of `lane` begins (`crate::lanes`): whether the recording goes on in a
/// list of the compute type.
fn lane_in(list: &mut List, lane: u8) -> bool {
    if list.lane_back.is_some() || list.host.as_ref().is_none_or(|h| h.is_compute() || h.queries().open()) {
        return false;
    }
    let Some(back) = spare_list_of(false) else { return false };
    let Some(fresh) = fresh_list_of(true) else {
        return_idle_host(back);
        return false;
    };
    fresh.lane.set_lane(Some(lane));
    go_on_in(list, fresh);
    list.lane_back = Some(back);
    if let Some(host) = list.host.as_ref() {
        crate::barriers::piece_begins(host);
    }
    true
}

/// `host`, the list of a piece or a part of one, is recorded.
fn lane_checked(host: &crate::host::HostList) {
    if let Some(lane) = host.lane.lane()
        && host.compute_fallback()
    {
        crate::lanes::give_up(lane, "a program in a piece needs a texture of the layer's in a state of the graphics stages");
    }
}

/// From one piece straight into the next one, of `lane`.
fn lane_on(list: &mut List, lane: u8) -> bool {
    if list.lane_back.is_none() {
        return lane_in(list, lane);
    }
    let Some(fresh) = fresh_list_of(true) else { return false };
    fresh.lane.set_lane(Some(lane));
    lane_ends(list);
    go_on_in(list, fresh);
    if let Some(host) = list.host.as_ref() {
        crate::barriers::piece_begins(host);
    }
    true
}

/// Behind the last work of a piece: its lane, if the list is a piece.
fn lane_ends(list: &List) -> Option<u8> {
    let host = list.host.as_ref()?;
    lane_checked(host);
    let lane = host.lane.lane()?;
    if crate::lanes::planned_over(lane) {
        crate::barriers::piece_ends(host);
    }
    Some(lane)
}

/// The piece ends, if one is being recorded. `short`: why, if ahead of its end:
/// then the lane is joined here.
fn lane_out(list: &mut List, short: Option<&'static str>) {
    let Some(back) = list.lane_back.take() else { return };
    let lane = lane_ends(list);
    back.open();
    go_on_in(list, back);
    if let Some(why) = short {
        crate::lanes::cut_short(why);
        if let (Some(lane), Some(host)) = (lane, list.host.as_ref()) {
            host.lane.join(1 << lane);
        }
    }
}

/// The call that comes needs a list of the direct type.
#[inline(always)]
fn lane_leave(this: This, why: &'static str) {
    if crate::lanes::on() {
        titles_work(this);
        lane_leave_now(this, Some(why));
    }
}

/// The title records work ([`List::beside_last`]).
fn titles_work(this: This) {
    if !this.is_null() {
        // SAFETY: as in `lane_leave_now`.
        unsafe { (*this.cast_mut().cast::<List>()).beside_last = false };
    }
}

#[inline(never)]
fn lane_leave_now(this: This, short: Option<&'static str>) {
    if this.is_null() {
        return;
    }
    settle(this);
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time and is not submitted while it records.
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    if list.lane_back.is_some() {
        let short = short.filter(|why| *why != "a copy" || !list.lane.ends_with_copy());
        list.lane.left();
        lane_out(list, short);
    }
}

fn beside_last(this: This) -> bool {
    // SAFETY: as in `lane_leave_now`.
    !this.is_null() && unsafe { (*this.cast::<List>()).beside_last }
}

/// What the title called turned out to be no work of its own.
fn goes_on_beside(this: This) {
    // SAFETY: as in `lane_leave_now`; not null, [`beside_last`] was given it.
    unsafe { (*this.cast_mut().cast::<List>()).beside_last = true };
}

/// Ahead of a dispatch: what the plan of the lanes has there. What
/// [`lane_after`] is to be given.
#[inline(always)]
fn lane_before(this: This) -> Option<crate::lanes::Nth> {
    if crate::lanes::on() { lane_before_now(this) } else { None }
}

#[inline(never)]
fn lane_before_now(this: This) -> Option<crate::lanes::Nth> {
    if this.is_null() {
        return None;
    }
    settle(this);
    // SAFETY: as in `lane_leave_now`.
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    list.beside_last = false;
    if list.kind == 2 || list.host.is_none() {
        return None;
    }
    let program = list.state.get_mut().unwrap_or_else(|e| e.into_inner()).compute_program();
    let (todo, here) = list.lane.before(program);
    if (todo.list_forks | todo.list_joins) != 0
        && let Some(first) = list.earlier.first().map(|part| &*part.host).or(list.host.as_deref())
    {
        first.lane.fork(todo.list_forks);
        first.lane.join(todo.list_joins);
    }
    if todo.leave {
        lane_out(list, Some("a program the plan does not name there"));
    }
    // The piece that ends here for the next one: the rest of the list may read what
    // it wrote, should there be no list for that one.
    let ended = list.host.as_ref().filter(|_| todo.ends).and_then(|h| h.lane.lane());
    if todo.joins != 0 {
        if list.lane_back.is_some() && todo.ends {
            lane_out(list, None);
        } else if todo.enter.is_none() && list.lane_back.is_some() {
            list.lane.left();
            lane_out(list, Some("a lane's join inside it"));
        }
        // (Without a new list the join stands ahead of all of this one.)
        if let Some(fresh) = fresh_list_of(false) {
            go_on_in(list, fresh);
        }
        if let Some(host) = &list.host {
            host.lane.join(todo.joins);
        }
    }
    if let Some(lane) = todo.enter
        && !(if todo.ends { lane_on(list, lane) } else { lane_in(list, lane) })
    {
        list.lane.left();
        lane_out(list, Some("no list for the piece behind it"));
        if let (Some(ended), Some(host)) = (ended, &list.host) {
            host.lane.join(1 << ended);
        }
    }
    if let (Some(program), Some(host)) = (program, &list.host) {
        host.lane.runs(program);
    }
    here
}

/// Behind the dispatch.
#[inline(always)]
fn lane_after(this: This, here: Option<crate::lanes::Nth>) {
    if let Some(here) = here {
        lane_after_now(this, here);
    }
}

#[inline(never)]
fn lane_after_now(this: This, here: crate::lanes::Nth) {
    // SAFETY: as in `lane_leave_now`; not null, `lane_before` was given it.
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    let todo = list.lane.after(here);
    if todo.leave {
        lane_out(list, None);
    }
    // (Where none can be made the fork is left out: the lane starts at its piece.)
    if todo.forks != 0 && list.lane_back.is_none() {
        let fresh = if todo.leave { None } else { fresh_list_of(false) };
        let cut = todo.leave || fresh.is_some();
        if let Some(fresh) = fresh {
            go_on_in(list, fresh);
        }
        if cut && let Some(host) = &list.host {
            host.lane.fork(todo.forks);
        }
    }
}

/// Whether an execution by `signature` runs compute.
fn dispatches(signature: This) -> bool {
    crate::signature::layout(signature).is_some_and(|(_, args)| args.first().is_some_and(|a| host_argument(a[0]) == 2))
}

/// Maximum estimated payload retained by one recycled draw state when
/// `XIAOHU_SPARE_STATE_BUDGET=1`.
const SPARE_STATE_PAYLOAD_BYTES_MOST: usize = 256 << 20;
/// Maximum estimated payload retained by all recycled draw states when
/// `XIAOHU_SPARE_STATE_BUDGET=1`.
const SPARE_STATES_PAYLOAD_BYTES_MOST: usize = 1 << 30;

fn spare_state_budget_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::perf_flags::env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_SPARE_STATE_BUDGET",
        "VICTORY_SPARE_STATE_BUDGET",
        "cap retained recycled draw-state memory at 256 MiB/state and 1 GiB total",
    )
}

/// Draw states of lists that have run, cleared (`State::clear`), for the
/// title's lists whose state goes with their submission ([`detach`]): a
/// state taken new there grew its vectors and maps again in every
/// recording. At most [`IDLE_MOST`]'s count of them (plus optional byte cap).
#[derive(Default)]
struct SpareStates {
    states: Vec<(Box<crate::draw::State>, usize)>,
    payload_bytes: usize,
}

impl SpareStates {
    fn keep(&mut self, state: Box<crate::draw::State>, bytes: usize, enforce_budget: bool) -> Result<(), Box<crate::draw::State>> {
        if self.states.len() >= IDLE_MOST.0
            || (enforce_budget
                && (bytes > SPARE_STATE_PAYLOAD_BYTES_MOST
                    || self.payload_bytes.saturating_add(bytes) > SPARE_STATES_PAYLOAD_BYTES_MOST))
        {
            return Err(state);
        }
        self.payload_bytes = self.payload_bytes.saturating_add(bytes);
        self.states.push((state, bytes));
        Ok(())
    }

    fn pop(&mut self) -> Option<Box<crate::draw::State>> {
        let (state, bytes) = self.states.pop()?;
        self.payload_bytes = self.payload_bytes.saturating_sub(bytes);
        Some(state)
    }

    fn drain_up_to(&mut self, count: usize, out: &mut Vec<Box<crate::draw::State>>) {
        let take = count.min(self.states.len());
        let split = self.states.len() - take;
        for (state, bytes) in self.states.drain(split..) {
            self.payload_bytes = self.payload_bytes.saturating_sub(bytes);
            out.push(state);
        }
    }
}

static SPARE_STATES: std::sync::Mutex<SpareStates> = std::sync::Mutex::new(SpareStates {
    states: Vec::new(),
    payload_bytes: 0,
});

/// For the once-a-minute memory line: recycled draw states kept, whose
/// vectors stay as long as their longest recording made them.
pub(crate) fn spare_states() -> u64 {
    SPARE_STATES.lock().unwrap_or_else(|e| e.into_inner()).states.len() as u64
}

/// A cleared draw state ([`SPARE_STATES`]), or a new one.
fn spare_state() -> Box<crate::draw::State> {
    // Drop the pool lock before initializing a state on a cache miss.
    let spare = crate::lockzone::lock_zone!(&SPARE_STATES, "wait: SPARE_STATES", "hold: SPARE_STATES")
        .pop();
    spare.unwrap_or_default()
}

/// Keep a batch of cleared draw states, sizing and dropping outside the lock.
fn keep_spare_states(states: &mut Vec<Box<crate::draw::State>>) {
    let enforce = spare_state_budget_enabled();
    let _rejected = keep_spare_states_in(
        &SPARE_STATES,
        states,
        enforce,
        |s| s.estimated_payload_bytes(),
    );
    #[cfg(feature = "diagnostics")]
    if enforce && _rejected != 0 {
        crate::copystat::add(
            crate::copystat::C::SpareStatesOver,
            u64::try_from(_rejected).unwrap_or(u64::MAX),
        );
    }
}

fn keep_spare_states_in(
    pool: &std::sync::Mutex<SpareStates>,
    states: &mut Vec<Box<crate::draw::State>>,
    enforce_budget: bool,
    mut estimate: impl FnMut(&crate::draw::State) -> usize,
) -> usize {
    if states.is_empty() {
        return 0;
    }
    if !enforce_budget {
        {
            let mut spare = crate::lockzone::lock_zone!(pool, "wait: SPARE_STATES", "hold: SPARE_STATES");
            let take = IDLE_MOST.0.saturating_sub(spare.states.len()).min(states.len());
            for state in states.drain(..take) {
                let _ = spare.keep(state, 0, false);
            }
        }
        let dropped = states.len();
        // Drop any overflow states outside the `SPARE_STATES` lock.
        states.clear();
        return dropped;
    }
    let room = {
        let spare = crate::lockzone::lock_zone!(pool, "wait: SPARE_STATES", "hold: SPARE_STATES");
        IDLE_MOST.0.saturating_sub(spare.states.len())
    };
    let over = states.len().saturating_sub(room);
    states.truncate(room);
    if states.is_empty() {
        return over;
    }
    let sizes: Vec<usize> = states.iter().map(|s| estimate(s)).collect();
    let mut rejected = Vec::new();
    {
        let mut spare = crate::lockzone::lock_zone!(pool, "wait: SPARE_STATES", "hold: SPARE_STATES");
        for (state, bytes) in states.drain(..).zip(sizes) {
            if let Err(state) = spare.keep(state, bytes, true) {
                rejected.push(state);
            }
        }
    }
    over + rejected.len()
}

fn keep_spare_state(state: Box<crate::draw::State>) {
    let enforce = spare_state_budget_enabled();
    let bytes = if enforce { state.estimated_payload_bytes() } else { 0 };
    let mut spare = SPARE_STATES.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(state) = spare.keep(state, bytes, enforce) {
        drop(spare);
        #[cfg(feature = "diagnostics")]
        if enforce {
            crate::copystat::add(crate::copystat::C::SpareStatesOver, 1);
        }
        drop(state);
    }
}

#[cfg(test)]
fn pop_spare_or_default<T: Default>(states: &std::sync::Mutex<Vec<T>>) -> T {
    let spare = states.lock().unwrap_or_else(|e| e.into_inner()).pop();
    spare.unwrap_or_default()
}

/// Whether title list `this` (non-null, one of ours) records into host
/// lists of the compute type (the active host list's type when present, else
/// `crate::queues::compute_list`).
fn compute_of(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    // SAFETY: one of our lists; its host/kind are read only by its recorder or
    // after submission settle.
    let list = unsafe { &*this.cast::<List>() };
    list.host
        .as_ref()
        .map_or_else(|| crate::queues::compute_list(list.kind), |h| h.is_compute())
}

/// Returns a closed, unused host list to the idle pool (or drops it via the
/// reaper if the pool is full).
fn return_idle_host(host: Box<crate::host::HostList>) {
    if !push_prewarmed_idle_list(host) {
        // Pool full; already dropped inside push_prewarmed_idle_list.
    }
}

/// Ensures `this`'s host list matches `compute` (`true`: COMPUTE, `false`:
/// DIRECT) before translating a deferred native-compute recording.
pub(super) fn ensure_host_kind(this: This, compute: bool) {
    if this.is_null() {
        return;
    }
    // SAFETY: exclusively owned by the thread translating `this`.
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    if list.host.as_ref().is_some_and(|h| h.is_compute() == compute) {
        return;
    }
    let fresh = spare_list_of(compute);
    if let Some(old) = std::mem::replace(&mut list.host, fresh) {
        old.release();
        return_idle_host(old);
    }
}

/// Whether `this` (or any cut part) hit a compute-unsupported own-texture
/// transition during speculative native compute translation.
pub(super) fn compute_fallback(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    // SAFETY: exclusively owned by the thread translating `this`.
    let list = unsafe { &*this.cast::<List>() };
    list.host.as_ref().is_some_and(|h| h.compute_fallback())
        || list.earlier.iter().any(|p| p.host.compute_fallback())
}

/// Cleans up an unsubmitted speculative compute recording on `this`, returns
/// its COMPUTE host list to the idle pool, and installs a closed DIRECT host
/// list ready for immediate replay.
pub(super) fn discard_native_fallback(this: This, closed: bool) {
    crate::dlssfg::discard_recording(this);
    if !closed {
        close(this);
    }
    // SAFETY: exclusively owned by the thread translating `this`.
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    for part in list.earlier.drain(..) {
        crate::cardzones::discard(&part.host);
        part.host.clear_compute_fallback();
        part.host.release();
        return_idle_host(part.host);
    }
    list.gate.clear();
    list.taken.store(false, std::sync::atomic::Ordering::Relaxed);
    list.worked.store(false, std::sync::atomic::Ordering::Relaxed);
    list.syncs.store(0, std::sync::atomic::Ordering::Relaxed);
    list.open_events.get_mut().unwrap_or_else(|e| e.into_inner()).clear();
    list.cut_units = 0;
    list.state.get_mut().unwrap_or_else(|e| e.into_inner()).clear();
    if let Some(host) = &list.host {
        crate::cardzones::discard(host);
        host.clear_compute_fallback();
        host.release();
    }
    ensure_host_kind(this, false);
}

/// Resets `this` with `pipeline` (used when replaying a deferred `RESET` op
/// from a native compute recording).
pub(super) fn reset_list(this: This, pipeline: This) {
    reset_inner(this, pipeline);
}

/// A host list that has run and was given back ([`IDLE`]), if one is kept.
fn idle_list(compute: bool) -> Option<Box<crate::host::HostList>> {
    if crate::perf_flags::thin_pool_split() {
        return IDLE_SPLIT.pop(compute).map(|s| s.0);
    }
    let mut idle = crate::lockzone::lock_zone!(&IDLE, "wait: IDLE", "hold: IDLE");
    idle.pop(compute)
}

#[test]
fn spare_state_default_runs_without_the_pool_lock() {
    struct Probe(u8);
    static POOL: std::sync::Mutex<Vec<Probe>> = std::sync::Mutex::new(Vec::new());

    impl Default for Probe {
        fn default() -> Self {
            assert!(POOL.try_lock().is_ok(), "a miss must release its pool lock first");
            Self(0)
        }
    }

    POOL.lock().unwrap().push(Probe(1));
    assert_eq!(pop_spare_or_default(&POOL).0, 1, "reuse the spare if present");
    assert_eq!(pop_spare_or_default(&POOL).0, 0, "initialize only when empty");
}

/// Seeds one pre-created, closed, and driver-primed `HostList` into the idle
/// pool during loading (`XIAOHU_CMD_PREWARM`). Respects [`IDLE_MOST`] and
/// returns `false` (dropping `list` outside the pool lock) if the pool is full.
pub(crate) fn push_prewarmed_idle_list(list: Box<crate::host::HostList>) -> bool {
    let keep_all = keep_command_memory();
    let compute = list.is_compute();
    if crate::perf_flags::thin_pool_split() {
        if !IDLE_SPLIT.try_reserve(0, keep_all, IDLE_MOST.0, IDLE_MOST.1) {
            return false;
        }
        IDLE_SPLIT.lock_bucket(compute).push((SendHostList(list), 0));
        return true;
    }
    let mut idle = crate::lockzone::lock_zone!(&IDLE, "wait: IDLE", "hold: IDLE");
    if !keep_all && idle.len() >= IDLE_MOST.0 {
        return false;
    }
    idle.push(list, 0);
    true
}

/// Thread-local reusable scratch buffers for [`recycle`] so steady-state
/// landing does zero heap allocations per submission (`XIAOHU_LIST_RECYCLE_FAST`).
#[derive(Default)]
struct RecycleScratch {
    states: Vec<Box<crate::draw::State>>,
    to_idle: Vec<(Box<crate::host::HostList>, u64)>,
    overflow: Vec<Box<crate::host::HostList>>,
}

thread_local! {
    static RECYCLE_SCRATCH: std::cell::Cell<RecycleScratch> = const {
        std::cell::Cell::new(RecycleScratch {
            states: Vec::new(),
            to_idle: Vec::new(),
            overflow: Vec::new(),
        })
    };
}

/// Builds a 64-bit membership mask for `ran` indices `< 64` so [`recycle`]
/// checks `ran.contains(&i)` in one shift+test instead of an O(N) linear scan.
#[inline]
fn ran_bitmask(ran: &[usize]) -> u64 {
    let mut mask = 0u64;
    for &idx in ran {
        if idx < 64 {
            mask |= 1u64 << idx;
        }
    }
    mask
}

/// A host list open for recording on one of this thread's allocators (for
/// the part after a cut): one that has run, or a new one.
fn fresh_list_of(compute: bool) -> Option<Box<crate::host::HostList>> {
    match idle_list(compute) {
        Some(list) => {
            list.open();
            Some(list)
        }
        None => crate::host::host().and_then(|h| {
            let mut list = h.new_list_of(true, compute).ok()?;
            list.mark_title();
            Some(Box::new(list))
        }),
    }
}

/// A closed host list on no allocator, for a title list whose host side a
/// submission takes: the title's next call on its list is a reset, which
/// opens it on the thread that records ([`reset`]). One that has run, or a
/// new one.
fn spare_list_of(compute: bool) -> Option<Box<crate::host::HostList>> {
    idle_list(compute).or_else(|| {
        crate::host::host().and_then(|h| {
            let mut list = h.new_list_of(false, compute).ok()?;
            list.mark_title();
            Some(Box::new(list))
        })
    })
}

/// The host sides of lists whose submission has run (submissions are
/// waited for; `ran` names the ones it ran, by their place in `lists`):
/// what they held is let go, as before, and the host lists are given back
/// (their allocators with them) and kept for [`fresh_list_of`] and
/// [`spare_list_of`].
pub(crate) fn recycle(lists: Vec<Detached>, ran: &[usize]) {
    if lists.is_empty() {
        return;
    }
    let keep_all = keep_command_memory();
    if crate::perf_flags::opt_list_reuse() {
        if crate::perf_flags::list_recycle_fast() {
            let mut scratch = RECYCLE_SCRATCH.with(std::cell::Cell::take);
            scratch.states.clear();
            scratch.to_idle.clear();
            scratch.overflow.clear();
            let ran_mask = ran_bitmask(ran);
            let split_pool = crate::perf_flags::thin_pool_split();
            let mut projected = if split_pool {
                IDLE_SPLIT.len()
            } else {
                IDLE_LEN.load(std::sync::atomic::Ordering::Relaxed)
            };
            for (i, Detached { host, _uploads, _state }) in lists.into_iter().enumerate() {
                if let Some(mut state) = _state {
                    state.clear();
                    scratch.states.push(state);
                }
                if !_uploads.is_empty() {
                    let _z = xiaohu_tracy::zone!("recycle: drop uploads");
                    drop(_uploads);
                }
                let was_run = if i < 64 {
                    (ran_mask >> i) & 1 != 0
                } else {
                    ran.contains(&i)
                };
                if !keep_all && !was_run {
                    #[cfg(feature = "diagnostics")]
                    crate::copystat::add(crate::copystat::C::HostListsNotRun, 1);
                    let _z = xiaohu_tracy::zone!("recycle: drop_later");
                    crate::host::drop_later(host);
                    continue;
                }
                if !keep_all && projected >= IDLE_MOST.0 {
                    #[cfg(feature = "diagnostics")]
                    crate::copystat::add(crate::copystat::C::HostListsOver, 1);
                    let _z = xiaohu_tracy::zone!("recycle: drop_later");
                    crate::host::drop_later(host);
                    continue;
                }
                {
                    let _z = xiaohu_tracy::zone!("recycle: host.release");
                    host.release();
                }
                let bytes = host.scratch_kept();
                scratch.to_idle.push((host, bytes));
                projected += 1;
            }
            if !scratch.states.is_empty() {
                keep_spare_states(&mut scratch.states);
            }
            if !scratch.to_idle.is_empty() {
                if split_pool {
                    #[cfg(feature = "diagnostics")]
                    let before_over = scratch.overflow.len();
                    IDLE_SPLIT.push_batch_capped(
                        &mut scratch.to_idle,
                        |host| host.is_compute(),
                        SendHostList,
                        keep_all,
                        IDLE_MOST.0,
                        IDLE_MOST.1,
                        &mut scratch.overflow,
                    );
                    #[cfg(feature = "diagnostics")]
                    {
                        let added = scratch.overflow.len() - before_over;
                        if added > 0 {
                            crate::copystat::add(crate::copystat::C::HostListsOver, added as u64);
                        }
                    }
                } else {
                    let mut idle = crate::lockzone::lock_zone!(&IDLE, "wait: IDLE", "hold: IDLE");
                    for (host, bytes) in scratch.to_idle.drain(..) {
                        if keep_all || (idle.len() < IDLE_MOST.0 && idle.bytes + bytes <= IDLE_MOST.1) {
                            idle.push(host, bytes);
                        } else {
                            #[cfg(feature = "diagnostics")]
                            crate::copystat::add(crate::copystat::C::HostListsOver, 1);
                            scratch.overflow.push(host);
                        }
                    }
                }
                if !scratch.overflow.is_empty() {
                    let _z = xiaohu_tracy::zone!("recycle: drop_later");
                    for host in scratch.overflow.drain(..) {
                        crate::host::drop_later(host);
                    }
                }
            }
            if scratch.states.capacity() <= 256
                && scratch.to_idle.capacity() <= 256
                && scratch.overflow.capacity() <= 256
            {
                RECYCLE_SCRATCH.with(|c| c.set(scratch));
            }
            return;
        }
        let mut states = Vec::with_capacity(lists.len());
        let mut to_idle = Vec::with_capacity(lists.len());
        let split_pool = crate::perf_flags::thin_pool_split();
        let idle_len = if split_pool {
            IDLE_SPLIT.len()
        } else {
            crate::lockzone::lock_zone!(&IDLE, "wait: IDLE", "hold: IDLE").len()
        };
        let mut projected = idle_len;
        for (i, Detached { host, _uploads, _state }) in lists.into_iter().enumerate() {
            if let Some(mut state) = _state {
                state.clear();
                states.push(state);
            }
            {
                let _z = xiaohu_tracy::zone!("recycle: drop uploads");
                drop(_uploads);
            }
            let was_run = {
                let _z = xiaohu_tracy::zone!("recycle: ran.contains");
                ran.contains(&i)
            };
            if !keep_all && !was_run {
                #[cfg(feature = "diagnostics")]
                crate::copystat::add(crate::copystat::C::HostListsNotRun, 1);
                let _z = xiaohu_tracy::zone!("recycle: drop_later");
                crate::host::drop_later(host);
                continue;
            }
            if !keep_all && projected >= IDLE_MOST.0 {
                #[cfg(feature = "diagnostics")]
                crate::copystat::add(crate::copystat::C::HostListsOver, 1);
                let _z = xiaohu_tracy::zone!("recycle: drop_later");
                crate::host::drop_later(host);
                continue;
            }
            {
                let _z = xiaohu_tracy::zone!("recycle: host.release");
                host.release();
            }
            let bytes = host.scratch_kept();
            to_idle.push((host, bytes));
            projected += 1;
        }
        if !states.is_empty() {
            let mut states = states;
            keep_spare_states(&mut states);
        }
        if !to_idle.is_empty() {
            let mut overflow = Vec::new();
            if split_pool {
                IDLE_SPLIT.push_batch_capped(
                    &mut to_idle,
                    |host| host.is_compute(),
                    SendHostList,
                    keep_all,
                    IDLE_MOST.0,
                    IDLE_MOST.1,
                    &mut overflow,
                );
                #[cfg(feature = "diagnostics")]
                if !overflow.is_empty() {
                    crate::copystat::add(crate::copystat::C::HostListsOver, overflow.len() as u64);
                }
            } else {
                let mut idle = crate::lockzone::lock_zone!(&IDLE, "wait: IDLE", "hold: IDLE");
                for (host, bytes) in to_idle {
                    if keep_all || (idle.len() < IDLE_MOST.0 && idle.bytes + bytes <= IDLE_MOST.1) {
                        idle.push(host, bytes);
                    } else {
                        #[cfg(feature = "diagnostics")]
                        crate::copystat::add(crate::copystat::C::HostListsOver, 1);
                        overflow.push(host);
                    }
                }
            }
            if !overflow.is_empty() {
                let _z = xiaohu_tracy::zone!("recycle: drop_later");
                for host in overflow {
                    crate::host::drop_later(host);
                }
            }
        }
        return;
    }
    for (i, Detached { host, _uploads, _state }) in lists.into_iter().enumerate() {
        // The descriptor slots and the upload memory its commands named
        // (the state cleared as dropping it did, and kept for another).
        if let Some(mut state) = _state {
            state.clear();
            keep_spare_state(state);
        }
        drop(_uploads);
        if !keep_all && !ran.contains(&i) {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::HostListsNotRun, 1);
            crate::host::drop_later(host);
            continue;
        }
        let split_pool = crate::perf_flags::thin_pool_split();
        let over_cap = if split_pool {
            IDLE_SPLIT.len() >= IDLE_MOST.0
        } else {
            IDLE.lock().unwrap_or_else(|e| e.into_inner()).len() >= IDLE_MOST.0
        };
        if !keep_all && over_cap {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::HostListsOver, 1);
            crate::host::drop_later(host);
            continue;
        }
        // As the title's reset does: what the list kept for its commands
        // goes; and its allocators' leases.
        host.release();
        let bytes = host.scratch_kept();
        let overflow = if split_pool {
            let compute = host.is_compute();
            let rejected = IDLE_SPLIT
                .push_capped(compute, SendHostList(host), bytes, keep_all, IDLE_MOST.0, IDLE_MOST.1)
                .map(|s| s.0);
            #[cfg(feature = "diagnostics")]
            if rejected.is_some() {
                crate::copystat::add(crate::copystat::C::HostListsOver, 1);
            }
            rejected
        } else {
            let mut idle = IDLE.lock().unwrap_or_else(|e| e.into_inner());
            if keep_all || (idle.len() < IDLE_MOST.0 && idle.bytes + bytes <= IDLE_MOST.1) {
                idle.push(host, bytes);
                None
            } else {
                #[cfg(feature = "diagnostics")]
                crate::copystat::add(crate::copystat::C::HostListsOver, 1);
                Some(host)
            }
        };
        if let Some(host) = overflow {
            crate::host::drop_later(host);
        }
    }
}

/// A wait for a memory value recorded into list `this`: the list is cut
/// there (`crate::queue`). On the console the queue runs the
/// list up to the wait, stands there until the value is in memory, and
/// runs on; the list's bottom-of-pipe writes before the wait are done by
/// then, and other queues may be waiting for exactly those. So the
/// recording is cut here: the host list so far is closed and kept as a
/// part of its own ([`Part`]), the title's calls record into a new host
/// list from here on, and the wait stands before that one. A submission
/// then gives the queue the parts in order ([`detach_parts`]).
///
/// A wait before any work (the first call after a reset, or a wait right
/// after another) cuts nothing: it joins the waits before the current
/// host list.
///
/// The host list after a wait begins with no barrier: what another queue
/// wrote before the value, ordered on the console by the signal and the
/// wait alone, ran in an earlier `ExecuteCommandLists` call, whose
/// completion orders it (`crate::barriers`, the module header).
///
/// A bottom-of-pipe value write that a queue may wait for ends its host
/// list too ([`end_at_write`]), so that a waiter goes behind what was
/// recorded before the write and nothing after it.
fn cut(this: This, wait: ValueWait) {
    let compute = compute_of(this);
    cut_with(this, wait, crate::pix::forward_enabled(), move || fresh_list_of(compute));
}

fn cut_with(
    this: This,
    wait: ValueWait,
    forward_pix: bool,
    make_fresh: impl FnOnce() -> Option<Box<crate::host::HostList>>,
) {
    waited_at(&wait);
    if this.is_null() {
        return;
    }
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time and is not submitted while it records.
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    let Some(current) = list.host.as_ref() else {
        return;
    };
    crate::drawpairs::interrupt(current);
    if current.untouched() {
        list.gate.push(wait);
        return;
    }
    let Some(fresh) = make_fresh() else {
        // shortcut: without a new host list the wait stands before the part
        // it was recorded in.
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!("command lists: no host list for the part after a wait; the wait moves to the part's start (said once)"));
        list.gate.push(wait);
        return;
    };
    // The title's queries open here go on in the next part.
    crate::barriers::flush_work(current);
    let open = crate::query::hand_over(current);
    current.close();
    static CUTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if CUTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 4 {
        tracing::debug!(parts = list.earlier.len() + 2, "command lists: a list is cut at a wait for a memory value");
    }
    if let Some(done) = list.host.replace(fresh) {
        let waits = std::mem::replace(&mut list.gate, vec![wait]);
        list.earlier.push(Part { waits, host: done });
    }
    list.cut_units = CUT_REPLAY;
    // What the title set so far, on the new host list.
    if let Some(host) = list.host.as_ref() {
        list.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replay(host);
        crate::query::take_over(host, open);
        replay_open_pix_if(list, host, forward_pix);
    }
}

/// The memory value waits have named, as the 8-byte words they read: a
/// bottom-of-pipe value write into one of them ends its host list
/// ([`end_at_write`]). The title waits for values in slots it keeps for
/// the purpose and writes them every frame (its cross-queue fences), so a
/// slot is named by the first frame's waits; a write into a slot no wait
/// has named yet counts when its flight has run, later than its place,
/// never earlier.
static WAITED: std::sync::Mutex<Option<std::collections::HashSet<u64>>> = std::sync::Mutex::new(None);

/// Notes the memory `wait` reads ([`WAITED`]).
fn waited_at(wait: &ValueWait) {
    let (address, bytes) = wait.place();
    if address == 0 {
        return;
    }
    let mut waited = WAITED.lock().unwrap_or_else(|e| e.into_inner());
    let words = waited.get_or_insert_with(Default::default);
    for word in (address as u64 & !7..address as u64 + bytes as u64).step_by(8) {
        words.insert(word);
    }
}

/// Whether a value wait has named any of the `bytes` at `address`
/// ([`WAITED`]).
fn waited(address: u64, bytes: usize) -> bool {
    let waited = WAITED.lock().unwrap_or_else(|e| e.into_inner());
    let Some(words) = waited.as_ref() else {
        return false;
    };
    (address & !7..address + bytes as u64).step_by(8).any(|word| words.contains(&word))
}

/// A bottom-of-pipe value write into memory a value wait has named
/// ([`WAITED`]), recorded into list `this`: on the console it is made when
/// the work recorded before it in the queue has run, and a queue waiting
/// for it goes on from there, while the work recorded after it runs on.
/// So the host list so far takes the write as its last thing, is closed
/// and kept as a part of its own ([`Part`], with no wait before the part
/// after it), and the title's calls record into a new host list from here
/// on, which takes what the title set so far, as at a wait ([`cut`]). The
/// submission sends the lists in groups, a fence signal behind each list
/// that ends at such a write (`crate::host::Host::submit`), and a queue
/// waiting for the value goes behind that signal.
///
/// With nothing recorded since a part that ended at a write, and no wait
/// between, the write joins that part: nothing lies between the two
/// places. Without a new host list the write stays in the host list it was
/// recorded in and counts when that one has run (said once, counted).
fn end_at_write(this: This, address: u64, what: Written, bytes: usize) {
    let compute = compute_of(this);
    end_at_write_with(
        this,
        address,
        what,
        bytes,
        crate::pix::forward_enabled(),
        move || fresh_list_of(compute),
    );
}

fn end_at_write_with(
    this: This,
    address: u64,
    what: Written,
    bytes: usize,
    forward_pix: bool,
    make_fresh: impl FnOnce() -> Option<Box<crate::host::HostList>>,
) {
    use crate::queues::{WRITE_ENDED, WRITE_JOINED, WRITE_NO_LIST, write};
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time and is not submitted while it records.
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    let Some(current) = list.host.as_ref() else {
        return;
    };
    if list.gate.is_empty()
        && current.untouched()
        && let Some(last) = list.earlier.last()
        && last.host.ends_at_write()
    {
        defer_write_on(&last.host, address, what, bytes);
        write(WRITE_JOINED);
        return;
    }
    defer_write_on(current, address, what, bytes);
    let Some(fresh) = make_fresh() else {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(
                "command lists: no host list for the part after a bottom-of-pipe write; it counts when its list has run \
                 (said once)"
            )
        });
        write(WRITE_NO_LIST);
        return;
    };
    // The title's queries open here go on in the next part.
    crate::barriers::flush_work(current);
    let open = crate::query::hand_over(current);
    current.end_at_write();
    current.close();
    static ENDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if ENDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 4 {
        tracing::debug!(
            parts = list.earlier.len() + 2,
            address = format_args!("{address:#x}"),
            "command lists: a host list ends at a bottom-of-pipe write a queue may wait for"
        );
    }
    if let Some(done) = list.host.replace(fresh) {
        let waits = std::mem::take(&mut list.gate);
        list.earlier.push(Part { waits, host: done });
    }
    list.cut_units = CUT_REPLAY;
    // What the title set so far, on the new host list.
    if let Some(host) = list.host.as_ref() {
        list.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replay(host);
        crate::query::take_over(host, open);
        replay_open_pix_if(list, host, forward_pix);
    }
    write(WRITE_ENDED);
}

/// Whether title list `list` recorded a wait for a memory value: then a
/// submission gives it to its queue part by part ([`detach_parts`]).
fn waits_in(list: &List) -> bool {
    !list.gate.is_empty() || list.earlier.iter().any(|p| !p.waits.is_empty())
}

/// Whether list `this` recorded a wait for a memory value (with waits cut
/// into lists).
pub(crate) fn cut_list(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    settle(this);
    // SAFETY: one of our lists, closed and submitted: nothing records
    // into it.
    waits_in(unsafe { &*this.cast::<List>() })
}

/// What a queue is given for submitted lists that were cut at their waits:
/// the waits it stands at, the host lists it runs once they are met, and
/// the order those run in.
pub(crate) type Parts = Vec<(Vec<ValueWait>, Vec<Detached>, Vec<usize>)>;

// Linear lookup wins for small wait-cut batches; index only large ones.
// The indexed lookup pays for a hash table allocation and hashing each probe.
// Submission benchmarks show linear lookup is faster through 128 lists, while
// indexed lookup wins from 192 lists onward.
const SEEN_INDEX_THRESHOLD: usize = 192;

fn seen_index<T>(
    seen: &[(This, T)],
    by_list: Option<&std::collections::HashMap<This, usize>>,
    this: This,
) -> Option<usize> {
    match by_list {
        Some(by_list) => by_list.get(&this).copied(),
        None => seen.iter().position(|(t, _)| *t == this),
    }
}

/// Takes the host sides of the submitted `lists`, part by part ([`cut`]),
/// and leaves each list a closed host list for its next reset, as
/// [`detach`] does. What comes back is in the order the queue runs it: a
/// new entry starts at every part that has waits; host lists without
/// waits join the entry before them. The list's upload memory and draw
/// state (its dynamic descriptor slots) go with its last part, which runs
/// last.
/// shortcut: a list the submission names a second time runs again only if
/// it has no wait and its host lists are in the entry being filled;
/// otherwise the second naming is dropped (logged once).
pub(crate) fn detach_parts(lists: &[This]) -> Parts {
    for &this in lists {
        settle(this);
    }
    let mut parts: Parts = vec![(Vec::new(), Vec::new(), Vec::new())];
    // The lists taken: where its host lists are (entry, places), or none
    // for a list with a wait.
    let mut seen: Vec<(This, Option<(usize, Vec<usize>)>)> = Vec::new();
    let mut seen_by_list = (lists.len() >= SEEN_INDEX_THRESHOLD)
        .then(|| std::collections::HashMap::with_capacity(lists.len()));
    for &this in lists {
        if this.is_null() {
            continue;
        }
        if let Some(index) = seen_index(&seen, seen_by_list.as_ref(), this) {
            let (_, at) = &seen[index];
            match at {
                Some((entry, places)) if entry + 1 == parts.len() => parts[*entry].2.extend_from_slice(places),
                _ => {
                    static ONCE: std::sync::Once = std::sync::Once::new();
                    ONCE.call_once(|| {
                        tracing::warn!(
                            "command lists: a list named twice by a submission that waits for memory values runs once \
                             (said once)"
                        )
                    });
                }
            }
            continue;
        }
        let Some(fresh) = spare_list_of(compute_of(this)) else {
            continue;
        };
        // SAFETY: one of our lists, closed and submitted: nothing records
        // into it until the title resets it.
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        let Some(host) = list.host.replace(fresh) else {
            continue;
        };
        taking(list, list.earlier.first().map_or(&*host, |part| &*part.host));
        let earlier = std::mem::take(&mut list.earlier);
        let gate = std::mem::take(&mut list.gate);
        list.cut_units = 0;
        let uploads = std::mem::take(&mut *list.uploads.lock().unwrap_or_else(|e| e.into_inner()));
        let spare = spare_state();
        let state = std::mem::replace(
            &mut *crate::lockzone::lock_zone!(&list.state, "wait: list state", "hold: list state"),
            spare,
        );
        let single = gate.is_empty() && earlier.iter().all(|part| part.waits.is_empty());
        let mut pieces: Vec<(Vec<ValueWait>, Detached)> = earlier
            .into_iter()
            .map(|part| {
                (
                    part.waits,
                    Detached {
                        host: part.host,
                        _uploads: Vec::new(),
                        _state: None,
                    },
                )
            })
            .collect();
        pieces.push((
            gate,
            Detached {
                host,
                _uploads: uploads,
                _state: Some(state),
            },
        ));
        let mut places = Vec::new();
        for (waits, detached) in pieces {
            if !waits.is_empty() {
                parts.push((waits, Vec::new(), Vec::new()));
            }
            let entry = parts.len() - 1;
            let (_, taken, order) = &mut parts[entry];
            let place = taken.len();
            order.push(place);
            taken.push(detached);
            places.push(place);
        }
        seen.push((this, single.then(|| (parts.len() - 1, places))));
        if let Some(by_list) = &mut seen_by_list {
            by_list.insert(this, seen.len() - 1);
        }
    }
    // (The first entry is empty if the first list begins with a wait.)
    parts.retain(|(_, taken, _)| !taken.is_empty());
    parts
}

/// A submission takes `host`, the first host list of title list `list`:
/// it is told what the title's list holds that the host lists do not show
/// ([`crate::host::Repeat`]). A list submitted again with no reset since
/// (the title's setup lists, recorded once) has a host side given back by
/// then, holding nothing (it is not run): what its first submission ran is
/// not run again, but its pipeline syncs are ([`crate::host::Host`]'s
/// submission).
fn taking(list: &List, host: &crate::host::HostList) {
    use std::sync::atomic::Ordering::Relaxed;
    let again = list.taken.swap(true, Relaxed);
    if !again {
        list.worked.store(!host.untouched(), Relaxed);
        // (Must not happen: `let_go_of_replaced_pools`. What it drew is missing.)
        if crate::perf_flags::alias_lists_let_go() && host.released() {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::warn!(
                    "command lists: the title submits a recording that had let go of a replaced alias pool; it is \
                     not run (said once; XIAOHU_ALIAS_LISTS_LET_GO)"
                )
            });
        }
    }
    host.mark(crate::host::Repeat {
        syncs: list.syncs.load(Relaxed) > 0,
        again,
        worked: again && list.worked.load(Relaxed),
    });
}

/// Batch-pops up to `need_direct` direct and `need_compute` compute idle host
/// lists under a single [`IDLE`] lock acquisition, filling any shortfall
/// outside the lock.
fn take_spare_lists_batch(
    need_direct: usize,
    need_compute: usize,
    direct_out: &mut Vec<Box<crate::host::HostList>>,
    compute_out: &mut Vec<Box<crate::host::HostList>>,
) {
    if crate::perf_flags::thin_pool_split() {
        IDLE_SPLIT.pop_batch_into(false, need_direct, direct_out, |s| s.0);
        IDLE_SPLIT.pop_batch_into(true, need_compute, compute_out, |s| s.0);
    } else {
        let mut idle = crate::lockzone::lock_zone!(&IDLE, "wait: IDLE", "hold: IDLE");
        for _ in 0..need_direct {
            let Some(list) = idle.pop(false) else { break };
            direct_out.push(list);
        }
        for _ in 0..need_compute {
            let Some(list) = idle.pop(true) else { break };
            compute_out.push(list);
        }
    }
    let miss_direct = need_direct - direct_out.len();
    let miss_compute = need_compute - compute_out.len();
    if (miss_direct > 0 || miss_compute > 0)
        && let Some(h) = crate::host::host()
    {
        for _ in 0..miss_direct {
            let Ok(mut list) = h.new_list_of(false, false) else { break };
            list.mark_title();
            direct_out.push(Box::new(list));
        }
        for _ in 0..miss_compute {
            let Ok(mut list) = h.new_list_of(false, true) else { break };
            list.mark_title();
            compute_out.push(Box::new(list));
        }
    }
}

/// Batch-pops up to `count` cleared draw states under a single [`SPARE_STATES`]
/// lock acquisition, filling any shortfall with fresh states outside the lock.
fn take_spare_states_batch(count: usize, out: &mut Vec<Box<crate::draw::State>>) {
    {
        let mut spare = crate::lockzone::lock_zone!(&SPARE_STATES, "wait: SPARE_STATES", "hold: SPARE_STATES");
        spare.drain_up_to(count, out);
    }
    while out.len() < count {
        out.push(Box::default());
    }
}

/// Thread-local reusable scratch buffers for [`detach`] batch pops so
/// multi-list submissions do zero temporary heap allocations.
#[derive(Default)]
struct DetachScratch {
    direct: Vec<Box<crate::host::HostList>>,
    compute: Vec<Box<crate::host::HostList>>,
    states: Vec<Box<crate::draw::State>>,
    seen: Vec<(This, std::ops::Range<usize>)>,
}

thread_local! {
    static DETACH_SCRATCH: std::cell::Cell<DetachScratch> = const {
        std::cell::Cell::new(DetachScratch {
            direct: Vec::new(),
            compute: Vec::new(),
            states: Vec::new(),
            seen: Vec::new(),
        })
    };
}

/// Takes the host sides of submitted lists without waits for memory values
/// (each once, however often the submission names it) and leaves each list
/// a closed host list for its next reset ([`spare_list_of`]): what was taken,
/// and which of them run in what order. A list cut at its bottom-of-pipe
/// writes ([`end_at_write`]) gives its parts in order, its upload memory and
/// draw state going with the last.
pub(crate) fn detach(lists: &[This]) -> (Vec<Detached>, Vec<usize>) {
    if lists.is_empty() {
        return (Vec::new(), Vec::new());
    }
    for &this in lists {
        settle(this);
    }
    if crate::perf_flags::list_detach_fast() {
        if crate::perf_flags::list_detach_batch() {
            let unlocked = crate::perf_flags::list_state_unlocked();
            // Single-list submission fast path: no duplicate table, no batch scratch.
            if lists.len() == 1 {
                let this = lists[0];
                if this.is_null() {
                    return (Vec::new(), Vec::new());
                }
                // SAFETY: one of our lists, closed and submitted: nothing records
                // into it until the title resets it.
                let list = unsafe { &mut *this.cast_mut().cast::<List>() };
                if list.host.is_none() {
                    return (Vec::new(), Vec::new());
                }
                let compute = list
                    .host
                    .as_ref()
                    .map_or_else(|| crate::queues::compute_list(list.kind), |h| h.is_compute());
                let Some(fresh) = spare_list_of(compute) else {
                    return (Vec::new(), Vec::new());
                };
                let Some(host) = list.host.replace(fresh) else {
                    return (Vec::new(), Vec::new());
                };
                taking(list, list.earlier.first().map_or(&*host, |part| &*part.host));
                let earlier = std::mem::take(&mut list.earlier);
                list.cut_units = 0;
                let uploads = if unlocked {
                    std::mem::take(list.uploads.get_mut().unwrap_or_else(|e| e.into_inner()))
                } else {
                    std::mem::take(&mut *list.uploads.lock().unwrap_or_else(|e| e.into_inner()))
                };
                let spare = spare_state();
                let state = if unlocked {
                    std::mem::replace(list.state.get_mut().unwrap_or_else(|e| e.into_inner()), spare)
                } else {
                    std::mem::replace(
                        &mut *crate::lockzone::lock_zone!(&list.state, "wait: list state", "hold: list state"),
                        spare,
                    )
                };
                let total = earlier.len() + 1;
                let mut taken = Vec::with_capacity(total);
                for part in earlier {
                    taken.push(Detached {
                        host: part.host,
                        _uploads: Vec::new(),
                        _state: None,
                    });
                }
                taken.push(Detached {
                    host,
                    _uploads: uploads,
                    _state: Some(state),
                });
                let order: Vec<usize> = (0..total).collect();
                return (taken, order);
            }

            // Multi-list batch path: count unique valid lists once, acquire IDLE and
            // SPARE_STATES once for the entire submission, and reuse TLS scratch.
            let mut scratch = DETACH_SCRATCH.with(std::cell::Cell::take);
            scratch.direct.clear();
            scratch.compute.clear();
            scratch.states.clear();
            scratch.seen.clear();

            let mut need_direct = 0usize;
            let mut need_compute = 0usize;
            for (idx, &this) in lists.iter().enumerate() {
                if this.is_null() || lists[..idx].contains(&this) {
                    continue;
                }
                // SAFETY: one of our lists, closed and submitted.
                let list = unsafe { &*this.cast::<List>() };
                if list.host.is_none() {
                    continue;
                }
                if list
                    .host
                    .as_ref()
                    .map_or_else(|| crate::queues::compute_list(list.kind), |h| h.is_compute())
                {
                    need_compute += 1;
                } else {
                    need_direct += 1;
                }
            }
            if need_direct + need_compute == 0 {
                DETACH_SCRATCH.with(|c| c.set(scratch));
                return (Vec::new(), Vec::new());
            }
            take_spare_lists_batch(need_direct, need_compute, &mut scratch.direct, &mut scratch.compute);
            let have_lists = scratch.direct.len() + scratch.compute.len();
            if have_lists > 0 {
                take_spare_states_batch(have_lists, &mut scratch.states);
            }

            let mut taken: Vec<Detached> = Vec::with_capacity(have_lists);
            let mut order: Vec<usize> = Vec::with_capacity(lists.len());
            for &this in lists {
                if this.is_null() {
                    continue;
                }
                if let Some((_, range)) = scratch.seen.iter().find(|(t, _)| *t == this) {
                    order.extend(range.clone());
                    continue;
                }
                // SAFETY: one of our lists, closed and submitted: nothing records
                // into it until the title resets it.
                let list = unsafe { &mut *this.cast_mut().cast::<List>() };
                if list.host.is_none() {
                    continue;
                }
                let compute = list
                    .host
                    .as_ref()
                    .map_or_else(|| crate::queues::compute_list(list.kind), |h| h.is_compute());
                let Some(fresh) = (if compute {
                    scratch.compute.pop()
                } else {
                    scratch.direct.pop()
                }) else {
                    continue;
                };
                let Some(host) = list.host.replace(fresh) else {
                    continue;
                };
                taking(list, list.earlier.first().map_or(&*host, |part| &*part.host));
                let earlier = std::mem::take(&mut list.earlier);
                list.cut_units = 0;
                let uploads = if unlocked {
                    std::mem::take(list.uploads.get_mut().unwrap_or_else(|e| e.into_inner()))
                } else {
                    std::mem::take(&mut *list.uploads.lock().unwrap_or_else(|e| e.into_inner()))
                };
                let spare = scratch.states.pop().unwrap_or_default();
                let state = if unlocked {
                    std::mem::replace(list.state.get_mut().unwrap_or_else(|e| e.into_inner()), spare)
                } else {
                    std::mem::replace(
                        &mut *crate::lockzone::lock_zone!(&list.state, "wait: list state", "hold: list state"),
                        spare,
                    )
                };
                let start = taken.len();
                if !earlier.is_empty() {
                    taken.reserve(earlier.len() + 1);
                    order.reserve(earlier.len() + 1);
                    for part in earlier {
                        taken.push(Detached {
                            host: part.host,
                            _uploads: Vec::new(),
                            _state: None,
                        });
                    }
                }
                taken.push(Detached {
                    host,
                    _uploads: uploads,
                    _state: Some(state),
                });
                let end = taken.len();
                order.extend(start..end);
                scratch.seen.push((this, start..end));
            }
            scratch.direct.clear();
            scratch.compute.clear();
            scratch.states.clear();
            scratch.seen.clear();
            if scratch.direct.capacity() <= 256
                && scratch.compute.capacity() <= 256
                && scratch.states.capacity() <= 256
                && scratch.seen.capacity() <= 256
            {
                DETACH_SCRATCH.with(|c| c.set(scratch));
            }
            return (taken, order);
        }
        let mut taken: Vec<Detached> = Vec::with_capacity(lists.len());
        let mut order: Vec<usize> = Vec::with_capacity(lists.len());
        // Single-list submissions need no duplicate tracking table at all.
        let mut seen: Vec<(This, std::ops::Range<usize>)> = if lists.len() > 1 {
            Vec::with_capacity(lists.len())
        } else {
            Vec::new()
        };
        for &this in lists {
            if this.is_null() {
                continue;
            }
            if lists.len() > 1
                && let Some((_, range)) = seen.iter().find(|(t, _)| *t == this)
            {
                order.extend(range.clone());
                continue;
            }
            let Some(fresh) = spare_list_of(compute_of(this)) else {
                continue;
            };
            // SAFETY: one of our lists, closed and submitted: nothing records
            // into it until the title resets it.
            let list = unsafe { &mut *this.cast_mut().cast::<List>() };
            let Some(host) = list.host.replace(fresh) else {
                continue;
            };
            taking(list, list.earlier.first().map_or(&*host, |part| &*part.host));
            let earlier = std::mem::take(&mut list.earlier);
            list.cut_units = 0;
            let uploads = if crate::perf_flags::list_state_unlocked() {
                std::mem::take(list.uploads.get_mut().unwrap_or_else(|e| e.into_inner()))
            } else {
                std::mem::take(&mut *list.uploads.lock().unwrap_or_else(|e| e.into_inner()))
            };
            let spare = spare_state();
            let state = if crate::perf_flags::list_state_unlocked() {
                std::mem::replace(list.state.get_mut().unwrap_or_else(|e| e.into_inner()), spare)
            } else {
                std::mem::replace(
                    &mut *crate::lockzone::lock_zone!(&list.state, "wait: list state", "hold: list state"),
                    spare,
                )
            };
            let start = taken.len();
            if !earlier.is_empty() {
                taken.reserve(earlier.len() + 1);
                order.reserve(earlier.len() + 1);
                for part in earlier {
                    taken.push(Detached {
                        host: part.host,
                        _uploads: Vec::new(),
                        _state: None,
                    });
                }
            }
            taken.push(Detached {
                host,
                _uploads: uploads,
                _state: Some(state),
            });
            let end = taken.len();
            order.extend(start..end);
            if lists.len() > 1 {
                seen.push((this, start..end));
            }
        }
        return (taken, order);
    }
    take_in_order(lists, |this, taken| {
        let Some(fresh) = spare_list_of(compute_of(this)) else {
            return;
        };
        // SAFETY: one of our lists, closed and submitted: nothing records
        // into it until the title resets it.
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        let Some(host) = list.host.replace(fresh) else {
            return;
        };
        taking(list, list.earlier.first().map_or(&*host, |part| &*part.host));
        let earlier = std::mem::take(&mut list.earlier);
        list.cut_units = 0;
        let uploads = std::mem::take(&mut *list.uploads.lock().unwrap_or_else(|e| e.into_inner()));
        let spare = spare_state();
        let state = std::mem::replace(
            &mut *crate::lockzone::lock_zone!(&list.state, "wait: list state", "hold: list state"),
            spare,
        );
        taken.extend(earlier.into_iter().map(|part| Detached {
            host: part.host,
            _uploads: Vec::new(),
            _state: None,
        }));
        taken.push(Detached {
            host,
            _uploads: uploads,
            _state: Some(state),
        });
    })
}

/// What `take` adds for each of `lists`, and the order it runs in: `take`
/// is asked once per list, however often the list is named, and adds the
/// list's parts one after another; each naming runs all of them. Null lists
/// are left out, and one `take` added nothing for is asked again where it is
/// named again.
fn take_in_order<T>(lists: &[This], mut take: impl FnMut(This, &mut Vec<T>)) -> (Vec<T>, Vec<usize>) {
    let mut taken: Vec<T> = Vec::with_capacity(lists.len());
    let mut order = Vec::with_capacity(lists.len());
    // The lists taken: where in `taken` their parts begin, and how many.
    let mut seen: Vec<(This, usize, usize)> = Vec::with_capacity(lists.len());
    for &this in lists {
        if this.is_null() {
            continue;
        }
        if let Some(&(_, start, len)) = seen.iter().find(|(t, ..)| *t == this) {
            order.extend(start..start + len);
            continue;
        }
        let start = taken.len();
        take(this, &mut taken);
        let len = taken.len() - start;
        if len > 0 {
            order.extend(start..start + len);
            seen.push((this, start, len));
        }
    }
    (taken, order)
}

#[cfg(test)]
mod take_in_order_tests {
    use super::{This, take_in_order};

    /// A title list's address (never read).
    fn list(n: usize) -> This {
        (n * 0x1000) as This
    }

    /// The parts of list `n` as `n * 10 + part`, `parts[n]` of them.
    fn run(named: &[usize], parts: &[usize]) -> (Vec<usize>, Vec<usize>, Vec<usize>) {
        let lists: Vec<This> = named.iter().map(|&n| list(n)).collect();
        let mut asked = Vec::new();
        let (taken, order) = take_in_order(&lists, |this, taken: &mut Vec<usize>| {
            let n = this as usize / 0x1000;
            asked.push(n);
            taken.extend((0..parts[n]).map(|part| n * 10 + part));
        });
        (taken, order, asked)
    }

    #[test]
    fn a_list_named_twice_is_taken_once_and_runs_twice() {
        let (taken, order, asked) = run(&[1, 2, 1], &[0, 1, 1]);
        assert_eq!(asked, [1, 2]);
        assert_eq!(taken, [10, 20]);
        assert_eq!(order, [0, 1, 0]);
    }

    #[test]
    fn a_cut_list_named_twice_runs_all_its_parts_in_order_each_time() {
        // List 2 is three parts, between and behind lists of one and two.
        let (taken, order, asked) = run(&[1, 2, 3, 2, 3], &[0, 1, 3, 2]);
        assert_eq!(asked, [1, 2, 3]);
        assert_eq!(taken, [10, 20, 21, 22, 30, 31]);
        assert_eq!(order, [0, 1, 2, 3, 4, 5, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn null_lists_are_left_out() {
        let (taken, order, asked) = run(&[0, 2, 0, 1], &[9, 1, 1]);
        assert_eq!(asked, [2, 1], "a null list is never asked for");
        assert_eq!(taken, [20, 10]);
        assert_eq!(order, [0, 1]);
        assert_eq!(run(&[0, 0], &[9]), (vec![], vec![], vec![]));
        assert_eq!(run(&[], &[]), (vec![], vec![], vec![]));
    }

    #[test]
    fn a_list_with_no_spare_for_it_is_left_out_and_asked_again() {
        // No spare host list at the first ask of list 1; there is one later.
        let mut spares = [false, true, true].into_iter();
        let (taken, order) = take_in_order(&[list(1), list(2), list(1), list(1)], |this, taken: &mut Vec<usize>| {
            if spares.next().expect("asked once more than there are lists to take") {
                taken.push(this as usize / 0x1000);
            }
        });
        assert_eq!(taken, [2, 1]);
        assert_eq!(order, [0, 1, 1]);
    }
}

#[cfg(test)]
mod seen_index_tests {
    use super::{This, seen_index};
    use std::{collections::HashMap, hint::black_box, time::Instant};

    fn list(n: usize) -> This {
        (n * 0x1000) as This
    }

    #[test]
    fn linear_and_indexed_paths_find_the_same_first_occurrence() {
        let seen = [(list(1), ()), (list(2), ()), (list(3), ())];
        let indexed = HashMap::from([(list(1), 0), (list(2), 1), (list(3), 2)]);
        for this in [list(1), list(2), list(4)] {
            assert_eq!(
                seen_index(&seen, None, this),
                seen_index(&seen, Some(&indexed), this)
            );
        }
    }

    /// Run with `cargo test --release --locked --offline -p xiaohu-gpu --lib list::seen_index_tests::benchmark_seen_index -- --ignored --nocapture --test-threads=1`.
    #[test]
    #[ignore = "microbenchmark: compares linear duplicate lookup with an indexed lookup"]
    fn benchmark_seen_index() {
        fn linear(lists: &[This]) -> usize {
            let mut seen = Vec::new();
            for &this in lists {
                if seen_index(&seen, None, this).is_none() {
                    seen.push((this, ()));
                }
            }
            black_box(seen.len())
        }

        fn indexed(lists: &[This]) -> usize {
            let mut seen = Vec::new();
            let mut by_list = HashMap::with_capacity(lists.len());
            for &this in lists {
                if seen_index(&seen, Some(&by_list), this).is_none() {
                    let index = seen.len();
                    seen.push((this, ()));
                    by_list.insert(this, index);
                }
            }
            black_box(seen.len())
        }

        fn measure(mut run: impl FnMut(), rounds: usize) -> f64 {
            for _ in 0..100 {
                run();
            }
            let start = Instant::now();
            for _ in 0..rounds {
                run();
            }
            start.elapsed().as_secs_f64() * 1_000.0
        }

        println!("lists,shape,linear_ms,indexed_ms,rounds");
        for count in [64usize, 128, 256, 512] {
            for duplicates in [false, true] {
                let mut lists: Vec<_> = (1..=count).map(list).collect();
                if duplicates {
                    lists.extend((1..=count).step_by(2).map(list));
                }
                let rounds = (2_000_000 / lists.len()).clamp(2_000, 100_000);
                let linear_ms = measure(|| { black_box(linear(black_box(&lists))); }, rounds);
                let indexed_ms = measure(|| { black_box(indexed(black_box(&lists))); }, rounds);
                println!(
                    "{},{},{linear_ms:.3},{indexed_ms:.3},{rounds}",
                    lists.len(),
                    if duplicates { "duplicates" } else { "unique" }
                );
            }
        }
    }
}

pub(crate) extern "system" fn create_allocator(
    _: This,
    kind: u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    let allocator = Box::new(Allocator {
        object: Object::new(&ALLOCATOR_FUNCTIONS),
        kind,
    });
    object::hand_out(ALLOCATOR, allocator, iid, &ALLOCATOR_IIDS, out)
}

/// Lists start open, as in D3D12.
pub(crate) extern "system" fn create_list(
    _: This,
    _nodes: u32,
    kind: u32,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    new_list(kind, allocator, pipeline, iid, out)
}

/// The console's list creation: type, flags, node mask and barrier batch
/// size in a description.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct ListDesc {
    kind: u32,
    flags: u32,
    nodes: u32,
    barrier_batch: u32,
}

pub(crate) extern "system" fn create_list_x(
    _: This,
    desc: *const ListDesc,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(?desc, "command lists: console command list made");
    new_list(desc.kind, allocator, pipeline, iid, out)
}

/// `pipeline` is the list's initial pipeline (null: none), bound until the
/// title sets another, as after a reset.
fn new_list(
    kind: u32,
    allocator: This,
    pipeline: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    tracing::debug!(kind, "command lists: made");
    let native_compute = thin::native_compute(kind);
    let list = Box::new(List {
        object: Object::new(camera_or_normal_table(crate::device::newer())),
        kind,
        put: [0; 5],
        reserved: [0; 64],
        graphics_root_headers: [0; 128],
        compute_root_headers: [0; 128],
        pipeline_shadow: [0; 8],
        newer: [0; 256],
        uploads: Default::default(),
        host: if native_compute {
            None
        } else if let Some(host) = keep_command_memory()
            .then(|| idle_list(crate::queues::compute_list(kind)))
            .flatten()
        {
            // Lists given up come back to the idle ones ([`give_up`]): without this, a title
            // that makes and drops lists would add one to them each time.
            host.open();
            Some(host)
        } else {
            crate::host::host().and_then(|h| match h.new_list_of(true, crate::queues::compute_list(kind)) {
                Ok(mut list) => {
                    list.mark_title();
                    Some(Box::new(list))
                }
                Err(e) => {
                    tracing::warn!(error = %e, "command lists: no host command list");
                    None
                }
            })
        },
        state: {
            let mut state = Box::new(crate::draw::State::default());
            state.set_list_kind(kind);
            state.set_pipeline(pipeline);
            std::sync::Mutex::new(state)
        },
        earlier: Vec::new(),
        gate: Vec::new(),
        taken: std::sync::atomic::AtomicBool::new(false),
        worked: std::sync::atomic::AtomicBool::new(false),
        syncs: std::sync::atomic::AtomicU32::new(0),
        reset_at: std::sync::atomic::AtomicU64::new(0),
        turn: Turn::default(),
        open_events: std::sync::Mutex::new(OpenEvents::default()),
        cut_units: 0,
        row: Default::default(),
        lane: Default::default(),
        lane_back: None,
        beside_last: false,
        thin: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
    });
    if thin::on() || native_compute {
        thin::ACTIVE.store(true, std::sync::atomic::Ordering::Release);
        // Calls are written down from here on; the list is open, as after
        // a reset, and its table is the one that writes them.
        let mut list = list;
        list.object = Object::new(thin::table_for(crate::device::newer()));
        let this: This = std::ptr::from_ref::<List>(&list).cast();
        let front = Box::into_raw(thin::Front::new());
        *list.thin.get_mut() = front;
        // SAFETY: just made; the list's heap place does not move when it is
        // handed out.
        if native_compute {
            unsafe { (*front).begin_native_compute(this, pipeline) };
        } else if thin::chosen_here() {
            unsafe { (*front).begin(this) };
        }
        return object::hand_out(LIST, list, iid, &LIST_IIDS, out);
    }
    if crate::perf_flags::alias_lists_let_go() {
        // The list's heap place does not move when it is handed out.
        MADE.lock().unwrap_or_else(|e| e.into_inner()).insert(std::ptr::from_ref::<List>(&list) as usize);
    }
    object::hand_out(LIST, list, iid, &LIST_IIDS, out)
}

extern "system" fn allocator_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &ALLOCATOR_IIDS).then_some(this);
    object::answer(ALLOCATOR, iid, found, out)
}
extern "system" fn allocator_release(this: This) -> u32 {
    object::release_boxed::<Allocator>(this)
}
/// Nothing is recorded, so there is nothing to free.
extern "system" fn allocator_reset(_: This) -> HRESULT {
    S_OK
}

extern "system" fn list_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    object::answer(LIST, iid, object::is(iid, &LIST_IIDS).then_some(this), out)
}
extern "system" fn list_release(this: This) -> u32 {
    object::release_boxed::<List>(this)
}
extern "system" fn list_type(this: This) -> u32 {
    // SAFETY: `this` is one of our lists.
    unsafe { (*this.cast::<List>()).kind }
}
extern "system" fn close(this: This) -> HRESULT {
    let _zone = xiaohu_tracy::zone!("list: close");
    taken_back(&[this]);
    if crate::lanes::on() {
        lane_leave_now(this, None);
    }
    if let Some(host) = host_list(this) {
        crate::descriptor::host::clear_list_memo(std::ptr::from_ref(host) as usize);
        host.close();
    }
    if crate::perf_flags::alias_lists_let_go() && !this.is_null() {
        // SAFETY: the title passes one of our lists. Nothing below touches it.
        let list = unsafe { &*this.cast::<List>() };
        if list.thin.load(std::sync::atomic::Ordering::Acquire).is_null() {
            list.turn.stands();
        }
    }
    S_OK
}

/// Whose a title list is, between its close and its submission or next reset
/// (`XIAOHU_ALIAS_LISTS_LET_GO`; always the title's with the switch off). The
/// title gives a list to one thread at a time, so its calls take no lock; a
/// thread of ours that is not in a call on the list may touch it only while
/// it stands closed, and a call that comes meanwhile waits.
#[derive(Default)]
struct Turn(std::sync::atomic::AtomicU8);

impl Turn {
    /// In a call of the title's, being recorded, or submitted.
    const TITLES: u8 = 0;
    /// Closed, not submitted and not reset since.
    const STANDS: u8 = 1;
    /// [`Turn::let_go`] is at it.
    const OURS: u8 = 2;

    /// The title closed the list: its last touch of it in that call.
    fn stands(&self) {
        // Release: whoever finds it standing sees the recording whole.
        self.0.store(Self::STANDS, std::sync::atomic::Ordering::Release);
    }

    /// The title has the list again, once nothing of ours is at it.
    fn take(&self) {
        use std::sync::atomic::Ordering::Acquire;
        // Acquire: pairs with the Release at the end of `let_go`.
        while self.0.load(Acquire) != Self::TITLES {
            if self.0.compare_exchange(Self::STANDS, Self::TITLES, Acquire, Acquire).is_ok() {
                return;
            }
            std::thread::yield_now();
        }
    }

    /// `f`, if the list stands closed, with the title kept out of it: whether
    /// it emptied the list, which then does not stand any more.
    fn let_go(&self, f: impl FnOnce() -> bool) -> bool {
        use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
        /// Gives the list back, on unwind too.
        struct Back<'a>(&'a std::sync::atomic::AtomicU8, u8);
        impl Drop for Back<'_> {
            fn drop(&mut self) {
                self.0.store(self.1, Release);
            }
        }
        if self.0.compare_exchange(Self::STANDS, Self::OURS, Acquire, Relaxed).is_err() {
            return false;
        }
        let mut back = Back(&self.0, Self::TITLES);
        let emptied = f();
        if !emptied {
            back.1 = Self::STANDS;
        }
        emptied
    }
}

/// The title's lists, by address, with `XIAOHU_ALIAS_LISTS_LET_GO` on: put in
/// before the title has one, taken out first thing at its end ([`List`]'s
/// `Drop`), so an address in here is a list that lives while this is locked.
/// Taken with no other lock of ours held.
static MADE: std::sync::Mutex<std::collections::BTreeSet<usize>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

/// The title is about to reset, close or submit `lists` ([`Turn::take`]).
#[inline]
pub(crate) fn taken_back(lists: &[This]) {
    if !crate::perf_flags::alias_lists_let_go() {
        return;
    }
    for &this in lists {
        // SAFETY: the title passes our lists (null is tolerated).
        if let Some(list) = unsafe { this.cast::<List>().as_ref() } {
            list.turn.take();
        }
    }
}

/// Lists the title recorded and never submitted hold every texture they name
/// until it resets them, which may be minutes later: it takes the list it gave
/// back last. After a change of the upscaler's scale such lists keep the
/// memory of the alias pool the title replaced. Here those that name a texture
/// of a layout `crate::poolheap::lists_due` tells of, and have stood
/// [`UNSENT_FRAMES`], let go of what they hold, as at the end of a submission.
///
/// The title cannot submit such a list any more: it has released every object
/// of that layout, and a list may run only while what it names lives (on the
/// console it would write into memory given out again; here into heaps evicted
/// by then). One it submits all the same has a host list given back, which is
/// not run ([`crate::host::HostList::released`]).
///
/// Called by a submission before it takes any lock.
pub(crate) fn let_go_of_replaced_pools() {
    let Some(pools) = crate::poolheap::lists_due() else { return };
    let now = crate::frame::current().max(1);
    let (mut lists, mut textures) = (0usize, 0usize);
    {
        let made = MADE.lock().unwrap_or_else(|e| e.into_inner());
        for &at in made.iter() {
            // SAFETY: in `MADE`, which is locked: the list lives.
            let list = unsafe { &*(at as *const List) };
            list.turn.let_go(|| {
                let Some(held) = let_go(list, &pools, now) else { return false };
                lists += 1;
                textures += held;
                true
            });
        }
    }
    if lists != 0 {
        tracing::info!(
            "command lists: recordings never submitted let go of alias pools the title replaced: {lists} lists, \
             {textures} textures (XIAOHU_ALIAS_LISTS_LET_GO)"
        );
    }
}

/// `list`, which stands closed ([`Turn::let_go`]), lets go of its recording if
/// that has stood long unsubmitted and names a texture of the layouts `pools`:
/// how many textures it held.
fn let_go(list: &List, pools: &[u64], now: u64) -> Option<usize> {
    use std::sync::atomic::Ordering::Relaxed;
    unsent_for(list.reset_at.load(Relaxed), list.taken.load(Relaxed), now)?;
    let hosts = || list.earlier.iter().map(|part| &*part.host).chain(list.host.as_deref());
    if !hosts().any(|host| host.names_pool(pools)) {
        return None;
    }
    let textures: usize = hosts().map(crate::host::HostList::textures_named).sum();
    crate::dlssfg::discard_recording(std::ptr::from_ref(list).cast());
    // The memory it handed out to the title stays: another list may read it.
    list.state.lock().unwrap_or_else(|e| e.into_inner()).tables_done();
    for host in hosts() {
        host.release();
    }
    Some(textures)
}

#[cfg(test)]
mod turn_tests {
    use super::Turn;

    #[test]
    fn only_a_list_that_stands_closed_is_let_go_of_and_once() {
        let turn = Turn::default();
        assert!(!turn.let_go(|| unreachable!("being recorded")));
        turn.stands();
        assert!(!turn.let_go(|| false), "looked at, and left as it was");
        assert!(turn.let_go(|| true));
        assert!(!turn.let_go(|| unreachable!("emptied already")));
        turn.stands();
        turn.take();
        assert!(!turn.let_go(|| unreachable!("submitted or reset")));
        turn.take();
    }

    #[test]
    fn the_title_waits_for_a_list_being_let_go_of() {
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        let (turn, inside, done) = (Turn::default(), AtomicBool::new(false), AtomicBool::new(false));
        turn.stands();
        std::thread::scope(|s| {
            s.spawn(|| {
                assert!(turn.let_go(|| {
                    inside.store(true, SeqCst);
                    std::thread::sleep(std::time::Duration::from_millis(30));
                    done.store(true, SeqCst);
                    true
                }));
            });
            while !inside.load(SeqCst) {
                std::thread::yield_now();
            }
            turn.take();
            assert!(done.load(SeqCst), "not before it is done");
        });
    }

    #[test]
    fn a_panic_while_it_is_let_go_of_gives_the_list_back() {
        let turn = Turn::default();
        turn.stands();
        let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| turn.let_go(|| panic!("in a test"))));
        assert!(run.is_err());
        turn.take();
    }
}
extern "system" fn reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    reset_inner(this, pipeline)
}

/// Frames a recording may wait for its submission before its end without one
/// is told ([`recording_ends`]).
const UNSENT_FRAMES: u64 = 120;

/// How long a recording begun at frame `begun` (0: none was) stood without a
/// submission, at its end in frame `now`: none if it was submitted (`sent`)
/// or did not stand long.
fn unsent_for(begun: u64, sent: bool, now: u64) -> Option<u64> {
    (begun != 0 && !sent).then(|| now.saturating_sub(begun)).filter(|&frames| frames >= UNSENT_FRAMES)
}

/// The title resets `list`: told (64 times at most) if the recording that
/// ends stood long with no submission. Until now it held every texture it
/// names, and with them the heap of an alias pool the title has replaced
/// (`crate::poolheap`).
fn recording_ends(list: &List) {
    use std::sync::atomic::Ordering::Relaxed;
    static TOLD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let now = crate::frame::current().max(1);
    let begun = list.reset_at.swap(now, Relaxed);
    let Some(frames) = unsent_for(begun, list.taken.load(Relaxed), now) else { return };
    let hosts = list.earlier.iter().map(|part| &*part.host).chain(list.host.as_deref());
    let textures: usize = hosts.map(crate::host::HostList::textures_named).sum();
    if textures != 0 && TOLD.fetch_add(1, Relaxed) < 64 {
        tracing::info!(
            "command lists: a recording never submitted ends after {frames} frames; it held {textures} textures until \
             now (told 64 times at most)"
        );
    }
}

#[test]
fn only_a_recording_that_stood_long_unsubmitted_is_told() {
    assert_eq!(unsent_for(10, false, 10 + UNSENT_FRAMES), Some(UNSENT_FRAMES));
    assert_eq!(unsent_for(10, true, 10 + UNSENT_FRAMES), None, "submitted");
    assert_eq!(unsent_for(10, false, 9 + UNSENT_FRAMES), None, "not long");
    assert_eq!(unsent_for(0, false, 5000), None, "never reset before");
}

fn reset_inner(this: This, pipeline: This) -> HRESULT {
    xiaohu_tracy::title_thread_name("title: records lists");
    xiaohu_core::threads::promote_critical_thread(xiaohu_core::threads::CriticalTier::Recorder);
    recording_priority();
    let _zone = xiaohu_tracy::zone!("list: reset");
    taken_back(&[this]);
    // SAFETY: the title passes one of our lists, and neither records into it
    // nor submits it during its reset.
    recording_ends(unsafe { &*this.cast::<List>() });
    // SAFETY: as above.
    unsafe { (*this.cast_mut().cast::<List>()).row = Default::default() };
    if crate::lanes::on() && !this.is_null() {
        // SAFETY: as above.
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        // (Never closed, in the middle of a piece: the piece is given up, and the
        // reset below opens the list that was to go on behind it.)
        if let Some(piece) = list.lane_back.take().and_then(|back| list.host.replace(back)) {
            give_up(piece);
        }
        list.lane.reset();
        list.beside_last = false;
    }
    if crate::perf_flags::list_hot_inline() && crate::perf_flags::list_state_unlocked() {
        crate::dlssfg::discard_recording(this);
        // SAFETY: the title passes one of our lists, and neither records into
        // it nor submits it during its reset; reset is exclusive.
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        let uploads = list.uploads.get_mut().unwrap_or_else(|e| e.into_inner());
        if !uploads.is_empty() {
            uploads.clear();
        }
        parts_given_up(&mut list.earlier);
        if !list.gate.is_empty() {
            list.gate.clear();
        }
        list.taken.store(false, std::sync::atomic::Ordering::Relaxed);
        list.worked.store(false, std::sync::atomic::Ordering::Relaxed);
        list.syncs.store(0, std::sync::atomic::Ordering::Relaxed);
        let open = list.open_events.get_mut().unwrap_or_else(|e| e.into_inner());
        if !open.names.is_empty() || open.overflow != 0 {
            open.clear();
        }
        list.cut_units = 0;
        if let Some(host) = list.host.as_deref() {
            #[cfg(feature = "diagnostics")]
            let started = crate::copystat::deep_checks().then(std::time::Instant::now);
            let state = list.state.get_mut().unwrap_or_else(|e| e.into_inner());
            crate::descriptor::host::clear_list_memo(std::ptr::from_ref(host) as usize);
            host.reset();
            {
                let _z = xiaohu_tracy::zone!("reset: card mark");
                crate::cardzones::own(host, crate::cardzones::START);
            }
            state.set_list_kind(list.kind);
            state.reset(pipeline);
            #[cfg(feature = "diagnostics")]
            if let Some(started) = started {
                crate::copystat::recorded(started);
            }
        }
        return S_OK;
    }
    {
        let _pre = xiaohu_tracy::zone!("reset: pre-state");
        crate::dlssfg::discard_recording(this);
        if crate::perf_flags::list_state_unlocked() {
            // SAFETY: the title passes one of our lists, and neither records
            // into it nor submits it during its reset.
            let list = unsafe { &mut *this.cast_mut().cast::<List>() };
            list.uploads.get_mut().unwrap_or_else(|e| e.into_inner()).clear();
            parts_given_up(&mut list.earlier);
            list.gate.clear();
            list.taken.store(false, std::sync::atomic::Ordering::Relaxed);
            list.worked.store(false, std::sync::atomic::Ordering::Relaxed);
            list.syncs.store(0, std::sync::atomic::Ordering::Relaxed);
            let open = list.open_events.get_mut().unwrap_or_else(|e| e.into_inner());
            if !open.names.is_empty() || open.overflow != 0 {
                open.clear();
            }
            list.cut_units = 0;
        } else {
            // Every submission of the list has run (submissions are waited for).
            // SAFETY: the title passes one of our lists.
            let uploads = unsafe { &(*this.cast::<List>()).uploads };
            uploads.lock().unwrap_or_else(|e| e.into_inner()).clear();
            // The parts of a recording that was cut and never submitted go with it
            // (a submission takes the parts it runs).
            {
                // SAFETY: the title passes one of our lists, and neither records
                // into it nor submits it during its reset.
                let list = unsafe { &mut *this.cast_mut().cast::<List>() };
                parts_given_up(&mut list.earlier);
                list.gate.clear();
                list.taken.store(false, std::sync::atomic::Ordering::Relaxed);
                list.worked.store(false, std::sync::atomic::Ordering::Relaxed);
                list.syncs.store(0, std::sync::atomic::Ordering::Relaxed);
                let open = list.open_events.get_mut().unwrap_or_else(|e| e.into_inner());
                if !open.names.is_empty() || open.overflow != 0 {
                    open.clear();
                }
                list.cut_units = 0;
            }
        }
    }
    if crate::perf_flags::list_state_unlocked() {
        // SAFETY: the title passes one of our lists; reset is exclusive.
        let list = unsafe { &mut *this.cast_mut().cast::<List>() };
        if let Some(host) = list.host.as_deref() {
            #[cfg(feature = "diagnostics")]
            let started = crate::copystat::deep_checks().then(std::time::Instant::now);
            let state = list.state.get_mut().unwrap_or_else(|e| e.into_inner());
            crate::descriptor::host::clear_list_memo(std::ptr::from_ref(host) as usize);
            host.reset();
            {
                let _z = xiaohu_tracy::zone!("reset: card mark");
                crate::cardzones::own(host, crate::cardzones::START);
            }
            state.set_list_kind(list.kind);
            state.reset(pipeline);
            #[cfg(feature = "diagnostics")]
            if let Some(started) = started {
                crate::copystat::recorded(started);
            }
        }
    } else if let Some(host) = host_list(this) {
        #[cfg(feature = "diagnostics")]
        let started = crate::copystat::deep_checks().then(std::time::Instant::now);
        // SAFETY: the title passes one of our lists.
        let list_kind = unsafe { (*this.cast::<List>()).kind };
        let state_lock = unsafe { &(*this.cast::<List>()).state };
        let mut state = crate::lockzone::lock_zone!(state_lock, "wait: list state", "hold: list state");
        crate::descriptor::host::clear_list_memo(std::ptr::from_ref(host) as usize);
        host.reset();
        {
            let _z = xiaohu_tracy::zone!("reset: card mark");
            crate::cardzones::own(host, crate::cardzones::START);
        }
        state.set_list_kind(list_kind);
        state.reset(pipeline);
        drop(state);
        #[cfg(feature = "diagnostics")]
        if let Some(started) = started {
            crate::copystat::recorded(started);
        }
    }
    S_OK
}

/// The title's recording threads (`XIAOHU_OPT_RECORD_PRIORITY`, opt-in): a
/// thread that resets one of the title's lists, below
/// `THREAD_PRIORITY_HIGHEST`, is raised to it for as long as the setting
/// asks, and put back to the priority it had when it no longer does.
///
/// The title runs its fourteen job threads at `HIGHEST` and the threads
/// that record its lists at `NORMAL`. On the console each has a processor
/// of its own; on a host with fewer cores than the title keeps busy (an
/// 8-core Ryzen 7 3700X: the process held ~92% of all 16 hardware threads
/// in the city) the scheduler lets any ready job thread go first, and the
/// long recording tasks at the end of a frame wait. Measured there
/// (RTX 3080), two distinct runs: an A/B/A/B run reading frame time
/// against draws gave 2.3 ms less a frame (+-0.45), and the later city
/// `ab`-mode run gave -3.6 ms (+-0.5) on 8 cores and -6.1 ms (+-0.5) on
/// 6 cores. Different scenes and protocols, same direction: the gain is
/// in the holes between submissions, with GPU busy unchanged. Only the recording threads are touched: a thread already at
/// `HIGHEST` or above (the render thread) is left as it is, and nothing is
/// ever lowered below where it was.
///
/// `1` (or `on`) raises them for the run; `ab` switches the setting at
/// every frame-rate line of the log, which then says which way the frames
/// above it ran, for an A/B measurement in one run; unset, `0` or anything
/// else leaves every thread as the title made it.
///
/// The `ab` switch is lazy per thread, like the raise itself: a thread
/// follows at its next list reset, so one that stops recording while
/// raised stays at `HIGHEST` into the next (`off`) segment until it next
/// resets a list. The segments are therefore not perfectly clean — a
/// thread that went quiet mid-segment carries its raised priority over
/// the boundary — and an `ab` table should be read with that in mind
/// (the same caveat #3751 documented for its off windows).
///
/// Off Windows this is a silent no-op: the setting is never read there
/// ([`crate::perf_flags::opt_record_priority`] reports 0), so no thread is
/// raised, named or logged.
fn recording_priority() {
    // (Asked while the game runs: a thread raised before is put back below.)
    let mode = match crate::live_words::RECORD_FIRST.asked() {
        Some(on) => u8::from(on),
        None => crate::perf_flags::opt_record_priority(),
    };
    if mode == 0 && !crate::live_words::RECORD_FIRST.was_asked() {
        return;
    }
    let want = record_priority_wanted(mode, RECORD_PRIORITY_PHASE.load(std::sync::atomic::Ordering::Relaxed));
    #[cfg(not(windows))]
    let _ = want;
    #[cfg(windows)]
    {
        use std::cell::Cell;
        use windows::Win32::System::Threading::{
            GetCurrentThread, GetCurrentThreadId, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY,
            THREAD_PRIORITY_HIGHEST,
        };
        /// Not looked at yet.
        const UNSEEN: i32 = i32::MIN;
        /// At `HIGHEST` or above already, or its priority unreadable: left
        /// as it is for the run.
        const LEFT: i32 = i32::MAX;
        thread_local! {
            /// `UNSEEN`, `LEFT`, or the priority the thread had when it was
            /// raised.
            static RAISED_FROM: Cell<i32> = const { Cell::new(UNSEEN) };
            /// Whether this thread was named in the log yet.
            static NAMED: Cell<bool> = const { Cell::new(false) };
        }
        RAISED_FROM.with(|from| {
            let was = from.get();
            if was == LEFT || (!want && was == UNSEEN) {
                return;
            }
            // SAFETY: the pseudo-handle of this thread.
            unsafe {
                let thread = GetCurrentThread();
                if want && was == UNSEEN {
                    // `THREAD_PRIORITY_ERROR_RETURN` is i32::MAX: left alone.
                    let now = GetThreadPriority(thread);
                    let raised = now < THREAD_PRIORITY_HIGHEST.0
                        && SetThreadPriority(thread, THREAD_PRIORITY_HIGHEST).is_ok();
                    from.set(if raised { now } else { LEFT });
                    if raised {
                        crate::live_words::RECORD_FIRST.did();
                    }
                    // Once a thread (eight at most): which threads these
                    // are, for a trace of the scheduler beside the log.
                    if !NAMED.with(|n| n.replace(true)) {
                        tracing::info!(
                            thread = GetCurrentThreadId(),
                            priority = now,
                            "recording threads: a thread that records the title's lists {}",
                            if raised { "raised to HIGHEST" } else { "left as it is" },
                        );
                    }
                } else if !want && was != UNSEEN && SetThreadPriority(thread, THREAD_PRIORITY(was)).is_ok() {
                    from.set(UNSEEN);
                }
            }
        });
    }
}

/// `XIAOHU_OPT_RECORD_PRIORITY=ab`: whether the recording threads run raised
/// until the next frame-rate line.
static RECORD_PRIORITY_PHASE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Whether the recording threads are to run raised now ([`recording_priority`]),
/// for a setting `mode` ([`crate::perf_flags::opt_record_priority`]) at `ab`
/// phase `phase`. Pure — the caller loads the phase from
/// `RECORD_PRIORITY_PHASE` — so the tests below pass a phase instead of
/// mutating shared state and cannot race each other under the parallel
/// test runner.
fn record_priority_wanted(mode: u8, phase: bool) -> bool {
    match mode {
        0 => false,
        1 => true,
        _ => phase,
    }
}

#[cfg(test)]
mod record_priority_tests {
    use super::record_priority_wanted;

    #[test]
    fn unset_never_raises() {
        // The `ab` phase must not leak into a setting that does not ask for it.
        assert!(!record_priority_wanted(0, false));
        assert!(!record_priority_wanted(0, true));
    }

    #[test]
    fn on_always_raises() {
        assert!(record_priority_wanted(1, false));
        assert!(record_priority_wanted(1, true));
    }

    #[test]
    fn ab_follows_the_frame_rate_lines() {
        assert!(!record_priority_wanted(2, false));
        assert!(record_priority_wanted(2, true));
    }

    /// Off Windows the setting is inert end to end: the read seams report 0
    /// without reading it, `record_priority_wanted` is false at both `ab`
    /// phases, and `record_priority_line()` returns before it can flip
    /// `RECORD_PRIORITY_PHASE`. With the setting unset the inert and the
    /// live paths would look alike anyway (mode 0 either way); this pins the
    /// gate so a later change cannot make the mode nonzero off Windows, or
    /// let the line flip the phase unconditionally.
    #[cfg(not(windows))]
    #[test]
    fn inert_off_windows() {
        assert_eq!(crate::perf_flags::opt_record_priority(), 0);
        assert_eq!(crate::perf_flags::record_priority_if_read(), 0);
        assert!(!record_priority_wanted(0, false));
        assert!(!record_priority_wanted(0, true));
        super::record_priority_line();
        assert!(
            super::RECORD_PRIORITY_PHASE.load(std::sync::atomic::Ordering::Relaxed),
            "the `ab` phase starts raised; an inert line must leave it"
        );
    }
}

/// At each frame-rate line of the log: with `XIAOHU_OPT_RECORD_PRIORITY=ab`,
/// says how the recording threads ran over its frames and switches for the
/// next ones (each thread follows at its next list reset). Off Windows the
/// mode is always 0, so this never switches and never says anything.
pub(crate) fn record_priority_line() {
    if crate::perf_flags::record_priority_if_read() != 2 {
        return;
    }
    let was = RECORD_PRIORITY_PHASE.fetch_xor(true, std::sync::atomic::Ordering::Relaxed);
    tracing::info!(
        "recording threads (XIAOHU_OPT_RECORD_PRIORITY=ab): {} over the frames of the line above, {} from now",
        if was { "raised" } else { "as the title made them" },
        if was { "as the title made them" } else { "raised" },
    );
}

/// A resource barrier as titles pass it: type, flags, then a resource and
/// either a subresource and two states (transition) or a second resource
/// (aliasing). The same layout as the host's.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Barrier {
    kind: u32,
    flags: u32,
    first: This,
    second: u64,
    last: u64,
}

impl Barrier {
    /// Decodes a `BARRIER` packet payload (`[count, given, ...C records...]`)
    /// from the thin stream.
    fn decode(words: &[u64]) -> Option<&[Self]> {
        const _: () = assert!(size_of::<Barrier>() == 32 && align_of::<Barrier>() == align_of::<u64>());
        let (&count, rest) = words.split_first()?;
        let (&given, payload) = rest.split_first()?;
        let n = u32::try_from(count).ok()? as usize;
        if given == 0 {
            return (n == 0 && payload.is_empty()).then_some(&[]);
        }
        if given != 1 || payload.len() != n.checked_mul(4)? {
            return None;
        }
        // SAFETY: equal alignment, exact length, only integers and raw pointers.
        // The returned slice borrows the stream, including for an empty flush.
        Some(unsafe { std::slice::from_raw_parts(payload.as_ptr().cast(), n) })
    }
}

enum LegacyBarrierHost<T, H> {
    Null,
    Owned(This, H),
    Twin(This, T),
}

/// Resolves a legacy aliasing (`kind == 1`) or UAV (`kind == 2`) barrier to
/// host resource pointers and commits list retention (`hold_twin` / `hold_owned`)
/// only if every non-null resource on the barrier resolves.
fn resolve_legacy_barrier<T, H>(
    b: &Barrier,
    mut resolve: impl FnMut(This, bool) -> Option<LegacyBarrierHost<T, H>>,
    mut hold_twin: impl FnMut(T),
    mut hold_owned: impl FnMut(H),
) -> Option<Barrier> {
    let mut commit = |resolved: Option<LegacyBarrierHost<T, H>>, fallback: This| -> This {
        match resolved {
            None => fallback,
            Some(LegacyBarrierHost::Null) => std::ptr::null(),
            Some(LegacyBarrierHost::Owned(ptr, owned)) => {
                hold_owned(owned);
                ptr
            }
            Some(LegacyBarrierHost::Twin(ptr, twin)) => {
                hold_twin(twin);
                ptr
            }
        }
    };
    match b.kind {
        1 => {
            let first = if b.first.is_null() { None } else { Some(resolve(b.first, false)?) };
            let second = if b.second == 0 { None } else { Some(resolve(b.second as This, false)?) };
            Some(Barrier {
                first: commit(first, b.first),
                second: commit(second, std::ptr::null()) as u64,
                ..*b
            })
        }
        2 => {
            let first = if b.first.is_null() { None } else { Some(resolve(b.first, true)?) };
            Some(Barrier {
                first: commit(first, b.first),
                ..*b
            })
        }
        _ => None,
    }
}

/// The barrier on host resources, or `None` if it names a resource the host
/// GPU does not have (buffers so far), or is a transition of a texture:
/// recorded here as the texture barrier it stands for
/// (`crate::barriers::title_transitions`).
fn host_barrier(
    list: &crate::host::HostList,
    b: &Barrier,
    transitions: &mut Vec<crate::barriers::Transition>,
) -> Option<Barrier> {
    use windows::core::Interface;
    if b.kind == 0 {
        // A split barrier's first half: its second half transitions.
        const BEGIN_ONLY: u32 = 1;
        if b.flags & BEGIN_ONLY != 0 {
            return None;
        }
        if crate::resource::host_side(b.first).is_some() {
            let (subresource, before) = (b.second as u32, (b.second >> 32) as u32);
            transitions.push(crate::barriers::Transition {
                resource: b.first as usize,
                subresource,
                before,
                after: b.last as u32,
            });
        }
        return None;
    }
    // A title texture's host texture is named by enhanced barriers alone
    // (`crate::barriers`): a legacy barrier that names one names no
    // resource on the host. A texture of the layer's own (an object at a
    // loaded handle) or a depth texture's colour twin is retained on the
    // host list until reset so the host resource outlives any title release.
    let resolve = |r: This, prefer_twin: bool| -> Option<
        LegacyBarrierHost<
            std::sync::Arc<crate::resource::Twin>,
            std::sync::Arc<crate::resource::HostTexture>,
        >,
    > {
        let (copy, mut twin) = crate::resource::host_side(r)?;
        if prefer_twin {
            if twin.is_none() && crate::perf_flags::lazy_depth_twins() {
                twin = crate::resource::ensure_twin(r);
            }
            if let Some(twin) = twin {
                twin.usage.note_written();
                #[cfg(feature = "diagnostics")]
                let _ = crate::resource::twin_resource(r);
                return Some(LegacyBarrierHost::Twin(
                    twin.colour.texture.as_raw().cast_const().cast(),
                    twin,
                ));
            }
        }
        if copy.rest().is_some() {
            Some(LegacyBarrierHost::Owned(
                copy.texture.as_raw().cast_const().cast(),
                copy,
            ))
        } else {
            Some(LegacyBarrierHost::Null)
        }
    };
    resolve_legacy_barrier(
        b,
        resolve,
        |twin| list.holds_twin(&twin),
        |copy| list.hold(Box::new(copy)),
    )
}

/// An unordered access barrier on every resource: earlier shader writes
/// finish before later work reads or writes.
const UAV_BARRIER: Barrier = Barrier {
    kind: 2,
    flags: 0,
    first: std::ptr::null(),
    second: 0,
    last: 0,
};

/// Most legacy batches fit inline. Spill unusually large batches without
/// reordering the barriers or retaining scratch after the native call.
fn legacy_barrier_records(
    barriers: &[Barrier],
    translate: impl FnMut(&Barrier) -> Option<Barrier>,
) -> smallvec::SmallVec<[Barrier; 8]> {
    barriers.iter().filter_map(translate).collect()
}

/// The barriers of one call that go to the host as they are, through
/// `translate`, which puts texture transitions into `transitions` instead;
/// `record` records those in batches. A batch ends at any other barrier, so
/// that an aliasing barrier between two transitions, or the twin a UAV barrier
/// makes, never comes to a transition that stands before it.
fn translate_barrier_call(
    barriers: &[Barrier],
    transitions: &mut Vec<crate::barriers::Transition>,
    mut translate: impl FnMut(&Barrier, &mut Vec<crate::barriers::Transition>) -> Option<Barrier>,
    mut record: impl FnMut(&[crate::barriers::Transition]),
) -> smallvec::SmallVec<[Barrier; 8]> {
    const TRANSITION: u32 = 0;
    transitions.clear();
    let host = legacy_barrier_records(barriers, |b| {
        if b.kind != TRANSITION && !transitions.is_empty() {
            record(transitions);
            transitions.clear();
        }
        translate(b, transitions)
    });
    if !transitions.is_empty() {
        record(transitions);
        transitions.clear();
    }
    host
}

/// # Safety
/// For a nonzero count and a non-null pointer, the caller provides an
/// initialized, readable slice of `count` barriers for the call.
unsafe fn record_barrier_call(
    list: &crate::host::HostList,
    count: u32,
    barriers: *const Barrier,
) {
    if count != 0 && barriers.is_null() {
        return;
    }
    list.leave_mesh();
    crate::barriers::flush(list);
    // A zero-count call is a flush marker even when the pointer is null.
    // SAFETY: for nonzero counts, the caller guarantees the slice is readable.
    let barriers = if count == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(barriers, count as usize) }
    };
    thread_local! {
        static TRANSITIONS: std::cell::RefCell<Vec<crate::barriers::Transition>> =
            Default::default();
    }
    let mut host = TRANSITIONS.with_borrow_mut(|transitions| {
        translate_barrier_call(
            barriers,
            transitions,
            |b, transitions| host_barrier(list, b, transitions),
            |batch| crate::barriers::title_transitions(list, batch),
        )
    });
    // Buffers have host copies, not resources the barrier can name:
    // a barrier on one waits for every shader write before it.
    if barriers.iter().any(|b| {
        b.kind != 1 && !b.first.is_null() && crate::resource::buffer_bytes(b.first).is_some()
    }) {
        host.push(UAV_BARRIER);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::WaitsForBuffers, 1);
    }
    if !host.is_empty() {
        list.noted_barrier();
        list.leave_mesh();
        #[cfg(feature = "diagnostics")]
        crate::barriers::other_barrier(list);
        use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER;
        const _: () = assert!(size_of::<Barrier>() == size_of::<D3D12_RESOURCE_BARRIER>());
        // SAFETY: the same layout; borrowed resource pointers, never
        // released through this slice.
        let host = unsafe {
            std::slice::from_raw_parts(
                host.as_ptr().cast::<D3D12_RESOURCE_BARRIER>(),
                host.len(),
            )
        };
        // SAFETY: an open list and live resources.
        unsafe { list.list.ResourceBarrier(host) };
        crate::barriers::drop_covered::opaque(list);
        crate::barriers::dirty_stages::mark_all(list);
    }
}

/// Returns the console's barrier "actions" (none).
extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    let _zone = xiaohu_tracy::zone_fine!("list: barrier");
    // SAFETY: the title passes `count` barriers or null.
    if crate::lanes::on()
        && !barriers.is_null()
        && !thin::compute_barriers(unsafe { std::slice::from_raw_parts(barriers, count as usize) })
    {
        lane_leave(this, "a barrier of the graphics stages");
    }
    let most = part_most(list_cut(), CUT_CALL_MOST);
    if barriers.is_null() || count <= most {
        maybe_cut(this, if barriers.is_null() { 1 } else { count.max(1) });
        if let Some(list) = host_list(this)
            && (count == 0 || !barriers.is_null())
        {
            // SAFETY: for nonzero counts, the title passes `count` barriers.
            unsafe { record_barrier_call(list, count, barriers) };
        }
        return 0;
    }
    // In parts, in the title's order: as if the title had made a call for each.
    // SAFETY: the title passes `count` barriers.
    for part in unsafe { std::slice::from_raw_parts(barriers, count as usize) }.chunks(part_len(most)) {
        maybe_cut(this, part.len() as u32);
        if let Some(list) = host_list(this) {
            // SAFETY: `part` is a valid sub-slice of `barriers`.
            unsafe { record_barrier_call(list, part.len() as u32, part.as_ptr()) };
        }
    }
    0
}

/// A command of the title's about to be recorded into the list uses
/// title texture `resource` in a way that needs legacy state `state`
/// (`crate::host::HostList::uses`): nothing for a resource with no host
/// texture.
#[cfg_attr(feature = "diagnostics", track_caller)]
pub(crate) fn uses(list: &crate::host::HostList, resource: This, state: u32) {
    if let Some((copy, _)) = crate::resource::host_side(resource) {
        list.uses(resource, &copy, state);
    }
}

const COPY_DEST: u32 = 0x400;
const COPY_SOURCE: u32 = 0x800;

/// `len` bytes at `offset` of a title buffer, if they are inside it.
fn buffer_range(buffer: This, offset: u64, len: u64) -> Option<*mut u8> {
    let (data, size) = crate::resource::buffer_bytes(buffer)?;
    let end = offset.checked_add(len)?;
    if end > size {
        tracing::warn!(offset, len, size, "copies: a range reaches outside its buffer");
        return None;
    }
    // SAFETY: inside the buffer, checked above.
    Some(unsafe { data.add(offset as usize) })
}

/// A GPU copy of the title's, `len` bytes from title address `src` to
/// `dst`, of which a side is memory the GPU owns
/// (`crate::regions::owned`), or whose source lies in a buffer object of
/// `crate::bufobj`'s class: recorded where the list stands, on the card,
/// from the source's host copy into the destination's. A side the GPU does
/// not own is handled as a shader's read or write of its copy: the source
/// brought up to date from title memory before the lists, the destination
/// declared written and put back into title memory after the submission. A
/// buffer object's copy holds the object's bytes as they were at the
/// recording (its first use uploads them; `tex_cmd_copy`'s staging buffer
/// is released right after the copy is recorded). False otherwise: the copy
/// is done in title memory at submission, as before.
// Only independent allocations can use resource identity as a storage
// key. Different GPU addresses alone do not rule out a shared heap page.
fn buffer_side(copy: &crate::shadow::Shadow, address: u64, len: u64) -> Option<crate::barriers::CopySide> {
    use windows::core::Interface;
    let base = copy.span().0;
    if copy.pieces_buffer()
        || crate::regions::pool_range_of(base as usize).is_some()
        || (copy.owned()
            && !copy.in_slab()
            && !copy.exclusive_readback()
            && crate::poolheap::pooled(&copy.buffer))
    {
        return None;
    }
    let gpu = copy.gpu(base).checked_add(copy.offset_in(address)?)?;
    crate::barriers::CopySide::buffer(copy.buffer.as_raw() as usize, address, gpu, len)
}

fn texture_side(copy: &crate::resource::HostTexture) -> Option<crate::barriers::CopySide> {
    use windows::core::Interface;
    // Layer-owned textures can transition in uses(). Pool placements can alias.
    (copy.rest().is_none() && !copy.pooled())
        .then(|| crate::barriers::CopySide::whole(copy.texture.as_raw() as usize))
}

// A previously submitted layout can be superseded before this list runs.
// Only a statement in this recording proves the layout for both waits.
fn copy_layout<'a>(
    list: &crate::host::HostList,
    copy: &'a std::sync::Arc<crate::resource::HostTexture>,
    sub: u32,
) -> Option<(&'a windows::Win32::Graphics::Direct3D12::ID3D12Resource, u32, u32)> {
    Some((&copy.texture, sub, list.own_layout_of(copy, sub)?))
}

fn copy_owned(list: &crate::host::HostList, dst: u64, src: u64, len: u64) -> bool {
    let n = len as usize;
    // A buffer object of the class as the destination leaves it first: the
    // copy then finds its mirrored copy.
    crate::bufobj::destination(dst as usize, n);
    // The fed heap (`crate::heapfeed`) as either side: its card buffer holds
    // what the card wrote there, and a copy into it made in title memory
    // would not reach it.
    // A piece (`crate::pieces`) as either side: its bytes are on the card
    // only.
    let owned_side = crate::regions::owned(dst as usize, n)
        || crate::regions::owned(src as usize, n)
        || crate::heapfeed::holds(dst, len)
        || crate::heapfeed::holds(src, len)
        || crate::pieces::holds(dst, len)
        || crate::pieces::holds(src, len);
    if len == 0 || !(owned_side || crate::bufobj::in_one(src as usize, n)) {
        // Partly over a taken buffer (`crate::wcheap`): made in title
        // memory, whose bytes there are not the GPU's (counted).
        if len > 0 && (crate::regions::touches_taken(dst as usize, n) || crate::regions::touches_taken(src as usize, n)) {
            crate::regions::refused(crate::regions::Refused::CopyPart, dst as usize, n);
        }
        return false;
    }
    let (Some(from), Some(to), Some(host)) =
        (crate::shadow::find(src, len), crate::shadow::find(dst, len), crate::host::host())
    else {
        // Only a buffer object's source: done in title memory, which holds
        // its bytes.
        if !owned_side {
            return false;
        }
        crate::regions::refused(crate::regions::Refused::Copy, dst as usize, n);
        return true;
    };
    if from.left(src) < len || to.left(dst) < len {
        if !owned_side {
            return false;
        }
        crate::regions::refused(crate::regions::Refused::Copy, dst as usize, n);
        return true;
    }
    from.refresh(list, src, len, crate::askwhy::Ask::sized(crate::askwhy::Who::CopySource, len));
    to.refresh(list, dst, len, crate::askwhy::Ask::sized(crate::askwhy::Who::CopyDest, len));
    to.gpu_writes(list, dst, len);
    if crate::indirect_batch::light_on() {
        list.mark_fed_dirty();
    }
    let (at, into) = (from.offset(src), to.offset(dst));
    #[cfg(feature = "diagnostics")]
    if owned_side {
        crate::regions::on_card(dst as usize, src as usize, n);
        list.note_op(|| format!("title copy {src:#x} -> {dst:#x} ({len:#x} bytes) on the card, memory the GPU owns"));
    } else {
        list.note_op(|| format!("title copy {src:#x} -> {dst:#x} ({len:#x} bytes) on the card, from a buffer object's copy"));
    }
    let same_buf = std::sync::Arc::ptr_eq(&from, &to);
    let narrow_only = crate::barriers::narrow_buffers() && !crate::perf_flags::scoped_barriers();
    let sides = if list.pending_barriers.batch_copies() && !same_buf {
        buffer_side(&from, src, len)
            .zip(buffer_side(&to, dst, len))
            .map(|(a, b)| crate::barriers::owned_pair([a, b], &from, &to))
    } else {
        None
    };
    let batched = if sides.is_some() {
        crate::barriers::before_copy(list, sides)
    } else if narrow_only {
        crate::barriers::copy_buffers(list, crate::barriers::Wait::CopyBefore, &from, &to);
        false
    } else if same_buf {
        crate::barriers::copy_buffers_before(list, &[&from.buffer], &[]);
        false
    } else {
        crate::barriers::copy_buffers_before(list, &[&from.buffer], &[&to.buffer]);
        false
    };
    // SAFETY: an open list; the ranges lie in the live buffers (checked
    // above), which the list keeps.
    unsafe {
        if same_buf {
            // One buffer: through one of the list's own.
            use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE};
            let bounce = if crate::perf_flags::reuse_copy_bounce() {
                list.copy_bounce(host, len)
            } else {
                transient_copy_buffer(host, len).map(|buffer| (buffer, false))
            };
            let Some((through, was_source)) = bounce else {
                crate::regions::refused(crate::regions::Refused::Copy, dst as usize, n);
                return true;
            };
            if was_source {
                list.list.ResourceBarrier(&[crate::host::transition(
                    &through,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )]);
            }
            crate::barriers::drop_covered::work(list);
            crate::barriers::dirty_stages::mark_copy(list);
            list.list.CopyBufferRegion(&through, 0, &from.buffer, at, len);
            list.list.ResourceBarrier(&[crate::host::transition(
                &through,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            if narrow_only {
                crate::barriers::copy_buffers(list, crate::barriers::Wait::CopyBetween, &from, &to);
            } else {
                crate::barriers::copy_buffer_between(list, &from.buffer);
            }
            crate::barriers::drop_covered::work(list);
            crate::barriers::dirty_stages::mark_copy(list);
            list.list.CopyBufferRegion(&to.buffer, into, &through, 0, len);
            list.keep(&through);
        } else {
            crate::barriers::drop_covered::work(list);
            crate::barriers::dirty_stages::mark_copy(list);
            list.list.CopyBufferRegion(&to.buffer, into, &from.buffer, at, len);
        }
    }
    if !batched {
        if narrow_only {
            crate::barriers::copy_buffers(list, crate::barriers::Wait::CopyAfter, &from, &to);
        } else if same_buf {
            crate::barriers::copy_buffers_after(list, &[], &[&to.buffer]);
        } else {
            crate::barriers::copy_buffers_after(list, &[&from.buffer], &[&to.buffer]);
        }
    }
    true
}

/// Buffer to buffer: both are host memory, copied at submission (on the
/// card where a side is memory the GPU owns, [`copy_owned`]).
extern "system" fn copy_buffer_region(
    this: This,
    dst: This,
    dst_offset: u64,
    src: This,
    src_offset: u64,
    len: u64,
) {
    // (A compacted size is stored by the processor: no work of the title's.)
    let beside_last = crate::lanes::on() && beside_last(this);
    lane_leave(this, "a copy");
    let _zone = xiaohu_tracy::zone_fine!("list: copy buffer region");
    maybe_cut(this, 1);
    if let Some(list) = host_for_state(this)
        && let Some(to) = buffer_range(dst, dst_offset, len)
        && let Some(from) = buffer_range(src, src_offset, len)
    {
        list.leave_mesh();
        crate::barriers::before_buffer_copy(list);
        if crate::rt::size_copied(list, to as usize, from as usize, len) {
            crate::barriers::flush_work(list);
            if beside_last {
                goes_on_beside(this);
            }
        } else if !copy_owned(list, to as u64, from as u64, len) {
            crate::barriers::flush_work(list);
            list.defer_copy(to, from, len as usize, crate::host::StepFrom::CopyRegion);
        }
    }
}

/// Whether one of two resources is a target in a stand-in format and the
/// other is not ([`crate::resource::target_format`]): their texels differ
/// in size, so the host cannot copy between them (logged once).
fn unlike(dst: This, src: This) -> bool {
    let unlike = crate::resource::stands_in(dst) != crate::resource::stands_in(src);
    if unlike {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            tracing::warn!(?dst, ?src, "copies: a copy between a stand-in target and title-format texels skipped (said once)")
        });
    }
    unlike
}

/// Reads the title's `D3D12_RESOURCE_DESC` for one of our resource objects via
/// slot 10 (`resource_desc`) of `RESOURCE_FUNCTIONS`.
fn title_resource_desc(
    this: This,
) -> Option<windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC> {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC;
    const _: () =
        assert!(size_of::<crate::resource::ResourceDesc>() == size_of::<D3D12_RESOURCE_DESC>());
    if !crate::resource::is_resource(this) {
        return None;
    }
    let mut desc = D3D12_RESOURCE_DESC::default();
    // SAFETY: `is_resource` verified `this` uses `RESOURCE_FUNCTIONS`, whose
    // slot 10 is `resource_desc(This, *mut ResourceDesc)`, layout-identical to
    // `D3D12_RESOURCE_DESC`.
    unsafe {
        let f: extern "system" fn(This, *mut D3D12_RESOURCE_DESC) =
            std::mem::transmute(*(*this).table().add(10));
        f(this, &mut desc);
    }
    Some(desc)
}

/// Effective mip count of a title resource description (0 means the full chain,
/// or 1 for multi-sampled textures per D3D12).
fn title_mip_count(d: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC) -> u32 {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let depth = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        u64::from(d.DepthOrArraySize)
    } else {
        1
    };
    match d.MipLevels {
        0 if d.SampleDesc.Count > 1 => 1,
        0 => 64 - d.Width.max(u64::from(d.Height)).max(depth).max(1).leading_zeros(),
        n => u32::from(n),
    }
}

/// Whether `host`'s mip `host_level` has the same width and height as
/// `title`'s mip `level`.
fn same_extent(title: (u64, u32), level: u32, host: (u64, u32), host_level: u32) -> bool {
    let side = |v: u64, l: u32| (v >> l.min(63)).max(1);
    side(title.0, level) == side(host.0, host_level)
        && side(u64::from(title.1), level) == side(u64::from(host.1), host_level)
}

/// Computes `(base_mip, title_mips, title_slices)` mapping a title texture's
/// mip indices onto a host texture that may begin at a non-zero mip base
/// (held levels / loaded mip handles).
fn host_mip_base(
    title: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC,
    host: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC,
) -> Option<(u32, u32, u32)> {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let title_mips = title_mip_count(title).max(1);
    let title_slices = if title.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        1
    } else {
        u32::from(title.DepthOrArraySize).max(1)
    };
    let host_mips = u32::from(host.MipLevels).max(1);
    if host.Width == title.Width && host.Height == title.Height && host_mips == title_mips {
        return Some((0, title_mips, title_slices));
    }
    let guess = title_mips.saturating_sub(host_mips);
    let base = if same_extent((title.Width, title.Height), guess, (host.Width, host.Height), 0) {
        guess
    } else {
        (0..title_mips)
            .find(|&b| same_extent((title.Width, title.Height), b, (host.Width, host.Height), 0))?
    };
    Some((base, title_mips, title_slices))
}

/// Maps title subresource index `sub` of `this` onto the corresponding
/// subresource index of `host_copy`, subtracting any non-zero host mip base
/// and returning `None` if `sub` is outside the host texture's held levels or
/// slices (preventing `0x80070057` at `Close()`).
fn map_host_subresource(
    this: This,
    host_copy: &crate::resource::HostTexture,
    sub: u32,
) -> Option<u32> {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    // SAFETY: a live host texture.
    let host = unsafe { host_copy.texture.GetDesc() };
    let host_mips = u32::from(host.MipLevels).max(1);
    let host_slices = if host.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        1
    } else {
        u32::from(host.DepthOrArraySize).max(1)
    };
    let planes = host_copy.shape()[2].max(1);
    let Some(title) = title_resource_desc(this) else {
        let total = host_mips.checked_mul(host_slices)?.checked_mul(planes)?;
        return (sub < total).then_some(sub);
    };
    let (base, title_mips, title_slices) = host_mip_base(&title, &host)?;
    let level = sub % title_mips;
    let rest = sub / title_mips;
    let slice = rest % title_slices;
    let plane = rest / title_slices;
    let host_level = level.checked_sub(base)?;
    if host_level >= host_mips || slice >= host_slices || plane >= planes {
        return None;
    }
    if !same_extent((title.Width, title.Height), level, (host.Width, host.Height), host_level) {
        return None;
    }
    Some(host_level + slice * host_mips + plane * host_mips * host_slices)
}

/// Builds a legacy per-subresource transition barrier on `resource`.
fn subresource_transition(
    resource: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    subresource: u32,
    before: u32,
    after: u32,
) -> windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER {
    use windows::Win32::Graphics::Direct3D12::*;
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: borrowed pointer; the barrier never releases it.
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: subresource,
                StateBefore: D3D12_RESOURCE_STATES(before as i32),
                StateAfter: D3D12_RESOURCE_STATES(after as i32),
            }),
        },
    }
}

/// Stages a copy from a texture subresource back into the same subresource
/// (`src == dst && src_sub == dst_sub`) through a temporary GPU buffer so
/// overlapping regions and legacy state tracking remain 100% D3D12-valid.
#[allow(clippy::too_many_arguments)]
fn stage_same_subresource_copy(
    list: &crate::host::HostList,
    dst_copy: &std::sync::Arc<crate::resource::HostTexture>,
    resource: This,
    sub: u32,
    x: u32,
    y: u32,
    z: u32,
    host_box: Option<*const windows::Win32::Graphics::Direct3D12::D3D12_BOX>,
) {
    use windows::Win32::Graphics::Direct3D12::*;
    let Some(host) = crate::host::host() else { return };
    let tex = &dst_copy.texture;
    // SAFETY: a live texture.
    let desc = unsafe { tex.GetDesc() };
    let mips = u32::from(desc.MipLevels).max(1);
    let slices = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        1
    } else {
        u32::from(desc.DepthOrArraySize).max(1)
    };
    let level = sub % mips;
    let plane = sub / (mips * slices);
    let mip_w = (desc.Width >> level.min(63)).max(1);
    let mip_h = (desc.Height >> level.min(31)).max(1);
    let mip_d = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        (u32::from(desc.DepthOrArraySize) >> level.min(31)).max(1)
    } else {
        1
    };
    let (w, h, d) = match host_box {
        Some(b) => {
            // SAFETY: caller verified non-null `D3D12_BOX`.
            let b = unsafe { *b };
            (
                u64::from(b.right.saturating_sub(b.left)),
                b.bottom.saturating_sub(b.top),
                b.back.saturating_sub(b.front),
            )
        }
        None => (mip_w, mip_h, mip_d),
    };
    if w == 0 || h == 0 || d == 0 {
        return;
    }
    let box_desc = D3D12_RESOURCE_DESC {
        Dimension: desc.Dimension,
        Alignment: 0,
        Width: w,
        Height: h,
        DepthOrArraySize: if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
            u16::try_from(d).unwrap_or(1)
        } else {
            1
        },
        MipLevels: 1,
        Format: desc.Format,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };
    let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let mut total = 0u64;
    // SAFETY: plain query for 1 subresource footprint.
    unsafe {
        host.device.GetCopyableFootprints(
            &box_desc,
            plane,
            1,
            0,
            Some(&mut fp),
            None,
            None,
            Some(&mut total),
        );
    }
    if total == 0 {
        return;
    }
    let Some(scratch) = host.uav_buffer_scratch(crate::hostmem::Pool::Textures, total) else {
        return;
    };
    let sub_loc = D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: borrowed pointer; never released.
        pResource: unsafe { std::mem::transmute_copy(tex) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub },
    };
    let buf_loc = D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: borrowed pointer; never released.
        pResource: unsafe { std::mem::transmute_copy(&scratch) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: fp },
    };
    list.leave_mesh();
    uses(list, resource, COPY_SOURCE);
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_copy(list);
    // SAFETY: open list and live resources; `scratch` starts and ends in COMMON.
    unsafe {
        list.list.ResourceBarrier(&[crate::host::transition(
            &scratch,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )]);
        list.list.CopyTextureRegion(&buf_loc, 0, 0, 0, &sub_loc, host_box);
        list.list.ResourceBarrier(&[crate::host::transition(
            &scratch,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
    }
    if dst_copy.rest().is_none() {
        let layout = crate::perf_flags::scoped_barriers()
            .then(|| list.layout_of_now(dst_copy, sub))
            .flatten();
        crate::barriers::copy_texture_between(list, tex, [sub, 0, 0, 0, 0, 0], layout);
    }
    uses(list, resource, COPY_DEST);
    crate::texture::host_written(resource);
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_copy(list);
    // SAFETY: open list and live resources.
    unsafe {
        list.list.CopyTextureRegion(&sub_loc, x, y, z, &buf_loc, None);
        list.list.ResourceBarrier(&[crate::host::transition(
            &scratch,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_COMMON,
        )]);
    }
    list.keep(&scratch);
}

extern "system" fn copy_resource(this: This, dst: This, src: This) {
    lane_leave(this, "a copy");
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DIMENSION_TEXTURE3D, D3D12_TEXTURE_COPY_LOCATION,
        D3D12_TEXTURE_COPY_LOCATION_0, D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
    };
    use windows::core::Interface;
    let _zone = xiaohu_tracy::zone_fine!("list: copy resource");
    // With the barriers before and after it.
    maybe_cut(this, 3);
    let Some(list) = host_for_state(this) else {
        return;
    };
    list.leave_mesh();
    crate::barriers::before_buffer_copy(list);
    if let (Some((to_copy, _)), Some((from_copy, _))) = (
        crate::resource::host_side(dst),
        crate::resource::host_side(src),
    ) {
        crate::barriers::flush_work(list);
        let (to, from) = (&to_copy.texture, &from_copy.texture);
        if to.as_raw() == from.as_raw() || unlike(dst, src) {
            return;
        }
        // SAFETY: live textures.
        let (a, b) = unsafe { (to.GetDesc(), from.GetDesc()) };
        // A source the title fills holds what its statements put there
        // (diagnostics: a use before any, counted).
        #[cfg(feature = "diagnostics")]
        if crate::texture::title_written(from) {
            crate::texture::used(src);
        }
        if (a.Dimension, a.Width, a.Height, a.DepthOrArraySize, a.MipLevels)
            == (b.Dimension, b.Width, b.Height, b.DepthOrArraySize, b.MipLevels)
        {
            if crate::intelgen::intel_copy_guard()
                && !crate::intelgen::copy_resource_compatible(
                    a.SampleDesc.Count,
                    a.SampleDesc.Quality,
                    b.SampleDesc.Count,
                    b.SampleDesc.Quality,
                    to_copy.shape()[2],
                    from_copy.shape()[2],
                    crate::resource::family(a.Format.0 as u32),
                    crate::resource::family(b.Format.0 as u32),
                )
            {
                static LOGGED: std::sync::Once = std::sync::Once::new();
                LOGGED.call_once(|| {
                    tracing::warn!(
                        to_fmt = a.Format.0,
                        from_fmt = b.Format.0,
                        to_planes = to_copy.shape()[2],
                        from_planes = from_copy.shape()[2],
                        to_samples = a.SampleDesc.Count,
                        from_samples = b.SampleDesc.Count,
                        "copy resource: skipped mismatched format/plane/sample pair (XIAOHU_INTEL_COPY_GUARD=1)"
                    );
                });
                return;
            }
            list.leave_mesh();
            uses(list, dst, COPY_DEST);
            uses(list, src, COPY_SOURCE);
            crate::texture::host_written(dst);
            #[cfg(feature = "diagnostics")]
            list.note_op(|| format!("copy resource {src:?} to {dst:?}"));
            let behind = crate::poolsrv::there(list, &from_copy, crate::poolsrv::whole(&from_copy), None);
            // SAFETY: an open list and live textures of identical layout.
            crate::barriers::drop_covered::work(list);
            crate::barriers::dirty_stages::mark_copy(list);
            unsafe { list.list.CopyResource(to, from) };
            crate::poolsrv::back(list, &behind);
            return;
        }
        // Host copies with differing mip bases (held levels / loaded handles):
        // copy only the overlapping title levels that exist at matching extents
        // on both sides rather than letting `CopyResource` fail `Close()` with
        // `0x80070057`.
        if a.Dimension == b.Dimension
            && (a.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D
                || a.DepthOrArraySize == b.DepthOrArraySize)
            && crate::resource::family(a.Format.0 as u32)
                == crate::resource::family(b.Format.0 as u32)
            && let (Some(ta), Some(tb)) = (title_resource_desc(dst), title_resource_desc(src))
            && let (Some((base_to, mips_to, slices_to)), Some((base_from, mips_from, slices_from))) =
                (host_mip_base(&ta, &a), host_mip_base(&tb, &b))
            && slices_to == slices_from
        {
            let host_mips_to = u32::from(a.MipLevels).max(1);
            let host_mips_from = u32::from(b.MipLevels).max(1);
            let is_3d = a.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
            let slices = if is_3d {
                1
            } else {
                u32::from(a.DepthOrArraySize).max(1)
            };
            let planes = to_copy.shape()[2].min(from_copy.shape()[2]).max(1);
            let common_mips = mips_to.min(mips_from);
            let mut copied_any = false;
            for plane in 0..planes {
                for slice in 0..slices {
                    for level in 0..common_mips {
                        let (Some(hl_to), Some(hl_from)) =
                            (level.checked_sub(base_to), level.checked_sub(base_from))
                        else {
                            continue;
                        };
                        let same_depth = !is_3d
                            || (u32::from(a.DepthOrArraySize) >> hl_to.min(31)).max(1)
                                == (u32::from(b.DepthOrArraySize) >> hl_from.min(31)).max(1);
                        if hl_to >= host_mips_to
                            || hl_from >= host_mips_from
                            || !same_depth
                            || !same_extent((a.Width, a.Height), hl_to, (b.Width, b.Height), hl_from)
                        {
                            continue;
                        }
                        if !copied_any {
                            list.leave_mesh();
                            uses(list, dst, COPY_DEST);
                            uses(list, src, COPY_SOURCE);
                            crate::texture::host_written(dst);
                            copied_any = true;
                        }
                        let sub_to = hl_to + slice * host_mips_to + plane * host_mips_to * slices;
                        let sub_from =
                            hl_from + slice * host_mips_from + plane * host_mips_from * slices;
                        let loc = |tex: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
                                   sub: u32| D3D12_TEXTURE_COPY_LOCATION {
                            // SAFETY: borrowed pointer; never released.
                            pResource: unsafe { std::mem::transmute_copy(tex) },
                            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub },
                        };
                        // SAFETY: open list, live textures, matching extents.
                        crate::barriers::drop_covered::work(list);
                        crate::barriers::dirty_stages::mark_copy(list);
                        unsafe {
                            list.list
                                .CopyTextureRegion(&loc(to, sub_to), 0, 0, 0, &loc(from, sub_from), None);
                        }
                    }
                }
            }
            return;
        }
        static SKIPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SKIPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n <= 16 || n.is_multiple_of(1024) {
            tracing::debug!(
                ?dst,
                ?src,
                dst_shape = ?(a.Width, a.Height, a.DepthOrArraySize, a.MipLevels, a.Format.0),
                src_shape = ?(b.Width, b.Height, b.DepthOrArraySize, b.MipLevels, b.Format.0),
                skipped = n,
                "copies: CopyResource between differently laid out host textures skipped"
            );
        }
    } else if let (Some((to, a)), Some((from, b))) = (
        crate::resource::buffer_bytes(dst),
        crate::resource::buffer_bytes(src),
    ) && !copy_owned(list, to as u64, from as u64, a.min(b))
    {
        crate::barriers::flush_work(list);
        list.defer_copy(to, from, a.min(b) as usize, crate::host::StepFrom::CopyResource);
    }
}

extern "system" fn copy_resource_x(this: This, dst: This, src: This, _flags: u32) {
    copy_resource(this, dst, src);
}

/// A copy location as titles pass it, laid out as the host's: a resource,
/// then a subresource index (type 0) or a placed footprint (type 1).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct CopyLocation {
    resource: This,
    kind: u32,
    footprint: crate::resource::PlacedFootprint,
}

/// Subresource index encoded in `CopyLocation` when `kind == 0`
/// (`D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX`).
fn copy_location_subresource(location: &CopyLocation) -> Option<u32> {
    (location.kind == 0).then_some(location.footprint.offset as u32)
}

/// Storage block byte size and square texel extent for a texture format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BlockLayout {
    bytes: u64,
    dim: u64,
}

/// How a texture-to-texture `CopyTextureRegion` between two formats executes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextureCopyRoute {
    Direct,
    Staged(BlockLayout),
    Incompatible,
}

/// Validated footprints, normalized source box, and buffer size for a staged
/// cross-format texture copy.
#[derive(Debug, Clone, Copy, PartialEq)]
struct StagedCopyPlan {
    src_footprint: windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    dst_footprint: windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    src_box: Option<windows::Win32::Graphics::Direct3D12::D3D12_BOX>,
    buffer_bytes: u64,
}

/// D3D12 casting family key for `CopyTextureRegion` compatibility: `A8_UNORM`
/// (`65`) is its own family rather than `R8_TYPELESS` (`60`).
fn copy_format_family(format: u32) -> u32 {
    if format == 65 {
        65
    } else {
        crate::resource::family(format)
    }
}

/// Storage block byte size and square texel extent for single-plane PC DXGI
/// formats (`1..=115`, excluding multi-planar depth-stencil and 2x1 packed RGB).
fn copy_format_block(format: u32) -> Option<BlockLayout> {
    if format > 115 || matches!(format, 19..=22 | 44..=47 | 68 | 69) {
        return None;
    }
    let (bytes, dim) = crate::resource::element(format)?;
    Some(BlockLayout { bytes, dim })
}

/// Resolves a single-plane `_TYPELESS` DXGI format to a concrete typed format
/// in the same casting family for `D3D12_SUBRESOURCE_FOOTPRINT::Format`.
fn concrete_copy_format(format: u32) -> u32 {
    match format {
        1 => 3,   // R32G32B32A32_TYPELESS -> R32G32B32A32_UINT
        5 => 7,   // R32G32B32_TYPELESS -> R32G32B32_UINT
        9 => 11,  // R16G16B16A16_TYPELESS -> R16G16B16A16_UNORM
        15 => 17, // R32G32_TYPELESS -> R32G32_UINT
        23 => 24, // R10G10B10A2_TYPELESS -> R10G10B10A2_UNORM
        27 => 28, // R8G8B8A8_TYPELESS -> R8G8B8A8_UNORM
        33 => 35, // R16G16_TYPELESS -> R16G16_UNORM
        39 => 41, // R32_TYPELESS -> R32_FLOAT
        48 => 49, // R8G8_TYPELESS -> R8G8_UNORM
        53 => 56, // R16_TYPELESS -> R16_UNORM
        60 => 61, // R8_TYPELESS -> R8_UNORM
        70 => 71, // BC1_TYPELESS -> BC1_UNORM
        73 => 74, // BC2_TYPELESS -> BC2_UNORM
        76 => 77, // BC3_TYPELESS -> BC3_UNORM
        79 => 80, // BC4_TYPELESS -> BC4_UNORM
        82 => 83, // BC5_TYPELESS -> BC5_UNORM
        90 => 87, // B8G8R8A8_TYPELESS -> B8G8R8A8_UNORM
        92 => 88, // B8G8R8X8_TYPELESS -> B8G8R8X8_UNORM
        94 => 95, // BC6H_TYPELESS -> BC6H_UF16
        97 => 98, // BC7_TYPELESS -> BC7_UNORM
        other => other,
    }
}

/// Classifies a texture-to-texture `CopyTextureRegion` between `src_format` and
/// `dst_format`: same-family and native uncompressed <-> BC copies stay on the
/// direct path, incompatible families with matching block layout stage through
/// an intermediate buffer, and mismatched block sizes are counted as
/// incompatible and kept on the direct path.
fn texture_copy_route(src_format: u32, dst_format: u32) -> TextureCopyRoute {
    if src_format == 0 || dst_format == 0 {
        return TextureCopyRoute::Incompatible;
    }
    if src_format == dst_format || copy_format_family(src_format) == copy_format_family(dst_format) {
        return TextureCopyRoute::Direct;
    }
    match (copy_format_block(src_format), copy_format_block(dst_format)) {
        (Some(src), Some(dst)) if src == dst => TextureCopyRoute::Staged(src),
        // D3D12 natively supports reinterpreting between uncompressed and BC
        // formats of matching block byte width (e.g. R32G32B32A32 <-> BC7).
        (Some(src), Some(dst)) if src.bytes == dst.bytes => TextureCopyRoute::Direct,
        (Some(_), Some(_)) => TextureCopyRoute::Incompatible,
        // Multi-planar depth-stencil / video formats keep direct host handling.
        _ => TextureCopyRoute::Direct,
    }
}

/// Texel `[width, height, depth]` of subresource `sub` of `desc`, or `None` if
/// `desc` is not a 1D/2D/3D texture or `sub` is out of range.
fn texture_subresource_extent(
    desc: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC,
    sub: u32,
) -> Option<[u32; 3]> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DIMENSION_TEXTURE1D, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        D3D12_RESOURCE_DIMENSION_TEXTURE3D,
    };
    if desc.Width == 0 || desc.Height == 0 || desc.MipLevels == 0 || desc.DepthOrArraySize == 0 {
        return None;
    }
    let is_1d = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE1D;
    let is_2d = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D;
    let is_3d = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    if !is_1d && !is_2d && !is_3d {
        return None;
    }
    let mips = u32::from(desc.MipLevels);
    let slices = if is_3d { 1 } else { u32::from(desc.DepthOrArraySize) };
    let total = mips.checked_mul(slices)?;
    if sub >= total {
        return None;
    }
    let mip = sub % mips;
    let w = u32::try_from(desc.Width.checked_shr(mip)?.max(1)).ok()?;
    let h = if is_1d {
        1
    } else {
        desc.Height.checked_shr(mip)?.max(1)
    };
    let d = if is_3d {
        u32::from(desc.DepthOrArraySize).checked_shr(mip)?.max(1)
    } else {
        1
    };
    Some([w, h, d])
}

/// Validates dimensions, block alignment, and subresource bounds for staging a
/// cross-format texture copy through an intermediate buffer.
fn plan_staged_texture_copy(
    dst_desc: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC,
    dst_sub: u32,
    dst_origin: [u32; 3],
    src_desc: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC,
    src_sub: u32,
    source_box: Option<[u32; 6]>,
    block: BlockLayout,
) -> Option<StagedCopyPlan> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_BOX, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RESOURCE_DESC,
        D3D12_RESOURCE_DIMENSION_TEXTURE1D, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
        D3D12_SUBRESOURCE_FOOTPRINT, D3D12_TEXTURE_DATA_PITCH_ALIGNMENT,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

    if block.bytes == 0 || block.dim == 0 {
        return None;
    }
    if src_desc.SampleDesc.Count > 1 || dst_desc.SampleDesc.Count > 1 {
        return None;
    }
    if block.dim > 1
        && (src_desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE1D
            || dst_desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE1D)
    {
        return None;
    }
    let [src_w, src_h, src_d] = texture_subresource_extent(src_desc, src_sub)?;
    let [dst_w, dst_h, dst_d] = texture_subresource_extent(dst_desc, dst_sub)?;
    let block_u32 = u32::try_from(block.dim).ok()?;
    let src_aligned_w = src_w.checked_next_multiple_of(block_u32)?;
    let src_aligned_h = src_h.checked_next_multiple_of(block_u32)?;
    let dst_aligned_w = dst_w.checked_next_multiple_of(block_u32)?;
    let dst_aligned_h = dst_h.checked_next_multiple_of(block_u32)?;

    if !dst_origin[0].is_multiple_of(block_u32) || !dst_origin[1].is_multiple_of(block_u32) {
        return None;
    }

    let align_edge = |edge: u32, mip_extent: u32, aligned_extent: u32| -> Option<u32> {
        if edge > aligned_extent {
            return None;
        }
        if edge.is_multiple_of(block_u32) {
            Some(edge)
        } else if edge == mip_extent {
            Some(aligned_extent)
        } else {
            None
        }
    };

    let (copy_w, copy_h, copy_d, src_box) = match source_box {
        None => (src_aligned_w, src_aligned_h, src_d, None),
        Some([left, top, front, right, bottom, back]) => {
            if left >= right || top >= bottom || front >= back {
                return None;
            }
            if !left.is_multiple_of(block_u32) || !top.is_multiple_of(block_u32) || back > src_d {
                return None;
            }
            let aligned_right = align_edge(right, src_w, src_aligned_w)?;
            let aligned_bottom = align_edge(bottom, src_h, src_aligned_h)?;
            let copy_w = aligned_right.checked_sub(left)?;
            let copy_h = aligned_bottom.checked_sub(top)?;
            let copy_d = back.checked_sub(front)?;
            let normalized = if left == 0
                && top == 0
                && front == 0
                && aligned_right == src_aligned_w
                && aligned_bottom == src_aligned_h
                && back == src_d
            {
                None
            } else {
                Some(D3D12_BOX {
                    left,
                    top,
                    front,
                    right: aligned_right,
                    bottom: aligned_bottom,
                    back,
                })
            };
            (copy_w, copy_h, copy_d, normalized)
        }
    };

    if dst_origin[0].checked_add(copy_w)? > dst_aligned_w
        || dst_origin[1].checked_add(copy_h)? > dst_aligned_h
        || dst_origin[2].checked_add(copy_d)? > dst_d
    {
        return None;
    }

    let src_fmt = u32::try_from(src_desc.Format.0).ok()?;
    let dst_fmt = u32::try_from(dst_desc.Format.0).ok()?;
    let is_depth = |desc: &D3D12_RESOURCE_DESC, fmt: u32| {
        desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL) || matches!(fmt, 40 | 55)
    };
    if (is_depth(src_desc, src_fmt) || is_depth(dst_desc, dst_fmt))
        && (src_box.is_some()
            || dst_origin != [0, 0, 0]
            || copy_w != dst_aligned_w
            || copy_h != dst_aligned_h
            || copy_d != dst_d)
    {
        return None;
    }

    let blocks_x = u64::from(copy_w) / block.dim;
    let blocks_y = u64::from(copy_h) / block.dim;
    let row_bytes = blocks_x.checked_mul(block.bytes)?;
    let row_pitch_u64 =
        row_bytes.checked_next_multiple_of(u64::from(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT))?;
    let row_pitch = u32::try_from(row_pitch_u64).ok()?;
    let total_rows = blocks_y.checked_mul(u64::from(copy_d))?;
    let buffer_bytes = row_pitch_u64.checked_mul(total_rows)?;
    if buffer_bytes == 0 || buffer_bytes > isize::MAX as u64 {
        return None;
    }

    let make_footprint = |fmt: u32| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
        Offset: 0,
        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
            Format: DXGI_FORMAT(concrete_copy_format(fmt) as i32),
            Width: copy_w,
            Height: copy_h,
            Depth: copy_d,
            RowPitch: row_pitch,
        },
    };
    Some(StagedCopyPlan {
        src_footprint: make_footprint(src_fmt),
        dst_footprint: make_footprint(dst_fmt),
        src_box,
        buffer_bytes,
    })
}

struct TextureCopySide<'a> {
    title: This,
    host: &'a windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    desc: &'a windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC,
    subresource: u32,
}

/// Counts of cross-format texture copy routing outcomes since the previous
/// periodic report line.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StagedTextureCopyStats {
    pub(crate) staged: u64,
    pub(crate) refused: u64,
    pub(crate) no_buffer: u64,
    pub(crate) incompatible: u64,
}

const STAGED_COPY_STAGED: usize = 0;
const STAGED_COPY_REFUSED: usize = 1;
const STAGED_COPY_NO_BUFFER: usize = 2;
const STAGED_COPY_INCOMPATIBLE: usize = 3;

static STAGED_COPY_COUNTS: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];

fn record_staged_copy(counter: usize) {
    STAGED_COPY_COUNTS[counter].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Takes and zeroes the accumulated cross-format texture copy counters.
pub(crate) fn take_staged_texture_copy_stats() -> StagedTextureCopyStats {
    use std::sync::atomic::Ordering::Relaxed;
    StagedTextureCopyStats {
        staged: STAGED_COPY_COUNTS[STAGED_COPY_STAGED].swap(0, Relaxed),
        refused: STAGED_COPY_COUNTS[STAGED_COPY_REFUSED].swap(0, Relaxed),
        no_buffer: STAGED_COPY_COUNTS[STAGED_COPY_NO_BUFFER].swap(0, Relaxed),
        incompatible: STAGED_COPY_COUNTS[STAGED_COPY_INCOMPATIBLE].swap(0, Relaxed),
    }
}

fn format_staged_texture_copy_line(stats: StagedTextureCopyStats) -> Option<String> {
    (stats != StagedTextureCopyStats::default()).then(|| {
        format!(
            "  cross-format texture copies since the last line: {} staged, {} refused, {} no-buffer, {} incompatible (kept direct)",
            stats.staged, stats.refused, stats.no_buffer, stats.incompatible,
        )
    })
}

/// Logs periodic cross-format texture copy counters when any occurred since the
/// last report line.
pub(crate) fn staged_texture_copy_line() {
    if let Some(line) = format_staged_texture_copy_line(take_staged_texture_copy_stats()) {
        tracing::info!("{line}");
    }
}

fn note_refused_staged_texture_copy(
    src_format: i32,
    dst_format: i32,
    src_sub: u32,
    dst_sub: u32,
    dst_origin: [u32; 3],
    source_box: Option<[u32; 6]>,
) {
    record_staged_copy(STAGED_COPY_REFUSED);
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::warn!(
            src_format,
            dst_format,
            src_sub,
            dst_sub,
            ?dst_origin,
            ?source_box,
            "copies: invalid cross-format staged texture copy kept on direct path (said once)"
        );
    });
}

fn note_no_buffer_staged_texture_copy(bytes: u64, src_format: i32, dst_format: i32) {
    record_staged_copy(STAGED_COPY_NO_BUFFER);
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::warn!(
            bytes,
            src_format,
            dst_format,
            "copies: cross-format staged texture copy buffer allocation failed; kept on direct path (said once)"
        );
    });
}

fn note_incompatible_texture_copy(src_format: u32, dst_format: u32) {
    record_staged_copy(STAGED_COPY_INCOMPATIBLE);
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::warn!(
            src_format,
            dst_format,
            "copies: incompatible cross-format texture copy kept on direct path (said once)"
        );
    });
}

/// Plans a staged cross-format texture copy, allocates its intermediate buffer
/// with `allocate`, and invokes `record` if both succeed. Returns `true` when
/// staged, or `false` after counting `refused` or `no_buffer` so the caller can
/// fall back to direct `CopyTextureRegion`.
fn try_stage_cross_format_texture_copy<B>(
    dst_desc: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC,
    dst_sub: u32,
    dst_origin: [u32; 3],
    src_desc: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC,
    src_sub: u32,
    source_box: Option<[u32; 6]>,
    block: BlockLayout,
    allocate: impl FnOnce(u64) -> Option<B>,
    record: impl FnOnce(&StagedCopyPlan, B),
) -> bool {
    let Some(plan) = plan_staged_texture_copy(
        dst_desc,
        dst_sub,
        dst_origin,
        src_desc,
        src_sub,
        source_box,
        block,
    ) else {
        note_refused_staged_texture_copy(
            src_desc.Format.0,
            dst_desc.Format.0,
            src_sub,
            dst_sub,
            dst_origin,
            source_box,
        );
        return false;
    };
    let Some(through) = allocate(plan.buffer_bytes) else {
        note_no_buffer_staged_texture_copy(
            plan.buffer_bytes,
            src_desc.Format.0,
            dst_desc.Format.0,
        );
        return false;
    };
    record_staged_copy(STAGED_COPY_STAGED);
    record(&plan, through);
    true
}

/// Copies a subresource region between two incompatible-family textures of the
/// same block layout (`BC3 <-> BC7`, `BC1 <-> BC4`, etc.) via a transient
/// device-local intermediate buffer retained until list reset after GPU completion.
/// Returns `true` when the staged copy was recorded, or `false` after counting
/// `refused` / `no_buffer` so the caller falls back to direct `CopyTextureRegion`.
fn stage_cross_format_texture_copy(
    list: &crate::host::HostList,
    dst: TextureCopySide<'_>,
    dst_origin: [u32; 3],
    src: TextureCopySide<'_>,
    src_copy: &std::sync::Arc<crate::resource::HostTexture>,
    source_box: Option<[u32; 6]>,
    block: BlockLayout,
) -> bool {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_BOX, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_TEXTURE_COPY_LOCATION,
        D3D12_TEXTURE_COPY_LOCATION_0, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
    };

    try_stage_cross_format_texture_copy(
        dst.desc,
        dst.subresource,
        dst_origin,
        src.desc,
        src.subresource,
        source_box,
        block,
        |bytes| crate::host::host().and_then(|host| host.uav_buffer(crate::hostmem::Pool::Bind, bytes)),
        |plan, through| {
            crate::host::name(&through, || {
                format!(
                    "staged copy {}x{}x{} f{} to f{}",
                    plan.src_footprint.Footprint.Width,
                    plan.src_footprint.Footprint.Height,
                    plan.src_footprint.Footprint.Depth,
                    src.desc.Format.0,
                    dst.desc.Format.0
                )
            });
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::debug!(
                    src_format = src.desc.Format.0,
                    dst_format = dst.desc.Format.0,
                    width = plan.src_footprint.Footprint.Width,
                    height = plan.src_footprint.Footprint.Height,
                    depth = plan.src_footprint.Footprint.Depth,
                    bytes = plan.buffer_bytes,
                    "copies: staged incompatible texture copy through intermediate buffer (said once)"
                );
            });

            #[cfg(feature = "diagnostics")]
            if crate::texture::title_written(src.host) {
                crate::texture::used(src.title);
            }
            uses(list, src.title, COPY_SOURCE);
            uses(list, dst.title, COPY_DEST);
            crate::texture::host_written(dst.title);
            #[cfg(feature = "diagnostics")]
            list.note_op(|| {
                format!(
                    "staged copy to {:?} {}x{} f{} sub {} at {},{},{} from {:?} f{} sub {} box {:?} ({} bytes)",
                    dst.title,
                    dst.desc.Width,
                    dst.desc.Height,
                    dst.desc.Format.0,
                    dst.subresource,
                    dst_origin[0],
                    dst_origin[1],
                    dst_origin[2],
                    src.title,
                    src.desc.Format.0,
                    src.subresource,
                    plan.src_box,
                    plan.buffer_bytes
                )
            });

            // As for the copy in one step ([`copy_texture_region_snapshot`]).
            let behind = crate::poolsrv::there(list, src_copy, src.subresource..src.subresource + 1, None);
            crate::barriers::drop_covered::work(list);
            crate::barriers::dirty_stages::mark_copy(list);
            // SAFETY: `list` is an open host command list; `src.host` and `dst.host`
            // are live textures; `through` is a newly allocated device-local buffer in
            // `COMMON` state sized to `plan.buffer_bytes`, kept alive on `list` via
            // `list.keep(&through)` until list reset after GPU completion;
            // `transmute_copy` borrows the live COM pointers without changing refcounts;
            // `plan.src_box` and `dst_origin` were validated against both subresources.
            unsafe {
                let stage_dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&through),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: plan.src_footprint,
                    },
                };
                let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(src.host),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: src.subresource,
                    },
                };
                let stage_src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&through),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: plan.dst_footprint,
                    },
                };
                let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(dst.host),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: dst.subresource,
                    },
                };
                let src_box_ptr = plan.src_box.as_ref().map(|b| b as *const D3D12_BOX);
                list.list.ResourceBarrier(&[crate::host::transition(
                    &through,
                    D3D12_RESOURCE_STATE_COMMON,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )]);
                list.list
                    .CopyTextureRegion(&stage_dst, 0, 0, 0, &src_loc, src_box_ptr);
                list.list.ResourceBarrier(&[crate::host::transition(
                    &through,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                )]);
                list.list.CopyTextureRegion(
                    &dst_loc,
                    dst_origin[0],
                    dst_origin[1],
                    dst_origin[2],
                    &stage_src,
                    None,
                );
            }
            crate::poolsrv::back(list, &behind);
            list.keep(&through);
        },
    )
}

const COPY_FOOTPRINT: u32 = 1;

/// Snapshots a hair colour lookup table's CPU footprint on the recording thread
/// so thin-list deferred translation still sees the pre-reuse bytes when
/// `XIAOHU_HAIR_TABLE_SNAPSHOT=1`.
pub(super) fn snapshot_hair_footprint(dst: &CopyLocation, src: &CopyLocation) -> Option<Box<[u8]>> {
    if src.kind != COPY_FOOTPRINT
        || !crate::hairtables::should_snapshot(dst.kind == COPY_FOOTPRINT, dst.resource as usize)
    {
        return None;
    }
    let bytes = src.footprint.bytes()?;
    let len = usize::try_from(bytes).ok()?;
    let data = buffer_range(src.resource, src.footprint.offset, bytes)?;
    if crate::regions::owned(data as usize, len) {
        return None;
    }
    let mut snapshot = Vec::new();
    snapshot.try_reserve_exact(len).ok()?;
    snapshot.resize(len, 0);
    crate::host::fill_at_recording(snapshot.as_mut_ptr(), data, len);
    Some(snapshot.into_boxed_slice())
}

/// Texture to texture on the GPU; buffer to texture through an upload
/// buffer filled at submission. Texture to buffer (read back) is not done
/// yet.
extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    copy_texture_region_snapshot(this, dst, x, y, z, src, source_box, None);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn copy_texture_region_snapshot(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    snapshot: Option<&[u8]>,
) {
    lane_leave(this, "a copy");
    let _zone = xiaohu_tracy::zone_fine!("list: copy texture region");
    // With the barriers before and after it.
    maybe_cut(this, 3);
    use windows::Win32::Graphics::Direct3D12::{D3D12_BOX, D3D12_TEXTURE_COPY_LOCATION};
    use windows::core::Interface;
    const FOOTPRINT: u32 = COPY_FOOTPRINT;
    // SAFETY: the title passes both locations (null is tolerated).
    let (Some(list), Some(&dst), Some(&src)) = (host_for_state(this), unsafe { dst.as_ref() }, unsafe {
        src.as_ref()
    }) else {
        return;
    };
    list.leave_mesh();
    crate::barriers::before_buffer_copy(list);
    let Some((dst_copy, _)) = crate::resource::host_side(dst.resource) else {
        // Texture to buffer: a read back. The list copies the texels
        // into a host buffer of ours; once it has run they go to the
        // title's buffer (`HostList::defer_read_back`).
        // The title reads two tiny float targets back every frame (5x1
        // and 1x1 RGBA32F, 80 and 16 bytes: one run), and read a buffer
        // nobody wrote.
        static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let made = read_back(list, dst, x, y, z, src, source_box);
        if n <= 16 || n.is_multiple_of(4096) || made.is_err() {
            static REFUSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            if made.is_err() && REFUSED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 16 {
                return;
            }
            let source = crate::resource::host_resource(src.resource).map(|r| {
                // SAFETY: a live resource.
                let d = unsafe { r.GetDesc() };
                format!("{}x{} f{} mips {}", d.Width, d.Height, d.Format.0, d.MipLevels)
            });
            tracing::debug!(
                copies = n,
                made = ?made,
                source = ?source,
                source_kind = src.kind,
                destination_kind = dst.kind,
                destination_offset = dst.footprint.offset,
                destination_bytes = ?dst.footprint.bytes(),
                "copies: a texture to buffer copy (a read back)"
            );
        }
        return;
    };
    let to = &dst_copy.texture;
    // Only aligned, GPU-owned footprints can extend the previous run.
    if src.kind != FOOTPRINT {
        crate::barriers::flush_work(list);
    }
    if unlike(dst.resource, src.resource) {
        return;
    }
    let mut to_location = dst;
    if dst.kind != FOOTPRINT {
        let Some(host_sub) =
            map_host_subresource(dst.resource, &dst_copy, dst.footprint.offset as u32)
        else {
            static SKIPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = SKIPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if n <= 16 || n.is_multiple_of(1024) {
                tracing::debug!(
                    dst = ?dst.resource,
                    subresource = dst.footprint.offset as u32,
                    skipped = n,
                    "copies: destination subresource not held by host texture, skipped"
                );
            }
            return;
        };
        to_location.footprint.offset = u64::from(host_sub);
    }
    to_location.resource = to.as_raw().cast_const().cast();
    let host_box = (!source_box.is_null()).then(|| source_box.cast::<D3D12_BOX>());
    let mut from = src;
    let _upload; // keeps upload buffer alive while this call records it
    let _src_copy; // keeps source HostTexture alive while this call records it
    let mut finish_upload = crate::barriers::CopyEnd::Deferred;
    #[cfg(feature = "diagnostics")]
    let mut read = None;
    let mut same_host_legacy_src: Option<u32> = None;
    // What takes a source of `crate::poolsrv`'s back behind the copy.
    let mut behind = Vec::new();
    if src.kind == FOOTPRINT {
        let (Some(host), Some(bytes)) = (crate::host::host(), src.footprint.bytes()) else {
            return;
        };
        let Some(data) = buffer_range(src.resource, src.footprint.offset, bytes) else {
            return;
        };
        // Memory the GPU owns: from its host copy, on the card.
        let (buffer, offset) = if crate::regions::owned(data as usize, bytes as usize) {
            let dst_sub = copy_location_subresource(&to_location);
            let Some((placed, batched)) = owned_footprint_source(list, host, data as u64, bytes, &dst_copy, dst_sub) else {
                return;
            };
            finish_upload = batched;
            placed
        } else {
            crate::barriers::flush_work(list);
            let Some((buffer, staging)) = list.upload(host, bytes) else {
                return;
            };
            // The list owns this mapped D3D12 upload buffer. Wine can report
            // its address as MEM_FREE, so use the host-upload path.
            let snapshot = snapshot.filter(|s| s.len() == bytes as usize);
            let how = crate::hairtables::fill(
                snapshot.is_some(),
                || crate::hairtables::should_snapshot(dst.kind == FOOTPRINT, dst.resource as usize),
                || {
                    // SAFETY: `list` came from it above: one of our lists, recorded by this
                    // thread.
                    parts_write_to(unsafe { &*this.cast::<List>() }, data as u64, bytes)
                        || crate::host::flights_write(data as usize, (data as usize).saturating_add(bytes as usize))
                },
            );
            match (how, snapshot) {
                (crate::hairtables::Fill::Snapshot, Some(captured)) => {
                    // SAFETY: `staging` is a live upload allocation of `bytes` bytes
                    // owned by `list`, disjoint from the recording-thread snapshot.
                    unsafe { std::ptr::copy_nonoverlapping(captured.as_ptr(), staging, captured.len()) };
                }
                (crate::hairtables::Fill::Now, _) => list.fill_now(staging, data, bytes as usize),
                _ => list.defer_fill(staging, data, bytes as usize, crate::host::StepFrom::FillFootprint),
            }
            (buffer, 0)
        };
        from.resource = buffer.as_raw().cast_const().cast();
        from.footprint.offset = offset;
        #[cfg(feature = "diagnostics")]
        {
            // SAFETY: a live buffer.
            read = Some((unsafe { buffer.GetGPUVirtualAddress() } + offset, bytes));
        }
        _upload = buffer;
        uses(list, dst.resource, COPY_DEST);
    } else {
        let Some((src_copy, _)) = crate::resource::host_side(src.resource) else {
            return;
        };
        let texture = &src_copy.texture;
        let Some(src_host_sub) =
            map_host_subresource(src.resource, &src_copy, src.footprint.offset as u32)
        else {
            static SKIPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = SKIPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if n <= 16 || n.is_multiple_of(1024) {
                tracing::debug!(
                    src = ?src.resource,
                    subresource = src.footprint.offset as u32,
                    skipped = n,
                    "copies: source subresource not held by host texture, skipped"
                );
            }
            return;
        };
        if to.as_raw() != texture.as_raw()
            && copy_location_subresource(&dst).is_some()
            && copy_location_subresource(&src).is_some()
        {
            let dst_fmt = dst_copy.format();
            let src_fmt = src_copy.format();
            match texture_copy_route(src_fmt, dst_fmt) {
                TextureCopyRoute::Direct => {}
                TextureCopyRoute::Staged(block) => {
                    // SAFETY: `to` and `texture` are live D3D12 texture resources.
                    let (dst_desc, src_desc) = unsafe { (to.GetDesc(), texture.GetDesc()) };
                    // SAFETY: `source_box`, when non-null, points to a readable
                    // title `D3D12_BOX` (`[u32; 6]`), as required by
                    // `CopyTextureRegion`.
                    let src_box = unsafe { source_box.as_ref() }.copied();
                    let dst_host_sub = to_location.footprint.offset as u32;
                    list.leave_mesh();
                    if stage_cross_format_texture_copy(
                        list,
                        TextureCopySide {
                            title: dst.resource,
                            host: to,
                            desc: &dst_desc,
                            subresource: dst_host_sub,
                        },
                        [x, y, z],
                        TextureCopySide {
                            title: src.resource,
                            host: texture,
                            desc: &src_desc,
                            subresource: src_host_sub,
                        },
                        &src_copy,
                        src_box,
                        block,
                    ) {
                        return;
                    }
                }
                TextureCopyRoute::Incompatible => {
                    note_incompatible_texture_copy(src_fmt, dst_fmt);
                }
            }
        }
        from.footprint.offset = u64::from(src_host_sub);
        #[cfg(feature = "diagnostics")]
        if crate::texture::title_written(texture) {
            crate::texture::used(src.resource);
        }
        from.resource = texture.as_raw().cast_const().cast();
        if to.as_raw() == texture.as_raw() && dst.kind != FOOTPRINT {
            let dst_host_sub = to_location.footprint.offset as u32;
            if src_host_sub == dst_host_sub {
                // Same texture, same subresource: stage through a temporary GPU
                // buffer so overlapping regions and state transitions stay valid.
                stage_same_subresource_copy(
                    list,
                    &dst_copy,
                    dst.resource,
                    src_host_sub,
                    x,
                    y,
                    z,
                    host_box,
                );
                return;
            }
            if dst_copy.rest().is_some() {
                // Layer-owned legacy-barrier texture (`src_sub != dst_sub`):
                // calling `uses(src, COPY_SOURCE)` then `uses(dst, COPY_DEST)`
                // would overwrite the whole-resource state to `COPY_DEST`.
                // Bring the whole texture to `COPY_DEST` (preserving write
                // tracking in `HostList`), then bracket `src_sub` alone with
                // per-subresource `COPY_DEST -> COPY_SOURCE -> COPY_DEST`.
                list.uses(dst.resource, &dst_copy, COPY_DEST);
                same_host_legacy_src = Some(src_host_sub);
            } else {
                // Title texture using Enhanced Barriers (`rest().is_none()`):
                // `uses()` emits no legacy barriers; the title's own per-subresource
                // Enhanced Barriers already transitioned `src_sub` and `dst_sub`.
                uses(list, src.resource, COPY_SOURCE);
                uses(list, dst.resource, COPY_DEST);
            }
        } else {
            uses(list, src.resource, COPY_SOURCE);
            uses(list, dst.resource, COPY_DEST);
        }
        behind = crate::poolsrv::there(list, &src_copy, src_host_sub..src_host_sub + 1, None);
        _src_copy = src_copy;
    }
    crate::texture::host_written(dst.resource);
    #[cfg(feature = "diagnostics")]
    {
        let text = || {
            // SAFETY: a live texture; the box is the title's or null.
            let (d, b) = unsafe { (to.GetDesc(), host_box.map(|b| *b)) };
            format!(
                "copy to {:?} {}x{} f{} sub/kind {} at {x},{y},{z} from {:?} kind {} footprint {:?} box {b:?}",
                dst.resource,
                d.Width,
                d.Height,
                d.Format.0,
                dst.kind,
                src.resource,
                src.kind,
                (src.kind == FOOTPRINT).then_some(src.footprint)
            )
        };
        match read {
            Some(range) => list.note_read(text, range),
            None => list.note_op(text),
        }
    }
    const _: () = {
        assert!(size_of::<CopyLocation>() == size_of::<D3D12_TEXTURE_COPY_LOCATION>());
        assert!(
            std::mem::offset_of!(CopyLocation, footprint)
                == std::mem::offset_of!(D3D12_TEXTURE_COPY_LOCATION, Anonymous)
        );
        assert!(std::mem::offset_of!(crate::resource::PlacedFootprint, offset) == 0);
        assert!(size_of::<[u32; 6]>() == size_of::<D3D12_BOX>());
        assert!(align_of::<[u32; 6]>() == align_of::<D3D12_BOX>());
    };
    list.leave_mesh();
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_copy(list);
    if let Some(src_sub) = same_host_legacy_src {
        let to_src = subresource_transition(to, src_sub, COPY_DEST, COPY_SOURCE);
        let to_dst = subresource_transition(to, src_sub, COPY_SOURCE, COPY_DEST);
        // SAFETY: an open list, live texture tracked in `COPY_DEST`, bracketing
        // `src_sub` (`!= dst_sub`) to `COPY_SOURCE` and back to `COPY_DEST`.
        unsafe {
            list.list.ResourceBarrier(&[to_src]);
            list.list.CopyTextureRegion(
                (&raw const to_location).cast(),
                x,
                y,
                z,
                (&raw const from).cast(),
                host_box,
            );
            list.list.ResourceBarrier(&[to_dst]);
        }
        return;
    }
    // SAFETY: an open list; both locations in the host's layout, naming
    // live resources; the box is the title's (same layout).
    unsafe {
        list.list.CopyTextureRegion(
            (&raw const to_location).cast(),
            x,
            y,
            z,
            (&raw const from).cast(),
            host_box,
        )
    };
    crate::poolsrv::back(list, &behind);
    finish_upload.finish(list);
}

/// The buffer and offset a buffer-to-texture copy reads `bytes` of title
/// memory at `data` from, memory the GPU owns: its host copy, where the
/// offset suits a placed footprint (512 bytes); else a buffer of the list's
/// own the bytes are first copied into on the card. `None` (said once) if
/// there is no host copy.
fn owned_footprint_source(
    list: &crate::host::HostList,
    host: &crate::host::Host,
    data: u64,
    bytes: u64,
    dst_copy: &std::sync::Arc<crate::resource::HostTexture>,
    dst_sub: Option<u32>,
) -> Option<((windows::Win32::Graphics::Direct3D12::ID3D12Resource, u64), crate::barriers::CopyEnd)> {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT,
    };
    let Some(shadow) = crate::shadow::find(data, bytes).filter(|s| s.left(data) >= bytes) else {
        crate::regions::refused(crate::regions::Refused::Copy, data as usize, bytes as usize);
        return None;
    };
    shadow.refresh(list, data, bytes, crate::askwhy::Ask::sized(crate::askwhy::Who::CopySource, bytes));
    #[cfg(feature = "diagnostics")]
    crate::regions::on_card(0, data as usize, bytes as usize);
    let at = shadow.offset(data);
    let use_mixed = list.pending_barriers.batch_copies()
        || (crate::barriers::narrow_buffers() && !crate::perf_flags::scoped_barriers());
    if !use_mixed {
        crate::barriers::copy_buffers_before(list, &[&shadow.buffer], &[]);
        if at.is_multiple_of(u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT)) {
            return Some(((shadow.buffer.clone(), at), crate::barriers::CopyEnd::Deferred));
        }
    } else if at.is_multiple_of(u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT)) {
        let sides = buffer_side(&shadow, data, bytes)
            .zip(texture_side(dst_copy))
            .map(|(a, b)| [a, b]);
        let layout = dst_sub.and_then(|sub| copy_layout(list, dst_copy, sub));
        let batched = crate::barriers::mixed_copy(
            list,
            crate::barriers::CopySite::FootprintUpload,
            sides,
            &shadow.buffer,
            Some(&shadow),
            layout,
        );
        return Some(((shadow.buffer.clone(), at), batched));
    } else {
        crate::barriers::footprint_before(list);
    }
    let Some(through) = transient_copy_buffer(host, bytes) else {
        crate::regions::refused(crate::regions::Refused::Copy, data as usize, bytes as usize);
        return None;
    };
    // SAFETY: an open list; the range lies in the live copy (checked
    // above); `through` is fresh, so in the common state until this copy.
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_copy(list);
    unsafe {
        list.list.CopyBufferRegion(&through, 0, &shadow.buffer, at, bytes);
        list.list.ResourceBarrier(&[crate::host::transition(
            &through,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
    }
    list.keep(&through);
    Some((
        (through, 0),
        if list.pending_barriers.batch_copies() {
            crate::barriers::CopyEnd::Global(crate::barriers::CopySite::FootprintUpload)
        } else {
            crate::barriers::CopyEnd::Deferred
        },
    ))
}

/// `XIAOHU_TRANSIENT_COPY_HEAP` (alias `VICTORY_TRANSIENT_COPY_HEAP`, default OFF):
/// opt-in non-blocking card-heap reuse for transient copy bounce buffers
/// (`copy_owned`, `owned_footprint_source`).
fn transient_copy_heap() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let val = std::env::var("XIAOHU_TRANSIENT_COPY_HEAP")
            .or_else(|_| std::env::var("VICTORY_TRANSIENT_COPY_HEAP"))
            .ok();
        let on = matches!(
            val.as_deref().map(|s| s.trim().to_ascii_lowercase()).as_deref(),
            Some("1" | "on" | "true" | "yes")
        );
        if on {
            tracing::info!("transient copy heap reuse (XIAOHU_TRANSIENT_COPY_HEAP): on");
        }
        on
    })
}

/// A buffer on the card a copy goes through (`copy_owned`,
/// `owned_footprint_source`): when `XIAOHU_TRANSIENT_COPY_HEAP=1`, placed in
/// an existing `Kind::Card` heap of `crate::heaps` without locking-wait or
/// growth where it fits; else falls back to `Host::uav_buffer_scratch`. Its
/// bytes are not zeroed: both callers write the whole range they copy before
/// it is read, and keep it in the list (`HostList::keep`) until the list's
/// submission has finished.
fn transient_copy_buffer(
    host: &crate::host::Host,
    size: u64,
) -> Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
    if transient_copy_heap() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COMMON,
        };
        if let Some(buf) = crate::heaps::card_buffer_if_available(
            &host.device,
            crate::hostmem::Pool::Bind,
            size,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_FLAG_NONE,
        ) {
            return Some(buf);
        }
    }
    host.uav_buffer_scratch(crate::hostmem::Pool::Bind, size)
}

/// Records a texture to buffer copy (a read back) of [`copy_texture_region`]
/// into `list`, or says why not.
#[allow(clippy::too_many_arguments)] // the method's own arguments
fn read_back(
    list: &crate::host::HostList,
    dst: CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: CopyLocation,
    source_box: *const [u32; 6],
) -> Result<(), &'static str> {
    use windows::Win32::Graphics::Direct3D12::D3D12_BOX;
    use windows::core::Interface;
    const FOOTPRINT: u32 = 1;
    if dst.kind != FOOTPRINT || src.kind == FOOTPRINT {
        return Err("not a texture subresource into a placed footprint");
    }
    if (x, y, z) != (0, 0, 0) {
        return Err("a destination corner other than the footprint's");
    }
    let host = crate::host::host().ok_or("no host")?;
    let (footprint, [size, row, rows, pitch]) = dst.footprint.host_rows().ok_or("an unknown format")?;
    // The title's buffer holds every row at its own pitch.
    let bytes = pitch * (rows - 1) + row;
    let data = buffer_range(dst.resource, dst.footprint.offset, bytes).ok_or("a destination outside its buffer")?;
    // A buffer object of `crate::bufobj`'s class there leaves it: the texels
    // go to title memory.
    crate::bufobj::destination(data as usize, bytes as usize);
    let texture = crate::resource::host_resource(src.resource).ok_or("no host texture")?;
    // Memory the GPU owns: straight into its host copy, on the card, where
    // the title's rows are pitched as the host's and the offset suits a
    // placed footprint; else not made (said once).
    let owned = if crate::regions::owned(data as usize, bytes as usize) {
        use windows::Win32::Graphics::Direct3D12::D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT;
        let mut title = dst.footprint;
        title.offset = 0;
        let copy = crate::shadow::find(data as u64, bytes).filter(|s| s.left(data as u64) >= bytes);
        let Some(copy) = copy.filter(|c| {
            title == footprint && c.offset(data as u64).is_multiple_of(u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT))
        }) else {
            crate::regions::refused(crate::regions::Refused::ReadBack, data as usize, bytes as usize);
            return Err("into memory the GPU owns, with rows or an offset the host cannot copy to");
        };
        copy.refresh(list, data as u64, bytes, crate::askwhy::Ask::sized(crate::askwhy::Who::CopyDest, bytes as u64));
        copy.gpu_writes(list, data as u64, bytes);
        #[cfg(feature = "diagnostics")]
        crate::regions::on_card(data as usize, 0, bytes as usize);
        title.offset = copy.offset(data as u64);
        Some((copy, title))
    } else {
        None
    };
    if let Some((copy, placed)) = owned {
        let buffer = &copy.buffer;
        let use_mixed = list.pending_barriers.batch_copies()
            || (crate::barriers::narrow_buffers() && !crate::perf_flags::scoped_barriers());
        #[cfg(feature = "diagnostics")]
        if crate::texture::title_written(texture) {
            crate::texture::used(src.resource);
        }
        uses(list, src.resource, COPY_SOURCE);
        let mut from = src;
        from.resource = texture.as_raw().cast_const().cast();
        let mut to = dst;
        to.resource = buffer.as_raw().cast_const().cast();
        to.footprint = placed;
        let host_box = (!source_box.is_null()).then(|| source_box.cast::<D3D12_BOX>());
        let finish = if use_mixed {
            let source = crate::resource::host_copy_made(src.resource);
            let sides = source
                .as_deref()
                .and_then(texture_side)
                .zip(buffer_side(&copy, data as u64, bytes))
                .map(|(a, b)| [a, b]);
            if sides.is_none() {
                crate::barriers::flush_work(list);
            }
            let layout = source
                .as_ref()
                .and_then(|t| copy_layout(list, t, copy_location_subresource(&src)?));
            Some(crate::barriers::mixed_copy(
                list,
                crate::barriers::CopySite::ReadBack,
                sides,
                buffer,
                Some(&copy),
                layout,
            ))
        } else {
            crate::barriers::copy_buffers_before(list, &[], &[buffer]);
            None
        };
        crate::barriers::drop_covered::work(list);
        crate::barriers::dirty_stages::mark_copy(list);
        // SAFETY: an open list; both locations in the host's layout, naming
        // a live texture and the live host copy, which the list keeps; the
        // footprint lies in the copy (checked above); the box is the
        // title's.
        unsafe {
            list.list
                .CopyTextureRegion((&raw const to).cast(), 0, 0, 0, (&raw const from).cast(), host_box)
        };
        if let Some(finish) = finish {
            finish.finish(list);
        } else {
            crate::barriers::copy_buffers_after(list, &[], &[buffer]);
        }
        return Ok(());
    }
    crate::barriers::flush_work(list);
    let buffer = host.read_back_buffer(crate::hostmem::Pool::ReadBack, size).ok_or("no read-back buffer")?;
    #[cfg(feature = "diagnostics")]
    if crate::texture::title_written(texture) {
        crate::texture::used(src.resource);
    }
    uses(list, src.resource, COPY_SOURCE);
    let mut from = src;
    from.resource = texture.as_raw().cast_const().cast();
    let mut to = dst;
    to.resource = buffer.as_raw().cast_const().cast();
    to.footprint = footprint;
    let host_box = (!source_box.is_null()).then(|| source_box.cast::<D3D12_BOX>());
    #[cfg(feature = "diagnostics")]
    list.note_op(|| {
        format!(
            "read back of {:?} sub {} into buffer {:?}+{:#x}: {rows} rows of {row} bytes",
            src.resource, src.footprint.offset as u32, dst.resource, dst.footprint.offset
        )
    });
    // SAFETY: an open list; both locations in the host's layout (asserted
    // in `copy_texture_region`), naming a live texture and our buffer, which
    // the list keeps until it is reset; the box is the title's.
    list.leave_mesh();
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_copy(list);
    unsafe {
        list.list
            .CopyTextureRegion((&raw const to).cast(), 0, 0, 0, (&raw const from).cast(), host_box)
    };
    list.defer_read_back(buffer, data, [row as usize, rows as usize, pitch as usize]);
    Ok(())
}

/// What a copy of flattened `subresource` of a title-managed texture needs
/// from the barriers, by the subresource's current host layout (`None` where
/// the lookup found no such subresource).
enum CopyBracket {
    /// `subresource` names no subresource of the texture: no copy is
    /// recorded.
    Invalid,
    /// Its layout already holds the copy's read: no layout bracket.
    Unbracketed,
    /// Its layout must be taken to COPY_SOURCE (from this one) and back.
    Around(u32),
}

fn copy_bracket(layout: Option<u32>) -> CopyBracket {
    match layout {
        None => CopyBracket::Invalid,
        Some(layout) if crate::barriers::holds(layout, crate::barriers::ACCESS_COPY_SOURCE) => {
            CopyBracket::Unbracketed
        }
        Some(layout) => CopyBracket::Around(layout),
    }
}

/// The title's copy of a readback item's level, where it states it
/// (`gctx_copy_from_texture_memory_q`, `crate::copyback::buffers`
/// `item_copy`): subresource `subresource` of title texture `resource` into
/// the item's block `buffer` at `footprint`, recorded in title list `this`
/// where it stands, as a read back of [`copy_texture_region`]'s.
/// False if there is no list or host copy, or if `subresource` names no
/// subresource of the texture.
pub(crate) fn copy_into_block(
    this: This,
    resource: This,
    subresource: u32,
    buffer: &windows::Win32::Graphics::Direct3D12::ID3D12Resource,
    footprint: windows::Win32::Graphics::Direct3D12::D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) -> bool {
    use windows::Win32::Graphics::Direct3D12::*;
    let (Some(list), Some(copy)) = (host_for_state(this), crate::resource::host_copy(resource)) else {
        return false;
    };
    let texture = &copy.texture;
    // The title's `gctx_copy_from_texture_memory_q` uses `CopyMemoryToMemoryX`
    // on the console and may not transition the texture into a copy-source
    // layout first. For title-managed textures (`rest().is_none()`), bracket
    // with a layout transition to `COPY_SOURCE` (and back) when the texture's
    // current layout does not allow copy reads, or emit a copy-before barrier
    // otherwise so prior GPU writes (and DCC on AMD) are visible to
    // `CopyTextureRegion`. Layer-owned textures (`rest().is_some()`) are
    // transitioned by `uses` via `own_use`.
    let mut held_layout = None;
    let bracket = if copy.rest().is_none() {
        // A texture `crate::poolsrv` takes: the layout this list says, else
        // the submitted one where that is one it is read in. Any other (as it
        // was made, given up, a target's) means that a list not submitted yet
        // has it: no copy, as a barrier from a wrong layout must not be made.
        let layout = if copy.srv_exact() {
            use crate::barriers::{LAYOUT_COPY_SOURCE, LAYOUT_DIRECT_SHADER_RESOURCE, LAYOUT_UNDEFINED};
            match list.own_layout_of(&copy, subresource) {
                Some(own) => Some(own).filter(|&l| l != LAYOUT_UNDEFINED),
                None => copy
                    .layout_of(subresource)
                    .filter(|&l| l == LAYOUT_COPY_SOURCE || l == LAYOUT_DIRECT_SHADER_RESOURCE),
            }
        } else {
            list.layout_of_now(&copy, subresource)
        };
        match copy_bracket(layout) {
            CopyBracket::Invalid => return false,
            CopyBracket::Unbracketed => {
                held_layout = layout;
                None
            }
            CopyBracket::Around(l) => {
                if copy.srv_exact() {
                    // Another host queue may read it meanwhile.
                    list.note_bracket(&copy);
                }
                Some(crate::barriers::around(texture, [subresource, 0, 0, 0, 0, 0], l, crate::barriers::ACCESS_COPY_SOURCE))
            }
        }
    } else {
        None
    };
    crate::barriers::before_buffer_copy(list);
    #[cfg(feature = "diagnostics")]
    if crate::texture::title_written(texture) {
        crate::texture::used(resource);
    }
    if bracket.is_some() || copy.rest().is_some() {
        crate::barriers::flush_work(list);
    }
    list.leave_mesh();
    uses(list, resource, COPY_SOURCE);
    #[cfg(feature = "diagnostics")]
    list.note_op(|| format!("copy of {resource:?} sub {subresource} into a readback item's block"));
    let use_mixed = list.pending_barriers.batch_copies()
        || (crate::barriers::narrow_buffers() && !crate::perf_flags::scoped_barriers());
    let mut finish = None;
    if let Some([to_barrier, _]) = bracket {
        crate::barriers::record_textures(&list.list, &[to_barrier]);
    } else if copy.rest().is_none() {
        if use_mixed {
            use windows::core::Interface;
            // Block::make allocates a dedicated committed readback buffer.
            let sides = texture_side(&copy)
                .map(|src| [src, crate::barriers::CopySide::whole(buffer.as_raw() as usize)]);
            finish = Some(crate::barriers::mixed_copy(
                list,
                crate::barriers::CopySite::IntoBlock,
                sides,
                buffer,
                None,
                copy_layout(list, &copy, subresource),
            ));
        } else if let Some(l) = held_layout {
            crate::barriers::copy_texture_same_layout(
                list,
                texture,
                [subresource, 0, 0, 0, 0, 0],
                l,
                crate::barriers::ACCESS_COPY_SOURCE,
                true,
            );
        } else {
            crate::barriers::wait(list, crate::barriers::Wait::CopyBefore);
        }
    }
    // SAFETY: an open list; a live texture and our buffer, which the list
    // keeps until it is reset; the footprint lies in the buffer.
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_copy(list);
    unsafe {
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(buffer),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: subresource },
        };
        list.list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
    }
    if let Some([_, from_barrier]) = bracket {
        crate::barriers::record_textures(&list.list, &[from_barrier]);
    } else if copy.rest().is_none() {
        if let Some(finish) = finish {
            finish.finish(list);
        } else if let Some(l) = held_layout {
            crate::barriers::copy_texture_same_layout(
                list,
                texture,
                [subresource, 0, 0, 0, 0, 0],
                l,
                crate::barriers::ACCESS_COPY_SOURCE,
                false,
            );
        } else {
            crate::barriers::wait(list, crate::barriers::Wait::CopyAfter);
        }
    }
    list.keep(buffer);
    true
}

#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

fn resolve_extent(
    desc: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC,
    shape: [u32; 3],
    sub: u32,
) -> Result<[i32; 2], &'static str> {
    if !crate::barriers::subresource_in_range(shape, crate::barriers::WHOLE, sub) {
        return Err("subresource index out of range");
    }
    // Each array slice and depth/stencil plane repeats the same mip chain.
    let mip = sub % shape[0];
    const OVERFLOW: &str = "resolve extent overflow";
    let width = desc.Width.checked_shr(mip).ok_or(OVERFLOW)?;
    let height = desc.Height.checked_shr(mip).ok_or(OVERFLOW)?;
    Ok([
        i32::try_from(width.max(1)).map_err(|_| OVERFLOW)?,
        i32::try_from(height.max(1)).map_err(|_| OVERFLOW)?,
    ])
}

#[derive(Debug, PartialEq)]
enum ResolveDispatch {
    Full,
    Region(windows::Win32::Foundation::RECT),
}

fn resolve_dispatch(
    dst: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC,
    dst_shape: [u32; 3],
    dst_sub: u32,
    src: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC,
    src_shape: [u32; 3],
    src_sub: u32,
) -> Result<ResolveDispatch, &'static str> {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE2D;

    // Both commands resolve an MSAA texture into a single-sampled texture.
    if src.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || dst.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
    {
        return Err("non-Texture2D resource");
    }
    if src.SampleDesc.Count <= 1 || dst.SampleDesc.Count != 1 {
        return Err("invalid MSAA sample counts");
    }
    let dst_extent = resolve_extent(dst, dst_shape, dst_sub)?;
    let src_extent = resolve_extent(src, src_shape, src_sub)?;
    // ResolveSubresource requires matching base dimensions as well as matching mip extents.
    if dst.Width == src.Width
        && dst.Height == src.Height
        && dst.DepthOrArraySize == src.DepthOrArraySize
        && dst_extent == src_extent
    {
        return Ok(ResolveDispatch::Full);
    }
    Ok(ResolveDispatch::Region(windows::Win32::Foundation::RECT {
        left: 0,
        top: 0,
        right: dst_extent[0].min(src_extent[0]),
        bottom: dst_extent[1].min(src_extent[1]),
    }))
}

extern "system" fn resolve(
    this: This,
    dst: This,
    dst_sub: u32,
    src: This,
    src_sub: u32,
    format: u32,
) {
    lane_leave(this, "a resolve");
    let _zone = xiaohu_tracy::zone_fine!("list: resolve");
    // With the barriers before and after it.
    maybe_cut(this, 3);
    if let Some(list) = host_list(this)
        && let (Some(to), Some(from)) = (
            crate::resource::host_copy(dst),
            crate::resource::host_copy(src),
        )
    {
        use windows::Win32::Graphics::Direct3D12::D3D12_RESOLVE_MODE_AVERAGE;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
        const RESOLVE_DEST: u32 = 0x1000;
        const RESOLVE_SOURCE: u32 = 0x2000;
        if unlike(dst, src) {
            return;
        }
        // SAFETY: both host copies own their live textures.
        let (a, b) = unsafe { (to.texture.GetDesc(), from.texture.GetDesc()) };
        let dispatch = match resolve_dispatch(&a, to.shape(), dst_sub, &b, from.shape(), src_sub) {
            Ok(dispatch) => dispatch,
            Err(reason) => {
                static SKIPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                static ONCE: std::sync::Once = std::sync::Once::new();
                SKIPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                ONCE.call_once(|| {
                    tracing::warn!(
                        ?dst, dst_sub, ?src, src_sub,
                        "resolve: skipped due to {reason} (said once)"
                    );
                });
                return;
            }
        };
        list.leave_mesh();
        crate::barriers::flush(list);
        list.uses(dst, &to, RESOLVE_DEST);
        list.uses(src, &from, RESOLVE_SOURCE);
        crate::texture::host_written(dst);
        #[cfg(feature = "diagnostics")]
        list.note_op(|| format!("resolve {src:?} to {dst:?} format {format}"));
        let (to, from) = (&to.texture, &from.texture);
        let format = if crate::resource::stands_in(dst) {
            a.Format
        } else {
            DXGI_FORMAT(format as i32)
        };
        // SAFETY: the open list holds both textures. resolve_dispatch checked
        // the subresources and bounded any region by both selected mips.
        crate::barriers::drop_covered::work(list);
        crate::barriers::dirty_stages::mark_resolve(list);
        unsafe {
            match dispatch {
                ResolveDispatch::Full => list
                    .list
                    .ResolveSubresource(to, dst_sub, from, src_sub, format),
                ResolveDispatch::Region(rect) => list.list7.ResolveSubresourceRegion(
                    to,
                    dst_sub,
                    0,
                    0,
                    from,
                    src_sub,
                    Some(&rect),
                    format,
                    D3D12_RESOLVE_MODE_AVERAGE,
                ),
            }
        }
    }
}

#[repr(C)]
pub(crate) struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

/// Normalizes a single full-surface clear rectangle `[0, 0, Width, Height]` on
/// a 1-mip `TEXTURE2D` to `None` so D3D12 drivers can take hardware fast clears
/// (`XIAOHU_FULL_VIEW_CLEAR=1`). Multi-mip, non-2D, partial, or multi-rect
/// clears are left verbatim.
fn normalize_full_view_clear<'a>(
    desc: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC,
    rects: Option<&'a [windows::Win32::Foundation::RECT]>,
) -> Option<&'a [windows::Win32::Foundation::RECT]> {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE2D;
    let Some([rect]) = rects else {
        return rects;
    };
    if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.MipLevels == 1
        && rect.left == 0
        && rect.top == 0
        && u64::try_from(rect.right).ok() == Some(desc.Width)
        && u32::try_from(rect.bottom).ok() == Some(desc.Height)
    {
        return None;
    }
    rects
}

extern "system" fn clear_rtv(
    this: This,
    handle: u64,
    color: *const [f32; 4],
    count: u32,
    rects: *const Rect,
) {
    clear_rtv_with(this, crate::descriptor::rtv_record(handle), color, count, rects);
}

/// [`clear_rtv`] with the view the handle named at the call (`thin`).
fn clear_rtv_with(
    this: This,
    record: Option<crate::descriptor::RtvRecord>,
    color: *const [f32; 4],
    count: u32,
    rects: *const Rect,
) {
    lane_leave(this, "a clear");
    let _zone = xiaohu_tracy::zone_fine!("list: clear");
    maybe_cut(this, 1);
    let (Some(list), Some(record)) = (host_list(this), record)
    else {
        return;
    };
    let (Some(texture), Some(host)) = (
        crate::resource::host_resource(record.resource),
        crate::host::host(),
    ) else {
        return;
    };
    // SAFETY: the title passes four floats (null is tolerated).
    let Some(color) = (unsafe { color.as_ref() }) else {
        return;
    };
    let rects = (count > 0 && !rects.is_null()).then(|| {
        // SAFETY: the title passes `count` rectangles, laid out as the host's.
        unsafe { std::slice::from_raw_parts(rects.cast(), count as usize) }
    });
    let rects = if crate::perf_flags::full_view_clear() && rects.is_some_and(|r| r.len() == 1) {
        // SAFETY: a live resource.
        let d = unsafe { texture.GetDesc() };
        normalize_full_view_clear(&d, rects)
    } else {
        rects
    };
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || {
        // SAFETY: a live resource.
        let d = unsafe { texture.GetDesc() };
        format!(
            "clear colour of {:#x} {}x{} f{} to {color:?}, {count} rectangles",
            record.resource as usize, d.Width, d.Height, d.Format.0
        )
    });
    #[cfg(feature = "diagnostics")]
    crate::passrec::clear(list, record.resource as usize, || format!("colour to {color:?}, {count} rectangles"));
    const RENDER_TARGET: u32 = 0x4;
    crate::barriers::flush(list);
    let rtv = host.rtv(0, Some(texture), record.desc().as_ref());
    list.leave_mesh();
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_clear_rtv(list);
    // SAFETY: an open list, a fresh view of a live texture.
    unsafe {
        uses(list, record.resource, RENDER_TARGET);
        list.list.ClearRenderTargetView(rtv, color, rects);
    }
}

/// Depth (1) and stencil (2) bits accepted by `ClearDepthStencilView`.
/// Zero means neither plane is cleared and the call is a D3D12-invalid no-op.
fn dsv_clear_flags(flags: u32) -> Option<i32> {
    let clear = (flags & 3) as i32;
    (clear != 0).then_some(clear)
}

/// `ClearDepthStencilView(handle, flags, depth, stencil, count, rects)`;
/// flags: 1 depth, 2 stencil.
extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    clear_dsv_with(this, crate::descriptor::dsv_record(handle), flags, depth, stencil, count, rects);
}

/// [`clear_dsv`] with the view the handle named at the call (`thin`).
fn clear_dsv_with(
    this: This,
    record: Option<crate::descriptor::RtvRecord>,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    lane_leave(this, "a clear");
    let _zone = xiaohu_tracy::zone_fine!("list: clear");
    let Some(clear_flags) = dsv_clear_flags(flags) else {
        return;
    };
    maybe_cut(this, 1);
    use windows::Win32::Graphics::Direct3D12::D3D12_CLEAR_FLAGS;
    let (Some(list), Some(record)) = (host_list(this), record)
    else {
        return;
    };
    crate::barriers::flush(list);
    let (Some(texture), Some(host)) = (
        crate::resource::host_resource(record.resource),
        crate::host::host(),
    ) else {
        return;
    };
    let rects = (count > 0 && !rects.is_null()).then(|| {
        // SAFETY: the title passes `count` rectangles, laid out as the host's.
        unsafe { std::slice::from_raw_parts(rects.cast(), count as usize) }
    });
    let rects = if crate::perf_flags::full_view_clear() && rects.is_some_and(|r| r.len() == 1) {
        // SAFETY: a live resource.
        let d = unsafe { texture.GetDesc() };
        normalize_full_view_clear(&d, rects)
    } else {
        rects
    };
    #[cfg(feature = "diagnostics")]
    crate::capture::op(std::ptr::from_ref(list) as usize, || {
        // SAFETY: a live resource.
        let d = unsafe { texture.GetDesc() };
        format!(
            "clear depth of {:#x} {}x{} f{} flags {flags:#x} to {depth} stencil {stencil}, {count} rectangles",
            record.resource as usize, d.Width, d.Height, d.Format.0
        )
    });
    #[cfg(feature = "diagnostics")]
    crate::passrec::clear(list, record.resource as usize, || {
        format!("depth flags {flags:#x} to {depth} stencil {stencil}, {count} rectangles")
    });
    const DEPTH_WRITE: u32 = 0x10;
    list.leave_mesh();
    list.owed_target(record.resource);
    uses(list, record.resource, DEPTH_WRITE);
    if crate::resource::depth_and_unordered(record.resource) {
        crate::resource::DEPTH_UNORDERED[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    let dsv = host.dsv(texture, record.depth_desc().as_ref());
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_clear_dsv(list);
    // SAFETY: an open list, a fresh view of a live texture.
    unsafe {
        list.list
            .ClearDepthStencilView(dsv, D3D12_CLEAR_FLAGS(clear_flags), depth, stencil, rects)
    };
}

/// `CopyMemoryToMemoryX(destination, source, size, flags)`: GPU addresses
/// are title memory, copied at submission like buffer copies (if mapped).
extern "system" fn copy_memory(this: This, dst: u64, src: u64, len: u64, _flags: u32) {
    lane_leave(this, "a copy");
    let _zone = xiaohu_tracy::zone_fine!("list: copy memory");
    maybe_cut(this, 2);
    if let Some(list) = host_for_state(this)
        && dst != 0
        && src != 0
    {
        list.leave_mesh();
        crate::barriers::before_buffer_copy(list);
        if !copy_owned(list, dst, src, len) {
            crate::barriers::flush_work(list);
            let len = len as usize;
            list.defer(move || {
                if crate::texture::committed(src as *const u8, len)
                    && crate::texture::committed(dst as *const u8, len)
                {
                    // SAFETY: both ranges are committed title memory.
                    unsafe { std::ptr::copy(src as *const u8, dst as *mut u8, len) };
                }
            });
        }
    }
}

/// `DriverHintX(feature, value)`: no hints for the host.
extern "system" fn driver_hint(_: This, _feature: u64, _value: u64) -> u64 {
    0
}

/// `DispatchX` calls since the last report line, by the value of their
/// flags.
#[cfg(feature = "diagnostics")]
static DISPATCH_X: std::sync::Mutex<std::collections::BTreeMap<u32, u64>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Of the `DispatchX` calls with [`USE_THREAD_DIMENSIONS`] that reached the
/// host since the last report line: the threads they asked for and the
/// groups dispatched for them.
#[cfg(feature = "diagnostics")]
static DISPATCH_X_RUN: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// A `DispatchX` call with [`USE_THREAD_DIMENSIONS`] goes to the host: the
/// threads it asked for and the groups dispatched for it.
#[cfg(feature = "diagnostics")]
pub(crate) fn note_dispatch_x(threads: u64, groups: u64) {
    DISPATCH_X_RUN[0].fetch_add(threads, std::sync::atomic::Ordering::Relaxed);
    DISPATCH_X_RUN[1].fetch_add(groups, std::sync::atomic::Ordering::Relaxed);
}

/// The report's line of `DispatchX` calls by flags.
#[cfg(feature = "diagnostics")]
pub(crate) fn dispatch_x_line(frames: f64) {
    let by = std::mem::take(&mut *DISPATCH_X.lock().unwrap_or_else(|e| e.into_inner()));
    let by: Vec<String> = by.iter().map(|(flags, n)| format!("{flags:#x}: {:.1}", *n as f64 / frames)).collect();
    let [threads, groups] =
        [0, 1].map(|k| DISPATCH_X_RUN[k].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames);
    tracing::debug!(
        "  DispatchX calls per frame by their flags: [{}]; those with bit 5 (x y z count threads) that ran asked for \
         {threads:.1} threads and {groups:.1} groups were dispatched (each count divided by the program's group size, \
         rounded up)",
        by.join(", ")
    );
}

/// `COMPUTE_DISPATCH_INITIATOR.USE_THREAD_DIMENSIONS` in `DispatchX`'s
/// flags: x, y and z count threads, not thread groups; such a dispatch
/// runs the groups that hold the threads it counts.
const USE_THREAD_DIMENSIONS: u32 = 1 << 5;

/// `DispatchX(x, y, z, flags)`: a dispatch with the hardware's
/// `COMPUTE_DISPATCH_INITIATOR` bits in `flags` (the ray-tracing builder
/// dispatches this way). Of them [`USE_THREAD_DIMENSIONS`] is followed;
/// bit 15, waves of 32 lanes, is the program's own.
extern "system" fn dispatch_x(this: This, x: u32, y: u32, z: u32, flags: u32) {
    dispatch_x_mode::<false>(this, x, y, z, flags);
}
extern "system" fn dispatch_x_mode<const CAMERA: bool>(this: This, x: u32, y: u32, z: u32, flags: u32) {
    let _zone = xiaohu_tracy::zone_fine!("list: dispatch");
    #[cfg(feature = "diagnostics")]
    {
        *DISPATCH_X.lock().unwrap_or_else(|e| e.into_inner()).entry(flags).or_default() += 1;
    }
    state::dispatch_x_mode::<CAMERA>(this, x, y, z, flags & USE_THREAD_DIMENSIONS != 0);
}

/// `BeginQuery(heap, type, index)`: an occlusion query runs on the host
/// (`crate::query`).
extern "system" fn begin_query(this: This, heap: This, kind: u32, index: u32) {
    lane_leave(this, "a query");
    maybe_cut(this, 1);
    if let Some(host) = host_list(this) {
        host.leave_mesh();
        crate::query::begin(host, heap, kind, index);
    }
}

/// `EndQuery(heap, type, index)`, likewise.
extern "system" fn end_query(this: This, heap: This, kind: u32, index: u32) {
    lane_leave(this, "a query");
    if let Some(host) = host_list(this) {
        host.leave_mesh();
        crate::query::end(host, heap, kind, index);
    }
}

/// `ResolveQueryData(heap, type, first, count, buffer, offset)`: writes
/// each query's result into the buffer once the list has run. Occlusion
/// counts (0) of an occlusion heap are the answers the host counted
/// (`crate::query`), each as it is when this list has run: the lists that
/// counted them ran before it. Otherwise timestamps (type 2) are the GPU
/// clock then; occlusion counts of a heap the layer does not answer say a
/// million samples passed and binary occlusion (1) visible, so nothing is
/// culled by a query.
/// shortcut: timestamps, binary occlusion and pipeline statistics are not
/// run on the host GPU; their results are plausible values, not measured
/// ones (time spans come out as the submission's length). The title
/// resolves none of them.
/// Checked alignment and bounds test for `ResolveQueryData`:
/// `AlignedDestinationBufferOffset` must be 8-byte aligned and
/// `offset + count * elem_bytes <= size`.
fn resolve_range_fits(offset: u64, count: u64, elem_bytes: u64, size: u64) -> bool {
    if !offset.is_multiple_of(8) {
        return false;
    }
    count
        .checked_mul(elem_bytes)
        .and_then(|total| offset.checked_add(total))
        .is_some_and(|end| end <= size)
}

extern "system" fn resolve_queries(
    this: This,
    heap: This,
    kind: u32,
    first: u32,
    count: u32,
    buffer: This,
    offset: u64,
) {
    lane_leave(this, "a query");
    let _zone = xiaohu_tracy::zone_fine!("list: resolve queries");
    use crate::query::{BINARY_OCCLUSION as BINARY, OCCLUSION, PIPELINE_STATISTICS, TIMESTAMP};
    let Some((data, size)) = crate::resource::buffer_bytes(buffer) else {
        return;
    };
    if let Some((answers, at)) = crate::query::resolved(heap, kind, first, count) {
        if !resolve_range_fits(offset, at.len() as u64, 8, size) {
            return;
        }
        if let Some(list) = host_list(this) {
            list.queries().hold(answers);
        }
        for (i, &from) in at.iter().enumerate() {
            // SAFETY: inside the buffer, checked above.
            let to = unsafe { data.add((offset + i as u64 * 8) as usize) };
            defer_write(this, to as u64, Written::Answer(from), 8);
        }
        return;
    }
    let (what, bytes) = match kind {
        OCCLUSION => (Written::Value(1 << 20), 8),
        BINARY => (Written::Value(1), 8),
        TIMESTAMP => (Written::GpuTimestamp, 8),
        PIPELINE_STATISTICS => (Written::Value(0), 88),
        _ => (Written::Value(0), 16),
    };
    if !resolve_range_fits(offset, u64::from(count), bytes, size) {
        return;
    }
    for i in 0..u64::from(count) {
        // Wider results are written as 8-byte pieces.
        for piece in 0..bytes / 8 {
            // SAFETY: inside the buffer, checked above.
            let at = unsafe { data.add((offset + i * bytes + piece * 8) as usize) };
            let what = if piece == 0 { what } else { Written::Value(0) };
            defer_write(this, at as u64, what, 8);
        }
    }
}

/// IUnknown 3, object 4, device child 1, allocator 2.
static ALLOCATOR_FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<ALLOCATOR, 24>());
    f[0] = allocator_query as *const ();
    f[2] = allocator_release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    f[8] = allocator_reset as *const (); // 0x40
    f[9] = object::ignore as *const (); // 0x48 allocation callback
    Table(f)
};

extern "system" fn set_pipeline(this: This, pipeline: This) {
    let _zone = xiaohu_tracy::zone_fine!("list: set pipeline");
    crate::pipeline::bound(pipeline);
    set_state(this, |list, state| state.set_pipeline_on(list, pipeline));
}

/// Pipeline syncs `(flags, control, address, size)`: the cache
/// write-back or invalidate (vt+0x418 on newer lists) and the wait for
/// earlier work (vt+0x420) of the title's setup lists, and one cache action
/// a list after a texture is created.
/// The title orders no shader write before a read with a sync (it
/// uses barriers). The cache action records nothing (the host's barriers
/// make memory visible).
extern "system" fn sync_cache(this: This, flags: u32, control: u32, _address: u64, _size: u64) {
    #[cfg(feature = "diagnostics")]
    if let Some(list) = host_list(this) {
        crate::barriers::sync_seen(list, true, flags, control, "nothing recorded");
    }
    let _ = (this, flags, control);
}

/// The wait for earlier work of the pipeline syncs ([`sync_cache`]): a
/// global barrier ALL / COMMON to ALL / COMMON (`crate::barriers::sync_wait`).
extern "system" fn sync_wait(this: This, flags: u32, control: u32, _address: u64, _size: u64) {
    if !this.is_null() {
        // SAFETY: the title passes one of our lists.
        unsafe { &*this.cast::<List>() }.syncs.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    lane_leave(this, "a pipeline sync");
    charge(this, 1);
    if let Some(list) = host_list(this) {
        #[cfg(feature = "diagnostics")]
        crate::barriers::sync_seen(list, false, flags, control, "a global barrier ALL>ALL access COMMON>COMMON");
        crate::barriers::sync_wait(list);
        #[cfg(feature = "diagnostics")]
        crate::barriers::title_ordered_indirect(list);
    }
    let _ = (this, flags, control);
}

/// Reset with console flags `(allocator, pipeline, flags)`; the flags only
/// tune the console's command memory.
extern "system" fn reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    reset(this, allocator, pipeline)
}

/// Newer lists' 0x4a0 `(size, alignment) -> pointer`: memory the list
/// owns until it is reset, which the CPU writes and the GPU reads at the
/// same address; null on failure. The title's BVH builder puts
/// its instance descriptions and its per-geometry records there and binds
/// them as root views (and wrote through our old `E_NOTIMPL` as a
/// pointer). The block is ours, from our heap: the list's state is told
/// its range, and a root view bound inside it takes the block's bytes
/// (`crate::draw::State::upload_block`).
extern "system" fn allocate_upload(this: This, size: u32, alignment: u32) -> *mut u8 {
    let _zone = xiaohu_tracy::zone_fine!("list: allocate upload");
    // (both 32 bits wide: the upper halves of their registers are not the title's)
    let (size, align) = (u64::from(size), (alignment as usize).max(16));
    let Some(len) = usize::try_from(size).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let mut block = vec![0u8; len];
    let start = block.as_mut_ptr();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let at = unsafe { start.add(start.align_offset(align)) };
    // SAFETY: the title passes one of our lists.
    let uploads = unsafe { &(*this.cast::<List>()).uploads };
    // Moving the vector keeps its heap block where it is.
    uploads.lock().unwrap_or_else(|e| e.into_inner()).push(block);
    set_state(this, |_, s| s.upload_block(at as u64, size));
    at
}

/// Draw state the host has no use for (root signatures: ours come with
/// the pipeline; depth order and shading rate hints): any arguments,
/// nothing returned.
extern "system" fn ignored_state(_: This) {}

/// The title's draw state (decision 0007, step 3), kept for its draws or
/// set on the host list at once. Without a host GPU these do nothing.
mod state {
    use super::{This, set_state as with_state, with_work};
    use crate::draw::{IndexView, VertexView};
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

    /// `count` items at `items`, or none.
    fn items<'a, T>(items: *const T, count: u32) -> &'a [T] {
        if items.is_null() || count == 0 {
            return &[];
        }
        // SAFETY: the title passes `count` items.
        unsafe { std::slice::from_raw_parts(items, count as usize) }
    }

    pub(super) extern "system" fn topology(this: This, topology: u32) {
        super::charge(this, 1);
        with_state(this, |list, s| s.set_topology(list, topology));
    }
    pub(super) extern "system" fn viewports(
        this: This,
        count: u32,
        viewports: *const D3D12_VIEWPORT,
    ) {
        super::charge(this, 1);
        // (Through the draw state, which keeps them for the host list
        // that continues this one after a cut: `State::replay`.)
        with_state(this, |list, s| s.set_viewports(list, items(viewports, count)));
    }
    pub(super) extern "system" fn scissors(this: This, count: u32, rects: *const RECT) {
        super::charge(this, 1);
        with_state(this, |list, s| s.set_scissors(list, items(rects, count)));
    }
    pub(super) extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
        super::charge(this, 1);
        with_state(this, |list, s| {
            // SAFETY: the title passes four floats or null.
            s.set_blend_factor(list, unsafe { factor.as_ref() })
        });
    }
    pub(super) extern "system" fn stencil_ref(this: This, reference: u32) {
        super::charge(this, 1);
        with_state(this, |list, s| s.set_stencil_ref(list, reference));
    }
    pub(super) extern "system" fn depth_bounds(this: This, min: f32, max: f32) {
        super::charge(this, 1);
        with_state(this, |list, s| s.set_depth_bounds(list, min, max));
    }
    pub(super) extern "system" fn quad_mask(this: This, mask: u64) {
        with_state(this, |list, s| s.set_quad_mask_on(list, mask));
    }
    pub(super) extern "system" fn heaps(this: This, count: u32, heaps: *const This) {
        with_state(this, |list, s| s.set_heaps_on(list, items(heaps, count)));
    }
    pub(super) extern "system" fn compute_table(this: This, slot: u32, handle: u64) {
        let _zone = xiaohu_tracy::zone_fine!("list: table");
        with_state(this, |list, s| s.set_table_on(list, true, slot, handle));
    }
    pub(super) extern "system" fn graphics_table(this: This, slot: u32, handle: u64) {
        let _zone = xiaohu_tracy::zone_fine!("list: table");
        with_state(this, |list, s| s.set_table_on(list, false, slot, handle));
    }
    pub(super) extern "system" fn compute_constant(this: This, slot: u32, value: u32, offset: u32) {
        with_state(this, |list, s| s.set_constants_on(list, true, slot, &[value], offset));
    }
    pub(super) extern "system" fn graphics_constant(
        this: This,
        slot: u32,
        value: u32,
        offset: u32,
    ) {
        with_state(this, |list, s| s.set_constants_on(list, false, slot, &[value], offset));
    }
    pub(super) extern "system" fn compute_constants(
        this: This,
        slot: u32,
        count: u32,
        values: *const u32,
        offset: u32,
    ) {
        let _zone = xiaohu_tracy::zone_fine!("list: constants");
        with_state(this, |list, s| {
            s.set_constants_on(list, true, slot, items(values, count), offset)
        });
    }
    pub(super) extern "system" fn graphics_constants(
        this: This,
        slot: u32,
        count: u32,
        values: *const u32,
        offset: u32,
    ) {
        let _zone = xiaohu_tracy::zone_fine!("list: constants");
        with_state(this, |list, s| {
            s.set_constants_on(list, false, slot, items(values, count), offset)
        });
    }
    /// Root constant buffer, shader resource and unordered access views.
    pub(super) extern "system" fn compute_view(this: This, slot: u32, address: u64) {
        let _zone = xiaohu_tracy::zone_fine!("list: root view");
        #[cfg(feature = "diagnostics")]
        crate::writers::view(true, slot, address, false);
        with_state(this, |list, s| s.set_view_on(list, true, slot, address, 0));
    }
    pub(super) extern "system" fn graphics_view(this: This, slot: u32, address: u64) {
        let _zone = xiaohu_tracy::zone_fine!("list: root view");
        #[cfg(feature = "diagnostics")]
        crate::writers::view(false, slot, address, false);
        with_state(this, |list, s| s.set_view_on(list, false, slot, address, 0));
    }
    /// The size the engine's setter stored for a root view bound now on
    /// this thread (`crate::rootsize::bound`; 0: none, and always 0 on a
    /// build without the hooks): it goes with the view to the draws that
    /// use it. Diagnostics: the bind is counted, and with
    /// `XIAOHU_WRITERS=1` its binder noted, apart if the hooks are in and
    /// gave no size.
    pub(super) fn root_size(compute: bool, uav: bool, slot: u32, address: u64) -> u64 {
        let size = crate::rootsize::bound(compute, uav, slot, address);
        #[cfg(feature = "diagnostics")]
        {
            let sizeless = crate::rootsize::is_hooked() && address != 0 && size.is_none();
            crate::writers::view(compute, slot, address, sizeless);
        }
        size.unwrap_or(0)
    }
    /// Root shader resource and unordered access views have entries of
    /// their own: bound as the views above, with the size the engine has
    /// for a shader resource view (`crate::rootsize`).
    pub(super) extern "system" fn compute_srv(this: This, slot: u32, address: u64) {
        let _zone = xiaohu_tracy::zone_fine!("list: root view");
        let size = root_size(true, false, slot, address);
        with_state(this, |list, s| s.set_view_on(list, true, slot, address, size));
    }
    pub(super) extern "system" fn graphics_srv(this: This, slot: u32, address: u64) {
        let _zone = xiaohu_tracy::zone_fine!("list: root view");
        let size = root_size(false, false, slot, address);
        with_state(this, |list, s| s.set_view_on(list, false, slot, address, size));
    }
    pub(super) extern "system" fn compute_uav(this: This, slot: u32, address: u64) {
        let _zone = xiaohu_tracy::zone_fine!("list: root view");
        let size = root_size(true, true, slot, address);
        with_state(this, |list, s| s.set_view_on(list, true, slot, address, size));
    }
    pub(super) extern "system" fn graphics_uav(this: This, slot: u32, address: u64) {
        let _zone = xiaohu_tracy::zone_fine!("list: root view");
        let size = root_size(false, true, slot, address);
        with_state(this, |list, s| s.set_view_on(list, false, slot, address, size));
    }
    /// [`root_size`], for a call written down (`super::thin`): taken at the
    /// call, on the title's thread.
    pub(super) fn root_size_now(compute: bool, uav: bool, slot: u32, address: u64) -> u64 {
        root_size(compute, uav, slot, address)
    }
    /// A root shader resource or unordered access view with the size taken
    /// at its call (`super::thin`), as [`compute_srv`] and the others bind it.
    pub(super) fn root_view_sized(this: This, compute: bool, slot: u32, address: u64, size: u64) {
        let _zone = xiaohu_tracy::zone_fine!("list: root view");
        with_state(this, |list, s| s.set_view_on(list, compute, slot, address, size));
    }
    pub(super) extern "system" fn index_buffer(this: This, view: *const IndexView) {
        let _zone = xiaohu_tracy::zone_fine!("list: index buffer");
        // SAFETY: the title passes a view or null.
        with_state(this, |list, s| s.set_index_buffer_on(list, unsafe { view.as_ref() }));
    }
    pub(super) extern "system" fn vertex_buffers(
        this: This,
        start: u32,
        count: u32,
        views: *const VertexView,
    ) {
        let _zone = xiaohu_tracy::zone_fine!("list: vertex buffers");
        with_state(this, |list, s| {
            if views.is_null() {
                s.clear_vertex_buffers_on(list, start, count);
            } else {
                s.set_vertex_buffers_on(list, start, items(views, count));
            }
        });
    }
    /// [`vertex_buffers`] with whether views were given apart from where
    /// they are (`super::thin`: a copy of none may be no place at all).
    pub(super) fn vertex_buffers_given(this: This, start: u32, count: u32, views: *const VertexView, given: bool) {
        let _zone = xiaohu_tracy::zone_fine!("list: vertex buffers");
        with_state(this, |list, s| {
            if given {
                s.set_vertex_buffers_on(list, start, items(views, count));
            } else {
                s.clear_vertex_buffers_on(list, start, count);
            }
        });
    }
    /// The handles [`targets`] sets, as it reads them.
    pub(super) fn target_handles(count: u32, handles: *const u64, one_range: i32) -> Vec<u64> {
        if one_range != 0 && !handles.is_null() {
            // SAFETY: the title passes the first handle.
            let first = unsafe { *handles };
            (0..u64::from(count)).map(|i| first + 128 * i).collect()
        } else {
            items(handles, count).to_vec()
        }
    }
    /// [`targets`] with each view as it was at the call (`super::thin`).
    pub(super) fn targets_resolved(
        this: This,
        handles: &[u64],
        views: &[Option<crate::descriptor::RtvRecord>],
        depth: u64,
        depth_view: Option<crate::descriptor::RtvRecord>,
    ) {
        let _zone = xiaohu_tracy::zone_fine!("list: targets");
        super::charge(this, 2);
        with_state(this, |list, s| s.set_targets_resolved(list, handles, views, depth, depth_view));
    }
    /// `(count, handles, one range, depth)`: with one range, the handles
    /// follow the first at the render target view size (128 bytes).
    pub(super) extern "system" fn targets(
        this: This,
        count: u32,
        handles: *const u64,
        one_range: i32,
        depth: *const u64,
    ) {
        let _zone = xiaohu_tracy::zone_fine!("list: targets");
        // A copy of the handles, on the stack up to the eight targets a
        // list sets at most.
        let mut fixed = [0u64; 8];
        let more: Vec<u64>;
        let handles: &[u64] = if one_range != 0 && !handles.is_null() {
            // SAFETY: the title passes the first handle.
            let first = unsafe { *handles };
            match fixed.get_mut(..count as usize) {
                Some(fixed) => {
                    for (i, h) in fixed.iter_mut().enumerate() {
                        *h = first + 128 * i as u64;
                    }
                    fixed
                }
                None => {
                    more = (0..u64::from(count)).map(|i| first + 128 * i).collect();
                    &more
                }
            }
        } else {
            let given = items(handles, count);
            match fixed.get_mut(..given.len()) {
                Some(fixed) => {
                    fixed.copy_from_slice(given);
                    fixed
                }
                None => {
                    more = given.to_vec();
                    &more
                }
            }
        };
        // SAFETY: the title passes a handle or null.
        let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
        super::charge(this, 2);
        with_state(this, |list, s| s.set_targets(list, &handles, depth));
    }
    pub(super) extern "system" fn draw(
        this: This,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        draw_mode::<false>(this, vertices, instances, first, first_instance);
    }
    pub(super) extern "system" fn draw_mode<const CAMERA: bool>(
        this: This,
        vertices: u32,
        instances: u32,
        first: u32,
        first_instance: u32,
    ) {
        super::lane_leave(this, "a draw");
        let _zone = xiaohu_tracy::zone_fine!("list: draw");
        super::count_draw();
        super::maybe_cut(this, 4);
        super::with_work_draw(this, |list, s| {
            s.draw::<CAMERA>(list, vertices, instances, first, first_instance)
        });
    }
    pub(super) extern "system" fn dispatch(this: This, x: u32, y: u32, z: u32) {
        dispatch_mode::<false>(this, x, y, z);
    }
    pub(super) extern "system" fn dispatch_mode<const CAMERA: bool>(this: This, x: u32, y: u32, z: u32) {
        let _zone = xiaohu_tracy::zone_fine!("list: dispatch");
        super::count_dispatch();
        let here = super::lane_before(this);
        super::maybe_cut(this, 4);
        with_work(this, |list, s| s.dispatch::<CAMERA>(list, x, y, z, false));
        super::lane_after(this, here);
    }
    /// `DispatchX`; `threads`: x, y and z count threads.
    pub(super) fn dispatch_x_mode<const CAMERA: bool>(this: This, x: u32, y: u32, z: u32, threads: bool) {
        super::count_dispatch();
        let here = super::lane_before(this);
        super::maybe_cut(this, 4);
        with_work(this, |list, s| s.dispatch::<CAMERA>(list, x, y, z, threads));
        super::lane_after(this, here);
    }
    /// `DispatchMesh(x, y, z)` (the PC method of List6); the title's mesh
    /// programs take `x` groups only.
    pub(super) extern "system" fn dispatch_mesh(this: This, x: u32, y: u32, z: u32) {
        dispatch_mesh_mode::<false>(this, x, y, z);
    }
    pub(super) extern "system" fn dispatch_mesh_mode<const CAMERA: bool>(this: This, x: u32, y: u32, z: u32) {
        super::lane_leave(this, "a draw");
        let _zone = xiaohu_tracy::zone_fine!("list: mesh dispatch");
        super::count_draw();
        if y * z != 1 {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!(x, y, z, "mesh dispatches: one with y or z groups; only x is run (said once)"));
        }
        super::maybe_cut(this, super::list_cut_mesh());
        with_work(this, |list, s| s.dispatch_mesh::<CAMERA>(list, x));
    }
    /// `DispatchMeshX(x, flags, indirect arguments, payload)`.
    /// shortcut: dispatches whose group count is in GPU memory (indirect)
    /// are dropped; make them ExecuteIndirect when the title uses them.
    pub(super) extern "system" fn dispatch_mesh_x(
        this: This,
        x: u32,
        _flags: u64,
        indirect: u64,
        _payload: u64,
    ) {
        dispatch_mesh_x_mode::<false>(this, x, _flags, indirect, _payload);
    }
    pub(super) extern "system" fn dispatch_mesh_x_mode<const CAMERA: bool>(
        this: This,
        x: u32,
        _flags: u64,
        indirect: u64,
        _payload: u64,
    ) {
        super::lane_leave(this, "a draw");
        let _zone = xiaohu_tracy::zone_fine!("list: mesh dispatch");
        super::count_draw();
        if indirect != 0 {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| tracing::warn!("mesh dispatches: an indirect one dropped (said once)"));
            return;
        }
        super::maybe_cut(this, super::list_cut_mesh());
        with_work(this, |list, s| s.dispatch_mesh::<CAMERA>(list, x));
    }
    pub(super) extern "system" fn draw_indexed(
        this: This,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        draw_indexed_mode::<false>(this, indices, instances, first, base, first_instance);
    }
    pub(super) extern "system" fn draw_indexed_mode<const CAMERA: bool>(
        this: This,
        indices: u32,
        instances: u32,
        first: u32,
        base: i32,
        first_instance: u32,
    ) {
        super::lane_leave(this, "a draw");
        let _zone = xiaohu_tracy::zone_fine!("list: draw");
        super::count_draw();
        super::maybe_cut(this, 4);
        super::with_work_draw(this, |list, s| {
            s.draw_indexed::<CAMERA>(list, indices, instances, first, base, first_instance)
        });
    }
}

#[inline(always)]
fn count_draw() {
    // Only the debug report of attempted commands reads these counters.
    // Leave the native-frame and optional card timing measurements alone.
    if cfg!(feature = "diagnostics") {
        DRAWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    if crate::perf_flags::list_hot_inline() {
        static CARD_TIMES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *CARD_TIMES.get_or_init(crate::cardzones::times) {
            crate::framewaits::happened(crate::framewaits::Then::Draw);
        }
    } else {
        crate::framewaits::happened(crate::framewaits::Then::Draw);
    }
}

#[cold]
#[inline(never)]
fn log_dropped_indirect(signature: This, stride: u32, kind: u32, max: u32, address: Option<u64>, counted: bool) {
    INDIRECT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    static SEEN_FAST: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN_FAST.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&(signature as usize)) {
        seen.push(signature as usize);
        tracing::warn!(
            stride,
            kind,
            max,
            address = ?address.map(|a| format!("{a:#x}")),
            counted,
            "indirect execution: dropped (said once per signature)"
        );
    }
}

/// `ExecuteIndirect(signature, max count, arguments, offset, count buffer,
/// offset)`. The title's signatures (title+0x2479466)
/// hold one argument each: draw (stride 16), indexed draw (20), dispatch
/// (12), mesh dispatch (12), and the console's single-pass dispatch, type
/// 105 (stride 12: the three group counts; its flags live in the
/// signature, the title passes none), run as a plain dispatch. They run
/// through the host's indirect execution (`State::execute_indirect`).
/// The byte range read by a single-argument indirect signature of `kind`.
/// Padded records are allowed, but each record must contain its argument and
/// stay 4-byte aligned.
/// Normalize console single-pass dispatch to the D3D12 dispatch argument.
pub(crate) fn host_argument(kind: u32) -> u32 {
    if kind == 105 { 2 } else { kind }
}

fn indirect_record_bytes_kind(kind: u32, stride: u32, max: u32) -> Option<u64> {
    let minimum = crate::indirect::min_stride(host_argument(kind))?;
    if max == 0 || stride < minimum || !stride.is_multiple_of(4) {
        return None;
    }
    u64::from(stride).checked_mul(u64::from(max))
}

/// The byte range read by the supported single-argument host signatures.
fn indirect_record_bytes(args: &[[u32; 4]], stride: u32, max: u32) -> Option<u64> {
    let [[kind, ..]] = args else {
        return None;
    };
    indirect_record_bytes_kind(*kind, stride, max)
}

fn indirect_address(buffer: This, offset: u64, bytes: u64) -> Option<u64> {
    if !crate::resource::is_resource(buffer) {
        return None;
    }
    let (p, width) = crate::resource::buffer_bytes(buffer)?;
    indirect_buffer_address(p as u64, width, offset, bytes)
}

/// Validates an indirect arguments or count buffer offset and byte extent
/// against the buffer's own size without integer overflow.
fn indirect_buffer_address(base: u64, width: u64, offset: u64, bytes: u64) -> Option<u64> {
    if bytes == 0 || !offset.is_multiple_of(4) || offset.checked_add(bytes)? > width {
        return None;
    }
    let address = base.checked_add(offset)?;
    address.checked_add(bytes)?;
    Some(address)
}

/// What [`row_dispatched`] has to do behind an indirect dispatch.
enum RowStep {
    /// Nothing: not a dispatch of the row.
    None,
    /// The row is open and stays so.
    Goes,
    /// The dispatch was recorded into a host list of its own; this one, the
    /// row's, goes on.
    Front(Box<crate::host::HostList>),
}

/// Ahead of an indirect execution of list `this` (`crate::long_first`): at the
/// row's first dispatch the list goes on in a new host list, and for the long
/// one a host list stands ready that will run before the row's. Without the
/// switch, or if anything speaks against it, the execution is recorded where
/// it stands.
fn row_dispatch(this: This, kind: u32, max: u32, counted: bool) -> RowStep {
    if !crate::long_first::on() {
        return RowStep::None;
    }
    row_dispatch_with(this, kind == 2 && max == 1 && !counted, crate::pix::forward_enabled(), None, || {
        fresh_list_of(false)
    })
}

/// [`row_dispatch`]; `plain`: one dispatch without a count, `role`: its
/// program's, if known.
fn row_dispatch_with(
    this: This,
    plain: bool,
    forward_pix: bool,
    role: Option<crate::long_first::Role>,
    make_fresh: impl FnOnce() -> Option<Box<crate::host::HostList>>,
) -> RowStep {
    use crate::long_first::Role;
    if this.is_null() || !crate::perf_flags::list_state_unlocked() || forward_pix {
        return RowStep::None;
    }
    settle(this);
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time and is not submitted while it records.
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    if !plain {
        list.row.before = false;
        return RowStep::None;
    }
    let role = role.unwrap_or_else(|| list.state.get_mut().unwrap_or_else(|e| e.into_inner()).long_first_role());
    let before = std::mem::replace(&mut list.row.before, role == Role::Before);
    let Some(current) = list.host.as_deref() else {
        return RowStep::None;
    };
    if role == Role::Head && before && !current.is_compute() && !crate::query::is_open(current) {
        // What is still to be ordered belongs ahead of the row.
        crate::drawpairs::interrupt(current);
        crate::indirect_coalesce::flush(current);
        crate::barriers::flush(current);
        if !current.untouched() || current.noted_a_barrier() {
            let Some(fresh) = make_fresh() else {
                return RowStep::None;
            };
            // No query is open: nothing to hand over.
            crate::query::hand_over(current);
            current.close();
            if let Some(done) = list.host.replace(fresh) {
                let waits = std::mem::take(&mut list.gate);
                list.earlier.push(Part { waits, host: done });
            }
            list.cut_units = CUT_REPLAY;
            if let Some(host) = list.host.as_deref() {
                list.state.get_mut().unwrap_or_else(|e| e.into_inner()).replay(host);
            }
        }
        if let Some(host) = list.host.as_deref() {
            list.row.at = (list.earlier.len(), std::ptr::from_ref(host) as usize);
        }
        return RowStep::Goes;
    }
    if !list.row.holds(list.earlier.len(), std::ptr::from_ref(current) as usize) {
        return RowStep::None;
    }
    if role != Role::Long {
        return RowStep::Goes;
    }
    if current.noted_a_barrier() || crate::query::is_open(current) {
        crate::long_first::count(false);
        return RowStep::Goes;
    }
    let Some(fresh) = make_fresh() else {
        crate::long_first::count(false);
        return RowStep::Goes;
    };
    let Some(rest) = list.host.replace(fresh) else {
        return RowStep::None;
    };
    if let Some(front) = list.host.as_deref() {
        list.state.get_mut().unwrap_or_else(|e| e.into_inner()).replay(front);
    }
    RowStep::Front(rest)
}

/// Behind that execution: the row stays open, and a host list of the long
/// dispatch's own is closed and put before the row's, with the waits the
/// row's stood behind.
fn row_dispatched(this: This, step: RowStep) {
    if matches!(step, RowStep::None) {
        return;
    }
    // SAFETY: as in `row_dispatch_with`.
    let list = unsafe { &mut *this.cast_mut().cast::<List>() };
    if let RowStep::Front(rest) = step {
        if let Some(front) = list.host.replace(rest) {
            crate::indirect_coalesce::flush(&front);
            crate::barriers::flush(&front);
            front.close();
            let waits = std::mem::take(&mut list.gate);
            // What the lanes start or wait for ahead of the row now stands ahead of this list.
            if let Some(row) = list.host.as_deref() {
                let mut ahead = [0; 2];
                row.lane.places(&mut ahead);
                row.lane.clear();
                front.lane.fork(ahead[0]);
                front.lane.join(ahead[1]);
            }
            list.earlier.push(Part { waits, host: front });
            list.row.at.0 = list.earlier.len();
            crate::long_first::count(true);
        }
        if let Some(host) = list.host.as_deref() {
            list.state.get_mut().unwrap_or_else(|e| e.into_inner()).replay(host);
        }
    }
    list.row.open.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// shortcut: signatures that change root arguments are dropped (logged
/// once per signature).
extern "system" fn execute_indirect(
    this: This,
    signature: This,
    max: u32,
    arguments: This,
    offset: u64,
    count: This,
    count_offset: u64,
) {
    execute_indirect_mode::<false>(this, signature, max, arguments, offset, count, count_offset);
}
extern "system" fn execute_indirect_mode<const CAMERA: bool>(
    this: This,
    signature: This,
    max: u32,
    arguments: This,
    offset: u64,
    count: This,
    count_offset: u64,
) {
    let here = if !crate::lanes::on() || max == 0 {
        None
    } else if dispatches(signature) {
        lane_before(this)
    } else {
        lane_leave(this, "a draw");
        None
    };
    execute_indirect_here::<CAMERA>(this, signature, max, arguments, offset, count, count_offset);
    lane_after(this, here);
}

fn execute_indirect_here<const CAMERA: bool>(
    this: This,
    signature: This,
    max: u32,
    arguments: This,
    offset: u64,
    count: This,
    count_offset: u64,
) {
    let _zone = xiaohu_tracy::zone_fine!("list: ExecuteIndirect");
    if max == 0 {
        return;
    }
    count_draw();
    let mode = crate::perf_flags::fast_indirect();
    if mode != crate::perf_flags::SwitchMode::Off
        && let Some((kind, stride, sig_cell)) = crate::signature::cached_single(signature)
    {
        let (address, counter) = {
            let _z = xiaohu_tracy::zone_fine!("exec_ind: layout_addrs");
            let address = indirect_record_bytes_kind(kind, stride, max).and_then(|bytes| {
                crate::resource::buffer_bytes(arguments)
                    .and_then(|(p, width)| indirect_buffer_address(p as u64, width, offset, bytes))
            });
            let counter = if count.is_null() {
                None
            } else {
                crate::resource::buffer_bytes(count)
                    .and_then(|(p, width)| indirect_buffer_address(p as u64, width, count_offset, 4))
            };
            (address, counter)
        };
        let mut outcome = crate::draw::IndirectOutcome::Dropped;
        if let Some(address) = address
            && (count.is_null() || counter.is_some())
        {
            if crate::perf_flags::list_hot_inline() {
                static INDIRECT_CUT_ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                if *INDIRECT_CUT_ON.get_or_init(|| crate::intelgen::intel_indirect_cut() && list_cut() != 0) {
                    maybe_cut(this, indirect_cut_units(kind, list_cut_mesh()));
                }
            } else if crate::intelgen::intel_indirect_cut() {
                maybe_cut(this, indirect_cut_units(kind, list_cut_mesh()));
            }
            let row = row_dispatch(this, kind, max, counter.is_some());
            with_work_indirect(this, |list, s| {
                outcome = s.execute_indirect_with_sig::<CAMERA>(list, (kind, stride, max), address, counter, Some(sig_cell));
            });
            row_dispatched(this, row);
        }
        if !outcome.is_dropped() {
            return;
        }
        log_dropped_indirect(signature, stride, kind, max, address, !count.is_null());
        return;
    }
    let (stride, args, address, counter) = {
        let _z = xiaohu_tracy::zone_fine!("exec_ind: layout_addrs");
        let Some((stride, args)) = crate::signature::layout(signature) else {
            return;
        };
        let address = indirect_record_bytes(args, stride, max).and_then(|bytes| {
            crate::resource::buffer_bytes(arguments)
                .and_then(|(p, width)| indirect_buffer_address(p as u64, width, offset, bytes))
        });
        let counter = crate::resource::buffer_bytes(count)
            .and_then(|(p, width)| indirect_buffer_address(p as u64, width, count_offset, 4));
        (stride, args, address, counter)
    };
    let mut outcome = crate::draw::IndirectOutcome::Dropped;
    if let ([[kind, ..]], Some(address)) = (args, address)
        && (count.is_null() || counter.is_some())
    {
        const DISPATCH: u32 = 2;
        const DISPATCH_SINGLE: u32 = 105;
        let kind = if *kind == DISPATCH_SINGLE { DISPATCH } else { *kind };
        maybe_cut(this, indirect_cut_units(kind, list_cut_mesh()));
        let row = row_dispatch(this, kind, max, counter.is_some());
        with_work_indirect(this, |list, s| {
            outcome = s.execute_indirect_with_sig::<CAMERA>(list, (kind, stride, max), address, counter, None);
        });
        row_dispatched(this, row);
    } else {
        #[cfg(feature = "diagnostics")]
        crate::pipeline::note_why(format!(
            "indirect signature {args:?}: arguments in a buffer {}, count in a buffer {}",
            address.is_some(),
            count.is_null() || counter.is_some()
        ));
    }
    if !outcome.is_dropped() {
        return;
    }
    INDIRECT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    static SEEN: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&(signature as usize)) {
        seen.push(signature as usize);
        tracing::warn!(
            stride,
            ?args,
            max,
            address = ?address.map(|a| format!("{a:#x}")),
            counted = !count.is_null(),
            "indirect execution: dropped (said once per signature)"
        );
    }
}

/// Indirect executions dropped since the last call.
pub(crate) fn take_indirect() -> u64 {
    INDIRECT.swap(0, std::sync::atomic::Ordering::Relaxed)
}
static INDIRECT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
fn count_dispatch() {
    if cfg!(feature = "diagnostics") { DISPATCHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed); }
}
static DRAWS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static DISPATCHES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Draws (any kind, mesh and indirect included) and compute dispatches
/// recorded since the last call.
pub(crate) fn take_counts() -> (u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    (DRAWS.swap(0, Relaxed), DISPATCHES.swap(0, Relaxed))
}

/// A GPU wait for a memory value: the list's commands after it run when
/// the 32 or 64 bits at `address` (masked by `mask`) compare as asked with
/// `reference`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ValueWait {
    address: u64,
    comparison: u32,
    reference: u64,
    mask: u64,
    wide: bool,
}

impl ValueWait {
    #[cfg(test)]
    pub(crate) fn for_test(address: u64, comparison: u32, reference: u64, mask: Option<u32>) -> Self {
        Self {
            address,
            comparison,
            reference,
            mask: mask.map_or(u64::MAX, u64::from),
            wide: mask.is_none(),
        }
    }

    /// Whether the memory holds what is waited for now.
    /// shortcut: the comparison codes are taken to be the comparison
    /// functions' (1 never .. 8 always, value against reference); one not
    /// known counts as met, and so does memory that is not mapped.
    ///
    /// The value is read through the kernel, which reports memory that is
    /// not there instead of faulting (as the copies of title memory are
    /// read, `crate::host::copy_mapped`). Asking Windows first whether the
    /// memory is committed (`VirtualQuery`) walks the page tables to the
    /// end of the region: the title keeps these values in a 1.1 GB
    /// allocation (0xd00000000), where one question took about 8 ms, and a
    /// queue asks at every submission and every signal, for each queue that
    /// stands at a wait (the title has five queues). That was
    /// 1.0-2.2 s of every cutscene frame on the thread that submits (several
    /// runs: "between its submissions ... kernel"; 47 of 110 looks at
    /// that thread in one run found it in this question).
    pub(crate) fn met(&self) -> bool {
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        let met = self.holds();
        #[cfg(feature = "diagnostics")]
        {
            use crate::copystat::{C, add};
            add(C::WaitChecks, 1);
            add(C::WaitCheckNs, started.elapsed().as_nanos() as u64);
        }
        met
    }

    fn holds(&self) -> bool {
        let bytes = if self.wide { 8 } else { 4 };
        if self.address == 0 {
            return true;
        }
        // The low `bytes` bytes; the rest stays zero.
        let mut raw = [0u8; 8];
        if !crate::host::read_into(self.address as *const u8, &mut raw[..bytes]) {
            return true;
        }
        self.holds_for(u64::from_le_bytes(raw))
    }

    /// The value at the address now (its low half for a 32-bit wait), if
    /// the memory is there: for the stall report.
    pub(crate) fn now(&self) -> Option<u64> {
        let bytes = if self.wide { 8 } else { 4 };
        let mut raw = [0u8; 8];
        (self.address != 0 && crate::host::read_into(self.address as *const u8, &mut raw[..bytes]))
            .then(|| u64::from_le_bytes(raw))
    }

    /// Where the value waited for is: address and bytes.
    pub(crate) fn place(&self) -> (usize, usize) {
        (self.address as usize, if self.wide { 8 } else { 4 })
    }

    /// Whether the wait is met with `value` at its address (its low half
    /// for a 32-bit wait), bitwise ANDed with `self.mask` before comparing
    /// against `self.reference`: `(value & mask) <op> reference`.
    pub(crate) fn holds_for(&self, value: u64) -> bool {
        let (value, reference) = if self.wide {
            (value & self.mask, self.reference)
        } else {
            let mask = self.mask & 0xFFFF_FFFF;
            ((value & 0xFFFF_FFFF) & mask, self.reference & 0xFFFF_FFFF)
        };
        match self.comparison {
            1 => false,
            2 => value < reference,
            3 => value == reference,
            4 => value <= reference,
            5 => value > reference,
            6 => value != reference,
            7 => value >= reference,
            _ => true,
        }
    }
}

fn wait_for(this: This, address: u64, comparison: u32, reference: u64, mask: u64, wide: bool) {
    let _zone = xiaohu_tracy::zone_fine!("list: wait for a memory value");
    lane_leave(this, "a wait");
    if let Some(list) = host_list(this) {
        crate::barriers::flush(list);
    }
    let wait = ValueWait {
        address,
        comparison,
        reference,
        mask,
        wide,
    };
    static SEEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if SEEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 12 {
        tracing::debug!(
            address = format_args!("{address:#x}"),
            comparison,
            reference,
            mask = format_args!("{mask:#x}"),
            wide,
            met = wait.met(),
            "command lists: a list waits for a memory value"
        );
    }
    #[cfg(feature = "diagnostics")]
    if let Some(host) = host_list(this) {
        crate::capture::op(std::ptr::from_ref(host) as usize, || {
            format!(
                "WAIT VALUE at {address:#x} comparison {comparison} reference {reference:#x} mask {mask:#x} wide {wide} met {}",
                wait.met()
            )
        });
    }
    // The list is cut here, and the wait stands before what follows.
    cut(this, wait);
}
/// Xbox `Wait32BitValueX(Address, Comparison, Value, Mask, Flags)`: 6-argument ABI
/// comparing `(*Address & Mask) <Comparison> Value`.
extern "system" fn wait_value(
    this: This,
    address: u64,
    comparison: u32,
    reference: u32,
    mask: u32,
    _flags: u32,
) {
    wait_for(this, address, comparison, u64::from(reference), u64::from(mask), false);
}
extern "system" fn wait_value64(this: This, address: u64, comparison: u32, reference: u64) {
    wait_for(this, address, comparison, reference, u64::MAX, true);
}

/// The enhanced barriers `(group count, groups)`: the title's barrier
/// groups, PC `D3D12_BARRIER_GROUP`s of buffer and texture barriers,
/// passed to the host: the buffer barriers as global barriers with their
/// syncs and accesses, the texture barriers on the textures' host copies,
/// which are in the layouts the title states (`crate::barriers`).
extern "system" fn barrier_groups(this: This, count: u32, groups: *const u8) {
    let _zone = xiaohu_tracy::zone_fine!("list: barrier groups");
    // Diagnostics: counted.
    #[cfg(feature = "diagnostics")]
    if count > 0 {
        crate::copystat::add(crate::copystat::C::WaitsForGroups, 1);
    }
    if count > 0 && crate::lanes::on() && !crate::barriers::compute_groups(count, groups) {
        lane_leave(this, "a barrier of the graphics stages");
    }
    if count > 0 && list_cut() > 0 {
        let records = crate::barriers::records_in(count, groups);
        let most = part_most(list_cut(), CUT_CALL_MOST);
        if records > most {
            crate::barriers::title_groups_in_parts(count, groups, most, |units| {
                maybe_cut(this, units);
                let list = host_for_barriers(this)?;
                list.leave_mesh();
                Some(list)
            });
            // (The full barrier it starts with orders execute-indirect too.)
            if let Some(list) = host_for_barriers(this) {
                if crate::indirect_batch::light_on() {
                    crate::indirect_batch::ordered_write(list);
                } else {
                    crate::indirect_batch::ordered(list);
                }
                #[cfg(feature = "diagnostics")]
                crate::barriers::title_ordered_indirect(list);
            }
            return;
        }
        maybe_cut(this, records.max(1));
    }
    if count > 0
        && let Some(list) = host_for_barriers(this)
    {
        crate::fill_waits::title_barrier(list, count, groups);
        let order = crate::barriers::title_groups(list, count, groups);
        crate::fill_waits::title_barrier_done(list);
        // The batch clamp's open stretch ends at a barrier that orders
        // execute-indirect (`crate::indirect_batch`).
        if crate::indirect_batch::light_on() {
            if crate::indirect_batch::ends_stretch(order.from_write, order.from_buffer, list.is_fed_dirty()) {
                crate::indirect_batch::ordered_write(list);
            }
        } else if order.any {
            crate::indirect_batch::ordered(list);
        }
        #[cfg(feature = "diagnostics")]
        if order.any {
            crate::barriers::title_ordered_indirect(list);
        }
    }
}

/// The bottom-of-pipe value writes `(address, value, flush, flags)`, 32 and
/// 64 bits: made when the work recorded before them has run. Flag 1 writes
/// the GPU timestamp instead (64-bit form), flag 2 the system timestamp.
///
/// A value write into memory a value wait has named ends its host list
/// there ([`end_at_write`]): a queue waiting for it goes on when the work
/// recorded before it has run. Every write is stored in title memory when
/// its flight has run, later than its place and never earlier; for the
/// others that is all there is, which none of their readers can tell: no
/// queue waits for them, and the title's CPU reads them without a fence
/// (the clocks a few frames later for its frame statistics, the
/// watchdog's location markers at a crash).
extern "system" fn write32(this: This, address: u64, value: u32, _flush: u32, _flags: u32) {
    crate::queues::write(crate::queues::WRITE_VALUE32);
    value_written(this, address, u64::from(value));
    write_value(this, address, Written::Value(u64::from(value)), 4);
}
extern "system" fn write64(this: This, address: u64, value: u64, _flush: u32, flags: u32) {
    const GPU_TIMESTAMP: u32 = 1;
    const SYSTEM_TIMESTAMP: u32 = 2;
    let what = match flags {
        GPU_TIMESTAMP => Written::GpuTimestamp,
        SYSTEM_TIMESTAMP => Written::SystemTimestamp,
        _ => Written::Value(value),
    };
    crate::queues::write(match what {
        Written::GpuTimestamp => crate::queues::WRITE_GPU_CLOCK,
        Written::SystemTimestamp => crate::queues::WRITE_SYSTEM_CLOCK,
        _ => crate::queues::WRITE_VALUE64,
    });
    if let Written::Value(value) = what {
        value_written(this, address, value);
        write_value(this, address, what, 8);
    } else {
        defer_write(this, address, what, 8);
    }
}

/// A bottom-of-pipe value write: at its place if a value wait has named
/// its memory ([`end_at_write`]), else when its flight has run. Only where
/// submissions are sent ahead (`crate::host::late`): a submission that
/// runs at once has nothing in the air for a queue to wait behind.
fn write_value(this: This, address: u64, what: Written, bytes: usize) {
    if address != 0 && crate::host::late() && host_list(this).is_some() && waited(address, bytes) {
        lane_leave(this, "a value a queue waits for");
        crate::queues::write(crate::queues::WRITE_WAITED);
        end_at_write(this, address, what, bytes);
        return;
    }
    defer_write(this, address, what, bytes);
}

/// The title wrote a value at the bottom of the pipe (not a timestamp, not
/// a query result): listed (diagnostics).
fn value_written(this: This, address: u64, value: u64) {
    let _zone = xiaohu_tracy::zone_fine!("list: write a value");
    if address == 0 || this.is_null() {
        return;
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = value;
    #[cfg(feature = "diagnostics")]
    if let Some(host) = host_list(this) {
        crate::capture::op(std::ptr::from_ref(host) as usize, || {
            format!("WRITE VALUE at {address:#x} value {value:#x}")
        });
    }
}

fn defer_write(this: This, address: u64, what: Written, bytes: usize) {
    if address == 0 {
        return;
    }
    if let Some(list) = host_list(this) {
        defer_write_on(list, address, what, bytes);
        return;
    }
    let _ = this;
    // Without a host GPU nothing runs later: write now.
    what.write(address as *mut u8, bytes);
}

/// [`defer_write`] into host list `list`.
fn defer_write_on(list: &crate::host::HostList, address: u64, what: Written, bytes: usize) {
    list.after_full_barrier.store(false, std::sync::atomic::Ordering::Relaxed);
    // At a piece's address (`crate::pieces`): not memory; refused (counted).
    if crate::pieces::holds(address, bytes as u64) {
        crate::pieces::refused(crate::pieces::Refused::ListWrite, address, bytes as u64);
        return;
    }
    // Into a buffer object of `crate::bufobj`'s class: it leaves the
    // class (the write lands in title memory).
    crate::bufobj::destination(address as usize, bytes);
    // Into memory the GPU owns: its host copy does not see it (said
    // once, counted).
    if crate::regions::touches_owned(address as usize, bytes) {
        crate::regions::refused(crate::regions::Refused::Write, address as usize, bytes);
    }
    list.defer_write(address as *mut u8, what, bytes);
}

fn replay_open_pix_if(list: &List, host: &crate::host::HostList, forward: bool) {
    if !forward {
        return;
    }
    for name in &list
        .open_events
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .names
    {
        host.pix_begin_event(name);
    }
}

fn apply_pix_marker(this: This, marker: crate::pix::DecodedMarker) {
    apply_pix_marker_if(this, marker, crate::pix::forward_enabled());
}

fn apply_pix_marker_if(this: This, marker: crate::pix::DecodedMarker, forward: bool) {
    crate::pix::log_marker("list", &marker);
    if !forward || this.is_null() {
        return;
    }
    // SAFETY: `this` is non-null and points to one of our live `List`s.
    let list = unsafe { &*this.cast::<List>() };
    let Some(host) = list.host.as_ref() else {
        return;
    };
    crate::drawpairs::interrupt(host);
    crate::indirect_coalesce::flush(host);
    match marker.kind {
        crate::pix::EventKind::SetMarker => host.pix_set_marker(&marker.name),
        crate::pix::EventKind::BeginEvent => {
            let mut open = list.open_events.lock().unwrap_or_else(|e| e.into_inner());
            if open.names.len() >= crate::pix::MAX_LIST_EVENT_DEPTH {
                open.overflow = open.overflow.saturating_add(1);
                return;
            }
            host.pix_begin_event(&marker.name);
            open.names.push(marker.name);
        }
        crate::pix::EventKind::EndEvent => {
            let mut open = list.open_events.lock().unwrap_or_else(|e| e.into_inner());
            if open.overflow > 0 {
                open.overflow -= 1;
                return;
            }
            if open.names.pop().is_some() {
                host.pix_end_event();
            }
        }
    }
}

extern "system" fn set_marker(
    this: This,
    metadata: u32,
    data: *const std::ffi::c_void,
    size: u32,
) {
    // SAFETY: caller passes `data` readable for `size` bytes (or null/0) while recording.
    if let Some(decoded) = unsafe {
        crate::pix::decode_marker_ptr(crate::pix::EventKind::SetMarker, metadata, data, size)
    } {
        apply_pix_marker(this, decoded);
    }
}

extern "system" fn begin_event(
    this: This,
    metadata: u32,
    data: *const std::ffi::c_void,
    size: u32,
) {
    // SAFETY: caller passes `data` readable for `size` bytes (or null/0) while recording.
    if let Some(decoded) = unsafe {
        crate::pix::decode_marker_ptr(crate::pix::EventKind::BeginEvent, metadata, data, size)
    } {
        apply_pix_marker(this, decoded);
    }
}

extern "system" fn end_event(this: This) {
    if crate::pix::enabled() {
        apply_pix_marker(this, crate::pix::DecodedMarker::end_event());
    }
}

extern "system" fn insert_gpu_marker(
    this: This,
    opcode: u8,
    data: *const std::ffi::c_void,
    size: u32,
) {
    // SAFETY: caller passes `data` readable for `size` bytes (or null/0) while recording.
    if let Some(decoded) = unsafe { crate::pix::decode_gpu_marker_ptr(opcode, data, size) } {
        apply_pix_marker(this, decoded);
    }
}

extern "system" fn insert_timing_marker(_this: This, opcode: u8) {
    if crate::pix::enabled() {
        crate::pix::log_timing_marker("list", opcode);
    }
}

/// The list methods by their slot in older titles' lists (the 2020-era
/// layout): IUnknown 3, object 4, device child 1, list 1, graphics list 96
/// (59 as on PC, then console ones), then versions 1-6 (6 + 1 + 1 + 11 + 3
/// + 13): 140 slots.
const METHODS: [(usize, *const ()); 55] = [
    (0, list_query as *const ()),
    (2, list_release as *const ()),
    (7, object::parent_device as *const ()),      // 0x38
    (8, list_type as *const ()),                  // 0x40
    (9, close as *const ()),                      // 0x48
    (10, reset as *const ()),                     // 0x50
    (12, state::draw as *const ()),               // 0x60 instanced
    (13, state::draw_indexed as *const ()),       // 0x68 indexed
    (14, state::dispatch as *const ()),           // 0x70
    (15, copy_buffer_region as *const ()),        // 0x78
    (16, copy_texture_region as *const ()),       // 0x80
    (17, copy_resource as *const ()),             // 0x88
    (19, resolve as *const ()),                   // 0x98
    (20, state::topology as *const ()),           // 0xa0
    (21, state::viewports as *const ()),          // 0xa8
    (22, state::scissors as *const ()),           // 0xb0
    (23, state::blend_factor as *const ()),       // 0xb8
    (24, state::stencil_ref as *const ()),        // 0xc0
    (25, set_pipeline as *const ()),              // 0xc8
    (26, barrier as *const ()),                   // 0xd0
    (32, state::heaps as *const ()),              // 0x100
    (33, ignored_state as *const ()),             // 0x108 compute root signature
    (34, ignored_state as *const ()),             // 0x110 graphics root signature
    (35, state::compute_table as *const ()),      // 0x118
    (36, state::graphics_table as *const ()),     // 0x120
    (37, state::compute_constant as *const ()),   // 0x128
    (38, state::graphics_constant as *const ()),  // 0x130
    (39, state::compute_constants as *const ()),  // 0x138
    (40, state::graphics_constants as *const ()), // 0x140
    (41, state::compute_view as *const ()),       // 0x148 CBV
    (42, state::graphics_view as *const ()),      // 0x150 CBV
    (43, state::compute_srv as *const ()),        // 0x158 SRV
    (44, state::graphics_srv as *const ()),       // 0x160 SRV
    (45, state::compute_uav as *const ()),        // 0x168 UAV
    (46, state::graphics_uav as *const ()),       // 0x170 UAV
    (47, state::index_buffer as *const ()),       // 0x178
    (48, state::vertex_buffers as *const ()),     // 0x180
    (50, state::targets as *const ()),            // 0x190
    (51, clear_dsv as *const ()),                 // 0x198
    (52, clear_rtv as *const ()),                 // 0x1a0
    (56, set_marker as *const ()),                // 0x1c0 PIX SetMarker
    (57, begin_event as *const ()),               // 0x1c8 PIX BeginEvent
    (58, end_event as *const ()),                 // 0x1d0 PIX EndEvent
    (59, execute_indirect as *const ()),          // 0x1d8 indirect
    (60, copy_memory as *const ()),               // 0x1e0
    (68, state::depth_bounds as *const ()),       // 0x220 depth bounds
    (69, write32 as *const ()),                   // 0x228
    (70, write64 as *const ()),                   // 0x230
    (71, wait_value as *const ()),                // 0x238, 32 bits
    (72, wait_value64 as *const ()),              // 0x240, 64 bits
    (73, ignored_state as *const ()),             // 0x248 pixel shader depth order
    (83, copy_texture_region_x as *const ()),     // 0x298
    (84, copy_resource_x as *const ()),           // 0x2a0
    (124, ignored_state as *const ()),            // 0x3e0 shading rate
    (127, state::dispatch_mesh as *const ()),     // 0x3f8 mesh dispatch
];
/// The rest of [`METHODS`], kept apart only to stay readable.
const MORE_METHODS: [(usize, *const ()); 9] = [
    (28, begin_query as *const ()),            // 0xe0 BeginQuery
    (29, end_query as *const ()),              // 0xe8 EndQuery
    (30, resolve_queries as *const ()),        // 0xf0
    (78, dispatch_x as *const ()),             // 0x270
    (98, state::dispatch_mesh_x as *const ()), // 0x310
    (99, driver_hint as *const ()),            // 0x318
    // Pipeline syncs, 0x408 and 0x410 (0x418 and 0x420 on newer lists):
    // a cache action, a wait for earlier work.
    (129, sync_cache as *const ()),
    (130, sync_wait as *const ()),
    (137, reset_x as *const ()), // 0x448
];

/// Newer titles' lists (`ID3D12GraphicsCommandList` and
/// `ID3D12XboxDmaCommandList`) insert two PIX/marker methods right after
/// `SetMarker` (56 / 0x1c0), `BeginEvent` (57 / 0x1c8), and `EndEvent`
/// (58 / 0x1d0), and before `ExecuteIndirect`: slot 59 (0x1d8) =
/// `InsertGpuMarker` and slot 60 (0x1e0) = `InsertTimingMarker`. That shifts
/// `ExecuteIndirect` from 0x1d8 (59) to 0x1e8 (61) and every slot from
/// 0x1d8 (`>= 59`) on by `+2`, matching what is inferred from the title's
/// call shapes: `ExecuteIndirect` 0x1e8, bottom-of-pipe writes 0x238/0x240,
/// waits 0x248/0x250, depth bounds 0x230, shading rate 0x3f0/0x400, syncs
/// 0x418/0x420, `ResetX` 0x458 (asserts on failure).
const fn newer_slot(slot: usize) -> usize {
    if slot >= 59 { slot + 2 } else { slot }
}

/// Methods only newer titles' lists have. Slots 59/60 (`0x1d8`/`0x1e0`)
/// are Xbox `InsertGpuMarker` / `InsertTimingMarker`. `0x490` (146): the enhanced barrier
/// `(group count, groups)`, with 16-byte groups `(type, count, barriers)`
/// and 40-byte buffer barriers (title+0x95e0 builds them). `0x470` (142) `(u64)`:
/// the quad sample mask, sixteen bits of sample enables for each pixel of a
/// 2 x 2 quad, in place of the pipeline's sample mask until the next
/// pipeline set; the title sends it from its state flush before a draw, and
/// fades entities and cross-fades levels of detail with it.
/// Kept by the draw state
/// (`crate::draw::State::set_quad_mask`), which draws with a pipeline's
/// variant that kills the pixels it leaves out.
const NEWER_METHODS: [(usize, *const ()); 5] = [
    (59, insert_gpu_marker as *const ()),
    (60, insert_timing_marker as *const ()),
    (142, state::quad_mask as *const ()),
    (146, barrier_groups as *const ()),
    (148, allocate_upload as *const ()),
];

const fn list_table(newer: bool) -> [*const (); 160] {
    let mut f = object::d3d12_object(object::missing_table::<LIST, 160>());
    let mut i = 0;
    while i < METHODS.len() + MORE_METHODS.len() {
        let (slot, method) = if i < METHODS.len() {
            METHODS[i]
        } else {
            MORE_METHODS[i - METHODS.len()]
        };
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    let mut i = 0;
    while newer && i < NEWER_METHODS.len() {
        f[NEWER_METHODS[i].0] = NEWER_METHODS[i].1;
        i += 1;
    }
    f
}

/// Every slot up to the limit exists and logs, for the methods newer
/// titles add.
static LIST_FUNCTIONS: Table<160> = Table(list_table(false));
static NEWER_LIST_FUNCTIONS: Table<160> = Table(list_table(true));

/// How a list records draws and dispatches: ordinary, for the editor (mod host
/// on: camera overrides apply), or with the camera constant-buffer dump as well.
/// The list tables and the thin lists' immediate fallback both take their
/// mode-dependent entry points from here, so a thin list that records inline
/// (after a late submit) draws exactly as a list of the same mode would.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ListMode {
    Normal,
    Editor,
    Dump,
}

type DrawFn = extern "system" fn(This, u32, u32, u32, u32);
type DrawIndexedFn = extern "system" fn(This, u32, u32, u32, i32, u32);
type DispatchFn = extern "system" fn(This, u32, u32, u32);
type DispatchXFn = extern "system" fn(This, u32, u32, u32, u32);
type MeshXFn = extern "system" fn(This, u32, u64, u64, u64);
type IndirectFn = extern "system" fn(This, This, u32, This, u64, This, u64);

impl ListMode {
    pub(super) const fn draw(self) -> DrawFn {
        match self { Self::Normal => state::draw, Self::Editor | Self::Dump => state::draw_mode::<true> }
    }
    pub(super) const fn draw_indexed(self) -> DrawIndexedFn {
        match self { Self::Normal => state::draw_indexed, Self::Editor | Self::Dump => state::draw_indexed_mode::<true> }
    }
    pub(super) const fn dispatch(self) -> DispatchFn {
        match self { Self::Normal => state::dispatch, Self::Editor | Self::Dump => state::dispatch_mode::<true> }
    }
    pub(super) const fn dispatch_x(self) -> DispatchXFn {
        match self { Self::Normal => dispatch_x, Self::Editor | Self::Dump => dispatch_x_mode::<true> }
    }
    pub(super) const fn execute_indirect(self) -> IndirectFn {
        match self { Self::Normal => execute_indirect, Self::Editor => execute_indirect_mode::<true>, Self::Dump => camera_indirect }
    }
    pub(super) const fn dispatch_mesh_x(self) -> MeshXFn {
        match self { Self::Normal => state::dispatch_mesh_x, Self::Editor => state::dispatch_mesh_x_mode::<true>, Self::Dump => camera_mesh_x }
    }
    pub(super) const fn dispatch_mesh(self) -> DispatchFn {
        match self { Self::Normal => state::dispatch_mesh, Self::Editor => state::dispatch_mesh_mode::<true>, Self::Dump => camera_mesh }
    }
}

// Select the diagnostic entry points at list creation. Ordinary dispatches keep
// their original function pointers and do no additional per-draw work.
const fn camera_table(newer: bool, dump: bool) -> Table<160> {
    let mode = if dump { ListMode::Dump } else { ListMode::Editor };
    let mut entries = list_table(newer);
    entries[if newer { newer_slot(12) } else { 12 }] = mode.draw() as *const ();
    entries[if newer { newer_slot(13) } else { 13 }] = mode.draw_indexed() as *const ();
    entries[if newer { newer_slot(14) } else { 14 }] = mode.dispatch() as *const ();
    entries[if newer { newer_slot(78) } else { 78 }] = mode.dispatch_x() as *const ();
    entries[if newer { newer_slot(59) } else { 59 }] = mode.execute_indirect() as *const ();
    entries[if newer { newer_slot(98) } else { 98 }] = mode.dispatch_mesh_x() as *const ();
    entries[if newer { newer_slot(127) } else { 127 }] = mode.dispatch_mesh() as *const ();
    Table(entries)
}
static CAMERA_LIST: Table<160> = camera_table(false, true);
static NEWER_CAMERA_LIST: Table<160> = camera_table(true, true);

static EDITOR_LIST: Table<160> = camera_table(false, false);
static NEWER_EDITOR_LIST: Table<160> = camera_table(true, false);

static CAMERA_DUMP: std::sync::LazyLock<bool> = std::sync::LazyLock::new(||
        *xiaohu_core::mod_api::ENABLED && std::env::var("XIAOHU_CAMERA_CB_DUMP").as_deref() == Ok("1"));

/// The mode every list of this process records in.
pub(super) static LIST_MODE: std::sync::LazyLock<ListMode> = std::sync::LazyLock::new(|| {
    if *CAMERA_DUMP {
        ListMode::Dump
    } else if *xiaohu_core::mod_api::ENABLED {
        ListMode::Editor
    } else {
        ListMode::Normal
    }
});

fn mode_table(mode: ListMode, newer: bool) -> &'static Table<160> {
    match (mode, newer) {
        (ListMode::Dump, true) => &NEWER_CAMERA_LIST,
        (ListMode::Dump, false) => &CAMERA_LIST,
        (ListMode::Editor, true) => &NEWER_EDITOR_LIST,
        (ListMode::Editor, false) => &EDITOR_LIST,
        (ListMode::Normal, true) => &NEWER_LIST_FUNCTIONS,
        (ListMode::Normal, false) => &LIST_FUNCTIONS,
    }
}

fn camera_or_normal_table(newer: bool) -> &'static Table<160> {
    mode_table(*LIST_MODE, newer)
}

extern "system" fn camera_mesh(this: This, x: u32, y: u32, z: u32) {
    with_state(this, |_, s| s.camera_cb_sample());
    state::dispatch_mesh_mode::<true>(this, x, y, z);
}
extern "system" fn camera_mesh_x(this: This, x: u32, flags: u64, indirect: u64, payload: u64) {
    if indirect == 0 {
        with_state(this, |_, s| s.camera_cb_sample());
    }
    state::dispatch_mesh_x_mode::<true>(this, x, flags, indirect, payload);
}
extern "system" fn camera_indirect(this: This, sig: This, max: u32, args: This, offset: u64, count: This, count_offset: u64) {
    with_state(this, |_, s| s.camera_cb_sample());
    execute_indirect_mode::<true>(this, sig, max, args, offset, count, count_offset);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_recognizes_all_list_tables() {
        for table in [&LIST_FUNCTIONS, &NEWER_LIST_FUNCTIONS, &EDITOR_LIST, &NEWER_EDITOR_LIST,
            &CAMERA_LIST, &NEWER_CAMERA_LIST, thin::table_for(false), thin::table_for(true)] {
            assert!(is_recording_table(table.0.as_ptr().cast()));
        }
        assert!(!is_recording_table(std::ptr::null()));
    }

    // z-rev-combine9 P2: after a late submit a thin list records inline through
    // its immediate fallbacks. In every mode those must be the entry points a
    // list of that mode has, so an editor camera override (or the dump's
    // sampling) also applies to that recording's draws.
    #[test]
    fn thin_immediate_fallback_matches_the_list_table_of_every_mode() {
        for mode in [ListMode::Normal, ListMode::Editor, ListMode::Dump] {
            for newer in [false, true] {
                let table = &mode_table(mode, newer).0;
                let at = |slot: usize| table[if newer { newer_slot(slot) } else { slot }];
                assert_eq!(at(12), mode.draw() as *const (), "{mode:?} draw");
                assert_eq!(at(13), mode.draw_indexed() as *const (), "{mode:?} indexed draw");
                assert_eq!(at(14), mode.dispatch() as *const (), "{mode:?} dispatch");
                assert_eq!(at(78), mode.dispatch_x() as *const (), "{mode:?} dispatch x");
                assert_eq!(at(59), mode.execute_indirect() as *const (), "{mode:?} indirect");
                assert_eq!(at(98), mode.dispatch_mesh_x() as *const (), "{mode:?} mesh x");
                assert_eq!(at(127), mode.dispatch_mesh() as *const (), "{mode:?} mesh");
            }
        }
        // Mod host off: the fallbacks are the ordinary handlers they were before.
        assert_eq!(ListMode::Normal.draw() as *const (), state::draw as *const ());
        assert_eq!(ListMode::Normal.execute_indirect() as *const (), execute_indirect as *const ());
        // Editor only (no dump): camera-aware, not the ordinary handlers.
        assert_eq!(ListMode::Editor.draw() as *const (), state::draw_mode::<true> as *const ());
        assert_eq!(ListMode::Editor.dispatch_mesh() as *const (), state::dispatch_mesh_mode::<true> as *const ());
        assert_ne!(ListMode::Editor.dispatch_mesh() as *const (), state::dispatch_mesh as *const ());
    }

    #[test]
    fn value_wait_applies_32bit_mask_and_64bit_full_width() {
        // 32-bit flag bit check: (*addr & 0x8000_0000) != 0
        let flag_wait = ValueWait {
            address: 0x1000,
            comparison: 6, // NOT_EQUAL
            reference: 0,
            mask: 0x8000_0000,
            wide: false,
        };
        assert!(!flag_wait.holds_for(0x7FFF_FFFF));
        assert!(!flag_wait.holds_for(0xFFFF_FFFF_0000_1234));
        assert!(flag_wait.holds_for(0x8000_0000));
        assert!(flag_wait.holds_for(0x8000_1234));

        // 32-bit counter in low 16 bits with unrelated high bits: (*addr & 0xFFFF) >= 42
        let counter_wait = ValueWait {
            address: 0x1000,
            comparison: 7, // GREATER_EQUAL
            reference: 42,
            mask: 0x0000_FFFF,
            wide: false,
        };
        assert!(!counter_wait.holds_for(0x0001_0000));
        assert!(!counter_wait.holds_for(0xABCD_0029));
        assert!(counter_wait.holds_for(0x0001_002A));
        assert!(counter_wait.holds_for(0xFFFF_002A));

        // 32-bit full mask ignores upper 32 bits of a 64-bit write value.
        let full32 = ValueWait {
            address: 0x1000,
            comparison: 3, // EQUAL
            reference: 0xDEAD_BEEF,
            mask: u64::from(u32::MAX),
            wide: false,
        };
        assert!(full32.holds_for(0x1234_5678_DEAD_BEEF));
        assert!(!full32.holds_for(0xDEAD_BEEF_0000_0000));

        // 32-bit zero mask yields 0 on LHS.
        let zero_mask = ValueWait {
            address: 0x1000,
            comparison: 3, // EQUAL
            reference: 0,
            mask: 0,
            wide: false,
        };
        assert!(zero_mask.holds_for(0xFFFF_FFFF));

        // 64-bit wait compares all 64 bits with full u64::MAX mask.
        let wide_wait = ValueWait {
            address: 0x1000,
            comparison: 7, // GREATER_EQUAL
            reference: 0x0000_0002_0000_0000,
            mask: u64::MAX,
            wide: true,
        };
        assert!(!wide_wait.holds_for(0x0000_0001_FFFF_FFFF));
        assert!(wide_wait.holds_for(0x0000_0002_0000_0000));

        // NEVER (1) and ALWAYS (8) comparisons.
        let never = ValueWait { address: 0x1000, comparison: 1, reference: 0, mask: u64::MAX, wide: true };
        let always = ValueWait { address: 0x1000, comparison: 8, reference: 0, mask: u64::MAX, wide: true };
        assert!(!never.holds_for(0));
        assert!(always.holds_for(0));
    }
}

/// A copy of a subresource past the texture's last must not be recorded:
/// the layout lookup finds none, which is not the no-bracket path.
#[cfg(test)]
mod copy_bracket_tests {
    use super::{CopyBracket, copy_bracket};
    use crate::barriers::{
        ACCESS_COPY_SOURCE, LAYOUT_COMMON, LAYOUT_COPY_DEST, LAYOUT_COPY_SOURCE,
        LAYOUT_UNORDERED_ACCESS, WHOLE, holds, resolve_subresource_layout,
    };

    #[test]
    fn out_of_range_subresource_fails_closed() {
        // 2 mips * 3 array slices * 2 planes = 12 subresources.
        let shape = [2, 3, 2];
        let total = shape[0] * shape[1] * shape[2];
        let entries = [(WHOLE, LAYOUT_COPY_SOURCE)];

        // The last valid subresource has a layout that holds the copy's read.
        let last = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, total - 1).unwrap();
        assert!(matches!(copy_bracket(Some(last)), CopyBracket::Unbracketed));

        // At and past mips * slices * planes there is no such subresource:
        // the copy must fail closed, not take the no-bracket path.
        for subresource in [total, total + 1, u32::MAX] {
            assert_eq!(resolve_subresource_layout(shape, LAYOUT_COMMON, entries, subresource), None);
            assert!(matches!(copy_bracket(None), CopyBracket::Invalid));
        }
    }

    #[test]
    fn copy_bracket_separates_held_and_unheld_layouts_from_invalid() {
        assert!(matches!(copy_bracket(None), CopyBracket::Invalid));
        for layout in [LAYOUT_COPY_SOURCE, LAYOUT_COMMON] {
            assert!(holds(layout, ACCESS_COPY_SOURCE));
            assert!(matches!(copy_bracket(Some(layout)), CopyBracket::Unbracketed));
        }
        for layout in [LAYOUT_COPY_DEST, LAYOUT_UNORDERED_ACCESS] {
            assert!(!holds(layout, ACCESS_COPY_SOURCE));
            assert!(matches!(copy_bracket(Some(layout)), CopyBracket::Around(l) if l == layout));
        }
    }
}

#[cfg(test)]
mod pix_table_tests {
    use super::*;
    use crate::host::pix_test_support::{MockListLog, MockListPixOp, mock_host_list};
    use crate::pix::{DecodedMarker, EventKind, MAX_LIST_EVENT_DEPTH, MarkerColor};

    fn test_list(host: crate::host::HostList) -> Box<List> {
        Box::new(List {
            object: Object::new(&NEWER_LIST_FUNCTIONS),
            kind: 0,
            put: [0; 5],
            reserved: [0; 64],
            graphics_root_headers: [0; 128],
            compute_root_headers: [0; 128],
            pipeline_shadow: [0; 8],
            newer: [0; 256],
            uploads: Default::default(),
            host: Some(Box::new(host)),
            state: Default::default(),
            earlier: Vec::new(),
            gate: Vec::new(),
            taken: std::sync::atomic::AtomicBool::new(false),
            worked: std::sync::atomic::AtomicBool::new(false),
            syncs: std::sync::atomic::AtomicU32::new(0),
            reset_at: std::sync::atomic::AtomicU64::new(0),
            turn: Turn::default(),
            open_events: std::sync::Mutex::new(OpenEvents::default()),
            cut_units: 0,
            row: Default::default(),
            lane: Default::default(),
            lane_back: None,
            beside_last: false,
            thin: std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
        })
    }

    fn marker(kind: EventKind, name: &str) -> DecodedMarker {
        DecodedMarker {
            kind,
            name: name.to_owned(),
            color: MarkerColor::None,
            timestamp: 0,
        }
    }

    #[test]
    fn work_flushes_pending_rt_before_binding_and_skips_when_idle() {
        let (mut host, log) = mock_host_list();
        host.pending_barriers = crate::barriers::Pending::with_deferred(true);
        let mut list = test_list(host);
        let this: This = std::ptr::from_mut::<List>(&mut *list).cast();
        let mut idle_calls = 0;
        with_work(this, |_, _| {
            assert!(log.ops.lock().unwrap().is_empty());
            idle_calls += 1;
        });
        assert_eq!(idle_calls, 1);

        let host = list.host.as_ref().unwrap();
        crate::barriers::begin_rt(host, false, [(1, 5)].into_iter());
        let mut rt_calls = 0;
        with_work(this, |_, _| {
            assert_eq!(log.ops.lock().unwrap().len(), 2);
            rt_calls += 1;
        });
        assert_eq!(rt_calls, 1);
        host.close();
        log.assert_no_failures();
        assert_eq!(log.ops.lock().unwrap().len(), 3);
    }

    #[test]
    fn old_and_newer_list_marker_slots_match_title_layout() {
        let older = list_table(false);
        assert_eq!(older[56], set_marker as *const ());
        assert_eq!(older[57], begin_event as *const ());
        assert_eq!(older[58], end_event as *const ());
        assert_eq!(older[59], execute_indirect as *const ());
        assert_eq!(older[60], copy_memory as *const ());

        let newer = list_table(true);
        assert_eq!(newer[56], set_marker as *const ());
        assert_eq!(newer[57], begin_event as *const ());
        assert_eq!(newer[58], end_event as *const ());
        assert_eq!(newer[59], insert_gpu_marker as *const ());
        assert_eq!(newer[60], insert_timing_marker as *const ());
        assert_eq!(newer[61], execute_indirect as *const ());
        assert_eq!(newer[62], copy_memory as *const ());
        assert_eq!(newer[142], state::quad_mask as *const ());
        assert_eq!(newer[146], barrier_groups as *const ());
        assert_eq!(newer[148], allocate_upload as *const ());
    }

    #[test]
    fn only_barrier_groups_can_reuse_a_full_wait() {
        use std::sync::atomic::Ordering::Relaxed;
        let (host, log) = mock_host_list();
        let mut list = test_list(host);
        let this: This = std::ptr::from_mut::<List>(&mut *list).cast();
        let covered = || host_for_barriers(this).unwrap().after_full_barrier.load(Relaxed);
        assert!(!covered());
        sync_wait(this, 0, 0, 0, 0);
        assert!(covered());
        host_list(this).unwrap();
        assert!(!covered());
        sync_wait(this, 0, 0, 0, 0);
        assert!(covered());
        with_recording(this, 1, |_| { assert!(!covered()); false }).unwrap();
        log.assert_no_failures();
    }

    #[test]
    fn replay_open_pix_restores_scopes_across_cut_and_end_at_write() {
        let (part0, log0) = mock_host_list();
        let mut list = test_list(part0);
        let this: This = std::ptr::from_mut::<List>(&mut *list).cast();

        apply_pix_marker_if(this, marker(EventKind::BeginEvent, "Frame"), true);
        apply_pix_marker_if(this, marker(EventKind::BeginEvent, "Shadows"), true);
        apply_pix_marker_if(this, marker(EventKind::SetMarker, "Cascade0"), true);

        // Touch part0 so `cut` splits the recording instead of merging into `gate`.
        let mut scratch_word: u64 = 0;
        let scratch_addr = (&raw mut scratch_word) as u64;
        list.host
            .as_ref()
            .unwrap()
            .defer_write(scratch_addr as *mut u8, Written::Value(1), 4);

        let (part1, log1) = mock_host_list();
        let zero_wait = ValueWait {
            address: 0,
            comparison: 0,
            reference: 0,
            mask: 0,
            wide: false,
        };
        cut_with(this, zero_wait, true, || Some(Box::new(part1)));

        // Part 0 closed with 2 balanced EndEvents; Part 1 immediately replayed
        // both open BeginEvent scopes in stack order.
        log0.assert_no_failures();
        assert_eq!(
            *log0.ops.lock().unwrap(),
            vec![
                MockListPixOp::BeginEvent("Frame".to_owned()),
                MockListPixOp::BeginEvent("Shadows".to_owned()),
                MockListPixOp::SetMarker("Cascade0".to_owned()),
                MockListPixOp::EndEvent,
                MockListPixOp::EndEvent,
                MockListPixOp::Close,
            ]
        );
        assert_eq!(list.host.as_ref().unwrap().pix_depth(), 2);
        log1.assert_no_failures();
        assert_eq!(
            *log1.ops.lock().unwrap(),
            vec![
                MockListPixOp::BeginEvent("Frame".to_owned()),
                MockListPixOp::BeginEvent("Shadows".to_owned()),
            ]
        );

        // Close "Shadows" and open "Lighting" on Part 1, then split via `end_at_write`.
        apply_pix_marker_if(this, DecodedMarker::end_event(), true);
        apply_pix_marker_if(this, marker(EventKind::BeginEvent, "Lighting"), true);
        let (part2, log2) = mock_host_list();
        end_at_write_with(this, scratch_addr, Written::Value(2), 4, true, || {
            Some(Box::new(part2))
        });

        log1.assert_no_failures();
        assert_eq!(
            *log1.ops.lock().unwrap(),
            vec![
                MockListPixOp::BeginEvent("Frame".to_owned()),
                MockListPixOp::BeginEvent("Shadows".to_owned()),
                MockListPixOp::EndEvent,
                MockListPixOp::BeginEvent("Lighting".to_owned()),
                MockListPixOp::EndEvent,
                MockListPixOp::EndEvent,
                MockListPixOp::Close,
            ]
        );
        assert_eq!(list.host.as_ref().unwrap().pix_depth(), 2);
        log2.assert_no_failures();
        assert_eq!(
            *log2.ops.lock().unwrap(),
            vec![
                MockListPixOp::BeginEvent("Frame".to_owned()),
                MockListPixOp::BeginEvent("Lighting".to_owned()),
            ]
        );

        // Final close balances the 2 open scopes on Part 2.
        assert_eq!(close(this), S_OK);
        assert_eq!(list.host.as_ref().unwrap().pix_depth(), 0);
        log2.assert_no_failures();
        assert_eq!(
            *log2.ops.lock().unwrap(),
            vec![
                MockListPixOp::BeginEvent("Frame".to_owned()),
                MockListPixOp::BeginEvent("Lighting".to_owned()),
                MockListPixOp::EndEvent,
                MockListPixOp::EndEvent,
                MockListPixOp::Close,
            ]
        );
    }

    #[test]
    fn list_event_cap_keeps_open_events_and_host_pix_depth_in_sync() {
        let (host, log) = mock_host_list();
        let mut list = test_list(host);
        let this: This = std::ptr::from_mut::<List>(&mut *list).cast();

        // Stray EndEvent on an empty list must never reach the host.
        apply_pix_marker_if(this, DecodedMarker::end_event(), true);
        assert!(log.ops.lock().unwrap().is_empty());

        for i in 0..(MAX_LIST_EVENT_DEPTH + 8) {
            apply_pix_marker_if(this, marker(EventKind::BeginEvent, &format!("s-{i}")), true);
        }

        {
            let open = list.open_events.lock().unwrap();
            assert_eq!(open.names.len(), MAX_LIST_EVENT_DEPTH);
            assert_eq!(open.overflow, 8);
        }
        assert_eq!(
            list.host.as_ref().unwrap().pix_depth() as usize,
            MAX_LIST_EVENT_DEPTH
        );
        assert_eq!(log.ops.lock().unwrap().len(), MAX_LIST_EVENT_DEPTH);

        // First 8 EndEvents consume the overflowed BeginEvents with zero host EndEvents.
        for _ in 0..8 {
            apply_pix_marker_if(this, DecodedMarker::end_event(), true);
        }
        {
            let open = list.open_events.lock().unwrap();
            assert_eq!(open.names.len(), MAX_LIST_EVENT_DEPTH);
            assert_eq!(open.overflow, 0);
        }
        assert_eq!(
            list.host.as_ref().unwrap().pix_depth() as usize,
            MAX_LIST_EVENT_DEPTH
        );
        assert_eq!(log.ops.lock().unwrap().len(), MAX_LIST_EVENT_DEPTH);

        // One more EndEvent now closes exactly one real scope.
        apply_pix_marker_if(this, DecodedMarker::end_event(), true);
        assert_eq!(
            list.open_events.lock().unwrap().names.len(),
            MAX_LIST_EVENT_DEPTH - 1
        );
        assert_eq!(
            list.host.as_ref().unwrap().pix_depth() as usize,
            MAX_LIST_EVENT_DEPTH - 1
        );
        assert_eq!(
            log.ops.lock().unwrap().last(),
            Some(&MockListPixOp::EndEvent)
        );

        // Reopen 1 to reach cap, then overflow by 2, then close those 2 overflowed scopes.
        for i in 0..3 {
            apply_pix_marker_if(
                this,
                marker(EventKind::BeginEvent, &format!("reopen-{i}")),
                true,
            );
        }
        {
            let open = list.open_events.lock().unwrap();
            assert_eq!(open.names.len(), MAX_LIST_EVENT_DEPTH);
            assert_eq!(open.overflow, 2);
        }
        assert_eq!(
            list.host.as_ref().unwrap().pix_depth() as usize,
            MAX_LIST_EVENT_DEPTH
        );

        for _ in 0..2 {
            apply_pix_marker_if(this, DecodedMarker::end_event(), true);
        }
        {
            let open = list.open_events.lock().unwrap();
            assert_eq!(open.names.len(), MAX_LIST_EVENT_DEPTH);
            assert_eq!(open.overflow, 0);
        }
        assert_eq!(
            list.host.as_ref().unwrap().pix_depth() as usize,
            MAX_LIST_EVENT_DEPTH
        );

        assert_eq!(close(this), S_OK);
        assert_eq!(list.host.as_ref().unwrap().pix_depth(), 0);
        log.assert_no_failures();
        let recorded = log.ops.lock().unwrap();
        let begins = recorded
            .iter()
            .filter(|op| matches!(op, MockListPixOp::BeginEvent(_)))
            .count();
        let ends = recorded
            .iter()
            .filter(|op| matches!(op, MockListPixOp::EndEvent))
            .count();
        assert_eq!(begins, MAX_LIST_EVENT_DEPTH + 1);
        assert_eq!(begins, ends);
    }

    #[test]
    fn indirect_cut_units_charges_mesh_weight_for_mesh_and_four_otherwise() {
        assert_eq!(indirect_cut_units(0, 8), 4);
        assert_eq!(indirect_cut_units(1, 8), 4);
        assert_eq!(indirect_cut_units(2, 8), 4);
        assert_eq!(indirect_cut_units(10, 8), 8);
        assert_eq!(indirect_cut_units(10, 16), 16);
    }

    #[test]
    fn alchemist_is_not_cut_battlemage_is_and_the_switch_wins() {
        assert_eq!(list_cut_for(None, true, true), 0, "Alchemist: no cut");
        assert_eq!(list_cut_for(None, true, false), CUT_UNITS, "other Intel (Battlemage): cut");
        assert_eq!(list_cut_for(None, false, false), 0, "not Intel: no cut");
        assert_eq!(list_cut_for(Some("256"), true, true), 256, "set value on Alchemist");
        assert_eq!(list_cut_for(Some("x"), true, false), 0, "unreadable: no cut");
    }

    #[test]
    fn a_cut_list_holds_few_mesh_dispatches_and_counts_what_the_cut_replays() {
        let fits = |start: u32, units: u32| {
            let (mut held, mut calls) = (start, 0);
            while let Some(next) = units_with(held, units, CUT_UNITS) {
                held = next;
                calls += 1;
            }
            calls
        };
        let mesh = list_cut_mesh_for(None);
        assert_eq!(fits(0, mesh), 10, "mesh dispatches in a title's own list");
        assert_eq!(fits(CUT_REPLAY, mesh), 9, "and after a cut");
        assert_eq!(fits(CUT_REPLAY, 4), 39, "draws after a cut");
        // Whatever one call is charged, a fresh list takes it: no list is cut twice for it.
        for limit in [CUT_UNITS, 256, 64, 10] {
            for units in [part_most(limit, CUT_CALL_MOST), part_most(limit, CUT_BUILDS_MOST)] {
                assert!(units_with(CUT_REPLAY, units, limit).is_some(), "{units} of {limit}");
            }
        }
        assert!(units_with(CUT_REPLAY, UPSCALER_UNITS, CUT_UNITS).is_some());
        assert_eq!((part_most(CUT_UNITS, CUT_CALL_MOST), part_most(CUT_UNITS, CUT_BUILDS_MOST)), (64, 96));
        assert_eq!((part_most(1, CUT_CALL_MOST), part_most(0, CUT_CALL_MOST)), (1, u32::MAX), "0: never in parts");
        // A build alone, with two passes, with the title's asks for its size; and no cap.
        assert_eq!((build_units(0, 0), build_units(2, 0), build_units(2, 3)), (4, 12, 15));
        assert_eq!((build_units(1000, 0), build_units(usize::MAX, usize::MAX)), (4004, u32::MAX));
    }

    #[test]
    fn an_older_barrier_call_of_any_count_is_cut_into_parts_that_fit() {
        let most = part_most(CUT_UNITS, CUT_CALL_MOST);
        for count in [1usize, 64, 65, 1024, 4096] {
            let records = vec![0u8; count];
            let parts: Vec<u32> = records.chunks(part_len(most)).map(|part| part.len() as u32).collect();
            assert_eq!(parts.iter().sum::<u32>() as usize, count, "each barrier charged");
            assert!(lists_of(CUT_UNITS - 1, parts).iter().all(|&units| units < CUT_UNITS), "{count}");
        }
    }

    #[test]
    fn only_the_upscalers_are_charged_as_one() {
        let calls = |source: &str| source.matches("with_state_for_upscaler(").count();
        assert_eq!(calls(include_str!("dlss.rs")), 1);
        assert_eq!(calls(include_str!("fsr.rs")), 1);
        assert_eq!(calls(include_str!("xess.rs")), 1);
        assert_eq!(calls(include_str!("list/thin.rs")), 0);
    }

    #[test]
    fn a_mesh_dispatch_is_charged_sixteen_units_unless_set() {
        assert_eq!(list_cut_mesh_for(None), 16);
        assert_eq!(list_cut_mesh_for(Some(" 8 ")), 8);
        assert_eq!(list_cut_mesh_for(Some("0")), 16);
        assert_eq!(list_cut_mesh_for(Some("x")), 16);
    }

    /// A recording given up is emptied, and its host list can be used again.
    #[test]
    fn a_recording_given_up_leaves_its_host_list_empty() {
        let (host, log) = mock_host_list();
        host.note_rt_write();
        host.defer_copy(0x1000 as *mut u8, 0x9000 as *const u8, 64, crate::host::StepFrom::CopyRegion);
        assert!(host.has_deferred_write_to(0x1000, 16));
        assert!(!host.recording(), "on no allocator: not open");
        let host = emptied(Box::new(host)).unwrap_or_else(|_| panic!("a closed list is emptied"));
        assert!(host.released());
        assert!(!host.has_deferred_write_to(0x1000, 16));
        log.assert_no_failures();
    }

    /// Recordings dropped open and closed, as a title's list and its earlier parts are.
    #[test]
    #[ignore = "requires a D3D12 host"]
    fn dropped_open_and_closed_recordings_are_emptied_and_open_again() {
        let host = crate::host::host().expect("a D3D12 host");
        for closed in [false, true] {
            let list = host.new_list().expect("a list");
            crate::barriers::sync_wait(&list);
            list.draw_counts.drew();
            list.draw_counts.dispatched();
            if closed {
                list.close();
            }
            assert!(!list.released());
            let list = emptied(Box::new(list)).unwrap_or_else(|_| panic!("closed={closed} must be emptied"));
            assert!(list.released(), "its allocator went back");
            assert_eq!(list.draw_counts.snapshot(), (0, 0));
            list.open();
            list.close();
        }
    }

    /// Neither is emptied: a recording whose Close fails, and one with a prelude still open.
    #[test]
    #[ignore = "requires a D3D12 host"]
    fn a_dropped_recording_that_cannot_close_stays_unreleased() {
        let host = crate::host::host().expect("a D3D12 host");
        let broken = host.new_list().expect("a list");
        // Closed behind the lease's back: the second Close fails.
        // SAFETY: an open list of ours.
        unsafe { broken.list.Close() }.expect("the first Close");
        let kept = emptied(Box::new(broken)).err().expect("broken Close must not be emptied");
        assert!(!kept.released(), "allocator must not be reset");

        let prelude_open = host.new_list().expect("a list");
        prelude_open.open_prelude();
        let kept = emptied(Box::new(prelude_open)).err().expect("open prelude must not be emptied");
        assert!(!kept.released(), "prelude allocator must not be reset");
    }

    /// With no memory for another host list the recording goes on in the one it has, and the
    /// next try comes after another list's worth of work.
    #[test]
    fn a_cut_without_a_fresh_list_is_not_tried_at_every_call() {
        let (part0, _log) = mock_host_list();
        let mut word: u64 = 0;
        part0.defer_write((&raw mut word).cast::<u8>(), Written::Value(1), 4);
        let mut list = test_list(part0);
        let this: This = std::ptr::from_mut::<List>(&mut *list).cast();
        let mut tries = 0;
        for _ in 0..128 {
            maybe_cut_with(this, 4, 256, false, || {
                tries += 1;
                None
            });
        }
        assert!(list.earlier.is_empty());
        assert_eq!(tries, 2);
    }

    /// A write queued before a cut still comes before what the part after it reads.
    #[test]
    fn a_write_queued_before_a_cut_is_known_after_it() {
        let (part0, _log0) = mock_host_list();
        part0.defer_copy(0x1000 as *mut u8, 0x9000 as *const u8, 64, crate::host::StepFrom::CopyRegion);
        let mut list = test_list(part0);
        assert!(parts_write_to(&list, 0x1020, 16));
        let (part1, _log1) = mock_host_list();
        let before = list.host.replace(Box::new(part1)).unwrap();
        list.earlier.push(Part { waits: Vec::new(), host: before });
        assert!(parts_write_to(&list, 0x1020, 16));
        assert!(!parts_write_to(&list, 0x1040, 16), "beside the write");
        assert!(!list.host.as_ref().unwrap().has_deferred_write_to(0x1020, 16), "the last part alone has none");
    }

    /// The long dispatch of a row goes into a host list of its own ahead of the row's
    /// (`crate::long_first`), and stays in its place if other work came between.
    #[test]
    fn the_long_dispatch_of_a_row_runs_before_the_row() {
        use crate::long_first::Role;
        if !crate::perf_flags::list_state_unlocked() {
            return;
        }
        let mut word: u64 = 0;
        let at = (&raw mut word) as u64;
        let touch = |list: &List| list.host.as_ref().unwrap().defer_write(at as *mut u8, Written::Value(1), 4);
        let (part0, log0) = mock_host_list();
        let mut list = test_list(part0);
        let this: This = std::ptr::from_mut::<List>(&mut *list).cast();
        let mut logs = vec![log0];
        let mut go = |list: &mut List, role: Role| {
            let step = row_dispatch_with(this, true, false, Some(role), || {
                let (fresh, log) = mock_host_list();
                logs.push(log);
                Some(Box::new(fresh))
            });
            let ran_in = std::ptr::from_ref(list.host.as_deref().unwrap());
            row_dispatched(this, step);
            ran_in
        };
        touch(&list);
        // Without the dispatch it stands behind, the first material opens nothing.
        go(&mut list, Role::Head);
        go(&mut list, Role::Long);
        assert!(list.earlier.is_empty());
        // The row: cut at its first dispatch, the long one ahead of it.
        go(&mut list, Role::Before);
        let row = go(&mut list, Role::Head);
        assert_eq!(list.earlier.len(), 1);
        assert_eq!(go(&mut list, Role::Other), row);
        list.host.as_ref().unwrap().lane.fork(2);
        list.host.as_ref().unwrap().lane.join(5);
        let front = go(&mut list, Role::Long);
        let places = |host: &crate::host::HostList| {
            let mut ahead = [0; 2];
            host.lane.places(&mut ahead);
            ahead
        };
        assert_eq!(places(&list.earlier[1].host), [2, 5], "the lanes' places move ahead with it");
        assert_eq!(places(list.host.as_deref().unwrap()), [0, 0]);
        assert_ne!(front, row);
        assert_eq!(list.earlier.len(), 2);
        assert!(std::ptr::eq(&*list.earlier[1].host, front), "between what came before and the row");
        assert_eq!(go(&mut list, Role::Other), row, "the row goes on where it was");
        // Other work on the list ends the row.
        let _ = host_list(this);
        assert_eq!(go(&mut list, Role::Long), row);
        // So does a barrier of the layer's own.
        list.row.before = true;
        touch(&list);
        let row = go(&mut list, Role::Head);
        list.host.as_ref().unwrap().noted_barrier();
        let parts = list.earlier.len();
        assert_eq!(go(&mut list, Role::Long), row);
        assert_eq!(list.earlier.len(), parts);
        assert_eq!(close(this), S_OK);
        drop(go);
        for log in &logs {
            log.assert_no_failures();
            assert_eq!(log.ops.lock().unwrap().last(), Some(&MockListPixOp::Close));
        }
    }

    #[test]
    fn a_piece_of_a_lane_stands_between_the_parts_around_it() {
        let viewport = windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT { Width: 64.0, Height: 32.0, MaxDepth: 1.0, ..Default::default() };
        let (before, log_before) = mock_host_list();
        let (mut piece, log_piece) = mock_host_list();
        let (behind, log_behind) = mock_host_list();
        piece.compute_list = true;
        piece.lane.set_lane(Some(2));
        let mut list = test_list(before);
        let this: This = std::ptr::from_mut::<List>(&mut *list).cast();
        go_on_in(&mut list, Box::new(piece));
        crate::barriers::piece_begins(list.host.as_deref().unwrap());
        // State of the graphics stages is kept for the list behind the piece.
        set_state(this, |host, s| s.set_viewports(host, &[viewport]));
        // A cut for the list's length keeps the lane.
        list.host.as_ref().unwrap().defer_write(8 as *mut u8, Written::Value(1), 4);
        list.cut_units = 256;
        // (Of the type of the one that is cut: `maybe_cut`.)
        let (mut more, log_more) = mock_host_list();
        more.compute_list = true;
        maybe_cut_with(this, 4, 256, false, || Some(Box::new(more)));
        assert_eq!(list.host.as_ref().unwrap().lane.lane(), Some(2));
        go_on_in(&mut list, Box::new(behind));
        assert_eq!(close(this), S_OK);

        let lanes: Vec<Option<u8>> = host_lists_of(this).iter().map(|h| h.lane.lane()).collect();
        assert_eq!(lanes, [None, Some(2), Some(2), None]);
        assert!(!log_before.ops.lock().unwrap().iter().any(|op| matches!(op, MockListPixOp::Global(_))));
        assert!(log_piece.ops.lock().unwrap().iter().any(|op| matches!(op, MockListPixOp::Global(_) | MockListPixOp::Barrier(_))));
        for log in [&log_before, &log_piece, &log_more, &log_behind] {
            log.assert_no_failures();
            assert_eq!(log.ops.lock().unwrap().last(), Some(&MockListPixOp::Close));
        }
        // The lists of the piece take no state of the graphics stages, the one behind it does.
        let viewports = |log: &MockListLog| log.ops.lock().unwrap().iter().filter(|op| matches!(op, MockListPixOp::Viewports(1))).count();
        assert_eq!([&log_piece, &log_more, &log_behind].map(viewports), [0, 0, 1]);
        // Nothing of it lives on in a list used again.
        let host = list.host.as_ref().unwrap();
        host.lane.set_lane(Some(1));
        host.lane.join(3);
        // (A list that was opened is emptied as it is given back. A stand-in never is
        // opened; one that holds something counts as such.)
        host.hold(Box::new(()));
        host.release();
        let mut places = [0; 2];
        host.lane.places(&mut places);
        assert_eq!((host.lane.lane(), places), (None, [0; 2]));
    }

    #[test]
    fn maybe_cut_splits_long_indirect_mesh_runs_and_skips_when_limit_is_zero() {
        let (part0, log0) = mock_host_list();
        let mut list = test_list(part0);
        let this: This = std::ptr::from_mut::<List>(&mut *list).cast();
        let mut scratch_word: u64 = 0;
        let scratch_addr = (&raw mut scratch_word) as u64;

        // Limit 0 (non-Intel default): never cuts regardless of indirect mesh count.
        list.host
            .as_ref()
            .unwrap()
            .defer_write(scratch_addr as *mut u8, Written::Value(1), 4);
        for _ in 0..64 {
            maybe_cut_with(this, indirect_cut_units(10, 8), 0, false, || {
                panic!("limit=0 must not allocate a fresh host list");
            });
        }
        assert!(list.earlier.is_empty());

        // Limit 256 with mesh weight 8 and CUT_REPLAY = 8: 31 draws fit on part 0
        // (248 < 256); the 32nd cuts to part 1 (cut_units = 16), 30 draws fit on
        // part 1 (248 < 256); the 62nd cuts to part 2 (cut_units = 16), plus 2 more = 32.
        let mut logs = vec![log0];
        for draw in 0..64 {
            let units = indirect_cut_units(10, 8);
            maybe_cut_with(this, units, 256, false, || {
                let (fresh, log) = mock_host_list();
                logs.push(log);
                Some(Box::new(fresh))
            });
            // Touch the active host list as a recorded indirect mesh draw does.
            list.host
                .as_ref()
                .unwrap()
                .defer_write(scratch_addr as *mut u8, Written::Value(draw), 4);
        }
        assert_eq!(list.earlier.len(), 2, "64 indirect mesh draws at weight 8 / limit 256 must split into 3 parts");
        assert_eq!(logs.len(), 3);
        assert_eq!(list.cut_units, 32);
        assert_eq!(close(this), S_OK);
        for log in &logs {
            log.assert_no_failures();
            assert_eq!(log.ops.lock().unwrap().last(), Some(&MockListPixOp::Close));
        }
    }

    #[test]
    fn hot2a_boxed_detach_size_and_microbench() {
        use std::hint::black_box;
        use std::time::Instant;

        let detached_sz = std::mem::size_of::<Detached>();
        let state_sz = std::mem::size_of::<crate::draw::State>();
        let host_sz = std::mem::size_of::<crate::host::HostList>();
        assert!(
            detached_sz <= 64,
            "Detached should be <= 64 bytes with boxed HostList/State, got {detached_sz} (State={state_sz}, HostList={host_sz})"
        );

        // Microbench: moving boxed State vs moving State by value across 16-list detach+recycle.
        let n_lists = 16usize;
        let iters = 2_000usize;
        let mut inline_spare: Vec<crate::draw::State> = (0..n_lists).map(|_| Default::default()).collect();
        let mut inline_slots: Vec<crate::draw::State> = (0..n_lists).map(|_| Default::default()).collect();
        let t_old = Instant::now();
        for _ in 0..iters {
            let mut taken: Vec<Option<crate::draw::State>> = Vec::new();
            let mut seen: Vec<(usize, Vec<usize>)> = Vec::new();
            for (i, slot) in inline_slots.iter_mut().enumerate() {
                let sp = inline_spare.pop().unwrap_or_default();
                let st = std::mem::replace(slot, sp);
                let mut places = Vec::with_capacity(1);
                places.push(taken.len());
                taken.push(Some(st));
                seen.push((i, places));
            }
            black_box(seen.len());
            for st in taken.into_iter().flatten() {
                inline_spare.push(st);
            }
        }
        let dt_old = t_old.elapsed();

        let mut boxed_spare: Vec<Box<crate::draw::State>> = (0..n_lists).map(|_| Default::default()).collect();
        let mut boxed_slots: Vec<Box<crate::draw::State>> = (0..n_lists).map(|_| Default::default()).collect();
        let t_new = Instant::now();
        for _ in 0..iters {
            let mut taken: Vec<Option<Box<crate::draw::State>>> = Vec::with_capacity(n_lists);
            let mut seen: Vec<(usize, std::ops::Range<usize>)> = Vec::with_capacity(n_lists);
            for (i, slot) in boxed_slots.iter_mut().enumerate() {
                let sp = boxed_spare.pop().unwrap_or_default();
                let st = std::mem::replace(slot, sp);
                let start = taken.len();
                taken.push(Some(st));
                seen.push((i, start..taken.len()));
            }
            black_box(seen.len());
            for st in taken.into_iter().flatten() {
                boxed_spare.push(st);
            }
        }
        let dt_new = t_new.elapsed();
        eprintln!(
            "BENCH_HOT2A list_boxed_detach (Detached={}B vs State={}B+HostList={}B, 16 lists x {iters}): old={:.1} ns/list new={:.1} ns/list speedup={:.1}x",
            detached_sz,
            state_sz,
            host_sz,
            dt_old.as_nanos() as f64 / (iters as f64 * n_lists as f64),
            dt_new.as_nanos() as f64 / (iters as f64 * n_lists as f64),
            dt_old.as_secs_f64() / dt_new.as_secs_f64().max(1e-9),
        );
    }

    #[test]
    fn cpue_list_unit_checks_and_microbenchmarks() {
        use std::hint::black_box;
        use std::sync::Mutex;
        use std::time::Instant;

        // 1. Verify ran_bitmask matches ran.contains across 0..128 including >= 64 fallback.
        let ran = vec![0usize, 3, 7, 15, 31, 63, 64, 77, 127];
        let mask = ran_bitmask(&ran);
        for i in 0..128usize {
            let fast = if i < 64 { (mask >> i) & 1 != 0 } else { ran.contains(&i) };
            assert_eq!(fast, ran.contains(&i), "ran_bitmask mismatch at i={i}");
        }

        // 2. Verify IdlePool direct/compute separation & LIFO order.
        let mut pool = IdlePool::new();
        let (h1, _) = mock_host_list();
        let (h2, _) = mock_host_list();
        pool.push(Box::new(h1), 4096);
        pool.push(Box::new(h2), 8192);
        assert_eq!(pool.len(), 2);
        assert_eq!(pool.bytes, 12288);
        assert!(pool.pop(true).is_none());
        assert!(pool.pop(false).is_some());
        assert_eq!(pool.len(), 1);
        assert_eq!(pool.bytes, 4096);
        assert!(pool.pop(false).is_some());
        assert_eq!(pool.len(), 0);
        assert_eq!(pool.bytes, 0);

        // 3. Microbench: list::detach batch pop (1 IDLE lock + 1 SPARE_STATES lock + TLS scratch)
        //    vs legacy per-list loop (N IDLE rposition locks + N SPARE_STATES locks + heap seen).
        let n_lists = 16usize;
        let iters = 5_000usize;
        let idle_legacy: Mutex<(Vec<(Box<u64>, bool, u64)>, u64)> =
            Mutex::new(((0..64u64).map(|k| (Box::new(k), false, 4096)).collect(), 64 * 4096));
        let spare_legacy: Mutex<Vec<Box<u64>>> = Mutex::new((0..64u64).map(Box::new).collect());

        let t_detach_old = Instant::now();
        let mut acc_old = 0u64;
        for _ in 0..iters {
            let mut taken: Vec<(Box<u64>, Box<u64>)> = Vec::with_capacity(n_lists);
            let mut seen: Vec<(usize, std::ops::Range<usize>)> = Vec::with_capacity(n_lists);
            let mut order: Vec<usize> = Vec::with_capacity(n_lists);
            for i in 0..n_lists {
                if let Some((_, r)) = seen.iter().find(|(t, _)| *t == i) {
                    order.extend(r.clone());
                    continue;
                }
                let h = {
                    let mut g = idle_legacy.lock().unwrap();
                    let at = g.0.iter().rposition(|x| !x.1).unwrap();
                    let (b, _, sz) = g.0.swap_remove(at);
                    g.1 -= sz;
                    b
                };
                let s = spare_legacy.lock().unwrap().pop().unwrap();
                let start = taken.len();
                acc_old ^= *h ^ *s;
                taken.push((h, s));
                let end = taken.len();
                order.extend(start..end);
                seen.push((i, start..end));
            }
            black_box(order.len());
            // Return to pools for next iter.
            let mut g = idle_legacy.lock().unwrap();
            let mut sp = spare_legacy.lock().unwrap();
            for (h, s) in taken {
                g.0.push((h, false, 4096));
                g.1 += 4096;
                sp.push(s);
            }
        }
        let dt_detach_old = t_detach_old.elapsed();

        let idle_split: Mutex<(Vec<(Box<u64>, u64)>, Vec<(Box<u64>, u64)>, u64)> =
            Mutex::new(((0..64u64).map(|k| (Box::new(k), 4096)).collect(), Vec::new(), 64 * 4096));
        let spare_batch: Mutex<Vec<Box<u64>>> = Mutex::new((0..64u64).map(Box::new).collect());
        let mut scr_h: Vec<Box<u64>> = Vec::new();
        let mut scr_s: Vec<Box<u64>> = Vec::new();
        let mut scr_seen: Vec<(usize, std::ops::Range<usize>)> = Vec::new();

        let t_detach_new = Instant::now();
        let mut acc_new = 0u64;
        for _ in 0..iters {
            scr_h.clear();
            scr_s.clear();
            scr_seen.clear();
            {
                let mut g = idle_split.lock().unwrap();
                for _ in 0..n_lists {
                    let (b, sz) = g.0.pop().unwrap();
                    g.2 -= sz;
                    scr_h.push(b);
                }
            }
            {
                let mut sp = spare_batch.lock().unwrap();
                let split = sp.len() - n_lists;
                scr_s.extend(sp.drain(split..));
            }
            let mut taken: Vec<(Box<u64>, Box<u64>)> = Vec::with_capacity(n_lists);
            let mut order: Vec<usize> = Vec::with_capacity(n_lists);
            for i in 0..n_lists {
                if let Some((_, r)) = scr_seen.iter().find(|(t, _)| *t == i) {
                    order.extend(r.clone());
                    continue;
                }
                let h = scr_h.pop().unwrap();
                let s = scr_s.pop().unwrap();
                let start = taken.len();
                acc_new ^= *h ^ *s;
                taken.push((h, s));
                let end = taken.len();
                order.extend(start..end);
                scr_seen.push((i, start..end));
            }
            black_box(order.len());
            let mut g = idle_split.lock().unwrap();
            let mut sp = spare_batch.lock().unwrap();
            for (h, s) in taken {
                g.0.push((h, 4096));
                g.2 += 4096;
                sp.push(s);
            }
        }
        let dt_detach_new = t_detach_new.elapsed();
        black_box((acc_old, acc_new));
        eprintln!(
            "BENCH_CPUE list_detach_batch (16 lists x {iters}): old={:.1} ns/submit new={:.1} ns/submit speedup={:.2}x",
            dt_detach_old.as_nanos() as f64 / iters as f64,
            dt_detach_new.as_nanos() as f64 / iters as f64,
            dt_detach_old.as_secs_f64() / dt_detach_new.as_secs_f64().max(1e-9),
        );

        // 4. Microbench: list::recycle fast (TLS scratch + atomic IDLE_LEN + ran_bitmask)
        //    vs legacy (per-call Vec allocs + 2x IDLE lock + O(N^2) ran.contains).
        let ran_16: Vec<usize> = (0..n_lists).collect();
        let idle_len_atom = std::sync::atomic::AtomicUsize::new(16);
        let t_rec_old = Instant::now();
        for _ in 0..iters {
            let mut states: Vec<usize> = Vec::with_capacity(n_lists);
            let mut to_idle: Vec<(usize, u64)> = Vec::with_capacity(n_lists);
            let idle_len = idle_legacy.lock().unwrap().0.len();
            let mut projected = idle_len;
            for i in 0..n_lists {
                states.push(i);
                if ran_16.contains(&i) && projected < IDLE_MOST.0 {
                    to_idle.push((i, 4096));
                    projected += 1;
                }
            }
            let _g = idle_legacy.lock().unwrap();
            black_box((states.len(), to_idle.len()));
        }
        let dt_rec_old = t_rec_old.elapsed();

        let mut rec_states: Vec<usize> = Vec::new();
        let mut rec_to_idle: Vec<(usize, u64)> = Vec::new();
        let t_rec_new = Instant::now();
        for _ in 0..iters {
            rec_states.clear();
            rec_to_idle.clear();
            let mask = ran_bitmask(&ran_16);
            let mut projected = idle_len_atom.load(std::sync::atomic::Ordering::Relaxed);
            for i in 0..n_lists {
                rec_states.push(i);
                let was_run = if i < 64 { (mask >> i) & 1 != 0 } else { ran_16.contains(&i) };
                if was_run && projected < IDLE_MOST.0 {
                    rec_to_idle.push((i, 4096));
                    projected += 1;
                }
            }
            let _g = idle_split.lock().unwrap();
            black_box((rec_states.len(), rec_to_idle.len()));
        }
        let dt_rec_new = t_rec_new.elapsed();
        eprintln!(
            "BENCH_CPUE list_recycle_fast (16 lists x {iters}): old={:.1} ns/submit new={:.1} ns/submit speedup={:.2}x",
            dt_rec_old.as_nanos() as f64 / iters as f64,
            dt_rec_new.as_nanos() as f64 / iters as f64,
            dt_rec_old.as_secs_f64() / dt_rec_new.as_secs_f64().max(1e-9),
        );

        // 5. Microbench: list_hot_inline (count_draw + maybe_cut cached inline vs legacy out-of-line).
        let hot_iters = 200_000usize;
        let t_hot_old = Instant::now();
        for _ in 0..hot_iters {
            crate::framewaits::happened(crate::framewaits::Then::Draw);
            maybe_cut_legacy(std::ptr::null(), 4);
        }
        let dt_hot_old = t_hot_old.elapsed();

        let t_hot_new = Instant::now();
        for _ in 0..hot_iters {
            count_draw();
            maybe_cut(std::ptr::null(), 4);
        }
        let dt_hot_new = t_hot_new.elapsed();
        eprintln!(
            "BENCH_CPUE list_hot_inline ({hot_iters} calls): old={:.2} ns/call new={:.2} ns/call speedup={:.2}x",
            dt_hot_old.as_nanos() as f64 / hot_iters as f64,
            dt_hot_new.as_nanos() as f64 / hot_iters as f64,
            dt_hot_old.as_secs_f64() / dt_hot_new.as_secs_f64().max(1e-9),
        );
    }
}

#[cfg(test)]
mod legacy_barrier_tests {
    use super::{
        Barrier, LegacyBarrierHost, This, UAV_BARRIER, legacy_barrier_records, resolve_legacy_barrier,
        translate_barrier_call,
    };
    use std::sync::Arc;

    /// Transitions side by side are one batch; an aliasing or UAV barrier
    /// between them ends it, before that barrier is looked at.
    #[test]
    fn a_batch_of_transitions_ends_at_any_other_barrier() {
        let of = |kind: u32, id: usize| Barrier { kind, first: id as This, ..UAV_BARRIER };
        let title = [of(0, 1), of(0, 2), of(1, 3), of(0, 4), of(2, 5), of(2, 6), of(0, 7), of(0, 8)];
        let seen = std::cell::RefCell::new(Vec::new());
        let mut left = vec![crate::barriers::Transition { resource: 99, subresource: 0, before: 0, after: 0 }];
        let host = translate_barrier_call(
            &title,
            &mut left,
            |b, transitions| {
                if b.kind == 0 {
                    let resource = b.first as usize;
                    transitions.push(crate::barriers::Transition { resource, subresource: 0, before: 0, after: 0 });
                    return None;
                }
                seen.borrow_mut().push(vec![b.first as usize]);
                Some(*b)
            },
            |batch| seen.borrow_mut().push(batch.iter().map(|t| t.resource).collect()),
        );
        assert_eq!(*seen.borrow(), [vec![1, 2], vec![3], vec![4], vec![5], vec![6], vec![7, 8]]);
        assert_eq!(host.iter().map(|b| b.first as usize).collect::<Vec<_>>(), [3, 5, 6]);
        assert!(left.is_empty(), "nothing is left for the next call");
    }

    #[test]
    fn legacy_barrier_storage_preserves_order_when_inline_and_when_spilled() {
        let title: [Barrier; 18] = std::array::from_fn(|i| Barrier { second: i as u64, ..UAV_BARRIER });
        for (input, spill) in [(&title[..0], false), (&title[..14], false), (&title[..16], true)] {
            let mut out = legacy_barrier_records(input, |b| (b.second % 2 == 0).then_some(*b));
            out.push(UAV_BARRIER);
            assert_eq!(out.spilled(), spill);
            assert_eq!(out.len(), input.len().div_ceil(2) + 1);
            for (i, b) in out[..out.len() - 1].iter().enumerate() {
                assert_eq!(b.second, (i * 2) as u64);
            }
            assert_eq!(out.last().expect("appended UAV").kind, UAV_BARRIER.kind);
        }
    }

    #[test]
    fn uav_barrier_on_depth_twin_retains_twin_and_rewrites_pointer() {
        let twin = Arc::new(10u32);
        let title_depth = 0x1000usize as This;
        let host_twin_ptr = 0x2000usize as This;
        let b = Barrier { kind: 2, flags: 0, first: title_depth, second: 0, last: 0 };

        let mut held_twins: Vec<Arc<u32>> = Vec::new();
        let mut held_owned: Vec<Arc<u32>> = Vec::new();
        let out = resolve_legacy_barrier(
            &b,
            |r, prefer_twin| {
                assert_eq!(r, title_depth);
                assert!(prefer_twin);
                Some(LegacyBarrierHost::Twin(host_twin_ptr, Arc::clone(&twin)))
            },
            |t| held_twins.push(t),
            |o| held_owned.push(o),
        )
        .expect("resolved UAV barrier");

        assert_eq!(out.first, host_twin_ptr);
        assert_eq!(held_twins.len(), 1);
        assert!(held_owned.is_empty());

        let weak = Arc::downgrade(&twin);
        drop(twin);
        assert!(weak.upgrade().is_some(), "twin must remain alive while list holds it");
        held_twins.clear();
        assert!(weak.upgrade().is_none(), "twin must drop once list clears");
    }

    #[test]
    fn uav_and_aliasing_barriers_on_owned_textures_retain_owners() {
        let owned_a = Arc::new(1u32);
        let owned_b = Arc::new(2u32);
        let title_a = 0x1000usize as This;
        let title_b = 0x2000usize as This;
        let host_a = 0xA000usize as This;
        let host_b = 0xB000usize as This;

        let alias = Barrier {
            kind: 1,
            flags: 0,
            first: title_a,
            second: title_b as u64,
            last: 0,
        };
        let mut held_twins: Vec<Arc<u32>> = Vec::new();
        let mut held_owned: Vec<Arc<u32>> = Vec::new();
        let out_alias = resolve_legacy_barrier(
            &alias,
            |r, prefer_twin| {
                assert!(!prefer_twin);
                if r == title_a {
                    Some(LegacyBarrierHost::Owned(host_a, Arc::clone(&owned_a)))
                } else {
                    Some(LegacyBarrierHost::Owned(host_b, Arc::clone(&owned_b)))
                }
            },
            |t| held_twins.push(t),
            |o| held_owned.push(o),
        )
        .expect("resolved aliasing barrier");

        assert_eq!(out_alias.first, host_a);
        assert_eq!(out_alias.second, host_b as u64);
        assert!(held_twins.is_empty());
        assert_eq!(held_owned.len(), 2);

        let uav = Barrier { kind: 2, flags: 0, first: title_a, second: 0, last: 0 };
        let out_uav = resolve_legacy_barrier(
            &uav,
            |r, prefer_twin| {
                assert_eq!(r, title_a);
                assert!(prefer_twin);
                Some(LegacyBarrierHost::Owned(host_a, Arc::clone(&owned_a)))
            },
            |t| held_twins.push(t),
            |o| held_owned.push(o),
        )
        .expect("resolved owned UAV barrier");

        assert_eq!(out_uav.first, host_a);
        assert_eq!(Arc::strong_count(&owned_a), 3);
        assert_eq!(Arc::strong_count(&owned_b), 2);
    }

    #[test]
    fn aliasing_barrier_rejecting_second_resource_retains_nothing() {
        let owned_a = Arc::new(1u32);
        let title_a = 0x1000usize as This;
        let title_b = 0x2000usize as This;
        let host_a = 0xA000usize as This;
        let alias = Barrier {
            kind: 1,
            flags: 0,
            first: title_a,
            second: title_b as u64,
            last: 0,
        };

        let mut held_twins: Vec<Arc<u32>> = Vec::new();
        let mut held_owned: Vec<Arc<u32>> = Vec::new();
        let out = resolve_legacy_barrier(
            &alias,
            |r, _| {
                if r == title_a {
                    Some(LegacyBarrierHost::Owned(host_a, Arc::clone(&owned_a)))
                } else {
                    None
                }
            },
            |t| held_twins.push(t),
            |o| held_owned.push(o),
        );

        assert!(out.is_none());
        assert!(held_twins.is_empty());
        assert!(held_owned.is_empty());
        assert_eq!(Arc::strong_count(&owned_a), 1);
    }

    #[test]
    fn null_and_title_managed_barriers_retain_nothing() {
        let null_uav = Barrier { kind: 2, flags: 0, first: std::ptr::null(), second: 0, last: 0 };
        let mut held_twins: Vec<Arc<u32>> = Vec::new();
        let mut held_owned: Vec<Arc<u32>> = Vec::new();
        let out_null = resolve_legacy_barrier(
            &null_uav,
            |_, _| -> Option<LegacyBarrierHost<Arc<u32>, Arc<u32>>> {
                panic!("null barrier should not resolve")
            },
            |t| held_twins.push(t),
            |o| held_owned.push(o),
        )
        .expect("null UAV barrier");
        assert!(out_null.first.is_null());

        let title_uav = Barrier { kind: 2, flags: 0, first: 0x3000usize as This, second: 0, last: 0 };
        let out_title = resolve_legacy_barrier(
            &title_uav,
            |_, _| Some(LegacyBarrierHost::<Arc<u32>, Arc<u32>>::Null),
            |t| held_twins.push(t),
            |o| held_owned.push(o),
        )
        .expect("title-managed UAV barrier");
        assert!(out_title.first.is_null());
        assert!(held_twins.is_empty());
        assert!(held_owned.is_empty());
    }

    #[test]
    fn full_view_clear_normalizes_exact_single_mip_2d_rect_only() {
        use super::normalize_full_view_clear;
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE1D,
            D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_DIMENSION_TEXTURE3D,
        };

        let tex2d = |w: u64, h: u32, mips: u16| D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: w,
            Height: h,
            DepthOrArraySize: 1,
            MipLevels: mips,
            ..Default::default()
        };

        let full = [RECT { left: 0, top: 0, right: 1920, bottom: 1080 }];
        assert!(normalize_full_view_clear(&tex2d(1920, 1080, 1), Some(&full)).is_none());
        assert!(normalize_full_view_clear(&tex2d(1920, 1080, 1), None).is_none());

        // Partial rect stays verbatim.
        let partial = [RECT { left: 0, top: 0, right: 1919, bottom: 1080 }];
        assert!(normalize_full_view_clear(&tex2d(1920, 1080, 1), Some(&partial)).is_some());

        // Non-zero origin stays verbatim.
        let shifted = [RECT { left: 1, top: 0, right: 1920, bottom: 1080 }];
        assert!(normalize_full_view_clear(&tex2d(1920, 1080, 1), Some(&shifted)).is_some());

        // Negative rect coordinates stay verbatim.
        let neg = [RECT { left: 0, top: 0, right: -1, bottom: 1080 }];
        assert!(normalize_full_view_clear(&tex2d(1920, 1080, 1), Some(&neg)).is_some());

        // Multi-mip texture stays verbatim (view could target mip > 0).
        assert!(normalize_full_view_clear(&tex2d(1920, 1080, 2), Some(&full)).is_some());
        assert!(normalize_full_view_clear(&tex2d(1920, 1080, 0), Some(&full)).is_some());

        // Non-2D textures stay verbatim.
        let tex1d = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE1D,
            ..tex2d(1920, 1080, 1)
        };
        let tex3d = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D,
            ..tex2d(1920, 1080, 1)
        };
        assert!(normalize_full_view_clear(&tex1d, Some(&full)).is_some());
        assert!(normalize_full_view_clear(&tex3d, Some(&full)).is_some());

        // Multiple rects stay verbatim.
        let two = [full[0], full[0]];
        assert!(normalize_full_view_clear(&tex2d(1920, 1080, 1), Some(&two)).is_some());
    }

    #[test]
    fn split_idle_pool_hands_out_strictly_by_queue_type_lifo() {
        use super::SplitIdlePool;
        let pool: SplitIdlePool<(bool, u32)> = SplitIdlePool::new();
        assert!(pool.push_capped(false, (false, 10), 1024, false, 16, 1 << 20).is_none());
        assert!(pool.push_capped(false, (false, 11), 2048, false, 16, 1 << 20).is_none());
        assert!(pool.push_capped(true, (true, 20), 4096, false, 16, 1 << 20).is_none());
        assert_eq!(pool.len(), 3);
        assert_eq!(pool.bytes(), 1024 + 2048 + 4096);

        // Compute pop gets only compute items; direct bucket stays untouched.
        assert_eq!(pool.pop(true), Some((true, 20)));
        assert_eq!(pool.pop(true), None);
        assert_eq!(pool.len(), 2);
        assert_eq!(pool.bytes(), 1024 + 2048);

        // Direct pop gets direct items in LIFO order.
        assert_eq!(pool.pop(false), Some((false, 11)));
        assert_eq!(pool.pop(false), Some((false, 10)));
        assert_eq!(pool.pop(false), None);
        assert_eq!(pool.len(), 0);
        assert_eq!(pool.bytes(), 0);
    }

    #[test]
    fn split_idle_pool_enforces_global_count_and_byte_caps_and_keep_all() {
        use super::SplitIdlePool;
        let pool: SplitIdlePool<(bool, u32)> = SplitIdlePool::new();
        // Count cap = 3 across both queues combined.
        let mut batch = vec![
            ((false, 1), 100),
            ((true, 2), 100),
            ((false, 3), 100),
            ((true, 4), 100),
        ];
        let mut overflow = Vec::new();
        pool.push_batch_capped(&mut batch, |x| x.0, |x| x, false, 3, 10_000, &mut overflow);
        assert!(batch.is_empty());
        assert_eq!(pool.len(), 3);
        assert_eq!(pool.bytes(), 300);
        assert_eq!(overflow, vec![(true, 4)]);

        // Byte cap = 350 rejects an item whose bytes would cross it, even if count allows.
        let mut direct_out = Vec::new();
        pool.pop_batch_into(false, 1, &mut direct_out, |x| x);
        assert_eq!(direct_out, vec![(false, 3)]);
        assert_eq!(pool.len(), 2);
        assert_eq!(pool.bytes(), 200);
        assert_eq!(pool.push_capped(true, (true, 5), 200, false, 3, 350), Some((true, 5)));
        assert_eq!(pool.len(), 2);
        assert_eq!(pool.bytes(), 200);
        // keep_all bypasses caps.
        assert!(pool.push_capped(true, (true, 6), 500, true, 1, 100).is_none());
        assert_eq!(pool.len(), 3);
        assert_eq!(pool.bytes(), 700);
    }

    #[test]
    fn split_idle_pool_concurrent_direct_and_compute_never_mix_or_leak_counts() {
        use super::SplitIdlePool;
        use std::sync::Arc;
        let pool = Arc::new(SplitIdlePool::<(bool, u32)>::new());
        let direct_pool = Arc::clone(&pool);
        let compute_pool = Arc::clone(&pool);

        let t_direct = std::thread::spawn(move || {
            for i in 0..4_000u32 {
                let mut batch = vec![((false, i), 64), ((false, i + 10_000), 64)];
                let mut overflow = Vec::new();
                direct_pool.push_batch_capped(&mut batch, |x| x.0, |x| x, false, 64, 1 << 20, &mut overflow);
                let mut got = Vec::new();
                direct_pool.pop_batch_into(false, 2, &mut got, |x| x);
                for (is_compute, _) in got {
                    assert!(!is_compute, "direct recorder received a compute list");
                }
            }
        });
        let t_compute = std::thread::spawn(move || {
            for i in 0..4_000u32 {
                let mut batch = vec![((true, i), 128), ((true, i + 10_000), 128)];
                let mut overflow = Vec::new();
                compute_pool.push_batch_capped(&mut batch, |x| x.0, |x| x, false, 64, 1 << 20, &mut overflow);
                let mut got = Vec::new();
                compute_pool.pop_batch_into(true, 2, &mut got, |x| x);
                for (is_compute, _) in got {
                    assert!(is_compute, "compute recorder received a direct list");
                }
            }
        });
        t_direct.join().unwrap();
        t_compute.join().unwrap();

        while let Some((is_compute, _)) = pool.pop(false) {
            assert!(!is_compute);
        }
        while let Some((is_compute, _)) = pool.pop(true) {
            assert!(is_compute);
        }
        assert_eq!(pool.len(), 0);
        assert_eq!(pool.bytes(), 0);
    }
}

#[cfg(test)]
mod spec_guard_tests {
    use super::{
        ALLOCATOR_IIDS, BlockLayout, COPY_DEST, COPY_SOURCE, CopyLocation, LIST_IIDS,
        ResolveDispatch, S_OK, STAGED_COPY_NO_BUFFER, STAGED_COPY_REFUSED, STAGED_COPY_STAGED,
        StagedTextureCopyStats, TextureCopyRoute, This, close, concrete_copy_format,
        copy_format_block, copy_format_family, copy_texture_region, create_allocator, create_list,
        dsv_clear_flags, format_staged_texture_copy_line, host_list, host_lists_of,
        indirect_buffer_address, indirect_record_bytes, note_incompatible_texture_copy,
        plan_staged_texture_copy, record_staged_copy, resolve_dispatch, resolve_range_fits,
        take_staged_texture_copy_stats, texture_copy_route,
        try_stage_cross_format_texture_copy,
    };
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_BOX, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE1D,
        D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_DIMENSION_TEXTURE3D,
        D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_NONE,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};

    fn resolve_texture(
        width: u64,
        height: u32,
        mips: u16,
        slices: u16,
        samples: u32,
    ) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width,
            Height: height,
            MipLevels: mips,
            DepthOrArraySize: slices,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: samples,
                Quality: 0,
            },
            ..Default::default()
        }
    }

    fn region(right: i32, bottom: i32) -> Result<ResolveDispatch, &'static str> {
        Ok(ResolveDispatch::Region(RECT {
            left: 0,
            top: 0,
            right,
            bottom,
        }))
    }

    #[test]
    fn resolve_clips_equal_bases_to_the_selected_mip() {
        let dst = resolve_texture(257, 3, 4, 3, 1);
        let src = resolve_texture(257, 3, 1, 3, 4);
        // Four mips per slice, three slices per plane: plane 1, slice 2, mip 2.
        assert_eq!(
            resolve_dispatch(&dst, [4, 3, 2], 22, &src, [1, 3, 2], 5),
            region(64, 1)
        );
        assert_eq!(
            resolve_dispatch(&dst, [4, 3, 2], 24, &src, [1, 3, 2], 5),
            Err("subresource index out of range")
        );
        assert_eq!(
            resolve_dispatch(&dst, [4, 3, 2], 22, &src, [1, 3, 2], 6),
            Err("subresource index out of range")
        );
    }

    #[test]
    fn resolve_uses_region_for_matching_mips_of_different_bases() {
        let dst = resolve_texture(512, 256, 3, 2, 1);
        let src = resolve_texture(256, 128, 1, 2, 4);
        // Slice 1, mip 1 of the destination matches slice 1 of the MSAA source.
        assert_eq!(
            resolve_dispatch(&dst, [3, 2, 1], 4, &src, [1, 2, 1], 1),
            region(256, 128)
        );
    }

    #[test]
    fn resolve_uses_full_for_matching_bases_and_selected_slices() {
        let dst = resolve_texture(512, 256, 3, 3, 1);
        let src = resolve_texture(512, 256, 1, 3, 4);
        assert_eq!(
            resolve_dispatch(&dst, [3, 3, 1], 6, &src, [1, 3, 1], 1),
            Ok(ResolveDispatch::Full)
        );
    }

    #[test]
    fn resolve_uses_region_for_different_array_sizes() {
        let dst = resolve_texture(128, 64, 1, 1, 1);
        let src = resolve_texture(128, 64, 1, 2, 4);
        assert_eq!(
            resolve_dispatch(&dst, [1, 1, 1], 0, &src, [1, 2, 1], 1),
            region(128, 64)
        );
    }

    #[test]
    fn resolve_clips_each_axis_to_the_smaller_extent() {
        let dst = resolve_texture(256, 64, 1, 1, 1);
        let src = resolve_texture(128, 128, 1, 1, 4);
        assert_eq!(
            resolve_dispatch(&dst, [1; 3], 0, &src, [1; 3], 0),
            region(128, 64)
        );
    }

    #[test]
    fn resolve_requires_msaa_to_single_sample_2d_textures() {
        use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE3D;

        let dst = resolve_texture(128, 64, 1, 1, 1);
        let src = resolve_texture(128, 64, 1, 1, 4);
        let volume_dst = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D,
            ..dst
        };
        let volume_src = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D,
            ..src
        };
        let dispatch = |to, from| resolve_dispatch(to, [1; 3], 0, from, [1; 3], 0);
        assert_eq!(dispatch(&dst, &src), Ok(ResolveDispatch::Full));
        assert_eq!(dispatch(&volume_dst, &src), Err("non-Texture2D resource"));
        assert_eq!(dispatch(&dst, &volume_src), Err("non-Texture2D resource"));
        assert_eq!(dispatch(&dst, &dst), Err("invalid MSAA sample counts"));
        assert_eq!(dispatch(&src, &src), Err("invalid MSAA sample counts"));
    }

    #[test]
    fn resolve_rejects_extents_outside_rect_range_before_clipping() {
        let dst = resolve_texture(128, 64, 1, 1, 1);
        let src = resolve_texture(128, 64, 1, 1, 4);
        let wide = resolve_texture(i32::MAX as u64 + 1, 64, 1, 1, 1);
        let tall = resolve_texture(128, i32::MAX as u32 + 1, 1, 1, 4);
        let dispatch = |to, from| resolve_dispatch(to, [1; 3], 0, from, [1; 3], 0);
        assert_eq!(dispatch(&dst, &src), Ok(ResolveDispatch::Full));
        assert_eq!(dispatch(&wide, &src), Err("resolve extent overflow"));
        assert_eq!(dispatch(&dst, &tall), Err("resolve extent overflow"));
    }

    #[test]
    fn dsv_clear_flags_rejects_zero_and_keeps_depth_stencil_bits() {
        assert_eq!(dsv_clear_flags(0), None);
        assert_eq!(dsv_clear_flags(0x8000_0000), None);
        assert_eq!(dsv_clear_flags(0xFFFF_FFFC), None);
        assert_eq!(dsv_clear_flags(1), Some(1));
        assert_eq!(dsv_clear_flags(2), Some(2));
        assert_eq!(dsv_clear_flags(3), Some(3));
        assert_eq!(dsv_clear_flags(0xFFFF_FFFF), Some(3));
    }

    #[test]
    fn resolve_range_fits_rejects_unaligned_overflow_and_out_of_bounds() {
        assert!(resolve_range_fits(0, 4, 8, 32));
        assert!(resolve_range_fits(16, 2, 8, 32));
        assert!(resolve_range_fits(0, 1, 88, 88));
        assert!(resolve_range_fits(8, 0, 8, 8));
        assert!(!resolve_range_fits(4, 1, 8, 32));
        assert!(!resolve_range_fits(1, 1, 8, 32));
        assert!(!resolve_range_fits(7, 1, 8, 32));
        assert!(!resolve_range_fits(24, 2, 8, 32));
        assert!(!resolve_range_fits(u64::MAX - 7, 1, 8, u64::MAX));
        assert!(!resolve_range_fits(0, u64::MAX, 88, u64::MAX));
    }

    #[test]
    fn indirect_record_bytes_validates_stride_alignment_and_max() {
        assert_eq!(indirect_record_bytes(&[[0, 0, 0, 0]], 16, 4), Some(64));
        assert_eq!(indirect_record_bytes(&[[0, 0, 0, 0]], 24, 2), Some(48));
        assert_eq!(indirect_record_bytes(&[[1, 0, 0, 0]], 20, 2), Some(40));
        assert_eq!(indirect_record_bytes(&[[2, 0, 0, 0]], 12, 3), Some(36));
        assert_eq!(indirect_record_bytes(&[[10, 0, 0, 0]], 12, 2), Some(24));
        assert_eq!(indirect_record_bytes(&[[105, 0, 0, 0]], 16, 1), Some(16));
        // Zero max, too-small stride, unaligned stride, empty/multi-arg, or unsupported kind.
        assert_eq!(indirect_record_bytes(&[[0, 0, 0, 0]], 16, 0), None);
        assert_eq!(indirect_record_bytes(&[[1, 0, 0, 0]], 16, 1), None);
        assert_eq!(indirect_record_bytes(&[[2, 0, 0, 0]], 8, 1), None);
        assert_eq!(indirect_record_bytes(&[[0, 0, 0, 0]], 18, 1), None);
        assert_eq!(indirect_record_bytes(&[], 16, 1), None);
        assert_eq!(indirect_record_bytes(&[[0, 0, 0, 0], [1, 0, 0, 0]], 32, 1), None);
        assert_eq!(indirect_record_bytes(&[[99, 0, 0, 0]], 16, 1), None);
    }

    #[test]
    fn indirect_buffer_address_checks_alignment_width_and_overflow() {
        assert_eq!(indirect_buffer_address(0x1000, 64, 16, 32), Some(0x1010));
        assert_eq!(indirect_buffer_address(0x1000, 64, 32, 32), Some(0x1020));
        assert_eq!(indirect_buffer_address(0x1000, 64, 0, 0), None);
        assert_eq!(indirect_buffer_address(0x1000, 64, 2, 16), None);
        assert_eq!(indirect_buffer_address(0x1000, 64, 48, 32), None);
        assert_eq!(indirect_buffer_address(u64::MAX - 8, 64, 16, 16), None);
        assert_eq!(indirect_buffer_address(0x1000, 64, u64::MAX, 4), None);
    }

    fn copy_texture_desc(
        format: u32,
        width: u64,
        height: u32,
        mips: u16,
        depth_or_array: u16,
    ) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width,
            Height: height,
            DepthOrArraySize: depth_or_array,
            MipLevels: mips,
            Format: DXGI_FORMAT(format as i32),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..Default::default()
        }
    }

    #[test]
    fn texture_copy_route_stages_incompatible_same_block_families_and_keeps_same_family_direct() {
        const BC16: BlockLayout = BlockLayout { bytes: 16, dim: 4 };
        const BC8: BlockLayout = BlockLayout { bytes: 8, dim: 4 };
        const TEXEL4: BlockLayout = BlockLayout { bytes: 4, dim: 1 };
        const TEXEL8: BlockLayout = BlockLayout { bytes: 8, dim: 1 };
        const TEXEL1: BlockLayout = BlockLayout { bytes: 1, dim: 1 };

        // Identical formats stay on the direct fast path.
        for f in [98, 77, 28, 65, 115] {
            assert_eq!(texture_copy_route(f, f), TextureCopyRoute::Direct, "identical format {f}");
        }

        // Same-family typeless / typed / sRGB pairs stay direct.
        for family_group in [
            &[97u32, 98, 99][..], // BC7
            &[76, 77, 78],        // BC3
            &[70, 71, 72],        // BC1
            &[73, 74, 75],        // BC2
            &[79, 80, 81],        // BC4
            &[82, 83, 84],        // BC5
            &[94, 95, 96],        // BC6H
            &[27, 28, 29, 30, 31, 32], // R8G8B8A8
            &[87, 90, 91],             // B8G8R8A8
            &[88, 92, 93],             // B8G8R8X8
            &[39, 40, 41, 42, 43],     // R32
            &[53, 54, 55, 56, 57, 58, 59], // R16
            &[60, 61, 62, 63, 64],     // R8 (excluding A8 = 65)
        ] {
            for &a in family_group {
                for &b in family_group {
                    assert_eq!(
                        texture_copy_route(a, b),
                        TextureCopyRoute::Direct,
                        "same-family {a} -> {b}"
                    );
                }
            }
        }

        // D3D12 native uncompressed <-> BC same block byte width stay direct.
        for (a, b) in [(3, 98), (2, 77), (17, 71), (11, 80)] {
            assert_eq!(texture_copy_route(a, b), TextureCopyRoute::Direct);
            assert_eq!(texture_copy_route(b, a), TextureCopyRoute::Direct);
        }

        // Multi-planar / stencil cross-copy preserved on direct path.
        assert_eq!(texture_copy_route(45, 61), TextureCopyRoute::Direct);
        assert_eq!(texture_copy_route(61, 45), TextureCopyRoute::Direct);

        // Cross-family 16-byte BC pairs (notably BC3 <-> BC7) require buffer staging.
        for a in [76u32, 77, 78] {
            for b in [97u32, 98, 99] {
                assert_eq!(texture_copy_route(a, b), TextureCopyRoute::Staged(BC16));
                assert_eq!(texture_copy_route(b, a), TextureCopyRoute::Staged(BC16));
            }
        }
        for (a, b) in [(74, 98), (83, 77), (95, 98)] {
            assert_eq!(texture_copy_route(a, b), TextureCopyRoute::Staged(BC16));
            assert_eq!(texture_copy_route(b, a), TextureCopyRoute::Staged(BC16));
        }

        // Cross-family 8-byte BC pairs (BC1 <-> BC4).
        for (a, b) in [(71, 80), (70, 81)] {
            assert_eq!(texture_copy_route(a, b), TextureCopyRoute::Staged(BC8));
            assert_eq!(texture_copy_route(b, a), TextureCopyRoute::Staged(BC8));
        }

        // Cross-family uncompressed same-texel-size pairs (including R8_UNORM <-> A8_UNORM).
        for (a, b) in [(28, 87), (42, 28), (42, 67), (26, 42)] {
            assert_eq!(texture_copy_route(a, b), TextureCopyRoute::Staged(TEXEL4));
            assert_eq!(texture_copy_route(b, a), TextureCopyRoute::Staged(TEXEL4));
        }
        assert_eq!(texture_copy_route(10, 17), TextureCopyRoute::Staged(TEXEL8));
        assert_eq!(texture_copy_route(17, 10), TextureCopyRoute::Staged(TEXEL8));
        assert_eq!(texture_copy_route(61, 65), TextureCopyRoute::Staged(TEXEL1));
        assert_eq!(texture_copy_route(65, 61), TextureCopyRoute::Staged(TEXEL1));

        // Mismatched block/texel sizes and UNKNOWN are incompatible.
        for (a, b) in [(71, 98), (80, 77), (61, 28), (0, 0), (0, 98), (77, 0)] {
            assert_eq!(
                texture_copy_route(a, b),
                TextureCopyRoute::Incompatible,
                "incompatible {a} -> {b}"
            );
        }
    }

    #[test]
    fn concrete_copy_format_maps_every_typeless_format_within_its_family() {
        let typeless = [
            1u32, 5, 9, 15, 23, 27, 33, 39, 48, 53, 60, 70, 73, 76, 79, 82, 90, 92, 94, 97,
        ];
        for f in 1u32..=115 {
            if let Some(block) = copy_format_block(f) {
                let concrete = concrete_copy_format(f);
                assert_eq!(
                    copy_format_family(concrete),
                    copy_format_family(f),
                    "format {f} -> {concrete} changed family"
                );
                assert_eq!(
                    copy_format_block(concrete),
                    Some(block),
                    "format {f} -> {concrete} changed block layout"
                );
                if typeless.contains(&f) {
                    assert_ne!(concrete, f, "typeless format {f} must map to concrete format");
                } else {
                    assert_eq!(concrete, f, "typed format {f} should stay unchanged");
                }
            }
        }
        assert_eq!(concrete_copy_format(39), 41);
        assert_eq!(concrete_copy_format(53), 56);
        assert_eq!(concrete_copy_format(90), 87);
        assert_eq!(concrete_copy_format(92), 88);
    }

    #[test]
    fn plan_staged_texture_copy_computes_aligned_footprints_and_small_bc_mips() {
        const BC16: BlockLayout = BlockLayout { bytes: 16, dim: 4 };
        const BC8: BlockLayout = BlockLayout { bytes: 8, dim: 4 };

        // Full 256x128 BC3_TYPELESS (76) -> BC7_UNORM_SRGB (99) mip 0.
        let src_full = copy_texture_desc(76, 256, 128, 1, 1);
        let dst_full = copy_texture_desc(99, 256, 128, 1, 1);
        let plan = plan_staged_texture_copy(&dst_full, 0, [0, 0, 0], &src_full, 0, None, BC16)
            .expect("full BC3 -> BC7 plan");
        assert_eq!(plan.src_footprint.Offset, 0);
        assert_eq!(plan.dst_footprint.Offset, 0);
        assert_eq!(plan.src_footprint.Footprint.Format, DXGI_FORMAT(77));
        assert_eq!(plan.dst_footprint.Footprint.Format, DXGI_FORMAT(99));
        assert_eq!(plan.src_footprint.Footprint.Width, 256);
        assert_eq!(plan.src_footprint.Footprint.Height, 128);
        assert_eq!(plan.src_footprint.Footprint.Depth, 1);
        assert_eq!(plan.src_footprint.Footprint.RowPitch, 1024);
        assert_eq!(plan.dst_footprint.Footprint.RowPitch, 1024);
        assert_eq!(plan.buffer_bytes, 32_768);
        assert_eq!(plan.src_box, None);

        // Non-256-multiple row width (68x16 -> 17 blocks * 16B = 272 -> 512 pitch).
        let src_odd = copy_texture_desc(77, 68, 16, 1, 1);
        let dst_odd = copy_texture_desc(98, 68, 16, 1, 1);
        let odd_plan = plan_staged_texture_copy(&dst_odd, 0, [0, 0, 0], &src_odd, 0, None, BC16)
            .expect("non-256 row width plan");
        assert_eq!(odd_plan.src_footprint.Footprint.RowPitch, 512);
        assert_eq!(odd_plan.buffer_bytes, 2_048);

        // Partial aligned box [64, 32, 0, 192, 96, 1] -> (32, 16, 0).
        let partial = plan_staged_texture_copy(
            &dst_full,
            0,
            [32, 16, 0],
            &src_full,
            0,
            Some([64, 32, 0, 192, 96, 1]),
            BC16,
        )
        .expect("partial aligned BC box");
        assert_eq!(partial.src_footprint.Footprint.Width, 128);
        assert_eq!(partial.src_footprint.Footprint.Height, 64);
        assert_eq!(partial.src_footprint.Footprint.RowPitch, 512);
        assert_eq!(partial.buffer_bytes, 8_192);
        assert_eq!(
            partial.src_box,
            Some(D3D12_BOX {
                left: 64,
                top: 32,
                front: 0,
                right: 192,
                bottom: 96,
                back: 1,
            })
        );

        // Small BC mips: 16x16 5-mip BC3 -> BC7 at mip 3 (2x2) and mip 4 (1x1).
        let src_mips = copy_texture_desc(77, 16, 16, 5, 1);
        let dst_mips = copy_texture_desc(98, 16, 16, 5, 1);
        for (mip, boxes) in [
            (3u32, &[None, Some([0, 0, 0, 2, 2, 1]), Some([0, 0, 0, 4, 4, 1])][..]),
            (4u32, &[None, Some([0, 0, 0, 1, 1, 1]), Some([0, 0, 0, 4, 4, 1])][..]),
        ] {
            for &src_box in boxes {
                let small = plan_staged_texture_copy(
                    &dst_mips, mip, [0, 0, 0], &src_mips, mip, src_box, BC16,
                )
                .expect("small BC mip plan");
                assert_eq!(small.src_footprint.Footprint.Width, 4);
                assert_eq!(small.src_footprint.Footprint.Height, 4);
                assert_eq!(small.src_footprint.Footprint.RowPitch, 256);
                assert_eq!(small.buffer_bytes, 256);
                assert_eq!(small.src_box, None);
            }
        }

        // Non-power-of-two BC texture (10x10 -> aligned 12x12) with partial box [4, 4, 0, 10, 10, 1].
        let npot_src = copy_texture_desc(77, 10, 10, 1, 1);
        let npot_dst = copy_texture_desc(98, 12, 12, 1, 1);
        let npot = plan_staged_texture_copy(
            &npot_dst,
            0,
            [0, 0, 0],
            &npot_src,
            0,
            Some([4, 4, 0, 10, 10, 1]),
            BC16,
        )
        .expect("NPOT edge box");
        assert_eq!(npot.src_footprint.Footprint.Width, 8);
        assert_eq!(npot.src_footprint.Footprint.Height, 8);
        assert_eq!(npot.src_footprint.Footprint.RowPitch, 256);
        assert_eq!(npot.buffer_bytes, 512);
        assert_eq!(
            npot.src_box,
            Some(D3D12_BOX {
                left: 4,
                top: 4,
                front: 0,
                right: 12,
                bottom: 12,
                back: 1,
            })
        );

        // Array slice subresource indexing: 256x256, 5 mips, 4 slices, sub 6 -> slice 1 mip 1 (128x128).
        let arr_src = copy_texture_desc(77, 256, 256, 5, 4);
        let arr_dst = copy_texture_desc(98, 256, 256, 5, 4);
        let arr = plan_staged_texture_copy(&arr_dst, 6, [0, 0, 0], &arr_src, 6, None, BC16)
            .expect("array mip 1 copy");
        assert_eq!(arr.src_footprint.Footprint.Width, 128);
        assert_eq!(arr.src_footprint.Footprint.Height, 128);
        assert_eq!(arr.src_footprint.Footprint.RowPitch, 512);
        assert_eq!(arr.buffer_bytes, 16_384);

        // 3D texture copy (64x64x4, mip 0 and mip 1 32x32x2, partial depth slice [0, 0, 1, 32, 32, 3]).
        let mut vol_src = copy_texture_desc(77, 64, 64, 2, 4);
        vol_src.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        let mut vol_dst = copy_texture_desc(98, 64, 64, 2, 4);
        vol_dst.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        let vol_mip1 = plan_staged_texture_copy(&vol_dst, 1, [0, 0, 0], &vol_src, 1, None, BC16)
            .expect("3D mip 1");
        assert_eq!(vol_mip1.src_footprint.Footprint.Width, 32);
        assert_eq!(vol_mip1.src_footprint.Footprint.Height, 32);
        assert_eq!(vol_mip1.src_footprint.Footprint.Depth, 2);
        assert_eq!(vol_mip1.src_footprint.Footprint.RowPitch, 256);
        assert_eq!(vol_mip1.buffer_bytes, 4_096);

        let vol_slice = plan_staged_texture_copy(
            &vol_dst,
            0,
            [0, 0, 2],
            &vol_src,
            0,
            Some([0, 0, 1, 32, 32, 3]),
            BC16,
        )
        .expect("3D partial depth slice");
        assert_eq!(vol_slice.src_footprint.Footprint.Depth, 2);
        assert_eq!(vol_slice.src_footprint.Footprint.RowPitch, 256);
        assert_eq!(vol_slice.buffer_bytes, 4_096);

        // BC1 -> BC4 (8B/block): 128x16 -> 32 blocks * 8B = 256 -> RowPitch 256, 4 block rows -> 1024.
        let bc1_src = copy_texture_desc(71, 128, 16, 1, 1);
        let bc4_dst = copy_texture_desc(80, 128, 16, 1, 1);
        let bc8 = plan_staged_texture_copy(&bc4_dst, 0, [0, 0, 0], &bc1_src, 0, None, BC8)
            .expect("BC1 -> BC4 plan");
        assert_eq!(bc8.src_footprint.Footprint.RowPitch, 256);
        assert_eq!(bc8.buffer_bytes, 1_024);
    }

    #[test]
    fn plan_staged_texture_copy_rejects_invalid_bounds_alignment_msaa_and_overflow() {
        const BC16: BlockLayout = BlockLayout { bytes: 16, dim: 4 };
        const TEXEL4: BlockLayout = BlockLayout { bytes: 4, dim: 1 };

        let src = copy_texture_desc(77, 256, 256, 3, 2);
        let dst = copy_texture_desc(98, 256, 256, 3, 2);

        // Out-of-range subresources (3 mips * 2 slices = 6).
        assert_eq!(plan_staged_texture_copy(&dst, 6, [0, 0, 0], &src, 0, None, BC16), None);
        assert_eq!(plan_staged_texture_copy(&dst, 0, [0, 0, 0], &src, 6, None, BC16), None);

        // Empty or inverted source boxes.
        for bad_box in [
            [0, 0, 0, 0, 64, 1],
            [64, 0, 0, 32, 64, 1],
            [0, 64, 0, 64, 64, 1],
            [0, 0, 1, 64, 64, 1],
        ] {
            assert_eq!(
                plan_staged_texture_copy(&dst, 0, [0, 0, 0], &src, 0, Some(bad_box), BC16),
                None
            );
        }

        // Unaligned BC source box and destination origin.
        assert_eq!(
            plan_staged_texture_copy(&dst, 0, [0, 0, 0], &src, 0, Some([2, 0, 0, 64, 64, 1]), BC16),
            None
        );
        assert_eq!(
            plan_staged_texture_copy(&dst, 0, [0, 0, 0], &src, 0, Some([0, 1, 0, 64, 64, 1]), BC16),
            None
        );
        assert_eq!(
            plan_staged_texture_copy(&dst, 0, [0, 0, 0], &src, 0, Some([0, 0, 0, 62, 64, 1]), BC16),
            None
        );
        assert_eq!(
            plan_staged_texture_copy(&dst, 0, [2, 0, 0], &src, 0, Some([0, 0, 0, 64, 64, 1]), BC16),
            None
        );
        assert_eq!(
            plan_staged_texture_copy(&dst, 0, [0, 3, 0], &src, 0, Some([0, 0, 0, 64, 64, 1]), BC16),
            None
        );

        // Source box exceeding aligned source mip bounds.
        assert_eq!(
            plan_staged_texture_copy(&dst, 0, [0, 0, 0], &src, 0, Some([0, 0, 0, 260, 64, 1]), BC16),
            None
        );
        assert_eq!(
            plan_staged_texture_copy(&dst, 0, [0, 0, 0], &src, 0, Some([0, 0, 0, 64, 260, 1]), BC16),
            None
        );
        assert_eq!(
            plan_staged_texture_copy(&dst, 0, [0, 0, 0], &src, 0, Some([0, 0, 0, 64, 64, 2]), BC16),
            None
        );

        // Destination bounds and overflow near u32::MAX.
        assert_eq!(
            plan_staged_texture_copy(&dst, 0, [224, 0, 0], &src, 0, Some([0, 0, 0, 64, 64, 1]), BC16),
            None
        );
        assert_eq!(
            plan_staged_texture_copy(
                &dst,
                0,
                [u32::MAX - 4, 0, 0],
                &src,
                0,
                Some([0, 0, 0, 8, 8, 1]),
                BC16
            ),
            None
        );

        // MSAA rejected on either side.
        let mut msaa_src = src;
        msaa_src.SampleDesc.Count = 4;
        let mut msaa_dst = dst;
        msaa_dst.SampleDesc.Count = 4;
        assert_eq!(plan_staged_texture_copy(&dst, 0, [0, 0, 0], &msaa_src, 0, None, BC16), None);
        assert_eq!(plan_staged_texture_copy(&msaa_dst, 0, [0, 0, 0], &src, 0, None, BC16), None);

        // 1D BC texture rejected.
        let mut bc_1d = copy_texture_desc(77, 64, 1, 1, 1);
        bc_1d.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE1D;
        assert_eq!(plan_staged_texture_copy(&dst, 0, [0, 0, 0], &bc_1d, 0, None, BC16), None);
        assert_eq!(plan_staged_texture_copy(&bc_1d, 0, [0, 0, 0], &src, 0, None, BC16), None);

        // Depth-stencil allows full subresource at (0,0,0), rejects partial box or non-zero origin.
        let mut d32_src = copy_texture_desc(40, 64, 64, 1, 1);
        d32_src.Flags = D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        let rgba_dst = copy_texture_desc(28, 64, 64, 1, 1);
        assert!(plan_staged_texture_copy(&rgba_dst, 0, [0, 0, 0], &d32_src, 0, None, TEXEL4).is_some());
        assert_eq!(
            plan_staged_texture_copy(
                &rgba_dst,
                0,
                [0, 0, 0],
                &d32_src,
                0,
                Some([0, 0, 0, 32, 32, 1]),
                TEXEL4
            ),
            None
        );
        let rgba_big = copy_texture_desc(28, 128, 128, 1, 1);
        assert_eq!(
            plan_staged_texture_copy(&rgba_big, 0, [4, 0, 0], &d32_src, 0, None, TEXEL4),
            None
        );
    }

    static STAGED_COPY_STATS_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn staged_texture_copy_report_line_omits_when_zero_and_formats_counts() {
        assert_eq!(
            format_staged_texture_copy_line(StagedTextureCopyStats::default()),
            None
        );
        assert_eq!(
            format_staged_texture_copy_line(StagedTextureCopyStats {
                staged: 3,
                refused: 2,
                no_buffer: 5,
                incompatible: 7,
            })
            .as_deref(),
            Some(
                "  cross-format texture copies since the last line: 3 staged, 2 refused, 5 no-buffer, 7 incompatible (kept direct)"
            )
        );
        for stats in [
            StagedTextureCopyStats {
                staged: 1,
                ..Default::default()
            },
            StagedTextureCopyStats {
                refused: 1,
                ..Default::default()
            },
            StagedTextureCopyStats {
                no_buffer: 1,
                ..Default::default()
            },
            StagedTextureCopyStats {
                incompatible: 1,
                ..Default::default()
            },
        ] {
            assert!(format_staged_texture_copy_line(stats).is_some());
        }
    }

    #[test]
    fn staged_texture_copy_counters_increment_and_reset_on_take() {
        let _guard = STAGED_COPY_STATS_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _ = take_staged_texture_copy_stats();

        for _ in 0..3 {
            record_staged_copy(STAGED_COPY_STAGED);
        }
        for _ in 0..2 {
            record_staged_copy(STAGED_COPY_REFUSED);
        }
        for _ in 0..5 {
            record_staged_copy(STAGED_COPY_NO_BUFFER);
        }
        for _ in 0..7 {
            note_incompatible_texture_copy(71, 77);
        }

        let taken = take_staged_texture_copy_stats();
        assert_eq!(
            taken,
            StagedTextureCopyStats {
                staged: 3,
                refused: 2,
                no_buffer: 5,
                incompatible: 7,
            }
        );
        assert_eq!(
            format_staged_texture_copy_line(taken).as_deref(),
            Some(
                "  cross-format texture copies since the last line: 3 staged, 2 refused, 5 no-buffer, 7 incompatible (kept direct)"
            )
        );
        let after = take_staged_texture_copy_stats();
        assert_eq!(after, StagedTextureCopyStats::default());
        assert_eq!(format_staged_texture_copy_line(after), None);
    }

    #[test]
    fn stage_cross_format_texture_copy_falls_back_and_counts_on_refused_missing_host_and_alloc_failure() {
        const BC16: BlockLayout = BlockLayout { bytes: 16, dim: 4 };
        const TEXEL4: BlockLayout = BlockLayout { bytes: 4, dim: 1 };

        let _guard = STAGED_COPY_STATS_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _ = take_staged_texture_copy_stats();

        let src = copy_texture_desc(77, 64, 64, 1, 1);
        let dst = copy_texture_desc(98, 64, 64, 1, 1);

        // 1. Refused plan (unaligned BC source box): returns false so caller falls through to direct CopyTextureRegion.
        let mut alloc_called = false;
        let mut recorded = false;
        assert!(!try_stage_cross_format_texture_copy(
            &dst,
            0,
            [0, 0, 0],
            &src,
            0,
            Some([2, 0, 0, 64, 64, 1]),
            BC16,
            |_| {
                alloc_called = true;
                Some(0xDEADu32)
            },
            |_, _| {
                recorded = true;
            },
        ));
        assert!(!alloc_called);
        assert!(!recorded);
        assert_eq!(
            take_staged_texture_copy_stats(),
            StagedTextureCopyStats {
                refused: 1,
                ..Default::default()
            }
        );

        // 2. Partial depth copy refused: returns false and counts refused.
        let mut d32_src = copy_texture_desc(40, 64, 64, 1, 1);
        d32_src.Flags = D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        let rgba_dst = copy_texture_desc(28, 64, 64, 1, 1);
        let mut depth_alloc_called = false;
        let mut depth_recorded = false;
        assert!(!try_stage_cross_format_texture_copy(
            &rgba_dst,
            0,
            [0, 0, 0],
            &d32_src,
            0,
            Some([0, 0, 0, 32, 32, 1]),
            TEXEL4,
            |_| {
                depth_alloc_called = true;
                Some(0xDEADu32)
            },
            |_, _| {
                depth_recorded = true;
            },
        ));
        assert!(!depth_alloc_called);
        assert!(!depth_recorded);
        assert_eq!(
            take_staged_texture_copy_stats(),
            StagedTextureCopyStats {
                refused: 1,
                ..Default::default()
            }
        );

        // 3. Missing host: returns false so caller falls through to direct CopyTextureRegion and counts no_buffer.
        let mut requested_bytes = None;
        let mut recorded_missing_host = false;
        let missing_host: Option<()> = None;
        assert!(!try_stage_cross_format_texture_copy(
            &dst,
            0,
            [0, 0, 0],
            &src,
            0,
            None,
            BC16,
            |bytes| {
                requested_bytes = Some(bytes);
                missing_host.and_then(|()| Some(0xBEEFu32))
            },
            |_, _| {
                recorded_missing_host = true;
            },
        ));
        assert_eq!(requested_bytes, Some(4096));
        assert!(!recorded_missing_host);
        assert_eq!(
            take_staged_texture_copy_stats(),
            StagedTextureCopyStats {
                no_buffer: 1,
                ..Default::default()
            }
        );

        // 4. uav_buffer allocation failure: returns false so caller falls through to direct CopyTextureRegion.
        let mut alloc_fail_bytes = None;
        let mut recorded_alloc_fail = false;
        let present_host = Some(());
        assert!(!try_stage_cross_format_texture_copy(
            &dst,
            0,
            [0, 0, 0],
            &src,
            0,
            None,
            BC16,
            |bytes| {
                alloc_fail_bytes = Some(bytes);
                present_host.and_then(|()| Option::<u32>::None)
            },
            |_, _| {
                recorded_alloc_fail = true;
            },
        ));
        assert_eq!(alloc_fail_bytes, Some(4096));
        assert!(!recorded_alloc_fail);
        assert_eq!(
            take_staged_texture_copy_stats(),
            StagedTextureCopyStats {
                no_buffer: 1,
                ..Default::default()
            }
        );

        // 5. Positive control: valid plan + buffer allocation returns true, records staged copy, and counts staged.
        let mut staged_bytes = None;
        let mut recorded_token = None;
        let mut recorded_plan_bytes = None;
        assert!(try_stage_cross_format_texture_copy(
            &dst,
            0,
            [0, 0, 0],
            &src,
            0,
            None,
            BC16,
            |bytes| {
                staged_bytes = Some(bytes);
                Some(0xCAFEu32)
            },
            |plan, token| {
                recorded_plan_bytes = Some(plan.buffer_bytes);
                recorded_token = Some(token);
            },
        ));
        assert_eq!(staged_bytes, Some(4096));
        assert_eq!(recorded_plan_bytes, Some(4096));
        assert_eq!(recorded_token, Some(0xCAFEu32));
        assert_eq!(
            take_staged_texture_copy_stats(),
            StagedTextureCopyStats {
                staged: 1,
                ..Default::default()
            }
        );
    }

    #[test]
    #[ignore = "requires a hardware D3D12 adapter with enhanced barriers; run in isolation"]
    fn staged_cross_format_texture_copy_readback_on_hardware() {
        use std::ptr::{from_ref, null};
        use std::sync::Arc;
        use std::sync::atomic::AtomicI32;
        use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_COMMAND_LIST_TYPE_COPY, D3D12_COMMAND_QUEUE_DESC, D3D12_FENCE_FLAG_NONE,
            D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT,
            D3D12_HEAP_TYPE_READBACK, D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
            D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
            D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_COPY_DEST, D3D12_TEXTURE_COPY_LOCATION,
            D3D12_TEXTURE_COPY_LOCATION_0, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_DATA_PITCH_ALIGNMENT,
            D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ID3D12CommandAllocator, ID3D12CommandList,
            ID3D12CommandQueue, ID3D12Device, ID3D12Fence, ID3D12GraphicsCommandList,
            ID3D12GraphicsCommandList7, ID3D12Resource,
        };
        use windows::Win32::Graphics::Dxgi::Common::{
            DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_BC3_UNORM, DXGI_FORMAT_BC7_UNORM,
            DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_R8G8B8A8_UNORM,
        };
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        use windows::core::{IUnknown, Interface};

        struct HardwareTexture(IUnknown, Arc<crate::resource::HostTexture>);

        impl HardwareTexture {
            fn new(format: DXGI_FORMAT, width: u64, height: u32) -> Self {
                Self::new_with(format, width, height, 1, D3D12_RESOURCE_FLAG_NONE)
            }

            fn new_with(
                format: DXGI_FORMAT,
                width: u64,
                height: u32,
                mips: u16,
                flags: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS,
            ) -> Self {
                let heap = D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_DEFAULT,
                    CreationNodeMask: 1,
                    VisibleNodeMask: 1,
                    ..Default::default()
                };
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: width,
                    Height: height,
                    DepthOrArraySize: 1,
                    MipLevels: mips,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Flags: flags,
                    ..Default::default()
                };
                let mut raw = null();
                assert_eq!(
                    crate::resource::create_committed(
                        null(),
                        from_ref(&heap).cast(),
                        0,
                        from_ref(&desc).cast(),
                        D3D12_RESOURCE_STATE_COMMON.0 as u32,
                        null(),
                        &crate::resource::PAGEABLE_IIDS[0],
                        &mut raw,
                    ),
                    S_OK,
                );
                assert!(!raw.is_null());
                // SAFETY: `create_committed` succeeded and returned an owned guest resource interface.
                let owner = unsafe { IUnknown::from_raw(raw.cast_mut().cast()) };
                Self(owner, crate::resource::host_copy(raw).expect("host texture"))
            }

            fn guest(&self) -> This {
                self.0.as_raw().cast()
            }
        }

        struct EventHandle(HANDLE);

        impl Drop for EventHandle {
            fn drop(&mut self) {
                // SAFETY: `EventHandle` owns this Win32 event handle.
                let _ = unsafe { CloseHandle(self.0) };
            }
        }

        fn subresource_loc(tex: &HardwareTexture, sub: u32) -> CopyLocation {
            let mut footprint = crate::resource::PlacedFootprint::default();
            footprint.offset = u64::from(sub);
            CopyLocation {
                resource: tex.guest(),
                kind: 0,
                footprint,
            }
        }

        fn new_guest_list(kind: u32) -> (IUnknown, This, IUnknown, This) {
            let mut alloc_raw = null();
            assert_eq!(
                create_allocator(null(), kind, &ALLOCATOR_IIDS[0], &mut alloc_raw),
                S_OK
            );
            assert!(!alloc_raw.is_null());
            // SAFETY: `create_allocator` returned an owned guest allocator interface.
            let alloc = unsafe { IUnknown::from_raw(alloc_raw.cast_mut().cast()) };

            let mut list_raw = null();
            assert_eq!(
                create_list(null(), 0, kind, alloc_raw, null(), &LIST_IIDS[0], &mut list_raw),
                S_OK
            );
            assert!(!list_raw.is_null());
            // SAFETY: `create_list` returned an owned guest command list interface.
            let guest_list = unsafe { IUnknown::from_raw(list_raw.cast_mut().cast()) };
            (alloc, alloc_raw, guest_list, list_raw)
        }

        fn upload_subresource(
            host: &crate::host::Host,
            hlist: &crate::host::HostList,
            tex: &HardwareTexture,
            sub: u32,
            data: &[u8],
            row_bytes: usize,
            rows: usize,
        ) {
            assert_eq!(data.len(), row_bytes * rows);
            // SAFETY: `tex.1.texture` is a live texture resource on `host.device`.
            let desc = unsafe { tex.1.texture.GetDesc() };
            let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut fp_rows = 0u32;
            let mut fp_row_bytes = 0u64;
            let mut total = 0u64;
            // SAFETY: `desc` and `sub` name a valid subresource; output pointers are valid.
            unsafe {
                host.device.GetCopyableFootprints(
                    &desc,
                    sub,
                    1,
                    0,
                    Some(&mut fp),
                    Some(&mut fp_rows),
                    Some(&mut fp_row_bytes),
                    Some(&mut total),
                );
            }
            assert_eq!(fp_rows as usize, rows);
            assert_eq!(fp_row_bytes as usize, row_bytes);
            let upload_pitch = fp.Footprint.RowPitch as usize;
            assert!(upload_pitch >= row_bytes);
            let min_total = rows
                .checked_sub(1)
                .map_or(0, |last_row| last_row * upload_pitch + row_bytes) as u64;
            assert!(total >= min_total);

            let (upload_res, mapped) = hlist.upload(host, total).expect("upload buffer");
            // SAFETY: `hlist.upload` returned a mapped upload buffer of `total` bytes
            // owned by `hlist` until reset; each row fits within `upload_pitch`.
            unsafe {
                std::ptr::write_bytes(mapped, 0xEE, total as usize);
                for r in 0..rows {
                    std::ptr::copy_nonoverlapping(
                        data.as_ptr().add(r * row_bytes),
                        mapped.add(r * upload_pitch),
                        row_bytes,
                    );
                }
                let upload_dst = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&tex.1.texture),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub },
                };
                let upload_src = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&upload_res),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: fp },
                };
                hlist
                    .list
                    .CopyTextureRegion(&upload_dst, 0, 0, 0, &upload_src, None);
            }
        }

        fn read_back_subresource(
            device: &ID3D12Device,
            cmd_list: &ID3D12GraphicsCommandList,
            texture: &ID3D12Resource,
            sub: u32,
        ) -> (ID3D12Resource, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, usize, usize) {
            // SAFETY: `texture` is a live resource on `device`.
            let desc = unsafe { texture.GetDesc() };
            let mut fp = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
            let mut rows = 0u32;
            let mut row_bytes = 0u64;
            let mut total = 0u64;
            // SAFETY: `desc` and `sub` name a valid subresource; output pointers are valid.
            unsafe {
                device.GetCopyableFootprints(
                    &desc,
                    sub,
                    1,
                    0,
                    Some(&mut fp),
                    Some(&mut rows),
                    Some(&mut row_bytes),
                    Some(&mut total),
                );
            }
            let row_bytes = usize::try_from(row_bytes).expect("row bytes fit usize");
            let rows = rows as usize;
            assert_eq!(
                fp.Footprint.RowPitch as usize,
                row_bytes.next_multiple_of(D3D12_TEXTURE_DATA_PITCH_ALIGNMENT as usize),
            );
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_READBACK,
                ..Default::default()
            };
            let buf_desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: total,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut buffer: Option<ID3D12Resource> = None;
            // SAFETY: plain readback buffer creation and open list copy on live resources.
            unsafe {
                device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &buf_desc,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        None,
                        &mut buffer,
                    )
                    .expect("create readback buffer");
                let readback = buffer.expect("readback buffer");
                let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&readback),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: fp },
                };
                let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(texture),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub },
                };
                cmd_list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
                (readback, fp, row_bytes, rows)
            }
        }

        let Some(host) = crate::host::host() else {
            eprintln!("skipped: no D3D12 host with enhanced barriers here");
            return;
        };
        eprintln!(
            "D3D12 adapter: {}",
            crate::host::wait_test_support::adapter_name(host)
        );
        static ERROR: AtomicI32 = AtomicI32::new(-1);
        let callback = crate::barriers::scope_hardware_test::Callback::listen(host, &ERROR);
        assert!(
            !xiaohu_core::switch::on("XIAOHU_D3D12_DEBUG") || callback.is_some(),
            "install Windows Graphics Tools for debug validation"
        );

        let _guard = STAGED_COPY_STATS_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _ = take_staged_texture_copy_stats();

        // 1-3. Full-subresource DIRECT-list cases (staged BC3->BC7, staged RGBA8->BGRA8, direct control).
        for (label, src_fmt, dst_fmt, width, height, block_dim, block_bytes, expected_staged) in [
            (
                "BC3_UNORM -> BC7_UNORM",
                DXGI_FORMAT_BC3_UNORM,
                DXGI_FORMAT_BC7_UNORM,
                20u32,
                12u32,
                4usize,
                16usize,
                1u64,
            ),
            (
                "R8G8B8A8_UNORM -> B8G8R8A8_UNORM",
                DXGI_FORMAT_R8G8B8A8_UNORM,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                16u32,
                4u32,
                1usize,
                4usize,
                1u64,
            ),
            (
                "R8G8B8A8_UNORM -> R8G8B8A8_UNORM (direct control)",
                DXGI_FORMAT_R8G8B8A8_UNORM,
                DXGI_FORMAT_R8G8B8A8_UNORM,
                16u32,
                4u32,
                1usize,
                4usize,
                0u64,
            ),
        ] {
            let src = HardwareTexture::new(src_fmt, u64::from(width), height);
            let dst = HardwareTexture::new(dst_fmt, u64::from(width), height);
            assert_eq!(src.1.format(), src_fmt.0 as u32);
            assert_eq!(dst.1.format(), dst_fmt.0 as u32);

            let (_alloc, _alloc_raw, _guest_list, list_raw) = new_guest_list(0);

            let row_bytes = (width as usize / block_dim) * block_bytes;
            let rows = height as usize / block_dim;
            let expected: Vec<u8> = (0..(row_bytes * rows))
                .map(|i| (i.wrapping_mul(37).wrapping_add(0x5A) ^ (i >> 3)) as u8)
                .collect();

            {
                let hlist = host_list(list_raw).expect("host command list");
                crate::barriers::title_transition(
                    hlist,
                    src.guest() as usize,
                    u32::MAX,
                    0,
                    COPY_DEST,
                );
                upload_subresource(host, hlist, &src, 0, &expected, row_bytes, rows);
                hlist.uses(src.guest(), &src.1, COPY_DEST);
                crate::barriers::title_transition(
                    hlist,
                    src.guest() as usize,
                    u32::MAX,
                    COPY_DEST,
                    COPY_SOURCE,
                );
                crate::barriers::title_transition(
                    hlist,
                    dst.guest() as usize,
                    u32::MAX,
                    0,
                    COPY_DEST,
                );
            }

            let dst_loc = subresource_loc(&dst, 0);
            let src_loc = subresource_loc(&src, 0);
            copy_texture_region(list_raw, &dst_loc, 0, 0, 0, &src_loc, null());
            assert_eq!(
                take_staged_texture_copy_stats(),
                StagedTextureCopyStats {
                    staged: expected_staged,
                    refused: 0,
                    no_buffer: 0,
                    incompatible: 0,
                },
                "{label}: unexpected copy counters",
            );

            let mut actual = vec![0xA5u8; row_bytes * rows];
            {
                let hlist = host_list(list_raw).expect("host command list");
                crate::barriers::title_transition(
                    hlist,
                    dst.guest() as usize,
                    u32::MAX,
                    COPY_DEST,
                    COPY_SOURCE,
                );
                let (readback, placed, rb_row_bytes, rb_rows) =
                    read_back_subresource(&host.device, &hlist.list, &dst.1.texture, 0);
                assert_eq!(placed.Footprint.Width, width);
                assert_eq!(placed.Footprint.Height, height);
                assert_eq!((rb_row_bytes, rb_rows), (row_bytes, rows));
                hlist.uses(dst.guest(), &dst.1, COPY_SOURCE);
                hlist.defer_read_back(readback, actual.as_mut_ptr(), [row_bytes, rows, row_bytes]);
            }

            assert_eq!(close(list_raw), S_OK);
            let runs = host_lists_of(list_raw);
            host.execute(&runs);
            // SAFETY: plain device-health query on the live host device.
            unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
            if let Some(cb) = &callback {
                cb.assert_clean();
            }
            assert_eq!(
                actual, expected,
                "{label}: destination readback bytes differ from source"
            );
            eprintln!(
                "{label}: readback matched {} bytes ({rows} rows x {row_bytes} bytes)",
                expected.len(),
            );
        }

        // 4. 10x10 BC mip (mip 1 of 20x20 2-mip texture) with partial box [4, 4, 0, 10, 10, 1] widened to 12.
        {
            let label = "BC3_UNORM -> BC7_UNORM (10x10 mip 1 box [4,4,0,10,10,1])";
            let src = HardwareTexture::new_with(
                DXGI_FORMAT_BC3_UNORM,
                20,
                20,
                2,
                D3D12_RESOURCE_FLAG_NONE,
            );
            let dst = HardwareTexture::new_with(
                DXGI_FORMAT_BC7_UNORM,
                20,
                20,
                2,
                D3D12_RESOURCE_FLAG_NONE,
            );
            assert_eq!(src.1.format(), DXGI_FORMAT_BC3_UNORM.0 as u32);
            assert_eq!(dst.1.format(), DXGI_FORMAT_BC7_UNORM.0 as u32);

            let (_alloc, _alloc_raw, _guest_list, list_raw) = new_guest_list(0);
            let block_bytes = 16usize;
            let blocks_x = 3usize;
            let blocks_y = 3usize;
            let row_bytes = blocks_x * block_bytes;
            let rows = blocks_y;
            let total_bytes = row_bytes * rows;
            let src_bytes: Vec<u8> = (0..total_bytes)
                .map(|i| (i.wrapping_mul(41).wrapping_add(0x1D) ^ (i >> 2)) as u8)
                .collect();
            let dst_init: Vec<u8> = src_bytes.iter().map(|&b| b ^ 0xA5).collect();

            {
                let hlist = host_list(list_raw).expect("host command list");
                crate::barriers::title_transition(
                    hlist,
                    src.guest() as usize,
                    u32::MAX,
                    0,
                    COPY_DEST,
                );
                crate::barriers::title_transition(
                    hlist,
                    dst.guest() as usize,
                    u32::MAX,
                    0,
                    COPY_DEST,
                );
                upload_subresource(host, hlist, &src, 1, &src_bytes, row_bytes, rows);
                upload_subresource(host, hlist, &dst, 1, &dst_init, row_bytes, rows);
                hlist.uses(src.guest(), &src.1, COPY_DEST);
                hlist.uses(dst.guest(), &dst.1, COPY_DEST);
                crate::barriers::title_transition(
                    hlist,
                    src.guest() as usize,
                    u32::MAX,
                    COPY_DEST,
                    COPY_SOURCE,
                );
            }

            let src_box = [4u32, 4, 0, 10, 10, 1];
            let dst_loc = subresource_loc(&dst, 1);
            let src_loc = subresource_loc(&src, 1);
            copy_texture_region(list_raw, &dst_loc, 4, 4, 0, &src_loc, &src_box);
            assert_eq!(
                take_staged_texture_copy_stats(),
                StagedTextureCopyStats {
                    staged: 1,
                    refused: 0,
                    no_buffer: 0,
                    incompatible: 0,
                },
                "{label}: unexpected copy counters",
            );

            let mut actual = vec![0x5Au8; total_bytes];
            {
                let hlist = host_list(list_raw).expect("host command list");
                crate::barriers::title_transition(
                    hlist,
                    dst.guest() as usize,
                    u32::MAX,
                    COPY_DEST,
                    COPY_SOURCE,
                );
                let (readback, placed, rb_row_bytes, rb_rows) =
                    read_back_subresource(&host.device, &hlist.list, &dst.1.texture, 1);
                assert_eq!(placed.Footprint.Width, 12);
                assert_eq!(placed.Footprint.Height, 12);
                assert_eq!((rb_row_bytes, rb_rows), (row_bytes, rows));
                hlist.uses(dst.guest(), &dst.1, COPY_SOURCE);
                hlist.defer_read_back(readback, actual.as_mut_ptr(), [row_bytes, rows, row_bytes]);
            }

            assert_eq!(close(list_raw), S_OK);
            let runs = host_lists_of(list_raw);
            host.execute(&runs);
            // SAFETY: plain device-health query on the live host device.
            unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
            if let Some(cb) = &callback {
                cb.assert_clean();
            }

            let mut expected = dst_init.clone();
            for by in 1..3 {
                for bx in 1..3 {
                    let off = (by * blocks_x + bx) * block_bytes;
                    expected[off..off + block_bytes]
                        .copy_from_slice(&src_bytes[off..off + block_bytes]);
                }
            }
            assert_ne!(expected, dst_init);
            assert_eq!(
                actual, expected,
                "{label}: destination mip readback bytes differ from expected partial-block result"
            );
            eprintln!(
                "{label}: readback matched {total_bytes} bytes (4 copied 4x4 blocks at [4..12, 4..12], 5 border blocks preserved)",
            );
        }

        // 5. D32_FLOAT -> R8G8B8A8_UNORM full-subresource copy at (0, 0, 0).
        {
            let label = "D32_FLOAT -> R8G8B8A8_UNORM (full copy)";
            let (width, height) = (16u32, 4u32);
            let src = HardwareTexture::new_with(
                DXGI_FORMAT_D32_FLOAT,
                u64::from(width),
                height,
                1,
                D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL | D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE,
            );
            let dst = HardwareTexture::new(DXGI_FORMAT_R8G8B8A8_UNORM, u64::from(width), height);
            assert_eq!(src.1.format(), DXGI_FORMAT_D32_FLOAT.0 as u32);
            assert_eq!(dst.1.format(), DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32);

            let (_alloc, _alloc_raw, _guest_list, list_raw) = new_guest_list(0);
            let row_bytes = width as usize * 4;
            let rows = height as usize;
            let expected: Vec<u8> = (0..(width as usize * rows))
                .flat_map(|i| (0.0625f32 + (i as f32) * 0.01171875f32).to_le_bytes())
                .collect();

            {
                let hlist = host_list(list_raw).expect("host command list");
                crate::barriers::title_transition(
                    hlist,
                    src.guest() as usize,
                    u32::MAX,
                    0,
                    COPY_DEST,
                );
                upload_subresource(host, hlist, &src, 0, &expected, row_bytes, rows);
                hlist.uses(src.guest(), &src.1, COPY_DEST);
                crate::barriers::title_transition(
                    hlist,
                    src.guest() as usize,
                    u32::MAX,
                    COPY_DEST,
                    COPY_SOURCE,
                );
                crate::barriers::title_transition(
                    hlist,
                    dst.guest() as usize,
                    u32::MAX,
                    0,
                    COPY_DEST,
                );
            }

            let dst_loc = subresource_loc(&dst, 0);
            let src_loc = subresource_loc(&src, 0);
            copy_texture_region(list_raw, &dst_loc, 0, 0, 0, &src_loc, null());
            assert_eq!(
                take_staged_texture_copy_stats(),
                StagedTextureCopyStats {
                    staged: 1,
                    refused: 0,
                    no_buffer: 0,
                    incompatible: 0,
                },
                "{label}: unexpected copy counters",
            );

            let mut actual = vec![0xA5u8; row_bytes * rows];
            {
                let hlist = host_list(list_raw).expect("host command list");
                crate::barriers::title_transition(
                    hlist,
                    dst.guest() as usize,
                    u32::MAX,
                    COPY_DEST,
                    COPY_SOURCE,
                );
                let (readback, placed, rb_row_bytes, rb_rows) =
                    read_back_subresource(&host.device, &hlist.list, &dst.1.texture, 0);
                assert_eq!(placed.Footprint.Width, width);
                assert_eq!(placed.Footprint.Height, height);
                assert_eq!((rb_row_bytes, rb_rows), (row_bytes, rows));
                hlist.uses(dst.guest(), &dst.1, COPY_SOURCE);
                hlist.defer_read_back(readback, actual.as_mut_ptr(), [row_bytes, rows, row_bytes]);
            }

            assert_eq!(close(list_raw), S_OK);
            let runs = host_lists_of(list_raw);
            host.execute(&runs);
            // SAFETY: plain device-health query on the live host device.
            unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
            if let Some(cb) = &callback {
                cb.assert_clean();
            }
            assert_eq!(
                actual, expected,
                "{label}: destination readback bytes differ from depth source"
            );
            eprintln!(
                "{label}: readback matched {} bytes ({rows} rows x {row_bytes} bytes)",
                expected.len(),
            );
        }

        // 6. Staged copy recorded on a D3D12_COMMAND_LIST_TYPE_COPY list and executed on a copy queue.
        {
            let label = "BC3_UNORM -> BC7_UNORM (D3D12_COMMAND_LIST_TYPE_COPY)";
            let (width, height) = (20u32, 12u32);
            let row_bytes = (width as usize / 4) * 16;
            let rows = height as usize / 4;
            let expected: Vec<u8> = (0..(row_bytes * rows))
                .map(|i| (i.wrapping_mul(53).wrapping_add(0x33) ^ (i >> 1)) as u8)
                .collect();

            let src = HardwareTexture::new(DXGI_FORMAT_BC3_UNORM, u64::from(width), height);
            let dst = HardwareTexture::new(DXGI_FORMAT_BC7_UNORM, u64::from(width), height);

            // Upload source on DIRECT list and return src to COMMON for COPY-queue promotion.
            {
                let (_alloc, _alloc_raw, _guest_list, upload_list_raw) = new_guest_list(0);
                let hlist = host_list(upload_list_raw).expect("upload host command list");
                crate::barriers::title_transition(
                    hlist,
                    src.guest() as usize,
                    u32::MAX,
                    0,
                    COPY_DEST,
                );
                upload_subresource(host, hlist, &src, 0, &expected, row_bytes, rows);
                hlist.uses(src.guest(), &src.1, COPY_DEST);
                crate::barriers::title_transition(
                    hlist,
                    src.guest() as usize,
                    u32::MAX,
                    COPY_DEST,
                    0,
                );
                assert_eq!(close(upload_list_raw), S_OK);
                let runs = host_lists_of(upload_list_raw);
                host.execute(&runs);
                // SAFETY: plain device-health query on the live host device.
                unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
                if let Some(cb) = &callback {
                    cb.assert_clean();
                }
            }

            // Record the staged copy onto a real D3D12_COMMAND_LIST_TYPE_COPY command list and execute on a copy queue.
            {
                // SAFETY: plain D3D12 copy queue, copy allocator, copy list, fence, and Win32 event creation.
                let (copy_queue, copy_alloc, copy_cmd, copy_cmd7, copy_fence, fence_event): (
                    ID3D12CommandQueue,
                    ID3D12CommandAllocator,
                    ID3D12GraphicsCommandList,
                    ID3D12GraphicsCommandList7,
                    ID3D12Fence,
                    EventHandle,
                ) = unsafe {
                    let q = host
                        .device
                        .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                            Type: D3D12_COMMAND_LIST_TYPE_COPY,
                            ..Default::default()
                        })
                        .expect("create D3D12 copy queue");
                    let a: ID3D12CommandAllocator = host
                        .device
                        .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)
                        .expect("create D3D12 copy allocator");
                    let l: ID3D12GraphicsCommandList = host
                        .device
                        .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &a, None)
                        .expect("create D3D12 copy command list");
                    let l7 = l.cast::<ID3D12GraphicsCommandList7>().expect("copy list7");
                    let f: ID3D12Fence = host
                        .device
                        .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                        .expect("create copy fence");
                    let ev = EventHandle(
                        CreateEventW(None, false, false, None).expect("create fence event"),
                    );
                    (q, a, l, l7, f, ev)
                };
                // SAFETY: plain type query on live copy command list.
                assert_eq!(unsafe { copy_cmd.GetType() }, D3D12_COMMAND_LIST_TYPE_COPY);

                let mut host_copy_list = host.new_closed_list().expect("host copy list container");
                host_copy_list.list = copy_cmd.clone();
                host_copy_list.list7 = copy_cmd7;

                let copy_kind = D3D12_COMMAND_LIST_TYPE_COPY.0 as u32;
                let (_copy_alloc_guest, _copy_alloc_raw, _copy_guest_list, copy_list_raw) =
                    new_guest_list(copy_kind);
                // SAFETY: `copy_list_raw` was just created by `new_guest_list` and has no concurrent user.
                if let Some(old) = unsafe { (*copy_list_raw.cast_mut().cast::<super::List>()).host.replace(Box::new(host_copy_list)) } {
                    // SAFETY: `old.list` was opened on `create_list` with nothing recorded; close before drop.
                    let _ = unsafe { old.list.Close() };
                }

                let dst_loc = subresource_loc(&dst, 0);
                let src_loc = subresource_loc(&src, 0);
                copy_texture_region(copy_list_raw, &dst_loc, 0, 0, 0, &src_loc, null());
                assert_eq!(
                    take_staged_texture_copy_stats(),
                    StagedTextureCopyStats {
                        staged: 1,
                        refused: 0,
                        no_buffer: 0,
                        incompatible: 0,
                    },
                    "{label}: unexpected copy counters",
                );

                // Close the COPY list directly (skipping HostList::close timestamp queries unsupported on COPY lists).
                // SAFETY: `copy_list_raw` holds our open `D3D12_COMMAND_LIST_TYPE_COPY` list.
                unsafe {
                    host_list(copy_list_raw)
                        .expect("host copy list")
                        .list
                        .Close()
                        .expect("close copy command list");
                    let cmd: ID3D12CommandList = copy_cmd.cast().expect("cast to ID3D12CommandList");
                    copy_queue.ExecuteCommandLists(&[Some(cmd)]);
                    copy_queue.Signal(&copy_fence, 1).expect("signal copy fence");
                    copy_fence
                        .SetEventOnCompletion(1, fence_event.0)
                        .expect("set copy fence event");
                    assert_eq!(WaitForSingleObject(fence_event.0, 10_000), WAIT_OBJECT_0);
                    host.device.GetDeviceRemovedReason().unwrap();
                }
                if let Some(cb) = &callback {
                    cb.assert_clean();
                }
                // Release the COPY HostList (and kept staging buffer) only after the copy queue fence completes.
                // SAFETY: `copy_list_raw` is closed and GPU copy execution completed above.
                let finished = unsafe { (*copy_list_raw.cast_mut().cast::<super::List>()).host.take() };
                drop(finished);
                drop(copy_cmd);
                drop(copy_alloc);
            }

            // Read back destination on DIRECT list and verify byte-for-byte parity.
            let mut actual = vec![0xA5u8; row_bytes * rows];
            {
                let (_alloc, _alloc_raw, _guest_list, rb_list_raw) = new_guest_list(0);
                let hlist = host_list(rb_list_raw).expect("readback host command list");
                crate::barriers::title_transition(
                    hlist,
                    dst.guest() as usize,
                    u32::MAX,
                    0,
                    COPY_SOURCE,
                );
                let (readback, placed, rb_row_bytes, rb_rows) =
                    read_back_subresource(&host.device, &hlist.list, &dst.1.texture, 0);
                assert_eq!(placed.Footprint.Width, width);
                assert_eq!(placed.Footprint.Height, height);
                assert_eq!((rb_row_bytes, rb_rows), (row_bytes, rows));
                hlist.uses(dst.guest(), &dst.1, COPY_SOURCE);
                hlist.defer_read_back(readback, actual.as_mut_ptr(), [row_bytes, rows, row_bytes]);
                assert_eq!(close(rb_list_raw), S_OK);
                let runs = host_lists_of(rb_list_raw);
                host.execute(&runs);
                // SAFETY: plain device-health query on the live host device.
                unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
                if let Some(cb) = &callback {
                    cb.assert_clean();
                }
            }
            assert_eq!(
                actual, expected,
                "{label}: COPY-queue destination readback bytes differ from source"
            );
            eprintln!(
                "{label}: readback matched {} bytes ({rows} rows x {row_bytes} bytes)",
                expected.len(),
            );
        }
    }
}

#[cfg(test)]
mod zero_count_barrier_tests {
    use super::*;
    use crate::host::pix_test_support::{MockListPixOp, mock_host_list};

    #[test]
    fn zero_count_null_barrier_flushes_pending_rt_barriers() {
        let (mut list, log) = mock_host_list();
        list.pending_barriers = crate::barriers::Pending::with_deferred(true);
        crate::barriers::begin_rt(&list, false, [(1, 5)].into_iter());
        let start = log.ops.lock().unwrap().len();

        // SAFETY: a zero count does not read the pointer.
        unsafe { record_barrier_call(&list, 0, std::ptr::null()) };

        log.assert_no_failures();
        let ops = log.ops.lock().unwrap();
        assert!(matches!(ops.get(start), Some(MockListPixOp::Global(_))), "{ops:?}");
    }
}

#[cfg(test)]
mod spare_states_tests {
    use super::*;

    #[test]
    fn spare_state_pool_enforces_per_state_and_global_payload_budgets() {
        let mut pool = SpareStates::default();
        assert!(
            pool.keep(
                Box::default(),
                SPARE_STATE_PAYLOAD_BYTES_MOST + 1,
                true,
            )
            .is_err()
        );
        assert_eq!(pool.payload_bytes, 0);

        for _ in 0..4 {
            assert!(
                pool.keep(Box::default(), SPARE_STATE_PAYLOAD_BYTES_MOST, true)
                    .is_ok()
            );
        }
        assert_eq!(pool.payload_bytes, SPARE_STATES_PAYLOAD_BYTES_MOST);
        assert!(pool.keep(Box::default(), 1, true).is_err());
        assert_eq!(pool.payload_bytes, SPARE_STATES_PAYLOAD_BYTES_MOST);

        assert!(pool.pop().is_some());
        assert_eq!(
            pool.payload_bytes,
            SPARE_STATES_PAYLOAD_BYTES_MOST - SPARE_STATE_PAYLOAD_BYTES_MOST
        );
    }

    #[test]
    fn spare_state_batch_limits_sizing_and_rechecks_bytes() {
        use std::cell::Cell;
        use std::sync::Mutex;

        for (slots, bytes, kept, rejected) in [
            (0, 0, 0, 64),
            (1, 0, 1, 63),
            (1, SPARE_STATES_PAYLOAD_BYTES_MOST, 0, 64),
        ] {
            let mut initial = SpareStates::default();
            let mut remaining = bytes;
            for _ in 0..IDLE_MOST.0 - slots {
                let charge = remaining.min(SPARE_STATE_PAYLOAD_BYTES_MOST);
                assert!(initial.keep(Box::default(), charge, true).is_ok());
                remaining -= charge;
            }
            assert_eq!(remaining, 0, "test initializes the aggregate budget through keep");
            let pool = Mutex::new(initial);
            let estimates = Cell::new(0);
            let mut states: Vec<Box<crate::draw::State>> = (0..64).map(|_| Box::default()).collect();
            let dropped = keep_spare_states_in(&pool, &mut states, true, |_| {
                assert!(pool.try_lock().is_ok(), "estimate must run outside the pool lock");
                estimates.set(estimates.get() + 1);
                16
            });
            assert_eq!(estimates.get(), slots);
            assert_eq!(dropped, rejected);
            let pool = pool.into_inner().expect("test pool lock");
            assert_eq!(pool.states.len(), IDLE_MOST.0 - slots + kept);
            assert_eq!(pool.payload_bytes, bytes + 16 * kept);
        }
    }

    #[test]
    fn spare_state_pool_enforces_count_limit() {
        let mut pool = SpareStates::default();
        for _ in 0..IDLE_MOST.0 {
            assert!(pool.keep(Box::default(), 0, false).is_ok());
        }
        assert_eq!(pool.states.len(), IDLE_MOST.0);
        assert!(pool.keep(Box::default(), 0, false).is_err());
    }
}
