//! Copies between a depth texture and its twin that wait until the lists are
//! submitted, when it is known whether anyone needs them.
//!
//! The console lets compute programs write a depth texture; here they write its
//! twin ([`crate::resource::Twin`]), with a copy into the twin at the title's
//! barrier into unordered access and one back at its barrier out. Two of the
//! title's habits make such copies for nothing:
//!
//! - **The lamps' shadow maps** (`XIAOHU_DEPTH_COPY_LISTS`, on top of
//!   `XIAOHU_DEPTH_COPY_DIRECT`). The still maps are copied into the depth
//!   textures themselves in one list, and three of the four leave unordered
//!   access in lists of their own. The first list cannot know that nobody
//!   names the twin before then, so it gives the twin the contents at its
//!   close, and the other list copies them back.
//! - **The depth scaled up to the output's size** (`XIAOHU_DEPTH_UPSCALE_LAZY`).
//!   The title takes it to the layout of depth targets and gives it up at the
//!   end of the frame; no draw was seen to bind it.
//!
//! Lists are recorded side by side, so nothing here goes by the order of the
//! recording. A list only notes what it did ([`Note`]); at its submission, in
//! the title's order, [`step`] sets the notes against what the lists before it
//! left open ([`Open`]), and a copy that is needed after all goes into the
//! list's prelude, ahead of all its commands. Such a copy gives what the copy
//! at the barrier gave: between the two, no command of the list names either
//! texture.
//!
//! Not with a compute queue of its own type (`crate::queues`): that one copies
//! no depth textures.

use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use crate::resource::{HostTexture, Twin};

/// A switch that a run can also throw while it goes (`crate::frameplan`).
pub(crate) struct Live {
    set: OnceLock<bool>,
    /// 0: as set; 1: off; 2: on.
    asked: AtomicU8,
}

impl Live {
    pub(crate) const fn new() -> Live {
        Live { set: OnceLock::new(), asked: AtomicU8::new(0) }
    }

    /// Reads the switch and its alias, once.
    pub(crate) fn init(&self, name: &str, alias: &str, label: &str) {
        crate::perf_flags::env_bool_default_off_with_alias(&self.set, name, alias, label);
    }

    #[cfg_attr(not(any(test, feature = "diagnostics")), allow(dead_code))]
    pub(crate) fn ask(&self, on: bool) {
        self.asked.store(1 + u8::from(on), Relaxed);
    }

    /// As the switch says again, whatever was asked since.
    pub(crate) fn as_set(&self) {
        self.asked.store(0, Relaxed);
    }

    /// Off before [`Live::init`].
    #[inline]
    pub(crate) fn on(&self) -> bool {
        match self.asked.load(Relaxed) {
            0 => self.set.get() == Some(&true),
            asked => asked == 2,
        }
    }
}

pub(crate) static LISTS: Live = Live::new();
pub(crate) static UPSCALE: Live = Live::new();
/// `XIAOHU_TWIN_ONE_PLANE` ([`planes_out`]).
static ONE_PLANE: Live = Live::new();

/// Once, when the host device is made.
pub(crate) fn init() {
    LISTS.init(
        "XIAOHU_DEPTH_COPY_LISTS",
        "VICTORY_DEPTH_COPY_LISTS",
        "lamp shadow maps copied card to card: no copies of their twins from one list to the next",
    );
    UPSCALE.init(
        "XIAOHU_DEPTH_UPSCALE_LAZY",
        "VICTORY_DEPTH_UPSCALE_LAZY",
        "the depth scaled up to the output's size copied out of its twin only if something reads it",
    );
    ONE_PLANE.init(
        "XIAOHU_TWIN_ONE_PLANE",
        "VICTORY_TWIN_ONE_PLANE",
        "depth textures with a stencil plane: only the plane programs wrote is copied, and none that is as it was",
    );
}

/// The planes of a depth texture with a stencil plane, each of which has a
/// twin of its own.
pub(crate) const STENCIL: u8 = 1;
pub(crate) const DEPTH: u8 = 2;
pub(crate) const BOTH: u8 = STENCIL | DEPTH;

/// Whether a list keeps count of the planes ([`planes_out`]). The title
/// writes both planes of its material masks with one program, reads them, then
/// writes the stencil plane alone with another (`bad01f53f53248e5`): the copy
/// into the twin before that one gives it what it has, and the drawing of the
/// depth plane behind it draws what is there.
#[inline]
pub(crate) fn one_plane() -> bool {
    ONE_PLANE.on()
}

