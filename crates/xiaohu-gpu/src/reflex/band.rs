//! `XIAOHU_FG_REFLEX_OOB` (off by default): frame generation's presents told
//! to the driver in the form NVIDIA writes down for a frame generator that
//! makes the presents itself.
//!
//! With even pacing the title's present call only hands its pictures to the
//! pacer, whose presents carried no markers. The driver then counts every
//! picture as a frame, finds each to need more of the processor than of the
//! card, and holds no game tick back.
//!
//! The rules (Vulkan's `VK_NV_low_latency2`, "Frame Attribution"; none are
//! written for D3D12, whose calls are the same ones under other names):
//!
//! - The application's `PresentStart` / `PresentEnd` stay where its own
//!   present call was: on the title's thread, right behind the end of the
//!   submission, with nothing between them ([`Presentation::leave_present`]).
//! - Each present of the generator stands in a pair of out-of-band present
//!   markers ([`pair`]), sent for the queue that is presented from. Several
//!   pairs may carry one number, and all of a frame's do: its generated
//!   pictures are made by its work and shown because of it, so they are its
//!   own, not the frame's before it.
//! - What is submitted belongs to the frame whose *present* comes next, or,
//!   once any queue was told to be out of band, to the frame whose
//!   `PresentEnd` comes next. Only the second fits a pacer: its present of
//!   the title's own picture lies in the middle of the next frame's
//!   submission. The graphics queue cannot be the one told, for all its work
//!   would then be left out. With a present queue of our own
//!   (`crate::presentq`) that queue is told; without one the value `2` makes
//!   a queue that never runs anything, only to be told.
//!
//! A driver without the calls (before release 520), or one that refuses one
//! of them, leaves everything as it is without the switch.

use std::sync::Once;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_COMMAND_QUEUE_DESC, ID3D12CommandQueue, ID3D12Device,
};

use super::*;

/// `NvAPI_D3D12_SetAsyncFrameMarker` and
/// `NvAPI_D3D12_NotifyOutOfBandCommandQueue`, by their numbers in NVIDIA's
/// `nvapi_interface.h`.
const SET_ASYNC_FRAME_MARKER: u32 = 0x13C9_8F73;
const NOTIFY_OUT_OF_BAND_QUEUE: u32 = 0x03D6_E8CB;

/// `NV_OUT_OF_BAND_CQ_TYPE`: a queue presented from.
const OUT_OF_BAND_PRESENT: u32 = 1;

/// `NV_ASYNC_FRAME_MARKER_PARAMS_V1`.
#[repr(C)]
struct AsyncMarker {
    version: u32,
    frame: u64,
    kind: u32,
    present_frame: u64,
    vendor_internal: u8,
    reserved: [u8; 55],
}

const _: () = {
    assert!(size_of::<AsyncMarker>() == 88);
    assert!(offset_of!(AsyncMarker, frame) == 8);
    assert!(offset_of!(AsyncMarker, kind) == 16);
    assert!(offset_of!(AsyncMarker, present_frame) == 24);
    assert!(offset_of!(AsyncMarker, vendor_internal) == 32);
};

/// The two calls, both there.
#[derive(Clone, Copy)]
pub(super) struct Calls {
    marker: unsafe extern "C" fn(*mut c_void, *mut AsyncMarker) -> i32,
    notify: unsafe extern "C" fn(*mut c_void, u32) -> i32,
}

