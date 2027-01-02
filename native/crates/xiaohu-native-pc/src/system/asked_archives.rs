//! Notes of which `.rpf` archive entries the player's game asks for (`XIAOHU_NATIVE_ARCHIVES_ASKED=1`, off by default).
//!
//! Counts by entry (the first packed piece of each `streams.rs` `read`/`read_many` call), keeps where it lies and the engine's words for its pieces, and groups entries by archive
//! `(plain_name, file.bytes, file.time)` in
//! `<cache>\textures-ahead\archives\asked-rpf.bin`, while also writing `<cache>\textures-ahead\archives\asked.bin` in `prepared::write_asked`'s exact format for
//! offline archive preparation (`TX\42`). When a game update changes an archive's size or write time, only that archive's stale entries are pruned so dead Ids
//! never crowd out the cap while unchanged archives keep their heat counts. Flushes cleanly on exit via `ending.rs` and logs the 50 % / 80 % hot-set curve.
//!
//! **So this is a list of what is worth preparing** ([`lists`]): the engine says of each thing where its pieces lie and how large they are when it asks for it, and these are the numbers it is
//! found by again. Nobody has to read the archives' own lists for it.
//!
//! **The list that comes with the program** may lie beside these notes ([`GIVEN_FILE`], laid there by the launcher): what the game asked for in drives of ours. The game neither reads nor
//! writes it, so the notes stay the player's own; only [`lists`] joins the two.
#![allow(dead_code, reason = "some helpers are for tests and offline tools")]

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
use zlib_rs::crc32::crc32;

use super::Patience;
use super::archives::{self, List, Short, Thing};
use super::files::File;
use super::prepared::{self, Id};
use super::reads::Packing;
use super::streams::Piece;

/// Subfolder inside `<cache>\textures-ahead` shared with `archives.rs` (`TX\41`/`42`).
pub(super) const FOLDER: &str = "archives";
const STATE_FILE: &str = "asked-rpf.bin";
/// Laid out like the other one. But this player's game asked for none of it: its Ids are made up ([`is_made_up`]), and where the others say how often there is a rank, 255 the best.
const GIVEN_FILE: &str = "given-rpf.bin";
/// Of what the given list has whole and the player's game asked for a part of, the rank is this and how often: so it is worth as much as all else that game asked for so often
/// (`textures_ahead.rs` begins at 500 for the given list and at 1000 for the player's).
const PART_ASKED: u16 = 500;
const MAGIC: &[u8; 16] = b"xiaohu rpfask\x02\0\0";
/// 16 magic + 4 archive count + 4 crc32.
const HEAD: usize = 24;
/// Id (12) + count (1) + unpacked whole bytes (4) + where it lies (8) + of which kind its words are (1) + how many (2). Behind each its words (8 each).
const ENTRY: usize = 28;
/// Same 16 KiB floor as `prepared` and `textures_ahead`.
const LEAST: u32 = 16 << 10;
/// Cap on distinct asked archive entries (~5.2 MiB in `asked.bin`, ~23 MiB in `asked-rpf.bin`, some 45 MiB in memory).
const MOST: usize = if cfg!(test) { 64 } else { 400_000 };
/// So many may wait to be recorded, and so many words of theirs.
const MOST_QUEUED: usize = 1 << 16;
const MOST_WORDS: usize = 1 << 20;

