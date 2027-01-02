//! What the native program needs of the game, made once on the player's PC: `render.pack`, the engine's programs converted
//! (`native/docs/PC_RENDER.md`); and `render.pipelines`, the list of the engine's pipelines, where anybody has one ([`list`]).
//!
//! **Who makes one fills in its [`Step`]**: `make` gets a [`Task`], reads the game's files, writes the whole file to `task.out`, and says through
//! `task.tell` how far it is. It may be ended at any moment (the window's buttons end the process). What it writes to `task.work` stays there for the
//! next start to go on from; the folder is this step's, version's and game's alone, and goes when the file is whole. Everything else is done here: the
//! file gets its name only when it is whole, with a note beside it (`<file>.from`) of which game and which version of the step it was made from. One that is
//! made and has not got its name yet (the PC went off, a scanner held it) gets it at the next start. **A file without a note is made again**: nobody knows
//! what it is of. Whoever puts one there by hand puts an empty `<file>.by-hand` beside it.
//! Where the native program finds that a file came to harm on the disk since, it puts `<file>.damaged` beside it, and the file counts as missing.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::steps::{self, line};

/// What a step is given.
pub(super) struct Task<'a> {
    /// The game's executable, in its folder. Its files are only read.
    pub(super) game: &'a Path,
    /// The kind of its card ([`super::card::kind`]).
    pub(super) card: &'a str,
    /// The folder with what the steps before this one made.
    pub(super) made: &'a Path,
    /// The file as the version before this one made it, of the same game and for the same card: whatever comes out the same can be taken from it.
    pub(super) before: Option<&'a Path>,
    /// This step's own folder, kept until the file is whole.
    pub(super) work: &'a Path,
    /// The file to write.
    pub(super) out: &'a Path,
    /// So much of so much is done, by what it costs in time. (From one thread; as often as it likes.)
    pub(super) tell: &'a dyn Fn(u64, u64),
}

pub(super) struct Step {
    pub(super) file: &'static str,
    /// What the file begins with.
    tag: &'static [u8; 8],
    /// Another number, and every player's file is made again.
    version: u32,
    /// The same for an NVIDIA card's: what changes for those alone costs nobody else a wait.
    nvidia: u32,
    /// And the same for an RX 9000's.
    rx_9000: u32,
    /// What the launcher calls it.
    label: &'static str,
    /// The bytes it takes on the disk at the most, `work` included.
    room: u64,
    make: Option<fn(&Task) -> Result<()>>,
}

/// The files the native program cannot do without, in the order they are made.
pub(super) const STEPS: [Step; 1] = [
    // (3: shorter programs, and on NVIDIA's cards views bound by the root signature in the programs that opened the heap for each. 4, there: a
    // table's constants at rows the driver does not know, in the pixel programs behind mesh programs, and twenty-seven compute programs, one for
    // the squares without stains, the others for reads outside a group's memory. The programs for AMD's cards changed with the word for the kind of
    // card, which got a second half: with another word everything is made again, and nothing is taken from the file before. 4 there and 5 on
    // NVIDIA's: the twenty-nine compute programs that count in a buffer they also read by its format, the thirty-four that write and read the
    // lists of lighting tiles, the pixel program that writes the light grid, and the shadow mask builders, which go by one answer for both halves of
    // a console wave; and our own programs, among them now the one that gathers the indirect light on NVIDIA's cards too, for the leaves at night. Every
    // other is taken from the file before. 5 and 6: our own programs, for the one that gathers the indirect light, which borrows light for leaves
    // alone. 7 on NVIDIA's: forms for those cards beside the usual ones, `src/nvidia.rs` of the pack maker; the usual ones are taken from the file
    // before. 7 for all other cards, 6 left out, so that nothing is taken from a file of 5 or before: AMD's programs all came out anew, by the floats'
    // rules, the wider places in the heap and the shapes for a Radeon. 8 on NVIDIA's: the pairs' list of values stands beside their code. 9 on the others, 8 left out as 6 was: AMD's
    // programs once more, all of them. 11 on the others, 10 left out: AMD's programs that trace rays end a walk
    // along a ray after so many hits, and take no ray that begins at infinity. 12: nor one whose direction is made of numbers too small for the card. 13: on
    // an RX 7000 killed lanes leave at the kill as on an RX 6000. Without a number of their own on NVIDIA's: compute programs of the light written anew and the
    // wide builds of pairs. They run for nobody who does not ask, and a file made before has none of them: there the two switches do nothing.
    // 9 on NVIDIA's: the ground's plants and two of the leaves' programs ask the renderer for a word, the two that choose the groups of triangles are there
    // in a form of ours, the three of the probes' light can leave out every other point; and with them come the jobs of the rays and the march through fog,
    // which a file of 8 made before them has not. Every other is taken from the file before. The others' cards have nothing of it and stay at 13. 15 on an RX 9000,
    // 14 left out as 6 was: a computed row of a constant buffer stays within it, and a half is widened without a mask. The others' programs are what they were. 16: seven quick programs by hand.
    // (A file says which kind of card it is for beside its number: one for an RX 7000 at 15 is never taken for an RX 9000's, nor the other way round.))
    Step { file: "render.pack", tag: b"XNATIVE2", version: 13, nvidia: 9, rx_9000: 16, label: "native.step.programs", room: 2 << 30, make: Some(super::programs::make) },
];

