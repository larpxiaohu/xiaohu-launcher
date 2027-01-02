//! A processor made of several pieces, each with a cache of its own (docs/PC_SYSTEM.md, "Threads").
//!
//! What threads share goes the long way round when they stand on different pieces (the two chiplets of a Ryzen 9), and Windows spreads the game's many
//! threads over all of them. On the player's word (the menu's row `cores`, `XIAOHU_NATIVE_CORES=ccd`) the process keeps to one: that with the largest cache,
//! the first where they are alike. It is a wish: Windows still goes elsewhere when it has to. What works behind the game, making pipelines and
//! reading files, stays free ([`anywhere`]), so that it takes nothing from the game while the other piece idles. Free is not elsewhere: Windows may
//! still put it beside the game. `XIAOHU_NATIVE_PC_BEHIND_ELSEWHERE=1` (off by itself) has it keep to the pieces that are not the game's.
//!
//! Never by itself: players of the same processor measured both, fewer long frames and more of them. The rule of which piece is Xiaohu Native's
//! (`xiaohu-native-hle` `placement.rs`), as is the variable's name.
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::SystemInformation::*;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, OpenThread, SetProcessDefaultCpuSets, SetThreadSelectedCpuSets, THREAD_SET_LIMITED_INFORMATION,
};

mod parked;
pub(crate) use parked::line;

/// Whether the process keeps to one piece now ([`keep`]).
static KEPT: AtomicBool = AtomicBool::new(false);

/// The fewest cores of a piece the game is kept to: the console gives it seven, and six with two threads each have carried it.
const LEAST: usize = 6;

/// A processor as Windows counts them.
#[derive(Clone, Copy, Debug, PartialEq)]
struct One {
    id: u32,
    group: u16,
    number: u8,
    core: u8,
    /// Which last cache it stands under; counted in its group.
    cache: u8,
}

/// A cache of the third level: its group, the processors under it, and its bytes.
type Cache = (u16, u64, u32);

struct Pieces {
    /// The names Windows has for the processors of the piece the game is kept to.
    best: Vec<u32>,
    all: Vec<u32>,
    /// Those of all the others.
    others: Vec<u32>,
    said: String,
}

/// The piece the game is kept to; none where there are not two that could carry it.
fn best(all: &[One], caches: &[Cache]) -> Option<Pieces> {
    let mut pieces: BTreeMap<(u16, u8), Vec<One>> = BTreeMap::new();
    for one in all {
        pieces.entry((one.group, one.cache)).or_default().push(*one);
    }
    pieces.retain(|_, of| of.iter().map(|one| one.core).collect::<BTreeSet<_>>().len() >= LEAST);
    if pieces.len() < 2 {
        return None;
    }
    let under = |one: &One| caches.iter().filter(|c| c.0 == one.group && one.number < 64 && c.1 >> one.number & 1 != 0).map(|c| c.2).max().unwrap_or(0);
    let bytes = |of: &[One]| of.iter().map(under).max().unwrap_or(0);
    // (Of several that are the largest, the first: they come in order.)
    let most = pieces.values().map(|of| bytes(of)).max()?;
    let of = pieces.values().find(|of| bytes(of) == most)?;
    let (first, last) = (of.iter().map(|one| one.number).min()?, of.iter().map(|one| one.number).max()?);
    let said = format!("one of {} pieces, with {} MiB of cache: {} processors, {first} to {last}", pieces.len(), most >> 20, of.len());
    let best: Vec<u32> = of.iter().map(|one| one.id).collect();
    let others = all.iter().map(|one| one.id).filter(|id| !best.contains(id)).collect();
    Some(Pieces { best, all: all.iter().map(|one| one.id).collect(), others, said })
}

/// Reads what Windows writes as entries that begin with, or say behind another word, how long they are. `ask` fills the room and says how much it takes.
fn entries(size_at: usize, ask: impl Fn(*mut u8, u32, &mut u32) -> i32) -> Vec<Vec<u8>> {
    let mut bytes = 0u32;
    ask(std::ptr::null_mut(), 0, &mut bytes);
    // (As words of eight bytes: the entries hold some.)
    let mut room = vec![0u64; (bytes as usize).div_ceil(8)];
    if bytes == 0 || ask(room.as_mut_ptr().cast(), bytes, &mut bytes) == 0 {
        return Vec::new();
    }
    let text: Vec<u8> = room.iter().flat_map(|word| word.to_le_bytes()).take(bytes as usize).collect();
    let mut rest = &text[..];
    let mut found = Vec::new();
    while let Some(size) = rest.get(size_at..size_at + 4).map(|s| number(s) as usize).filter(|&size| size >= 8 && size <= rest.len()) {
        found.push(rest[..size].to_vec());
        rest = &rest[size..];
    }
    found
}

