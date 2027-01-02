//! Which of the sets that give memory of a full card back go on by themselves at a start: one rule for every card, in one place. The table is in
//! `docs/PC_RENDER.md`, "Which card has which set"; what is in each set stands in [`super::begin`].
//!
//! What players have today is the rule without a word of anybody's ([`May::default`]). Each way in which it goes further has a switch of its own, and
//! `XIAOHU_NATIVE_CARD_RULE` is the word for all of them. Once runs on a full card have shown them, [`BY_ITSELF`] is the one number to change.
use std::path::Path;
use std::sync::OnceLock;

use super::begin::*;

/// `XIAOHU_NATIVE_CARD_RULE`: `1`: the sets that exist go on wherever they are of use, also with "60 fps", with generated pictures, on cards of 10 and 11 GB
/// and, the four that are chosen once at the start, on all of NVIDIA's up to 12 GB. `2`: on cards under 11.5 GiB [`NEWEST`] besides. A switch of one way's own
/// goes before it.
pub(super) const RULE: &str = "XIAOHU_NATIVE_CARD_RULE";
/// What the rule is where nobody says anything: as in 4.3, until it is measured.
const BY_ITSELF: u8 = 0;

/// Parts no run has shown yet, for the cards that run full at ordinary settings. All but the guard leave the picture as it is. The guard (far textures a
/// level coarser while the card is full, in its steady form) can be seen; `CARD_LINE` does the same by another measure, and two that answer one shortage
/// would take twice what is needed, so that one rests beside it.
const NEWEST: [(&str, &str); 8] = [
    ("XIAOHU_NATIVE_VERTICES_REST", "1"),
    ("XIAOHU_NATIVE_COARSER_FROM_CARD", "1"),
    ("XIAOHU_NATIVE_KEPT_COMES_BACK", "1"),
    ("XIAOHU_NATIVE_VRAM_PRESSURE_STEADY", "1"),
    ("XIAOHU_NATIVE_VRAM_PRESSURE_NEAR_STAYS", "1"),
    ("XIAOHU_NATIVE_CARD_LINE", "0"),
    // (Both do nothing with ray tracing on. Without it 176 MiB go, the 32 of `RAY_LIST_SHORT` among them; the first only keeps the passes away that would
    // read them. "60 fps" says the same two with `XIAOHU_NATIVE_FPS60_RAYLESS=1`.)
    ("XIAOHU_NATIVE_PC_HITS_REST", "1"),
    ("XIAOHU_NATIVE_RAYLESS_SMALL", "1"),
];

fn step_of(said: Option<&str>, on: bool) -> u8 {
    match said.map(str::trim).filter(|said| !said.is_empty()) {
        None => BY_ITSELF,
        Some("2") => 2,
        Some(_) => u8::from(on),
    }
}

/// How far the rule goes in this process.
pub(super) fn rule() -> u8 {
    static HERE: OnceLock<u8> = OnceLock::new();
    *HERE.get_or_init(|| step_of(std::env::var(RULE).ok().as_deref(), xiaohu_native_core::switch::on(RULE)))
}

/// The ways in which the rule goes further than what players have.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct May {
    /// [`WITH_SIXTY`]: the package for 8 GB with "60 fps" too.
    pub(super) sixty: bool,
    /// [`TEN`]: cards of 10 and 11 GB have the full card's set at every size.
    pub(super) ten: bool,
    /// [`WITH_GENERATED`]: cards of 8 GB have the small ones with generated pictures too.
    pub(super) generated: bool,
    /// [`WIDER`]: the four that are chosen once at the start on every card up to 12 GB.
    pub(super) wider: bool,
    /// [`NEWEST`].
    pub(super) newest: bool,
    /// [`WIDEST`]: [`widest_ones`]. No step of the rule brings it: most of them have never run.
    pub(super) widest: bool,
}

impl May {
    /// `word`: what somebody says of a way's own switch, if anything.
    fn of(rule: u8, word: impl Fn(&str) -> Option<bool>) -> May {
        let on = |switch| word(switch).unwrap_or(rule >= 1);
        May { sixty: on(WITH_SIXTY), ten: on(TEN), generated: on(WITH_GENERATED), wider: on(WIDER), newest: rule >= 2, widest: word(WIDEST).unwrap_or(false) }
    }

