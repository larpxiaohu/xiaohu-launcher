//! What holds an NVIDIA card back, once a minute in the log
//! (`XIAOHU_CARD_CLOCKS=1`, off).
//!
//! A log says how busy the card is, not how fast it runs while it is busy. A
//! laptop in a silent mode, a card held at a low power limit or one that is
//! too hot is 100 % busy at a fraction of its speed, and its log looks like
//! that of a card with too much to do. Two reports of 10 to 13 frames a second
//! on cards that make 25 and more could not be explained for want of this.
//!
//! The figures come from the driver's own `nvml.dll`: clock and highest
//! clock, power and the limit in force, heat, the reasons the driver gives for
//! a lower clock, and the link to the processor. A thread of its own asks every
//! ten seconds and only reads. Off by default, because asking for the power can
//! hold up the driver for a moment on some PCs. Where there is no such library
//! (other vendors' cards) or more than one card in it, the log says so once.

use std::ffi::{CStr, c_void};
use std::sync::OnceLock;
use std::time::Duration;

use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::core::{PCSTR, w};

/// Between two looks, and looks to a line.
const EVERY: Duration = Duration::from_secs(10);
const LOOKS: usize = 6;

/// `nvmlClocksEventReason*` of `nvml.h`.
const IDLE: u64 = 0x1;
const APP_CLOCKS: u64 = 0x2;
const POWER_CAP: u64 = 0x4;
const HW_SLOWDOWN: u64 = 0x8;
const SW_HEAT: u64 = 0x20;
const HW_HEAT: u64 = 0x40;
const POWER_BRAKE: u64 = 0x80;

/// One look at the card; `None`: the driver does not say it for this card.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Look {
    mhz: Option<u32>,
    milliwatts: Option<u32>,
    limit_milliwatts: Option<u32>,
    celsius: Option<u32>,
    p_state: Option<u32>,
    reasons: Option<u64>,
    link_gen: Option<u32>,
    link_lanes: Option<u32>,
}

/// The middle of the values that are there (the upper of two).
fn middle(values: impl Iterator<Item = u32>) -> Option<u32> {
    let mut all: Vec<u32> = values.collect();
    all.sort_unstable();
    all.get(all.len() / 2).copied()
}

fn or_unknown(value: Option<u32>) -> String {
    value.map_or_else(|| "?".to_owned(), |v| v.to_string())
}

/// The line's text. `REPORT.cmd` reads it (`Read-NewsLine`).
fn text(looks: &[Look], max_mhz: Option<u32>) -> String {
    let held = |bits: u64| looks.iter().filter(|l| l.reasons.is_some_and(|r| r & bits != 0)).count();
    // The general hardware bit comes with heat too: alone it is the power supply's.
    let supply = looks
        .iter()
        .filter(|l| l.reasons.is_some_and(|r| r & POWER_BRAKE != 0 || (r & HW_SLOWDOWN != 0 && r & (SW_HEAT | HW_HEAT) == 0)))
        .count();
    let last = looks.last().copied().unwrap_or_default();
    format!(
        "card clock: {} looks: {} of {} MHz in the middle, lowest {}; power {} of {} W allowed; {} C at most; state P{}; \
         held back by power {}, heat {}, the power supply {}, set clocks {}, nothing to do {}; link generation {} x{}",
        looks.len(),
        or_unknown(middle(looks.iter().filter_map(|l| l.mhz))),
        or_unknown(max_mhz),
        or_unknown(looks.iter().filter_map(|l| l.mhz).min()),
        or_unknown(middle(looks.iter().filter_map(|l| l.milliwatts)).map(|w| w / 1000)),
        or_unknown(middle(looks.iter().filter_map(|l| l.limit_milliwatts)).map(|w| w / 1000)),
        or_unknown(looks.iter().filter_map(|l| l.celsius).max()),
        or_unknown(middle(looks.iter().filter_map(|l| l.p_state))),
        held(POWER_CAP),
        held(SW_HEAT | HW_HEAT),
        supply,
        held(APP_CLOCKS),
        held(IDLE),
        or_unknown(last.link_gen),
        or_unknown(last.link_lanes),
    )
}

