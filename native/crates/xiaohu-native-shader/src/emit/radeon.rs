//! What our programs for a Radeon have over the base's ([`super::set_radeon`]): cures against lost cards, and shapes AMD's compiler makes
//! shorter code of. In groups, each with a switch of its own. Without a Radeon none of it does anything: every other program is byte for byte
//! what it was.
//!
//! Which groups are on is part of the word for the kind of card (`xiaohu-native-pack`, `Card`), so a pack made with others is made again.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

use super::{Radeon, by_hash, radeon};

/// Against lost cards and wrong pictures: rays that go nowhere, views chosen by each lane, ways out of loops, scalar reads past a view.
pub const CURES: u32 = 1;
/// The pass that starts the probes' rays: equal values made once, joins inside one another (`bitcode/opt/{place,nests}.rs`). Without that it
/// takes all 256 registers and 2 KB of memory a lane besides.
pub const JOINS: u32 = 1 << 1;
/// Joins inside loops copied for each way in (`bitcode/opt/tails.rs`): fewer registers.
pub const TAILS: u32 = 1 << 2;
/// Mesh programs that write each output in one place (`bitcode/mesh_once.rs`): 1 KB of the group's memory in place of 15 to 30.
pub const MESH: u32 = 1 << 3;
/// The check of an address that wraps as one maximum (`bitcode/opt/lean/forms.rs`).
pub const WRAPS: u32 = 1 << 4;
/// Waves of 64 lanes on an RX 9000 for the compute programs that were faster so ([`WHOLE_WAVES`]).
pub const WAVES: u32 = 1 << 5;
/// Of our own programs, those written for a Radeon (`xiaohu-native-pack/src/radeon.rs`).
pub const OWN: u32 = 1 << 6;
/// The translation where the program by hand is longer in a Radeon's code (there too).
pub const LONGER: u32 = 1 << 7;
/// What no Radeon has run yet, in our classic engine neither: four programs that trace rays as the converter has them, and the light of the frames
/// before by hand (there too). Off unless asked for.
pub const TEST: u32 = 1 << 8;
/// Killed lanes of a pixel program go on to its end on the cards after the RX 6000 (`lower::with_kills_going_on`), but for seven programs over which cards
/// were lost. On by itself on an RX 9000: an RX 9060 XT ran so for 36,000 frames (29 Dec 2026). On an RX 7000 off, for nobody has run one: there they leave at
/// the kill as on an RX 6000, on which that has run for 27,000.
pub const KILLS: u32 = 1 << 9;
/// The rays of our own programs are told that there are no boxes to look for, only triangles (`xiaohu-native-pack/build_radeon.rs`, `boxless`), as the
/// converter's always are. Over [`CURES`], whose programs they are. Off unless asked for: no Radeon has run it.
pub const NO_BOXES: u32 = 1 << 10;
/// On the cards after the RX 6000: the moving bodies of people without the test an RX 7000's compiler is reported to take the wrong side of ([`folds_search`]).
/// Off unless asked for: no Radeon has run it here.
pub const PEOPLE: u32 = 1 << 11;
/// Seven compute programs of the Coroq contributors' hand (`shaders/radeon`), which an RX 9060 XT runs faster than the translation. On by itself on an
/// RX 9000 alone: no other Radeon has run them.
pub const QUICK: u32 = 1 << 12;

