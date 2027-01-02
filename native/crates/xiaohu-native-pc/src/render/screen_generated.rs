//! The window with generated pictures between the engine's ([`generate`]). A part of [`super`]: it shares the window's lock.
//!
//! The pictures are made of the engine's without the interface, which is copied beside it (the engine draws into its own again before the last of
//! a frame's pictures is shown) and laid over each. A thread of ours shows them, the engine's own last, at even steps from when the card has made them.
//! Each is drawn into the window's buffer as soon as the one before is shown, and only handed over when its time comes: the card does not leave a long
//! piece of work for a picture, and one that is drawn when it is to be seen comes late by what is left of that.
//! A frame that has nothing to be made of (a menu, a film, a load), or nothing before it, is shown as if there were none of this.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Weak};
use std::time::Duration;

use super::super::dlssg::{self, For};
use super::super::even::Even;
use super::super::fg_times;
use super::super::fsr::generated as fsrg;
use super::super::generate::{self, Generator, Lie, Next, One, View};
use super::super::mvfg;
use super::super::world_icons::{self, Icons, Look};
use super::super::warp;
use super::*;
use crate::engine::parts;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, GetCurrentThread, ResetEvent, SetEvent, SetThreadPriority, SetWaitableTimer,
    THREAD_PRIORITY_HIGHEST, TIMER_ALL_ACCESS, WaitForMultipleObjects,
};

/// Failures one after the other until it is left alone.
const ENOUGH: u32 = 8;
/// Windows wakes a thread somewhat late: the end of a wait is not slept.
const AWAKE: Duration = Duration::from_micros(1200);

/// `XIAOHU_NATIVE_FG_READY` (off by default): lays the interface and panels over each picture beforehand on the engine's queue so the window's queue only
/// copies. `=1` keeps the window queue's high rank; `=plain` sets it to normal. Read once (the queue's rank is set when it is made).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ReadyMode {
    Off,
    High,
    Plain,
}

impl ReadyMode {
    fn rank_word(self) -> &'static str {
        match self {
            ReadyMode::Plain => "normal priority",
            ReadyMode::High => "high priority",
            ReadyMode::Off => "off",
        }
    }
}

fn parse_ready_mode(value: Option<&str>) -> Option<ReadyMode> {
    let Some(raw) = value else { return Some(ReadyMode::Off) };
    let trimmed = raw.trim();
    let unquoted = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(trimmed).trim();
    match unquoted.to_ascii_lowercase().as_str() {
        "" | "0" | "off" | "false" | "no" => Some(ReadyMode::Off),
        "1" | "on" | "true" | "yes" | "high" => Some(ReadyMode::High),
        "plain" | "normal" => Some(ReadyMode::Plain),
        _ => None,
    }
}

pub(super) fn ready_mode() -> ReadyMode {
    static MODE: OnceLock<ReadyMode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let raw = std::env::var("XIAOHU_NATIVE_FG_READY").ok();
        match parse_ready_mode(raw.as_deref()) {
            Some(mode) => {
                if mode != ReadyMode::Off {
                    let flag = if mode == ReadyMode::Plain { "plain" } else { "1" };
                    tracing::info!("frame generation: pre-laid interface on the engine's queue; window queue copies at {} (XIAOHU_NATIVE_FG_READY={flag})", mode.rank_word());
                }
                mode
            }
            None => {
                tracing::warn!("frame generation: unknown XIAOHU_NATIVE_FG_READY value, staying off (use 1 or plain)");
                ReadyMode::Off
            }
        }
    })
}

/// Set once if [`State::lay_ready`] fails, so later frames fall back to today's draw on the window's queue for the rest of the run.
static READY_BROKEN: AtomicBool = AtomicBool::new(false);

/// Whether this frame lays the interface beforehand, and in which window size and format; `Err(reason)` says why it uses today's draw instead.
fn ready_choice(
    mode: ReadyMode,
    broken: bool,
    world_icons: bool,
    marks: bool,
    chain: Option<([u32; 2], DXGI_FORMAT)>,
    canvas_size: [u32; 2],
) -> Result<([u32; 2], DXGI_FORMAT), &'static str> {
    if mode == ReadyMode::Off {
        return Err("off");
    }
    if broken {
        return Err("pre-laid interface disabled after an earlier failure");
    }
    if world_icons {
        return Err("icons move with the world");
    }
    if marks {
        return Err("world-icon test marks are on");
    }
    let Some((size, format)) = chain else { return Err("no window yet") };
    if size != canvas_size {
        return Err("window size differs from canvas");
    }
    Ok((size, format))
}

/// Whether a pre-laid picture matches the window's current buffer and can go there by a copy alone.
fn can_copy_ready(ready: ([u32; 2], DXGI_FORMAT), chain: ([u32; 2], DXGI_FORMAT), canvas_size: [u32; 2]) -> bool {
    ready == chain && canvas_size == chain.0
}

/// Indices into [`ReadySet::pictures`] to lay for a frame (`0..makes` generated, `each` the real one).
fn ready_indices(each: u32, makes: u32, all: bool) -> Vec<usize> {
    let real = each as usize;
    if !all {
        return vec![real];
    }
    let count = makes.min(each) as usize;
    (0..count).chain(std::iter::once(real)).collect()
}

/// One shared working set of the engine's picture and generated ones on the engine's queue, reused across frames when [`ready_mode`] is on
/// (every generator and [`State::lay_ready`] reads and writes them in the same list, and only [`ReadySet`] waits for the window).
struct Scratch {
    bytes: u64,
    real: ID3D12Resource,
    generated: Vec<ID3D12Resource>,
    of: ([u32; 2], DXGI_FORMAT, u32),
}

impl Drop for Scratch {
    fn drop(&mut self) {
        super::FG_BYTES.fetch_sub(self.bytes.min(super::FG_BYTES.load(Relaxed)), Relaxed);
    }
}

/// One waiting frame's pictures with interface and panels already laid in the window's size and format, at home (`COMMON`) between lists.
/// `0..each`: generated; `each`: the engine's own.
pub(super) struct ReadySet {
    taken: AtomicU64,
    bytes: u64,
    pub(super) pictures: Vec<ID3D12Resource>,
    _views: ID3D12DescriptorHeap,
    pub(super) rtvs: Vec<D3D12_CPU_DESCRIPTOR_HANDLE>,
    /// The signal of the window's queue behind the last list that copies from them (nought: none).
    until: AtomicU64,
    pub(super) of: ([u32; 2], DXGI_FORMAT, u32),
}

impl ReadySet {
    pub(super) fn new(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT, each: u32, bytes: u64, taken: u64) -> Result<ReadySet, String> {
        let count = each + 1;
        let pictures: Vec<ID3D12Resource> = (0..count)
            .map(|_| generate::texture(device, &generate::plain(size, format, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET)))
            .collect::<Result<_, _>>()?;
        let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: count, ..Default::default() };
        // SAFETY: plain creations, and one view for each live texture in a heap with room for them.
        let (views, rtvs) = unsafe {
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&desc).map_err(err("views of generated pictures"))?;
            let first = views.GetCPUDescriptorHandleForHeapStart().ptr;
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
            let mut rtvs = Vec::with_capacity(count as usize);
            for (i, texture) in pictures.iter().enumerate() {
                let view = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: first + step * i };
                device.CreateRenderTargetView(texture, None, view);
                rtvs.push(view);
            }
            (views, rtvs)
        };
        Ok(ReadySet { taken: AtomicU64::new(taken), bytes, pictures, _views: views, rtvs, until: AtomicU64::new(0), of: (size, format, each) })
    }
}

impl Drop for ReadySet {
    fn drop(&mut self) {
        super::FG_BYTES.fetch_sub(self.bytes.min(super::FG_BYTES.load(Relaxed)), Relaxed);
    }
}

/// Ours for a frame, at home between lists.
struct Pictures {
    /// The last frame that took them, as [`Spare`] counts, and their bytes on the card.
    taken: AtomicU64,
    bytes: u64,
    real: ID3D12Resource,
    generated: Vec<ID3D12Resource>,
    over: Option<ID3D12Resource>,
    /// What moved in `over` since the frame before, once somebody looked ([`world_icons`]).
    moves: OnceLock<ID3D12Resource>,
    /// The signal of the window's queue behind the last list that reads them (nought: none).
    until: AtomicU64,
    of: ([u32; 2], DXGI_FORMAT, u32, Option<([u32; 2], DXGI_FORMAT)>),
}

impl Drop for Pictures {
    fn drop(&mut self) {
        super::FG_BYTES.fetch_sub(self.bytes.min(super::FG_BYTES.load(Relaxed)), Relaxed);
    }
}

/// So many frames in a row have to do without a set of pictures before it is one too many.
const SPARE_FOR: u64 = 600;
/// One that is wanted again so soon after it went came back too soon: the next has to lie idle four times as long, up to so many times.
const SOON_AGAIN: u64 = 3_600;
const LONGER: u32 = 2;

/// Which sets of pictures ([`Pictures`]) nobody takes any more. After a hitch three frames wait at once and the next needs a fourth set; that one stayed for as
/// long as pictures were generated, though the first that is free is always taken and the last ones lie there idle.
#[derive(Default)]
struct Spare {
    /// Frames that took pictures, counted.
    frame: u64,
    /// When the last one went, until one is made again; and how often in a row that was soon.
    went: Option<u64>,
    soon: u32,
    said: bool,
}

impl Spare {
    fn idle(&self, taken: u64) -> bool {
        self.frame.saturating_sub(taken) > SPARE_FOR << (2 * self.soon)
    }

    fn goes(&mut self) {
        self.went = Some(self.frame);
    }

    /// Another set had to be made.
    fn made(&mut self) {
        if let Some(went) = self.went.take() {
            self.soon = if self.frame - went < SOON_AGAIN { (self.soon + 1).min(LONGER) } else { 0 };
        }
    }
}

/// `XIAOHU_NATIVE_FG_SPARE_BACK=1`: sets of pictures nobody takes any more give their memory back. Off until a run has shown it; the log says once what it would give.
fn spare_goes() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| super::super::limit::in_set("XIAOHU_NATIVE_FG_SPARE_BACK"))
}

/// What a generator is made for: who it is, and marks of FSR's own and of ours.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Made {
    by: Generator,
    of: For,
    marks: u32,
}

enum Library {
    Dlss(dlssg::Feature),
    Fsr(fsrg::Generation),
    Mvfg(mvfg::Context),
}

/// A generator. It goes when the last list that used it has run: each keeps it until then.
struct Feature {
    library: Library,
    of: Made,
}

