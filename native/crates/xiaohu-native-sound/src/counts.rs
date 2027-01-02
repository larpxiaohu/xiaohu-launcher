//! What happened since the last line in the log.
use std::fmt::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// A mixer's step: 256 samples at 48 kHz. A reverb block is asked for one step after it was given.
pub const STEP: Duration = Duration::from_nanos(5_333_333);

/// The engine has four steps of mixed sound in hand at the most, 21 ms, and Windows takes nearly two at a time. When its mixer comes later than this after its
/// last step the output has most likely run out: that is heard as a crack, whatever our threads did.
const RUN_OUT: Duration = Duration::from_millis(20);
/// And after so long it had been told to rest.
const RESTED: Duration = Duration::from_secs(1);

/// Count silent and under -60 dB Opus packets in the `sound:` log line (off by itself; no skipping).
pub const QUIET_COUNT_SWITCH: &str = "XIAOHU_NATIVE_SOUND_QUIET_COUNT";
/// Below 16-bit LSB (~-96 dB).
const SILENT_PEAK: f32 = 1.0 / 65_536.0;
/// -60 dB full-scale.
const FAINT_PEAK: f32 = 0.001;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quietness {
    Audible,
    Faint,
    Silent,
}

/// Classifies a decoded packet by peak amplitude: below 16-bit LSB (`Silent`), under -60 dB (`Faint`), or louder (`Audible`).
pub fn quietness(samples: &[f32]) -> Quietness {
    let peak = samples.iter().fold(0.0f32, |most, &s| most.max(s.abs()));
    if peak < SILENT_PEAK {
        Quietness::Silent
    } else if peak < FAINT_PEAK {
        Quietness::Faint
    } else {
        Quietness::Audible
    }
}

fn quiet_suffix(since: Duration, packets: u64, silent: u64, faint: u64, on: bool) -> String {
    if !on {
        return String::new();
    }
    let total = silent + faint;
    let pct = |n: u64| if packets == 0 { 0.0 } else { n as f64 * 100.0 / packets as f64 };
    let secs = since.as_secs_f64();
    if secs < 0.1 {
        return format!(
            "; quiet packets: {silent} silent ({:.1}%), {faint} faint ({:.1}%), {total} under -60 dB ({:.1}%)",
            pct(silent),
            pct(faint),
            pct(total),
        );
    }
    format!(
        "; quiet packets: {:.0}/s silent ({:.1}%), {:.0}/s faint ({:.1}%), {:.0}/s under -60 dB ({:.1}%)",
        silent as f64 / secs,
        pct(silent),
        faint as f64 / secs,
        pct(faint),
        total as f64 / secs,
        pct(total),
    )
}

#[derive(Default)]
pub struct Counts {
    /// Voices begun, and how many there are now.
    pub voices: AtomicU64,
    pub running: AtomicU64,
    pub waves: AtomicU64,
    pub frames: AtomicU64,
    pub frame_time: AtomicU64,
    /// Frames the engine's own thread decoded because none of ours had come by yet.
    pub in_place: AtomicU64,
    /// Updates that left the engine without a sample although its wave was not over.
    pub dry: AtomicU64,
    pub bad_frames: AtomicU64,
    pub packets: AtomicU64,
    pub packet_time: AtomicU64,
    pub bad_packets: AtomicU64,
    /// With [`crate::once`] on: packets that another stream which stood where this one does had just had, how many of them were not decoded again, how
    /// many more another stream had had in the middle of something else, and how often a packet was left for later because another thread was at it.
    pub again: AtomicU64,
    pub spared: AtomicU64,
    pub elsewhere: AtomicU64,
    pub put_off: AtomicU64,
    pub blocks: AtomicU64,
    pub block_time: AtomicU64,
    /// Blocks that were done later than a step after they were given or not taken at all, and the longest any took from there to its end.
    pub late: AtomicU64,
    pub longest: AtomicU64,
    /// The longest a packet took from when it was given to its end. (It has some tens of milliseconds.)
    pub longest_packet: AtomicU64,
    /// When the engine's mixer last began a step, how often it came too late for the output, and the longest it was away.
    mixed: Mutex<Option<Instant>>,
    pub run_out: AtomicU64,
    pub longest_away: AtomicU64,
    /// With [`QUIET_COUNT_SWITCH`] on: decoded Opus packets below 16-bit LSB and between -96 and -60 dB.
    pub silent_packets: AtomicU64,
    pub faint_packets: AtomicU64,
    /// When the last `sound:` line was formatted, for per-second rates.
    said: Mutex<Option<Instant>>,
}

pub fn add(count: &AtomicU64, more: u64) {
    count.fetch_add(more, Relaxed);
}

/// Counts one more and the time since `begun`.
pub fn time(count: &AtomicU64, time: &AtomicU64, begun: Instant) {
    add(count, 1);
    add(time, begun.elapsed().as_nanos() as u64);
}