fn number(bytes: &[u8]) -> u64 {
    bytes.iter().rev().fold(0, |all, &byte| all << 8 | u64::from(byte))
}

/// This computer's processors.
fn processors() -> Vec<One> {
    // SAFETY: Windows writes as much as it is told there is room for.
    let ask = |at: *mut u8, room, bytes: &mut u32| unsafe { GetSystemCpuSetInformation(at.cast(), room, bytes, GetCurrentProcess(), 0) };
    // `SYSTEM_CPU_SET_INFORMATION`: size, kind (0), then its name, group, number, core and last cache.
    let of = |e: &Vec<u8>| One { id: number(&e[8..12]) as u32, group: number(&e[12..14]) as u16, number: e[14], core: e[15], cache: e[16] };
    entries(0, ask).iter().filter(|e| e.len() >= 17 && number(&e[4..8]) == 0).map(of).collect()
}

/// Its caches of the third level.
fn caches() -> Vec<Cache> {
    // SAFETY: as above.
    let ask = |at: *mut u8, _, bytes: &mut u32| unsafe { GetLogicalProcessorInformationEx(RelationCache, at.cast(), bytes) };
    // `CACHE_RELATIONSHIP` behind the kind and the size: its level, its bytes, then its processors and their group.
    let of = |e: &Vec<u8>| (number(&e[48..50]) as u16, number(&e[40..48]), number(&e[12..16]) as u32);
    entries(4, ask).iter().filter(|e| e.len() >= 50 && e[8] == 3).map(of).collect()
}

fn pieces() -> Option<&'static Pieces> {
    static PIECES: OnceLock<Option<Pieces>> = OnceLock::new();
    // (Wine places its threads as Linux does, and not all of its versions know these calls.)
    PIECES.get_or_init(|| if crate::panels::on_wine() { None } else { best(&processors(), &caches()) }).as_ref()
}

/// No processor.
pub(crate) const NOBODY: u8 = u8::MAX;

/// Of each of the first 64 processors the other one of its core; [`NOBODY`] where a core has one thread, or more than two, or Windows does not say.
pub(crate) fn beside() -> [u8; 64] {
    if crate::panels::on_wine() { [NOBODY; 64] } else { beside_of(&processors()) }
}

fn beside_of(all: &[One]) -> [u8; 64] {
    let mut beside = [NOBODY; 64];
    let mut cores: BTreeMap<u8, Vec<u8>> = BTreeMap::new();
    for one in all.iter().filter(|one| one.group == 0 && one.number < 64) {
        cores.entry(one.core).or_default().push(one.number);
    }
    for of in cores.values() {
        if let &[one, other] = &of[..] {
            (beside[usize::from(one)], beside[usize::from(other)]) = (other, one);
        }
    }
    beside
}

/// Whether this processor has pieces to choose from.
pub(crate) fn there() -> bool {
    pieces().is_some()
}

/// From now on the process keeps to one piece, or no longer.
pub(crate) fn keep(on: bool) {
    let Some(pieces) = pieces() else {
        if on {
            tracing::info!("threads: this processor has no two pieces with a cache each, of {LEAST} cores or more: nothing is chosen");
        }
        return;
    };
    // SAFETY: a wish for this process, with names Windows gave; none takes the wish back.
    let done = unsafe {
        if on {
            SetProcessDefaultCpuSets(GetCurrentProcess(), pieces.best.as_ptr(), pieces.best.len() as u32)
        } else {
            SetProcessDefaultCpuSets(GetCurrentProcess(), std::ptr::null(), 0)
        }
    } != 0;
    match (done, on) {
        (true, true) => tracing::info!("threads: the game keeps to {}", pieces.said),
        (true, false) => tracing::info!("threads: Windows chooses among all processors"),
        (false, _) => tracing::warn!("threads: Windows does not take the wish for processors: {}", std::io::Error::last_os_error()),
    }
    if done {
        KEPT.store(on, Relaxed);
        // (In play alone: at the start nothing is chosen yet, and the number is nought.)
        if let Some(said) = parked::rules(parked::BEGAN_WITH.load(Relaxed), xiaohu_native_core::processors::usable()) {
            tracing::warn!("{said}");
        }
    }
}

