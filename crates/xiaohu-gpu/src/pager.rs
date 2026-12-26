//! The layer's allocator of streamed memory, in place of the title's pager.
//!
//! **What it replaces.** The title's pager hands streamed resources
//! address ranges in two windows (A for the CPU, B for the GPU) and
//! maps pool pages under them with page-mapping calls on its own copy
//! queue. Here the windows are one
//! arena of ordinary title memory, write-watched like any plain reservation
//! (`crate::watch`), and nothing is mapped or unmapped in it: the
//! front end replaces the pager's entry points whole (`apps/xiaohu`
//! `hooks::stream_pager`) and they call this module. `xmem_pager_init`
//! publishes the arena as both windows, so every address the title derives
//! from them (window B to A and back) is the arena address itself; the
//! title's own windows stay reserved and idle.
//!
//! **The arena.** A reservation of the window's size in the title's own
//! window's address range, made by the runtime as the title's plain
//! reservations are (`xiaohu_hle` xmem `XMemVirtualAlloc`, registered in
//! `crate::regions`). Its pages are committed where the title's pager
//! mapped pool pages and decommitted where it unmapped them: a block's
//! first pages, as many as its chunk's size rounded to 64 KiB (the title
//! maps no more of a block), and a small page, at the hand-out; all of them
//! when the block or the emptied small page goes back to the free ones
//! (one a storage read still writes: when it leaves its rest). So what the
//! process has committed of the arena is what is handed out, and a title
//! or layer access to memory given back faults as it would on the console
//! once the unmap ran, where it read whatever the next owner wrote. The
//! layer's own reads of title memory at an address it holds from before a
//! release go through the kernel and fail there (`crate::safecopy`). Two
//! of its accesses come after the recording. The rectangle expansion
//! (`crate::draw`) reads its vertices at the submission: a streamed
//! buffer's only where a pipeline got no rectangle stage and its vertex
//! buffer is a piece (the pieces' line counts those reads). A deferred
//! read holds the pieces lock from checking the recorded identity through
//! copying the vertices. A released or reissued piece leaves the rectangles
//! zeroed and counted, even if its old system copy is still readable.
//! This deliberately suppresses stale geometry where the console could
//! read the next owner's bytes after reuse.
//! A read-back's rows (`crate::host` `read_backs`) are written to the
//! address of the title's buffer object, which for a streamed buffer is
//! its piece's and no memory at all (`crate::pieces`).
//!
//! **The shapes.** As the title's pager hands them out:
//! - A chunk of over 61441 bytes gets a block of its own: 64 KiB pages, a
//!   power of two of them, aligned to the block's size, from a buddy
//!   allocator over the arena's pages ([`Buddy`]); the lowest free address
//!   that fits is taken.
//! - A smaller chunk gets 4 KiB slots in a small page (one 64 KiB page of 16
//!   slots); a chunk of the CPU (a resource map's virtual chunk) and one of
//!   the GPU (a physical chunk) never share a page. The first run of free
//!   slots that fits is taken, in the lowest page that has one.
//! - A map with a page count (`small_pages`, the trim of its last virtual
//!   chunk) gives back all of that chunk but its first slots: its page
//!   becomes a small page whose first `small_pages` slots stay handed out.
//!
//! **The budget.** The title's counter `g_mem_stream_pool_used` is kept as
//! the title's pager keeps it, under the title's own lock
//! (`g_xmem_pager_lock`, through the title's lock functions): a block adds
//! its chunk's size rounded to 64 KiB once all of the map is claimed (taken
//! back if the host then refuses its memory), a new small
//! page adds 64 KiB, a small page emptied takes it back. A map whose
//! estimate does not fit under `g_mem_stream_pool_budget` is refused and
//! sets `g_mem_stream_starved`. A new small page must fit alongside the
//! map's still-uncounted blocks; only a lowered budget with
//! `XIAOHU_STREAM_BUDGET_LOAN=1` may be lent. The peak is kept. This module keeps its own count from
//! what it holds, for the frame line beside the title's.
//!
//! **The loan (opt-in: `XIAOHU_STREAM_BUDGET_LOAN=1` / `VICTORY_STREAM_BUDGET_LOAN=1`).**
//! A budget [`lower_budget`] lowered holds the title to less than its
//! console gives it, and while the game runs the title copes by its own
//! means (its fit, its pressure levels). It cannot while it holds the game
//! until the streaming around a point is in (its streaming pause,
//! [`STREAMING_PAUSE`] of `g_sys_pause_q`): with the pool full of what it
//! may not give back, nothing it waits for can come in, and
//! `xmem_stream_pressure_frame_update_q` takes that for a deadlock. Once
//! the pool was refused at its highest pressure level with nothing to give
//! back three times, and the requests it watches neither fell in number
//! nor moved since its last look, it breaks into the debugger while the
//! pause is held: `int3`, exception 0x80000003 at title+0x2279daa in build
//! 1.0.2.1, with `al` = 2 (the pause byte) at the break. When enabled, in
//! that pause a hand-out the lowered budget refuses raises the budget
//! instead (a loan, [`Locked::lend`]): by what the hand-out needs and
//! [`LOAN_STEP`] more, up to a ceiling of the pool's use and the card's
//! room under its target, at most the title's own budget ([`loan_ceiling`]),
//! which every new look at the card in the pause may lower
//! ([`Locked::pause_ceiling`]). The ceiling bounds all the pool's growth
//! in the pause: the budget the title sees stands at most at it, never
//! under the use ([`Locked::settle`]), so a hand-out under the lowered
//! budget and the title's own reservations from the pool are held to the
//! card's room too. The budget is settled so as a hand-out starts, again
//! before each of its loans, and as a hand-out or a release ends: a loan
//! is decided against the very ceiling the budget was just held to, and
//! the title gets its lock back with the budget held to the last look
//! read. A look that comes between two hand-outs or releases is taken at
//! the next. A map is one hand-out: its whole estimate is admitted against
//! the ceiling as it starts, and its blocks are not asked about again. A
//! look that takes room while its chunks are handed out holds the budget
//! as the map ends, so the most the use then stands past what that look
//! left is the map's own size: its blocks, and the small pages it made
//! under the budget. A new small page that finds the budget reached asks
//! again, against the ceiling as it is then. Deciding block by block would
//! refuse halfway, and roll back, a map the title waits on in the very
//! pause the loan is for. With no figures of the card nothing is lent and
//! nothing held. A map refused after its loans (a later chunk that finds
//! no room, the arena not open) takes them back ([`Locked::unlend`]): only
//! what is handed out stays lent. Once the pause is over the budget goes
//! back to the lowered one at every hand-out and release: at once where
//! the pause held it under, with the use where it lent past ([`repaid`]),
//! never under the use. When the switch is off (the default), nothing is
//! lent or held.
//!
//! **The elastic budget (opt-in: `XIAOHU_STREAM_ELASTIC=1` / `VICTORY_STREAM_ELASTIC=1`).**
//! An automatic budget of a small card is chosen once, before anything is on
//! the card, and leaves a fixed amount for the rest. When enabled, where the
//! title is refused at it while the card has room under its target, the budget
//! rises by [`ELASTIC_STEP`] a frame, at most to the title's own
//! ([`elastic_tick`]). It comes back a step a frame once nothing was refused
//! for [`ELASTIC_CALM`] frames, or at once where the card is past its target,
//! never under the pool's use. The elastic value is kept apart from the
//! title's counter, which a loan raises too: a loan is repaid to
//! [`rest_budget`], so ending a pause does not take the rise back. A budget
//! asked for explicitly at launch (`--stream-budget` or user env/settings) is
//! a cap and does not move. When the switch is off (the default), the budget
//! stays fixed and no per-frame work runs.
//!
//! **The rescue (`XIAOHU_STREAM_RESCUE`; by itself only on cards of less than
//! 8704 MB, those whose budget the start lowers, and on a processor's
//! graphics, which it takes for one).** A loan is bounded by the card's room
//! under its target. A 6 GB
//! card has none in the world: what the title needs there is more than the
//! card's budget with every setting at its lowest. So the loan gives nothing
//! on the very cards the title's break was reported from. The rescue asks for
//! no room. It raises a lowered budget by [`RESCUE_STEP`], at most to the
//! title's own, in two cases only: as the title is about to break
//! ([`rescue_at_stop`], from the breakpoint itself,
//! `xiaohu_loader::stream_stop`), and where the title has held the game for
//! its streaming for [`RESCUE_WAIT_US`] with hand-outs refused all along
//! ([`rescue_tick`]), which shows as a black picture that does not end. The
//! second case by itself only under 7000 MB: a wait may also end without it,
//! and the memory it takes was never measured on a card of 8 GB. At the break
//! there is nothing to lose. What
//! the card cannot hold Windows puts in the PC's memory: slower, where the
//! game had ended or stood still. Once the title has let the game go for
//! [`RESCUE_WAIT_US`] the budget comes back with the pool's use ([`repaid`]).
//!
//! **The GPU side.** Nothing of the arena is on the card: a buffer whose
//! memory lies in it has a piece of the layer's buffers (`crate::pieces`),
//! made from its bytes there and released when the memory comes back here
//! (a block, a small page's slots), and the ray-tracing structures named
//! in that memory end with it (`crate::rt::released`). Mip levels hold no
//! range of the arena: they are held under handles (`crate::mips`). A
//! loaded texture's bytes come with its chunk and go to the card under a
//! handle at the place; the pages that hold nothing else stay handed out
//! and committed, their content given up (`crate::streamed::placed`). Where
//! the title's pager would have unmapped pages of window B, the texture
//! events hear it (`crate::texevents::unmapped`).
//!
//! **The host's calls and the locks.** A hand-out takes the title's lock, then
//! this allocator's, claims its blocks and slots and counts them, and lets both
//! go; only then, with `XIAOHU_PAGER_COMMIT_APART` (off until its run; else at
//! once), does Windows commit the pages ([`Later`], [`Apart`]), which can
//! take milliseconds and longer where memory is short. Then both locks are
//! taken once more, to show what others may use or, refused, to give all of it
//! back ([`alloc_map_finish`]). In between nobody else can reach the memory:
//! the pages are out of the free ones, the title gets no address before the
//! end, and a new small page's free slots are not offered. What other threads
//! see meanwhile is the title's count with the map in it.
//! Which lock may be taken inside which: the title's lock, then `STATE`, then
//! the locks of `crate::pieces`, `crate::rt` and the decommit worker's queue.
//! `ARENA_LIFECYCLE` comes before `STATE`. Whoever holds a [`DecommitGuard`]
//! may take the title's lock and `STATE`, so nobody waits for the guards
//! ([`wait_pending_decommits`]) with either held.
//!
//! **Reads in flight.** The title's pager counts a block's users: a storage
//! read into a block holds it from its enqueue to its batch's poll, so a
//! block released meanwhile is not handed out again until the read is done.
//! Here a block or an emptied small page that a read the layer serves still
//! writes ([`install`]'s question, answered by the storage queue) rests
//! until it does not, and is looked at again before the next block is taken.
//! The title's count leaves at the release, as the title's does.
//!
//! **Checks.** A wrong hand-out corrupts memory silently. Every hand-out is
//! taken from free space only, so two live ones cannot overlap; every
//! release is checked against what is live there (a block of that shape, or
//! slots all handed out), and one that does not match is refused and said
//! loudly ([`breach`]).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering::{self, Relaxed}};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::Duration;

/// Why a [`FreeSignal`] wait ended, from the condvar result: the wait ended
/// with its predicate false (the generation moved past the starting epoch),
/// or at the backoff deadline with the predicate still true.
///
/// Two limits matter, both verified by removing `notify_all` from
/// `notify_up_to`: after a lost notification the generation has still moved
/// (it is bumped before notifying), and `wait_timeout_while` rechecks the
/// predicate when its inner wait times out, so it then still reports the
/// predicate-false outcome. `WaitEnd` alone therefore cannot distinguish a
/// prompt wake from a lost wake discovered at the deadline. The tests that
/// prove a wake pair it with the bounded exit handshake in `ParkedWaiter`:
/// the waiter parks far longer than the exit bound, so an exit received
/// inside the bound can only have been ended by the predicate change.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WaitEnd {
    /// The wait ended with the predicate false: the generation had moved.
    Freed,
    /// The deadline expired with the predicate still true: the generation
    /// had not moved, so nothing freed this wait's signal.
    Timeout,
}

/// The pager's page and a small page's slot.
pub const PAGE: usize = 64 << 10;
const SLOT: usize = 4 << 10;
/// The smallest chunk that gets a block of its own (the title's
/// `xmem_pager_alloc_resource_map`: a chunk of 0 to 61441 bytes gets slots).
const BIG: u64 = 61442;
/// Orders of the buddy allocator: blocks of 1 to 2^MAX_ORDER pages.
const MAX_ORDER: usize = 20;

/// Where the title keeps what the allocator works with: offsets resolved to
/// addresses in its image.
#[derive(Clone, Copy, Debug)]
pub struct Title {
    /// `g_xmem_pager_lock` and the title's functions that take and give
    /// it (`fn(&lock)`).
    pub lock: usize,
    pub lock_fn: usize,
    pub unlock_fn: usize,
    /// `g_mem_stream_pool_used`, `g_mem_stream_pool_budget` (eight bytes
    /// each), `g_mem_stream_starved` (a byte) and the peak of the used
    /// count (eight bytes).
    pub used: usize,
    pub budget: usize,
    pub starved: usize,
    pub peak: usize,
    /// `g_mem_stream_category_budgets`: [`CATEGORIES`] budgets of eight
    /// bytes each.
    pub categories: usize,
    /// `g_sys_pause_q`, the title's pause reasons (a byte), of which
    /// [`STREAMING_PAUSE`] is the one the loan goes by; 0: none known (no
    /// loan).
    pub pause: usize,
}

/// The bit of `g_sys_pause_q` held while the title holds the game until
/// the streaming around a point is in (module comment, **The loan**).
/// `sys_pause_update_q` holds a bit for each kind of pause request held,
/// bit 1 for kind 2, and the title makes a request of kind 2 at one site
/// only: the wait for the streaming around a point, while some of what it
/// counts there is not in.
pub const STREAMING_PAUSE: u8 = 1 << 1;

/// The least a loan raises the budget by past what its hand-out needs: room
/// for the next hand-outs of the same wait, and for the title's own
/// reservations from the pool (its jobs' pages, which it refuses itself at
/// the budget) without a loan each.
const LOAN_STEP: u64 = 64 << 20;

/// The title's streaming categories, each with a budget of its own.
const CATEGORIES: usize = 10;

/// Where the title keeps the allocator's lock and counters ([`install`]).
static TITLE: OnceLock<Title> = OnceLock::new();
/// The pool budget the launch asked for, in bytes; 0 for the title's own
/// ([`install`], [`lower_budget`]).
static ASKED: AtomicU64 = AtomicU64::new(0);
/// The title's own pool budget and the one [`lower_budget`] lowered it to,
/// in bytes; both 0 while the title's stands (nothing is lent).
static OWN: AtomicU64 = AtomicU64::new(0);
static LOWERED: AtomicU64 = AtomicU64::new(0);
/// The most the pool may hold in the title's streaming pause held now
/// ([`Locked::pause_ceiling`]), set at the pause's first hand-out or
/// release with figures of the card; 0 while none is set in one.
static CEILING: AtomicU64 = AtomicU64::new(0);
/// The count of looks at the card ([`crate::cardmem::room`]) that
/// [`CEILING`] was last set at.
static CEILING_LOOK: AtomicU64 = AtomicU64::new(0);
/// Loans made since the start ([`Locked::lend`]).
static LOANS: AtomicU64 = AtomicU64::new(0);
/// What was said in the streaming pause held now ([`SAID_LENT`],
/// [`SAID_HELD`], [`SAID_BLIND`]), each once a pause; cleared as it ends.
static PAUSE_SAID: AtomicU8 = AtomicU8::new(0);
const SAID_LENT: u8 = 1;
const SAID_HELD: u8 = 2;
const SAID_BLIND: u8 = 4;
/// Whether a storage read the layer serves, not finished, writes `[at, at +
/// len)` (`xiaohu_hle` dstorage `destination_in_flight`).
static IN_FLIGHT: OnceLock<fn(usize, usize) -> bool> = OnceLock::new();
/// The arena's start and length, from [`open`].
static ARENA: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
/// The length of the reservation [`open`] was given, which the title is told as its windows'
/// size (the arena is its whole 64 KiB pages).
static RESERVED: AtomicUsize = AtomicUsize::new(0);

/// Whether any of `[at, at + len)` lies in the address range of streamed memory: the
/// reservation published as the pager's windows, `[base, base + its size)` as the title tests
/// an address against them (false before [`open`]). No buffer of `crate::rt` that holds
/// ray-tracing structures has a card range that meets it, so a structure's card address is
/// never a prebuilt structure's title address, nor an address the title would rebase as one
/// of its windows'.
pub(crate) fn meets_window(at: u64, len: u64) -> bool {
    // Acquire pairs with the Release stores in `open` and `clear_arena` so `ARENA[0]` is visible.
    let size = RESERVED.load(Ordering::Acquire) as u64;
    let base = ARENA[0].load(Relaxed) as u64;
    let Some(end) = base.checked_add(size) else {
        return false;
    };
    size != 0 && at < end && base < at.saturating_add(len.max(1))
}

/// Whether `[at, at + len)` lies in the arena (none before [`open`]).
pub(crate) fn in_arena(at: usize, len: usize) -> bool {
    // Acquire pairs with the Release stores in `open` and `clear_arena` so `ARENA[0]` is visible.
    let size = ARENA[1].load(Ordering::Acquire);
    let base = ARENA[0].load(Relaxed);
    let Some(end) = base.checked_add(size) else {
        return false;
    };
    size != 0 && at >= base && at.checked_add(len).is_some_and(|range_end| range_end <= end)
}

/// Default safe minimum for `XIAOHU_STREAM_BUDGET_FLOOR=1` (MiB): keeps the
/// title's streaming pool and proportional category budgets above Series S's
/// non-evictable working set (~2,133-2,180 MiB steady state, ~2,464 MiB at
/// world entry) so `xmem_stream_pressure_frame_update_q` (`+0x2279daa`) does
/// not deadlock and assert on 6 GB cards whose profile injects 1,500 MiB.
const STREAM_BUDGET_FLOOR_DEFAULT_MB: u64 = 2500;
const STREAM_BUDGET_FLOOR_MAX_MB: u64 = 1_048_576;

/// Parses `XIAOHU_STREAM_BUDGET_FLOOR` / `VICTORY_STREAM_BUDGET_FLOOR`:
/// - `None`, empty, `0`, `off`, `false`, `no`: `Ok(None)` (disabled, default).
/// - `1`, `on`, `true`, `yes`: `Ok(Some(STREAM_BUDGET_FLOOR_DEFAULT_MB << 20))`.
/// - Positive integer in MiB (`2..=1_048_576`): `Ok(Some(mb << 20))`.
fn parse_stream_budget_floor(value: Option<&str>) -> Result<Option<u64>, String> {
    let Some(raw) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let lower = raw.to_ascii_lowercase();
    match lower.as_str() {
        "0" | "off" | "false" | "no" => Ok(None),
        "1" | "on" | "true" | "yes" => Ok(Some(STREAM_BUDGET_FLOOR_DEFAULT_MB << 20)),
        _ => match lower.parse::<u64>() {
            Ok(mb) if (2..=STREAM_BUDGET_FLOOR_MAX_MB).contains(&mb) => Ok(Some((mb << 20) & !0xFFFF)),
            _ => Err(raw.to_owned()),
        },
    }
}

/// Configured stream-budget floor in bytes, read once at startup (default off).
static STREAM_BUDGET_FLOOR: OnceLock<Option<u64>> = OnceLock::new();

fn stream_budget_floor_bytes() -> Option<u64> {
    *STREAM_BUDGET_FLOOR.get_or_init(|| {
        let raw = std::env::var("XIAOHU_STREAM_BUDGET_FLOOR")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_STREAM_BUDGET_FLOOR")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        match parse_stream_budget_floor(raw.as_deref()) {
            Ok(Some(bytes)) => {
                tracing::info!(
                    "streamed memory: stream budget floor {} MB (XIAOHU_STREAM_BUDGET_FLOOR / VICTORY_STREAM_BUDGET_FLOOR)",
                    bytes >> 20
                );
                Some(bytes)
            }
            Ok(None) => {
                tracing::info!(
                    "streamed memory: stream budget floor off (XIAOHU_STREAM_BUDGET_FLOOR / VICTORY_STREAM_BUDGET_FLOOR)"
                );
                None
            }
            Err(bad) => {
                tracing::warn!(
                    value = %bad,
                    "streamed memory: ignoring invalid XIAOHU_STREAM_BUDGET_FLOOR / VICTORY_STREAM_BUDGET_FLOOR (expected 0/off, 1/on, or MiB 2..={STREAM_BUDGET_FLOOR_MAX_MB}); floor stays off"
                );
                None
            }
        }
    })
}

/// Applies an optional stream-budget floor (in bytes, 64 KiB aligned) to an
/// asked-for lowered budget (`asked > 0`). Never alters `asked == 0` (title's
/// own budget) and returns `(effective_asked, raised)`.
fn apply_stream_budget_floor(asked: u64, floor: Option<u64>) -> (u64, bool) {
    if asked == 0 {
        return (0, false);
    }
    match floor.map(|f| f & !0xFFFF) {
        Some(f) if f > asked => (f, true),
        _ => (asked, false),
    }
}

/// Parses `XIAOHU_STREAM_BUDGET_LOAN` / `VICTORY_STREAM_BUDGET_LOAN`
/// (default OFF): `1`/`on`/`true`/`yes` enables lending and card-room
/// ceiling enforcement during the title's streaming pause; `0`/`off`/`false`/`no`
/// or unset leaves it off.
fn parse_stream_budget_loan(value: Option<&str>) -> Result<bool, String> {
    let Some(raw) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(false);
    };
    match raw.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Ok(false),
        "1" | "on" | "true" | "yes" => Ok(true),
        _ => Err(raw.to_owned()),
    }
}

/// Whether streaming-pause budget loans are enabled (`XIAOHU_STREAM_BUDGET_LOAN`
/// / `VICTORY_STREAM_BUDGET_LOAN`, read once at startup; default off).
static STREAM_BUDGET_LOAN: OnceLock<bool> = OnceLock::new();

fn init_stream_budget_loan() -> bool {
    *STREAM_BUDGET_LOAN.get_or_init(|| {
        let raw = std::env::var("XIAOHU_STREAM_BUDGET_LOAN")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_STREAM_BUDGET_LOAN")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        match parse_stream_budget_loan(raw.as_deref()) {
            Ok(true) => {
                tracing::info!(
                    "streamed memory: streaming-pause budget loan on (XIAOHU_STREAM_BUDGET_LOAN / VICTORY_STREAM_BUDGET_LOAN)"
                );
                true
            }
            Ok(false) => false,
            Err(bad) => {
                tracing::warn!(
                    value = %bad,
                    "streamed memory: ignoring invalid XIAOHU_STREAM_BUDGET_LOAN / VICTORY_STREAM_BUDGET_LOAN (expected 0/off or 1/on); loan stays off"
                );
                false
            }
        }
    })
}

#[inline]
fn stream_budget_loan_enabled() -> bool {
    #[cfg(test)]
    if let Some(forced) = tests::FORCE_STREAM_BUDGET_LOAN.get() {
        return forced;
    }
    init_stream_budget_loan()
}

/// Parses `XIAOHU_REFUSAL_PARK` / `VICTORY_REFUSAL_PARK` (default OFF):
/// `1`/`on`/`true`/`yes` restores timed parking past [`REFUSAL_SPIN_THRESHOLD`]
/// on the in-game refusal path; `0`/`off`/`false`/`no` or unset keeps the
/// default yield.
fn parse_refusal_park(value: Option<&str>) -> Result<bool, String> {
    let Some(raw) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(false);
    };
    match raw.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Ok(false),
        "1" | "on" | "true" | "yes" => Ok(true),
        _ => Err(raw.to_owned()),
    }
}

/// Whether the in-game refusal path parks past [`REFUSAL_SPIN_THRESHOLD`]
/// (`XIAOHU_REFUSAL_PARK` / `VICTORY_REFUSAL_PARK`, read once at startup;
/// default off: yields instead).
static REFUSAL_PARK: OnceLock<bool> = OnceLock::new();

fn init_refusal_park() -> bool {
    *REFUSAL_PARK.get_or_init(|| {
        let raw = std::env::var("XIAOHU_REFUSAL_PARK")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_REFUSAL_PARK")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        match parse_refusal_park(raw.as_deref()) {
            Ok(true) => {
                tracing::info!(
                    "streamed memory: refusal park on (XIAOHU_REFUSAL_PARK / VICTORY_REFUSAL_PARK)"
                );
                true
            }
            Ok(false) => {
                tracing::info!(
                    "streamed memory: refusal park off, yielding past burst (XIAOHU_REFUSAL_PARK / VICTORY_REFUSAL_PARK)"
                );
                false
            }
            Err(bad) => {
                tracing::warn!(
                    value = %bad,
                    "streamed memory: ignoring invalid XIAOHU_REFUSAL_PARK / VICTORY_REFUSAL_PARK (expected 0/off or 1/on); refusal park stays off"
                );
                false
            }
        }
    })
}

/// `XIAOHU_REFUSAL_PARK=1` (alias `VICTORY_REFUSAL_PARK`, or `on`, `true`,
/// `yes`): the in-game refusal path parks past the burst as it did before,
/// for hosts where the yield's core use shows. Read once at startup.
#[inline]
fn refusal_park() -> bool {
    #[cfg(test)]
    if let Some(forced) = tests::FORCE_REFUSAL_PARK.get() {
        return forced;
    }
    init_refusal_park()
}

/// Parses `XIAOHU_PAGER_WARM_POOL` / `VICTORY_PAGER_WARM_POOL`:
/// `1`/`on`/`true`/`yes` enables the bounded warm LIFO committed block pool
/// and deferred out-of-lock decommits; `0`/`off`/`false`/`no` keeps the plain path
/// (zero extra committed RAM retained in the warm pool); unset gives `None` (the RAM-based default).
fn parse_pager_warm_pool(value: Option<&str>) -> Result<Option<bool>, String> {
    let Some(raw) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    match raw.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Ok(Some(false)),
        "1" | "on" | "true" | "yes" => Ok(Some(true)),
        _ => Err(raw.to_owned()),
    }
}

/// Installed RAM from which the warm pool is on without a setting (3.3.4): PCs sold with 24 GB report a little
/// under 24 GiB, 16 GB PCs about 15.8 GiB, so the line sits between them. Below it the pool stays off so 16 GB
/// PCs keep the up to 512 MiB it can hold.
const WARM_POOL_AUTO_MIN_RAM: u64 = 20 << 30;

/// Default of the warm pool when neither switch is set: on with at least [WARM_POOL_AUTO_MIN_RAM] installed,
/// off below it or when the size is unknown.
fn warm_pool_default_for_ram(total_bytes: Option<u64>) -> bool {
    total_bytes.is_some_and(|t| t >= WARM_POOL_AUTO_MIN_RAM)
}

/// Whether the pool runs small ([`small_warm_cap`]): a PC with less RAM than
/// [`WARM_POOL_AUTO_MIN_RAM`] and `XIAOHU_PAGER_WARM_SMALL` on, the pool itself
/// not set.
static WARM_SMALL: AtomicBool = AtomicBool::new(false);

/// Whether an unset pool is on, and whether it is the small one.
fn warm_pool_unset(total_bytes: Option<u64>, small_asked: bool) -> (bool, bool) {
    if warm_pool_default_for_ram(total_bytes) {
        return (true, false);
    }
    let small = small_asked && total_bytes.is_some();
    (small, small)
}

/// The most the small pool keeps, by the physical memory that is free: what it
/// keeps is memory other programs of a small PC could have.
fn small_warm_cap(free_bytes: Option<u64>) -> u64 {
    match free_bytes {
        Some(free) if free >= 2 << 30 => WARM_CAP_LOW,
        Some(free) if free >= 1 << 30 => WARM_CAP_TIGHT,
        _ => 0,
    }
}

/// Whether the bounded warm LIFO committed block pool is enabled
/// (`XIAOHU_PAGER_WARM_POOL` / `VICTORY_PAGER_WARM_POOL`, read once at startup;
/// unset: on with 24 GB of RAM or more since 3.3.4).
static PAGER_WARM_POOL: OnceLock<bool> = OnceLock::new();

#[cfg_attr(test, allow(dead_code))]
fn init_pager_warm_pool() -> bool {
    *PAGER_WARM_POOL.get_or_init(|| {
        let raw = std::env::var("XIAOHU_PAGER_WARM_POOL")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                std::env::var("VICTORY_PAGER_WARM_POOL")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
            });
        let parsed = parse_pager_warm_pool(raw.as_deref()).map(|asked| {
            asked.unwrap_or_else(|| {
                let total = crate::host::physical_memory().map(|m| m.total_bytes);
                let asked = xiaohu_core::switch::on_either("XIAOHU_PAGER_WARM_SMALL", "VICTORY_PAGER_WARM_SMALL");
                let (on, small) = warm_pool_unset(total, asked);
                if small {
                    WARM_SMALL.store(true, Relaxed);
                    LAST_WARM_CAP.store(WARM_CAP_TIGHT, Relaxed);
                }
                tracing::info!(
                    on,
                    small,
                    total_ram_mb = total.map(|t| t >> 20),
                    min_ram_mb = WARM_POOL_AUTO_MIN_RAM >> 20,
                    "streamed memory: warm block pool not set; on by default with 24 GB of RAM or more (XIAOHU_PAGER_WARM_POOL=0 turns it off)"
                );
                on
            })
        });
        match parsed {
            Ok(true) => {
                let most = if WARM_SMALL.load(Relaxed) { WARM_CAP_LOW } else { WARM_CAP_NORMAL };
                tracing::info!(
                    most_mb = most >> 20,
                    "streamed memory: bounded warm LIFO block pool on (XIAOHU_PAGER_WARM_POOL / VICTORY_PAGER_WARM_POOL)"
                );
                true
            }
            Ok(false) => {
                tracing::info!(
                    "streamed memory: bounded warm LIFO block pool off (XIAOHU_PAGER_WARM_POOL / VICTORY_PAGER_WARM_POOL)"
                );
                false
            }
            Err(bad) => {
                tracing::warn!(
                    value = %bad,
                    "streamed memory: ignoring invalid XIAOHU_PAGER_WARM_POOL / VICTORY_PAGER_WARM_POOL (expected 0/off or 1/on); warm pool stays off"
                );
                false
            }
        }
    })
}

/// `XIAOHU_PAGER_WARM_POOL` (alias `VICTORY_PAGER_WARM_POOL`): bounded
/// warm LIFO committed block pool (up to 512 MiB under healthy commit headroom,
/// 128 MiB under 6 GiB headroom, 64 MiB under 3 GiB, 0 under 1.5 GiB) with deferred out-of-lock
/// decommits. Unset: on with 24 GB of RAM or more since 3.3.4, off below; `=0` / `=1` force it.
#[inline]
fn pager_warm_pool_enabled() -> bool {
    // Tests never follow this PC's installed RAM (the pool is on by itself from 24 GB since 3.3.4): off unless a test
    // forces it, as before.
    #[cfg(test)]
    {
        tests::FORCE_WARM_POOL.get().unwrap_or(false)
    }
    #[cfg(not(test))]
    {
        init_pager_warm_pool()
    }
}

/// Maximum committed bytes retained in the per-order warm LIFO pool under healthy commit headroom.
const WARM_CAP_NORMAL: u64 = 512 << 20;
/// Reduced warm pool cap when system commit headroom drops below [`HEADROOM_LOW`].
const WARM_CAP_LOW: u64 = 128 << 20;
/// Warm buffer floor when live system commit headroom is between [`HEADROOM_CRITICAL`] and
/// [`HEADROOM_TIGHT`], avoiding `VirtualAlloc`/`VirtualFree` churn during steady play.
const WARM_CAP_TIGHT: u64 = 64 << 20;
/// Warm pool cap when system commit headroom drops below [`HEADROOM_CRITICAL`].
const WARM_CAP_CRITICAL: u64 = 0;
const HEADROOM_LOW: u64 = 6 << 30;
const HEADROOM_TIGHT: u64 = 3 << 30;
const HEADROOM_CRITICAL: u64 = 1536 << 20;
const HEADROOM_REFRESH: Duration = Duration::from_millis(250);

static ARENA_GEN: AtomicU64 = AtomicU64::new(0);
static ARENA_LIFECYCLE: Mutex<()> = Mutex::new(());
static ACTIVE_DECOMMITS: AtomicUsize = AtomicUsize::new(0);
static DECOMMIT_WAIT: Mutex<()> = Mutex::new(());
static DECOMMIT_CV: Condvar = Condvar::new();
static WARM_CAP_CACHE: Mutex<Option<WarmCapCache>> = Mutex::new(None);
static LAST_WARM_CAP: AtomicU64 = AtomicU64::new(WARM_CAP_NORMAL);
const MAX_RECLAIM_RETRIES: usize = 2;

const SMALL_PAGE: usize = 4096;

const PAGE_COMMITTED: u8 = 0;
const PAGE_DECOMMITTING: u8 = 1;
const PAGE_DECOMMITTED: u8 = 2;
const PAGE_RECOMMITTING: u8 = 3;
const PAGE_FREEING: u8 = 4;

/// Per-page atomic state word abstracted so `loom` can model the exact
/// `decommit` / `recommit` / `VEH fault` protocol alongside `AtomicU8`.
trait PageStateWord {
    fn new(v: u8) -> Self;
    fn load_acquire(&self) -> u8;
    fn compare_exchange_acqrel(&self, current: u8, new: u8) -> Result<u8, u8>;
    fn store_release(&self, v: u8);
}

impl PageStateWord for AtomicU8 {
    fn new(v: u8) -> Self {
        AtomicU8::new(v)
    }

    fn load_acquire(&self) -> u8 {
        // Acquire: pairs with Release stores/CAS in decommit/recommit transitions.
        self.load(Ordering::Acquire)
    }

    fn compare_exchange_acqrel(&self, current: u8, new: u8) -> Result<u8, u8> {
        // AcqRel/Acquire: serializes state ownership transitions per 4 KiB page.
        self.compare_exchange(current, new, Ordering::AcqRel, Ordering::Acquire)
    }

    fn store_release(&self, v: u8) {
        // Release: publishes finished VirtualFree/VirtualAlloc transition to waiters.
        self.store(v, Ordering::Release);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FaultAction {
    NotOurs,
    Handled,
}

/// A recommit of a placed page that Windows refused: the page's first byte
/// and the Win32 error of the last try.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CommitRefused {
    at: usize,
    os_error: i32,
}

/// How a wait for a page that another thread holds in a transition
/// (`PAGE_DECOMMITTING`, `PAGE_RECOMMITTING`, `PAGE_FREEING`) passes one look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitPause {
    /// A spin-loop hint: the holder runs on another processor.
    Spin,
    /// The processor goes to another thread ready on it, of any priority.
    Yield,
    /// The thread sleeps for a millisecond, so the processor goes to any
    /// thread, also one the yield cannot reach.
    Sleep,
}

/// Spins of a page wait before its first yield. The holders' work between
/// two states is one `VirtualAlloc` of a page, one `VirtualFree` of a run, or
/// a free's state change, so a holder that runs on another processor is
/// usually done within them.
const WAIT_SPINS: u32 = 64;
/// Yields of a page wait before it sleeps. A yield hands the processor to
/// the holder when the holder is ready on it: a waiter bound to the holder's
/// core at a higher priority would otherwise keep it from running (title
/// threads are bound to cores, `xiaohu_hle` placement).
const WAIT_YIELDS: u32 = 64;

/// The pause of a page wait's `look`-th look, counted from 0.
const fn pause_for(look: u32) -> WaitPause {
    if look < WAIT_SPINS {
        WaitPause::Spin
    } else if look < WAIT_SPINS + WAIT_YIELDS {
        WaitPause::Yield
    } else {
        WaitPause::Sleep
    }
}

/// One wait for one page another thread holds: its looks so far.
struct PageWait {
    looks: u32,
}

impl PageWait {
    const fn new() -> Self {
        Self { looks: 0 }
    }

    /// The pause of this look; the next look's comes after it.
    fn next(&mut self) -> WaitPause {
        let pause = pause_for(self.looks);
        self.looks = self.looks.saturating_add(1);
        pause
    }
}

/// Passes one look of a page wait as `pause` says. Safe in the vectored
/// handler: no lock and no allocation, a spin hint or a single system call.
fn os_pause(pause: WaitPause) {
    match pause {
        WaitPause::Spin => std::hint::spin_loop(),
        // `SwitchToThread`.
        WaitPause::Yield => std::thread::yield_now(),
        // SAFETY: `Sleep` takes a plain duration and touches no memory of ours.
        WaitPause::Sleep => unsafe { windows_sys::Win32::System::Threading::Sleep(1) },
    }
}

/// Tries of a placed page's recommit that Windows refused at its commit
/// limit, after the first, each after a yield of the processor: a free on
/// another thread or in another process can give commit back meanwhile.
/// Another error does not pass with time and is not tried again.
const PLACED_COMMIT_RETRIES: usize = 3;

/// `attempt`, again after `wait` while it fails at the commit limit
/// (`code` reads an error's Win32 code), at most [`PLACED_COMMIT_RETRIES`]
/// times; its last result. Safe in the vectored handler when `attempt` and
/// `wait` are: no lock and no allocation of its own.
fn retry_at_commit_limit<T, E>(
    mut attempt: impl FnMut() -> Result<T, E>,
    code: impl Fn(&E) -> Option<i32>,
    mut wait: impl FnMut(),
) -> Result<T, E> {
    let mut result = attempt();
    for _ in 0..PLACED_COMMIT_RETRIES {
        match &result {
            Err(error) if xiaohu_core::commit::is_commitment_limit_code(code(error)) => {}
            _ => break,
        }
        wait();
        result = attempt();
    }
    result
}

/// Naps of 10 ms ([`crate::wcdemand::touch_nap`]) before a write of the
/// kernel's or of ours into decommitted pages, while Windows refuses their
/// commit at its limit. Few: such a write can fail, and is not a fault yet.
const PLACED_NAPS_AHEAD: u32 = 10;

/// Read when the fault handler is installed ([`placed_fault_wait`]); the
/// handler itself only looks.
static PLACED_FAULT_WAIT: OnceLock<bool> = OnceLock::new();
/// Placed pages the handler got only after naps, and their most naps.
static PLACED_WAITED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// How many of them the log was told of.
static PLACED_WAITED_SAID: AtomicU64 = AtomicU64::new(0);

/// `XIAOHU_PLACED_FAULT_WAIT` (alias `VICTORY_PLACED_FAULT_WAIT`), on by
/// default: a placed page touched at the commit limit is asked for again for
/// up to two seconds, in which Windows grows the page file or something gives
/// memory back, as in the other handlers of a touched page
/// ([`crate::wcdemand::commit_touched`]). `0`: a few yields only, and then the
/// crash.
fn placed_fault_wait() -> bool {
    *PLACED_FAULT_WAIT.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_PLACED_FAULT_WAIT", "VICTORY_PLACED_FAULT_WAIT").unwrap_or(true)
    })
}

/// One touched placed page: `ask`s for it until it is there or the refusal
/// stands, with naps (`nap`) in between if `wait`. The naps it took, or the
/// last error. `ask` claims the page and lets go of it again at a refusal, so
/// a free on another thread, which can be what gives the memory back, never
/// waits for a nap.
fn ask_for_placed(
    wait: bool,
    mut ask: impl FnMut() -> Result<(), i32>,
    nap: impl FnMut(),
) -> Result<u32, i32> {
    if wait {
        crate::wcdemand::commit_touched(ask, nap)
    } else {
        retry_at_commit_limit(&mut ask, |&code| Some(code), std::thread::yield_now).map(|()| 0)
    }
}

/// Counts in `waited` ([`PLACED_WAITED`]) a page that was there after `naps`.
/// One that another thread freed meanwhile was not given ([`FaultAction::NotOurs`]):
/// the fault goes on to the crash report, and the log must not say otherwise.
/// Safe in the vectored handler.
fn note_placed_wait(waited: &[AtomicU64; 2], naps: u32, action: FaultAction) {
    if naps != 0 && action == FaultAction::Handled {
        waited[0].fetch_add(1, Relaxed);
        waited[1].fetch_max(u64::from(naps), Relaxed);
    }
}

/// `first`, or `attempt` after a `nap` each, `naps` at most, while the last
/// result is the commit limit's refusal; the last result.
fn nap_at_commit_limit<T>(
    first: std::io::Result<T>,
    naps: u32,
    mut attempt: impl FnMut() -> std::io::Result<T>,
    mut nap: impl FnMut(),
) -> std::io::Result<T> {
    let mut result = first;
    for _ in 0..naps {
        match &result {
            Err(error) if xiaohu_core::commit::is_commitment_limit(error) => {}
            _ => break,
        }
        nap();
        result = attempt();
    }
    result
}

struct FreeClaim {
    first_page: usize,
    last_page: usize,
    prev_decommitted: Vec<bool>,
    decommitted_bytes: u64,
}

/// Tracks 4 KiB pages inside the streaming arena whose loaded-texture content
/// was decommitted via `VirtualFree(..., MEM_DECOMMIT)` after GPU upload.
struct PlacedDecommitMap<W: PageStateWord = AtomicU8> {
    base: usize,
    len: usize,
    states: Box<[W]>,
}

impl<W: PageStateWord> PlacedDecommitMap<W> {
    fn new(base: usize, len: usize) -> Self {
        let pages = len / SMALL_PAGE;
        let states = (0..pages).map(|_| W::new(PAGE_COMMITTED)).collect::<Vec<_>>().into_boxed_slice();
        Self { base, len, states }
    }

    #[inline]
    fn page_idx(&self, addr: usize) -> Option<usize> {
        let off = addr.checked_sub(self.base)?;
        if off >= self.len {
            return None;
        }
        Some(off / SMALL_PAGE)
    }

    fn covers(&self, start: usize, end: usize) -> bool {
        start >= self.base
            && end > start
            && end.checked_sub(self.base).is_some_and(|off| off <= self.len)
            && start % SMALL_PAGE == 0
            && end % SMALL_PAGE == 0
    }

    fn finish_decommit_run(&self, first_page: usize, last_page: usize, committed: bool) {
        let target = if committed { PAGE_COMMITTED } else { PAGE_DECOMMITTED };
        for p in first_page..last_page {
            self.states[p].store_release(target);
        }
    }

    /// Claims the committed pages of `[start, end)` (which [`Self::covers`])
    /// for a decommit: they stand at `PAGE_DECOMMITTING`, and whoever needs one
    /// waits, until [`Self::free_claimed`] has had them all. Runs of page
    /// indexes. `decommitted_now` counts them before the first is claimed: a
    /// free, a hand-out or a write that finds it 0 looks at no page.
    fn claim_for_decommit(&self, start: usize, end: usize, decommitted_now: &AtomicU64) -> Vec<(usize, usize)> {
        let first_page = (start - self.base) / SMALL_PAGE;
        let last_page = (end - self.base) / SMALL_PAGE;
        let asked = ((last_page - first_page) * SMALL_PAGE) as u64;
        // Release: publish pending decommit before VirtualFree so a concurrent VEH
        // fault sees `PLACED_DECOMMITTED_NOW > 0` and waits on `PAGE_DECOMMITTING`.
        decommitted_now.fetch_add(asked, Ordering::Release);
        let mut claimed = 0u64;
        let mut runs = Vec::new();
        let mut run_start: Option<usize> = None;
        for p in first_page..last_page {
            if self.states[p].compare_exchange_acqrel(PAGE_COMMITTED, PAGE_DECOMMITTING).is_ok() {
                claimed += SMALL_PAGE as u64;
                run_start.get_or_insert(p);
            } else if let Some(rs) = run_start.take() {
                runs.push((rs, p));
            }
        }
        if let Some(rs) = run_start {
            runs.push((rs, last_page));
        }
        if claimed < asked {
            decommitted_now.fetch_sub(asked - claimed, Ordering::Release);
        }
        runs
    }

    /// Gives one run of [`Self::claim_for_decommit`] back with `free_fn`, and
    /// lets go of its pages: the bytes given back, or the range that stays
    /// committed as `free_fn` refused it. That one may be someone else's at the
    /// return: whoever waited for its pages has them.
    fn free_claimed(
        &self,
        (rs, re): (usize, usize),
        decommitted_now: &AtomicU64,
        decommitted_ever: &AtomicU64,
        committed_counter: &AtomicU64,
        free_fn: &mut impl FnMut(usize, usize) -> bool,
    ) -> Result<u64, (usize, usize)> {
        let run_addr = self.base + rs * SMALL_PAGE;
        let run_len = (re - rs) * SMALL_PAGE;
        let run_u64 = run_len as u64;
        if free_fn(run_addr, run_len) {
            // Release: pairs with Acquire load in placed_page_fault fast-path. Before the page counts as given
            // back: a peer may commit it again at once, and `now` is 0 then.
            decommitted_ever.fetch_add(run_u64, Ordering::Release);
            self.finish_decommit_run(rs, re, false);
            committed_counter.fetch_sub(run_u64, Relaxed);
            Ok(run_u64)
        } else {
            // The pages first: while one is claimed the count must not be 0, or nobody looks at it.
            self.finish_decommit_run(rs, re, true);
            // Release: pairs with Acquire loads of the count.
            decommitted_now.fetch_sub(run_u64, Ordering::Release);
            Err((run_addr, run_addr + run_len))
        }
    }

    /// [`Self::claim_for_decommit`] and [`Self::free_claimed`] of one range.
    #[cfg(test)]
    fn decommit_range_with(
        &self,
        start: usize,
        end: usize,
        decommitted_now: &AtomicU64,
        decommitted_ever: &AtomicU64,
        committed_counter: &AtomicU64,
        mut free_fn: impl FnMut(usize, usize) -> bool,
    ) -> (u64, Vec<(usize, usize)>) {
        if !self.covers(start, end) {
            return (0, vec![(start, end)]);
        }
        let mut decommitted = 0u64;
        let mut fallback = Vec::new();
        for run in self.claim_for_decommit(start, end, decommitted_now) {
            match self.free_claimed(run, decommitted_now, decommitted_ever, committed_counter, &mut free_fn) {
                Ok(bytes) => decommitted += bytes,
                Err(range) => fallback.push(range),
            }
        }
        (decommitted, fallback)
    }

    fn clear_range(&self, start: usize, end: usize, mut pause: impl FnMut(WaitPause)) -> u64 {
        let clamped_start = start.max(self.base);
        let clamped_end = end.min(self.base.saturating_add(self.len));
        if clamped_start >= clamped_end {
            return 0;
        }
        let aligned_start = clamped_start & !(SMALL_PAGE - 1);
        let aligned_end = clamped_end.next_multiple_of(SMALL_PAGE).min(self.base.saturating_add(self.len));
        let first_page = (aligned_start - self.base) / SMALL_PAGE;
        let last_page = (aligned_end - self.base) / SMALL_PAGE;
        let mut cleared = 0u64;
        for p in first_page..last_page {
            let mut wait = PageWait::new();
            loop {
                match self.states[p].load_acquire() {
                    PAGE_COMMITTED | PAGE_FREEING => break,
                    PAGE_DECOMMITTING | PAGE_RECOMMITTING => pause(wait.next()),
                    PAGE_DECOMMITTED => {
                        if self.states[p].compare_exchange_acqrel(PAGE_DECOMMITTED, PAGE_COMMITTED).is_ok() {
                            cleared += SMALL_PAGE as u64;
                            break;
                        }
                    }
                    _ => break,
                }
            }
        }
        cleared
    }

    fn begin_free_range_with(&self, start: usize, end: usize, mut pause: impl FnMut(WaitPause)) -> Option<FreeClaim> {
        let clamped_start = start.max(self.base);
        let clamped_end = end.min(self.base.saturating_add(self.len));
        if clamped_start >= clamped_end {
            return None;
        }
        let aligned_start = clamped_start & !(SMALL_PAGE - 1);
        let aligned_end = clamped_end.next_multiple_of(SMALL_PAGE).min(self.base.saturating_add(self.len));
        let first_page = (aligned_start - self.base) / SMALL_PAGE;
        let last_page = (aligned_end - self.base) / SMALL_PAGE;
        if first_page >= last_page {
            return None;
        }
        let mut prev_decommitted = Vec::with_capacity(last_page - first_page);
        let mut decommitted_bytes = 0u64;
        for p in first_page..last_page {
            let mut wait = PageWait::new();
            loop {
                match self.states[p].load_acquire() {
                    PAGE_COMMITTED => {
                        if self.states[p]
                            .compare_exchange_acqrel(PAGE_COMMITTED, PAGE_FREEING)
                            .is_ok()
                        {
                            prev_decommitted.push(false);
                            break;
                        }
                    }
                    PAGE_DECOMMITTED => {
                        if self.states[p]
                            .compare_exchange_acqrel(PAGE_DECOMMITTED, PAGE_FREEING)
                            .is_ok()
                        {
                            prev_decommitted.push(true);
                            decommitted_bytes += SMALL_PAGE as u64;
                            break;
                        }
                    }
                    PAGE_DECOMMITTING | PAGE_RECOMMITTING | PAGE_FREEING => pause(wait.next()),
                    _ => {
                        prev_decommitted.push(false);
                        break;
                    }
                }
            }
        }
        Some(FreeClaim {
            first_page,
            last_page,
            prev_decommitted,
            decommitted_bytes,
        })
    }

    fn finish_free_range(&self, claim: FreeClaim, freed_ok: bool, decommitted_now: &AtomicU64) -> u64 {
        if freed_ok {
            for p in claim.first_page..claim.last_page {
                self.states[p].store_release(PAGE_COMMITTED);
            }
            if claim.decommitted_bytes > 0 {
                // Release: pairs with Acquire loads of PLACED_DECOMMITTED_NOW.
                decommitted_now.fetch_sub(claim.decommitted_bytes, Ordering::Release);
            }
            claim.decommitted_bytes
        } else {
            for (idx, p) in (claim.first_page..claim.last_page).enumerate() {
                let restore = if claim.prev_decommitted[idx] {
                    PAGE_DECOMMITTED
                } else {
                    PAGE_COMMITTED
                };
                self.states[p].store_release(restore);
            }
            0
        }
    }

    /// Whether every page that meets `[start, end)` is committed, with nobody
    /// at work on it.
    fn all_committed(&self, start: usize, end: usize) -> bool {
        let first = start.max(self.base) - self.base;
        let last = end.min(self.base.saturating_add(self.len)).saturating_sub(self.base);
        first >= last
            || self.states[first / SMALL_PAGE..last.div_ceil(SMALL_PAGE)]
                .iter()
                .all(|page| page.load_acquire() == PAGE_COMMITTED)
    }

    /// Recommits any decommitted 4 KiB pages overlapping `[start, end)` by
    /// coalescing contiguous `PAGE_DECOMMITTED` pages into single `VirtualAlloc` calls.
    fn recommit_range(&self, start: usize, end: usize, mut pause: impl FnMut(WaitPause)) -> Result<u64, std::io::Error> {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, PAGE_READWRITE, VirtualAlloc};
        let clamped_start = (start & !(SMALL_PAGE - 1)).max(self.base);
        let clamped_end = end
            .next_multiple_of(SMALL_PAGE)
            .min(self.base.saturating_add(self.len));
        if clamped_start >= clamped_end {
            return Ok(0);
        }
        let first_page = (clamped_start - self.base) / SMALL_PAGE;
        let last_page = (clamped_end - self.base) / SMALL_PAGE;
        let mut total_cleared = 0u64;
        let mut run_start: Option<usize> = None;

        let flush_run = |rs: usize, re: usize, cleared_acc: &mut u64| -> Result<(), std::io::Error> {
            let run_addr = self.base + rs * SMALL_PAGE;
            let run_len = (re - rs) * SMALL_PAGE;
            let run_u64 = run_len as u64;
            #[cfg(test)]
            if let Some(error) = tests::forced_commit_error() {
                self.finish_decommit_run(rs, re, false);
                return Err(error);
            }
            let started = std::time::Instant::now();
            // SAFETY: range lies inside the arena reservation owned by pager.
            let ptr = unsafe { VirtualAlloc(run_addr as *const _, run_len, MEM_COMMIT, PAGE_READWRITE) };
            let err = ptr.is_null().then(std::io::Error::last_os_error);
            add(SYSTEM_NS, started.elapsed().as_nanos() as u64);
            if let Some(e) = err {
                self.finish_decommit_run(rs, re, false);
                return Err(e);
            }
            // Release: publish `PAGE_COMMITTED` before decrementing `PLACED_DECOMMITTED_NOW`
            // so a concurrent fault fast-path never observes `NOW == 0` while `PAGE_RECOMMITTING`.
            self.finish_decommit_run(rs, re, true);
            PLACED_DECOMMITTED_NOW.fetch_sub(run_u64, Ordering::Release);
            PLACED_RECOMMITTED_ALLOC.fetch_add(run_u64, Relaxed);
            COMMITTED.fetch_add(run_u64, Relaxed);
            *cleared_acc += run_u64;
            Ok(())
        };

        for p in first_page..last_page {
            let mut claimed = false;
            let mut wait = PageWait::new();
            loop {
                match self.states[p].load_acquire() {
                    PAGE_COMMITTED | PAGE_FREEING => break,
                    PAGE_DECOMMITTING | PAGE_RECOMMITTING => pause(wait.next()),
                    PAGE_DECOMMITTED => {
                        if self.states[p].compare_exchange_acqrel(PAGE_DECOMMITTED, PAGE_RECOMMITTING).is_ok() {
                            claimed = true;
                            break;
                        }
                    }
                    _ => break,
                }
            }
            if claimed {
                if run_start.is_none() {
                    run_start = Some(p);
                }
            } else if let Some(rs) = run_start.take() {
                flush_run(rs, p, &mut total_cleared)?;
            }
        }
        if let Some(rs) = run_start.take() {
            flush_run(rs, last_page, &mut total_cleared)?;
        }
        Ok(total_cleared)
    }

    /// The fault at page `page_idx`: waits out another thread's transition
    /// of the page (`pause` passes each look, [`PageWait`]), recommits it if
    /// it is decommitted (`commit_fn`, its Win32 error when refused), and says
    /// whether the access may be retried. Refused: the page stays
    /// decommitted and the refusal comes back for the caller to count.
    fn fault_recommit_page_with(
        &self,
        page_idx: usize,
        mut commit_fn: impl FnMut(usize) -> Result<(), i32>,
        mut is_resident_fn: impl FnMut(usize) -> bool,
        mut pause: impl FnMut(WaitPause),
        mut on_committed: impl FnMut(),
    ) -> Result<FaultAction, CommitRefused> {
        let page_addr = self.base + page_idx * SMALL_PAGE;
        let mut waited = false;
        let mut wait = PageWait::new();
        loop {
            match self.states[page_idx].load_acquire() {
                PAGE_COMMITTED => {
                    return Ok(if waited || is_resident_fn(page_addr) {
                        FaultAction::Handled
                    } else {
                        FaultAction::NotOurs
                    });
                }
                PAGE_DECOMMITTING | PAGE_RECOMMITTING => {
                    waited = true;
                    pause(wait.next());
                }
                PAGE_DECOMMITTED => {
                    if self.states[page_idx]
                        .compare_exchange_acqrel(PAGE_DECOMMITTED, PAGE_RECOMMITTING)
                        .is_err()
                    {
                        waited = true;
                        pause(wait.next());
                        continue;
                    }
                    if let Err(os_error) = commit_fn(page_addr) {
                        self.states[page_idx].store_release(PAGE_DECOMMITTED);
                        return Err(CommitRefused { at: page_addr, os_error });
                    }
                    // Release: publish `PAGE_COMMITTED` before `on_committed()` decrements
                    // `PLACED_DECOMMITTED_NOW` so fast-path never skips active recommits.
                    self.states[page_idx].store_release(PAGE_COMMITTED);
                    on_committed();
                    return Ok(FaultAction::Handled);
                }
                PAGE_FREEING => {
                    // Allocator free owns this page; refuse to recommit into a freeing/reused block.
                    return Ok(FaultAction::NotOurs);
                }
                _ => return Ok(FaultAction::NotOurs),
            }
        }
    }
}

static PLACED_MAP: RwLock<Option<Arc<PlacedDecommitMap>>> = RwLock::new(None);
static PLACED_DECOMMITTED_NOW: AtomicU64 = AtomicU64::new(0);
static PLACED_DECOMMITTED_EVER: AtomicU64 = AtomicU64::new(0);
static PLACED_RECOMMITTED_ALLOC: AtomicU64 = AtomicU64::new(0);
static PLACED_DECOMMIT_FAULTS: AtomicU64 = AtomicU64::new(0);
static PLACED_INFO_SAID: AtomicBool = AtomicBool::new(false);
static PLACED_REFUSALS: PlacedRefusals = PlacedRefusals::new();
static PLACED_REFUSAL_SAID: AtomicBool = AtomicBool::new(false);

/// Recommits of placed pages that Windows refused, after their retries:
/// counted, and the first kept to be said. Written in the vectored handler.
struct PlacedRefusals {
    count: AtomicU64,
    first: Mutex<Option<CommitRefused>>,
}

impl PlacedRefusals {
    const fn new() -> Self {
        Self { count: AtomicU64::new(0), first: Mutex::new(None) }
    }

    /// Counts `refused`, and keeps it if it is the first; the refusals so
    /// far. Never waits: a writer that finds the lock taken only counts.
    fn note(&self, refused: CommitRefused) -> u64 {
        // `try_lock`: the vectored handler never waits. The lock is held only
        // for a copy, by code that touches no arena page, so the faulting
        // thread is never its holder.
        match self.first.try_lock() {
            Ok(mut first) => {
                first.get_or_insert(refused);
            }
            Err(std::sync::TryLockError::Poisoned(e)) => {
                e.into_inner().get_or_insert(refused);
            }
            Err(std::sync::TryLockError::WouldBlock) => {}
        }
        // Relaxed: a statistic; `first` is published by its lock.
        self.count.fetch_add(1, Relaxed).saturating_add(1)
    }

    fn count(&self) -> u64 {
        self.count.load(Relaxed)
    }

    /// The first refusal kept; `None` before any.
    fn first(&self) -> Option<CommitRefused> {
        *self.first.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A placed page's recommit of `len` bytes that Windows refused: counted
/// ([`PLACED_REFUSALS`]) and recorded for the crash report, which an access
/// the fault handler passes on ends in. Safe in the vectored handler: it
/// says nothing ([`say_placed_refusal`] does, outside it).
fn placed_commit_refused(refused: CommitRefused, len: usize) {
    PLACED_REFUSALS.note(refused);
    xiaohu_core::commit::record_failure(xiaohu_core::commit::Subsystem::Pager, refused.at, len, refused.os_error);
}

/// Says the first refused recommit of a placed page, once in the process.
/// Not in the vectored handler: it logs.
fn say_placed_refusal() {
    if PLACED_REFUSALS.count() == 0 || PLACED_REFUSAL_SAID.load(Relaxed) {
        return;
    }
    let Some(first) = PLACED_REFUSALS.first() else {
        return;
    };
    if PLACED_REFUSAL_SAID.swap(true, Relaxed) {
        return;
    }
    let at_limit = xiaohu_core::commit::is_commitment_limit_code(Some(first.os_error));
    let figures = xiaohu_core::commit::system_commit_mib();
    tracing::error!(
        at = format_args!("{:#x}", first.at),
        error = std::io::Error::from_raw_os_error(first.os_error).to_string(),
        committed_mib = figures.map(|f| f.committed_mib),
        limit_mib = figures.map(|f| f.limit_mib),
        "streamed memory: Windows refused to commit again a page of a loaded texture that was given back to the \
         system; the access that needed it fails, and a fault there ends the process{} (said once; the count is on \
         the placed-texture pages line)",
        if at_limit {
            ". Close other applications, free disk space on the page file drive, or increase the Windows paging \
             file size"
        } else {
            ""
        },
    );
}

fn placed_map_snapshot() -> Option<Arc<PlacedDecommitMap>> {
    PLACED_MAP.read().unwrap_or_else(|e| e.into_inner()).clone()
}

fn clear_placed_range(start: usize, end: usize) -> u64 {
    // Acquire: pairs with Release updates in decommit/recommit before inspecting states.
    if PLACED_DECOMMITTED_NOW.load(Ordering::Acquire) == 0 {
        return 0;
    }
    let Some(map) = placed_map_snapshot() else {
        return 0;
    };
    let cleared = map.clear_range(start, end, os_pause);
    if cleared > 0 {
        // Release: pairs with Acquire loads of PLACED_DECOMMITTED_NOW.
        PLACED_DECOMMITTED_NOW.fetch_sub(cleared, Ordering::Release);
    }
    cleared
}

fn recommit_placed_range(start: usize, end: usize) -> Result<u64, std::io::Error> {
    // Acquire: pairs with Release updates in decommit/recommit before inspecting states.
    if PLACED_DECOMMITTED_NOW.load(Ordering::Acquire) == 0 {
        return Ok(0);
    }
    let Some(map) = placed_map_snapshot() else {
        return Ok(0);
    };
    map.recommit_range(start, end, os_pause)
}

/// [`recommit_placed_range`] of `[at, at + len)`, or a note of it for the end
/// of the locks where any of it was given up. (Pages are claimed for giving up
/// under `STATE` alone, which the caller holds.)
fn recommit_or_later(at: usize, len: usize, later: &mut Later) -> Result<(), std::io::Error> {
    if !later.on {
        return recommit_placed_range(at, at + len).map(|_| ());
    }
    // Acquire: pairs with Release updates in decommit/recommit before inspecting states.
    if PLACED_DECOMMITTED_NOW.load(Ordering::Acquire) != 0
        && placed_map_snapshot().is_some_and(|map| !map.all_committed(at, at + len))
    {
        later.push(Make::Again { at, len });
    }
    Ok(())
}

fn begin_free_placed_range(start: usize, end: usize) -> Option<(Arc<PlacedDecommitMap>, FreeClaim)> {
    // Acquire: pairs with Release updates before inspecting per-page states.
    if PLACED_DECOMMITTED_NOW.load(Ordering::Acquire) == 0 {
        return None;
    }
    let map = placed_map_snapshot()?;
    let claim = map.begin_free_range_with(start, end, os_pause)?;
    Some((map, claim))
}

/// Ensures any placed-decommitted pages overlapping `[at, at + len)` are
/// recommitted before a kernel-mode or runtime write bypasses the VEH.
/// Refused at the commit limit it tries again ([`retry_at_commit_limit`], then
/// [`PLACED_NAPS_AHEAD`]); still refused, it is counted, recorded for the crash report and said once,
/// and the write meets the uncommitted page (a kernel write fails, a write
/// of ours faults into the handler, which tries again).
pub(crate) fn recommit_placed_range_for_write(at: usize, len: usize) {
    // Acquire: pairs with Release updates in decommit/recommit before inspecting states.
    if len == 0 || PLACED_DECOMMITTED_NOW.load(Ordering::Acquire) == 0 {
        return;
    }
    let end = at.saturating_add(len);
    // Each try resumes where the last stopped: runs it committed stay so.
    let result =
        retry_at_commit_limit(|| recommit_placed_range(at, end), std::io::Error::raw_os_error, std::thread::yield_now);
    let naps = if placed_fault_wait() { PLACED_NAPS_AHEAD } else { 0 };
    let result = nap_at_commit_limit(result, naps, || recommit_placed_range(at, end), crate::wcdemand::touch_nap);
    if let Err(error) = result {
        placed_commit_refused(CommitRefused { at, os_error: error.raw_os_error().unwrap_or(0) }, len);
        say_placed_refusal();
    }
}

fn install_placed_fault_handler() -> bool {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, GetLastError, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, PAGE_READWRITE, VirtualAlloc};

    // Audit: keep single-page (`SMALL_PAGE`) VEH recommit here. `PlacedDecommitMap` intentionally
    // carries only per-4 KiB atomic state without allocation/texture spans (taking `STATE` in
    // VEH can deadlock), so pre-committing neighbor `PAGE_DECOMMITTED` pages cannot tell whether
    // they belong to the faulting texture or an unrelated adjacent placed texture / small slot and
    // would waste scarce commit headroom, risk batch `ERROR_COMMITMENT_LIMIT` failures where 4 KiB
    // succeeds, and complicate the Loom-verified `PAGE_FREEING` / `PAGE_RECOMMITTING` protocol and
    // `watch::on_write` `PAGE_READONLY` handoff.
    unsafe extern "system" fn placed_page_fault(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: Windows passes valid exception/context pointers during VEH dispatch.
        unsafe {
            let r = &*(*info).ExceptionRecord;
            if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS || r.NumberParameters < 2 {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            let (what, at) = (r.ExceptionInformation[0], r.ExceptionInformation[1]);
            if what > 1 {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            let rip = (*(*info).ContextRecord).Rip as usize;
            if crate::safecopy::is_fault_rip(rip) {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            // Acquire: skip VEH lookup if no placed pages have ever been decommitted.
            // If `PLACED_DECOMMITTED_NOW == 0` but `EVER > 0`, a peer thread may have just
            // finished recommitting the page after we faulted, so check `VirtualQuery`.
            if PLACED_DECOMMITTED_NOW.load(Ordering::Acquire) == 0
                && PLACED_DECOMMITTED_EVER.load(Ordering::Acquire) == 0
            {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            let mut map_opt = None;
            for _ in 0..64 {
                match PLACED_MAP.try_read() {
                    Ok(g) => {
                        map_opt = g.clone();
                        break;
                    }
                    Err(std::sync::TryLockError::Poisoned(e)) => {
                        map_opt = e.into_inner().clone();
                        break;
                    }
                    Err(std::sync::TryLockError::WouldBlock) => std::hint::spin_loop(),
                }
            }
            let Some(map) = map_opt else {
                return EXCEPTION_CONTINUE_SEARCH;
            };
            let Some(page_idx) = map.page_idx(at) else {
                return EXCEPTION_CONTINUE_SEARCH;
            };
            let is_resident = |page_addr: usize| -> bool {
                use windows_sys::Win32::System::Memory::{
                    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
                    PAGE_READONLY, PAGE_READWRITE, VirtualQuery,
                };
                let mut mbi = std::mem::MaybeUninit::<MEMORY_BASIC_INFORMATION>::uninit();
                let sz = VirtualQuery(
                    page_addr as *const _,
                    mbi.as_mut_ptr(),
                    std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
                );
                if sz < std::mem::size_of::<MEMORY_BASIC_INFORMATION>() {
                    return false;
                }
                let mbi = mbi.assume_init();
                if mbi.State != MEM_COMMIT {
                    return false;
                }
                let prot = mbi.Protect & 0xFF;
                if what == 1 {
                    prot == PAGE_READWRITE || prot == PAGE_EXECUTE_READWRITE
                } else {
                    prot == PAGE_READWRITE
                        || prot == PAGE_READONLY
                        || prot == PAGE_EXECUTE_READWRITE
                        || prot == PAGE_EXECUTE_READ
                }
            };
            let commit = |page_addr: usize| {
                if VirtualAlloc(page_addr as *const _, SMALL_PAGE, MEM_COMMIT, PAGE_READWRITE).is_null() {
                    // A Win32 error code; `as` keeps its bits for the commit record.
                    Err(GetLastError() as i32)
                } else {
                    Ok(())
                }
            };
            // Refused at the commit limit: again, for a while
            // ([`ask_for_placed`]), with no lock and no page held and nothing
            // allocated; still refused, counted and recorded for the crash
            // report this fault, passed on, ends in. Each try looks at the
            // page anew: another thread can have had it committed, or freed.
            let mut action = FaultAction::NotOurs;
            let ask = || -> Result<(), i32> {
                action = map
                    .fault_recommit_page_with(page_idx, &commit, &is_resident, os_pause, || {
                        // Release: pairs with Acquire loads of PLACED_DECOMMITTED_NOW.
                        PLACED_DECOMMITTED_NOW.fetch_sub(SMALL_PAGE as u64, Ordering::Release);
                        PLACED_DECOMMIT_FAULTS.fetch_add(1, Relaxed);
                        COMMITTED.fetch_add(SMALL_PAGE as u64, Relaxed);
                    })
                    .map_err(|refused| refused.os_error)?;
                Ok(())
            };
            let wait = PLACED_FAULT_WAIT.get().copied().unwrap_or(true);
            match ask_for_placed(wait, ask, crate::wcdemand::touch_nap) {
                Ok(naps) => {
                    note_placed_wait(&PLACED_WAITED, naps, action);
                    match action {
                        FaultAction::Handled => EXCEPTION_CONTINUE_EXECUTION,
                        FaultAction::NotOurs => EXCEPTION_CONTINUE_SEARCH,
                    }
                }
                Err(os_error) => {
                    let page = map.base + page_idx * SMALL_PAGE;
                    placed_commit_refused(CommitRefused { at: page, os_error }, SMALL_PAGE);
                    EXCEPTION_CONTINUE_SEARCH
                }
            }
        }
    }

    static INSTALLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // Read here: the handler must not ask the environment.
    placed_fault_wait();
    // SAFETY: The callback has process lifetime and the Windows VEH ABI.
    *INSTALLED.get_or_init(|| unsafe {
        !AddVectoredExceptionHandler(1, Some(placed_page_fault)).is_null()
    })
}

/// Decommits 4 KiB pages inside the streaming arena that hold only loaded
/// texture bytes already uploaded to the GPU, returning `(decommitted_bytes,
/// fallback_ranges)` for ineligible ranges or when VEH registration fails. A
/// range the system does not take back stays committed and is in neither.
pub(crate) fn decommit_placed_pages(pages: &[(usize, usize)]) -> (u64, Vec<(usize, usize)>) {
    decommit_with_handler(pages, install_placed_fault_handler)
}

/// `XIAOHU_PLACED_FREE_UNLOCKED` (alias `VICTORY_PLACED_FREE_UNLOCKED`), off
/// until its run: Windows takes a placed texture's pages back with the allocator's
/// lock free ([`decommit_with`]). `0`: under it, as before the switch.
pub(crate) fn placed_free_unlocked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_PLACED_FREE_UNLOCKED", "VICTORY_PLACED_FREE_UNLOCKED").unwrap_or(false)
    })
}

fn decommit_with_handler(
    pages: &[(usize, usize)],
    install: impl FnOnce() -> bool,
) -> (u64, Vec<(usize, usize)>) {
    use windows_sys::Win32::System::Memory::{MEM_DECOMMIT, VirtualFree};
    decommit_with(pages, install, placed_free_unlocked(), |run_addr, run_len| {
        let started = std::time::Instant::now();
        // SAFETY: `[run_addr, run_addr + run_len)` belongs to live committed allocations
        // inside the arena with no in-flight storage writes, claimed for this call
        // (`decommit_with`); the VEH was installed before.
        let ok = unsafe { VirtualFree(run_addr as *mut _, run_len, MEM_DECOMMIT) } != 0;
        add(SYSTEM_NS, started.elapsed().as_nanos() as u64);
        ok
    })
}

/// [`decommit_placed_pages`] with the call that gives a run back (`free`). The
/// pages are chosen and claimed under `STATE`. With `unlocked` it is free while
/// they are given back: the claim keeps them, so a free or a hand-out of their
/// block, a fault and a write wait for the pages alone, and the arena stays
/// open for as long as the [`DecommitGuard`] lives, as in [`finish_decommits`].
/// Without it every hand-out and release, which hold the title's lock too, waits
/// for the system.
fn decommit_with(
    pages: &[(usize, usize)],
    install: impl FnOnce() -> bool,
    unlocked: bool,
    mut free: impl FnMut(usize, usize) -> bool,
) -> (u64, Vec<(usize, usize)>) {
    if pages.is_empty() {
        return (0, Vec::new());
    }
    if !install() {
        return (0, pages.to_vec());
    }
    let guard = state();
    let Some(st) = guard.as_ref() else {
        return (0, pages.to_vec());
    };
    let Some(map) = placed_map_snapshot() else {
        return (0, pages.to_vec());
    };

    let mut eligible: Vec<(usize, usize)> = Vec::with_capacity(pages.len());
    let mut fallback: Vec<(usize, usize)> = Vec::new();
    for &(a, b) in pages {
        if map.covers(a, b) && st.is_live_committed_range(a, b) && !st.written_bytes(a, b - a) {
            if let Some(last) = eligible.last_mut()
                && last.1 == a
            {
                last.1 = b;
            } else {
                eligible.push((a, b));
            }
        } else {
            fallback.push((a, b));
        }
    }

    // All of them before the lock goes: from then on only the claims keep a
    // block's free from giving its pages to someone else.
    let claimed: Vec<(usize, usize)> =
        eligible.iter().flat_map(|&(a, b)| map.claim_for_decommit(a, b, &PLACED_DECOMMITTED_NOW)).collect();
    let _open = DecommitGuard::acquire();
    let _held = if unlocked {
        drop(guard);
        None
    } else {
        Some(guard)
    };
    let mut decommitted = 0u64;
    for run in claimed {
        // A refused range stays as it is and is not named to the caller, who
        // would discard bytes that can be a new owner's by then.
        if let Ok(bytes) =
            map.free_claimed(run, &PLACED_DECOMMITTED_NOW, &PLACED_DECOMMITTED_EVER, &COMMITTED, &mut free)
        {
            decommitted += bytes;
        }
    }
    (decommitted, fallback)
}

#[cfg(test)]
fn placed_decommit_stats() -> (u64, u64, u64, u64) {
    (
        // Acquire: pairs with Release updates in decommit/recommit transitions.
        PLACED_DECOMMITTED_NOW.load(Ordering::Acquire),
        PLACED_DECOMMITTED_EVER.load(Relaxed),
        PLACED_RECOMMITTED_ALLOC.load(Relaxed),
        PLACED_DECOMMIT_FAULTS.load(Relaxed),
    )
}

#[cfg(test)]
const TEST_HEADROOM_LIVE: u64 = u64::MAX;
#[cfg(test)]
const TEST_HEADROOM_NONE: u64 = u64::MAX - 1;
#[cfg(test)]
static TEST_HEADROOM: AtomicU64 = AtomicU64::new(TEST_HEADROOM_LIVE);

#[derive(Clone, Copy)]
struct WarmCapCache {
    checked: std::time::Instant,
    cap: u64,
}

fn warm_cap_for_headroom(headroom: Option<u64>) -> u64 {
    match headroom {
        None => WARM_CAP_NORMAL,
        Some(h) if h < HEADROOM_CRITICAL => WARM_CAP_CRITICAL,
        Some(h) if h < HEADROOM_TIGHT => WARM_CAP_TIGHT,
        Some(h) if h < HEADROOM_LOW => WARM_CAP_LOW,
        Some(_) => WARM_CAP_NORMAL,
    }
}

#[cfg(windows)]
fn system_commit() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 || m.ullTotalPageFile == 0 {
        return None;
    }
    Some((
        m.ullTotalPageFile.saturating_sub(m.ullAvailPageFile),
        m.ullTotalPageFile,
    ))
}

#[cfg(not(windows))]
fn system_commit() -> Option<(u64, u64)> {
    None
}

fn read_commit_headroom() -> Option<u64> {
    #[cfg(test)]
    {
        let v = TEST_HEADROOM.load(Relaxed);
        if v == TEST_HEADROOM_NONE {
            return None;
        }
        if v != TEST_HEADROOM_LIVE {
            return Some(v);
        }
    }
    system_commit().map(|(used, limit)| limit.saturating_sub(used))
}

/// Samples the warm pool byte cap using a 250 ms cached system commit reading.
/// Must be called outside `STATE` and `Locked`.
fn cached_warm_cap() -> u64 {
    #[cfg(test)]
    if TEST_HEADROOM.load(Relaxed) != TEST_HEADROOM_LIVE {
        return warm_cap_for_headroom(read_commit_headroom());
    }
    let now = std::time::Instant::now();
    if let Ok(guard) = WARM_CAP_CACHE.try_lock() {
        if let Some(c) = *guard
            && now.saturating_duration_since(c.checked) < HEADROOM_REFRESH
        {
            return c.cap;
        }
        drop(guard);
        let mut cap = warm_cap_for_headroom(read_commit_headroom());
        if WARM_SMALL.load(Relaxed) {
            cap = cap.min(small_warm_cap(crate::host::available_physical_ram()));
        }
        LAST_WARM_CAP.store(cap, Relaxed);
        if let Ok(mut guard) = WARM_CAP_CACHE.try_lock() {
            *guard = Some(WarmCapCache { checked: now, cap });
        }
        return cap;
    }
    LAST_WARM_CAP.load(Relaxed)
}

/// What the pool keeps however long it lies unused, with
/// [`warm_idle_ms`]: as much as at a tight commit limit ([`WARM_CAP_TIGHT`]).
const WARM_IDLE_FLOOR: u64 = WARM_CAP_TIGHT;
/// Given back at one step of the thread that ages the pool, and the pause
/// after a step that gave something back: 16 MB a second, in pieces small
/// enough that no call holds up other threads' memory calls for long.
const WARM_IDLE_STEP: u64 = 4 << 20;
const WARM_IDLE_PAUSE: Duration = Duration::from_millis(250);
/// The pause while nothing is old enough.
const WARM_IDLE_REST: Duration = Duration::from_secs(2);
/// Bytes given back for their age since the start, and what the pool held
/// after the last step.
static WARM_AGED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Parses `XIAOHU_PAGER_WARM_IDLE_S` / `VICTORY_PAGER_WARM_IDLE_S`: seconds
/// after which an unused block of the warm pool goes back, `0`/off (also
/// unset) never, `1`/on 30.
fn parse_warm_idle_s(value: Option<&str>) -> Result<u64, String> {
    let Some(raw) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(0);
    };
    match raw.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Ok(0),
        "1" | "on" | "true" | "yes" => Ok(30),
        s => s.parse::<u64>().ok().filter(|s| (5..=600).contains(s)).ok_or_else(|| raw.to_owned()),
    }
}

/// The age in milliseconds, 0 for never. Read once, said once.
fn warm_idle_ms() -> u64 {
    static MS: OnceLock<u64> = OnceLock::new();
    *MS.get_or_init(|| {
        let said = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        let raw = said("XIAOHU_PAGER_WARM_IDLE_S").or_else(|| said("VICTORY_PAGER_WARM_IDLE_S"));
        let seconds = parse_warm_idle_s(raw.as_deref()).unwrap_or_else(|bad| {
            tracing::warn!(value = %bad, "streamed memory: XIAOHU_PAGER_WARM_IDLE_S takes 0, 1 or 5..=600 seconds; off");
            0
        });
        tracing::info!(
            seconds,
            "streamed memory: blocks of the warm pool unused for this long go back to the system \
             (XIAOHU_PAGER_WARM_IDLE_S; 0: only over the pool's ceiling)"
        );
        seconds.saturating_mul(1000)
    })
}

/// One step of the pool's ageing at `now_ms`: blocks unused for `idle_ms`
/// go back, the oldest first, at most [`WARM_IDLE_STEP`] of them and down to
/// [`WARM_IDLE_FLOOR`]. Whether any went. Takes the allocator's lock for the
/// choice only, never the title's; the system calls come after it.
fn age_warm_pool(now_ms: u64, idle_ms: u64, floor: u64) -> bool {
    let pending = {
        let mut g = state();
        let Some(st) = g.as_mut() else {
            return false;
        };
        let gone = st.warm.evict_idle(now_ms, idle_ms, floor, WARM_IDLE_STEP, &mut st.pending_decommits);
        WARM_AGED[0].fetch_add(gone, Relaxed);
        WARM_AGED[1].store(st.warm.bytes(), Relaxed);
        if gone == 0 {
            return false;
        }
        st.take_pending()
    };
    finish_decommits(pending);
    true
}

fn warm_ageing_loop() {
    loop {
        let gave = age_warm_pool(crate::host::now_ms(), warm_idle_ms(), WARM_IDLE_FLOOR);
        std::thread::sleep(if gave { WARM_IDLE_PAUSE } else { WARM_IDLE_REST });
    }
}

/// Starts the thread that ages the warm pool, where both are on. Once.
fn start_warm_ageing() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    if !pager_warm_pool_enabled() || warm_idle_ms() == 0 {
        return;
    }
    ONCE.call_once(|| {
        let made = std::thread::Builder::new().name("xiaohu-pager-age".to_owned()).spawn(warm_ageing_loop);
        if let Err(error) = made {
            tracing::warn!(%error, "streamed memory: the warm pool's ageing thread could not be started; its blocks stay");
        }
    });
}

/// For the once-a-minute lines, from counters only; `None` where the pool
/// does not age.
pub(crate) fn warm_age_line() -> Option<String> {
    if !pager_warm_pool_enabled() || warm_idle_ms() == 0 {
        return None;
    }
    let mb = |b: u64| b >> 20;
    Some(format!(
        "  streamed arena committed {} MB; its freed blocks kept warm {} MB, {} MB given back so far after {} s unused \
         (XIAOHU_PAGER_WARM_IDLE_S)",
        mb(COMMITTED.load(Relaxed)),
        mb(WARM_AGED[1].load(Relaxed)),
        mb(WARM_AGED[0].load(Relaxed)),
        warm_idle_ms() / 1000,
    ))
}

const WARM_NONE: u32 = u32::MAX;

#[derive(Clone, Copy, Debug)]
struct WarmNode {
    page: u32,
    order: u8,
    committed: u32,
    /// `crate::host::now_ms` when it came into the pool.
    since_ms: u64,
    age_prev: u32,
    age_next: u32,
    ord_prev: u32,
    ord_next: u32,
    exact_prev: u32,
    exact_next: u32,
}

#[derive(Clone, Copy, Debug)]
struct PendingDecommit {
    page: u32,
    order: Option<usize>,
    committed: u32,
}

struct DecommitGuard;

impl DecommitGuard {
    fn acquire() -> Self {
        ACTIVE_DECOMMITS.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for DecommitGuard {
    fn drop(&mut self) {
        if ACTIVE_DECOMMITS.fetch_sub(1, Ordering::AcqRel) == 1 {
            let _guard = DECOMMIT_WAIT.lock().unwrap_or_else(|e| e.into_inner());
            DECOMMIT_CV.notify_all();
        }
    }
}

fn wait_pending_decommits() {
    if ACTIVE_DECOMMITS.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut guard = DECOMMIT_WAIT.lock().unwrap_or_else(|e| e.into_inner());
    while ACTIVE_DECOMMITS.load(Ordering::Acquire) != 0 {
        guard = DECOMMIT_CV.wait(guard).unwrap_or_else(|e| e.into_inner());
    }
}

struct PendingBatch {
    base: usize,
    arena_gen: u64,
    single_reservation: bool,
    items: Vec<PendingDecommit>,
    _guard: DecommitGuard,
}

/// Per-order LIFO pool of committed-but-unused arena blocks with O(1) exact `(order, committed)`
/// lookup and O(1) global oldest eviction.
struct WarmPool {
    nodes: Vec<WarmNode>,
    free_indices: Vec<u32>,
    age_head: u32,
    age_tail: u32,
    by_order: [u32; MAX_ORDER + 1],
    by_exact: HashMap<(u8, u32), u32>,
    bytes: u64,
    len: usize,
}

impl WarmPool {
    fn new() -> Self {
        Self {
            nodes: Vec::new(),
            free_indices: Vec::new(),
            age_head: WARM_NONE,
            age_tail: WARM_NONE,
            by_order: [WARM_NONE; MAX_ORDER + 1],
            by_exact: HashMap::new(),
            bytes: 0,
            len: 0,
        }
    }

    fn bytes(&self) -> u64 {
        self.bytes
    }

    fn is_empty(&self) -> bool {
        self.len == 0
    }

    fn push(&mut self, page: u32, order: usize, committed: u32) -> bool {
        let Some(order_u8) = u8::try_from(order).ok().filter(|_| order <= MAX_ORDER) else {
            return false;
        };
        if committed == 0 || committed > (1u32 << order) {
            return false;
        }
        let reused = self.free_indices.pop();
        let idx = match reused {
            Some(idx) => idx,
            None => {
                let Some(idx) =
                    u32::try_from(self.nodes.len()).ok().filter(|&i| i != WARM_NONE)
                else {
                    return false;
                };
                idx
            }
        };

        let age_prev = self.age_tail;
        if age_prev != WARM_NONE {
            self.nodes[age_prev as usize].age_next = idx;
        } else {
            self.age_head = idx;
        }
        self.age_tail = idx;

        let ord_prev = self.by_order[order];
        if ord_prev != WARM_NONE {
            self.nodes[ord_prev as usize].ord_next = idx;
        }
        self.by_order[order] = idx;

        let exact_prev = if order > 0 {
            let prev = self.by_exact.insert((order_u8, committed), idx).unwrap_or(WARM_NONE);
            if prev != WARM_NONE {
                self.nodes[prev as usize].exact_next = idx;
            }
            prev
        } else {
            WARM_NONE
        };

        let node = WarmNode {
            page,
            order: order_u8,
            committed,
            since_ms: crate::host::now_ms(),
            age_prev,
            age_next: WARM_NONE,
            ord_prev,
            ord_next: WARM_NONE,
            exact_prev,
            exact_next: WARM_NONE,
        };
        if reused.is_some() {
            self.nodes[idx as usize] = node;
        } else {
            self.nodes.push(node);
        }

        let block_bytes = u64::from(committed).saturating_mul(PAGE as u64);
        self.bytes = self.bytes.saturating_add(block_bytes);
        self.len += 1;
        true
    }

    fn unlink(&mut self, idx: u32) -> (u32, usize, u32) {
        let node = self.nodes[idx as usize];
        let order = usize::from(node.order);

        if node.age_prev != WARM_NONE {
            self.nodes[node.age_prev as usize].age_next = node.age_next;
        } else {
            self.age_head = node.age_next;
        }
        if node.age_next != WARM_NONE {
            self.nodes[node.age_next as usize].age_prev = node.age_prev;
        } else {
            self.age_tail = node.age_prev;
        }

        if node.ord_prev != WARM_NONE {
            self.nodes[node.ord_prev as usize].ord_next = node.ord_next;
        }
        if node.ord_next != WARM_NONE {
            self.nodes[node.ord_next as usize].ord_prev = node.ord_prev;
        } else {
            self.by_order[order] = node.ord_prev;
        }

        if node.order > 0 {
            if node.exact_prev != WARM_NONE {
                self.nodes[node.exact_prev as usize].exact_next = node.exact_next;
            }
            if node.exact_next != WARM_NONE {
                self.nodes[node.exact_next as usize].exact_prev = node.exact_prev;
            } else if node.exact_prev != WARM_NONE {
                if let Some(tail) = self.by_exact.get_mut(&(node.order, node.committed)) {
                    *tail = node.exact_prev;
                }
            } else {
                self.by_exact.remove(&(node.order, node.committed));
            }
        }

        let slot = &mut self.nodes[idx as usize];
        slot.age_prev = WARM_NONE;
        slot.age_next = WARM_NONE;
        slot.ord_prev = WARM_NONE;
        slot.ord_next = WARM_NONE;
        slot.exact_prev = WARM_NONE;
        slot.exact_next = WARM_NONE;
        self.free_indices.push(idx);
        self.len -= 1;
        let bytes = u64::from(node.committed).saturating_mul(PAGE as u64);
        self.bytes = self.bytes.saturating_sub(bytes);
        (node.page, order, node.committed)
    }

    /// Pops the newest exact `(order, needed_committed)` warm block in O(1), or falls back to
    /// the newest warm block in `order` when no exact match is present.
    fn pop_for(&mut self, order: usize, needed_committed: u32) -> Option<(u32, u32)> {
        let top = *self.by_order.get(order)?;
        if top == WARM_NONE {
            return None;
        }
        let chosen = if self.nodes[top as usize].committed == needed_committed {
            top
        } else if order > 0 {
            self.by_exact
                .get(&(order as u8, needed_committed))
                .copied()
                .unwrap_or(top)
        } else {
            top
        };
        let (page, _, committed) = self.unlink(chosen);
        Some((page, committed))
    }

    fn evict_oldest(&mut self, pending: &mut Vec<PendingDecommit>) -> bool {
        if self.age_head == WARM_NONE {
            return false;
        }
        let (page, order, committed) = self.unlink(self.age_head);
        pending.push(PendingDecommit {
            page,
            order: Some(order),
            committed,
        });
        add(WARM_EVICTED, 1);
        WARM_EVICTED_TOTAL.fetch_add(1, Relaxed);
        true
    }

    /// Evicts blocks that came in `idle_ms` ago or earlier, the oldest first
    /// (the age list is in the order they came), while the pool holds more
    /// than `floor` and the bytes evicted stay within `most` (one block at
    /// least). The bytes evicted.
    fn evict_idle(
        &mut self,
        now_ms: u64,
        idle_ms: u64,
        floor: u64,
        most: u64,
        pending: &mut Vec<PendingDecommit>,
    ) -> u64 {
        let mut gone = 0u64;
        while self.age_head != WARM_NONE {
            let oldest = self.nodes[self.age_head as usize];
            let bytes = u64::from(oldest.committed).saturating_mul(PAGE as u64);
            if now_ms.saturating_sub(oldest.since_ms) < idle_ms
                || self.bytes.saturating_sub(bytes) < floor
                || (gone > 0 && gone.saturating_add(bytes) > most)
            {
                break;
            }
            self.evict_oldest(pending);
            gone = gone.saturating_add(bytes);
        }
        gone
    }

    fn evict_over(&mut self, cap: u64, pending: &mut Vec<PendingDecommit>) {
        while self.bytes > cap {
            if !self.evict_oldest(pending) {
                break;
            }
        }
    }

    fn drain_all(&mut self, pending: &mut Vec<PendingDecommit>) -> u64 {
        let mut drained = 0u64;
        let mut cur = self.age_head;
        while cur != WARM_NONE {
            let node = self.nodes[cur as usize];
            pending.push(PendingDecommit {
                page: node.page,
                order: Some(usize::from(node.order)),
                committed: node.committed,
            });
            drained += 1;
            cur = node.age_next;
        }
        self.nodes.clear();
        self.free_indices.clear();
        self.age_head = WARM_NONE;
        self.age_tail = WARM_NONE;
        self.by_order.fill(WARM_NONE);
        self.by_exact.clear();
        self.bytes = 0;
        self.len = 0;
        drained
    }

    #[cfg(test)]
    fn assert_invariants(&self) {
        assert_eq!(self.len + self.free_indices.len(), self.nodes.len());
        let mut is_free = vec![false; self.nodes.len()];
        for &idx in &self.free_indices {
            let i = idx as usize;
            assert!(i < self.nodes.len(), "free index {idx} out of bounds");
            assert!(!is_free[i], "duplicate free index {idx}");
            is_free[i] = true;
            let n = self.nodes[i];
            assert_eq!(n.age_prev, WARM_NONE);
            assert_eq!(n.age_next, WARM_NONE);
            assert_eq!(n.ord_prev, WARM_NONE);
            assert_eq!(n.ord_next, WARM_NONE);
            assert_eq!(n.exact_prev, WARM_NONE);
            assert_eq!(n.exact_next, WARM_NONE);
        }

        let mut age_rank = vec![usize::MAX; self.nodes.len()];
        let mut age_order = Vec::with_capacity(self.len);
        let mut sum_bytes = 0u64;
        if self.len == 0 {
            assert_eq!(self.age_head, WARM_NONE);
            assert_eq!(self.age_tail, WARM_NONE);
            assert_eq!(self.bytes, 0);
        } else {
            assert_ne!(self.age_head, WARM_NONE);
            assert_ne!(self.age_tail, WARM_NONE);
            let mut cur = self.age_head;
            let mut prev = WARM_NONE;
            while cur != WARM_NONE {
                assert!(age_order.len() < self.nodes.len(), "cycle in age list");
                let i = cur as usize;
                assert!(!is_free[i], "freed node {cur} in age list");
                assert_eq!(age_rank[i], usize::MAX, "duplicate node {cur} in age list");
                let n = self.nodes[i];
                assert_eq!(n.age_prev, prev);
                assert!(usize::from(n.order) <= MAX_ORDER);
                assert!(n.committed > 0 && n.committed <= (1u32 << n.order));
                if n.order == 0 {
                    assert_eq!(n.exact_prev, WARM_NONE);
                    assert_eq!(n.exact_next, WARM_NONE);
                }
                age_rank[i] = age_order.len();
                age_order.push(cur);
                sum_bytes += u64::from(n.committed) * PAGE as u64;
                prev = cur;
                cur = n.age_next;
            }
            assert_eq!(prev, self.age_tail);
        }
        assert_eq!(age_order.len(), self.len);
        assert_eq!(sum_bytes, self.bytes);

        let mut back_cur = self.age_tail;
        for &expected in age_order.iter().rev() {
            assert_eq!(back_cur, expected);
            back_cur = self.nodes[back_cur as usize].age_prev;
        }
        assert_eq!(back_cur, WARM_NONE);

        let mut visited_ord = vec![false; self.nodes.len()];
        let mut ord_count = 0usize;
        for (order, &tail) in self.by_order.iter().enumerate() {
            if tail == WARM_NONE {
                continue;
            }
            assert_eq!(self.nodes[tail as usize].ord_next, WARM_NONE);
            let mut rev_nodes = Vec::new();
            let mut cur = tail;
            let mut next = WARM_NONE;
            while cur != WARM_NONE {
                assert!(rev_nodes.len() < self.nodes.len(), "cycle in ord list {order}");
                let i = cur as usize;
                assert!(!is_free[i]);
                assert!(!visited_ord[i]);
                visited_ord[i] = true;
                let n = self.nodes[i];
                assert_eq!(usize::from(n.order), order);
                assert_eq!(n.ord_next, next);
                rev_nodes.push(cur);
                next = cur;
                cur = n.ord_prev;
            }
            let mut prev_rank = None;
            let mut fwd_cur = *rev_nodes.last().unwrap();
            for &expected in rev_nodes.iter().rev() {
                assert_eq!(fwd_cur, expected);
                let rank = age_rank[fwd_cur as usize];
                if let Some(pr) = prev_rank {
                    assert!(pr < rank, "ord list {order} out of LIFO/age order");
                }
                prev_rank = Some(rank);
                fwd_cur = self.nodes[fwd_cur as usize].ord_next;
            }
            assert_eq!(fwd_cur, WARM_NONE);
            ord_count += rev_nodes.len();
        }
        assert_eq!(ord_count, self.len);

        let mut expected_exact: HashMap<(u8, u32), usize> = HashMap::new();
        for (i, n) in self.nodes.iter().enumerate() {
            if !is_free[i] && n.order > 0 {
                *expected_exact.entry((n.order, n.committed)).or_insert(0) += 1;
            }
        }
        assert_eq!(self.by_exact.len(), expected_exact.len());
        let mut visited_exact = vec![false; self.nodes.len()];
        for (&(k_order, k_committed), &tail) in &self.by_exact {
            assert!(k_order > 0 && usize::from(k_order) <= MAX_ORDER);
            assert_ne!(tail, WARM_NONE);
            assert_eq!(self.nodes[tail as usize].exact_next, WARM_NONE);
            let mut rev_nodes = Vec::new();
            let mut cur = tail;
            let mut next = WARM_NONE;
            while cur != WARM_NONE {
                assert!(rev_nodes.len() < self.nodes.len(), "cycle in exact list");
                let i = cur as usize;
                assert!(!is_free[i]);
                assert!(!visited_exact[i]);
                visited_exact[i] = true;
                let n = self.nodes[i];
                assert_eq!(n.order, k_order);
                assert_eq!(n.committed, k_committed);
                assert_eq!(n.exact_next, next);
                rev_nodes.push(cur);
                next = cur;
                cur = n.exact_prev;
            }
            let mut prev_rank = None;
            let mut fwd_cur = *rev_nodes.last().unwrap();
            for &expected in rev_nodes.iter().rev() {
                assert_eq!(fwd_cur, expected);
                let rank = age_rank[fwd_cur as usize];
                if let Some(pr) = prev_rank {
                    assert!(pr < rank, "exact list out of LIFO/age order");
                }
                prev_rank = Some(rank);
                fwd_cur = self.nodes[fwd_cur as usize].exact_next;
            }
            assert_eq!(fwd_cur, WARM_NONE);
            assert_eq!(expected_exact.get(&(k_order, k_committed)), Some(&rev_nodes.len()));
        }
        for (i, n) in self.nodes.iter().enumerate() {
            assert_eq!(visited_exact[i], !is_free[i] && n.order > 0);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DecommitRun {
    page: u32,
    pages: u32,
}

struct RunAccumulator {
    runs: Vec<DecommitRun>,
    cur_run: Option<DecommitRun>,
    cur_res: Option<usize>,
}

impl RunAccumulator {
    fn with_capacity(cap: usize) -> Self {
        Self {
            runs: Vec::with_capacity(cap),
            cur_run: None,
            cur_res: None,
        }
    }

    /// Appends `[page, page + pages)` and coalesces it with the active run when
    /// both belong to the same known reservation (`res = Some(...)`), are exact
    /// page-neighbors, and their merged byte length fits in `usize`.
    fn push_contiguous(&mut self, page: u32, pages: u32, res: Option<usize>) {
        if pages == 0 {
            return;
        }
        if let Some(prev) = self.cur_run {
            let same_res = matches!((self.cur_res, res), (Some(a), Some(b)) if a == b);
            if same_res
                && prev.page.checked_add(prev.pages) == Some(page)
                && prev
                    .pages
                    .checked_add(pages)
                    .and_then(|p| (p as usize).checked_mul(PAGE))
                    .is_some()
            {
                self.cur_run = Some(DecommitRun {
                    page: prev.page,
                    pages: prev.pages + pages,
                });
                return;
            }
            self.runs.push(prev);
        }
        self.cur_run = Some(DecommitRun { page, pages });
        self.cur_res = res;
    }

    fn finish(mut self) -> Vec<DecommitRun> {
        if let Some(last) = self.cur_run {
            self.runs.push(last);
        }
        self.runs
    }
}

fn query_region(
    addr: usize,
) -> Option<windows_sys::Win32::System::Memory::MEMORY_BASIC_INFORMATION> {
    use windows_sys::Win32::System::Memory::{MEM_FREE, MEMORY_BASIC_INFORMATION, VirtualQuery};
    let mut mbi = std::mem::MaybeUninit::<MEMORY_BASIC_INFORMATION>::uninit();
    // SAFETY: `mbi` is writable for `size_of::<MEMORY_BASIC_INFORMATION>()`.
    let queried = unsafe {
        VirtualQuery(
            addr as *const _,
            mbi.as_mut_ptr(),
            std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
        )
    };
    if queried < std::mem::size_of::<MEMORY_BASIC_INFORMATION>() {
        return None;
    }
    // SAFETY: initialized by `VirtualQuery`.
    let mbi = unsafe { mbi.assume_init() };
    if mbi.State == MEM_FREE || mbi.AllocationBase.is_null() || mbi.RegionSize == 0 {
        return None;
    }
    Some(mbi)
}

fn reservation_span(addr: usize) -> Option<(usize, usize)> {
    query_region(addr).map(|mbi| {
        (
            mbi.AllocationBase as usize,
            (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize),
        )
    })
}

fn is_single_reservation(base: usize, arena_len: usize) -> bool {
    if arena_len == 0 {
        return false;
    }
    let Some(end) = base.checked_add(arena_len) else {
        return false;
    };
    let mut expected: Option<usize> = None;
    let mut cursor = base;
    while cursor < end {
        let Some((alloc_base, next)) = reservation_span(cursor) else {
            return false;
        };
        if *expected.get_or_insert(alloc_base) != alloc_base || next <= cursor {
            return false;
        }
        cursor = next;
    }
    true
}

/// Sorts queued decommits by arena page and merges adjacent contiguous
/// ranges belonging to the same `MEM_RESERVE` allocation so
/// `VirtualFree(..., MEM_DECOMMIT)` never crosses a reservation boundary.
///
/// When `single_reservation` is `true`, the arena is proven to span a single
/// `MEM_RESERVE`, so zero `VirtualQuery` calls are made. When `false`, every
/// item's `[page, page + committed)` range is split across `AllocationBase`
/// boundaries before adjacent compatible slices are coalesced.
fn coalesce_decommits_with(
    base: usize,
    items: &mut [PendingDecommit],
    single_reservation: bool,
    mut region_of: impl FnMut(usize) -> Option<(usize, usize)>,
) -> Vec<DecommitRun> {
    if items.is_empty() || (items.len() == 1 && items[0].committed == 0) {
        return Vec::new();
    }
    if items.len() > 1 {
        items.sort_unstable_by_key(|item| item.page);
    }
    let mut acc = RunAccumulator::with_capacity(items.len());
    if single_reservation {
        for &item in items.iter() {
            acc.push_contiguous(item.page, item.committed, Some(base));
        }
        return acc.finish();
    }

    let addr_of = |page: u32| {
        (page as usize)
            .checked_mul(PAGE)
            .and_then(|off| base.checked_add(off))
    };
    for &item in items.iter() {
        if item.committed == 0 {
            continue;
        }
        let Some(end_page) = item.page.checked_add(item.committed) else {
            acc.push_contiguous(item.page, item.committed, None);
            continue;
        };
        let Some(item_end_addr) = addr_of(end_page) else {
            acc.push_contiguous(item.page, item.committed, None);
            continue;
        };
        let mut cursor_page = item.page;
        while cursor_page < end_page {
            let Some(cursor_addr) = addr_of(cursor_page) else {
                acc.push_contiguous(cursor_page, 1, None);
                cursor_page += 1;
                continue;
            };
            let Some((alloc_base, mut region_end)) = region_of(cursor_addr) else {
                acc.push_contiguous(cursor_page, 1, None);
                cursor_page += 1;
                continue;
            };
            if region_end <= cursor_addr {
                acc.push_contiguous(cursor_page, 1, None);
                cursor_page += 1;
                continue;
            }
            while region_end < item_end_addr {
                let Some((next_base, next_end)) = region_of(region_end) else {
                    break;
                };
                if next_base != alloc_base || next_end <= region_end {
                    break;
                }
                region_end = next_end;
            }
            let covered_bytes = region_end.min(item_end_addr).saturating_sub(cursor_addr);
            let same_res_pages = u32::try_from(covered_bytes / PAGE).unwrap_or(u32::MAX);
            if same_res_pages == 0 {
                acc.push_contiguous(cursor_page, 1, None);
                cursor_page += 1;
            } else {
                let chunk = same_res_pages.min(end_page - cursor_page);
                acc.push_contiguous(cursor_page, chunk, Some(alloc_base));
                cursor_page += chunk;
            }
        }
    }
    acc.finish()
}

/// Decommits pending blocks outside both `STATE` and `Locked`, then briefly locks `STATE` to
/// return buddy-owned blocks if the same arena generation is still open. Keeping `_guard` alive
/// until all `VirtualFree` calls finish blocks `clear_arena`/`open` from reusing the range.
fn finish_decommits(batch: Option<PendingBatch>) {
    let Some(mut batch) = batch else {
        return;
    };
    if batch.items.is_empty() {
        return;
    }
    let runs = coalesce_decommits_with(
        batch.base,
        &mut batch.items,
        batch.single_reservation,
        reservation_span,
    );
    for run in runs {
        State::decommit_at(batch.base, run.page, run.pages, false);
    }
    if batch.items.iter().any(|item| item.order.is_some()) {
        let mut g = state();
        if let Some(st) = g
            .as_mut()
            .filter(|s| s.arena_gen == batch.arena_gen && s.base == batch.base)
        {
            for item in &batch.items {
                if let Some(order) = item.order {
                    st.buddy.give(item.page, order);
                }
            }
        }
    }
    drop(batch);
}

/// The front end replaced the pager's entry points; `title` is where the
/// title keeps its lock and counters, `in_flight` whether a storage read
/// still writes a range, `budget` the pool budget the launch asked for in
/// place of the title's ([`lower_budget`]). Call before the title runs.
pub fn install(title: Title, in_flight: fn(usize, usize) -> bool, budget: Option<u64>) {
    let _ = TITLE.set(title);
    let _ = IN_FLIGHT.set(in_flight);
    ASKED.store(budget.unwrap_or(0), Relaxed);
    let _ = stream_budget_floor_bytes();
    let _ = init_stream_budget_loan();
    let _ = init_refusal_park();
    start_warm_ageing();
    static RUN_LOOKUP: OnceLock<bool> = OnceLock::new();
    if crate::perf_flags::env_bool_default_off(&RUN_LOOKUP, "XIAOHU_PAGER_RUN_LOOKUP", "precompute pager slot runs") {
        RUN_LENGTHS.get_or_init(build_run_lengths);
    }
}

/// Automatic pool budget, or zero to keep the title's. The 10 GiB gate
/// uses dedicated memory on discrete cards. On UMA that can be just a
/// reservation, so use the WDDM local budget before --card-budget instead.
/// The process share uses the capped budget from the same sample.
///
/// The title's budgets are sized for a console's memory and
/// it asks the system nothing, so on an 8 GB card the unasked-for budget
/// streams past what the card can hold beside the title's other memory
/// and the layer's own heaps. The room is the process budget, capped by
/// the dedicated memory on a discrete card and the system budget on UMA.
/// A discrete card's share is that room less [`DISCRETE_REST`], which
/// leaves the title's other memory and the layer's heaps a fixed amount
/// rather than a part that shrinks with the card, so the share grows by
/// all the room a card has beyond that rest. On UMA the share is a third,
/// as the system's other memory comes out of the same budget.
///
/// The share is held at [`AUTO_FLOOR`] at least: on a 6 GB card (a process
/// budget of about 5.1 GB) the room less the rest is about 1.1 GB, and the
/// title cannot fit what it must show in that. It then retries the refused
/// loads without end, which burns the CPU, leaves roads, faces and lights
/// unloaded and ends in a crash. At the floor the card's use can pass its
/// budget by some hundreds of MB, which the system places in the PC's
/// memory. [`lower_budget`] still only ever lowers.
fn auto_stream_budget_for_adapter(
    figures: Option<crate::cardmem::Figures>,
    dedicated: u64,
    uma: Option<bool>,
) -> u64 {
    let (Some(figures), Some(uma)) = (figures, uma) else {
        return 0;
    };
    // A reported zero on UMA means exhaustion, even if the system budget
    // is also zero or above the gate. Missing telemetry was handled above.
    if uma && figures.budget == 0 {
        return AUTO_FLOOR;
    }
    let limit = if uma { figures.system } else { dedicated };
    if limit == 0 || limit >= crate::cardmem::SMALL_CARD {
        return 0;
    }
    let room = figures.budget.min(limit);
    let third = (room / 3) & !0xFFFF;
    // Keep the discrete policy. On UMA even a sub-page share needs the
    // floor, since returning zero would leave the entire title pool intact.
    if !uma && third == 0 {
        return 0;
    }
    let share = if uma {
        third
    } else {
        room.saturating_sub(DISCRETE_REST) & !0xFFFF
    };
    share.max(AUTO_FLOOR)
}

/// Size the launcher's 8 GB profile on the active adapter. Round down after
/// applying hard caps, even when one of them is below the configured floor.
fn stream_budget_8gb(physical: u64, local: Option<u64>, cap_mb: Option<u64>, floor: Option<u64>) -> Option<u64> {
    const MIB: u64 = 1 << 20;
    if !(6501..8704).contains(&(physical / MIB)) {
        return None;
    }
    // A zero or implausibly small DXGI reading (seen at startup before the
    // adapter reports) counts as missing: sizing on it would set every pool
    // budget to ~0 and block streaming for the whole session (review cx-rev-c).
    let local = local.filter(|&v| v >= 1024 * MIB);
    let cap = cap_mb.map_or(physical, |mb| physical.min(mb.saturating_mul(MIB)));
    let limit = local.unwrap_or(cap).min(cap);
    // A missing DXGI reading leaves the fixed profile budget subject to known caps.
    let after_reserve = local.map_or(0, |_| limit.saturating_sub(2560 * MIB));
    Some(after_reserve.max(2500 * MIB).max(floor.unwrap_or(0)).min(limit) & !0xFFFF)
}

fn profile_stream_budget_8gb(asked: u64, floor: Option<u64>) -> Option<u64> {
    static ADAPTIVE: OnceLock<bool> = OnceLock::new();
    if asked != 2500 << 20
        || !crate::perf_flags::env_bool_default_off(
            &ADAPTIVE, "XIAOHU_STREAM_BUDGET_8GB", "adaptive 8 GB stream budget",
        )
        || xiaohu_core::config::env_source("XIAOHU_STREAM_BUDGET") != xiaohu_core::config::EnvSource::Profile
    {
        return None;
    }
    let host = crate::host::host()?;
    let physical = host.adapter_memory();
    let cap_mb = crate::cardmem::asked_budget_mb()
        .into_iter()
        .chain(crate::dxgi::vram_budget_override_mb())
        .min();
    stream_budget_8gb(physical, host.video_memory().map(|v| v[0]), cap_mb, floor)
}

/// The least automatic pool budget (a multiple of 64 KiB).
const AUTO_FLOOR: u64 = 2400 << 20;

/// What a discrete card's automatic budget leaves of the room: the title's
/// memory outside the pool, the layer's own heaps and a reserve.
const DISCRETE_REST: u64 = 4 << 30;

/// Whether the GPU-side automatic stream-budget fallback for cards under
/// 10 GiB is enabled (`XIAOHU_AUTO_STREAM_BUDGET=1` /
/// `VICTORY_AUTO_STREAM_BUDGET=1`). Default OFF so our launcher's own
/// 6–8 GB safe defaults (and untouched 10 GB / 12+ GB defaults and explicit
/// opt-outs) stay in charge without lowering texture quality by default.
fn auto_stream_budget_enabled_from(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"))
}

fn auto_stream_budget_enabled() -> bool {
    let raw = std::env::var("XIAOHU_AUTO_STREAM_BUDGET")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var("VICTORY_AUTO_STREAM_BUDGET")
                .ok()
                .filter(|v| !v.trim().is_empty())
        });
    auto_stream_budget_enabled_from(raw.as_deref())
}
/// Where the title's pool budget came from: [`BUDGET_TITLES`] until
/// [`lower_budget`] lowers it.
static BUDGET_FROM: AtomicU8 = AtomicU8::new(BUDGET_TITLES);
const BUDGET_TITLES: u8 = 0;
const BUDGET_ASKED: u8 = 1;
const BUDGET_AUTO: u8 = 2;

fn launch_budget_source(source: xiaohu_core::config::EnvSource) -> (&'static str, u8) {
    if source == xiaohu_core::config::EnvSource::Profile {
        ("automatic profile", BUDGET_AUTO)
    } else {
        ("--stream-budget", BUDGET_ASKED)
    }
}

/// [`BUDGET_FROM`] in words, for the refusal line.
fn budget_from(from: u8) -> &'static str {
    match from {
        BUDGET_ASKED => "asked for at launch",
        BUDGET_AUTO => "automatic for this card's memory",
        _ => "the title's own",
    }
}
static LIVE_BUDGET: OnceLock<bool> = OnceLock::new();
static LOCAL_EXCESS: AtomicU64 = AtomicU64::new(0);

/// Last published title pool usage and budget for lock-free fast-path over-budget
/// refusals when `XIAOHU_VRAM_GOVERNOR=1` (re-checked under the title lock every
/// 256 consecutive refusals).
static PUBLISHED_USED: AtomicU64 = AtomicU64::new(0);
static PUBLISHED_BUDGET: AtomicU64 = AtomicU64::new(0);
static FAST_REFUSE_STREAK: AtomicU64 = AtomicU64::new(0);
const FAST_REFUSE_RECHECK_MASK: u64 = 255;

/// Combines `XIAOHU_LIVE_STREAM_BUDGET` excess with the reactive VRAM governor's
/// and dynamic VRAM stock controller's over-budget excess. Yields governor and
/// stock excess while the title holds its `STREAMING_PAUSE` so loading screens
/// never hit `+0x2279daa`.
/// Returns `(excess_bytes, from_governor)`.
#[inline]
fn combined_excess(in_streaming_pause: bool) -> (u64, bool) {
    let live = LOCAL_EXCESS.load(Relaxed);
    let gov = if in_streaming_pause {
        0
    } else {
        crate::vram_governor::stream_excess()
    };
    let stock = if in_streaming_pause {
        0
    } else {
        crate::vram_stock::stream_excess()
    };
    let reactive = gov.max(stock);
    if reactive > live { (reactive, true) } else { (live, false) }
}

/// Pure fast-path refusal predicate: skips acquiring `g_xmem_pager_lock` on
/// repeated over-budget retries when `XIAOHU_VRAM_GOVERNOR=1`, re-verifying under
/// lock every 256th refusal (and always entering the lock if loans are enabled
/// or the title is in `STREAMING_PAUSE`).
#[allow(clippy::too_many_arguments)]
fn should_refuse_unlocked(
    governor_on: bool,
    loan_on: bool,
    in_pause: bool,
    published_used: u64,
    published_budget: u64,
    total: u64,
    excess: u64,
    gov_floor: bool,
    floor_override: Option<u64>,
    streak: u64,
) -> bool {
    if !governor_on || loan_on || in_pause || published_budget == 0 || published_used == 0 {
        return false;
    }
    if streak & FAST_REFUSE_RECHECK_MASK == 0 {
        return false;
    }
    let cap = effective_budget_for(published_budget, excess, gov_floor, floor_override);
    published_used.checked_add(total).is_none_or(|need| need > cap)
}

/// Publish raw local excess without querying DXGI under the title's lock.
pub(crate) fn sample_local_budget(raw: Option<[u64; 4]>) {
    if LIVE_BUDGET.get() == Some(&true) {
        let excess = raw.filter(|r| r[0] != 0).map_or(0, |r| r[1].saturating_sub(r[0]));
        LOCAL_EXCESS.store(excess, Relaxed);
    }
}

// Guest pager bytes include host memory too. Bound the correction to half
// the launch ceiling since guest allocations are not a residency count.
fn admission_budget(ceiling: u64, excess: u64, floor: u64) -> u64 {
    if excess == 0 {
        return ceiling;
    }
    let minimum = ceiling.div_ceil(2).max(floor).next_multiple_of(PAGE as u64);
    (ceiling.saturating_sub(excess) & !(PAGE as u64 - 1)).max(minimum).min(ceiling)
}

/// Only lower a nonempty pool when a smaller, nonzero budget was selected.
fn lower_pool_budget(own: u64, asked: u64) -> Option<u64> {
    (asked != 0 && asked < own).then_some(asked)
}

/// Scales one of the title's ten category budgets (`own_cat`) when lowering
/// the pool from `own_pool` to `asked`. With `preserve_small` on
/// (`XIAOHU_SMALL_CARD_STREAM_GUARD=1`), small categories (`<= 16 MiB`,
/// covering UI, menu, map, and script assets) stay unshrunk whenever
/// `asked >= 1024 MiB` so menu/map streaming is not starved on 6-8 GB cards.
#[cfg(test)]
fn scale_category_budget_for(own_cat: u64, asked: u64, own_pool: u64, preserve_small: bool) -> u64 {
    if own_cat == 0 || own_pool == 0 {
        return 0;
    }
    if preserve_small && own_cat <= (16 << 20) && asked >= (1024 << 20) {
        return own_cat & !0xFFFF;
    }
    ((u128::from(own_cat) * u128::from(asked) / u128::from(own_pool)) as u64) & !0xFFFF
}

/// The launch's explicit --stream-budget takes precedence over automatic
/// sizing (opt-in via `XIAOHU_AUTO_STREAM_BUDGET=1`). Lower the large category
/// budgets in the same ratio as the pool and keep the small ones
/// ([`category_budgets`]).
///
/// The title's budgets are constants its graphics init sets by the console
/// it sees (`xmem_set_stream_budgets`: the pool's and one for each
/// category), sized for a console's memory; it asks the system nothing.
/// The card's memory the layer takes for streamed textures and buffers
/// follows what the title streams, so a card with less memory than the
/// console needs the title to stream less, and the budgets are the title's
/// own means for that: its fit lowers the level caps of the lowest
/// priority owners of a category that is over its budget, and a hand-out
/// past the pool's is refused. Lowering the pool's alone would refuse
/// loads without telling the fit what to thin, hence the categories.
///
/// Called from [`open`]: the title's init calls the pager's init right
/// after it has set the budgets and has read the pool's for nothing but
/// that call's arguments, and no hand-out comes before it. A budget is a
/// multiple of 64 KiB, as the title counts its use (a small page is
/// refused where the use equals the budget). Only lower: one at or above
/// the title's leaves the title's.
fn lower_budget() {
    LIVE_BUDGET.get_or_init(|| {
        let enabled = std::env::var("XIAOHU_LIVE_STREAM_BUDGET").as_deref() == Ok("1");
        tracing::info!(enabled, "streamed memory: XIAOHU_LIVE_STREAM_BUDGET");
        enabled
    });
    let asked = ASKED.load(Relaxed) & !0xFFFF;
    let floor = stream_budget_floor_bytes();
    let adaptive = profile_stream_budget_8gb(asked, floor);
    let (asked, source, from) = if let Some(bytes) = adaptive {
        (bytes, "8 GB card budget less 2.5 GiB", BUDGET_AUTO)
    } else if asked != 0 {
        let (name, from) = launch_budget_source(xiaohu_core::config::env_source("XIAOHU_STREAM_BUDGET"));
        (asked, name, from)
    } else if auto_stream_budget_enabled() {
        let Some(host) = crate::host::host() else { return };
        let uma = host.uma_classification();
        let dedicated = if uma == Some(false) { host.adapter_memory() } else { 0 };
        let asked = auto_stream_budget_for_adapter(crate::cardmem::figures(), dedicated, uma);
        let source = if uma == Some(true) {
            "auto for this UMA adapter's WDDM memory budget (XIAOHU_AUTO_STREAM_BUDGET=1)"
        } else {
            "auto for this card's memory (XIAOHU_AUTO_STREAM_BUDGET=1)"
        };
        (asked, source, BUDGET_AUTO)
    } else {
        (0, "--stream-budget", BUDGET_TITLES)
    };
    if asked == 0 && adaptive.is_none() {
        return;
    }
    // The adaptive policy already applied the floor before the hard cap.
    let (asked, raised) = apply_stream_budget_floor(asked, floor.filter(|_| adaptive.is_none()));
    if raised {
        tracing::info!(
            "streamed memory: asked budget raised to floor {} MB ({}; XIAOHU_STREAM_BUDGET_FLOOR)",
            asked >> 20,
            source
        );
    }
    let t = title();
    // SAFETY: the title's pool budget, eight bytes in its mapped image.
    let own = unsafe { (t.budget as *const u64).read_volatile() };
    if adaptive.is_some() {
        tracing::info!(
            requested_mib = asked >> 20,
            effective_mib = own.min(asked) >> 20,
            "streamed memory: XIAOHU_STREAM_BUDGET_8GB"
        );
        if asked >= own {
            return;
        }
    }
    let Some(asked) = lower_pool_budget(own, asked) else {
        // Only a launch option that cannot take effect is worth a warning;
        // an automatic share at or above the title's pool is expected on
        // cards with the room for it.
        if from == BUDGET_ASKED {
            tracing::warn!(
                asked_mb = asked >> 20,
                title_mb = own >> 20,
                "streamed memory: the budget asked for ({}) is not below the title's, which stays",
                source
            );
        } else {
            tracing::info!(
                asked_mb = asked >> 20,
                title_mb = own >> 20,
                "streamed memory: the budget asked for ({}) is not below the title's, which stays",
                source
            );
        }
        return;
    };
    let at = |i: usize| (t.categories + i * 8) as *mut u64;
    // SAFETY: the title's ten budgets, eight bytes each, in its mapped
    // image; its init thread is in the pager's init and nothing reads
    // them before a hand-out.
    let titles: [u64; CATEGORIES] = std::array::from_fn(|i| unsafe { at(i).read_volatile() });
    let lowered = category_budgets(titles, asked, own);
    let mut categories = [[0u64; 2]; CATEGORIES];
    for (i, c) in categories.iter_mut().enumerate() {
        *c = [titles[i], lowered[i]];
        if c[1] != c[0] {
            // SAFETY: as above.
            unsafe { at(i).write_volatile(c[1]) };
        }
    }
    // SAFETY: the title's pool budget, as above.
    unsafe { (t.budget as *mut u64).write_volatile(asked) };
    PUBLISHED_BUDGET.store(asked, Ordering::Release);
    OWN.store(own, Relaxed);
    LOWERED.store(asked, Relaxed);
    BUDGET_FROM.store(from, Relaxed);
    let elastic = from == BUDGET_AUTO && elastic_asked();
    set_elastic(if elastic { elastic_most(asked, own, ARENA[1].load(Relaxed) as u64) } else { 0 });
    let (dedicated_mb, uma) = rescue_card(
        crate::host::host_if_initialized().map(|h| (h.dedicated_vram_mb(), h.uma_classification())),
        || crate::dxgi::selected_adapter().map(|card| card.dedicated_vram_mb),
        crate::dxgi::selected_is_built_in,
        ["XIAOHU_UMA", "VICTORY_UMA"].into_iter()
            .find(|name| std::env::var_os(name).is_some())
            .map(xiaohu_core::switch::on),
    );
    let rescue_asked = xiaohu_core::switch::asked_either(RESCUE_SWITCH, RESCUE_SWITCH_ALIAS);
    let rescue = rescue_for(rescue_asked, dedicated_mb, uma);
    RESCUE.store(rescue, Relaxed);
    let rescue_waits = rescue && rescue_waits_for(rescue_asked, dedicated_mb, uma);
    RESCUE_WAITS.store(rescue_waits, Relaxed);
    let mb = |i: usize| categories.iter().map(|c| format!("{:.1}", c[i] as f64 / 1048576.0)).collect::<Vec<_>>().join(", ");
    tracing::info!(
        "streamed memory: the title's pool budget lowered from {} MB to {} MB ({}), its category budgets from {} MB to {} MB",
        own >> 20,
        asked >> 20,
        source,
        mb(0),
        mb(1)
    );
    if rescue {
        tracing::info!(
            card_mb = dedicated_mb.unwrap_or(0),
            "streamed memory: where the title would {} over its full pool, the budget is raised by {} MB \
             at a time, to at most {} MB ({RESCUE_SWITCH}=0 turns this off)",
            if rescue_waits { "stop or stand still" } else { "stop" },
            RESCUE_STEP >> 20,
            own >> 20
        );
    }
    if elastic {
        tracing::info!(
            "streamed memory: while the card has room, the pool's budget may rise to {} MB when loads are refused \
             ({ELASTIC_SWITCH}=0 keeps it at {} MB)",
            ELASTIC_MOST.load(Relaxed) >> 20,
            asked >> 20
        );
    }
}

/// The largest of the title's category budgets [`lower_budget`] leaves at
/// the title's size. The title sets categories 5 to 8 to 16, 8, 16 and
/// 1 MiB on Series S and 64, 8, 64 and 1 MiB on Series X, what the map
/// and the interface stream; the world's five are 80 MiB and more on
/// both.
const SMALL_CATEGORY: u64 = 64 << 20;

/// The title's category budgets (`title`) once the pool's goes from `own`
/// to `asked` ([`lower_budget`]), each a multiple of 64 KiB where lowered.
///
/// A small category (at most [`SMALL_CATEGORY`]) keeps the title's budget:
/// lowering those with the pool (1 to 16 MB at the title's, halved at a
/// 2000 MB pool) left the map screen on its loading screen for good, for
/// at most some tens of MB saved. A larger one is lowered by the pool's
/// ratio, so that the largest does not take most of a lowered pool, and
/// further where that and the kept small ones together would pass the
/// lowered pool: the large ones absorb what the small ones keep, and the
/// budgets never add up to more than the pool's. A pool too small for the
/// small ones alone lowers all of them in its ratio, as before.
fn category_budgets(title: [u64; CATEGORIES], asked: u64, own: u64) -> [u64; CATEGORIES] {
    let ratio =
        |c: u64, to: u64, from: u64| (u128::from(c) * u128::from(to) / u128::from(from)) as u64;
    let sum = |small: bool| {
        let them = title.iter().filter(|&&c| (c <= SMALL_CATEGORY) == small);
        them.fold(0u64, |s, &c| s.saturating_add(c))
    };
    let (kept, large) = (sum(true), sum(false));
    if own == 0 {
        return title;
    }
    if kept > asked {
        return title.map(|c| ratio(c, asked, own) & !0xFFFF);
    }
    // The large ones in the pool's ratio, or in that of what the small
    // ones leave of the pool where the pool's would pass it.
    let (to, from) = if ratio(large, asked, own) <= asked - kept {
        (asked, own)
    } else {
        (asked - kept, large)
    };
    title.map(|c| if c <= SMALL_CATEGORY { c } else { ratio(c, to, from) & !0xFFFF })
}

/// Whole 64 KiB pages for a non-empty arena reservation that fits `u32` page indices.
fn arena_pages(len: usize) -> Option<u32> {
    let pages = u32::try_from(len / PAGE).ok()?;
    (pages > 0).then_some(pages)
}

fn close_current_arena_locked(_lifecycle: &std::sync::MutexGuard<'_, ()>) {
    // Release pairs with Acquire loads of `RESERVED` and `ARENA[1]` in window/arena queries.
    RESERVED.store(0, Ordering::Release);
    ARENA[1].store(0, Ordering::Release);
    ARENA[0].store(0, Relaxed);
    let prev = {
        let mut g = state();
        ARENA_GEN.fetch_add(1, Ordering::AcqRel);
        g.take()
    };
    drop(prev);
    drain_decommits();
    wait_pending_decommits();
    *PLACED_MAP.write().unwrap_or_else(|e| e.into_inner()) = None;
    // Release: pairs with Acquire loads in placed_page_fault / recommit_placed_range.
    PLACED_DECOMMITTED_NOW.store(0, Ordering::Release);
}

fn clear_arena() {
    let lifecycle = ARENA_LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
    close_current_arena_locked(&lifecycle);
}

/// The arena `[base, base + len)` was reserved (in place of
/// `xmem_pager_init`): hand-outs come from it from now on.
pub fn open(base: usize, len: usize) {
    let Some(pages) = base.checked_add(len).and_then(|_| arena_pages(len)) else {
        tracing::error!(
            base = format_args!("{base:#x}"),
            len = format_args!("{len:#x}"),
            "streamed memory: the pager arena is empty, exceeds the address space, or exceeds the page limit; it stays closed"
        );
        clear_arena();
        return;
    };
    let arena_len = (pages as usize).saturating_mul(PAGE);
    let placed_map = Arc::new(PlacedDecommitMap::new(base, arena_len));
    let lifecycle = ARENA_LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
    close_current_arena_locked(&lifecycle);
    *PLACED_MAP.write().unwrap_or_else(|e| e.into_inner()) = Some(placed_map);
    // Release: pairs with Acquire loads in placed_page_fault / recommit_placed_range.
    PLACED_DECOMMITTED_NOW.store(0, Ordering::Release);
    // Publish `ARENA[0]` before the lengths so Acquire readers of `ARENA[1]` or
    // `RESERVED` see the matching base.
    ARENA[0].store(base, Relaxed);
    ARENA[1].store(arena_len, Ordering::Release);
    RESERVED.store(len, Ordering::Release);
    *state() = Some(State::new(base, pages));
    drop(lifecycle);
    lower_budget();
    tracing::debug!(
        base = format_args!("{base:#x}"),
        len = format_args!("{arena_len:#x}"),
        "streamed memory: the layer's allocator serves the pager's hand-outs from this arena (both of the pager's \
         windows)"
    );
    // A structure buffer made before the range was known may meet it (counted).
    crate::rt::window_opened(base as u64, len as u64);
}

/// The arena of `len` bytes could not be reserved: the pager's windows
/// stay unset (said).
pub fn not_reserved(len: usize) {
    clear_arena();
    tracing::error!(
        len = format_args!("{len:#x}"),
        "streamed memory: the arena could not be reserved; the pager's windows stay unset"
    );
}

fn title() -> &'static Title {
    TITLE.get().expect("the allocator is installed before the title runs")
}

/// The title's lock, held while this lives.
struct Locked(&'static Title);

impl Locked {
    fn take() -> Locked {
        let t = title();
        // SAFETY: the title's lock function on its lock, as its pager calls it.
        let lock: extern "system" fn(usize) = unsafe { std::mem::transmute(t.lock_fn) };
        lock(t.lock);
        Locked(t)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        // SAFETY: as above.
        let unlock: extern "system" fn(usize) = unsafe { std::mem::transmute(self.0.unlock_fn) };
        unlock(self.0.lock);
    }
}

impl Locked {
    fn used(&self) -> u64 {
        // SAFETY: the title's counter, eight bytes in its image; written
        // under the lock this holds.
        unsafe { (self.0.used as *const u64).read_volatile() }
    }
    fn set_used(&self, v: u64) {
        // SAFETY: as above.
        unsafe { (self.0.used as *mut u64).write_volatile(v) }
        PUBLISHED_USED.store(v, Ordering::Release);
    }
    fn budget(&self) -> u64 {
        // SAFETY: as above.
        unsafe { (self.0.budget as *const u64).read_volatile() }
    }
    fn starve(&self) {
        // SAFETY: the title's flag, a byte in its image.
        unsafe { (self.0.starved as *mut u8).write_volatile(1) }
    }
    fn peak(&self) {
        let used = self.used();
        // SAFETY: the title's peak, eight bytes in its image.
        unsafe {
            let peak = self.0.peak as *mut u64;
            if peak.read_volatile() < used {
                peak.write_volatile(used);
            }
        }
    }
    fn set_budget(&self, v: u64) {
        // SAFETY: the title's pool budget, eight bytes in its image; the
        // title reads it under the lock this holds (its own reservations
        // from the pool, `xmem_pool_reserve_q`, take the same lock).
        unsafe { (self.0.budget as *mut u64).write_volatile(v) }
        PUBLISHED_BUDGET.store(v, Ordering::Release);
    }
    /// Whether the title holds its streaming pause ([`STREAMING_PAUSE`]).
    fn streaming_pause(&self) -> bool {
        // SAFETY: the title's pause reasons, a byte in its image, written
        // under the title's own lock of its pause requests: a read without
        // it sees the byte before or after a change, either of which is a
        // state the title was in.
        self.0.pause != 0 && unsafe { (self.0.pause as *const u8).read_volatile() } & STREAMING_PAUSE != 0
    }

    /// A hand-out of `asked` bytes does not fit under the budget as the
    /// hand-out's settle left it. The budget is settled again first
    /// ([`Locked::settle`]): a look at the card or a change of the pause
    /// since then is taken before anything is decided, and a loan is decided
    /// against the very ceiling that settle held the budget to, never with
    /// the budget over it. Then true where the hand-out fits under the
    /// budget so settled; in the title's streaming pause, true where the
    /// budget is raised to fit it ([`loan`]); false (the hand-out is
    /// refused) when the switch is off, outside the pause, where no budget
    /// was lowered, with no figures of the card, or where it would not fit
    /// under the pause's ceiling ([`Locked::pause_ceiling`]). The first loan
    /// of a pause is said, and a pause with no figures to lend by.
    fn lend(&self, asked: u64) -> bool {
        if !stream_budget_loan_enabled() {
            return false;
        }
        #[cfg(test)]
        tests::at_lend();
        let pause = self.settle();
        let Some(need) = self.used().checked_add(asked) else {
            return false;
        };
        if need <= self.budget() {
            return true;
        }
        let mb = |b: u64| b >> 20;
        let (ceiling, room) = match pause {
            Pause::Off => return false,
            Pause::Blind => {
                if PAUSE_SAID.fetch_or(SAID_BLIND, Relaxed) & SAID_BLIND == 0 {
                    tracing::info!(
                        "streamed memory: the title holds the game for the streaming around a point and its pool is \
                         full at {} MB, with no figures of the card's memory: nothing is lent in this pause",
                        mb(self.used())
                    );
                }
                return false;
            }
            Pause::Held { ceiling, room } => (ceiling, room),
        };
        let Some(to) = loan(self.used(), asked, self.budget(), ceiling) else {
            return false;
        };
        if PAUSE_SAID.fetch_or(SAID_LENT, Relaxed) & SAID_LENT == 0 {
            tracing::info!(
                budget_mb = mb(self.budget()),
                own_mb = mb(OWN.load(Relaxed)),
                card_room_mb = mb(room),
                "streamed memory: the title holds the game for the streaming around a point and its pool is full at \
                 {} MB: hand-outs past the budget are lent in this pause up to {} MB, its use and the card's room \
                 (so that it does not take the pool for deadlocked)",
                mb(self.used()),
                mb(ceiling)
            );
        }
        self.set_budget(to);
        LOANS.fetch_add(1, Relaxed);
        true
    }

    /// The most the pool may hold in the title's streaming pause
    /// ([`loan_ceiling`]), by the card's `room` at the `look` a settle took
    /// ([`crate::cardmem::room`]): set at the pause's first hand-out or
    /// release with figures of the card, then at every new look lowered to
    /// what that look gives with the use then, never raised and never under
    /// the use. A ceiling of one look would not see the room fall as the
    /// card's other memory grows over a long pause. Taking a look's room
    /// again with the use grown since would count that growth twice before
    /// the card shows it, so only a new look moves the ceiling, and only
    /// down: the pool's own loads, once on the card, take from the room what
    /// they add to the use, and leave the sum where it was.
    fn pause_ceiling(&self, look: u64, room: u64) -> u64 {
        let ceiling = CEILING.load(Relaxed);
        if ceiling != 0 && CEILING_LOOK.load(Relaxed) == look {
            return ceiling;
        }
        let used = self.used();
        let fresh = loan_ceiling(used, OWN.load(Relaxed), Some(room));
        let ceiling = if ceiling == 0 { fresh } else { ceiling.min(fresh).max(used) };
        CEILING.store(ceiling, Relaxed);
        CEILING_LOOK.store(look, Relaxed);
        ceiling
    }

    /// The budget and the count of loans now, for [`Locked::unlend`].
    fn loans(&self) -> (u64, u64) {
        (self.budget(), LOANS.load(Relaxed))
    }

    /// A hand-out refused after loans made for it ([`Locked::lend`]) leaves
    /// nothing handed out: the budget goes back to what it was `before`
    /// them ([`Locked::loans`], taken under the same hold of the lock), and
    /// so does the count of loans. Never under the use: the title's count is
    /// back where it was then, and at most the budget then. The hand-out's
    /// last settle ([`alloc_map`]) then keeps it to the pause as it is by
    /// then.
    fn unlend(&self, before: (u64, u64)) {
        if !stream_budget_loan_enabled() {
            return;
        }
        LOANS.store(before.1, Relaxed);
        if self.budget() != before.0 {
            self.set_budget(before.0.max(self.used().saturating_add(0xFFFF) & !0xFFFF));
        }
    }

    /// The budget the title sees, kept to its streaming pause; at every
    /// hand-out and release when `XIAOHU_STREAM_BUDGET_LOAN=1`. In the
    /// pause, with a lowered budget and figures of the card, the budget
    /// stands at most at the pause's ceiling, never under the use
    /// ([`Locked::pause_ceiling`]): the card's room bounds all the pool's
    /// growth in the pause, not only what a loan lets past the lowered
    /// budget ([`Locked::lend`]), but also the hand-outs that fit under it
    /// and the title's own reservations from the pool, which it checks
    /// against the budget itself. With no figures the budget is left as it
    /// stands, as without the pause. Once the pause is over the budget goes
    /// back to the one it rests at ([`rest_budget`]: the lowered one or the
    /// elastic one past it): at once where the pause held it under, with
    /// the use where it lent past ([`repaid`]). Said once a pause where the
    /// pause held the budget under the lowered one, and at the end of a
    /// pause where anything was said in it. The pause byte and the card's
    /// room are read once each, and what was found is given back ([`Pause`]):
    /// a loan is decided by it ([`Locked::lend`]), so by the ceiling the
    /// budget was held to.
    fn settle(&self) -> Pause {
        if !stream_budget_loan_enabled() {
            return Pause::Off;
        }
        let lowered = LOWERED.load(Relaxed);
        if lowered == 0 {
            return Pause::Off;
        }
        let budget = self.budget();
        let mb = |b: u64| b >> 20;
        if !self.streaming_pause() {
            // A rescue comes back by its own step ([`rescue_repay`]): the title
            // can stop in a blocking load, which holds no streaming pause.
            let rest = rest_budget().max(RESCUED_TO.load(Relaxed));
            if CEILING.load(Relaxed) == 0 && budget == rest && PAUSE_SAID.load(Relaxed) == 0 {
                return Pause::Off;
            }
            CEILING.store(0, Relaxed);
            if PAUSE_SAID.swap(0, Relaxed) != 0 {
                tracing::info!(
                    loans = LOANS.load(Relaxed),
                    "streamed memory: the title's streaming pause is over with the budget at {} MB (in use {} MB); \
                     it goes back to {} MB{}",
                    mb(budget),
                    mb(self.used()),
                    mb(rest),
                    if budget > rest { " as the use falls" } else { "" }
                );
            }
            let to = if budget < rest { rest } else { repaid(budget, rest, self.used()) };
            if to != budget {
                self.set_budget(to);
                if budget > rest && to == rest {
                    tracing::info!("streamed memory: the budget lent is back at {} MB", mb(rest));
                }
            }
            return Pause::Off;
        }
        let (look, room) = crate::cardmem::pause_room();
        let Some(room) = room else {
            return Pause::Blind;
        };
        let ceiling = self.pause_ceiling(look, room);
        let used = self.used();
        // In 64 KiB, as every budget: the ceiling down to one, the use up.
        // A rescue stands past the card's room: held back to it, the title would
        // be at its break again.
        let held = (ceiling & !0xFFFF).max(used.saturating_add(0xFFFF) & !0xFFFF).max(RESCUED_TO.load(Relaxed));
        if budget > held {
            self.set_budget(held);
            if held < lowered && PAUSE_SAID.fetch_or(SAID_HELD, Relaxed) & SAID_HELD == 0 {
                tracing::info!(
                    card_room_mb = mb(room),
                    "streamed memory: the title holds the game for the streaming around a point with {} MB of its \
                     pool in use: its budget stands at {} MB in this pause, under the {} MB asked for, so that the \
                     pool does not grow past the card's room",
                    mb(used),
                    mb(held),
                    mb(lowered)
                );
            }
        }
        Pause::Held { ceiling, room }
    }
}

/// The title's streaming pause as a settle found it ([`Locked::settle`]):
/// what a loan is decided by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pause {
    /// Switch off, no budget lowered, or no streaming pause held: nothing is lent.
    Off,
    /// The pause held, with no figures of the card: nothing is lent or held.
    Blind,
    /// The pause held, with the pool's `ceiling` ([`Locked::pause_ceiling`])
    /// that the budget was held to, and the card's `room` at its look.
    Held { ceiling: u64, room: u64 },
}

/// The budget a hand-out of `asked` bytes raises the pool's to while the
/// title holds its streaming pause, with `used` in use: enough for it and
/// [`LOAN_STEP`] more, never under `budget`, and never over `ceiling`, not
/// even where `budget` stands over it (it comes down to the ceiling);
/// `None` where the hand-out would not fit under `ceiling` (it is refused).
/// Multiples of 64 KiB, as the title counts its use: the ceiling is taken
/// down to one first, so a loan is never rounded under what it lends for.
fn loan(used: u64, asked: u64, budget: u64, ceiling: u64) -> Option<u64> {
    let ceiling = ceiling & !0xFFFF;
    let need = used.checked_add(asked)?;
    (need <= ceiling).then(|| (need.saturating_add(LOAN_STEP) & !0xFFFF).max(budget).min(ceiling))
}

/// The most the pool may hold in a streaming pause, at a look at the card:
/// what it holds (`used`, the title's count of all its pages, of the CPU's
/// chunks and of the GPU's) and as much more as the card has `room` for
/// under its target, at most the title's `own` budget; never under `used`,
/// so no page held is taken from the pool. The room is the card's free
/// memory past everything on it, the GPU-backed part of the pool included,
/// so it is added to the use. Never to the budget: the part of the budget
/// over the use holds nothing, on the card or anywhere. A hand-out's kind
/// is not known when the budget is raised for the next ones, so all growth
/// is counted against the room, though the CPU's chunks take none of it.
/// With no figures from the system (`room` `None`) nothing past `used`.
fn loan_ceiling(used: u64, own: u64, room: Option<u64>) -> u64 {
    let Some(room) = room else { return used };
    (own.min(used.saturating_add(room)) & !0xFFFF).max(used)
}

/// The budget once the streaming pause is over, with `used` in use: down
/// to the use (in 64 KiB) or to the `rest` one ([`rest_budget`]), whichever
/// is more, and never up.
fn repaid(budget: u64, rest: u64, used: u64) -> u64 {
    budget.min(rest.max(used.saturating_add(0xFFFF) & !0xFFFF))
}

/// What the elastic budget moves by in a frame (module comment, **The
/// elastic budget**).
const ELASTIC_STEP: u64 = 32 << 20;
/// Frames in a row with nothing refused for the budget after which the
/// elastic budget comes back down.
const ELASTIC_CALM: u32 = 300;
/// `XIAOHU_STREAM_ELASTIC=1` (alias `VICTORY_STREAM_ELASTIC`, default off)
/// lets an automatic small-card budget rise while the card has room.
const ELASTIC_SWITCH: &str = "XIAOHU_STREAM_ELASTIC";
const ELASTIC_SWITCH_ALIAS: &str = "VICTORY_STREAM_ELASTIC";

/// The most the elastic budget rises to, in bytes; 0 while it is not elastic.
static ELASTIC_MOST: AtomicU64 = AtomicU64::new(0);
/// The elastic budget now, or 0 while it is not past the lowered one. Written
/// under the title's lock once the title runs.
static ELASTIC_NOW: AtomicU64 = AtomicU64::new(0);
static ELASTIC: Mutex<Elastic> = Mutex::new(Elastic { seen: 0, calm: 0 });

/// What the elastic budget remembers between two frames.
struct Elastic {
    /// [`REFUSED_FOR_BUDGET`] at the last frame.
    seen: u64,
    /// Frames in a row with none.
    calm: u32,
}

#[cfg(test)]
fn elastic_asked_in(primary: Option<&std::ffi::OsStr>, alias: Option<&std::ffi::OsStr>) -> bool {
    xiaohu_core::switch::asked_either_in(ELASTIC_SWITCH, primary, ELASTIC_SWITCH_ALIAS, alias)
        .unwrap_or(false)
}

fn elastic_asked() -> bool {
    xiaohu_core::switch::asked_either(ELASTIC_SWITCH, ELASTIC_SWITCH_ALIAS).unwrap_or(false)
}

/// Whether the elastic budget is active for this run (single relaxed load;
/// false when `XIAOHU_STREAM_ELASTIC` is off so callers do zero work).
pub(crate) fn elastic_active() -> bool {
    ELASTIC_MOST.load(Relaxed) != 0
}

/// The most a budget `lowered` from the title's `own` may rise to in an arena
/// of `arena` bytes; 0 where that is no rise.
fn elastic_most(lowered: u64, own: u64, arena: u64) -> u64 {
    let most = own.min(arena) & !0xFFFF;
    if most > lowered { most } else { 0 }
}

/// Starts the elastic budget at the lowered one, to rise to `most` (0: not
/// elastic).
fn set_elastic(most: u64) {
    ELASTIC_NOW.store(0, Relaxed);
    ELASTIC_MOST.store(most, Relaxed);
    let mut e = ELASTIC.lock().unwrap_or_else(|e| e.into_inner());
    *e = Elastic { seen: REFUSED_FOR_BUDGET.load(Relaxed), calm: 0 };
}

/// The budget the title's rests at outside its streaming pause.
fn rest_budget() -> u64 {
    LOWERED.load(Relaxed).max(ELASTIC_NOW.load(Relaxed))
}

/// Whether the elastic budget rises at a refusal with `room` bytes free on the
/// card under its target. Such a refusal is no shortage to thin textures for
/// (`crate::cardmem`).
pub(crate) fn elastic_grows(room: u64) -> bool {
    room >= ELASTIC_STEP && rest_budget() < ELASTIC_MOST.load(Relaxed)
}

/// The elastic budget after a frame, from `now` between `least` and `most`:
/// `refused` whether the title was refused for the budget in it, `calm` the
/// frames in a row it was not, `used` the pool's use, `room` the card's room
/// under its target and `over` whether the card is short of memory.
#[allow(clippy::too_many_arguments)]
fn elastic_next(now: u64, least: u64, most: u64, used: u64, refused: bool, calm: u32, room: u64, over: bool) -> u64 {
    if refused && !over {
        return if room >= ELASTIC_STEP { now.saturating_add(ELASTIC_STEP).min(most).max(now) } else { now };
    }
    if now > least && (over || calm >= ELASTIC_CALM) {
        // Under its use the title would retry without end what it holds.
        let held = used.saturating_add(0xFFFF) & !0xFFFF;
        return now.saturating_sub(ELASTIC_STEP).max(least).max(held).min(now);
    }
    now
}

/// One frame's step of the elastic budget, with the card's `room` under its
/// target and whether it is `over` it or short of shared memory. Takes the
/// title's lock only where the budget moves.
pub(crate) fn elastic_tick(room: u64, over: bool) {
    if ELASTIC_MOST.load(Relaxed) != 0 && ARENA[1].load(Ordering::Acquire) != 0 {
        elastic_step(REFUSED_FOR_BUDGET.load(Relaxed), room, over);
    }
}

/// [`elastic_tick`] with `total` hand-outs refused for the budget since the
/// start.
fn elastic_step(total: u64, room: u64, over: bool) {
    let most = ELASTIC_MOST.load(Relaxed);
    let (refused, calm) = {
        let mut e = ELASTIC.lock().unwrap_or_else(|e| e.into_inner());
        let refused = total != e.seen;
        e.seen = total;
        e.calm = if refused { 0 } else { e.calm.saturating_add(1) };
        (refused, e.calm)
    };
    let least = LOWERED.load(Relaxed);
    let next = |now| elastic_next(now, least, most, title_use().0, refused, calm, room, over);
    let now = rest_budget();
    if next(now) == now {
        return;
    }
    let t = Locked::take();
    // The use may have moved before the lock was had.
    let to = next(now);
    ELASTIC_NOW.store(to, Relaxed);
    // Never under a rescue that has not come back yet.
    let held = to.max(RESCUED_TO.load(Relaxed));
    if stream_budget_loan_enabled() {
        t.settle();
    } else if t.budget() != held {
        t.set_budget(held);
    }
    drop(t);
    if now == least && to > now {
        tracing::info!(
            from_mb = now >> 20,
            most_mb = most >> 20,
            card_room_mb = room >> 20,
            "streamed memory: loads were refused with room on the card; the pool's budget rises"
        );
    }
}

/// `XIAOHU_STREAM_RESCUE` (alias `VICTORY_STREAM_RESCUE`): the rescue (module
/// comment) on or off; unset, on for a card of [`RESCUE_CARDS_MB`] and for a
/// processor's graphics.
const RESCUE_SWITCH: &str = "XIAOHU_STREAM_RESCUE";
const RESCUE_SWITCH_ALIAS: &str = "VICTORY_STREAM_RESCUE";
/// The cards the rescue is on for by itself, by their own memory in MiB: those
/// the start lowers the streaming budget for (`VRAM_8GB_BELOW_MB` of the
/// program's advisor), the 8 GB ones among them. For a processor's graphics the
/// part of the PC's memory set aside for them says nothing ([`rescue_for`]).
const RESCUE_CARDS_MB: std::ops::Range<u64> = 1024..8704;
/// Below this (the launcher's 6 GB class, `$card6BelowMB`, and the 4 GB cards
/// under it) the rescue by itself also ends a wait that does not end.
const RESCUE_WAITS_BELOW_MB: u64 = 7000;
/// What a rescue raises the budget by. The title's own budget on Series S is
/// 1477 MB past the small cards' 2500 MB: twelve rescues, then there is nothing
/// left to give and its break is its own. On Series X it is 3736 MB: thirty.
const RESCUE_STEP: u64 = 128 << 20;
/// How long the title must have held the game with hand-outs refused before
/// the budget rises without its break, and how long it must have let the game
/// go before the budget comes back.
const RESCUE_WAIT_US: u64 = 2_000_000;
/// The longest time without a refusal that still counts as refused all along:
/// a loading screen begins far more frames than the title asks for memory.
const RESCUE_GAP_US: u64 = 250_000;

/// Whether the rescue is on in this run ([`lower_budget`]).
static RESCUE: AtomicBool = AtomicBool::new(false);
/// Whether it also ends waits ([`rescue_waits_for`]), not only the title's break.
static RESCUE_WAITS: AtomicBool = AtomicBool::new(false);
/// The budget the last rescue raised the pool's to, less what came back since
/// ([`rescue_repay`]); 0 once it is back at the one it rests at. Written under
/// the title's lock.
static RESCUED_TO: AtomicU64 = AtomicU64::new(0);
/// Rescues at the title's break, and in a wait that did not end.
static RESCUES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
const AT_STOP: usize = 0;
const IN_WAIT: usize = 1;
static RESCUE_WATCH: Mutex<RescueWatch> = Mutex::new(RescueWatch::NEW);

/// The card's own memory in MiB and whether it is a processor's graphics, for
/// [`rescue_for`]: the `host` device's, or while there is none yet (the
/// upscaler off and no pipelines prepared ahead: the title sets its pool up
/// before anything made the device) those of the adapter it will be made on.
/// `built_in`: what its name or number says of it. That counts where the device
/// says no too, as vkd3d-proton does of chips whose memory the processor cannot
/// write all of; not against a word of the player's (`asked`: `XIAOHU_UMA`).
fn rescue_card(
    host: Option<(Option<u64>, Option<bool>)>,
    adapter: impl FnOnce() -> Option<u64>,
    built_in: impl FnOnce() -> bool,
    asked: Option<bool>,
) -> (Option<u64>, Option<bool>) {
    let (mb, uma) = host.unwrap_or_else(|| (adapter().filter(|&mb| mb > 0), None));
    let uma = asked.or_else(|| if uma != Some(true) && built_in() { Some(true) } else { uma });
    (mb, uma)
}

/// Whether the rescue is on where a budget was lowered: as `asked`, or by the
/// card's own memory. By itself for every processor's graphics (`uma`): the
/// start takes them for a small card by the part of the PC's memory set aside
/// for them, 128 MB or 8 GB, and lowers their budget as it does a card's.
fn rescue_for(asked: Option<bool>, dedicated_mb: Option<u64>, uma: Option<bool>) -> bool {
    asked.unwrap_or_else(|| uma == Some(true) || dedicated_mb.is_some_and(|mb| RESCUE_CARDS_MB.contains(&mb)))
}

/// Whether a rescue that is on also raises the budget in a wait that does not
/// end: as `asked`, or by the card's own memory; for a processor's graphics
/// always, as the PC's memory is where all of it lies anyway.
fn rescue_waits_for(asked: Option<bool>, dedicated_mb: Option<u64>, uma: Option<bool>) -> bool {
    asked.unwrap_or_else(|| uma == Some(true) || dedicated_mb.is_some_and(|mb| mb < RESCUE_WAITS_BELOW_MB))
}

/// The budget a rescue raises the pool's to: a step past the budget, or past
/// the use where that is more, at most the title's `own`; `None` where it is
/// there already. In 64 KiB, as every budget.
fn rescued(used: u64, budget: u64, own: u64) -> Option<u64> {
    (budget < own).then(|| (budget.max(used).saturating_add(RESCUE_STEP) & !0xFFFF).min(own))
}

/// What [`rescue_tick`] remembers between two frames, in
/// `crate::host::now_us`'s time.
struct RescueWatch {
    /// [`REFUSED_FOR_BUDGET`] at the last frame.
    seen: u64,
    /// The last frame with a refusal.
    refused_at: u64,
    /// Since when the title holds the game with hand-outs refused all along,
    /// or since the last rescue in that wait.
    stuck_since: Option<u64>,
    /// Since when the title has let the game go, or since its last stop.
    free_since: Option<u64>,
    /// The rescues said in the log so far.
    said: [u64; 2],
}

/// What a frame asks of the rescue ([`RescueWatch::step`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RescueStep {
    Nothing,
    /// The wait does not end: the budget rises.
    Raise,
    /// The title let the game go some time ago: the budget may come back.
    Repay,
}

impl RescueWatch {
    const NEW: RescueWatch =
        RescueWatch { seen: 0, refused_at: 0, stuck_since: None, free_since: None, said: [0; 2] };

    /// The frame at `now`, with `total` hand-outs refused for the budget since
    /// the start, whether the title is `held` for its streaming, and whether it
    /// `stopped` over its pool since the last frame. It can stop with no
    /// streaming pause held (a blocking load): the two seconds of play begin
    /// after its last stop, or each rescue would be taken back a frame later.
    fn step(&mut self, now: u64, total: u64, held: bool, stopped: bool) -> RescueStep {
        if std::mem::replace(&mut self.seen, total) != total {
            self.refused_at = now;
        }
        if stopped {
            self.free_since = None;
        }
        if !held {
            self.stuck_since = None;
            let since = *self.free_since.get_or_insert(now);
            return if now.saturating_sub(since) >= RESCUE_WAIT_US { RescueStep::Repay } else { RescueStep::Nothing };
        }
        self.free_since = None;
        if now.saturating_sub(self.refused_at) > RESCUE_GAP_US {
            self.stuck_since = None;
            return RescueStep::Nothing;
        }
        let since = *self.stuck_since.get_or_insert(now);
        if now.saturating_sub(since) < RESCUE_WAIT_US {
            return RescueStep::Nothing;
        }
        self.stuck_since = Some(now);
        RescueStep::Raise
    }
}

/// Raises a lowered budget by one rescue, counted as `why` ([`AT_STOP`],
/// [`IN_WAIT`]). False where no budget was lowered, or it is at the title's
/// own already.
fn rescue(why: usize) -> bool {
    if LOWERED.load(Relaxed) == 0 || TITLE.get().is_none() {
        return false;
    }
    let t = Locked::take();
    let Some(to) = rescued(t.used(), t.budget(), OWN.load(Relaxed)) else {
        return false;
    };
    t.set_budget(to);
    RESCUED_TO.store(to, Relaxed);
    RESCUES[why].fetch_add(1, Relaxed);
    true
}

/// The title is about to break over its full pool (module comment, **The
/// rescue**; title+0x2279daa in build 1.0.2.1): true where the budget was
/// raised, so that it may go on. Called on the title's thread from the
/// exception's handler: it takes the pager's lock, which the title does not
/// hold there, and says nothing itself ([`rescue_tick`] does).
pub fn rescue_at_stop() -> bool {
    RESCUE.load(Relaxed) && rescue(AT_STOP)
}

/// One frame of the rescue, as the title's frame begins. One relaxed load
/// where it is off.
pub(crate) fn rescue_tick() {
    if RESCUE.load(Relaxed) && LOWERED.load(Relaxed) != 0 {
        rescue_step(crate::host::now_us(), REFUSED_FOR_BUDGET.load(Relaxed));
    }
}

/// [`rescue_tick`] at `now`, with `total` hand-outs refused for the budget
/// since the start.
fn rescue_step(now: u64, total: u64) {
    let Ok(mut watch) = RESCUE_WATCH.try_lock() else { return };
    // Read once: a stop after this is the next frame's.
    let stops = RESCUES[AT_STOP].load(Relaxed);
    let stopped = stops != watch.said[AT_STOP];
    match watch.step(now, total, held_for_streaming(), stopped) {
        RescueStep::Raise => {
            if RESCUE_WAITS.load(Relaxed) {
                rescue(IN_WAIT);
            }
        }
        RescueStep::Repay if RESCUED_TO.load(Relaxed) != 0 => rescue_repay(stops),
        _ => {}
    }
    let made = [stops, RESCUES[IN_WAIT].load(Relaxed)];
    if made != watch.said {
        watch.said = made;
        let (used, budget) = title_use();
        tracing::info!(
            at_its_stop = made[AT_STOP],
            in_a_wait = made[IN_WAIT],
            "streamed memory: the title waited for streaming with its pool full; the pool's budget was raised to {} MB \
             (in use {} MB) so that it can go on ({RESCUE_SWITCH}=0 turns this off)",
            budget >> 20,
            used >> 20
        );
    }
}

/// The budget comes back from a rescue with the pool's use ([`repaid`]), as
/// decided when the title had stopped `stops` times. Takes the title's lock
/// only where the budget moves.
fn rescue_repay(stops: u64) {
    let rest = rest_budget();
    let (used, budget) = title_use();
    if budget > rest && repaid(budget, rest, used) == budget {
        return;
    }
    #[cfg(test)]
    tests::at_repay();
    let t = Locked::take();
    // The title stopped again on its own thread since the frame looked: what
    // that rescue gave is not taken back before the title had its use of it.
    // Counted under this lock ([`rescue`]); the next frame sees the stop and
    // begins the two seconds anew.
    if RESCUES[AT_STOP].load(Relaxed) != stops {
        return;
    }
    // The use may have moved before the lock was had: the mark goes with the
    // budget, under the same lock.
    let now = t.budget();
    let to = repaid(now, rest, t.used());
    if to < now {
        t.set_budget(to);
    }
    let back = to <= rest;
    RESCUED_TO.store(if back { 0 } else { to }, Relaxed);
    drop(t);
    if back {
        tracing::info!("streamed memory: the pool's budget is back at {} MB", rest >> 20);
    }
}

/// Effective admission cap for `alloc_map` / `slots_or_drain`: the title's
/// pool `budget`, lowered by [`admission_budget`] when
/// `XIAOHU_LIVE_STREAM_BUDGET=1` or the reactive VRAM governor reports local
/// VRAM excess. When the governor supplies the excess, enforces at least
/// [`AUTO_FLOOR`] so mandatory streaming categories cannot deadlock.
#[inline]
fn effective_budget_for(budget: u64, excess: u64, gov_floor: bool, floor_override: Option<u64>) -> u64 {
    if excess == 0 {
        budget
    } else {
        let mut floor = floor_override.unwrap_or(0);
        if gov_floor {
            floor = floor.max(AUTO_FLOOR);
        }
        admission_budget(budget, excess, floor)
    }
}

#[inline]
fn effective_budget(budget: u64, excess: u64, gov_floor: bool) -> u64 {
    effective_budget_for(budget, excess, gov_floor, stream_budget_floor_bytes())
}

/// What a block was handed out for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// A resource map's virtual chunk: the CPU's.
    Cpu,
    /// A physical chunk: the GPU's.
    Gpu,
}

#[derive(Clone, Copy, Debug)]
struct Block {
    order: u8,
    kind: Kind,
    /// Its first pages that are committed: its chunk's.
    committed: u32,
    /// How many of them the host has committed: all, but while the map they
    /// are handed out in waits for the host ([`Apart`]).
    there: u32,
}

/// A small page: whether it holds GPU chunks, which of its 16 slots are
/// handed out (`used`), and which released slots are held out of reuse while a
/// storage read still overlaps them (`held`, always disjoint from `used`).
#[derive(Clone, Copy, Debug)]
struct Small {
    gpu: bool,
    used: u16,
    held: u16,
    /// The host has committed it: false only while the map that made it waits
    /// for the host ([`Apart`]).
    there: bool,
    /// Its free slots are offered to hand-outs ([`State::index`]): not to
    /// other maps before it is there.
    open: bool,
}

impl Small {
    /// Slots unavailable for new hand-outs: both live and read-held slots.
    #[inline]
    fn occupied(self) -> u16 {
        self.used | self.held
    }
}

/// The longest run of free slots in a small page's bitmap: its start and
/// length.
fn longest_free(used: u16) -> (u32, u32) {
    let (mut best, mut at, mut run) = ((0, 0), 0, 0);
    for slot in 0..16 {
        if used >> slot & 1 == 0 {
            if run == 0 {
                at = slot;
            }
            run += 1;
            if run > best.1 {
                best = (at, run);
            }
        } else {
            run = 0;
        }
    }
    best
}

// Prepared before the title runs. One byte per possible small-page bitmap.
static RUN_LENGTHS: OnceLock<Box<[u8]>> = OnceLock::new();

fn build_run_lengths() -> Box<[u8]> {
    let mut lengths = vec![0u8; 1 << 16];
    for used in (0..u16::MAX).rev() {
        // A run starts at slot zero or fits within slots 1..15. Sliding
        // those slots down and marking the last one occupied gives a larger
        // bitmap whose longest run is already in the table.
        let tail = (used >> 1) | 0x8000;
        lengths[usize::from(used)] = lengths[usize::from(tail)].max(used.trailing_zeros() as u8);
    }
    lengths.into_boxed_slice()
}

/// The first run of `n` free slots in a small page's bitmap.
fn first_fit(used: u16, n: u32) -> Option<u32> {
    let mask = ((1u32 << n) - 1) as u16;
    (0..=16 - n).find(|&slot| used & (mask << slot) == 0)
}

/// `XIAOHU_PAGER_COMMIT_APART` (alias `VICTORY_PAGER_COMMIT_APART`), off
/// until its run: Windows commits a hand-out's pages with the title's pager lock and
/// the allocator's free ([`Apart`]), and takes back after them what the
/// decommit worker has no room for. `0`: under both locks, as before.
pub(crate) fn commit_apart() -> bool {
    #[cfg(test)]
    if let Some(on) = tests::FORCE_COMMIT_APART.get() {
        return on;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_PAGER_COMMIT_APART", "VICTORY_PAGER_COMMIT_APART").unwrap_or(false)
    })
}

/// Whether a freed block the decommit worker has no room for waits for the
/// end of the locks ([`State::take_pending`]) as the warm pool's do. A test
/// that calls [`State`] itself sees the pages go at once, unless it asks.
fn decommit_apart() -> bool {
    #[cfg(test)]
    {
        tests::FORCE_COMMIT_APART.get() == Some(true)
    }
    #[cfg(not(test))]
    {
        commit_apart()
    }
}

/// What a hand-out leaves for the host to do once the locks are free.
struct Later {
    /// Off: each commit is made at once, under the locks.
    on: bool,
    /// The chunk of the map being handed out.
    chunk: usize,
    items: Vec<Making>,
}

/// One call of the host's for the chunk `chunk` of a map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Making {
    chunk: usize,
    what: Make,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Make {
    /// `pages` pages from `page`, not committed, of the block or small page
    /// that begins at page `first`.
    Commit { first: u32, page: u32, pages: u32 },
    /// The pages of `[at, at + len)` that a loaded texture gave up; the rest
    /// of it is committed.
    Again { at: usize, len: usize },
}

impl Later {
    fn new(on: bool) -> Self {
        Later { on, chunk: 0, items: Vec::new() }
    }

    fn push(&mut self, what: Make) {
        self.items.push(Making { chunk: self.chunk, what });
    }

    /// Pages of the block or small page at `first`, taken for this chunk, that
    /// wait for their commit.
    fn missing(&self, first: u32) -> u32 {
        self.items
            .iter()
            .rev()
            .take_while(|m| m.chunk == self.chunk)
            .find_map(|m| match m.what {
                Make::Commit { first: of, pages, .. } if of == first => Some(pages),
                _ => None,
            })
            .unwrap_or(0)
    }
}

/// The buddy allocator over the arena's pages: free blocks by order, each
/// at a page aligned to its size.
struct Buddy {
    free: Vec<BTreeSet<u32>>,
}

impl Buddy {
    fn new(pages: u32) -> Buddy {
        let mut free = vec![BTreeSet::new(); MAX_ORDER + 1];
        let mut at = 0u32;
        while at < pages {
            let order = (0..=MAX_ORDER as u32)
                .rev()
                .find(|&k| at % (1 << k) == 0 && at as u64 + (1u64 << k) <= pages as u64)
                .unwrap_or(0);
            free[order as usize].insert(at);
            at += 1 << order;
        }
        Buddy { free }
    }

    /// A block of 2^`order` pages: the lowest free one that fits.
    fn take(&mut self, order: usize) -> Option<u32> {
        if order > MAX_ORDER {
            return None;
        }
        let (mut k, at) =
            (order..=MAX_ORDER).filter_map(|k| Some((k, *self.free[k].first()?))).min_by_key(|&(_, at)| at)?;
        self.free[k].remove(&at);
        while k > order {
            k -= 1;
            self.free[k].insert(at + (1 << k));
        }
        Some(at)
    }

    fn give(&mut self, mut at: u32, mut order: usize) {
        if order > MAX_ORDER {
            return;
        }
        while order < MAX_ORDER {
            let buddy = at ^ (1 << order);
            if !self.free[order].remove(&buddy) {
                break;
            }
            at = at.min(buddy);
            order += 1;
        }
        self.free[order].insert(at);
    }
}

/// The order of the block for `bytes`: the power of two of pages that holds
/// them (`MAX_ORDER + 1` when it exceeds `MAX_ORDER`).
fn order_for(bytes: u64) -> usize {
    let pages = bytes.div_ceil(PAGE as u64).max(1);
    pages
        .checked_next_power_of_two()
        .map_or(MAX_ORDER + 1, |p| (p.trailing_zeros() as usize).min(MAX_ORDER + 1))
}

/// Rounds `bytes` up to a 64 KiB multiple, or `None` on `u64` overflow.
fn round64k_checked(bytes: u64) -> Option<u64> {
    bytes.checked_add(0xFFFF).map(|n| n & !0xFFFF)
}

fn round64k(bytes: u64) -> u64 {
    round64k_checked(bytes).unwrap_or(!0xFFFF)
}

/// Maximum bytes of freed arena blocks queued for background
/// `VirtualFree(MEM_DECOMMIT)` when `XIAOHU_ASYNC_PAGING=1`, bounding extra
/// temporary RAM commit strictly to 64 MiB.
const MAX_PENDING_DECOMMIT_BYTES: u64 = 64 << 20;

static NEXT_STATE_EPOCH: AtomicU64 = AtomicU64::new(1);
static PENDING_DECOMMIT_COUNT: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy)]
struct DecommitReq {
    epoch: u64,
    base: usize,
    page: u32,
    order: usize,
    committed: u32,
}

struct DecommitQueue {
    pending: Vec<DecommitReq>,
    pending_bytes: u64,
    in_flight: usize,
}

struct DecommitWorker {
    queue: Mutex<DecommitQueue>,
    wake: Condvar,
    done: Condvar,
}

static DECOMMIT_WORKER: OnceLock<Option<&'static DecommitWorker>> = OnceLock::new();

#[inline]
fn async_decommit_enabled() -> bool {
    #[cfg(test)]
    {
        crate::perf_flags::async_paging() || tests::FORCE_ASYNC_DECOMMIT.get()
    }
    #[cfg(not(test))]
    {
        crate::perf_flags::async_paging()
    }
}

#[inline]
fn slot_protect_enabled() -> bool {
    #[cfg(test)]
    {
        tests::FORCE_SLOT_PROTECT.get().unwrap_or_else(crate::perf_flags::pager_slot_protect)
    }
    #[cfg(not(test))]
    {
        crate::perf_flags::pager_slot_protect()
    }
}

#[inline]
fn has_pending_decommits() -> bool {
    PENDING_DECOMMIT_COUNT.load(std::sync::atomic::Ordering::Acquire) > 0
}

fn decommit_worker() -> Option<&'static DecommitWorker> {
    *DECOMMIT_WORKER.get_or_init(|| {
        let worker: &'static DecommitWorker = Box::leak(Box::new(DecommitWorker {
            queue: Mutex::new(DecommitQueue {
                pending: Vec::new(),
                pending_bytes: 0,
                in_flight: 0,
            }),
            wake: Condvar::new(),
            done: Condvar::new(),
        }));
        match std::thread::Builder::new()
            .name("xiaohu-pager-decommit".to_owned())
            .spawn(move || decommit_worker_loop(worker))
        {
            Ok(_) => Some(worker),
            Err(e) => {
                tracing::warn!(error = %e, "streamed memory: failed to spawn async decommit worker; using sync decommit");
                None
            }
        }
    })
}

fn try_enqueue_decommit(epoch: u64, base: usize, page: u32, order: usize, committed: u32) -> bool {
    if !async_decommit_enabled() || committed == 0 {
        return false;
    }
    let bytes = u64::from(committed) * PAGE as u64;
    let Some(worker) = decommit_worker() else {
        return false;
    };
    let mut q = worker.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if q.pending_bytes.saturating_add(bytes) > MAX_PENDING_DECOMMIT_BYTES {
        return false;
    }
    q.pending.push(DecommitReq { epoch, base, page, order, committed });
    q.pending_bytes += bytes;
    PENDING_DECOMMIT_COUNT.fetch_add(1, std::sync::atomic::Ordering::Release);
    worker.wake.notify_one();
    true
}

/// Waits until all queued and in-flight background decommits have returned
/// their blocks to `STATE.buddy`. Must NEVER be called while holding `STATE`.
fn drain_decommits() {
    if !has_pending_decommits() {
        return;
    }
    let Some(Some(worker)) = DECOMMIT_WORKER.get() else {
        return;
    };
    let wait_t0 = crate::perf_flags::hitch_waits().then(std::time::Instant::now);
    let mut q = worker.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut blocked = false;
    while !q.pending.is_empty() || q.in_flight > 0 {
        blocked = true;
        q = worker.done.wait(q).unwrap_or_else(std::sync::PoisonError::into_inner);
    }
    drop(q);
    if blocked && let Some(t0) = wait_t0 {
        crate::hitch_waits::record_wait(
            crate::hitch_waits::WaitKind::Other,
            crate::hitch_waits::WaitSignaller::Unknown,
            (&raw const worker.done) as usize,
            0,
            t0.elapsed(),
        );
    }
}

fn decommit_worker_loop(worker: &'static DecommitWorker) {
    let mut batch: Vec<DecommitReq> = Vec::new();
    loop {
        {
            let mut q = worker.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            while q.pending.is_empty() {
                q = worker.wake.wait(q).unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            batch.clear();
            std::mem::swap(&mut q.pending, &mut batch);
            q.in_flight = batch.len();
        }
        let batch_len = batch.len();
        let mut batch_bytes = 0u64;
        for req in &batch {
            batch_bytes += u64::from(req.committed) * PAGE as u64;
            State::decommit_at(req.base, req.page, req.committed, true);
        }
        {
            let mut g = state();
            if let Some(st) = g.as_mut() {
                for req in batch.drain(..) {
                    if st.epoch == req.epoch && st.base == req.base {
                        st.buddy.give(req.page, req.order);
                    }
                }
            } else {
                batch.clear();
            }
        }
        {
            let mut q = worker.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            q.pending_bytes = q.pending_bytes.saturating_sub(batch_bytes);
            q.in_flight = 0;
            PENDING_DECOMMIT_COUNT.fetch_sub(batch_len, std::sync::atomic::Ordering::Release);
            worker.done.notify_all();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TakePage {
    Page { page: u32, from_warm: bool },
    NeedReclaim,
    Refused(Refusal),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AllocOutcome {
    Addr { addr: usize, from_warm: bool },
    NeedReclaim,
    NeedDrain,
    Refused(Refusal),
}

struct State {
    arena_gen: u64,
    epoch: u64,
    base: usize,
    pages: u32,
    single_reservation: bool,
    buddy: Buddy,
    run_lengths: Option<&'static [u8]>,
    /// Live blocks by first page.
    blocks: BTreeMap<u32, Block>,
    /// Small pages by page, and per class (CPU 0, GPU 1) and longest free
    /// run (1 to 16) the pages that have it.
    small: BTreeMap<u32, Small>,
    runs: [[BTreeSet<u32>; 17]; 2],
    /// Small pages per class (CPU 0, GPU 1) that currently hold one or more
    /// released slots out of reuse while a storage write overlaps them.
    held_small: [BTreeSet<u32>; 2],
    /// Blocks given back while a storage read still wrote them (first
    /// page, order and committed pages): free again once it does not
    /// ([`State::settle`]).
    resting: Vec<(u32, usize, u32)>,
    /// Per-order LIFO cache of committed-but-unused blocks kept warm against
    /// VirtualAlloc/VirtualFree churn under [`cached_warm_cap`] when
    /// `XIAOHU_PAGER_WARM_POOL=1`.
    warm: WarmPool,
    /// Blocks evicted from warm/resting waiting for [`finish_decommits`] outside locks.
    pending_decommits: Vec<PendingDecommit>,
    /// What is handed out, by the allocator's own count: blocks of chunks
    /// (their chunks' bytes rounded to 64 KiB), small pages (64 KiB each).
    counted: u64,
}

impl Drop for State {
    fn drop(&mut self) {
        self.warm.drain_all(&mut self.pending_decommits);
        let runs = coalesce_decommits_with(
            self.base,
            &mut self.pending_decommits,
            self.single_reservation,
            reservation_span,
        );
        self.pending_decommits.clear();
        for run in runs {
            Self::decommit_at(self.base, run.page, run.pages, false);
        }
    }
}

/// Settles resting blocks in place, keeping the vector's allocation for later waits.
fn settle_resting(
    resting: &mut Vec<(u32, usize, u32)>,
    mut written: impl FnMut(u32, usize) -> bool,
    mut release: impl FnMut(u32, usize, u32),
) {
    let mut i = 0;
    while i < resting.len() {
        let (page, order, committed) = resting[i];
        if written(page, order) {
            i += 1;
        } else {
            // Resting ranges are independent; their order does not affect release.
            resting.swap_remove(i);
            release(page, order, committed);
        }
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

impl State {
    fn new(base: usize, pages: u32) -> State {
        let arena_gen = ARENA_GEN.fetch_add(1, Relaxed).saturating_add(1);
        let single_reservation = (pages as usize)
            .checked_mul(PAGE)
            .is_some_and(|len| is_single_reservation(base, len));
        State {
            arena_gen,
            epoch: NEXT_STATE_EPOCH.fetch_add(1, Relaxed),
            base,
            pages,
            single_reservation,
            buddy: Buddy::new(pages),
            run_lengths: RUN_LENGTHS.get().map(Box::as_ref),
            blocks: BTreeMap::new(),
            small: BTreeMap::new(),
            runs: std::array::from_fn(|_| std::array::from_fn(|_| BTreeSet::new())),
            held_small: [BTreeSet::new(), BTreeSet::new()],
            resting: Vec::new(),
            warm: WarmPool::new(),
            pending_decommits: Vec::new(),
            counted: 0,
        }
    }

    fn take_pending(&mut self) -> Option<PendingBatch> {
        if self.pending_decommits.is_empty() {
            return None;
        }
        Some(PendingBatch {
            base: self.base,
            arena_gen: self.arena_gen,
            single_reservation: self.single_reservation,
            items: std::mem::take(&mut self.pending_decommits),
            _guard: DecommitGuard::acquire(),
        })
    }

    fn drain_warm_to_pending(&mut self) {
        let drained = self.warm.drain_all(&mut self.pending_decommits);
        if drained > 0 {
            add(WARM_EVICTED, drained);
            WARM_EVICTED_TOTAL.fetch_add(drained, Relaxed);
        }
    }

    /// Re-absorbs a queued out-of-lock shrinking tail trim belonging to `(page, order, committed)`
    /// when a failing map rolls back within the same `STATE` lock acquisition.
    fn absorb_pending_tail(&mut self, page: u32, order: usize, committed: u32) -> u32 {
        let Some(tail_start) = page.checked_add(committed) else {
            return committed;
        };
        let block_end = page.saturating_add(1u32 << order);
        let Some(idx) = self.pending_decommits.iter().position(|item| {
            item.order.is_none()
                && item.page == tail_start
                && item.page.checked_add(item.committed).is_some_and(|end| end <= block_end)
        }) else {
            return committed;
        };
        let tail = self.pending_decommits.swap_remove(idx);
        committed.saturating_add(tail.committed)
    }

    fn release_or_stage(&mut self, page: u32, order: usize, committed: u32, warm_cap: u64) {
        if committed == 0 {
            self.buddy.give(page, order);
            return;
        }
        self.warm.evict_over(warm_cap, &mut self.pending_decommits);
        let block_bytes = u64::from(committed).saturating_mul(PAGE as u64);
        if warm_cap == 0 || block_bytes > warm_cap {
            self.pending_decommits.push(PendingDecommit {
                page,
                order: Some(order),
                committed,
            });
            return;
        }
        while self.warm.bytes().saturating_add(block_bytes) > warm_cap {
            if !self.warm.evict_oldest(&mut self.pending_decommits) {
                break;
            }
        }
        if !self.warm.push(page, order, committed) {
            self.pending_decommits.push(PendingDecommit {
                page,
                order: Some(order),
                committed,
            });
        }
    }

    fn address(&self, page: u32) -> usize {
        self.base.saturating_add((page as usize).saturating_mul(PAGE))
    }

    /// The arena page of `address`, if it lies in the arena.
    fn page_of(&self, address: usize) -> Option<u32> {
        let off = address.checked_sub(self.base)?;
        let page = u32::try_from(off / PAGE).ok()?;
        (page < self.pages).then_some(page)
    }

    /// Whether a storage read still writes the block of 2^`order` pages at
    /// `page`. Asks the scheduler's destination index with the allocator's
    /// lock held: counted, with its time.
    fn written(&self, page: u32, order: usize) -> bool {
        Self::written_at(self.base, page, order)
    }

    fn written_at(base: usize, page: u32, order: usize) -> bool {
        let at = base.saturating_add((page as usize).saturating_mul(PAGE));
        let len = u32::try_from(order).ok().and_then(|o| PAGE.checked_shl(o)).unwrap_or(usize::MAX);
        #[cfg(test)]
        if let Some(written) = tests::check_in_flight_override(at, len) {
            add(IN_FLIGHT_ASKS, 1);
            return written;
        }
        let Some(f) = IN_FLIGHT.get() else { return false };
        let started = std::time::Instant::now();
        let written = f(at, len);
        add(IN_FLIGHT_ASKS, 1);
        add(IN_FLIGHT_NS, started.elapsed().as_nanos() as u64);
        written
    }

    fn written_bytes(&self, start: usize, len: usize) -> bool {
        #[cfg(test)]
        if let Some(written) = tests::check_in_flight_override(start, len) {
            add(IN_FLIGHT_ASKS, 1);
            return written;
        }
        let Some(f) = IN_FLIGHT.get() else { return false };
        let started = std::time::Instant::now();
        let written = f(start, len);
        add(IN_FLIGHT_ASKS, 1);
        add(IN_FLIGHT_NS, started.elapsed().as_nanos() as u64);
        written
    }

    /// Returns `true` when every 64 KiB page spanned by `[start, end)` is
    /// currently live and committed in `blocks` or `small` (never in `warm`,
    /// `resting`, `pending_decommits`, or `buddy`).
    fn is_live_committed_range(&self, start: usize, end: usize) -> bool {
        if start >= end {
            return false;
        }
        let Some(first_page) = self.page_of(start) else {
            return false;
        };
        let Some(last_page) = self.page_of(end - 1) else {
            return false;
        };
        let mut p = first_page;
        while p <= last_page {
            if let Some((&b_page, b)) = self.blocks.range(..=p).next_back() {
                let committed_end = b_page.saturating_add(b.there);
                if p < committed_end {
                    p = committed_end;
                    continue;
                }
            }
            if self.small.get(&p).is_some_and(|s| s.there) {
                p += 1;
                continue;
            }
            return false;
        }
        true
    }

    /// A block nothing holds any more, its first `committed` pages
    /// committed, enters the bounded warm pool (or deferred decommit list if
    /// over cap) when `warm_cap` is `Some`, else uses the default async/sync
    /// decommit path — unless a storage read still writes it, in which case it
    /// rests as it is.
    fn give_with_cap(&mut self, page: u32, order: usize, committed: u32, warm_cap: Option<u64>) {
        if self.written(page, order) {
            self.resting.push((page, order, committed));
            add(RESTED, 1);
        } else if let Some(cap) = warm_cap {
            self.release_or_stage(page, order, committed, cap);
        } else if !try_enqueue_decommit(self.epoch, self.base, page, order, committed) {
            if committed != 0 && decommit_apart() {
                self.pending_decommits.push(PendingDecommit { page, order: Some(order), committed });
            } else {
                self.decommit(page, committed);
                self.buddy.give(page, order);
            }
        }
    }

    /// The resting blocks whose reads are done go back to the free ones
    /// (default path when `XIAOHU_PAGER_WARM_POOL` is off).
    fn settle(&mut self) {
        let base = self.base;
        let epoch = self.epoch;
        let (resting, buddy, pending) = (&mut self.resting, &mut self.buddy, &mut self.pending_decommits);
        settle_resting(
            resting,
            |page, order| Self::written_at(base, page, order),
            |page, order, committed| {
                if !try_enqueue_decommit(epoch, base, page, order, committed) {
                    if committed != 0 && decommit_apart() {
                        pending.push(PendingDecommit { page, order: Some(order), committed });
                    } else {
                        Self::decommit_at(base, page, committed, false);
                        buddy.give(page, order);
                    }
                }
            },
        );
    }

    /// Settles completed resting blocks without evicting existing warm entries before
    /// [`take_pages`] checks `warm.pop_for(needed_order, ...)`.
    fn settle_for_take(&mut self, needed_order: usize, warm_cap: u64) {
        let base = self.base;
        let mut ready = Vec::new();
        settle_resting(
            &mut self.resting,
            |page, order| Self::written_at(base, page, order),
            |page, order, committed| ready.push((page, order, committed)),
        );
        for (page, r_order, committed) in ready {
            if committed == 0 {
                self.buddy.give(page, r_order);
            } else if (warm_cap == 0 || u64::from(committed).saturating_mul(PAGE as u64) > warm_cap)
                && r_order != needed_order
            {
                // One the pool has no room for: in it, it would push out every
                // block that is there before it goes itself.
                self.pending_decommits.push(PendingDecommit {
                    page,
                    order: Some(r_order),
                    committed,
                });
            } else if !self.warm.push(page, r_order, committed) {
                self.pending_decommits.push(PendingDecommit {
                    page,
                    order: Some(r_order),
                    committed,
                });
            }
        }
    }

    fn take_pages(
        &mut self,
        order: usize,
        needed_committed: u32,
        warm_cap: u64,
        allow_reclaim: bool,
        prior_warm_used: bool,
        later: &mut Later,
    ) -> TakePage {
        self.settle_for_take(order, warm_cap);
        let popped = self.warm.pop_for(order, needed_committed);
        self.warm.evict_over(warm_cap, &mut self.pending_decommits);
        if let Some((page, had_committed)) = popped {
            add(WARM_HITS, 1);
            let reuse_pages = had_committed.min(needed_committed);
            let reuse_addr = self.address(page);
            let reuse_bytes = (reuse_pages as usize).saturating_mul(PAGE);
            if let Err(error) = recommit_or_later(reuse_addr, reuse_bytes, later) {
                self.pending_decommits.push(PendingDecommit {
                    page,
                    order: Some(order),
                    committed: had_committed,
                });
                let why = commit_refused(reuse_addr, reuse_bytes, &error);
                if why == Refusal::CommitLimit && allow_reclaim {
                    return TakePage::NeedReclaim;
                }
                return TakePage::Refused(why);
            }
            if had_committed < needed_committed {
                let missing = needed_committed - had_committed;
                if let Err(why) = self.commit_or_later(page, page + had_committed, missing, later) {
                    self.pending_decommits.push(PendingDecommit {
                        page,
                        order: Some(order),
                        committed: had_committed,
                    });
                    if why == Refusal::CommitLimit && allow_reclaim {
                        return TakePage::NeedReclaim;
                    }
                    return TakePage::Refused(why);
                }
            } else if had_committed > needed_committed {
                // Stage trailing pages for out-of-lock VirtualFree before returning from alloc_map.
                self.pending_decommits.push(PendingDecommit {
                    page: page + needed_committed,
                    order: None,
                    committed: had_committed - needed_committed,
                });
            }
            return TakePage::Page { page, from_warm: true };
        }
        add(WARM_MISSES, 1);
        let Some(page) = self.buddy.take(order) else {
            let fits_arena = u32::try_from(order)
                .ok()
                .and_then(|o| 1u32.checked_shl(o))
                .is_some_and(|pages| pages <= self.pages);
            let has_reclaimable = prior_warm_used
                || !self.warm.is_empty()
                || self.pending_decommits.iter().any(|p| p.order.is_some());
            if allow_reclaim && fits_arena && has_reclaimable {
                return TakePage::NeedReclaim;
            }
            return TakePage::Refused(Refusal::Room);
        };
        if let Err(why) = self.commit_or_later(page, page, needed_committed, later) {
            self.buddy.give(page, order);
            let has_reclaimable_commit = prior_warm_used
                || !self.warm.is_empty()
                || !self.pending_decommits.is_empty();
            if why == Refusal::CommitLimit && allow_reclaim && has_reclaimable_commit {
                return TakePage::NeedReclaim;
            }
            return TakePage::Refused(why);
        }
        TakePage::Page { page, from_warm: false }
    }

    /// [`State::commit`] of `pages` pages from `page`, of the block or small
    /// page at `first`, or a note of it for the end of the locks.
    fn commit_or_later(&self, first: u32, page: u32, pages: u32, later: &mut Later) -> Result<(), Refusal> {
        if later.on {
            later.push(Make::Commit { first, page, pages });
            return Ok(());
        }
        self.commit(page, pages)
    }

    /// The blocks and small pages whose commits `items` are: all there and
    /// open to others (`made`), or their free slots kept from other maps.
    fn set_made(&mut self, items: &[Making], made: bool) {
        for m in items {
            let Make::Commit { first, .. } = m.what else {
                continue;
            };
            if let Some(mut s) = self.small.get(&first).copied() {
                s.open = made;
                s.there |= made;
                self.set_small(first, s);
            } else if made && let Some(b) = self.blocks.get_mut(&first) {
                b.there = b.committed;
            }
        }
    }

    /// Commits `pages` pages from `page`, which a hand-out takes from the
    /// free ones (none of them committed); the refusal's kind if the host
    /// refused ([`commit_refused`]).
    fn commit(&self, page: u32, pages: u32) -> Result<(), Refusal> {
        Self::commit_at(self.base, page, pages, false)
    }

    /// [`State::commit`] in the arena at `base`. With no lock held
    /// (`unlocked`) a refusal at the commit limit is not taken at once: what
    /// the decommit worker has goes back first, and the commit is tried again.
    fn commit_at(base: usize, page: u32, pages: u32, unlocked: bool) -> Result<(), Refusal> {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, PAGE_READWRITE, VirtualAlloc};
        let _zone = xiaohu_tracy::zone_fine!("streamed: arena pages committed");
        let started = std::time::Instant::now();
        let Some(len) = (pages as usize).checked_mul(PAGE).filter(|&n| n != 0) else {
            return Err(Refusal::Room);
        };
        let Some(at) = (page as usize).checked_mul(PAGE).and_then(|off| base.checked_add(off)) else {
            return Err(Refusal::Room);
        };
        #[cfg(test)]
        if let Some(error) = tests::forced_commit_error() {
            return Err(commit_refused(at, len, &error));
        }
        let _hitch = crate::hitch::PagingSub::Commit.enter();
        let ask = || {
            // SAFETY: inside the arena's reservation, which is ours.
            let done = unsafe { VirtualAlloc(at as *const _, len, MEM_COMMIT, PAGE_READWRITE) };
            // Read before anything else can set the thread's last error.
            if done.is_null() { Err(std::io::Error::last_os_error()) } else { Ok(()) }
        };
        let asked = if unlocked {
            retry_at_commit_limit(ask, std::io::Error::raw_os_error, || {
                drain_decommits();
                std::thread::yield_now();
            })
        } else {
            ask()
        };
        add(SYSTEM_NS, started.elapsed().as_nanos() as u64);
        if let Err(error) = asked {
            return Err(commit_refused(at, len, &error));
        }
        add(COMMITS, 1);
        COMMITTED.fetch_add(len as u64, Relaxed);
        clear_placed_range(at, at + len);
        Ok(())
    }

    /// The `pages` committed pages from `page`, of a block that goes back
    /// to the free ones, go back to the system via one `VirtualFree(..., MEM_DECOMMIT)`
    /// syscall. Increments [`DECOMMITS`] by 1 (syscall count, not page or pre-coalesce
    /// block count) while subtracting the newly freed bytes from [`COMMITTED`]. Refused
    /// (said): they stay committed and counted, a later hand-out's commit finds them so,
    /// and the count of committed bytes runs high by them from then on.
    fn decommit(&self, page: u32, pages: u32) {
        Self::decommit_at(self.base, page, pages, false);
    }

    fn decommit_at(base: usize, page: u32, pages: u32, background: bool) {
        use windows_sys::Win32::System::Memory::{MEM_DECOMMIT, VirtualFree};
        let _zone = xiaohu_tracy::zone_fine!("streamed: arena pages decommitted");
        let started = std::time::Instant::now();
        let Some(len) = (pages as usize).checked_mul(PAGE).filter(|&n| n != 0) else {
            return;
        };
        let Some(at) = (page as usize).checked_mul(PAGE).and_then(|off| base.checked_add(off)) else {
            return;
        };
        let Some(end) = at.checked_add(len) else {
            return;
        };
        let free_claim = begin_free_placed_range(at, end);
        // SAFETY: pages of the arena's reservation that nothing is handed
        // out in and no storage read writes (`give`, `settle`). Any in-flight
        // VEH recommit on these pages has been drained and blocked via PAGE_FREEING.
        let _hitch = if background {
            crate::hitch::PagingSub::DecommitBg.enter()
        } else {
            crate::hitch::PagingSub::Decommit.enter()
        };
        let done = unsafe { VirtualFree(at as *mut _, len, MEM_DECOMMIT) } != 0;
        add(SYSTEM_NS, started.elapsed().as_nanos() as u64);
        if !done {
            if let Some((map, claim)) = free_claim {
                map.finish_free_range(claim, false, &PLACED_DECOMMITTED_NOW);
            }
            tracing::error!(
                at = format_args!("{at:#x}"),
                len = format_args!("{len:#x}"),
                error = std::io::Error::last_os_error().to_string(),
                "streamed memory: the host refused to decommit pages of the arena; they stay committed"
            );
            return;
        }
        add(DECOMMITS, 1);
        let cleared = if let Some((map, claim)) = free_claim {
            map.finish_free_range(claim, true, &PLACED_DECOMMITTED_NOW)
        } else {
            clear_placed_range(at, end)
        };
        COMMITTED.fetch_sub((len as u64).saturating_sub(cleared), Relaxed);
    }

    /// A block that holds `bytes`, handed out as `kind`: it counts `bytes`
    /// (a multiple of 64 KiB). Refused (counted): why.
    fn block_with_cap(
        &mut self,
        bytes: u64,
        kind: Kind,
        warm_cap: Option<u64>,
        allow_reclaim: bool,
        prior_warm_used: bool,
        later: &mut Later,
    ) -> AllocOutcome {
        if bytes == 0 {
            refuse(Refusal::Room, 0);
            return AllocOutcome::Refused(Refusal::Room);
        }
        let order = order_for(bytes);
        if order > MAX_ORDER {
            refuse(Refusal::Room, round64k(bytes));
            return AllocOutcome::Refused(Refusal::Room);
        }
        let Some(rounded) = round64k_checked(bytes) else {
            refuse(Refusal::Room, round64k(bytes));
            return AllocOutcome::Refused(Refusal::Room);
        };
        let Some(committed) = u32::try_from(rounded / PAGE as u64).ok() else {
            refuse(Refusal::Room, rounded);
            return AllocOutcome::Refused(Refusal::Room);
        };
        let (page, from_warm) = if let Some(cap) = warm_cap {
            match self.take_pages(order, committed, cap, allow_reclaim, prior_warm_used, later) {
                TakePage::Page { page, from_warm } => (page, from_warm),
                TakePage::NeedReclaim => return AllocOutcome::NeedReclaim,
                TakePage::Refused(why) => {
                    refuse(why, rounded);
                    return AllocOutcome::Refused(why);
                }
            }
        } else {
            self.settle();
            let Some(page) = self.buddy.take(order) else {
                if allow_reclaim && (has_pending_decommits() || !self.pending_decommits.is_empty()) {
                    return AllocOutcome::NeedDrain;
                }
                refuse(Refusal::Room, rounded);
                return AllocOutcome::Refused(Refusal::Room);
            };
            if let Err(why) = self.commit_or_later(page, page, committed, later) {
                self.buddy.give(page, order);
                refuse(why, rounded);
                return AllocOutcome::Refused(why);
            }
            (page, false)
        };
        let there = committed.saturating_sub(later.missing(page));
        self.blocks.insert(page, Block { order: order as u8, kind, committed, there });
        self.counted = self.counted.saturating_add(rounded);
        AllocOutcome::Addr { addr: self.address(page), from_warm }
    }

    /// Gives back the block at `address` that was handed out as `kind` for
    /// `bytes`: its bytes counted, or None (said) if no such block is live.
    fn unblock_with_cap(
        &mut self,
        address: usize,
        bytes: u64,
        kind: Kind,
        what: &str,
        warm_cap: Option<u64>,
    ) -> Option<Block> {
        let page = self.page_of(address).filter(|&p| self.address(p) == address);
        let Some((page, b)) = page.and_then(|p| Some((p, *self.blocks.get(&p)?))) else {
            breach(format_args!("{what}: {address:#x}+{bytes:#x} is no block handed out; nothing is given back"));
            return None;
        };
        if b.kind != kind
            || round64k_checked(bytes).is_none_or(|rounded| rounded == 0 || ((PAGE as u64) << b.order) < rounded)
        {
            breach(format_args!(
                "{what}: {address:#x}+{bytes:#x} does not match the block handed out there ({:?}, {:#x} bytes); \
                 nothing is given back",
                b.kind,
                PAGE << b.order
            ));
            return None;
        }
        // Lock order: pager then pieces. Finish any deferred vertex copy
        // and invalidate its identity before decommitting or reusing the block.
        crate::pieces::released(address, PAGE << b.order);
        self.blocks.remove(&page);
        let full_committed = if warm_cap.is_some() {
            self.absorb_pending_tail(page, b.order as usize, b.there)
        } else {
            b.there
        };
        self.give_with_cap(page, b.order as usize, full_committed, warm_cap);
        let committed_bytes = u64::from(b.committed).saturating_mul(PAGE as u64);
        self.counted = self.counted.saturating_sub(committed_bytes);
        crate::rt::released(address, PAGE << b.order);
        Some(b)
    }

    fn index(&mut self, page: u32, s: Small, on: bool) {
        if !s.open {
            return;
        }
        let occ = s.occupied();
        let run = match self.run_lengths {
            Some(lengths) => usize::from(lengths[usize::from(occ)]),
            None if occ == u16::MAX => 0,
            None => longest_free(occ).1 as usize,
        };
        if run == 0 {
            return;
        }
        let set = &mut self.runs[usize::from(s.gpu)][run];
        if on {
            set.insert(page);
        } else {
            set.remove(&page);
        }
    }

    fn set_small(&mut self, page: u32, s: Small) {
        debug_assert_eq!(s.used & s.held, 0);
        if let Some(old) = self.small.insert(page, s) {
            self.index(page, old, false);
            if old.held != 0 && s.held == 0 {
                self.held_small[usize::from(old.gpu)].remove(&page);
            }
        }
        if s.held != 0 {
            self.held_small[usize::from(s.gpu)].insert(page);
        }
        self.index(page, s, true);
    }

    /// Re-checks held 4 KiB slots in small pages of class `gpu` and releases
    /// any slot that no in-flight storage read overlaps anymore.
    fn settle_held_small(&mut self, gpu: bool) {
        let class = usize::from(gpu);
        if self.held_small[class].is_empty() {
            return;
        }
        let pages: Vec<u32> = self.held_small[class].iter().copied().collect();
        for page in pages {
            let Some(mut s) = self.small.get(&page).copied() else {
                self.held_small[class].remove(&page);
                continue;
            };
            let mut still_held = 0u16;
            let mut rem = s.held;
            let page_base = self.address(page);
            while rem != 0 {
                let start = rem.trailing_zeros();
                let run_len = (rem >> start).trailing_ones();
                let run_mask = (((1u32 << run_len) - 1) as u16) << start;
                rem &= !run_mask;
                let run_addr = page_base + start as usize * SLOT;
                if !self.written_bytes(run_addr, run_len as usize * SLOT) {
                    continue;
                }
                if run_len == 1 {
                    still_held |= run_mask;
                    continue;
                }
                for slot in start..start + run_len {
                    if self.written_bytes(page_base + slot as usize * SLOT, SLOT) {
                        still_held |= 1u16 << slot;
                    }
                }
            }
            if still_held != s.held {
                let released = u64::from((s.held & !still_held).count_ones());
                SLOTS_HELD_SETTLED_EVER.fetch_add(released, Relaxed);
                s.held = still_held;
                self.set_small(page, s);
            }
        }
    }

    fn held_slot_count(&self) -> usize {
        self.held_small
            .iter()
            .flat_map(|set| set.iter())
            .filter_map(|p| self.small.get(p))
            .map(|s| s.held.count_ones() as usize)
            .sum()
    }

    /// `n` slots (1 to 16) in a small page of the class, from an existing
    /// page if one has them; a new page adds 64 KiB to the title's count,
    /// leaving room for the blocks charged when the map succeeds. Refused
    /// (counted): why.
    #[allow(clippy::too_many_arguments)]
    fn slots_with_cap(
        &mut self,
        t: &Locked,
        n: u32,
        gpu: bool,
        blocks: u64,
        excess: u64,
        gov_floor: bool,
        warm_cap: Option<u64>,
        allow_reclaim: bool,
        prior_warm_used: bool,
        settled_held: &mut [bool; 2],
        later: &mut Later,
    ) -> AllocOutcome {
        let asked = u64::from(n) * SLOT as u64;
        if n <= 15 {
            let class = usize::from(gpu);
            let mut found = (n as usize..=16)
                .filter_map(|run| self.runs[class][run].first().copied())
                .min();
            // Only ask about read-held slots when this class would otherwise
            // need a new 64 KiB page, at most once per class per map attempt.
            if found.is_none()
                && !settled_held[class]
                && !self.held_small[class].is_empty()
            {
                settled_held[class] = true;
                self.settle_held_small(gpu);
                found = (n as usize..=16)
                    .filter_map(|run| self.runs[class][run].first().copied())
                    .min();
            }
            if let Some(page) = found {
                let mut s = self.small[&page];
                let slot = first_fit(s.occupied(), n).expect("a page indexed by its longest free run has it");
                let addr = self.address(page) + slot as usize * SLOT;
                if let Err(error) = recommit_or_later(addr, asked as usize, later) {
                    let why = commit_refused(addr, asked as usize, &error);
                    // Only the warm pool has memory to give back and a second
                    // try; without it the title must be told (`starve`).
                    if why == Refusal::CommitLimit && allow_reclaim && warm_cap.is_some() {
                        return AllocOutcome::NeedReclaim;
                    }
                    refuse(why, asked);
                    return AllocOutcome::Refused(why);
                }
                s.used |= (((1u32 << n) - 1) as u16) << slot;
                self.set_small(page, s);
                return AllocOutcome::Addr {
                    addr,
                    from_warm: false,
                };
            }
        }
        let cap = effective_budget(t.budget(), excess, gov_floor);
        // The estimate can share a page between CPU and GPU slots. The
        // actual pages cannot. Charge each new page alongside the map's
        // still uncounted blocks; only a lowered budget with the loan switch
        // on (and no VRAM excess) may be lent.
        let may_lend = stream_budget_loan_enabled() && LOWERED.load(Relaxed) != 0 && excess == 0;
        let fits = blocks.checked_add(PAGE as u64).is_some_and(|charge| {
            t.used().checked_add(charge).is_some_and(|next| next <= cap)
                || (may_lend && t.lend(charge))
        });
        if !fits {
            refuse(Refusal::Budget, asked);
            return AllocOutcome::Refused(Refusal::Budget);
        }
        let (page, from_warm) = if let Some(wcap) = warm_cap {
            match self.take_pages(0, 1, wcap, allow_reclaim, prior_warm_used, later) {
                TakePage::Page { page, from_warm } => (page, from_warm),
                TakePage::NeedReclaim => return AllocOutcome::NeedReclaim,
                TakePage::Refused(why) => {
                    refuse(why, asked);
                    return AllocOutcome::Refused(why);
                }
            }
        } else {
            self.settle();
            let Some(page) = self.buddy.take(0) else {
                if allow_reclaim && (has_pending_decommits() || !self.pending_decommits.is_empty()) {
                    return AllocOutcome::NeedDrain;
                }
                refuse(Refusal::Room, asked);
                return AllocOutcome::Refused(Refusal::Room);
            };
            if let Err(why) = self.commit_or_later(page, page, 1, later) {
                self.buddy.give(page, 0);
                refuse(why, asked);
                return AllocOutcome::Refused(why);
            }
            (page, false)
        };
        t.set_used(t.used().saturating_add(PAGE as u64));
        self.counted = self.counted.saturating_add(PAGE as u64);
        // Open to this map's other chunks at once, to other maps once it is there.
        let there = later.missing(page) == 0;
        self.set_small(page, Small { gpu, used: ((1u32 << n) - 1) as u16, held: 0, there, open: true });
        add(SMALL_PAGES, 1);
        AllocOutcome::Addr { addr: self.address(page), from_warm }
    }

    /// Gives back `n` slots from `address` (the title's
    /// `xmem_pager_free_small`): a page handed out as a one-page block
    /// becomes a small page first, all of its slots handed out; a small page
    /// emptied goes back, and takes 64 KiB from the title's count. Returns the
    /// resulting contiguous free slot run on the touched small-page class.
    ///
    /// When `check_in_flight` is true (a live release or trim, not a rollback
    /// of a refused map that the title never saw) and a sibling keeps the page
    /// alive, released slots overlapped by an in-flight DirectStorage write are
    /// kept in `Small::held` instead of re-entering `self.runs` until the write
    /// finishes.
    fn unslot_with_cap(
        &mut self,
        t: &Locked,
        address: usize,
        n: u32,
        what: &str,
        warm_cap: Option<u64>,
        check_in_flight: bool,
        reap: &mut crate::texevents::UnmapReap,
    ) -> FreedSlots {
        let Some(page) = self.page_of(address) else {
            breach(format_args!("{what}: {address:#x} is outside the arena; nothing is given back"));
            return FreedSlots::default();
        };
        let slot = address
            .checked_sub(self.address(page))
            .and_then(|off| u32::try_from(off / SLOT).ok());
        if n == 0 || address % SLOT != 0 || slot.is_none_or(|s| s.checked_add(n).is_none_or(|end| end > 16)) {
            breach(format_args!(
                "{what}: {n} slots from {address:#x} do not lie in one small page; nothing is given back"
            ));
            return FreedSlots::default();
        }
        let slot = slot.expect("slot verified above");
        if !self.small.contains_key(&page) {
            match self.blocks.get(&page) {
                Some(b) if b.order == 0 => {
                    let gpu = b.kind == Kind::Gpu;
                    self.blocks.remove(&page);
                    // Its 64 KiB stay counted, as the small page's.
                    self.set_small(page, Small { gpu, used: u16::MAX, held: 0, there: true, open: true });
                    add(MADE_SMALL, 1);
                }
                _ => {
                    breach(format_args!(
                        "{what}: {n} slots from {address:#x}, a page that is no small page; nothing is given back"
                    ));
                    return FreedSlots::default();
                }
            }
        }
        let mut s = self.small[&page];
        let mask = (((1u32 << n) - 1) as u16) << slot;
        if s.used & mask != mask {
            breach(format_args!(
                "{what}: {n} slots from {address:#x}, of which some were not handed out (page {:#06x}); nothing is \
                 given back",
                s.used
            ));
            return FreedSlots::default();
        }
        // As in unblock, wait for the copy before publishing free slots.
        crate::pieces::released(address, n as usize * SLOT);
        crate::rt::released(address, n as usize * SLOT);
        s.used &= !mask;
        if s.used != 0 {
            // Asked with the protection off as well, which then only counts:
            // each such slot can be given to another resource and lose its
            // bytes to the read (`say_slots_under_read`).
            if check_in_flight {
                SLOTS_PROTECT_CHECKS_EVER.fetch_add(1, Relaxed);
                if self.written_bytes(address, n as usize * SLOT) {
                    SLOTS_UNDER_READ_EVER.fetch_add(u64::from(n), Relaxed);
                    if slot_protect_enabled() {
                        s.held |= mask;
                        add(SLOTS_HELD, u64::from(n));
                        self.set_small(page, s);
                        return FreedSlots::default();
                    }
                }
            }
            self.set_small(page, s);
            return FreedSlots::single(s.gpu, longest_free(s.occupied()).1);
        }
        self.index(page, self.small[&page], false);
        self.held_small[usize::from(s.gpu)].remove(&page);
        self.small.remove(&page);
        self.give_with_cap(page, 0, u32::from(s.there), warm_cap);
        t.set_used(t.used().saturating_sub(PAGE as u64));
        self.counted = self.counted.saturating_sub(PAGE as u64);
        add(SMALL_EMPTIED, 1);
        // The title's pager unmaps it for both processors.
        let at = self.address(page);
        reap.extend(crate::texevents::unmapped(at, PAGE));
        FreedSlots::single(s.gpu, MAX_REUSABLE_SLOTS as u32)
    }

    #[cfg(test)]
    fn block_or_drain(&mut self, bytes: u64, kind: Kind, allow_drain: bool) -> Result<usize, Refusal> {
        match self.block_with_cap(bytes, kind, None, allow_drain, false, &mut Later::new(false)) {
            AllocOutcome::Addr { addr, .. } => Ok(addr),
            AllocOutcome::Refused(why) => Err(why),
            AllocOutcome::NeedReclaim | AllocOutcome::NeedDrain => Err(Refusal::Room),
        }
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn slots_or_drain(
        &mut self,
        t: &Locked,
        n: u32,
        gpu: bool,
        blocks: u64,
        excess: u64,
        gov_floor: bool,
        allow_drain: bool,
    ) -> Result<usize, Refusal> {
        let mut settled_held = [false; 2];
        let mut now = Later::new(false);
        match self
            .slots_with_cap(t, n, gpu, blocks, excess, gov_floor, None, allow_drain, false, &mut settled_held, &mut now)
        {
            AllocOutcome::Addr { addr, .. } => Ok(addr),
            AllocOutcome::Refused(why) => Err(why),
            AllocOutcome::NeedReclaim | AllocOutcome::NeedDrain => Err(Refusal::Room),
        }
    }

    #[cfg(test)]
    fn unslot(
        &mut self,
        t: &Locked,
        address: usize,
        n: u32,
        what: &str,
        reap: &mut crate::texevents::UnmapReap,
    ) -> FreedSlots {
        self.unslot_with_cap(t, address, n, what, None, true, reap)
    }
}

/// Why a hand-out was refused, for its count ([`refuse`]) and for what the
/// map's refusal tells the title ([`alloc_map_locked`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refusal {
    /// The title's budget has no room for it.
    Budget,
    /// The arena has no free range for it, or the host refused its commit
    /// for a reason other than the commit limit.
    Room,
    /// The host refused its commit at the system's commit limit
    /// (`xiaohu_core::commit`).
    CommitLimit,
}

/// Whether the first commit refused at the limit was said ([`commit_refused`]).
static COMMIT_LIMIT_SAID: AtomicBool = AtomicBool::new(false);

/// A commit of the arena's `[at, at + len)` the host refused with `error`:
/// said, and recorded for the crash report at the commit limit. The first
/// refusal at the limit is said in full; the rest are counted in the
/// refusals line ([`refusals_line`]).
fn commit_refused(at: usize, len: usize, error: &std::io::Error) -> Refusal {
    use xiaohu_core::commit;
    if !commit::is_commitment_limit(error) {
        tracing::error!(
            at = format_args!("{at:#x}"),
            len = format_args!("{len:#x}"),
            error = error.to_string(),
            "streamed memory: the host refused to commit pages of the arena; the hand-out is refused"
        );
        return Refusal::Room;
    }
    commit::record_failure(commit::Subsystem::Pager, at, len, commit::ERROR_COMMITMENT_LIMIT);
    if !COMMIT_LIMIT_SAID.swap(true, Relaxed) {
        let figures = commit::system_commit_mib();
        tracing::error!(
            at = format_args!("{at:#x}"),
            len = format_args!("{len:#x}"),
            error = error.to_string(),
            committed_mib = figures.map(|f| f.committed_mib),
            limit_mib = figures.map(|f| f.limit_mib),
            "streamed memory: Windows refused to commit pages of the arena at its commit limit; the hand-out is \
             refused and the title told to evict streamed data. Close other applications, free disk space on the \
             page file drive, or increase the Windows paging file size (said once; further refusals are counted \
             in the refusals line)"
        );
    }
    Refusal::CommitLimit
}

/// A chunk of a resource map, 24 bytes from +16: `{source, destination,
/// size}`; the virtual chunks first.
///
/// # Safety
/// `map` is a live resource map with at least `i + 1` chunks.
unsafe fn chunk(map: *mut u8, i: usize) -> *mut u64 {
    // SAFETY: by the contract.
    unsafe { map.add(16 + 24 * i).cast::<u64>() }
}

/// Maximum contiguous slot run that can fit inside an already-charged small
/// page. A 16-slot request (`61441` bytes) always needs a fresh 64 KiB page
/// and therefore waits on [`BUDGET_FREE`] rather than slot releases.
const MAX_REUSABLE_SLOTS: usize = 15;
const REFUSAL_KINDS: usize = 1 + 2 * MAX_REUSABLE_SLOTS;

/// Largest contiguous free slot run left in a small page touched by
/// [`free_map`], split by CPU (`gpu = false`) and GPU (`gpu = true`) class.
#[derive(Clone, Copy, Default)]
struct FreedSlots {
    cpu_run: u32,
    gpu_run: u32,
}

impl FreedSlots {
    fn single(gpu: bool, run: u32) -> Self {
        if gpu {
            Self { cpu_run: 0, gpu_run: run }
        } else {
            Self { cpu_run: run, gpu_run: 0 }
        }
    }

    fn merge(&mut self, other: Self) {
        self.cpu_run = self.cpu_run.max(other.cpu_run);
        self.gpu_run = self.gpu_run.max(other.gpu_run);
    }
}

/// Generation and condvar family woken by [`free_map`] after releasing the
/// title's pager lock. Keeping separate signals for budget headroom and
/// per-class/per-run small-page slot availability stops unrelated slot churn
/// from waking or resetting budget-refused or other-class retries.
struct FreeSignal<const N: usize> {
    generations: [AtomicU64; N],
    waiters: [AtomicUsize; N],
    wait: (Mutex<u64>, Condvar),
}

impl<const N: usize> FreeSignal<N> {
    const fn new() -> Self {
        Self {
            generations: [const { AtomicU64::new(0) }; N],
            waiters: [const { AtomicUsize::new(0) }; N],
            wait: (Mutex::new(0), Condvar::new()),
        }
    }

    fn epoch(&self, idx: usize) -> u64 {
        self.generations[idx].load(Ordering::Acquire)
    }

    fn notify_up_to(&self, count: usize) {
        let limit = count.min(N);
        if limit == 0 {
            return;
        }
        let mut last = 0u64;
        for g in &self.generations[..limit] {
            last = g.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        }
        if self.waiters[..limit].iter().any(|w| w.load(Ordering::SeqCst) != 0) {
            let mut guard = self.wait.0.lock().unwrap_or_else(|e| e.into_inner());
            *guard = last;
            self.wait.1.notify_all();
        }
    }

    /// Waits up to `backoff` for the generation at `idx` to move past `epoch`,
    /// calling `on_enter_wait` on the way into the wait, and reports which
    /// happened via [`WaitEnd`]. A generation that has already moved at entry
    /// is [`WaitEnd::Freed`] without waiting at all.
    fn wait_timeout_with_hook(
        &self,
        idx: usize,
        epoch: u64,
        backoff: Duration,
        on_enter_wait: impl FnOnce(),
    ) -> WaitEnd {
        let guard = self.wait.0.lock().unwrap_or_else(|e| e.into_inner());
        let waiter = WaiterGuard::enter(&self.waiters[idx]);
        if self.generations[idx].load(Ordering::SeqCst) == epoch {
            #[cfg(test)]
            tests::TIMED_WAIT_ENTRIES.fetch_add(1, Ordering::Relaxed);
            on_enter_wait();
            let (guard, timed_out) = self
                .wait
                .1
                .wait_timeout_while(guard, backoff, |_| self.generations[idx].load(Ordering::Acquire) == epoch)
                .unwrap_or_else(|e| e.into_inner());
            drop(waiter);
            drop(guard);
            if timed_out.timed_out() {
                WaitEnd::Timeout
            } else {
                // Untimed-out means the loop saw the predicate false, i.e.
                // the generation moved. (See [`WaitEnd`] for why this alone
                // does not prove a *prompt* wake.)
                debug_assert_ne!(self.generations[idx].load(Ordering::Acquire), epoch);
                WaitEnd::Freed
            }
        } else {
            drop(waiter);
            drop(guard);
            WaitEnd::Freed
        }
    }
}

/// Bumped only when [`free_map`] lowers `g_mem_stream_pool_used` (charged
/// pool bytes returned); used by budget-refused allocations, whole-block
/// refusals, and 16-slot requests that always require a new 64 KiB page.
static BUDGET_FREE: FreeSignal<1> = FreeSignal::new();
/// Bumped per contiguous slot run `1..=15` when a CPU small page releases
/// slots (up to its resulting longest free run) or when budget headroom is
/// freed (all runs `1..=15`, since a new small page can now be allocated).
static CPU_SLOT_FREE: FreeSignal<MAX_REUSABLE_SLOTS> = FreeSignal::new();
/// Same as [`CPU_SLOT_FREE`] for GPU small pages.
static GPU_SLOT_FREE: FreeSignal<MAX_REUSABLE_SLOTS> = FreeSignal::new();

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RefusalKind {
    Budget,
    CpuSlots(u32),
    GpuSlots(u32),
}

impl RefusalKind {
    fn for_failed_chunk(size: u64, gpu: bool) -> Self {
        if size >= BIG {
            return Self::Budget;
        }
        let slots = slots_for(size);
        if slots > MAX_REUSABLE_SLOTS as u32 {
            return Self::Budget;
        }
        if gpu { Self::GpuSlots(slots) } else { Self::CpuSlots(slots) }
    }

    fn slot_index(n: u32) -> usize {
        (n as usize).saturating_sub(1).min(MAX_REUSABLE_SLOTS - 1)
    }

    fn spin_index(self) -> usize {
        match self {
            Self::Budget => 0,
            Self::CpuSlots(n) => 1 + Self::slot_index(n),
            Self::GpuSlots(n) => 1 + MAX_REUSABLE_SLOTS + Self::slot_index(n),
        }
    }

    fn epoch(self) -> u64 {
        match self {
            Self::Budget => BUDGET_FREE.epoch(0),
            Self::CpuSlots(n) => CPU_SLOT_FREE.epoch(Self::slot_index(n)),
            Self::GpuSlots(n) => GPU_SLOT_FREE.epoch(Self::slot_index(n)),
        }
    }

    fn wait_timeout_with_hook(self, epoch: u64, backoff: Duration, on_enter_wait: impl FnOnce()) -> WaitEnd {
        match self {
            Self::Budget => BUDGET_FREE.wait_timeout_with_hook(0, epoch, backoff, on_enter_wait),
            Self::CpuSlots(n) => {
                CPU_SLOT_FREE.wait_timeout_with_hook(Self::slot_index(n), epoch, backoff, on_enter_wait)
            }
            Self::GpuSlots(n) => {
                GPU_SLOT_FREE.wait_timeout_with_hook(Self::slot_index(n), epoch, backoff, on_enter_wait)
            }
        }
    }
}

/// Consecutive refusals on one thread without a matching [`free_map`] signal
/// before parking; short bursts (e.g. probing candidate LOD/mip sizes) return
/// immediately with zero wait.
const REFUSAL_SPIN_THRESHOLD: u32 = 16;
/// Upper bound on a single refusal park if no matching [`free_map`] arrives sooner.
const REFUSAL_BACKOFF: Duration = Duration::from_millis(1);

fn notify_freed(freed_budget: bool, freed_slots: FreedSlots) {
    if freed_budget {
        BUDGET_FREE.notify_up_to(1);
        CPU_SLOT_FREE.notify_up_to(MAX_REUSABLE_SLOTS);
        GPU_SLOT_FREE.notify_up_to(MAX_REUSABLE_SLOTS);
    } else {
        CPU_SLOT_FREE.notify_up_to(freed_slots.cpu_run as usize);
        GPU_SLOT_FREE.notify_up_to(freed_slots.gpu_run as usize);
    }
}

#[derive(Clone, Copy, Default)]
struct RefusalSpin {
    epoch: u64,
    streak: u32,
}

thread_local! {
    static REFUSAL_SPIN: std::cell::RefCell<[RefusalSpin; REFUSAL_KINDS]> = const {
        std::cell::RefCell::new([RefusalSpin { epoch: 0, streak: 0 }; REFUSAL_KINDS])
    };
    static REFUSAL_SPIN_ACTIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn reset_refusal_spin() {
    if REFUSAL_SPIN_ACTIVE.replace(false) {
        REFUSAL_SPIN.with(|cell| {
            for spin in cell.borrow_mut().iter_mut() {
                spin.streak = 0;
            }
        });
    }
}

/// Moves this thread's streak for `kind` onto the current generation without
/// restoring the burst budget, but only across the caller's own advance.
/// `gen_before` is the generation before this thread's rollback wake: when it
/// still equals the streak's epoch, the only bump is the wake the thread's own
/// undo just raised, and letting that bump reset the streak would leave a tight
/// refusal loop spinning without ever parking. When a free advanced the
/// generation before the wake (`gen_before` past the streak's epoch), that free
/// is progress the streak owes a reset for, so the spin is left untouched and
/// the backoff that follows restores the burst budget. A free concurrent with
/// the wake is absorbed and the streak survives one more burst — the
/// conservative direction for a throttle.
fn rebase_refusal_spin(kind: RefusalKind, gen_before: u64) {
    let epoch = kind.epoch();
    REFUSAL_SPIN.with(|cell| {
        let mut spins = cell.borrow_mut();
        let spin = &mut spins[kind.spin_index()];
        if spin.epoch == gen_before {
            spin.epoch = epoch;
        }
    });
}

struct WaiterGuard<'a>(&'a AtomicUsize);

impl<'a> WaiterGuard<'a> {
    fn enter(waiters: &'a AtomicUsize) -> Self {
        waiters.fetch_add(1, Ordering::SeqCst);
        Self(waiters)
    }
}

impl Drop for WaiterGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

/// Throttles tight title streaming spin-loops that hammer [`alloc_map`] after
/// the pool budget or arena room is exhausted (`g_xmem_pager_lock` contention
/// and core burn). Must be called AFTER dropping [`Locked`] and [`state()`].
/// Wakes immediately when [`free_map`] advances the matching signal.
fn backoff_refusal_with_hook(kind: RefusalKind, backoff: Duration, on_enter_wait: impl FnOnce()) -> WaitEnd {
    if backoff.is_zero() {
        // No wait was taken, so nothing could have been freed for it.
        return WaitEnd::Timeout;
    }
    let epoch = kind.epoch();
    if !note_refusal(kind, epoch) {
        // Still in the fast burst: nothing was waited for, so nothing was
        // freed for it.
        return WaitEnd::Timeout;
    }
    kind.wait_timeout_with_hook(epoch, backoff, on_enter_wait)
}

/// Counts one refusal of `kind` against this thread's streak at `epoch`,
/// true once the streak is past [`REFUSAL_SPIN_THRESHOLD`].
fn note_refusal(kind: RefusalKind, epoch: u64) -> bool {
    let idx = kind.spin_index();
    let past_threshold = REFUSAL_SPIN.with(|cell| {
        let mut spins = cell.borrow_mut();
        let spin = &mut spins[idx];
        if spin.streak == 0 || spin.epoch != epoch {
            spin.epoch = epoch;
            spin.streak = 1;
            false
        } else {
            spin.streak = spin.streak.saturating_add(1);
            spin.streak > REFUSAL_SPIN_THRESHOLD
        }
    });
    REFUSAL_SPIN_ACTIVE.set(true);
    past_threshold
}

/// [`backoff_refusal_with_hook`] without the hook, reporting how the wait ended.
fn backoff_refusal_with(kind: RefusalKind, backoff: Duration) -> WaitEnd {
    backoff_refusal_with_hook(kind, backoff, || {})
}

/// The in-game refusal path: past the burst, give the core away
/// ([`std::thread::yield_now`]) instead of parking, unless
/// [`refusal_park`] asks for the park.
///
/// A timed park is rounded up to the OS timer tick (about 1-2 ms with
/// `timeBeginPeriod(1)`, or ~15.6 ms at the default Windows tick), not
/// [`REFUSAL_BACKOFF`]. When the title's own frame thread waits on a streamed
/// load while the pool is full, consecutive refusals then add up into
/// multi-hundred-millisecond or multi-second freezes. A yield returns at once
/// when nothing else is ready to run, and hands the core to the threads that
/// free memory when something is, so the threshold still eases the core and
/// the lock without the title's thread ever sleeping out a timer tick.
fn backoff_refusal(kind: RefusalKind) {
    if refusal_park() {
        backoff_refusal_with(kind, REFUSAL_BACKOFF);
    } else if note_refusal(kind, kind.epoch()) {
        std::thread::yield_now();
    }
}

/// In place of `xmem_pager_alloc_resource_map(cmds, map)`: every chunk of
/// the map gets its memory (the destination of each written in the map,
/// the map's base the first chunk's), or none does. True if they did.
///
/// With `XIAOHU_STREAM_BUDGET_LOAN=1`, in the title's streaming pause the
/// map is decided as a whole as it starts ([`Locked::lend`]): a look that
/// lowers the card's room while its chunks are handed out holds the budget
/// as it ends, so the map stands past that room by at most its own size
/// (the module's "The loan").
///
/// # Safety
/// `map` is the title's resource map (`virtual_count` at +0,
/// `physical_count` at +1, the base at +8, the chunks from +16), alive and
/// the caller's for the call.
/// Computes `(virtuals, physicals, blocks, total)` for `map` without taking
/// the title's pager lock.
///
/// # Safety
/// As [`alloc_map`].
unsafe fn estimate_map(map: *mut u8) -> Option<(usize, usize, u64, u64)> {
    // SAFETY: the map's header and chunks, by the contract.
    let (virtuals, physicals) = unsafe { (usize::from(map.read()), usize::from(map.add(1).read())) };
    let Some(count) = virtuals.checked_add(physicals) else {
        breach(format_args!("a resource map has an overflowing chunk count; it is refused"));
        return None;
    };
    let (mut slots, mut blocks) = (0u32, 0u64);
    for i in 0..count {
        // SAFETY: as above.
        let s = unsafe { chunk(map, i).add(2).read_unaligned() };
        if s < BIG {
            // 61,441 bytes take all 16 slots. This page enters the count
            // in slots(), so it must not also be held back as a block.
            let Some(next) = slots.checked_add(((s + 4095) & !4095) as u32) else {
                breach(format_args!("a resource map's small-page estimate overflows; it is refused"));
                return None;
            };
            slots = next;
        } else {
            let Some(rounded) = round64k_checked(s) else {
                breach(format_args!("a resource map chunk size overflows; it is refused"));
                return None;
            };
            let Some(next) = blocks.checked_add(rounded) else {
                breach(format_args!("a resource map's block estimate overflows; it is refused"));
                return None;
            };
            blocks = next;
        }
    }
    let Some(slots_rounded) = slots.checked_add(0xFFFF) else {
        breach(format_args!("a resource map's small-page estimate overflows; it is refused"));
        return None;
    };
    let Some(total) = blocks.checked_add(u64::from(slots_rounded & 0xFFFF_0000)) else {
        breach(format_args!("a resource map's total estimate overflows; it is refused"));
        return None;
    };
    Some((virtuals, physicals, blocks, total))
}

pub unsafe fn alloc_map(map: *mut u8) -> bool {
    // SAFETY: by the contract.
    let Some(est) = (unsafe { estimate_map(map) }) else {
        return false;
    };
    let total = est.3;
    if crate::vram_governor::enabled()
        && !stream_budget_loan_enabled()
        && let Some(t) = TITLE.get()
    {
        // SAFETY: `t.pause` is a byte in the title's mapped image (0 if unset).
        let in_pause = t.pause != 0 && unsafe { (t.pause as *const u8).read_volatile() } & STREAMING_PAUSE != 0;
        if !in_pause {
            let pub_used = PUBLISHED_USED.load(Ordering::Acquire);
            let pub_budget = PUBLISHED_BUDGET.load(Ordering::Acquire);
            let (excess, gov_floor) = combined_excess(false);
            if pub_budget > 0
                && pub_used > 0
                && pub_used
                    .checked_add(total)
                    .is_none_or(|need| need > effective_budget(pub_budget, excess, gov_floor))
            {
                let streak = FAST_REFUSE_STREAK.fetch_add(1, Relaxed).wrapping_add(1);
                if should_refuse_unlocked(
                    true,
                    false,
                    false,
                    pub_used,
                    pub_budget,
                    total,
                    excess,
                    gov_floor,
                    stream_budget_floor_bytes(),
                    streak,
                ) {
                    // SAFETY: `t.starved` is a single flag byte in the title's image.
                    unsafe { (t.starved as *mut u8).write_volatile(1) };
                    refuse(Refusal::Budget, total);
                    backoff_refusal(RefusalKind::Budget);
                    return false;
                }
            }
        }
    }
    let warm_on = pager_warm_pool_enabled();
    let max_attempts = if warm_on { MAX_RECLAIM_RETRIES } else { 0 };
    for attempt in 0..=max_attempts {
        let warm_cap = warm_on.then(cached_warm_cap);
        let allow_reclaim = if warm_on { attempt < MAX_RECLAIM_RETRIES } else { true };
        let t = Locked::take();
        // SAFETY: by the contract.
        let (mut handed, pending, reap) = unsafe { alloc_map_locked(&t, map, est, warm_cap, allow_reclaim) };
        // However the hand-out ended, when loans are enabled the title gets its
        // lock back with the budget settled by the pause and the card's room as
        // they are now: a look or a change of the pause that came while it ran,
        // or loans taken back, are not left to the next hand-out or release.
        if stream_budget_loan_enabled() {
            t.settle();
        }
        // The title's lock goes back before any decommit, wake, or backoff: a
        // refused hand-out yields or parks, and must not hold any lock while it does.
        drop(t);
        finish_decommits(pending);
        reap.reap();
        if let Handed::Apart(work) = handed {
            let made = work.run();
            let t = Locked::take();
            // SAFETY: by the contract; `work` is this map's.
            let finished = unsafe { alloc_map_finish(&t, map, est, warm_cap, allow_reclaim, &work, made) };
            drop(t);
            drop(work);
            handed = finished.0;
            finish_decommits(finished.1);
            finished.2.reap();
        }
        match handed {
            // (Finished above.)
            Handed::Apart(_) => return false,
            Handed::Done => {
                reset_refusal_spin();
                return true;
            }
            Handed::ReclaimAndRetry => continue,
            Handed::NoArena => return false,
            Handed::RefusedBudget => {
                backoff_refusal(RefusalKind::Budget);
                return false;
            }
            Handed::RefusedChunks { kind, freed_budget, freed_slots } => {
                // Rolling back can return charged bytes (a temporary small page
                // emptied on the way back) and slot runs a parked waiter can now
                // use. Wake exactly as `free_map` does for what actually came
                // back, or those waiters sleep out their backoff despite room
                // now existing.
                // The generation before this thread's own wake, so the rebase
                // below can tell the wake's bump from a free that advanced it
                // earlier.
                let gen_before_wake = kind.epoch();
                notify_freed(freed_budget, freed_slots);
                // The wake above is this thread's own undo, not external
                // progress: rebase so the rollback does not restore its own burst
                // budget, but only across the wake's own advance. A free that
                // advanced the generation before the wake is progress the streak
                // owes a reset for; leaving the spin untouched lets the backoff
                // below restore it.
                rebase_refusal_spin(kind, gen_before_wake);
                backoff_refusal(kind);
                return false;
            }
        }
    }
    false
}

/// How [`alloc_map_locked`] ended, for what [`alloc_map`] does once the
/// title's lock is back.
enum Handed {
    /// The map was handed out.
    Done,
    /// All of it is claimed and counted; the host's part is to be done with
    /// the locks free, and the rest after it ([`alloc_map_finish`]).
    Apart(Apart),
    /// Warm/pending blocks were reclaimed; retry after out-of-lock decommits complete.
    ReclaimAndRetry,
    /// Refused before the arena was opened.
    NoArena,
    /// Refused for the title's budget.
    RefusedBudget,
    /// A chunk was refused; what was handed out went back.
    RefusedChunks { kind: RefusalKind, freed_budget: bool, freed_slots: FreedSlots },
}

/// What the host has still to do for a map that is claimed ([`alloc_map_locked`]),
/// with neither the title's lock nor `STATE` held.
struct Apart {
    items: Vec<Making>,
    /// The arena it was claimed in.
    base: usize,
    arena_gen: u64,
    /// What the claim added to the title's count.
    charged: u64,
    used_warm: bool,
    /// The arena stays reserved until the map is finished.
    _open: DecommitGuard,
}

/// Hand-outs whose host calls took [`LONG_APART`] and more.
static LONG_APARTS: AtomicU64 = AtomicU64::new(0);
const LONG_APART: Duration = Duration::from_millis(2);

impl Apart {
    /// Has the host make the memory. Refused: which of the calls, and why; the
    /// ones before it are done, the others not begun.
    fn run(&self) -> Result<(), (usize, Refusal)> {
        let started = std::time::Instant::now();
        let mut pages_made = 0u64;
        for (k, m) in self.items.iter().enumerate() {
            #[cfg(test)]
            tests::at_making(k);
            let done = match m.what {
                Make::Commit { page, pages, .. } => {
                    pages_made += u64::from(pages);
                    State::commit_at(self.base, page, pages, true)
                }
                Make::Again { at, len } => {
                    recommit_placed_range(at, at + len).map(|_| ()).map_err(|error| commit_refused(at, len, &error))
                }
            };
            done.map_err(|why| (k, why))?;
        }
        let took = started.elapsed();
        if took >= LONG_APART {
            let times = LONG_APARTS.fetch_add(1, Relaxed) + 1;
            if times.is_power_of_two() {
                tracing::info!(
                    ms = took.as_millis() as u64,
                    kb = pages_made * (PAGE as u64 >> 10),
                    times,
                    "streamed memory: Windows took long to commit a hand-out's pages; the pager's locks were free \
                     meanwhile (XIAOHU_PAGER_COMMIT_APART)"
                );
            }
        }
        Ok(())
    }

    /// The first `done` calls' pages go back to the host: their arena was
    /// closed meanwhile, and no allocator has them.
    fn give_up(&self, done: usize) {
        for m in &self.items[..done] {
            if let Make::Commit { page, pages, .. } = m.what {
                State::decommit_at(self.base, page, pages, false);
            }
        }
    }
}

/// The rest of [`alloc_map_locked`] for a map whose memory the host has made,
/// or refused at one of its calls (`made`): under the title's lock again, `t`.
/// Refused, all of the map goes back, as where a chunk finds no room.
///
/// # Safety
/// As [`alloc_map`]; `work` is `map`'s claim.
unsafe fn alloc_map_finish(
    t: &Locked,
    map: *mut u8,
    (virtuals, physicals, _, _): (usize, usize, u64, u64),
    warm_cap: Option<u64>,
    allow_reclaim: bool,
    work: &Apart,
    made: Result<(), (usize, Refusal)>,
) -> (Handed, Option<PendingBatch>, crate::texevents::UnmapReap) {
    let count = virtuals + physicals;
    let mut reap = crate::texevents::UnmapReap::default();
    let mut g = state();
    let Some(st) = g.as_mut().filter(|st| st.arena_gen == work.arena_gen && st.base == work.base) else {
        work.give_up(made.err().map_or(work.items.len(), |(failed, _)| failed));
        t.set_used(t.used().saturating_sub(work.charged));
        return (Handed::NoArena, None, reap);
    };
    let Err((failed, why)) = made else {
        st.set_made(&work.items, true);
        drop(g);
        // SAFETY: by the contract.
        unsafe { map_handed_out(t, map, virtuals, count) };
        return (Handed::Done, None, reap);
    };
    st.set_made(&work.items[..failed], true);
    let refused = work.items[failed];
    // What is kept warm can be what the host lacks.
    let again = why == Refusal::CommitLimit
        && allow_reclaim
        && warm_cap.is_some()
        && (work.used_warm || matches!(refused.what, Make::Again { .. }) || !st.warm.is_empty());
    let used_before = t.used();
    // SAFETY: by the contract.
    let freed_slots =
        unsafe { hand_back(st, t, map, virtuals, count, true, "a refused map's hand-out back", warm_cap, &mut reap) };
    if why == Refusal::CommitLimit {
        st.drain_warm_to_pending();
    }
    let pending = st.take_pending();
    drop(g);
    if again {
        return (Handed::ReclaimAndRetry, pending, reap);
    }
    // SAFETY: a chunk of the map, by the contract.
    let size = unsafe { chunk(map, refused.chunk).add(2).read_unaligned() };
    refuse(why, if size < BIG { u64::from(slots_for(size)) * SLOT as u64 } else { round64k(size) });
    add(REFUSED_MAPS, 1);
    // As in `alloc_map_locked`: not in the title's streaming pause.
    if why == Refusal::CommitLimit && !t.streaming_pause() {
        t.starve();
    }
    let kind = RefusalKind::for_failed_chunk(size, refused.chunk >= virtuals);
    let freed_budget = t.used() < used_before;
    (Handed::RefusedChunks { kind, freed_budget, freed_slots }, pending, reap)
}

/// Gives back the first `done` chunks of `map`, the last first, of a hand-out
/// that does not come to be. `charged`: its blocks are in the title's count
/// already.
///
/// # Safety
/// As [`alloc_map`]; the chunks' destinations are this hand-out's.
#[allow(clippy::too_many_arguments)]
unsafe fn hand_back(
    st: &mut State,
    t: &Locked,
    map: *mut u8,
    virtuals: usize,
    done: usize,
    charged: bool,
    what: &str,
    warm_cap: Option<u64>,
    reap: &mut crate::texevents::UnmapReap,
) -> FreedSlots {
    let mut freed_slots = FreedSlots::default();
    for i in (0..done).rev() {
        // SAFETY: the map's chunks, by the contract.
        let (at, s) = unsafe { (chunk(map, i).add(1).read_unaligned() as usize, chunk(map, i).add(2).read_unaligned()) };
        if s < BIG {
            freed_slots.merge(st.unslot_with_cap(t, at, slots_for(s), what, warm_cap, false, reap));
            continue;
        }
        let kind = if i >= virtuals { Kind::Gpu } else { Kind::Cpu };
        if st.unblock_with_cap(at, round64k(s), kind, what, warm_cap).is_some() && charged {
            t.set_used(t.used().saturating_sub(round64k(s)));
        }
    }
    freed_slots
}

/// Counts the hand-outs of `map`, all of whose chunks have their memory, and
/// writes its base.
///
/// # Safety
/// As [`alloc_map`].
unsafe fn map_handed_out(t: &Locked, map: *mut u8, virtuals: usize, count: usize) {
    for i in 0..count {
        // SAFETY: the map's chunks, by the contract.
        let s = unsafe { chunk(map, i).add(2).read_unaligned() };
        let gpu = i >= virtuals;
        if s >= BIG {
            add(if gpu { BLOCKS_GPU } else { BLOCKS_CPU }, 1);
        } else {
            add(if gpu { SLOTS_GPU } else { SLOTS_CPU }, 1);
        }
    }
    t.peak();
    // SAFETY: as above; the title's map takes its first chunk's address as
    // its base (whatever +24 holds when the map is empty).
    unsafe { map.add(8).cast::<u64>().write_unaligned(map.add(24).cast::<u64>().read_unaligned()) };
}

/// [`alloc_map`] under the title's lock, `t`.
///
/// # Safety
/// As [`alloc_map`].
unsafe fn alloc_map_locked(
    t: &Locked,
    map: *mut u8,
    (virtuals, physicals, blocks, total): (usize, usize, u64, u64),
    warm_cap: Option<u64>,
    allow_reclaim: bool,
) -> (Handed, Option<PendingBatch>, crate::texevents::UnmapReap) {
    let count = virtuals + physicals;
    // SAFETY: the map's chunks, by the contract.
    let size = |i: usize| unsafe { chunk(map, i).add(2).read_unaligned() };
    let loan_on = stream_budget_loan_enabled();
    if loan_on {
        t.settle();
    }
    // As the budget stands before any loan of this map's (for the map, or
    // for a new small page of it): a map refused after them takes them back.
    let before = t.loans();
    let cur_used = t.used();
    let cur_budget = t.budget();
    PUBLISHED_USED.store(cur_used, Ordering::Release);
    PUBLISHED_BUDGET.store(cur_budget, Ordering::Release);
    FAST_REFUSE_STREAK.store(0, Relaxed);
    let (excess, gov_floor) = combined_excess(t.streaming_pause());
    let cap = effective_budget(cur_budget, excess, gov_floor);
    if cur_used.checked_add(total).is_none_or(|need| need > cap) && (!loan_on || excess != 0 || !t.lend(total)) {
        t.starve();
        refuse(Refusal::Budget, total);
        return (Handed::RefusedBudget, None, crate::texevents::UnmapReap::default());
    }
    let mut g = state();
    if g.is_none() {
        if loan_on {
            t.unlend(before);
        }
        breach(format_args!("a resource map's hand-out before the arena was opened; it is refused"));
        return (Handed::NoArena, None, crate::texevents::UnmapReap::default());
    }
    let mut done = 0;
    let mut refused = None;
    let mut need_reclaim = false;
    let mut used_warm = false;
    let mut settled_held = [false; 2];
    // Loans are taken back under the very hold of the lock they were made in
    // ([`Locked::unlend`]): with them the host works under the locks.
    let mut later = Later::new(!loan_on && commit_apart());
    for i in 0..count {
        #[cfg(test)]
        tests::at_chunk(i);
        later.chunk = i;
        let s = size(i);
        let gpu = i >= virtuals;
        let outcome = {
            let Some(st) = g.as_mut() else { break };
            let first = if s < BIG {
                st.slots_with_cap(
                    t,
                    slots_for(s),
                    gpu,
                    blocks,
                    excess,
                    gov_floor,
                    warm_cap,
                    allow_reclaim,
                    used_warm,
                    &mut settled_held,
                    &mut later,
                )
            } else {
                let kind = if gpu { Kind::Gpu } else { Kind::Cpu };
                st.block_with_cap(round64k(s), kind, warm_cap, allow_reclaim, used_warm, &mut later)
            };
            match first {
                AllocOutcome::NeedDrain => {
                    // (No other map is handed out meanwhile: the title's lock
                    // stays held.)
                    let pending = st.take_pending();
                    drop(g);
                    finish_decommits(pending);
                    drain_decommits();
                    g = state();
                    let Some(st) = g.as_mut() else { break };
                    if s < BIG {
                        st.slots_with_cap(
                            t,
                            slots_for(s),
                            gpu,
                            blocks,
                            excess,
                            gov_floor,
                            None,
                            false,
                            false,
                            &mut settled_held,
                            &mut later,
                        )
                    } else {
                        let kind = if gpu { Kind::Gpu } else { Kind::Cpu };
                        st.block_with_cap(round64k(s), kind, None, false, false, &mut later)
                    }
                }
                other => other,
            }
        };
        let at = match outcome {
            AllocOutcome::Addr { addr, from_warm } => {
                used_warm |= from_warm;
                addr
            }
            AllocOutcome::NeedReclaim => {
                need_reclaim = true;
                break;
            }
            AllocOutcome::NeedDrain => break,
            AllocOutcome::Refused(why) => {
                refused = Some(why);
                break;
            }
        };
        // SAFETY: as above.
        unsafe { chunk(map, i).add(1).write_unaligned(at as u64) };
        done += 1;
    }
    if need_reclaim {
        let mut reap = crate::texevents::UnmapReap::default();
        let pending = if let Some(st) = g.as_mut() {
            let what = "a reclaim rollback's hand-out back";
            // SAFETY: by the contract.
            let _ = unsafe { hand_back(st, t, map, virtuals, done, false, what, warm_cap, &mut reap) };
            st.drain_warm_to_pending();
            st.take_pending()
        } else {
            None
        };
        drop(g);
        if loan_on {
            t.unlend(before);
        }
        return (Handed::ReclaimAndRetry, pending, reap);
    }
    if done < count {
        let refusal_kind = RefusalKind::for_failed_chunk(size(done), done >= virtuals);
        // What was handed out goes back, the last first; the title's count
        // keeps only what its small pages did.
        let used_before = t.used();
        let mut freed_slots = FreedSlots::default();
        let mut reap = crate::texevents::UnmapReap::default();
        let pending = if let Some(st) = g.as_mut() {
            // A block handed out in this call was never charged to the
            // title's count (that happens only on success, below), so
            // giving it back changes no used-based signal: the delta
            // below, not this, decides the budget wake.
            let what = "a refused map's hand-out back";
            // SAFETY: by the contract.
            freed_slots = unsafe { hand_back(st, t, map, virtuals, done, false, what, warm_cap, &mut reap) };
            if refused == Some(Refusal::CommitLimit) {
                st.drain_warm_to_pending();
            }
            st.take_pending()
        } else {
            None
        };
        drop(g);
        let freed_budget = t.used() < used_before;
        // Nothing of the map stays handed out (the title's count is back
        // where it was), and nothing it was lent stays lent, in the pause or
        // out of it (`settle` keeps a loan through the pause).
        if loan_on {
            t.unlend(before);
        }
        add(REFUSED_MAPS, 1);
        // The host is at its commit limit: outside the title's streaming pause,
        // tell the title its pool is starved so its streaming evicts what it
        // holds and the returned blocks decommit back to the system. Inside the
        // streaming pause the pool cannot evict, and starving it for three
        // looks walks the title into its streaming deadlock break; wait out a
        // transient limit instead. The arena's room alone does not starve it.
        if refused == Some(Refusal::CommitLimit) && !t.streaming_pause() {
            t.starve();
        }
        // The decommits, wake, and backoff wait for the caller, which first gives the
        // title its lock back ([`alloc_map`]).
        return (Handed::RefusedChunks { kind: refusal_kind, freed_budget, freed_slots }, pending, reap);
    }
    // The arena's name for the host's part, and its new small pages kept from
    // other maps until they are there.
    let apart = match g.as_mut() {
        Some(st) if !later.items.is_empty() => {
            st.set_made(&later.items, false);
            Some((st.base, st.arena_gen, DecommitGuard::acquire()))
        }
        _ => None,
    };
    let pending = g.as_mut().and_then(State::take_pending);
    drop(g);
    // Counted now, also where the host's part comes after the locks: another
    // hand-out must find the budget without this map's blocks.
    for i in 0..count {
        let s = size(i);
        if s >= BIG {
            t.set_used(t.used().saturating_add(round64k(s)));
        }
    }
    let handed = if let Some((base, arena_gen, open)) = apart {
        let charged = t.used().saturating_sub(cur_used);
        Handed::Apart(Apart { items: later.items, base, arena_gen, charged, used_warm, _open: open })
    } else {
        // SAFETY: by the contract.
        unsafe { map_handed_out(t, map, virtuals, count) };
        Handed::Done
    };
    (handed, pending, crate::texevents::UnmapReap::default())
}

/// The slots of a small chunk of `size` bytes; a chunk of no bytes takes
/// one, so that its address is its own.
fn slots_for(size: u64) -> u32 {
    size.checked_add(4095)
        .map_or(16, |rounded| (rounded >> 12).clamp(1, 16) as u32)
}

/// In place of `xmem_pager_free_resource_map(cmds, map)`: the map's chunks
/// go back, but with a page count at +2 (`small_pages`) the last virtual
/// chunk keeps its first `small_pages` slots (as a small page), and the
/// title's loop then walks one chunk fewer from the first.
///
/// # Safety
/// As [`alloc_map`].
pub unsafe fn free_map(map: *mut u8) {
    let warm_cap = pager_warm_pool_enabled().then(cached_warm_cap);
    let t = Locked::take();
    // SAFETY: the map's header, by the contract.
    let (mut virtuals, physicals, kept) =
        unsafe { (usize::from(map.read()), usize::from(map.add(1).read()), map.add(2).cast::<u16>().read_unaligned()) };
    // SAFETY: the map's chunks.
    let field = |i: usize, f: usize| unsafe { chunk(map, i).add(f).read_unaligned() };
    let mut g = state();
    let Some(st) = g.as_mut() else {
        breach(format_args!("a resource map's release before the arena was opened; nothing is given back"));
        return;
    };
    let used_before = t.used();
    let mut freed_slots = FreedSlots::default();
    let mut reap = crate::texevents::UnmapReap::default();
    // The first physical chunk, as the header says.
    let first_physical = virtuals;
    if kept != 0 && virtuals != 0 {
        let i = virtuals - 1;
        let (at, size) = (field(i, 1) as usize, field(i, 2));
        freed_slots.merge(trim_with_cap(st, &t, at, size, kept, warm_cap, &mut reap));
        virtuals -= 1;
    } else if kept != 0 {
        breach(format_args!("a map with a page count and no virtual chunk; the count is not read"));
    }
    if kept != 0 && physicals != 0 {
        breach(format_args!(
            "a map with a page count and {physicals} physical chunks: the title's release walks its chunks from the \
             first to one before the last, as here"
        ));
    }
    for i in 0..virtuals + physicals {
        let (at, size) = (field(i, 1) as usize, field(i, 2));
        let gpu = i >= first_physical;
        if size < BIG {
            freed_slots.merge(st.unslot_with_cap(
                &t,
                at,
                slots_for(size),
                "a map's small chunk",
                warm_cap,
                true,
                &mut reap,
            ));
            add(if gpu { FREED_SLOTS_GPU } else { FREED_SLOTS_CPU }, 1);
            continue;
        }
        let Some(bytes) = round64k_checked(size) else {
            breach(format_args!("a map's chunk {at:#x}+{size:#x} has an overflowing size; nothing is given back"));
            continue;
        };
        let kind = if gpu { Kind::Gpu } else { Kind::Cpu };
        if st.unblock_with_cap(at, bytes, kind, "a map's chunk", warm_cap).is_none() {
            continue;
        }
        t.set_used(t.used().saturating_sub(bytes));
        add(if gpu { FREED_GPU } else { FREED_CPU }, 1);
        if gpu {
            reap.extend(crate::texevents::unmapped(at, bytes as usize));
        }
    }
    let pending = st.take_pending();
    let freed_budget = t.used() < used_before;
    PUBLISHED_USED.store(t.used(), Ordering::Release);
    FAST_REFUSE_STREAK.store(0, Relaxed);
    if stream_budget_loan_enabled() {
        t.settle();
    }
    drop(g);
    drop(t);
    finish_decommits(pending);
    reap.reap();
    notify_freed(freed_budget, freed_slots);
}

/// The trim of the chunk at `at`, `size` bytes, to its first `kept` slots
/// (the title's release of a map with a page count): the 64 KiB pages past
/// the kept slots' go back (and leave the title's count), and the kept
/// slots' last page becomes a small page whose slots past them go back.
/// Returns any resulting free slot run on the touched small-page class.
fn trim_with_cap(
    st: &mut State,
    t: &Locked,
    at: usize,
    size: u64,
    kept: u16,
    warm_cap: Option<u64>,
    reap: &mut crate::texevents::UnmapReap,
) -> FreedSlots {
    add(TRIMS, 1);
    let keep = (u64::from(kept) << 12).wrapping_add(0xFFFF) & 0x1FFF_0000;
    let gone = size
        .checked_add(4095)
        .map(|rounded| rounded & !0xFFFF)
        .and_then(|rounded| rounded.checked_sub(keep));
    if size >= BIG {
        let Some(page) = st.page_of(at).filter(|&p| st.address(p) == at) else {
            breach(format_args!("a trim of {at:#x}+{size:#x}, which is no block; nothing is given back"));
            return FreedSlots::default();
        };
        let Some(b) = st.blocks.get(&page).copied() else {
            breach(format_args!("a trim of {at:#x}+{size:#x}, which is no block; nothing is given back"));
            return FreedSlots::default();
        };
        if b.order != 0 || gone != Some(0) {
            // The title's trim writer trims chunks of at most 64 KiB, which
            // are one page.
            breach(format_args!(
                "a trim of {at:#x}+{size:#x} to {kept} slots, a block of {} pages: not a shape the title makes; the \
                 chunk is kept whole",
                1u32 << b.order
            ));
            return FreedSlots::default();
        }
        if kept & 0xF != 0 {
            let Some(trim_at) = at.checked_add(usize::from(kept) << 12) else {
                breach(format_args!("a trim address overflows; the kept slots are not changed"));
                return FreedSlots::default();
            };
            return st.unslot_with_cap(t, trim_at, 16 - u32::from(kept & 0xF), "a trim", warm_cap, true, reap);
        }
        return FreedSlots::default();
    }
    // A chunk of slots: the slots past the kept ones go back. Under 61441
    // bytes the title's own arithmetic would also give back a range of
    // pages that is not there (its 64 KiB rounding of the size is 0 and of
    // the kept slots is not).
    if gone != Some(0) {
        breach(format_args!(
            "a trim of the small chunk {at:#x}+{size:#x} to {kept} slots, which the title's release would mishandle; \
             its slots past those go back"
        ));
    }
    let n = slots_for(size);
    if u32::from(kept) < n {
        let Some(trim_at) = at.checked_add(usize::from(kept) << 12) else {
            breach(format_args!("a small-trim address overflows; its kept slots are not changed"));
            return FreedSlots::default();
        };
        return st.unslot_with_cap(
            t,
            trim_at,
            n - u32::from(kept),
            "a trim of a small chunk",
            warm_cap,
            true,
            reap,
        );
    }
    FreedSlots::default()
}

#[cfg(test)]
fn trim(
    st: &mut State,
    t: &Locked,
    at: usize,
    size: u64,
    kept: u16,
    reap: &mut crate::texevents::UnmapReap,
) -> FreedSlots {
    trim_with_cap(st, t, at, size, kept, None, reap)
}

/// Something the allocator was asked that does not match what it holds:
/// said loudly (the first [`SAID`] of them), counted for the report.
fn breach(what: std::fmt::Arguments) {
    const SAID: u64 = 64;
    let n = BREACHES.fetch_add(1, Relaxed);
    if n < SAID {
        tracing::error!("streamed memory: {what} (an invariant of the allocator broken; {} so far)", n + 1);
    } else if n == SAID {
        tracing::error!("streamed memory: further broken invariants are counted in the report only");
    }
}

// Per-frame counts.
const BLOCKS_CPU: usize = 0;
const BLOCKS_GPU: usize = 1;
const SLOTS_CPU: usize = 2;
const SLOTS_GPU: usize = 3;
const FREED_CPU: usize = 5;
const FREED_GPU: usize = 6;
const FREED_SLOTS_CPU: usize = 7;
const FREED_SLOTS_GPU: usize = 8;
const SMALL_PAGES: usize = 10;
const SMALL_EMPTIED: usize = 11;
const MADE_SMALL: usize = 12;
const TRIMS: usize = 13;
const REFUSED_BUDGET: usize = 14;
const REFUSED_MAPS: usize = 15;
const REFUSED_ROOM: usize = 16;
const WARM_HITS: usize = 17;
const WARM_MISSES: usize = 18;
const WARM_EVICTED: usize = 19;
const RESTED: usize = 21;
/// Successful `VirtualAlloc(..., MEM_COMMIT)` calls (syscall count, not pages).
const COMMITS: usize = 22;
/// Successful `VirtualFree(..., MEM_DECOMMIT)` syscalls (syscall count, not blocks or pages;
/// adjacent pending decommits coalesce into one syscall while [`COMMITTED`] tracks freed bytes).
const DECOMMITS: usize = 23;
/// Nanoseconds in the system's commits and decommits.
const SYSTEM_NS: usize = 24;
/// Asks whether a storage read writes a block ([`State::written`]), and
/// the nanoseconds in them.
const IN_FLIGHT_ASKS: usize = 25;
const IN_FLIGHT_NS: usize = 26;
/// The bytes asked for by the hand-outs refused for the budget and for room
/// (a refused map's estimate; a refused chunk's blocks or slots).
const REFUSED_BUDGET_BYTES: usize = 27;
const REFUSED_ROOM_BYTES: usize = 28;
/// Hand-outs refused at the host's commit limit ([`Refusal::CommitLimit`]),
/// and the bytes they asked for.
const REFUSED_COMMIT: usize = 29;
const REFUSED_COMMIT_BYTES: usize = 30;
/// Released 4 KiB slots kept out of reuse while an overlapping storage write
/// is still in flight.
const SLOTS_HELD: usize = 31;
const COUNTS: usize = 32;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
static BREACHES: AtomicU64 = AtomicU64::new(0);
static SLOTS_PROTECT_CHECKS_EVER: AtomicU64 = AtomicU64::new(0);
/// Slots given back while a storage read still wrote them, since the start.
static SLOTS_UNDER_READ_EVER: AtomicU64 = AtomicU64::new(0);
static SLOTS_HELD_SETTLED_EVER: AtomicU64 = AtomicU64::new(0);
/// [`SLOTS_UNDER_READ_EVER`] as last said ([`say_slots_under_read`]).
static SLOTS_UNDER_READ_SAID: AtomicU64 = AtomicU64::new(0);
static SLOT_PROTECT_INFO_SAID: AtomicBool = AtomicBool::new(false);

/// Whether `ever` slots under a read are worth a line after one at `said`: at
/// the first, and each time their count has doubled.
fn slots_under_read_due(ever: u64, said: u64) -> bool {
    ever != 0 && ever >= said.saturating_mul(2)
}

/// A 4 KiB slot given back while a storage read still writes it, and handed out
/// again before the read is done, has its new owner's bytes overwritten: a small
/// resource (a building's paint colours, a HUD picture, a small mesh) then
/// keeps another file's bytes until it is loaded again. The protection keeps
/// such a slot back; said either way, since how often it happens is the only
/// sign in a log that it can.
fn say_slots_under_read(protected: bool) {
    let ever = SLOTS_UNDER_READ_EVER.load(Relaxed);
    let said = SLOTS_UNDER_READ_SAID.load(Relaxed);
    if !slots_under_read_due(ever, said)
        || SLOTS_UNDER_READ_SAID.compare_exchange(said, ever, Relaxed, Relaxed).is_err()
    {
        return;
    }
    if protected {
        tracing::info!(
            slots = ever,
            "streamed memory: 4 KiB slots given back while a storage read still wrote them, kept back until it was done \
             (XIAOHU_PAGER_SLOT_PROTECT)"
        );
    } else {
        tracing::warn!(
            slots = ever,
            "streamed memory: 4 KiB slots given back while a storage read still wrote them, free for another resource at \
             once: its bytes can be overwritten (XIAOHU_PAGER_SLOT_PROTECT=0)"
        );
    }
}
/// Bytes of the arena committed now.
static COMMITTED: AtomicU64 = AtomicU64::new(0);
/// The open streamed arena's `[base, end)` address span, or `None` while
/// closed.
pub(crate) fn arena_range() -> Option<(usize, usize)> {
    // Acquire: pairs with Release store of `ARENA[1]` in `open()` / `close_current_arena_locked()`.
    let len = ARENA[1].load(Ordering::Acquire);
    if len == 0 {
        return None;
    }
    let base = ARENA[0].load(Relaxed);
    let end = base.checked_add(len)?;
    (base != 0 && end > base).then_some((base, end))
}

/// The streamed memory arena's commit and placed-texture decommit figures,
/// for the once-a-minute memory report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    /// Bytes currently committed inside the arena.
    pub(crate) committed: u64,
    /// Bytes currently handed out to the title (`State::counted`).
    pub(crate) handed_out: u64,
    /// Committed bytes retained in the warm reuse pool (`State::warm.bytes()`).
    pub(crate) warm_pool: u64,
    /// Blocks waiting for in-flight storage reads before reuse/decommit.
    pub(crate) resting_blocks: u64,
    /// Committed bytes held by those resting blocks.
    pub(crate) resting_bytes: u64,
    /// Loaded placed-texture bytes currently decommitted.
    pub(crate) placed_decommitted_now: u64,
    /// Cumulative loaded placed-texture bytes ever decommitted.
    pub(crate) placed_decommitted_ever: u64,
    /// Cumulative bytes recommitted by the allocator on block reuse.
    pub(crate) placed_recommitted: u64,
    /// Cumulative page faults on decommitted placed-texture pages.
    pub(crate) placed_faults: u64,
}

/// Reads [`Snapshot`]: the allocator's own figures under `STATE`, held for
/// two field reads and one pass over the resting blocks that sums their
/// bytes, with no call (once a minute, from the memory report's thread),
/// the rest from the counters. Returns `None` while the arena is closed.
pub(crate) fn snapshot() -> Option<Snapshot> {
    let (handed_out, warm_pool, resting_blocks, resting_bytes) = {
        let st = state();
        let st = st.as_ref()?;
        let resting_bytes = st
            .resting
            .iter()
            .fold(0u64, |sum, &(_, _, committed)| sum.saturating_add(u64::from(committed).saturating_mul(PAGE as u64)));
        (st.counted, st.warm.bytes(), st.resting.len() as u64, resting_bytes)
    };
    Some(Snapshot {
        committed: COMMITTED.load(Relaxed),
        handed_out,
        warm_pool,
        resting_blocks,
        resting_bytes,
        placed_decommitted_now: PLACED_DECOMMITTED_NOW.load(Relaxed),
        placed_decommitted_ever: PLACED_DECOMMITTED_EVER.load(Relaxed),
        placed_recommitted: PLACED_RECOMMITTED_ALLOC.load(Relaxed),
        placed_faults: PLACED_DECOMMIT_FAULTS.load(Relaxed),
    })
}

fn add(i: usize, n: u64) {
    FRAME[i].fetch_add(n, Relaxed);
}

/// A hand-out of `bytes` refused for `why`: counted, and its bytes summed.
fn refuse(why: Refusal, bytes: u64) {
    let (count, summed) = match why {
        Refusal::Budget => (REFUSED_BUDGET, REFUSED_BUDGET_BYTES),
        Refusal::Room => (REFUSED_ROOM, REFUSED_ROOM_BYTES),
        Refusal::CommitLimit => (REFUSED_COMMIT, REFUSED_COMMIT_BYTES),
    };
    add(count, 1);
    REFUSED_TOTAL.fetch_add(1, Relaxed);
    if why == Refusal::Budget {
        REFUSED_FOR_BUDGET.fetch_add(1, Relaxed);
    }
    add(summed, bytes);
}

/// Hand-outs refused since the start, for any reason: never reset, so a
/// reader takes differences (`crate::cardmem`'s streaming pressure).
static REFUSED_TOTAL: AtomicU64 = AtomicU64::new(0);
/// Of them, those for the title's budget.
static REFUSED_FOR_BUDGET: AtomicU64 = AtomicU64::new(0);

/// Warm-pool streaming blocks evicted since the start (never reset by [`line`],
/// read by [`crate::hitch_light`]).
static WARM_EVICTED_TOTAL: AtomicU64 = AtomicU64::new(0);

/// Warm-pool streaming blocks evicted since the start.
pub(crate) fn warm_evicted_so_far() -> u64 {
    WARM_EVICTED_TOTAL.load(Relaxed)
}

/// The hand-outs refused since the start (`crate::loadwatch`).
pub(crate) fn refused_so_far() -> u64 {
    REFUSED_TOTAL.load(Relaxed)
}

/// Whether the title holds the game for the streaming around a point
/// ([`STREAMING_PAUSE`]).
pub(crate) fn held_for_streaming() -> bool {
    streaming_hold() == Some(true)
}

/// [`held_for_streaming`], or `None` where the pause byte is not known.
pub(crate) fn streaming_hold() -> Option<bool> {
    let pause = TITLE.get()?.pause;
    // SAFETY: a byte in the title's mapped image where `pause` is known,
    // read as in `Locked::streaming_pause`.
    (pause != 0).then(|| unsafe { (pause as *const u8).read_volatile() } & STREAMING_PAUSE != 0)
}

/// The streamed pool as the streaming pressure reads it: hand-outs refused
/// since the start (all, and those for the budget), and the title's pool use
/// and budget in bytes. `None` before the arena is open (the title's counters
/// are not known yet).
pub(crate) fn pressure_sample() -> Option<([u64; 2], u64, u64)> {
    if ARENA[1].load(Relaxed) == 0 {
        return None;
    }
    let (used, budget) = title_use();
    // The part first: read after the whole it could pass it.
    let for_budget = REFUSED_FOR_BUDGET.load(Relaxed);
    Some(([REFUSED_TOTAL.load(Relaxed), for_budget], used, budget))
}

/// The shortest time between two INFO lines of refused hand-outs.
const REFUSALS_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// Hand-outs refused for the title's budget, for room in the arena and at
/// the host's commit limit: how many, and the bytes they asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Refused {
    budget: u64,
    budget_bytes: u64,
    room: u64,
    room_bytes: u64,
    commit: u64,
    commit_bytes: u64,
}

/// Hand-outs refused since the last INFO line about them, so a pool held at
/// its budget shows in the log of every build (the frame line below is DEBUG
/// only) without a line each frame (#375).
struct Refusals {
    /// When the last line was said; `None` before the first.
    said: Option<std::time::Instant>,
    sum: Refused,
}

impl Refusals {
    const fn new() -> Self {
        Self {
            said: None,
            sum: Refused { budget: 0, budget_bytes: 0, room: 0, room_bytes: 0, commit: 0, commit_bytes: 0 },
        }
    }

    /// Adds the refusals of one report. Returns the refusals to say now and
    /// the time since the last line (`None` for the first), at most once a
    /// [`REFUSALS_EVERY`]; the sums start again from zero once said.
    fn note(
        &mut self,
        now: std::time::Instant,
        r: Refused,
    ) -> Option<(Refused, Option<std::time::Duration>)> {
        let sum = &mut self.sum;
        // Saturating: a garbage estimate must not panic a debug build.
        sum.budget = sum.budget.saturating_add(r.budget);
        sum.budget_bytes = sum.budget_bytes.saturating_add(r.budget_bytes);
        sum.room = sum.room.saturating_add(r.room);
        sum.room_bytes = sum.room_bytes.saturating_add(r.room_bytes);
        sum.commit = sum.commit.saturating_add(r.commit);
        sum.commit_bytes = sum.commit_bytes.saturating_add(r.commit_bytes);
        if sum.budget == 0 && sum.room == 0 && sum.commit == 0 {
            return None;
        }
        let since = self.said.map(|s| now.saturating_duration_since(s));
        if since.is_some_and(|d| d < REFUSALS_EVERY) {
            return None;
        }
        self.said = Some(now);
        Some((std::mem::take(&mut self.sum), since))
    }

    /// Whether refusals are summed but not said yet.
    fn held(&self) -> bool {
        self.sum != Refused::default()
    }
}

/// Whether a report must take [`REFUSALS`]' lock: it has refusals (or their
/// bytes) to add, or some are held for a later line.
fn must_note(r: Refused, held: bool) -> bool {
    held || r != Refused::default()
}

/// The INFO line of the refusals `r` said `since` the last (`None`: since
/// the start), with the title's pool's use and budget in bytes and where
/// the budget came from ([`budget_from`]).
fn refusals_line(
    r: Refused,
    since: Option<std::time::Duration>,
    used: u64,
    budget: u64,
    from: &str,
) -> String {
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    let since = since.map_or_else(
        || "since the start".to_owned(),
        |d| format!("in the last {} s", d.as_secs()),
    );
    let refusals = if r.budget == 1 { "refusal" } else { "refusals" };
    // Said only when there were any: the host's commit limit is rare.
    let commit = if r.commit == 0 {
        String::new()
    } else {
        format!(" and {} of {:.1} MB at Windows' commit limit (os error 1455)", r.commit, mb(r.commit_bytes))
    };
    format!(
        "streamed memory: {} {refusals} of {:.1} MB in all for the title's budget and {} of {:.1} MB \
         for room in the arena{commit} {since} (in use {:.1} MB of a {:.1} MB budget, {from}); while \
         refused, the title may show lower-detail or missing streamed models and textures",
        r.budget,
        mb(r.budget_bytes),
        r.room,
        mb(r.room_bytes),
        mb(used),
        mb(budget),
    )
}

/// Refusals for the title's budget in one line's period (at least
/// [`REFUSALS_EVERY`]) from which a budget asked for at launch is said to
/// keep the pool full; start-up blips are a few.
const STARVED_REFUSALS: u64 = 10_000;

/// Whether the refusals `r` of one line show the budget asked for at launch
/// ([`BUDGET_ASKED`]) keeping the pool full. Not from the use: a period of
/// millions had more than a MB free. A budget the user did not set never is.
fn starved_by_asked_budget(r: Refused, from: u8) -> bool {
    from == BUDGET_ASKED && r.budget >= STARVED_REFUSALS
}

/// The WARN line, said once, of the refusals `r` said `since` the last under
/// a `budget` (bytes) asked for at launch ([`starved_by_asked_budget`]).
fn starved_line(r: Refused, since: Option<std::time::Duration>, budget: u64) -> String {
    let since = since.map_or_else(
        || "since the start".to_owned(),
        |d| format!("in the last {} s", d.as_secs()),
    );
    format!(
        "streamed memory: the title's budget of {} MB was asked for at launch, and {} streamed loads were \
         refused for it {since}; the title asks for them again, so streamed models and textures stay \
         lower-detail or missing. On an 8 GB card, turn ray tracing off first: it frees card memory for \
         textures. If the card has the memory, raise the budget with a line XIAOHU_STREAM_BUDGET=<MB> \
         in victory-settings.txt (or --stream-budget <MB>), or remove that line to go back to the default",
        budget >> 20,
        r.budget,
    )
}

/// Whether [`starved_line`] was said.
static STARVED_SAID: AtomicBool = AtomicBool::new(false);

static REFUSALS: Mutex<Refusals> = Mutex::new(Refusals::new());
/// [`Refusals::held`] as of the last report, so a report with nothing
/// refused and nothing held skips the lock.
static REFUSALS_HELD: AtomicBool = AtomicBool::new(false);

/// The title's streamed pool's use and budget, in bytes.
fn title_use() -> (u64, u64) {
    let t = title();
    // SAFETY: the title's counters, eight bytes each in its image; read
    // without its lock, for the log.
    unsafe {
        (
            (t.used as *const u64).read_volatile(),
            (t.budget as *const u64).read_volatile(),
        )
    }
}

/// The shortest time between two INFO lines of content given up.
/// The shortest time between two lines of content given up once the session's
/// first has gone out at INFO.
const GIVEN_UP_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// Content given up since the last line about it, so a pool losing pages shows
/// in the log of every build (the frame line below is DEBUG only, and its own
/// window counters are compiled out of a release build) without a line each
/// second.
///
/// The first line of a session is INFO and the rest DEBUG, because giving
/// pages back is **routine**: [`crate::streamed::placed`] discards the
/// texture pages of every chunk it places, so a healthy pool feeding a moving
/// camera does this constantly. Said at INFO every minute it would bury the
/// file it is meant to help read, and it would stop meaning "something went
/// missing". One INFO line states the fact once; the rate is what the log is
/// for, and `XIAOHU_LOG` can turn the rest on.
struct GivenUp {
    /// When the last line was said; `None` before the first.
    said: Option<std::time::Instant>,
    /// [`crate::mips::given_up_bytes`] as of the last report.
    seen: u64,
    /// Bytes given up since the last line: added to at each report, said
    /// (and reset) when the line goes out.
    pending: u64,
}

impl GivenUp {
    const fn new() -> Self {
        Self { said: None, seen: 0, pending: 0 }
    }

    /// Adds one report's total and returns the bytes to say now with the
    /// time since the last line (`None` for the first) and whether this is
    /// the session's first line, at most once a [`GIVEN_UP_EVERY`]; the bytes
    /// start again from zero once said.
    fn note(
        &mut self,
        now: std::time::Instant,
        total: u64,
    ) -> Option<(u64, Option<std::time::Duration>, bool)> {
        // Saturating: the total counts from the start, so this cannot go
        // back, but a garbage figure must not panic a debug build.
        self.pending = self.pending.saturating_add(total.saturating_sub(self.seen));
        // Monotonic even if two reports arrive out of order: a caller samples
        // the total before taking the lock, so an older sample can reach
        // `note` after a newer one. Setting `seen` backwards would make the
        // next report count the same bytes again (a double count in a line
        // meant to be conservative). The total only ever rises, so the larger
        // sample is always the newer one.
        self.seen = self.seen.max(total);
        if self.pending == 0 {
            return None;
        }
        let since = self.said.map(|s| now.saturating_duration_since(s));
        let first = self.said.is_none();
        if since.is_some_and(|d| d < GIVEN_UP_EVERY) {
            return None;
        }
        self.said = Some(now);
        Some((std::mem::take(&mut self.pending), since, first))
    }
}

static GIVEN_UP: Mutex<GivenUp> = Mutex::new(GivenUp::new());

/// Takes this report's [`crate::mips::given_up_bytes`] and returns the bytes
/// given up to say now, or `None` if no line is due.
///
/// The lock is taken on every report, with no atomics in front of it. A
/// fast path that skipped the lock when "nothing moved and nothing is held"
/// cannot be made correct with two relaxed counters: a report can read
/// `held = false` before another thread's report sets `held = true` and
/// advances `seen`, then read that new `seen`, and skip the lock while bytes
/// are held for a line. If the total never rose again those bytes would
/// never be said. One counter would have to carry both facts, i.e. be the
/// same lock under another name.
///
/// What the unlock costs is nothing worth the care: [`line`] runs off the
/// meter's frame, so this is a few times a second on the presenter's own
/// thread, and `note` returns before doing any work when there is nothing to
/// say.
///
/// The window figure has to be a difference taken here. `mips` counts the
/// total since the start in every build ([`crate::mips::given_up_bytes`]),
/// but the per-window counters for the same quantity beside it
/// (`DISCARDED_BYTES`, `RESET_BYTES`) are compiled out of a release build
/// (`crate::mips::add`), and the one line that prints them is DEBUG.
fn given_up_since(
    now: std::time::Instant,
) -> Option<(u64, Option<std::time::Duration>, bool)> {
    let total = crate::mips::given_up_bytes();
    let mut g = GIVEN_UP.lock().unwrap_or_else(|e| e.into_inner());
    // `note` keeps `seen` monotonic itself, so a sample taken before another
    // caller's is harmless: it adds nothing and says nothing.
    g.note(now, total)
}

/// The line of `bytes` of loaded textures' pages given up `since` the last
/// line (`None`: since the process started).
///
/// It does not say whether anything was also refused for the budget: that
/// has a line of its own (#631), and guessing here could contradict it.
/// What it does say is where the bytes went, because that is the part a
/// reader of the log would otherwise have to infer from silence.
///
/// The first line counts from process start, not from the layer's start:
/// [`crate::mips::given_up_bytes`] is a plain atomic that begins at zero, and
/// nothing seeds it, so the only interval the first figure can honestly be is
/// the whole process's.
fn given_up_line(bytes: u64, since: Option<std::time::Duration>) -> String {
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    let since = since.map_or_else(
        || "since the process started".to_owned(),
        |d| format!("in the last {} s", d.as_secs()),
    );
    format!(
        "streamed memory: {:.1} MB of loaded textures' pages given up to the system {since}; those bytes are still \
         committed and their textures are on the card, so a texture read again from there is fetched from storage \
         rather than found in the PC's memory",
        mb(bytes)
    )
}

/// The allocator's frame line, in every build, beside the line of changes
/// of title memory's mapping (`crate::host`).
///
/// The `commits` and `decommits` fields report [`COMMITS`] and [`DECOMMITS`], which
/// count `VirtualAlloc`/`VirtualFree` syscalls (coalesced runs), not individual pages
/// or uncoalesced block counts.
pub(crate) fn line(frames: f64) {
    if ARENA[1].load(Relaxed) == 0 {
        return;
    }
    let n: [u64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed));
    let c: [f64; COUNTS] = n.map(|n| n as f64 / frames);
    let mb = |b: u64| b as f64 / (1 << 20) as f64;
    let refused = Refused {
        budget: n[REFUSED_BUDGET],
        budget_bytes: n[REFUSED_BUDGET_BYTES],
        room: n[REFUSED_ROOM],
        room_bytes: n[REFUSED_ROOM_BYTES],
        commit: n[REFUSED_COMMIT],
        commit_bytes: n[REFUSED_COMMIT_BYTES],
    };
    let said = if must_note(refused, REFUSALS_HELD.load(Relaxed)) {
        let mut r = REFUSALS.lock().unwrap_or_else(|e| e.into_inner());
        let said = r.note(std::time::Instant::now(), refused);
        REFUSALS_HELD.store(r.held(), Relaxed);
        said
    } else {
        None
    };
    if let Some((r, since)) = said {
        let (used, budget) = title_use();
        let from = BUDGET_FROM.load(Relaxed);
        let words = budget_from(from);
        tracing::info!("{}", refusals_line(r, since, used, budget, words));
        if starved_by_asked_budget(r, from) && !STARVED_SAID.swap(true, Relaxed) {
            tracing::warn!("{}", starved_line(r, since, budget));
        }
    }
    // Content the pool gave back to the system while refusing nothing: the
    // case the refusal line above (#631) cannot cover, and the common one once
    // the pool rests at its budget rather than above it. Above the DEBUG return
    // below, so it can be said in every build - at INFO once a session, since
    // `crate::streamed::placed` gives pages up routinely and a repeating INFO
    // line would both bury the log and stop meaning anything; every later
    // line is DEBUG.
    if let Some((bytes, since, first)) = given_up_since(std::time::Instant::now()) {
        if first {
            tracing::info!("{}", given_up_line(bytes, since));
        } else {
            tracing::debug!("{}", given_up_line(bytes, since));
        }
    }
    let placed_ever = PLACED_DECOMMITTED_EVER.load(Relaxed);
    if placed_ever > 0 {
        let placed_now = PLACED_DECOMMITTED_NOW.load(Relaxed);
        let recommits = PLACED_RECOMMITTED_ALLOC.load(Relaxed);
        let faults = PLACED_DECOMMIT_FAULTS.load(Relaxed);
        let refused = PLACED_REFUSALS.count();
        let msg = format!(
            "streamed memory: placed-texture pages decommitted {:.1} MB now ({:.1} MB ever, {:.1} MB recommitted by allocator, {} page faults, {} recommits refused by Windows)",
            mb(placed_now),
            mb(placed_ever),
            mb(recommits),
            faults,
            refused,
        );
        if !PLACED_INFO_SAID.swap(true, Relaxed) {
            tracing::info!("{msg}");
        } else {
            tracing::debug!("{msg}");
        }
        let waited = PLACED_WAITED[0].load(Relaxed);
        if waited > PLACED_WAITED_SAID.fetch_max(waited, Relaxed) {
            tracing::warn!(
                pages = waited,
                longest_ms = PLACED_WAITED[1].load(Relaxed) * 10,
                "streamed memory: Windows refused pages of loaded textures at its commit limit and gave them after a \
                 wait (XIAOHU_PLACED_FAULT_WAIT)"
            );
        }
        // A refusal in the fault handler, which cannot log, that the
        // process outlived (the access was caught by the title).
        say_placed_refusal();
    }
    say_slots_under_read(slot_protect_enabled());
    let protect_checks = SLOTS_PROTECT_CHECKS_EVER.load(Relaxed);
    if protect_checks > 0 && slot_protect_enabled() {
        let held_ever = SLOTS_UNDER_READ_EVER.load(Relaxed);
        let settled_ever = SLOTS_HELD_SETTLED_EVER.load(Relaxed);
        if !SLOT_PROTECT_INFO_SAID.swap(true, Relaxed) {
            let held_now = state().as_ref().map_or(0, State::held_slot_count);
            tracing::info!(
                checks = protect_checks,
                held_ever,
                settled_ever,
                held_now,
                "streamed memory: 4 KiB slot protection active (XIAOHU_PAGER_SLOT_PROTECT=1)"
            );
        }
    }
    // The registry walk and allocator lock below are only for the debug
    // line. Do not stop a title present or streaming worker for a hidden line.
    if !tracing::enabled!(tracing::Level::DEBUG) { return; }
    let (counted, resting, held_slots, warm_bytes) =
        state().as_ref().map_or((0, 0, 0, 0), |s| (s.counted, s.resting.len(), s.held_slot_count(), s.warm.bytes()));
    let (used, budget) = title_use();
    let (textures, texture_bytes, texture_pages) =
        crate::texevents::placed_in(ARENA[0].load(Relaxed) as u64, ARENA[1].load(Relaxed) as u64);
    tracing::debug!(
        "streamed memory per frame (the layer's allocator): handed out {:.1} CPU blocks, {:.1} GPU blocks, {:.1} CPU \
         slot runs, {:.1} GPU slot runs ({:.1} new small pages); given back {:.1} CPU blocks, {:.1} GPU blocks, \
         {:.1} CPU slot runs, {:.1} GPU slot runs ({:.1} small pages emptied, {:.2} trims, {:.2} blocks made small \
         pages); refused {:.2} for the budget, {:.2} maps undone, {:.2} for room in the arena, {:.2} at the host's \
         commit limit; blocks given back \
         under a read {:.2} (resting now {}), slots given back under a read {:.2} (held now {}); now in use {:.1} MB by its count, {:.1} MB by the title's \
         (g_mem_stream_pool_used, budget {:.1} MB), arena committed {:.1} MB ({:.1} commits and {:.1} decommits a \
         frame, {:.3} ms in them), \
         warm pool {:.1} MB ({:.1} hits, {:.1} misses, {:.1} evicted); \
         {:.1} asks whether a storage read writes a block, {:.3} ms in them; \
         textures placed in it now {} of \
         {:.1} MB, {:.1} MB of that on pages that hold nothing else; loaded textures' pages given up to the system \
         since the start {:.1} MB; broken invariants since the start {}",
        c[BLOCKS_CPU],
        c[BLOCKS_GPU],
        c[SLOTS_CPU],
        c[SLOTS_GPU],
        c[SMALL_PAGES],
        c[FREED_CPU],
        c[FREED_GPU],
        c[FREED_SLOTS_CPU],
        c[FREED_SLOTS_GPU],
        c[SMALL_EMPTIED],
        c[TRIMS],
        c[MADE_SMALL],
        c[REFUSED_BUDGET],
        c[REFUSED_MAPS],
        c[REFUSED_ROOM],
        c[REFUSED_COMMIT],
        c[RESTED],
        resting,
        c[SLOTS_HELD],
        held_slots,
        mb(counted),
        mb(used),
        mb(budget),
        mb(COMMITTED.load(Relaxed)),
        c[COMMITS],
        c[DECOMMITS],
        c[SYSTEM_NS] / 1e6,
        mb(warm_bytes),
        c[WARM_HITS],
        c[WARM_MISSES],
        c[WARM_EVICTED],
        c[IN_FLIGHT_ASKS],
        c[IN_FLIGHT_NS] / 1e6,
        textures,
        mb(texture_bytes),
        mb(texture_pages),
        mb(crate::mips::given_up_bytes()),
        BREACHES.load(Relaxed),
    );
}

#[cfg(test)]
mod tests {
    #[test]
    fn pager_run_lookup_matches_every_small_page_bitmap() {
        let lengths = super::build_run_lengths();
        for used in 0..=u16::MAX {
            assert_eq!(u32::from(lengths[usize::from(used)]), super::longest_free(used).1, "bitmap {used:#06x}");
        }
    }

    use super::*;
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    #[test]
    fn small_category_budgets_keep_the_titles_and_large_ones_scale() {
        const MB: u64 = 1 << 20;
        // The title's ten budgets on Series S, and a pool lowered from its
        // 3977 MB to 2000 MB.
        let title = [1029, 96, 100, 80, 100, 16, 8, 16, 1, 0].map(|c| c * MB);
        let (own, asked) = (3977 * MB, 2000 * MB);
        let got = category_budgets(title, asked, own);
        assert_eq!(got[5..], title[5..], "a small category keeps the title's");
        for (c, got) in title[..5].iter().zip(&got[..5]) {
            let exact = c * (asked / MB) / (own / MB);
            assert!(
                *got <= exact && exact - got < 64 * 1024,
                "{c}: {got} is not {exact} to 64 KiB"
            );
            assert_eq!(got & 0xFFFF, 0, "a multiple of 64 KiB");
        }
        // Series X's small ones (64, 8, 64 and 1 MiB) are kept too.
        let x = [1029, 96, 100, 80, 100, 64, 8, 64, 1, 0].map(|c| c * MB);
        let got_x = category_budgets(x, asked, own);
        assert_eq!(got_x[5..], x[5..]);
        assert_eq!(got_x[..5], got[..5], "the large ones as on Series S");
        // A pool at the title's (no lowering asked) changes nothing.
        assert_eq!(category_budgets(title, own, own), title.map(|c| c & !0xFFFF));
    }

    /// The kept small budgets never take the categories past the lowered
    /// pool: the large ones absorb them, and are never above the pool's
    /// ratio.
    #[test]
    fn category_budgets_stay_within_the_lowered_pool() {
        const MB: u64 = 1 << 20;
        let title = [1029, 96, 100, 80, 100, 64, 8, 64, 1, 0].map(|c| c * MB);
        let sum = |b: [u64; CATEGORIES]| b.iter().sum::<u64>();
        // The title's own pool, and one its categories nearly fill, where
        // keeping the small ones would pass a lowered pool.
        for own in [3977 * MB, sum(title)] {
            for asked in (138 * MB..own).step_by(37 * MB as usize) {
                let got = category_budgets(title, asked, own);
                assert!(sum(got) <= asked, "{own} to {asked}: {} past the pool", sum(got));
                assert_eq!(got[5..], title[5..], "{own} to {asked}: the small ones kept");
                for (c, got) in title[..5].iter().zip(&got[..5]) {
                    let ratio = (u128::from(*c) * u128::from(asked) / u128::from(own)) as u64;
                    let ratio = ratio & !0xFFFF;
                    assert!(*got <= ratio, "{own} to {asked}: {got} above the ratio's {ratio}");
                }
            }
        }
        // At the title's pool, 3977 MB, the large ones keep the pool's ratio.
        let got = category_budgets(title, 2000 * MB, 3977 * MB);
        assert_eq!(got[0], ((1029 * MB as u128 * 2000 / 3977) as u64) & !0xFFFF);
        // At exact equality, the small categories still fit and stay intact;
        // the large categories take zero rather than scaling every category.
        let small_total = title[5..].iter().sum::<u64>();
        let exact = category_budgets(title, small_total, 3977 * MB);
        assert_eq!(exact[5..], title[5..]);
        assert!(exact[..5].iter().all(|&c| c == 0));
        assert_eq!(sum(exact), small_total);

        // A pool too small for the small ones alone lowers all in its ratio.
        let tiny = category_budgets(title, 100 * MB, 3977 * MB);
        assert!(sum(tiny) <= 100 * MB);
        assert_eq!(tiny[5], ((64 * MB as u128 * 100 / 3977) as u64) & !0xFFFF);
    }

    /// [`lower_budget`] with an asked budget: the title's pool budget is the
    /// asked one, the small categories keep theirs and the large ones are
    /// lowered.
    #[test]
    fn lower_budget_keeps_the_small_categories_in_the_title() {
        const MB: u64 = 1 << 20;
        let _serial = title_of_statics(0, 3977 * MB);
        let title = [1029, 96, 100, 80, 100, 16, 8, 16, 1, 0].map(|c| c * MB);
        for (at, c) in TEST_CATEGORIES.iter().zip(title) {
            at.store(c, Relaxed);
        }
        ASKED.store(2000 * MB, Relaxed);
        lower_budget();
        let now = TEST_CATEGORIES.each_ref().map(|c| c.swap(0, Relaxed));
        ASKED.store(0, Relaxed);
        BUDGET_FROM.store(BUDGET_TITLES, Relaxed);
        // On by this PC's own card, or not: not for the tests after.
        RESCUE.store(false, Relaxed);
        RESCUE_WAITS.store(false, Relaxed);
        assert_eq!(TEST_BUDGET.load(Relaxed), 2000 * MB);
        assert_eq!((OWN.load(Relaxed), LOWERED.load(Relaxed)), (3977 * MB, 2000 * MB));
        assert_eq!(ELASTIC_MOST.load(Relaxed), 0, "a budget asked for is a cap");
        assert_eq!(now, category_budgets(title, 2000 * MB, 3977 * MB));
        assert_eq!(now[5..], title[5..]);
        assert!(now[0] < title[0]);
        assert!(now.iter().sum::<u64>() <= 2000 * MB);
    }

    fn sample(system: u64, budget: u64) -> Option<crate::cardmem::Figures> {
        Some(crate::cardmem::Figures { system, budget, used: 0 })
    }

    #[test]
    fn uma_gate_uses_uncapped_local_budget_and_share_uses_process_cap() {
        let uma = |system, budget| {
            auto_stream_budget_for_adapter(sample(system, budget), 128 << 20, Some(true))
        };
        assert_eq!(uma(6 << 30, 6 << 30), AUTO_FLOOR);
        assert_eq!(uma(9 << 30, 9 << 30), 3 << 30);
        assert_eq!(uma(10 << 30, 6 << 30), 0);
        assert_eq!(uma(12 << 30, 6 << 30), 0);
        assert_eq!(uma(12 << 30, 1), 0);
        // Exhaustion overrides the gate. The live zero sample has both fields zero.
        assert_eq!(uma(12 << 30, 0), AUTO_FLOOR);
        assert_eq!(uma(0, 0), AUTO_FLOOR);
    }

    #[test]
    fn uma_budget_floors_shares_that_round_to_zero() {
        for budget in [0, 1, 196_607, 196_608] {
            let figures = sample(8 << 30, budget);
            let asked = auto_stream_budget_for_adapter(figures, 128 << 20, Some(true));
            assert_eq!(asked, AUTO_FLOOR, "budget = {budget}");
            assert_eq!(lower_pool_budget(4 << 30, asked), Some(AUTO_FLOOR));
        }
    }

    #[test]
    fn live_stream_admission_tracks_pressure() {
        const MIB: u64 = 1 << 20;
        let ceiling = 4000 * MIB;
        assert_eq!(admission_budget(ceiling, 0, 0), ceiling);
        assert_eq!(admission_budget(ceiling, 1429 * MIB, 0), 2571 * MIB);
        assert_eq!(admission_budget(ceiling, u64::MAX, 0), 2000 * MIB);
        assert_eq!(admission_budget(ceiling, 1, 0), ceiling - PAGE as u64);
        assert_eq!(admission_budget(ceiling, u64::MAX, 3000 * MIB), 3000 * MIB);
    }

    #[test]
    fn uma_ignores_the_dedicated_reservation_with_and_without_a_cap() {
        const MIB: u64 = 1 << 20;
        let uma = |process| {
            auto_stream_budget_for_adapter(sample(9_240 * MIB, process), 4_002 * MIB, Some(true))
        };
        assert_eq!(uma(9_240 * MIB), 3_080 * MIB);
        // 8,924 MiB / 3, rounded down to 64 KiB, is 2,974.625 MiB.
        assert_eq!(uma(8_924 * MIB), 2_974 * MIB + 640 * 1024);
    }

    #[test]
    fn missing_figures_or_unknown_architecture_keeps_the_title_pool() {
        for uma in [Some(false), Some(true)] {
            assert_eq!(auto_stream_budget_for_adapter(None, 8 << 30, uma), 0);
        }
        let figures = sample(8 << 30, 4 << 30);
        assert_eq!(auto_stream_budget_for_adapter(figures, 8 << 30, None), 0);
        assert_eq!(auto_stream_budget_for_adapter(figures, 8 << 30, Some(false)), AUTO_FLOOR);
    }

    #[test]
    fn discrete_budget_keeps_the_dedicated_gate_and_zero_share_policy() {
        let discrete = |dedicated, budget| {
            auto_stream_budget_for_adapter(sample(9 << 30, budget), dedicated, Some(false))
        };
        for budget in [0, 1, 196_607] {
            assert_eq!(discrete(8 << 30, budget), 0, "budget = {budget}");
        }
        assert_eq!(discrete(8 << 30, 196_608), AUTO_FLOOR);
        assert_eq!(discrete(0, 8 << 30), 0);
        assert_eq!(discrete(10 << 30, 8 << 30), 0);
        assert_eq!(discrete(16 << 30, 4 << 30), 0);
        // 8 GiB of room, the lesser of the two, less the 4 GiB rest.
        assert_eq!(discrete(8 << 30, 9 << 30), 4 << 30);
        assert_eq!(discrete(9 << 30, 8 << 30), 4 << 30);
        assert_eq!(discrete(6 << 30, 5226 << 20), AUTO_FLOOR);
        assert_eq!(AUTO_FLOOR & 0xFFFF, 0);
    }

    #[test]
    fn discrete_budget_is_the_room_less_the_rest() {
        const MIB: u64 = 1 << 20;
        let discrete = |dedicated: u64, budget: u64| {
            auto_stream_budget_for_adapter(
                sample(9 << 30, budget * MIB),
                dedicated * MIB,
                Some(false),
            )
        };
        // The room is the lesser of the budget and the dedicated memory;
        // 4,096 MiB of it stays for the rest.
        assert_eq!(discrete(7_956, 7_188), (7_188 - 4_096) * MIB);
        assert_eq!(discrete(7_956, 6_500), (6_500 - 4_096) * MIB);
        assert_eq!(discrete(7_956, 7_956), (7_956 - 4_096) * MIB);
        assert_eq!(discrete(7_956, 9_000), (7_956 - 4_096) * MIB);
        // 6,496 - 4,096 is the floor itself; less room keeps the floor.
        assert_eq!(discrete(7_956, 6_496), AUTO_FLOOR);
        assert_eq!(discrete(6_144, 5_226), AUTO_FLOOR);
        assert_eq!(discrete(4_096, 3_600), AUTO_FLOOR);
        // Just under the 10 GiB gate the share can exceed a title's pool,
        // which then stays, and still lowers a larger one.
        let share = discrete(10_200, 9_100);
        assert_eq!(share, (9_100 - 4_096) * MIB);
        assert_eq!(lower_pool_budget(4_000 * MIB, share), None);
        assert_eq!(lower_pool_budget(6_000 * MIB, share), Some(share));
        // Unaligned OS budgets round down to whole 64 KiB pages.
        let raw = |dedicated_bytes: u64, budget_bytes: u64| {
            auto_stream_budget_for_adapter(
                sample(9 << 30, budget_bytes),
                dedicated_bytes,
                Some(false),
            )
        };
        assert_eq!(raw(7_956 * MIB, 7_188 * MIB + 0x1234), (7_188 - 4_096) * MIB);
        assert_eq!(raw(7_956 * MIB, 7_188 * MIB + 0xFFFF), (7_188 - 4_096) * MIB);
        assert_eq!(
            raw(7_956 * MIB, 7_188 * MIB + 0x10000),
            (7_188 - 4_096) * MIB + 0x10000
        );
    }

    #[test]
    fn discrete_budget_under_the_gate_never_falls_below_a_third_or_the_floor() {
        const STEP: u64 = 64 << 20;
        let discrete = |dedicated: u64, budget: u64| {
            auto_stream_budget_for_adapter(sample(9 << 30, budget), dedicated, Some(false))
        };
        let mut previous = 0;
        for room in (1..(10 << 30) / STEP).map(|i| i * STEP) {
            let least = ((room / 3) & !0xFFFF).max(AUTO_FLOOR);
            // The room set by both figures, by the budget, and by the card.
            let shares = [
                discrete(room, room),
                discrete((10 << 30) - STEP, room),
                discrete(room, 16 << 30),
            ];
            for asked in shares {
                assert!(asked >= least, "room = {room}: {asked} below {least}");
                assert_eq!(
                    asked & 0xFFFF,
                    0,
                    "room = {room}: {asked} not whole 64 KiB pages"
                );
                assert_eq!(
                    asked, shares[0],
                    "room = {room}: the share depends on the room alone"
                );
            }
            assert!(
                shares[0] >= previous,
                "room = {room}: {} below {previous}",
                shares[0]
            );
            previous = shares[0];
        }
    }

    #[test]
    fn explicit_budget_can_be_below_the_floor_but_never_raises_the_pool() {
        let explicit = 1500 << 20;
        assert_eq!(lower_pool_budget(4 << 30, explicit), Some(explicit));
        assert_eq!(lower_pool_budget(0, explicit), None);
        assert_eq!(lower_pool_budget(explicit, AUTO_FLOOR), None);
        assert_eq!(lower_pool_budget(AUTO_FLOOR, AUTO_FLOOR), None);
        assert_eq!(lower_pool_budget(4 << 30, 0), None);
    }
    #[test]
    fn stream_budget_8gb_respects_local_and_explicit_caps() {
        const MIB: u64 = 1 << 20;
        let budget = |local: Option<u64>, cap, floor| {
            stream_budget_8gb(8192 * MIB, local.map(|v| v * MIB), cap, floor)
        };
        assert_eq!(budget(Some(7600), None, None), Some(5040 * MIB));
        assert_eq!(budget(Some(10000), None, None), Some(5632 * MIB));
        assert_eq!(budget(Some(7600), Some(5500), None), Some(2940 * MIB));
        assert_eq!(budget(Some(4800), None, None), Some(2500 * MIB));
        assert_eq!(budget(Some(2000), None, Some(3000 * MIB)), Some(2000 * MIB));
        assert_eq!(budget(None, Some(1900), None), Some(1900 * MIB));
        assert_eq!(budget(None, None, None), Some(2500 * MIB));
        // A zero or tiny reading counts as missing: the fixed profile budget.
        assert_eq!(budget(Some(0), None, None), Some(2500 * MIB));
        assert_eq!(stream_budget_8gb(8 << 30, Some(65537), None, None), Some(2500 * MIB));
        assert_eq!(budget(Some(1023), Some(1900), None), Some(1900 * MIB));
        for mb in [0, 6144, 6500, 8704, 12288] {
            assert_eq!(stream_budget_8gb(mb * MIB, Some(7600 * MIB), None, None), None);
        }
    }

    #[test]
    fn auto_stream_budget_switch_defaults_off() {
        assert!(!auto_stream_budget_enabled_from(None));
        assert!(!auto_stream_budget_enabled_from(Some("")));
        assert!(!auto_stream_budget_enabled_from(Some("0")));
        assert!(!auto_stream_budget_enabled_from(Some("off")));
        assert!(auto_stream_budget_enabled_from(Some("1")));
        assert!(auto_stream_budget_enabled_from(Some(" on ")));
        assert!(auto_stream_budget_enabled_from(Some("true")));
    }

    #[test]
    fn stream_budget_floor_switch_defaults_off_and_clamps_low_budgets() {
        const MIB: u64 = 1 << 20;
        assert_eq!(parse_stream_budget_floor(None), Ok(None));
        assert_eq!(parse_stream_budget_floor(Some("")), Ok(None));
        assert_eq!(parse_stream_budget_floor(Some("0")), Ok(None));
        assert_eq!(parse_stream_budget_floor(Some("off")), Ok(None));
        assert_eq!(parse_stream_budget_floor(Some("false")), Ok(None));
        assert_eq!(parse_stream_budget_floor(Some("no")), Ok(None));
        assert_eq!(
            parse_stream_budget_floor(Some("1")),
            Ok(Some(STREAM_BUDGET_FLOOR_DEFAULT_MB * MIB))
        );
        assert_eq!(
            parse_stream_budget_floor(Some(" on ")),
            Ok(Some(STREAM_BUDGET_FLOOR_DEFAULT_MB * MIB))
        );
        assert_eq!(parse_stream_budget_floor(Some("2304")), Ok(Some(2304 * MIB)));
        assert!(parse_stream_budget_floor(Some("bogus")).is_err());
        assert!(parse_stream_budget_floor(Some("1048577")).is_err());

        let floor = Some(STREAM_BUDGET_FLOOR_DEFAULT_MB * MIB);
        assert_eq!(apply_stream_budget_floor(1500 * MIB, None), (1500 * MIB, false));
        assert_eq!(apply_stream_budget_floor(0, floor), (0, false));
        assert_eq!(
            apply_stream_budget_floor(1500 * MIB, floor),
            (2500 * MIB, true)
        );
        assert_eq!(
            apply_stream_budget_floor(2500 * MIB, floor),
            (2500 * MIB, false)
        );
        assert_eq!(
            apply_stream_budget_floor(3000 * MIB, floor),
            (3000 * MIB, false)
        );
        // 64 KiB alignment preserved on odd byte floors.
        assert_eq!(
            apply_stream_budget_floor(1500 * MIB, Some((2300 * MIB) + 123)),
            (2300 * MIB, true)
        );
    }

    fn refused(budget: u64, budget_bytes: u64, room: u64, room_bytes: u64) -> Refused {
        Refused { budget, budget_bytes, room, room_bytes, commit: 0, commit_bytes: 0 }
    }

    #[test]
    fn deferred_rect_read_loses_its_slot_on_partial_free_or_trim() {
        use crate::pieces::test_support::{ADDRESS, PieceRange};
        use crate::pieces::{Reader, readable_piece};

        // Only existing slots may be handed out. A full budget rules out
        // allocating another page even if the free-run index is broken.
        static FULL: AtomicU64 = AtomicU64::new(PAGE as u64);
        static COUNTERS: OnceLock<Title> = OnceLock::new();
        extern "system" fn unlock(_: usize) {}
        let mut reap = crate::texevents::UnmapReap::default();
        let t = Locked(COUNTERS.get_or_init(|| Title {
            lock: 0,
            lock_fn: 0,
            unlock_fn: unlock as *const () as usize,
            used: FULL.as_ptr() as usize,
            budget: FULL.as_ptr() as usize,
            starved: 0,
            peak: 0,
            categories: 0,
            pause: 0,
        }));
        let bytes = vec![0x11u8; 2 * PAGE];
        let base = bytes.as_ptr() as usize;
        let aligned = base.next_multiple_of(PAGE);
        let range = PieceRange::new();
        for trim_block in [false, true] {
            let mut st = State::new(aligned, 1);
            assert_eq!(st.buddy.take(0), Some(0));
            st.counted = PAGE as u64;
            let at = aligned + if trim_block { 15 * SLOT } else { SLOT };
            range.place(&bytes[at - base..at - base + 48]);
            let (from, piece) = readable_piece(ADDRESS, 48, Reader::Rects);
            let piece = piece.expect("the slot has a piece");
            assert_eq!(from as usize, at);
            assert_eq!(piece.with_source(at, 48, || Some(())), Some(()));

            if trim_block {
                st.blocks.insert(0, Block { order: 0, kind: Kind::Cpu, committed: 1, there: 1 });
                trim(&mut st, &t, aligned, PAGE as u64, 15, &mut reap);
            } else {
                st.set_small(0, Small { gpu: false, used: 0b11, held: 0, there: true, open: true });
                st.unslot(&t, at, 1, "test", &mut reap);
            }
            assert_eq!(st.small[&0].used & 1, 1, "the sibling slot stays live");
            assert_eq!(st.slots_or_drain(&t, 1, false, 0, 0, false, false), Ok(at));
            assert_eq!(piece.with_source(at, 48, || Some(())), None);
            assert_eq!(st.counted, PAGE as u64);
        }
        drop(t);
        reap.reap();
    }

    #[test]
    fn settling_resting_entries_reuses_capacity_while_reads_remain_in_flight() {
        let mut resting = Vec::with_capacity(8);
        resting.extend([(1u32, 0usize, 1u32), (2, 0, 1), (3, 0, 1), (4, 0, 1)]);
        let capacity = resting.capacity();
        let mut released = [0u32; 2];
        let mut released_count = 0;

        settle_resting(
            &mut resting,
            |page, _| page % 2 == 0,
            |page, _, _| {
                released[released_count] = page;
                released_count += 1;
            },
        );

        released.sort_unstable();
        assert_eq!(released, [1, 3]);
        assert_eq!(resting.len(), 2);
        assert!(resting.iter().all(|(page, _, _)| page % 2 == 0));
        assert_eq!(resting.capacity(), capacity);

        for _ in 0..32 {
            settle_resting(
                &mut resting,
                |_, _| true,
                |_, _, _| panic!("in-flight entries must remain"),
            );
            assert_eq!(resting.capacity(), capacity);
        }
    }

    #[test]
    fn refusals_quiet_until_a_hand_out_is_refused() {
        let mut r = Refusals::new();
        let t0 = Instant::now();
        assert_eq!(r.note(t0, Refused::default()), None);
        assert_eq!(r.note(t0 + Duration::from_secs(600), Refused::default()), None);
    }

    #[test]
    fn first_refusal_said_at_once_then_at_most_once_a_period() {
        let mut r = Refusals::new();
        let t0 = Instant::now();
        assert_eq!(
            r.note(t0, refused(3, 3 << 20, 1, 64 << 10)),
            Some((refused(3, 3 << 20, 1, 64 << 10), None))
        );
        // Within the period: counted and summed, not said.
        assert_eq!(
            r.note(t0 + Duration::from_secs(1), refused(5, 5 << 20, 0, 0)),
            None
        );
        assert_eq!(
            r.note(
                t0 + REFUSALS_EVERY - Duration::from_millis(1),
                refused(2, 8 << 10, 4, 4 << 20)
            ),
            None
        );
        // At the period: the sums since the last line, per reason, and the time since it.
        assert_eq!(
            r.note(t0 + REFUSALS_EVERY, Refused::default()),
            Some((refused(7, (5 << 20) + (8 << 10), 4, 4 << 20), Some(REFUSALS_EVERY)))
        );
        // Counts and bytes start again from zero.
        assert_eq!(r.note(t0 + 3 * REFUSALS_EVERY, Refused::default()), None);
        assert_eq!(
            r.note(t0 + 3 * REFUSALS_EVERY, refused(0, 0, 2, 128 << 10)),
            Some((refused(0, 0, 2, 128 << 10), Some(2 * REFUSALS_EVERY)))
        );
    }

    #[test]
    fn refusals_line_says_the_bytes_refused_per_reason() {
        let line = refusals_line(
            refused(12, 48 << 20, 3, 1_258_291),
            Some(REFUSALS_EVERY),
            1998 << 20,
            2000 << 20,
            budget_from(BUDGET_AUTO),
        );
        assert_eq!(
            line,
            "streamed memory: 12 refusals of 48.0 MB in all for the title's budget and 3 of 1.2 MB \
             for room in the arena in the last 60 s (in use 1998.0 MB of a 2000.0 MB budget, \
             automatic for this card's memory); while refused, the title may show lower-detail or \
             missing streamed models and textures"
        );
        let first = refusals_line(
            refused(1, 64 << 10, 0, 0),
            None,
            0,
            0,
            budget_from(BUDGET_TITLES),
        );
        assert!(first.contains(
            "1 refusal of 0.1 MB in all for the title's budget and 0 of 0.0 MB for room in the \
             arena since the start (in use 0.0 MB of a 0.0 MB budget, the title's own)"
        ));
        let commit_only = Refused {
            budget: 0,
            budget_bytes: 0,
            room: 0,
            room_bytes: 0,
            commit: 4,
            commit_bytes: 2 << 20,
        };
        let mut tracker = Refusals::new();
        let t0 = std::time::Instant::now();
        assert_eq!(tracker.note(t0, commit_only), Some((commit_only, None)));
        let commit_line = refusals_line(
            commit_only,
            Some(REFUSALS_EVERY),
            1024 << 20,
            2000 << 20,
            budget_from(BUDGET_TITLES),
        );
        assert!(
            commit_line.contains("and 4 of 2.0 MB at Windows' commit limit (os error 1455) in the last 60 s"),
            "{commit_line}"
        );
        assert_eq!(budget_from(BUDGET_ASKED), "asked for at launch");
    }

    #[test]
    fn only_an_asked_budget_refusing_thousands_a_period_warns() {
        // The reporter's period (#4320): 28,034,417 refusals under 2600 MB
        // asked for at launch.
        let storm = refused(28_034_417, 4_842_576_000_000, 0, 0);
        use xiaohu_core::config::EnvSource;
        assert!(starved_by_asked_budget(storm, launch_budget_source(EnvSource::EnvOrLauncher).1));
        assert!(!starved_by_asked_budget(storm, launch_budget_source(EnvSource::Profile).1));
        // The user set nothing: the title's own budget, or the automatic one.
        assert!(!starved_by_asked_budget(storm, BUDGET_AUTO));
        assert!(!starved_by_asked_budget(storm, BUDGET_TITLES));
        // A start-up blip, and the boundary.
        for (n, warns) in [(4, false), (9_999, false), (10_000, true)] {
            let r = refused(n, n << 16, 0, 0);
            assert_eq!(starved_by_asked_budget(r, BUDGET_ASKED), warns, "{n}");
        }
        // Refusals for room in the arena are not the budget's.
        let room = refused(0, 0, 1_000_000, 0);
        assert!(!starved_by_asked_budget(room, BUDGET_ASKED));

        let line = starved_line(storm, Some(Duration::from_secs(60)), 2600 << 20);
        assert!(line.contains("2600 MB"), "{line}");
        assert!(line.contains("28034417 streamed loads"), "{line}");
        assert!(line.contains("in the last 60 s"), "{line}");
        assert!(line.contains("XIAOHU_STREAM_BUDGET=<MB>"), "{line}");
        assert!(line.contains("victory-settings.txt"), "{line}");
        assert!(line.contains("ray tracing off"), "{line}");
        assert!(!line.contains("settings menu"), "no such menu item: {line}");
        assert!(line.contains("--stream-budget"), "{line}");
    }

    #[test]
    fn the_lock_is_taken_only_with_refusals_new_or_held() {
        assert!(!must_note(Refused::default(), false));
        assert!(must_note(Refused::default(), true));
        assert!(must_note(refused(0, 0, 1, 0), false));
        // Bytes swapped in the report after their count still go in.
        assert!(must_note(refused(0, 64 << 10, 0, 0), false));
        let mut r = Refusals::new();
        let t0 = Instant::now();
        assert!(!r.held());
        assert!(r.note(t0, refused(1, 1, 0, 0)).is_some());
        assert!(!r.held());
        assert_eq!(r.note(t0, refused(0, 0, 1, 1)), None);
        assert!(r.held());
        assert!(r.note(t0 + REFUSALS_EVERY, Refused::default()).is_some());
        assert!(!r.held());
    }

    #[test]
    fn refusal_sums_saturate() {
        let mut r = Refusals::new();
        let t0 = Instant::now();
        assert!(r.note(t0, refused(1, 1, 0, 0)).is_some());
        assert_eq!(r.note(t0, refused(1, u64::MAX, 0, 0)), None);
        assert_eq!(
            r.note(t0 + REFUSALS_EVERY, Refused::default()),
            Some((refused(1, u64::MAX, 0, 0), Some(REFUSALS_EVERY)))
        );
    }

    static TEST_SERIAL: Mutex<()> = Mutex::new(());
    static TEST_TITLE_LOCK: AtomicBool = AtomicBool::new(false);
    static TEST_USED: AtomicU64 = AtomicU64::new(0);
    static TEST_BUDGET: AtomicU64 = AtomicU64::new(0);
    static TEST_STARVED: AtomicU8 = AtomicU8::new(0);
    static TEST_PEAK: AtomicU64 = AtomicU64::new(0);
    static TEST_CATEGORIES: [AtomicU64; CATEGORIES] = [const { AtomicU64::new(0) }; CATEGORIES];

    extern "system" fn test_lock(addr: usize) {
        // SAFETY: `addr` is the address of `TEST_TITLE_LOCK`.
        let flag = unsafe { &*(addr as *const AtomicBool) };
        while flag.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            std::hint::spin_loop();
        }
    }

    extern "system" fn test_unlock(addr: usize) {
        // SAFETY: `addr` is the address of `TEST_TITLE_LOCK`.
        let flag = unsafe { &*(addr as *const AtomicBool) };
        flag.store(false, Ordering::Release);
    }

    struct TestArena {
        base: usize,
    }

    impl TestArena {
        fn open(pages: usize, budget: u64) -> Self {
            use windows_sys::Win32::System::Memory::{MEM_RESERVE, PAGE_NOACCESS, VirtualAlloc};
            TEST_TITLE_LOCK.store(false, Ordering::Release);
            TEST_USED.store(0, Relaxed);
            TEST_BUDGET.store(budget, Relaxed);
            TEST_STARVED.store(0, Relaxed);
            TEST_PEAK.store(0, Relaxed);
            // Out of the pause and with nothing lent, whatever a loan test left.
            T_PAUSE.store(0, Relaxed);
            OWN.store(0, Relaxed);
            LOWERED.store(0, Relaxed);
            CEILING.store(0, Relaxed);
            LOANS.store(0, Relaxed);
            PAUSE_SAID.store(0, Relaxed);
            LOCAL_EXCESS.store(0, Relaxed);
            FORCE_ASYNC_DECOMMIT.set(false);
            FORCE_STREAM_BUDGET_LOAN.set(Some(false));
            FORCE_REFUSAL_PARK.set(Some(false));
            FORCE_WARM_POOL.set(Some(false));
            FORCE_SLOT_PROTECT.set(None);
            IN_FLIGHT_RANGES.replace(None);
            unarm_lend();
            unarm_chunk();
            install(
                Title {
                    lock: std::ptr::addr_of!(TEST_TITLE_LOCK) as usize,
                    lock_fn: (test_lock as extern "system" fn(usize)) as usize,
                    unlock_fn: (test_unlock as extern "system" fn(usize)) as usize,
                    used: TEST_USED.as_ptr() as usize,
                    budget: TEST_BUDGET.as_ptr() as usize,
                    starved: TEST_STARVED.as_ptr() as usize,
                    peak: TEST_PEAK.as_ptr() as usize,
                    categories: TEST_CATEGORIES[0].as_ptr() as usize,
                    pause: T_PAUSE.as_ptr() as usize,
                },
                |_, _| false,
                None,
            );
            let len = pages * PAGE;
            // SAFETY: reserves `len` bytes of unbacked address space for the test arena.
            let ptr = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE, PAGE_NOACCESS) };
            assert!(!ptr.is_null(), "VirtualAlloc reserve failed");
            let base = ptr as usize;
            open(base, len);
            Self { base }
        }
    }

    impl Drop for TestArena {
        fn drop(&mut self) {
            use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
            clear_arena();
            // SAFETY: `self.base` came from `VirtualAlloc(..., MEM_RESERVE, ...)` and
            // `clear_arena()` has dropped `STATE` and waited for any in-flight decommits.
            let ok = unsafe { VirtualFree(self.base as *mut _, 0, MEM_RELEASE) };
            assert_ne!(ok, 0, "VirtualFree release failed");
        }
    }

    const WAIT_READY_TIMEOUT: Duration = Duration::from_secs(5);

    /// Bound on the waiter's exit handshake in [`ParkedWaiter::join`], the
    /// mirror of the readiness handshake above. Waiters that must prove a
    /// wake park for 10 seconds, far longer than this bound, so an exit
    /// received within it can only have been ended by the predicate change
    /// (a generation move), never by the backoff expiring; waiters that must
    /// prove *no* wake park for 30-250 ms, far shorter, and exit by Timeout
    /// inside the bound. A lost notification is thus a handshake timeout
    /// panic here, not a silent pass at the waiter's own deadline.
    const WAIT_EXIT_TIMEOUT: Duration = Duration::from_secs(5);

    impl RefusalKind {
        fn waiters(self) -> &'static AtomicUsize {
            match self {
                Self::Budget => &BUDGET_FREE.waiters[0],
                Self::CpuSlots(n) => &CPU_SLOT_FREE.waiters[Self::slot_index(n)],
                Self::GpuSlots(n) => &GPU_SLOT_FREE.waiters[Self::slot_index(n)],
            }
        }

        fn wait_lock(self) -> &'static Mutex<u64> {
            match self {
                Self::Budget => &BUDGET_FREE.wait.0,
                Self::CpuSlots(_) => &CPU_SLOT_FREE.wait.0,
                Self::GpuSlots(_) => &GPU_SLOT_FREE.wait.0,
            }
        }
    }

    struct ParkedWaiter {
        kind: RefusalKind,
        handle: Option<std::thread::JoinHandle<()>>,
        ended_rx: Option<std::sync::mpsc::Receiver<WaitEnd>>,
    }

    impl ParkedWaiter {
        /// How this waiter's wait ended, received from the waiter thread
        /// itself within [`WAIT_EXIT_TIMEOUT`]. For a waiter parked longer
        /// than that bound, receiving [`WaitEnd::Freed`] proves a matching
        /// `free_map` notification woke it promptly: its own deadline is
        /// further away than the bound, and only the predicate change can
        /// end the wait sooner (see [`WaitEnd`] for why the outcome alone,
        /// without the bound, would not prove that). For a short-backoff
        /// waiter, receiving [`WaitEnd::Timeout`] proves nothing freed it.
        fn join(mut self) -> WaitEnd {
            let ended_rx = self.ended_rx.take().expect("waiter already joined");
            let ended = ended_rx
                .recv_timeout(WAIT_EXIT_TIMEOUT)
                .expect("parked waiter did not exit within WAIT_EXIT_TIMEOUT (lost wake, or waiter thread died)");
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
            ended
        }
    }

    impl Drop for ParkedWaiter {
        fn drop(&mut self) {
            if let Some(handle) = self.handle.take() {
                match self.kind {
                    RefusalKind::Budget => BUDGET_FREE.notify_up_to(1),
                    RefusalKind::CpuSlots(_) => CPU_SLOT_FREE.notify_up_to(MAX_REUSABLE_SLOTS),
                    RefusalKind::GpuSlots(_) => GPU_SLOT_FREE.notify_up_to(MAX_REUSABLE_SLOTS),
                }
                let _ = handle.join();
            }
        }
    }

    fn spawn_parked_waiter(kind: RefusalKind, backoff: Duration) -> ParkedWaiter {
        let waiters_before = kind.waiters().load(Ordering::SeqCst);
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        let (ended_tx, ended_rx) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            reset_refusal_spin();
            for _ in 0..REFUSAL_SPIN_THRESHOLD {
                let _ = backoff_refusal_with(kind, backoff);
            }
            let ended = backoff_refusal_with_hook(kind, backoff, move || {
                let _ = ready_tx.send(());
            });
            let _ = ended_tx.send(ended);
        });
        let waiter = ParkedWaiter { kind, handle: Some(handle), ended_rx: Some(ended_rx) };
        ready_rx
            .recv_timeout(WAIT_READY_TIMEOUT)
            .expect("waiter should reach condvar wait boundary before timeout");
        // `on_enter_wait` runs while the waiter holds `wait.0` right before
        // `Condvar::wait_timeout_while` atomically releases it and parks. Acquiring
        // `wait.0` proves the waiter reached the condvar wait boundary, and checking
        // `waiters` under `wait.0` verifies it has not already timed out and exited
        // before the test thread resumed.
        let _guard = kind.wait_lock().lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            kind.waiters().load(Ordering::SeqCst),
            waiters_before + 1,
            "waiter exited condvar wait before the test thread acquired the wait-boundary lock"
        );
        waiter
    }

    fn assert_all_waiters_zero() {
        assert_eq!(BUDGET_FREE.waiters[0].load(Ordering::SeqCst), 0);
        assert!(CPU_SLOT_FREE.waiters.iter().all(|w| w.load(Ordering::SeqCst) == 0));
        assert!(GPU_SLOT_FREE.waiters.iter().all(|w| w.load(Ordering::SeqCst) == 0));
    }

    fn single_virtual_map(size: u64) -> [u8; 40] {
        let mut map = [0u8; 40];
        map[0] = 1;
        map[1] = 0;
        map[32..40].copy_from_slice(&size.to_le_bytes());
        map
    }

    fn single_physical_map(size: u64) -> [u8; 40] {
        let mut map = [0u8; 40];
        map[0] = 0;
        map[1] = 1;
        map[32..40].copy_from_slice(&size.to_le_bytes());
        map
    }

    fn mixed_small_map(virtual_size: u64, physical_size: u64) -> [u8; 64] {
        let mut map = [0u8; 64];
        map[0] = 1;
        map[1] = 1;
        map[32..40].copy_from_slice(&virtual_size.to_le_bytes());
        map[56..64].copy_from_slice(&physical_size.to_le_bytes());
        map
    }

    fn map_dest(map: &[u8; 40]) -> usize {
        u64::from_le_bytes(map[24..32].try_into().expect("destination slice is 8 bytes")) as usize
    }

    #[test]
    fn free_map_drops_gpu_texture_after_both_pager_locks() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(2, 2 * PAGE as u64);
        let mut map = single_physical_map(PAGE as u64);
        // SAFETY: the map describes one GPU page in the live test arena.
        assert!(unsafe { alloc_map(map.as_mut_ptr()) });
        let entry = crate::texevents::test_register_entry(map_dest(&map) as u64, PAGE as u64);
        let (tx, rx) = std::sync::mpsc::channel();
        entry.on_drop(move || {
            let state_free = STATE.try_lock().is_ok();
            // Acquire pairs with test_unlock's Release of the title lock.
            let title_free = !TEST_TITLE_LOCK.load(Ordering::Acquire);
            let _ = tx.send((state_free, title_free));
        });
        // SAFETY: return the live map exactly once, with its arena still open.
        unsafe { free_map(map.as_mut_ptr()) };
        let locks = rx.recv_timeout(std::time::Duration::from_secs(10)).expect("GPU owner reaped");
        assert_eq!(locks, (true, true), "state and title locks at Hosted::drop");
    }


    #[test]
    fn refusal_backoff_skips_short_bursts_and_parks_only_past_the_threshold() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        reset_refusal_spin();

        // A burst under the threshold never parks: the hook that runs at the
        // wait boundary would say so.
        let parked = Cell::new(false);
        for _ in 0..REFUSAL_SPIN_THRESHOLD {
            backoff_refusal_with_hook(RefusalKind::Budget, Duration::from_millis(200), || parked.set(true));
        }
        assert!(!parked.get(), "short bursts must not park");

        // A successful allocation restores the fast burst budget.
        reset_refusal_spin();
        let parked = Cell::new(false);
        for _ in 0..REFUSAL_SPIN_THRESHOLD {
            backoff_refusal_with_hook(RefusalKind::Budget, Duration::from_millis(200), || parked.set(true));
        }
        assert!(!parked.get(), "reset_refusal_spin must restore the burst budget");

        // A matching free epoch bump restores the fast burst budget.
        notify_freed(true, FreedSlots::default());
        let parked = Cell::new(false);
        for _ in 0..REFUSAL_SPIN_THRESHOLD {
            backoff_refusal_with_hook(RefusalKind::Budget, Duration::from_millis(200), || parked.set(true));
        }
        assert!(!parked.get(), "notify_freed(true, _) must restore the burst budget");

        // Past the threshold it parks: the waiter thread reaches the wait
        // boundary (that is what spawn_parked_waiter proves, with a bounded
        // setup timeout) and then leaves it.
        let waiter = spawn_parked_waiter(RefusalKind::Budget, Duration::from_millis(30));
        let ended = waiter.join();
        assert_all_waiters_zero();
        // The park is asserted, and so is how it ended: nothing is freed here,
        // so the wait must end by its own backoff expiring. A wake would mean
        // the budget signal moved when nothing freed the budget.
        assert_eq!(ended, WaitEnd::Timeout, "an unwoken park must end by its backoff expiring");
    }

    #[test]
    fn refusal_backoff_wakes_promptly_at_wait_boundary() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        assert_all_waiters_zero();

        // Reaching the boundary is deterministic: spawn_parked_waiter waits
        // for the hook that fires on the way into the wait, and checks the
        // waiter count under the wait lock.
        let waiter = spawn_parked_waiter(RefusalKind::Budget, Duration::from_secs(10));
        notify_freed(true, FreedSlots::default());

        // The wake is what is asserted, and not just that the thread left: its
        // own backoff is ten seconds, beyond the join's five-second exit
        // bound, so a lost notify cannot pass by expiring. Receiving Freed
        // inside the bound means the generation change ended the wait.
        assert_eq!(
            waiter.join(),
            WaitEnd::Freed,
            "notify_freed(true, _) must wake the parked budget waiter via the generation change"
        );
        assert_all_waiters_zero();
    }


    #[test]
    fn slot_only_free_keeps_budget_backoff_throttled_until_last_slot_empties_page() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let breaches_before = BREACHES.load(Relaxed);
        let _arena = TestArena::open(4, (2 * PAGE) as u64);

        // Allocate two 4 KiB virtual chunks: both land in one 64 KiB small page,
        // leaving 64 KiB of budget headroom (used = 64 KiB, budget = 128 KiB).
        let mut map_a = single_virtual_map(SLOT as u64);
        let mut map_b = single_virtual_map(SLOT as u64);
        // SAFETY: valid 1-virtual-chunk resource maps for the duration of each call.
        assert!(unsafe { alloc_map(map_a.as_mut_ptr()) });
        // SAFETY: as above.
        assert!(unsafe { alloc_map(map_b.as_mut_ptr()) });
        assert_eq!(map_dest(&map_a) / PAGE, map_dest(&map_b) / PAGE, "both small chunks must share one 64 KiB page");
        assert_eq!(TEST_USED.load(Relaxed), PAGE as u64);

        // A 128 KiB map exceeds the 64 KiB remaining budget and is refused.
        let mut map_big = single_virtual_map((2 * PAGE) as u64);
        reset_refusal_spin();
        for _ in 0..REFUSAL_SPIN_THRESHOLD {
            // SAFETY: valid 1-virtual-chunk resource map.
            assert!(!unsafe { alloc_map(map_big.as_mut_ptr()) });
        }
        assert_eq!(TEST_STARVED.load(Relaxed), 1);

        // Slot-only free of `map_a` keeps the 64 KiB small page occupied and charged.
        // It must advance `CPU_SLOT_FREE` without advancing `BUDGET_FREE` or `GPU_SLOT_FREE`,
        // and without waking or resetting a budget-refused waiter.
        let budget_epoch_before = BUDGET_FREE.epoch(0);
        let cpu_epoch_before = CPU_SLOT_FREE.epoch(0);
        let gpu_epoch_before = GPU_SLOT_FREE.epoch(0);

        let budget_waiters = RefusalKind::Budget.waiters().load(Ordering::SeqCst);
        let cpu_slot_waiter = spawn_parked_waiter(RefusalKind::CpuSlots(1), Duration::from_secs(10));
        let budget_waiter = spawn_parked_waiter(RefusalKind::Budget, Duration::from_millis(250));

        // SAFETY: `map_a` holds a live 4 KiB allocation from `alloc_map` above.
        unsafe { free_map(map_a.as_mut_ptr()) };

        assert_eq!(TEST_USED.load(Relaxed), PAGE as u64, "partially occupied small page stays charged");
        assert_eq!(BUDGET_FREE.epoch(0), budget_epoch_before, "slot-only free must not advance BUDGET_FREE");
        assert_eq!(GPU_SLOT_FREE.epoch(0), gpu_epoch_before, "CPU slot-only free must not advance GPU_SLOT_FREE");
        assert_eq!(CPU_SLOT_FREE.epoch(0), cpu_epoch_before + 1, "CPU slot-only free must advance CPU_SLOT_FREE");

        // The CPU-slot waiter must have been woken by that free: it is the
        // matching kind for the signal the free advanced.
        assert_eq!(
            cpu_slot_waiter.join(),
            WaitEnd::Freed,
            "a CPU slot-only free must wake a parked CpuSlots(1) waiter"
        );

        // The budget waiter is still parked: its epoch did not move and its waiter
        // count says it is in the wait, not out of it. Its own timeout ends it.
        assert_eq!(
            RefusalKind::Budget.waiters().load(Ordering::SeqCst),
            budget_waiters + 1,
            "a slot-only free must leave the parked budget waiter waiting"
        );
        // It was never woken, so it ends by its own backoff expiring: the same
        // conclusion, from a second independent observation.
        assert_eq!(
            budget_waiter.join(),
            WaitEnd::Timeout,
            "a slot-only free must not wake the parked budget waiter"
        );

        // Repeated slot churn on another thread inside the still-charged page must leave
        // the refusing thread's budget refusal streak throttled (not reset to 16 fresh retries).
        let mut map_c = single_virtual_map(SLOT as u64);
        let churner = std::thread::spawn(move || {
            for _ in 0..4 {
                // SAFETY: valid 4 KiB map allocated and freed in the already-charged small page.
                assert!(unsafe { alloc_map(map_c.as_mut_ptr()) });
                // SAFETY: as above.
                unsafe { free_map(map_c.as_mut_ptr()) };
            }
        });
        churner.join().expect("churn thread should join");
        assert_eq!(TEST_USED.load(Relaxed), PAGE as u64);
        assert_eq!(BUDGET_FREE.epoch(0), budget_epoch_before);
        // Still throttled means it parks again: the hook that runs on the way into
        // the wait says so, without a clock.
        let parked = Cell::new(false);
        backoff_refusal_with_hook(RefusalKind::Budget, Duration::from_millis(80), || parked.set(true));
        assert!(parked.get(), "slot-only churn on another thread must not reset the budget refusal streak");

        // Companion case: freeing the last live slot (`map_b`) empties the 64 KiB page,
        // lowers `g_mem_stream_pool_used`, advances `BUDGET_FREE`, and wakes a parked
        // budget waiter immediately.
        let empty_waiter = spawn_parked_waiter(RefusalKind::Budget, Duration::from_secs(10));

        // SAFETY: `map_b` holds the last live slot in the 64 KiB small page.
        unsafe { free_map(map_b.as_mut_ptr()) };

        assert_eq!(TEST_USED.load(Relaxed), 0, "emptying the small page must return charged bytes");
        assert_eq!(BUDGET_FREE.epoch(0), budget_epoch_before + 1, "returning charged bytes must advance BUDGET_FREE");
        assert_eq!(
            empty_waiter.join(),
            WaitEnd::Freed,
            "freeing the last slot must wake a parked budget waiter via the generation change"
        );

        // With 128 KiB free again, the previously budget-refused 128 KiB map now succeeds.
        // SAFETY: valid 1-virtual-chunk 128 KiB map.
        assert!(unsafe { alloc_map(map_big.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64);
        // SAFETY: `map_big` is live.
        unsafe { free_map(map_big.as_mut_ptr()) };
        assert_eq!(TEST_USED.load(Relaxed), 0);
        assert_all_waiters_zero();
        assert_eq!(BREACHES.load(Relaxed), breaches_before, "test must not trigger any allocator breaches");
    }

    #[test]
    fn partial_handout_budget_refusal_stays_throttled_across_unrelated_slot_churn() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let breaches_before = BREACHES.load(Relaxed);
        // 3 pages (192 KiB) budget: 1 CPU page (15/16 slots pinned) + 1 GPU page (16/16 slots
        // pinned) leaves 64 KiB of budget headroom and 1 free CPU slot.
        let _arena = TestArena::open(6, (3 * PAGE) as u64);

        let mut cpu_pinned = single_virtual_map((15 * SLOT) as u64);
        let mut gpu_pinned_a = single_physical_map((15 * SLOT) as u64);
        let mut gpu_pinned_b = single_physical_map(SLOT as u64);
        // SAFETY: valid single-chunk maps for the duration of each call.
        assert!(unsafe { alloc_map(cpu_pinned.as_mut_ptr()) });
        // SAFETY: as above.
        assert!(unsafe { alloc_map(gpu_pinned_a.as_mut_ptr()) });
        // SAFETY: as above.
        assert!(unsafe { alloc_map(gpu_pinned_b.as_mut_ptr()) });
        assert_eq!(
            map_dest(&gpu_pinned_a) / PAGE,
            map_dest(&gpu_pinned_b) / PAGE,
            "both GPU chunks must fill one 64 KiB GPU small page"
        );
        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64);

        // Mixed map: 8 KiB virtual (2 CPU slots) + 4 KiB physical (1 GPU slot). Combined
        // estimate rounds to 64 KiB, passing the precheck. The 8 KiB virtual chunk cannot
        // fit in the 1 free CPU slot and takes a temporary CPU page (consuming the 64 KiB
        // headroom); the 4 KiB physical chunk then hits the budget cap (no free GPU slots)
        // and rolls back the temporary CPU page. The loop runs exactly one burst: each
        // failed hand-out rolls back and rebases this thread's streak, so it sits at the
        // threshold when the churn below starts.
        let mut mixed = mixed_small_map((2 * SLOT) as u64, SLOT as u64);
        reset_refusal_spin();
        for _ in 0..REFUSAL_SPIN_THRESHOLD {
            // SAFETY: valid 1-virtual + 1-physical chunk resource map.
            assert!(!unsafe { alloc_map(mixed.as_mut_ptr()) });
        }
        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64, "failed mixed hand-out must roll back");

        let budget_epoch_before = BUDGET_FREE.epoch(0);
        let cpu1_epoch_before = CPU_SLOT_FREE.epoch(0);
        let cpu2_epoch_before = CPU_SLOT_FREE.epoch(1);
        let gpu1_epoch_before = GPU_SLOT_FREE.epoch(0);

        let cpu1_waiter = spawn_parked_waiter(RefusalKind::CpuSlots(1), Duration::from_secs(10));
        let gpu1_waiters = RefusalKind::GpuSlots(1).waiters().load(Ordering::SeqCst);
        let gpu1_waiter = spawn_parked_waiter(RefusalKind::GpuSlots(1), Duration::from_millis(250));

        // Churning the single remaining slot on the pinned CPU page must wake 1-slot CPU
        // waiters without waking or resetting the mixed map's `GpuSlots(1)` refusal streak.
        let mut map_churn = single_virtual_map(SLOT as u64);
        let churner = std::thread::spawn(move || {
            for _ in 0..4 {
                // SAFETY: valid 4 KiB virtual chunk fitting in the pinned CPU page's 1 free slot.
                assert!(unsafe { alloc_map(map_churn.as_mut_ptr()) });
                // SAFETY: as above.
                unsafe { free_map(map_churn.as_mut_ptr()) };
            }
        });
        churner.join().expect("churn thread should join");

        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64);
        assert_eq!(BUDGET_FREE.epoch(0), budget_epoch_before, "CPU 1-slot churn must not advance BUDGET_FREE");
        assert_eq!(GPU_SLOT_FREE.epoch(0), gpu1_epoch_before, "CPU 1-slot churn must not advance GPU_SLOT_FREE");
        assert_eq!(
            CPU_SLOT_FREE.epoch(1),
            cpu2_epoch_before,
            "CPU 1-slot churn must not advance 2-slot CPU epoch"
        );
        assert!(CPU_SLOT_FREE.epoch(0) > cpu1_epoch_before, "CPU 1-slot churn must advance 1-slot CPU epoch");

        assert_eq!(
            cpu1_waiter.join(),
            WaitEnd::Freed,
            "CPU 1-slot churn must wake a parked CpuSlots(1) waiter"
        );

        // The GPU waiter is still parked: its epoch did not move and its waiter
        // count says it is in the wait, not out of it. Its own timeout ends it.
        assert_eq!(
            RefusalKind::GpuSlots(1).waiters().load(Ordering::SeqCst),
            gpu1_waiters + 1,
            "CPU 1-slot churn must leave the parked GpuSlots(1) waiter waiting"
        );
        assert_eq!(
            gpu1_waiter.join(),
            WaitEnd::Timeout,
            "CPU 1-slot churn must not wake the parked GpuSlots(1) waiter"
        );

        // Still throttled means it parks again: the hook that runs on the way into
        // the wait says so, without a clock.
        let parked = Cell::new(false);
        backoff_refusal_with_hook(RefusalKind::GpuSlots(1), Duration::from_millis(80), || parked.set(true));
        assert!(parked.get(), "unrelated CPU slot churn must not reset the GpuSlots(1) refusal streak");

        // Relevant slot free: releasing 1 GPU slot keeps `used` unchanged yet wakes
        // `GpuSlots(1)` promptly and lets the mixed map succeed.
        let gpu_slot_wake = spawn_parked_waiter(RefusalKind::GpuSlots(1), Duration::from_secs(10));
        // SAFETY: `gpu_pinned_b` holds a live 4 KiB GPU slot.
        unsafe { free_map(gpu_pinned_b.as_mut_ptr()) };
        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64);
        assert_eq!(BUDGET_FREE.epoch(0), budget_epoch_before);
        assert_eq!(GPU_SLOT_FREE.epoch(0), gpu1_epoch_before + 1);
        assert_eq!(
            gpu_slot_wake.join(),
            WaitEnd::Freed,
            "freeing a GPU slot must wake a parked GpuSlots(1) waiter"
        );
        // SAFETY: valid mixed map; now succeeds using the 64 KiB headroom + freed GPU slot.
        assert!(unsafe { alloc_map(mixed.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), (3 * PAGE) as u64);
        // SAFETY: `mixed` is live.
        unsafe { free_map(mixed.as_mut_ptr()) };

        // Re-fill the GPU small page so `mixed` is blocked again, then verify that freeing
        // budget headroom (emptying the pinned CPU page) also wakes `GpuSlots(1)` promptly
        // and lets `mixed` succeed.
        // SAFETY: valid 4 KiB physical chunk.
        assert!(unsafe { alloc_map(gpu_pinned_b.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64);
        // SAFETY: valid mixed map; blocked again with GPU page full and 64 KiB headroom.
        assert!(!unsafe { alloc_map(mixed.as_mut_ptr()) });

        let budget_epoch_before_empty = BUDGET_FREE.epoch(0);
        let gpu_epoch_before_empty = GPU_SLOT_FREE.epoch(0);
        let budget_wake = spawn_parked_waiter(RefusalKind::GpuSlots(1), Duration::from_secs(10));
        // SAFETY: `cpu_pinned` holds all live slots of the CPU small page.
        unsafe { free_map(cpu_pinned.as_mut_ptr()) };
        assert_eq!(TEST_USED.load(Relaxed), PAGE as u64);
        assert_eq!(BUDGET_FREE.epoch(0), budget_epoch_before_empty + 1);
        assert_eq!(GPU_SLOT_FREE.epoch(0), gpu_epoch_before_empty + 1);
        assert_eq!(
            budget_wake.join(),
            WaitEnd::Freed,
            "freeing budget headroom must wake a parked GpuSlots(1) waiter"
        );
        // SAFETY: valid mixed map; now succeeds with 128 KiB budget headroom.
        assert!(unsafe { alloc_map(mixed.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), (3 * PAGE) as u64);

        // SAFETY: clean up all live maps.
        unsafe {
            free_map(mixed.as_mut_ptr());
            free_map(gpu_pinned_b.as_mut_ptr());
            free_map(gpu_pinned_a.as_mut_ptr());
        }
        assert_eq!(TEST_USED.load(Relaxed), 0);
        assert_all_waiters_zero();
        assert_eq!(BREACHES.load(Relaxed), breaches_before, "test must not trigger any allocator breaches");
    }

    /// A tight streaming loop can refuse the same mixed map forever: every
    /// attempt hands out the headroom page, fails the GPU chunk, and rolls
    /// the page back. The rollback's wake is the loop's own undo, so it must
    /// not restore the loop's burst budget, or the loop never parks and burns
    /// a core; a free that is external progress must still restore it.
    #[test]
    fn tight_mixed_handout_loop_parks_despite_its_own_rollback_wakes() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let breaches_before = BREACHES.load(Relaxed);
        // 3 pages (192 KiB) budget: 1 CPU page (15/16 slots pinned) + 1 GPU
        // page (16/16 slots pinned) leaves 64 KiB of headroom and 1 free CPU
        // slot. As in the mixed-map tests above.
        let _arena = TestArena::open(6, (3 * PAGE) as u64);

        let mut cpu_pinned = single_virtual_map((15 * SLOT) as u64);
        let mut gpu_pinned_a = single_physical_map((15 * SLOT) as u64);
        let mut gpu_pinned_b = single_physical_map(SLOT as u64);
        // SAFETY: valid single-chunk maps for the duration of each call.
        assert!(unsafe { alloc_map(cpu_pinned.as_mut_ptr()) });
        // SAFETY: as above.
        assert!(unsafe { alloc_map(gpu_pinned_a.as_mut_ptr()) });
        // SAFETY: as above.
        assert!(unsafe { alloc_map(gpu_pinned_b.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64);

        // Mixed map: 8 KiB virtual (2 CPU slots) + 4 KiB physical (1 GPU
        // slot). The CPU chunk takes the headroom page, the GPU chunk fails,
        // and the rollback returns the page — its wake advances every
        // generation this loop refuses against.
        let mut mixed = mixed_small_map((2 * SLOT) as u64, SLOT as u64);
        reset_refusal_spin();
        // Twice the burst plus a margin. Past the threshold every attempt
        // yields instead of parking; nothing frees here, so the count stays
        // deterministic.
        for _ in 0..(2 * REFUSAL_SPIN_THRESHOLD + 16) {
            // SAFETY: valid 1-virtual + 1-physical chunk resource map.
            assert!(!unsafe { alloc_map(mixed.as_mut_ptr()) });
        }
        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64, "failed mixed hand-outs must roll back");

        // The loop's own rollbacks never restored its burst budget, so the
        // next refusal is past the threshold and enters the wait. Without the
        // rebase in the rollback path, every attempt resets the streak to one
        // and this never parks.
        let parked = Cell::new(false);
        backoff_refusal_with_hook(RefusalKind::GpuSlots(1), REFUSAL_BACKOFF, || parked.set(true));
        assert!(parked.get(), "a tight refusal loop must park past the threshold despite its own rollback wakes");

        // External progress still restores the burst budget: a free that is
        // not the loop's own undo advances the generation without a rebase,
        // and the next refusal starts a fresh burst instead of parking.
        notify_freed(true, FreedSlots::default());
        let parked_after_free = Cell::new(false);
        backoff_refusal_with_hook(RefusalKind::GpuSlots(1), REFUSAL_BACKOFF, || parked_after_free.set(true));
        assert!(!parked_after_free.get(), "a free that is not the caller's own undo must restore the burst budget");

        // SAFETY: clean up all live maps.
        unsafe {
            free_map(cpu_pinned.as_mut_ptr());
            free_map(gpu_pinned_b.as_mut_ptr());
            free_map(gpu_pinned_a.as_mut_ptr());
        }
        assert_eq!(TEST_USED.load(Relaxed), 0);
        assert_all_waiters_zero();
        assert_eq!(BREACHES.load(Relaxed), breaches_before, "test must not trigger any allocator breaches");
    }

    /// This thread's refusal streak for `kind` — the typed counter the burst
    /// budget and the park decision are built from.
    fn refusal_streak(kind: RefusalKind) -> u32 {
        REFUSAL_SPIN.with(|cell| cell.borrow()[kind.spin_index()].streak)
    }

    /// A free that is not the refusing thread's own undo must still reset its
    /// streak, even when the failed hand-out's rollback wake lands on top of
    /// it: the rebase at the rollback site may only carry the streak across
    /// the wake's own advance, not a generation an external free moved
    /// earlier. Otherwise the free's bump is absorbed into the rebase, the
    /// streak keeps growing, and the thread parks on the next refusal without
    /// the budget reset the free owed it (the streak exists to park only
    /// "without a matching [`free_map`] signal before parking").
    #[test]
    fn external_free_between_failed_handouts_resets_the_refusal_streak() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let breaches_before = BREACHES.load(Relaxed);
        // 3 pages (192 KiB) budget: 1 CPU page (15/16 slots pinned) + 1 GPU
        // page (16/16 slots pinned) leaves 64 KiB of headroom and 1 free CPU
        // slot. As in the tight-loop test above.
        let _arena = TestArena::open(6, (3 * PAGE) as u64);

        let mut cpu_pinned = single_virtual_map((15 * SLOT) as u64);
        let mut gpu_pinned_a = single_physical_map((15 * SLOT) as u64);
        let mut gpu_pinned_b = single_physical_map(SLOT as u64);
        // SAFETY: valid single-chunk maps for the duration of each call.
        assert!(unsafe { alloc_map(cpu_pinned.as_mut_ptr()) });
        // SAFETY: as above.
        assert!(unsafe { alloc_map(gpu_pinned_a.as_mut_ptr()) });
        // SAFETY: as above.
        assert!(unsafe { alloc_map(gpu_pinned_b.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64);

        // Mixed map: 8 KiB virtual (2 CPU slots) + 4 KiB physical (1 GPU
        // slot). The CPU chunk takes the headroom page, the GPU chunk fails,
        // and the rollback returns the page; its wake advances the
        // GpuSlots(1) generation on every attempt.
        let mut mixed = mixed_small_map((2 * SLOT) as u64, SLOT as u64);
        reset_refusal_spin();

        // One uninterrupted burst: the loop's own rollback wakes carry the
        // streak to the threshold without restoring its budget (the control
        // the tight-loop test above keeps).
        for _ in 0..REFUSAL_SPIN_THRESHOLD {
            // SAFETY: valid 1-virtual + 1-physical chunk resource map.
            assert!(!unsafe { alloc_map(mixed.as_mut_ptr()) });
        }
        assert_eq!(
            refusal_streak(RefusalKind::GpuSlots(1)),
            REFUSAL_SPIN_THRESHOLD,
            "an uninterrupted refusal loop must grow its streak to the threshold"
        );

        // External progress between attempts: a free that is not the loop's
        // own undo advances the generation the next rollback will wake on.
        notify_freed(true, FreedSlots::default());

        // The next failed hand-out's rollback wake lands on top of that free.
        // The rebase may only cross the wake's own advance, so the free's
        // bump stays visible to the backoff and the streak restarts. If the
        // rebase copied the latest generation unconditionally it would absorb
        // both bumps and the streak would survive at 17, parking the next
        // refusal without the reset the free owed.
        // SAFETY: valid 1-virtual + 1-physical chunk resource map.
        assert!(!unsafe { alloc_map(mixed.as_mut_ptr()) });
        assert_eq!(
            refusal_streak(RefusalKind::GpuSlots(1)),
            1,
            "a free that is not the caller's own undo must reset the streak even when the rollback wake follows it"
        );

        // The restored budget is real, not a one-off: the next attempt grows
        // the burst again, and its own rollback wake carries it.
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(mixed.as_mut_ptr()) });
        assert_eq!(
            refusal_streak(RefusalKind::GpuSlots(1)),
            2,
            "the restored burst must grow again and its own rollback wakes must carry it"
        );

        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64, "failed mixed hand-outs must roll back");

        // SAFETY: clean up all live maps.
        unsafe {
            free_map(cpu_pinned.as_mut_ptr());
            free_map(gpu_pinned_b.as_mut_ptr());
            free_map(gpu_pinned_a.as_mut_ptr());
        }
        assert_eq!(TEST_USED.load(Relaxed), 0);
        assert_all_waiters_zero();
        assert_eq!(BREACHES.load(Relaxed), breaches_before, "test must not trigger any allocator breaches");
    }

    /// A refused map's rollback is a release like [`free_map`]: when it
    /// empties the temporary small page it took for an early chunk, the
    /// charged bytes come back and parked waiters must be woken, not left
    /// to sleep out their backoff despite room existing again.
    #[test]
    fn partial_handout_rollback_wakes_waiters_it_makes_room_for() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let breaches_before = BREACHES.load(Relaxed);
        // 3 pages (192 KiB) budget: 1 CPU page (15/16 slots pinned) + 1 GPU
        // page (16/16 slots pinned) leaves 64 KiB of headroom and 1 free
        // CPU slot. As in the mixed-map test above.
        let _arena = TestArena::open(6, (3 * PAGE) as u64);

        let mut cpu_pinned = single_virtual_map((15 * SLOT) as u64);
        let mut gpu_pinned_a = single_physical_map((15 * SLOT) as u64);
        let mut gpu_pinned_b = single_physical_map(SLOT as u64);
        // SAFETY: valid single-chunk maps for the duration of each call.
        assert!(unsafe { alloc_map(cpu_pinned.as_mut_ptr()) });
        // SAFETY: as above.
        assert!(unsafe { alloc_map(gpu_pinned_a.as_mut_ptr()) });
        // SAFETY: as above.
        assert!(unsafe { alloc_map(gpu_pinned_b.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64);

        // Mixed map: 8 KiB virtual (2 CPU slots) + 4 KiB physical (1 GPU
        // slot). The 2-slot CPU chunk cannot fit in the 1 free CPU slot, so
        // it takes a temporary CPU page (the 64 KiB headroom); the GPU
        // chunk then hits the budget cap and the hand-out rolls back,
        // emptying that temporary page again.
        let mut mixed = mixed_small_map((2 * SLOT) as u64, SLOT as u64);

        let budget_epoch_before = BUDGET_FREE.epoch(0);
        let cpu2_epoch_before = CPU_SLOT_FREE.epoch(1);
        let budget_waiter = spawn_parked_waiter(RefusalKind::Budget, Duration::from_secs(10));
        let cpu2_waiter = spawn_parked_waiter(RefusalKind::CpuSlots(2), Duration::from_secs(10));

        reset_refusal_spin();
        // SAFETY: valid 1-virtual + 1-physical chunk resource map.
        assert!(!unsafe { alloc_map(mixed.as_mut_ptr()) });

        // The rollback returned the temporary page whole: charged bytes
        // came back, BUDGET_FREE and the 2-slot CPU run each advanced by
        // one generation, and both parked waiters were woken by it (their
        // own 10-second backoffs are beyond the exit bound, so a lost wake
        // would fail the joins, not pass after expiring).
        assert_eq!(TEST_USED.load(Relaxed), (2 * PAGE) as u64, "rollback must return the temporary page");
        assert_eq!(BUDGET_FREE.epoch(0), budget_epoch_before + 1, "rollback returning charged bytes must advance BUDGET_FREE");
        assert_eq!(CPU_SLOT_FREE.epoch(1), cpu2_epoch_before + 1, "rollback returning budget headroom must advance the 2-slot CPU epoch");
        assert_eq!(
            budget_waiter.join(),
            WaitEnd::Freed,
            "a partial-handout rollback that returns charged bytes must wake a parked budget waiter"
        );
        assert_eq!(
            cpu2_waiter.join(),
            WaitEnd::Freed,
            "a partial-handout rollback that returns charged bytes must wake a parked CpuSlots(2) waiter"
        );

        // SAFETY: clean up all live maps.
        unsafe {
            free_map(cpu_pinned.as_mut_ptr());
            free_map(gpu_pinned_b.as_mut_ptr());
            free_map(gpu_pinned_a.as_mut_ptr());
        }
        assert_eq!(TEST_USED.load(Relaxed), 0);
        assert_all_waiters_zero();
        assert_eq!(BREACHES.load(Relaxed), breaches_before, "test must not trigger any allocator breaches");
    }

    thread_local! {
        /// [sync_decommit_enabled] override for this test thread (default false).
        pub(super) static FORCE_ASYNC_DECOMMIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// [`stream_budget_loan_enabled`] override for this test thread (`None` = use env).
        pub(super) static FORCE_STREAM_BUDGET_LOAN: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
        /// [`refusal_park`] override for this test thread (`None` = use env).
        pub(super) static FORCE_REFUSAL_PARK: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
        /// [`pager_warm_pool_enabled`] override for this test thread (`None` = use env).
        pub(super) static FORCE_WARM_POOL: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
        /// [`slot_protect_enabled`] override for this test thread (`None` = use env).
        pub(super) static FORCE_SLOT_PROTECT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
        /// [`commit_apart`] and [`decommit_apart`] for this test thread (`None`: both off).
        pub(super) static FORCE_COMMIT_APART: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
        /// What a test does as the host's call of this index begins for a map ([`Apart::run`]), once.
        static AT_MAKING: std::cell::RefCell<Option<(usize, Box<dyn FnOnce()>)>> =
            const { std::cell::RefCell::new(None) };
        /// Optional in-flight byte-range list `(start, end)` + ask counter for
        /// deterministic unit tests of slot/block resting without mutating global `IN_FLIGHT`.
        static IN_FLIGHT_RANGES: std::cell::RefCell<Option<(Vec<(usize, usize)>, usize)>> =
            const { std::cell::RefCell::new(None) };
    }

    pub(super) fn check_in_flight_override(start: usize, len: usize) -> Option<bool> {
        let end = start.saturating_add(len.max(1));
        IN_FLIGHT_RANGES.with_borrow_mut(|slot| {
            let (ranges, asks) = slot.as_mut()?;
            *asks += 1;
            Some(ranges.iter().any(|&(a, b)| a < end && start < b))
        })
    }

    pub(super) static TIMED_WAIT_ENTRIES: AtomicUsize = AtomicUsize::new(0);

    #[test]
    fn parse_refusal_park_defaults_off_and_accepts_bool_words() {
        assert_eq!(parse_refusal_park(None), Ok(false));
        assert_eq!(parse_refusal_park(Some("")), Ok(false));
        assert_eq!(parse_refusal_park(Some("   ")), Ok(false));
        for off in ["0", " 0 ", "off", "OFF", "false", "False", "no", " NO "] {
            assert_eq!(parse_refusal_park(Some(off)), Ok(false), "{off:?}");
        }
        for on in ["1", " 1 ", "on", "ON", "true", "True", "yes", " YES "] {
            assert_eq!(parse_refusal_park(Some(on)), Ok(true), "{on:?}");
        }
        for bad in ["2", "maybe", "park"] {
            assert!(parse_refusal_park(Some(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn default_refusal_backoff_yields_without_timed_wait_and_switch_restores_park() {
        struct ResetPark;
        impl Drop for ResetPark {
            fn drop(&mut self) {
                FORCE_REFUSAL_PARK.set(None);
            }
        }

        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _reset_park = ResetPark;
        let breaches_before = BREACHES.load(Relaxed);
        let _arena = TestArena::open(4, PAGE as u64);

        // Fill the 1-page budget so subsequent maps are refused on budget.
        let mut pinned = single_virtual_map(PAGE as u64);
        // SAFETY: valid 1-virtual-chunk resource map for the duration of the call.
        assert!(unsafe { alloc_map(pinned.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), PAGE as u64);

        let mut refused = single_virtual_map(PAGE as u64);
        reset_refusal_spin();
        let waits_before = TIMED_WAIT_ENTRIES.load(Relaxed);
        let attempts = 2 * REFUSAL_SPIN_THRESHOLD + 16;

        // Default path (refusal_park == false): counts every refusal past the
        // threshold and yields instead of entering a timed condvar wait.
        for _ in 0..attempts {
            // SAFETY: valid 1-virtual-chunk resource map.
            assert!(!unsafe { alloc_map(refused.as_mut_ptr()) });
        }
        assert_eq!(
            refusal_streak(RefusalKind::Budget),
            attempts,
            "default refusal path must keep streak accounting intact past the threshold"
        );
        assert_eq!(
            TIMED_WAIT_ENTRIES.load(Relaxed),
            waits_before,
            "default refusal path must yield without making any timed wait"
        );
        assert_all_waiters_zero();

        // Slot-kind refusal path also yields without making a timed wait.
        let slot_attempts = REFUSAL_SPIN_THRESHOLD + 4;
        for _ in 0..slot_attempts {
            backoff_refusal(RefusalKind::GpuSlots(1));
        }
        assert_eq!(refusal_streak(RefusalKind::GpuSlots(1)), slot_attempts);
        assert_eq!(
            TIMED_WAIT_ENTRIES.load(Relaxed),
            waits_before,
            "default slot refusal path must yield without making any timed wait"
        );
        assert_all_waiters_zero();

        // Positive control: enabling XIAOHU_REFUSAL_PARK restores the timed
        // park on the very next refusal (streak is already past threshold).
        FORCE_REFUSAL_PARK.set(Some(true));
        // SAFETY: valid 1-virtual-chunk resource map.
        assert!(!unsafe { alloc_map(refused.as_mut_ptr()) });
        assert_eq!(
            TIMED_WAIT_ENTRIES.load(Relaxed),
            waits_before + 1,
            "enabling refusal park must restore the timed wait past the threshold"
        );
        assert_all_waiters_zero();

        // SAFETY: `pinned` is live.
        unsafe { free_map(pinned.as_mut_ptr()) };
        assert_eq!(TEST_USED.load(Relaxed), 0);
        assert_eq!(BREACHES.load(Relaxed), breaches_before, "test must not trigger any allocator breaches");
    }

    fn title_of_statics(used: u64, budget: u64) -> std::sync::MutexGuard<'static, ()> {
        let serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        TEST_TITLE_LOCK.store(false, Ordering::Release);
        TEST_USED.store(used, Relaxed);
        TEST_BUDGET.store(budget, Relaxed);
        TEST_STARVED.store(0, Relaxed);
        TEST_PEAK.store(0, Relaxed);
        T_PAUSE.store(0, Relaxed);
        OWN.store(0, Relaxed);
        LOWERED.store(0, Relaxed);
        CEILING.store(0, Relaxed);
        LOANS.store(0, Relaxed);
        PAUSE_SAID.store(0, Relaxed);
        set_elastic(0);
        LOCAL_EXCESS.store(0, Relaxed);
        FORCE_ASYNC_DECOMMIT.set(false);
        FORCE_STREAM_BUDGET_LOAN.set(Some(false));
        FORCE_REFUSAL_PARK.set(Some(false));
        unarm_lend();
        unarm_chunk();
        install(
            Title {
                lock: std::ptr::addr_of!(TEST_TITLE_LOCK) as usize,
                lock_fn: (test_lock as extern "system" fn(usize)) as usize,
                unlock_fn: (test_unlock as extern "system" fn(usize)) as usize,
                used: TEST_USED.as_ptr() as usize,
                budget: TEST_BUDGET.as_ptr() as usize,
                starved: TEST_STARVED.as_ptr() as usize,
                peak: TEST_PEAK.as_ptr() as usize,
                categories: TEST_CATEGORIES[0].as_ptr() as usize,
                pause: T_PAUSE.as_ptr() as usize,
            },
            |_, _| false,
            None,
        );
        serial
    }

    fn map_of(sizes: &[u64]) -> Vec<u8> {
        map_of_kinds(sizes, &[])
    }

    fn map_of_kinds(virtuals: &[u64], physicals: &[u64]) -> Vec<u8> {
        let sizes: Vec<u64> = virtuals.iter().chain(physicals).copied().collect();
        let mut map = vec![0u8; 16 + 24 * sizes.len()];
        map[0] = virtuals.len() as u8;
        map[1] = physicals.len() as u8;
        for (i, size) in sizes.iter().enumerate() {
            map[16 + 24 * i + 16..16 + 24 * i + 24].copy_from_slice(&size.to_le_bytes());
        }
        map
    }

    #[test]
    fn async_decommit_returns_blocks_and_drains_on_full_arena() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let page = PAGE as u64;
        let _serial = title_of_statics(0, 16 * page);
        let base = unsafe { VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0);
        *state() = Some(State::new(base, 4));
        FORCE_ASYNC_DECOMMIT.set(true);

        let committed_before = COMMITTED.load(Relaxed);
        let decommits_before = FRAME[DECOMMITS].load(Relaxed);

        // Fill the entire 4-page arena, free it asynchronously, then immediately
        // re-allocate all 4 pages (exercising NeedDrain recovery without false refusal).
        for _ in 0..8 {
            let mut map = map_of_kinds(&[2 * page], &[2 * page]);
            assert!(unsafe { alloc_map(map.as_mut_ptr()) });
            assert_eq!(TEST_USED.load(Relaxed), 4 * page);
            unsafe { free_map(map.as_mut_ptr()) };
            assert_eq!(TEST_USED.load(Relaxed), 0);
        }

        // Also test small-page async decommit + drain.
        let mut small = map_of(&[4096]);
        assert!(unsafe { alloc_map(small.as_mut_ptr()) });
        unsafe { free_map(small.as_mut_ptr()) };

        drain_decommits();
        assert!(!has_pending_decommits());
        assert_eq!(COMMITTED.load(Relaxed), committed_before);
        assert!(FRAME[DECOMMITS].load(Relaxed) >= decommits_before + 17);
        assert!(state().as_ref().is_some_and(|s| s.counted == 0 && s.blocks.is_empty() && s.small.is_empty()));

        FORCE_ASYNC_DECOMMIT.set(false);
        *state() = None;
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    const MIB: u64 = 1 << 20;

    // A title of statics for the tests that take its lock: its counters,
    // budgets and pause byte, and lock functions that do nothing. Those
    // tests run one at a time ([`loan_title_of_statics`]) and set what they read.
    static T_PAUSE: AtomicU8 = AtomicU8::new(0);

    thread_local! {
        /// What a test does as the next loan starts ([`Locked::lend`]), once:
        /// a look at the card or a change of the pause that comes between a
        /// hand-out's settle and its loan.
        static AT_LEND: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    }

    /// As a loan starts: what a test set for it ([`AT_LEND`]).
    pub(super) fn at_lend() {
        if let Some(f) = AT_LEND.with(|a| a.borrow_mut().take()) {
            f();
        }
    }

    thread_local! {
        /// What a test does between a frame's decision to take a rescue back
        /// and the title's lock ([`rescue_repay`]), once.
        static AT_REPAY: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    }

    /// Before a repay takes the title's lock: what a test set for it
    /// ([`AT_REPAY`]).
    pub(super) fn at_repay() {
        if let Some(f) = AT_REPAY.with(|a| a.borrow_mut().take()) {
            f();
        }
    }

    /// `f` runs as the next loan starts, and only then.
    fn at_next_lend(f: impl FnOnce() + 'static) {
        AT_LEND.with(|a| *a.borrow_mut() = Some(Box::new(f)));
    }

    /// Takes back what no loan ran ([`at_next_lend`]); whether there was any.
    fn unarm_lend() -> bool {
        AT_LEND.with(|a| a.borrow_mut().take()).is_some()
    }

    thread_local! {
        /// What a test does as a map's chunk of this index is handed out,
        /// once: a look at the card in the middle of a map.
        static AT_CHUNK: std::cell::RefCell<Option<(usize, Box<dyn FnOnce()>)>> =
            const { std::cell::RefCell::new(None) };
    }

    /// As a map's chunk `i` is handed out: what a test set for it
    /// ([`AT_CHUNK`]).
    pub(super) fn at_chunk(i: usize) {
        let f = AT_CHUNK.with(|a| {
            let mut a = a.borrow_mut();
            if a.as_ref().is_some_and(|(n, _)| *n == i) { a.take().map(|(_, f)| f) } else { None }
        });
        if let Some(f) = f {
            f();
        }
    }

    /// `f` runs as chunk `i` of the next map that has one is handed out, and
    /// only then.
    fn at_next_chunk(i: usize, f: impl FnOnce() + 'static) {
        AT_CHUNK.with(|a| *a.borrow_mut() = Some((i, Box::new(f))));
    }

    /// Takes back what no chunk ran ([`at_next_chunk`]); whether there was
    /// any.
    fn unarm_chunk() -> bool {
        AT_CHUNK.with(|a| a.borrow_mut().take()).is_some()
    }

    thread_local! {
        /// The OS error the next commit of the arena on this thread fails
        /// with, before the host is asked ([`State::commit`]), once.
        static COMMIT_ERROR: Cell<Option<i32>> = const { Cell::new(None) };
    }

    /// The error a test set for this commit ([`fail_next_commit`]), taken.
    pub(super) fn forced_commit_error() -> Option<std::io::Error> {
        COMMIT_ERROR.with(Cell::take).map(std::io::Error::from_raw_os_error)
    }

    /// The next commit of the arena on this thread fails with the OS error
    /// `code`.
    fn fail_next_commit(code: i32) {
        COMMIT_ERROR.with(|c| c.set(Some(code)));
    }

    /// A map whose commit the host refuses at its commit limit is refused
    /// with nothing handed out, counted apart from the arena's room, and
    /// the title's pool is marked starved, so its streaming evicts and the
    /// blocks it gives back return their commit to the system. A commit
    /// refused for another reason starves nothing, and with no refusal the
    /// same map is handed out.
    #[test]
    fn a_commit_refused_at_the_limit_starves_the_title_and_is_counted() {
        use xiaohu_core::commit::{ERROR_COMMITMENT_LIMIT, Subsystem, last_failure};
        // ERROR_INVALID_ADDRESS (winerror.h): a refusal not for the limit.
        const OTHER_ERROR: i32 = 487;
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(4, (4 * PAGE) as u64);
        // Only this thread's forced refusals reach this count.
        let at_limit = || FRAME[REFUSED_COMMIT].load(Relaxed);
        let before = at_limit();
        let nothing_handed_out = || state().as_ref().is_some_and(|s| s.blocks.is_empty() && s.small.is_empty());

        // A block's commit refused at the limit.
        let mut block = single_virtual_map((2 * PAGE) as u64);
        fail_next_commit(ERROR_COMMITMENT_LIMIT);
        // SAFETY: a valid 1-virtual-chunk resource map for the call.
        assert!(!unsafe { alloc_map(block.as_mut_ptr()) });
        assert!(forced_commit_error().is_none(), "the block's commit took the refusal");
        assert_eq!(TEST_STARVED.load(Relaxed), 1, "the title is told to evict");
        assert_eq!(at_limit() - before, 1);
        assert_eq!(TEST_USED.load(Relaxed), 0);
        assert!(nothing_handed_out());
        assert!(last_failure().is_some_and(|f| f.subsystem == Subsystem::Pager && f.os_error == ERROR_COMMITMENT_LIMIT));

        // A new small page's commit refused at the limit.
        TEST_STARVED.store(0, Relaxed);
        let mut small = single_virtual_map(SLOT as u64);
        fail_next_commit(ERROR_COMMITMENT_LIMIT);
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(small.as_mut_ptr()) });
        assert!(forced_commit_error().is_none(), "the small page's commit took the refusal");
        assert_eq!(TEST_STARVED.load(Relaxed), 1);
        assert_eq!(at_limit() - before, 2);
        assert_eq!(TEST_USED.load(Relaxed), 0, "the small page went back uncharged");
        assert!(nothing_handed_out());

        // Control: inside the title's streaming pause, a commit-limit refusal
        // is still counted at the limit but must not starve the pool (starving
        // while paused walks the title into its streaming deadlock break).
        TEST_STARVED.store(0, Relaxed);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        fail_next_commit(ERROR_COMMITMENT_LIMIT);
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(block.as_mut_ptr()) });
        assert!(forced_commit_error().is_none(), "the paused block's commit took the refusal");
        assert_eq!(TEST_STARVED.load(Relaxed), 0, "must not starve during streaming pause");
        assert_eq!(at_limit() - before, 3);
        assert!(nothing_handed_out());
        T_PAUSE.store(0, Relaxed);

        // Control: another refusal of the host starves nothing and is not
        // counted at the limit.
        TEST_STARVED.store(0, Relaxed);
        fail_next_commit(OTHER_ERROR);
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(block.as_mut_ptr()) });
        assert!(forced_commit_error().is_none(), "the block's commit took the refusal");
        assert_eq!(TEST_STARVED.load(Relaxed), 0);
        assert_eq!(at_limit() - before, 3);
        assert!(nothing_handed_out());

        // Control: nothing refused, the same map is handed out.
        // SAFETY: as above.
        assert!(unsafe { alloc_map(block.as_mut_ptr()) });
        assert_eq!(TEST_STARVED.load(Relaxed), 0);
        assert_eq!(TEST_USED.load(Relaxed), 2 * PAGE as u64);
        // SAFETY: `block` is live.
        unsafe { free_map(block.as_mut_ptr()) };
        assert_eq!(TEST_USED.load(Relaxed), 0);
    }

    /// As the host's call `k` begins for a map: what a test set for it
    /// ([`AT_MAKING`]).
    pub(super) fn at_making(k: usize) {
        let f = AT_MAKING.with(|a| {
            let mut a = a.borrow_mut();
            if a.as_ref().is_some_and(|(n, _)| *n == k) { a.take().map(|(_, f)| f) } else { None }
        });
        if let Some(f) = f {
            f();
        }
    }

    /// The host's calls apart from the locks (`on`) or under them, for this
    /// thread; `f` runs as call `k` for the next map begins.
    struct ApartForTest;

    impl ApartForTest {
        fn set(on: bool) -> Self {
            FORCE_COMMIT_APART.set(Some(on));
            ApartForTest
        }

        fn at_call(&self, k: usize, f: impl FnOnce() + 'static) {
            AT_MAKING.with(|a| *a.borrow_mut() = Some((k, Box::new(f))));
        }

        /// Whether what was set for a call is still waiting for it; taken back.
        fn unarm(&self) -> bool {
            AT_MAKING.with(|a| a.borrow_mut().take()).is_some()
        }
    }

    impl Drop for ApartForTest {
        fn drop(&mut self) {
            self.unarm();
            FORCE_COMMIT_APART.set(None);
        }
    }

    /// While Windows commits one map's pages another thread is handed out its
    /// own, a small chunk and a block: it waits for no lock, finds the first
    /// map in the title's count, and gets nothing of the first map's memory,
    /// not even the free slots of its new small page.
    #[test]
    fn a_maps_pages_are_committed_with_both_pager_locks_free() {
        use windows_sys::Win32::System::Memory::MEM_COMMIT;
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let arena = TestArena::open(32, 32 * PAGE as u64);
        let apart = ApartForTest::set(true);
        let theirs = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let told = theirs.clone();
        apart.at_call(0, move || {
            assert!(!TEST_TITLE_LOCK.load(Ordering::Acquire), "the title's lock is free");
            assert_eq!(TEST_USED.load(Relaxed), 4 * PAGE as u64, "all of the map is counted");
            let other = std::thread::spawn(|| {
                let mut other = map_of(&[SLOT as u64, 3 * PAGE as u64]);
                // SAFETY: valid test map; it takes both locks.
                assert!(unsafe { alloc_map(other.as_mut_ptr()) });
                other
            });
            *told.borrow_mut() = other.join().expect("the other thread's hand-out");
        });
        let mut map = map_of(&[3 * PAGE as u64, SLOT as u64, SLOT as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(map.as_mut_ptr()) });
        assert!(!apart.unarm(), "the host was asked apart");
        let mut other = theirs.borrow().clone();
        assert_eq!(other.len(), 16 + 24 * 2);

        let (block, small) = (test_chunk_addr(&map, 0), test_chunk_addr(&map, 1));
        assert_eq!(test_chunk_addr(&map, 2), small + SLOT, "a map's own small chunks share its new page");
        assert_ne!(test_chunk_addr(&other, 0) / PAGE, small / PAGE, "a page on its way is not another map's");
        let apart_from = |a: usize, b: usize| a + 3 * PAGE <= b || b + 3 * PAGE <= a;
        assert!(apart_from(block, test_chunk_addr(&other, 1)));
        for at in [block, block + 2 * PAGE, small, test_chunk_addr(&other, 0), test_chunk_addr(&other, 1) + 2 * PAGE] {
            assert!(at >= arena.base);
            assert_eq!(query_page_state(at), MEM_COMMIT);
        }
        assert_eq!(TEST_USED.load(Relaxed), 8 * PAGE as u64);
        assert_eq!(TEST_PEAK.load(Relaxed), 8 * PAGE as u64);

        // There now: its free slots are anybody's.
        let mut third = map_of(&[SLOT as u64]);
        let lower = small.min(test_chunk_addr(&other, 0) / PAGE * PAGE);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(third.as_mut_ptr()) });
        assert_eq!(test_chunk_addr(&third, 0) / PAGE, lower / PAGE);

        // SAFETY: live maps.
        unsafe {
            free_map(third.as_mut_ptr());
            free_map(map.as_mut_ptr());
            free_map(other.as_mut_ptr());
        }
        assert_eq!(TEST_USED.load(Relaxed), 0);
        assert!(state().as_ref().is_some_and(|s| s.counted == 0 && s.blocks.is_empty() && s.small.is_empty()));

        // Off: under the locks, and nothing is left for later.
        drop(apart);
        let under = ApartForTest::set(false);
        under.at_call(0, || panic!("with the switch off nothing is made apart"));
        // SAFETY: valid test map.
        unsafe {
            assert!(alloc_map(map.as_mut_ptr()));
            free_map(map.as_mut_ptr());
        }
        assert!(under.unarm());
    }

    /// Windows refuses the second of a map's two commits at its limit, and
    /// another thread has been handed out memory since the claim: the map goes
    /// back whole, what was committed of it with it, the other's stays, and
    /// the title is told to evict. The next hand-out finds the same room.
    #[test]
    fn a_map_refused_apart_from_the_locks_goes_back_whole() {
        use windows_sys::Win32::System::Memory::MEM_RESERVE;
        use xiaohu_core::commit::ERROR_COMMITMENT_LIMIT;
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let arena = TestArena::open(16, 16 * PAGE as u64);
        let apart = ApartForTest::set(true);
        let committed0 = COMMITTED.load(Relaxed);
        let refused0 = FRAME[REFUSED_COMMIT].load(Relaxed);
        let theirs = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let told = theirs.clone();
        apart.at_call(1, move || {
            let other = std::thread::spawn(|| {
                let mut other = map_of(&[PAGE as u64]);
                // SAFETY: valid test map.
                assert!(unsafe { alloc_map(other.as_mut_ptr()) });
                other
            });
            *told.borrow_mut() = other.join().expect("the other thread's hand-out");
            fail_next_commit(ERROR_COMMITMENT_LIMIT);
        });
        let mut map = map_of(&[2 * PAGE as u64, SLOT as u64]);
        // SAFETY: valid test map.
        assert!(!unsafe { alloc_map(map.as_mut_ptr()) });
        assert!(forced_commit_error().is_none() && !apart.unarm());
        drain_decommits();
        let mut other = theirs.borrow().clone();
        assert_eq!(TEST_USED.load(Relaxed), PAGE as u64, "the other map's alone");
        assert_eq!(COMMITTED.load(Relaxed), committed0 + PAGE as u64);
        assert_eq!(TEST_STARVED.load(Relaxed), 1);
        assert_eq!(FRAME[REFUSED_COMMIT].load(Relaxed), refused0 + 1);
        {
            let g = state();
            let st = g.as_ref().expect("open");
            assert!(st.small.is_empty() && st.blocks.len() == 1 && st.pending_decommits.is_empty());
            assert_eq!(st.counted, PAGE as u64);
        }
        // Nobody was handed what the map had been given for a moment.
        assert_eq!(test_chunk_addr(&map, 0), arena.base);
        assert_eq!(query_page_state(arena.base), MEM_RESERVE);
        assert_ne!(test_chunk_addr(&other, 0), arena.base);
        // SAFETY: valid test maps.
        unsafe {
            assert!(alloc_map(map.as_mut_ptr()));
            assert_eq!(test_chunk_addr(&map, 0), arena.base);
            free_map(map.as_mut_ptr());
            free_map(other.as_mut_ptr());
        }
        drain_decommits();
        assert_eq!((TEST_USED.load(Relaxed), COMMITTED.load(Relaxed)), (0, committed0));
    }

    /// Refused at the limit with blocks kept warm: those go back to Windows
    /// first and the map is tried again, unseen by the title.
    #[test]
    fn a_commit_refused_apart_gives_the_warm_pool_back_and_tries_again() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _headroom = with_headroom(Some(8 << 30));
        let _arena = TestArena::open(16, 16 * PAGE as u64);
        let _warm = with_warm_pool(true);
        let _apart = ApartForTest::set(true);
        let mut kept = map_of(&[PAGE as u64]);
        // SAFETY: valid test map.
        unsafe {
            assert!(alloc_map(kept.as_mut_ptr()));
            free_map(kept.as_mut_ptr());
        }
        assert_eq!(state().as_ref().expect("open").warm.bytes(), PAGE as u64);
        let refused0 = REFUSED_TOTAL.load(Relaxed);
        fail_next_commit(xiaohu_core::commit::ERROR_COMMITMENT_LIMIT);
        let mut map = map_of(&[2 * PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(map.as_mut_ptr()) });
        assert!(forced_commit_error().is_none(), "the first try took the refusal");
        assert_eq!(REFUSED_TOTAL.load(Relaxed), refused0);
        assert_eq!(TEST_STARVED.load(Relaxed), 0);
        assert_eq!(state().as_ref().expect("open").warm.bytes(), 0);
        assert_eq!(TEST_USED.load(Relaxed), 2 * PAGE as u64);
        // SAFETY: live map.
        unsafe { free_map(map.as_mut_ptr()) };
    }

    /// The arena is closed while Windows commits a map's pages: whoever closes
    /// it waits for the map's end, the pages go back, and the map is refused.
    #[test]
    fn an_arena_closed_while_a_maps_pages_are_made_waits_for_them() {
        use windows_sys::Win32::System::Memory::MEM_RESERVE;
        static CLOSED: AtomicBool = AtomicBool::new(false);
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let arena = TestArena::open(8, 8 * PAGE as u64);
        let apart = ApartForTest::set(true);
        let committed0 = COMMITTED.load(Relaxed);
        CLOSED.store(false, Relaxed);
        let closer = std::rc::Rc::new(std::cell::RefCell::new(None));
        let told = closer.clone();
        apart.at_call(0, move || {
            *told.borrow_mut() = Some(std::thread::spawn(|| {
                clear_arena();
                CLOSED.store(true, Ordering::Release);
            }));
            while state().is_some() {
                std::thread::yield_now();
            }
            assert!(!CLOSED.load(Ordering::Acquire), "it waits for the map");
        });
        let mut map = map_of(&[2 * PAGE as u64, SLOT as u64]);
        // SAFETY: valid test map.
        assert!(!unsafe { alloc_map(map.as_mut_ptr()) });
        let closer = closer.borrow_mut().take().expect("begun");
        closer.join().expect("the arena closes");
        assert_eq!((TEST_USED.load(Relaxed), COMMITTED.load(Relaxed)), (0, committed0));
        for page in 0..8 {
            assert_eq!(query_page_state(arena.base + page * PAGE), MEM_RESERVE);
        }
    }

    /// A freed block the decommit worker has no room for waits for the end of
    /// the locks, and is nobody's until Windows has its pages.
    #[test]
    fn a_large_block_goes_back_after_the_locks_too() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        // More than the worker's queue takes, in the only block of its size.
        let pages = (MAX_PENDING_DECOMMIT_BYTES / PAGE as u64) as usize + 1;
        let _arena = TestArena::open(2048, 4096 * PAGE as u64);
        let _apart = ApartForTest::set(true);
        let committed0 = COMMITTED.load(Relaxed);
        let bytes = (pages * PAGE) as u64;
        let mut map = map_of(&[bytes]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(map.as_mut_ptr()) });
        let pending = {
            let mut g = state();
            let st = g.as_mut().expect("open");
            assert!(st.unblock_with_cap(test_chunk_addr(&map, 0), bytes, Kind::Cpu, "test", None).is_some());
            assert_eq!(COMMITTED.load(Relaxed), committed0 + bytes, "not given back under the lock");
            assert!(st.buddy.free[order_for(bytes)].is_empty(), "nor to be had by anyone yet");
            st.take_pending()
        };
        TEST_USED.store(0, Relaxed);
        finish_decommits(pending);
        assert_eq!(COMMITTED.load(Relaxed), committed0);
        // SAFETY: valid test map.
        unsafe {
            assert!(alloc_map(map.as_mut_ptr()), "its room is back");
            free_map(map.as_mut_ptr());
        }
        assert_eq!(COMMITTED.load(Relaxed), committed0);
    }

    /// Installs the title of statics (once), holds the tests that use it
    /// one at a time, enables the loan switch for this test thread, and
    /// sets its pool at `used` of a budget lowered to `lowered` from 3977 MB,
    /// out of any pause, with nothing lent, and a look at the card that gives
    /// 4 GiB of room.
    fn loan_title_of_statics(used: u64, lowered: u64) -> std::sync::MutexGuard<'static, ()> {
        let serial = title_of_statics(used, lowered);
        OWN.store(3977 * MIB, Relaxed);
        LOWERED.store(lowered, Relaxed);
        FORCE_STREAM_BUDGET_LOAN.set(Some(true));
        crate::cardmem::set_room(Some(4096 * MIB));
        serial
    }

    /// An elastic budget from 2400 MB up to `most`, stepped with a count of
    /// refusals of its own: other tests refuse hand-outs meanwhile.
    struct Rising {
        total: u64,
        _serial: std::sync::MutexGuard<'static, ()>,
    }

    impl Rising {
        fn to(most: u64) -> Self {
            let serial = title_of_statics(2400 * MIB, 2400 * MIB);
            OWN.store(3977 * MIB, Relaxed);
            LOWERED.store(2400 * MIB, Relaxed);
            set_elastic(most);
            let total = ELASTIC.lock().unwrap().seen;
            Rising { total, _serial: serial }
        }

        /// The title's budget in MB after a frame with `refused` refusals.
        fn frame(&mut self, refused: u64, room: u64, over: bool) -> u64 {
            self.total += refused;
            elastic_step(self.total, room, over);
            TEST_BUDGET.load(Relaxed) / MIB
        }
    }

    impl Drop for Rising {
        fn drop(&mut self) {
            set_elastic(0);
        }
    }

    #[test]
    fn stream_elastic_switch_defaults_off() {
        use std::ffi::OsStr;
        assert!(!elastic_asked_in(None, None));
        assert!(!elastic_asked_in(Some(OsStr::new("0")), None));
        assert!(!elastic_asked_in(Some(OsStr::new("off")), None));
        assert!(elastic_asked_in(Some(OsStr::new("1")), None));
        assert!(elastic_asked_in(Some(OsStr::new("on")), None));
        assert!(elastic_asked_in(None, Some(OsStr::new("1"))));
        assert!(!elastic_asked_in(Some(OsStr::new("0")), Some(OsStr::new("1"))));
    }

    #[test]
    fn a_refused_automatic_budget_rises_with_the_cards_room_to_the_titles_own() {
        let mut b = Rising::to(elastic_most(2400 * MIB, 2470 * MIB, 4096 * MIB));
        let room = 500 * MIB;
        assert_eq!(b.frame(0, room, false), 2400, "not refused");
        assert_eq!(b.frame(9, ELASTIC_STEP - 1, false), 2400, "no room on the card");
        assert_eq!(b.frame(9, room, true), 2400, "the card is short of memory");
        assert!(elastic_grows(room) && !elastic_grows(ELASTIC_STEP - 1));
        for want in [2432, 2464, 2470, 2470] {
            assert_eq!(b.frame(1, room, false), want);
        }
        assert!(!elastic_grows(room), "at the title's own nothing rises");
        assert_eq!(elastic_most(2400 * MIB, 3977 * MIB, 3000 * MIB), 3000 * MIB, "within the arena");
        assert_eq!(elastic_most(2400 * MIB, 2400 * MIB, 4096 * MIB), 0);
    }

    #[test]
    fn the_elastic_budget_comes_back_after_a_calm_or_a_full_card_never_under_the_use() {
        let mut b = Rising::to(3977 * MIB);
        let room = 500 * MIB;
        for want in [2432, 2464, 2496, 2528] {
            assert_eq!(b.frame(1, room, false), want);
        }
        for _ in 1..ELASTIC_CALM {
            assert_eq!(b.frame(0, room, false), 2528, "not before the calm is over");
        }
        TEST_USED.store(2510 * MIB, Relaxed);
        assert_eq!(b.frame(0, room, false), 2510, "held at the use");
        assert_eq!(b.frame(0, room, false), 2510);
        // A full card does not wait for the calm.
        assert_eq!(b.frame(1, room, false), 2542);
        TEST_USED.store(2300 * MIB, Relaxed);
        assert_eq!(b.frame(0, 0, true), 2510);
        assert_eq!(b.frame(1, 0, true), 2478, "nor for the refusals to end");
        for _ in 0..8 {
            b.frame(0, 0, true);
        }
        assert_eq!(b.frame(0, 0, true), 2400, "never under the lowered one");
    }

    #[test]
    fn a_repaid_loan_leaves_the_elastic_rise() {
        let mut b = Rising::to(3977 * MIB);
        FORCE_STREAM_BUDGET_LOAN.set(Some(true));
        crate::cardmem::set_room(Some(4096 * MIB));
        assert_eq!(b.frame(1, 500 * MIB, false), 2432);
        TEST_USED.store(2432 * MIB, Relaxed);
        let t = Locked::take();
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        assert!(t.lend(4 * MIB));
        assert!(TEST_BUDGET.load(Relaxed) > 2432 * MIB);
        T_PAUSE.store(0, Relaxed);
        TEST_USED.store(2000 * MIB, Relaxed);
        t.settle();
        assert_eq!(TEST_BUDGET.load(Relaxed), 2432 * MIB);
    }

    /// A pool with `used` MB in use of a budget lowered to 2500 MB from the
    /// Series S's 3977, the rescue on, out of any pause. Restored on drop.
    struct Rescuing(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

    impl Rescuing {
        fn with(used: u64) -> Self {
            let serial = title_of_statics(used * MIB, 2500 * MIB);
            OWN.store(3977 * MIB, Relaxed);
            LOWERED.store(2500 * MIB, Relaxed);
            RESCUED_TO.store(0, Relaxed);
            RESCUE.store(true, Relaxed);
            RESCUE_WAITS.store(true, Relaxed);
            // The rescues of the tests before are said already.
            let said = [AT_STOP, IN_WAIT].map(|i| RESCUES[i].load(Relaxed));
            *RESCUE_WATCH.lock().unwrap_or_else(|e| e.into_inner()) = RescueWatch { said, ..RescueWatch::NEW };
            Rescuing(serial)
        }

        fn budget(&self) -> u64 {
            TEST_BUDGET.load(Relaxed) / MIB
        }
    }

    impl Drop for Rescuing {
        fn drop(&mut self) {
            RESCUE.store(false, Relaxed);
            RESCUE_WAITS.store(false, Relaxed);
            RESCUED_TO.store(0, Relaxed);
            LOWERED.store(0, Relaxed);
            OWN.store(0, Relaxed);
            CEILING.store(0, Relaxed);
            T_PAUSE.store(0, Relaxed);
        }
    }

    #[test]
    fn the_rescue_is_on_by_itself_for_the_cards_with_a_lowered_budget_only() {
        for mb in [3_072, 4_096, 6_144, 6_999, 7_000, 7_899, 8_151, 8_192, 8_703] {
            assert!(rescue_for(None, Some(mb), Some(false)), "{mb}");
        }
        for mb in [128, 1_023, 8_704, 10_240, 12_010, 24_576] {
            assert!(!rescue_for(None, Some(mb), Some(false)), "{mb}");
        }
        assert!(!rescue_for(None, None, Some(false)), "an unknown card stays as it was");
        for mb in [2_048, 4_096, 6_144, 8_192] {
            assert!(rescue_for(None, Some(mb), None), "{mb}: not known, by the memory");
        }
        assert!(rescue_for(Some(true), Some(12_010), Some(false)));
        assert!(!rescue_for(Some(false), Some(6_144), Some(false)));
        assert!(!rescue_for(Some(false), Some(8_192), Some(false)));
        assert!(!rescue_for(Some(false), Some(4_096), Some(true)));
        // Waits: by itself under 7000 MB only, by the switch on any card.
        assert!(rescue_waits_for(None, Some(6_999), Some(false)));
        for mb in [7_000, 7_899, 8_192] {
            assert!(!rescue_waits_for(None, Some(mb), Some(false)), "{mb}");
        }
        assert!(!rescue_waits_for(None, None, Some(false)));
        assert!(rescue_waits_for(Some(true), Some(8_192), Some(false)));
        assert!(!rescue_waits_for(Some(false), Some(4_096), Some(true)));
    }

    /// The start lowers the budget by the memory set aside alone (128 MB on many PCs, 1 to 8 GB
    /// on handhelds): the rescue is there for each, at the title's break and in a wait.
    #[test]
    fn a_processors_graphics_are_rescued_whatever_is_set_aside_for_them() {
        for mb in [None, Some(128), Some(512), Some(1_024), Some(4_096), Some(8_192), Some(16_384)] {
            assert!(rescue_for(None, mb, Some(true)), "{mb:?}");
            assert!(rescue_waits_for(None, mb, Some(true)), "{mb:?}");
        }
    }

    #[test]
    fn the_rescue_knows_the_card_before_there_is_a_device() {
        let by_itself = |(mb, uma)| rescue_for(None, mb, uma);
        let known = |mb, uma| Some((Some(mb), Some(uma)));
        // The device's own figures where there is one.
        let device = |known, built_in| rescue_card(known, || panic!("the device is asked"), || built_in, None);
        assert_eq!(device(known(8_192, false), false), (Some(8_192), Some(false)));
        // None yet: the adapter it will be made on.
        let adapter = |mb, built_in| rescue_card(None, || mb, || built_in, None);
        assert_eq!(adapter(Some(8_151), false), (Some(8_151), None));
        assert!(by_itself(adapter(Some(6_144), false)));
        assert!(by_itself(adapter(Some(8_151), false)));
        assert!(!by_itself(adapter(Some(12_010), false)));
        assert!(by_itself(adapter(Some(128), true)), "a processor's graphics");
        assert!(!by_itself(adapter(Some(0), false)));
        assert!(!by_itself(adapter(None, false)), "an unknown card stays as it was");
        // A chip vkd3d-proton does not call one, with 512 MB or 16 GB set aside.
        for mb in [512, 16_384] {
            let (mb, uma) = device(known(mb, false), true);
            assert!(rescue_for(None, mb, uma) && rescue_waits_for(None, mb, uma), "{mb:?}");
        }
        // `XIAOHU_UMA=0`: the player's word.
        for (mb, forced) in [(512, false), (8_192, true)] {
            for host in [None, known(mb, forced)] {
                let card = rescue_card(host, || Some(mb), || !forced, Some(forced));
                assert_eq!(card, (Some(mb), Some(forced)));
                assert_eq!(by_itself(card) && rescue_waits_for(None, card.0, card.1), forced);
            }
        }
    }


    #[test]
    fn an_8_gb_card_is_rescued_at_the_stop_but_not_in_a_wait() {
        let r = Rescuing::with(2500);
        RESCUE_WAITS.store(false, Relaxed);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        let (mut now, mut total) = (10_000_000, 0);
        for _ in 0..300 {
            now += 33_000;
            total += 5;
            rescue_step(now, total);
        }
        assert_eq!(r.budget(), 2500, "ten seconds of waiting: as without the rescue");
        assert!(rescue_at_stop());
        assert_eq!(r.budget(), 2628);
        // It comes back as after any rescue: after two seconds of play.
        T_PAUSE.store(0, Relaxed);
        TEST_USED.store(2300 * MIB, Relaxed);
        rescue_step(now + 33_000, total);
        assert_eq!(r.budget(), 2628);
        rescue_step(now + 66_000, total);
        rescue_step(now + 66_000 + RESCUE_WAIT_US, total);
        assert_eq!(r.budget(), 2500);
        assert_eq!(RESCUED_TO.load(Relaxed), 0);
    }

    #[test]
    fn at_its_stop_the_title_gets_a_step_at_a_time_up_to_its_own_budget() {
        let r = Rescuing::with(2500);
        // Where the loan fails: no room under the card's target at all.
        crate::cardmem::set_room(Some(0));
        assert!(rescue_at_stop());
        assert_eq!(r.budget(), 2628);
        let mut steps = 1;
        while rescue_at_stop() {
            steps += 1;
            assert!(steps <= 12, "the rescues must come to an end");
        }
        assert_eq!((steps, r.budget()), (12, 3977), "never past the title's own, then its stop is its own");
        // Switched off, or with the title's own budget in place, the stop is left alone.
        TEST_BUDGET.store(2500 * MIB, Relaxed);
        RESCUE.store(false, Relaxed);
        assert!(!rescue_at_stop());
        RESCUE.store(true, Relaxed);
        LOWERED.store(0, Relaxed);
        assert!(!rescue_at_stop());
        assert_eq!(r.budget(), 2500);
    }

    #[test]
    fn a_wait_with_refusals_all_along_raises_the_budget_and_play_brings_it_back() {
        let r = Rescuing::with(2500);
        let mut total = 0;
        let mut now = 10_000_000;
        // Refused in play: the title copes by itself, however long.
        for _ in 0..300 {
            now += 33_000;
            total += 5;
            rescue_step(now, total);
        }
        assert_eq!(r.budget(), 2500);
        // Held, but nothing refused: it waits for storage, not for memory.
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        for _ in 0..300 {
            now += 33_000;
            rescue_step(now, total);
        }
        assert_eq!(r.budget(), 2500);
        // Held and refused: after two seconds, not before.
        for _ in 0..60 {
            now += 33_000;
            total += 5;
            rescue_step(now, total);
        }
        assert_eq!(r.budget(), 2500);
        for _ in 0..3 {
            now += 33_000;
            total += 5;
            rescue_step(now, total);
        }
        assert_eq!(r.budget(), 2628);
        // The title fills it and goes on: back only after two seconds of play,
        // never under the use.
        TEST_USED.store(2600 * MIB, Relaxed);
        T_PAUSE.store(0, Relaxed);
        rescue_step(now + 33_000, total);
        assert_eq!(r.budget(), 2628);
        rescue_step(now + 33_000 + RESCUE_WAIT_US, total);
        assert_eq!(r.budget(), 2600);
        assert_ne!(RESCUED_TO.load(Relaxed), 0);
        TEST_USED.store(2300 * MIB, Relaxed);
        rescue_step(now + 66_000 + RESCUE_WAIT_US, total);
        assert_eq!(r.budget(), 2500);
        assert_eq!(RESCUED_TO.load(Relaxed), 0);
    }

    #[test]
    fn a_stop_in_a_blocking_load_keeps_its_room_until_two_seconds_after_the_last_one() {
        // No streaming pause is held in a blocking load, and play went before it.
        let r = Rescuing::with(2500);
        let mut now = 10_000_000;
        for _ in 0..100 {
            now += 33_000;
            rescue_step(now, 0);
        }
        // A stop a frame, the pool never filled further: the rescues add up and
        // come to an end, they are not taken back between two stops.
        let mut steps = 0;
        while rescue_at_stop() {
            steps += 1;
            assert!(steps <= 12, "the rescues must come to an end");
            now += 33_000;
            rescue_step(now, 0);
        }
        assert_eq!((steps, r.budget()), (12, 3977));
        // Two seconds without a stop.
        rescue_step(now + RESCUE_WAIT_US - 33_000, 0);
        assert_eq!(r.budget(), 3977);
        rescue_step(now + RESCUE_WAIT_US, 0);
        assert_eq!(r.budget(), 2500);
        assert_eq!(RESCUED_TO.load(Relaxed), 0);
    }

    /// The title stops again on its own thread just as the frame's thread has
    /// decided to take the rescue before back.
    #[test]
    fn a_stop_while_the_budget_is_about_to_come_back_keeps_its_room() {
        let r = Rescuing::with(2500);
        RESCUE_WAITS.store(false, Relaxed);
        assert!(rescue_at_stop());
        assert_eq!(r.budget(), 2628);
        let now = 10_000_000;
        rescue_step(now, 0);
        TEST_USED.store(2300 * MIB, Relaxed);
        AT_REPAY.with(|a| {
            *a.borrow_mut() = Some(Box::new(|| {
                assert!(std::thread::spawn(rescue_at_stop).join().unwrap(), "the title is given room");
            }));
        });
        rescue_step(now + RESCUE_WAIT_US, 0);
        assert!(AT_REPAY.with(|a| a.borrow().is_none()), "the stop came in between");
        assert_eq!(r.budget(), 2756, "neither rescue is taken back");
        assert_eq!(RESCUED_TO.load(Relaxed), 2756 * MIB);
        // Two seconds from the frame that sees the stop, not from the stop before.
        let seen = now + RESCUE_WAIT_US + 33_000;
        rescue_step(seen, 0);
        rescue_step(seen + RESCUE_WAIT_US - 1, 0);
        assert_eq!(r.budget(), 2756);
        rescue_step(seen + RESCUE_WAIT_US, 0);
        assert_eq!(r.budget(), 2500);
        assert_eq!(RESCUED_TO.load(Relaxed), 0);
    }

    #[test]
    fn the_loans_settle_leaves_a_rescue_alone_outside_the_pause_too() {
        let r = Rescuing::with(2500);
        FORCE_STREAM_BUDGET_LOAN.set(Some(true));
        assert!(rescue_at_stop());
        let t = Locked::take();
        t.settle();
        drop(t);
        assert_eq!(r.budget(), 2628);
        // It comes back by the rescue's own step.
        rescue_repay(RESCUES[AT_STOP].load(Relaxed));
        assert_eq!(r.budget(), 2500);
        FORCE_STREAM_BUDGET_LOAN.set(Some(false));
    }

    #[test]
    fn the_loans_settle_does_not_take_a_rescue_back_in_the_pause() {
        let r = Rescuing::with(2500);
        FORCE_STREAM_BUDGET_LOAN.set(Some(true));
        crate::cardmem::set_room(Some(0));
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        assert!(rescue_at_stop());
        let t = Locked::take();
        t.settle();
        drop(t);
        assert_eq!(r.budget(), 2628);
        FORCE_STREAM_BUDGET_LOAN.set(Some(false));
    }

    #[test]
    fn stream_budget_loan_switch_defaults_off_and_leaves_pause_untouched() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        assert_eq!(parse_stream_budget_loan(None), Ok(false));
        assert_eq!(parse_stream_budget_loan(Some("")), Ok(false));
        assert_eq!(parse_stream_budget_loan(Some("0")), Ok(false));
        assert_eq!(parse_stream_budget_loan(Some("off")), Ok(false));
        assert_eq!(parse_stream_budget_loan(Some("false")), Ok(false));
        assert_eq!(parse_stream_budget_loan(Some("no")), Ok(false));
        assert_eq!(parse_stream_budget_loan(Some("1")), Ok(true));
        assert_eq!(parse_stream_budget_loan(Some(" ON ")), Ok(true));
        assert_eq!(parse_stream_budget_loan(Some("true")), Ok(true));
        assert_eq!(parse_stream_budget_loan(Some("yes")), Ok(true));
        assert!(parse_stream_budget_loan(Some("bogus")).is_err());

        // With the switch off, a streaming pause neither lends past a lowered
        // budget nor holds the budget below the lowered budget when room is 0.
        let page = PAGE as u64;
        let _serial = title_of_statics(0, 3 * page);
        OWN.store(3977 * MIB, Relaxed);
        LOWERED.store(3 * page, Relaxed);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        // SAFETY: a new reservation, the test's own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 8 * PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0);
        *state() = Some(State::new(base, 8));

        // 0 room in a streaming pause must NOT hold the budget down when off.
        crate::cardmem::set_room(Some(0));
        let mut two = map_of(&[2 * page]);
        // SAFETY: valid single-chunk map.
        assert!(unsafe { alloc_map(two.as_mut_ptr()) });
        assert_eq!(TEST_BUDGET.load(Relaxed), 3 * page);
        assert_eq!(CEILING.load(Relaxed), 0);

        // Plenty of room in a streaming pause must NOT lend when off.
        crate::cardmem::set_room(Some(4096 * MIB));
        let mut over = map_of(&[2 * page]);
        // SAFETY: valid single-chunk map.
        assert!(!unsafe { alloc_map(over.as_mut_ptr()) });
        assert_eq!(TEST_BUDGET.load(Relaxed), 3 * page);
        assert_eq!(LOANS.load(Relaxed), 0);

        // SAFETY: freeing the map handed out above.
        unsafe { free_map(two.as_mut_ptr()) };
        assert_eq!(TEST_BUDGET.load(Relaxed), 3 * page);
        *state() = None;
        // SAFETY: the test's reservation.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn a_loan_fits_the_hand_out_and_a_step_up_to_the_ceiling() {
        // The pool full at a budget of 2000 MB: a hand-out of 4 MB
        // raises it by what it needs and the step.
        assert_eq!(loan(2000 * MIB, 4 * MIB, 2000 * MIB, 3977 * MIB), Some(2068 * MIB));
        // Near the ceiling: up to it and no further.
        assert_eq!(loan(3950 * MIB, 4 * MIB, 3950 * MIB, 3977 * MIB), Some(3977 * MIB));
        // Past it: refused, as with no loan.
        assert_eq!(loan(3975 * MIB, 4 * MIB, 3975 * MIB, 3977 * MIB), None);
        // Never under the budget.
        assert_eq!(loan(2000 * MIB, 4 * MIB, 3000 * MIB, 3977 * MIB), Some(3000 * MIB));
        // A garbage estimate that overflows is refused.
        assert_eq!(loan(u64::MAX, 1, 0, u64::MAX), None);
        // A budget over the ceiling (a new look lowered it), with a hand-out
        // that fits under the ceiling: the ceiling, never the budget over it.
        assert_eq!(loan(2000 * MIB, 64 * MIB, 2164 * MIB, 2100 * MIB), Some(2100 * MIB));
        // And past the ceiling, refused.
        assert_eq!(loan(2000 * MIB, 200 * MIB, 2164 * MIB, 2100 * MIB), None);
        // A use and a ceiling off the title's 64 KiB: the ceiling is taken
        // down to 64 KiB first, so a hand-out between the two is refused,
        // never lent a budget rounded under it.
        let k64 = 64 << 10;
        assert_eq!(loan(2000 * MIB + k64 / 2, k64, 2000 * MIB, 2000 * MIB + 7 * k64 / 4), None);
        assert_eq!(loan(2000 * MIB, k64, 2000 * MIB, 2000 * MIB + k64 + 1), Some(2000 * MIB + k64));
    }

    #[test]
    fn the_ceiling_is_the_use_and_the_cards_room_never_the_budget() {
        // A budget of 2000 MB with 1500 MB in use and 500 MB of room
        // on the card may hold 2000 MB, not the budget and the room (2500).
        assert_eq!(loan_ceiling(1500 * MIB, 3977 * MIB, Some(500 * MIB)), 2000 * MIB);
        // With 100 MB of room: 1600 MB, not 2100.
        assert_eq!(loan_ceiling(1500 * MIB, 3977 * MIB, Some(100 * MIB)), 1600 * MIB);
        assert_eq!(loan_ceiling(2000 * MIB, 3977 * MIB, Some(700 * MIB)), 2700 * MIB);
        // At most the title's own budget.
        assert_eq!(loan_ceiling(3000 * MIB, 3977 * MIB, Some(2000 * MIB)), 3977 * MIB);
        // No room: what is held, all of it (the CPU's chunks with the GPU's).
        assert_eq!(loan_ceiling(1500 * MIB, 3977 * MIB, Some(0)), 1500 * MIB);
        // A use past the title's budget is kept, never cut under.
        assert_eq!(loan_ceiling(4000 * MIB, 3977 * MIB, Some(0)), 4000 * MIB);
        // No figures from the system: nothing past what is held.
        assert_eq!(loan_ceiling(1500 * MIB, 3977 * MIB, None), 1500 * MIB);
    }

    #[test]
    fn a_budget_lent_steps_back_with_the_use_and_never_under_it() {
        assert_eq!(repaid(3000 * MIB, 2000 * MIB, 2500 * MIB), 2500 * MIB);
        // The use in 64 KiB, as the title counts it.
        assert_eq!(repaid(3000 * MIB, 2000 * MIB, 2500 * MIB + 1), 2500 * MIB + 0x10000);
        assert_eq!(repaid(3000 * MIB, 2000 * MIB, 1800 * MIB), 2000 * MIB);
        // Never up.
        assert_eq!(repaid(2500 * MIB, 2000 * MIB, 2600 * MIB), 2500 * MIB);
        assert_eq!(repaid(2000 * MIB, 2000 * MIB, 2600 * MIB), 2000 * MIB);
    }

    #[test]
    fn only_the_streaming_pause_lends_and_the_loan_is_repaid_after_it() {
        let _serial = loan_title_of_statics(2000 * MIB, 2000 * MIB);
        let t = Locked::take();

        // While the game runs, the lowered budget refuses as before.
        assert!(!t.lend(4 * MIB));
        assert_eq!(TEST_BUDGET.load(Relaxed), 2000 * MIB);
        // Another kind of pause alone lends nothing.
        T_PAUSE.store(1, Relaxed);
        assert!(!t.lend(4 * MIB));
        // The streaming pause (alone or with the other) lends.
        T_PAUSE.store(STREAMING_PAUSE | 1, Relaxed);
        assert!(t.lend(4 * MIB));
        assert_eq!(TEST_BUDGET.load(Relaxed), 2068 * MIB);
        assert_eq!(CEILING.load(Relaxed), 3977 * MIB);
        TEST_USED.store(2004 * MIB, Relaxed);
        // In the pause nothing is repaid.
        t.settle();
        assert_eq!(TEST_BUDGET.load(Relaxed), 2068 * MIB);
        // Over: back to the use, then to the lowered budget as it falls.
        T_PAUSE.store(0, Relaxed);
        t.settle();
        assert_eq!(CEILING.load(Relaxed), 0);
        assert_eq!(TEST_BUDGET.load(Relaxed), 2004 * MIB);
        TEST_USED.store(1900 * MIB, Relaxed);
        t.settle();
        assert_eq!(TEST_BUDGET.load(Relaxed), 2000 * MIB);
        // With no budget lowered nothing is lent.
        LOWERED.store(0, Relaxed);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        TEST_USED.store(2000 * MIB, Relaxed);
        assert!(!t.lend(4 * MIB));
        assert_eq!(TEST_BUDGET.load(Relaxed), 2000 * MIB);
    }

    /// In the streaming pause, a map whose estimate is lent for, of which a
    /// small chunk makes a new small page (the title's count up 64 KiB) and
    /// a later chunk finds no room in the arena, is refused with nothing
    /// handed out, and nothing lent either: the budget, the count and the
    /// loans are where they were before the map. Then the arena has room
    /// again for that later chunk alone, which is lent for and stays lent.
    #[test]
    fn a_map_refused_after_its_loan_gives_the_loan_back() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let _serial = loan_title_of_statics(2000 * MIB, 2000 * MIB);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        // An arena of two pages: the small page takes the first, and a block
        // of two pages then finds no room.
        // SAFETY: a new reservation, the test's own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 2 * PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0, "the test's arena was reserved");
        *state() = Some(State::new(base, 2));

        let mut map = map_of(&[4096, 2 * PAGE as u64]);
        // SAFETY: a map of the title's shape, the test's own for the call.
        assert!(!unsafe { alloc_map(map.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), 2000 * MIB, "the small page went back with the map");
        assert_eq!(TEST_BUDGET.load(Relaxed), 2000 * MIB, "the map's loan went back with it");
        assert_eq!(LOANS.load(Relaxed), 0);
        assert!(state().as_ref().is_some_and(|s| s.small.is_empty() && s.blocks.is_empty()));

        // The block alone fits the arena now: lent for, handed out, kept.
        let mut map = map_of(&[2 * PAGE as u64]);
        // SAFETY: as above.
        assert!(unsafe { alloc_map(map.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), 2000 * MIB + 2 * PAGE as u64);
        assert_eq!(TEST_BUDGET.load(Relaxed), 2064 * MIB + 2 * PAGE as u64);
        assert_eq!(LOANS.load(Relaxed), 1);
        // SAFETY: as above.
        unsafe { free_map(map.as_mut_ptr()) };
        assert_eq!(TEST_USED.load(Relaxed), 2000 * MIB);

        *state() = None;
        // SAFETY: the test's reservation; nothing in it is handed out now.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// End to end with pages of the CPU in the use: a budget of three pages
    /// with two of them held by a CPU chunk, and a card with room for one
    /// more page. A GPU chunk of two pages fits the budget and the room
    /// (four pages) but not the use and the room (three): refused, with
    /// nothing lent and the CPU's pages kept. In a pause with room for two
    /// pages it is lent for.
    #[test]
    fn a_loan_grows_the_pool_by_the_cards_room_past_its_use_not_its_budget() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let page = PAGE as u64;
        let _serial = loan_title_of_statics(0, 3 * page);
        // SAFETY: a new reservation, the test's own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0, "the test's arena was reserved");
        *state() = Some(State::new(base, 4));

        // Out of the pause, two pages of the CPU under the budget of three.
        let mut cpu = map_of_kinds(&[2 * page], &[]);
        // SAFETY: a map of the title's shape, the test's own for the call.
        assert!(unsafe { alloc_map(cpu.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), 2 * page);

        // In the pause, room for one page: two of the GPU's are refused.
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(Some(page));
        let mut gpu = map_of_kinds(&[], &[2 * page]);
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(gpu.as_mut_ptr()) });
        assert_eq!(TEST_BUDGET.load(Relaxed), 3 * page, "nothing was lent past the use and the room");
        assert_eq!(TEST_USED.load(Relaxed), 2 * page, "the CPU's pages are kept");
        assert_eq!(LOANS.load(Relaxed), 0);

        // A ceiling never rises within a pause: the next pause, with room
        // for two pages, lends for it, up to the use and the room.
        T_PAUSE.store(0, Relaxed);
        Locked::take().settle();
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(Some(2 * page));
        // SAFETY: as above.
        assert!(unsafe { alloc_map(gpu.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), 4 * page);
        assert_eq!(TEST_BUDGET.load(Relaxed), 4 * page);
        assert_eq!(LOANS.load(Relaxed), 1);

        // SAFETY: as above, each map handed out once.
        unsafe {
            free_map(gpu.as_mut_ptr());
            free_map(cpu.as_mut_ptr());
        }
        assert_eq!(TEST_USED.load(Relaxed), 0);
        *state() = None;
        // SAFETY: the test's reservation; nothing in it is handed out now.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// Over a long pause the card's room can fall as its other memory
    /// grows: a new look lowers the ceiling and a budget lent past it comes
    /// back to it, never under the use; a look with more room does not raise
    /// it again within the pause.
    #[test]
    fn the_pause_ceiling_follows_a_falling_card_room_and_never_rises() {
        let _serial = loan_title_of_statics(2000 * MIB, 2000 * MIB);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(Some(400 * MIB));
        let t = Locked::take();
        assert!(t.lend(100 * MIB));
        assert_eq!(CEILING.load(Relaxed), 2400 * MIB);
        assert_eq!(TEST_BUDGET.load(Relaxed), 2164 * MIB);
        TEST_USED.store(2100 * MIB, Relaxed);

        // The card's other memory took the room: back to the use.
        crate::cardmem::set_room(Some(0));
        t.settle();
        assert_eq!(CEILING.load(Relaxed), 2100 * MIB);
        assert_eq!(TEST_BUDGET.load(Relaxed), 2100 * MIB);
        // Room again: the ceiling stays where it fell in this pause.
        crate::cardmem::set_room(Some(1000 * MIB));
        assert!(!t.lend(64 * MIB));
        assert_eq!(CEILING.load(Relaxed), 2100 * MIB);
        assert_eq!(TEST_BUDGET.load(Relaxed), 2100 * MIB);

        // Over: back down with the use, to the lowered budget.
        T_PAUSE.store(0, Relaxed);
        TEST_USED.store(1900 * MIB, Relaxed);
        t.settle();
        assert_eq!(CEILING.load(Relaxed), 0);
        assert_eq!(TEST_BUDGET.load(Relaxed), 2000 * MIB);
    }

    /// With no figures of the card's memory, nothing is lent in the pause
    /// and nothing held: the lowered budget stands as before.
    #[test]
    fn with_no_figures_of_the_card_nothing_is_lent() {
        let _serial = loan_title_of_statics(2000 * MIB, 2000 * MIB);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(None);
        let t = Locked::take();
        assert!(!t.lend(4 * MIB));
        assert_eq!(TEST_BUDGET.load(Relaxed), 2000 * MIB);
        assert_eq!(LOANS.load(Relaxed), 0);
        // Nor is the budget held under the lowered one.
        TEST_USED.store(1500 * MIB, Relaxed);
        t.settle();
        assert_eq!(TEST_BUDGET.load(Relaxed), 2000 * MIB);
    }

    /// A budget of three pages with one held by a CPU chunk, and room on
    /// the card for one more page. A GPU chunk of two pages fits the lowered
    /// budget (three pages), but in the pause the budget stands at the use
    /// and the room (two pages), and it is refused with nothing lent and the
    /// CPU's page kept. Once the pause is over the budget is the lowered one
    /// again, and in a pause with room for two pages the chunk goes in under
    /// the budget, with no loan.
    #[test]
    fn in_the_pause_a_hand_out_under_the_budget_is_held_to_the_cards_room() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let page = PAGE as u64;
        let _serial = loan_title_of_statics(0, 3 * page);
        // SAFETY: a new reservation, the test's own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0, "the test's arena was reserved");
        *state() = Some(State::new(base, 4));

        let mut cpu = map_of_kinds(&[page], &[]);
        // SAFETY: a map of the title's shape, the test's own for the call.
        assert!(unsafe { alloc_map(cpu.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), page);

        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(Some(page));
        let mut gpu = map_of_kinds(&[], &[2 * page]);
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(gpu.as_mut_ptr()) });
        assert_eq!(TEST_BUDGET.load(Relaxed), 2 * page, "the budget the title sees is the use and the room");
        assert_eq!(TEST_USED.load(Relaxed), page, "the CPU's page is kept");
        assert_eq!(LOANS.load(Relaxed), 0);

        T_PAUSE.store(0, Relaxed);
        Locked::take().settle();
        assert_eq!(TEST_BUDGET.load(Relaxed), 3 * page, "back to the lowered budget");
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(Some(2 * page));
        // SAFETY: as above.
        assert!(unsafe { alloc_map(gpu.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), 3 * page);
        assert_eq!(TEST_BUDGET.load(Relaxed), 3 * page);
        assert_eq!(LOANS.load(Relaxed), 0, "under the budget: no loan");

        // SAFETY: as above, each map handed out once.
        unsafe {
            free_map(gpu.as_mut_ptr());
            free_map(cpu.as_mut_ptr());
        }
        assert_eq!(TEST_USED.load(Relaxed), 0);
        *state() = None;
        // SAFETY: the test's reservation; nothing in it is handed out now.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    #[test]
    fn new_small_pages_leave_room_for_the_maps_blocks_and_need_a_whole_page() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let page = PAGE as u64;
        let _serial = loan_title_of_statics(0, 2 * page);
        // SAFETY: this test owns the reservation and all the maps below.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 8 * PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0);
        *state() = Some(State::new(base, 8));

        // The estimate shares one page between CPU and GPU slots. They
        // need separate pages, and the block is counted only on success.
        let mut mixed = map_of_kinds(&[page, 4096], &[4096]);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(Some(2 * page));
        // SAFETY: complete, writable maps from map_of_kinds.
        assert!(!unsafe { alloc_map(mixed.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), 0);
        assert_eq!(TEST_BUDGET.load(Relaxed), 2 * page);
        assert_eq!(LOANS.load(Relaxed), 0);
        assert!(state().as_ref().is_some_and(|s| s.blocks.is_empty() && s.small.is_empty() && s.counted == 0));

        // Start another pause with room for the actual third page.
        T_PAUSE.store(0, Relaxed);
        Locked::take().settle();
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(Some(3 * page));
        // SAFETY: as above.
        assert!(unsafe { alloc_map(mixed.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), 3 * page);
        assert_eq!(TEST_BUDGET.load(Relaxed), 3 * page);
        assert_eq!(LOANS.load(Relaxed), 1);
        // SAFETY: the successful map belongs to this test.
        unsafe { free_map(mixed.as_mut_ptr()) };
        T_PAUSE.store(0, Relaxed);
        Locked::take().settle();
        assert_eq!(TEST_BUDGET.load(Relaxed), 2 * page);

        // A non-page-aligned reservation leaves less than a whole second page.
        TEST_USED.store(page / 4, Relaxed);
        let mut split = map_of_kinds(&[4096], &[4096]);
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(split.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), page / 4);
        assert!(state().as_ref().is_some_and(|s| s.small.is_empty() && s.counted == 0));
        TEST_USED.store(0, Relaxed);
        // A 16-slot chunk and one block fit exactly, in either order.
        for sizes in [[61441, page], [page, 61441]] {
            let mut exact = map_of(&sizes);
            // SAFETY: this test owns both chunks and frees them once.
            unsafe {
                assert!(alloc_map(exact.as_mut_ptr()));
                assert_eq!(TEST_USED.load(Relaxed), 2 * page);
                free_map(exact.as_mut_ptr());
            }
            assert_eq!(TEST_USED.load(Relaxed), 0);
        }
        *state() = None;
        // SAFETY: no pages are still held in the test arena.
        assert_ne!(unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) }, 0);
    }

    /// The small pages' side of the same: in the pause with room for two
    /// more pages than the use (one, a CPU chunk's), a map of three chunks
    /// of 36 KiB passes its estimate (two pages, as if they shared them), but
    /// nine slots each do not share a page: the third needs a third new
    /// page, past the budget held at the use and the room. It is refused,
    /// nothing is lent, and the two pages already made go back with the map.
    #[test]
    fn in_the_pause_a_new_small_page_past_the_cards_room_is_refused_and_rolled_back() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let page = PAGE as u64;
        let _serial = loan_title_of_statics(0, 10 * page);
        // SAFETY: a new reservation, the test's own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 8 * PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0, "the test's arena was reserved");
        *state() = Some(State::new(base, 8));

        let mut cpu = map_of_kinds(&[page], &[]);
        // SAFETY: a map of the title's shape, the test's own for the call.
        assert!(unsafe { alloc_map(cpu.as_mut_ptr()) });
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(Some(2 * page));

        let mut small = map_of(&[36 << 10, 36 << 10, 36 << 10]);
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(small.as_mut_ptr()) });
        assert_eq!(TEST_BUDGET.load(Relaxed), 3 * page, "held at the use and the room");
        assert_eq!(TEST_USED.load(Relaxed), page, "the small pages went back with the map");
        assert_eq!(LOANS.load(Relaxed), 0);
        assert!(state().as_ref().is_some_and(|s| s.small.is_empty()));

        // SAFETY: as above.
        unsafe { free_map(cpu.as_mut_ptr()) };
        *state() = None;
        // SAFETY: the test's reservation; nothing in it is handed out now.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// A new look lowers the pause's ceiling under a budget a loan raised,
    /// and before any settle a hand-out that fits under the new ceiling asks
    /// for a loan. The budget is held to the ceiling first: the hand-out fits
    /// there with no loan, and the budget the title sees is the ceiling, not
    /// the budget lent before. A hand-out past a ceiling lowered again is
    /// refused, the budget held to it all the same.
    #[test]
    fn a_loan_is_decided_with_the_budget_held_to_a_ceiling_a_new_look_lowered() {
        let _serial = loan_title_of_statics(2000 * MIB, 2000 * MIB);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(Some(400 * MIB));
        assert!(Locked::take().lend(100 * MIB));
        assert_eq!(TEST_BUDGET.load(Relaxed), 2164 * MIB);
        assert_eq!(LOANS.load(Relaxed), 1);

        // The card's room falls to 100 MB: a ceiling of 2100 MB, under the
        // budget of 2164 MB, and a hand-out of 64 MB fits under both.
        crate::cardmem::set_room(Some(100 * MIB));
        assert!(Locked::take().lend(64 * MIB));
        assert_eq!(CEILING.load(Relaxed), 2100 * MIB);
        assert_eq!(TEST_BUDGET.load(Relaxed), 2100 * MIB, "held to the ceiling, not left at the budget lent");
        assert_eq!(LOANS.load(Relaxed), 1, "it fits under the ceiling: no loan");

        // Lower again, and a hand-out past it: refused, the budget held.
        crate::cardmem::set_room(Some(50 * MIB));
        assert!(!Locked::take().lend(64 * MIB));
        assert_eq!(CEILING.load(Relaxed), 2050 * MIB);
        assert_eq!(TEST_BUDGET.load(Relaxed), 2050 * MIB);
        assert_eq!(LOANS.load(Relaxed), 1);
    }

    /// The same end to end: a look that takes the card's room comes between
    /// a map's settle and its loan. The loan is decided by it, and the map,
    /// which does not fit, is refused with the budget held to its ceiling,
    /// not left over it for the title's own reservations until the next
    /// hand-out or release. The same where the pause itself begins between
    /// them.
    #[test]
    fn a_look_between_a_maps_settle_and_its_loan_holds_the_budget_it_leaves() {
        let _serial = loan_title_of_statics(1500 * MIB, 2000 * MIB);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        // A map of 600 MB: past the budget, and refused before the arena is
        // asked, so there is none.
        let mut map = map_of(&[600 * MIB]);
        at_next_lend(|| crate::cardmem::set_room(Some(0)));
        // SAFETY: a map of the title's shape, the test's own for the call.
        assert!(!unsafe { alloc_map(map.as_mut_ptr()) });
        assert!(!unarm_lend(), "the look came as the loan started");
        assert_eq!(CEILING.load(Relaxed), 1500 * MIB, "no room on the card: the use");
        assert_eq!(TEST_BUDGET.load(Relaxed), 1500 * MIB, "the budget the title sees is held to it");
        assert_eq!(TEST_USED.load(Relaxed), 1500 * MIB);
        assert_eq!(LOANS.load(Relaxed), 0);

        // The pause is over, and begins again between the settle and the
        // loan, with room on the card for 300 MB: the map is refused, and the
        // budget held to 1800 MB.
        T_PAUSE.store(0, Relaxed);
        crate::cardmem::set_room(Some(4096 * MIB));
        Locked::take().settle();
        assert_eq!(TEST_BUDGET.load(Relaxed), 2000 * MIB);
        at_next_lend(|| {
            T_PAUSE.store(STREAMING_PAUSE, Relaxed);
            crate::cardmem::set_room(Some(300 * MIB));
        });
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(map.as_mut_ptr()) });
        assert!(!unarm_lend(), "the pause began as the loan started");
        assert_eq!(CEILING.load(Relaxed), 1800 * MIB);
        assert_eq!(TEST_BUDGET.load(Relaxed), 1800 * MIB);
        assert_eq!(LOANS.load(Relaxed), 0);
    }

    /// A look that takes the card's room while a map's chunks are handed out.
    /// A map is one hand-out, admitted whole as it starts, so its blocks are
    /// not asked about again: it goes in, and the use stands past what the
    /// look left by the map's own size at most (here all of it: three blocks
    /// of two pages, lent for). The map's last settle takes the look: the
    /// budget is held at the use, and the next hand-out is refused.
    #[test]
    fn a_look_during_a_map_leaves_it_its_blocks_and_holds_the_next_hand_out() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let page = PAGE as u64;
        let _serial = loan_title_of_statics(0, 4 * page);
        // SAFETY: a new reservation, the test's own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 16 * PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0, "the test's arena was reserved");
        *state() = Some(State::new(base, 16));
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(Some(8 * page));

        // Six pages, past the budget of four: lent for, up to the ceiling of
        // eight; the look comes as the second block is handed out.
        let mut map = map_of(&[2 * page, 2 * page, 2 * page]);
        at_next_chunk(1, || crate::cardmem::set_room(Some(0)));
        // SAFETY: a map of the title's shape, the test's own for the call.
        assert!(unsafe { alloc_map(map.as_mut_ptr()) });
        assert!(!unarm_chunk(), "the look came as the second block was handed out");
        assert_eq!(LOANS.load(Relaxed), 1);
        assert_eq!(TEST_USED.load(Relaxed), 6 * page, "the map went in whole");
        assert_eq!(CEILING.load(Relaxed), 6 * page, "no room left by the look: the ceiling stands at the use");
        assert_eq!(TEST_BUDGET.load(Relaxed), 6 * page, "held at the use as the map ended");

        let mut next = map_of(&[page]);
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(next.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), 6 * page);
        assert_eq!(LOANS.load(Relaxed), 1);

        // SAFETY: as above.
        unsafe { free_map(map.as_mut_ptr()) };
        *state() = None;
        // SAFETY: the test's reservation; nothing in it is handed out now.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// The small pages' side of the same: a new small page that finds the
    /// budget reached asks again, against the ceiling as it is then. With
    /// room for a third page, a map of three chunks of 36 KiB (an estimate of
    /// two pages, three new pages in fact) goes in with a loan for its third
    /// page. In a new pause with the same room, a look that takes it all as
    /// the last chunk is handed out lowers the ceiling to the use: the third
    /// page is refused, and the map with it.
    #[test]
    fn a_new_small_page_after_a_look_during_a_map_asks_again_and_is_refused_past_it() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let page = PAGE as u64;
        let _serial = loan_title_of_statics(0, 2 * page);
        // SAFETY: a new reservation, the test's own.
        let base = unsafe { VirtualAlloc(std::ptr::null(), 8 * PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
        assert_ne!(base, 0, "the test's arena was reserved");
        *state() = Some(State::new(base, 8));
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(Some(3 * page));

        let mut map = map_of(&[36 << 10, 36 << 10, 36 << 10]);
        // SAFETY: a map of the title's shape, the test's own for the call.
        assert!(unsafe { alloc_map(map.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), 3 * page);
        assert_eq!(LOANS.load(Relaxed), 1, "lent for the third page");
        // SAFETY: as above.
        unsafe { free_map(map.as_mut_ptr()) };
        assert_eq!(TEST_USED.load(Relaxed), 0);

        T_PAUSE.store(0, Relaxed);
        Locked::take().settle();
        assert_eq!(TEST_BUDGET.load(Relaxed), 2 * page);
        T_PAUSE.store(STREAMING_PAUSE, Relaxed);
        crate::cardmem::set_room(Some(3 * page));
        at_next_chunk(2, || crate::cardmem::set_room(Some(0)));
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(map.as_mut_ptr()) });
        assert!(!unarm_chunk(), "the look came as the last chunk was handed out");
        assert_eq!(TEST_USED.load(Relaxed), 0, "the two pages made went back with the map");
        assert_eq!(LOANS.load(Relaxed), 1, "nothing lent for it");
        assert_eq!(CEILING.load(Relaxed), 2 * page, "the use as the third page asked, with no room");
        assert_eq!(TEST_BUDGET.load(Relaxed), 2 * page);
        assert!(state().as_ref().is_some_and(|s| s.small.is_empty()));

        *state() = None;
        // SAFETY: the test's reservation; nothing in it is handed out now.
        unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
    }

    /// A small generator for the walk below: xorshift64*, from a seed other
    /// than 0.
    struct Walk(u64);

    impl Walk {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }

        /// A chunk's size: one for slots, or one for a block of up to four
        /// pages.
        fn chunk(&mut self) -> u64 {
            let page = PAGE as u64;
            if self.below(2) == 0 { 1 + self.below(BIG - 1) } else { (1 + self.below(4)) * page - self.below(page / 2) }
        }
    }

    /// The pause and the card's room against whatever comes between: a walk
    /// of maps handed out and released, the title's own reservations from the
    /// pool and their release, looks at the card (with figures or none), and
    /// the pause held and let go, some of them as a loan starts, between a
    /// map's settle and its loan. After every hand-out and release:
    /// - in the pause, with figures, the budget the title sees stands at
    ///   most at the ceiling or the use, and the ceiling at most at the use
    ///   and the room of the last look (the most the pool held since that
    ///   look, any settle that read it saw no more), at most the title's own
    ///   budget; it never rises within a pause;
    /// - out of it, the budget is the lowered one, or steps back to it with
    ///   the use;
    /// - nothing is lent while the pause is not held, nor with no figures;
    /// - a budget a hand-out or a release lowers is never under the use;
    /// - the title's count is what the maps and its own reservations hold,
    ///   and a refused map leaves it, and the loans, as they were.
    #[test]
    fn the_budget_keeps_to_the_pause_and_the_cards_room_whatever_comes_between() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};
        let page = PAGE as u64;
        let up = |b: u64| b.saturating_add(0xFFFF) & !0xFFFF;
        let (start, lowered, own) = (1900 * MIB, 2000 * MIB, 3977 * MIB);
        // What the walks went through: loans, refused maps, budgets held
        // under the lowered one, budgets stepping back after a pause, and
        // looks and pauses that came as a loan started.
        let (mut lent, mut refused, mut held, mut stepping, mut between_looks, mut between_pauses) = (0, 0, 0, 0, 0, 0);
        for seed in [1u64, 2, 3, 1523, 2203, 2216, 0x5EED, 0xC0FFEE] {
            let _serial = loan_title_of_statics(start, lowered);
            // SAFETY: a new reservation, the test's own.
            let base = unsafe { VirtualAlloc(std::ptr::null(), 64 * PAGE, MEM_RESERVE, PAGE_READWRITE) } as usize;
            assert_ne!(base, 0, "the test's arena was reserved");
            *state() = Some(State::new(base, 64));
            let mut walk = Walk(seed);
            let mut maps: Vec<Vec<u8>> = Vec::new();
            // The title's own reservations: the use at the start is theirs.
            let mut reserved = start;
            // The room of the last look (`loan_title_of_statics`' at first), the
            // most the pool held since it, the pause's runs (a new one at
            // each change), and the ceiling last seen in a run.
            let mut room = Some(4096 * MIB);
            let mut held_since_look = start;
            let mut run = 0u64;
            let mut last = (u64::MAX, 0u64);
            for step in 0..3000 {
                let (used0, budget0, loans0) = (TEST_USED.load(Relaxed), TEST_BUDGET.load(Relaxed), LOANS.load(Relaxed));
                let paused0 = T_PAUSE.load(Relaxed) & STREAMING_PAUSE != 0;
                let room0 = room;
                // A hand-out or a release ran: the title's count is checked
                // against what is handed out, and the budget against the
                // pause. `between`: something came as one of its loans began.
                let (mut hooked, mut between) = (false, false);
                let mut ok = true;
                match walk.below(16) {
                    0..=5 => {
                        let virtuals: Vec<u64> = (0..walk.below(4)).map(|_| walk.chunk()).collect();
                        let mut physicals: Vec<u64> = (0..walk.below(4)).map(|_| walk.chunk()).collect();
                        if virtuals.is_empty() && physicals.is_empty() {
                            physicals.push(walk.chunk());
                        }
                        // A settle while it runs sees the use with at most
                        // a new small page for each of its small chunks.
                        let small = virtuals.iter().chain(&physicals).filter(|&&s| s < BIG).count() as u64;
                        let mut map = map_of_kinds(&virtuals, &physicals);
                        let (mut look, mut toggle) = (None, false);
                        if walk.below(3) == 0 {
                            if walk.below(2) == 0 {
                                look = Some(if walk.below(8) == 0 { None } else { Some(walk.below(700) * MIB) });
                            }
                            toggle = look.is_none() || walk.below(3) == 0;
                            at_next_lend(move || {
                                if let Some(r) = look {
                                    crate::cardmem::set_room(r);
                                }
                                if toggle {
                                    T_PAUSE.fetch_xor(STREAMING_PAUSE, Relaxed);
                                }
                            });
                            between = !unarm_lend_after(|| {
                                // SAFETY: a map of the title's shape, the test's own for the call.
                                ok = unsafe { alloc_map(map.as_mut_ptr()) };
                            });
                        } else {
                            // SAFETY: as above.
                            ok = unsafe { alloc_map(map.as_mut_ptr()) };
                        }
                        if between {
                            if let Some(r) = look {
                                room = r;
                                held_since_look = used0 + small * page;
                                between_looks += 1;
                            }
                            if toggle {
                                run += 1;
                                between_pauses += 1;
                            }
                        }
                        held_since_look = held_since_look.max(used0 + small * page);
                        if ok {
                            maps.push(map);
                        } else {
                            refused += 1;
                            let at = format!("seed {seed} step {step}: a refused map");
                            assert_eq!(TEST_USED.load(Relaxed), used0, "{at} gave back all it was handed");
                            assert_eq!(LOANS.load(Relaxed), loans0, "{at} gave back its loans");
                        }
                        hooked = true;
                    }
                    6..=8 => {
                        if !maps.is_empty() {
                            let mut map = maps.swap_remove(walk.below(maps.len() as u64) as usize);
                            // SAFETY: a map handed out above, once.
                            unsafe { free_map(map.as_mut_ptr()) };
                            hooked = true;
                        }
                    }
                    9 | 10 => {
                        // The title's own reservation, as `xmem_pool_reserve_q`
                        // makes it: refused past the budget.
                        let ask = (1 + walk.below(640)) * page;
                        let (u, b) = (TEST_USED.load(Relaxed), TEST_BUDGET.load(Relaxed));
                        if u + ask > b {
                            TEST_STARVED.store(1, Relaxed);
                        } else {
                            TEST_USED.store(u + ask, Relaxed);
                            reserved += ask;
                        }
                    }
                    11 => {
                        let back = walk.below(reserved.min(640 * page) / page + 1) * page;
                        TEST_USED.fetch_sub(back, Relaxed);
                        reserved -= back;
                    }
                    12 | 13 => {
                        room = if walk.below(8) == 0 { None } else { Some(walk.below(700) * MIB) };
                        crate::cardmem::set_room(room);
                        held_since_look = TEST_USED.load(Relaxed);
                    }
                    _ => {
                        T_PAUSE.fetch_xor(STREAMING_PAUSE, Relaxed);
                        if walk.below(4) == 0 {
                            // The other kind of pause, which lends nothing.
                            T_PAUSE.fetch_xor(1, Relaxed);
                        }
                        run += 1;
                    }
                }
                held_since_look = held_since_look.max(TEST_USED.load(Relaxed));
                if !hooked {
                    continue;
                }
                let (used, budget, ceiling, loans) =
                    (TEST_USED.load(Relaxed), TEST_BUDGET.load(Relaxed), CEILING.load(Relaxed), LOANS.load(Relaxed));
                let paused = T_PAUSE.load(Relaxed) & STREAMING_PAUSE != 0;
                let at = format!("seed {seed} step {step}: used {used:#x} budget {budget:#x} ceiling {ceiling:#x}");
                let counted = state().as_ref().map_or(0, |s| s.counted);
                assert_eq!(used, reserved + counted, "{at}: the title's count is what is held");
                assert!(budget <= own.max(up(used)), "{at}: past the title's own budget");
                if budget < budget0 {
                    assert!(budget >= up(used.min(used0)), "{at}: lowered under the use");
                }
                if loans > loans0 {
                    lent += 1;
                }
                if !between && !(paused0 && paused) {
                    assert_eq!(loans, loans0, "{at}: lent out of the pause");
                }
                if !between && room0.is_none() {
                    assert_eq!(loans, loans0, "{at}: lent with no figures");
                }
                if paused {
                    let Some(r) = room else { continue };
                    assert!(budget <= (ceiling & !0xFFFF).max(up(used)), "{at}: the budget over the ceiling");
                    let most = (own.min(held_since_look + r) & !0xFFFF).max(held_since_look);
                    assert!(ceiling != 0 && ceiling <= most, "{at}: the ceiling past the use and the room ({most:#x})");
                    if last.0 == run {
                        assert!(ceiling <= last.1, "{at}: the ceiling rose within a pause");
                    }
                    last = (run, ceiling);
                    held += u64::from(budget < lowered);
                } else {
                    assert_eq!(ceiling, 0, "{at}: a ceiling out of the pause");
                    assert!(budget == lowered || (budget > lowered && budget <= up(used)), "{at}: out of the pause");
                    stepping += u64::from(budget > lowered);
                }
            }
            for mut map in maps {
                // SAFETY: the maps handed out above, each once.
                unsafe { free_map(map.as_mut_ptr()) };
            }
            assert_eq!(TEST_USED.load(Relaxed), reserved, "seed {seed}: all the maps gave back what they held");
            assert!(state().as_ref().is_some_and(|s| s.counted == 0 && s.blocks.is_empty() && s.small.is_empty()));
            *state() = None;
            // SAFETY: the test's reservation; nothing in it is handed out now.
            unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
        }
        // The walks went through what they are for.
        for (n, what) in [
            (lent, "loans"),
            (refused, "refused maps"),
            (held, "budgets held under the lowered one"),
            (stepping, "budgets stepping back"),
            (between_looks, "looks between a settle and a loan"),
            (between_pauses, "pauses changed between a settle and a loan"),
        ] {
            assert!(n > 0, "no {what} in the walks");
        }
    }

    /// Runs `f`, then takes back what no loan in it ran ([`at_next_lend`]);
    /// whether there was any.
    fn unarm_lend_after(f: impl FnOnce()) -> bool {
        f();
        unarm_lend()
    }

    #[test]
    fn governor_effective_budget_enforces_auto_floor_and_fast_refuse_rechecks_every_256() {
        const MIB: u64 = 1 << 20;
        let budget = 3800 * MIB;

        // Zero excess leaves budget untouched.
        assert_eq!(effective_budget_for(budget, 0, true, None), budget);
        // Governor excess lowers budget smoothly, never below AUTO_FLOOR (2400 MiB).
        assert_eq!(effective_budget_for(budget, 400 * MIB, true, None), 3400 * MIB);
        assert_eq!(effective_budget_for(budget, 2000 * MIB, true, None), AUTO_FLOOR);
        // Never raises above a lower explicit ceiling.
        assert_eq!(effective_budget_for(2000 * MIB, 500 * MIB, true, None), 2000 * MIB);

        // Lock-free fast-path refusal:
        // Off when governor disabled, loan enabled, or in STREAMING_PAUSE.
        assert!(!should_refuse_unlocked(false, false, false, 3500 * MIB, budget, 100 * MIB, 400 * MIB, true, None, 1));
        assert!(!should_refuse_unlocked(true, true, false, 3500 * MIB, budget, 100 * MIB, 400 * MIB, true, None, 1));
        assert!(!should_refuse_unlocked(true, false, true, 3500 * MIB, budget, 100 * MIB, 400 * MIB, true, None, 1));
        // Over cap with streak 1..=255 -> fast-refuse without lock.
        assert!(should_refuse_unlocked(true, false, false, 3350 * MIB, budget, 100 * MIB, 400 * MIB, true, None, 1));
        assert!(should_refuse_unlocked(true, false, false, 3350 * MIB, budget, 100 * MIB, 400 * MIB, true, None, 255));
        // Every 256th refusal falls back to the locked path to refresh counters.
        assert!(!should_refuse_unlocked(true, false, false, 3350 * MIB, budget, 100 * MIB, 400 * MIB, true, None, 256));
        assert!(should_refuse_unlocked(true, false, false, 3350 * MIB, budget, 100 * MIB, 400 * MIB, true, None, 257));
        // Fits under cap -> must not refuse.
        assert!(!should_refuse_unlocked(true, false, false, 3200 * MIB, budget, 100 * MIB, 400 * MIB, true, None, 1));
    }

    fn free_map_of(virtuals: &[(usize, u64)]) -> Vec<u8> {
        let mut map = vec![0u8; 16 + 24 * virtuals.len()];
        map[0] = virtuals.len() as u8;
        map[1] = 0;
        for (i, &(dest, size)) in virtuals.iter().enumerate() {
            map[16 + 24 * i + 8..16 + 24 * i + 16].copy_from_slice(&(dest as u64).to_le_bytes());
            map[16 + 24 * i + 16..16 + 24 * i + 24].copy_from_slice(&size.to_le_bytes());
        }
        map
    }

    #[test]
    fn rounding_orders_and_slots_do_not_wrap_on_extreme_sizes() {
        assert_eq!(round64k_checked(0), Some(0));
        assert_eq!(round64k_checked(1), Some(PAGE as u64));
        assert_eq!(round64k_checked(PAGE as u64), Some(PAGE as u64));
        assert_eq!(round64k_checked(PAGE as u64 + 1), Some(2 * PAGE as u64));
        assert_eq!(round64k_checked(u64::MAX - 0xFFFF), Some(u64::MAX - 0xFFFF));
        assert_eq!(round64k_checked(u64::MAX - 0xFFFE), None);
        assert_eq!(round64k_checked(u64::MAX), None);

        assert_eq!(round64k(0), 0);
        assert_eq!(round64k(u64::MAX - 0xFFFE), u64::MAX & !0xFFFF);
        assert_eq!(round64k(u64::MAX), u64::MAX & !0xFFFF);

        assert_eq!(order_for(0), 0);
        assert_eq!(order_for(1), 0);
        assert_eq!(order_for(PAGE as u64), 0);
        assert_eq!(order_for(PAGE as u64 + 1), 1);
        assert_eq!(order_for((PAGE as u64) << MAX_ORDER), MAX_ORDER);
        assert_eq!(order_for(((PAGE as u64) << MAX_ORDER) + 1), MAX_ORDER + 1);
        assert_eq!(order_for(u64::MAX), MAX_ORDER + 1);

        assert_eq!(slots_for(0), 1);
        assert_eq!(slots_for(SLOT as u64), 1);
        assert_eq!(slots_for(SLOT as u64 + 1), 2);
        assert_eq!(slots_for(61441), 16);
        assert_eq!(slots_for(u64::MAX), 16);
    }

    #[test]
    fn buddy_and_state_reject_invalid_orders_and_zero_byte_blocks() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut buddy = Buddy::new(8);
        assert_eq!(buddy.take(MAX_ORDER + 1), None);
        buddy.give(0, MAX_ORDER + 1);
        assert_eq!(buddy.take(0), Some(0));

        let mut st = State::new(0x1_0000, 8);
        assert_eq!(st.block_or_drain(0, Kind::Cpu, false), Err(Refusal::Room));
        assert_eq!(st.block_or_drain(u64::MAX, Kind::Cpu, false), Err(Refusal::Room));
        assert_eq!(st.block_or_drain(((PAGE as u64) << MAX_ORDER) + 1, Kind::Cpu, false), Err(Refusal::Room));
        assert!(st.blocks.is_empty());
        assert_eq!(st.buddy.take(3), Some(0));
    }

    #[test]
    fn small_page_budget_gate_refuses_partial_headroom_and_saturates_counts() {
        struct ResetLowered;
        impl Drop for ResetLowered {
            fn drop(&mut self) {
                LOWERED.store(0, Relaxed);
                FORCE_STREAM_BUDGET_LOAN.set(None);
            }
        }

        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let breaches_before = BREACHES.load(Relaxed);
        let _arena = TestArena::open(4, 2 * PAGE as u64);
        let _reset_lowered = ResetLowered;
        reset_refusal_spin();

        let mut small_a = single_virtual_map(SLOT as u64);
        let mut gpu_small = single_physical_map(SLOT as u64);

        // SAFETY: valid single-chunk maps for the duration of each call.
        assert!(unsafe { alloc_map(small_a.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), PAGE as u64);

        // At budget minus 32 KiB, `State::slots_or_drain` reuses an existing small page
        // without changing `used`, while allocating a new small page is refused.
        let near_cap = 2 * PAGE as u64 - PAGE as u64 / 2;
        TEST_USED.store(near_cap, Relaxed);
        let mut reap = crate::texevents::UnmapReap::default();
        {
            let t = Locked::take();
            let mut g = state();
            let st = g.as_mut().expect("test arena open");
            let reused = st
                .slots_or_drain(&t, 1, false, 0, 0, false, false)
                .ok()
                .expect("existing CPU small page should be reused");
            assert_eq!(TEST_USED.load(Relaxed), near_cap);
            assert_eq!(st.slots_or_drain(&t, 1, true, 0, 0, false, false), Err(Refusal::Budget));
            assert_eq!(TEST_USED.load(Relaxed), near_cap);
            st.unslot(&t, reused, 1, "test slot reuse cleanup", &mut reap);
            assert_eq!(TEST_USED.load(Relaxed), near_cap);
        }
        reap.reap();
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(gpu_small.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), near_cap);

        // Above budget must also refuse a new small page.
        TEST_USED.store(3 * PAGE as u64, Relaxed);
        // SAFETY: as above.
        assert!(!unsafe { alloc_map(gpu_small.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), 3 * PAGE as u64);

        // Positive control: exact 64 KiB remaining admits the new small page.
        TEST_USED.store(PAGE as u64, Relaxed);
        // SAFETY: as above.
        assert!(unsafe { alloc_map(gpu_small.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), 2 * PAGE as u64);

        // Emptying a small page or freeing a block below 64 KiB saturates `used` at 0.
        TEST_USED.store(PAGE as u64 / 2, Relaxed);
        // SAFETY: `small_a` holds a live slot in the CPU small page.
        unsafe { free_map(small_a.as_mut_ptr()) };
        assert_eq!(TEST_USED.load(Relaxed), 0);
        // SAFETY: `gpu_small` is live.
        unsafe { free_map(gpu_small.as_mut_ptr()) };
        assert_eq!(TEST_USED.load(Relaxed), 0);

        let mut block = single_virtual_map(PAGE as u64);
        // SAFETY: valid 1-page block map.
        assert!(unsafe { alloc_map(block.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), PAGE as u64);
        TEST_USED.store(PAGE as u64 / 2, Relaxed);
        // SAFETY: `block` is live.
        unsafe { free_map(block.as_mut_ptr()) };
        assert_eq!(TEST_USED.load(Relaxed), 0);

        // Near u64::MAX, `State::slots_or_drain` refuses instead of overflowing `used + PAGE`
        // in both unlowered and lowered+loan modes.
        TEST_BUDGET.store(u64::MAX, Relaxed);
        TEST_USED.store(u64::MAX - PAGE as u64 / 2, Relaxed);
        {
            let t = Locked::take();
            let mut g = state();
            let st = g.as_mut().expect("test arena open");
            assert_eq!(st.slots_or_drain(&t, 1, true, 0, 0, false, false), Err(Refusal::Budget));
            assert_eq!(TEST_USED.load(Relaxed), u64::MAX - PAGE as u64 / 2);
            FORCE_STREAM_BUDGET_LOAN.set(Some(true));
            LOWERED.store(u64::MAX, Relaxed);
            assert_eq!(st.slots_or_drain(&t, 1, true, 0, 0, false, false), Err(Refusal::Budget));
            assert_eq!(TEST_USED.load(Relaxed), u64::MAX - PAGE as u64 / 2);
        }

        reset_refusal_spin();
        assert_eq!(BREACHES.load(Relaxed), breaches_before);
    }

    #[test]
    fn unlowered_small_page_budget_counts_uncommitted_blocks() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let breaches_before = BREACHES.load(Relaxed);
        let _arena = TestArena::open(4, 2 * PAGE as u64);
        reset_refusal_spin();

        // The estimate is exactly 128 KiB: one 64 KiB block and two small
        // chunks whose slots round to one page. In reality CPU and GPU small
        // chunks need separate pages, so the second page must be refused.
        let mut map = map_of_kinds(&[PAGE as u64, SLOT as u64], &[SLOT as u64]);
        // SAFETY: map is live for the duration of the call.
        assert!(!unsafe { alloc_map(map.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), 0, "the partial map is rolled back");
        assert_eq!(TEST_BUDGET.load(Relaxed), 2 * PAGE as u64, "unlowered budget is not lent");
        assert_eq!(TEST_STARVED.load(Relaxed), 0, "an unlowered budget is not starved");

        // Positive control: the same mixed map must succeed when the budget
        // covers its actual charge (one block plus separate CPU and GPU pages).
        drop(_arena);
        let _arena = TestArena::open(4, 3 * PAGE as u64);
        reset_refusal_spin();
        let mut fitting_map = map_of_kinds(&[PAGE as u64, SLOT as u64], &[SLOT as u64]);
        // SAFETY: fitting_map is live for the duration of the call.
        assert!(unsafe { alloc_map(fitting_map.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), (3 * PAGE) as u64);
        assert_eq!(TEST_BUDGET.load(Relaxed), 3 * PAGE as u64, "unlowered budget is not lent");
        // SAFETY: fitting_map was successfully allocated above.
        unsafe { free_map(fitting_map.as_mut_ptr()) };
        assert_eq!(
            TEST_USED.load(Relaxed),
            0,
            "freeing the positive control returns all charged pages"
        );
        assert_eq!(BREACHES.load(Relaxed), breaches_before);
    }

    #[test]
    fn alloc_map_rejects_overflowing_chunk_estimates_without_wrapping() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let breaches_before = BREACHES.load(Relaxed);
        let _arena = TestArena::open(4, 2 * PAGE as u64);
        reset_refusal_spin();

        let mut max_chunk = single_virtual_map(u64::MAX);
        // SAFETY: valid 1-chunk map with overflowing size.
        assert!(!unsafe { alloc_map(max_chunk.as_mut_ptr()) });
        assert_eq!(BREACHES.load(Relaxed), breaches_before + 1);
        assert_eq!(TEST_STARVED.load(Relaxed), 0);

        let mut sum_overflow = map_of(&[0x8000_0000_0001_0000, 0x8000_0000_0000_0000]);
        // SAFETY: valid 2-chunk map whose block sum overflows u64.
        assert!(!unsafe { alloc_map(sum_overflow.as_mut_ptr()) });
        assert_eq!(BREACHES.load(Relaxed), breaches_before + 2);
        assert_eq!(TEST_STARVED.load(Relaxed), 0);

        let mut total_overflow = map_of(&[0xFFFF_FFFF_FFFF_0000, SLOT as u64]);
        // SAFETY: valid 2-chunk map whose block + small total overflows u64.
        assert!(!unsafe { alloc_map(total_overflow.as_mut_ptr()) });
        assert_eq!(BREACHES.load(Relaxed), breaches_before + 3);
        assert_eq!(TEST_STARVED.load(Relaxed), 0);

        // When `used + total` overflows u64, the budget check refuses and marks starved
        // instead of wrapping below `budget`.
        TEST_USED.store(PAGE as u64, Relaxed);
        TEST_BUDGET.store(2 * PAGE as u64, Relaxed);
        let mut huge_chunk = single_virtual_map(0xFFFF_FFFF_FFFF_0000);
        // SAFETY: valid 1-chunk map.
        assert!(!unsafe { alloc_map(huge_chunk.as_mut_ptr()) });
        assert_eq!(BREACHES.load(Relaxed), breaches_before + 3);
        assert_eq!(TEST_STARVED.load(Relaxed), 1);

        // Positive control: a valid map succeeds once headroom exists.
        TEST_USED.store(0, Relaxed);
        TEST_STARVED.store(0, Relaxed);
        let mut ok_map = single_virtual_map(PAGE as u64);
        // SAFETY: valid 1-page map.
        assert!(unsafe { alloc_map(ok_map.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), PAGE as u64);
        // SAFETY: `ok_map` is live.
        unsafe { free_map(ok_map.as_mut_ptr()) };
        assert_eq!(TEST_USED.load(Relaxed), 0);
        reset_refusal_spin();
    }

    #[test]
    fn free_map_and_page_of_reject_overflowing_sizes_and_high_addresses() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let breaches_before = BREACHES.load(Relaxed);
        let _arena = TestArena::open(4, 4 * PAGE as u64);

        let mut map_block = single_virtual_map(PAGE as u64);
        let mut map_small = single_virtual_map(SLOT as u64);
        // SAFETY: valid 1-chunk maps.
        assert!(unsafe { alloc_map(map_block.as_mut_ptr()) });
        // SAFETY: as above.
        assert!(unsafe { alloc_map(map_small.as_mut_ptr()) });
        assert_eq!(TEST_USED.load(Relaxed), 2 * PAGE as u64);

        let block_addr = map_dest(&map_block);
        let small_addr = map_dest(&map_small);

        let mut bad_size = free_map_of(&[(block_addr, u64::MAX)]);
        // SAFETY: valid map buffer for testing rejected free.
        unsafe { free_map(bad_size.as_mut_ptr()) };
        assert_eq!(BREACHES.load(Relaxed), breaches_before + 1);
        assert_eq!(TEST_USED.load(Relaxed), 2 * PAGE as u64);
        assert_eq!(state().as_ref().expect("arena open").blocks.len(), 1);

        let high_addr = small_addr.checked_add(1usize << 48).expect("64-bit address fits +2^48");
        assert_eq!(state().as_ref().expect("arena open").page_of(high_addr), None);
        let mut bad_addr = free_map_of(&[(high_addr, SLOT as u64)]);
        // SAFETY: valid map buffer for testing rejected high-address free.
        unsafe { free_map(bad_addr.as_mut_ptr()) };
        assert_eq!(BREACHES.load(Relaxed), breaches_before + 2);
        assert_eq!(TEST_USED.load(Relaxed), 2 * PAGE as u64);
        assert_eq!(state().as_ref().expect("arena open").small.len(), 1);

        // Positive control: the live allocations free cleanly.
        // SAFETY: both maps are still live.
        unsafe {
            free_map(map_block.as_mut_ptr());
            free_map(map_small.as_mut_ptr());
        }
        assert_eq!(TEST_USED.load(Relaxed), 0);
        assert_eq!(BREACHES.load(Relaxed), breaches_before + 2);
        assert!(state().as_ref().is_some_and(|s| s.blocks.is_empty() && s.small.is_empty()));
    }

    #[test]
    fn trim_rejects_overflowing_sizes_addresses_and_oversized_kept() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let breaches_before = BREACHES.load(Relaxed);
        let _arena = TestArena::open(4, 4 * PAGE as u64);

        let mut block_a = single_virtual_map(PAGE as u64);
        let mut block_b = single_virtual_map(PAGE as u64);
        // SAFETY: valid 1-page block maps.
        assert!(unsafe { alloc_map(block_a.as_mut_ptr()) });
        // SAFETY: as above.
        assert!(unsafe { alloc_map(block_b.as_mut_ptr()) });
        let addr_a = map_dest(&block_a);

        let mut reap = crate::texevents::UnmapReap::default();
        {
            let t = Locked::take();
            let mut g = state();
            let st = g.as_mut().expect("arena open");

            trim(st, &t, addr_a, u64::MAX, 1, &mut reap);
            assert_eq!(BREACHES.load(Relaxed), breaches_before + 1);
            assert_eq!(st.blocks.len(), 2);
            assert!(st.small.is_empty());

            trim(st, &t, addr_a, PAGE as u64, 17, &mut reap);
            assert_eq!(BREACHES.load(Relaxed), breaches_before + 2);
            assert_eq!(st.blocks.len(), 2);
            assert!(st.small.is_empty());

            trim(st, &t, usize::MAX - 100, (2 * SLOT) as u64, 1, &mut reap);
            assert_eq!(BREACHES.load(Relaxed), breaches_before + 4);
            assert_eq!(st.blocks.len(), 2);
            assert!(st.small.is_empty());

            // Positive control: valid 8-slot trim converts `block_a` to a small page.
            trim(st, &t, addr_a, PAGE as u64, 8, &mut reap);
            assert_eq!(BREACHES.load(Relaxed), breaches_before + 4);
            assert_eq!(st.blocks.len(), 1);
            assert_eq!(st.small.len(), 1);
            st.unslot(&t, addr_a, 8, "test cleanup", &mut reap);
        }
        reap.reap();

        // SAFETY: `block_b` is live.
        unsafe { free_map(block_b.as_mut_ptr()) };
        assert_eq!(TEST_USED.load(Relaxed), 0);
        assert_eq!(BREACHES.load(Relaxed), breaches_before + 4);
    }

    #[test]
    fn open_and_arena_queries_reject_invalid_and_overflowing_ranges() {
        use windows_sys::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, VirtualAlloc, VirtualFree};

        struct ArenaGuard(Option<usize>);
        impl Drop for ArenaGuard {
            fn drop(&mut self) {
                clear_arena();
                if let Some(base) = self.0.take() {
                    // SAFETY: `base` was reserved with `VirtualAlloc(..., MEM_RESERVE, ...)`.
                    let ok = unsafe { VirtualFree(base as *mut _, 0, MEM_RELEASE) };
                    assert_ne!(ok, 0, "VirtualFree release failed");
                }
            }
        }

        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut guard = ArenaGuard(None);
        ASKED.store(0, Relaxed);

        assert_eq!(arena_pages(0), None);
        assert_eq!(arena_pages(PAGE - 1), None);
        assert_eq!(arena_pages(PAGE), Some(1));
        assert_eq!(arena_pages(PAGE + 4096), Some(1));
        let too_many_pages = (u64::from(u32::MAX) + 1) * PAGE as u64;
        if let Ok(len) = usize::try_from(too_many_pages) {
            assert_eq!(arena_pages(len), None);
        }

        open(0x10_0000, 0);
        assert!(!meets_window(0x10_0000, 1));
        assert!(!in_arena(0x10_0000, 1));
        assert!(state().is_none());

        open(0x10_0000, PAGE - 1);
        assert!(!meets_window(0x10_0000, 1));
        assert!(!in_arena(0x10_0000, 1));
        assert!(state().is_none());

        let high = usize::MAX - PAGE + 1;
        open(high, 2 * PAGE);
        assert!(!meets_window(high as u64, 1));
        assert!(!in_arena(high, 1));
        assert!(state().is_none());

        // Guarded against overflowing `ARENA` / `RESERVED` bounds if ever populated.
        ARENA[0].store(high, Relaxed);
        ARENA[1].store(2 * PAGE, Ordering::Release);
        RESERVED.store(2 * PAGE, Ordering::Release);
        assert!(!meets_window((usize::MAX - 10) as u64, 1));
        assert!(!in_arena(usize::MAX - 10, 1));
        clear_arena();

        // Positive control: a valid non-page-multiple reservation exposes whole pages in
        // `in_arena` and full reservation in `meets_window`.
        let len = 2 * PAGE + 4096;
        // SAFETY: reserves `len` bytes of unbacked address space for this test.
        let ptr = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE, PAGE_NOACCESS) };
        assert!(!ptr.is_null(), "VirtualAlloc reserve failed");
        let base = ptr as usize;
        guard.0 = Some(base);
        open(base, len);
        assert!(in_arena(base, 2 * PAGE));
        assert!(!in_arena(base, len));
        assert!(meets_window(base as u64 + 2 * PAGE as u64, 4096));
    }

    #[test]
    fn small_card_stream_guard_preserves_small_categories_without_changing_off_path() {
        const MIB: u64 = 1 << 20;
        const KIB64: u64 = 64 << 10;
        let own_pool = 3991 * MIB;
        let asked = 2500 * MIB;

        // Default-off path keeps exact proportional scaling for every category.
        for own_cat in [1249 * MIB, 16 * MIB, 8 * MIB, 1 * MIB, 0] {
            let expected =
                ((u128::from(own_cat) * u128::from(asked) / u128::from(own_pool)) as u64) & !0xFFFF;
            assert_eq!(scale_category_budget_for(own_cat, asked, own_pool, false), expected);
        }
        assert!(scale_category_budget_for(16 * MIB, asked, own_pool, false) < 16 * MIB);
        assert!(scale_category_budget_for(1 * MIB, asked, own_pool, false) < 1 * MIB);

        // Opt-in guard keeps <= 16 MiB categories unshrunk when asked >= 1024 MiB,
        // while still scaling larger categories (including 16 MiB + 64 KiB) proportionally.
        assert_eq!(scale_category_budget_for(16 * MIB, asked, own_pool, true), 16 * MIB);
        assert_eq!(scale_category_budget_for(16 * MIB - 1, asked, own_pool, true), 16 * MIB - KIB64);
        assert_eq!(scale_category_budget_for(8 * MIB, asked, own_pool, true), 8 * MIB);
        assert_eq!(scale_category_budget_for(1 * MIB, asked, own_pool, true), 1 * MIB);
        assert_eq!(scale_category_budget_for(0, asked, own_pool, true), 0);
        let just_over = scale_category_budget_for(16 * MIB + KIB64, asked, own_pool, true);
        assert_eq!(just_over, scale_category_budget_for(16 * MIB + KIB64, asked, own_pool, false));
        assert!(just_over < 16 * MIB + KIB64);
        let large = scale_category_budget_for(1249 * MIB, asked, own_pool, true);
        assert_eq!(large, scale_category_budget_for(1249 * MIB, asked, own_pool, false));
        assert!(large < 1249 * MIB && large > 700 * MIB);

        // Exact 1024 MiB threshold preserves small categories; below it they scale down
        // so a tiny pool is not exceeded.
        assert_eq!(scale_category_budget_for(16 * MIB, 1024 * MIB, own_pool, true), 16 * MIB);
        assert!(scale_category_budget_for(16 * MIB, 1024 * MIB - KIB64, own_pool, true) < 16 * MIB);
        assert!(scale_category_budget_for(16 * MIB, 768 * MIB, own_pool, true) < 16 * MIB);
        assert_eq!(scale_category_budget_for(16 * MIB, asked, 0, true), 0);
    }

    struct HeadroomGuard;
    impl Drop for HeadroomGuard {
        fn drop(&mut self) {
            TEST_HEADROOM.store(TEST_HEADROOM_LIVE, Relaxed);
        }
    }

    fn with_headroom(bytes: Option<u64>) -> HeadroomGuard {
        TEST_HEADROOM.store(bytes.unwrap_or(TEST_HEADROOM_NONE), Relaxed);
        HeadroomGuard
    }

    struct WarmPoolGuard(Option<bool>);
    impl Drop for WarmPoolGuard {
        fn drop(&mut self) {
            FORCE_WARM_POOL.set(self.0);
        }
    }

    fn with_warm_pool(on: bool) -> WarmPoolGuard {
        let prev = FORCE_WARM_POOL.replace(Some(on));
        WarmPoolGuard(prev)
    }

    #[test]
    fn warm_pool_default_follows_installed_ram() {
        assert!(!warm_pool_default_for_ram(None));
        assert!(!warm_pool_default_for_ram(Some(0)));
        assert!(!warm_pool_default_for_ram(Some(8 << 30)));
        assert!(!warm_pool_default_for_ram(Some((16 << 30) - (200 << 20))));
        assert!(!warm_pool_default_for_ram(Some(16 << 30)));
        assert!(warm_pool_default_for_ram(Some((24 << 30) - (300 << 20))));
        assert!(warm_pool_default_for_ram(Some(32 << 30)));
        assert!(warm_pool_default_for_ram(Some(64 << 30)));
    }

    #[test]
    fn the_small_warm_pool_is_for_small_pcs_that_ask_for_it() {
        let gib = |n: u64| Some(n << 30);
        assert_eq!(warm_pool_unset(gib(16), false), (false, false), "as before");
        assert_eq!(warm_pool_unset(gib(16), true), (true, true));
        assert_eq!(warm_pool_unset(gib(32), true), (true, false), "the pool of its own there");
        assert_eq!(warm_pool_unset(gib(32), false), (true, false));
        assert_eq!(warm_pool_unset(None, true), (false, false), "size not known");

        assert_eq!(small_warm_cap(gib(8)), 128 << 20);
        assert_eq!(small_warm_cap(gib(2)), 128 << 20);
        assert_eq!(small_warm_cap(Some((2 << 30) - 1)), 64 << 20);
        assert_eq!(small_warm_cap(gib(1)), 64 << 20);
        assert_eq!(small_warm_cap(Some((1 << 30) - 1)), 0);
        assert_eq!(small_warm_cap(None), 0);
    }

    #[test]
    fn parse_pager_warm_pool_unset_is_none_and_accepts_bool_words() {
        assert_eq!(parse_pager_warm_pool(None), Ok(None));
        assert_eq!(parse_pager_warm_pool(Some("")), Ok(None));
        assert_eq!(parse_pager_warm_pool(Some("   ")), Ok(None));
        for off in ["0", " 0 ", "off", "OFF", "false", "False", "no", " NO "] {
            assert_eq!(parse_pager_warm_pool(Some(off)), Ok(Some(false)), "{off:?}");
        }
        for on in ["1", " 1 ", "on", "ON", "true", "True", "yes", " YES "] {
            assert_eq!(parse_pager_warm_pool(Some(on)), Ok(Some(true)), "{on:?}");
        }
        for bad in ["2", "maybe", "warm"] {
            assert!(parse_pager_warm_pool(Some(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn default_off_warm_pool_retains_zero_warm_bytes() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _headroom = with_headroom(Some(8 << 30));
        let _arena = TestArena::open(8, 16 * PAGE as u64);
        let _warm = with_warm_pool(false);
        let committed0 = COMMITTED.load(Relaxed);

        let mut map = map_of(&[2 * PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(map.as_mut_ptr()) });
        // SAFETY: live map.
        unsafe { free_map(map.as_mut_ptr()) };
        assert_eq!(state().as_ref().expect("open").warm.bytes(), 0);
        // When the warm pool is off, the default path may hand decommit to the
        // async paging worker (`XIAOHU_ASYNC_PAGING` defaults on); drain it
        // before asserting committed bytes returned to baseline.
        drain_decommits();
        assert_eq!(COMMITTED.load(Relaxed), committed0);
    }

    #[test]
    fn warm_cap_scales_with_system_commit_headroom() {
        assert_eq!(warm_cap_for_headroom(None), WARM_CAP_NORMAL);
        assert_eq!(warm_cap_for_headroom(Some(16 << 30)), WARM_CAP_NORMAL);
        assert_eq!(warm_cap_for_headroom(Some(HEADROOM_LOW)), WARM_CAP_NORMAL);
        assert_eq!(warm_cap_for_headroom(Some(HEADROOM_LOW - 1)), WARM_CAP_LOW);
        assert_eq!(warm_cap_for_headroom(Some(HEADROOM_TIGHT)), WARM_CAP_LOW);
        assert_eq!(warm_cap_for_headroom(Some(HEADROOM_TIGHT - 1)), WARM_CAP_TIGHT);
        assert_eq!(warm_cap_for_headroom(Some(HEADROOM_CRITICAL)), WARM_CAP_TIGHT);
        assert_eq!(warm_cap_for_headroom(Some(HEADROOM_CRITICAL - 1)), WARM_CAP_CRITICAL);
        assert_eq!(warm_cap_for_headroom(Some(0)), WARM_CAP_CRITICAL);
    }

    #[test]
    fn tight_headroom_retains_warm_floor_and_avoids_decommit_churn() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _headroom = with_headroom(Some(HEADROOM_TIGHT - 1));
        let _arena = TestArena::open(8, 16 * PAGE as u64);
        let _warm = with_warm_pool(true);
        let committed0 = COMMITTED.load(Relaxed);

        // Between 1.5 GiB and 3 GiB live headroom, freeing a small block keeps it warm (64 MiB floor).
        let mut map = map_of(&[2 * PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(map.as_mut_ptr()) });
        let first_addr = u64::from_le_bytes(map[24..32].try_into().unwrap()) as usize;
        let decommits0 = FRAME[DECOMMITS].load(Relaxed);
        // SAFETY: live map.
        unsafe { free_map(map.as_mut_ptr()) };
        assert_eq!(FRAME[DECOMMITS].load(Relaxed), decommits0);
        assert_eq!(state().as_ref().expect("open").warm.bytes(), 2 * PAGE as u64);
        assert_eq!(COMMITTED.load(Relaxed), committed0 + 2 * PAGE as u64);

        // Next allocation of the same shape reuses the warm block with zero VirtualAlloc commit.
        let hits0 = FRAME[WARM_HITS].load(Relaxed);
        let commits0 = FRAME[COMMITS].load(Relaxed);
        let mut reuse = map_of(&[2 * PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(reuse.as_mut_ptr()) });
        assert_eq!(u64::from_le_bytes(reuse[24..32].try_into().unwrap()) as usize, first_addr);
        assert_eq!(FRAME[WARM_HITS].load(Relaxed), hits0 + 1);
        assert_eq!(FRAME[COMMITS].load(Relaxed), commits0);

        // Dropping below 1.5 GiB critical headroom drains to 0 and decommits on free.
        TEST_HEADROOM.store(HEADROOM_CRITICAL - 1, Relaxed);
        // SAFETY: live map.
        unsafe { free_map(reuse.as_mut_ptr()) };
        assert_eq!(FRAME[DECOMMITS].load(Relaxed), decommits0 + 1);
        assert_eq!(state().as_ref().expect("open").warm.bytes(), 0);
        assert_eq!(COMMITTED.load(Relaxed), committed0);
    }

    #[test]
    fn warm_pool_reuses_lifo_within_order_and_evicts_oldest_globally() {
        let mut pool = WarmPool::new();
        assert!(pool.is_empty());
        pool.push(1, 0, 1);
        pool.push(2, 1, 2);
        pool.push(5, 0, 1);
        assert_eq!(pool.bytes(), 4 * PAGE as u64);

        // LIFO within order 0 pops page 5 before page 1.
        assert_eq!(pool.pop_for(0, 1), Some((5, 1)));
        assert_eq!(pool.bytes(), 3 * PAGE as u64);

        // New push at order 2 gets seq 3; global oldest is order 0 (page 1), then order 1 (page 2).
        pool.push(8, 2, 4);
        assert_eq!(pool.bytes(), 7 * PAGE as u64);
        let mut pending = Vec::new();
        assert!(pool.evict_oldest(&mut pending));
        assert!(pool.evict_oldest(&mut pending));
        assert_eq!(
            pending.iter().map(|p| (p.page, p.order, p.committed)).collect::<Vec<_>>(),
            vec![(1, Some(0), 1), (2, Some(1), 2)]
        );
        assert_eq!(pool.bytes(), 4 * PAGE as u64);

        pool.evict_over(0, &mut pending);
        assert!(pool.is_empty());
        assert_eq!(pool.bytes(), 0);
        assert_eq!(pending.len(), 3);
    }

    #[test]
    fn warm_pool_exact_match_and_eviction_are_o1_with_mixed_committed_sizes() {
        let mut guards = WarmPool::new();
        assert!(!guards.push(0, MAX_ORDER + 1, 1));
        assert!(!guards.push(0, 2, 0));
        assert!(!guards.push(0, 2, 5));
        guards.assert_invariants();

        // Order 0 always has committed == 1 and never populates `by_exact`.
        let mut order0 = WarmPool::new();
        for p in 0..32u32 {
            assert!(order0.push(p, 0, 1));
        }
        assert!(order0.by_exact.is_empty());
        assert_eq!(order0.pop_for(0, 1), Some((31, 1)));
        assert!(order0.by_exact.is_empty());
        order0.assert_invariants();

        // Exact LIFO reuse when newest entry differs, fallback LIFO on miss, and global eviction.
        let mut exact = WarmPool::new();
        assert!(exact.push(100, 3, 5));
        assert!(exact.push(101, 0, 1));
        assert!(exact.push(102, 3, 5));
        assert!(exact.push(103, 1, 2));
        assert!(exact.push(104, 3, 8));
        exact.assert_invariants();

        assert_eq!(exact.pop_for(3, 5), Some((102, 5)));
        exact.assert_invariants();
        assert_eq!(exact.pop_for(3, 5), Some((100, 5)));
        exact.assert_invariants();

        assert!(exact.push(105, 3, 7));
        assert_eq!(exact.pop_for(3, 6), Some((105, 7)));
        exact.assert_invariants();

        let mut evicted = Vec::new();
        assert!(exact.evict_oldest(&mut evicted));
        assert!(exact.evict_oldest(&mut evicted));
        assert!(exact.evict_oldest(&mut evicted));
        assert!(!exact.evict_oldest(&mut evicted));
        assert_eq!(
            evicted.iter().map(|p| (p.page, p.order, p.committed)).collect::<Vec<_>>(),
            vec![(101, Some(0), 1), (103, Some(1), 2), (104, Some(3), 8)]
        );
        exact.assert_invariants();

        // Populate 4,096 mixed-committed blocks across orders 0..=4.
        let mut large = WarmPool::new();
        for i in 0..4096u32 {
            let order = (i % 5) as usize;
            let committed = 1 + (i % (1u32 << order));
            assert!(large.push(i * 16, order, committed));
        }
        large.assert_invariants();
        assert!(large.push(70_000, 4, 3));
        // Latest i with i % 5 == 4 in 0..4096 is 4094 (committed = 1 + (4094 % 16) = 15).
        assert_eq!(large.pop_for(4, 15), Some((4094 * 16, 15)));
        large.assert_invariants();
        let mut drained = Vec::new();
        assert_eq!(large.drain_all(&mut drained), 4096);
        assert!(large.is_empty());
        assert_eq!(drained[0].page, 0);
        assert_eq!(drained.last().unwrap().page, 70_000);
        large.assert_invariants();

        // Deterministic seeded sequence of 5,000 push/pop/evict ops against a shadow oracle.
        let mut pool = WarmPool::new();
        let mut model: Vec<(u32, usize, u32)> = Vec::new();
        let mut rng: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next_page = 1u32;
        for _ in 0..5000usize {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let action = rng % 10;
            if action < 5 || model.len() < 32 {
                let order = ((rng >> 8) % 5) as usize;
                let max_c = 1u32 << order;
                let committed = 1 + (((rng >> 16) as u32) % max_c);
                let page = next_page;
                next_page += 1;
                assert!(pool.push(page, order, committed));
                model.push((page, order, committed));
            } else if action < 8 {
                let order = ((rng >> 8) % 5) as usize;
                let max_c = 1u32 << order;
                let needed = 1 + (((rng >> 16) as u32) % max_c);
                let expected = model
                    .iter()
                    .rposition(|&(_, o, c)| o == order && c == needed)
                    .or_else(|| model.iter().rposition(|&(_, o, _)| o == order))
                    .map(|idx| {
                        let (p, _, c) = model.remove(idx);
                        (p, c)
                    });
                assert_eq!(pool.pop_for(order, needed), expected);
            } else {
                let mut pend = Vec::new();
                if model.is_empty() {
                    assert!(!pool.evict_oldest(&mut pend));
                } else {
                    assert!(pool.evict_oldest(&mut pend));
                    let (p, o, c) = model.remove(0);
                    assert_eq!((pend[0].page, pend[0].order, pend[0].committed), (p, Some(o), c));
                }
            }
            pool.assert_invariants();
        }
        let mut final_pend = Vec::new();
        let got_drained = pool.drain_all(&mut final_pend);
        assert_eq!(got_drained as usize, model.len());
        for (got, exp) in final_pend.iter().zip(model.iter()) {
            assert_eq!((got.page, got.order, got.committed), (exp.0, Some(exp.1), exp.2));
        }
        pool.assert_invariants();
        assert!(pool.push(999, 2, 3));
        pool.assert_invariants();
    }

    /// Mixed-committed-size `WarmPool::pop_for` + `push` scaling benchmark (`N=64` vs `N=4096`):
    /// pass `-- --ignored --nocapture` to `cargo test -p xiaohu-gpu --lib` with this test's name.
    #[test]
    #[ignore = "benchmark"]
    fn bench_warm_pool_mixed_committed_pop_scaling() {
        fn measure(depth: usize, cycles: usize) -> f64 {
            let mut best = f64::MAX;
            for _ in 0..5 {
                let mut pool = WarmPool::new();
                for i in 0..depth {
                    let committed = 5 + (i % 4) as u32;
                    assert!(pool.push((i as u32) * 8, 3, committed));
                }
                let mut held_page = (depth as u32) * 8;
                let mut held_committed = 8u32;
                let mut top_committed = 5 + ((depth - 1) % 4) as u32;

                // Warm up caches and hash bucket layout before timing.
                for k in 0..1024usize {
                    let mut needed = 5 + ((k + 1) % 4) as u32;
                    if needed == top_committed {
                        needed = 5 + ((k + 2) % 4) as u32;
                    }
                    let (p, got) = pool.pop_for(3, needed).expect("warm pop");
                    assert!(pool.push(held_page, 3, held_committed));
                    top_committed = held_committed;
                    held_page = p;
                    held_committed = got;
                }

                let started = std::time::Instant::now();
                for k in 0..cycles {
                    let mut needed = if k % 4 == 3 { 4 } else { 5 + ((k + 1) % 4) as u32 };
                    if needed == top_committed {
                        needed = 5 + ((k + 2) % 4) as u32;
                    }
                    let (p, got) = pool
                        .pop_for(3, std::hint::black_box(needed))
                        .expect("non-empty order 3");
                    std::hint::black_box((p, got));
                    assert!(pool.push(
                        std::hint::black_box(held_page),
                        3,
                        std::hint::black_box(held_committed),
                    ));
                    top_committed = held_committed;
                    held_page = p;
                    held_committed = got;
                }
                let ns_per_op = started.elapsed().as_secs_f64() * 1e9 / cycles as f64;
                best = best.min(ns_per_op);
            }
            best
        }

        let cycles = 50_000usize;
        let ns_64 = measure(64, cycles);
        let ns_4096 = measure(4096, cycles);
        let ratio = ns_4096 / ns_64;
        println!(
            "warm_pool mixed pop+push ({cycles} cycles): N=64 {ns_64:.2} ns/op, \
             N=4096 {ns_4096:.2} ns/op, ratio (4096/64) = {ratio:.3}x"
        );
    }

    #[test]
    fn warm_idle_seconds_are_off_unless_asked_for() {
        for off in [None, Some(""), Some("0"), Some("off"), Some(" No ")] {
            assert_eq!(parse_warm_idle_s(off), Ok(0), "{off:?}");
        }
        assert_eq!(parse_warm_idle_s(Some("1")), Ok(30));
        assert_eq!(parse_warm_idle_s(Some(" 45 ")), Ok(45));
        for bad in ["2", "601", "soon", "-5"] {
            assert!(parse_warm_idle_s(Some(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn idle_warm_blocks_go_oldest_first_a_step_at_a_time_down_to_the_floor() {
        const P: u64 = PAGE as u64;
        let mut pool = WarmPool::new();
        for i in 0..6u32 {
            assert!(pool.push(i * 2, 1, 2));
            let at = pool.age_tail as usize;
            pool.nodes[at].since_ms = u64::from(i) * 1000;
        }
        let mut pending = Vec::new();
        // Nothing is 5 s old at 4.9 s.
        assert_eq!(pool.evict_idle(4_900, 5_000, 0, 100 * P, &mut pending), 0);
        // At 8 s blocks 0 to 3 are; a step takes two of them.
        assert_eq!(pool.evict_idle(8_000, 5_000, 0, 5 * P, &mut pending), 4 * P);
        assert_eq!(pending.iter().map(|p| p.page).collect::<Vec<_>>(), [0, 2]);
        // The rest that is old enough, and not the two younger ones.
        assert_eq!(pool.evict_idle(8_000, 5_000, 0, 100 * P, &mut pending), 4 * P);
        assert_eq!(pool.bytes(), 4 * P);
        // A block larger than a step still goes; the floor holds the last.
        assert_eq!(pool.evict_idle(60_000, 5_000, 2 * P, 1, &mut pending), 2 * P);
        assert_eq!(pool.evict_idle(60_000, 5_000, 2 * P, 100 * P, &mut pending), 0);
        assert_eq!(pool.bytes(), 2 * P);
        pool.assert_invariants();
    }

    #[test]
    fn an_aged_warm_block_is_decommitted_and_its_room_handed_out_again() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _headroom = with_headroom(Some(8 << 30));
        let _arena = TestArena::open(8, 16 * PAGE as u64);
        let _warm = with_warm_pool(true);
        let committed0 = COMMITTED.load(Relaxed);
        let mut map = map_of(&[2 * PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(map.as_mut_ptr()) });
        // SAFETY: live map.
        unsafe { free_map(map.as_mut_ptr()) };
        assert_eq!(state().as_ref().expect("open").warm.bytes(), 2 * PAGE as u64);
        let now = crate::host::now_ms();
        assert!(!age_warm_pool(now, 60_000, 0), "it came in just now");
        assert!(age_warm_pool(now + 60_000, 60_000, 0));
        assert_eq!(state().as_ref().expect("open").warm.bytes(), 0);
        assert_eq!(COMMITTED.load(Relaxed), committed0);
        // The whole arena is there again.
        let mut all = map_of(&[8 * PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(all.as_mut_ptr()) });
        // SAFETY: live map.
        unsafe { free_map(all.as_mut_ptr()) };
    }

    #[test]
    fn warm_pool_reuses_real_arena_blocks_and_small_pages_without_commit_churn() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _headroom = with_headroom(Some(8 << 30));
        let _arena = TestArena::open(8, 16 * PAGE as u64);
        let _warm = with_warm_pool(true);

        let commits0 = FRAME[COMMITS].load(Relaxed);
        let decommits0 = FRAME[DECOMMITS].load(Relaxed);
        let hits0 = FRAME[WARM_HITS].load(Relaxed);
        let misses0 = FRAME[WARM_MISSES].load(Relaxed);
        let committed0 = COMMITTED.load(Relaxed);

        let mut map = map_of(&[2 * PAGE as u64, SLOT as u64]);
        // SAFETY: valid test map header and chunk array.
        assert!(unsafe { alloc_map(map.as_mut_ptr()) });
        let first_block = u64::from_le_bytes(map[24..32].try_into().unwrap());
        let first_small = u64::from_le_bytes(map[48..56].try_into().unwrap());
        assert_eq!(FRAME[WARM_MISSES].load(Relaxed), misses0 + 2);
        assert_eq!(FRAME[COMMITS].load(Relaxed), commits0 + 2);
        assert_eq!(COMMITTED.load(Relaxed), committed0 + 3 * PAGE as u64);

        // SAFETY: map holds the live allocations from above.
        unsafe { free_map(map.as_mut_ptr()) };
        assert_eq!(FRAME[DECOMMITS].load(Relaxed), decommits0);
        assert_eq!(COMMITTED.load(Relaxed), committed0 + 3 * PAGE as u64);

        // Re-allocating must hit LIFO warm entries with zero commit/decommit syscalls.
        let mut map2 = map_of(&[2 * PAGE as u64, SLOT as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(map2.as_mut_ptr()) });
        assert_eq!(u64::from_le_bytes(map2[24..32].try_into().unwrap()), first_block);
        assert_eq!(u64::from_le_bytes(map2[48..56].try_into().unwrap()), first_small);
        assert_eq!(FRAME[WARM_HITS].load(Relaxed), hits0 + 2);
        assert_eq!(FRAME[COMMITS].load(Relaxed), commits0 + 2);
        assert_eq!(FRAME[DECOMMITS].load(Relaxed), decommits0);

        // SAFETY: map2 is live.
        unsafe { free_map(map2.as_mut_ptr()) };
    }

    #[test]
    fn warm_pool_handles_partial_tail_commit_and_shrinking_reuse() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _headroom = with_headroom(Some(8 << 30));
        let _arena = TestArena::open(8, 16 * PAGE as u64);
        let _warm = with_warm_pool(true);

        let commits0 = FRAME[COMMITS].load(Relaxed);
        let decommits0 = FRAME[DECOMMITS].load(Relaxed);
        let hits0 = FRAME[WARM_HITS].load(Relaxed);
        let committed0 = COMMITTED.load(Relaxed);

        let mut grow_map = map_of(&[3 * PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(grow_map.as_mut_ptr()) });
        let base_addr = u64::from_le_bytes(grow_map[24..32].try_into().unwrap());
        // SAFETY: live map.
        unsafe { free_map(grow_map.as_mut_ptr()) };
        assert_eq!(COMMITTED.load(Relaxed), committed0 + 3 * PAGE as u64);

        // Growing from 3 pages to 4 pages in order 2 hits warm and commits only the 4th page.
        let mut full_map = map_of(&[4 * PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(full_map.as_mut_ptr()) });
        assert_eq!(u64::from_le_bytes(full_map[24..32].try_into().unwrap()), base_addr);
        assert_eq!(FRAME[WARM_HITS].load(Relaxed), hits0 + 1);
        assert_eq!(FRAME[COMMITS].load(Relaxed), commits0 + 2);
        assert_eq!(COMMITTED.load(Relaxed), committed0 + 4 * PAGE as u64);
        // SAFETY: live map.
        unsafe { free_map(full_map.as_mut_ptr()) };

        // Shrinking from 4 pages back to 3 pages in order 2 hits warm and trims the 4th page.
        let mut shrink_map = map_of(&[3 * PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(shrink_map.as_mut_ptr()) });
        assert_eq!(u64::from_le_bytes(shrink_map[24..32].try_into().unwrap()), base_addr);
        assert_eq!(FRAME[WARM_HITS].load(Relaxed), hits0 + 2);
        assert_eq!(FRAME[DECOMMITS].load(Relaxed), decommits0 + 1);
        assert_eq!(COMMITTED.load(Relaxed), committed0 + 3 * PAGE as u64);

        // SAFETY: live map.
        unsafe { free_map(shrink_map.as_mut_ptr()) };
        assert_eq!(state().as_ref().expect("open").counted, 0);
    }

    #[test]
    fn warm_pool_evicts_on_critical_headroom_and_drains_on_buddy_miss_and_drop() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _headroom = with_headroom(Some(8 << 30));
        let arena = TestArena::open(4, 16 * PAGE as u64);
        let _warm = with_warm_pool(true);
        let committed0 = COMMITTED.load(Relaxed);

        // Fragment all 4 pages with four 1-page warm entries.
        let mut four_ones = map_of(&[PAGE as u64, PAGE as u64, PAGE as u64, PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(four_ones.as_mut_ptr()) });
        // SAFETY: live map.
        unsafe { free_map(four_ones.as_mut_ptr()) };
        assert_eq!(state().as_ref().expect("open").warm.bytes(), 4 * PAGE as u64);

        // Allocating one 4-page block (order 2) stages warm reclaim and retries without refusal.
        // The 4 contiguous 1-page warm blocks coalesce into a single VirtualFree(MEM_DECOMMIT).
        let decommits_before_drain = FRAME[DECOMMITS].load(Relaxed);
        let refused_room0 = FRAME[REFUSED_ROOM].load(Relaxed);
        let refused_total0 = REFUSED_TOTAL.load(Relaxed);
        let mut whole = map_of(&[4 * PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(whole.as_mut_ptr()) });
        assert_eq!(FRAME[DECOMMITS].load(Relaxed), decommits_before_drain + 1);
        assert_eq!(FRAME[REFUSED_ROOM].load(Relaxed), refused_room0);
        assert_eq!(REFUSED_TOTAL.load(Relaxed), refused_total0);
        assert_eq!(state().as_ref().expect("open").warm.bytes(), 0);

        // Under critical headroom (< 1.5 GiB), free_map stages deferred decommit outside locks.
        TEST_HEADROOM.store(HEADROOM_CRITICAL - 1, Relaxed);
        let decommits_before_crit = FRAME[DECOMMITS].load(Relaxed);
        // SAFETY: live map.
        unsafe { free_map(whole.as_mut_ptr()) };
        assert_eq!(FRAME[DECOMMITS].load(Relaxed), decommits_before_crit + 1);
        assert_eq!(COMMITTED.load(Relaxed), committed0);

        // Re-warm under healthy headroom, then verify Drop decommits cleanly before MEM_RELEASE.
        TEST_HEADROOM.store(8 << 30, Relaxed);
        let mut rewarm = map_of(&[2 * PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(rewarm.as_mut_ptr()) });
        // SAFETY: live map.
        unsafe { free_map(rewarm.as_mut_ptr()) };
        assert_eq!(COMMITTED.load(Relaxed), committed0 + 2 * PAGE as u64);

        drop(arena);
        assert_eq!(COMMITTED.load(Relaxed), committed0);
    }

    fn query_page_state(addr: usize) -> u32 {
        use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
        let mut mbi = std::mem::MaybeUninit::<MEMORY_BASIC_INFORMATION>::uninit();
        // SAFETY: `mbi` is writable for `size_of::<MEMORY_BASIC_INFORMATION>()`.
        let queried = unsafe {
            VirtualQuery(
                addr as *const _,
                mbi.as_mut_ptr(),
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        assert_ne!(queried, 0, "VirtualQuery failed");
        // SAFETY: initialized by `VirtualQuery`.
        unsafe { mbi.assume_init() }.State
    }

    #[test]
    fn reopening_same_base_waits_for_in_flight_decommit_batch() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, VirtualAlloc, VirtualFree,
        };

        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _headroom = with_headroom(Some(8 << 30));
        let len = 4 * PAGE;
        // SAFETY: dedicated reserved range released after `clear_arena()`.
        let ptr = unsafe { VirtualAlloc(std::ptr::null(), len, MEM_RESERVE, PAGE_NOACCESS) };
        assert!(!ptr.is_null(), "VirtualAlloc reserve failed");
        let base = ptr as usize;

        struct RawArena(usize);
        impl Drop for RawArena {
            fn drop(&mut self) {
                clear_arena();
                // SAFETY: `self.0` was reserved above and `clear_arena()` drained batches.
                let ok = unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
                assert_ne!(ok, 0, "VirtualFree release failed");
            }
        }
        let _guard = RawArena(base);
        TestArena::open(4, 16 * PAGE as u64);
        let _warm = with_warm_pool(true);
        clear_arena();
        TEST_USED.store(0, Relaxed);
        TEST_BUDGET.store(16 * PAGE as u64, Relaxed);
        open(base, len);

        let committed0 = COMMITTED.load(Relaxed);
        let mut first = map_of(&[PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(first.as_mut_ptr()) });
        let batch = {
            let mut g = state();
            let st = g.as_mut().expect("open");
            assert!(st.unblock_with_cap(base, PAGE as u64, Kind::Cpu, "test", Some(0)).is_some());
            TEST_USED.store(0, Relaxed);
            st.take_pending()
        };
        assert!(batch.is_some());

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _warm = with_warm_pool(true);
            let _ = entered_tx.send(());
            open(base, len);
            let mut reopen_map = map_of(&[PAGE as u64]);
            // SAFETY: valid test map.
            let ok = unsafe { alloc_map(reopen_map.as_mut_ptr()) };
            let _ = done_tx.send(ok);
        });

        entered_rx.recv().unwrap();
        assert!(
            done_rx.recv_timeout(Duration::from_millis(80)).is_err(),
            "same-base open must wait while an old decommit batch is in flight"
        );
        finish_decommits(batch);
        assert!(done_rx.recv_timeout(Duration::from_secs(5)).unwrap());
        worker.join().unwrap();

        assert_eq!(query_page_state(base), MEM_COMMIT);
        assert_eq!(state().as_ref().expect("open").counted, PAGE as u64);
        assert_eq!(TEST_USED.load(Relaxed), PAGE as u64);
        assert_eq!(COMMITTED.load(Relaxed), committed0 + PAGE as u64);
    }

    #[test]
    fn shrinking_reuse_rollback_absorbs_pending_tail_and_success_trims_outside_locks() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE};

        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _headroom = with_headroom(Some(8 << 30));
        let _arena = TestArena::open(8, 16 * PAGE as u64);
        let _warm = with_warm_pool(true);
        let committed0 = COMMITTED.load(Relaxed);

        let mut four = map_of(&[4 * PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(four.as_mut_ptr()) });
        let base_addr = u64::from_le_bytes(four[24..32].try_into().unwrap()) as usize;
        // SAFETY: live map.
        unsafe { free_map(four.as_mut_ptr()) };

        // Map fails on second chunk after chunk 0 shrinks 4->3; rollback must absorb the tail.
        let decommits0 = FRAME[DECOMMITS].load(Relaxed);
        let mut fail_after_shrink = map_of(&[3 * PAGE as u64, 10 * PAGE as u64]);
        // SAFETY: valid test map.
        assert!(!unsafe { alloc_map(fail_after_shrink.as_mut_ptr()) });
        assert_eq!(FRAME[DECOMMITS].load(Relaxed), decommits0);
        assert_eq!(COMMITTED.load(Relaxed), committed0 + 4 * PAGE as u64);
        assert_eq!(state().as_ref().expect("open").warm.bytes(), 4 * PAGE as u64);

        // Successful shrinking reuse trims the 4th page outside locks before returning.
        let mut three = map_of(&[3 * PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(three.as_mut_ptr()) });
        assert_eq!(u64::from_le_bytes(three[24..32].try_into().unwrap()) as usize, base_addr);
        assert_eq!(FRAME[DECOMMITS].load(Relaxed), decommits0 + 1);
        assert_eq!(COMMITTED.load(Relaxed), committed0 + 3 * PAGE as u64);
        for p in 0..3 {
            assert_eq!(query_page_state(base_addr + p * PAGE), MEM_COMMIT);
        }
        assert_eq!(query_page_state(base_addr + 3 * PAGE), MEM_RESERVE);

        // SAFETY: live map.
        unsafe { free_map(three.as_mut_ptr()) };
    }

    #[test]
    fn critical_headroom_with_completed_resting_block_preserves_matching_warm_block() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _headroom = with_headroom(Some(8 << 30));
        let _arena = TestArena::open(8, 16 * PAGE as u64);
        let _warm = with_warm_pool(true);
        let committed0 = COMMITTED.load(Relaxed);

        // Warm one matching 2-page block and commit a separate 1-page block to rest in `resting`.
        let mut setup = map_of(&[2 * PAGE as u64, PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(setup.as_mut_ptr()) });
        let warm_addr = u64::from_le_bytes(setup[24..32].try_into().unwrap()) as usize;
        let rest_addr = u64::from_le_bytes(setup[48..56].try_into().unwrap()) as usize;

        {
            let mut g = state();
            let st = g.as_mut().expect("open");
            let freed = st.unblock_with_cap(warm_addr, 2 * PAGE as u64, Kind::Cpu, "warm", Some(8 << 30));
            assert!(freed.is_some());
            let rest_page = st.page_of(rest_addr).expect("valid rest page");
            let b = st.blocks.remove(&rest_page).expect("live rest block");
            st.resting.push((rest_page, b.order as usize, b.committed));
            st.counted = st.counted.saturating_sub(PAGE as u64);
        }
        TEST_USED.store(0, Relaxed);

        TEST_HEADROOM.store(HEADROOM_CRITICAL - 1, Relaxed);
        let hits0 = FRAME[WARM_HITS].load(Relaxed);
        let commits0 = FRAME[COMMITS].load(Relaxed);
        let decommits0 = FRAME[DECOMMITS].load(Relaxed);
        let mut req = map_of(&[2 * PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(req.as_mut_ptr()) });
        assert_eq!(u64::from_le_bytes(req[24..32].try_into().unwrap()) as usize, warm_addr);
        assert_eq!(FRAME[WARM_HITS].load(Relaxed), hits0 + 1);
        assert_eq!(FRAME[COMMITS].load(Relaxed), commits0);
        assert_eq!(FRAME[DECOMMITS].load(Relaxed), decommits0 + 1);
        assert_eq!(state().as_ref().expect("open").warm.bytes(), 0);
        assert_eq!(COMMITTED.load(Relaxed), committed0 + 2 * PAGE as u64);

        // SAFETY: live map.
        unsafe { free_map(req.as_mut_ptr()) };
    }

    #[test]
    fn warm_reuse_by_earlier_chunk_reclaims_for_buddy_coalescing_without_refusal() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _headroom = with_headroom(Some(8 << 30));
        let arena = TestArena::open(4, 16 * PAGE as u64);
        let _warm = with_warm_pool(true);

        // Allocate four 1-page blocks cleanly at pages 0, 1, 2, 3.
        let mut p0 = map_of(&[PAGE as u64]);
        let mut p1 = map_of(&[PAGE as u64]);
        let mut p2 = map_of(&[PAGE as u64]);
        let mut p3 = map_of(&[PAGE as u64]);
        // SAFETY: valid test maps.
        assert!(unsafe { alloc_map(p0.as_mut_ptr()) });
        assert!(unsafe { alloc_map(p1.as_mut_ptr()) });
        assert!(unsafe { alloc_map(p2.as_mut_ptr()) });
        assert!(unsafe { alloc_map(p3.as_mut_ptr()) });

        // Free pages 0 and 3 under critical headroom so buddy owns them; keep page 1 live.
        TEST_HEADROOM.store(HEADROOM_CRITICAL - 1, Relaxed);
        // SAFETY: live maps.
        unsafe {
            free_map(p0.as_mut_ptr());
            free_map(p3.as_mut_ptr());
        }
        // Free page 2 under healthy headroom so only page 2 sits warm.
        TEST_HEADROOM.store(8 << 30, Relaxed);
        // SAFETY: live map.
        unsafe { free_map(p2.as_mut_ptr()) };
        assert_eq!(state().as_ref().expect("open").warm.bytes(), PAGE as u64);

        // Request [1, 2]: chunk 0 consumes warm page 2, blocking [2, 3] coalescing unless rolled
        // back, drained, and retried with zero refusal counter bumps.
        let decommits0 = FRAME[DECOMMITS].load(Relaxed);
        let refused_room0 = FRAME[REFUSED_ROOM].load(Relaxed);
        let refused_maps0 = FRAME[REFUSED_MAPS].load(Relaxed);
        let refused_total0 = REFUSED_TOTAL.load(Relaxed);

        let mut req = map_of(&[PAGE as u64, 2 * PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(req.as_mut_ptr()) });
        assert_eq!(u64::from_le_bytes(req[24..32].try_into().unwrap()) as usize, arena.base);
        let pair_addr = u64::from_le_bytes(req[48..56].try_into().unwrap()) as usize;
        assert_eq!(pair_addr, arena.base + 2 * PAGE);
        assert_eq!(FRAME[DECOMMITS].load(Relaxed), decommits0 + 1);
        assert_eq!(FRAME[REFUSED_ROOM].load(Relaxed), refused_room0);
        assert_eq!(FRAME[REFUSED_MAPS].load(Relaxed), refused_maps0);
        assert_eq!(REFUSED_TOTAL.load(Relaxed), refused_total0);

        // SAFETY: live maps.
        unsafe {
            free_map(req.as_mut_ptr());
            free_map(p1.as_mut_ptr());
        }
    }

    #[test]
    fn placed_decommit_drops_committed_and_tracks_now_and_ever() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(8, 16 * PAGE as u64);
        let committed0 = COMMITTED.load(Relaxed);
        let (_, ever0, _, _) = placed_decommit_stats();

        let mut m = map_of(&[PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(m.as_mut_ptr()) });
        let addr = u64::from_le_bytes(m[24..32].try_into().unwrap()) as usize;
        assert_eq!(COMMITTED.load(Relaxed), committed0 + PAGE as u64);

        // A failed registration must preserve even eligible ranges in their
        // original order for the caller's discard path.
        let ranges = [(addr + SMALL_PAGE, addr + 3 * SMALL_PAGE), (addr, addr + SMALL_PAGE)];
        let before = placed_decommit_stats();
        let (released, fallback) = decommit_with_handler(&ranges, || false);
        assert_eq!(released, 0);
        assert_eq!(fallback, ranges);
        assert_eq!(placed_decommit_stats(), before);
        assert_eq!(COMMITTED.load(Relaxed), committed0 + PAGE as u64);

        // Decommit middle 8 KiB of the 64 KiB block.
        let (decommitted, fallback) = decommit_placed_pages(&[(addr + SMALL_PAGE, addr + 3 * SMALL_PAGE)]);
        assert_eq!(decommitted, 2 * SMALL_PAGE as u64);
        assert!(fallback.is_empty());
        assert_eq!(COMMITTED.load(Relaxed), committed0 + PAGE as u64 - 2 * SMALL_PAGE as u64);
        let (now, ever, _, _) = placed_decommit_stats();
        assert_eq!(now, 2 * SMALL_PAGE as u64);
        assert_eq!(ever, ever0 + 2 * SMALL_PAGE as u64);

        // Free under critical headroom so the block bypasses WarmPool and hits `decommit_at`.
        let _headroom = with_headroom(Some(HEADROOM_CRITICAL - 1));
        // SAFETY: live map.
        unsafe { free_map(m.as_mut_ptr()) };
        // With the test-default warm pool off and `XIAOHU_ASYNC_PAGING` on, decommit runs on the background worker.
        drain_decommits();
        let (now_after, _, _, _) = placed_decommit_stats();
        assert_eq!(now_after, 0);
        assert_eq!(COMMITTED.load(Relaxed), committed0);
    }

    /// Pages of a placed texture go back to Windows with the allocator's lock
    /// free: another map is handed out in the middle of it. The pages are
    /// claimed all the while, all of them from the first call on, so their
    /// block cannot go to anyone else. With the switch off the lock is held.
    #[test]
    fn placed_pages_go_back_with_the_allocators_lock_free() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(8, 16 * PAGE as u64);
        let committed0 = COMMITTED.load(Relaxed);
        for unlocked in [true, false] {
            let mut placed = map_of(&[PAGE as u64]);
            // SAFETY: valid test map.
            assert!(unsafe { alloc_map(placed.as_mut_ptr()) });
            let addr = u64::from_le_bytes(placed[24..32].try_into().unwrap()) as usize;
            let map = placed_map_snapshot().expect("the arena is open");
            let first = map.page_idx(addr).expect("in the arena");
            let states = |of: [usize; 2]| of.map(|p| map.states[first + p].load_acquire());

            // Pages 0 and 2: two runs.
            let ranges = [(addr, addr + SMALL_PAGE), (addr + 2 * SMALL_PAGE, addr + 3 * SMALL_PAGE)];
            let mut other = map_of(&[PAGE as u64]);
            let mut calls = 0;
            let (given, fallback) = decommit_with(&ranges, || true, unlocked, |at, len| {
                use windows_sys::Win32::System::Memory::{MEM_DECOMMIT, VirtualFree};
                calls += 1;
                let left = if calls == 1 { [PAGE_DECOMMITTING; 2] } else { [PAGE_DECOMMITTED, PAGE_DECOMMITTING] };
                assert_eq!(states([0, 2]), left, "call {calls}");
                assert_eq!(states([1, 3]), [PAGE_COMMITTED; 2]);
                assert_eq!(placed_decommit_stats().0, 2 * SMALL_PAGE as u64, "counted before the lock is free");
                assert_eq!(STATE.try_lock().is_ok(), unlocked);
                if unlocked && calls == 1 {
                    // SAFETY: valid test map; it takes the title's lock and the allocator's.
                    assert!(unsafe { alloc_map(other.as_mut_ptr()) });
                }
                // SAFETY: committed pages of this test's arena that nothing reads.
                unsafe { VirtualFree(at as *mut _, len, MEM_DECOMMIT) != 0 }
            });
            assert_eq!((given, fallback.len(), calls), (2 * SMALL_PAGE as u64, 0, 2));
            assert_eq!(states([0, 2]), [PAGE_DECOMMITTED; 2]);

            // SAFETY: live maps.
            unsafe {
                free_map(placed.as_mut_ptr());
                if unlocked {
                    let at = u64::from_le_bytes(other[24..32].try_into().unwrap()) as usize;
                    assert_ne!(at, addr);
                    free_map(other.as_mut_ptr());
                }
            }
            drain_decommits();
            assert_eq!(placed_decommit_stats().0, 0);
            assert_eq!(COMMITTED.load(Relaxed), committed0);
        }
    }

    /// Pages Windows does not take back stay committed and counted as before.
    /// Whoever waited for them has them at once, so they are not named for the
    /// caller's other way, which would throw the new bytes away.
    #[test]
    fn placed_pages_windows_refuses_are_left_to_whoever_waits_for_them() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(8, 16 * PAGE as u64);
        let mut m = map_of(&[PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(m.as_mut_ptr()) });
        let addr = u64::from_le_bytes(m[24..32].try_into().unwrap()) as usize;
        let committed = COMMITTED.load(Relaxed);
        let range = (addr + SMALL_PAGE, addr + 3 * SMALL_PAGE);
        let outside = (0x1000usize, 0x3000usize);
        let mut writer = None;
        let (given, fallback) = decommit_with(&[outside, range], || true, true, |at, len| {
            assert_eq!((at, at + len), range);
            // A new owner's write: it waits for the claim to end.
            writer = Some(std::thread::spawn(move || {
                recommit_placed_range_for_write(at, len);
                // SAFETY: this test's pages, committed all along.
                unsafe { (at as *mut u8).write_volatile(0x5A) };
            }));
            false
        });
        writer.expect("one run").join().unwrap();
        assert_eq!((given, fallback), (0, vec![outside]), "only what was never claimed is the caller's");
        assert_eq!(placed_decommit_stats().0, 0);
        assert_eq!(COMMITTED.load(Relaxed), committed);
        // SAFETY: as above.
        assert_eq!(unsafe { (range.0 as *const u8).read_volatile() }, 0x5A);
        // SAFETY: live map.
        unsafe { free_map(m.as_mut_ptr()) };
        drain_decommits();
    }

    /// As long as a page is claimed the count is not 0, also where Windows
    /// refuses: a free, a hand-out or a write that finds 0 looks at no page.
    #[test]
    fn a_refused_page_is_let_go_before_it_leaves_the_count() {
        static NOW: AtomicU64 = AtomicU64::new(0);
        static LET_GO: AtomicU64 = AtomicU64::new(0);
        struct Counted(AtomicU8);
        impl PageStateWord for Counted {
            fn new(v: u8) -> Self {
                Self(AtomicU8::new(v))
            }
            fn load_acquire(&self) -> u8 {
                self.0.load_acquire()
            }
            fn compare_exchange_acqrel(&self, current: u8, new: u8) -> Result<u8, u8> {
                assert_ne!(NOW.load(Relaxed), 0, "claimed before it is counted");
                self.0.compare_exchange_acqrel(current, new)
            }
            fn store_release(&self, v: u8) {
                assert_ne!(NOW.load(Relaxed), 0, "still claimed, counted no more");
                LET_GO.fetch_add(1, Relaxed);
                self.0.store_release(v);
            }
        }
        let map = PlacedDecommitMap::<Counted>::new(0x10000, 2 * SMALL_PAGE);
        let (ever, committed) = (AtomicU64::new(0), AtomicU64::new(2 * SMALL_PAGE as u64));
        let refused = map.decommit_range_with(0x10000, 0x12000, &NOW, &ever, &committed, |_, _| false);
        assert_eq!(refused, (0, vec![(0x10000, 0x12000)]));
        assert_eq!((LET_GO.load(Relaxed), NOW.load(Relaxed), ever.load(Relaxed)), (2, 0, 0));
        assert!(map.states.iter().all(|s| s.load_acquire() == PAGE_COMMITTED));
        assert_eq!(committed.load(Relaxed), 2 * SMALL_PAGE as u64);
    }

    /// A rested block larger than the warm pool's ceiling goes back to the
    /// system and leaves the blocks in the pool where they are.
    #[test]
    fn a_rested_block_the_warm_pool_has_no_room_for_pushes_nothing_out() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(16, 16 * PAGE as u64);
        let cap = 4 * PAGE as u64;
        let mut g = state();
        let st = g.as_mut().expect("open");
        let small = st.buddy.take(0).expect("a page");
        let big = st.buddy.take(3).expect("eight pages");
        assert!(st.warm.push(small, 0, 1));
        st.resting.push((big, 3, 8));
        st.settle_for_take(1, cap);
        st.warm.evict_over(cap, &mut st.pending_decommits);
        assert!(st.resting.is_empty());
        assert_eq!(st.warm.bytes(), PAGE as u64, "the page is still warm");
        let gone: Vec<_> = st.pending_decommits.iter().map(|p| (p.page, p.order, p.committed)).collect();
        assert_eq!(gone, [(big, Some(3), 8)]);
        // Nothing was committed here: nothing to give back.
        st.pending_decommits.clear();
        st.warm.drain_all(&mut st.pending_decommits);
        st.pending_decommits.clear();
    }

    #[test]
    fn placed_decommit_rejects_non_live_and_outside_ranges_to_fallback() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let arena = TestArena::open(8, 16 * PAGE as u64);

        // Unallocated arena range + outside-arena pointer + unaligned range must all fall back.
        let outside = (0x1000usize, 0x3000usize);
        let unaligned = (arena.base + 512, arena.base + SMALL_PAGE);
        let free_block = (arena.base, arena.base + 2 * SMALL_PAGE);
        let (decommitted, fallback) = decommit_placed_pages(&[outside, unaligned, free_block]);
        assert_eq!(decommitted, 0);
        assert_eq!(fallback.len(), 3);
        assert_eq!(placed_decommit_stats().0, 0);
    }

    #[test]
    fn placed_decommit_warm_pool_reuse_recommits_without_veh_fault() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _headroom = with_headroom(Some(8 << 30));
        let _arena = TestArena::open(8, 16 * PAGE as u64);
        let _warm = with_warm_pool(true);
        let committed0 = COMMITTED.load(Relaxed);
        let (_, _, recommits0, faults0) = placed_decommit_stats();

        let mut m1 = map_of(&[PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(m1.as_mut_ptr()) });
        let addr1 = u64::from_le_bytes(m1[24..32].try_into().unwrap()) as usize;

        let (decommitted, fallback) = decommit_placed_pages(&[(addr1, addr1 + 4 * SMALL_PAGE)]);
        assert_eq!(decommitted, 4 * SMALL_PAGE as u64);
        assert!(fallback.is_empty());

        // Free under healthy headroom so block lands in WarmPool.
        // SAFETY: live map.
        unsafe { free_map(m1.as_mut_ptr()) };
        assert_eq!(state().as_ref().unwrap().warm.bytes(), PAGE as u64);
        assert_eq!(placed_decommit_stats().0, 4 * SMALL_PAGE as u64);

        // Reallocate same size: pops from WarmPool and must recommit the 4 pages.
        let mut m2 = map_of(&[PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(m2.as_mut_ptr()) });
        let addr2 = u64::from_le_bytes(m2[24..32].try_into().unwrap()) as usize;
        assert_eq!(addr2, addr1);
        assert_eq!(placed_decommit_stats().0, 0);
        assert_eq!(placed_decommit_stats().2, recommits0 + 4 * SMALL_PAGE as u64);
        assert_eq!(COMMITTED.load(Relaxed), committed0 + PAGE as u64);

        // Reading and writing all 4 pages must succeed without triggering VEH faults.
        // SAFETY: `addr2` is freshly allocated and recommitted.
        unsafe {
            for p in 0..4 {
                let ptr = (addr2 + p * SMALL_PAGE) as *mut u8;
                ptr.write_volatile(0x5A);
                assert_eq!(ptr.read_volatile(), 0x5A);
            }
        }
        assert_eq!(placed_decommit_stats().3, faults0);

        TEST_HEADROOM.store(HEADROOM_CRITICAL - 1, Relaxed);
        // SAFETY: live map.
        unsafe { free_map(m2.as_mut_ptr()) };
        assert_eq!(COMMITTED.load(Relaxed), committed0);
    }

    /// With no warm pool, a free slot whose pages Windows refuses to commit
    /// again is a refusal as any other at the limit: counted, and the title is
    /// told to evict. It asks for the same slot each time, so a silent refusal
    /// would come back until something else freed commit.
    #[test]
    fn a_slot_refused_at_the_commit_limit_starves_the_title_without_the_warm_pool() {
        use xiaohu_core::commit::ERROR_COMMITMENT_LIMIT;
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(8, 16 * PAGE as u64);
        let (mut keep, mut gone, mut next) = (map_of(&[4096]), map_of(&[4096]), map_of(&[4096]));
        // SAFETY: valid test maps.
        assert!(unsafe { alloc_map(keep.as_mut_ptr()) && alloc_map(gone.as_mut_ptr()) });
        let at = u64::from_le_bytes(gone[24..32].try_into().unwrap()) as usize;
        assert_eq!(decommit_placed_pages(&[(at, at + SMALL_PAGE)]).0, SMALL_PAGE as u64);
        // SAFETY: a live map; `keep` holds the small page.
        unsafe { free_map(gone.as_mut_ptr()) };

        let refused = FRAME[REFUSED_COMMIT].load(Relaxed);
        TEST_STARVED.store(0, Relaxed);
        fail_next_commit(ERROR_COMMITMENT_LIMIT);
        // SAFETY: a valid test map.
        assert!(!unsafe { alloc_map(next.as_mut_ptr()) });
        assert!(forced_commit_error().is_none(), "the slot's pages took the refusal");
        assert_eq!(TEST_STARVED.load(Relaxed), 1, "the title is told to evict");
        assert_eq!(FRAME[REFUSED_COMMIT].load(Relaxed) - refused, 1);

        // SAFETY: valid and live test maps.
        unsafe {
            assert!(alloc_map(next.as_mut_ptr()), "granted once there is commit");
            assert_eq!(u64::from_le_bytes(next[24..32].try_into().unwrap()) as usize, at);
            free_map(next.as_mut_ptr());
            free_map(keep.as_mut_ptr());
        }
    }

    #[test]
    fn placed_decommit_small_slot_reuse_recommits_without_veh_fault() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(8, 16 * PAGE as u64);
        let (_, _, recommits0, faults0) = placed_decommit_stats();

        let mut m1 = map_of(&[4096, 4096]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(m1.as_mut_ptr()) });
        let a1 = u64::from_le_bytes(m1[24..32].try_into().unwrap()) as usize;
        let a2 = u64::from_le_bytes(m1[48..56].try_into().unwrap()) as usize;
        assert_eq!(a2, a1 + SMALL_PAGE);

        // Decommit slot 1 (`a2`), then free `m1`? No: keep slot 0 (`a1`) alive, free only `a2`,
        // or free both? If both freed, the small page returns to WarmPool/Buddy.
        // So hold `a1` in `m_keep` and free `a2` in `m_tmp`!
        unsafe { free_map(m1.as_mut_ptr()) };

        let mut m_keep = map_of(&[4096]);
        let mut m_tmp = map_of(&[4096]);
        // SAFETY: valid test maps.
        assert!(unsafe { alloc_map(m_keep.as_mut_ptr()) });
        assert!(unsafe { alloc_map(m_tmp.as_mut_ptr()) });
        let addr_tmp = u64::from_le_bytes(m_tmp[24..32].try_into().unwrap()) as usize;

        let (decommitted, fallback) = decommit_placed_pages(&[(addr_tmp, addr_tmp + SMALL_PAGE)]);
        assert_eq!(decommitted, SMALL_PAGE as u64);
        assert!(fallback.is_empty());

        // Free `m_tmp` while `m_keep` keeps the small 64 KiB page active in `state.small`.
        // SAFETY: live map.
        unsafe { free_map(m_tmp.as_mut_ptr()) };
        assert_eq!(placed_decommit_stats().0, SMALL_PAGE as u64);

        // Allocate a new 4 KiB slot -> reuses `addr_tmp` on the existing small page and must recommit it.
        let mut m_next = map_of(&[4096]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(m_next.as_mut_ptr()) });
        let addr_next = u64::from_le_bytes(m_next[24..32].try_into().unwrap()) as usize;
        assert_eq!(addr_next, addr_tmp);
        assert_eq!(placed_decommit_stats().0, 0);
        assert_eq!(placed_decommit_stats().2, recommits0 + SMALL_PAGE as u64);

        // SAFETY: `addr_next` is freshly allocated and recommitted.
        unsafe {
            let ptr = addr_next as *mut u8;
            ptr.write_volatile(0xA5);
            assert_eq!(ptr.read_volatile(), 0xA5);
        }
        assert_eq!(placed_decommit_stats().3, faults0);

        // SAFETY: live maps.
        unsafe {
            free_map(m_next.as_mut_ptr());
            free_map(m_keep.as_mut_ptr());
        }
    }

    #[test]
    fn placed_decommit_veh_fault_recommits_and_counts_fault() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(8, 16 * PAGE as u64);
        let committed0 = COMMITTED.load(Relaxed);
        let (_, _, _, faults0) = placed_decommit_stats();

        let mut m = map_of(&[PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(m.as_mut_ptr()) });
        let addr = u64::from_le_bytes(m[24..32].try_into().unwrap()) as usize;

        let (decommitted, _) = decommit_placed_pages(&[(addr, addr + SMALL_PAGE)]);
        assert_eq!(decommitted, SMALL_PAGE as u64);
        assert_eq!(placed_decommit_stats().0, SMALL_PAGE as u64);

        // Touching the decommitted page must trigger VEH, recommit it, and return zeroed bytes.
        // SAFETY: `addr` is protected by `installed` VEH and tracked in `PLACED_MAP`.
        let val = unsafe { (addr as *const u8).read_volatile() };
        assert_eq!(val, 0);
        assert_eq!(placed_decommit_stats().0, 0);
        assert_eq!(placed_decommit_stats().3, faults0 + 1);
        assert_eq!(COMMITTED.load(Relaxed), committed0 + PAGE as u64);

        let _headroom = with_headroom(Some(HEADROOM_CRITICAL - 1));
        // SAFETY: live map.
        unsafe { free_map(m.as_mut_ptr()) };
        drain_decommits();
        assert_eq!(COMMITTED.load(Relaxed), committed0);
    }

    #[test]
    fn placed_handler_vs_decommit_race() {
        use std::sync::{Arc, Condvar, Mutex};
        let map = Arc::new(PlacedDecommitMap::<AtomicU8>::new(0x10000, SMALL_PAGE));
        let dec_now = Arc::new(AtomicU64::new(0));
        let dec_ever = Arc::new(AtomicU64::new(0));
        let committed = Arc::new(AtomicU64::new(SMALL_PAGE as u64));

        // Initial decommit transitions page 0 -> 1 -> 2.
        let (d0, fb0) = map.decommit_range_with(
            0x10000,
            0x11000,
            &dec_now,
            &dec_ever,
            &committed,
            |_, _| true,
        );
        assert_eq!(d0, SMALL_PAGE as u64);
        assert!(fb0.is_empty());
        assert_eq!(dec_now.load(Relaxed), SMALL_PAGE as u64);
        assert_eq!(committed.load(Relaxed), 0);

        // Deterministic interleaving: fault handler wins 2 -> 3, pauses inside commit_fn
        // after VirtualAlloc while a concurrent decommit tries to reclaim the same page.
        let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let map_fault = Arc::clone(&map);
        let dec_now_f = Arc::clone(&dec_now);
        let committed_f = Arc::clone(&committed);
        let gate_f = Arc::clone(&gate);

        let fault_handle = std::thread::spawn(move || {
            map_fault.fault_recommit_page_with(
                0,
                |_| {
                    let (lock, cv) = &*gate_f;
                    let mut st = lock.lock().unwrap();
                    st.0 = true;
                    cv.notify_all();
                    while !st.1 {
                        st = cv.wait(st).unwrap();
                    }
                    Ok(())
                },
                |_| false,
                |_| std::hint::spin_loop(),
                || {
                    // Release: pairs with Acquire/Relaxed post-join check.
                    dec_now_f.fetch_sub(SMALL_PAGE as u64, Ordering::Release);
                    committed_f.fetch_add(SMALL_PAGE as u64, Relaxed);
                },
            )
        });

        {
            let (lock, cv) = &*gate;
            let mut st = lock.lock().unwrap();
            while !st.0 {
                st = cv.wait(st).unwrap();
            }
            // While fault handler is paused inside commit_fn (state == PAGE_RECOMMITTING),
            // concurrent decommit must NOT transition 0 -> 1 or call VirtualFree.
            let mut free_called = false;
            let (d1, _) = map.decommit_range_with(
                0x10000,
                0x11000,
                &dec_now,
                &dec_ever,
                &committed,
                |_, _| {
                    free_called = true;
                    true
                },
            );
            assert_eq!(d1, 0);
            assert!(!free_called);
            st.1 = true;
            cv.notify_all();
        }

        assert_eq!(fault_handle.join().unwrap(), Ok(FaultAction::Handled));
        assert_eq!(map.states[0].load_acquire(), PAGE_COMMITTED);
        assert_eq!(dec_now.load(Relaxed), 0);
        assert_eq!(committed.load(Relaxed), SMALL_PAGE as u64);
    }

    #[test]
    fn kernel_write_begins_recommits_placed_decommitted_pages() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(8, 16 * PAGE as u64);
        let committed0 = COMMITTED.load(Relaxed);

        let mut m = map_of(&[PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(m.as_mut_ptr()) });
        let addr = u64::from_le_bytes(m[24..32].try_into().unwrap()) as usize;
        let ptr = addr as *mut u8;

        // SAFETY: addr..addr+PAGE is a committed 64 KiB block owned by the test arena.
        unsafe { std::ptr::write_bytes(ptr, 0xAA, PAGE) };
        let (decommitted, fallback) = decommit_placed_pages(&[(addr, addr + PAGE)]);
        assert!(fallback.is_empty());
        assert_eq!(decommitted, PAGE as u64);
        assert_eq!(placed_decommit_stats().0, PAGE as u64);
        assert_eq!(COMMITTED.load(Relaxed), committed0);

        // Simulate kernel-mode / runtime write opening the range via watch::kernel_write_begins.
        let written = crate::watch::kernel_write_begins(addr, PAGE);

        assert_eq!(placed_decommit_stats().0, 0);
        assert_eq!(COMMITTED.load(Relaxed), committed0 + PAGE as u64);
        assert!(crate::texture::committed(ptr, PAGE));
        // SAFETY: range is recommitted and writable after kernel_write_begins.
        unsafe { std::ptr::write_bytes(ptr, 0x55, PAGE) };
        crate::watch::kernel_wrote(written);

        // Free under critical headroom so the block bypasses WarmPool and hits `decommit_at`.
        let _headroom = with_headroom(Some(HEADROOM_CRITICAL - 1));
        // SAFETY: live map.
        unsafe { free_map(m.as_mut_ptr()) };
        drain_decommits();
        assert_eq!(COMMITTED.load(Relaxed), committed0);
    }

    #[test]
    fn free_waits_for_inflight_veh_recommit_before_virtual_free() {
        use std::sync::{Arc, Condvar, Mutex};
        let map = Arc::new(PlacedDecommitMap::<AtomicU8>::new(0x10000, SMALL_PAGE));
        let dec_now = Arc::new(AtomicU64::new(0));
        let dec_ever = Arc::new(AtomicU64::new(0));
        let committed = Arc::new(AtomicU64::new(SMALL_PAGE as u64));

        let (d0, fb0) = map.decommit_range_with(
            0x10000,
            0x11000,
            &dec_now,
            &dec_ever,
            &committed,
            |_, _| true,
        );
        assert_eq!(d0, SMALL_PAGE as u64);
        assert!(fb0.is_empty());

        // VEH claims PAGE_RECOMMITTING and pauses inside commit_fn before VirtualAlloc finishes.
        let gate = Arc::new((Mutex::new((false, false)), Condvar::new()));
        let map_fault = Arc::clone(&map);
        let dec_now_f = Arc::clone(&dec_now);
        let committed_f = Arc::clone(&committed);
        let gate_f = Arc::clone(&gate);
        let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let events_f = Arc::clone(&events);

        let fault_handle = std::thread::spawn(move || {
            map_fault.fault_recommit_page_with(
                0,
                |_| {
                    let (lock, cv) = &*gate_f;
                    let mut st = lock.lock().unwrap();
                    st.0 = true;
                    cv.notify_all();
                    while !st.1 {
                        st = cv.wait(st).unwrap();
                    }
                    events_f.lock().unwrap().push("veh_commit");
                    Ok(())
                },
                |_| false,
                |_| std::hint::spin_loop(),
                || {
                    dec_now_f.fetch_sub(SMALL_PAGE as u64, Ordering::Release);
                    committed_f.fetch_add(SMALL_PAGE as u64, Relaxed);
                },
            )
        });

        {
            let (lock, cv) = &*gate;
            let mut st = lock.lock().unwrap();
            while !st.0 {
                st = cv.wait(st).unwrap();
            }
        }

        let map_free = Arc::clone(&map);
        let dec_now_free = Arc::clone(&dec_now);
        let committed_free = Arc::clone(&committed);
        let events_free = Arc::clone(&events);
        let free_entered = Arc::new(AtomicBool::new(false));
        let free_entered_t = Arc::clone(&free_entered);

        let free_handle = std::thread::spawn(move || {
            let claim = map_free
                .begin_free_range_with(0x10000, 0x11000, |_| {
                    free_entered_t.store(true, Relaxed);
                    std::thread::yield_now();
                })
                .expect("free claim");
            events_free.lock().unwrap().push("free_virtual_free");
            let cleared = map_free.finish_free_range(claim, true, &dec_now_free);
            committed_free.fetch_sub((SMALL_PAGE as u64).saturating_sub(cleared), Relaxed);
        });

        while !free_entered.load(Relaxed) {
            std::thread::yield_now();
        }
        // Release VEH to complete commit; free must only proceed afterward.
        {
            let (lock, cv) = &*gate;
            let mut st = lock.lock().unwrap();
            st.1 = true;
            cv.notify_all();
        }

        assert_eq!(fault_handle.join().unwrap(), Ok(FaultAction::Handled));
        free_handle.join().unwrap();
        assert_eq!(*events.lock().unwrap(), vec!["veh_commit", "free_virtual_free"]);
        assert_eq!(map.states[0].load_acquire(), PAGE_COMMITTED);
        assert_eq!(dec_now.load(Relaxed), 0);
        assert_eq!(committed.load(Relaxed), 0);
    }

    #[test]
    fn veh_does_not_recommit_after_free_claims_page_freeing() {
        let map = PlacedDecommitMap::<AtomicU8>::new(0x10000, SMALL_PAGE);
        let dec_now = AtomicU64::new(0);
        let dec_ever = AtomicU64::new(0);
        let committed = AtomicU64::new(SMALL_PAGE as u64);

        let (d0, fb0) = map.decommit_range_with(
            0x10000,
            0x11000,
            &dec_now,
            &dec_ever,
            &committed,
            |_, _| true,
        );
        assert_eq!(d0, SMALL_PAGE as u64);
        assert!(fb0.is_empty());

        let claim = map
            .begin_free_range_with(0x10000, 0x11000, |_| std::hint::spin_loop())
            .expect("free claim");
        assert_eq!(map.states[0].load_acquire(), PAGE_FREEING);

        let mut commit_calls = 0usize;
        let res = map.fault_recommit_page_with(
            0,
            |_| {
                commit_calls += 1;
                Ok(())
            },
            |_| false,
            |_| std::hint::spin_loop(),
            || {},
        );
        assert_eq!(res, Ok(FaultAction::NotOurs));
        assert_eq!(commit_calls, 0);

        let cleared = map.finish_free_range(claim, true, &dec_now);
        committed.fetch_sub((SMALL_PAGE as u64).saturating_sub(cleared), Relaxed);
        assert_eq!(cleared, SMALL_PAGE as u64);
        assert_eq!(map.states[0].load_acquire(), PAGE_COMMITTED);
        assert_eq!(dec_now.load(Relaxed), 0);
        assert_eq!(committed.load(Relaxed), 0);
    }

    // Win32 error codes (winerror.h): ERROR_COMMITMENT_LIMIT, ERROR_INVALID_ADDRESS.
    const TEST_COMMIT_LIMIT: i32 = 1455;
    const TEST_INVALID_ADDRESS: i32 = 487;

    #[test]
    fn placed_fault_refused_commit_stays_decommitted_and_returns_the_error() {
        let map = PlacedDecommitMap::<AtomicU8>::new(0x10000, 2 * SMALL_PAGE);
        let (now, ever) = (AtomicU64::new(0), AtomicU64::new(0));
        let committed = AtomicU64::new(2 * SMALL_PAGE as u64);
        // Page 1 decommitted; page 0, committed, a decoy the fault must leave.
        let (d, fb) = map.decommit_range_with(0x11000, 0x12000, &now, &ever, &committed, |_, _| true);
        assert_eq!((d, fb.len()), (SMALL_PAGE as u64, 0));

        let (mut tries, mut waits, mut committed_calls) = (0, 0, 0);
        let res = map.fault_recommit_page_with(
            1,
            |_| {
                retry_at_commit_limit(
                    || {
                        tries += 1;
                        Err::<(), i32>(TEST_COMMIT_LIMIT)
                    },
                    |&code| Some(code),
                    || waits += 1,
                )
            },
            |_| false,
            |_| panic!("no other thread holds the page"),
            || committed_calls += 1,
        );
        assert_eq!(res, Err(CommitRefused { at: 0x11000, os_error: TEST_COMMIT_LIMIT }));
        assert_eq!(map.states[1].load_acquire(), PAGE_DECOMMITTED, "a refused page stays decommitted");
        assert_eq!(map.states[0].load_acquire(), PAGE_COMMITTED);
        assert_eq!(tries, 4, "the first try and three retries at the commit limit");
        assert_eq!(waits, 3, "a wait before each retry");
        assert_eq!(committed_calls, 0, "nothing counted as committed");

        // Positive control: with commit to be had again, the next fault recommits.
        let res = map.fault_recommit_page_with(1, |_| Ok(()), |_| false, |_| panic!("not held"), || {
            committed_calls += 1
        });
        assert_eq!(res, Ok(FaultAction::Handled));
        assert_eq!(map.states[1].load_acquire(), PAGE_COMMITTED);
        assert_eq!(committed_calls, 1);
    }

    #[test]
    fn placed_commit_is_tried_again_only_at_the_commit_limit() {
        let (mut tries, mut waits) = (0, 0);
        let res = retry_at_commit_limit(
            || {
                tries += 1;
                if tries < 3 { Err(TEST_COMMIT_LIMIT) } else { Ok(tries) }
            },
            |&code: &i32| Some(code),
            || waits += 1,
        );
        assert_eq!((res, tries, waits), (Ok(3), 3, 2), "refused twice at the limit, then granted");

        let (mut tries, mut waits) = (0, 0);
        let res = retry_at_commit_limit(
            || {
                tries += 1;
                Err::<(), i32>(TEST_INVALID_ADDRESS)
            },
            |&code: &i32| Some(code),
            || waits += 1,
        );
        assert_eq!((res, tries, waits), (Err(TEST_INVALID_ADDRESS), 1, 0), "another error does not pass with time");

        let (mut tries, mut waits) = (0, 0);
        let res = retry_at_commit_limit(
            || {
                tries += 1;
                Err::<(), std::io::Error>(std::io::Error::other("no Win32 code"))
            },
            std::io::Error::raw_os_error,
            || waits += 1,
        );
        assert!(res.is_err());
        assert_eq!((tries, waits), (1, 0), "an error with no Win32 code is not tried again");
    }

    /// A page touched at the commit limit for longer than a few yields: the
    /// handler's asking naps until Windows gives it, and holds the page in none
    /// of the naps. Without the wait the same refusal stands, as before.
    #[test]
    fn placed_fault_waits_out_the_commit_limit_and_holds_no_page_meanwhile() {
        let run = |wait: bool, until: u32, code: i32| {
            let map = PlacedDecommitMap::<AtomicU8>::new(0x10000, SMALL_PAGE);
            let (now, ever) = (AtomicU64::new(0), AtomicU64::new(0));
            let committed = AtomicU64::new(SMALL_PAGE as u64);
            map.decommit_range_with(0x10000, 0x11000, &now, &ever, &committed, |_, _| true);
            let naps = Cell::new(0u32);
            let mut action = FaultAction::NotOurs;
            let ask = || -> Result<(), i32> {
                action = map
                    .fault_recommit_page_with(
                        0,
                        |_| if naps.get() < until { Err(code) } else { Ok(()) },
                        |_| false,
                        |_| panic!("no other thread holds the page"),
                        || {},
                    )
                    .map_err(|refused| refused.os_error)?;
                Ok(())
            };
            let got = ask_for_placed(wait, ask, || {
                assert_eq!(map.states[0].load_acquire(), PAGE_DECOMMITTED, "a free need not wait for the nap");
                naps.set(naps.get() + 1);
            });
            (got, action, map.states[0].load_acquire())
        };
        // 50 ms at the limit.
        assert_eq!(run(true, 5, TEST_COMMIT_LIMIT), (Ok(5), FaultAction::Handled, PAGE_COMMITTED));
        assert_eq!(run(true, 0, TEST_COMMIT_LIMIT), (Ok(0), FaultAction::Handled, PAGE_COMMITTED));
        // The way before, and a refusal that does not pass with time.
        let refused = |code: i32| (Err(code), FaultAction::NotOurs, PAGE_DECOMMITTED);
        assert_eq!(run(false, 5, TEST_COMMIT_LIMIT), refused(TEST_COMMIT_LIMIT));
        assert_eq!(run(true, 5, TEST_INVALID_ADDRESS), refused(TEST_INVALID_ADDRESS));
    }

    /// A page freed by another thread during a nap: the fault is not ours any
    /// more, and is not counted as a page Windows gave after a wait.
    #[test]
    fn placed_fault_on_a_page_freed_during_a_nap_is_not_counted_as_given() {
        let map = PlacedDecommitMap::<AtomicU8>::new(0x10000, SMALL_PAGE);
        let (now, ever) = (AtomicU64::new(0), AtomicU64::new(0));
        let committed = AtomicU64::new(SMALL_PAGE as u64);
        map.decommit_range_with(0x10000, 0x11000, &now, &ever, &committed, |_, _| true);
        let mut action = FaultAction::NotOurs;
        let ask = || -> Result<(), i32> {
            action = map
                .fault_recommit_page_with(0, |_| Err(TEST_COMMIT_LIMIT), |_| false, |_| panic!("no wait"), || {})
                .map_err(|refused| refused.os_error)?;
            Ok(())
        };
        let mut claim = None;
        let got = ask_for_placed(true, ask, || {
            claim = map.begin_free_range_with(0x10000, 0x11000, |_| panic!("the free need not wait"));
        });
        assert!(claim.is_some());
        assert_eq!((got, action), (Ok(1), FaultAction::NotOurs));
        let waited = [const { AtomicU64::new(0) }; 2];
        let counts = || [waited[0].load(Relaxed), waited[1].load(Relaxed)];
        note_placed_wait(&waited, 1, action);
        assert_eq!(counts(), [0, 0], "the fault was passed on");
        // Given at once is no wait; given after naps is one.
        note_placed_wait(&waited, 0, FaultAction::Handled);
        assert_eq!(counts(), [0, 0]);
        note_placed_wait(&waited, 5, FaultAction::Handled);
        note_placed_wait(&waited, 3, FaultAction::Handled);
        assert_eq!(counts(), [2, 5]);
    }

    #[test]
    fn placed_write_naps_only_at_the_commit_limit_and_not_for_ever() {
        let error = |code: i32| Err::<u32, std::io::Error>(std::io::Error::from_raw_os_error(code));
        let run = |first: std::io::Result<u32>, until: u32| {
            let naps = Cell::new(0u32);
            let got = nap_at_commit_limit(
                first,
                PLACED_NAPS_AHEAD,
                || if naps.get() < until { error(TEST_COMMIT_LIMIT) } else { Ok(naps.get()) },
                || naps.set(naps.get() + 1),
            );
            (got.map_err(|e| e.raw_os_error()), naps.get())
        };
        assert_eq!(run(Ok(0), 0), (Ok(0), 0));
        assert_eq!(run(error(TEST_COMMIT_LIMIT), 3), (Ok(3), 3));
        assert_eq!(
            run(error(TEST_COMMIT_LIMIT), u32::MAX),
            (Err(Some(TEST_COMMIT_LIMIT)), PLACED_NAPS_AHEAD)
        );
        assert_eq!(run(error(TEST_INVALID_ADDRESS), 3), (Err(Some(TEST_INVALID_ADDRESS)), 0));
    }

    #[test]
    fn placed_refusals_count_each_and_keep_the_first_without_waiting() {
        let refusals = PlacedRefusals::new();
        assert_eq!((refusals.count(), refusals.first()), (0, None));
        let a = CommitRefused { at: 0x11000, os_error: TEST_COMMIT_LIMIT };
        let b = CommitRefused { at: 0x22000, os_error: TEST_INVALID_ADDRESS };
        assert_eq!(refusals.note(a), 1);
        assert_eq!(refusals.note(b), 2);
        assert_eq!(refusals.first(), Some(a), "the first refusal is the one said");
        // A writer that finds the lock held (as the handler can) only counts.
        let held = refusals.first.lock().unwrap();
        assert_eq!(refusals.note(b), 3);
        drop(held);
        assert_eq!((refusals.count(), refusals.first()), (3, Some(a)));
    }

    /// The write path meets a page Windows will not commit: the commit is
    /// refused, counted and recorded for the crash report with the write's
    /// address and the OS error, and the page stays decommitted.
    #[test]
    fn placed_write_recommit_refused_is_counted_and_recorded() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, PAGE_READWRITE,
            VirtualAlloc, VirtualAlloc2, VirtualFree,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;

        /// Puts the placed map and the decommitted count back and releases
        /// the reservation, also when an assertion fails.
        struct Restore {
            base: usize,
            prev: Option<Arc<PlacedDecommitMap>>,
            decommitted: u64,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                *PLACED_MAP.write().unwrap_or_else(|e| e.into_inner()) = self.prev.take();
                PLACED_DECOMMITTED_NOW.fetch_sub(self.decommitted, Ordering::Release);
                // SAFETY: `base` is the placeholder reserved below, released once.
                unsafe { VirtualFree(self.base as *mut _, 0, MEM_RELEASE) };
            }
        }

        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        // A placeholder: address space of ours that cannot be committed, so
        // the recommit fails every time and no other thread is handed it.
        // SAFETY: reserves address space only.
        let base = unsafe {
            VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                PAGE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            )
        } as usize;
        if base == 0 {
            eprintln!("skipped: this host gives no placeholder reservation (VirtualAlloc2)");
            return;
        }
        let map = Arc::new(PlacedDecommitMap::new(base, PAGE));
        let prev = PLACED_MAP.write().unwrap_or_else(|e| e.into_inner()).replace(Arc::clone(&map));
        let mut restore = Restore { base, prev, decommitted: 0 };

        // The setup's premise: a commit there is refused, with a Win32 code.
        // SAFETY: a page of the placeholder above; nothing is committed.
        let ok = !unsafe { VirtualAlloc((base + SMALL_PAGE) as *const _, SMALL_PAGE, MEM_COMMIT, PAGE_READWRITE) }
            .is_null();
        let code = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        if ok || code == 0 {
            eprintln!("skipped: this host commits in a placeholder, so no commit can be made to fail here");
            return;
        }

        // Page 1 decommitted (its state only); page 0 a committed decoy.
        let now0 = PLACED_DECOMMITTED_NOW.load(Relaxed);
        let (ever, committed) = (AtomicU64::new(0), AtomicU64::new(PAGE as u64));
        let (d, _) = map.decommit_range_with(
            base + SMALL_PAGE,
            base + 2 * SMALL_PAGE,
            &PLACED_DECOMMITTED_NOW,
            &ever,
            &committed,
            |_, _| true,
        );
        assert_eq!(d, SMALL_PAGE as u64);
        restore.decommitted = d;

        let (at, len) = (base + SMALL_PAGE + 16, 32);
        recommit_placed_range_for_write(at, len);

        let failure = xiaohu_core::commit::last_failure().expect("the refusal is recorded for the crash report");
        assert_eq!(failure.subsystem, xiaohu_core::commit::Subsystem::Pager);
        assert_eq!((failure.at, failure.len, failure.os_error), (at, len, code));
        assert_eq!(map.states[1].load_acquire(), PAGE_DECOMMITTED, "a refused page stays decommitted");
        assert_eq!(map.states[0].load_acquire(), PAGE_COMMITTED);
        assert!(PLACED_REFUSALS.count() >= 1, "the refusal is counted");
        assert_eq!(PLACED_DECOMMITTED_NOW.load(Relaxed), now0 + d, "nothing was counted as recommitted");
    }

    /// One processor shared by a page wait and the thread that holds the
    /// page, bound to it at a lower priority: the holder runs only when the
    /// waiter gives the processor up. After [`OneCore::STARVED`] spins in a
    /// row the model lets the holder run anyway, as Windows eventually boosts
    /// a starved thread (after seconds), and notes that the waiter starved it.
    struct OneCore<'a> {
        map: &'a PlacedDecommitMap<AtomicU8>,
        page: usize,
        holder_leaves: u8,
        spins: u32,
        starved: bool,
        done: bool,
    }

    impl<'a> OneCore<'a> {
        const STARVED: u32 = 1_000_000;

        fn new(map: &'a PlacedDecommitMap<AtomicU8>, page: usize, holder_leaves: u8) -> Self {
            Self { map, page, holder_leaves, spins: 0, starved: false, done: false }
        }

        fn pause(&mut self, pause: WaitPause) {
            assert!(!self.done, "the waiter looked again after the holder finished and the page changed");
            match pause {
                WaitPause::Spin => {
                    self.spins += 1;
                    if self.spins >= Self::STARVED {
                        self.starved = true;
                        self.holder_runs();
                    }
                }
                WaitPause::Yield | WaitPause::Sleep => self.holder_runs(),
            }
        }

        fn holder_runs(&mut self) {
            self.map.states[self.page].store_release(self.holder_leaves);
            self.done = true;
        }
    }

    #[test]
    fn placed_fault_wait_gives_the_processor_to_the_page_holder() {
        // A fault on a page another thread is decommitting, on the holder's core.
        let fault = |old_waiter: bool| {
            let map = PlacedDecommitMap::<AtomicU8>::new(0x10000, SMALL_PAGE);
            assert!(map.states[0].compare_exchange_acqrel(PAGE_COMMITTED, PAGE_DECOMMITTING).is_ok());
            let mut core = OneCore::new(&map, 0, PAGE_DECOMMITTED);
            let res = map.fault_recommit_page_with(
                0,
                |_| Ok(()),
                |_| false,
                |pause| core.pause(if old_waiter { WaitPause::Spin } else { pause }),
                || {},
            );
            assert_eq!(res, Ok(FaultAction::Handled));
            assert_eq!(map.states[0].load_acquire(), PAGE_COMMITTED);
            (core.starved, core.spins)
        };
        // Positive control: the waiter before the fix spun on every look, and
        // the model sees it keep the holder off the processor.
        assert_eq!(fault(true), (true, OneCore::STARVED));
        assert_eq!(fault(false), (false, WAIT_SPINS), "the processor is given up after the short spin");
    }

    #[test]
    fn placed_free_wait_gives_the_processor_to_the_page_holder() {
        // A free of a page another thread is recommitting, on the holder's core.
        let map = PlacedDecommitMap::<AtomicU8>::new(0x10000, SMALL_PAGE);
        map.states[0].store_release(PAGE_RECOMMITTING);
        let mut core = OneCore::new(&map, 0, PAGE_COMMITTED);
        let claim = map.begin_free_range_with(0x10000, 0x11000, |pause| core.pause(pause)).expect("free claim");
        assert_eq!((core.starved, core.spins), (false, WAIT_SPINS));
        assert_eq!(claim.prev_decommitted, vec![false]);
        assert_eq!(map.states[0].load_acquire(), PAGE_FREEING);
    }

    #[test]
    fn page_wait_spins_then_yields_then_sleeps() {
        let mut wait = PageWait::new();
        let looks: Vec<WaitPause> = (0..200).map(|_| wait.next()).collect();
        assert!(looks[..64].iter().all(|&p| p == WaitPause::Spin), "64 spins first");
        assert!(looks[64..128].iter().all(|&p| p == WaitPause::Yield), "then 64 yields");
        assert!(looks[128..].iter().all(|&p| p == WaitPause::Sleep), "then sleeps");
        // A wait that has looked for ever keeps sleeping: the count saturates.
        let mut long = PageWait { looks: u32::MAX };
        assert_eq!((long.next(), long.next()), (WaitPause::Sleep, WaitPause::Sleep));
    }

    #[test]
    fn coalesced_decommits_merge_contiguous_ranges_and_respect_reservation_boundaries() {
        let pd = |page: u32, committed: u32, order: Option<usize>| PendingDecommit {
            page,
            order,
            committed,
        };

        // Empty and single-reservation singleton inputs skip reservation queries.
        assert!(coalesce_decommits_with(0x1_0000, &mut [], false, |_| panic!("must not query")).is_empty());
        assert!(coalesce_decommits_with(0x1_0000, &mut [], true, |_| panic!("must not query")).is_empty());
        let mut single = [pd(3, 2, Some(1))];
        assert_eq!(
            coalesce_decommits_with(0x1_0000, &mut single, true, |_| panic!("must not query")),
            vec![DecommitRun { page: 3, pages: 2 }]
        );

        // Single-reservation batches sort by page and coalesce adjacent ranges without querying.
        let mut single_res_items = [
            pd(5, 2, Some(1)),
            pd(1, 2, Some(1)),
            pd(9, 1, None),
            pd(0, 1, Some(0)),
            pd(3, 2, Some(1)),
        ];
        assert_eq!(
            coalesce_decommits_with(0x1_0000, &mut single_res_items, true, |_| panic!("must not query")),
            vec![
                DecommitRun { page: 0, pages: 7 },
                DecommitRun { page: 9, pages: 1 },
            ]
        );

        // Multi-reservation batches split even a single multi-page PendingDecommit straddling
        // distinct AllocationBase regions, and coalesce adjacent pages inside the same reservation.
        let base = 0x1000_0000usize;
        let r1 = base;
        let r2 = base + 4 * PAGE;
        let r3 = base + 8 * PAGE;
        let span_of = |addr: usize| {
            if addr < r2 {
                Some((r1, r2))
            } else if addr < r3 {
                Some((r2, r3))
            } else {
                None
            }
        };

        let mut straddling_singleton = [pd(2, 4, Some(2))];
        assert_eq!(
            coalesce_decommits_with(base, &mut straddling_singleton, false, span_of),
            vec![
                DecommitRun { page: 2, pages: 2 },
                DecommitRun { page: 4, pages: 2 },
            ]
        );

        let mut multi_res_items = [
            pd(5, 1, Some(0)),
            pd(1, 4, None),
            pd(0, 1, Some(0)),
            pd(6, 1, Some(0)),
            pd(9, 1, None),
            pd(7, 2, Some(1)),
        ];
        let runs = coalesce_decommits_with(base, &mut multi_res_items, false, span_of);
        assert_eq!(
            runs,
            vec![
                DecommitRun { page: 0, pages: 4 },
                DecommitRun { page: 4, pages: 4 },
                DecommitRun { page: 8, pages: 1 },
                DecommitRun { page: 9, pages: 1 },
            ]
        );
    }

    #[test]
    fn finish_decommits_coalesces_contiguous_pages_into_single_virtual_free_and_splits_across_reservations() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };

        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _headroom = with_headroom(Some(8 << 30));

        // Part A: Single-reservation arena merges 4 adjacent 1-page decommits (including one with
        // placed-decommitted 4 KiB pages) into 1 VirtualFree(MEM_DECOMMIT) syscall.
        {
            let arena = TestArena::open(8, 16 * PAGE as u64);
            let committed0 = COMMITTED.load(Relaxed);

            let mut maps = [
                map_of(&[PAGE as u64]),
                map_of(&[PAGE as u64]),
                map_of(&[PAGE as u64]),
                map_of(&[PAGE as u64]),
            ];
            for m in &mut maps {
                // SAFETY: valid test map.
                assert!(unsafe { alloc_map(m.as_mut_ptr()) });
            }
            let addr0 = u64::from_le_bytes(maps[0][24..32].try_into().unwrap()) as usize;
            let (dec_placed, fb) = decommit_placed_pages(&[(addr0, addr0 + 2 * SMALL_PAGE)]);
            assert_eq!(dec_placed, 2 * SMALL_PAGE as u64);
            assert!(fb.is_empty());

            // Stage out-of-order contiguous releases under critical headroom so all 4 enter pending_decommits.
            TEST_HEADROOM.store(HEADROOM_CRITICAL - 1, Relaxed);
            let decommits0 = FRAME[DECOMMITS].load(Relaxed);
            let batch = {
                let mut g = state();
                let st = g.as_mut().expect("open");
                assert!(st.single_reservation);
                for idx in [3, 1, 2, 0] {
                    let addr = u64::from_le_bytes(maps[idx][24..32].try_into().unwrap()) as usize;
                    assert!(st.unblock_with_cap(addr, PAGE as u64, Kind::Cpu, "coalesce", Some(0)).is_some());
                }
                TEST_USED.store(0, Relaxed);
                st.take_pending()
            };
            finish_decommits(batch);
            assert_eq!(FRAME[DECOMMITS].load(Relaxed), decommits0 + 1);
            assert_eq!(placed_decommit_stats().0, 0);
            assert_eq!(COMMITTED.load(Relaxed), committed0);
            for p in 0..4 {
                assert_eq!(query_page_state(arena.base + p * PAGE), MEM_RESERVE);
            }
            // All 4 pages were returned to buddy and coalesce into a 4-page allocation.
            let mut whole = map_of(&[4 * PAGE as u64]);
            // SAFETY: valid test map.
            assert!(unsafe { alloc_map(whole.as_mut_ptr()) });
            assert_eq!(u64::from_le_bytes(whole[24..32].try_into().unwrap()) as usize, arena.base);
            // SAFETY: live map.
            unsafe { free_map(whole.as_mut_ptr()) };
        }

        // Part B: Two adjacent distinct MEM_RESERVE regions opened under one span must split
        // coalesced decommits cleanly at the AllocationBase boundary.
        let part_len = 2 * PAGE;
        let mut pair: Option<(usize, usize)> = None;
        let mut last_err: Option<std::io::Error> = None;
        for _ in 0..8 {
            // SAFETY: probe a contiguous 4-page VA span, then replace it with two adjacent reservations.
            let probe = unsafe { VirtualAlloc(std::ptr::null(), 2 * part_len, MEM_RESERVE, PAGE_NOACCESS) };
            if probe.is_null() {
                last_err = Some(std::io::Error::last_os_error());
                break;
            }
            let base = probe as usize;
            // SAFETY: `probe` was just reserved above.
            assert_ne!(unsafe { VirtualFree(probe, 0, MEM_RELEASE) }, 0);
            // SAFETY: reserving first half at `base`.
            let r1 = unsafe { VirtualAlloc(base as *const _, part_len, MEM_RESERVE, PAGE_NOACCESS) };
            if r1.is_null() {
                last_err = Some(std::io::Error::last_os_error());
                continue;
            }
            // SAFETY: reserving second half immediately after `r1`.
            let r2 = unsafe { VirtualAlloc((base + part_len) as *const _, part_len, MEM_RESERVE, PAGE_NOACCESS) };
            if r2.is_null() {
                last_err = Some(std::io::Error::last_os_error());
                // SAFETY: `r1` was reserved above.
                unsafe { VirtualFree(r1, 0, MEM_RELEASE) };
                continue;
            }
            pair = Some((r1 as usize, r2 as usize));
            break;
        }
        let Some((r1, r2)) = pair else {
            eprintln!(
                "skipping Part B (multi-reservation split check) in finish_decommits_coalesces_contiguous_pages_into_single_virtual_free_and_splits_across_reservations: failed to reserve two adjacent {} KiB MEM_RESERVE regions ({:?})",
                part_len >> 10,
                last_err,
            );
            return;
        };

        struct TwoReservations(usize, usize);
        impl Drop for TwoReservations {
            fn drop(&mut self) {
                clear_arena();
                // SAFETY: both reservations came from `VirtualAlloc(..., MEM_RESERVE, ...)` above.
                unsafe {
                    assert_ne!(VirtualFree(self.0 as *mut _, 0, MEM_RELEASE), 0);
                    assert_ne!(VirtualFree(self.1 as *mut _, 0, MEM_RELEASE), 0);
                }
            }
        }
        let _two_guard = TwoReservations(r1, r2);
        assert_eq!(r2, r1 + part_len);
        assert_eq!(reservation_span(r1).map(|(b, _)| b), Some(r1));
        assert_eq!(reservation_span(r2).map(|(b, _)| b), Some(r2));
        assert_ne!(r1, r2);

        TestArena::open(4, 16 * PAGE as u64);
        clear_arena();
        TEST_USED.store(0, Relaxed);
        TEST_BUDGET.store(16 * PAGE as u64, Relaxed);
        open(r1, 2 * part_len);
        let committed0 = COMMITTED.load(Relaxed);

        let decommits0 = FRAME[DECOMMITS].load(Relaxed);
        let batch = {
            let mut g = state();
            let st = g.as_mut().expect("open");
            assert!(!st.single_reservation);
            for p in 0..4u32 {
                assert!(st.commit(p, 1).is_ok());
                st.pending_decommits.push(PendingDecommit {
                    page: p,
                    order: None,
                    committed: 1,
                });
            }
            st.take_pending()
        };
        assert_eq!(COMMITTED.load(Relaxed), committed0 + 4 * PAGE as u64);
        finish_decommits(batch);
        // Must execute 2 VirtualFree calls (pages 0..2 in r1, pages 2..4 in r2), not 1 or 4.
        assert_eq!(FRAME[DECOMMITS].load(Relaxed), decommits0 + 2);
        assert_eq!(COMMITTED.load(Relaxed), committed0);
        for p in 0..4 {
            assert_eq!(query_page_state(r1 + p * PAGE), MEM_RESERVE);
        }

        // Also test a single multi-page PendingDecommit item straddling r1 | r2 through finish_decommits.
        let decommits1 = FRAME[DECOMMITS].load(Relaxed);
        let straddle_batch = {
            let mut g = state();
            let st = g.as_mut().expect("open");
            assert!(st.commit(0, 2).is_ok());
            assert!(st.commit(2, 2).is_ok());
            st.pending_decommits.push(PendingDecommit {
                page: 0,
                order: None,
                committed: 4,
            });
            st.take_pending()
        };
        assert_eq!(COMMITTED.load(Relaxed), committed0 + 4 * PAGE as u64);
        finish_decommits(straddle_batch);
        assert_eq!(FRAME[DECOMMITS].load(Relaxed), decommits1 + 2);
        assert_eq!(COMMITTED.load(Relaxed), committed0);
        for p in 0..4 {
            assert_eq!(query_page_state(r1 + p * PAGE), MEM_RESERVE);
        }

        // Also verify State::drop splits a multi-reservation straddling PendingDecommit safely.
        let decommits2 = FRAME[DECOMMITS].load(Relaxed);
        {
            let mut g = state();
            let st = g.as_mut().expect("open");
            assert!(st.commit(0, 2).is_ok());
            assert!(st.commit(2, 2).is_ok());
            st.pending_decommits.push(PendingDecommit {
                page: 0,
                order: None,
                committed: 4,
            });
        }
        assert_eq!(COMMITTED.load(Relaxed), committed0 + 4 * PAGE as u64);
        clear_arena();
        assert_eq!(FRAME[DECOMMITS].load(Relaxed), decommits2 + 2);
        assert_eq!(COMMITTED.load(Relaxed), committed0);
        for p in 0..4 {
            assert_eq!(query_page_state(r1 + p * PAGE), MEM_RESERVE);
        }

        // Verify committing across the boundary individually still leaves both reservations usable.
        // SAFETY: `r1` and `r2` are live `MEM_RESERVE` reservations.
        unsafe {
            assert!(!VirtualAlloc(r1 as *const _, PAGE, MEM_COMMIT, PAGE_READWRITE).is_null());
            assert!(!VirtualAlloc(r2 as *const _, PAGE, MEM_COMMIT, PAGE_READWRITE).is_null());
        }
    }

    /// Measures `VirtualFree(MEM_DECOMMIT)` syscall count (`DECOMMITS`) and wall time
    /// before (per-block `State::decommit_at`) vs after (`finish_decommits` coalescing)
    /// on a multi-block decommit sequence, plus a live `State` `alloc_map`/`free_map` drain trace:
    /// `cargo test --release --locked -p xiaohu-gpu --lib pager::tests::bench_coalesced_decommits_syscalls_and_state_trace -- --ignored --nocapture`
    #[test]
    #[ignore = "benchmark"]
    fn bench_coalesced_decommits_syscalls_and_state_trace() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _headroom = with_headroom(Some(8 << 30));
        const GROUPS: usize = 16;
        const GROUP_PAGES: usize = 16;
        const ARENA_PAGES: usize = GROUPS * GROUP_PAGES;
        const ROUNDS: usize = 20;

        let _arena = TestArena::open(ARENA_PAGES, (2 * ARENA_PAGES) as u64 * PAGE as u64);
        let committed0 = COMMITTED.load(Relaxed);

        // Hold one live 1-page island at page 15 of every 16-page group so each round creates
        // 16 contiguous 15-page runs (112 mixed-order blocks per round: 16x4p, 80x2p, 16x1p).
        let islands: Vec<u32> = {
            let mut g = state();
            let st = g.as_mut().expect("open");
            let mut all_pages = Vec::with_capacity(ARENA_PAGES);
            for _ in 0..ARENA_PAGES {
                all_pages.push(st.buddy.take(0).expect("page"));
            }
            let mut held = Vec::with_capacity(GROUPS);
            for p in all_pages {
                if (p as usize) % GROUP_PAGES == GROUP_PAGES - 1 {
                    held.push(p);
                } else {
                    st.buddy.give(p, 0);
                }
            }
            held
        };
        assert_eq!(islands.len(), GROUPS);

        let stage_blocks = |st: &mut State| -> usize {
            let mut taken = Vec::with_capacity(GROUPS * 7);
            for _ in 0..GROUPS {
                let p = st.buddy.take(2).expect("order 2");
                assert!(st.commit(p, 4).is_ok());
                taken.push((p, 2usize, 4u32));
            }
            for _ in 0..(GROUPS * 5) {
                let p = st.buddy.take(1).expect("order 1");
                assert!(st.commit(p, 2).is_ok());
                taken.push((p, 1usize, 2u32));
            }
            for _ in 0..GROUPS {
                let p = st.buddy.take(0).expect("order 0");
                assert!(st.commit(p, 1).is_ok());
                taken.push((p, 0usize, 1u32));
            }
            // Interleave release order to simulate LRU/LIFO warm eviction before sorting.
            for idx in (0..taken.len()).rev() {
                let (page, order, committed) = taken[(idx * 37) % taken.len()];
                st.pending_decommits.push(PendingDecommit {
                    page,
                    order: Some(order),
                    committed,
                });
            }
            taken.len()
        };

        let mut blocks_per_round = 0usize;
        let mut before_decommits = 0u64;
        let mut before_elapsed = std::time::Duration::ZERO;
        for _ in 0..ROUNDS {
            let batch = {
                let mut g = state();
                let st = g.as_mut().expect("open");
                blocks_per_round = stage_blocks(st);
                st.take_pending().expect("non-empty batch")
            };
            let decommits0 = FRAME[DECOMMITS].load(Relaxed);
            let started = std::time::Instant::now();
            for item in &batch.items {
                State::decommit_at(batch.base, item.page, item.committed, false);
            }
            {
                let mut g = state();
                if let Some(st) = g
                    .as_mut()
                    .filter(|s| s.arena_gen == batch.arena_gen && s.base == batch.base)
                {
                    for item in &batch.items {
                        if let Some(order) = item.order {
                            st.buddy.give(item.page, order);
                        }
                    }
                }
            }
            drop(batch);
            before_elapsed += started.elapsed();
            before_decommits += FRAME[DECOMMITS].load(Relaxed) - decommits0;
            assert_eq!(COMMITTED.load(Relaxed), committed0);
        }

        let mut after_decommits = 0u64;
        let mut after_elapsed = std::time::Duration::ZERO;
        for _ in 0..ROUNDS {
            let batch = {
                let mut g = state();
                let st = g.as_mut().expect("open");
                let count = stage_blocks(st);
                assert_eq!(count, blocks_per_round);
                st.take_pending()
            };
            let decommits0 = FRAME[DECOMMITS].load(Relaxed);
            let started = std::time::Instant::now();
            finish_decommits(batch);
            after_elapsed += started.elapsed();
            after_decommits += FRAME[DECOMMITS].load(Relaxed) - decommits0;
            assert_eq!(COMMITTED.load(Relaxed), committed0);
        }

        {
            let mut g = state();
            let st = g.as_mut().expect("open");
            for p in islands {
                st.buddy.give(p, 0);
            }
        }
        assert_eq!(before_decommits, (ROUNDS * blocks_per_round) as u64);
        assert_eq!(after_decommits, (ROUNDS * GROUPS) as u64);

        // Live `State` trace through `alloc_map` / `free_map`: accumulate warm blocks across 8 islands,
        // then drop headroom below `HEADROOM_CRITICAL` so `alloc_map` evicts & coalesces via `finish_decommits`.
        const LIVE_GROUPS: usize = 8;
        const LIVE_PER_GROUP: usize = 8;
        let mut live_maps: Vec<_> = (0..(LIVE_GROUPS * LIVE_PER_GROUP))
            .map(|_| map_of(&[PAGE as u64]))
            .collect();
        for m in &mut live_maps {
            // SAFETY: valid test map.
            assert!(unsafe { alloc_map(m.as_mut_ptr()) });
        }
        let mut kept_islands = Vec::with_capacity(LIVE_GROUPS);
        let warm_blocks_drained = {
            let mut drained = 0usize;
            for (idx, mut m) in live_maps.into_iter().enumerate() {
                if idx % LIVE_PER_GROUP == LIVE_PER_GROUP - 1 {
                    kept_islands.push(m);
                } else {
                    // SAFETY: live map.
                    unsafe { free_map(m.as_mut_ptr()) };
                    drained += 1;
                }
            }
            drained
        };
        assert_eq!(
            state().as_ref().expect("open").warm.bytes(),
            warm_blocks_drained as u64 * PAGE as u64
        );

        TEST_HEADROOM.store(HEADROOM_CRITICAL - 1, Relaxed);
        let live_decommits0 = FRAME[DECOMMITS].load(Relaxed);
        let mut drain_trigger = map_of(&[PAGE as u64]);
        let live_started = std::time::Instant::now();
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(drain_trigger.as_mut_ptr()) });
        let live_elapsed = live_started.elapsed();
        let live_decommits = FRAME[DECOMMITS].load(Relaxed) - live_decommits0;
        assert_eq!(state().as_ref().expect("open").warm.bytes(), 0);
        assert!(
            live_decommits <= LIVE_GROUPS as u64,
            "expected coalesced drain across {LIVE_GROUPS} islands, got {live_decommits} VirtualFree calls"
        );

        // SAFETY: live maps.
        unsafe {
            free_map(drain_trigger.as_mut_ptr());
            for mut m in kept_islands {
                free_map(m.as_mut_ptr());
            }
        }
        assert_eq!(COMMITTED.load(Relaxed), committed0);

        let pages_per_round = GROUPS * (GROUP_PAGES - 1);
        let before_ms = before_elapsed.as_secs_f64() * 1e3;
        let after_ms = after_elapsed.as_secs_f64() * 1e3;
        let live_ms = live_elapsed.as_secs_f64() * 1e3;
        println!(
            "pager decommit coalescing ({ROUNDS} rounds x {blocks_per_round} blocks, {pages_per_round} pages/round): \
             before {before_decommits} VirtualFree calls ({before_ms:.3} ms, {:.1} us/round) -> \
             after {after_decommits} VirtualFree calls ({after_ms:.3} ms, {:.1} us/round, {:.2}x calls, {:.2}x wall) | \
             live State drain: {warm_blocks_drained} warm blocks -> {live_decommits} DECOMMITS ({live_ms:.3} ms)",
            before_ms * 1e3 / ROUNDS as f64,
            after_ms * 1e3 / ROUNDS as f64,
            before_decommits as f64 / after_decommits as f64,
            before_ms / after_ms,
        );
    }

    fn test_chunk_addr(map: &[u8], i: usize) -> usize {
        u64::from_le_bytes(map[16 + 24 * i + 8..16 + 24 * i + 16].try_into().unwrap()) as usize
    }

    #[test]
    fn shared_small_slots_stay_held_during_in_flight_writes_and_settle_on_need() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(4, 4 * PAGE as u64);
        let mut m1 = map_of(&[SLOT as u64]);
        let mut m2 = map_of(&[SLOT as u64]);
        // SAFETY: valid test maps.
        assert!(unsafe { alloc_map(m1.as_mut_ptr()) });
        assert!(unsafe { alloc_map(m2.as_mut_ptr()) });
        let a1 = test_chunk_addr(&m1, 0);
        let a2 = test_chunk_addr(&m2, 0);
        assert_eq!(a1 / PAGE, a2 / PAGE, "siblings share one 64 KiB small page");

        // Mark chunk 1 as actively written by a storage read, then release it
        // while sibling chunk 2 keeps the 64 KiB page alive.
        IN_FLIGHT_RANGES.replace(Some((vec![(a1, a1 + SLOT)], 0)));
        // SAFETY: valid live map.
        unsafe { free_map(m1.as_mut_ptr()) };

        {
            let g = state();
            let st = g.as_ref().expect("open");
            assert_eq!(st.held_slot_count(), 1, "released slot under read must stay held");
            let page = st.page_of(a1).unwrap();
            assert_eq!(st.small[&page].held, 1 << ((a1 % PAGE) / SLOT));
            assert_eq!(st.small[&page].used & st.small[&page].held, 0);
        }

        // Fill the remaining 14 free slots on the page; none may overlap held `a1`.
        let mut fillers = Vec::new();
        for _ in 0..14 {
            let mut mf = map_of(&[SLOT as u64]);
            // SAFETY: valid test map.
            assert!(unsafe { alloc_map(mf.as_mut_ptr()) });
            let af = test_chunk_addr(&mf, 0);
            assert_ne!(af, a1, "held slot must never be handed out while write is in flight");
            assert_eq!(af / PAGE, a1 / PAGE);
            fillers.push(mf);
        }

        // Now all 16 slots are occupied (15 live + 1 held). End the storage
        // read and allocate 1 more slot: `slots_with_cap` must settle the held
        // slot and reuse `a1` instead of allocating a second 64 KiB page.
        IN_FLIGHT_RANGES.replace(Some((vec![], 0)));
        let used_before = TEST_USED.load(Relaxed);
        let mut m_reuse = map_of(&[SLOT as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(m_reuse.as_mut_ptr()) });
        assert_eq!(test_chunk_addr(&m_reuse, 0), a1, "settled slot must be reused on the same page");
        assert_eq!(TEST_USED.load(Relaxed), used_before, "reusing settled slot allocates no new page");
        assert_eq!(state().as_ref().expect("open").held_slot_count(), 0);

        // Clean up.
        // SAFETY: live maps.
        unsafe {
            free_map(m_reuse.as_mut_ptr());
            free_map(m2.as_mut_ptr());
            for mut mf in fillers {
                free_map(mf.as_mut_ptr());
            }
        }
        IN_FLIGHT_RANGES.replace(None);
    }

    #[test]
    fn adjacent_held_slots_settle_independently_and_empty_page_rests() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(4, 4 * PAGE as u64);
        let mut m0 = map_of(&[SLOT as u64]);
        let mut m1 = map_of(&[SLOT as u64]);
        let mut m2 = map_of(&[SLOT as u64]);
        // SAFETY: valid test maps.
        assert!(unsafe { alloc_map(m0.as_mut_ptr()) });
        assert!(unsafe { alloc_map(m1.as_mut_ptr()) });
        assert!(unsafe { alloc_map(m2.as_mut_ptr()) });
        let (a0, a1, a2) = (test_chunk_addr(&m0, 0), test_chunk_addr(&m1, 0), test_chunk_addr(&m2, 0));
        assert_eq!(a0 / PAGE, a2 / PAGE);

        // Release m0 and m1 while both are under separate in-flight reads; m2 stays live.
        IN_FLIGHT_RANGES.replace(Some((vec![(a0, a0 + SLOT), (a1, a1 + SLOT)], 0)));
        // SAFETY: live maps.
        unsafe {
            free_map(m0.as_mut_ptr());
            free_map(m1.as_mut_ptr());
        }
        assert_eq!(state().as_ref().expect("open").held_slot_count(), 2);

        // Finish only a0's read; keep a1's read active.
        IN_FLIGHT_RANGES.replace(Some((vec![(a1, a1 + SLOT)], 0)));
        {
            let mut g = state();
            let st = g.as_mut().expect("open");
            st.settle_held_small(false);
            let page = st.page_of(a0).unwrap();
            assert_eq!(st.small[&page].held, 1 << ((a1 % PAGE) / SLOT), "only a1 stays held");
            assert_eq!(st.held_slot_count(), 1);
        }

        // Now free the last live sibling m2 while a1's read is still active:
        // the whole 64 KiB page leaves `small` and enters `resting`.
        // SAFETY: live map.
        unsafe { free_map(m2.as_mut_ptr()) };
        {
            let g = state();
            let st = g.as_ref().expect("open");
            assert!(st.small.is_empty());
            assert_eq!(st.held_slot_count(), 0);
            assert_eq!(st.resting.len(), 1, "emptied page with active write must rest");
        }

        // Once a1's read ends, settling releases the resting page.
        IN_FLIGHT_RANGES.replace(Some((vec![], 0)));
        {
            let mut g = state();
            let st = g.as_mut().expect("open");
            st.settle();
            assert!(st.resting.is_empty());
        }
        IN_FLIGHT_RANGES.replace(None);
    }

    #[test]
    fn a_slot_under_a_read_is_counted_and_only_kept_back_with_the_protection() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        for protect in [true, false] {
            let _arena = TestArena::open(4, 4 * PAGE as u64);
            FORCE_SLOT_PROTECT.set(Some(protect));
            let mut m0 = map_of(&[SLOT as u64]);
            let mut live = map_of(&[SLOT as u64]);
            // SAFETY: valid test maps.
            assert!(unsafe { alloc_map(m0.as_mut_ptr()) });
            assert!(unsafe { alloc_map(live.as_mut_ptr()) });
            let a0 = test_chunk_addr(&m0, 0);
            IN_FLIGHT_RANGES.replace(Some((vec![(a0, a0 + SLOT)], 0)));
            let before = SLOTS_UNDER_READ_EVER.load(Relaxed);
            // SAFETY: live map.
            unsafe { free_map(m0.as_mut_ptr()) };
            assert_eq!(SLOTS_UNDER_READ_EVER.load(Relaxed), before + 1, "protect={protect}");
            assert_eq!(state().as_ref().expect("open").held_slot_count(), usize::from(protect), "protect={protect}");
            // Without the protection the next owner gets the slot under the read.
            let mut next = map_of(&[SLOT as u64]);
            // SAFETY: valid test map.
            assert!(unsafe { alloc_map(next.as_mut_ptr()) });
            assert_eq!(test_chunk_addr(&next, 0) == a0, !protect, "protect={protect}");
            IN_FLIGHT_RANGES.replace(Some((vec![], 0)));
            // SAFETY: live maps.
            unsafe {
                free_map(next.as_mut_ptr());
                free_map(live.as_mut_ptr());
            }
            IN_FLIGHT_RANGES.replace(None);
            FORCE_SLOT_PROTECT.set(None);
        }
    }

    #[test]
    fn slots_under_a_read_are_said_at_the_first_and_at_each_doubling() {
        assert!(!slots_under_read_due(0, 0));
        assert!(slots_under_read_due(1, 0));
        assert!(!slots_under_read_due(1, 1));
        assert!(slots_under_read_due(2, 1));
        assert!(!slots_under_read_due(9, 5));
        assert!(slots_under_read_due(10, 5));
    }

    #[test]
    fn refused_map_rollback_does_not_query_in_flight() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _arena = TestArena::open(4, PAGE as u64);
        // Keep one live slot on page 0 so a rollback leaves a live sibling.
        let mut live = map_of(&[SLOT as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(live.as_mut_ptr()) });
        // Budget is 1 page (already used by `live`), so a 2-chunk map of
        // [1 CPU slot, 1 GPU slot] allocates the CPU slot on page 0 and then
        // fails on the GPU slot (which would need a second 64 KiB page),
        // rolling back the CPU slot without asking `IN_FLIGHT`.
        IN_FLIGHT_RANGES.replace(Some((vec![(0, usize::MAX)], 0)));
        let mut failing = map_of_kinds(&[SLOT as u64], &[SLOT as u64]);
        // SAFETY: valid test map.
        assert!(!unsafe { alloc_map(failing.as_mut_ptr()) });
        let asks = IN_FLIGHT_RANGES.with_borrow(|slot| slot.as_ref().map_or(0, |(_, a)| *a));
        assert_eq!(asks, 0, "rolling back unseen slots of a refused map must not query IN_FLIGHT");
        assert_eq!(state().as_ref().expect("open").held_slot_count(), 0);

        IN_FLIGHT_RANGES.replace(None);
        // SAFETY: live map.
        unsafe { free_map(live.as_mut_ptr()) };
    }

    #[test]
    fn the_snapshot_follows_what_is_handed_out_and_what_the_warm_pool_keeps() {
        let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _headroom = with_headroom(Some(8 << 30));
        let arena = TestArena::open(4, 16 * PAGE as u64);
        let _warm = with_warm_pool(true);
        assert!(arena_range().is_some());
        let s0 = snapshot().expect("arena open");
        assert_eq!(s0.handed_out, 0);
        assert_eq!(s0.warm_pool, 0);
        assert_eq!(s0.resting_blocks, 0);

        let mut map = map_of(&[2 * PAGE as u64]);
        // SAFETY: valid test map.
        assert!(unsafe { alloc_map(map.as_mut_ptr()) });
        let s1 = snapshot().expect("arena open");
        assert_eq!(s1.handed_out, 2 * PAGE as u64);
        assert_eq!(s1.warm_pool, 0);

        // SAFETY: live map.
        unsafe { free_map(map.as_mut_ptr()) };
        let s2 = snapshot().expect("arena open");
        assert_eq!(s2.handed_out, 0);
        assert_eq!(s2.warm_pool, 2 * PAGE as u64);

        drop(arena);
        assert!(snapshot().is_none(), "closed arena returns None");
        assert!(arena_range().is_none());
    }
}
