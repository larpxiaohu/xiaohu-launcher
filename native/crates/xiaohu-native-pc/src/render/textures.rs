//! The textures the game draws into and computes, as ordinary textures of the card (`docs/PC_RENDER.md`, "Textures").
//!
//! A texture object of the title that is a target, a depth texture or one shaders write gets a texture of its own here, made from the
//! title's description when something is first done with it: it is bound as a target, copied into, or a barrier of the engine's says that
//! shaders write it next ([`Textures::of`]). The engine makes all it might ever need while it starts, 4 GB at 2560x1440, and works in half of
//! that; until then the views of it show nothing (`views.rs`). Between lists every one of them lies in the layout COMMON: shaders read it and copies take it
//! there without a barrier, on any queue (`barriers.rs` moves it out and home within a list).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{
    AtomicBool, AtomicU8, AtomicU32, AtomicU64,
    Ordering::{AcqRel, Acquire, Relaxed, Release, SeqCst},
};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{HSTRING, Interface};

use super::decode::{self, Part, family, members, pc_format, typeless};
use super::fast::Map;
use super::layouts::Near;
use super::mirror_ahead::{self, MirrorAhead, MirrorKey};
use super::resources::{self, Name, What};
use super::slow::{self, On};
use super::{sizes, stale};
use super::space::{Space, Wants};
use crate::d3d::err;
use crate::engine::parts::{CLEAR_VALUES, ROWS_ASKED, TEX_SHARDS};

pub(crate) const TARGET: u32 = 1;
pub(crate) const DEPTH: u32 = 2;
pub(crate) const UNORDERED: u32 = 4;
/// `D3D12_RESOURCE_FLAGS` the PC knows of the title's.
const PC_FLAGS: u32 = 0xf;
/// Frames after which no list uses a texture that was let go.
const FRAMES: u64 = 6;
/// Of so many MiB made or given up in one frame the log hears.
const MANY: u64 = 64;
/// When so many bytes wait for their frames to pass, they go before the engine makes others ([`Textures::make_room`]).
const WAITING: u64 = 256 << 20;
/// With less than this free the card is short ([`super::card::short`] says the same), and dead ones give their memory back ([`frees_dead`]).
const ENOUGH: u64 = 768 << 20;
/// Where the budgets of what is streamed follow the room on the card ([`crate::system::budgets_follow`]): with less than this before it is near its limit
/// the dead go. The budgets grow no more with less than 128 MiB there, and are cut below nought: so the dead go before that costs detail of textures.
const BEFORE_DETAIL: i64 = 192 << 20;
/// So many of them go at once at the most, and so much once this has come together; then these frames nothing more goes. (All slots there are have to be looked
/// through for their views each time.)
const DEAD_AT_ONCE: usize = 16;
const DEAD_BYTES: u64 = 64 << 20;
const DEAD_EVERY: u64 = 10;
/// Depth formats and the typeless ones shaders read them through.
const DEPTH_FORMATS: [(u32, u32); 4] = [(20, 19), (40, 39), (45, 44), (55, 53)];
/// Formats shaders cannot write, and the ones they write them through.
const SRGB: [(u32, u32); 3] = [(29, 28), (91, 87), (93, 88)];
/// Formats the title writes as whole numbers and reads as another family (written, read).
const CASTS: [(u32, u32); 1] = [(42, 67)];
/// Formats some cards do not both render to and let shaders write, and what stands in.
const STAND_INS: [(u32, u32); 3] = [(86, 28), (115, 28), (67, 10)];

/// How often something was done with one whose place another had taken already: what was written then is lost.
static LATE: AtomicU64 = AtomicU64::new(0);

/// The value a texture of ours (its format, the others it shows as, its flags) is made for being cleared to, out of what the engine says of its own: the
/// format is one the texture is drawn into by. `None`: it is no target, or what is said does not go with it.
///
/// It is a hint and no promise: a clear to another value is right too, and slower. With it a driver can write the value down beside the texture
/// instead of into it.
fn cleared(format: u32, casts: &[u32], flags: u32, said: [u32; 5]) -> Option<D3D12_CLEAR_VALUE> {
    let [asked, numbers @ ..] = said;
    if flags & DEPTH != 0 {
        let typed = DEPTH_FORMATS.iter().find(|&&(_, typeless)| typeless == format).map_or(format, |&(typed, _)| typed);
        let depth = f32::from_bits(numbers[0]);
        let value = D3D12_DEPTH_STENCIL_VALUE { Depth: depth, Stencil: numbers[1] as u8 };
        return (!typeless(typed) && (0.0..=1.0).contains(&depth))
            .then_some(D3D12_CLEAR_VALUE { Format: DXGI_FORMAT(typed as i32), Anonymous: D3D12_CLEAR_VALUE_0 { DepthStencil: value } });
    }
    let colour = numbers.map(f32::from_bits);
    if flags & TARGET == 0 || !colour.iter().all(|c| c.is_finite()) {
        return None;
    }
    // (Nought: as the texture itself. Where another format stands in for it, that one.)
    let asked = match pc_format(asked) {
        0 => format,
        f if STAND_INS.contains(&(f, format)) => format,
        f => f,
    };
    let shows = asked == format || casts.contains(&asked) || typeless(format) && family(asked) == format;
    (shows && !typeless(asked)).then_some(D3D12_CLEAR_VALUE { Format: DXGI_FORMAT(asked as i32), Anonymous: D3D12_CLEAR_VALUE_0 { Color: colour } })
}

/// The title's description of a texture, read out of `D3D12_RESOURCE_DESC`'s words.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Shape {
    pub(crate) dimension: u32,
    pub(crate) width: u64,
    pub(crate) height: u32,
    /// Slices, or a volume's depth.
    pub(crate) depth: u32,
    pub(crate) mips: u32,
    pub(crate) format: u32,
    pub(crate) samples: u32,
    pub(crate) flags: u32,
}

impl Shape {
    pub(crate) fn of(words: &[u32; 14]) -> Shape {
        Shape {
            dimension: words[0],
            width: u64::from(words[4]) | u64::from(words[5]) << 32,
            height: words[6],
            depth: words[7] & 0xffff,
            mips: words[7] >> 16,
            format: words[8],
            samples: words[9].max(1),
            flags: words[12] & PC_FLAGS,
        }
    }
    pub(crate) fn volume(&self) -> bool {
        self.dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D.0 as u32
    }
    /// Slices a barrier or a view counts (a volume is one).
    pub(crate) fn slices(&self) -> u32 {
        if self.volume() { 1 } else { self.depth.max(1) }
    }
    /// The game draws or computes into it.
    pub(crate) fn drawn(&self) -> bool {
        self.flags & (TARGET | DEPTH | UNORDERED) != 0
    }
}

/// Where the title's processor reads a texture that the card writes: in the title's memory, row by row, as in a buffer of the card's. (On the
/// console it is the texture itself that lies there. What a frame wrote goes there at its end, `Recorder::rows_in_place`: the title looks a frame
/// or more later.) It can read there only if it knows where that is, which its object can tell ([`InPlace::wanted`], `asked.rs`).
pub(crate) struct InPlace {
    pub(crate) rows: Rows,
    /// The title's object.
    name: Name,
    /// So many copies were made.
    copies: AtomicU32,
    /// What was written last was left out: by a list for this queue ([`GRAPHICS`], [`COMPUTE`]; 0: it was not).
    owed: AtomicU8,
    /// [`InPlace::NOT_YET`], [`InPlace::SHOWN`] or [`InPlace::GIVEN_UP`].
    stage: AtomicU8,
    /// Frames' ends at which the card still had memory of its own there.
    waited: AtomicU8,
    /// The log has it that this one was left out.
    said: AtomicBool,
    /// The copies and the asks there were at the ledger's last line ([`super::asked::ledger`]).
    lined: [AtomicU32; 2],
}

/// Queues, for [`InPlace::owed`] (bitmask so a graphics copy never wipes a concurrent compute `left_out`).
pub(super) const GRAPHICS: u8 = 1;
pub(super) const COMPUTE: u8 = 2;
/// So many copies of a texture are made before it counts whether anybody has asked where it lies. (Whoever has it made and drawn into, and looks after some
/// frames, finds what he would without all this.)
const UNASKED: u32 = 64;
/// Textures of this many bytes or fewer (such as 1x1 exposure or counter targets) always go back: they cost next to nothing and avoid a stale first ask.
const TINY_IN_PLACE: u64 = 4096;

/// `XIAOHU_NATIVE_PC_ROWS_NET=<frames>` (2 to 600; off): what is left out because nobody has the address ([`ROWS_ASKED`]) is brought all the same once in so
/// many frames. Should somebody have a way to the memory that nobody knows of, what he finds there is that old at the most, and not for ever.
/// (What lists of a compute queue leave out does not come round: that queue is off by itself.)
const NET: &str = "XIAOHU_NATIVE_PC_ROWS_NET";

/// How many frames that is; 0: nothing is brought.
fn net() -> u64 {
    static EVERY: OnceLock<u64> = OnceLock::new();
    *EVERY.get_or_init(|| {
        let every = net_of(std::env::var(NET).ok().as_deref());
        if every != 0 {
            tracing::info!("PC renderer: rows nobody has the address of come once in {every} frames ({NET})");
        }
        every
    })
}

fn net_of(said: Option<&str>) -> u64 {
    said.and_then(|v| v.trim().parse().ok()).filter(|n| (2..=600).contains(n)).unwrap_or(0)
}

/// Rows of a texture in the title's memory.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Rows {
    pub(crate) address: u64,
    pub(crate) bytes: u64,
    pub(crate) footprint: D3D12_SUBRESOURCE_FOOTPRINT,
}

impl InPlace {
    const NOT_YET: u8 = 0;
    const SHOWN: u8 = 1;
    const GIVEN_UP: u8 = 2;
    /// So many frames' ends it waits for memory of the card's to go. (What nobody holds any more goes after six frames, see `space.rs`.)
    const WAITS: u8 = 60;

    /// Whether what the card writes is to be there for the title's processor.
    pub(super) fn wanted(&self) -> bool {
        self.rows.bytes <= TINY_IN_PLACE || self.copies.load(Relaxed) < UNASKED || !ROWS_ASKED.works() || self.name.somebody_has()
    }

    /// The rows are on their way to the title's memory on `queue`.
    pub(super) fn copied(&self, queue: u8) {
        self.copies.fetch_add(1, Relaxed);
        self.owed.fetch_and(!queue, SeqCst);
    }

    /// The card has memory of its own there: whether that may go soon, and the rows are to be brought there at a later frame's end.
    pub(crate) fn waits(&self) -> bool {
        self.waited.fetch_update(AcqRel, Acquire, |n| (n < Self::WAITS).then_some(n + 1)).is_ok()
    }

    /// The title's memory there is shown to the card from now on, for as long as the engine has the texture. `Ok(false)`: not now, because the card
    /// has memory of its own there yet.
    pub(crate) fn show(&self, space: &Space) -> Result<bool, String> {
        if self.stage.load(Acquire) == Self::SHOWN {
            return Ok(true);
        }
        let shown = space.show(self.rows.address, self.rows.bytes, Wants::Buffer)?;
        if shown && self.stage.compare_exchange(Self::NOT_YET, Self::SHOWN, AcqRel, Acquire).is_err() {
            // (Another list was first, or it was given up meanwhile.)
            space.no_longer(self.rows.address, self.rows.bytes);
        }
        Ok(shown)
    }

    pub(crate) fn given_up(&self) -> bool {
        self.stage.load(Acquire) == Self::GIVEN_UP
    }

    /// The engine gave the texture up. Whether the memory was shown for it.
    fn give_up(&self) -> bool {
        self.stage.swap(Self::GIVEN_UP, AcqRel) == Self::SHOWN
    }
}

/// A texture of ours.
pub(crate) struct Tex {
    pub(crate) resource: ID3D12Resource,
    /// Told apart for good (an object's address is used again).
    pub(crate) id: u32,
    /// The title's description it was made from.
    pub(crate) title: Shape,
    /// The card's format, and those it may be viewed in besides.
    pub(crate) format: u32,
    pub(crate) casts: Vec<u32>,
    /// True when `XIAOHU_NATIVE_PC_NARROW_CASTS=1` omitted cross-class castable formats (`UINT`, `SNORM`, `SINT`, `FLOAT`<->`UNORM`).
    pub(crate) narrowed: bool,
    /// Its flags on the card.
    pub(crate) flags: u32,
    pub(crate) planes: u32,
    /// Whether it has the direct queue's own layouts.
    pub(crate) near: Near,
    /// The card has no depth texture that shaders write. They write these of the same texels, one for each plane, which lie at home as well;
    /// the copies there and back are made where the engine says who comes next (`layouts.rs`).
    /// They are made with it, or where the engine first says that shaders write it ([`Textures::twin`]). Set and none: it has none, or they were refused.
    twins: OnceLock<[Option<ID3D12Resource>; 2]>,
    /// The slots that waited for them show them.
    twins_shown: AtomicBool,
    /// The frame in which the card had no memory for them; 0: that never was so.
    twins_refused: AtomicU64,
    /// Memory of the card behind the texture itself, and behind those.
    pub(crate) bytes: u64,
    beside: AtomicU64,
    /// Shared placed-resource heap slot when created via `XIAOHU_NATIVE_TARGET_ALIASING=1`.
    pub(crate) alias_slot: Option<Arc<super::alias::Slot>>,
    /// Whether an actual GPU write (draw/clear/copy/UAV dispatch) has touched this texture since birth.
    really_written: AtomicBool,
    /// Number of recorded write activations (for `XIAOHU_NATIVE_TEXTURE_CENSUS=1`).
    writes: AtomicU32,
    /// Frame when this texture was born.
    born_frame: u32,
    pub(crate) in_place: Option<InPlace>,
    /// How the title lays it out in its memory (`D3D12_TEXTURE_LAYOUT`, its own numbers and all).
    pub(crate) laid: u32,
    pub(super) used: stale::Used,
    /// It gave its memory back as a dead one ([`Textures::dead_go`]): nobody finds it any more, and no slot is to show it.
    dead: AtomicBool,
    /// It was made in the place of such a one: it has to lie idle for much longer to be taken for one.
    came_back: AtomicBool,
    /// It lies in the PC's own memory ([`Textures::moves`]).
    pub(crate) lies_beside: bool,
    /// How often it came back from there.
    back: u32,
    /// Another one has its place.
    left: AtomicBool,
    /// More than one object aliases this texture ([`Textures::share`]).
    shared: AtomicBool,
    /// The engine let it go: it stays alive for [`FRAMES`] more for lists begun before,
    /// but no newly recorded list may bind it ([`Tex::still`]).
    let_go: AtomicBool,
    /// A list for a compute queue has handed it to its twins or back ([`Tex::handed_here_alone`]).
    handed_beside: AtomicBool,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Tex {}
// SAFETY: as above.
unsafe impl Sync for Tex {}

/// Whether what shaders write of a depth texture is made only when they do ([`LATE_BY_ITSELF`]; `XIAOHU_NATIVE_LATE_TWINS=1` and `=0`). Most depth textures they
/// may write they never write. With no memory left just then nothing is written until there is some ([`Textures::twin`]), and the depth texture stays in a
/// layout it may have (`layouts.rs`, `Tracker::state`).
pub(super) fn twins_wait() -> bool {
    static WAIT: OnceLock<bool> = OnceLock::new();
    *WAIT.get_or_init(|| match std::env::var_os(LATE_TWINS) {
        Some(_) => xiaohu_native_core::switch::on(LATE_TWINS),
        None => LATE_BY_ITSELF,
    })
}

/// (Together with the smaller buffers for rays 240 MiB less of a full card, 29 Dec 2026: two runs each, and never without memory for one.)
const LATE_BY_ITSELF: bool = true;

const LATE_TWINS: &str = "XIAOHU_NATIVE_LATE_TWINS";

/// Switch for narrowing `UNORM` and `FLOAT` render-target castable formats (`engine/parts.rs`, `SAVINGS`).
pub(crate) const NARROW_CASTS: &str = "XIAOHU_NATIVE_PC_NARROW_CASTS";

fn narrow_casts_wanted(said: Option<&str>, by_itself: impl FnOnce() -> bool) -> bool {
    match said.map(str::trim).filter(|s| !s.is_empty()) {
        Some(word) => matches!(word.to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes"),
        None => by_itself(),
    }
}

/// `XIAOHU_NATIVE_PC_NARROW_CASTS=1` (off by default, counts from the start): for `UNORM` and `FLOAT` render targets, omits `UINT`, `SNORM`,
/// `SINT`, and cross-class (`FLOAT`<->`UNORM`) formats from `CreateCommittedResource3`'s `pCastableFormats`, keeping only sRGB/linear twins
/// (`R8G8B8A8`, `B8G8R8A8`, `B8G8R8X8`) so hardware delta colour compression can stay enabled. If an omitted cast is ever requested at runtime,
/// the texture is widened with full casts (or falls back safely without device removal) and logged once.
pub(super) fn narrow_casts() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    #[cfg(test)]
    if tests::NARROW_CASTS.get() {
        return true;
    }
    *ON.get_or_init(|| {
        let on = narrow_casts_wanted(std::env::var(NARROW_CASTS).ok().as_deref(), || {
            crate::engine::parts::saving_asked(NARROW_CASTS)
        });
        if on {
            tracing::info!("PC renderer: UNORM and FLOAT render targets omit integer and cross-class castable formats ({NARROW_CASTS}=0: off)");
        }
        on
    })
}

/// Whether `format` is a `UNORM` (incl. `_SRGB`) or `FLOAT` colour format whose cross-class casts (`UINT`, `SNORM`, `SINT`, `FLOAT`<->`UNORM`)
/// can be dropped to keep render-target compression enabled.
fn is_unorm_or_float(format: u32) -> bool {
    matches!(format, 2 | 6 | 10 | 11 | 16 | 24 | 26 | 28 | 29 | 34 | 35 | 41 | 49 | 54 | 56 | 61 | 87 | 88 | 91 | 93)
}

/// The linear/sRGB twin of `format`, if any.
fn srgb_twin(format: u32) -> Option<u32> {
    SRGB.iter().find_map(|&(srgb, plain)| if format == srgb { Some(plain) } else if format == plain { Some(srgb) } else { None })
}

/// `XIAOHU_NATIVE_FREE_OLD_TARGETS=0`: what nobody writes any more only counts least, and keeps its memory.
fn frees_the_old() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::system::ram::on("XIAOHU_NATIVE_FREE_OLD_TARGETS"))
}

/// After old targets were put behind, those touched meanwhile get their rank back in any case, also where the thread that draws had cleared the mark
/// before the rank was taken from them. `XIAOHU_NATIVE_STALE_RESCUE=0`: only where the mark still stands.
fn rescues_demoted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::system::ram::on("XIAOHU_NATIVE_STALE_RESCUE"))
}

/// Which textures that nobody writes any more give their memory back when the card is short, though views show them still.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dead {
    None,
    /// Those another was written over in the engine's memory ([`stale::written_over`]): on the console nothing of them is left.
    WrittenOver,
    /// Those of which no page is left ([`stale::buried`]), and nothing else.
    Buried,
    /// Whatever [`stale::over_with`] says. A picture of the frame's size may still be read by somebody who has not written it (and a whole set of them comes back
    /// at once, some hundred MiB in one frame): this is for measuring, and not for players.
    All,
}

const FREE_DEAD: &str = "XIAOHU_NATIVE_FREE_DEAD_TARGETS";
const PROACTIVE_DEAD: &str = "XIAOHU_NATIVE_FREE_DEAD_PROACTIVE";
const LAZY_UAV: &str = "XIAOHU_NATIVE_LAZY_UAV_BIRTH";
const CENSUS: &str = "XIAOHU_NATIVE_TEXTURE_CENSUS";
/// Cadence and idle-frame threshold for proactive dead target reclamation (`XIAOHU_NATIVE_FREE_DEAD_PROACTIVE=1`).
const PROACTIVE_EVERY: u32 = 150;
const PROACTIVE_AFTER: u32 = 300;
/// Idle frames before an allocated-but-never-written target is reclaimed (`XIAOHU_NATIVE_LAZY_UAV_BIRTH=1`).
const UNWRITTEN_AFTER: u32 = 120;

/// `XIAOHU_NATIVE_TEXTURE_CENSUS=1` (off by default): logs the 40 largest live drawn textures (size, mips, format,
/// MiB, flags, write status, last written frame, and console pool status) in each periodic status block.
pub(crate) fn census_on() -> bool {
    #[cfg(test)]
    if tests::CENSUS_ON.get() {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on(CENSUS);
        if on {
            tracing::info!("PC renderer: top-40 drawn texture census is on ({CENSUS}=1)");
        }
        on
    })
}

/// `XIAOHU_NATIVE_FREE_DEAD_PROACTIVE=1` (off by default): proactively reclaims render targets proven overwritten in
/// the engine's memory or console pool pages every 150 frames after 300 idle frames, without waiting for VRAM to run
/// short (< 768 MiB free) or 3,600 idle frames. Preserves pause-menu protection and 4x remake backoff.
pub(crate) fn proactive_dead() -> bool {
    #[cfg(test)]
    if tests::PROACTIVE_ON.get() {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on(PROACTIVE_DEAD);
        if on {
            tracing::info!("PC renderer: proactive dead target reclamation is on (every {PROACTIVE_EVERY} frames after {PROACTIVE_AFTER} idle; {PROACTIVE_DEAD}=1)");
        }
        on
    })
}

/// `XIAOHU_NATIVE_LAZY_UAV_BIRTH=1` (off by default): reclaims targets that were created on a barrier touch but never
/// actually drawn, cleared, copied, or dispatched to after 120 idle frames; recreated seamlessly on demand if ever used.
pub(crate) fn lazy_uav_birth() -> bool {
    #[cfg(test)]
    if tests::LAZY_UAV_ON.get() {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on(LAZY_UAV);
        if on {
            tracing::info!("PC renderer: reclamation of never-written targets is on (after {UNWRITTEN_AFTER} idle frames; {LAZY_UAV}=1)");
        }
        on
    })
}

/// `XIAOHU_NATIVE_DEAD_WHOLE=1` (off by itself): only what was written over in every byte counts as written over ([`stale::written_over_whole`]), and after the
/// first dead one that somebody reads ([`Textures::read_late`]) none goes any more in this run. It costs memory of a full card, and no picture.
fn dead_whole() -> bool {
    #[cfg(test)]
    if tests::WHOLE_ON.get() {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_DEAD_WHOLE");
        if on {
            tracing::info!("PC renderer: only targets of which nothing is left give their memory back, and none any more once one is read after that (XIAOHU_NATIVE_DEAD_WHOLE=1)");
        }
        on
    })
}

fn dead_of(said: Option<&str>) -> Option<Dead> {
    said.is_some_and(|s| s.trim().eq_ignore_ascii_case("all")).then_some(Dead::All)
}

/// `XIAOHU_NATIVE_FREE_DEAD_TARGETS=1` (off by itself until a run has shown it), or `all`.
fn frees_dead() -> Dead {
    static WHICH: OnceLock<Dead> = OnceLock::new();
    let base = *WHICH.get_or_init(|| {
        let said = std::env::var(FREE_DEAD).ok();
        let which = dead_of(said.as_deref()).unwrap_or_else(|| match super::limit::in_set(FREE_DEAD) {
            true => Dead::WrittenOver,
            false if by_pages() => Dead::Buried,
            false => Dead::None,
        });
        if which != Dead::None {
            let pages = if by_pages() { format!("; those none of whose pages is left after {} ({BY_PAGES}: {:?})", buried_after(), pages_mode()) } else { String::new() };
            tracing::info!("PC renderer: dead targets give their memory back when the card is short: {which:?}, after {} idle frames{pages}", dead_after());
        }
        which
    });
    if base == Dead::None && proactive_dead() { Dead::WrittenOver } else { base }
}

const BY_PAGES: &str = "XIAOHU_NATIVE_DEAD_BY_PAGES";