    pub(super) fn here() -> May {
        May::of(rule(), own_word)
    }
}

/// What the rule goes by.
#[derive(Clone, Copy, Debug)]
pub(super) struct Situation<'a> {
    pub(super) card: Option<&'a str>,
    /// The card's bytes, or those of the limit a variable says ([`effective_card_memory`]).
    pub(super) limited: u64,
    /// "60 fps" counts in this start.
    pub(super) sixty: bool,
    /// Generated pictures are asked for.
    pub(super) generates: bool,
    /// [`fills_the_card`], by what was chosen before "60 fps" changed it.
    pub(super) fills: bool,
    /// What somebody says of `XIAOHU_NATIVE_EIGHT_GB_PACK` and of `XIAOHU_NATIVE_CARD_SET`.
    pub(super) pack: Option<bool>,
    pub(super) set: Option<bool>,
}

/// What a start gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Sets {
    pub(super) pack: Pack,
    /// [`SMALL_ONES`] without the package (which has them).
    pub(super) small: bool,
    /// [`WIDER_ONES`].
    pub(super) wider: bool,
    /// [`NEWEST`].
    pub(super) newest: bool,
    /// [`widest_ones`].
    pub(super) widest: bool,
}

/// The rule.
pub(super) fn sets_for(s: &Situation, may: May) -> Sets {
    let eight = eight_gb_pack_fits(s.card, s.limited);
    let ten = ten_gb(s.card, s.limited);
    // (With "60 fps" the package for 8 GB alone: what is known of the rays and of the picture's part is from before that choice changed them, and a card of
    // 10 to 12 GB is not full with what it leaves.)
    let pack = if s.sixty && !may.sixty { Pack::None } else { pack_for(s.pack, s.generates, eight, !s.sixty && (ten && may.ten || s.fills)) };
    Sets {
        pack,
        small: may.generated && saves_with_generated(s.pack, s.set, s.generates, eight),
        wider: may.wider && saves_wider(s.set, s.card, s.limited),
        newest: may.newest && (eight || ten) && s.pack != Some(false) && s.set != Some(false),
        widest: may.widest && saves_wider(s.set, s.card, s.limited),
    }
}

/// Gives this start what the rule says. What somebody has said outside of a part's own switch stays. `sixty`: "60 fps" counts.
pub(super) fn at_the_start(settings: &Path, sixty: bool) {
    let there = crate::settings::before_load(settings, |_| false);
    let card = there.card.as_deref();
    let limited = effective_card_memory(there.memory, std::env::var("XIAOHU_NATIVE_CARD_BUDGET_MB").ok().as_deref());
    let s = Situation {
        card,
        limited,
        sixty,
        generates: there.generates,
        fills: fills_the_card(card, there.memory, there.output, there.scale, there.rays),
        pack: crate::render::limit::eight_gb_pack_word(),
        set: own_word(CARD_SET),
    };
    let may = May::here();
    let sets = sets_for(&s, may);
    if may != May::default() {
        tracing::info!(
            "menu: the rule for full cards ({RULE}={}, {may:?}) on {} with {} MiB, \"60 fps\": {sixty}, generated pictures: {}, full by what is drawn: {}: {sets:?}",
            rule(),
            card.unwrap_or("a card nobody knows"),
            limited >> 20,
            s.generates,
            s.fills,
        );
    }
    // (The newest first: what the package says of `CARD_LINE` is the same.)
    if sets.newest {
        NEWEST.iter().for_each(|&(variable, value)| give(variable, value, "a card that runs full, and the newest parts are asked for"));
    }
    let small = |why: &str| SMALL_ONES.iter().for_each(|&variable| give_once(variable, "1", why));
    match sets.pack {
        Pack::Eight => {
            tracing::info!("menu: what gives memory of a card of 8 GB back is on, on {} MiB ({}=0: not)", limited >> 20, crate::render::limit::EIGHT_GB_PACK);
            EIGHT_GB_PACK_VARS.iter().for_each(|&(variable, value)| give_once(variable, value, "a card of 8 GB"));
            small("a card of 8 GB");
        }
        Pack::EightNotHere => tracing::info!(
            "menu: {}=1 stayed off on {} ({} MiB effective; requires NVIDIA < 9 GiB)",
            crate::render::limit::EIGHT_GB_PACK,
            card.unwrap_or("unknown card"),
            limited >> 20
        ),
        Pack::Full => {
            let why = if s.fills { "a card of 10 to 12 GB is about to be full" } else { "a card of 10 or 11 GB" };
            FULL_CARD.iter().for_each(|&variable| give_once(variable, "1", why));
            small(why);
        }
        Pack::None => {}
    }
    if sets.small {
        small("a card of 8 GB with generated pictures");
    }
    if sets.wider {
        WIDER_ONES.iter().for_each(|&variable| give_once(variable, "1", WIDER_WHY));
    }
    if sets.widest {
        widest_ones(s.generates).for_each(|variable| give_once(variable, "1", WIDER_WHY));
    }
    let vars_1440p = full_card_1440p_vars(
        xiaohu_native_core::switch::on(FULL_CARD_1440P),
        s.generates,
        fills_the_card_1440p(card, limited, there.output, there.scale, there.rays),
        sixty,
        s.pack,
        s.set,
    );
    if !vars_1440p.is_empty() {
        tracing::info!(
            "menu: 1440p full-card zero-loss memory savings on ({FULL_CARD_1440P}=1) on {} ({} MiB): {} switches",
            card.unwrap_or("unknown card"),
            limited >> 20,
            vars_1440p.len(),
        );
        vars_1440p.into_iter().for_each(|variable| give_once(variable, "1", FULL_CARD_1440P_WHY));
    }
}