const ELSEWHERE: &str = "XIAOHU_NATIVE_PC_BEHIND_ELSEWHERE";

/// Whether what works behind the game keeps to the pieces that are not the game's (`XIAOHU_NATIVE_PC_BEHIND_ELSEWHERE=1`; off by itself, for nobody has
/// measured it). Meant beside the row `cores`: without that the game's own threads are on those pieces too.
fn elsewhere() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on(ELSEWHERE);
        match pieces().filter(|_| on) {
            Some(pieces) => tracing::info!(
                "threads: what works behind the game, making pipelines and reading files, keeps to the {} processors that are not of the game's piece ({ELSEWHERE}=1)",
                pieces.others.len()
            ),
            None if on => tracing::info!("threads: {ELSEWHERE}=1 does nothing here: this processor has no two pieces to choose from"),
            None => {}
        }
        on
    })
}

/// Where a thread that works behind the game may run: everywhere, or on the other pieces alone.
fn behind(pieces: &Pieces, elsewhere: bool) -> &[u32] {
    if elsewhere && !pieces.others.is_empty() { &pieces.others } else { &pieces.all }
}

/// This thread works behind the game: it goes where there is room, whatever [`keep`] says.
pub(crate) fn anywhere() {
    // (Asked on every processor, so that the log says of the switch that it does nothing where it does not.)
    let elsewhere = elsewhere();
    if let Some(pieces) = pieces() {
        let there = behind(pieces, elsewhere);
        // SAFETY: a wish for this thread, with names Windows gave.
        unsafe { SetThreadSelectedCpuSets(GetCurrentThread(), there.as_ptr(), there.len() as u32) };
    }
}

/// Whether hybrid P/E-core placement (`XIAOHU_NATIVE_HYBRID_CORES` or Intel hybrid default) is active on this PC.
pub(crate) fn hybrid_on() -> bool {
    xiaohu_native_core::processors::hybrid_cores_on()
}

/// Slow-core Windows CPU-set IDs when [`hybrid_on`] is active; empty otherwise.
pub(crate) fn slow() -> &'static [u32] {
    xiaohu_native_core::processors::hybrid_slow_ones()
}

/// Softly steers the calling critical-path thread to fast cores when [`hybrid_on`] is active.
pub(crate) fn prefer_fast() -> bool {
    xiaohu_native_core::processors::prefer_current_thread(xiaohu_native_core::processors::hybrid_fast_ones())
}

/// Softly steers the calling background thread to slow cores when [`hybrid_on`] is active; a true no-op otherwise
/// (leaves dual-CCD AMD `cores=ccd` behavior unchanged for threads that did not call [`anywhere`]).
pub(crate) fn prefer_slow() {
    if hybrid_on() {
        xiaohu_native_core::processors::prefer_current_thread(slow());
    }
}

/// Softly steers `thread` (a live thread handle with `THREAD_SET_LIMITED_INFORMATION`) to fast cores when [`hybrid_on`] is active.
pub(crate) fn prefer_thread_fast(thread: HANDLE) -> bool {
    let ids = xiaohu_native_core::processors::hybrid_fast_ones();
    if ids.is_empty() || thread.is_null() {
        return false;
    }
    // SAFETY: live thread handle with limited-information rights, and Windows CPU-set IDs.
    unsafe { SetThreadSelectedCpuSets(thread, ids.as_ptr(), ids.len() as u32) != 0 }
}

/// Sets or clears (`ids.is_empty()`) a thread's selected CPU sets on a live thread handle.
pub(crate) fn set_thread_preference(thread: HANDLE, ids: &[u32]) -> bool {
    if thread.is_null() {
        return false;
    }
    // SAFETY: live thread handle; empty slice passes null/0 to clear the thread's wish.
    unsafe {
        if ids.is_empty() {
            SetThreadSelectedCpuSets(thread, std::ptr::null(), 0) != 0
        } else {
            SetThreadSelectedCpuSets(thread, ids.as_ptr(), ids.len() as u32) != 0
        }
    }
}

