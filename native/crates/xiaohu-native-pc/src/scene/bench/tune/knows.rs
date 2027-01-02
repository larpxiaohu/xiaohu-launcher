//! What "Tune my PC" knows besides the frames of a round, and what it makes of it. Three parts that belong together are the way it works
//! (`XIAOHU_NATIVE_TUNE_KNOWS=0` turns all three off): alone, the first would take coarser textures for a wave's gain,
//! and the third goes by what the first two say. A fourth is off by itself.
//!
//! What holds the frames is read off ([`cause`]), where one round with fewer pixels let it be guessed. Each round has the time the
//! card worked for a frame by its own clock (`render/work.rs`), the time a frame was held back before it began, and the most frames the game lets
//! itself have. A card that works 85 hundredths of a frame is the limit whatever that round said; one with three tenths of each frame to spare is not;
//! between the two it goes by the goal: a card that needs longer for a frame than the goal allows has to get less work, whatever the processor does; and
//! where something lets no more frames through (a limit, the screen's rate, a window put away), nothing is lowered at all, as nothing would help.
//! (On the bench at 2560x1440 with rays, where the card works 86 to 91 hundredths of a frame, the round with fewer pixels said "processor" in one
//! run of three, and the people and the view were tried first in all three, for nothing: `opus-tune-d1`, `-r3`, `-r7` of 1 Jan 2027. At 1280x720 on
//! six processors, where the card works 45 hundredths of a frame, it said "card": `opus-tune-d2`.)
//!
//! The card's memory has to last for play, not for the run ([`short_by`]). A run stands at one place for three minutes, and play
//! has a little more of the card ([`GROWS`]). What reaches the goal and will not have the memory is not there yet: the steps that free memory go
//! first then, and count by what they free. Where the memory will do, those steps are not tried at all: they win no frames (coarser textures were put
//! back in three runs of three that tried them).
//!
//! `XIAOHU_NATIVE_TUNE_STEPS=1` (off by itself: no run of the game has tried one of them): more steps, each a lower value of a setting that can change
//! while the game runs ([`MORE`]), and at the end, where the goal is not reached and there are 40 real frames a second or more, generated pictures as an offer: nothing of it is put on.
//!
//! Fewer runs give up though the goal is to be had (`super::Tune::jump`, `goes_on`, `pair`). Where the card is the
//! limit, the size that will do is reckoned from the look at the limit and tried first; a check that misses the goal goes one step on, twice at the
//! most; and where no single step is left, two go at once. On the paper PCs (`paper.rs`, and a model of it with these parts: 40 PCs, three goals, 20
//! runs each; no promise to a player) the goal was reached in 83 and 91 of 100 runs for 76 and 84, with waves as in our logs and on a calm PC.
//!
//! (The run is the city at noon in the sun, and nothing is added for the night or the rain: the one pair of runs there is, 30 Dec 2026, had 53.2 by day
//! and 58.4 by night, `opus-420c-qday` and `-qnight`, the second with one switch more.)
use super::{Lever, Limit, Own};

pub(super) const KNOWS: &str = "XIAOHU_NATIVE_TUNE_KNOWS";
pub(super) const STEPS: &str = "XIAOHU_NATIVE_TUNE_STEPS";

/// Which of the parts are on. (Apart only in the tests, which hold one way of searching against another.)
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Parts {
    pub(crate) knows: bool,
    pub(crate) margin: bool,
    pub(crate) steps: bool,
    pub(crate) reach: bool,
}

impl Parts {
    /// As the variables of this start have them.
    pub(crate) fn asked() -> Parts {
        Parts::with(xiaohu_native_core::switch::default_on(KNOWS), xiaohu_native_core::switch::on(STEPS))
    }

    /// `knows`: the three that belong together; `steps`: the further steps.
    fn with(knows: bool, steps: bool) -> Parts {
        Parts { knows, margin: knows, reach: knows, steps }
    }
}

// ---- What holds the frames ------------------------------------------------------------------------------------------------------------------

/// What a round knows besides its frames.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Signs {
    /// Milliseconds the card worked for a frame on the graphics queue, by its own clock; none: it has none. (The second queue's lists have no clock:
    /// where that is on, the card works 0.8 to 1.4 ms more, a part of them beside the graphics queue.)
    pub(crate) card_ms: Option<f32>,
    /// Milliseconds each frame waited before it began (Reflex): there the processor waits for the card, or for a limit.
    pub(crate) held_ms: Option<f32>,
    /// The most frames a second the game lets itself have now: the player's limit, the screen's rate, a window that is put away.
    pub(crate) most: Option<u32>,
    /// The screen's rate.
    pub(crate) screen: Option<u32>,
    /// Bytes of memory the card has; nought: nobody knows, or it is the PC's own.
    pub(crate) card: u64,
    /// The PC runs on its battery.
    pub(crate) battery: bool,
    /// A set that saves the card's memory is on already: the package for cards of 8 GB, or F1's "8 GB mode".
    pub(crate) saves: bool,
    /// The card that draws is not NVIDIA's.
    pub(crate) other_maker: bool,
}

impl Signs {
    /// Of the round that is just over.
    pub(crate) fn now() -> Signs {
        Signs {
            card_ms: crate::render::card_round(),
            held_ms: crate::render::reflex::holds(),
            most: crate::render::frames::most(),
            screen: crate::render::screen_rate(),
            card: if crate::render::card_shares() { 0 } else { crate::render::card_memory() },
            battery: crate::system::on_battery() == Some(true),
            // (The start says `CARD_SET` where it has the package or a full card's set on by itself: `panels/f1/base/card_sets.rs`.)
            saves: ["XIAOHU_NATIVE_CARD_SET", "XIAOHU_NATIVE_EIGHT_GB_MODE"].into_iter().any(xiaohu_native_core::switch::on) || crate::render::limit::eight_gb_pack_wanted(),
            other_maker: !crate::panels::nvidia_draws(),
        }
    }

    /// Of several rounds of the same settings: the times between theirs, the rest as the last one has it.
    pub(super) fn of(rounds: &[Signs]) -> Option<Signs> {
        let mean = |of: fn(&Signs) -> Option<f32>| {
            let all: Vec<f32> = rounds.iter().filter_map(of).filter(|ms| ms.is_finite() && *ms >= 0.0).collect();
            (!all.is_empty()).then(|| all.iter().sum::<f32>() / all.len() as f32)
        };
        Some(Signs { card_ms: mean(|signs| signs.card_ms), held_ms: mean(|signs| signs.held_ms), ..*rounds.last()? })
    }
}

/// What holds the frames where they are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Cause {
    /// The card works nearly all of a frame.
    Card,
    /// The card has time to spare and nothing holds the frames back.
    Processor,
    /// Neither alone: a step on either side helps a little.
    Both,
    /// Something lets no more frames through: so many a second (nought: nobody knows how many). No setting of the picture changes that.
    Rate(u32),
}

impl Cause {
    /// What the search goes by: none where everything may be tried, or nothing.
    pub(super) fn limit(self) -> Option<Limit> {
        match self {
            Cause::Card => Some(Limit::Card),
            Cause::Processor => Some(Limit::Processor),
            Cause::Both | Cause::Rate(_) => None,
        }
    }
}

/// From this share of a frame on the card is what holds the frames; below the second it has time to spare; held back for so much of a frame, the
/// processor has time left. (The share of our lists on the graphics queue, out of the logs of 31 Dec and 1 Jan, a frame's length beside each: at
/// 2560x1440 with rays 86 to 92 hundredths with the second queue, `opus-pair430-1-2B-150`, `opus-tune-r3`, `-r7`, and 94 to 98 held to 8 GB,
/// `opus-sm-eight0`; at 1280x720 on fewer processors 45, `opus-tune-d2`, and 68 to 82, `opus-c430-cbase-1`, `-pw430-1`. F2 has 93 and 80, of the
/// driver's word, which counts all queues.)
const BUSY: f32 = 0.85;
const NEARLY: f32 = 0.70;
const HELD: f32 = 0.25;
/// So near the most frames the game lets itself have, that is what holds them (F2's too).
const AT_MOST: f32 = 0.95;
/// So near the screen's rate, or a half of it, with a card that has time to spare: something outside the game keeps to the screen (the driver's panel,
/// a sync). Narrow, for whoever is taken for held gets no step at all, and a PC may have 72 frames a second by chance.
const AT_SCREEN: f32 = 0.005;

