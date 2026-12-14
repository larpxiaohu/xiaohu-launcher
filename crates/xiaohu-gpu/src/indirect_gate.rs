//! Draw records checked on the CPU at submission (`XIAOHU_INDIRECT_CPU_GATE`,
//! default off; `1`/`on` to enable, alias `VICTORY_INDIRECT_CPU_GATE`).
//!
//! The title's draw and indexed-draw records (ExecuteIndirect kinds 0 and
//! 1) are executed raw in release builds: the card reads them from the
//! record's host copy, refreshed from title memory when the list is
//! submitted. A slot the title has not filled holds all ones
//! (`crate::indirect`): four billion indices times four billion instances,
//! which runs until Windows resets the display driver, with no page fault.
//! Three of three device-removed captures of the 4-processor hang (13 Dec)
//! stopped in such executions (vertex 5d627391703fcb4c, pixel
//! 4a399c417a239bc8) after their earlier draws had finished; that program
//! pair's own work a vertex is bounded (two loops of at most 256 trips, a
//! pixel program with no loop), so only the record's counts, or the size of
//! its triangles, can make one draw run for seconds.
//!
//! With the switch on, for a record whose host copy is the title's memory
//! (not the layer's own, not shader-written, no title count buffer, no
//! piece address), the execution reads a copy in the list's upload scratch
//! instead, made by a host step at the list's submission (the moment the
//! refresh copies the same bytes, waiting as it does for flights writing
//! them): the step copies the records from title memory and checks each
//! one on the CPU. A sane record is copied bit for bit; a record of 2^23 or
//! more vertices or indices an instance (an unfilled slot, the old clamp's
//! rule) or of more than 2^26 vertex instances runs empty (both counts
//! zero, the rest as made), is counted and named in a WARN (first 8). No
//! dispatch, no barrier, no GPU work is added: the card reads 20 bytes a
//! record from upload memory instead of its host copy.
//!
//! Mesh dispatch records (kind 10: thread-group counts x, y, z) are checked
//! the same way with `XIAOHU_INDIRECT_CPU_GATE_MESH=1` beside the gate's
//! switch (default off; 13 Dec: a 4-processor hang stopped
//! in an execution of mesh 899bc578934bc5be, kind 10, with the gate on): a
//! record with a count over 65535 or more than 2^22 groups in all (D3D12's
//! limits for DispatchMesh; past them the card's behaviour is undefined)
//! runs empty (all three counts zero). A record in the fed graphics heap
//! stays out, as draw records there do (shaders may write it in the card;
//! title memory does not see those writes).
//!
//! At device removal, [`record_at_removal`] reads the bytes of the first
//! unfinished execution's records (and its count word) from title memory,
//! which is still readable then, and says what the check makes of them.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::HostList;

/// Vertices or indices an instance from which a record is an unfilled
/// slot (`crate::indirect`'s `MOST_DRAW`).
pub(crate) const MOST_DRAW: u32 = 1 << 23;
/// Vertex instances (count x instances) above which a record runs empty.
pub(crate) const MOST_VERTEX_INSTANCES: u64 = 1 << 26;
/// The most bytes of records one execution copies; longer runs keep the old
/// path.
const MOST_BYTES: u64 = 64 * 1024;
/// Thread groups of one dimension a mesh dispatch may have (D3D12).
pub(crate) const MOST_MESH_GROUPS_A_DIM: u32 = 65_535;
/// Thread groups a mesh dispatch may have in all (D3D12: 2^22).
pub(crate) const MOST_MESH_GROUPS: u64 = 1 << 22;
/// The mesh dispatch kind (`D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH`).
pub(crate) const MESH: u32 = 10;

/// Whether the gate is on (`XIAOHU_INDIRECT_CPU_GATE`, default off since 13
/// Dec: on cost 9 % of the frame rate on the 16-processor walk, 60.8
/// against 66.9 fps, in four rounds; `1`/`on` to enable; alias
/// `VICTORY_INDIRECT_CPU_GATE`), resolved once and logged once (at device
/// creation, `crate::host`).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_default_off_with_alias(
        &ON,
        "XIAOHU_INDIRECT_CPU_GATE",
        "VICTORY_INDIRECT_CPU_GATE",
        "indirect draw records checked on the CPU at submission: a record of 2^23 or more vertices an instance or \
         over 2^26 vertex instances runs empty; sane records bit-exact; no GPU work",
    )
}