/// The planes to give back to a depth texture that leaves unordered access.
/// `watched`: its list took it in, whole, and noted in `given` each plane whose
/// twin it gave a program since. None noted: a program nobody saw, or none.
pub(crate) fn planes_out(watched: bool, given: u8) -> u8 {
    match given & BOTH {
        one @ (STENCIL | DEPTH) if watched => one,
        _ => BOTH,
    }
}

/// Since the start: copies into a twin, stencil planes copied and depth planes
/// drawn that were left out.
static PLANES_SAVED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

pub(crate) fn plane_saved(which: usize) {
    let n = PLANES_SAVED[which].fetch_add(1, Relaxed);
    if matches!(n, 0 | 2_000 | 20_000) {
        let [into_twins, stencil, depth] = [0, 1, 2].map(|i| PLANES_SAVED[i].load(Relaxed));
        tracing::info!(
            into_twins,
            stencil,
            depth,
            "depth textures with a stencil plane: copies left out, so far (XIAOHU_TWIN_ONE_PLANE)"
        );
    }
}

/// `XIAOHU_AT` (`crate::frameplan`): switches whose picture is the same, thrown
/// while the game runs. `depth_copy`: 0 off, 1 `XIAOHU_DEPTH_COPY_DIRECT`, 2 with
/// `XIAOHU_DEPTH_COPY_LISTS`; `depth_upscale`, `sharpen_direct`, `twin_planes` and
/// `split_made`: 0, 1; `copies`: all of them but the last at once, 0 or 1; `nothing`
/// (0, 1) does nothing, to show the noise of a run. False for anything else.
#[cfg_attr(not(any(test, feature = "diagnostics")), allow(dead_code))]
pub(crate) fn ask_live(what: &str, value: &str) -> bool {
    let Ok(value) = value.parse::<u8>() else { return false };
    match (what, value) {
        ("depth_copy", 0..=2) => {
            crate::host::ask_depth_copy(value != 0);
            LISTS.ask(value == 2);
        }
        ("depth_upscale", 0..=1) => UPSCALE.ask(value == 1),
        ("sharpen_direct", 0..=1) => crate::sharpen::DIRECT.ask(value == 1),
        ("split_made", 0..=1) => crate::indirect::SPLIT_AS_MADE.ask(value == 1),
        // Switches nothing: what it seems to do is the noise of the run.
        ("nothing", 0..=1) => {}
        ("twin_planes", 0..=1) => ONE_PLANE.ask(value == 1),
        ("copies", 0..=1) => {
            crate::host::ask_depth_copy(value == 1);
            for switch in [&LISTS, &UPSCALE, &crate::sharpen::DIRECT, &ONE_PLANE] {
                switch.ask(value == 1);
            }
        }
        _ => return false,
    }
    true
}

/// `XIAOHU_TWIN_ONE_PLANE` decides again (`crate::live_words`).
pub(crate) fn one_plane_as_set() {
    ONE_PLANE.as_set();
}

/// Copies left out so far by the lamps' maps from list to list, by the upscaled
/// depth and by single planes (`crate::live_words::did`).
pub(crate) fn left_out() -> u64 {
    DONE[0].load(Relaxed) + DONE[4].load(Relaxed) + PLANES_SAVED.iter().map(|n| n.load(Relaxed)).sum::<u64>()
}

fn queues_allow() -> bool {
    static ALLOW: OnceLock<bool> = OnceLock::new();
    *ALLOW.get_or_init(|| !crate::queues::native_compute_queue() && !crate::queues::compute_typed())
}

/// Whether a list may leave a lamp map's twin to the lists after it.
#[inline]
pub(crate) fn lists() -> bool {
    LISTS.on() && crate::host::depth_copy_direct() && queues_allow()
}

#[inline]
pub(crate) fn upscale() -> bool {
    UPSCALE.on() && queues_allow()
}

/// `CS_DepthUpscale`, whose output the title takes to the layout of depth
/// targets.
#[inline]
pub(crate) fn is_depth_upscale(hash: &str) -> bool {
    hash == "53bf43a0abccda0e"
}

/// The last textures [`is_depth_upscale`] wrote, by their serial (0: none).
static UPSCALED: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static UPSCALED_NEXT: AtomicUsize = AtomicUsize::new(0);
/// How many of its next dispatches have their copy made at the barrier, as
/// something read the last one that waited.
static AT_ONCE: AtomicU32 = AtomicU32::new(0);
const WAIT: u32 = 256;

