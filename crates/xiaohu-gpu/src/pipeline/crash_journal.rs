//! What the driver's compiler was at when it ended a run
//! (`XIAOHU_COMPILE_JOURNAL`, for AMD and Intel cards, off until a player with
//! one has tried it; a child of `make`).
//!
//! A crash inside a driver's compiler can take the whole program with it, past
//! every handler of ours (AMD's guard, `make::amd_guard`, catches one kind on
//! our own workers; Intel's compiler ends the process itself). What was made
//! before is on disk, but the next start came to the same pipeline and died
//! again, for ever. So each pipeline the driver compiles is named in a small
//! file while it is at it, and:
//! - names found in it at the next start are suspects, if the run crashed
//!   there (below): each is compiled with nothing else in the compiler. The one
//!   that ends the run again is then the only name in the file. One that
//!   returns is no suspect any more;
//! - a pipeline at which three runs crashed, two of them while it was alone, is
//!   refused without asking the driver, and said so. A shader replacement that
//!   is refused is made from the title's own program instead, as ever.
//!
//! A run ends in the middle of a compile for other reasons too, and a player
//! who ends the game three times at the same long compile must not lose that
//! pipeline. A name is blamed only with a crash for it:
//! - our crash handler saw one, on the thread of that compile or in a module of
//!   the compiler's ([`crashed`]); one anywhere else clears the file;
//! - or nothing of ours saw the end, and the launcher wrote down that the
//!   program ended with the code of a crash ([`a_crash`]). Not that of the task
//!   manager, a closed window or a card that was lost. A program that was
//!   started without the launcher has no such witness.
//!
//! And nothing is left out for good:
//! - the names go with the driver and the translator (`amd_guard::fingerprint`):
//!   an update of either asks the driver again;
//! - after [`AGAIN_DAYS`] days without a crash there one left out is asked
//!   again, alone. One more crash at it leaves it out for as long again.
//!
//! A name is the key of the whole pipeline, its state and its root signature
//! too: others with the same shaders are not touched.
//!
//! It costs a compile two short writes into a file that stays open, which the
//! system keeps in its memory; a load from a blob costs nothing. A thread the
//! title waits for does not wait long for a suspect ([`TITLE_PATIENCE`]).

use super::*;
use std::io::{Read, Write};
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use xiaohu_core::pipeline_in_flight::{ShaderRef, format_shaders};

/// The names under way, one line of [`LINE`] bytes each after the header. A
/// second copy of the program has one with its own number in the name.
const RUNNING_FILE: &str = "compiling.txt";
/// The suspects and how many runs crashed at each.
const ENDS_FILE: &str = "compile-crashes.txt";
const LINE: usize = 160;
const LINES: usize = 32;
/// Before a name our crash handler found guilty.
const GUILTY: char = '!';
/// How long a compile waits for a suspect, and a suspect for the others. Then
/// it goes on beside them: no wait here may hold the game for ever.
const PATIENCE: Duration = Duration::from_secs(120);
/// The same where the title stands still for the pipeline: well below the 30 s
/// after which it ends itself.
const TITLE_PATIENCE: Duration = Duration::from_secs(4);
/// How often a wait looks whether the title stands still for it by now.
const LOOK: Duration = Duration::from_millis(250);
/// A pipeline left out is asked for again so many days after the last crash at
/// it.
const AGAIN_DAYS: u32 = 3;
/// A suspect nobody compiled for so many days is forgotten.
const FORGET_DAYS: u32 = 30;
/// So many are kept, the latest.
const MOST_KNOWN: usize = 256;

/// How many runs crashed while a pipeline was compiled.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Ends {
    /// With others under way: any of them may have been the cause.
    among: u32,
    /// With nothing else under way.
    alone: u32,
    /// The day of the last of them, counted from 1970.
    day: u32,
    /// Its shaders, for the reader and for [`suspected`].
    shaders: String,
}

impl Ends {
    fn left_out(&self) -> bool {
        self.alone >= 2 && self.among.saturating_add(self.alone) >= 3
    }

    /// Left out long enough: one more crash alone is needed for it from now on.
    /// (A clock that was put back does not keep it out for longer.)
    fn ask_again(&mut self, today: u32) {
        if self.left_out() && self.day.abs_diff(today) >= AGAIN_DAYS {
            (self.among, self.alone) = (1, 1);
        }
    }
}

/// How the launcher saw the last run end.
#[derive(Clone, Copy, Debug)]
struct LastRun {
    code: i32,
    /// In seconds from 1970.
    ended: u64,
}