const PREFIXES: [&str; 6] = [r"\??\", r"\\?\", r"\?\", "/??/", "//?/", "/?/"];

/// Fast zero-allocation filter for the streaming hot path.
fn is_game_rpf(name: &str) -> bool {
    let bare = PREFIXES.iter().find_map(|prefix| name.strip_prefix(prefix)).unwrap_or(name);
    let on_game = bare.get(..2).is_some_and(|s| s.eq_ignore_ascii_case("g:")) || bare.get(..3).is_some_and(|s| s.eq_ignore_ascii_case("xg:"));
    on_game && name.len() >= 4 && name.as_bytes()[name.len() - 4..].eq_ignore_ascii_case(b".rpf")
}

/// Plain relative path for a read-only game `.rpf` archive (never `t:`, saves, or startup-only `shaders.rpf`).
fn plain_rpf(name: &str) -> Option<String> {
    let bare = PREFIXES.iter().find_map(|prefix| name.strip_prefix(prefix)).unwrap_or(name);
    let rest = if bare.get(..2).is_some_and(|s| s.eq_ignore_ascii_case("g:")) {
        &bare[2..]
    } else if bare.get(..3).is_some_and(|s| s.eq_ignore_ascii_case("xg:")) {
        &bare[3..]
    } else {
        return None;
    };
    let mut steps = Vec::new();
    for step in rest.to_lowercase().split(['\\', '/']) {
        match step {
            "" | "." => {}
            ".." => _ = steps.pop(),
            step => steps.push(step.to_owned()),
        }
    }
    let joined = steps.join("\\");
    if !joined.ends_with(".rpf")
        || joined == "shaders.rpf"
        || joined.ends_with(r"\shaders.rpf")
        || joined.starts_with(r"mods\")
        || joined.contains(r"\mods\")
    {
        return None;
    }
    Some(joined)
}

/// Something the game asks for: its first packed piece, by which it is known, and how many bytes its larger ones have.
struct Ask {
    file: &'static File,
    at: u64,
    stored: u32,
    bytes: u32,
    whole_bytes: u32,
    /// Where its first piece lies, the engine's words for all of them, and of which kind these are ([`Piece::of`]).
    place: u64,
    words: Box<[u64]>,
    kind: u8,
}

/// Those that wait. (Its list has room for all there may be from the beginning on, or for none: then nobody records.)
struct Queue {
    asks: Vec<Ask>,
    words: usize,
}

struct Watch {
    on: AtomicBool,
    ending: AtomicBool,
    queue: Mutex<Queue>,
    wake: Condvar,
    ended: (Mutex<bool>, Condvar),
}

static WATCH: Watch = Watch {
    on: AtomicBool::new(false),
    ending: AtomicBool::new(false),
    queue: Mutex::new(Queue { asks: Vec::new(), words: 0 }),
    wake: Condvar::new(),
    ended: (Mutex::new(false), Condvar::new()),
};

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|e| e.into_inner())
}

impl Ask {
    /// What these words describe, one piece behind the other from `place` on; nothing if none of them is packed.
    fn of(file: &'static File, place: u64, words: &[u64], kind: u8) -> Option<Ask> {
        let (mut at, mut first, mut whole_bytes) = (place, None, 0u32);
        for &word in words {
            let piece = Piece::of(word, kind);
            if piece.packed {
                if first.is_none() {
                    first = Some((at, piece.stored, piece.bytes));
                }
                if piece.bytes >= LEAST {
                    whole_bytes = whole_bytes.saturating_add(piece.bytes);
                }
            }
            at += u64::from(piece.step);
        }
        let (at, stored, bytes) = first?;
        Some(Ask { file, at, stored, bytes, whole_bytes, place, words: words.into(), kind })
    }
}

/// Called from `streams.rs` (`read` and `read_many`). Records each archive entry by its first packed piece: how often, its total packed bytes (`>= LEAST`), where it lies, and its pieces.
pub(super) fn asks(file: &'static File, at: u64, words: &[u64], kind: u8) {
    if !WATCH.on.load(Relaxed) || file.each_by_itself() || file.others || !is_game_rpf(&file.name) {
        return;
    }
    // (Nobody waits here, and nothing is made longer.)
    let Ok(mut queue) = WATCH.queue.try_lock() else { return };
    if queue.asks.len() < queue.asks.capacity()
        && queue.words + words.len() <= MOST_WORDS
        && let Some(ask) = Ask::of(file, at, words, kind)
    {
        queue.words += words.len();
        queue.asks.push(ask);
    }
}

/// Whether it is an Id of the list that comes with the program: a number between noughts. (A sum looks like that once in 2^64 times.)
fn is_made_up(id: Id) -> bool {
    let id = id.to_bytes();
    id[..4] == [0u8; 4] && id[8..] == [0u8; 4]
}

/// What is known of something that was asked for.
struct Known {
    /// How often: 1 to 255.
    count: u8,
    /// Unpacked bytes of its pieces from [`LEAST`] on.
    bytes: u32,
    /// As in [`Ask`].
    place: u64,
    words: Box<[u64]>,
    kind: u8,
}

#[derive(Default)]
struct Archive {
    bytes: u64,
    time: u64,
    /// By their first packed pieces.
    entries: HashMap<Id, Known>,
}

struct Hand {
    folder: PathBuf,
    archives: BTreeMap<String, Archive>,
    total: usize,
    changed: bool,
    saved: Instant,
    logged: Instant,
}

impl Hand {
    fn open(folder: PathBuf) -> Hand {
        let raw = std::fs::read(folder.join(STATE_FILE)).unwrap_or_default();
        let (archives, total) = decode(&raw);
        Hand { folder, archives, total, changed: false, saved: Instant::now(), logged: Instant::now() }
    }

    fn record(&mut self, ask: Ask) {
        let Some(name) = plain_rpf(&ask.file.name) else { return };
        let Some(id) = prepared::id(ask.file, ask.at, ask.stored, ask.bytes, Packing::Stream) else { return };
        let archive = self.archives.entry(name.clone()).or_insert_with(|| Archive { bytes: ask.file.bytes, time: ask.file.time, entries: HashMap::new() });
        if (archive.bytes, archive.time) != (ask.file.bytes, ask.file.time) {
            // (The archive changed on disk: drop its stale Ids so they never crowd out the cap.)
            self.total = self.total.saturating_sub(archive.entries.len());
            archive.entries.clear();
            (archive.bytes, archive.time) = (ask.file.bytes, ask.file.time);
            self.changed = true;
        }
        if ask.words.len() > usize::from(u16::MAX) {
            return;
        }
        if self.total >= MOST && !archive.entries.contains_key(&id) {
            // (No more room: each counts half of what it did, and those asked for once go. So the list follows the player, and what is asked for often stays. What a list of ours
            // has put among them goes at once, however high it stands there: the player's game asked for none of it by these numbers.)
            self.total = 0;
            for archive in self.archives.values_mut() {
                archive.entries.retain(|&id, known| {
                    known.count /= 2;
                    known.count != 0 && !is_made_up(id)
                });
                self.total += archive.entries.len();
            }
            self.changed = true;
        }
        let Some(archive) = self.archives.get_mut(&name) else { return };
        if let Some(known) = archive.entries.get_mut(&id) {
            self.changed |= known.count < u8::MAX || ask.whole_bytes > known.bytes;
            known.count = known.count.saturating_add(1);
            known.bytes = known.bytes.max(ask.whole_bytes);
            // (Some are asked for by the piece as well as whole.)
            if ask.words.len() > known.words.len() {
                (known.place, known.words, known.kind) = (ask.place, ask.words, ask.kind);
                self.changed = true;
            }
        } else if self.total < MOST {
            // (More than that would not be read back. If none of them went, this one stays out, and the next time they count less.)
            archive.entries.insert(id, Known { count: 1, bytes: ask.whole_bytes, place: ask.place, words: ask.words, kind: ask.kind });
            self.total += 1;
            self.changed = true;
        }
    }

    fn flat_asked(&self) -> HashMap<Id, u8> {
        let mut flat: HashMap<Id, u8> = HashMap::with_capacity(self.total);
        for archive in self.archives.values() {
            for (&id, &Known { count, .. }) in &archive.entries {
                if count > 0 {
                    flat.entry(id).and_modify(|n| *n = (*n).max(count)).or_insert(count);
                }
            }
        }
        flat
    }

    fn save(&mut self) {
        self.saved = Instant::now();
        if !std::mem::take(&mut self.changed) {
            return;
        }
        if let Err(why) = std::fs::create_dir_all(&self.folder) {
            tracing::warn!("archives asked: cannot create {}: {why}", self.folder.display());
            return;
        }
        let encoded = encode(&self.archives);
        let tmp = self.folder.join("asked-rpf.new");
        let dst = self.folder.join(STATE_FILE);
        let wrote = Patience::of(Duration::from_secs(2)).with(|| std::fs::write(&tmp, &encoded)).and_then(|()| Patience::of(Duration::from_secs(2)).with(|| std::fs::rename(&tmp, &dst)));
        if let Err(why) = wrote {
            tracing::warn!("archives asked: cannot write {}: {why}", dst.display());
        }
        if let Err(why) = prepared::write_asked(&self.folder, &self.flat_asked()) {
            tracing::warn!("archives asked: cannot write asked.bin: {why}");
        }
    }

    /// One-line hot-set summary: unique & weighted read GiB, 50 % / 80 % cutoffs, and top archives.
    fn summary(&self) -> String {
        let mut all: Vec<(u64, u64)> = Vec::with_capacity(self.total);
        let mut by_archive: Vec<(&str, u64, u64)> = Vec::with_capacity(self.archives.len());
        let (mut unique_bytes, mut read_bytes) = (0u64, 0u64);
        for (name, archive) in &self.archives {
            let (mut arch_unique, mut arch_read) = (0u64, 0u64);
            for &Known { count, bytes, .. } in archive.entries.values() {
                let b = u64::from(bytes);
                let w = u64::from(count) * b;
                all.push((w, b));
                arch_unique += b;
                arch_read += w;
            }
            if arch_unique > 0 || !archive.entries.is_empty() {
                unique_bytes += arch_unique;
                read_bytes += arch_read;
                by_archive.push((name.as_str(), arch_read, arch_unique));
            }
        }
        all.sort_unstable_by(|(w1, b1), (w2, b2)| w2.cmp(w1).then(b1.cmp(b2)));
        let cut = |pct: u64| -> (usize, u64) {
            let target = read_bytes.saturating_mul(pct).div_ceil(100);
            let (mut seen_read, mut seen_unique) = (0u64, 0u64);
            for (i, &(w, b)) in all.iter().enumerate() {
                seen_read += w;
                seen_unique += b;
                if seen_read >= target {
                    return (i + 1, seen_unique);
                }
            }
            (all.len(), seen_unique)
        };
        let ((n50, b50), (n80, b80)) = (cut(50), cut(80));
        by_archive.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        let gib = |bytes: u64| bytes as f64 / (1u64 << 30) as f64;
        let top: Vec<String> = by_archive.iter().take(6).map(|(name, r, u)| format!("{name} {:.2}/{:.2} GiB", gib(*r), gib(*u))).collect();
        format!(
            "archives asked: {} things ({:.2} GiB unique, {:.2} GiB read); 50% in {:.2} GiB ({n50} things), 80% in {:.2} GiB ({n80} things); top: {}",
            all.len(),
            gib(unique_bytes),
            gib(read_bytes),
            gib(b50),
            gib(b80),
            top.join(", ")
        )
    }
}

fn encode(archives: &BTreeMap<String, Archive>) -> Vec<u8> {
    let live: Vec<(&String, &Archive)> = archives.iter().filter(|(name, a)| !a.entries.is_empty() && u16::try_from(name.len()).is_ok()).collect();
    let mut out = Vec::with_capacity(HEAD + live.len() * 48);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(live.len() as u32).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    for (name, archive) in live {
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&archive.bytes.to_le_bytes());
        out.extend_from_slice(&archive.time.to_le_bytes());
        out.extend_from_slice(&(archive.entries.len() as u32).to_le_bytes());
        for (&id, known) in &archive.entries {
            out.extend_from_slice(&id.to_bytes());
            out.push(known.count);
            out.extend_from_slice(&known.bytes.to_le_bytes());
            out.extend_from_slice(&known.place.to_le_bytes());
            out.push(known.kind);
            out.extend_from_slice(&(known.words.len() as u16).to_le_bytes());
            known.words.iter().for_each(|word| out.extend_from_slice(&word.to_le_bytes()));
        }
    }
    let sum = crc32(0, &out[HEAD..]);
    out[20..HEAD].copy_from_slice(&sum.to_le_bytes());
    out
}

