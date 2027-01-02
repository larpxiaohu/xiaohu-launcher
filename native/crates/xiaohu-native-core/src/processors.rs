//! How many processors this process may use.
//!
//! `std::thread::available_parallelism` counts all of the PC's on Windows, also where the process is held to some of them: by its affinity (a player's
//! tool, a launcher, a test of ours for a smaller processor) or by a wish for processor sets (the same tools, and the menu's row `cores`). Whoever decides how
//! many threads there are to be, or how high they stand, asks here.
use std::ffi::c_void;
use std::sync::OnceLock;

/// Bundle switch for Intel hybrid CPUs (`XIAOHU_NATIVE_INTEL_TRY`): unset = on by itself on Windows Intel hybrids (`GenuineIntel` with `fast < usable`,
/// not on Wine/Proton); `=0` turns all pieces off; `=1` turns the bundle on anywhere. Enables `XIAOHU_NATIVE_HYBRID_CORES`,
/// `XIAOHU_NATIVE_SUBRENDER_BY_FAST`, and `XIAOHU_NATIVE_DRIVER_EFFICIENCY` unless an individual switch is explicitly set (`=0` overrides).
/// (`XIAOHU_NATIVE_FEW_BY_FAST` stays opt-in alone: on 8P Arrow Lake `counted/2` cuts recording threads 8->6 and turns on `SLEEP_AT_ONCE` despite E-cores.)
pub const INTEL_TRY_SWITCH: &str = "XIAOHU_NATIVE_INTEL_TRY";
/// Hybrid CPU-set thread placement (`XIAOHU_NATIVE_HYBRID_CORES`): steers critical frame threads to fast cores and background work to slow cores on hybrid CPUs with enough cores of both kinds.
pub const HYBRID_CORES_SWITCH: &str = "XIAOHU_NATIVE_HYBRID_CORES";
/// Minimum fast physical cores before critical threads are steered to them (matches `system/cores.rs::ENOUGH`).
const MIN_HYBRID_FAST_CORES: usize = 6;
/// Minimum slow logical processors before background threads are steered to them (matches `system/cores.rs::aside_of`).
const MIN_HYBRID_SLOW_THREADS: usize = 4;

/// Summary of the processor topology visible to this process (after process affinity and default CPU sets).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Topology {
    pub usable: usize,
    /// Distinct Windows efficiency classes visible (`1`: homogeneous; `2`: P+E; `3`: P+E+LPE).
    pub kinds: usize,
    pub fast_threads: usize,
    pub fast_cores: usize,
    pub slow_threads: usize,
    pub slow_cores: usize,
}

/// How [`INTEL_TRY_SWITCH`] resolved for this run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntelTry {
    Off,
    /// On automatically because this is a Windows Intel hybrid (`GenuineIntel`, `fast < usable`, not Wine).
    ByItself,
    /// Turned on explicitly via `XIAOHU_NATIVE_INTEL_TRY=1`.
    Explicit,
}

/// A processor as Windows counts them: the name its wishes go by, where it is, and how fast its kind is (the higher the faster).
#[derive(Clone, Copy, Debug, PartialEq)]
struct One {
    id: u32,
    group: u16,
    number: u8,
    core: u8,
    class: u8,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn GetCurrentThread() -> *mut c_void;
    fn GetProcessAffinityMask(process: *mut c_void, own: *mut usize, whole: *mut usize) -> i32;
    fn GetProcessDefaultCpuSets(process: *mut c_void, ids: *mut u32, room: u32, count: *mut u32) -> i32;
    fn GetSystemCpuSetInformation(at: *mut c_void, room: u32, bytes: *mut u32, process: *mut c_void, flags: u32) -> i32;
    fn SetThreadSelectedCpuSets(thread: *mut c_void, ids: *const u32, count: u32) -> i32;
}

/// All that this process may use. At least one. (Not remembered here: a process may be held later.)
pub fn usable() -> usize {
    now()[0]
}

/// Those of them of the fastest kind there is among them: all, but for a processor with two kinds of cores.
pub fn fast() -> usize {
    now()[1]
}

