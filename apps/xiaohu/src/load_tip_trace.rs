//! What ends the title's 8 s loading scene? (`XIAOHU_LOAD_TIP_TRACE=<file>`, off by default.)
//!
//! Every start shows a live 3D scene with a tip for 8.0 s before the world. No code of the title
//! holds that time: a script of it does (found with this, see [`crate::load_tip`]). This diagnostic only watches: it notes each place in a script that
//! calls a native of the title (script, offset in its code, native), when it did so first and
//! last, with what arguments, and when the answer last changed. It writes the file 60, 120, 180
//! and 240 s after the first script call and then stops looking.
//!
//! A place that asks every frame from the start of the scene to its end and never again is what
//! waits; if its answer changed at the end, the native knows, and if it only reads a clock, the
//! script does.
//!
//! It only reads. The hook is [`crate::script_natives`], in the one build whose bytes are known.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use crate::script_natives::Place;

/// Fields the title keeps of itself, read a few times a second.
const GAME_TIMER_MS: usize = 0xABB_EF40;
const LOADING_SCREEN: usize = 0x712_7450;
const GAME_STATE: usize = 0x98F_828C;
const PED_POOL: usize = 0xABB_6918;
const VEHICLE_POOL: usize = 0xABB_E8C8;

const REPORTS_S: [u64; 4] = [60, 120, 180, 240];
/// Calls noted one by one: the first few of a place and its changed answers.
const EVENTS: usize = 200_000;
const FIRST_CALLS: u64 = 3;
const CHANGES_NOTED: u32 = 12;
const STATE_EVERY_MS: u64 = 100;

#[derive(Clone, Debug, PartialEq)]
struct Seen {
    calls: u64,
    first_ms: u64,
    last_ms: u64,
    first_args: [u64; 4],
    last_args: [u64; 4],
    /// The first answer, the answer before the last change, and the last one.
    first_ret: Option<u64>,
    old_ret: Option<u64>,
    last_ret: Option<u64>,
    changes: u32,
    changed_ms: u64,
}

struct Event {
    ms: u64,
    place: Place,
    args: [u64; 4],
    ret: Option<u64>,
    changed: bool,
}

#[derive(Default)]
struct Record {
    places: HashMap<Place, Seen>,
    events: Vec<Event>,
    /// Time, the game's clock, loading screen flag, game state, people and cars.
    states: Vec<(u64, [i64; 5])>,
}

impl Record {
    fn note(&mut self, ms: u64, place: Place, args: [u64; 4], ret: Option<u64>) {
        let seen = self.places.entry(place).or_insert(Seen {
            calls: 0,
            first_ms: ms,
            last_ms: ms,
            first_args: args,
            last_args: args,
            first_ret: ret,
            old_ret: ret,
            last_ret: ret,
            changes: 0,
            changed_ms: ms,
        });
        let changed = seen.last_ret != ret;
        if changed {
            seen.old_ret = seen.last_ret;
            seen.changes = seen.changes.saturating_add(1);
            seen.changed_ms = ms;
        }
        seen.calls += 1;
        seen.last_ms = ms;
        seen.last_args = args;
        seen.last_ret = ret;
        let tell = seen.calls <= FIRST_CALLS || (changed && seen.changes <= CHANGES_NOTED);
        if tell && self.events.len() < EVENTS {
            self.events.push(Event { ms, place, args, ret, changed });
        }
    }

    fn text(&self) -> String {
        let ret = |r: Option<u64>| r.map_or_else(|| "-".to_owned(), |r| format!("{r:#x}"));
        let args = |a: &[u64; 4]| format!("{:#x},{:#x},{:#x},{:#x}", a[0], a[1], a[2], a[3]);
        let s = |ms: u64| ms as f64 / 1000.0;
        let mut out = String::new();
        let _ = writeln!(out, "# states\ns\tgame_ms\tloading_screen\tgame_state\tpeds\tvehicles");
        for (ms, v) in &self.states {
            let _ = writeln!(out, "{:.3}\t{}\t{}\t{}\t{}\t{}", s(*ms), v[0], v[1], v[2], v[3], v[4]);
        }
        let _ = writeln!(
            out,
            "# places\nscript\tat\tnative\tcalls\tfirst_s\tlast_s\tfirst_args\tlast_args\tfirst_ret\told_ret\tlast_ret\tchanges\tchanged_s"
        );
        let mut places: Vec<_> = self.places.iter().collect();
        places.sort_by_key(|(place, seen)| (seen.first_ms, **place));
        for (p, v) in places {
            let _ = writeln!(
                out,
                "{:#010x}\t{:#x}\t{:#x}\t{}\t{:.3}\t{:.3}\t{}\t{}\t{}\t{}\t{}\t{}\t{:.3}",
                p.script,
                p.at,
                p.native,
                v.calls,
                s(v.first_ms),
                s(v.last_ms),
                args(&v.first_args),
                args(&v.last_args),
                ret(v.first_ret),
                ret(v.old_ret),
                ret(v.last_ret),
                v.changes,
                s(v.changed_ms),
            );
        }
        let _ = writeln!(out, "# events\ns\tscript\tat\tnative\targs\tret\tchanged");
        for e in &self.events {
            let _ = writeln!(
                out,
                "{:.3}\t{:#010x}\t{:#x}\t{:#x}\t{}\t{}\t{}",
                s(e.ms),
                e.place.script,
                e.place.at,
                e.place.native,
                args(&e.args),
                ret(e.ret),
                u8::from(e.changed),
            );
        }
        out
    }
}

