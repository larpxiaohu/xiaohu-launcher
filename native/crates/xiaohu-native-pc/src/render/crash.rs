//! What is known of a card that stopped answering: why, and with `XIAOHU_NATIVE_D3D12_DRED=1` the address it could not read, what lies there, and what
//! it was at. (`XIAOHU_NATIVE_D3D12_DRED=faults`: the address alone, which costs next to nothing. `0`: nothing of it.) Without that variable the record is
//! on in the one start after the card was lost (`settings::watch_next_start`): a card that stops often stops again, and the log then says where.
//!
//! Where a record of the run is wanted ([`super::record`]) and the variable says nothing, there are marks of our own in place of the runtime's: it can only
//! keep every command from the first to the last, and that costs a player speed all the while. Ours are many while the game loads and for the first minutes,
//! and few after that. They go the way of the draws themselves, so the driver's second thread (`scribe.rs`) stays.
//!
//! The runtime then keeps the kinds of the commands of each list and how many of them the card has finished, but not whose they are. So each
//! piece of our work has a marker in front of it, and what the markers stand for is kept here: the n-th marker in what the runtime kept of a
//! list is the n-th name of ours.
//!
//! How much an indirect draw is of stands in the card's memory, and goes with it. The engine's records hold all ones where nothing was written yet, and
//! a card may be at such a draw for ever. So just before it the card copies the numbers into memory of this process, which stays ([`sized`]).
use std::cell::Cell;
use std::collections::BTreeMap;
use std::ffi::c_void;
use std::fmt::Write;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
use windows::core::{Interface, PCSTR, PCWSTR};

use super::careful::{self, Part};
use super::recorder::Open;
use super::record::said;

/// So many names are told of a list that stopped, from the last one before the commands the card was at.
const NAMES: usize = 40;
/// The same with [`Part::Record`]: all that were begun. (A card reads some 80 ahead.)
const ALL_NAMES: usize = 600;

fn names() -> usize {
    if careful::on(Part::Record) { ALL_NAMES } else { NAMES }
}

/// What a marker stands for.
pub(crate) struct Crumb {
    name: String,
    /// Where its numbers are among the [`Sizes`], and which command signature they are of.
    size: Option<(u32, usize)>,
    /// The card writes that it is at it ([`Slots`]).
    marked: bool,
    /// It stands for the draws behind it as well, into the same targets.
    many: bool,
}

/// The markers of each list, by the list's address (with marks of our own by its number), from when it was recorded last.
static LISTS: Mutex<BTreeMap<usize, Vec<Crumb>>> = Mutex::new(BTreeMap::new());

fn lists() -> MutexGuard<'static, BTreeMap<usize, Vec<Crumb>>> {
    LISTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether the runtime keeps the commands. (`super::card` switches it on, before there is a device.)
pub(crate) fn by_windows() -> bool {
    kept()[1]
}

/// Whether the pieces of our work have names, for that or for marks of our own.
#[inline]
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| by_windows() || ours())
}

/// Whether the runtime keeps what it can say of an address the card could not read.
pub(crate) fn watched() -> bool {
    kept()[0] || super::record::keeps()
}

/// Whether somebody asked for the record: what is slow is only done then.
pub(crate) fn asked() -> bool {
    by_windows() && !AFTER_LOSS.load(Relaxed)
}

/// The card was lost lately. (Before there is a device; what the variable says counts for more.)
pub(crate) fn after_loss() {
    LOST.store(true, Relaxed);
    // (A record of the run has marks of its own, which cost less and stay when they are few.)
    AFTER_LOSS.store(std::env::var_os("XIAOHU_NATIVE_D3D12_DRED").is_none() && !super::record::keeps(), Relaxed);
}

static AFTER_LOSS: AtomicBool = AtomicBool::new(false);
/// The same, whatever the variable says.
static LOST: AtomicBool = AtomicBool::new(false);

/// Whether this is the start after one in which the card was lost.
pub(super) fn is_after_loss() -> bool {
    LOST.load(Relaxed)
}

/// The address the card could not read, Windows' record of the commands, and marks of our own without a record of the run ([`light_watch`]).
fn kept() -> [bool; 3] {
    static KEPT: OnceLock<[bool; 3]> = OnceLock::new();
    *KEPT.get_or_init(|| {
        let said = std::env::var_os("XIAOHU_NATIVE_D3D12_DRED");
        let (said, after_loss) = (said.as_deref().and_then(|v| v.to_str()), AFTER_LOSS.load(Relaxed));
        let kept = light_watch::of(wanted(said, after_loss), said.is_none() && after_loss, light_watch::asked);
        if kept[2] {
            light_watch::begins();
        }
        kept
    })
}

/// Whether this start, the one after a lost card, keeps the address and marks of our own and not every command (`XIAOHU_NATIVE_PC_LIGHT_WATCH=1`).
pub(crate) fn watches_lightly() -> bool {
    kept()[2]
}

#[path = "crash_light.rs"]
mod light_watch;

/// Whether the addresses and the commands are kept.
fn wanted(said: Option<&str>, after_loss: bool) -> [bool; 2] {
    match said {
        None => [after_loss; 2],
        Some("0") => [false; 2],
        Some(what) => [true, what != "faults"],
    }
}

// ---- Marks of our own --------------------------------------------------------------------------------------------------------------------

/// Every draw and every dispatch has a mark. (Later, [`light`]: each change of targets and some of the dispatches.)
static FULL: AtomicBool = AtomicBool::new(true);
/// Then one dispatch in so many has one.
const SOME: usize = 8;
/// Lists that have marks, by their number.
const SLOTS: usize = 4096;

