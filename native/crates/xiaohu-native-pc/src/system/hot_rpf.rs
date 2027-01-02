//! In-memory cache of hot repeated `.rpf` archive streams (`XIAOHU_NATIVE_RPF_RAM_MB`, off by default).
//!
//! In fast driving the engine asks for the same archive pieces multiple times (in 2 minutes at 122 km/h: 38.1 GiB read from 15.0 GiB unique;
//! 23.1 GiB are repeats in 6.3 GiB unique, and 2–3 GiB in RAM can spare ~40–50 % of all archive unpacking with zero bytes on the drive).
//!
//! **Safety:**
//! - Only read-only game `.rpf` `Packing::Stream` pieces (no `shaders.rpf`, no `mods\`, no `file.each_by_itself()`, no `file.others`).
//! - Keyed by `prepared::id` (file plain name, size, write time, offset, stored & unpacked lengths, packing).
//! - Disabled and cleared at once if a late mod/scanner writes over Windows' `ReadFile`/`NtReadFile` (`file_reads::is_written_over`).
//! - Only active when the PC has >= 8 GiB free RAM. A thread of its own looks once a second, whether or not anything is read: below 8 GiB free the cache gets smaller, below 6 all of it
//!   goes. It goes at once, too, where Windows refused memory to anybody of us (`refused::gives`; for the game's own and the card's `render::promise::refused`), and stays away for a minute.
//! - Uses 2-hit admission so one-shot streaming reads never thrash hot repeated pieces.
//!
//! `XIAOHU_NATIVE_PC_RPF_OFTEN=1` (a part of `engine/parts.rs`, off until measured) puts it in place as `auto` does, unless `XIAOHU_NATIVE_RPF_RAM_MB` says something else,
//! and lets what is asked for seldom go first: a piece stays for as many more rounds of the line as it was asked for, up to [`ROUNDS`]. It can take turns in one run:
//! while it is held off nothing is given out, so everything is unpacked as without it. Pieces are laid in all the same, or it would begin each turn with what was
//! asked for a minute ago: so the turns say what the pieces that are there spare, not what laying them in costs. That is in both halves.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::Thread;
use std::time::{Duration, Instant};

use super::file_reads;
use super::prepared::{self, Id};
use super::ram::{self, Ram};
use super::reads::{Packing, Read, Source};
use crate::engine::parts::RPF_OFTEN;

use zlib_rs::crc32::crc32;

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
const SHARDS: usize = 16;
/// Largest single archive piece kept in RAM (16 MiB).
const MAX_PIECE: usize = 16 << 20;
/// Explicit cap bounds: 64 MiB ..= 3 GiB.
const MIN_CAP: u64 = 64 * MIB;
const MAX_CAP: u64 = 3 * GIB;
/// What `auto` takes beside a store of prepared archives: that is asked first, and leaves the small pieces and what was never prepared.
const BESIDE_THE_STORE: u64 = 512 * MIB;
/// Minimum OS free RAM required to keep entries in RAM.
const MIN_FREE: u64 = 8 * GIB;
const RECOVER_FREE: u64 = 9 * GIB;
const DROP_FREE: u64 = 6 * GIB;
const DROP_PROMISE: u64 = 4 * GIB;
const MIN_PROMISE: u64 = 6 * GIB;
/// Only from here on it grows again: what it takes is promised to it, too, and it would take, give back and take the same for ever.
const RECOVER_PROMISE: u64 = 7 * GIB;
/// How many recent piece Ids each shard remembers for 2-hit admission (16 * 16,384 = 262,144 Ids, ~4 MiB).
const SEEN_PER_SHARD: usize = 16_384;
/// So often somebody looks how much memory there is.
const LOOKS_EVERY: Duration = Duration::from_secs(1);
/// So long (ms) nothing is kept after all of it went: because little was free, and because Windows refused somebody memory.
const COOLDOWN_MS: u64 = 30_000;
const REFUSED_MS: u64 = 60_000;
/// The most rounds of the line a piece can have before it by being asked for ([`HotRpf::often`]).
const ROUNDS: u8 = 7;

static ON: AtomicBool = AtomicBool::new(false);
static HOT: OnceLock<HotRpf> = OnceLock::new();
/// The thread that looks after the memory ([`HotRpf::look_after`]).
static LOOKS: OnceLock<Thread> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Off,
    Auto,
    Fixed(u64),
}

fn parse_choice(said: Option<&str>) -> Choice {
    let Some(text) = said.map(str::trim).filter(|text| !text.is_empty()) else {
        return Choice::Off;
    };
    if text.eq_ignore_ascii_case("auto") {
        return Choice::Auto;
    }
    match text.parse::<u64>() {
        Ok(0) | Err(_) => Choice::Off,
        Ok(mib) => Choice::Fixed((mib.saturating_mul(MIB)).clamp(MIN_CAP, MAX_CAP)),
    }
}

/// The most `auto` takes on a PC with so much memory. What is free as the game starts says little: some 10 GiB of that are the game's own a minute later. (Nothing with 16 GB or less:
/// `small_pc`. Windows says a little less than what is built in.)
fn most_for(all: u64) -> u64 {
    match all / GIB {
        0..28 => GIB,
        28..44 => 2 * GIB,
        _ => 3 * GIB,
    }
}

