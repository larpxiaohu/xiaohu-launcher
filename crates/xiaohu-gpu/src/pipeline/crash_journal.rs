//! What the driver's compiler was at when a run ended without an end
//! (`XIAOHU_FIRST_START` with AMD and Intel cards; a child of `make`).
//!
//! A crash inside a driver's compiler can take the whole program with it, past
//! every handler of ours (AMD's guard, `make::amd_guard`, catches one kind on
//! our own workers; Intel's compiler ends the process itself). What was made
//! before is on disk, but the next start came to the same pipeline and died
//! again, for ever. So each pipeline the driver compiles is named in a small
//! file while it is at it, and:
//! - an end of the run by itself (menu, Alt-F4, the console window closed)
//!   empties the file; a compile that came back without the device stays in it
//!   ([`Journal::lost`]);
//! - names found in it at the next start are suspects: each is compiled with
//!   nothing else in the compiler. The one that ends the run again is then
//!   the only name in the file. One that returns is no suspect any more;
//! - a pipeline at which three runs ended, two of them while it was alone, is
//!   refused without asking the driver, and said so. (Not at the second: a
//!   player who ends the game by force twice in the first minutes finds the
//!   same long compile under way each time.) A shader replacement that is
//!   refused is made from the title's own program instead, as ever.
//!
//! The names go with the driver and the translator (`amd_guard::fingerprint`):
//! an update of either asks the driver again.

use super::*;
use std::io::Read;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use xiaohu_core::pipeline_in_flight::{ShaderRef, format_shaders};

/// The names under way, one line of [`LINE`] bytes each after the header.
const RUNNING_FILE: &str = "compiling.txt";
/// The suspects and how many runs ended at each.
const ENDS_FILE: &str = "compile-crashes.txt";
const LINE: usize = 160;
const LINES: usize = 32;
/// How long a compile waits for a suspect, and a suspect for the others. Then
/// it goes on beside them: no wait here may hold the game for ever.
const PATIENCE: Duration = Duration::from_secs(120);

/// How many runs ended while a pipeline was compiled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Ends {
    /// With others under way: any of them may have been the cause.
    among: u32,
    /// With nothing else under way.
    alone: u32,
}

impl Ends {
    fn suspect(self) -> bool {
        self.among > 0 || self.alone > 0
    }

    fn left_out(self) -> bool {
        self.alone >= 2 && self.among.saturating_add(self.alone) >= 3
    }
}

struct Running {
    name: String,
    thread: u32,
    /// It holds [`State::alone`].
    alone: bool,
}

struct State {
    lines: [Option<Running>; LINES],
    /// A suspect is compiled, or waits for the others to finish.
    alone: bool,
    known: HashMap<String, Ends>,
    /// The run ends, by itself or without its device: nothing is named any more.
    over: bool,
}

struct Journal {
    file: std::fs::File,
    ends: PathBuf,
    fp: String,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Debug, PartialEq, Eq)]
enum Begun {
    Line(usize),
    /// Goes on without a line (none free, or the run is over).
    Unlisted,
    LeftOut,
}

fn header(fp: &str) -> String {
    format!("compiling fp={fp}")
}

fn line_of(text: &str) -> [u8; LINE] {
    let mut out = [b' '; LINE];
    let n = text.len().min(LINE - 1);
    out[..n].copy_from_slice(&text.as_bytes()[..n]);
    out[LINE - 1] = b'\n';
    out
}

/// The pipeline's shaders as the log names them, a replacement marked as one.
fn name_of(shaders: &[ShaderRef]) -> String {
    let mut name = format_shaders(shaders);
    name.truncate(LINE - 1);
    name
}

