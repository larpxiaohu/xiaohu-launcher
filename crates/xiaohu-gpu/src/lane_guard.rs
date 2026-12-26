//! The guard of `crate::lanes`: what the layer does not keep apart otherwise.
//!
//! A piece of a lane runs beside graphics lists that the title put behind it.
//! `crate::host` orders the two by the textures and the ranges of host copies
//! both name. Of memory the card owns (most of what the title's compute hands
//! on) it knows only that a list holds the copy, and one copy may be 180 MB of
//! small things that have nothing to do with each other. So while lanes are on,
//! every list notes here which bytes of such memory it reads and writes
//! ([`Seen`]), at the two places every use goes through
//! (`crate::shadow::Shadow::owned_use`, `gpu_writes`), and two lists of which
//! one writes what the other touches keep the title's order ([`meets`]).
//!
//! `XIAOHU_LANE_GUARD` (with `XIAOHU_LANES` only): `1`, the default there;
//! `tell` counts what it would have ordered and orders nothing; `0` notes
//! nothing. The word `lane_guard` of `XIAOHU_AT` takes the same.
//!
//! A view without a size (a root view) counts to its buffer's end.
//!
//! A program that stores and may pick views by an index it computes
//! (`Plan::stores_unseen`) could write anything. Whether it is the store that is
//! picked so or only a read is looked up in its machine code
//! (`xiaohu_shader::places::stores_named`), once, on a thread behind the game. Until
//! that is known, and where it is the store, its list keeps the title's order. What a
//! program only reads by a computed index is not seen: there the plan answers.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{LazyLock, Mutex, OnceLock, RwLock, mpsc};

const SWITCH: &str = "XIAOHU_LANE_GUARD";
const ALIAS: &str = "VICTORY_LANE_GUARD";

/// The programs looked up: whether their stores all go to what their binds name.
static NAMED: LazyLock<RwLock<HashMap<u64, bool>>> = LazyLock::new(Default::default);

/// Whether all stores of `program` go to what its bind names, as far as is known;
/// `container` gives its code for the look, once.
fn named(program: u64, container: impl FnOnce() -> Vec<u8>) -> bool {
    if let Some(&named) = NAMED.read().unwrap_or_else(|e| e.into_inner()).get(&program) {
        return named;
    }
    // (Told as not named until its turn has come.)
    if NAMED.write().unwrap_or_else(|e| e.into_inner()).insert(program, false).is_none() {
        static WORK: LazyLock<Option<mpsc::Sender<(u64, Vec<u8>)>>> = LazyLock::new(|| {
            let (send, take) = mpsc::channel::<(u64, Vec<u8>)>();
            let look = move || {
                for (program, container) in take {
                    let found = std::panic::catch_unwind(|| read(&container)).unwrap_or(false);
                    NAMED.write().unwrap_or_else(|e| e.into_inner()).insert(program, found);
                }
            };
            std::thread::Builder::new().name("lane guard".to_owned()).spawn(look).ok().map(|_| send)
        });
        if let Some(work) = &*WORK {
            let _ = work.send((program, container()));
        }
    }
    false
}

fn read(container: &[u8]) -> bool {
    let programs = xiaohu_shader::Container::parse(container)
        .ok()
        .and_then(|c| xiaohu_shader::native_programs(c.part(xiaohu_shader::FourCC::DXIL)?.data).ok());
    programs.is_some_and(|p| !p.is_empty() && p.iter().all(xiaohu_shader::places::stores_named))
}

const OFF: u8 = 0;
const TELL: u8 = 1;
const ON: u8 = 2;

fn word(value: &str) -> Option<u8> {
    match value.trim() {
        "tell" => Some(TELL),
        value => xiaohu_core::switch::on_off(value).map(|on| if on { ON } else { OFF }),
    }
}

/// The answer now; what is noted does not change with it.
static NOW: AtomicU8 = AtomicU8::new(ON);