impl Feature {
    /// `list` is open.
    fn new(device: &ID3D12Device, list: &ID3D12GraphicsCommandList7, of: Made) -> Result<Feature, String> {
        let began = slow::more().then(Instant::now);
        let library = match of.by {
            Generator::Dlss => dlssg::Feature::new(list, of.of).map(Library::Dlss),
            Generator::Fsr => fsrg::Generation::new(device, of.of, of.marks).map(Library::Fsr),
            Generator::Mvfg => mvfg::Context::new(device, of.of, of.marks).map(Library::Mvfg),
            Generator::Xess => Err("XeSS makes them at the present".into()),
        };
        if let Some(began) = began {
            slow::extra(slow::Extra::Generator, began.elapsed());
        }
        Ok(Feature { library: library?, of })
    }
}

/// What a waiting frame holds for the window: either already laid ([`ReadySet`]) or raw ([`Pictures`]) for today's draw on the window's queue.
enum Held {
    Raw {
        pictures: Arc<Pictures>,
        canvas: Canvas,
        bright: bool,
        over_bright: bool,
        /// [`Pictures::moves`] is of this frame, which has so many generated ones.
        moved: Option<u32>,
        panes: Vec<Arc<Pane>>,
        /// What RCAS has of its most where each of them is drawn into the window ([`sharpen::last`]); 0: they are sharp already, or are not to be.
        sharp: f32,
    },
    Ready {
        ready: Arc<ReadySet>,
        /// How bright white was when these were laid (nits; 0: SDR), for the fallback draw if the window changes before showing.
        white: f32,
        canvas: Canvas,
    },
}

/// Working buffers chosen for a frame in [`State::generates`].
enum Target {
    Raw(Arc<Pictures>),
    Ready(Arc<Scratch>, Arc<ReadySet>),
}

/// What it takes to show a frame's pictures.
struct Frame {
    held: Held,
    /// The signal behind the list that makes them ([`State::air`]).
    made: u64,
}

impl Frame {
    fn uses_pictures(&self, p: &Arc<Pictures>) -> bool {
        matches!(&self.held, Held::Raw { pictures, .. } if Arc::ptr_eq(pictures, p))
    }

    fn uses_ready(&self, r: &Arc<ReadySet>) -> bool {
        matches!(&self.held, Held::Ready { ready, .. } if Arc::ptr_eq(ready, r))
    }
}

#[derive(Default)]
pub(super) struct Generated {
    each: u32,
    by: Option<Generator>,
    told: Option<(u32, Generator, Result<u32, String>)>,
    /// Those of the frames that wait, and those free for the next.
    pictures: Vec<Arc<Pictures>>,
    /// One shared working set, the waiting pre-laid sets, and the last way spoken of ([`ready_mode`]).
    scratch: Option<Arc<Scratch>>,
    ready: Vec<Arc<ReadySet>>,
    ready_way: Option<&'static str>,
    spare: Spare,
    feature: Option<Arc<Feature>>,
    refused: Option<Made>,
    failures: u32,
    /// When the engine showed the frame before.
    shown: Option<Instant>,
    /// The camera of the frame before, if pictures can be made between it and the next.
    earlier: Option<View>,
    resets: generate::Resets,
    fits: generate::Fits,
    icons: Icons,
    pace: generate::Pace<Arc<Frame>>,
    /// What the window's next buffer has already, and the signal behind the list that draws it.
    drawn: Option<(Arc<Frame>, One, u64)>,
    wake: Arc<Condvar>,
    wake_event: Option<Arc<WakeEvent>>,
    paced: bool,
    made: u64,
    /// The first to a frame of so many were spoken of.
    first: u32,
    /// How long the card takes ([`fg_times`]): for the copies, for the pictures, for one picture's way into the window.
    copying: Option<fg_times::Part>,
    making: Option<fg_times::Part>,
    laying: Option<fg_times::Part>,
    showing: Option<fg_times::Part>,
    /// How long the engine's thread takes to hand a frame over.
    hands: fg_times::Hands,
    /// When it was last said how late the pictures were handed over ([`generate::Pace::behind_time`]).
    behind_said: Option<Instant>,
    /// The times of what is shown; none inside: they are not to be had.
    even: Option<Option<Even>>,
    /// The picture as neural rendering made it, of a frame that came to nothing here afterwards: it is shown as it is, and that works on it once.
    pub(super) worked: Option<(ID3D12Resource, DXGI_FORMAT)>,
}

impl Generated {
    /// Whether the window's last draw may sharpen pictures while some are generated ([`parts::FG_SHARPEN_LAST`]). Not with what has no such program (icons
    /// that go with the world), nor where somebody makes another picture of the engine's first.
    pub(super) fn sharpens_last(&self) -> bool {
        parts::FG_SHARPEN_LAST.on() && !world_icons::on() && !warp::wanted() && !super::super::neural::asked()
    }

    pub(super) fn on(&self) -> bool {
        self.each > 0
    }

    /// Wakes the pacer whether it sleeps on the condvar or on a high-resolution timer wait.
    fn notify_wake(&self) {
        self.wake.notify_one();
        if let Some(wake) = &self.wake_event {
            wake.notify();
        }
    }

    /// The window's buffers and their queue are other ones from here on. (The card is through with all of the one before.)
    pub(super) fn anew(&mut self) {
        (self.even, self.drawn, self.showing) = (None, None, None);
        self.pictures.iter().for_each(|p| p.until.store(0, Relaxed));
        self.ready.iter().for_each(|r| r.until.store(0, Relaxed));
        self.notify_wake();
    }

    /// Releases pre-laid pictures after the window changed its size or format (the card is through with all of them).
    pub(super) fn drop_ready(&mut self) {
        self.ready.clear();
    }

    /// Everything is made anew in another size: what is there for the old one goes, once the card is through with it. (Frames that wait for their time have their
    /// pictures still.) Whether there was something.
    pub(super) fn lets_go(&mut self) -> bool {
        let was = self.feature.is_some() || !self.pictures.is_empty() || self.scratch.is_some() || !self.ready.is_empty();
        (self.feature, self.pictures, self.scratch, self.ready, self.earlier) = (None, Vec::new(), None, Vec::new(), None);
        if was {
            super::super::guard::set_fg_live(false);
        }
        was
    }

    /// `who` makes them from here on. Whether that was another before, or nobody.
    fn is_by(&mut self, who: Generator) -> bool {
        if self.by.replace(who) == Some(who) {
            return false;
        }
        // (Lists that still use the other's have it.)
        (self.feature, self.refused, self.earlier, self.failures) = (None, None, None, 0);
        if who == Generator::Xess {
            // (Intel's has pictures of its own: ours would only lie on the card, some 110 MiB and more at 2560x1440, as long as it makes them. Frames that wait
            // have theirs. And made anew after it, they are told to the guard again.)
            (self.pictures, self.scratch, self.ready) = (Vec::new(), None, Vec::new());
        }
        true
    }

    /// The engine's thread handed a frame over: it stood so long at the screen's lock, and took so long in all.
    pub(super) fn handed(&mut self, stood: Duration, all: Duration) {
        if self.each > 0 && fg_times::wanted() && let Some(line) = self.hands.one(stood, all) {
            tracing::info!("{line}");
        }
    }

    #[cfg(test)]
    pub(super) fn gaps(&self) -> Vec<f64> {
        self.even.iter().flatten().flat_map(|even| even.gaps().to_vec()).collect()
    }

    #[cfg(test)]
    pub(super) fn late(&self) -> usize {
        self.even.iter().flatten().map(Even::late).sum()
    }

    #[cfg(test)]
    pub(super) fn made(&self) -> u64 {
        self.made
    }
}

/// Before new pictures are made the engine's queue waits for the window's, which may still show the ones before. For all it was given, or only for the last
/// list that reads the pictures that are written now ([`parts::FG_OWN_WAITS`]): those of the frames that wait are others.
///
/// The signal that is waited for: `all`, the window's queue was given so many; `until`, those pictures are read up to that one; `done`, it has come so far.
/// Nought: nothing is waited for. (Never one that is still to come: that list might wait for the engine's queue itself.)
fn awaited(own: bool, until: u64, all: u64, done: u64) -> u64 {
    if !own {
        return all;
    }
    Some(until.min(all)).filter(|&n| n > done).unwrap_or(0)
}

/// What the engine shows, for [`State::generates`].
pub(super) struct Engines<'a> {
    pub(super) picture: &'a Arc<Tex>,
    pub(super) bright: bool,
    pub(super) over: Option<&'a (Arc<Tex>, DXGI_FORMAT, bool)>,
    pub(super) size: [u32; 2],
    /// Where it lies in the window.
    pub(super) canvas: Canvas,
    pub(super) format: DXGI_FORMAT,
    pub(super) panes: &'a [Arc<Pane>],
}

/// Remaining wait left to spin after a high-resolution waitable timer wakes ([`parts::FG_FINE_SLEEP`]): absorbs OS timer
/// jitter under load (matching [`super::super::lead_depth`]'s 500 us margin) without coarse `Sleep()` oversleeps.
const FINE_TAIL: Duration = Duration::from_micros(500);
/// Minimum sleep worth arming the high-resolution timer for; shorter waits go straight to the spin tail.
const FINE_MIN: Duration = Duration::from_micros(50);
/// Upper bound on a single fence-or-timer wait while pacing (`Next::At`) so `catch_up`/resize/drop is noticed promptly.
const FINE_MAX_WAIT: Duration = Duration::from_millis(16);
/// Log one summary line every so many fine waits while [`parts::FG_FINE_SLEEP`] is active.
const FINE_LOG_EVERY: u64 = 600;

/// Relative due time for `SetWaitableTimer` in 100-nanosecond steps (negative = relative).
/// Returns `None` for sub-100ns durations (which would be 0, an absolute epoch) or overflow.
fn due_100ns(long: Duration) -> Option<i64> {
    let ticks = long.as_nanos() / 100;
    if ticks == 0 {
        return None;
    }
    i64::try_from(ticks).ok()?.checked_neg()
}

/// Timeout in milliseconds for waiting on a timer armed for `long`, with margin so it never times out early.
fn wait_timeout_ms(long: Duration) -> u32 {
    u32::try_from(long.as_millis()).unwrap_or(u32::MAX - 20).saturating_add(20)
}

/// How long to sleep before the final spin tail when `left <= AWAKE`.
/// With a high-resolution waitable timer we keep [`FINE_TAIL`] (500 us) and skip sleeps under [`FINE_MIN`] (50 us);
/// without one we fall back to `last` (300 us) for plain `std::thread::sleep`.
fn fine_sleep_time(left: Duration, has_timer: bool, last: Duration) -> Option<Duration> {
    if has_timer {
        left.checked_sub(FINE_TAIL).filter(|&d| d >= FINE_MIN)
    } else {
        left.checked_sub(last).filter(|d| !d.is_zero())
    }
}