/// The raw forms of the programs behind the reflections, for players who want those (`rr_raw`): the program does without. The other pack stays as it
/// is, so nobody waits for that again. (Of the same converter: with its numbers.)
const RAW: [Step; 1] =
    [Step { file: "render.raw.pack", label: "native.step.programs", room: 64 << 20, make: Some(super::programs::make_raw), ..STEPS[0] }];

/// Whether the raw forms are still to be made.
pub(super) fn wants_raw(folder: &Path, build: &str) -> bool {
    !missing(folder, build, &RAW).is_empty()
}

/// Those there are for something else.
pub(super) fn forget_raw(folder: &Path) {
    let _ = std::fs::remove_file(folder.join(RAW[0].file));
}

/// Makes them.
pub(super) fn raw(game: &Path, folder: &Path, build: &str) -> Result<()> {
    all(game, folder, build, &RAW)
}

/// The programs mods bring, which the game's own files do not have ([`super::programs::gather`]): a small pack beside the big one, of the same converter.
const MORE: [Step; 1] =
    [Step { file: "render.more.pack", label: "native.step.programs", room: 64 << 20, make: Some(super::programs::make_more), ..STEPS[0] }];

/// Whether it is still to be made. `new`: there are programs since that are not in it. The one there is serves until then, if it is of this game, card and
/// converter: whatever keeps the new one from being made takes nothing from it.
pub(super) fn wants_more(folder: &Path, build: &str, new: bool) -> bool {
    let step = &MORE[0];
    let ours = format!("{build} {} ", step.version(build));
    let (word, of, times) = so_often(step, folder, build);
    // (One without its note is there to be made again. Then the word beside it says what it is of; one of which nothing says that is of who knows what.)
    let is_ours = std::fs::read_to_string(step.note(folder)).map_or(times.is_some(), |note| note.starts_with(&ours));
    let by_hand = folder.join(format!("{}.by-hand", step.file)).exists();
    if !is_ours && !by_hand || step.damaged(folder).exists() || new && by_hand {
        for old in [folder.join(step.file), step.damaged(folder)] {
            let _ = std::fs::remove_file(old);
        }
    }
    // (With its note the old one would count as whole. How often others could not be made says nothing of these. Where not even the word can be written the old one stays as it is.)
    if new && super::put(&word, format!("{of} 0").as_bytes()).is_ok() {
        let _ = std::fs::remove_file(step.note(folder));
    }
    super::programs::has_others(folder) && !missing(folder, build, &MORE).is_empty()
}

/// Whether the disk has room for it. Without, it is no fault of the programs, and the next start tries again.
pub(super) fn room_for_more(folder: &Path, build: &str) -> Result<()> {
    can(folder, build, &[&MORE[0]])
}

/// Makes it.
pub(super) fn more(game: &Path, folder: &Path, build: &str) -> Result<()> {
    all(game, folder, build, &MORE)
}

/// So many later starts make a small pack once more that some programs were left out of because the process crashed at them: that may have been chance.
const ONCE_MORE: u32 = 3;

/// The word of that beside the file: where it is, what it was made for, and how often it was to be made once more.
fn so_often(step: &Step, folder: &Path, build: &str) -> (PathBuf, String, Option<u32>) {
    let (word, of) = (folder.join(format!("{}.again", step.file)), format!("{build} {}", step.version(build)));
    let times = std::fs::read_to_string(&word).ok().and_then(|said| said.strip_prefix(of.as_str())?.trim().parse::<u32>().ok());
    (word, of, times)
}

/// The small pack `file` was made now, `without` some for a crash or with all. Without its note it serves as it is, and the next start makes it again.
pub(super) fn once_more(folder: &Path, build: &str, file: &str, without: bool) {
    let Some(step) = RAW.iter().chain(&MORE).find(|step| step.file == file) else { return };
    let (word, of, times) = so_often(step, folder, build);
    let times = times.unwrap_or(0);
    if !without {
        let _ = std::fs::remove_file(word);
    } else if times < ONCE_MORE && super::put(&word, format!("{of} {}", times + 1).as_bytes()).is_ok() {
        // (Only where the number could be written: else this would have no end.)
        let _ = std::fs::remove_file(step.note(folder));
    }
}

/// It could not be made. That may have been chance, or want of memory, so [`ONCE_MORE`] later starts try again. Then the one there is counts, or one with
/// nothing in it, so that not every start tries for ever.
pub(super) fn no_more(folder: &Path, build: &str) {
    let step = &MORE[0];
    let (word, of, times) = so_often(step, folder, build);
    let times = times.unwrap_or(0);
    if times < ONCE_MORE && super::put(&word, format!("{of} {}", times + 1).as_bytes()).is_ok() {
        // (Its note may be there already, where the file did not get its name.)
        let _ = std::fs::remove_file(step.note(folder));
        return;
    }
    if let Some(bytes) = step.whole(&folder.join(step.file)) {
        let _ = super::put(&step.note(folder), step.from(build, bytes).as_bytes());
        return;
    }
    let nothing = [&step.tag[..], &[0; 8]].concat();
    let _ = super::put(&folder.join(step.file), &nothing).and_then(|()| super::put(&step.note(folder), step.from(build, nothing.len() as u64).as_bytes()));
}

