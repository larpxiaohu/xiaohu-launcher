//! Two lines for a player's log about picture faults never reproduced on our own cards: street
//! and traffic lights that flash at night, and colours in flat bands.
//!
//! **Lights.** The title draws one box or cone around each light near the camera, instanced,
//! into a coarse grid of the view ([`VOLUMES`]); the lighting programs then read which lights
//! touch a tile. The glow around a lamp is a sprite of its own ([`GLOWS`]). Both counts are
//! the title's, taken where its draws are recorded, so they say on which side a flashing
//! light is lost: a list that shrinks for one to three frames and comes back is the title's;
//! a steady list beside lights a player sees flash means the bytes, the card's work or the
//! display behind it.
//!
//! **Bands.** Filters and overlays that change the finished picture load into the game's
//! process. Those that are there are named, each once ([`say_layers`]).
//!
//! Cost: one byte tested at a direct indexed draw; for the eight or so draws a frame that are
//! lights a clock read and a lock nobody else holds.

use std::sync::Mutex;

/// The pixel program of the light volumes (one instance a light).
const VOLUMES: &str = "5ad3a82b1c3cc63a";
/// The vertex program of the glows (six indices a glow).
const GLOWS: &str = "9453de2c1f865e27";

/// Draws into one list no further apart than this are one pass.
const SAME_PASS_US: u64 = 2_000;
/// The same while the frame's number is the same: Windows can take the processor from the
/// recording thread between two of a pass's draws, and half a pass would count as a flash.
const SAME_FRAME_US: u64 = 10_000;
/// A list that came back after more frames than this did not flash: the lights had gone.
const MOST_FRAMES: u32 = 3;
/// Fewer lights than this gone are no flash (one car's).
const LEAST_GONE: u32 = 4;
/// The first line, and then one each.
const FIRST_US: u64 = 60_000_000;
const EVERY_US: u64 = 300_000_000;

/// What a graphics pipeline draws of the title's lights.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lights {
    Volumes,
    Glows,
}

impl Lights {
    /// Of a program of a graphics pipeline.
    pub(crate) fn of(stage: &str, hash: &str) -> Option<Self> {
        match (stage, hash) {
            ("pixel", VOLUMES) => Some(Self::Volumes),
            ("vertex", GLOWS) => Some(Self::Glows),
            _ => None,
        }
    }

    fn drawn_by(self, indices: u32, instances: u32) -> u32 {
        match self {
            Self::Volumes => instances,
            Self::Glows => (indices / 6).saturating_mul(instances),
        }
    }
}

/// The draws of one list that follow each other.
#[derive(Clone, Copy, Debug, Default)]
struct Pass {
    list: usize,
    frame: u64,
    last_us: u64,
    lights: u32,
}

impl Pass {
    /// Whether a draw into `list` now is one more of this pass.
    fn goes_on(&self, list: usize, frame: u64, now_us: u64) -> bool {
        let most = if self.frame == frame { SAME_FRAME_US } else { SAME_PASS_US };
        self.list == list && now_us.saturating_sub(self.last_us) < most
    }
}

/// What a line says, since the line before.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Told {
    frames: u64,
    lights: u64,
    least: u32,
    most: u32,
    flashes: u64,
    /// The flash that lost most: from and to.
    worst: (u32, u32),
}

const NOTHING: Told = Told { frames: 0, lights: 0, least: 0, most: 0, flashes: 0, worst: (0, 0) };

/// The count of one kind of light, frame by frame. A frame can hold several passes (a mirror,
/// a second view): its largest counts.
#[derive(Clone, Copy, Debug, Default)]
struct Series {
    pass: Option<Pass>,
    /// The frame being gathered and its largest pass.
    frame: Option<(u64, u32)>,
    usual: u32,
    /// Since the count fell: the least, and for how many frames.
    low: Option<(u32, u32)>,
    told: Told,
}

impl Series {
    fn drawn(&mut self, list: usize, frame: u64, now_us: u64, lights: u32) {
        if let Some(pass) = &mut self.pass
            && pass.goes_on(list, frame, now_us)
        {
            pass.lights = pass.lights.saturating_add(lights);
            pass.last_us = now_us;
            return;
        }
        if let Some(done) = self.pass.replace(Pass { list, frame, last_us: now_us, lights }) {
            self.passed(done);
        }
    }

