//! Indirect records in the fed graphics heap, copied and checked on the card
//! in batches (`XIAOHU_INDIRECT_BATCH_CLAMP`, alias
//! `VICTORY_INDIRECT_BATCH_CLAMP`). Unset, it is on only on a PC that has
//! recorded a GPU hang, and on Intel cards under Windows from the first start
//! ([`check_wanted`]); then the light form runs (last paragraph); `1` turns on
//! the standard form, `0`/`off`/`false`/`no` none.
//!
//! The four 4-processor hangs of 12-13 Dec stopped in an execution of draw or
//! mesh records that lie in the fed graphics heap (`crate::heapfeed`): one
//! buffer in the card's memory which the title's own culling shaders write.
//! Title memory does not see those writes, so the CPU gate
//! (`crate::indirect_gate`) cannot take such records, and a clamp pass per
//! execution (one dispatch and one global barrier before every mesh
//! execution) cost about two thirds of the frame rate.
//!
//! With the switch on, executions of draw, indexed-draw and mesh-dispatch
//! records (kinds 0, 1, 10) whose records are in the fed heap read a copy in
//! the list's device-local indirect scratch instead, made by ONE dispatch of
//! ours per stretch of the host list:
//! - A stretch opens at the first such execution after the list opened or
//!   after a barrier that orders execute-indirect after it (a title barrier
//!   group with SyncAfter EXECUTE_INDIRECT or ALL, a wait of the layer's own
//!   that does; [`ordered`]). Its dispatch is recorded right there, ahead of
//!   that execution: one compute dispatch of [`GROUPS`] groups of 64 threads
//!   over a table in the list's upload scratch, then one global barrier
//!   (compute writes -> indirect argument reads, `Wait::ClampAfter`).
//! - That execution and every later one of the stretch only add their
//!   records to the table (CPU writes into mapped upload memory, at
//!   recording; the card reads the table when the list runs, after its
//!   submission) and execute from their place in the stretch's scratch. No
//!   further GPU work for them.
//! - The stretch closes at the next barrier that orders execute-indirect, at
//!   the list's reset, when its table ([`CAPACITY`] records) or its scratch
//!   ([`SCRATCH_BYTES`]) is full, or when a record lies in another buffer.
//!
//! Ordering: a title shader that writes a record must be followed, before
//! the execution that reads it, by a barrier that orders execute-indirect
//! (else the title's own execution would race it). The last such barrier
//! before an execution stands before the stretch's dispatch (a later one
//! would have closed the stretch), and it is widened to order the dispatch's
//! compute read too (`crate::barriers` `Read::widen`). Writes from title
//! memory reach the fed heap through the copy queue ahead of the
//! submission, never inside a list. Host lists cut at waits or writes are
//! other host lists: a stretch never spans two.
//!
//! The check, per record (sane records are copied bit for bit, every word):
//! - draw / indexed draw: a zero count or zero instances is kept; a count of
//!   2^23 or more (an unfilled slot) or more than 2^26 vertex instances runs
//!   empty (both counts zero, the other words as made); an indexed draw
//!   whose indices pass the bound index buffer (the title's view) is cut to
//!   the indices the buffer has (none if it starts past them);
//! - mesh dispatch: each count at most 65,535 and at most 2^22 groups in all
//!   (D3D12's DispatchMesh limits) is kept, else all three run empty.
//!
//! What the card noted (wild records, cut ones, the tag of a program with a
//! wild one) is in the list's budget words 10..12 (`crate::host`), read at
//! the list's next submission: a WARN names the program (first 8 times).
//!
//! The light variant (`XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT`: `1` turns it on by
//! itself, `0` brings the standard form back where a recorded hang turned the
//! check on) does the same check for less card time and takes the
//! dispatch records (kind 2) of the fed heap too. In every hang report so far
//! those are the title's batch cull and nothing else (4fb41636, 9146291b,
//! 764ca63d, 87bf9e3f, 9f017d90, 3b471c12); one hang stopped in 4fb41636 with
//! the standard clamp on. Kept: at most 65,535 groups a dimension (D3D12's
//! limit) and 2^20 in all (`crate::indirect`'s bound of one dispatch; the
//! cull's own records are (x, 1, 1)). The first wild record is said once with
//! its program, address and counts ("a wild record was stopped").

use std::ffi::OsStr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::HostList;

/// Records one stretch's table holds: [`GROUPS`] groups of 64 threads.
pub(crate) const CAPACITY: u32 = 512;
/// The dispatch's thread groups (64 threads each, one a record).
pub(crate) const GROUPS: u32 = CAPACITY / 64;
/// Words of the table's header (word 0: the records in the table).
pub(crate) const HEADER_WORDS: u32 = 4;
/// Words of one table entry: source word, destination word,
/// kind | stride words << 4, index limit, program tag.
pub(crate) const ENTRY_WORDS: u32 = 5;
/// Bytes of one stretch's table in the list's upload scratch.
pub(crate) const TABLE_BYTES: u64 = ((HEADER_WORDS + CAPACITY * ENTRY_WORDS) * 4) as u64;
/// Bytes of one stretch's place in the list's indirect scratch.
pub(crate) const SCRATCH_BYTES: u64 = 16 * 1024;

/// Records one light-mode stretch's table holds (`XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT`):
/// 4x standard capacity so large draw lists never split mid-pass.
pub(crate) const LIGHT_CAPACITY: u32 = 2048;
/// Thread groups for an in-list light dispatch (256 threads, grid-stride loop up to [`LIGHT_CAPACITY`]).
pub(crate) const LIGHT_GROUPS: u32 = 4;
/// Threads launched by an in-list light dispatch (`LIGHT_GROUPS * 64`).
#[cfg(test)]
pub(crate) const LIGHT_THREADS: u32 = LIGHT_GROUPS * 64;
/// Maximum thread groups for a prelude light dispatch (`32 * 64 == LIGHT_CAPACITY`).
pub(crate) const LIGHT_MAX_PRELUDE_GROUPS: u32 = LIGHT_CAPACITY / 64;
/// Words of a light table's `uint4` header (word 0: record count).
pub(crate) const LIGHT_HEADER_WORDS: u32 = 4;
/// Words of one light table `uint4` entry:
/// `[src_word, dst_word | (kind << 16) | (stride_words << 20), limit, tag]`.
pub(crate) const LIGHT_ENTRY_WORDS: u32 = 4;
/// Bytes of one light stretch's table in the list's upload scratch (32,784 B).
#[cfg(test)]
pub(crate) const LIGHT_TABLE_BYTES: u64 = ((LIGHT_HEADER_WORDS + LIGHT_CAPACITY * LIGHT_ENTRY_WORDS) * 4) as u64;
/// Bytes of one light stretch's place in the list's indirect scratch (matches
/// `HostList::indirect_scratch`'s 64 KiB minimum allocation -> 0 extra VRAM).
pub(crate) const LIGHT_SCRATCH_BYTES: u64 = 64 * 1024;
/// The most records one execution may have to be taken (with a count
/// buffer the title may ask for many and count a few).
pub(crate) const MOST_PER_EXECUTION: u32 = 64;
/// The most words a record may have (the stride's field in an entry).
const MOST_STRIDE_WORDS: u32 = 255;
/// No index limit (draws, mesh dispatches, unknown index views).
pub(crate) const NO_LIMIT: u32 = u32::MAX;
/// Budget words of the list (`HostList::budget`) the dispatch notes into:
/// wild records, records cut to the index buffer, the largest tag of a
/// program with a wild record.
#[cfg(test)]
pub(crate) const NOTE_WORDS: [u32; 3] = [10, 11, 12];

/// Vertices or indices an instance from which a record is an unfilled slot.
#[cfg(test)]
pub(crate) const MOST_DRAW: u32 = crate::indirect_gate::MOST_DRAW;
/// Vertex instances above which a draw record runs empty.
#[cfg(test)]
pub(crate) const MOST_VERTEX_INSTANCES: u32 = 1 << 26;
/// Groups of one dimension of a mesh dispatch (D3D12).
#[cfg(test)]
pub(crate) const MOST_MESH_A_DIM: u32 = crate::indirect_gate::MOST_MESH_GROUPS_A_DIM;
/// Groups of a mesh dispatch in all (D3D12).
#[cfg(test)]
pub(crate) const MOST_MESH: u32 = 1 << 22;

/// Groups of a dispatch in all ([`crate::indirect`]'s bound of one dispatch).
#[cfg(test)]
pub(crate) const MOST_DISPATCH: u32 = 1 << 20;

/// Records of a light stretch opened by a dispatch: a compute list has a few
/// records between two barriers, so its table and scratch place are small.
pub(crate) const SMALL_CAPACITY: u32 = 64;
/// Bytes of such a stretch's place in the list's indirect scratch.
pub(crate) const SMALL_SCRATCH_BYTES: u64 = 1024;

/// Words of the shared notes that hold the first wild record of the run: the
/// claim, then kind, source word, the three counts as made, the program's tag,
/// and whether all of them are there.
pub(crate) const FIRST_WORDS: [u32; 8] = [16, 17, 18, 19, 20, 21, 22, 23];

/// Word of the shared notes that counts sane mesh and compute dispatches of
/// more than one group in y or z, run as made. The title's culls make (x, 1, 1),
/// so many of these say which bound could be tighter, and a few are old bytes.
pub(crate) const FLAT_WORD: u32 = 13;

const DRAW: u32 = 0;
const INDEXED: u32 = 1;
const DISPATCH: u32 = 2;
const MESH: u32 = 10;

pub(crate) const SOURCE: &str = r#"
cbuffer Batch : register(b0) {
    uint capacity;
    uint unused1;
    uint unused2;
    uint unused3;
    uint unused4;
    uint unused5;
};
// The fed graphics heap, as words.
StructuredBuffer<uint> src : register(t0);
// Word 0: the records in the table; from word 4 on, 5 words a record.
StructuredBuffer<uint> table : register(t1);
// The stretch's place in the list's indirect scratch.
RWStructuredBuffer<uint> dst : register(u0);
// The list's budget words: 10 wild, 11 cut, 12 a wild one's program tag.
RWStructuredBuffer<uint> notes : register(u1);
static const uint MOST_DRAW = 8388608u;
static const uint MOST_VERTEX_INSTANCES = 67108864u;
static const uint MOST_MESH_A_DIM = 65535u;
static const uint MOST_MESH = 4194304u;
static const uint NO_LIMIT = 4294967295u;
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint n = min(table[0], capacity);
    if (id.x >= n) {
        return;
    }
    uint e = 4u + id.x * 5u;
    uint s = table[e];
    uint d = table[e + 1u];
    uint ks = table[e + 2u];
    uint limit = table[e + 3u];
    uint tag = table[e + 4u];
    uint kind = ks & 15u;
    uint words = ks >> 4;
    uint a = src[s];
    uint b = src[s + 1u];
    uint c = src[s + 2u];
    uint verdict = 0u;
    uint first_copied;
    if (kind == 10u) {
        bool ok = a <= MOST_MESH_A_DIM && b <= MOST_MESH_A_DIM && c <= MOST_MESH_A_DIM;
        // a * b fits 32 bits (65535^2 < 2^32); a * b * c <= 2^22 as a * b <= 2^22 / c.
        if (ok && c != 0u) {
            ok = a * b <= MOST_MESH / c;
        }
        if (!ok) {
            a = 0u;
            b = 0u;
            c = 0u;
            verdict = 1u;
        }
        dst[d + 2u] = c;
        first_copied = 3u;
    } else {
        if (a != 0u && b != 0u) {
            if (a >= MOST_DRAW || b > MOST_VERTEX_INSTANCES / a) {
                a = 0u;
                b = 0u;
                verdict = 1u;
            } else if (kind == 1u && limit != NO_LIMIT) {
                // Word 2: the first index.
                if (c >= limit) {
                    a = 0u;
                    verdict = 2u;
                } else if (a > limit - c) {
                    a = limit - c;
                    verdict = 2u;
                }
            }
        }
        first_copied = 2u;
    }
    dst[d] = a;
    dst[d + 1u] = b;
    for (uint k = first_copied; k < words; k++) {
        dst[d + k] = src[s + k];
    }
    uint was;
    if (verdict == 1u) {
        InterlockedAdd(notes[10], 1u, was);
        InterlockedMax(notes[12], tag, was);
    } else if (verdict == 2u) {
        InterlockedAdd(notes[11], 1u, was);
    }
}
"#;