/// The list of the engine's pipelines, which the program can do without.
pub(super) const LIST: &str = "render.pipelines";

/// Makes the list out of those of earlier runs, `from` ([`crate::pipeline_list`]): what is made, in words. Again when they have grown by a good part
/// since; one that was put there by hand (it has no note) stays. `None`: nothing new, or there is no list.
pub(super) fn list(folder: &Path, game: &Path, from: &[PathBuf]) -> Result<Option<String>> {
    let (to, note) = (folder.join(LIST), folder.join(format!("{LIST}.from")));
    let bytes: u64 = from.iter().filter_map(|list| std::fs::metadata(list).ok()).map(|m| m.len()).sum();
    let before = std::fs::read_to_string(&note).ok().and_then(|n| n.trim().parse::<u64>().ok());
    if to.is_file() && before.is_none_or(|before| bytes <= before + super::prepare::LITTLE) {
        return Ok(None);
    }
    let Some(made) = crate::pipeline_list::make(from, Some(game), &to)? else { return Ok(None) };
    super::put(&note, bytes.to_string().as_bytes())?;
    let without = made.without_shadows.map_or(String::new(), |why| format!("; none for other shadow map sizes: {why}"));
    let unread = if made.unread.is_empty() { String::new() } else { format!("; left out: {}", made.unread.join("; ")) };
    Ok(Some(format!("{} pipelines, {} of them for shadow maps of sizes no run used, {} entries unreadable{without}{unread}", made.pipelines, made.shadows, made.refused)))
}

/// So much of the disk is left alone.
const SPARE: u64 = 1 << 30;

/// What a note says of the file itself. (Its second line: [`archive`].)
fn first(note: &str) -> &str {
    note.lines().next().unwrap_or_default().trim()
}

/// A word for the archive the programs are read from, in the folder of the `game`: its length and some places in it. (All of it would take a slow drive ten
/// seconds at every start.) `None`: it cannot be read, and nobody can tell.
fn archive(game: &Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    const PLACES: u64 = 16;
    let mut file = std::fs::File::open(game.with_file_name(ARCHIVE)).ok()?;
    let bytes = file.metadata().ok()?.len();
    let mut of = blake3::Hasher::new();
    of.update(&bytes.to_le_bytes());
    for place in 0..PLACES {
        let mut some = Vec::new();
        file.seek(SeekFrom::Start(bytes / PLACES * place)).ok()?;
        (&mut file).take(64 << 10).read_to_end(&mut some).ok()?;
        of.update(&some);
    }
    Some(of.finalize().to_hex()[..16].to_owned())
}

/// The game's own. (`xiaohu_native_archive::ARCHIVE`.)
const ARCHIVE: &str = "shaders.rpf";

/// Files made from another archive than lies there now are to be made again: a repair or a mod changes that alone, and not the game's program. (A note
/// from before it was written down gets the word.)
pub(super) fn of_this_archive(game: &Path, folder: &Path) {
    let Some(now) = archive(game) else { return };
    for step in STEPS.iter().chain(&RAW) {
        let Ok(note) = std::fs::read_to_string(step.note(folder)) else { continue };
        match note.lines().nth(1).map(str::trim) {
            Some(was) if was == now => {}
            Some(_) => {
                println!("native         {ARCHIVE} is another one than {} was made from: that is made again", step.file);
                let _ = std::fs::remove_file(step.note(folder));
                let _ = std::fs::remove_file(folder.join(step.file));
            }
            None => drop(super::put(&step.note(folder), format!("{}\n{now}", first(&note)).as_bytes())),
        }
    }
}

impl Step {
    /// This step's number for the kind of card `build` names.
    fn version(&self, build: &str) -> u32 {
        let card = build.split_once(' ').map_or("", |b| b.1);
        if card.starts_with("nvidia-") {
            self.nvidia
        } else if card.parse::<xiaohu_native_pack::Card>().is_ok_and(|card| card.rdna4) {
            self.rx_9000
        } else {
            self.version
        }
    }

    fn note(&self, folder: &Path) -> PathBuf {
        folder.join(format!("{}.from", self.file))
    }

    /// The native program's word that the file came to harm (`render/pack.rs`).
    fn damaged(&self, folder: &Path) -> PathBuf {
        folder.join(format!("{}.damaged", self.file))
    }

    /// What the note says of a file of so many bytes.
    fn from(&self, build: &str, bytes: u64) -> String {
        format!("{build} {} {bytes}", self.version(build))
    }

    /// The file there is, if it is whole and the version before this one made it for `build`.
    fn before(&self, folder: &Path, build: &str) -> Option<PathBuf> {
        let file = folder.join(self.file);
        let bytes = self.whole(&file).filter(|_| !self.damaged(folder).exists())?;
        let note = std::fs::read_to_string(self.note(folder)).ok()?;
        (first(&note) == format!("{build} {} {bytes}", self.version(build).checked_sub(1)?)).then_some(file)
    }

    fn work(&self, folder: &Path, build: &str) -> PathBuf {
        folder.join("making").join(format!("{}-{}-{}", self.file, self.version(build), build.get(..16).unwrap_or(build)))
    }