type Slot = [u32; 16];

/// How far the card is with each list, in memory that stays when the card goes: which piece of its work it had begun last, and up to which one all had
/// ended. (The pieces are counted from 1; one more than there are: the list is over.) Windows' own record does the same with every command, for as long as
/// the device lives: this one can be had for a while, and costs two numbers a mark.
///
/// Each list's numbers have a line of the processor's cache to themselves: the card writes many lists' at a time.
struct Slots {
    at: *mut Slot,
    /// (Kept: the card writes there.)
    _buffer: ID3D12Resource,
    place: u64,
}
// SAFETY: as for `Sizes`.
unsafe impl Send for Slots {}
// SAFETY: as above.
unsafe impl Sync for Slots {}

impl Slots {
    fn new(device: &ID3D12Device) -> Result<Self, String> {
        const BOTH: i32 = D3D12_COMMAND_LIST_SUPPORT_FLAG_DIRECT.0 | D3D12_COMMAND_LIST_SUPPORT_FLAG_COMPUTE.0;
        let mut can = D3D12_FEATURE_DATA_D3D12_OPTIONS3::default();
        // SAFETY: a plain query with the structure it is for.
        let known = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS3, (&raw mut can).cast(), size_of_val(&can) as u32) }.is_ok();
        if !known || can.WriteBufferImmediateSupportFlags.0 & BOTH != BOTH {
            return Err(format!("the driver's lists cannot write them ({:#x})", can.WriteBufferImmediateSupportFlags.0));
        }
        let (at, buffer) = of_both(device, SLOTS * size_of::<Slot>()).map_err(|e| e.to_string())?;
        // SAFETY: a plain query of a buffer.
        let place = unsafe { buffer.GetGPUVirtualAddress() };
        Ok(Self { at: at.cast(), _buffer: buffer, place })
    }

    /// The list is recorded anew: the card is through with it, and what its pieces were counts no more. (Else one that is never sent would stand there as
    /// one the card had not begun.)
    fn begins(&self, number: usize) {
        if number < SLOTS {
            // (Given back when nobody is kept from the lists any more.)
            let _old = lists().remove(&number);
            // SAFETY: a place inside our memory.
            unsafe { self.at.add(number).write_volatile([0; 16]) };
        }
    }

    /// Has the card write that all pieces before the `n`-th have ended, once they have, and with `begins` that it is at that one.
    ///
    /// # Safety
    /// `list` is being recorded, by this thread.
    unsafe fn write(&self, list: &ID3D12GraphicsCommandList7, number: usize, n: u32, begins: bool) {
        if number >= SLOTS {
            return;
        }
        let place = self.place + (number * size_of::<Slot>()) as u64;
        let what = [D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: place + 4, Value: n - 1 }, D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: place, Value: n }];
        const HOW: [D3D12_WRITEBUFFERIMMEDIATE_MODE; 2] = [D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_OUT, D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_IN];
        // SAFETY: the caller's list; arrays of so many, read during the call; a buffer that is always one to be copied to.
        unsafe { list.WriteBufferImmediate(1 + u32::from(begins), what.as_ptr(), Some(HOW.as_ptr())) };
    }

    fn said(&self, number: usize) -> Option<[u32; 2]> {
        // SAFETY: a place inside our memory.
        (number < SLOTS).then(|| unsafe { self.at.add(number).read_volatile() }).map(|[begun, ended, ..]| [begun, ended])
    }
}

fn slots(list: Option<&ID3D12GraphicsCommandList7>) -> Option<&'static Slots> {
    static ALL: OnceLock<Option<Slots>> = OnceLock::new();
    let Some(list) = list else { return ALL.get()?.as_ref() };
    let new = || {
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: a plain query.
        unsafe { list.GetDevice(&mut device) }.ok()?;
        let made = Slots::new(&device?);
        super::record::line("marks", if made.is_ok() { said!("around every draw and dispatch") } else { said!("none: the log says why") });
        made.inspect_err(|why| tracing::warn!("PC renderer: what the card is at is not marked: {why}")).ok()
    };
    ALL.get_or_init(new).as_ref()
}

/// Whether the marks are ours: for a record, where Windows keeps none, and in the lighter start after a lost card ([`light_watch`]).
pub(super) fn ours() -> bool {
    (super::record::keeps() || kept()[2]) && !by_windows()
}

/// From here on there are few marks.
pub(super) fn light() {
    FULL.store(false, Relaxed);
}

/// Whether there are many.
pub(super) fn is_full() -> bool {
    by_windows() || FULL.load(Relaxed)
}

/// Whether a draw into `targets` of a list is to be marked, or named at least.
pub(super) fn draws(targets: &impl Hash) -> bool {
    thread_local! {
        static LAST: Cell<u64> = const { Cell::new(0) };
    }
    if !on() {
        return false;
    }
    if is_full() {
        return true;
    }
    let mut sum = DefaultHasher::new();
    targets.hash(&mut sum);
    let now = sum.finish();
    LAST.replace(now) != now
}

/// The list is closed next: all of it will have ended then.
pub(super) fn closes(open: &mut Open) {
    if ours()
        && !open.crumbs.is_empty()
        && !GONE.load(Relaxed)
        && let Some(slots) = slots(None)
    {
        // SAFETY: a list that is still open.
        unsafe { slots.write(&open.list, open.number, open.crumbs.len() as u32 + 2, false) };
    }
}

