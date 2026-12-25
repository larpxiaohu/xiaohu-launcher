//! The preparation of shaders from the launcher, quick programs first and
//! never held up by one (`XIAOHU_PREPARE_QUICK_FIRST`, on for Intel cards, off
//! elsewhere; alias `VICTORY_PREPARE_QUICK_FIRST`). A child of `make`.
//!
//! The usual order begins with the largest compute programs: with many
//! threads the whole then ends soonest. Intel's compiler takes minutes for
//! some of those, and runs few at a time. A player with an Arc B580 saw 14 of
//! 6,886 pipelines after 16 minutes, gave up, and had 14 giants instead of the
//! thousands a session begins with. So here:
//! - what a session needs first comes first, small before large, and the
//!   [`GIANT`]s come last ([`rank`]): a preparation broken off is worth having;
//! - only giants are held to the few at a time that memory allows; the others
//!   run on twice as many threads, and wait while the PC is short of memory;
//! - one that is in the compiler for longer than [`PATIENCE`] is left where it
//!   is and its place given to the next. If nothing but such ones is left, all
//!   that was made is written and the program ends without them. Their names
//!   go into [`FILE`], and the next preparations leave them out until the
//!   driver or the translator changes (the game still makes one it needs);
//! - "Cancel" does not wait for a long compile to come back.

use super::*;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Translated code of one pipeline, in bytes, from which on it is a giant
/// (one in ten has over 135 KiB, one in a hundred over 460 KiB).
pub(super) const GIANT: usize = 256 << 10;
/// What every pipeline costs beside its code, in bytes of code: only for the
/// time that is left, as shown.
pub(super) const ANY: u64 = 64 << 10;
/// How long one may be in the compiler. (Up to two minutes of it can be
/// `crash_journal`'s, which compiles a suspect alone.)
const PATIENCE: Duration = Duration::from_secs(300);
/// How long nothing else may have begun or ended before the end is called.
const QUIET: Duration = Duration::from_secs(30);
/// What a cancelled preparation waits for the compiler.
const CANCEL_PATIENCE: Duration = Duration::from_secs(5);
/// Free memory below which no second compile begins beside one.
const ROOM: u64 = 1536 << 20;
/// Those that took too long: `fp=<driver and translator> <key> | <shaders>`.
const FILE: &str = "prepare-too-long.txt";

pub(super) fn quick_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_PREPARE_QUICK_FIRST", "VICTORY_PREPARE_QUICK_FIRST")
            .unwrap_or_else(crate::intelgen::is_intel_host)
    })
}

/// In which order the groups of a preparation are taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Order {
    /// Compute first, large before small.
    Weight,
    /// By tier, then as `Weight`.
    Tiered,
    /// By [`rank`], then small before large.
    QuickFirst,
}

/// The place of a group in [`Order::QuickFirst`]; the lowest goes first.
pub(super) fn rank(tier: u8, weight: usize) -> u8 {
    let later = u8::from(tier != PRELOAD_TIER_OPENING);
    if weight >= GIANT { 2 + later } else { later }
}

/// How many threads make pipelines where `giants` giants fit at a time.
pub(super) fn threads_for(giants: usize, wanted: usize) -> usize {
    wanted.min(giants.saturating_mul(2)).max(1)
}

/// Whether the PC has memory for another compile beside those under way.
fn has_room() -> bool {
    host_memory_status().is_none_or(|(_, phys, commit)| phys.min(commit) >= ROOM)
}

/// `XIAOHU_PREPARE_FREE_HUNG` (alias `VICTORY_PREPARE_FREE_HUNG`), off
/// until its run: the shaders one given up shares with others are tried once more.
pub(super) fn frees_hung() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_PREPARE_FREE_HUNG", "VICTORY_PREPARE_FREE_HUNG").unwrap_or(false)
    })
}

/// Lets those go on that wait for one given up; whether any did wait.
pub(super) type Free = Box<dyn FnOnce() -> bool + Send>;