/// On how many cores the fast ones are: half as many where each has two threads.
pub fn fast_cores() -> usize {
    now()[2]
}

/// Windows' names of the fast ones, for a wish of a thread's ("run there"); none where all that this process may use are of one kind.
pub fn fast_ones() -> Vec<u32> {
    fast_among(&every(), held(), &wished())
}

/// Windows' names of the slower ones (strictly below the fastest kind), respecting process affinity and default CPU sets; none where all are of one kind.
pub fn slow_ones() -> Vec<u32> {
    slow_among(&every(), held(), &wished())
}

/// Processor core kinds and counts visible to this process.
pub fn topology() -> Topology {
    let all = std::thread::available_parallelism().map_or(1, |n| n.get());
    topology_of(all, &every(), held(), &wished())
}

/// Whether this CPU reports CPUID leaf 0 vendor `"GenuineIntel"`.
#[cfg(target_arch = "x86_64")]
pub fn is_intel_cpu() -> bool {
    let r = std::arch::x86_64::__cpuid(0);
    let mut vendor = [0u8; 12];
    vendor[0..4].copy_from_slice(&r.ebx.to_le_bytes());
    vendor[4..8].copy_from_slice(&r.edx.to_le_bytes());
    vendor[8..12].copy_from_slice(&r.ecx.to_le_bytes());
    &vendor == b"GenuineIntel"
}

#[cfg(not(target_arch = "x86_64"))]
pub fn is_intel_cpu() -> bool {
    false
}

/// Pure precedence helper: an explicit `switch` value (`Some(on)`) wins over `intel_try`.
pub const fn switch_with_intel_try(explicit: Option<bool>, intel_try: bool) -> bool {
    match explicit {
        Some(on) => on,
        None => intel_try,
    }
}

/// Pure rule for [`INTEL_TRY_SWITCH`]: unset = on by itself on Windows Intel hybrids (`GenuineIntel` with `fast < usable`, not Wine);
/// `=0` turns all off; `=1` turns on anywhere.
pub const fn intel_try_with(explicit: Option<bool>, intel_vendor: bool, topo: Topology, wine: bool) -> IntelTry {
    match explicit {
        Some(true) => IntelTry::Explicit,
        Some(false) => IntelTry::Off,
        None if intel_vendor && !wine && topo.fast_threads < topo.usable => IntelTry::ByItself,
        None => IntelTry::Off,
    }
}

/// Formats the one-time diagnostic summary logged when [`INTEL_TRY_SWITCH`] is active (either by itself or via `=1`).
fn intel_try_summary(mode: IntelTry, topo: Topology, wine: bool, active: [(&str, bool); 3]) -> String {
    let head = match mode {
        IntelTry::ByItself => "Intel hybrid placement on by itself",
        IntelTry::Explicit => "XIAOHU_NATIVE_INTEL_TRY=1",
        IntelTry::Off => "XIAOHU_NATIVE_INTEL_TRY=0",
    };
    let cores_text = if topo.kinds > 1 {
        format!(
            "{} usable, {} kinds of cores ({} fast threads on {} cores, {} slow threads on {} cores{})",
            topo.usable,
            topo.kinds,
            topo.fast_threads,
            topo.fast_cores,
            topo.slow_threads,
            topo.slow_cores,
            if wine { ", wine" } else { "" }
        )
    } else {
        format!(
            "{} usable, 1 kind of core ({} threads on {} cores, 0 slow{})",
            topo.usable,
            topo.fast_threads,
            topo.fast_cores,
            if wine { ", wine" } else { "" }
        )
    };
    let on: Vec<&str> = active.into_iter().filter_map(|(name, is)| is.then_some(name)).collect();
    let what = if on.is_empty() { "none (all overridden off)".to_owned() } else { on.join(", ") };
    format!("processors: {head}: found {cores_text}; active: {what} ({INTEL_TRY_SWITCH}=0 turns all off; =0 on any switch turns that one off)")
}