/// What our marks say of the lists the card did not finish.
fn by_our_marks() -> String {
    let (mut text, mut waiting) = (String::new(), 0);
    let Some(slots) = slots(None) else { return text };
    for (&number, crumbs) in lists().iter().filter(|(_, crumbs)| !crumbs.is_empty()) {
        match slots.said(number) {
            Some([0, _]) => waiting += 1,
            Some(said) => text += &under_way(crumbs, said).unwrap_or_default(),
            None => {}
        }
    }
    if waiting != 0 {
        let _ = write!(text, "; {waiting} lists of which nothing was begun");
    }
    if text.is_empty() { "; by our marks every list of the game's work had ended: it was at something of the window's, at generated pictures, or at nothing".into() } else { text }
}

/// The pieces of a list that the card had begun and not ended; none: all had ended.
fn under_way(crumbs: &[Crumb], said: [u32; 2]) -> Option<String> {
    under_way_of(crumbs, said, names())
}

/// The same, with so many names at the most.
fn under_way_of(crumbs: &[Crumb], [begun, ended]: [u32; 2], names: usize) -> Option<String> {
    let (begun, ended, all) = (begun as usize, ended as usize, crumbs.len());
    if ended > all {
        return None;
    }
    // (Behind the last mark there may be pieces without one, up to the next that has one.)
    let until = (begun..all).find(|&i| crumbs[i].marked).unwrap_or(all).max(ended);
    let mut text = format!("; a list of the PC renderer was begun and not ended: {ended} of its {all} pieces had ended, {begun} were begun");
    if until == ended + 1 && !crumbs[ended].many {
        let _ = write!(text, "; it was at the only piece under way, of \"{}\"", crumbs[ended].name);
    }
    text += "; there:";
    for (i, crumb) in crumbs.iter().enumerate().take(until + 3).skip(ended.saturating_sub(2)).take(names) {
        let _ = write!(text, " [{}{} {}{}]", i + 1, if (ended..until).contains(&i) { " HERE" } else { "" }, crumb.says(), if crumb.many { " and later ones" } else { "" });
    }
    Some(text)
}

/// What follows in the list is this. `list`: by which its commands are given.
pub(super) fn mark(open: &mut Open, list: &ID3D12GraphicsCommandList7, name: String) {
    if !by_windows() {
        if GONE.load(Relaxed) {
            return;
        }
        let slots = slots(Some(&open.list));
        if open.crumbs.is_empty() {
            slots.inspect(|slots| slots.begins(open.number));
        }
        let is_draw = name.starts_with("draw ");
        let marked = is_full() || is_draw || name.starts_with("our own: ") || open.crumbs.len().is_multiple_of(SOME);
        open.crumbs.push(Crumb { name, size: None, marked, many: is_draw && !is_full() });
        if marked && let Some(slots) = slots {
            // SAFETY: the list that is being recorded, or its stand-in.
            unsafe { slots.write(list, open.number, open.crumbs.len() as u32, true) };
        }
        return;
    }
    // (A text nobody reads, as the runtime wants one: two letters of 16 bits, the second its end.)
    const TEXT: [u16; 2] = [b'.' as u16, 0];
    // SAFETY: a list that is being recorded; the text is copied.
    unsafe { open.list.SetMarker(0, Some(TEXT.as_ptr().cast()), 4) };
    open.crumbs.push(Crumb { name, size: None, marked: true, many: false });
}

/// The numbers of the indirect draws and dispatches of the last frames.
struct Sizes {
    at: *mut [u32; WORDS],
    buffer: ID3D12Resource,
    next: AtomicU32,
}
// SAFETY: memory that is never given back; a word at a time is read and written, by us and by the card.
unsafe impl Send for Sizes {}
// SAFETY: as above.
unsafe impl Sync for Sizes {}

const WORDS: usize = 8;
/// Some frames' worth.
const SIZES: u32 = 1 << 16;
/// What stands there until the card has written.
const UNWRITTEN: u32 = 0xa5a5_a5a5;

/// Memory of this process that the card writes, too, and that stays when the card goes: where it is, and a buffer over it for copies to it.
fn of_both(device: &ID3D12Device, bytes: usize) -> windows::core::Result<(*mut c_void, ID3D12Resource)> {
    let bytes = bytes.next_multiple_of(1 << 16);
    // SAFETY: memory of our own, whole granules of it, that stays; a heap over all of it and a buffer over all of the heap.
    unsafe {
        let at = VirtualAlloc(None, bytes, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
        if at.is_null() {
            return Err(windows::core::Error::from_thread());
        }
        let heap: ID3D12Heap = device.cast::<ID3D12Device3>()?.OpenExistingHeapFromAddress(at)?;
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_CROSS_ADAPTER,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        device.CreatePlacedResource(&heap, 0, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut buffer)?;
        Ok((at, buffer.expect("made")))
    }
}

impl Sizes {
    fn new(device: &ID3D12Device) -> windows::core::Result<Self> {
        let (at, buffer) = of_both(device, SIZES as usize * size_of::<[u32; WORDS]>())?;
        Ok(Self { at: at.cast(), buffer, next: AtomicU32::new(0) })
    }

    /// Has the card write down the numbers at `offset` of `from`, for a command of the kind `kind`: where.
    ///
    /// # Safety
    /// `list` is being recorded, and `from` lives until it has run.
    unsafe fn take(&self, list: &ID3D12GraphicsCommandList7, kind: usize, from: &ID3D12Resource, offset: u64) -> u32 {
        let n = self.next.fetch_add(1, Relaxed) % SIZES;
        // SAFETY: a place inside our memory; the caller's list and buffer.
        unsafe {
            self.at.add(n as usize).cast::<u32>().write_volatile(UNWRITTEN);
            list.CopyBufferRegion(&self.buffer, u64::from(n) * size_of::<[u32; WORDS]>() as u64, from, offset, [16, 20, 12, 12][kind]);
        }
        n
    }

    fn says(&self, (n, kind): (u32, usize)) -> String {
        // SAFETY: a place inside our memory.
        let w = unsafe { self.at.add(n as usize).read_volatile() };
        match kind {
            _ if w[0] == UNWRITTEN => "of a size the card had not read yet".to_owned(),
            0 | 1 => format!("of {} x {}", w[0], w[1]),
            _ => format!("of {} x {} x {} groups", w[0], w[1], w[2]),
        }
    }
}

fn sizes(list: Option<&ID3D12GraphicsCommandList7>) -> Option<&'static Sizes> {
    static ALL: OnceLock<Option<Sizes>> = OnceLock::new();
    let Some(list) = list else { return ALL.get()?.as_ref() };
    let new = || {
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: a plain query.
        unsafe { list.GetDevice(&mut device) }.ok()?;
        Sizes::new(&device?).inspect_err(|why| tracing::warn!("PC renderer: the sizes of the card's draws are not kept: {why}")).ok()
    };
    ALL.get_or_init(new).as_ref()
}