struct InCompiler {
    id: u64,
    /// The pipelines of its group, and how many of them were done before it:
    /// the rest are states of the same shaders and would take as long.
    keys: Arc<Vec<String>>,
    from: usize,
    name: String,
    since: Instant,
    giant: bool,
    /// Over [`PATIENCE`]: it takes nobody's place any more.
    given_up: bool,
    free: Option<Free>,
}

struct State {
    running: Vec<InCompiler>,
    next: u64,
    /// When one last began or ended.
    moved: Instant,
}

/// What [`Watch::look`] saw.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Seen {
    /// Given up just now: shaders and seconds.
    pub(super) given_up: Vec<(String, u64)>,
    /// Only given up ones are left, and nothing moves.
    pub(super) stands: bool,
}

pub(super) struct Watch {
    giants: usize,
    state: Mutex<State>,
    changed: Condvar,
    noted: Mutex<Noted>,
}

impl Watch {
    /// `None` without the switch. `again`: also try those left out before.
    pub(super) fn open(again: bool) -> Option<Watch> {
        quick_first().then(|| {
            let mut noted = Noted::load(crate::pipeline::blobs::dir().cloned(), amd_guard::fingerprint());
            if again {
                noted.keys.clear();
            }
            Watch::new(giants_at_a_time(), noted)
        })
    }

    fn new(giants: usize, noted: Noted) -> Watch {
        Watch {
            giants: giants.max(1),
            state: Mutex::new(State { running: Vec::new(), next: 0, moved: Instant::now() }),
            changed: Condvar::new(),
            noted: Mutex::new(noted),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn noted(&self) -> std::sync::MutexGuard<'_, Noted> {
        self.noted.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether an earlier preparation gave this pipeline up.
    pub(super) fn left_out(&self, key: &str) -> bool {
        self.noted().keys.contains_key(key)
    }

    /// Right before a pipeline is made: waits for its turn. `None` once the
    /// preparation is cancelled.
    pub(super) fn enter(
        &self,
        keys: &Arc<Vec<String>>,
        from: usize,
        name: String,
        giant: bool,
        is_cancelled: &dyn Fn() -> bool,
    ) -> Option<Turn<'_>> {
        self.enter_with(keys, from, name, giant, is_cancelled, has_room)
    }

    fn enter_with(
        &self,
        keys: &Arc<Vec<String>>,
        from: usize,
        name: String,
        giant: bool,
        is_cancelled: &dyn Fn() -> bool,
        room: impl Fn() -> bool,
    ) -> Option<Turn<'_>> {
        let mut state = self.lock();
        loop {
            if is_cancelled() {
                return None;
            }
            let under_way = || state.running.iter().filter(|r| !r.given_up);
            let giants = under_way().filter(|r| r.giant).count();
            if !(giant && giants >= self.giants) && (under_way().next().is_none() || room()) {
                break;
            }
            state = self
                .changed
                .wait_timeout(state, Duration::from_millis(100))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        let id = state.next;
        state.next += 1;
        state.moved = Instant::now();
        let since = state.moved;
        state.running.push(InCompiler {
            id,
            keys: keys.clone(),
            from,
            name,
            since,
            giant,
            given_up: false,
            free: None,
        });
        Some(Turn { watch: self, id })
    }

    /// Every few seconds: gives up what takes too long, and notes it.
    pub(super) fn look(&self, now: Instant) -> Seen {
        let mut seen = Seen::default();
        let mut state = self.lock();
        let mut freed = false;
        for one in state.running.iter_mut().filter(|r| !r.given_up) {
            let taken = now.saturating_duration_since(one.since);
            if taken >= PATIENCE {
                one.given_up = true;
                seen.given_up.push((one.name.clone(), taken.as_secs()));
                self.noted().add(&one.keys[one.from..], &one.name);
                freed |= one.free.take().is_some_and(|free| free());
            }
        }
        if freed {
            // Others begin now: this is not the end yet.
            state.moved = now;
        }
        seen.stands = !state.running.is_empty()
            && state.running.iter().all(|r| r.given_up)
            && now.saturating_duration_since(state.moved) >= QUIET;
        drop(state);
        if !seen.given_up.is_empty() {
            self.noted().save();
            self.changed.notify_all();
        }
        seen
    }

    /// Pipelines that were given up and are in the compiler still.
    pub(super) fn stuck(&self) -> usize {
        self.lock().running.iter().filter(|r| r.given_up).map(|r| r.keys.len() - r.from).sum()
    }

    fn leave(&self, id: u64) {
        let mut state = self.lock();
        let Some(at) = state.running.iter().position(|r| r.id == id) else { return };
        let one = state.running.swap_remove(at);
        state.moved = Instant::now();
        drop(state);
        if one.given_up {
            // It came back after all: it is made, or refused as others are.
            let mut noted = self.noted();
            noted.remove(&one.keys[one.from..]);
            noted.save();
        }
        self.changed.notify_all();
    }
}

/// One pipeline's time in the compiler, until dropped.
pub(super) struct Turn<'a> {
    watch: &'a Watch,
    id: u64,
}