/// Each with its switch's name.
pub const GROUPS: [(u32, &str); 13] = [
    (CURES, "XIAOHU_NATIVE_RADEON_CURES"),
    (JOINS, "XIAOHU_NATIVE_RADEON_JOINS"),
    (TAILS, "XIAOHU_NATIVE_RADEON_TAILS"),
    (MESH, "XIAOHU_NATIVE_RADEON_MESH"),
    (WRAPS, "XIAOHU_NATIVE_RADEON_WRAPS"),
    (WAVES, "XIAOHU_NATIVE_RADEON_WAVES"),
    (OWN, "XIAOHU_NATIVE_RADEON_OWN"),
    (LONGER, "XIAOHU_NATIVE_RADEON_LONGER"),
    (TEST, "XIAOHU_NATIVE_RADEON_TEST"),
    (KILLS, "XIAOHU_NATIVE_RADEON_KILLS_GO_ON"),
    (NO_BOXES, "XIAOHU_NATIVE_RADEON_NO_BOXES"),
    (PEOPLE, "XIAOHU_NATIVE_RADEON_PEOPLE"),
    (QUICK, "XIAOHU_NATIVE_RADEON_QUICK"),
];
pub const ALL: u32 = (1 << GROUPS.len()) - 1;
/// Those that are on where nothing is asked, but on an RX 9000 ([`usual`]).
pub const USUAL: u32 = ALL & !(TEST | WAVES | KILLS | NO_BOXES | PEOPLE | QUICK);

/// Those that are on where nothing is asked: each kind of card has the form that has run on it, and an RX 7000 the RX 6000's.
pub const fn usual(rx_9000: bool) -> u32 {
    if rx_9000 { USUAL | WAVES | KILLS | QUICK } else { USUAL }
}

static ON: AtomicU32 = AtomicU32::new(USUAL);
static RX_9000: AtomicBool = AtomicBool::new(false);

/// The groups that are otherwise than [`usual`] on this kind of card by their switches: `0`, `off`, `false` or `no`, and `1`, `on`, `true` or `yes`. `said`
/// has a switch's value.
pub fn otherwise(rx_9000: bool, said: impl Fn(&str) -> Option<String>) -> u32 {
    let asked = |name: &str| match said(name)?.trim().to_ascii_lowercase().as_str() {
        "0" | "off" | "false" | "no" => Some(false),
        "1" | "on" | "true" | "yes" => Some(true),
        _ => None,
    };
    GROUPS.iter().filter(|g| asked(g.1).is_some_and(|on| on != (usual(rx_9000) & g.0 != 0))).fold(0, |all, g| all | g.0)
}

/// For the programs made from now on in this process: the groups that are otherwise than usual, and whether the card is an RX 9000.
pub fn set(otherwise: u32, rx_9000: bool) {
    ON.store((usual(rx_9000) ^ otherwise) & ALL, Relaxed);
    RX_9000.store(rx_9000, Relaxed);
}

#[cfg(test)]
thread_local! {
    /// The groups on this thread, over [`set`], and whether the card is an RX 9000 (tests).
    pub(crate) static ON_THREAD: std::cell::Cell<Option<(u32, bool)>> = const { std::cell::Cell::new(None) };
}

fn state() -> (u32, bool) {
    #[cfg(test)]
    if let Some(state) = ON_THREAD.get() {
        return state;
    }
    (ON.load(Relaxed), RX_9000.load(Relaxed))
}

/// Whether the programs made now are for a Radeon and have `group`.
pub fn has(group: u32) -> bool {
    radeon().is_some() && state().0 & group != 0
}

fn rx_9000_has(group: u32) -> bool {
    has(group) && state().1
}

/// Three more pixel programs with which Radeons were lost under our classic engine while killed lanes went on in them (`super::LEAVING` has the others).
const LEAVE_AT_THE_KILL: [u64; 3] = [0x43fc_2af1_f709_20f1, 0x59b1_ba49_4f18_c894, 0xc10e_7d95_d826_6d2a];

fn leaves_at_the_kill(hash: u64) -> bool {
    has(CURES) && LEAVE_AT_THE_KILL.contains(&hash)
}

/// Whether the killed lanes of the pixel program `hash` go on to its end: with [`KILLS`] (default on RX 9000,
/// opt-in via `XIAOHU_NATIVE_RADEON_KILLS_GO_ON=1` on RX 6000 and RX 7000 to mend foliage outlines).
pub(crate) fn kills_go_on(hash: u64) -> bool {
    has(KILLS) && !super::LEAVING.contains(&hash) && !leaves_at_the_kill(hash)
}

