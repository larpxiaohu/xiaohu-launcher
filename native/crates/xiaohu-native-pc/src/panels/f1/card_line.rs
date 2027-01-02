//! How full the card's memory is, over the rows that fill it, and what a choice takes of it before it is made (`XIAOHU_NATIVE_MENU_CARD_LINE=1`, off by
//! itself). The warnings beside it ([`super`]) speak only where something does not fit; this speaks also while there is room, so that a player sees which
//! rows fill the card.
//!
//! * [`now`]: one line at the top of Graphics and of Frame generation: room left, nearly full or too full, with what the game needs and what it may have.
//!   Textures that are only kept for later do not count: they go as soon as anything needs the room, and with them every card looks full.
//! * [`tag`]: beside a row that can be off, what it takes while it is on.
//! * [`choice`]: under the open list, what the value the cursor is on changes against what is chosen now.
//!
//! Only what has a number speaks ([`has_a_number`]): what [`Wish::needs`] has fitted to measured runs, and NVIDIA's own tables (DLSS Programming Guide 310.6.0,
//! "GPU RAM Usage"; Streamline's guide for DLSS-G, 1.1). Nobody has measured Ray Reconstruction, HDR, the texture rows or the generators that are not DLSS alone,
//! so their rows say nothing, and what the reckoning only guesses of them is left out of the others' numbers.
use super::super::overlay::dmenu;
use super::{CLOSE, Item, MIB, Preview, STARTS, State, Wish, gb, i18n};

fn is_on() -> bool {
    crate::engine::parts::MENU_CARD_LINE.on()
}

// ---- How full it is ----------------------------------------------------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Full {
    Room,
    Nearly,
    TooFull,
}

/// So much moved out by Windows, in MiB, is more than what lies there on any card, where the card is nearly full besides.
const MOVED: u64 = 256;

/// All in MiB: what the game needs, what it may have, and what Windows has moved out of the card. None: nobody knows what it may have.
/// (Nine tenths: from there on the menu's own line of figures is orange, too.)
fn full(needs: u64, room: u64, moved: u64) -> Option<Full> {
    if room == 0 {
        return None;
    }
    let nearly = needs * 10 >= room * 9 || needs + CLOSE > room;
    Some(match () {
        () if needs > room || nearly && moved >= MOVED => Full::TooFull,
        () if nearly => Full::Nearly,
        () => Full::Room,
    })
}

fn says(full: Full, needs: u64, room: u64) -> String {
    let (before, key) = match full {
        Full::Room => (dmenu::SAYS, "look.card.room"),
        Full::Nearly => (dmenu::WARNS, "look.card.nearly"),
        Full::TooFull => (dmenu::WARNS, "look.card.full"),
    };
    format!("{before}{}", i18n::format(key, &[&gb(needs), &gb(room)]))
}

/// The line over the rows, as a heading of the list; none: it is off, or there is no card yet.
pub(in crate::panels::f1) fn now() -> Option<String> {
    if !is_on() {
        return None;
    }
    let [used, room] = crate::render::card_memory_used()?;
    let (needs, room) = (used.saturating_sub(crate::render::figures::kept().later) / MIB, room / MIB);
    full(needs, room, crate::render::strayed::bytes() / MIB).map(|how| says(how, needs, room))
}

// ---- What a choice takes -----------------------------------------------------------------------------------------------------------------------------------

/// The sizes NVIDIA's tables are for (1920x1080, 2560x1440, 3840x2160), in millions of pixels.
const SIZES: [f64; 3] = [2.0736, 3.6864, 8.2944];
/// What DLSS's generated pictures take there, in MB, the same for one and for more.
const GENERATED: [f64; 3] = [272.0, 489.0, 725.0];

/// What one of DLSS's models takes there, in MB: the same on every series of cards within 3. By the library's number, its letter's place in the alphabet.
/// (Nobody names what J takes.)
fn model(number: u32) -> Option<[f64; 3]> {
    const E: u32 = 5;
    const K: u32 = 11;
    const L: u32 = 12;
    const M: u32 = 13;
    match number {
        E => Some([59.0, 95.0, 198.0]),
        K => Some([86.0, 144.0, 307.0]),
        L => Some([114.0, 201.0, 448.0]),
        M => Some([116.0, 204.0, 456.0]),
        _ => None,
    }
}

/// A table's number for a picture of this size: on the straight line through the two sizes around it, or next to it.
fn between(table: [f64; 3], out: (u32, u32)) -> f64 {
    let size = f64::from(out.0) * f64::from(out.1) / 1e6;
    let i = usize::from(size > SIZES[1]);
    let share = (size - SIZES[i]) / (SIZES[i + 1] - SIZES[i]);
    (table[i] + (table[i + 1] - table[i]) * share).max(0.0)
}

