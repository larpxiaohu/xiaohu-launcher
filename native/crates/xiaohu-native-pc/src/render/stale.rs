//! Textures of ours that nobody writes any more (`docs/PC_RENDER.md`, "Textures nobody writes").
//!
//! A texture the game draws into has memory from the first time something is done with it until the engine gives it up, and it gives up few: what the map,
//! a photograph, a scope or a lamp in some room once needed stays. A player's card had 1268 MiB of them after five minutes and 1794 after an hour and a
//! half. The log says how many are old, of which sizes, and how much of that is surely no part of the picture any more ([`over_with`]).
//!
//! In some starts the engine makes the pictures of a frame twice while it loads, draws one frame into the first set and keeps it: 250 MiB at 2560x1440,
//! 500 at 3840x2160. (Found by Baphomet's agent.)
//!
//! When there is not enough of the card's memory for everybody, Windows puts away what counts least, and what was ever drawn into counts more than all the
//! rest by itself: so the textures of the files went, which the picture is made of, and the forgotten ones stayed. What is surely over with counts least
//! instead. Nothing of it is lost, and it counts as before from the moment something is done with it again.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Bound;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

/// Nobody wrote it for so many frames: two minutes at thirty a second. (Frames and not a clock: while the game stands still, nothing grows old.)
pub(super) const OLD: u32 = 3600;
/// A picture of the frame's size that is none of the frame's is over with sooner: the frame's own are written in every one.
pub(super) const OLD_PICTURE: u32 = 1200;
/// After so many frames they are looked for again.
const EVERY: u32 = 600;
/// Written lately: within so many.
const LATELY: u32 = 600;
/// A size so many were written in lately is one of the frame's pictures, from this width on; what is square is as a rule a map of shadows or of the world.
const PICTURES: usize = 8;
const WIDE: u64 = 640;

/// Whether the card is full is looked at after so many frames, and it is when less than so much is left of what Windows gives us: what is made then
/// lies outside, and Windows leaves it there (after relaymlg, GPL-3.0-or-later).
const LOOK: u32 = 30;
const LEFT: u64 = 256 << 20;
/// So many bytes go beside the card at a time, and so many textures.
const AT_A_TIME: u64 = 32 << 20;
const FEW: usize = 16;

/// `XIAOHU_NATIVE_IDLE_TARGETS_BESIDE=1` (off by default): copy idle targets into host RAM when the card is full, and bring them back on write.
pub(super) fn idle_targets_beside() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_IDLE_TARGETS_BESIDE"))
}

/// `XIAOHU_NATIVE_STALE_SWEEP=1` (off by default): computes [`over_with`] and [`written_over_all`] in O(N log N)
/// via a descending-frame merged-interval sweep instead of O(N^2) pairwise scans.
pub(super) fn fast_sweep() -> bool {
    #[cfg(test)]
    if let Some(on) = tests::FAST_SWEEP_OVERRIDE.get() {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_STALE_SWEEP");
        if on {
            tracing::info!("PC renderer: stale target overlap checks use interval sweep (XIAOHU_NATIVE_STALE_SWEEP=1)");
        }
        on
    })
}

/// Frames since the start.
static NOW: AtomicU32 = AtomicU32::new(0);

/// A frame ended. Its number, when it is time to look for old ones.
pub(super) fn frame() -> Option<u32> {
    let now = NOW.fetch_add(1, Relaxed) + 1;
    now.is_multiple_of(EVERY).then_some(now)
}

/// The frame's number, when it is time to look whether the card is full, and it is (gated by `XIAOHU_NATIVE_IDLE_TARGETS_BESIDE=1`).
pub(super) fn full() -> Option<u32> {
    if !idle_targets_beside() {
        return None;
    }
    let now = NOW.load(Relaxed);
    (now.is_multiple_of(LOOK) && super::card::memory_used().is_some_and(|card| is_full(card, super::strayed::bytes()))).then_some(now)
}

/// Whether a card with `used` of `room` bytes is full: by what Windows says is left, or because it has moved `outside` bytes out all the same. On a card of
/// 8 GB it does so with 640 to 850 MiB left by its own word (an RTX 5060 Ti, 30 Dec 2026), and there textures lose detail from 694 on, so less than [`LEFT`]
/// is never seen. (What counts as outside while a game starts, with much of the card free, is something else.)
fn is_full([used, room]: [u64; 2], outside: u64) -> bool {
    used + LEFT > room || outside >= super::strayed::WORTH_A_WORD && used > room / 4 * 3
}