/// The command of the last marker takes its numbers from the card's memory, there.
///
/// # Safety
/// As [`Sizes::take`].
pub(super) unsafe fn sized(open: &mut Open, kind: usize, from: &ID3D12Resource, offset: u64) {
    // (Not for marks of our own: it is a copy in front of every such draw, which the exact waits do not know of.)
    if by_windows()
        && let (Some(crumb), Some(sizes)) = (open.crumbs.last_mut(), sizes(Some(&open.list)))
    {
        // SAFETY: the caller's.
        crumb.size = Some((unsafe { sizes.take(&open.list, kind, from, offset) }, kind));
    }
}

impl Crumb {
    fn says(&self) -> String {
        match self.size.zip(sizes(None)) {
            Some((size, all)) => format!("{} {}", self.name, all.says(size)),
            None => self.name.clone(),
        }
    }
}

/// The list is about to run.
pub(super) fn sent(open: &mut Open) {
    if on() {
        keep(if by_windows() { open.list.as_raw() as usize } else { open.number }, std::mem::take(&mut open.crumbs));
    }
}

/// The device is gone: the names stay as they are. (All its lists count as done then, and are recorded anew while the report is still to come.)
static GONE: AtomicBool = AtomicBool::new(false);

/// Before the first list of a device that is gone is given back.
pub(super) fn stops() {
    GONE.store(true, Relaxed);
}

/// The card's device is gone. Direct3D's own functions take note of that and do nothing; the makers' libraries for upscaling and for generated pictures go
/// on into their driver with it, which crashes, and then nobody reads why the card stopped. So whoever is about to call one asks here first. (On a Radeon
/// the device itself is asked: that is where cards were lost so. On any other nobody asks its driver in every frame, and what we know already counts.)
pub(super) fn is_gone() -> bool {
    if !super::card::is_amds() && !cfg!(test) {
        return GONE.load(Relaxed);
    }
    // SAFETY: a plain query.
    GONE.load(Relaxed) || super::card::get().is_some_and(|card| unsafe { card.device.GetDeviceRemovedReason() }.is_err())
}

/// The same, for whoever can say why it does nothing.
pub(super) fn here() -> Result<(), String> {
    if is_gone() { Err("the card is gone".into()) } else { Ok(()) }
}

fn keep(list: usize, crumbs: Vec<Crumb>) {
    if !GONE.load(Relaxed) {
        // (Given back when nobody is kept from the lists any more.)
        let _old = lists().insert(list, crumbs);
    }
}

/// Who can say what lies at one of the card's addresses.
type Where = Box<dyn Fn(u64) -> Option<String> + Send + Sync>;
static WHERE: OnceLock<Where> = OnceLock::new();

/// Who can say where the card has what is ours.
type All = Box<dyn Fn() -> String + Send + Sync>;
static ALL: OnceLock<All> = OnceLock::new();

/// `says` is asked what lies at the address a card could not read, `all` where everything is if nobody knows that address.
pub(crate) fn ask(says: Where, all: All) {
    let _ = WHERE.set(says);
    let _ = ALL.set(all);
}

/// Who knows one of our heaps by the number of its object and the address in question.
type Heaps = Box<dyn Fn(usize, u64) -> Option<String> + Send + Sync>;
static HEAPS: OnceLock<Heaps> = OnceLock::new();

/// `says` is asked which heap of ours it is that Windows names at such an address. (With [`Part::Record`].)
pub(super) fn ask_heaps(says: Heaps) {
    let _ = HEAPS.set(says);
}

/// All that is known of a device that is gone, for the end of a message. Whoever asks later (the present that fails) is told the same.
pub(crate) fn told(device: &ID3D12Device) -> String {
    static SAID: OnceLock<String> = OnceLock::new();
    // SAFETY: a plain query.
    let Err(why) = (unsafe { device.GetDeviceRemovedReason() }) else { return known(device, true) };
    SAID.get_or_init(|| {
        // (Whoever finds it gone first: nothing that is recorded from here on goes over what is told.)
        stops();
        crate::settings::watch_next_start();
        if crate::engine::threads_async::kept() || super::sun_tiled_queue::is_active() {
            crate::settings::lost_beside_draws();
        }
        if crate::engine::threads_async::intel_in_probation() {
            crate::settings::lost_with_intel_try();
        }
        if crate::system::pieces::may_be_why(super::card::is_amds()) {
            crate::settings::lost_with_pieces_away();
        }
        if super::card::is_amds() && crate::panels::sixty_runs() {
            crate::settings::lost_with_sixty();
        }
        let ours = if super::record::on() { known(device, false) } else { String::new() };
        let known = known(device, true);
        let options = to_blame(&known);
        if !options.is_empty() {
            BLAMED.store(true, Relaxed);
            crate::settings::off_after_loss(options);
        } else if rays_may_be_why(super::card::is_amds(), crate::panels::on_wine(), super::light::rays()) {
            crate::settings::off_after_loss(&["ray_tracing"]);
        }
        let text = format!("; the card's device is gone: {why}{known}");
        super::record::lost(why.code().0, &ours);
        text + &super::record::in_hand()
    })
    .clone()
}