/// How the Intel hybrid bundle resolved for this run (cached once; logs core kinds, active pieces, and how to turn it off when active).
pub fn intel_try_mode() -> IntelTry {
    static MODE: OnceLock<IntelTry> = OnceLock::new();
    *MODE.get_or_init(|| {
        let explicit = std::env::var_os(INTEL_TRY_SWITCH).is_some().then(|| super::switch::on(INTEL_TRY_SWITCH));
        let topo = topology();
        let wine = super::few::on_wine();
        let mode = intel_try_with(explicit, is_intel_cpu(), topo, wine);
        if mode != IntelTry::Off {
            let ask = |name: &str| {
                let own = std::env::var_os(name).is_some().then(|| super::switch::on(name));
                switch_with_intel_try(own, true)
            };
            let hybrid = ask(HYBRID_CORES_SWITCH) && hybrid_eligible(true, wine, topo.fast_cores, topo.fast_threads, topo.slow_threads);
            let subrender_fast = ask("XIAOHU_NATIVE_SUBRENDER_BY_FAST") && topo.slow_threads > 0;
            let driver_eff = ask("XIAOHU_NATIVE_DRIVER_EFFICIENCY");
            tracing::info!(
                "{}",
                intel_try_summary(
                    mode,
                    topo,
                    wine,
                    [("hybrid_cores", hybrid), ("subrender_by_fast", subrender_fast), ("driver_efficiency", driver_eff)],
                )
            );
        }
        mode
    })
}

/// Whether the Intel hybrid bundle is active (automatically on Windows Intel hybrids, or via `XIAOHU_NATIVE_INTEL_TRY=1`).
pub fn intel_try() -> bool {
    intel_try_mode() != IntelTry::Off
}

/// Whether the Intel hybrid bundle is active automatically by itself (not explicitly forced with `=1`).
pub fn intel_try_by_itself() -> bool {
    intel_try_mode() == IntelTry::ByItself
}

/// Whether `switch` is enabled directly or via [`INTEL_TRY_SWITCH`]; an explicit `switch=0` overrides the bundle.
pub fn switch_or_intel_try(switch: &str) -> bool {
    let by_try = intel_try();
    let explicit = std::env::var_os(switch).is_some().then(|| super::switch::on(switch));
    switch_with_intel_try(explicit, by_try)
}

/// Human-readable reason for log lines when a bundled switch is active.
pub fn intel_try_reason(switch: &str) -> String {
    if std::env::var_os(switch).is_some() {
        format!("{switch}=1")
    } else if intel_try_by_itself() {
        format!("Intel hybrid default; {INTEL_TRY_SWITCH}=0: off")
    } else {
        format!("{INTEL_TRY_SWITCH}=1")
    }
}

/// Pure eligibility rule for [`HYBRID_CORES_SWITCH`]: off unless asked, never on Wine, and requires enough fast physical cores and slow logical processors.
pub const fn hybrid_eligible(asked: bool, wine: bool, fast_cores: usize, fast_len: usize, slow_len: usize) -> bool {
    asked && !wine && fast_cores >= MIN_HYBRID_FAST_CORES && fast_len > 0 && slow_len >= MIN_HYBRID_SLOW_THREADS
}

struct HybridSets {
    fast: Vec<u32>,
    slow: Vec<u32>,
}

fn hybrid_sets() -> Option<&'static HybridSets> {
    static SETS: OnceLock<Option<HybridSets>> = OnceLock::new();
    SETS.get_or_init(|| {
        let asked = switch_or_intel_try(HYBRID_CORES_SWITCH);
        if !asked {
            return None;
        }
        let by = intel_try_reason(HYBRID_CORES_SWITCH);
        let wine = super::few::on_wine();
        let topo = topology();
        let fast = fast_ones();
        let slow = slow_ones();
        if !hybrid_eligible(asked, wine, topo.fast_cores, fast.len(), slow.len()) {
            tracing::info!(
                "processors: hybrid placement left off ({by}): needs >= {MIN_HYBRID_FAST_CORES} fast cores and >= {MIN_HYBRID_SLOW_THREADS} slow threads on Windows (found {} kinds: {} fast on {} cores, {} slow, wine={wine})",
                topo.kinds,
                fast.len(),
                topo.fast_cores,
                slow.len()
            );
            return None;
        }
        tracing::info!(
            "processors: hybrid thread placement on: {} kinds of cores, {} fast threads on {} cores, {} slow threads on {} cores ({by})",
            topo.kinds,
            fast.len(),
            topo.fast_cores,
            slow.len(),
            topo.slow_cores
        );
        Some(HybridSets { fast, slow })
    })
    .as_ref()
}