/// How long `Next::At` may sleep on a fence/wake/timer wait before re-acquiring the screen lock.
/// Never exceeds `left - AWAKE` (so lock contention cannot push past the due time) or [`FINE_MAX_WAIT`],
/// and returns `None` when the remaining wait before `AWAKE` is shorter than [`FINE_MIN`].
fn fine_at_wait(left: Duration) -> Option<Duration> {
    left.checked_sub(AWAKE).map(|d| d.min(FINE_MAX_WAIT)).filter(|&d| d >= FINE_MIN)
}

/// Auto-reset Win32 event paired with [`Generated::wake`] so [`FineTimer::wait_or_event`] wakes on `turn`, `catch_up`, and `anew`.
struct WakeEvent(HANDLE);

// SAFETY: Win32 event kernel handles are thread-safe to signal, reset, and wait on; `CloseHandle` runs once in `Drop`.
unsafe impl Send for WakeEvent {}
// SAFETY: as above.
unsafe impl Sync for WakeEvent {}

impl WakeEvent {
    fn new() -> Option<WakeEvent> {
        // SAFETY: plain auto-reset event creation; closed in `Drop`.
        unsafe { CreateEventW(None, false, false, None) }.ok().map(WakeEvent)
    }

    fn notify(&self) {
        // SAFETY: live event handle owned by `self`.
        let _ = unsafe { SetEvent(self.0) };
    }

    fn clear(&self) {
        // SAFETY: live event handle owned by `self`.
        let _ = unsafe { ResetEvent(self.0) };
    }

    fn handle(&self) -> HANDLE {
        self.0
    }
}