/// With the gate on: whether mesh dispatch records (kind 10) are checked
/// too (`XIAOHU_INDIRECT_CPU_GATE_MESH`, default off): more executions a
/// frame through the gate, so more of its cost.
pub(crate) fn mesh_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_default_off(
        &ON,
        "XIAOHU_INDIRECT_CPU_GATE_MESH",
        "with XIAOHU_INDIRECT_CPU_GATE: mesh dispatch records checked too (over 65535 groups a dimension or 2^22 in \
         all runs empty)",
    )
}

/// With the gate on: whether it only checks (`XIAOHU_INDIRECT_CPU_GATE_CHECK_ONLY`,
/// default off): the copy and the check at submission are made and a wild
/// record is named in the WARN, but the execution reads the records' host
/// copy as with the gate off. Splits the gate's cost: the CPU side (this
/// arm) against the card reading the checked copy (the full gate).
pub(crate) fn check_only() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_default_off(
        &ON,
        "XIAOHU_INDIRECT_CPU_GATE_CHECK_ONLY",
        "with XIAOHU_INDIRECT_CPU_GATE: records copied and checked at submission, executions read their host copy \
         as made (cost split, WARN only)",
    )
}

/// Resolves and logs the gate's switches once (at device creation).
pub(crate) fn resolve() {
    on();
    mesh_on();
    check_only();
}

/// Periodic log line after the frame-rate line: executions gated a frame,
/// with the gate on.
pub(crate) fn line(frames: f64) {
    let gated = GATED_LINE.swap(0, Ordering::Relaxed);
    if gated > 0 && frames > 0.0 {
        tracing::info!(
            "indirect draw record gate: {:.1} executions a frame checked ({} wild records, {} unreadable so far; mesh {}, \
             check only {})",
            gated as f64 / frames,
            WILD.load(Ordering::Relaxed),
            UNREAD.load(Ordering::Relaxed),
            mesh_on(),
            check_only()
        );
    }
}

/// What the check made of one record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Kept as made.
    Sane,
    /// Both counts set to zero.
    Wild { count: u32, instances: u32 },
    /// A mesh record's three group counts set to zero.
    WildMesh { x: u32, y: u32, z: u32 },
}

/// Checks one draw or indexed-draw record in place: words 0 and 1 are the
/// vertex (index) count an instance and the instance count in both kinds.
/// A zero count or zero instances runs nothing and is kept as made.
pub(crate) fn check_record(words: &mut [u32]) -> Verdict {
    let (count, instances) = (words[0], words[1]);
    if count == 0 || instances == 0 {
        return Verdict::Sane;
    }
    if count >= MOST_DRAW || u64::from(count) * u64::from(instances) > MOST_VERTEX_INSTANCES {
        words[0] = 0;
        words[1] = 0;
        return Verdict::Wild { count, instances };
    }
    Verdict::Sane
}

/// Checks one mesh dispatch record in place (words 0..3: thread groups in
/// x, y, z). Within D3D12's limits (each count at most 65535, at most 2^22
/// groups in all; zero groups runs nothing) it is kept as made; otherwise
/// all three counts are set to zero.
pub(crate) fn check_mesh_record(words: &mut [u32; 3]) -> Verdict {
    let [x, y, z] = *words;
    // Saturating: three counts near `u32::MAX` (the 13 Dec hang's record was all ones) exceed
    // a `u64` product. An unchecked build wrapped and still answered right, because a count
    // over the per-dimension limit fails the test below by itself; a build with overflow
    // checks (the debug test build) panicked here on exactly the record the gate is for.
    let groups = u64::from(x).saturating_mul(u64::from(y)).saturating_mul(u64::from(z));
    if x <= MOST_MESH_GROUPS_A_DIM && y <= MOST_MESH_GROUPS_A_DIM && z <= MOST_MESH_GROUPS_A_DIM && groups <= MOST_MESH_GROUPS {
        return Verdict::Sane;
    }
    *words = [0; 3];
    Verdict::WildMesh { x, y, z }
}