    fn passed(&mut self, pass: Pass) {
        if let Some((frame, most)) = &mut self.frame
            && pass.frame <= *frame
        {
            *most = (*most).max(pass.lights);
            return;
        }
        if let Some((_, lights)) = self.frame.replace((pass.frame, pass.lights)) {
            self.judge(lights);
        }
    }

    /// One frame's count.
    fn judge(&mut self, lights: u32) {
        let t = &mut self.told;
        t.least = if t.frames == 0 { lights } else { t.least.min(lights) };
        t.most = t.most.max(lights);
        t.frames += 1;
        t.lights += u64::from(lights);
        let (n, usual) = (u64::from(lights), u64::from(self.usual));
        match self.low {
            None if n * 4 <= usual * 3 && self.usual.saturating_sub(lights) >= LEAST_GONE => {
                self.low = Some((lights, 1));
            }
            None => self.usual = lights,
            Some((low, _)) if n * 10 >= usual * 9 => {
                t.flashes += 1;
                if self.usual - low > t.worst.0 - t.worst.1 {
                    t.worst = (self.usual, low);
                }
                self.low = None;
                self.usual = lights;
            }
            Some((_, frames)) if frames >= MOST_FRAMES => {
                self.low = None;
                self.usual = lights;
            }
            Some((low, frames)) => self.low = Some((low.min(lights), frames + 1)),
        }
    }
}

impl Told {
    fn text(&self, what: &str) -> String {
        if self.frames == 0 {
            return format!("no {what} drawn");
        }
        let mut text = format!(
            "{what} {} to {}, {:.1} in the mean, over {} frames",
            self.least,
            self.most,
            self.lights as f64 / self.frames as f64,
            self.frames
        );
        if self.flashes == 0 {
            // Not "steady": lights gone for longer show in the least alone.
            text.push_str(&format!(", never gone for one to {MOST_FRAMES} frames and back"));
        } else {
            text.push_str(&format!(
                ", {} times gone for one to {MOST_FRAMES} frames and back (the most from {} to {})",
                self.flashes, self.worst.0, self.worst.1
            ));
        }
        text
    }
}

#[derive(Debug)]
struct Watch {
    volumes: Series,
    glows: Series,
    /// When the next line is due (0: no light drawn yet).
    due_us: u64,
}

impl Watch {
    const fn new() -> Self {
        const NONE: Series = Series { pass: None, frame: None, usual: 0, low: None, told: NOTHING };
        Self { volumes: NONE, glows: NONE, due_us: 0 }
    }

    /// Counts a draw. The text of a line that is due.
    fn drawn(&mut self, what: Lights, list: usize, frame: u64, now_us: u64, lights: u32) -> Option<String> {
        match what {
            Lights::Volumes => self.volumes.drawn(list, frame, now_us, lights),
            Lights::Glows => self.glows.drawn(list, frame, now_us, lights),
        }
        if self.due_us == 0 {
            self.due_us = now_us + FIRST_US;
        }
        if now_us < self.due_us {
            return None;
        }
        self.due_us = now_us + EVERY_US;
        let volumes = std::mem::replace(&mut self.volumes.told, NOTHING);
        let glows = std::mem::replace(&mut self.glows.told, NOTHING);
        Some(format!("{}; {}", volumes.text("lights near the camera"), glows.text("glows")))
    }
}

static WATCH: Mutex<Watch> = Mutex::new(Watch::new());

/// A direct indexed draw of the title's lights went into `list`.
#[cold]
pub(crate) fn drawn(what: Lights, list: usize, indices: u32, instances: u32) {
    let (frame, now) = (crate::frame::current(), crate::host::now_us());
    let lights = what.drawn_by(indices, instances);
    let line = WATCH.lock().unwrap_or_else(|e| e.into_inner()).drawn(what, list, frame, now, lights);
    if let Some(line) = line {
        tracing::info!("the title's lights, as it draws them: {line}");
        // Not on this thread, which records the frame.
        look_aside(say_layers);
    }
}