/// Whether hybrid CPU-set placement (`XIAOHU_NATIVE_HYBRID_CORES` or Intel hybrid default) is active on this PC.
pub fn hybrid_cores_on() -> bool {
    hybrid_sets().is_some()
}

/// Windows CPU-set IDs of the fast processors when [`hybrid_cores_on`] is true; empty otherwise.
pub fn hybrid_fast_ones() -> &'static [u32] {
    hybrid_sets().map_or(&[], |s| &s.fast)
}

/// Windows CPU-set IDs of the slow processors when [`hybrid_cores_on`] is true; empty otherwise.
pub fn hybrid_slow_ones() -> &'static [u32] {
    hybrid_sets().map_or(&[], |s| &s.slow)
}

/// Softly steers the calling thread to `ids` via `SetThreadSelectedCpuSets` (no-op returning false if `ids` is empty).
pub fn prefer_current_thread(ids: &[u32]) -> bool {
    if ids.is_empty() {
        return false;
    }
    // SAFETY: current thread pseudo-handle and caller's slice of CPU-set IDs from Windows.
    unsafe { SetThreadSelectedCpuSets(GetCurrentThread(), ids.as_ptr(), ids.len() as u32) != 0 }
}

/// Clears any per-thread CPU-set wish on the calling thread, falling back to the process default.
pub fn clear_current_thread_preference() -> bool {
    // SAFETY: current thread pseudo-handle; null with 0 clears the thread's selected CPU sets.
    unsafe { SetThreadSelectedCpuSets(GetCurrentThread(), std::ptr::null(), 0) != 0 }
}

fn now() -> [usize; 3] {
    let all = std::thread::available_parallelism().map_or(1, |n| n.get());
    count(all, &every(), held(), &wished())
}

/// The mask of a process that is held to some of a group's processors; none if it is not.
fn held() -> Option<usize> {
    let (mut own, mut whole) = (0usize, 0usize);
    // SAFETY: this process, and room for both answers.
    let said = unsafe { GetProcessAffinityMask(GetCurrentProcess(), &mut own, &mut whole) } != 0;
    (said && own != 0 && own != whole).then_some(own)
}

/// The names of the processors this process keeps to by a wish; none without one.
fn wished() -> Vec<u32> {
    let mut count = 0u32;
    // SAFETY: this process, and as much room as is said. (Without room the call only says how many there are.)
    unsafe {
        GetProcessDefaultCpuSets(GetCurrentProcess(), std::ptr::null_mut(), 0, &mut count);
        let mut ids = vec![0u32; count as usize];
        if count == 0 || GetProcessDefaultCpuSets(GetCurrentProcess(), ids.as_mut_ptr(), count, &mut count) == 0 {
            return Vec::new();
        }
        ids.truncate(count as usize);
        ids
    }
}

/// This PC's processors; none if Windows does not say.
fn every() -> Vec<One> {
    let mut bytes = 0u32;
    // SAFETY: this process, and as much room as is said, in whole words of eight bytes.
    let words = unsafe {
        GetSystemCpuSetInformation(std::ptr::null_mut(), 0, &mut bytes, GetCurrentProcess(), 0);
        let mut words = vec![0u64; (bytes as usize).div_ceil(8)];
        if bytes == 0 || GetSystemCpuSetInformation(words.as_mut_ptr().cast(), bytes, &mut bytes, GetCurrentProcess(), 0) == 0 {
            return Vec::new();
        }
        words
    };
    let text: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).take(bytes as usize).collect();
    entries(&text)
}