/// Configured RAM cap from `choice` and current host memory (`0` when the PC does not have >= 8 GiB to spare).
fn choose_cap(choice: Choice, ram: Option<Ram>, small_pc: bool) -> u64 {
    let Some(ram) = ram else { return 0 };
    if ram.all == 0 || ram.free < MIN_FREE || ram.promise < MIN_PROMISE {
        return 0;
    }
    match choice {
        Choice::Off => 0,
        Choice::Auto => {
            if small_pc {
                return 0;
            }
            let by_free = if ram.free >= 16 * GIB {
                3 * GIB
            } else if ram.free >= 12 * GIB {
                2 * GIB
            } else {
                GIB
            };
            by_free.min(most_for(ram.all))
        }
        Choice::Fixed(bytes) => bytes,
    }
}

struct Entry {
    data: Arc<[u8]>,
    /// The sum over them. (It is held against them whenever they are given out: what went bad in the PC's memory is unpacked anew.)
    sum: u32,
    /// When it was asked for last.
    stamp: u64,
    /// So many rounds of the line it still has before it. (Nought without [`HotRpf::often`].)
    rounds: u8,
}

#[derive(Default)]
struct Shard {
    entries: HashMap<Id, Entry>,
    /// Each entry once, with the stamp it had when it was put here ([`Shard::evict_for`]).
    order: VecDeque<(Id, u64)>,
    seen: HashSet<Id>,
    seen_ring: VecDeque<Id>,
    bytes: usize,
    clock: u64,
    drop_epoch: u64,
}

impl Shard {
    /// Drops all cached payloads and metadata without allocating (safe inside `refused::gives`).
    fn clear_no_alloc(&mut self) -> usize {
        let freed = self.bytes;
        let _ = std::mem::take(&mut self.entries);
        let _ = std::mem::take(&mut self.order);
        let _ = std::mem::take(&mut self.seen);
        let _ = std::mem::take(&mut self.seen_ring);
        self.bytes = 0;
        self.clock = 0;
        freed
    }

    fn sync_drop(&mut self, epoch: u64, used: &AtomicU64) {
        if self.drop_epoch != epoch {
            let freed = self.clear_no_alloc();
            self.drop_epoch = epoch;
            if freed > 0 {
                used.fetch_sub(freed as u64, Relaxed);
            }
        }
    }

    /// Evicts least-recently-used entries until `self.bytes + need <= cap`. Returns `(evicted_count, freed_bytes)`.
    /// (One that was asked for since it was put into the line goes to its end once more. So a hit writes one number, and the line is never longer than there are entries.
    /// So does one that has rounds before it, for one of them: each time it was asked for gave it one, so in all there are no more steps here than there were hits.)
    fn evict_for(&mut self, cap: usize, need: usize) -> (u64, usize) {
        let (mut evicted, mut freed) = (0u64, 0usize);
        while self.bytes.saturating_add(need) > cap {
            let Some((cand, stamp)) = self.order.pop_front() else {
                // (Fallback if queue emptied out of sync: clear remaining entries safely.)
                let rest = self.entries.len() as u64;
                freed += self.bytes;
                evicted += rest;
                self.entries.clear();
                self.bytes = 0;
                break;
            };
            let again = self.entries.get_mut(&cand).filter(|entry| entry.stamp != stamp || entry.rounds > 0).map(|entry| {
                entry.rounds = entry.rounds.saturating_sub(1);
                entry.stamp
            });
            if let Some(now) = again {
                self.order.push_back((cand, now));
            } else if let Some(removed) = self.entries.remove(&cand) {
                let len = removed.data.len();
                self.bytes -= len;
                freed += len;
                evicted += 1;
            }
        }
        (evicted, freed)
    }
}

struct HotRpf {
    /// Configured maximum bytes (never exceeded).
    configured: u64,
    /// What is asked for often stays longer, and it takes turns ([`RPF_OFTEN`]).
    often: bool,
    /// Current active cap (shrinks or drops to 0 when OS memory gets short).
    cap_bytes: AtomicU64,
    used_bytes: AtomicU64,
    drop_epoch: AtomicU64,
    off: AtomicBool,
    checked_mods: AtomicBool,
    began: Instant,
    /// Until then (ms since `began`) it does not grow.
    rests_until_ms: AtomicU64,
    shards: [Mutex<Shard>; SHARDS],
    asks: AtomicU64,
    asked_bytes: AtomicU64,
    hits: AtomicU64,
    saved_bytes: AtomicU64,
    evicted: AtomicU64,
    drops: AtomicU64,
    /// Pieces that were not what was laid in.
    spoilt: AtomicU64,
}

impl HotRpf {
    fn new(configured: u64) -> HotRpf {
        HotRpf {
            configured,
            often: false,
            cap_bytes: AtomicU64::new(configured),
            used_bytes: AtomicU64::new(0),
            drop_epoch: AtomicU64::new(0),
            off: AtomicBool::new(false),
            checked_mods: AtomicBool::new(false),
            began: Instant::now(),
            rests_until_ms: AtomicU64::new(0),
            shards: std::array::from_fn(|_| Mutex::default()),
            asks: AtomicU64::new(0),
            asked_bytes: AtomicU64::new(0),
            hits: AtomicU64::new(0),
            saved_bytes: AtomicU64::new(0),
            evicted: AtomicU64::new(0),
            drops: AtomicU64::new(0),
            spoilt: AtomicU64::new(0),
        }
    }