/// The bounced light. Its place in the heap comes from behind a branch each lane takes for itself; a lane that did not take it holds 0. An
/// RX 6000 told that the place is the same in every lane can take the wrong lane's, a view of another kind, and lose its device. (That is our classic
/// engine's translation. Here the program opens no place in the heap by a number of its own, so it is the same on every Radeon: seen in the pack.)
const BOUNCED_LIGHT: u64 = 0x3e7c_51f5_a390_d0f0;

/// Falling rain: each drop takes its views by numbers of its own. Told that they are the same in every lane, a Radeon draws green and blue
/// streaks (seen on an RX 6700 XT).
const RAIN: [u64; 3] = [0x175b_7bea_0cfc_9a9c, 0x6497_4027_a11d_aa59, 0x89e9_ab13_95b5_d1c9];

/// Whether the places in the heap of the program being made are said to differ between lanes.
pub(crate) fn places_differ() -> bool {
    has(CURES) && {
        let hash = by_hash::current_hash();
        RAIN.contains(&hash) || hash == BOUNCED_LIGHT && radeon() == Some(Radeon::Rdna2)
    }
}

/// Compute programs whose code minds no width, faster in waves of 64 lanes on an RX 9070 XT, whose driver takes 32 otherwise (another project
/// timed them there one by one: 0.001 to 0.055 ms each). The same threads run the same code.
///
/// Not here: the clouds' density (`0908c3a85098c08c`), for which there is a program by hand of a third of the size.
const WHOLE_WAVES: [u64; 24] = [
    0xb58e_b3ca_6ee4_6427, 0x8cb2_7ccf_2d50_c606, 0xc381_deae_d1ad_b29e, 0x6802_9c67_dca0_1425, 0x4fb4_1636_9fc5_0b6e, 0x0016_7d58_cc5a_78d7,
    0x53bf_43a0_abcc_da0e, 0x6bb4_93a3_9685_ddcc, 0x09a7_3f5b_cb3e_e2e8, 0x1171_43a2_78e9_a631, 0xe10b_afd8_8a74_67ad, 0x565c_c0b3_8920_b229,
    0xef05_293f_6107_fc99, 0x9f01_7d90_1137_7efa, 0x7ddd_1b51_1732_d145, 0x11bb_ed94_ee7a_3243, 0x87bf_9e3f_2bf2_f052, 0xdce0_85c0_7b94_14b6,
    0x5ee3_4f7a_7bda_e85b, 0x914e_8614_1fa3_b37f, 0x5d11_3aa6_8307_60b6, 0x0452_fc2d_2e2f_c4c3, 0xd46d_fa0a_9022_64ca,
    // `CS_ReconstructRaymarchClassifiedNoAlpha`: 14% faster in waves of 64 lanes (0.095 -> 0.081 ms on RX 9060 XT).
    0x982f_3ccc_d5c0_4294,
];

pub(crate) fn whole_waves() -> bool {
    rx_9000_has(WAVES) && WHOLE_WAVES.contains(&by_hash::current_hash())
}

/// Whether a scalar read through a root view, which has no end for the card, is held to the first half of the addresses: past that it is one of a
/// place before the view's beginning, and an RX 9000 stops at such a read.
pub(crate) fn holds_scalar_reads() -> bool {
    rx_9000_has(CURES)
}

/// Whether a computed row of a constant buffer is held to the rows there are (`Lower::row_within`): an RX 9000's compiler goes 4 GiB past the buffer over the
/// sum some rows are made by. Not on the others: an RX 6950 XT ran the same programs with rays for 82 minutes, and nobody has run theirs with the mask.
pub(crate) fn holds_rows() -> bool {
    rx_9000_has(CURES)
}

/// Whether the halves of a word are widened without a mask that says nothing (`bitcode/opt/halves.rs`): an RX 9000's compiler loses one of them over it.
pub(crate) fn bare_halves() -> bool {
    rx_9000_has(CURES)
}

/// How far the bodies of people moved since the frame before, for what rays hit. It looks for a record, asks whether it found one, and then asks once more
/// whether there were any to look through.
const MOVING_PEOPLE: u64 = 0xdd24_ff46_af3a_e6ee;