    /// The length of a file that begins as this one does.
    fn whole(&self, file: &Path) -> Option<u64> {
        use std::io::Read;
        let mut head = [0; 8];
        let mut file = std::fs::File::open(file).ok()?;
        file.read_exact(&mut head).ok()?;
        (head == *self.tag).then(|| file.metadata().ok().map(|m| m.len()))?
    }

    /// (What is made carries its note before it has its name. So one without came to nothing, or a scanner took the note: whatever it is of, it would stay
    /// for good.)
    fn is_there(&self, folder: &Path, build: &str) -> bool {
        let Some(bytes) = self.whole(&folder.join(self.file)).filter(|_| !self.damaged(folder).exists()) else { return false };
        match std::fs::read_to_string(self.note(folder)) {
            Ok(note) => first(&note) == self.from(build, bytes),
            Err(_) => folder.join(format!("{}.by-hand", self.file)).exists(),
        }
    }
}

/// The steps whose files are missing, or were made from another version of the game or by another version of the step. `build`, here and below: the
/// BLAKE3 of the game's executable, and behind a space the kind of card.
pub(super) fn missing<'a>(folder: &Path, build: &str, steps: &'a [Step]) -> Vec<&'a Step> {
    steps.iter().filter(|step| !step.is_there(folder, build)).collect()
}

pub(super) fn size(folder: &Path) -> u64 {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    entries.map(|e| if e.path().is_dir() { size(&e.path()) } else { e.metadata().map_or(0, |m| m.len()) }).sum()
}

/// Whether they can be made here: this program knows how, and the disk has room for them.
pub(super) fn can(folder: &Path, build: &str, steps: &[&Step]) -> Result<()> {
    if let Some(step) = steps.iter().find(|step| step.make.is_none()) {
        bail!("native\\{} is missing, and this version cannot make it. Unpack the release zip again, or play with Classic", step.file);
    }
    let needs = steps.iter().map(|step| step.room.saturating_sub(size(&step.work(folder, build)))).sum::<u64>() + SPARE;
    match super::free(folder) {
        Some(free) if free < needs => {
            bail!("{} of free disk space are needed in {}, and {} are free. Free up space and try again, or play with Classic", super::gigabytes(needs), folder.display(), super::gigabytes(free))
        }
        _ => Ok(()),
    }
}

/// Makes every file that is missing, and prints how far that is for the window.
pub(super) fn all(game: &Path, folder: &Path, build: &str, steps: &[Step]) -> Result<()> {
    let missing = missing(folder, build, steps);
    can(folder, build, &missing)?;
    forget_others(folder, build, steps);
    for (n, step) in missing.iter().enumerate() {
        let said = Cell::new(None::<Instant>);
        let tell = |done: u64, total: u64| {
            if done >= total || said.get().is_none_or(|then| then.elapsed() >= Duration::from_millis(200)) {
                said.set(Some(Instant::now()));
                println!("{}", line(n + 1, missing.len(), step.label, (done, total), None));
            }
        };
        tell(0, 0);
        one(game, folder, build, step, &tell).with_context(|| step.file)?;
    }
    println!("{}", steps::DONE);
    Ok(())
}

fn one(game: &Path, folder: &Path, build: &str, step: &Step, tell: &dyn Fn(u64, u64)) -> Result<()> {
    let make = step.make.context("nobody makes it")?;
    let (work, to) = (step.work(folder, build), folder.join(step.file));
    let card = build.split_once(' ').map_or("", |b| b.1);
    let archive = archive(game).unwrap_or_default();
    // (In the folder that stays until it has its name; and once it is on the disk, a word beside it that it is whole, and of what.)
    let (out, is_whole) = (work.join(format!("whole-{card}")), work.join(format!("whole-{card}.of")));
    std::fs::create_dir_all(&work).with_context(|| format!("making {}", work.display()))?;
    let says = |bytes: u64| format!("{bytes} {archive}");
    let made = step.whole(&out).filter(|&bytes| std::fs::read_to_string(&is_whole).is_ok_and(|said| said == says(bytes)));
    let bytes = match made {
        Some(bytes) => {
            println!("native         {} was made at an earlier start and gets its name now", step.file);
            bytes
        }
        None => {
            for old in [&out, &is_whole, &folder.join(format!("{}.part", step.file))] {
                let _ = std::fs::remove_file(old);
            }
            let before = step.before(folder, build);
            make(&Task { game, card, made: folder, before: before.as_deref(), work: &work, out: &out, tell })?;
            let bytes = step.whole(&out).context("what was made is not such a file")?;
            std::fs::File::options().write(true).open(&out)?.sync_all()?;
            super::put(&is_whole, says(bytes).as_bytes())?;
            bytes
        }
    };
    // (The note before the file: where the PC goes off in between, the note does not fit what is there.)
    super::put(&step.note(folder), format!("{}\n{archive}", step.from(build, bytes)).as_bytes()).context("the note of what it was made from")?;
    super::renamed(&out, &to).with_context(|| format!("writing {}", to.display()))?;
    match std::fs::remove_file(step.damaged(folder)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e).context("the word that the file before was damaged"),
        _ => {}
    }
    let _ = std::fs::remove_dir_all(&work);
    let _ = std::fs::remove_dir(folder.join("making"));
    Ok(())
}