struct Running {
    key: String,
    /// The whole line.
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

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The day of `seconds`, both counted from 1970.
fn day_of(seconds: u64) -> u32 {
    u32::try_from(seconds / 86_400).unwrap_or(u32::MAX)
}

fn header(fp: &str, began: u64) -> String {
    format!("compiling fp={fp} began={began}")
}

fn line_of(text: &str) -> [u8; LINE] {
    let mut out = [b' '; LINE];
    let n = text.len().min(LINE - 1);
    out[..n].copy_from_slice(&text.as_bytes()[..n]);
    out[LINE - 1] = b'\n';
    out
}

/// The pipeline by its key, and its shaders as the log names them, a
/// replacement marked as one.
fn name_of(key: &[u8; 16], shaders: &[ShaderRef]) -> String {
    let mut name = format!("{} {}", crate::pipeline::blobs::format_hex16(key), format_shaders(shaders));
    // (With room for the mark.)
    name.truncate(LINE - 1 - GUILTY.len_utf8());
    name
}

/// The key and the shaders of a line, if it is whole: the PC can go off in the
/// middle of one.
fn parse_name(line: &str) -> Option<(&str, &str)> {
    let hex = |text: &str, n: usize| text.len() == n && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    let (key, shaders) = line.split_once(' ')?;
    let mut words = shaders.split([' ', ',']);
    let stage = words.next()?;
    let a_stage = !stage.is_empty() && stage.bytes().all(|b| b.is_ascii_lowercase());
    let whole = shaders == "none" || (a_stage && words.next().is_some_and(|hash| hex(hash, 16)));
    (whole && hex(key, 32)).then_some((key, shaders))
}

/// Whether a process that ended with `code` crashed. The compiler ends it with a
/// fail-fast; what no handler of ours saw of the others is here too. Not the
/// codes of the task manager (1), a closed window (0xC000013A), a lost card
/// (0x887A....) or a file that is missing.
fn a_crash(code: i32) -> bool {
    matches!(
        code as u32,
        0xC000_0005 | 0xC000_001D | 0xC000_0094 | 0xC000_0096 | 0xC000_00FD | 0xC000_0374 | 0xC000_0409 | 0xC000_041D
    )
}

/// The names in the [`RUNNING_FILE`] of a run with this driver and translator
/// that a crash is to blame on: those marked, else all if the run crashed.
fn parse_running(text: &str, fp: &str, last: Option<LastRun>) -> Vec<(String, String)> {
    let mut lines = text.lines().map(str::trim);
    let head = format!("compiling fp={fp} began=");
    let Some(began) = lines
        .next()
        .and_then(|line| line.strip_prefix(head.as_str()))
        .and_then(|began| began.parse::<u64>().ok())
    else {
        return Vec::new();
    };
    let mut names: Vec<(bool, String, String)> = Vec::new();
    for line in lines {
        let guilty = line.starts_with(GUILTY);
        if let Some((key, shaders)) = parse_name(line.trim_start_matches(GUILTY))
            && !names.iter().any(|(_, known, _)| known == key)
        {
            names.push((guilty, key.to_owned(), shaders.to_owned()));
        }
    }
    let marked = names.iter().any(|(guilty, ..)| *guilty);
    // (The launcher's note is of that run only if it was written after the run began.)
    let crashed = last.is_some_and(|last| a_crash(last.code) && last.ended >= began);
    names
        .into_iter()
        .filter(|(guilty, ..)| *guilty || (!marked && crashed))
        .map(|(_, key, shaders)| (key, shaders))
        .collect()
}

/// A suspect a line, and a line `back` for one that has come back since.
fn parse_ends(text: &str, fp: &str) -> HashMap<String, Ends> {
    let mut known = HashMap::new();
    for line in text.lines() {
        let Some((head, name)) = line.split_once(" | ") else { continue };
        let value = |key: &str| head.split_whitespace().find_map(|word| word.strip_prefix(key));
        if value("fp=") != Some(fp) {
            continue;
        }
        if head.starts_with("back ") {
            known.remove(name.trim());
            continue;
        }
        let Some((key, shaders)) = parse_name(name.trim()) else { continue };
        let number = |key: &str| value(key).and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
        let ends = Ends {
            among: number("among="),
            alone: number("alone="),
            day: number("day="),
            shaders: shaders.to_owned(),
        };
        if ends.among > 0 || ends.alone > 0 {
            known.insert(key.to_owned(), ends);
        }
    }
    known
}

fn ends_text(known: &HashMap<String, Ends>, fp: &str) -> String {
    let mut lines: Vec<(&String, &Ends)> = known.iter().collect();
    lines.sort_by(|a, b| b.1.day.cmp(&a.1.day).then_with(|| a.0.cmp(b.0)));
    let mut text =
        String::from("# Pipelines the driver's compiler crashed at. Delete this file to try all again.\n");
    for (key, e) in lines.into_iter().take(MOST_KNOWN) {
        text.push_str(&format!("among={} alone={} day={} fp={fp} | {key} {}\n", e.among, e.alone, e.day, e.shaders));
    }
    text
}

/// A run crashed with `running` under way, some time up to `today`.
fn count_ends(known: &mut HashMap<String, Ends>, running: &[(String, String)], today: u32) {
    for (key, shaders) in running {
        let ends = known.entry(key.clone()).or_default();
        ends.day = today;
        ends.shaders.clone_from(shaders);
        if running.len() == 1 {
            ends.alone = ends.alone.saturating_add(1);
        } else {
            ends.among = ends.among.saturating_add(1);
        }
    }
}

/// `text` in the place of the file at `path`, whole or not at all.
fn replace_file(path: &Path, text: &str) -> std::io::Result<()> {
    let new = path.with_extension(format!("{}.tmp", std::process::id()));
    let written = std::fs::File::create(&new)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&new, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    written
}

/// How long to wait before the next look, after `waited`; none when it was long
/// enough. `hurried`: the title stands still for this thread.
fn wait_more(waited: Duration, patience: Duration, hurried: bool) -> Option<Duration> {
    let most = if hurried { patience.min(TITLE_PATIENCE) } else { patience };
    most.checked_sub(waited).filter(|left| !left.is_zero()).map(|left| left.min(LOOK))
}

/// Reads what is left of a run that has ended. `None` while that run, or
/// anybody else, still has the file open: it is looked at at the next start.
fn left_by_a_run(path: &Path) -> Option<String> {
    const NOBODY_ELSE: u32 = 0;
    let mut file = std::fs::OpenOptions::new().read(true).share_mode(NOBODY_ELSE).open(path).ok()?;
    let mut text = Vec::new();
    file.read_to_end(&mut text).ok()?;
    Some(String::from_utf8_lossy(&text).into_owned())
}

impl Journal {
    /// Reads what ended runs left and starts a file of its own. A run that is
    /// still ending, or another copy of the program, keeps its own file.
    fn open(dir: &Path, fp: String, now: u64, last: Option<LastRun>) -> std::io::Result<Journal> {
        let today = day_of(now);
        let ends = dir.join(ENDS_FILE);
        let before = std::fs::read_to_string(&ends).unwrap_or_default();
        let mut known = parse_ends(&before, &fp);
        known.retain(|_, e| e.day.abs_diff(today) <= FORGET_DAYS);
        for suspect in known.values_mut() {
            suspect.ask_again(today);
        }
        let mut left = Vec::new();
        for entry in std::fs::read_dir(dir)?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("compiling") || !name.ends_with(".txt") {
                continue;
            }
            let Some(text) = left_by_a_run(&entry.path()) else { continue };
            let running = parse_running(&text, &fp, last);
            if !running.is_empty() {
                count_ends(&mut known, &running, today);
                tracing::warn!(
                    running = ?running,
                    "pipelines (XIAOHU_COMPILE_JOURNAL): a run crashed while the driver compiled these; each is compiled alone now"
                );
            }
            left.push(entry.path());
        }
        for (key, suspect) in known.iter().filter(|(_, suspect)| suspect.left_out()) {
            tracing::warn!(
                pipeline = %key,
                shaders = %suspect.shaders,
                among = suspect.among,
                alone = suspect.alone,
                file = %ends.display(),
                again_after_days = AGAIN_DAYS,
                "pipelines (XIAOHU_COMPILE_JOURNAL): each run crashed while the driver compiled this one; it is left out for some days (delete the file to try it again at once)"
            );
        }
        // Before what the runs left is deleted: a name stands in one of the two.
        let text = ends_text(&known, &fp);
        let saved = if known.is_empty() {
            before.is_empty() || std::fs::remove_file(&ends).is_ok()
        } else {
            text == before
                || replace_file(&ends, &text)
                    .inspect_err(|e| {
                        tracing::warn!(error = %e, file = %ends.display(), "pipelines (XIAOHU_COMPILE_JOURNAL): the compiler's crashes could not be noted");
                    })
                    .is_ok()
        };
        if saved {
            for path in left {
                let _ = std::fs::remove_file(path);
            }
        }
        const FILE_SHARE_READ: u32 = 1;
        let create = |name: &str| {
            std::fs::OpenOptions::new()
                .create_new(true)
                .read(true)
                .write(true)
                .share_mode(FILE_SHARE_READ)
                .open(dir.join(name))
        };
        let mut file =
            create(RUNNING_FILE).or_else(|_| create(&format!("compiling-{}-{now}.txt", std::process::id())))?;
        let mut empty = Vec::with_capacity(LINE * (LINES + 1));
        empty.extend_from_slice(&line_of(&header(&fp, now)));
        for _ in 0..LINES {
            empty.extend_from_slice(&line_of(""));
        }
        file.write_all(&empty)?;
        Ok(Journal {
            file,
            ends,
            fp,
            state: Mutex::new(State { lines: [const { None }; LINES], alone: false, known, over: false }),
            changed: Condvar::new(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// In the system's memory at once, which outlives this process.
    fn write(&self, line: usize, text: &str) {
        let _ = self.file.seek_write(&line_of(text), (LINE * (line + 1)) as u64);
    }

    /// The suspect `key` came back. One line at the end of the file; the next
    /// start puts it in order.
    fn note_back(&self, key: &str) {
        let line = format!("back fp={} | {key}\n", self.fp);
        let noted = std::fs::OpenOptions::new()
            .append(true)
            .open(&self.ends)
            .and_then(|mut file| file.write_all(line.as_bytes()));
        if let Err(e) = noted {
            tracing::warn!(error = %e, file = %self.ends.display(), "pipelines (XIAOHU_COMPILE_JOURNAL): a pipeline that came back could not be noted");
        }
    }

    /// `hurried`: whether the title stands still for this thread by now.
    fn begin(&self, name: String, thread: u32, patience: Duration, hurried: impl Fn() -> bool) -> Begun {
        let key = name.split(' ').next().unwrap_or_default().to_owned();
        let mut state = self.lock();
        let suspect = state.known.contains_key(&key);
        if state.known.get(&key).is_some_and(Ends::left_out) {
            return Begun::LeftOut;
        }
        let began = Instant::now();
        while state.alone && !state.over {
            let Some(left) = wait_more(began.elapsed(), patience, hurried()) else { break };
            state = self.changed.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        let alone = suspect && !state.alone && !state.over;
        if alone {
            state.alone = true;
            while state.lines.iter().any(Option::is_some) && !state.over {
                let Some(left) = wait_more(began.elapsed(), patience, hurried()) else { break };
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
        state.lines[line] = Some(Running { key, name, thread, alone });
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
        let was_suspect = state.known.remove(&done.key).is_some();
        drop(state);
        self.changed.notify_all();
        // (Not while the others wait for the lock.)
        if was_suspect {
            self.note_back(&done.key);
        }
    }

    /// The device was gone when the compile on `line` came back: something hung
    /// or was lost, here or elsewhere, and the run ends for it. No compile is
    /// blamed, and that one is not cleared either.
    fn lost(&self, line: usize) {
        // (Closed first, which empties this line too: once the run is over a crash
        // on another thread marks nothing. One between emptying and closing wrote
        // the name back, and nobody took it out again.)
        self.close();
        self.lock().lines[line] = None;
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

    /// The run ends by itself: what is compiled now did not end it.
    fn close(&self) {
        let mut state = self.lock();
        state.over = true;
        state.alone = false;
        for line in 0..LINES {
            if state.lines[line].is_some() {
                self.write(line, "");
            }
        }
        drop(state);
        // Whoever waits for its turn goes on without one.
        self.changed.notify_all();
    }

    /// Something crashed on `thread`, in `module`, and may end the run. Its own
    /// compile is marked; without one, all that is under way if the module is a
    /// compiler's (they have threads of their own). The others are cleared: the
    /// run did not end at them. If it goes on after all, they come back as ever.
    fn crashed(&self, thread: u32, module: &str) {
        // The thread that crashed may hold the lock: not for long.
        let mut held = None;
        for _ in 0..20 {
            match self.state.try_lock() {
                Ok(state) => held = Some(state),
                Err(std::sync::TryLockError::Poisoned(e)) => held = Some(e.into_inner()),
                Err(std::sync::TryLockError::WouldBlock) => {
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
            }
            break;
        }
        let Some(state) = held else { return };
        let here = state.lines.iter().flatten().any(|r| r.thread == thread);
        let in_a_compiler = is_compiler(module);
        for (line, running) in state.lines.iter().enumerate() {
            let Some(running) = running else { continue };
            let guilty = if here { running.thread == thread } else { in_a_compiler };
            if guilty && !state.over {
                self.write(line, &format!("{GUILTY}{}", running.name));
            } else {
                self.write(line, "");
            }
        }
    }

    fn suspects(&self, shader: &str) -> bool {
        self.lock().known.values().any(|e| e.shaders.starts_with(shader))
    }
}

/// Whether a file is AMD's or Intel's shader compiler, or the part of the driver
/// that calls it.
fn is_compiler(module: &str) -> bool {
    let module = module.to_ascii_lowercase();
    ["amdxc", "amdxx", "igc", "igd12um", "igd12dxva"].iter().any(|start| module.starts_with(start))
}

static JOURNAL: OnceLock<Option<Journal>> = OnceLock::new();

/// `XIAOHU_COMPILE_JOURNAL` (alias `VICTORY_COMPILE_JOURNAL`), where `said`. Else
/// off, but with `XIAOHU_FIRST_START`, which is off with these cards too, on as it
/// always was. Never on NVIDIA cards.
fn wanted(said: Option<bool>, other_card: bool, first_start: bool) -> bool {
    other_card && said.unwrap_or(first_start)
}

/// What the launcher wrote down about the end of the last run it started.
fn last_run() -> Option<LastRun> {
    let path = xiaohu_core::Config::load().ok()?.logs_dir.join("last-run.txt");
    let ended = std::fs::metadata(&path).ok()?.modified().ok()?;
    let ended = ended.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    let text = std::fs::read_to_string(&path).ok()?;
    let code = text.lines().find_map(|line| line.trim().strip_prefix("exit_code="))?.trim().parse().ok()?;
    Some(LastRun { code, ended })
}

/// `None` where it is not [`wanted`], and in a child of the offline build (its
/// parent watches it, `preload_process`).
fn journal() -> Option<&'static Journal> {
    JOURNAL
        .get_or_init(|| {
            let other_card = crate::intelgen::is_intel_host() || xiaohu_shader::emit::host_is_amd();
            let said = xiaohu_core::switch::asked_either("XIAOHU_COMPILE_JOURNAL", "VICTORY_COMPILE_JOURNAL");
            if !wanted(said, other_card, first_start::on()) || preload_process::child_active() {
                return None;
            }
            let dir = crate::pipeline::blobs::dir()?;
            let opened = std::fs::create_dir_all(dir)
                .and_then(|()| Journal::open(dir, amd_guard::fingerprint(), now(), last_run()));
            match opened {
                Ok(journal) => {
                    xiaohu_core::pipeline_in_flight::on_crash(crashed);
                    Some(journal)
                }
                Err(e) => {
                    tracing::warn!(error = %e, "pipelines (XIAOHU_COMPILE_JOURNAL): the driver's compiles are not noted; a crash in one repeats at the next start");
                    None
                }
            }
        })
        .as_ref()
}

/// For our crash handler: see [`Journal::crashed`].
fn crashed(thread: u32, module: &str) {
    if let Some(journal) = JOURNAL.get().and_then(Option::as_ref) {
        journal.crashed(thread, module);
    }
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

/// Reads and writes the files, once a run: before a compile takes Intel's lock,
/// for which the others wait.
pub(in crate::pipeline) fn prepare() {
    let _ = journal();
}

/// Right before the driver compiles the pipeline `key` of `shaders` (not for one
/// with its blob).
pub(in crate::pipeline) fn ask(key: &[u8; 16], shaders: &[ShaderRef]) -> Asked {
    let Some(journal) = journal() else { return Asked::Go(None) };
    // Before the title's first frame its watchdog is fed, or no title runs at all.
    let hurried = || crate::frame::current() > 0 && holds_up_the_title();
    match journal.begin(name_of(key, shaders), crate::host::thread_id(), PATIENCE, hurried) {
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

/// Whether a run crashed while a pipeline whose first shader is `stage` `hash`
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
    const A: &str = "00000000000000000000000000000001 mesh 1911a12654d5fc2a, pixel f91ee51aedf0b7ba";
    /// The same shaders, another state.
    const A2: &str = "00000000000000000000000000000002 mesh 1911a12654d5fc2a, pixel f91ee51aedf0b7ba";
    const B: &str = "00000000000000000000000000000003 compute be6ce5d849d51127 (replacement)";
    const C: &str = "00000000000000000000000000000004 compute 00000000000000aa";
    const DAY: u32 = 20_000;
    const FAIL_FAST: i32 = 0xC000_0409_u32 as i32;

    fn folder(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xiaohu-crash-journal-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn noon(day: u32) -> u64 {
        u64::from(day) * 86_400 + 43_200
    }

    /// The launcher saw the last run end with `code`.
    fn after(dir: &Path, code: i32) -> Journal {
        let last = LastRun { code, ended: noon(DAY) + 60 };
        Journal::open(dir, FP.to_owned(), noon(DAY), Some(last)).unwrap()
    }

    fn after_a_crash_on(dir: &Path, day: u32) -> Journal {
        let last = LastRun { code: FAIL_FAST, ended: noon(day) + 60 };
        Journal::open(dir, FP.to_owned(), noon(day), Some(last)).unwrap()
    }

    fn after_a_crash(dir: &Path) -> Journal {
        after_a_crash_on(dir, DAY)
    }

    fn begin(j: &Journal, name: &str, thread: u32) -> Begun {
        j.begin(name.to_owned(), thread, Duration::ZERO, || false)
    }

    /// (`among`, `alone`)
    fn ends(j: &Journal, name: &str) -> (u32, u32) {
        j.lock().known.get(&name[..32]).map_or((0, 0), |e| (e.among, e.alone))
    }

    fn clean(dir: &Path) {
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn it_is_off_on_every_card_until_asked_for() {
        assert!(!wanted(None, true, false), "AMD and Intel, nothing said");
        assert!(wanted(Some(true), true, false));
        assert!(wanted(None, true, true) && !wanted(Some(false), true, true), "asked for by XIAOHU_FIRST_START=1");
        for said in [None, Some(true)] {
            assert!(!wanted(said, false, true), "NVIDIA");
        }
    }

    #[test]
    fn a_pipeline_that_ends_every_run_is_left_out_at_the_fourth_start() {
        let dir = folder("alone");
        for run in 0..3u32 {
            let j = after_a_crash(&dir);
            assert_eq!(ends(&j, A), (0, run));
            // What came back is not remembered; the run then ends inside A.
            assert_eq!(begin(&j, B, 1), Begun::Line(0));
            j.end(0);
            assert_eq!(begin(&j, A, 1), Begun::Line(0));
        }
        let j = after_a_crash(&dir);
        assert_eq!(begin(&j, A, 1), Begun::LeftOut);
        assert_eq!(begin(&j, B, 1), Begun::Line(0));
        // Another pipeline of the same shaders is not touched.
        assert_eq!(begin(&j, A2, 1), Begun::Line(1));
        assert!(!j.lock().alone);
        j.close();
        drop(j);
        // Another driver or translator: asked again.
        let j = Journal::open(&dir, "fedcba9876543210".to_owned(), noon(DAY), None).unwrap();
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        drop(j);
        clean(&dir);
    }

    /// The good one of two with the same shaders comes back at every start: that
    /// does not clear the one the compiler crashes at.
    #[test]
    fn a_good_pipeline_does_not_clear_a_bad_one_with_its_shaders() {
        let dir = folder("twins");
        for _ in 0..3 {
            let j = after_a_crash(&dir);
            assert_eq!(begin(&j, A2, 1), Begun::Line(0));
            j.end(0);
            assert_eq!(begin(&j, A, 1), Begun::Line(0));
        }
        let j = after_a_crash(&dir);
        assert_eq!(begin(&j, A, 1), Begun::LeftOut);
        assert_eq!(begin(&j, A2, 1), Begun::Line(0));
        drop(j);
        clean(&dir);
    }

    #[test]
    fn of_several_under_way_the_guilty_one_is_found_alone() {
        let dir = folder("among");
        let j = after_a_crash(&dir);
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        assert_eq!(begin(&j, B, 2), Begun::Line(1));
        drop(j);
        // B comes back alone and is cleared; A ends two more runs.
        for alone in 0..2u32 {
            let j = after_a_crash(&dir);
            assert_eq!(ends(&j, A), (1, alone));
            assert_eq!(ends(&j, B), (1 - alone, 0));
            assert_eq!(begin(&j, B, 2), Begun::Line(0));
            j.end(0);
            assert!(j.suspects("mesh 1911a12654d5fc2a"));
            assert!(!j.suspects("compute be6ce5d849d51127"));
            assert_eq!(begin(&j, A, 1), Begun::Line(0));
        }
        let j = after_a_crash(&dir);
        assert_eq!(begin(&j, A, 1), Begun::LeftOut);
        drop(j);
        clean(&dir);
    }

    /// Ended by the task manager, a closed window, the end of the PC or a card
    /// that was lost, as often as you like: nothing is blamed.
    #[test]
    fn a_run_that_did_not_crash_blames_no_pipeline() {
        let dir = folder("killed");
        for code in [1, 0, 0xC000_013A_u32 as i32, 0x887A_0005_u32 as i32, 0x4001_0004, -1, 1] {
            let j = after(&dir, code);
            assert!(j.lock().known.is_empty(), "{code:#x}");
            assert_eq!(begin(&j, A, 1), Begun::Line(0));
            assert_eq!(begin(&j, B, 2), Begun::Line(1));
        }
        // No launcher, or one that saw another run end before this one began.
        for last in [None, Some(LastRun { code: FAIL_FAST, ended: noon(DAY) - 1 })] {
            let j = Journal::open(&dir, FP.to_owned(), noon(DAY), last).unwrap();
            assert!(j.lock().known.is_empty(), "{last:?}");
            assert_eq!(begin(&j, A, 1), Begun::Line(0));
        }
        assert!(!dir.join(ENDS_FILE).exists());
        clean(&dir);
    }

    #[test]
    fn an_orderly_end_a_caught_crash_and_a_lost_device_leave_no_suspect() {
        let dir = folder("clean");
        let j = after_a_crash(&dir);
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        j.close();
        assert_eq!(begin(&j, B, 2), Begun::Unlisted, "threads still compile while the game ends");
        drop(j);
        let j = after_a_crash(&dir);
        assert!(j.lock().known.is_empty());
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        j.gone(1);
        drop(j);
        let j = after_a_crash(&dir);
        assert!(j.lock().known.is_empty());
        // The card hung: two compiles come back without it.
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        assert_eq!(begin(&j, B, 2), Begun::Line(1));
        j.lost(0);
        j.end(1);
        assert_eq!(begin(&j, B, 2), Begun::Unlisted);
        drop(j);
        assert!(after_a_crash(&dir).lock().known.is_empty());
        clean(&dir);
    }

    /// The card is lost and the compiler's own thread crashes over it, at any moment.
    #[test]
    fn a_crash_beside_a_lost_device_does_not_write_the_name_back() {
        let dir = folder("beside");
        for round in 0..40 {
            let j = after(&dir, 0);
            assert!(j.lock().known.is_empty(), "round {round}");
            assert_eq!(begin(&j, A, 1), Begun::Line(0));
            let over = std::sync::atomic::AtomicBool::new(false);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    while !over.load(Ordering::Acquire) {
                        j.crashed(1, "amdxc64.dll");
                    }
                });
                std::thread::yield_now();
                j.lost(0);
                over.store(true, Ordering::Release);
            });
        }
        assert!(after(&dir, 0).lock().known.is_empty());
        clean(&dir);
    }

    /// A suspect that comes back without the device is neither blamed again nor
    /// cleared.
    #[test]
    fn a_suspect_that_lost_the_device_stays_one() {
        let dir = folder("lost");
        let j = after_a_crash(&dir);
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        drop(j);
        let j = after_a_crash(&dir);
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        j.lost(0);
        assert!(!j.lock().alone, "nobody waits for it while the run ends");
        drop(j);
        let j = after_a_crash(&dir);
        assert_eq!(ends(&j, A), (0, 1));
        drop(j);
        clean(&dir);
    }

    #[test]
    fn our_crash_handler_names_the_guilty_one() {
        let dir = folder("handler");
        // On the thread of a compile: that one, whoever started the program.
        let j = after(&dir, 0);
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        assert_eq!(begin(&j, B, 2), Begun::Line(1));
        j.crashed(2, "amdxc64.dll");
        drop(j);
        let j = Journal::open(&dir, FP.to_owned(), noon(DAY), None).unwrap();
        assert_eq!((ends(&j, A), ends(&j, B)), ((0, 0), (0, 1)));
        // Elsewhere in the game: none, though the launcher saw a crash.
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        j.crashed(9, "game_scarlett_master.exe");
        drop(j);
        let j = after_a_crash(&dir);
        assert_eq!((ends(&j, A), ends(&j, B)), ((0, 0), (0, 1)));
        // On a thread of the compiler's own: all that is under way.
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        assert_eq!(begin(&j, A2, 2), Begun::Line(1));
        j.crashed(9, "IGC-default64.dll");
        drop(j);
        let j = after(&dir, 1);
        assert_eq!((ends(&j, A), ends(&j, A2)), ((1, 0), (1, 0)));
        // One the run got over: it came back, and nothing stays.
        assert_eq!(begin(&j, C, 5), Begun::Line(0));
        j.crashed(5, "igc64.dll");
        j.end(0);
        drop(j);
        let j = after_a_crash(&dir);
        assert_eq!(ends(&j, C), (0, 0));
        drop(j);
        clean(&dir);
    }

    #[test]
    fn one_left_out_is_asked_again_after_some_days() {
        let dir = folder("again");
        for _ in 0..3 {
            assert_eq!(begin(&after_a_crash(&dir), A, 1), Begun::Line(0));
        }
        assert_eq!(begin(&after_a_crash(&dir), A, 1), Begun::LeftOut);
        let last = DAY + AGAIN_DAYS;
        assert_eq!(begin(&after_a_crash_on(&dir, last - 1), A, 1), Begun::LeftOut);
        // Asked again, alone, and the run ends there again: out for as long again.
        let j = after_a_crash_on(&dir, last);
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        assert!(j.lock().alone);
        drop(j);
        assert_eq!(begin(&after_a_crash_on(&dir, last), A, 1), Begun::LeftOut);
        assert_eq!(begin(&after_a_crash_on(&dir, last + AGAIN_DAYS - 1), A, 1), Begun::LeftOut);
        // It was a good one after all: it comes back, and nothing is held against it.
        let j = after_a_crash_on(&dir, last + AGAIN_DAYS);
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        j.end(0);
        drop(j);
        assert_eq!(ends(&after_a_crash_on(&dir, last + AGAIN_DAYS), A), (0, 0));
        clean(&dir);
    }

    #[test]
    fn neither_a_clock_put_back_nor_time_keeps_a_name_for_good() {
        let dir = folder("dayless");
        for (day, left) in [(DAY + 20, (1, 1)), (DAY + 4_000, (0, 0)), (DAY - FORGET_DAYS - 1, (0, 0))] {
            std::fs::write(dir.join(ENDS_FILE), format!("among=0 alone=3 day={day} fp={FP} | {A}\n")).unwrap();
            assert_eq!(ends(&after(&dir, 0), A), left, "{day}");
        }
        clean(&dir);
    }

    #[test]
    fn the_title_does_not_wait_long_for_a_suspect() {
        let secs = Duration::from_secs;
        assert_eq!(wait_more(secs(3), PATIENCE, true), Some(LOOK));
        assert_eq!(wait_more(TITLE_PATIENCE, PATIENCE, true), None);
        assert_eq!(wait_more(TITLE_PATIENCE, PATIENCE, false), Some(LOOK), "a worker nobody waits for");
        assert_eq!(wait_more(PATIENCE, PATIENCE, false), None);
        assert_eq!(wait_more(PATIENCE - Duration::from_millis(1), PATIENCE, false), Some(Duration::from_millis(1)));
        assert_eq!(wait_more(Duration::ZERO, Duration::ZERO, false), None);
        // (The two waits of one compile share the time.) Well below the title's 30 s.
        assert!(TITLE_PATIENCE + LOOK < secs(10));
    }

    #[test]
    fn nothing_is_compiled_beside_a_suspect() {
        let dir = folder("gate");
        let j = after_a_crash(&dir);
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        drop(j);
        let j = after_a_crash(&dir);
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        assert!(j.lock().alone);
        std::thread::scope(|scope| {
            let other = scope.spawn(|| j.begin(B.to_owned(), 2, Duration::from_secs(60), || false));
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
        let j = after_a_crash(&dir);
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        assert_eq!(begin(&j, C, 2), Begun::Line(1));
        // One whose thread never comes back sets the others free too.
        j.gone(1);
        assert!(!j.lock().alone);
        drop(j);
        clean(&dir);
    }

    /// Nobody waits any longer once the run ends.
    #[test]
    fn the_end_of_the_run_sets_a_waiting_compile_free() {
        let dir = folder("over");
        let j = after_a_crash(&dir);
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        drop(j);
        let j = after_a_crash(&dir);
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        std::thread::scope(|scope| {
            let other = scope.spawn(|| j.begin(B.to_owned(), 2, Duration::from_secs(600), || false));
            std::thread::sleep(Duration::from_millis(50));
            j.close();
            assert_eq!(other.join().unwrap(), Begun::Unlisted);
        });
        drop(j);
        clean(&dir);
    }

    /// A start while the last run still ends, or a second copy: it knows what is
    /// left out, has a file of its own, and blames nothing the first is at.
    #[test]
    fn a_second_start_close_behind_has_its_own_file() {
        let dir = folder("second");
        std::fs::write(dir.join(ENDS_FILE), format!("among=0 alone=3 day={DAY} fp={FP} | {A}\n")).unwrap();
        let first = after_a_crash(&dir);
        assert_eq!(begin(&first, B, 1), Begun::Line(0));
        let second = after_a_crash(&dir);
        assert_eq!(begin(&second, A, 1), Begun::LeftOut);
        assert_eq!(ends(&second, B), (0, 0));
        assert_eq!(begin(&second, A2, 1), Begun::Line(0));
        drop(first);
        drop(second);
        // Both crashed: the third finds both files, and takes them away.
        let third = after_a_crash(&dir);
        assert_eq!((ends(&third, B), ends(&third, A2)), ((0, 1), (0, 1)));
        let running = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with("compiling"));
        assert_eq!(running.count(), 1);
        drop(third);
        clean(&dir);
    }

    /// Where the suspects cannot be written, what the run left stays for the next
    /// start; the file that was there stays whole.
    #[test]
    fn nothing_is_emptied_before_the_new_text_is_there() {
        let dir = folder("whole");
        let j = after_a_crash(&dir);
        assert_eq!(begin(&j, A, 1), Begun::Line(0));
        drop(j);
        // A folder stands where the file should be.
        std::fs::create_dir(dir.join(ENDS_FILE)).unwrap();
        let j = after_a_crash(&dir);
        assert_eq!(ends(&j, A), (0, 1));
        drop(j);
        std::fs::remove_dir(dir.join(ENDS_FILE)).unwrap();
        let j = after_a_crash(&dir);
        assert_eq!(ends(&j, A), (0, 1), "it was not lost, nor counted twice");
        drop(j);
        let path = dir.join("text");
        replace_file(&path, "one").unwrap();
        replace_file(&path, "two").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two");
        assert!(replace_file(&dir.join("missing").join("text"), "x").is_err());
        clean(&dir);
    }

    /// One that comes back costs one line, not the whole file again.
    #[test]
    fn a_suspect_that_comes_back_adds_a_line() {
        let dir = folder("back");
        let many: String = (0..400)
            .map(|n| format!("among=1 alone=0 day={DAY} fp={FP} | {n:032x} compute {n:016x}\n"))
            .collect();
        std::fs::write(dir.join(ENDS_FILE), many).unwrap();
        let j = after(&dir, 0);
        let before = std::fs::read_to_string(dir.join(ENDS_FILE)).unwrap();
        assert_eq!(before.lines().count(), 1 + MOST_KNOWN);
        let seventh = format!("{:032x} compute {:016x}", 7, 7);
        assert_eq!(begin(&j, &seventh, 1), Begun::Line(0));
        j.end(0);
        let then = std::fs::read_to_string(dir.join(ENDS_FILE)).unwrap();
        assert_eq!(then, format!("{before}back fp={FP} | {:032x}\n", 7));
        drop(j);
        assert_eq!(ends(&after(&dir, 0), &seventh), (0, 0));
        clean(&dir);
    }

    #[test]
    fn the_files_survive_damage() {
        let crash = Some(LastRun { code: FAIL_FAST, ended: 100 });
        assert!(parse_running("", FP, crash).is_empty());
        assert!(parse_running("\0\0\0", FP, crash).is_empty());
        let pair = |name: &str| (name[..32].to_owned(), name[33..].to_owned());
        // A torn line, one of an older version and the same twice.
        let text = format!("{}\n{A}   \n\n{A}\n{}\nmesh 1911a12654d5fc2a\n{B}\n", header(FP, 50), &A2[..45]);
        assert_eq!(parse_running(&text, FP, crash), [pair(A), pair(B)]);
        assert!(parse_running(&text, "other", crash).is_empty());
        assert!(parse_running(&text, FP, Some(LastRun { code: FAIL_FAST, ended: 49 })).is_empty());
        assert_eq!(parse_running(&text.replace(B, &format!("{GUILTY}{B}")), FP, None), [pair(B)]);
        let suspect = Ends { among: 1, alone: 2, day: DAY, shaders: A[33..].to_owned() };
        let known = HashMap::from([(A[..32].to_owned(), suspect)]);
        let text = format!("{}among=x fp={FP} | junk\nback fp=other | {}\nhalf a li", ends_text(&known, FP), &A[..32]);
        assert_eq!(parse_ends(&text, FP), known);
        assert!(parse_ends(&text, "other").is_empty());
        // The longest name leaves room for the mark and the line's end.
        let long = ShaderRef { replaced: true, ..ShaderRef::EMPTY };
        assert!(name_of(&[0xAB; 16], &[long; 8]).len() + 2 <= LINE);
    }
}
