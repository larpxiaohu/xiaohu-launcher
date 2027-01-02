//! The step that makes `render.pack` ([`super::making`]): every shader container out of the player's own game files (`xiaohu_native_archive`), as PC programs
//! for the card of this PC (`xiaohu_native_pack`; `native/docs/MAKING_THE_PACK.md`). It needs no list of the engine's pipelines, so a first start makes the
//! whole pack. A program that cannot be made is left out: the native program leaves out what is drawn with it and says so in its log.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, Result, anyhow, ensure};

use super::making::Task;

/// The programs that could not be made, each with its reason; beside the pack, for a report of a fault.
const MISSING: &str = "render.pack.missing.txt";

/// How many threads convert. (One is left to the window, and to whatever else the player does meanwhile; fewer behind crashes: [`super::crashed`].)
pub(super) fn threads() -> usize {
    let all = std::thread::available_parallelism().map_or(4, |n| n.get()).saturating_sub(1).max(1);
    std::env::var(super::crashed::THREADS).ok().and_then(|n| n.trim().parse::<usize>().ok()).map_or(all, |n| n.clamp(1, all))
}

pub(super) fn make(task: &Task) -> Result<()> {
    crate::host::keep_full_speed();
    crate::host::mind_memory();
    let card = task.card.parse().map_err(|()| anyhow!("no kind of card to make programs for: `{}`", task.card))?;
    let threads = threads();
    let containers = xiaohu_native_pack::of_game(task.game.parent().context("the game's folder")?, threads).context("reading the game's shaders")?;
    ensure!(!containers.is_empty(), "the game's files hold no shaders that can be read");
    let went = xiaohu_native_pack::make(&containers, card, task.before, task.work, task.out, threads, &|_| Ok(()), task.tell).map_err(|why| anyhow!(why))?;
    let made: usize = went.made.iter().sum();
    ensure!(made > 0, "none of the game's {} shaders could be converted, such as {}", containers.len(), went.missing.first().map_or("", |m| &m.why));
    let mut text = format!("{made} programs and {} halves of pairs made for {card}, {} not\n", went.joined, went.missing.len());
    println!("native         {}", text.trim());
    if went.taken > 0 {
        println!("native         {} of them as the pack before had them", went.taken);
    }
    for m in &went.missing {
        let _ = writeln!(text, "{:016x} {:?}: {}", m.hash, m.stage, m.why);
    }
    // (Only told: the pack is as good without it.)
    let _ = std::fs::write(task.made.join(MISSING), text);
    Ok(())
}

/// The programs that are in none of the game's files, as the engine has them: behind a tag of eight bytes each one behind its length. The native
/// program writes such a file of those it was asked for in vain (`render/met.rs`); this one, beside the packs, keeps them all.
const OTHERS: &str = "render.more.bin";
const OTHERS_TAG: &[u8; 8] = b"VICPSHD1";
/// A file longer than this is none we wrote.
const MOST: u64 = 256 << 20;

fn others(file: &Path) -> Vec<Vec<u8>> {
    if std::fs::metadata(file).map_or(true, |m| m.len() > MOST) {
        return Vec::new();
    }
    let have = std::fs::read(file).unwrap_or_default();
    let (mut rest, mut all) = (have.strip_prefix(OTHERS_TAG).unwrap_or_default(), Vec::new());
    // (The last may be cut short.)
    while let Some((len, behind)) = rest.split_first_chunk::<4>()
        && let Some((one, more)) = behind.split_at_checked(u32::from_le_bytes(*len) as usize)
    {
        all.push(one.to_vec());
        rest = more;
    }
    all
}

/// Whether there are any for the native program's `folder`.
pub(super) fn has_others(folder: &Path) -> bool {
    folder.join(OTHERS).is_file()
}

/// Takes over what the native program wrote down since (`wanted`): how many of them are new here.
pub(super) fn gather(folder: &Path, wanted: &Path) -> Result<usize> {
    let mut all = others(&folder.join(OTHERS));
    let mut known: HashSet<u64> = all.iter().map(|one| xiaohu_native_pack::hash(one)).collect();
    let before = all.len();
    all.extend(others(wanted).into_iter().filter(|one| known.insert(xiaohu_native_pack::hash(one))));
    let new = all.len() - before;
    if new > 0 {
        let mut bytes = OTHERS_TAG.to_vec();
        for one in &all {
            bytes.extend((one.len() as u32).to_le_bytes());
            bytes.extend(one);
        }
        super::put(&folder.join(OTHERS), &bytes).context("keeping programs of mods")?;
    }
    Ok(new)
}