/// Background work that already called [`anywhere`]: steers to slow cores when [`hybrid_on`] is active, else keeps [`anywhere`] for dual-CCD CPUs.
pub(crate) fn background() {
    if hybrid_on() {
        xiaohu_native_core::processors::prefer_current_thread(slow());
    } else {
        anywhere();
    }
}

/// Temporarily clears a background thread's slow-core wish so it can run on any core while a foreground draw waits for it.
pub(crate) fn clear_preference() {
    if hybrid_on() {
        xiaohu_native_core::processors::clear_current_thread_preference();
    } else {
        anywhere();
    }
}

/// With fewer fast cores than this a frame's long jobs would stand in line for them while slow ones idle.
const ENOUGH: usize = 6;

/// Windows' names of the fast processors, where this PC has two kinds and enough of the fast; none elsewhere.
pub(crate) fn fast() -> &'static [u32] {
    use xiaohu_native_core::processors::{fast_cores, fast_ones};
    static FAST: OnceLock<Vec<u32>> = OnceLock::new();
    FAST.get_or_init(|| if crate::panels::on_wine() || fast_cores() < ENOUGH { Vec::new() } else { fast_ones() })
}

/// The thread that has this works on the fast processors, until it lets go of it.
pub(crate) struct OnFast(std::marker::PhantomData<*const ()>);

/// The calling thread works on the fast processors from now on: a wish, as in [`keep`]. None where [`fast`] has none, or Windows does not take it.
pub(crate) fn on_fast() -> Option<OnFast> {
    let there = fast();
    // SAFETY: a wish for this thread, with names Windows gave.
    let done = !there.is_empty() && unsafe { SetThreadSelectedCpuSets(GetCurrentThread(), there.as_ptr(), there.len() as u32) } != 0;
    done.then_some(OnFast(std::marker::PhantomData))
}

impl Drop for OnFast {
    fn drop(&mut self) {
        // SAFETY: this thread's own wish is taken back; what the process keeps to goes on.
        unsafe { SetThreadSelectedCpuSets(GetCurrentThread(), std::ptr::null(), 0) };
    }
}

/// Where work may lie that nobody waits for: the slower cores of a processor with two kinds, if there are four or more; else the last quarter of twelve
/// processors and more, whole cores of them. With fewer nowhere. `all`: Windows' names in their order, each with its kind (the higher the faster).
fn aside_of(all: &[(u32, u8)]) -> Vec<u32> {
    let best = all.iter().map(|one| one.1).max();
    let slower: Vec<u32> = all.iter().filter(|one| Some(one.1) < best).map(|one| one.0).collect();
    if slower.len() >= 4 {
        return slower;
    }
    let last = if all.len() >= 12 { (all.len() / 4).next_multiple_of(2) } else { 0 };
    all[all.len() - last..].iter().map(|one| one.0).collect()
}

/// These on this PC, or the `last` so many.
pub(crate) fn aside(last: Option<usize>) -> Vec<u32> {
    if crate::panels::on_wine() {
        return Vec::new();
    }
    // SAFETY: as in [`processors`].
    let ask = |at: *mut u8, room, bytes: &mut u32| unsafe { GetSystemCpuSetInformation(at.cast(), room, bytes, GetCurrentProcess(), 0) };
    // (The kind stands behind the last cache and the node.)
    let of = |e: &Vec<u8>| (number(&e[8..12]) as u32, e[18]);
    let all: Vec<(u32, u8)> = entries(0, ask).iter().filter(|e| e.len() >= 19 && number(&e[4..8]) == 0).map(of).collect();
    match last {
        Some(last) => all[all.len().saturating_sub(last)..].iter().map(|one| one.0).collect(),
        None => aside_of(&all),
    }
}