/// Those that counted least and are used again, and their bytes. Windows may have put them away meanwhile, and then the card draws in ordinary memory until
/// they are back. (An RTX 5070 drew some 60 frames of 58 to 133 ms, 29 Dec 2026, while all that was outside were 123 MiB of what counts least; 208 MiB of what
/// counts least were used again in those ten seconds.)
static AGAIN: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

pub(super) fn used_again(bytes: u64) {
    AGAIN[0].fetch_add(1, Relaxed);
    AGAIN[1].fetch_add(bytes, Relaxed);
}

/// How many that were since the start, and their MiB.
pub(super) fn again_line() -> String {
    let [n, bytes] = AGAIN.each_ref().map(|n| n.load(Relaxed));
    format!("; {n} with {} MiB of those that went first were used again", bytes >> 20)
}

/// The number of the frame that is under way.
pub(super) fn now() -> u32 {
    NOW.load(Relaxed)
}

/// A size as the one it is counted with: the second set of pictures is rounded up to 32, 3840x2176 beside a frame of 3840x2160.
fn rounded(size: [u64; 2]) -> [u64; 2] {
    size.map(|n| n.next_multiple_of(32))
}

/// When something was last done with a texture.
pub(super) struct Used {
    last: AtomicU32,
    /// It counts least.
    least: AtomicBool,
}

impl Used {
    pub(super) fn now() -> Used {
        Used { last: AtomicU32::new(NOW.load(Relaxed)), least: AtomicBool::new(false) }
    }

    /// The same for one that takes its place, beside the card or on it again. (Beside it, it counts least until something is done with it.)
    pub(super) fn of_another(last: u32, beside: bool) -> Used {
        Used { last: AtomicU32::new(last), least: AtomicBool::new(beside) }
    }

    /// Something is written into it, or copied out of it. `true`: it counted least until now.
    #[inline]
    pub(super) fn again(&self) -> bool {
        let now = NOW.load(Relaxed);
        if self.last.load(Relaxed) != now {
            self.last.store(now, Relaxed);
        }
        self.least.load(Relaxed) && self.least.swap(false, Relaxed)
    }

    pub(super) fn last(&self) -> u32 {
        self.last.load(Relaxed)
    }

    pub(super) fn is_least(&self) -> bool {
        self.least.load(Relaxed)
    }

    /// It counts least from here on. `false`: it does so already.
    pub(super) fn goes_first(&self) -> bool {
        !self.least.swap(true, Relaxed)
    }

    #[cfg(test)]
    pub(super) fn was(&self, frame: u32) {
        self.last.store(frame, Relaxed);
    }
}

pub(super) fn is_old(last: u32, now: u32) -> bool {
    now.saturating_sub(last) >= OLD
}

/// A texture: where the engine has it in its memory (0: nobody knows), how much it takes there, its size, and when it was last written.
#[derive(Clone, Copy, Debug)]
pub(super) struct Lies {
    pub(super) at: u64,
    pub(super) bytes: u64,
    pub(super) size: [u64; 2],
    pub(super) last: u32,
}

/// Which of these are no part of the picture any more:
///
/// * nobody wrote it for [`OLD`], and another was written since in the same memory of the engine's, so on the console nothing of it is left;
/// * nobody wrote it for [`OLD_PICTURE`], it is as large as the pictures a frame is made of ([`rounded`]), and is none of them. (One that is still shown, behind a
///   menu, is read once a frame.)
///
/// All others may be read without being written: maps of shadows and of the world are.
pub(super) fn over_with(all: &[Lies], now: u32) -> Vec<bool> {
    if fast_sweep() {
        over_with_sweep(all, now)
    } else {
        over_with_naive(all, now)
    }
}

fn over_with_naive(all: &[Lies], now: u32) -> Vec<bool> {
    let mut sizes: Vec<([u64; 2], usize)> = Vec::new();
    for l in all.iter().filter(|l| l.size[0] >= WIDE && l.size[0] != l.size[1] && now.saturating_sub(l.last) < LATELY) {
        match sizes.iter_mut().find(|(size, _)| *size == rounded(l.size)) {
            Some((_, n)) => *n += 1,
            None => sizes.push((rounded(l.size), 1)),
        }
    }
    let picture = |l: &Lies| l.size[0] != l.size[1] && sizes.iter().any(|&(size, n)| size == rounded(l.size) && n >= PICTURES);
    let over = |l: &Lies| l.at != 0 && all.iter().any(|o| o.last > l.last && o.at != 0 && o.at < l.at.saturating_add(l.bytes) && l.at < o.at.saturating_add(o.bytes));
    all.iter().map(|l| (now.saturating_sub(l.last) >= OLD_PICTURE && picture(l)) || (is_old(l.last, now) && over(l))).collect()
}