    fn shard_of(&self, id: Id) -> &Mutex<Shard> {
        &self.shards[(id.to_bytes()[0] as usize) & (SHARDS - 1)]
    }

    fn id_of(&self, read: &Read) -> Option<Id> {
        if self.off.load(Relaxed) {
            return None;
        }
        let Source::File(file, at) = read.from else { return None };
        if read.packing != Packing::Stream || read.to == 0 || read.bytes == 0 || file.each_by_itself() || file.others || !prepared::is_game_rpf(&file.name) {
            return None;
        }
        if !self.checked_mods.load(Relaxed) && !self.checked_mods.swap(true, Relaxed) {
            file_reads::look_again();
            if file.each_by_itself() {
                return None;
            }
        }
        if !cfg!(test) && (file_reads::is_written_over() || file_reads::came_with_mods()) {
            if !self.off.swap(true, Relaxed) {
                tracing::info!("files: another program has a hand in how files are read: in-memory archive cache is off");
                self.drop_all_no_alloc();
            }
            return None;
        }
        prepared::id(file, at, read.stored, read.bytes, Packing::Stream)
    }

    /// It went bad where it lay: it goes, and is unpacked anew.
    fn is_spoilt(&self, id: Id, data: &Arc<[u8]>) {
        let mut shard = self.shard_of(id).lock().unwrap_or_else(|e| e.into_inner());
        // (Somebody else may have found that out already, and a good one may be there again.)
        if !shard.entries.get(&id).is_some_and(|entry| Arc::ptr_eq(&entry.data, data)) {
            return;
        }
        shard.entries.remove(&id);
        shard.order.retain(|(other, _)| *other != id);
        shard.bytes -= data.len();
        self.used_bytes.fetch_sub(data.len() as u64, Relaxed);
        self.spoilt.fetch_add(1, Relaxed);
    }

    /// Whether it is here just now. (Nothing is counted, and it does not stay longer for that.)
    fn has(&self, read: &Read) -> bool {
        if self.cap_bytes.load(Relaxed) == 0 || self.is_held() {
            return false;
        }
        let Some(id) = self.id_of(read) else { return false };
        let shard = self.shard_of(id).lock().unwrap_or_else(|e| e.into_inner());
        shard.drop_epoch == self.drop_epoch.load(Relaxed) && shard.entries.contains_key(&id)
    }

    /// Whether it gives nothing out just now, for it takes turns with unpacking everything. (What is there stays, and what is unpacked is laid in.)
    fn is_held(&self) -> bool {
        self.often && !RPF_OFTEN.works()
    }

    fn get(&self, read: &Read, out: &mut [u8]) -> Option<usize> {
        if self.is_held() {
            return None;
        }
        let id = self.id_of(read)?;
        self.asks.fetch_add(1, Relaxed);
        self.asked_bytes.fetch_add(u64::from(read.bytes), Relaxed);
        if self.cap_bytes.load(Relaxed) == 0 {
            return None;
        }
        let (data, sum) = {
            let mut shard = self.shard_of(id).lock().unwrap_or_else(|e| e.into_inner());
            shard.sync_drop(self.drop_epoch.load(Relaxed), &self.used_bytes);
            let clock = shard.clock.wrapping_add(1);
            shard.clock = clock;
            let entry = shard.entries.get_mut(&id)?;
            entry.stamp = clock;
            if self.often {
                entry.rounds = (entry.rounds + 1).min(ROUNDS);
            }
            (Arc::clone(&entry.data), entry.sum)
        };
        let n = data.len();
        if n > out.len() {
            return None;
        }
        if crc32(0, &data) != sum {
            self.is_spoilt(id, &data);
            return None;
        }
        out[..n].copy_from_slice(&data);
        out[n..].fill(0);
        self.hits.fetch_add(1, Relaxed);
        self.saved_bytes.fetch_add(n as u64, Relaxed);
        Some(n)
    }

    fn put(&self, read: &Read, bytes: &[u8]) {
        let Some(id) = self.id_of(read) else { return };
        let cap = self.cap_bytes.load(Relaxed);
        let shard_cap = (cap as usize) / SHARDS;
        if shard_cap == 0 || bytes.is_empty() || bytes.len() > MAX_PIECE || bytes.len() > shard_cap {
            return;
        }
        // Phase 1: check 2-hit admission under lock (zero payload copy for 1x reads).
        let epoch = self.drop_epoch.load(Relaxed);
        let should_admit = super::reads::ahead(|| {
            let mut shard = self.shard_of(id).lock().unwrap_or_else(|e| e.into_inner());
            shard.sync_drop(epoch, &self.used_bytes);
            if shard.entries.contains_key(&id) {
                false
            } else if shard.seen.contains(&id) {
                true
            } else {
                if shard.seen_ring.len() >= SEEN_PER_SHARD
                    && let Some(old) = shard.seen_ring.pop_front()
                {
                    shard.seen.remove(&old);
                }
                if shard.seen.insert(id) {
                    shard.seen_ring.push_back(id);
                }
                false
            }
        });
        if !should_admit {
            return;
        }
        // Phase 2: copy payload outside the shard lock.
        let data: Arc<[u8]> = Arc::from(bytes);
        let sum = crc32(0, bytes);
        // Phase 3: evict LRU and insert under lock (re-check cap/drop generation).
        super::reads::ahead(|| self.lay_in(id, data, sum, epoch));
    }