/// The first look at the modules ([`say_layers`]), asked for where a swap chain is made: the
/// presenter's lock is held there and Windows' loader may be busy, so on a thread of its own, and
/// once in a run. Later looks come with the lines of the lights.
pub(crate) fn say_layers_at_the_swap_chain() {
    static ASKED: std::sync::Once = std::sync::Once::new();
    look_aside_once(&ASKED, say_layers);
}

fn look_aside_once(asked: &std::sync::Once, look: impl FnOnce() + Send + 'static) {
    asked.call_once(|| look_aside(look));
}

fn look_aside(look: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name("xiaohu-layer-look".into()).spawn(look);
}

/// Says which modules of other programs that hook or change the picture are in this process
/// ([`xiaohu_core::guests`]): all at the first look, when the swap chain is made, and later those
/// that came since. RivaTuner's beside frame generation that runs gets a warning. It asks Windows'
/// loader for every module: only through [`look_aside`].
fn say_layers() {
    if let Some(line) = xiaohu_core::guests::look() {
        tracing::info!("{line}");
    }
    warn_of_rivatuner(crate::dlssfg::live_name());
}

/// Warns, once in a run, of RivaTuner's hook beside frame generation by `generator` (`None`: none
/// runs, nothing is said).
pub(crate) fn warn_of_rivatuner(generator: Option<&str>) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static SAID: AtomicBool = AtomicBool::new(false);
    if generator.is_none() || SAID.load(Ordering::Relaxed) {
        return;
    }
    if let Some(line) = rivatuner_note(rivatuner_inside(), generator)
        && !SAID.swap(true, Ordering::Relaxed)
    {
        tracing::warn!("{line}");
    }
}

fn rivatuner_inside() -> bool {
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    let name = windows::core::HSTRING::from(xiaohu_core::guests::RTSS_HOOKS);
    // SAFETY: a plain query with a name that lives through it; no reference is taken.
    unsafe { GetModuleHandleW(&name) }.is_ok()
}

