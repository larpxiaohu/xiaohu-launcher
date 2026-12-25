//! Xiaohu Corner Performance Overlay ([`super::show_in_corner`]).
//!
//! Two modes share the top-left corner:
//! 1. **Compact 1 Hz FPS + FG Pill** (default ON unless `VICTORY_FPS_LINE=0` /
//!    `XIAOHU_FPS_LINE=0`): lock-free frame counter on the hot path, refreshed
//!    strictly once per second (`1 Hz`), copied via direct `CopyTextureRegion`
//!    (`0.000 ms` GPU cost while the settings menu is closed).
//! 2. **Full Xiaohu Performance Panel** (toggled with F9 or the settings menu,
//!    or started open with `XIAOHU_PERF_OVERLAY=1` / `VICTORY_PANEL=1`): live
//!    FPS & FG rate, frame-time graph, 1% / 0.1% lows, GPU busy %, RAM, VRAM
//!    pool breakdown, and pipeline compilation counts, refreshed at 4 Hz.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// Samples reserved for one minute at up to 500 frames per second. Higher
/// rates can still grow the deque without shortening the retained window.
const MINUTE_SAMPLES: usize = 32_768;

/// Toggles of the full stats panel so far, odd while it shows; [`UNREAD`]
/// until the environment was read.
static TOGGLES: AtomicU32 = AtomicU32::new(UNREAD);
const UNREAD: u32 = u32::MAX;

fn env_truthy(name: &str) -> Option<bool> {
    let v = std::env::var(name).ok()?;
    Some(!matches!(v.trim().to_ascii_lowercase().as_str(), "" | "0" | "false" | "off" | "no"))
}

/// [`TOGGLES`], read from `XIAOHU_PERF_OVERLAY` or `VICTORY_PANEL` the first time.
fn toggles() -> u32 {
    let t = TOGGLES.load(Ordering::Acquire);
    if t != UNREAD {
        return t;
    }
    let on = env_truthy("XIAOHU_PERF_OVERLAY")
        .or_else(|| env_truthy("VICTORY_PANEL"))
        .unwrap_or(false);
    let _ = TOGGLES.compare_exchange(UNREAD, u32::from(on), Ordering::AcqRel, Ordering::Acquire);
    TOGGLES.load(Ordering::Acquire)
}

fn pill_flag() -> &'static AtomicBool {
    static PILL_ON: OnceLock<AtomicBool> = OnceLock::new();
    PILL_ON.get_or_init(|| {
        // Default ON matching Xiaohu v2.3.1 (`VICTORY_FPS_LINE=0` disables it).
        let on = env_truthy("XIAOHU_FPS_LINE")
            .or_else(|| env_truthy("VICTORY_FPS_LINE"))
            .unwrap_or(true);
        AtomicBool::new(on)
    })
}

/// Whether the compact 1 Hz corner FPS + FG pill is enabled.
pub fn pill_enabled() -> bool {
    pill_flag().load(Ordering::Acquire)
}

/// Enables or disables the compact 1 Hz corner FPS + FG pill at once.
pub fn set_pill_enabled(on: bool) {
    let was = pill_flag().swap(on, Ordering::AcqRel);
    if was == on {
        return;
    }
    let _sampler = sampler::lock();
    if toggles() % 2 == 0 {
        if !on {
            super::hide_corner();
        } else {
            sampler::reset_pill();
        }
    }
}

/// Whether the full performance stats panel (F9) is currently shown.
pub fn stats_open() -> bool {
    toggles() % 2 == 1
}

/// Shows or hides the full performance stats panel at once.
pub fn set_stats_open(on: bool) {
    toggles();
    let _sampler = sampler::lock();
    let cur = TOGGLES.load(Ordering::Acquire);
    if (cur % 2 == 1) == on {
        return;
    }
    TOGGLES.fetch_add(1, Ordering::AcqRel);
    if !on {
        // Under the sampler's lock no frame puts the panel back. The pill
        // comes with its first second counted: until then the corner is
        // empty, not showing the closed panel.
        if !pill_enabled() || closes_at_once() {
            super::hide_corner();
        }
        if pill_enabled() {
            sampler::reset_pill();
        }
    }
}

/// `XIAOHU_PANEL_CLOSES_AT_ONCE` (alias `VICTORY_PANEL_CLOSES_AT_ONCE`, default
/// on): the closed F9 panel goes with the next frame. Off: it stands, with
/// its last numbers, until the pill takes its place a second later.
fn closes_at_once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    crate::perf_flags::env_bool_with_alias(
        &ON,
        "XIAOHU_PANEL_CLOSES_AT_ONCE",
        "VICTORY_PANEL_CLOSES_AT_ONCE",
        "the closed F9 panel goes with the next frame",
    )
}

/// Toggles the full performance stats panel (F9).
pub fn toggle() {
    set_stats_open(!stats_open());
}

/// Whether the foreground window is one of ours.
pub(crate) fn in_front() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let mut pid = 0u32;
    // SAFETY: plain queries of the foreground window.
    unsafe {
        let window = GetForegroundWindow();
        !window.is_invalid()
            && GetWindowThreadProcessId(window, Some(&mut pid)) != 0
            && pid == std::process::id()
    }
}

/// Swap chain presents so far, on either path (the title's frames, and
/// frame generation's own with them).
static PRESENTS: AtomicU64 = AtomicU64::new(0);

/// A swap chain present was made.
pub(crate) fn presented() {
    PRESENTS.fetch_add(1, Ordering::Relaxed);
}

/// Additional swap chain presents made by a frame generator (such as
/// Streamline DLSS-G) on top of the title's own present.
pub(crate) fn presented_more(count: u64) {
    add_generated(&PRESENTS, count);
}

fn add_generated(counter: &AtomicU64, count: u64) {
    if count > 0 {
        counter.fetch_add(count, Ordering::Relaxed);
    }
}

/// The presents counted so far.
#[cfg(test)]
pub(crate) fn presents() -> u64 {
    PRESENTS.load(Ordering::Relaxed)
}