/// Thread `id` of this process works on the processors `there` from now on: a wish, as in [`keep`]. Whether Windows takes it.
pub(crate) fn puts_aside(id: u32, there: &[u32]) -> bool {
    // SAFETY: a handle for the one call, closed behind it, and names Windows gave.
    unsafe {
        let thread = OpenThread(THREAD_SET_LIMITED_INFORMATION, 0, id);
        // (It has ended.)
        if thread.is_null() {
            return false;
        }
        let done = SetThreadSelectedCpuSets(thread, there.as_ptr(), there.len() as u32) != 0;
        CloseHandle(thread);
        done
    }
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::System::Threading::GetProcessDefaultCpuSets;

    use super::*;

    /// `pieces` pieces of `cores` cores with `threads` threads each, and their caches in MiB.
    fn made(cores: usize, threads: usize, sizes: &[u32]) -> (Vec<One>, Vec<Cache>) {
        let each = cores * threads;
        let one = |n: usize| One { id: 256 + n as u32, group: 0, number: n as u8, core: (n / threads * threads) as u8, cache: (n / each * each) as u8 };
        let under = |(i, mib): (usize, &u32)| (0, ((1u64 << each) - 1) << (i * each), mib << 20);
        ((0..each * sizes.len()).map(one).collect(), sizes.iter().enumerate().map(under).collect())
    }

    fn numbers(cores: usize, threads: usize, sizes: &[u32]) -> Option<(u32, usize)> {
        let (all, caches) = made(cores, threads, sizes);
        let best = best(&all, &caches)?;
        assert_eq!(best.all.len(), all.len());
        Some((best.best[0] - 256, best.best.len()))
    }

    #[test]
    fn the_piece_with_the_largest_cache_is_the_games() {
        // Two alike: the first. One with more cache: that one, wherever it is.
        assert_eq!(numbers(8, 2, &[32, 32]), Some((0, 16)));
        assert_eq!(numbers(8, 2, &[96, 32]), Some((0, 16)));
        assert_eq!(numbers(8, 2, &[32, 96]), Some((16, 16)));
        assert_eq!(numbers(6, 2, &[32, 32]), Some((0, 12)));
        assert_eq!(numbers(8, 1, &[32, 32]), Some((0, 8)));
    }

    #[test]
    fn what_works_behind_the_game_is_everywhere_or_on_the_other_pieces() {
        // Eight cores with the large cache behind eight without: the game's is the second piece.
        let (all, caches) = made(8, 2, &[32, 96]);
        let pieces = best(&all, &caches).unwrap();
        let numbers = |ids: &[u32]| ids.iter().map(|id| id - 256).collect::<Vec<_>>();
        assert_eq!(numbers(behind(&pieces, false)), (0..32).collect::<Vec<_>>());
        assert_eq!(numbers(behind(&pieces, true)), (0..16).collect::<Vec<_>>());
        assert_eq!(numbers(&pieces.best), (16..32).collect::<Vec<_>>());
        // Three pieces: both of the others. And never nowhere.
        let (all, caches) = made(6, 2, &[32, 32, 32]);
        let pieces = best(&all, &caches).unwrap();
        assert_eq!(numbers(behind(&pieces, true)), (12..36).collect::<Vec<_>>());
        let one = Pieces { others: Vec::new(), ..pieces };
        assert_eq!(behind(&one, true).len(), 36);
        if std::env::var_os(ELSEWHERE).is_none() {
            assert!(!elsewhere(), "nobody asked for it");
        }
    }

    #[test]
    fn each_processor_of_a_core_of_two_stands_beside_the_other() {
        let (mut all, _) = made(4, 2, &[32]);
        // Two slow cores of one thread each behind them.
        all.extend((8..10).map(|n| One { id: 256 + n, group: 0, number: n as u8, core: n as u8, cache: 0 }));
        let there = beside_of(&all);
        assert_eq!(there[..10], [1, 0, 3, 2, 5, 4, 7, 6, NOBODY, NOBODY]);
        assert!(there[10..].iter().all(|&at| at == NOBODY));
        assert_eq!(beside_of(&[]), [NOBODY; 64]);
    }

    #[test]
    fn a_processor_of_one_piece_or_of_small_ones_has_no_choice() {
        assert_eq!(numbers(8, 2, &[96]), None);
        assert_eq!(numbers(4, 2, &[16, 16]), None);
        assert_eq!(numbers(4, 2, &[16, 16, 16, 16]), None);
        // A large piece beside a small one (cores that save power, under a cache of their own) is no choice either.
        let (mut all, caches) = made(8, 2, &[32]);
        all.extend((16..18).map(|n| One { id: 256 + n, group: 0, number: n as u8, core: n as u8, cache: 16 }));
        assert!(best(&all, &caches).is_none() && best(&[], &[]).is_none());
    }

    #[test]
    fn windows_says_which_processors_there_are() {
        if crate::panels::on_wine() {
            return;
        }
        let (all, caches) = (processors(), caches());
        assert!(all.len() >= std::thread::available_parallelism().unwrap().get());
        assert_eq!(all.iter().map(|one| one.id).collect::<BTreeSet<_>>().len(), all.len());
        // Each stands under some cache of the third level, where the processor has any.
        let under = |one: &One| caches.iter().any(|c| c.0 == one.group && c.2 > 0 && c.1 >> one.number & 1 != 0);
        assert!(caches.is_empty() || all.iter().any(under), "{all:?} {caches:?}");
    }

    #[test]
    fn the_wish_is_taken_and_taken_back() {
        if crate::panels::on_wine() {
            return;
        }
        let ids: Vec<u32> = processors().iter().map(|one| one.id).collect();
        // SAFETY: plain wishes and questions about this process and this thread; the first names every processor, so that no other test is slower.
        unsafe {
            let of = || {
                let (mut now, mut many) = ([0u32; 1024], 0u32);
                assert!(GetProcessDefaultCpuSets(GetCurrentProcess(), now.as_mut_ptr(), now.len() as u32, &mut many) != 0);
                many as usize
            };
            assert!(SetProcessDefaultCpuSets(GetCurrentProcess(), ids.as_ptr(), ids.len() as u32) != 0);
            assert_eq!(of(), ids.len());
            assert!(SetThreadSelectedCpuSets(GetCurrentThread(), ids.as_ptr(), ids.len() as u32) != 0);
            assert!(SetProcessDefaultCpuSets(GetCurrentProcess(), std::ptr::null(), 0) != 0);
            assert_eq!(of(), 0);
        }
        // (On a processor of one piece both change nothing.)
        keep(false);
        anywhere();
    }

    #[test]
    fn a_thread_is_on_the_fast_cores_only_while_it_wants_to() {
        use windows_sys::Win32::System::Threading::GetThreadSelectedCpuSets;
        if crate::panels::on_wine() {
            assert!(on_fast().is_none());
            return;
        }
        let wishes = || {
            let (mut now, mut many) = ([0u32; 1024], 0u32);
            // SAFETY: a plain question about this thread, with room for the answer.
            assert!(unsafe { GetThreadSelectedCpuSets(GetCurrentThread(), now.as_mut_ptr(), now.len() as u32, &mut many) } != 0);
            now[..many as usize].iter().copied().collect::<BTreeSet<_>>()
        };
        let there = on_fast();
        // (With one kind of core there is nothing to wish for.)
        assert_eq!(there.is_some(), !fast().is_empty());
        assert_eq!(wishes(), fast().iter().copied().collect());
        drop(there);
        assert!(wishes().is_empty());
    }

    #[test]
    fn what_nobody_waits_for_has_the_slower_cores_or_the_last_ones() {
        let pc = |fast: u32, slow: u32| (0..fast + slow).map(|n| (256 + n, u8::from(n < fast))).collect::<Vec<_>>();
        let of = |fast, slow| aside_of(&pc(fast, slow)).iter().map(|id| id - 256).collect::<Vec<_>>();
        assert_eq!(of(12, 8), (12..20).collect::<Vec<_>>());
        assert_eq!([of(16, 0), of(12, 0), of(14, 2)], [vec![12, 13, 14, 15], vec![8, 9, 10, 11], vec![12, 13, 14, 15]]);
        assert_eq!(of(32, 0).len(), 8);
        assert!(of(8, 0).is_empty() && aside_of(&[]).is_empty());
        if crate::panels::on_wine() {
            return;
        }
        // SAFETY: a plain question.
        let me = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
        // (All of them, so that no other test is slower.)
        let all = aside(Some(usize::MAX));
        assert!(!all.is_empty() && puts_aside(me, &all) && !puts_aside(0, &all));
        assert_eq!(aside(Some(1)), all[all.len() - 1..]);
    }

    #[test]
    fn hybrid_helpers_handle_empty_and_null_and_stay_noops_when_off() {
        if !hybrid_on() {
            assert!(slow().is_empty());
            assert!(!prefer_fast());
            prefer_slow();
        }
        assert!(!prefer_thread_fast(std::ptr::null_mut()));
        assert!(!set_thread_preference(std::ptr::null_mut(), &[]));
    }
}