/// The screen's rate or a half of it that `fps` keeps to.
fn kept_to_screen(fps: f32, screen: Option<u32>) -> Option<u32> {
    let hertz = screen.filter(|&hertz| hertz >= 24)? as f32;
    (1..=2).map(|part| hertz / part as f32).find(|rate| *rate >= 20.0 && (fps - rate).abs() <= AT_SCREEN * rate).map(|rate| rate.round() as u32)
}

/// What holds the frames of the player's settings. `fps`: their frames a second; `signs`: what their rounds know; `guessed`: what the round with fewer
/// pixels said. None: nothing is known, neither read nor guessed.
pub(super) fn cause(fps: f32, signs: &Signs, guessed: Option<Limit>) -> Option<Cause> {
    if !fps.is_finite() || fps <= 0.0 {
        return None;
    }
    let frame = 1000.0 / fps;
    // (The game's own limit first: with it the card and the processor both have time to spare, and look like the other's fault.)
    if let Some(most) = signs.most.filter(|&most| most > 0 && fps >= AT_MOST * most as f32) {
        return Some(Cause::Rate(most));
    }
    let held = signs.held_ms.is_some_and(|ms| ms.is_finite() && ms >= HELD * frame);
    let Some(share) = signs.card_ms.filter(|ms| ms.is_finite() && *ms >= 0.0).map(|ms| ms / frame) else {
        // (No clock: what the round with fewer pixels said, as before.)
        return guessed.map(|limit| if limit == Limit::Card { Cause::Card } else { Cause::Processor });
    };
    Some(match share {
        share if share >= BUSY => Cause::Card,
        // (Reflex holds each frame back until the card is free: the card's share is smaller by that, and it is the card all the same.)
        share if share >= NEARLY && held => Cause::Card,
        share if share >= NEARLY => if guessed == Some(Limit::Card) { Cause::Card } else { Cause::Both },
        // (Three tenths of each frame to spare on the card, and the frames at the screen's rate or held back: neither of the two is waited for.)
        _ if guessed != Some(Limit::Card) && kept_to_screen(fps, signs.screen).is_some() => Cause::Rate(kept_to_screen(fps, signs.screen).unwrap_or(0)),
        _ if guessed != Some(Limit::Card) && held => Cause::Rate(0),
        // (Fewer pixels clearly gave more frames: that was measured, and counts beside a clock that sees the graphics queue alone.)
        _ if guessed == Some(Limit::Card) => Cause::Both,
        _ => Cause::Processor,
    })
}

// ---- The card's memory ----------------------------------------------------------------------------------------------------------------------

/// What play has of the card's memory beyond what a round of the run saw, as a share of that. (From half a minute after the world was there to the
/// most of a drive: 6,776 to 7,420 and 6,324 to 6,822 MiB held to 8,192, `opus-sm-eight0` and `-eight1`.
/// A card with room grows more, 7.9 to 10.1 GB of 10.9 in `opus-pair430-1-2B-150`: textures that only stay for later, which give way.
/// What is over the limit is so at once: 7,374 of 6,942 MiB from the third second on, on a player's RTX 3060 Ti at 3840x2160.)
const GROWS: f64 = 0.08;
/// And so many bytes at the least.
const SPARE: u64 = 512 << 20;
/// A step for the memory counts from so many bytes on.
const FREES: u64 = 100 << 20;
/// The game may have less than this share of the card: another program has a good part of it. (Windows gives a game about nine tenths of a card
/// that nobody else uses: 11,242 of 12,282 MiB on the bench.)
const OTHERS: f64 = 0.75;

/// What the game really has of the card (`[has, may have]`): without the textures nobody shows any more, which stay for later while there is room, and
/// without the empty places of the heaps they lay in. Both give way to anything that wants the room. (The look at the limit throws them all out as the
/// pictures change their size, and they do not come back in a run: 8,089 MiB before it and 5,613 behind it in `opus-tune-r3`, 2,037 of them such
/// textures. Counted, they made every set that was tried look as if it freed 2 GB.)
pub(crate) fn really_has(memory: Option<[u64; 2]>, gives_way: u64) -> Option<[u64; 2]> {
    memory.map(|[has, may]| [has.saturating_sub(gives_way), may])
}

/// By how many bytes the card's memory will be short in play, going by what a round saw (`[has, may have]`); nought: it will do, or nobody knows.
pub(super) fn short_by(memory: Option<[u64; 2]>) -> u64 {
    let Some([has, may]) = memory.filter(|&[has, may]| has > 0 && may > 0) else { return 0 };
    let in_play = has.saturating_add(((has as f64 * GROWS) as u64).max(SPARE));
    in_play.saturating_sub(may)
}

/// Whether a step freed memory that counts: what was short is short by clearly less, or no longer.
pub(super) fn frees(before: Option<[u64; 2]>, after: Option<[u64; 2]>) -> bool {
    let (was, is) = (short_by(before), short_by(after));
    was > 0 && after.is_some() && (is == 0 || is.saturating_add(FREES) <= was)
}

/// The bytes other programs have of a card of `card` bytes, where that is a good part of it: what the game may have is so much less than a card
/// gives that nobody else uses.
pub(super) fn others_have(memory: Option<[u64; 2]>, card: u64) -> Option<u64> {
    let [_, may] = memory.filter(|&[_, may]| may > 0 && card > 0)?;
    ((may as f64) < OTHERS * card as f64).then(|| (card / 10 * 9).saturating_sub(may))
}

// ---- The steps ------------------------------------------------------------------------------------------------------------------------------

/// More that is lowered, with `XIAOHU_NATIVE_TUNE_STEPS`. Each has one step, and is there only where the player has the higher value:
/// - the DLSS model K in the place of M or L: 1.21 ms of the card against 2.30 (29 Dec 2026, RTX 4070, 2560x1440); as sharp where nothing moves, about
///   7 hundredths softer while driving (`render/dlss.rs`). An RTX 40 has it by itself at Quality and Balanced, an RTX 20 or 30 has K or E: it is a step
///   for an RTX 50, which has M, for an RTX 40 at Performance, and for whoever chose M or L;
/// - far lights without shadows by rays: nobody has measured it, so the run does: a step that gives nothing is put back as any other;
/// - textures for the size that is drawn and not for the screen's: memory, and no frames ([`for_memory`]);
/// - Ray Reconstruction off: 1.5 to 3 ms more than model K (`panels/f1/base/sixty.rs`); it is seen, so it comes late.
pub(super) static MORE: [Lever; 4] = [
    Lever { keys: &["dlss_preset"], relieves: Limit::Card, weight: 0.3, steps: &[("k", 11.0)], more_is_better: true },
    Lever { keys: &["distant_rt_shadows"], relieves: Limit::Card, weight: 0.5, steps: &[("off", 0.0)], more_is_better: true },
    Lever { keys: &["sharper_textures"], relieves: Limit::Card, weight: 0.5, steps: &[("off", 0.0)], more_is_better: true },
    Lever { keys: &["ray_reconstruction"], relieves: Limit::Card, weight: 0.9, steps: &[("off", 0.0)], more_is_better: true },
];

/// What the player has of a setting, as [`super::own`] says it, and for a DLSS model nobody chose the one this card has by itself.
/// (Who chose it by a plain word, "faster" or "sharper", has said what he wants of it: the step there is, model K, would be the heavier one for the first.)
pub(crate) fn own(key: &str) -> Option<Own> {
    if key == "dlss_preset" && crate::render::dlss::plain_word_chosen() {
        return None;
    }
    let size = super::own("upscaler_mode").and_then(|own| own.value);
    with_model(key, super::own(key), size.map(|size| crate::render::dlss::model_by_itself(size as f32)))
}