impl Calls {
    /// Looked for only where the switch asks.
    pub(super) fn find(find: impl Fn(u32, &str) -> Result<*mut c_void, String>) -> Option<Self> {
        if asked() == Asked::Off {
            return None;
        }
        let both = find(SET_ASYNC_FRAME_MARKER, "NvAPI_D3D12_SetAsyncFrameMarker")
            .and_then(|marker| Ok((marker, find(NOTIFY_OUT_OF_BAND_QUEUE, "NvAPI_D3D12_NotifyOutOfBandCommandQueue")?)));
        match both {
            // SAFETY: NVAPI's functions of those numbers, not null, with
            // their signatures from NVAPI's header.
            Ok((marker, notify)) => Some(unsafe {
                Self {
                    marker: std::mem::transmute::<
                        *mut c_void,
                        unsafe extern "C" fn(*mut c_void, *mut AsyncMarker) -> i32,
                    >(marker),
                    notify: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, u32) -> i32>(notify),
                }
            }),
            Err(why) => {
                tracing::warn!("Reflex: no out-of-band markers (XIAOHU_FG_REFLEX_OOB): {why}");
                None
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    Off,
    /// The markers, and the present queue told if there is one.
    Markers,
    /// The same, and without a present queue an idle queue told.
    Queue,
}

fn parse(value: Option<&str>) -> Asked {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => Asked::Markers,
        Some("2" | "queue") => Asked::Queue,
        _ => Asked::Off,
    }
}

fn asked() -> Asked {
    static ASKED: OnceLock<Asked> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let asked = parse(env_var("VICTORY_FG_REFLEX_OOB", "XIAOHU_FG_REFLEX_OOB").as_deref());
        if asked != Asked::Off {
            tracing::info!(?asked, "Reflex: out-of-band markers around frame generation's presents (XIAOHU_FG_REFLEX_OOB)");
        }
        asked
    })
}

/// The driver refused a call: the form is given up for the run, as half of
/// it says less than none.
static REFUSED_ONCE: AtomicBool = AtomicBool::new(false);
/// A present's pair was taken by the driver. Only then is a queue told, for
/// that cannot be taken back: with a queue told and the markers refused after
/// it, no frame of the pacer's would ever end.
static ACCEPTED: AtomicBool = AtomicBool::new(false);
/// Since the last line: frames left to the pacer, and its marked presents.
static LEFT: AtomicU64 = AtomicU64::new(0);
static PAIRS: AtomicU64 = AtomicU64::new(0);

/// Whether the frame at the title's present is to be left to the pacer in
/// this form. The driver is told of the queue at the first frame behind an
/// accepted pair. The title's thread, once a frame.
pub(crate) fn on() -> bool {
    if asked() == Asked::Off || REFUSED_ONCE.load(Relaxed) {
        return false;
    }
    let Some(calls) = API.get().and_then(|api| api.as_ref().ok()).and_then(|api| api.band) else { return false };
    if ACCEPTED.load(Relaxed) {
        static TOLD: Once = Once::new();
        TOLD.call_once(|| tell_queue(calls));
    }
    !REFUSED_ONCE.load(Relaxed)
}

/// An unused queue. Its one purpose is that some queue is out of band.
fn idle_queue(device: &ID3D12Device) -> windows::core::Result<ID3D12CommandQueue> {
    // SAFETY: plain object creation on the live host device.
    unsafe {
        device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            ..Default::default()
        })
    }
}

fn tell_queue(calls: Calls) {
    let Some(host) = crate::host::host() else { return };
    // SAFETY: a live queue of the host device and a type of the header's.
    let tell = |queue: &ID3D12CommandQueue| unsafe { (calls.notify)(queue.as_raw(), OUT_OF_BAND_PRESENT) };
    let (which, status) = if let Some(queue) = host.own_present_queue() {
        ("the present queue", tell(queue))
    } else if asked() == Asked::Queue {
        match idle_queue(&host.device) {
            Ok(queue) => {
                let status = tell(&queue);
                // The driver may keep the pointer: it lives as the process.
                std::mem::forget(queue);
                ("an idle queue", status)
            }
            Err(error) => {
                tracing::warn!(%error, "Reflex: no idle queue to tell as out of band; the markers go without it");
                return;
            }
        }
    } else {
        tracing::info!("Reflex: no queue told as out of band (XIAOHU_FG_REFLEX_OOB=2 makes one)");
        return;
    };
    if status == 0 {
        tracing::info!(which, "Reflex: a queue told as out of band");
    } else {
        refused(status, "NvAPI_D3D12_NotifyOutOfBandCommandQueue");
    }
}