/// Whether the next start goes without ray tracing though nothing names it: with a Radeon under Windows that was lost while it was on. An RX 9060 XT ran
/// for 36,000 frames without it and stopped within 95 s with it (29 Dec 2026). The player is told in the menu, and can turn it on again.
fn rays_may_be_why(amds: bool, wine: bool, rays: bool) -> bool {
    amds && !wine && rays
}

#[cfg(test)]
#[test]
fn only_a_radeon_lost_with_rays_goes_on_without_them() {
    assert!(rays_may_be_why(true, false, true));
    assert!(![(false, false, true), (true, true, true), (true, false, false)].into_iter().any(|(amds, wine, rays)| rays_may_be_why(amds, wine, rays)));
    assert!(crate::settings::is_one("ray_tracing"));
}

/// The report named a program that only a few options bring.
static BLAMED: AtomicBool = AtomicBool::new(false);

/// Whether the report itself says which option the card was lost with. (Nobody has to guess then.)
pub(super) fn blamed() -> bool {
    BLAMED.load(Relaxed)
}

/// The options without which the program the card was at does not run, the likeliest first. (These two build the mask of the shadows with the hair
/// looked up in the picture, and the game takes them only where some option of the shadows is raised. Cards were lost at the first again and
/// again, at every start for some players: most with the lamps' shadows traced, one with the sun's alone.)
fn to_blame(known: &str) -> &'static [&'static str] {
    let there = ["888af37a584acf98", "2889c21328c69e58"].iter().any(|cs| known.contains(&format!(" of \"cs={cs}\"")));
    if there { &["rt_local_shadows rt_directional_shadows", "shadow_soft_shadows shadow_alpha_tinted_shadows"] } else { &[] }
}

/// What the runtime kept, as far as it was to. `names`: with those that others gave their lists and their memory (for the log, not for a record).
fn known(device: &ID3D12Device, names: bool) -> String {
    let mut text = String::new();
    if watched() {
        text += &fault(device, names);
        if careful::on(Part::Record) {
            text += &around_it(device);
        }
    }
    if by_windows() {
        text += &lists_of(device, names);
    } else if ours() {
        text += &by_our_marks();
    }
    // (With [`Part::Record`] with an address, too: what lies around it says more than its number.)
    if (careful::on(Part::Record) || !text.contains(COULD_NOT_READ))
        && let Some(all) = ALL.get()
    {
        let _ = write!(text, "; addresses of the card's: {}", all());
    }
    text
}

const COULD_NOT_READ: &str = "; it could not read ";

/// An address as the device gives it. Intel's begin above bit 47, which is repeated above there, and the one its card could not read comes without that.
fn whole(at: u64) -> u64 {
    if at >> 47 == 1 { at | 0xffff << 48 } else { at }
}

/// Where a thing begins whose read past all bounds ends at `at`. The converter takes an offset that is out of all bounds (one below nought is, too) for the
/// last there can be: 64 bytes less than 2 GiB behind the beginning of raw bytes, or the last of 2^27 texels. From a thing that begins on 64 KiB all of
/// these lie in the last 4 KiB before such a border, so another address has none.
fn begins(at: u64) -> impl Iterator<Item = u64> {
    /// Raw bytes and texels of 16 bytes; of 12, 8, 4, 2 and 1.
    const REACH: [u64; 6] = [16 << 27, 12 << 27, 8 << 27, 4 << 27, 2 << 27, 1 << 27];
    let border = (at | 0xfff) + 1;
    REACH.into_iter().filter(move |_| border.is_multiple_of(64 << 10)).filter_map(move |reach| border.checked_sub(reach).filter(|&from| from != 0))
}

/// The address the card could not read, what is there now, and what was there and went lately.
fn fault(device: &ID3D12Device, names: bool) -> String {
    let Ok(kept) = device.cast::<ID3D12DeviceRemovedExtendedData>() else { return "; the runtime keeps nothing".into() };
    // SAFETY: what the runtime kept is there as long as the device; the nodes are walked as they are linked, their names end with a nought.
    unsafe {
        let found = match kept.GetPageFaultAllocationOutput() {
            Ok(found) if found.PageFaultVA != 0 => found,
            Ok(_) => return "; no address it could not read".into(),
            Err(e) => return format!("; nothing of an address it could not read ({:#010x})", e.code().0),
        };
        let mut text = format!("{COULD_NOT_READ}{:#x}", found.PageFaultVA);
        if let Some(what) = WHERE.get().and_then(|says| says(found.PageFaultVA).or_else(|| says(whole(found.PageFaultVA)))) {
            let _ = write!(text, ": {what}");
        }
        for (what, mut node) in [("there now", found.pHeadExistingAllocationNode), ("gone lately", found.pHeadRecentFreedAllocationNode)] {
            let mut all = Vec::new();
            while let Some(n) = node.as_ref()
                && all.len() < 12
            {
                let name = if !names { "one".into() } else if n.ObjectNameW.is_null() { "without a name".into() } else { n.ObjectNameW.to_string().unwrap_or_default() };
                all.push(format!("{name} (kind {})", n.AllocationType.0));
                node = n.pNext;
            }
            let _ = write!(text, "; {what}: {}", if all.is_empty() { "nothing".into() } else { all.join(", ") });
        }
        text
    }
}