/// Light batch clamp shader (`XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT`):
/// - `StructuredBuffer<uint4>` table (1 coalesced 128-bit load per record instead of 5 scalar loads)
/// - Grid-stride loop (`grid_stride` from cbuffer) supporting up to 2,048 records per stretch in 4 groups
///   in-list or exact `ceil(n/64)` groups in a prelude command list
/// - Identical bounds check and bit-exact copy semantics to [`SOURCE`] and [`check`].
pub(crate) const LIGHT_SOURCE: &str = r#"
cbuffer Batch : register(b0) {
    uint capacity;
    uint grid_stride;
    uint unused2;
    uint unused3;
    uint unused4;
    uint unused5;
};
StructuredBuffer<uint> src : register(t0);
StructuredBuffer<uint4> table : register(t1);
RWStructuredBuffer<uint> dst : register(u0);
RWStructuredBuffer<uint> notes : register(u1);
static const uint MOST_DRAW = 8388608u;
static const uint MOST_VERTEX_INSTANCES = 67108864u;
static const uint MOST_MESH_A_DIM = 65535u;
static const uint MOST_MESH = 4194304u;
static const uint MOST_DISPATCH = 1048576u;
static const uint NO_LIMIT = 4294967295u;
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    uint n = min(table[0].x, capacity);
    uint step = max(grid_stride, 64u);
    for (uint idx = id.x; idx < n; idx += step) {
        uint4 e = table[1u + idx];
        uint s = e.x;
        uint dw = e.y;
        uint d = dw & 65535u;
        uint kind = (dw >> 16) & 15u;
        uint words = (dw >> 20) & 255u;
        uint limit = e.z;
        uint tag = e.w;
        uint a = src[s];
        uint b = src[s + 1u];
        uint c = src[s + 2u];
        uint3 made = uint3(a, b, c);
        uint verdict = 0u;
        uint first_copied;
        if (kind == 10u || kind == 2u) {
            bool ok = a <= MOST_MESH_A_DIM && b <= MOST_MESH_A_DIM && c <= MOST_MESH_A_DIM;
            if (ok && c != 0u) {
                ok = a * b <= (kind == 2u ? MOST_DISPATCH : MOST_MESH) / c;
            }
            if (!ok) {
                a = 0u;
                b = 0u;
                c = 0u;
                verdict = 1u;
            } else if (b > 1u || c > 1u) {
                verdict = 3u;
            }
            dst[d + 2u] = c;
            first_copied = 3u;
        } else {
            if (a != 0u && b != 0u) {
                if (a >= MOST_DRAW || b > MOST_VERTEX_INSTANCES / a) {
                    a = 0u;
                    b = 0u;
                    verdict = 1u;
                } else if (kind == 1u && limit != NO_LIMIT) {
                    if (c >= limit) {
                        a = 0u;
                        verdict = 2u;
                    } else if (a > limit - c) {
                        a = limit - c;
                        verdict = 2u;
                    }
                }
            }
            first_copied = 2u;
        }
        dst[d] = a;
        dst[d + 1u] = b;
        for (uint k = first_copied; k < words; k++) {
            dst[d + k] = src[s + k];
        }
        uint was;
        if (verdict == 1u) {
            InterlockedAdd(notes[10], 1u, was);
            InterlockedMax(notes[12], tag, was);
            // The first one of the run, kept for the log. The words are zero
            // until one thread claims them, so an add stores.
            uint claimed;
            InterlockedCompareExchange(notes[16], 0u, 1u, claimed);
            if (claimed == 0u) {
                InterlockedAdd(notes[17], kind, was);
                InterlockedAdd(notes[18], s, was);
                InterlockedAdd(notes[19], made.x, was);
                InterlockedAdd(notes[20], made.y, was);
                InterlockedAdd(notes[21], made.z, was);
                InterlockedAdd(notes[22], tag, was);
                InterlockedAdd(notes[23], 1u, was);
            }
        } else if (verdict == 2u) {
            InterlockedAdd(notes[11], 1u, was);
        } else if (verdict == 3u) {
            // Run as made: only counted (the title's own are (x, 1, 1)).
            InterlockedAdd(notes[13], 1u, was);
        }
    }
}
"#;

/// How the batch clamp switch resolved ([`decide`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// `XIAOHU_INDIRECT_BATCH_CLAMP` set to anything but an off word.
    ExplicitOn,
    /// `0`/`off`/`false`/`no`.
    ExplicitOff,
    /// Unset or blank, and this PC has recorded a GPU hang
    /// (`gpu-hang-seen.marker`, `crate::dred_after_hang`) or has an Intel card.
    AutoOn,
    /// Unset or blank, and no GPU hang recorded (or the data folder unknown).
    AutoOff,
}

/// Active batch clamp variant resolved at device creation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EffectiveMode {
    /// Disabled: raw fed-heap execution (exact legacy off path).
    Off,
    /// Standard batch clamp (`XIAOHU_INDIRECT_BATCH_CLAMP=1`, or a recorded
    /// hang with the light switch off).
    Standard,
    /// Light batch clamp (`XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT=1`, or a recorded
    /// hang with neither switch set): shared notes
    /// UAV, targeted buffer barrier on `dst`, prelude hoisting + coalescing,
    /// 2048-record `uint4` grid-stride stretches, and write-only barrier closing.
    Light,
}

/// A switch value that is set (blank counts as unset).
fn set_value(v: Option<&OsStr>) -> Option<&OsStr> {
    v.filter(|v| v.to_str().is_none_or(|s| !s.trim().is_empty()))
}

fn is_off_word(v: &OsStr) -> bool {
    v.to_str()
        .map(str::trim)
        .is_some_and(|w| ["0", "off", "false", "no"].iter().any(|o| w.eq_ignore_ascii_case(o)))
}

/// The switch value (primary, else alias; blank counts as unset) against
/// whether this PC has recorded a GPU hang (`None` = unknown = no).
fn decide(primary: Option<&OsStr>, alias: Option<&OsStr>, hang_seen: Option<bool>) -> Mode {
    match set_value(primary).or_else(|| set_value(alias)) {
        None if hang_seen == Some(true) => Mode::AutoOn,
        None => Mode::AutoOff,
        Some(v) if is_off_word(v) => Mode::ExplicitOff,
        Some(_) => Mode::ExplicitOn,
    }
}

/// What `XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT` (alias
/// `VICTORY_INDIRECT_BATCH_CLAMP_LIGHT`) says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LightAsk {
    /// Unset or blank: light where a recorded hang turned the check on.
    Unset,
    /// `auto`: light wherever the check is on, by hand too.
    Auto,
    On,
    /// `0`/`off`/`false`/`no`.
    Off,
}

fn light_ask(primary: Option<&OsStr>, alias: Option<&OsStr>) -> LightAsk {
    match set_value(primary).or_else(|| set_value(alias)) {
        None => LightAsk::Unset,
        Some(v) if v.to_str().is_some_and(|w| w.trim().eq_ignore_ascii_case("auto")) => LightAsk::Auto,
        Some(v) if is_off_word(v) => LightAsk::Off,
        Some(_) => LightAsk::On,
    }
}

/// Which form runs, from `XIAOHU_INDIRECT_BATCH_CLAMP` ([`decide`]) and
/// `XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT` ([`light_ask`]):
/// - the check set off: none, whatever the light switch says;
/// - the light switch on: light, also without a recorded hang;
/// - a recorded hang, nothing set: light;
/// - the check set on by hand, light switch unset: standard;
/// - the light switch off: standard where the check is on;
/// - the light switch `auto`: light where the check is on.
fn decide_effective(
    base_primary: Option<&OsStr>,
    base_alias: Option<&OsStr>,
    light_primary: Option<&OsStr>,
    light_alias: Option<&OsStr>,
    hang_seen: Option<bool>,
) -> (EffectiveMode, Mode, LightAsk) {
    let base = decide(base_primary, base_alias, hang_seen);
    let ask = light_ask(light_primary, light_alias);
    let eff = match (base, ask) {
        (Mode::ExplicitOff, _) => EffectiveMode::Off,
        (_, LightAsk::On) => EffectiveMode::Light,
        (Mode::AutoOff, _) => EffectiveMode::Off,
        (Mode::AutoOn, LightAsk::Unset) | (_, LightAsk::Auto) => EffectiveMode::Light,
        (Mode::ExplicitOn, LightAsk::Unset) | (_, LightAsk::Off) => EffectiveMode::Standard,
    };
    (eff, base, ask)
}

/// For the start of the log: which form runs, and why.
fn start_text(eff: EffectiveMode, base: Mode, ask: LightAsk) -> String {
    const HANG: &str = "auto: a GPU hang was recorded on this PC; delete gpu-hang-seen.marker in the data folder or set \
                        XIAOHU_INDIRECT_BATCH_CLAMP=0 to turn it off";
    match (eff, base) {
        (EffectiveMode::Off, Mode::ExplicitOff) if ask == LightAsk::On => {
            "off (XIAOHU_INDIRECT_BATCH_CLAMP set off, which also overrides XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT)".to_owned()
        }
        (EffectiveMode::Off, Mode::ExplicitOff) => "off (XIAOHU_INDIRECT_BATCH_CLAMP set off)".to_owned(),
        (EffectiveMode::Off, _) => "off (auto: no GPU hang recorded on this PC)".to_owned(),
        (EffectiveMode::Light, _) if ask == LightAsk::On => {
            "on (light form: XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT set on)".to_owned()
        }
        (EffectiveMode::Light, Mode::AutoOn) => {
            format!("on (light form, {HANG}; XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT=0 for the standard form)")
        }
        (EffectiveMode::Light, _) => {
            "on (light form: XIAOHU_INDIRECT_BATCH_CLAMP set on, XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT=auto)".to_owned()
        }
        (EffectiveMode::Standard, Mode::AutoOn) => {
            format!("on (standard form, XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT set off, {HANG})")
        }
        (EffectiveMode::Standard, _) => {
            "on (standard form: XIAOHU_INDIRECT_BATCH_CLAMP set on; XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT=1 for the light form)"
                .to_owned()
        }
    }
}

/// Whether the check runs where no switch is set: after a recorded GPU hang, and on an Intel card
/// (`intel`: under Windows) without waiting for one. A dispatch whose pipeline is not made yet is
/// left out, and on Arc, where compiling is slow, that is many in the first minutes: a count it
/// should have written is then old bytes, and a wild one stops the card.
fn check_wanted(hang_seen: Option<bool>, intel: bool) -> Option<bool> {
    if intel { Some(true) } else { hang_seen }
}

static MODE: OnceLock<EffectiveMode> = OnceLock::new();

fn effective() -> EffectiveMode {
    *MODE.get_or_init(|| {
        let hang_seen = crate::dred_after_hang::hang_seen_before();
        let intel = crate::intelgen::is_intel_host();
        let (eff, base, ask) = decide_effective(
            std::env::var_os("XIAOHU_INDIRECT_BATCH_CLAMP").as_deref(),
            std::env::var_os("VICTORY_INDIRECT_BATCH_CLAMP").as_deref(),
            std::env::var_os("XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT").as_deref(),
            std::env::var_os("VICTORY_INDIRECT_BATCH_CLAMP_LIGHT").as_deref(),
            check_wanted(hang_seen, intel),
        );
        let why = if base == Mode::AutoOn && hang_seen != Some(true) {
            "on (auto: an Intel card; XIAOHU_INDIRECT_BATCH_CLAMP=0 turns it off)".to_owned()
        } else {
            start_text(eff, base, ask)
        };
        tracing::info!(
            on = eff != EffectiveMode::Off,
            light = eff == EffectiveMode::Light,
            "perf: indirect batch clamp: {}; fed graphics heap indirect records copied and checked on the card, \
             one dispatch per stretch of a list (XIAOHU_INDIRECT_BATCH_CLAMP, XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT)",
            why
        );
        eff
    })
}

/// Whether either batch clamp variant is active (`Standard` or `Light`).
pub(crate) fn on() -> bool {
    effective() != EffectiveMode::Off
}

/// Whether the lightweight batch clamp (`XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT`) is active.
pub(crate) fn light_on() -> bool {
    effective() == EffectiveMode::Light
}

/// Whether per-list `HostList::budget` needs words 10..12 (standard mode only;
/// light mode uses its own shared notes buffer with zero per-list barriers).
pub(crate) fn uses_list_budget() -> bool {
    effective() == EffectiveMode::Standard
}

/// Resolves and logs both switches once (at device creation).
pub(crate) fn resolve() {
    effective();
}

/// Pre-compiles whichever indirect batch-clamp compute pipeline is active
/// (`XIAOHU_HELPER_PREWARM`). Does nothing and returns `false` when batch
/// clamping is off.
pub(crate) fn prewarm() -> bool {
    match effective() {
        EffectiveMode::Off => false,
        EffectiveMode::Standard => pipeline().is_some(),
        EffectiveMode::Light => light_pipeline().is_some(),
    }
}

/// `XIAOHU_INTEL_CLAMP_RESTS=1` (off), for testers with an Intel card: the light check, which runs
/// there from the first start for dispatches left out while their pipelines are made
/// ([`check_wanted`]), rests once nothing was waited for [`REST_AFTER_MS`]. Never on a PC with a
/// recorded hang: the check is there for more than that.
fn may_rest() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        crate::intelgen::parse_intel_bool("XIAOHU_INTEL_CLAMP_RESTS", "VICTORY_INTEL_CLAMP_RESTS", false)
            && crate::intelgen::is_intel_host()
            && crate::dred_after_hang::hang_seen_before() != Some(true)
    })
}

/// How long no pipeline may have waited to be made before the check rests.
const REST_AFTER_MS: u64 = 30_000;

fn rests_now() -> bool {
    /// When pipelines last waited to be made; 0: not asked yet.
    static LAST_MAKING_MS: AtomicU64 = AtomicU64::new(0);
    may_rest() && rests(&LAST_MAKING_MS, crate::pipeline::making() > 0, crate::host::now_us() / 1000)
}

fn rests(last_making_ms: &AtomicU64, making: bool, now_ms: u64) -> bool {
    let last = last_making_ms.load(Ordering::Relaxed);
    if making || last == 0 {
        last_making_ms.store(now_ms.max(1), Ordering::Relaxed);
        return false;
    }
    now_ms.saturating_sub(last) >= REST_AFTER_MS
}

#[cfg(test)]
#[test]
fn the_check_rests_only_after_a_long_time_without_pipelines_to_make() {
    let last = AtomicU64::new(0);
    assert!(!rests(&last, false, 1_000), "the first question begins the time");
    assert!(!rests(&last, false, 1_000 + REST_AFTER_MS - 1));
    assert!(rests(&last, false, 1_000 + REST_AFTER_MS));
    assert!(!rests(&last, true, 90_000), "a new place, new pipelines");
    assert!(!rests(&last, false, 90_000 + REST_AFTER_MS - 1));
    assert!(rests(&last, false, 90_000 + REST_AFTER_MS));
}

/// What the check makes of one record ([`check`]).
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Sane,
    /// Runs empty: both draw counts, or the three mesh counts, zero.
    Wild,
    /// An indexed draw's index count cut to the bound index buffer.
    Cut,
}