/// `SYSTEM_CPU_SET_INFORMATION`, one after the other: its size, its kind (0), and then its name, group, number, core, last cache, node and class.
fn entries(mut text: &[u8]) -> Vec<One> {
    let word = |at: &[u8]| u32::from_le_bytes([at[0], at[1], at[2], at[3]]);
    let mut all = Vec::new();
    while text.len() >= 20 {
        let size = word(text) as usize;
        if !(20..=text.len()).contains(&size) {
            break;
        }
        if word(&text[4..]) == 0 {
            all.push(One { id: word(&text[8..]), group: u16::from_le_bytes([text[12], text[13]]), number: text[14], core: text[15], class: text[18] });
        }
        text = &text[size..];
    }
    all
}

/// Of `every` one, those in the mask and among the wished.
fn may_use<'a>(every: &'a [One], mask: Option<usize>, wished: &[u32]) -> Vec<&'a One> {
    let masked = |one: &&One| mask.is_none_or(|mask| one.group == 0 && one.number < 64 && mask >> one.number & 1 != 0);
    every.iter().filter(masked).filter(|one| wished.is_empty() || wished.contains(&one.id)).collect()
}

/// The names of the fast ones of these; none if there are no others beside them.
fn fast_among(every: &[One], mask: Option<usize>, wished: &[u32]) -> Vec<u32> {
    let may = may_use(every, mask, wished);
    let best = may.iter().map(|one| one.class).max();
    let fast: Vec<u32> = may.iter().filter(|one| Some(one.class) == best).map(|one| one.id).collect();
    if fast.len() == may.len() { Vec::new() } else { fast }
}

/// The names of the slower ones of these (strictly below the fastest kind); none if all are of one kind.
/// On 3+ tier hybrids (e.g. P + E + SoC-tile LPE), keeps the middle E-core tier(s) alone when they already provide
/// at least [`MIN_HYBRID_SLOW_THREADS`] threads so off-ring LPE cores stay out of audio and streaming hot paths.
fn slow_among(every: &[One], mask: Option<usize>, wished: &[u32]) -> Vec<u32> {
    let may = may_use(every, mask, wished);
    let best = may.iter().map(|one| one.class).max();
    let slow: Vec<u32> = may.iter().filter(|one| Some(one.class) < best).map(|one| one.id).collect();
    if slow.len() == may.len() {
        return Vec::new();
    }
    let worst = may.iter().map(|one| one.class).min();
    if worst < best {
        let mid: Vec<u32> = may.iter().filter(|one| Some(one.class) < best && Some(one.class) > worst).map(|one| one.id).collect();
        if mid.len() >= MIN_HYBRID_SLOW_THREADS {
            return mid;
        }
    }
    slow
}

/// Full processor topology summary for `every` under `mask` and `wished`.
fn topology_of(all: usize, every: &[One], mask: Option<usize>, wished: &[u32]) -> Topology {
    let may = may_use(every, mask, wished);
    if may.is_empty() {
        let n = mask.map_or(all, |mask| (mask.count_ones() as usize).min(all)).max(1);
        return Topology { usable: n, kinds: 1, fast_threads: n, fast_cores: n.div_ceil(2), slow_threads: 0, slow_cores: 0 };
    }
    let classes: std::collections::BTreeSet<u8> = may.iter().map(|one| one.class).collect();
    let best = classes.iter().next_back().copied();
    let fast: Vec<_> = may.iter().filter(|one| Some(one.class) == best).collect();
    let slow: Vec<_> = may.iter().filter(|one| Some(one.class) < best).collect();
    let fast_cores: std::collections::BTreeSet<_> = fast.iter().map(|one| (one.group, one.core)).collect();
    let slow_cores: std::collections::BTreeSet<_> = slow.iter().map(|one| (one.group, one.core)).collect();
    Topology {
        usable: may.len(),
        kinds: classes.len(),
        fast_threads: fast.len(),
        fast_cores: fast_cores.len(),
        slow_threads: slow.len(),
        slow_cores: slow_cores.len(),
    }
}