/// Zero-visual-loss memory savers plus DLSS residency priority for 10–12 GB NVIDIA cards at >= 2560x1440 native with rays (`FULL_CARD_1440P=1`).
fn full_card_1440p_vars(enabled: bool, generates: bool, fills_1440p: bool, sixty: bool, pack: Option<bool>, set: Option<bool>) -> Vec<&'static str> {
    if !enabled || !fills_1440p || sixty || pack == Some(false) || set == Some(false) {
        return Vec::new();
    }
    let mut vars: Vec<&'static str> = FULL_CARD_LOSSLESS
        .into_iter()
        .chain(SMALL_ONES)
        .chain(["XIAOHU_NATIVE_SPARSE_FRAMES_COPY", "XIAOHU_NATIVE_SPACE_AHEAD_GO_BACK"])
        .chain((!generates).then_some("XIAOHU_NATIVE_SHOWN_IN_ONE"))
        .chain([NGX_PRIORITY])
        .collect();
    vars.dedup();
    vars
}

/// The same as [`give`], but nothing where the variable has a value already, whoever gave it: no set says a second time what another one said.
fn give_once(variable: &'static str, value: &str, why: &str) {
    if std::env::var_os(variable).is_none_or(|said| said.is_empty()) {
        give(variable, value, why);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;
    const ALL: May = May { sixty: true, ten: true, generated: true, wider: true, newest: false, widest: false };

    fn here(card: &str, mib: u64) -> Situation<'_> {
        Situation { card: Some(card), limited: mib * MIB, sixty: false, generates: false, fills: false, pack: None, set: None }
    }

    /// In the order of the table: the package, the small ones, the wider ones, the newest.
    fn says(s: Situation, may: May) -> (Pack, bool, bool, bool) {
        let sets = sets_for(&s, may);
        (sets.pack, sets.small, sets.wider, sets.newest)
    }

    #[test]
    fn without_a_word_players_have_what_they_had() {
        let none = (Pack::None, false, false, false);
        for card in [here("NVIDIA GeForce RTX 2060", 6_144), here("NVIDIA GeForce RTX 3060 Ti", 8_024)] {
            assert_eq!(says(card, May::default()), (Pack::Eight, false, false, false));
            // (With generated pictures `limit.rs` turns `CARD_SET` on by itself.)
            assert_eq!(says(Situation { generates: true, ..card }, May::default()), none);
            assert_eq!(says(Situation { sixty: true, ..card }, May::default()), none);
        }
        for card in [here("NVIDIA GeForce RTX 3080", 10_053), here("NVIDIA GeForce RTX 4070", 12_010)] {
            assert_eq!(says(card, May::default()), none);
            assert_eq!(says(Situation { fills: true, generates: true, ..card }, May::default()), (Pack::Full, false, false, false));
            assert_eq!(says(Situation { fills: true, sixty: true, ..card }, May::default()), none);
        }
    }

    #[test]
    fn with_the_rule_every_row_of_the_table_is_as_it_stands_there() {
        for card in [here("NVIDIA GeForce RTX 2060", 6_144), here("NVIDIA GeForce RTX 3060 Ti", 8_024), here("NVIDIA GeForce RTX 4070", 8_192)] {
            assert_eq!(says(card, ALL), (Pack::Eight, false, true, false));
            assert_eq!(says(Situation { sixty: true, ..card }, ALL), (Pack::Eight, false, true, false));
            assert_eq!(says(Situation { generates: true, ..card }, ALL), (Pack::None, true, true, false));
            assert_eq!(says(Situation { generates: true, sixty: true, ..card }, ALL), (Pack::None, true, true, false));
        }
        for card in [here("NVIDIA GeForce RTX 3080", 10_053), here("NVIDIA GeForce RTX 2080 Ti", 11_264)] {
            assert_eq!(says(card, ALL), (Pack::Full, false, true, false));
            assert_eq!(says(Situation { generates: true, ..card }, ALL), (Pack::Full, false, true, false));
            assert_eq!(says(Situation { sixty: true, ..card }, ALL), (Pack::None, false, true, false));
        }
        let twelve = here("NVIDIA GeForce RTX 4070", 12_010);
        assert_eq!(says(twelve, ALL), (Pack::None, false, true, false));
        assert_eq!(says(Situation { fills: true, ..twelve }, ALL), (Pack::Full, false, true, false));
        assert_eq!(says(Situation { fills: true, sixty: true, ..twelve }, ALL), (Pack::None, false, true, false));
        // Larger cards, other makers' and a card nobody knows: nothing, whatever is asked for.
        let all = May { newest: true, ..ALL };
        for card in [here("NVIDIA GeForce RTX 5080", 16_303), here("AMD Radeon RX 7600", 8_176), here("Intel(R) Arc(TM) B580", 12_216), here("NVIDIA GeForce RTX 4070", 0)] {
            for (sixty, generates) in [(false, false), (true, false), (false, true), (true, true)] {
                assert_eq!(says(Situation { sixty, generates, ..card }, all), (Pack::None, false, false, false), "{card:?}");
            }
        }
    }

    #[test]
    fn the_newest_are_for_cards_under_twelve_and_a_word_against_the_sets_goes_first() {
        let all = May { newest: true, ..ALL };
        let eight = here("NVIDIA GeForce RTX 3060 Ti", 8_024);
        assert!([6_144, 8_024, 10_053, 11_264].iter().all(|&mib| sets_for(&here("NVIDIA GeForce RTX", mib), all).newest));
        assert!(!sets_for(&here("NVIDIA GeForce RTX 4070", 12_010), all).newest);
        assert!(sets_for(&Situation { sixty: true, generates: true, ..eight }, all).newest);
        assert_eq!(says(Situation { pack: Some(false), ..eight }, all), (Pack::None, false, true, false));
        let against = sets_for(&Situation { set: Some(false), ..eight }, all);
        assert!(!against.newest && !against.wider);
        // Two that take far textures' detail for one shortage are never on together.
        assert!(NEWEST.contains(&("XIAOHU_NATIVE_VRAM_PRESSURE_STEADY", "1")) && NEWEST.contains(&("XIAOHU_NATIVE_CARD_LINE", "0")));
    }

    #[test]
    fn the_widest_savings_come_by_their_own_word_alone() {
        let asked = May::of(0, |switch| (switch == WIDEST).then_some(true));
        assert_eq!(asked, May { widest: true, ..May::default() });
        assert!((0..=2).all(|rule| !May::of(rule, |_| None).widest), "no step of the rule brings what has not run");
        let twelve = here("NVIDIA GeForce RTX 4070", 12_010);
        let has = |s: Situation| sets_for(&s, asked).widest;
        for (sixty, generates) in [(false, false), (true, false), (false, true), (true, true)] {
            assert!(has(Situation { sixty, generates, ..twelve }));
        }
        assert!(!has(Situation { set: Some(false), ..twelve }));
        assert!([here("NVIDIA GeForce RTX 5080", 16_303), here("AMD Radeon RX 7600", 8_176)].into_iter().all(|s| !has(s)));
        // Two pictures of the window's go into one only where nobody makes pictures between them.
        let in_one = "XIAOHU_NATIVE_SHOWN_IN_ONE";
        assert!(widest_ones(false).any(|one| one == in_one) && !widest_ones(true).any(|one| one == in_one));
        assert_eq!(widest_ones(true).count() + 1, widest_ones(false).count());
    }

    #[test]
    fn a_word_of_a_ways_own_goes_before_the_rule() {
        assert_eq!([step_of(None, true), step_of(Some(" "), true), step_of(Some("2"), true), step_of(Some("1"), true), step_of(Some("0"), false)], [BY_ITSELF, BY_ITSELF, 2, 1, 0]);
        assert_eq!(May::of(0, |_| None), May::default());
        assert_eq!(May::of(1, |_| None), ALL);
        assert_eq!(May::of(2, |_| None), May { newest: true, ..ALL });
        assert_eq!(May::of(1, |switch| (switch == WITH_SIXTY).then_some(false)), May { sixty: false, ..ALL });
        assert_eq!(May::of(0, |switch| (switch == TEN).then_some(true)), May { ten: true, ..May::default() });
    }

    #[test]
    fn full_card_1440p_reclaims_zero_loss_memory_and_protects_dlss_on_12gb_native_rt() {
        let rtx = Some("NVIDIA GeForce RTX 4070");
        let amd = Some("AMD Radeon RX 7700 XT");
        let twelve = 12_010 * MIB;
        assert!(fills_the_card_1440p(rtx, twelve, Some((2560, 1440)), Some(1.0), true));
        assert!(!fills_the_card_1440p(rtx, twelve, Some((2560, 1440)), Some(0.667), true), "1440p Quality stays off");
        assert!(!fills_the_card_1440p(rtx, twelve, Some((1920, 1080)), Some(1.0), true), "1080p native stays off");
        assert!(!fills_the_card_1440p(rtx, twelve, Some((2560, 1440)), Some(1.0), false), "rayless stays off");
        assert!(!fills_the_card_1440p(rtx, 16_303 * MIB, Some((2560, 1440)), Some(1.0), true), "16 GB stays off");
        assert!(!fills_the_card_1440p(amd, twelve, Some((2560, 1440)), Some(1.0), true), "non-NVIDIA stays off");
        // Off by default, and respects explicit opt-outs.
        assert!(full_card_1440p_vars(false, false, true, false, None, None).is_empty());
        assert!(full_card_1440p_vars(true, false, true, true, None, None).is_empty());
        assert!(full_card_1440p_vars(true, false, true, false, Some(false), None).is_empty());
        assert!(full_card_1440p_vars(true, false, true, false, None, Some(false)).is_empty());
        let vars = full_card_1440p_vars(true, false, true, false, None, None);
        assert!(vars.contains(&"XIAOHU_NATIVE_CARD_SET"));
        assert!(vars.contains(&"XIAOHU_NATIVE_KEPT_BY_ROOM"));
        assert!(vars.contains(&"XIAOHU_NATIVE_FREE_DEAD_PROACTIVE"));
        assert!(vars.contains(&"XIAOHU_NATIVE_SHOWN_IN_ONE"));
        assert!(vars.contains(&"XIAOHU_NATIVE_NGX_PRIORITY"));
        // Omits switches that can lower texture mip detail early.
        for lossy in ["XIAOHU_NATIVE_VRAM_HEADROOM", "XIAOHU_NATIVE_CARD_LINE", "XIAOHU_NATIVE_VRAM_PRESSURE"] {
            assert!(!vars.contains(&lossy), "{lossy}");
        }
        // Frame generation drops `SHOWN_IN_ONE` while keeping the rest.
        let fg = full_card_1440p_vars(true, true, true, false, None, None);
        assert!(!fg.contains(&"XIAOHU_NATIVE_SHOWN_IN_ONE") && fg.contains(&"XIAOHU_NATIVE_NGX_PRIORITY"));
    }
}