/// What of ours is at the address the card could not read, before it and behind it, and which heaps Windows has there. (In words a record has.)
fn around_it(device: &ID3D12Device) -> String {
    let Ok(kept) = device.cast::<ID3D12DeviceRemovedExtendedData1>() else { return String::new() };
    // SAFETY: as in [`fault`]; of an object only its number is taken.
    let (va, objects) = unsafe {
        let Ok(found) = kept.GetPageFaultAllocationOutput1() else { return String::new() };
        let (mut objects, mut node) = (Vec::new(), found.pHeadExistingAllocationNode);
        while let Some(n) = node.as_ref()
            && objects.len() < 12
        {
            objects.extend(Option::as_ref(&n.pObject).map(|object| object.as_raw() as usize));
            node = n.pNext;
        }
        (whole(found.PageFaultVA), objects)
    };
    if va == 0 {
        return String::new();
    }
    let (is_there, mut text) = careful::around(va);
    for from in begins(va) {
        if let Some(what) = careful::ends_before(from, va) {
            text += &format!("; or it was read as of {from:#x}, behind the end of {what}");
        }
    }
    for object in objects {
        match HEAPS.get().and_then(|says| says(object, va)) {
            Some(heap) => text += &format!("; it is {heap}"),
            None if !is_there => text += "; a heap there is not on our own list",
            None => {}
        }
    }
    text
}

/// What the runtime kept of the lists the card did not finish: of ours by our names, of any other (the window's, Streamline's, a library's) what it is called.
fn lists_of(device: &ID3D12Device, others: bool) -> String {
    let mut text = String::new();
    let Ok(kept) = device.cast::<ID3D12DeviceRemovedExtendedData>() else { return text };
    // SAFETY: what the runtime kept is there as long as the device; the nodes are walked as they are linked, each record has its count.
    unsafe {
        let Ok(crumbs) = kept.GetAutoBreadcrumbsOutput() else { return text };
        let lists = lists();
        let mut waiting = 0;
        let mut node = crumbs.pHeadAutoBreadcrumbNode;
        while let Some(n) = node.as_ref() {
            node = n.pNext;
            let done = n.pLastBreadcrumbValue.as_ref().map_or(0, |&d| d as usize);
            if done == 0 || done >= n.BreadcrumbCount as usize || n.pCommandHistory.is_null() {
                waiting += u32::from(done == 0 && n.BreadcrumbCount != 0);
                continue;
            }
            let history = std::slice::from_raw_parts(n.pCommandHistory, n.BreadcrumbCount as usize);
            let names = n.pCommandList.as_ref().and_then(|l| lists.get(&(l.as_raw() as usize)));
            let called = |wide: PCWSTR, narrow: *const u8| match () {
                () if !others => String::new(),
                () if !wide.is_null() => wide.to_string().unwrap_or_default(),
                () if !narrow.is_null() => PCSTR(narrow).to_string().unwrap_or_default(),
                () => String::new(),
            };
            let _ = match names {
                Some(crumbs) => {
                    let names: Vec<String> = crumbs.iter().map(Crumb::says).collect();
                    write!(text, "; a list of the PC renderer stopped at command {done} of {}: {}", history.len(), at(history, &names, done))
                }
                None => {
                    let [list, queue] = [called(n.pCommandListDebugNameW, n.pCommandListDebugNameA), called(n.pCommandQueueDebugNameW, n.pCommandQueueDebugNameA)];
                    write!(text, "; {}", other(&list, &queue, history, done))
                }
            };
        }
        if waiting != 0 {
            let _ = write!(text, "; {waiting} lists with no command done");
        }
    }
    text
}

/// A list without names of ours that stopped at command `done`: whose it is, and the kinds of the commands around that one.
fn other(list: &str, queue: &str, history: &[D3D12_AUTO_BREADCRUMB_OP], done: usize) -> String {
    let called = |name: &str| if name.is_empty() { "without a name".to_owned() } else { format!("\"{name}\"") };
    let (from, to) = (done.saturating_sub(4), (done + 4).min(history.len()));
    let around: Vec<_> = (from..to).map(|i| format!("{}{}", history[i].0, if i == done { " HERE" } else { "" })).collect();
    format!("another list ({}, on the queue {}) stopped at command {done} of {}; the ops there: {}", called(list), called(queue), history.len(), around.join(", "))
}