/// Whether another of `all` was written in this one's memory of the engine's since it was written itself: on the console nothing whole is left of it then, and
/// whoever reads it before he writes it reads somebody else's bytes. (Of what the engine did not say where or how large it is, nobody knows.)
pub(super) fn written_over(l: &Lies, all: &[Lies]) -> bool {
    let known = |l: &Lies| l.at != 0 && l.bytes != 0;
    known(l) && all.iter().any(|o| known(o) && o.last > l.last && o.at < l.at.saturating_add(l.bytes) && l.at < o.at.saturating_add(o.bytes))
}

/// Whether others of `all` were written in every byte of this one's memory since it was written itself. ([`written_over`] is content with one byte: of a large
/// texture or an array the rest can stand there still, and be read.)
pub(super) fn written_over_whole(l: &Lies, all: &[Lies]) -> bool {
    let end = l.at.saturating_add(l.bytes);
    let mut later: Vec<[u64; 2]> = all.iter().filter(|o| o.last > l.last && o.at != 0 && o.bytes != 0).map(|o| [o.at, o.at.saturating_add(o.bytes)]).collect();
    later.retain(|[from, to]| *from < end && l.at < *to);
    later.sort_unstable();
    let mut upto = l.at;
    for [from, to] in later {
        if from > upto {
            return false;
        }
        upto = upto.max(to);
    }
    l.at != 0 && l.bytes != 0 && upto >= end
}

/// Batch version of [`written_over`] (`whole == false`) or [`written_over_whole`] (`whole == true`) for every entry of `all`, in the same order.
pub(super) fn written_over_all(all: &[Lies], whole: bool) -> Vec<bool> {
    if fast_sweep() {
        written_over_sweep(all, whole)
    } else if whole {
        all.iter().map(|l| written_over_whole(l, all)).collect()
    } else {
        all.iter().map(|l| written_over(l, all)).collect()
    }
}

/// Inserts half-open `[start, end)` into a disjoint interval map.
/// When `merge_touching` is false, adjacent `[a, b)` and `[b, c)` stay separate so zero-byte point queries match pairwise `<` checks.
fn insert_interval(map: &mut BTreeMap<u64, u64>, mut start: u64, mut end: u64, merge_touching: bool) {
    if start >= end {
        return;
    }
    if let Some((&ps, &pe)) = map.range(..=start).next_back()
        && if merge_touching { pe >= start } else { pe > start }
    {
        start = ps;
        end = end.max(pe);
    }
    let covered: Vec<(u64, u64)> = if merge_touching {
        map.range(start..=end).map(|(&s, &e)| (s, e)).collect()
    } else {
        map.range(start..end).map(|(&s, &e)| (s, e)).collect()
    };
    for (s, e) in covered {
        end = end.max(e);
        map.remove(&s);
    }
    map.insert(start, end);
}

fn over_with_sweep(all: &[Lies], now: u32) -> Vec<bool> {
    let mut sizes: HashMap<[u64; 2], usize> = HashMap::new();
    for l in all.iter().filter(|l| l.size[0] >= WIDE && l.size[0] != l.size[1] && now.saturating_sub(l.last) < LATELY) {
        *sizes.entry(rounded(l.size)).or_insert(0) += 1;
    }
    let picture = |l: &Lies| l.size[0] != l.size[1] && sizes.get(&rounded(l.size)).is_some_and(|&n| n >= PICTURES);
    let mut out = vec![false; all.len()];
    let mut order: Vec<usize> = (0..all.len()).collect();
    order.sort_unstable_by_key(|&i| std::cmp::Reverse(all[i].last));
    let mut map: BTreeMap<u64, u64> = BTreeMap::new();
    let mut zeros: BTreeSet<u64> = BTreeSet::new();
    for group in order.chunk_by(|&a, &b| all[a].last == all[b].last) {
        for &i in group {
            let l = &all[i];
            if now.saturating_sub(l.last) >= OLD_PICTURE && picture(l) {
                out[i] = true;
            } else if is_old(l.last, now) && l.at != 0 {
                let end = l.at.saturating_add(l.bytes);
                out[i] = if l.bytes == 0 {
                    map.range(..l.at).next_back().is_some_and(|(_, &e)| e > l.at)
                } else if end <= l.at {
                    false
                } else {
                    map.range(..end).next_back().is_some_and(|(_, &e)| e > l.at)
                        || (l.at.saturating_add(1) < end && zeros.range((Bound::Excluded(l.at), Bound::Excluded(end))).next().is_some())
                };
            }
        }
        for &i in group {
            let l = &all[i];
            if l.at == 0 {
                continue;
            }
            if l.bytes == 0 {
                zeros.insert(l.at);
            } else {
                insert_interval(&mut map, l.at, l.at.saturating_add(l.bytes), false);
            }
        }
    }
    out
}