fn with_model(key: &str, own: Option<Own>, model: Option<u32>) -> Option<Own> {
    own.map(|own| if key == "dlss_preset" && own.value.is_none() && !own.by_hand && !own.held { Own { value: model.map(f64::from), ..own } } else { own })
}

/// A lever that frees the card's memory and wins no frames on a card that has room: the textures.
pub(super) fn for_memory(lever: &Lever) -> bool {
    lever.keys.iter().any(|key| matches!(*key, "texture_detail" | "sharper_textures"))
}

/// A lever the card has nothing to do with: the people and the cars in the street.
pub(super) fn for_the_processor_alone(lever: &Lever) -> bool {
    lever.keys.iter().any(|key| matches!(*key, "crowd_density" | "traffic_density"))
}

/// Before every other step.
const FIRST: f32 = -100.0;
/// Behind every step that is for what holds the frames.
const AFTER: f32 = 10.0;

/// Whether a lever may go a step down now, and what is added to what the step costs the picture: the lowest sum goes next. None: it may not.
/// `cause`: what holds the frames, if it was read off; `short`: whether the card's memory will be short in play, if anybody knows; `in_the_way`: the
/// card alone needs longer for a frame than the goal allows ([`in_the_way`]).
pub(super) fn turn(lever: &Lever, parts: Parts, cause: Option<Cause>, short: Option<bool>, in_the_way: bool) -> Option<f32> {
    if parts.margin && for_memory(lever) {
        match short {
            // (Whatever holds the frames: memory that runs out costs more than any of it.)
            Some(true) => return Some(FIRST),
            Some(false) => return None,
            None => {}
        }
    }
    if !parts.knows {
        return Some(0.0);
    }
    match cause {
        Some(Cause::Rate(_)) => None,
        Some(Cause::Card) if for_the_processor_alone(lever) => None,
        // (A shorter view is less for the card too, a little: after the card's own steps.)
        Some(Cause::Card) if lever.relieves == Limit::Processor => Some(AFTER),
        Some(Cause::Processor) if lever.relieves == Limit::Card => None,
        // (Neither alone: whichever keeps the goal away goes first. Below the card's own time no step of the processor's brings a frame.)
        Some(Cause::Both) if (lever.relieves == Limit::Card) != in_the_way => Some(AFTER),
        _ => Some(0.0),
    }
}

/// Whether the card alone needs longer for a frame than `goal` frames a second allow.
pub(super) fn in_the_way(card_ms: Option<f32>, goal: f32) -> bool {
    card_ms.is_some_and(|ms| ms.is_finite() && goal > 0.0 && ms > 1000.0 / goal)
}

/// From so many real frames a second on, generated pictures are worth offering: below that they are seen, and the controls feel late.
const WORTH_GENERATING: f32 = 40.0;
/// The same on another maker's card, where it is FSR's or our own: AMD asks for 60 real frames for the FSR 3.1 one, and no Radeon has a record of any.
const WORTH_GENERATING_ELSEWHERE: f32 = 60.0;

pub(super) fn worth_generating(other_maker: bool) -> f32 {
    if other_maker { WORTH_GENERATING_ELSEWHERE } else { WORTH_GENERATING }
}

/// Whether generated pictures are offered at the end: the goal is not reached, there are enough real frames, and the player has them off and may
/// turn them on here.
pub(super) fn offers_generated(parts: Parts, reached: bool, fps: f32, own: Option<&Own>) -> bool {
    parts.steps && !reached && fps >= WORTH_GENERATING && own.is_some_and(|own| !own.held && own.value == Some(0.0))
}

// ---- What the results say of it ----------------------------------------------------------------------------------------------------------------

/// What a run knew, as its results have it and F1 reads it. Lines that an older F1 passes over.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Known {
    /// What holds the frames (`why = card`, `processor`, `both`, `rate <n>`).
    pub(crate) why: Option<Cause>,
    /// Milliseconds the card worked for a frame of the player's settings, and how long such a frame took (`card = <ms> <ms>`).
    pub(crate) card: Option<(f32, f32)>,
    /// MiB the card's memory will be short by in play with what was found; nought: it will do (`memory = short <MiB>`, `memory = fits`).
    pub(crate) short: Option<u64>,
    /// MiB of the card other programs have (`other = <MiB>`).
    pub(crate) other: Option<u64>,
    /// It was measured on the battery (`battery = yes`).
    pub(crate) battery: bool,
    /// Settings that would help and are the player's to turn on: nothing of them is put on (`offer <key> = <value>`).
    pub(crate) offers: Vec<(String, String)>,
    /// Rows of F1 that count from the next start on, and would help (`advise <row>`).
    pub(crate) advises: Vec<String>,
}

impl Known {
    pub(super) fn text(&self) -> String {
        let mut text = String::new();
        match self.why {
            Some(Cause::Card) => text += "why = card\n",
            Some(Cause::Processor) => text += "why = processor\n",
            Some(Cause::Both) => text += "why = both\n",
            Some(Cause::Rate(most)) => text += &format!("why = rate {most}\n"),
            None => {}
        }
        if let Some((card, frame)) = self.card {
            text += &format!("card = {card:.2} {frame:.2}\n");
        }
        match self.short {
            Some(0) => text += "memory = fits\n",
            Some(mib) => text += &format!("memory = short {mib}\n"),
            None => {}
        }
        if let Some(mib) = self.other {
            text += &format!("other = {mib}\n");
        }
        if self.battery {
            text += "battery = yes\n";
        }
        for (key, value) in &self.offers {
            text += &format!("offer {key} = {value}\n");
        }
        for row in &self.advises {
            text += &format!("advise {row}\n");
        }
        text
    }