/// The frame line's figures of its last second, as f32 bits (NaN before
/// the first): the card's busy share in percent (NaN too while it is not
/// known), and the megabytes of title memory a frame copied.
static BUSY: AtomicU32 = AtomicU32::new(u32::MAX);
static COPIED: AtomicU32 = AtomicU32::new(u32::MAX);

/// The frame line's figures of the second just counted (`host`'s meter).
pub(crate) fn second(busy_percent: Option<f64>, copied_mb: f64) {
    BUSY.store(
        (busy_percent.unwrap_or(f64::NAN) as f32).to_bits(),
        Ordering::Relaxed,
    );
    COPIED.store((copied_mb as f32).to_bits(), Ordering::Relaxed);
}

pub(crate) use sampler::frame;

/// Frame times (ms) for the 1% low, 0.1% low, and longest frame. Both F9
/// panels use the mean duration of the slowest fraction of title frames.
pub(super) fn frame_lows(times: impl ExactSizeIterator<Item = f32>) -> Option<[f32; 3]> {
    let count = times.len();
    if count < 100 {
        return None;
    }
    let mut samples: Vec<_> = times.collect();
    let one = count.div_ceil(100);
    let tenth = count.div_ceil(1000);
    let descending = |a: &f32, b: &f32| b.total_cmp(a);
    samples.select_nth_unstable_by(one - 1, descending);
    let tail = &mut samples[..one];
    tail.sort_unstable_by(descending);
    Some([tail.iter().sum::<f32>() / one as f32, tail[..tenth].iter().sum::<f32>() / tenth as f32, tail[0]])
}

#[cfg(test)]
#[test]
fn frame_lows_match_the_sorted_tail_across_cutoffs_and_ties() {
    for n in [0usize, 99, 100, 101, 200, 999, 1000, 1001, 3600] {
        let mut times: Vec<_> = (0..n).map(|i| (i * 37 % 53 + 5) as f32).collect();
        let got = frame_lows(times.iter().copied());
        if n < 100 {
            assert_eq!(got, None);
            continue;
        }
        times.sort_by(|a, b| b.total_cmp(a));
        let mean = |k: usize| times[..k].iter().sum::<f32>() / k as f32;
        assert_eq!(got, Some([mean(n.div_ceil(100)), mean(n.div_ceil(1000)), times[0]]));
    }
}