/// Whether lists note what they touch: settled at the start, since a list that
/// noted only half of it would answer wrongly.
#[inline]
pub(crate) fn notes() -> bool {
    static NOTES: OnceLock<bool> = OnceLock::new();
    *NOTES.get_or_init(|| {
        if !crate::lanes::on() {
            return false;
        }
        let asked = [SWITCH, ALIAS].iter().find_map(|n| std::env::var(n).ok().filter(|v| !v.trim().is_empty()));
        let mode = asked.as_deref().map_or(ON, |v| {
            word(v).unwrap_or_else(|| {
                tracing::warn!("lanes: the guard stays on, {v:?} is no word of {SWITCH}");
                ON
            })
        });
        NOW.store(mode, Relaxed);
        mode != OFF
    })
}

/// `lane_guard=` of `XIAOHU_AT`.
pub(crate) fn ask(value: &str) -> bool {
    let Some(mode) = word(value).filter(|_| notes()) else { return false };
    NOW.store(mode, Relaxed);
    true
}

type Range = (u64, u64);

const RECENT: usize = 64;

/// Title addresses, from and to. `sorted` up to where they are in order and
/// joined.
#[derive(Debug, Default)]
struct Ranges {
    all: Vec<Range>,
    sorted: bool,
}

impl Ranges {
    fn add(&mut self, range: Range) {
        self.all.push(range);
        self.sorted = false;
    }

    fn joined(&mut self) -> &[Range] {
        if !self.sorted {
            self.all.sort_unstable();
            self.all.dedup_by(|next, kept| {
                let one = next.0 <= kept.1;
                if one {
                    kept.1 = kept.1.max(next.1);
                }
                one
            });
            self.sorted = true;
        }
        &self.all
    }
}

/// The first bytes both have. Each in order and joined.
fn common(a: &[Range], b: &[Range]) -> Option<Range> {
    let (mut i, mut j) = (0, 0);
    while let (Some(x), Some(y)) = (a.get(i), b.get(j)) {
        let both = (x.0.max(y.0), x.1.min(y.1));
        if both.0 < both.1 {
            return Some(both);
        }
        if x.1 <= y.1 { i += 1 } else { j += 1 }
    }
    None
}

#[derive(Debug)]
struct Notes {
    reads: Ranges,
    writes: Ranges,
    /// The same view is bound again and again: the last asks, by their bytes.
    recent: [(u64, u64, bool); RECENT],
    /// The programs that may write what no bind names.
    unseen: Vec<u64>,
}

impl Default for Notes {
    fn default() -> Notes {
        Notes { reads: Ranges::default(), writes: Ranges::default(), recent: [(0, 0, false); RECENT], unseen: Vec::new() }
    }
}

impl Notes {
    fn note(&mut self, from: u64, len: u64, write: bool) {
        if len == 0 {
            return;
        }
        let ask = (from, len, write);
        let at = (from ^ len.rotate_left(23) ^ u64::from(write) << 40).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 58;
        let kept = &mut self.recent[at as usize % RECENT];
        if *kept == ask {
            return;
        }
        *kept = ask;
        let range = (from, from.saturating_add(len));
        if write { self.writes.add(range) } else { self.reads.add(range) }
    }

    fn clear(&mut self) {
        self.unseen.clear();
        self.recent = [(0, 0, false); RECENT];
        for ranges in [&mut self.reads, &mut self.writes] {
            ranges.all.clear();
            ranges.sorted = false;
        }
    }
}

/// The memory the card owns that a host list touches, since its reset.
#[derive(Debug, Default)]
pub(crate) struct Seen(Mutex<Option<Box<Notes>>>);

impl Seen {
    /// The list may read or (`write`) write `len` bytes from the title's `from`.
    #[inline]
    pub(crate) fn note(&self, from: u64, len: u64, write: bool) {
        if notes() {
            self.keep(from, len, write);
        }
    }