    /// `epoch`: how often everything had gone when this was found worth keeping.
    fn lay_in(&self, id: Id, data: Arc<[u8]>, sum: u32, epoch: u64) {
        let len = data.len();
        let mut shard = self.shard_of(id).lock().unwrap_or_else(|e| e.into_inner());
        let now_epoch = self.drop_epoch.load(Relaxed);
        shard.sync_drop(now_epoch, &self.used_bytes);
        let now_cap = (self.cap_bytes.load(Relaxed) as usize) / SHARDS;
        if now_epoch != epoch || now_cap < len || shard.entries.contains_key(&id) {
            return;
        }
        let (evicted, freed) = shard.evict_for(now_cap, len);
        if freed > 0 {
            self.used_bytes.fetch_sub(freed as u64, Relaxed);
        }
        if evicted > 0 {
            self.evicted.fetch_add(evicted, Relaxed);
        }
        let clock = shard.clock.wrapping_add(1);
        shard.clock = clock;
        shard.entries.insert(id, Entry { data, sum, stamp: clock, rounds: 0 });
        shard.order.push_back((id, clock));
        shard.bytes += len;
        self.used_bytes.fetch_add(len as u64, Relaxed);
    }

    /// From now on nothing is kept, and what is there counts as gone. (Three numbers are written: anybody may do that, whatever lock is in his hands.)
    fn closes(&self) -> u64 {
        self.cap_bytes.store(0, Relaxed);
        let epoch = self.drop_epoch.fetch_add(1, Relaxed).wrapping_add(1);
        self.drops.fetch_add(1, Relaxed);
        epoch
    }

    /// Gives back what counts as gone, of every shard, also of those that were in somebody's hands when the rest went: nobody else comes by there while nothing is kept. (It waits
    /// for their locks, so only the thread that looks after the memory does it. What is to be freed is freed behind the lock.)
    fn finish_drop(&self) {
        for shard in &self.shards {
            let gone = super::reads::ahead(|| {
                let mut shard = shard.lock().unwrap_or_else(|e| e.into_inner());
                let epoch = self.drop_epoch.load(Relaxed);
                (shard.drop_epoch != epoch).then(|| std::mem::replace(&mut *shard, Shard { drop_epoch: epoch, ..Shard::default() }))
            });
            if let Some(gone) = gone.filter(|gone| gone.bytes > 0) {
                self.used_bytes.fetch_sub(gone.bytes as u64, Relaxed);
            }
        }
    }

    fn now_ms(&self) -> u64 {
        self.began.elapsed().as_millis() as u64
    }

    /// Windows refused somebody memory: for a while it does not grow again, however much is free by the numbers.
    fn rests(&self) {
        self.rests_until_ms.fetch_max(self.now_ms().saturating_add(REFUSED_MS), std::sync::atomic::Ordering::SeqCst);
    }

    /// What the thread of [`install`] does for as long as the game runs. (The threads that read cannot do it: when everything comes from here, when the game stands in a menu or
    /// behind another program, nothing is unpacked, and that other program may be what wants the memory.)
    fn look_after(&self) {
        let mut open = true;
        loop {
            // (Whoever was refused memory wakes it.)
            std::thread::park_timeout(LOOKS_EVERY);
            self.finish_drop();
            if self.off.load(Relaxed) {
                return;
            }
            let Some(ram) = ram::now() else { continue };
            self.apply_ram(ram, self.now_ms());
            self.finish_drop();
            let cap = self.cap_bytes.load(Relaxed);
            if open != (cap > 0) {
                open = cap > 0;
                let (free, promise, drops) = (ram.free / MIB, ram.promise / MIB, self.drops.load(Relaxed));
                if open {
                    tracing::info!("files: in-memory archive cache may keep up to {} MiB again ({free} MiB free, {promise} MiB to promise)", cap / MIB);
                } else {
                    tracing::info!("files: in-memory archive cache gave everything back ({free} MiB free, {promise} MiB to promise; {drops} drops so far)");
                }
            }
        }
    }

    /// Drops every cached payload immediately with zero allocations and non-blocking `try_lock`.
    fn drop_all_no_alloc(&self) {
        let epoch = self.closes();
        self.clear_shards_no_alloc(epoch);
    }

    fn clear_shards_no_alloc(&self, epoch: u64) {
        for shard in &self.shards {
            if let Ok(mut guard) = shard.try_lock() {
                let freed = guard.clear_no_alloc();
                guard.drop_epoch = epoch;
                if freed > 0 {
                    self.used_bytes.fetch_sub(freed as u64, Relaxed);
                }
            }
        }
    }