/// `XIAOHU_NATIVE_DEAD_BY_PAGES=1` (off by itself until a run has shown it): the pages of the engine's pool say who else is dead, beside what
/// `XIAOHU_NATIVE_FREE_DEAD_TARGETS` says, or alone. `=always`: the dead ones go on a card with room as well. `=watch`: none of these goes. The log says which
/// would, and whether anybody reads one after that ([`Textures::read_late`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pages {
    Off,
    Watch,
    Short,
    Always,
}

fn pages_mode() -> Pages {
    static MODE: OnceLock<Pages> = OnceLock::new();
    let base = *MODE.get_or_init(|| {
        let word = pages_of_word(std::env::var(BY_PAGES).ok().as_deref());
        word.unwrap_or_else(|| if super::limit::in_set(BY_PAGES) { Pages::Short } else { Pages::Off })
    });
    if base == Pages::Off && proactive_dead() && std::env::var_os(BY_PAGES).is_none() { Pages::Always } else { base }
}

/// The two words that are more than on or off.
fn pages_of_word(said: Option<&str>) -> Option<Pages> {
    let said = said?.trim();
    [("watch", Pages::Watch), ("always", Pages::Always)].into_iter().find(|(word, _)| said.eq_ignore_ascii_case(word)).map(|(_, mode)| mode)
}

pub(super) fn by_pages() -> bool {
    pages_mode() != Pages::Off
}

fn always() -> bool {
    pages_mode() == Pages::Always || proactive_dead()
}

fn watches() -> bool {
    pages_mode() == Pages::Watch
}

/// For so many frames nobody wrote one none of whose pages is left. (Nothing can be read out of it any more: this is only so that nothing comes and goes all the time.)
fn buried_after() -> u32 {
    const LEAST: u32 = 600;
    if proactive_dead() && std::env::var_os("XIAOHU_NATIVE_FREE_DEAD_FRAMES").is_none() {
        return PROACTIVE_AFTER;
    }
    if dead_after() == stale::OLD { LEAST } else { dead_after() }
}

/// Whether any may go. (Tests let them go themselves.)
#[inline]
pub(super) fn dead_may_go() -> bool {
    cfg!(test) || frees_dead() != Dead::None || proactive_dead() || lazy_uav_birth()
}

/// For so many frames nobody wrote it: `XIAOHU_NATIVE_FREE_DEAD_FRAMES`, or as many as [`stale`] waits.
fn dead_after() -> u32 {
    static AFTER: OnceLock<Option<u32>> = OnceLock::new();
    let said = *AFTER.get_or_init(|| {
        std::env::var("XIAOHU_NATIVE_FREE_DEAD_FRAMES").ok().and_then(|s| s.trim().parse::<u32>().ok()).map(|n| n.clamp(120, 1_000_000))
    });
    match said {
        Some(n) => n,
        None if proactive_dead() => PROACTIVE_AFTER,
        None => stale::OLD,
    }
}

/// Whether memory is wanted back: `memory` is what we have of the card's and may have, `strayed` what Windows moved out of it, `going` what is on its way back
/// already.
fn wants_dead(memory: Option<[u64; 2]>, strayed: u64, going: u64, short: bool, low: bool) -> bool {
    match memory {
        _ if low => true,
        Some([used, room]) => room.saturating_add(going) < used.saturating_add(strayed).saturating_add(ENOUGH),
        None => short,
    }
}

/// Whether dead ones are to go before textures lose detail. `left`: what the card has until it is near its limit ([`super::card_memory_left`]); nothing where
/// no budget hangs on it. `going`: as in [`wants_dead`].
///
/// (That limit is a tenth of the card, more than [`ENOUGH`] from 7,680 MiB on. A card of 10 GB would cut its textures first, and as that keeps the room free,
/// the dead would never go.)
fn before_detail(left: Option<i64>, going: u64) -> bool {
    left.is_some_and(|left| left.saturating_add(i64::try_from(going).unwrap_or(i64::MAX)) < BEFORE_DETAIL)
}

/// What shaders write in place of each plane of a depth texture, and the memory of the card's behind that.
type Twins = ([Option<ID3D12Resource>; 2], u64);

/// The plain numbers shaders write in place of plane `plane` of a depth texture made in the typeless `format`.
fn twin_format(format: u32, plane: u32) -> u32 {
    match (format, plane) {
        (53, _) => 56,
        (19, 1) => 62,
        _ => 41,
    }
}

impl Tex {
    /// Upgrades a remembered texture for a list being recorded now. Returns `None` if dropped
    /// or already retired by the engine (so a new list cannot outlive the 6-frame retirement window).
    pub(super) fn still(of: &Weak<Tex>) -> Option<Arc<Tex>> {
        of.upgrade().filter(|t| !t.let_go.load(Relaxed))
    }

    /// Something is written into it or copied out of it from here on ([`stale`]).
    #[inline]
    pub(super) fn touch(&self) {
        if self.used.again() {
            if self.left.load(Relaxed) {
                LATE.fetch_add(1, Relaxed);
            }
            stale::count(&self.memory(), false);
            stale::used_again(self.all_bytes());
        }
    }

    /// Its memory goes back ([`Textures::dead_go`]): a slot that is to show it has to look again.
    pub(super) fn is_dead(&self) -> bool {
        self.dead.load(Acquire)
    }

    /// Nobody wrote it for so long that it may be a dead one.
    #[cfg(test)]
    fn idle(&self, now: u32) -> bool {
        self.idle_for(now, dead_after())
    }

    /// Nobody wrote it for `after` frames, or, if it came back once, for four times as many.
    fn idle_for(&self, now: u32, after: u32) -> bool {
        let after = if self.came_back.load(Relaxed) { after.saturating_mul(4) } else { after };
        now.saturating_sub(self.used.last()) >= after
    }

    /// All that has memory of its own.
    pub(super) fn memory(&self) -> Vec<&ID3D12Resource> {
        std::iter::once(&self.resource).chain(self.twins().into_iter().flatten()).collect()
    }

    /// What shaders write in place of each of its planes, as far as that is there.
    pub(crate) fn twins(&self) -> [Option<&ID3D12Resource>; 2] {
        self.twins.get().map_or([None, None], |all| all.each_ref().map(Option::as_ref))
    }

    /// A list for a compute queue hands it to its twins or back.
    pub(super) fn handed_on_another_queue(&self) {
        self.handed_beside.store(true, Relaxed);
    }

    /// No list for a compute queue ever did that: what the lists of the graphics queue leave on both sides stays as it is between them (`layouts.rs`, `Twin`).
    pub(super) fn handed_here_alone(&self) -> bool {
        !self.handed_beside.load(Relaxed)
    }

    /// Shaders may write it, and what they write is not made yet.
    pub(crate) fn lacks_twins(&self) -> bool {
        self.twins.get().is_none()
    }

    /// All of the card's memory it has.
    pub(super) fn all_bytes(&self) -> u64 {
        self.bytes + self.beside.load(Relaxed)
    }

    /// Physical bytes contributed by this texture, counting each shared aliasing heap at most once.
    pub(super) fn unique_bytes(&self, seen_heaps: &mut HashSet<usize>) -> u64 {
        let main = match &self.alias_slot {
            Some(slot) if seen_heaps.insert(Arc::as_ptr(slot) as usize) => slot.heap_bytes,
            Some(_) => 0,
            None => self.bytes,
        };
        main + self.beside.load(Relaxed)
    }

    /// Records that a real GPU write (RT/DS bind, clear, copy destination, or UAV dispatch transition) targeted this texture.
    #[inline]
    pub(crate) fn mark_written(&self) {
        if !self.really_written.load(Relaxed) {
            self.really_written.store(true, Relaxed);
        }
        self.writes.fetch_add(1, Relaxed);
    }

    /// How often that was so: once for each list that writes it, and again whenever it became readable in between.
    #[inline]
    pub(super) fn times_written(&self) -> u32 {
        self.writes.load(Relaxed)
    }

    /// Whether a real GPU write has targeted this texture since birth.
    #[inline]
    pub(crate) fn was_written(&self) -> bool {
        self.really_written.load(Relaxed)
    }

    pub(crate) fn depth(&self) -> bool {
        self.flags & DEPTH != 0
    }

    /// The value it was made for being cleared to, by what the engine said of `object` when it made that: a colour's four numbers as bits, or of a
    /// depth texture the depth's bits and the stencil. `None`: for none. For [`super::clear_census`] alone. (It asks again what was asked when the
    /// texture was made. One that came back from beside the card was made for no value and is not told apart here; no player's log has one.)
    pub(crate) fn made_for(&self, object: usize) -> Option<[u32; 4]> {
        let said = resources::cleared_to(object).filter(|_| CLEAR_VALUES.on())?;
        let value = cleared(self.format, &self.casts, self.flags, said)?;
        if self.depth() {
            // SAFETY: `cleared` wrote depth and stencil for a depth texture.
            let value = unsafe { value.Anonymous.DepthStencil };
            return Some([value.Depth.to_bits(), value.Stencil.into(), 0, 0]);
        }
        // SAFETY: and a colour for any other.
        let colour = unsafe { value.Anonymous.Color };
        Some(colour.map(f32::to_bits))
    }

    /// Shaders may write it.
    pub(crate) fn written(&self) -> bool {
        self.flags & UNORDERED != 0 || self.twins()[0].is_some()
    }

    /// The texture a view for shaders is of, whose plane is `plane`.
    pub(crate) fn viewed(&self, unordered: bool, plane: u32) -> &ID3D12Resource {
        self.twins().get(plane as usize).copied().flatten().filter(|_| unordered).unwrap_or(&self.resource)
    }

    /// Whether it is what the title's description asks for. (The number of levels may be given as "all".)
    pub(crate) fn fits(&self, shape: &Shape) -> bool {
        Shape { mips: shape.mips, ..self.title } == *shape
    }

    /// The format a view asks for, as the card can show it of this texture; `None`: it cannot.
    pub(super) fn view_format(&self, asked: u32, unordered: bool, plane: u32) -> Option<u32> {
        let mut f = pc_format(asked);
        if unordered && self.twins()[0].is_some() {
            // (Its depth format, or none: the plain numbers. 16-bit depth beside a stencil is 32-bit here, the same number.)
            let plain = twin_format(self.format, plane);
            let own = f == 0 || f == self.format || matches!(f, 20..=22 | 40 | 55) || (self.format, plane, f) == (19, 0, 56);
            let f = if own { plain } else { f };
            return (family(f) == family(plain)).then_some(f);
        }
        if self.depth() {
            // Each plane is read in the one colour format it has.
            return Some(match (self.format, plane) {
                (19, 1) => 22,
                (44, 1) => 47,
                (19, _) if f == 22 => 22,
                (44, _) if f == 47 => 47,
                (19, _) => 21,
                (44, _) => 46,
                (39, _) => 41,
                (53, _) => 56,
                _ => return None,
            });
        }
        if f == 0 {
            f = self.format;
        }
        if unordered && let Some(&(_, plain)) = SRGB.iter().find(|&&(s, _)| s == f) {
            f = plain;
        }
        if f == self.format && !typeless(f) || self.casts.contains(&f) {
            return Some(f);
        }
        if STAND_INS.iter().any(|&(of, by)| of == f && by == self.format) {
            return Some(self.format);
        }
        // A typeless texture shows as any of its family.
        (typeless(self.format) && family(f) == self.format && f != self.format).then_some(f)
    }

    /// Whether `asked` failed only because `XIAOHU_NATIVE_PC_NARROW_CASTS=1` omitted an in-family cast format that full casts would allow.
    pub(crate) fn missing_cast(&self, asked: u32, unordered: bool) -> bool {
        if !self.narrowed || self.depth() || typeless(self.format) {
            return false;
        }
        let mut f = pc_format(asked);
        if f == 0 {
            f = self.format;
        }
        if unordered && let Some(&(_, plain)) = SRGB.iter().find(|&&(s, _)| s == f) {
            f = plain;
        }
        if f == self.format || self.casts.contains(&f) || STAND_INS.iter().any(|&(of, by)| of == f && by == self.format) {
            return false;
        }
        members(self.format).any(|m| m == f)
    }

    /// Whether a view of this dimension can be of it (`D3D12_SRV_DIMENSION`; those for shaders' writes and for targets have the same numbers). One
    /// that cannot takes the card down.
    fn shows_as(&self, dimension: u32) -> bool {
        let t = &self.title;
        let flat = |samples: bool| t.dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D.0 as u32 && (t.samples > 1) == samples;
        match dimension {
            2 | 3 => t.dimension == D3D12_RESOURCE_DIMENSION_TEXTURE1D.0 as u32,
            4 | 5 => flat(false),
            6 | 7 => flat(true),
            8 => t.volume(),
            9 | 10 => flat(false) && t.depth >= 6 && t.width == u64::from(t.height),
            _ => false,
        }
    }

    /// The whole texture as a shader view's words, for a view with none of its own.
    pub(crate) fn whole(&self, unordered: bool) -> [u32; 10] {
        let array = self.title.slices() > 1;
        let kind = match (self.title.dimension, array, self.title.samples > 1) {
            (2, false, _) => 2,
            (2, true, _) => 3,
            (4, _, _) => 8,
            (_, false, false) => 4,
            (_, true, false) => 5,
            (_, false, true) => 6,
            (_, true, true) => 7,
        };
        let mut w = [0u32; 10];
        w[1] = kind;
        if unordered {
            match kind {
                8 => w[4] = u32::MAX,
                3 | 5 => w[4] = self.title.slices(),
                7 => w[3] = self.title.slices(),
                _ => {}
            }
        } else {
            w[2] = D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING;
            match kind {
                7 => w[5] = self.title.slices(),
                6 => {}
                3 | 5 => (w[5], w[7]) = (u32::MAX, self.title.slices()),
                _ => w[5] = u32::MAX,
            }
        }
        w
    }

    /// A shader (`unordered`: unordered access) view's words as the card takes them, and the part of the texture they name.
    pub(crate) fn view(&self, words: Option<&[u32; 10]>, unordered: bool) -> Option<([u32; 10], Part)> {
        if unordered && !self.written() {
            return None;
        }
        let mut w = words.copied().unwrap_or_else(|| self.whole(unordered));
        if !self.shows_as(w[1]) {
            return None;
        }
        let depth = if self.title.volume() { self.title.depth } else { self.title.slices() };
        let mut part = decode::part(&w, unordered, self.title.mips, depth, self.title.volume())?;
        if part.plane >= self.planes {
            return None;
        }
        // (The plane follows the format: a stencil view that names plane 0 is of plane 1.)
        let bytes = matches!(pc_format(w[0]), 60..=62);
        if self.planes == 2 && bytes {
            part.plane = 1;
        }
        w[0] = self.view_format(w[0], unordered, part.plane)?;
        if !self.depth() {
            return Some((w, part));
        }
        if unordered {
            // (What shaders write has one plane.)
            match w[1] {
                4 => w[3] = 0,
                5 => w[5] = 0,
                _ => {}
            }
        } else if matches!(w[0], 22 | 47) {
            part.plane = 1;
            match w[1] {
                4 => w[6] = 1,
                5 => w[8] = 1,
                _ => {}
            }
            if bytes {
                // The card shows a stencil in green, a view of plain bytes has it in red.
                let of = |n: u32| [1, 4, 4, 5, 4, 5, 6, 7][(w[2] >> (3 * n) & 7) as usize] << (3 * n);
                w[2] = w[2] & !0xfff | of(0) | of(1) | of(2) | of(3);
            }
        }
        Some((w, part))
    }

    /// The words of a target view (`depth`: a depth view) and the part they name.
    pub(crate) fn target_view(&self, words: Option<&[u32; 6]>, depth: bool) -> Option<([u32; 6], Part)> {
        if self.flags & if depth { DEPTH } else { TARGET } == 0 {
            return None;
        }
        let slices = self.title.slices();
        let multi = self.title.samples > 1;
        let mut w = words.copied().unwrap_or_else(|| {
            let mut w = [0u32; 6];
            if depth {
                w[1] = match (slices > 1, multi) {
                    (false, false) => 3,
                    (true, false) => 4,
                    (false, true) => 5,
                    (true, true) => 6,
                };
                match w[1] {
                    4 => w[5] = slices,
                    6 => w[4] = slices,
                    _ => {}
                }
            } else {
                w[1] = match (self.title.volume(), slices > 1, multi) {
                    (true, _, _) => 8,
                    (_, false, false) => 4,
                    (_, true, false) => 5,
                    (_, false, true) => 6,
                    (_, true, true) => 7,
                };
                match w[1] {
                    5 | 8 => w[4] = if w[1] == 8 { u32::MAX } else { slices },
                    7 => w[3] = slices,
                    _ => {}
                }
            }
            w
        });
        // (The dimensions of depth views are one behind.)
        if !self.shows_as(w[1] + u32::from(depth)) {
            return None;
        }
        let part = |mip: u32, first: u32, count: u32| -> Option<Part> {
            let count = if count == u32::MAX { slices.checked_sub(first)? } else { count };
            (mip < self.title.mips.max(1) && count > 0 && first < slices && count <= slices - first)
                .then_some(Part { first_mip: mip, mips: 1, first_slice: first, slices: count, plane: 0 })
        };
        let part = if depth {
            // (Word 2: the flags.)
            match w[1] {
                1 | 3 => part(w[3], 0, 1),
                2 | 4 => part(w[3], w[4], w[5]),
                5 => part(0, 0, 1),
                6 => part(0, w[3], w[4]),
                _ => None,
            }
        } else {
            match w[1] {
                2 | 4 | 8 => part(w[2], 0, 1),
                3 | 5 => part(w[2], w[3], w[4]),
                6 => part(0, 0, 1),
                7 => part(0, w[2], w[3]),
                _ => None,
            }
        }?;
        w[0] = if depth {
            DEPTH_FORMATS.iter().find(|&&(_, typeless)| typeless == self.format).map(|&(typed, _)| typed).unwrap_or(self.format)
        } else {
            self.view_format(w[0], false, 0)?
        };
        Some((w, part))
    }
}

/// What the card says of formats, asked once.
struct Cards {
    /// Of [`STAND_INS`]: whether the other one is needed.
    stand_in: [bool; 3],
    device: ID3D12Device10,
    /// Which textures get the direct queue's own layouts.
    near: Near,
}

/// A texture that was given up: in which frame, and whether it was to go before that has passed, but somebody had it.
struct Gone {
    frame: u64,
    held: bool,
    /// A dead one ([`Textures::dead_go`]): it waits for every list that was begun before this, too.
    when: Option<Instant>,
    /// All of its bytes when it was given up: what is counted then is taken off again.
    bytes: u64,
    tex: Arc<Tex>,
}

/// How often textures went at a frame's end since the start, how long that took the thread that ends it, and the longest (microseconds).
static WENT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

fn went() -> String {
    let [times, all, longest] = [0, 1, 2].map(|n| WENT[n].load(Relaxed));
    format!("; they went at {times} frames' ends in {:.1} ms, {:.2} the longest", all as f64 / 1000.0, longest as f64 / 1000.0)
}

/// Lets textures go that no list and no view has any more. To give memory back can take the driver a while, and whoever ends a frame is one the next one waits
/// for: with `XIAOHU_NATIVE_PC_RENDER_LET_GO=1` a thread of its own does it. (Off by itself until [`WENT`] has shown that it is worth one. Not where room is
/// made for others, [`Textures::make_room`]: those have to be gone when that is over.)
fn let_go(done: Vec<Gone>) {
    static THREAD: OnceLock<Option<SyncSender<Vec<Gone>>>> = OnceLock::new();
    if done.is_empty() {
        return;
    }
    let began = Instant::now();
    let thread = THREAD.get_or_init(|| {
        if !xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_RENDER_LET_GO") {
            return None;
        }
        let (to, from) = sync_channel::<Vec<Gone>>(64);
        let work = move || from.into_iter().for_each(drop);
        let begun = std::thread::Builder::new().name("pc-let-go".into()).spawn(work);
        begun.inspect_err(|e| tracing::warn!("PC renderer: no thread to let textures go: {e}")).ok().map(|_| to)
    });
    match thread {
        // (What finds no room comes back in the error, and goes here.)
        Some(to) => drop(to.try_send(done)),
        None => drop(done),
    }
    let took = began.elapsed().as_micros() as u64;
    WENT[0].fetch_add(1, Relaxed);
    WENT[1].fetch_add(took, Relaxed);
    WENT[2].fetch_max(took, Relaxed);
}

/// Takes the textures with these numbers out of every view when no list is begun that the card is not through with. An error: it did not come to
/// that, and nothing was done; so many lists were not sent, and so many the card had.
type Room = dyn Fn(&HashSet<u32>) -> Result<(), [usize; 2]> + Send + Sync;

/// One shard of the live-texture map, padded to a 64-byte cache line so concurrent readers on different shards never bounce the same lock line.
#[repr(align(64))]
struct LiveShard<V>(RwLock<Map<usize, V>>);

/// Sharded live-texture map (`XIAOHU_NATIVE_PC_TEX_SHARD=1`: 32 shards; off: 1 shard).
///
/// When `TEX_SHARDS` takes turns in `XIAOHU_NATIVE_PC_PARTS`, `turns` is true and OFF turns acquire `serial` before the shard lock to reproduce
/// single-`RwLock` contention while keeping strict `serial -> shard(low) -> shard(high)` lock order.
struct LiveTable<V = Arc<Tex>> {
    shards: Box<[LiveShard<V>]>,
    turns: bool,
    serial: RwLock<()>,
}

impl<V> LiveTable<V> {
    fn new(sharded: bool, turns: bool) -> Self {
        let count = if sharded { 32 } else { 1 };
        let shards = (0..count).map(|_| LiveShard(RwLock::new(Map::default()))).collect();
        Self { shards, turns, serial: RwLock::new(()) }
    }

    fn for_runtime() -> Self {
        let sharded = TEX_SHARDS.wanted();
        let turns = TEX_SHARDS.turns();
        if sharded {
            TEX_SHARDS.is_there("live texture table locks are sharded across 32 cache-line-padded shards");
        }
        Self::new(sharded, turns)
    }

    #[inline]
    fn shard_index(&self, object: usize) -> usize {
        (object.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 59) & (self.shards.len() - 1)
    }

    #[inline]
    fn with_read<R>(&self, object: usize, f: impl FnOnce(&Map<usize, V>) -> R) -> R {
        let _serial = (self.turns && !TEX_SHARDS.works()).then(|| self.serial.read().unwrap_or_else(|e| e.into_inner()));
        let guard = self.shards[self.shard_index(object)].0.read().unwrap_or_else(|e| e.into_inner());
        f(&guard)
    }

    #[inline]
    fn with_write<R>(&self, object: usize, f: impl FnOnce(&mut Map<usize, V>) -> R) -> R {
        let _serial = (self.turns && !TEX_SHARDS.works()).then(|| self.serial.write().unwrap_or_else(|e| e.into_inner()));
        let mut guard = self.shards[self.shard_index(object)].0.write().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }

    /// Locks the shards of `a` and `b` in ascending shard index order (or one shard when they collide).
    fn with_two_writes<R>(&self, a: usize, b: usize, f: impl FnOnce(&mut Map<usize, V>, Option<&mut Map<usize, V>>) -> R) -> R {
        let _serial = (self.turns && !TEX_SHARDS.works()).then(|| self.serial.write().unwrap_or_else(|e| e.into_inner()));
        let (ia, ib) = (self.shard_index(a), self.shard_index(b));
        if ia == ib {
            let mut guard = self.shards[ia].0.write().unwrap_or_else(|e| e.into_inner());
            f(&mut guard, None)
        } else if ia < ib {
            let mut ga = self.shards[ia].0.write().unwrap_or_else(|e| e.into_inner());
            let mut gb = self.shards[ib].0.write().unwrap_or_else(|e| e.into_inner());
            f(&mut ga, Some(&mut gb))
        } else {
            let mut gb = self.shards[ib].0.write().unwrap_or_else(|e| e.into_inner());
            let mut ga = self.shards[ia].0.write().unwrap_or_else(|e| e.into_inner());
            f(&mut ga, Some(&mut gb))
        }
    }

    /// Visits every shard in turn under a read lock (never holding two shard locks at once).
    fn for_each_shard(&self, mut f: impl FnMut(&Map<usize, V>)) {
        for shard in &self.shards {
            let guard = shard.0.read().unwrap_or_else(|e| e.into_inner());
            f(&guard);
        }
    }
}