fn refused(status: i32, call: &str) {
    REFUSED.fetch_add(1, Relaxed);
    if !REFUSED_ONCE.swap(true, Relaxed) {
        tracing::warn!(status, "Reflex: {call} was refused; frame generation's presents go without markers from here on");
    }
}

/// An out-of-band marker, for the queue the window is presented from.
/// Called by [`super::mark`], with the mode held.
pub(super) fn mark(api: &Api, frame: u64, kind: Kind) {
    let (Some(calls), Some(host)) = (api.band, crate::host::host()) else { return };
    let mut marker = AsyncMarker {
        version: version::<AsyncMarker>(),
        frame,
        kind: kind as u32,
        present_frame: 0,
        vendor_internal: 0,
        reserved: [0; 55],
    };
    // SAFETY: the swap chain's queue, which lives as long as the process,
    // and a structure of the version it names.
    let status = unsafe { (calls.marker)(host.swap_chain_queue().as_raw(), &mut marker) };
    if status != 0 {
        refused(status, "NvAPI_D3D12_SetAsyncFrameMarker");
    } else if kind == Kind::OutOfBandPresentEnd {
        PAIRS.fetch_add(1, Relaxed);
        if !REFUSED_ONCE.load(Relaxed) {
            ACCEPTED.store(true, Relaxed);
        }
    }
}

/// One present, by the pacer or a catch-up, of a picture of frame `number`
/// ([`Presentation::leave_present`]). Any number of them; none for 0.
pub(crate) fn pair(number: u64) -> Option<Presentation<'static>> {
    Presentation::out_of_band(&SUBMITTING, &super::mark, number)
}

impl<'a> Presentation<'a> {
    fn out_of_band(state: &'a State, marker: &'a dyn Fn(u64, Kind), frame: u64) -> Option<Self> {
        let mut present = Self::handed_on(state, marker, frame)?;
        present.out_of_band = true;
        Some(present)
    }

    /// The title's present call makes no present: its pictures are the
    /// pacer's to show. Ends the submission and sends the frame's present
    /// markers here all the same, and returns the number for [`pair`]; 0:
    /// none was sent. Has to come before the pacer can see the pictures.
    pub(crate) fn leave_present(&mut self) -> u64 {
        self.submitted();
        let frame = self.pin();
        if frame != 0 {
            (self.marker)(frame, Kind::PresentStart);
            (self.marker)(frame, Kind::PresentEnd);
            LEFT.fetch_add(1, Relaxed);
        }
        self.clear();
        frame
    }
}

