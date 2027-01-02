//! Which packed pieces the game's archives have, written down by the running game for the command that prepares them (docs/PC_SYSTEM.md, "The archives' pieces"). Only with
//! `XIAOHU_NATIVE_ARCHIVES_LIST=1`; without it nothing here is asked, kept in memory or written.
//!
//! An archive (`.rpf`) begins with a list of what is in it, and that is locked on the drive. The game unlocks it when it opens the archive, and looks into it for as long as it runs. So
//! nobody else has to unlock anything: the threads that read for the game ([`super::reads`]) know where in its memory each list went. Some seconds later a thread of our own copies it from
//! there, takes what the command needs (where each piece lies in the file, how many bytes it has stored and unpacked), holds that against what the list says of the whole, and writes it
//! down ([`Lists`]). Not the list itself, no names of what is in it, and nothing of how it is locked.
//!
//! **Nothing is believed that does not add up:** the pieces of a thing are together exactly as long as it is, and lie within the file. What would be wrong all the same does no harm: the
//! command unpacks each piece, and a stream that begins elsewhere does not unpack.
//!
//! (What the game asks for is counted elsewhere, in the same folder: [`super::asked_archives`].)
//!
//! (Whose finding the layout of a list is: CREDITS.md. The code is our own.)
#![allow(dead_code, reason = "some of it is for the command that prepares")]

use std::collections::{BTreeMap, HashSet};
use std::fs::OpenOptions;
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_GUARD, PAGE_NOACCESS, VirtualQuery};
use windows_sys::Win32::System::ProcessStatus::{K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
use zlib_rs::crc32::crc32;

use super::files::File;
use super::reads::{Packing, Read, Source};
use super::store::write_at;
use super::streams::Piece;

/// Where all of this lies in the folder for what is prepared, and the file in it.
pub(super) const FOLDER: &str = "archives";
const FILE: &str = "lists.bin";

// ---- How a list is laid out --------------------------------------------------------------------------------------------------------------

/// How a list begins, and how many bytes of it are never locked.
const LETTERS: [u8; 4] = 0x5250_4639u32.to_le_bytes();
const HEAD: usize = 64;
/// What is longer is none.
const LONGEST: usize = 256 << 20;
/// Bytes of what it says of a kind of rows.
const KIND: usize = 24;

fn half(bytes: &[u8], at: usize) -> usize {
    usize::from(u16::from_le_bytes([bytes[at], bytes[at + 1]]))
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(std::array::from_fn(|n| bytes[at + n]))
}

fn long(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(std::array::from_fn(|n| bytes[at + n]))
}

/// What a list says of itself at its beginning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Head {
    /// Bytes of the whole list, and of its first part.
    bytes: usize,
    first: usize,
    /// Where it says which kinds of rows there are, how many, and how many of them (the last ones) lie in the second part.
    table: usize,
    kinds: usize,
    second: usize,
    entries: usize,
    /// Bytes of a cell that says which row is an entry's.
    cell: usize,
}

impl Head {
    fn of(bytes: &[u8]) -> Option<Head> {
        Self::read(bytes).ok()
    }

    /// `Err`: why it is none.
    fn read(bytes: &[u8]) -> Result<Head, &'static str> {
        let begins = bytes.get(..HEAD).ok_or("the read ends within its head")?;
        if begins[..4] != LETTERS {
            return Err("other letters");
        }
        if begins[0x2D] & 1 == 0 {
            return Err("it has no table of kinds");
        }
        if !matches!(begins[0x2C], 1 | 2 | 4) {
            return Err("its cells have another length");
        }
        let number = |at: usize| word(begins, at) as usize;
        let before = HEAD + (8 * half(begins, 0x1A)).next_multiple_of(16) + number(0x1C);
        let head = Head {
            bytes: number(4),
            first: number(8),
            table: before.next_multiple_of(16),
            kinds: half(begins, 0x20),
            second: half(begins, 0x22),
            entries: number(0x24),
            cell: usize::from(begins[0x2C]),
        };
        let fits = head.first <= head.bytes
            && head.bytes <= LONGEST
            && head.second <= head.kinds
            && head.table + head.kinds * KIND <= head.first
            && head.entries * head.cell <= head.bytes;
        fits.then_some(head).ok_or("its numbers do not fit each other")
    }
}

/// The numbers of a head that say how the list is laid out. (They are never locked; and nothing of what is behind them is said.)
fn in_words(begins: &[u8]) -> String {
    let Some(begins) = begins.get(..HEAD) else { return "too short".into() };
    let words: Vec<_> = [4, 8, 0x1C, 0x24].iter().map(|&at| format!("{:#x}={}", at, word(begins, at))).collect();
    let halves: Vec<_> = [0x18, 0x1A, 0x20, 0x22, 0x28, 0x2A, 0x2E].iter().map(|&at| format!("{:#x}={}", at, half(begins, at))).collect();
    format!("{} {} cell {} flags {:#04x}", words.join(" "), halves.join(" "), begins[0x2C], begins[0x2D])
}

/// The kinds of rows that are looked at, by the engine's own numbers for them, and how many bytes one has at the least: where a resource lies, where a file lies, the pieces of either,
/// and that something is locked by itself.
const KINDS: [(u64, usize); 4] = [(0xBA18_0AFB_232D_1B4B, 17), (0x33F7_0DFA_F2C5_0989, 16), (0xE0C1_2D7A_5D48_84C5, 8), (0x2860_30A3_58A7_89FB, 0)];
const RESOURCE: usize = 0;
const PLAIN: usize = 1;
const PIECES: usize = 2;
const LOCKED: usize = 3;

/// A kind the engine asks for too when it wants to know how large something is (`engine/title_ends/unlisted_size.rs`), and what is in its rows besides that nobody knows. Not read
/// yet: only told of.
const THIRD: u64 = 0x4EAA_16DD_8299_95BC;

/// What a plain file has in the place of a resource's type.
pub(super) const NO_TYPE: u8 = 0xFF;

/// Where the rows of a kind are: where its cells begin, how far it is from one entry's cell to the next one's, where the rows begin, and how long each is.
#[derive(Clone, Copy)]
struct Rows {
    cells: usize,
    step: usize,
    first: usize,
    long: usize,
}

/// A list that is open.
struct Table<'a> {
    bytes: &'a [u8],
    head: Head,
    rows: [Option<Rows>; 4],
}