fn written_over_sweep(all: &[Lies], whole: bool) -> Vec<bool> {
    let mut out = vec![false; all.len()];
    let mut order: Vec<usize> = (0..all.len()).collect();
    order.sort_unstable_by_key(|&i| std::cmp::Reverse(all[i].last));
    let mut map: BTreeMap<u64, u64> = BTreeMap::new();
    for group in order.chunk_by(|&a, &b| all[a].last == all[b].last) {
        for &i in group {
            let l = &all[i];
            if l.at == 0 || l.bytes == 0 {
                continue;
            }
            let end = l.at.saturating_add(l.bytes);
            out[i] = if whole {
                end == l.at || map.range(..=l.at).next_back().is_some_and(|(_, &e)| e >= end)
            } else {
                map.range(..end).next_back().is_some_and(|(_, &e)| e > l.at)
            };
        }
        for &i in group {
            let l = &all[i];
            if l.at != 0 && l.bytes != 0 {
                insert_interval(&mut map, l.at, l.at.saturating_add(l.bytes), true);
            }
        }
    }
    out
}

/// Of which of these nothing at all is left on the console: every page behind it was written by another since. `pages`: the numbers of the pages behind one, if
/// they are all known ([`crate::system::memory::pool_pages_of`]: small ones, no more than the pool has). `since`: the frame up to which others may have lain
/// on other pages than now; what was written until then says nothing.
///
/// [`written_over`] goes by addresses, and the engine lays the same page behind several of them.
pub(super) fn buried(all: &[Lies], since: u32, pages: impl Fn(&Lies) -> Option<Box<[u64]>>) -> Vec<bool> {
    let behind: Vec<Option<Box<[u64]>>> = all.iter().map(|l| if l.at != 0 && l.bytes != 0 { pages(l) } else { None }).collect();
    // (In which frame each page was written at last, by its number.)
    let mut last = vec![0u32; behind.iter().flatten().flat_map(|pages| pages.iter()).max().map_or(0, |&most| most as usize + 1)];
    for (l, pages) in all.iter().zip(&behind) {
        for &page in pages.iter().flat_map(|pages| pages.iter()) {
            last[page as usize] = l.last.max(last[page as usize]);
        }
    }
    let gone = |l: &Lies, pages: &[u64]| !pages.is_empty() && pages.iter().all(|&page| last[page as usize] > l.last.max(since));
    all.iter().zip(&behind).map(|(l, pages)| pages.as_ref().is_some_and(|pages| gone(l, pages))).collect()
}

/// One of those that may go beside the card: its bytes, when it was last written, and how often it came back from there.
#[derive(Clone, Copy, Debug)]
pub(super) struct Idle {
    pub(super) bytes: u64,
    pub(super) last: u32,
    pub(super) back: u32,
}

/// Which of these go beside the card now: those nobody wrote for [`OLD`], the largest first. One that came back stays twice as long each time.
pub(super) fn go_beside(all: &[Idle], now: u32) -> Vec<usize> {
    let mut old: Vec<usize> = (0..all.len()).filter(|&i| now.saturating_sub(all[i].last) >= OLD << all[i].back.min(8)).collect();
    old.sort_by_key(|&i| std::cmp::Reverse(all[i].bytes));
    let mut bytes = 0;
    old.retain(|&i| {
        let goes = bytes == 0 || bytes + all[i].bytes <= AT_A_TIME;
        bytes += if goes { all[i].bytes } else { 0 };
        goes
    });
    old.truncate(FEW);
    old
}