/// The step that makes `render.more.pack` of them. (That none could be made is no fault here: then it is an empty one, and nobody tries again.)
pub(super) fn make_more(task: &Task) -> Result<()> {
    crate::host::mind_memory();
    let card = task.card.parse().map_err(|()| anyhow!("no kind of card to make programs for: `{}`", task.card))?;
    let threads = threads();
    let containers: Vec<_> = others(&task.made.join(OTHERS)).into_iter().map(|one| (xiaohu_native_pack::hash(&one), one)).collect();
    let went = xiaohu_native_pack::make_others(&containers, card, task.work, task.out, threads, &|_| Ok(()), task.tell).map_err(|why| anyhow!(why))?;
    for m in &went.missing {
        println!("native         program {:016x} is left out: {}", m.hash, m.why);
    }
    println!("native         {} programs made for {card} of {} the game's own files do not have", went.made.iter().sum::<usize>(), containers.len());
    Ok(())
}

/// The step that makes `render.raw.pack`: the raw forms of the few programs that have one ([`xiaohu_native_pack::has_raw`]).
pub(super) fn make_raw(task: &Task) -> Result<()> {
    crate::host::mind_memory();
    let card = task.card.parse().map_err(|()| anyhow!("no kind of card to make programs for: `{}`", task.card))?;
    let threads = threads();
    let containers = xiaohu_native_pack::of_game_raw(task.game.parent().context("the game's folder")?, threads).context("reading the game's shaders")?;
    let went = xiaohu_native_pack::make_raw(&containers, card, task.work, task.out, threads, &|_| Ok(()), task.tell).map_err(|why| anyhow!(why))?;
    for m in &went.missing {
        println!("native         no raw form of {:016x}: {}", m.hash, m.why);
    }
    let made: usize = went.made.iter().sum();
    ensure!(made > 0, "none of the {} programs with a raw form could be converted", containers.len());
    println!("native         {made} programs for raw reflections made for {card}");
    Ok(())
}

/// The step that makes `render.rr.pack`: the programs that come out otherwise with Ray Reconstruction on (`XIAOHU_NATIVE_RR=1` in the converter), those
/// alone that differ from `render.pack` beside it, each under its own hash.
pub(super) fn make_rr(task: &Task) -> Result<()> {
    crate::host::mind_memory();
    let card = task.card.parse().map_err(|()| anyhow!("no kind of card to make programs for: `{}`", task.card))?;
    let threads = threads();
    let containers = xiaohu_native_pack::of_game(task.game.parent().context("the game's folder")?, threads).context("reading the game's shaders")?;
    let normal = task.made.join("render.pack");
    let went = xiaohu_native_pack::make_rr(&containers, card, Some(&normal), task.work, task.out, threads, &|_| Ok(()), task.tell).map_err(|why| anyhow!(why))?;
    for m in &went.missing {
        println!("native         program {:016x} comes out otherwise with Ray Reconstruction and is left out: {}", m.hash, m.why);
    }
    let made: usize = went.made.iter().sum();
    ensure!(made > 0, "none of the game's {} shaders came out otherwise with Ray Reconstruction", containers.len());
    println!("native         {made} programs come out otherwise with Ray Reconstruction, made for {card}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tests::Scratch;
    use super::*;

    #[test]
    fn programs_of_mods_are_kept_once() {
        let at = Scratch::new("others");
        let (folder, wanted) = (at.0.join("native"), at.0.join("programs-wanted.bin"));
        std::fs::create_dir_all(&folder).unwrap();
        let file = |all: &[&[u8]], tail: &[u8]| [&OTHERS_TAG[..], &all.iter().flat_map(|one| [&(one.len() as u32).to_le_bytes()[..], one].concat()).collect::<Vec<_>>(), tail].concat();
        // Nothing was wanted.
        assert_eq!((gather(&folder, &wanted).unwrap(), has_others(&folder)), (0, false));
        std::fs::write(&wanted, file(&[b"one", b"two", b"one"], &[9, 0, 0, 0, 1])).unwrap();
        assert_eq!((gather(&folder, &wanted).unwrap(), has_others(&folder)), (2, true));
        assert_eq!(gather(&folder, &wanted).unwrap(), 0);
        // The cache was emptied since: those from before stay.
        std::fs::write(&wanted, file(&[b"three"], &[])).unwrap();
        assert_eq!(gather(&folder, &wanted).unwrap(), 1);
        assert_eq!(others(&folder.join(OTHERS)), [&b"one"[..], b"two", b"three"]);
        std::fs::write(&wanted, b"something else altogether").unwrap();
        assert_eq!(gather(&folder, &wanted).unwrap(), 0);
    }
}