/// The shader's check of one record, on the CPU (the tests hold the two
/// equal): `words` from the record's start (at least 3), changed in place.
#[cfg(test)]
pub(crate) fn check(kind: u32, words: &mut [u32], limit: u32) -> Verdict {
    let (a, b, c) = (words[0], words[1], words[2]);
    if matches!(kind, MESH | DISPATCH) {
        let most = if kind == DISPATCH { MOST_DISPATCH } else { MOST_MESH };
        let ok = a <= MOST_MESH_A_DIM
            && b <= MOST_MESH_A_DIM
            && c <= MOST_MESH_A_DIM
            && u64::from(a) * u64::from(b) * u64::from(c) <= u64::from(most);
        if ok {
            return Verdict::Sane;
        }
        words[..3].fill(0);
        return Verdict::Wild;
    }
    if a == 0 || b == 0 {
        return Verdict::Sane;
    }
    if a >= MOST_DRAW || u64::from(a) * u64::from(b) > u64::from(MOST_VERTEX_INSTANCES) {
        words[0] = 0;
        words[1] = 0;
        return Verdict::Wild;
    }
    if kind == INDEXED && limit != NO_LIMIT {
        if c >= limit {
            words[0] = 0;
            return Verdict::Cut;
        }
        if a > limit - c {
            words[0] = limit - c;
            return Verdict::Cut;
        }
    }
    Verdict::Sane
}

/// Whether an execution can be taken: kind 0, 1 or 10, a stride the host
/// signature takes (4-aligned, at most 255 words), 1..=[`MOST_PER_EXECUTION`]
/// records that fit a stretch's scratch, a 4-aligned source offset, and the
/// source words addressable by 32 bits.
pub(crate) fn eligible(kind: u32, stride: u32, max: u32, src_offset: u64) -> bool {
    kind != DISPATCH && eligible_for_scratch(kind, stride, max, src_offset, SCRATCH_BYTES)
}

/// As [`eligible`], for light mode's 64 KiB scratch place, dispatches
/// (kind 2) included.
pub(crate) fn eligible_light(kind: u32, stride: u32, max: u32, src_offset: u64) -> bool {
    eligible_for_scratch(kind, stride, max, src_offset, LIGHT_SCRATCH_BYTES)
}

fn eligible_for_scratch(kind: u32, stride: u32, max: u32, src_offset: u64, scratch_bytes: u64) -> bool {
    let Some(min) = crate::indirect::min_stride(kind).filter(|_| matches!(kind, DRAW | INDEXED | DISPATCH | MESH)) else {
        return false;
    };
    if stride < min || !stride.is_multiple_of(4) || stride / 4 > MOST_STRIDE_WORDS {
        return false;
    }
    if max == 0 || max > MOST_PER_EXECUTION || !src_offset.is_multiple_of(4) {
        return false;
    }
    let bytes = u64::from(stride) * u64::from(max);
    // Checked: an overflowing `src_offset + bytes` would wrap to a small
    // offset and pass the 32-bit word-index check below.
    let Some(end) = src_offset.checked_add(bytes) else {
        return false;
    };
    bytes <= scratch_bytes && end / 4 < u64::from(u32::MAX)
}

/// The indices a bound index view of `size` bytes in `format` (DXGI) holds:
/// [`NO_LIMIT`] for a format other than 16- or 32-bit indices.
pub(crate) fn index_limit(size: u32, format: u32) -> u32 {
    const R16_UINT: u32 = 57;
    const R32_UINT: u32 = 42;
    match format {
        R16_UINT => size / 2,
        R32_UINT => size / 4,
        _ => NO_LIMIT,
    }
}

/// One table entry ([`ENTRY_WORDS`]).
pub(crate) fn entry(src_word: u32, dst_word: u32, kind: u32, stride_words: u32, limit: u32, tag: u32) -> [u32; 5] {
    [src_word, dst_word, kind | (stride_words << 4), limit, tag]
}

/// One packed `uint4` light table entry ([`LIGHT_ENTRY_WORDS`]):
/// `[src_word, dst_word | (kind << 16) | (stride_words << 20), limit, tag]`.
pub(crate) fn light_entry(src_word: u32, dst_word: u32, kind: u32, stride_words: u32, limit: u32, tag: u32) -> [u32; 4] {
    debug_assert!(dst_word <= 0xffff, "dst_word {dst_word} exceeds 16-bit scratch offset");
    debug_assert!(kind <= 0xf, "kind {kind} exceeds 4-bit field");
    debug_assert!(stride_words <= MOST_STRIDE_WORDS, "stride_words {stride_words} exceeds 8-bit field");
    [
        src_word,
        (dst_word & 0xffff) | ((kind & 0xf) << 16) | ((stride_words & 0xff) << 20),
        limit,
        tag,
    ]
}

/// A prelude-hoisted light batch clamp stretch recorded into the host list's
/// prelude command list at submission instead of mid-list.
#[derive(Clone)]
pub(crate) struct PreludeJob {
    pub(crate) src_gpu: u64,
    pub(crate) table_gpu: u64,
    pub(crate) dst: ID3D12Resource,
    pub(crate) dst_gpu: u64,
    pub(crate) records: u32,
}

/// What a light stretch has room for ([`room_for`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Room {
    records: u32,
    bytes: u64,
}

impl Room {
    fn table_bytes(self) -> u64 {
        u64::from((LIGHT_HEADER_WORDS + self.records * LIGHT_ENTRY_WORDS) * 4)
    }

    /// Thread groups of the stretch's dispatch when it is recorded in the list.
    fn groups(self) -> u32 {
        (self.records / 64).min(LIGHT_GROUPS)
    }
}

/// The room of a stretch that an execution of `max` records of `kind`, `bytes`
/// in all, opens: small for a dispatch, else a whole draw pass's.
fn room_for(kind: u32, max: u32, bytes: u64) -> Room {
    if kind == DISPATCH && max <= SMALL_CAPACITY && bytes <= SMALL_SCRATCH_BYTES {
        Room { records: SMALL_CAPACITY, bytes: SMALL_SCRATCH_BYTES }
    } else {
        Room { records: LIGHT_CAPACITY, bytes: LIGHT_SCRATCH_BYTES }
    }
}

/// Whether a barrier that orders execute-indirect ends a light stretch:
/// always when it publishes a buffer write itself; when it only has reads
/// before it (`from_buffer`: of a buffer or unknown group), if this list may
/// have written a buffer, as an earlier barrier may have published that write
/// to shader reads and this one passes it on.
pub(crate) fn ends_stretch(from_write: bool, from_buffer: bool, list_wrote: bool) -> bool {
    from_write || (from_buffer && list_wrote)
}

/// Per-list submission metadata used by [`coalesce_prelude_span`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PreludeListInfo {
    pub(crate) fed_dirty: bool,
    pub(crate) had_write_barrier: bool,
    pub(crate) ends_at_write: bool,
    pub(crate) compute: bool,
    pub(crate) pool_init: bool,
    pub(crate) repeat_syncs: bool,
    pub(crate) released: bool,
    /// Its tables lie in scratch that its own prelude copies up first
    /// (`XIAOHU_SCRATCH_ON_CARD`): an earlier prelude would read old bytes.
    pub(crate) copies_scratch: bool,
}

/// Starting from a non-released list at `start` that has prelude clamp jobs,
/// returns the exclusive end index `end > start` of consecutive lists whose
/// prelude clamp jobs can safely execute in `start`'s single prelude command
/// list (one PSO bind, back-to-back dispatches, one batched buffer barrier).
pub(crate) fn coalesce_prelude_span(
    len: usize,
    start: usize,
    mut info: impl FnMut(usize) -> PreludeListInfo,
) -> usize {
    if start >= len {
        return start;
    }
    let mut prev = info(start);
    let queue_compute = prev.compute;
    let mut end = start + 1;
    while end < len {
        if prev.fed_dirty || prev.had_write_barrier || prev.ends_at_write {
            break;
        }
        let cur = info(end);
        if cur.released || cur.compute != queue_compute || cur.pool_init || cur.repeat_syncs || cur.copies_scratch {
            break;
        }
        prev = cur;
        end += 1;
    }
    end
}

/// A host list's open stretch (in its deferred state, reset with it).
#[derive(Default)]
pub(crate) struct Stretch {
    /// The list's id when the stretch opened (`HostList::id`).
    list: u64,
    /// The source buffer, by interface pointer (the fed heap).
    src: usize,
    /// The table's CPU address (mapped upload memory), as an integer.
    table: usize,
    /// Records in the table.
    records: u32,
    /// The stretch's scratch buffer and where its place starts.
    dst: Option<ID3D12Resource>,
    dst_at: u64,
    /// Bytes of the place used.
    used: u64,
    /// Light mode: flush `table[0] = records` once on close (sequential WC writes).
    light: bool,
    /// Light mode: current open stretch is deferred to `prelude_jobs.last_mut()`.
    in_prelude: bool,
    /// Light mode: a buffer-write-ordering indirect barrier was recorded since reset.
    had_write_barrier: bool,
    /// Light mode: what the open stretch has room for.
    room: Room,
    /// Light mode: stretches hoisted to the list's prelude (kept across repeat submits).
    prelude_jobs: Vec<PreludeJob>,
}

impl Stretch {
    /// Whether `records` more records of `bytes` in all fit, from `src`, in
    /// the list of id `list` (standard mode).
    fn takes(&self, list: u64, src: usize, records: u32, bytes: u64) -> bool {
        self.dst.is_some()
            && self.list == list
            && self.src == src
            && self.records + records <= CAPACITY
            && self.used + bytes <= SCRATCH_BYTES
    }

    /// Whether `records` more records of `bytes` in all fit, from `src`, in
    /// the list of id `list` (light mode).
    fn takes_light(&self, list: u64, src: usize, records: u32, bytes: u64) -> bool {
        self.light
            && self.dst.is_some()
            && self.list == list
            && self.src == src
            && self.records + records <= self.room.records
            && self.used + bytes <= self.room.bytes
    }

    /// Closes the open stretch (flushing `table[0]` once in light mode), keeping
    /// `had_write_barrier` and `prelude_jobs` intact until list reset.
    pub(crate) fn close(&mut self) {
        if self.light && self.table != 0 {
            // SAFETY: the table's mapped header word (live until list reset);
            // written once on close so recording writes stay sequential in WC memory.
            unsafe { (self.table as *mut u32).write_volatile(self.records) };
            if self.in_prelude
                && let Some(job) = self.prelude_jobs.last_mut()
            {
                job.records = self.records;
            }
        }
        self.dst = None;
        self.records = 0;
        self.used = 0;
        self.table = 0;
        self.light = false;
        self.in_prelude = false;
    }

    /// Replaces the currently open stretch (closing any previous one first)
    /// without clearing `had_write_barrier` or `prelude_jobs`.
    fn open_light(
        &mut self,
        (list, src): (u64, usize),
        room: Room,
        table: usize,
        (dst, dst_at): (ID3D12Resource, u64),
        in_prelude: bool,
    ) {
        self.close();
        self.room = room;
        self.list = list;
        self.src = src;
        self.table = table;
        self.records = 0;
        self.dst = Some(dst);
        self.dst_at = dst_at;
        self.used = 0;
        self.light = true;
        self.in_prelude = in_prelude;
    }
}

/// A barrier that orders execute-indirect after it was recorded into
/// `list`: its open stretch closes (standard mode).
pub(crate) fn ordered(list: &HostList) {
    if on() {
        list.with_batch(Stretch::close);
    }
}

/// A buffer-write-ordering indirect barrier was recorded into `list` (light mode):
/// closes any open stretch and marks that later stretches cannot hoist to prelude.
pub(crate) fn ordered_write(list: &HostList) {
    if light_on() {
        list.with_batch(|s| {
            s.close();
            s.had_write_barrier = true;
        });
    }
}

/// Called from `HostList::close`: flushes `table[0]` for any open light stretch
/// before the command list is submitted, keeping `prelude_jobs` intact.
pub(crate) fn finish(list: &HostList) {
    if light_on() {
        list.with_batch(Stretch::close);
    }
}

/// Whether a buffer-write-ordering indirect barrier was recorded on `list`
/// since its last reset.
pub(crate) fn had_write_barrier(list: &HostList) -> bool {
    list.with_batch(|s| s.had_write_barrier)
}

/// Clones `list`'s prelude-hoisted light batch clamp jobs (if any) for submission.
pub(crate) fn prelude_jobs(list: &HostList) -> Vec<PreludeJob> {
    list.with_batch(|s| s.prelude_jobs.clone())
}

fn pipeline() -> Option<&'static crate::indirect::Clamp> {
    static P: OnceLock<Option<crate::indirect::Clamp>> = OnceLock::new();
    P.get_or_init(|| {
        let device = &crate::host::host()?.device;
        match crate::indirect::make_from(device, SOURCE) {
            Ok(c) => Some(c),
            Err(e) => {
                tracing::warn!(error = %e, "indirect batch clamp: no pipeline, fed-heap records execute as made");
                None
            }
        }
    })
    .as_ref()
}

fn light_pipeline() -> Option<&'static crate::indirect::Clamp> {
    static P: OnceLock<Option<crate::indirect::Clamp>> = OnceLock::new();
    P.get_or_init(|| {
        let device = &crate::host::host()?.device;
        match crate::indirect::make_from(device, LIGHT_SOURCE) {
            Ok(c) => Some(c),
            Err(e) => {
                tracing::warn!(error = %e, "indirect batch clamp light: no pipeline, fed-heap records execute as made");
                None
            }
        }
    })
    .as_ref()
}

/// Single device-wide 256-byte CPU-visible shared UAV (`COMMON`, `WRITE_BACK` L0)
/// for light-mode wild/cut notes: zero per-list `card_budget` transitions, zero
/// `WriteBufferImmediate`, zero `CopyBufferRegion`, and zero GPU traffic on normal
/// frames (atomics only execute when `verdict != 0`).
struct SharedNotes {
    _buffer: ID3D12Resource,
    gpu: u64,
    ptr: usize,
}