/// Something in an archive that has pieces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Thing {
    /// Where its first piece lies in the file.
    pub(super) place: u64,
    /// Which of the archive's pieces are its own.
    pub(super) first: u32,
    pub(super) count: u32,
    /// So many of its bytes are the engine's objects; what is behind them is for the card.
    pub(super) objects: u32,
    /// The engine's number for what it is ([`NO_TYPE`]: a plain file).
    pub(super) kind: u8,
    /// Its rank in the list that comes with the program, 255 the best ([`super::asked_archives`]; 0: it does not stand there). More than that: the player's game asked for a part of it.
    pub(super) given: u16,
}

impl<'a> Table<'a> {
    /// `Err`: it is locked, or no list.
    fn of(bytes: &'a [u8], head: Head) -> Result<Table<'a>, &'static str> {
        if bytes.len() != head.bytes {
            return Err("it is not whole");
        }
        let own = head.kinds - head.second;
        let cells = (head.table + head.kinds * KIND).next_multiple_of(head.cell);
        let first = (cells + head.cell * head.entries * own).next_multiple_of(8);
        let second_cells = head.first.next_multiple_of(head.cell);
        let second = (second_cells + head.cell * head.entries * head.second).next_multiple_of(8);
        let rows = KINDS.map(|(number, least)| {
            let i = (0..head.kinds).find(|i| long(bytes, head.table + i * KIND) == number)?;
            let says = &bytes[head.table + i * KIND..][..KIND];
            let (offset, long) = (word(says, 12) as usize, half(says, 16));
            let (cells, step, first) =
                if i < own { (cells + head.cell * i, head.cell * own, first) } else { (second_cells + head.cell * (i - own), head.cell * head.second, second) };
            (long >= least).then_some(Rows { cells, step, first: first + offset, long })
        });
        // (While it is locked these numbers are not there.)
        if rows[RESOURCE].is_none() && rows[PLAIN].is_none() {
            let known = rows[PIECES].is_some() || (0..head.kinds).any(|i| long(bytes, head.table + i * KIND) == THIRD);
            return Err(if known { "it is open, and has neither of the two kinds of rows that say where something lies" } else { "it is locked still" });
        }
        Ok(Table { bytes, head, rows })
    }

    /// All kinds of rows it has, by the engine's numbers: how many rows, and how long one is.
    fn kinds(&self) -> String {
        let one = |i| {
            let at = self.head.table + i * KIND;
            format!("{:#x} {} of {}", long(self.bytes, at), word(self.bytes, at + 8), half(self.bytes, at + 16))
        };
        (0..self.head.kinds.min(16)).map(one).collect::<Vec<_>>().join(", ")
    }

    /// The numbers in the rows an entry has of kinds that are not read here.
    fn others(&self, entry: usize) -> String {
        let (head, own) = (&self.head, self.head.kinds - self.head.second);
        let cells = (head.table + head.kinds * KIND).next_multiple_of(head.cell);
        let first = (cells + head.cell * head.entries * own).next_multiple_of(8);
        let one = |i: usize| {
            let at = head.table + i * KIND;
            let number = long(self.bytes, at);
            if KINDS.iter().any(|(known, _)| *known == number) {
                return None;
            }
            let cell = self.bytes.get(cells + head.cell * (entry * own + i)..)?.get(..head.cell)?;
            if cell.iter().all(|&byte| byte == 0xFF) {
                return None;
            }
            let (row, long) = (cell.iter().rev().fold(0usize, |number, &byte| number << 8 | usize::from(byte)), half(self.bytes, at + 16));
            let says = self.bytes.get(first + word(self.bytes, at + 12) as usize + row * long..)?.get(..long.min(32))?;
            Some(format!("{number:#x}: {:x?}", says.chunks_exact(4).map(|one| word(one, 0)).collect::<Vec<_>>()))
        };
        (0..own).filter_map(one).collect::<Vec<_>>().join("; ")
    }

    /// Where in the file something lies that may be another archive: a plain file without pieces that is long enough for a head.
    fn inner(&self, base: u64, end: u64) -> Vec<u64> {
        const UNIT: u64 = 16;
        const BITS: u64 = (1 << 40) - 1;
        let one = |entry| {
            if self.row(PIECES, entry).ok()?.is_some() || self.row(LOCKED, entry).ok()?.is_some() {
                return None;
            }
            let says = &self.bytes[self.row(PLAIN, entry).ok()??..];
            let (place, stored) = ((long(says, 0) & BITS) * UNIT, (long(says, 8) & BITS) * UNIT);
            (stored >= HEAD as u64).then(|| base.checked_add(place)).flatten().filter(|at| at.checked_add(stored).is_some_and(|ends| ends <= end))
        };
        (0..self.head.entries).filter_map(one).collect()
    }