/// The warning. It holds for every generator: each presents more often than the title does, from a
/// thread that keeps the pictures' times, and RivaTuner's hook and frame limit sit in every present.
fn rivatuner_note(inside: bool, generator: Option<&str>) -> Option<String> {
    let generator = generator.filter(|_| inside)?;
    Some(format!(
        "RTSSHooks64.dll (RivaTuner Statistics Server, also used by MSI Afterburner) is in the game's process beside \
         {generator} frame generation: its hook and its frame limit can hold up, stall or crash the generated frames. \
         If they come unevenly or stop, set its frame limit for victory.exe to 0 or its detection level to None"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME_US: u64 = 20_000;

    /// The counts of successive frames, one pass each, and two frames more to end the last.
    fn judged(counts: &[u32]) -> Told {
        let mut s = Series::default();
        let mut all = counts.to_vec();
        all.extend([0, 0]);
        for (i, n) in all.into_iter().enumerate() {
            // The same list comes round again and again.
            s.drawn(0x1000, i as u64, i as u64 * FRAME_US, n);
        }
        s.told
    }

    #[test]
    fn a_list_that_shrinks_and_comes_back_flashed() {
        for gone in 1..=MOST_FRAMES as usize {
            let mut counts = vec![50; 10];
            counts.extend(vec![20; gone]);
            counts.extend([49; 10]);
            let told = judged(&counts);
            assert_eq!((told.flashes, told.worst), (1, (50, 20)), "gone for {gone} frames");
        }
    }

    #[test]
    fn lights_left_behind_and_single_ones_are_no_flash() {
        // The camera turned away and back later.
        let mut counts = vec![50; 10];
        counts.extend([20; 10]);
        counts.extend([50; 10]);
        assert_eq!(judged(&counts).flashes, 0);
        // Slowly fewer, as a street is left.
        assert_eq!(judged(&[43, 40, 37, 34, 31, 28, 25, 23, 23]).flashes, 0);
        // One of three.
        assert_eq!(judged(&[3, 3, 2, 3, 3, 0, 3]).flashes, 0);
        // None at all, then some.
        assert_eq!(judged(&[0, 0, 0, 60, 60]).flashes, 0);
    }

    #[test]
    fn the_kinds_of_volume_of_a_pass_are_one_count() {
        let mut s = Series::default();
        for frame in 0..4u64 {
            let at = frame * FRAME_US;
            // Two boxes, fifteen, one, 34 cones, within half a millisecond.
            for (i, n) in [2u32, 15, 1, 34].into_iter().enumerate() {
                s.drawn(0x1000, frame, at + 80 * (i as u64), n);
            }
            // A mirror's few in another list.
            s.drawn(0x2000, frame, at + 5_000, 6);
        }
        // Frames 0 to 2 are over, frame 3 is still gathered.
        assert_eq!(s.told, Told { frames: 3, lights: 156, least: 52, most: 52, flashes: 0, worst: (0, 0) });
    }

    #[test]
    fn a_pass_the_thread_was_held_up_in_is_no_flash() {
        let mut s = Series::default();
        for frame in 0..12u64 {
            for (i, n) in [2u32, 15, 1, 34].into_iter().enumerate() {
                let held = if frame == 5 && i == 3 { 6_000 } else { 0 };
                s.drawn(0x1000, frame, frame * FRAME_US + 80 * (i as u64) + held, n);
            }
        }
        assert_eq!((s.told.least, s.told.most, s.told.flashes), (52, 52, 0));
    }

    #[test]
    fn a_line_comes_after_a_minute_and_starts_anew() {
        let mut w = Watch::new();
        assert_eq!(w.drawn(Lights::Volumes, 1, 0, 5, 10), None);
        assert_eq!(w.drawn(Lights::Volumes, 1, 1, FRAME_US, 10), None);
        let line = w.drawn(Lights::Volumes, 1, 2, FIRST_US + 5, 10).expect("due");
        assert!(line.starts_with("lights near the camera 10 to 10, 10.0 in the mean, over 1 frames, never"), "{line}");
        assert!(line.ends_with("; no glows drawn"), "{line}");
        assert_eq!(w.volumes.told, NOTHING);
        assert_eq!(w.drawn(Lights::Volumes, 1, 3, FIRST_US + FRAME_US, 10), None);
    }

    /// Whoever makes the swap chain does not wait for the look, and one is enough.
    #[test]
    fn the_look_at_the_swap_chain_is_made_aside_and_once() {
        use std::sync::mpsc::channel;
        use std::time::Duration;
        let asked = std::sync::Once::new();
        let (go, wait) = channel::<()>();
        let (done, looked) = channel();
        let again = done.clone();
        look_aside_once(&asked, move || {
            wait.recv_timeout(Duration::from_secs(20)).expect("the caller went on meanwhile");
            done.send(std::thread::current().id()).expect("the test waits");
        });
        look_aside_once(&asked, move || again.send(std::thread::current().id()).expect("the test waits"));
        go.send(()).expect("the look still waits");
        assert_ne!(looked.recv().expect("one look"), std::thread::current().id());
        assert!(looked.recv().is_err(), "a second look was made");
    }

    #[test]
    fn rivatuner_is_warned_of_beside_every_generator_and_only_then() {
        use crate::dlssfg::Generator;
        for generator in [Generator::Dlss, Generator::Fsr, Generator::Mvfg] {
            let line = rivatuner_note(true, Some(generator.name())).expect(generator.name());
            assert!(line.contains(&format!("beside {} frame generation", generator.name())), "{line}");
            assert_eq!(rivatuner_note(false, Some(generator.name())), None);
        }
        assert_eq!(rivatuner_note(true, None), None);
    }

    #[test]
    fn the_programs_are_known_and_counted_by_how_they_are_drawn() {
        assert_eq!(Lights::of("pixel", VOLUMES), Some(Lights::Volumes));
        assert_eq!(Lights::of("vertex", GLOWS), Some(Lights::Glows));
        assert_eq!(Lights::of("vertex", VOLUMES), None);
        assert_eq!(Lights::Volumes.drawn_by(42, 34), 34);
        assert_eq!(Lights::Glows.drawn_by(78, 1), 13);
    }
}
