//! Mesh groups that are certain to be off the picture, left out in the mesh
//! program itself (`XIAOHU_GROUP_VOTE`, off).
//!
//! Licensed under GPL-3.0-or-later.
//!
//! The title tests the mesh groups of most of its draws before it draws them:
//! facing, the picture's sides, its depth pyramid. For plants with bones it
//! does not: their mesh programs run every group of every instance, wind and
//! all, and of what they put out half to three quarters is thrown away behind
//! them because it lies past the picture's edge (`crate::vis_audit`, 25 Dec
//! 2026). A mesh group holds its place in the card's store for vertices as
//! long as it runs, and that store is full in these draws.
//!
//! The builds in `group-vote/` of our replacements for two of those programs
//! read what a vertex's place takes first, without the wind. If every vertex
//! of the group is past the same side of the picture by more than the wind can
//! move it (`foliage_group_vote.hlsli`), or its instance is one the title
//! hides, the group sends nothing and ends there. So no pixel changes.
//!
//! NVIDIA alone: elsewhere these replacements run in their `portable/` builds.
//!
//! The switch puts the builds in at the start. While the game runs the word
//! `group_vote=1|0` of `XIAOHU_AT` turns the vote on and off in them: it
//! travels in the dword that carries the host's zero (`USER_ZERO`), bit 0 the
//! vote, the rest the zero.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use xiaohu_shader::RootType;
use xiaohu_shader::emit::{USER_ZERO, UserData};

/// `RootType::Other` kind of the dword of a vote build: [`word`]. Known to the
/// binder alone; no translation declares it.
pub(crate) const USER_VOTE: u32 = 0x10f;

/// Whether the builds with a vote are taken (`XIAOHU_GROUP_VOTE`, alias
/// `VICTORY_GROUP_VOTE`). Read once.
pub(crate) fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        xiaohu_core::switch::asked_either("XIAOHU_GROUP_VOTE", "VICTORY_GROUP_VOTE").unwrap_or(false)
    })
}

/// The live half of the switch.
static ON: AtomicBool = AtomicBool::new(true);

/// `group_vote=1|0` of `XIAOHU_AT`; false for another value, and where the
/// builds that vote are not in.
pub(crate) fn ask(value: &str) -> bool {
    let on = match value {
        "1" | "on" => true,
        "0" | "off" => false,
        _ => return false,
    };
    ON.store(on, Relaxed);
    enabled()
}

/// The dword of [`USER_VOTE`], for lists recorded from now on.
pub(crate) fn word() -> u32 {
    u32::from(ON.load(Relaxed))
}

/// Gives the dword of the host's zero in `user_data` of program `hash` to the
/// vote. A translation without one is refused before (`misses_host_zero`).
pub(crate) fn carry(hash: &str, user_data: &mut [UserData]) {
    let mut given = 0;
    for u in user_data.iter_mut().filter(|u| u.root == RootType::Other(USER_ZERO)) {
        u.root = RootType::Other(USER_VOTE);
        given += 1;
    }
    tracing::info!(
        hash,
        switch_dwords = given,
        "group vote (XIAOHU_GROUP_VOTE): mesh groups of this program that cannot be on the picture end before the \
         wind; live word group_vote=1|0"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_vote_takes_the_zeros_dword_and_no_other() {
        let data = |root, index| UserData { index, slot: 1, root, dword: 0 };
        let mut all = vec![
            data(RootType::Table, 8),
            data(RootType::Other(USER_ZERO), 17),
            data(RootType::Constants, 13),
        ];
        carry("89a622617919c92a", &mut all);
        assert_eq!(all[0].root, RootType::Table);
        assert_eq!((all[1].root, all[1].index), (RootType::Other(USER_VOTE), 17));
        assert_eq!(all[2].root, RootType::Constants);
    }

    #[test]
    fn the_kind_is_no_other_dword_of_the_host() {
        use xiaohu_shader::emit::{
            USER_GROUP_BASE, USER_MEMORY_BASE, USER_PROMOTED_SHIFTS, USER_QUAD_MASK, USER_TABLE_WORD,
            USER_VIEW_ADDRESS, USER_VIEW_BIAS, sites,
        };
        for kind in [
            USER_GROUP_BASE,
            USER_MEMORY_BASE,
            USER_PROMOTED_SHIFTS,
            USER_QUAD_MASK,
            USER_TABLE_WORD,
            USER_VIEW_ADDRESS,
            USER_VIEW_ADDRESS + 1,
            USER_VIEW_BIAS,
            USER_ZERO,
            sites::USER_RTAS_HEAP,
        ] {
            assert_ne!(kind, USER_VOTE);
        }
        assert!(USER_VOTE < sites::USER_RTAS);
    }

    /// The shader takes bit 0 for the vote and the rest for the zero it adds to
    /// its rows: with any other bit it would read other tables.
    #[test]
    fn the_word_is_the_switch_and_nothing_else() {
        assert!(!ask("2"));
        ask("0");
        assert_eq!(word(), 0);
        ask("1");
        assert_eq!(word(), 1);
        let shaders = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
        let header = std::fs::read_to_string(shaders.join("group_vote.hlsli")).unwrap();
        assert!(header.contains("#define XIAOHU_VOTE_ON(word) (((word) & 1u) != 0u)"));
        assert!(header.contains("#define XIAOHU_VOTE_ZERO(word) ((word) >> 1u)"));
    }

    /// Exactly the programs whose shared source has the vote are built with it.
    #[test]
    fn the_two_plants_with_bones_have_a_vote_build() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/replace");
        let mut found: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|e| e == "hlsl"))
            .filter(|e| {
                let source = std::fs::read_to_string(e.path()).unwrap();
                source.lines().any(|line| line.trim() == "#include \"group_vote.hlsli\"")
            })
            .map(|e| e.file_name().into_string().unwrap())
            .collect();
        found.sort();
        assert_eq!(found, ["89a622617919c92a.mesh.hlsl", "fe660f2d6d57de76.mesh.hlsl"]);
        for (common, skinned) in
            [("foliage_mesh_common.hlsli", "FOLIAGE_SKINNED 1"), ("gbuf_foliage_mesh_common.hlsli", "GBUF_FOLIAGE_SKINNED 1")]
        {
            let source = std::fs::read_to_string(dir.join(common)).unwrap();
            assert!(source.contains("#ifdef FOLIAGE_VOTE"), "{common}");
            // The one without bones has the title's own test and must not carry the vote.
            assert!(found.iter().any(|f| std::fs::read_to_string(dir.join(f)).unwrap().contains(skinned)), "{common}");
        }
    }
}