    fn trim_to(&self, target: u64) {
        self.cap_bytes.fetch_min(target, Relaxed);
        let shard_cap = (target as usize) / SHARDS;
        let epoch = self.drop_epoch.load(Relaxed);
        for shard in &self.shards {
            // (The threads that read stand at this lock: whoever has it does not stand behind the game's.)
            super::reads::ahead(|| {
                if let Ok(mut guard) = shard.try_lock() {
                    guard.sync_drop(epoch, &self.used_bytes);
                    if guard.bytes > shard_cap {
                        let (evicted, freed) = guard.evict_for(shard_cap, 0);
                        if freed > 0 {
                            self.used_bytes.fetch_sub(freed as u64, Relaxed);
                        }
                        if evicted > 0 {
                            self.evicted.fetch_add(evicted, Relaxed);
                        }
                    }
                }
            });
        }
    }

    fn apply_ram(&self, ram: Ram, now_ms: u64) {
        let (used, cap) = (self.used_bytes.load(Relaxed), self.cap_bytes.load(Relaxed));
        if ram.free < DROP_FREE || ram.promise < DROP_PROMISE {
            if cap != 0 || used != 0 {
                self.drop_all_no_alloc();
            }
            self.rests_until_ms.fetch_max(now_ms.saturating_add(COOLDOWN_MS), Relaxed);
            return;
        }
        if now_ms < self.rests_until_ms.load(Relaxed) {
            if cap != 0 || used != 0 {
                self.drop_all_no_alloc();
            }
            return;
        }
        // (What there would be without the cache, less what is to stay for everybody else: of the memory itself, and of what Windows can still promise.)
        let fits = |free: u64, promise: u64| {
            let by_free = ram.free.saturating_add(used).saturating_sub(free);
            by_free.min(ram.promise.saturating_add(used).saturating_sub(promise)).min(self.configured)
        };
        if ram.free < MIN_FREE || ram.promise < MIN_PROMISE {
            // (Never more than it was: it may be resting.)
            self.trim_to(fits(MIN_FREE - GIB, MIN_PROMISE - GIB).min(cap));
        } else if ram.free >= RECOVER_FREE && ram.promise >= RECOVER_PROMISE {
            let target = fits(MIN_FREE, MIN_PROMISE);
            if target > cap
                && self.cap_bytes.compare_exchange(cap, target, std::sync::atomic::Ordering::SeqCst, Relaxed).is_ok()
                && now_ms < self.rests_until_ms.load(std::sync::atomic::Ordering::SeqCst)
            {
                self.cap_bytes.store(0, Relaxed);
            }
        }
    }

    fn line(&self) -> String {
        let asks = self.asks.load(Relaxed);
        let hits = self.hits.load(Relaxed);
        let saved_b = self.saved_bytes.load(Relaxed);
        let asked_b = self.asked_bytes.load(Relaxed);
        let saved = saved_b as f64 / MIB as f64;
        let asked_mib = asked_b as f64 / MIB as f64;
        let used = self.used_bytes.load(Relaxed) as f64 / MIB as f64;
        let cap = self.cap_bytes.load(Relaxed) as f64 / MIB as f64;
        let evicted = self.evicted.load(Relaxed);
        let drops = self.drops.load(Relaxed);
        let spoilt = match self.spoilt.load(Relaxed) {
            0 => String::new(),
            n => format!(", {n} went bad in memory"),
        };
        format!(
            "; rpf ram: {hits} of {asks} ({} %), {saved:.1} of {asked_mib:.1} MiB ({} %), {used:.1}/{cap:.1} MiB used ({evicted} evicted, {drops} drops{spoilt})",
            hits * 100 / asks.max(1),
            saved_b * 100 / asked_b.max(1)
        )
    }
}

/// What is to be done: as `XIAOHU_NATIVE_RPF_RAM_MB` says, and as `auto` where it says nothing and [`RPF_OFTEN`] is wanted.
fn choice_with(said: Option<&str>, often: bool) -> Choice {
    match said.map(str::trim).filter(|said| !said.is_empty()) {
        None if often => Choice::Auto,
        said => parse_choice(said),
    }
}