impl Turn<'_> {
    /// What to do should this one be given up.
    pub(super) fn when_given_up(&self, free: Free) {
        if let Some(one) = self.watch.lock().running.iter_mut().find(|r| r.id == self.id) {
            one.free = Some(free);
        }
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.watch.leave(self.id);
    }
}

/// As many giants as the pool of an Intel card runs of any size, or no bound
/// where the player forces his number of threads.
fn giants_at_a_time() -> usize {
    if worker_count_forced() {
        return usize::MAX;
    }
    let ram_gib = host_memory_status().map(|(total, _, _)| total >> 30);
    intel_ram_worker_cap(ram_gib, crate::host::host_is_uma())
}

/// Whether a cancelled preparation has waited long enough for the compiler.
pub(super) fn waited_enough(cancelled_at: &mut Option<Instant>, cancelled: bool, now: Instant) -> bool {
    cancelled && now.saturating_duration_since(*cancelled_at.get_or_insert(now)) >= CANCEL_PATIENCE
}

/// Ends the program while a thread is still in the driver's compiler. Without
/// the driver's own clean-up, which could wait for that thread for ever.
/// Everything must be written before.
pub(super) fn end_program(code: i32) -> ! {
    crash_journal::close();
    xiaohu_core::logging::flush_on_termination();
    // SAFETY: ends only this process.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        TerminateProcess(GetCurrentProcess(), code as u32);
    }
    std::process::exit(code)
}

/// The pipelines that took too long, with their shaders.
struct Noted {
    path: Option<PathBuf>,
    fp: String,
    keys: BTreeMap<String, String>,
}

impl Noted {
    fn load(dir: Option<PathBuf>, fp: String) -> Noted {
        let path = dir.map(|d| d.join(FILE));
        let text = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
        Noted { keys: parse(&text, &fp), path, fp }
    }

    fn add(&mut self, keys: &[String], name: &str) {
        self.keys.extend(keys.iter().map(|k| (k.clone(), name.to_owned())));
    }