/// These count least when the card has not enough for everybody, or as much as others that are drawn into.
pub(super) fn count(these: &[&ID3D12Resource], least: bool) {
    let Some(one) = these.first() else { return };
    if !least {
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: a plain question.
        if unsafe { one.GetDevice(&mut device) }.is_ok() && let Some(device) = device {
            super::card::stays_as_pictures(&device, these);
        }
        return;
    }
    let how = vec![D3D12_RESIDENCY_PRIORITY_MINIMUM; these.len()];
    let all: Vec<Option<ID3D12Pageable>> = these.iter().map(|r| r.cast().ok()).collect();
    let mut device: Option<ID3D12Device1> = None;
    // SAFETY: live textures with memory of their own; both lists live for the call. (If it fails they count as they did.)
    unsafe {
        if one.GetDevice(&mut device).is_ok()
            && let Some(device) = device
        {
            let _ = device.SetResidencyPriority(all.len() as u32, all.as_ptr(), how.as_ptr());
        }
    }
}

/// The frame in which the world was drawn at last, if it stands still now: the pause menu, the map. `lasts`: when each texture that is drawn into was last
/// written. More of them stopped together then than are written now. Whoever was written shortly before it is only waiting ([`waits`]): when the menu
/// closes, all of them are written in one frame. (A player's log, 29 Dec 2026: 501 with 1104 MiB were old, and 2.4 s later, in the menu, 1031 with 2370.)
///
/// Frames in a menu are short, 124 to 731 a second there, so 600 of them are over after one to five seconds.
pub(super) fn stood_still(mut lasts: Vec<u32>, now: u32) -> Option<u32> {
    /// The frame's own are written within so many frames: some take turns.
    const TOGETHER: u32 = 8;
    /// Fewer are no frame.
    const A_FRAME: usize = 40;
    lasts.sort_unstable();
    let idle = lasts.partition_point(|&last| now.saturating_sub(last) >= TOGETHER);
    let (mut most, mut stop, mut first) = (0, 0, 0);
    for (n, &last) in lasts[..idle].iter().enumerate() {
        while last - lasts[first] >= TOGETHER {
            first += 1;
        }
        if n + 1 - first >= most {
            (most, stop) = (n + 1 - first, last);
        }
    }
    (most >= A_FRAME && most > lasts.len() - idle).then_some(stop)
}

/// Whether one that was written at last in frame `last` was in use when the world stopped in frame `stop` ([`stood_still`]).
pub(super) fn waits(last: u32, stop: u32) -> bool {
    last <= stop && stop - last < LATELY
}