fn decode(raw: &[u8]) -> (BTreeMap<String, Archive>, usize) {
    let empty = || (BTreeMap::new(), 0);
    if raw.len() < HEAD || raw[..16] != MAGIC[..] {
        return empty();
    }
    let word = |at: usize| u32::from_le_bytes(std::array::from_fn(|i| raw[at + i]));
    if crc32(0, &raw[HEAD..]) != word(20) {
        return empty();
    }
    let count = word(16) as usize;
    let (mut archives, mut total, mut at) = (BTreeMap::new(), 0usize, HEAD);
    for _ in 0..count {
        let Some(name_len) = raw.get(at..at + 2).map(|b| usize::from(u16::from_le_bytes([b[0], b[1]]))) else { return empty() };
        at += 2;
        let Some(name) = raw.get(at..at + name_len).and_then(|b| std::str::from_utf8(b).ok()) else { return empty() };
        at += name_len;
        let Some(meta) = raw.get(at..at + 20) else { return empty() };
        at += 20;
        let file_bytes = u64::from_le_bytes(std::array::from_fn(|i| meta[i]));
        let file_time = u64::from_le_bytes(std::array::from_fn(|i| meta[8 + i]));
        let n = u32::from_le_bytes(std::array::from_fn(|i| meta[16 + i])) as usize;
        if total.saturating_add(n) > MOST {
            return empty();
        }
        let mut entries = HashMap::with_capacity(n);
        for _ in 0..n {
            let Some(one) = raw.get(at..at + ENTRY) else { return empty() };
            at += ENTRY;
            let words = usize::from(u16::from_le_bytes([one[26], one[27]])) * 8;
            let Some(words) = raw.get(at..at + words) else { return empty() };
            at += words.len();
            let known = Known {
                count: one[12],
                bytes: u32::from_le_bytes(std::array::from_fn(|i| one[13 + i])),
                place: u64::from_le_bytes(std::array::from_fn(|i| one[17 + i])),
                kind: one[25],
                words: words.chunks_exact(8).map(|word| u64::from_le_bytes(std::array::from_fn(|i| word[i]))).collect(),
            };
            if known.count != 0 && entries.insert(Id::from_bytes(std::array::from_fn(|i| one[i])), known).is_none() {
                total += 1;
            }
        }
        archives.insert(name.to_owned(), Archive { bytes: file_bytes, time: file_time, entries });
    }
    if at != raw.len() {
        return empty();
    }
    (archives, total)
}