/// See the module.
pub(crate) struct Textures {
    cards: Cards,
    by_object: LiveTable,
    /// Objects of textures the card writes, by the address of their memory: the last that was made there.
    targets: RwLock<Map<u64, usize>>,
    /// Objects of textures that are only copied into, by the address of their memory or their handle.
    copied: RwLock<Map<u64, usize>>,
    next: AtomicU32,
    /// Those with a place in the title's memory ([`Tex::in_place`]) that the frame's lists wrote so far.
    wrote: Mutex<Vec<Arc<Tex>>>,
    /// Those somebody asked for after a copy on a compute queue was left out: whether a frame has ended since, and how many copies there were.
    late: Mutex<Vec<(Arc<Tex>, bool, u32)>>,
    /// Those that were left out and come back in their turn ([`NET`]), and the frame in which each was left out first.
    resting: Mutex<Vec<(Arc<Tex>, u64)>>,
    pub(crate) counts: Counts,
    /// Somebody makes what shaders write of a depth texture, and has it shown ([`Self::twin`]).
    twinning: Mutex<()>,
    /// The last few creations that failed, for the report.
    failed: Mutex<Vec<String>>,
    /// Released or made anew: lists in flight may still use them. The bytes of those that are not held, and with how many they do not wait for the
    /// frames.
    gone: Mutex<VecDeque<Gone>>,
    pub(super) waiting: AtomicU64,
    pub(super) enough: AtomicU64,
    room: OnceLock<Box<Room>>,
    /// The frame in which it did not come to that. (Held by whoever makes room.)
    in_vain: Mutex<Option<u64>>,
    frame: AtomicU64,
    /// Is told the objects of textures just made.
    born: OnceLock<Box<dyn Fn(usize) + Send + Sync>>,
    /// Is told the object that took another's texture and its replaced texture id ([`Textures::share`]).
    sharing: OnceLock<Box<dyn Fn(usize, u32) + Send + Sync>>,
    /// Is told the bytes of the title's memory that were shown for a texture ([`InPlace::show`]) when it is given up.
    left: OnceLock<Box<dyn Fn(u64, u64) + Send + Sync>>,
    /// The dead ones that may go, the largest first: object, number, after how many idle frames, and whether it was never written.
    dead: Mutex<VecDeque<(usize, u32, u32, bool)>>,
    /// Placed-heap aliasing pool for non-overlapping render targets (`XIAOHU_NATIVE_TARGET_ALIASING=1`).
    alias: super::alias::AliasPool,
    /// Bytes of those that went and still wait for lists.
    going: AtomicU64,
    /// Held while dead ones are taken out of the books and their views away, and while a new one is entered: so whoever makes one anew and tells its slots
    /// ([`Self::born`]) finds them all.
    leaving: Mutex<()>,
    /// Objects whose texture went as a dead one.
    went_dead: Mutex<HashSet<usize>>,
    /// With `XIAOHU_NATIVE_DEAD_BY_PAGES=watch`: the objects whose texture would go, its number, and when it was last written.
    watched: Mutex<HashMap<usize, (u32, u32)>>,
    /// Some may lie beside the card ([`Self::moves`]).
    lies_beside: AtomicBool,
    /// Committed mirror targets remembered across runs and pre-created when `XIAOHU_NATIVE_PC_MIRROR_TARGETS_AHEAD=1`.
    mirror_ahead: Option<Arc<MirrorAhead>>,
    /// Objects and shapes that requested an omitted cast under `XIAOHU_NATIVE_PC_NARROW_CASTS=1` and must be created with full casts.
    wide_objects: Mutex<HashSet<usize>>,
    wide_shapes: Mutex<HashSet<Shape>>,
    /// `(resource_format, view_format)` pairs already logged when narrowing fell back to full casts.
    widened_logged: Mutex<HashSet<(u32, u32)>>,
    /// Serialises rare runtime [`Self::widen`] calls so concurrent wideners never race or double-enqueue copies.
    widen_lock: Mutex<()>,
    /// Pending `(old, new)` replacements from [`Self::widen`] awaiting GPU texel copy (`Recorder::flush_widened`).
    has_widen_copies: AtomicBool,
    widen_copies: Mutex<Vec<(Arc<Tex>, Arc<Tex>)>>,
    /// Pending `old_id -> new` replacements from [`Self::widen`] awaiting persistent descriptor rebinding (`Views::flush_widened`).
    has_widen_rebinds: AtomicBool,
    widen_rebinds: Mutex<HashMap<u32, Arc<Tex>>>,
}

#[derive(Default)]
pub(crate) struct Counts {
    pub(crate) made: AtomicU64,
    pub(crate) again: AtomicU64,
    pub(crate) failed: AtomicU64,
    pub(crate) released: AtomicU64,
    pub(crate) twins: AtomicU64,
    /// How often there was no memory for them when shaders were to write ([`Textures::twin`]).
    twins_refused: AtomicU64,
    /// Targets and depth textures, and those of them that were made for the value they are cleared to.
    drawn_into: AtomicU64,
    cleared: AtomicU64,
    /// Textures of the files' kind the game copied into.
    pub(crate) taken_over: AtomicU64,
    pub(crate) bytes: AtomicU64,
    /// Textures the title's processor reads in place; copies of rows for it, and their bytes.
    pub(crate) in_place: AtomicU64,
    pub(crate) rows: AtomicU64,
    pub(crate) row_bytes: AtomicU64,
    /// Copies put off to the next frame's end, because the card had memory of its own there.
    pub(crate) rows_later: AtomicU64,
    /// Textures that came back to the card, and that went beside it; the bytes of both.
    moved: [AtomicU64; 2],
    moved_bytes: AtomicU64,
    /// Copies left out because nobody has the address, and their bytes.
    rows_left: AtomicU64,
    left_bytes: AtomicU64,
    /// Bytes given up so far, and those of what was only old.
    given_up: AtomicU64,
    old: AtomicU64,
    /// Dead ones ([`Textures::dead_go`]): how many could go when that was last looked at, and their bytes; how many went, their bytes, at how many times, and the
    /// longest that took; how many were made anew, their bytes, and the longest that took (microseconds).
    dead: [AtomicU64; 9],
    /// Those none of whose pages was left when that was last looked at, and their bytes; how often one was read after that ([`Textures::read_late`]).
    buried: [AtomicU64; 3],
    /// Bytes made and given up until the frame before.
    before: [AtomicU64; 2],
    /// Objects that took another's texture ([`Textures::share`]), and the bytes freed.
    pub(crate) shares: AtomicU64,
    pub(crate) share_bytes: AtomicU64,
    /// Textures widened from narrow casts to full casts at runtime (`XIAOHU_NATIVE_PC_NARROW_CASTS=1`).
    pub(crate) widened: AtomicU64,
    /// Never-written targets reclaimed via `XIAOHU_NATIVE_LAZY_UAV_BIRTH=1`: `[count, bytes]`.
    unwritten_freed: [AtomicU64; 2],
}