struct Trace {
    base: usize,
    path: PathBuf,
    began: OnceLock<Instant>,
    record: Mutex<Record>,
}

static TRACE: OnceLock<Trace> = OnceLock::new();
static LOOKING: AtomicBool = AtomicBool::new(false);

/// How many a pool of the title holds; -1 before it is made.
unsafe fn held(base: usize, pool: usize) -> i64 {
    // SAFETY: the caller's image; the field is null or points at the pool's header.
    unsafe {
        let pool = *((base + pool) as *const usize);
        if pool == 0 { -1 } else { i64::from(*((pool + 0x10) as *const u32)) }
    }
}

/// Whether calls are to be noted.
pub(crate) fn looking() -> bool {
    LOOKING.load(Relaxed)
}

/// A script called a native and got `ret`.
pub(crate) fn note(place: Place, args: [u64; 4], ret: Option<u64>) {
    let Some(trace) = TRACE.get() else { return };
    let mut first = false;
    let began = *trace.began.get_or_init(|| {
        first = true;
        Instant::now()
    });
    let ms = began.elapsed().as_millis() as u64;
    let Ok(mut record) = trace.record.lock() else { return };
    record.note(ms, place, args, ret);
    if record.states.last().is_none_or(|(last, _)| ms >= last + STATE_EVERY_MS) {
        // SAFETY: fields of the checked image.
        let state = unsafe {
            [
                i64::from(*((trace.base + GAME_TIMER_MS) as *const u32)),
                i64::from(*((trace.base + LOADING_SCREEN) as *const u8)),
                i64::from(*((trace.base + GAME_STATE) as *const u32)),
                held(trace.base, PED_POOL),
                held(trace.base, VEHICLE_POOL),
            ]
        };
        record.states.push((ms, state));
    }
    drop(record);
    if first {
        tracing::info!("load tip trace: the first script call; the trace's times count from here");
        let _ = std::thread::Builder::new().name("xiaohu-tip-trace".into()).spawn(move || reports(trace, began));
    }
}

fn reports(trace: &Trace, began: Instant) {
    for (i, after) in REPORTS_S.iter().enumerate() {
        std::thread::sleep(std::time::Duration::from_secs(*after).saturating_sub(began.elapsed()));
        if i + 1 == REPORTS_S.len() {
            LOOKING.store(false, Relaxed);
        }
        let (text, places, events) = match trace.record.lock() {
            Ok(record) => (record.text(), record.places.len(), record.events.len()),
            Err(_) => return,
        };
        match std::fs::write(&trace.path, text) {
            Ok(()) => tracing::info!(places, events, path = %trace.path.display(), "load tip trace: written"),
            Err(e) => tracing::warn!("load tip trace: {}: {e}", trace.path.display()),
        }
    }
}

/// Gets ready if a file is named. Call before the title runs.
pub(crate) fn asked(base: usize, known_build: bool) -> bool {
    let set = |name| std::env::var(name).ok().filter(|v: &String| !v.trim().is_empty());
    let Some(path) = set("XIAOHU_LOAD_TIP_TRACE").or_else(|| set("VICTORY_LOAD_TIP_TRACE")) else {
        return false;
    };
    if !known_build {
        tracing::warn!("load tip trace (XIAOHU_LOAD_TIP_TRACE): not known for this build");
        return false;
    }
    let path = Path::new(path.trim().trim_matches('"')).to_path_buf();
    let trace = Trace { base, path, began: OnceLock::new(), record: Mutex::default() };
    let ready = TRACE.set(trace).is_ok();
    LOOKING.store(ready, Relaxed);
    ready
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLACE: Place = Place { script: 1, at: 2, native: 3 };

    #[test]
    fn a_poll_tells_when_its_answer_changed() {
        let mut record = Record::default();
        for ms in 0..100 {
            record.note(ms * 16, PLACE, [ms, 0, 0, 0], Some(u64::from(ms >= 90)));
        }
        let seen = &record.places[&PLACE];
        assert_eq!((seen.calls, seen.first_ms, seen.last_ms), (100, 0, 99 * 16));
        assert_eq!((seen.changes, seen.changed_ms), (1, 90 * 16));
        assert_eq!((seen.first_ret, seen.old_ret, seen.last_ret), (Some(0), Some(0), Some(1)));
        assert_eq!((seen.first_args[0], seen.last_args[0]), (0, 99));
        // The first three calls and the change.
        assert_eq!(record.events.len(), 4);
        assert!(record.events[3].changed);
    }

    #[test]
    fn a_clock_does_not_flood_the_events() {
        let mut record = Record::default();
        for ms in 0..1000 {
            record.note(ms, PLACE, [0; 4], Some(ms));
        }
        assert_eq!(record.places[&PLACE].changes, 999);
        assert!(record.events.len() as u64 <= FIRST_CALLS + u64::from(CHANGES_NOTED));
    }

    #[test]
    fn the_file_has_its_three_parts() {
        let mut record = Record::default();
        record.note(1500, PLACE, [7, 0, 0, 0], None);
        record.states.push((1500, [1, 0, 12, 13, 35]));
        let text = record.text();
        assert!(text.contains("1.500\t1\t0\t12\t13\t35"));
        assert!(text.contains("0x00000001\t0x2\t0x3\t1\t1.500\t1.500\t0x7,0x0,0x0,0x0"));
        assert_eq!(text.lines().filter(|l| l.starts_with('#')).count(), 3);
    }
}