    /// Where the row of this kind begins that an entry has, if it has one.
    fn row(&self, kind: usize, entry: usize) -> Result<Option<usize>, &'static str> {
        const BEHIND: &str = "it points behind the list";
        let Some(rows) = self.rows[kind] else { return Ok(None) };
        let at = rows.cells + rows.step * entry;
        let cell = self.bytes.get(at..at + self.head.cell).ok_or(BEHIND)?;
        if cell.iter().all(|&byte| byte == 0xFF) {
            return Ok(None);
        }
        let number = cell.iter().rev().fold(0usize, |number, &byte| number << 8 | usize::from(byte));
        let row = rows.first + number * rows.long;
        if row + rows.long <= self.bytes.len() { Ok(Some(row)) } else { Err(BEHIND) }
    }

    /// An entry, if it has pieces that anybody could unpack. `base`: where the archive begins in the file, which has `end` bytes.
    fn thing(&self, entry: usize, base: u64, end: u64, pieces: &mut Vec<Piece>) -> Result<Option<Thing>, &'static str> {
        /// (Places and lengths are counted in units of so many bytes, and some with 40 bits.)
        const UNIT: u64 = 16;
        const BITS: u64 = (1 << 40) - 1;
        let Some(row) = self.row(PIECES, entry)? else { return Ok(None) };
        if self.row(LOCKED, entry)?.is_some() {
            return Ok(None);
        }
        // (A resource has a head of 16 bytes in front of its pieces.)
        let (place, stored, objects, kind, before) = if let Some(at) = self.row(RESOURCE, entry)? {
            let says = &self.bytes[at..];
            (u64::from(word(says, 12)) * UNIT, u64::from(word(says, 8)) * UNIT, word(says, 0) & 0x7FFF_FFF0, says[16], UNIT)
        } else if let Some(at) = self.row(PLAIN, entry)? {
            let says = &self.bytes[at..];
            ((long(says, 0) & BITS) * UNIT, (long(says, 8) & BITS) * UNIT, 0, NO_TYPE, 0)
        } else {
            return Err("it has pieces, and lies nowhere");
        };
        let says = &self.bytes[row..];
        let (count, how) = (half(says, 4), says[7]);
        let words = row.checked_add(word(says, 0) as usize).ok_or("its pieces are behind the list")?;
        let words_end = count.checked_mul(8).and_then(|n| words.checked_add(n)).ok_or("its pieces are behind the list")?;
        let words = self.bytes.get(words..words_end).ok_or("its pieces are behind the list")?;
        let first = pieces.len();
        let mut lies = before;
        for one in words.chunks_exact(8) {
            let piece = Piece::of(long(one, 0), how);
            if piece.stored == 0
                || piece.bytes == 0
                || piece.stored >= 1 << 28
                || piece.step < piece.stored
                || piece.step - piece.stored >= 16
                || piece.bytes >= 1 << 31
            {
                pieces.truncate(first);
                return Err("a piece of it has no bytes");
            }
            lies = lies.checked_add(u64::from(piece.step)).ok_or_else(|| {
                pieces.truncate(first);
                "its pieces are not as long as it is"
            })?;
            pieces.push(piece);
        }
        if lies != stored || base.checked_add(place).and_then(|at| at.checked_add(stored)).is_none_or(|at| at > end) {
            pieces.truncate(first);
            return Err("its pieces are not as long as it is");
        }
        if count == 0 {
            return Ok(None);
        }
        Ok(Some(Thing { place: base + place + before, first: first as u32, count: count as u32, objects, kind, given: 0 }))
    }

    /// All of them. What does not add up is left out; if that is more than one in a hundred, nothing of it is believed.
    fn things(&self, base: u64, end: u64) -> Result<(Vec<Thing>, Vec<Piece>), String> {
        let (mut things, mut pieces, mut odd) = (Vec::new(), Vec::new(), 0);
        // By why: how many, and the first of them.
        let mut whys: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
        for entry in 0..self.head.entries {
            match self.thing(entry, base, end, &mut pieces) {
                Ok(thing) => things.extend(thing),
                Err(why) => {
                    odd += 1;
                    whys.entry(why).or_insert((0, entry)).0 += 1;
                }
            }
        }
        if odd * 100 > self.head.entries {
            let whys: Vec<_> = whys.iter().map(|(why, &(n, first))| format!("{n} because {why} (entry {first} has beside that: {})", self.others(first))).collect();
            return Err(format!("{odd} of its {} entries do not add up: {}; its kinds of rows: {}", self.head.entries, whys.join("; "), self.kinds()));
        }
        Ok((things, pieces))
    }
}

// ---- Where the game has it ---------------------------------------------------------------------------------------------------------------

/// Whether each page of it is in use just now. The marked page at the end of a stack never is: its mark goes with the first use. (Asked first, for it costs next to nothing.
/// `VirtualQuery` walks all of the stretch from there on, which takes milliseconds in the game's heaps, and the game's own threads wait for it meanwhile. A list is looked for in hundreds
/// of steps.)
fn is_in_use(from: usize, bytes: usize) -> bool {
    const PAGE: usize = 4096;
    const AT_ONCE: usize = 64;
    let Some(end) = from.checked_add(bytes) else { return false };
    let pages: Vec<usize> = (from / PAGE * PAGE..end).step_by(PAGE).collect();
    pages.chunks(AT_ONCE).all(|pages| {
        // SAFETY: structures of numbers and nothing.
        let mut all: [PSAPI_WORKING_SET_EX_INFORMATION; AT_ONCE] = unsafe { std::mem::zeroed() };
        all.iter_mut().zip(pages).for_each(|(one, &page)| one.VirtualAddress = page as *mut _);
        let bytes = pages.len() * size_of::<PSAPI_WORKING_SET_EX_INFORMATION>();
        // SAFETY: Windows only says of these pages whether they are in use, and touches none of them; the room for the answers is ours.
        let said = unsafe { K32QueryWorkingSetEx(GetCurrentProcess(), all.as_mut_ptr().cast(), bytes as u32) } != 0;
        // SAFETY: a number, or its bits by other names. (The first one: it is in use.)
        said && all[..pages.len()].iter().all(|one| unsafe { one.VirtualAttributes.Flags } & 1 != 0)
    })
}

/// Whether all of this memory is there and none of it is the end of a thread's stack. (Whoever touches such a page takes its mark away, and that thread ends the game when its stack
/// grows. By now the memory of a list may be anybody's.)
fn is_to_be_read(from: usize, bytes: usize) -> bool {
    if is_in_use(from, bytes) {
        return true;
    }
    let Some(end) = from.checked_add(bytes) else { return false };
    let mut at = from;
    while at < end {
        // SAFETY: a structure of numbers and nothing.
        let mut said: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: Windows only says what is there, and touches nothing of it; there is room for the answer.
        if unsafe { VirtualQuery(at as *const _, &mut said, size_of::<MEMORY_BASIC_INFORMATION>()) } == 0
            || said.State != MEM_COMMIT
            || said.Protect & (PAGE_GUARD | PAGE_NOACCESS) != 0
        {
            return false;
        }
        let next = (said.BaseAddress as usize).saturating_add(said.RegionSize);
        if next <= at {
            return false;
        }
        at = next;
    }
    true
}

/// Bytes of this process's own memory. `false`: they are not there any more. (The game may have closed the archive meanwhile, and a plain look would end the game then.)
fn copy(from: usize, out: &mut [u8]) -> bool {
    if !is_to_be_read(from, out.len()) {
        return false;
    }
    let mut n = 0;
    // SAFETY: Windows copies what can be read, and says how much that was; the room is ours.
    unsafe { ReadProcessMemory(GetCurrentProcess(), from as *const _, out.as_mut_ptr().cast(), out.len(), &mut n) != 0 && n == out.len() }
}

/// What a list says.
struct Found {
    things: Vec<Thing>,
    pieces: Vec<Piece>,
    /// Where other archives may lie in this one.
    inner: Vec<u64>,
}

/// A list the game has read.
struct Seen {
    file: &'static File,
    /// Where it begins in the file. (An archive may lie in another one.)
    base: u64,
    head: Head,
    begins: [u8; HEAD],
    /// What of it went where: from which byte of it on, how many, to which address.
    parts: Vec<[usize; 3]>,
    /// How often it was looked at in vain, and when it is looked at next.
    tries: usize,
    due: Instant,
}