static SHARED_NOTES: OnceLock<Option<SharedNotes>> = OnceLock::new();
static LAST_SHARED_WILD: AtomicU32 = AtomicU32::new(0);
static LAST_SHARED_CUT: AtomicU32 = AtomicU32::new(0);

fn shared_notes() -> Option<&'static SharedNotes> {
    SHARED_NOTES
        .get_or_init(|| {
            let host = crate::host::host()?;
            let (buffer, data) = host.shared_buffer(crate::hostmem::Pool::Bind, 256)?;
            // SAFETY: 256 bytes of newly mapped CPU-visible write-back memory.
            let gpu = unsafe {
                std::ptr::write_bytes(data, 0, 256);
                buffer.GetGPUVirtualAddress()
            };
            if !gpu.is_multiple_of(4) {
                return None;
            }
            Some(SharedNotes { _buffer: buffer, gpu, ptr: data as usize })
        })
        .as_ref()
}

fn take_monotonic_delta(last: &AtomicU32, now: u32) -> u32 {
    let mut prev = last.load(Ordering::Relaxed);
    loop {
        let delta = now.wrapping_sub(prev);
        if delta == 0 || delta >= 0x8000_0000 {
            return 0;
        }
        match last.compare_exchange_weak(prev, now, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return delta,
            Err(actual) => prev = actual,
        }
    }
}

/// Reads light mode's shared notes buffer (two L1-cached volatile loads on normal
/// frames) and forwards any newly recorded wild/cut counts to [`noted`].
pub(crate) fn poll_shared_notes() {
    let Some(Some(notes)) = SHARED_NOTES.get() else {
        return;
    };
    let words = notes.ptr as *const u32;
    // SAFETY: 256-byte (64-word) mapped write-back buffer kept alive for device lifetime;
    // CPU never writes after init, GPU only executes aligned 32-bit atomics on verdict != 0.
    let (wild, cut) = unsafe { (words.add(10).read_volatile(), words.add(11).read_volatile()) };
    if wild == LAST_SHARED_WILD.load(Ordering::Relaxed) && cut == LAST_SHARED_CUT.load(Ordering::Relaxed) {
        return;
    }
    // The first wild record's words may land after the count: a few polls more.
    let first = if SAID.load(Ordering::Relaxed) || wild == 0 {
        None
    } else {
        // SAFETY: as above.
        let first = First::read(|w| unsafe { words.add(w as usize).read_volatile() });
        if first.is_none() && FIRST_WAITS.fetch_add(1, Ordering::Relaxed) < 64 {
            return;
        }
        first
    };
    let dw = take_monotonic_delta(&LAST_SHARED_WILD, wild);
    let dc = take_monotonic_delta(&LAST_SHARED_CUT, cut);
    if dw > 0 || dc > 0 {
        // SAFETY: as above, word 12 holds the max wild program tag.
        let tag = unsafe { words.add(12).read_volatile() };
        said(dw, dc, tag, first);
    }
}

/// The first wild record of the run, as the card noted it ([`FIRST_WORDS`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct First {
    kind: u32,
    /// Its first word, from the start of the fed heap.
    word: u32,
    /// Its first three words as made.
    made: [u32; 3],
    tag: u32,
}

impl First {
    /// `None` until all its words are there.
    fn read(word: impl Fn(u32) -> u32) -> Option<Self> {
        let [_, kind, at, x, y, z, tag, ready] = FIRST_WORDS;
        (word(ready) != 0).then(|| Self {
            kind: word(kind),
            word: word(at),
            made: [word(x), word(y), word(z)],
            tag: word(tag),
        })
    }

    /// `heap`: the title address the fed heap starts at.
    fn text(&self, heap: u64) -> String {
        let what = match self.kind {
            DRAW => "draw",
            INDEXED => "indexed draw",
            DISPATCH => "compute dispatch",
            MESH => "mesh dispatch",
            _ => "?",
        };
        let [x, y, z] = self.made;
        format!(
            "a {what} of program {:08x}, record at {:#x}, first words {x:#x} {y:#x} {z:#x}",
            self.tag,
            heap + u64::from(self.word) * 4
        )
    }
}

/// The shared notes' count of [`FLAT_WORD`] so far.
fn not_flat() -> u32 {
    match SHARED_NOTES.get() {
        // SAFETY: as in `poll_shared_notes`.
        Some(Some(notes)) => unsafe { (notes.ptr as *const u32).add(FLAT_WORD as usize).read_volatile() },
        _ => 0,
    }
}

static SAID: AtomicBool = AtomicBool::new(false);
static FIRST_WAITS: AtomicU32 = AtomicU32::new(0);

static EXECUTIONS: AtomicU64 = AtomicU64::new(0);
static RECORDS: AtomicU64 = AtomicU64::new(0);
static STRETCHES: AtomicU64 = AtomicU64::new(0);
static PRELUDE_DISPATCHES: AtomicU64 = AtomicU64::new(0);
static PRELUDE_BATCHES: AtomicU64 = AtomicU64::new(0);
/// Executions of dispatch records taken (light mode).
static DISPATCHES: AtomicU64 = AtomicU64::new(0);
/// Executions of fed-heap records that ran as made: kinds, layouts or counts
/// the clamp does not take, or no memory for a stretch.
static NOT_TAKEN: AtomicU64 = AtomicU64::new(0);
static WILD: AtomicU64 = AtomicU64::new(0);
static CUT: AtomicU64 = AtomicU64::new(0);
static WARNED: AtomicU64 = AtomicU64::new(0);

/// In `list`, the execution of `max` records of `kind`, `stride` bytes
/// apart, at `src_offset` of `src` (the fed heap): the place in the list's
/// indirect scratch it reads instead, and whether a dispatch of ours was
/// recorded ahead of it (the caller binds its pipeline and roots again).
/// `None`: not taken (old path).
pub(crate) fn take(
    list: &HostList,
    (kind, stride, max): (u32, u32, u32),
    (src, src_offset): (&ID3D12Resource, u64),
    limit: u32,
    tag: u32,
) -> Option<(ID3D12Resource, u64, bool)> {
    let taken = if light_on() {
        take_light(list, (kind, stride, max), (src, src_offset), limit, tag)
    } else {
        take_standard(list, (kind, stride, max), (src, src_offset), limit, tag)
    };
    if taken.is_none() {
        NOT_TAKEN.fetch_add(1, Ordering::Relaxed);
    } else if kind == DISPATCH {
        DISPATCHES.fetch_add(1, Ordering::Relaxed);
    }
    taken
}

fn take_standard(
    list: &HostList,
    (kind, stride, max): (u32, u32, u32),
    (src, src_offset): (&ID3D12Resource, u64),
    limit: u32,
    tag: u32,
) -> Option<(ID3D12Resource, u64, bool)> {
    use windows::core::Interface;
    if !eligible(kind, stride, max, src_offset) {
        return None;
    }
    let bytes = u64::from(stride) * u64::from(max);
    let id = list.id();
    let src_key = src.as_raw() as usize;
    let open = list.with_batch(|s| s.takes(id, src_key, max, bytes));
    let mut dispatched = false;
    if !open {
        let fresh = open_stretch(list, src)?;
        list.with_batch(|s| {
            *s = Stretch {
                list: id,
                src: src_key,
                table: fresh.0,
                records: 0,
                dst: Some(fresh.1),
                dst_at: fresh.2,
                used: 0,
                ..Default::default()
            };
        });
        dispatched = true;
        STRETCHES.fetch_add(1, Ordering::Relaxed);
    }
    let (dst, at) = list.with_batch(|s| {
        let table = s.table as *mut u32;
        let src_word = (src_offset / 4) as u32;
        let stride_words = stride / 4;
        for i in 0..max {
            let e = entry(
                src_word + i * stride_words,
                ((s.used + u64::from(i) * u64::from(stride)) / 4) as u32,
                kind,
                stride_words,
                if kind == INDEXED { limit } else { NO_LIMIT },
                tag,
            );
            let at = HEADER_WORDS + (s.records + i) * ENTRY_WORDS;
            // SAFETY: the table's mapped words, CAPACITY entries (`takes`);
            // the card reads them only after the list's submission.
            unsafe {
                for (k, w) in e.iter().enumerate() {
                    table.add(at as usize + k).write_volatile(*w);
                }
            }
        }
        s.records += max;
        // SAFETY: as above, the header's count.
        unsafe { table.write_volatile(s.records) };
        let at = s.dst_at + s.used;
        s.used += bytes;
        (s.dst.clone(), at)
    });
    EXECUTIONS.fetch_add(1, Ordering::Relaxed);
    RECORDS.fetch_add(u64::from(max), Ordering::Relaxed);
    Some((dst?, at, dispatched))
}

/// Light batch clamp (`XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT`):
/// - Pre-write/pre-barrier stretches hoist to the list's prelude (`dispatched = false`,
///   zero mid-pass compute switches, zero PSO/root invalidation, coalesced across clean lists).
/// - Post-barrier stretches run in-list with 2048-record `uint4` grid-stride dispatches,
///   a device-wide shared notes UAV (zero per-list `card_budget` barriers/copies),
///   a targeted `D3D12_BUFFER_BARRIER` on `dst` alone, and a single `table[0]` flush on close.
fn take_light(
    list: &HostList,
    (kind, stride, max): (u32, u32, u32),
    (src, src_offset): (&ID3D12Resource, u64),
    limit: u32,
    tag: u32,
) -> Option<(ID3D12Resource, u64, bool)> {
    use windows::core::Interface;
    if !eligible_light(kind, stride, max, src_offset) || rests_now() {
        return None;
    }
    let bytes = u64::from(stride) * u64::from(max);
    let id = list.id();
    let src_key = src.as_raw() as usize;
    let (open, had_write_barrier) = list.with_batch(|s| (s.takes_light(id, src_key, max, bytes), s.had_write_barrier));
    let mut dispatched = false;
    if !open {
        let room = room_for(kind, max, bytes);
        let can_prelude = !list.is_fed_dirty() && !had_write_barrier;
        if can_prelude {
            let (table, dst, dst_at, job) = open_prelude_stretch(list, src, room)?;
            list.with_batch(|s| {
                s.open_light((id, src_key), room, table, (dst, dst_at), true);
                s.prelude_jobs.push(job);
            });
        } else {
            let (table, dst, dst_at) = open_stretch_light(list, src, room)?;
            list.with_batch(|s| {
                s.open_light((id, src_key), room, table, (dst, dst_at), false);
            });
            dispatched = true;
            STRETCHES.fetch_add(1, Ordering::Relaxed);
        }
    }
    let (dst, at) = list.with_batch(|s| {
        let table = s.table as *mut u32;
        let src_word = (src_offset / 4) as u32;
        let stride_words = stride / 4;
        for i in 0..max {
            let e = light_entry(
                src_word + i * stride_words,
                ((s.used + u64::from(i) * u64::from(stride)) / 4) as u32,
                kind,
                stride_words,
                if kind == INDEXED { limit } else { NO_LIMIT },
                tag,
            );
            let at = LIGHT_HEADER_WORDS + (s.records + i) * LIGHT_ENTRY_WORDS;
            // SAFETY: mapped upload table of `room.records` uint4 entries (`takes_light`);
            // strictly sequential writes keep CPU write-combining unbroken, and `table[0]`
            // is flushed once on `Stretch::close` / `HostList::close`.
            unsafe {
                for (k, w) in e.iter().enumerate() {
                    table.add(at as usize + k).write_volatile(*w);
                }
            }
        }
        s.records += max;
        if s.in_prelude
            && let Some(job) = s.prelude_jobs.last_mut()
        {
            job.records = s.records;
        }
        let at = s.dst_at + s.used;
        s.used += bytes;
        (s.dst.clone(), at)
    });
    EXECUTIONS.fetch_add(1, Ordering::Relaxed);
    RECORDS.fetch_add(u64::from(max), Ordering::Relaxed);
    Some((dst?, at, dispatched))
}

/// Allocates a prelude-hoisted light stretch without recording any commands into `list`.
fn open_prelude_stretch(list: &HostList, src: &ID3D12Resource, room: Room) -> Option<(usize, ID3D12Resource, u64, PreludeJob)> {
    // Ensure the light pipeline and shared notes exist before diverting draws to scratch.
    let _ = light_pipeline()?;
    let _ = shared_notes()?;
    let (table_gpu, table) = list.scratch(room.table_bytes())?;
    let (dst, dst_at) = list.indirect_slot(room.bytes)?;
    // SAFETY: live D3D12 buffers.
    let (src_gpu, dst_gpu) = unsafe { (src.GetGPUVirtualAddress(), dst.GetGPUVirtualAddress() + dst_at) };
    if !src_gpu.is_multiple_of(4) || !dst_gpu.is_multiple_of(4) {
        return None;
    }
    // SAFETY: the table's mapped header word.
    unsafe { table.cast::<u32>().write_volatile(0) };
    let job = PreludeJob { src_gpu, table_gpu, dst: dst.clone(), dst_gpu, records: 0 };
    Some((table as usize, dst, dst_at, job))
}

