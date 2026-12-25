//! Draws nobody would see are left out: the part `unseen` of the brain
//! (`XIAOHU_BRAIN_PARTS`), off unless it is named there.
//!
//! Licensed under GPL-3.0-or-later.
//!
//! What it goes by is what the card itself found when it last drew the same
//! object, not a guess of ours about boxes: the title's own culling has already
//! tested the box of every mesh group against this frame's depth, and what is
//! left and still leaves no sample (`crate::vis_audit`) passed that test.
//!
//! **The name of an object** ([`begins`]): the render phase, the title's
//! pipeline, its mesh program, the address of the geometry that program reads,
//! and the place of the viewport. The addresses of the arguments change from
//! frame to frame, these should not. Two draws of one name in a frame cannot be
//! told apart: neither is left out ([`SEVERAL`]).
//!
//! **What happens to a draw.** Now and then it stands in an occlusion query of
//! ours: a look. When [`NEEDED`] looks in a row found mesh groups and no sample,
//! the object counts as unseen. From then on it is drawn and looked at in one
//! frame of a few ([`periods`]), and in those between it is sent with a count
//! ([`Draw::count`]) that the card reads: the samples of the last look. None:
//! nothing runs, not even the mesh program. The processor takes no part in
//! that: from the frame behind the look that saw it, it is drawn again, some
//! three frames before the processor hears of it.
//!
//! So something can come into view up to `period - 1` frames late. Against that:
//! - an object whose arguments were empty in a look (the title's culling hid all
//!   of it) is not unseen but unknown: what comes out from behind a wall or into
//!   the picture is drawn at once;
//! - one that was not recorded for a frame is unknown too;
//! - in a cutscene, a menu, Photo Mode, behind a cut and in a fast swing nothing
//!   is left out and all is forgotten (`crate::guard`);
//! - the main view is looked at more often when it moves, and left alone at
//!   speed;
//! - geometry that the depth prepass draws as well is not left out of the
//!   g-buffer: its depth without its colours would be a hole ([`PREPASS`]).
//!
//! Never left out: a draw whose programs write anywhere else, one whose pipeline
//! changes the stencil where its test fails ([`CLEARS_STENCIL`]), one in a query
//! of the title's. Any other draw without a sample changes no target, so whoever
//! reads the shadow map or the g-buffer reads the same.
//!
//! **The proof** (`XIAOHU_UNSEEN_CHECK=1`): everything is drawn, and each draw
//! that would have been left out is looked at too. The log says how many of them
//! would have been seen, and by how many samples ([`report`]).
//!
//! Nothing waits. The counts are written where a list closes and read by lists
//! of later frames, that is of other submissions, before which the card ends
//! everything of the earlier ones; the processor reads them when the list has
//! landed.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

use crate::host::{FastMap, HostList};
use crate::pipeline::host::HostPipeline;

/// Looks in a row without a sample before an object counts as unseen.
const NEEDED: u8 = 4;
/// Frames between the looks at something that is seen, and at something that
/// may be on its way to being unseen.
const PROBE: u32 = 8;
const AGAIN: u32 = 2;
/// Two draws of one name in a frame: the name is left alone for so many.
const SEVERAL: u32 = 300;
/// Geometry of the depth prepass counts as that for so many frames.
const PREPASS: u32 = 60;
/// A name not drawn for so many frames is dropped.
const KEPT: u32 = 240;
/// Looks a chunk of queries holds.
const CHUNK: usize = 128;
/// Chunks a list may take; what comes behind them is drawn as made.
const CHUNKS_MOST: usize = 16;
/// Blocks of [`CHUNK`] counts in the ring the card reads: 4 MiB, many frames of
/// them.
const BLOCKS: u64 = 4096;

// ---------------------------------------------------------------- the switches

/// Whether the part was named at the start. The names of the render phases are
/// placed then (`render_phases` in the application's hooks), so it can be turned
/// off and on later, but not brought in.
pub fn configured() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let named = crate::brain::names_unseen();
        if named && crate::vis_audit::configured() {
            tracing::warn!(
                "unseen: XIAOHU_VIS_AUDIT counts the draws in this run, and a list has room for one such query: nothing \
                 is left out"
            );
            return false;
        }
        named
    })
}

const SHADOWS: u8 = 1;
const MAIN: u8 = 2;
const UNREAD: u8 = u8::MAX;
/// Where draws are left out.
static WHERE: AtomicU8 = AtomicU8::new(UNREAD);
/// Everything is drawn and the misses are counted.
static CHECK: AtomicU8 = AtomicU8::new(UNREAD);
/// The queries or the ring could not be made.
static FAILED: AtomicBool = AtomicBool::new(false);

fn parse_where(text: &str) -> Option<u8> {
    match xiaohu_core::switch::unquoted(text).trim() {
        "shadows" => Some(SHADOWS),
        "main" => Some(MAIN),
        "all" => Some(SHADOWS | MAIN),
        _ => None,
    }
}

fn said(names: [&str; 2]) -> Option<String> {
    names
        .into_iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()))
}

fn areas() -> u8 {
    let now = WHERE.load(Relaxed);
    if now != UNREAD {
        return now;
    }
    let read = said(["XIAOHU_UNSEEN_WHERE", "VICTORY_UNSEEN_WHERE"]).map_or(SHADOWS, |text| {
        parse_where(&text).unwrap_or_else(|| {
            tracing::warn!(
                "XIAOHU_UNSEEN_WHERE: {text:?} is none of shadows, main and all; shadows"
            );
            SHADOWS
        })
    });
    let _ = WHERE.compare_exchange(UNREAD, read, Relaxed, Relaxed);
    WHERE.load(Relaxed)
}

fn checks() -> bool {
    let now = CHECK.load(Relaxed);
    if now != UNREAD {
        return now != 0;
    }
    let read = said(["XIAOHU_UNSEEN_CHECK", "VICTORY_UNSEEN_CHECK"])
        .and_then(|text| xiaohu_core::switch::on_off(xiaohu_core::switch::unquoted(&text)))
        .unwrap_or(false);
    let _ = CHECK.compare_exchange(UNREAD, u8::from(read), Relaxed, Relaxed);
    CHECK.load(Relaxed) == 1
}

/// A step of the frame plan (`crate::frameplan`): `unseen_check=1|0` and
/// `unseen_where=shadows|main|all`. False: not known, or the part was not named
/// at the start.
pub(crate) fn ask_word(what: &str, value: &str) -> bool {
    if !configured() {
        return false;
    }
    match what {
        "unseen_check" => {
            let Some(on) = xiaohu_core::switch::on_off(value) else {
                return false;
            };
            CHECK.store(u8::from(on), Relaxed);
        }
        "unseen_where" => {
            let Some(areas) = parse_where(value) else {
                return false;
            };
            WHERE.store(areas, Relaxed);
        }
        _ => return false,
    }
    true
}