/// So long it is waited before each look: the game unlocks a list behind reading it.
const WAITS: [Duration; 4] = [Duration::from_secs(3), Duration::from_secs(12), Duration::from_secs(60), Duration::from_secs(300)];

impl Seen {
    /// The list as it is where it was read to.
    fn there(&self) -> Result<Vec<u8>, &'static str> {
        let mut all = vec![0; self.head.bytes];
        let mut parts = self.parts.clone();
        parts.sort_unstable();
        let mut has = HEAD;
        for [from, n, at] in parts {
            // (Its beginning is known. The game may have read that to a place it needs no more.)
            let known = HEAD.saturating_sub(from);
            if known >= n {
                continue;
            }
            if from > has {
                break;
            }
            if !copy(at + known, &mut all[from + known..from + n]) {
                return Err("it is not in memory any more");
            }
            has = has.max(from + n);
        }
        if has < all.len() {
            return Err("the game has read only a part of it");
        }
        all[..HEAD].copy_from_slice(&self.begins);
        Ok(all)
    }

    /// The same if the game has it elsewhere by now: round the words of some pieces it has asked for, which are a part of the list.
    fn round(&self, words: usize) -> Option<Vec<u8>> {
        const STEP: usize = 64 << 10;
        let whole = self.head.bytes;
        let from = words.checked_sub(whole)?;
        let mut all = vec![0; whole * 2];
        // (What cannot be read stays nought.)
        for (i, some) in all.chunks_mut(STEP).enumerate() {
            copy(from + i * STEP, some);
        }
        let number = KINDS[PIECES].0.to_le_bytes();
        for at in memchr::memmem::find_iter(&all, &number) {
            for i in 0..self.head.kinds {
                let Some(list) = at.checked_sub(self.head.table + i * KIND).and_then(|begins| all.get(begins..begins + whole)) else { continue };
                let mut list = list.to_vec();
                list[..HEAD].copy_from_slice(&self.begins);
                if Table::of(&list, self.head).is_ok_and(|table| table.things(self.base, self.file.bytes).is_ok_and(|(things, _)| !things.is_empty())) {
                    return Some(list);
                }
            }
        }
        None
    }

    /// What is in it. `words`: where words lay in memory that the game asked with for something behind the beginning of this archive, the nearest first.
    fn things(&self, words: &[usize]) -> Result<Found, String> {
        let of = |all: &[u8]| {
            let table = Table::of(all, self.head)?;
            let (things, pieces) = table.things(self.base, self.file.bytes)?;
            Ok::<Found, String>(Found { things, pieces, inner: table.inner(self.base, self.file.bytes) })
        };
        let there = self.there();
        let first = match &there {
            Ok(all) => of(all),
            Err(why) => Err((*why).to_owned()),
        };
        first.or_else(|why| {
            let Some(all) = words.iter().find_map(|&words| self.round(words)) else {
                let round = if words.is_empty() { ", and nothing was asked for behind its beginning".to_owned() } else { format!(", nor is it round the words of {} things asked for", words.len()) };
                return Err(format!("{why}{round}"));
            };
            of(&all)
        })
    }
}

/// Something the game asks for, by its first packed piece.
#[derive(Clone, Copy)]
struct Asked {
    file: usize,
    at: u64,
    stored: u32,
    bytes: u32,
}

/// What came by, so that the log can say why a list is not there.
struct Notes {
    /// Reads out of archives that are not packed, and their bytes.
    plain: [AtomicU64; 2],
    /// Lists that began in one of them; how many of these not at its beginning.
    begun: AtomicU64,
    within: AtomicU64,
    /// What began with a list's letters and was none; and the first of them in words.
    turned: AtomicU64,
    first: Mutex<Vec<String>>,
}

impl Notes {
    const fn new() -> Notes {
        Notes { plain: [const { AtomicU64::new(0) }; 2], begun: AtomicU64::new(0), within: AtomicU64::new(0), turned: AtomicU64::new(0), first: Mutex::new(Vec::new()) }
    }

    fn turns(&self, file: &File, at: u64, begins: &[u8], why: &str) {
        const TOLD: usize = 12;
        self.turned.fetch_add(1, Relaxed);
        let mut first = lock(&self.first);
        if first.len() < TOLD {
            first.push(format!("{} at {at:#x}: {why} ({})", file.name, in_words(begins)));
        }
    }

    fn line(&self) -> String {
        let n = |of: &AtomicU64| of.load(Relaxed);
        let first = lock(&self.first);
        format!(
            "archives: {} plain reads out of them so far, {:.1} MiB; {} lists began there, {} of these not at a read's beginning; {} began like one and are none{}{}",
            n(&self.plain[0]),
            n(&self.plain[1]) as f64 / 1048576.0,
            n(&self.begun),
            n(&self.within),
            n(&self.turned),
            if first.is_empty() { "" } else { ": " },
            first.join(" | ")
        )
    }
}

/// What the game's threads leave here.
struct Watch {
    on: AtomicBool,
    ending: AtomicBool,
    wake: Condvar,
    ended: (Mutex<bool>, Condvar),
    /// By their files (by where those are in memory) and where they begin there.
    seen: Mutex<BTreeMap<(usize, u64), Seen>>,
    /// Of each file and each place in it that was asked for, where the words lay in memory that the game asked with. (Archives lie in archives: the words of one say nothing of another.)
    words: Mutex<BTreeMap<(usize, u64), usize>>,
    asked: Mutex<Vec<Asked>>,
    notes: Notes,
}

static WATCH: Watch = Watch::new();

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|e| e.into_inner())
}

fn is_archive(file: &File) -> bool {
    !file.others && super::prepared::is_game_rpf(&file.name)
}

fn number_of(file: &'static File) -> usize {
    std::ptr::from_ref(file).addr()
}

impl Watch {
    const fn new() -> Watch {
        Watch {
            on: AtomicBool::new(false),
            ending: AtomicBool::new(false),
            wake: Condvar::new(),
            ended: (Mutex::new(false), Condvar::new()),
            seen: Mutex::new(BTreeMap::new()),
            words: Mutex::new(BTreeMap::new()),
            asked: Mutex::new(Vec::new()),
            notes: Notes::new(),
        }
    }