/// The names in a [`RUNNING_FILE`] of this driver and translator.
fn parse_running(text: &str, fp: &str) -> Vec<String> {
    let mut lines = text.lines().map(str::trim);
    if lines.next() != Some(header(fp).as_str()) {
        return Vec::new();
    }
    let mut names: Vec<String> = Vec::new();
    for line in lines {
        if !line.is_empty() && !names.iter().any(|n| n == line) {
            names.push(line.to_owned());
        }
    }
    names
}

fn parse_ends(text: &str, fp: &str) -> HashMap<String, Ends> {
    let mut known = HashMap::new();
    for line in text.lines() {
        let Some((head, name)) = line.split_once(" | ") else { continue };
        let value = |key: &str| head.split_whitespace().find_map(|word| word.strip_prefix(key));
        if value("fp=") != Some(fp) {
            continue;
        }
        let number = |key: &str| value(key).and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
        let ends = Ends { among: number("among="), alone: number("alone=") };
        if ends.suspect() {
            known.insert(name.trim().to_owned(), ends);
        }
    }
    known
}

fn ends_text(known: &HashMap<String, Ends>, fp: &str) -> String {
    let mut lines: Vec<String> = known
        .iter()
        .map(|(name, e)| format!("among={} alone={} fp={fp} | {name}\n", e.among, e.alone))
        .collect();
    lines.sort();
    format!(
        "# Pipelines the driver's compiler was at when the game ended without an end. Delete this file to try all again.\n{}",
        lines.concat()
    )
}

/// The last run ended with `running` under way.
fn count_ends(known: &mut HashMap<String, Ends>, running: &[String]) {
    for name in running {
        let ends = known.entry(name.clone()).or_default();
        if running.len() == 1 {
            ends.alone = ends.alone.saturating_add(1);
        } else {
            ends.among = ends.among.saturating_add(1);
        }
    }
}

fn left_until(until: Instant) -> Option<Duration> {
    until.checked_duration_since(Instant::now()).filter(|left| !left.is_zero())
}

impl Journal {
    /// Reads what the last run left and starts an empty file. Fails while
    /// another copy of the program has the file open.
    fn open(dir: &Path, fp: String) -> std::io::Result<Journal> {
        const FILE_SHARE_READ: u32 = 1;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .share_mode(FILE_SHARE_READ)
            .open(dir.join(RUNNING_FILE))?;
        let mut before = Vec::new();
        (&file).read_to_end(&mut before)?;
        let running = parse_running(&String::from_utf8_lossy(&before), &fp);
        let ends = dir.join(ENDS_FILE);
        let mut known = parse_ends(&std::fs::read_to_string(&ends).unwrap_or_default(), &fp);
        let journal = Journal {
            file,
            ends,
            fp,
            state: Mutex::new(State {
                lines: [const { None }; LINES],
                alone: false,
                known: HashMap::new(),
                over: false,
            }),
            changed: Condvar::new(),
        };
        if !running.is_empty() {
            count_ends(&mut known, &running);
            // Before the other file is emptied: the names stand in one of the two.
            journal.save(&known);
            tracing::warn!(
                running = ?running,
                "pipelines (XIAOHU_FIRST_START): the last run ended while the driver compiled these; each is compiled alone now"
            );
        }
        for (name, ends) in known.iter().filter(|(_, ends)| ends.left_out()) {
            tracing::warn!(
                pipeline = %name,
                among = ends.among,
                alone = ends.alone,
                file = %journal.ends.display(),
                "pipelines (XIAOHU_FIRST_START): each run ended while the driver compiled this one; it is left out (delete the file to try it again)"
            );
        }
        journal.lock().known = known;
        let mut empty = Vec::with_capacity(LINE * (LINES + 1));
        empty.extend_from_slice(&line_of(&header(&journal.fp)));
        for _ in 0..LINES {
            empty.extend_from_slice(&line_of(""));
        }
        journal.file.set_len(0)?;
        journal.file.seek_write(&empty, 0)?;
        Ok(journal)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, known: &HashMap<String, Ends>) {
        if let Err(e) = std::fs::write(&self.ends, ends_text(known, &self.fp)) {
            tracing::warn!(error = %e, file = %self.ends.display(), "pipelines (XIAOHU_FIRST_START): the compiler's crashes could not be noted");
        }
    }

