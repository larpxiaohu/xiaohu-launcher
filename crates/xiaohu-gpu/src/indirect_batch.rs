//! Indirect records in the fed graphics heap, copied and checked on the card
//! in batches (`XIAOHU_INDIRECT_BATCH_CLAMP`, default on; `0`/`off`/`false`/
//! `no` to disable, alias `VICTORY_INDIRECT_BATCH_CLAMP`).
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

use std::ffi::OsStr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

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

const DRAW: u32 = 0;
const INDEXED: u32 = 1;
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

/// How the batch clamp switch resolved ([`decide`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// `XIAOHU_INDIRECT_BATCH_CLAMP` set to anything but an off word.
    ExplicitOn,
    /// `0`/`off`/`false`/`no`.
    ExplicitOff,
    /// Unset or blank, and this PC has recorded a GPU hang
    /// (`gpu-hang-seen.marker`, `crate::dred_after_hang`).
    AutoOn,
    /// Unset or blank, and no GPU hang recorded (or the data folder unknown).
    AutoOff,
}

impl Mode {
    fn on(self) -> bool {
        matches!(self, Self::ExplicitOn | Self::AutoOn)
    }
}

/// A switch value that is set (blank counts as unset).
fn set_value(v: Option<&OsStr>) -> Option<&OsStr> {
    v.filter(|v| v.to_str().is_none_or(|s| !s.trim().is_empty()))
}

/// The switch value (primary, else alias; blank counts as unset) against
/// whether this PC has recorded a GPU hang (`None` = unknown = no).
fn decide(primary: Option<&OsStr>, alias: Option<&OsStr>, hang_seen: Option<bool>) -> Mode {
    match set_value(primary).or_else(|| set_value(alias)) {
        None if hang_seen == Some(true) => Mode::AutoOn,
        None => Mode::AutoOff,
        Some(v) => match v.to_str().map(str::trim) {
            Some(w) if ["0", "off", "false", "no"].iter().any(|o| w.eq_ignore_ascii_case(o)) => Mode::ExplicitOff,
            _ => Mode::ExplicitOn,
        },
    }
}

/// Whether the batch clamp is on (`XIAOHU_INDIRECT_BATCH_CLAMP`, alias
/// `VICTORY_INDIRECT_BATCH_CLAMP`): `1`/`on` on, `0`/`off` off, unset = on
/// only when this PC has recorded a GPU hang before. Resolved once and logged
/// once (at device creation, `crate::host`, after `dred_after_hang::init`).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let mode = decide(
            std::env::var_os("XIAOHU_INDIRECT_BATCH_CLAMP").as_deref(),
            std::env::var_os("VICTORY_INDIRECT_BATCH_CLAMP").as_deref(),
            crate::dred_after_hang::hang_seen_before(),
        );
        let why = match mode {
            Mode::ExplicitOn => "on (XIAOHU_INDIRECT_BATCH_CLAMP set on)",
            Mode::ExplicitOff => "off (XIAOHU_INDIRECT_BATCH_CLAMP set off)",
            Mode::AutoOn => {
                "on (auto: a GPU hang was recorded on this PC; delete gpu-hang-seen.marker in the data folder or set \
                 XIAOHU_INDIRECT_BATCH_CLAMP=0 to turn it off)"
            }
            Mode::AutoOff => "off (auto: no GPU hang recorded on this PC)",
        };
        let on = mode.on();
        tracing::info!(
            on,
            "perf: indirect batch clamp: {why}; fed graphics heap indirect records copied and checked on the card, \
             one dispatch per stretch of a list (XIAOHU_INDIRECT_BATCH_CLAMP)"
        );
        on
    })
}