impl Counts {
    /// The engine's mixer begins a step.
    pub fn mixes(&self, now: Instant) {
        let last = crate::lock(&self.mixed).replace(now);
        if let Some(away) = last.map(|last| now.saturating_duration_since(last)).filter(|&away| away < RESTED) {
            add(&self.run_out, (away > RUN_OUT) as u64);
            self.longest_away.fetch_max(away.as_nanos() as u64, Relaxed);
        }
    }

    pub fn line(&self) -> String {
        self.line_with(false)
    }

    pub fn line_with(&self, quiet_count: bool) -> String {
        let of = |count: &AtomicU64| count.swap(0, Relaxed);
        let ms = |time: &AtomicU64| of(time) as f64 / 1e6;
        let now = Instant::now();
        let since = crate::lock(&self.said).replace(now).map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
        let packets = of(&self.packets);
        let silent = of(&self.silent_packets);
        let faint = of(&self.faint_packets);
        let mut line = String::new();
        // (Only where there is something to say: with the switch off the line is as it was.)
        let once = match [&self.again, &self.spared, &self.elsewhere, &self.put_off].map(of) {
            [0, 0, 0, 0] => String::new(),
            [again, spared, elsewhere, put_off] => format!(
                ", {again} that another stream had just had from the same beginning ({spared} of them not decoded again, {put_off} left for later once), \
                 {elsewhere} more that one had had in the middle of something else"
            ),
        };
        let _ = write!(
            line,
            "sound: {} voices begun, {} now; {} waves, {} frames in {:.0} ms, {} of them in the mixer, {} rings dry, {} frames bad; ",
            of(&self.voices),
            self.running.load(Relaxed),
            of(&self.waves),
            of(&self.frames),
            ms(&self.frame_time),
            of(&self.in_place),
            of(&self.dry),
            of(&self.bad_frames),
        );
        let _ = write!(
            line,
            "Opus {} packets in {:.0} ms, {} bad{}; reverb {} blocks in {:.0} ms, {} late, the longest {:.1} ms; a packet {:.1} ms on its way at the most",
            packets,
            ms(&self.packet_time),
            of(&self.bad_packets),
            once,
            of(&self.blocks),
            ms(&self.block_time),
            of(&self.late),
            ms(&self.longest),
            ms(&self.longest_packet),
        );
        let _ = write!(
            line,
            "; the engine's mixer {} times over {} ms after its last step, the longest {:.1} ms",
            of(&self.run_out),
            RUN_OUT.as_millis(),
            ms(&self.longest_away),
        );
        line.push_str(&quiet_suffix(since, packets, silent, faint, quiet_count));
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_tells_what_happened_since_the_last_one() {
        let counts = Counts::default();
        add(&counts.voices, 3);
        add(&counts.running, 2);
        add(&counts.late, 1);
        let line = counts.line();
        assert!(line.contains("3 voices begun, 2 now") && line.contains("1 late"), "{line}");
        let line = counts.line();
        assert!(line.contains("0 voices begun, 2 now") && line.contains("0 late"), "{line}");
        // What streams had from one another is said only where there was some.
        assert!(line.contains("Opus 0 packets in 0 ms, 0 bad; reverb"), "{line}");
        add(&counts.packets, 9);
        add(&counts.again, 4);
        add(&counts.spared, 3);
        add(&counts.elsewhere, 2);
        let line = counts.line();
        let want = "Opus 9 packets in 0 ms, 0 bad, 4 that another stream had just had from the same beginning (3 of them not decoded again, 0 left for later once), \
                    2 more that one had had in the middle of something else; reverb";
        assert!(line.contains(want), "{line}");
    }

    #[test]
    fn a_mixer_that_comes_too_late_is_counted_and_one_that_rested_is_not() {
        let (counts, begun) = (Counts::default(), Instant::now());
        // (Steps in time, one 25 ms after the last, and one after the sound had been off for a minute.)
        for at in [0, 5, 11, 16, 41, 46, 60_046, 60_051] {
            counts.mixes(begun + Duration::from_millis(at));
        }
        let line = counts.line();
        assert!(line.ends_with("the engine's mixer 1 times over 20 ms after its last step, the longest 25.0 ms"), "{line}");
        assert!(counts.line().ends_with("mixer 0 times over 20 ms after its last step, the longest 0.0 ms"));
    }

    #[test]
    fn quietness_classifies_silent_faint_and_audible_and_formats_per_second_rates() {
        assert_eq!(quietness(&[]), Quietness::Silent);
        assert_eq!(quietness(&[0.0, 1e-6, -1e-5]), Quietness::Silent);
        assert_eq!(quietness(&[0.0, -0.0005, 0.0002]), Quietness::Faint);
        assert_eq!(quietness(&[0.0, 0.001]), Quietness::Audible);
        assert_eq!(quietness(&[0.0, -0.5]), Quietness::Audible);
        assert_eq!(quiet_suffix(Duration::from_secs(10), 1000, 100, 50, false), "");
        assert_eq!(
            quiet_suffix(Duration::from_secs(10), 1000, 100, 50, true),
            "; quiet packets: 10/s silent (10.0%), 5/s faint (5.0%), 15/s under -60 dB (15.0%)"
        );
    }
}