    /// In the system's memory at once, which outlives this process.
    fn write(&self, line: usize, text: &str) {
        let _ = self.file.seek_write(&line_of(text), (LINE * (line + 1)) as u64);
    }

    fn begin(&self, name: String, thread: u32, patience: Duration) -> Begun {
        let mut state = self.lock();
        let ends = state.known.get(&name).copied().unwrap_or_default();
        if ends.left_out() {
            return Begun::LeftOut;
        }
        let until = Instant::now() + patience;
        while state.alone {
            let Some(left) = left_until(until) else { break };
            state = self.changed.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        let alone = ends.suspect() && !state.alone;
        if alone {
            state.alone = true;
            while state.lines.iter().any(Option::is_some) {
                let Some(left) = left_until(until) else { break };
                state = self.changed.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
            }
        }
        let free = if state.over { None } else { state.lines.iter().position(Option::is_none) };
        let Some(line) = free else {
            if alone {
                state.alone = false;
                self.changed.notify_all();
            }
            return Begun::Unlisted;
        };
        self.write(line, &name);
        state.lines[line] = Some(Running { name, thread, alone });
        Begun::Line(line)
    }

    /// The driver came back from the compile on `line`, with whatever answer.
    fn end(&self, line: usize) {
        let mut state = self.lock();
        let Some(done) = state.lines[line].take() else { return };
        self.write(line, "");
        if done.alone {
            state.alone = false;
        }
        if state.known.remove(&done.name).is_some() {
            self.save(&state.known);
        }
        drop(state);
        self.changed.notify_all();
    }

    /// The device was gone when the compile on `line` came back. Intel's
    /// compiler has been seen to fault inside a compile and the run to end for
    /// a removed device after it, so the name stays in the file. What is made
    /// after it fails for the same reason and is not named.
    fn lost(&self, line: usize) {
        let mut state = self.lock();
        state.over = true;
        if state.lines[line].take().is_some_and(|lost| lost.alone) {
            state.alone = false;
        }
        drop(state);
        self.changed.notify_all();
    }

    /// `thread` never comes back from the driver (`make::amd_guard`, which
    /// keeps a list of its own).
    fn gone(&self, thread: u32) {
        let mut state = self.lock();
        for line in 0..LINES {
            if state.lines[line].as_ref().is_none_or(|r| r.thread != thread) {
                continue;
            }
            self.write(line, "");
            if state.lines[line].take().is_some_and(|lost| lost.alone) {
                state.alone = false;
            }
        }
        drop(state);
        self.changed.notify_all();
    }

    /// The run ends by itself.
    fn close(&self) {
        let mut state = self.lock();
        state.over = true;
        for line in 0..LINES {
            if state.lines[line].is_some() {
                self.write(line, "");
            }
        }
    }

    fn suspects(&self, shader: &str) -> bool {
        self.lock().known.keys().any(|name| name.starts_with(shader))
    }
}

static JOURNAL: OnceLock<Option<Journal>> = OnceLock::new();

/// `None` on NVIDIA cards, without the switch, and in a child of the offline
/// build (its parent watches it, `preload_process`).
fn journal() -> Option<&'static Journal> {
    JOURNAL
        .get_or_init(|| {
            let other_card = crate::intelgen::is_intel_host() || xiaohu_shader::emit::host_is_amd();
            if !first_start::on() || !other_card || preload_process::child_active() {
                return None;
            }
            let dir = crate::pipeline::blobs::dir()?;
            let opened = std::fs::create_dir_all(dir)
                .and_then(|()| Journal::open(dir, amd_guard::fingerprint()));
            match opened {
                Ok(journal) => Some(journal),
                Err(e) => {
                    tracing::warn!(error = %e, "pipelines (XIAOHU_FIRST_START): the driver's compiles are not noted; a crash in one repeats at the next start");
                    None
                }
            }
        })
        .as_ref()
}

