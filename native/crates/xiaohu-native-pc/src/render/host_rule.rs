//! Textures that leave the card to keep our own room free are kept in the PC's memory too (`XIAOHU_NATIVE_TEXTURE_HOST_BY_RULE=1`, off by itself;
//! `docs/PC_RENDER.md`, "The files' textures").
//!
//! The RAM-VRAM cache (`host_cache.rs`) takes what leaves a card that is short of memory: one with less than three quarters of its reserve free. But what
//! nobody shows goes as soon as the whole reserve is not free any more, so on a card that is simply full the cache is never asked. In a player's log of
//! 1 January 2027 (RTX 4060, 8 GB, 16 GB chosen for the cache) 153,540 textures were let go in 21 minutes, and not one was kept.
//!
//! With this it goes by what happens, and not by a second number: whatever lets go of textures to keep room on the card, they may go into the cache. A copy
//! is work, though, and most never come back. So three things hold it down:
//! * [`Lid`]: so many a second, a quarter of a second's worth at once.
//! * [`Rule::takes`]: one that came back before, or a large one. What is left out is remembered by name, and taken next time if it was asked for again.
//! * Only on a PC with 20 GB or more, while [`SPARE`] of memory is free, and not where it is Windows' memory that they go for.
//!
//! What is copied stays as long as with `XIAOHU_NATIVE_TEXTURE_HOST_LONGER=1`: on the card alone a texture nobody shows lasts a minute or two already, and
//! half a minute more would hardly ever be the half that counts.

use std::collections::BTreeSet;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use super::files::Name;

/// Textures a second, and bytes.
const MANY: u64 = 128;
const BYTES: u64 = 16 << 20;
/// At once no more than what so much time gives.
const ROUND: Duration = Duration::from_millis(250);
/// Time shorter than this is not counted yet.
const SHORT: Duration = Duration::from_millis(50);
/// From so many bytes on a texture is copied that is not known to come back: unpacking a large one costs the most, and a copy of it hardly more than of a
/// small one.
const LARGE: u64 = 128 << 10;
/// What the PC must have free, in physical memory and in what Windows promises. (The cache itself leaves 2 GiB.)
const SPARE: u64 = 4 << 30;
/// So many names are remembered, and as many of those before them.
const NAMES: usize = 16_384;

/// Whether it is on: asked for, and on a PC with more than 16 GB.
pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = xiaohu_native_core::switch::on("XIAOHU_NATIVE_TEXTURE_HOST_BY_RULE");
        let on = asked && !crate::system::ram::is_careful();
        if on {
            tracing::info!(
                "PC renderer: textures that leave the card to keep room free go into the PC's memory: {MANY} and {} MiB a second at the most, from {} KiB on or if they came back before (XIAOHU_NATIVE_TEXTURE_HOST_BY_RULE=1)",
                BYTES >> 20,
                LARGE >> 10
            );
        } else if asked {
            tracing::info!("PC renderer: XIAOHU_NATIVE_TEXTURE_HOST_BY_RULE=1 does nothing on a PC with 16 GB of memory or less");
        }
        on
    })
}

/// Whether the PC has memory to spare for it now.
pub(super) fn is_roomy() -> bool {
    crate::system::ram::now().is_some_and(|ram| enough(ram.free, ram.promise))
}

fn enough(free: u64, promise: u64) -> bool {
    free.min(promise) >= SPARE
}

/// How many may still be copied. (A texture larger than what is left goes all the same, and the next ones wait until that is made up for.)
#[derive(Default)]
struct Lid {
    many: i64,
    bytes: i64,
    since: Option<Instant>,
}

impl Lid {
    fn fill(&mut self, now: Instant) {
        let passed = self.since.map_or(ROUND, |since| now.saturating_duration_since(since));
        if passed < SHORT {
            return;
        }
        self.since = Some(now);
        let worth = |a_second: u64, time: Duration| (u128::from(a_second) * time.as_millis() / 1000) as i64;
        // (A minute pays any debt.)
        let passed = passed.min(Duration::from_secs(60));
        self.many = (self.many + worth(MANY, passed)).min(worth(MANY, ROUND));
        self.bytes = (self.bytes + worth(BYTES, passed)).min(worth(BYTES, ROUND));
    }

    fn lets(&mut self, bytes: u64) -> bool {
        if self.many <= 0 || self.bytes <= 0 {
            return false;
        }
        self.many -= 1;
        self.bytes -= bytes as i64;
        true
    }
}

/// The last names that were put in: [`NAMES`] at the least, twice as many at the most.
#[derive(Default)]
struct Names {
    new: BTreeSet<Name>,
    old: BTreeSet<Name>,
}

impl Names {
    fn put(&mut self, name: Name) {
        if self.new.len() >= NAMES {
            self.old = std::mem::take(&mut self.new);
        }
        self.new.insert(name);
    }

    fn has(&self, name: &Name) -> bool {
        self.new.contains(name) || self.old.contains(name)
    }

    /// Whether it was there.
    fn take(&mut self, name: &Name) -> bool {
        // (Both are to be asked: it may be in both.)
        self.new.remove(name) | self.old.remove(name)
    }
}