/// Initializes the in-memory archive cache if `XIAOHU_NATIVE_RPF_RAM_MB` is set, or [`RPF_OFTEN`] is wanted, and the PC has >= 8 GiB free RAM.
pub(super) fn install() {
    let often = RPF_OFTEN.wanted();
    let choice = choice_with(std::env::var("XIAOHU_NATIVE_RPF_RAM_MB").ok().as_deref(), often);
    if choice == Choice::Off {
        if often {
            RPF_OFTEN.is_not("XIAOHU_NATIVE_RPF_RAM_MB says that nothing is to stay in memory");
        }
        return;
    }
    let now = ram::now();
    let cap = choose_cap(choice, now, ram::is_small());
    // (What is prepared is read through Windows' memory for files, which keeps it there unpacked: the same bytes are not to be in memory twice.)
    let store = || xiaohu_native_core::switch::on("XIAOHU_NATIVE_TEXTURES_AHEAD") && xiaohu_native_core::switch::on("XIAOHU_NATIVE_TEXTURES_AHEAD_RPF");
    let cap = if choice == Choice::Auto && store() { cap.min(BESIDE_THE_STORE) } else { cap };
    if cap == 0 {
        tracing::info!(
            "files: in-memory archive cache stays off (needs >= 8 GiB free RAM; free {} MiB)",
            now.map_or(0, |r| r.free / MIB)
        );
        if often {
            RPF_OFTEN.is_not("this PC has no memory to spare for it (16 GB or less, or under 8 GiB free)");
        }
        return;
    }
    if HOT.set(HotRpf { often, ..HotRpf::new(cap) }).is_err() {
        return;
    }
    let looks = std::thread::Builder::new().name("pc-rpf-ram".into()).spawn(|| {
        super::cores::background();
        if let Some(hot) = HOT.get() {
            hot.look_after();
        }
    });
    match looks {
        Ok(thread) => {
            let _ = LOOKS.set(thread.thread().clone());
            ON.store(true, Relaxed);
            if often {
                RPF_OFTEN.is_there("what the archives give most often stays unpacked in memory");
            }
            let by = if often { "what is asked for often stays longer, XIAOHU_NATIVE_PC_RPF_OFTEN" } else { "XIAOHU_NATIVE_RPF_RAM_MB" };
            tracing::info!("files: in-memory archive cache active up to {} MiB ({by})", cap / MIB);
        }
        // (Without anybody who gives the memory back none is taken.)
        Err(why) => {
            tracing::warn!("files: in-memory archive cache stays off, for nobody can look after its memory: {why}");
            if often {
                RPF_OFTEN.is_not("nobody can look after its memory");
            }
        }
    }
}

#[inline]
pub(super) fn is_on() -> bool {
    ON.load(Relaxed)
}

pub(super) fn get(read: &Read, out: &mut [u8]) -> Option<usize> {
    HOT.get()?.get(read, out)
}

/// Whether [`get`] would have it just now.
pub(super) fn has(read: &Read) -> bool {
    HOT.get().is_some_and(|hot| hot.has(read))
}

pub(super) fn put(read: &Read, bytes: &[u8]) {
    if let Some(hot) = HOT.get() {
        hot.put(read, bytes);
    }
}

/// Immediate zero-allocation drop for `xiaohu_native_core::refused::gives`.
pub(crate) fn drop_all() {
    if let Some(hot) = HOT.get() {
        hot.rests();
        if hot.cap_bytes.load(Relaxed) != 0 {
            hot.drop_all_no_alloc();
            wakes();
        } else if hot.used_bytes.load(Relaxed) != 0 {
            let epoch = hot.drop_epoch.fetch_add(1, Relaxed).wrapping_add(1);
            hot.clear_shards_no_alloc(epoch);
            wakes();
        }
    }
}

/// The same for whoever draws a frame or holds a lock others wait for (`render::promise::refused`): the memory goes back at once, but by the thread that looks after it, for some gigabytes
/// in small pieces take a while. (No memory is asked for, and nothing is waited for.)
pub(crate) fn let_go() {
    if let Some(hot) = HOT.get() {
        hot.rests();
        if hot.cap_bytes.load(std::sync::atomic::Ordering::SeqCst) != 0 || hot.used_bytes.load(Relaxed) != 0 {
            hot.closes();
            wakes();
        }
    }
}

fn wakes() {
    if let Some(looks) = LOOKS.get() {
        looks.unpark();
    }
}