/// Takes those of `all` out of `found` that only wait for the world to go on ([`waits`]). `stop`: [`stood_still`]. Which ones that were.
pub(super) fn leave_waiting(found: &mut [bool], all: &[Lies], stop: Option<u32>) -> Vec<usize> {
    let Some(stop) = stop else { return Vec::new() };
    let its: Vec<usize> = all.iter().zip(&*found).enumerate().filter(|(_, (l, found))| **found && waits(l.last, stop)).map(|(n, _)| n).collect();
    its.iter().for_each(|&n| found[n] = false);
    its
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW_IS: u32 = 10 * OLD;

    fn lies(at: u64, size: [u64; 2], ago: u32) -> Lies {
        Lies { at, bytes: size[0] * size[1] * 4, size, last: NOW_IS - ago }
    }

    #[test]
    fn what_another_was_written_over_is_over_with() {
        let map = [1024, 1024];
        let all = [
            lies(0x1000_0000, map, OLD),
            // Written later, into the end of it.
            lies(0x1000_0000 + (4 << 20) - 0x1000, map, 5),
            // Behind both: nobody wrote there since.
            lies(0x1100_0000, map, 5 * OLD),
            // Written over by one that is old by now as well: that one is the last there and may be read.
            lies(0x1200_0000, map, 3 * OLD),
            lies(0x1200_0000, map, 2 * OLD),
            // Not old enough, and one whose place nobody knows.
            lies(0x1000_0000, map, OLD - 1),
            lies(0, map, 5 * OLD),
        ];
        assert_eq!(over_with(&all, NOW_IS), [true, false, false, true, false, false, false]);
    }

    #[test]
    fn an_old_picture_as_large_as_the_frames_is_over_with() {
        let (frame, other, map) = ([2560, 1440], [1920, 1080], [2048, 2048]);
        let mut all: Vec<Lies> = (0..PICTURES as u64).flat_map(|i| [lies(0, frame, 1), lies(0, map, 1), lies(0x10_0000 * i, [64, 32], 1)]).collect();
        // (Of the other size too few are written for it to be one of the frame's.)
        all.extend((1..PICTURES).map(|_| lies(0, other, 1)));
        let n = all.len();
        all.extend([lies(0, frame, OLD_PICTURE), lies(0, frame, OLD_PICTURE - 1), lies(0, map, 9 * OLD), lies(0, other, 9 * OLD), lies(0, [64, 32], 9 * OLD)]);
        let found = over_with(&all, NOW_IS);
        assert!(!found[..n].contains(&true));
        assert_eq!(found[n..], [true, false, false, false, false]);
    }

    #[test]
    fn the_second_set_is_a_little_larger_than_the_frame() {
        for (frame, set, other) in [([3840, 2160], [3840, 2176], [3840, 2208]), ([1920, 1080], [1920, 1088], [1920, 1024]), ([2560, 1440], [2560, 1440], [2560, 1472])] {
            let mut all = vec![lies(0, frame, 1); PICTURES];
            all.extend([lies(0, set, OLD_PICTURE), lies(0, set, 1), lies(0, other, OLD_PICTURE)]);
            assert_eq!(over_with(&all, NOW_IS)[PICTURES..], [true, false, false], "{frame:?}");
        }
    }

    #[test]
    fn the_worlds_pictures_wait_while_a_menu_is_open() {
        // (The world's, written in frames 995 to 1000; two maps from long before; the menu's.)
        let world = |n: u32| (0..n).map(|i| 1000 - i % 6);
        let all = |world_s: u32, menu_s: usize, now: u32| -> Vec<u32> { world(world_s).chain([100, 100]).chain(vec![now; menu_s]).collect() };
        assert_eq!(stood_still(all(200, 20, 1700), 1700), Some(1000));
        assert_eq!(stood_still(all(200, 20, 1008), 1008), Some(1000), "in whatever order they come, and soon");
        // The world is drawn: nobody waits. Nor for a few that stopped together, nor for as many as are drawn now.
        assert_eq!(stood_still(all(200, 0, 1000), 1000), None);
        assert_eq!((stood_still(all(39, 5, 1700), 1700), stood_still(all(100, 100, 1700), 1700), stood_still(Vec::new(), 1700)), (None, None, None));
        // In use when it stopped, and not: written long before, or by the menu.
        assert!(waits(1000, 1000) && waits(1000 - LATELY + 1, 1000) && !waits(1000 - LATELY, 1000) && !waits(1001, 1000));
    }

    #[test]
    fn what_waits_for_the_world_is_not_among_the_dead() {
        let at = |last: u32| Lies { at: 1, bytes: 4, size: [1024, 1024], last };
        // (One of the world's, one from long before, one of the menu's; and one of the world's nobody found.)
        let all = [at(998), at(100), at(1700), at(1000)];
        let mut found = [true, true, false, false];
        assert_eq!((leave_waiting(&mut found, &all, Some(1000)), found), (vec![0], [false, true, false, false]));
        // The world is drawn: nobody waits.
        let mut found = [true; 4];
        assert!(leave_waiting(&mut found, &all, None).is_empty() && found == [true; 4]);
    }

    #[test]
    fn a_card_is_full_when_windows_moves_things_out_of_it_too() {
        const MIB: u64 = 1 << 20;
        let full = |used: u64, room: u64, outside: u64| is_full([used * MIB, room * MIB], outside * MIB);
        // What a player's card had before frame generation came on, and with it; one that says so itself; one at the start of the game.
        assert_eq!([full(6_058, 6_927, 0), full(6_298, 6_937, 160), full(6_700, 6_937, 0), full(1_581, 7_123, 656)], [false, true, true, false]);
    }

    /// The card is full: the largest nobody wrote for long go beside it, no more at a time than a frame has room for, and one that came back stays longer.
    #[test]
    fn the_largest_old_ones_go_beside_the_card_a_few_at_a_time() {
        const MIB: u64 = 1 << 20;
        const NOW_IS: u32 = 40 * OLD;
        let idle = |mib: u64, ago: u32, back: u32| Idle { bytes: mib * MIB, last: NOW_IS - ago, back };
        let all = [idle(8, OLD, 0), idle(60, OLD - 1, 0), idle(16, 2 * OLD, 0), idle(12, OLD, 0), idle(20, OLD, 1), idle(1, 9 * OLD, 0)];
        assert_eq!(go_beside(&all, NOW_IS), [2, 3, 5], "32 MiB at a time, and what is written or came back lately stays");
        assert_eq!(go_beside(&[idle(20, 2 * OLD, 1), idle(20, 2 * OLD, 2), idle(20, 4 * OLD, 2)], NOW_IS), [0]);
        assert_eq!(go_beside(&[idle(127, OLD, 0), idle(1, OLD, 0)], NOW_IS), [0], "one goes however large it is");
        assert_eq!(go_beside(&[idle(1, OLD, 0); 40], NOW_IS).len(), 16);
        assert!(go_beside(&all[1..2], NOW_IS).is_empty());
    }

    #[test]
    fn it_counts_as_before_once_something_is_done_with_it() {
        let used = Used::now();
        assert!(!used.again() && !used.is_least());
        assert!(used.goes_first() && !used.goes_first() && used.is_least());
        assert!(used.again() && !used.again() && !used.is_least());
    }

    #[test]
    fn what_is_used_again_is_counted() {
        let before = AGAIN[1].load(Relaxed);
        used_again(5 << 20);
        assert!(AGAIN[1].load(Relaxed) >= before + (5 << 20) && again_line().ends_with("were used again"), "{}", again_line());
    }

    #[test]
    fn only_what_another_was_written_into_is_written_over() {
        let at = |at: u64, bytes: u64, last: u32| Lies { at, bytes, size: [1024, 1024], last };
        let one = at(0x1000_0000, 4 << 20, 100);
        // Its last page is enough; the page behind it is not.
        assert!(written_over(&one, &[one, at(0x1000_0000 + (4 << 20) - 0x1_0000, 1 << 20, 101)]));
        assert!(!written_over(&one, &[one, at(0x1000_0000 + (4 << 20), 1 << 20, 101)]));
        // Written before it, or in the same frame.
        assert!(!written_over(&one, &[one, at(0x1000_0000, 4 << 20, 99), at(0x1000_0000, 4 << 20, 100)]));
        // Nobody knows where the other lies, or how large either is.
        assert!(!written_over(&one, &[at(0, u64::MAX, 101), at(0x1000_0000, 0, 101)]));
        assert!(!written_over(&at(0x1000_8000, 0, 100), &[at(0x1000_0000, 4 << 20, 101)]));
    }

    #[test]
    fn what_others_were_written_into_in_part_is_not_written_over_whole() {
        const MIB: u64 = 1 << 20;
        let at = |at: u64, bytes: u64, last: u32| Lies { at, bytes, size: [1024, 1024], last };
        let one = at(0x1000_0000, 4 * MIB, 100);
        // One page of it, for which the other rule gives all of it up.
        let page = at(0x1000_0000 + 4 * MIB - 0x1_0000, MIB, 101);
        assert!(written_over(&one, &[one, page]) && !written_over_whole(&one, &[one, page]));
        // Two together, whatever their order, but for a hole between them.
        let [first, second] = [at(0x1000_0000 - MIB, 3 * MIB, 105), at(0x1000_0000 + 2 * MIB, 3 * MIB, 101)];
        assert!(written_over_whole(&one, &[second, one, first]));
        assert!(!written_over_whole(&one, &[at(0x1000_0000 + 2 * MIB + 0x1_0000, 3 * MIB, 101), one, first]));
        // Written before it, or nobody knows where or how large.
        assert!(!written_over_whole(&one, &[one, at(0x1000_0000, 4 * MIB, 100), at(0, u64::MAX, 101)]));
        assert!(!written_over_whole(&at(0, 4 * MIB, 1), &[at(0x1000_0000, 4 * MIB, 101)]) && !written_over_whole(&at(0x1000_0000, 0, 1), &[one]));
    }

    #[test]
    fn a_target_is_buried_when_others_were_written_on_all_of_its_pages() {
        let at = |at: u64, last: u32| Lies { at, bytes: 4, size: [1024, 1024], last };
        // (Each at an address of its own; the pages say who lies over whom.)
        let pages = |l: &Lies| -> Option<Box<[u64]>> {
            let these: &[u64] = match l.at {
                1 => &[1, 2, 3, 4],
                2 => &[1, 2],
                3 => &[3, 4, 5],
                4 => &[9],
                _ => return None,
            };
            Some(these.into())
        };
        let of = |all: &[Lies]| buried(all, 0, pages);
        assert_eq!(of(&[at(1, 100), at(2, 101), at(3, 101), at(4, 5)]), [true, false, false, false], "two together cover the first");
        // One half is left, or the other was written before it, or in the same frame.
        let first = |all: &[Lies]| of(all)[0];
        assert!(!first(&[at(1, 100), at(2, 101)]) && !first(&[at(1, 100), at(2, 101), at(3, 99)]) && !first(&[at(1, 100), at(2, 101), at(3, 100)]));
        // Whoever lies under a larger one, though that is old by now.
        assert_eq!(of(&[at(2, 7), at(1, 8)]), [true, false]);
        // The pages came to lie as they do in frame 101: what was written until then may have been elsewhere.
        let two = [at(1, 100), at(2, 102), at(3, 102)];
        assert_eq!((buried(&two, 101, pages)[0], buried(&two, 102, pages)[0]), (true, false));
        // Nobody knows its pages, its address or its size.
        assert_eq!(of(&[at(7, 1), at(0, 1), Lies { bytes: 0, ..at(1, 1) }, at(1, 9)]), [false; 4]);
    }

    thread_local! {
        pub(super) static FAST_SWEEP_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    }

    #[test]
    fn sweep_matches_naive_on_thousands_of_rows() {
        if std::env::var_os("XIAOHU_NATIVE_STALE_SWEEP").is_none() {
            assert!(!fast_sweep());
        }
        let now = 20 * OLD;
        let mut seed: u64 = 0x51a7_e501_2345_6789;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let sizes: [[u64; 2]; 6] = [[2560, 1440], [2560, 1448], [1920, 1080], [1024, 1024], [512, 512], [64, 32]];
        let mut rows: Vec<Lies> = Vec::with_capacity(3_020);
        // Edge cases: touching intervals, zero-byte probes, unknown addresses, u64::MAX saturation, equal frames.
        rows.extend([
            Lies { at: 0x1000, bytes: 0x1000, size: [1024, 1024], last: now - OLD },
            Lies { at: 0x2000, bytes: 0x1000, size: [1024, 1024], last: now - OLD },
            Lies { at: 0x2000, bytes: 0, size: [1024, 1024], last: now - 2 * OLD },
            Lies { at: 0x1800, bytes: 0, size: [1024, 1024], last: now - 2 * OLD },
            Lies { at: 0x1400, bytes: 0x1000, size: [1024, 1024], last: now - 3 * OLD },
            Lies { at: 0x1800, bytes: 0, size: [1024, 1024], last: now - 5 },
            Lies { at: 0, bytes: 0x4000, size: [2560, 1440], last: now - OLD_PICTURE },
            Lies { at: u64::MAX, bytes: 64, size: [1024, 1024], last: now - 2 * OLD },
            Lies { at: u64::MAX - 16, bytes: 64, size: [1024, 1024], last: now - 2 * OLD },
            Lies { at: u64::MAX - 32, bytes: 64, size: [1024, 1024], last: now - 10 },
        ]);
        for i in 0..3_000usize {
            let r0 = next();
            let r1 = next();
            let at = if r0 % 19 == 0 { 0 } else { 0x1000_0000 + ((r0 >> 8) % 256) * 0x1_0000 };
            let bytes = if r1 % 23 == 0 { 0 } else { (1 + ((r1 >> 8) % 16)) * 0x1_0000 };
            let size = sizes[(r0 as usize >> 24) % sizes.len()];
            let ago = match i % 5 {
                0 => (r1 as u32) % LATELY,
                1 => OLD_PICTURE + ((r1 as u32) % OLD),
                2 => OLD + ((r1 as u32) % (4 * OLD)),
                3 => 3 * OLD + ((r1 as u32) % 32),
                _ => (r1 as u32) % (6 * OLD),
            };
            rows.push(Lies { at, bytes, size, last: now.saturating_sub(ago) });
        }
        let old_over = over_with_naive(&rows, now);
        let new_over = over_with_sweep(&rows, now);
        assert_eq!(new_over, old_over);
        let old_written: Vec<bool> = rows.iter().map(|l| written_over(l, &rows)).collect();
        let new_written = written_over_sweep(&rows, false);
        assert_eq!(new_written, old_written);
        let old_whole: Vec<bool> = rows.iter().map(|l| written_over_whole(l, &rows)).collect();
        let new_whole = written_over_sweep(&rows, true);
        assert_eq!(new_whole, old_whole);
        assert!(new_over.contains(&true) && new_over.contains(&false));
        assert!(new_written.contains(&true) && new_written.contains(&false));
        assert!(new_whole.contains(&true) && new_whole.contains(&false));
        let prev = FAST_SWEEP_OVERRIDE.replace(Some(false));
        assert_eq!(over_with(&rows, now), old_over);
        assert_eq!(written_over_all(&rows, false), old_written);
        assert_eq!(written_over_all(&rows, true), old_whole);
        FAST_SWEEP_OVERRIDE.set(Some(true));
        assert_eq!(over_with(&rows, now), old_over);
        assert_eq!(written_over_all(&rows, false), old_written);
        assert_eq!(written_over_all(&rows, true), old_whole);
        FAST_SWEEP_OVERRIDE.set(prev);
    }
}