/// Whether that second question is taken out of the program being made (`bitcode/opt/people.rs`).
pub(crate) fn folds_search() -> bool {
    has(PEOPLE) && radeon() == Some(Radeon::Later) && by_hash::current_hash() == MOVING_PEOPLE
}

/// `CS_ScreenProbes_ActivateRays`.
pub(crate) const ACTIVATE_RAYS: u64 = 0x39f0_e9ae_b156_a61c;

pub(crate) fn joins() -> bool {
    has(JOINS) && by_hash::current_hash() == ACTIVATE_RAYS
}

/// Runs `f` for `card` with `groups` on this thread.
#[cfg(test)]
pub(crate) fn with<R>(card: Option<Radeon>, groups: u32, rx_9000: bool, f: impl FnOnce() -> R) -> R {
    let before = (super::TEST_RADEON.replace(card), ON_THREAD.replace(Some((groups, rx_9000))));
    let out = f();
    super::TEST_RADEON.set(before.0);
    ON_THREAD.set(before.1);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_without_a_radeon_and_each_group_by_its_switch() {
        for (group, name) in GROUPS {
            assert!(!with(None, ALL, true, || has(group)), "{name}");
            assert!(with(Some(Radeon::Later), ALL, false, || has(group)), "{name}");
            for rx_9000 in [false, true] {
                let other = otherwise(rx_9000, |n| (n == name).then(|| if group & usual(rx_9000) == 0 { "1" } else { " Off " }.to_owned()));
                assert_eq!(other, group, "{name}");
            }
            assert!(!with(Some(Radeon::Rdna2), ALL & !group, false, || has(group)), "{name}");
        }
        for rx_9000 in [false, true] {
            let all = [None, Some("1"), Some("0"), Some("what")].map(|v| otherwise(rx_9000, |_| v.map(str::to_owned)));
            assert_eq!(all, [0, ALL & !usual(rx_9000), usual(rx_9000), 0]);
        }
    }

    /// An RX 9000 has the form that ran on one, and an RX 7000, which nobody has tried, the RX 6000's unless somebody asks for the other.
    #[test]
    fn killed_lanes_go_on_where_that_has_run_or_is_asked_for() {
        let some = 0x0123_4567_89ab_cdef;
        for rx_9000 in [false, true] {
            assert_eq!(with(Some(Radeon::Later), usual(rx_9000), rx_9000, || kills_go_on(some)), rx_9000);
            assert!(with(Some(Radeon::Later), ALL, rx_9000, || kills_go_on(some)));
            for hash in LEAVE_AT_THE_KILL.into_iter().chain(super::super::LEAVING) {
                assert!(!with(Some(Radeon::Later), ALL, rx_9000, || kills_go_on(hash)), "{hash:016x}");
            }
        }
        assert!(!with(Some(Radeon::Rdna2), usual(false), false, || kills_go_on(some)));
        assert!(with(Some(Radeon::Rdna2), ALL, false, || kills_go_on(some)));
        for hash in LEAVE_AT_THE_KILL.into_iter().chain(super::super::LEAVING) {
            assert!(!with(Some(Radeon::Rdna2), ALL, false, || kills_go_on(hash)), "{hash:016x}");
        }
        assert!(!with(None, ALL, false, || kills_go_on(some)));
        let asked = WAVES | KILLS | QUICK | TEST;
        assert_eq!((usual(false) & asked, usual(true) & asked), (0, WAVES | KILLS | QUICK));
        assert_eq!([false, true].map(|rx_9000| usual(rx_9000) & (NO_BOXES | PEOPLE)), [0; 2], "only when it is asked for");
    }

    #[test]
    fn what_is_for_an_rx_9000_is_for_no_other() {
        for cure in [holds_scalar_reads, holds_rows, bare_halves] {
            assert!(with(Some(Radeon::Later), ALL, true, cure));
            assert!(!with(Some(Radeon::Later), ALL, false, cure));
            assert!(!with(Some(Radeon::Rdna2), ALL, false, cure));
            assert!(!with(Some(Radeon::Later), ALL & !CURES, true, cure));
            assert!(!with(None, ALL, true, cure));
        }
    }
}