/// What a wish takes of that which has a number, in MiB. `by_dlss`: DLSS generates the pictures.
fn takes(wish: &Wish, by_dlss: bool) -> f64 {
    let generated = if by_dlss { wish.generated } else { 0 };
    let known = Wish { reconstruction: false, sharper: false, coarser_nearest: None, coarser_near: None, farther: 0.0, generated, ..wish.clone() };
    let mut all = known.needs() as f64;
    if generated > 0 {
        // (Beyond 2560x1440 the reckoning has a part of it elsewhere, which does not go with it: NVIDIA's number is the larger one there.)
        let [one, none] = [1, 0].map(|generated| Wish { generated, ..known.clone() }.needs() as f64);
        all += (between(GENERATED, wish.out) - (one - none)).max(0.0);
    }
    all
}

/// What the other model takes more, in MB, both for the picture's size `out`. None: one of them has no number.
fn models_apart(before: Option<u32>, after: Option<u32>, out: (u32, u32)) -> Option<f64> {
    let of = |number: Option<u32>| number.and_then(model).map(|table| between(table, out));
    Some(of(after)? - of(before)?)
}

/// DLSS's model with these settings. None: it is not DLSS that enlarges the picture, or Ray Reconstruction does, which has models of its own.
fn model_with(with: &Preview, s: &State, wish: &Wish) -> Option<u32> {
    let dlss = matches!(with.value(s, "upscaler"), None | Some(1.0)) && crate::render::dlss::there();
    if !dlss || wish.reconstruction {
        return None;
    }
    // (The row has the setting's words; one it does not have, "default", is nobody's choice.)
    let (row, setting) = (with.row(s, "dlss_preset"), xiaohu_native_game::settings::SETTINGS.iter().find(|def| def.key == "dlss_preset")?);
    let chosen = setting.choices.iter().find(|choice| choice.text.eq_ignore_ascii_case(row)).map(|choice| choice.value as u32);
    Some(crate::render::dlss::model_for(chosen, wish.part))
}

/// The rows whose values have a number. (Not the upscaler itself: what FSR takes nobody has measured here. Not the presets: they set rows without one.)
fn has_a_number(s: &State, item: Item) -> bool {
    match item {
        Item::Console => true,
        Item::Start(i) => matches!(STARTS[i].key, "ray_tracing" | "aspect_ratio" | "supersampling" | "crisp_shadows" | "dlss_preset"),
        Item::Opt(o) => match s.opts[o].def.key {
            "resolution" | "upscaler_mode" | "scaling_mode" => true,
            "frame_generation" => crate::render::generate::is_dlss_to_be(),
            _ => false,
        },
        _ => false,
    }
}

/// MiB more than now, or fewer, with the value the open list is at.
fn apart(s: &State, item: Item, choosing: Option<usize>) -> Option<f64> {
    if choosing.is_none() || !has_a_number(s, item) {
        return None;
    }
    let by_dlss = crate::render::generate::is_dlss_to_be();
    let [now, new] = [Preview::default(), Preview::of(s, item, choosing)];
    let [before, after] = [now.wish(s), new.wish(s)];
    let models = models_apart(model_with(&now, s, &before), model_with(&new, s, &after), after.out);
    if matches!(item, Item::Start(i) if STARTS[i].key == "dlss_preset") {
        return models;
    }
    Some(takes(&after, by_dlss) - takes(&before, by_dlss) + models.unwrap_or(0.0))
}

/// "about +0.5 GB", "about -60 MB". None: too little for a word.
fn words(mib: f64) -> Option<String> {
    let (key, number) = match mib.abs() {
        size if size < 10.0 => return None,
        size if size < 95.0 => ("look.card.mb", format!("{:+.0}", (mib / 10.0).round() * 10.0)),
        _ => ("look.card.gb", format!("{:+.1}", mib / 1024.0)),
    };
    Some(i18n::format(key, &[&number]))
}

/// The line under the open list.
pub(in crate::panels::f1) fn choice(s: &State, item: Item, choosing: Option<usize>) -> Option<String> {
    if !is_on() {
        return None;
    }
    let says = words(apart(s, item, choosing)?)?;
    Some(i18n::format("look.card.choice", &[&says]))
}