/// A dispatch of [`is_depth_upscale`] into the texture `serial`.
pub(crate) fn note_upscaled(serial: u64) {
    let _ = AT_ONCE.fetch_update(Relaxed, Relaxed, |n| n.checked_sub(1));
    if !is_upscaled(serial) {
        UPSCALED[UPSCALED_NEXT.fetch_add(1, Relaxed) % UPSCALED.len()].store(serial, Relaxed);
    }
}

#[inline]
pub(crate) fn is_upscaled(serial: u64) -> bool {
    UPSCALED.iter().any(|s| s.load(Relaxed) == serial)
}

/// Whether the copy of an upscaled depth may wait.
pub(crate) fn may_owe(serial: u64) -> bool {
    upscale() && AT_ONCE.load(Relaxed) == 0 && is_upscaled(serial)
}

/// What a list did with a depth texture and its twin that the lists after it,
/// or its own prelude, have to know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Note {
    /// At its close the twin lacks what the texture, still in unordered
    /// access, holds.
    Behind,
    /// Its first command on either is the title's barrier out of unordered
    /// access, recorded without the copy out of the twin.
    LeftFirst,
    /// At its close the texture, now a depth target, lacks what the twin holds.
    Owed,
    /// Its first command on either is a barrier that gives the contents up.
    GivenUp,
    /// Held for a copy in the list's prelude, nothing more.
    Held,
}

pub(crate) struct Noted {
    pub(crate) what: Note,
    pub(crate) depth: Arc<HostTexture>,
    pub(crate) twin: Option<Arc<Twin>>,
}

/// What the lists submitted so far left open: [`Note::Behind`], [`Note::Owed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Open {
    Behind,
    Owed,
}

/// What a list about to run does first with a texture that is open, or that it
/// has a note of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum First {
    /// Names neither the texture nor the twin.
    Nothing,
    LeftFirst,
    GivenUp,
    /// Names the twin.
    Twin,
    /// Names the texture alone.
    Depth,
}

/// Whether a barrier with these layouts gives up what the texture holds.
/// Out of the undefined layout nothing is kept, asked to be discarded or not,
/// and the memory may have been another texture's since.
pub(crate) fn gives_up(layout: [u32; 2]) -> bool {
    layout.contains(&crate::barriers::LAYOUT_UNDEFINED)
}

/// [`First`] of a list with no note of the texture. `depth`: whether the list
/// named it first by a barrier out of the undefined layout, `None` where it does
/// not name it; `twin`: whether it names the twin.
pub(crate) fn first_use(depth: Option<bool>, twin: bool) -> First {
    match (depth, twin) {
        (Some(true), _) => First::GivenUp,
        (_, true) => First::Twin,
        (Some(false), false) => First::Depth,
        (None, false) => First::Nothing,
    }
}

/// The layout the lists before left the texture in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stands {
    /// The common one: the title's unordered access.
    Unordered,
    /// The one of depth targets.
    Target,
    Other,
}

/// Which of the two a copy ahead of the list fills.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fill {
    Twin,
    Depth,
    /// The texture, while it is a depth target.
    Target,
}

/// The copy the list needs ahead of it, and whether the texture stays open.
pub(crate) fn step(open: Option<Open>, first: First, stands: Stands) -> (Option<Fill>, bool) {
    match (open, first) {
        // Not left open: the twin has what programs wrote, as at the barrier.
        (None, First::LeftFirst) => ((stands == Stands::Unordered).then_some(Fill::Depth), false),
        (None, _) => (None, false),
        (Some(_), First::Nothing) => (None, true),
        // The texture has it all.
        (Some(Open::Behind), First::LeftFirst) => (None, false),
        // (In another layout the title gave the contents up on the way.)
        (Some(Open::Behind), First::Twin) => ((stands == Stands::Unordered).then_some(Fill::Twin), false),
        (Some(Open::Behind), First::Depth) => (None, stands == Stands::Unordered),
        (Some(_), First::GivenUp) => (None, false),
        (Some(Open::Owed), _) => ((stands == Stands::Target).then_some(Fill::Target), false),
    }
}

struct Left {
    open: Open,
    serial: u64,
    depth: Weak<HostTexture>,
    twin: Weak<Twin>,
}