/// `nvmlDevice_t`: a pointer to something of the library's.
type Device = *mut c_void;
type InitFn = unsafe extern "C" fn() -> i32;
type CountFn = unsafe extern "C" fn(*mut u32) -> i32;
type HandleFn = unsafe extern "C" fn(u32, *mut Device) -> i32;
type ReadFn = unsafe extern "C" fn(Device, *mut u32) -> i32;
type ReadKindFn = unsafe extern "C" fn(Device, u32, *mut u32) -> i32;
type ReasonsFn = unsafe extern "C" fn(Device, *mut u64) -> i32;

/// `NVML_CLOCK_GRAPHICS` and `NVML_TEMPERATURE_GPU`.
const GRAPHICS_CLOCK: u32 = 0;
const CARD_SENSOR: u32 = 0;

struct Nvml {
    device: Device,
    clock: Option<ReadKindFn>,
    max_clock: Option<ReadKindFn>,
    heat: Option<ReadKindFn>,
    power: Option<ReadFn>,
    limit: Option<ReadFn>,
    p_state: Option<ReadFn>,
    link_gen: Option<ReadFn>,
    link_lanes: Option<ReadFn>,
    reasons: Option<ReasonsFn>,
}

impl Nvml {
    /// The driver's library and its only card, or why not.
    fn open() -> Result<Self, String> {
        // SAFETY: the library is the driver's, from System32 only, and stays loaded. Every entry point is looked up by
        // its name and has the signature `nvml.h` gives that name; the out values outlive the calls.
        unsafe {
            let dll = LoadLibraryExW(w!("nvml.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
                .map_err(|e| format!("no nvml.dll ({e})"))?;
            let find = |name: &CStr| GetProcAddress(dll, PCSTR::from_raw(name.as_ptr().cast()));
            macro_rules! entry {
                ($name:literal, $signature:ty) => {
                    find($name).map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, $signature>(f))
                };
            }
            let (Some(init), Some(count), Some(handle)) = (
                entry!(c"nvmlInit_v2", InitFn),
                entry!(c"nvmlDeviceGetCount_v2", CountFn),
                entry!(c"nvmlDeviceGetHandleByIndex_v2", HandleFn),
            ) else {
                return Err("nvml.dll lacks an entry point".to_owned());
            };
            let status = init();
            if status != 0 {
                return Err(format!("nvmlInit_v2 returned {status}"));
            }
            let mut cards = 0u32;
            let status = count(&raw mut cards);
            if status != 0 || cards != 1 {
                return Err(format!("{cards} NVIDIA cards (status {status}); only one is read"));
            }
            let mut device: Device = std::ptr::null_mut();
            let status = handle(0, &raw mut device);
            if status != 0 || device.is_null() {
                return Err(format!("nvmlDeviceGetHandleByIndex_v2 returned {status}"));
            }
            Ok(Self {
                device,
                clock: entry!(c"nvmlDeviceGetClockInfo", ReadKindFn),
                max_clock: entry!(c"nvmlDeviceGetMaxClockInfo", ReadKindFn),
                heat: entry!(c"nvmlDeviceGetTemperature", ReadKindFn),
                power: entry!(c"nvmlDeviceGetPowerUsage", ReadFn),
                limit: entry!(c"nvmlDeviceGetEnforcedPowerLimit", ReadFn),
                p_state: entry!(c"nvmlDeviceGetPerformanceState", ReadFn),
                link_gen: entry!(c"nvmlDeviceGetCurrPcieLinkGeneration", ReadFn),
                link_lanes: entry!(c"nvmlDeviceGetCurrPcieLinkWidth", ReadFn),
                reasons: entry!(c"nvmlDeviceGetCurrentClocksThrottleReasons", ReasonsFn),
            })
        }
    }

    fn read(&self, f: Option<ReadFn>) -> Option<u32> {
        let mut out = 0u32;
        // SAFETY: the library's own handle, from `open`, and an out value of the size it writes.
        (unsafe { f?(self.device, &raw mut out) } == 0).then_some(out)
    }

    fn read_kind(&self, f: Option<ReadKindFn>, kind: u32) -> Option<u32> {
        let mut out = 0u32;
        // SAFETY: as in `read`; `kind` is one of the constants above.
        (unsafe { f?(self.device, kind, &raw mut out) } == 0).then_some(out)
    }

    fn look(&self) -> Look {
        let reasons = self.reasons.and_then(|f| {
            let mut out = 0u64;
            // SAFETY: as in `read`, with the 64 bits this one writes.
            (unsafe { f(self.device, &raw mut out) } == 0).then_some(out)
        });
        Look {
            mhz: self.read_kind(self.clock, GRAPHICS_CLOCK),
            milliwatts: self.read(self.power),
            limit_milliwatts: self.read(self.limit),
            celsius: self.read_kind(self.heat, CARD_SENSOR),
            p_state: self.read(self.p_state),
            reasons,
            link_gen: self.read(self.link_gen),
            link_lanes: self.read(self.link_lanes),
        }
    }
}

fn run() {
    let nvml = match Nvml::open() {
        Ok(nvml) => nvml,
        Err(why) => {
            tracing::info!("card clock: not read: {why}");
            return;
        }
    };
    let max_mhz = nvml.read_kind(nvml.max_clock, GRAPHICS_CLOCK);
    let mut looks = Vec::with_capacity(LOOKS);
    loop {
        std::thread::sleep(EVERY);
        looks.push(nvml.look());
        if looks.len() == LOOKS {
            tracing::info!("{}", text(&looks, max_mhz));
            looks.clear();
        }
    }
}

/// Starts the reading where it is asked for; called with each memory line,
/// acts once.
pub(crate) fn start() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        if !crate::perf_flags::card_clocks() {
            return;
        }
        if let Err(e) = std::thread::Builder::new().name("xiaohu-card-clock".into()).spawn(run) {
            tracing::warn!(error = %e, "card clock: no thread to read it");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(mhz: u32, watts: u32, reasons: u64) -> Look {
        Look {
            mhz: Some(mhz),
            milliwatts: Some(watts * 1000 + 400),
            limit_milliwatts: Some(60_000),
            celsius: Some(70 + mhz % 10),
            p_state: Some(0),
            reasons: Some(reasons),
            link_gen: Some(4),
            link_lanes: Some(8),
        }
    }

    #[test]
    fn the_line_says_what_holds_the_card_back() {
        let looks = [
            look(905, 59, POWER_CAP),
            look(900, 60, POWER_CAP),
            look(870, 58, POWER_CAP | SW_HEAT),
            look(912, 60, 0),
            look(2400, 40, IDLE),
            look(880, 59, HW_SLOWDOWN),
        ];
        // scripts\report.ps1's self-test reads this very line.
        assert_eq!(
            text(&looks, Some(3105)),
            "card clock: 6 looks: 905 of 3105 MHz in the middle, lowest 870; power 59 of 60 W allowed; 75 C at most; \
             state P0; held back by power 3, heat 1, the power supply 1, set clocks 0, nothing to do 1; link generation 4 x8"
        );
    }

    #[test]
    fn heat_is_not_counted_as_the_power_supply() {
        let line = text(&[look(900, 50, HW_SLOWDOWN | HW_HEAT), look(900, 50, POWER_BRAKE | HW_SLOWDOWN)], None);
        assert!(line.contains("heat 1, the power supply 1,"), "{line}");
        assert!(line.contains("900 of ? MHz"), "{line}");
    }

    #[test]
    fn what_the_driver_does_not_say_is_a_question_mark() {
        let line = text(&[Look::default(); 2], None);
        assert!(line.contains("? of ? MHz in the middle, lowest ?; power ? of ? W allowed; ? C at most; state P?"), "{line}");
        assert!(line.ends_with("nothing to do 0; link generation ? x?"), "{line}");
    }
}