/// What a row that can be off takes while it is on, whichever it is now.
pub(in crate::panels::f1) fn tag(s: &State, item: Item) -> Option<String> {
    if !is_on() || !has_a_number(s, item) {
        return None;
    }
    let wish = Preview::default().wish(s);
    let [off, on] = match item {
        Item::Start(i) if STARTS[i].key == "ray_tracing" && crate::render::card_traces() => [false, true].map(|rays| Wish { rays, ..wish.clone() }),
        Item::Start(i) if STARTS[i].key == "crisp_shadows" => {
            let with = |value: &str| {
                let at = STARTS[i].values.iter().position(|(there, _)| *there == value)?;
                Some(Preview { starts: vec![(i, at)], ..Preview::default() }.wish(s))
            };
            [with("0")?, with("1")?]
        }
        Item::Opt(o) if s.opts[o].def.key == "frame_generation" && wish.upscaled => [0, wish.generated.max(1)].map(|generated| Wish { generated, ..wish.clone() }),
        _ => return None,
    };
    words(takes(&on, true) - takes(&off, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eight_gb() -> Wish {
        Wish {
            out: (3840, 2160),
            part: 0.5,
            series_s: true,
            rays: true,
            reconstruction: true,
            generated: 0,
            sharper: true,
            coarser: 0,
            coarser_nearest: None,
            coarser_near: None,
            farther: 1.0,
            hdr: false,
            upscaled: true,
            crisp_shadows_mb: 0,
        }
    }

    #[test]
    fn the_line_has_three_states() {
        // An RTX 5060 Ti of 8 GB: 7,075 MiB for the game.
        let of = |needs, moved| full(needs, 7_075, moved).unwrap();
        assert_eq!([of(5_000, 0), of(6_300, 0), of(6_500, 0), of(7_075, 0), of(7_076, 0)], [Full::Room, Full::Room, Full::Nearly, Full::Nearly, Full::TooFull]);
        // What Windows moved out counts where the card is nearly full, and not where it has room again.
        assert_eq!([of(6_900, 600), of(5_000, 600), of(6_900, 64)], [Full::TooFull, Full::Room, Full::Nearly]);
        assert_eq!(full(5_000, 0, 0), None, "nobody knows what it may have");
    }

    #[test]
    fn the_tables_are_met_at_their_sizes_and_go_straight_between() {
        for table in [GENERATED, model(5).unwrap(), model(11).unwrap(), model(12).unwrap(), model(13).unwrap()] {
            for (at, out) in [(1920, 1080), (2560, 1440), (3840, 2160)].into_iter().enumerate() {
                assert!((between(table, out) - table[at]).abs() < 0.01, "{table:?} {out:?}");
            }
            let wide = between(table, (3440, 1440));
            assert!(wide > table[1] && wide < table[2] && between(table, (640, 360)) >= 0.0);
        }
        assert_eq!(model(10), None, "J");
    }

    #[test]
    fn a_model_without_a_number_says_nothing() {
        let four_k = (3840, 2160);
        assert_eq!(models_apart(Some(13), Some(11), four_k).map(f64::round), Some(-149.0));
        assert_eq!(models_apart(Some(11), Some(11), four_k), Some(0.0));
        assert_eq!([models_apart(Some(11), Some(10), four_k), models_apart(None, Some(11), four_k)], [None; 2]);
    }

    #[test]
    fn generated_pictures_take_what_was_measured_or_what_nvidia_says() {
        let more = |out, by_dlss| {
            let of = |generated| takes(&Wish { out, generated, ..eight_gb() }, by_dlss);
            of(1) - of(0)
        };
        // (550 to 580 MiB at 2560x1440, five times on that card.)
        assert!((500.0..=580.0).contains(&more((2560, 1440), true)));
        assert!((720.0..=730.0).contains(&more((3840, 2160), true)));
        assert_eq!(more((2560, 1440), false), 0.0, "another generator has no number");
    }

    #[test]
    fn guesses_are_in_no_number() {
        let of = eight_gb();
        for other in [Wish { reconstruction: false, ..of.clone() }, Wish { sharper: false, ..of.clone() }, Wish { farther: 0.0, ..of.clone() }] {
            assert_eq!(takes(&of, true), takes(&other, true), "{other:?}");
        }
        // Rays as they were measured on a Series S, without what Ray Reconstruction may take.
        assert_eq!((takes(&of, true) - takes(&Wish { rays: false, reconstruction: false, ..of.clone() }, true)).round(), 700.0);
    }

    #[test]
    fn a_number_is_short_and_has_its_sign() {
        i18n::initialize(Some("en"));
        let of = |mib| words(mib).unwrap_or_default();
        assert_eq!([of(531.0), of(-149.0), of(27.0), of(-61.0), of(9.0), of(0.0)], ["about +0.5 GB", "about -0.1 GB", "about +30 MB", "about -60 MB", "", ""]);
        assert!(says(Full::Room, 5_530, 7_075).starts_with(dmenu::SAYS) && says(Full::TooFull, 7_300, 7_075).starts_with(dmenu::WARNS));
        assert!(says(Full::Nearly, 6_500, 7_075).contains("6.3 of 6.9 GB"));
    }

    #[test]
    fn every_language_has_the_words() {
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../locales");
        let mut count = 0;
        for file in std::fs::read_dir(folder).expect("the languages").flatten().map(|file| file.path()).filter(|file| file.extension().is_some_and(|e| e == "json")) {
            let text = std::fs::read_to_string(&file).expect("a language");
            for (key, numbers) in [("room", 2), ("nearly", 2), ("full", 2), ("gb", 1), ("mb", 1), ("choice", 1)] {
                let line = text.lines().find(|line| line.contains(&format!("\"look.card.{key}\""))).unwrap_or_else(|| panic!("{key} in {}", file.display()));
                assert!((0..numbers).all(|n| line.contains(&format!("{{{n}}}"))), "{key} in {}", file.display());
            }
            count += 1;
        }
        assert_eq!(count, 12);
    }
}
