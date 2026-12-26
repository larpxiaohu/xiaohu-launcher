//! Environment-variable feature flags for GPU CPU-overhead optimizations.
//! Every optimization defaults to ON; set `<FLAG>=0` (or `off`, `false`, `no`)
//! to disable it for A/B testing without rebuilding. Set `XIAOHU_CPU_FAST=0`
//! (alias `VICTORY_CPU_FAST=0`) to turn all 13 tri-state CPU fast-path
//! switches off at once unless overridden individually.
//!
//! The words of a switch are `xiaohu_core::switch`'s for all of them
//! (`perf_flag_words_test.rs` puts every switch here through every word).

use std::sync::OnceLock;

/// For tests of what is off by default: a switch that is on for one thread.
#[cfg(test)]
pub(crate) mod test_switch {
    thread_local! {
        static ON: std::cell::RefCell<Vec<&'static str>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// The switch is on for this thread while this lives.
    pub(crate) struct On(&'static str);

    pub(crate) fn on(name: &'static str) -> On {
        ON.with_borrow_mut(|on| on.push(name));
        On(name)
    }

    pub(crate) fn asked(name: &str) -> bool {
        ON.with_borrow(|on| on.contains(&name))
    }

    impl Drop for On {
        fn drop(&mut self) {
            ON.with_borrow_mut(|on| {
                if let Some(at) = on.iter().rposition(|name| *name == self.0) {
                    on.remove(at);
                }
            });
        }
    }
}

pub(crate) fn prewarm_enabled(cell: &OnceLock<bool>, var: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let on = xiaohu_core::switch::prewarm_opt_in(var);
        tracing::info!(on, "perf: {label} ({var})");
        on
    })
}

/// Retry a failed critical-frame ideal processor hint on later role entries.
pub fn critical_ideal_retry() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(
        &ENABLED,
        "XIAOHU_CRITICAL_IDEAL_RETRY",
        "retry critical ideal processor",
    )
}

pub fn diag_p1_ops() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_DIAG_P1_OPS", "lighting recorder operation samples")
}

static AMBIENT_GATHER_TILE128: OnceLock<bool> = OnceLock::new();

/// Resolve this frame-path switch after startup overrides and logging setup.
pub fn init_ambient_gather_tile128() {
    env_bool_default_off(
        &AMBIENT_GATHER_TILE128,
        "XIAOHU_AMBIENT_GATHER_TILE128",
        "stage 128 ambient gather cells per tile",
    );
}

pub(crate) fn ambient_gather_tile128() -> bool {
    AMBIENT_GATHER_TILE128.get().copied().unwrap_or(false)
}

static SKIP_UNREGISTERED_HEAP_SNAPSHOT: OnceLock<bool> = OnceLock::new();

/// Resolve this frame-path switch after startup overrides and logging setup.
/// Default ON (alias `VICTORY_SKIP_UNREGISTERED_HEAP_SNAPSHOT`, `0` turns it
/// off): a pure leak fix. Only shader-visible heaps are in the published
/// list, so dropping any other heap publishes an identical list, and every
/// publication is a reader snapshot kept for the run.
pub fn init_skip_unregistered_heap_snapshot() {
    env_bool_alias(
        &SKIP_UNREGISTERED_HEAP_SNAPSHOT,
        "XIAOHU_SKIP_UNREGISTERED_HEAP_SNAPSHOT",
        "VICTORY_SKIP_UNREGISTERED_HEAP_SNAPSHOT",
        "skip range snapshots when dropping unregistered descriptor heaps",
    );
}

pub(crate) fn skip_unregistered_heap_snapshot() -> bool {
    SKIP_UNREGISTERED_HEAP_SNAPSHOT.get().copied().unwrap_or(false)
}

static FG_SKIP_UNUSED_CLOCK: OnceLock<bool> = OnceLock::new();

/// Resolve this frame-path switch after startup overrides and logging setup.
pub fn init_fg_skip_unused_clock() {
    env_bool_default_off(
        &FG_SKIP_UNUSED_CLOCK,
        "XIAOHU_FG_SKIP_UNUSED_CLOCK",
        "skip the frame generation cooldown clock without a refusal",
    );
}

pub(crate) fn fg_skip_unused_clock() -> bool {
    FG_SKIP_UNUSED_CLOCK.get().copied().unwrap_or(false)
}

static REUSE_COPY_BOUNCE: OnceLock<bool> = OnceLock::new();

/// Resolve this frame-path switch after startup overrides and logging setup.
pub fn init_reuse_copy_bounce() {
    env_bool_default_off(
        &REUSE_COPY_BOUNCE,
        "XIAOHU_REUSE_COPY_BOUNCE",
        "reuse the first same-buffer copy bounce within a recording",
    );
}

pub(crate) fn reuse_copy_bounce() -> bool {
    REUSE_COPY_BOUNCE.get().copied().unwrap_or(false)
}

static DEFER_SAMPLER_PADDING: OnceLock<bool> = OnceLock::new();

/// Resolve this frame-path switch after startup overrides and logging setup.
pub fn init_defer_sampler_padding() {
    env_bool_default_off(
        &DEFER_SAMPLER_PADDING,
        "XIAOHU_DEFER_SAMPLER_PADDING",
        "defer redundant sampler heap padding",
    );
}

pub(crate) fn defer_sampler_padding() -> bool {
    DEFER_SAMPLER_PADDING.get().copied().unwrap_or(false)
}

static BLOCK_LAYOUT_COMPARE: OnceLock<bool> = OnceLock::new();

/// Resolve this frame-path switch after startup overrides and logging setup.
pub fn init_block_layout_compare() {
    env_bool_default_off(
        &BLOCK_LAYOUT_COMPARE,
        "XIAOHU_BLOCK_LAYOUT_COMPARE",
        "compare descriptor layout shapes in blocks",
    );
}

pub(crate) fn block_layout_compare() -> bool {
    BLOCK_LAYOUT_COMPARE.get().copied().unwrap_or(false)
}

static MIPS_WAVE_BARRIERS: OnceLock<bool> = OnceLock::new();

/// Resolve this frame-path switch after startup overrides and logging setup.
pub fn init_mips_wave_barriers() {
    env_bool_default_off_with_alias(
        &MIPS_WAVE_BARRIERS,
        "XIAOHU_MIPS_WAVE_BARRIERS",
        "VICTORY_MIPS_WAVE_BARRIERS",
        "index large mip batches and group independent mip barriers into waves",
    );
}

pub(crate) fn mips_wave_barriers() -> bool {
    MIPS_WAVE_BARRIERS.get().copied().unwrap_or(false)
}

static STREAM_FAST: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_STREAM_FAST` (alias `VICTORY_STREAM_FAST`) on the startup
/// thread (default OFF).
///
/// When enabled, activates streaming I/O fast paths: direct plain-file reads
/// into held mip buffers (skipping the bounce buffer and copy), per-slice
/// bitmask mip completion tracking in `mips::Change`, and `FILE_FLAG_NO_BUFFERING`
/// unbuffered retry on failed zlib reads.
pub fn init_stream_fast() {
    env_bool_default_off_with_alias(
        &STREAM_FAST,
        "XIAOHU_STREAM_FAST",
        "VICTORY_STREAM_FAST",
        "direct plain-file mip reads, per-slice mip completion masks, and unbuffered zlib retry",
    );
}

#[inline]
pub fn stream_fast() -> bool {
    STREAM_FAST.get().copied().unwrap_or(false)
}

static TEXEVENTS_DEFER_BLOCKED: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_TEXEVENTS_DEFER_BLOCKED` (alias
/// `VICTORY_TEXEVENTS_DEFER_BLOCKED`) on the startup thread (default OFF).
///
/// When enabled, routes texture-event uploads through per-address reader shards
/// and parks only blocked addresses instead of stalling the whole shard while
/// waiting for a drain or release to settle the head event.
pub fn init_texevents_defer_blocked() {
    env_bool_default_off_with_alias(
        &TEXEVENTS_DEFER_BLOCKED,
        "XIAOHU_TEXEVENTS_DEFER_BLOCKED",
        "VICTORY_TEXEVENTS_DEFER_BLOCKED",
        "per-address texture read deferral so blocked addresses do not stall shards",
    );
}

#[inline]
pub fn texevents_defer_blocked() -> bool {
    TEXEVENTS_DEFER_BLOCKED.get().copied().unwrap_or(false)
}

static DSTORAGE_BARRIER_PRIO: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_DSTORAGE_BARRIER_PRIO` (alias
/// `VICTORY_DSTORAGE_BARRIER_PRIO`) on the startup thread (default OFF).
///
/// When enabled, timestamps the first pending poll of each DirectStorage status
/// entry and lets realtime lanes within the final 32 reads of a barrier polled
/// for at least 50 ms preempt other realtime lanes (yielding back at least
/// every fourth turn).
pub fn init_dstorage_barrier_prio() {
    env_bool_default_off_with_alias(
        &DSTORAGE_BARRIER_PRIO,
        "XIAOHU_DSTORAGE_BARRIER_PRIO",
        "VICTORY_DSTORAGE_BARRIER_PRIO",
        "DirectStorage realtime priority for polled barrier tails",
    );
}

#[inline]
pub fn dstorage_barrier_prio() -> bool {
    DSTORAGE_BARRIER_PRIO.get().copied().unwrap_or(false)
}

static DSTORAGE_LAND_PROTECT: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_DSTORAGE_LAND_PROTECT` (alias
/// `VICTORY_DSTORAGE_LAND_PROTECT`) on the startup thread (default OFF).
///
/// When enabled, protects aged mip landings on the primary DirectStorage worker
/// by temporarily raising its thread priority to normal across synchronous
/// `mips::landed` (restoring base priority before taking any scheduler lock).
pub fn init_dstorage_land_protect() {
    env_bool_default_off_with_alias(
        &DSTORAGE_LAND_PROTECT,
        "XIAOHU_DSTORAGE_LAND_PROTECT",
        "VICTORY_DSTORAGE_LAND_PROTECT",
        "DirectStorage aged primary priority protection across mip landings",
    );
}

#[inline]
pub fn dstorage_land_protect() -> bool {
    DSTORAGE_LAND_PROTECT.get().copied().unwrap_or(false)
}

static DSTORAGE_ZLIB_LRU: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_DSTORAGE_ZLIB_LRU` (alias `VICTORY_DSTORAGE_ZLIB_LRU`) on
/// the startup thread (default OFF).
///
/// When enabled, caches decoded plain-zlib DirectStorage reads in numbered
/// 256 MiB LRU segment pairs separate from the BCPack cache, rotating out the
/// least recently used closed segment instead of flushing the whole cache.
pub fn init_dstorage_zlib_lru() {
    env_bool_default_off_with_alias(
        &DSTORAGE_ZLIB_LRU,
        "XIAOHU_DSTORAGE_ZLIB_LRU",
        "VICTORY_DSTORAGE_ZLIB_LRU",
        "DirectStorage segmented LRU plain-zlib cache",
    );
}

#[inline]
pub fn dstorage_zlib_lru() -> bool {
    DSTORAGE_ZLIB_LRU.get().copied().unwrap_or(false)
}

static PAGER_SLOT_PROTECT: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_PAGER_SLOT_PROTECT` (alias `VICTORY_PAGER_SLOT_PROTECT`)
/// on the startup thread (default ON).
///
/// Keeps released or trimmed 4 KiB slots in a shared small page out of reuse
/// while an async DirectStorage write still overlaps them, preventing a live
/// data race when a sibling chunk keeps the 64 KiB page alive. Set `0` to
/// restore immediate slot reuse.
pub fn init_pager_slot_protect() {
    env_bool_with_alias(
        &PAGER_SLOT_PROTECT,
        "XIAOHU_PAGER_SLOT_PROTECT",
        "VICTORY_PAGER_SLOT_PROTECT",
        "protect shared 4 KiB pager slots while DirectStorage writes are in flight",
    );
}

#[inline]
pub fn pager_slot_protect() -> bool {
    PAGER_SLOT_PROTECT.get().copied().unwrap_or(true)
}

static DESC_READ_YIELD: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_DESC_READ_YIELD` (alias `VICTORY_DESC_READ_YIELD`) on the
/// startup thread (default OFF).
///
/// When enabled, a contended descriptor seqlock reader (`descriptor::read_record`)
/// issues up to four bounded `thread::yield_now()` calls in the second half of
/// its spin budget before falling back to a 1 ms sleep, giving a preempted
/// writer a chance to finish its stripe write without a scheduler sleep hit.
pub fn init_desc_read_yield() {
    env_bool_default_off_with_alias(
        &DESC_READ_YIELD,
        "XIAOHU_DESC_READ_YIELD",
        "VICTORY_DESC_READ_YIELD",
        "yield briefly before parking contended descriptor readers",
    );
}

#[cfg(test)]
thread_local! {
    static TEST_DESC_READ_YIELD: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_desc_read_yield_for_test(value: Option<bool>) -> Option<bool> {
    TEST_DESC_READ_YIELD.with(|c| c.replace(value))
}

#[inline]
pub(crate) fn desc_read_yield() -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_DESC_READ_YIELD.with(|c| c.get()) {
        return v;
    }
    DESC_READ_YIELD.get().copied().unwrap_or(false)
}

mod desc_read_yield_counters {
    use std::sync::atomic::{AtomicBool, AtomicU64};

    pub(super) static RETRIES: AtomicU64 = AtomicU64::new(0);
    pub(super) static YIELDS: AtomicU64 = AtomicU64::new(0);
    pub(super) static YIELD_SAVED_SLEEP: AtomicU64 = AtomicU64::new(0);
    pub(super) static SLEEPS: AtomicU64 = AtomicU64::new(0);
    pub(super) static TICKS: AtomicU64 = AtomicU64::new(0);
    pub(super) static INFO_SAID: AtomicBool = AtomicBool::new(false);
}

#[inline]
pub(crate) fn note_desc_read_yield() {
    desc_read_yield_counters::YIELDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_desc_read_sleep() {
    desc_read_yield_counters::SLEEPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[inline]
pub(crate) fn note_desc_read_retry_done(yielded: bool, slept: bool) {
    desc_read_yield_counters::RETRIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if yielded && !slept {
        desc_read_yield_counters::YIELD_SAVED_SLEEP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Emits one INFO summary line per run when `XIAOHU_DESC_READ_YIELD=1` has
/// handled contended reads (or once after the first 5 s window if none
/// occurred), and DEBUG totals on later 5 s windows.
pub(crate) fn maybe_log_desc_read_yield_summary() {
    use std::sync::atomic::Ordering::Relaxed;
    if !desc_read_yield() {
        return;
    }
    let ticks = desc_read_yield_counters::TICKS.fetch_add(1, Relaxed) + 1;
    let retries = desc_read_yield_counters::RETRIES.load(Relaxed);
    let yields = desc_read_yield_counters::YIELDS.load(Relaxed);
    let saved = desc_read_yield_counters::YIELD_SAVED_SLEEP.load(Relaxed);
    let sleeps = desc_read_yield_counters::SLEEPS.load(Relaxed);
    if retries == 0 && yields == 0 && sleeps == 0 && ticks < 2 {
        return;
    }
    if !desc_read_yield_counters::INFO_SAID.swap(true, Relaxed) {
        tracing::info!(
            retries,
            yields,
            yield_saved_sleep = saved,
            sleeps,
            "desc_read_yield: contended descriptor reader yield active (XIAOHU_DESC_READ_YIELD=1)"
        );
    } else if retries > 0 || yields > 0 || sleeps > 0 {
        tracing::debug!(
            retries,
            yields,
            yield_saved_sleep = saved,
            sleeps,
            "desc_read_yield: contended descriptor reader totals"
        );
    }
}

static STAND_PREFETCH: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_STAND_PREFETCH` (alias `VICTORY_STAND_PREFETCH`) on the
/// startup thread (default OFF).
///
/// When enabled on x86-64, table builds in `draw::State::stand` prefetch title
/// descriptor slots, published staging entries (`TABLE` / `PLACED_TABLE`), and
/// `PlacedCache` slots three entries ahead.
pub fn init_stand_prefetch() {
    env_bool_default_off_with_alias(
        &STAND_PREFETCH,
        "XIAOHU_STAND_PREFETCH",
        "VICTORY_STAND_PREFETCH",
        "prefetch descriptor slots and staged entries ahead in table builds",
    );
}

#[inline]
pub(crate) fn stand_prefetch() -> bool {
    STAND_PREFETCH.get().copied().unwrap_or(false)
}

mod stand_prefetch_counters {
    use std::sync::atomic::{AtomicBool, AtomicU64};

    pub(super) static BUILDS: AtomicU64 = AtomicU64::new(0);
    pub(super) static RING_BUILDS: AtomicU64 = AtomicU64::new(0);
    pub(super) static ENTRY_HINTS: AtomicU64 = AtomicU64::new(0);
    pub(super) static SLOT_HINTS: AtomicU64 = AtomicU64::new(0);
    pub(super) static PLACED_HINTS: AtomicU64 = AtomicU64::new(0);
    pub(super) static INFO_SAID: AtomicBool = AtomicBool::new(false);
}

#[inline]
pub(crate) fn note_stand_prefetch_build(ring: bool, entry_hints: u64, slot_hints: u64, placed_hints: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    stand_prefetch_counters::BUILDS.fetch_add(1, Relaxed);
    if ring {
        stand_prefetch_counters::RING_BUILDS.fetch_add(1, Relaxed);
    }
    if entry_hints != 0 {
        stand_prefetch_counters::ENTRY_HINTS.fetch_add(entry_hints, Relaxed);
    }
    if slot_hints != 0 {
        stand_prefetch_counters::SLOT_HINTS.fetch_add(slot_hints, Relaxed);
    }
    if placed_hints != 0 {
        stand_prefetch_counters::PLACED_HINTS.fetch_add(placed_hints, Relaxed);
    }
}

/// Emits one INFO summary line per run once `XIAOHU_STAND_PREFETCH=1` has
/// prefetched table builds (and DEBUG on later 5 s ticks).
pub(crate) fn maybe_log_stand_prefetch_summary() {
    use std::sync::atomic::Ordering::Relaxed;
    if !stand_prefetch() {
        return;
    }
    let builds = stand_prefetch_counters::BUILDS.load(Relaxed);
    if builds == 0 {
        return;
    }
    let ring_builds = stand_prefetch_counters::RING_BUILDS.load(Relaxed);
    let entry_hints = stand_prefetch_counters::ENTRY_HINTS.load(Relaxed);
    let slot_hints = stand_prefetch_counters::SLOT_HINTS.load(Relaxed);
    let placed_hints = stand_prefetch_counters::PLACED_HINTS.load(Relaxed);
    if !stand_prefetch_counters::INFO_SAID.swap(true, Relaxed) {
        tracing::info!(
            builds,
            ring_builds,
            entry_hints,
            slot_hints,
            placed_hints,
            "stand_prefetch: table build lookahead prefetch active (XIAOHU_STAND_PREFETCH=1)"
        );
    } else {
        tracing::debug!(
            builds,
            ring_builds,
            entry_hints,
            slot_hints,
            placed_hints,
            "stand_prefetch: table build lookahead prefetch totals"
        );
    }
}

static THIN_EARLY_LARGE: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_THIN_EARLY_LARGE` (alias `VICTORY_THIN_EARLY_LARGE`) on the
/// startup thread (default OFF).
///
/// When enabled alongside `XIAOHU_THIN_LISTS=1`, thin translator workers use a
/// bounded alternating lookahead (up to 8 speculative entries) to pick large
/// queued recordings (`>= 1536` remaining words and `>= 2x` front) early while
/// preserving FIFO fairness and never jumping ahead of demanded lists.
pub fn init_thin_early_large() {
    env_bool_default_off_with_alias(
        &THIN_EARLY_LARGE,
        "XIAOHU_THIN_EARLY_LARGE",
        "VICTORY_THIN_EARLY_LARGE",
        "bounded early pick of large speculative thin lists",
    );
}

#[inline]
pub(crate) fn thin_early_large() -> bool {
    THIN_EARLY_LARGE.get().copied().unwrap_or(false)
}

static THIN_TAIL_BOOST: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_THIN_TAIL_BOOST` (alias `VICTORY_THIN_TAIL_BOOST`) on the
/// startup thread (default OFF).
///
/// When enabled alongside `XIAOHU_THIN_LISTS=1`, temporarily raises the OS
/// priority of a single thin translator worker by one step after the submitting
/// thread stalls >= 5 ms waiting on that same worker/recording, restoring it
/// before the worker leaves the recording.
pub fn init_thin_tail_boost() {
    env_bool_default_off_with_alias(
        &THIN_TAIL_BOOST,
        "XIAOHU_THIN_TAIL_BOOST",
        "VICTORY_THIN_TAIL_BOOST",
        "temporarily boost one stalled thin translator worker after a 5 ms submit wait",
    );
}

#[inline]
pub(crate) fn thin_tail_boost() -> bool {
    THIN_TAIL_BOOST.get().copied().unwrap_or(false)
}

mod stream_fast_counters {
    use std::sync::atomic::{AtomicBool, AtomicU64};

    pub(super) static DIRECT_MIP_READS: AtomicU64 = AtomicU64::new(0);
    pub(super) static DIRECT_MIP_BYTES: AtomicU64 = AtomicU64::new(0);
    pub(super) static MASK_COMPLETIONS: AtomicU64 = AtomicU64::new(0);
    pub(super) static MASK_PIECES: AtomicU64 = AtomicU64::new(0);
    pub(super) static ZLIB_DIRECT_RETRIES: AtomicU64 = AtomicU64::new(0);
    pub(super) static ZLIB_DIRECT_RECOVERED: AtomicU64 = AtomicU64::new(0);
    pub(super) static INFO_SAID: AtomicBool = AtomicBool::new(false);
}

#[inline]
pub fn note_stream_fast_direct_mip_read(bytes: u64) {
    stream_fast_counters::DIRECT_MIP_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    stream_fast_counters::DIRECT_MIP_BYTES.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
}

#[inline]
pub fn note_stream_fast_mask_completion(pieces: u64) {
    stream_fast_counters::MASK_COMPLETIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    stream_fast_counters::MASK_PIECES.fetch_add(pieces, std::sync::atomic::Ordering::Relaxed);
}

#[inline]
pub fn note_stream_fast_zlib_direct_retry(recovered: bool) {
    stream_fast_counters::ZLIB_DIRECT_RETRIES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if recovered {
        stream_fast_counters::ZLIB_DIRECT_RECOVERED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Emits one INFO summary line per run once `XIAOHU_STREAM_FAST` has handled
/// streaming work (and DEBUG on later ticks), proving the fast paths ran with
/// live counts.
pub fn maybe_log_stream_fast_summary() {
    use std::sync::atomic::Ordering::Relaxed;
    if !stream_fast() {
        return;
    }
    let direct_reads = stream_fast_counters::DIRECT_MIP_READS.load(Relaxed);
    let mask_completions = stream_fast_counters::MASK_COMPLETIONS.load(Relaxed);
    let zlib_retries = stream_fast_counters::ZLIB_DIRECT_RETRIES.load(Relaxed);
    if direct_reads == 0 && mask_completions == 0 && zlib_retries == 0 {
        return;
    }
    let direct_mb = stream_fast_counters::DIRECT_MIP_BYTES.load(Relaxed) as f64 / (1024.0 * 1024.0);
    let mask_pieces = stream_fast_counters::MASK_PIECES.load(Relaxed);
    let zlib_recovered = stream_fast_counters::ZLIB_DIRECT_RECOVERED.load(Relaxed);
    if !stream_fast_counters::INFO_SAID.swap(true, Relaxed) {
        tracing::info!(
            direct_mip_reads = direct_reads,
            direct_mip_mb = format_args!("{direct_mb:.1}"),
            mask_completions,
            mask_pieces,
            zlib_direct_retries = zlib_retries,
            zlib_direct_recovered = zlib_recovered,
            "stream_fast: streaming I/O fast paths active (XIAOHU_STREAM_FAST=1)"
        );
    } else {
        tracing::debug!(
            direct_mip_reads = direct_reads,
            direct_mip_mb = format_args!("{direct_mb:.1}"),
            mask_completions,
            mask_pieces,
            zlib_direct_retries = zlib_retries,
            zlib_direct_recovered = zlib_recovered,
            "stream_fast: streaming I/O fast paths totals"
        );
    }
}

static ASYNC_PAGING: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_ASYNC_PAGING` once at startup (default ON since 3.2.4;
/// `XIAOHU_ASYNC_PAGING=0` restores the 3.2.3 frame-path residency work).
///
/// When enabled, moves WDDM `SetResidencyPriority` hints to a batched
/// background residency thread, moves streamed-arena `VirtualFree(MEM_DECOMMIT)`
/// off the pager lock onto a bounded background decommit thread, and moves
/// per-frame DXGI/commit budget polling (`cardmem::look`) off the frame path.
pub fn init_async_paging() {
    env_bool(
        &ASYNC_PAGING,
        "XIAOHU_ASYNC_PAGING",
        "move residency priorities, arena decommits, and budget checks off the frame path",
    );
}

#[inline]
pub fn async_paging() -> bool {
    ASYNC_PAGING.get().copied().unwrap_or(false)
}
static FENCE_WAKE_DIRECT: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_FENCE_WAKE_DIRECT` on the startup thread (default OFF).
///
/// When enabled, every fence publication (including bottom-of-pipe writes into
/// a fence's GPU address) wakes `WaitOnAddress`, `Condvar`, and event waiters
/// directly with `SeqCst` ordering, the title fence wait hook stops relying on
/// its 25 ms safety timeout and counts missed wakes, and targeted null-event
/// fence waits see signals already in hand on the relay thread instead of
/// draining unrelated flights.
pub fn init_fence_wake_direct() {
    env_bool_default_off(
        &FENCE_WAKE_DIRECT,
        "XIAOHU_FENCE_WAKE_DIRECT",
        "direct fence signal wakes, in-hand targeted wait, and missed-wake counting",
    );
}

#[inline]
pub fn fence_wake_direct() -> bool {
    FENCE_WAKE_DIRECT.get().copied().unwrap_or(false)
}
static PIPELINE_AHEAD: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_PIPELINE_AHEAD` on the startup thread (default OFF).
///
/// When enabled, starts saved-manifest warmup right after host device and
/// render-phase hook setup (before DLSS init and title boot), prioritizes
/// previously-drawn manifest entries for warm residency, builds world-load and
/// newly created/bound in-play pipelines on worker threads ahead of first draw,
/// warms worker-built mesh pipelines off the frame thread, and parallelizes
/// cold two-stage shader translation. Never skips or alters any draw.
pub fn init_pipeline_ahead() {
    env_bool_default_off(
        &PIPELINE_AHEAD,
        "XIAOHU_PIPELINE_AHEAD",
        "warm manifest pipelines early, build ahead on workers, and pre-warm mesh binds",
    );
}

#[inline]
pub fn pipeline_ahead() -> bool {
    PIPELINE_AHEAD.get().copied().unwrap_or(false)
}

/// Minimum reported DXGI dedicated VRAM in MiB (`7 GiB`) for enabling strict
/// alias-pool sharing by default.
///
/// Covers real 8 GB+ GPUs whose DXGI `DedicatedVideoMemory` reports slightly
/// below `8,192 MiB` after WDDM reservation (e.g. ~7,899–8,016 MiB on NVIDIA
/// 8 GB cards, ~8,151 MiB on AMD 8 GB cards), while keeping <= 6 GB GPUs
/// (at most `6,144 MiB`) and unknown/UMA adapters on the previous any-page
/// overlap until tested.
pub const ALIAS_SHARE_STRICT_MIN_VRAM_MB: u64 = 7_168;

/// Reason the effective `XIAOHU_ALIAS_SHARE_STRICT` setting was chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AliasShareStrictReason {
    /// Explicitly forced on or off via `XIAOHU_ALIAS_SHARE_STRICT` / `VICTORY_ALIAS_SHARE_STRICT`.
    EnvOverride,
    /// Automatically enabled because the host card has >= 8 GB dedicated VRAM.
    CardVramAtLeast8Gb,
    /// Automatically kept off because the host card has <= 6 GB dedicated VRAM.
    CardVramUnder8Gb,
    /// Automatically kept off because the host card's dedicated VRAM size is unknown.
    CardVramUnknown,
}

impl AliasShareStrictReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EnvOverride => "env override",
            Self::CardVramAtLeast8Gb => "default on (>= 8 GB dedicated VRAM)",
            Self::CardVramUnder8Gb => "default off (<= 6 GB dedicated VRAM)",
            Self::CardVramUnknown => "default off (dedicated VRAM unknown)",
        }
    }
}

/// Pure decision table for `XIAOHU_ALIAS_SHARE_STRICT`:
/// - `Some(false)` (`=0`/`off`/`false`/`no`) turns strict sharing off everywhere.
/// - `Some(true)` (`=1`/`on`/`true`/`yes`) forces strict sharing on everywhere.
/// - `None` (unset / blank / `auto`) enables strict sharing on cards with
///   >= 8 GB dedicated VRAM (`>= ALIAS_SHARE_STRICT_MIN_VRAM_MB`) and keeps the
///   3.2.4 any-shared-page behaviour at <= 6 GB or when VRAM is unknown.
pub const fn decide_alias_share_strict(
    env_override: Option<bool>,
    dedicated_vram_mb: Option<u64>,
) -> (bool, AliasShareStrictReason) {
    match env_override {
        Some(on) => (on, AliasShareStrictReason::EnvOverride),
        None => match dedicated_vram_mb {
            Some(mb) if mb >= ALIAS_SHARE_STRICT_MIN_VRAM_MB => {
                (true, AliasShareStrictReason::CardVramAtLeast8Gb)
            }
            Some(mb) if mb > 0 => (false, AliasShareStrictReason::CardVramUnder8Gb),
            _ => (false, AliasShareStrictReason::CardVramUnknown),
        },
    }
}

/// What the value of a switch says that also takes `auto`, for the default the
/// card gives it: `None` for `auto`, a blank value and (named in the log) any
/// word that is no switch word.
fn asked_or_auto(name: &str, value: &std::ffi::OsStr) -> Option<bool> {
    let auto = value
        .to_str()
        .is_some_and(|v| xiaohu_core::switch::unquoted(v).eq_ignore_ascii_case("auto"));
    if auto { None } else { xiaohu_core::switch::asked_in(name, Some(value)) }
}

/// Parses `XIAOHU_ALIAS_SHARE_STRICT` (or legacy `VICTORY_ALIAS_SHARE_STRICT`).
///
/// A non-empty primary value takes precedence over the legacy alias. Recognises
/// `1`/`true`/`on`/`yes` (`Some(true)`), `0`/`false`/`off`/`no` (`Some(false)`),
/// and `auto` (`None`, without warning). Unset, blank, or unrecognised values
/// return `None` (with a warning on unrecognised words) so the automatic VRAM
/// rule applies.
fn parse_alias_share_strict_override(
    primary: Option<&std::ffi::OsStr>,
    alias: Option<&std::ffi::OsStr>,
) -> Option<bool> {
    let non_empty = |v: &&std::ffi::OsStr| v.to_str().is_none_or(|s| !s.trim().is_empty());
    let (name, value) = if let Some(v) = primary.filter(non_empty) {
        ("XIAOHU_ALIAS_SHARE_STRICT", v)
    } else if let Some(v) = alias.filter(non_empty) {
        ("VICTORY_ALIAS_SHARE_STRICT", v)
    } else {
        return None;
    };
    asked_or_auto(name, value)
}

fn read_alias_share_strict_override() -> Option<bool> {
    parse_alias_share_strict_override(
        std::env::var_os("XIAOHU_ALIAS_SHARE_STRICT").as_deref(),
        std::env::var_os("VICTORY_ALIAS_SHARE_STRICT").as_deref(),
    )
}

static ALIAS_SHARE_STRICT_OVERRIDE: OnceLock<Option<bool>> = OnceLock::new();
static ALIAS_SHARE_STRICT: OnceLock<bool> = OnceLock::new();

/// Read and latch `XIAOHU_ALIAS_SHARE_STRICT` (alias `VICTORY_ALIAS_SHARE_STRICT`)
/// on the startup thread so worker threads never touch the process environment.
///
/// The final effective decision (and its once-only info log with the card size)
/// is latched in [`resolve_alias_share_strict`] once the D3D12 host adapter is
/// created.
pub fn init_alias_share_strict() {
    let _ = ALIAS_SHARE_STRICT_OVERRIDE.get_or_init(read_alias_share_strict_override);
}

/// Latch and log (once, with the card's dedicated VRAM size) the effective
/// `XIAOHU_ALIAS_SHARE_STRICT` decision for this run.
///
/// Default ON for cards with >= 8 GB dedicated VRAM (`>= 7,168 MiB` reported by
/// DXGI, preventing partial-page clobbering that caused car reflection flicker),
/// default OFF at <= 6 GB or unknown VRAM until tested; `=0` turns it off
/// everywhere, `=1` forces it on everywhere.
pub fn resolve_alias_share_strict(dedicated_vram_mb: Option<u64>) -> bool {
    *ALIAS_SHARE_STRICT.get_or_init(|| {
        let env_override = *ALIAS_SHARE_STRICT_OVERRIDE.get_or_init(read_alias_share_strict_override);
        let (on, reason) = decide_alias_share_strict(env_override, dedicated_vram_mb);
        tracing::info!(
            on,
            reason = reason.as_str(),
            card_vram_mb = dedicated_vram_mb.unwrap_or(0),
            min_vram_mb = ALIAS_SHARE_STRICT_MIN_VRAM_MB,
            "perf: strict alias-pool sharing (all pages of smaller member) (XIAOHU_ALIAS_SHARE_STRICT)"
        );
        on
    })
}

#[inline]
pub fn alias_share_strict() -> bool {
    if let Some(&on) = ALIAS_SHARE_STRICT.get() {
        return on;
    }
    ALIAS_SHARE_STRICT_OVERRIDE
        .get()
        .copied()
        .flatten()
        .unwrap_or(false)
}

static ALIAS_SHARE_NARROW: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_ALIAS_SHARE_NARROW` (alias `VICTORY_ALIAS_SHARE_NARROW`)
/// on the startup thread (default OFF).
///
/// When enabled and `XIAOHU_ALIAS_SHARE` is active, narrows strict
/// all-pages-of-smaller-member alias-pool sharing to the HDR colour,
/// reflection, volumetric, and packed-radiance (`R9G9B9E5`-in-`R32_UINT` UAV)
/// textures that can clobber cross-frame/multi-pass live data under
/// partial-page overlap (plus mutual-full-page isolation for the shoreline
/// `RGBA32F` UAV / `R11G11B10_FLOAT` RT+UAV pair), while allowing
/// any-shared-page overlap for transient buffers, depth/shadow maps, G-buffer,
/// and mask textures to reclaim most of strict sharing's VRAM overhead.
pub fn init_alias_share_narrow() {
    env_bool_default_off_with_alias(
        &ALIAS_SHARE_NARROW,
        "XIAOHU_ALIAS_SHARE_NARROW",
        "VICTORY_ALIAS_SHARE_NARROW",
        "narrow alias-pool strict sharing (HDR colour/reflection/packed-radiance targets only)",
    );
}

#[inline]
pub fn alias_share_narrow() -> bool {
    ALIAS_SHARE_NARROW.get().copied().unwrap_or(false)
}

static ALIAS_SHARE_BY_NEED: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_ALIAS_SHARE_BY_NEED` (alias `VICTORY_ALIAS_SHARE_BY_NEED`)
/// on the startup thread (default OFF).
///
/// When enabled, on a discrete NVIDIA card on native Windows whose budget is
/// at or above the card rule's line and under 16 GiB (in practice a 16 GB
/// card), a placement of the alias pool whose members would take over a
/// fifth (20 %) of the budget with memory of their own each shares host memory
/// anyway, always under the strict all-pages rule (as
/// `XIAOHU_ALIAS_SHARE_STRICT=1`, whatever that switch says). An explicit
/// `XIAOHU_ALIAS_SHARE` decides first.
pub fn init_alias_share_by_need() {
    env_bool_default_off_with_alias(
        &ALIAS_SHARE_BY_NEED,
        "XIAOHU_ALIAS_SHARE_BY_NEED",
        "VICTORY_ALIAS_SHARE_BY_NEED",
        "alias-pool sharing by need on larger NVIDIA cards (strict all-pages rule)",
    );
}

#[inline]
pub fn alias_share_by_need() -> bool {
    ALIAS_SHARE_BY_NEED.get().copied().unwrap_or(false)
}

static CARDMEM_FAST_LOWER: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_CARDMEM_FAST_LOWER` (alias `VICTORY_CARDMEM_FAST_LOWER`)
/// on the startup thread (default OFF).
///
/// When enabled, `cardmem`'s streaming pressure uses a 3x faster recovery
/// window (150 calm frames vs 450), a smoother per-band drop curve that
/// changes each band by at most 1 mip per step while keeping the nearest band
/// untouched through level 2, a two-tier card pressure floor (level 2 in the
/// `(target, budget]` margin, up to level 4 on sustained hard budget overruns
/// to relieve WDDM paging), and confirms card-room recovery even while the
/// streaming pool cache stays >= 90% full.
pub fn init_cardmem_fast_lower() {
    env_bool_default_off_with_alias(
        &CARDMEM_FAST_LOWER,
        "XIAOHU_CARDMEM_FAST_LOWER",
        "VICTORY_CARDMEM_FAST_LOWER",
        "faster card-memory pressure recovery and near-budget curve",
    );
}

#[inline]
pub fn cardmem_fast_lower() -> bool {
    CARDMEM_FAST_LOWER.get().copied().unwrap_or(false)
}

static ALIAS_INIT: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_ALIAS_INIT` (alias `VICTORY_ALIAS_INIT`) on the startup
/// thread (default OFF).
///
/// When enabled and `XIAOHU_ALIAS_SHARE` is active, each texture placed in an
/// alias-pool heap is discard-initialised (`UNDEFINED` -> initial layout with
/// `DISCARD`) ahead of its first use, ordered without clobbering overlapping
/// live pool members and synchronised across graphics/compute queues.
pub fn init_alias_init() {
    env_bool_default_off_with_alias(
        &ALIAS_INIT,
        "XIAOHU_ALIAS_INIT",
        "VICTORY_ALIAS_INIT",
        "discard-initialise placed alias-pool textures before first use",
    );
}

#[inline]
pub fn alias_init() -> bool {
    ALIAS_INIT.get().copied().unwrap_or(false)
}

static ALIAS_REFRESH_EPOCH: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_ALIAS_REFRESH_EPOCH` (alias `VICTORY_ALIAS_REFRESH_EPOCH`)
/// on the startup thread (default ON).
///
/// When enabled, `texture::alias` tracks each source texture's per-list write
/// generation and refreshes cross-format alias copies even if an intervening
/// read (or another alias of the same source) reset the source's last-use
/// class back to read. Set `0` to restore the previous last-use-only refresh
/// check.
pub fn init_alias_refresh_epoch() {
    env_bool_with_alias(
        &ALIAS_REFRESH_EPOCH,
        "XIAOHU_ALIAS_REFRESH_EPOCH",
        "VICTORY_ALIAS_REFRESH_EPOCH",
        "refresh cross-format texture aliases after source writes (per-list write epoch)",
    );
}

#[inline]
pub fn alias_refresh_epoch() -> bool {
    ALIAS_REFRESH_EPOCH.get().copied().unwrap_or(true)
}

static POOL_PACK: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_POOL_PACK` (alias `VICTORY_POOL_PACK`) on the startup
/// thread (default OFF).
///
/// When enabled and `XIAOHU_ALIAS_SHARE` is active, runs multiple
/// deterministic alias-pool bin-packing strategies (size, physical-page hint,
/// alignment, share degree, address, and compatibility-preserving best-fit)
/// under the exact same pairwise overlap safety matrix (`XIAOHU_ALIAS_SHARE_STRICT`
/// / `XIAOHU_ALIAS_SHARE_NARROW` / legacy any-page) and picks the layout with
/// the smallest rounded host heap footprint. Exact old packing when off.
pub fn init_pool_pack() {
    env_bool_default_off_with_alias(
        &POOL_PACK,
        "XIAOHU_POOL_PACK",
        "VICTORY_POOL_PACK",
        "multi-strategy deterministic alias-pool bin packing",
    );
}

#[inline]
pub fn pool_pack() -> bool {
    POOL_PACK.get().copied().unwrap_or(false)
}

static SMALL_TEX_ALIGN: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_SMALL_TEX_ALIGN` (alias `VICTORY_SMALL_TEX_ALIGN`) on the
/// startup thread (default OFF).
///
/// When enabled, eligible small non-RT, non-DS textures placed in alias-pool
/// heaps (`crate::poolheap`) probe `D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT`
/// (4 KiB) via `GetResourceAllocationInfo` and pack on 4 KiB boundaries when
/// the device agrees and reduces allocation size. Exact 64 KiB placement when off.
pub fn init_small_tex_align() {
    env_bool_default_off_with_alias(
        &SMALL_TEX_ALIGN,
        "XIAOHU_SMALL_TEX_ALIGN",
        "VICTORY_SMALL_TEX_ALIGN",
        "4 KiB small-resource placement alignment for eligible alias-pool textures",
    );
}

#[inline]
pub fn small_tex_align() -> bool {
    SMALL_TEX_ALIGN.get().copied().unwrap_or(false)
}

static LAZY_DEPTH_TWINS: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_LAZY_DEPTH_TWINS` (alias `VICTORY_LAZY_DEPTH_TWINS`) on
/// the startup thread (default OFF).
///
/// When enabled, depth-stencil textures created with `ALLOW_UNORDERED_ACCESS`
/// defer allocating their colour/depth-plane UAV twin resources until first
/// actual UAV view creation, legacy UAV barrier, or transition into
/// `LAYOUT_UNORDERED_ACCESS`, instead of allocating them eagerly alongside
/// every host depth texture.
pub fn init_lazy_depth_twins() {
    env_bool_default_off_with_alias(
        &LAZY_DEPTH_TWINS,
        "XIAOHU_LAZY_DEPTH_TWINS",
        "VICTORY_LAZY_DEPTH_TWINS",
        "lazy depth-buffer UAV twin allocation",
    );
}

#[inline]
pub fn lazy_depth_twins() -> bool {
    LAZY_DEPTH_TWINS.get().copied().unwrap_or(false)
}

static FULL_VIEW_CLEAR: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_FULL_VIEW_CLEAR` (alias `VICTORY_FULL_VIEW_CLEAR`) on
/// the startup thread (default OFF).
///
/// When enabled: (1) full-texture single-rect `ClearRenderTargetView` /
/// `ClearDepthStencilView` calls on 1-mip 2D textures pass `None` so D3D12
/// drivers can use hardware fast clears; (2) each command list tracks up to 8
/// synchronized `(depth, twin)` pairs and invalidates per resource on writes
/// to avoid redundant depth<->twin GPU copies.
pub fn init_full_view_clear() {
    env_bool_default_off_with_alias(
        &FULL_VIEW_CLEAR,
        "XIAOHU_FULL_VIEW_CLEAR",
        "VICTORY_FULL_VIEW_CLEAR",
        "full-view clear normalization and multi-pair depth-twin sync tracking",
    );
}

#[inline]
pub fn full_view_clear() -> bool {
    FULL_VIEW_CLEAR.get().copied().unwrap_or(false)
}

static SCOPED_BARRIERS: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_SCOPED_BARRIERS` (alias `VICTORY_SCOPED_BARRIERS`) on the
/// startup thread (default OFF).
///
/// When enabled, replaces global `SYNC_ALL` / NULL-UAV drains with
/// resource-scoped buffer/texture/UAV barriers (card copies, indirect clamps,
/// depth-twin UAV sync, readback/compare/prelude/card-constants UAV sync,
/// narrow layout-compatible bracket sync/access, and internal buffer-only
/// ambient/reflection UAV waits) and coalesces duplicate/subsumed global
/// barriers and consecutive same-resource texture subresource runs within a
/// barrier call. When off, emits the exact previous command stream.
pub fn init_scoped_barriers() {
    env_bool_default_off_with_alias(
        &SCOPED_BARRIERS,
        "XIAOHU_SCOPED_BARRIERS",
        "VICTORY_SCOPED_BARRIERS",
        "resource-scoped barriers and within-call barrier coalescing",
    );
}

#[inline]
pub fn scoped_barriers() -> bool {
    SCOPED_BARRIERS.get().copied().unwrap_or(false)
}

static BARRIER_DROP_COVERED: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_BARRIER_DROP_COVERED` (alias `VICTORY_BARRIER_DROP_COVERED`)
/// on the startup thread (default OFF).
///
/// When enabled, omits completely empty title command lists and barrier-only
/// command lists (enhanced global barriers alone, or resubmitted title sync
/// lists) whose global barriers are already covered by an adjacent kept list's
/// trailing or leading barriers in the same `ExecuteCommandLists` submission
/// group on the same queue. Lists with any GPU work, texture/legacy/scoped
/// barriers, fence signals, or layer passes are never dropped.
pub fn init_barrier_drop_covered() {
    env_bool_default_off_with_alias(
        &BARRIER_DROP_COVERED,
        "XIAOHU_BARRIER_DROP_COVERED",
        "VICTORY_BARRIER_DROP_COVERED",
        "drop empty and covered barrier-only command lists within ExecuteCommandLists groups",
    );
}

#[inline]
pub fn barrier_drop_covered() -> bool {
    BARRIER_DROP_COVERED.get().copied().unwrap_or(false)
}

static INDIRECT_COALESCE: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_INDIRECT_COALESCE` (alias `VICTORY_INDIRECT_COALESCE`) on
/// the startup thread (default OFF).
///
/// When enabled, coalesces consecutive compatible uncounted indirect mesh draws
/// (`ExecuteIndirect` with `DISPATCH_MESH`, `pCountBuffer == NULL`) over a
/// contiguous argument range in the same host buffer when no effective pipeline
/// or binding state changed between them into one multi-draw `ExecuteIndirect`.
pub fn init_indirect_coalesce() {
    env_bool_default_off_with_alias(
        &INDIRECT_COALESCE,
        "XIAOHU_INDIRECT_COALESCE",
        "VICTORY_INDIRECT_COALESCE",
        "coalesce adjacent compatible uncounted indirect mesh draws into one ExecuteIndirect",
    );
}

#[inline]
pub fn indirect_coalesce() -> bool {
    INDIRECT_COALESCE.get().copied().unwrap_or(false)
}

static BARRIER_DIRTY_STAGES: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_BARRIER_DIRTY_STAGES` (alias `VICTORY_BARRIER_DIRTY_STAGES`)
/// on the startup thread (default OFF).
///
/// When enabled, tracks which pipeline stages actually executed on each host
/// command list since the last global barrier flush, narrowing redundant
/// `SyncBefore` scopes on enhanced global and texture barriers and dropping
/// global barriers already satisfied since the last write.
pub fn init_barrier_dirty_stages() {
    env_bool_default_off_with_alias(
        &BARRIER_DIRTY_STAGES,
        "XIAOHU_BARRIER_DIRTY_STAGES",
        "VICTORY_BARRIER_DIRTY_STAGES",
        "prune enhanced barrier source stages using per-list dirty stage tracking",
    );
}

#[inline]
pub fn barrier_dirty_stages() -> bool {
    BARRIER_DIRTY_STAGES.get().copied().unwrap_or(false)
}

static INDIRECT_CLAMP_NARROW: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_INDIRECT_CLAMP_NARROW` (alias `VICTORY_INDIRECT_CLAMP_NARROW`)
/// on the startup thread (default OFF).
///
/// When enabled, narrows title buffer barriers that solely feed `EXECUTE_INDIRECT`
/// (and our indirect-argument clamp compute reads) to buffer-writing stages only
/// (`ALL_SHADING | COPY | CLEAR_UAV` on direct lists, `COMPUTE_SHADING | COPY |
/// CLEAR_UAV` on compute lists — skipping color/depth attachment and RTAS drains),
/// and uses a resource-scoped `D3D12_BUFFER_BARRIER` on the clamp scratch buffer
/// after `record_clamp_at` / batch clamp / mesh sanitizer dispatches.
pub fn init_indirect_clamp_narrow() {
    env_bool_default_off_with_alias(
        &INDIRECT_CLAMP_NARROW,
        "XIAOHU_INDIRECT_CLAMP_NARROW",
        "VICTORY_INDIRECT_CLAMP_NARROW",
        "narrow barriers around indirect-argument clamp compute passes",
    );
}

#[inline]
pub fn indirect_clamp_narrow() -> bool {
    INDIRECT_CLAMP_NARROW.get().copied().unwrap_or(false)
}

static BARRIER_NARROW_BUFFERS: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_BARRIER_NARROW_BUFFERS` (alias `VICTORY_BARRIER_NARROW_BUFFERS`)
/// on the startup thread (default OFF).
///
/// When enabled, narrows over-broad `SYNC_ALL` / `ACCESS_COMMON` masks on title
/// `GROUP_BUFFER` barriers (including single-sided `SYNC_NONE` acquire/release
/// promotions and explicit `SYNC_ALL` buffer transitions) to buffer-capable
/// pipeline stages and known buffer accesses, narrows terminal `SYNC_NONE`
/// texture barriers on single-purpose layouts via `layout_sync_access`, and
/// coalesces duplicate/subsumed global barriers within each `Barrier` call
/// (respecting `XIAOHU_BARRIER_KEEP_INDIRECT_READS`).
pub fn init_barrier_narrow_buffers() {
    env_bool_default_off_with_alias(
        &BARRIER_NARROW_BUFFERS,
        "XIAOHU_BARRIER_NARROW_BUFFERS",
        "VICTORY_BARRIER_NARROW_BUFFERS",
        "narrow over-broad SYNC_ALL/ACCESS_COMMON masks on buffer and terminal texture barriers",
    );
}

#[inline]
pub fn barrier_narrow_buffers() -> bool {
    BARRIER_NARROW_BUFFERS.get().copied().unwrap_or(false)
}

static RT_SHADOW_PRODUCT: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_RT_SHADOW_PRODUCT` (alias `VICTORY_RT_SHADOW_PRODUCT`) on
/// the startup thread (default OFF).
///
/// When enabled, installs the local-light RT shadow unpack and product-mode
/// composite pass (combining primary 6-bit sqrt RT local shadows with the
/// secondary hair/non-BVH shadow layer via multiplicative transmittance and
/// shadowed OOB tile fallback). Only takes effect when `rt_local_shadows` is
/// enabled in title settings; when off, zero title bytes are patched.
pub fn init_rt_shadow_product() {
    env_bool_default_off_with_alias(
        &RT_SHADOW_PRODUCT,
        "XIAOHU_RT_SHADOW_PRODUCT",
        "VICTORY_RT_SHADOW_PRODUCT",
        "local-light RT shadow unpack and product-mode composite",
    );
}

#[inline]
pub fn rt_shadow_product() -> bool {
    RT_SHADOW_PRODUCT.get().copied().unwrap_or(false)
}

static THIN_POOL_SPLIT_INIT: OnceLock<bool> = OnceLock::new();
static THIN_POOL_SPLIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Resolve `XIAOHU_THIN_POOL_SPLIT` (alias `VICTORY_THIN_POOL_SPLIT`) on the
/// startup thread (default OFF).
///
/// When enabled, splits the idle host-list free pool (`list.rs`) and the
/// thin-list stream-block free pool (`list/thin.rs`) into independent
/// per-queue-type (`[direct, compute]`) mutexes so direct and compute
/// recording/submission/landing threads never contend on one shared pool lock.
pub fn init_thin_pool_split() {
    let on = env_bool_default_off_with_alias(
        &THIN_POOL_SPLIT_INIT,
        "XIAOHU_THIN_POOL_SPLIT",
        "VICTORY_THIN_POOL_SPLIT",
        "split idle host-list and thin-list block pools by queue type",
    );
    THIN_POOL_SPLIT.store(on, std::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn thin_pool_split() -> bool {
    THIN_POOL_SPLIT.load(std::sync::atomic::Ordering::Relaxed)
}

static TABLE_WORD_INTERN_INIT: OnceLock<bool> = OnceLock::new();
static TABLE_WORD_INTERN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Resolve `XIAOHU_TABLE_WORD_INTERN` (alias `VICTORY_TABLE_WORD_INTERN`) on
/// the startup thread (default OFF).
///
/// When enabled, interning of identical immutable `8..=1024`-word descriptor
/// table payloads in a single append-only 4 MiB GPU upload page avoids
/// repeated per-list scratch allocations and write-combined copies across
/// command lists and frames. Uses non-blocking `try_lock` on the hot path and
/// releases the page under VRAM pressure.
pub fn init_table_word_intern() {
    let on = env_bool_default_off_with_alias(
        &TABLE_WORD_INTERN_INIT,
        "XIAOHU_TABLE_WORD_INTERN",
        "VICTORY_TABLE_WORD_INTERN",
        "intern identical immutable descriptor-table word payloads in a resident upload page",
    );
    TABLE_WORD_INTERN.store(on, std::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn table_word_intern() -> bool {
    TABLE_WORD_INTERN.load(std::sync::atomic::Ordering::Relaxed)
}

static WARM_SIBLINGS_INIT: OnceLock<bool> = OnceLock::new();
static WARM_SIBLINGS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Resolve `XIAOHU_WARM_SIBLINGS` (alias `VICTORY_WARM_SIBLINGS`) on the
/// startup thread (default OFF).
///
/// When enabled, warms bounded sibling graphics pipelines that share the exact
/// shader stages and geometry/MSAA invariant of drawn/created pipelines
/// (differing only in blend, depth-stencil, render-target, or rasterizer state)
/// at strictly lowest background priority so draw-waiting pipelines are never
/// delayed.
pub fn init_warm_siblings() {
    let on = env_bool_default_off_with_alias(
        &WARM_SIBLINGS_INIT,
        "XIAOHU_WARM_SIBLINGS",
        "VICTORY_WARM_SIBLINGS",
        "warm bounded sibling graphics pipeline state variants in the background",
    );
    WARM_SIBLINGS.store(on, std::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn warm_siblings() -> bool {
    WARM_SIBLINGS.load(std::sync::atomic::Ordering::Relaxed)
}

static TEX_REFILL_DEDUP_INIT: OnceLock<bool> = OnceLock::new();
static TEX_REFILL_DEDUP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Resolve `XIAOHU_TEX_REFILL_DEDUP` (alias `VICTORY_TEX_REFILL_DEDUP`) on the
/// startup thread (default OFF).
///
/// When enabled, retains a bounded (64 MiB max, pressure-evicted) exact raw
/// byte snapshot of non-mip-handle event textures (`4 KiB..=8 MiB`). Identical
/// refills skip CPU detiling and GPU uploads after exact byte-for-byte
/// verification; refills where only finer mips changed skip the provably
/// identical coarse-mip byte prefix while preserving strict submission-order
/// (`A -> B -> A`) correctness.
pub fn init_tex_refill_dedup() {
    let on = env_bool_default_off_with_alias(
        &TEX_REFILL_DEDUP_INIT,
        "XIAOHU_TEX_REFILL_DEDUP",
        "VICTORY_TEX_REFILL_DEDUP",
        "exact event-texture refill deduplication and unchanged coarse-mip prefix skip",
    );
    TEX_REFILL_DEDUP.store(on, std::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn tex_refill_dedup() -> bool {
    TEX_REFILL_DEDUP.load(std::sync::atomic::Ordering::Relaxed)
}

static VRAM_WATERMARKS_INIT: OnceLock<bool> = OnceLock::new();
static VRAM_WATERMARKS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Resolve `XIAOHU_VRAM_WATERMARKS` (alias `VICTORY_VRAM_WATERMARKS`) on the
/// startup thread (default OFF).
///
/// When enabled, `cardmem` publishes two lock-free VRAM pressure watermarks
/// (`trim_pressure` with 256 MiB hysteresis around `target` and `low_reserve`
/// at `< 1024 MiB` / `>= 1280 MiB` headroom) computed from DXGI budget and
/// usage so existing idle trimmers (`staging`, `mips`, `sparse`, `heaps`,
/// `dlssfg`, `resident_words`, `texevents_versions`) coordinate reclamation
/// without taking `cardmem::LOOK` or deciding independently.
pub fn init_vram_watermarks() {
    let on = env_bool_default_off_with_alias(
        &VRAM_WATERMARKS_INIT,
        "XIAOHU_VRAM_WATERMARKS",
        "VICTORY_VRAM_WATERMARKS",
        "lock-free two-level VRAM pressure watermarks for coordinated idle trimming",
    );
    VRAM_WATERMARKS.store(on, std::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn vram_watermarks() -> bool {
    VRAM_WATERMARKS.load(std::sync::atomic::Ordering::Relaxed)
}

static FG_COMPACT_INIT: OnceLock<bool> = OnceLock::new();
static FG_COMPACT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Resolve `XIAOHU_FG_COMPACT` (alias `VICTORY_FG_COMPACT`) on the startup
/// thread (default OFF).
///
/// When enabled, reduces frame-generation VRAM overhead with zero pacing or
/// picture impact: evicts idle mismatched input-copy slots immediately, trims
/// idle input-copy ring slots down to one matching spare under VRAM pressure
/// (or zero while FG is paused/off), shares the title HUD-less render target
/// with Streamline overlay exclusion when both paths need one, lazily sizes
/// the title HUD-less ring, and retires idle Streamline overlay HUD-less
/// textures after overlays close. Exact old behaviour when off.
pub fn init_fg_compact() {
    let on = env_bool_default_off_with_alias(
        &FG_COMPACT_INIT,
        "XIAOHU_FG_COMPACT",
        "VICTORY_FG_COMPACT",
        "frame-generation input-copy compaction, pressure trimming, and shared HUD-less target",
    );
    FG_COMPACT.store(on, std::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn fg_compact() -> bool {
    FG_COMPACT.load(std::sync::atomic::Ordering::Relaxed)
}

static TWIN_SCRATCH_INIT: OnceLock<bool> = OnceLock::new();
static TWIN_SCRATCH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Resolve `XIAOHU_TWIN_SCRATCH` (alias `VICTORY_TWIN_SCRATCH`) on the startup
/// thread (default OFF).
///
/// When enabled, multi-slice depth-stencil UAV twins allocate their stencil
/// copy scratch buffer for one array slice (`MipLevels` footprints) instead of
/// `MipLevels * DepthOrArraySize`, reusing the scratch buffer slice by slice
/// during stencil twin copies. Single-slice depth textures and default-off
/// runs keep the exact previous allocation and command stream.
pub fn init_twin_scratch() {
    let on = env_bool_default_off_with_alias(
        &TWIN_SCRATCH_INIT,
        "XIAOHU_TWIN_SCRATCH",
        "VICTORY_TWIN_SCRATCH",
        "compact single-slice stencil scratch buffer for multi-slice depth twins",
    );
    TWIN_SCRATCH.store(on, std::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn twin_scratch() -> bool {
    TWIN_SCRATCH.load(std::sync::atomic::Ordering::Relaxed)
}

static RT_POST_SCOPED_BARRIERS_INIT: OnceLock<bool> = OnceLock::new();
static RT_POST_SCOPED_BARRIERS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Resolve `XIAOHU_RT_POST_SCOPED_BARRIERS` (alias `VICTORY_RT_POST_SCOPED_BARRIERS`)
/// on the startup thread (default ON since 3.3.4; `=0` restores the previous path).
///
/// When enabled, `rt::give_sizes` drops the redundant entry global UAV barrier
/// (already preceded by `record_jobs`'s post-build UAV barrier and the
/// `UNORDERED_ACCESS -> COPY_SOURCE` transition on `post.resource`) and replaces
/// the trailing global UAV barrier with deduplicated per-destination
/// `uav_barrier_for(&copy.buffer)` barriers (emitting none when no buffer copy
/// was recorded). Off preserves the exact previous barrier command stream.
pub fn init_rt_post_scoped_barriers() {
    let on = env_bool_with_alias(
        &RT_POST_SCOPED_BARRIERS_INIT,
        "XIAOHU_RT_POST_SCOPED_BARRIERS",
        "VICTORY_RT_POST_SCOPED_BARRIERS",
        "eliminate redundant global UAV barriers in RT post-build pass",
    );
    RT_POST_SCOPED_BARRIERS.store(on, std::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn rt_post_scoped_barriers() -> bool {
    RT_POST_SCOPED_BARRIERS.load(std::sync::atomic::Ordering::Relaxed)
}

static CARD_STAGING_ASKED: OnceLock<Option<bool>> = OnceLock::new();
static CARD_STAGING_32MB: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static CARD_STAGING_ON_CARD: OnceLock<bool> = OnceLock::new();

/// What the switch of [`init_card_staging_32mb`] says: `None` for `auto` alone.
/// Unset is on, on every card, until the smaller ones were measured both ways.
fn card_staging_said(primary: Option<&std::ffi::OsStr>, alias: Option<&std::ffi::OsStr>) -> Option<bool> {
    let said = |name: &str, value: Option<&std::ffi::OsStr>| {
        let value = value?;
        let text = value.to_str().map(xiaohu_core::switch::unquoted);
        if text.is_some_and(str::is_empty) {
            return None;
        }
        Some(if text.is_some_and(|v| v.eq_ignore_ascii_case("auto")) {
            None
        } else {
            Some(xiaohu_core::switch::asked_in(name, Some(value)).unwrap_or(true))
        })
    };
    said("XIAOHU_CARD_STAGING_32MB", primary)
        .or_else(|| said("VICTORY_CARD_STAGING_32MB", alias))
        .unwrap_or(Some(true))
}

fn read_card_staging() -> Option<bool> {
    let asked = card_staging_said(
        std::env::var_os("XIAOHU_CARD_STAGING_32MB").as_deref(),
        std::env::var_os("VICTORY_CARD_STAGING_32MB").as_deref(),
    );
    tracing::info!(
        on = asked.unwrap_or(true),
        "perf: 32 MiB staging arenas (XIAOHU_CARD_STAGING_32MB)"
    );
    asked
}

/// Resolve `XIAOHU_CARD_STAGING_32MB` (alias `VICTORY_CARD_STAGING_32MB`) on
/// the startup thread (default ON since 3.3.4; `=0` restores the previous path).
///
/// When enabled, `staging::Staging` raises its upload arena size from 16 MiB
/// to 32 MiB (piece threshold from 4 MiB to 16 MiB) and, on the cards
/// [`decide_card_staging`] names, places staging arenas in budget-gated
/// card-mapped memory (`GPU_UPLOAD` / ReBAR or opt-in CVV, bypassing
/// `heaps::Kind::GpuUpload` to prevent double-holding with
/// `XIAOHU_BUF_COMMIT_POOL`) whenever `cardmem::reserve_place` stays within
/// the active VRAM placement budget, falling back cleanly to host `UPLOAD`
/// memory otherwise. Off preserves exact 16 MiB / 4 MiB host `UPLOAD` arenas
/// (0 MiB VRAM held).
pub fn init_card_staging_32mb() {
    let asked = *CARD_STAGING_ASKED.get_or_init(read_card_staging);
    CARD_STAGING_32MB.store(asked.unwrap_or(true), std::sync::atomic::Ordering::Release);
}

/// Whether the 32 MiB staging arenas may lie in the card's memory, and why:
/// - `Some(false)` / `Some(true)` (the switch, on where it says nothing): never /
///   on every card.
/// - `None` (`auto`, not measured yet): on cards of 10 GB or more ([`ALLOC_OFF_FRAME_MIN_VRAM_MB`], the
///   line of everything else the layer holds there for speed alone).
///
/// The budget test each arena passes does not do it on a smaller card: the
/// first ones are made while the card is still empty, the uploads of every
/// frame keep them in use, and so they stay. On the 8 GB stand-in they came to
/// 128 to 160 MB in each of 21 runs, with 70 to 270 MB of the budget left and
/// some 800 MB of streamed textures. What they gain, 0.4 ms a frame of the
/// copies' time, was measured on a 12 GB card.
pub(crate) const fn decide_card_staging(
    asked: Option<bool>,
    dedicated_vram_mb: Option<u64>,
) -> (bool, &'static str) {
    match (asked, dedicated_vram_mb) {
        (Some(false), _) => (false, "forced off"),
        (Some(true), _) => (true, "on"),
        (None, Some(mb)) if mb >= ALLOC_OFF_FRAME_MIN_VRAM_MB => (true, "auto on (>= 10 GB dedicated VRAM)"),
        (None, Some(mb)) if mb > 0 => (false, "auto off (< 10 GB dedicated VRAM)"),
        (None, _) => (false, "auto off (dedicated VRAM unknown)"),
    }
}

/// Latches and logs [`decide_card_staging`] once the host adapter is known
/// (honouring `XIAOHU_SIMULATE_VRAM_MB`).
pub(crate) fn resolve_card_staging(dedicated_vram_mb: Option<u64>) -> bool {
    *CARD_STAGING_ON_CARD.get_or_init(|| {
        let asked = *CARD_STAGING_ASKED.get_or_init(read_card_staging);
        let (on_card, reason) = decide_card_staging(asked, dedicated_vram_mb);
        tracing::info!(
            on_card,
            reason,
            card_vram_mb = dedicated_vram_mb.unwrap_or(0),
            min_vram_mb = ALLOC_OFF_FRAME_MIN_VRAM_MB,
            "staging: whether upload arenas may lie in the card's memory (XIAOHU_CARD_STAGING_32MB)"
        );
        on_card
    })
}

/// Whether staging arenas may lie in the card's memory ([`resolve_card_staging`]).
#[inline]
pub(crate) fn card_staging_on_card() -> bool {
    CARD_STAGING_ON_CARD.get().copied().unwrap_or(false)
}

#[inline(always)]
pub fn card_staging_32mb() -> bool {
    CARD_STAGING_32MB.load(std::sync::atomic::Ordering::Relaxed)
}

static SCRATCH_ON_CARD_INIT: OnceLock<bool> = OnceLock::new();
static SCRATCH_ON_CARD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Resolve `XIAOHU_SCRATCH_ON_CARD` (alias `VICTORY_SCRATCH_ON_CARD`) on the
/// startup thread (default OFF).
///
/// On GPUs without a GPU upload heap (no large BAR), list scratch lives in
/// host `UPLOAD` memory and draws read constants over the PCIe/Thunderbolt bus.
/// When enabled, each non-card list scratch chunk gets a `DEFAULT`-heap twin in
/// card memory that draws read, while the CPU writes the upload buffer and the
/// list's prelude copies used bytes up in large `CopyBufferRegion` transfers.
/// Not used where the large-BAR card-mapped path already applies.
pub fn init_scratch_on_card() {
    let on = env_bool_default_off_with_alias(
        &SCRATCH_ON_CARD_INIT,
        "XIAOHU_SCRATCH_ON_CARD",
        "VICTORY_SCRATCH_ON_CARD",
        "card-memory twin for list scratch on GPUs without a large BAR",
    );
    SCRATCH_ON_CARD.store(on, std::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn scratch_on_card() -> bool {
    SCRATCH_ON_CARD.load(std::sync::atomic::Ordering::Relaxed)
}

static TEX_WORKER_POOLS_INIT: OnceLock<bool> = OnceLock::new();
static TEX_WORKER_POOLS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Resolve `XIAOHU_TEX_WORKER_POOLS` (alias `VICTORY_TEX_WORKER_POOLS`) on the
/// startup thread (default ON since 3.3.4; `=0` restores the previous path).
///
/// When enabled, replaces the texture detile and mip pre-creation worker
/// threads with conservative CPU-scaled MPMC `WorkQueue` pools
/// (`(logical_cpus / 4).clamp(1, 3)` for `xiaohu-textures` and
/// `(logical_cpus / 4).clamp(1, 4)` for `xiaohu-mips-ahead` when
/// `XIAOHU_MIP_HANDLES_AHEAD=1`), running every worker at
/// `THREAD_PRIORITY_BELOW_NORMAL` so background work cannot starve frame
/// threads on small CPUs. Off keeps the previous thread counts and priorities.
pub fn init_tex_worker_pools() {
    let on = env_bool_with_alias(
        &TEX_WORKER_POOLS_INIT,
        "XIAOHU_TEX_WORKER_POOLS",
        "VICTORY_TEX_WORKER_POOLS",
        "CPU-scaled below-normal texture detile and mip pre-creation worker pools",
    );
    TEX_WORKER_POOLS.store(on, std::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn tex_worker_pools() -> bool {
    TEX_WORKER_POOLS.load(std::sync::atomic::Ordering::Relaxed)
}

static VRAM_STOCK_INIT: OnceLock<bool> = OnceLock::new();
static VRAM_STOCK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Resolve `XIAOHU_VRAM_STOCK` (alias `VICTORY_VRAM_STOCK`) on the startup
/// thread (default OFF).
///
/// When enabled, samples live DXGI local/shared headroom every 250 ms with a
/// 64 MiB slab-quantized hysteresis stock controller that adapts kept-texture
/// cache ceilings, idle spare heap/staging stock, and over-budget streaming
/// admission to real DXGI budget changes (including other apps' VRAM use)
/// without lowering kept-texture or streaming budgets while there is room.
pub fn init_vram_stock() {
    let on = env_bool_default_off_with_alias(
        &VRAM_STOCK_INIT,
        "XIAOHU_VRAM_STOCK",
        "VICTORY_VRAM_STOCK",
        "dynamic DXGI VRAM stock budget for kept textures, spares, and streaming",
    );
    VRAM_STOCK.store(on, std::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn vram_stock() -> bool {
    VRAM_STOCK.load(std::sync::atomic::Ordering::Relaxed)
}

static UPLOAD_PREP_OFFTHREAD_INIT: OnceLock<()> = OnceLock::new();

/// `XIAOHU_UPLOAD_PREP_OFFTHREAD` (alias `VICTORY_UPLOAD_PREP_OFFTHREAD`) is
/// hard-disabled due to a CPU/GPU race found in review. The environment
/// variable is ignored; if set, an INFO line is logged once at startup.
pub fn init_upload_prep_offthread() {
    UPLOAD_PREP_OFFTHREAD_INIT.get_or_init(|| {
        for name in ["XIAOHU_UPLOAD_PREP_OFFTHREAD", "VICTORY_UPLOAD_PREP_OFFTHREAD"] {
            if let Ok(raw) = std::env::var(name)
                && !raw.trim().is_empty()
            {
                tracing::info!(
                    switch = name,
                    value = raw,
                    "perf: XIAOHU_UPLOAD_PREP_OFFTHREAD is hard-disabled and ignored (CPU/GPU race)"
                );
                break;
            }
        }
    });
}

#[inline(always)]
pub fn upload_prep_offthread() -> bool {
    false
}

static SAMPLER_SANITIZE_INIT: OnceLock<bool> = OnceLock::new();
static SAMPLER_SANITIZE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Resolve `XIAOHU_SAMPLER_SANITIZE` (alias `VICTORY_SAMPLER_SANITIZE`) on the
/// startup thread (default ON).
///
/// When enabled (default), dynamic console samplers (`CreateSamplerX`) use
/// `D3D12_OPTIONS19::AnisoFilterWithPointMipSupported` (`0x54`) when supported
/// and sanitize out-of-range address modes, comparison functions, LOD bounds,
/// LOD bias, and border color components. Setting `0` / `off` / `false` / `no`
/// restores the exact 3.3.0 dynamic sampler descriptions (always `0x55` for
/// anisotropic filters, raw address/comparison/border/LOD/bias fields).
pub fn init_sampler_sanitize() {
    let on = env_bool_alias(
        &SAMPLER_SANITIZE_INIT,
        "XIAOHU_SAMPLER_SANITIZE",
        "VICTORY_SAMPLER_SANITIZE",
        "dynamic console sampler sanitization and anisotropic point-mip filtering",
    );
    SAMPLER_SANITIZE.store(on, std::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn sampler_sanitize() -> bool {
    SAMPLER_SANITIZE.load(std::sync::atomic::Ordering::Relaxed)
}

static SMALL_CARD_STREAM_GUARD_INIT: OnceLock<bool> = OnceLock::new();
static SMALL_CARD_STREAM_GUARD: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Resolve `XIAOHU_SMALL_CARD_STREAM_GUARD` (alias
/// `VICTORY_SMALL_CARD_STREAM_GUARD`) on the startup thread (default OFF).
///
/// When enabled:
/// 1. Small streaming categories stay unshrunk, avoiding menu/map streaming
///    starvation on 6-8 GB cards: by now the rule without this switch too
///    (`pager::category_budgets`).
/// 2. `mips::Store::trim` caps its default kept-texture ceiling to
///    `(target / 48).clamp(64 MiB, 128 MiB)` whenever the card's target is
///    under `6 GiB` and no explicit `XIAOHU_KEPT_CAP_MB` override is set.
///
/// Exact old behaviour when off.
pub fn init_small_card_stream_guard() {
    let on = env_bool_default_off_with_alias(
        &SMALL_CARD_STREAM_GUARD_INIT,
        "XIAOHU_SMALL_CARD_STREAM_GUARD",
        "VICTORY_SMALL_CARD_STREAM_GUARD",
        "preserve small streaming categories and tighten <6 GiB kept-mip cap",
    );
    SMALL_CARD_STREAM_GUARD.store(on, std::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn small_card_stream_guard() -> bool {
    SMALL_CARD_STREAM_GUARD.load(std::sync::atomic::Ordering::Relaxed)
}

/// Operating mode of `XIAOHU_COMPUTE_SPEC` (alias `VICTORY_COMPUTE_SPEC`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ComputeSpecMode {
    Off = 0,
    On = 1,
    Report = 2,
}

static COMPUTE_SPEC_INIT: OnceLock<ComputeSpecMode> = OnceLock::new();
static COMPUTE_SPEC: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Pure parser for `XIAOHU_COMPUTE_SPEC` / `VICTORY_COMPUTE_SPEC`:
/// `1`/`on`/`true`/`yes` -> `On`, `report` -> `Report`, anything else or unset -> `Off`.
/// Primary takes precedence whenever set, even if malformed.
pub(crate) fn parse_compute_spec(primary: Option<&str>, alias: Option<&str>) -> ComputeSpecMode {
    let word = xiaohu_core::switch::unquoted(primary.or(alias).unwrap_or(""));
    if word.eq_ignore_ascii_case("report") {
        ComputeSpecMode::Report
    } else if xiaohu_core::switch::on_off(word) == Some(true) {
        ComputeSpecMode::On
    } else {
        ComputeSpecMode::Off
    }
}

/// Resolve `XIAOHU_COMPUTE_SPEC` (alias `VICTORY_COMPUTE_SPEC`) on the startup
/// thread (default OFF).
///
/// When enabled (`1`/`on`), observes compute pipelines whose read root constants
/// stay invariant across dispatches, compiles constant-folded DXIL variants on a
/// single background thread (cached in the pipeline blob cache and bounded in
/// count and memory), and dispatches the specialized PSO whenever live root
/// constants match exactly. `report` logs qualifying compute shaders without
/// compiling specialized PSOs.
pub fn init_compute_spec() {
    let mode = *COMPUTE_SPEC_INIT.get_or_init(|| {
        let primary = std::env::var("XIAOHU_COMPUTE_SPEC").ok();
        let alias = std::env::var("VICTORY_COMPUTE_SPEC").ok();
        let mode = parse_compute_spec(primary.as_deref(), alias.as_deref());
        let label = match mode {
            ComputeSpecMode::Off => "off",
            ComputeSpecMode::On => "on",
            ComputeSpecMode::Report => "report",
        };
        tracing::info!(
            on = mode == ComputeSpecMode::On,
            mode = label,
            "perf: runtime compute root-constant shader specialization (XIAOHU_COMPUTE_SPEC)"
        );
        mode
    });
    COMPUTE_SPEC.store(mode as u8, std::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub(crate) fn compute_spec_mode() -> ComputeSpecMode {
    match COMPUTE_SPEC.load(std::sync::atomic::Ordering::Relaxed) {
        1 => ComputeSpecMode::On,
        2 => ComputeSpecMode::Report,
        _ => ComputeSpecMode::Off,
    }
}

#[inline(always)]
pub fn compute_spec() -> bool {
    COMPUTE_SPEC.load(std::sync::atomic::Ordering::Relaxed) == ComputeSpecMode::On as u8
}

#[inline(always)]
pub(crate) fn compute_spec_active() -> bool {
    COMPUTE_SPEC.load(std::sync::atomic::Ordering::Relaxed) != ComputeSpecMode::Off as u8
}

static KEEP_EMPTY_TEX_HEAPS_INIT: OnceLock<bool> = OnceLock::new();
static KEEP_EMPTY_TEX_HEAPS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Resolve `XIAOHU_KEEP_EMPTY_TEX_HEAPS` (alias `VICTORY_KEEP_EMPTY_TEX_HEAPS`)
/// on the startup thread (default OFF).
///
/// Intel hosts already keep empty texture heaps under `cardmem::spare_bytes`'s
/// ceiling by default; setting this switch enables the same kept-empty-heaps
/// policy on non-Intel hosts (NVIDIA / AMD) to guard against late reads of
/// freed streamed textures. Exact old allocator behaviour on non-Intel when off.
pub fn init_keep_empty_tex_heaps() {
    let on = env_bool_default_off_with_alias(
        &KEEP_EMPTY_TEX_HEAPS_INIT,
        "XIAOHU_KEEP_EMPTY_TEX_HEAPS",
        "VICTORY_KEEP_EMPTY_TEX_HEAPS",
        "keep empty texture heaps mapped under a card-room byte ceiling on non-Intel adapters",
    );
    KEEP_EMPTY_TEX_HEAPS.store(on, std::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn keep_empty_tex_heaps() -> bool {
    KEEP_EMPTY_TEX_HEAPS.load(std::sync::atomic::Ordering::Relaxed)
}

static CAPTURE_FULL_INIT: OnceLock<bool> = OnceLock::new();
static CAPTURE_FULL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Resolve `XIAOHU_CAPTURE_FULL` (alias `VICTORY_CAPTURE_FULL`) on the
/// startup thread (default OFF).
///
/// When on, presented-frame PNG captures (`XIAOHU_CAPTURE=<folder>`) save at
/// full resolution instead of half resolution (within the per-capture and
/// in-flight raw scanline byte caps). Exact old half-size behaviour when off.
pub fn init_capture_full() {
    let on = env_bool_default_off_with_alias(
        &CAPTURE_FULL_INIT,
        "XIAOHU_CAPTURE_FULL",
        "VICTORY_CAPTURE_FULL",
        "save presented-frame PNG captures at full resolution",
    );
    CAPTURE_FULL.store(on, std::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn capture_full() -> bool {
    CAPTURE_FULL.load(std::sync::atomic::Ordering::Relaxed)
}

static CAPTURE_ASYNC: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_CAPTURE_ASYNC` (alias `VICTORY_CAPTURE_ASYNC`) on the
/// startup thread (on by default: read back beside the frame, a picture cost
/// the present thread 39 to 62 ms; every measuring run since 14 Dec used it).
///
/// When on, presented-frame captures (`XIAOHU_CAPTURE=<folder>`) and Photo
/// Mode screenshots record their readback copy on the frame being shown,
/// signal a fence, and wait/map/convert/encode/write on a background worker
/// thread so the present/relay thread never drains the GPU or stalls on PNG
/// encoding. Set `0` to restore the previous synchronous readback path.
pub fn init_capture_async() {
    env_bool_with_alias(
        &CAPTURE_ASYNC,
        "XIAOHU_CAPTURE_ASYNC",
        "VICTORY_CAPTURE_ASYNC",
        "asynchronous presented-frame and Photo Mode screenshot readback",
    );
}

#[inline]
pub fn capture_async() -> bool {
    CAPTURE_ASYNC.get().copied().unwrap_or(false)
}

static PRERESOLVE_WORLD_GATE_INIT: OnceLock<bool> = OnceLock::new();
static PRERESOLVE_WORLD_GATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Resolve `XIAOHU_PRERESOLVE_WORLD_GATE` (alias `VICTORY_PRERESOLVE_WORLD_GATE`)
/// on the startup thread (default ON since 3.4: fixes the 3.3.10 world-entry
/// heap pass of 30-47 ms; `=0` restores the exact old behaviour).
///
/// When on (and `XIAOHU_HEAP_PASS_PRERESOLVE` is active), the heap-pass
/// pre-resolve worker still retires on the first foreground pass (keeping
/// steady-state 3D rendering race- and contention-free) and safely re-arms
/// during multi-frame non-3D loading gaps (such as the save-game load between
/// the 3D main menu and first world frame) once a bulk burst of buffer-view
/// writes arrives, retiring again on the first 3D frame with sibling recorders
/// synchronized behind the resumed pass's refresh. Exact old `s-prefix`
/// behaviour when off.
pub fn init_preresolve_world_gate() {
    let on = env_bool_with_alias(
        &PRERESOLVE_WORLD_GATE_INIT,
        "XIAOHU_PRERESOLVE_WORLD_GATE",
        "VICTORY_PRERESOLVE_WORLD_GATE",
        "re-arm heap pre-resolve worker during loading gaps and retire on 3D resume",
    );
    PRERESOLVE_WORLD_GATE.store(on, std::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn preresolve_world_gate() -> bool {
    PRERESOLVE_WORLD_GATE.load(std::sync::atomic::Ordering::Relaxed)
}

static WATCH_INDEX_NO_STALL_INIT: OnceLock<bool> = OnceLock::new();
static WATCH_INDEX_NO_STALL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Resolve `XIAOHU_WATCH_INDEX_NO_STALL` (alias `VICTORY_WATCH_INDEX_NO_STALL`)
/// on the startup thread (default OFF).
///
/// When on, `Picks::name_changed` uses a chunked sorted interval index that
/// handles `by_watch` insertions and removals incrementally in O(log N) without
/// periodic full `WatchIndex::build` rebuild stalls, and answers `changes.taken`
/// and wide (`> 256` ranges) queries through the index instead of falling back
/// to an O(|by_watch|) full hash-map scan. Exact old `WatchIndex` path when off.
pub fn init_watch_index_no_stall() {
    let on = env_bool_default_off_with_alias(
        &WATCH_INDEX_NO_STALL_INIT,
        "XIAOHU_WATCH_INDEX_NO_STALL",
        "VICTORY_WATCH_INDEX_NO_STALL",
        "stall-free chunked WatchIndex for heap_buffers gather queries",
    );
    WATCH_INDEX_NO_STALL.store(on, std::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn watch_index_no_stall() -> bool {
    WATCH_INDEX_NO_STALL.load(std::sync::atomic::Ordering::Relaxed)
}
#[cfg(test)]
#[path = "perf_flag_startup_test.rs"]
mod startup_test;
#[cfg(test)]
#[path = "perf_flag_words_test.rs"]
mod words_test;

#[test]
fn preresolve_world_gate_startup_thread() {
    startup_test::check_default_on(
        "XIAOHU_PRERESOLVE_WORLD_GATE",
        init_preresolve_world_gate,
        preresolve_world_gate,
    );
}

#[test]
fn watch_index_no_stall_startup_thread() {
    startup_test::check(
        "XIAOHU_WATCH_INDEX_NO_STALL",
        init_watch_index_no_stall,
        watch_index_no_stall,
    );
}

#[test]
fn ambient_gather_tile128_startup_thread() {
    startup_test::check(
        "XIAOHU_AMBIENT_GATHER_TILE128",
        init_ambient_gather_tile128,
        ambient_gather_tile128,
    );
}

#[test]
fn skip_unregistered_heap_snapshot_startup_thread() {
    startup_test::check_default_on(
        "XIAOHU_SKIP_UNREGISTERED_HEAP_SNAPSHOT",
        init_skip_unregistered_heap_snapshot,
        skip_unregistered_heap_snapshot,
    );
}

#[test]
fn fg_skip_unused_clock_startup_thread() {
    startup_test::check(
        "XIAOHU_FG_SKIP_UNUSED_CLOCK",
        init_fg_skip_unused_clock,
        fg_skip_unused_clock,
    );
}

#[test]
fn reuse_copy_bounce_startup_thread() {
    startup_test::check(
        "XIAOHU_REUSE_COPY_BOUNCE",
        init_reuse_copy_bounce,
        reuse_copy_bounce,
    );
}

#[test]
fn desc_read_yield_startup_thread() {
    startup_test::check(
        "XIAOHU_DESC_READ_YIELD",
        init_desc_read_yield,
        desc_read_yield,
    );
}

#[test]
fn stand_prefetch_startup_thread() {
    startup_test::check(
        "XIAOHU_STAND_PREFETCH",
        init_stand_prefetch,
        stand_prefetch,
    );
}

#[test]
fn thin_early_large_startup_thread() {
    startup_test::check(
        "XIAOHU_THIN_EARLY_LARGE",
        init_thin_early_large,
        thin_early_large,
    );
}

#[test]
fn thin_tail_boost_startup_thread() {
    startup_test::check(
        "XIAOHU_THIN_TAIL_BOOST",
        init_thin_tail_boost,
        thin_tail_boost,
    );
}

#[test]
fn defer_sampler_padding_startup_thread() {
    startup_test::check(
        "XIAOHU_DEFER_SAMPLER_PADDING",
        init_defer_sampler_padding,
        defer_sampler_padding,
    );
}

#[test]
fn block_layout_compare_startup_thread() {
    startup_test::check(
        "XIAOHU_BLOCK_LAYOUT_COMPARE",
        init_block_layout_compare,
        block_layout_compare,
    );
}

#[test]
fn mips_wave_barriers_startup_thread() {
    startup_test::check(
        "XIAOHU_MIPS_WAVE_BARRIERS",
        init_mips_wave_barriers,
        mips_wave_barriers,
    );
}

#[test]
fn async_paging_startup_thread() {
    startup_test::check_default_on("XIAOHU_ASYNC_PAGING", init_async_paging, async_paging);
}
#[test]
fn fence_wake_direct_startup_thread() {
    startup_test::check(
        "XIAOHU_FENCE_WAKE_DIRECT",
        init_fence_wake_direct,
        fence_wake_direct,
    );
}
#[test]
fn pipeline_ahead_startup_thread() {
    startup_test::check("XIAOHU_PIPELINE_AHEAD", init_pipeline_ahead, pipeline_ahead);
}
#[test]
fn alias_share_strict_decision_table() {
    use AliasShareStrictReason as R;

    // Auto (env unset): off for unknown/zero/<=6 GB, on for >=8 GB (real DXGI sizes >= 7,168 MiB).
    assert_eq!(decide_alias_share_strict(None, None), (false, R::CardVramUnknown));
    assert_eq!(decide_alias_share_strict(None, Some(0)), (false, R::CardVramUnknown));
    assert_eq!(decide_alias_share_strict(None, Some(512)), (false, R::CardVramUnder8Gb));
    assert_eq!(decide_alias_share_strict(None, Some(4_096)), (false, R::CardVramUnder8Gb));
    assert_eq!(decide_alias_share_strict(None, Some(5_980)), (false, R::CardVramUnder8Gb));
    assert_eq!(decide_alias_share_strict(None, Some(6_144)), (false, R::CardVramUnder8Gb));
    assert_eq!(
        decide_alias_share_strict(None, Some(ALIAS_SHARE_STRICT_MIN_VRAM_MB - 1)),
        (false, R::CardVramUnder8Gb),
    );
    assert_eq!(
        decide_alias_share_strict(None, Some(ALIAS_SHARE_STRICT_MIN_VRAM_MB)),
        (true, R::CardVramAtLeast8Gb),
    );
    // Real 8 GB cards (NVIDIA ~7,899-8,016 MiB, AMD ~8,151 MiB, exact 8,192 MiB) and larger cards.
    for mb in [7_899, 7_968, 8_016, 8_151, 8_192, 10_067, 10_240, 12_010, 12_288, 16_384, 24_576] {
        assert_eq!(
            decide_alias_share_strict(None, Some(mb)),
            (true, R::CardVramAtLeast8Gb),
            "expected strict ON by default for {mb} MiB card"
        );
    }

    // Explicit =0 turns strict off everywhere (including 8 GB / 12 GB / 24 GB cards).
    for vram in [None, Some(0), Some(6_144), Some(7_899), Some(8_192), Some(12_010), Some(24_576)] {
        assert_eq!(
            decide_alias_share_strict(Some(false), vram),
            (false, R::EnvOverride),
            "expected =0 to force off for {vram:?}"
        );
    }

    // Explicit =1 forces strict on everywhere (including <= 6 GB and unknown VRAM).
    for vram in [None, Some(0), Some(4_096), Some(5_980), Some(6_144), Some(7_899), Some(12_010)] {
        assert_eq!(
            decide_alias_share_strict(Some(true), vram),
            (true, R::EnvOverride),
            "expected =1 to force on for {vram:?}"
        );
    }
}

#[test]
fn alias_share_strict_env_parser() {
    use std::ffi::OsStr;
    let parse = |p: Option<&str>, a: Option<&str>| {
        parse_alias_share_strict_override(p.map(OsStr::new), a.map(OsStr::new))
    };

    assert_eq!(parse(None, None), None);
    assert_eq!(parse(Some(""), Some("")), None);
    assert_eq!(parse(Some("   "), Some("auto")), None);

    for on in ["1", "on", "ON", "true", " yes ", " 1 "] {
        assert_eq!(parse(Some(on), None), Some(true), "primary {on:?}");
        assert_eq!(parse(None, Some(on)), Some(true), "alias {on:?}");
    }
    for off in ["0", "off", "OFF", "false", " no ", " 0 "] {
        assert_eq!(parse(Some(off), None), Some(false), "primary {off:?}");
        assert_eq!(parse(None, Some(off)), Some(false), "alias {off:?}");
    }
    for auto in ["auto", " AUTO ", "unknown_word"] {
        assert_eq!(parse(Some(auto), None), None, "primary {auto:?}");
    }

    // Non-empty primary wins over legacy alias (including explicit off or auto).
    assert_eq!(parse(Some("0"), Some("1")), Some(false));
    assert_eq!(parse(Some("1"), Some("0")), Some(true));
    assert_eq!(parse(Some("auto"), Some("1")), None);
    assert_eq!(parse(Some("invalid"), Some("1")), None);
    // Blank primary falls through to legacy alias.
    assert_eq!(parse(Some("   "), Some("0")), Some(false));
    assert_eq!(parse(Some(""), Some("1")), Some(true));
}

#[test]
fn alias_share_strict_startup_thread() {
    use std::process::Command;
    use std::sync::{Arc, Mutex};

    const CHILD: &str = "XIAOHU_TEST_STRICT_CHILD";
    const VRAM: &str = "XIAOHU_TEST_STRICT_VRAM";
    const EXPECT: &str = "XIAOHU_TEST_STRICT_EXPECT";

    if std::env::var(CHILD).as_deref() != Ok("1") {
        let current = std::thread::current();
        let test = current.name().unwrap();
        let cases: &[(Option<&str>, Option<&str>, Option<u64>, bool)] = &[
            (None, None, Some(12_010), true),
            (None, None, Some(7_899), true),
            (None, None, Some(6_144), false),
            (None, None, None, false),
            (Some("0"), None, Some(12_010), false),
            (Some("1"), None, Some(6_144), true),
            (None, Some("0"), Some(12_010), false),
            (Some("0"), Some("1"), Some(12_010), false),
        ];
        for &(primary, alias, vram, expect) in cases {
            let mut child = Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_ALIAS_SHARE_STRICT")
                .env_remove("VICTORY_ALIAS_SHARE_STRICT")
                .env_remove(VRAM);
            if let Some(v) = primary {
                child.env("XIAOHU_ALIAS_SHARE_STRICT", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_ALIAS_SHARE_STRICT", v);
            }
            if let Some(mb) = vram {
                child.env(VRAM, mb.to_string());
            }
            assert!(
                child.status().unwrap().success(),
                "child failed for primary={primary:?} alias={alias:?} vram={vram:?} expect={expect}"
            );
        }
        return;
    }

    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    let vram = std::env::var(VRAM).ok().and_then(|v| v.parse::<u64>().ok());

    #[derive(Clone)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let cap_bytes = bytes.clone();
    let cap_writes = writes.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer(move || {
            cap_writes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Capture(cap_bytes.clone())
        })
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();

    // Before init/resolve: worker sees false and emits nothing.
    assert!(!std::thread::spawn(alias_share_strict).join().unwrap());
    assert_eq!(writes.load(std::sync::atomic::Ordering::Relaxed), 0);

    // Startup thread latches env; resolve latches decision with card size and logs once.
    init_alias_share_strict();
    assert_eq!(resolve_alias_share_strict(vram), expect);
    assert_eq!(std::thread::spawn(alias_share_strict).join().unwrap(), expect);

    // A second resolve with a different card size is a no-op and does not log again.
    let other_vram = if vram.unwrap_or(0) >= ALIAS_SHARE_STRICT_MIN_VRAM_MB {
        Some(4_096)
    } else {
        Some(16_384)
    };
    assert_eq!(resolve_alias_share_strict(other_vram), expect);
    assert_eq!(writes.load(std::sync::atomic::Ordering::Relaxed), 1);

    let logged = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
    assert!(logged.contains("XIAOHU_ALIAS_SHARE_STRICT"), "missing switch name in log: {logged}");
    assert!(
        logged.contains(&format!("card_vram_mb={}", vram.unwrap_or(0))),
        "missing card size in log: {logged}"
    );
    assert!(
        logged.contains(&format!("on={expect}")),
        "missing decision in log: {logged}"
    );
}
#[test]
fn alias_share_narrow_startup_thread() {
    startup_test::check(
        "XIAOHU_ALIAS_SHARE_NARROW",
        init_alias_share_narrow,
        alias_share_narrow,
    );
}
#[test]
fn alias_share_by_need_startup_thread() {
    startup_test::check(
        "XIAOHU_ALIAS_SHARE_BY_NEED",
        init_alias_share_by_need,
        alias_share_by_need,
    );
}
#[test]
fn alias_init_startup_thread() {
    startup_test::check("XIAOHU_ALIAS_INIT", init_alias_init, alias_init);
}
#[test]
fn alias_refresh_epoch_startup_thread() {
    const CHILD: &str = "XIAOHU_TEST_ALIAS_REFRESH_EPOCH";
    const EXPECT: &str = "XIAOHU_TEST_ALIAS_REFRESH_EPOCH_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 5] = [
            (None, None, true),
            (Some("0"), None, false),
            (None, Some("0"), false),
            (Some("1"), Some("0"), true),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_ALIAS_REFRESH_EPOCH")
                .env_remove("VICTORY_ALIAS_REFRESH_EPOCH");
            if let Some(v) = primary {
                child.env("XIAOHU_ALIAS_REFRESH_EPOCH", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_ALIAS_REFRESH_EPOCH", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias_refresh_epoch case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(std::thread::spawn(alias_refresh_epoch).join().unwrap());
    init_alias_refresh_epoch();
    assert_eq!(std::thread::spawn(alias_refresh_epoch).join().unwrap(), expect);
}
#[test]
fn pool_pack_startup_thread() {
    startup_test::check("XIAOHU_POOL_PACK", init_pool_pack, pool_pack);
}
#[test]
fn pool_pack_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_POOL_PACK_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_POOL_PACK_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_POOL_PACK")
                .env_remove("VICTORY_POOL_PACK");
            if let Some(v) = primary {
                child.env("XIAOHU_POOL_PACK", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_POOL_PACK", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(pool_pack).join().unwrap());
    init_pool_pack();
    assert_eq!(std::thread::spawn(pool_pack).join().unwrap(), expect);
}
#[test]
fn small_tex_align_startup_thread() {
    startup_test::check("XIAOHU_SMALL_TEX_ALIGN", init_small_tex_align, small_tex_align);
}
#[test]
fn small_tex_align_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_SMALL_TEX_ALIGN_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_SMALL_TEX_ALIGN_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_SMALL_TEX_ALIGN")
                .env_remove("VICTORY_SMALL_TEX_ALIGN");
            if let Some(v) = primary {
                child.env("XIAOHU_SMALL_TEX_ALIGN", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_SMALL_TEX_ALIGN", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(small_tex_align).join().unwrap());
    init_small_tex_align();
    assert_eq!(std::thread::spawn(small_tex_align).join().unwrap(), expect);
}
#[test]
fn lazy_depth_twins_startup_thread() {
    startup_test::check(
        "XIAOHU_LAZY_DEPTH_TWINS",
        init_lazy_depth_twins,
        lazy_depth_twins,
    );
}
#[test]
fn lazy_depth_twins_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_LAZY_DEPTH_TWINS_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_LAZY_DEPTH_TWINS_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_LAZY_DEPTH_TWINS")
                .env_remove("VICTORY_LAZY_DEPTH_TWINS");
            if let Some(v) = primary {
                child.env("XIAOHU_LAZY_DEPTH_TWINS", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_LAZY_DEPTH_TWINS", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(lazy_depth_twins).join().unwrap());
    init_lazy_depth_twins();
    assert_eq!(std::thread::spawn(lazy_depth_twins).join().unwrap(), expect);
}
#[test]
fn full_view_clear_startup_thread() {
    startup_test::check(
        "XIAOHU_FULL_VIEW_CLEAR",
        init_full_view_clear,
        full_view_clear,
    );
}

#[test]
fn full_view_clear_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_FULL_VIEW_CLEAR_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_FULL_VIEW_CLEAR_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_FULL_VIEW_CLEAR")
                .env_remove("VICTORY_FULL_VIEW_CLEAR");
            if let Some(v) = primary {
                child.env("XIAOHU_FULL_VIEW_CLEAR", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_FULL_VIEW_CLEAR", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(full_view_clear).join().unwrap());
    init_full_view_clear();
    assert_eq!(std::thread::spawn(full_view_clear).join().unwrap(), expect);
}

#[test]
fn scoped_barriers_startup_thread() {
    startup_test::check(
        "XIAOHU_SCOPED_BARRIERS",
        init_scoped_barriers,
        scoped_barriers,
    );
}

#[test]
fn scoped_barriers_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_SCOPED_BARRIERS_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_SCOPED_BARRIERS_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_SCOPED_BARRIERS")
                .env_remove("VICTORY_SCOPED_BARRIERS");
            if let Some(v) = primary {
                child.env("XIAOHU_SCOPED_BARRIERS", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_SCOPED_BARRIERS", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(scoped_barriers).join().unwrap());
    init_scoped_barriers();
    assert_eq!(std::thread::spawn(scoped_barriers).join().unwrap(), expect);
}

#[test]
fn barrier_drop_covered_startup_thread() {
    startup_test::check(
        "XIAOHU_BARRIER_DROP_COVERED",
        init_barrier_drop_covered,
        barrier_drop_covered,
    );
}

#[test]
fn barrier_drop_covered_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_BARRIER_DROP_COVERED_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_BARRIER_DROP_COVERED_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_BARRIER_DROP_COVERED")
                .env_remove("VICTORY_BARRIER_DROP_COVERED");
            if let Some(v) = primary {
                child.env("XIAOHU_BARRIER_DROP_COVERED", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_BARRIER_DROP_COVERED", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(barrier_drop_covered).join().unwrap());
    init_barrier_drop_covered();
    assert_eq!(std::thread::spawn(barrier_drop_covered).join().unwrap(), expect);
}

#[test]
fn indirect_coalesce_startup_thread() {
    startup_test::check(
        "XIAOHU_INDIRECT_COALESCE",
        init_indirect_coalesce,
        indirect_coalesce,
    );
}

#[test]
fn indirect_coalesce_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_INDIRECT_COALESCE_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_INDIRECT_COALESCE_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_INDIRECT_COALESCE")
                .env_remove("VICTORY_INDIRECT_COALESCE");
            if let Some(v) = primary {
                child.env("XIAOHU_INDIRECT_COALESCE", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_INDIRECT_COALESCE", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(indirect_coalesce).join().unwrap());
    init_indirect_coalesce();
    assert_eq!(std::thread::spawn(indirect_coalesce).join().unwrap(), expect);
}

#[test]
fn barrier_dirty_stages_startup_thread() {
    startup_test::check(
        "XIAOHU_BARRIER_DIRTY_STAGES",
        init_barrier_dirty_stages,
        barrier_dirty_stages,
    );
}

#[test]
fn barrier_dirty_stages_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_BARRIER_DIRTY_STAGES_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_BARRIER_DIRTY_STAGES_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_BARRIER_DIRTY_STAGES")
                .env_remove("VICTORY_BARRIER_DIRTY_STAGES");
            if let Some(v) = primary {
                child.env("XIAOHU_BARRIER_DIRTY_STAGES", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_BARRIER_DIRTY_STAGES", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(barrier_dirty_stages).join().unwrap());
    init_barrier_dirty_stages();
    assert_eq!(std::thread::spawn(barrier_dirty_stages).join().unwrap(), expect);
}

#[test]
fn indirect_clamp_narrow_startup_thread() {
    startup_test::check(
        "XIAOHU_INDIRECT_CLAMP_NARROW",
        init_indirect_clamp_narrow,
        indirect_clamp_narrow,
    );
}

#[test]
fn indirect_clamp_narrow_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_INDIRECT_CLAMP_NARROW_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_INDIRECT_CLAMP_NARROW_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_INDIRECT_CLAMP_NARROW")
                .env_remove("VICTORY_INDIRECT_CLAMP_NARROW");
            if let Some(v) = primary {
                child.env("XIAOHU_INDIRECT_CLAMP_NARROW", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_INDIRECT_CLAMP_NARROW", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(indirect_clamp_narrow).join().unwrap());
    init_indirect_clamp_narrow();
    assert_eq!(std::thread::spawn(indirect_clamp_narrow).join().unwrap(), expect);
}

#[test]
fn barrier_narrow_buffers_startup_thread() {
    startup_test::check(
        "XIAOHU_BARRIER_NARROW_BUFFERS",
        init_barrier_narrow_buffers,
        barrier_narrow_buffers,
    );
}

#[test]
fn barrier_narrow_buffers_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_BARRIER_NARROW_BUFFERS_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_BARRIER_NARROW_BUFFERS_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_BARRIER_NARROW_BUFFERS")
                .env_remove("VICTORY_BARRIER_NARROW_BUFFERS");
            if let Some(v) = primary {
                child.env("XIAOHU_BARRIER_NARROW_BUFFERS", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_BARRIER_NARROW_BUFFERS", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(barrier_narrow_buffers).join().unwrap());
    init_barrier_narrow_buffers();
    assert_eq!(std::thread::spawn(barrier_narrow_buffers).join().unwrap(), expect);
}

#[test]
fn rt_shadow_product_startup_thread() {
    startup_test::check(
        "XIAOHU_RT_SHADOW_PRODUCT",
        init_rt_shadow_product,
        rt_shadow_product,
    );
}

#[test]
fn rt_shadow_product_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_RT_SHADOW_PRODUCT_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_RT_SHADOW_PRODUCT_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_RT_SHADOW_PRODUCT")
                .env_remove("VICTORY_RT_SHADOW_PRODUCT");
            if let Some(v) = primary {
                child.env("XIAOHU_RT_SHADOW_PRODUCT", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_RT_SHADOW_PRODUCT", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(rt_shadow_product).join().unwrap());
    init_rt_shadow_product();
    assert_eq!(std::thread::spawn(rt_shadow_product).join().unwrap(), expect);
}

#[test]
fn thin_pool_split_startup_thread() {
    startup_test::check(
        "XIAOHU_THIN_POOL_SPLIT",
        init_thin_pool_split,
        thin_pool_split,
    );
}
#[test]
fn thin_pool_split_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_THIN_POOL_SPLIT_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_THIN_POOL_SPLIT_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_THIN_POOL_SPLIT")
                .env_remove("VICTORY_THIN_POOL_SPLIT");
            if let Some(v) = primary {
                child.env("XIAOHU_THIN_POOL_SPLIT", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_THIN_POOL_SPLIT", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(thin_pool_split).join().unwrap());
    init_thin_pool_split();
    assert_eq!(std::thread::spawn(thin_pool_split).join().unwrap(), expect);
}
#[test]
fn table_word_intern_startup_thread() {
    startup_test::check(
        "XIAOHU_TABLE_WORD_INTERN",
        init_table_word_intern,
        table_word_intern,
    );
}
#[test]
fn table_word_intern_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_TABLE_WORD_INTERN_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_TABLE_WORD_INTERN_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_TABLE_WORD_INTERN")
                .env_remove("VICTORY_TABLE_WORD_INTERN");
            if let Some(v) = primary {
                child.env("XIAOHU_TABLE_WORD_INTERN", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_TABLE_WORD_INTERN", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(table_word_intern).join().unwrap());
    init_table_word_intern();
    assert_eq!(std::thread::spawn(table_word_intern).join().unwrap(), expect);
}
#[test]
fn warm_siblings_startup_thread() {
    startup_test::check(
        "XIAOHU_WARM_SIBLINGS",
        init_warm_siblings,
        warm_siblings,
    );
}
#[test]
fn warm_siblings_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_WARM_SIBLINGS_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_WARM_SIBLINGS_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_WARM_SIBLINGS")
                .env_remove("VICTORY_WARM_SIBLINGS");
            if let Some(v) = primary {
                child.env("XIAOHU_WARM_SIBLINGS", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_WARM_SIBLINGS", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(warm_siblings).join().unwrap());
    init_warm_siblings();
    assert_eq!(std::thread::spawn(warm_siblings).join().unwrap(), expect);
}
#[test]
fn tex_refill_dedup_startup_thread() {
    startup_test::check(
        "XIAOHU_TEX_REFILL_DEDUP",
        init_tex_refill_dedup,
        tex_refill_dedup,
    );
}
#[test]
fn tex_refill_dedup_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_TEX_REFILL_DEDUP_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_TEX_REFILL_DEDUP_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_TEX_REFILL_DEDUP")
                .env_remove("VICTORY_TEX_REFILL_DEDUP");
            if let Some(v) = primary {
                child.env("XIAOHU_TEX_REFILL_DEDUP", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_TEX_REFILL_DEDUP", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(tex_refill_dedup).join().unwrap());
    init_tex_refill_dedup();
    assert_eq!(std::thread::spawn(tex_refill_dedup).join().unwrap(), expect);
}
#[test]
fn vram_watermarks_startup_thread() {
    startup_test::check(
        "XIAOHU_VRAM_WATERMARKS",
        init_vram_watermarks,
        vram_watermarks,
    );
}
#[test]
fn vram_stock_startup_thread() {
    startup_test::check(
        "XIAOHU_VRAM_STOCK",
        init_vram_stock,
        vram_stock,
    );
}
#[test]
fn vram_stock_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_VRAM_STOCK_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_VRAM_STOCK_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_VRAM_STOCK")
                .env_remove("VICTORY_VRAM_STOCK");
            if let Some(v) = primary {
                child.env("XIAOHU_VRAM_STOCK", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_VRAM_STOCK", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(vram_stock).join().unwrap());
    init_vram_stock();
    assert_eq!(std::thread::spawn(vram_stock).join().unwrap(), expect);
}
#[test]
fn upload_prep_offthread_hard_disabled() {
    const CHILD: &str = "XIAOHU_TEST_UPLOAD_PREP_OFFTHREAD_DISABLED";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>); 4] = [
            (None, None),
            (Some("1"), None),
            (None, Some("1")),
            (Some("on"), Some("true")),
        ];
        for (primary, alias) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env_remove("XIAOHU_UPLOAD_PREP_OFFTHREAD")
                .env_remove("VICTORY_UPLOAD_PREP_OFFTHREAD");
            if let Some(v) = primary {
                child.env("XIAOHU_UPLOAD_PREP_OFFTHREAD", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_UPLOAD_PREP_OFFTHREAD", v);
            }
            assert!(
                child.status().unwrap().success(),
                "hard-disabled case primary={primary:?} alias={alias:?} failed"
            );
        }
        return;
    }
    assert!(!std::thread::spawn(upload_prep_offthread).join().unwrap());
    init_upload_prep_offthread();
    assert!(!std::thread::spawn(upload_prep_offthread).join().unwrap());
}
#[test]
fn vram_watermarks_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_VRAM_WATERMARKS_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_VRAM_WATERMARKS_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_VRAM_WATERMARKS")
                .env_remove("VICTORY_VRAM_WATERMARKS");
            if let Some(v) = primary {
                child.env("XIAOHU_VRAM_WATERMARKS", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_VRAM_WATERMARKS", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(vram_watermarks).join().unwrap());
    init_vram_watermarks();
    assert_eq!(std::thread::spawn(vram_watermarks).join().unwrap(), expect);
}
#[test]
fn fg_compact_startup_thread() {
    startup_test::check(
        "XIAOHU_FG_COMPACT",
        init_fg_compact,
        fg_compact,
    );
}
#[test]
fn fg_compact_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_FG_COMPACT_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_FG_COMPACT_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_FG_COMPACT")
                .env_remove("VICTORY_FG_COMPACT");
            if let Some(v) = primary {
                child.env("XIAOHU_FG_COMPACT", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_FG_COMPACT", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(fg_compact).join().unwrap());
    init_fg_compact();
    assert_eq!(std::thread::spawn(fg_compact).join().unwrap(), expect);
}
#[test]
fn twin_scratch_startup_thread() {
    startup_test::check(
        "XIAOHU_TWIN_SCRATCH",
        init_twin_scratch,
        twin_scratch,
    );
}
#[test]
fn twin_scratch_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_TWIN_SCRATCH_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_TWIN_SCRATCH_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_TWIN_SCRATCH")
                .env_remove("VICTORY_TWIN_SCRATCH");
            if let Some(v) = primary {
                child.env("XIAOHU_TWIN_SCRATCH", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_TWIN_SCRATCH", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(twin_scratch).join().unwrap());
    init_twin_scratch();
    assert_eq!(std::thread::spawn(twin_scratch).join().unwrap(), expect);
}
#[test]
fn rt_post_scoped_barriers_startup_thread() {
    startup_test::check_default_on(
        "XIAOHU_RT_POST_SCOPED_BARRIERS",
        init_rt_post_scoped_barriers,
        rt_post_scoped_barriers,
    );
}
#[test]
fn rt_post_scoped_barriers_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_RT_POST_SCOPED_BARRIERS_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_RT_POST_SCOPED_BARRIERS_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 4] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
            (Some("1"), Some("0"), true),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_RT_POST_SCOPED_BARRIERS")
                .env_remove("VICTORY_RT_POST_SCOPED_BARRIERS");
            if let Some(v) = primary {
                child.env("XIAOHU_RT_POST_SCOPED_BARRIERS", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_RT_POST_SCOPED_BARRIERS", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(rt_post_scoped_barriers).join().unwrap());
    init_rt_post_scoped_barriers();
    assert_eq!(std::thread::spawn(rt_post_scoped_barriers).join().unwrap(), expect);
}
#[test]
fn card_staging_32mb_startup_thread() {
    startup_test::check_default_on(
        "XIAOHU_CARD_STAGING_32MB",
        init_card_staging_32mb,
        card_staging_32mb,
    );
}
#[test]
fn card_staging_32mb_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_CARD_STAGING_32MB_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_CARD_STAGING_32MB_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 4] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
            (Some("1"), Some("0"), true),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_CARD_STAGING_32MB")
                .env_remove("VICTORY_CARD_STAGING_32MB");
            if let Some(v) = primary {
                child.env("XIAOHU_CARD_STAGING_32MB", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_CARD_STAGING_32MB", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(card_staging_32mb).join().unwrap());
    init_card_staging_32mb();
    assert_eq!(std::thread::spawn(card_staging_32mb).join().unwrap(), expect);
}
#[test]
fn staging_arenas_lie_on_the_card_or_by_its_size_with_auto() {
    for mb in [512, 5_980, 6_144, 7_899, 8_151, 8_192, ALLOC_OFF_FRAME_MIN_VRAM_MB - 1] {
        assert!(!decide_card_staging(None, Some(mb)).0, "{mb} MiB");
    }
    for mb in [ALLOC_OFF_FRAME_MIN_VRAM_MB, 10_067, 12_010, 12_288, 16_384, 24_576] {
        assert!(decide_card_staging(None, Some(mb)).0, "{mb} MiB");
    }
    for unknown in [None, Some(0)] {
        assert!(!decide_card_staging(None, unknown).0);
    }
    for vram in [None, Some(0), Some(6_144), Some(8_192), Some(12_288)] {
        assert_eq!(decide_card_staging(Some(true), vram), (true, "on"));
        assert_eq!(decide_card_staging(Some(false), vram), (false, "forced off"));
    }
}
/// The size of the arenas is the startup thread's, their place the card's.
#[test]
fn staging_arenas_keep_their_size_on_a_small_card() {
    const CHILD: &str = "XIAOHU_TEST_CARD_STAGING_PLACE";
    let cases = [
        (None, 6_144, true, true),
        (None, 12_288, true, true),
        (Some(" Auto "), 8_192, true, false),
        (Some("auto"), 12_288, true, true),
        (Some("yes"), 8_192, true, true),
        (Some("no"), 12_288, false, false),
    ];
    let Ok(case) = std::env::var(CHILD) else {
        let test = std::thread::current().name().unwrap().to_owned();
        for (i, (said, ..)) in cases.iter().enumerate() {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, i.to_string())
                .env_remove("XIAOHU_CARD_STAGING_32MB")
                .env_remove("VICTORY_CARD_STAGING_32MB");
            if let Some(word) = said {
                child.env("XIAOHU_CARD_STAGING_32MB", word);
            }
            assert!(child.status().unwrap().success(), "case {:?}", cases[i]);
        }
        return;
    };
    let (_, vram, wide, on_card) = cases[case.parse::<usize>().unwrap()];
    assert!(!card_staging_on_card(), "not before the card is known");
    init_card_staging_32mb();
    assert_eq!(resolve_card_staging(Some(vram)), on_card);
    assert_eq!((card_staging_32mb(), card_staging_on_card()), (wide, on_card));
    assert_eq!(resolve_card_staging(Some(24_576)), on_card, "decided once");
}
#[test]
fn scratch_on_card_startup_thread() {
    startup_test::check(
        "XIAOHU_SCRATCH_ON_CARD",
        init_scratch_on_card,
        scratch_on_card,
    );
}
#[test]
fn scratch_on_card_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_SCRATCH_ON_CARD_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_SCRATCH_ON_CARD_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 4] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
            (Some("1"), Some("0"), true),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_SCRATCH_ON_CARD")
                .env_remove("VICTORY_SCRATCH_ON_CARD");
            if let Some(v) = primary {
                child.env("XIAOHU_SCRATCH_ON_CARD", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_SCRATCH_ON_CARD", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(scratch_on_card).join().unwrap());
    init_scratch_on_card();
    assert_eq!(std::thread::spawn(scratch_on_card).join().unwrap(), expect);
}
#[test]
fn tex_worker_pools_startup_thread() {
    startup_test::check_default_on(
        "XIAOHU_TEX_WORKER_POOLS",
        init_tex_worker_pools,
        tex_worker_pools,
    );
}
#[test]
fn tex_worker_pools_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_TEX_WORKER_POOLS_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_TEX_WORKER_POOLS_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 4] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
            (Some("1"), Some("0"), true),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_TEX_WORKER_POOLS")
                .env_remove("VICTORY_TEX_WORKER_POOLS");
            if let Some(v) = primary {
                child.env("XIAOHU_TEX_WORKER_POOLS", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_TEX_WORKER_POOLS", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(tex_worker_pools).join().unwrap());
    init_tex_worker_pools();
    assert_eq!(std::thread::spawn(tex_worker_pools).join().unwrap(), expect);
}

#[test]
fn sampler_sanitize_startup_thread_and_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_SAMPLER_SANITIZE_CHILD";
    const EXPECT: &str = "XIAOHU_TEST_SAMPLER_SANITIZE_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 11] = [
            (None, None, true),
            (Some("1"), None, true),
            (Some("0"), None, false),
            (Some("off"), None, false),
            (Some("false"), None, false),
            (Some("no"), None, false),
            (None, Some("0"), false),
            (None, Some("off"), false),
            (Some("1"), Some("0"), true),
            (Some("0"), Some("1"), false),
            (Some("  "), Some("0"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_SAMPLER_SANITIZE")
                .env_remove("VICTORY_SAMPLER_SANITIZE");
            if let Some(v) = primary {
                child.env("XIAOHU_SAMPLER_SANITIZE", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_SAMPLER_SANITIZE", v);
            }
            assert!(
                child.status().unwrap().success(),
                "sampler_sanitize case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }

    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    let startup = std::thread::current().id();
    let writes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let bytes = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));

    #[derive(Clone)]
    struct Capture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let cap_writes = writes.clone();
    let cap_bytes = bytes.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer(move || {
            assert_eq!(std::thread::current().id(), startup);
            cap_writes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Capture(cap_bytes.clone())
        })
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();

    // Before startup init, defaults to true without logging or reading env on worker threads.
    assert!(std::thread::spawn(sampler_sanitize).join().unwrap());
    assert_eq!(writes.load(std::sync::atomic::Ordering::Relaxed), 0);

    init_sampler_sanitize();
    assert_eq!(std::thread::spawn(sampler_sanitize).join().unwrap(), expect);
    init_sampler_sanitize();
    assert_eq!(writes.load(std::sync::atomic::Ordering::Relaxed), 1);

    let logged = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
    assert!(
        logged.contains("XIAOHU_SAMPLER_SANITIZE"),
        "missing switch name in log: {logged}"
    );
}

#[test]
fn small_card_stream_guard_startup_thread() {
    startup_test::check(
        "XIAOHU_SMALL_CARD_STREAM_GUARD",
        init_small_card_stream_guard,
        small_card_stream_guard,
    );
}
#[test]
fn small_card_stream_guard_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_SMALL_CARD_STREAM_GUARD_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_SMALL_CARD_STREAM_GUARD_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_SMALL_CARD_STREAM_GUARD")
                .env_remove("VICTORY_SMALL_CARD_STREAM_GUARD");
            if let Some(v) = primary {
                child.env("XIAOHU_SMALL_CARD_STREAM_GUARD", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_SMALL_CARD_STREAM_GUARD", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(small_card_stream_guard).join().unwrap());
    init_small_card_stream_guard();
    assert_eq!(std::thread::spawn(small_card_stream_guard).join().unwrap(), expect);
}

#[test]
fn compute_spec_parse_cases() {
    assert_eq!(parse_compute_spec(None, None), ComputeSpecMode::Off);
    assert_eq!(parse_compute_spec(Some("0"), None), ComputeSpecMode::Off);
    assert_eq!(parse_compute_spec(Some("off"), Some("1")), ComputeSpecMode::Off);
    assert_eq!(parse_compute_spec(Some("bogus"), Some("1")), ComputeSpecMode::Off);
    assert_eq!(parse_compute_spec(Some("1"), None), ComputeSpecMode::On);
    assert_eq!(parse_compute_spec(Some("ON"), None), ComputeSpecMode::On);
    assert_eq!(parse_compute_spec(None, Some("true")), ComputeSpecMode::On);
    assert_eq!(parse_compute_spec(Some("report"), None), ComputeSpecMode::Report);
    assert_eq!(parse_compute_spec(None, Some("REPORT")), ComputeSpecMode::Report);
}
#[test]
fn compute_spec_startup_thread() {
    startup_test::check(
        "XIAOHU_COMPUTE_SPEC",
        init_compute_spec,
        compute_spec,
    );
}
#[test]
fn compute_spec_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_COMPUTE_SPEC_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_COMPUTE_SPEC_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, &str); 6] = [
            (None, Some("1"), "on"),
            (None, Some("0"), "off"),
            (Some("0"), Some("1"), "off"),
            (None, Some("report"), "report"),
            (Some(" \" RePoRt \" "), Some("1"), "report"),
            (None, Some("\"REPORT\""), "report"),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, expect)
                .env_remove("XIAOHU_COMPUTE_SPEC")
                .env_remove("VICTORY_COMPUTE_SPEC");
            if let Some(v) = primary {
                child.env("XIAOHU_COMPUTE_SPEC", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_COMPUTE_SPEC", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = match std::env::var(EXPECT).as_deref() {
        Ok("on") => ComputeSpecMode::On,
        Ok("report") => ComputeSpecMode::Report,
        _ => ComputeSpecMode::Off,
    };
    assert_eq!(
        std::thread::spawn(compute_spec_mode).join().unwrap(),
        ComputeSpecMode::Off
    );
    init_compute_spec();
    assert_eq!(
        std::thread::spawn(compute_spec_mode).join().unwrap(),
        expect
    );
}

#[test]
fn keep_empty_tex_heaps_startup_thread() {
    startup_test::check(
        "XIAOHU_KEEP_EMPTY_TEX_HEAPS",
        init_keep_empty_tex_heaps,
        keep_empty_tex_heaps,
    );
}
#[test]
fn keep_empty_tex_heaps_victory_alias() {
    const CHILD: &str = "XIAOHU_TEST_KEEP_EMPTY_TEX_HEAPS_ALIAS";
    const EXPECT: &str = "XIAOHU_TEST_KEEP_EMPTY_TEX_HEAPS_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_KEEP_EMPTY_TEX_HEAPS")
                .env_remove("VICTORY_KEEP_EMPTY_TEX_HEAPS");
            if let Some(v) = primary {
                child.env("XIAOHU_KEEP_EMPTY_TEX_HEAPS", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_KEEP_EMPTY_TEX_HEAPS", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(keep_empty_tex_heaps).join().unwrap());
    init_keep_empty_tex_heaps();
    assert_eq!(std::thread::spawn(keep_empty_tex_heaps).join().unwrap(), expect);
}

#[test]
fn capture_full_startup_thread() {
    startup_test::check("XIAOHU_CAPTURE_FULL", init_capture_full, capture_full);
}

#[test]
fn capture_full_victory_alias() {
    const CHILD: &str = "TEST_CAPTURE_FULL_ALIAS";
    const EXPECT: &str = "TEST_CAPTURE_FULL_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 3] = [
            (None, Some("1"), true),
            (None, Some("0"), false),
            (Some("0"), Some("1"), false),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_CAPTURE_FULL")
                .env_remove("VICTORY_CAPTURE_FULL");
            if let Some(v) = primary {
                child.env("XIAOHU_CAPTURE_FULL", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_CAPTURE_FULL", v);
            }
            assert!(
                child.status().unwrap().success(),
                "alias case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(capture_full).join().unwrap());
    init_capture_full();
    assert_eq!(std::thread::spawn(capture_full).join().unwrap(), expect);
}

#[test]
fn capture_async_startup_thread_and_alias() {
    const CHILD: &str = "TEST_CAPTURE_ASYNC_CHILD";
    const EXPECT: &str = "TEST_CAPTURE_ASYNC_EXPECT";
    if std::env::var(CHILD).as_deref() != Ok("1") {
        let test = std::thread::current().name().unwrap().to_owned();
        let cases: [(Option<&str>, Option<&str>, bool); 5] = [
            (None, None, true),
            (Some("0"), None, false),
            (Some("1"), None, true),
            (None, Some("0"), false),
            (Some("1"), Some("0"), true),
        ];
        for (primary, alias, expect) in cases {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", &test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env_remove("XIAOHU_CAPTURE_ASYNC")
                .env_remove("VICTORY_CAPTURE_ASYNC");
            if let Some(v) = primary {
                child.env("XIAOHU_CAPTURE_ASYNC", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_CAPTURE_ASYNC", v);
            }
            assert!(
                child.status().unwrap().success(),
                "capture_async case primary={primary:?} alias={alias:?} expect={expect} failed"
            );
        }
        return;
    }
    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    assert!(!std::thread::spawn(capture_async).join().unwrap());
    init_capture_async();
    assert_eq!(std::thread::spawn(capture_async).join().unwrap(), expect);
}
/// Where a tri-state CPU fast-path switch got its effective value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuSwitchSource {
    Default,
    Switch,
    MasterOff,
}

impl CpuSwitchSource {
    pub const fn label(self) -> &'static str {
        match self {
            CpuSwitchSource::Default => "default",
            CpuSwitchSource::Switch => "switch",
            CpuSwitchSource::MasterOff => "master off",
        }
    }
}

/// Public tri-state value reported for each of the 13 CPU fast-path switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuFastMode {
    Off,
    On,
    Verify,
}

impl CpuFastMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            CpuFastMode::Off => "off",
            CpuFastMode::On => "on",
            CpuFastMode::Verify => "verify",
        }
    }
}

/// One of the 13 CPU fast-path switches, its effective mode, and where it came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuFastSwitch {
    pub name: &'static str,
    pub alias: &'static str,
    pub mode: CpuFastMode,
    pub source: CpuSwitchSource,
}

/// Snapshot of the master `XIAOHU_CPU_FAST` switch and all 13 CPU fast-path switches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CpuFastReport {
    pub master_on: bool,
    pub switches: [CpuFastSwitch; 13],
}

/// Parses the master `XIAOHU_CPU_FAST` / `VICTORY_CPU_FAST` switch (default ON).
/// `XIAOHU_CPU_FAST` takes precedence over `VICTORY_CPU_FAST` when set and non-empty.
/// Returns `(master_on, unrecognized_raw)`.
pub(crate) fn parse_cpu_fast_master<'a>(
    xiaohu: Option<&'a str>,
    victory: Option<&'a str>,
) -> (bool, Option<&'a str>) {
    let raw = xiaohu
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| victory.map(str::trim).filter(|v| !v.is_empty()));
    let Some(v) = raw else {
        return (true, None);
    };
    match word_of(v) {
        Some(on) => (on, None),
        None => (true, Some(v)),
    }
}

/// Effective value of the master `XIAOHU_CPU_FAST` / `VICTORY_CPU_FAST` switch (default ON).
#[inline]
pub(crate) fn cpu_fast_master() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let x = std::env::var("XIAOHU_CPU_FAST").ok();
        let v = std::env::var("VICTORY_CPU_FAST").ok();
        let (on, bad) = parse_cpu_fast_master(x.as_deref(), v.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                var = "XIAOHU_CPU_FAST",
                value = raw,
                "unrecognized switch value; leaving on"
            );
        }
        on
    })
}

/// Tri-state mode for default-on performance switches with a side-by-side
/// verification mode (`=verify`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OptMode {
    Off,
    On,
    Verify,
}

impl OptMode {
    #[inline(always)]
    pub(crate) fn is_on(self) -> bool {
        matches!(self, OptMode::On)
    }

    #[inline(always)]
    pub(crate) fn is_verify(self) -> bool {
        matches!(self, OptMode::Verify)
    }

    #[inline(always)]
    pub(crate) fn active(self) -> bool {
        self != OptMode::Off
    }

    const fn into_public(self) -> CpuFastMode {
        match self {
            OptMode::Off => CpuFastMode::Off,
            OptMode::On => CpuFastMode::On,
            OptMode::Verify => CpuFastMode::Verify,
        }
    }
}

fn parse_opt_mode_with_master<'a>(
    primary: Option<&'a std::ffi::OsStr>,
    alias: Option<&'a std::ffi::OsStr>,
    master_on: bool,
) -> (OptMode, CpuSwitchSource, Option<&'a str>) {
    let default = if master_on {
        (OptMode::On, CpuSwitchSource::Default)
    } else {
        (OptMode::Off, CpuSwitchSource::MasterOff)
    };
    let raw = primary
        .and_then(|v| v.to_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| {
            alias
                .and_then(|v| v.to_str())
                .map(str::trim)
                .filter(|v| !v.is_empty())
        });
    let Some(v) = raw else {
        return (default.0, default.1, None);
    };
    let word = xiaohu_core::switch::unquoted(v);
    match xiaohu_core::switch::on_off(word) {
        Some(false) => (OptMode::Off, CpuSwitchSource::Switch, None),
        Some(true) => (OptMode::On, CpuSwitchSource::Switch, None),
        None if word.eq_ignore_ascii_case("verify") => (OptMode::Verify, CpuSwitchSource::Switch, None),
        None => (default.0, default.1, Some(v)),
    }
}

#[cfg(test)]
fn parse_opt_mode(primary: Option<&std::ffi::OsStr>, alias: Option<&std::ffi::OsStr>) -> OptMode {
    parse_opt_mode_with_master(primary, alias, true).0
}

#[inline]
fn env_opt_mode_entry(
    cell: &OnceLock<(OptMode, CpuSwitchSource)>,
    var: &str,
    alias: &str,
) -> (OptMode, CpuSwitchSource) {
    *cell.get_or_init(|| {
        let master_on = cpu_fast_master();
        let x = std::env::var_os(var);
        let v = std::env::var_os(alias);
        let (mode, source, bad) = parse_opt_mode_with_master(x.as_deref(), v.as_deref(), master_on);
        if let Some(raw) = bad {
            let fallback = mode.into_public().as_str();
            tracing::warn!(
                var,
                value = raw,
                fallback,
                "unrecognized switch value; using default"
            );
        }
        (mode, source)
    })
}

#[inline]
pub(crate) fn env_bool(cell: &OnceLock<bool>, var: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let on = flag_on(var, std::env::var_os(var).as_deref());
        tracing::info!(on, "perf: {label} ({var})");
        on
    })
}

/// Default-ON boolean switch supporting both `XIAOHU_*` and `VICTORY_*` names.
#[inline]
pub(crate) fn env_bool_alias(cell: &OnceLock<bool>, var: &str, alias: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let on = xiaohu_core::switch::asked_either(var, alias).unwrap_or(true);
        tracing::info!(on, "perf: {label} ({var})");
        on
    })
}

/// [`env_bool_alias`] by its other name.
#[inline]
pub(crate) fn env_bool_with_alias(
    cell: &OnceLock<bool>,
    var: &str,
    alias: &str,
    label: &str,
) -> bool {
    env_bool_alias(cell, var, alias, label)
}

pub fn prewarm_xma_codebooks() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    prewarm_enabled(
        &ON,
        "XIAOHU_PREWARM_XMA_CODEBOOKS",
        "build XMA codebooks during title loading",
    )
}

#[allow(dead_code)]
#[inline]
pub(crate) fn env_bool_default_off(cell: &OnceLock<bool>, var: &str, label: &str) -> bool {
    *cell.get_or_init(|| {
        let on = flag_on_default_off(std::env::var_os(var).as_deref());
        tracing::info!(on, "perf: {label} ({var})");
        on
    })
}

#[inline]
pub(crate) fn env_bool_default_off_with_alias(
    cell: &OnceLock<bool>,
    primary: &str,
    alias: &str,
    label: &str,
) -> bool {
    *cell.get_or_init(|| {
        let on = opt_in_with_alias(primary, alias);
        tracing::info!(on, "perf: {label} ({primary})");
        on
    })
}

/// Request worker placement by role on Intel hybrid hosts.
pub fn hybrid_workers_requested() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_HYBRID_WORKERS", "Intel hybrid worker placement")
}

/// Whether the card's clock, power and heat are read for the log
/// (`crate::cardclock`; default off).
pub(crate) fn card_clocks() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_CARD_CLOCKS",
        "VICTORY_CARD_CLOCKS",
        "the card's clock, power and heat in the log",
    )
}

/// Whether startup CPU topology reporting was explicitly requested.
pub fn diag_topology() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_DIAG_TOPOLOGY", "startup CPU topology")
}

/// Only consult the legacy name when the primary name is unset. Even a
/// malformed primary value must keep an opt-in feature disabled.
pub(crate) fn opt_in_with_alias(primary: &str, alias: &str) -> bool {
    let value = std::env::var_os(primary).or_else(|| std::env::var_os(alias));
    flag_on_default_off(value.as_deref())
}

/// Whether the value of the default-on switch `var` leaves it on: unset, blank,
/// or anything but an off word (`0`, `off`, `false`, `no`). Any case, and the
/// spaces and quotes a `.cmd` keeps (`set XIAOHU_OPT_COPY_BATCH=0 `) do not
/// count; a word that is none of the switch words is named in the log.
fn flag_on(var: &str, value: Option<&std::ffi::OsStr>) -> bool {
    xiaohu_core::switch::asked_in(var, value).unwrap_or(true)
}

/// The switch word `text` is, read as `xiaohu_core::switch` reads it: `None`
/// for any other text.
fn word_of(text: &str) -> Option<bool> {
    xiaohu_core::switch::on_off(xiaohu_core::switch::unquoted(text))
}

/// Whether an opt-in (default-off) flag is enabled: `1`, `on`, `true`, or `yes`,
/// in any case, whatever spaces and quotes are around it.
#[allow(dead_code)]
fn flag_on_default_off(value: Option<&std::ffi::OsStr>) -> bool {
    xiaohu_core::switch::explicit_on(value)
}

#[inline]
pub(crate) fn fast_heap_tables() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "XIAOHU_FAST_HEAP_TABLES", "fast heap table cache")
}

#[inline]
pub(crate) fn opt_copy_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "XIAOHU_OPT_COPY_BATCH", "copy-upload batching & coalescing")
}

#[inline]
pub(crate) fn opt_view_mirror() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "XIAOHU_OPT_VIEW_MIRROR", "descriptor view mirror fast path")
}

#[inline]
pub(crate) fn opt_list_reuse() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "XIAOHU_OPT_LIST_REUSE", "command-list reset/recycle fast path")
}
#[inline]
pub(crate) fn opt_release_held() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_OPT_RELEASE_HELD",
        "non-blocking release_held + bounded COM reaper",
    )
}

/// Whether to install the title's native fence wait detour on supported builds.
pub fn opt_fence_wait() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "XIAOHU_OPT_FENCE_WAIT", "title fence wait")
}

#[inline]
pub(crate) fn opt_skip_untouched_lists() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_OPT_SKIP_UNTOUCHED_LISTS",
        "skip submitting untouched title command lists",
    )
}

#[inline]
pub(crate) fn opt_dedup_fixed_state() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_OPT_DEDUP_FIXED_STATE",
        "deduplicate redundant fixed-function state calls",
    )
}

/// `XIAOHU_OPT_RECORD_PRIORITY` (alias `VICTORY_OPT_RECORD_PRIORITY`, opt-in,
/// unlike the flags above): 1 (`1` or `on`) raises the title's recording
/// threads to `THREAD_PRIORITY_HIGHEST` (`crate::list`'s `recording_priority`);
/// 2 (`ab`) switches that at every frame-rate line, for a measurement in one
/// run; 0 (unset or anything else) leaves them as the title made them.
///
/// Windows only, as the docs say: off Windows the setting is not read here
/// at all and every reader reports 0, so raising the threads and the `ab`
/// line are silent no-ops.
pub(crate) fn opt_record_priority() -> u8 {
    #[cfg(windows)]
    {
        *RECORD_PRIORITY.get_or_init(|| {
            let value = std::env::var_os("XIAOHU_OPT_RECORD_PRIORITY")
                .or_else(|| std::env::var_os("VICTORY_OPT_RECORD_PRIORITY"));
            let mode = record_priority_mode(value.as_deref());
            if let Some(what) = record_priority_text(mode) {
                tracing::info!(mode, "perf: {what} (XIAOHU_OPT_RECORD_PRIORITY)");
            }
            mode
        })
    }
    #[cfg(not(windows))]
    {
        0
    }
}

/// [`opt_record_priority`]'s mode, read once.
#[cfg(windows)]
static RECORD_PRIORITY: OnceLock<u8> = OnceLock::new();

/// [`opt_record_priority`]'s mode if it has been read (at the first reset of
/// a title list), else 0, without reading it: a report line asks this and
/// says nothing of the setting before the title has recorded anything.
/// Off Windows this is 0 without reading, like [`opt_record_priority`].
pub(crate) fn record_priority_if_read() -> u8 {
    #[cfg(windows)]
    {
        RECORD_PRIORITY.get().copied().unwrap_or(0)
    }
    #[cfg(not(windows))]
    {
        0
    }
}

/// The mode a value of `XIAOHU_OPT_RECORD_PRIORITY` asks for, through the
/// shared switch parser (`xiaohu_core::switch::word_in`): the listed words
/// (`0`, `off`, `1`, `on`, `ab`, case-insensitive, padding ignored) map to
/// 0/0/1/1/2; unset or empty is 0, and any other spelling warns and is 0.
/// See [`opt_record_priority`]. Compiled where it is used: Windows builds
/// read it; tests anywhere exercise the parser (off Windows no reader calls
/// it, so a non-Windows build without tests would leave it dead).
#[cfg(any(windows, test))]
fn record_priority_mode(value: Option<&std::ffi::OsStr>) -> u8 {
    match xiaohu_core::switch::word_in(
        "XIAOHU_OPT_RECORD_PRIORITY",
        value,
        &["0", "off", "1", "on", "ab"],
    ) {
        Some("1" | "on") => 1,
        Some("ab") => 2,
        _ => 0,
    }
}

/// What a [`record_priority_mode`] does, for its line at the first read:
/// none for 0, which leaves the threads as the title made them, so a run
/// without the setting says nothing of a priority it never set.
#[cfg(any(windows, test))]
fn record_priority_text(mode: u8) -> Option<&'static str> {
    match mode {
        1 => Some("title recording threads at HIGHEST priority"),
        2 => Some("title recording threads priority switched at every frame-rate line (ab)"),
        _ => None,
    }
}

#[inline]
pub(crate) fn submit_upcast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_SUBMIT_UPCAST", "use the inherited command list interface at submission")
}

#[inline]
pub(crate) fn submit_reuse_ranges() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_SUBMIT_REUSE_RANGES", "skip publishing covered in-flight write ranges")
}

#[inline]
pub(crate) fn opt_target_heap_ranges() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_TARGET_HEAP_RANGES", "reuse target heap starts and bind contiguous RTVs")
}

#[inline]
pub(crate) fn opt_fast_present() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_OPT_FAST_PRESENT",
        "fast-path execute_own and skip redundant backbuffer barrier",
    )
}

#[inline]
pub(crate) fn heap_pass_slot_bitmap() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_HEAP_PASS_SLOT_BITMAP", "track heap-pass candidates in slot bitmaps")
}

#[inline]
pub(crate) fn heap_pass_incremental_snapshot() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(
        &ON,
        "XIAOHU_HEAP_PASS_INCREMENTAL_SNAPSHOT",
        "bound writer lock holds during full heap bitmap snapshots",
    )
}

#[inline]
pub(crate) fn heap_pass_bound_watch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_HEAP_PASS_BOUND_WATCH", "visit each indexed buffer watch at most once per query")
}

#[inline]
pub(crate) fn heap_pass_sources() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_HEAP_PASS_SOURCES", "report sources of slow heap passes")
}

#[inline]
pub fn heap_pass_preresolve() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_with_alias(
        &ON,
        "XIAOHU_HEAP_PASS_PRERESOLVE",
        "VICTORY_HEAP_PASS_PRERESOLVE",
        "pre-resolve heap buffer views ahead on a background worker and batch freed-slot cleanup",
    )
}

#[inline]
pub(crate) fn opt_heap_pass_no_renote() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_HEAP_PASS_NO_RENOTE",
        "skip re-noting buffer slots during heap pass / deferred draw mirror",
    )
}

#[inline]
pub(crate) fn opt_heap_pass_opt() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_HEAP_PASS_OPT",
        "single-resolve heap pass, compact Picks, and batched span refresh",
    )
}

#[inline]
pub(crate) fn opt_heap_pass_parallel() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_HEAP_PASS_PARALLEL",
        "parallelize large heap_buffers passes over scoped worker threads",
    )
}

#[inline]
pub(crate) fn opt_uploaded_copy_pooled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_UPLOADED_COPY_POOLED",
        "place Shadow::uploaded_copy buffers in pooled card heaps",
    )
}

#[inline]
pub(crate) fn opt_pooled_copy_zero() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_POOLED_COPY_ZERO",
        "zero reused pooled uploaded-copy tails and OOM copies on the card",
    )
}

#[inline]
pub(crate) fn opt_shadow_index_keep() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_SHADOW_INDEX_KEEP",
        "keep BufferIndex valid across in-place BUFFERS write-lock updates",
    )
}

#[inline]
pub(crate) fn opt_heap_pass_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(
        &ON,
        "XIAOHU_HEAP_PASS_FAST",
        "order dense heap pass nominations with a bitmap",
    )
}

#[inline]
pub(crate) fn opt_heap_pass_watch_index() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_HEAP_PASS_WATCH_INDEX",
        "use a lazy sorted interval index over Picks::by_watch in heap_buffers",
    )
}

#[inline]
pub(crate) fn opt_heap_pass_claim_early() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_with_alias(
        &ON,
        "XIAOHU_HEAP_PASS_CLAIM_EARLY",
        "VICTORY_HEAP_PASS_CLAIM_EARLY",
        "claim heap pass frame before WHOLE_PASS so sibling recorders do not stall",
    )
}

/// `XIAOHU_RT_READ_IN_PLACE` (alias `VICTORY_RT_READ_IN_PLACE`, default off):
/// the title's inputs of ray-tracing structure builds are read where they are,
/// with the system asked only for what faults (`bvh.rs`, `read_input`).
#[inline]
pub(crate) fn rt_read_in_place() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_RT_READ_IN_PLACE",
        "VICTORY_RT_READ_IN_PLACE",
        "read the inputs of ray-tracing structure builds in place",
    )
}

/// `XIAOHU_FEED_LANE_NEAR` (alias `VICTORY_FEED_LANE_NEAR`, default off): a
/// thread's lane gathers its announcements in ordinary memory and writes them
/// to upload memory at once when it hands them over (`heapfeed_lanes.rs`,
/// `LaneState::land`).
#[inline]
pub(crate) fn feed_lane_near() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_FEED_LANE_NEAR",
        "VICTORY_FEED_LANE_NEAR",
        "gather a thread's announcements to the fed graphics heap in ordinary memory first",
    )
}

/// `XIAOHU_HEAP_PASS_WAIT` (alias `VICTORY_HEAP_PASS_WAIT`, default on): a
/// submission waits for the frame's heap pass while a recording thread still
/// makes it (`crate::draw::wait_for_heap_pass`).
#[inline]
pub(crate) fn heap_pass_wait() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_with_alias(
        &ON,
        "XIAOHU_HEAP_PASS_WAIT",
        "VICTORY_HEAP_PASS_WAIT",
        "a submission waits for the frame's heap pass while a recording thread still makes it",
    )
}

/// `XIAOHU_FEED_LANE_HANDOVER` (alias `VICTORY_FEED_LANE_HANDOVER`, default
/// on): what a thread's lane hands to the feed stays visible to submissions on
/// the way, and a copy's place in the order is taken before its bytes
/// (`heapfeed_lanes.rs`, `hand_over`).
#[inline]
pub(crate) fn feed_lane_handover() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_with_alias(
        &ON,
        "XIAOHU_FEED_LANE_HANDOVER",
        "VICTORY_FEED_LANE_HANDOVER",
        "a submission waits for announcements on their way from a thread's lane to the fed graphics heap",
    )
}

/// `XIAOHU_FEED_TAKE_ORDER` (alias `VICTORY_FEED_TAKE_ORDER`, default on): a
/// submission takes the feed's copies up to its own place in their order and
/// leaves later ones to the next, so that no later submission puts older bytes
/// over newer ones (`heapfeed_lanes.rs`, `cut`). Apart from
/// [`feed_lane_handover`], which it needs, so that it can go off alone.
#[inline]
pub(crate) fn feed_take_order() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_with_alias(
        &ON,
        "XIAOHU_FEED_TAKE_ORDER",
        "VICTORY_FEED_TAKE_ORDER",
        "copies into the fed graphics heap keep their order from one submission to the next",
    )
}

/// `XIAOHU_TEST_FEED_HANDOVER_STALL_MS` (test only, unset: none, at most 200):
/// every 64th hand-over of a lane with announcements in it takes this long, as
/// on a thread the system takes off its processor.
#[inline]
pub(crate) fn test_feed_handover_stall() -> Option<std::time::Duration> {
    static STALL: OnceLock<Option<std::time::Duration>> = OnceLock::new();
    *STALL.get_or_init(|| {
        let ms = std::env::var("XIAOHU_TEST_FEED_HANDOVER_STALL_MS").ok()?.trim().parse::<u64>().ok()?.min(200);
        (ms != 0).then(|| {
            tracing::warn!(ms, "test: every 64th hand-over of a feed lane is held up (XIAOHU_TEST_FEED_HANDOVER_STALL_MS)");
            std::time::Duration::from_millis(ms)
        })
    })
}

/// `XIAOHU_PIECE_REST` (alias `VICTORY_PIECE_REST`, default on): the card
/// memory of a released piece of streamed geometry is given again only once
/// the lists recorded before its release have been sent and have run
/// (`crate::pieces`, `Resting`). Off: once the submissions counted at the
/// release have run.
#[inline]
pub(crate) fn piece_rest() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_with_alias(
        &ON,
        "XIAOHU_PIECE_REST",
        "VICTORY_PIECE_REST",
        "the card memory of released geometry rests until the lists recorded before its release have run",
    )
}

/// `XIAOHU_PIECES_MAKE_OFF_LOCK` (alias `VICTORY_PIECES_MAKE_OFF_LOCK`, default
/// off): the buffers of streamed geometry and the card memory of their chunks
/// are made with the lock of their table let go (`crate::pieces`,
/// `room_off_lock`). Off: under it, and submissions, the pager and recording
/// threads wait for the driver.
#[inline]
pub(crate) fn pieces_make_off_lock() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_PIECES_MAKE_OFF_LOCK",
        "VICTORY_PIECES_MAKE_OFF_LOCK",
        "buffers and card memory of streamed geometry are made with their table's lock let go",
    )
}

/// `XIAOHU_VIEW_KEEPS_TARGET` (alias `VICTORY_VIEW_KEEPS_TARGET`, default off): a
/// texture made for a shader view the title placed at the address of one of
/// its targets does not stand for that target
/// (`crate::resource::lies_at`). Off: it does, and views placed there in
/// other formats find it instead of what the title drew.
#[inline]
pub(crate) fn view_keeps_target() -> bool {
    #[cfg(test)]
    if test_switch::asked("XIAOHU_VIEW_KEEPS_TARGET") {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_VIEW_KEEPS_TARGET",
        "VICTORY_VIEW_KEEPS_TARGET",
        "a texture made for a placed view does not take a target's place",
    )
}

/// `XIAOHU_POOL_RETIRE_BY_LOOK` (alias `VICTORY_POOL_RETIRE_BY_LOOK`, default
/// off): once a replaced layout of the alias pool has settled
/// (`XIAOHU_POOL_RETIRE`), the view slots that still show it are left to the
/// look of the next submission, which first waits for what the card runs
/// (`crate::poolheap::sweep_retired`). Off: they are written at once, while
/// submissions in the air may read them.
#[inline]
pub(crate) fn pool_retire_by_look() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_POOL_RETIRE_BY_LOOK",
        "VICTORY_POOL_RETIRE_BY_LOOK",
        "view slots of a replaced alias pool are made again only behind the submissions that may read them",
    )
}

/// `XIAOHU_POOL_MAKE_APART` (alias `VICTORY_POOL_MAKE_APART`, default off): a
/// layout of the alias pool is worked out and its heap made with the pool's
/// lock let go (`crate::poolheap`, `place_in`). Off: under it, and submissions
/// and every thread that makes or releases a resource wait meanwhile.
#[inline]
pub(crate) fn pool_make_apart() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_POOL_MAKE_APART",
        "VICTORY_POOL_MAKE_APART",
        "a layout of the alias pool and its heap are made with the pool's lock let go",
    )
}

/// `XIAOHU_POOL_SLOT_MARKS` (alias `VICTORY_POOL_SLOT_MARKS`, default off): the
/// view slots that still show a replaced alias pool are looked for among the
/// slots marked as showing a resource of the pool
/// (`crate::descriptor::host`, `poolslots.rs`). Off: among all of them, half a
/// million and more, under the submission lock.
#[inline]
pub(crate) fn pool_slot_marks() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_POOL_SLOT_MARKS",
        "VICTORY_POOL_SLOT_MARKS",
        "view slots of a replaced alias pool are looked for among marked slots alone",
    )
}

/// `XIAOHU_POOL_OVERLAP_CHECK` (alias `VICTORY_POOL_OVERLAP_CHECK`, default off;
/// on in diagnostics builds): follow, at every list submitted, which textures
/// of the alias pool are live over the same memory, for the log only
/// (`crate::poolheap::note_submitted_pool_textures`).
#[inline]
pub(crate) fn pool_overlap_check() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let read: fn(&OnceLock<bool>, &str, &str, &str) -> bool =
        if cfg!(feature = "diagnostics") { env_bool_with_alias } else { env_bool_default_off_with_alias };
    read(
        &ON,
        "XIAOHU_POOL_OVERLAP_CHECK",
        "VICTORY_POOL_OVERLAP_CHECK",
        "tell of alias-pool textures live over the same memory",
    )
}

/// `XIAOHU_TEST_PIECE_ZERO=1` (test only, unset: off): the card memory of a
/// released piece is filled with zeros when it is free again, so that a list
/// that still reads it draws nothing there.
#[inline]
pub(crate) fn test_piece_zero() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("XIAOHU_TEST_PIECE_ZERO").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::warn!("test: the card memory of released geometry is filled with zeros once it is free (XIAOHU_TEST_PIECE_ZERO)");
        }
        on
    })
}

/// `XIAOHU_TEST_SMALL_COPY_FILL=1` (test only, unset: off): with
/// `XIAOHU_SMALL_COPY_PACK=1`, places of small copies are written over with ones
/// before they are used again (`crate::smallpack::fill_used`).
#[inline]
pub(crate) fn test_small_copy_fill() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("XIAOHU_TEST_SMALL_COPY_FILL").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::warn!("test: used places of small copies are written over with ones (XIAOHU_TEST_SMALL_COPY_FILL)");
        }
        on
    })
}

/// `XIAOHU_TEST_RT_REFUSE_TOPS=1` (test only, unset: off): in 16 of every 64
/// frames each top-level structure build is refused, as where there is no memory
/// for it.
#[inline]
pub(crate) fn test_rt_refuse_tops() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("XIAOHU_TEST_RT_REFUSE_TOPS").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::warn!("test: in 16 of every 64 frames top-level ray-tracing builds are refused (XIAOHU_TEST_RT_REFUSE_TOPS)");
        }
        on
    })
}

/// `XIAOHU_TEST_SUBMIT_STALL_MS` (test only, unset: none, at most 200): every
/// 16th submission takes this long between its start and its number.
#[inline]
pub(crate) fn test_submit_stall() -> Option<std::time::Duration> {
    static STALL: OnceLock<Option<std::time::Duration>> = OnceLock::new();
    *STALL.get_or_init(|| {
        let ms = std::env::var("XIAOHU_TEST_SUBMIT_STALL_MS").ok()?.trim().parse::<u64>().ok()?.min(200);
        (ms != 0).then(|| {
            tracing::warn!(ms, "test: every 16th submission is held up before it is counted (XIAOHU_TEST_SUBMIT_STALL_MS)");
            std::time::Duration::from_millis(ms)
        })
    })
}

/// `XIAOHU_UPLOAD_RESERVE` (alias `VICTORY_UPLOAD_RESERVE`, default on): 8 MB of
/// upload memory kept from the first submission on, through which bytes that
/// found none go up ahead of the lists that read them (`crate::upload_reserve`).
#[inline]
pub(crate) fn upload_reserve() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_with_alias(
        &ON,
        "XIAOHU_UPLOAD_RESERVE",
        "VICTORY_UPLOAD_RESERVE",
        "upload memory kept for a submission's bytes that find none",
    )
}

/// `XIAOHU_PIPELINE_LATER` (alias `VICTORY_PIPELINE_LATER`, default on): a
/// pipeline the host refused for want of memory is made later, once there is
/// memory again (`crate::pipeline::make::refused`). Off, it stays missing
/// until the game is started again.
pub(crate) fn pipeline_later() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_with_alias(
        &ON,
        "XIAOHU_PIPELINE_LATER",
        "VICTORY_PIPELINE_LATER",
        "pipelines refused for want of memory are made later",
    )
}

/// `XIAOHU_TEST_UPLOAD_REFUSE` (test only, unset: none, `2..=1000`): of the
/// asks for upload memory whose bytes can be owed, one in so many is let
/// through and the others are refused, as by a PC whose memory is used up.
#[inline]
pub(crate) fn test_upload_refuse() -> Option<u64> {
    static EACH: OnceLock<Option<u64>> = OnceLock::new();
    *EACH.get_or_init(|| {
        let each = std::env::var("XIAOHU_TEST_UPLOAD_REFUSE").ok()?.trim().parse::<u64>().ok()?.min(1000);
        (each > 1).then(|| {
            tracing::warn!(each, "test: only one ask for upload memory in this many is let through (XIAOHU_TEST_UPLOAD_REFUSE)");
            each
        })
    })
}

/// What a submission does about buffer views written since the last heap pass
/// ([`heap_pass_catch_up`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CatchUp {
    /// Counts only.
    Off,
    /// Makes them for lists recorded before the frame count moved, unless a
    /// recording thread has begun the frame's pass: then waits for that one.
    Behind,
    /// ... and for submissions with a program that poses bodies and picks
    /// views by index (`crate::cullfirst::IndexUser::Body`).
    Bodies,
    /// Makes them for every submission whose lists pick views by index.
    All,
}

/// `XIAOHU_HEAP_PASS_CATCH_UP` (alias `VICTORY_HEAP_PASS_CATCH_UP`, default
/// `1`): `0` off, `1` lists recorded before the frame count moved, `skin` those
/// and lists that pose bodies, `2` every submission
/// (`crate::draw::before_submission`).
#[inline]
pub(crate) fn heap_pass_catch_up() -> CatchUp {
    static MODE: OnceLock<CatchUp> = OnceLock::new();
    *MODE.get_or_init(|| {
        let raw = std::env::var("XIAOHU_HEAP_PASS_CATCH_UP")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| std::env::var("VICTORY_HEAP_PASS_CATCH_UP").ok());
        let mode = parse_catch_up(raw.as_deref());
        tracing::info!(
            ?mode,
            "heap pass: lists recorded before the frame count moved get the views written for them at their submission \
             (XIAOHU_HEAP_PASS_CATCH_UP: 0 off, 1 those lists, skin also lists that pose bodies, 2 every submission)"
        );
        mode
    })
}

fn parse_catch_up(raw: Option<&str>) -> CatchUp {
    match raw.map(|v| xiaohu_core::switch::unquoted(v).to_ascii_lowercase()).as_deref() {
        Some("0" | "off" | "false" | "no") => CatchUp::Off,
        Some("2" | "all") => CatchUp::All,
        Some("skin") => CatchUp::Bodies,
        _ => CatchUp::Behind,
    }
}

#[cfg(test)]
#[test]
fn heap_pass_catch_up_makes_views_for_bodies_only_when_asked() {
    for unset in [None, Some(""), Some("1"), Some("on")] {
        assert_eq!(parse_catch_up(unset), CatchUp::Behind, "{unset:?}");
    }
    assert_eq!(parse_catch_up(Some(" Skin ")), CatchUp::Bodies);
    assert_eq!(parse_catch_up(Some("2")), CatchUp::All);
    assert_eq!(parse_catch_up(Some("0")), CatchUp::Off);
}

/// What a submission does about the views its lists pick by index and the
/// frame's heap pass left null ([`heap_late_views`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LateViews {
    Off,
    /// Changes nothing, and counts the views that go to the card null.
    Count,
    /// Makes them.
    On,
    /// Makes them, and counts what is null all the same.
    Verify,
}

impl LateViews {
    pub(crate) fn makes(self) -> bool {
        matches!(self, Self::On | Self::Verify)
    }

    pub(crate) fn counts(self) -> bool {
        matches!(self, Self::Count | Self::Verify)
    }
}

/// `XIAOHU_HEAP_LATE_VIEWS` (alias `VICTORY_HEAP_LATE_VIEWS`, default `0`):
/// `1` makes the buffer views written since the frame's heap pass at the
/// submission of lists that pick views by index (`crate::draw::before_submission`,
/// `LateCopies`); `count` only counts, `verify` does both.
#[inline]
pub(crate) fn heap_late_views() -> LateViews {
    static MODE: OnceLock<LateViews> = OnceLock::new();
    *MODE.get_or_init(|| {
        let raw = std::env::var("XIAOHU_HEAP_LATE_VIEWS")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| std::env::var("VICTORY_HEAP_LATE_VIEWS").ok());
        let mode = parse_late_views(raw.as_deref());
        tracing::info!(
            ?mode,
            "heap pass: views written since the frame's pass are made at the submission of the lists that may pick them \
             (XIAOHU_HEAP_LATE_VIEWS: 0 off, 1 on, count only counts, verify both)"
        );
        mode
    })
}

fn parse_late_views(raw: Option<&str>) -> LateViews {
    match raw.map(|v| xiaohu_core::switch::unquoted(v).to_ascii_lowercase()).as_deref() {
        Some("1" | "on" | "true" | "yes") => LateViews::On,
        Some("count") => LateViews::Count,
        Some("verify") => LateViews::Verify,
        _ => LateViews::Off,
    }
}

#[cfg(test)]
#[test]
fn late_views_are_made_only_when_asked() {
    for off in [None, Some(""), Some("0"), Some("off"), Some("perhaps")] {
        assert_eq!(parse_late_views(off), LateViews::Off, "{off:?}");
    }
    assert_eq!(parse_late_views(Some(" On ")), LateViews::On);
    assert_eq!(parse_late_views(Some("verify")), LateViews::Verify);
    let count = parse_late_views(Some("count"));
    assert!(count.counts() && !count.makes());
    assert!(!LateViews::On.counts() && !LateViews::Off.counts());
}

/// `XIAOHU_TEST_FRAME_COUNT_HOLD_MS` (test only, unset: none, at most 200):
/// the title's submit thread sleeps this long before it moves the frame
/// count, as one that is behind does, while the next frame is recorded.
#[inline]
pub(crate) fn test_frame_count_hold() -> Option<std::time::Duration> {
    static HOLD: OnceLock<Option<std::time::Duration>> = OnceLock::new();
    *HOLD.get_or_init(|| {
        let ms = std::env::var("XIAOHU_TEST_FRAME_COUNT_HOLD_MS").ok()?.trim().parse::<u64>().ok()?.min(200);
        (ms != 0).then(|| {
            tracing::warn!(ms, "test: the frame count is held back at every frame (XIAOHU_TEST_FRAME_COUNT_HOLD_MS)");
            std::time::Duration::from_millis(ms)
        })
    })
}

/// `XIAOHU_TEST_FRESH_VIEWS_HOLD_MS` (test only, unset: none, at most 200):
/// the title's submit thread sleeps this long before the submission that
/// brings the first bytes of copies a heap pass has shown already, while the
/// lists on the card may read them (`crate::draw`, `FreshViews`).
#[inline]
pub(crate) fn test_fresh_views_hold() -> Option<std::time::Duration> {
    static HOLD: OnceLock<Option<std::time::Duration>> = OnceLock::new();
    *HOLD.get_or_init(|| {
        let ms = std::env::var("XIAOHU_TEST_FRESH_VIEWS_HOLD_MS").ok()?.trim().parse::<u64>().ok()?.min(200);
        (ms != 0).then(|| {
            tracing::warn!(ms, "test: the first bytes of copies a heap pass shows are held back (XIAOHU_TEST_FRESH_VIEWS_HOLD_MS)");
            std::time::Duration::from_millis(ms)
        })
    })
}

/// `XIAOHU_TEST_THIN_STALL_MS` (test only, unset: none, at most 200): each of
/// our translating threads waits this long before it begins with a recording
/// (`crate::list`'s `thin`), so that most are translated as late as can be.
#[inline]
pub(crate) fn test_thin_stall() -> Option<std::time::Duration> {
    static STALL: OnceLock<Option<std::time::Duration>> = OnceLock::new();
    *STALL.get_or_init(|| {
        let ms = std::env::var("XIAOHU_TEST_THIN_STALL_MS").ok()?.trim().parse::<u64>().ok()?.min(200);
        (ms != 0).then(|| {
            tracing::warn!(ms, "test: the threads that translate lists begin late (XIAOHU_TEST_THIN_STALL_MS)");
            std::time::Duration::from_millis(ms)
        })
    })
}

/// `XIAOHU_TEST_HEAP_PASS_STALL_MS` (test only, unset: none, at most 200): the
/// thread that makes the frame's heap pass sleeps this long in it, as one
/// the system takes off its processor does.
#[inline]
pub(crate) fn test_heap_pass_stall() -> Option<std::time::Duration> {
    static STALL: OnceLock<Option<std::time::Duration>> = OnceLock::new();
    *STALL.get_or_init(|| {
        let ms = std::env::var("XIAOHU_TEST_HEAP_PASS_STALL_MS").ok()?.trim().parse::<u64>().ok()?.min(200);
        (ms != 0).then(|| {
            tracing::warn!(ms, "test: every heap pass is held up (XIAOHU_TEST_HEAP_PASS_STALL_MS)");
            std::time::Duration::from_millis(ms)
        })
    })
}

#[inline]
pub(crate) fn opt_card_dirty_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_with_alias(
        &ON,
        "XIAOHU_CARD_DIRTY_FAST",
        "VICTORY_CARD_DIRTY_FAST",
        "lock-free card_dirty fast path skipping CARDED/dirty/sent locks when clean",
    )
}

#[inline]
pub(crate) fn opt_shadow_aug_tree() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_SHADOW_AUG_TREE",
        "maintain incremental 2-level augmented interval index in shadow::Buffers without full rebuilds",
    )
}

#[inline]
pub(crate) fn opt_regions_span_index() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_REGIONS_SPAN_INDEX",
        "use sorted disjoint span partition for O(log k) regions::counters lookup",
    )
}

#[inline]
pub(crate) fn opt_pipeline_static_meta() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_PIPELINE_STATIC_META",
        "precompute static compute/mesh dispatch metadata on HostPipeline",
    )
}

#[inline]
pub(crate) fn split_root_reuse() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_SPLIT_ROOT_REUSE", "keep known root constants after a split dispatch restores its base")
}

#[inline]
pub(crate) fn shadow_hash_bind_once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_SHADOW_HASH_BIND_ONCE", "reuse shadow hash bindings within one list")
}

#[inline]
pub(crate) fn mvfg_bind_reuse() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_MVFG_BIND_REUSE", "reuse MVFG pipeline and table bindings between dispatches")
}

#[inline]
pub(crate) fn opt_indirect_no_arc() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_INDIRECT_NO_ARC",
        "avoid per-call Arc clones and redundant counter refreshes in ExecuteIndirect",
    )
}

#[inline]
pub(crate) fn opt_fast_dispatch_mesh() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_FAST_DISPATCH_MESH",
        "use cached list7 DispatchMesh, sharded draw counter, and zero-slot input fast path",
    )
}

#[inline]
pub(crate) fn opt_hold_copy_wide() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_HOLD_COPY_WIDE",
        "use 64-slot XOR-hashed held_lately cache in HostList::hold_copy",
    )
}

#[inline]
fn opt_heap_pass_inc_watch_entry() -> (OptMode, CpuSwitchSource) {
    static MODE: OnceLock<(OptMode, CpuSwitchSource)> = OnceLock::new();
    env_opt_mode_entry(
        &MODE,
        "XIAOHU_HEAP_PASS_INC_WATCH",
        "VICTORY_HEAP_PASS_INC_WATCH",
    )
}

#[inline]
pub(crate) fn opt_heap_pass_inc_watch() -> OptMode {
    opt_heap_pass_inc_watch_entry().0
}

#[inline]
fn opt_heap_pass_min_par_entry() -> (OptMode, CpuSwitchSource) {
    static MODE: OnceLock<(OptMode, CpuSwitchSource)> = OnceLock::new();
    env_opt_mode_entry(
        &MODE,
        "XIAOHU_HEAP_PASS_MIN_PAR",
        "VICTORY_HEAP_PASS_MIN_PAR",
    )
}

#[inline]
pub(crate) fn opt_heap_pass_min_par() -> OptMode {
    opt_heap_pass_min_par_entry().0
}

#[inline]
fn opt_skip_fresh_state_clear_entry() -> (OptMode, CpuSwitchSource) {
    static MODE: OnceLock<(OptMode, CpuSwitchSource)> = OnceLock::new();
    env_opt_mode_entry(
        &MODE,
        "XIAOHU_SKIP_FRESH_STATE_CLEAR",
        "VICTORY_SKIP_FRESH_STATE_CLEAR",
    )
}

#[inline]
pub(crate) fn opt_skip_fresh_state_clear() -> OptMode {
    opt_skip_fresh_state_clear_entry().0
}

#[inline]
fn opt_retire_com_batch_entry() -> (OptMode, CpuSwitchSource) {
    static MODE: OnceLock<(OptMode, CpuSwitchSource)> = OnceLock::new();
    env_opt_mode_entry(
        &MODE,
        "XIAOHU_RETIRE_COM_BATCH",
        "VICTORY_RETIRE_COM_BATCH",
    )
}

#[inline]
pub(crate) fn opt_retire_com_batch() -> OptMode {
    opt_retire_com_batch_entry().0
}

#[inline]
fn bind_table_plan_entry() -> (OptMode, CpuSwitchSource) {
    static MODE: OnceLock<(OptMode, CpuSwitchSource)> = OnceLock::new();
    env_opt_mode_entry(
        &MODE,
        "XIAOHU_BIND_TABLE_PLAN",
        "VICTORY_BIND_TABLE_PLAN",
    )
}

/// Precomputed stage/user-data plan, single-lookup `Built` access, reusable
/// byte-view/twin scratch, and 1-entry `list_views` cache in `draw::State::bind`.
#[inline]
pub(crate) fn bind_table_plan() -> OptMode {
    bind_table_plan_entry().0
}

#[inline]
fn bind_rebuild_fast_entry() -> (OptMode, CpuSwitchSource) {
    static MODE: OnceLock<(OptMode, CpuSwitchSource)> = OnceLock::new();
    env_opt_mode_entry(
        &MODE,
        "XIAOHU_BIND_REBUILD_FAST",
        "VICTORY_BIND_REBUILD_FAST",
    )
}

/// Single seqlock record read per non-carried entry, combined kept-view probe,
/// single-pass owed-bitset rebuild, fast transient layout verification, and
/// zero-clone fed-heap constant resolution in `draw::State::stand`.
#[inline]
pub(crate) fn bind_rebuild_fast() -> OptMode {
    bind_rebuild_fast_entry().0
}

#[inline]
fn bind_setup_fast_entry() -> (OptMode, CpuSwitchSource) {
    static MODE: OnceLock<(OptMode, CpuSwitchSource)> = OnceLock::new();
    env_opt_mode_entry(
        &MODE,
        "XIAOHU_BIND_SETUP_FAST",
        "VICTORY_BIND_SETUP_FAST",
    )
}

/// Per-list kept pipeline/root cache, `CAST_USE` dirty gate, cached `Shadow`
/// GPU base address, and zero-clone `Memo::find_ref` in `draw::State::bind`.
#[inline]
pub(crate) fn bind_setup_fast() -> OptMode {
    bind_setup_fast_entry().0
}

#[inline]
fn bind_stage_skip_entry() -> (OptMode, CpuSwitchSource) {
    static MODE: OnceLock<(OptMode, CpuSwitchSource)> = OnceLock::new();
    env_opt_mode_entry(
        &MODE,
        "XIAOHU_BIND_STAGE_SKIP",
        "VICTORY_BIND_STAGE_SKIP",
    )
}

/// Skip a whole stage inside `draw::State::bind` when its pipeline stage,
/// host list, root inputs, epochs, and persistent table versions are provably
/// unchanged and no per-draw work is owed.
#[inline]
pub(crate) fn bind_stage_skip() -> OptMode {
    bind_stage_skip_entry().0
}

/// O(1) per-list pipeline name recording in `HostList::used_pipeline` /
/// `State::bind_pso` (deduplicates by string only on cold error/slow-submit
/// log reads) and single-lock `keep_two` for pipeline + root signature.
/// Pure waste removal with identical GPU commands and crash logs; default ON.
#[inline]
pub(crate) fn bind_pipeline_log_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_BIND_PIPELINE_LOG_FAST",
        "O(1) per-list pipeline name recording",
    )
}

/// Check `State::seen` before `descriptor::read_decoded_record` and
/// `stage::probe` inside `State::read_entry` for standing `Own::None` staged
/// entries (`XIAOHU_BIND_READ_SEEN_FAST`, default OFF).
#[inline]
pub(crate) fn bind_read_seen_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(
        &ON,
        "XIAOHU_BIND_READ_SEEN_FAST",
        "Seen-first fast path in State::read_entry",
    )
}

/// A list's fills of table constant views at its close checked once over
/// the span their sources lie in (`crate::fillclose`), each then copied in
/// place, instead of the region, commit, span and view checks per fill
/// (`XIAOHU_FILL_CLOSE_BATCH`, default OFF).
#[inline]
#[cfg_attr(feature = "diagnostics", allow(dead_code))]
pub(crate) fn fill_close_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(
        &ON,
        "XIAOHU_FILL_CLOSE_BATCH",
        "batched source checks of the table constant fills at a list's close",
    )
}

/// A loaded level's image from upload memory not yet sent (`mips::level_image`)
/// copied after the handles' lock is let go, with the upload buffer held, instead
/// of under it (`XIAOHU_MIP_READ_UNLOCKED`, default OFF).
#[inline]
pub(crate) fn mip_read_unlocked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(
        &ON,
        "XIAOHU_MIP_READ_UNLOCKED",
        "loaded level images copied from upload memory outside the mip lock",
    )
}

/// Unsent mip reads from write-combined upload memory (`mips::level_image`)
/// packed with aligned AVX2 streaming loads (`VMOVNTDQA`) instead of plain
/// reads (`XIAOHU_MIP_READ_UPLOAD`, alias `VICTORY_MIP_READ_UPLOAD`, default OFF).
#[inline]
pub(crate) fn mip_read_upload() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_MIP_READ_UPLOAD",
        "VICTORY_MIP_READ_UPLOAD",
        "streaming AVX2 loads for unsent mip reads from upload memory",
    )
}

/// Pre-create queued mip-handle host textures on a dedicated `xiaohu-mips-ahead`
/// worker ahead of the submission drain, using a separate `ahead` cell so the
/// drain never double-places and transient OOM falls back cleanly to the drain
/// (`XIAOHU_MIP_HANDLES_AHEAD`, alias `VICTORY_MIP_HANDLES_AHEAD`, default OFF).
#[inline]
pub(crate) fn mip_handles_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_MIP_HANDLES_AHEAD",
        "VICTORY_MIP_HANDLES_AHEAD",
        "pre-create queued mip-handle textures on a dedicated worker ahead of the drain",
    )
}

/// Per-list dynamic-slot SRV cache for card-buffer constant views
/// (`HostHeap::raw_at` on `Constants::AtCard`, skipping scratch fills;
/// `XIAOHU_BIND_RAW_CONST_CACHE`, default OFF).
#[inline]
pub(crate) fn bind_raw_const_cache() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(
        &ON,
        "XIAOHU_BIND_RAW_CONST_CACHE",
        "per-list card-buffer constant SRV slot cache",
    )
}

/// Whether pinned upload arena misses in `pieces` and `texevents` coalesce
/// behind one maker per kind (`XIAOHU_UPLOAD_SINGLEFLIGHT`, alias
/// `VICTORY_UPLOAD_SINGLEFLIGHT`, default OFF).
#[inline]
pub(crate) fn upload_singleflight() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_UPLOAD_SINGLEFLIGHT",
        "VICTORY_UPLOAD_SINGLEFLIGHT",
        "single-maker coalescing for upload arenas",
    )
}

/// Whether the storage readers that find the texture upload arena used up at
/// once have one made for all (`XIAOHU_UPLOAD_READERS_SHARE`, alias
/// `VICTORY_UPLOAD_READERS_SHARE`, default OFF until a run has shown the gain).
#[inline]
pub(crate) fn upload_readers_share() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_UPLOAD_READERS_SHARE",
        "VICTORY_UPLOAD_READERS_SHARE",
        "one upload arena made for all storage readers that want one at once",
    )
}

/// Whether disjoint card-before copies merge into the dirty card-update
/// command list (`XIAOHU_CARD_BEFORE_COALESCE`, alias
/// `VICTORY_CARD_BEFORE_COALESCE`, default OFF).
#[inline]
pub(crate) fn card_before_coalesce() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_CARD_BEFORE_COALESCE",
        "VICTORY_CARD_BEFORE_COALESCE",
        "coalesce disjoint card-before copies into dirty update list",
    )
}

/// Whether `shadow::mirrored` places CPU-visible mirrored host buffers in
/// dedicated bump-allocated 16 MiB shared `WRITE_BACK` L0 heaps via
/// `ownedslab::place_shared` (`XIAOHU_MIRRORED_L0_POOL`, alias
/// `VICTORY_MIRRORED_L0_POOL`, default OFF).
#[inline]
pub(crate) fn mirrored_l0_pool() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_MIRRORED_L0_POOL",
        "VICTORY_MIRRORED_L0_POOL",
        "pool mirrored host buffers in shared L0 heaps",
    )
}

#[inline]
pub(crate) fn byte_view_word_hash() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_BYTE_VIEW_WORD_HASH", "hash byte-view keys by descriptor word")
}

/// Per-list dynamic-slot SRV cache for confirmed `carried_bytes` fed-heap
/// entries in `State::view_entry` (`XIAOHU_BIND_BYTE_VIEW_CACHE`, default OFF).
#[inline]
pub(crate) fn bind_byte_view_cache() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(
        &ON,
        "XIAOHU_BIND_BYTE_VIEW_CACHE",
        "per-list fed-heap byte-view slot cache",
    )
}

/// Opt-in (`XIAOHU_WINDOW_FENCE=1`, alias `VICTORY_WINDOW_FENCE`, default OFF):
/// inserts a compute->indirect+shader global barrier (`Wait::WindowMask`) ahead
/// of every indirect draw using `PS_DistantWindowEmissivesDeferred`
/// (`a09dcf112c9345a7`) to prevent flashing/white distant windows at night.
#[inline]
pub(crate) fn window_fence() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_WINDOW_FENCE",
        "VICTORY_WINDOW_FENCE",
        "pre-indirect barrier for distant night windows",
    )
}

/// Opt-in (`XIAOHU_MESH_ORDER=1`, alias `VICTORY_MESH_ORDER`, default OFF): each draw of the
/// plants a car throws up in the crop fields waits for the one before it
/// (`Wait::MeshOrder`), for Radeon RX 7000 cards that stop responding there.
#[inline]
pub(crate) fn mesh_order() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_MESH_ORDER",
        "VICTORY_MESH_ORDER",
        "draws of the plants of the fields one after the other",
    )
}

/// Opt-in (`XIAOHU_HAIR_TABLE_SNAPSHOT=1`, alias `VICTORY_HAIR_TABLE_SNAPSHOT`,
/// default OFF): snapshots CPU footprint uploads into the two hair colour lookup
/// table textures on the recording thread (direct and thin lists) so 30 FPS
/// source-row reuse cannot flash hair grey.
#[inline]
pub(crate) fn hair_table_snapshot() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_HAIR_TABLE_SNAPSHOT",
        "VICTORY_HAIR_TABLE_SNAPSHOT",
        "recording-time snapshot of hair colour lookup table uploads",
    )
}

/// Opt-in (`XIAOHU_FED_SRV_SLOT_MAP=1`, alias `VICTORY_FED_SRV_SLOT_MAP`,
/// default OFF): keeps a per-list backing map of dynamic raw-SRV slots per
/// `(heap, address, len, kind)` for fed-heap views (immune to `buffer_seq`
/// invalidation) and lifts the admission cap on `raw_const_views` so busy lists
/// cannot exhaust dynamic descriptor slots over long sessions.
#[inline]
pub(crate) fn fed_srv_slot_map() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_FED_SRV_SLOT_MAP",
        "VICTORY_FED_SRV_SLOT_MAP",
        "per-list backing map preventing fed raw-SRV dynamic slot leaks",
    )
}

/// O(1) `u64` bitmask pre-check in `inspect_built_for_stage` to skip scanning
/// `built.bytes` when no byte-view slot overlaps `TablePlan`'s slot-view mask.
/// Pure waste removal with identical output; default ON.
#[inline]
pub(crate) fn bind_bytes_mask_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_BIND_BYTES_MASK_FAST",
        "O(1) bitmask pre-check for built.bytes slot views",
    )
}

/// Partition `Picks::published_spans` by immutable `Shadow` flags and hold
/// `only_held()` heap-pass shadows on `HostList` via one `Arc` batch instead
/// of ~4,100 per-shadow `Arc::clone` + `copies_held` HashMap inserts + `Arc::drop`s
/// on recycle, and bound `HostList::named` capacity via `Reuse`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn heap_spans_batch_hold() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_HEAP_SPANS_BATCH_HOLD",
        "batched Arc hold for only_held heap-pass shadow spans",
    )
}

/// Pre-allocate `list::detach` vectors to `lists.len()`, replace per-list heap
/// `Vec<usize>` `places` with contiguous `Range<usize>`, and skip duplicate
/// tracking on single-list submissions (paired with boxed `HostList`/`State`).
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn list_detach_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_LIST_DETACH_FAST",
        "pre-allocated zero-places-alloc list::detach fast path",
    )
}

/// Batch dynamic descriptor-slot releases per heap in `draw::State::clear`,
/// use compile-time capacity thresholds in `Built::reuse`, skip untouched
/// `SlotTable`s, track populated `persistent_fast` indices sparsely, and avoid
/// calling `Built::reuse` before dropping overflow pool entries.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn state_clear_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_STATE_CLEAR_FAST",
        "batched dynamic release and sparse Built reuse in State::clear",
    )
}

/// Inline 64-slot `owing0`/`owing_high` bitmask in `Built`, cache-line-0
/// `TablePlan` fields + `named_bits0` fast path in `reads_any_owed`/`Reads::has`,
/// and precomputed `Plan::stores`/`stores_by_address`/`has_half_views` so
/// `State::bind` skips `stage.translated()`/`stage.meta()` `OnceLock` lookups.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn bind_owing_inline() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_BIND_OWING_INLINE",
        "inline 64-slot owed bitmask and precomputed stage plan flags",
    )
}

/// Single-lock `HostList::keep_pipeline` (combining `pipelines` push with
/// `keep`/`keep_two` inside `Deferred`) and 4-slot inline `kept_roots` cache
/// in `draw::State::bind_pso`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn bind_pso_batch_keep() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_BIND_PSO_BATCH_KEEP",
        "single-lock keep_pipeline and inline kept_roots cache in bind_pso",
    )
}

/// Hoist hot-path `bindstat` and `CONSTANTS_IN_PLACE` TLS counters onto
/// `draw::State`, skip redundant `STORES` TLS writes when `stores == true`,
/// use lock-free `AtomicU32` range checks in `stage::numbered`, reject
/// non-graphics-heap addresses before `stage::with_mine`, and move single-use
/// `HostTexture` `Arc`s in `barriers::title_groups`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn bind_tls_hoist() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_BIND_TLS_HOIST",
        "hoist bindstat/stage/STORES TLS accesses and move barrier texture Arcs",
    )
}

/// Access `List::state` via `Mutex::get_mut` (zero atomic lock/unlock) on the
/// single-threaded D3D12 command-list recording/reset/detach paths, and fold
/// `tablefill::noted` into a single TLS lookup.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn list_state_unlocked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_LIST_STATE_UNLOCKED",
        "lock-free List::state access via Mutex::get_mut and single-TLS tablefill::noted",
    )
}

/// Precompute `Pipeline::skipped`, merge `is_skipped`/`is_builder`/`host_pipeline`
/// into a single deref, and cache the resolved `&HostPipeline` (and quad variant)
/// on `draw::State` across consecutive draws/dispatches/indirects with the same
/// pipeline when LRU eviction is off.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn pipeline_resolve_cache() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_PIPELINE_RESOLVE_CACHE",
        "single-deref pipeline resolve and per-list HostPipeline cache",
    )
}

/// Pack all 8 per-slot `Seen` bitsets into one `Vec<u8>` (1 byte/slot) with
/// sparse dirty lists, test the local flag bit before loading `HostList`
/// refresh/texture epoch atomics, and eliminate redundant `Seen::ready` calls
/// in `State::list_entry_decoded`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn seen_packed() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_SEEN_PACKED",
        "packed 1-byte/slot Seen flags with lazy epoch checks",
    )
}

/// Skip `HostHeap::keep_shown` mutex lock + COM `AddRef`/`Release` (and
/// `release_dynamic_batch` `kept` mutex drains) for dynamic slots whose buffer
/// is already held by `HostList` (`raw_at_list_held` for `Constants::AtScratch`,
/// `Constants::AtCard`, `State::place`, and `null_raw_at` on list-held slots).
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn raw_at_list_held() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_RAW_AT_LIST_HELD",
        "skip redundant HostHeap::kept lock and COM ref churn for list-held dynamic raw_at slots",
    )
}

/// Compact `stage::Entry` (`key`/`view`/`used` contiguous) and `stage::Kept`
/// (hot fields in cache line 0 ahead of `View`), skip duplicate `answers()`
/// checks in `resolve_probed`, and take a cache-line-0 fast path in `readable()`
/// for staged buffer views without touching cold `Kept::view`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn stage_kept_layout() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_STAGE_KEPT_LAYOUT",
        "cache-line-0 stage Entry/Kept layout and staged buffer readable fast path",
    )
}

/// Coalesce contiguous `UserDataOp::Constant` entries in `Plan::user_data_ops`
/// into `UserDataOp::ConstantRun` slice copies in `State::fill_user_data_fast`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn user_data_runs() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_USER_DATA_RUNS",
        "coalesced contiguous root-constant runs in fill_user_data_fast",
    )
}

/// Normalize placed buffer resource/SRV descriptions in place without 56/40/100-byte
/// stack copies or `memmove` in `descriptor::create_placed_srv`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn placed_srv_fast_norm() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_PLACED_SRV_FAST_NORM",
        "in-place placed SRV normalization without redundant stack copies",
    )
}

/// Fast-path `State::list_entry_decoded`: direct `DecodedRecord::Constant`/`None` exit
/// (no 128 B `Option<View>`), cache-line-0 `Taken::is_texture()`, and reuse of
/// probed `(n, was_named)` state on `resolve_probed` fallback.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn list_entry_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_LIST_ENTRY_FAST",
        "fast-path State::list_entry_decoded without duplicate checks or cold View loads",
    )
}

/// Pre-size and reuse hot per-frame `Vec`s that showed up in `RawVecInner::finish_grow`
/// (`State::stand`, `list::detach`, `HostHeap::release`, `host::bury`, `shadow::owned_upload_held`).
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn vec_presize_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_VEC_PRESIZE_FAST",
        "pre-size and reuse hot per-frame Vecs to avoid RawVecInner::finish_grow",
    )
}

/// Skip empty-vector work and combine scalar resets in `Built::reuse`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn built_reuse_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_BUILT_REUSE_FAST",
        "skip redundant checks and branchless clear in Built::reuse",
    )
}

/// Fast-path BTreeMap range lookups in `regions::OwnedIndex` (inline small-taken cache
/// and direct single-lookup `meeting`), `shadow::object_written`, and `xmem`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn btree_range_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_BTREE_RANGE_FAST",
        "fast-path BTreeMap range queries in regions::OwnedIndex and shadow::object_written",
    )
}

/// Lock-free inline sorted arrays of up to 32 taken buffers and 8 alias pools
/// inside `regions::OwnedFast` seqlock so `touches_taken`/`in_taken`/`owned`/
/// `touches_owned`/`pool_range_of` avoid `RwLock::read` and `BTreeMap` walks.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn regions_taken_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(
        &ON,
        "XIAOHU_REGIONS_TAKEN_FAST",
        "lock-free inline sorted taken/pool ranges in regions::OwnedFast",
    )
}

/// Cache `Seen` packed-mode flag locally and reject unset slots in one branch
/// inside `draw::Seen::ready` / `ready_from_flags`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn seen_ready_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_SEEN_READY_FAST",
        "VICTORY_SEEN_READY_FAST",
        "inline Seen::ready with cached packed-mode flag and single-mask reject",
    )
}

/// Fast staged-texture path and `CAST_USE_DIRTY` read gate in `draw::readable`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn readable_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_READABLE_FAST",
        "VICTORY_READABLE_FAST",
        "staged-texture fast path and CAST_USE_DIRTY gate in draw::readable",
    )
}

/// Skip scratch-buffer clears on the common shared-table path, iterate matching
/// byte-view slots via bitmask, and use O(1) `built.at` twin-kind lookup in
/// `draw::inspect_built_for_stage`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn inspect_built_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_INSPECT_BUILT_FAST",
        "VICTORY_INSPECT_BUILT_FAST",
        "zero-clear fast path and bitmask byte-view scan in inspect_built_for_stage",
    )
}

/// Hoist bind-point roots slice, inline common `ConstantRun`/`TableOffset`
/// paths, and cache `user_data_runs` flag in `draw::State::fill_user_data_fast`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn user_data_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_USER_DATA_FAST",
        "VICTORY_USER_DATA_FAST",
        "hoisted roots slice and fast ConstantRun copy in fill_user_data_fast",
    )
}

/// Inline 32-param `kinds`/`values` arrays and cached `card_times` flag inside
/// `draw::Sent::set` (eliminating `Vec<Had>` pointer chase and `OnceLock`s).
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn sent_inline() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_SENT_INLINE",
        "VICTORY_SENT_INLINE",
        "inline root-argument cache and cached card_times flag in Sent::set",
    )
}

/// Inline `[u32; 32]` root-constant bank and single-pass `constant_span_fast`
/// in `draw::Sent::constants`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn sent_consts_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_SENT_CONSTS_FAST",
        "VICTORY_SENT_CONSTS_FAST",
        "inline constant bank and single-pass diff span in Sent::constants",
    )
}

/// Short-circuit `rt_shadow_skip`, `hw_rt`, `raymiss_keep`, and unused
/// `fast_indirect` flag loads using precomputed `StaticDispatchMeta` in
/// `draw::State::dispatch`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn dispatch_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_DISPATCH_FAST",
        "VICTORY_DISPATCH_FAST",
        "static-meta short-circuiting of flag checks in State::dispatch",
    )
}

/// Track occupied `Memo` slots with a 64-bit bitmask for O(filled) clears and
/// bitmask-gated slot probes, plus borrowed `find_ref` for card constants.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn memo_mask_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_MEMO_MASK_FAST",
        "VICTORY_MEMO_MASK_FAST",
        "64-bit occupancy mask for Memo::find/clear and borrowed card-const lookup",
    )
}

/// Direct-indexed `PickSlots` with L1 presence bitset, lazy `inc_watch` lookup,
/// and same-`Arc` in-place span update in `draw::Picks::update`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn picks_dense_slots() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_PICKS_DENSE_SLOTS",
        "VICTORY_PICKS_DENSE_SLOTS",
        "direct-indexed PickSlots and lazy watch-mode lookup in Picks::update",
    )
}

/// Single-writer multi-reader per-thread `AtomicU64` counters for
/// `draw::add_drawn` and `draw::add_dispatched` (zero `lock xadd`, zero
/// `OnceLock`, exact real-time totals).
/// Pure waste removal with identical GPU output and exact counts; default ON.
#[inline]
pub(crate) fn counters_swmr() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_COUNTERS_SWMR",
        "VICTORY_COUNTERS_SWMR",
        "lock-free single-writer per-thread counters in add_drawn/add_dispatched",
    )
}

/// Deduplicate per-list `HostList::keep` calls on descriptor heaps in
/// `draw::State::ensure_heaps`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn ensure_heaps_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_ENSURE_HEAPS_FAST",
        "VICTORY_ENSURE_HEAPS_FAST",
        "per-list heap keepalive deduplication in State::ensure_heaps",
    )
}

/// 2-way set-associative compact 128 B/entry placed-SRV TLS cache with
/// `UnsafeCell` access, O(1) shader-heap bounding-box reject, and inlined
/// carried-bytes encoding in `descriptor::create_placed_srv` and `create_cbv`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn desc_placed_cache_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_DESC_PLACED_CACHE_FAST",
        "VICTORY_DESC_PLACED_CACHE_FAST",
    )
}

/// Block-hashed 256-stripe descriptor record seqlock (`(handle >> 10) & 255`)
/// and aligned 16-byte stores in `descriptor::write_words` so sequential
/// writes on each thread stay in one L1-hot stripe without cross-core RFO
/// ping-pong. Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn desc_stripe_page() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_DESC_STRIPE_PAGE",
        "VICTORY_DESC_STRIPE_PAGE",
    )
}

/// Single-parse placed buffer SRV/UAV creation in `make_with_buffer`, fed-heap
/// `view_extent` short-circuit, arithmetic-first 4 GiB SRV limit check, and
/// `PrefoundBuffer` reuse + pre-reserved `FrameSet` in `stage::Mine::frame`
/// and `stage::make_kept`. Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn desc_make_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_DESC_MAKE_FAST",
        "VICTORY_DESC_MAKE_FAST",
    )
}

/// Lock-free unchanged-slot fast path in `HostHeap::make_from_inner` (with
/// `Release` publication after descriptor/shift/keep), single-pass
/// `note_buffer` stride+buffer classification, lock-free `is_buffer` guard in
/// `HostHeap::buffer_slot_freed`, and unlocked COM drop on `keep` same-ptr hit.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn desc_mirror_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_DESC_MIRROR_FAST",
        "VICTORY_DESC_MIRROR_FAST",
    )
}

/// `XIAOHU_SLOT_TAKE_OVER` (alias `VICTORY_SLOT_TAKE_OVER`, default off): a view
/// slot has no key while another thread than the one writing its record makes
/// it (`HostHeap::take_over`), so the title's write of the record it showed
/// until then is not taken for one that changes nothing. Off: the slot can keep
/// showing the view between the two.
#[inline]
pub(crate) fn slot_take_over() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_SLOT_TAKE_OVER",
        "VICTORY_SLOT_TAKE_OVER",
        "a view slot has no key while a thread other than its writer makes it",
    )
}

/// Split `HostHeap::heap_view` into an `#[inline]` fast path (on a dedicated
/// read-mostly cache line) plus a `#[cold]` initialization path.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn desc_heap_view_inline() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_DESC_HEAP_VIEW_INLINE",
        "VICTORY_DESC_HEAP_VIEW_INLINE",
    )
}

/// Lock-free atomic bitmap of populated dynamic `HostHeap::kept` slots so
/// `HostHeap::release` and `release_dynamic_batch` skip `kept` mutex locks on
/// empty slots and pre-size retirement vectors. Pure waste removal with
/// identical GPU output; default ON.
#[inline]
pub(crate) fn desc_release_bitmap() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_DESC_RELEASE_BITMAP",
        "VICTORY_DESC_RELEASE_BITMAP",
    )
}

/// Inline `stage::Live::begin` fast path, monotonic `VecDeque` for
/// `Order::live`, and cache-line-aligned small-flat `SHARED` shards in
/// `stage::take_placed`. Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn stage_live_and_shard_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_STAGE_LIVE_AND_SHARD_FAST",
        "VICTORY_STAGE_LIVE_AND_SHARD_FAST",
    )
}

/// Zero-allocation scratch buffers, lock-free `IDLE_LEN` check, bitmask `ran`
/// lookup, and unlocked overflow drop in `list::recycle`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn list_recycle_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_LIST_RECYCLE_FAST", "VICTORY_LIST_RECYCLE_FAST")
}

/// Batch `IDLE` and `SPARE_STATES` pops once per multi-list `list::detach`,
/// use stack duplicate tracking (`<= 32` lists), and split direct/compute
/// idle pools for O(1) pops without `Box<HostList>` pointer chases.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn list_detach_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_LIST_DETACH_BATCH", "VICTORY_LIST_DETACH_BATCH")
}

/// Inline/fast-path `list::count_draw`, `list::maybe_cut`, `list::reset`, and
/// `list::execute_indirect` wrapper checks when card timing and list cutting
/// are off. Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn list_hot_inline() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_LIST_HOT_INLINE", "VICTORY_LIST_HOT_INLINE")
}

/// Cache-dense 8-byte-address `AugIndex` (64-slot blocks) with direct shadow
/// lookup bypassing the second `BTreeMap::get` in `shadow::lookup` and
/// `shadow::find_span`. Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn shadow_aug_direct() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_SHADOW_AUG_DIRECT", "VICTORY_SHADOW_AUG_DIRECT")
}

/// Inline 8-slot thread-local `KEPT_ANSWERS` cache covering all stable buffers
/// (fed, owned, mirrored, and in-class buffer objects) for both `shadow::found`
/// and `shadow::find_span`. Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn shadow_kept_all() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_SHADOW_KEPT_ALL", "VICTORY_SHADOW_KEPT_ALL")
}

/// Watch `XIAOHU_CAPTURE` for on-demand `now` files via a sleeping OS directory
/// notification watcher instead of calling `std::fs::remove_file` (`DeleteFileW` /
/// `NtOpenFile`) on every `Host::present`. Pure waste removal; default ON.
#[inline]
pub(crate) fn capture_now_watch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_CAPTURE_NOW_WATCH",
        "VICTORY_CAPTURE_NOW_WATCH",
        "event-driven capture `now` file watcher without per-present unlink syscall",
    )
}

/// Lock-free atomic slot-presence pre-filter and `FastMap` slot tables in
/// `texevents::not_shown` / `Registry::forget_slot` so non-registry descriptor
/// slot writes skip the global `REGISTRY` mutex and BTreeMap removals.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn texevents_not_shown_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_TEXEVENTS_NOT_SHOWN_FAST",
        "VICTORY_TEXEVENTS_NOT_SHOWN_FAST",
        "lock-free slot-presence filter and FastMap tables in texevents::not_shown",
    )
}

/// Block-bucketed `stage::Ranged` index with in-place same-range updates,
/// non-empty class bitmask, and lazy wide-query sorted index (eliminates
/// `BTreeSet` node allocs/rebalancing on `Ranged::insert`/`remove`).
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn stage_ranged_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_STAGE_RANGED_FAST",
        "VICTORY_STAGE_RANGED_FAST",
        "block-bucketed stage::Ranged index without BTreeSet insert/remove churn",
    )
}

/// `XIAOHU_STAGE_RANGED_ORDERED` (alias `VICTORY_STAGE_RANGED_ORDERED`, default
/// off; with `XIAOHU_STAGE_RANGED_FAST`): the ranges of the kept views that a
/// large change goes over stay in order as views come and go
/// (`descriptor::stage::RangedFast`). Off: a change sorts them again after
/// every view that came or went, while it holds the buffer copies' table.
#[inline]
pub(crate) fn stage_ranged_ordered() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_STAGE_RANGED_ORDERED",
        "VICTORY_STAGE_RANGED_ORDERED",
        "the kept views' ranges stay in order for large changes",
    )
}

/// Iterate `HostList::deferred.wrote` in place inside `copyback::buffers::written`
/// without allocating a `Vec` or cloning non-readback `Arc<HostTexture>`s.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn copyback_wrote_no_alloc() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_COPYBACK_WROTE_NO_ALLOC",
        "VICTORY_COPYBACK_WROTE_NO_ALLOC",
        "zero-alloc HostList::for_each_wrote in copyback::buffers::written",
    )
}

/// Reuse `WatchIndex`'s `entries` and `blocks` `Vec` buffers in place across
/// `Picks` rebuilds instead of dropping and re-allocating them, and skip empty
/// change/watch rebuilds. Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn watch_index_reuse() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_WATCH_INDEX_REUSE",
        "VICTORY_WATCH_INDEX_REUSE",
        "reuse WatchIndex Vec buffers across rebuilds",
    )
}

/// Cache process-invariant environment variable overrides in `amdgen`, `dlssfg`,
/// and `mfg` (`OnceLock`) instead of calling `std::env::var` (`to_u16s` +
/// `RtlQueryEnvironmentVariable`) on every command-list submit and present.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn env_cache_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_ENV_CACHE_FAST",
        "VICTORY_ENV_CACHE_FAST",
        "cache hot-path env overrides in amdgen/dlssfg/mfg",
    )
}

/// Weight `Ended::Set` by `1 + framed.len()` in `descriptor::stage::let_go`
/// so large per-frame view sets offload `null_for_retired` + `Arc<Framed>`
/// drops to `xiaohu-drop` instead of running inline on `xiaohu-land`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn stage_reap_weighted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_STAGE_REAP_WEIGHTED",
        "VICTORY_STAGE_REAP_WEIGHTED",
        "weight Ended::Set by framed view count in stage::let_go",
    )
}

/// Pack `heapfeed` config flags into one `OnceLock`, bypass `OutsidePieces` when
/// `cards_own` does not intersect `[from, to)`, avoid zero-initializing 1.28 KiB
/// `unlocked_jobs` in `written_batch`, and use single-lookup `Staging::cut_raw`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn heapfeed_trim_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_HEAPFEED_TRIM_FAST",
        "VICTORY_HEAPFEED_TRIM_FAST",
        "packed heapfeed config, non-overlapping outside bypass, and single-lookup staging cut",
    )
}

/// Pack `Pending` hot fields (`asked`, `made_ptr`, `resolved`, `last_used_frame`)
/// onto cache line 0 and check `lru_enabled()` once in `pipeline::make::ready`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn pipeline_ready_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_PIPELINE_READY_FAST",
        "VICTORY_PIPELINE_READY_FAST",
        "cache-line-0 Pending::made_ptr and single lru check in pipeline::make::ready",
    )
}

/// Clamp partial texture barrier ranges to the texture before adding their counts
/// (`XIAOHU_TEXTURE_RANGE_BOUNDS`, default on; `0` turns it off).
#[inline]
pub(crate) fn texture_range_bounds() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "XIAOHU_TEXTURE_RANGE_BOUNDS", "bound partial texture layout ranges before adding counts")
}

/// Lock-free atomic uniform-layout fast path in `HostTexture::stated` / `layouts`,
/// plus `each.resize` capacity reuse.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn texture_stated_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_TEXTURE_STATED_FAST",
        "VICTORY_TEXTURE_STATED_FAST",
        "lock-free uniform layout fast path in HostTexture::stated and layouts",
    )
}

/// `XIAOHU_PRERESOLVE_ASIDE` (alias `VICTORY_PRERESOLVE_ASIDE`, default off):
/// the pre-resolve worker puts a slot it can never make (a writable buffer's
/// view, one of no buffer) aside for the first pass over the heap, and looks at
/// it again only when the title writes it, not at every change of any copy.
#[inline]
pub(crate) fn preresolve_aside() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_PRERESOLVE_ASIDE",
        "VICTORY_PRERESOLVE_ASIDE",
        "slots the pre-resolve worker never makes wait aside for the first pass",
    )
}

/// `XIAOHU_PRERESOLVE_KEEPS_WRITTEN` (alias `VICTORY_PRERESOLVE_KEEPS_WRITTEN`,
/// default on): with `XIAOHU_PRERESOLVE_WORLD_GATE`, a buffer view the title
/// wrote during a loading gap and the pre-resolve worker left for the first pass
/// counts as written until that pass (`Picks::gathered_written`). Off: it can
/// pass for one left from before the gap, and stays null.
#[inline]
pub(crate) fn preresolve_keeps_written() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_with_alias(
        &ON,
        "XIAOHU_PRERESOLVE_KEEPS_WRITTEN",
        "VICTORY_PRERESOLVE_KEEPS_WRITTEN",
        "buffer views written in a loading gap and left to the first pass count as written until it",
    )
}

/// Reuse identical consecutive transient tables in the same command list.
#[inline]
pub(crate) fn identical_table_fill() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_IDENTICAL_TABLE_FILL", "reuse identical consecutive transient tables")
}

/// Single unaligned `u64` header read and AVX2 8-wide SIMD comparison (with
/// bounds-check-free scalar tail) in `tablefill::matches_transient_layout`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn tablefill_simd() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_TABLEFILL_SIMD",
        "VICTORY_TABLEFILL_SIMD",
        "AVX2 SIMD transient layout matching in tablefill::matches_transient_layout",
    )
}

/// Lock-free `AtomicU32` state on `allocators::Pooled` (eliminating `Mutex<State>`
/// on `claim`, `Lease::closed`, `Lease::drop`, and `Taken::let_go`), zero-`Arc::clone`
/// drop handoff, reusable reset-worker `Vec` buffers, and batched `Taken::let_go` frees.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn allocators_lockfree() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_ALLOCATORS_LOCKFREE",
        "VICTORY_ALLOCATORS_LOCKFREE",
        "lock-free allocator lease state and reusable reset-worker buffers",
    )
}

/// Reads in place of up to 1 KiB copied by the unrolled SSE2 leaf routine
/// instead of `rep movsb` (`crate::safecopy`; `XIAOHU_SAFECOPY_SMALL`,
/// default OFF until measured in the game). Same bytes either way.
#[inline]
pub(crate) fn safecopy_small() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(
        &ON,
        "XIAOHU_SAFECOPY_SMALL",
        "SSE2 leaf copy for reads in place up to 1 KiB",
    )
}

/// Single `BTreeMap` lookup, single `placed_desc_key`, and single `Arc::clone`
/// inside `texevents::hold` (fusing `find` and `r.entries.get`).
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn texevents_hold_single_lookup() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_TEXEVENTS_HOLD_SINGLE_LOOKUP",
        "VICTORY_TEXEVENTS_HOLD_SINGLE_LOOKUP",
        "single BTreeMap lookup in texevents::hold",
    )
}

/// Lock-free `HAS_KEPT` empty check in `copyback::buffers::written` and VEH-safe
/// `safecopy::copy_known` direct reads (with `read_title` fallback) in `copyback::mapped`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn copyback_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_COPYBACK_FAST",
        "VICTORY_COPYBACK_FAST",
        "lock-free empty check in copyback::buffers::written and VEH-safe reads in copyback::mapped",
    )
}

/// Allocation-free `Texture::footprint` in `resource::footprint` and power-of-two
/// alignment in `xiaohu_formats::texture::Layout::tiled`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn texture_footprint_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_TEXTURE_FOOTPRINT_FAST",
        "VICTORY_TEXTURE_FOOTPRINT_FAST",
        "zero-alloc Texture::footprint in resource::footprint",
    )
}

/// Tri-state mode for default-on CPU optimization switches with a
/// side-by-side verification mode (`<switch>=verify`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SwitchMode {
    Off,
    On,
    Verify,
}

impl SwitchMode {
    const fn into_public(self) -> CpuFastMode {
        match self {
            SwitchMode::Off => CpuFastMode::Off,
            SwitchMode::On => CpuFastMode::On,
            SwitchMode::Verify => CpuFastMode::Verify,
        }
    }
}

/// Parses a default-on `XIAOHU_*` / `VICTORY_*` switch (`off|0|false|no`,
/// `on|1|true|yes`, or `verify`) given the master `XIAOHU_CPU_FAST` state.
/// `XIAOHU_*` takes precedence over `VICTORY_*` when set and non-empty.
/// An individual switch always wins over `master_on = false`.
/// Returns `(mode, source, unrecognized_raw)`.
pub(crate) fn parse_switch_mode_with_master<'a>(
    xiaohu: Option<&'a str>,
    victory: Option<&'a str>,
    master_on: bool,
) -> (SwitchMode, CpuSwitchSource, Option<&'a str>) {
    let default = if master_on {
        (SwitchMode::On, CpuSwitchSource::Default)
    } else {
        (SwitchMode::Off, CpuSwitchSource::MasterOff)
    };
    let raw = xiaohu
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| victory.map(str::trim).filter(|v| !v.is_empty()));
    let Some(v) = raw else {
        return (default.0, default.1, None);
    };
    let word = xiaohu_core::switch::unquoted(v);
    match xiaohu_core::switch::on_off(word) {
        Some(false) => (SwitchMode::Off, CpuSwitchSource::Switch, None),
        Some(true) => (SwitchMode::On, CpuSwitchSource::Switch, None),
        None if word.eq_ignore_ascii_case("verify") => (SwitchMode::Verify, CpuSwitchSource::Switch, None),
        None => (default.0, default.1, Some(v)),
    }
}

/// Parses a default-on `XIAOHU_*` / `VICTORY_*` switch assuming `XIAOHU_CPU_FAST`
/// is on (default). Returns `(mode, unrecognized_raw)`.
#[cfg(test)]
pub(crate) fn parse_switch_mode<'a>(
    xiaohu: Option<&'a str>,
    victory: Option<&'a str>,
) -> (SwitchMode, Option<&'a str>) {
    let (mode, _, bad) = parse_switch_mode_with_master(xiaohu, victory, true);
    (mode, bad)
}

#[inline]
fn env_switch_mode_entry(
    cell: &OnceLock<(SwitchMode, CpuSwitchSource)>,
    var: &str,
    alias: &str,
) -> (SwitchMode, CpuSwitchSource) {
    *cell.get_or_init(|| {
        let master_on = cpu_fast_master();
        let x = std::env::var(var).ok();
        let v = std::env::var(alias).ok();
        let (mode, source, bad) = parse_switch_mode_with_master(x.as_deref(), v.as_deref(), master_on);
        if let Some(raw) = bad {
            let fallback = mode.into_public().as_str();
            tracing::warn!(
                var,
                value = raw,
                fallback,
                "unrecognized switch value; using default"
            );
        }
        (mode, source)
    })
}

#[inline]
fn fast_indirect_entry() -> (SwitchMode, CpuSwitchSource) {
    static MODE: OnceLock<(SwitchMode, CpuSwitchSource)> = OnceLock::new();
    env_switch_mode_entry(&MODE, "XIAOHU_FAST_INDIRECT", "VICTORY_FAST_INDIRECT")
}

/// Fast ExecuteIndirect and compute dispatch path (default ON). For indirect
/// calls `=verify` compares the signature, buffer lookups and pipeline metadata.
/// It checks the TLS lookup path and skips the per-state cache.
#[inline]
pub(crate) fn fast_indirect() -> SwitchMode {
    fast_indirect_entry().0
}

#[inline]
fn fast_placed_view_entry() -> (SwitchMode, CpuSwitchSource) {
    static MODE: OnceLock<(SwitchMode, CpuSwitchSource)> = OnceLock::new();
    env_switch_mode_entry(&MODE, "XIAOHU_FAST_PLACED_VIEW", "VICTORY_FAST_PLACED_VIEW")
}

/// Fast placed-buffer SRV and CBV view-record creation path (default ON;
/// `=verify` compares all 8 record words and shader-heap membership).
#[inline]
pub(crate) fn fast_placed_view() -> SwitchMode {
    fast_placed_view_entry().0
}

#[inline]
fn fast_view_copy_entry() -> (SwitchMode, CpuSwitchSource) {
    static MODE: OnceLock<(SwitchMode, CpuSwitchSource)> = OnceLock::new();
    env_switch_mode_entry(&MODE, "XIAOHU_FAST_VIEW_COPY", "VICTORY_FAST_VIEW_COPY")
}

/// Fast descriptor copy and title-slot mirror path skipping unchanged slots and
/// lock-free generation checks (default ON; `=verify` compares slot bytes and host state).
#[inline]
pub(crate) fn fast_view_copy() -> SwitchMode {
    fast_view_copy_entry().0
}

#[inline]
fn fast_refresh_entry() -> (SwitchMode, CpuSwitchSource) {
    static MODE: OnceLock<(SwitchMode, CpuSwitchSource)> = OnceLock::new();
    env_switch_mode_entry(&MODE, "XIAOHU_FAST_REFRESH", "VICTORY_FAST_REFRESH")
}

/// Fast per-thread list-ID refresh/hold cache for owned shadow copies (default ON;
/// `=verify` checks `copies_held` membership against the old path).
#[inline]
pub(crate) fn fast_refresh() -> SwitchMode {
    fast_refresh_entry().0
}

#[inline]
fn fast_barriers_entry() -> (SwitchMode, CpuSwitchSource) {
    static MODE: OnceLock<(SwitchMode, CpuSwitchSource)> = OnceLock::new();
    env_switch_mode_entry(&MODE, "XIAOHU_FAST_BARRIERS", "VICTORY_FAST_BARRIERS")
}

/// Fast barrier-group path: lock-free `host_side` lookup, fused global widen/access,
/// and batched `list.stated` (default ON; `=verify` compares global/texture barriers in order).
#[inline]
pub(crate) fn fast_barriers() -> SwitchMode {
    fast_barriers_entry().0
}

/// Returns the cached effective state and source of the master switch and all 13
/// default-on CPU fast-path switches (each switch read once via its `OnceLock`).
pub fn cpu_fast_report() -> CpuFastReport {
    let opt = |name: &'static str,
               alias: &'static str,
               (mode, source): (OptMode, CpuSwitchSource)| CpuFastSwitch {
        name,
        alias,
        mode: mode.into_public(),
        source,
    };
    let sw = |name: &'static str,
              alias: &'static str,
              (mode, source): (SwitchMode, CpuSwitchSource)| CpuFastSwitch {
        name,
        alias,
        mode: mode.into_public(),
        source,
    };
    CpuFastReport {
        master_on: cpu_fast_master(),
        switches: [
            opt(
                "XIAOHU_HEAP_PASS_INC_WATCH",
                "VICTORY_HEAP_PASS_INC_WATCH",
                opt_heap_pass_inc_watch_entry(),
            ),
            opt(
                "XIAOHU_HEAP_PASS_MIN_PAR",
                "VICTORY_HEAP_PASS_MIN_PAR",
                opt_heap_pass_min_par_entry(),
            ),
            opt(
                "XIAOHU_SKIP_FRESH_STATE_CLEAR",
                "VICTORY_SKIP_FRESH_STATE_CLEAR",
                opt_skip_fresh_state_clear_entry(),
            ),
            opt(
                "XIAOHU_RETIRE_COM_BATCH",
                "VICTORY_RETIRE_COM_BATCH",
                opt_retire_com_batch_entry(),
            ),
            opt(
                "XIAOHU_BIND_TABLE_PLAN",
                "VICTORY_BIND_TABLE_PLAN",
                bind_table_plan_entry(),
            ),
            opt(
                "XIAOHU_BIND_REBUILD_FAST",
                "VICTORY_BIND_REBUILD_FAST",
                bind_rebuild_fast_entry(),
            ),
            opt(
                "XIAOHU_BIND_SETUP_FAST",
                "VICTORY_BIND_SETUP_FAST",
                bind_setup_fast_entry(),
            ),
            opt(
                "XIAOHU_BIND_STAGE_SKIP",
                "VICTORY_BIND_STAGE_SKIP",
                bind_stage_skip_entry(),
            ),
            sw(
                "XIAOHU_FAST_INDIRECT",
                "VICTORY_FAST_INDIRECT",
                fast_indirect_entry(),
            ),
            sw(
                "XIAOHU_FAST_PLACED_VIEW",
                "VICTORY_FAST_PLACED_VIEW",
                fast_placed_view_entry(),
            ),
            sw(
                "XIAOHU_FAST_VIEW_COPY",
                "VICTORY_FAST_VIEW_COPY",
                fast_view_copy_entry(),
            ),
            sw(
                "XIAOHU_FAST_REFRESH",
                "VICTORY_FAST_REFRESH",
                fast_refresh_entry(),
            ),
            sw(
                "XIAOHU_FAST_BARRIERS",
                "VICTORY_FAST_BARRIERS",
                fast_barriers_entry(),
            ),
        ],
    }
}

/// Formats all 13 CPU fast-path switches and their sources into one start-log line.
pub fn format_cpu_fast_start_line(report: &CpuFastReport) -> String {
    let mut out = format!(
        "cpu fast switches (master={}):",
        if report.master_on { "on" } else { "off" }
    );
    for sw in &report.switches {
        out.push(' ');
        out.push_str(sw.name);
        out.push('=');
        out.push_str(sw.mode.as_str());
        out.push_str(" (");
        out.push_str(sw.source.label());
        out.push(')');
    }
    out
}

/// Formats the compact `in effect: cpu fast: ...` value: `"on (default)"`,
/// `"off (master off)"`, or the exceptions.
pub fn format_cpu_fast_in_effect(report: &CpuFastReport) -> String {
    let base = if report.master_on {
        CpuFastMode::On
    } else {
        CpuFastMode::Off
    };
    let exceptions: Vec<String> = report
        .switches
        .iter()
        .filter(|sw| sw.mode != base)
        .map(|sw| format!("{}={} ({})", sw.name, sw.mode.as_str(), sw.source.label()))
        .collect();
    if exceptions.is_empty() {
        if report.master_on {
            "on (default)".to_owned()
        } else {
            "off (master off)".to_owned()
        }
    } else if report.master_on && exceptions.len() == report.switches.len() {
        if report.switches.iter().all(|sw| sw.mode == CpuFastMode::Off) {
            "off (all 13 by switch)".to_owned()
        } else if report
            .switches
            .iter()
            .all(|sw| sw.mode == CpuFastMode::Verify)
        {
            "verify (all 13 by switch)".to_owned()
        } else {
            format!("on (default); exceptions: {}", exceptions.join(", "))
        }
    } else if report.master_on {
        format!("on (default); exceptions: {}", exceptions.join(", "))
    } else {
        format!("off (master off); exceptions: {}", exceptions.join(", "))
    }
}

/// Parses a default-off boolean `XIAOHU_*` / `VICTORY_*` switch (`off|0|false|no`
/// vs `on|1|true|yes`). `XIAOHU_*` takes precedence over `VICTORY_*` when set and
/// non-empty. Returns `(enabled, unrecognized_raw)`.
pub(crate) fn parse_default_off_bool<'a>(
    xiaohu: Option<&'a str>,
    victory: Option<&'a str>,
) -> (bool, Option<&'a str>) {
    let raw = xiaohu
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| victory.map(str::trim).filter(|v| !v.is_empty()));
    let Some(v) = raw else {
        return (false, None);
    };
    match word_of(v) {
        Some(on) => (on, None),
        None => (false, Some(v)),
    }
}

/// A default-ON boolean switch: unset or empty means on, `0|off|false|no` turns
/// it off, an unrecognized value is warned about and leaves it on.
#[inline]
fn env_default_on_bool(cell: &OnceLock<bool>, var: &str, alias: &str) -> bool {
    *cell.get_or_init(|| {
        let x = std::env::var(var).ok();
        let v = std::env::var(alias).ok();
        default_on_bool(x.as_deref(), v.as_deref(), var)
    })
}

/// The pure part of [`env_default_on_bool`].
pub(crate) fn default_on_bool(xiaohu: Option<&str>, victory: Option<&str>, var: &str) -> bool {
    let set = |s: Option<&str>| s.map(str::trim).is_some_and(|t| !t.is_empty());
    if !set(xiaohu) && !set(victory) {
        return true;
    }
    let (on, bad) = parse_default_off_bool(xiaohu, victory);
    if let Some(raw) = bad {
        tracing::warn!(var, value = raw, "unrecognized switch value; leaving on");
        return true;
    }
    on
}

/// Worker-side first-use warm-up for mesh-shader pipelines made in play
/// (`XIAOHU_MESH_WARM` / `VICTORY_MESH_WARM`, default OFF; `1` turns it on).
/// Off by default: together with `XIAOHU_TEX_AHEAD` it measured about 4 % fewer
/// frames in steady play (three runs of three), while either one alone did not.
#[inline]
pub(crate) fn mesh_warm() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let x = std::env::var("XIAOHU_MESH_WARM").ok();
        let v = std::env::var("VICTORY_MESH_WARM").ok();
        let (on, bad) = parse_default_off_bool(x.as_deref(), v.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                var = "XIAOHU_MESH_WARM",
                value = raw,
                "unrecognized switch value; leaving off"
            );
        }
        on
    })
}

/// Worker-side first-use warm-up for startup-loaded (`holding`) mesh-shader
/// pipelines on preload workers during the loading hold, bounded per worker
/// to ~1 s so loading is not lengthened past ~1 s (`XIAOHU_MESH_WARM_HOLD` /
/// `VICTORY_MESH_WARM_HOLD`, default OFF: on 18 Dec it cost ~0.3 ms GPU / ~1 % fps for little freeze gain; `1` turns it on). Never warms during
/// live gameplay.
#[inline]
pub(crate) fn mesh_warm_hold() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let x = std::env::var("XIAOHU_MESH_WARM_HOLD").ok();
        let v = std::env::var("VICTORY_MESH_WARM_HOLD").ok();
        let (on, bad) = parse_default_off_bool(x.as_deref(), v.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                var = "XIAOHU_MESH_WARM_HOLD",
                value = raw,
                "unrecognized switch value; leaving off"
            );
        }
        on
    })
}

#[cfg(test)]
thread_local! {
    static RECORDER_FAST_TEST_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_recorder_fast_for_test(value: Option<bool>) {
    RECORDER_FAST_TEST_OVERRIDE.with(|c| c.set(value));
}

/// Opt-in per-draw command-list recorder fast path (`XIAOHU_RECORDER_FAST` /
/// `VICTORY_RECORDER_FAST`, default OFF; `1` turns it on):
/// 1. Marks staged texture SRVs with no host-tracked copy, alias, twin, or
///    placed target (`Kept::is_noop_texture`) steady (`Steady::Texture`) in
///    cache line 0 so repeated material-table binds hit `Seen` / `ro_hit`
///    instead of re-entering `stand()` -> `read_entry()` -> `readable()`.
/// 2. Adds a lazily allocated per-`draw::State` lock-free cache of
///    `Found::Fallback` placed views (`SHARED` / `Mine::fallback`) validated
///    against `Live` and `stage::moved()`, avoiding repeated `SHARED` shard
///    mutex locks, TLS fallback lookups, and `read_entry` `BUFFERS` re-resolves.
/// Identical recorded commands and zero extra steady-state memory when off.
#[inline]
pub(crate) fn recorder_fast() -> bool {
    #[cfg(test)]
    if let Some(v) = RECORDER_FAST_TEST_OVERRIDE.with(|c| c.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let x = std::env::var("XIAOHU_RECORDER_FAST").ok();
        let v = std::env::var("VICTORY_RECORDER_FAST").ok();
        let (on, bad) = parse_default_off_bool(x.as_deref(), v.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                var = "XIAOHU_RECORDER_FAST",
                value = raw,
                "unrecognized switch value; leaving off"
            );
        }
        on
    })
}

/// Keeps a second table list per root slot, of the layout before the last, so
/// that fills of two layouts in turn are each built from the last fill of
/// their own (`XIAOHU_TABLE_TWO_LAYOUTS`, alias `VICTORY_TABLE_TWO_LAYOUTS`,
/// default OFF). The same words, found with less work.
#[inline]
pub(crate) fn table_two_layouts() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_TABLE_TWO_LAYOUTS",
        "VICTORY_TABLE_TWO_LAYOUTS",
        "a second table list per root slot for fills of two layouts in turn",
    )
}

/// Keeps the list a stage has of its own of a table (views in place of fed
/// bytes) while the table's list stands (`XIAOHU_OWN_LIST_KEEP`, alias
/// `VICTORY_OWN_LIST_KEEP`, default OFF).
#[inline]
pub(crate) fn own_list_keep() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_OWN_LIST_KEEP",
        "VICTORY_OWN_LIST_KEEP",
        "a stage's own list of a table kept while the table stands",
    )
}

/// `XIAOHU_RECORDER_FAST_CHECK` (alias `VICTORY_RECORDER_FAST_CHECK`, default
/// OFF): one in how many answers of the recorder's fast paths is compared with
/// the slow way's (`crate::draw`'s `recheck`); 0: none is. `1` is one in 61,
/// a prime so that no order of draws hides one from it.
#[inline]
pub(crate) fn recorder_fast_check() -> u32 {
    static EVERY: OnceLock<u32> = OnceLock::new();
    *EVERY.get_or_init(|| {
        let x = std::env::var("XIAOHU_RECORDER_FAST_CHECK").ok();
        let v = std::env::var("VICTORY_RECORDER_FAST_CHECK").ok();
        let set = |raw: &Option<String>| raw.as_ref().is_some_and(|r| !r.trim().is_empty());
        let raw = if set(&x) { x } else { v };
        let every = parse_recorder_fast_check(raw.as_deref());
        if every != 0 {
            tracing::info!(one_in = every, "XIAOHU_RECORDER_FAST_CHECK");
        }
        every
    })
}

fn parse_recorder_fast_check(raw: Option<&str>) -> u32 {
    let raw = raw.map_or("", str::trim);
    match word_of(raw) {
        Some(true) => 61,
        Some(false) => 0,
        None => raw.parse().unwrap_or(0),
    }
}

#[cfg(test)]
thread_local! {
    static COPY_PRE_SEND_TEST_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static FED_MAPPED_TEST_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    static EPOCH_NARROW_TEST_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_copy_pre_send_for_test(value: Option<bool>) {
    COPY_PRE_SEND_TEST_OVERRIDE.with(|c| c.set(value));
}

#[cfg(test)]
pub(crate) fn set_fed_mapped_for_test(value: Option<bool>) {
    FED_MAPPED_TEST_OVERRIDE.with(|c| c.set(value));
}

#[cfg(test)]
pub(crate) fn set_epoch_narrow_for_test(value: Option<bool>) {
    EPOCH_NARROW_TEST_OVERRIDE.with(|c| c.set(value));
}

/// Opt-in narrowed buffer-sequence invalidation (`XIAOHU_EPOCH_NARROW` /
/// `VICTORY_EPOCH_NARROW`, default OFF; `1` turns it on):
/// keeps texture-registry (`texevents::told`) and texture-object
/// (`resource::object_changed`) address notifications from bumping the
/// buffer-only sequence counter (`descriptor::stage::buffer_seq()`), so
/// buffer-only caches (`Memo`, VB/IB `InputKey`, `StateIndirectCache`,
/// TLS `INDIRECT_RANGES`, `PromotedStageCache::cbv_stage_seq`, `CopyMemo`,
/// and fed-heap `byte_view_slots`) are not flushed by texture streaming.
/// Staged texture views, `stage::seq()`, `stage::changes_in`, `stage::moved()`,
/// `PromotedStageCache::srv_stage_seq`, and `StageSkipKey` remain on the full
/// sequence. With the switch off, `buffer_seq()` returns `seq()` unchanged.
#[inline]
pub(crate) fn epoch_narrow() -> bool {
    #[cfg(test)]
    if let Some(v) = EPOCH_NARROW_TEST_OVERRIDE.with(|c| c.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let x = std::env::var("XIAOHU_EPOCH_NARROW").ok();
        let v = std::env::var("VICTORY_EPOCH_NARROW").ok();
        let (on, bad) = parse_default_off_bool(x.as_deref(), v.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                var = "XIAOHU_EPOCH_NARROW",
                value = raw,
                "unrecognized switch value; leaving off"
            );
        }
        on
    })
}

/// Opt-in copy-queue pre-send (`XIAOHU_COPY_PRE_SEND` / `VICTORY_COPY_PRE_SEND`,
/// default OFF; `1` turns it on): drains already-queued fed-heap uploads,
/// non-readback buffer/taken-buffer uploads, and open-write-lock buffer objects
/// to `copy_queue` and signals `copy_fence` immediately after `advance_started()`
/// in async `Host::submit`, overlapping PCIe DMA with CPU submission preparation
/// (`object_send`, `ask_once`, `run_deferred`, `preludes`, `texture_send`) and
/// prior graphics execution. Any remaining `pieces`, readback sends, or
/// concurrently arrived uploads still drain at the original `small_and_heap_send`
/// point in strict FIFO order.
#[inline]
pub(crate) fn copy_pre_send() -> bool {
    #[cfg(test)]
    if let Some(v) = COPY_PRE_SEND_TEST_OVERRIDE.with(|c| c.get()) {
        return v;
    }
    if let Some(asked) = crate::live_words::COPY_EARLY.asked() {
        return asked;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let x = std::env::var("XIAOHU_COPY_PRE_SEND").ok();
        let v = std::env::var("VICTORY_COPY_PRE_SEND").ok();
        let (on, bad) = parse_default_off_bool(x.as_deref(), v.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                var = "XIAOHU_COPY_PRE_SEND",
                value = raw,
                "unrecognized switch value; leaving off"
            );
        }
        on
    })
}

/// Opt-in ReBAR / `D3D12_HEAP_TYPE_GPU_UPLOAD` direct-mapped fed graphics heap
/// (`XIAOHU_FED_MAPPED` / `VICTORY_FED_MAPPED`, default OFF; `1` turns it on):
/// backs the fed graphics heap with a persistently mapped `GPU_UPLOAD` heap
/// (same VRAM size, falling back to `DEFAULT` + copy queue if unsupported) and
/// writes announced ranges directly to BAR VRAM (clipped against `cards_own`
/// and fenced with `_mm_sfence()`), eliminating fed-heap copy-queue commands
/// and staging traffic.
#[inline]
pub(crate) fn fed_mapped() -> bool {
    #[cfg(test)]
    if let Some(v) = FED_MAPPED_TEST_OVERRIDE.with(|c| c.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let x = std::env::var("XIAOHU_FED_MAPPED").ok();
        let v = std::env::var("VICTORY_FED_MAPPED").ok();
        let (on, bad) = parse_default_off_bool(x.as_deref(), v.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                var = "XIAOHU_FED_MAPPED",
                value = raw,
                "unrecognized switch value; leaving off"
            );
        }
        on
    })
}

/// Cold-start pipeline smoothing (`XIAOHU_COLD_SMOOTH` / `VICTORY_COLD_SMOOTH`,
/// default OFF): prioritizes boot/menu graphics and first-use draw order ahead
/// of heavy compute warmup, prewarms shipped common quad-mask variants on fresh
/// installs before world entry, skips blocking 16 ms compile-drop probes on
/// cold/untranslated Tier-2 pipelines, and reserves one urgent worker plus
/// front-of-queue bumping for blocking in-play waits.
#[inline]
pub(crate) fn cold_smooth() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let x = std::env::var("XIAOHU_COLD_SMOOTH").ok();
        let v = std::env::var("VICTORY_COLD_SMOOTH").ok();
        let (on, bad) = parse_default_off_bool(x.as_deref(), v.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                var = "XIAOHU_COLD_SMOOTH",
                value = raw,
                "unrecognized switch value; leaving off"
            );
        }
        if on {
            tracing::info!(
                "pipelines (XIAOHU_COLD_SMOOTH): cold-start smoothing active (first-use startup priority, fresh-install common quad prewarm, zero-stall cold compile-drop, reserved urgent waiter lane)"
            );
        }
        on
    })
}

/// Cross-update warm-map hint carry-over (`XIAOHU_WARM_MAP_CARRY` /
/// `VICTORY_WARM_MAP_CARRY`; unset, as the switch below): when the current build's
/// `warm-map-<16hex>.bin` is missing and the GPU driver has not changed,
/// carries over the newest previous warm map as a hint and re-resolves each
/// entry through the content-keyed `blobs-*.pak` lookup during the loading hold
/// without trusting stale blob keys.
#[inline]
pub(crate) fn warm_map_carry() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| kept_over_an_update().1)
}

/// Scoped pipeline warm-manifest identity (`XIAOHU_CACHE_KEY_SCOPED` /
/// `VICTORY_CACHE_KEY_SCOPED`, default OFF): hashes only `xiaohu-shader`'s
/// transitive dependency closure in `Cargo.lock`, translator sources/settings,
/// descriptor-affecting pipeline sources, and evaluated format/RT-slot tables
/// instead of the entire workspace `Cargo.lock` and all 39 `PIPELINE_SOURCES`.
#[inline]
pub(crate) fn cache_key_scoped() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let x = std::env::var("XIAOHU_CACHE_KEY_SCOPED").ok();
        let v = std::env::var("VICTORY_CACHE_KEY_SCOPED").ok();
        let (on, bad) = parse_default_off_bool(x.as_deref(), v.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                var = "XIAOHU_CACHE_KEY_SCOPED",
                value = raw,
                "unrecognized switch value; leaving off"
            );
        }
        on
    })
}

/// Per-program verified shader output-digest manifest lookup
/// (`XIAOHU_SHADER_DIGEST_KEEP` / `VICTORY_SHADER_DIGEST_KEEP`, default OFF; a
/// build without a manifest beside it keys as it did before):
/// when a verified output-digest manifest matches the current translator build
/// and live translation settings, keys covered base/quad shader translations
/// by their verified 128-bit `VSH1` output digest so translator edits keep
/// unchanged programs warm on disk across updates.
#[inline]
pub(crate) fn shader_digest_keep() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| kept_over_an_update().0)
}

/// The two switches above, read as the launcher reads them
/// (`shader_cache::digest_manifest::kept_over_an_update`).
fn kept_over_an_update() -> (bool, bool) {
    let keep = (std::env::var("XIAOHU_SHADER_DIGEST_KEEP").ok(), std::env::var("VICTORY_SHADER_DIGEST_KEEP").ok());
    let carry = (std::env::var("XIAOHU_WARM_MAP_CARRY").ok(), std::env::var("VICTORY_WARM_MAP_CARRY").ok());
    crate::shader_cache::digest_manifest::kept_over_an_update(
        (keep.0.as_deref(), keep.1.as_deref()),
        (carry.0.as_deref(), carry.1.as_deref()),
    )
}

/// Whether a translated shader kept by its output (`XIAOHU_SHADER_DIGEST_KEEP`)
/// replaces the older releases' files of the same program on disk
/// (`XIAOHU_SHADER_OLD_CLEAN` / `VICTORY_SHADER_OLD_CLEAN`, default OFF).
#[inline]
pub(crate) fn shader_old_clean() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let x = std::env::var("XIAOHU_SHADER_OLD_CLEAN").ok();
        let v = std::env::var("VICTORY_SHADER_OLD_CLEAN").ok();
        let (on, bad) = parse_default_off_bool(x.as_deref(), v.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                var = "XIAOHU_SHADER_OLD_CLEAN",
                value = raw,
                "unrecognized switch value; leaving off"
            );
        }
        on
    })
}

/// Whether the compiled pipelines of display drivers this PC no longer runs
/// are removed from the cache (`XIAOHU_BLOBS_OLD_CLEAN` /
/// `VICTORY_BLOBS_OLD_CLEAN`, default OFF).
pub(crate) fn blobs_old_clean() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let x = std::env::var("XIAOHU_BLOBS_OLD_CLEAN").ok();
        let v = std::env::var("VICTORY_BLOBS_OLD_CLEAN").ok();
        let (on, bad) = parse_default_off_bool(x.as_deref(), v.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                var = "XIAOHU_BLOBS_OLD_CLEAN",
                value = raw,
                "unrecognized switch value; leaving off"
            );
        }
        on
    })
}

/// Weighted shader-compile permits (`XIAOHU_COMPILE_PERMITS` /
/// `VICTORY_COMPILE_PERMITS`, default OFF): gates cold driver PSO compiles by
/// DXIL IR byte size and live available physical/commit memory, caps concurrent
/// heavy-shader and live-play background compiles, and yields background
/// compilers immediately whenever an urgent or inline title compile waits.
#[inline]
pub(crate) fn compile_permits() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let x = std::env::var("XIAOHU_COMPILE_PERMITS").ok();
        let v = std::env::var("VICTORY_COMPILE_PERMITS").ok();
        let (on, bad) = parse_default_off_bool(x.as_deref(), v.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                var = "XIAOHU_COMPILE_PERMITS",
                value = raw,
                "unrecognized switch value; leaving off"
            );
        }
        if on {
            tracing::info!(
                "pipelines (XIAOHU_COMPILE_PERMITS): weighted IR-size + available-memory compile permits active (urgent/inline priority, heavy-shader & live-play concurrency caps)"
            );
        }
        on
    })
}

/// Dynamic Reflex CPU-bound pause (`XIAOHU_REFLEX_CPU_PAUSE` /
/// `VICTORY_REFLEX_CPU_PAUSE`, default OFF): pauses NVIDIA driver low-latency
/// sleep mode (`NvAPI_D3D_SetSleepMode` with `low_latency=0, boost=0`) and
/// skips pre-tick `NvAPI_D3D_Sleep` while live `NvAPI_D3D_GetLatency` GPU-busy
/// telemetry shows the game is CPU-bound (88%/96% GPU-busy hysteresis),
/// keeping PCL markers active and resuming immediately when GPU-bound or
/// under Frame Generation / frame caps.
#[inline]
pub(crate) fn reflex_cpu_pause() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let x = std::env::var("XIAOHU_REFLEX_CPU_PAUSE").ok();
        let v = std::env::var("VICTORY_REFLEX_CPU_PAUSE").ok();
        let (on, bad) = parse_default_off_bool(x.as_deref(), v.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                var = "XIAOHU_REFLEX_CPU_PAUSE",
                value = raw,
                "unrecognized switch value; leaving off"
            );
        }
        on
    })
}

static REFLEX_FEED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn resolve_reflex_feed(
    primary: Option<&str>,
    alias: Option<&str>,
    cpu_pause: bool,
) -> bool {
    let asked = xiaohu_core::switch::asked_either_in(
        "XIAOHU_REFLEX_FEED",
        primary.map(std::ffi::OsStr::new),
        "VICTORY_REFLEX_FEED",
        alias.map(std::ffi::OsStr::new),
    ) == Some(true);
    asked && !cpu_pause
}

/// Resolve `XIAOHU_REFLEX_FEED` (alias `VICTORY_REFLEX_FEED`) once on the
/// startup thread (default OFF). Mutually exclusive with
/// `XIAOHU_REFLEX_CPU_PAUSE=1`.
pub fn init_reflex_feed() {
    let cpu_pause = reflex_cpu_pause();
    let primary = std::env::var("XIAOHU_REFLEX_FEED").ok();
    let alias = std::env::var("VICTORY_REFLEX_FEED").ok();
    let asked = resolve_reflex_feed(primary.as_deref(), alias.as_deref(), false);
    let on = asked && !cpu_pause;
    if on {
        tracing::info!(
            var = "XIAOHU_REFLEX_FEED",
            "perf: bounded pre-tick Reflex pacing enabled"
        );
    } else if asked {
        tracing::info!(
            var = "XIAOHU_REFLEX_FEED",
            "perf: XIAOHU_REFLEX_FEED ignored because XIAOHU_REFLEX_CPU_PAUSE is enabled"
        );
    }
    REFLEX_FEED.store(on, std::sync::atomic::Ordering::Relaxed);
}

#[inline]
pub(crate) fn reflex_feed() -> bool {
    REFLEX_FEED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Hardened NVIDIA Reflex timing and CPU-bound pause heuristics
/// (`XIAOHU_REFLEX_HARDEN` / `VICTORY_REFLEX_HARDEN`, default OFF):
/// ends simulation at the first frame-heap flip (instead of waiting for tick
/// return across render-thread stalls), and when paired with
/// `XIAOHU_REFLEX_CPU_PAUSE=1` evaluates GPU-busy share over a sustained
/// 16-frame window, requires 4 consecutive >=96% readings to exit a pause,
/// raises initial calm frames to 32 with backoff capped at 128 and eased over
/// quiet stretches, and filters/attributes foreign overlay latency markers.
#[inline]
pub(crate) fn reflex_harden() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let x = std::env::var("XIAOHU_REFLEX_HARDEN").ok();
        let v = std::env::var("VICTORY_REFLEX_HARDEN").ok();
        let (on, bad) = parse_default_off_bool(x.as_deref(), v.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                var = "XIAOHU_REFLEX_HARDEN",
                value = raw,
                "unrecognized switch value; leaving off"
            );
        }
        on
    })
}

/// Hardened 32,768-bucket atomic slot filter in `texevents`
/// (`XIAOHU_TEXEVENTS_FILTER` / `VICTORY_TEXEVENTS_FILTER`, default OFF):
/// single-atomic Fibonacci-hashed bucket probe with saturating RMW counts,
/// zero-gap `by_handle <-> lingering` transfers, and pre-lock RAII slot claims
/// so concurrent teardowns on overlapping descriptor heaps skip the registry
/// lock safely without racing insertions or releases.
#[inline]
pub(crate) fn texevents_filter() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let x = std::env::var("XIAOHU_TEXEVENTS_FILTER").ok();
        let v = std::env::var("VICTORY_TEXEVENTS_FILTER").ok();
        let (on, bad) = parse_default_off_bool(x.as_deref(), v.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                var = "XIAOHU_TEXEVENTS_FILTER",
                value = raw,
                "unrecognized switch value; leaving off"
            );
        }
        on
    })
}

/// Re-entry-safe bounded thread-local scratch lists and fast non-SipHash maps
/// in `shadow.rs` hot paths (`XIAOHU_SHADOW_TLS` / `VICTORY_SHADOW_TLS`,
/// default OFF): eliminates per-refresh `Vec` and 64 KiB page-buffer heap
/// churn across `update`, `merge_under_writes`, `update_pieces`, and
/// `copy_stale_pieces`, bounds retained TLS capacity to 256 KiB per slot,
/// and switches `PreparedStore` / `windows_held` off SipHash.
#[inline]
pub(crate) fn shadow_tls() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let x = std::env::var("XIAOHU_SHADOW_TLS").ok();
        let v = std::env::var("VICTORY_SHADOW_TLS").ok();
        let (on, bad) = parse_default_off_bool(x.as_deref(), v.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                var = "XIAOHU_SHADOW_TLS",
                value = raw,
                "unrecognized switch value; leaving off"
            );
        }
        on
    })
}

/// Warm startup pipeline worker scaling (`XIAOHU_WARM_WORKERS_SCALE` /
/// `VICTORY_WARM_WORKERS_SCALE`, default OFF): when the warm manifest loads
/// with entries during startup hold, scales temporary blob-loading workers up
/// to `min(logical_cpus, 24)` budgeted by `min(avail_phys, avail_commit)`
/// (1.5 GiB per running worker + 3 GiB floor + 512 MiB per extra worker) and
/// retires them automatically if the hold ends or > 8 cold compiles occur.
#[inline]
pub(crate) fn warm_workers_scale() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let x = std::env::var("XIAOHU_WARM_WORKERS_SCALE").ok();
        let v = std::env::var("VICTORY_WARM_WORKERS_SCALE").ok();
        let (on, bad) = parse_default_off_bool(x.as_deref(), v.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                var = "XIAOHU_WARM_WORKERS_SCALE",
                value = raw,
                "unrecognized switch value; leaving off"
            );
        }
        on
    })
}

/// `XIAOHU_ENDED_VIEWS` / `VICTORY_ENDED_VIEWS` (default ON): the two programs that
/// blur a character's make-up read zeros past the end of their weights, as on the
/// console (`pipeline::host::ended_views`).
pub(crate) fn ended_views() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_ENDED_VIEWS", "VICTORY_ENDED_VIEWS")
}

/// `XIAOHU_WARM_DRAWN_FIRST` / `VICTORY_WARM_DRAWN_FIRST` (default ON): where
/// more early pipelines are listed than are kept ready, the ones drawn in
/// earlier runs are kept (`pipeline::make::choose_warm_places`).
pub(crate) fn warm_drawn_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_WARM_DRAWN_FIRST", "VICTORY_WARM_DRAWN_FIRST")
}

/// Source mode for `XIAOHU_FIRST_USE_MANIFEST` (alias `VICTORY_FIRST_USE_MANIFEST`,
/// default OFF).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FirstUseManifestMode {
    Off,
    Default,
    File(std::path::PathBuf),
}

pub(crate) fn parse_first_use_manifest_mode(
    primary: Option<&str>,
    alias: Option<&str>,
) -> FirstUseManifestMode {
    let raw = primary
        .map(xiaohu_core::switch::unquoted)
        .filter(|s| !s.is_empty())
        .or_else(|| alias.map(xiaohu_core::switch::unquoted).filter(|s| !s.is_empty()));
    let Some(v) = raw else {
        return FirstUseManifestMode::Off;
    };
    match v.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" | "none" => FirstUseManifestMode::Off,
        "1" | "on" | "true" | "yes" | "default" => FirstUseManifestMode::Default,
        _ => FirstUseManifestMode::File(std::path::PathBuf::from(v)),
    }
}

/// The first start of all and the start after a full rebuild
/// (`XIAOHU_FIRST_START` / `VICTORY_FIRST_START`, default ON with NVIDIA
/// cards, OFF with AMD and Intel ones, see [`first_start_of`]): the world waits
/// only for the pipelines real sessions used (`pipeline/first_start.rs`).
/// Brings the shipped first-use list with it unless
/// `XIAOHU_FIRST_USE_MANIFEST` says otherwise.
#[inline]
pub(crate) fn first_start() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let x = std::env::var("XIAOHU_FIRST_START").ok();
        let v = std::env::var("VICTORY_FIRST_START").ok();
        // The unit tests run without a card: they get the switch's off side.
        let other_card = cfg!(test)
            || xiaohu_shader::emit::host_is_amd()
            || xiaohu_shader::emit::host_is_intel();
        let on = first_start_of(x.as_deref(), v.as_deref(), other_card);
        if on {
            tracing::info!(
                "pipelines (XIAOHU_FIRST_START): the world waits only for pipelines real sessions used; compute pipelines never dispatched are made later"
            );
        }
        on
    })
}

/// The pure part of [`first_start`]. With AMD and Intel cards no first start
/// has been seen with it, and what it does there beside the rest
/// (`pipeline/first_start.rs`) is untried: off unless asked for.
fn first_start_of(xiaohu: Option<&str>, victory: Option<&str>, other_card: bool) -> bool {
    if other_card {
        parse_default_off_bool(xiaohu, victory).0
    } else {
        default_on_bool(xiaohu, victory, "XIAOHU_FIRST_START")
    }
}

/// Shipped chronological first-use pipeline manifest mode
/// (`XIAOHU_FIRST_USE_MANIFEST` / `VICTORY_FIRST_USE_MANIFEST`, default OFF).
#[inline]
pub(crate) fn first_use_manifest_mode() -> &'static FirstUseManifestMode {
    static MODE: OnceLock<FirstUseManifestMode> = OnceLock::new();
    MODE.get_or_init(|| {
        let x = std::env::var("XIAOHU_FIRST_USE_MANIFEST").ok();
        let v = std::env::var("VICTORY_FIRST_USE_MANIFEST").ok();
        let said = |raw: &Option<String>| raw.as_deref().is_some_and(|s| !s.trim().is_empty());
        let mode = if first_start() && !said(&x) && !said(&v) {
            FirstUseManifestMode::Default
        } else {
            parse_first_use_manifest_mode(x.as_deref(), v.as_deref())
        };
        match &mode {
            FirstUseManifestMode::Off => {}
            FirstUseManifestMode::Default => {
                tracing::info!(
                    "pipelines (XIAOHU_FIRST_USE_MANIFEST): shipped first-use manifest active (chronological boot/draw/compute/quad startup ordering on fresh or cold caches)"
                );
            }
            FirstUseManifestMode::File(path) => {
                tracing::info!(
                    path = %path.display(),
                    "pipelines (XIAOHU_FIRST_USE_MANIFEST): explicit first-use manifest active"
                );
            }
        }
        mode
    })
}

/// Whether `XIAOHU_FIRST_USE_MANIFEST` is enabled (built-in or explicit path).
#[inline]
pub(crate) fn first_use_manifest() -> bool {
    !matches!(first_use_manifest_mode(), FirstUseManifestMode::Off)
}

/// Source mode for `XIAOHU_ARCHIVE_PRECOMPILE` (alias `VICTORY_ARCHIVE_PRECOMPILE`,
/// default OFF).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ArchivePrecompileMode {
    Off,
    Default,
    File(std::path::PathBuf),
}

pub(crate) fn parse_archive_precompile_mode(
    primary: Option<&str>,
    alias: Option<&str>,
) -> ArchivePrecompileMode {
    let raw = primary
        .map(xiaohu_core::switch::unquoted)
        .filter(|s| !s.is_empty())
        .or_else(|| alias.map(xiaohu_core::switch::unquoted).filter(|s| !s.is_empty()));
    let Some(v) = raw else {
        return ArchivePrecompileMode::Off;
    };
    match v.to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" | "none" => ArchivePrecompileMode::Off,
        "1" | "on" | "true" | "yes" | "default" => ArchivePrecompileMode::Default,
        _ => ArchivePrecompileMode::File(std::path::PathBuf::from(v)),
    }
}

/// Archive-backed pipeline precompile mode (`XIAOHU_ARCHIVE_PRECOMPILE` /
/// `VICTORY_ARCHIVE_PRECOMPILE`, default OFF).
///
/// When enabled, reads shader containers directly from the title's own shader
/// archive (`shaders.rpf`, plus embedded containers in title binaries when
/// needed) and precompiles graphics/mesh/compute pipelines + quad variants at
/// startup/loading (and in offline `preload`) even on a fresh/cold cache with
/// no prior `created-pipelines.bin` / `created-shaders.bin`, linking them at
/// runtime by exact pipeline key.
#[inline]
pub(crate) fn archive_precompile_mode() -> &'static ArchivePrecompileMode {
    static MODE: OnceLock<ArchivePrecompileMode> = OnceLock::new();
    MODE.get_or_init(|| {
        let x = std::env::var("XIAOHU_ARCHIVE_PRECOMPILE").ok();
        let v = std::env::var("VICTORY_ARCHIVE_PRECOMPILE").ok();
        parse_archive_precompile_mode(x.as_deref(), v.as_deref())
    })
}

/// Whether the archive is ruled out by name (`XIAOHU_ARCHIVE_PRECOMPILE=0`),
/// so that [`first_start`] does not read it either.
pub(crate) fn archive_precompile_ruled_out() -> bool {
    static OUT: OnceLock<bool> = OnceLock::new();
    *OUT.get_or_init(|| {
        let x = std::env::var("XIAOHU_ARCHIVE_PRECOMPILE").ok();
        let v = std::env::var("VICTORY_ARCHIVE_PRECOMPILE").ok();
        archive_ruled_out(x.as_deref(), v.as_deref())
    })
}

fn archive_ruled_out(primary: Option<&str>, alias: Option<&str>) -> bool {
    let said = |raw: Option<&str>| raw.is_some_and(|raw| !xiaohu_core::switch::unquoted(raw).is_empty());
    (said(primary) || said(alias)) && parse_archive_precompile_mode(primary, alias) == ArchivePrecompileMode::Off
}

/// Whether `XIAOHU_ARCHIVE_PRECOMPILE` is enabled (built-in or explicit recipe path).
#[inline]
pub fn archive_precompile() -> bool {
    !matches!(archive_precompile_mode(), ArchivePrecompileMode::Off)
}
/// Skip the allocator budget query when its result cannot affect mip eviction.
pub(crate) fn trim_budget_on_demand() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::on("XIAOHU_TRIM_BUDGET_ON_DEMAND"))
}

/// Past the card's target, drop kept mip textures one by one only until the
/// heaps have the reserve free, not until they have the whole deficit
/// (`XIAOHU_KEPT_TRIM_BOUND`, default OFF; `crate::mips`).
pub(crate) fn kept_trim_bound() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::on("XIAOHU_KEPT_TRIM_BOUND"))
}

/// Have one upload heap made ahead on a thread of ours, and kept while empty,
/// on cards under 10 GB too (`XIAOHU_UPLOAD_HEAP_AHEAD`, default OFF;
/// `crate::heaps`). With `XIAOHU_ALLOC_OFF_FRAME` on it changes nothing.
pub(crate) fn upload_heap_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::on("XIAOHU_UPLOAD_HEAP_AHEAD"))
}

/// Begin the stock of upload heaps while the first world of a run loads, and
/// from 4 GB of free memory on (`XIAOHU_UPLOAD_STOCK_EARLY`, alias
/// `VICTORY_UPLOAD_STOCK_EARLY`, default OFF; `crate::heaps`, `entry_target`).
pub(crate) fn upload_stock_early() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::on_either("XIAOHU_UPLOAD_STOCK_EARLY", "VICTORY_UPLOAD_STOCK_EARLY"))
}

/// Have the card heaps and list scratch chunks of the world's first frames
/// made on a thread of ours while the loading screen still shows
/// (`XIAOHU_ENTRY_AHEAD`, default OFF; `crate::alloc_bg::enqueue_entry_ahead`).
pub(crate) fn entry_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::on("XIAOHU_ENTRY_AHEAD"))
}

/// Have the mesh pipelines of the first world bound once on a thread of ours
/// between the startup warm-up and that world (`XIAOHU_ENTRY_BINDS`, default
/// OFF; `crate::pipeline`).
pub(crate) fn entry_binds() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::on("XIAOHU_ENTRY_BINDS"))
}

/// The same for the compute pipelines worlds dispatch
/// (`XIAOHU_ENTRY_BINDS_COMPUTE`, default OFF; `crate::pipeline`).
pub(crate) fn entry_binds_compute() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::on("XIAOHU_ENTRY_BINDS_COMPUTE"))
}

/// Keep more than one empty upload heap while the PC has memory to spare
/// (`XIAOHU_UPLOAD_HEAP_STOCK`, default ON; `crate::heaps`).
pub(crate) fn upload_heap_stock() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::asked("XIAOHU_UPLOAD_HEAP_STOCK").unwrap_or(true))
}

/// Which heaps of placed buffers are made of 32 MiB, four in the place of one
/// (`XIAOHU_HEAP_PARTS`, default OFF; `crate::heaps`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HeapParts {
    Off,
    /// `upload`: those for uploads alone.
    Uploads,
    /// An on word: the card's too.
    Both,
}

fn heap_parts_in(value: Option<&std::ffi::OsStr>) -> HeapParts {
    let uploads = value.is_some_and(|v| xiaohu_core::switch::match_word(&v.to_string_lossy(), &["upload"]).is_some());
    if uploads {
        HeapParts::Uploads
    } else if xiaohu_core::switch::value_on("XIAOHU_HEAP_PARTS", value) {
        HeapParts::Both
    } else {
        HeapParts::Off
    }
}

pub(crate) fn heap_parts_asked() -> HeapParts {
    static ASKED: OnceLock<HeapParts> = OnceLock::new();
    *ASKED.get_or_init(|| heap_parts_in(std::env::var_os("XIAOHU_HEAP_PARTS").as_deref()))
}

/// The card's heaps in parts (those for uploads are then too).
pub(crate) fn heap_parts() -> bool {
    heap_parts_asked() == HeapParts::Both
}

/// The heaps for uploads in parts.
pub(crate) fn heap_parts_uploads() -> bool {
    heap_parts_asked() != HeapParts::Off
}

/// Keep one idle upload arena beside the one in use while there is memory to
/// spare (`XIAOHU_STAGING_KEEP`, alias `VICTORY_STAGING_KEEP`, default OFF;
/// `crate::staging`).
pub(crate) fn staging_keep() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| xiaohu_core::switch::on_either("XIAOHU_STAGING_KEEP", "VICTORY_STAGING_KEEP"))
}

/// Step the streaming pressure by time, not by every frame of a loading
/// screen (`XIAOHU_PRESSURE_STEP_TIME`, alias `VICTORY_PRESSURE_STEP_TIME`,
/// default OFF; `crate::cardmem`).
pub(crate) fn pressure_step_time() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_PRESSURE_STEP_TIME", "VICTORY_PRESSURE_STEP_TIME").unwrap_or(false)
    })
}

/// A shortage of streaming memory that comes long after the last one does not
/// pay that one's backoff (`XIAOHU_PRESSURE_NEW_SPELL`, alias
/// `VICTORY_PRESSURE_NEW_SPELL`, default OFF until it has been run;
/// `crate::cardmem` `Pressure`).
pub(crate) fn pressure_new_spell() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_PRESSURE_NEW_SPELL", "VICTORY_PRESSURE_NEW_SPELL").unwrap_or(false)
    })
}

/// Pre-allocates streamed mip host textures on the storage landing thread
/// after detiling and outside the state lock (`XIAOHU_TEX_AHEAD` /
/// `VICTORY_TEX_AHEAD`, default ON; `0` turns it off).
#[inline]
pub(crate) fn tex_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_TEX_AHEAD", "VICTORY_TEX_AHEAD")
}

/// Hoist `mesh_rest`/`cardzones`/heap setup across stages in `draw::State::bind`,
/// skip `scratch.made` take/scan on `<= 8` tables, use direct `built_opt_plan`,
/// single-pass `starts` chunk check, and split `root_cbvs`/`root_srvs` loops
/// with `SLOT_TABLES` first (`XIAOHU_BIND_FAST_LOOP` / `VICTORY_BIND_FAST_LOOP`,
/// default ON — pure waste removal with identical GPU output).
#[inline]
pub(crate) fn bind_fast_loop() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_BIND_FAST_LOOP", "VICTORY_BIND_FAST_LOOP")
}

/// Decode already-read `[u64; 4]` transient records directly on carry mismatch in
/// `draw::State::stand`, use inline `found0: u64`, avoid zero-filling existing
/// `built.records`, hoist loop-invariant checks, and fuse 2-pass `emptied`/`opened`
/// + `owe()` (`XIAOHU_STAND_SINGLE_READ` / `VICTORY_STAND_SINGLE_READ`, default ON).
#[inline]
pub(crate) fn stand_single_read() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_STAND_SINGLE_READ", "VICTORY_STAND_SINGLE_READ")
}

/// Check `Seen` first for standing `Own::None` staged entries and decode cached
/// `built.records[i]` on `Seen` miss inside `draw::State::read_entry`
/// (`XIAOHU_READ_ENTRY_CACHED_RECORD` / `VICTORY_READ_ENTRY_CACHED_RECORD`,
/// default ON — pure waste removal with identical GPU output).
#[inline]
pub(crate) fn read_entry_cached_record() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_READ_ENTRY_CACHED_RECORD",
        "VICTORY_READ_ENTRY_CACHED_RECORD",
    )
}

/// Hoist `bind_owing_inline()` inside `draw::reads_any_owed` and use inline-only
/// helper from `stage_lists` (`XIAOHU_READS_OWED_HOIST` / `VICTORY_READS_OWED_HOIST`,
/// default ON).
#[inline]
pub(crate) fn reads_owed_hoist() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_READS_OWED_HOIST", "VICTORY_READS_OWED_HOIST")
}

/// Per-`State` 4-entry `IndirectStateCache` in `draw::State::execute_indirect_with_sig`
/// (zero TLS, zero `RefCell`, zero `Arc`/`Rc` clone, shared `(opened, seq, frame)`
/// snapshot across `args` and `count`, `fed_held_list` fast check;
/// `XIAOHU_INDIRECT_STATE_CACHE` / `VICTORY_INDIRECT_STATE_CACHE`, default ON).
#[inline]
pub(crate) fn indirect_state_cache() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_INDIRECT_STATE_CACHE",
        "VICTORY_INDIRECT_STATE_CACHE",
    )
}

/// 4-slot persistent-table cache, inline `SlotTable::has_built` guard, no-op
/// re-bind short-circuit, and in-place `Root::Table` write in `draw::State::set_table`
/// (`XIAOHU_SET_TABLE_FAST` / `VICTORY_SET_TABLE_FAST`, default ON).
#[inline]
pub(crate) fn set_table_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_SET_TABLE_FAST", "VICTORY_SET_TABLE_FAST")
}

/// Decode cached `built.records[i]` and reuse per-list dynamic slots for confirmed
/// `carried_bytes` fed-heap views in `draw::State::view_entry`
/// (`XIAOHU_VIEW_ENTRY_CACHED_RAW` / `VICTORY_VIEW_ENTRY_CACHED_RAW`, default ON).
#[inline]
pub(crate) fn view_entry_cached_raw() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_VIEW_ENTRY_CACHED_RAW",
        "VICTORY_VIEW_ENTRY_CACHED_RAW",
    )
}

/// Dense sequential / bounds-check-free sparse clear in `Seen::clear` and
/// `Seen::empty_list_bits`, plus single-clear `Seen::begin` when `live` changes
/// (`XIAOHU_SEEN_CLEAR_FAST` / `VICTORY_SEEN_CLEAR_FAST`, default ON).
#[inline]
pub(crate) fn seen_clear_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_SEEN_CLEAR_FAST", "VICTORY_SEEN_CLEAR_FAST")
}

/// Sparse `vertex_mask` clear and empty-guards for `refresh_cache`, `last_stage`,
/// `lent`, and persistent-only `SlotTable`s in `draw::State::clear`
/// (`XIAOHU_STATE_CLEAR_TRIM` / `VICTORY_STATE_CLEAR_TRIM`, default ON).
#[inline]
pub(crate) fn state_clear_trim() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_STATE_CLEAR_TRIM", "VICTORY_STATE_CLEAR_TRIM")
}

/// Inline `(heap_key, next, end)` range cursor in `draw::State::single`,
/// eliminating per-list `Vec<u32>` alloc/free (`XIAOHU_SINGLE_RANGE_CURSOR` /
/// `VICTORY_SINGLE_RANGE_CURSOR`, default ON).
#[inline]
pub(crate) fn single_range_cursor() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_SINGLE_RANGE_CURSOR",
        "VICTORY_SINGLE_RANGE_CURSOR",
    )
}

/// 8-slot inline MRU `kept_psos_fast` cache and skip `kept_roots` when `!new_pso`
/// in `draw::State::bind_pso` (`XIAOHU_BIND_PSO_FAST_CACHE` /
/// `VICTORY_BIND_PSO_FAST_CACHE`, default ON).
#[inline]
pub(crate) fn bind_pso_fast_cache() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_BIND_PSO_FAST_CACHE",
        "VICTORY_BIND_PSO_FAST_CACHE",
    )
}

/// Zero-atomic `slots == 0 && !indexed` fast path, inline `quad_mask` guard,
/// `mesh_rest == Off` rest-load skip, and empty-target fast return in
/// `draw::State::prepare_indirect_mesh` and `draw::State::prepare_for_mesh`
/// (`XIAOHU_PREPARE_MESH_FAST` / `VICTORY_PREPARE_MESH_FAST`, default ON).
#[inline]
pub(crate) fn prepare_mesh_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_PREPARE_MESH_FAST", "VICTORY_PREPARE_MESH_FAST")
}

/// Batch `Instant::now()` / `PREPARING[0..2].fetch_add` across `Step::Fill` /
/// `Step::Copy` steps in `HostList::run_deferred`, merge its double `deferred`
/// lock, and skip empty `card_declared` / `card_closed` / `open_uses` locks.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn run_deferred_batch_time() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_RUN_DEFERRED_BATCH_TIME",
        "VICTORY_RUN_DEFERRED_BATCH_TIME",
    )
}

/// Fast bounding-box pre-scan and reusable TLS scratch in `plan_card_order`
/// and `late_blocked`, skipping `CARD_WORK` lock, `owners` Arc clones, and
/// `items`/`gpu_writes` heap allocations when no step overlaps `line.written`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn plan_card_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_PLAN_CARD_FAST", "VICTORY_PLAN_CARD_FAST")
}

/// XOR-folded `read_lately` indexing, single `rest()` check, release-dead
/// `Named::seen` skip, cached `Named::wrote_resource` avoiding repeat
/// `deferred.wrote` locks in `HostList::uses`, and `named.reserve()` +
/// consecutive-texture skip in `HostList::stated_batch*`.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn host_uses_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_HOST_USES_FAST", "VICTORY_HOST_USES_FAST")
}

/// 2-way set-associative `held_lately` (64 sets x 2 ways in the same cache line)
/// in `HostList::hold_copy` / `held_lately_hit` plus `CLEAR_HELD_LATELY` dirty
/// bit skipping `held_lately` zeroing in `HostList::clear` when unused.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn hold_copy_2way() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_HOLD_COPY_2WAY", "VICTORY_HOLD_COPY_2WAY")
}

/// Box `Flight` inside `Late::Run`, compute `landable` directly over `&[Late]`
/// with reusable `relay_worker`/`lander` vectors, and skip spurious
/// `LINE_MOVED.notify_one()` wakeups of `late_helper` when `line.poke` is false.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn late_box_flight() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_LATE_BOX_FLIGHT", "VICTORY_LATE_BOX_FLIGHT")
}

/// Inline enum payload in `ReleaseEntry` eliminating `Box<dyn Any + Send>` heap
/// alloc/free per `retire_com_batch` / `retire_com_one` call.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn retire_com_no_box() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(
        &ON,
        "XIAOHU_RETIRE_COM_NO_BOX",
        "VICTORY_RETIRE_COM_NO_BOX",
    )
}

/// `XIAOHU_FEED_RECORD_AHEAD` (alias `VICTORY_FEED_RECORD_AHEAD`, default
/// OFF): the fed graphics heap's copies of a submission are taken and recorded
/// into a closed copy list on a helper thread while the submitting thread
/// prepares the lists; the submitting thread sends that list where it sent
/// the copies before (`Host::small_and_heap_send`), in the same queue order.
pub(crate) fn feed_record_ahead() -> bool {
    #[cfg(test)]
    if let Some(v) = FEED_RECORD_AHEAD_TEST_OVERRIDE.with(|c| c.get()) {
        return v;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_FEED_RECORD_AHEAD",
        "VICTORY_FEED_RECORD_AHEAD",
        "fed heap copies recorded ahead on a helper thread",
    )
}

#[cfg(test)]
thread_local! {
    static FEED_RECORD_AHEAD_TEST_OVERRIDE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn set_feed_record_ahead_for_test(v: Option<bool>) {
    FEED_RECORD_AHEAD_TEST_OVERRIDE.with(|c| c.set(v));
}

/// Reusable TLS packed-key sort and pre-sorted multi-run emission
/// (`Runs::SortedMulti`) in `copy_send_refs` / `copy_runs_clusters`, removing
/// `places`/`order` heap allocations and the second sort on overlapping runs.
/// Pure waste removal with identical GPU output; default ON.
#[inline]
pub(crate) fn copy_runs_fast() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_default_on_bool(&ON, "XIAOHU_COPY_RUNS_FAST", "VICTORY_COPY_RUNS_FAST")
}

/// Finish loaded texture creation on its placement thread before publishing the handle.
pub(crate) fn loaded_tex_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_LOADED_TEX_AHEAD", "prepare loaded textures at placement")
}

/// Whether loaded textures are made on the allocation workers
/// (`crate::alloc_bg`) before the submission that shows them: with
/// `XIAOHU_ALLOC_OFF_FRAME`, and without it (cards under 10 GB) if
/// `XIAOHU_LOADED_TEX_BG` (alias `VICTORY_LOADED_TEX_BG`, default OFF) asks for
/// this part alone. It holds no memory ahead: the next submission would make
/// the same textures.
pub(crate) fn loaded_tex_bg() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    alloc_off_frame()
        || env_bool_default_off_with_alias(
            &ON,
            "XIAOHU_LOADED_TEX_BG",
            "VICTORY_LOADED_TEX_BG",
            "make loaded textures on the allocation workers on every card",
        )
}

/// `XIAOHU_BG_TEX_RETRY` (alias `VICTORY_BG_TEX_RETRY`, default ON, `0` turns
/// it off): a texture an allocation worker found no card memory for is tried
/// once more by the thread that needs it (`crate::texevents`' `Tries`). Off: it
/// stays missing until the title loads it again.
pub(crate) fn bg_tex_retry() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_BG_TEX_RETRY",
        "VICTORY_BG_TEX_RETRY",
        "try a texture a worker found no card memory for once more when it is needed",
    )
}

/// `XIAOHU_MIP_TEX_WAIT` (alias `VICTORY_MIP_TEX_WAIT`, default OFF until it has
/// been run): the storage reader that lands a streamed texture's last bytes asks
/// a full card again for up to 315 ms (`crate::texevents`' `make_at_landing`).
/// Off: one refusal, and the texture stays as coarse as it was.
pub(crate) fn mip_tex_wait() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_core::switch::asked_either("XIAOHU_MIP_TEX_WAIT", "VICTORY_MIP_TEX_WAIT").unwrap_or(false);
        tracing::info!(on, "perf: ask a full card again for a streamed texture while its bytes are held (XIAOHU_MIP_TEX_WAIT)");
        on
    })
}

/// `XIAOHU_TEX_SKIP_IDLE` (alias `VICTORY_TEX_SKIP_IDLE`, default OFF
/// until its run): a submission makes no texture, and moves none, for an upload
/// whose bytes are gone (`crate::texevents`' `nothing_to_send`).
#[inline]
pub(crate) fn tex_skip_idle() -> bool {
    #[cfg(test)]
    if test_switch::asked("XIAOHU_TEX_SKIP_IDLE") {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_TEX_SKIP_IDLE",
        "VICTORY_TEX_SKIP_IDLE",
        "a streamed texture given up before its bytes went up is not made on the card any more",
    )
}

/// `XIAOHU_TITLE_DEPTH_KEYS` (alias `VICTORY_TITLE_DEPTH_KEYS`, default ON,
/// `0` turns it off): where 16-bit depth is made 32 bits wide
/// (`crate::resource::depth16_as_32`), a pipeline's key names the title's own
/// format, as the shipped lists do. Asked nowhere else.
pub(crate) fn title_depth_keys() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_TITLE_DEPTH_KEYS",
        "VICTORY_TITLE_DEPTH_KEYS",
        "pipelines with 16-bit depth keep the key the shipped lists name them by",
    )
}

/// `XIAOHU_PREPARE_SAME_NAMES` (alias `VICTORY_PREPARE_SAME_NAMES`, default
/// ON, `0` turns it off): the preparation looks for a pipeline on disk under the
/// very name the creation gives it (`crate::pipeline`'s `preload_meta`).
pub(crate) fn prepare_same_names() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_alias(
        &ON,
        "XIAOHU_PREPARE_SAME_NAMES",
        "VICTORY_PREPARE_SAME_NAMES",
        "the preparation names pipelines as the game does",
    )
}

/// `XIAOHU_MIP_MAKE_APART` (alias `VICTORY_MIP_MAKE_APART`, default OFF
/// until its run): a texture a streamed level set still lacks when its last
/// read is in is made with the mip handles' lock let go (`crate::mips`'
/// `settle`).
#[inline]
pub(crate) fn mip_make_apart() -> bool {
    #[cfg(test)]
    if test_switch::asked("XIAOHU_MIP_MAKE_APART") {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_MIP_MAKE_APART",
        "VICTORY_MIP_MAKE_APART",
        "a streamed texture is made with the streaming lock let go",
    )
}

/// `XIAOHU_WINDOW_MAKE_APART` (alias `VICTORY_WINDOW_MAKE_APART`, default OFF
/// until its run): the copy of a window of title memory outside buffers is
/// made with the table of windows let go (`crate::shadow`'s `loose`).
#[inline]
pub(crate) fn window_make_apart() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_WINDOW_MAKE_APART",
        "VICTORY_WINDOW_MAKE_APART",
        "the copy of a window of game memory is made with the table of windows let go",
    )
}

/// `XIAOHU_WRITE_PIN` (alias `VICTORY_WRITE_PIN`, default OFF
/// until its run): title memory a file read or a storage read is writing is not made
/// read-only until the bytes are in (`crate::watch`'s `write_begins`).
pub(crate) fn write_pin() -> bool {
    #[cfg(test)]
    if test_switch::asked("XIAOHU_WRITE_PIN") {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_WRITE_PIN",
        "VICTORY_WRITE_PIN",
        "memory a read is writing is not guarded again until its bytes are in",
    )
}

/// `XIAOHU_SLOT_FREE_APART` (alias `VICTORY_SLOT_FREE_APART`, default OFF
/// until its run): the title's free of a view slot is one step to the threads
/// that make host slots (`crate::descriptor::view_slot_freeing`).
#[inline]
pub(crate) fn slot_free_apart() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_SLOT_FREE_APART",
        "VICTORY_SLOT_FREE_APART",
        "a freed view slot keeps what it showed whatever is made of it at that moment",
    )
}

/// `XIAOHU_RT_DROP_STALE` (alias `VICTORY_RT_DROP_STALE`, default OFF
/// until its run): the ray tracing structures of a world that has ended go once
/// no top level has been built for some frames (`crate::rt::stale_tick`). Off:
/// they stay on the card until the next world builds its first.
pub(crate) fn rt_drop_stale() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_RT_DROP_STALE",
        "VICTORY_RT_DROP_STALE",
        "the ray tracing structures of a world that has ended leave the card before the next world's come",
    )
}

/// Have the texture of a streamed level set made on the allocation workers
/// while its reads are under way (`XIAOHU_TEX_AHEAD_EARLY`, alias
/// `VICTORY_TEX_AHEAD_EARLY`, default OFF), so that the storage thread that
/// lands the last read finds it made and says the read done sooner.
pub(crate) fn tex_ahead_early() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_TEX_AHEAD_EARLY",
        "VICTORY_TEX_AHEAD_EARLY",
        "make a streamed level set's texture while its reads are under way",
    )
}

/// Minimum reported DXGI dedicated VRAM in MiB (`9 GiB`) for enabling
/// `XIAOHU_ALLOC_OFF_FRAME` automatically.
///
/// Covers 10 GB+ cards (10 / 11 / 12 / 16 / 24 GB; e.g. ~10,067 MiB on 10 GB
/// cards, ~12,010–12,288 MiB on 12 GB cards) while keeping <= 8 GB cards
/// (at most `8,192 MiB`, where 192–288 MiB of held-ahead card spares is unsafe
/// unmeasured alongside ray tracing and frame generation) and unknown/UMA
/// adapters OFF by default. 8 GB cards can opt in explicitly with `=1`.
pub const ALLOC_OFF_FRAME_MIN_VRAM_MB: u64 = 9_216;

/// Reason the effective `XIAOHU_ALLOC_OFF_FRAME` setting was chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllocOffFrameReason {
    /// Explicitly forced on via `XIAOHU_ALLOC_OFF_FRAME` / `VICTORY_ALLOC_OFF_FRAME`.
    ForcedOn,
    /// Explicitly forced off via `XIAOHU_ALLOC_OFF_FRAME` / `VICTORY_ALLOC_OFF_FRAME`.
    ForcedOff,
    /// Automatically enabled because the host card has >= 10 GB dedicated VRAM.
    AutoVramAtLeast10Gb,
    /// Automatically kept off because the host card has < 10 GB (<= 8 GB) dedicated VRAM.
    AutoVramUnder10Gb,
    /// Automatically kept off because the host card's dedicated VRAM size is unknown.
    AutoVramUnknown,
}

impl AllocOffFrameReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ForcedOn => "forced on",
            Self::ForcedOff => "forced off",
            Self::AutoVramAtLeast10Gb => "auto on (>= 10 GB dedicated VRAM)",
            Self::AutoVramUnder10Gb => "auto off (< 10 GB dedicated VRAM)",
            Self::AutoVramUnknown => "auto off (dedicated VRAM unknown)",
        }
    }
}

/// Pure decision table for `XIAOHU_ALLOC_OFF_FRAME`:
/// - `Some(false)` (`=0`/`off`/`false`/`no`) turns off-frame allocation off everywhere.
/// - `Some(true)` (`=1`/`on`/`true`/`yes`) forces off-frame allocation on everywhere.
/// - `None` (unset / blank / `auto` / unknown) enables off-frame allocation on
///   cards with >= 10 GB dedicated VRAM (`>= ALLOC_OFF_FRAME_MIN_VRAM_MB`,
///   `9,216 MiB`, respecting `XIAOHU_SIMULATE_VRAM_MB`) and keeps it off below
///   10 GB (`<= 8 GB`) or when dedicated VRAM is unknown.
pub const fn decide_alloc_off_frame(
    env_override: Option<bool>,
    dedicated_vram_mb: Option<u64>,
) -> (bool, AllocOffFrameReason) {
    match env_override {
        Some(true) => (true, AllocOffFrameReason::ForcedOn),
        Some(false) => (false, AllocOffFrameReason::ForcedOff),
        None => match dedicated_vram_mb {
            Some(mb) if mb >= ALLOC_OFF_FRAME_MIN_VRAM_MB => {
                (true, AllocOffFrameReason::AutoVramAtLeast10Gb)
            }
            Some(mb) if mb > 0 => (false, AllocOffFrameReason::AutoVramUnder10Gb),
            _ => (false, AllocOffFrameReason::AutoVramUnknown),
        },
    }
}

/// Parses `XIAOHU_ALLOC_OFF_FRAME` (or alias `VICTORY_ALLOC_OFF_FRAME`).
///
/// A non-empty primary value wins over the alias. Recognises
/// `1`/`true`/`on`/`yes` (`Some(true)`), `0`/`false`/`off`/`no` (`Some(false)`),
/// and `auto` (`None`, without warning). Unset, blank, or unrecognised values
/// return `None` (with the shared warning on unrecognised words) so
/// the automatic VRAM threshold applies.
fn parse_alloc_off_frame_override(
    primary: Option<&std::ffi::OsStr>,
    alias: Option<&std::ffi::OsStr>,
) -> Option<bool> {
    let non_empty = |v: &&std::ffi::OsStr| v.to_str().is_none_or(|s| !s.trim().is_empty());
    let (name, value) = if let Some(v) = primary.filter(non_empty) {
        ("XIAOHU_ALLOC_OFF_FRAME", v)
    } else if let Some(v) = alias.filter(non_empty) {
        ("VICTORY_ALLOC_OFF_FRAME", v)
    } else {
        return None;
    };
    asked_or_auto(name, value)
}

fn read_alloc_off_frame_override() -> Option<bool> {
    parse_alloc_off_frame_override(
        std::env::var_os("XIAOHU_ALLOC_OFF_FRAME").as_deref(),
        std::env::var_os("VICTORY_ALLOC_OFF_FRAME").as_deref(),
    )
}

static ALLOC_OFF_FRAME_OVERRIDE: OnceLock<Option<bool>> = OnceLock::new();
static ALLOC_OFF_FRAME: OnceLock<bool> = OnceLock::new();

/// Read and latch `XIAOHU_ALLOC_OFF_FRAME` (alias `VICTORY_ALLOC_OFF_FRAME`) on
/// the startup thread so worker threads never touch the process environment.
///
/// The final effective decision (and its once-only info log with the card size)
/// is latched in [`resolve_alloc_off_frame`] once the D3D12 host adapter is
/// created.
pub fn init_alloc_off_frame() {
    let _ = ALLOC_OFF_FRAME_OVERRIDE.get_or_init(read_alloc_off_frame_override);
}

/// Latch and log (once, with the card's dedicated VRAM size) the effective
/// `XIAOHU_ALLOC_OFF_FRAME` decision for this run.
///
/// Default `auto`: ON for cards with >= 10 GB dedicated VRAM (`>= 9,216 MiB`
/// reported by DXGI, honouring `XIAOHU_SIMULATE_VRAM_MB`), OFF below 10 GB
/// (`<= 8 GB`) or unknown VRAM; `=0` turns it off everywhere, `=1` forces it on
/// everywhere (8 GB cards can try `=1`).
pub fn resolve_alloc_off_frame(dedicated_vram_mb: Option<u64>) -> bool {
    *ALLOC_OFF_FRAME.get_or_init(|| {
        let env_override =
            *ALLOC_OFF_FRAME_OVERRIDE.get_or_init(read_alloc_off_frame_override);
        let (on, reason) = decide_alloc_off_frame(env_override, dedicated_vram_mb);
        tracing::info!(
            on,
            reason = reason.as_str(),
            card_vram_mb = dedicated_vram_mb.unwrap_or(0),
            min_vram_mb = ALLOC_OFF_FRAME_MIN_VRAM_MB,
            "perf: off-frame background allocation (XIAOHU_ALLOC_OFF_FRAME)"
        );
        on
    })
}

/// Move pool heap growth, loaded texture placement, and uploaded buffer-object
/// creation onto background allocation workers ahead of the frame path
/// (`XIAOHU_ALLOC_OFF_FRAME`, default `auto`: ON for >= 10 GB dedicated VRAM,
/// OFF below).
#[inline]
pub fn alloc_off_frame() -> bool {
    if let Some(&on) = ALLOC_OFF_FRAME.get() {
        return on;
    }
    ALLOC_OFF_FRAME_OVERRIDE
        .get()
        .copied()
        .flatten()
        .unwrap_or(false)
}

/// Pool committed buffer allocations (`Host::shared_buffer`, `Host::card_mapped_buffer_as`,
/// `Host::uav_buffer`, `shadow::card_for`, and recording-thread copy bounces) in
/// background-refilled D3D12 heaps (`XIAOHU_BUF_COMMIT_POOL`, default off).
pub fn buf_commit_pool() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(
        &ON,
        "XIAOHU_BUF_COMMIT_POOL",
        "pool committed buffer allocations off the frame path",
    )
}

/// Allocate the private streaming read buffer before locking the shared mip registry
/// (`XIAOHU_MIP_READ_ALLOC_AHEAD`, default on; `0` turns it off).
pub(crate) fn mip_read_alloc_ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool(&ON, "XIAOHU_MIP_READ_ALLOC_AHEAD", "allocate streaming read buffers before locking")
}

/// Reads and logs the first-use warm-up switches once at startup.
pub(crate) fn log_warm_switches() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        loaded_tex_ahead();
        init_alloc_off_frame();
        loaded_tex_bg();
        tex_ahead_early();
        bg_tex_retry();
        mip_tex_wait();
        buf_commit_pool();
        mip_read_alloc_ahead();
        tracing::info!(enabled = trim_budget_on_demand(), "XIAOHU_TRIM_BUDGET_ON_DEMAND");
        tracing::info!(enabled = kept_trim_bound(), "XIAOHU_KEPT_TRIM_BOUND");
        tracing::info!(enabled = pressure_step_time(), "XIAOHU_PRESSURE_STEP_TIME");
        tracing::info!(enabled = pressure_new_spell(), "XIAOHU_PRESSURE_NEW_SPELL");
        tracing::info!(enabled = upload_heap_ahead(), "XIAOHU_UPLOAD_HEAP_AHEAD");
        tracing::info!(enabled = entry_ahead(), "XIAOHU_ENTRY_AHEAD");
        tracing::info!(level = crate::ceiling::level(), "XIAOHU_LOCK_CEILING");
        tracing::info!(enabled = entry_binds(), "XIAOHU_ENTRY_BINDS");
        tracing::info!(enabled = entry_binds_compute(), "XIAOHU_ENTRY_BINDS_COMPUTE");
        tracing::info!(enabled = upload_heap_stock(), "XIAOHU_UPLOAD_HEAP_STOCK");
        tracing::info!(enabled = upload_stock_early(), "XIAOHU_UPLOAD_STOCK_EARLY");
        tracing::info!(enabled = heap_parts_uploads(), of = ?heap_parts_asked(), "XIAOHU_HEAP_PARTS");
        tracing::info!(enabled = staging_keep(), "XIAOHU_STAGING_KEEP");
        tracing::info!(enabled = recorder_fast(), "XIAOHU_RECORDER_FAST");
        recorder_fast_check();
        tracing::info!(enabled = copy_pre_send(), "XIAOHU_COPY_PRE_SEND");
        tracing::info!(enabled = fed_mapped(), "XIAOHU_FED_MAPPED");
        tracing::info!(
            "warm switches: XIAOHU_MESH_WARM={} XIAOHU_MESH_WARM_HOLD={} XIAOHU_TEX_AHEAD={}",
            if mesh_warm() { "on" } else { "off" },
            if mesh_warm_hold() { "on" } else { "off" },
            if tex_ahead() { "on" } else { "off" },
        );
    });
}

/// Reads and logs all 13 CPU fast-path switches and their sources once at startup in one line.
pub fn log_cpu_fast_switches() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let report = cpu_fast_report();
        tracing::info!("{}", format_cpu_fast_start_line(&report));
    });
}

#[cfg(test)]
mod tests {
    use super::{
        CpuFastMode, CpuFastReport, CpuFastSwitch, CpuSwitchSource, OptMode, SwitchMode,
        default_on_bool, flag_on, flag_on_default_off, format_cpu_fast_in_effect,
        format_cpu_fast_start_line, parse_cpu_fast_master, parse_default_off_bool, parse_opt_mode,
        parse_opt_mode_with_master, parse_switch_mode, parse_switch_mode_with_master,
    };
    use std::ffi::OsStr;

    fn sample_report(master_on: bool) -> CpuFastReport {
        const NAMES: [(&str, &str); 13] = [
            ("XIAOHU_HEAP_PASS_INC_WATCH", "VICTORY_HEAP_PASS_INC_WATCH"),
            ("XIAOHU_HEAP_PASS_MIN_PAR", "VICTORY_HEAP_PASS_MIN_PAR"),
            ("XIAOHU_SKIP_FRESH_STATE_CLEAR", "VICTORY_SKIP_FRESH_STATE_CLEAR"),
            ("XIAOHU_RETIRE_COM_BATCH", "VICTORY_RETIRE_COM_BATCH"),
            ("XIAOHU_BIND_TABLE_PLAN", "VICTORY_BIND_TABLE_PLAN"),
            ("XIAOHU_BIND_REBUILD_FAST", "VICTORY_BIND_REBUILD_FAST"),
            ("XIAOHU_BIND_SETUP_FAST", "VICTORY_BIND_SETUP_FAST"),
            ("XIAOHU_BIND_STAGE_SKIP", "VICTORY_BIND_STAGE_SKIP"),
            ("XIAOHU_FAST_INDIRECT", "VICTORY_FAST_INDIRECT"),
            ("XIAOHU_FAST_PLACED_VIEW", "VICTORY_FAST_PLACED_VIEW"),
            ("XIAOHU_FAST_VIEW_COPY", "VICTORY_FAST_VIEW_COPY"),
            ("XIAOHU_FAST_REFRESH", "VICTORY_FAST_REFRESH"),
            ("XIAOHU_FAST_BARRIERS", "VICTORY_FAST_BARRIERS"),
        ];
        let (mode, source) = if master_on {
            (CpuFastMode::On, CpuSwitchSource::Default)
        } else {
            (CpuFastMode::Off, CpuSwitchSource::MasterOff)
        };
        CpuFastReport {
            master_on,
            switches: NAMES.map(|(name, alias)| CpuFastSwitch {
                name,
                alias,
                mode,
                source,
            }),
        }
    }

    #[test]
    fn opt_mode_defaults_on_and_parses_off_on_and_verify() {
        assert_eq!(parse_opt_mode(None, None), OptMode::On);
        assert_eq!(parse_opt_mode(Some(OsStr::new("")), None), OptMode::On);
        assert_eq!(parse_opt_mode(Some(OsStr::new("  ")), None), OptMode::On);
        assert_eq!(parse_opt_mode(Some(OsStr::new("unknown")), None), OptMode::On);
        for v in ["0", " 0 ", "off", "OFF", "false", "no", "no\r\n"] {
            assert_eq!(parse_opt_mode(Some(OsStr::new(v)), None), OptMode::Off, "{v:?}");
        }
        for v in ["1", " 1 ", "on", "ON", "true", "yes\r\n"] {
            assert_eq!(parse_opt_mode(Some(OsStr::new(v)), None), OptMode::On, "{v:?}");
        }
        for v in ["verify", "VERIFY", " Verify\t"] {
            assert_eq!(parse_opt_mode(Some(OsStr::new(v)), None), OptMode::Verify, "{v:?}");
        }
    }

    #[test]
    fn unset_or_other_values_leave_the_optimization_on() {
        assert!(flag_on("X", None));
        for v in ["1", "on", "TRUE", "yes", "", "  ", "\"\"", "perhaps"] {
            assert!(flag_on("X", Some(OsStr::new(v))), "{v:?} should leave the flag on");
        }
    }

    #[test]
    fn every_off_word_turns_it_off_even_with_spaces_and_quotes() {
        for v in [
            "0", "off", "OFF", "Off", "0 ", " 0", "off ", "\t0\r\n", "false", "FALSE", "False ", "no", " NO ",
            "\"0\"", "\"false\"",
        ] {
            assert!(
                !flag_on("X", Some(OsStr::new(v))),
                "{v:?} should turn the flag off"
            );
        }
    }

    #[test]
    fn record_priority_is_opt_in() {
        use super::record_priority_mode;
        for (v, mode) in [
            (None, 0),
            (Some(""), 0),
            (Some("0"), 0),
            (Some("off"), 0),
            (Some("yes"), 0),
            (Some("1"), 1),
            (Some(" on "), 1),
            (Some("ON"), 1),
            (Some("ab"), 2),
            (Some("AB\r\n"), 2),
        ] {
            assert_eq!(record_priority_mode(v.map(std::ffi::OsStr::new)), mode, "{v:?}");
        }
    }

    #[test]
    fn record_priority_says_what_each_mode_does() {
        use super::{record_priority_mode, record_priority_text};
        let text = |v: &str| record_priority_text(record_priority_mode(Some(OsStr::new(v))));
        // Off: the threads keep the title's priority, so no line claims one.
        for v in ["0", "off", ""] {
            assert_eq!(text(v), None, "{v:?} sets no priority and says none");
        }
        assert_eq!(record_priority_text(0), None);
        let on = text("on").expect("mode 1 says what it sets");
        assert!(on.contains("HIGHEST"), "mode 1 names the priority: {on:?}");
        let ab = text("ab").expect("mode 2 says what it does");
        assert!(ab.contains("every frame-rate line"), "mode 2 says it switches: {ab:?}");
        assert_ne!(on, ab, "the two modes say different things");
    }

    #[test]
    fn opt_in_alias_never_overrides_a_present_primary() {
        // Child processes isolate these environment changes from parallel tests.
        const CHILD: &str = "XIAOHU_TEST_OPT_IN_ALIAS_CHILD";
        const X: &str = "XIAOHU_TEST_OPT_IN_ALIAS";
        const V: &str = "VICTORY_TEST_OPT_IN_ALIAS";
        if let Some(expected) = std::env::var_os(CHILD) {
            assert_eq!(super::opt_in_with_alias(X, V), expected == "1");
            return;
        }
        for (primary, alias, expected) in [
            (None, None, "0"), (Some("flase"), Some("1"), "0"),
            (Some("0"), Some("1"), "0"), (Some("1"), None, "1"),
            (None, Some(" YES "), "1"),
        ] {
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", "perf_flags::tests::opt_in_alias_never_overrides_a_present_primary"])
                .env_remove(X).env_remove(V).env(CHILD, expected);
            if let Some(value) = primary { cmd.env(X, value); }
            if let Some(value) = alias { cmd.env(V, value); }
            assert!(cmd.status().unwrap().success());
        }
    }

    #[test]
    fn default_off_flags_require_explicit_enable() {
        assert!(!flag_on_default_off(None));
        for v in ["", "0", "off", "false", "no", "private-fixture"] {
            assert!(!flag_on_default_off(Some(OsStr::new(v))));
        }
        for v in ["1", " 1 ", "on", "ON", "true", "yes\r\n", "\"1\""] {
            assert!(flag_on_default_off(Some(OsStr::new(v))));
        }
    }

    #[test]
    fn opt_mode_defaults_on_and_accepts_alias_and_verify() {
        assert_eq!(parse_opt_mode(None, None), OptMode::On);
        assert_eq!(parse_opt_mode(Some(OsStr::new("0")), Some(OsStr::new("1"))), OptMode::Off);
        assert_eq!(parse_opt_mode(Some(OsStr::new("1")), Some(OsStr::new("0"))), OptMode::On);
        assert_eq!(parse_opt_mode(None, Some(OsStr::new("0"))), OptMode::Off);
        assert_eq!(parse_opt_mode(Some(OsStr::new("")), Some(OsStr::new("0"))), OptMode::Off);
        assert_eq!(parse_opt_mode(None, Some(OsStr::new("1"))), OptMode::On);
        assert_eq!(parse_opt_mode(Some(OsStr::new("verify")), None), OptMode::Verify);
        assert_eq!(parse_opt_mode(None, Some(OsStr::new(" VERIFY "))), OptMode::Verify);
        assert_eq!(parse_opt_mode(Some(OsStr::new("on")), None), OptMode::On);
    }

    #[test]
    fn switch_mode_defaults_on_and_parses_off_on_verify_and_alias() {
        assert_eq!(parse_switch_mode(None, None), (SwitchMode::On, None));
        assert_eq!(parse_switch_mode(Some(""), Some("")), (SwitchMode::On, None));
        assert_eq!(parse_switch_mode(Some("0"), None), (SwitchMode::Off, None));
        assert_eq!(parse_switch_mode(Some(" off "), None), (SwitchMode::Off, None));
        assert_eq!(parse_switch_mode(Some("false"), None), (SwitchMode::Off, None));
        assert_eq!(parse_switch_mode(Some("no"), None), (SwitchMode::Off, None));
        assert_eq!(parse_switch_mode(Some("1"), None), (SwitchMode::On, None));
        assert_eq!(parse_switch_mode(Some(" ON "), None), (SwitchMode::On, None));
        assert_eq!(parse_switch_mode(Some("verify"), None), (SwitchMode::Verify, None));
        assert_eq!(parse_switch_mode(Some(" VERIFY "), None), (SwitchMode::Verify, None));
        assert_eq!(parse_switch_mode(None, Some("0")), (SwitchMode::Off, None));
        assert_eq!(parse_switch_mode(None, Some("1")), (SwitchMode::On, None));
        assert_eq!(parse_switch_mode(None, Some("verify")), (SwitchMode::Verify, None));
        assert_eq!(parse_switch_mode(Some("0"), Some("1")), (SwitchMode::Off, None));
        assert_eq!(parse_switch_mode(Some("1"), Some("0")), (SwitchMode::On, None));
        assert_eq!(parse_switch_mode(Some("verify"), Some("0")), (SwitchMode::Verify, None));
        assert_eq!(parse_switch_mode(Some("bogus"), None), (SwitchMode::On, Some("bogus")));
    }

    #[test]
    fn cpu_fast_master_defaults_on_and_parses_alias() {
        assert_eq!(parse_cpu_fast_master(None, None), (true, None));
        assert_eq!(parse_cpu_fast_master(Some(""), Some("")), (true, None));
        for v in ["0", " 0 ", "off", "OFF", "false", "no"] {
            assert_eq!(parse_cpu_fast_master(Some(v), None), (false, None), "{v:?}");
            assert_eq!(parse_cpu_fast_master(None, Some(v)), (false, None), "alias {v:?}");
        }
        for v in ["1", " 1 ", "on", "ON", "true", "yes"] {
            assert_eq!(parse_cpu_fast_master(Some(v), None), (true, None), "{v:?}");
            assert_eq!(parse_cpu_fast_master(None, Some(v)), (true, None), "alias {v:?}");
        }
        // Primary overrides alias.
        assert_eq!(parse_cpu_fast_master(Some("0"), Some("1")), (false, None));
        assert_eq!(parse_cpu_fast_master(Some("1"), Some("0")), (true, None));
        assert_eq!(parse_cpu_fast_master(Some(""), Some("0")), (false, None));
        // Unrecognized falls back to default ON and reports the raw token.
        assert_eq!(parse_cpu_fast_master(Some("bogus"), None), (true, Some("bogus")));
    }

    #[test]
    fn quoted_verify_overrides_either_master_setting() {
        let word = " \" VeRiFy \" ";
        for master in [false, true] {
            for (primary, alias) in [(Some(word), Some("0")), (None, Some(word))] {
                assert_eq!(
                    parse_opt_mode_with_master(primary.map(OsStr::new), alias.map(OsStr::new), master),
                    (OptMode::Verify, CpuSwitchSource::Switch, None)
                );
                assert_eq!(
                    parse_switch_mode_with_master(primary, alias, master),
                    (SwitchMode::Verify, CpuSwitchSource::Switch, None)
                );
            }
        }
    }

    #[test]
    fn master_off_disables_unset_switches_while_individual_switches_always_win() {
        // OptMode parser
        assert_eq!(
            parse_opt_mode_with_master(None, None, true),
            (OptMode::On, CpuSwitchSource::Default, None)
        );
        assert_eq!(
            parse_opt_mode_with_master(None, None, false),
            (OptMode::Off, CpuSwitchSource::MasterOff, None)
        );
        assert_eq!(
            parse_opt_mode_with_master(Some(OsStr::new("")), None, false),
            (OptMode::Off, CpuSwitchSource::MasterOff, None)
        );
        assert_eq!(
            parse_opt_mode_with_master(Some(OsStr::new("1")), None, false),
            (OptMode::On, CpuSwitchSource::Switch, None)
        );
        assert_eq!(
            parse_opt_mode_with_master(None, Some(OsStr::new("on")), false),
            (OptMode::On, CpuSwitchSource::Switch, None)
        );
        assert_eq!(
            parse_opt_mode_with_master(Some(OsStr::new("verify")), None, false),
            (OptMode::Verify, CpuSwitchSource::Switch, None)
        );
        assert_eq!(
            parse_opt_mode_with_master(Some(OsStr::new("0")), None, false),
            (OptMode::Off, CpuSwitchSource::Switch, None)
        );
        assert_eq!(
            parse_opt_mode_with_master(Some(OsStr::new("bogus")), None, false),
            (OptMode::Off, CpuSwitchSource::MasterOff, Some("bogus"))
        );

        // SwitchMode parser
        assert_eq!(
            parse_switch_mode_with_master(None, None, true),
            (SwitchMode::On, CpuSwitchSource::Default, None)
        );
        assert_eq!(
            parse_switch_mode_with_master(None, None, false),
            (SwitchMode::Off, CpuSwitchSource::MasterOff, None)
        );
        assert_eq!(
            parse_switch_mode_with_master(Some("  "), None, false),
            (SwitchMode::Off, CpuSwitchSource::MasterOff, None)
        );
        assert_eq!(
            parse_switch_mode_with_master(Some("1"), None, false),
            (SwitchMode::On, CpuSwitchSource::Switch, None)
        );
        assert_eq!(
            parse_switch_mode_with_master(None, Some("on"), false),
            (SwitchMode::On, CpuSwitchSource::Switch, None)
        );
        assert_eq!(
            parse_switch_mode_with_master(Some("verify"), None, false),
            (SwitchMode::Verify, CpuSwitchSource::Switch, None)
        );
        assert_eq!(
            parse_switch_mode_with_master(Some("0"), None, false),
            (SwitchMode::Off, CpuSwitchSource::Switch, None)
        );
        assert_eq!(
            parse_switch_mode_with_master(Some("bogus"), None, false),
            (SwitchMode::Off, CpuSwitchSource::MasterOff, Some("bogus"))
        );
    }

    #[test]
    fn cpu_fast_start_log_and_in_effect_formatting() {
        let def = sample_report(true);
        let start = format_cpu_fast_start_line(&def);
        assert!(!start.contains('\n'));
        assert!(start.starts_with("cpu fast switches (master=on): "));
        assert!(start.contains("XIAOHU_HEAP_PASS_INC_WATCH=on (default)"));
        assert!(start.contains("XIAOHU_FAST_BARRIERS=on (default)"));
        assert_eq!(format_cpu_fast_in_effect(&def), "on (default)");

        let mut with_exc = sample_report(true);
        with_exc.switches[12].mode = CpuFastMode::Off;
        with_exc.switches[12].source = CpuSwitchSource::Switch;
        with_exc.switches[8].mode = CpuFastMode::Verify;
        with_exc.switches[8].source = CpuSwitchSource::Switch;
        assert_eq!(
            format_cpu_fast_in_effect(&with_exc),
            "on (default); exceptions: XIAOHU_FAST_INDIRECT=verify (switch), XIAOHU_FAST_BARRIERS=off (switch)"
        );

        let master_off = sample_report(false);
        let start_off = format_cpu_fast_start_line(&master_off);
        assert!(start_off.starts_with("cpu fast switches (master=off): "));
        assert!(start_off.contains("XIAOHU_FAST_BARRIERS=off (master off)"));
        assert_eq!(format_cpu_fast_in_effect(&master_off), "off (master off)");

        let mut master_off_exc = sample_report(false);
        master_off_exc.switches[12].mode = CpuFastMode::On;
        master_off_exc.switches[12].source = CpuSwitchSource::Switch;
        assert_eq!(
            format_cpu_fast_in_effect(&master_off_exc),
            "off (master off); exceptions: XIAOHU_FAST_BARRIERS=on (switch)"
        );
        assert!(format_cpu_fast_start_line(&master_off_exc).contains("XIAOHU_FAST_BARRIERS=on (switch)"));

        let mut all_verify = sample_report(true);
        for sw in &mut all_verify.switches {
            sw.mode = CpuFastMode::Verify;
            sw.source = CpuSwitchSource::Switch;
        }
        assert_eq!(format_cpu_fast_in_effect(&all_verify), "verify (all 13 by switch)");

        let mut all_off = sample_report(true);
        for sw in &mut all_off.switches {
            sw.mode = CpuFastMode::Off;
            sw.source = CpuSwitchSource::Switch;
        }
        assert_eq!(format_cpu_fast_in_effect(&all_off), "off (all 13 by switch)");
    }

    #[test]
    fn recorder_fast_check_parses_how_many() {
        for off in [None, Some(""), Some("0"), Some("off"), Some("no"), Some("-4"), Some("often")] {
            assert_eq!(super::parse_recorder_fast_check(off), 0, "{off:?}");
        }
        for on in ["1", " on ", "TRUE", "yes"] {
            assert_eq!(super::parse_recorder_fast_check(Some(on)), 61, "{on:?}");
        }
        assert_eq!(super::parse_recorder_fast_check(Some("7")), 7);
        assert_eq!(super::recorder_fast_check(), 0);
    }

    #[test]
    fn default_off_bool_parses_values_and_alias_precedence() {
        assert_eq!(parse_default_off_bool(None, None), (false, None));
        assert_eq!(parse_default_off_bool(Some(""), Some("")), (false, None));
        assert_eq!(parse_default_off_bool(Some("0"), None), (false, None));
        assert_eq!(parse_default_off_bool(Some(" off "), None), (false, None));
        assert_eq!(parse_default_off_bool(Some("false"), None), (false, None));
        assert_eq!(parse_default_off_bool(Some("no"), None), (false, None));
        assert_eq!(parse_default_off_bool(Some("1"), None), (true, None));
        assert_eq!(parse_default_off_bool(Some(" ON "), None), (true, None));
        assert_eq!(parse_default_off_bool(Some("true"), None), (true, None));
        assert_eq!(parse_default_off_bool(Some("yes"), None), (true, None));
        assert_eq!(parse_default_off_bool(None, Some("1")), (true, None));
        assert_eq!(parse_default_off_bool(Some("0"), Some("1")), (false, None));
        assert_eq!(parse_default_off_bool(Some(""), Some("1")), (true, None));
        assert_eq!(parse_default_off_bool(Some("1"), Some("0")), (true, None));
        assert_eq!(parse_default_off_bool(Some("bogus"), None), (false, Some("bogus")));
        assert!(!super::mesh_warm_hold());
        assert!(!super::recorder_fast());
        assert!(!super::copy_pre_send());
        assert!(!super::fed_mapped());
        assert!(!super::epoch_narrow());
        assert!(!super::cold_smooth());
        assert!(!super::compile_permits());
        assert!(!super::first_start());
        assert!(!super::first_use_manifest());
        assert_eq!(
            super::parse_first_use_manifest_mode(None, None),
            super::FirstUseManifestMode::Off
        );
        assert_eq!(
            super::parse_first_use_manifest_mode(Some("0"), Some("1")),
            super::FirstUseManifestMode::Off
        );
        assert_eq!(
            super::parse_first_use_manifest_mode(None, Some("on")),
            super::FirstUseManifestMode::Default
        );
        assert_eq!(
            super::parse_first_use_manifest_mode(Some("shaders/custom.txt"), None),
            super::FirstUseManifestMode::File(std::path::PathBuf::from("shaders/custom.txt"))
        );
        assert!(!super::archive_precompile());
        assert_eq!(
            super::parse_archive_precompile_mode(None, None),
            super::ArchivePrecompileMode::Off
        );
        assert_eq!(
            super::parse_archive_precompile_mode(Some("0"), Some("1")),
            super::ArchivePrecompileMode::Off
        );
        for (x, v, out) in [
            (None, None, false),
            (Some(""), None, false),
            (Some("0"), None, true),
            (Some(" off "), Some("1"), true),
            (None, Some("no"), true),
            (Some("1"), Some("0"), false),
        ] {
            assert_eq!(super::archive_ruled_out(x, v), out, "{x:?} {v:?}");
        }
        assert_eq!(
            super::parse_archive_precompile_mode(None, Some("on")),
            super::ArchivePrecompileMode::Default
        );
        assert_eq!(
            super::parse_archive_precompile_mode(Some("shaders/custom.bin"), None),
            super::ArchivePrecompileMode::File(std::path::PathBuf::from("shaders/custom.bin"))
        );
    }

    #[test]
    fn a_first_start_waits_for_less_with_nvidia_cards_only() {
        use super::first_start_of;
        assert!(first_start_of(None, None, false));
        assert!(!first_start_of(None, None, true));
        for other_card in [false, true] {
            assert!(!first_start_of(Some("0"), None, other_card));
            assert!(!first_start_of(None, Some("off"), other_card));
            assert!(first_start_of(Some("1"), None, other_card));
        }
    }

    #[test]
    fn default_on_bool_is_on_unless_turned_off() {
        assert!(default_on_bool(None, None, "X"));
        assert!(default_on_bool(Some(""), Some("  "), "X"));
        assert!(default_on_bool(Some("1"), None, "X"));
        assert!(default_on_bool(Some("bogus"), None, "X"));
        assert!(!default_on_bool(Some("0"), None, "X"));
        assert!(!default_on_bool(Some(" off "), None, "X"));
        assert!(!default_on_bool(None, Some("no"), "X"));
        assert!(default_on_bool(Some("1"), Some("0"), "X"));
        assert!(!default_on_bool(Some("0"), Some("1"), "X"));
    }
}

pub fn diag_hle_calls() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    env_bool_default_off(&ON, "XIAOHU_DIAG_HLE_CALLS", "count calls to HLE exports")
}

// ============================================================================
// XIAOHU_DIRECT_BINDINGS_FAST (default off, gated on XIAOHU_DIRECT_BINDINGS)
// ============================================================================

static DIRECT_BINDINGS_FAST_INIT: OnceLock<bool> = OnceLock::new();
static DIRECT_BINDINGS_FAST: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn resolve_direct_bindings_fast<'a>(
    direct_bindings_on: bool,
    primary: Option<&'a str>,
    alias: Option<&'a str>,
) -> (bool, Option<&'a str>) {
    if !direct_bindings_on {
        return (false, None);
    }
    parse_default_off_bool(primary, alias)
}

/// Initializes `XIAOHU_DIRECT_BINDINGS_FAST` (alias `VICTORY_DIRECT_BINDINGS_FAST`,
/// default off) on the startup thread. Only reads the switch when
/// `XIAOHU_DIRECT_BINDINGS` is enabled.
pub fn init_direct_bindings_fast() {
    let on = *DIRECT_BINDINGS_FAST_INIT.get_or_init(|| {
        let direct_on = xiaohu_shader::emit::startup_direct_bindings()
            != xiaohu_shader::emit::DirectBindings::Off;
        if !direct_on {
            return false;
        }
        let primary = std::env::var("XIAOHU_DIRECT_BINDINGS_FAST").ok();
        let alias = std::env::var("VICTORY_DIRECT_BINDINGS_FAST").ok();
        let (on, bad) = resolve_direct_bindings_fast(direct_on, primary.as_deref(), alias.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                value = raw,
                "XIAOHU_DIRECT_BINDINGS_FAST: unrecognized value (defaulting to off)"
            );
        }
        tracing::info!(
            on,
            "perf: direct-bindings draw-side fast path (stage skip, promoted arg cache, pre-sized scratch) (XIAOHU_DIRECT_BINDINGS_FAST)"
        );
        on
    });
    DIRECT_BINDINGS_FAST.store(on, std::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn direct_bindings_fast() -> bool {
    DIRECT_BINDINGS_FAST.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
#[test]
fn direct_bindings_fast_gating_and_parsing() {
    // Gated off whenever XIAOHU_DIRECT_BINDINGS is off, even if FAST=1.
    assert_eq!(resolve_direct_bindings_fast(false, Some("1"), Some("1")), (false, None));
    assert_eq!(resolve_direct_bindings_fast(false, None, Some("on")), (false, None));
    // Default off when XIAOHU_DIRECT_BINDINGS is on.
    assert_eq!(resolve_direct_bindings_fast(true, None, None), (false, None));
    assert_eq!(resolve_direct_bindings_fast(true, Some("0"), Some("1")), (false, None));
    assert_eq!(resolve_direct_bindings_fast(true, Some("off"), None), (false, None));
    assert_eq!(resolve_direct_bindings_fast(true, Some("bogus"), Some("1")), (false, Some("bogus")));
    // Enabled via primary or alias when XIAOHU_DIRECT_BINDINGS is on.
    assert_eq!(resolve_direct_bindings_fast(true, Some("1"), None), (true, None));
    assert_eq!(resolve_direct_bindings_fast(true, Some("ON"), None), (true, None));
    assert_eq!(resolve_direct_bindings_fast(true, None, Some("1")), (true, None));
    assert_eq!(resolve_direct_bindings_fast(true, Some("  "), Some("true")), (true, None));
}

// ============================================================================
// XIAOHU_HITCH_SUBPHASE (default off, gated on XIAOHU_HITCH_EXPLAIN)
// ============================================================================

static HITCH_SUBPHASE_INIT: OnceLock<bool> = OnceLock::new();
static HITCH_SUBPHASE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn resolve_hitch_subphase<'a>(
    explain_on: bool,
    primary: Option<&'a str>,
    alias: Option<&'a str>,
) -> (bool, Option<&'a str>) {
    if !explain_on {
        return (false, None);
    }
    parse_default_off_bool(primary, alias)
}

/// Initializes `XIAOHU_HITCH_SUBPHASE` (alias `VICTORY_HITCH_SUBPHASE`, default
/// off) on the startup thread. Only activates when `XIAOHU_HITCH_EXPLAIN` is
/// also enabled.
pub fn init_hitch_subphase() {
    let on = *HITCH_SUBPHASE_INIT.get_or_init(|| {
        let explain_on = flag_on_default_off(std::env::var_os("XIAOHU_HITCH_EXPLAIN").as_deref());
        let primary = std::env::var("XIAOHU_HITCH_SUBPHASE").ok();
        let alias = std::env::var("VICTORY_HITCH_SUBPHASE").ok();
        let (on, bad) = resolve_hitch_subphase(explain_on, primary.as_deref(), alias.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                value = raw,
                "XIAOHU_HITCH_SUBPHASE: unrecognized value (defaulting to off)"
            );
        }
        if !explain_on && parse_default_off_bool(primary.as_deref(), alias.as_deref()).0 {
            tracing::info!(
                on = false,
                explain_on = false,
                "perf: hitch subphase breakdown requested without XIAOHU_HITCH_EXPLAIN; staying off (XIAOHU_HITCH_SUBPHASE)"
            );
        } else {
            tracing::info!(
                on,
                "perf: hitch subphase breakdown (submit split, system vs process cpu, top threads) (XIAOHU_HITCH_SUBPHASE)"
            );
        }
        on
    });
    HITCH_SUBPHASE.store(on, std::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn hitch_subphase() -> bool {
    HITCH_SUBPHASE.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
#[test]
fn hitch_subphase_gating_and_parsing() {
    // Gated off whenever XIAOHU_HITCH_EXPLAIN is off, even if SUBPHASE=1.
    assert_eq!(resolve_hitch_subphase(false, Some("1"), Some("1")), (false, None));
    assert_eq!(resolve_hitch_subphase(false, None, Some("on")), (false, None));
    assert_eq!(resolve_hitch_subphase(false, Some("yes"), None), (false, None));
    // Default off when XIAOHU_HITCH_EXPLAIN is on.
    assert_eq!(resolve_hitch_subphase(true, None, None), (false, None));
    assert_eq!(resolve_hitch_subphase(true, Some("0"), Some("1")), (false, None));
    assert_eq!(resolve_hitch_subphase(true, Some("off"), None), (false, None));
    assert_eq!(resolve_hitch_subphase(true, Some("false"), Some("yes")), (false, None));
    assert_eq!(resolve_hitch_subphase(true, Some("no"), None), (false, None));
    assert_eq!(resolve_hitch_subphase(true, Some("bogus"), Some("1")), (false, Some("bogus")));
    // Enabled via primary or VICTORY_HITCH_SUBPHASE alias when XIAOHU_HITCH_EXPLAIN is on.
    assert_eq!(resolve_hitch_subphase(true, Some("1"), None), (true, None));
    assert_eq!(resolve_hitch_subphase(true, Some(" ON "), None), (true, None));
    assert_eq!(resolve_hitch_subphase(true, Some("yes"), None), (true, None));
    assert_eq!(resolve_hitch_subphase(true, None, Some("1")), (true, None));
    assert_eq!(resolve_hitch_subphase(true, Some("  "), Some("true")), (true, None));
}

// XIAOHU_SHARED_BUF_POOL (default on)
// ============================================================================

/// Reason the effective `XIAOHU_SHARED_BUF_POOL` setting was chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SharedBufPoolReason {
    /// Enabled by default on all cards (holds 32 MiB system RAM, 0 MiB VRAM).
    DefaultOn,
    /// Explicitly forced on via `XIAOHU_SHARED_BUF_POOL` / `VICTORY_SHARED_BUF_POOL`.
    ForcedOn,
    /// Explicitly forced off via `XIAOHU_SHARED_BUF_POOL` / `VICTORY_SHARED_BUF_POOL`.
    ForcedOff,
}

impl SharedBufPoolReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DefaultOn => "default on",
            Self::ForcedOn => "forced on",
            Self::ForcedOff => "forced off",
        }
    }
}

static SHARED_BUF_POOL_INIT: OnceLock<bool> = OnceLock::new();
static SHARED_BUF_POOL: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);

fn resolve_shared_buf_pool(
    primary: Option<&std::ffi::OsStr>,
    alias: Option<&std::ffi::OsStr>,
) -> (bool, SharedBufPoolReason) {
    match xiaohu_core::switch::asked_either_in(
        "XIAOHU_SHARED_BUF_POOL",
        primary,
        "VICTORY_SHARED_BUF_POOL",
        alias,
    ) {
        Some(true) => (true, SharedBufPoolReason::ForcedOn),
        Some(false) => (false, SharedBufPoolReason::ForcedOff),
        None => (true, SharedBufPoolReason::DefaultOn),
    }
}

/// Initializes `XIAOHU_SHARED_BUF_POOL` (alias `VICTORY_SHARED_BUF_POOL`,
/// default on on all cards — 32 MiB system RAM, 0 MiB VRAM) on the startup
/// thread and logs the effective value, reason, and pool size once.
pub fn init_shared_buf_pool() {
    let on = *SHARED_BUF_POOL_INIT.get_or_init(|| {
        let primary = std::env::var_os("XIAOHU_SHARED_BUF_POOL");
        let alias = std::env::var_os("VICTORY_SHARED_BUF_POOL");
        let (on, reason) = resolve_shared_buf_pool(primary.as_deref(), alias.as_deref());
        tracing::info!(
            on,
            reason = reason.as_str(),
            pool_mb = crate::heaps::SHARED_BUF_POOL_BLOCK >> 20,
            max_request_mb = crate::heaps::MOST_BYTES >> 20,
            vram_mb = 0u64,
            "perf: shared buffer pool for Host::shared_buffer (XIAOHU_SHARED_BUF_POOL)"
        );
        on
    });
    SHARED_BUF_POOL.store(on, std::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn shared_buf_pool() -> bool {
    SHARED_BUF_POOL.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
#[test]
fn shared_buf_pool_defaults_on_and_parses_primary_and_alias() {
    use std::ffi::OsStr;
    use SharedBufPoolReason as R;

    let parse = |p: Option<&str>, a: Option<&str>| {
        resolve_shared_buf_pool(p.map(OsStr::new), a.map(OsStr::new))
    };

    assert!(shared_buf_pool());
    assert_eq!(parse(None, None), (true, R::DefaultOn));
    assert_eq!(parse(Some(""), Some("")), (true, R::DefaultOn));
    assert_eq!(parse(Some("   "), Some("   ")), (true, R::DefaultOn));

    // Explicit off restores legacy committed-resource behaviour.
    for off in ["0", "off", "OFF", "false", " no ", " 0 "] {
        assert_eq!(parse(Some(off), None), (false, R::ForcedOff), "primary {off:?}");
        assert_eq!(parse(None, Some(off)), (false, R::ForcedOff), "alias {off:?}");
    }
    // Explicit on forces on.
    for on in ["1", "on", " ON ", "true", "yes"] {
        assert_eq!(parse(Some(on), None), (true, R::ForcedOn), "primary {on:?}");
        assert_eq!(parse(None, Some(on)), (true, R::ForcedOn), "alias {on:?}");
    }
    // XIAOHU_ wins over VICTORY_ (including explicit off and unknown words).
    assert_eq!(parse(Some("0"), Some("1")), (false, R::ForcedOff));
    assert_eq!(parse(Some("1"), Some("0")), (true, R::ForcedOn));
    assert_eq!(parse(Some("bogus"), Some("0")), (true, R::DefaultOn));
    // Blank primary falls through to alias.
    assert_eq!(parse(Some("  "), Some("0")), (false, R::ForcedOff));
    assert_eq!(parse(Some("  "), Some("true")), (true, R::ForcedOn));
    // Unknown alias keeps default on (with shared warning).
    assert_eq!(parse(None, Some("invalid")), (true, R::DefaultOn));
}

#[cfg(test)]
#[test]
fn alloc_off_frame_decision_table() {
    use AllocOffFrameReason as R;

    // Auto (env unset): OFF for unknown/zero/<=8 GB (< 9,216 MiB), ON for >=10 GB (>= 9,216 MiB).
    assert_eq!(decide_alloc_off_frame(None, None), (false, R::AutoVramUnknown));
    assert_eq!(decide_alloc_off_frame(None, Some(0)), (false, R::AutoVramUnknown));
    for mb in [512, 4_096, 5_980, 6_144, 7_899, 7_968, 8_016, 8_151, 8_192, ALLOC_OFF_FRAME_MIN_VRAM_MB - 1] {
        assert_eq!(
            decide_alloc_off_frame(None, Some(mb)),
            (false, R::AutoVramUnder10Gb),
            "expected alloc_off_frame auto OFF for {mb} MiB card"
        );
    }
    for mb in [ALLOC_OFF_FRAME_MIN_VRAM_MB, 10_067, 10_240, 11_016, 11_264, 12_010, 12_288, 16_384, 24_576] {
        assert_eq!(
            decide_alloc_off_frame(None, Some(mb)),
            (true, R::AutoVramAtLeast10Gb),
            "expected alloc_off_frame auto ON for {mb} MiB card"
        );
    }

    // Explicit =0 forces off everywhere (including 10 GB / 12 GB / 24 GB cards).
    for vram in [None, Some(0), Some(6_144), Some(8_192), Some(10_240), Some(12_010), Some(12_288), Some(24_576)] {
        assert_eq!(
            decide_alloc_off_frame(Some(false), vram),
            (false, R::ForcedOff),
            "expected =0 to force off for {vram:?}"
        );
    }

    // Explicit =1 forces on everywhere (including <= 6 GB, 8 GB, and unknown VRAM).
    for vram in [None, Some(0), Some(4_096), Some(6_144), Some(7_899), Some(8_192), Some(10_240), Some(12_288)] {
        assert_eq!(
            decide_alloc_off_frame(Some(true), vram),
            (true, R::ForcedOn),
            "expected =1 to force on for {vram:?}"
        );
    }
}

#[cfg(test)]
#[test]
fn alloc_off_frame_env_parser() {
    use std::ffi::OsStr;
    let parse = |p: Option<&str>, a: Option<&str>| {
        parse_alloc_off_frame_override(p.map(OsStr::new), a.map(OsStr::new))
    };

    assert_eq!(parse(None, None), None);
    assert_eq!(parse(Some(""), Some("")), None);
    assert_eq!(parse(Some("   "), Some("auto")), None);

    for on in ["1", "on", "ON", "true", " yes ", " 1 "] {
        assert_eq!(parse(Some(on), None), Some(true), "primary {on:?}");
        assert_eq!(parse(None, Some(on)), Some(true), "alias {on:?}");
    }
    for off in ["0", "off", "OFF", "false", " no ", " 0 "] {
        assert_eq!(parse(Some(off), None), Some(false), "primary {off:?}");
        assert_eq!(parse(None, Some(off)), Some(false), "alias {off:?}");
    }
    for auto in ["auto", " AUTO ", "unknown_word"] {
        assert_eq!(parse(Some(auto), None), None, "primary {auto:?}");
    }

    // Non-empty primary wins over alias (including explicit off, auto, or unknown).
    assert_eq!(parse(Some("0"), Some("1")), Some(false));
    assert_eq!(parse(Some("1"), Some("0")), Some(true));
    assert_eq!(parse(Some("auto"), Some("1")), None);
    assert_eq!(parse(Some("invalid"), Some("1")), None);
    // Blank primary falls through to alias.
    assert_eq!(parse(Some("   "), Some("0")), Some(false));
    assert_eq!(parse(Some(""), Some("1")), Some(true));
}

#[cfg(test)]
#[test]
fn alloc_off_frame_startup_thread_logs_once_and_respects_vram() {
    use std::process::Command;
    use std::sync::{Arc, Mutex};

    const CHILD: &str = "XIAOHU_TEST_ALLOC_OFF_FRAME_CHILD";
    const VRAM: &str = "XIAOHU_TEST_ALLOC_OFF_FRAME_VRAM";
    const EXPECT: &str = "XIAOHU_TEST_ALLOC_OFF_FRAME_EXPECT";
    const REASON: &str = "XIAOHU_TEST_ALLOC_OFF_FRAME_REASON";

    if std::env::var(CHILD).as_deref() != Ok("1") {
        let current = std::thread::current();
        let test = current.name().unwrap();
        let cases: &[(Option<&str>, Option<&str>, Option<u64>, bool, &str)] = &[
            (None, None, Some(12_288), true, "auto on (>= 10 GB dedicated VRAM)"),
            (None, None, Some(12_010), true, "auto on (>= 10 GB dedicated VRAM)"),
            (None, None, Some(10_067), true, "auto on (>= 10 GB dedicated VRAM)"),
            (None, None, Some(8_192), false, "auto off (< 10 GB dedicated VRAM)"),
            (None, None, Some(6_144), false, "auto off (< 10 GB dedicated VRAM)"),
            (None, None, None, false, "auto off (dedicated VRAM unknown)"),
            (Some("0"), None, Some(12_288), false, "forced off"),
            (Some("1"), None, Some(8_192), true, "forced on"),
            (Some("1"), None, Some(6_144), true, "forced on"),
            (None, Some("0"), Some(12_010), false, "forced off"),
            (Some("0"), Some("1"), Some(12_010), false, "forced off"),
            (Some("auto"), Some("0"), Some(12_010), true, "auto on (>= 10 GB dedicated VRAM)"),
            (Some("bogus"), Some("0"), Some(12_010), true, "auto on (>= 10 GB dedicated VRAM)"),
        ];
        for &(primary, alias, vram, expect, reason) in cases {
            let mut child = Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env(REASON, reason)
                .env_remove("XIAOHU_ALLOC_OFF_FRAME")
                .env_remove("VICTORY_ALLOC_OFF_FRAME")
                .env_remove(VRAM);
            if let Some(v) = primary {
                child.env("XIAOHU_ALLOC_OFF_FRAME", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_ALLOC_OFF_FRAME", v);
            }
            if let Some(mb) = vram {
                child.env(VRAM, mb.to_string());
            }
            assert!(
                child.status().unwrap().success(),
                "child failed for primary={primary:?} alias={alias:?} vram={vram:?} expect={expect}"
            );
        }
        return;
    }

    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    let expected_reason = std::env::var(REASON).unwrap();
    let vram = std::env::var(VRAM).ok().and_then(|v| v.parse::<u64>().ok());

    #[derive(Clone)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let cap_bytes = bytes.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer(move || Capture(cap_bytes.clone()))
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();

    // Before init/resolve: worker sees false and emits nothing.
    assert!(!std::thread::spawn(alloc_off_frame).join().unwrap());
    assert!(bytes.lock().unwrap().is_empty());

    init_alloc_off_frame();
    assert_eq!(resolve_alloc_off_frame(vram), expect);
    assert_eq!(std::thread::spawn(alloc_off_frame).join().unwrap(), expect);

    // Second resolve with different VRAM is a no-op and does not log again.
    let other_vram = if vram.unwrap_or(0) >= ALLOC_OFF_FRAME_MIN_VRAM_MB {
        Some(4_096)
    } else {
        Some(16_384)
    };
    assert_eq!(resolve_alloc_off_frame(other_vram), expect);

    let logged = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
    let info_lines: Vec<&str> = logged
        .lines()
        .filter(|l| l.contains("perf: off-frame background allocation (XIAOHU_ALLOC_OFF_FRAME)"))
        .collect();
    assert_eq!(info_lines.len(), 1, "expected exactly 1 INFO line, got: {logged}");
    assert!(
        info_lines[0].contains(&format!("on={expect}")),
        "missing on={expect} in: {}",
        info_lines[0]
    );
    assert!(
        info_lines[0].contains(&expected_reason),
        "missing reason {expected_reason:?} in: {}",
        info_lines[0]
    );
    assert!(
        info_lines[0].contains(&format!("card_vram_mb={}", vram.unwrap_or(0))),
        "missing card_vram_mb in: {}",
        info_lines[0]
    );
}

#[cfg(test)]
#[test]
fn shared_buf_pool_startup_thread_logs_once_and_honors_override() {
    use std::process::Command;
    use std::sync::{Arc, Mutex};

    const CHILD: &str = "XIAOHU_TEST_SHARED_BUF_POOL_CHILD";
    const EXPECT: &str = "XIAOHU_TEST_SHARED_BUF_POOL_EXPECT";
    const REASON: &str = "XIAOHU_TEST_SHARED_BUF_POOL_REASON";
    const EXPECT_WARN: &str = "XIAOHU_TEST_SHARED_BUF_POOL_WARN";

    if std::env::var(CHILD).as_deref() != Ok("1") {
        let current = std::thread::current();
        let test = current.name().unwrap();
        let cases: &[(Option<&str>, Option<&str>, bool, &str, bool)] = &[
            (None, None, true, "default on", false),
            (Some("0"), None, false, "forced off", false),
            (Some("off"), None, false, "forced off", false),
            (Some("1"), None, true, "forced on", false),
            (None, Some("0"), false, "forced off", false),
            (Some("0"), Some("1"), false, "forced off", false),
            (Some("bogus"), Some("0"), true, "default on", true),
        ];
        for &(primary, alias, expect, reason, expect_warn) in cases {
            let mut child = Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", test])
                .env(CHILD, "1")
                .env(EXPECT, if expect { "1" } else { "0" })
                .env(REASON, reason)
                .env(EXPECT_WARN, if expect_warn { "1" } else { "0" })
                .env_remove("XIAOHU_SHARED_BUF_POOL")
                .env_remove("VICTORY_SHARED_BUF_POOL");
            if let Some(v) = primary {
                child.env("XIAOHU_SHARED_BUF_POOL", v);
            }
            if let Some(v) = alias {
                child.env("VICTORY_SHARED_BUF_POOL", v);
            }
            assert!(
                child.status().unwrap().success(),
                "child failed for primary={primary:?} alias={alias:?} expect={expect}"
            );
        }
        return;
    }

    let expect = std::env::var(EXPECT).as_deref() == Ok("1");
    let expected_reason = std::env::var(REASON).unwrap();
    let expect_warn = std::env::var(EXPECT_WARN).as_deref() == Ok("1");

    #[derive(Clone)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let bytes = Arc::new(Mutex::new(Vec::<u8>::new()));
    let cap_bytes = bytes.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer(move || Capture(cap_bytes.clone()))
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();

    init_shared_buf_pool();
    init_shared_buf_pool();
    assert_eq!(std::thread::spawn(shared_buf_pool).join().unwrap(), expect);

    let logged = String::from_utf8(bytes.lock().unwrap().clone()).unwrap();
    let info_lines: Vec<&str> = logged
        .lines()
        .filter(|l| l.contains("perf: shared buffer pool for Host::shared_buffer (XIAOHU_SHARED_BUF_POOL)"))
        .collect();
    assert_eq!(info_lines.len(), 1, "expected exactly 1 INFO line, got: {logged}");
    assert!(info_lines[0].contains(&format!("on={expect}")), "missing on={expect}: {}", info_lines[0]);
    assert!(info_lines[0].contains(&expected_reason), "missing reason {expected_reason:?}: {}", info_lines[0]);
    assert_eq!(
        logged.contains("is not a switch word, its default is kept"),
        expect_warn,
        "shared warning mismatch in: {logged}"
    );
}

// ============================================================================
// XIAOHU_HITCH_WAITS (default off, gated on XIAOHU_HITCH_EXPLAIN)
// ============================================================================

static HITCH_WAITS_INIT: OnceLock<bool> = OnceLock::new();
static HITCH_WAITS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn resolve_hitch_waits<'a>(
    explain_on: bool,
    primary: Option<&'a str>,
    alias: Option<&'a str>,
) -> (bool, Option<&'a str>) {
    if !explain_on {
        return (false, None);
    }
    parse_default_off_bool(primary, alias)
}

/// Initializes `XIAOHU_HITCH_WAITS` (alias `VICTORY_HITCH_WAITS`, default
/// off) on the startup thread. Only activates when `XIAOHU_HITCH_EXPLAIN` is
/// also enabled.
pub fn init_hitch_waits() {
    let on = *HITCH_WAITS_INIT.get_or_init(|| {
        let explain_on = flag_on_default_off(std::env::var_os("XIAOHU_HITCH_EXPLAIN").as_deref());
        let primary = std::env::var("XIAOHU_HITCH_WAITS").ok();
        let alias = std::env::var("VICTORY_HITCH_WAITS").ok();
        let (on, bad) = resolve_hitch_waits(explain_on, primary.as_deref(), alias.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                value = raw,
                "XIAOHU_HITCH_WAITS: unrecognized value (defaulting to off)"
            );
        }
        if !explain_on && parse_default_off_bool(primary.as_deref(), alias.as_deref()).0 {
            tracing::info!(
                on = false,
                explain_on = false,
                "perf: hitch wait attribution requested without XIAOHU_HITCH_EXPLAIN; staying off (XIAOHU_HITCH_WAITS)"
            );
        } else {
            tracing::info!(
                on,
                "perf: hitch wait attribution (blocked guest wait time by thread and object kind) (XIAOHU_HITCH_WAITS)"
            );
        }
        on
    });
    HITCH_WAITS.store(on, std::sync::atomic::Ordering::Release);
}

#[inline(always)]
pub fn hitch_waits() -> bool {
    HITCH_WAITS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
#[test]
fn hitch_waits_gating_and_parsing() {
    // Gated off whenever XIAOHU_HITCH_EXPLAIN is off, even if WAITS=1.
    assert_eq!(resolve_hitch_waits(false, Some("1"), Some("1")), (false, None));
    assert_eq!(resolve_hitch_waits(false, None, Some("on")), (false, None));
    assert_eq!(resolve_hitch_waits(false, Some("yes"), None), (false, None));
    // Default off when XIAOHU_HITCH_EXPLAIN is on.
    assert_eq!(resolve_hitch_waits(true, None, None), (false, None));
    assert_eq!(resolve_hitch_waits(true, Some(""), Some("")), (false, None));
    assert_eq!(resolve_hitch_waits(true, Some("0"), Some("1")), (false, None));
    assert_eq!(resolve_hitch_waits(true, Some("off"), None), (false, None));
    assert_eq!(resolve_hitch_waits(true, Some("false"), Some("yes")), (false, None));
    assert_eq!(resolve_hitch_waits(true, Some("no"), None), (false, None));
    assert_eq!(resolve_hitch_waits(true, Some("bogus"), Some("1")), (false, Some("bogus")));
    // Enabled via primary or VICTORY_HITCH_WAITS alias when XIAOHU_HITCH_EXPLAIN is on.
    assert_eq!(resolve_hitch_waits(true, Some("1"), None), (true, None));
    assert_eq!(resolve_hitch_waits(true, Some(" ON "), None), (true, None));
    assert_eq!(resolve_hitch_waits(true, Some("yes"), None), (true, None));
    assert_eq!(resolve_hitch_waits(true, None, Some("1")), (true, None));
    assert_eq!(resolve_hitch_waits(true, Some("  "), Some("true")), (true, None));
    assert_eq!(resolve_hitch_waits(true, None, Some("invalid")), (false, Some("invalid")));
}

// ============================================================================
// XIAOHU_SUBMIT_SWEEP_BUDGET (default off = 0 us)
// ============================================================================

static SUBMIT_SWEEP_BUDGET_INIT: OnceLock<u64> = OnceLock::new();
static SUBMIT_SWEEP_BUDGET_US: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Maximum accepted value for `XIAOHU_SUBMIT_SWEEP_BUDGET` (1 second = 1_000_000 us).
pub(crate) const SUBMIT_SWEEP_BUDGET_MAX_US: u64 = 1_000_000;

fn resolve_submit_sweep_budget<'a>(
    primary: Option<&'a str>,
    alias: Option<&'a str>,
) -> (u64, Option<&'a str>) {
    let pick = primary
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| alias.map(str::trim).filter(|s| !s.is_empty()));
    let Some(raw) = pick else {
        return (0, None);
    };
    if word_of(raw) == Some(false) {
        return (0, None);
    }
    match raw.parse::<u64>() {
        Ok(0) => (0, None),
        Ok(us) => (us.min(SUBMIT_SWEEP_BUDGET_MAX_US), None),
        Err(_) => (0, Some(raw)),
    }
}

/// Initializes `XIAOHU_SUBMIT_SWEEP_BUDGET` (alias `VICTORY_SUBMIT_SWEEP_BUDGET`,
/// value in microseconds, `0` or unset = off / legacy behaviour) on the startup
/// thread and logs its state once.
pub fn init_submit_sweep_budget() {
    let us = *SUBMIT_SWEEP_BUDGET_INIT.get_or_init(|| {
        let primary = std::env::var("XIAOHU_SUBMIT_SWEEP_BUDGET").ok();
        let alias = std::env::var("VICTORY_SUBMIT_SWEEP_BUDGET").ok();
        let (us, bad) = resolve_submit_sweep_budget(primary.as_deref(), alias.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                value = raw,
                "XIAOHU_SUBMIT_SWEEP_BUDGET: unrecognized value (defaulting to off = 0 us; use integer microseconds)"
            );
        }
        tracing::info!(
            on = us > 0,
            budget_us = us,
            "perf: budgeted resumable Host::submit sweep (XIAOHU_SUBMIT_SWEEP_BUDGET)"
        );
        us
    });
    SUBMIT_SWEEP_BUDGET_US.store(us, std::sync::atomic::Ordering::Release);
}

/// Configured `Host::submit` sweep budget in microseconds (`0` = off / legacy).
#[inline(always)]
pub fn submit_sweep_budget_us() -> u64 {
    SUBMIT_SWEEP_BUDGET_US.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
#[test]
fn submit_sweep_budget_defaults_off_and_parses_microseconds() {
    assert_eq!(submit_sweep_budget_us(), 0);
    assert_eq!(resolve_submit_sweep_budget(None, None), (0, None));
    assert_eq!(resolve_submit_sweep_budget(Some(""), Some("")), (0, None));
    assert_eq!(resolve_submit_sweep_budget(Some("0"), Some("500")), (0, None));
    assert_eq!(resolve_submit_sweep_budget(Some("off"), None), (0, None));
    assert_eq!(resolve_submit_sweep_budget(Some("false"), None), (0, None));
    assert_eq!(resolve_submit_sweep_budget(Some("no"), None), (0, None));
    assert_eq!(resolve_submit_sweep_budget(Some("bogus"), Some("500")), (0, Some("bogus")));
    assert_eq!(resolve_submit_sweep_budget(Some("500"), None), (500, None));
    assert_eq!(resolve_submit_sweep_budget(Some(" 1500 "), None), (1500, None));
    assert_eq!(resolve_submit_sweep_budget(None, Some("750")), (750, None));
    assert_eq!(resolve_submit_sweep_budget(Some("  "), Some("250")), (250, None));
    assert_eq!(
        resolve_submit_sweep_budget(Some("99999999"), None),
        (SUBMIT_SWEEP_BUDGET_MAX_US, None)
    );
}

// ============================================================================
// XIAOHU_CMD_ALLOC_SPARE (default off = 0)
// ============================================================================

static CMD_ALLOC_SPARE_INIT: OnceLock<usize> = OnceLock::new();
static CMD_ALLOC_SPARE: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Default `DIRECT` command-allocator spare target when `XIAOHU_CMD_ALLOC_SPARE=1`
/// (or `on`/`true`/`yes`). `COPY` and `COMPUTE` default to half (`2` each).
pub(crate) const CMD_ALLOC_SPARE_DEFAULT: usize = 4;
/// Hard upper cap on `DIRECT` command-allocator spares (`COPY`/`COMPUTE` cap at half = `4`).
pub(crate) const CMD_ALLOC_SPARE_MAX: usize = 8;

fn resolve_cmd_alloc_spare<'a>(
    primary: Option<&'a str>,
    alias: Option<&'a str>,
) -> (usize, Option<&'a str>) {
    let pick = primary
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| alias.map(str::trim).filter(|s| !s.is_empty()));
    let Some(raw) = pick else {
        return (0, None);
    };
    match word_of(raw) {
        Some(false) => return (0, None),
        Some(true) => return (CMD_ALLOC_SPARE_DEFAULT, None),
        None => {}
    }
    match raw.parse::<usize>() {
        Ok(0) => (0, None),
        Ok(n) => (n.min(CMD_ALLOC_SPARE_MAX), None),
        Err(_) => (0, Some(raw)),
    }
}

/// Initializes `XIAOHU_CMD_ALLOC_SPARE` (alias `VICTORY_CMD_ALLOC_SPARE`,
/// default off = `0`) on the startup thread and logs its state once.
pub fn init_cmd_alloc_spare() {
    let target = *CMD_ALLOC_SPARE_INIT.get_or_init(|| {
        let primary = std::env::var("XIAOHU_CMD_ALLOC_SPARE").ok();
        let alias = std::env::var("VICTORY_CMD_ALLOC_SPARE").ok();
        let (target, bad) = resolve_cmd_alloc_spare(primary.as_deref(), alias.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                value = raw,
                "XIAOHU_CMD_ALLOC_SPARE: unrecognized value (defaulting to off)"
            );
        }
        tracing::info!(
            on = target > 0,
            direct_target = target,
            aux_target = if target > 0 { (target / 2).max(1) } else { 0 },
            "perf: background command-allocator spare pool (XIAOHU_CMD_ALLOC_SPARE)"
        );
        target
    });
    CMD_ALLOC_SPARE.store(target, std::sync::atomic::Ordering::Release);
}

/// Configured `DIRECT` command-allocator spare target (`0` = off / legacy).
#[inline(always)]
pub fn cmd_alloc_spare() -> usize {
    CMD_ALLOC_SPARE.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(test)]
#[test]
fn cmd_alloc_spare_defaults_off_and_parses_bool_or_count() {
    assert_eq!(cmd_alloc_spare(), 0);
    assert_eq!(resolve_cmd_alloc_spare(None, None), (0, None));
    assert_eq!(resolve_cmd_alloc_spare(Some(""), Some("")), (0, None));
    assert_eq!(resolve_cmd_alloc_spare(Some("0"), Some("1")), (0, None));
    assert_eq!(resolve_cmd_alloc_spare(Some("off"), None), (0, None));
    assert_eq!(resolve_cmd_alloc_spare(Some("false"), None), (0, None));
    assert_eq!(resolve_cmd_alloc_spare(Some("no"), None), (0, None));
    assert_eq!(resolve_cmd_alloc_spare(Some("bogus"), Some("1")), (0, Some("bogus")));
    assert_eq!(resolve_cmd_alloc_spare(Some("1"), None), (CMD_ALLOC_SPARE_DEFAULT, None));
    assert_eq!(resolve_cmd_alloc_spare(Some(" ON "), None), (CMD_ALLOC_SPARE_DEFAULT, None));
    assert_eq!(resolve_cmd_alloc_spare(Some("true"), None), (CMD_ALLOC_SPARE_DEFAULT, None));
    assert_eq!(resolve_cmd_alloc_spare(None, Some("yes")), (CMD_ALLOC_SPARE_DEFAULT, None));
    assert_eq!(resolve_cmd_alloc_spare(Some("6"), None), (6, None));
    assert_eq!(resolve_cmd_alloc_spare(None, Some("3")), (3, None));
    assert_eq!(resolve_cmd_alloc_spare(Some("99"), None), (CMD_ALLOC_SPARE_MAX, None));
}

/// Enables opt-in draw/descriptor bind fast paths (`XIAOHU_OPT_DRAW_BIND`, default off).
#[inline]
pub(crate) fn opt_draw_bind() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = opt_draw_bind_value(
            std::env::var_os("XIAOHU_OPT_DRAW_BIND")
                .or_else(|| std::env::var_os("VICTORY_OPT_DRAW_BIND"))
                .as_deref(),
        );
        tracing::info!(on, "perf: draw/descriptor bind fast paths (XIAOHU_OPT_DRAW_BIND)");
        on
    })
}

/// Parses `XIAOHU_OPT_DRAW_BIND` through the shared switch parser:
/// `1`/`on`/`true`/`yes` enables; `0`/`off`/`false`/`no`, unset, empty,
/// or an unrecognized value (with a warning) keeps it off.
fn opt_draw_bind_value(value: Option<&std::ffi::OsStr>) -> bool {
    xiaohu_core::switch::asked_in("XIAOHU_OPT_DRAW_BIND", value).unwrap_or(false)
}

#[cfg(test)]
#[test]
fn opt_draw_bind_flag_defaults_off_and_parses_opt_in() {
    use std::ffi::OsStr;

    assert!(!opt_draw_bind_value(None));
    for off in ["", " ", "\"\"", "0", " 0 ", "off", "OFF", "false", "no", "\"0\"", "\t0\r\n"] {
        assert!(!opt_draw_bind_value(Some(OsStr::new(off))), "{off:?} should stay off");
    }
    for unknown in ["2", "garbage", "ab"] {
        assert!(
            !opt_draw_bind_value(Some(OsStr::new(unknown))),
            "{unknown:?} should keep default off"
        );
    }
    for on in ["1", " 1 ", "on", "ON", "true", "TRUE", "yes", "YES", "\"1\"", "1\r\n"] {
        assert!(opt_draw_bind_value(Some(OsStr::new(on))), "{on:?} should opt in");
    }
}

// ============================================================================
// XIAOHU_CARDMAP_BUF_POOL (default off; >= 10 GB dedicated VRAM gated)
// ============================================================================

/// Reason the effective `XIAOHU_CARDMAP_BUF_POOL` setting was chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardmapBufPoolReason {
    /// Disabled by default (unset / empty / unrecognized).
    DefaultOff,
    /// Explicitly disabled via `XIAOHU_CARDMAP_BUF_POOL` / `VICTORY_CARDMAP_BUF_POOL`.
    ForcedOff,
    /// Enabled on a card with >= 10 GB dedicated VRAM (`>= ALLOC_OFF_FRAME_MIN_VRAM_MB`).
    EnabledVramAtLeast10Gb,
    /// Requested on, but gated off because the card has < 10 GB dedicated VRAM.
    GatedOffUnder10Gb,
    /// Requested on, but gated off because dedicated VRAM size is unknown.
    GatedOffVramUnknown,
}

impl CardmapBufPoolReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DefaultOff => "default off",
            Self::ForcedOff => "forced off",
            Self::EnabledVramAtLeast10Gb => "on (>= 10 GB dedicated VRAM)",
            Self::GatedOffUnder10Gb => "gated off (< 10 GB dedicated VRAM)",
            Self::GatedOffVramUnknown => "gated off (dedicated VRAM unknown)",
        }
    }
}

/// Pure decision table for `XIAOHU_CARDMAP_BUF_POOL`:
/// - `None` (unset / blank / unrecognized) stays OFF by default on all cards.
/// - `Some(false)` (`0`/`off`/`false`/`no`) stays OFF on all cards.
/// - `Some(true)` (`1`/`on`/`true`/`yes`) enables the narrow `GPU_UPLOAD` spare
///   buffer pool ONLY on cards with >= 10 GB dedicated VRAM
///   (`>= ALLOC_OFF_FRAME_MIN_VRAM_MB`, `9,216 MiB`, respecting
///   `XIAOHU_SIMULATE_VRAM_MB`); cards below 10 GB or with unknown VRAM keep
///   0 MiB held ahead.
pub const fn decide_cardmap_buf_pool(
    env_asked: Option<bool>,
    dedicated_vram_mb: Option<u64>,
) -> (bool, CardmapBufPoolReason) {
    match env_asked {
        None => (false, CardmapBufPoolReason::DefaultOff),
        Some(false) => (false, CardmapBufPoolReason::ForcedOff),
        Some(true) => match dedicated_vram_mb {
            Some(mb) if mb >= ALLOC_OFF_FRAME_MIN_VRAM_MB => {
                (true, CardmapBufPoolReason::EnabledVramAtLeast10Gb)
            }
            Some(mb) if mb > 0 => (false, CardmapBufPoolReason::GatedOffUnder10Gb),
            _ => (false, CardmapBufPoolReason::GatedOffVramUnknown),
        },
    }
}

fn parse_cardmap_buf_pool_env(
    primary: Option<&std::ffi::OsStr>,
    alias: Option<&std::ffi::OsStr>,
) -> Option<bool> {
    xiaohu_core::switch::asked_either_in(
        "XIAOHU_CARDMAP_BUF_POOL",
        primary,
        "VICTORY_CARDMAP_BUF_POOL",
        alias,
    )
}

fn read_cardmap_buf_pool_env() -> Option<bool> {
    parse_cardmap_buf_pool_env(
        std::env::var_os("XIAOHU_CARDMAP_BUF_POOL").as_deref(),
        std::env::var_os("VICTORY_CARDMAP_BUF_POOL").as_deref(),
    )
}

static CARDMAP_BUF_POOL_ENV: OnceLock<Option<bool>> = OnceLock::new();
static CARDMAP_BUF_POOL_RESOLVED: OnceLock<bool> = OnceLock::new();
static CARDMAP_BUF_POOL: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Reads and latches `XIAOHU_CARDMAP_BUF_POOL` (alias `VICTORY_CARDMAP_BUF_POOL`,
/// default off) on the startup thread so worker threads never touch the process
/// environment. The final VRAM-gated decision and once-per-run `INFO` log run in
/// [`resolve_cardmap_buf_pool`] once the host adapter exists.
pub fn init_cardmap_buf_pool() {
    let _ = CARDMAP_BUF_POOL_ENV.get_or_init(read_cardmap_buf_pool_env);
}

/// Latches and logs once per run the effective `XIAOHU_CARDMAP_BUF_POOL` setting
/// using the adapter's dedicated VRAM size (honouring `XIAOHU_SIMULATE_VRAM_MB`).
pub fn resolve_cardmap_buf_pool(dedicated_vram_mb: Option<u64>) -> bool {
    let on = *CARDMAP_BUF_POOL_RESOLVED.get_or_init(|| {
        let env_asked = *CARDMAP_BUF_POOL_ENV.get_or_init(read_cardmap_buf_pool_env);
        let (on, reason) = decide_cardmap_buf_pool(env_asked, dedicated_vram_mb);
        tracing::info!(
            on,
            reason = reason.as_str(),
            card_vram_mb = dedicated_vram_mb.unwrap_or(0),
            min_vram_mb = ALLOC_OFF_FRAME_MIN_VRAM_MB,
            spare_mb = crate::cardmap_pool::SPARE_SIZE_BYTES >> 20,
            max_spares = crate::cardmap_pool::MAX_SPARES,
            "perf: narrow GPU_UPLOAD spare buffer pool (XIAOHU_CARDMAP_BUF_POOL)"
        );
        on
    });
    CARDMAP_BUF_POOL.store(on, std::sync::atomic::Ordering::Release);
    on
}

/// Whether the narrow `GPU_UPLOAD` spare buffer pool (`XIAOHU_CARDMAP_BUF_POOL`,
/// default off) is enabled for this run.
#[inline(always)]
pub fn cardmap_buf_pool() -> bool {
    CARDMAP_BUF_POOL.load(std::sync::atomic::Ordering::Relaxed)
}

// ============================================================================
// XIAOHU_TEX_OBJ_AHEAD (default on with NVIDIA cards since 3.3.8)
// ============================================================================

/// Mode for off-frame title texture host-object pre-creation
/// (`XIAOHU_TEX_OBJ_AHEAD` / `VICTORY_TEX_OBJ_AHEAD`, default
/// `PoolAndViewed` with NVIDIA cards, `Off` with others).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TexObjAheadMode {
    /// Disabled: title texture host objects are created lazily on first use.
    Off = 0,
    /// Pre-create laid-out alias-pool textures only (strictly `0` MiB extra VRAM).
    PoolOnly = 1,
    /// Pre-create laid-out alias-pool textures plus viewed non-pool GPU-written textures.
    PoolAndViewed = 2,
}

impl TexObjAheadMode {
    #[inline(always)]
    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }

    #[inline(always)]
    pub const fn includes_viewed(self) -> bool {
        matches!(self, Self::PoolAndViewed)
    }

    #[inline(always)]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::PoolOnly => "pool-only",
            Self::PoolAndViewed => "pool",
        }
    }

    #[inline(always)]
    const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::PoolOnly,
            2 => Self::PoolAndViewed,
            _ => Self::Off,
        }
    }
}

static TEX_OBJ_AHEAD_ASKED: OnceLock<Option<TexObjAheadMode>> = OnceLock::new();
static TEX_OBJ_AHEAD: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// What `XIAOHU_TEX_OBJ_AHEAD` / `VICTORY_TEX_OBJ_AHEAD` say: nothing where both
/// are unset or blank. A word it does not know turns it off, and comes back.
fn parse_tex_obj_ahead<'a>(
    primary: Option<&'a str>,
    alias: Option<&'a str>,
) -> (Option<TexObjAheadMode>, Option<&'a str>) {
    let said = |v: Option<&'a str>| v.map(xiaohu_core::switch::unquoted).filter(|s| !s.is_empty());
    let Some(raw) = said(primary).or_else(|| said(alias)) else {
        return (None, None);
    };
    match word_of(raw) {
        Some(false) => return (Some(TexObjAheadMode::Off), None),
        Some(true) => return (Some(TexObjAheadMode::PoolAndViewed), None),
        None => {}
    }
    match raw.to_ascii_lowercase().as_str() {
        "pool" => (Some(TexObjAheadMode::PoolAndViewed), None),
        "pool-only" | "pool_only" | "poolonly" => (Some(TexObjAheadMode::PoolOnly), None),
        _ => (Some(TexObjAheadMode::Off), Some(raw)),
    }
}

/// The mode of this run, and why: what the player said, else off on cards other
/// than NVIDIA's (19 Dec 2026 AMD hotfix) and on (pool and viewed) on theirs.
/// The card's size makes no difference: the pool's textures take no memory of
/// their own, and a viewed one, which the title uses next, is made only with
/// 512 MB free (`crate::resource`'s `precreate_host_texture`).
const fn decide_tex_obj_ahead(asked: Option<TexObjAheadMode>, vendor_off: bool) -> (TexObjAheadMode, &'static str) {
    match asked {
        Some(mode) => (mode, "set by the player"),
        None if vendor_off => (TexObjAheadMode::Off, "default off (not an NVIDIA card)"),
        None => (TexObjAheadMode::PoolAndViewed, "default on"),
    }
}

/// Set at device creation on cards other than NVIDIA when the switch is not set.
static TEX_OBJ_AHEAD_VENDOR_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn read_tex_obj_ahead() -> Option<TexObjAheadMode> {
    let primary = std::env::var("XIAOHU_TEX_OBJ_AHEAD").ok();
    let alias = std::env::var("VICTORY_TEX_OBJ_AHEAD").ok();
    let (asked, bad) = parse_tex_obj_ahead(primary.as_deref(), alias.as_deref());
    if let Some(raw) = bad {
        tracing::warn!(
            value = raw,
            "XIAOHU_TEX_OBJ_AHEAD: unrecognized value (defaulting to off)"
        );
    }
    asked
}

/// Reads `XIAOHU_TEX_OBJ_AHEAD` (alias `VICTORY_TEX_OBJ_AHEAD`) on the startup
/// thread. The mode follows once the card is known ([`resolve_tex_obj_ahead`]);
/// until then it is off, and there is no texture to make either.
pub fn init_tex_obj_ahead() {
    let _ = TEX_OBJ_AHEAD_ASKED.get_or_init(read_tex_obj_ahead);
}

/// Latches and logs once per run the mode of `XIAOHU_TEX_OBJ_AHEAD`, after the
/// device is made ([`non_nvidia_loading_off`]).
pub(crate) fn resolve_tex_obj_ahead() -> TexObjAheadMode {
    static MODE: OnceLock<TexObjAheadMode> = OnceLock::new();
    let mode = *MODE.get_or_init(|| {
        let asked = *TEX_OBJ_AHEAD_ASKED.get_or_init(read_tex_obj_ahead);
        let vendor_off = TEX_OBJ_AHEAD_VENDOR_OFF.load(std::sync::atomic::Ordering::Acquire);
        let (mode, reason) = decide_tex_obj_ahead(asked, vendor_off);
        tracing::info!(
            on = mode.is_enabled(),
            mode = mode.as_str(),
            reason,
            "perf: off-frame title texture host-object creation (XIAOHU_TEX_OBJ_AHEAD)"
        );
        mode
    });
    TEX_OBJ_AHEAD.store(mode as u8, std::sync::atomic::Ordering::Release);
    mode
}

/// 19 Dec 2026 hotfix: an AMD RX 9060 XT hung mid-play on 3.3.8. On cards other
/// than NVIDIA the two loading speed-ups new in 3.3.8 start off (both were
/// proven on NVIDIA only; the heap pass pre-resolve worker is the first
/// suspect). Returns the names of those turned off here: what the player said
/// of one, by either name, holds; a blank value says nothing.
///
/// # Safety
/// Writes the environment: called once at device creation, before anything
/// reads the pre-resolve switch and with no other thread at the environment.
pub(crate) unsafe fn non_nvidia_loading_off() -> Vec<&'static str> {
    let mut off = Vec::new();
    if xiaohu_core::switch::asked_either("XIAOHU_HEAP_PASS_PRERESOLVE", "VICTORY_HEAP_PASS_PRERESOLVE").is_none() {
        // SAFETY: the caller's.
        unsafe { std::env::set_var("XIAOHU_HEAP_PASS_PRERESOLVE", "0") };
        off.push("XIAOHU_HEAP_PASS_PRERESOLVE");
    }
    if TEX_OBJ_AHEAD_ASKED.get_or_init(read_tex_obj_ahead).is_none() {
        TEX_OBJ_AHEAD_VENDOR_OFF.store(true, std::sync::atomic::Ordering::Release);
        off.push("XIAOHU_TEX_OBJ_AHEAD");
    }
    off
}

/// Off-frame title texture host-object pre-creation mode ([`resolve_tex_obj_ahead`]).
#[inline(always)]
pub fn tex_obj_ahead() -> TexObjAheadMode {
    TexObjAheadMode::from_u8(TEX_OBJ_AHEAD.load(std::sync::atomic::Ordering::Relaxed))
}

// ---------------------------------------------------------------------------
// XIAOHU_DLSS_PRECREATE (default off)
// ---------------------------------------------------------------------------

static DLSS_PRECREATE_INIT: OnceLock<bool> = OnceLock::new();
static DLSS_PRECREATE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn parse_dlss_precreate_env(
    primary: Option<&std::ffi::OsStr>,
    alias: Option<&std::ffi::OsStr>,
) -> bool {
    xiaohu_core::switch::asked_either_in(
        "XIAOHU_DLSS_PRECREATE",
        primary,
        "VICTORY_DLSS_PRECREATE",
        alias,
    )
    .unwrap_or(false)
}

/// Initializes `XIAOHU_DLSS_PRECREATE` (alias `VICTORY_DLSS_PRECREATE`, default
/// off) on the startup thread and logs its state once.
pub fn init_dlss_precreate() {
    let on = *DLSS_PRECREATE_INIT.get_or_init(|| {
        let on = parse_dlss_precreate_env(
            std::env::var_os("XIAOHU_DLSS_PRECREATE").as_deref(),
            std::env::var_os("VICTORY_DLSS_PRECREATE").as_deref(),
        );
        tracing::info!(
            on,
            "perf: pre-create DLSS Super Resolution feature during loading on alloc_bg (XIAOHU_DLSS_PRECREATE)"
        );
        on
    });
    DLSS_PRECREATE.store(on, std::sync::atomic::Ordering::Release);
}

/// Whether DLSS Super Resolution feature pre-creation during loading is enabled
/// (`XIAOHU_DLSS_PRECREATE`, default off).
#[inline(always)]
pub fn dlss_precreate() -> bool {
    DLSS_PRECREATE.load(std::sync::atomic::Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// XIAOHU_SCRATCH_PREWARM (default off; >= 10 GB dedicated VRAM gated)
// ---------------------------------------------------------------------------

/// Reason the effective `XIAOHU_SCRATCH_PREWARM` setting was chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScratchPrewarmReason {
    /// Env unset, blank, or invalid: stays off by default.
    DefaultOff,
    /// Explicitly disabled via `XIAOHU_SCRATCH_PREWARM` / `VICTORY_SCRATCH_PREWARM`.
    ForcedOff,
    /// Explicitly enabled and dedicated VRAM is >= 10 GB (`ALLOC_OFF_FRAME_MIN_VRAM_MB`).
    EnabledVramAtLeast10Gb,
    /// Explicitly enabled, but dedicated VRAM is below 10 GB: kept off to respect small-card VRAM limits.
    GatedOffUnder10Gb,
    /// Explicitly enabled, but dedicated VRAM size is unknown/zero: kept off conservatively.
    GatedOffVramUnknown,
}

impl ScratchPrewarmReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DefaultOff => "default off",
            Self::ForcedOff => "forced off by env",
            Self::EnabledVramAtLeast10Gb => "on (>= 10 GB dedicated VRAM)",
            Self::GatedOffUnder10Gb => "gated off (< 10 GB dedicated VRAM)",
            Self::GatedOffVramUnknown => "gated off (dedicated VRAM unknown)",
        }
    }
}

/// Pure decision table for `XIAOHU_SCRATCH_PREWARM`:
/// - `None` (unset / blank / invalid) -> `(false, DefaultOff)`
/// - `Some(false)` -> `(false, ForcedOff)`
/// - `Some(true)` + dedicated VRAM `>= 9216 MiB` -> `(true, EnabledVramAtLeast10Gb)`
/// - `Some(true)` + dedicated VRAM `< 9216 MiB` -> `(false, GatedOffUnder10Gb)`
/// - `Some(true)` + unknown/zero VRAM -> `(false, GatedOffVramUnknown)`
pub const fn decide_scratch_prewarm(
    env_asked: Option<bool>,
    dedicated_vram_mb: Option<u64>,
) -> (bool, ScratchPrewarmReason) {
    match env_asked {
        None => (false, ScratchPrewarmReason::DefaultOff),
        Some(false) => (false, ScratchPrewarmReason::ForcedOff),
        Some(true) => match dedicated_vram_mb {
            Some(mb) if mb >= ALLOC_OFF_FRAME_MIN_VRAM_MB => {
                (true, ScratchPrewarmReason::EnabledVramAtLeast10Gb)
            }
            Some(mb) if mb > 0 => (false, ScratchPrewarmReason::GatedOffUnder10Gb),
            _ => (false, ScratchPrewarmReason::GatedOffVramUnknown),
        },
    }
}

fn parse_scratch_prewarm_env(
    primary: Option<&std::ffi::OsStr>,
    alias: Option<&std::ffi::OsStr>,
) -> Option<bool> {
    xiaohu_core::switch::asked_either_in(
        "XIAOHU_SCRATCH_PREWARM",
        primary,
        "VICTORY_SCRATCH_PREWARM",
        alias,
    )
}

fn read_scratch_prewarm_env() -> Option<bool> {
    parse_scratch_prewarm_env(
        std::env::var_os("XIAOHU_SCRATCH_PREWARM").as_deref(),
        std::env::var_os("VICTORY_SCRATCH_PREWARM").as_deref(),
    )
}

static SCRATCH_PREWARM_ENV: OnceLock<Option<bool>> = OnceLock::new();
static SCRATCH_PREWARM_RESOLVED: OnceLock<bool> = OnceLock::new();
static SCRATCH_PREWARM: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Reads and latches `XIAOHU_SCRATCH_PREWARM` (alias `VICTORY_SCRATCH_PREWARM`,
/// default off) on the startup thread before device creation. Effective
/// activation is decided in [`resolve_scratch_prewarm`] once the host adapter exists.
pub fn init_scratch_prewarm() {
    let _ = SCRATCH_PREWARM_ENV.get_or_init(read_scratch_prewarm_env);
}

/// Latches and logs once per run the effective `XIAOHU_SCRATCH_PREWARM` setting
/// given the adapter's effective dedicated VRAM in MiB (honouring `XIAOHU_SIMULATE_VRAM_MB`).
pub fn resolve_scratch_prewarm(dedicated_vram_mb: Option<u64>) -> bool {
    let on = *SCRATCH_PREWARM_RESOLVED.get_or_init(|| {
        let env_asked = *SCRATCH_PREWARM_ENV.get_or_init(read_scratch_prewarm_env);
        let (on, reason) = decide_scratch_prewarm(env_asked, dedicated_vram_mb);
        tracing::info!(
            on,
            reason = reason.as_str(),
            card_vram_mb = dedicated_vram_mb.unwrap_or(0),
            min_vram_mb = ALLOC_OFF_FRAME_MIN_VRAM_MB,
            "perf: pre-warm card-mapped list scratch chunks during loading on alloc_bg (XIAOHU_SCRATCH_PREWARM)"
        );
        on
    });
    SCRATCH_PREWARM.store(on, std::sync::atomic::Ordering::Release);
    on
}

/// Whether card-mapped list scratch chunk pre-warming during loading is active
/// (`XIAOHU_SCRATCH_PREWARM`, default off).
#[inline(always)]
pub fn scratch_prewarm() -> bool {
    SCRATCH_PREWARM.load(std::sync::atomic::Ordering::Relaxed)
}

/// Why a non-NVIDIA stability hardening switch (`XIAOHU_INDIRECT_SEPARATE_COUNT`,
/// `XIAOHU_BARRIER_KEEP_INDIRECT_READS`) resolved to on or off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NonNvidiaHardeningReason {
    DefaultOnNonNvidia,
    DefaultOffNvidia,
    DefaultOffSoftware,
    DefaultOffUnknown,
    ForcedOn,
    ForcedOff,
}

impl NonNvidiaHardeningReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DefaultOnNonNvidia => "default-on (non-NVIDIA)",
            Self::DefaultOffNvidia => "default-off (NVIDIA)",
            Self::DefaultOffSoftware => "default-off (software)",
            Self::DefaultOffUnknown => "default-off (unknown vendor)",
            Self::ForcedOn => "forced on",
            Self::ForcedOff => "forced off",
        }
    }
}

/// Parses an optional boolean environment switch (`XIAOHU_*` taking precedence
/// over its `VICTORY_*` alias). Returns `(Some(val), None)` on a valid explicit
/// setting, `(None, None)` when unset/blank, or `(None, Some(bad))` on an
/// unrecognized token (falling back to the card default).
pub(crate) fn parse_optional_bool<'a>(
    xiaohu: Option<&'a str>,
    victory: Option<&'a str>,
) -> (Option<bool>, Option<&'a str>) {
    let raw = xiaohu
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| victory.map(str::trim).filter(|v| !v.is_empty()));
    let Some(v) = raw else {
        return (None, None);
    };
    match word_of(v) {
        Some(on) => (Some(on), None),
        None => (None, Some(v)),
    }
}

/// Decides a non-NVIDIA hardening switch given an optional explicit override,
/// the host adapter PCI vendor ID, and whether the adapter is software (WARP).
///
/// Default ON on hardware cards other than NVIDIA (`vendor_id != 0x10DE`,
/// `vendor_id != 0`, `!is_software`), default OFF on NVIDIA and software/unknown
/// adapters. An explicit switch value always wins on every card.
pub fn decide_non_nvidia_hardening(
    env_override: Option<bool>,
    vendor_id: u32,
    is_software: bool,
) -> (bool, NonNvidiaHardeningReason) {
    match env_override {
        Some(true) => (true, NonNvidiaHardeningReason::ForcedOn),
        Some(false) => (false, NonNvidiaHardeningReason::ForcedOff),
        None if vendor_id == crate::hwrt_policy::NVIDIA_VENDOR_ID => {
            (false, NonNvidiaHardeningReason::DefaultOffNvidia)
        }
        None if is_software => (false, NonNvidiaHardeningReason::DefaultOffSoftware),
        None if vendor_id == 0 => (false, NonNvidiaHardeningReason::DefaultOffUnknown),
        None => (true, NonNvidiaHardeningReason::DefaultOnNonNvidia),
    }
}

static INDIRECT_SEPARATE_COUNT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static BARRIER_KEEP_INDIRECT_READS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
static NON_NVIDIA_HARDENING_RESOLVED: OnceLock<(bool, bool)> = OnceLock::new();

fn read_optional_env_bool(primary: &str, alias: &str) -> Option<bool> {
    let p = std::env::var(primary).ok();
    let a = std::env::var(alias).ok();
    let (val, bad) = parse_optional_bool(p.as_deref(), a.as_deref());
    if let Some(token) = bad {
        tracing::warn!(
            switch = primary,
            value = %token,
            "unrecognized switch value (expected 0/off or 1/on); using card default"
        );
    }
    val
}

/// Resolves and logs once per run the two non-NVIDIA stability hardening switches:
/// - `XIAOHU_INDIRECT_SEPARATE_COUNT` (alias `VICTORY_INDIRECT_SEPARATE_COUNT`)
/// - `XIAOHU_BARRIER_KEEP_INDIRECT_READS` (alias `VICTORY_BARRIER_KEEP_INDIRECT_READS`)
///
/// Called from `Host::create` once the host adapter's `vendor_id` and
/// `is_software` flag are known, before command lists are recorded.
pub fn resolve_non_nvidia_hardening(vendor_id: u32, is_software: bool) -> (bool, bool) {
    let (sep, keep) = *NON_NVIDIA_HARDENING_RESOLVED.get_or_init(|| {
        let sep_override = read_optional_env_bool(
            "XIAOHU_INDIRECT_SEPARATE_COUNT",
            "VICTORY_INDIRECT_SEPARATE_COUNT",
        );
        let keep_override = read_optional_env_bool(
            "XIAOHU_BARRIER_KEEP_INDIRECT_READS",
            "VICTORY_BARRIER_KEEP_INDIRECT_READS",
        );
        let (sep, sep_reason) = decide_non_nvidia_hardening(sep_override, vendor_id, is_software);
        let (keep, keep_reason) =
            decide_non_nvidia_hardening(keep_override, vendor_id, is_software);
        tracing::info!(
            vendor = %format!("0x{vendor_id:04x}"),
            software = is_software,
            indirect_separate_count = sep,
            indirect_separate_count_reason = sep_reason.as_str(),
            barrier_keep_indirect_reads = keep,
            barrier_keep_indirect_reads_reason = keep_reason.as_str(),
            "host device: indirect/barrier hardening (XIAOHU_INDIRECT_SEPARATE_COUNT, XIAOHU_BARRIER_KEEP_INDIRECT_READS)"
        );
        (sep, keep)
    });
    INDIRECT_SEPARATE_COUNT.store(sep, std::sync::atomic::Ordering::Release);
    BARRIER_KEEP_INDIRECT_READS.store(keep, std::sync::atomic::Ordering::Release);
    (sep, keep)
}

/// Whether split indirect dispatches avoid aliasing `pCountBuffer` with
/// `pArgumentBuffer` at the same offset (`XIAOHU_INDIRECT_SEPARATE_COUNT`:
/// default ON on cards other than NVIDIA, default OFF on NVIDIA).
#[inline(always)]
pub fn indirect_separate_count() -> bool {
    INDIRECT_SEPARATE_COUNT.load(std::sync::atomic::Ordering::Relaxed)
        || crate::roomy_card::on(crate::roomy_card::Item::SeparateCount)
}

/// Whether barrier elision preserves every transition whose target state feeds
/// the command processor or copy engine — indirect arguments, index buffers,
/// copy sources (`XIAOHU_BARRIER_KEEP_INDIRECT_READS`: default ON on cards
/// other than NVIDIA, default OFF on NVIDIA).
#[inline(always)]
pub fn barrier_keep_indirect_reads() -> bool {
    BARRIER_KEEP_INDIRECT_READS.load(std::sync::atomic::Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// XIAOHU_CMD_PREWARM (default off)
// ---------------------------------------------------------------------------

static CMD_PREWARM_ONCE: OnceLock<bool> = OnceLock::new();
static CMD_PREWARM: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn parse_cmd_prewarm_env(
    primary: Option<&std::ffi::OsStr>,
    alias: Option<&std::ffi::OsStr>,
) -> bool {
    xiaohu_core::switch::asked_either_in(
        "XIAOHU_CMD_PREWARM",
        primary,
        "VICTORY_CMD_PREWARM",
        alias,
    )
    .unwrap_or(false)
}

/// Reads, latches, and logs once per run `XIAOHU_CMD_PREWARM` (alias
/// `VICTORY_CMD_PREWARM`, default off): pre-creates and primes command
/// allocators and closed/idle command lists on `alloc_bg` during loading so
/// the first 3D frame avoids cold `list.Reset` / `CreateCommandAllocator` /
/// `CreateCommandList1` driver allocations.
pub fn init_cmd_prewarm() {
    let on = *CMD_PREWARM_ONCE.get_or_init(|| {
        let on = parse_cmd_prewarm_env(
            std::env::var_os("XIAOHU_CMD_PREWARM").as_deref(),
            std::env::var_os("VICTORY_CMD_PREWARM").as_deref(),
        );
        tracing::info!(
            on,
            "perf: pre-create and prime command allocators and command lists during loading on alloc_bg (XIAOHU_CMD_PREWARM)"
        );
        on
    });
    CMD_PREWARM.store(on, std::sync::atomic::Ordering::Release);
}

/// Whether load-time primed command allocator & command list pre-warming is
/// active (`XIAOHU_CMD_PREWARM`, default off).
#[inline(always)]
pub fn cmd_prewarm() -> bool {
    CMD_PREWARM.load(std::sync::atomic::Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// XIAOHU_HELPER_PREWARM (default off)
// ---------------------------------------------------------------------------

static HELPER_PREWARM_ONCE: OnceLock<bool> = OnceLock::new();
static HELPER_PREWARM: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn parse_helper_prewarm_env(
    primary: Option<&std::ffi::OsStr>,
    alias: Option<&std::ffi::OsStr>,
) -> bool {
    xiaohu_core::switch::asked_either_in(
        "XIAOHU_HELPER_PREWARM",
        primary,
        "VICTORY_HELPER_PREWARM",
        alias,
    )
    .unwrap_or(false)
}

/// Reads, latches, and logs once per run `XIAOHU_HELPER_PREWARM` (alias
/// `VICTORY_HELPER_PREWARM`, default off): pre-compiles lazy layer helper
/// shaders (`indirect::clamp`, `PlanePass` depth-twin PSOs, `mesh_sanitizer`,
/// active `indirect_batch` clamp, `card_ready`) and pre-creates the 16 MiB
/// raw-memory directory (`memory::Memory`) on `alloc_bg` during loading so
/// they do not stall recording threads on the first 3D frame.
pub fn init_helper_prewarm() {
    let on = *HELPER_PREWARM_ONCE.get_or_init(|| {
        let on = parse_helper_prewarm_env(
            std::env::var_os("XIAOHU_HELPER_PREWARM").as_deref(),
            std::env::var_os("VICTORY_HELPER_PREWARM").as_deref(),
        );
        tracing::info!(
            on,
            "perf: pre-compile lazy layer helper shaders and raw-memory directory during loading on alloc_bg (XIAOHU_HELPER_PREWARM)"
        );
        on
    });
    HELPER_PREWARM.store(on, std::sync::atomic::Ordering::Release);
}

/// Whether load-time layer helper shader & raw-memory directory pre-warming is
/// active (`XIAOHU_HELPER_PREWARM`, default off).
#[inline(always)]
pub fn helper_prewarm() -> bool {
    HELPER_PREWARM.load(std::sync::atomic::Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// XIAOHU_MESH_WARM_EARLY (default off; cap 64..=2048, default 640 when 1/on)
// ---------------------------------------------------------------------------

/// Default cap for `XIAOHU_MESH_WARM_EARLY=1` (covers all ~150-160 first-frame
/// mesh PSOs plus ~550-640 active scene mesh PSOs without materializing ~4,200
/// unused catalog/quad mesh PSOs into GPU shader-code VRAM).
pub const MESH_WARM_EARLY_DEFAULT_CAP: usize = 640;
pub const MESH_WARM_EARLY_MIN_CAP: usize = 64;
pub const MESH_WARM_EARLY_MAX_CAP: usize = 2048;

static MESH_WARM_EARLY_ONCE: OnceLock<usize> = OnceLock::new();
static MESH_WARM_EARLY_CAP: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

fn parse_mesh_warm_early_value(
    var: &str,
    raw: &std::ffi::OsStr,
) -> usize {
    let s = raw.to_string_lossy();
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return 0;
    }
    match word_of(trimmed) {
        Some(false) => return 0,
        Some(true) => return MESH_WARM_EARLY_DEFAULT_CAP,
        None => {}
    }
    if let Ok(n) = trimmed.parse::<usize>() {
        if n == 0 {
            return 0;
        }
        return n.clamp(MESH_WARM_EARLY_MIN_CAP, MESH_WARM_EARLY_MAX_CAP);
    }
    tracing::warn!(
        var,
        value = trimmed,
        "unrecognized switch value; leaving off (use 0, 1, or 64..=2048)"
    );
    0
}

fn parse_mesh_warm_early_env(
    primary: Option<&std::ffi::OsStr>,
    alias: Option<&std::ffi::OsStr>,
) -> usize {
    if let Some(v) = primary.filter(|v| !v.to_string_lossy().trim().is_empty()) {
        return parse_mesh_warm_early_value("XIAOHU_MESH_WARM_EARLY", v);
    }
    if let Some(v) = alias.filter(|v| !v.to_string_lossy().trim().is_empty()) {
        return parse_mesh_warm_early_value("VICTORY_MESH_WARM_EARLY", v);
    }
    0
}

/// Reads, latches, and logs once per run `XIAOHU_MESH_WARM_EARLY` (alias
/// `VICTORY_MESH_WARM_EARLY`, default off): warms only the compact early-drawn
/// non-quad mesh PSO set sequentially on one thread at startup hold end (with
/// immediate warm-list teardown and zero steady-state bind timing when
/// `XIAOHU_HITCH_EXPLAIN=0`).
pub fn init_mesh_warm_early() {
    let cap = *MESH_WARM_EARLY_ONCE.get_or_init(|| {
        let cap = parse_mesh_warm_early_env(
            std::env::var_os("XIAOHU_MESH_WARM_EARLY").as_deref(),
            std::env::var_os("VICTORY_MESH_WARM_EARLY").as_deref(),
        );
        tracing::info!(
            on = cap > 0,
            cap,
            "perf: compact sequential hold-end mesh pipeline warm-up (XIAOHU_MESH_WARM_EARLY)"
        );
        cap
    });
    MESH_WARM_EARLY_CAP.store(cap, std::sync::atomic::Ordering::Release);
}

/// Effective maximum count of early/drawn non-quad mesh PSOs warmed at startup
/// hold end (`0` = off; `XIAOHU_MESH_WARM_EARLY`, default off).
#[inline(always)]
pub fn mesh_warm_early_cap() -> usize {
    MESH_WARM_EARLY_CAP.load(std::sync::atomic::Ordering::Relaxed)
}

#[inline(always)]
pub fn mesh_warm_early() -> bool {
    mesh_warm_early_cap() > 0
}

/// The most mesh pipelines noted as drawn early and collected for the next
/// start's warm-up, at the end of the hold (`XIAOHU_MESH_WARM_EARLY`) or
/// behind it (`XIAOHU_ENTRY_BINDS`); 0 with both off.
pub(crate) fn early_mesh_cap() -> usize {
    early_mesh_cap_of(mesh_warm_early_cap(), entry_binds())
}

const fn early_mesh_cap_of(early: usize, binds: bool) -> usize {
    if early == 0 && binds { MESH_WARM_EARLY_DEFAULT_CAP } else { early }
}

#[cfg(test)]
#[test]
fn entry_binds_collects_the_usual_number_unless_the_other_switch_names_one() {
    assert_eq!(early_mesh_cap_of(0, false), 0);
    assert_eq!(early_mesh_cap_of(0, true), MESH_WARM_EARLY_DEFAULT_CAP);
    assert_eq!(early_mesh_cap_of(128, true), 128);
    assert_eq!(early_mesh_cap_of(128, false), 128);
    assert!(!entry_binds(), "off by default");
    assert!(!entry_binds_compute(), "off by default");
}

#[cfg(test)]
#[test]
fn cardmap_buf_pool_defaults_off_and_gates_on_10gb_vram() {
    use std::ffi::OsStr;
    use CardmapBufPoolReason as R;

    assert!(!cardmap_buf_pool());

    let parse = |p: Option<&str>, a: Option<&str>| {
        parse_cardmap_buf_pool_env(p.map(OsStr::new), a.map(OsStr::new))
    };

    // Unset / blank / invalid -> None -> default off on every card size.
    assert_eq!(parse(None, None), None);
    assert_eq!(parse(Some(""), Some("")), None);
    assert_eq!(parse(Some("  "), Some("  ")), None);
    assert_eq!(parse(Some("bogus"), Some("1")), None);
    assert_eq!(decide_cardmap_buf_pool(None, Some(12_288)), (false, R::DefaultOff));
    assert_eq!(decide_cardmap_buf_pool(None, Some(24_576)), (false, R::DefaultOff));
    assert_eq!(decide_cardmap_buf_pool(None, Some(8_192)), (false, R::DefaultOff));
    assert_eq!(decide_cardmap_buf_pool(None, None), (false, R::DefaultOff));

    // Explicit off via primary or alias -> ForcedOff even on 24 GB cards.
    for off in ["0", "off", "OFF", "false", " no ", " 0 "] {
        assert_eq!(parse(Some(off), None), Some(false), "primary {off:?}");
        assert_eq!(parse(None, Some(off)), Some(false), "alias {off:?}");
    }
    assert_eq!(parse(Some("0"), Some("1")), Some(false));
    assert_eq!(decide_cardmap_buf_pool(Some(false), Some(24_576)), (false, R::ForcedOff));

    // Explicit on via primary or alias -> enabled ONLY for >= 10 GB VRAM.
    for on in ["1", "on", " ON ", "true", "yes"] {
        assert_eq!(parse(Some(on), None), Some(true), "primary {on:?}");
        assert_eq!(parse(None, Some(on)), Some(true), "alias {on:?}");
    }
    assert_eq!(parse(Some("1"), Some("0")), Some(true));

    for mb in [512, 4_096, 6_144, 7_968, 8_192, ALLOC_OFF_FRAME_MIN_VRAM_MB - 1] {
        assert_eq!(
            decide_cardmap_buf_pool(Some(true), Some(mb)),
            (false, R::GatedOffUnder10Gb),
            "under-10GB card ({mb} MiB) must stay gated off"
        );
    }
    assert_eq!(
        decide_cardmap_buf_pool(Some(true), Some(0)),
        (false, R::GatedOffVramUnknown)
    );
    assert_eq!(
        decide_cardmap_buf_pool(Some(true), None),
        (false, R::GatedOffVramUnknown)
    );
    for mb in [ALLOC_OFF_FRAME_MIN_VRAM_MB, 10_067, 10_240, 12_010, 12_288, 16_384, 24_576] {
        assert_eq!(
            decide_cardmap_buf_pool(Some(true), Some(mb)),
            (true, R::EnabledVramAtLeast10Gb),
            ">= 10 GB card ({mb} MiB) must enable when asked"
        );
    }
}

#[cfg(test)]
#[test]
fn tex_obj_ahead_defaults_on_and_parses_modes_and_alias() {
    use TexObjAheadMode as M;
    let mode = |p: Option<&'static str>, a: Option<&'static str>| {
        let (asked, bad) = parse_tex_obj_ahead(p, a);
        (decide_tex_obj_ahead(asked, false).0, bad)
    };
    assert_eq!(mode(None, None), (M::PoolAndViewed, None));
    assert_eq!(mode(Some(""), Some("")), (M::PoolAndViewed, None));
    assert_eq!(mode(Some("0"), Some("1")), (M::Off, None));
    for off in ["off", "false", "no", "\"0\""] {
        assert_eq!(mode(Some(off), None), (M::Off, None), "{off:?}");
    }
    assert_eq!(mode(Some("bogus"), Some("1")), (M::Off, Some("bogus")));
    for on in ["1", " ON ", "true", "pool"] {
        assert_eq!(mode(Some(on), None), (M::PoolAndViewed, None), "{on:?}");
    }
    assert_eq!(mode(None, Some("yes")), (M::PoolAndViewed, None));
    assert_eq!(mode(Some("pool-only"), None), (M::PoolOnly, None));
    assert_eq!(mode(None, Some("POOL_ONLY")), (M::PoolOnly, None));
    assert_eq!(mode(Some("poolonly"), None), (M::PoolOnly, None));
    // Another maker's card turns off the default alone.
    assert_eq!(decide_tex_obj_ahead(None, true).0, M::Off);
    assert_eq!(decide_tex_obj_ahead(Some(M::PoolOnly), true).0, M::PoolOnly);
    assert!(!M::Off.is_enabled() && !M::Off.includes_viewed());
    assert!(M::PoolOnly.is_enabled() && !M::PoolOnly.includes_viewed());
    assert!(M::PoolAndViewed.is_enabled() && M::PoolAndViewed.includes_viewed());
}

/// What a player with an AMD or Intel card says of the two loading speed-ups of
/// 3.3.8 holds by either name, and a blank value leaves the hotfix in force.
#[cfg(test)]
#[test]
fn the_loading_speed_ups_stay_off_on_other_cards_unless_asked() {
    const CHILD: &str = "XIAOHU_TEST_LOADING_OFF";
    const PRE: [&str; 2] = ["XIAOHU_HEAP_PASS_PRERESOLVE", "VICTORY_HEAP_PASS_PRERESOLVE"];
    const TEX: [&str; 2] = ["XIAOHU_TEX_OBJ_AHEAD", "VICTORY_TEX_OBJ_AHEAD"];
    // What both switches say by each name; the card is NVIDIA's or not; on?
    let cases = [
        (None, None, false, false),
        (Some(""), None, false, false),
        (Some(" "), Some(""), false, false),
        (None, Some("0"), false, false),
        (None, Some("no"), false, false),
        (Some("false"), Some("1"), false, false),
        (None, Some("1"), false, true),
        (Some("on"), None, false, true),
        (None, None, true, true),
        (Some(""), None, true, true),
        (None, Some("0"), true, false),
    ];
    let Ok(case) = std::env::var(CHILD) else {
        let test = std::thread::current().name().unwrap().to_owned();
        for (i, (primary, alias, ..)) in cases.iter().enumerate() {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", &test]).env(CHILD, i.to_string());
            for [x, v] in [PRE, TEX] {
                child.env_remove(x).env_remove(v);
                if let Some(word) = primary {
                    child.env(x, word);
                }
                if let Some(word) = alias {
                    child.env(v, word);
                }
            }
            assert!(child.status().unwrap().success(), "case {:?}", cases[i]);
        }
        return;
    };
    let (_, _, nvidia, on) = cases[case.parse::<usize>().unwrap()];
    init_tex_obj_ahead();
    assert!(!tex_obj_ahead().is_enabled(), "not before the card is known");
    if !nvidia {
        // SAFETY: a process of this test's own, at its start.
        unsafe { non_nvidia_loading_off() };
    }
    assert_eq!(heap_pass_preresolve(), on);
    assert_eq!(resolve_tex_obj_ahead().is_enabled(), on);
    assert_eq!(tex_obj_ahead().is_enabled(), on);
}
#[cfg(test)]
#[test]
fn dlss_precreate_defaults_off_and_parses_alias() {
    use std::ffi::OsStr;

    assert!(!dlss_precreate());
    let parse = |p: Option<&str>, a: Option<&str>| {
        parse_dlss_precreate_env(p.map(OsStr::new), a.map(OsStr::new))
    };
    assert!(!parse(None, None));
    assert!(!parse(Some(""), Some("")));
    assert!(!parse(Some("0"), Some("1")));
    assert!(!parse(Some("off"), None));
    assert!(!parse(Some("false"), None));
    assert!(!parse(Some("no"), None));
    assert!(!parse(Some("bogus"), Some("1")));
    assert!(parse(Some("1"), None));
    assert!(parse(Some(" on "), None));
    assert!(parse(Some("true"), None));
    assert!(parse(None, Some("yes")));
    assert!(parse(None, Some("1")));
}

#[cfg(test)]
#[test]
fn scratch_prewarm_defaults_off_and_gates_on_10gb_vram() {
    use std::ffi::OsStr;
    use ScratchPrewarmReason as R;

    assert!(!scratch_prewarm());
    let parse = |p: Option<&str>, a: Option<&str>| {
        parse_scratch_prewarm_env(p.map(OsStr::new), a.map(OsStr::new))
    };
    assert_eq!(parse(None, None), None);
    assert_eq!(parse(Some(""), Some("")), None);
    assert_eq!(parse(Some("bogus"), Some("1")), None);
    assert_eq!(decide_scratch_prewarm(None, Some(12_288)), (false, R::DefaultOff));
    assert_eq!(decide_scratch_prewarm(None, Some(8_192)), (false, R::DefaultOff));
    assert_eq!(decide_scratch_prewarm(Some(false), Some(24_576)), (false, R::ForcedOff));
    assert_eq!(parse(Some("0"), Some("1")), Some(false));
    assert_eq!(parse(Some("1"), None), Some(true));
    assert_eq!(parse(None, Some("on")), Some(true));
    assert_eq!(
        decide_scratch_prewarm(Some(true), Some(8_192)),
        (false, R::GatedOffUnder10Gb)
    );
    assert_eq!(
        decide_scratch_prewarm(Some(true), None),
        (false, R::GatedOffVramUnknown)
    );
    assert_eq!(
        decide_scratch_prewarm(Some(true), Some(0)),
        (false, R::GatedOffVramUnknown)
    );
    assert_eq!(
        decide_scratch_prewarm(Some(true), Some(ALLOC_OFF_FRAME_MIN_VRAM_MB)),
        (true, R::EnabledVramAtLeast10Gb)
    );
    assert_eq!(
        decide_scratch_prewarm(Some(true), Some(12_010)),
        (true, R::EnabledVramAtLeast10Gb)
    );
}

#[cfg(test)]
#[test]
fn non_nvidia_hardening_defaults_on_off_nvidia_and_respects_overrides() {
    use NonNvidiaHardeningReason as R;

    // Before Host::create, both atomics default to false (matching unit-test baseline).
    assert!(!indirect_separate_count());
    assert!(!barrier_keep_indirect_reads());

    // Vendor defaults when env is unset.
    assert_eq!(
        decide_non_nvidia_hardening(None, crate::antilag2::PCI_VENDOR_AMD, false),
        (true, R::DefaultOnNonNvidia)
    );
    assert_eq!(
        decide_non_nvidia_hardening(None, crate::intelgen::PCI_VENDOR_INTEL, false),
        (true, R::DefaultOnNonNvidia)
    );
    assert_eq!(
        decide_non_nvidia_hardening(None, 0x5143, false),
        (true, R::DefaultOnNonNvidia)
    );
    assert_eq!(
        decide_non_nvidia_hardening(None, crate::hwrt_policy::NVIDIA_VENDOR_ID, false),
        (false, R::DefaultOffNvidia)
    );
    assert_eq!(
        decide_non_nvidia_hardening(None, 0x1414, true),
        (false, R::DefaultOffSoftware)
    );
    assert_eq!(
        decide_non_nvidia_hardening(None, 0, false),
        (false, R::DefaultOffUnknown)
    );

    // Explicit overrides win on every vendor, including forcing ON on NVIDIA and OFF on AMD.
    assert_eq!(
        decide_non_nvidia_hardening(Some(true), crate::hwrt_policy::NVIDIA_VENDOR_ID, false),
        (true, R::ForcedOn)
    );
    assert_eq!(
        decide_non_nvidia_hardening(Some(false), crate::antilag2::PCI_VENDOR_AMD, false),
        (false, R::ForcedOff)
    );
    assert_eq!(
        decide_non_nvidia_hardening(Some(true), 0x1414, true),
        (true, R::ForcedOn)
    );

    // Env parsing: XIAOHU_ wins over VICTORY_, blank primary falls back to alias, invalid returns None + token.
    assert_eq!(parse_optional_bool(None, None), (None, None));
    assert_eq!(parse_optional_bool(Some("  "), Some("")), (None, None));
    for off in ["0", " off ", "FALSE", "no"] {
        assert_eq!(parse_optional_bool(Some(off), None), (Some(false), None), "primary {off:?}");
        assert_eq!(parse_optional_bool(None, Some(off)), (Some(false), None), "alias {off:?}");
    }
    for on in ["1", " on ", "TRUE", "yes"] {
        assert_eq!(parse_optional_bool(Some(on), None), (Some(true), None), "primary {on:?}");
        assert_eq!(parse_optional_bool(None, Some(on)), (Some(true), None), "alias {on:?}");
    }
    assert_eq!(parse_optional_bool(Some("0"), Some("1")), (Some(false), None));
    assert_eq!(parse_optional_bool(Some("1"), Some("0")), (Some(true), None));
    assert_eq!(parse_optional_bool(Some("  "), Some("1")), (Some(true), None));
    assert_eq!(parse_optional_bool(Some("bogus"), Some("1")), (None, Some("bogus")));
}

#[cfg(test)]
#[test]
fn cmd_prewarm_defaults_off_and_parses_alias() {
    use std::ffi::OsStr;

    assert!(!cmd_prewarm());
    let parse = |p: Option<&str>, a: Option<&str>| {
        parse_cmd_prewarm_env(p.map(OsStr::new), a.map(OsStr::new))
    };
    assert!(!parse(None, None));
    assert!(!parse(Some(""), Some("")));
    assert!(!parse(Some("0"), Some("1")));
    assert!(!parse(Some("off"), Some("1")));
    assert!(!parse(Some("bogus"), Some("1")));
    assert!(parse(Some("1"), None));
    assert!(parse(Some("on"), None));
    assert!(parse(None, Some("true")));
    assert!(parse(Some(""), Some("yes")));
}

#[cfg(test)]
#[test]
fn mesh_warm_early_defaults_off_and_parses_cap_and_alias() {
    use std::ffi::OsStr;

    assert_eq!(mesh_warm_early_cap(), 0);
    assert!(!mesh_warm_early());
    let parse = |p: Option<&str>, a: Option<&str>| {
        parse_mesh_warm_early_env(p.map(OsStr::new), a.map(OsStr::new))
    };
    assert_eq!(parse(None, None), 0);
    assert_eq!(parse(Some(""), Some("")), 0);
    assert_eq!(parse(Some("0"), Some("1")), 0);
    assert_eq!(parse(Some("off"), Some("1")), 0);
    assert_eq!(parse(Some("bogus"), Some("1")), 0);
    assert_eq!(parse(Some("1"), None), MESH_WARM_EARLY_DEFAULT_CAP);
    assert_eq!(parse(None, Some("on")), MESH_WARM_EARLY_DEFAULT_CAP);
    assert_eq!(parse(Some("32"), None), MESH_WARM_EARLY_MIN_CAP);
    assert_eq!(parse(Some("256"), None), 256);
    assert_eq!(parse(None, Some("1024")), 1024);
    assert_eq!(parse(Some("9999"), None), MESH_WARM_EARLY_MAX_CAP);
    assert_eq!(parse(Some("512"), Some("128")), 512);
}

#[cfg(test)]
#[test]
fn helper_prewarm_defaults_off_and_parses_alias() {
    use std::ffi::OsStr;

    assert!(!helper_prewarm());
    let parse = |p: Option<&str>, a: Option<&str>| {
        parse_helper_prewarm_env(p.map(OsStr::new), a.map(OsStr::new))
    };
    assert!(!parse(None, None));
    assert!(!parse(Some(""), Some("")));
    assert!(!parse(Some("0"), Some("1")));
    assert!(!parse(Some("off"), Some("1")));
    assert!(!parse(Some("bogus"), Some("1")));
    assert!(parse(Some("1"), None));
    assert!(parse(Some("on"), None));
    assert!(parse(None, Some("true")));
    assert!(parse(Some(""), Some("yes")));
}

// ============================================================================
// XIAOHU_HEAP_GROW_AHEAD (default off)
// ============================================================================

/// Default active-pool usage percentage watermark (`75%`) that triggers
/// background pre-creation of one spare heap under `XIAOHU_HEAP_GROW_AHEAD`.
pub(crate) const HEAP_GROW_AHEAD_WATERMARK_DEFAULT: u64 = 75;
/// Minimum accepted percentage watermark for `XIAOHU_HEAP_GROW_AHEAD`.
pub(crate) const HEAP_GROW_AHEAD_WATERMARK_MIN: u64 = 50;
/// Maximum accepted percentage watermark for `XIAOHU_HEAP_GROW_AHEAD`.
pub(crate) const HEAP_GROW_AHEAD_WATERMARK_MAX: u64 = 95;

static HEAP_GROW_AHEAD_INIT: OnceLock<u64> = OnceLock::new();
static HEAP_GROW_AHEAD_WATERMARK_PCT: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

fn resolve_heap_grow_ahead<'a>(
    primary: Option<&'a str>,
    alias: Option<&'a str>,
) -> (u64, Option<&'a str>) {
    let pick = primary
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| alias.map(str::trim).filter(|s| !s.is_empty()));
    let Some(raw) = pick else {
        return (0, None);
    };
    match word_of(raw) {
        Some(false) => return (0, None),
        Some(true) => return (HEAP_GROW_AHEAD_WATERMARK_DEFAULT, None),
        None => {}
    }
    match raw.parse::<u64>() {
        Ok(0) => (0, None),
        Ok(pct) => (
            pct.clamp(HEAP_GROW_AHEAD_WATERMARK_MIN, HEAP_GROW_AHEAD_WATERMARK_MAX),
            None,
        ),
        Err(_) => (0, Some(raw)),
    }
}

/// Initializes `XIAOHU_HEAP_GROW_AHEAD` (alias `VICTORY_HEAP_GROW_AHEAD`,
/// default off) on the startup thread and logs its state once.
pub fn init_heap_grow_ahead() {
    let pct = *HEAP_GROW_AHEAD_INIT.get_or_init(|| {
        let primary = std::env::var("XIAOHU_HEAP_GROW_AHEAD").ok();
        let alias = std::env::var("VICTORY_HEAP_GROW_AHEAD").ok();
        let (pct, bad) = resolve_heap_grow_ahead(primary.as_deref(), alias.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                value = raw,
                "XIAOHU_HEAP_GROW_AHEAD: unrecognized value (defaulting to off; use 0, 1, or 50..=95)"
            );
        }
        tracing::info!(
            on = pct > 0,
            watermark_pct = pct,
            "perf: background watermark heap grow-ahead (XIAOHU_HEAP_GROW_AHEAD)"
        );
        pct
    });
    HEAP_GROW_AHEAD_WATERMARK_PCT.store(pct, std::sync::atomic::Ordering::Release);
}

/// Usage percentage watermark (`50..=95`, `0` = off) for `XIAOHU_HEAP_GROW_AHEAD`.
#[inline(always)]
pub fn heap_grow_ahead_watermark_pct() -> u64 {
    HEAP_GROW_AHEAD_WATERMARK_PCT.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether `XIAOHU_HEAP_GROW_AHEAD` (background watermark pre-creation of at
/// most one spare heap, pressure-gated via `cardmem`) is enabled. Default off.
#[inline(always)]
pub fn heap_grow_ahead() -> bool {
    heap_grow_ahead_watermark_pct() > 0
}

// ============================================================================
// XIAOHU_SWEEP_BUDGET (default off = 0 us)
// ============================================================================

/// Default per-frame `Host::sweep` time budget (`500 us`) when
/// `XIAOHU_SWEEP_BUDGET=1` (or `on`/`true`/`yes`).
pub(crate) const SWEEP_BUDGET_DEFAULT_US: u64 = 500;

static SWEEP_BUDGET_INIT: OnceLock<u64> = OnceLock::new();
static SWEEP_BUDGET_US: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

fn resolve_sweep_budget<'a>(
    primary: Option<&'a str>,
    alias: Option<&'a str>,
) -> (u64, Option<&'a str>) {
    let pick = primary
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| alias.map(str::trim).filter(|s| !s.is_empty()));
    let Some(raw) = pick else {
        return (0, None);
    };
    match word_of(raw) {
        Some(false) => return (0, None),
        Some(true) => return (SWEEP_BUDGET_DEFAULT_US, None),
        None => {}
    }
    match raw.parse::<u64>() {
        Ok(0) => (0, None),
        Ok(us) => (us.min(SUBMIT_SWEEP_BUDGET_MAX_US), None),
        Err(_) => (0, Some(raw)),
    }
}

/// Initializes `XIAOHU_SWEEP_BUDGET` (alias `VICTORY_SWEEP_BUDGET`,
/// default off = `0`) on the startup thread and logs its state once.
pub fn init_sweep_budget() {
    let us = *SWEEP_BUDGET_INIT.get_or_init(|| {
        let primary = std::env::var("XIAOHU_SWEEP_BUDGET").ok();
        let alias = std::env::var("VICTORY_SWEEP_BUDGET").ok();
        let (us, bad) = resolve_sweep_budget(primary.as_deref(), alias.as_deref());
        if let Some(raw) = bad {
            tracing::warn!(
                value = raw,
                "XIAOHU_SWEEP_BUDGET: unrecognized value (defaulting to off = 0 us; use 0, 1, or integer microseconds)"
            );
        }
        tracing::info!(
            on = us > 0,
            budget_us = us,
            "perf: per-frame budgeted Host::sweep (XIAOHU_SWEEP_BUDGET)"
        );
        us
    });
    SWEEP_BUDGET_US.store(us, std::sync::atomic::Ordering::Release);
}

/// Configured per-frame `Host::sweep` budget in microseconds (`0` = off).
#[inline(always)]
pub fn sweep_budget_us() -> u64 {
    SWEEP_BUDGET_US.load(std::sync::atomic::Ordering::Relaxed)
}

/// Active `Host::sweep` microsecond budget from either `XIAOHU_SWEEP_BUDGET`
/// (per-frame, preferred when non-zero) or `XIAOHU_SUBMIT_SWEEP_BUDGET`
/// (per-submit legacy fallback). Returns `0` when both are off.
#[inline(always)]
pub fn effective_sweep_budget_us() -> u64 {
    let frame_us = sweep_budget_us();
    if frame_us > 0 {
        frame_us
    } else {
        submit_sweep_budget_us()
    }
}

#[cfg(test)]
#[test]
fn heap_grow_ahead_defaults_off_and_parses_watermark_and_alias() {
    assert!(!heap_grow_ahead());
    assert_eq!(heap_grow_ahead_watermark_pct(), 0);
    assert_eq!(resolve_heap_grow_ahead(None, None), (0, None));
    assert_eq!(resolve_heap_grow_ahead(Some(""), Some("  ")), (0, None));
    for off in ["0", "off", "FALSE", "no"] {
        assert_eq!(resolve_heap_grow_ahead(Some(off), Some("1")), (0, None));
        assert_eq!(resolve_heap_grow_ahead(None, Some(off)), (0, None));
    }
    for on in ["1", "on", "TRUE", "yes"] {
        assert_eq!(
            resolve_heap_grow_ahead(Some(on), None),
            (HEAP_GROW_AHEAD_WATERMARK_DEFAULT, None)
        );
        assert_eq!(
            resolve_heap_grow_ahead(None, Some(on)),
            (HEAP_GROW_AHEAD_WATERMARK_DEFAULT, None)
        );
    }
    assert_eq!(resolve_heap_grow_ahead(Some("70"), None), (70, None));
    assert_eq!(resolve_heap_grow_ahead(None, Some("85")), (85, None));
    assert_eq!(
        resolve_heap_grow_ahead(Some("20"), None),
        (HEAP_GROW_AHEAD_WATERMARK_MIN, None)
    );
    assert_eq!(
        resolve_heap_grow_ahead(Some("99"), None),
        (HEAP_GROW_AHEAD_WATERMARK_MAX, None)
    );
    assert_eq!(
        resolve_heap_grow_ahead(Some("bogus"), Some("1")),
        (0, Some("bogus"))
    );
}

#[cfg(test)]
#[test]
fn sweep_budget_defaults_off_and_parses_bool_and_microseconds() {
    assert_eq!(sweep_budget_us(), 0);
    assert_eq!(effective_sweep_budget_us(), 0);
    assert_eq!(resolve_sweep_budget(None, None), (0, None));
    assert_eq!(resolve_sweep_budget(Some(""), Some("")), (0, None));
    for off in ["0", "off", "false", "no"] {
        assert_eq!(resolve_sweep_budget(Some(off), Some("500")), (0, None));
    }
    for on in ["1", "on", "true", "yes"] {
        assert_eq!(
            resolve_sweep_budget(Some(on), None),
            (SWEEP_BUDGET_DEFAULT_US, None)
        );
        assert_eq!(
            resolve_sweep_budget(None, Some(on)),
            (SWEEP_BUDGET_DEFAULT_US, None)
        );
    }
    assert_eq!(resolve_sweep_budget(Some("250"), None), (250, None));
    assert_eq!(resolve_sweep_budget(None, Some("750")), (750, None));
    assert_eq!(
        resolve_sweep_budget(Some("99999999"), None),
        (SUBMIT_SWEEP_BUDGET_MAX_US, None)
    );
    assert_eq!(
        resolve_sweep_budget(Some("bogus"), Some("500")),
        (0, Some("bogus"))
    );
}

static VSYNC_DIVISOR_HOLD: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_VSYNC_DIVISOR_HOLD` (alias `VICTORY_VSYNC_DIVISOR_HOLD`) on
/// the startup thread (default OFF).
///
/// When enabled and native VSync is active without tearing, frame generation,
/// or Frame Warp, holds exact integer refresh-rate divisors (`2..=4`, within
/// `0.5%` of the monitor's rational refresh rate) via `Present(k, 0)`,
/// slightly leading flip-event pacing, and bounded flip draining.
pub fn init_vsync_divisor_hold() {
    env_bool_default_off_with_alias(
        &VSYNC_DIVISOR_HOLD,
        "XIAOHU_VSYNC_DIVISOR_HOLD",
        "VICTORY_VSYNC_DIVISOR_HOLD",
        "native VSync exact refresh-divisor hold",
    );
}

#[inline]
pub fn vsync_divisor_hold() -> bool {
    VSYNC_DIVISOR_HOLD.get().copied().unwrap_or(false)
}

static FSR_KEPT_TIMER: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_FSR_KEPT_TIMER` (alias `VICTORY_FSR_KEPT_TIMER`) on the
/// startup thread (default OFF).
///
/// When enabled during FSR frame generation, schedules kept-frame deadlines
/// with bounded phase locking and paces waits with an interruptible
/// high-resolution waitable timer + bounded spin tail (`XIAOHU_FSR_KEPT_SPIN_US`)
/// and condition-variable fallback.
pub fn init_fsr_kept_timer() {
    env_bool_default_off_with_alias(
        &FSR_KEPT_TIMER,
        "XIAOHU_FSR_KEPT_TIMER",
        "VICTORY_FSR_KEPT_TIMER",
        "FSR kept-frame phase-locked interruptible high-res timer",
    );
}

#[inline]
pub fn fsr_kept_timer() -> bool {
    FSR_KEPT_TIMER.get().copied().unwrap_or(false)
}

static DEFER_EMPTY_DROPS: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_DEFER_EMPTY_DROPS` (alias `VICTORY_DEFER_EMPTY_DROPS`) on
/// the startup thread (default OFF).
///
/// When enabled, routes empty D3D12 heaps, idle upload staging arenas, and
/// completed committed RT temporary buffers through the bounded background
/// reaper queue, keeping refused overflow drops outside submission and list
/// recording locks via a thread-local release scope.
pub fn init_defer_empty_drops() {
    env_bool_default_off_with_alias(
        &DEFER_EMPTY_DROPS,
        "XIAOHU_DEFER_EMPTY_DROPS",
        "VICTORY_DEFER_EMPTY_DROPS",
        "deferred empty heap, upload arena, and RT buffer drops",
    );
}

#[inline]
pub fn defer_empty_drops() -> bool {
    DEFER_EMPTY_DROPS.get().copied().unwrap_or(false)
}

static UPLOAD_HEAP_KEEP: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_UPLOAD_HEAP_KEEP` (alias `VICTORY_UPLOAD_HEAP_KEEP`) on the
/// startup thread (default ON since 23 Dec 2026: on a PC short of memory the
/// blocks were dropped and made again on a frame thread, 20 in a burst, for
/// stutters of 0.3 to 0.9 s; `0` restores the release rules before it).
///
/// Below `alloc_bg::RAM_PREALLOC_RESERVE` (4 GiB free RAM), no empty upload
/// heap goes before 5 s without use; two stay until 15 s, one under 1 GiB free
/// (`crate::upload_keep`). At critical commit pressure two stay for 1 s and the
/// rest go at once. Above 4 GiB free RAM (5 GiB once it was in force), the
/// earlier rules hold.
pub fn init_upload_heap_keep() {
    let on = env_default_on_bool(
        &UPLOAD_HEAP_KEEP,
        "XIAOHU_UPLOAD_HEAP_KEEP",
        "VICTORY_UPLOAD_HEAP_KEEP",
    );
    tracing::info!(
        on,
        floor_mb = crate::upload_keep::FLOOR >> 20,
        hold_s = crate::upload_keep::HOLD.as_secs(),
        idle_s = crate::upload_keep::IDLE.as_secs(),
        critical_idle_s = crate::upload_keep::CRITICAL_IDLE.as_secs(),
        "perf: keep empty upload heaps that were needed lately (XIAOHU_UPLOAD_HEAP_KEEP)"
    );
}

#[inline]
pub fn upload_heap_keep() -> bool {
    UPLOAD_HEAP_KEEP.get().copied().unwrap_or(true)
}

static ALIAS_ZERO_TARGETS: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_ALIAS_ZERO_TARGETS` (alias `VICTORY_ALIAS_ZERO_TARGETS`)
/// on the startup thread (default OFF).
///
/// When enabled, a render target of the alias pool the title discards to be
/// drawn into is cleared to zero first, as the console's discard reads.
pub fn init_alias_zero_targets() {
    env_bool_default_off_with_alias(
        &ALIAS_ZERO_TARGETS,
        "XIAOHU_ALIAS_ZERO_TARGETS",
        "VICTORY_ALIAS_ZERO_TARGETS",
        "zero alias-pool render targets discarded to be drawn into",
    );
}

#[inline]
pub fn alias_zero_targets() -> bool {
    ALIAS_ZERO_TARGETS.get().copied().unwrap_or(false)
}

#[cfg(test)]
#[test]
fn alias_zero_targets_switch_defaults_off_and_inits_on_startup() {
    startup_test::check(
        "XIAOHU_ALIAS_ZERO_TARGETS",
        init_alias_zero_targets,
        alias_zero_targets,
    );
}

static ALIAS_LISTS_LET_GO: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_ALIAS_LISTS_LET_GO` (alias `VICTORY_ALIAS_LISTS_LET_GO`)
/// on the startup thread (default OFF).
///
/// When enabled, a title list recorded long ago and never submitted that
/// names textures of an alias pool the title has replaced and released lets
/// go of them, and with them of the pool's heap (`crate::list`).
pub fn init_alias_lists_let_go() {
    env_bool_default_off_with_alias(
        &ALIAS_LISTS_LET_GO,
        "XIAOHU_ALIAS_LISTS_LET_GO",
        "VICTORY_ALIAS_LISTS_LET_GO",
        "recordings never submitted let go of a replaced alias pool",
    );
}

#[inline]
pub fn alias_lists_let_go() -> bool {
    ALIAS_LISTS_LET_GO.get().copied().unwrap_or(false)
}

#[cfg(test)]
#[test]
fn alias_lists_let_go_switch_defaults_off_and_inits_on_startup() {
    startup_test::check(
        "XIAOHU_ALIAS_LISTS_LET_GO",
        init_alias_lists_let_go,
        alias_lists_let_go,
    );
}

static ALIAS_HDR_ISOLATE: OnceLock<bool> = OnceLock::new();

/// Resolve `XIAOHU_ALIAS_HDR_ISOLATE` (alias `VICTORY_ALIAS_HDR_ISOLATE`) on
/// the startup thread (default OFF).
///
/// When enabled during alias-pool layout, isolates cross-format 2D HDR
/// floating-point RT/UAV texture pairs with mismatched or partial guest
/// footprints without cascading detachments onto compatible smaller neighbors.
pub fn init_alias_hdr_isolate() {
    env_bool_default_off_with_alias(
        &ALIAS_HDR_ISOLATE,
        "XIAOHU_ALIAS_HDR_ISOLATE",
        "VICTORY_ALIAS_HDR_ISOLATE",
        "non-cascading cross-format HDR alias pair isolation",
    );
}

#[inline]
pub fn alias_hdr_isolate() -> bool {
    ALIAS_HDR_ISOLATE.get().copied().unwrap_or(false)
}

#[cfg(test)]
#[test]
fn p9_switches_default_off_and_init_on_startup() {
    startup_test::check(
        "XIAOHU_VSYNC_DIVISOR_HOLD",
        init_vsync_divisor_hold,
        vsync_divisor_hold,
    );
}

#[cfg(test)]
#[test]
fn fsr_kept_timer_switch_defaults_off_and_inits_on_startup() {
    startup_test::check(
        "XIAOHU_FSR_KEPT_TIMER",
        init_fsr_kept_timer,
        fsr_kept_timer,
    );
}

#[cfg(test)]
#[test]
fn defer_empty_drops_switch_defaults_off_and_inits_on_startup() {
    startup_test::check(
        "XIAOHU_DEFER_EMPTY_DROPS",
        init_defer_empty_drops,
        defer_empty_drops,
    );
}

#[cfg(test)]
#[test]
fn alias_hdr_isolate_switch_defaults_off_and_inits_on_startup() {
    startup_test::check(
        "XIAOHU_ALIAS_HDR_ISOLATE",
        init_alias_hdr_isolate,
        alias_hdr_isolate,
    );
}