// ------------------------------------------------------------------ the frame

/// What holds for the draws recorded now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Now {
    /// `crate::turns`' number of the frame.
    frame: u32,
    /// By [`Area`]: an unseen object is drawn in one frame of so many; 0: the
    /// area is left alone.
    periods: [u8; 2],
    check: bool,
}

const RUNS: u64 = 1 << 63;

impl Now {
    const fn pack(self) -> u64 {
        RUNS | self.frame as u64
            | ((self.periods[0] as u64) << 32)
            | ((self.periods[1] as u64) << 40)
            | ((self.check as u64) << 48)
    }

    const fn unpack(word: u64) -> Option<Self> {
        if word & RUNS == 0 {
            return None;
        }
        Some(Self {
            frame: word as u32,
            periods: [(word >> 32) as u8, (word >> 40) as u8],
            check: word & (1 << 48) != 0,
        })
    }
}

/// [`Now::pack`]; 0: every draw is the title's own.
static NOW: AtomicU64 = AtomicU64::new(0);

/// Whether draws recorded now are asked about.
#[inline(always)]
pub(crate) fn now() -> bool {
    NOW.load(Relaxed) != 0
}

/// In one frame of how many an unseen object is drawn, in the shadow maps and in
/// the main view. What the sun does not see stays unseen however the camera
/// moves; what the camera does not see changes with it.
fn periods(moment: Option<crate::moment::Moment>, areas: u8) -> [u8; 2] {
    let Some(m) = moment.filter(|m| m.playing && !m.cinematic && !m.jumped) else {
        return [0; 2];
    };
    let shadows = if m.speed > 12.0 { 2 } else { 4 };
    let main = if m.speed > 12.0 || m.turn > 120.0 {
        0
    } else if m.speed < 0.2 && m.turn < 1.0 {
        4
    } else {
        2
    };
    [
        if areas & SHADOWS != 0 { shadows } else { 0 },
        if areas & MAIN != 0 { main } else { 0 },
    ]
}

/// The title's render thread begins frame `begun`, behind the brain's decision
/// (`crate::turns::frame_begins`).
pub(crate) fn frame_begins(begun: u64) {
    if !configured() {
        return;
    }
    let frame = begun as u32;
    let open = crate::brain::unseen()
        && !FAILED.load(Relaxed)
        && crate::moment::guard() == Some(0)
        && !crate::turns::full_rate();
    let periods = if open {
        periods(crate::moment::now(), areas())
    } else {
        [0; 2]
    };
    let word = if periods == [0; 2] {
        0
    } else {
        Now {
            frame,
            periods,
            check: checks(),
        }
        .pack()
    };
    NOW.store(word, Relaxed);
    if word != 0 && !checks() {
        // For those who judge the picture and the cutscenes.
        crate::brain_marks::set_on(begun);
    }
    FRAMES[usize::from(word == 0)].fetch_add(1, Relaxed);
    // One shard a frame, on this thread: some microseconds.
    let mut tracks = shard(frame as usize);
    if let Some(tracks) = tracks.as_mut() {
        tracks.retain(|_, t| frame.saturating_sub(t.frame) < KEPT);
    }
}

// ------------------------------------------------------------ what is remembered

/// The two that are told apart in what may be done and in the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Area {
    Shadows = 0,
    Main = 1,
}

impl Area {
    /// By the number of the title's render phase.
    const fn of(phase: u32) -> Option<Self> {
        match phase {
            21..=26 => Some(Self::Shadows),
            13 | 14 | 67..=77 | 79 => Some(Self::Main),
            _ => None,
        }
    }

    /// Frames an object may be away before it is a new one. (Not every shadow
    /// map is made in every frame.)
    const fn gap(self) -> u32 {
        match self {
            Self::Shadows => 4,
            Self::Main => 1,
        }
    }

    /// What a mesh group costs the card at most, in microseconds, by the count
    /// of 25 Dec 2026 (RTX 4070, 1120x624): the time of the unseen draws over
    /// their groups.
    const fn group_us(self) -> f64 {
        match self {
            Self::Shadows => 0.16,
            Self::Main => 0.53,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Shadows => "shadow maps",
            Self::Main => "main view",
        }
    }
}

const DEPTH_PREPASS: u32 = 65;

/// The number in a phase's name ("phase 67: g-buffer, opaque").
fn phase_number(name: &str) -> Option<u32> {
    name.strip_prefix("phase ")?
        .split(':')
        .next()?
        .trim()
        .parse()
        .ok()
}

/// The last look at an object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Look {
    frame: u32,
    turn: u32,
    /// Its place in the ring ([`offset`]).
    at: u64,
    /// Draws sent with its result since.
    left: u8,
}

/// The last look that has landed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Landed {
    frame: u32,
    unseen: bool,
    groups: u32,
}

/// One object.
#[derive(Clone, Copy, Debug, Default)]
struct Track {
    /// The last frame it was drawn in.
    frame: u32,
    /// Counts those frames.
    turn: u32,
    /// Looks from before this frame say nothing any more.
    since: u32,
    /// Its name is left alone until this frame.
    several: u32,
    /// Looks in a row that found groups and no sample.
    unseen: u8,
    look: Option<Look>,
    landed: Option<Landed>,
}

/// What a draw is to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Want {
    AsMade,
    /// Drawn and looked at; `statistics`: also whether it had anything to draw.
    /// `before`: the look before it and how many draws went by its result.
    Look {
        statistics: bool,
        before: Option<(u32, u8)>,
    },
    /// Drawn if the last look, that of `frame`, saw something.
    ByLook {
        at: u64,
        frame: u32,
    },
}

impl Track {
    fn forget(&mut self, frame: u32) {
        self.since = frame;
        self.unseen = 0;
        self.look = None;
        self.landed = None;
    }