    fn was_read(&self, read: &Read, bytes: &[u8]) {
        if !self.on.load(Relaxed) || read.packing != Packing::None {
            return;
        }
        let Source::File(file, at) = read.from else { return };
        if !is_archive(file) {
            return;
        }
        let number = number_of(file);
        self.notes.plain[0].fetch_add(1, Relaxed);
        self.notes.plain[1].fetch_add(bytes.len() as u64, Relaxed);
        // (One read may bring several archives that lie in another one, and whatever is before them. All of it is looked through before the lock is taken: other threads that read wait for that.)
        let begin: Vec<usize> = memchr::memmem::find_iter(bytes, &LETTERS).collect();
        let mut seen = lock(&self.seen);
        for from in begin {
            let (base, begins) = (at + from as u64, &bytes[from..]);
            if base % 16 != 0 {
                continue;
            }
            let head = Head::read(begins).and_then(|head| if base + head.bytes as u64 <= file.bytes { Ok(head) } else { Err("it is longer than its file") });
            let head = match head {
                Ok(head) => head,
                Err(why) => {
                    self.notes.turns(file, base, begins, why);
                    continue;
                }
            };
            self.notes.begun.fetch_add(1, Relaxed);
            self.notes.within.fetch_add(u64::from(from != 0), Relaxed);
            let parts = if from == 0 { Vec::new() } else { vec![[0, begins.len().min(head.bytes), read.to + from]] };
            let begins = std::array::from_fn(|i| begins[i]);
            seen.insert((number, base), Seen { file, base, head, begins, parts, tries: 0, due: Instant::now() + WAITS[0] });
        }
        let Some((&(its, base), list)) = seen.range_mut(..=(number, at)).next_back() else { return };
        let from = (at - base.min(at)) as usize;
        if its == number && from < list.head.bytes {
            list.parts.push([from, bytes.len().min(list.head.bytes - from), read.to]);
            list.due = Instant::now() + WAITS[0];
        }
    }

    fn asks(&self, file: &'static File, mut at: u64, words: &[u64], kind: u8) {
        /// So many may wait to be held against the lists.
        const MOST: usize = 1 << 16;
        if !self.on.load(Relaxed) || !is_archive(file) {
            return;
        }
        // (A single word is no part of the list as a rule: the engine hands it over by itself. And nobody waits here: the next one does as well.)
        if words.len() > 1
            && let Ok(mut all) = self.words.try_lock()
        {
            let key = (number_of(file), at);
            if all.len() < MOST || all.contains_key(&key) {
                all.insert(key, words.as_ptr().addr());
            }
        }
        for &one in words {
            let piece = Piece::of(one, kind);
            if piece.packed {
                if let Ok(mut asked) = self.asked.try_lock()
                    && asked.len() < MOST
                {
                    asked.push(Asked { file: number_of(file), at, stored: piece.stored, bytes: piece.bytes });
                }
                return;
            }
            at += u64::from(piece.step);
        }
    }

    /// Those that are to be looked at now.
    fn due(&self) -> Vec<Seen> {
        let mut seen = lock(&self.seen);
        let now = Instant::now();
        let due: Vec<_> = seen.iter().filter(|(_, list)| list.due <= now).map(|(&key, _)| key).collect();
        due.iter().filter_map(|key| seen.remove(key)).collect()
    }

    /// It could not be read yet. `false`: it is not tried again.
    fn again(&self, mut list: Seen) -> bool {
        list.tries += 1;
        let Some(&wait) = WAITS.get(list.tries) else { return false };
        list.due = Instant::now() + wait;
        // (Not in the place of one that was read meanwhile.)
        lock(&self.seen).entry((number_of(list.file), list.base)).or_insert(list);
        true
    }
}

/// Whether anybody looks for the archives' lists in what is read (`XIAOHU_NATIVE_ARCHIVES_LIST=1`).
pub(super) fn is_on() -> bool {
    WATCH.on.load(Relaxed)
}

/// The threads that read have brought these bytes: perhaps a list, or a part of one.
pub(super) fn was_read(read: &Read, bytes: &[u8]) {
    WATCH.was_read(read, bytes);
}

/// The game asks for the pieces of this file that these words describe, one behind the other from here on. The words are a part of the archive's list as a rule.
pub(super) fn asks(file: &'static File, at: u64, words: &[u64], kind: u8) {
    WATCH.asks(file, at, words, kind);
}

// ---- What is written down ----------------------------------------------------------------------------------------------------------------

/// How each archive's part of the file begins: these letters; how many bytes it has with this; a sum over what is behind that; the archive's number ([`number`]); its file's bytes and time;
/// how many things and pieces; how long the name is. Then the name, the things, the pieces.
const RECORD: &[u8; 16] = b"xiaohu archive\x01\0";
const RECORD_HEAD: usize = 64;
const SUMMED: usize = 24;
const THING: usize = 24;
const PIECE: usize = 8;

/// What an archive is known by: its file (name, size, time) and where it begins there.
fn number(file: &File, base: u64) -> u64 {
    let mut sum = blake3::Hasher::new();
    sum.update(&file.bytes.to_le_bytes()).update(&file.time.to_le_bytes()).update(&base.to_le_bytes()).update(plain(&file.name).as_bytes());
    let sum = sum.finalize();
    u64::from_le_bytes(std::array::from_fn(|i| sum.as_bytes()[i]))
}

/// What stands behind the drive, normalized like `prepared::plain` so an archive opened by two spellings gets one record.
fn plain(name: &str) -> String {
    super::prepared::plain(name)
}

/// A piece as it is written down: how many bytes it has stored, and how many more to the next one; how many unpacked, and whether it is packed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Short([u32; 2]);

impl Short {
    pub(super) fn of(piece: &Piece) -> Short {
        Short([piece.stored | (piece.step - piece.stored) << 28, piece.bytes | u32::from(piece.packed) << 31])
    }

    pub(super) fn stored(self) -> u32 {
        self.0[0] & 0xFFF_FFFF
    }

    pub(super) fn step(self) -> u32 {
        self.stored() + (self.0[0] >> 28)
    }

    pub(super) fn bytes(self) -> u32 {
        self.0[1] & 0x7FFF_FFFF
    }

    pub(super) fn packed(self) -> bool {
        self.0[1] >> 31 != 0
    }
}