/// The work between the barriers around command `done`, which may all have been under way: nothing there waits for another.
fn at(history: &[D3D12_AUTO_BREADCRUMB_OP], names: &[String], done: usize) -> String {
    let barrier = |op: &D3D12_AUTO_BREADCRUMB_OP| *op == D3D12_AUTO_BREADCRUMB_OP_RESOURCEBARRIER || *op == D3D12_AUTO_BREADCRUMB_OP_BARRIER;
    let marker = |op: &&D3D12_AUTO_BREADCRUMB_OP| **op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER;
    let from = history[..done].iter().rposition(barrier).map_or(0, |b| b + 1);
    let to = history[done..].iter().position(barrier).map_or(history.len(), |b| (done + b).max(done + 1));
    // The marker in front of the first of them stands for it, wherever it is.
    let first = history[..from].iter().filter(marker).count().saturating_sub(1);
    let here = history[..=done].iter().filter(marker).count().saturating_sub(1);
    let last = history[..to].iter().filter(marker).count();
    let mut text = format!("commands {from} to {to} between barriers, it was at op {} of \"{}\"; there:", history[done].0, names.get(here).map_or("?", |n| n));
    for (i, name) in names.iter().enumerate().take(last).skip(first.max(here.saturating_sub(NAMES / 2))).take(NAMES) {
        let _ = write!(text, " [{i}{} {name}]", if i == here { " HERE" } else { "" });
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_without_its_upper_bits_is_made_whole() {
        assert_eq!(super::whole(0xb803_06e2_5000), 0xffff_b803_06e2_5000);
        for as_it_is in [0, 0x12_3456_7890, 0x7fff_ffff_ffff, 0xffff_8004_0403_0000] {
            assert_eq!(super::whole(as_it_is), as_it_is);
        }
    }

    /// The addresses of an RX 9070 XT and an RX 9060 XT (29 Dec 2026).
    #[test]
    fn a_read_past_all_bounds_leads_back_to_where_its_thing_begins() {
        assert_eq!([0x7_96c3_f000, 0x7_a67f_f000].map(|at| begins(at).next()), [Some(0x7_16c4_0000), Some(0x7_2680_0000)]);
        assert_eq!(begins(0x7_96c3_f000).collect::<Vec<_>>(), [0x7_16c4_0000, 0x7_36c4_0000, 0x7_56c4_0000, 0x7_76c4_0000, 0x7_86c4_0000, 0x7_8ec4_0000]);
        // From the beginning on, as the converter bounds a raw read, and as it bounds one of texels of four bytes.
        for reach in [0x7fff_ffc0, 4 * 0x07ff_ffff] {
            assert!(begins(0x5_1234_0000 + reach).any(|from| from == 0x5_1234_0000), "{reach:#x}");
        }
        assert_eq!([0, 0xf000, 0x7_96c3_e000, 0x7_96c4_0000].map(|at| begins(at).count()), [0; 4]);
    }

    #[test]
    fn the_record_is_on_when_asked_for_and_after_a_loss() {
        assert_eq!([wanted(None, false), wanted(None, true)], [[false; 2], [true; 2]]);
        assert_eq!([wanted(Some("0"), true), wanted(Some("faults"), true), wanted(Some("1"), false)], [[false; 2], [true, false], [true; 2]]);
    }

    #[test]
    fn the_size_of_a_draw_is_kept_from_the_cards_memory() {
        let Some(gpu) = super::super::testgpu::Gpu::get() else { return };
        let from = super::super::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_NONE);
        let words: Vec<u8> = [7u32, 300, 2, 0, 0, 0, u32::MAX, u32::MAX, u32::MAX].iter().flat_map(|w| w.to_le_bytes()).collect();
        gpu.write_buffer(&from, 0, &words);
        let all = Sizes::new(&gpu.device).unwrap();
        let mut at = Vec::new();
        // SAFETY: a list of the test's own, run to its end.
        gpu.run(|l| at = [(1, 4), (3, 24), (2, 0)].map(|(kind, offset)| (unsafe { all.take(l, kind, &from, offset) }, kind)).to_vec());
        assert_eq!([all.says(at[0]), all.says(at[1]), all.says(at[2])], ["of 300 x 2", "of 4294967295 x 4294967295 x 4294967295 groups", "of 7 x 300 x 2 groups"]);
        // One whose list never ran.
        // SAFETY: as above.
        unsafe { all.at.add(9).cast::<u32>().write_volatile(UNWRITTEN) };
        assert_eq!(all.says((9, 3)), "of a size the card had not read yet");
        assert!(gpu.complaints().is_empty());
    }

    #[test]
    #[ignore = "a measurement"]
    fn what_keeping_the_sizes_of_a_frame_costs() {
        let Some(gpu) = super::super::testgpu::Gpu::get() else { return };
        let from = super::super::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 1 << 20, D3D12_RESOURCE_FLAG_NONE);
        let all = Sizes::new(&gpu.device).unwrap();
        let nothing = (0..5).map(|_| time(&gpu, &|_| {})).min().unwrap();
        // SAFETY: a list of the test's own, run to its end.
        let taken = (0..5).map(|_| time(&gpu, &|l| (0..10_000).for_each(|i| unsafe { all.take(l, 3, &from, i * 20); }))).min().unwrap();
        println!("  10000 of them: {:.2} ms to record and run", (taken - nothing).as_secs_f64() * 1000.0);
    }

    fn time(gpu: &super::super::testgpu::Gpu, records: &dyn Fn(&ID3D12GraphicsCommandList7)) -> std::time::Duration {
        let began = std::time::Instant::now();
        gpu.run(|l| records(l));
        began.elapsed()
    }

    #[test]
    fn a_list_used_again_after_the_loss_keeps_its_names() {
        const LIST: usize = 1;
        let names = || lists().get(&LIST).map(|l| l.iter().map(|c| c.name.clone()).collect::<Vec<_>>());
        let crumbs = |all: &[&str]| all.iter().map(|&n| Crumb { name: n.to_owned(), size: None, marked: true, many: false }).collect::<Vec<_>>();
        keep(LIST, crumbs(&["cs=1"]));
        keep(LIST, crumbs(&["cs=2", "cs=3"]));
        stops();
        keep(LIST, Vec::new());
        let kept = names();
        GONE.store(false, Relaxed);
        lists().remove(&LIST);
        assert_eq!(kept.unwrap(), ["cs=2", "cs=3"]);
    }

    #[test]
    fn our_marks_say_what_was_begun_and_not_ended() {
        let of = |marked: [bool; 6]| -> Vec<Crumb> { marked.iter().enumerate().map(|(i, &marked)| Crumb { name: format!("cs={i}"), size: None, marked, many: false }).collect() };
        let here = |crumbs: &[Crumb], said| {
            let text = under_way(crumbs, said)?;
            Some((0..6).filter(|i| text.contains(&format!("[{} HERE cs={i}]", i + 1))).collect::<Vec<_>>())
        };
        let all = of([true; 6]);
        // The third is under way alone; the second and third; the last; and the list is over.
        assert_eq!([[3, 2], [3, 1], [6, 5], [6, 7]].map(|said| here(&all, said)), [Some(vec![2]), Some(vec![1, 2]), Some(vec![5]), None]);
        assert!(under_way(&all, [3, 2]).unwrap().contains(" of \"cs=2\"") && !under_way(&all, [3, 1]).unwrap().contains(" of \"cs="));
        // With marks at the first and the fifth alone, all up to the next one may be under way.
        let few = of([true, false, false, false, true, false]);
        assert_eq!([[1, 0], [5, 4]].map(|said| here(&few, said)), [Some(vec![0, 1, 2, 3]), Some(vec![4, 5])]);
        // One that stands for the draws behind it is never the only one.
        let many = [Crumb { name: "draw cs=0".into(), size: None, marked: true, many: true }];
        let text = under_way(&many, [1, 0]).unwrap();
        assert!(text.contains("[1 HERE draw cs=0 and later ones]") && !text.contains("only piece"), "{text}");
    }

    #[test]
    fn all_that_was_begun_has_a_name_where_that_is_wanted() {
        let crumbs: Vec<Crumb> = (0..1584).map(|i| Crumb { name: format!("cs={i}"), size: None, marked: true, many: false }).collect();
        let named = |text: Option<String>| text.unwrap().matches(" HERE").count();
        // (What the record of an RX 9070 XT had: 79 were under way, and 38 of them had names.)
        assert_eq!([NAMES, ALL_NAMES].map(|most| named(under_way_of(&crumbs, [966, 887], most))), [38, 79]);
        assert_eq!(named(under_way(&crumbs, [966, 887])), 38, "and so it is on every other card");
    }

    #[test]
    fn the_card_writes_our_marks_in_their_order() {
        let Some(gpu) = super::super::testgpu::Gpu::get() else { return };
        let all = Slots::new(&gpu.device).unwrap();
        all.begins(9);
        assert_eq!((all.said(9), all.said(SLOTS)), (Some([0, 0]), None));
        // SAFETY: a list of the test's own, run to its end.
        gpu.run(|l| (1..=3).for_each(|n| unsafe { all.write(l, 9, n, true) }));
        assert_eq!(all.said(9), Some([3, 2]));
        // SAFETY: as above.
        gpu.run(|l| unsafe { all.write(l, 9, 5, false) });
        assert_eq!(all.said(9), Some([3, 4]));
        assert!(gpu.complaints().is_empty(), "{:?}", gpu.complaints());
    }

    #[test]
    fn an_option_is_blamed_only_for_the_program_the_card_was_at() {
        const M: D3D12_AUTO_BREADCRUMB_OP = D3D12_AUTO_BREADCRUMB_OP_SETMARKER;
        const D: D3D12_AUTO_BREADCRUMB_OP = D3D12_AUTO_BREADCRUMB_OP_DISPATCH;
        let names = ["cs=02737aba304c298a", "cs=888af37a584acf98", "cs=47608b6c13152cd1"].map(String::from);
        let blamed = [1, 3, 5].map(|done| to_blame(&at(&[M, D, M, D, M, D], &names, done)));
        assert_eq!(blamed.map(<[_]>::len), [0, 2, 0]);
        assert!(blamed[1].iter().flat_map(|row| row.split(' ')).all(|key| crate::settings::is_one(key)));
        assert!(to_blame("; no address it could not read").is_empty());
    }

    #[test]
    fn a_list_that_is_not_the_renderers_is_told_too() {
        const D: D3D12_AUTO_BREADCRUMB_OP = D3D12_AUTO_BREADCRUMB_OP_DISPATCH;
        const B: D3D12_AUTO_BREADCRUMB_OP = D3D12_AUTO_BREADCRUMB_OP_BARRIER;
        let says = other("theirs", "", &[B, D, B], 1);
        assert!(says.contains("(\"theirs\", on the queue without a name) stopped at command 1 of 3"), "{says}");
        assert!(says.ends_with(&format!("{}, {} HERE, {}", B.0, D.0, B.0)), "{says}");
    }

    #[test]
    fn the_name_of_the_command_the_card_was_at_is_found() {
        const M: D3D12_AUTO_BREADCRUMB_OP = D3D12_AUTO_BREADCRUMB_OP_SETMARKER;
        const D: D3D12_AUTO_BREADCRUMB_OP = D3D12_AUTO_BREADCRUMB_OP_DISPATCH;
        const B: D3D12_AUTO_BREADCRUMB_OP = D3D12_AUTO_BREADCRUMB_OP_BARRIER;
        let names: Vec<String> = ["a", "b", "c", "d"].map(String::from).to_vec();
        let history = [M, D, B, M, D, M, D, D, B, M, D];
        // At the second dispatch of "c", which "b" may still run beside; the markers' own places count as what they stand for.
        for done in [6, 7] {
            let says = at(&history, &names, done);
            assert!(says.contains("commands 3 to 8") && says.contains("of \"c\"") && says.contains("[1 b] [2 HERE c]") && !says.contains(" d]"), "{says}");
        }
        assert!(at(&history, &names, 10).contains("[3 HERE d]"));
        // A barrier between a marker and its command: the name is still told.
        assert!(at(&[M, B, D, D], &names, 2).contains("[0 HERE a]"));
    }
}