    fn remove(&mut self, keys: &[String]) {
        for key in keys {
            self.keys.remove(key);
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else { return };
        let text: String =
            self.keys.iter().map(|(key, name)| format!("fp={} {key} | {name}\n", self.fp)).collect();
        if let Err(e) = std::fs::write(path, text) {
            tracing::warn!(error = %e, "preload: the pipelines that took too long could not be noted");
        }
    }
}

/// The lines of this driver and translator; any other is let go.
fn parse(text: &str, fp: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let (head, name) = line.split_once(" | ")?;
            let (its, key) = head.strip_prefix("fp=")?.split_once(' ')?;
            (its == fp && !key.is_empty()).then(|| (key.to_owned(), name.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watch(giants: usize) -> Watch {
        Watch::new(giants, Noted { path: None, fp: "a".into(), keys: BTreeMap::new() })
    }

    fn keys(names: &[&str]) -> Arc<Vec<String>> {
        Arc::new(names.iter().map(|s| (*s).to_owned()).collect())
    }

    fn enter<'a>(w: &'a Watch, key: &str, giant: bool, room: bool) -> Option<Turn<'a>> {
        // Cancelled at the second question: `None` where it would have to wait.
        let asked = std::cell::Cell::new(false);
        w.enter_with(&keys(&[key]), 0, key.into(), giant, &|| asked.replace(true), || room)
    }

    #[test]
    fn quick_ones_a_session_begins_with_go_first_and_giants_last() {
        let order = [
            rank(PRELOAD_TIER_OPENING, GIANT - 1),
            rank(PRELOAD_TIER_COMMON, 1),
            rank(PRELOAD_TIER_OPENING, GIANT),
            rank(PRELOAD_TIER_WORLD, GIANT),
        ];
        assert_eq!(order, [0, 1, 2, 3]);
        assert_eq!(rank(PRELOAD_TIER_WORLD, 1), rank(PRELOAD_TIER_COMMON, 1));
    }

    #[test]
    fn twice_as_many_threads_as_giants_but_no_more_than_wanted() {
        assert_eq!(threads_for(3, 8), 6);
        assert_eq!(threads_for(6, 8), 8);
        assert_eq!(threads_for(2, 1), 1);
        assert_eq!(threads_for(0, 8), 1);
    }

    #[test]
    fn giants_wait_for_each_other_and_quick_ones_only_for_memory() {
        let w = watch(1);
        let giant = enter(&w, "g", true, true).expect("the first goes");
        assert!(enter(&w, "h", true, true).is_none());
        assert!(enter(&w, "q", false, false).is_none(), "short of memory");
        let quick = enter(&w, "q", false, true);
        assert!(quick.is_some());
        drop((giant, quick));
        assert!(enter(&w, "h", true, false).is_some(), "alone it always goes");
    }

    #[test]
    fn one_that_hangs_gives_its_place_and_is_noted_with_its_group() {
        let w = watch(1);
        let group = keys(&["done", "hangs", "same shaders"]);
        let hung = w.enter_with(&group, 1, "cs".into(), true, &|| false, || true).unwrap();
        let begun = Instant::now();
        assert_eq!(w.look(begun), Seen::default());
        let late = begun + PATIENCE;
        let seen = w.look(late);
        assert_eq!(seen.given_up.len(), 1);
        assert!(seen.stands && w.stuck() == 2);
        assert!(!w.left_out("done") && w.left_out("hangs") && w.left_out("same shaders"));
        // Its place is free, and while another works nothing stands still.
        let next = enter(&w, "n", true, true).expect("the place of the one that hangs");
        assert_eq!(w.look(begun + QUIET), Seen::default());
        drop(next);
        assert!(!w.look(begun).stands, "something moved a moment ago");
        // It comes back after all.
        drop(hung);
        assert!(!w.left_out("hangs") && w.stuck() == 0);
        assert!(!w.look(late + PATIENCE).stands);
    }

    #[test]
    fn the_end_waits_for_those_one_given_up_held_up() {
        for waited in [true, false] {
            let w = watch(1);
            let hung = enter(&w, "g", true, true).unwrap();
            let asked = Arc::new(AtomicUsize::new(0));
            let count = asked.clone();
            hung.when_given_up(Box::new(move || {
                count.fetch_add(1, Ordering::Relaxed);
                waited
            }));
            let late = Instant::now() + PATIENCE;
            assert_eq!(w.look(late).stands, !waited, "they need a moment to begin");
            assert!(w.look(late + QUIET).stands, "none began");
            assert_eq!(asked.load(Ordering::Relaxed), 1, "once");
        }
    }

    #[test]
    fn cancel_waits_a_few_seconds_and_no_longer() {
        let now = Instant::now();
        let mut at = None;
        assert!(!waited_enough(&mut at, false, now) && at.is_none());
        assert!(!waited_enough(&mut at, true, now));
        assert!(waited_enough(&mut at, true, now + CANCEL_PATIENCE));
    }

    #[test]
    fn another_driver_tries_them_again() {
        let text = "fp=a 12ab | compute 1\nfp=b 34cd | compute 2\nrubbish\nfp=a  | none\n";
        let mine = parse(text, "a");
        assert_eq!(mine.into_iter().collect::<Vec<_>>(), [("12ab".to_owned(), "compute 1".to_owned())]);
        assert!(parse(text, "c").is_empty());
    }
}