/// What was begun for another version of the game or of a step is of no use any more.
fn forget_others(folder: &Path, build: &str, steps: &[Step]) {
    let ours: Vec<_> = steps.iter().map(|step| step.work(folder, build)).collect();
    for other in std::fs::read_dir(folder.join("making")).into_iter().flatten().flatten().map(|e| e.path()).filter(|path| !ours.contains(path)) {
        let _ = std::fs::remove_dir_all(other);
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::Scratch;
    use super::*;

    const GAME: &str = "0123456789abcdef0123";
    const OTHER: &str = "fedcba98765432100123";

    /// A stand-in: "converts" the game's file in four pieces, keeps each, and stops behind the second where the game's folder says so.
    fn stand_in(task: &Task) -> Result<()> {
        let game = std::fs::read(task.game)?;
        for (n, piece) in game.chunks(game.len().div_ceil(4)).enumerate() {
            let kept = task.work.join(format!("{n}"));
            if !kept.is_file() {
                if n == 2 && task.game.with_file_name("stop").is_file() {
                    bail!("stopped");
                }
                std::fs::write(kept, piece)?;
                std::fs::write(task.work.join("made-now"), format!("{n}"))?;
            }
            (task.tell)(n as u64 + 1, 4);
        }
        let mut out = b"XNATIVE2".to_vec();
        (0..4).try_for_each(|n| std::fs::read(task.work.join(format!("{n}"))).map(|piece| out.extend(piece)))?;
        Ok(std::fs::write(task.out, out)?)
    }

    fn step(make: fn(&Task) -> Result<()>) -> Step {
        Step { file: "render.pack", tag: b"XNATIVE2", version: 1, nvidia: 1, rx_9000: 1, label: "native.step.programs", room: 1 << 10, make: Some(make) }
    }

    #[test]
    fn a_stopped_start_goes_on_and_the_file_appears_only_whole() {
        let at = Scratch::new("making");
        let (game, folder, steps) = (at.0.join("game.exe"), at.0.join("native"), [step(stand_in)]);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(&game, b"the game's own bytes").unwrap();
        std::fs::write(at.0.join("stop"), b"").unwrap();
        assert!(all(&game, &folder, GAME, &steps).is_err());
        let work = steps[0].work(&folder, GAME);
        assert!(!folder.join("render.pack").exists() && work.join("1").is_file() && !work.join("2").exists());
        std::fs::remove_file(at.0.join("stop")).unwrap();
        // (The first two pieces are not made again: changed, they come through.)
        std::fs::write(work.join("0"), b"KEPT.").unwrap();
        all(&game, &folder, GAME, &steps).unwrap();
        assert_eq!(std::fs::read(folder.join("render.pack")).unwrap(), b"XNATIVE2KEPT.ame's own bytes");
        assert!(missing(&folder, GAME, &steps).is_empty());
        assert!(!folder.join("making").exists() && !folder.join("render.pack.part").exists());
        assert_eq!(std::fs::read(&game).unwrap(), b"the game's own bytes");
    }

    /// Whoever turns raw reflections on waits for those alone: the note beside the other pack still fits.
    #[test]
    fn the_raw_forms_are_made_beside_a_pack_that_stays() {
        let at = Scratch::new("raw");
        let folder = at.0.join("native");
        std::fs::create_dir_all(&folder).unwrap();
        for step in &STEPS {
            std::fs::write(folder.join(step.file), b"XNATIVE2").unwrap();
            std::fs::write(step.note(&folder), step.from(GAME, 8)).unwrap();
        }
        assert!(missing(&folder, GAME, &STEPS).is_empty() && wants_raw(&folder, GAME));
        std::fs::write(folder.join(RAW[0].file), b"XNATIVE2").unwrap();
        std::fs::write(RAW[0].note(&folder), RAW[0].from(GAME, 8)).unwrap();
        assert!(!wants_raw(&folder, GAME) && wants_raw(&folder, OTHER));
        assert!(missing(&folder, GAME, &STEPS).is_empty());
    }

    /// The pack for mods is made where there is something for it, again when more came, and with the big one's version.
    #[test]
    fn programs_of_mods_are_made_when_new_ones_came() {
        let at = Scratch::new("more");
        let (folder, wanted) = (at.0.join("native"), at.0.join("wanted.bin"));
        std::fs::create_dir_all(&folder).unwrap();
        assert!(!wants_more(&folder, GAME, false));
        let wants = |program: &[u8; 4]| std::fs::write(&wanted, [&b"VICPSHD1"[..], &4u32.to_le_bytes(), program].concat()).unwrap();
        wants(b"some");
        assert!(super::super::programs::gather(&folder, &wanted).unwrap() == 1 && wants_more(&folder, GAME, true));
        // It could not be made: a few later starts try again, and then nobody until there is another program, game or version.
        let fails = || {
            no_more(&folder, GAME);
            wants_more(&folder, GAME, false)
        };
        assert_eq!([fails(), fails(), fails(), fails()], [true, true, true, false]);
        assert!(wants_more(&folder, OTHER, false));
        // One that was made serves on while another program cannot be, and counts in the end. One of another game does neither.
        let file = folder.join(MORE[0].file);
        let is_made = || {
            std::fs::write(&file, b"XNATIVE2good").unwrap();
            std::fs::write(MORE[0].note(&folder), MORE[0].from(GAME, 12)).unwrap();
        };
        is_made();
        wants(b"more");
        assert!(super::super::programs::gather(&folder, &wanted).unwrap() == 1 && wants_more(&folder, GAME, true) && file.is_file());
        assert_eq!([fails(), fails(), fails(), fails()], [true, true, true, false]);
        assert_eq!(std::fs::read(&file).unwrap(), b"XNATIVE2good");
        is_made();
        assert!(wants_more(&folder, OTHER, false) && !file.exists());
        // Nor does one that was to be made again when the game, the card or the converter became another: it has no note then.
        is_made();
        assert!(wants_more(&folder, GAME, true) && file.is_file() && !MORE[0].note(&folder).exists());
        assert!(wants_more(&folder, GAME, false) && file.is_file(), "the same game's stays");
        assert!(wants_more(&folder, OTHER, false) && !file.exists());
        assert_eq!([&MORE[0], &RAW[0]].map(|s| (s.version, s.nvidia, s.rx_9000)), [(STEPS[0].version, STEPS[0].nvidia, STEPS[0].rx_9000); 2]);
    }

    /// Programs were left out for a crash, which may have been chance: a few later starts try again, not every one for ever.
    #[test]
    fn a_small_pack_without_some_is_made_once_more_a_few_times() {
        let at = Scratch::new("once-more");
        let (folder, file) = (at.0.join("native"), MORE[0].file);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("render.more.bin"), b"VICPSHD1").unwrap();
        let made = |without: bool| {
            std::fs::write(folder.join(file), b"XNATIVE2").unwrap();
            std::fs::write(MORE[0].note(&folder), MORE[0].from(GAME, 8)).unwrap();
            once_more(&folder, GAME, file, without);
            wants_more(&folder, GAME, false)
        };
        assert!(!made(false));
        assert_eq!([made(true), made(true), made(true), made(true)], [true, true, true, false]);
        // With all of them it is whole, and a later one begins to count anew.
        assert!(!made(false) && made(true));
        // It cannot be made now: the one before stays, and counts when there is no start left to try.
        let tries = (0..9).take_while(|_| {
            no_more(&folder, GAME);
            wants_more(&folder, GAME, false)
        });
        assert_eq!((tries.count(), std::fs::read(folder.join(file)).unwrap()), (2, b"XNATIVE2".to_vec()));
    }

    /// The PC goes off between the making and the name: the next start has only to give it that. At every place in between.
    #[test]
    fn what_was_made_and_has_no_name_yet_gets_it_at_the_next_start() {
        let at = Scratch::new("named");
        let (game, folder, steps) = (at.0.join("game.exe"), at.0.join("native"), [step(stand_in)]);
        let work = steps[0].work(&folder, GAME);
        let made = b"XNATIVE2whole and good";
        let whole = |of: &str| {
            let _ = std::fs::remove_dir_all(&folder);
            std::fs::create_dir_all(&work).unwrap();
            std::fs::write(work.join("whole-"), made).unwrap();
            std::fs::write(work.join("whole-.of"), of).unwrap();
        };
        std::fs::create_dir_all(&at.0).unwrap();
        std::fs::write(&game, b"the game's own bytes").unwrap();
        let there = || std::fs::read(folder.join("render.pack")).unwrap();
        whole("22 ");
        std::fs::write(folder.join("render.pack"), b"XNATIVE2an older one").unwrap();
        // With the old note, with the new one, and with none.
        for note in [Some(steps[0].from(OTHER, 20)), Some(steps[0].from(GAME, 22)), None] {
            whole("22 ");
            std::fs::write(folder.join("render.pack"), b"XNATIVE2an older one").unwrap();
            if let Some(note) = note {
                std::fs::write(steps[0].note(&folder), note).unwrap();
            }
            assert_eq!(missing(&folder, GAME, &steps).len(), 1);
            all(&game, &folder, GAME, &steps).unwrap();
            assert!(there() == made && missing(&folder, GAME, &steps).is_empty() && !folder.join("making").exists());
        }
        // One nobody says is whole, or of another archive, is made anew.
        for of in ["21 ", "22 0123456789abcdef", ""] {
            whole(of);
            all(&game, &folder, GAME, &steps).unwrap();
            assert!(there() == b"XNATIVE2the game's own bytes" && missing(&folder, GAME, &steps).is_empty(), "{of}");
        }
    }

    /// Another archive beside the same program: a repair, a mod.
    #[test]
    fn programs_of_another_archive_are_made_again() {
        let at = Scratch::new("archive");
        let (game, folder, steps) = (at.0.join("game.exe"), at.0.join("native"), [step(stand_in)]);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(&game, b"the game's own bytes").unwrap();
        let put = |bytes: &[u8]| std::fs::write(at.0.join(ARCHIVE), bytes).unwrap();
        let mut large = vec![1u8; 3 << 20];
        put(&large);
        all(&game, &folder, GAME, &steps).unwrap();
        let there = || {
            of_this_archive(&game, &folder);
            missing(&folder, GAME, &steps).is_empty()
        };
        assert!(there());
        // As long, and another one.
        large[3 << 19] = 2;
        put(&large);
        assert!(!there());
        all(&game, &folder, GAME, &steps).unwrap();
        assert!(there());
        // A note from before: it stays, and knows the archive from then on.
        std::fs::write(steps[0].note(&folder), steps[0].from(GAME, 28)).unwrap();
        assert!(there());
        put(&large[1..]);
        assert!(!there());
        // Nobody can read it: nothing is thrown away for that.
        all(&game, &folder, GAME, &steps).unwrap();
        std::fs::remove_file(at.0.join(ARCHIVE)).unwrap();
        assert!(there());
    }

    #[test]
    fn a_file_of_another_game_or_step_is_made_again() {
        let at = Scratch::new("versions");
        let (game, folder) = (at.0.join("game.exe"), at.0.join("native"));
        std::fs::create_dir_all(folder.join("making/old")).unwrap();
        std::fs::write(&game, b"12345678").unwrap();
        let steps = [step(stand_in)];
        assert_eq!(missing(&folder, GAME, &steps).len(), 1);
        all(&game, &folder, GAME, &steps).unwrap();
        assert!(!folder.join("making").exists());
        assert_eq!(missing(&folder, OTHER, &steps).len(), 1);
        assert_eq!(missing(&folder, GAME, &[Step { version: 2, ..step(stand_in) }]).len(), 1);
        all(&game, &folder, OTHER, &steps).unwrap();
        assert!(missing(&folder, OTHER, &steps).is_empty());
        // Cut short, or put there by hand.
        std::fs::write(folder.join("render.pack"), b"XNATIVE2").unwrap();
        assert_eq!(missing(&folder, OTHER, &steps).len(), 1);
        // Without its note nobody knows what it is of, unless somebody says that it was put there.
        std::fs::remove_file(folder.join("render.pack.from")).unwrap();
        assert_eq!(missing(&folder, OTHER, &steps).len(), 1);
        std::fs::write(folder.join("render.pack.by-hand"), b"").unwrap();
        assert!(missing(&folder, OTHER, &steps).is_empty());
        std::fs::write(folder.join("render.pack"), b"something else").unwrap();
        assert_eq!(missing(&folder, OTHER, &steps).len(), 1);
    }

    /// The PC goes off, or somebody holds the file, between the note and the file: the old one does not count as the new one.
    #[test]
    fn a_file_that_did_not_get_its_name_is_made_again() {
        let at = Scratch::new("between");
        let (game, folder, steps) = (at.0.join("game.exe"), at.0.join("native"), [step(stand_in)]);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(&game, b"12345678").unwrap();
        // First start: a note, and no file.
        super::super::put(&steps[0].note(&folder), steps[0].from(GAME, 16).as_bytes()).unwrap();
        assert_eq!(missing(&folder, GAME, &steps).len(), 1);
        // A later one: the note of the new file beside the old one.
        std::fs::write(folder.join("render.pack"), b"XNATIVE2old").unwrap();
        assert_eq!(missing(&folder, GAME, &steps).len(), 1);
        one(&game, &folder, GAME, &steps[0], &|_, _| ()).unwrap();
        assert!(missing(&folder, GAME, &steps).is_empty() && folder.join("render.pack.from").is_file());
    }

    /// A step with another number for NVIDIA's cards alone: the others keep their files, and those owners' is made with the old one at hand.
    #[test]
    fn a_change_for_one_kind_of_card_costs_the_others_nothing() {
        let at = Scratch::new("cards");
        let (game, folder) = (at.0.join("game.exe"), at.0.join("native"));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(&game, b"12345678").unwrap();
        let [amd, nvidia, wider] = ["amd-64-later", "nvidia-32", "nvidia-64"].map(|card| format!("{GAME} {card}"));
        let there = |task: &Task| Ok(std::fs::write(task.out, [&b"XNATIVE2"[..], if task.before.is_some() { b"with" } else { b"without" }].concat())?);
        let (old, new) = ([step(there)], [Step { nvidia: 2, ..step(there) }]);
        let made = || std::fs::read(folder.join("render.pack")).unwrap()[8..].to_vec();
        all(&game, &folder, &amd, &old).unwrap();
        assert!(missing(&folder, &amd, &new).is_empty());
        all(&game, &folder, &nvidia, &old).unwrap();
        assert_eq!((missing(&folder, &nvidia, &new).len(), made()), (1, b"without".to_vec()));
        all(&game, &folder, &nvidia, &new).unwrap();
        assert_eq!((missing(&folder, &nvidia, &new).len(), made()), (0, b"with".to_vec()));
        // One of AMD's from before there were two kinds of them is made again, with nothing taken from it.
        all(&game, &folder, &format!("{GAME} amd-64"), &old).unwrap();
        assert!(missing(&folder, &amd, &old).len() == 1 && old[0].before(&folder, &amd).is_none() && new[0].before(&folder, &amd).is_none());
        // Not out of a damaged one, another card's, or one without a note.
        all(&game, &folder, &nvidia, &old).unwrap();
        assert!(new[0].before(&folder, &nvidia).is_some() && new[0].before(&folder, &wider).is_none());
        std::fs::write(new[0].damaged(&folder), b"").unwrap();
        assert!(new[0].before(&folder, &nvidia).is_none());
        std::fs::remove_file(new[0].damaged(&folder)).unwrap();
        std::fs::remove_file(new[0].note(&folder)).unwrap();
        assert!(new[0].before(&folder, &nvidia).is_none());
    }

    /// An RX 9000 has a number of its own: every other card's file stays, and a file never counts for a card of another kind, whatever its number is.
    #[test]
    fn a_change_for_an_rx_9000_costs_the_others_nothing() {
        let at = Scratch::new("rx-9000");
        let (game, folder) = (at.0.join("game.exe"), at.0.join("native"));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(&game, b"12345678").unwrap();
        let build = |card: &str| format!("{GAME} {card}");
        let (old, new) = ([step(stand_in)], [Step { rx_9000: 3, ..step(stand_in) }]);
        let others = ["nvidia-32", "amd-64-rdna2", "amd-64-later", "amd-64-later-without-rays", "amd-64-later-other4", "other-32"];
        let nines = ["amd-64-rdna4", "amd-64-rdna4-without-rays", "amd-64-rdna4-other1"];
        for card in others {
            all(&game, &folder, &build(card), &old).unwrap();
            assert!(missing(&folder, &build(card), &new).is_empty(), "{card}");
            // Another card is put in: made again, with either number.
            assert!(nines.iter().all(|nine| missing(&folder, &build(nine), &old).len() == 1 && missing(&folder, &build(nine), &new).len() == 1), "{card}");
        }
        for card in nines {
            all(&game, &folder, &build(card), &old).unwrap();
            assert_eq!(missing(&folder, &build(card), &new).len(), 1, "{card}");
            assert!(new[0].before(&folder, &build(card)).is_none(), "{card}: two numbers on, so nothing is taken from the old one");
            all(&game, &folder, &build(card), &new).unwrap();
            assert!(missing(&folder, &build(card), &new).is_empty(), "{card}");
            let all_at_three = [Step { version: 3, nvidia: 3, ..step(stand_in) }];
            assert!(others.iter().all(|other| missing(&folder, &build(other), &new).len() == 1 && missing(&folder, &build(other), &all_at_three).len() == 1), "{card}");
        }
    }

    #[test]
    fn a_file_that_came_to_harm_is_made_again_once() {
        let at = Scratch::new("damaged");
        let (game, folder, steps) = (at.0.join("game.exe"), at.0.join("native"), [step(stand_in)]);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(&game, b"12345678").unwrap();
        all(&game, &folder, GAME, &steps).unwrap();
        // As long as it was, and it begins as it did: only the native program sees it.
        std::fs::write(folder.join("render.pack"), b"XNATIVE2\0\0\0\0\0\0\0\0").unwrap();
        assert!(missing(&folder, GAME, &steps).is_empty());
        std::fs::write(folder.join("render.pack.damaged"), b"pixel program 0123456789abcdef").unwrap();
        assert_eq!(missing(&folder, GAME, &steps).len(), 1);
        all(&game, &folder, GAME, &steps).unwrap();
        assert!(missing(&folder, GAME, &steps).is_empty() && !folder.join("render.pack.damaged").exists());
        assert_eq!(std::fs::read(folder.join("render.pack")).unwrap(), b"XNATIVE212345678");
    }

    #[test]
    fn what_is_no_such_file_never_gets_the_name() {
        let at = Scratch::new("wrong");
        std::fs::write(at.0.join("game.exe"), b"x").unwrap();
        let steps = [step(|task| Ok(std::fs::write(task.out, b"half")?))];
        assert!(all(&at.0.join("game.exe"), &at.0, GAME, &steps).is_err());
        assert!(!at.0.join("render.pack").exists());
    }

    #[test]
    fn the_list_comes_from_earlier_runs_and_again_when_they_have_grown() {
        let at = Scratch::new("list");
        let (own, game) = (at.0.join("created.bin"), at.0.join("game.exe"));
        // One compute program each, and nothing else.
        let write = |many: u64| {
            let records = (0..many).flat_map(|hash| [&[11, 0, 0, 0, 1, 5][..], &hash.to_le_bytes(), &[0]].concat());
            std::fs::write(&own, b"VICPSOS1".iter().copied().chain(records).collect::<Vec<u8>>()).unwrap();
        };
        let list = || list(&at.0, &game, std::slice::from_ref(&own));
        assert!(list().unwrap().is_none() && !at.0.join(LIST).exists());
        write(2);
        assert!(list().unwrap().unwrap().starts_with("2 pipelines"));
        write(3);
        assert!(list().unwrap().is_none());
        write(50_000);
        assert!(list().unwrap().unwrap().starts_with("50000 pipelines"));
        // One put there by hand stays, and none at all is nothing the start ends on.
        std::fs::remove_file(at.0.join(format!("{LIST}.from"))).unwrap();
        write(200_000);
        assert!(list().unwrap().is_none());
        assert!(STEPS.iter().all(|step| step.file != LIST));
    }

    #[test]
    fn room_and_makers_are_looked_at_first() {
        let at = Scratch::new("room");
        let much = Step { room: 1 << 60, ..step(stand_in) };
        assert!(can(&at.0, GAME, &[&much]).unwrap_err().to_string().contains("are free"));
        can(&at.0, GAME, &[&step(stand_in)]).unwrap();
        let nobody = Step { make: None, ..step(stand_in) };
        assert!(can(&at.0, GAME, &[&nobody]).unwrap_err().to_string().contains("cannot make it"));
    }
}