/// The bytes at the start of a record of `kind` that the check reads.
fn checked_bytes(kind: u32) -> usize {
    if kind == MESH { 12 } else { 8 }
}

/// Checks `records` records of `kind` (0 draw, 1 indexed, 10 mesh) of
/// `stride` bytes in `bytes`; returns the wild ones' count and the first
/// one's (index, verdict).
pub(crate) fn check_records(bytes: &mut [u8], kind: u32, stride: usize, records: usize) -> (u32, Option<(usize, Verdict)>) {
    let mut wild = 0;
    let mut first = None;
    let n = checked_bytes(kind);
    for i in 0..records {
        // Checked: stop cleanly instead of panicking or relying on slice
        // wraparound if `i * stride` or `at + n` overflows `usize`.
        let Some(record) = i
            .checked_mul(stride)
            .and_then(|at| at.checked_add(n).map(|end| (at, end)))
            .and_then(|(at, end)| bytes.get_mut(at..end))
        else {
            break;
        };
        let word = |k: usize| u32::from_le_bytes(record[k * 4..k * 4 + 4].try_into().unwrap());
        let mut words = [word(0), word(1), if kind == MESH { word(2) } else { 0 }];
        let verdict = if kind == MESH {
            check_mesh_record(&mut words)
        } else {
            let mut w = [words[0], words[1]];
            let v = check_record(&mut w);
            words = [w[0], w[1], 0];
            v
        };
        if verdict != Verdict::Sane {
            for k in 0..n / 4 {
                record[k * 4..k * 4 + 4].copy_from_slice(&words[k].to_le_bytes());
            }
            wild += 1;
            first.get_or_insert((i, verdict));
        }
    }
    (wild, first)
}

/// Executions gated, records run empty, executions whose records could not
/// be read (run empty).
static GATED: AtomicU64 = AtomicU64::new(0);
/// Executions gated since the last periodic line ([`line`]).
static GATED_LINE: AtomicU64 = AtomicU64::new(0);
static WILD: AtomicU64 = AtomicU64::new(0);
static UNREAD: AtomicU64 = AtomicU64::new(0);
static WARNED: AtomicU64 = AtomicU64::new(0);

/// Whether an execution of `kind` (0 draw, 1 indexed, 10 mesh) with these
/// records may be gated: the caller passes what it knows of the records'
/// host copy.
#[allow(clippy::too_many_arguments)]
pub(crate) fn eligible(kind: u32, stride: u32, max: u32, has_count: bool, len: u64, layer_owned: bool, shader_written: bool) -> bool {
    matches!(kind, 0 | 1 | MESH)
        && max > 0
        && !has_count
        && stride as usize >= checked_bytes(kind)
        && stride % 4 == 0
        && len <= MOST_BYTES
        && !layer_owned
        && !shader_written
}

