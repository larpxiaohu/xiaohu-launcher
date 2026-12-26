//! `victory.exe playthrough`: what the launcher lists, makes, names and chooses
//! (`xiaohu_hle::playthroughs` does it).

use std::path::Path;
use std::time::UNIX_EPOCH;

use anyhow::{Result, bail};
use xiaohu_hle::playthroughs;

use crate::save_import::DEFAULT_TITLE_ID;

#[derive(Debug, clap::Subcommand)]
pub enum Action {
    /// One line each: id, `chosen` or `-`, number of saves, last played (Unix seconds, or `-`), name.
    List,
    /// Make a playthrough without a save in it; the next start plays it.
    New {
        #[arg(long)]
        name: String,
    },
    /// The next start plays this one (`first`, or an id from `list`).
    Choose { id: String },
    /// Give a playthrough another name.
    Name {
        id: String,
        #[arg(long)]
        name: String,
    },
}

/// What `list` prints, for the launcher: `on` or `off` first, then `trouble` with the reason
/// why the first one is played instead of the chosen one, then the playthroughs.
fn listed(on: bool, data_dir: &Path) -> std::io::Result<String> {
    let mut out = format!("playthroughs\t{}\n", if on { "on" } else { "off" });
    let chosen = playthroughs::chosen(data_dir, DEFAULT_TITLE_ID);
    if let Some(why) = &chosen.trouble {
        out.push_str(&format!("trouble\t{}\n", why.replace(['\t', '\r', '\n'], " ")));
    }
    for one in playthroughs::list(data_dir, DEFAULT_TITLE_ID)? {
        let last = one
            .last_played
            .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
            .map_or_else(|| "-".to_owned(), |at| at.as_secs().to_string());
        out.push_str(&format!(
            "{}\t{}\t{}\t{last}\t{}\n",
            one.id,
            if one.id == chosen.id { "chosen" } else { "-" },
            one.saves,
            one.name.unwrap_or_default(),
        ));
    }
    Ok(out)
}

pub fn run(action: &Action, data_dir: Option<&Path>) -> Result<()> {
    let (data, game_dir) = match (data_dir, xiaohu_core::Config::load()) {
        (Some(dir), cfg) => (dir.to_path_buf(), cfg.ok().and_then(|cfg| cfg.game_dir)),
        (None, cfg) => {
            let cfg = cfg?;
            (cfg.data_dir, cfg.game_dir)
        }
    };
    let on = playthroughs::enabled();
    if let Action::List = action {
        print!("{}", listed(on, &data)?);
        return Ok(());
    }
    // Back to the first one goes always: that is what a start without the switch plays.
    if !on && !matches!(action, Action::Choose { id } if id == playthroughs::FIRST) {
        bail!("Playthroughs are switched off. XIAOHU_PLAYTHROUGHS=1 in victory-settings.txt turns them on.");
    }
    let id = u32::from_str_radix(DEFAULT_TITLE_ID, 16)?;
    if crate::run::import_would_go_unseen(&data, game_dir.as_deref(), id) {
        bail!("Your saves are still in the folder 00000000 of an early version: they cannot be grouped into playthroughs.");
    }
    let done = match action {
        Action::List => Ok(()),
        Action::New { name } => playthroughs::make(&data, DEFAULT_TITLE_ID, name).map(|id| println!("made\t{id}")),
        Action::Choose { id } => {
            playthroughs::choose(&data, DEFAULT_TITLE_ID, id).map(|()| println!("chosen\t{id}"))
        }
        Action::Name { id, name } => {
            playthroughs::rename(&data, DEFAULT_TITLE_ID, id, name).map(|()| println!("named\t{id}"))
        }
    };
    done.map_err(|why| anyhow::anyhow!(why))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_one_line_each_and_makes_nothing() {
        let dir = std::env::temp_dir().join(format!("xiaohu-playthrough-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let text = listed(false, &dir).unwrap();
        let lines: Vec<Vec<&str>> = text.lines().map(|line| line.split('\t').collect()).collect();
        assert_eq!(lines[0], ["playthroughs", "off"]);
        assert_eq!(lines[1][..4], ["first", "chosen", "0", "-"]);
        assert_eq!((lines.len(), lines[1].len()), (2, 5));
        assert!(!dir.exists(), "asking makes no folder");
    }
}