    /// The object `name` is drawn in `frame`; unseen, in one frame of `period`.
    fn draw(&mut self, name: u64, frame: u32, area: Area, period: u8) -> Want {
        if self.frame == frame {
            self.several = frame.saturating_add(SEVERAL);
            self.forget(frame);
            return Want::AsMade;
        }
        if self.frame == 0 || frame.saturating_sub(self.frame) > area.gap() {
            self.forget(frame);
            // Not all new ones in one frame.
            self.turn = (name >> 40) as u32 % PROBE;
        }
        self.frame = frame;
        self.turn = self.turn.wrapping_add(1);
        if frame < self.several {
            return Want::AsMade;
        }
        let since = self
            .look
            .map_or(self.turn, |look| self.turn.wrapping_sub(look.turn));
        let every = match self.unseen {
            0 => PROBE,
            1..NEEDED => AGAIN,
            _ => u32::from(period),
        };
        if since >= every {
            return Want::Look {
                statistics: self.unseen != 0,
                before: self.look.map(|look| (look.frame, look.left)),
            };
        }
        match self.look {
            Some(look) if self.unseen >= NEEDED => Want::ByLook {
                at: look.at,
                frame: look.frame,
            },
            _ => Want::AsMade,
        }
    }

    /// The look asked for stands in a list, its result comes to `at`.
    fn looked(&mut self, frame: u32, at: u64) {
        self.look = Some(Look {
            frame,
            turn: self.turn,
            at,
            left: 0,
        });
    }

    /// A draw went out by the last look's result.
    fn went_by(&mut self) {
        if let Some(look) = &mut self.look {
            look.left = look.left.saturating_add(1);
        }
    }

    /// Whether the look of `frame` has landed and saw nothing: its mesh groups.
    fn found_unseen(&self, frame: u32) -> Option<u32> {
        self.landed
            .filter(|l| l.frame == frame && l.unseen)
            .map(|l| l.groups)
    }

    /// A look of `frame` has landed: `samples` passed, of `groups` mesh groups
    /// (`None`: not counted).
    fn land(&mut self, frame: u32, samples: u64, groups: Option<u32>) {
        if frame < self.since {
            return;
        }
        let nothing = samples == 0 && groups != Some(0);
        self.unseen = if nothing {
            (self.unseen + 1).min(NEEDED)
        } else {
            0
        };
        self.landed = Some(Landed {
            frame,
            unseen: nothing,
            groups: groups.unwrap_or(0),
        });
    }
}

const SHARDS: usize = 32;
type Tracks = Option<FastMap<u64, Track>>;
static TRACKS: [Mutex<Tracks>; SHARDS] = [const { Mutex::new(None) }; SHARDS];

fn shard(of: usize) -> MutexGuard<'static, Tracks> {
    TRACKS[of % SHARDS]
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn track<R>(name: u64, with: impl FnOnce(&mut Track) -> R) -> R {
    let mut tracks = shard(name as usize);
    with(tracks.get_or_insert_default().entry(name).or_default())
}

/// The same, only if there is one.
fn known<R>(name: u64, with: impl FnOnce(&mut Track) -> R) -> Option<R> {
    let mut tracks = shard(name as usize);
    tracks.as_mut()?.get_mut(&name).map(with)
}

/// Numbers mixed into one name.
fn mixed(parts: &[u64]) -> u64 {
    parts.iter().fold(0x9e37_79b9_7f4a_7c15, |all: u64, part| {
        let x = (all ^ part).wrapping_mul(0xff51_afd7_ed55_8ccd);
        x ^ (x >> 32)
    })
}

/// The name under which geometry is known to the depth prepass.
fn prepass(geometry: u64) -> u64 {
    mixed(&[u64::from(DEPTH_PREPASS), geometry])
}

// ------------------------------------------------------------------- the draws

/// The pixel programs of the title's mesh pipelines that write the stencil where
/// its test fails: all 151 such pipelines of 24,812, from the list of every
/// pipeline it creates. (None writes it where the depth test fails.) A draw of
/// theirs without a sample still does something. Sorted.
const CLEARS_STENCIL: [u64; 92] = [
    0x00a3_fd9d_b2df_200f,
    0x022c_5f45_e13e_d7b6,
    0x022f_1181_9ea5_52aa,
    0x0732_237e_1220_7f3e,
    0x1072_4d6c_8851_b79c,
    0x1528_5991_059e_3d73,
    0x1d0b_a467_4bf3_e50b,
    0x1dba_3233_a877_5ce0,
    0x1ed5_de79_7e46_d530,
    0x209e_b052_915d_ac67,
    0x2166_08f8_efe7_ac47,
    0x2334_79c4_b649_2d3a,
    0x28d8_e3b5_e463_66f9,
    0x2927_c4ec_4a7b_54a9,
    0x34e2_2c23_18f2_2dac,
    0x35da_8dad_628c_db62,
    0x36eb_a6ed_d713_187e,
    0x40d6_8762_fc37_e506,
    0x4235_6e53_d0a1_6d6f,
    0x433f_647f_da30_1585,
    0x4364_5ff2_8826_e270,
    0x4486_fe4f_5677_9e6c,
    0x455e_f4f3_cdc4_767c,
    0x4579_36c2_ee86_e7e9,
    0x460b_6d8d_9449_8d61,
    0x4848_7938_dbdf_ce4e,
    0x4ce3_517c_10e0_8b6f,
    0x4df5_bfc1_8f98_a1aa,
    0x53e6_787d_9755_5fdb,
    0x563a_4339_935a_42c9,
    0x5bd3_3e5a_1180_b716,
    0x6306_8f6d_9bf8_83bd,
    0x666a_8488_d747_ce1c,
    0x67d8_aa65_f504_c394,
    0x68b5_d12e_c88b_c661,
    0x6b0c_6d60_22c7_2da4,
    0x6d2d_9e5e_656c_702c,
    0x70c9_2283_16f1_8fba,
    0x71f6_9141_e471_1215,
    0x732e_1b12_fbdc_c87b,
    0x73df_38da_ab0d_e126,
    0x76c8_a417_945d_c02a,
    0x783f_80cb_7de4_6115,
    0x78e9_164e_a3ce_f372,
    0x78fa_3b20_96b3_c5ab,
    0x7946_1444_6020_64f2,
    0x7cb8_e26f_7a79_63c1,
    0x7f6a_f9b4_4b1c_3609,
    0x8045_6e01_0f52_6e25,
    0x8327_4784_eb2c_ae60,
    0x870b_ab3c_c755_5a25,
    0x96dd_8c0d_2a56_31e2,
    0x985b_569b_882e_32eb,
    0x98b1_3d28_aec6_765b,
    0x9d9c_4f7c_d8bc_67b4,
    0xa1b3_50c0_84b0_fc5e,
    0xa28f_1167_bfdb_76a2,
    0xa29f_c69d_4c5e_606c,
    0xa35e_ca25_6010_f0d8,
    0xa424_629f_2dc5_3fb9,
    0xa748_3706_a83b_b47e,
    0xa802_be5b_ea57_f494,
    0xacf7_fee3_df79_32ff,
    0xb731_3494_c4ef_2211,
    0xb799_1d4d_7d51_5ca4,
    0xb9e0_c535_abb3_877b,
    0xba00_4dcb_c959_267c,
    0xbc67_0126_4a42_d956,
    0xbd6c_1080_014e_2edd,
    0xbe0b_de6b_a9a2_f4dd,
    0xbe46_7fa6_4d2a_0429,
    0xbe57_b4b0_1a91_cc52,
    0xc1b3_8b9f_13d2_f5aa,
    0xc434_d3dc_7693_865d,
    0xccde_364e_9dd2_238c,
    0xcd0a_66d9_685a_54b0,
    0xd0f3_3cf9_3454_4ec1,
    0xd79e_2c89_f006_0e99,
    0xdf10_6dfe_70c8_444b,
    0xe279_c045_1541_6afe,
    0xe2b5_7dea_3c20_cb40,
    0xe5e2_80f7_fad3_9712,
    0xe619_6418_e77e_5560,
    0xe814_dbb6_b7c4_9c21,
    0xea94_ae87_34f1_68a3,
    0xead4_af65_e2f2_beff,
    0xeaed_c38a_eb6d_8a4b,
    0xeb5c_bc4b_f32c_5890,
    0xec03_f870_e351_2c86,
    0xefc6_e8dd_9325_9518,
    0xf472_6ebf_1394_1c70,
    0xf5dc_2be6_1fb3_6c88,
];