/// Opens an in-list light stretch: shared notes UAV (no per-list `card_budget`),
/// grid-stride dispatch (4 groups over 2048 `uint4` entries, 1 over 64), and a targeted
/// `D3D12_BUFFER_BARRIER` on `dst` alone.
fn open_stretch_light(list: &HostList, src: &ID3D12Resource, room: Room) -> Option<(usize, ID3D12Resource, u64)> {
    let c = light_pipeline()?;
    let notes = shared_notes()?;
    let (table_gpu, table) = list.scratch(room.table_bytes())?;
    let (dst, dst_at) = list.indirect_slot(room.bytes)?;
    // SAFETY: live D3D12 buffers.
    let (src_gpu, dst_gpu) = unsafe { (src.GetGPUVirtualAddress(), dst.GetGPUVirtualAddress() + dst_at) };
    if !src_gpu.is_multiple_of(4) || !dst_gpu.is_multiple_of(4) {
        return None;
    }
    // SAFETY: the table's mapped header word.
    unsafe { table.cast::<u32>().write_volatile(0) };
    list.leave_mesh();
    // Barriers the layer holds back go first: the records are read here.
    crate::barriers::flush(list);
    list.note_own("layer: indirect batch clamp light (compute)");
    crate::cardzones::own(list, "layer: indirect guard");
    let constants = [room.records, room.groups() * 64, 0, 0, 0, 0];
    // SAFETY: an open list; our light root signature and pipeline; the fed heap,
    // upload table, indirect scratch, and device-wide shared notes UAV are live.
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_compute(list);
    unsafe {
        let l = &list.list;
        l.SetComputeRootSignature(&c.root);
        l.SetPipelineState(&c.pso);
        l.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
        l.SetComputeRootShaderResourceView(1, src_gpu);
        l.SetComputeRootShaderResourceView(2, table_gpu);
        l.SetComputeRootUnorderedAccessView(3, dst_gpu);
        l.SetComputeRootUnorderedAccessView(4, notes.gpu);
        l.Dispatch(room.groups(), 1, 1);
    }
    crate::barriers::clamp_after_buffer(list, &dst);
    Some((table as usize, dst, dst_at))
}

/// Records one or more prelude-hoisted light batch clamp stretches into a prelude
/// command list (`HostList::prelude_with_batch`), binding the compute pipeline once
/// and issuing a single batched `D3D12_BUFFER_BARRIER` across all unique `dst` buffers.
pub(crate) fn record_prelude(list: &ID3D12GraphicsCommandList, jobs: &[PreludeJob]) {
    use windows::core::Interface;
    let Some(c) = light_pipeline() else {
        return;
    };
    let Some(notes) = shared_notes() else {
        return;
    };
    let Ok(list7) = list.cast::<ID3D12GraphicsCommandList7>() else {
        return;
    };
    let mut dispatched = 0u64;
    let mut dsts: Vec<&ID3D12Resource> = Vec::with_capacity(jobs.len());
    // SAFETY: an open prelude list; our light pipeline, device-wide shared notes UAV,
    // and every job's fed heap, upload table, and scratch buffer live for the flight.
    unsafe {
        let mut bound = false;
        for job in jobs {
            if job.records == 0 {
                continue;
            }
            if !bound {
                list.SetComputeRootSignature(&c.root);
                list.SetPipelineState(&c.pso);
                list.SetComputeRootUnorderedAccessView(4, notes.gpu);
                bound = true;
            }
            let groups = job.records.div_ceil(64).clamp(1, LIGHT_MAX_PRELUDE_GROUPS);
            let constants = [job.records, groups * 64, 0, 0, 0, 0];
            list.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
            list.SetComputeRootShaderResourceView(1, job.src_gpu);
            list.SetComputeRootShaderResourceView(2, job.table_gpu);
            list.SetComputeRootUnorderedAccessView(3, job.dst_gpu);
            list.Dispatch(groups, 1, 1);
            dsts.push(&job.dst);
            dispatched += 1;
        }
    }
    if dispatched > 0 {
        crate::barriers::clamp_after_buffers_on(&list7, &dsts);
        PRELUDE_DISPATCHES.fetch_add(dispatched, Ordering::Relaxed);
        PRELUDE_BATCHES.fetch_add(1, Ordering::Relaxed);
    }
}

/// Opens a stretch in `list` at this point: its table (upload scratch, the
/// count zero), its place in the indirect scratch, and its dispatch and the
/// barrier behind it. The table's CPU address, the scratch and the place.
fn open_stretch(list: &HostList, src: &ID3D12Resource) -> Option<(usize, ID3D12Resource, u64)> {
    let c = pipeline()?;
    let budget = list.budget()?;
    let (table_gpu, table) = list.scratch(TABLE_BYTES)?;
    let (dst, dst_at) = list.indirect_slot(SCRATCH_BYTES)?;
    // SAFETY: live D3D12 buffers.
    let (src_gpu, dst_gpu) = unsafe { (src.GetGPUVirtualAddress(), dst.GetGPUVirtualAddress() + dst_at) };
    if !src_gpu.is_multiple_of(4) || !dst_gpu.is_multiple_of(4) || !budget.is_multiple_of(4) {
        return None;
    }
    // SAFETY: the table's first mapped word.
    unsafe { table.cast::<u32>().write_volatile(0) };
    list.leave_mesh();
    list.note_own("layer: indirect batch clamp (compute)");
    let constants = [CAPACITY, 0, 0, 0, 0, 0];
    // SAFETY: an open list; our root signature and pipeline; the fed heap,
    // the table (upload memory), the scratch place and the budget words are
    // live. The fed heap is read through the title's widened barrier, the
    // scratch written where nothing of this recording reads before.
    crate::barriers::drop_covered::work(list);
    crate::barriers::dirty_stages::mark_compute(list);
    unsafe {
        let l = &list.list;
        l.SetComputeRootSignature(&c.root);
        l.SetPipelineState(&c.pso);
        l.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
        l.SetComputeRootShaderResourceView(1, src_gpu);
        l.SetComputeRootShaderResourceView(2, table_gpu);
        l.SetComputeRootUnorderedAccessView(3, dst_gpu);
        l.SetComputeRootUnorderedAccessView(4, budget);
        l.Dispatch(GROUPS, 1, 1);
    }
    crate::barriers::clamp_after_scoped(list, &dst);
    Some((table as usize, dst, dst_at))
}

/// What the card noted for a list's last run (budget words 10..12), taken
/// at its next submission (`crate::host`), or from light mode's shared notes.
pub(crate) fn noted(wild: u32, cut: u32, tag: u32) {
    said(wild, cut, tag, None);
}

fn said(wild: u32, cut: u32, tag: u32, first: Option<First>) {
    if wild == 0 && cut == 0 {
        return;
    }
    WILD.fetch_add(u64::from(wild), Ordering::Relaxed);
    CUT.fetch_add(u64::from(cut), Ordering::Relaxed);
    if wild > 0 && !SAID.swap(true, Ordering::Relaxed) {
        let heap = crate::heapfeed::card_buffer().map_or(0, |(_, start, _)| start);
        let text = first.map_or_else(|| format!("of program {tag:08x}"), |f| f.text(heap));
        tracing::warn!(
            wild,
            "a wild record was stopped: {text}. The card would have run it until Windows reset the driver; it ran empty \
             instead (said once; the indirect batch clamp's lines count the rest)"
        );
    }
    if WARNED.fetch_add(1, Ordering::Relaxed) < 8 {
        tracing::warn!(
            "indirect batch clamp: {wild} wild record(s) in the fed graphics heap ran empty, {cut} indexed draw(s) cut to \
             their index buffer, in one list's run; a wild one was of program {tag:08x}"
        );
    }
}

/// At a device removal: what the clamp stopped before it, said once. With the
/// clamp on and nothing stopped, a wild record it takes was not the cause.
pub(crate) fn at_removal() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    let Some(mode) = MODE.get() else {
        return;
    };
    ONCE.call_once(|| {
        poll_shared_notes();
        tracing::error!(
            mode = ?mode,
            wild = WILD.load(Ordering::Relaxed),
            cut = CUT.load(Ordering::Relaxed),
            not_taken = NOT_TAKEN.load(Ordering::Relaxed),
            "indirect batch clamp at the device removal: wild records stopped, draws cut, and fed-heap executions it did \
             not take since its last line"
        );
    });
}

