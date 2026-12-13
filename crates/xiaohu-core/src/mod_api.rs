//! Stable ABI event payloads shared by the presenter, input and audio backends.
use std::ffi::c_void;
use std::sync::{LazyLock, OnceLock};
use std::time::Instant;

pub static ENABLED: LazyLock<bool> =
    LazyLock::new(|| std::env::var("XIAOHU_MOD_HOST_API").as_deref() == Ok("1"));
pub fn timestamp_ns() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

#[repr(C)]
pub struct Present {
    pub device: *mut c_void,
    pub queue: *mut c_void,
    pub back_buffer: *mut c_void,
    pub command_list: *mut c_void,
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub buffer_index: u32,
    pub frame: u64,
    pub timestamp_ns: u64,
}
#[repr(C)]
pub struct PresentV2 {
    pub size: u32,
    pub frame: Present,
    pub color_space: u32,
}
pub type PresentV2Fn = extern "C" fn(*const PresentV2);
pub static PRESENT_V2: Subscribers<PresentV2Fn> = Subscribers::new();
pub type ViewPose = [f32; 13];
pub fn valid_view_pose(p: &ViewPose) -> bool {
    p.iter().all(|x| x.is_finite())
        && (1.0..179.0).contains(&p[12])
        && (0..3).all(|i| {
            (0..3).all(|j| {
                let dot: f32 = (0..3).map(|k| p[i * 3 + k] * p[j * 3 + k]).sum();
                (dot - if i == j { 1.0 } else { 0.0 }).abs() < 0.002
            })
        })
        && (p[0] * (p[4] * p[8] - p[5] * p[7])
            + p[1] * (p[5] * p[6] - p[3] * p[8])
            + p[2] * (p[3] * p[7] - p[4] * p[6]))
            > 0.998
}

/// Set only after the optional title publisher has been installed successfully.
pub static TITLE_CAMERA: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

thread_local! {
    static WITHOUT_UI: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub extern "C" fn present_without_title_ui() { WITHOUT_UI.set(true); }

pub type PreViewFn = extern "C" fn(u64, *mut ViewPose) -> i32;
pub static PRE_VIEW: Subscribers<PreViewFn> = Subscribers::new();
// Installed by the title owner. Zero revokes both the edit and its temporal history.
pub static VIEW_EPOCH: OnceLock<extern "C" fn() -> u64> = OnceLock::new();

pub type UpdateFn = extern "C" fn(u64, u32, u64);
pub static GAME_UPDATE: Subscribers<UpdateFn> = Subscribers::new();

pub fn begin_game_update() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    GAME_UPDATE.dispatch(id, 1, timestamp_ns());
    id
}
pub fn end_game_update(id: u64) {
    GAME_UPDATE.dispatch(id, 2, timestamp_ns());
}

pub type RetiredFn = extern "C" fn(u64, i32);
pub static RETIRED: Subscribers<RetiredFn> = Subscribers::new();

#[repr(C)]
pub struct Input {
    pub kind: u32,
    pub message: u32,
    pub hwnd: usize,
    pub wparam: usize,
    pub lparam: isize,
    pub pad: *const c_void,
}
#[repr(C)]
pub struct Audio {
    pub samples: *const c_void,
    pub frames: u32,
    pub rate: u32,
    pub channels: u16,
    pub block_align: u16,
    pub bits: u16,
    pub format: u16,
    pub timestamp_ns: u64,
}

mod guard;
pub use guard::{
    PRESENT_REGISTRATION, in_mod_callback, Subscribers, mod_clock_command, report_mod_callback_panic, reset_mod_clock, set_mod_clock, set_mod_clock_from,
};
pub type PresentFn = extern "C" fn(*const Present);
pub type InputFn = extern "C" fn(*const Input) -> i32;
pub type AudioFn = extern "C" fn(*const Audio);
pub static PRESENT: Subscribers<PresentFn> = Subscribers::new();
pub static INPUT: Subscribers<InputFn> = Subscribers::new();
pub static AUDIO: Subscribers<AudioFn> = Subscribers::new();

pub type SubmittedFn = extern "C" fn(u64, *mut c_void);
pub static SUBMITTED: Subscribers<SubmittedFn> = Subscribers::new();

// Public Win64 layout must agree with include/xiaohu_mod_api.h.
#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<Present>() == 64 && std::mem::offset_of!(Present, timestamp_ns) == 56);
    assert!(size_of::<Audio>() == 32 && std::mem::offset_of!(Audio, timestamp_ns) == 24);
    assert!(size_of::<Input>() == 40 && std::mem::offset_of!(Input, pad) == 32);
};

#[cfg(test)]
mod tests {
    use super::Subscribers;

    #[test]
    fn update_orders_and_pairs_nested_calls() {
        use std::sync::Mutex;
        static EVENTS: Mutex<Vec<(u64, u32, u64)>> = Mutex::new(Vec::new());
        extern "C" fn observe(id: u64, phase: u32, time: u64) {
            EVENTS.lock().unwrap().push((id, phase, time));
        }
        super::GAME_UPDATE.insert(observe, None);
        let outer = super::begin_game_update();
        let inner = super::begin_game_update();
        super::end_game_update(inner);
        super::end_game_update(outer);
        assert_eq!(super::GAME_UPDATE.unregister(observe as super::UpdateFn as usize), 1);
        let events = EVENTS.lock().unwrap();
        assert!(inner > outer);
        assert_eq!(events.iter().map(|&(id, phase, _)| (id, phase)).collect::<Vec<_>>(),
                   [(outer, 1), (inner, 1), (inner, 2), (outer, 2)]);
        assert!(events.windows(2).all(|w| w[0].2 <= w[1].2));
    }

    #[test]
    fn concurrent_subscribers_are_published_once_and_stop_at_capacity() {
        let subscribers = Subscribers::new();
        assert_eq!(Subscribers::<super::InputFn>::new().register(None), 0);
        std::thread::scope(|scope| {
            for id in 0..16 {
                let registry = &subscribers;
                scope.spawn(move || assert_eq!(registry.insert(id, None), 1));
            }
        });
        let mut received: Vec<_> = subscribers.entries().iter().map(|s| s.callback).collect();
        received.sort_unstable();
        assert_eq!(received, (0..16).collect::<Vec<_>>());
        assert_eq!(subscribers.insert(17, None), 0);
    }
}