    /// Takes a line of the results if it is one of these. Whether it was.
    pub(super) fn takes(&mut self, line: &str) -> bool {
        if let Some(offer) = line.strip_prefix("offer ") {
            if let Some((key, value)) = offer.split_once(" = ") {
                self.offers.push((key.trim().to_owned(), value.trim().to_owned()));
            }
            return true;
        }
        if let Some(row) = line.strip_prefix("advise ") {
            self.advises.push(row.trim().to_owned());
            return true;
        }
        let Some((key, value)) = line.split_once(" = ") else { return false };
        let mut words = value.split_whitespace();
        let mut number = || words.next().and_then(|word| word.parse::<f32>().ok()).filter(|n| n.is_finite() && *n >= 0.0);
        match key {
            "why" => {
                self.why = match value.split_whitespace().next() {
                    Some("card") => Some(Cause::Card),
                    Some("processor") => Some(Cause::Processor),
                    Some("both") => Some(Cause::Both),
                    Some("rate") => Some(Cause::Rate(value.split_whitespace().nth(1).and_then(|most| most.parse().ok()).unwrap_or(0))),
                    _ => None,
                }
            }
            "card" => self.card = number().zip(number()),
            "memory" => {
                self.short = match value.split_whitespace().next() {
                    Some("fits") => Some(0),
                    Some("short") => value.split_whitespace().nth(1).and_then(|mib| mib.parse().ok()),
                    _ => None,
                }
            }
            "other" => self.other = number().map(|mib| mib as u64),
            "battery" => self.battery = value.trim() == "yes",
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::LEVERS;
    use super::*;

    const GB: u64 = 1 << 30;
    const MB: u64 = 1 << 20;

    fn lever(key: &str) -> &'static Lever {
        LEVERS.iter().chain(&MORE).find(|lever| lever.keys.contains(&key)).unwrap_or_else(|| panic!("{key}"))
    }

    #[test]
    fn the_cards_own_clock_says_what_holds_the_frames() {
        let with = |card_ms: f32| Signs { card_ms: Some(card_ms), ..Signs::default() };
        // The bench at 2560x1440 with rays: the card works 14.2 ms of a frame of 16.4 on the graphics queue. It is the card, whatever the round with
        // fewer pixels said: "processor" in `opus-tune-d1`, "card" in `-r3` and `-r7`.
        for guessed in [None, Some(Limit::Processor), Some(Limit::Card)] {
            assert_eq!(cause(61.0, &with(14.2), guessed), Some(Cause::Card), "{guessed:?}");
        }
        // 1280x720 on six processors: 8.6 ms of a frame of 18. The round with fewer pixels gained a tenth there, which counts beside the clock.
        assert_eq!(cause(55.8, &with(8.6), None), Some(Cause::Processor));
        assert_eq!(cause(55.8, &with(8.6), Some(Limit::Processor)), Some(Cause::Processor));
        assert_eq!(cause(55.8, &with(8.6), Some(Limit::Card)), Some(Cause::Both));
        // Between the two: neither alone, unless fewer pixels clearly gave more frames.
        assert_eq!(cause(50.0, &with(15.6), None), Some(Cause::Both));
        assert_eq!(cause(50.0, &with(15.6), Some(Limit::Card)), Some(Cause::Card));
        // Reflex holds each frame back until the card is free: 78 hundredths and a quarter of the frame held are the card.
        assert_eq!(cause(50.0, &Signs { held_ms: Some(6.0), ..with(15.6) }, None), Some(Cause::Card));
        assert_eq!(cause(50.0, &Signs { held_ms: Some(1.0), ..with(15.6) }, None), Some(Cause::Both));
        // No clock: what was guessed, as before; and nothing where nothing was.
        assert_eq!(cause(50.0, &Signs::default(), Some(Limit::Card)), Some(Cause::Card));
        assert_eq!(cause(50.0, &Signs::default(), Some(Limit::Processor)), Some(Cause::Processor));
        assert_eq!((cause(50.0, &Signs::default(), None), cause(0.0, &with(10.0), None), cause(f32::NAN, &with(10.0), None)), (None, None, None));
        // What the search goes by.
        assert_eq!([Cause::Card, Cause::Processor, Cause::Both, Cause::Rate(60)].map(Cause::limit), [Some(Limit::Card), Some(Limit::Processor), None, None]);
    }

    #[test]
    fn a_limit_of_the_frame_rate_is_neither_the_card_nor_the_processor() {
        // "Stay under the screen's rate" on a screen of 144: the game lets itself have 138, and the goal of 144 cannot be reached by any setting.
        let under = Signs { card_ms: Some(4.0), most: Some(138), screen: Some(144), ..Signs::default() };
        assert_eq!(cause(137.6, &under, None), Some(Cause::Rate(138)));
        assert_eq!(cause(137.6, &under, Some(Limit::Processor)), Some(Cause::Rate(138)));
        // Far below what it lets itself have, that is not what holds the frames.
        assert_eq!(cause(70.0, &Signs { card_ms: Some(14.0), ..under }, None), Some(Cause::Card));
        // Something outside the game keeps to the screen (a sync in the driver's panel): 60.0 and 30.0 on a screen of 60 with a card that has time.
        let synced = Signs { card_ms: Some(5.0), screen: Some(60), ..Signs::default() };
        assert_eq!((cause(60.1, &synced, None), cause(30.0, &synced, None)), (Some(Cause::Rate(60)), Some(Cause::Rate(30))));
        assert_eq!(cause(52.0, &synced, None), Some(Cause::Processor), "not at the screen's rate, nor a part of it");
        // A card that is busy at the screen's rate is the card: 60 frames of 14.6 ms of work.
        assert_eq!(cause(60.0, &Signs { card_ms: Some(14.6), screen: Some(60), ..Signs::default() }, None), Some(Cause::Card));
        // Held back for a third of each frame with a card that has time (the driver's limit beside Reflex; a laptop that saves its battery).
        assert_eq!(cause(30.0, &Signs { card_ms: Some(9.0), held_ms: Some(14.0), ..Signs::default() }, None), Some(Cause::Rate(0)));
        assert_eq!((kept_to_screen(71.9, Some(144)), kept_to_screen(71.0, Some(144)), kept_to_screen(48.0, Some(144)), kept_to_screen(60.0, None)), (Some(72), None, None, None));
    }

    #[test]
    fn the_times_of_equal_rounds_are_taken_together() {
        let a = Signs { card_ms: Some(16.0), held_ms: None, most: Some(60), ..Signs::default() };
        let b = Signs { card_ms: Some(17.0), held_ms: Some(2.0), battery: true, card: 8 * GB, ..Signs::default() };
        let both = Signs::of(&[a, b]).unwrap();
        assert_eq!((both.card_ms, both.held_ms, both.most, both.battery, both.card), (Some(16.5), Some(2.0), None, true, 8 * GB));
        assert_eq!(Signs::of(&[Signs { card_ms: Some(f32::NAN), ..a }]).unwrap().card_ms, None);
        assert_eq!(Signs::of(&[]), None);
    }

    #[test]
    fn the_memory_has_to_last_for_play() {
        // The bench's card in four runs of the tuning, and the two drives held to 8 GB, early and at their most: it will do.
        for [has, may] in [[7_634, 11_242], [8_089, 11_242], [6_776, 8_192], [7_420, 8_192], [6_822, 8_192]] {
            assert_eq!(short_by(Some([has * MB, may * MB])), 0, "{has} of {may}");
        }
        // A player's RTX 3060 Ti at 3840x2160: over what Windows gives it from the third second on.
        let full = Some([7_374 * MB, 6_942 * MB]);
        assert!((1_021 * MB..1_023 * MB).contains(&short_by(full)), "{}", short_by(full) / MB);
        // A card with little on it has half a GB to spare at the least.
        assert_eq!((short_by(Some([GB, GB + 512 * MB])), short_by(Some([GB, GB + 511 * MB]))), (0, MB));
        assert_eq!((short_by(None), short_by(Some([0, 8 * GB])), short_by(Some([GB, 0]))), (0, 0, 0));
        // A step counts by what it frees: 100 MiB or more of what was short, or all of it.
        assert!(frees(full, Some([5_500 * MB, 6_942 * MB])) && frees(full, Some([7_200 * MB, 6_942 * MB])));
        assert!(!frees(full, Some([7_320 * MB, 6_942 * MB])), "54 MiB are what two looks differ by");
        assert!(!frees(full, None) && !frees(Some([4 * GB, 8 * GB]), Some([3 * GB, 8 * GB])), "nothing was short");
        // What stays for later is no memory the game needs, and no step is credited with it: `opus-tune-r3` before the look at the limit and behind it.
        let [before, behind] = [(8_089, 2_200), (5_816, 0)].map(|(has, later)| really_has(Some([has * MB, 6_000 * MB]), later * MB));
        assert_eq!(before, Some([5_889 * MB, 6_000 * MB]));
        assert!(short_by(before) > 0 && !frees(before, behind), "73 MiB and not 2.2 GB");
        assert_eq!((really_has(None, MB), really_has(Some([MB, GB]), GB)), (None, Some([0, GB])));
        // Another program has a good part of the card: the game may have 4.5 of 8 GB.
        assert_eq!(others_have(Some([3 * GB, 4_608 * MB]), 8 * GB), Some(8 * GB / 10 * 9 - 4_608 * MB));
        assert_eq!((others_have(Some([3 * GB, 7_300 * MB]), 8 * GB), others_have(Some([3 * GB, 4 * GB]), 0), others_have(None, 8 * GB)), (None, None, None));
    }

    #[test]
    fn what_helps_against_the_limit_goes_first() {
        let (knows, margin) = (Parts { knows: true, ..Parts::default() }, Parts { margin: true, ..Parts::default() });
        let all = ["crowd_density", "draw_distance", "texture_detail", "upscaler_mode", "dlss_preset", "distant_rt_shadows", "sharper_textures", "ray_reconstruction"];
        // With no part on, everything may go as it did.
        for key in all {
            for cause in [None, Some(Cause::Card), Some(Cause::Rate(60))] {
                assert_eq!(turn(lever(key), Parts::default(), cause, Some(true), true), Some(0.0), "{key}");
            }
        }
        let turns = |parts, cause, short| all.map(|key| turn(lever(key), parts, cause, short, false));
        let (go, no, late) = (Some(0.0), None, Some(AFTER));
        // The card: never the people, the view after the card's own steps.
        assert_eq!(turns(knows, Some(Cause::Card), None), [no, late, go, go, go, go, go, go]);
        // The processor: nothing that is the card's.
        assert_eq!(turns(knows, Some(Cause::Processor), None), [go, go, no, no, no, no, no, no]);
        // A limit of the frame rate: nothing at all. Nothing known: everything.
        assert_eq!((turns(knows, Some(Cause::Rate(138)), None), turns(knows, None, None)), ([no; 8], [go; 8]));
        // Neither alone: the card is fast enough for the goal, so the processor's steps go first; or it is not, and its own do.
        assert_eq!(turns(knows, Some(Cause::Both), None), [go, go, late, late, late, late, late, late]);
        assert_eq!(all.map(|key| turn(lever(key), knows, Some(Cause::Both), None, true)), [late, late, go, go, go, go, go, go]);
        assert!(in_the_way(Some(8.6), 144.0) && !in_the_way(Some(8.6), 60.0) && !in_the_way(None, 60.0) && !in_the_way(Some(f32::NAN), 60.0));
        // Memory that will be short: the textures before everything, whatever holds the frames; memory that will do: no step for it.
        let first = Some(FIRST);
        assert_eq!(turns(margin, None, Some(true)), [go, go, first, go, go, go, first, go]);
        assert_eq!(turns(margin, None, Some(false)), [go, go, no, go, go, go, no, go]);
        assert_eq!(turns(margin, None, None), [go; 8], "nobody knows the card's memory: as before");
        let both = Parts { knows: true, margin: true, ..Parts::default() };
        assert_eq!(turns(both, Some(Cause::Rate(60)), Some(true)), [no, no, first, no, no, no, first, no]);
        assert_eq!(turns(both, Some(Cause::Processor), Some(true)), [go, go, first, no, no, no, first, no]);
        assert_eq!(turns(both, Some(Cause::Card), Some(false)), [no, late, no, go, go, go, no, go]);
    }

    #[test]
    fn every_further_step_is_a_lower_value_the_settings_have() {
        use xiaohu_native_game::settings::{SETTINGS, When};
        for lever in &MORE {
            assert_eq!(lever.keys.len(), 1);
            let key = lever.keys[0];
            let def = SETTINGS.iter().find(|def| def.key == key).unwrap_or_else(|| panic!("{key}"));
            // What the player had comes back by this word, and nothing of it waits for a start of the game.
            assert_eq!(crate::settings::named(key, "default"), Ok(None), "{key}");
            assert!(!matches!(def.when, When::Start(_)), "{key}");
            for &(text, value) in lever.steps {
                let choice = def.choices.iter().find(|choice| choice.text == text).unwrap_or_else(|| panic!("{key} = {text}"));
                assert!((choice.value - value).abs() < 1e-4, "{key} = {text}");
                assert_eq!(crate::settings::named(key, text).map(|pick| pick.is_some()), Ok(true), "{key} = {text}");
            }
            // None of them is one the search has already.
            assert!(!LEVERS.iter().any(|old| old.keys.contains(&key)), "{key}");
        }
        // The model: K is below M and L, and not below the older ones, which are faster than it.
        let model = SETTINGS.iter().find(|def| def.key == "dlss_preset").unwrap();
        let value = |text: &str| model.choices.iter().find(|choice| choice.text == text).unwrap().value;
        assert!(value("m") > value("k") && value("l") > value("k") && value("j") < value("k") && value("e") < value("k"));
    }

    #[test]
    fn a_model_nobody_chose_is_the_one_the_card_has() {
        let auto = Own { value: None, back: "default".into(), by_hand: false, held: false };
        let value = |own: &Own, model| with_model("dlss_preset", Some(own.clone()), model).and_then(|own| own.value);
        assert_eq!((value(&auto, Some(13)), value(&auto, Some(5)), value(&auto, None)), (Some(13.0), Some(5.0), None));
        // What the player or a variable says stays, and so does every other setting.
        assert_eq!(value(&Own { value: Some(12.0), by_hand: true, ..auto.clone() }, Some(13)), Some(12.0));
        assert_eq!(value(&Own { held: true, ..auto.clone() }, Some(13)), None);
        assert_eq!((with_model("draw_distance", Some(auto.clone()), Some(13)), with_model("dlss_preset", None, Some(13))), (Some(auto), None));
    }

    #[test]
    fn generated_pictures_are_an_offer_and_only_from_forty_real_frames_on() {
        let steps = Parts { steps: true, ..Parts::default() };
        let off = Own { value: Some(0.0), back: "default".into(), by_hand: false, held: false };
        assert!(offers_generated(steps, false, 48.0, Some(&off)) && offers_generated(steps, false, 40.0, Some(&off)));
        assert!(!offers_generated(steps, false, 39.0, Some(&off)), "too few real frames: they would be seen");
        assert!(!offers_generated(steps, true, 48.0, Some(&off)), "the goal is reached");
        assert!(!offers_generated(Parts::default(), false, 48.0, Some(&off)), "the part is off");
        assert!(!offers_generated(steps, false, 48.0, Some(&Own { value: Some(1.0), ..off.clone() })), "they are on already");
        assert!(!offers_generated(steps, false, 48.0, Some(&Own { held: true, ..off.clone() })) && !offers_generated(steps, false, 48.0, None));
    }

    #[test]
    fn the_results_say_it_and_are_read_again() {
        let known = Known {
            why: Some(Cause::Rate(138)),
            card: Some((16.3, 16.4)),
            short: Some(812),
            other: Some(2048),
            battery: true,
            offers: vec![("frame_generation".into(), "2x".into())],
            advises: vec!["eight_gb".into()],
        };
        let text = known.text();
        assert_eq!(text, "why = rate 138\ncard = 16.30 16.40\nmemory = short 812\nother = 2048\nbattery = yes\noffer frame_generation = 2x\nadvise eight_gb\n");
        let mut read = Known::default();
        assert!(text.lines().all(|line| read.takes(line)));
        assert_eq!(read, known);
        // Nothing known: nothing said. Memory that will do says so.
        assert_eq!((Known::default().text(), Known { short: Some(0), why: Some(Cause::Both), ..Known::default() }.text()), (String::new(), "why = both\nmemory = fits\n".to_owned()));
        // The lines of the results that are not these stay for whoever reads them.
        let mut other = Known::default();
        for line in ["limit = card", "noise = 2.00", "set upscaler_mode = balanced", "kept draw_distance", "tried crowd_density = 65%: 50.10 put back", "# tune 60", ""] {
            assert!(!other.takes(line), "{line}");
        }
        assert_eq!(other, Known::default());
        // An older F1 passes over every one of them (`Found::parse` takes `set`, `kept`, `tried` and six keys).
        assert!(text.lines().all(|line| !line.starts_with("set ") && !line.starts_with("kept ") && !line.starts_with("tried ")));
        assert!(text.lines().filter_map(|line| line.split_once(" = ")).all(|(key, _)| !matches!(key, "limit" | "noise" | "reached" | "steady" | "before" | "after")));
    }

    #[test]
    fn three_parts_go_together_and_the_further_steps_alone() {
        assert_eq!(Parts::with(true, false), Parts { knows: true, margin: true, reach: true, steps: false });
        assert_eq!((Parts::with(false, false), Parts::with(false, true)), (Parts::default(), Parts { steps: true, ..Parts::default() }));
    }

    // ---- The whole search with these parts ---------------------------------------------------------------------------------------------------

    use super::super::{Found, Step, Tune};
    use std::path::{Path, PathBuf};

    type Sets = [(String, String)];

    /// Everything at its best, and nothing chosen.
    fn fresh(key: &str) -> Option<Own> {
        Some(Own { value: Some(if key == "texture_detail" { 0.0 } else { 1.0 }), back: "default".into(), by_hand: false, held: false })
    }

    fn is(sets: &Sets, key: &str, value: &str) -> bool {
        sets.iter().any(|(of, is)| of == key && is == value)
    }

    fn file(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("xiaohu-native-tune-knows-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder.join("r.txt")
    }

    /// Runs a tuning to its end and reads its results. `ms`: how long a frame takes with these settings (`true`: at the look at the limit);
    /// `memory` and `signs`: what a round has besides, by its settings and by how long its frames take.
    fn run(tune: &mut Tune, file: &Path, ms: impl Fn(&Sets, bool) -> f32, memory: impl Fn(&Sets) -> Option<[u64; 2]>, signs: impl Fn(f32) -> Signs) -> (Vec<Step>, Found) {
        let (mut all, mut steps, mut sets) = (Vec::new(), tune.steps(), Vec::<(String, String)>::new());
        for _ in 0..40 {
            let mut more = None;
            for step in &steps {
                match step {
                    Step::Set(key, value) => {
                        sets.retain(|(of, _)| of != key);
                        sets.push((key.clone(), value.clone()));
                    }
                    Step::Measure(name, _) => {
                        let each = ms(&sets, name == "probe");
                        tune.takes(name, &vec![each; 200], memory(&sets));
                        tune.knows(name, signs(each));
                    }
                    Step::Decide => more = Some(tune.decide(file).unwrap()),
                    _ => {}
                }
            }
            all.extend(steps);
            match more {
                Some(more) if !more.is_empty() => steps = more,
                _ => return (all, Found::parse(&std::fs::read_to_string(file).unwrap()).unwrap()),
            }
        }
        panic!("it never ends");
    }

    /// What it tried, in their order (the first is the look at the limit).
    fn tried(steps: &[Step]) -> Vec<(&'static str, &'static str)> {
        steps.iter().filter_map(|step| if let Step::Tell(told) = step { told.tries.first().copied() } else { None }).collect()
    }

    fn measures(steps: &[Step]) -> usize {
        steps.iter().filter(|step| matches!(step, Step::Measure(..))).count()
    }

    #[test]
    fn a_busy_card_never_costs_the_player_the_people_in_the_street() {
        // A PC as the bench at 2560x1440: the card works 88 hundredths of each frame. The street empties while the run goes on, so that fewer people look
        // like eight hundredths more frames; only a smaller picture really helps.
        let ms = |sets: &Sets, probe: bool| match () {
            _ if probe || is(sets, "upscaler_mode", "performance") => 15.0,
            _ if is(sets, "upscaler_mode", "balanced") => 16.0,
            _ if is(sets, "upscaler_mode", "quality") => 17.0,
            _ if is(sets, "crowd_density", "65%") => 16.6,
            _ => 18.0,
        };
        let busy = |each: f32| Signs { card_ms: Some(each * 0.88), ..Signs::default() };
        // As it was: the people go first, and stay away.
        let (steps, before) = run(&mut Tune::new(240, false, fresh), &file("people-before"), ms, |_| None, busy);
        assert_eq!(tried(&steps)[1], ("crowd_density", "65%"));
        assert!(before.sets.contains(&("crowd_density".to_owned(), "65%".to_owned())), "{before:?}");
        assert_eq!(before.known, Known::default(), "no part is on: the results say nothing more");
        // With the card's clock: the people are not tried, the view after the card's own steps, and the picture's size is what is found.
        let knows = Parts { knows: true, ..Parts::default() };
        let (steps, after) = run(&mut Tune::of(240, false, fresh, knows), &file("people-after"), ms, |_| None, busy);
        let order = [("upscaler_mode", "performance"), ("texture_detail", "1 level down"), ("upscaler_mode", "quality"), ("upscaler_mode", "balanced"), ("upscaler_mode", "performance"), ("draw_distance", "80%")];
        assert_eq!(tried(&steps), order);
        assert_eq!(after.sets, [("upscaler_mode".to_owned(), "performance".to_owned())]);
        assert_eq!((after.limit, after.known.why), (Some(Limit::Card), Some(Cause::Card)));
        assert!(after.known.card.is_some_and(|(card, frame)| (card - 15.84).abs() < 0.01 && (frame - 18.0).abs() < 0.01), "{:?}", after.known.card);
        // The same PC where the round with fewer pixels gave nothing (`opus-tune-d1` said "processor" there): the card it is, and no size is tried.
        let flat = |sets: &Sets, _: bool| if is(sets, "draw_distance", "80%") { 17.0 } else { 18.0 };
        let (steps, found) = run(&mut Tune::of(240, false, fresh, knows), &file("people-flat"), flat, |_| None, busy);
        assert_eq!(found.known.why, Some(Cause::Card));
        assert!(tried(&steps).iter().skip(1).all(|(key, _)| !matches!(*key, "upscaler_mode" | "crowd_density")), "{:?}", tried(&steps));
        assert_eq!(found.sets, [("draw_distance".to_owned(), "80%".to_owned())], "what the card has less of with a shorter view is found all the same");
    }

    #[test]
    fn where_neither_is_alone_the_goal_says_which_goes_first() {
        // 1280x720 on six processors as `opus-tune-d2` had it: 8.6 ms of work in a frame of 18, and a tenth more frames with fewer pixels.
        let ms = |_: &Sets, probe: bool| if probe { 16.2 } else { 18.0 };
        let signs = |_: f32| Signs { card_ms: Some(8.6), ..Signs::default() };
        let first = |goal, name| {
            let (steps, found) = run(&mut Tune::of(goal, false, fresh, Parts { knows: true, ..Parts::default() }), &file(name), ms, |_| None, signs);
            assert_eq!(found.known.why, Some(Cause::Both));
            tried(&steps)[1].0
        };
        // For 60 the card is fast enough: the people first. For 144 it is not, whatever the processor does.
        assert_eq!((first(60, "both-60"), first(144, "both-144")), ("crowd_density", "texture_detail"));
    }

    #[test]
    fn under_a_limit_of_the_frame_rate_nothing_is_lowered() {
        // "Stay under the screen's rate" on a screen of 144: 138 frames a second whatever is set, and the goal is the screen's rate.
        let ms = |_: &Sets, _: bool| 1000.0 / 137.6;
        let held = |_: f32| Signs { card_ms: Some(4.0), most: Some(138), screen: Some(144), ..Signs::default() };
        // As it was: "the processor", and the people and the view are tried for nothing.
        let (steps, before) = run(&mut Tune::new(144, false, fresh), &file("rate-before"), ms, |_| None, held);
        assert_eq!((before.limit, before.tried, measures(&steps)), (Some(Limit::Processor), 2, 5));
        let knows = Parts { knows: true, ..Parts::default() };
        let (steps, after) = run(&mut Tune::of(144, false, fresh, knows), &file("rate-after"), ms, |_| None, held);
        assert_eq!((after.limit, after.known.why, after.tried, measures(&steps)), (None, Some(Cause::Rate(138)), 0, 3));
        assert!(after.sets.is_empty() && !after.reached);
        // A limit above the goal holds nothing back that matters: the goal is reached, and that is all.
        let (_, fine) = run(&mut Tune::of(120, false, fresh, knows), &file("rate-fine"), ms, |_| None, held);
        assert!(fine.reached && fine.sets.is_empty());
    }

    #[test]
    fn memory_that_will_run_out_in_play_counts_though_the_goal_is_reached() {
        let margin = Parts { margin: true, ..Parts::default() };
        // 67 frames a second, and the goal is 60. A card of 8 GB that is over what Windows gives (a player's RTX 3060 Ti).
        let ms = |_: &Sets, probe: bool| if probe { 12.0 } else { 15.0 };
        let small = |sets: &Sets| Some([if is(sets, "texture_detail", "1 level down") { 5_500 * MB } else { 7_374 * MB }, 6_942 * MB]);
        let signs = |_: f32| Signs::default();
        // As it was: the goal is reached, and nothing is looked at further.
        let (steps, before) = run(&mut Tune::new(60, false, fresh), &file("memory-before"), ms, small, signs);
        assert!(before.reached && before.sets.is_empty() && measures(&steps) == 3 && before.known.short.is_none());
        // With the margin: coarser textures are tried first and alone, count by the memory they free, and are checked.
        let (steps, after) = run(&mut Tune::of(60, false, fresh, margin), &file("memory-after"), ms, small, signs);
        assert_eq!(tried(&steps), [("upscaler_mode", "performance"), ("texture_detail", "1 level down")]);
        assert_eq!(after.sets, [("texture_detail".to_owned(), "1 level down".to_owned())]);
        assert_eq!((after.reached, after.known.short, after.after.used, measures(&steps)), (true, Some(0), 5_500, 5));
        assert!(after.known.advises.is_empty());
        // Textures that free nothing are put back; the results say by how much the memory will be short and what else would free some.
        let stays = |_: &Sets| Some([7_374 * MB, 6_942 * MB]);
        let (steps, short) = run(&mut Tune::of(60, false, fresh, margin), &file("memory-short"), ms, stays, signs);
        assert_eq!((short.sets.len(), short.tried, short.put_back, measures(&steps)), (0, 1, 1, 4));
        assert_eq!((short.known.short, short.known.advises.as_slice()), (Some(1_022), ["eight_gb".to_owned()].as_slice()));
        // The set that saves memory is on already: it is not named again.
        let (_, saved) = run(&mut Tune::of(60, false, fresh, margin), &file("memory-saved"), ms, stays, |_| Signs { saves: true, ..Signs::default() });
        assert_eq!((saved.known.short, saved.known.advises.len()), (Some(1_022), 0));
        // Nor on a Radeon, where that row turns on what is held back there on purpose.
        let (_, radeon) = run(&mut Tune::of(60, false, fresh, margin), &file("memory-radeon"), ms, stays, |_| Signs { other_maker: true, ..Signs::default() });
        assert_eq!((radeon.known.short, radeon.known.advises.len()), (Some(1_022), 0));
        // The bench's card, 7.6 of 11.0 GB: it will do, and no step for the memory is tried, not even where frames are missing (coarser textures
        // won none in three runs of three).
        let large = |_: &Sets| Some([7_634 * MB, 11_242 * MB]);
        let (steps, found) = run(&mut Tune::of(60, false, fresh, margin), &file("memory-large"), ms, large, signs);
        assert_eq!((found.known.short, found.sets.len(), measures(&steps)), (Some(0), 0, 3));
        let slow = |_: &Sets, probe: bool| if probe { 14.0 } else { 20.0 };
        let (steps, found) = run(&mut Tune::of(60, false, fresh, margin), &file("memory-slow"), slow, large, signs);
        assert!(!tried(&steps).iter().any(|(key, _)| *key == "texture_detail") && found.sets.is_empty(), "{:?}", tried(&steps));
    }

    #[test]
    fn further_steps_go_where_the_player_has_the_higher_value_and_generated_pictures_are_an_offer() {
        let steps_on = Parts { steps: true, ..Parts::default() };
        // The model M by the card's own choice, far shadows by rays on, "Sharper textures" off, Ray Reconstruction off, frame generation off.
        let theirs = |key: &str| {
            let value = match key {
                "texture_detail" | "sharper_textures" | "ray_reconstruction" | "frame_generation" => 0.0,
                "dlss_preset" => 13.0,
                _ => 1.0,
            };
            Some(Own { value: Some(value), back: "default".into(), by_hand: false, held: false })
        };
        // 45 frames a second; the model K gives a tenth, nothing else anything. The goal of 60 is not reached.
        let ms = |sets: &Sets, probe: bool| if probe { 18.0 } else if is(sets, "dlss_preset", "k") { 20.0 } else { 22.0 };
        let (steps, found) = run(&mut Tune::of(60, false, theirs, steps_on), &file("steps"), ms, |_| None, |_| Signs::default());
        // What one notices least first: the model, then far shadows, before the people (0.3 and 0.5 against 0.6).
        assert_eq!(tried(&steps)[1..3], [("dlss_preset", "k"), ("distant_rt_shadows", "off")]);
        assert_eq!(found.sets, [("dlss_preset".to_owned(), "k".to_owned())]);
        assert!(!tried(&steps).iter().any(|(key, _)| matches!(*key, "sharper_textures" | "ray_reconstruction")), "they are off already");
        // 50 real frames a second and the goal not reached: generated pictures are offered, and are in no `set`.
        assert!(!found.reached && found.known.offers == [("frame_generation".to_owned(), "2x".to_owned())]);
        // On another maker's card 50 real frames are too few for it.
        let (_, radeon) = run(&mut Tune::of(60, false, theirs, steps_on), &file("steps-radeon"), ms, |_| None, |_| Signs { other_maker: true, ..Signs::default() });
        assert!(radeon.known.offers.is_empty() && !radeon.reached);
        // Without the part: none of it.
        let (steps, plain) = run(&mut Tune::new(60, false, theirs), &file("steps-plain"), ms, |_| None, |_| Signs::default());
        assert!(plain.sets.is_empty() && plain.known.offers.is_empty() && !tried(&steps).iter().any(|(key, _)| *key == "dlss_preset"));
        // The player has them on already: no offer.
        let on = |key: &str| theirs(key).map(|own| if key == "frame_generation" { Own { value: Some(1.0), ..own } } else { own });
        let (_, found) = run(&mut Tune::of(60, false, on, steps_on), &file("steps-on"), ms, |_| None, |_| Signs::default());
        assert!(found.known.offers.is_empty());
    }

    #[test]
    fn the_size_that_will_do_is_reckoned_from_the_look_at_the_limit() {
        let reach = Parts { knows: true, margin: true, reach: true, ..Parts::default() };
        let busy = |each: f32| Signs { card_ms: Some(each * 0.9), ..Signs::default() };
        // 50 frames a second, and 71 with the fewest pixels. By the pixels between them Quality has 20 ms, Balanced 16.6 and Performance 14.
        let sized = |own: f32, all: f32, least: f32| move |sets: &Sets, probe: bool| {
            let size = match () {
                _ if probe || is(sets, "upscaler_mode", "performance") => 0.5,
                _ if is(sets, "upscaler_mode", "balanced") => 0.58,
                _ if is(sets, "upscaler_mode", "quality") => 2.0 / 3.0,
                _ => own,
            };
            least + (all - least) * (size * size - 0.25) / (own * own - 0.25)
        };
        let at_quality = |key: &str| fresh(key).map(|own| if key == "upscaler_mode" { Own { value: Some(2.0 / 3.0), ..own } } else { own });
        let ms = sized(2.0 / 3.0, 20.0, 14.0);
        let (steps, found) = run(&mut Tune::of(60, false, at_quality, reach), &file("jump"), ms, |_| None, busy);
        assert_eq!(tried(&steps), [("upscaler_mode", "performance"), ("upscaler_mode", "balanced")], "at once, and nothing else is tried");
        assert!(found.reached && found.sets == [("upscaler_mode".to_owned(), "balanced".to_owned())] && found.tried == 1, "{found:?}");
        // 70 takes Performance, over Balanced's head; where not even that will do it is the smallest size too, and the search goes on from there.
        let (steps, found) = run(&mut Tune::of(70, false, at_quality, reach), &file("jump-far"), ms, |_| None, busy);
        assert_eq!((tried(&steps)[1], found.reached), (("upscaler_mode", "performance"), true));
        let (steps, found) = run(&mut Tune::of(120, false, at_quality, reach), &file("jump-out"), ms, |_| None, busy);
        assert!(tried(&steps)[1] == ("upscaler_mode", "performance") && !found.reached && found.tried > 1);
        // From native: the largest size that will do, which is Quality.
        let native = sized(1.0, 22.0, 14.0);
        let (steps, _) = run(&mut Tune::of(60, false, fresh, reach), &file("jump-native"), native, |_| None, busy);
        assert_eq!(tried(&steps)[1], ("upscaler_mode", "quality"), "16.1 ms there; the pixels say so");
        // The processor is the limit: no size is reckoned.
        let (steps, _) = run(&mut Tune::of(60, false, at_quality, reach), &file("jump-not"), |_, _| 20.0, |_| None, |_| Signs { card_ms: Some(8.0), ..Signs::default() });
        assert!(tried(&steps).iter().skip(1).all(|(key, _)| *key != "upscaler_mode"));
        // A DLSS model that costs less than any size goes before it.
        let model = |key: &str| at_quality(key).map(|own| if key == "dlss_preset" { Own { value: Some(13.0), ..own } } else if knows_more(key) { Own { value: Some(0.0), ..own } } else { own });
        let (steps, _) = run(&mut Tune::of(60, false, model, Parts { steps: true, ..reach }), &file("jump-model"), ms, |_| None, busy);
        assert_eq!(tried(&steps)[1..3], [("dlss_preset", "k"), ("upscaler_mode", "balanced")]);
    }

    /// The further steps but the model.
    fn knows_more(key: &str) -> bool {
        matches!(key, "distant_rt_shadows" | "sharper_textures" | "ray_reconstruction")
    }

    #[test]
    fn a_check_that_misses_the_goal_goes_one_step_on() {
        let reach = Parts { knows: true, margin: true, reach: true, ..Parts::default() };
        // The card is the limit. Balanced had a lucky round of 16.4 ms, and has 17.4 where it is checked; Performance has 14.
        let rounds = std::cell::Cell::new(0);
        let ms = |sets: &Sets, probe: bool| {
            rounds.set(rounds.get() + 1);
            match () {
                _ if probe || is(sets, "upscaler_mode", "performance") => 14.0,
                _ if is(sets, "upscaler_mode", "balanced") => if rounds.get() == 4 { 16.4 } else { 17.4 },
                _ => 20.0,
            }
        };
        let at_quality = |key: &str| fresh(key).map(|own| if key == "upscaler_mode" { Own { value: Some(2.0 / 3.0), ..own } } else { own });
        let busy = |each: f32| Signs { card_ms: Some(each * 0.9), ..Signs::default() };
        let room = |_: &Sets| Some([4 * GB, 11 * GB]);
        let (steps, found) = run(&mut Tune::of(60, false, at_quality, reach), &file("check"), ms, room, busy);
        assert!(found.reached && found.sets == [("upscaler_mode".to_owned(), "performance".to_owned())], "{found:?}");
        // The two equal rounds, the look, one try, the check, and the check again.
        assert_eq!((measures(&steps), steps.iter().filter(|step| matches!(step, Step::Measure(name, _) if name == "check")).count()), (6, 2));
        // Without the part the same run ends at the check, and the goal is not reached.
        rounds.set(0);
        let (_, old) = run(&mut Tune::of(60, false, at_quality, Parts { reach: false, ..reach }), &file("check-old"), ms, room, busy);
        assert!(!old.reached, "{old:?}");
        // It ends: two checks more at the most, and no longer than the player was told.
        let never = |sets: &Sets, probe: bool| if probe { 14.0 } else { 30.0 / (1.0 + 0.05 * sets.iter().filter(|(_, value)| value != "default").count() as f32) };
        let (steps, _) = run(&mut Tune::of(240, false, fresh, reach), &file("check-long"), never, |_| None, busy);
        let waits: u128 = steps.iter().map(|step| if let Step::Wait(ms) | Step::Measure(_, ms) = step { *ms } else { 0 }).sum();
        assert!(measures(&steps) <= 3 + super::super::MOST_TRIES + 1 && waits <= 180_000, "{} rounds, {waits} ms", measures(&steps));
        let told: Vec<_> = steps.iter().filter_map(|step| if let Step::Tell(told) = step { Some((told.nth, told.of)) } else { None }).collect();
        assert!(told.iter().enumerate().all(|(at, &(nth, of))| nth == at + 1 && nth <= of), "{told:?}");
    }

    #[test]
    fn where_no_single_step_is_left_two_go_at_once() {
        // Processor and card both near the limit: a step of the view or of the size alone gains a hundredth and a half and is put back, both together
        // gain a tenth.
        let ms = |sets: &Sets, probe: bool| match (is(sets, "crowd_density", "65%"), probe || sets.iter().any(|(key, value)| key == "upscaler_mode" && value != "default")) {
            (true, true) => 16.3,
            (false, false) => 18.0,
            _ => 17.75,
        };
        let both = |_: f32| Signs { card_ms: Some(14.0), ..Signs::default() };
        let knows = Parts { knows: true, margin: true, ..Parts::default() };
        let (_, single) = run(&mut Tune::of(60, false, fresh, knows), &file("pair-not"), ms, |_| None, both);
        assert!(single.sets.is_empty() && !single.reached && single.known.why == Some(Cause::Both), "{single:?}");
        let (steps, found) = run(&mut Tune::of(60, false, fresh, Parts { reach: true, ..knows }), &file("pair"), ms, |_| None, both);
        assert!(found.reached, "{found:?}");
        let set = |key: &str| found.sets.iter().find(|(of, _)| of == key).map(|(_, value)| value.as_str());
        assert_eq!((set("crowd_density"), set("upscaler_mode"), set("draw_distance")), (Some("65%"), Some("quality"), None));
        // The player reads both of them before the round, and only a round that is a pair has both.
        let pairs = steps.iter().filter(|step| matches!(step, Step::Tell(told) if ["crowd_density", "upscaler_mode"].iter().all(|key| told.tries.iter().any(|(of, _)| of == key)))).count();
        assert_eq!(pairs, 1);
    }

    #[test]
    fn a_pair_that_gave_nothing_is_not_measured_twice() {
        // Nothing helps at all: each single step once, then one pair, and that is the end, though there is room for another round.
        let both = |_: f32| Signs { card_ms: Some(14.0), ..Signs::default() };
        let only = |key: &str| fresh(key).filter(|_| matches!(key, "crowd_density" | "traffic_density" | "upscaler_mode"));
        let (steps, found) = run(&mut Tune::of(60, false, only, Parts::with(true, false)), &file("pair-once"), |_, _| 18.0, |_| None, both);
        assert!(found.sets.is_empty() && !found.reached, "{found:?}");
        assert_eq!(measures(&steps), 3 + 2 + 1);
    }

    #[test]
    fn a_slow_pc_gets_fewer_tries_and_not_a_longer_run() {
        // The goal is never reached and every step helps. On time there are all the tries; with the time gone none begins.
        let ms = |sets: &Sets, probe: bool| if probe { 14.0 } else { 30.0 / (1.0 + 0.05 * sets.iter().filter(|(_, value)| value != "default").count() as f32) };
        let busy = |each: f32| Signs { card_ms: Some(each * 0.9), ..Signs::default() };
        let (steps, _) = run(&mut Tune::of(240, false, fresh, Parts::with(true, false)), &file("on-time"), ms, |_| None, busy);
        let all = measures(&steps);
        let mut late = Tune::of(240, false, fresh, Parts::with(true, false));
        late.lasts(std::time::Duration::from_secs(600));
        let (steps, found) = run(&mut late, &file("late"), ms, |_| None, busy);
        assert!(all > 4 && measures(&steps) == 3 && found.tried == 0, "{all} {found:?}");
    }
}