fn record(file: &File, base: u64, things: &[Thing], pieces: &[Piece]) -> Vec<u8> {
    let name = plain(&file.name);
    let mut out = Vec::with_capacity(RECORD_HEAD + name.len() + 8 + things.len() * THING + pieces.len() * PIECE);
    out.extend_from_slice(RECORD);
    out.extend_from_slice(&[0; 8]);
    for number in [number(file, base), file.bytes, file.time] {
        out.extend_from_slice(&number.to_le_bytes());
    }
    for number in [things.len(), pieces.len(), name.len(), 0] {
        out.extend_from_slice(&(number as u32).to_le_bytes());
    }
    debug_assert_eq!(out.len(), RECORD_HEAD);
    out.extend_from_slice(name.as_bytes());
    out.resize(out.len().next_multiple_of(8), 0);
    for thing in things {
        out.extend_from_slice(&thing.place.to_le_bytes());
        for number in [thing.first, thing.count, thing.objects, u32::from(thing.kind)] {
            out.extend_from_slice(&number.to_le_bytes());
        }
    }
    for piece in pieces {
        Short::of(piece).0.iter().for_each(|number| out.extend_from_slice(&number.to_le_bytes()));
    }
    let bytes = out.len() as u32;
    out[16..20].copy_from_slice(&bytes.to_le_bytes());
    let sum = crc32(0, &out[SUMMED..]);
    out[20..SUMMED].copy_from_slice(&sum.to_le_bytes());
    out
}

/// What is written down of an archive.
pub(super) struct List {
    /// Its file's name behind the drive, as the game spells it, in small letters; how many bytes that had, and when it was written.
    pub(super) name: String,
    pub(super) bytes: u64,
    pub(super) time: u64,
    pub(super) things: Vec<Thing>,
    pub(super) pieces: Vec<Short>,
}

fn list_of(record: &[u8]) -> Option<List> {
    if record.len() < RECORD_HEAD || record[..16] != RECORD[..] || crc32(0, &record[SUMMED..]) != word(record, 20) {
        return None;
    }
    let [things, pieces, name] = [48, 52, 56].map(|at| word(record, at) as usize);
    let from = (RECORD_HEAD + name).next_multiple_of(8);
    let behind = from + things * THING;
    if record.len() != behind + pieces * PIECE {
        return None;
    }
    let things: Vec<Thing> = record[from..behind]
        .chunks_exact(THING)
        .map(|one| Thing { place: long(one, 0), first: word(one, 8), count: word(one, 12), objects: word(one, 16), kind: word(one, 20) as u8, given: 0 })
        .collect();
    let within = |thing: &Thing| thing.first as usize + thing.count as usize <= pieces;
    if !things.iter().all(within) {
        return None;
    }
    let name = std::str::from_utf8(&record[RECORD_HEAD..RECORD_HEAD + name]).ok()?.to_owned();
    let pieces = record[behind..].chunks_exact(PIECE).map(|one| Short([word(one, 0), word(one, 4)])).collect();
    Some(List { name, bytes: long(record, 32), time: long(record, 40), things, pieces })
}

/// Everything that is written down in this folder (that for what is prepared), and whether all of it was whole. (If not: [`forget`], and the game writes it anew at its next start.)
pub(super) fn lists(folder: &Path) -> (Vec<List>, bool) {
    let Ok(all) = std::fs::read(folder.join(FOLDER).join(FILE)) else { return (Vec::new(), true) };
    let (mut lists, mut at, mut whole) = (Vec::new(), 0, true);
    while let Some(head) = all.get(at..at + RECORD_HEAD) {
        let bytes = word(head, 16) as usize;
        let list = all.get(at..at + bytes).filter(|_| bytes >= RECORD_HEAD).and_then(list_of);
        let Some(list) = list else {
            whole = false;
            break;
        };
        lists.push(list);
        at += bytes;
    }
    (lists, whole && at == all.len())
}

/// The lists go. (Not while the game runs: it would go on writing to what is gone.)
pub(super) fn forget(folder: &Path) -> io::Result<()> {
    std::fs::remove_file(folder.join(FOLDER).join(FILE))
}

/// The file with all of them, for the one thread that writes there.
struct Lists {
    file: std::fs::File,
    known: HashSet<u64>,
    end: u64,
}

impl Lists {
    /// Goes on behind what is there. (What was not written whole, or whose sum does not match, is cut off. Holds write-exclusive share so a second start or `forget` cannot corrupt it.)
    fn open(folder: &Path) -> io::Result<Lists> {
        /// Windows `FILE_SHARE_READ`: readers (`--state`) may look, but no second writer or delete may race a running game.
        const SHARE_READ: u32 = 1;
        std::fs::create_dir_all(folder)?;
        let file = OpenOptions::new().read(true).write(true).create(true).truncate(false).share_mode(SHARE_READ).open(folder.join(FILE))?;
        let has = file.metadata()?.len();
        let (mut known, mut end) = (HashSet::new(), 0);
        let mut head = [0; RECORD_HEAD];
        let mut buf = Vec::new();
        while end + RECORD_HEAD as u64 <= has && matches!(file.seek_read(&mut head, end), Ok(RECORD_HEAD)) {
            let bytes = u64::from(word(&head, 16));
            if head[..16] != RECORD[..] || bytes < RECORD_HEAD as u64 || bytes > LONGEST as u64 || end + bytes > has {
                break;
            }
            buf.resize(bytes as usize, 0);
            let mut at = 0;
            while at < buf.len() {
                match file.seek_read(&mut buf[at..], end + at as u64) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => at += n,
                }
            }
            if at != buf.len() || crc32(0, &buf[SUMMED..]) != word(&head, 20) {
                break;
            }
            known.insert(long(&head, SUMMED));
            end += bytes;
        }
        file.set_len(end)?;
        Ok(Lists { file, known, end })
    }

    fn add(&mut self, file: &File, base: u64, things: &[Thing], pieces: &[Piece]) -> io::Result<()> {
        let record = record(file, base, things, pieces);
        write_at(&self.file, &record, self.end)?;
        self.end += record.len() as u64;
        self.known.insert(number(file, base));
        Ok(())
    }
}

// ---- The thread --------------------------------------------------------------------------------------------------------------------------

/// How much there is, for the log.
#[derive(Default)]
struct Sums {
    lists: usize,
    things: usize,
    /// Packed pieces, their bytes stored and unpacked; and those that are worth keeping, with their unpacked bytes.
    pieces: [u64; 3],
    kept: [u64; 2],
    /// By the engine's number for what it is: pieces and unpacked bytes.
    kinds: BTreeMap<u8, [u64; 2]>,
}

/// What is smaller is unpacked as soon as it is found in a store.
pub(super) const LEAST: u32 = 16 << 10;