/// What the cache knows for this, with the files' books held.
#[derive(Default)]
pub(super) struct Rule {
    /// Whether those that leave now leave for room on the card alone.
    now: bool,
    lid: Lid,
    /// Were asked for again after somebody had let go of them.
    back: Names,
    /// Left the card without a copy.
    gone: Names,
    copies: u64,
    copied: u64,
    small: u64,
    over: u64,
    asked: u64,
}

impl Rule {
    /// Textures are about to leave the card, `for_the_card`: to keep room there, and for nothing else.
    pub(super) fn begins(&mut self, for_the_card: bool, now: Instant) {
        self.now = for_the_card;
        if for_the_card {
            self.lid.fill(now);
        }
    }

    pub(super) fn holds(&self) -> bool {
        self.now
    }

    /// Whether this one, which leaves the card now, is to be copied.
    pub(super) fn takes(&mut self, name: Name, bytes: u64) -> bool {
        let likely = bytes >= LARGE || self.back.has(&name);
        if likely && self.lid.lets(bytes) {
            self.copies += 1;
            self.copied += bytes;
            return true;
        }
        *(if likely { &mut self.over } else { &mut self.small }) += 1;
        self.gone.put(name);
        false
    }

    /// One nobody had any more was wanted again, and was still there: on the card or in the PC's memory.
    pub(super) fn came_back(&mut self, name: Name) {
        if !self.back.has(&name) {
            self.back.put(name);
        }
    }

    /// One is wanted that is nowhere, and has to be read.
    pub(super) fn is_read(&mut self, name: Name) {
        if self.gone.take(&name) {
            self.asked += 1;
            self.came_back(name);
        }
    }

    pub(super) fn line(&self) -> String {
        format!(
            "; for room on the card alone: {} copied with {} MiB, {} over the lid, {} small ones that never came back; {} of those without a copy asked for again",
            self.copies,
            self.copied >> 20,
            self.over,
            self.small,
            self.asked
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn name(index: u32) -> Name {
        Name { path: 7, index, first: 0 }
    }

    #[test]
    fn it_is_off_by_itself() {
        if std::env::var_os("XIAOHU_NATIVE_TEXTURE_HOST_BY_RULE").is_none() {
            assert!(!on());
        }
    }

    #[test]
    fn no_more_than_the_lid_lets_through() {
        let start = Instant::now();
        let mut rule = Rule::default();
        // However many leave: four times a second, for ten seconds, and the first round.
        for round in 0..=40 {
            rule.begins(true, start + ROUND * round);
            for i in 0..1_000 {
                rule.takes(name(i), LARGE);
            }
        }
        assert_eq!(rule.copies, 41 * 32);
        assert_eq!(rule.copies + rule.over, 41_000);
        // Of large ones it is the bytes that count. One may be larger than a round's worth, and is paid for afterwards.
        let mut rule = Rule::default();
        for round in 0..=40 {
            rule.begins(true, start + ROUND * round);
            for i in 0..10 {
                rule.takes(name(i), 22 << 20);
            }
        }
        assert!(rule.copied <= 10 * BYTES + (4 << 20) + (22 << 20), "{}", rule.copied >> 20);
        assert!(rule.copies >= 7, "{}", rule.copies);
        // Nothing is saved up, and rounds that follow each other at once give nothing more.
        let mut rule = Rule::default();
        for late in [0, 1, 2, 3_600_000, 3_600_001] {
            rule.begins(true, start + Duration::from_millis(late));
            for i in 0..1_000 {
                rule.takes(name(i), LARGE);
            }
        }
        assert_eq!(rule.copies, 2 * 32);
    }

    #[test]
    fn a_small_one_is_copied_once_it_is_known_to_come_back() {
        let mut rule = Rule::default();
        rule.begins(true, Instant::now());
        assert!(rule.holds());
        assert!(!rule.takes(name(1), 4 << 10) && !rule.takes(name(2), 4 << 10));
        assert!(rule.takes(name(3), LARGE));
        // The first is read again, a third one for the first time.
        rule.is_read(name(1));
        rule.is_read(name(4));
        assert!(rule.takes(name(1), 4 << 10));
        assert!(!rule.takes(name(2), 4 << 10) && !rule.takes(name(4), 4 << 10));
        // One that was found on the card or in the PC's memory counts as well.
        rule.came_back(name(2));
        assert!(rule.takes(name(2), 4 << 10));
        assert_eq!((rule.copies, rule.small, rule.over, rule.asked), (3, 4, 0, 1));
        // Where they do not leave for the card's room it has no say.
        rule.begins(false, Instant::now());
        assert!(!rule.holds());
    }

    #[test]
    fn names_are_forgotten_the_oldest_first() {
        let mut names = Names::default();
        (0..3 * NAMES as u32).for_each(|i| names.put(name(i)));
        assert!(names.new.len() + names.old.len() <= 2 * NAMES);
        assert!(names.has(&name(3 * NAMES as u32 - 1)) && names.has(&name(2 * NAMES as u32)) && !names.has(&name(0)));
        assert!(names.take(&name(2 * NAMES as u32)) && !names.has(&name(2 * NAMES as u32)) && !names.take(&name(0)));
    }

    #[test]
    fn the_pc_must_have_memory_to_spare() {
        assert!(enough(SPARE, SPARE) && enough(20 << 30, 5 << 30));
        assert!(!enough(SPARE - 1, 40 << 30) && !enough(40 << 30, SPARE - 1) && !enough(0, 0));
    }
}
