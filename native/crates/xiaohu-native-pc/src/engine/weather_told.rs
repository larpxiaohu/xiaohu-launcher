//! For the log: which weather the title is at, and whether a script of its own holds it there, and for how long. Nothing is changed.
//!
//! A player's world "turned grey, and the people dark", for a while or until the next start (1 Jan 2027). The title can do that by itself: a script sets a weather
//! for a scene and holds it, and where the scene ends another way than the script thought, nobody lets it go (`engine/weather.rs`, which
//! does, by itself since then). Under a dull sky that looks just like light that is lost, and no log said which of the two it was.
//!
//! The line comes when something of it changed, and every ten minutes. It reads the title's own numbers from the thread of the report: one that is being written
//! just then is wrong for one line. The table of kinds is read through Windows, for it lies behind a pointer.
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use xiaohu_native_game::hooks::WeatherGlobals;

use crate::scene::{KIND, KIND_COUNT, KINDS, KINDS_NOW};

static BASE: AtomicUsize = AtomicUsize::new(0);
/// With nothing new it is said again after so long.
const AGAIN: Duration = Duration::from_secs(600);

/// The title's image is at `base`.
pub(super) fn install(base: usize) {
    if places().is_some() {
        BASE.store(base, Relaxed);
    }
}

fn places() -> Option<WeatherGlobals> {
    xiaohu_native_game::hooks::hooks(crate::title::BUILD).and_then(|h| h.weather.as_ref()).map(|w| w.globals)
}

/// The weather as the title has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Now {
    /// The name (its number) of the kind it is at, or goes to.
    to: Option<u32>,
    /// The kind a script forces.
    forced: Option<u32>,
    /// A script lets it stand still.
    still: bool,
    mission: bool,
}

impl Now {
    fn is_held(&self) -> bool {
        self.forced.is_some() || self.still
    }
}

fn read<const N: usize>(at: usize) -> Option<[u8; N]> {
    let mut bytes = [0u8; N];
    let mut got = 0;
    // SAFETY: a place for what it copies; what cannot be read is an answer and no fault.
    let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), at as *const c_void, bytes.as_mut_ptr().cast(), N, &mut got) };
    (ok != 0 && got == N).then_some(bytes)
}

fn word(at: usize) -> Option<u32> {
    read(at).map(u32::from_le_bytes)
}

/// The name of the kind at a place of the title's table. None: it is no place (-1 is nothing forced), or the table is not loaded yet.
fn name_at(base: usize, place: u32) -> Option<u32> {
    let kinds = read(base + KINDS).map(u64::from_le_bytes)? as usize;
    (place < word(base + KIND_COUNT)? && kinds != 0).then(|| word(kinds + place as usize * KIND)).flatten().filter(|&name| name != 0)
}

fn now(base: usize) -> Option<Now> {
    let g = places()?;
    let to = name_at(base, word(base + KINDS_NOW + 4)?);
    let forced = word(base + g.force_type_idx)?;
    Some(Now {
        // (Before the table is there nothing is known, and nothing is said.)
        to: Some(to?),
        forced: (forced as i32 >= 0).then(|| name_at(base, forced).unwrap_or(0)),
        still: read::<1>(base + g.freeze_weather)? != [0],
        mission: read::<1>(base + g.on_mission_flag)? != [0],
    })
}

/// What was said last and when, and since when the weather is held as it is now.
struct Told {
    last: Option<(Now, Instant)>,
    held: Option<Instant>,
}

impl Told {
    fn line(&mut self, now: Now, when: Instant) -> Option<String> {
        let (before, told) = self.last.map_or((None, None), |(before, told)| (Some(before), Some(told)));
        let as_before = before.is_some_and(|b| (b.forced, b.still) == (now.forced, now.still));
        if !now.is_held() {
            self.held = None;
        } else if !as_before || self.held.is_none() {
            self.held = Some(when);
        }
        if before == Some(now) && told.is_some_and(|told| when.saturating_duration_since(told) < AGAIN) {
            return None;
        }
        self.last = Some((now, when));
        let name = |n: u32| crate::scene::weather_name(n).map_or_else(|| format!("{n:#010x}"), str::to_owned);
        let held = match (now.forced, now.still) {
            (None, false) => "the title's own cycle has it".to_owned(),
            (None, true) => "a script of the title's lets it stand still".to_owned(),
            (Some(n), still) => format!("a script of the title's holds it at {}{}", name(n), if still { ", and lets it stand still" } else { "" }),
        };
        let long = self.held.map_or_else(String::new, |since| format!(", for {} min at least", when.saturating_duration_since(since).as_secs() / 60));
        let mission = if now.mission { ", in a mission" } else { "" };
        Some(format!("the weather: {}; {held}{long}{mission}", now.to.map_or_else(|| "?".into(), name)))
    }
}

pub(crate) fn line() -> Option<String> {
    static TOLD: Mutex<Told> = Mutex::new(Told { last: None, held: None });
    let base = BASE.load(Relaxed);
    let now = (base != 0).then(|| now(base)).flatten()?;
    TOLD.lock().unwrap_or_else(PoisonError::into_inner).line(now, Instant::now())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUNNY: u32 = 0x1111_1111;
    const CYCLE: Now = Now { to: Some(SUNNY), forced: None, still: false, mission: false };

    #[test]
    fn a_weather_that_is_held_is_told_with_how_long() {
        let (mut told, began) = (Told { last: None, held: None }, Instant::now());
        let at = |minutes: u64| began + Duration::from_secs(60 * minutes);
        assert_eq!(told.line(CYCLE, at(0)).unwrap(), "the weather: 0x11111111; the title's own cycle has it");
        assert_eq!(told.line(CYCLE, at(1)), None, "nothing new");
        let held = Now { forced: Some(SUNNY), mission: true, ..CYCLE };
        let said = told.line(held, at(2)).unwrap();
        assert_eq!(said, "the weather: 0x11111111; a script of the title's holds it at 0x11111111, for 0 min at least, in a mission");
        // The mission ends, and nobody lets it go.
        let left = Now { mission: false, ..held };
        assert!(told.line(left, at(5)).unwrap().ends_with("holds it at 0x11111111, for 3 min at least"));
        assert_eq!(told.line(left, at(14)), None);
        assert!(told.line(left, at(15)).unwrap().ends_with("for 13 min at least"), "said again after ten minutes");
        // Held another way counts anew, and let go it is the cycle's.
        assert!(told.line(Now { still: true, ..left }, at(16)).unwrap().ends_with("and lets it stand still, for 0 min at least"));
        assert!(told.line(CYCLE, at(17)).unwrap().ends_with("the title's own cycle has it"));
        assert!(told.line(Now { still: true, ..CYCLE }, at(20)).unwrap().ends_with("lets it stand still, for 0 min at least"));
    }

    #[test]
    fn the_names_are_the_titles() {
        let mut told = Told { last: None, held: None };
        let dull = crate::scene::weather_number("overcastdark");
        assert!(told.line(Now { to: Some(dull), ..CYCLE }, Instant::now()).unwrap().starts_with("the weather: overcastdark; "));
        assert_eq!(crate::scene::weather_name(0), None);
    }

    /// The numbers stand where the scenes read them too, and nothing is said before the title is there.
    #[test]
    fn nothing_is_said_without_the_title() {
        assert!(places().is_some_and(|g| [g.force_type_idx, g.freeze_weather].iter().all(|at| (KINDS_NOW..KINDS_NOW + 0x80).contains(at))));
        assert_eq!(line(), None);
        assert_eq!(read::<4>(8), None, "what cannot be read is no fault");
    }
}