impl Archive {
    /// As the command wants it: whole things, in the order of the file. `given`: some of it, or all, is of the list that comes with the program.
    fn list(&self, name: String, given: bool) -> List {
        let mut all: Vec<(Id, &Known)> = self.entries.iter().map(|(&id, known)| (id, known)).collect();
        // (Where the player's game and the given list have the same thing the player's stands in front, and never whichever comes first out of the map: that is another one each time.)
        all.sort_unstable_by_key(|&(id, known)| (known.place, std::cmp::Reverse(known.words.len()), is_made_up(id), id));
        let (mut things, mut pieces, mut end): (Vec<Thing>, Vec<Short>, u64) = (Vec::with_capacity(all.len()), Vec::new(), 0);
        for (id, known) in all {
            let rank = if given && is_made_up(id) { u16::from(known.count) } else { 0 };
            let (first, mut at) = (pieces.len(), known.place);
            for &word in known.words.iter() {
                let piece = Piece::of(word, known.kind);
                at = at.saturating_add(u64::from(piece.step));
                pieces.push(Short::of(&piece));
            }
            // (Some are asked for by the piece as well as whole. And nothing lies behind the end of the file.)
            if at <= end || at > self.bytes {
                pieces.truncate(first);
                // (The player's game asked for a part of what the given list has whole: that part is the player's own, and does not stand behind for it.)
                if rank == 0
                    && at <= end
                    && let Some(whole) = things.last_mut()
                    && whole.given != 0
                {
                    whole.given = whole.given.max(PART_ASKED + u16::from(known.count));
                }
                continue;
            }
            end = at;
            things.push(Thing { place: known.place, first: first as u32, count: known.words.len() as u32, objects: 0, kind: archives::NO_TYPE, given: rank });
        }
        List { name, bytes: self.bytes, time: self.time, things, pieces }
    }
}