    fn keep(&self, from: u64, len: u64, write: bool) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default().note(from, len, write);
    }

    /// The list runs `program`, which stores and may pick its views by a computed
    /// index; `container` gives its code.
    pub(crate) fn stores_unseen(&self, program: u64, container: impl FnOnce() -> Vec<u8>) {
        if !named(program, container) {
            self.keep_unseen(program);
        }
    }

    fn keep_unseen(&self, program: u64) {
        let mut notes = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let unseen = &mut notes.get_or_insert_default().unseen;
        if !unseen.contains(&program) {
            unseen.push(program);
        }
    }

    fn unseen(&self) -> Option<u64> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.unseen.first().copied()
    }

    /// What several lists touch together, to be kept when they are reset.
    pub(crate) fn of_all<'a>(lists: impl Iterator<Item = &'a Seen>) -> Seen {
        let mut all = Notes::default();
        for list in lists {
            let one = list.0.lock().unwrap_or_else(|e| e.into_inner());
            let Some(one) = one.as_deref() else { continue };
            for (all, one) in [(&mut all.reads, &one.reads), (&mut all.writes, &one.writes)] {
                all.all.extend_from_slice(&one.all);
                all.sorted = false;
            }
            for &program in &one.unseen {
                if !all.unseen.contains(&program) {
                    all.unseen.push(program);
                }
            }
        }
        Seen(Mutex::new(Some(Box::new(all))))
    }

    /// The list is reset. Its room is kept.
    pub(crate) fn clear(&self) {
        if notes() {
            self.wipe();
        }
    }

    fn wipe(&self) {
        if let Some(notes) = self.0.lock().unwrap_or_else(|e| e.into_inner()).as_deref_mut() {
            notes.clear();
        }
    }

    /// What one of the two writes and the other touches.
    fn shares(&self, other: &Seen) -> Option<Range> {
        if std::ptr::eq(self, other) {
            return None;
        }
        // Always the same first, whoever asks.
        let (first, then) = if std::ptr::from_ref(self) < std::ptr::from_ref(other) { (self, other) } else { (other, self) };
        let mut first = first.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut then = then.0.lock().unwrap_or_else(|e| e.into_inner());
        let (Some(a), Some(b)) = (first.as_deref_mut(), then.as_deref_mut()) else { return None };
        common(a.writes.joined(), b.writes.joined())
            .or_else(|| common(a.writes.joined(), b.reads.joined()))
            .or_else(|| common(a.reads.joined(), b.writes.joined()))
    }
}

/// Pairs looked at; of them those that share bytes; those with a program that may
/// write anything.
static COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// For the first few times `what` is met.
fn tell(told: &AtomicU64, ordered: bool, what: std::fmt::Arguments<'_>) {
    if told.fetch_add(1, Relaxed) < 24 {
        let how = if ordered { "in the title's order" } else { "told only" };
        tracing::info!("lanes: a piece and a list beside it, {what}: {how} ({SWITCH}, told 24 times at most)");
    }
}

/// Two lists, one of them a piece of a lane, that nothing else orders: whether
/// they have to keep the title's order for memory the card owns.
pub(crate) fn meets(a: &Seen, b: &Seen) -> bool {
    if !notes() || NOW.load(Relaxed) == OFF {
        return false;
    }
    static TOLD: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    let on = NOW.load(Relaxed) == ON;
    COUNTS[0].fetch_add(1, Relaxed);
    if let Some((from, to)) = a.shares(b) {
        COUNTS[1].fetch_add(1, Relaxed);
        tell(&TOLD[0], on, format_args!("one writes {from:#x}..{to:#x} and the other touches it"));
        return on;
    }
    if let Some(program) = a.unseen().or_else(|| b.unseen()) {
        COUNTS[2].fetch_add(1, Relaxed);
        tell(&TOLD[1], on, format_args!("{program:016x} in one may write what no bind names"));
        return on;
    }
    false
}