/// Whether a draw with `p` that leaves no sample leaves nothing at all.
fn only_what_is_seen(p: &HostPipeline) -> bool {
    p.stages.iter().all(|s| {
        let meta = s.meta();
        !meta.stores
            && !meta.stores_images
            && CLEARS_STENCIL.binary_search(&s.shader.hash_u64).is_err()
    })
}

/// The geometry a mesh pipeline's draw reads, by the addresses of the root views
/// its mesh program has from the title (`address`, by the title's slot). `None`:
/// it has none, so its draws have no name.
pub(crate) fn geometry(p: &HostPipeline, address: impl Fn(u8) -> Option<u64>) -> Option<u64> {
    let mesh = p.stages.iter().find(|s| s.shader.stage == "mesh")?;
    let mut all = 0;
    for &(slot, _) in &mesh.root_srvs {
        // (From here on they are the layer's own.)
        if slot < xiaohu_shader::emit::sites::SLOT_RTAS {
            all = mixed(&[all, address(slot)?]);
        }
    }
    (all != 0).then_some(all)
}

/// How a draw is recorded; goes to [`ends`] right behind the call.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Draw {
    AsMade,
    /// Our queries are open: the look's number on the list, and its number
    /// among those with statistics.
    Looked(u32, Option<u32>),
    /// With the count at this place of the ring.
    ByLook(u64),
}

impl Draw {
    /// The buffer and the place in it the card reads the number of draws from:
    /// the samples of the last look, and never more than the one draw there is.
    #[inline(always)]
    pub(crate) fn count(&self) -> Option<(&'static ID3D12Resource, u64)> {
        let Self::ByLook(at) = *self else {
            return None;
        };
        Some((&results()?.buffer, offset(at)))
    }
}

/// Right before one indirect mesh draw of the title's is recorded into `list`,
/// with everything set and no query of the title's open on it. Call only if
/// [`now`]. `pipeline`: the title's; `geometry`: [`geometry`]; `viewport`: its
/// place and size.
pub(crate) fn begins(
    list: &HostList,
    p: &HostPipeline,
    pipeline: u64,
    geometry: Option<u64>,
    viewport: [u64; 2],
) -> Draw {
    let Some(now) = Now::unpack(NOW.load(Relaxed)) else {
        return Draw::AsMade;
    };
    let Some(phase) = crate::cardzones::recording_scope().and_then(phase_number) else {
        return Draw::AsMade;
    };
    if phase == DEPTH_PREPASS {
        if now.periods[Area::Main as usize] != 0
            && let Some(geometry) = geometry
        {
            track(prepass(geometry), |t| t.frame = now.frame);
        }
        return Draw::AsMade;
    }
    let Some(area) = Area::of(phase).filter(|a| now.periods[*a as usize] != 0) else {
        return Draw::AsMade;
    };
    count(area, DRAWS, 1);
    let Some(geometry) = geometry.filter(|_| only_what_is_seen(p)) else {
        count(area, NAMELESS, 1);
        return Draw::AsMade;
    };
    let mesh = p.stages.first().map_or(0, |s| s.shader.hash_u64);
    let name = mixed(&[
        u64::from(phase),
        pipeline,
        mesh,
        geometry,
        viewport[0],
        viewport[1],
    ]);
    let (want, several) = track(name, |t| {
        let want = t.draw(name, now.frame, area, now.periods[area as usize]);
        (want, now.frame < t.several)
    });
    if several {
        count(area, OF_SEVERAL, 1);
    }
    let noted = |kind: Kind| Noted {
        name,
        frame: now.frame,
        area,
        statistics: None,
        kind,
    };
    match want {
        Want::AsMade => Draw::AsMade,
        Want::Look { statistics, before } => {
            let Some((draw, at)) = open(list, noted(Kind::Look { before }), statistics) else {
                return Draw::AsMade;
            };
            known(name, |t| t.looked(now.frame, at));
            count(area, LOOKS, 1);
            draw
        }
        Want::ByLook { at, frame } => {
            // Drawn in the depth prepass lately: its depth is there, so its
            // colours have to be.
            let in_prepass = area == Area::Main
                && known(prepass(geometry), |t| {
                    now.frame.saturating_sub(t.frame) < PREPASS
                }) == Some(true);
            if in_prepass {
                count(area, IN_PREPASS, 1);
                return Draw::AsMade;
            }
            if now.check {
                return open(list, noted(Kind::Check { look: frame }), false)
                    .map_or(Draw::AsMade, |(draw, _)| draw);
            }
            // (Its place is another look's by now: the ring holds many frames.)
            let overtaken = RING.load(Relaxed).saturating_sub(at / CHUNK as u64) >= BLOCKS / 2;
            if overtaken || results().is_none() {
                return Draw::AsMade;
            }
            known(name, Track::went_by);
            count(area, BY_LOOK, 1);
            Draw::ByLook(at)
        }
    }
}