impl Textures {
    pub(crate) fn new(device: &ID3D12Device) -> Result<Textures, String> {
        let stand_in = STAND_INS.map(|(f, _)| {
            let mut s = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: DXGI_FORMAT(f as i32), ..Default::default() };
            let both = D3D12_FORMAT_SUPPORT1_RENDER_TARGET.0 | D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW.0;
            // SAFETY: a plain query into our own structure.
            let r = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut s).cast(), size_of_val(&s) as u32) };
            r.is_err() || s.Support1.0 & both != both
        });
        let device10: ID3D12Device10 = device.cast().map_err(err("the device is no ID3D12Device10"))?;
        let alias = super::alias::AliasPool::new(&device10);
        Ok(Textures {
            cards: Cards { stand_in, device: device10, near: Near::No },
            by_object: LiveTable::for_runtime(),
            targets: RwLock::default(),
            copied: RwLock::default(),
            next: AtomicU32::new(1),
            wrote: Mutex::default(),
            late: Mutex::default(),
            resting: Mutex::default(),
            counts: Counts::default(),
            twinning: Mutex::default(),
            failed: Mutex::new(Vec::new()),
            gone: Mutex::new(VecDeque::new()),
            waiting: AtomicU64::new(0),
            enough: AtomicU64::new(WAITING),
            room: OnceLock::new(),
            in_vain: Mutex::default(),
            frame: AtomicU64::new(0),
            born: OnceLock::new(),
            sharing: OnceLock::new(),
            left: OnceLock::new(),
            dead: Mutex::default(),
            alias,
            going: AtomicU64::new(0),
            leaving: Mutex::default(),
            went_dead: Mutex::default(),
            watched: Mutex::default(),
            lies_beside: AtomicBool::new(false),
            mirror_ahead: None,
            wide_objects: Mutex::default(),
            wide_shapes: Mutex::default(),
            widened_logged: Mutex::default(),
            widen_lock: Mutex::default(),
            has_widen_copies: AtomicBool::new(false),
            widen_copies: Mutex::default(),
            has_widen_rebinds: AtomicBool::new(false),
            widen_rebinds: Mutex::default(),
        })
    }

    /// Enables committed mirror-target pre-creation backed by `path` (`XIAOHU_NATIVE_PC_MIRROR_TARGETS_AHEAD=1`).
    pub(super) fn with_mirror_ahead(mut self, path: PathBuf) -> Self {
        self.mirror_ahead = Some(Arc::new(MirrorAhead::open(path)));
        self
    }

    /// Whether saved mirror target specs are waiting to be pre-created once the world is drawn.
    pub(super) fn wants_mirror_ahead(&self) -> bool {
        self.mirror_ahead.as_ref().is_some_and(|ahead| ahead.has_wanted())
    }

    /// Background worker (`pc-mirror-ahead`): waits until the world has settled, verifies which saved mirror target specs
    /// match unborn engine objects, and creates committed resources one by one while the card has comfortable headroom.
    pub(super) fn work_mirror_ahead(&self) {
        let Some(ahead) = &self.mirror_ahead else { return };
        let began = Instant::now();
        while !super::frames::world_drawn() && !ahead.stop_now() && began.elapsed() < std::time::Duration::from_secs(1800) {
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        if ahead.stop_now() || !super::frames::world_drawn() {
            return;
        }
        let target_frame = self.frame.load(Relaxed).saturating_add(mirror_ahead::SETTLE_FRAMES);
        while self.frame.load(Relaxed) < target_frame && !ahead.stop_now() && began.elapsed() < std::time::Duration::from_secs(1800) {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if ahead.stop_now() {
            return;
        }
        let mut born = HashSet::new();
        self.by_object.for_each_shard(|all| born.extend(all.keys().copied()));
        let plan = ahead.plan(|object| born.contains(&object));
        if plan.is_empty() {
            tracing::info!("PC renderer: mirror ahead: no saved target matches an unborn engine target (resolution or preset changed)");
            return;
        }
        let started = Instant::now();
        let (mut made, mut bytes) = (0usize, 0u64);
        for (key, with_twins) in plan {
            if ahead.stop_now() || bytes >= mirror_ahead::MAX_BYTES {
                break;
            }
            if !mirror_ahead::has_room_to_make() {
                tracing::info!(
                    "PC renderer: mirror ahead stopped after {made} targets ({} MiB): card memory headroom below {} MiB",
                    bytes >> 20,
                    mirror_ahead::MAKE_ROOM >> 20
                );
                break;
            }
            match self.make_one_mirror_ahead(key, with_twins) {
                Ok(tex) => {
                    let its = tex.all_bytes();
                    if !ahead.push(key, tex) {
                        break;
                    }
                    made += 1;
                    bytes = bytes.saturating_add(its);
                }
                Err(why) => {
                    tracing::warn!("PC renderer: mirror ahead stopped on {:?}: {why}", key.shape);
                    break;
                }
            }
            std::thread::sleep(mirror_ahead::PACE);
        }
        if made > 0 {
            tracing::info!(
                "PC renderer: made {made} committed mirror targets ahead ({} MiB) in {:.1} s ({})",
                bytes >> 20,
                started.elapsed().as_secs_f64(),
                mirror_ahead::SWITCH
            );
        }
    }

    fn make_one_mirror_ahead(&self, key: MirrorKey, with_twins: bool) -> Result<Tex, String> {
        let tex = self.make_for(key.shape, key.clear)?;
        if with_twins && tex.lacks_twins() {
            self.put_twins(&tex)?;
            tex.twins_shown.store(true, Relaxed);
        }
        Ok(tex)
    }

    /// Who is told the object of each texture that is made, on the thread that needed it. (Once.)
    pub(crate) fn on_birth(&self, tell: Box<dyn Fn(usize) + Send + Sync>) {
        let _ = self.born.set(tell);
    }

    /// Who is told the object and previous texture id when an object aliases another's texture. (Once.)
    pub(crate) fn on_sharing(&self, tell: Box<dyn Fn(usize, u32) + Send + Sync>) {
        let _ = self.sharing.set(tell);
    }

    /// Who is told of memory that was shown for a texture and needs to be no longer. (Once.)
    pub(crate) fn on_leaving(&self, tell: Box<dyn Fn(u64, u64) + Send + Sync>) {
        let _ = self.left.set(tell);
    }

    /// Who makes room before many are made ([`Self::make_room`]). (Once.)
    pub(crate) fn on_want_of_room(&self, make: Box<Room>) {
        let _ = self.room.set(make);
    }

    /// The card's description of a title texture: format, castable formats, flags, and whether casts were narrowed.
    fn plan(&self, t: &Shape, narrow: bool) -> (u32, Vec<u32>, u32, bool) {
        let mut flags = t.flags;
        let mut format = pc_format(t.format);
        if flags & DEPTH != 0 {
            // A PC depth texture is never written by shaders.
            flags &= !UNORDERED;
            if let Some(&(_, typeless)) = DEPTH_FORMATS.iter().find(|&&(typed, _)| typed == format) {
                format = typeless;
            }
            return (format, Vec::new(), flags, false);
        }
        if flags & (TARGET | UNORDERED) != 0
            && let Some(i) = STAND_INS.iter().position(|&(f, _)| f == format)
            && self.cards.stand_in[i]
        {
            format = STAND_INS[i].1;
        }
        // (An sRGB texture shaders write is made in its plain twin: the views say which is meant.)
        if flags & UNORDERED != 0 && let Some(&(_, plain)) = SRGB.iter().find(|&&(s, _)| s == format) {
            format = plain;
        }
        let mut full: Vec<u32> = if typeless(format) { Vec::new() } else { members(format).filter(|&m| m != format).collect() };
        if flags & UNORDERED != 0 {
            full.extend(CASTS.iter().filter(|c| c.0 == format).map(|c| c.1));
        }
        if narrow && flags & TARGET != 0 && !typeless(format) && is_unorm_or_float(format) {
            let slim: Vec<u32> = srgb_twin(format).into_iter().collect();
            let narrowed = slim.len() < full.len();
            return (format, slim, flags, narrowed);
        }
        (format, full, flags, false)
    }

    /// Whether `object`/`shape` should be created with narrowed casts when `XIAOHU_NATIVE_PC_NARROW_CASTS=1`.
    fn wants_narrow(&self, object: Option<usize>, shape: &Shape) -> bool {
        if !narrow_casts() {
            return false;
        }
        if let Some(o) = object
            && self.wide_objects.lock().unwrap_or_else(|e| e.into_inner()).contains(&o)
        {
            return false;
        }
        !self.wide_shapes.lock().unwrap_or_else(|e| e.into_inner()).contains(shape)
    }

    /// Notes that an unborn texture at `object` will be viewed as `asked`, so if that cast would be omitted by `XIAOHU_NATIVE_PC_NARROW_CASTS=1`
    /// it is created with full casts on first birth.
    pub(crate) fn note_cast(&self, object: usize, words: &[u32; 14], asked: u32, unordered: bool) {
        if !narrow_casts() || asked == 0 {
            return;
        }
        let shape = Shape::of(words);
        let (format, casts, _, narrowed) = self.plan(&shape, true);
        if !narrowed {
            return;
        }
        let mut f = pc_format(asked);
        if unordered && let Some(&(_, plain)) = SRGB.iter().find(|&&(s, _)| s == f) {
            f = plain;
        }
        if f != format && !casts.contains(&f) && !STAND_INS.iter().any(|&(of, by)| of == f && by == format) && members(format).any(|m| m == f) {
            self.wide_objects.lock().unwrap_or_else(|e| e.into_inner()).insert(object);
            if self.widened_logged.lock().unwrap_or_else(|e| e.into_inner()).insert((format, f)) {
                tracing::info!(
                    "PC renderer: narrow casts kept full casts on format {format} for unborn view format {f} ({}x{}, XIAOHU_NATIVE_PC_NARROW_CASTS=1)",
                    shape.width,
                    shape.height
                );
            }
        }
    }

    /// Fast-path check for pending widened-texture GPU copies (one Acquire load, false in steady state).
    #[inline]
    pub(crate) fn has_widen_copies(&self) -> bool {
        self.has_widen_copies.load(Acquire)
    }

    /// Drains pending `(old, new)` widened-texture pairs awaiting `CopyResource` + layout handover on a command list.
    pub(crate) fn take_widen_copies(&self) -> Vec<(Arc<Tex>, Arc<Tex>)> {
        if !self.has_widen_copies.load(Acquire) {
            return Vec::new();
        }
        let mut q = self.widen_copies.lock().unwrap_or_else(|e| e.into_inner());
        let out = std::mem::take(&mut *q);
        self.has_widen_copies.store(false, Release);
        out
    }

    /// Fast-path check for pending persistent descriptor rebinds after [`Self::widen`].
    #[inline]
    pub(crate) fn has_widen_rebinds(&self) -> bool {
        self.has_widen_rebinds.load(Acquire)
    }

    /// Drains pending `old_id -> new` replacements for `Views::took_places`.
    pub(crate) fn take_widen_rebinds(&self) -> HashMap<u32, Arc<Tex>> {
        if !self.has_widen_rebinds.load(Acquire) {
            return HashMap::new();
        }
        let mut q = self.widen_rebinds.lock().unwrap_or_else(|e| e.into_inner());
        let out = std::mem::take(&mut *q);
        self.has_widen_rebinds.store(false, Release);
        out
    }

    /// Remakes a narrowed texture at `object` anew with full castable formats when an omitted cast `asked` is requested at runtime,
    /// preserves any `share()` aliases pointing to `old.id`, and enqueues both a GPU texel copy (`old -> new`) and persistent
    /// descriptor rebinding (`Views::flush_widened`) before `old` is retired. Logs once per `(format, asked)` pair and never removes
    /// the device: returns `None` on allocation failure so the caller falls back safely.
    pub(crate) fn widen(&self, object: usize, old: &Arc<Tex>, asked: u32) -> Option<Arc<Tex>> {
        let _one = self.widen_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.wide_objects.lock().unwrap_or_else(|e| e.into_inner()).insert(object);
        self.wide_shapes.lock().unwrap_or_else(|e| e.into_inner()).insert(old.title);
        let f = pc_format(asked);
        if self.widened_logged.lock().unwrap_or_else(|e| e.into_inner()).insert((old.format, f)) {
            tracing::warn!(
                "PC renderer: narrow casts widened format {} for view format {f} on {}x{} (XIAOHU_NATIVE_PC_NARROW_CASTS=1)",
                old.format,
                old.title.width,
                old.title.height
            );
        }
        if let Some(now) = self.get(object)
            && !now.narrowed
            && now.fits(&old.title)
        {
            return Some(now);
        }
        let clear = resources::cleared_to(object).filter(|_| CLEAR_VALUES.on());
        let mut made = match self.make_there_with_casts(old.title, clear, old.lies_beside, false, None) {
            Ok(t) => t,
            Err(why) => {
                self.could_not(why);
                return None;
            }
        };
        made.laid = old.laid;
        if old.was_written() {
            made.mark_written();
        }
        let new = Arc::new(made);
        let chosen = self.by_object.with_write(object, |all| match all.get(&object) {
            Some(cur) if cur.id == old.id => Ok((new.clone(), all.insert(object, new.clone()))),
            Some(cur) if !cur.narrowed && cur.fits(&old.title) => Err(cur.clone()),
            _ => Ok((new.clone(), all.insert(object, new.clone()))),
        });
        match chosen {
            Ok((tex, prev)) => {
                if old.shared.load(Relaxed) {
                    let mut aliases = Vec::new();
                    self.by_object.for_each_shard(|all| {
                        for (&other, cur) in all.iter() {
                            if other != object && cur.id == old.id {
                                aliases.push(other);
                            }
                        }
                    });
                    if !aliases.is_empty() {
                        let mut wide_objs = self.wide_objects.lock().unwrap_or_else(|e| e.into_inner());
                        for &other in &aliases {
                            wide_objs.insert(other);
                        }
                        drop(wide_objs);
                        let mut moved_alias = false;
                        for other in aliases {
                            moved_alias |= self.by_object.with_write(other, |all| match all.get_mut(&other) {
                                Some(cur) if cur.id == old.id => {
                                    *cur = tex.clone();
                                    true
                                }
                                _ => false,
                            });
                        }
                        if moved_alias {
                            tex.shared.store(true, Relaxed);
                        }
                    }
                }
                old.left.store(true, Relaxed);
                {
                    let mut copies = self.widen_copies.lock().unwrap_or_else(|e| e.into_inner());
                    copies.push((old.clone(), tex.clone()));
                    self.has_widen_copies.store(true, Release);
                }
                {
                    let mut rebinds = self.widen_rebinds.lock().unwrap_or_else(|e| e.into_inner());
                    rebinds.insert(old.id, tex.clone());
                    self.has_widen_rebinds.store(true, Release);
                }
                self.counts.widened.fetch_add(1, Relaxed);
                if let Some(prev) = prev.filter(|p| !self.is_anothers(p)) {
                    self.retire(prev);
                }
                Some(tex)
            }
            Err(winner) => {
                self.retire(new);
                Some(winner)
            }
        }
    }

    /// Makes a texture for a description, with all it may ever have.
    #[cfg(test)]
    pub(crate) fn make(&self, title: Shape) -> Result<Tex, String> {
        let made = self.make_for(title, None)?;
        self.put_twins(&made)?;
        Ok(made)
    }

    /// Makes what shaders write in place of a depth texture, if that is not there. (For whoever made the texture and has not shown it to anybody.)
    fn put_twins(&self, t: &Tex) -> Result<(), String> {
        if t.lacks_twins() {
            let made = self.make_twins(t)?;
            self.gets_twins(t, made);
        }
        Ok(())
    }

    /// The texture has these from now on. Gives them back if it had some already.
    fn gets_twins(&self, t: &Tex, (twins, all): Twins) -> Option<Twins> {
        if let Err(twins) = t.twins.set(twins) {
            return Some((twins, all));
        }
        t.beside.fetch_add(all, Relaxed);
        self.counts.bytes.fetch_add(all, Relaxed);
        self.counts.twins.fetch_add(1, Relaxed);
        None
    }

    /// Makes them, all or nothing, for nobody yet. (With no memory left whoever asks waits for some, up to half a second: he must hold no lock.)
    fn make_twins(&self, t: &Tex) -> Result<Twins, String> {
        let began = Instant::now();
        let out = self.make_twins_inner(t);
        slow::spent(On::Targets, began.elapsed());
        out
    }

    fn make_twins_inner(&self, t: &Tex) -> Result<Twins, String> {
        let (mut twins, mut all) = ([None, None], 0);
        for (plane, twin) in twins.iter_mut().enumerate().take(t.planes as usize) {
            let desc = D3D12_RESOURCE_DESC1 {
                Dimension: D3D12_RESOURCE_DIMENSION(t.title.dimension as i32),
                Width: t.title.width,
                Height: t.title.height,
                DepthOrArraySize: t.title.depth.max(1) as u16,
                MipLevels: t.title.mips as u16,
                Format: DXGI_FORMAT(family(twin_format(t.format, plane as u32)) as i32),
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAGS(UNORDERED as i32),
                ..Default::default()
            };
            let made = super::promise::again(|| {
                let mut r: Option<ID3D12Resource> = None;
                let place = if t.lies_beside { super::limit::ordinary() } else { D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() } };
                // SAFETY: a plain creation; the description lives for the call.
                unsafe { self.cards.device.CreateCommittedResource3(&place, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_COMMON, None, None, None, &mut r) }.map(|()| r)
            });
            match made {
                Ok(Some(r)) => {
                    if super::crash::watched() {
                        // SAFETY: a texture just made; the name is copied.
                        let _ = unsafe { r.SetName(&HSTRING::from(format!("picture {}, what shaders write of it", t.id))) };
                    }
                    // SAFETY: a plain query.
                    let bytes = unsafe { self.cards.device.GetResourceAllocationInfo2(0, 1, &desc, None) }.SizeInBytes;
                    all += bytes;
                    *twin = Some(r);
                }
                other => return Err(format!("{:?}, the one shaders write: {:?}", t.title, other.err())),
            }
        }
        Ok((twins, all))
    }

    /// Shaders write a texture of the engine's from here on (`object`: its own): what they write in its place is there when this returns, and the slots
    /// that wait for it show it. (Of most depth textures they may write they never write any: 160 MiB of memory for nothing.)
    ///
    /// Where there is no memory for them now, they are asked for again some frames later: until then nothing is written.
    pub(crate) fn twin(&self, object: usize, t: &Tex) {
        /// So many frames later.
        const LATER: u64 = 30;
        if t.twins_shown.load(Acquire) {
            return;
        }
        let now = self.frame.load(Relaxed) + 1;
        let refused = || match t.twins_refused.load(Relaxed) {
            0 => false,
            then => now < then + LATER,
        };
        if refused() {
            return;
        }
        // Made with nothing held: whoever wants those of another texture does not wait for it. (Two that want the same may both make them. The first stay.)
        let made = if t.lacks_twins() { Some(self.make_twins(t)) } else { None };
        let made = match made {
            Some(Err(why)) if t.lacks_twins() => {
                t.twins_refused.store(now, Relaxed);
                self.counts.twins_refused.fetch_add(1, Relaxed);
                return self.could_not(why);
            }
            // (Somebody else has made them meanwhile, or there were some.)
            made => made.and_then(Result::ok),
        };
        let spare = {
            // (Who comes second waits until the slots show them, too: else it would record its work with slots that show nothing.)
            let _one = self.twinning.lock().unwrap_or_else(|e| e.into_inner());
            if t.twins_shown.load(Acquire) {
                made
            } else {
                let spare = made.and_then(|made| self.gets_twins(t, made));
                if let Some(tell) = self.born.get() {
                    tell(object);
                }
                t.twins_shown.store(true, Release);
                spare
            }
        };
        // (Freed outside the lock.)
        drop(spare);
        if let Some(ahead) = &self.mirror_ahead
            && t.twins()[0].is_some()
        {
            ahead.record_twin(object, self.frame.load(Relaxed));
        }
    }

    /// One could not be made: the first few are told.
    fn could_not(&self, why: String) {
        self.counts.failed.fetch_add(1, Relaxed);
        let mut f = self.failed.lock().unwrap_or_else(|e| e.into_inner());
        if f.len() < 16 && !f.contains(&why) {
            tracing::warn!(why, "PC renderer: a texture could not be made");
            f.push(why);
        }
    }

    /// The same without what shaders write in its place ([`Tex::lacks_twins`]), for one the engine clears to `clear` ([`resources::cleared_to`]).
    fn make_for(&self, title: Shape, clear: Option<[u32; 5]>) -> Result<Tex, String> {
        self.make_there_with_casts(title, clear, false, self.wants_narrow(None, &title), None)
    }

    /// The same in the card's memory, or `beside` it in the PC's own, with explicit cast narrowing choice.
    fn make_there_with_casts(&self, title: Shape, clear: Option<[u32; 5]>, beside: bool, narrow: bool, alias_object: Option<usize>) -> Result<Tex, String> {
        let began = Instant::now();
        let out = self.make_there_inner(title, clear, beside, narrow, alias_object);
        slow::spent(On::Targets, began.elapsed());
        out
    }

    fn make_there_inner(&self, title: Shape, clear: Option<[u32; 5]>, beside: bool, narrow: bool, alias_object: Option<usize>) -> Result<Tex, String> {
        let (format, mut casts, flags, mut narrowed) = self.plan(&title, narrow);
        let near = self.cards.near.of(flags);
        let home = near.home();
        let desc = |format: u32, flags: u32| D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION(title.dimension as i32),
            Width: title.width,
            Height: title.height,
            DepthOrArraySize: title.depth.max(1) as u16,
            MipLevels: title.mips as u16,
            Format: DXGI_FORMAT(format as i32),
            SampleDesc: DXGI_SAMPLE_DESC { Count: title.samples, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAGS(flags as i32),
            ..Default::default()
        };
        let planes_for = |f: u32| if matches!(f, 19 | 44) { 2 } else { 1 };
        let needs_twins = |f: u32| title.flags & (DEPTH | UNORDERED) == DEPTH | UNORDERED && matches!(f, 19 | 39 | 53) && title.samples == 1;
        // Try placed-heap aliasing for eligible single-subresource pool render targets (`XIAOHU_NATIVE_TARGET_ALIASING=1`).
        let mut alias_slot: Option<Arc<super::alias::Slot>> = None;
        let mut used = format;
        let mut placed: Option<ID3D12Resource> = None;
        if !beside
            && self.alias.is_ready()
            && let Some(object) = alias_object
            && title.samples == 1
            && title.mips <= 1
            && title.slices() == 1
            && planes_for(format) == 1
            && !needs_twins(format)
            && let Some(What::Texture { desc: raw_desc, address }) = resources::what(object)
            && address != 0
            && let Some(pool_bytes) = sizes::of(&raw_desc).map(|s| s.bytes).filter(|&b| b != 0)
            && let Some(pages) = crate::system::memory::pool_pages_of(address, pool_bytes)
        {
            let d1 = desc(format, flags);
            let clear_val = clear.and_then(|said| cleared(format, &casts, flags, said));
            let cast_list: Vec<DXGI_FORMAT> = casts.iter().map(|&f| DXGI_FORMAT(f as i32)).collect();
            if let Ok(Some((res, slot, _saved))) = self.alias.try_place(&self.cards.device, object, &d1, clear_val.as_ref(), &cast_list, &pages) {
                if clear_val.is_some() {
                    self.counts.cleared.fetch_add(1, Relaxed);
                }
                alias_slot = Some(slot);
                placed = Some(res);
            }
        }
        let create_with = |format: u32, flags: u32, casts: &[u32], clear: Option<&D3D12_CLEAR_VALUE>| -> windows::core::Result<Option<ID3D12Resource>> {
            let list: Vec<DXGI_FORMAT> = casts.iter().map(|&f| DXGI_FORMAT(f as i32)).collect();
            let mut r: Option<ID3D12Resource> = None;
            let place = if beside { super::limit::ordinary() } else { D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() } };
            // SAFETY: a plain creation; the descriptions and the list live for the call.
            unsafe {
                self.cards.device.CreateCommittedResource3(
                    &place,
                    D3D12_HEAP_FLAG_NONE,
                    &desc(format, flags),
                    home,
                    clear.map(std::ptr::from_ref),
                    None,
                    if list.is_empty() { None } else { Some(&list) },
                    &mut r,
                )?;
            }
            Ok(r)
        };
        let create = |format: u32, flags: u32, casts: &[u32]| {
            if let Some(value) = clear.and_then(|said| cleared(format, casts, flags, said))
                && let Ok(Some(made)) = create_with(format, flags, casts, Some(&value))
            {
                self.counts.cleared.fetch_add(1, Relaxed);
                return Ok(Some(made));
            }
            create_with(format, flags, casts, None)
        };
        self.counts.drawn_into.fetch_add(u64::from(flags & (TARGET | DEPTH) != 0), Relaxed);
        let resource = match placed {
            Some(r) => r,
            None => {
                let mut made = super::promise::again(|| create(format, flags, &casts));
                if !matches!(made, Ok(Some(_))) && !casts.is_empty() {
                    // Typeless shows as all of its family; only what other families read is lost.
                    casts.clear();
                    narrowed = false;
                    used = family(format);
                    made = create(used, flags, &[]);
                }
                match made {
                    Ok(Some(r)) => r,
                    Ok(None) => return Err(format!("{title:?}: nothing came back")),
                    Err(e) => return Err(format!("{title:?} as format {used}: {e}")),
                }
            }
        };
        // SAFETY: a plain query of a live texture's description.
        let bytes = |format: u32, flags: u32| unsafe { self.cards.device.GetResourceAllocationInfo2(0, 1, &desc(format, flags), None) }.SizeInBytes;
        let all = bytes(used, flags);
        let planes = planes_for(used);
        // (24-bit depth is copied to and from nothing else; the console has none.)
        let twins = OnceLock::new();
        if !needs_twins(used) {
            let _ = twins.set([None, None]);
        }
        // (All levels: the title may leave their number to the API.)
        // SAFETY: as above.
        let mips = unsafe { resource.GetDesc() }.MipLevels.into();
        self.counts.bytes.fetch_add(all, Relaxed);
        let id = self.next.fetch_add(1, Relaxed);
        super::listing::made(id, title.width, title.height, format);
        if super::crash::watched() {
            let name = HSTRING::from(format!("picture {id}, {}x{}x{} format {format}", title.width, title.height, title.depth));
            // SAFETY: a texture just made; the name is copied.
            let _ = unsafe { resource.SetName(&name) };
        }
        Ok(Tex {
            resource,
            id,
            title: Shape { mips, ..title },
            format: used,
            casts,
            narrowed,
            flags,
            planes,
            near,
            twins_shown: AtomicBool::new(twins.get().is_some()),
            twins_refused: AtomicU64::new(0),
            twins,
            bytes: all,
            beside: AtomicU64::new(0),
            alias_slot,
            really_written: AtomicBool::new(false),
            writes: AtomicU32::new(0),
            born_frame: stale::now(),
            in_place: None,
            laid: 0,
            used: stale::Used::now(),
            dead: AtomicBool::new(false),
            came_back: AtomicBool::new(false),
            lies_beside: beside,
            back: 0,
            left: AtomicBool::new(false),
            shared: AtomicBool::new(false),
            let_go: AtomicBool::new(false),
            handed_beside: AtomicBool::new(false),
        })
    }

    /// Which are to lie elsewhere from this frame's end on, and their objects: those beside the card that something was done with since they lie there,
    /// and if the card is `full` (in that frame) some of those on it that nobody wrote for long ([`stale::go_beside`]).
    pub(super) fn moves(&self, full: Option<u32>) -> Vec<(usize, Arc<Tex>)> {
        let mut these = Vec::new();
        if self.lies_beside.load(Relaxed) {
            let mut any_beside = false;
            self.by_object.for_each_shard(|all| {
                any_beside |= all.values().any(|t| t.lies_beside);
                these.extend(all.iter().filter(|(_, t)| t.lies_beside && !t.used.is_least()).map(|(&o, t)| (o, t.clone())));
            });
            self.lies_beside.store(any_beside, Relaxed);
        }
        if let Some(now) = full {
            // (What the title's processor reads in place is written for it; one with samples or shared is no picture that waits for anybody.)
            let all: Vec<_> = self.all().into_iter().filter(|(_, t)| !t.lies_beside && !t.is_dead() && t.in_place.is_none() && t.alias_slot.is_none() && !t.shared.load(Relaxed) && t.title.samples == 1).collect();
            let idle: Vec<_> = all.iter().map(|(_, t)| stale::Idle { bytes: t.all_bytes(), last: t.used.last(), back: t.back }).collect();
            let go = stale::go_beside(&idle, now);
            if super::limit::ordinary_has(go.iter().map(|&i| idle[i].bytes).sum()) {
                these.extend(go.into_iter().map(|i| all[i].clone()));
            }
        }
        these
    }

    /// One like `t` for its place, beside the card if that lies on it, and on the card if not. (Nothing is in it yet.)
    pub(super) fn elsewhere(&self, t: &Tex) -> Result<Arc<Tex>, String> {
        let beside = !t.lies_beside;
        let new = self.make_there_with_casts(t.title, None, beside, t.narrowed, None)?;
        if t.twins().iter().any(Option::is_some) {
            self.put_twins(&new)?;
            new.twins_shown.store(true, Relaxed);
        }
        Ok(Arc::new(Tex { laid: t.laid, used: stale::Used::of_another(t.used.last(), beside), back: t.back + u32::from(t.lies_beside), ..new }))
    }

    /// `new` has everything that is in `old`, the texture of `object`, when the open list has run: it takes its place. `false`: the object has
    /// another one by now, or none. (Whichever goes, goes with the frames.)
    pub(super) fn takes_place(&self, object: usize, old: &Arc<Tex>, new: &Arc<Tex>) -> bool {
        let took = self.by_object.with_write(object, |all| match all.get_mut(&object) {
            Some(t) if t.id == old.id => {
                *t = new.clone();
                true
            }
            _ => false,
        });
        if took {
            self.lies_beside.fetch_or(new.lies_beside, Relaxed);
            old.left.store(true, Relaxed);
            old.used.goes_first();
            self.counts.moved[usize::from(new.lies_beside)].fetch_add(1, Relaxed);
            self.counts.moved_bytes.fetch_add(new.all_bytes(), Relaxed);
        }
        self.retire(if took { old } else { new }.clone());
        took
    }

    /// The title has one queue: these textures get that queue's own layouts ([`Tex::near`]).
    pub(super) fn on_one_queue(mut self, near: Near) -> Self {
        self.cards.near = near;
        self
    }

    /// Whether the title's processor reads the texture in place, and where: the title lays those out in plain rows (which begin on 256 bytes, as a
    /// copy's into a buffer do), and nothing else that the card writes.
    fn in_place(&self, t: &Tex, object: usize, words: &[u32; 14]) -> Option<InPlace> {
        /// `D3D12_TEXTURE_LAYOUT_ROW_MAJOR`, and the console's own word for it.
        const PLAIN: [u32; 2] = [1, 0x100];
        let simple = t.title.mips == 1 && t.title.depth <= 1 && t.title.samples == 1 && !t.depth() && family(t.format) == family(pc_format(t.title.format));
        if !PLAIN.contains(&words[11]) || !simple {
            return None;
        }
        let Some(What::Texture { address, .. }) = resources::what(object) else { return None };
        if address == 0 || super::files::is_handle(address) || super::files::word(address).is_none() {
            return None;
        }
        let (mut at, mut rows) = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(), 0);
        // SAFETY: plain questions about a live texture.
        unsafe { self.cards.device.GetCopyableFootprints(&t.resource.GetDesc(), 0, 1, 0, Some(&mut at), Some(&mut rows), None, None) };
        let bytes = u64::from(at.Footprint.RowPitch) * u64::from(rows);
        Some(InPlace {
            rows: Rows { address, bytes, footprint: at.Footprint },
            name: Name::of(object),
            copies: AtomicU32::new(0),
            owed: AtomicU8::new(0),
            stage: AtomicU8::new(InPlace::NOT_YET),
            waited: AtomicU8::new(0),
            said: AtomicBool::new(false),
            lined: [const { AtomicU32::new(0) }; 2],
        })
    }

    /// The texture of the title's object at `object`, if something was done with it already. (One of another object that had the address
    /// before goes.)
    pub(crate) fn fitting(&self, object: usize, words: &[u32; 14]) -> Option<Arc<Tex>> {
        let t = self.get(object)?;
        if t.fits(&Shape::of(words)) {
            return Some(t);
        }
        self.counts.again.fetch_add(1, Relaxed);
        self.released(object, t.id);
        None
    }

    /// The same for whoever draws, computes or copies into it: made now if it is not there.
    ///
    /// It is made outside the lock: that takes 0.05 to 0.5 ms, and every draw of every other list looks textures up meanwhile. When two lists want
    /// the same one at the same time, the one that is there first stays.
    pub(crate) fn of(&self, object: usize, words: &[u32; 14]) -> Option<Arc<Tex>> {
        let shape = Shape::of(words);
        let there = |all: &Map<usize, Arc<Tex>>| all.get(&object).filter(|t| t.fits(&shape)).cloned();
        let known = self.touched_if(object, |t| t.fits(&shape));
        if known.is_some() {
            return known;
        }
        let dead = dead_may_go();
        let began = dead.then(Instant::now);
        let clear = resources::cleared_to(object).filter(|_| CLEAR_VALUES.on());
        let plain_rows = matches!(words[11], 1 | 0x100);
        let narrow = !plain_rows && self.wants_narrow(Some(object), &shape);
        let mirror = self.mirror_ahead.as_ref().filter(|_| shape.drawn() && crate::engine::order::is_mirror() && (!narrow_casts() || narrow));
        let key = MirrorKey { shape, clear };
        let whole = |t: Tex| if twins_wait() { Ok(t) } else { self.put_twins(&t).map(|()| t) };
        let alias_obj = (!plain_rows).then_some(object);
        let made = match mirror.and_then(|ahead| ahead.take(key)) {
            Some(t) => {
                t.used.again();
                whole(t).map(|t| (t, true))
            }
            None => self.make_there_with_casts(shape, clear, false, narrow, alias_obj).and_then(whole).map(|t| (t, false)),
        };
        match made {
            Ok((mut t, shelved)) => {
                (t.laid, t.in_place) = (words[11], self.in_place(&t, object, words));
                let t = Arc::new(t);
                #[cfg(test)]
                tests::MEANWHILE.take().into_iter().for_each(|f| f());
                let raced = {
                    // (Not while dead ones leave: see there.)
                    let _leaving = dead.then(|| self.leaving.lock().unwrap_or_else(|e| e.into_inner()));
                    self.by_object.with_write(object, |all| {
                        if let Some(first) = there(all) {
                            Err(first)
                        } else {
                            Ok(all.insert(object, t.clone()))
                        }
                    })
                };
                let before = match raced {
                    Err(first) => {
                        let bytes = t.all_bytes();
                        let returned = shelved
                            && mirror.is_some_and(|ahead| match Arc::try_unwrap(t) {
                                Ok(mut unused) => {
                                    (unused.laid, unused.in_place) = (0, None);
                                    ahead.put_back(key, unused);
                                    true
                                }
                                Err(_) => false,
                            });
                        if !returned {
                            // (Nobody has seen this one.)
                            self.counts.given_up.fetch_add(bytes, Relaxed);
                        }
                        return Some(first);
                    }
                    // (What another object still aliases does not retire yet.)
                    Ok(before) => before.filter(|t| !self.is_anothers(t)),
                };
                self.counts.made.fetch_add(1, Relaxed);
                self.counts.in_place.fetch_add(t.in_place.is_some().into(), Relaxed);
                if let Some(ahead) = mirror
                    && t.in_place.is_none()
                {
                    ahead.record_of(object, key, t.twins()[0].is_some(), self.frame.load(Relaxed));
                }
                if let Some(began) = began
                    && self.went_dead.lock().unwrap_or_else(|e| e.into_inner()).remove(&object)
                {
                    t.came_back.store(true, Relaxed);
                    let took = began.elapsed().as_micros() as u64;
                    let [.., n, bytes, longest] = &self.counts.dead;
                    bytes.fetch_add(t.all_bytes(), Relaxed);
                    longest.fetch_max(took, Relaxed);
                    if n.fetch_add(1, Relaxed) < 12 {
                        tracing::info!("PC renderer: a dead target is made anew: {:?}, {} KiB, in {took} us", t.title, t.all_bytes() >> 10);
                    }
                }
                if let Some(before) = before {
                    self.counts.again.fetch_add(1, Relaxed);
                    self.retire(before);
                }
                if let Some(tell) = self.born.get() {
                    tell(object);
                }
                Some(t)
            }
            Err(why) => {
                self.could_not(why);
                None
            }
        }
    }

    /// The engine made an object for a texture the card writes, whose memory begins at `address`.
    pub(crate) fn made_at(&self, address: u64, object: usize) {
        if address != 0 {
            self.targets.write().unwrap_or_else(|e| e.into_inner()).insert(address, object);
        }
        if let Some(ahead) = &self.mirror_ahead {
            let least = if cfg!(test) { 1 << 20 } else { 0x1_0000 };
            if object >= least
                && let Some(What::Texture { desc, .. }) = resources::what(object)
            {
                let shape = Shape::of(&desc);
                if shape.drawn() {
                    let clear = resources::cleared_to(object).filter(|_| CLEAR_VALUES.on());
                    ahead.note_described(object, MirrorKey { shape, clear });
                }
            }
        }
    }
    /// The last one it made there, for a view that names it by the address.
    pub(crate) fn target_at(&self, address: u64) -> Option<usize> {
        self.targets.read().unwrap_or_else(|e| e.into_inner()).get(&address).copied()
    }

    /// The engine gave up an object, whose memory is at `address`: its texture goes when the last list and view that hold it are done, and no view
    /// finds it by the address.
    pub(crate) fn let_go(&self, object: usize, address: u64) {
        for book in [&self.targets, &self.copied] {
            // (Most stand in neither.)
            let its = |all: &Map<u64, usize>| all.get(&address) == Some(&object);
            if its(&book.read().unwrap_or_else(|e| e.into_inner())) {
                let mut all = book.write().unwrap_or_else(|e| e.into_inner());
                if its(&all) {
                    all.remove(&address);
                }
            }
        }
        if let Some(ahead) = &self.mirror_ahead {
            ahead.forgot_described(object);
        }
        if dead_may_go() {
            self.went_dead.lock().unwrap_or_else(|e| e.into_inner()).remove(&object);
        }
        if narrow_casts() {
            self.wide_objects.lock().unwrap_or_else(|e| e.into_inner()).remove(&object);
        }
        if let Some(id) = self.get(object).map(|t| t.id) {
            self.released(object, id);
        }
    }

    /// Texture `id` is an object's no longer: it goes as said above. (The object may have another by now.)
    fn released(&self, object: usize, id: u32) {
        let removed = self.by_object.with_write(object, |all| all.get(&object).is_some_and(|t| t.id == id).then(|| all.remove(&object)).flatten());
        if let Some(t) = removed {
            let another = self.is_anothers(&t);
            self.counts.released.fetch_add(1, Relaxed);
            if !another {
                self.retire(t);
            }
        }
    }

    /// Whether another object in the table still aliases `t`.
    fn is_anothers(&self, t: &Arc<Tex>) -> bool {
        if !t.shared.load(Relaxed) {
            return false;
        }
        let mut found = false;
        self.by_object.for_each_shard(|all| {
            if !found && all.values().any(|o| Arc::ptr_eq(o, t)) {
                found = true;
            }
        });
        found
    }

    /// The window shows `now` and showed `before` the previous frame. The engine draws into two in turn for
    /// console scanout; on PC the present completes on the same queue before the next frame draws, so matching
    /// targets can share one GPU texture and free the duplicate.
    pub(crate) fn share(&self, before: usize, now: usize) -> bool {
        let plain = |t: &Tex| !t.depth() && !t.lacks_twins() && t.twins()[0].is_none() && t.in_place.is_none() && t.alias_slot.is_none() && !t.dead.load(Relaxed) && !t.lies_beside;
        let alike = |a: &Tex, b: &Tex| (a.title, a.format, a.flags, a.laid) == (b.title, b.format, b.flags, b.laid) && a.casts == b.casts;
        let [had, has] = [before, now].map(|o| self.get(o));
        let (Some(had), Some(has)) = (had, has) else { return false };
        if had.id == has.id || !plain(&had) || !plain(&has) || !alike(&had, &has) {
            return false;
        }
        let had_id = had.id;
        let swapped = self.by_object.with_two_writes(before, now, |a, b| {
            let before_ok = a.get(&before).is_some_and(|its| its.id == had.id);
            let now_ok = b.as_deref().unwrap_or(a).get(&now).is_some_and(|its| its.id == has.id);
            if !before_ok || !now_ok {
                return false;
            }
            has.shared.store(true, Relaxed);
            a.insert(before, has);
            true
        });
        if !swapped {
            return false;
        }
        let goes = !self.is_anothers(&had);
        self.counts.shares.fetch_add(1, Relaxed);
        if goes {
            self.counts.share_bytes.fetch_add(had.all_bytes(), Relaxed);
            self.retire(had);
        }
        if let Some(tell) = self.sharing.get() {
            tell(before, had_id);
        }
        true
    }

    /// Each distinct texture once (de-duplicating shared aliases).
    fn each(&self) -> Vec<Arc<Tex>> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        self.by_object.for_each_shard(|all| {
            out.extend(all.values().filter(|t| !t.shared.load(Relaxed) || seen.insert(t.id)).cloned());
        });
        out
    }

    /// A list wrote these, which the title's processor reads in place.
    pub(crate) fn wrote(&self, these: Vec<Arc<Tex>>) {
        if !these.is_empty() {
            let mut all = self.wrote.lock().unwrap_or_else(|e| e.into_inner());
            for t in these {
                // (The last that was written goes last: two may lie in the same memory.)
                all.retain(|o| o.id != t.id);
                all.push(t);
            }
        }
    }

    /// All of those since the last time it was asked.
    pub(crate) fn written(&self) -> Vec<Arc<Tex>> {
        std::mem::take(&mut *self.wrote.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// One that a list for `queue` wrote stays where it is, because nobody has the address of the title's memory for it.
    pub(super) fn left_out(&self, t: &Arc<Tex>, queue: u8) {
        let Some(p) = &t.in_place else { return };
        if p.given_up() {
            return;
        }
        // (If somebody asks at this moment, either he finds this or it is found below that he did.)
        // (Bitmask of both queues: a compute queue's copy has to wait longer and must not be cleared by a graphics copy.)
        p.owed.fetch_or(queue, SeqCst);
        if p.name.somebody_has() {
            return self.owed(t, p);
        }
        self.counts.rows_left.fetch_add(1, Relaxed);
        self.counts.left_bytes.fetch_add(p.rows.bytes, Relaxed);
        if !p.said.swap(true, Relaxed) {
            tracing::info!(
                "PC renderer: rows nobody has the address of stay with the card: tex{} {}x{}, format {}, {} KiB",
                t.id,
                t.title.width,
                t.title.height,
                t.title.format,
                p.rows.bytes >> 10
            );
        }
    }

    /// Of those that were left out, whatever has waited for `every` frames is brought at this frame's end.
    fn come_round(&self, left: &[Arc<Tex>], every: u64) {
        if every == 0 {
            return;
        }
        let now = self.frame.load(Relaxed);
        let mut due = Vec::new();
        {
            let mut resting = self.resting.lock().unwrap_or_else(|e| e.into_inner());
            for t in left {
                if t.in_place.as_ref().is_some_and(|p| !p.given_up() && p.owed.load(SeqCst) == GRAPHICS)
                    && !resting.iter().any(|(o, _)| o.id == t.id)
                {
                    resting.push((t.clone(), now));
                }
            }
            resting.retain(|(t, since)| {
                // (One that was brought meanwhile, that is given up, or that a compute queue owes waits for nothing here.)
                let waits = t.in_place.as_ref().is_some_and(|p| !p.given_up() && p.owed.load(SeqCst) == GRAPHICS);
                let is_due = waits && now.saturating_sub(*since) + 1 >= every;
                if is_due {
                    due.push(t.clone());
                }
                waits && !is_due
            });
        }
        for t in &due {
            if let Some(p) = &t.in_place
                && p.owed.compare_exchange(GRAPHICS, 0, SeqCst, SeqCst).is_ok()
            {
                if left.iter().any(|o| o.id == t.id) {
                    self.counts.rows_left.fetch_sub(1, Relaxed);
                    self.counts.left_bytes.fetch_sub(p.rows.bytes, Relaxed);
                }
                self.wrote(vec![t.clone()]);
            }
        }
    }

    /// The title has the address of the texture at `object` from now on. What was left out before goes there at the next frame's end.
    pub(crate) fn asked(&self, object: usize) {
        if let Some(t) = self.get(object)
            && let Some(p) = &t.in_place
        {
            if p.said.load(Relaxed) {
                tracing::info!("PC renderer: somebody asks for the address of tex{}, which was left out so far: its rows come from now on", t.id);
            }
            self.owed(&t, p);
        }
    }

    fn owed(&self, t: &Arc<Tex>, p: &InPlace) {
        let owed = p.owed.swap(0, SeqCst);
        if owed & COMPUTE != 0 {
            // (A list of that queue may still write it at the frame's end, and the copy is on the other one: it waits for the end behind that.)
            self.late.lock().unwrap_or_else(|e| e.into_inner()).push((t.clone(), false, p.copies.load(Relaxed)));
        } else if owed & GRAPHICS != 0 {
            self.wrote(vec![t.clone()]);
        }
    }

    /// The frame's end: those that were written since the last one and nobody has the address of are left out, and those somebody asked for late come along.
    pub(crate) fn choose(&self) {
        self.choose_with(net());
    }

    /// The same, with what is left out coming round once in `every` frames (0: never).
    fn choose_with(&self, every: u64) {
        let mut due = Vec::new();
        self.late.lock().unwrap_or_else(|e| e.into_inner()).retain_mut(|(t, ended, copies)| {
            // (One that was written again since, by a list that knew of it, is there; one that was given up is nobody's.)
            let still = t.in_place.as_ref().is_some_and(|p| !p.given_up() && p.copies.load(Relaxed) == *copies);
            if still && *ended {
                due.push(t.clone());
            }
            still && !std::mem::replace(ended, true)
        });
        self.wrote(due);
        let left: Vec<Arc<Tex>> =
            self.wrote.lock().unwrap_or_else(|e| e.into_inner()).extract_if(.., |t| !t.in_place.as_ref().is_some_and(InPlace::wanted)).collect();
        left.iter().for_each(|t| self.left_out(t, GRAPHICS));
        self.come_round(&left, every);
    }

    fn retire(&self, t: Arc<Tex>) {
        t.let_go.store(true, Relaxed);
        if let Some(p) = &t.in_place {
            // (Nobody reads it there any more, and by the frame's end the memory may be somebody else's.)
            self.wrote.lock().unwrap_or_else(|e| e.into_inner()).retain(|o| o.id != t.id);
            self.resting.lock().unwrap_or_else(|e| e.into_inner()).retain(|(o, _)| o.id != t.id);
            if p.give_up()
                && let Some(tell) = self.left.get()
            {
                tell(p.rows.address, p.rows.bytes);
            }
        }
        let bytes = t.all_bytes();
        self.counts.given_up.fetch_add(bytes, Relaxed);
        self.waiting.fetch_add(bytes, Relaxed);
        let mut gone = self.gone.lock().unwrap_or_else(|e| e.into_inner());
        gone.push_back(Gone { frame: self.frame.load(Relaxed), held: false, when: None, bytes, tex: t });
    }

    /// How many bytes were given up and are not gone yet.
    pub(crate) fn given_up(&self) -> u64 {
        self.gone.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|g| g.bytes).sum()
    }

    /// The engine is about to make a texture the card writes. If much was given up and waits for its frames to pass, that goes first: when a setting
    /// wants other pictures it gives up 2 GB and makes as much in one frame, more than a card has beside the rest; and whoever goes through such a
    /// setting's values in a menu would have one set more with each of them, until there is no memory at all.
    ///
    /// The engine puts the new ones into the memory of the old, so at this moment nobody uses them any more, neither the card nor who records for it.
    /// (Later, when lists are begun again, there is no such moment: they may look at places that still show an old one.)
    pub(crate) fn make_room(&self) {
        let much = || self.waiting.load(Relaxed) >= self.enough.load(Relaxed);
        if !much() {
            return;
        }
        let Some(room) = self.room.get() else { return };
        let mut in_vain = self.in_vain.lock().unwrap_or_else(|e| e.into_inner());
        let frame = Some(self.frame.load(Relaxed));
        // (Another thread may have made room meanwhile, or waited in vain.)
        if !much() || *in_vain == frame {
            return;
        }
        let these: HashSet<u32> = self.gone.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|g| g.tex.id).collect();
        let began = Instant::now();
        let still = room(&these);
        let after = began.elapsed().as_secs_f32() * 1e3;
        if let Err([unsent, sent]) = still {
            *in_vain = frame;
            tracing::warn!(
                "PC renderer: pictures anew: {} given up wait for their frames: {unsent} lists were not sent, the card had {sent}, after {after:.1} ms",
                these.len()
            );
            return;
        }
        let (mut went, mut held) = (Vec::new(), 0);
        {
            let mut gone = self.gone.lock().unwrap_or_else(|e| e.into_inner());
            for mut g in std::mem::take(&mut *gone) {
                // Who still has one may begin a list with it: that waits as before. (Nobody comes to have one any more.)
                if these.contains(&g.tex.id) && !g.held {
                    self.waiting.fetch_sub(g.bytes, Relaxed);
                    g.held = Arc::strong_count(&g.tex) > 1;
                    held += if g.held { g.bytes } else { 0 };
                }
                if these.contains(&g.tex.id) && Arc::strong_count(&g.tex) == 1 {
                    if g.when.is_some() {
                        self.going.fetch_sub(g.bytes, Relaxed);
                    }
                    went.push(g.tex);
                } else {
                    gone.push_back(g);
                }
            }
        }
        let (count, bytes) = (went.len(), went.iter().map(|t| t.all_bytes()).sum::<u64>());
        // (Released outside the lock.)
        drop(went);
        if let Some(ahead) = &self.mirror_ahead {
            ahead.drop_shelf("pictures anew");
        }
        tracing::info!(
            "PC renderer: pictures anew: {count} given up went before others are made, {} MiB (and {} are held), after {after:.1} + {:.1} ms",
            bytes >> 20,
            held >> 20,
            began.elapsed().as_secs_f32() * 1e3 - after
        );
    }

    /// The texture of an object, if it has one.
    #[inline]
    pub(crate) fn get(&self, object: usize) -> Option<Arc<Tex>> {
        self.by_object.with_read(object, |all| all.get(&object).cloned())
    }

    /// The same for whoever is about to write it or to copy out of it. It is no dead one from here on: that is said before anybody can take it for one
    /// ([`Self::dead_go`] has the books to itself).
    #[inline]
    pub(crate) fn touched(&self, object: usize) -> Option<Arc<Tex>> {
        self.touched_if(object, |_| true)
    }

    fn touched_if(&self, object: usize, wanted: impl Fn(&Tex) -> bool) -> Option<Arc<Tex>> {
        let (t, counted_least) = self.by_object.with_read(object, |all| {
            let t = all.get(&object).filter(|t| wanted(t))?.clone();
            let counted_least = dead_may_go() && t.used.again();
            Some((t, counted_least))
        })?;
        if counted_least {
            stale::count(&t.memory(), false);
            stale::used_again(t.all_bytes());
        }
        Some(t)
    }

    /// A texture in memory at `address` is ours because something is copied into it.
    pub(crate) fn copied(&self, address: u64, object: usize) {
        if address != 0 {
            self.copied.write().unwrap_or_else(|e| e.into_inner()).insert(address, object);
        }
    }
    /// Its object, for a view that names it by the address.
    pub(crate) fn copied_at(&self, address: u64) -> Option<usize> {
        let object = *self.copied.read().unwrap_or_else(|e| e.into_inner()).get(&address)?;
        self.get(object).map(|_| object)
    }

    /// The texture a view shows that names memory by its address and no object, as the views themselves find it ([`super::views::Views::describe`]): what the
    /// engine last made there for the card to write, else what something was copied into.
    pub(crate) fn shown_at(&self, address: u64) -> Option<Arc<Tex>> {
        let object = self.target_at(address).or_else(|| self.copied_at(address))?;
        self.get(object)
    }

    /// A frame ended: what was released [`FRAMES`] ago is used by no list.
    #[cfg(test)]
    pub(crate) fn frame(&self) {
        self.frame_with(|_| true, false, |_| {});
    }

    /// The same. `through`: whether the card is through with every list that was begun before a time; `hangs`: one does not end; `unseen` takes the views of
    /// textures away, by their numbers ([`super::views::Views::wait_again`]).
    pub(crate) fn frame_with(&self, through: impl Fn(Instant) -> bool, hangs: bool, unseen: impl FnOnce(&HashSet<u32>)) {
        let now = self.frame.fetch_add(1, Relaxed) + 1;
        let (mut done, mut later) = (Vec::new(), VecDeque::new());
        {
            let mut gone = self.gone.lock().unwrap_or_else(|e| e.into_inner());
            while gone.front().is_some_and(|g| g.frame + FRAMES <= now) {
                let Some(g) = gone.pop_front() else { break };
                if g.when.is_none_or(&through) { done.push(g) } else { later.push_back(g) }
            }
            // (Those a list may still read stay in front.)
            while let Some(g) = later.pop_back() {
                gone.push_front(g);
            }
        }
        self.waiting.fetch_sub(done.iter().filter(|g| !g.held).map(|g| g.bytes).sum(), Relaxed);
        self.going.fetch_sub(done.iter().filter(|g| g.when.is_some()).map(|g| g.bytes).sum(), Relaxed);
        self.tell_of_many(done.iter().map(|g| g.bytes).sum());
        // (Freed outside the lock.)
        let_go(done);
        if let Some(ahead) = &self.mirror_ahead {
            ahead.frame(now);
        }
        let stale_due = stale::frame();
        if let Some(now) = stale_due {
            self.put_behind(now);
        } else if (proactive_dead() || lazy_uav_birth()) && now.is_multiple_of(u64::from(PROACTIVE_EVERY)) {
            self.put_behind(stale::now());
        }
        if !hangs && now.is_multiple_of(DEAD_EVERY) && (frees_dead() != Dead::None || proactive_dead() || lazy_uav_birth()) {
            self.dead_go_if_wanted(unseen);
        }
    }

    /// Notes which dead ones may go when the card is short. `lies`: where each of `all` lies; `over`: what [`stale::over_with`] says of it.
    fn note_dead(&self, which: Dead, all: &[(usize, Arc<Tex>)], lies: &[stale::Lies], over: &[bool], now: u32) {
        if dead_whole() && self.counts.buried[2].load(Relaxed) != 0 {
            self.dead.lock().unwrap_or_else(|e| e.into_inner()).clear();
            self.counts.dead[..2].iter().for_each(|n| n.store(0, Relaxed));
            return;
        }
        let whole = dead_whole();
        let written_all = (stale::fast_sweep() && which != Dead::None && which != Dead::Buried).then(|| stale::written_over_all(lies, whole));
        let written_over = if whole { stale::written_over_whole } else { stale::written_over };
        let is_written = |n: usize| written_all.as_ref().map_or_else(|| written_over(&lies[n], lies), |all| all[n]);
        // (What the processor reads in place, what is shared, what is aliased, and what was a texture of the files', is somebody's still.)
        let theirs = |n: usize| all[n].0 >= 0x1_0000 && all[n].1.title.drawn() && all[n].1.in_place.is_none() && all[n].1.alias_slot.is_none() && !all[n].1.shared.load(Relaxed);
        let old = |n: usize| which != Dead::None && all[n].1.idle_for(now, dead_after()) && (which == Dead::All && over[n] || which != Dead::Buried && is_written(n));
        let buried = if by_pages() { self.buried(all, lies, now, |n| theirs(n) && all[n].1.idle_for(now, buried_after())) } else { Vec::new() };
        let lazy_uav = lazy_uav_birth();
        // (After how many frames: whoever lets them go looks at that once more.)
        let after = |n: usize| -> Option<(u32, bool)> {
            if !theirs(n) {
                None
            } else if buried.get(n) == Some(&true) {
                Some((buried_after(), false))
            } else if old(n) {
                Some((dead_after(), false))
            } else if lazy_uav && !all[n].1.was_written() && all[n].1.idle_for(now, UNWRITTEN_AFTER) {
                Some((UNWRITTEN_AFTER, true))
            } else {
                None
            }
        };
        let mut these: Vec<(u64, usize, u32, u32, bool)> = (0..all.len()).filter_map(|n| {
            let (after_frames, is_unwritten) = after(n)?;
            Some((all[n].1.all_bytes(), all[n].0, all[n].1.id, after_frames, is_unwritten))
        }).collect();
        these.sort_unstable_by_key(|&(bytes, ..)| std::cmp::Reverse(bytes));
        self.counts.dead[0].store(these.len() as u64, Relaxed);
        self.counts.dead[1].store(these.iter().map(|t| t.0).sum(), Relaxed);
        *self.dead.lock().unwrap_or_else(|e| e.into_inner()) = these.into_iter().map(|(_, object, id, after, is_unwritten)| (object, id, after, is_unwritten)).collect();
    }

    /// Which of `all` have no page left ([`stale::buried`]) and `may` go. (The pages of all targets are looked up for it: so only while memory is wanted and there is some to win.)
    /// While a menu stands before the world the world's are none of them, though the menu was written over them: neither do they go, nor does `=watch` name them.
    fn buried(&self, all: &[(usize, Arc<Tex>)], lies: &[stale::Lies], now: u32, may: impl Fn(usize) -> bool) -> Vec<bool> {
        const WORTH: u64 = 1 << 20;
        /// It is said again when it is so much more or less, and so many times at the most.
        const NEWS: u64 = 16 << 20;
        const TIMES: u32 = 60;
        let could: Vec<bool> = (0..all.len()).map(|n| all[n].1.all_bytes() >= WORTH && may(n)).collect();
        if !could.contains(&true) || !(watches() || self.wants_dead_now()) {
            return Vec::new();
        }
        let began = Instant::now();
        let mut found = stale::buried(lies, crate::system::memory::pool_moved_in(), |l| crate::system::memory::pool_pages_of(l.at, l.bytes));
        found.iter_mut().zip(&could).for_each(|(found, could)| *found &= could);
        let wait = stale::leave_waiting(&mut found, lies, Self::stood_still(all, now));
        let these = || all.iter().zip(&found).filter(|(_, found)| **found).map(|((object, t), _)| (*object, t));
        self.counts.buried[0].store(these().count() as u64, Relaxed);
        self.counts.buried[1].store(these().map(|(_, t)| t.all_bytes()).sum(), Relaxed);
        if watches() {
            *self.watched.lock().unwrap_or_else(|e| e.into_inner()) = these().map(|(object, t)| (object, (t.id, t.used.last()))).collect();
        }
        static SAID: Mutex<([u64; 2], u32)> = Mutex::new(([0; 2], 0));
        let bytes = [these().map(|(_, t)| t.all_bytes()).sum::<u64>(), wait.iter().map(|&n| all[n].1.all_bytes()).sum()];
        let news = {
            let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
            let is = said.1 < TIMES && (bytes[0].abs_diff(said.0[0]) >= NEWS || bytes[1].abs_diff(said.0[1]) >= NEWS);
            if is {
                *said = (bytes, said.1 + 1);
            }
            is
        };
        if news {
            let them: Vec<&Arc<Tex>> = these().map(|(_, t)| t).collect();
            let named = |t: &&Arc<Tex>| format!("{}x{}x{} f{} {}", t.title.width, t.title.height, t.title.depth, t.title.format, t.all_bytes() >> 20);
            tracing::info!(
                "PC renderer: of {} old targets with {} MiB no page is left in the engine's pool ({}); {} more with {} MiB wait for the world to go on; frame {now}, looked for in {} us",
                them.len(),
                bytes[0] >> 20,
                them.iter().take(12).map(named).collect::<Vec<_>>().join(", "),
                wait.len(),
                bytes[1] >> 20,
                began.elapsed().as_micros()
            );
        }
        // (Whoever only watches has none go.)
        if watches() { Vec::new() } else { found }
    }

    /// Somebody is about to read the texture of `object`: a copy out of it, or shaders, as the engine says with a barrier. If it went as a dead one, or would have
    /// gone, and nobody wrote it since, the rule was wrong about it: the console has something there. (What reads through the large table without a word of the
    /// engine's is not seen here.)
    pub(super) fn read_late(&self, object: usize, how: &str) {
        if !by_pages() {
            return;
        }
        let noted = if watches() { self.watched.lock().unwrap_or_else(|e| e.into_inner()).get(&object).copied() } else { None };
        let still = noted.is_some_and(|(id, last)| self.get(object).is_some_and(|t| t.id == id && t.used.last() == last));
        if !still && !self.went_dead.lock().unwrap_or_else(|e| e.into_inner()).contains(&object) {
            return;
        }
        if self.counts.buried[2].fetch_add(1, Relaxed) < 24 {
            let what = match resources::what(object) {
                Some(What::Texture { desc, .. }) => format!("{:?}", Shape::of(&desc)),
                _ => "of no shape".into(),
            };
            tracing::warn!("PC renderer: a dead target is read by {how}, and nobody wrote it since: {what} ({BY_PAGES})");
        }
    }

    fn wants_dead_now(&self) -> bool {
        if always() {
            return true;
        }
        let going = self.going.load(Relaxed);
        wants_dead(super::card::memory_used(), super::strayed::bytes(), going, super::card::short(), super::promise::is_low())
            || crate::system::budgets_follow() && before_detail(super::card_memory_left().map(|(left, _)| left), going)
    }

    fn dead_go_if_wanted(&self, unseen: impl FnOnce(&HashSet<u32>)) {
        let has_unwritten = {
            let dead = self.dead.lock().unwrap_or_else(|e| e.into_inner());
            if dead.is_empty() {
                return;
            }
            lazy_uav_birth() && dead.iter().any(|&(_, _, _, is_unwritten)| is_unwritten)
        };
        if self.wants_dead_now() || has_unwritten {
            self.dead_go(stale::now(), unseen);
        }
    }

    /// Some of the dead ones ([`Self::note_dead`]) give their memory back, though their objects stay and slots show them. How many, and their bytes.
    ///
    /// * Whoever writes one says so with the books open for reading ([`Self::touched`]), and here nobody else has them: so none goes that is about to be written.
    /// * Out of the books, a slot that still comes to show it sees that it is dead ([`Tex::is_dead`]) and looks again.
    /// * `unseen` has every slot that shows one show nothing, and wait for the texture that is made when something is done with the object again, as for one that
    ///   was never made. No such texture is entered meanwhile.
    /// * Only then is the time taken: a list that was begun before it may have read a slot, one that is begun later cannot. The memory goes when the card is
    ///   through with the former and [`FRAMES`] have passed ([`Self::frame_with`]).
    pub(super) fn dead_go(&self, now: u32, unseen: impl FnOnce(&HashSet<u32>)) -> (usize, u64) {
        let began = Instant::now();
        let _leaving = self.leaving.lock().unwrap_or_else(|e| e.into_inner());
        let (mut these, mut bytes, mut unw_count, mut unw_bytes): (Vec<(usize, Arc<Tex>)>, u64, u64, u64) = (Vec::new(), 0, 0, 0);
        {
            let mut dead = self.dead.lock().unwrap_or_else(|e| e.into_inner());
            while these.len() < DEAD_AT_ONCE && bytes < DEAD_BYTES {
                let Some((object, id, after, is_unwritten)) = dead.pop_front() else { break };
                let removed = self.by_object.with_write(object, |all| {
                    if all.get(&object).is_some_and(|t| t.id == id && t.idle_for(now, after) && (!is_unwritten || !t.was_written())) {
                        all.remove(&object)
                    } else {
                        None
                    }
                });
                if let Some(t) = removed {
                    t.dead.store(true, Release);
                    let its = t.all_bytes();
                    bytes += its;
                    if is_unwritten {
                        unw_count += 1;
                        unw_bytes += its;
                    }
                    these.push((object, t));
                }
            }
        }
        if these.is_empty() {
            return (0, 0);
        }
        if unw_count > 0 {
            self.counts.unwritten_freed[0].fetch_add(unw_count, Relaxed);
            self.counts.unwritten_freed[1].fetch_add(unw_bytes, Relaxed);
        }
        self.went_dead.lock().unwrap_or_else(|e| e.into_inner()).extend(these.iter().map(|(object, _)| *object));
        unseen(&these.iter().map(|(_, t)| t.id).collect());
        let (when, frame, count) = (Some(Instant::now()), self.frame.load(Relaxed), these.len());
        // (They count as held: nobody makes the card stand still to have them sooner, [`Self::make_room`].)
        let these: Vec<Gone> = these.into_iter().map(|(_, tex)| Gone { frame, held: true, when, bytes: tex.all_bytes(), tex }).collect();
        self.going.fetch_add(these.iter().map(|g| g.bytes).sum(), Relaxed);
        self.gone.lock().unwrap_or_else(|e| e.into_inner()).extend(these);
        let [_, _, n, all, times, longest, ..] = &self.counts.dead;
        n.fetch_add(count as u64, Relaxed);
        all.fetch_add(bytes, Relaxed);
        longest.fetch_max(began.elapsed().as_micros() as u64, Relaxed);
        if times.fetch_add(1, Relaxed) < 12 {
            tracing::info!("PC renderer: {count} dead targets give {} MiB back, for there is little memory left ({} us)", bytes >> 20, began.elapsed().as_micros());
        }
        (count, bytes)
    }

    /// The texture of `object` goes as a dead one, whatever its age. Whether it did.
    #[cfg(test)]
    pub(super) fn dead_goes_now(&self, object: usize, unseen: impl FnOnce(&HashSet<u32>)) -> bool {
        let Some(t) = self.get(object) else { return false };
        *self.dead.lock().unwrap() = VecDeque::from([(object, t.id, dead_after(), false)]);
        self.dead_go(t.used.last() + dead_after(), unseen).0 == 1
    }

    fn dead_line(&self) -> String {
        if frees_dead() == Dead::None {
            return String::new();
        }
        let [could, theirs, n, bytes, times, longest, anew, again, making] = self.counts.dead.each_ref().map(|n| n.load(Relaxed));
        format!(
            "; dead ones: {could} with {} MiB could go, {n} with {} MiB went at {times} times (the longest {:.2} ms), {anew} with {} MiB were made anew (the longest {:.2} ms)",
            theirs >> 20,
            bytes >> 20,
            longest as f64 / 1000.0,
            again >> 20,
            making as f64 / 1000.0,
        ) + &self.buried_line()
    }

    fn buried_line(&self) -> String {
        if !by_pages() {
            return String::new();
        }
        let [n, bytes, read] = self.counts.buried.each_ref().map(|n| n.load(Relaxed));
        format!("; by their pages {n} with {} MiB had nothing left when that was last looked at, and {read} times a dead one was read", bytes >> 20)
    }

    /// What is no part of the picture any more counts least when the card is full ([`stale`]).
    fn put_behind(&self, now: u32) {
        let all = self.all();
        let lies = lies(&all);
        let over = stale::over_with(&lies, now);
        let these: Vec<&Arc<Tex>> = all.iter().zip(&over).filter(|((_, t), over)| **over && t.used.goes_first()).map(|((_, t), _)| t).collect();
        stale::count(&these.iter().flat_map(|t| t.memory()).collect::<Vec<_>>(), true);
        // (Something may have been done with one just now, before it counted least or while it was told to:
        // then `t.touch()` alone sees `least` already cleared and skips restoring residency priority.)
        let rescue = rescues_demoted();
        these.iter().filter(|t| now.saturating_sub(t.used.last()) < stale::OLD_PICTURE).for_each(|t| {
            if rescue {
                t.used.again();
                stale::count(&t.memory(), false);
            } else {
                t.touch();
            }
        });
        if frees_dead() != Dead::None || proactive_dead() || lazy_uav_birth() {
            self.note_dead(frees_dead(), &all, &lies, &over, now);
            self.leave_the_worlds(&all, now);
        }
        if !frees_the_old() || !(super::card::short() || super::promise::is_low()) {
            return;
        }
        let old: Vec<(usize, u32)> = all
            .iter()
            .zip(&over)
            .filter(|((object, t), over)| **over && *object >= 0x1_0000 && t.used.is_least() && stale::is_old(t.used.last(), now) && t.in_place.is_none())
            .map(|((object, t), _)| (*object, t.id))
            .collect();
        drop(all);
        let bytes: u64 = old.into_iter().filter_map(|(object, id)| self.goes_if_nobody_has_it(object, id)).sum();
        if bytes > 0 {
            self.counts.old.fetch_add(bytes, Relaxed);
            tracing::info!("PC renderer: {} MiB of textures nobody wrote for long and nobody shows went, for there is little memory left", bytes >> 20);
        }
    }

    /// Since which frame the world stands still ([`stale::stood_still`]), if it does.
    fn stood_still(all: &[(usize, Arc<Tex>)], now: u32) -> Option<u32> {
        stale::stood_still(all.iter().filter(|(_, t)| t.title.drawn()).map(|(_, t)| t.used.last()).collect(), now)
    }

    /// While a menu stands before the world, none of the world's pictures goes as a dead one ([`Self::note_dead`]), though the menu was written over them: all of
    /// them would have to be made anew in the frame in which it closes.
    fn leave_the_worlds(&self, all: &[(usize, Arc<Tex>)], now: u32) {
        let Some(stop) = Self::stood_still(all, now) else { return };
        let its: HashSet<u32> = all.iter().filter(|(_, t)| stale::waits(t.used.last(), stop)).map(|(_, t)| t.id).collect();
        let (before, after) = {
            let mut dead = self.dead.lock().unwrap_or_else(|e| e.into_inner());
            let before = dead.len();
            dead.retain(|one| !its.contains(&one.1));
            (before, dead.len())
        };
        static SAID: AtomicU32 = AtomicU32::new(0);
        if before > after && SAID.fetch_add(1, Relaxed) < 12 {
            tracing::info!("PC renderer: the world stands still since frame {stop} (now {now}): {} of {before} dead targets are its pictures and stay", before - after);
        }
    }

    /// Texture `id` goes if no list and no view has it, though its object stays: should the engine draw into that again, it gets another one. Its bytes.
    fn goes_if_nobody_has_it(&self, object: usize, id: u32) -> Option<u64> {
        let gone = self.by_object.with_write(object, |all| {
            // (Whoever wants it gets it out of here, and nobody can now.)
            let alone = all.get(&object).is_some_and(|t| t.id == id && Arc::strong_count(t) == 1);
            if alone { all.remove(&object) } else { None }
        })?;
        let bytes = gone.all_bytes();
        self.retire(gone);
        Some(bytes)
    }

    /// What those in the engine's pool of render targets would take if they shared memory as on the console ([`crate::system::memory::pool_pages`]).
    fn pool_line(&self) -> String {
        if !crate::system::memory::pool_is_told() {
            return String::new();
        }
        let all = self.all();
        let lies = lies(&all);
        crate::system::memory::pool_pages("textures", all.iter().zip(&lies).map(|((_, t), l)| (l.at, l.bytes, t.all_bytes())))
    }

    /// Those nobody wrote for long, for the log: which sizes have most of it, and how much is surely no part of the picture any more ([`stale`]).
    fn old_ones(&self) -> String {
        let all = self.all();
        let now = all.iter().map(|(_, t)| t.used.last()).max().unwrap_or(0);
        let lies = lies(&all);
        let over_with = stale::over_with(&lies, now);
        let written_all = stale::fast_sweep().then(|| stale::written_over_all(&lies, false));
        let mut kinds: Vec<([u64; 4], u64, u64)> = Vec::new();
        let (mut old, mut over, mut written, mut least, mut beside) = ([0; 2], [0; 2], [0; 2], 0, [0; 2]);
        // (Of the old ones: square depth textures, which are maps of shadows; what lies in the engine's pool; the world's, while it stands still.)
        let (stop, mut parts) = (Self::stood_still(&all, now), [0u64; 3]);
        for (idx, (((_, t), over_with), l)) in all.iter().zip(over_with).zip(&lies).enumerate() {
            if t.lies_beside {
                beside = [beside[0] + 1, beside[1] + t.all_bytes()];
                continue;
            }
            if over_with {
                over = [over[0] + 1, over[1] + t.all_bytes()];
                if written_all.as_ref().map_or_else(|| stale::written_over(l, &lies), |all| all[idx]) {
                    written = [written[0] + 1, written[1] + t.all_bytes()];
                }
            }
            if t.used.is_least() {
                least += t.all_bytes();
            }
            if !stale::is_old(t.used.last(), now) {
                continue;
            }
            old = [old[0] + 1, old[1] + t.all_bytes()];
            let is = [t.depth() && t.title.width == u64::from(t.title.height), crate::system::memory::in_pool(l.at), stop.is_some_and(|stop| stale::waits(t.used.last(), stop))];
            parts.iter_mut().zip(is).filter(|(_, is)| *is).for_each(|(bytes, _)| *bytes += t.all_bytes());
            let kind = [t.title.width, t.title.height.into(), t.title.depth.into(), t.title.format.into()];
            match kinds.iter_mut().find(|(k, ..)| *k == kind) {
                Some((_, n, bytes)) => (*n, *bytes) = (*n + 1, *bytes + t.all_bytes()),
                None => kinds.push((kind, 1, t.all_bytes())),
            }
        }
        kinds.sort_by_key(|&(_, _, bytes)| std::cmp::Reverse(bytes));
        let most: Vec<String> = kinds.iter().take(8).map(|([w, h, d, f], n, bytes)| format!("{n}x {w}x{h}x{d} f{f} {}", bytes >> 20)).collect();
        let moved = [&self.counts.moved[1], &self.counts.moved[0], &self.counts.moved_bytes, &LATE].map(|n| n.load(Relaxed));
        format!("; {} with {} MiB nobody wrote for {} frames ({}); {} with {} MiB are surely over with, {} MiB go first when the card is full, {} MiB went; of those over with {} with {} MiB were written over", old[0], old[1] >> 20, stale::OLD, most.join(", "), over[0], over[1] >> 20, least >> 20, self.counts.old.load(Relaxed) >> 20, written[0], written[1] >> 20)
            + &format!("; of the old ones {} MiB are maps of shadows, {} MiB lie in the engine's pool, {} MiB wait for the world to go on", parts[0] >> 20, parts[1] >> 20, parts[2] >> 20)
            + &format!("; {} with {} MiB lie beside the card ({} went there, {} came back, {} MiB in all, {} written too late)", beside[0], beside[1] >> 20, moved[0], moved[1], moved[2] >> 20, moved[3])
            + &stale::again_line()
    }

    /// The log hears of a frame in which the game made its pictures anew (after some of its settings changed): both the old and the new ones take
    /// memory of the card for a while.
    fn tell_of_many(&self, freed: u64) {
        let c = &self.counts;
        let [made, given_up] = [&c.bytes, &c.given_up].map(|n| n.load(Relaxed));
        let [made, given_up] = [made - c.before[0].swap(made, Relaxed), given_up - c.before[1].swap(given_up, Relaxed)].map(|n| n >> 20);
        let freed = freed >> 20;
        if made.max(given_up).max(freed) >= MANY {
            let memory = super::card::memory().map(super::card::memory_line).unwrap_or_default();
            tracing::info!("PC renderer: pictures anew in frame {}: {made} MiB made, {given_up} given up, {freed} freed; {memory}", self.frame.load(Relaxed));
        }
    }

    /// Every texture there is, for the debug view.
    pub(crate) fn all(&self) -> Vec<(usize, Arc<Tex>)> {
        let mut out = Vec::new();
        self.by_object.for_each_shard(|all| out.extend(all.iter().map(|(&o, t)| (o, t.clone()))));
        out
    }

    /// The bytes of those that are there (counting shared aliasing heaps once).
    pub(super) fn bytes_there(&self) -> u64 {
        let mut seen_heaps = HashSet::new();
        self.each().iter().map(|t| t.unique_bytes(&mut seen_heaps)).sum()
    }

    /// Proactive dead-reclamation summary when `XIAOHU_NATIVE_FREE_DEAD_PROACTIVE=1`.
    fn proactive_line(&self) -> String {
        if !proactive_dead() {
            return String::new();
        }
        let [_, _, n, bytes, _, _, anew, again, _] = self.counts.dead.each_ref().map(|v| v.load(Relaxed));
        format!(
            "; proactive dead reclamation: {n} targets freed ({} MiB saved, {anew} remade with {} MiB; {PROACTIVE_DEAD}=1)",
            bytes >> 20,
            again >> 20
        )
    }

    /// Never-written target reclamation summary when `XIAOHU_NATIVE_LAZY_UAV_BIRTH=1`.
    fn unwritten_line(&self) -> String {
        if !lazy_uav_birth() {
            return String::new();
        }
        let [n, bytes] = self.counts.unwritten_freed.each_ref().map(|v| v.load(Relaxed));
        format!("; lazy unwritten targets: {n} freed ({} MiB saved; {LAZY_UAV}=1)", bytes >> 20)
    }

    /// While `XIAOHU_NATIVE_TARGET_ALIASING=watch`: what the targets of the engine's pool would take if those shared memory that the console never has at the
    /// same time, and what the engine's barriers said of them ([`super::alias::watch_line`]). Nothing shares any.
    fn alias_watch_line(&self) -> String {
        if !super::alias::watches() {
            return String::new();
        }
        let all = self.all();
        let lies = lies(&all);
        // (Those that may share where sharing is on, [`Self::make_there_inner`]: one level, one slice, one plane, nothing beside them.)
        let may = |t: &Arc<Tex>| t.title.samples == 1 && t.title.mips <= 1 && t.title.slices() == 1 && t.planes == 1 && !t.lacks_twins() && t.twins()[0].is_none();
        let these: Vec<super::alias::Watched> = all
            .iter()
            .zip(&lies)
            .filter(|((_, t), _)| t.title.drawn() && t.in_place.is_none() && !t.lies_beside && !t.is_dead())
            .filter_map(|((object, t), l)| {
                let pages = crate::system::memory::pool_pages_of(l.at, l.bytes)?;
                Some(super::alias::Watched { object: *object, bytes: t.all_bytes(), last: t.used.last(), may: may(t), pages })
            })
            .collect();
        super::alias::watch_line(&these, stale::now())
    }

    /// Top-40 largest live drawn textures when `XIAOHU_NATIVE_TEXTURE_CENSUS=1`.
    fn census_line(&self) -> String {
        if !census_on() {
            return String::new();
        }
        let all = self.all();
        let now = stale::now();
        let lies = lies(&all);
        let mut rows: Vec<(u64, String)> = Vec::with_capacity(all.len());
        let (mut never_n, mut never_bytes) = (0u32, 0u64);
        for ((_, t), l) in all.iter().zip(&lies) {
            let total = t.all_bytes();
            let wrote = t.was_written();
            if !wrote {
                never_n += 1;
                never_bytes += total;
            }
            let mut flags = String::new();
            if t.flags & TARGET != 0 { flags.push_str("RT|"); }
            if t.flags & DEPTH != 0 { flags.push_str("DS|"); }
            if t.flags & UNORDERED != 0 { flags.push_str("UAV|"); }
            if flags.ends_with('|') { flags.pop(); }
            if flags.is_empty() { flags.push('-'); }
            let twin_mib = t.beside.load(Relaxed) >> 20;
            let twin = if twin_mib > 0 { format!("+{twin_mib}t") } else { String::new() };
            let pool = if crate::system::memory::in_pool(l.at) {
                let p = crate::system::memory::pool_pages_of(l.at, l.bytes).map_or(0, |b| b.len());
                if p > 0 { format!("pool({p}p)") } else { "pool".into() }
            } else {
                "ded".into()
            };
            let aliased = if t.alias_slot.is_some() { ",aliased" } else { "" };
            let age = now.saturating_sub(t.used.last());
            let w = if wrote { format!("w{}", t.writes.load(Relaxed)) } else { "NEVER".into() };
            rows.push((
                total,
                format!(
                    "tex{} {}x{}x{} m{} f{} {:.1}MiB{twin} [{flags} {w} born={} age={age} {pool}{aliased}]",
                    t.id,
                    t.title.width,
                    t.title.height,
                    t.title.depth,
                    t.title.mips,
                    t.title.format,
                    total as f64 / (1024.0 * 1024.0),
                    t.born_frame,
                ),
            ));
        }
        rows.sort_by_key(|(bytes, _)| std::cmp::Reverse(*bytes));
        let top40: Vec<String> = rows.into_iter().take(40).enumerate().map(|(i, (_, s))| format!("#{} {s}", i + 1)).collect();
        format!(
            "; texture census ({CENSUS}=1): {never_n} never-written ({} MiB); top {}: {}",
            never_bytes >> 20,
            top40.len(),
            top40.join("; ")
        )
    }

    /// How many depth textures have what shaders write beside them, how many wait for that, and how often there was no memory for it.
    fn twins_line(&self) -> String {
        if !twins_wait() {
            return String::new();
        }
        let (mut have, mut bytes, mut wait) = (0u32, 0, 0u32);
        self.by_object.for_each_shard(|all| {
            for t in all.values() {
                let beside = t.beside.load(Relaxed);
                (have, bytes, wait) = (have + u32::from(beside != 0), bytes + beside, wait + u32::from(t.lacks_twins()));
            }
        });
        format!("; what shaders write beside depth textures: {have} have it with {} MiB, {wait} do without, {} times there was no memory for it", bytes >> 20, self.counts.twins_refused.load(Relaxed))
    }

    /// What went back to the title's memory since this was last asked, the most bytes first ([`super::asked::ledger`]).
    fn rows_ledger_line(&self) -> String {
        const MOST: usize = 24;
        if !super::asked::ledger() {
            return String::new();
        }
        let mut rows: Vec<(u64, String)> = Vec::new();
        for t in self.each() {
            let Some(p) = t.in_place.as_ref().filter(|p| !p.given_up()) else { continue };
            let (how, asks) = p.name.known().unwrap_or(("its object is gone", 0));
            let copies = p.copies.load(Relaxed);
            let [copied, asked] = [(0, copies), (1, asks)].map(|(i, now)| now.wrapping_sub(p.lined[i].swap(now, Relaxed)));
            if copied == 0 {
                continue;
            }
            rows.push((
                u64::from(copied) * p.rows.bytes,
                format!("tex{} {}x{} f{} {} KiB {copied} times (the address: {how}, the object asked {asked} times)", t.id, t.title.width, t.title.height, t.title.format, p.rows.bytes >> 10),
            ));
        }
        rows.sort_by_key(|(bytes, _)| std::cmp::Reverse(*bytes));
        let (all, bytes) = (rows.len(), rows.iter().map(|(b, _)| b).sum::<u64>() >> 20);
        let named: Vec<String> = rows.into_iter().take(MOST).map(|(_, s)| s).collect();
        format!("; rows that went back since the last line: {all} textures with {bytes} MiB: {}", named.join("; "))
    }

    fn mirror_ahead_line(&self) -> String {
        self.mirror_ahead.as_ref().map_or_else(String::new, |ahead| ahead.line())
    }

    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let mut seen_heaps = HashSet::new();
        let (there, bytes) = self.each().iter().fold((0, 0), |(n, all), t| (n + 1, all + t.unique_bytes(&mut seen_heaps)));
        let [shares, share_bytes] = [&c.shares, &c.share_bytes].map(|n| n.load(Relaxed));
        let shared = if shares > 0 { format!("; {shares} shown in turn share one texture ({} MiB saved)", share_bytes >> 20) } else { String::new() };
        format!(
            "textures: {there} there with {} MiB; {} made ({} at a used address, {} released, {} failed, {} depth ones with another for shaders to write, {} of {} drawn into made for the value they are cleared to, {} in place of a file's), {} MiB asked for in all; {} the title's processor \
             may read, for which {} copies carried {} MiB ({} put off by a frame, {} with {} MiB left out as nobody has the address){}",
            bytes >> 20,
            c.made.load(Relaxed),
            c.again.load(Relaxed),
            c.released.load(Relaxed),
            c.failed.load(Relaxed),
            c.twins.load(Relaxed),
            c.cleared.load(Relaxed),
            c.drawn_into.load(Relaxed),
            c.taken_over.load(Relaxed),
            c.bytes.load(Relaxed) >> 20,
            c.in_place.load(Relaxed),
            c.rows.load(Relaxed),
            c.row_bytes.load(Relaxed) >> 20,
            c.rows_later.load(Relaxed),
            c.rows_left.load(Relaxed),
            c.left_bytes.load(Relaxed) >> 20,
            self.old_ones()
                + &self.twins_line()
                + &self.rows_ledger_line()
                + &self.dead_line()
                + &self.proactive_line()
                + &self.unwritten_line()
                + &self.alias.line()
                + &self.alias_watch_line()
                + &went()
                + &self.pool_line()
                + &self.mirror_ahead_line()
                + &shared
                + &self.census_line()
        )
    }
}