pub(super) fn line() -> String {
    HOT.get().filter(|_| is_on()).map_or_else(String::new, HotRpf::line)
}

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::time::Duration;

    use super::super::files::File;
    use super::super::files::tests::{Folder, bytes, stream};
    use super::*;

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain([0]).collect()
    }

    fn open_as(folder: &Folder, disk: &str, name: &str, data: &[u8]) -> &'static File {
        let path = folder.0.join(disk);
        std::fs::write(&path, data).unwrap();
        Box::leak(Box::new(File::open(&wide(&path), name).unwrap()))
    }

    #[test]
    fn config_parsing_and_ram_gating() {
        assert_eq!(parse_choice(None), Choice::Off);
        assert_eq!(parse_choice(Some("")), Choice::Off);
        assert_eq!(parse_choice(Some("0")), Choice::Off);
        assert_eq!(parse_choice(Some("abc")), Choice::Off);
        assert_eq!(parse_choice(Some("auto")), Choice::Auto);
        assert_eq!(parse_choice(Some(" AUTO ")), Choice::Auto);
        assert_eq!(parse_choice(Some("10")), Choice::Fixed(MIN_CAP));
        assert_eq!(parse_choice(Some("2048")), Choice::Fixed(2 * GIB));
        assert_eq!(parse_choice(Some("99999")), Choice::Fixed(MAX_CAP));

        let ram = |all, free, promise| Some(Ram { all, free, promise, promises: promise * 2 });
        assert_eq!(choose_cap(Choice::Auto, ram(16 * GIB, 10 * GIB, 12 * GIB), true), 0);
        assert_eq!(choose_cap(Choice::Auto, ram(32 * GIB, 7 * GIB, 12 * GIB), false), 0);
        assert_eq!(choose_cap(Choice::Auto, ram(32 * GIB, 9 * GIB, 12 * GIB), false), GIB);
        assert_eq!(choose_cap(Choice::Auto, ram(32 * GIB, 13 * GIB, 16 * GIB), false), 2 * GIB);
        assert_eq!(choose_cap(Choice::Auto, ram(64 * GIB, 20 * GIB, 24 * GIB), false), 3 * GIB);
        assert_eq!(choose_cap(Choice::Fixed(2 * GIB), ram(32 * GIB, 7 * GIB, 12 * GIB), false), 0);
        assert_eq!(choose_cap(Choice::Fixed(2 * GIB), ram(32 * GIB, 10 * GIB, 12 * GIB), false), 2 * GIB);
    }

    #[test]
    fn wanted_for_what_is_asked_often_it_is_there_as_auto_unless_the_other_switch_says_something() {
        assert_eq!((choice_with(None, false), choice_with(None, true), choice_with(Some(" "), true)), (Choice::Off, Choice::Auto, Choice::Auto));
        assert_eq!((choice_with(Some("0"), true), choice_with(Some("2048"), true)), (Choice::Off, Choice::Fixed(2 * GIB)));
        assert_eq!((choice_with(Some("auto"), false), choice_with(Some("64"), false)), (Choice::Auto, Choice::Fixed(MIN_CAP)));
    }

    #[test]
    fn what_was_asked_for_often_outlives_what_was_asked_for_last() {
        let id = |n: u8| Id::from_bytes([n; 12]);
        let entry = |stamp, rounds| Entry { data: Arc::from([0u8; 10].as_slice()), sum: 0, stamp, rounds };
        // Two pieces fill it, the second asked for last, and room is wanted for a third: which of the two is left.
        let left = |rounds: [u8; 2]| {
            let mut shard = Shard { bytes: 20, ..Shard::default() };
            for (n, stamp) in [(1u8, 5), (2, 6)] {
                shard.entries.insert(id(n), entry(stamp, rounds[usize::from(n) - 1]));
                shard.order.push_back((id(n), u64::from(n)));
            }
            assert_eq!(shard.evict_for(20, 10), (1, 10));
            assert_eq!((shard.bytes, shard.order.len(), shard.entries.len()), (10, 1, 1));
            let rounds = shard.entries.values().next().unwrap().rounds;
            (shard.entries.contains_key(&id(1)), rounds)
        };
        // Without rounds the one asked for longer ago goes, as it always did; with three against one it stays, and has paid for that.
        assert_eq!((left([0, 0]), left([3, 1]), left([1, 1])), ((false, 0), (true, 1), (false, 0)));
        // However many rounds everything has, room is made: a round is paid each time the line comes by.
        let mut shard = Shard { bytes: 40, ..Shard::default() };
        for n in 1..=4u8 {
            shard.entries.insert(id(n), entry(u64::from(n), ROUNDS));
            shard.order.push_back((id(n), u64::from(n)));
        }
        assert_eq!(shard.evict_for(40, 30), (3, 30));
        assert!(shard.entries.contains_key(&id(4)) && shard.order.len() == 1);
    }

    #[test]
    fn a_piece_gains_a_round_each_time_it_is_asked_for_and_none_without_the_part() {
        let folder = Folder::new("hot-rpf-often");
        let payload = bytes(40_000, 23);
        let packed = stream(&payload);
        let city = open_as(&folder, "city.rpf", r"g:\levels.rpf", &packed);
        let mut dst = vec![0u8; payload.len() + 64];
        let read = Read { from: Source::File(city, 0), stored: packed.len() as u32, packing: Packing::Stream, to: dst.as_mut_ptr() as usize, bytes: dst.len() as u32, kept: None };
        for (often, asked, rounds) in [(false, 10, 0), (true, 3, 3), (true, 10, ROUNDS)] {
            let cache = HotRpf { often, ..HotRpf::new(16 * MIB) };
            assert!(!cache.is_held());
            cache.put(&read, &payload);
            cache.put(&read, &payload);
            for _ in 0..asked {
                assert_eq!(cache.get(&read, &mut dst), Some(payload.len()));
            }
            let id = cache.id_of(&read).unwrap();
            assert_eq!(cache.shard_of(id).lock().unwrap().entries[&id].rounds, rounds, "{often} {asked}");
        }
    }

    #[test]
    fn two_hit_admission_blocks_one_shots_and_serves_repeats_with_zero_tail() {
        let folder = Folder::new("hot-rpf-2hit");
        let payload = bytes(40_000, 17);
        let packed = stream(&payload);
        let city = open_as(&folder, "city.rpf", r"g:\levels.rpf", &packed);
        let shaders = open_as(&folder, "shaders.rpf", r"g:\shaders.rpf", &packed);
        let modded = open_as(&folder, "mod.rpf", r"g:\mods\levels.rpf", &packed);
        let pool = open_as(&folder, "a.ttpf", r"g:\data\ttdb\a.ttpf", &packed);
        let mut dst = vec![0xAAu8; payload.len() + 64];
        let to = dst.as_mut_ptr() as usize;
        let mk = |file: &'static File, packing| Read {
            from: Source::File(file, 0),
            stored: packed.len() as u32,
            packing,
            to,
            bytes: dst.len() as u32,
            kept: None,
        };
        let rpf = mk(city, Packing::Stream);
        let cache = HotRpf::new(16 * MIB);

        // Excluded files/packings are never cached or served.
        for skip in [
            mk(shaders, Packing::Stream),
            mk(modded, Packing::Stream),
            mk(pool, Packing::Stream),
            mk(city, Packing::None),
            mk(city, Packing::Blocks(1)),
            Read { from: Source::Memory(to), ..rpf },
        ] {
            cache.put(&skip, &payload);
            cache.put(&skip, &payload);
            assert!(cache.get(&skip, &mut dst).is_none());
        }
        assert_eq!(cache.used_bytes.load(Relaxed), 0);

        // 1st sight records in `seen` only (0 RAM used); 2nd sight admits; 3rd read hits and zeroes tail.
        cache.put(&rpf, &payload);
        assert_eq!(cache.used_bytes.load(Relaxed), 0);
        assert!(cache.get(&rpf, &mut dst).is_none());
        cache.put(&rpf, &payload);
        assert_eq!(cache.used_bytes.load(Relaxed), payload.len() as u64);
        dst.fill(0xCC);
        assert_eq!(cache.get(&rpf, &mut dst), Some(payload.len()));
        assert_eq!(&dst[..payload.len()], payload.as_slice());
        assert!(dst[payload.len()..].iter().all(|&b| b == 0));
        assert!(cache.line().contains("; rpf ram: 1 of 2 (50 %)"));
    }

    #[test]
    fn lru_eviction_and_ram_pressure_drop_and_recover() {
        let folder = Folder::new("hot-rpf-lru");
        let p0 = bytes(32_000, 1);
        let p1 = bytes(32_000, 2);
        let p2 = bytes(32_000, 3);
        let file = open_as(&folder, "levels.rpf", r"g:\levels.rpf", &stream(&p0));
        let mut out = vec![0u8; 32_000];
        let to = out.as_mut_ptr() as usize;
        // Find three offsets landing in the same shard so a tiny per-shard cap of 64,000 bytes holds exactly 2 entries.
        let mut same = Vec::new();
        for at in 0..500u64 {
            let r = Read { from: Source::File(file, at * 64), stored: 1000, packing: Packing::Stream, to, bytes: 32_000, kept: None };
            let id = prepared::id(file, at * 64, 1000, 32_000, Packing::Stream).unwrap();
            if (id.to_bytes()[0] as usize) & (SHARDS - 1) == 0 {
                same.push(r);
                if same.len() == 3 {
                    break;
                }
            }
        }
        assert_eq!(same.len(), 3);
        // 64,000 * 16 bytes total -> 64,000 bytes per shard -> holds 2 entries of 32,000 bytes.
        let cache = HotRpf::new((64_000 * SHARDS) as u64);
        for (r, p) in [(&same[0], &p0), (&same[1], &p1)] {
            cache.put(r, p);
            cache.put(r, p);
        }
        // Touch entry 0 so entry 1 becomes least-recently-used.
        assert_eq!(cache.get(&same[0], &mut out), Some(32_000));
        cache.put(&same[2], &p2);
        cache.put(&same[2], &p2);
        assert_eq!(cache.get(&same[0], &mut out), Some(32_000));
        assert_eq!(cache.get(&same[1], &mut out), None);
        assert_eq!(cache.get(&same[2], &mut out), Some(32_000));

        // Low-RAM pressure (< 6 GiB free) drops everything at once; recovery (> 9 GiB free) restores cap.
        cache.apply_ram(Ram { all: 32 * GIB, free: 5 * GIB, promise: 8 * GIB, promises: 16 * GIB }, 10_000);
        assert_eq!((cache.used_bytes.load(Relaxed), cache.cap_bytes.load(Relaxed), cache.drops.load(Relaxed)), (0, 0, 1));
        assert_eq!(cache.get(&same[0], &mut out), None);
        cache.apply_ram(Ram { all: 32 * GIB, free: 12 * GIB, promise: 12 * GIB, promises: 16 * GIB }, 50_000);
        assert_eq!(cache.cap_bytes.load(Relaxed), (64_000 * SHARDS) as u64);

        // Changed archive mtime invalidates the cached Id automatically.
        cache.put(&same[0], &p0);
        cache.put(&same[0], &p0);
        assert_eq!(cache.get(&same[0], &mut out), Some(32_000));
        let path = folder.0.join("levels.rpf");
        OpenOptions::new().write(true).open(&path).unwrap().set_modified(std::time::SystemTime::now() + Duration::from_secs(60)).unwrap();
        let newer: &'static File = Box::leak(Box::new(File::open(&wide(&path), r"g:\levels.rpf").unwrap()));
        let r_new = Read { from: Source::File(newer, match same[0].from { Source::File(_, at) => at, _ => 0 }), ..same[0] };
        assert_eq!(cache.get(&r_new, &mut out), None);
    }

    #[path = "../../hot_rpf_more_tests.rs"]
    mod more;
}