/// Right behind the draw [`begins`] was asked before.
#[inline(always)]
pub(crate) fn ends(list: &HostList, draw: Draw) {
    if let Draw::Looked(slot, statistics) = draw {
        end_queries(list, slot as usize, statistics.map(|s| s as usize));
    }
}

// ----------------------------------------------------------------- the queries

/// The ring of counts the card reads.
struct Results {
    buffer: ID3D12Resource,
}

// SAFETY: a D3D12 resource is free-threaded, and nothing maps this one.
unsafe impl Send for Results {}
// SAFETY: as above.
unsafe impl Sync for Results {}

/// Blocks of the ring handed out so far.
static RING: AtomicU64 = AtomicU64::new(0);

/// Where the count at place `at` lies in the ring's buffer.
const fn offset(at: u64) -> u64 {
    at % (BLOCKS * CHUNK as u64) * 8
}

fn buffer_desc(bytes: u64) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    }
}

fn results() -> Option<&'static Results> {
    static RESULTS: OnceLock<Option<Results>> = OnceLock::new();
    RESULTS
        .get_or_init(|| {
            let device = &crate::host::host()?.device;
            let heap = D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            };
            let mut buffer: Option<ID3D12Resource> = None;
            // SAFETY: plain object creation.
            let made = unsafe {
                device.CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &buffer_desc(BLOCKS * CHUNK as u64 * 8),
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut buffer,
                )
            };
            let Some(buffer) = buffer.filter(|_| made.is_ok()) else {
                failed(made.err());
                return None;
            };
            crate::hostmem::committed(crate::hostmem::Pool::Bind, &heap, &buffer);
            crate::host::name(&buffer, || {
                "samples of the last looks at unseen draws".into()
            });
            Some(Results { buffer })
        })
        .as_ref()
}

fn failed(error: Option<windows::core::Error>) {
    if !FAILED.swap(true, Relaxed) {
        tracing::warn!(
            ?error,
            "unseen: no queries could be made; every draw is the title's own from here on"
        );
    }
}

/// Queries for [`CHUNK`] looks, and where the processor reads them: the samples
/// first, the statistics behind them.
struct Chunk {
    samples: ID3D12QueryHeap,
    statistics: ID3D12QueryHeap,
    back: ID3D12Resource,
    /// `back`, mapped for as long as it lives.
    at: *const u64,
    /// Its block of the ring, for this recording.
    block: u64,
}

// SAFETY: D3D12 objects are free-threaded; `at` is a mapping `back` holds, read
// only once the list that wrote it has run.
unsafe impl Send for Chunk {}

/// Chunks no list holds.
static SPARE: Mutex<Vec<Chunk>> = Mutex::new(Vec::new());