/// Periodic log line after the frame-rate line, with the switch on.
pub(crate) fn line(frames: f64) {
    if light_on() {
        poll_shared_notes();
    }
    let executions = EXECUTIONS.swap(0, Ordering::Relaxed);
    let records = RECORDS.swap(0, Ordering::Relaxed);
    let stretches = STRETCHES.swap(0, Ordering::Relaxed);
    let prelude_dispatches = PRELUDE_DISPATCHES.swap(0, Ordering::Relaxed);
    let prelude_batches = PRELUDE_BATCHES.swap(0, Ordering::Relaxed);
    let dispatches = DISPATCHES.swap(0, Ordering::Relaxed);
    let not_taken = NOT_TAKEN.swap(0, Ordering::Relaxed);
    if executions > 0 && frames > 0.0 {
        if light_on() {
            tracing::info!(
                "indirect batch clamp (light): {:.1} executions ({:.1} of dispatches, {:.1} more not taken), {:.1} records, \
                 {:.1} in-list + {:.1} prelude dispatches ({:.1} prelude batches) a frame ({} wild, {} cut so far;                  {} sane with y or z over 1)",
                executions as f64 / frames,
                dispatches as f64 / frames,
                not_taken as f64 / frames,
                records as f64 / frames,
                stretches as f64 / frames,
                prelude_dispatches as f64 / frames,
                prelude_batches as f64 / frames,
                WILD.load(Ordering::Relaxed),
                CUT.load(Ordering::Relaxed),
                not_flat(),
            );
        } else {
            tracing::info!(
                "indirect batch clamp: {:.1} executions, {:.1} records, {:.1} dispatches a frame ({} wild, {} cut so far)",
                executions as f64 / frames,
                records as f64 / frames,
                stretches as f64 / frames,
                WILD.load(Ordering::Relaxed),
                CUT.load(Ordering::Relaxed),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checked(kind: u32, words: [u32; 5], limit: u32) -> ([u32; 5], Verdict) {
        let mut w = words;
        let v = check(kind, &mut w, limit);
        (w, v)
    }

    #[test]
    fn sane_records_are_kept_bit_exact() {
        for (kind, words, limit) in [
            (DRAW, [3, 1, 7, 9, 0], NO_LIMIT),
            (DRAW, [MOST_DRAW - 1, 8, 1, 2, 0], NO_LIMIT),
            (DRAW, [1, MOST_VERTEX_INSTANCES, 0, 0, 0], NO_LIMIT),
            (DRAW, [0, u32::MAX, 5, 5, 0], NO_LIMIT),
            (DRAW, [u32::MAX, 0, 5, 5, 0], NO_LIMIT),
            (INDEXED, [36, 2, 100, 0xffff_fff0, 3], 136),
            (INDEXED, [36, 2, 100, 7, 3], NO_LIMIT),
            (INDEXED, [0, 2, 500, 7, 3], 136),
            (MESH, [17, 1, 1, 0xdead, 0], NO_LIMIT),
            (MESH, [65_535, 64, 1, 0, 0], NO_LIMIT),
            (MESH, [1024, 0, 0, 0, 0], NO_LIMIT),
            (MESH, [0, 65_535, 65_535, 0, 0], NO_LIMIT),
            (MESH, [2048, 2048, 1, 0, 0], NO_LIMIT),
            (DISPATCH, [1024, 1, 1, 7, 0], NO_LIMIT),
            (DISPATCH, [65_535, 1, 1, 0, 0], NO_LIMIT),
            (DISPATCH, [65_535, 0, 0, 0, 0], NO_LIMIT),
            (DISPATCH, [1024, 1024, 1, 0, 0], NO_LIMIT),
        ] {
            assert_eq!(checked(kind, words, limit), (words, Verdict::Sane), "{kind} {words:?} {limit}");
        }
    }

    #[test]
    fn wild_records_run_empty_with_only_their_counts_changed() {
        assert_eq!(checked(DRAW, [u32::MAX, u32::MAX, 7, 9, 1], NO_LIMIT), ([0, 0, 7, 9, 1], Verdict::Wild));
        assert_eq!(checked(DRAW, [MOST_DRAW, 1, 7, 9, 1], NO_LIMIT), ([0, 0, 7, 9, 1], Verdict::Wild));
        assert_eq!(checked(DRAW, [2, MOST_VERTEX_INSTANCES / 2 + 1, 7, 9, 1], NO_LIMIT), ([0, 0, 7, 9, 1], Verdict::Wild));
        assert_eq!(checked(INDEXED, [u32::MAX, u32::MAX, 3, 4, 5], 100), ([0, 0, 3, 4, 5], Verdict::Wild));
        assert_eq!(checked(MESH, [u32::MAX, u32::MAX, u32::MAX, 4, 5], NO_LIMIT), ([0, 0, 0, 4, 5], Verdict::Wild));
        assert_eq!(checked(MESH, [65_536, 1, 1, 4, 5], NO_LIMIT), ([0, 0, 0, 4, 5], Verdict::Wild));
        assert_eq!(checked(MESH, [2049, 2048, 1, 4, 5], NO_LIMIT), ([0, 0, 0, 4, 5], Verdict::Wild));
        assert_eq!(checked(MESH, [65_535, 65_535, 65_535, 0, 0], NO_LIMIT), ([0; 5], Verdict::Wild));
        assert_eq!(checked(DISPATCH, [65_536, 1, 1, 4, 5], NO_LIMIT), ([0, 0, 0, 4, 5], Verdict::Wild));
        assert_eq!(checked(DISPATCH, [1025, 1024, 1, 4, 5], NO_LIMIT), ([0, 0, 0, 4, 5], Verdict::Wild));
        // The old bytes of the memory, a float: 1.0.
        assert_eq!(checked(DISPATCH, [0x3f80_0000, 1, 1, 4, 5], NO_LIMIT), ([0, 0, 0, 4, 5], Verdict::Wild));
    }

    #[test]
    fn indexed_draws_are_cut_to_their_index_buffer() {
        // 100 indices bound: 90 from 20 cut to 80; from 100 on, none.
        assert_eq!(checked(INDEXED, [90, 2, 20, 5, 6], 100), ([80, 2, 20, 5, 6], Verdict::Cut));
        assert_eq!(checked(INDEXED, [10, 2, 100, 5, 6], 100), ([0, 2, 100, 5, 6], Verdict::Cut));
        assert_eq!(checked(INDEXED, [80, 2, 20, 5, 6], 100), ([80, 2, 20, 5, 6], Verdict::Sane));
        // Draws have no index limit.
        assert_eq!(checked(DRAW, [90, 2, 20, 5, 6], 100), ([90, 2, 20, 5, 6], Verdict::Sane));
        assert_eq!(index_limit(200, 57), 100);
        assert_eq!(index_limit(200, 42), 50);
        assert_eq!(index_limit(200, 0), NO_LIMIT);
    }

    #[test]
    fn eligibility() {
        assert!(eligible(MESH, 12, 1, 0x5bb_ac04));
        assert!(eligible(DRAW, 16, 64, 0));
        assert!(eligible(INDEXED, 20, 1, 4));
        assert!(!eligible(2, 12, 1, 0), "dispatches keep their own path");
        assert!(!eligible(MESH, 8, 1, 0), "short stride");
        assert!(!eligible(MESH, 14, 1, 0), "unaligned stride");
        assert!(!eligible(MESH, 12, 1, 2), "unaligned offset");
        assert!(!eligible(MESH, 12, 0, 0));
        assert!(!eligible(MESH, 12, MOST_PER_EXECUTION + 1, 0));
        assert!(!eligible(DRAW, 1024, 1, 0), "more words than an entry holds");
        assert!(!eligible(DRAW, 1020, 32, 0), "more bytes than a stretch's place");
        assert!(!eligible(MESH, 12, 1, 0x3_ffff_fff0), "past 32-bit words");
    }

    #[test]
    fn entries_and_layout() {
        assert_eq!(entry(1, 2, MESH, 3, NO_LIMIT, 0x899b_c578), [1, 2, 10 | (3 << 4), NO_LIMIT, 0x899b_c578]);
        assert_eq!(GROUPS * 64, CAPACITY);
        assert_eq!(TABLE_BYTES, u64::from(4u32 * (4 + 512 * 5)));
        // A full stretch of the widest records still fits its place.
        assert!(u64::from(MOST_PER_EXECUTION) * 20 <= SCRATCH_BYTES);
    }

    #[test]
    fn shader_constants_and_words_match_the_rust_check() {
        for (name, value) in [
            ("MOST_DRAW", MOST_DRAW),
            ("MOST_VERTEX_INSTANCES", MOST_VERTEX_INSTANCES),
            ("MOST_MESH_A_DIM", MOST_MESH_A_DIM),
            ("MOST_MESH", MOST_MESH),
            ("NO_LIMIT", NO_LIMIT),
        ] {
            assert!(SOURCE.contains(&format!("static const uint {name} = {value}u;")), "{name}");
        }
        assert!(SOURCE.contains(&format!("uint e = {HEADER_WORDS}u + id.x * {ENTRY_WORDS}u;")));
        for w in NOTE_WORDS {
            assert!(SOURCE.contains(&format!("notes[{w}]")), "note word {w}");
        }
        for w in 0..10 {
            assert!(!SOURCE.contains(&format!("notes[{w}]")), "the clamp's budget word {w} is not touched");
        }
    }

    #[test]
    fn shader_compiles() {
        use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
        use windows::Win32::Graphics::Direct3D::ID3DBlob;
        use windows::core::{PCSTR, s};
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        // SAFETY: static source and literals live for the call.
        let res = unsafe {
            D3DCompile(
                SOURCE.as_ptr().cast(),
                SOURCE.len(),
                PCSTR::null(),
                None,
                None,
                s!("main"),
                s!("cs_5_1"),
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        let text = errors.map(|e| {
            // SAFETY: the blob's own bytes.
            String::from_utf8_lossy(unsafe {
                std::slice::from_raw_parts(e.GetBufferPointer().cast::<u8>(), e.GetBufferSize())
            })
            .into_owned()
        });
        assert!(res.is_ok(), "batch clamp shader: {res:?} {text:?}");
    }

    #[test]
    fn intel_cards_do_not_wait_for_a_hang() {
        let o = |s: &'static str| Some(OsStr::new(s));
        for hang in [None, Some(false), Some(true)] {
            assert_eq!(check_wanted(hang, false), hang, "other cards: as recorded");
            let wanted = check_wanted(hang, true);
            assert_eq!(decide_effective(None, None, None, None, wanted).0, EffectiveMode::Light);
            assert_eq!(decide_effective(o("0"), None, None, None, wanted).0, EffectiveMode::Off);
        }
    }

    #[test]
    fn auto_mode_follows_the_gpu_hang_record() {
        let o = |s: &'static str| Some(OsStr::new(s));
        for hang in [None, Some(false), Some(true)] {
            let auto = if hang == Some(true) { Mode::AutoOn } else { Mode::AutoOff };
            assert_eq!(decide(None, None, hang), auto);
            assert_eq!(decide(o(""), o("  "), hang), auto);
            for w in ["1", "on", "TRUE", "yes", " 1 "] {
                assert_eq!(decide(o(w), None, hang), Mode::ExplicitOn, "{w:?}");
                assert_eq!(decide(None, o(w), hang), Mode::ExplicitOn, "alias {w:?}");
            }
            for w in ["0", "off", "False", "no", " 0 "] {
                assert_eq!(decide(o(w), None, hang), Mode::ExplicitOff, "{w:?}");
                assert_eq!(decide(None, o(w), hang), Mode::ExplicitOff, "alias {w:?}");
            }
            assert_eq!(decide(o("1"), o("0"), hang), Mode::ExplicitOn);
            assert_eq!(decide(o("0"), o("1"), hang), Mode::ExplicitOff);
            assert_eq!(decide(o(" "), o("0"), hang), Mode::ExplicitOff);
        }
    }

    #[test]
    fn switch_is_auto_by_hang_record_and_honors_explicit_and_alias() {
        const CASE_VAR: &str = "XIAOHU_INDIRECT_BATCH_TEST_CASE";
        const DIR_VAR: &str = "XIAOHU_INDIRECT_BATCH_TEST_DATA_DIR";
        if let Ok(case) = std::env::var(CASE_VAR) {
            if let Ok(dir) = std::env::var(DIR_VAR) {
                crate::dred_after_hang::init(std::path::Path::new(&dir));
            }
            // A recorded hang turns the light form on, the switch the standard one.
            assert_eq!(light_on(), case == "auto_on", "light, case {case}");
            let want = match case.as_str() {
                "auto_on" | "auto_on_light_off" | "one" | "word" | "primary_on_wins" | "explicit_on_no_hang"
                | "explicit_on_with_hang" => true,
                "default" | "blank" | "auto_no_hang" | "zero" | "off" | "false_word" | "no_word" | "alias_off"
                | "primary_off_wins" | "explicit_off_with_hang" => false,
                other => panic!("unexpected {CASE_VAR}={other:?}"),
            };
            assert_eq!(on(), want, "case {case}");
            return;
        }
        let home = xiaohu_core::test_home::TestHome::new("indirect_batch_auto");
        let hang_dir = home.data_dir().join("hang");
        let clean_dir = home.data_dir().join("clean");
        let record = crate::dred_after_hang::hang_seen_path(&hang_dir);
        xiaohu_core::test_home::assert_safe_write_path(&record, "gpu hang record");
        crate::dred_after_hang::write_hang_seen_for_test(&hang_dir);
        std::fs::create_dir_all(&clean_dir).expect("clean dir");
        let exe = std::env::current_exe().expect("test binary path");
        let run = |case: &str, envs: &[(&str, &str)]| {
            let mut cmd = std::process::Command::new(&exe);
            cmd.args(["--exact", "indirect_batch::tests::switch_is_auto_by_hang_record_and_honors_explicit_and_alias", "--nocapture"])
                .env(CASE_VAR, case)
                .env_remove(DIR_VAR)
                .env_remove("XIAOHU_DRED_AFTER_HANG")
                .env_remove("VICTORY_DRED_AFTER_HANG")
                .env_remove("XIAOHU_INDIRECT_BATCH_CLAMP")
                .env_remove("VICTORY_INDIRECT_BATCH_CLAMP")
                .env_remove("XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT")
                .env_remove("VICTORY_INDIRECT_BATCH_CLAMP_LIGHT");
            for &(k, v) in envs {
                cmd.env(k, v);
            }
            let out = cmd.output().expect("spawn");
            assert!(
                out.status.success(),
                "case {case}:\n{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        };
        let hang = hang_dir.to_str().expect("utf-8 test dir");
        let clean = clean_dir.to_str().expect("utf-8 test dir");
        // Data folder unknown (no dred_after_hang::init) = auto off.
        run("default", &[]);
        run("blank", &[("XIAOHU_INDIRECT_BATCH_CLAMP", " ")]);
        run("auto_no_hang", &[(DIR_VAR, clean)]);
        run("auto_on", &[(DIR_VAR, hang)]);
        run("auto_on", &[(DIR_VAR, hang), ("XIAOHU_INDIRECT_BATCH_CLAMP", "")]);
        run("auto_on", &[(DIR_VAR, hang), ("XIAOHU_DRED_AFTER_HANG", "0")]);
        run("auto_on_light_off", &[(DIR_VAR, hang), ("XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT", "0")]);
        run("explicit_on_with_hang", &[(DIR_VAR, hang), ("XIAOHU_INDIRECT_BATCH_CLAMP", "1")]);
        run("explicit_off_with_hang", &[(DIR_VAR, hang), ("XIAOHU_INDIRECT_BATCH_CLAMP", "0")]);
        run("explicit_off_with_hang", &[(DIR_VAR, hang), ("VICTORY_INDIRECT_BATCH_CLAMP", "off")]);
        run("explicit_on_no_hang", &[(DIR_VAR, clean), ("XIAOHU_INDIRECT_BATCH_CLAMP", "1")]);
        assert!(record.is_file(), "the hang record is never deleted");
        run("one", &[("XIAOHU_INDIRECT_BATCH_CLAMP", "1")]);
        run("word", &[("XIAOHU_INDIRECT_BATCH_CLAMP", "on")]);
        run("zero", &[("XIAOHU_INDIRECT_BATCH_CLAMP", "0")]);
        run("off", &[("XIAOHU_INDIRECT_BATCH_CLAMP", "off")]);
        run("false_word", &[("XIAOHU_INDIRECT_BATCH_CLAMP", "false")]);
        run("no_word", &[("XIAOHU_INDIRECT_BATCH_CLAMP", "no")]);
        run("alias_off", &[("VICTORY_INDIRECT_BATCH_CLAMP", "0")]);
        run("primary_on_wins", &[("XIAOHU_INDIRECT_BATCH_CLAMP", "1"), ("VICTORY_INDIRECT_BATCH_CLAMP", "0")]);
        run("primary_off_wins", &[("XIAOHU_INDIRECT_BATCH_CLAMP", "0"), ("VICTORY_INDIRECT_BATCH_CLAMP", "1")]);
    }

    /// The shader on a card: a table of records of every kind in a source
    /// buffer, its output against [`check`] word for word, the notes, and
    /// that table entries past the count and the source are untouched.
    #[test]
    #[ignore = "requires a D3D12 device"]
    fn batch_shader_matches_the_rust_check_on_hardware() {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
        use windows::core::Interface;

        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain device creation on the default adapter.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.expect("D3D12CreateDevice");
        let device = device.expect("device");
        let c = crate::indirect::make_from(&device, SOURCE).expect("batch pipeline");
        let make = |bytes: u64| -> (ID3D12Resource, *mut u32) {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut buf: Option<ID3D12Resource> = None;
            let mut ptr = std::ptr::null_mut();
            // SAFETY: plain creation and mapping of a CPU-visible buffer.
            unsafe {
                device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buf)
                    .expect("CreateCommittedResource");
                let b = buf.unwrap();
                b.Map(0, None, Some(&mut ptr)).expect("Map");
                std::ptr::write_bytes(ptr.cast::<u8>(), 0xAB, bytes as usize);
                (b, ptr.cast::<u32>())
            }
        };
        // (kind, stride, record words, index limit)
        let cases: Vec<(u32, u32, Vec<u32>, u32)> = vec![
            (MESH, 12, vec![17, 1, 1], NO_LIMIT),
            (MESH, 12, vec![u32::MAX, u32::MAX, u32::MAX], NO_LIMIT),
            (MESH, 12, vec![2049, 2048, 1], NO_LIMIT),
            (MESH, 16, vec![1024, 0, 0, 0x1234], NO_LIMIT),
            (DRAW, 16, vec![300, 2, 7, 11], NO_LIMIT),
            (DRAW, 16, vec![1 << 24, 1, 7, 11], NO_LIMIT),
            (DRAW, 16, vec![0, u32::MAX, 7, 11], NO_LIMIT),
            (INDEXED, 20, vec![36, 3, 99, 0xffff_fffe, 4], 1000),
            (INDEXED, 20, vec![90, 3, 20, 5, 6], 100),
            (INDEXED, 20, vec![10, 3, 100, 5, 6], 100),
            (INDEXED, 20, vec![u32::MAX, u32::MAX, 0, 0, 0], 100),
            (INDEXED, 24, vec![6, 1, 0, 0, 0, 0xcafe], NO_LIMIT),
        ];
        let (src, src_p) = make(4096);
        let (table, table_p) = make(TABLE_BYTES);
        let (dst, dst_p) = make(SCRATCH_BYTES);
        let (notes, notes_p) = make(256);
        let mut expected: Vec<(usize, Vec<u32>)> = Vec::new();
        let (mut s_word, mut d_word) = (3u32, 1u32);
        // SAFETY: writes within the mapped buffers.
        unsafe {
            std::ptr::write_bytes(notes_p, 0, 64);
            for (i, (kind, stride, words, limit)) in cases.iter().enumerate() {
                for (k, w) in words.iter().enumerate() {
                    *src_p.add(s_word as usize + k) = *w;
                }
                let e = entry(s_word, d_word, *kind, stride / 4, *limit, 0x1000 + i as u32);
                for (k, w) in e.iter().enumerate() {
                    *table_p.add((HEADER_WORDS + i as u32 * ENTRY_WORDS) as usize + k) = *w;
                }
                let mut want = words.clone();
                check(*kind, &mut want, *limit);
                expected.push((d_word as usize, want));
                s_word += stride / 4 + 1;
                d_word += stride / 4 + 2;
            }
            *table_p = cases.len() as u32;
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .expect("queue");
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("allocator");
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).expect("list");
            let constants = [CAPACITY, 0, 0, 0, 0, 0];
            list.SetComputeRootSignature(&c.root);
            list.SetPipelineState(&c.pso);
            list.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
            list.SetComputeRootShaderResourceView(1, src.GetGPUVirtualAddress());
            list.SetComputeRootShaderResourceView(2, table.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(3, dst.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(4, notes.GetGPUVirtualAddress());
            list.Dispatch(GROUPS, 1, 1);
            list.Close().expect("close");
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
            let event = CreateEventW(None, false, false, None).expect("event");
            queue.Signal(&fence, 1).expect("signal");
            fence.SetEventOnCompletion(1, event).expect("completion");
            WaitForSingleObject(event, INFINITE);
            let _ = CloseHandle(event);
            for (i, (at, want)) in expected.iter().enumerate() {
                let got: Vec<u32> = (0..want.len()).map(|k| *dst_p.add(at + k)).collect();
                assert_eq!(&got, want, "record {i}");
                // The word before and after each record is untouched.
                assert_eq!(*dst_p.add(at - 1), 0xABAB_ABAB, "before record {i}");
                assert_eq!(*dst_p.add(at + want.len()), 0xABAB_ABAB, "after record {i}");
            }
            // Wild: mesh all ones, mesh 2049x2048, draw 2^24, indexed all ones; cut: two.
            assert_eq!(*notes_p.add(10), 4, "wild");
            assert_eq!(*notes_p.add(11), 2, "cut");
            assert_eq!(*notes_p.add(12), 0x1000 + 10, "largest tag of a wild one");
            assert_eq!(*notes_p, 0, "the clamp's budget word untouched");
        }
    }

    #[test]
    fn light_entries_layout_and_eligibility() {
        assert_eq!(LIGHT_THREADS, LIGHT_GROUPS * 64);
        assert_eq!(LIGHT_MAX_PRELUDE_GROUPS * 64, LIGHT_CAPACITY);
        assert_eq!(LIGHT_TABLE_BYTES, u64::from(4u32 * (LIGHT_HEADER_WORDS + LIGHT_CAPACITY * LIGHT_ENTRY_WORDS)));
        // Max word offset inside 64 KiB scratch fits in 16 bits.
        assert!(LIGHT_SCRATCH_BYTES / 4 <= 0xffff);
        let packed = light_entry(0x1234_5678, 16_380, MESH, 255, NO_LIMIT, 0x899b_c578);
        assert_eq!(packed[0], 0x1234_5678);
        assert_eq!(packed[1] & 0xffff, 16_380);
        assert_eq!((packed[1] >> 16) & 0xf, MESH);
        assert_eq!((packed[1] >> 20) & 0xff, 255);
        assert_eq!(packed[2], NO_LIMIT);
        assert_eq!(packed[3], 0x899b_c578);

        // Light mode allows executions up to 64 KiB (standard stops at 16 KiB).
        assert!(!eligible(DRAW, 1020, 32, 0));
        assert!(eligible_light(DRAW, 1020, 32, 0));
        assert!(eligible_light(MESH, 12, 1, 0x5bb_ac04));
        assert!(eligible_light(DISPATCH, 12, 1, 0x2af_ca00), "the record of the hang with the standard clamp on");
        assert!(!eligible_light(DISPATCH, 8, 1, 0), "short stride");
        assert!(!eligible_light(DRAW, 1020, 65, 0), "past MOST_PER_EXECUTION");
    }

    #[test]
    fn eligible_refuses_src_offset_overflow() {
        // Exact non-overflowing upper boundary: `(src_offset + 16) / 4 == u32::MAX - 1`.
        let max_valid = (u64::from(u32::MAX) - 1) * 4 - 16;
        assert!(eligible(DRAW, 16, 1, max_valid));
        assert!(eligible_light(DRAW, 16, 1, max_valid));
        assert!(!eligible(DRAW, 16, 1, max_valid + 4));
        assert!(!eligible_light(DRAW, 16, 1, max_valid + 4));
        // Pre-fix, `src_offset = u64::MAX - 15` (4-aligned) + 16 wrapped to 0,
        // so `(src_offset + bytes) / 4 == 0 < u32::MAX` falsely returned true.
        let near_max = u64::MAX - 15;
        assert!(near_max.is_multiple_of(4));
        assert_eq!(near_max.wrapping_add(16) / 4, 0);
        assert!(!eligible(DRAW, 16, 1, near_max));
        assert!(!eligible_light(DRAW, 16, 1, near_max));
        assert!(!eligible(INDEXED, 20, 1, u64::MAX - 15));
        assert!(!eligible_light(INDEXED, 20, 1, u64::MAX - 15));
        assert!(!eligible(MESH, 12, 1, u64::MAX - 11));
        assert!(!eligible_light(MESH, 12, 1, u64::MAX - 11));
        assert!(!eligible(DRAW, 16, 16, u64::MAX - 255));
        assert!(!eligible_light(DRAW, 16, 16, u64::MAX - 255));
    }

    #[test]
    fn light_shader_compiles_and_matches_constants() {
        for (name, value) in [
            ("MOST_DRAW", MOST_DRAW),
            ("MOST_VERTEX_INSTANCES", MOST_VERTEX_INSTANCES),
            ("MOST_MESH_A_DIM", MOST_MESH_A_DIM),
            ("MOST_MESH", MOST_MESH),
            ("MOST_DISPATCH", MOST_DISPATCH),
            ("NO_LIMIT", NO_LIMIT),
        ] {
            assert!(LIGHT_SOURCE.contains(&format!("static const uint {name} = {value}u;")), "{name}");
        }
        assert!(LIGHT_SOURCE.contains("StructuredBuffer<uint4> table : register(t1);"));
        assert!(LIGHT_SOURCE.contains("for (uint idx = id.x; idx < n; idx += step)"));
        for w in NOTE_WORDS.into_iter().chain(FIRST_WORDS).chain([FLAT_WORD]) {
            assert!(LIGHT_SOURCE.contains(&format!("notes[{w}]")), "note word {w}");
        }
        for w in 0..10 {
            assert!(!LIGHT_SOURCE.contains(&format!("notes[{w}]")), "word {w} untouched");
        }

        use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
        use windows::Win32::Graphics::Direct3D::ID3DBlob;
        use windows::core::{PCSTR, s};
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        // SAFETY: static source and literals live for the call.
        let res = unsafe {
            D3DCompile(
                LIGHT_SOURCE.as_ptr().cast(),
                LIGHT_SOURCE.len(),
                PCSTR::null(),
                None,
                None,
                s!("main"),
                s!("cs_5_1"),
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        let text = errors.map(|e| {
            // SAFETY: the blob's own bytes.
            String::from_utf8_lossy(unsafe {
                std::slice::from_raw_parts(e.GetBufferPointer().cast::<u8>(), e.GetBufferSize())
            })
            .into_owned()
        });
        assert!(res.is_ok(), "light batch clamp shader: {res:?} {text:?}");
    }

    #[test]
    fn light_decision_table_is_light_after_a_hang_and_respects_master_off_and_alias() {
        let o = |s: &'static str| Some(OsStr::new(s));
        for hang in [None, Some(false), Some(true)] {
            // Nothing set, or `auto`: light after a hang, else none.
            let auto = if hang == Some(true) { EffectiveMode::Light } else { EffectiveMode::Off };
            assert_eq!(decide_effective(None, None, None, None, hang).0, auto);
            assert_eq!(decide_effective(None, None, o(""), o(" "), hang).0, auto);
            // The check set on by hand: the standard form, whatever was recorded.
            assert_eq!(decide_effective(o("1"), None, None, None, hang).0, EffectiveMode::Standard);
            assert_eq!(decide_effective(None, o("on"), o(" "), None, hang).0, EffectiveMode::Standard);
            assert_eq!(decide_effective(o("1"), None, o("0"), None, hang).0, EffectiveMode::Standard);
            // Off words bring the standard form back after a hang.
            let legacy = if hang == Some(true) { EffectiveMode::Standard } else { EffectiveMode::Off };
            for off in ["0", "off", "False", "no", " 0 "] {
                assert_eq!(decide_effective(None, None, o(off), None, hang).0, legacy, "{off:?}");
                assert_eq!(decide_effective(None, None, None, o(off), hang).0, legacy, "alias {off:?}");
            }
            // Light on alone (primary or alias) activates Light regardless of hang marker.
            for on_w in ["1", "on", "TRUE", "yes", " 1 "] {
                assert_eq!(decide_effective(None, None, o(on_w), None, hang).0, EffectiveMode::Light, "{on_w:?}");
                assert_eq!(decide_effective(None, None, None, o(on_w), hang).0, EffectiveMode::Light, "alias {on_w:?}");
                // Base explicit on + light on -> Light.
                assert_eq!(decide_effective(o("1"), None, o(on_w), None, hang).0, EffectiveMode::Light);
                // Base explicit off + light on -> Off (master kill switch wins).
                assert_eq!(decide_effective(o("0"), None, o(on_w), None, hang).0, EffectiveMode::Off);
                assert_eq!(decide_effective(None, o("off"), o(on_w), None, hang).0, EffectiveMode::Off);
            }
            // Light `auto` replaces the standard check and never adds one.
            assert_eq!(decide_effective(None, None, o("auto"), None, hang).0, auto);
            assert_eq!(decide_effective(None, None, None, o(" Auto "), hang).0, auto);
            assert_eq!(decide_effective(o("1"), None, o("auto"), None, hang).0, EffectiveMode::Light);
            assert_eq!(decide_effective(o("0"), None, o("auto"), None, hang).0, EffectiveMode::Off);
            // Primary light beats alias light.
            assert_eq!(decide_effective(None, None, o("0"), o("1"), hang).0, legacy);
            assert_eq!(decide_effective(None, None, o("1"), o("0"), hang).0, EffectiveMode::Light);
            assert_eq!(decide_effective(None, None, o(" "), o("1"), hang).0, EffectiveMode::Light);
        }
    }

    #[test]
    fn the_start_line_says_which_form_runs_and_why() {
        let o = |s: &'static str| Some(OsStr::new(s));
        let line = |base, light, hang| {
            let (eff, base, ask) = decide_effective(base, None, light, None, hang);
            start_text(eff, base, ask)
        };
        let hang = Some(true);
        for light in [None, o("auto")] {
            let auto = line(None, light, hang);
            assert!(auto.starts_with("on (light form, auto: a GPU hang was recorded on this PC;"), "{auto}");
            assert!(auto.contains("gpu-hang-seen.marker") && auto.contains("_LIGHT=0 for the standard form"), "{auto}");
        }
        let standard = line(None, o("0"), hang);
        assert!(standard.starts_with("on (standard form, XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT set off, auto: a GPU hang"), "{standard}");
        assert!(standard.contains("gpu-hang-seen.marker"), "{standard}");
        for hang in [Some(false), Some(true)] {
            assert!(line(o("1"), None, hang).starts_with("on (standard form: XIAOHU_INDIRECT_BATCH_CLAMP set on;"));
            assert!(line(o("1"), o("auto"), hang).starts_with("on (light form: XIAOHU_INDIRECT_BATCH_CLAMP set on,"));
            assert_eq!(line(None, o("1"), hang), "on (light form: XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT set on)");
            assert_eq!(line(o("0"), None, hang), "off (XIAOHU_INDIRECT_BATCH_CLAMP set off)");
            assert!(line(o("0"), o("1"), hang).contains("also overrides XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT"));
        }
        assert_eq!(line(None, None, Some(false)), "off (auto: no GPU hang recorded on this PC)");
        assert_eq!(line(None, o("0"), None), "off (auto: no GPU hang recorded on this PC)");
    }

    #[test]
    fn light_switch_subprocess_honors_opt_in_alias_and_master_off() {
        const CASE_VAR: &str = "XIAOHU_INDIRECT_BATCH_LIGHT_TEST_CASE";
        if let Ok(case) = std::env::var(CASE_VAR) {
            let (want_on, want_light, want_budget) = match case.as_str() {
                "default_off" | "light_zero" | "light_primary_off_wins" | "master_off_beats_light" => (false, false, false),
                "standard_only" => (true, false, true),
                "light_only" | "light_alias" | "light_with_base_on" | "light_primary_on_wins" => (true, true, false),
                other => panic!("unexpected {CASE_VAR}={other:?}"),
            };
            assert_eq!(on(), want_on, "on() case {case}");
            assert_eq!(light_on(), want_light, "light_on() case {case}");
            assert_eq!(uses_list_budget(), want_budget, "uses_list_budget() case {case}");
            return;
        }
        let exe = std::env::current_exe().expect("test binary path");
        let run = |case: &str, envs: &[(&str, &str)]| {
            let mut cmd = std::process::Command::new(&exe);
            cmd.args(["--exact", "indirect_batch::tests::light_switch_subprocess_honors_opt_in_alias_and_master_off", "--nocapture"])
                .env(CASE_VAR, case)
                .env_remove("XIAOHU_INDIRECT_BATCH_CLAMP")
                .env_remove("VICTORY_INDIRECT_BATCH_CLAMP")
                .env_remove("XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT")
                .env_remove("VICTORY_INDIRECT_BATCH_CLAMP_LIGHT");
            for &(k, v) in envs {
                cmd.env(k, v);
            }
            let out = cmd.output().expect("spawn");
            assert!(
                out.status.success(),
                "case {case}:\n{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run("default_off", &[]);
        run("light_zero", &[("XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT", "0")]);
        run("standard_only", &[("XIAOHU_INDIRECT_BATCH_CLAMP", "1")]);
        run("light_only", &[("XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT", "1")]);
        run("light_alias", &[("VICTORY_INDIRECT_BATCH_CLAMP_LIGHT", "on")]);
        run("light_with_base_on", &[("XIAOHU_INDIRECT_BATCH_CLAMP", "1"), ("XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT", "1")]);
        run("master_off_beats_light", &[("XIAOHU_INDIRECT_BATCH_CLAMP", "0"), ("XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT", "1")]);
        run("light_primary_off_wins", &[("XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT", "0"), ("VICTORY_INDIRECT_BATCH_CLAMP_LIGHT", "1")]);
        run("light_primary_on_wins", &[("XIAOHU_INDIRECT_BATCH_CLAMP_LIGHT", "1"), ("VICTORY_INDIRECT_BATCH_CLAMP_LIGHT", "0")]);
    }

    #[test]
    fn stretch_close_flushes_light_header_once_and_preserves_barrier_flag() {
        let mut backing = [0xDEAD_BEEFu32; 8];
        let mut s = Stretch {
            list: 7,
            src: 0x1000,
            table: backing.as_mut_ptr() as usize,
            records: 37,
            dst: None,
            dst_at: 0,
            used: 444,
            light: true,
            in_prelude: false,
            had_write_barrier: true,
            room: Room::default(),
            prelude_jobs: Vec::new(),
        };
        s.close();
        assert_eq!(backing[0], 37, "close flushes final record count to table[0]");
        assert_eq!(backing[1], 0xDEAD_BEEF, "words past header untouched");
        assert!(s.had_write_barrier, "close preserves had_write_barrier until list reset");
        assert_eq!(s.records, 0);
        assert_eq!(s.table, 0);
        assert!(!s.light);
    }

    #[test]
    fn a_dispatch_opens_a_small_stretch_and_draws_a_whole_one() {
        let small = room_for(DISPATCH, 1, 12);
        assert_eq!(small, Room { records: 64, bytes: 1024 });
        assert_eq!((small.groups(), small.table_bytes()), (1, 16 + 64 * 16));
        let whole = Room { records: LIGHT_CAPACITY, bytes: LIGHT_SCRATCH_BYTES };
        assert_eq!((whole.groups(), whole.table_bytes()), (LIGHT_GROUPS, LIGHT_TABLE_BYTES));
        for kind in [DRAW, INDEXED, MESH] {
            assert_eq!(room_for(kind, 1, 12), whole);
        }
        // The first execution always fits the stretch it opens.
        assert_eq!(room_for(DISPATCH, 64, 64 * 1020), whole);
        assert!(64 * 1020 <= LIGHT_SCRATCH_BYTES);
        // Without room, nothing is taken into it (a closed stretch).
        assert!(!Stretch { light: true, ..Default::default() }.takes_light(0, 0, 1, 12));
    }

    #[test]
    fn a_write_published_in_two_steps_ends_the_stretch() {
        // Write -> indirect: always.
        assert!(ends_stretch(true, true, false));
        // Shader read -> indirect, after this list wrote: the write passed on.
        assert!(ends_stretch(false, true, true));
        // The same in a list that wrote nothing, or a texture's barrier.
        assert!(!ends_stretch(false, true, false));
        assert!(!ends_stretch(false, false, true));
    }

    #[test]
    fn the_first_wild_record_is_read_when_whole_and_said_with_its_address() {
        let mut words = [0u32; 64];
        words[16] = 1;
        for (w, v) in FIRST_WORDS.into_iter().skip(1).zip([DISPATCH, 0x2af_ca00 / 4, 0x3f80_0000, 1, 1, 0x4fb4_1636]) {
            words[w as usize] = v;
        }
        assert_eq!(First::read(|w| words[w as usize]), None, "not all there yet");
        words[23] = 1;
        let first = First::read(|w| words[w as usize]).expect("whole");
        assert_eq!(
            first.text(0xb1_0000),
            "a compute dispatch of program 4fb41636, record at 0x360ca00, first words 0x3f800000 0x1 0x1"
        );
    }

    #[test]
    fn prelude_coalescing_stops_on_writes_barriers_cuts_and_queue_changes() {
        let clean = PreludeListInfo::default();
        // Four consecutive clean lists coalesce into one prelude span [0..4).
        let infos = [clean, clean, clean, clean];
        assert_eq!(coalesce_prelude_span(infos.len(), 0, |i| infos[i]), 4);

        // List 1 writes buffers -> list 2 cannot hoist ahead of list 1 (span [0..2), since list 1's own prelude is pre-list-1!).
        let infos = [clean, PreludeListInfo { fed_dirty: true, ..clean }, clean];
        assert_eq!(coalesce_prelude_span(infos.len(), 0, |i| infos[i]), 2);

        // List 0 itself writes buffers (after its prelude draws) -> list 1 cannot coalesce into list 0's prelude.
        let infos = [PreludeListInfo { fed_dirty: true, ..clean }, clean];
        assert_eq!(coalesce_prelude_span(infos.len(), 0, |i| infos[i]), 1);

        // List 0 has a write-ordering barrier -> list 1 cannot coalesce ahead of it.
        let infos = [PreludeListInfo { had_write_barrier: true, ..clean }, clean];
        assert_eq!(coalesce_prelude_span(infos.len(), 0, |i| infos[i]), 1);

        // List 0 ends a fence group -> list 1 cannot cross it.
        let infos = [PreludeListInfo { ends_at_write: true, ..clean }, clean];
        assert_eq!(coalesce_prelude_span(infos.len(), 0, |i| infos[i]), 1);

        // List 2 has pool_init, repeat_syncs, released, or different queue type -> stops at 2.
        for blocker in [
            PreludeListInfo { pool_init: true, ..clean },
            PreludeListInfo { repeat_syncs: true, ..clean },
            PreludeListInfo { released: true, ..clean },
            PreludeListInfo { copies_scratch: true, ..clean },
            PreludeListInfo { compute: true, ..clean },
        ] {
            let infos = [clean, clean, blocker, clean];
            assert_eq!(coalesce_prelude_span(infos.len(), 0, |i| infos[i]), 2, "{blocker:?}");
        }
    }

    #[test]
    fn monotonic_delta_is_race_free_and_handles_wrap() {
        let last = AtomicU32::new(0);
        assert_eq!(take_monotonic_delta(&last, 0), 0);
        assert_eq!(take_monotonic_delta(&last, 3), 3);
        assert_eq!(take_monotonic_delta(&last, 2), 0, "stale reader never regresses");
        assert_eq!(take_monotonic_delta(&last, 5), 2);
        let wrap = AtomicU32::new(u32::MAX - 1);
        assert_eq!(take_monotonic_delta(&wrap, 2), 4);
    }

    /// Light shader on hardware: verifies `uint4` entries, grid-stride loop
    /// (> 256 records across 4 groups), targeted `D3D12_BUFFER_BARRIER`, and
    /// exact parity with [`check`] and notes words 10..12.
    #[test]
    #[ignore = "requires a D3D12 device"]
    fn light_shader_matches_the_rust_check_on_hardware() {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
        use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
        use windows::core::Interface;

        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain device creation on the default adapter.
        unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device) }.expect("D3D12CreateDevice");
        let device = device.expect("device");
        let c = crate::indirect::make_from(&device, LIGHT_SOURCE).expect("light batch pipeline");
        let make = |bytes: u64| -> (ID3D12Resource, *mut u32) {
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_CUSTOM,
                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                ..Default::default()
            };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut buf: Option<ID3D12Resource> = None;
            let mut ptr = std::ptr::null_mut();
            // SAFETY: plain creation and mapping of a CPU-visible buffer.
            unsafe {
                device
                    .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buf)
                    .expect("CreateCommittedResource");
                let b = buf.unwrap();
                b.Map(0, None, Some(&mut ptr)).expect("Map");
                std::ptr::write_bytes(ptr.cast::<u8>(), 0xAB, bytes as usize);
                (b, ptr.cast::<u32>())
            }
        };
        // 300 records (> LIGHT_THREADS = 256) to exercise the grid-stride loop.
        let mut cases: Vec<(u32, u32, Vec<u32>, u32)> = Vec::with_capacity(300);
        for i in 0..300u32 {
            match i % 6 {
                0 => cases.push((MESH, 12, vec![17 + (i % 50), 1, 1], NO_LIMIT)),
                1 if i == 1 => cases.push((MESH, 12, vec![u32::MAX, u32::MAX, u32::MAX], NO_LIMIT)),
                1 if i == 259 => cases.push((MESH, 12, vec![2049, 2048, 1], NO_LIMIT)),
                1 if i == 13 => cases.push((MESH, 12, vec![5, 2, 1], NO_LIMIT)),
                1 if i == 265 => cases.push((DISPATCH, 12, vec![0x3f80_0000, 1, 1], NO_LIMIT)),
                1 if i % 12 == 7 => cases.push((DISPATCH, 12, vec![1024, 1, 1], NO_LIMIT)),
                1 => cases.push((MESH, 16, vec![1024, 0, 0, 0x1234], NO_LIMIT)),
                2 if i == 2 => cases.push((DRAW, 16, vec![1 << 24, 1, 7, 11], NO_LIMIT)),
                2 => cases.push((DRAW, 16, vec![300, 2, 7, 11], NO_LIMIT)),
                3 => cases.push((INDEXED, 20, vec![36, 3, 99, 0xffff_fffe, 4], 1000)),
                4 if i == 262 => cases.push((INDEXED, 20, vec![90, 3, 20, 5, 6], 100)),
                4 => cases.push((INDEXED, 20, vec![80, 3, 20, 5, 6], 100)),
                _ => cases.push((INDEXED, 24, vec![6, 1, 0, 0, 0, 0xcafe], NO_LIMIT)),
            }
        }
        let (src, src_p) = make(64 * 1024);
        let (table, table_p) = make(LIGHT_TABLE_BYTES);
        let (dst, dst_p) = make(LIGHT_SCRATCH_BYTES);
        let (notes, notes_p) = make(256);
        let mut expected: Vec<(usize, Vec<u32>)> = Vec::new();
        let (mut s_word, mut d_word) = (2u32, 1u32);
        // SAFETY: writes within the mapped buffers.
        unsafe {
            std::ptr::write_bytes(notes_p, 0, 64);
            for (i, (kind, stride, words, limit)) in cases.iter().enumerate() {
                for (k, w) in words.iter().enumerate() {
                    *src_p.add(s_word as usize + k) = *w;
                }
                let e = light_entry(s_word, d_word, *kind, stride / 4, *limit, 0x2000 + i as u32);
                for (k, w) in e.iter().enumerate() {
                    *table_p.add((LIGHT_HEADER_WORDS + i as u32 * LIGHT_ENTRY_WORDS) as usize + k) = *w;
                }
                let mut want = words.clone();
                check(*kind, &mut want, *limit);
                expected.push((d_word as usize, want));
                s_word += stride / 4 + 1;
                d_word += stride / 4 + 2;
            }
            *table_p = cases.len() as u32;
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .expect("queue");
            let alloc: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("allocator");
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).expect("list");
            let list7: ID3D12GraphicsCommandList7 = list.cast().expect("list7");
            let constants = [LIGHT_CAPACITY, LIGHT_THREADS, 0, 0, 0, 0];
            list.SetComputeRootSignature(&c.root);
            list.SetPipelineState(&c.pso);
            list.SetComputeRoot32BitConstants(0, 6, constants.as_ptr().cast(), 0);
            list.SetComputeRootShaderResourceView(1, src.GetGPUVirtualAddress());
            list.SetComputeRootShaderResourceView(2, table.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(3, dst.GetGPUVirtualAddress());
            list.SetComputeRootUnorderedAccessView(4, notes.GetGPUVirtualAddress());
            list.Dispatch(LIGHT_GROUPS, 1, 1);
            crate::barriers::clamp_after_buffers_on(&list7, &[&dst]);
            list.Close().expect("close");
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("fence");
            let event = CreateEventW(None, false, false, None).expect("event");
            queue.Signal(&fence, 1).expect("signal");
            fence.SetEventOnCompletion(1, event).expect("completion");
            WaitForSingleObject(event, INFINITE);
            let _ = CloseHandle(event);
            for (i, (at, want)) in expected.iter().enumerate() {
                let got: Vec<u32> = (0..want.len()).map(|k| *dst_p.add(at + k)).collect();
                assert_eq!(&got, want, "record {i}");
                assert_eq!(*dst_p.add(at - 1), 0xABAB_ABAB, "before record {i}");
                assert_eq!(*dst_p.add(at + want.len()), 0xABAB_ABAB, "after record {i}");
            }
            assert_eq!(*notes_p.add(10), 4, "wild (indices 1, 2, 259, 265)");
            assert_eq!(*notes_p.add(11), 1, "cut (index 262)");
            assert_eq!(*notes_p.add(12), 0x2000 + 265, "largest tag of a wild one");
            assert_eq!(*notes_p.add(FLAT_WORD as usize), 1, "more than one group in y (index 13)");
            // One of the four, whole.
            let first = First::read(|w| *notes_p.add(w as usize)).expect("the first wild record");
            let i = (first.tag - 0x2000) as usize;
            assert!([1, 2, 259, 265].contains(&i), "{first:?}");
            assert_eq!((first.kind, &first.made[..]), (cases[i].0, &cases[i].2[..3]));
            assert_eq!(*src_p.add(first.word as usize), cases[i].2[0]);
        }
    }
}