/// What the player's game has asked for, one list for each archive, with the numbers it asked with; and the list that comes with the program, if it lies there. ([`archives::lists`] has the
/// same of what archives say of themselves.) `folder`: that for what is prepared.
pub(super) fn lists(folder: &Path) -> Vec<List> {
    /// (The game's scripts stay what they are.)
    const NOT_THESE: &str = "script.rpf";
    let read = |file: &str| decode(&std::fs::read(folder.join(FOLDER).join(file)).unwrap_or_default()).0;
    let mut all: Vec<(String, Archive, bool)> = read(STATE_FILE).into_iter().map(|(name, archive)| (name, archive, false)).collect();
    for (name, mut list) in read(GIVEN_FILE) {
        // (Only what is of our list: somebody's notes under that name never take the place of the player's.)
        list.entries.retain(|&id, _| is_made_up(id));
        if list.entries.is_empty() {
            continue;
        }
        // (Notes of an archive as it was before an update stay by themselves.)
        let own = all.iter_mut().find(|(one, archive, _)| *one == name && (archive.bytes, archive.time) == (list.bytes, list.time));
        match own {
            Some((_, archive, given)) => {
                // (4.2.1 put its list among the notes of whoever had none yet. This one takes its place.)
                archive.entries.retain(|&id, _| !is_made_up(id));
                archive.entries.extend(list.entries);
                *given = true;
            }
            None => all.push((name, list, true)),
        }
    }
    // (A name leads to an archive in the game's folder, or it is none.)
    let is_one = |name: &str| !name.ends_with(NOT_THESE) && plain_rpf(&format!(r"g:\{name}")).as_deref() == Some(name);
    all.into_iter().filter(|(name, ..)| is_one(name)).map(|(name, archive, given)| archive.list(name, given)).collect()
}

/// Starts the low-overhead recorder thread (`XIAOHU_NATIVE_ARCHIVES_ASKED=1`, off by default).
pub(super) fn begins(folder: &Path) {
    const SAVES: Duration = Duration::from_secs(60);
    const LOGS: Duration = Duration::from_secs(60);
    let folder = folder.join(FOLDER);
    WATCH.ending.store(false, Relaxed);
    *lock(&WATCH.ended.0) = false;
    WATCH.on.store(true, Relaxed);
    let work = move || {
        super::cores::prefer_slow();
        // SAFETY: a plain order for this thread itself. (It writes some MiB a minute, and nobody waits for that.)
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
        let mut hand = Hand::open(folder);
        tracing::info!("archives asked: recording into {} ({} entries loaded; XIAOHU_NATIVE_ARCHIVES_ASKED=1)", hand.folder.display(), hand.total);
        // (Two lists change places, each with all the room it may need: whoever asks never makes room.)
        let mut batch = Queue { asks: Vec::with_capacity(MOST_QUEUED), words: 0 };
        lock(&WATCH.queue).asks = Vec::with_capacity(MOST_QUEUED);
        while !WATCH.ending.load(Relaxed) {
            {
                let mut queue = lock(&WATCH.queue);
                if queue.asks.is_empty() && !WATCH.ending.load(Relaxed) {
                    queue = WATCH.wake.wait_timeout(queue, Duration::from_secs(1)).unwrap_or_else(|e| e.into_inner()).0;
                }
                std::mem::swap(&mut *queue, &mut batch);
            }
            batch.words = 0;
            for ask in batch.asks.drain(..) {
                hand.record(ask);
            }
            if hand.saved.elapsed() >= SAVES {
                hand.save();
            }
            if hand.total > 0 && hand.logged.elapsed() >= LOGS {
                hand.logged = Instant::now();
                tracing::info!("{}", hand.summary());
            }
        }
        let rest = std::mem::take(&mut lock(&WATCH.queue).asks);
        for ask in rest {
            hand.record(ask);
        }
        hand.save();
        if hand.total > 0 {
            tracing::info!("{}", hand.summary());
        }
        *lock(&WATCH.ended.0) = true;
        WATCH.ended.1.notify_all();
    };
    if let Err(why) = std::thread::Builder::new().name("pc-rpf-asked".into()).spawn(work) {
        WATCH.on.store(false, Relaxed);
        tracing::warn!("archives asked: recorder thread did not start: {why}");
    }
}

/// Flushes what was asked for last when the game ends, waiting at most `limit`.
pub(super) fn ends(limit: Duration) {
    if !WATCH.on.load(Relaxed) {
        return;
    }
    {
        let _queue = lock(&WATCH.queue);
        WATCH.ending.store(true, Relaxed);
    }
    WATCH.wake.notify_all();
    let ended = lock(&WATCH.ended.0);
    let _ = WATCH.ended.1.wait_timeout_while(ended, limit, |done| !*done);
}