/// Resolves and logs the switch once (at device creation).
pub(crate) fn resolve() {
    on();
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
    if kind == MESH {
        let ok = a <= MOST_MESH_A_DIM
            && b <= MOST_MESH_A_DIM
            && c <= MOST_MESH_A_DIM
            && u64::from(a) * u64::from(b) * u64::from(c) <= u64::from(MOST_MESH);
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
    let Some(min) = crate::indirect::min_stride(kind).filter(|_| matches!(kind, DRAW | INDEXED | MESH)) else {
        return false;
    };
    if stride < min || !stride.is_multiple_of(4) || stride / 4 > MOST_STRIDE_WORDS {
        return false;
    }
    if max == 0 || max > MOST_PER_EXECUTION || !src_offset.is_multiple_of(4) {
        return false;
    }
    let bytes = u64::from(stride) * u64::from(max);
    bytes <= SCRATCH_BYTES && (src_offset + bytes) / 4 < u64::from(u32::MAX)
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
}

impl Stretch {
    /// Whether `records` more records of `bytes` in all fit, from `src`, in
    /// the list of id `list`.
    fn takes(&self, list: u64, src: usize, records: u32, bytes: u64) -> bool {
        self.dst.is_some()
            && self.list == list
            && self.src == src
            && self.records + records <= CAPACITY
            && self.used + bytes <= SCRATCH_BYTES
    }

    /// Closes it: the next execution opens another.
    pub(crate) fn close(&mut self) {
        self.dst = None;
        self.records = 0;
        self.used = 0;
        self.table = 0;
    }
}

/// A barrier that orders execute-indirect after it was recorded into
/// `list`: its open stretch closes.
pub(crate) fn ordered(list: &HostList) {
    if on() {
        list.with_batch(Stretch::close);
    }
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

static EXECUTIONS: AtomicU64 = AtomicU64::new(0);
static RECORDS: AtomicU64 = AtomicU64::new(0);
static STRETCHES: AtomicU64 = AtomicU64::new(0);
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
            *s = Stretch { list: id, src: src_key, table: fresh.0, records: 0, dst: Some(fresh.1), dst_at: fresh.2, used: 0 };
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
    crate::barriers::wait(list, crate::barriers::Wait::ClampAfter);
    Some((table as usize, dst, dst_at))
}

/// What the card noted for a list's last run (budget words 10..12), taken
/// at its next submission (`crate::host`).
pub(crate) fn noted(wild: u32, cut: u32, tag: u32) {
    if wild == 0 && cut == 0 {
        return;
    }
    WILD.fetch_add(u64::from(wild), Ordering::Relaxed);
    CUT.fetch_add(u64::from(cut), Ordering::Relaxed);
    if WARNED.fetch_add(1, Ordering::Relaxed) < 8 {
        tracing::warn!(
            "indirect batch clamp: {wild} wild record(s) in the fed graphics heap ran empty, {cut} indexed draw(s) cut to \
             their index buffer, in one list's run; a wild one was of program {tag:08x}"
        );
    }
}

/// Periodic log line after the frame-rate line, with the switch on.
pub(crate) fn line(frames: f64) {
    let executions = EXECUTIONS.swap(0, Ordering::Relaxed);
    let records = RECORDS.swap(0, Ordering::Relaxed);
    let stretches = STRETCHES.swap(0, Ordering::Relaxed);
    if executions > 0 && frames > 0.0 {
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
        assert!(Mode::ExplicitOn.on() && Mode::AutoOn.on());
        assert!(!Mode::ExplicitOff.on() && !Mode::AutoOff.on());
    }

    #[test]
    fn switch_is_auto_by_hang_record_and_honors_explicit_and_alias() {
        const CASE_VAR: &str = "XIAOHU_INDIRECT_BATCH_TEST_CASE";
        const DIR_VAR: &str = "XIAOHU_INDIRECT_BATCH_TEST_DATA_DIR";
        if let Ok(case) = std::env::var(CASE_VAR) {
            if let Ok(dir) = std::env::var(DIR_VAR) {
                crate::dred_after_hang::init(std::path::Path::new(&dir));
            }
            let want = match case.as_str() {
                "auto_on" | "one" | "word" | "primary_on_wins" | "explicit_on_no_hang" => true,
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
                .env_remove("VICTORY_INDIRECT_BATCH_CLAMP");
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
}