impl Sums {
    fn add(&mut self, things: &[Thing], pieces: &[Piece]) {
        self.lists += 1;
        self.things += things.len();
        for thing in things {
            let kind = self.kinds.entry(thing.kind).or_default();
            for piece in pieces[thing.first as usize..][..thing.count as usize].iter().filter(|piece| piece.packed) {
                let [stored, bytes] = [piece.stored, piece.bytes].map(u64::from);
                (self.pieces, *kind) = ([self.pieces[0] + 1, self.pieces[1] + stored, self.pieces[2] + bytes], [kind[0] + 1, kind[1] + bytes]);
                if piece.bytes >= LEAST {
                    self.kept = [self.kept[0] + 1, self.kept[1] + bytes];
                }
            }
        }
    }

    fn line(&self) -> String {
        let gib = |bytes: u64| bytes as f64 / (1u64 << 30) as f64;
        let mut kinds: Vec<_> = self.kinds.iter().collect();
        kinds.sort_by_key(|(_, sums)| std::cmp::Reverse(sums[1]));
        let kinds: Vec<_> = kinds.iter().take(16).map(|(kind, [pieces, bytes])| format!("{kind:#04x} {pieces} of {:.1} GiB", gib(*bytes))).collect();
        format!(
            "archives: {} lists are written down: {} things in {} packed pieces, {:.1} GiB stored and {:.1} unpacked; from 16 KiB on {} pieces of {:.1} GiB; by kind: {}",
            self.lists,
            self.things,
            self.pieces[0],
            gib(self.pieces[1]),
            gib(self.pieces[2]),
            self.kept[0],
            gib(self.kept[1]),
            kinds.join(", ")
        )
    }
}

/// A thing of a list that was written down in this start, to hold against it what the game asks for: its first packed piece, where it ends, how many bytes all its packed pieces have
/// unpacked, and what it is.
#[derive(Clone, Copy)]
struct There {
    at: u64,
    end: u64,
    stored: u32,
    bytes: u32,
    whole: u32,
    kind: u8,
}

/// What the thread has in hand.
struct Hand {
    to: Lists,
    sums: Sums,
    /// By their files, each in the order of place.
    there: BTreeMap<usize, Vec<There>>,
    /// What the game asked for: as often with the very numbers of a list, at another piece of a thing, and where no list has anything.
    asked: [u64; 3],
    /// By the engine's number for what it is: how often, and unpacked bytes.
    kinds: BTreeMap<u8, [u64; 2]>,
    said: Instant,
    /// When the log heard last what came by, and how many lists it was told of that are not to be had yet.
    noted: Instant,
    waits: usize,
    /// Nothing was written down since the log was told.
    told: bool,
    vain: usize,
}

impl Hand {
    fn new(folder: &Path) -> io::Result<Hand> {
        let to = Lists::open(folder)?;
        Ok(Hand { to, sums: Sums::default(), there: BTreeMap::new(), asked: [0; 3], kinds: BTreeMap::new(), said: Instant::now(), noted: Instant::now(), waits: 0, told: true, vain: 0 })
    }

    fn turn(&mut self, watch: &Watch) {
        /// So often the log hears what was asked for.
        const SAYS: Duration = Duration::from_secs(60);
        /// And so often what came by.
        const NOTES: Duration = Duration::from_secs(30);
        let before = self.asked;
        let new = std::mem::take(&mut *lock(&watch.asked));
        new.iter().for_each(|one| self.holds(one));
        if self.asked != before && self.said.elapsed() >= SAYS {
            self.said = Instant::now();
            tracing::info!("{}", self.line());
        }
        if self.noted.elapsed() >= NOTES {
            self.noted = Instant::now();
            // (The threads that read are not to wait for the log.)
            let wait = lock(&watch.seen).len();
            tracing::info!("{}; {wait} lists wait to be looked at again", watch.notes.line());
        }
        let due = watch.due();
        if due.is_empty() && !self.told {
            self.told = true;
            tracing::info!("{}", self.sums.line());
        }
        for list in due {
            self.looks(watch, list);
        }
    }

    /// Holds something the game asks for against the lists. (Not what is of an archive whose list was there from an earlier start, or was not read yet.)
    fn holds(&mut self, one: &Asked) {
        let Some(all) = self.there.get(&one.file) else { return };
        let behind = all.partition_point(|there| there.at <= one.at);
        let Some(there) = behind.checked_sub(1).map(|i| all[i]).filter(|there| one.at < there.end) else {
            self.asked[2] += 1;
            return;
        };
        let is_same = (there.at, there.stored, there.bytes) == (one.at, one.stored, one.bytes);
        self.asked[usize::from(!is_same)] += 1;
        let kind = self.kinds.entry(there.kind).or_default();
        *kind = [kind[0] + 1, kind[1] + u64::from(there.whole)];
    }

    fn line(&self) -> String {
        let gib = |bytes: u64| bytes as f64 / (1u64 << 30) as f64;
        let mut kinds: Vec<_> = self.kinds.iter().collect();
        kinds.sort_by_key(|(_, sums)| std::cmp::Reverse(sums[1]));
        let there = |kind: &u8| self.sums.kinds.get(kind).map_or(0, |sums| sums[1]);
        let kinds: Vec<_> = kinds.iter().take(16).map(|(kind, [n, bytes])| format!("{kind:#04x} {n} times, {:.2} of {:.1}", gib(*bytes), gib(there(kind)))).collect();
        let [same, within, nowhere] = self.asked;
        format!(
            "archives: held against the lists, the game asked {} times: {same} with the same numbers, {within} at another piece of a thing, {nowhere} where no list has anything; GiB asked for (each time \
             again), of those there, by kind: {}",
            same + within + nowhere,
            kinds.join(", ")
        )
    }

    /// Keeps of a list what is needed for that.
    fn keeps(&mut self, file: &'static File, things: &[Thing], pieces: &[Piece]) {
        let all = self.there.entry(number_of(file)).or_default();
        for thing in things {
            let (mut at, mut first, mut whole) = (thing.place, None, 0u32);
            for piece in &pieces[thing.first as usize..][..thing.count as usize] {
                if piece.packed {
                    first = first.or(Some((at, piece.stored, piece.bytes)));
                    whole = whole.saturating_add(piece.bytes);
                }
                at += u64::from(piece.step);
            }
            if let Some((from, stored, bytes)) = first {
                all.push(There { at: from, end: at, stored, bytes, whole, kind: thing.kind });
            }
        }
        // (What was there is in order already, and so is what came: this kind of sorting only joins the two.)
        all.sort_by_key(|there| there.at);
    }