static LEFT: Mutex<Vec<Left>> = Mutex::new(Vec::new());
static LEFT_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Whether a list with `notes` notes has anything to settle.
#[inline]
pub(crate) fn any(notes: u8) -> bool {
    notes != 0 || LEFT_COUNT.load(Relaxed) != 0
}

/// Since the start: shadow maps whose two copies were saved, copies made after
/// all (into twins, into textures, into depth targets), and upscaled depths
/// given up unread.
static DONE: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// An upscaled depth had to be copied after all: the next ones are at once.
pub(crate) fn owed_was_read() {
    AT_ONCE.store(WAIT, Relaxed);
    DONE[3].fetch_add(1, Relaxed);
}

/// Nobody read an upscaled depth.
pub(crate) fn owed_given_up() {
    let n = DONE[4].fetch_add(1, Relaxed);
    if matches!(n, 0 | 2_000 | 20_000) {
        tracing::info!(
            given_up_unread = n + 1,
            copied_after_all = DONE[3].load(Relaxed),
            "upscaled depth: not copied out of its twin (XIAOHU_DEPTH_UPSCALE_LAZY)"
        );
    }
}

fn count(open: Option<Open>, first: First, fill: Option<Fill>) {
    match (open, first, fill) {
        (Some(Open::Behind), First::LeftFirst, None) => {
            let n = DONE[0].fetch_add(1, Relaxed);
            if matches!(n, 0 | 2_000 | 20_000) {
                tracing::info!(
                    saved = n + 1,
                    into_twins = DONE[1].load(Relaxed),
                    into_maps = DONE[2].load(Relaxed),
                    "lamp shadow maps: left to the next list without a copy (XIAOHU_DEPTH_COPY_LISTS)"
                );
            }
        }
        (Some(Open::Owed), First::GivenUp, _) => owed_given_up(),
        (_, _, Some(Fill::Twin)) => {
            DONE[1].fetch_add(1, Relaxed);
        }
        (_, _, Some(Fill::Depth)) => {
            DONE[2].fetch_add(1, Relaxed);
        }
        (_, _, Some(Fill::Target)) => owed_was_read(),
        _ => {}
    }
}

/// A copy to record ahead of a list.
pub(crate) struct Ahead {
    pub(crate) fill: Fill,
    pub(crate) depth: Arc<HostTexture>,
    pub(crate) twin: Arc<Twin>,
}

fn stands(depth: &HostTexture) -> Stands {
    match depth.layout_of(0) {
        Some(crate::barriers::LAYOUT_COMMON) => Stands::Unordered,
        Some(crate::barriers::LAYOUT_DEPTH_STENCIL_WRITE) => Stands::Target,
        _ => Stands::Other,
    }
}