/// Of `every` one, `all` in number, those in the mask and among the wished; of these the fast ones; and the cores these are on.
fn count(all: usize, every: &[One], mask: Option<usize>, wished: &[u32]) -> [usize; 3] {
    let t = topology_of(all, every, mask, wished);
    [t.usable, t.fast_threads, t.fast_cores]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// So many of the fast kind, two on each core, then so many of the other with a core each. (Windows names a core by its first processor.)
    fn pc(fast: usize, slow: usize) -> Vec<One> {
        (0..fast + slow).map(|n| One { id: 256 + n as u32, group: 0, number: n as u8, core: (if n < fast { n & !1 } else { n }) as u8, class: u8::from(n < fast && slow > 0) }).collect()
    }

    #[test]
    fn a_process_that_is_held_has_fewer() {
        let of = |mask, wished: &[u32]| count(16, &pc(16, 0), mask, wished);
        assert_eq!([of(None, &[]), of(Some(0xFFF), &[]), of(Some(0x5555), &[])], [[16, 16, 8], [12, 12, 6], [8; 3]]);
        // By a wish, by both, and by a wish for what the mask does not have.
        let first: Vec<u32> = (256..264).collect();
        assert_eq!([of(None, &first), of(Some(0xFF0), &first), of(Some(0xF000), &first)], [[8, 8, 4], [4, 4, 2], [4, 4, 2]]);
    }

    #[test]
    fn where_windows_says_nothing_it_goes_by_the_mask() {
        assert_eq!([count(16, &[], None, &[]), count(16, &[], Some(0xFFF), &[]), count(0, &[], None, &[])], [[16, 16, 8], [12, 12, 6], [1; 3]]);
    }

    #[test]
    fn slow_cores_count_and_are_no_fast_ones() {
        // Six fast cores of two threads with four, and with eight, slow ones.
        assert_eq!([count(16, &pc(12, 4), None, &[]), count(20, &pc(12, 8), None, &[])], [[16, 12, 6], [20, 12, 6]]);
        // Held to the slow ones alone: these are its best.
        assert_eq!(count(16, &pc(12, 4), Some(0xF000), &[]), [4; 3]);
    }

    #[test]
    fn the_fast_ones_have_names_only_beside_slow_ones() {
        // Eight fast cores of one thread each, not in a row, among sixteen slow ones.
        let is_fast = |n: u32| matches!(n, 0..2 | 10..14 | 22..24);
        let mixed: Vec<One> = (0..24).map(|n| One { id: 256 + n, group: 0, number: n as u8, core: n as u8, class: u8::from(is_fast(n)) }).collect();
        assert_eq!(fast_among(&mixed, None, &[]), [256, 257, 266, 267, 268, 269, 278, 279]);
        assert_eq!(count(24, &mixed, None, &[]), [24, 8, 8]);
        // Held to some of both, by a mask and by a wish; and to one kind alone, where there is nothing to choose.
        assert_eq!(fast_among(&mixed, Some(0xF), &[]), [256, 257]);
        assert_eq!(fast_among(&mixed, None, &[257, 258]), [257]);
        assert!(fast_among(&mixed, Some(0b11), &[]).is_empty() && fast_among(&mixed, Some(0xFC), &[]).is_empty());
        assert!(fast_among(&pc(16, 0), None, &[]).is_empty() && fast_among(&[], None, &[]).is_empty());
    }

    #[test]
    fn entries_are_read_by_their_own_length() {
        let one = |id: u32, kind: u32, number: u8, class: u8| {
            let mut e = vec![0u8; 32];
            e[..4].copy_from_slice(&32u32.to_le_bytes());
            e[4..8].copy_from_slice(&kind.to_le_bytes());
            e[8..12].copy_from_slice(&id.to_le_bytes());
            (e[14], e[15], e[18]) = (number, number & !1, class);
            e
        };
        // One of another kind is passed over, and one that is cut short ends it.
        let text = [one(256, 0, 0, 1), one(9, 5, 7, 7), one(257, 0, 3, 0), one(258, 0, 2, 0)[..30].to_vec()].concat();
        assert_eq!(entries(&text), [One { id: 256, group: 0, number: 0, core: 0, class: 1 }, One { id: 257, group: 0, number: 3, core: 2, class: 0 }]);
    }

    #[test]
    fn this_pc_has_some() {
        let [all, fast, cores] = now();
        assert!(1 <= cores && cores <= fast && fast <= all && all <= std::thread::available_parallelism().unwrap().get());
    }

    #[test]
    fn slow_ones_and_topology_handle_two_and_three_tier_hybrid_cpus() {
        // Core Ultra 7 265K shape: 8 fast cores (1 thread each) + 12 slow cores = 20 threads.
        let arrow: Vec<One> = (0..20).map(|n| One { id: 256 + n, group: 0, number: n as u8, core: n as u8, class: u8::from(n < 8) }).collect();
        assert_eq!(fast_among(&arrow, None, &[]), (256..264).collect::<Vec<_>>());
        assert_eq!(slow_among(&arrow, None, &[]), (264..276).collect::<Vec<_>>());
        assert_eq!(
            topology_of(20, &arrow, None, &[]),
            Topology { usable: 20, kinds: 2, fast_threads: 8, fast_cores: 8, slow_threads: 12, slow_cores: 12 }
        );
        // Core Ultra 7 285H shape: 6P (class 2) + 8E (class 1) + 2LPE (class 0) = 3 kinds of cores.
        let three_tier: Vec<One> = (0..16)
            .map(|n| One { id: 256 + n, group: 0, number: n as u8, core: n as u8, class: if n < 6 { 2 } else if n < 14 { 1 } else { 0 } })
            .collect();
        assert_eq!(fast_among(&three_tier, None, &[]), (256..262).collect::<Vec<_>>());
        // 3-tier with 8 E-cores (>= 4): keeps E-cores alone and leaves the 2 SoC-tile LPE cores out.
        assert_eq!(slow_among(&three_tier, None, &[]), (262..270).collect::<Vec<_>>());
        // When the middle E-core tier is held below 4 threads, falls back to all slower cores.
        assert_eq!(slow_among(&three_tier, None, &[256, 262, 263, 270, 271]), vec![262, 263, 270, 271]);
        assert_eq!(
            topology_of(16, &three_tier, None, &[]),
            Topology { usable: 16, kinds: 3, fast_threads: 6, fast_cores: 6, slow_threads: 10, slow_cores: 10 }
        );
        // Respects process affinity mask and default CPU sets.
        assert_eq!(slow_among(&arrow, Some(0x3FF), &[]), vec![264, 265]);
        assert_eq!(slow_among(&arrow, None, &[256, 264, 265]), vec![264, 265]);
        // Homogeneous or held to one kind alone: empty.
        assert!(slow_among(&arrow, Some(0xFF), &[]).is_empty() && slow_among(&arrow, Some(0xFF00), &[]).is_empty());
        assert!(slow_among(&pc(16, 0), None, &[]).is_empty() && slow_among(&[], None, &[]).is_empty());
    }

    #[test]
    fn intel_hybrid_default_and_overrides_across_ten_processors() {
        let make = |p_cores: usize, p_smt: usize, e_cores: usize, lpe_cores: usize| -> Vec<One> {
            let mut out = Vec::new();
            let mut n = 0usize;
            let p_class = if lpe_cores > 0 { 2 } else if e_cores > 0 { 1 } else { 0 };
            for c in 0..p_cores {
                for _ in 0..p_smt {
                    out.push(One { id: 256 + n as u32, group: 0, number: n as u8, core: c as u8, class: p_class });
                    n += 1;
                }
            }
            for c in 0..e_cores {
                out.push(One { id: 256 + n as u32, group: 0, number: n as u8, core: (p_cores + c) as u8, class: u8::from(lpe_cores > 0) });
                n += 1;
            }
            for c in 0..lpe_cores {
                out.push(One { id: 256 + n as u32, group: 0, number: n as u8, core: (p_cores + e_cores + c) as u8, class: 0 });
                n += 1;
            }
            out
        };
        // (name, intel_vendor, p_cores, p_smt, e_cores, lpe_cores, expected_kinds, expected_by_itself, expected_hybrid)
        let cases = [
            ("i9-14900K", true, 8, 2, 16, 0, 2, true, true),
            ("i5-14600K", true, 6, 2, 8, 0, 2, true, true),
            ("i5-13400F", true, 6, 2, 4, 0, 2, true, true),
            ("Core Ultra 7 265K", true, 8, 1, 12, 0, 2, true, true),
            ("Core Ultra 5 245K", true, 6, 1, 8, 0, 2, true, true),
            ("Core Ultra 7 285H", true, 6, 1, 8, 2, 3, true, true),
            ("i5-12400", true, 6, 2, 0, 0, 1, false, false),
            ("i9-10850K", true, 10, 2, 0, 0, 1, false, false),
            ("Ryzen 7 9800X3D", false, 8, 2, 0, 0, 1, false, false),
            ("Ryzen 5 7600", false, 6, 2, 0, 0, 1, false, false),
            // Non-Intel hybrid stays off by itself; Intel 4P+8E enables bundle (driver/subrender) but skips hybrid_cores (< 6 fast cores).
            ("AMD hybrid", false, 4, 2, 8, 0, 2, false, false),
            ("i5-12450H", true, 4, 2, 4, 0, 2, true, false),
        ];
        for (name, intel, p, smt, e, lpe, kinds, by_itself, hybrid) in cases {
            let cpu = make(p, smt, e, lpe);
            let topo = topology_of(cpu.len(), &cpu, None, &[]);
            assert_eq!(topo.kinds, kinds, "{name}");
            let mode = intel_try_with(None, intel, topo, false);
            assert_eq!(mode == IntelTry::ByItself, by_itself, "{name} unset");
            // Wine always keeps auto-on off; =0 turns all off; =1 turns on anywhere.
            assert_eq!(intel_try_with(None, intel, topo, true), IntelTry::Off, "{name} wine");
            assert_eq!(intel_try_with(Some(false), intel, topo, false), IntelTry::Off, "{name} =0");
            assert_eq!(intel_try_with(Some(true), intel, topo, false), IntelTry::Explicit, "{name} =1");
            let on = mode != IntelTry::Off;
            assert_eq!(hybrid_eligible(on, false, topo.fast_cores, topo.fast_threads, topo.slow_threads), hybrid, "{name} hybrid");
            assert!(!hybrid_eligible(on, true, topo.fast_cores, topo.fast_threads, topo.slow_threads), "{name} hybrid wine");
        }
        // Individual switch overrides bundle (=0 turns piece off, =1 turns piece on).
        assert!(!switch_with_intel_try(None, false));
        assert!(switch_with_intel_try(None, true));
        assert!(!switch_with_intel_try(Some(false), true));
        assert!(switch_with_intel_try(Some(true), false));
        assert!(!prefer_current_thread(&[]));
        // Host check stays consistent whether tests run on AMD, homogeneous Intel, or an Intel hybrid.
        if std::env::var_os(INTEL_TRY_SWITCH).is_none() {
            let expected = intel_try_with(None, is_intel_cpu(), topology(), crate::few::on_wine());
            assert_eq!(intel_try_mode(), expected);
        }
        let summary = intel_try_summary(
            IntelTry::ByItself,
            Topology { usable: 20, kinds: 2, fast_threads: 8, fast_cores: 8, slow_threads: 12, slow_cores: 12 },
            false,
            [("hybrid_cores", true), ("subrender_by_fast", true), ("driver_efficiency", true)],
        );
        assert!(
            summary.contains("Intel hybrid placement on by itself")
                && summary.contains("2 kinds of cores")
                && summary.contains("hybrid_cores, subrender_by_fast, driver_efficiency")
                && summary.contains("XIAOHU_NATIVE_INTEL_TRY=0"),
            "{summary}"
        );
    }
}