mod sampler {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, MutexGuard, OnceLock};
    use std::time::{Duration, Instant};

    use super::super::{Band, Panel, Row, Span, Tone};
    use super::{BUSY, COPIED, PRESENTS, TOGGLES, pill_enabled, toggles};
    use crate::hostmem::{Place, Pool};

    /// The full stats panel's width in characters.
    const COLUMNS: u16 = 30;
    const GRAPH: usize = COLUMNS as usize * 4;
    /// Full telemetry panel refresh interval (4 Hz).
    const REFRESH: Duration = Duration::from_millis(250);
    /// Video memory (`QueryVideoMemoryInfo`) sampling interval while the full panel is shown (1 Hz).
    const VRAM_REFRESH: Duration = Duration::from_secs(1);
    /// Compact corner FPS + FG pill refresh interval (strictly 1 Hz).
    const PILL_REFRESH_MS: u64 = 1000;
    const RATE_OVER_MS: f32 = 1000.0;
    const LOWS_OVER_MS: f32 = 60_000.0;
    /// The samples of the presents' count the presented rate is over (the
    /// last second's, at [`REFRESH`]).
    const PRESENT_SAMPLES: usize = 5;

    /// Available OS commit floor (`GlobalMemoryStatusEx::ullAvailPageFile < 2 GiB`)
    /// below which allocations begin failing with `0x8007000E`.
    const LOW_COMMIT_BYTES: u64 = 2 << 30;
    /// DXGI `NON_LOCAL` shared GPU usage warning thresholds (% of shared budget).
    const SHARED_WARN_PCT: u64 = 90;
    const SHARED_CRIT_PCT: u64 = 95;
    /// Cadence for checking `GlobalMemoryStatusEx` / warning state (1 Hz).
    const MEM_WARN_CHECK_MS: u64 = 1000;
    /// Periodic throttle between repeated `tracing::warn!` entries while pressure persists.
    const MEM_WARN_LOG_REPEAT_MS: u64 = 30_000;
    const ALERT_RED: [u8; 3] = [255, 88, 88];

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum SharedSeverity {
        Normal,
        /// `>= 90%` and `< 95%` of DXGI `NON_LOCAL` shared GPU budget (amber).
        Warn,
        /// `>= 95%` (including `>= 100%`) of DXGI `NON_LOCAL` shared GPU budget (red).
        Critical,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct MemoryWarning {
        /// Available OS commit in bytes when `ullAvailPageFile < 2 GiB`.
        low_commit_bytes: Option<u64>,
        /// Severity of DXGI `NON_LOCAL` shared GPU memory usage.
        shared_severity: SharedSeverity,
        /// `(used_bytes, budget_bytes)` when `shared_severity != Normal`.
        shared_usage: Option<(u64, u64)>,
    }

    impl MemoryWarning {
        fn is_active(self) -> bool {
            self.low_commit_bytes.is_some() || self.shared_severity != SharedSeverity::Normal
        }
    }

    fn classify_shared_gpu(shared_used: u64, shared_budget: u64) -> SharedSeverity {
        if shared_budget == 0 {
            return SharedSeverity::Normal;
        }
        let used = u128::from(shared_used);
        let budget = u128::from(shared_budget);
        if used * 100 >= budget * u128::from(SHARED_CRIT_PCT) {
            SharedSeverity::Critical
        } else if used * 100 >= budget * u128::from(SHARED_WARN_PCT) {
            SharedSeverity::Warn
        } else {
            SharedSeverity::Normal
        }
    }

    fn classify_low_commit(avail_page_file: Option<u64>) -> Option<u64> {
        avail_page_file.filter(|&avail| avail < LOW_COMMIT_BYTES)
    }

    fn classify_memory_warning(
        avail_page_file: Option<u64>,
        shared_used: u64,
        shared_budget: u64,
    ) -> MemoryWarning {
        let low_commit_bytes = classify_low_commit(avail_page_file);
        let shared_severity = classify_shared_gpu(shared_used, shared_budget);
        let shared_usage = (shared_severity != SharedSeverity::Normal)
            .then_some((shared_used, shared_budget));
        MemoryWarning {
            low_commit_bytes,
            shared_severity,
            shared_usage,
        }
    }

    fn shared_tone(severity: SharedSeverity) -> Tone {
        match severity {
            SharedSeverity::Normal => Tone::Value,
            SharedSeverity::Warn => Tone::Fixed,
            SharedSeverity::Critical => Tone::Rgb(ALERT_RED),
        }
    }

    /// Formats concise live crash-warning overlay lines fitting cleanly inside
    /// `COLUMNS` (30 chars) when OS commit `< 2 GiB` or DXGI shared GPU `>= 90%`.
    fn warning_overlay_lines(warn: MemoryWarning) -> Vec<(String, Tone)> {
        if !warn.is_active() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(4);
        if let Some(avail) = warn.low_commit_bytes {
            out.push((format!("! LOW COMMIT: {:.1} GB LEFT", gb(avail)), Tone::Rgb(ALERT_RED)));
        }
        if let Some((used, budget)) = warn.shared_usage {
            let pct = (u128::from(used) * 100 / u128::from(budget.max(1))).min(999);
            out.push((
                format!("! SHARED GPU {pct}% {:.1}/{:.1}G", gb(used), gb(budget)),
                shared_tone(warn.shared_severity),
            ));
        }
        out.push(("Close apps; sys pagefile".to_owned(), Tone::Fixed));
        out.push(("& ~30 GB free disk space".to_owned(), Tone::Dim));
        out
    }

    fn should_emit_log(last_logged_ms: Option<u64>, now_ms: u64) -> bool {
        match last_logged_ms {
            None => true,
            Some(prev) => now_ms.saturating_sub(prev) >= MEM_WARN_LOG_REPEAT_MS,
        }
    }

    fn query_avail_page_file() -> Option<u64> {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: plain zeroed Win32 struct with `dwLength` initialized.
        let mut ms: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        ms.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: valid sized `MEMORYSTATUSEX` buffer.
        (unsafe { GlobalMemoryStatusEx(&mut ms) } != 0).then_some(ms.ullAvailPageFile)
    }

    struct MemWarnMonitor {
        last: MemoryWarning,
        commit_logged_ms: Option<u64>,
        shared_logged_ms: Option<u64>,
    }

    static MEM_WARN_LAST_MS: AtomicU64 = AtomicU64::new(0);
    static HIDDEN_CHECK_FRAMES: AtomicU64 = AtomicU64::new(0);
    static MEM_WARN: Mutex<MemWarnMonitor> = Mutex::new(MemWarnMonitor {
        last: MemoryWarning {
            low_commit_bytes: None,
            shared_severity: SharedSeverity::Normal,
            shared_usage: None,
        },
        commit_logged_ms: None,
        shared_logged_ms: None,
    });

    /// Checks OS commit (`< 2 GiB`) and DXGI `NON_LOCAL` shared GPU (`>= 90%`)
    /// at most once per second (1 Hz) and emits a one-shot (plus 30 s throttled)
    /// `tracing::warn!` when either triggers.
    fn sample_memory_warning(shared: Option<(u64, u64)>) -> MemoryWarning {
        let now_ms = epoch().elapsed().as_millis() as u64;
        let prev_ms = MEM_WARN_LAST_MS.load(Ordering::Relaxed);
        if prev_ms != 0 && now_ms.saturating_sub(prev_ms) < MEM_WARN_CHECK_MS {
            let mut m = MEM_WARN.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((used, budget)) = shared {
                let sev = classify_shared_gpu(used, budget);
                m.last.shared_severity = sev;
                m.last.shared_usage = (sev != SharedSeverity::Normal).then_some((used, budget));
            }
            return m.last;
        }
        let avail = query_avail_page_file();
        let (shared_used, shared_budget) = shared.unwrap_or_else(|| {
            crate::host::host()
                .and_then(|h| h.video_memory())
                .map_or((0, 0), |[_, _, sb, su]| (su, sb))
        });
        let warn = classify_memory_warning(avail, shared_used, shared_budget);
        let mut m = MEM_WARN.lock().unwrap_or_else(|e| e.into_inner());
        m.last = warn;
        MEM_WARN_LAST_MS.store(now_ms.max(1), Ordering::Release);

        if let Some(left) = warn.low_commit_bytes
            && should_emit_log(m.commit_logged_ms, now_ms)
        {
            m.commit_logged_ms = Some(now_ms);
            tracing::warn!(
                avail_commit_mb = left >> 20,
                avail_commit_gb = format_args!("{:.2}", gb(left)),
                "low Windows commit memory (< 2 GiB left): close background apps and ensure a system-managed pagefile with ~30 GB free disk space to avoid 0x8007000E crashes"
            );
        }
        if let Some((used, budget)) = warn.shared_usage
            && should_emit_log(m.shared_logged_ms, now_ms)
        {
            m.shared_logged_ms = Some(now_ms);
            let pct = (u128::from(used) * 100 / u128::from(budget.max(1))).min(999) as u64;
            tracing::warn!(
                shared_used_mb = used >> 20,
                shared_budget_mb = budget >> 20,
                shared_pct = pct,
                "DXGI shared GPU memory at {pct}% (>= 90% of budget): lower texture quality or disable frame generation, close background apps, and ensure a system-managed pagefile with ~30 GB free disk space to avoid 0x8007000E crashes"
            );
        }
        warn
    }

    fn epoch() -> Instant {
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        *EPOCH.get_or_init(Instant::now)
    }

    // Lock-free 1 Hz pill counters: 59 out of 60 frames never touch a mutex.
    static PILL_FRAMES: AtomicU64 = AtomicU64::new(0);
    static PILL_LAST_MS: AtomicU64 = AtomicU64::new(0);
    static PILL_LAST_PRESENTS: AtomicU64 = AtomicU64::new(0);

    pub(super) fn reset_pill() {
        PILL_FRAMES.store(0, Ordering::Relaxed);
        PILL_LAST_MS.store(0, Ordering::Relaxed);
        PILL_LAST_PRESENTS.store(PRESENTS.load(Ordering::Relaxed), Ordering::Relaxed);
    }

    /// Builds the sleek Xiaohu 1 Hz corner FPS + FG pill panel (appending
    /// concise crash-warning lines only while OS commit `< 2 GiB` or DXGI
    /// shared GPU `>= 90%`).
    fn pill_panel(fps: f64, fg_fps: Option<f64>, warn: MemoryWarning) -> Panel {
        let fps_val = format!("{fps:.1}");
        let mut spans = vec![
            span(0, "FPS:", Tone::Dim),
            span(5, fps_val.clone(), Tone::Heading),
        ];
        let mut col = 5 + fps_val.len() as u16;
        if let Some(fg) = fg_fps {
            col += 3; // vertical separator gap drawn by Band::Pill before "FG:"
            let fg_val = format!("{fg:.1}");
            spans.push(span(col, "FG:", Tone::Rgb([246, 174, 42])));
            col += 4;
            spans.push(span(col, fg_val.clone(), Tone::Rgb([255, 214, 88])));
            col += fg_val.len() as u16;
        }
        let mut columns = col.max(10);
        let mut rows = vec![Row { band: Band::Pill, spans }];
        for (text, tone) in warning_overlay_lines(warn) {
            columns = columns.max(xiaohu_core::i18n::display_width(&text) as u16);
            rows.push(Row {
                band: Band::Plain,
                spans: vec![span(0, text, tone)],
            });
        }
        Panel { columns, rows }
    }

    /// Caches DXGI `video_memory_groups()` for the full stats panel so the present
    /// thread queries the driver at most once per second instead of on every 4 Hz
    /// panel refresh.
    #[derive(Default)]
    struct VramCache {
        last: Option<(Instant, Option<[[u64; 4]; 2]>)>,
    }

    impl VramCache {
        fn get_or_refresh(
            &mut self,
            now: Instant,
            query: impl FnOnce() -> Option<[[u64; 4]; 2]>,
        ) -> Option<[[u64; 4]; 2]> {
            if let Some((at, groups)) = self.last
                && now.saturating_duration_since(at) < VRAM_REFRESH
            {
                return groups;
            }
            let groups = query();
            self.last = Some((now, groups));
            groups
        }
    }

    /// What the full stats panel is made from, kept while it shows.
    pub(super) struct Sampler {
        toggles: u32,
        last: Instant,
        times: VecDeque<f32>,
        minute: VecDeque<f32>,
        minute_ms: f32,
        refreshed: Option<Instant>,
        presents: VecDeque<(Instant, u64)>,
        vram: VramCache,
    }

    impl Sampler {
        fn new(toggles: u32, now: Instant) -> Self {
            Self {
                toggles,
                last: now,
                times: VecDeque::with_capacity(GRAPH + 1),
                minute: VecDeque::with_capacity(super::MINUTE_SAMPLES),
                minute_ms: 0.0,
                refreshed: None,
                presents: VecDeque::with_capacity(PRESENT_SAMPLES + 1),
                vram: VramCache::default(),
            }
        }

        /// A frame ended `now`. One in which a minimized window waited (`waited`) is in no
        /// graph and no low: they would show it for a minute after the window is back.
        fn ended(&mut self, now: Instant, waited: bool) {
            let ms = now.duration_since(self.last).as_secs_f32() * 1000.0;
            self.last = now;
            if self.refreshed.is_none() || waited {
                return;
            }
            self.times.push_back(ms);
            if self.times.len() > GRAPH {
                self.times.pop_front();
            }
            self.minute.push_back(ms);
            self.minute_ms += ms;
            while self.minute.len() > 1 && self.minute_ms - self.minute[0] >= LOWS_OVER_MS {
                self.minute_ms -= self.minute.pop_front().unwrap_or(0.0);
            }
        }
    }

    static SAMPLER: Mutex<Option<Sampler>> = Mutex::new(None);

    pub(super) fn lock() -> MutexGuard<'static, Option<Sampler>> {
        SAMPLER.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// One of the title's frames reached the host's present.
    pub(crate) fn frame() {
        let full_on = toggles() % 2 == 1;
        if !full_on {
            if !pill_enabled() {
                // Still emit 1 Hz low-commit / shared-GPU log warnings even when
                // the corner overlay is hidden (checked every 64 frames).
                if HIDDEN_CHECK_FRAMES.fetch_add(1, Ordering::Relaxed) & 63 == 0 {
                    let _ = sample_memory_warning(None);
                }
                return;
            }
            // Fast 1 Hz corner FPS + FG pill path (lock-free until 1 s elapses).
            let now_ms = epoch().elapsed().as_millis() as u64;
            let frames = PILL_FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
            let last_ms = PILL_LAST_MS.load(Ordering::Relaxed);
            if last_ms == 0 {
                let _ = PILL_LAST_MS.compare_exchange(0, now_ms.max(1), Ordering::AcqRel, Ordering::Relaxed);
                PILL_LAST_PRESENTS.store(PRESENTS.load(Ordering::Relaxed), Ordering::Relaxed);
                PILL_FRAMES.store(0, Ordering::Relaxed);
                return;
            }
            let elapsed_ms = now_ms.saturating_sub(last_ms);
            if elapsed_ms < PILL_REFRESH_MS {
                return;
            }
            if PILL_LAST_MS
                .compare_exchange(last_ms, now_ms, Ordering::AcqRel, Ordering::Relaxed)
                .is_err()
            {
                return;
            }
            let _held = lock();
            if TOGGLES.load(Ordering::Acquire) % 2 == 1 || !pill_enabled() {
                return;
            }
            let counted = PILL_FRAMES.swap(0, Ordering::Relaxed).max(frames);
            let dt = elapsed_ms as f64 / 1000.0;
            let fps = counted as f64 / dt;
            let now_presents = PRESENTS.load(Ordering::Relaxed);
            let prev_presents = PILL_LAST_PRESENTS.swap(now_presents, Ordering::Relaxed);
            let streamline = crate::slfg::live();
            let each = if streamline {
                crate::slfg::shown_per_frame() - 1
            } else {
                crate::dlssfg::generated_each()
            };
            let fg_fps = if each > 0 {
                let dp = now_presents.saturating_sub(prev_presents);
                let shown = if streamline || dp > 0 { dp as f64 / dt } else { fps * f64::from(each + 1) };
                Some(shown)
            } else {
                None
            };
            let warn = sample_memory_warning(None);
            super::super::show_in_corner(pill_panel(fps, fg_fps, warn));
            return;
        }

        let mut held = lock();
        let t = TOGGLES.load(Ordering::Acquire);
        if t % 2 == 0 {
            return;
        }
        let now = Instant::now();
        if held.as_ref().is_none_or(|s| s.toggles != t) {
            *held = Some(Sampler::new(t, now));
        }
        let s = held.as_mut().expect("made above");
        s.ended(now, crate::minimised::slowed());
        if s.refreshed.is_some_and(|at| now.duration_since(at) < REFRESH) {
            return;
        }
        s.refreshed = Some(now);
        s.presents.push_back((now, PRESENTS.load(Ordering::Relaxed)));
        if s.presents.len() > PRESENT_SAMPLES {
            s.presents.pop_front();
        }
        super::super::show_in_corner(s.panel(now));
    }

    fn span(column: u16, text: impl Into<String>, tone: Tone) -> Span {
        Span {
            column,
            text: text.into(),
            tone,
        }
    }

    fn right(text: impl Into<String>, tone: Tone) -> Span {
        let text = text.into();
        span(COLUMNS.saturating_sub(xiaohu_core::i18n::display_width(&text) as u16), text, tone)
    }

    fn line(label: &str, value: impl Into<String>, tone: Tone) -> Row {
        Row {
            band: Band::Plain,
            spans: vec![span(0, label, Tone::Dim), right(value, tone)],
        }
    }

    fn rate_and_time(ms: f32) -> String {
        let time = if ms < 99.95 { format!("{ms:.1}") } else { format!("{ms:.0}") };
        format!("{:>3.0} fps {time:>6} ms", 1000.0 / ms.max(0.001))
    }

    fn gb(bytes: u64) -> f64 {
        bytes as f64 / f64::from(1u32 << 30)
    }

    fn size(bytes: u64) -> String {
        if bytes >= 1 << 30 { format!("{:.1} GB", gb(bytes)) } else { format!("{} MB", bytes >> 20) }
    }

    fn colour(pool: Pool) -> [u8; 3] {
        match pool {
            Pool::Streamed => [96, 168, 255],
            Pool::Textures => [255, 168, 66],
            Pool::Copies => [78, 224, 132],
            Pool::FedHeap => [246, 206, 72],
            Pool::Geometry => [190, 134, 255],
            Pool::RayTracing => [255, 104, 132],
            Pool::Bind => [84, 218, 218],
            Pool::FrameGen => [248, 132, 212],
            Pool::Sharpen => [140, 232, 176],
            Pool::Stabilise => [255, 236, 200],
            Pool::Upload => [174, 204, 96],
            Pool::ReadBack => [212, 170, 128],
            Pool::Diagnostics => [168, 168, 204],
            Pool::AliasPool => [232, 236, 124],
        }
    }

    const GENERATED: [u8; 3] = [72, 228, 134];
    const FREE: [u8; 3] = [112, 132, 162];
    const OTHER: [u8; 3] = [136, 140, 150];
    const UNNAMED: [u8; 3] = [84, 92, 110];
    const ROW_LEAST: u64 = 64 << 20;

    /// The card's memory as use / the system budget, then the layer's
    /// target (the kept textures' limit) on its own row and the system
    /// budget still left. The target can be below the system budget,
    /// especially with a launch cap: crossing it need not mean the system
    /// budget has run out.
    fn vram(rows: &mut Vec<Row>, budget: u64, used: u64, target: Option<u64>) {
        if budget == 0 {
            rows.push(line("VRAM", format!("{:.1} GB", gb(used)), Tone::Value));
            return;
        }
        let tone = if used > budget { Tone::Fixed } else { Tone::Value };
        rows.push(line("VRAM", format!("{:.1} / {:.1} GB", gb(used), gb(budget)), tone));
        if let Some(target) = target {
            rows.push(line(
                xiaohu_core::i18n::text("perf.vram_target"),
                format!("{:.1} GB", gb(target)),
                if used > target { Tone::Fixed } else { Tone::Value },
            ));
        }
        // Round down to whole MiB so even a small overrun stays negative.
        let left = (i128::from(budget) - i128::from(used)) >> 20;
        rows.push(line(xiaohu_core::i18n::text("perf.budget_left"), format!("{left} MB"), tone));
        // Why there are no generated frames though a generator is on.
        if let Some([free, need]) = crate::fgroom::waiting().filter(|_| crate::dlssfg::generated_each() != 0) {
            rows.push(line(
                xiaohu_core::i18n::text("perf.fg_waits"),
                format!("{free}/{need} MB"),
                Tone::Fixed,
            ));
        }
    }

    fn memory(rows: &mut Vec<Row>, budget: u64, used: u64) {
        let a = crate::hostmem::now();
        let mut parts: Vec<(&str, u64, [u8; 3])> =
            a.largest(Place::Card).into_iter().map(|(p, bytes)| (p.name(), bytes, colour(p))).collect();
        if a.free[Place::Card as usize] > 0 {
            parts.push((xiaohu_core::i18n::text("perf.heaps_free"), a.free[Place::Card as usize], FREE));
        }
        parts.sort_by_key(|&(_, bytes, _)| std::cmp::Reverse(bytes));
        let named = a.total(Place::Card);
        let unnamed = used.saturating_sub(named);
        let scale = budget.max(used).max(named).max(1);
        let share = |bytes: u64| (u128::from(bytes) * u128::from(u16::MAX) / u128::from(scale)) as u16;
        let meter = |parts: Vec<(u16, [u8; 3])>, mark: Option<u16>, thick: u8| Row {
            band: Band::Meter { parts, mark, thick },
            spans: Vec::new(),
        };
        let stacked = parts.iter().map(|&(_, bytes, c)| (share(bytes), c)).chain([(share(unnamed), UNNAMED)]).collect();
        rows.push(meter(stacked, Some(share(budget)), 4));
        if unnamed > 0 {
            let at = parts.iter().position(|p| p.1 < unnamed).unwrap_or(parts.len());
            parts.insert(at, (xiaohu_core::i18n::text("perf.unnamed_vram"), unnamed, UNNAMED));
        }
        let small: u64 = parts.iter().filter(|p| p.1 < ROW_LEAST).map(|p| p.1).sum();
        parts.retain(|p| p.1 >= ROW_LEAST);
        if small > 0 {
            parts.push((xiaohu_core::i18n::text("perf.smaller_pools"), small, OTHER));
        }
        for (name, bytes, c) in parts {
            let tone = if c == UNNAMED { Tone::Dim } else { Tone::Rgb(c) };
            let spans = vec![span(0, name, tone), right(size(bytes), Tone::Text)];
            rows.push(Row { band: Band::Plain, spans });
            rows.push(meter(vec![(share(bytes), c)], None, 2));
        }
    }

    fn memory_usage_text(used: u64, total: u64) -> String {
        format!("{:.1} / {:.1} GB", gb(used), gb(total))
    }

fn show_physical_memory() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let enabled = xiaohu_core::switch::on("XIAOHU_OVERLAY_PHYSICAL_RAM") || xiaohu_core::switch::on("VICTORY_OVERLAY_PHYSICAL_RAM");
        tracing::info!(enabled, "XIAOHU_OVERLAY_PHYSICAL_RAM");
        enabled
    })
}

    impl Sampler {
        fn panel(&mut self, now: Instant) -> Panel {
            let mut rows = vec![Row {
                band: Band::Section,
                spans: vec![
                    span(1, "XIAOHU // PERF", Tone::Value),
                    right(xiaohu_core::version::vtag(), Tone::Dim),
                ],
            }];

            let streamline = crate::slfg::live();
            let each = if streamline {
                crate::slfg::shown_per_frame() - 1
            } else {
                crate::dlssfg::generated_each()
            };
            let shown = match (self.presents.front(), self.presents.back()) {
                (Some(&(t0, c0)), Some(&(t1, c1))) if each > 0 && t1 > t0 => {
                    Some((c1 - c0) as f64 / t1.duration_since(t0).as_secs_f64())
                }
                _ => None,
            };
            let (mut n, mut sum) = (0u32, 0.0f32);
            for &ms in self.times.iter().rev() {
                if sum >= RATE_OVER_MS {
                    break;
                }
                (n, sum) = (n + 1, sum + ms);
            }
            let longest = self.times.iter().copied().fold(0.0f32, f32::max);
            let mut head = Vec::new();
            if n > 0 {
                let rate = format!("{:.0}", n as f32 * 1000.0 / sum);
                let mut after = rate.chars().count() as u16 * 2 + 1;
                head.push(span(0, rate, Tone::Heading));
                if let Some(shown) = shown {
                    let shown = format!("({shown:.0})");
                    let width = shown.chars().count() as u16;
                    head.push(span(after, shown, Tone::Rgb(GENERATED)));
                    after += width + 1;
                }
                head.push(span(after, "fps", Tone::Dim));
                head.push(right(format!("{:.1} ms", sum / n as f32), Tone::Value));
            } else {
                head.push(span(0, "-", Tone::Dim));
                head.push(span(3, "fps", Tone::Dim));
            }
            rows.push(Row { band: Band::Head, spans: head });

            let mut sorted: Vec<f32> = self.times.iter().copied().collect();
            sorted.sort_by(f32::total_cmp);
            let median = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
            let top = longest.max(1000.0 / 30.0);
            let bars = self
                .times
                .iter()
                .map(|&ms| {
                    let tone = if ms > 1.5 * median { Tone::Fixed } else { Tone::Value };
                    ((ms / top * 255.0).clamp(0.0, 255.0) as u8, tone)
                })
                .collect();
            rows.push(Row {
                band: Band::Bars(bars),
                spans: Vec::new(),
            });
            // The last minute's frames: the slowest hundredth and the
            // slowest thousandth of them, each as the mean of those
            // frames' times (at least one frame), and the longest.
            if let Some([one, tenth, longest]) = super::frame_lows(self.minute.iter().copied()) {
                rows.push(line(xiaohu_core::i18n::text("perf.1pct_low"), rate_and_time(one), Tone::Value));
                rows.push(line(xiaohu_core::i18n::text("perf.01pct_low"), rate_and_time(tenth), Tone::Value));
                rows.push(line(xiaohu_core::i18n::text("perf.longest"), rate_and_time(longest), Tone::Dim));
            } else {
                for key in ["perf.1pct_low", "perf.01pct_low", "perf.longest"] {
                    rows.push(line(xiaohu_core::i18n::text(key), "-", Tone::Dim));
                }
            }
            // The card's last second, from the frame line.
            let [busy, copied] =
                [&BUSY, &COPIED].map(|v| f32::from_bits(v.load(Ordering::Relaxed)));
            if !copied.is_nan() {
                let busy = if busy.is_nan() {
                    "-".to_owned()
                } else {
                    format!("{busy:.0}%")
                };
                rows.push(line(
                    "GPU",
                    format!("{busy}  {copied:.0} MB/frame"),
                    Tone::Value,
                ));
            }
            // System physical RAM (used / installed), separate from the
            // process's committed private memory below.
            if show_physical_memory() && let Some(mem) = crate::host::physical_memory() {
                let used = mem.total_bytes.saturating_sub(mem.available_bytes);
                rows.push(line(
                    "RAM",
                    memory_usage_text(used, mem.total_bytes),
                    Tone::Value,
                ));
            }
            // Memory: the process's committed private memory, labelled
            // Commit, not RAM: it counts pages committed whether in the PC's
            // physical memory or not, so it reads above the resident figure
            // (`crate::host::private_bytes`: one counter, no walk of the
            // working set on the present thread).
            // Processor: the game's share and the whole PC's, of all logical
            // processors together (`crate::host::cpu_percent`, refreshed twice a second).
            if let Some((game, pc)) = crate::host::cpu_percent() {
                let tone = if pc >= 90.0 { Tone::Fixed } else { Tone::Value };
                rows.push(line("CPU", format!("game {game:.0}%  PC {pc:.0}%"), tone));
            }
            rows.push(line("Commit", format!("{:.1} GB", gb(crate::host::private_bytes())), Tone::Value));
            let groups = self
                .vram
                .get_or_refresh(now, || crate::host::host().and_then(|h| h.video_memory_groups()));
            let warn = sample_memory_warning(groups.map(|g| (g[1][1], g[1][0])));
            if let Some(g) = groups {
                vram(&mut rows, g[0][0], g[0][1], crate::cardmem::figures().map(|f| f.target()));
                memory(&mut rows, g[0][0], g[0][1]);
                let shared_sev = classify_shared_gpu(g[1][1], g[1][0]);
                if g[1][1] >= (1 << 29) || shared_sev != SharedSeverity::Normal {
                    rows.push(line(
                        xiaohu_core::i18n::text("perf.shared"),
                        format!("{:.1} / {:.1} GB", gb(g[1][1]), gb(g[1][0])),
                        shared_tone(shared_sev),
                    ));
                }
            }
            for (idx, (text, tone)) in warning_overlay_lines(warn).into_iter().enumerate() {
                let band = if idx == 0 {
                    Band::Notice { amber: true }
                } else {
                    Band::Plain
                };
                rows.push(Row {
                    band,
                    spans: vec![span(0, text, tone)],
                });
            }

            let [made, loaded, making, waiting] = crate::pipeline::host_counts();
            rows.push(line(xiaohu_core::i18n::text("perf.pipelines"), format!("{}", made + loaded), Tone::Value));
            if waiting > 0 {
                let queued = waiting.saturating_sub(making);
                rows.push(line(
                    xiaohu_core::i18n::text("perf.compiling"),
                    xiaohu_core::i18n::format("perf.compiling_detail", &[&making, &queued]),
                    Tone::Fixed,
                ));
            }
            Panel { columns: COLUMNS, rows }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const GIB: u64 = 1 << 30;
        const MIB: u64 = 1 << 20;

        #[test]
        fn vram_distinguishes_the_target_from_the_system_budget() {
            let mut rows = Vec::new();
            vram(&mut rows, 8 << 30, 7 << 30, Some(6 << 30));
            assert_eq!(rows[0].spans[1].text, "7.0 / 8.0 GB");
            assert_eq!(rows[1].spans[1].text, "6.0 GB");
            assert_eq!(rows[1].spans[1].tone, Tone::Fixed);
            assert_eq!(rows[2].spans[1].text, "1024 MB");
            assert_eq!(rows[2].spans[1].tone, Tone::Value);

            for (used, left, tone) in [(1 << 30, "0 MB", Tone::Value), ((1 << 30) + 1, "-1 MB", Tone::Fixed)] {
                rows.clear();
                vram(&mut rows, 1 << 30, used, None);
                assert_eq!(rows.len(), 2);
                assert_eq!(rows[1].spans[1].text, left);
                assert_eq!(rows[1].spans[1].tone, tone);
            }
            rows.clear();
            vram(&mut rows, 0, 1 << 30, None);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].spans[1].text, "1.0 GB");
        }

        #[test]
        fn shared_gpu_and_low_commit_classifiers_trigger_before_oom() {
            let shared_budget = 8_000 * MIB;
            // Below 90%: normal.
            assert_eq!(classify_shared_gpu(shared_budget * 89 / 100, shared_budget), SharedSeverity::Normal);
            assert_eq!(classify_shared_gpu(0, 0), SharedSeverity::Normal);
            // 90%-94%: amber warning before hitting 100% / 0x8007000E.
            assert_eq!(classify_shared_gpu(shared_budget * 90 / 100, shared_budget), SharedSeverity::Warn);
            assert_eq!(classify_shared_gpu(shared_budget * 94 / 100, shared_budget), SharedSeverity::Warn);
            // >= 95% and > 100%: red critical alert.
            assert_eq!(classify_shared_gpu(shared_budget * 95 / 100, shared_budget), SharedSeverity::Critical);
            assert_eq!(classify_shared_gpu(shared_budget + 256 * MIB, shared_budget), SharedSeverity::Critical);

            assert_eq!(shared_tone(SharedSeverity::Normal), Tone::Value);
            assert_eq!(shared_tone(SharedSeverity::Warn), Tone::Fixed);
            assert_eq!(shared_tone(SharedSeverity::Critical), Tone::Rgb(ALERT_RED));

            // OS commit warning triggers strictly below 2 GiB.
            assert_eq!(classify_low_commit(None), None);
            assert_eq!(classify_low_commit(Some(2 * GIB)), None);
            assert_eq!(classify_low_commit(Some(4 * GIB)), None);
            assert_eq!(classify_low_commit(Some(2 * GIB - 1)), Some(2 * GIB - 1));
            assert_eq!(classify_low_commit(Some(512 * MIB)), Some(512 * MIB));
        }

        #[test]
        fn warning_overlay_lines_fit_panel_columns_and_include_pagefile_guidance() {
            let ok = classify_memory_warning(Some(8 * GIB), 4 * GIB, 8 * GIB);
            assert!(!ok.is_active());
            assert!(warning_overlay_lines(ok).is_empty());

            let low_commit = classify_memory_warning(Some(1_400 * MIB), 4 * GIB, 8 * GIB);
            assert!(low_commit.is_active());
            let lines = warning_overlay_lines(low_commit);
            assert!(lines[0].0.contains("LOW COMMIT"), "{lines:?}");
            assert!(lines.iter().any(|(l, _)| l.contains("pagefile")), "{lines:?}");
            assert!(lines.iter().any(|(l, _)| l.contains("30 GB")), "{lines:?}");
            for (l, _) in &lines {
                assert!(l.chars().count() <= usize::from(COLUMNS), "line too wide for panel: {l:?}");
            }

            let high_shared = classify_memory_warning(Some(10 * GIB), 7_400 * MIB, 7_900 * MIB);
            assert!(high_shared.is_active());
            assert_eq!(high_shared.shared_severity, SharedSeverity::Warn);
            let shared_lines = warning_overlay_lines(high_shared);
            assert!(shared_lines[0].0.contains("SHARED GPU"), "{shared_lines:?}");
            assert!(shared_lines.iter().any(|(l, _)| l.contains("30 GB")), "{shared_lines:?}");
            for (l, _) in &shared_lines {
                assert!(l.chars().count() <= usize::from(COLUMNS), "line too wide for panel: {l:?}");
            }

            // One-shot + 30s throttle check.
            assert!(should_emit_log(None, 0));
            assert!(!should_emit_log(Some(1_000), 10_000));
            assert!(should_emit_log(Some(1_000), 31_000));
        }

        #[test]
        fn vram_cache_queries_at_most_once_per_second() {
            fn ask(
                cache: &mut VramCache,
                calls: &mut u32,
                now: Instant,
                next: Option<[[u64; 4]; 2]>,
            ) -> Option<[[u64; 4]; 2]> {
                cache.get_or_refresh(now, || {
                    *calls += 1;
                    next
                })
            }

            let mut cache = VramCache::default();
            let t0 = Instant::now();
            let mut calls = 0u32;
            let s1 = [[8 * GIB, 5 * GIB, 0, 0], [16 * GIB, 1 * GIB, 0, 0]];
            let s2 = [[8 * GIB, 6 * GIB, 0, 0], [16 * GIB, 2 * GIB, 0, 0]];

            // First sample runs immediately.
            assert_eq!(ask(&mut cache, &mut calls, t0, Some(s1)), Some(s1));
            assert_eq!(calls, 1);

            // Intermediate 4 Hz refreshes within 1 s reuse the cached value.
            for ms in [250u64, 500, 750, 999] {
                assert_eq!(ask(&mut cache, &mut calls, t0 + Duration::from_millis(ms), Some(s2)), Some(s1));
                assert_eq!(calls, 1);
            }

            // At 1 s the cache refreshes once, then holds again until 2 s.
            assert_eq!(ask(&mut cache, &mut calls, t0 + Duration::from_secs(1), Some(s2)), Some(s2));
            assert_eq!(calls, 2);
            assert_eq!(ask(&mut cache, &mut calls, t0 + Duration::from_millis(1500), Some(s1)), Some(s2));
            assert_eq!(calls, 2);

            // `None` results are also throttled for 1 s so a failing adapter is not hammered.
            assert_eq!(ask(&mut cache, &mut calls, t0 + Duration::from_secs(2), None), None);
            assert_eq!(calls, 3);
            assert_eq!(ask(&mut cache, &mut calls, t0 + Duration::from_millis(2500), Some(s1)), None);
            assert_eq!(calls, 3);
            assert_eq!(ask(&mut cache, &mut calls, t0 + Duration::from_secs(3), Some(s1)), Some(s1));
            assert_eq!(calls, 4);
        }
    }

    #[cfg(test)]
    mod physical_memory_tests {
        use super::memory_usage_text;

        #[test]
        fn memory_usage_text_shows_used_and_total_in_gib() {
            const GIB: u64 = 1 << 30;
            assert_eq!(memory_usage_text(8 * GIB, 32 * GIB), "8.0 / 32.0 GB");
        }

        #[test]
        fn sampler_reserves_a_minute_without_growth_at_500_fps() {
            let mut s = super::Sampler::new(1, std::time::Instant::now());
            let capacity = s.minute.capacity();
            assert!(capacity >= super::super::MINUTE_SAMPLES);
            for _ in 0..super::super::MINUTE_SAMPLES {
                s.minute.push_back(1.0);
            }
            assert_eq!(s.minute.capacity(), capacity);
        }

        #[test]
        fn a_minimized_windows_frames_are_in_no_graph_and_no_low() {
            use std::time::{Duration, Instant};
            let mut now = Instant::now();
            let mut s = super::Sampler::new(1, now);
            s.refreshed = Some(now);
            let mut play = |s: &mut super::Sampler, frames: u32, ms: u64, waited: bool| {
                for _ in 0..frames {
                    now += Duration::from_millis(ms);
                    s.ended(now, waited);
                }
            };
            play(&mut s, 100, 10, false);
            play(&mut s, 100, 33, true);
            play(&mut s, 1, 10, false);
            assert_eq!(s.minute.len(), 101);
            assert!(s.minute.iter().chain(&s.times).all(|&ms| ms < 11.0));
            assert!((s.minute_ms - 1010.0).abs() < 1.0);
        }

        #[test]
        fn physical_memory_reports_sane_totals() {
            let mem = crate::host::physical_memory()
                .expect("GlobalMemoryStatusEx should report physical memory");
            assert!(mem.total_bytes > 0);
            assert!(mem.available_bytes <= mem.total_bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_the_panel_empties_the_corner_at_once() {
        use super::super::{Panel, Place, SLOTS, show_in_corner};
        let corner = || SLOTS[Place::Corner as usize].shown.load(Ordering::Acquire);
        set_stats_open(true);
        show_in_corner(Panel { columns: 30, rows: Vec::new() });
        assert!(corner());
        set_stats_open(false);
        assert!(!corner(), "the closed panel is not shown until the pill's first second is counted");
        assert!(!stats_open());
    }

    #[test]
    fn presented_more_tracks_generated_swapchain_presents() {
        let counter = AtomicU64::new(1);
        add_generated(&counter, 0);
        assert_eq!(counter.load(Ordering::Relaxed), 1);
        add_generated(&counter, 2);
        assert_eq!(counter.load(Ordering::Relaxed), 1 + 2);
    }
}