/// Gates one execution's records: a place of the list's upload scratch,
/// filled and checked at the list's submission. `None` keeps the old path
/// (no scratch, a piece address; and with [`check_only`], after the copy
/// and check are set up). `tag` names the program in the WARN.
pub(crate) fn gate(list: &HostList, kind: u32, stride: u32, max: u32, arguments: u64, tag: u32) -> Option<(ID3D12Resource, u64)> {
    let len = u64::from(stride) * u64::from(max);
    if crate::pieces::holds(arguments, len) {
        return None;
    }
    let (buffer, offset, _gpu, data) = list.scratch_view(len)?;
    let buffer = buffer.to_owned();
    let (src, dst, len) = (arguments as usize, data as usize, len as usize);
    GATED.fetch_add(1, Ordering::Relaxed);
    GATED_LINE.fetch_add(1, Ordering::Relaxed);
    let only = check_only();
    let ran = if only { "seen (check only: ran as made)" } else { "ran empty" };
    list.defer_host_read(src as *const u8, len, move || {
        // SAFETY: the list holds its scratch through every submission; `dst`
        // is `len` bytes of it, not overlapping title memory.
        let out = unsafe { std::slice::from_raw_parts_mut(dst as *mut u8, len) };
        let copied = {
            // Wait for mapping changes; read with the fault-safe copy.
            let _mapped = crate::watch::title_memory_reading(src, len);
            crate::safecopy::copy_known(src as *const u8, out.as_mut_ptr(), len)
        };
        if !copied {
            out.fill(0);
            let n = UNREAD.fetch_add(1, Ordering::Relaxed) + 1;
            warn_some(|| {
                tracing::warn!(
                    "indirect draw record gate: records at {src:#x} ({len} bytes) of program {tag:08x} could not be read: \
                     {ran} ({n} such executions so far)"
                )
            });
            return;
        }
        let (wild, first) = check_records(out, kind, stride as usize, max as usize);
        if wild > 0 {
            let all = WILD.fetch_add(u64::from(wild), Ordering::Relaxed) + u64::from(wild);
            let (i, had) = match first {
                Some((i, Verdict::Wild { count, instances })) => (i, format!("count {count:#x} x instances {instances:#x}")),
                Some((i, Verdict::WildMesh { x, y, z })) => (i, format!("groups {x:#x} x {y:#x} x {z:#x}")),
                _ => return,
            };
            warn_some(|| {
                tracing::warn!(
                    "indirect draw record gate: program {tag:08x} (kind {kind}) record {i} of {max} at {src:#x} had \
                     {had}: {ran} ({wild} in this execution; {all} wild records in {} gated executions so far)",
                    GATED.load(Ordering::Relaxed)
                )
            });
        }
    });
    if only {
        return None;
    }
    Some((buffer, offset))
}

/// The number after ` key=` in a noted command text (`0x` hex or decimal),
/// up to the next space, `;` or `,`.
fn field(text: &str, key: &str) -> Option<u64> {
    let at = text.find(&format!(" {key}="))? + key.len() + 2;
    let value = text[at..].split([' ', ';', ',']).next()?;
    match value.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16).ok(),
        None => value.parse().ok(),
    }
}

/// The most record bytes the removal report reads and shows.
const REMOVAL_BYTES: u64 = 48;

/// For the command a device removal stopped at, whose noted text
/// (`crate::draw`'s ExecuteIndirect note: `kind= stride= max= guest_args=`,
/// and `guest_count=` with a title count buffer) is `text`: the bytes of its
/// first records (at most 48) and its count word, read with `read` (title
/// memory, still readable after the removal), as words, and what the gate's
/// check makes of each whole record among them. `fed` says whether a title
/// range lies in the fed graphics heap (there the card read its own copy,
/// which also holds what title shaders wrote; title memory does not).
/// Pure logging. `None` if the text names no records.
pub(crate) fn removal_text(text: &str, read: impl Fn(u64, &mut [u8]) -> bool, fed: impl Fn(u64, u64) -> bool) -> Option<String> {
    let (kind, stride, max, at) = (field(text, "kind")?, field(text, "stride")?, field(text, "max")?, field(text, "guest_args")?);
    let (kind, stride) = (u32::try_from(kind).ok()?, usize::try_from(stride).ok()?);
    let all = (stride as u64).saturating_mul(max);
    let len = all.min(REMOVAL_BYTES) & !3;
    let mut out = format!("; its records at {at:#x} in title memory now");
    if len == 0 {
        out.push_str(": none");
    } else {
        let mut bytes = vec![0u8; len as usize];
        if read(at, &mut bytes) {
            let words: Vec<String> =
                bytes.chunks_exact(4).map(|w| format!("{:#x}", u32::from_le_bytes(w.try_into().unwrap()))).collect();
            out.push_str(&format!(" ({len} of {all} bytes): [{}]", words.join(", ")));
            let n = checked_bytes(kind);
            if matches!(kind, 0 | 1 | MESH) && stride >= n && len as usize >= n {
                let whole = ((len as usize - n) / stride + 1).min(max as usize);
                match check_records(&mut bytes, kind, stride, whole) {
                    (_, None) => out.push_str(&format!(", the gate's check: {whole} record(s) sane")),
                    (wild, Some((i, v))) => {
                        out.push_str(&format!(", the gate's check: {wild} of {whole} record(s) wild, first record {i}: {v:?}"));
                    }
                }
            }
        } else {
            out.push_str(": unreadable");
        }
        if fed(at, len) {
            out.push_str(
                " (in the fed graphics heap: the card read its own copy, fed from these bytes at the title's \
                 announcements; what title shaders wrote there is only in the card)",
            );
        }
    }
    if let Some(count_at) = field(text, "guest_count") {
        let mut word = [0u8; 4];
        if read(count_at, &mut word) {
            out.push_str(&format!("; its count word at {count_at:#x}: {}", u32::from_le_bytes(word)));
        } else {
            out.push_str(&format!("; its count word at {count_at:#x}: unreadable"));
        }
    }
    Some(out)
}