/// A view description from its words.
pub(crate) fn as_desc<T, const N: usize>(words: &[u32; N]) -> T {
    assert!(size_of::<T>() <= size_of::<[u32; N]>());
    // SAFETY: the D3D12 view descriptions are plain words in this order (`decode`'s test holds the layout to it).
    unsafe { words.as_ptr().cast::<T>().read_unaligned() }
}

/// Where these lie in the engine's memory, how large they are, and when each was last written.
fn lies(all: &[(usize, Arc<Tex>)]) -> Vec<stale::Lies> {
    all.iter()
        .map(|(object, t)| {
            // (No memory lies this low: a test's texture, which stands for no object.)
            let least = if cfg!(test) { 1 << 20 } else { 0x1_0000 };
            let (at, bytes) = match (*object >= least).then(|| resources::what(*object)).flatten() {
                Some(What::Texture { desc, address }) => (address, sizes::of(&desc).map_or(0, |s| s.bytes)),
                _ => (0, 0),
            };
            stale::Lies { at, bytes, size: [t.title.width, t.title.height.into()], last: t.used.last() }
        })
        .collect()
}

#[cfg(test)]
pub(super) fn force_narrow_casts(on: bool) -> bool {
    tests::NARROW_CASTS.replace(on)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;

    thread_local! {
        /// What another thread does while a texture is made and not known yet ([`Textures::of`]).
        pub(super) static MEANWHILE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
        /// Forces [`dead_whole`] on for this thread.
        pub(super) static WHOLE_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Forces [`narrow_casts`] on for this thread.
        pub(super) static NARROW_CASTS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Forces [`proactive_dead`] on for this thread.
        pub(super) static PROACTIVE_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Forces [`lazy_uav_birth`] on for this thread.
        pub(super) static LAZY_UAV_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Forces [`census_on`] on for this thread.
        pub(super) static CENSUS_ON: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    fn words(dimension: u32, width: u32, height: u32, depth: u32, mips: u32, format: u32, samples: u32, flags: u32) -> [u32; 14] {
        [dimension, 0, 0, 0, width, 0, height, depth | mips << 16, format, samples, 0, 0, flags, 0]
    }

    #[test]
    fn only_a_number_of_frames_has_rows_come_round() {
        assert_eq!([Some("8"), Some(" 2 "), Some("600")].map(net_of), [8, 2, 600]);
        assert_eq!([None, Some(""), Some("0"), Some("1"), Some("601"), Some("-4"), Some("on")].map(net_of), [0; 7]);
    }

    /// Tiny targets (such as 1x1 exposure/counter targets) always copy even without an address ask, and a graphics copy does not wipe a compute queue's owed bit.
    #[test]
    fn tiny_in_place_is_always_wanted_and_graphics_copy_keeps_compute_owed() {
        let mut of = words(3, 1, 1, 1, 1, 42, 1, UNORDERED);
        of[11] = 0x100;
        let object = resources::tests::plain(of, 0x4000);
        resources::nobody_has(object);
        let mk = |bytes: u64| InPlace {
            rows: Rows { address: 0x4000, bytes, footprint: D3D12_SUBRESOURCE_FOOTPRINT::default() },
            name: Name::of(object),
            copies: AtomicU32::new(UNASKED),
            owed: AtomicU8::new(0),
            stage: AtomicU8::new(InPlace::NOT_YET),
            waited: AtomicU8::new(0),
            said: AtomicBool::new(false),
            lined: [const { AtomicU32::new(0) }; 2],
        };
        assert!(mk(256).wanted() && mk(TINY_IN_PLACE).wanted(), "tiny targets stay copied");
        let big = mk(TINY_IN_PLACE + 256);
        assert!(!big.wanted(), "large unasked targets stay on the card");
        big.owed.fetch_or(GRAPHICS | COMPUTE, SeqCst);
        big.copied(GRAPHICS);
        assert_eq!(big.owed.load(SeqCst), COMPUTE, "graphics copy must not wipe compute owed bit");
        big.copied(COMPUTE);
        assert_eq!(big.owed.load(SeqCst), 0);
    }

    /// The ledger names what went back since its last line, and how often its object was asked where it lies; nothing else is named.
    #[test]
    fn the_ledger_names_what_goes_back() {
        let Some(gpu) = Gpu::get() else { return };
        let memory = Box::leak(vec![0u8; 64 << 10].into_boxed_slice()).as_ptr() as u64;
        let textures = Textures::new(&gpu.device).expect("textures");
        let mut of = words(3, 64, 64, 1, 1, 28, 1, TARGET);
        of[11] = 0x100;
        let object = resources::tests::plain(of, memory);
        let t = textures.of(object, &of).expect("a texture");
        let p = t.in_place.as_ref().expect("a place in the title's memory");
        p.copied(GRAPHICS);
        assert_eq!(textures.rows_ledger_line(), "", "off");
        super::super::asked::TEST_LEDGER.set(true);
        p.copied(GRAPHICS);
        let first = textures.rows_ledger_line();
        assert!(first.contains(&format!("tex{} 64x64 f28 16 KiB 2 times (the address: given or written down, the object asked 0 times)", t.id)), "{first}");
        assert!(textures.rows_ledger_line().contains("0 textures with 0 MiB"), "nothing since then");
        super::super::asked::TEST_LEDGER.set(false);
    }

    /// What nobody has the address of is left out after its first copies; with a net it comes once in so many frames, also when it is written no more.
    #[test]
    fn what_is_left_out_comes_round() {
        let Some(gpu) = Gpu::get() else { return };
        let memory = Box::leak(vec![0u8; 64 << 10].into_boxed_slice()).as_ptr() as u64;
        for (every, copies) in [(0, 0), (2, 20), (4, 10), (8, 5)] {
            let textures = Textures::new(&gpu.device).expect("textures");
            let mut of = words(3, 64, 64, 1, 1, 28, 1, TARGET);
            of[11] = 0x100;
            let object = resources::tests::plain(of, memory);
            let t = textures.of(object, &of).expect("a texture");
            let p = t.in_place.as_ref().expect("a place in the title's memory");
            let ends = |writes: bool| {
                if writes {
                    textures.wrote(vec![t.clone()]);
                }
                textures.choose_with(every);
                let brought = textures.written().len();
                (0..brought).for_each(|_| p.copied(GRAPHICS));
                textures.frame();
                brought
            };
            // Whoever had it made may have the address: every frame.
            assert_eq!((0..3).map(|_| ends(true)).sum::<usize>(), 3);
            resources::nobody_has(object);
            while p.copies.load(Relaxed) < UNASKED {
                p.copied(GRAPHICS);
            }
            assert_eq!((0..40).map(|_| ends(true)).sum::<usize>(), copies, "once in {every} frames");
            assert_eq!(textures.counts.rows_left.load(Relaxed), (40 - copies) as u64, "brought frames are not left out");
            // Written once more and then no more: it comes, once.
            assert_eq!((0..20).map(|n| ends(n == 0)).sum::<usize>(), usize::from(every != 0));
            assert!(textures.resting.lock().unwrap().is_empty());
            // What a compute queue also owes does not enter `late` via the net.
            if every != 0 {
                textures.wrote(vec![t.clone()]);
                textures.choose_with(every);
                textures.left_out(&t, COMPUTE);
                for _ in 0..every {
                    textures.frame();
                    textures.choose_with(every);
                }
                assert!(textures.late.lock().unwrap().is_empty() && textures.resting.lock().unwrap().is_empty());
            }
            // A retired texture is neither counted nor logged as left out.
            let before = textures.counts.rows_left.load(Relaxed);
            p.said.store(false, Relaxed);
            p.give_up();
            textures.left_out(&t, GRAPHICS);
            assert_eq!((textures.counts.rows_left.load(Relaxed), p.said.load(Relaxed)), (before, false));
        }
    }

    /// A view may name memory by its address and no object of the engine's, as the one does through which a filter reads what it wrote a frame ago.
    #[test]
    fn what_a_view_names_by_its_address_is_found() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let (light, copied) = (0x5000, 0x6000);
        let (at, other) = (0x1_71c8_0000u64, 0x2_0000_0000u64);
        // (The light of the probes: 32 bits a point.)
        let kept = textures.of(light, &words(3, 2048, 208, 1, 4, 42, 1, UNORDERED)).expect("a texture");
        let file = textures.of(copied, &words(3, 64, 64, 1, 1, 28, 1, 0)).expect("a texture");
        textures.made_at(at, light);
        textures.copied(other, copied);
        let shown = |address: u64| textures.shown_at(address).map(|t| t.id);
        assert_eq!([at, other, 0x3_0000_0000].map(shown), [Some(kept.id), Some(file.id), None]);
        // What the engine gave up is not.
        textures.let_go(light, at);
        assert_eq!(shown(at), None);
    }

    /// Without a list or a view that has it, a texture can go and come again; else it stays.
    #[test]
    fn an_old_texture_goes_only_if_nobody_has_it() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let of = words(3, 64, 64, 1, 1, 28, 1, TARGET);
        const OBJECT: usize = 0x1010;
        let tex = textures.of(OBJECT, &of).expect("a texture");
        let id = tex.id;
        assert!(textures.goes_if_nobody_has_it(OBJECT, id).is_none() && textures.get(OBJECT).is_some());
        drop(tex);
        assert!(textures.goes_if_nobody_has_it(OBJECT, id + 1).is_none());
        assert!(textures.goes_if_nobody_has_it(OBJECT, id).is_some_and(|bytes| bytes > 0) && textures.get(OBJECT).is_none());
        assert!(textures.of(OBJECT, &of).is_some_and(|t| t.id != id));
    }

    #[test]
    fn dead_ones_go_only_when_they_are_told_to_and_the_card_is_short() {
        if std::env::var_os(FREE_DEAD).is_none() {
            assert_eq!(frees_dead(), Dead::None);
        }
        assert_eq!([Some("all"), Some(" All "), Some("1"), Some(""), None].map(dead_of), [Some(Dead::All), Some(Dead::All), None, None, None]);
        assert_eq!([Some(" Always"), Some("WATCH"), Some("1"), Some("0"), None].map(pages_of_word), [Some(Pages::Always), Some(Pages::Watch), None, None, None]);
        if std::env::var_os(BY_PAGES).is_none() {
            assert!(!by_pages() && !always() && !watches() && buried_after() >= 600);
        }
        let mib = |used: u64, room: u64| Some([used << 20, room << 20]);
        let wants = |memory, strayed: u64, going: u64| wants_dead(memory, strayed << 20, going << 20, false, false);
        assert!(!wants(mib(9_000, 10_936), 0, 0) && wants(mib(10_369, 10_936), 0, 0));
        // What Windows moved out is wanted as well, and what is on its way back is as good as there.
        assert!(wants(mib(10_100, 10_936), 576, 0) && !wants(mib(10_369, 10_936), 0, 300));
        assert!(wants(mib(11_294, 10_936), 960, 384));
        // Where textures hang on the room: before they are cut (below nought), and before they stop growing (128 MiB). What is on its way back counts.
        let left = |mib: i64| Some(mib << 20);
        assert!(before_detail(left(-1), 0) && before_detail(left(127), 0) && before_detail(left(191), 0) && !before_detail(left(192), 0));
        assert!(!before_detail(left(127), 65 << 20) && !before_detail(None, 0));
        // On a card with 9,100 MiB for the game that is with 1,102 free, on one with 7,075 with 899: with 768 both would have cut them or held them back.
        let free = |room: u64| (BEFORE_DETAIL - super::super::limit::left([room << 20, room << 20])) >> 20;
        assert_eq!([9_100, 7_075].map(free), [1_102, 899]);
        // Nobody knows the card's memory; Windows has no more to promise.
        assert!(wants_dead(None, 0, 0, true, false) && !wants_dead(None, 0, 0, false, false) && wants_dead(mib(1, 9_000), 0, 0, false, true));
    }

    #[test]
    fn a_dead_one_goes_when_the_lists_are_through_and_comes_back_when_it_is_used() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let of = words(3, 256, 256, 1, 1, 28, 1, TARGET);
        let now = 10 * dead_after();
        let objects: Vec<usize> = (0..DEAD_AT_ONCE + 2).map(|n| 0x2_0000 + n * 0x100).collect();
        let ids: Vec<u32> = objects.iter().map(|&o| textures.of(o, &of).expect("a texture")).inspect(|t| t.used.was(1)).map(|t| t.id).collect();
        let note = || {
            let all = textures.all();
            textures.note_dead(Dead::All, &all, &lies(&all), &vec![true; all.len()], now);
        };
        note();
        assert_eq!(textures.counts.dead[0].load(Relaxed), objects.len() as u64);
        // One is written after it was noted: it stays.
        textures.touched(objects[0]).expect("it is there").used.was(now);
        let mut unseen = HashSet::new();
        let (count, bytes) = textures.dead_go(now, |these| unseen = these.clone());
        assert_eq!((count, unseen.len(), unseen.contains(&ids[0])), (DEAD_AT_ONCE, DEAD_AT_ONCE, false));
        assert!(bytes > 0 && textures.get(objects[0]).is_some());
        let gone: Vec<usize> = objects.iter().copied().filter(|&o| textures.get(o).is_none()).collect();
        assert_eq!(gone.len(), DEAD_AT_ONCE);
        // A list may read them however many frames end.
        (0..3 * FRAMES).for_each(|_| textures.frame_with(|_| false, true, |_| {}));
        assert_eq!((textures.given_up(), textures.going.load(Relaxed)), (bytes, bytes));
        textures.frame_with(|_| true, true, |_| {});
        assert_eq!((textures.given_up(), textures.going.load(Relaxed), textures.waiting.load(Relaxed)), (0, 0, 0));
        // Made anew, it is taken for a dead one only after much longer.
        let anew = textures.of(gone[0], &of).expect("another");
        assert!(!ids.contains(&anew.id) && !anew.is_dead() && textures.counts.dead[6].load(Relaxed) == 1);
        anew.used.was(now);
        assert!(!anew.idle(now + dead_after()) && anew.idle(now + 4 * dead_after()));
        assert!(gpu.complaints().is_empty());
    }

    /// With the stricter rule: after one that somebody read none goes any more.
    #[test]
    fn once_a_dead_one_is_read_none_goes_any_more() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let of = words(3, 256, 256, 1, 1, 28, 1, TARGET);
        let now = 10 * dead_after();
        textures.of(0x2_0000, &of).expect("a texture").used.was(1);
        let could = || {
            let all = textures.all();
            textures.note_dead(Dead::All, &all, &lies(&all), &vec![true; all.len()], now);
            textures.dead.lock().unwrap().len()
        };
        WHOLE_ON.set(true);
        assert_eq!(could(), 1);
        textures.counts.buried[2].store(1, Relaxed);
        assert_eq!(could(), 0);
        WHOLE_ON.set(false);
        assert_eq!(could(), 1, "as ever without the switch");
    }

    #[test]
    fn what_shaders_write_of_a_depth_texture_is_there_from_the_start_unless_asked_otherwise() {
        if std::env::var_os(LATE_TWINS).is_none() {
            assert_eq!(twins_wait(), LATE_BY_ITSELF);
        }
    }

    /// Several threads want them at once: they are there once, the slots are told once, and nobody goes on before that. Those of another texture are made while
    /// somebody has the lock.
    #[test]
    fn what_shaders_write_is_made_with_nothing_held_and_shown_once() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let shape = Shape { dimension: 3, width: 64, height: 64, depth: 1, mips: 1, format: 53, samples: 1, flags: DEPTH | UNORDERED };
        let told = Arc::new(AtomicU64::new(0));
        let hears = told.clone();
        textures.on_birth(Box::new(move |object| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            hears.fetch_add(object as u64, Relaxed);
        }));
        let t = textures.make_for(shape, None).expect("a texture");
        let before = t.all_bytes();
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    textures.twin(9, &t);
                    assert_eq!(told.load(Relaxed), 9, "the slots show them");
                });
            }
        });
        assert_eq!((told.load(Relaxed), textures.counts.twins.load(Relaxed)), (9, 1));
        assert!(t.written() && t.all_bytes() > before);
        let other = textures.make_for(shape, None).expect("another");
        let held = textures.twinning.lock().unwrap();
        assert!(textures.make_twins(&other).is_ok_and(|(twins, bytes)| twins[0].is_some() && bytes > 0));
        drop(held);
        assert!(other.lacks_twins() && !other.written(), "it has none until it gets them");
        assert!(gpu.complaints().is_empty());
    }

    /// What shaders write of a depth texture can be made when they do.
    #[test]
    fn what_shaders_write_of_a_depth_texture_can_come_later() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let shape = Shape { dimension: 3, width: 64, height: 64, depth: 1, mips: 1, format: 53, samples: 1, flags: DEPTH | UNORDERED };
        let told = Arc::new(AtomicU64::new(0));
        let hears = told.clone();
        textures.on_birth(Box::new(move |object| drop(hears.fetch_add(object as u64, Relaxed))));
        let t = textures.make_for(shape, None).expect("a texture");
        let before = t.all_bytes();
        assert!(t.lacks_twins() && !t.written() && t.view(None, true).is_none() && t.twins()[0].is_none());
        textures.twin(7, &t);
        textures.twin(7, &t);
        assert_eq!(told.load(Relaxed), 7, "once");
        assert!(!t.lacks_twins() && t.written() && t.view(None, true).is_some() && t.all_bytes() > before);
        // One that shaders do not write has none, and lacks none.
        let t = textures.make_for(Shape { flags: DEPTH, ..shape }, None).expect("a texture");
        assert!(!t.lacks_twins() && !t.written());
    }

    #[test]
    fn a_description_reads_as_the_api_lays_it_out() {
        let d = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE3D,
            Alignment: 65536,
            Width: 64,
            Height: 32,
            DepthOrArraySize: 16,
            MipLevels: 3,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        };
        // SAFETY: 56 bytes of plain data.
        let w: [u32; 14] = unsafe { std::mem::transmute(d) };
        let s = Shape::of(&w);
        assert_eq!((s.dimension, s.width, s.height, s.depth, s.mips, s.format, s.samples, s.flags), (4, 64, 32, 16, 3, 10, 1, 4));
        assert!(s.volume() && s.slices() == 1 && s.drawn());
    }

    /// While one thread makes a texture others find theirs, and the same one if they want it: the first in stays.
    #[test]
    fn a_texture_is_made_for_the_value_it_is_cleared_to() {
        let colour = |format: u32, c: [f32; 4]| [format, c[0].to_bits(), c[1].to_bits(), c[2].to_bits(), c[3].to_bits()];
        let depth = |format: u32, d: f32, s: u32| [format, d.to_bits(), s, 0, 0];
        let of = |v: Option<D3D12_CLEAR_VALUE>| v.map(|v| v.Format.0);
        let red = [1.0, 0.0, 0.0, 1.0];
        // As it is; by a format it can be cast to; as the texture itself; through a typeless one.
        assert_eq!(of(cleared(28, &[29], TARGET, colour(28, red))), Some(28));
        assert_eq!(of(cleared(28, &[29], TARGET, colour(29, red))), Some(29));
        assert_eq!(of(cleared(28, &[], TARGET, colour(0, red))), Some(28));
        assert_eq!(of(cleared(27, &[], TARGET, colour(28, red))), Some(28));
        // The one that stands in for it.
        assert_eq!(of(cleared(28, &[], TARGET, colour(86, red))), Some(28));
        // Another family, no format to draw by, no number, and no target.
        for (format, flags, said) in [(28, TARGET, colour(10, red)), (27, TARGET, colour(27, red)), (27, TARGET, colour(0, red)), (28, TARGET, colour(28, [f32::NAN; 4])), (28, UNORDERED, colour(28, red))] {
            assert_eq!(of(cleared(format, &[], flags, said)), None, "{format} {said:x?}");
        }
        // Depth goes by the texture's own format, whatever is said.
        assert_eq!([19, 39, 44, 53].map(|f| of(cleared(f, &[], DEPTH, depth(40, 0.0, 3)))), [20, 40, 45, 55].map(Some));
        assert_eq!(of(cleared(39, &[], DEPTH, depth(40, 7.0, 0))), None);

        let Some(gpu) = Gpu::get() else { return };
        let t = Textures::new(&gpu.device).expect("textures");
        let shape = |format, flags| Shape { dimension: 3, width: 64, height: 64, depth: 1, mips: 1, format, samples: 1, flags };
        for (format, flags, said) in [(28, TARGET, colour(28, red)), (29, TARGET | UNORDERED, colour(29, red)), (10, TARGET | UNORDERED, colour(10, red)), (20, DEPTH, depth(20, 0.0, 0)), (55, DEPTH | UNORDERED, depth(55, 1.0, 0))] {
            t.make_for(shape(format, flags), Some(said)).unwrap_or_else(|why| panic!("{format}: {why}"));
        }
        assert_eq!((t.counts.cleared.load(Relaxed), t.counts.drawn_into.load(Relaxed)), (5, 5));
        // What does not go with it is left out, and the texture is there.
        t.make_for(shape(28, TARGET), Some(colour(10, red))).expect("a texture");
        assert_eq!(t.counts.cleared.load(Relaxed), 5);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn nobody_waits_while_a_texture_is_made() {
        let Some(gpu) = Gpu::get() else { return };
        let all = Arc::new(Textures::new(&gpu.device).expect("textures"));
        let born = Arc::new(Mutex::new(Vec::new()));
        let told = born.clone();
        all.on_birth(Box::new(move |object| told.lock().unwrap().push(object)));
        let shape = words(3, 64, 64, 1, 1, 10, 1, TARGET);
        let other = all.of(0x1000, &shape).unwrap();
        // (A lock held here would stop this thread for good.)
        let (find, seen) = (all.clone(), Arc::new(Mutex::new(None)));
        let first = seen.clone();
        MEANWHILE.set(Some(Box::new(move || {
            assert_eq!(find.get(0x1000).map(|t| t.id), Some(other.id));
            assert!(find.get(0x2000).is_none());
            *first.lock().unwrap() = find.of(0x2000, &shape);
        })));
        let mine = all.of(0x2000, &shape).unwrap();
        let first = seen.lock().unwrap().take().expect("made meanwhile");
        assert!(Arc::ptr_eq(&mine, &first) && Arc::ptr_eq(&mine, &all.get(0x2000).unwrap()));
        assert_eq!(*born.lock().unwrap(), [0x1000, 0x2000]);
        let c = &all.counts;
        assert_eq!([&c.made, &c.again, &c.released].map(|n| n.load(Relaxed)), [2, 0, 0]);
        // One of another shape is put in its place, and the one before goes with the frames.
        let next = all.of(0x2000, &words(3, 128, 64, 1, 1, 10, 1, TARGET)).unwrap();
        assert!(next.id != first.id && all.given_up() == first.bytes);
        assert_eq!([&c.made, &c.again].map(|n| n.load(Relaxed)), [3, 1]);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    /// The log says how many textures nobody wrote for long, and how much of that is old pictures of the frame's size.
    #[test]
    fn the_log_says_what_nobody_writes_any_more() {
        let Some(gpu) = Gpu::get() else { return };
        let all = Textures::new(&gpu.device).expect("textures");
        let frame = |object: usize, format, flags| all.of(object, &words(3, 1280, 720, 1, 1, format, 1, flags)).expect("a texture");
        let now = 5 * stale::OLD;
        let (old, depth) = (frame(0x100, 28, TARGET), frame(0x200, 39, DEPTH | UNORDERED));
        let map = all.of(0x300, &words(3, 1024, 1024, 1, 1, 28, 1, TARGET)).expect("a texture");
        [&old, &depth, &map].iter().for_each(|t| t.used.was(1));
        (0..8).for_each(|n| frame(0x400 + n, 28, TARGET).used.was(now));
        let line = all.line();
        assert!(line.contains("; 3 with ") && line.contains("1x 1280x720x1 f28 ") && line.contains("; 2 with ") && line.contains(", 0 MiB go first"), "{line}");
        all.put_behind(now);
        assert_eq!([&old, &depth, &map].map(|t| t.used.is_least()), [true, true, false]);
        assert!(!all.line().contains(", 0 MiB go first"));
        old.touch();
        old.used.was(now);
        all.put_behind(now + 1);
        assert_eq!([&old, &depth].map(|t| t.used.is_least()), [false, true]);
        assert!(all.line().contains("; 1 with "));
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    /// Every kind of texture the game draws into, made on the card, with views of every kind made of it: the debug layer has no word
    /// against any (`XIAOHU_NATIVE_D3D_DEBUG=1`), and formats turn out as the views need them.
    #[test]
    fn textures_and_their_views_are_what_the_card_takes() {
        let Some(gpu) = Gpu::get() else { return };
        let all = Textures::new(&gpu.device).expect("textures");
        // SAFETY: heaps of our own; views of live textures.
        unsafe {
            let heap = |ty| -> D3D12_CPU_DESCRIPTOR_HANDLE {
                let h: ID3D12DescriptorHeap =
                    gpu.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: ty, NumDescriptors: 1, ..Default::default() }).expect("heap");
                let at = h.GetCPUDescriptorHandleForHeapStart();
                std::mem::forget(h);
                at
            };
            let (views, targets, depths) = (heap(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV), heap(D3D12_DESCRIPTOR_HEAP_TYPE_RTV), heap(D3D12_DESCRIPTOR_HEAP_TYPE_DSV));
            let cases = [
                (words(3, 256, 256, 1, 1, 10, 1, TARGET | UNORDERED), "a half-float target shaders write"),
                (words(3, 256, 256, 1, 9, 29, 1, TARGET | UNORDERED), "an sRGB target shaders write"),
                (words(3, 256, 256, 1, 1, 91, 1, TARGET), "a BGRA sRGB target"),
                (words(3, 256, 256, 4, 1, 40, 1, DEPTH), "a depth array"),
                (words(3, 256, 256, 1, 1, 20, 1, DEPTH | UNORDERED), "depth with a stencil plane the title says shaders write"),
                (words(3, 256, 256, 1, 1, 55, 1, DEPTH), "16-bit depth"),
                (words(3, 128, 128, 6, 1, 53, 1, DEPTH | UNORDERED), "16-bit depth shaders write"),
                (words(3, 128, 128, 1, 1, 40, 1, DEPTH | UNORDERED), "32-bit depth shaders write"),
                (words(3, 256, 128, 1, 1, 118, 1, DEPTH | UNORDERED), "16-bit depth with stencil shaders write"),
                (words(3, 256, 256, 1, 1, 42, 1, UNORDERED), "whole numbers read as shared exponents"),
                (words(3, 256, 256, 1, 1, 67, 1, TARGET), "shared exponents rendered to"),
                (words(4, 64, 64, 64, 4, 10, 1, UNORDERED), "a volume"),
                (words(3, 256, 256, 6, 3, 26, 1, TARGET | UNORDERED), "a cube"),
                (words(3, 256, 256, 1, 1, 27, 1, TARGET | UNORDERED), "a typeless one"),
                (words(2, 256, 1, 1, 1, 41, 1, UNORDERED), "one dimension"),
                (words(3, 256, 256, 1, 1, 61, 1, TARGET | UNORDERED), "one channel of eight bits"),
                (words(3, 256, 256, 1, 1, 24, 1, TARGET | UNORDERED), "ten bits a channel"),
                (words(3, 256, 256, 1, 1, 10, 4, TARGET), "four samples"),
            ];
            for (n, (w, name)) in cases.iter().enumerate() {
                let t = all.of(0x1000 + n, w).unwrap_or_else(|| panic!("{name}: not made: {:?} {:?}", all.failed.lock().unwrap(), gpu.complaints()));
                assert!(Arc::ptr_eq(&t, &all.of(0x1000 + n, w).unwrap()), "{name}: made twice");
                // (What shaders write in place of a depth texture is made when they first do.)
                all.twin(0x1000 + n, &t);
                // A view of everything needs a format where the texture has none itself.
                let typed = |w: &mut Option<[u32; 10]>, unordered: bool| {
                    if typeless(t.format) && !t.depth() {
                        let mut all = t.whole(unordered);
                        all[0] = 28;
                        *w = Some(all);
                    }
                };
                let mut asked = None;
                typed(&mut asked, false);
                let (d, _) = t.view(asked.as_ref(), false).unwrap_or_else(|| panic!("{name}: no shader view"));
                gpu.device.CreateShaderResourceView(&t.resource, Some(&as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&d)), views);
                for cast in t.casts.iter().copied() {
                    let mut asked = t.whole(false);
                    asked[0] = cast;
                    let (d, _) = t.view(Some(&asked), false).unwrap_or_else(|| panic!("{name}: no view as {cast}"));
                    gpu.device.CreateShaderResourceView(&t.resource, Some(&as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&d)), views);
                }
                if t.written() {
                    let mut asked = None;
                    typed(&mut asked, true);
                    let (d, _) = t.view(asked.as_ref(), true).unwrap_or_else(|| panic!("{name}: no unordered view"));
                    gpu.device.CreateUnorderedAccessView(t.viewed(true, 0), None, Some(&as_desc::<D3D12_UNORDERED_ACCESS_VIEW_DESC, 10>(&d)), views);
                } else {
                    assert!(t.view(None, true).is_none(), "{name}");
                }
                if t.flags & TARGET != 0 {
                    let mut asked = None;
                    if t.format == 27 {
                        asked = Some([28, 4, 0, 0, 0, 0]);
                    }
                    let (d, _) = t.target_view(asked.as_ref(), false).unwrap_or_else(|| panic!("{name}: no target view"));
                    gpu.device.CreateRenderTargetView(&t.resource, Some(&as_desc::<D3D12_RENDER_TARGET_VIEW_DESC, 6>(&d)), targets);
                }
                if t.flags & DEPTH != 0 {
                    let (d, _) = t.target_view(None, true).unwrap_or_else(|| panic!("{name}: no depth view"));
                    gpu.device.CreateDepthStencilView(&t.resource, Some(&as_desc::<D3D12_DEPTH_STENCIL_VIEW_DESC, 6>(&d)), depths);
                }
                let said = gpu.complaints();
                assert!(said.is_empty(), "{name}: {:?} casts {:?}: {}", t.format, t.casts, said.join(" | "));
            }
            // The stencil plane, named by its format alone.
            let t = all.of(0x1004, &cases[4].0).unwrap();
            let mut stencil = t.whole(false);
            stencil[0] = 22;
            let (d, part) = t.view(Some(&stencil), false).expect("the stencil plane");
            assert_eq!((d[0], d[6], part.plane, t.planes), (22, 1, 1, 2));
            gpu.device.CreateShaderResourceView(&t.resource, Some(&as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&d)), views);
            // The engine's 16-bit depth with stencil: compute programs write its halves as 16-bit numbers and as bytes, others read the
            // stencil as bytes, in red.
            let (n, _) = cases.iter().enumerate().find(|(_, c)| c.0[8] == 118).expect("a case");
            let t = all.of(0x1000 + n, &cases[n].0).unwrap();
            for (asked, plane, is, dimension) in [(56, 0, 41, 4), (62, 1, 62, 4), (62, 0, 62, 4), (62, 1, 62, 5)] {
                let asked = if dimension == 4 { [asked, 4, 0, plane, 0, 0, 0, 0, 0, 0] } else { [asked, 5, 0, 0, 1, plane, 0, 0, 0, 0] };
                let (d, part) = t.view(Some(&asked), true).expect("a half shaders write");
                assert_eq!((d[0], part.plane, d[if dimension == 4 { 3 } else { 5 }]), (is, u32::from(is == 62), 0));
                let of = t.viewed(true, part.plane);
                gpu.device.CreateUnorderedAccessView(of, None, Some(&as_desc::<D3D12_UNORDERED_ACCESS_VIEW_DESC, 10>(&d)), views);
            }
            let mut asked = t.whole(false);
            (asked[0], asked[6]) = (62, 1);
            let (d, part) = t.view(Some(&asked), false).expect("the stencil as bytes");
            assert_eq!((d[0], d[2] & 0xfff, d[6], part.plane), (22, 0o5441, 1, 1));
            gpu.device.CreateShaderResourceView(&t.resource, Some(&as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&d)), views);
            let said = gpu.complaints();
            assert!(said.is_empty(), "{}", said.join(" | "));
            gpu.device.GetDeviceRemovedReason().expect("every view was one the card takes");
        }
        // An address used again with another shape is another texture; a released one goes.
        let first = all.of(0x1000, &cases_first()).unwrap();
        let other = all.of(0x1000, &words(3, 128, 128, 1, 1, 10, 1, TARGET)).unwrap();
        assert_ne!(first.id, other.id);
        // (Word of the first one that comes late does not take the second away.)
        all.released(0x1000, first.id);
        assert_eq!(all.get(0x1000).map(|t| t.id), Some(other.id));
        all.released(0x1000, other.id);
        assert!(all.get(0x1000).is_none());
        assert_eq!((all.counts.again.load(Relaxed), all.counts.released.load(Relaxed), all.counts.failed.load(Relaxed)), (1, 1, 0));
        println!("{}", all.line());
    }

    fn cases_first() -> [u32; 14] {
        words(3, 256, 256, 1, 1, 10, 1, TARGET | UNORDERED)
    }

    /// Simulates the demotion race: `goes_first()` marks `least`, a draw thread calls `again()` before
    /// `SetResidencyPriority(MINIMUM)` lands, leaving `again() == false` so `touch()` alone would skip restoration.
    #[test]
    fn stale_rescue_restores_after_race_with_demote() {
        let used = stale::Used::now();
        assert!(used.goes_first());
        assert!(used.again());
        assert!(!used.is_least());
        assert!(!used.again());
        if std::env::var_os("XIAOHU_NATIVE_STALE_RESCUE").is_none() {
            assert!(rescues_demoted());
        }
    }

    #[test]
    fn what_the_window_shows_in_turn_is_one_texture() {
        let Some(gpu) = Gpu::get() else { return };
        let all = Textures::new(&gpu.device).expect("textures");
        let told = Arc::new(Mutex::new(Vec::new()));
        let hears = told.clone();
        all.on_sharing(Box::new(move |object, old_id| hears.lock().unwrap().push((object, old_id))));
        let shown = words(3, 512, 512, 1, 1, 28, 1, TARGET | UNORDERED);
        let ids = || [1usize, 2, 3].map(|o| all.get(o).map_or(0, |t| t.id));
        assert!(!all.share(1, 2), "neither is there");
        let [first, second] = [1, 2].map(|o| all.of(o, &shown).unwrap());
        let one = first.all_bytes();
        assert_eq!(all.bytes_there(), 2 * one);
        assert!(all.share(1, 2) && !all.share(1, 2) && !all.share(2, 1));
        assert_eq!((ids(), all.bytes_there(), told.lock().unwrap().clone()), ([second.id, second.id, 0], one, vec![(1, first.id)]));
        assert!([1, 2].iter().all(|&o| all.of(o, &shown).is_some_and(|t| t.id == second.id)));
        all.let_go(1, 0);
        assert_eq!(ids(), [0, second.id, 0]);
        assert_eq!(all.bytes_there(), one);
        let small = all.of(3, &words(3, 256, 256, 1, 1, 28, 1, TARGET | UNORDERED)).unwrap();
        assert!(!all.share(2, 3));
        assert_ne!(small.id, second.id);
        let depths = [4, 5].map(|o| all.of(o, &words(3, 512, 512, 1, 1, 20, 1, DEPTH)).unwrap().id);
        assert!(!all.share(4, 5) && depths[0] != depths[1]);
        assert!(all.line().contains("1 shown in turn share one texture"), "{}", all.line());
    }

    #[test]
    fn making_targets_records_slow_on_targets() {
        let Some(gpu) = Gpu::get() else { return };
        let before = slow::sums()[On::Targets as usize];
        let all = Textures::new(&gpu.device).expect("textures");
        let rt = words(3, 128, 128, 1, 1, 28, 1, TARGET);
        let depth = words(3, 128, 128, 1, 1, 53, 1, DEPTH | UNORDERED);
        assert!(all.of(0x1000, &rt).is_some());
        let d = all.of(0x2000, &depth).expect("a depth target");
        all.twin(0x2000, &d);
        assert!(slow::sums()[On::Targets as usize] > before, "making targets is timed");
    }

    #[test]
    fn committed_mirror_targets_are_remembered_pre_made_claimed_and_dropped_safely() {
        let Some(gpu) = Gpu::get() else { return };
        let dir = std::env::temp_dir().join(format!("xiaohu-mirror-ahead-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(mirror_ahead::FILE);
        let rt = words(3, 512, 256, 1, 1, 28, 1, TARGET | UNORDERED);
        let ds = words(3, 512, 256, 1, 1, 53, 1, DEPTH | UNORDERED);

        // Run 1: mirror pass creates an RT and a depth target + twin, then saves `mirror-targets.bin`.
        let run1 = Textures::new(&gpu.device).expect("textures").with_mirror_ahead(path.clone());
        assert!(!run1.wants_mirror_ahead());
        crate::engine::order::set_test_mirror(true);
        let r1 = run1.of(0x1000, &rt).expect("rt");
        let d1 = run1.of(0x2000, &ds).expect("ds");
        run1.twin(0x2000, &d1);
        crate::engine::order::set_test_mirror(false);
        assert!(r1.bytes > 0 && d1.twins()[0].is_some());
        run1.mirror_ahead.as_ref().expect("ahead").save_now().expect("saved");

        // Run 2: loads saved specs, matches unborn objects, pre-makes committed targets + twin on the shelf.
        let run2 = Textures::new(&gpu.device).expect("textures").with_mirror_ahead(path.clone());
        assert!(run2.wants_mirror_ahead());
        let ahead2 = run2.mirror_ahead.as_ref().expect("ahead");
        let o_rt = resources::tests::plain(rt, 0x1_0000);
        let o_ds = resources::tests::plain(ds, 0x2_0000);
        run2.made_at(0x1_0000, o_rt);
        run2.made_at(0x2_0000, o_ds);
        let plan = ahead2.plan(|o| run2.get(o).is_some());
        assert_eq!(plan.len(), 2);
        for (key, with_twins) in plan {
            let tex = run2.make_one_mirror_ahead(key, with_twins).expect("pre-made");
            assert!(ahead2.push(key, tex));
        }
        assert_eq!(ahead2.stats(), [2, 0, 2, 0]);

        // Non-mirror draws do not steal from the mirror shelf.
        let other = run2.of(0x3000, &rt).expect("other");
        assert!(other.bytes > 0 && ahead2.stats() == [2, 0, 2, 0]);

        // Mirror pass claims both pre-made targets without new CreateCommittedResource3 calls; twin is already present.
        let drawn_before = run2.counts.drawn_into.load(Relaxed);
        let twins_before = run2.counts.twins.load(Relaxed);
        crate::engine::order::set_test_mirror(true);
        let claimed_rt = run2.of(o_rt, &rt).expect("claimed rt");
        let claimed_ds = run2.of(o_ds, &ds).expect("claimed ds");
        run2.twin(o_ds, &claimed_ds);
        crate::engine::order::set_test_mirror(false);
        assert_eq!((run2.counts.drawn_into.load(Relaxed), run2.counts.twins.load(Relaxed)), (drawn_before, twins_before));
        assert!(claimed_rt.bytes > 0 && claimed_ds.twins()[0].is_some());
        assert_eq!(ahead2.stats(), [2, 2, 0, 0]);

        // Unused pre-made targets drop immediately on pressure/reset with zero GPU wait.
        let run3 = Textures::new(&gpu.device).expect("textures").with_mirror_ahead(path);
        let ahead3 = run3.mirror_ahead.as_ref().expect("ahead");
        let key_rt = MirrorKey { shape: Shape::of(&rt), clear: None };
        let tex = run3.make_one_mirror_ahead(key_rt, false).expect("pre-made");
        assert!(ahead3.push(key_rt, tex));
        assert_eq!(ahead3.stats(), [1, 0, 1, 0]);
        ahead3.drop_shelf("test pressure");
        assert_eq!(ahead3.stats(), [1, 0, 0, 1]);
        assert!(run3.line().contains("; mirror ahead: 1 made ("), "{}", run3.line());
        let _ = std::fs::remove_dir_all(&dir);
        assert!(gpu.complaints().is_empty());
    }

    #[test]
    fn narrow_casts_helpers_classify_formats_and_twins() {
        for f in [2, 6, 10, 11, 16, 24, 26, 28, 29, 34, 35, 41, 49, 54, 56, 61, 87, 88, 91, 93] {
            assert!(is_unorm_or_float(f), "{f}");
        }
        // Integer, SNORM, typeless, and depth formats are never narrowed.
        for f in [1, 3, 4, 12, 13, 14, 17, 19, 20, 25, 27, 30, 31, 32, 36, 37, 38, 39, 42, 43, 50, 51, 52, 53, 57, 62, 67] {
            assert!(!is_unorm_or_float(f), "{f}");
        }
        assert_eq!([28, 29, 87, 91, 88, 93, 10, 34, 42].map(srgb_twin), [Some(29), Some(28), Some(91), Some(87), Some(93), Some(88), None, None, None]);
    }

    #[test]
    fn narrow_casts_saving_respects_own_switch() {
        assert_eq!([true, false].map(|by| narrow_casts_wanted(None, || by)), [true, false]);
        assert_eq!([true, false].map(|by| narrow_casts_wanted(Some(" "), || by)), [true, false]);
        for off in ["0", "off", "false", "no"] {
            assert!(!narrow_casts_wanted(Some(off), || unreachable!()), "{off}");
        }
        for on in ["1", " On ", "true", "yes"] {
            assert!(narrow_casts_wanted(Some(on), || unreachable!()), "{on}");
        }
    }

    #[test]
    fn narrow_casts_keeps_srgb_and_widens_cleanly_on_missing_cast() {
        let Some(gpu) = Gpu::get() else { return };
        let all = Textures::new(&gpu.device).expect("textures");
        let prev = NARROW_CASTS.replace(true);
        struct Reset(bool);
        impl Drop for Reset {
            fn drop(&mut self) {
                NARROW_CASTS.set(self.0);
            }
        }
        let _reset = Reset(prev);

        // 1. UNORM sRGB G-buffer target (engine 29, RT|UAV -> made as 28): keeps ONLY [29], drops UINT/SNORM/SINT.
        let gbuf0 = words(3, 64, 64, 1, 1, 29, 1, TARGET | UNORDERED);
        let t0 = all.of(0x9001, &gbuf0).expect("gbuf0");
        assert_eq!((t0.format, t0.casts.as_slice(), t0.narrowed), (28, &[29][..], true));
        assert_eq!(t0.view_format(29, false, 0), Some(29));
        assert_eq!(t0.view_format(28, true, 0), Some(28));
        assert_eq!(t0.view_format(30, false, 0), None);
        assert!(t0.missing_cast(30, false));
        assert!(!t0.missing_cast(29, false));

        // 2. FLOAT motion-vector target (34, RT|UAV) & HDR target (10, RT|UAV): drops all cross-class casts -> [].
        let mv = words(3, 64, 64, 1, 1, 34, 1, TARGET | UNORDERED);
        let t_mv = all.of(0x9002, &mv).expect("mv");
        assert_eq!((t_mv.format, t_mv.casts.as_slice(), t_mv.narrowed), (34, &[][..], true));
        assert!(t_mv.missing_cast(36, false));
        let hdr = words(3, 64, 64, 1, 1, 10, 1, TARGET | UNORDERED);
        let t_hdr = all.of(0x9003, &hdr).expect("hdr");
        assert_eq!((t_hdr.format, t_hdr.casts.as_slice(), t_hdr.narrowed), (10, &[][..], true));

        // 3. UAV-only (no TARGET) and integer R32_UINT (42) targets are NOT narrowed.
        let uav_only = words(3, 64, 64, 1, 1, 28, 1, UNORDERED);
        let t_uav = all.of(0x9004, &uav_only).expect("uav_only");
        assert!(!t_uav.narrowed && t_uav.casts.contains(&30));
        let uint_rt = words(3, 64, 64, 1, 1, 42, 1, TARGET | UNORDERED);
        let t_uint = all.of(0x9005, &uint_rt).expect("uint_rt");
        assert!(!t_uint.narrowed && t_uint.casts.contains(&67));

        // 4. Proactive note_cast on an unborn object creates it with full casts on first birth.
        let unborn_w = words(3, 64, 64, 1, 1, 28, 1, TARGET | UNORDERED);
        all.note_cast(0x9006, &unborn_w, 30, false);
        let t_pre = all.of(0x9006, &unborn_w).expect("pre-widened");
        assert!(!t_pre.narrowed && t_pre.casts.contains(&30));

        // 5. Runtime widen on an already-born narrowed target remakes it with full casts and creates a valid D3D12 UINT view.
        let widened = all.widen(0x9001, &t0, 30).expect("widened");
        assert!(!widened.narrowed && widened.id != t0.id && widened.casts.contains(&30));
        assert_eq!(all.counts.widened.load(Relaxed), 1);
        assert!(Arc::ptr_eq(&all.get(0x9001).unwrap(), &widened));
        let mut ask_uint = widened.whole(false);
        ask_uint[0] = 30;
        let (view_words, _) = widened.view(Some(&ask_uint), false).expect("UINT view after widen");
        unsafe {
            let h: ID3D12DescriptorHeap = gpu.device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1,
                ..Default::default()
            }).unwrap();
            gpu.device.CreateShaderResourceView(&widened.resource, Some(&as_desc::<D3D12_SHADER_RESOURCE_VIEW_DESC, 10>(&view_words)), h.GetCPUDescriptorHandleForHeapStart());
            gpu.device.GetDeviceRemovedReason().expect("no removed device");
        }
        // Verify widen enqueued both a live-texel copy pair and a persistent descriptor rebind.
        assert!(all.has_widen_copies() && all.has_widen_rebinds());
        let copies = all.take_widen_copies();
        assert_eq!(copies.len(), 1);
        assert!(Arc::ptr_eq(&copies[0].0, &t0) && Arc::ptr_eq(&copies[0].1, &widened));
        assert!(!all.has_widen_copies());
        let rebinds = all.take_widen_rebinds();
        assert_eq!(rebinds.len(), 1);
        assert!(Arc::ptr_eq(rebinds.get(&t0.id).unwrap(), &widened));
        assert!(!all.has_widen_rebinds());

        // 6. Row-major (`in_place`) targets are never narrowed (no hardware DCC, preserves in_place metadata).
        let mut row_major = words(3, 64, 64, 1, 1, 28, 1, TARGET | UNORDERED);
        row_major[11] = 1;
        let t_rm = all.of(0x9007, &row_major).expect("row_major");
        assert!(!t_rm.narrowed && t_rm.casts.contains(&30));

        // 7. Widening a `share()`-aliased target updates every object pointing to `old.id` and preserves `shared`.
        let shared_w = words(3, 64, 64, 1, 1, 28, 1, TARGET);
        let sa = all.of(0x9008, &shared_w).expect("shared_a");
        let sb = all.of(0x9009, &shared_w).expect("shared_b");
        assert!(sa.narrowed && sb.narrowed && all.share(0x9008, 0x9009));
        let before_w = all.get(0x9008).unwrap();
        assert!(Arc::ptr_eq(&before_w, &all.get(0x9009).unwrap()) && before_w.shared.load(Relaxed));
        let wide_s = all.widen(0x9008, &before_w, 30).expect("widened_shared");
        assert!(Arc::ptr_eq(&all.get(0x9008).unwrap(), &wide_s));
        assert!(Arc::ptr_eq(&all.get(0x9009).unwrap(), &wide_s));
        assert!(wide_s.shared.load(Relaxed));
        let _ = all.take_widen_copies();
        let _ = all.take_widen_rebinds();

        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn live_table_shards_distribute_keys_and_support_two_shard_swaps() {
        for (sharded, turns) in [(false, false), (true, false), (true, true)] {
            let table: LiveTable<u32> = LiveTable::new(sharded, turns);
            assert_eq!(table.shards.len(), if sharded { 32 } else { 1 });
            assert!(align_of::<LiveShard<u32>>() >= 64);
            let keys: Vec<usize> = (0..256).map(|i| 0x1_0000_0000 + i * 0x100).collect();
            for (n, &k) in keys.iter().enumerate() {
                table.with_write(k, |m| {
                    m.insert(k, n as u32);
                });
            }
            if sharded {
                let used = table.shards.iter().filter(|s| !s.0.read().unwrap().is_empty()).count();
                assert!(used >= 24, "expected keys spread across shards, got {used}");
            }
            for (n, &k) in keys.iter().enumerate() {
                assert_eq!(table.with_read(k, |m| m.get(&k).copied()), Some(n as u32));
            }
            // Two-shard swap in both shard index orders and same-shard order.
            let (a, b) = (keys[0], keys[1]);
            table.with_two_writes(a, b, |ma, mb| {
                let vb = mb.as_deref().unwrap_or(ma)[&b];
                ma.insert(a, vb);
            });
            assert_eq!(table.with_read(a, |m| m.get(&a).copied()), Some(1));
            table.with_two_writes(b, a, |mb, ma| {
                let va = ma.as_deref().unwrap_or(mb)[&a];
                mb.insert(b, va + 10);
            });
            assert_eq!(table.with_read(b, |m| m.get(&b).copied()), Some(11));
            let mut total = 0usize;
            table.for_each_shard(|m| total += m.len());
            assert_eq!(total, keys.len());
        }
    }

    #[test]
    fn proactive_dead_lazy_uav_and_census_switches_are_off_by_default_and_reclaim_correctly() {
        if std::env::var_os(PROACTIVE_DEAD).is_none() {
            assert!(!proactive_dead());
        }
        if std::env::var_os(LAZY_UAV).is_none() {
            assert!(!lazy_uav_birth());
        }
        if std::env::var_os(CENSUS).is_none() {
            assert!(!census_on());
        }
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let desc = words(3, 512, 512, 1, 1, 28, 1, TARGET | UNORDERED);

        // Create two targets: one really written, one never written.
        let obj_written = 0x2_1000;
        let obj_unwritten = 0x2_2000;
        let t_w = textures.of(obj_written, &desc).expect("written target");
        t_w.mark_written();
        let t_u = textures.of(obj_unwritten, &desc).expect("unwritten target");
        assert!(t_w.was_written() && !t_u.was_written());

        // Census reports both targets and flags the unwritten one as NEVER.
        struct Reset(bool, bool, bool);
        impl Drop for Reset {
            fn drop(&mut self) {
                PROACTIVE_ON.set(self.0);
                LAZY_UAV_ON.set(self.1);
                CENSUS_ON.set(self.2);
            }
        }
        let _reset = Reset(PROACTIVE_ON.replace(false), LAZY_UAV_ON.replace(true), CENSUS_ON.replace(true));
        let census = textures.census_line();
        assert!(census.contains("1 never-written") && census.contains("NEVER") && census.contains("w1"), "{census}");

        // Under LAZY_UAV_BIRTH, after UNWRITTEN_AFTER idle frames only the unwritten target is queued and reclaimed.
        let now = t_u.used.last().saturating_add(UNWRITTEN_AFTER + 10);
        let all = textures.all();
        let l = lies(&all);
        let over = vec![false; all.len()];
        textures.note_dead(Dead::None, &all, &l, &over, now);
        let (freed_n, freed_bytes) = textures.dead_go(now, |_| {});
        assert_eq!(freed_n, 1);
        assert!(freed_bytes > 0);
        assert!(textures.get(obj_written).is_some(), "written target must stay");
        assert!(textures.get(obj_unwritten).is_none(), "never-written target must be reclaimed");
        assert!(textures.unwritten_line().contains("1 freed"), "{}", textures.unwritten_line());

        // Proactive switch enables proactive wants_dead_now and shorter dead_after threshold.
        PROACTIVE_ON.set(true);
        assert!(textures.wants_dead_now());
        assert_eq!(dead_after(), PROACTIVE_AFTER);
        assert_eq!(buried_after(), PROACTIVE_AFTER);
    }
}