    /// Archives lie in archives. The game may have brought their lists into memory in a way nobody here recognises; but where each of them lies stands in the outer one's list, and its
    /// first bytes are never locked. So they are known at least, and are found by the words the game asks with ([`Seen::round`]).
    fn looks_into(&mut self, watch: &Watch, file: &'static File, base: u64, inner: &[u64]) {
        let mut n = 0;
        for &at in inner {
            if at == base || self.to.known.contains(&number(file, at)) || lock(&watch.seen).contains_key(&(number_of(file), at)) {
                continue;
            }
            // (There may be thousands of them, and most are no archives. The game ends without waiting for the rest, and its own reads go first.)
            if watch.ending.load(Relaxed) {
                break;
            }
            if super::reads::longest_now() > Duration::ZERO {
                std::thread::sleep(Duration::from_millis(1));
            }
            let mut begins = [0; HEAD];
            if file.read_once(at, &mut begins).is_err() {
                continue;
            }
            if let Ok(head) = Head::read(&begins)
                && at + head.bytes as u64 <= file.bytes
            {
                n += 1;
                lock(&watch.seen).insert((number_of(file), at), Seen { file, base: at, head, begins, parts: Vec::new(), tries: 0, due: Instant::now() + WAITS[0] });
            }
        }
        if n > 0 {
            tracing::info!("archives: in {} at {base:#x} lie {n} archives whose lists did not come by", file.name);
        }
    }

    fn looks(&mut self, watch: &Watch, list: Seen) {
        /// (Hundreds may fail for one reason.)
        const SAYS: usize = 8;
        /// So many are told of when they are looked at the second time in vain, with why.
        const WAITS_TOLD: usize = 24;
        /// So often one is looked for of which there is no trace yet.
        const UNTRACED: Duration = Duration::from_secs(20);
        /// The words of so many things are tried.
        const NEAREST: usize = 4;
        // (With a mod between the game and its files the list may be the mod's, and not that of the file with this size and time.)
        super::file_reads::look_again();
        if list.file.each_by_itself()
            || list.file.others
            || (!cfg!(test) && super::file_reads::is_written_over())
        {
            return;
        }
        let began = Instant::now();
        let (file, base) = (list.file, list.base);
        let words: Vec<usize> = {
            // (Not those of the next archive in the file, as far as that is known.)
            let end = lock(&watch.seen).range((number_of(file), base + 1)..).next().map_or(u64::MAX, |(&(its, next), _)| if its == number_of(file) { next } else { u64::MAX });
            lock(&watch.words).range((number_of(file), base)..(number_of(file), end)).take(NEAREST).map(|(_, &words)| words).collect()
        };
        // (Nobody read it past us and nobody has asked for anything in it: there is no trace of it yet.)
        if list.parts.is_empty() && words.is_empty() {
            let mut list = list;
            list.due = Instant::now() + UNTRACED;
            lock(&watch.seen).entry((number_of(file), base)).or_insert(list);
            return;
        }
        match list.things(&words) {
            Ok(Found { things, pieces, inner }) => {
                self.looks_into(watch, file, base, &inner);
                // (Written down at an earlier start. It was looked at for the others in it.)
                if self.to.known.contains(&number(file, base)) {
                    return;
                }
                if let Err(why) = self.to.add(file, base, &things, &pieces) {
                    self.vain += 1;
                    if self.vain <= SAYS {
                        tracing::warn!("archives: the list of {} cannot be written down: {why}", file.name);
                    }
                    return;
                }
                self.sums.add(&things, &pieces);
                self.keeps(file, &things, &pieces);
                self.told = false;
                tracing::debug!("archives: {} at {base:#x}: {} things, {} pieces, in {} ms", file.name, things.len(), pieces.len(), began.elapsed().as_millis());
            }
            Err(why) => {
                if list.tries == 1 && self.waits < WAITS_TOLD {
                    self.waits += 1;
                    let n: usize = list.parts.iter().map(|part| part[1]).sum();
                    tracing::info!("archives: the list of {} at {base:#x} cannot be read so far: {why}; {n} of its bytes came by in {} reads; {}", file.name, list.parts.len(), in_words(&list.begins));
                }
                if !watch.again(list) {
                    self.vain += 1;
                    if self.vain <= SAYS {
                        tracing::warn!("archives: the list of {} at {base:#x} cannot be read: {why}. What is in it cannot be prepared", file.name);
                    }
                }
            }
        }
    }
}

/// Begins to watch, before the game reads its first file. `folder`: that for what is prepared.
pub(super) fn begins(folder: &Path) {
    let folder = folder.join(FOLDER);
    let not = |why: io::Error| {
        WATCH.on.store(false, Relaxed);
        *lock(&WATCH.ended.0) = true;
        WATCH.ended.1.notify_all();
        tracing::warn!("archives: their pieces are not written down: {why}");
    };
    let work = move || {
        super::cores::background();
        // (Nobody waits for what is done here.)
        // SAFETY: this thread's own priority.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
        let mut hand = match Hand::new(&folder) {
            Ok(hand) => hand,
            Err(why) => return not(why),
        };
        tracing::info!("archives: their packed pieces are written down, {} lists are there already (XIAOHU_NATIVE_ARCHIVES_LIST=1)", hand.to.known.len());
        while !WATCH.ending.load(Relaxed) {
            let guard = lock(&WATCH.ended.0);
            if !WATCH.ending.load(Relaxed) {
                let _ = WATCH.wake.wait_timeout(guard, Duration::from_secs(1));
            }
            if WATCH.ending.load(Relaxed) {
                break;
            }
            hand.turn(&WATCH);
        }
        *lock(&WATCH.ended.0) = true;
        WATCH.ended.1.notify_all();
    };
    // (Before that thread has looked what is there: the game opens its first archives at once.)
    WATCH.ending.store(false, Relaxed);
    *lock(&WATCH.ended.0) = false;
    WATCH.on.store(true, Relaxed);
    if let Err(why) = std::thread::Builder::new().name("pc-archives".into()).spawn(work) {
        not(why);
    }
}

/// Stops watching when the game ends, waiting at most `limit` for any write in hand to finish cleanly.
pub(super) fn ends(limit: Duration) {
    if !WATCH.on.load(Relaxed) {
        return;
    }
    {
        let _guard = lock(&WATCH.ended.0);
        WATCH.ending.store(true, Relaxed);
    }
    WATCH.wake.notify_all();
    let ended = lock(&WATCH.ended.0);
    let _ = WATCH.ended.1.wait_timeout_while(ended, limit, |done| !*done);
}

#[cfg(test)]
#[path = "archives_tests.rs"]
pub(super) mod tests;