/// [`removal_text`] on title memory (read with the fault-safe copy) and
/// the fed heap's range.
pub(crate) fn record_at_removal(text: &str) -> Option<String> {
    removal_text(
        text,
        |at, out| at != 0 && crate::safecopy::copy_known(at as *const u8, out.as_mut_ptr(), out.len()),
        |at, len| crate::heapfeed::copy_holding(at, len).is_some(),
    )
}

/// The first 8 WARNs.
fn warn_some(warn: impl FnOnce()) {
    if WARNED.fetch_add(1, Ordering::Relaxed) < 8 {
        warn();
    }
}

/// The first 8 hex digits of a program's hash, as a tag (`u32::MAX` if none).
pub(crate) fn tag_of(hash: &str) -> u32 {
    hash.get(..8).and_then(|h| u32::from_str_radix(h, 16).ok()).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn indexed(count: u32, instances: u32) -> [u32; 5] {
        [count, instances, 7, 0xffff_fff0, 3]
    }

    fn bytes(records: &[[u32; 5]]) -> Vec<u8> {
        records.iter().flatten().flat_map(|w| w.to_le_bytes()).collect()
    }

    #[test]
    fn sane_records_are_kept_bit_exact() {
        for (c, i) in [(3, 1), (36_000, 4), ((1 << 23) - 1, 8), (1 << 13, 1 << 13), (0, u32::MAX), (u32::MAX, 0), (1, 1 << 26)] {
            let mut w = indexed(c, i);
            let before = w;
            assert_eq!(check_record(&mut w), Verdict::Sane, "({c}, {i})");
            assert_eq!(w, before);
        }
    }

    #[test]
    fn unfilled_and_huge_records_run_empty() {
        for (c, i) in [(u32::MAX, u32::MAX), (1 << 23, 1), (3, u32::MAX), (1 << 13, (1 << 13) + 1), (2, (1 << 25) + 1)] {
            let mut w = indexed(c, i);
            assert_eq!(check_record(&mut w), Verdict::Wild { count: c, instances: i }, "({c}, {i})");
            assert_eq!(w, [0, 0, 7, 0xffff_fff0, 3], "only the counts change");
        }
    }

    #[test]
    fn runs_check_each_record_and_leave_padding() {
        let mut b = bytes(&[indexed(36, 2), indexed(u32::MAX, u32::MAX), indexed(6, 1), indexed(9, u32::MAX)]);
        let before = b.clone();
        let (wild, first) = check_records(&mut b, 1, 20, 4);
        assert_eq!(wild, 2);
        assert_eq!(first, Some((1, Verdict::Wild { count: u32::MAX, instances: u32::MAX })));
        assert_eq!(b[..20], before[..20]);
        assert_eq!(b[20..28], [0; 8]);
        assert_eq!(b[28..40], before[28..40]);
        assert_eq!(b[40..60], before[40..60]);
        assert_eq!(b[60..68], [0; 8]);
        assert_eq!(b[68..], before[68..]);
        // A stride wider than the record (draw records 16 bytes in 60).
        let mut b = vec![0xab; 120];
        b[60..64].copy_from_slice(&u32::MAX.to_le_bytes());
        b[64..68].copy_from_slice(&1u32.to_le_bytes());
        b[0..4].copy_from_slice(&3u32.to_le_bytes());
        b[4..8].copy_from_slice(&1u32.to_le_bytes());
        let before = b.clone();
        assert_eq!(check_records(&mut b, 0, 60, 2).0, 1);
        assert_eq!(b[..60], before[..60]);
        assert_eq!(b[60..68], [0; 8]);
        assert_eq!(b[68..], before[68..]);
    }

    #[test]
    fn bounds_match_the_old_clamp() {
        assert_eq!(MOST_DRAW, 1 << 23);
        assert!(crate::indirect::SOURCE_FOR_TESTS.contains("static const uint MOST_DRAW = 1u << 23;"));
        assert!(crate::indirect::SOURCE_FOR_TESTS.contains("(1u << 26) / max(count, 1u)"));
    }

    #[test]
    fn only_plain_draw_records_of_title_memory_are_eligible() {
        assert!(eligible(1, 20, 1, false, 20, false, false));
        assert!(eligible(0, 16, 4, false, 64, false, false));
        assert!(eligible(10, 12, 1, false, 12, false, false), "mesh");
        assert!(eligible(10, 32, 3, false, 96, false, false), "mesh records in a wider stride");
        assert!(!eligible(10, 8, 1, false, 8, false, false), "a mesh stride shorter than its record");
        assert!(!eligible(10, 12, 1, false, 12, false, true), "a mesh record shaders write (the fed heap)");
        assert!(!eligible(2, 12, 1, false, 12, false, false), "dispatch");
        assert!(!eligible(1, 20, 1, true, 20, false, false), "title count buffer");
        assert!(!eligible(1, 20, 1, false, 20, true, false), "layer's own copy");
        assert!(!eligible(1, 20, 1, false, 20, false, true), "shader-written copy");
        assert!(!eligible(1, 20, 0, false, 0, false, false), "no records");
        assert!(!eligible(1, 20, 4000, false, 80_000, false, false), "too long");
        assert!(!eligible(1, 6, 1, false, 6, false, false), "stride");
    }

    #[test]
    fn tags_name_programs() {
        assert_eq!(tag_of("5d627391703fcb4c"), 0x5d62_7391);
        assert_eq!(tag_of("xyz"), u32::MAX);
    }

    #[test]
    fn mesh_records_within_the_limits_are_kept_bit_exact() {
        for w in [[1, 1, 1], [0, 0, 0], [65_535, 64, 1], [2048, 2048, 1], [0, 65_535, 65_535], [128, 128, 256]] {
            let mut m = w;
            assert_eq!(check_mesh_record(&mut m), Verdict::Sane, "{w:?}");
            assert_eq!(m, w);
        }
    }

    #[test]
    fn mesh_records_past_the_limits_run_empty() {
        for w in [
            [u32::MAX, u32::MAX, u32::MAX],
            [65_536, 1, 1],
            [1, 1, 65_536],
            [0, 70_000, 1],
            [2048, 2049, 1],
            [256, 256, 65],
        ] {
            let mut m = w;
            assert_eq!(check_mesh_record(&mut m), Verdict::WildMesh { x: w[0], y: w[1], z: w[2] }, "{w:?}");
            assert_eq!(m, [0, 0, 0]);
        }
        assert_eq!(MOST_MESH_GROUPS, 4_194_304);
    }

    #[test]
    fn mesh_runs_change_only_the_three_counts_of_wild_records() {
        // Stride 32 (12-byte records in 32), as a title block might hold them.
        let mut b = vec![0xcd_u8; 96];
        for (i, w) in [[3u32, 2, 1], [u32::MAX, u32::MAX, u32::MAX], [7, 1, 1]].iter().enumerate() {
            for (k, v) in w.iter().enumerate() {
                b[i * 32 + k * 4..i * 32 + k * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
        let before = b.clone();
        let (wild, first) = check_records(&mut b, MESH, 32, 3);
        assert_eq!(wild, 1);
        assert_eq!(first, Some((1, Verdict::WildMesh { x: u32::MAX, y: u32::MAX, z: u32::MAX })));
        assert_eq!(b[..32], before[..32]);
        assert_eq!(b[32..44], [0; 12]);
        assert_eq!(b[44..], before[44..]);
        // A draw record's third word is left alone.
        let mut d = bytes(&[indexed(u32::MAX, u32::MAX)]);
        check_records(&mut d, 1, 20, 1);
        assert_eq!(d[8..12], 7u32.to_le_bytes());
    }

    #[test]
    fn check_records_stops_on_offset_overflow() {
        // `stride = usize::MAX - 4`: record 0 is in range, then at `i = 1`
        // `at + 8` overflows `usize` (panicked in debug before the fix).
        let mut b = bytes(&[indexed(u32::MAX, u32::MAX)]);
        let before = b.clone();
        let (wild, first) = check_records(&mut b, 1, usize::MAX - 4, 3);
        assert_eq!(wild, 1);
        assert_eq!(first, Some((0, Verdict::Wild { count: u32::MAX, instances: u32::MAX })));
        assert_eq!(b[..8], [0; 8]);
        assert_eq!(b[8..], before[8..]);

        // Mesh record (`n = 12`) with `stride = usize::MAX`: checks record 0
        // and stops cleanly when `at + 12` overflows at `i = 1`.
        let mut m = [u32::MAX, u32::MAX, u32::MAX]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<u8>>();
        let (wild, first) = check_records(&mut m, MESH, usize::MAX, 2);
        assert_eq!(wild, 1);
        assert_eq!(first, Some((0, Verdict::WildMesh { x: u32::MAX, y: u32::MAX, z: u32::MAX })));
        assert_eq!(m, [0; 12]);

        // Large stride where `2 * stride` would overflow `usize`: stops at `i = 1`.
        let mut s = bytes(&[indexed(36, 2)]);
        let before = s.clone();
        assert_eq!(check_records(&mut s, 1, (usize::MAX / 2) + 1, 4), (0, None));
        assert_eq!(s, before);
    }

    fn memory(at: u64, words: &[u32]) -> impl Fn(u64, &mut [u8]) -> bool {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        move |a: u64, out: &mut [u8]| -> bool {
            let Some(from) = a.checked_sub(at).map(|f| f as usize) else { return false };
            match bytes.get(from..from + out.len()) {
                Some(b) => {
                    out.copy_from_slice(b);
                    true
                }
                None => false,
            }
        }
    }

    #[test]
    fn the_removal_report_shows_the_stopped_records_and_the_check() {
        // The 13 Dec hang's note (mesh 899bc578934bc5be), with the records
        // as a test memory holds them.
        let note = "indirect [mesh 899bc578934bc5be] kind=10 stride=12 max=1 guest_args=0x66cac04 \
                    args_gpu=0x350420000+0x5bbac04 split=false count_gpu=none";
        let wild = removal_text(note, memory(0x66cac04, &[u32::MAX, u32::MAX, u32::MAX]), |_, _| true).unwrap();
        assert_eq!(
            wild,
            "; its records at 0x66cac04 in title memory now (12 of 12 bytes): [0xffffffff, 0xffffffff, 0xffffffff], \
             the gate's check: 1 of 1 record(s) wild, first record 0: WildMesh { x: 4294967295, y: 4294967295, z: 4294967295 } \
             (in the fed graphics heap: the card read its own copy, fed from these bytes at the title's announcements; \
             what title shaders wrote there is only in the card)"
        );
        let sane = removal_text(note, memory(0x66cac04, &[40, 1, 1]), |_, _| false).unwrap();
        assert!(sane.ends_with("[0x28, 0x1, 0x1], the gate's check: 1 record(s) sane"), "{sane}");
        let gone = removal_text(note, memory(0x1000, &[1]), |_, _| false).unwrap();
        assert!(gone.ends_with("in title memory now: unreadable"), "{gone}");
    }

    #[test]
    fn the_removal_report_reads_at_most_48_bytes_and_the_count_word() {
        let note = "indirect [vertex 5d627391703fcb4c, pixel 4a399c417a239bc8] kind=1 stride=20 max=4 guest_args=0x2000 \
                    guest_count=0x3000";
        let mut words = vec![36, 2, 0, 0, 0, u32::MAX, u32::MAX, 0, 0, 0, 6, 1, 0, 0, 0, 9, 9, 0, 0, 0];
        words.resize(0x1000 / 4, 0);
        words.push(3);
        let text = removal_text(note, memory(0x2000, &words), |_, _| false).unwrap();
        assert!(text.contains("(48 of 80 bytes)"), "{text}");
        // The counts of three records in 48 bytes: the second is wild.
        assert!(text.contains("the gate's check: 1 of 3 record(s) wild, first record 1: Wild"), "{text}");
        assert!(text.ends_with("; its count word at 0x3000: 3"), "{text}");
        // Not an indirect command's note.
        assert_eq!(removal_text("dispatch [compute cc]", memory(0, &[]), |_, _| false), None);
        assert_eq!(field(" kind=10 max=0x2;", "max"), Some(2));
        assert_eq!(field(" kind=10", "stride"), None);
    }

    #[test]
    fn gate_switches_default_off_and_honor_opt_in_and_alias() {
        const CASE_VAR: &str = "XIAOHU_INDIRECT_GATE_TEST_CASE";
        if let Ok(case) = std::env::var(CASE_VAR) {
            let (gate, mesh, only) = match case.as_str() {
                "default" | "blank_default" | "primary_wins" => (false, false, false),
                "on_one" | "on_word" | "alias_on" => (true, false, false),
                "mesh" => (true, true, false),
                "check_only" => (true, false, true),
                other => panic!("unexpected {CASE_VAR}={other:?}"),
            };
            assert_eq!((on(), mesh_on(), check_only()), (gate, mesh, only), "case {case}");
            return;
        }

        let exe = std::env::current_exe().expect("test binary path");
        let run_case = |case: &str, envs: &[(&str, &str)]| {
            let mut cmd = std::process::Command::new(&exe);
            cmd.args([
                "--exact",
                "indirect_gate::tests::gate_switches_default_off_and_honor_opt_in_and_alias",
                "--nocapture",
            ])
            .env(CASE_VAR, case)
            .env_remove("XIAOHU_INDIRECT_CPU_GATE")
            .env_remove("VICTORY_INDIRECT_CPU_GATE")
            .env_remove("XIAOHU_INDIRECT_CPU_GATE_MESH")
            .env_remove("XIAOHU_INDIRECT_CPU_GATE_CHECK_ONLY");
            for &(k, v) in envs {
                cmd.env(k, v);
            }
            let out = cmd.output().expect("spawn switch test subprocess");
            assert!(
                out.status.success(),
                "case {case} failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
        };

        run_case("default", &[]);
        run_case("blank_default", &[("XIAOHU_INDIRECT_CPU_GATE", "   ")]);
        run_case("on_one", &[("XIAOHU_INDIRECT_CPU_GATE", "1")]);
        run_case("on_word", &[("XIAOHU_INDIRECT_CPU_GATE", "on")]);
        run_case("alias_on", &[("VICTORY_INDIRECT_CPU_GATE", "1")]);
        run_case("primary_wins", &[("XIAOHU_INDIRECT_CPU_GATE", "0"), ("VICTORY_INDIRECT_CPU_GATE", "1")]);
        run_case("mesh", &[("XIAOHU_INDIRECT_CPU_GATE", "1"), ("XIAOHU_INDIRECT_CPU_GATE_MESH", "1")]);
        run_case("check_only", &[("XIAOHU_INDIRECT_CPU_GATE", "1"), ("XIAOHU_INDIRECT_CPU_GATE_CHECK_ONLY", "1")]);
    }
}