pub(crate) fn line(frames: usize) -> Option<String> {
    if !notes() || frames == 0 {
        return None;
    }
    let [pairs, met, unseen] = COUNTS.each_ref().map(|n| n.swap(0, Relaxed) as f64 / frames as f64);
    let how = ["off", "told only", "on"][usize::from(NOW.load(Relaxed).min(ON))];
    Some(format!(
        "lanes: guard ({SWITCH}, {how}): per frame over {frames} frames, pairs of a piece and a list beside it looked at \
         for memory the card owns {pairs:.2}, of them with bytes one writes and the other touches {met:.2}, with a program that may write \
         what no bind names {unseen:.2}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn random(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }

    #[test]
    fn off_unless_asked_and_its_words() {
        assert!(!notes() && !ask("1") && line(10).is_none());
        let (a, b) = (Seen::default(), Seen::default());
        a.note(0, 64, true);
        b.note(0, 64, true);
        assert!(a.0.lock().unwrap().is_none(), "nothing is kept with lanes off");
        assert!(!meets(&a, &b));
        assert_eq!(["1", "on", "0", " tell ", "off", "2"].map(word), [Some(ON), Some(ON), Some(OFF), Some(TELL), Some(OFF), None]);
    }

    #[test]
    fn one_writes_what_the_other_touches() {
        let seen = |uses: &[(u64, u64, bool)]| {
            let s = Seen::default();
            uses.iter().for_each(|&(from, len, write)| s.keep(from, len, write));
            s
        };
        let writes = seen(&[(0x1000, 0x100, true)]);
        assert_eq!(writes.shares(&seen(&[(0x10ff, 1, false)])), Some((0x10ff, 0x1100)));
        assert_eq!(seen(&[(0x10ff, 1, false)]).shares(&writes), Some((0x10ff, 0x1100)));
        assert_eq!(writes.shares(&seen(&[(0x1100, 0x100, false), (0xfff, 1, true)])), None, "neighbours are apart");
        assert_eq!(writes.shares(&seen(&[(0x1080, 0x10, true)])), Some((0x1080, 0x1090)));
        assert_eq!(seen(&[(0x1000, 0x100, false)]).shares(&seen(&[(0x1000, 0x100, false)])), None, "both only read");
        assert_eq!(writes.shares(&seen(&[(0x1000, 0, false)])), None, "nothing is read");
        assert_eq!(writes.shares(&writes), None);
        writes.wipe();
        assert_eq!(writes.shares(&seen(&[(0x1000, 0x100, true)])), None, "reset");
        writes.keep(0x1000, 0x100, true);
        assert_eq!(writes.shares(&seen(&[(0x1000, 4, true)])), Some((0x1000, 0x1004)), "asked again behind a reset");
    }

    #[test]
    fn a_program_that_was_not_looked_up_may_write_anything() {
        assert!(!read(b"no program"));
        let mut asked = 0;
        for _ in 0..3 {
            assert!(!named(u64::MAX, || {
                asked += 1;
                Vec::new()
            }));
        }
        assert_eq!(asked, 1, "its code is asked for once");

        let list = Seen::default();
        assert_eq!(list.unseen(), None);
        [7, 7, 8].into_iter().for_each(|p| list.keep_unseen(p));
        assert_eq!(list.unseen(), Some(7));
        assert_eq!(list.0.lock().unwrap().as_ref().unwrap().unseen, [7, 8]);
        list.wipe();
        assert_eq!(list.unseen(), None);
    }

    #[test]
    fn it_says_what_looking_at_every_byte_says() {
        let mut seed = 0x2545_f491_4f6c_dd1d;
        let mut met = 0;
        for _ in 0..3000 {
            let mut bytes = [[[false; 256]; 2]; 2];
            let lists = [Seen::default(), Seen::default()];
            for (list, bytes) in lists.iter().zip(&mut bytes) {
                for _ in 0..random(&mut seed) % 12 {
                    let (from, len) = (random(&mut seed) % 200, random(&mut seed) % 9);
                    let write = random(&mut seed).is_multiple_of(4);
                    // Asked twice, as binds are.
                    list.keep(from, len, write);
                    list.keep(from, len, write);
                    (from..from + len).for_each(|b| bytes[usize::from(write)][b as usize] = true);
                }
            }
            let [a, b] = &bytes;
            let truth = (0..256).any(|i| (a[1][i] && (b[0][i] || b[1][i])) || (b[1][i] && a[0][i]));
            assert_eq!(lists[0].shares(&lists[1]).is_some(), truth);
            assert_eq!(lists[1].shares(&lists[0]).is_some(), truth);
            met += usize::from(truth);
        }
        assert!((500..2500).contains(&met), "the test sees both answers: {met}");
    }
}