impl Drop for WakeEvent {
    fn drop(&mut self) {
        // SAFETY: handle created by `CreateEventW` and owned exclusively by `self`.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// High-resolution auto-reset waitable timer owned by the `pc-generated` thread.
struct FineTimer(HANDLE);

impl FineTimer {
    fn new() -> Option<FineTimer> {
        // SAFETY: plain high-resolution waitable timer creation; closed in `Drop`.
        unsafe { CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0) }.ok().map(FineTimer)
    }

    /// Sleeps for `long` via the high-resolution timer. Returns `false` if arming failed (caller falls back).
    fn sleep(&self, long: Duration) -> bool {
        let Some(due) = due_100ns(long) else { return false };
        // SAFETY: live handle owned by `self`; `due` lives across the call.
        let armed = unsafe { SetWaitableTimer(self.0, &due, 0, None, None, false) }.is_ok();
        if !armed {
            return false;
        }
        // SAFETY: live handle owned by `self`.
        let _ = unsafe { WaitForSingleObject(self.0, wait_timeout_ms(long)) };
        true
    }

    /// Sleeps until `event` or `wake` signals or `long` elapses, whichever comes first. Returns `false` if arming failed.
    fn wait_or_event(&self, event: HANDLE, wake: Option<HANDLE>, long: Duration) -> bool {
        let Some(due) = due_100ns(long) else { return false };
        // SAFETY: live timer handle owned by `self`; `due` lives across the call.
        let armed = unsafe { SetWaitableTimer(self.0, &due, 0, None, None, false) }.is_ok();
        if !armed {
            return false;
        }
        // SAFETY: all handles in the slice are live for the duration of the wait.
        if let Some(wake) = wake {
            let _ = unsafe { WaitForMultipleObjects(&[event, wake, self.0], false, wait_timeout_ms(long)) };
        } else {
            let _ = unsafe { WaitForMultipleObjects(&[event, self.0], false, wait_timeout_ms(long)) };
        }
        true
    }
}

impl Drop for FineTimer {
    fn drop(&mut self) {
        // SAFETY: handle created by `CreateWaitableTimerExW` and owned exclusively by `self`.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Shows what waits, each at its time, for as long as there is a screen.
fn paces(screen: Weak<Mutex<State>>, wake: Arc<Condvar>, wake_event: Option<Arc<WakeEvent>>) {
    /// How often the card is asked how far it is.
    const ASKS: Duration = Duration::from_micros(500);
    /// What is not slept of a wait even so: a fine timer wakes about that late.
    const LAST: Duration = Duration::from_micros(300);
    // ([`parts::FG_SLEEPS`], [`parts::FG_FINE_SLEEP`].)
    let fine_wanted = parts::FG_FINE_SLEEP.wanted();
    // SAFETY: a plain creation; it stays as long as the program.
    let event = if fine_wanted || parts::FG_SLEEPS.wanted() { unsafe { CreateEventW(None, false, false, None) }.ok() } else { None };
    let timer = if fine_wanted {
        let made = FineTimer::new();
        if made.is_some() {
            tracing::info!(
                "frame generation: fine sleep ready (high-resolution timer, {} us tail; XIAOHU_NATIVE_FG_FINE_SLEEP=0: not)",
                FINE_TAIL.as_micros()
            );
        } else {
            tracing::warn!("frame generation: fine sleep has no high-resolution timer, falling back to plain sleep");
        }
        made
    } else {
        None
    };
    let (mut fine_waits, mut fine_slept_us, mut fine_fence_waits) = (0u64, 0u64, 0u64);
    // The signal at which the card sets it. (Asked for once: it would set it once for each time.)
    let mut told: Option<(ID3D12Fence, u64)> = None;
    while let Some(screen) = screen.upgrade() {
        let mut s = lock(&screen);
        let done = s.air.done();
        let fine = parts::FG_FINE_SLEEP.on();
        let event = event.filter(|_| fine || parts::FG_SLEEPS.on());
        let active_timer = timer.as_ref().filter(|_| fine);
        let now = Instant::now();
        let next = s.generated.pace.next(done, now);
        if !matches!(next, Next::Show(..)) && s.draws_ahead() {
            continue;
        }
        let sleeps = match next {
            Next::Nothing => Duration::from_millis(500),
            Next::Card => {
                let Some((event, n)) = event.zip(s.generated.pace.waits_for()) else {
                    drop(wake.wait_timeout(s, ASKS));
                    continue;
                };
                let fence = s.air.fence.clone();
                drop(s);
                // SAFETY: a live fence and an event of ours. (One that was meant for a wait before this only has it look once more.)
                unsafe {
                    if told.as_ref().is_none_or(|(of, at)| *of != fence || *at != n) {
                        told = fence.SetEventOnCompletion(n, event).is_ok().then_some((fence, n));
                    }
                    if told.is_some() {
                        let _ = WaitForSingleObject(event, 2);
                        if fine {
                            fine_fence_waits += 1;
                            if (fine_waits + fine_fence_waits).is_multiple_of(FINE_LOG_EVERY) {
                                tracing::info!(
                                    "frame generation: fine sleep: {fine_waits} tail sleeps ({:.1} ms), {fine_fence_waits} fence waits",
                                    fine_slept_us as f64 / 1000.0,
                                );
                            }
                        }
                    } else {
                        std::thread::sleep(ASKS);
                    }
                }
                continue;
            }
            Next::At(at) => {
                let left = at.saturating_duration_since(now);
                if left <= AWAKE || (fine && active_timer.is_some() && fine_at_wait(left).is_none()) {
                    drop(s);
                    if fine {
                        if let Some(sleeps) = fine_sleep_time(left, active_timer.is_some(), LAST) {
                            let began = Instant::now();
                            let used_timer = active_timer.is_some_and(|t| t.sleep(sleeps));
                            if !used_timer && let Some(fallback) = fine_sleep_time(left, false, LAST) {
                                std::thread::sleep(fallback);
                            }
                            fine_waits += 1;
                            fine_slept_us += began.elapsed().as_micros() as u64;
                            if (fine_waits + fine_fence_waits).is_multiple_of(FINE_LOG_EVERY) {
                                tracing::info!(
                                    "frame generation: fine sleep: {fine_waits} tail sleeps ({:.1} ms), {fine_fence_waits} fence waits",
                                    fine_slept_us as f64 / 1000.0,
                                );
                            }
                        }
                        while now.elapsed() < left {
                            std::hint::spin_loop();
                        }
                    } else {
                        if let Some(sleeps) = left.checked_sub(LAST).filter(|_| event.is_some()) {
                            std::thread::sleep(sleeps);
                        }
                        while now.elapsed() < left {
                            std::thread::yield_now();
                        }
                    }
                    continue;
                }
                if fine && let Some((((event, n), timer), wait)) = event.zip(s.generated.pace.waits_for()).zip(active_timer).zip(fine_at_wait(left)) {
                    let fence = s.air.fence.clone();
                    if let Some(wake_event) = &wake_event {
                        wake_event.clear();
                    }
                    drop(s);
                    // SAFETY: a live fence and an event of ours; timer and wake_event are live across the wait.
                    unsafe {
                        if told.as_ref().is_none_or(|(of, at)| *of != fence || *at != n) {
                            told = fence.SetEventOnCompletion(n, event).is_ok().then_some((fence, n));
                        }
                    }
                    if told.is_some() && timer.wait_or_event(event, wake_event.as_ref().map(|w| w.handle()), wait) {
                        fine_fence_waits += 1;
                        if (fine_waits + fine_fence_waits).is_multiple_of(FINE_LOG_EVERY) {
                            tracing::info!(
                                "frame generation: fine sleep: {fine_waits} tail sleeps ({:.1} ms), {fine_fence_waits} fence waits",
                                fine_slept_us as f64 / 1000.0,
                            );
                        }
                    } else if !timer.sleep(ASKS.min(wait)) {
                        std::thread::sleep(ASKS.min(wait));
                    }
                    continue;
                }
                if s.generated.pace.makes() { ASKS.min(left - AWAKE) } else { left - AWAKE }
            }
            Next::Show(frame, one) => {
                if let Err(why) = s.put(&frame, one) {
                    // (The engine's own thread hands its frames over to this one, and hears of no failure here.)
                    ends_if_gone(&s.device, &format!("a generated frame: {why}"));
                    note(&mut s.whys, format!("a generated frame: {why}"));
                }
                continue;
            }
        };
        drop(wake.wait_timeout(s, sleeps));
    }
}

/// Records a copy of the first picture of `from`, which is at home, into `to`.
///
/// # Safety
/// An open list; both live until it has run, and `to` is to be copied into.
unsafe fn copy(list: &ID3D12GraphicsCommandList7, from: &ID3D12Resource, to: &ID3D12Resource) {
    let whole = |r: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer nobody releases.
        pResource: unsafe { std::mem::transmute_copy(r) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    // SAFETY: the caller's.
    unsafe { list.CopyTextureRegion(&whole(to), 0, 0, 0, &whole(from), None) };
}

impl State {
    /// How many are made to each frame from here on; what changes is said, and what is not needed any more goes.
    pub(super) fn each(&mut self) -> u32 {
        generate::sweep();
        let now = generate::stands();
        let (count, who) = (now.0, now.1);
        let each = now.2.clone().unwrap_or(0);
        let g = &mut self.generated;
        if g.told.as_ref() != Some(&now) {
            match &now.2 {
                Ok(0) if g.told.is_some() => tracing::info!("frame generation: off"),
                Ok(0) => {}
                Ok(n) => {
                    let why = generate::reason().map_or(String::new(), |why| format!("; {why}"));
                    tracing::info!("frame generation: on, {}x by {who} ({}x was asked for{why})", n + 1, count + 1);
                }
                Err(why) => tracing::warn!("frame generation: off, {}x was asked for: {why}", count + 1),
            }
            g.told = Some(now);
        }
        let another = g.is_by(who);
        let mut changed = another;
        if another {
            generate::refused(false);
        }
        if each != g.each {
            g.each = each;
            g.earlier = None;
            changed = true;
            if each == 0 {
                // (Lists that still use them have them.)
                (g.pictures, g.scratch, g.ready, g.feature, g.refused) = (Vec::new(), None, Vec::new(), None, None);
                generate::refused(false);
                generate::let_go();
                super::super::guard::set_fg_live(false);
            } else {
                g.pictures.retain(|p| p.of.2 == each);
                g.ready.retain(|r| r.of.2 == each);
                if g.scratch.as_ref().is_some_and(|s| s.of.2 != each) {
                    g.scratch = None;
                }
            }
        }
        // (The pictures may be the same ones as before, and what makes them takes more or less memory.)
        if let Some(like) = self.like.filter(|_| another) {
            self.note_like(super::super::guard::Like { dlss: who == Generator::Dlss, ..like });
        }
        if changed {
            self.lets_go_lists();
        }
        each
    }

    /// The thread that shows them, once there are any.
    pub(super) fn has_pacer(&mut self, of: &Arc<Mutex<State>>) {
        // (Intel's shows its own.)
        if self.generated.each == 0 || self.generated.paced || self.front.is_none() {
            return;
        }
        self.generated.paced = true;
        if parts::FG_FINE_SLEEP.wanted() && self.generated.wake_event.is_none() {
            self.generated.wake_event = WakeEvent::new().map(Arc::new);
        }
        let (screen, wake, wake_event) = (Arc::downgrade(of), self.generated.wake.clone(), self.generated.wake_event.clone());
        if let Err(e) = std::thread::Builder::new().name("pc-generated".into()).spawn(move || {
            // SAFETY: this thread's own priority.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
            paces(screen, wake, wake_event);
        }) {
            generate::give_up(generate::stands().1, format!("no thread shows them: {e}"));
        }
    }

    /// Something is shown that is no turn's: the last frame that waits is shown now, and what was generated is left out.
    pub(super) fn catch_up(&mut self) -> Result<(), String> {
        let done = self.generated.pace.over().map_or(Ok(()), |frame| self.put(&frame, One::Real));
        // (What comes next goes into that buffer.)
        self.generated.drawn = None;
        self.generated.notify_wake();
        done
    }

    /// Whether it failed for want of memory ([`generate::no_memory`]). What there is for generated pictures goes until it is tried again: the card needs it.
    /// (Lists on their way and frames that wait have theirs.)
    fn no_memory(&mut self, why: &str) -> bool {
        let is = generate::no_memory(why);
        if is {
            self.generated.lets_go();
            self.lets_go_lists();
        }
        is
    }

    /// Makes the pictures between the last frame and this one, and begins to show them. `false`: the frame is shown as it is. `plain`: it has to be.
    pub(super) fn generates(&mut self, of: &Engines, plain: bool) -> Result<bool, String> {
        if super::super::present_hook::hold_back_fg() {
            return Ok(false);
        }
        let each = self.each();
        if each == 0 || self.front.is_none() {
            return Ok(false);
        }
        // (Whatever ends this early leaves the next frame without one before it.)
        let earlier = self.generated.earlier.take();
        let now = Instant::now();
        // (How long the frame took, for AMD's.)
        let milliseconds = self.generated.shown.replace(now).map_or(0.0, |last| now.saturating_duration_since(last).as_secs_f32() * 1000.0);
        if earlier.is_none() && let Some(Some(even)) = &mut self.generated.even {
            even.anew();
        }
        let taken = generate::take();
        if generate::waits_for_memory() {
            if self.generated.lets_go() {
                self.lets_go_lists();
            }
            return Ok(false);
        }
        let Some((inputs, view)) = taken.filter(|_| !plain).and_then(|i| i.view.map(|view| (i, view))) else { return Ok(false) };
        let by = self.generated.by.unwrap_or(Generator::Dlss);
        if by == Generator::Mvfg && !mvfg::ready(&self.device) {
            mvfg::waits();
            return Ok(false);
        }
        let bright = of.format == DXGI_FORMAT_R16G16B16A16_FLOAT || of.bright && self.chain.as_ref().is_some_and(|c| c.white > 0.0);
        let made_for = Made {
            by,
            of: For { size: of.size, format: of.format, render: inputs.said.render },
            marks: match by {
                Generator::Fsr => fsrg::marks(&inputs.said, of.format, bright),
                Generator::Mvfg => mvfg::marks(&inputs.said),
                _ => 0,
            },
        };
        if self.generated.refused == Some(made_for) {
            generate::refused(true);
            return Ok(false);
        }
        let mode = ready_mode();
        let choice = ready_choice(mode, READY_BROKEN.load(Relaxed), world_icons::on(), world_icons::marks::asked(), self.chain.as_ref().map(|c| (c.size, c.format)), of.canvas.size);
        if mode != ReadyMode::Off {
            let way = match choice {
                Ok(_) => "ready",
                Err(why) => why,
            };
            if self.generated.ready_way.replace(way) != Some(way) {
                if way == "ready" {
                    tracing::info!("frame generation: using pre-laid pictures on the engine's queue (window queue: {})", mode.rank_word());
                } else {
                    tracing::info!("frame generation: using window-queue draw instead of pre-laid pictures ({way})");
                }
            }
        }
        let target = match self.acquire_target(of, each, choice.ok()) {
            Ok(target) => target,
            Err(why) => {
                if !self.no_memory(&why) {
                    generate::give_up(by, why);
                }
                return Ok(false);
            }
        };
        // (The textures are there for as many as are asked for.)
        let makes = self.generated.fits.now(each, self.generated.pace.every());
        if let Some(Some(even)) = &mut self.generated.even {
            even.to_each(makes);
        }
        let takes = generate::resets(by);
        let resets = &mut self.generated.resets;
        let ours = resets.one(now, inputs.said.reset, earlier.as_ref(), &view) && takes;
        if let Some(line) = resets.line(now, takes) {
            tracing::info!("{line}");
        }
        let earlier = earlier.filter(|_| !ours);
        let reset = inputs.said.reset || earlier.is_none();
        let bright_white = self.chain.as_ref().filter(|_| of.bright).map(|c| c.white);
        let n = self.air.open(&self.device)?;
        let list = self.air.all[n].list.clone();
        if fg_times::wanted() && self.generated.copying.is_none() {
            self.generated.copying = fg_times::Part::new("a frame's copies and icons", &self.device, &self.queue).ok();
        }
        let begun = self.generated.copying.as_mut().and_then(|part| part.begins(&list));
        let allow_neural = super::super::neural::asked();
        if allow_neural {
            // SAFETY: an open direct list; the engine's picture rests at home and lives until the list has run.
            unsafe { super::super::layouts::lay_open(&list, of.picture, true) };
        }
        // SAFETY: an open list of ours; the engine's picture is at home (or opened to COMMON above) and kept with the list.
        let worked = unsafe { super::super::neural::over(&self.device, &list, &of.picture.resource, bright_white, allow_neural, &mut self.air.all[n].keeps) };
        if allow_neural {
            // SAFETY: as above.
            unsafe { super::super::layouts::lay_open(&list, of.picture, false) };
        }
        // (Neural rendering's has the format of the engine's, or a kin the card copies.)
        let (real_tex, gen_texs, over_copy) = match &target {
            Target::Raw(p) => (&p.real, p.generated.as_slice(), p.over.as_ref()),
            Target::Ready(s, _) => (&s.real, s.generated.as_slice(), None),
        };
        let copies: Vec<_> = std::iter::once((worked.as_ref().map_or(&of.picture.resource, |w| &w.0), real_tex)).chain(of.over.map(|o| &o.0.resource).zip(over_copy)).collect();
        let into: Vec<_> = copies.iter().map(|&(_, to)| to).collect();
        // SAFETY: an open list of ours; the engine's pictures are at home, as are ours, and all are kept with the list.
        unsafe {
            generate::turn(&list, &into, Lie::Home, Lie::CopiedInto);
            copies.iter().for_each(|(from, to)| copy(&list, from, to));
            if let Some(over) = over_copy.filter(|_| world_icons::marks::asked()) {
                world_icons::marks::record(&self.device, &list, over, self.fit(of), &view);
            }
            generate::turn(&list, &into, Lie::CopiedInto, Lie::Home);
        }
        let moved = match &target {
            Target::Raw(pictures) => self.icons(&list, of, pictures, &view, earlier.as_ref(), reset, inputs.said.inverted).then_some(makes),
            Target::Ready(..) => { self.generated.icons.anew(); None }
        };
        let mut keeps = warp::Keeps::new();
        let turned = warp::Picture { texture: real_tex, size: of.size, format: of.format };
        let field = if by == Generator::Dlss {
            self.warp.before_generated(&self.device, &list, turned, &inputs, &view, reset, &mut keeps)
        } else {
            self.warp.stands_aside();
            None
        };
        if let Some(part) = &mut self.generated.copying {
            part.ends(&list, begun, self.air.n + 1, self.air.done());
        }
        let g = &mut self.generated;
        if fg_times::wanted() && g.making.is_none() {
            g.making = fg_times::Part::new("the pictures between", &self.device, &self.queue).ok();
        }
        let begun = g.making.as_mut().and_then(|part| part.begins(&list));
        let feature = match self.generated.feature.clone().filter(|f| f.of == made_for) {
            Some(feature) => Ok(feature),
            None => {
                // (One for other pictures goes before: both at once are some 900 MiB at 3840x2160. Where the card does not get through with it soon, its lists keep it.)
                if self.generated.feature.take().is_some() && self.air.settle_in(&self.queue, Duration::from_millis(500)).is_ok() {
                    self.air.lets_go();
                }
                Feature::new(&self.device, &list, made_for).map(Arc::new)
            }
        };
        let mut hudless_tex = None;
        let done = feature.as_ref().map_err(String::clone).and_then(|feature| {
            if !parts::FG_PASS.on() {
                return Ok(());
            }
            let field = field.as_ref().map(|f| &f.texture);
            let reads: Vec<_> = [real_tex, &inputs.copies.depth, &inputs.copies.vectors].into_iter().chain(field).collect();
            let writes: Vec<_> = gen_texs[..makes as usize].iter().collect();
            let before = earlier.as_ref();
            let earlier = before.unwrap_or(&view);
            let (picture, into, inputs, view) = (real_tex, &gen_texs[..makes as usize], &inputs, &view);
            // SAFETY: as above; the feature is kept with the list too.
            unsafe {
                match &feature.library {
                    Library::Dlss(feature) => {
                        generate::turn(&list, &reads, Lie::Home, Lie::Read);
                        generate::turn(&list, &writes, Lie::Home, Lie::Written);
                        let done = dlssg::Work { feature, picture, into, inputs, view, earlier, reset, bright, field }.record(&list);
                        generate::turn(&list, &writes, Lie::Written, Lie::Home);
                        generate::turn(&list, &reads, Lie::Read, Lie::Home);
                        done
                    }
                    Library::Fsr(feature) => {
                        hudless_tex = super::super::hudless::take_ready(of.picture.resource.as_raw() as usize);
                        let swap_chain = self.chain.as_ref().map_or(std::ptr::null_mut(), |c| c.swap.as_raw());
                        feature.record(&list, &fsrg::Work { swap_chain, picture, hudless: hudless_tex.as_ref(), into, inputs, view, earlier: before, milliseconds, reset, bright })
                    }
                    Library::Mvfg(context) => context.record(&list, &mvfg::Work { picture, into, inputs, reset }),
                }
            }
        });
        if let Some(part) = &mut self.generated.making {
            part.ends(&list, begun, self.air.n + 1, self.air.done());
        }
        // (The window says once at each of the engine's frames whether it can: whatever leaves here before this is shown, and says it, without generated ones.)
        let can = self.generated.sharpens_last()
            && worked.is_none()
            && !of.bright
            && self.chain.as_ref().is_some_and(|c| c.white <= 0.0)
            && of.over.is_some()
            && texel_for_pixel(of.canvas, of.size, of.format);
        let sharp = sharpen::last::takes(can);
        let show = parts::FG_SHOW.on();
        let laid_white = self.chain.as_ref().map_or(0.0, |c| c.white);
        let laid = if let Target::Ready(scratch, ready) = &target {
            Some(self.lay_ready(&list, n, of, scratch, ready, (laid_white, sharp), (each, makes), done.is_ok() && !reset && show))
        } else {
            None
        };
        let laid_ok = laid.as_ref().is_none_or(Result::is_ok);
        if let Some(Err(why)) = &laid {
            ends_if_gone(&self.device, &format!("laying a generated frame: {why}"));
            note(&mut self.whys, format!("laying a generated frame: {why}"));
            if !READY_BROKEN.swap(true, Relaxed) {
                tracing::warn!("frame generation: pre-laid interface disabled for the rest of this run ({why})");
                self.generated.ready_way = Some("pre-laid interface disabled after an earlier failure");
            }
        }
        let flight = &mut self.air.all[n];
        flight.pictures.extend(std::iter::once(of.picture).chain(of.over.map(|o| &o.0)).cloned());
        let (own_wait, until) = match &target {
            Target::Raw(p) => {
                flight.keeps.push(Box::new((p.clone(), inputs.copies.clone(), feature.clone().ok(), hudless_tex)));
                (parts::FG_OWN_WAITS.on(), p.until.load(Relaxed))
            }
            Target::Ready(s, r) => {
                flight.keeps.push(Box::new((s.clone(), r.clone(), inputs.copies.clone(), feature.clone().ok(), hudless_tex)));
                (true, r.until.load(Relaxed))
            }
        };
        flight.keeps.append(&mut keeps);
        let flown = (|| -> Result<(), String> {
            if let Some(front) = &self.front {
                // (The pictures it writes may be those of a frame that is on its way to the window.)
                front.air.before(&self.queue, awaited(own_wait, until, front.air.n, front.air.done()))?;
            }
            self.air.fly(n, &self.queue)
        })();
        if let Err(why) = flown {
            if laid.is_some() {
                self.sheets.iter_mut().filter(|s| s.until[0] == u64::MAX).for_each(|s| s.until[0] = self.air.n);
            }
            return Err(why);
        }
        if laid.is_some() {
            self.sheets.iter_mut().filter(|s| s.until[0] == u64::MAX).for_each(|s| s.until[0] = self.air.n);
        }
        super::super::lead::pictures(&self.air.fence, self.air.n);
        super::super::hold::sent(&self.air.fence, self.air.n, inputs.said.render);
        let g = &mut self.generated;
        g.worked = worked;
        match feature {
            Ok(feature) => g.feature = Some(feature),
            // (It is tried again: see below.)
            Err(why) if generate::is_for_memory(&why) => {}
            Err(_) => g.refused = Some(made_for),
        }
        generate::refused(g.refused == Some(made_for));
        if !laid_ok {
            return Ok(true);
        }
        let held = match target {
            Target::Raw(pictures) => Held::Raw {
                pictures,
                canvas: of.canvas,
                bright: of.bright,
                over_bright: of.over.is_some_and(|o| o.2),
                moved,
                panes: of.panes.to_vec(),
                sharp,
            },
            Target::Ready(_, ready) => Held::Ready { ready, white: laid_white, canvas: of.canvas },
        };
        let frame = Arc::new(Frame { held, made: self.air.n });
        if let Err(why) = done {
            ends_if_gone(&self.device, &format!("a generated frame: {why}"));
            if self.no_memory(&why) {
                self.turn(frame, 0);
                return Ok(true);
            }
            let g = &mut self.generated;
            if field.is_some() {
                // (It may be what DLSS does not take: the next goes without.)
                self.warp.refuses(of.size);
            }
            g.failures += 1;
            if by == Generator::Dlss && dlssg::never(&why) || by == Generator::Mvfg && mvfg::never(&self.device) {
                // (Another goes on from the next frame, if one can.)
                generate::give_up(by, why.clone());
            } else if g.failures == ENOUGH {
                let help = if by == Generator::Dlss { " (`Get-NVIDIA-DLSS.cmd` fetches NVIDIA's newest nvngx_dlssg.dll: without it the driver takes an older one of its own)" } else { "" };
                generate::give_up(by, format!("{ENOUGH} failures one after the other, the last: {why}{help}"));
            }
            note(&mut self.whys, format!("a generated frame: {why}"));
            self.turn(frame, 0);
            return Ok(true);
        }
        g.failures = 0;
        g.earlier = Some(view);
        if reset {
            // (Between this and what was before there is nothing to be made: the engine's own is shown.)
            self.turn(frame, 0);
            return Ok(true);
        }
        if g.made == 0 || g.first != each {
            g.first = each;
            tracing::info!("frame generation: the first pictures are made: {}x by {by}, {:?}, interface {}", each + 1, made_for.of, if of.over.is_some() { "beside it" } else { "none or in the picture" });
        }
        g.made += u64::from(makes);
        self.turn(frame, if show { makes } else { 0 });
        Ok(true)
    }

    /// How much of the picture's width the interface takes.
    fn fit(&self, of: &Engines) -> f32 {
        let own = of.over.map_or(of.canvas.picture, |(t, ..)| [t.title.width as u32, t.title.height]);
        (self.pass.wanted)().places(of.canvas.picture, own)[0]
    }

    /// Records which icons of the interface hang on the world, if the player wants to know. Whether [`Pictures::moves`] says it for this frame.
    #[allow(clippy::too_many_arguments)]
    fn icons(&mut self, list: &ID3D12GraphicsCommandList7, of: &Engines, pictures: &Pictures, view: &View, earlier: Option<&View>, reset: bool, inverted: bool) -> bool {
        let fit = self.fit(of);
        let icons = &mut self.generated.icons;
        let there = pictures.over.as_ref().zip(pictures.of.3).filter(|_| world_icons::on() && icons.ready(&self.device));
        let Some((over, (_, format))) = there else {
            icons.anew();
            return false;
        };
        if pictures.moves.get().is_none() {
            match world_icons::moves(&self.device) {
                Ok(moves) => _ = pictures.moves.set(moves),
                Err(why) => note(&mut self.whys, why),
            }
        }
        let Some(moves) = pictures.moves.get() else { return false };
        let to_earlier = generate::single(&view.to(earlier.unwrap_or(view)));
        let look = Look { over, format, fit, to_earlier, inverted, reset };
        // SAFETY: an open list of ours; the pictures are kept with it, and the icons' own stay as long as the window.
        unsafe { icons.record(&self.device, list, &look, moves) }
    }

    /// The frame waits for its time with so many generated pictures.
    fn turn(&mut self, frame: Arc<Frame>, each: u32) {
        let each = if parts::FG_SHOW.on() { each } else { 0 };
        // (Reflex counts the engine's frames: this is where one is handed over.)
        let marked = reflex::present_begin();
        super::super::lead::whole(marked);
        super::super::gaps::whole();
        let made = frame.made;
        self.generated.pace.plan(frame, each, made);
        if let Some([frames, pictures]) = self.generated.pace.left_out(Instant::now()) {
            tracing::info!("frame generation: left out for being late: {frames} frames whole, {pictures} generated pictures");
        }
        if fg_times::wanted() && self.generated.behind_said.is_none_or(|said| said.elapsed() >= Duration::from_secs(10)) {
            self.generated.behind_said = Some(Instant::now());
            if let Some(line) = self.generated.pace.behind_time() {
                tracing::info!("{line}");
            }
        }
        reflex::present_end(marked);
        self.generated.notify_wake();
    }

    /// Drops the shared scratch set and any pre-laid sets not held by waiting frames, when switching to today's raw path.
    fn drop_idle_ready(&mut self) {
        let Generated { scratch, ready, pace, drawn, .. } = &mut self.generated;
        *scratch = None;
        ready.retain(|r| pace.waiting().any(|f| f.uses_ready(r)) || drawn.as_ref().is_some_and(|(f, ..)| f.uses_ready(r)));
    }

    /// Picks the shared working set + a free pre-laid set when [`ready_choice`] asks for them; returns any memory error directly (raw sets take more).
    fn acquire_target(&mut self, of: &Engines, each: u32, ask_ready: Option<([u32; 2], DXGI_FORMAT)>) -> Result<Target, String> {
        if let Some((win_size, win_format)) = ask_ready {
            // (Never keep idle raw sets beside ready ones.)
            let Generated { pictures, pace, drawn, .. } = &mut self.generated;
            pictures.retain(|p| pace.waiting().any(|f| f.uses_pictures(p)) || drawn.as_ref().is_some_and(|(f, ..)| f.uses_pictures(p)));
            let scratch = self.scratch(of, each)?;
            let ready = self.ready_set(of, (win_size, win_format), each)?;
            Ok(Target::Ready(scratch, ready))
        } else {
            self.drop_idle_ready();
            Ok(Target::Raw(self.pictures(of, each)?))
        }
    }

    fn scratch(&mut self, of: &Engines, each: u32) -> Result<Arc<Scratch>, String> {
        let key = (of.size, of.format, each);
        if let Some(scratch) = self.generated.scratch.as_ref().filter(|s| s.of == key) {
            return Ok(scratch.clone());
        }
        let texture = |size, format, flags| generate::texture(&self.device, &generate::plain(size, format, flags));
        let texel = |format| if format == DXGI_FORMAT_R16G16B16A16_FLOAT { 8 } else { 4 };
        let pixels = |[width, height]: [u32; 2]| u64::from(width) * u64::from(height);
        let bytes = pixels(of.size) * texel(of.format) * (1 + u64::from(each));
        let made = Arc::new(Scratch {
            bytes,
            real: texture(of.size, of.format, D3D12_RESOURCE_FLAG_NONE)?,
            generated: (0..each).map(|_| texture(of.size, of.format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)).collect::<Result<_, _>>()?,
            of: key,
        });
        super::FG_BYTES.fetch_add(bytes, Relaxed);
        self.generated.scratch = Some(made.clone());
        Ok(made)
    }

    fn ready_set(&mut self, of: &Engines, (win_size, win_format): ([u32; 2], DXGI_FORMAT), each: u32) -> Result<Arc<ReadySet>, String> {
        let key = (win_size, win_format, each);
        let g = &mut self.generated;
        g.ready.retain(|r| r.of == key);
        g.spare.frame += 1;
        if let Some(last) = g.ready.last().filter(|r| g.spare.idle(r.taken.load(Relaxed))) {
            let (all, mib) = (g.ready.len(), last.bytes >> 20);
            if spare_goes() {
                g.ready.pop();
                g.spare.goes();
                tracing::info!("frame generation: one of {all} frames' ready pictures lay idle and went, {mib} MiB");
            } else if !std::mem::replace(&mut g.spare.said, true) {
                tracing::info!("frame generation: one of {all} frames' ready pictures lies idle with {mib} MiB (XIAOHU_NATIVE_FG_SPARE_BACK=1 gives them back)");
            }
        }
        let waits = |r: &Arc<ReadySet>| g.pace.waiting().any(|f| f.uses_ready(r)) || g.drawn.as_ref().is_some_and(|(f, ..)| f.uses_ready(r));
        if let Some(ready) = g.ready.iter().find(|r| !waits(r)) {
            ready.taken.store(g.spare.frame, Relaxed);
            return Ok(ready.clone());
        }
        let texel = |format| if format == DXGI_FORMAT_R16G16B16A16_FLOAT { 8 } else { 4 };
        let pixels = |[width, height]: [u32; 2]| u64::from(width) * u64::from(height);
        let ready_one = pixels(win_size) * texel(win_format);
        let ready_bytes = ready_one * (1 + u64::from(each));
        let like = super::super::guard::Like { pixels: pixels(of.size), texel: texel(of.format), over: 0, ready: ready_one, dlss: g.by == Some(Generator::Dlss) };
        let taken = g.spare.frame;
        let made = Arc::new(ReadySet::new(&self.device, win_size, win_format, each, ready_bytes, taken)?);
        self.like = Some(like);
        super::super::guard::they_are(like);
        super::FG_BYTES.fetch_add(ready_bytes, Relaxed);
        self.generated.ready.push(made.clone());
        self.generated.spare.made();
        super::super::guard::set_fg_live(true);
        Ok(made)
    }

    /// Lays the interface and panels over the generated pictures and the real one on the engine's queue, into `ready`.
    #[allow(clippy::too_many_arguments)]
    fn lay_ready(
        &mut self,
        list: &ID3D12GraphicsCommandList7,
        flight: usize,
        of: &Engines,
        scratch: &Scratch,
        ready: &ReadySet,
        (white, sharp): (f32, f32),
        (each, makes): (u32, u32),
        all: bool,
    ) -> Result<(), String> {
        if fg_times::wanted() && self.generated.laying.is_none() {
            self.generated.laying = fg_times::Part::new("laying the interface beforehand", &self.device, &self.queue).ok();
        }
        let begun = self.generated.laying.as_mut().and_then(|part| part.begins(list));
        let done = [self.air.done(), self.front.as_ref().map_or(0, |f| f.air.done())];
        let mut sheets = Vec::with_capacity(of.panes.len());
        for pane in of.panes {
            match Sheet::of(&mut self.sheets, &self.device, pane, done, 0) {
                Ok(at) => sheets.push((pane, at)),
                Err(why) => note(&mut self.whys, format!("a panel: {why}")),
            }
        }
        let over = of.over.map(|(t, format, bright)| Part { texture: &t.resource, format: *format, bright: *bright });
        let indices = ready_indices(each, makes, all);
        let scratch_reads: Vec<&ID3D12Resource> = indices.iter().map(|&k| if k < each as usize { &scratch.generated[k] } else { &scratch.real }).collect();
        let home = (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_COMMON);
        let read = (D3D12_BARRIER_SYNC_PIXEL_SHADING, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE);
        // SAFETY: an open list of ours; `scratch` textures are at home (`COMMON`, including after FSR's legacy barriers) and live until it has run.
        unsafe {
            for &tex in &scratch_reads {
                turn(list, tex, home, read);
            }
        }
        let mut result = Ok(());
        for k in indices {
            let generated = k < each as usize;
            let under = if generated { &scratch.generated[k] } else { &scratch.real };
            let laid = Laid { under: Part { texture: under, format: of.format, bright: of.bright }, over, moved: None, white };
            self.pass.sharp = sharp;
            self.pass.skip_dither = false;
            // SAFETY: an open list of ours; `scratch`, `ready`, `of.over` and the panels' sheets live until it has run.
            unsafe {
                target(list, &ready.pictures[k], true);
                if let Err(why) = self.pass.draw(&self.device, list, pass_pair(flight, k), ready.rtvs[k], of.canvas, of.size, ready.of.1, &laid, !generated) {
                    target(list, &ready.pictures[k], false);
                    result = Err(why);
                    break;
                }
                for &(pane, at) in &sheets {
                    if let Err(why) = self.pass.lay(&self.device, list, ready.of.1, pane, at, white) {
                        note(&mut self.whys, format!("a panel: {why}"));
                    }
                }
                target(list, &ready.pictures[k], false);
            }
        }
        // SAFETY: as above; restores every read `scratch` texture to `COMMON` even if `draw` broke early.
        unsafe {
            for &tex in &scratch_reads {
                turn(list, tex, read, home);
            }
        }
        self.pass.sharp = 0.0;
        if let Some(part) = &mut self.generated.laying {
            part.ends(list, begun, self.air.n + 1, self.air.done());
        }
        result
    }

    fn pictures(&mut self, of: &Engines, each: u32) -> Result<Arc<Pictures>, String> {
        let over = of.over.map(|(t, format, _)| ([t.title.width as u32, t.title.height], *format));
        let key = (of.size, of.format, each, over);
        let g = &mut self.generated;
        g.pictures.retain(|p| p.of == key);
        g.spare.frame += 1;
        // (Only the last can be idle: the first that is free is taken. One a frame, and none that waits: that was taken a moment ago. No list has it any more either.)
        if let Some(last) = g.pictures.last().filter(|p| g.spare.idle(p.taken.load(Relaxed))) {
            let (all, mib) = (g.pictures.len(), last.bytes >> 20);
            if spare_goes() {
                g.pictures.pop();
                g.spare.goes();
                tracing::info!("frame generation: one of {all} frames' pictures lay idle and went, {mib} MiB");
            } else if !std::mem::replace(&mut g.spare.said, true) {
                tracing::info!("frame generation: one of {all} frames' pictures lies idle with {mib} MiB (XIAOHU_NATIVE_FG_SPARE_BACK=1 gives them back)");
            }
        }
        // (Of the frames that wait each has its own. What the card still has of one that waits no more is over before it writes there: [`Self::generates`].)
        let waits = |p: &Arc<Pictures>| g.pace.waiting().any(|f| f.uses_pictures(p));
        if let Some(pictures) = g.pictures.iter().find(|p| !waits(p)) {
            pictures.taken.store(g.spare.frame, Relaxed);
            return Ok(pictures.clone());
        }
        let texture = |size, format, flags| generate::texture(&self.device, &generate::plain(size, format, flags));
        let texel = |format| if format == DXGI_FORMAT_R16G16B16A16_FLOAT { 8 } else { 4 };
        let pixels = |[width, height]: [u32; 2]| u64::from(width) * u64::from(height);
        let over_bytes = over.map_or(0, |(size, format)| pixels(size) * texel(format));
        let like = super::super::guard::Like { pixels: pixels(of.size), texel: texel(of.format), over: over_bytes, ready: 0, dlss: g.by == Some(Generator::Dlss) };
        self.like = Some(like);
        super::super::guard::they_are(like);
        let pic_bytes = like.pixels * like.texel * (1 + u64::from(each)) + over_bytes;
        let made = Arc::new(Pictures {
            taken: AtomicU64::new(self.generated.spare.frame),
            bytes: pic_bytes,
            real: texture(of.size, of.format, D3D12_RESOURCE_FLAG_NONE)?,
            generated: (0..each).map(|_| texture(of.size, of.format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS)).collect::<Result<_, _>>()?,
            over: over.map(|(size, format)| texture(size, format, D3D12_RESOURCE_FLAG_NONE)).transpose()?,
            moves: OnceLock::new(),
            until: AtomicU64::new(0),
            of: key,
        });
        super::FG_BYTES.fetch_add(pic_bytes, Relaxed);
        self.generated.pictures.push(made.clone());
        self.generated.spare.made();
        super::super::guard::set_fg_live(true);
        Ok(made)
    }

    /// Draws what is shown next, if that is known and not done.
    fn draws_ahead(&mut self) -> bool {
        let Some((frame, one)) = self.generated.pace.ahead() else { return false };
        // (What was drawn may be of a frame that was left out since.)
        if self.generated.drawn.as_ref().is_some_and(|(of, which, _)| Arc::ptr_eq(of, &frame) && *which == one) {
            return false;
        }
        // (It is tried again when its time comes, and whoever does that says why it fails.)
        let Ok(until) = self.draw(&frame, one) else { return false };
        self.generated.drawn = Some((frame, one, until));
        true
    }

    /// One of a frame's pictures goes to the window.
    fn put(&mut self, frame: &Arc<Frame>, one: One) -> Result<(), String> {
        let until = self.lies_ready(frame, one)?;
        self.speaks_last()?;
        self.chain.as_ref().ok_or("there is no window")?.present(true)?;
        self.went(until, one);
        Ok(())
    }

    /// It lies in the window's next buffer, if not before then now. The signal behind the list that draws it.
    fn lies_ready(&mut self, frame: &Arc<Frame>, one: One) -> Result<u64, String> {
        match self.generated.drawn.take() {
            Some((of, which, until)) if Arc::ptr_eq(&of, frame) && which == one => Ok(until),
            _ => self.draw(frame, one),
        }
    }

    /// The picture was drawn as soon as the one before was shown, and the engine's queue was given lists since. An empty one makes the window's queue the last
    /// again, for who goes by that ([`super::super::present_hook::queue_last`]).
    fn speaks_last(&mut self) -> Result<(), String> {
        if !super::super::present_hook::queue_last() {
            return Ok(());
        }
        let Some(front) = &mut self.front else { return Ok(()) };
        let n = front.air.open(&self.device)?;
        front.air.fly(n, &front.queue)
    }

    /// It went to the window.
    fn went(&mut self, until: u64, one: One) {
        if let Some(Some(even)) = &mut self.generated.even {
            even.given(until);
        }
        frames::given(one != One::Real);
    }

    /// One of a frame's pictures goes into the window's next buffer, with what lies over it. The signal behind the list that does it.
    fn draw(&mut self, frame: &Frame, one: One) -> Result<u64, String> {
        match &frame.held {
            Held::Ready { ready, white, canvas } => self.show_ready(ready, *white, *canvas, frame.made, one),
            Held::Raw { pictures, canvas, bright, over_bright, moved, panes, sharp } => {
                self.draw_raw(pictures, *canvas, *bright, *over_bright, *moved, panes, *sharp, frame.made, one)
            }
        }
    }

    /// Copies one already-laid picture into the window's next buffer on the window's queue, with no draw; falls back to drawing it if the window's size or
    /// format changed since it was made.
    fn show_ready(&mut self, ready: &Arc<ReadySet>, laid_white: f32, canvas: Canvas, made: u64, one: One) -> Result<u64, String> {
        let chain = self.chain.as_ref().ok_or("there is no window")?;
        let front = self.front.as_mut().ok_or("the window has no queue of its own")?;
        let idx = match one {
            One::Generated(i) => i,
            One::Real => ready.of.2 as usize,
        };
        let source = ready.pictures.get(idx).ok_or("no ready picture for this step")?;
        // SAFETY: a plain query.
        let (buffer, view) = chain.targets.get(unsafe { chain.swap.GetCurrentBackBufferIndex() } as usize).ok_or("the window has no buffers for now")?;
        let n = front.air.open(&self.device)?;
        let list = front.air.all[n].list.clone();
        if fg_times::wanted() && self.generated.showing.is_none() {
            self.generated.showing = fg_times::Part::new("one picture's way into the window", &self.device, &front.queue).ok();
        }
        let begun = self.generated.showing.as_mut().and_then(|part| part.begins(&list));
        if can_copy_ready((ready.of.0, ready.of.1), (chain.size, chain.format), canvas.size) {
            // SAFETY: an open list of ours; `source` and `buffer` match in size and format and live until it has run.
            unsafe { copy_into(&list, source, buffer) };
        } else {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| {
                tracing::info!("frame generation: window size or format changed before showing; scaling pre-laid picture on the window's queue");
            });
            // (Window size or format changed between making and showing: scale the already-laid picture into the new buffer.)
            let fallback = Canvas { size: chain.size, at: [0, 0], picture: chain.size };
            let laid = Laid { under: Part { texture: source, format: ready.of.1, bright: laid_white > 0.0 }, over: None, moved: None, white: chain.white };
            let home = (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_LAYOUT_COMMON);
            let read = (D3D12_BARRIER_SYNC_PIXEL_SHADING, D3D12_BARRIER_ACCESS_SHADER_RESOURCE, D3D12_BARRIER_LAYOUT_SHADER_RESOURCE);
            self.pass.sharp = 0.0;
            // (Already drawn once in `lay_ready`: do not dither a second time during the resize fallback.)
            self.pass.skip_dither = true;
            // SAFETY: an open list of ours; `source` (`ready`, kept with the list) is at home (`COMMON`) and `buffer` lives until it has run.
            unsafe {
                turn(&list, source, home, read);
                barrier(&list, buffer, Use::Shown, Use::Target);
                let drawn = self.pass.draw(&self.device, &list, (FRONT_PASS_PAIR + n) as u32, *view, fallback, ready.of.0, chain.format, &laid, false);
                barrier(&list, buffer, Use::Target, Use::Shown);
                turn(&list, source, read, home);
                drawn?;
            }
        }
        let (until, done) = (front.air.n + 1, front.air.done());
        if let Some(part) = &mut self.generated.showing {
            part.ends(&list, begun, until, done);
        }
        let even = self.generated.even.get_or_insert_with(|| Even::new(&self.device, &front.queue).inspect_err(|e| tracing::warn!("frame generation: no times of its pictures: {e}")).ok());
        if let Some(even) = even {
            even.mark(&list, until, done);
        }
        front.air.all[n].keeps.push(Box::new(ready.clone()));
        // (What makes them may not have run yet.)
        self.air.before(&front.queue, made)?;
        front.air.fly(n, &front.queue)?;
        ready.until.store(front.air.n, Relaxed);
        Ok(front.air.n)
    }

    /// Today's way: draws one raw picture with interface and panels directly on the window's queue.
    #[allow(clippy::too_many_arguments)]
    fn draw_raw(&mut self, pictures: &Arc<Pictures>, canvas: Canvas, bright: bool, over_bright: bool, moved: Option<u32>, panes: &[Arc<Pane>], sharp: f32, made: u64, one: One) -> Result<u64, String> {
        let chain = self.chain.as_ref().ok_or("there is no window")?;
        let front = self.front.as_mut().ok_or("the window has no queue of its own")?;
        // SAFETY: a plain query.
        let (buffer, view) = chain.targets.get(unsafe { chain.swap.GetCurrentBackBufferIndex() } as usize).ok_or("the window has no buffers for now")?;
        let texture = match one {
            One::Generated(i) => &pictures.generated[i],
            One::Real => &pictures.real,
        };
        let n = front.air.open(&self.device)?;
        let list = front.air.all[n].list.clone();
        let sheets_done = [self.air.done(), front.air.done()];
        if fg_times::wanted() && self.generated.showing.is_none() {
            self.generated.showing = fg_times::Part::new("one picture's way into the window", &self.device, &front.queue).ok();
        }
        let begun = self.generated.showing.as_mut().and_then(|part| part.begins(&list));
        let over = pictures.over.as_ref().zip(pictures.of.3).map(|(t, (_, format))| Part { texture: t, format, bright: over_bright });
        let has_moved = moved.is_some() && pictures.moves.get().is_some();
        let moved = match one {
            One::Generated(i) => moved.zip(pictures.moves.get()).map(|(each, moves)| Moved { moves, way_back: world_icons::way_back(i, each) }),
            One::Real => None,
        };
        let laid = Laid { under: Part { texture, format: pictures.of.1, bright }, over, moved, white: chain.white };
        // SAFETY: an open list of ours; the buffer, our pictures (kept with the list) and the panels' sheets live until it has run.
        unsafe {
            barrier(&list, buffer, Use::Shown, Use::Target);
            self.pass.sharp = sharp;
            // (Generated pictures with moved world icons fall back to non-deband shaders; skip on the real picture too so frames do not alternate.)
            self.pass.skip_dither = has_moved;
            self.pass.draw(&self.device, &list, (FRONT_PASS_PAIR + n) as u32, *view, canvas, pictures.of.0, chain.format, &laid, true)?;
            for pane in panes {
                let sheet = Sheet::of(&mut self.sheets, &self.device, pane, sheets_done, 1);
                if let Err(why) = sheet.and_then(|at| self.pass.lay(&self.device, &list, chain.format, pane, at, chain.white)) {
                    note(&mut self.whys, format!("a panel: {why}"));
                }
            }
            if let One::Generated(i) = one {
                // (Nothing, unless a test run writes them down.)
                world_icons::seen::made(&self.device, &list, pictures.over.as_ref(), buffer, i);
            }
            barrier(&list, buffer, Use::Target, Use::Shown);
        }
        let (until, done) = (front.air.n + 1, front.air.done());
        if let Some(part) = &mut self.generated.showing {
            part.ends(&list, begun, until, done);
        }
        let even = self.generated.even.get_or_insert_with(|| Even::new(&self.device, &front.queue).inspect_err(|e| tracing::warn!("frame generation: no times of its pictures: {e}")).ok());
        if let Some(even) = even {
            even.mark(&list, until, done);
        }
        front.air.all[n].keeps.push(Box::new(pictures.clone()));
        // (What makes them may not have run yet.)
        let flown = self.air.before(&front.queue, made).and_then(|()| front.air.fly(n, &front.queue));
        if let Err(why) = flown {
            self.sheets.iter_mut().filter(|s| s.until[1] == u64::MAX).for_each(|s| s.until[1] = front.air.n);
            return Err(why);
        }
        pictures.until.store(front.air.n, Relaxed);
        self.sheets.iter_mut().filter(|s| s.until[1] == u64::MAX).for_each(|s| s.until[1] = front.air.n);
        Ok(front.air.n)
    }
}

#[cfg(test)]
#[test]
fn our_pictures_go_when_intels_takes_over_and_with_no_other() {
    let Some(gpu) = super::super::testgpu::Gpu::get() else { return };
    let (size, format) = ([64, 32], DXGI_FORMAT_R8G8B8A8_UNORM);
    let texture = || generate::texture(&gpu.device, &generate::plain(size, format, D3D12_RESOURCE_FLAG_NONE)).unwrap();
    let pictures = || Arc::new(Pictures { taken: AtomicU64::new(0), bytes: 0, real: texture(), generated: vec![texture()], over: None, moves: OnceLock::new(), until: AtomicU64::new(0), of: (size, format, 1, None) });
    let mut g = Generated::default();
    assert!(g.is_by(Generator::Dlss) && !g.is_by(Generator::Dlss));
    let waits = pictures();
    g.pictures = vec![waits.clone(), pictures()];
    g.failures = 3;
    // Of the same size and number: the next one makes its own in them.
    assert!(g.is_by(Generator::Fsr) && g.is_by(Generator::Mvfg));
    assert_eq!((g.pictures.len(), g.failures), (2, 0));
    assert!(g.is_by(Generator::Xess) && g.pictures.is_empty());
    assert_eq!(Arc::strong_count(&waits), 1, "a frame that waits has its own");
    assert!(!g.is_by(Generator::Xess) && g.is_by(Generator::Dlss));
}

#[cfg(test)]
#[test]
fn the_engines_queue_waits_for_no_more_than_the_pictures_it_writes() {
    // As ever: for all the window's queue was given, or nothing where it was given nothing.
    assert_eq!([awaited(false, 3, 9, 9), awaited(false, 0, 0, 0)], [9, 0]);
    // For these pictures alone; not where the card is through with them, or nobody ever read them.
    assert_eq!([awaited(true, 7, 9, 6), awaited(true, 7, 9, 7), awaited(true, 0, 9, 2)], [7, 0, 0]);
    // Never for a signal nobody gave yet.
    assert_eq!(awaited(true, 12, 9, 6), 9);
}

#[cfg(test)]
#[test]
fn pictures_nobody_takes_go_and_stay_longer_once_they_were_missed() {
    let mut spare = Spare { frame: SPARE_FOR, ..Spare::default() };
    assert!(!spare.idle(0) && !spare.idle(SPARE_FOR));
    spare.frame += 1;
    assert!(spare.idle(0) && !spare.idle(1));
    // The first sets are no comeback.
    spare.made();
    assert_eq!(spare.soon, 0);
    // Missed soon after: four times as long, then sixteen, and no more than that.
    for (times, long) in [(1, 4), (2, 16), (2, 16)] {
        spare.goes();
        spare.frame += SOON_AGAIN - 1;
        spare.made();
        assert_eq!(spare.soon, times);
        let now = spare.frame;
        spare.frame += SPARE_FOR * long;
        assert!(!spare.idle(now));
        spare.frame += 1;
        assert!(spare.idle(now));
    }
    // Several made in a row are one comeback; and a late one begins anew.
    spare.made();
    assert_eq!(spare.soon, 2);
    spare.goes();
    spare.frame += SOON_AGAIN;
    spare.made();
    assert_eq!(spare.soon, 0);
}

#[cfg(test)]
#[test]
fn ready_mode_parses_off_high_and_plain() {
    assert_eq!(parse_ready_mode(None), Some(ReadyMode::Off));
    assert_eq!(parse_ready_mode(Some("")), Some(ReadyMode::Off));
    assert_eq!(parse_ready_mode(Some("0")), Some(ReadyMode::Off));
    assert_eq!(parse_ready_mode(Some("1")), Some(ReadyMode::High));
    assert_eq!(parse_ready_mode(Some("high")), Some(ReadyMode::High));
    assert_eq!(parse_ready_mode(Some("plain")), Some(ReadyMode::Plain));
    assert_eq!(parse_ready_mode(Some(" \"NORMAL\" ")), Some(ReadyMode::Plain));
    assert_eq!(parse_ready_mode(Some("other")), None);
    if std::env::var_os("XIAOHU_NATIVE_FG_READY").is_none() {
        assert_eq!(ready_mode(), ReadyMode::Off);
    }
}

#[cfg(test)]
#[test]
fn which_way_is_taken_when() {
    let sdr = ([2560, 1440], DXGI_FORMAT_R8G8B8A8_UNORM);
    let hdr = ([2560, 1440], DXGI_FORMAT_R10G10B10A2_UNORM);
    let wide = ([3440, 1440], DXGI_FORMAT_R8G8B8A8_UNORM);
    // Switch off, disabled after failure, world icons on, test marks on, no window, or mismatched size: today's way.
    assert!(ready_choice(ReadyMode::Off, false, false, false, Some(sdr), sdr.0).is_err());
    assert!(ready_choice(ReadyMode::High, true, false, false, Some(sdr), sdr.0).is_err());
    assert!(ready_choice(ReadyMode::High, false, true, false, Some(sdr), sdr.0).is_err());
    assert!(ready_choice(ReadyMode::High, false, false, true, Some(sdr), sdr.0).is_err());
    assert!(ready_choice(ReadyMode::High, false, false, false, None, sdr.0).is_err());
    assert!(ready_choice(ReadyMode::High, false, false, false, Some(wide), sdr.0).is_err());
    // Switch on (high or plain) and window matches canvas: pre-laid way, SDR, HDR, and 21:9 alike.
    assert_eq!(ready_choice(ReadyMode::High, false, false, false, Some(sdr), sdr.0), Ok(sdr));
    assert_eq!(ready_choice(ReadyMode::Plain, false, false, false, Some(hdr), hdr.0), Ok(hdr));
    assert_eq!(ready_choice(ReadyMode::High, false, false, false, Some(wide), wide.0), Ok(wide));
    // Copy only when size, format, and canvas still match at showing time.
    assert!(can_copy_ready(sdr, sdr, sdr.0));
    assert!(can_copy_ready(hdr, hdr, hdr.0));
    assert!(!can_copy_ready(sdr, hdr, sdr.0));
    assert!(!can_copy_ready(sdr, wide, sdr.0));
    assert!(!can_copy_ready(sdr, sdr, wide.0));
}

#[cfg(test)]
#[test]
fn pass_pair_slots_stay_apart_for_all_lists_and_both_queues() {
    let mut seen = std::collections::BTreeSet::new();
    for flight in 0..IN_THE_AIR {
        for picture in 0..=generate::MOST as usize {
            let pair = pass_pair(flight, picture) as usize;
            assert!(pair < FRONT_PASS_PAIR && seen.insert(pair), "engine slot {pair}");
        }
        let front_pair = FRONT_PASS_PAIR + flight;
        assert!(front_pair < FRONT_PLAIN_PASS_PAIR && seen.insert(front_pair), "window slot {front_pair}");
        let plain_pair = FRONT_PLAIN_PASS_PAIR + flight;
        assert!(plain_pair < PASS_PAIRS && seen.insert(plain_pair), "window plain slot {plain_pair}");
    }
    assert_eq!(seen.len(), PASS_PAIRS);
    // Ready indices: only real on reset/error, generated then real otherwise (capped to `each`).
    assert_eq!(ready_indices(1, 1, true), vec![0, 1]);
    assert_eq!(ready_indices(2, 2, true), vec![0, 1, 2]);
    assert_eq!(ready_indices(3, 1, true), vec![0, 3]);
    assert_eq!(ready_indices(2, 2, false), vec![2]);
    // Panel sheets are free only once both queues are past their last read.
    assert!(Sheet::is_free([4, 7], [4, 7]) && !Sheet::is_free([5, 7], [4, 7]) && !Sheet::is_free([4, u64::MAX], [4, 99]));
}

#[cfg(test)]
#[test]
fn fine_sleep_math_handles_tail_bounds_and_due_time() {
    let us = Duration::from_micros;
    let last = us(300);
    assert_eq!(due_100ns(Duration::ZERO), None);
    assert_eq!(due_100ns(Duration::from_nanos(99)), None);
    assert_eq!(due_100ns(Duration::from_nanos(100)), Some(-1));
    assert_eq!(due_100ns(us(1050)), Some(-10_500));
    assert_eq!(due_100ns(Duration::MAX), None);
    assert_eq!(wait_timeout_ms(Duration::ZERO), 20);
    assert_eq!(wait_timeout_ms(Duration::from_millis(16)), 36);
    assert_eq!(wait_timeout_ms(Duration::MAX), u32::MAX);
    // High-resolution timer leaves a 500 us tail (matching `lead_depth.rs`) and skips sleeps below 50 us.
    assert_eq!(FINE_TAIL, us(500));
    assert_eq!(fine_sleep_time(Duration::ZERO, true, last), None);
    assert_eq!(fine_sleep_time(us(500), true, last), None);
    assert_eq!(fine_sleep_time(us(549), true, last), None);
    assert_eq!(fine_sleep_time(us(550), true, last), Some(us(50)));
    assert_eq!(fine_sleep_time(AWAKE, true, last), Some(us(700)));
    // `Next::At` never waits longer than `left - AWAKE` (or `FINE_MAX_WAIT`) and skips waits below 50 us.
    assert_eq!(fine_at_wait(Duration::ZERO), None);
    assert_eq!(fine_at_wait(AWAKE), None);
    assert_eq!(fine_at_wait(AWAKE + us(49)), None);
    assert_eq!(fine_at_wait(AWAKE + us(50)), Some(us(50)));
    assert_eq!(fine_at_wait(us(7_600)), Some(us(6_400)));
    assert_eq!(fine_at_wait(Duration::from_millis(50)), Some(FINE_MAX_WAIT));
    for left in [0, 500, 1_200, 1_249, 1_250, 2_000, 7_600, 16_000, 17_200, 50_000].into_iter().map(us) {
        if let Some(wait) = fine_at_wait(left) {
            assert!(wait >= FINE_MIN && wait <= FINE_MAX_WAIT && wait <= left - AWAKE, "left={left:?} wait={wait:?}");
        }
    }
    // Fallback leaves `last` (300 us) and skips zero-length sleeps.
    assert_eq!(fine_sleep_time(Duration::ZERO, false, last), None);
    assert_eq!(fine_sleep_time(us(300), false, last), None);
    assert_eq!(fine_sleep_time(us(301), false, last), Some(us(1)));
    assert_eq!(fine_sleep_time(AWAKE, false, last), Some(us(900)));
}

#[cfg(test)]
#[test]
fn fine_timer_wakes_promptly_and_on_event() {
    let Some(timer) = FineTimer::new() else { return };
    let began = Instant::now();
    assert!(timer.sleep(Duration::from_millis(2)));
    let took = began.elapsed();
    assert!(took >= Duration::from_millis(1) && took < Duration::from_millis(500), "timer slept {took:?}");
    // SAFETY: plain auto-reset event created and closed in this test.
    let event = unsafe { CreateEventW(None, false, false, None) }.expect("event");
    // SAFETY: live event handle.
    let _ = unsafe { SetEvent(event) };
    let began = Instant::now();
    assert!(timer.wait_or_event(event, None, Duration::from_secs(5)));
    assert!(began.elapsed() < Duration::from_millis(500), "event did not wake wait_or_event promptly");
    // `event` is now reset; `wait_or_event` must still wake promptly on `wake`.
    let wake = WakeEvent::new().expect("wake event");
    wake.notify();
    wake.clear();
    wake.notify();
    let began = Instant::now();
    assert!(timer.wait_or_event(event, Some(wake.handle()), Duration::from_secs(5)));
    assert!(began.elapsed() < Duration::from_millis(500), "wake did not wake wait_or_event promptly");
    // SAFETY: live event handle owned by this test.
    let _ = unsafe { CloseHandle(event) };
}