/// A compile the driver is at; dropped when it came back.
pub(in crate::pipeline) struct Compiling {
    journal: &'static Journal,
    line: usize,
}

impl Compiling {
    /// Instead of the drop: see [`Journal::lost`].
    pub(in crate::pipeline) fn lost(self) {
        self.journal.lost(self.line);
        std::mem::forget(self);
    }
}

impl Drop for Compiling {
    fn drop(&mut self) {
        self.journal.end(self.line);
    }
}

pub(in crate::pipeline) enum Asked {
    /// Keep it until the driver came back.
    Go(Option<Compiling>),
    /// The driver is not to be asked.
    LeftOut,
}

/// Right before the driver compiles a pipeline of `shaders` (not for one with
/// its blob).
pub(in crate::pipeline) fn ask(shaders: &[ShaderRef]) -> Asked {
    let Some(journal) = journal() else { return Asked::Go(None) };
    match journal.begin(name_of(shaders), crate::host::thread_id(), PATIENCE) {
        Begun::Line(line) => Asked::Go(Some(Compiling { journal, line })),
        Begun::Unlisted => Asked::Go(None),
        Begun::LeftOut => Asked::LeftOut,
    }
}

/// See [`Journal::gone`].
pub(super) fn gone(thread: u32) {
    if let Some(journal) = JOURNAL.get().and_then(Option::as_ref) {
        journal.gone(thread);
    }
}

/// Whether a run ended while a pipeline whose first shader is `stage` `hash`
/// was compiled: not to be tried where nobody asks for it.
pub(super) fn suspected(stage: &str, hash: &str) -> bool {
    journal().is_some_and(|j| j.suspects(&format!("{stage} {hash}")))
}