/// The log's line, behind the one of the sleeps.
pub(super) fn line() {
    if asked() == Asked::Off {
        return;
    }
    let (left, pairs) = (LEFT.swap(0, Relaxed), PAIRS.swap(0, Relaxed));
    if left != 0 || pairs != 0 {
        tracing::info!(
            "  Reflex out of band: {left} frames left to the pacer since the last line, {pairs} presents marked for them{}",
            if REFUSED_ONCE.load(Relaxed) { "; refused by the driver, off now" } else { "" },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Event {
        Mark(u64, Kind),
        Shown(u64),
    }
    use Event::{Mark, Shown};

    /// One frame of a tick, taken for its present.
    fn frame<'a>(state: &'a State, mark: &'a dyn Fn(u64, Kind)) -> Presentation<'a> {
        {
            let mut frames = state.lock();
            let tick = frames.begin_tick();
            frames.post(tick);
            frames.begin_submission();
        }
        Presentation::begin(state, mark)
    }

    fn show(state: &State, mark: &dyn Fn(u64, Kind), events: &RefCell<Vec<Event>>, number: u64) {
        let mut pair = Presentation::out_of_band(state, mark, number);
        present(pair.as_mut(), || events.borrow_mut().push(Shown(number)));
    }

    fn active() -> State {
        State::new(Submitting { active: true, ..Default::default() })
    }

    #[test]
    fn every_picture_of_a_frame_stands_in_a_pair_with_the_frames_number() {
        // 2x, 3x and 4x: the generated pictures, then the title's own.
        for pictures in [2, 3, 4] {
            let state = active();
            let events = RefCell::new(Vec::new());
            let mark = |frame, kind| events.borrow_mut().push(Mark(frame, kind));
            let mut title = frame(&state, &mark);
            let number = title.leave_present();
            assert_eq!(number, 1);
            assert_eq!(
                events.take(),
                [
                    Mark(1, Kind::SubmitStart),
                    Mark(1, Kind::SubmitEnd),
                    Mark(1, Kind::PresentStart),
                    Mark(1, Kind::PresentEnd)
                ],
                "all of the title's own before the pacer has the pictures"
            );
            title.submitted();
            drop(title);
            assert!(events.borrow().is_empty(), "nothing is marked twice: {events:?}");
            // The title is in the next frame while the pacer shows this one.
            let next = frame(&state, &mark);
            for _ in 0..pictures {
                show(&state, &mark, &events, number);
                assert_eq!(
                    events.take(),
                    [
                        Mark(1, Kind::OutOfBandPresentStart),
                        Shown(1),
                        Mark(1, Kind::OutOfBandPresentEnd)
                    ]
                );
            }
            assert_eq!(state.lock().presenting, next.frame, "the frame in hand is left alone");
            assert_eq!(state.lock().users, 0);
        }
    }

    #[test]
    fn a_catch_up_and_a_plain_present_keep_the_numbers_rising() {
        // Frame 1's own picture still waits when frame 2 steps aside (the
        // menu, a resize, generation off): the older one is shown first, then
        // the title's present is made and marked as without generation.
        let state = active();
        let events = RefCell::new(Vec::new());
        let mark = |frame, kind| events.borrow_mut().push(Mark(frame, kind));
        let waiting = frame(&state, &mark).leave_present();
        let mut title = frame(&state, &mark);
        events.take();
        show(&state, &mark, &events, waiting);
        title.submitted();
        title.present(|| events.borrow_mut().push(Shown(2)));
        assert_eq!(
            events.take(),
            [
                Mark(1, Kind::OutOfBandPresentStart),
                Shown(1),
                Mark(1, Kind::OutOfBandPresentEnd),
                Mark(2, Kind::SubmitStart),
                Mark(2, Kind::SubmitEnd),
                Mark(2, Kind::PresentStart),
                Shown(2),
                Mark(2, Kind::PresentEnd)
            ]
        );
    }

    #[test]
    fn a_pair_is_never_cut_by_a_change_of_the_mode() {
        let state = active();
        let events = RefCell::new(Vec::new());
        let mark = |frame, kind| events.borrow_mut().push(Mark(frame, kind));
        let number = frame(&state, &mark).leave_present();
        events.take();
        let mut pair = Presentation::out_of_band(&state, &mark, number).expect("a number");
        pair.present(|| assert_eq!(state.reset(), None, "not inside a pair"));
        assert_eq!(events.take().len(), 2);
        // Off between the title's present and the pacer's: shown, unmarked.
        assert!(state.reset().is_some());
        show(&state, &mark, &events, number);
        assert_eq!(events.take(), [Shown(number)]);
    }

    #[test]
    fn a_frame_without_a_number_leaves_none() {
        let state = active();
        let events = RefCell::new(Vec::new());
        let mark = |frame, kind| events.borrow_mut().push(Mark(frame, kind));
        // A loading frame: no tick made it.
        assert_eq!(Presentation::begin(&state, &mark).leave_present(), 0);
        show(&state, &mark, &events, 0);
        assert_eq!(events.take(), [Shown(0)]);
    }

    #[test]
    fn the_switch_is_off_unless_asked() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("3")] {
            assert_eq!(parse(off), Asked::Off, "{off:?}");
        }
        assert_eq!(parse(Some(" 1 ")), Asked::Markers);
        assert_eq!(parse(Some("ON")), Asked::Markers);
        assert_eq!(parse(Some("2")), Asked::Queue);
        assert_eq!(parse(Some("queue")), Asked::Queue);
        assert_eq!(version::<AsyncMarker>(), 0x0001_0058);
        assert_eq!((Kind::OutOfBandPresentStart as u32, Kind::OutOfBandPresentEnd as u32), (11, 12));
    }
}