fn make_chunk() -> Option<Chunk> {
    let device = &crate::host::host()?.device;
    let form = crate::vis_audit::form();
    let heap = |kind: D3D12_QUERY_HEAP_TYPE| -> windows::core::Result<ID3D12QueryHeap> {
        let desc = D3D12_QUERY_HEAP_DESC {
            Type: kind,
            Count: CHUNK as u32,
            NodeMask: 0,
        };
        let mut made: Option<ID3D12QueryHeap> = None;
        // SAFETY: plain object creation.
        unsafe { device.CreateQueryHeap(&desc, &mut made) }?;
        made.ok_or_else(windows::core::Error::empty)
    };
    let readback = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_READBACK,
        ..Default::default()
    };
    let made = || -> windows::core::Result<Chunk> {
        let (samples, statistics) = (heap(D3D12_QUERY_HEAP_TYPE_OCCLUSION)?, heap(form.heap)?);
        let mut back: Option<ID3D12Resource> = None;
        let mut at = std::ptr::null_mut();
        // SAFETY: plain object creation; a read-back buffer may stay mapped.
        unsafe {
            device.CreateCommittedResource(
                &readback,
                D3D12_HEAP_FLAG_NONE,
                &buffer_desc(((form.words + 1) * CHUNK * 8) as u64),
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut back,
            )?;
            let back = back.ok_or_else(windows::core::Error::empty)?;
            back.Map(0, None, Some(&mut at))?;
            Ok(Chunk {
                samples,
                statistics,
                back,
                at: at.cast_const().cast(),
                block: 0,
            })
        }
    };
    match made() {
        Ok(chunk) if !chunk.at.is_null() => {
            crate::hostmem::committed(crate::hostmem::Pool::ReadBack, &readback, &chunk.back);
            Some(chunk)
        }
        other => {
            failed(other.err());
            None
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    /// See [`Want::Look`].
    Look { before: Option<(u32, u8)> },
    /// It would have been left out if the look of that frame saw nothing.
    Check { look: u32 },
}

/// A draw looked at.
#[derive(Clone, Copy, Debug)]
struct Noted {
    name: u64,
    frame: u32,
    area: Area,
    /// Its place among the list's looks with statistics.
    statistics: Option<u32>,
    kind: Kind,
}

/// A host list's looks.
#[derive(Default)]
pub(crate) struct OnList {
    /// It holds chunks or looks.
    used: AtomicBool,
    state: Mutex<Taken>,
}

#[derive(Default)]
struct Taken {
    /// Look `i` is at place `i % CHUNK` of chunk `i / CHUNK`, and so is the
    /// `i`th with statistics.
    chunks: Vec<Chunk>,
    looks: Vec<Noted>,
    statistics: usize,
    /// The list's close copied the results out, and they were not read yet.
    closed: bool,
}

impl OnList {
    fn state(&self) -> MutexGuard<'_, Taken> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Begins the queries of one draw. How it is recorded, and the place of its
/// samples in the ring.
fn open(list: &HostList, mut noted: Noted, statistics: bool) -> Option<(Draw, u64)> {
    results()?;
    let mut taken = list.unseen.state();
    let slot = taken.looks.len();
    if slot == taken.chunks.len() * CHUNK {
        if slot >= CHUNKS_MOST * CHUNK {
            return None;
        }
        let spare = SPARE.lock().unwrap_or_else(|e| e.into_inner()).pop();
        let mut chunk = spare.or_else(make_chunk)?;
        chunk.block = RING.fetch_add(1, Relaxed);
        taken.chunks.push(chunk);
        list.unseen.used.store(true, Relaxed);
    }
    if statistics {
        noted.statistics = Some(taken.statistics as u32);
        taken.statistics += 1;
    }
    let form = crate::vis_audit::form();
    let chunk = &taken.chunks[slot / CHUNK];
    let place = slot % CHUNK;
    // SAFETY: an open list and our heaps, places not used on it yet; no other
    // query of these kinds is open on it.
    unsafe {
        if let Some(s) = noted.statistics.map(|s| s as usize) {
            list.list.BeginQuery(
                &taken.chunks[s / CHUNK].statistics,
                form.query,
                (s % CHUNK) as u32,
            );
        }
        list.list
            .BeginQuery(&chunk.samples, D3D12_QUERY_TYPE_OCCLUSION, place as u32);
    }
    let at = chunk.block * CHUNK as u64 + place as u64;
    taken.looks.push(noted);
    Some((Draw::Looked(slot as u32, noted.statistics), at))
}

fn end_queries(list: &HostList, slot: usize, statistics: Option<usize>) {
    let taken = list.unseen.state();
    let Some(chunk) = taken.chunks.get(slot / CHUNK) else {
        return;
    };
    // SAFETY: an open list, and the queries `open` began on it.
    unsafe {
        list.list.EndQuery(
            &chunk.samples,
            D3D12_QUERY_TYPE_OCCLUSION,
            (slot % CHUNK) as u32,
        );
        if let Some(s) = statistics {
            list.list.EndQuery(
                &taken.chunks[s / CHUNK].statistics,
                crate::vis_audit::form().query,
                (s % CHUNK) as u32,
            );
        }
    }
}

/// How many of `n` lie in chunk `i`.
const fn in_chunk(n: usize, i: usize) -> u32 {
    let behind = n.saturating_sub(i * CHUNK);
    (if behind < CHUNK { behind } else { CHUNK }) as u32
}

/// Before `list` closes: its results are copied to where the card and the
/// processor read them. No barrier: both do so behind the end of this
/// submission.
pub(crate) fn close(list: &HostList) {
    if !list.unseen.used.load(Relaxed) {
        return;
    }
    let mut taken = list.unseen.state();
    let Some(results) = results().filter(|_| !taken.looks.is_empty()) else {
        return;
    };
    let form = crate::vis_audit::form();
    crate::barriers::drop_covered::work(list);
    for (i, chunk) in taken.chunks.iter().enumerate() {
        let looks = in_chunk(taken.looks.len(), i);
        let statistics = in_chunk(taken.statistics, i);
        if looks == 0 {
            break;
        }
        let ring = offset(chunk.block * CHUNK as u64);
        // SAFETY: an open list, our heaps and buffers, queries begun and ended
        // on this list.
        unsafe {
            for (to, at) in [(&results.buffer, ring), (&chunk.back, 0)] {
                list.list.ResolveQueryData(
                    &chunk.samples,
                    D3D12_QUERY_TYPE_OCCLUSION,
                    0,
                    looks,
                    to,
                    at,
                );
            }
            if statistics != 0 {
                list.list.ResolveQueryData(
                    &chunk.statistics,
                    form.query,
                    0,
                    statistics,
                    &chunk.back,
                    (CHUNK * 8) as u64,
                );
            }
        }
    }
    taken.closed = true;
}

/// Looks that say nothing after all: their objects are unknown again.
fn lost(looks: Vec<Noted>) {
    for look in looks {
        known(look.name, |t| t.forget(look.frame.saturating_add(1)));
    }
}

/// `list` is not sent after all.
pub(crate) fn discard(list: &HostList) {
    if list.unseen.used.load(Relaxed) {
        let looks = {
            let mut taken = list.unseen.state();
            taken.closed = false;
            taken.statistics = 0;
            std::mem::take(&mut taken.looks)
        };
        lost(looks);
    }
}

/// `list` is reset, its last run over: what it held is free.
pub(crate) fn reset(list: &HostList) {
    if !list.unseen.used.swap(false, Relaxed) {
        return;
    }
    let taken = std::mem::take(&mut *list.unseen.state());
    lost(taken.looks);
    SPARE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .extend(taken.chunks);
}

/// The card has run `list`: what its looks found. Once for a recording.
pub(crate) fn landed(list: &HostList) {
    if !list.unseen.used.load(Relaxed) {
        return;
    }
    let mut taken = list.unseen.state();
    if !std::mem::take(&mut taken.closed) {
        return;
    }
    let words = crate::vis_audit::form().words;
    let looks = std::mem::take(&mut taken.looks);
    let mut found: Vec<(Noted, u64, Option<u32>)> = Vec::with_capacity(looks.len());
    for (i, noted) in looks.into_iter().enumerate() {
        // SAFETY: inside the mapped buffer (a word for each of `CHUNK` looks,
        // then `words` for each), which the list's run has written; the run is
        // over.
        let samples = unsafe { taken.chunks[i / CHUNK].at.add(i % CHUNK).read() };
        let groups = noted.statistics.map(|s| {
            let s = s as usize;
            // SAFETY: as above.
            let counted = unsafe {
                let at = taken.chunks[s / CHUNK].at.add(CHUNK + s % CHUNK * words);
                std::slice::from_raw_parts(at, words)
            };
            crate::vis_audit::Counts::read(counted, samples).groups()
        });
        found.push((noted, samples, groups));
    }
    taken.statistics = 0;
    drop(taken);
    for (noted, samples, groups) in found {
        known(noted.name, |t| tell(t, &noted, samples, groups))
            .unwrap_or_default()
            .count(noted.area);
    }
}

/// What a landed look says beside the object's own state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Told {
    /// Draws the card left out by the look before this one (checking: that it
    /// would have left out), and the mesh groups of all of them.
    left: u64,
    groups: u64,
    /// This one was seen though those were left out: it came into view meanwhile
    /// (checking: this very draw would have been missing). Its samples.
    missed: Option<u64>,
}

fn tell(track: &mut Track, noted: &Noted, samples: u64, groups: Option<u32>) -> Told {
    let (look, left) = match noted.kind {
        Kind::Look { before } => before.unwrap_or_default(),
        Kind::Check { look } => (look, 1),
    };
    let told = match track.found_unseen(look) {
        Some(each) if left != 0 => Told {
            left: u64::from(left),
            groups: u64::from(left) * u64::from(each),
            missed: (samples != 0).then_some(samples),
        },
        _ => Told::default(),
    };
    if matches!(noted.kind, Kind::Look { .. }) {
        track.land(noted.frame, samples, groups);
    }
    told
}

// ------------------------------------------------------------------- the report

const DRAWS: usize = 0;
/// Without geometry of their own, or that do more than what is seen of them.
const NAMELESS: usize = 1;
const OF_SEVERAL: usize = 2;
const LOOKS: usize = 3;
const BY_LOOK: usize = 4;
const IN_PREPASS: usize = 5;
const LEFT: usize = 6;
const GROUPS: usize = 7;
const MISSED: usize = 8;
const MISSED_SAMPLES: usize = 9;
const COUNTS: usize = 10;

static COUNTED: [[AtomicU64; COUNTS]; 2] = [const { [const { AtomicU64::new(0) }; COUNTS] }; 2];
/// The samples of the draw that was missed the most.
static MISSED_MOST: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// Frames in which draws were asked about, and the others.
static FRAMES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn count(area: Area, what: usize, n: u64) {
    COUNTED[area as usize][what].fetch_add(n, Relaxed);
}

impl Told {
    fn count(self, area: Area) {
        if self.left == 0 {
            return;
        }
        count(area, LEFT, self.left);
        count(area, GROUPS, self.groups);
        if let Some(samples) = self.missed {
            count(area, MISSED, 1);
            count(area, MISSED_SAMPLES, samples);
            MISSED_MOST[area as usize].fetch_max(samples, Relaxed);
        }
    }
}

/// One area's line for `frames` frames.
fn line(area: Area, check: bool, frames: u64, n: &[u64; COUNTS], most: u64) -> String {
    let per = |what: usize| n[what] as f64 / frames.max(1) as f64;
    let ms = per(GROUPS) * area.group_us() / 1000.0;
    let (left, missed) = if check {
        ("would be left out", "of these seen after all")
    } else {
        ("left out", "times one came into view meanwhile")
    };
    format!(
        "unseen: {} | mesh draws a frame {:.0} (no name {:.0}, several of a name {:.0}, in the prepass {:.0}) | looked at \
         {:.0} | sent by the last look {:.0} | {left} {:.1}, {:.0} mesh groups, at most {ms:.2} ms | {missed}: {} \
         ({:.3} %), {:.1} samples a frame, {most} at most",
        area.name(),
        per(DRAWS),
        per(NAMELESS),
        per(OF_SEVERAL),
        per(IN_PREPASS),
        per(LOOKS),
        per(BY_LOOK),
        per(LEFT),
        per(GROUPS),
        n[MISSED],
        100.0 * n[MISSED] as f64 / n[LEFT].max(1) as f64,
        per(MISSED_SAMPLES),
    )
}

/// Behind the frame line, every five seconds.
pub(crate) fn report() {
    if !configured() {
        return;
    }
    let [asked, own] = [&FRAMES[0], &FRAMES[1]].map(|n| n.swap(0, Relaxed));
    if asked == 0 {
        return;
    }
    let check = checks();
    tracing::info!(
        "unseen: {asked} frames, and {own} all the title's own way{}",
        if check {
            "; CHECK: everything is drawn"
        } else {
            ""
        }
    );
    for area in [Area::Shadows, Area::Main] {
        let n: [u64; COUNTS] = std::array::from_fn(|i| COUNTED[area as usize][i].swap(0, Relaxed));
        let most = MISSED_MOST[area as usize].swap(0, Relaxed);
        if n[DRAWS] != 0 {
            tracing::info!("{}", line(area, check, asked, &n, most));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::moment::Moment;

    const NAME: u64 = 3 << 40;

    fn noted(frame: u32, kind: Kind) -> Noted {
        Noted {
            name: NAME,
            frame,
            area: Area::Main,
            statistics: None,
            kind,
        }
    }

    /// Draws `track` in `frames`, each look landing three frames later with what
    /// `seen` says of its frame: samples and mesh groups. What was drawn: a
    /// letter a frame (`d` as made, `L` looked at, `-` left out, `s` sent by a
    /// look that saw it).
    fn play(
        track: &mut Track,
        frames: std::ops::Range<u32>,
        period: u8,
        seen: impl Fn(u32) -> (u64, u32),
    ) -> String {
        let mut air: Vec<(Noted, bool)> = Vec::new();
        let mut out = String::new();
        for frame in frames {
            while air.first().is_some_and(|(n, _)| n.frame + 3 <= frame) {
                let (look, statistics) = air.remove(0);
                let (samples, groups) = seen(look.frame);
                tell(track, &look, samples, statistics.then_some(groups));
            }
            out.push(match track.draw(NAME, frame, Area::Main, period) {
                Want::AsMade => 'd',
                Want::Look { statistics, before } => {
                    track.looked(frame, u64::from(frame));
                    air.push((noted(frame, Kind::Look { before }), statistics));
                    'L'
                }
                Want::ByLook { at, .. } => {
                    track.went_by();
                    // As the card does it: by the look itself, not by what the
                    // processor has heard.
                    if seen(at as u32).0 == 0 { '-' } else { 's' }
                }
            });
        }
        out
    }

    #[test]
    fn what_is_never_seen_is_drawn_in_one_frame_of_a_few() {
        for period in [2u8, 4] {
            let out = play(&mut Track::default(), 1..200, period, |_| (0, 5));
            let settled = &out[60..];
            let left = settled.matches('-').count() as f32 / settled.len() as f32;
            let want = 1.0 - 1.0 / f32::from(period);
            assert!((left - want).abs() < 0.03, "{period}: {out}");
            assert!(!settled.contains(&"-".repeat(usize::from(period))), "{out}");
            let first = out.find('-').unwrap();
            assert!((9..40).contains(&first), "{first}: {out}");
        }
    }

    #[test]
    fn what_is_seen_is_always_drawn() {
        let out = play(&mut Track::default(), 1..400, 4, |_| (7, 5));
        assert!(!out.contains('-') && !out.contains('s'), "{out}");
        assert!(out.matches('L').count() <= 51, "{out}");
        // Seen in one frame of three: too.
        let out = play(&mut Track::default(), 1..400, 4, |f| {
            (u64::from(f % 3 == 0), 5)
        });
        assert!(!out.contains('-'), "{out}");
    }

    #[test]
    fn what_comes_into_view_is_late_by_less_than_the_period() {
        for period in [2u8, 4] {
            for comes in 100..110u32 {
                let out = play(&mut Track::default(), 1..200, period, |f| {
                    (u64::from(f >= comes) * 9, 5)
                });
                let last = out.rfind('-').unwrap() as u32 + 1;
                assert!(
                    last < comes + u32::from(period) - 1,
                    "{period} {comes} {last}: {out}"
                );
            }
        }
    }

    #[test]
    fn what_the_titles_culling_hides_is_drawn_the_moment_it_is_there() {
        // No groups, so no samples: unknown, never unseen.
        let out = play(&mut Track::default(), 1..300, 4, |_| (0, 0));
        assert!(!out.contains('-') && !out.contains('s'), "{out}");
        // Unseen first, then hidden by the title: soon unknown again.
        let out = play(&mut Track::default(), 1..300, 4, |f| {
            (0, if f < 100 { 5 } else { 0 })
        });
        assert!(
            out[..99].contains('-') && !out[108..].contains('-'),
            "{out}"
        );
    }

    #[test]
    fn a_gap_and_a_second_draw_make_it_unknown() {
        let mut track = Track::default();
        play(&mut track, 1..100, 4, |_| (0, 5));
        assert_eq!(track.unseen, NEEDED);
        assert_eq!(track.draw(NAME, 102, Area::Main, 4), Want::AsMade);
        assert_eq!((track.unseen, track.look), (0, None));
        // A shadow map that is made in every other frame is no gap.
        let mut track = Track {
            frame: 10,
            unseen: NEEDED,
            ..Default::default()
        };
        track.looked(10, 1);
        assert_eq!(
            track.draw(NAME, 12, Area::Shadows, 4),
            Want::ByLook { at: 1, frame: 10 }
        );
        // Twice in one frame.
        assert_eq!(track.draw(NAME, 12, Area::Shadows, 4), Want::AsMade);
        for frame in 13..12 + SEVERAL {
            assert_eq!(track.draw(NAME, frame, Area::Shadows, 4), Want::AsMade);
        }
        assert_ne!(
            track.draw(NAME, 12 + SEVERAL, Area::Shadows, 4),
            Want::AsMade
        );
        // A look from before the gap that lands behind it says nothing.
        let mut track = Track::default();
        track.forget(50);
        track.land(49, 0, Some(5));
        assert_eq!((track.unseen, track.landed), (0, None));
    }

    #[test]
    fn a_check_counts_the_draws_that_would_have_been_missing() {
        let mut track = Track {
            unseen: NEEDED,
            ..Default::default()
        };
        track.land(10, 0, Some(6));
        let check = Kind::Check { look: 10 };
        let told = |left, groups, missed| Told {
            left,
            groups,
            missed,
        };
        assert_eq!(
            tell(&mut track, &noted(11, check), 0, None),
            told(1, 6, None)
        );
        assert_eq!(
            tell(&mut track, &noted(12, check), 40, None),
            told(1, 6, Some(40))
        );
        assert_eq!(track.unseen, NEEDED, "a check changes nothing");
        // The look behind three that were left out.
        let look = Kind::Look {
            before: Some((10, 3)),
        };
        assert_eq!(
            tell(&mut track, &noted(14, look), 2, Some(6)),
            told(3, 18, Some(2))
        );
        assert_eq!(track.unseen, 0);
        // By a look that saw it everything was drawn.
        let look = Kind::Look {
            before: Some((14, 3)),
        };
        assert_eq!(
            tell(&mut track, &noted(18, look), 0, Some(6)),
            Told::default()
        );
    }

    #[test]
    fn the_faster_the_more_often_and_never_outside_of_play() {
        let still = Moment {
            playing: true,
            ..Default::default()
        };
        let all = SHADOWS | MAIN;
        assert_eq!(periods(Some(still), all), [4, 4]);
        assert_eq!(periods(Some(still), SHADOWS), [4, 0]);
        assert_eq!(periods(Some(still), MAIN), [0, 4]);
        let at = |speed, turn| Moment {
            speed,
            turn,
            ..still
        };
        assert_eq!(periods(Some(at(0.0, 40.0)), all), [4, 2]);
        assert_eq!(periods(Some(at(1.5, 0.0)), all), [4, 2]);
        assert_eq!(periods(Some(at(20.0, 0.0)), all), [2, 0]);
        assert_eq!(periods(Some(at(0.0, 200.0)), all), [4, 0]);
        let cutscene = Moment {
            cinematic: true,
            ..still
        };
        let jumped = Moment {
            jumped: true,
            ..still
        };
        for none in [None, Some(Moment::default()), Some(cutscene), Some(jumped)] {
            assert_eq!(periods(none, all), [0, 0]);
        }
    }

    #[test]
    fn a_frame_is_one_number() {
        for now in [
            Now {
                frame: 0xffff_fffe,
                periods: [4, 2],
                check: true,
            },
            Now {
                frame: 1,
                periods: [0, 4],
                check: false,
            },
        ] {
            assert_eq!(Now::unpack(now.pack()), Some(now));
        }
        assert_eq!(Now::unpack(0), None);
    }

    #[test]
    fn the_phases_and_the_words_are_told_apart() {
        assert_eq!(phase_number("phase 67: g-buffer, opaque"), Some(67));
        assert_eq!(phase_number("phase 14"), Some(14));
        assert_eq!(phase_number("outside render phases"), None);
        assert_eq!(Area::of(25), Some(Area::Shadows));
        assert_eq!(Area::of(76), Some(Area::Main));
        for own in [DEPTH_PREPASS, 66, 82, 1, 11, 30] {
            assert_eq!(Area::of(own), None);
        }
        assert_eq!(parse_where("all"), Some(SHADOWS | MAIN));
        assert_eq!(parse_where("\"shadows\""), Some(SHADOWS));
        assert_eq!(parse_where("sky"), None);
        assert!(CLEARS_STENCIL.is_sorted());
    }

    #[test]
    fn the_ring_begins_anew_and_chunks_are_filled_in_turn() {
        assert_eq!(offset(0), 0);
        assert_eq!(offset(CHUNK as u64 + 3), (CHUNK as u64 + 3) * 8);
        assert_eq!(offset(BLOCKS * CHUNK as u64 + 1), 8);
        assert_eq!(
            [in_chunk(130, 0), in_chunk(130, 1), in_chunk(130, 2)],
            [128, 2, 0]
        );
        assert_ne!(mixed(&[1, 2]), mixed(&[2, 1]));
        assert_ne!(prepass(7), mixed(&[7]));
    }

    #[test]
    fn the_line_says_what_a_check_found() {
        let mut n = [0u64; COUNTS];
        n[DRAWS] = 100_000;
        n[LEFT] = 20_000;
        n[GROUPS] = 100_000;
        n[MISSED] = 2;
        n[MISSED_SAMPLES] = 50;
        let said = line(Area::Main, true, 100, &n, 40);
        for part in [
            "would be left out 200.0, 1000 mesh groups, at most 0.53 ms",
            "of these seen after all: 2 (0.010 %), 0.5 samples a frame, 40 at most",
        ] {
            assert!(said.contains(part), "{said}");
        }
        assert!(line(Area::Shadows, false, 100, &n, 0).contains("| left out 200.0"));
    }
}