/// At the end of a run that ends by itself.
pub(in crate::pipeline) fn close() {
    if let Some(journal) = JOURNAL.get().and_then(Option::as_ref) {
        journal.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FP: &str = "0123456789abcdef";
    const A: &str = "mesh 1911a12654d5fc2a, pixel f91ee51aedf0b7ba";
    const B: &str = "compute be6ce5d849d51127 (replacement)";

    fn folder(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xiaohu-crash-journal-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn open(dir: &Path) -> Journal {
        Journal::open(dir, FP.to_owned()).unwrap()
    }

    fn begin(j: &Journal, name: &str, thread: u32) -> Begun {
        j.begin(name.to_owned(), thread, Duration::ZERO)
    }

    fn ends(j: &Journal, name: &str) -> Ends {
        j.lock().known.get(name).copied().unwrap_or_default()
    }

    #[test]
    fn a_pipeline_that_ends_every_run_is_left_out_at_the_fourth_start() {
        let dir = folder("alone");
        for run in 0..3u32 {
            let j = open(&dir);
            assert_eq!(ends(&j, A), Ends { among: 0, alone: run });
            // What came back is not remembered; the run then ends inside A.
            assert_eq!(begin(&j, B, 1), Begun::Line(0));
            j.end(0);
            assert_eq!(begin(&j, A, 1), Begun::Line(0));
        }
        let j = open(&dir);
        assert_eq!(begin(&j, A, 1), Begun::LeftOut);
        assert_eq!(begin(&j, B, 1), Begun::Line(0));
        drop(j);
        // Another driver or translator: asked again.
        let j = Journal::open(&dir, "fedcba9876543210".to_owned()).unwrap();
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        drop(j);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn of_several_under_way_the_guilty_one_is_found_alone() {
        let dir = folder("among");
        let j = open(&dir);
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        assert_eq!(begin(&j, B, 2), Begun::Line(1));
        drop(j);
        // B comes back alone and is cleared; A ends two more runs.
        for alone in 0..2u32 {
            let j = open(&dir);
            assert_eq!(ends(&j, A), Ends { among: 1, alone });
            assert_eq!(ends(&j, B), Ends { among: 1 - alone, alone: 0 });
            assert_eq!(begin(&j, B, 2), Begun::Line(0));
            j.end(0);
            assert!(j.suspects("mesh 1911a12654d5fc2a"));
            assert!(!j.suspects("compute be6ce5d849d51127"));
            assert_eq!(begin(&j, A, 1), Begun::Line(0));
        }
        let j = open(&dir);
        assert_eq!(begin(&j, A, 1), Begun::LeftOut);
        drop(j);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_end_by_itself_and_a_caught_crash_leave_no_suspect() {
        let dir = folder("clean");
        let j = open(&dir);
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        j.close();
        assert_eq!(begin(&j, B, 2), Begun::Unlisted, "threads still compile while the game ends");
        drop(j);
        let j = open(&dir);
        assert!(j.lock().known.is_empty());
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        j.gone(1);
        drop(j);
        let j = open(&dir);
        assert!(j.lock().known.is_empty());
        drop(j);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_compile_that_lost_the_device_stays_a_suspect() {
        let dir = folder("lost");
        let j = open(&dir);
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        assert_eq!(begin(&j, B, 2), Begun::Line(1));
        j.lost(0);
        // One beside it that comes back, and all after it: not named.
        j.end(1);
        assert_eq!(begin(&j, B, 2), Begun::Unlisted);
        j.close();
        drop(j);
        let j = open(&dir);
        assert_eq!(ends(&j, A), Ends { among: 0, alone: 1 });
        assert_eq!(ends(&j, B), Ends::default());
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        j.lost(0);
        assert!(!j.lock().alone, "nobody waits for it while the run ends");
        drop(j);
        let j = open(&dir);
        assert_eq!(ends(&j, A), Ends { among: 0, alone: 2 });
        drop(j);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nothing_is_compiled_beside_a_suspect() {
        let dir = folder("gate");
        let j = open(&dir);
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        drop(j);
        let j = open(&dir);
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        assert!(j.lock().alone);
        std::thread::scope(|scope| {
            let other = scope.spawn(|| j.begin(B.to_owned(), 2, Duration::from_secs(60)));
            std::thread::sleep(Duration::from_millis(50));
            assert!(!other.is_finished(), "it waits for the suspect");
            j.end(0);
            assert_eq!(other.join().unwrap(), Begun::Line(0));
        });
        // A came back: no suspect, and nobody waits for it again.
        assert_eq!(begin(&j, A, 1), Begun::Line(1));
        assert!(!j.lock().alone);
        drop(j);
        // Out of patience a compile goes on beside a suspect.
        let j = open(&dir);
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        assert_eq!(begin(&j, "compute 00000000000000aa", 2), Begun::Line(1));
        // One whose thread never comes back sets the others free too.
        j.gone(1);
        assert!(!j.lock().alone);
        drop(j);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_second_copy_of_the_program_does_not_take_the_file() {
        let dir = folder("second");
        let j = open(&dir);
        assert!(Journal::open(&dir, FP.to_owned()).is_err());
        drop(j);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_files_survive_damage() {
        assert!(parse_running("", FP).is_empty());
        assert!(parse_running("\0\0\0", FP).is_empty());
        let text = format!("{}\n{A}   \n\n{A}\n{B}\n", header(FP));
        assert_eq!(parse_running(&text, FP), [A, B]);
        assert!(parse_running(&text, "other").is_empty());
        let known = HashMap::from([(A.to_owned(), Ends { among: 1, alone: 2 })]);
        let text = format!("{}among=x fp={FP} | junk\nhalf a li", ends_text(&known, FP));
        assert_eq!(parse_ends(&text, FP), known);
        assert!(parse_ends(&text, "other").is_empty());
    }
}