/// Removes both `asked-rpf.bin` and `archives/asked.bin`.
pub(super) fn forget(folder: &Path) -> io::Result<()> {
    let dir = folder.join(FOLDER);
    for name in [STATE_FILE, "asked.bin"] {
        match std::fs::remove_file(dir.join(name)) {
            Ok(()) => {}
            Err(why) if why.kind() == io::ErrorKind::NotFound => {}
            Err(why) => return Err(why),
        }
    }
    Ok(())
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::files::tests::{Folder, bytes};
    use super::*;

    /// As the running game does it: these things of a file are asked for, each so often (where it lies, the engine's words of kind 2 for its pieces), and that is written down in `folder`,
    /// the one for what is prepared.
    pub(in crate::system) fn written_down(folder: &Path, file: &'static File, things: &[(u64, Vec<u64>, usize)]) {
        let mut hand = Hand::open(folder.join(FOLDER));
        for (place, words, often) in things {
            for _ in 0..*often {
                hand.record(Ask::of(file, *place, words, 2).unwrap());
            }
        }
        hand.save();
    }

    /// The command gets whole things in the order of the file, each once, with the numbers they were asked for with.
    #[test]
    fn what_was_asked_for_is_a_list_of_whole_things() {
        let folder = Folder::new("asked-lists");
        let ahead = folder.0.join("ahead");
        let file = folder.file("x64a.rpf", &bytes(1 << 20, 1)).file();
        // (Both lengths are multiples of 16; the two highest bits say that it is packed.)
        let word = |stored: u64, bytes: u64| bytes >> 4 | stored << 28 | 3 << 62;
        let whole = vec![word(0x4000, 0x1_0000), word(0x2000, 0x1_0000), word(0x100, 0x200)];
        let things = [
            (0x2_0000, vec![word(0x40, 0x80)], 1),
            // One of its pieces by itself, and all of it.
            (0x8010, whole[1..2].to_vec(), 2),
            (0x4010, whole.clone(), 3),
            // Behind the end of the file.
            (0xF_FFF0, vec![word(0x4000, 0x1_0000)], 1),
        ];
        written_down(&ahead, file, &things);
        let all = lists(&ahead);
        let [list] = &all[..] else { panic!("one archive, one list") };
        assert_eq!((list.name.as_str(), list.bytes, list.time), ("x64a.rpf", file.bytes, file.time));
        assert_eq!(list.things.iter().map(|thing| (thing.place, thing.first, thing.count)).collect::<Vec<_>>(), [(0x4010, 0, 3), (0x2_0000, 3, 1)]);
        assert_eq!(list.pieces.iter().map(|piece| (piece.stored(), piece.bytes(), piece.packed())).collect::<Vec<_>>(), [(0x4000, 0x1_0000, true), (0x2000, 0x1_0000, true), (0x100, 0x200, true), (0x40, 0x80, true)]);
        // How often each was: by its first packed piece, as the command looks for it.
        assert_eq!(prepared::asked(&ahead.join(FOLDER)).get(&prepared::id(file, 0x4010, 0x4000, 0x1_0000, Packing::Stream).unwrap()), Some(&3));
        // What the version before wrote down has no places: it counts as nothing.
        let state = ahead.join(FOLDER).join(STATE_FILE);
        let mut old = std::fs::read(&state).unwrap();
        old[13] = 1;
        std::fs::write(&state, old).unwrap();
        assert!(lists(&ahead).is_empty());
    }

    /// The list that comes with the program stands behind what the player's game asked for, by its ranks; the notes stay as they are; and what an older version put among them goes.
    #[test]
    fn the_given_list_stands_beside_the_notes() {
        let folder = Folder::new("asked-given");
        let ahead = folder.0.join("ahead");
        let file = folder.file("x64a.rpf", &bytes(1 << 20, 1)).file();
        let word = |stored: u64, bytes: u64| bytes >> 4 | stored << 28 | 3 << 62;
        let whole = vec![word(0x4000, 0x1_0000), word(0x2000, 0x1_0000)];
        let made_up = |n: u64| {
            let mut id = [0u8; 12];
            id[4..].copy_from_slice(&n.to_le_bytes());
            Id::from_bytes(id)
        };
        let known = |place: u64, count: u8| Known { count, bytes: 0x2_0000, place, words: whole.clone().into_boxed_slice(), kind: 2 };
        // The player's: a piece of a thing, and a whole one. And one that 4.2.1 put among them.
        written_down(&ahead, file, &[(0x8010, whole[1..].to_vec(), 2), (0x2_0000, whole.clone(), 3)]);
        let mut hand = Hand::open(ahead.join(FOLDER));
        hand.archives.get_mut("x64a.rpf").unwrap().entries.insert(made_up(7), known(0x5_0000, 1));
        (hand.total, hand.changed) = (3, true);
        hand.save();
        let notes = std::fs::read(ahead.join(FOLDER).join(STATE_FILE)).unwrap();
        let places = |list: &List| list.things.iter().map(|thing| thing.place).collect::<Vec<_>>();
        // Without the given list nothing is as if there could be one.
        let all = lists(&ahead);
        assert_eq!((all.len(), places(&all[0])), (1, vec![0x8010, 0x2_0000, 0x5_0000]));
        assert!(all[0].things.iter().all(|thing| thing.given == 0));

        let entries = HashMap::from([(made_up(1), known(0x4010, 9)), (made_up(2), known(0x3_0000, 30)), (made_up(7), known(0x4_0000, 200))]);
        let mut given = BTreeMap::from([("x64a.rpf".to_owned(), Archive { bytes: file.bytes, time: file.time, entries })]);
        given.insert("x64b.rpf".to_owned(), Archive { bytes: 1 << 20, time: 5, entries: HashMap::from([(made_up(8), known(0x4010, 77))]) });
        std::fs::write(ahead.join(FOLDER).join(GIVEN_FILE), encode(&given)).unwrap();
        let all = lists(&ahead);
        assert_eq!(all.iter().map(|list| list.name.as_str()).collect::<Vec<_>>(), ["x64a.rpf", "x64b.rpf"]);
        // (What the player's game asked for a part of, twice, counts as asked for twice.)
        assert_eq!(all[0].things.iter().map(|thing| (thing.place, thing.given)).collect::<Vec<_>>(), [(0x4010, 502), (0x2_0000, 0), (0x3_0000, 30), (0x4_0000, 200)]);
        assert_eq!((all[1].things[0].given, all[1].time), (77, 5));
        assert_eq!(std::fs::read(ahead.join(FOLDER).join(STATE_FILE)).unwrap(), notes);
        // One that is damaged is as none.
        std::fs::write(ahead.join(FOLDER).join(GIVEN_FILE), &encode(&given)[..40]).unwrap();
        assert_eq!(places(&lists(&ahead)[0]), [0x8010, 0x2_0000, 0x5_0000]);
        // So are somebody's notes under that name: here the player's own numbers with other places.
        let mut other = Hand::open(ahead.join(FOLDER)).archives;
        let entries = &mut other.get_mut("x64a.rpf").unwrap().entries;
        entries.remove(&made_up(7));
        entries.values_mut().for_each(|known| known.place += 0x8_0000);
        std::fs::write(ahead.join(FOLDER).join(GIVEN_FILE), encode(&other)).unwrap();
        assert_eq!(places(&lists(&ahead)[0]), [0x8010, 0x2_0000, 0x5_0000]);
    }

    /// What the player's game asked for and the given list has as well, both whole: it is the player's own each time, with the words that game asked with.
    #[test]
    fn of_two_alike_the_players_own_stands() {
        let folder = Folder::new("asked-tie");
        let ahead = folder.0.join("ahead");
        let file = folder.file("x64a.rpf", &bytes(1 << 20, 1)).file();
        let word = |stored: u64, bytes: u64| bytes >> 4 | stored << 28 | 3 << 62;
        const THINGS: u64 = 16;
        let place = |i: u64| 0x4000 + i * 0x8000;
        let own: Vec<_> = (0..THINGS).map(|i| (place(i), vec![word(0x4000, 0x1_0000)], 1)).collect();
        written_down(&ahead, file, &own);
        // (Of another length unpacked, so that it is seen whose they are.)
        let given = |i: u64| {
            let mut id = [0u8; 12];
            id[4..].copy_from_slice(&(i + 1).to_le_bytes());
            (Id::from_bytes(id), Known { count: 200, bytes: 0x8000, place: place(i), words: vec![word(0x4000, 0x8000)].into_boxed_slice(), kind: 2 })
        };
        let entries = (0..THINGS).map(given).collect();
        let list = BTreeMap::from([("x64a.rpf".to_owned(), Archive { bytes: file.bytes, time: file.time, entries })]);
        std::fs::write(ahead.join(FOLDER).join(GIVEN_FILE), encode(&list)).unwrap();
        let all = lists(&ahead);
        assert_eq!((all.len(), all[0].things.len()), (1, THINGS as usize));
        assert!(all[0].things.iter().all(|thing| thing.given == 0), "{:?}", all[0].things.iter().map(|thing| thing.given).collect::<Vec<_>>());
        assert!(all[0].pieces.iter().all(|piece| piece.bytes() == 0x1_0000));
    }

    /// When there is no more room, what was asked for least goes, and what is new comes in.
    #[test]
    fn the_seldom_ones_make_room() {
        let folder = Folder::new("asked-full");
        let file = folder.file("x64a.rpf", &bytes(1 << 20, 1)).file();
        let word = 0x40u64 >> 4 | 0x40 << 28 | 3 << 62;
        let thing = |i: usize, often: usize| (i as u64 * 0x40, vec![word], often);
        let mut things: Vec<_> = (0..MOST).map(|i| thing(i, 1 + i % 2)).collect();
        things.push(thing(MOST, 1));
        let ahead = folder.0.join("ahead");
        written_down(&ahead, file, &things);
        let there: Vec<u64> = lists(&ahead)[0].things.iter().map(|thing| thing.place / 0x40).collect();
        let wanted: Vec<u64> = (0..MOST as u64).filter(|i| i % 2 == 1).chain([MOST as u64]).collect();
        assert_eq!(there, wanted);
    }

    /// What a list of ours put among the notes makes room for the player's own, however high it stands there.
    #[test]
    fn ours_make_room_first() {
        let folder = Folder::new("asked-ours-go");
        let file = folder.file("x64a.rpf", &bytes(1 << 20, 1)).file();
        let word = 0x40u64 >> 4 | 0x40 << 28 | 3 << 62;
        let ahead = folder.0.join("ahead");
        written_down(&ahead, file, &[(0, vec![word], 2)]);
        let mut hand = Hand::open(ahead.join(FOLDER));
        let entries = &mut hand.archives.get_mut("x64a.rpf").unwrap().entries;
        for n in 1..MOST as u64 {
            let mut id = [0u8; 12];
            id[4..].copy_from_slice(&n.to_le_bytes());
            entries.insert(Id::from_bytes(id), Known { count: u8::MAX, bytes: 0x40, place: n * 0x40, words: vec![word].into_boxed_slice(), kind: 2 });
        }
        hand.total = MOST;
        hand.record(Ask::of(file, MOST as u64 * 0x40, &[word], 2).unwrap());
        assert_eq!(hand.total, 2);
        assert!(hand.archives["x64a.rpf"].entries.keys().all(|&id| !is_made_up(id)));
    }

    #[test]
    fn plain_rpf_accepts_game_archives_only() {
        assert_eq!(plain_rpf(r"g:\x64a.rpf").as_deref(), Some("x64a.rpf"));
        assert_eq!(plain_rpf("xg:/Data/./levels/Map.RPF").as_deref(), Some(r"data\levels\map.rpf"));
        assert_eq!(plain_rpf(r"\??\g:\pack\dlc\a.rpf").as_deref(), Some(r"pack\dlc\a.rpf"));
        assert_eq!(plain_rpf("/??/XG:/Pack/DLC/A.RPF").as_deref(), Some(r"pack\dlc\a.rpf"));
        for no in [r"g:\shaders.rpf", r"g:\data\shaders.rpf", r"t:\temp.rpf", r"c:\saves\a.rpf", r"g:\data\ttdb\a.ttpf", ""] {
            assert_eq!(plain_rpf(no), None, "{no}");
        }
    }

    #[test]
    fn asked_archives_round_trip_prunes_updated_archive_and_survives_damage() {
        let folder = Folder::new("asked-archives");
        let dir = folder.0.join("ahead").join(FOLDER);
        let a1 = folder.file("x64a.rpf", &bytes(4096, 1)).file();
        let b1 = folder.file("x64b.rpf", &bytes(4096, 2)).file();
        let mut hand = Hand::open(dir.clone());
        let id_a0 = prepared::id(a1, 0, 1000, 65536, Packing::Stream).unwrap();
        let id_b0 = prepared::id(b1, 0, 1000, 65536, Packing::Stream).unwrap();
        for _ in 0..4 {
            hand.record(Ask { file: a1, at: 0, stored: 1000, bytes: 65536, whole_bytes: 512 << 10, place: 0, words: Box::default(), kind: 2 });
        }
        hand.record(Ask { file: b1, at: 0, stored: 1000, bytes: 65536, whole_bytes: 256 << 10, place: 0, words: Box::default(), kind: 2 });
        hand.save();
        // Written in prepared::asked format for TX\42, and round-trips cleanly through asked-rpf.bin.
        let flat = prepared::asked(&dir);
        assert_eq!((flat.get(&id_a0).copied(), flat.get(&id_b0).copied()), (Some(4), Some(1)));
        let summary = hand.summary();
        assert!(summary.contains("2 things") && summary.contains("50% in ") && summary.contains("x64a.rpf"), "{summary}");
        // Reload and simulate a game update that changes x64a.rpf's size: stale x64a entries are pruned while x64b stays.
        let mut next = Hand::open(dir.clone());
        assert_eq!(next.total, 2);
        let a2 = folder.file("x64a.rpf", &bytes(8192, 3)).file();
        let id_a2 = prepared::id(a2, 64, 900, 65536, Packing::Stream).unwrap();
        next.record(Ask { file: a2, at: 64, stored: 900, bytes: 65536, whole_bytes: 128 << 10, place: 64, words: Box::default(), kind: 2 });
        next.save();
        let flat2 = prepared::asked(&dir);
        assert_eq!((flat2.get(&id_a0), flat2.get(&id_a2).copied(), flat2.get(&id_b0).copied()), (None, Some(1), Some(1)));
        assert_eq!(next.total, 2);
        // Empty, truncated, wrong-magic, or flipped-CRC state files never fail or panic.
        let state = dir.join(STATE_FILE);
        let good = std::fs::read(&state).unwrap();
        let mut flipped = good.clone();
        flipped[HEAD] ^= 0xFF;
        for bad in [&b""[..], &b"not rpfask"[..], &good[..good.len() - 3], &flipped[..]] {
            assert_eq!(decode(bad).1, 0);
        }
        forget(&folder.0.join("ahead")).unwrap();
        assert!(!state.exists() && !dir.join("asked.bin").exists());
    }

    #[path = "../../asked_archives_more_tests.rs"]
    pub(in crate::system) mod more;
}