/// At the submission of a list, in the title's order and before its layouts
/// are stated: the copies it needs ahead of it, with what it leaves open
/// itself noted for the lists after it. `used`: what [`first_use`] gives.
pub(crate) fn submitted(
    notes: &[Noted],
    used: impl Fn(&Arc<HostTexture>, &Arc<Twin>) -> First,
) -> Vec<Ahead> {
    let mut ahead = Vec::new();
    let first_of = |depth: &Arc<HostTexture>, twin: &Arc<Twin>| {
        for n in notes.iter().filter(|n| Arc::ptr_eq(&n.depth, depth)) {
            match n.what {
                Note::LeftFirst => return First::LeftFirst,
                Note::GivenUp => return First::GivenUp,
                _ => {}
            }
        }
        used(depth, twin)
    };
    let mut settle = |open: Option<Open>, depth: Arc<HostTexture>, twin: Arc<Twin>| {
        let first = first_of(&depth, &twin);
        let (fill, stays) = step(open, first, stands(&depth));
        count(open, first, fill);
        if let Some(fill) = fill {
            ahead.push(Ahead { fill, depth, twin });
        }
        stays
    };
    let mut left = LEFT.lock().unwrap_or_else(|e| e.into_inner());
    // Those left first that no list before left open.
    for n in notes.iter().filter(|n| n.what == Note::LeftFirst) {
        if let Some(twin) = &n.twin
            && !left.iter().any(|l| l.serial == n.depth.serial)
        {
            settle(None, n.depth.clone(), twin.clone());
        }
    }
    // (A texture or a twin let go is asked for by nobody.)
    left.retain(|l| {
        let (Some(depth), Some(twin)) = (l.depth.upgrade(), l.twin.upgrade()) else { return false };
        settle(Some(l.open), depth, twin)
    });
    for n in notes {
        let open = match n.what {
            Note::Behind => Open::Behind,
            Note::Owed => Open::Owed,
            _ => continue,
        };
        let Some(twin) = &n.twin else { continue };
        let serial = n.depth.serial;
        left.retain(|l| l.serial != serial);
        left.push(Left { open, serial, depth: Arc::downgrade(&n.depth), twin: Arc::downgrade(twin) });
    }
    LEFT_COUNT.store(left.len(), Relaxed);
    ahead
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_states_the_layout_the_texture_is_in() {
        for open in [None, Some(Open::Behind), Some(Open::Owed)] {
            for first in [First::Nothing, First::LeftFirst, First::GivenUp, First::Twin, First::Depth] {
                for stands in [Stands::Unordered, Stands::Target, Stands::Other] {
                    match step(open, first, stands).0 {
                        Some(Fill::Twin | Fill::Depth) => assert_eq!(stands, Stands::Unordered),
                        Some(Fill::Target) => assert_eq!(stands, Stands::Target),
                        None => {}
                    }
                }
            }
        }
    }

    #[test]
    fn a_shadow_map_goes_from_list_to_list_without_a_copy() {
        // The list that copied left it behind; lists between do not name it.
        assert_eq!(step(Some(Open::Behind), First::Nothing, Stands::Unordered), (None, true));
        assert_eq!(step(Some(Open::Behind), First::LeftFirst, Stands::Unordered), (None, false));
    }

    #[test]
    fn a_copy_someone_needs_is_made() {
        // A program of a later list names the twin.
        assert_eq!(step(Some(Open::Behind), First::Twin, Stands::Unordered), (Some(Fill::Twin), false));
        // The program ran in place of the copy: the twin has the contents.
        assert_eq!(step(None, First::LeftFirst, Stands::Unordered), (Some(Fill::Depth), false));
        // A draw or a barrier names the upscaled depth.
        assert_eq!(step(Some(Open::Owed), First::Depth, Stands::Target), (Some(Fill::Target), false));
        assert_eq!(step(Some(Open::Owed), First::Twin, Stands::Target), (Some(Fill::Target), false));
    }

    #[test]
    fn an_upscaled_depth_given_up_is_never_copied() {
        assert_eq!(step(Some(Open::Owed), First::Nothing, Stands::Target), (None, true));
        assert_eq!(step(Some(Open::Owed), First::GivenUp, Stands::Target), (None, false));
    }

    /// The memory may be another texture's by then: no copy, whatever the list
    /// does with the twin behind the barrier, and whether it has a note or not.
    #[test]
    fn a_texture_taken_out_of_the_undefined_layout_is_never_copied_into() {
        use crate::barriers::{LAYOUT_COMMON, LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_UNDEFINED};
        assert!(gives_up([LAYOUT_UNDEFINED, LAYOUT_COMMON]) && gives_up([LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_UNDEFINED]));
        assert!(!gives_up([LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_COMMON]));
        for twin in [false, true] {
            assert_eq!(first_use(Some(true), twin), First::GivenUp);
            for open in [Open::Behind, Open::Owed] {
                for stands in [Stands::Unordered, Stands::Target, Stands::Other] {
                    assert_eq!(step(Some(open), first_use(Some(true), twin), stands), (None, false));
                }
            }
        }
        assert_eq!(first_use(Some(false), true), First::Twin);
        assert_eq!(first_use(None, true), First::Twin);
        assert_eq!(first_use(Some(false), false), First::Depth);
        assert_eq!(first_use(None, false), First::Nothing);
    }

    #[test]
    fn only_known_live_values_are_taken() {
        for (what, value) in [
            ("depth_copy", "3"),
            ("depth_upscale", "2"),
            ("sharpen_direct", "on"),
            ("light", "1"),
            ("twin_planes", "2"),
            ("copies", "2"),
            ("split_made", "2"),
        ] {
            assert!(!ask_live(what, value), "{what}={value}");
        }
    }

    #[test]
    fn a_plane_is_left_out_only_where_the_list_saw_the_other_given_alone() {
        assert_eq!(planes_out(true, STENCIL), STENCIL);
        assert_eq!(planes_out(true, DEPTH), DEPTH);
        for (watched, given) in [(true, 0), (true, BOTH), (false, 0), (false, STENCIL), (false, DEPTH), (false, BOTH)] {
            assert_eq!(planes_out(watched, given), BOTH, "{watched} {given}");
        }
    }

    #[test]
    fn an_upscaled_depth_that_was_read_is_copied_at_once_for_a_while() {
        UPSCALE.ask(true);
        note_upscaled(77);
        assert!(is_upscaled(77) && !is_upscaled(78));
        assert_eq!(AT_ONCE.load(Relaxed), 0);
        owed_was_read();
        for _ in 0..WAIT {
            assert_ne!(AT_ONCE.load(Relaxed), 0);
            note_upscaled(77);
        }
        assert_eq!(AT_ONCE.load(Relaxed), 0);
        UPSCALE.ask(false);
        assert!(!may_owe(77));
    }

    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Op {
        /// The title's barrier into unordered access.
        Enter,
        /// The copy card to card.
        Straight(u32),
        /// A program that writes the whole, by the twin.
        Program(u32),
        ReadTwin,
        /// The barrier out of unordered access.
        Leave,
        ReadDepth,
    }

    /// What the reads of `lists`, submitted in this order, see.
    fn seen(lists: &[Vec<Op>]) -> Vec<u32> {
        use Op::*;
        let (mut depth, mut twin) = (100, 0);
        let (mut open, mut stands) = (None, Stands::Other);
        let mut seen = Vec::new();
        for list in lists {
            // What `HostList` knows of the list when it is recorded.
            let left_first = list[0] == Leave;
            let (mut behind, mut twin_named) = (false, false);
            for (i, op) in list.iter().enumerate() {
                match op {
                    Enter | Straight(_) => behind = true,
                    Program(_) | ReadTwin => (behind, twin_named) = (false, true),
                    Leave => twin_named |= !std::mem::take(&mut behind) && i != 0,
                    ReadDepth => {}
                }
            }
            let first = if left_first {
                First::LeftFirst
            } else if twin_named {
                First::Twin
            } else {
                First::Depth
            };
            let (fill, stays) = step(open, first, stands);
            match fill {
                Some(Fill::Twin) => twin = depth,
                Some(Fill::Depth) => depth = twin,
                Some(Fill::Target) => panic!("no upscaled depth here"),
                None => {}
            }
            if !stays {
                open = None;
            }
            // The list runs.
            let mut behind = false;
            for (i, op) in list.iter().enumerate() {
                match op {
                    Enter => (behind, stands) = (true, Stands::Unordered),
                    Straight(v) => (depth, behind) = (*v, true),
                    Program(v) => (twin, behind) = (*v, false),
                    ReadTwin => {
                        if std::mem::take(&mut behind) {
                            twin = depth;
                        }
                        seen.push(twin);
                    }
                    Leave => {
                        if !std::mem::take(&mut behind) && i != 0 {
                            depth = twin;
                        }
                        stands = Stands::Target;
                    }
                    ReadDepth => seen.push(depth),
                }
            }
            if behind {
                open = Some(Open::Behind);
            }
        }
        seen
    }

    /// The title's commands on one map, cut into lists in every way: each
    /// read sees what it would on the console, which has one texture.
    #[test]
    fn every_read_sees_what_the_console_gives() {
        use Op::*;
        let titles: [&[Op]; 6] = [
            &[Enter, Straight(1), Leave, ReadDepth],
            &[Enter, Program(2), Leave, ReadDepth],
            &[Enter, Straight(3), ReadTwin, Leave, ReadDepth],
            &[Enter, Straight(4), Program(5), ReadTwin, Leave, ReadDepth],
            &[Enter, Program(6), Straight(7), Leave, ReadDepth],
            &[Enter, ReadTwin, Leave, ReadDepth, Enter, Straight(8), Leave, ReadDepth],
        ];
        for ops in titles {
            let mut wanted = Vec::new();
            let mut one = 100;
            for op in ops {
                match op {
                    Straight(v) | Program(v) => one = *v,
                    ReadTwin | ReadDepth => wanted.push(one),
                    Enter | Leave => {}
                }
            }
            for cuts in 0..1u32 << (ops.len() - 1) {
                let mut lists = vec![Vec::new()];
                for (i, op) in ops.iter().enumerate() {
                    if i > 0 && cuts >> (i - 1) & 1 != 0 {
                        lists.push(Vec::new());
                    }
                    lists.last_mut().unwrap().push(*op);
                }
                assert_eq!(seen(&lists), wanted, "{lists:?}");
            }
        }
    }
}
