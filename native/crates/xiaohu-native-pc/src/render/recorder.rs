//! What a context of the engine draws and dispatches, recorded into lists of ours (`docs/PC_RENDER.md`, "The recorder").
//!
//! One recorder for each context of the engine, used by the thread that has the context. At a draw it reads the state passes stored in the
//! context ([`super::engine`]), compares it with what its list has, and sets what differs. The engine's bits say only which of its tables
//! changed; everything else is read again each time, so nothing can be forgotten because a bit was missed.
//!
//! **Lists.** A list of ours is one of the things a list of the engine's has its queue do (its *token*: the engine goes on taking, closing and
//! publishing those; [`super::submit`]). Before the engine puts a wait or a write into its list, ours is ended ([`Recorder::end`]): what is
//! drawn then comes behind it, in the next one.
//!
//! **Tables.** A program's word for a table says where the words of its entries lie ([`super::views`]). A ready table of the engine's is a
//! run of persistent records, whose words are always there. One the engine would put together for the draw becomes a run of words of ours:
//! the slot of each persistent view, the short address of constants and raw bytes in the engine's arena, and a slot of the ring for the few
//! other views made for one draw.
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::apart::Apart;
use super::bilateral_grid;
use super::book::{self, Book, KeyBook};
use super::ends::Ends;
use super::exposure_direct;
use super::exposure_rest;
use super::fog_rest::{self, Chosen, Fog};
use super::gather_rest::{self, Rest};
use super::hooks::Kinds;
use super::engine::{self, Engine, Pipe, Roots, at, block};
use super::card::Radeon;
use super::careful::{self, Part};
use super::fast::{Map, Rows};
use super::kept::Kept;
use super::clock;
use super::crash;
use super::defer;
use super::layouts::{Bound, Layout, Range, Tracker};
use super::listing;
use super::far_lit;
use super::rayless_refl::{self, AlphaChain, Kind as RaylessRefl};
use super::rested_hit_bins;
use super::alpha_blur;
use super::alpha_gi_rest::{self, Step as AlphaGi};
use super::history_rest::{self, Step};
use super::many;
use super::mirror_rest::{self, Mirror};
use super::pipelines::{Made, Rectangles};
use super::plan::{Plan, Run, Source, StagePlan, WordsAt};
use super::post_at_speed;
use super::programs::{Program, Programs};
use super::rays::Rays;
use super::rr;
use super::records::{Says, Words};
use super::resources::{self, Name, What};
use super::scribe::{self, Desk};
use super::slow;
use super::bent_cones;
use super::eval_rays;
use super::gi_barriers;
use super::shader_bins;
use super::spatial_filter;
use super::smoke_light;
use super::sun_chequered;
use super::sun_tiled_queue;
use super::sun_prop_cull;
use super::space::{Space, Wants};
use super::tables_rest;
use super::targets::Targets;
use super::unbound::Unbound;
use super::room_left::{Limit, Short};
use super::textures::{self, Shape, Tex, Textures};
use super::waits::{COPY_DEST, RESOLVE_DEST, Wait};
use super::work;
use super::decode::BufferView;
use super::views::{asked_for, BLOCK, Blocks, Mapped, NULL, RawView, SYSTEM, TITLE, Views, WORDS, short_word};
use crate::d3d::err;
use crate::engine::gap::{self, Did};
use crate::engine::parts::{
    BACKDROP_NEAR, COMPUTE_WAITS, GI_BARRIERS, CUTOUT_SHADOWS_NEAR, DISCARDS, EMPTY_DISPATCH, EMPTY_MESH, ENLARGED_WHOLE, LAMP_MAPS_WHOLE, EXACT_WAITS, FEWER_LOCKS, MASKS_WHOLE, MESHLET_CULL_LAZY, ONE_WAIT, PIPELINE_KEYS, POST_REST, SAME_VIEWS, TEXTURE_WAITS, TWIN_ANEW, WRITTEN_NAMED, draw_fast_state_on, fast_stage_on, fast_tables_on, keep_table_cells_on,
};
use crate::title::get;

/// A piece of the tables' buffer a recorder writes words and constants to.
const PIECE: u64 = 64 << 10;
/// Zeros that stand for constants and raw bytes nobody bound.
const NOTHING: u64 = 1 << 20;
/// No slot, no place, no value.
const NONE: u32 = u32::MAX;
/// The engine's layout of what shaders write.
const WRITTEN: u32 = 3;
/// Bytes that are written down of what a program that is looked at reads.
const LOOKED: u64 = 4096;
/// Entries of a table whose layout does not say how many it has.
const UNSAID: u32 = 64;

/// A list of ours that is being recorded.
pub(crate) struct Open {
    pub(crate) list: ID3D12GraphicsCommandList7,
    /// Whatever the lists' keeper wants to know it by.
    pub(crate) number: usize,
    /// Its number in a frame that is written down ([`listing`]).
    pub(crate) name: u64,
    /// The kinds of its work, while the card's time is taken ([`clock`]).
    pub(crate) marks: Vec<u64>,
    /// Commands recorded into each stretch of [`Self::marks`].
    pub(crate) calls: Vec<u32>,
    /// What its markers stand for, while the runtime keeps its commands ([`crash`]).
    pub(crate) crumbs: Vec<crash::Crumb>,
}

/// The open list for the length of a call ([`Recorder::lent`]). Nobody uses it behind the list's end ([`Recorder::end`]).
struct Lent {
    list: std::mem::ManuallyDrop<ID3D12GraphicsCommandList7>,
    /// Whether this is counted as one more that has the list.
    counted: bool,
}

impl std::ops::Deref for Lent {
    type Target = ID3D12GraphicsCommandList7;
    #[inline]
    fn deref(&self) -> &ID3D12GraphicsCommandList7 {
        &self.list
    }
}

impl Drop for Lent {
    #[inline]
    fn drop(&mut self) {
        if self.counted {
            // SAFETY: counted when it was made, and given back here alone.
            unsafe { std::mem::ManuallyDrop::drop(&mut self.list) };
        }
    }
}

/// Render-target shape of a draw pass, independent of per-texture IDs (`XIAOHU_NATIVE_PC_RENDER_TIMES=3`).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct TargetShape {
    colors: u8,
    /// 0: none, 1: depth write (`Depth`), 2: depth read (`DepthRead`).
    depth: u8,
    width: u32,
    height: u32,
}

impl TargetShape {
    fn of(bound: &[Bound]) -> TargetShape {
        let mut colors = 0u8;
        let mut depth = 0u8;
        let mut size: Option<(u32, u32)> = None;
        for b in bound {
            match b.layout {
                Layout::Target => colors = colors.saturating_add(1),
                Layout::Depth => depth = 1,
                Layout::DepthRead => depth = 2,
                _ => {}
            }
            if size.is_none() {
                let mip = b.range.mips[0];
                let w = (b.tex.title.width as u32).checked_shr(mip).unwrap_or(0).max(1);
                let h = b.tex.title.height.checked_shr(mip).unwrap_or(0).max(1);
                size = Some((w, h));
            }
        }
        let (width, height) = size.unwrap_or((0, 0));
        TargetShape { colors, depth, width, height }
    }

    fn says(self) -> String {
        let d = match self.depth {
            1 => "+D",
            2 => "+DR",
            _ => "",
        };
        if self.width == 0 {
            format!("{}RT{d}", self.colors)
        } else {
            format!("{}RT{d} {}x{}", self.colors, self.width, self.height)
        }
    }
}

/// What the engine says of textures' states and of memory.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Said {
    /// It wants a texture in a state for the first time in its segment (`written`: shaders write it).
    First { object: usize, range: [u16; 3], written: bool },
    /// A barrier: what waits for what, the layouts before and after, the texture, the part; `anew`: what was in it is not needed any more.
    Texture { sync: [u32; 2], access: [u32; 2], layouts: [u32; 2], object: usize, sub: [u32; 6], anew: bool },
    /// One for a buffer or for all memory: what waits for what.
    Memory { sync: [u32; 2], access: [u32; 2] },
    /// What nobody here can read.
    Everything,
}

/// What the engine says outside a draw or dispatch of ours, from inside functions of its own that a recorder calls or that call one: it is
/// written down here, and the recorder reads it before the next thing it records.
#[derive(Default)]
pub(crate) struct Inbox(Mutex<Vec<Said>>, AtomicBool);

impl Inbox {
    pub(crate) fn put(&self, said: impl IntoIterator<Item = Said>) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).extend(said);
        self.1.store(true, Release);
    }
    /// Whether any barriers wait in the inbox without taking its lock.
    #[inline]
    fn pending(&self) -> bool {
        self.1.load(Acquire)
    }
    /// `looks`: first whether there is anything ([`FEWER_LOCKS`]), for nearly always there is nothing.
    fn take(&self, looks: bool, said: &mut Vec<Said>) {
        if looks && !self.1.load(Acquire) {
            return;
        }
        if self.1.swap(false, Acquire) {
            said.append(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()));
        }
    }
}

/// The barriers that wait in the engine's block at `b`: they are taken out of it and come behind what is in `said`.
///
/// # Safety
/// `b` is a block of a context of the engine's, on the thread that records into it.
pub(crate) unsafe fn waiting(b: usize, said: &mut Vec<Said>) {
    // SAFETY: the caller's; groups and records as the engine wrote them ([`block`]).
    unsafe {
        let groups = get::<u32>(b + block::GROUP_COUNT);
        if groups == 0 {
            return;
        }
        for g in 0..groups as usize {
            let group = b + block::GROUPS + 16 * g;
            let (kind, count, records) = (get::<u32>(group), get::<u32>(group + 4), get::<usize>(group + 8));
            // (`D3D12_GLOBAL_BARRIER`, `D3D12_TEXTURE_BARRIER`, `D3D12_BUFFER_BARRIER`: all begin with the stages and accesses.)
            let len = match kind {
                0 if records != 0 => 16,
                1 if records != 0 => 64,
                2 if records != 0 => 40,
                _ => {
                    said.push(Said::Everything);
                    continue;
                }
            };
            said.extend((0..count as usize).map(|i| {
                let record = records + len * i;
                let (sync, access) = (get(record), get(record + 8));
                if kind != 1 {
                    return Said::Memory { sync, access };
                }
                // (`D3D12_TEXTURE_BARRIER_FLAG_DISCARD`, the only one there is.)
                let anew = get::<u32>(record + 56) & 1 != 0;
                Said::Texture { sync, access, layouts: get(record + 16), object: get(record + 24), sub: get(record + 32), anew }
            }));
        }
        ((b + block::GROUP_COUNT) as *mut [u64; 2]).write([0; 2]);
        ((b + block::GROUP_ROOM) as *mut u64).write(0);
    }
}

/// Who keeps our lists and runs them in the engine's order ([`super::submit`]).
pub(crate) trait Lists: Send + Sync {
    /// `compute`: for the context of a compute queue.
    fn open(&self, compute: bool) -> Result<Open, String>;
    /// The list is closed and runs in front of the engine's list `token`.
    fn send(&self, open: Open, token: usize);
    /// The compute list is closed and runs on the sixth compute queue behind graphics work before `token` (`sun_tiled_queue`).
    fn send_beside(&self, open: Open, _token: usize, _slot: u64) {
        self.waste(open);
    }
    /// Makes the graphics queue wait for any pending sixth-queue work in front of the commands that follow `token` (`sun_tiled_queue`).
    fn join_beside(&self, _token: usize, _slot: Option<u64>) {}
    /// The engine closes its list `token`, and ours with the number `name` goes on: it runs in front of a later one of the engine's.
    /// (`change`: from which kind to which, where it is one.)
    fn over(&self, _token: usize, _name: u64, _change: Option<Kinds>) {}
    /// Nothing in it is worth running.
    fn waste(&self, open: Open);
    /// The same for one nothing was recorded in: it never went on over a place ([`Self::over`]), so nobody looks for it.
    fn unused(&self, open: Open) {
        self.waste(open);
    }
    /// Runs `f` when there is no list that was begun and that the card is not through with; none is begun meanwhile. An error: it did not come to
    /// that soon; so many were not sent yet, and so many the card had.
    fn still(&self, f: &mut dyn FnMut()) -> Result<(), [usize; 2]>;
    /// Whether the card is through with every list that was begun before `when`, and none of those is still being recorded.
    fn through(&self, when: Instant) -> bool;
    /// When a list was begun, as [`Self::through`] has it. (To the tick: whoever waits for a list that is his own waits in vain.)
    fn since(&self, _: &Open) -> Instant {
        Instant::now()
    }
}

/// Everything recorders share.
pub(crate) struct Renderer {
    pub(crate) device: ID3D12Device,
    pub(crate) engine: Engine,
    pub(crate) space: Arc<Space>,
    pub(crate) textures: Arc<Textures>,
    pub(crate) views: Arc<Views>,
    /// Pieces of the tables' buffer behind the persistent words.
    pieces: Blocks,
    /// Frames that waited for blocks at their end.
    short: Short,
    pub(crate) programs: Programs,
    pub(crate) lists: Arc<dyn Lists>,
    pub(crate) ends: Ends,
    uploads: Uploads,
    queries: Queries,
    /// Indirect arguments: draws, indexed draws, dispatches, mesh draws.
    signatures: [ID3D12CommandSignature; 4],
    nothing: Unbound,
    pub(crate) kept: Kept,
    pub(crate) rays: Rays,
    estimate: Estimate,
    pub(crate) counts: Counts,
    /// Entries of ready tables the engine has written.
    pub(crate) ready_written: Apart,
    whys: Mutex<HashMap<String, u64>>,
}

/// Makes the numbers since the start ([`Counts`], for all recorders) and those a recorder has counted since it gave its own in ([`Tally`]). A line
/// of the processor's cache that several threads write costs each of them more than the work that is counted there.
macro_rules! counts {
    ($($(#[$doc:meta])* $name:ident,)*) => {
        /// Since the start.
        #[derive(Default)]
        pub(crate) struct Counts {
            $($(#[$doc])* pub(crate) $name: AtomicU64,)*
        }

        #[derive(Default)]
        pub(crate) struct Tally {
            $($name: u64,)*
        }

        impl Counts {
            fn take(&self, tally: &mut Tally) {
                let t = std::mem::take(tally);
                $(if t.$name != 0 {
                    self.$name.fetch_add(t.$name, Relaxed);
                })*
            }
        }
    };
}

counts! {
    /// Calls with barriers, the layouts they change, and of those what a list began with and what copies did.
    barriers,
    changes,
    entered,
    handed,
    /// Copies of depth to where shaders write it that were left out, because the engine writes it anew.
    anew,
    /// Planes of depth with a stencil that were not copied there or back, because both sides were the same (`TWIN_PLANES`).
    alike,
    /// Textures shaders were to write that stayed at home for a whole list, as nothing in it could write them (`WRITTEN_LATE`).
    stayed,
    /// Planes of two-plane depth textures that stayed at home for a whole list (`TWIN_PLANES_LATE`).
    stayed_planes,
    /// Forward two-plane depth hand-overs skipped before `CS_GenerateMaterialMasks` (`MASKS_WHOLE`).
    masks_whole,
    draws,
    dispatches,
    indirect,
    clears,
    /// Those of a depth or stencil through a view that only tests it: nothing is cleared.
    kept,
    copies,
    /// `CS_DepthCopy` dispatches replaced with direct `CopyResource` (`DEPTH_COPY_DIRECT`).
    depth_copied,
    lists,
    wasted,
    /// Left out: no target or no program (those the engine has not made a pipeline for yet: it leaves them out too), a quad mask that
    /// leaves nothing.
    left_out,
    not_made,
    /// Of those, the dispatches.
    not_made_compute,
    /// Draws that waited for another thread to make their pipeline's object.
    met,
    masked,
    /// Tables put together for a draw, their words, and ready ones that needed words of their own.
    tables,
    table_words,
    ready_copied,
    /// Tables the engine has made itself, bound anew.
    ready,
    runs,
    /// Those that lie in a row already, and those another draw of the frame had copied.
    runs_in_place,
    runs_again,
    /// Constants copied for a list, and their bytes.
    beside,
    beside_bytes,
    /// Graphics pipeline key lookups resolved from the recorder's [`KeyBook`] (`PIPELINE_KEYS`), and misses.
    pipeline_key_hits,
    pipeline_key_misses,
    /// Non-persistent table entries checked and reused across in-list table rebuilds (`KEEP_TABLE_CELLS`).
    table_cells_checked,
    table_cells_kept,
}

impl Renderer {
    #[expect(clippy::too_many_arguments, reason = "the parts it is made of")]
    pub(crate) fn new(
        device: &ID3D12Device,
        engine: Engine,
        space: Arc<Space>,
        textures: Arc<Textures>,
        views: Arc<Views>,
        programs: Programs,
        lists: Arc<dyn Lists>,
    ) -> Result<Renderer, String> {
        let signature = |kind, stride| {
            let argument = D3D12_INDIRECT_ARGUMENT_DESC { Type: kind, ..Default::default() };
            let desc = D3D12_COMMAND_SIGNATURE_DESC { ByteStride: stride, NumArgumentDescs: 1, pArgumentDescs: &argument, NodeMask: 0 };
            let mut s: Option<ID3D12CommandSignature> = None;
            // SAFETY: the description lives for the call.
            unsafe { device.CreateCommandSignature(&desc, None, &mut s) }.map_err(err("an indirect signature"))?;
            s.ok_or_else(|| "no indirect signature".to_owned())
        };
        let of = Arc::downgrade(&views);
        textures.on_birth(Box::new(move |object| {
            if let Some(views) = of.upgrade() {
                views.born(object);
            }
        }));
        let of = Arc::downgrade(&views);
        textures.on_sharing(Box::new(move |object, old_id| {
            if let Some(views) = of.upgrade() {
                views.shares(object, old_id);
            }
        }));
        let of = Arc::downgrade(&space);
        textures.on_leaving(Box::new(move |address, len| {
            if let Some(space) = of.upgrade() {
                space.no_longer(address, len);
            }
        }));
        let (of, all) = (Arc::downgrade(&views), lists.clone());
        textures.on_want_of_room(Box::new(move |these| {
            let (due, mut old) = (super::reset::is_due(), None);
            let (part, mut levels) = (super::upscaler::taken_part(), None);
            let still = all.still(&mut || {
                if let Some(views) = of.upgrade() {
                    views.let_go_of(these);
                    levels = part.and_then(|part| views.samplers_follow(part));
                }
                if due.is_some() {
                    old = Some(super::reset::takes());
                }
            });
            match (old, due) {
                (Some(old), _) => old.goes(),
                (None, Some(began)) => super::reset::again(began),
                (None, None) => {}
            }
            match (part, levels) {
                (Some(part), Some([_, 0])) if part < 0.999 => {
                    tracing::info!("PC renderer: the game began in native size, so its textures get the finer levels for {part:.3} of the width at the next start only");
                }
                (Some(part), Some([written, of])) if written != 0 => {
                    tracing::info!("PC renderer: the levels of textures go with the size: {written} of {of} samplers anew for {part:.3} of the output's width");
                }
                _ => {}
            }
            still
        }));
        Ok(Renderer {
            signatures: [
                signature(D3D12_INDIRECT_ARGUMENT_TYPE_DRAW, 16)?,
                signature(D3D12_INDIRECT_ARGUMENT_TYPE_DRAW_INDEXED, 20)?,
                signature(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH, 12)?,
                signature(D3D12_INDIRECT_ARGUMENT_TYPE_DISPATCH_MESH, 12)?,
            ],
            pieces: Blocks::new((views.tables.bytes - WORDS) / PIECE, asked_for("XIAOHU_NATIVE_PC_TABLE_PIECES")),
            short: Short::default(),
            nothing: Unbound::new(device, || nothing(device, careful::on(Part::Nothing)))?,
            kept: Kept::new(space.clone()),
            rays: Rays::new(device, space.mapper())?,
            estimate: Estimate::default(),
            uploads: Uploads::new(device),
            queries: Queries::default(),
            device: device.clone(),
            engine,
            space,
            textures,
            views,
            programs,
            lists,
            ends: Ends::default(),
            counts: Counts::default(),
            ready_written: Apart::default(),
            whys: Mutex::default(),
        })
    }

    /// Bytes of card memory currently held by transfer upload chunks.
    pub(super) fn uploads_bytes(&self) -> u64 {
        self.uploads.bytes_on_card()
    }

    /// The texture of an object, if something was done with it so far or is now (`written`: shaders are to write it).
    pub(crate) fn texture(&self, object: usize, written: bool) -> Option<Arc<Tex>> {
        // (What is about to be written is no dead one from here on.)
        let there = if written { self.textures.touched(object) } else { self.textures.get(object) };
        if there.is_none() && !written {
            return None;
        }
        let tex = there.or_else(|| match resources::what(object) {
            Some(What::Texture { desc, .. }) if Shape::of(&desc).drawn() => self.textures.of(object, &desc),
            _ => None,
        })?;
        if written {
            self.textures.twin(object, &tex);
        }
        Some(tex)
    }

    /// The texture of the API object `object` is one the card writes: what is in it is in ours, and not in the title's memory.
    pub(crate) fn draws(&self, object: usize) -> bool {
        let drawn = || matches!(resources::what(object), Some(What::Texture { desc, .. }) if Shape::of(&desc).drawn());
        match self.textures.get(object) {
            Some(t) => !t.depth() && t.title.samples == 1,
            None => drawn(),
        }
    }

    /// Counts why something was not drawn, or not as the engine wants it.
    pub(crate) fn why(&self, why: &str) {
        let mut n = self.whys.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = n.get_mut(why) {
            *c += 1;
        } else if n.len() < 200 {
            tracing::warn!(why, "PC renderer: something is not drawn as the engine wants it (counted from here on)");
            n.insert(why.to_owned(), 1);
        }
    }

    /// The same, and says the first few whole.
    pub(crate) fn why_of(&self, why: &str, what: impl FnOnce() -> String) {
        let first = self.whys.lock().unwrap_or_else(|e| e.into_inner()).get(why).is_none_or(|n| *n < 6);
        if first {
            tracing::info!(what = what(), why, "PC renderer: for example");
        }
        self.why(why);
    }

    /// The bytes at a title address as the card has them now, for people: 16 a line, as words and as numbers.
    fn bytes_at(&self, address: u64, len: u64) -> String {
        let len = len.min(LOOKED) & !3;
        let mut words = vec![0u32; (len / 4) as usize];
        // SAFETY: the room is that large. (Somebody may write the bytes meanwhile: they are for people to look at.)
        if !unsafe { self.space.read(address, words.as_mut_ptr().cast(), len) } {
            return "  no memory\n".into();
        }
        let mut text = String::new();
        for (i, row) in words.chunks(4).enumerate() {
            let hex: Vec<String> = row.iter().map(|w| format!("{w:08x}")).collect();
            let numbers: Vec<String> = row.iter().map(|&w| format!("{:.6e}", f32::from_bits(w))).collect();
            text.push_str(&format!("  {:4x}: {} | {}\n", 16 * i, hex.join(" "), numbers.join(" ")));
        }
        text
    }

    /// What a view's record says, for people.
    ///
    /// # Safety
    /// A record of the engine's, or 0.
    pub(crate) unsafe fn of_record(&self, record: u64) -> String {
        if record == 0 {
            return "-".into();
        }
        let of = |resource: Name| match resource.what() {
            Some(What::Buffer { address, bytes }) => format!("buffer {:#x}+{bytes:#x}", self.space.title_address(address)),
            Some(What::Texture { desc, .. }) => match self.textures.get(resource.object) {
                Some(t) => format!("tex{}", t.id),
                None => format!("file({}x{} format {})", desc[4], desc[6], desc[8]),
            },
            None => format!("nobody's {:#x}", resource.object),
        };
        // SAFETY: the caller's.
        unsafe {
            match self.views.read(record) {
                Some(Says::Constant { address, size }) => format!("{:#x}+{size:#x}", self.space.title_address(address)),
                Some(Says::Shader { resource, desc } | Says::Unordered { resource, desc }) => {
                    let words = desc.filter(|d| d[1] == 1 || self.textures.get(resource.object).is_none());
                    of(resource) + &words.map_or(String::new(), |d| format!("{d:x?}").replace(", ", ","))
                }
                Some(Says::Placed { resource, desc, .. }) => {
                    let address = u64::from(desc[10]) | u64::from(desc[11]) << 32;
                    let ours = || {
                        let object = self.textures.target_at(address).or_else(|| self.textures.copied_at(address))?;
                        self.textures.get(object).map(|t| format!("tex{}", t.id))
                    };
                    match ours().filter(|_| resource[0] != D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32) {
                        Some(tex) => format!("{tex}@{address:#x}[{:x},{:x}]", desc[0], desc[1]),
                        None => format!("placed({}x{},f{},{address:#x})", resource[4], resource[6], desc[0]),
                    }
                }
                None => format!("nothing{:x?}", get::<[u32; 8]>(record as usize)).replace(", ", ","),
            }
        }
    }

    /// The engine ended a frame. What is given back by the number of frames goes on if it counts ([`super::ends`]).
    pub(crate) fn frame(&self) {
        super::card::look();
        rr::frame();
        // (In this order: see [`Blocks::frame`]. They go by the card alone, whether the frame counts or not.)
        let through = |when| self.lists.through(when);
        let taken = [&self.pieces, &self.views.blocks].map(Blocks::taken);
        self.ends.ended();
        self.pieces.frame(taken[0], through);
        self.views.blocks.frame(taken[1], through);
        /// So long a frame waits at the most: longer than the card has several of them, and no game that stands.
        const LONGEST: Duration = Duration::from_millis(100);
        let held = [&self.pieces, &self.views.blocks].iter().filter_map(|b| b.makes_room(LONGEST, through)).max();
        self.short.frame(Instant::now(), held, self.space.counts.no_second.load(Relaxed));
        gap::booked("room for tables and constants");
        if !self.ends.frame(Instant::now(), through) {
            return;
        }
        self.kept.frame();
        self.uploads.frame();
        gap::booked("what is kept of draws, uploads");
        self.space.frame();
        gap::booked("memory");
        let hangs = self.ends.hangs();
        self.textures.frame_with(through, hangs, |these| self.views.wait_again(these));
        super::ngx_memory::frame();
        gap::booked("the textures");
        self.views.hangs.store(hangs, Relaxed);
        self.views.frame();
        if let Some([written, of]) = self.views.turn_samplers() {
            // (In the log a few times: whoever reads what a part is worth sees there that its turns did something.)
            static TOLD: AtomicU64 = AtomicU64::new(0);
            if TOLD.fetch_add(1, Relaxed) < 8 {
                tracing::info!("PC renderer: a part that changes samplers turned: {written} of {of} are others now");
            }
        }
        gap::booked("the views");
        if let Some(watch) = &self.rays.watch {
            watch.frame(through);
        }
        self.rays.frame();
        self.views.structures(&self.rays);
        gap::booked("the rays");
    }

    /// What there is only so much of ([`super::room_left`]), and what happened for want of it.
    pub(super) fn limits(&self) -> (Vec<Limit>, Vec<(&'static str, u64)>) {
        let n = |v: &AtomicU64| v.load(Relaxed);
        let ((seconds, of), (aside, of_aside)) = (self.space.seconds(), self.space.aside());
        let states = self.programs.pipelines.stats();
        let mut all = vec![
            Limit::new("second_addresses", seconds, 0, of),
            Limit::new("low_addresses_of_ours", aside, 0, of_aside),
            self.pieces.limit("table_pieces"),
            // (Those nobody wanted for longest go then.)
            Limit::new("pipelines", states.made.saturating_sub(states.gone), 0, self.programs.pipelines.most() as u64).may_be_full(),
        ];
        let mut counts = vec![
            ("second_addresses_asked_lately", self.space.seconds_lately()),
            ("second_addresses_back", n(&self.space.counts.second_back)),
            ("second_addresses_longest_us", n(&self.space.counts.second_longest)),
            ("without_a_second_address", n(&self.space.counts.no_second)),
            ("the_longest_row_without", n(&self.space.counts.second_refused)),
            ("second_addresses_free_then", n(&self.space.counts.second_free_then)),
            ("constants_copied", self.kept.numbers().0),
            ("pieces_waited", n(&self.pieces.waited)),
            ("pieces_longest_us", n(&self.pieces.longest)),
            ("pieces_over", n(&self.pieces.over)),
            ("draws_left_out_for_room", n(&self.short.left_out[0])),
            ("computing_left_out_for_room", n(&self.short.left_out[1])),
            ("frames_that_waited_for_room", n(&self.short.frames)),
            ("the_longest_of_them_us", n(&self.short.longest)),
            ("views_shared", n(&self.short.shared)),
        ];
        self.views.limits(&mut all, &mut counts);
        (all, counts)
    }

    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        let mut whys: Vec<(String, u64)> = self.whys.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|(k, v)| (k.clone(), *v)).collect();
        whys.sort_by_key(|(_, c)| std::cmp::Reverse(*c));
        whys.truncate(16);
        format!(
            "recorded: {} draws, {} dispatches ({} of both with arguments of the card's), {} clears ({} of a depth that is only tested: kept), {} copies in {} lists ({} with nothing in them); left out {} ({} of them because the engine has no pipeline for them yet, {} of these dispatches; {} draws waited for one) and {} by \
             their quad mask; {} tables of {} words, {} ready ones ({} copied); {} runs of views copied, {} in place, {} copied before in the frame; {} entries of ready tables written; {} constants copied for a list ({} KiB); pieces: at most {} a frame, {} too \
             many; {whys:?}",
            n(&c.draws),
            n(&c.dispatches),
            n(&c.indirect),
            n(&c.clears),
            n(&c.kept),
            n(&c.copies),
            n(&c.lists),
            n(&c.wasted),
            n(&c.left_out),
            n(&c.not_made),
            n(&c.not_made_compute),
            n(&c.met),
            n(&c.masked),
            n(&c.tables),
            n(&c.table_words),
            n(&c.ready),
            n(&c.ready_copied),
            n(&c.runs),
            n(&c.runs_in_place),
            n(&c.runs_again),
            self.ready_written.load(Relaxed),
            n(&c.beside),
            n(&c.beside_bytes) >> 10,
            n(&self.pieces.most),
            n(&self.pieces.over),
        ) + &format!(
            "; {} barriers with {} changes of layouts ({} at the beginning of a list, {} by a copy, {} without one, {} planes of depth not, as both sides were the same, {} stayed at home for a list)",
            n(&c.barriers),
            n(&c.changes),
            n(&c.entered),
            n(&c.handed),
            n(&c.anew),
            n(&c.alike),
            n(&c.stayed)
        ) + &if n(&c.depth_copied) != 0 {
            format!("; {} depth copies in place of CS_DepthCopy", n(&c.depth_copied))
        } else {
            String::new()
        } + &if n(&c.stayed_planes) != 0 {
            format!("; {} depth planes stayed at home", n(&c.stayed_planes))
        } else {
            String::new()
        } + &if n(&c.masks_whole) != 0 {
            format!("; {} material-mask copies skipped", n(&c.masks_whole))
        } else {
            String::new()
        } + &if n(&c.pipeline_key_hits) != 0 || n(&c.pipeline_key_misses) != 0 {
            format!("; {} pipeline keys hit ({} missed)", n(&c.pipeline_key_hits), n(&c.pipeline_key_misses))
        } else {
            String::new()
        } + &if n(&c.table_cells_checked) != 0 {
            format!("; {} of {} transient table cells kept", n(&c.table_cells_kept), n(&c.table_cells_checked))
        } else {
            String::new()
        } + &super::ngx_memory::line().map_or(String::new(), |line| format!("; {line}"))
    }
}

/// How long a draw waits for a pipeline's object that another thread is making. (One takes well under a millisecond. The engine's list may be long.)
const LONGEST_FOR_ANOTHER: Duration = Duration::from_millis(5);

/// Waits until `there` or for so long; whether it is there.
fn soon(longest: Duration, there: impl Fn() -> bool) -> bool {
    let began = Instant::now();
    loop {
        if there() {
            return true;
        }
        if began.elapsed() >= longest {
            return false;
        }
        std::thread::yield_now();
    }
}

/// What a draw draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Work {
    Vertices { count: u32, instances: u32, first: u32 },
    Indices { count: u32, instances: u32, first: u32, base: i32 },
    Groups { count: u32 },
    /// Arguments the card reads at a title address: of [`Work::Vertices`], [`Work::Indices`] or [`Work::Groups`] (0, 1, 3).
    Indirect { kind: usize, address: u64 },
}

impl Work {
    /// Whether it may be one picture over the whole screen: a few corners drawn once, or so many as only the card knows. (Meshes never are.)
    fn may_fill_the_screen(self) -> bool {
        const FEW: u32 = 6;
        match self {
            Work::Vertices { count, instances, .. } | Work::Indices { count, instances, .. } => count <= FEW && instances <= 1,
            Work::Groups { .. } => false,
            Work::Indirect { kind, .. } => kind != 3,
        }
    }
}

/// The pixel program that draws the lit windows of buildings far away.
const FAR_WINDOWS: u64 = 0xa09d_cf11_2c93_45a7;

/// The program that finds out which of them are to be seen. Whatever comes behind it waits for it: not only the draw above reads what it wrote.
const WHICH_WINDOWS: u64 = 0xa1f6_cdf8_8749_60a9;

/// The programs that weigh the picture for the exposure, with depth and without: they add up how many pixels are how bright, and read the sums. The dispatch
/// in front of the first (`d511f57ab09c0a90`) empties the counts, and the engine says no wait between the two; what it says between the sums and their
/// reader names reads alone. A card that runs two of them at once finds nothing in the counts, the exposure rises to its end, and the picture is
/// white under the interface. Our classic engine has the same waits (`exposure_waits`).
const WEIGH: [u64; 4] = [0x214c_ae4f_6e1e_f745, 0xe622_b718_b6d9_b057, 0xbf7d_40e7_0aec_fd3f, 0x647d_1f74_5d5a_8a3a];

/// Whether something may be done to a texture before or behind a barrier of the engine's that none of our own changes of layout waits for. What is copied
/// into is at home as what is read is, and what shaders write stays in its layout from one dispatch to the next; targets and depth have barriers of
/// their own on both sides ([`Tracker::bind`]).
pub(super) fn at_the_same_place(layouts: [u32; 2], access: [u32; 2]) -> bool {
    // (`COMMON`, `UNORDERED_ACCESS`, `COPY_DEST`, `RESOLVE_DEST`, and the console's own for a picture that is shown. The engine has no others that anybody
    // writes in: its states become 0, 2 to 11, 19, 31 and `UNDEFINED`, `+0x4dbffb0`; 19 is the graphics queue's own for reading.)
    // (A target or depth that stays one has no change of layout at all: then only the engine's own words order what is drawn on both sides.)
    let stays = layouts[0] == layouts[1] && matches!(layouts[0], 2 | 4);
    stays || matches!(layouts[0], 0 | 3 | 8 | 10 | 31) || matches!(layouts[1], 0 | 8 | 10 | 31) || access[1] & NOTHING_DONE == 0 && access[1] & (COPY_DEST | RESOLVE_DEST) != 0
}

/// `D3D12_BARRIER_ACCESS_NO_ACCESS`.
const NOTHING_DONE: u32 = 0x8000_0000;

/// Whether a texture barrier leaves `UNORDERED_ACCESS` for a read/copy/discard layout whose accesses
/// are already synchronized by our `Layout::Written -> Layout::Home` texture barrier (even when
/// `targets_left_out` restricts `Layout::Home` to `ALL_SHADING | COPY`).
pub(super) fn written_to_home_reads(layouts: [u32; 2]) -> bool {
    const SRV: u32 = D3D12_BARRIER_LAYOUT_SHADER_RESOURCE.0 as u32;
    const COPY_SRC: u32 = D3D12_BARRIER_LAYOUT_COPY_SOURCE.0 as u32;
    const DIRECT_READ: u32 = D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_GENERIC_READ.0 as u32;
    const DIRECT_SRV: u32 = D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_SHADER_RESOURCE.0 as u32;
    const UNDEFINED: u32 = D3D12_BARRIER_LAYOUT_UNDEFINED.0 as u32;
    layouts[0] == WRITTEN && matches!(layouts[1], SRV | COPY_SRC | DIRECT_READ | DIRECT_SRV | UNDEFINED)
}

/// What a program may write of textures through one view it has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MayWrite {
    Nothing,
    /// The texture of this object of the engine's, if it is one.
    Of(usize),
    /// Nobody can say: any.
    Any,
}

/// What a program may write through a view that says this. `by_word`: it takes the view by its place in the heap; else it has a register for writing for it.
///
/// `named` ([`WRITTEN_NAMED`]): of memory without an object, a view of a buffer writes no texture, and nor does one for reading alone that is taken by its place:
/// what the card finds there is a view for reading, for our slot is made by the same word (`Views::describe`), and through such a one nothing can be written.
/// Without `named` each of those may be any, as before. A view for reading of an object of the engine's counts as written either way.
fn may_write(says: Option<&Says>, by_word: bool, named: bool) -> MayWrite {
    match says {
        Some(Says::Unordered { resource, .. } | Says::Shader { resource, .. }) => MayWrite::Of(resource.object),
        Some(Says::Constant { .. }) => MayWrite::Nothing,
        Some(Says::Placed { unordered, resource, .. }) if named && (resource[0] == D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32 || by_word && !*unordered) => MayWrite::Nothing,
        // (Memory without an object, or nothing that can be read.)
        Some(Says::Placed { .. }) | None => MayWrite::Any,
    }
}

/// Whether a draw waits for what dispatches wrote although the engine does not say so. One dispatch writes which windows far away are to be seen,
/// and how many, right before the draw whose arguments and shaders read both; the engine's own barriers do not cover that (windows stay white or
/// flash at night). Found by BUZZARDGTA, the wait by Obuk0: NOTICE#04 0.9.0 (`NOTICE#02-gpu`, #4360), GPL-3.0-or-later.
fn waits_for_windows(pixel: Option<u64>, work: Work) -> bool {
    pixel == Some(FAR_WINDOWS) && matches!(work, Work::Indirect { .. })
}

/// `CS_DepthCopy`, which takes a lamp's kept map of shadows into the one that is drawn into ([`LAMP_MAPS_WHOLE`]), and how many points each of its groups
/// writes: it has no way out and no bounds, 16 by 16 threads with 2 by 2 points each. In 40 written-down frames each of its 264 dispatches wrote all of a texture.
const DEPTH_COPY: u64 = 0xec98_2aaa_dc62_3a49;
const DEPTH_COPIED: [u32; 3] = [32, 32, 1];
/// `CS_GenerateMaterialMasks`, which unconditionally writes every pixel of both planes of the material-masks depth+stencil texture (`MASKS_WHOLE`).
const MATERIAL_MASKS: u64 = 0xf0c9_1b4d_2578_f5bf;
const MATERIAL_MASKS_BY: [u32; 3] = [8, 8, 1];

/// Whether a `CS_DepthCopy` (`ec982aaadc623a49`) dispatch copies every texel of `src` 1:1 into `dst`,
/// so `CopyResource(dst, src)` produces the exact same bits without depth-twin hand-over copies.
#[allow(clippy::too_many_arguments)]
fn can_direct_depth_copy(
    src: &Shape,
    src_depth: bool,
    src_format: u32,
    src_planes: u32,
    src_part: super::decode::Part,
    dst: &Shape,
    dst_depth: bool,
    dst_format: u32,
    dst_planes: u32,
    dst_part: super::decode::Part,
    groups: [u32; 3],
) -> bool {
    let slices = dst.slices();
    let whole = super::decode::Part { first_mip: 0, mips: 1, first_slice: 0, slices, plane: 0 };
    src_depth
        && dst_depth
        && src_planes == 1
        && dst_planes == 1
        && !src.volume()
        && src.dimension == dst.dimension
        && src.width == dst.width
        && src.height == dst.height
        && src.slices() == slices
        && src.mips.max(1) == 1
        && dst.mips.max(1) == 1
        && src.samples == 1
        && dst.samples == 1
        && src_format == dst_format
        && src_part == whole
        && dst_part == whole
        && u64::from(groups[0].saturating_mul(DEPTH_COPIED[0])) >= dst.width
        && groups[1].saturating_mul(DEPTH_COPIED[1]) >= dst.height
        && groups[2] == slices
}

/// The mesh program of the pieces of plants a car throws up in the fields. Each of its draws writes memory that the next one may write, and the engine says no
/// wait between them: an RX 7900 XT is reported to stop for good where several run at once.
const FIELD_PLANTS: u64 = 0xb092_3317_5cb8_6373;

/// Whether each draw of mesh program `mesh` waits for those before it. (RX 7000 cards with AMD's own driver, under Windows. No other draw waits, and the
/// picture is the same. `asked`: `XIAOHU_NATIVE_RADEON_PLANTS`.)
fn in_turn(mesh: Option<u64>, card: Option<Radeon>, wine: bool, asked: bool) -> bool {
    mesh == Some(FIELD_PLANTS) && card == Some(Radeon::Rdna3) && !wine && asked
}

/// The same on this card for [`FIELD_PLANTS`]: asked once, for it is asked at every draw.
fn plants_in_turn() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| in_turn(Some(FIELD_PLANTS), super::card::radeon(), crate::panels::on_wine(), crate::system::ram::on("XIAOHU_NATIVE_RADEON_PLANTS")))
}

/// Whether an indirect call of `kind` takes the number of its groups for the number of its commands as well (`mesh`: [`EMPTY_MESH`]; `dispatch`:
/// [`EMPTY_DISPATCH`], the same for a dispatch and its groups in x). Most is one, so a mesh draw whose
/// groups were all left out by the card runs no command at all, and any other the one it had. The first word of what the card reads for a mesh draw is that
/// number. It is read when the arguments themselves are, by the same stage and access, so what waits for the ones waits for the other.
/// (After EngineHook 3.3, GPL-3.0-or-later, `console/list/indirect_mesh.rs`, `Records::Counted`.)
fn counts_itself(kind: usize, mesh: impl Fn() -> bool, dispatch: impl Fn() -> bool) -> bool {
    match kind {
        2 => dispatch(),
        3 => mesh(),
        _ => false,
    }
}

/// Byte offset inside an indirect argument buffer to pass as `CountBufferOffset` when `kind` counts itself.
/// `DrawInstanced` (`0`) and `DrawIndexedInstanced` (`1`) use [`super::empty_draw`] (`+4` for `InstanceCount`, or `+0` for `VS_Decal`'s
/// `VertexCountPerInstance`) when `at` is 4-byte aligned; `Dispatch` (`2`) and `DispatchMesh` (`3`) use word 0 (`+0`).
fn indirect_count_offset(kind: usize, at: u64, draw: impl Fn() -> Option<u64>, mesh: impl Fn() -> bool, dispatch: impl Fn() -> bool) -> Option<u64> {
    match kind {
        0 | 1 if at.is_multiple_of(4) => draw().and_then(|off| at.checked_add(off)),
        2 | 3 if counts_itself(kind, &mesh, &dispatch) => Some(at),
        _ => None,
    }
}

/// Whether a dispatch may come with a count here: not under Wine. vkd3d, which vkd3d-proton began as, leaves a dispatch out altogether when a count comes
/// with it ("Count buffers not supported for indirect dispatch"; a draw's count it knows), and nobody has tried what today's does. Asked once, and only where
/// [`EMPTY_DISPATCH`] is on.
fn dispatch_counts_here() -> bool {
    static HERE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HERE.get_or_init(|| {
        let wine = crate::panels::on_wine();
        if wine {
            tracing::info!("PC renderer: XIAOHU_NATIVE_PC_EMPTY_DISPATCH does nothing under Wine: a dispatch with a count may not run there at all");
        }
        !wine
    })
}

/// Two programs that gather light along rays. Radeons are reported to stop at the first of them on the way into the world unless all that was written in front of
/// each and by each is waited for. (Our classic engine has the same on such cards by itself: `XIAOHU_RT_GATHER_BARRIER`.)
const GATHERS: [u64; 2] = [0x3592_426e_3e91_42d8, 0xb58e_b3ca_6ee4_6427];

/// Whether the dispatch of `program` waits in front and behind. (`wanted`: AMD's own driver, under Windows, and not `XIAOHU_NATIVE_RADEON_GATHERS=0`.)
fn gathers(program: Option<u64>, wanted: bool) -> bool {
    wanted && program.is_some_and(|p| GATHERS.contains(&p))
}

/// The same on this card, asked once.
fn gathers_in_turn() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| super::filling::amds_compiler() && crate::system::ram::on("XIAOHU_NATIVE_RADEON_GATHERS"))
}

/// What stands for constants and raw bytes nobody bound. (`without_end`: [`nothing_without_end`]. Where that cannot be had it is as on every other card: it
/// stops no start.)
fn nothing(device: &ID3D12Device, without_end: bool) -> Result<Mapped, String> {
    if without_end {
        match nothing_without_end(device) {
            Ok(made) => return Ok(made),
            Err(why) => tracing::warn!("PC renderer: what nobody bound has {} KiB as on other cards: {why}", NOTHING >> 10),
        }
    }
    Mapped::new(device, NOTHING)
}

/// In place of [`NOTHING`] with [`Part::Nothing`]: addresses for all that 32 bits reach, and no memory. What is read there is nought, and what is written
/// is lost, as in the windows ([`super::space`]) where nothing lies.
fn nothing_without_end(device: &ID3D12Device) -> Result<Mapped, String> {
    const BYTES: u64 = 4 << 30;
    let desc = super::space::buffer_desc(BYTES, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
    let mut resource: Option<ID3D12Resource> = None;
    // SAFETY: a plain creation.
    unsafe { device.CreateReservedResource(&desc, D3D12_RESOURCE_STATE_COMMON, None, &mut resource) }.map_err(err("addresses with nothing behind them"))?;
    let resource = resource.ok_or("no addresses with nothing behind them")?;
    // SAFETY: a plain query.
    let va = unsafe { resource.GetGPUVirtualAddress() };
    careful::lies(va, BYTES, careful::NOTHING, 0);
    Ok(Mapped { resource, va, cpu: 0, bytes: BYTES, short: 0 })
}

/// So many programs that shade hits run beside each other at the most with [`Part::Hits`]. (The engine has some hundreds in a row, with no wait between them.)
const HITS_TOGETHER: u32 = 16;

/// The programs of that row, by what the engine calls them.
fn shades_hits(title: &str) -> bool {
    title == super::light::SHADES_HITS || title == "CS_DummyResolve"
}

/// Whether a dispatch waits for all before it, and how many that shade hits have run since the last such wait. `shades`: it is one; `run`: how many had, 0
/// where the one before was none.
fn turn_of_hits(shades: bool, run: u32) -> (bool, u32) {
    match (shades, run) {
        (false, 0) => (false, 0),
        (false, _) => (true, 0),
        (true, 0 | HITS_TOGETHER) => (true, 1),
        (true, _) => (false, run + 1),
    }
}

/// Where a table's entry leads.
#[derive(Clone, Copy, Debug)]
struct Cell {
    /// The engine's record (0: nobody bound anything and the layout does not say what stands for it).
    record: u64,
    /// Its slot in our heap, or [`NONE`]: a view made for one draw that none was made for yet.
    slot: u32,
    /// The word with its short address, 0 where it has none (persistent records: ask their slot).
    short: u32,
    /// The card's address of its bytes (0: no bytes).
    va: u64,
    /// Whether `slot`, `short` and `va` are found out.
    known: bool,
}

const EMPTY: Cell = Cell { record: 0, slot: NULL, short: 0, va: 0, known: true };

/// Snapshot of a resolved non-persistent buffer or constant entry so an in-list table rebuild can verify and keep its [`Cell`] (`KEEP_TABLE_CELLS`).
#[derive(Clone, Copy)]
struct CellSnap {
    /// The 32-byte engine record when the cell was resolved (`words[0] == 0` means not reusable).
    words: Words,
    /// Title address verified via [`Space::va`] before reuse.
    address: u64,
    /// Byte shift added to `Space::va(address)` (`0` for constants, `v.shift` for buffer views).
    shift: u32,
}

impl CellSnap {
    const NONE: Self = Self { words: [0; 8], address: 0, shift: 0 };
}

/// Which table words a cached entry of a table holds: the plan and stage whose special entries it was built for, the
/// title's slot and whether raw views carry their shift. (Of a table without such entries plan, stage and slot are 0.)
#[derive(Clone, Copy, PartialEq, Eq)]
struct WordsKey {
    packed: bool,
    plan: usize,
    stage: u32,
    slot: u8,
}

/// One of the engine's tables as it is bound now.
#[derive(Default)]
struct Table {
    /// What it was made from: the layout and the ready table's address.
    layout: usize,
    /// Canonical ID of the layout's contents (`LayoutBook`), 0 when built without `FAST_TABLES`.
    layout_id: u32,
    ready: u64,
    dirty: bool,
    /// The slot of the first record of a ready table; [`NONE`]: the cells say what is in it.
    run: u32,
    cells: Vec<Cell>,
    /// Snapshots parallel to `cells` while `KEEP_TABLE_CELLS` is active; cleared on every list boundary (`Recorder::begin`).
    snaps: Vec<CellSnap>,
    /// Reusable backing storage holding the previous table's cells/snapshots during an in-list rebuild.
    prev_cells: Vec<Cell>,
    prev_snaps: Vec<CellSnap>,
    /// A number no other content has (0: there is no table).
    stamp: u64,
    /// Words written for it: for whose special entries, and where.
    words: Vec<(WordsKey, u64)>,
}

/// Assigns a collision-free canonical ID (`>= 1`) to each distinct engine `TableLayout` content `(size, counts, lines)`.
///
/// Address lookups stay valid only while [`super::book::described`] is unchanged (so a freed program whose address is reused cannot alias an old layout).
/// Bucket entries hold owned copies of the layout words so no previously seen engine pointer is ever dereferenced again.
#[derive(Default)]
struct LayoutBook {
    described: u64,
    by_addr: Map<usize, u32>,
    by_hash: Map<u64, Vec<(u32, u16, [u8; 3], Box<[u32]>)>>,
    next: u32,
}

impl LayoutBook {
    /// # Safety
    /// `layout` is a live engine `TableLayout` (lives as long as its program).
    #[inline]
    unsafe fn id(&mut self, layout: super::engine::TableLayout) -> u32 {
        // SAFETY: caller's contract.
        unsafe { self.id_at(layout.address()) }
    }

    /// # Safety
    /// `addr` points to a live engine `TableLayout` (lives as long as its program).
    #[inline]
    unsafe fn id_at(&mut self, addr: usize) -> u32 {
        let now = super::book::described();
        if self.described != now {
            self.by_addr.clear();
            self.described = now;
        }
        if let Some(&id) = self.by_addr.get(&addr) {
            return id;
        }
        // SAFETY: caller's contract.
        unsafe { self.insert(addr) }
    }

    #[cold]
    unsafe fn insert(&mut self, addr: usize) -> u32 {
        if self.by_addr.len() >= 16_384 {
            self.by_addr.clear();
            self.by_hash.clear();
        }
        // SAFETY: caller's contract; `TableLayout` header at +8/+0xb/+0xd/+0xf and `u32` lines at +0x18.
        unsafe {
            let size = get::<u16>(addr + 8);
            let counts = [get::<u8>(addr + 0xb), get::<u8>(addr + 0xd), get::<u8>(addr + 0xf)];
            let total = usize::from(counts[0]) + usize::from(counts[1]) + usize::from(counts[2]);
            let lines = std::slice::from_raw_parts((addr + 0x18) as *const u32, total);
            let mut hasher = super::fast::Sum::default();
            hasher.write_u64(u64::from(size) | u64::from(counts[0]) << 16 | u64::from(counts[1]) << 24 | u64::from(counts[2]) << 32);
            let (pairs, last) = lines.as_chunks::<2>();
            pairs.iter().for_each(|&[a, b]| hasher.write_u64(u64::from(a) | u64::from(b) << 32));
            last.iter().for_each(|&a| hasher.write_u32(a));
            let hash = hasher.finish();
            let bucket = self.by_hash.entry(hash).or_default();
            for (id, rs, rc, rl) in bucket.iter() {
                if *rs == size && *rc == counts && rl.as_ref() == lines {
                    self.by_addr.insert(addr, *id);
                    return *id;
                }
            }
            self.next = self.next.wrapping_add(1).max(1);
            let id = self.next;
            bucket.push((id, size, counts, lines.into()));
            self.by_addr.insert(addr, id);
            id
        }
    }
}

/// `XIAOHU_NATIVE_PC_RECORDER_V2=0` turns it off (on by default): fast flag drain without callbacks,
/// live-only target rebind check, unchanged table skip, and transient view prefetch.
fn recorder_v2() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::default_on("XIAOHU_NATIVE_PC_RECORDER_V2");
        if on {
            tracing::info!("PC renderer: recorder fast path is ON (XIAOHU_NATIVE_PC_RECORDER_V2=0: not)");
        } else {
            tracing::info!("PC renderer: recorder fast path is OFF (XIAOHU_NATIVE_PC_RECORDER_V2=0)");
        }
        on
    })
}

#[inline]
fn is_non_persistent_view_record(record: u64, persistent: u64) -> bool {
    record != 0 && record.wrapping_sub(persistent) / 32 >= u64::from(TITLE)
}

/// Checks whether a previously resolved transient `old_cell` with snapshot `old_snap` still matches the live engine
/// `record` and GPU VA (`KEEP_TABLE_CELLS`).
///
/// # Safety
/// `record` is a live engine view record readable for 32 bytes.
#[inline]
unsafe fn match_kept_cell(old_cell: Cell, old_snap: CellSnap, record: u64, space: &Space) -> bool {
    if !old_cell.known || old_cell.record != record || old_cell.va == 0 || old_snap.words[0] != super::records::TAG {
        return false;
    }
    // SAFETY: caller's contract (`record` is a live 32-byte view record).
    if unsafe { get::<Words>(record as usize) } != old_snap.words {
        return false;
    }
    let va = space.va(old_snap.address);
    va != 0 && va + u64::from(old_snap.shift) == old_cell.va
}

/// Looks up a reusable cell in `prev_cells`/`prev_snaps` (same entry first, then by matching `record` pointer if the layout shifted entries).
///
/// # Safety
/// As [`match_kept_cell`].
#[inline]
unsafe fn find_kept_cell(prev_cells: &[Cell], prev_snaps: &[CellSnap], entry: usize, record: u64, space: &Space) -> Option<(Cell, CellSnap)> {
    if let (Some(&cell), Some(&snap)) = (prev_cells.get(entry), prev_snaps.get(entry))
        // SAFETY: caller's contract.
        && unsafe { match_kept_cell(cell, snap, record, space) }
    {
        return Some((cell, snap));
    }
    for (idx, (&cell, &snap)) in prev_cells.iter().zip(prev_snaps).enumerate() {
        if idx == entry || cell.record != record {
            continue;
        }
        // SAFETY: caller's contract.
        if unsafe { match_kept_cell(cell, snap, record, space) } {
            return Some((cell, snap));
        }
    }
    None
}

impl Table {
    /// Whether this table already matches `layout` and `ready` without being dirtied.
    #[inline]
    fn current(&self, layout: usize, ready: u64) -> bool {
        !self.dirty && self.stamp != 0 && self.layout == layout && self.ready == ready
    }

    /// Whether this table already matches canonical `layout_id` and `ready` without being dirtied.
    #[inline]
    fn current_id(&self, layout_id: u32, ready: u64) -> bool {
        !self.dirty && self.stamp != 0 && self.layout_id != 0 && self.layout_id == layout_id && self.ready == ready
    }

    /// There is no table here. (Its memory stays for the next one: layouts with a table and without one take turns all the time.)
    fn none(&mut self) {
        self.cells.clear();
        self.words.clear();
        self.snaps.clear();
        self.prev_cells.clear();
        self.prev_snaps.clear();
        *self = Table {
            dirty: true,
            run: NONE,
            cells: std::mem::take(&mut self.cells),
            snaps: std::mem::take(&mut self.snaps),
            prev_cells: std::mem::take(&mut self.prev_cells),
            prev_snaps: std::mem::take(&mut self.prev_snaps),
            words: std::mem::take(&mut self.words),
            ..Default::default()
        };
    }
}

/// What one kind of root arguments is set to in the list. Keep the signature,
/// validity mask and block keys together on the first cache line.
#[repr(C, align(64))]
struct Set {
    signature: usize,
    /// Parameters of `values` that were set for this signature.
    valid: u64,
    /// The root constants: at which parameter and how many ([`NONE`]: none yet), and the words. (A stage has one block of them, and there are two at most.)
    blocks: [(u32, u32); 2],
    system: bool,
    heap_views: bool,
    values: [u64; 64],
    words: [[u32; 64]; 2],
}

impl Default for Set {
    fn default() -> Self {
        Set { signature: 0, system: false, heap_views: false, values: [0; 64], valid: 0, blocks: [(NONE, 0); 2], words: [[0; 64]; 2] }
    }
}

impl Set {
    /// Another root signature is set: nothing of its arguments is.
    fn anew(&mut self, signature: usize) {
        (self.signature, self.system, self.heap_views, self.valid, self.blocks) = (signature, false, false, 0, [(NONE, 0); 2]);
    }

    /// The constants at a parameter are to be these. Whether they are already.
    fn has(&mut self, param: u32, words: &[u32]) -> bool {
        let Some(n) = self.blocks.iter().position(|b| b.0 == param).or_else(|| self.blocks.iter().position(|b| b.0 == NONE)) else { return false };
        let kept = &mut self.words[n][..words.len()];
        if self.blocks[n] == (param, words.len() as u32) && *kept == *words {
            return true;
        }
        self.blocks[n] = (param, words.len() as u32);
        kept.copy_from_slice(words);
        false
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Constants,
    Shader,
    Unordered,
    Views,
}

/// The fixed state the list has.
#[derive(Default, PartialEq, Clone, Copy)]
struct Fixed {
    viewport: Option<[u32; 6]>,
    scissor: Option<[i32; 4]>,
    raw_scissor: Option<([u32; 6], [i32; 4])>,
    blend: Option<[u32; 4]>,
    stencil: Option<u32>,
    bounds: Option<[u32; 2]>,
    topology: Option<i32>,
    index: Option<(u64, u32, bool)>,
    index_raw: Option<(u64, u32, u32)>,
}

/// See the module. Hot per-draw/dispatch keys sit on the first cache line.
#[repr(C, align(64))]
pub(crate) struct Recorder {
    r: Arc<Renderer>,
    ctx: usize,
    /// The engine's block of the context's queue.
    block: usize,
    token: usize,
    state: usize,
    compute_queue: bool,
    v2: bool,
    /// The engine's list `open` was begun for is closed, but its segment goes on: so does ours, which runs in front of the next one.
    loose: bool,
    open: Option<Open>,
    /// Who makes its calls for us, if it is a long job's ([`scribe`]).
    scribe: Option<&'static Desk>,
    /// Our list's number and the calls written down of it ([`listing`]).
    number: u64,
    calls: u32,
    inbox: Arc<Inbox>,
    /// Room for what [`Self::barriers`] reads: empty between its calls.
    said: Vec<Said>,
    /// Something was recorded that is worth running.
    worked: bool,
    pub(crate) tracker: Tracker,
    tally: Tally,
    /// Graphics, compute.
    sets: [Set; 2],
    tables: [[Table; 4]; 2],
    stamps: u64,
    /// Which heap of samplers the open list has set ([`Views::heaps_now`]).
    samplers: usize,
    fixed: Fixed,
    vertices: Vec<D3D12_VERTEX_BUFFER_VIEW>,
    /// Raw `(address, elements, stride, place)` tuples matching `vertices` when every bound vertex buffer is backed (`DRAW_FAST_STATE`).
    vertex_raw: Vec<(u64, u32, u32, u64)>,
    targets: Targets,
    /// The targets bound in the list are the context's (views and depth's sampled byte).
    targets_of: Option<([usize; 9], u32)>,
    bound: Vec<Bound>,
    /// The engine's pipeline record of the last draw, and the program of the API object in use.
    object: usize,
    program: Option<(usize, Arc<Program>)>,
    /// Recent programs by API object, so alternating pipelines need no lookup each time (cleared between segments).
    /// Each has its place by [`program_place`]; the one in use is not among them.
    program_cache: [Option<(usize, Arc<Program>)>; 64],
    /// In its place: they stay from segment to segment ([`book`]).
    book: Option<Book<Arc<Program>>>,
    /// Per-recorder graphics pipeline key cache (`PIPELINE_KEYS`), allocated lazily on first use.
    pipeline_keys: Option<KeyBook>,
    /// The runs of views copied in a frame, by the slots they were copied from: most draws with other tables show the same ones.
    copies: Rows,
    /// The slots of the ring that show buffers of this frame, by what they show ([`SAME_VIEWS`]).
    same: Rows,
    /// How often textures went from under the views so far ([`Views::let_go_of`]): copies from before that may show one.
    went: u64,
    /// The frame in which the piece and the block of the ring were taken.
    frame: u64,
    /// Constants copied for this list, by the title's address and size: their places in the tables' buffer.
    beside: Map<(u64, u32), (u64, u64)>,
    /// Queries that have begun in this list.
    asking: Vec<Asking>,
    /// Mesh draws of this list that may be under way ([`super::drain`]).
    meshes: u32,
    /// Our piece of the tables' buffer and our block of the ring, and what is used of them.
    piece: (u64, u64),
    ring: (u64, u32),
    /// The recorder's number, whether something of what is put together found no room ([`Self::had_room`]), and whether that is for what may not be left out.
    seat: u64,
    no_room: bool,
    must: bool,
    /// When the list was opened, and when the first one was that this segment has sent ([`Self::mine`]).
    began: Instant,
    first: Option<Instant>,
    /// What builds of structures work in.
    bench: Option<structures::Bench>,
    /// The picture the engine lays the light under skin over right now ([`rr`]).
    pub(super) skin: Option<Arc<Tex>>,
    /// A draw's own buffer view decoded by [`Self::look_up`], for [`Self::slot_of`] to write without decoding the record again.
    last_view: Option<(u64, BufferView)>,
    /// Per-list 4-way 1-cache-line buffer SRV cache (`XIAOHU_NATIVE_PC_VIEWS_V2=1`).
    read_cache: Option<super::views::ReadCache>,
    /// Words gathered for a table before they are copied into the tables' buffer.
    word_scratch: Vec<u32>,
    /// Canonical `TableLayout` IDs (`XIAOHU_NATIVE_PC_FAST_TABLES=1`).
    layouts: LayoutBook,
    /// Built table word rows already written to `views.tables` this frame, mapped to `offset / 16` (`XIAOHU_NATIVE_PC_FAST_TABLES=1`).
    table_words: Rows,
    /// Per-list cache of ray-structure lookups: `(rays_generation, [(at, shown, beside); 4], count)` (`XIAOHU_NATIVE_PC_FAST_STAGE=1`).
    ray_cache: (u64, [(u64, u64, Option<u64>); 4], u8),
    /// Per-list cached `(depth_state_index, depth_bounds_enabled)` (`XIAOHU_NATIVE_PC_FAST_STAGE=1`).
    depth_state: Option<(u16, bool)>,
    /// One-dispatch override of ready-table entry `t0.56` when `XIAOHU_NATIVE_KEEP_REFLECTION_DEPTH=1` fills an empty slot: `(table_index, record, slot)`.
    depth_override: Option<(usize, u64, u32)>,
    /// Captured sun-cascade `CS_Prop_BatchCull` pipeline and bindings for swapping a following `CS_Prop_BatchNoCull` (`sun_prop_cull`).
    sun_prop_cull: Option<sun_prop_cull::SunPropCull>,
    /// One-dispatch table fallback for `b1.5`/`r0.16` while `arguments` binds a swapped `CS_Prop_BatchNoCull` dispatch.
    sun_cull_override: Option<sun_prop_cull::Override>,
    /// Captured same-list sibling (`CS_Tree_BatchCull` / `CS_Prop_BatchCull`) context for `grass_depth`.
    grass_sibling: Option<super::grass_depth::Sibling>,
    /// See [`turn_of_hits`].
    hits: u32,
    /// The last dispatch was the beginning of a sort that rests ([`Recorder::sorts_nothing`]).
    no_sort: bool,
    /// Per-list state of the dead alpha reflection chain ([`AlphaChain`]).
    alpha_chain: AlphaChain,
    /// The last dispatch was `CS_GenerateShaderBinOffsets` for rested screen probes ([`Recorder::rayless_refl_bins`]).
    no_probe_sort: bool,
    /// Per-list state for rested ray-traced shader bins and hit shading ([`rested_hit_bins`]).
    rested_hit_bins: rested_hit_bins::ListState,
    /// Per-list state of the dead rested opaque reflection front-end chain ([`mirror_rest::OpaqueChain`]).
    opaque_chain: mirror_rest::OpaqueChain,
    /// Sibling indirect reach cached by a fused 16x16 scan (`LAMP_SQUARES_FAST`), valid only for the immediately following dispatch.
    lamp_reach: Option<lamp_squares::CachedReach>,
    /// Armed redirect from a skipped pass-1 `CS_BloomDownsampleKaris` to the following `PS_LuminanceSourceDownsample` (`exposure_direct`).
    pub(super) exposure_direct: Option<exposure_direct::Pending>,
    /// One-draw override of `t1.0` for `PS_LuminanceSourceDownsample` (`(table_index, src_slot, src_tex)`).
    pub(super) exposure_override: Option<(usize, u32, Arc<Tex>)>,
    /// True while recording `CS_ShadowRenderTiled*` onto the dedicated sixth compute queue (`sun_tiled_queue`).
    beside_tiled: bool,
    /// Block id of the active sixth-queue list (0 when not recording beside).
    beside_slot: u64,
    /// Texture ids written through UAVs on the active sixth-queue list (cleared to `Home` on the graphics tracker when the compute list ends).
    beside_written: Vec<u32>,
    /// Texture ids currently being written on the sixth queue until joined back onto graphics (`sun_tiled_queue`).
    beside_pending_tex: Vec<u32>,
    /// Set by `texture_barrier_step` when a graphics barrier touches a texture in `beside_pending_tex` before reveal.
    beside_needs_join: bool,
    /// Last actually-dispatched compute program hash on this list for 1-hop disjoint-pair barrier deferral (`gi_barriers`).
    gi_last: Option<u64>,
    /// Memory waits deferred across one verified disjoint GI dispatch pair (`gi_barriers`); flushed unconditionally before the next command.
    gi_deferred: Vec<Wait>,
    /// True after an inline [`Self::aside`] left all textures at `Layout::Home`; defers
    /// [`Tracker::reenter_after_aside`] until the next engine command or non-empty barrier so back-to-back
    /// `aside` calls and segment-ending `aside` passes never emit wasted `Home -> Written -> Home` twin copies.
    aside_reenter: bool,
}

/// Where the program of an object is kept in [`Recorder::program_cache`]. (`XIAOHU_NATIVE_PC_MORE_PROGRAMS=0`: in 16 places, as before.)
#[inline]
fn program_place(object: usize) -> usize {
    static MORE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let bits = if *MORE.get_or_init(|| crate::system::ram::on("XIAOHU_NATIVE_PC_MORE_PROGRAMS")) { 6 } else { 4 };
    // (The objects lie at even steps: the upper bits of a product spread these too.)
    object.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (usize::BITS - bits)
}

/// Reads a `T` of the context.
macro_rules! ctx {
    ($s:expr, $at:expr) => {
        peek($s.ctx + $at)
    };
    ($s:expr, $at:expr, $t:ty) => {
        peek::<$t>($s.ctx + $at)
    };
}

/// See [`ctx`].
#[inline(always)]
fn peek<T: Copy>(place: usize) -> T {
    // SAFETY: a place in the context, whose thread we are on (every caller's promise).
    unsafe { get(place) }
}

#[path = "transfer.rs"]
mod transfer;
use transfer::{Asking, Queries, Uploads};
#[path = "structures.rs"]
mod structures;
#[path = "estimate.rs"]
pub(crate) mod estimate;
/// Its points gathered in less time.
#[path = "estimate_quick.rs"]
mod estimate_quick;
/// The same from cells in two levels.
#[path = "estimate_hier.rs"]
mod estimate_hier;
/// By what lies over each place, in the same picture.
#[path = "cover.rs"]
mod cover;
/// How far the lamps' shadow masks have work.
#[path = "lamp_squares.rs"]
pub(in crate::render) mod lamp_squares;
/// Tiled lighting without local lamps (`1cd9bc634417a981`).
#[path = "tiled_nolamp.rs"]
pub(in crate::render) mod tiled_nolamp;
use estimate::{Estimate, Role};

/// Recorders made so far.
static SEATS: AtomicU64 = AtomicU64::new(0);

impl Recorder {
    /// `compute_queue`: the context records for a compute queue.
    pub(crate) fn new(r: Arc<Renderer>, ctx: usize, compute_queue: bool, inbox: Arc<Inbox>) -> Result<Recorder, String> {
        Ok(Recorder {
            targets: Targets::new(&r.device)?,
            r,
            ctx,
            block: ctx + if compute_queue { engine::COMPUTE_BLOCK } else { engine::GRAPHICS_BLOCK },
            compute_queue,
            v2: recorder_v2(),
            loose: false,
            open: None,
            scribe: None,
            token: 0,
            number: 0,
            calls: 0,
            inbox,
            said: Vec::new(),
            worked: false,
            tracker: Tracker::default(),
            tally: Tally::default(),
            sets: Default::default(),
            tables: Default::default(),
            stamps: 0,
            samplers: 0,
            fixed: Fixed::default(),
            vertices: Vec::new(),
            vertex_raw: Vec::new(),
            state: 0,
            targets_of: None,
            bound: Vec::new(),
            object: 0,
            program: None,
            program_cache: std::array::from_fn(|_| None),
            book: book::wanted(),
            pipeline_keys: None,
            copies: Rows::default(),
            same: Rows::default(),
            seat: SEATS.fetch_add(1, Relaxed),
            no_room: false,
            must: false,
            went: 0,
            frame: 0,
            beside: Map::default(),
            asking: Vec::new(),
            meshes: super::drain::UNKNOWN,
            piece: (0, PIECE),
            ring: (0, BLOCK),
            began: Instant::now(),
            first: None,
            bench: None,
            skin: None,
            last_view: None,
            read_cache: super::views::views_v2().then(super::views::ReadCache::new),
            word_scratch: Vec::new(),
            layouts: LayoutBook::default(),
            table_words: Rows::default(),
            ray_cache: (0, [(0, 0, None); 4], 0),
            depth_state: None,
            depth_override: None,
            sun_prop_cull: None,
            sun_cull_override: None,
            grass_sibling: None,
            hits: 0,
            no_sort: false,
            alpha_chain: AlphaChain::Idle,
            no_probe_sort: false,
            rested_hit_bins: rested_hit_bins::ListState::default(),
            opaque_chain: mirror_rest::OpaqueChain::Idle,
            lamp_reach: None,
            exposure_direct: None,
            exposure_override: None,
            beside_tiled: false,
            beside_slot: 0,
            beside_written: Vec::new(),
            beside_pending_tex: Vec::new(),
            beside_needs_join: false,
            gi_last: None,
            gi_deferred: Vec::new(),
            aside_reenter: false,
        })
    }

    /// The number of the open list (`listing::number`).
    #[inline]
    pub(super) fn list_number(&self) -> u64 {
        self.number
    }

    /// Resolves the shader-visible descriptor heap slot of `(slot, entry)` in `pipe`'s current tables (`None` if null/unmapped).
    ///
    /// # Safety
    /// As [`Self::slot_of`], behind [`Self::arguments`] for `pipe`.
    pub(super) unsafe fn slot_of_entry(&mut self, pipe: Pipe, slot: u8, entry: u32) -> Option<u32> {
        let n = usize::from(pipe != Pipe::Graphics);
        // SAFETY: the caller's.
        let table = unsafe { pipe.roots(self.ctx) }?.table_at(slot)?;
        // SAFETY: the caller's; tables for `pipe` are up to date.
        let found = unsafe { self.slot_of(n, table, entry) };
        (found != NONE && found != NULL).then_some(found)
    }

    pub(crate) fn renderer(&self) -> Arc<Renderer> {
        self.r.clone()
    }

    /// The same for the time of a call, without another count of it: all threads that record would change that count, in one line of the
    /// processor's cache, dozens of times a draw.
    #[inline(always)]
    pub(super) fn shared<'a>(&self) -> &'a Renderer {
        // SAFETY: `self.r` is there until the recorder is gone and never becomes another; nobody keeps this longer than the call it is asked in.
        unsafe { &*Arc::as_ptr(&self.r) }
    }

    /// The work recorded from here on is of this kind ([`clock`], [`crash`]).
    #[inline]
    pub(super) fn mark(&mut self, kind: u64, name: impl Fn() -> String) {
        self.crumb(&name);
        self.timed(kind, name);
    }

    /// The same for the card's time alone.
    fn timed(&mut self, kind: u64, name: impl Fn() -> String) {
        // (Asked once: another thread switches it on, and its marks go to the list itself.)
        if let Some(clock) = clock::running() {
            self.written();
            if let Some(open) = &mut self.open {
                clock.mark(open, kind, name);
            }
        }
    }

    /// Says of what comes next what it is, for when the card stops at it ([`crash`]).
    #[inline]
    pub(super) fn crumb(&mut self, name: impl FnOnce() -> String) {
        if crash::on() && self.open.is_some() {
            let list = self.list();
            if let Some(open) = &mut self.open {
                crash::mark(open, &list, name());
            }
        }
    }

    /// Gives in what was counted here.
    pub(super) fn tell(&mut self) {
        let c = std::mem::take(&mut self.tracker.counts);
        self.tally.barriers += c.emitted;
        self.tally.changes += c.textures;
        self.tally.entered += c.entered;
        self.tally.handed += c.handed;
        self.tally.anew += c.anew;
        self.tally.alike += c.alike;
        self.tally.stayed += c.stayed;
        self.tally.stayed_planes += c.stayed_planes;
        self.tally.masks_whole += c.masks_whole;
        self.r.counts.take(&mut self.tally);
    }

    fn put<T>(&self, at: usize, value: T) {
        // SAFETY: a place in the context, whose thread we are on (every caller's promise).
        unsafe { ((self.ctx + at) as *mut T).write(value) }
    }

    /// Where the arguments of an indirect draw or dispatch lie: `offset` bytes into a buffer of the engine's.
    ///
    /// # Safety
    /// `buffer` is a buffer object of the engine's, alive for the call.
    pub(crate) unsafe fn arguments_in(&self, buffer: usize, offset: u32) -> u64 {
        // SAFETY: the caller's.
        unsafe { (self.r.engine.address_of)(buffer) + transfer::within(buffer) + u64::from(offset) }
    }

    /// The list, as long as one is open.
    fn list(&self) -> ID3D12GraphicsCommandList7 {
        match self.scribe {
            Some(desk) => desk.list(),
            None => self.open.as_ref().expect("a list is open").list.clone(),
        }
    }

    /// The same for a draw or a dispatch. To count one more that has the list, and one less behind it, are two locked instructions, and the first one behind
    /// what was written for the card waits until the processor has sent that off. With [`FEWER_LOCKS`] nobody counts.
    #[inline]
    fn lent(&self) -> Lent {
        match (&self.scribe, &self.open) {
            (None, Some(open)) if FEWER_LOCKS.on() => {
                // SAFETY: the pointer alone, never given back ([`Lent`]). `open` has the list as long as it is open, and its keeper longer ([`super::submit`]).
                let list = unsafe { std::ptr::read(&raw const open.list) };
                Lent { list: std::mem::ManuallyDrop::new(list), counted: false }
            }
            _ => Lent { list: std::mem::ManuallyDrop::new(self.list()), counted: true },
        }
    }

    /// Everything that was recorded so far is in the list itself, for who changes what the driver reads during a call, or goes to the list directly.
    pub(super) fn written(&self) {
        if let Some(desk) = self.scribe {
            desk.has_done_all();
        }
    }

    /// From here on the recorder makes the driver's calls itself.
    fn without_scribe(&mut self) {
        if let Some(desk) = self.scribe.take() {
            desk.done();
        }
    }

    /// Opens a list of ours: the next thing the engine's list has its queue do ([`super::submit::Order`]). `false`: there is none to be had.
    ///
    /// # Safety
    /// This and every other `unsafe` function here: the recorder's context is one of the engine's, and this is the thread that records
    /// into it.
    pub(crate) unsafe fn begin(&mut self) -> bool {
        if self.beside_tiled {
            self.end();
        }
        // SAFETY: the caller's.
        unsafe { self.begin_list() }
    }

    /// Completes deferred [`Tracker::reenter_after_aside`] once an engine command or barrier resumes after an inline [`Self::aside`].
    #[inline]
    fn finish_aside_reenter(&mut self) {
        if std::mem::take(&mut self.aside_reenter) {
            self.tracker.reenter_after_aside();
        }
    }

    /// Opens a list for an inline [`Self::aside`] without re-entering engine texture layouts if the list is already open after another `aside`.
    ///
    /// # Safety
    /// See [`Self::begin`].
    unsafe fn begin_for_aside(&mut self) -> bool {
        if self.beside_tiled {
            self.end();
        }
        // SAFETY: the caller's.
        unsafe { self.begin_list_inner(false) }
    }

    /// Opens a list without closing an active `beside_tiled` compute list (used by [`Self::dispatch`] and [`Self::enter_beside`]).
    ///
    /// # Safety
    /// See [`Self::begin`].
    unsafe fn begin_list(&mut self) -> bool {
        // SAFETY: the caller's.
        unsafe { self.begin_list_inner(true) }
    }

    unsafe fn begin_list_inner(&mut self, reenter: bool) -> bool {
        let r = self.shared();
        let list = self.block + block::LIST;
        let take = if self.compute_queue { r.engine.take_async } else { r.engine.take };
        // SAFETY: the caller's; the engine's own functions for a block of a context of its.
        unsafe {
            let token = get::<usize>(list);
            if self.open.is_some() {
                if self.loose && token != 0 {
                    (self.loose, self.token) = (false, token);
                }
                if token == self.token || self.loose {
                    if reenter {
                        self.finish_aside_reenter();
                    }
                    return true;
                }
                // (The engine closed its list without telling us: a way out we do not know.)
                r.why("a list of the engine's went before ours was ended");
                self.end();
            }
            if get::<usize>(list) == 0 {
                take(self.block);
            }
            self.token = get::<usize>(list);
        }
        if self.token == 0 {
            r.why("no list of the engine's to run ours in front of");
            return false;
        }
        let compute = self.compute_queue || self.beside_tiled;
        match r.lists.open(compute) {
            Ok(mut open) => {
                self.began = r.lists.since(&open);
                self.number = listing::number();
                open.name = self.number;
                let (heaps, samplers) = r.views.heaps_now();
                // SAFETY: a fresh list of ours; heaps that live as long as we do.
                unsafe { open.list.SetDescriptorHeaps(&heaps) };
                self.samplers = samplers;
                if !compute {
                    work::begins(&open);
                }
                self.scribe = if self.beside_tiled { None } else { scribe::take(&open.list) };
                self.open = Some(open);
                self.meshes = super::drain::UNKNOWN;
            }
            Err(why) => {
                r.why(&why);
                return false;
            }
        }
        self.worked = false;
        self.calls = 0;
        self.sets = Default::default();
        self.fixed = Fixed::default();
        self.vertices.clear();
        self.vertex_raw.clear();
        self.state = 0;
        self.targets_of = None;
        self.beside.clear();
        self.ray_cache.2 = 0;
        self.depth_state = None;
        self.depth_override = None;
        self.exposure_override = None;
        if self.exposure_direct.take().is_some() {
            exposure_direct::note_missed();
        }
        self.sun_prop_cull = None;
        self.sun_cull_override = None;
        self.grass_sibling = None;
        self.opaque_chain = mirror_rest::OpaqueChain::Idle;
        self.lamp_reach = None;
        if let Some(rc) = &mut self.read_cache {
            rc.begin();
        }
        // What is left of a piece or a block goes with its frame: some frames on it is another recorder's. (Each of the engine's: a copy shows what a
        // view was then.)
        let frame = r.ends.all();
        if self.frame != frame {
            (self.frame, self.piece.1, self.ring.1) = (frame, PIECE, BLOCK);
            self.copies.clear();
            self.same.clear();
            self.table_words.clear();
        }
        if std::mem::replace(&mut self.went, r.views.went()) != self.went {
            self.copies.clear();
        }
        self.tables.iter_mut().flatten().for_each(|t| {
            t.dirty = true;
            t.snaps.clear();
        });
        // Direct3D runs the lists of one call as one, so what a barrier waits for reaches over their ends; and between two calls everything is over and
        // seen. On the graphics queue every list of a call is one of ours ([`super::submit`]) and ends with a wait for everything, for everything
        // ([`Tracker::leave`]): a second one in front of the next finds nothing to do. Not so on a compute queue, where rows for the processor are
        // copied behind that wait ([`Self::end`]), nor while lists are written down, which copies there too.
        if compute { self.tracker.enter_of_compute() } else { self.tracker.enter(ONE_WAIT.on() && !listing::on()) }
        true
    }

    /// The engine does something with its own list that ours need not end for; `closes`: it begins another one in the same segment. (The lists of a
    /// segment run one after the other, with nothing of others between.)
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(super) unsafe fn goes_on(&mut self, closes: bool, change: Option<Kinds>) {
        if self.beside_tiled {
            self.end();
        }
        // (What waits in the engine's block still belongs to the list that ends.)
        // SAFETY: the caller's.
        unsafe { self.barriers() };
        if std::mem::take(&mut self.beside_needs_join)
            && let Some(slot) = sun_tiled_queue::active_slot()
        {
            // SAFETY: the caller's.
            unsafe { self.join_beside_now(slot, false) };
        }
        if closes && self.open.is_some() {
            // (Beside the title's compute it is looked for, as the lists go out, whether anything stands between here and where ours runs.)
            if self.worked && (change.is_some() || !self.loose) && crate::engine::threads_async::kept() {
                self.shared().lists.over(self.token, self.number, change);
            }
            self.loose = true;
            // (Behind the end of a list everything is over and seen, and the engine leans on that. Without the exact waits each of them is for everything.)
            if self.exact() || EXACT_WAITS.turns() || self.compute_waits() || COMPUTE_WAITS.turns() || gi_barriers::active() || GI_BARRIERS.turns() {
                self.tracker.memory();
            }
        }
    }

    /// Our list ends here, if one is open: it runs in front of the engine's list it was begun for.
    pub(crate) fn end(&mut self) {
        let beside = std::mem::take(&mut self.beside_tiled);
        let beside_slot = std::mem::take(&mut self.beside_slot);
        let beside_written = std::mem::take(&mut self.beside_written);
        let compute = self.compute_queue || beside;
        self.loose = false;
        self.ray_cache.2 = 0;
        self.depth_state = None;
        self.depth_override = None;
        self.exposure_override = None;
        if self.exposure_direct.take().is_some() {
            exposure_direct::note_missed();
        }
        self.sun_prop_cull = None;
        self.sun_cull_override = None;
        self.grass_sibling = None;
        self.alpha_chain = AlphaChain::Idle;
        self.no_probe_sort = false;
        self.rested_hit_bins.reset();
        self.opaque_chain = mirror_rest::OpaqueChain::Idle;
        self.lamp_reach = None;
        self.flush_gi_waits();
        self.gi_last = None;
        self.aside_reenter = false;
        self.without_scribe();
        let Some(mut open) = self.open.take() else {
            if beside {
                sun_tiled_queue::clear_active_slot(beside_slot);
            }
            return;
        };
        let r = self.shared();
        self.end_queries(&open.list);
        let read = self.tracker.leave();
        r.views.settle();
        if self.worked {
            // Skip shared `Clock::answers` on sixth-queue compute lists so concurrent queues never resolve into one buffer.
            if !beside
                && let Some(clock) = clock::running()
            {
                clock.mark(&mut open, clock::HOME, || "back to the layouts between lists".into());
            }
            self.tracker.emit(&open.list);
            if compute {
                // (The frame's end is on the other queue, which this one need not have come to by then.)
                for t in &read {
                    let wanted = t.in_place.as_ref().is_some_and(|p| p.wanted());
                    if wanted { self.put_in_place(&open.list, t, textures::COMPUTE) } else { r.textures.left_out(t, textures::COMPUTE) }
                }
            } else {
                r.textures.wrote(read);
            }
            if listing::on() {
                // SAFETY: the list's end; everything went home.
                unsafe { listing::left(self.number, &open.list, &r.device, self.tracker.seen()) };
            }
            if !beside {
                clock::closes(&mut open);
            }
            if !compute {
                work::ends(&open);
            }
            if beside {
                // SAFETY: open sixth-queue compute list right before `Close`.
                unsafe { sun_tiled_queue::mark_compute_end(&open.list, beside_slot) };
            }
            // SAFETY: a list of ours, recorded on this thread.
            let close_began = Instant::now();
            let closed = unsafe { open.list.Close() };
            super::slow::hang_close(close_began.elapsed());
            if let Err(e) = closed {
                r.why(&format!("a list that does not close: {e}"));
                self.tracker.nothing_is_alike();
                if beside {
                    self.beside_pending_tex.clear();
                    self.beside_needs_join = false;
                    sun_tiled_queue::clear_active_slot(beside_slot);
                    sun_tiled_queue::stops("a list for the sixth compute queue did not close");
                    self.tracker.clear_wanted(&beside_written);
                } else if self.compute_queue {
                    crate::engine::threads_async::stops("a list for a compute queue did not close");
                }
                r.lists.waste(open);
                return;
            }
            self.tally.lists += 1;
            crash::sent(&mut open);
            if beside {
                r.lists.send_beside(open, self.token, beside_slot);
                self.tracker.clear_wanted(&beside_written);
                self.beside_pending_tex = beside_written;
            } else {
                r.lists.send(open, self.token);
            }
            self.first.get_or_insert(self.began);
        } else {
            self.tracker.forget();
            self.tally.wasted += 1;
            if beside {
                self.beside_pending_tex.clear();
                self.beside_needs_join = false;
                sun_tiled_queue::clear_active_slot(beside_slot);
            }
            // SAFETY: as above.
            let _ = unsafe { open.list.Close() };
            r.lists.unused(open);
        }
        self.tell();
    }

    /// Whether [`Self::aside`] can run inline on the current open graphics command list (`ASIDE_INLINE`).
    fn inline_aside(&self) -> bool {
        crate::engine::parts::aside_inline_on()
            && !self.compute_queue
            && !self.beside_tiled
            && !listing::on()
            && self.asking.is_empty()
    }

    /// Resets every piece of cached D3D12 command-list state after an inline [`Self::aside`] callback
    /// that may have modified heaps, root signatures, pipelines, targets, or fixed-function state.
    fn reset_after_aside(&mut self) {
        self.sets = Default::default();
        self.fixed = Fixed::default();
        self.vertices.clear();
        self.vertex_raw.clear();
        self.state = 0;
        self.targets_of = None;
        self.bound.clear();
        self.last_view = None;
        self.hits = 0;
        self.no_sort = false;
        self.ray_cache.2 = 0;
        self.depth_state = None;
        self.depth_override = None;
        self.exposure_override = None;
        if self.exposure_direct.take().is_some() {
            exposure_direct::note_missed();
        }
        self.sun_prop_cull = None;
        self.sun_cull_override = None;
        self.grass_sibling = None;
        self.alpha_chain = AlphaChain::Idle;
        self.no_probe_sort = false;
        self.rested_hit_bins.reset();
        self.opaque_chain = mirror_rest::OpaqueChain::Idle;
        self.lamp_reach = None;
        self.gi_last = None;
        self.meshes = super::drain::UNKNOWN;
        self.tables.iter_mut().flatten().for_each(|t| {
            t.dirty = true;
            t.snaps.clear();
        });
    }

    /// Records a pure `CopyResource` between `tex` and a private `COMMON` texture inline on the current open graphics command list
    /// without splitting the list or rebuilding root arguments (`MIRROR_REST_DEAD`). Returns `false` without mutating state if inline
    /// recording does not apply, so the caller falls back to [`Self::aside`].
    ///
    /// # Safety
    /// Open recording context on its thread; `copy` only copies between `tex` (at `Layout::Home`) and a private
    /// `D3D12_BARRIER_LAYOUT_COMMON` texture kept alive across in-flight command lists.
    pub(super) unsafe fn copy_texture_inline(
        &mut self,
        tex: &Arc<Tex>,
        dst_is_tex: bool,
        copy: impl FnOnce(&ID3D12GraphicsCommandList7),
    ) -> bool {
        if self.open.is_none()
            || self.compute_queue
            || self.beside_tiled
            || listing::on()
            || !self.asking.is_empty()
            || self.beside_pending_tex.contains(&tex.id)
        {
            return false;
        }
        self.finish_aside_reenter();
        self.flush_gi_waits();
        self.gi_last = None;
        self.tracker.visit(tex, Range::whole(tex));
        if dst_is_tex {
            self.tracker.memory();
        }
        let list = self.lent();
        self.tracker.writes_no_plane();
        self.tracker.emit(&list);
        copy(&list);
        if dst_is_tex {
            tex.mark_written();
            self.tracker.wrote(tex);
        }
        self.tracker.after_visit(tex, Range::whole(tex));
        self.waits_for_copies();
        self.worked = true;
        self.tally.copies += 1;
        true
    }

    /// Joins pending sixth-queue shadow work if an `aside` pass is about to touch one of its output textures.
    unsafe fn join_beside_for_aside(&mut self, textures: &[Arc<Tex>]) {
        if !self.compute_queue
            && !self.beside_pending_tex.is_empty()
            && textures.iter().any(|t| self.beside_pending_tex.contains(&t.id))
            && let Some(slot) = sun_tiled_queue::active_slot()
        {
            self.end();
            // SAFETY: the caller's; join before an `aside` pass touches a sixth-queue shadow texture.
            unsafe { self.join_beside_now(slot, false) };
        }
    }

    /// Records an `aside` pass in its own clean command list (closed before and after).
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(crate) unsafe fn aside_alone(&mut self, textures: &[Arc<Tex>], f: impl FnOnce(&ID3D12GraphicsCommandList7)) -> bool {
        // SAFETY: the caller's.
        unsafe {
            self.join_beside_for_aside(textures);
            self.aside_in_own_list(textures, f)
        }
    }

    unsafe fn aside_in_own_list(&mut self, textures: &[Arc<Tex>], f: impl FnOnce(&ID3D12GraphicsCommandList7)) -> bool {
        self.end();
        // SAFETY: the caller's.
        if !unsafe { self.begin() } {
            return false;
        }
        if let Some(target) = super::light::enlarged_watch_next(|| self.r.space.frames())
            && textures.iter().any(|t| t.id == target.id)
        {
            super::light::enlarged_was_read("aside", "Recorder::aside", crate::engine::order::phase());
        }
        self.tracker.writes_nothing_of_the_engines();
        textures.iter().for_each(|t| self.tracker.open(t));
        // (Libraries of others want the driver's list.)
        self.without_scribe();
        self.mark(clock::ASIDE, || "lists of our own".into());
        let list = self.list();
        self.tracker.emit(&list);
        match &mut self.open {
            Some(open) => clock::parts(clock::running(), open, || f(&list)),
            None => f(&list),
        }
        textures.iter().for_each(|t| self.tracker.after_visit(t, Range::whole(t)));
        self.tracker.memory();
        self.worked = true;
        self.end();
        true
    }

    /// Records something of our own in a list by itself (or inline inside the current open graphics list when `ASIDE_INLINE` is on),
    /// with textures of ours at home for it. `false`: there is no list to be had.
    ///
    /// External third-party upscaler DLLs (`render/dlss.rs`) use [`Self::aside_alone`] so they always receive a pristine command list.
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(crate) unsafe fn aside(&mut self, textures: &[Arc<Tex>], f: impl FnOnce(&ID3D12GraphicsCommandList7)) -> bool {
        // SAFETY: the caller's.
        unsafe { self.join_beside_for_aside(textures) };
        if self.inline_aside() {
            // SAFETY: the caller's.
            if !unsafe { self.begin_for_aside() } {
                return false;
            }
            if let Some(target) = super::light::enlarged_watch_next(|| self.r.space.frames())
                && textures.iter().any(|t| t.id == target.id)
            {
                super::light::enlarged_was_read("aside", "Recorder::aside", crate::engine::order::phase());
            }
            // (Libraries of others want the driver's list directly.)
            self.flush_gi_waits();
            self.gi_last = None;
            self.without_scribe();
            let r = self.shared();
            let list = self.list();
            if self.targets_of.is_some() {
                // SAFETY: `list` is open on this thread; unbind any active RTV/DSV before transitioning textures to `COMMON`.
                unsafe { list.OMSetRenderTargets(0, None, false, None) };
            }
            if !std::mem::take(&mut self.aside_reenter) {
                if self.worked {
                    let read = self.tracker.leave();
                    r.views.settle();
                    if let Some(clock) = clock::running()
                        && let Some(open) = &mut self.open
                    {
                        clock.mark(open, clock::HOME, || "back to the layouts between lists".into());
                    }
                    self.tracker.emit(&list);
                    r.textures.wrote(read);
                } else {
                    let _ = self.tracker.leave();
                    self.tracker.forget();
                }
            }
            self.tracker.writes_nothing_of_the_engines();
            textures.iter().for_each(|t| self.tracker.open(t));
            self.mark(clock::ASIDE, || "lists of our own".into());
            self.tracker.emit(&list);
            match &mut self.open {
                Some(open) => clock::parts(clock::running(), open, || f(&list)),
                None => f(&list),
            }
            textures.iter().for_each(|t| self.tracker.after_visit_home(t, Range::whole(t)));
            self.tracker.memory();
            self.worked = true;
            let (heaps, samplers) = r.views.heaps_now();
            // SAFETY: `list` is still open on this thread; `heaps` live as long as the renderer.
            unsafe { list.SetDescriptorHeaps(&heaps) };
            self.samplers = samplers;
            drop(list);
            self.reset_after_aside();
            if let Some(open) = &self.open {
                self.scribe = scribe::take(&open.list);
            }
            self.aside_reenter = true;
            return true;
        }
        // SAFETY: the caller's.
        unsafe { self.aside_in_own_list(textures, f) }
    }

    /// The number of the list begun last ([`Open::name`]).
    pub(crate) fn last(&self) -> u64 {
        self.number
    }

    /// The engine's segment ended: what it said of textures is said anew.
    pub(crate) fn segment(&mut self) {
        self.end();
        if !self.compute_queue
            && let Some(slot) = sun_tiled_queue::active_slot()
        {
            // SAFETY: graphics context at segment end; never leave sixth-queue work unjoined across segments.
            unsafe { self.join_beside_now(slot, false) };
        }
        self.beside_pending_tex.clear();
        self.beside_needs_join = false;
        self.first = None;
        self.tracker.segment();
        // (Between two segments a recorder keeps no texture alive.)
        self.bound.clear();
        self.skin = None;
        match (&mut self.book, self.program.take()) {
            // (Whether it still holds is asked before the next one is looked for.)
            (Some(book), Some((object, program))) => book.put(object, program),
            (Some(_), None) => {}
            (None, _) => self.program_cache = std::array::from_fn(|_| None),
        }
        self.object = 0;
    }

    /// The bits raised for a draw or dispatch, after the passes that want to be called were; and those before that.
    ///
    /// The graphics context keeps two sets, one for its draws and one for its dispatches: what is raised counts for both, and each takes its
    /// own away. A compute queue's context has the raised bits alone.
    unsafe fn raised(&mut self, pipe: Pipe) -> (u64, u64) {
        const SETS: [(usize, u64); 2] = [(at::DRAW_BITS, engine::DRAW_MASK), (at::DISPATCH_BITS, engine::DISPATCH_MASK)];
        let pending: u64 = ctx!(self, at::PENDING);
        let own = usize::from(pipe == Pipe::Compute);
        if self.v2 && pending & engine::CALL_BACK == 0 {
            if pipe == Pipe::Async {
                if pending != 0 {
                    self.put(at::PENDING, 0u64);
                }
                gap::did(Did::Raised, 1, 1);
                return (pending, pending);
            }
            let ((mine, mask), (others, other_mask)) = (SETS[own], SETS[1 - own]);
            let bits = ctx!(self, mine, u64) | pending & mask;
            if bits & engine::CALL_BACK == 0 {
                self.put(mine, 0u64);
                if pending != 0 {
                    self.put(at::PENDING, 0u64);
                    self.put(others, ctx!(self, others, u64) | pending & other_mask);
                }
                gap::did(Did::Raised, 1, 1);
                return (bits, bits);
            }
        }
        gap::did(Did::Raised, 0, 1);
        let before = if pipe == Pipe::Async {
            pending
        } else {
            SETS.iter().for_each(|&(place, mask)| self.put(place, ctx!(self, place, u64) | pending & mask));
            self.put(at::PENDING, 0u64);
            ctx!(self, SETS[own].0)
        };
        let callback: usize = ctx!(self, at::CALLBACK);
        if before & engine::CALL_BACK != 0 && callback != 0 {
            let status: usize = ctx!(self, at::STATUS);
            // SAFETY: the context's status word, which the engine changes with locked instructions too; its callback, as it calls it.
            unsafe {
                let status = &*(status as *const std::sync::atomic::AtomicU32);
                status.fetch_add(0x400_0000, Relaxed);
                std::mem::transmute::<usize, extern "system" fn(usize, u64, usize)>(callback)(self.ctx, before, ctx!(self, at::CALLBACK_DATA));
                status.fetch_sub(0x400_0000, Relaxed);
            }
        }
        // With what the callback raised.
        let more: u64 = ctx!(self, at::PENDING);
        self.put(at::PENDING, 0u64);
        if pipe == Pipe::Async {
            return (before | more, before);
        }
        let ((mine, _), (others, mask)) = (SETS[own], SETS[1 - own]);
        let bits = ctx!(self, mine, u64) | more;
        self.put(mine, 0u64);
        self.put(others, ctx!(self, others, u64) | more & mask);
        (bits, before)
    }

    /// Notes which tables a pipe's bits say are others now.
    fn note_tables(&mut self, pipe: usize, bits: u64) {
        for (i, t) in self.tables[pipe].iter_mut().enumerate() {
            t.dirty |= bits & engine::table_bits(i) != 0;
        }
    }

    /// Flushes any `gi_barriers` memory waits deferred across an earlier disjoint dispatch.
    fn flush_gi_waits(&mut self) {
        if !self.gi_deferred.is_empty() {
            let n = self.gi_deferred.len() as u64;
            for w in self.gi_deferred.drain(..) {
                self.tracker.wait(w);
            }
            gi_barriers::note_flushed(n);
        }
    }

    /// The engine's barriers that wait in the context: what they say of our textures.
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(crate) unsafe fn barriers(&mut self) {
        // SAFETY: the caller's.
        unsafe { self.barriers_for(None) };
    }

    /// As [`Self::barriers`], with optional `(in_gi_probes, is_disjoint_from_prev)` hint for [`gi_barriers`].
    ///
    /// # Safety
    /// See [`Self::begin`].
    unsafe fn barriers_for(&mut self, gi_next: Option<(bool, bool)>) {
        let (gi_scope, gi_disjoint) = gi_next.unwrap_or((false, false));
        if !gi_disjoint {
            self.flush_gi_waits();
            if gi_next.is_none() {
                self.gi_last = None;
            }
        }
        // Fast path (~90% of draws & dispatches): nothing waits in `self.said`, `self.inbox`, or the engine's barrier block.
        // SAFETY: the caller's; `self.block + block::GROUP_COUNT` is the engine context's live barrier group count.
        if draw_fast_state_on() && self.said.is_empty() && !self.inbox.pending() && unsafe { get::<u32>(self.block + block::GROUP_COUNT) } == 0 {
            return;
        }
        let gi_compute = gi_scope && !self.compute_queue && !self.beside_tiled && !self.exact() && !self.compute_waits();
        // (What was written down came before any barrier that waits now.)
        let mut said = std::mem::take(&mut self.said);
        self.inbox.take(FEWER_LOCKS.on(), &mut said);
        // SAFETY: the caller's.
        unsafe { waiting(self.block, &mut said) };
        if !said.is_empty() {
            self.finish_aside_reenter();
        }
        for s in said.drain(..) {
            match s {
                Said::First { object, range, written } => self.first_use(object, range, written),
                Said::Texture { sync, access, layouts, object, sub, anew } => {
                    let (known, left_written) = self.texture_barrier_step(layouts, object, sub);
                    // (`UNDEFINED`: what was in it before, or what is in it from here on, is nothing. Without that word it may still be wanted.)
                    let nothing = |layout: u32| layout == u32::MAX;
                    // (`XIAOHU_NATIVE_TARGET_ALIASING=watch`: where the engine itself says that a texture begins or ends.)
                    if super::alias::watches() {
                        super::alias::said(object, nothing(layouts[0]), nothing(layouts[1]), super::frame_now());
                    }
                    if anew && nothing(layouts[0]) && layouts[1] == WRITTEN || layouts[0] == WRITTEN && nothing(layouts[1]) {
                        let all = DISCARDS.on();
                        if all || TWIN_ANEW.on() {
                            self.written_anew(object, sub, all);
                        }
                    }
                    // What a copy or shaders wrote, without a change of our layout to wait for it.
                    // (Of the rest the usual form waits for nothing: [`TEXTURE_WAITS`].)
                    let covered = (self.compute_waits() || gi_compute) && left_written && written_to_home_reads(layouts);
                    if covered && gi_compute {
                        gi_barriers::note_scoped();
                    }
                    let waits = if covered {
                        false
                    } else if self.exact() || TEXTURE_WAITS.on() {
                        !known || at_the_same_place(layouts, access)
                    } else {
                        matches!(layouts[0], WRITTEN | 8 | 10)
                    };
                    if waits {
                        self.flush_gi_waits();
                        if gi_compute {
                            if let Some(wait) = Wait::said_for_compute(sync, access) {
                                self.tracker.wait(wait);
                            }
                            gi_barriers::note_scoped();
                        } else {
                            self.waits_as_said(sync, access);
                        }
                    }
                }
                Said::Memory { sync, access } => {
                    if gi_disjoint {
                        let deferred = if self.exact() {
                            Wait::said(sync, access)
                        } else if self.compute_waits() || gi_compute {
                            Wait::said_for_compute(sync, access)
                        } else {
                            Some(Wait::FULL)
                        };
                        if let Some(wait) = deferred {
                            self.gi_deferred.push(wait);
                            gi_barriers::note_deferred();
                        } else {
                            gi_barriers::note_scoped();
                        }
                    } else if gi_compute {
                        if let Some(wait) = Wait::said_for_compute(sync, access) {
                            self.tracker.wait(wait);
                        }
                        gi_barriers::note_scoped();
                    } else {
                        self.waits_as_said(sync, access);
                    }
                }
                Said::Everything => {
                    self.flush_gi_waits();
                    self.tracker.memory();
                }
            }
        }
        self.said = said;
    }

    /// Processes pending engine barriers and auto-joins any in-flight sixth-queue tiled-shadow block if a barrier
    /// touched one of its output textures (`beside_pending_tex`), reopening the graphics command list cleanly.
    ///
    /// # Safety
    /// As [`Self::barriers`].
    pub(super) unsafe fn barriers_and_join(&mut self) -> bool {
        // SAFETY: the caller's.
        unsafe { self.barriers_for_and_join(None) }
    }

    /// As [`Self::barriers_and_join`], passing `gi_next` through to [`Self::barriers_for`] for [`gi_barriers`].
    ///
    /// # Safety
    /// As [`Self::barriers`].
    unsafe fn barriers_for_and_join(&mut self, gi_next: Option<(bool, bool)>) -> bool {
        // SAFETY: the caller's.
        unsafe { self.barriers_for(gi_next) };
        if std::mem::take(&mut self.beside_needs_join) {
            // SAFETY: the caller's.
            return unsafe { self.join_beside_and_reopen() };
        }
        true
    }

    /// Whether the engine's waits are given on as they are said ([`super::waits`]). (Not on a compute queue, which knows no word for what is drawn; and it
    /// has little there that could go side by side.)
    fn exact(&self) -> bool {
        !self.compute_queue && !self.beside_tiled && EXACT_WAITS.on()
    }

    /// Whether compute-touching waits on the graphics queue are given on as the engine says ([`COMPUTE_WAITS`]).
    fn compute_waits(&self) -> bool {
        !self.compute_queue && !self.beside_tiled && !self.exact() && COMPUTE_WAITS.on()
    }

    /// What comes waits for what the engine says.
    fn waits_as_said(&mut self, sync: [u32; 2], access: [u32; 2]) {
        if self.exact() {
            if let Some(wait) = Wait::said(sync, access) {
                self.tracker.wait(wait);
            }
        } else if self.compute_waits() {
            if let Some(wait) = Wait::said_for_compute(sync, access) {
                self.tracker.wait(wait);
            }
        } else {
            self.tracker.memory();
        }
    }

    /// Bytes that programs wrote go to another place of the title's ([`Self::copy_bytes`]): it is waited for them first.
    pub(super) fn hand_on_bytes(&mut self, to: u64, from: u64, len: u64) -> Result<(), String> {
        self.tracker.memory();
        self.copy_bytes(to, from, len)
    }

    /// Another pipeline than the one the recorder knows of was set: the next draw or dispatch sets its own.
    pub(super) fn forget_pipeline(&mut self) {
        self.state = 0;
    }

    /// The next command writes bytes of buffers alone (a copy of bytes, an answer of a query or a clock): with `WRITTEN_LATE`, what shaders write of
    /// textures stays at home for it (`Tracker::writes_late` in `layouts.rs`).
    pub(super) fn writes_bytes_alone(&mut self) {
        if self.tracker.owes_late() {
            self.tracker.writes(Some(&[]));
        }
        self.tracker.writes_no_plane();
    }

    /// What comes waits for a copy just recorded.
    fn waits_for_copies(&mut self) {
        if self.exact() { self.tracker.wait(Wait::COPIED) } else { self.tracker.memory() }
    }

    /// A pass of ours ran between the engine's commands, which speak only of each other: what comes waits for it whole.
    fn waits_for_ours(&mut self) {
        if self.exact() || self.compute_waits() || gi_barriers::active() {
            self.tracker.memory();
        }
    }

    /// One texture barrier of the engine's: its layouts before and after, the texture, the part. Whether it is one of ours.
    pub(crate) fn texture_barrier(&mut self, layouts: [u32; 2], object: usize, sub: [u32; 6]) -> bool {
        self.texture_barrier_step(layouts, object, sub).0
    }

    /// As [`Self::texture_barrier`], also reporting whether every subresource left [`Layout::Written`] for [`Layout::Home`].
    fn texture_barrier_step(&mut self, layouts: [u32; 2], object: usize, sub: [u32; 6]) -> (bool, bool) {
        let after = layouts[1];
        // (For whoever reads: depth, shaders, a copy.)
        if matches!(after, 5..=7) {
            self.r.textures.read_late(object, "shaders or a copy, as a barrier says");
        }
        let Some(tex) = self.r.texture(object, after == WRITTEN) else { return (false, false) };
        if !self.compute_queue && !self.beside_tiled && self.beside_pending_tex.contains(&tex.id) {
            self.beside_needs_join = true;
        }
        // (Targets become ones when they are bound.)
        let target = matches!(after, 2 | 4);
        // On a sixth-queue `beside_tiled` compute list, never eagerly transition a texture into `Written` (and never touch
        // non-tiled textures): `Tracker::state(..., false)` records `want = Written` and re-arms `owes()` so only UAVs
        // actually written by `uav_textures_written_by` transition on the sixth queue.
        let emit_now = self.open.is_some() && !target && (!self.beside_tiled || (after != WRITTEN && self.beside_written.contains(&tex.id)));
        let left_written = self.tracker.state(&tex, Range::of_barrier(sub, &tex), after == WRITTEN, emit_now);
        (true, left_written)
    }

    /// What was in a part that shaders write from here on is not needed any more, as the engine says. (`all`: see [`Tracker::anew_of`].)
    fn written_anew(&mut self, object: usize, sub: [u32; 6], all: bool) {
        // (Behind [`Self::texture_barrier`], which made it if it was not there.)
        if let Some(tex) = self.r.textures.get(object) {
            self.tracker.anew_of(&tex, Range::of_barrier(sub, &tex), all);
        }
    }

    /// The engine wants a texture in a state for the first time in its segment (`written`: shaders write it).
    pub(crate) fn first_use(&mut self, object: usize, range: [u16; 3], written: bool) {
        if let Some(tex) = self.r.texture(object, written) {
            self.tracker.state(&tex, Range::of_engine(range, &tex), written, self.open.is_some());
        }
    }

    /// Records a draw with the state in the context.
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(crate) unsafe fn draw(&mut self, work: Work) {
        // SAFETY: the caller's, all the way down.
        unsafe {
            if !self.compute_queue
                && !self.beside_tiled
                && let Some(slot) = sun_tiled_queue::active_slot()
            {
                // The proven GI/probe overlap window has zero draws; auto-join if any unseen scene draws before reveal.
                self.join_beside_now(slot, false);
            }
            if !self.begin() {
                return;
            }
            self.alpha_chain = AlphaChain::Idle;
            self.no_probe_sort = false;
            self.rested_hit_bins.reset();
            self.opaque_chain = mirror_rest::OpaqueChain::Idle;
            self.lamp_reach = None;
            let (bits, before) = self.raised(Pipe::Graphics);
            if before & engine::SHARED != 0 {
                self.put(at::DISPATCH_BITS, ctx!(self, at::DISPATCH_BITS, u64) | engine::SHARED);
            }
            self.note_tables(0, bits);
            if bits & engine::TARGETS != 0 {
                self.targets_of = None;
            }
            self.put(at::WORKED, 1u8);
            if !self.barriers_and_join() {
                return;
            }
            let r = self.shared();
            let list = self.lent();
            let Some(made) = self.graphics_program(bits, work) else {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (no pipeline)", None, None, None);
                return;
            };
            if let Err(why) = self.bind_targets(&list) {
                r.why(&why);
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (targets)", None, None, None);
                return;
            }
            if CUTOUT_SHADOWS_NEAR.on() && super::purpose::is_far_cutout(self.program.as_ref().map_or("", |(_, p)| p.title), crate::engine::order::phase()) {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (a far cutout's shadow)", None, None, None);
                return;
            }
            if let Some(why) = super::shadow_rests::left_out(self.program.as_ref().map_or("", |(_, p)| p.title)) {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, why, None, None, None);
                return;
            }
            if let Some(why) = super::mirror_decals::left_out(self.program.as_ref().map_or("", |(_, p)| p.title)) {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, why, None, None, None);
                return;
            }
            if POST_REST.on()
                && !crate::script_watch::cutscene_plays()
                && super::purpose::rest_window(r.space.frames())
                && super::purpose::post_draw_rests(self.program.as_ref().map_or("", |(_, p)| p.title), crate::engine::order::phase())
            {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (post rests)", None, None, None);
                return;
            }
            let (mut made, mut quad) = made;
            if (self.skin.is_some() || rr::makes()) && self.skin_turns() {
                // (Ours went between: this draw begins a list of its own, which knows nothing yet.)
                let again = if self.begin() { self.graphics_program(bits, work) } else { None };
                let bound = again.is_some() && self.bind_targets(&self.list()).is_ok();
                let Some(again) = again.filter(|_| bound) else {
                    r.counts.left_out.fetch_add(1, Relaxed);
                    return;
                };
                (made, quad) = again;
            }
            let list = self.lent();
            self.mark_draw();
            let role = self.role();
            let mut fixed = self.fixed_state(&list, made, work);
            if role == Some(Role::MirrorSky) && fixed.is_some() && self.light_mirror(&list) {
                fixed = self.bind_targets(&list).ok().and_then(|()| self.fixed_state(&list, made, work));
            }
            let Some(work) = fixed else {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (state)", None, None, None);
                return;
            };
            if !self.arguments(&list, Pipe::Graphics, made, quad) {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (arguments)", None, None, None);
                return;
            }
            if r.textures.has_widen_copies() || r.textures.has_widen_rebinds() {
                self.flush_widened(&list);
                if self.targets_of.is_none() && self.bind_targets(&list).is_err() {
                    r.counts.left_out.fetch_add(1, Relaxed);
                    self.write_down(Pipe::Graphics, "LEFT OUT (targets after widen)", None, None, None);
                    return;
                }
                if !self.arguments(&list, Pipe::Graphics, made, quad) {
                    r.counts.left_out.fetch_add(1, Relaxed);
                    self.write_down(Pipe::Graphics, "LEFT OUT (arguments after widen)", None, None, None);
                    return;
                }
            }
            if waits_for_windows(self.hashes()[2], work) {
                self.tracker.memory();
            }
            if plants_in_turn() && self.program.as_ref().and_then(|(_, p)| p.mesh()) == Some(FIELD_PLANTS) {
                self.tracker.memory();
            }
            let exact_rt = wants_exact_rt(r.rays.on(), super::rays::exact_barriers(), made.plan.stages.iter().any(|s| !s.structures.is_empty()));
            if super::hudless::wanted()
                && let Some((views, colours)) = self.targets_of
                && colours >= 1
                && let Some(first) = self.bound.first()
            {
                let hashes = self.hashes();
                let triangle = matches!(work, Work::Vertices { count: 3, instances: 1, .. });
                super::hudless::diag_draw(&first.tex.resource, colours, views[8] != 0, hashes, triangle);
                if hashes == super::hudless::UI_HDR || hashes == super::hudless::UI_SDR {
                    super::hudless::capture_before_draw(&r.device, &list, &first.tex.resource, first.tex.id, hashes, colours, views[8] != 0);
                }
            }
            // (With `WRITTEN_LATE` what shaders write is at home still: a draw without views that shaders write through leaves it there. With `WRITTEN_NAMED` one
            // with such views is asked which textures they are of, behind [`Self::arguments`] as a dispatch is.)
            if self.tracker.owes_late() {
                if made.plan.writes_no_texture() {
                    self.tracker.writes(Some(&[]));
                } else if WRITTEN_NAMED.on() || self.tracker.owes_twins() {
                    let these = self.written_by(Pipe::Graphics, &made.plan, true);
                    self.tracker.writes(these.as_deref());
                }
            }
            let mut planes_for_cmd = if self.tracker.owes_planes() {
                Some(if made.plan.writes_no_texture() { Some(Vec::new()) } else { self.planes_written_by(Pipe::Graphics, &made.plan) })
            } else {
                None
            };
            if self.tracker.owes_planes() {
                self.tracker.writes_planes_late(planes_for_cmd.as_ref().and_then(|p| p.as_deref()));
            }
            if self.tracker.watches_planes() {
                let these = planes_for_cmd.take().unwrap_or_else(|| {
                    if made.plan.writes_no_texture() { Some(Vec::new()) } else { self.planes_written_by(Pipe::Graphics, &made.plan) }
                });
                self.tracker.writes_planes(these);
            }
            self.tracker.emit_said(&list);
            if exposure_rest::watches() && self.exposure_draw_rests() {
                self.worked = true;
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (exposure rests)", None, None, None);
                return;
            }
            if post_at_speed::watches() && self.post_at_speed_draw_rests() {
                self.worked = true;
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(Pipe::Graphics, "LEFT OUT (post backdrop rests at speed)", None, None, None);
                return;
            }
            if let Some(target) = super::light::enlarged_watch_for(|| r.space.frames()) {
                self.check_enlarged_read(Pipe::Graphics, &made.plan, target, true);
            }
            if exact_rt {
                super::rays::before_trace_barrier(&list);
            }
            if matches!(work, Work::Groups { .. } | Work::Indirect { kind: 3, .. }) {
                let programs = self.program.as_ref().map_or([None; 3], |(_, p)| p.drawing());
                super::drain::before(&list, &mut self.meshes, programs);
            }
            self.crumb_draw();
            let counted = if listing::on() { listing::count(&list) } else { None };
            let mut drawn = true;
            let began = slow::begins();
            // (One the card counts is timed where it is made, [`Self::indirect`].)
            let cost = if matches!(work, Work::Indirect { .. }) { 0 } else { super::call_cost::begins() };
            match work {
                Work::Vertices { count, instances, first } => list.DrawInstanced(count, instances, first, 0),
                Work::Indices { count, instances, first, base } => list.DrawIndexedInstanced(count, instances, first, base, 0),
                Work::Groups { count } => list.DispatchMesh(count, 1, 1),
                Work::Indirect { kind, address } => {
                    drawn = if kind == 0 && self.hashes()[2] == Some(tiled_nolamp::HASH) && tiled_nolamp::active() {
                        self.draw_tiled_nolamp(&list, made, address).unwrap_or_else(|| self.indirect(&list, kind, address))
                    } else {
                        self.indirect(&list, kind, address)
                    };
                }
            }
            super::call_cost::ends(super::call_cost::Call::Draw, cost);
            slow::is_over(began, || format!("to draw with {} ({work:?})", made.past()));
            if let Some(n) = counted {
                listing::counted(&list, n);
            }
            if exact_rt {
                super::rays::after_trace_barrier(&list);
            }
            if !drawn {
                return;
            }
            // (Also while it is held off: else each turn of the part would begin with the half second it wants the radar to be alone.)
            if BACKDROP_NEAR.on() || BACKDROP_NEAR.is_in_place() || post_at_speed::watches() {
                self.backdrop_drew();
            }
            if super::hudless::wanted()
                && self.hashes() == super::hudless::ACES_HDR
                && let Some((views, 1)) = self.targets_of
                && views[8] == 0
                && let Work::Vertices { count: 3, instances: 1, first } = work
                && let Some(target_bound) = self.bound.first().cloned()
                && let Some((source_id, pre_tex, out_tex, out_rtv)) = super::hudless::prepare_aces_replay(&r.device, &target_bound.tex.resource)
            {
                let srv_slot = self.ring_slots(1);
                r.views.srv_texture(srv_slot, &pre_tex, windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R11G11B10_FLOAT);
                let guard = super::hudless::begin_aces_override(source_id, srv_slot);
                // Force rebind of descriptor tables with `pre_ui` substituted for the scene SRV.
                self.sets[0].valid = 0;
                self.arguments(&list, Pipe::Graphics, made, quad);
                let matched = super::hudless::aces_override_matched();
                drop(guard);
                if matched {
                    super::hudless::transition(&list, &pre_tex, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
                    super::hudless::transition(&list, &out_tex, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_RENDER_TARGET);
                    list.OMSetRenderTargets(1, Some(&out_rtv), false, None);
                    list.DrawInstanced(3, 1, first, 0);
                    super::hudless::transition(&list, &out_tex, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COMMON);
                    super::hudless::transition(&list, &pre_tex, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON);
                    super::hudless::finish_aces_replay(target_bound.tex.resource.as_raw() as usize, out_tex);
                }
                // Next draw will cleanly rebind its own render targets and descriptor tables.
                self.targets_of = None;
                self.sets[0].valid = 0;
            }
            if listing::on() {
                let (what, from) = match work {
                    Work::Vertices { count, instances, first } => (format!("draw {count} x {instances} from {first}"), None),
                    Work::Indices { count, instances, first, base } => (format!("indexed {count} x {instances} from {first} base {base}"), None),
                    Work::Groups { count } => (format!("mesh {count}"), None),
                    Work::Indirect { kind, address } => (format!("{} at {address:#x}", ["draw", "indexed", "", "mesh"][kind]), Some((kind, address))),
                };
                self.write_down(Pipe::Graphics, &what, from, Some((made, quad)), counted);
            }
            if listing::watches() {
                self.tell_of_writes(Pipe::Graphics, made, &format!("{work:?}"));
            }
            self.worked = true;
            self.tally.draws += 1;
            super::call_cost::drawn(false, made.plan.dwords, || r.space.frames());
            if crate::engine::light_parts::counts() {
                crate::engine::light_parts::passes(self.program.as_ref().map_or("", |(_, p)| p.title), false);
            }
            if rr::makes() {
                self.tell_of_rays(Pipe::Graphics);
            }
            if role == Some(Role::MirrorColours) {
                self.note_mirror(&made.plan);
            }
        }
    }

    /// What an entry of a table of the last draw or dispatch says, by the table's place among the root's parameters.
    ///
    /// # Safety
    /// See [`Self::begin`]; nothing of the engine's ran since that draw.
    pub(super) unsafe fn says(&mut self, pipe: Pipe, slot: u8, entry: u32) -> Option<Says> {
        // SAFETY: the caller's.
        unsafe {
            let i = pipe.roots(self.ctx)?.table_at(slot)?;
            let record = self.cell(usize::from(pipe != Pipe::Graphics), i, entry).record;
            if record == 0 { None } else { self.r.views.read(record) }
        }
    }

    /// The texture such an entry shows: an object's of the engine's, or what lies at the address that its view names in place of one.
    ///
    /// # Safety
    /// As [`Self::says`].
    pub(super) unsafe fn picture_said(&mut self, pipe: Pipe, (slot, entry): (u8, u32)) -> Option<Arc<Tex>> {
        let r = self.shared();
        // SAFETY: the caller's.
        match unsafe { self.says(pipe, slot, entry) }? {
            Says::Shader { resource, .. } | Says::Unordered { resource, .. } => r.textures.get(resource.object),
            Says::Placed { resource, desc, .. } if resource[0] != D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32 => {
                r.textures.shown_at(r.space.title_address(u64::from(desc[10]) | u64::from(desc[11]) << 32))
            }
            Says::Placed { .. } | Says::Constant { .. } => None,
        }
    }

    /// The textures the draw or dispatch that was just put together may write, by their numbers. What it takes by a place in the view heap counts too: whether it
    /// reads or writes there only it knows. `None`: that cannot be said, so it may be any. `named`: as in [`may_write`].
    ///
    /// # Safety
    /// As [`Self::says`].
    unsafe fn written_by(&mut self, pipe: Pipe, plan: &Plan, named: bool) -> Option<Vec<u32>> {
        // (The table over the whole heap some of NVIDIA's forms have is for reading alone, `rootsig.rs`: nothing is written by way of it.)
        let views = plan.stages.iter().flat_map(|s| &s.uavs).flat_map(|run| &run.views).map(|(_, v)| (v.slot, v.entry, false));
        let mut these = Vec::new();
        for (slot, entry, by_word) in views.chain(plan.slot_entries.iter().map(|&(slot, entry)| (slot, entry, true))) {
            // SAFETY: the caller's.
            let says = unsafe { self.says(pipe, slot, entry) };
            match may_write(says.as_ref(), by_word, named) {
                MayWrite::Of(object) => these.extend(self.r.textures.get(object).map(|t| t.id)),
                MayWrite::Nothing => {}
                MayWrite::Any => return None,
            }
        }
        Some(these)
    }

    /// Textures strictly written through UAV views by a `sun_tiled_queue` compute dispatch.
    /// Placed-buffer descriptors are ignored so the sixth-queue list transitions only the actual
    /// UAV texture outputs out of `Home`.
    ///
    /// # Safety
    /// As [`Self::says`].
    unsafe fn uav_textures_written_by(&mut self, pipe: Pipe, plan: &Plan) -> Vec<u32> {
        let views = plan.stages.iter().flat_map(|s| &s.uavs).flat_map(|run| &run.views).map(|(_, v)| (v.slot, v.entry));
        let mut these = Vec::new();
        for (slot, entry) in views.chain(plan.slot_entries.iter().copied()) {
            // SAFETY: the caller's.
            let tex = match unsafe { self.says(pipe, slot, entry) } {
                Some(Says::Unordered { resource, .. }) => self.r.textures.get(resource.object),
                Some(Says::Placed { unordered: true, resource, desc }) if resource[0] != D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32 => {
                    let addr = self.r.space.title_address(u64::from(desc[10]) | u64::from(desc[11]) << 32);
                    self.r.textures.shown_at(addr)
                }
                _ => None,
            };
            if let Some(tex) = tex
                && !these.contains(&tex.id)
            {
                these.push(tex.id);
            }
        }
        these
    }

    /// Splits off a dedicated sixth-queue compute list for the contiguous `CS_ShadowRenderTiled*` block.
    ///
    /// # Safety
    /// As [`Self::dispatch`], after [`Self::barriers`] has processed the pre-tiled transitions on the graphics list.
    unsafe fn enter_beside(&mut self) -> bool {
        if let Some(prev) = sun_tiled_queue::active_slot() {
            // SAFETY: the caller's; never overwrite an unjoined sixth-queue slot if a block was split mid-way.
            unsafe { self.join_beside_now(prev, false) };
        }
        let id = sun_tiled_queue::begin_frame();
        if self.open.is_some() {
            self.without_scribe();
            if let Some(open) = &self.open {
                // SAFETY: open graphics list after `without_scribe`.
                unsafe { sun_tiled_queue::mark_graphics_split(&open.list, id) };
            }
            self.worked = true;
            self.end();
        }
        self.beside_tiled = true;
        self.beside_slot = id;
        self.beside_written.clear();
        // SAFETY: the caller's.
        if !unsafe { self.begin_list() } {
            self.beside_tiled = false;
            self.beside_slot = 0;
            sun_tiled_queue::clear_active_slot(id);
            sun_tiled_queue::stops("could not open a compute list for the sixth queue");
            // SAFETY: fall back to a graphics list so the tiled dispatch still runs.
            return unsafe { self.begin_list() };
        }
        if let Some(open) = &self.open {
            // SAFETY: fresh sixth-queue compute list with no scribe.
            unsafe { sun_tiled_queue::mark_compute_begin(&open.list, id) };
        }
        true
    }

    /// Closes the concurrent GI/probe graphics list and emits `Order::JoinBeside`.
    /// When `reveal` is `false` (auto-join on an unexpected barrier, draw, `aside`, or segment end before
    /// `CS_ShadowRevealTiles*`), `Order::JoinBeside(None)` is emitted so it counts as a fallback join in telemetry.
    ///
    /// # Safety
    /// As [`Self::dispatch`], before [`Self::begin_list`] for the consumer command.
    unsafe fn join_beside_now(&mut self, slot: u64, reveal: bool) {
        self.beside_pending_tex.clear();
        self.beside_needs_join = false;
        let r = self.shared();
        let list_ptr = self.block + block::LIST;
        // SAFETY: the caller's; engine graphics block.
        let mut token = unsafe { get::<usize>(list_ptr) };
        let order_slot = reveal.then_some(slot);
        if self.open.is_some() {
            if self.loose && token != 0 {
                (self.loose, self.token) = (false, token);
            }
            if token == self.token || (self.loose && token == 0) {
                if reveal {
                    self.without_scribe();
                    if let Some(open) = &self.open {
                        // SAFETY: open graphics list after `without_scribe`.
                        unsafe { sun_tiled_queue::mark_graphics_join(&open.list, slot) };
                    }
                    self.worked = true;
                } else {
                    sun_tiled_queue::clear_active_slot(slot);
                }
                self.end();
                if token == 0 {
                    // SAFETY: the caller's; engine graphics list getter behind a loose `goes_on` (`LISTS_OVER_NOTES`).
                    unsafe {
                        (r.engine.take)(self.block);
                        token = get::<usize>(list_ptr);
                    }
                }
                if token != 0 {
                    r.lists.join_beside(token, order_slot);
                }
                return;
            }
            self.end();
        }
        sun_tiled_queue::clear_active_slot(slot);
        // SAFETY: the caller's; engine graphics list getter.
        unsafe {
            if token == 0 {
                (r.engine.take)(self.block);
                token = get::<usize>(list_ptr);
            }
        }
        if token != 0 {
            r.lists.join_beside(token, order_slot);
        }
    }

    /// Auto-joins pending sixth-queue work after `barriers()` touched a sixth-queue texture, then reopens the graphics list.
    ///
    /// # Safety
    /// As [`Self::dispatch`], immediately behind [`Self::barriers`].
    unsafe fn join_beside_and_reopen(&mut self) -> bool {
        if let Some(slot) = sun_tiled_queue::active_slot() {
            // SAFETY: the caller's.
            unsafe { self.join_beside_now(slot, false) };
            // SAFETY: the caller's.
            if !unsafe { self.begin_list() } {
                return false;
            }
            self.tracker.memory();
        }
        true
    }

    /// Of the depth textures whose twins programs write, those the draw or dispatch that was just put together may write, and which of their planes (one bit for
    /// each). As [`Self::written_by`] goes it: what is taken by a place in the heap counts too, and `None` is any. A view for writing names its plane, and our slot
    /// shows the twin of that one plane (`Tex::viewed`); what cannot be told apart counts as both.
    ///
    /// # Safety
    /// As [`Self::says`].
    unsafe fn planes_written_by(&mut self, pipe: Pipe, plan: &Plan) -> Option<Vec<(u32, u8)>> {
        const BOTH: u8 = 0b11;
        let views = plan.stages.iter().flat_map(|s| &s.uavs).flat_map(|run| &run.views).map(|(_, v)| (v.slot, v.entry, false));
        let mut these = Vec::new();
        for (slot, entry, by_word) in views.chain(plan.slot_entries.iter().map(|&(slot, entry)| (slot, entry, true))) {
            // SAFETY: the caller's.
            let says = unsafe { self.says(pipe, slot, entry) };
            match may_write(says.as_ref(), by_word, true) {
                MayWrite::Of(object) => {
                    let Some(tex) = self.r.textures.get(object).filter(|t| t.twins()[0].is_some()) else { continue };
                    let plane = match &says {
                        Some(Says::Unordered { desc, .. }) => tex.view(desc.as_ref(), true).map(|(_, part)| part.plane),
                        _ => None,
                    };
                    these.push((tex.id, plane.filter(|p| *p < 2).map_or(BOTH, |p| 1 << p)));
                }
                MayWrite::Nothing => {}
                MayWrite::Any => return None,
            }
        }
        Some(these)
    }

    /// Depth textures with twins that this dispatch strictly writes through explicit UAV views (`ENLARGED_WHOLE` / `LAMP_MAPS_WHOLE`).
    /// Unlike [`Self::planes_written_by`], never includes read-only SRVs from `slot_entries`.
    ///
    /// # Safety
    /// As [`Self::says`].
    unsafe fn uav_twins_written_by(&mut self, pipe: Pipe, plan: &Plan) -> Vec<u32> {
        let views = plan.stages.iter().flat_map(|s| &s.uavs).flat_map(|run| &run.views).map(|(_, v)| (v.slot, v.entry));
        let mut these = Vec::new();
        for (slot, entry) in views.chain(plan.slot_entries.iter().copied()) {
            // SAFETY: the caller's.
            let tex = match unsafe { self.says(pipe, slot, entry) } {
                Some(Says::Unordered { resource, .. }) => self.r.textures.get(resource.object),
                Some(Says::Placed { unordered: true, resource, desc }) if resource[0] != D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32 => {
                    let addr = self.r.space.title_address(u64::from(desc[10]) | u64::from(desc[11]) << 32);
                    self.r.textures.shown_at(addr)
                }
                _ => None,
            };
            if let Some(tex) = tex.filter(|t| t.twins()[0].is_some())
                && !these.contains(&tex.id)
            {
                these.push(tex.id);
            }
        }
        these
    }

    /// Two-plane depth textures that this dispatch strictly writes on BOTH planes (`0` and `1`) through explicit UAV views
    /// (`MASKS_WHOLE`). Unlike [`Self::planes_written_by`], never treats read-only SRVs or unreadable views as both planes.
    ///
    /// # Safety
    /// As [`Self::says`].
    unsafe fn uav_both_planes_written_by(&mut self, pipe: Pipe, plan: &Plan) -> Vec<u32> {
        let views = plan.stages.iter().flat_map(|s| &s.uavs).flat_map(|run| &run.views).map(|(_, v)| (v.slot, v.entry));
        let mut masks: Vec<(u32, u8)> = Vec::new();
        for (slot, entry) in views.chain(plan.slot_entries.iter().copied()) {
            // SAFETY: the caller's.
            let Some(Says::Unordered { resource, desc }) = (unsafe { self.says(pipe, slot, entry) }) else { continue };
            let Some(tex) = self.r.textures.get(resource.object).filter(|t| matches!(t.twins(), [Some(_), Some(_)])) else { continue };
            let Some((_, part)) = tex.view(desc.as_ref(), true) else { continue };
            if part.plane >= 2 {
                continue;
            }
            let bit = 1u8 << part.plane;
            if let Some(entry) = masks.iter_mut().find(|(id, _)| *id == tex.id) {
                entry.1 |= bit;
            } else {
                masks.push((tex.id, bit));
            }
        }
        masks.into_iter().filter_map(|(id, bits)| (bits == 0b11).then_some(id)).collect()
    }

    /// The enlarged depth texture written by `CS_DepthUpscale` (id + engine object when object-backed).
    ///
    /// # Safety
    /// As [`Self::says`].
    unsafe fn enlarged_target(&mut self, pipe: Pipe, plan: &Plan) -> Option<super::light::EnlargedTarget> {
        let views = plan.stages.iter().flat_map(|s| &s.uavs).flat_map(|run| &run.views).map(|(_, v)| (v.slot, v.entry));
        for (slot, entry) in views.chain(plan.slot_entries.iter().copied()) {
            // SAFETY: the caller's.
            let Some(says) = (unsafe { self.says(pipe, slot, entry) }) else { continue };
            match says {
                Says::Unordered { resource, .. } => {
                    if let Some(tex) = self.r.textures.get(resource.object).filter(|t| t.twins()[0].is_some()) {
                        return Some(super::light::EnlargedTarget { id: tex.id, object: resource.object });
                    }
                }
                Says::Placed { unordered: true, resource, desc } if resource[0] != D3D12_RESOURCE_DIMENSION_BUFFER.0 as u32 => {
                    let addr = self.r.space.title_address(u64::from(desc[10]) | u64::from(desc[11]) << 32);
                    if let Some(tex) = self.r.textures.shown_at(addr).filter(|t| t.twins()[0].is_some()) {
                        return Some(super::light::EnlargedTarget { id: tex.id, object: 0 });
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn enlarged_reader_name(&self) -> String {
        self.program.as_ref().map_or_else(|| "unknown".to_owned(), |(_, p)| if p.title.is_empty() { p.names() } else { p.title.to_owned() })
    }

    /// Tripwire for `enlarged_rest`: runs only on draws/dispatches after `CS_DepthUpscale` in the same frame.
    ///
    /// # Safety
    /// Behind [`Self::arguments`] (and [`Self::bind_targets`] when `graphics`).
    unsafe fn check_enlarged_read(&self, pipe: Pipe, plan: &Plan, target: super::light::EnlargedTarget, graphics: bool) {
        if graphics && self.bound.iter().any(|b| matches!(b.layout, Layout::Depth | Layout::DepthRead) && b.tex.id == target.id) {
            let who = self.enlarged_reader_name();
            super::light::enlarged_was_read("DSV", &who, crate::engine::order::phase());
            return;
        }
        // SAFETY: the caller's; tables were just brought up to date by `arguments`.
        let Some(roots) = (unsafe { pipe.roots(self.ctx) }) else { return };
        let n = usize::from(pipe != Pipe::Graphics);
        let srvs = plan.stages.iter().flat_map(|s| &s.srvs).flat_map(|run| &run.views).map(|(_, v)| (v.slot, v.entry));
        for (slot, entry) in srvs.chain(plan.slot_entries.iter().copied()) {
            let Some(i) = roots.table_at(slot) else { continue };
            // SAFETY: as above; reads the bound view record directly without descriptor-heap lookups.
            let record = unsafe { self.record_at(n, i, entry) };
            if record == 0 {
                continue;
            }
            // SAFETY: a live 32-byte view record of the engine's.
            let Some(tex) = super::records::shader_texture_of(&unsafe { get::<Words>(record as usize) }) else { continue };
            let hit = match tex {
                Ok(object) => {
                    if target.object != 0 { object == target.object } else { self.r.textures.get(object).is_some_and(|t| t.id == target.id) }
                }
                Err(at) => {
                    let addr = self.r.space.title_address(at);
                    self.r.textures.shown_at(addr).is_some_and(|t| t.id == target.id)
                }
            };
            if hit {
                let who = self.enlarged_reader_name();
                super::light::enlarged_was_read("SRV", &who, crate::engine::order::phase());
                return;
            }
        }
    }

    /// The bytes such an entry shows, whatever its kind: the title's address, and how many.
    ///
    /// # Safety
    /// As [`Self::says`].
    pub(super) unsafe fn bytes_said(&mut self, pipe: Pipe, slot: u8, entry: u32) -> Option<(u64, u64)> {
        // SAFETY: the caller's.
        unsafe {
            let i = pipe.roots(self.ctx)?.table_at(slot)?;
            let record = self.cell(usize::from(pipe != Pipe::Graphics), i, entry).record;
            if record == 0 { None } else { self.r.views.bytes_shown(record) }
        }
    }

    /// Where on the card the bytes of such an entry begin: of a buffer, or of constants.
    ///
    /// # Safety
    /// As [`Self::says`].
    pub(super) unsafe fn card_address_said(&mut self, pipe: Pipe, slot: u8, entry: u32) -> Option<u64> {
        // SAFETY: the caller's.
        unsafe {
            let i = pipe.roots(self.ctx)?.table_at(slot)?;
            Some(self.bytes_of(usize::from(pipe != Pipe::Graphics), i, entry)).filter(|at| *at != 0)
        }
    }

    /// The structure for rays such an entry names (the card's address).
    ///
    /// # Safety
    /// As [`Self::says`].
    pub(super) unsafe fn structure_said(&mut self, pipe: Pipe, slot: u8, entry: u32) -> Option<u64> {
        // SAFETY: the caller's.
        unsafe {
            let i = pipe.roots(self.ctx)?.table_at(slot)?;
            self.structure_named(usize::from(pipe != Pipe::Graphics), i, entry)
        }
    }

    /// The programs of the last draw or dispatch: compute, vertex, pixel.
    pub(super) fn hashes(&self) -> [Option<u64>; 3] {
        self.program.as_ref().map_or([None; 3], |(_, p)| p.hashes())
    }

    /// The first target that is bound for colours.
    pub(super) fn bound_colour(&self) -> Option<Arc<Tex>> {
        self.bound.iter().map(|b| &b.tex).find(|t| !t.depth()).cloned()
    }

    /// Before a draw whose program and targets are known: does the light under skin begin or end with it? Whether ours was recorded for that.
    unsafe fn skin_turns(&mut self) -> bool {
        // SAFETY: the caller's.
        unsafe {
            if self.skin.is_some() && !rr::scatters(self.hashes()[2]) { self.skin_is_over() } else { self.skin_begins() }
        }
    }

    /// The depth texture that is bound.
    pub(super) fn bound_depth(&self) -> Option<Arc<Tex>> {
        self.bound.iter().map(|b| &b.tex).find(|t| t.depth()).cloned()
    }

    /// The engine's context.
    pub(super) fn ctx(&self) -> usize {
        self.ctx
    }

    /// Replaces a whole-texture `CS_DepthCopy` (`ec982aaadc623a49`) dispatch with direct `CopyResource(dst, src)`
    /// while keeping single-plane depth textures at `Layout::Home` (zero twin hand-over copies). Returns `false`
    /// without mutating tracker state if any precondition does not hold, so the original compute dispatch runs.
    ///
    /// # Safety
    /// Behind [`Self::arguments`] for the dispatch; the context's thread.
    unsafe fn direct_depth_copy(&mut self, list: &ID3D12GraphicsCommandList7, pipe: Pipe, plan: &Plan, groups: [u32; 3]) -> bool {
        if !plan.slot_entries.is_empty() {
            return false;
        }
        let mut srvs = plan.stages.iter().flat_map(|s| &s.srvs).flat_map(|run| &run.views).map(|(_, v)| (v.slot, v.entry));
        let mut uavs = plan.stages.iter().flat_map(|s| &s.uavs).flat_map(|run| &run.views).map(|(_, v)| (v.slot, v.entry));
        let (Some(src_at), None) = (srvs.next(), srvs.next()) else { return false };
        let (Some(dst_at), None) = (uavs.next(), uavs.next()) else { return false };
        // SAFETY: the caller's.
        let (Some(Says::Shader { resource: src_res, desc: src_desc }), Some(Says::Unordered { resource: dst_res, desc: dst_desc })) =
            (unsafe { (self.says(pipe, src_at.0, src_at.1), self.says(pipe, dst_at.0, dst_at.1)) })
        else {
            return false;
        };
        let (Some(src), Some(dst)) = (self.r.textures.get(src_res.object), self.r.textures.get(dst_res.object)) else {
            return false;
        };
        if src.id == dst.id || src.alias_slot.is_some() || dst.alias_slot.is_some() {
            return false;
        }
        let (Some((_, src_part)), Some((_, dst_part))) = (src.view(src_desc.as_ref(), false), dst.view(dst_desc.as_ref(), true)) else {
            return false;
        };
        if !can_direct_depth_copy(&src.title, src.depth(), src.format, src.planes, src_part, &dst.title, dst.depth(), dst.format, dst.planes, dst_part, groups) {
            return false;
        }
        if !self.tracker.prepare_direct_depth_copy(&src, &dst) {
            return false;
        }
        self.tracker.emit(list);
        if crash::on() {
            let names = self.program.as_ref().map(|(_, p)| p.names()).unwrap_or_default();
            self.crumb(|| names);
        }
        // SAFETY: `src` and `dst` have identical dimension, size, slices, mips, samples and format, and both are at `Layout::Home`.
        unsafe { list.CopyResource(&dst.resource, &src.resource) };
        dst.mark_written();
        self.tracker.wrote(&dst);
        self.waits_for_copies();
        true
    }

    /// Whether this dispatch goes before a sort of a light cache's hits, of which there are none ([`super::light::before_sorts`]): by how long a list it writes, and what empties
    /// the counts by having come right behind that.
    ///
    /// # Safety
    /// Behind [`Self::arguments`] for it; the context's thread.
    #[inline]
    unsafe fn sorts_nothing(&mut self, pipe: Pipe) -> bool {
        use super::light::{Before, DISPATCHES, ONLY_HITS, before_sorts};
        let begun = std::mem::take(&mut self.no_sort);
        let Some(it) = self.program.as_ref().and_then(|(_, p)| before_sorts(p.title)) else { return false };
        if it == Before::Empties {
            return begun;
        }
        // SAFETY: the caller's: the records are bound now.
        unsafe {
            let Some(roots) = pipe.roots(self.ctx) else { return false };
            let Some(table) = roots.table_at(DISPATCHES.0) else { return false };
            let record = self.cell(1, table, DISPATCHES.1).record;
            self.no_sort = record != 0 && self.r.views.bytes_shown(record).is_some_and(|(_, bytes)| bytes == ONLY_HITS);
        }
        self.no_sort
    }

    /// Whether this dispatch clears or prepares shader-bin buffers that have no readers without rays ([`rayless_refl`]):
    /// `CS_ClearShaderBins` for `0x2d20` (light caches) or `0x2d40` (rested screen probes), and `CS_GenerateShaderBinOffsets` /
    /// `CS_ClearShaderBinCoordCounts` for `0x2d40` (rested screen probes).
    ///
    /// # Safety
    /// Behind [`Self::arguments`] for it; the context's thread.
    #[inline]
    unsafe fn rayless_refl_bins(&mut self, pipe: Pipe, begun: bool) -> bool {
        if !rayless_refl::rests() {
            return false;
        }
        let title = self.program.as_ref().map_or("", |(_, p)| p.title);
        if title == rayless_refl::BIN_EMPTIES {
            if begun {
                rayless_refl::counts(RaylessRefl::Bins);
            }
            return begun;
        }
        let (place, check): ((u8, u32), fn(u64) -> bool) = match title {
            rayless_refl::CLEARS_BINS => (rayless_refl::CLEAR_DISPATCHES, rayless_refl::skips_clear_bins),
            rayless_refl::BIN_OFFSETS => (super::light::DISPATCHES, rayless_refl::skips_probe_bins),
            _ => return false,
        };
        // SAFETY: the caller's: the records are bound now.
        let skipped = unsafe {
            let Some(roots) = pipe.roots(self.ctx) else { return false };
            let Some(table) = roots.table_at(place.0) else { return false };
            let record = self.cell(1, table, place.1).record;
            record != 0 && self.r.views.bytes_shown(record).is_some_and(|(_, bytes)| check(bytes))
        };
        if skipped {
            if title == rayless_refl::BIN_OFFSETS {
                self.no_probe_sort = true;
            }
            rayless_refl::counts(RaylessRefl::Bins);
        }
        skipped
    }

    /// Reads the title address and byte length of a compute buffer view at `(slot, entry)`.
    ///
    /// # Safety
    /// Behind [`Self::arguments`] for the dispatch; the context's thread.
    #[inline]
    unsafe fn compute_buffer_at(&mut self, pipe: Pipe, (slot, entry): (u8, u32)) -> Option<(u64, u64)> {
        // SAFETY: the caller's: the records are bound now.
        unsafe {
            let roots = pipe.roots(self.ctx)?;
            let table = roots.table_at(slot)?;
            let record = self.cell(1, table, entry).record;
            if record == 0 {
                return None;
            }
            let (addr, bytes) = self.r.views.bytes_shown(record)?;
            Some((self.r.space.title_address(addr), bytes))
        }
    }

    /// Learns shader-bin buffer addresses with ray tracing on and skips dead bin clears/offsets on rested frames ([`rested_hit_bins`]).
    ///
    /// # Safety
    /// Behind [`Self::arguments`] for the dispatch; the context's thread.
    #[inline]
    unsafe fn rested_hit_bins_sort(&mut self, pipe: Pipe, prev_skip_clear: Option<rested_hit_bins::Kind>) -> Option<rested_hit_bins::Kind> {
        let title = self.program.as_ref().map_or("", |(_, p)| p.title);
        let (first, second) = match title {
            rayless_refl::CLEARS_BINS => {
                // SAFETY: the caller's.
                unsafe { (self.compute_buffer_at(pipe, rayless_refl::CLEAR_DISPATCHES), self.compute_buffer_at(pipe, rested_hit_bins::CLEAR_DISPATCHES_SECOND)) }
            }
            rayless_refl::BIN_OFFSETS => {
                // SAFETY: the caller's.
                unsafe { (self.compute_buffer_at(pipe, super::light::DISPATCHES), self.compute_buffer_at(pipe, rested_hit_bins::DISPATCHES_SECOND)) }
            }
            rayless_refl::BIN_EMPTIES => (None, None),
            _ => return None,
        };
        let frame = self.r.space.frames();
        let phase = crate::engine::order::phase();
        let skipped = rested_hit_bins::sort_dispatch(&mut self.rested_hit_bins, frame, phase, title, prev_skip_clear, first, second);
        if let Some(kind) = skipped {
            rested_hit_bins::counts(kind);
        }
        skipped
    }

    /// Records a dispatch with the state in the context; `indirect`: the card reads the numbers of groups at a title address.
    ///
    /// # Safety
    /// See [`Self::begin`].
    pub(crate) unsafe fn dispatch(&mut self, groups: [u32; 3], indirect: Option<u64>) {
        // SAFETY: the caller's, all the way down.
        unsafe {
            if self.skin.is_some() {
                self.skin_is_over();
            }
            let mut peeked_title: Option<&'static str> = None;
            if !self.compute_queue && (self.beside_tiled || sun_tiled_queue::is_active()) {
                let program: usize = ctx!(self, at::PROGRAM);
                let object = if program == 0 || get::<u64>(program + 0x50) & 0x300_0000_0000_0000 == 0x200_0000_0000_0000 { 0 } else { get::<usize>(program + 0x120) };
                if object != 0 {
                    peeked_title = self.program_of(object).map(|p| p.title);
                }
                if self.beside_tiled && (indirect.is_none() || !peeked_title.is_some_and(sun_tiled_queue::is_tiled)) {
                    self.end();
                }
                if !self.beside_tiled
                    && peeked_title.is_some_and(sun_tiled_queue::is_reveal)
                    && let Some(slot) = sun_tiled_queue::active_slot()
                {
                    self.join_beside_now(slot, true);
                }
            }
            if !self.begin_list() {
                return;
            }
            let prev_probe_sort = std::mem::take(&mut self.no_probe_sort);
            let prev_rt_skip_clear = self.rested_hit_bins.take_skip_clear();
            let prev_lamp_reach = self.lamp_reach.take();
            let pipe = if self.compute_queue { Pipe::Async } else { Pipe::Compute };
            if indirect.is_none()
                && MESHLET_CULL_LAZY.is_in_place()
                && let Some((slot_word, uav)) = crate::engine::meshlet_cull_lazy::take_init_uav_override(groups)
            {
                let (slot_off, dirty_bit) = crate::engine::meshlet_cull_lazy::uav_slot_offset_and_bit(slot_word);
                self.put(at::UNORDERED + slot_off, uav);
                self.put(at::PENDING, ctx!(self, at::PENDING, u64) | dirty_bit);
            }
            let (bits, before) = self.raised(pipe);
            if pipe == Pipe::Compute && before & engine::SHARED != 0 {
                self.put(at::DRAW_BITS, ctx!(self, at::DRAW_BITS, u64) | engine::SHARED);
            }
            self.note_tables(1, bits);
            self.put(at::WORKED, 1u8);
            let gi_barriers_on = !self.compute_queue && !self.beside_tiled && gi_barriers::active();
            let gi_next = if gi_barriers_on {
                let program: usize = ctx!(self, at::PROGRAM);
                let object = if program == 0 || get::<u64>(program + 0x50) & 0x300_0000_0000_0000 == 0x200_0000_0000_0000 { 0 } else { get::<usize>(program + 0x120) };
                (object != 0).then(|| self.program_of(object).map(|p| (p.hashes()[0], p.title))).flatten().map(|(next_hash, next_title)| {
                    let in_gi = gi_barriers::is_gi_dispatch(next_title, crate::engine::order::phase());
                    let disjoint = self.gi_deferred.is_empty() && self.gi_last.zip(next_hash).is_some_and(|(prev, next)| gi_barriers::is_disjoint_pair(prev, next));
                    (in_gi, disjoint)
                })
            } else {
                None
            };
            if !self.barriers_for_and_join(gi_next) {
                return;
            }
            let r = self.shared();
            let program: usize = ctx!(self, at::PROGRAM);
            // (A program whose pipeline the engine has not made yet has another number there.)
            let object = if program == 0 || get::<u64>(program + 0x50) & 0x300_0000_0000_0000 == 0x200_0000_0000_0000 { 0 } else { get::<usize>(program + 0x120) };
            let made = self.program_of(object).and_then(|p| {
                let made = r.programs.ready(p, false);
                if made.is_none() {
                    r.programs.passed_over(p, r.space.frames());
                }
                made
            });
            let Some(made) = made else {
                self.alpha_chain = AlphaChain::Idle;
                self.rested_hit_bins.clear_pending_alpha();
                r.counts.left_out.fetch_add(1, Relaxed);
                r.counts.not_made_compute.fetch_add(u64::from(object == 0), Relaxed);
                self.write_down(pipe, "LEFT OUT (no pipeline)", None, None, None);
                return;
            };
            if !self.compute_queue
                && !self.beside_tiled
                && indirect.is_some()
                && peeked_title.is_some_and(sun_tiled_queue::is_tiled)
                && sun_tiled_queue::runs(r.rays.on())
                && !self.enter_beside()
            {
                return;
            }
            if indirect.is_some()
                && MESHLET_CULL_LAZY.is_in_place()
                && crate::engine::meshlet_cull_lazy::skips_speculative_init(self.hashes()[0], self.program.as_ref().map_or("", |(_, p)| p.title))
            {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (speculative meshlet init)", None, None, None);
                return;
            }
            if indirect.is_some() && self.hashes()[0].is_some_and(|h| super::gi_pace::skip_check(h, r.space.frames())) {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (GI check pace)", None, None, None);
                return;
            }
            let rest = self.hashes()[0].and_then(gather_rest::of);
            let rests = rest.is_some() && gather_rest::rests();
            if rests && rest == Some(Rest::LeftOut) {
                if self.hashes()[0].is_some_and(super::probes_shine::dead_at_rest) {
                    super::probes_shine::counted_rest_skip();
                }
                if self.hashes()[0].is_some_and(gather_rest::prefilter_rested_rays) {
                    crate::engine::gather_rest::note_prefilter_rested_rays();
                }
                if self.hashes()[0].is_some_and(gather_rest::dead_with_rays) {
                    gather_rest::counted_dead_skip();
                }
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (the light rests)", None, None, None);
                return;
            }
            let history_step = self.hashes()[0].and_then(history_rest::of);
            let history_by_part = history_step.is_some() && history_rest::rests_in(r.space.frames());
            let history_speed = history_step.is_some() && !history_by_part && post_at_speed::rests_history(r.space.frames());
            let history = history_step.filter(|_| history_by_part || history_speed);
            if history == Some(Step::Depths) {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (nobody asks what was hidden)", None, None, None);
                return;
            }
            let fog = self.hashes()[0].and_then(fog_rest::of);
            let fog_does = if fog.is_some() { fog_rest::chosen() } else { Chosen::Runs };
            if fog == Some(Fog::Marches) && fog_does == Chosen::Rests {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (the fog rests)", None, None, None);
                return;
            }
            if POST_REST.on()
                && !crate::script_watch::cutscene_plays()
                && super::purpose::rest_window(r.space.frames())
                && super::purpose::post_compute_rests(self.program.as_ref().map_or("", |(_, p)| p.title), crate::engine::order::phase())
            {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (post rests)", None, None, None);
                return;
            }
            // (Every program of the sky's is told, also one that will run: what a frame asks for says whether the next one may rest.)
            if crate::engine::sky_rest::watches()
                && super::purpose::is_of_the_sky(self.program.as_ref().map_or("", |(_, p)| p.title), crate::engine::order::phase())
                && crate::engine::sky_rest::leaves_out(r.space.frames(), self.hashes()[0].unwrap_or(0), indirect.is_none().then_some(groups))
            {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (the sky rests)", None, None, None);
                return;
            }
            let rayless_refl_on = rayless_refl::rests();
            if rayless_refl_on {
                let hash = self.hashes()[0].unwrap_or(0);
                let title = self.program.as_ref().map_or("", |(_, p)| p.title);
                if let Some(kind) = self.alpha_chain.step(hash, title, rayless_refl::alpha_dead(), rayless_refl::hits_rest()) {
                    rayless_refl::counts(kind);
                    r.counts.left_out.fetch_add(1, Relaxed);
                    self.write_down(pipe, kind.reason(), None, None, None);
                    return;
                }
            } else {
                self.alpha_chain = AlphaChain::Idle;
            }
            let alpha_gi = self.hashes()[0].and_then(alpha_gi_rest::of);
            let alpha_gi_rests = alpha_gi.is_some() && alpha_gi_rest::rests_in(r.space.frames());
            if alpha_gi_rests && matches!(alpha_gi, Some(AlphaGi::RayWork | AlphaGi::Shade | AlphaGi::Spatial)) {
                alpha_gi_rest::counts_left_out();
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (the alpha light volume rests)", None, None, None);
                return;
            }
            let rested_hit_bins_on = rested_hit_bins::active();
            if rested_hit_bins_on {
                let title = self.program.as_ref().map_or("", |(_, p)| p.title);
                let indirect_addr = indirect.map(|a| r.space.title_address(a));
                if let Some(kind) = rested_hit_bins::early_skip(&mut self.rested_hit_bins, r.space.frames(), crate::engine::order::phase(), title, indirect_addr) {
                    rested_hit_bins::counts(kind);
                    r.counts.left_out.fetch_add(1, Relaxed);
                    self.write_down(pipe, kind.reason(), None, None, None);
                    return;
                }
            } else {
                self.rested_hit_bins.reset();
                rested_hit_bins::clear_bases();
            }
            let mirror_dead_on = mirror_rest::dead_active() && mirror_rest::rests();
            if mirror_dead_on {
                let hash = self.hashes()[0].unwrap_or(0);
                let title = self.program.as_ref().map_or("", |(_, p)| p.title);
                if let Some(kind) = self.opaque_chain.step(crate::engine::order::phase(), hash, title, indirect.is_none()) {
                    mirror_rest::count_dead(kind);
                    r.counts.left_out.fetch_add(1, Relaxed);
                    self.write_down(pipe, kind.reason(), None, None, None);
                    return;
                }
            } else {
                self.opaque_chain = mirror_rest::OpaqueChain::Idle;
            }
            let mirror = self.hashes()[0].and_then(mirror_rest::of);
            let mirrors_rest = mirror.is_some() && mirror_rest::rests();
            // (At rest one corner is listed.)
            let groups = if mirrors_rest && mirror == Some(Mirror::Lists) && indirect.is_none() { [1; 3] } else { groups };
            let list = self.lent();
            // Skip shared `Clock::answers` on sixth-queue compute lists (dedicated split-buffer timing lives in `sun_tiled_queue`).
            if !self.beside_tiled && clock::running().is_some() {
                if clock::by_pass() {
                    if let Some(clock) = clock::running() {
                        self.written();
                        if let Some(open) = &mut self.open {
                            let phase = crate::engine::order::phase();
                            let title = self.program.as_ref().map_or("", |(_, p)| p.title);
                            let sub = super::purpose::compute_pass(title, phase);
                            let mut kind = DefaultHasher::new();
                            (1u8, phase, sub).hash(&mut kind);
                            clock.mark(open, (kind.finish() & !(3u64 << 62)) | (1u64 << 62), || {
                                let phase = phase.map_or_else(|| "no phase".to_owned(), crate::engine::order::phase_name);
                                format!("pass [{phase} | cs | {sub}]")
                            });
                        }
                    }
                } else {
                    let names = self.program.as_ref().map(|(_, p)| format!("{} {}", p.names(), p.title)).unwrap_or_default();
                    self.timed(object as u64, || names.trim_end().to_owned());
                }
            }
            let original_made = made;
            let swapped_made = if self.sun_prop_cull.is_some() || self.hashes()[0] == Some(sun_prop_cull::PROP_NO_CULL) {
                self.try_swap_sun_prop_cull(pipe, original_made, groups, indirect)
            } else {
                None
            };
            let made: &Made = swapped_made.as_deref().unwrap_or(original_made);
            let mut args_ok = self.arguments(&list, pipe, made, 0);
            if args_ok && (r.textures.has_widen_copies() || r.textures.has_widen_rebinds()) {
                self.flush_widened(&list);
                args_ok = self.arguments(&list, pipe, made, 0);
            }
            if swapped_made.is_some() {
                self.sun_cull_override = None;
            }
            if !args_ok {
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (arguments)", None, None, None);
                return;
            }
            if swapped_made.is_some() {
                sun_prop_cull::note_swapped(groups[0]);
            }
            if let Some(Fog::Ends(of)) = fog
                && fog_does == Chosen::Rests
            {
                self.carries_fog(pipe, of);
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (the fog rests, and was carried over)", None, None, None);
                return;
            }
            if rest == Some(Rest::HandsOn) {
                self.hands_light_on(pipe, rests);
                if rests {
                    r.counts.left_out.fetch_add(1, Relaxed);
                    self.write_down(pipe, "LEFT OUT (the light rests, what it keeps was copied)", None, None, None);
                    return;
                }
            }
            if alpha_gi == Some(AlphaGi::HandsOn) {
                let copied = self.hands_alpha_gi_on(pipe, alpha_gi_rests);
                if alpha_gi_rests {
                    let why = if copied {
                        alpha_gi_rest::counts_copied();
                        "LEFT OUT (the alpha light volume rests, what it keeps was copied)"
                    } else {
                        "LEFT OUT (the alpha light volume rests, copy failed)"
                    };
                    r.counts.left_out.fetch_add(1, Relaxed);
                    self.write_down(pipe, why, None, None, None);
                    return;
                }
            }
            let mut shown = None;
            if mirror == Some(Mirror::Shows) {
                if mirrors_rest {
                    let (back, ended_list) = self.mirrors_back(pipe, made);
                    shown = back;
                    if ended_list {
                        // (That ended the list, or ran inline with `ASIDE_INLINE`, resetting what was set in it.)
                        let there = self.begin();
                        let args_ok = there && {
                            let list = self.list();
                            let mut ok = self.arguments(&list, pipe, made, 0);
                            if ok && (r.textures.has_widen_copies() || r.textures.has_widen_rebinds()) {
                                self.flush_widened(&list);
                                ok = self.arguments(&list, pipe, made, 0);
                            }
                            ok
                        };
                        if !args_ok {
                            r.counts.left_out.fetch_add(1, Relaxed);
                            self.write_down(pipe, "LEFT OUT (arguments, behind the reflections' copy)", None, None, None);
                            return;
                        }
                        if shown.is_some() && clock::running().is_some() {
                            let names = self.program.as_ref().map(|(_, p)| format!("{} {}", p.names(), p.title)).unwrap_or_default();
                            self.timed(object as u64, || names.trim_end().to_owned());
                        }
                    }
                } else {
                    self.asks_for_mirrors(made);
                }
            }
            if shown.is_none() && self.hashes()[0].is_some_and(mirror_rest::resolve_fast_prewarm) {
                self.asks_for_fast_mirrors(made);
            }
            let list = self.lent();
            let (groups, indirect) = shown.as_ref().map_or((groups, indirect), |([x, y], _)| ([*x, *y, 1], None));
            if self.hashes()[0].is_some_and(|p| WEIGH.contains(&p)) {
                // (For everything whatever the switch says: Intel's driver for Windows is known to let a narrower one through.)
                self.tracker.memory();
            }
            let gathers = gathers(self.hashes()[0], gathers_in_turn());
            if gathers {
                self.tracker.memory();
            }
            let exact_rt = wants_exact_rt(r.rays.on(), super::rays::exact_barriers(), made.plan.stages.iter().any(|s| !s.structures.is_empty()));
            if careful::on(Part::Hits) {
                let (waits, run) = turn_of_hits(self.program.as_ref().is_some_and(|(_, p)| shades_hits(p.title)), self.hits);
                self.hits = run;
                if waits {
                    self.tracker.memory();
                }
            }
            // The depth made as large as the output is a depth texture, and so a program writes it in a twin: all its texels went there and back around this one
            // dispatch, which costs more than that does. (Asked here, for only now a view says what it shows.)
            let enlarges = pipe == Pipe::Compute && indirect.is_none() && self.hashes()[0] == Some(super::light::ENLARGES);
            let enlarged_rests = enlarges && super::light::enlarged_rests();
            let arm_enlarged = enlarges && (enlarged_rests || super::light::enlarged_watches_hold());
            // (A lamp's kept map of shadows goes into the one of this frame by a program too, before what moves is drawn there.)
            let keeps = pipe == Pipe::Compute && indirect.is_none() && self.hashes()[0] == Some(DEPTH_COPY);
            if keeps && self.tracker.defers_twins() && self.direct_depth_copy(&list, pipe, &made.plan, groups) {
                if listing::on() {
                    self.write_down(pipe, "COPY (CS_DepthCopy direct)", None, Some((made, 0)), None);
                }
                self.worked = true;
                self.tally.copies += 1;
                self.tally.depth_copied += 1;
                return;
            }
            let enlarged: Vec<u32> = if enlarged_rests || enlarges && ENLARGED_WHOLE.on() || keeps && LAMP_MAPS_WHOLE.on() {
                self.uav_twins_written_by(pipe, &made.plan)
            } else {
                Vec::new()
            };
            if arm_enlarged {
                if let Some(target) = self.enlarged_target(pipe, &made.plan) {
                    super::light::enlarged_arm(r.space.frames(), target);
                }
            } else if enlarges {
                super::light::enlarged_disarm();
            }
            if enlarged_rests {
                self.tracker.stays_home(&enlarged);
                super::light::enlarged_is_left_out();
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (nobody reads the enlarged depth)", None, None, None);
                return;
            }
            // (Lists for a compute queue owe something, and with `WRITTEN_LATE` those for the graphics queue.)
            if self.beside_tiled {
                let these = self.uav_textures_written_by(pipe, &made.plan);
                for &id in &these {
                    if !self.beside_written.contains(&id) {
                        self.beside_written.push(id);
                    }
                }
                if self.tracker.owes() {
                    self.tracker.writes(Some(&these));
                }
            } else if self.tracker.owes() {
                // (On a compute queue as ever.)
                let named = self.tracker.owes_late() && WRITTEN_NAMED.on() || self.tracker.owes_twins();
                let these = self.written_by(pipe, &made.plan, named);
                self.tracker.writes(these.as_deref());
            }
            if !enlarged.is_empty() {
                let of = if keeps { DEPTH_COPIED } else { super::light::ENLARGED_BY };
                self.tracker.made_whole(&enlarged, std::array::from_fn(|i| groups[i].saturating_mul(of[i])));
            }
            // NVIDIA alone, matching `SAVINGS` (`Cards::Nvidia`) and `ours.rs::PROVED_ON_NVIDIA`.
            let masks = pipe == Pipe::Compute
                && indirect.is_none()
                && self.hashes()[0] == Some(MATERIAL_MASKS)
                && super::card::is_nvidias()
                && MASKS_WHOLE.on();
            let mut planes_for_cmd = if self.tracker.owes_planes() {
                Some(self.planes_written_by(pipe, &made.plan))
            } else {
                None
            };
            if self.tracker.owes_planes() {
                self.tracker.writes_planes_late(planes_for_cmd.as_ref().and_then(|p| p.as_deref()));
            }
            if masks {
                let both = self.uav_both_planes_written_by(pipe, &made.plan);
                if !both.is_empty() {
                    self.tracker.made_whole_planes(&both, std::array::from_fn(|i| groups[i].saturating_mul(MATERIAL_MASKS_BY[i])));
                }
            }
            if self.tracker.watches_planes() {
                let these = planes_for_cmd.take().unwrap_or_else(|| self.planes_written_by(pipe, &made.plan));
                self.tracker.writes_planes(these);
            }
            self.tracker.emit_said(&list);
            if self.sorts_nothing(pipe) {
                self.worked = true;
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (no hits to sort)", None, None, None);
                return;
            }
            if rayless_refl_on && self.rayless_refl_bins(pipe, prev_probe_sort) {
                self.worked = true;
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, RaylessRefl::Bins.reason(), None, None, None);
                return;
            }
            if rested_hit_bins_on
                && let Some(kind) = self.rested_hit_bins_sort(pipe, prev_rt_skip_clear)
            {
                self.worked = true;
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, kind.reason(), None, None, None);
                return;
            }
            let role = self.role();
            if role == Some(Role::Misses)
                && mirror_dead_on
                && crate::engine::order::phase() == Some(mirror_rest::LIGHTING_PHASE)
                && self.whose_misses(pipe) == 0
            {
                mirror_rest::count_dead(mirror_rest::DeadKind::Resolve);
                self.worked = true;
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, mirror_rest::DeadKind::Resolve.reason(), None, None, None);
                return;
            }
            if role == Some(Role::Misses) && self.misses_nothing(pipe) {
                if rayless_refl::skips_miss_clear(self.whose_misses(pipe)) {
                    rayless_refl::counts(RaylessRefl::Alpha);
                } else {
                    self.reflect_nothing(&list, pipe);
                }
                self.worked = true;
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (no rays)", None, None, None);
                return;
            }
            // Pre-warm `estimate.rs::Passes` once on the first `CS_Disocclusion` dispatch so `post_at_speed` never creates a PSO mid-drive.
            if history_step == Some(Step::Mask) && post_at_speed::needs_history_warm() {
                let _ = self.passes();
            }
            // (If its picture is not found, the engine's program runs: nothing was touched yet.)
            if history == Some(Step::Mask) && self.was_hidden_nowhere(&list, pipe) {
                if history_speed {
                    post_at_speed::counted_history();
                }
                self.worked = true;
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (nothing was hidden)", None, None, None);
                return;
            }
            if let Some(step) = self.hashes()[0].and_then(far_lit::of).filter(|_| far_lit::rests())
                && self.far_is_lit(&list, pipe, step)
            {
                self.worked = true;
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (no rays to far lights)", None, None, None);
                return;
            }
            // (Behind the barriers, which stay: whoever reads the table waits as ever, and by them it is known whether somebody else wrote it.)
            if indirect.is_none() && pipe == Pipe::Compute && self.hashes()[0] == Some(tables_rest::SAME) && tables_rest::rests() && self.table_is_there(pipe, &made.plan) {
                self.worked = true;
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (the table is there)", None, None, None);
                return;
            }
            if indirect.is_none() && pipe == Pipe::Compute && exposure_rest::watches() && self.exposure_compute_rests(pipe, &made.plan, groups) {
                self.worked = true;
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (exposure rests)", None, None, None);
                return;
            }
            if indirect.is_none() && pipe == Pipe::Compute && exposure_direct::watches() && self.exposure_direct_compute(pipe, &made.plan) {
                self.worked = true;
                r.counts.left_out.fetch_add(1, Relaxed);
                self.write_down(pipe, "LEFT OUT (exposure reads scene directly)", None, None, None);
                return;
            }
            if indirect.is_none() && pipe == Pipe::Compute && post_at_speed::watches() {
                let title = self.program.as_ref().map_or("", |(_, p)| p.title);
                if self.post_at_speed_compute_rests(pipe, &made.plan, title) {
                    self.worked = true;
                    r.counts.left_out.fetch_add(1, Relaxed);
                    self.write_down(pipe, "LEFT OUT (post bloom rests at speed)", None, None, None);
                    return;
                }
            }
            let held = role == Some(Role::Air) && self.hold_air(&list, pipe);
            if held {
                // (Ours went between: what comes is the engine's again, for the clock too.)
                if clock::running().is_some() {
                    let names = self.program.as_ref().map(|(_, p)| format!("{} {}", p.names(), p.title)).unwrap_or_default();
                    self.timed(object as u64, || names.trim_end().to_owned());
                }
                if !self.arguments(&list, pipe, made, 0) {
                    self.worked = true;
                    r.counts.left_out.fetch_add(1, Relaxed);
                    self.write_down(pipe, "LEFT OUT (arguments)", None, None, None);
                    return;
                }
            }
            let (reach, reach_ran) = match self.hashes()[0].and_then(lamp_squares::of) {
                Some(which) if indirect.is_none() => match self.reach_of_squares(&list, pipe, &made.plan, which, groups, prev_lamp_reach) {
                    Some((reach, ran)) => (Some(reach), ran),
                    None => (None, false),
                },
                _ => (None, false),
            };
            if reach_ran {
                // (As above: ours went between.)
                if clock::running().is_some() {
                    let names = self.program.as_ref().map(|(_, p)| format!("{} {}", p.names(), p.title)).unwrap_or_default();
                    self.timed(object as u64, || names.trim_end().to_owned());
                }
                if !self.arguments(&list, pipe, made, 0) {
                    self.worked = true;
                    r.counts.left_out.fetch_add(1, Relaxed);
                    self.write_down(pipe, "LEFT OUT (arguments)", None, None, None);
                    return;
                }
            }
            // (Behind the barriers: see `crumb_draw`.)
            if crash::on() {
                let names = self.program.as_ref().map(|(_, p)| p.names()).unwrap_or_default();
                self.crumb(|| names);
            }
            if rest == Some(Rest::Again) {
                self.lights_again(&list, made, rests);
            }
            if !rests
                && let Some(hash) = self.hashes()[0]
            {
                let quarter_bound = if let Some(ours) = super::gather_quarter::gather_of(hash) {
                    self.gathers_quarter(&list, made, hash, r.space.frames(), ours)
                } else {
                    false
                };
                if !quarter_bound
                    && let Some(ours) = super::gather_fast::gather_of(hash)
                {
                    self.gathers_fast(&list, made, hash, ours);
                }
            }
            let mut gather_quarter_8x8 = false;
            if self.hashes()[0] == Some(gather_rest::MIXES) {
                // (A frame at rest has no light of its own to even out.)
                let mut other = false;
                if !rests && super::young_light::of(gather_rest::MIXES) {
                    self.evens_young_light(&list, made);
                    other = true;
                }
                if super::probes_shine::of(gather_rest::MIXES) {
                    self.shines_probes_alone(&list, made, rests);
                    other = true;
                }
                if !other
                    && indirect.is_none()
                    && reach.is_none()
                    && (!rests || (rest == Some(Rest::Again) && gather_rest::ready()))
                {
                    if super::gather_quarter::mix_of(gather_rest::MIXES, r.space.frames(), rests) {
                        gather_quarter_8x8 = self.mixes_quarter(&list, made, r.space.frames(), groups[0], rests);
                    }
                    if !gather_quarter_8x8 && !rests && super::gather_fast::mix_of(gather_rest::MIXES) {
                        gather_quarter_8x8 = self.mixes_fast(&list, made);
                    }
                }
            }
            if let Some(hash) = self.hashes()[0]
                && (hash == super::grass_depth::CULLS || super::grass_depth::is_sibling(hash))
                && super::grass_depth::of(hash, r.space.frames())
            {
                use super::grass_depth::{JOBS, RAW, RECORDS};
                let [jobs, records, raw] = [JOBS, RECORDS, RAW].map(|(slot, entry)| self.bytes_said(pipe, slot, entry));
                super::grass_depth::look(
                    hash,
                    jobs,
                    records,
                    raw,
                    if indirect.is_none() { groups[0] } else { 0 },
                    |place| r.views.tex_id(place),
                );
            }
            if let Some(ours) = self.hashes()[0].and_then(sun_chequered::of) {
                self.suns_tiles_by_hand(&list, made, ours);
            }
            if let Some(ours) = self.hashes()[0].and_then(bilateral_grid::of) {
                self.bilateral_grid_by_hand(&list, made, ours);
            }
            if self.hashes()[0].is_some_and(shader_bins::of) {
                self.shader_bins_by_hand(&list, made);
            }
            if self.hashes()[0].is_some_and(spatial_filter::of) {
                self.spatial_filter_by_hand(&list, made);
            }
            if let Some(form) = self.hashes()[0].and_then(bent_cones::of) {
                self.bent_cones_by_hand(&list, made, form);
            }
            if self.hashes()[0].is_some_and(eval_rays::of) {
                self.eval_rays_by_hand(&list, made);
            }
            if let Some(ours) = self.hashes()[0].and_then(super::material_masks::of) {
                self.material_masks_by_hand(&list, made, ours);
            }
            if let Some(ours) = self.hashes()[0].and_then(super::proj_decal::of) {
                self.proj_decal_by_hand(&list, made, ours);
            }
            if let Some(pass) = self.hashes()[0].and_then(alpha_blur::of) {
                self.alpha_blur_by_hand(&list, made, pass);
            }
            if let Some((_, ours)) = &shown {
                self.mirrors_again(&list, ours);
            } else if self.hashes()[0].is_some_and(mirror_rest::resolve_fast_of) {
                self.mirrors_resolve_fast(&list, made);
            }
            if !enlarges {
                if let Some(target) = super::light::enlarged_watch_for(|| r.space.frames()) {
                    self.check_enlarged_read(pipe, &made.plan, target, false);
                }
            }
            let grass_bracket = if self.hashes()[0] == Some(super::grass_depth::CULLS) {
                self.grass_depth_before(&list, pipe, made, groups, indirect)
            } else {
                None
            };
            if let Some(bracket) = grass_bracket {
                if clock::running().is_some() {
                    let names = self.program.as_ref().map(|(_, p)| format!("{} {}", p.names(), p.title)).unwrap_or_default();
                    self.timed(object as u64, || names.trim_end().to_owned());
                }
                if !self.arguments(&list, pipe, made, 0) {
                    self.grass_depth_after(&list, bracket);
                    self.worked = true;
                    r.counts.left_out.fetch_add(1, Relaxed);
                    self.write_down(pipe, "LEFT OUT (arguments)", None, None, None);
                    return;
                }
            }
            let began = slow::begins();
            if exact_rt {
                super::rays::before_trace_barrier(&list);
            }
            let cost = if indirect.is_none() { super::call_cost::begins() } else { 0 };
            match indirect {
                None => match reach {
                    Some((numbers, at)) => list.ExecuteIndirect(&r.signatures[2], 1, numbers, at, None, 0),
                    None => list.Dispatch(groups[0], if gather_quarter_8x8 { super::gather_quarter::dispatch_y(groups[1]) } else { groups[1] }, groups[2]),
                },
                Some(address) => {
                    if !self.indirect(&list, 2, address) {
                        return;
                    }
                }
            }
            super::call_cost::ends(super::call_cost::Call::Dispatch, cost);
            if let Some(bracket) = grass_bracket {
                self.grass_depth_after(&list, bracket);
            }
            if exact_rt {
                super::rays::after_trace_barrier(&list);
            }
            slow::is_over(began, || format!("to dispatch {} ({pipe:?}, {indirect:x?})", made.past()));
            if gathers {
                self.tracker.memory();
            }
            if (self.exact() || self.compute_waits() || gi_barriers_on) && self.hashes()[0] == Some(WHICH_WINDOWS) {
                self.tracker.wait(Wait::WRITTEN_BY_ONE);
            }
            if crate::engine::light_parts::counts() {
                let title = self.program.as_ref().map_or("", |(_, p)| p.title);
                crate::engine::light_parts::passes(title, shades_hits(title));
            }
            if many::OURS.counts() {
                let program = self.program.as_ref().map(|(_, p)| p);
                many::OURS.takes(object, indirect.is_none().then_some(groups), || program.map(|p| p.names()).unwrap_or_default());
            }
            if listing::on() {
                let what = indirect.map_or_else(|| format!("dispatch {} {} {}", groups[0], groups[1], groups[2]), |a| format!("dispatch at {a:#x}"));
                self.write_down(pipe, &what, indirect.map(|a| (2, a)), Some((made, 0)), None);
            }
            if listing::watches() {
                self.tell_of_writes(pipe, made, &format!("{groups:?} {indirect:x?}"));
            }
            self.worked = true;
            self.gi_last = if gi_barriers_on && !self.beside_tiled && !gi_next.is_some_and(|(_, disjoint)| disjoint) { self.hashes()[0] } else { None };
            if self.beside_tiled {
                sun_tiled_queue::note_dispatch();
            }
            self.tally.dispatches += 1;
            super::call_cost::drawn(true, made.plan.dwords, || r.space.frames());
            if rr::makes() {
                self.tell_of_rays(pipe);
            }
            if let Some(role) = role.filter(|_| !held) {
                self.follow(&list, pipe, &made.plan, role);
            }
            if rr::makes() {
                self.even_out(pipe);
                self.own_rays(pipe);
            }
            self.smooth(pipe);
            if mirror == Some(Mirror::Shows) && !mirrors_rest {
                self.keeps_mirrors(pipe);
            }
            if let Some(Fog::Ends(of)) = fog
                && fog_does == Chosen::Keeps
            {
                self.keeps_fog(pipe, of);
            }
            if let Some(hash) = self.hashes()[0] {
                match hash {
                    sun_prop_cull::PROP_CULL => {
                        if swapped_made.is_none() && sun_prop_cull::is_on() {
                            self.capture_sun_prop_cull(pipe, original_made, indirect);
                        }
                        if super::grass_depth::is_active() {
                            self.capture_grass_sibling(pipe, groups, indirect);
                        }
                    }
                    super::grass_depth::TREE_CULL => {
                        if super::grass_depth::is_active() {
                            self.capture_grass_sibling(pipe, groups, indirect);
                        }
                    }
                    super::grass_depth::BATCH_MESHLETS => {
                        if super::grass_depth::wants_pyramid() {
                            self.capture_grass_pyramid(pipe);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// The engine's record at `(n, table_index, entry)` without triggering a lookup or ring allocation.
    unsafe fn record_at(&self, n: usize, i: usize, entry: u32) -> u64 {
        let t = &self.tables[n][i];
        if t.run != NONE {
            let place = t.run + entry;
            // SAFETY: a variable of the engine's.
            if place < TITLE { (unsafe { get::<u64>(self.r.engine.views) }) + 32 * u64::from(place) } else { 0 }
        } else {
            t.cells.get(entry as usize).map_or(0, |c| c.record)
        }
    }

    /// Swaps a sun-cascade `CS_Prop_BatchNoCull` dispatch to the same list's `CS_Prop_BatchCull` pipeline when every binding, view and bound matches.
    ///
    /// # Safety
    /// See [`Self::begin`]; called from [`Self::dispatch`] after [`Self::note_tables`] and before [`Self::arguments`].
    unsafe fn try_swap_sun_prop_cull(&mut self, pipe: Pipe, nocull: &Made, groups: [u32; 3], indirect: Option<u64>) -> Option<Arc<Made>> {
        let hash = self.hashes()[0].unwrap_or(0);
        if self.sun_prop_cull.is_none() && hash != sun_prop_cull::PROP_NO_CULL {
            return None;
        }
        match sun_prop_cull::state() {
            sun_prop_cull::State::Off => {
                if self.sun_prop_cull.is_some() {
                    self.sun_prop_cull = None;
                }
                return None;
            }
            sun_prop_cull::State::Held => {
                self.sun_prop_cull = None;
                if hash == sun_prop_cull::PROP_NO_CULL {
                    sun_prop_cull::note_held(if indirect.is_none() { groups[0] } else { 0 });
                }
                return None;
            }
            sun_prop_cull::State::Active => {}
        }
        if !sun_prop_cull::keeps_state(hash) {
            self.sun_prop_cull = None;
            return None;
        }
        if hash != sun_prop_cull::PROP_NO_CULL || indirect.is_some() || groups[0] == 0 || groups[1] != 1 || groups[2] != 1 || self.no_room {
            return None;
        }
        let kept = self.sun_prop_cull.clone()?;
        if kept.made.state().is_none() || kept.made.signature.is_none() || !sun_prop_cull::compatible_plans(&kept.made.plan, &nocull.plan) {
            sun_prop_cull::skip_plan();
            return None;
        }
        // SAFETY: the caller's; brings the compute tables up to date (idempotent for `arguments` right after).
        let Some(roots) = (unsafe { pipe.roots(self.ctx) }) else {
            sun_prop_cull::skip_bind();
            return None;
        };
        // SAFETY: as above; `table` does not allocate from `piece` or `ring`.
        unsafe { (0..4).for_each(|i| self.table(pipe, 1, i, &roots)) };
        let (Some(i_cbv), Some(i_raw)) = (roots.table_at(sun_prop_cull::CBV.0), roots.table_at(sun_prop_cull::RAW.0)) else {
            sun_prop_cull::skip_bind();
            return None;
        };
        let bytes_of_slot = |slot: u8, entry: u32| -> Option<(u64, u64)> {
            let ti = roots.table_at(slot)?;
            // SAFETY: `tables[1]` was just brought up to date for this dispatch.
            let record = unsafe { self.record_at(1, ti, entry) };
            // SAFETY: a live view record bound by the engine for this dispatch.
            (record != 0).then(|| unsafe { self.r.views.bytes_shown(record) }).flatten()
        };
        let (Some((out_args, _)), Some((out_counts, _)), Some((jobs_addr, jobs_len)), Some((rec_addr, rec_len))) = (
            bytes_of_slot(sun_prop_cull::OUT_ARGS.0, sun_prop_cull::OUT_ARGS.1),
            bytes_of_slot(sun_prop_cull::OUT_COUNTS.0, sun_prop_cull::OUT_COUNTS.1),
            bytes_of_slot(sun_prop_cull::JOBS.0, sun_prop_cull::JOBS.1),
            bytes_of_slot(sun_prop_cull::RECORDS.0, sun_prop_cull::RECORDS.1),
        ) else {
            sun_prop_cull::skip_bind();
            return None;
        };
        if [out_args, out_counts] != kept.outputs || jobs_len < 4 * u64::from(groups[0]) || rec_len < 64 {
            sun_prop_cull::skip_bind();
            return None;
        }
        if let Err(why) = sun_prop_cull::validate_nocull_jobs(jobs_addr, rec_addr, rec_len, groups[0], kept.sun) {
            sun_prop_cull::skip_reason(why);
            return None;
        }
        // Always supply `b1.5` and `r0.16` from the preceding sun `CS_Prop_BatchCull`: `CS_Prop_BatchNoCull` does not declare
        // either binding, so any non-null entry left in those slots (e.g. by `CS_Tree_BatchCull_ImposterOnly`) may be unrelated.
        let ov = sun_prop_cull::Override {
            cbv: Some((i_cbv, kept.cbv.0, kept.cbv.1)),
            raw: Some((i_raw, kept.raw.0, kept.raw.1)),
        };
        self.sun_cull_override = ov.any().then_some(ov);
        Some(kept.made)
    }

    /// Captures a ready sun-cascade `CS_Prop_BatchCull` pipeline and its extra inputs (`b1.5`, `r0.16`) after it was bound and dispatched.
    ///
    /// # Safety
    /// Behind [`Self::arguments`] for `CS_Prop_BatchCull` in [`Self::dispatch`].
    unsafe fn capture_sun_prop_cull(&mut self, pipe: Pipe, made: &Arc<Made>, indirect: Option<u64>) {
        self.sun_prop_cull = None;
        if indirect.is_some() || !sun_prop_cull::cull_plan_valid(&made.plan) {
            return;
        }
        // SAFETY: the caller's; tables for this dispatch are already up to date.
        let Some(roots) = (unsafe { pipe.roots(self.ctx) }) else { return };
        let (Some(i_cbv), Some(i_raw)) = (roots.table_at(sun_prop_cull::CBV.0), roots.table_at(sun_prop_cull::RAW.0)) else { return };
        // SAFETY: `stage` just resolved `b1.5` and `r0.16` for this dispatch, so `beside` / `tables[1]` already hold them.
        let (cbv_rec, cbv_va, raw_rec, raw_va) = unsafe {
            let cbv_rec = self.cell(1, i_cbv, sun_prop_cull::CBV.1).record;
            let cbv_va = match self.bytes_of(1, i_cbv, sun_prop_cull::CBV.1) {
                va if va != 0 && va.is_multiple_of(256) => va,
                _ => self.beside(1, i_cbv, sun_prop_cull::CBV.1).map_or(0, |(va, _)| va),
            };
            let raw_rec = self.cell(1, i_raw, sun_prop_cull::RAW.1).record;
            let raw_va = self.bytes_of(1, i_raw, sun_prop_cull::RAW.1);
            (cbv_rec, cbv_va, raw_rec, raw_va)
        };
        if cbv_rec == 0 || cbv_va == 0 || !cbv_va.is_multiple_of(256) || raw_rec == 0 || raw_va == 0 {
            return;
        }
        // SAFETY: as above.
        let (Some((out_args, _)), Some((out_counts, _)), Some((jobs_addr, jobs_len)), Some((rec_addr, rec_len))) = (unsafe {
            (
                self.bytes_said(pipe, sun_prop_cull::OUT_ARGS.0, sun_prop_cull::OUT_ARGS.1),
                self.bytes_said(pipe, sun_prop_cull::OUT_COUNTS.0, sun_prop_cull::OUT_COUNTS.1),
                self.bytes_said(pipe, sun_prop_cull::JOBS.0, sun_prop_cull::JOBS.1),
                self.bytes_said(pipe, sun_prop_cull::RECORDS.0, sun_prop_cull::RECORDS.1),
            )
        }) else {
            return;
        };
        if jobs_len < 4 || rec_len < 1024 {
            return;
        }
        let Some(sun) = sun_prop_cull::inspect_cull_view(jobs_addr, rec_addr, rec_len) else { return };
        self.sun_prop_cull = Some(sun_prop_cull::SunPropCull {
            made: Arc::clone(made),
            sun,
            outputs: [out_args, out_counts],
            cbv: (cbv_rec, cbv_va),
            raw: (raw_rec, raw_va),
        });
    }

    /// Brackets a single-queue `CS_Grass_BatchCull` dispatch with `grass_depth_set` when `XIAOHU_NATIVE_GRASS_DEPTH=1` is active.
    ///
    /// # Safety
    /// Open graphics-queue command list behind [`Self::arguments`] and barriers in [`Self::dispatch`].
    unsafe fn grass_depth_before(
        &mut self,
        list: &ID3D12GraphicsCommandList7,
        pipe: Pipe,
        made: &Made,
        groups: [u32; 3],
        indirect: Option<u64>,
    ) -> Option<super::grass_depth::Bracket> {
        use super::grass_depth::{self, JOBS, RECORDS, RECORDS_UAV, State};
        match grass_depth::state() {
            State::Off => {
                self.grass_sibling = None;
                return None;
            }
            State::Held => {
                self.grass_sibling = None;
                grass_depth::note_held(if indirect.is_none() { groups[0] } else { 0 });
                return None;
            }
            State::Active => {}
        }
        if pipe != Pipe::Compute {
            grass_depth::skip_async();
            return None;
        }
        if indirect.is_some() || groups[0] == 0 || groups[1] != 1 || groups[2] != 1 || self.no_room {
            grass_depth::skip_bind();
            return None;
        }
        if !grass_depth::binds(&made.plan) {
            grass_depth::skip_plan();
            return None;
        }
        // SAFETY: the caller's; compute tables were just brought up to date by `arguments`.
        let (Some((_, jobs_len)), Some(jobs_va), Some((rec_addr, rec_len)), Some(rec_va), Some((uav_addr, uav_len)), Some(uav_va)) = (unsafe {
            (
                self.bytes_said(pipe, JOBS.0, JOBS.1),
                self.card_address_said(pipe, JOBS.0, JOBS.1),
                self.bytes_said(pipe, RECORDS.0, RECORDS.1),
                self.card_address_said(pipe, RECORDS.0, RECORDS.1),
                self.bytes_said(pipe, RECORDS_UAV.0, RECORDS_UAV.1),
                self.card_address_said(pipe, RECORDS_UAV.0, RECORDS_UAV.1),
            )
        }) else {
            grass_depth::skip_bind();
            return None;
        };
        if self.no_room
            || jobs_len < 4
            || (jobs_va & 3) != 0
            || rec_addr != uav_addr
            || rec_va != uav_va
            || (uav_va & 3) != 0
            || rec_len < 932
            || uav_len < 932
        {
            grass_depth::skip_bind();
            return None;
        }
        let r = self.shared();
        if !grass_depth::ready(&r.device) {
            return None;
        }
        let records_len = rec_len.min(uav_len).min(u64::from(u32::MAX)) as u32;
        let sib_va = self.grass_sibling.filter(|s| s.records_addr == rec_addr).map(|s| s.jobs_va);
        let fallback = grass_depth::fallback_pyramid(r.space.frames(), groups[0], self.went, |place| r.views.tex_id(place));
        self.timed(1 << 61 | 0x67a5, || "our own: grass depth".to_owned());
        // SAFETY: open graphics-queue command list; validated live 4-byte-aligned buffer GPU VAs.
        let bracket = unsafe {
            grass_depth::begin_bracket(&r.device, list, jobs_va, sib_va, uav_va, records_len, fallback, groups[0])?
        };
        self.forget_state(1);
        Some(bracket)
    }

    /// Emits `grass_depth_restore` right after a bracketed `CS_Grass_BatchCull` dispatch and clears cached compute root state.
    ///
    /// # Safety
    /// Open command list right after the matching [`Self::grass_depth_before`].
    unsafe fn grass_depth_after(&mut self, list: &ID3D12GraphicsCommandList7, bracket: super::grass_depth::Bracket) {
        self.timed(1 << 61 | 0x67a5, || "our own: grass depth".to_owned());
        // SAFETY: the caller's; buffers match `grass_depth_before`.
        unsafe { super::grass_depth::end_bracket(list, bracket) };
        self.forget_state(1);
    }

    /// Captures a same-list `CS_Tree_BatchCull` or `CS_Prop_BatchCull` jobs buffer VA so `grass_depth` can copy its pyramid slot if needed.
    ///
    /// # Safety
    /// Behind [`Self::arguments`] in [`Self::dispatch`].
    unsafe fn capture_grass_sibling(&mut self, pipe: Pipe, groups: [u32; 3], indirect: Option<u64>) {
        use super::grass_depth::{JOBS, MIN_MAIN_GROUPS, RECORDS, Sibling};
        if pipe != Pipe::Compute || indirect.is_some() || groups[0] == 0 || groups[1] != 1 || groups[2] != 1 {
            return;
        }
        // SAFETY: the caller's; compute tables for this dispatch are already up to date.
        let (Some((_, jobs_len)), Some(jobs_va), Some((rec_addr, _))) = (unsafe {
            (
                self.bytes_said(pipe, JOBS.0, JOBS.1),
                self.card_address_said(pipe, JOBS.0, JOBS.1),
                self.bytes_said(pipe, RECORDS.0, RECORDS.1),
            )
        }) else {
            return;
        };
        if jobs_len < 4 || (jobs_va & 3) != 0 {
            return;
        }
        if let Some(prev) = self.grass_sibling
            && prev.records_addr == rec_addr
            && prev.groups_x >= MIN_MAIN_GROUPS
            && groups[0] < MIN_MAIN_GROUPS
        {
            return;
        }
        self.grass_sibling = Some(Sibling { jobs_va, records_addr: rec_addr, groups_x: groups[0] });
    }

    /// Captures the persistent depth-pyramid SRV slot (`t0.3`) of `CS_BatchCullBatchCSMeshlets` for the optional `GRASS_DEPTH_PYRAMID` fallback.
    ///
    /// # Safety
    /// Behind [`Self::arguments`] in [`Self::dispatch`].
    unsafe fn capture_grass_pyramid(&self, pipe: Pipe) {
        if pipe == Pipe::Graphics {
            return;
        }
        // SAFETY: the caller's; compute tables for this dispatch are already up to date.
        let Some(roots) = (unsafe { pipe.roots(self.ctx) }) else { return };
        let Some(ti) = roots.table_at(super::grass_depth::PYRAMID_SRV.0) else { return };
        let t = &self.tables[1][ti];
        let slot = if t.run != NONE {
            let place = t.run + super::grass_depth::PYRAMID_SRV.1;
            if place < TITLE { self.r.views.of(place) } else { NULL }
        } else {
            t.cells.get(super::grass_depth::PYRAMID_SRV.1 as usize).map_or(NULL, |c| if c.known { c.slot } else { NULL })
        };
        if slot < TITLE
            && let Some(tex_id) = self.r.views.tex_id(slot)
        {
            super::grass_depth::note_pyramid(slot, tex_id, self.went);
        }
    }

    /// What the card is at when it comes to this draw. (Behind the barriers in front of it, and only for one that is really recorded: a mark before them would
    /// say that the card had begun it while it still waits for the one before.)
    fn crumb_draw(&mut self) {
        if crash::draws(&(self.number, self.targets_of)) {
            let names = self.program.as_ref().map(|(_, p)| p.names()).unwrap_or_default();
            self.crumb(|| format!("draw {names}"));
        }
    }

    /// The work of a draw begins: into these targets, and by these programs if that is asked for.
    fn mark_draw(&mut self) {
        let clock = clock::running();
        if clock.is_some() {
            self.written();
        }
        if let Some(clock) = clock
            && let Some(open) = &mut self.open
        {
            let mut kind = DefaultHasher::new();
            if clock::by_pass() {
                let phase = crate::engine::order::phase();
                let shape = TargetShape::of(&self.bound);
                let title = self.program.as_ref().map_or("", |(_, p)| p.title);
                let sub = super::purpose::draw_pass(title, phase, shape.colors == 0 && shape.depth != 0);
                (0u8, phase, shape, sub).hash(&mut kind);
                clock.mark(open, kind.finish() | 1 << 63, || {
                    let phase = phase.map_or_else(|| "no phase".to_owned(), crate::engine::order::phase_name);
                    format!("pass [{phase} | {} | {sub}]", shape.says())
                });
            } else {
                let by_program = clock::by_program();
                let (bound, program) = (&self.bound, &self.program);
                // (Into the same targets go things and what is seen through, and all that comes behind the picture. The name is that of the first of its kind.)
                let purpose = program.as_ref().map(|(_, p)| p.purpose);
                (self.targets_of, purpose, by_program.then_some(self.object)).hash(&mut kind);
                clock.mark(open, kind.finish() | 1 << 63, || {
                    let to: Vec<String> = bound.iter().map(|b| b.says()).collect();
                    let names = program.as_ref().filter(|_| by_program).map(|(_, p)| p.names() + " ").unwrap_or_default();
                    let title = program.as_ref().map_or("", |(_, p)| p.title);
                    format!("draws {names}{title}{}to [{}]", if title.is_empty() { "" } else { " " }, to.join(" "))
                });
            }
        }
    }

    unsafe fn indirect(&mut self, list: &ID3D12GraphicsCommandList7, kind: usize, address: u64) -> bool {
        let r = self.shared();
        let address = r.space.title_address(address);
        self.reach("arguments of the card's", address, 20);
        let Some((buffer, at)) = r.space.place(address) else {
            r.why("arguments of the card's outside the space");
            return false;
        };
        if crash::on()
            && let Some(open) = &mut self.open
        {
            // SAFETY: the list being recorded and a live buffer.
            unsafe { crash::sized(open, kind, &buffer, at) };
        }
        let (count, count_at) = match indirect_count_offset(
            kind,
            at,
            || super::empty_draw::count_for(kind, self.hashes()[1], self.program.as_ref().map_or("", |(_, p)| p.title)),
            || EMPTY_MESH.on(),
            || EMPTY_DISPATCH.on() && dispatch_counts_here(),
        ) {
            Some(count_at) => (Some(buffer), count_at),
            None => (None, 0),
        };
        let cost = super::call_cost::begins();
        // SAFETY: a live buffer, a signature of ours; the caller's list. The count, where there is one, is the first word of the numbers themselves.
        unsafe { list.ExecuteIndirect(&r.signatures[kind], 1, buffer, at, count, count_at) };
        super::call_cost::ends(if kind == 2 { super::call_cost::Call::DispatchCounted } else { super::call_cost::Call::DrawCounted }, cost);
        self.tally.indirect += 1;
        true
    }

    /// Sees to it that memory stands behind bytes named by an address alone, and that it is known they are needed.
    fn reach(&self, who: &'static str, address: u64, len: u64) {
        // (Vertices that rest come back before anything names them: `rests`.)
        if self.r.space.rests.reached(address, len) {
            super::buffers::wakes(&self.r.space, address, len);
        }
        if address != 0 && !self.r.space.known(address, len) {
            if let Err(why) = self.r.space.show(address, len, Wants::Always(who)) {
                self.r.why_of(&format!("an address without memory: {}", why.split(" at ").next().unwrap_or(&why)), || why.clone());
            }
        }
    }

    /// The program of an API object.
    /// Writes a call down, if the frame is ([`listing`]): just behind the call.
    ///
    /// # Safety
    /// As [`Self::draw`].
    unsafe fn write_down(&mut self, pipe: Pipe, call: &str, from: Option<(usize, u64)>, made: Option<(&Made, u32)>, counted: Option<u32>) {
        if !listing::on() {
            return;
        }
        // (A part that rests has just made its copy, in a list by itself, and none is open: this line goes into the next one. Nobody but a test's scene has a
        // frame written down, so in play no list begins here.)
        // SAFETY: the caller's.
        if !unsafe { self.begin() } {
            return;
        }
        let r = self.shared();
        let list = self.list();
        let mut what = format!(
            "{} {:x} {} {call}",
            match pipe {
                Pipe::Graphics => "G",
                Pipe::Compute => "C",
                Pipe::Async => "A",
            },
            self.ctx,
            self.program.as_ref().map_or_else(|| "?".to_owned(), |(_, p)| p.names()),
        );
        if pipe == Pipe::Graphics {
            let to: Vec<String> = self.bound.iter().map(|b| b.says()).collect();
            what.push_str(&format!(" TO [{}]", to.join(" ")));
        }
        // SAFETY: the caller's.
        unsafe {
            if let (Some((made, quad)), Some(roots)) = (made, pipe.roots(self.ctx)) {
                if pipe == Pipe::Graphics && quad != 0xf {
                    what.push_str(&format!(" QUAD {quad:x}"));
                }
                let n = usize::from(pipe != Pipe::Graphics);
                let (_, _, shader, unordered) = pipe.values();
                let plan = made.plan.clone();
                let looked = self.program.as_ref().is_some_and(|(_, p)| listing::wanted(&p.names()));
                let mut bytes = String::new();
                if looked {
                    for stage in &plan.stages {
                        let views = [("t", &stage.srvs), ("u", &stage.uavs)];
                        let views = views.iter().flat_map(|(l, runs)| runs.iter().flat_map(|run| &run.views).map(move |(_, v)| (*l, v.slot, v.entry)));
                        let plain = stage.cbvs.iter().map(|v| ("b", v.slot, v.entry)).chain(stage.raw_srvs.iter().map(|v| ("r", v.slot, v.entry)));
                        for (letter, slot, entry) in plain.chain(views) {
                            let Some(i) = roots.table_at(slot) else { continue };
                            let record = self.cell(n, i, entry).record;
                            if let Some((address, len)) = r.views.bytes_shown(record) {
                                bytes.push_str(&format!("{letter}{slot}.{entry} at {address:#x}, {len:#x} bytes\n"));
                                bytes.push_str(&r.bytes_at(address, len));
                            }
                        }
                        for (letter, all, (first, count), values) in [("T", &stage.root_srvs, roots.shader, shader), ("U", &stage.root_uavs, roots.unordered, unordered)] {
                            for v in all {
                                let i = v.slot.wrapping_sub(first);
                                let address = if i < count { r.space.title_address(ctx!(self, values + 8 * usize::from(i))) } else { 0 };
                                bytes.push_str(&format!("{letter}{} at {address:#x}\n", v.slot));
                                bytes.push_str(&r.bytes_at(address, LOOKED));
                            }
                        }
                    }
                }
                for stage in &plan.stages {
                    for v in &stage.cbvs {
                        what.push_str(&format!(" b{}.{}={}", v.slot, v.entry, self.of_entry(n, &roots, v.slot, v.entry)));
                    }
                    for v in &stage.raw_srvs {
                        what.push_str(&format!(" r{}.{}={}", v.slot, v.entry, self.of_entry(n, &roots, v.slot, v.entry)));
                    }
                    for (letter, runs) in [("t", &stage.srvs), ("u", &stage.uavs)] {
                        for (_, v) in runs.iter().flat_map(|run| &run.views) {
                            what.push_str(&format!(" {letter}{}.{}={}", v.slot, v.entry, self.of_entry(n, &roots, v.slot, v.entry)));
                        }
                    }
                    for (letter, all, (first, count), values) in [("T", &stage.root_srvs, roots.shader, shader), ("U", &stage.root_uavs, roots.unordered, unordered)] {
                        for v in all {
                            let i = v.slot.wrapping_sub(first);
                            let address = if i < count { r.space.title_address(ctx!(self, values + 8 * usize::from(i))) } else { 0 };
                            what.push_str(&format!(" {letter}{}={address:#x}", v.slot));
                        }
                    }
                    for s in &stage.structures {
                        let at = roots.table_at(s.slot).and_then(|i| self.structure_named(n, i, s.entry)).unwrap_or(0);
                        what.push_str(&format!(" S{}.{}={at:#x}", s.slot, s.entry));
                    }
                }
                // (What a program takes by its number alone, which hand-written ones do: whether it reads or writes there only it knows.)
                for &(slot, entry) in &plan.slot_entries {
                    what.push_str(&format!(" n{slot}.{entry}={}", self.of_entry(n, &roots, slot, entry)));
                }
                if looked {
                    let from: Vec<String> = super::hooks::base().map(engine::callers).unwrap_or_default().iter().map(|at| format!("+{at:x}")).collect();
                    listing::look(&format!("{}.{} {what}\ncalled from {}", self.number, self.calls, from.join(" < ")), &bytes);
                    // Its buffers whole, as they are behind it.
                    let names: String = self.program.as_ref().map(|(_, p)| p.names()).unwrap_or_default().split_whitespace().collect::<Vec<_>>().join("+");
                    for stage in &plan.stages {
                        for (letter, runs) in [("t", &stage.srvs), ("u", &stage.uavs)] {
                            for (_, v) in runs.iter().flat_map(|run| &run.views) {
                                let Some(i) = roots.table_at(v.slot) else { continue };
                                let record = self.cell(n, i, v.entry).record;
                                if let Some((address, len)) = r.views.bytes_shown(record)
                                    && let Some((buffer, at)) = r.space.place(address)
                                {
                                    listing::keep(&list, &r.device, format!("-{names}-{letter}{}.{}.buf", v.slot, v.entry), buffer, at, len);
                                }
                            }
                        }
                    }
                }
            }
            let place = from.and_then(|(kind, address)| r.space.place(r.space.title_address(address)).map(|(b, at)| (kind, b, at)));
            listing::say(self.number, self.calls, what, &list, place, counted);
        }
        self.calls += 1;
    }

    /// Writes down what is neither a draw nor a dispatch.
    fn note(&mut self, what: impl FnOnce() -> String) {
        if listing::on() {
            let list = self.list();
            // SAFETY: the list that is open.
            unsafe { listing::say(self.number, self.calls, format!("- {:x} {}", self.ctx, what()), &list, None, None) };
            self.calls += 1;
        }
    }

    /// Has it logged when the call just recorded writes a texture somebody watches ([`listing::watches`]), or names one by its number alone.
    ///
    /// # Safety
    /// As [`Self::draw`].
    unsafe fn tell_of_writes(&mut self, pipe: Pipe, made: &Made, call: &str) {
        let mut all: Vec<(u32, String)> = Vec::new();
        if pipe == Pipe::Graphics {
            all.extend(self.bound.iter().map(|b| (b.tex.id, "drawn into".to_owned())));
        }
        // SAFETY: the caller's.
        unsafe {
            let Some(roots) = pipe.roots(self.ctx) else { return };
            let n = usize::from(pipe != Pipe::Graphics);
            let plan = made.plan.clone();
            let views = plan.stages.iter().flat_map(|s| &s.uavs).flat_map(|run| &run.views).map(|(_, v)| (v.slot, v.entry, "u"));
            for (slot, entry, how) in views.chain(plan.slot_entries.iter().map(|&(slot, entry)| (slot, entry, "n"))) {
                let says = self.of_entry(n, &roots, slot, entry);
                let number = says.strip_prefix("tex").and_then(|t| t.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok());
                all.extend(number.map(|id| (id, format!("{how}{slot}.{entry}"))));
            }
        }
        let names = || self.program.as_ref().map_or_else(|| "?".to_owned(), |(_, p)| p.names());
        for (id, how) in all.iter().filter(|(id, _)| listing::watched(*id)) {
            tracing::info!("PC renderer: watched: tex{id} {how} in frame {} by {} {call} (list {})", self.r.space.frames(), names(), self.number);
        }
    }

    /// What an entry of a table shows, for people.
    unsafe fn of_entry(&mut self, n: usize, roots: &Roots, slot: u8, entry: u32) -> String {
        let Some(i) = roots.table_at(slot) else { return "no table".into() };
        // SAFETY: the caller's: the record is the engine's, bound now.
        unsafe {
            let c = self.cell(n, i, entry);
            let mut says = self.r.of_record(c.record);
            // (What our slot really shows, where that is not what the record says.)
            if let Some(shown) = self.r.views.shown(c.slot)
                && !says.starts_with(&shown)
            {
                says.push_str(&format!("~{shown}"));
            }
            says
        }
    }

    /// The program of an object of the engine's API. The recorder holds it until the next one is asked for or the segment ends; nobody keeps what
    /// this gives longer than that (another count of it would be another line the threads fight over, see [`Self::shared`]).
    fn program_of<'a>(&mut self, object: usize) -> Option<&'a Program> {
        // SAFETY: as said: `self.program` holds it meanwhile.
        let of = |p: &Arc<Program>| unsafe { &*Arc::as_ptr(p) };
        if object == 0 {
            self.r.counts.not_made.fetch_add(1, Relaxed);
            return None;
        }
        if let Some((o, p)) = &self.program
            && *o == object
        {
            return Some(of(p));
        }
        if self.book.is_some() {
            return self.program_in_book(object);
        }
        // (The one at hand and the one in use change places. To count them would be to write to a line of the processor's cache that all threads that record
        // want, twice for each draw with another program.)
        let known = self.program_cache[program_place(object)].take_if(|(o, _)| *o == object);
        gap::did(Did::Programs, u64::from(known.is_some()), 1);
        match known.or_else(|| Some((object, self.r.programs.of(object)?))) {
            Some(next) => {
                if let Some(last) = self.program.replace(next) {
                    let place = program_place(last.0);
                    self.program_cache[place] = Some(last);
                }
                Some(of(&self.program.as_ref()?.1))
            }
            None => {
                self.r.why("a pipeline object nobody described");
                None
            }
        }
    }

    /// The same out of the recorder's own [`book`], for another object than the one in use.
    fn program_in_book<'a>(&mut self, object: usize) -> Option<&'a Program> {
        let r = self.shared();
        let book = self.book.as_mut()?;
        if !book.stands(book::described()) {
            // (Nor does this one count any more: its object may be another's by now.)
            self.program = None;
        }
        let known = book.take(object);
        gap::did(Did::Programs, u64::from(known.is_some()), 1);
        let Some(next) = known.or_else(|| r.programs.of(object)) else {
            r.why("a pipeline object nobody described");
            return None;
        };
        book.comes(object, |lines| next.lies(lines));
        if let Some((last, program)) = self.program.replace((object, next)) {
            book.put(last, program);
        }
        // SAFETY: as in [`Self::program_of`]: `self.program` holds it meanwhile.
        self.program.as_ref().map(|(_, p)| unsafe { &*Arc::as_ptr(p) })
    }

    /// The pipeline of the next draw, and its quad mask. (For how long: see [`Self::program_of`].)
    unsafe fn graphics_program<'a>(&mut self, bits: u64, work: Work) -> Option<(&'a Made, u32)> {
        // SAFETY: the caller's.
        unsafe {
            let r = self.shared();
            let pso = if PIPELINE_KEYS.on() {
                let named = get::<usize>(self.ctx + at::PIPELINE);
                if named != 0 {
                    self.object = named;
                    self.resolve_graphics_pso(named)?
                } else if bits & engine::PIPELINE == 0 && self.object != 0 {
                    self.resolve_graphics_pso(self.object)?
                } else {
                    let key = Engine::graphics_pipeline_key(self.ctx);
                    let cache = self.pipeline_keys.get_or_insert_with(KeyBook::new);
                    cache.stands(book::described());
                    if let Some((object, pso)) = cache.get(&key.0) {
                        self.tally.pipeline_key_hits += 1;
                        self.object = object;
                        pso
                    } else {
                        self.tally.pipeline_key_misses += 1;
                        let object = (r.engine.pipeline)(key.as_ptr(), 1);
                        self.object = object;
                        let pso = self.resolve_graphics_pso(object)?;
                        if pso != 0 && get::<i8>(object + 0x1d) < 0 {
                            let cache = self.pipeline_keys.get_or_insert_with(KeyBook::new);
                            cache.stands(book::described());
                            cache.put(key.0, object, pso);
                        }
                        pso
                    }
                }
            } else {
                let object = r.engine.graphics_pipeline(self.ctx, bits, self.object);
                self.object = object;
                self.resolve_graphics_pso(object)?
            };
            let p = self.program_of(pso)?;
            let quad = engine::quad_pixels(ctx!(self, at::QUAD_MASK), p.samples, p.sample_mask);
            if quad == Some(0) {
                r.counts.masked.fetch_add(1, Relaxed);
                return None;
            }
            let draw = |plan: &Plan| {
                let phase = crate::engine::order::phase();
                Some(defer::Draw {
                    phase,
                    may_fill_the_screen: work.may_fill_the_screen(),
                    depth: ctx!(self, at::DEPTH, usize) != 0,
                    is_counted: !self.asking.is_empty(),
                    writes_by_place: defer::is_drawn_anew(phase) && self.writes_by_place(plan),
                })
            };
            let made = r.programs.ready_for(p, quad.is_some(), draw)?;
            Some((made, quad.unwrap_or(0xf)))
        }
    }

    /// Waits if needed for the engine's pipeline record `object` to finish and returns its API object address.
    ///
    /// # Safety
    /// `object` is 0 or a live graphics pipeline record of the engine's, on the thread that records `self.ctx`.
    #[inline]
    unsafe fn resolve_graphics_pso(&mut self, object: usize) -> Option<usize> {
        // SAFETY: the caller's.
        unsafe {
            let r = self.shared();
            if object == 0 {
                self.program_of(0)?;
            }
            if ctx!(self, at::PIPELINE_WAIT, u8) == 1 {
                // The engine waits here for its own thread that makes the object.
                while get::<i8>(object + 0x1d) >= 0 && ctx!(self, at::PIPELINE_WAIT, u8) != 0 {
                    std::thread::yield_now();
                }
            }
            if get::<usize>(object + 0x38) == 0 {
                // Another thread is just making it, or the engine had it put on its list elsewhere.
                r.counts.met.fetch_add(1, Relaxed);
                soon(LONGEST_FOR_ANOTHER, || get::<i8>(object + 0x1d) < 0);
            }
            Some(get::<usize>(object + 0x38))
        }
    }

    /// Whether a view for writing is bound where the programs of a draw take one by its place in the heap.
    ///
    /// # Safety
    /// As [`Self::draw`], with what changed of the tables noted.
    unsafe fn writes_by_place(&mut self, plan: &Plan) -> bool {
        if plan.slot_entries.is_empty() {
            return false;
        }
        // SAFETY: the caller's: the engine's layout, tables and records, bound now.
        unsafe {
            let Some(roots) = Pipe::Graphics.roots(self.ctx) else { return true };
            // (They are those of the draw before until somebody brings them up to date, and then stay so for [`Self::arguments`].)
            (0..4).for_each(|i| self.table(Pipe::Graphics, 0, i, &roots));
            let first = get::<u64>(self.r.engine.views);
            plan.slot_entries.iter().any(|&(slot, entry)| {
                let Some(t) = roots.table_at(slot).map(|i| &self.tables[0][i]) else { return false };
                let record = match t.run {
                    NONE => t.cells.get(entry as usize).map_or(0, |cell| cell.record),
                    run if run + entry < TITLE => first + 32 * u64::from(run + entry),
                    _ => 0,
                };
                record != 0 && matches!(self.r.views.read(record), Some(Says::Unordered { .. } | Says::Placed { unordered: true, .. }))
            })
        }
    }

    /// Binds the context's targets, in their layouts.
    pub(crate) unsafe fn bind_targets(&mut self, list: &ID3D12GraphicsCommandList7) -> Result<(), String> {
        let r = self.shared();
        let count = ctx!(self, at::TARGET_COUNT, u32).min(8);
        if self.v2
            && self.tracker.targets_settled()
            && let Some((bound, colours)) = &self.targets_of
            && *colours <= count
            && bound[8] == ctx!(self, at::DEPTH, usize)
            && (*colours == count || ctx!(self, at::TARGETS + 8 * *colours as usize, usize) == 0)
            && bound[..*colours as usize].iter().enumerate().all(|(i, &view)| view == ctx!(self, at::TARGETS + 8 * i, usize))
        {
            gap::did(Did::Targets, 1, 1);
            return Ok(());
        }
        gap::did(Did::Targets, 0, 1);
        let mut views = [0usize; 9];
        let mut colours = 0;
        for (i, v) in views.iter_mut().enumerate().take(count as usize) {
            *v = ctx!(self, at::TARGETS + 8 * i);
            if *v == 0 {
                break;
            }
            colours += 1;
        }
        views[8] = ctx!(self, at::DEPTH);
        if self.targets_of != Some((views, colours)) {
            self.targets_of = None;
            if self.targets.goes_round() {
                self.written();
            }
            self.targets.room();
            self.bound.clear();
            let mut handles = [D3D12_CPU_DESCRIPTOR_HANDLE::default(); 8];
            let mut formats = [0; 8];
            for (i, h) in handles.iter_mut().enumerate().take(colours as usize) {
                // SAFETY: a target view the engine has bound.
                let (tex, t) = unsafe { self.targets.get(&r.textures, views[i], false) }?;
                *h = t.at;
                formats[i] = t.format();
                if colours == 1 {
                    super::laid::drawn_into(&tex.title);
                }
                self.bound.extend(t.with(&tex));
            }
            let depth = match views[8] {
                0 => None,
                v => {
                    // SAFETY: as above.
                    let (tex, t) = unsafe { self.targets.get(&r.textures, v, true) }?;
                    self.bound.extend(t.with(&tex));
                    Some(t.at)
                }
            };
            if r.textures.has_widen_copies() || r.textures.has_widen_rebinds() {
                self.flush_widened(list);
            }
            // SAFETY: descriptors of our own heaps, read during the call.
            unsafe {
                list.OMSetRenderTargets(colours, (colours != 0).then_some(handles.as_ptr()), false, depth.as_ref().map(std::ptr::from_ref));
            }
            self.targets_of = Some((views, colours));
            if rr::makes() {
                rr::targets(&formats[..colours as usize], &self.bound, r.space.frames());
            }
            if super::reactive_mask::enabled() {
                super::reactive_mask::targets(&formats[..colours as usize], &self.bound, r.space.frames());
            }
        }
        self.tracker.bind(&self.bound);
        Ok(())
    }

    /// Copies live texels from any texture widened by [`Textures::widen`] into its full-cast replacement,
    /// hands over tracked segment layouts, and re-binds all persistent descriptor slots before GPU use.
    pub(super) fn flush_widened(&mut self, list: &ID3D12GraphicsCommandList7) -> bool {
        let r = self.shared();
        let had_rebinds = r.textures.has_widen_rebinds();
        if had_rebinds {
            r.views.flush_widened();
        }
        if !r.textures.has_widen_copies() {
            return had_rebinds;
        }
        let pairs = r.textures.take_widen_copies();
        if pairs.is_empty() {
            return had_rebinds;
        }
        for (old, new) in pairs {
            if self.bound.iter().any(|b| b.tex.id == old.id) {
                self.targets_of = None;
                self.bound.retain(|b| b.tex.id != old.id);
            }
            let whole = Range::whole(&old);
            self.tracker.visit(&old, whole);
            self.tracker.emit(list);
            for (to, from) in new.memory().into_iter().zip(old.memory()) {
                // SAFETY: `new` matches `old` in format/dimensions/mips/samples/flags (differing only in `pCastableFormats`),
                // and both are at `Layout::Home` (`COMMON`) after `tracker.emit(list)`.
                unsafe { list.CopyResource(to, from) };
            }
            self.tracker.after_visit_home(&old, whole);
            self.tracker.hand_over_widened(&old, &new);
            self.tracker.memory();
            self.worked = true;
        }
        true
    }

    /// The viewport, scissor, factors, vertex and index buffers and the topology of a draw; the draw as the card has to make it.
    unsafe fn fixed_state(&mut self, list: &ID3D12GraphicsCommandList7, made: &Made, work: Work) -> Option<Work> {
        let r = self.shared();
        // SAFETY: the caller's; plain settings on a list of ours, with values on our stack.
        unsafe {
            let viewport: [u32; 6] = ctx!(self, at::VIEWPORT);
            if self.fixed.viewport != Some(viewport) {
                self.fixed.viewport = Some(viewport);
                let [x, y, w, h, from, to] = viewport.map(f32::from_bits);
                list.RSSetViewports(&[D3D12_VIEWPORT { TopLeftX: x, TopLeftY: y, Width: w, Height: h, MinDepth: from, MaxDepth: to }]);
            }
            let raw_scissor: [i32; 4] = ctx!(self, at::SCISSOR);
            let near = if BACKDROP_NEAR.on() || post_at_speed::scissors_backdrop() { self.backdrop_near() } else { None };
            if !(draw_fast_state_on() && near.is_none() && self.fixed.raw_scissor == Some((viewport, raw_scissor)) && self.fixed.scissor.is_some()) {
                let [x, y, w, h, ..] = viewport.map(f32::from_bits);
                let mut scissor = engine::scissor(raw_scissor, [x, y, w, h]);
                if let Some(near) = near {
                    scissor = super::backdrop::within(scissor, near);
                    self.fixed.raw_scissor = None;
                } else {
                    self.fixed.raw_scissor = Some((viewport, raw_scissor));
                }
                if self.fixed.scissor != Some(scissor) {
                    self.fixed.scissor = Some(scissor);
                    let [left, top, right, bottom] = scissor;
                    list.RSSetScissorRects(&[RECT { left, top, right, bottom }]);
                }
            }
            let blend: [u32; 4] = ctx!(self, at::BLEND_FACTOR);
            if self.fixed.blend != Some(blend) {
                self.fixed.blend = Some(blend);
                list.OMSetBlendFactor(Some(&blend.map(f32::from_bits)));
            }
            let stencil: u32 = ctx!(self, at::STENCIL);
            if self.fixed.stencil != Some(stencil) {
                self.fixed.stencil = Some(stencil);
                list.OMSetStencilRef(stencil & 0xff);
            }
            let bounds = if fast_stage_on() {
                let idx = ctx!(self, at::DEPTH_STATE, u16);
                let enabled = match self.depth_state {
                    Some((last, on)) if last == idx => on,
                    _ => {
                        let state = get::<usize>(r.engine.depth_states + 8 * usize::from(idx));
                        let on = state != 0 && get::<u32>(state + 0x44) != 0;
                        self.depth_state = Some((idx, on));
                        on
                    }
                };
                if enabled { ctx!(self, at::DEPTH_BOUNDS, [f32; 2]) } else { [0.0, 1.0] }
            } else {
                r.engine.depth_bounds(self.ctx)
            }
            .map(f32::to_bits);
            if self.fixed.bounds != Some(bounds) {
                self.fixed.bounds = Some(bounds);
                list.OMSetDepthBounds(f32::from_bits(bounds[0]), f32::from_bits(bounds[1]));
            }
            if let Work::Groups { .. } | Work::Indirect { kind: 3, .. } = work {
                return Some(work);
            }
            self.vertex_buffers(list);
            let topology: u8 = ctx!(self, at::TOPOLOGY);
            let (card, work) = match (topology, work) {
                (engine::RECTANGLES, w) => (4, rectangles(made.rectangles, w).or_else(|| why(&r, "rectangles drawn in a way we cannot"))?),
                (engine::FAN | engine::QUADS, Work::Vertices { count, instances, first }) => {
                    let (object, count) =
                        if topology == engine::FAN { (r.engine.fan_indices, (count * 3).saturating_sub(6)) } else { (r.engine.quad_indices, count * 6 / 4) };
                    self.index_buffer(list, get::<usize>(object));
                    (4, Work::Indices { count, instances, first: 0, base: first as i32 })
                }
                (engine::FAN | engine::QUADS, _) => why(&r, "fans or quads with indices of their own")?,
                (1..=5, w) => (i32::from(topology), w),
                _ => why(&r, &format!("topology {topology}"))?,
            };
            if self.fixed.topology != Some(card) {
                self.fixed.topology = Some(card);
                list.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY(card));
            }
            if matches!(work, Work::Indices { .. } | Work::Indirect { kind: 1, .. }) && !matches!(topology, engine::FAN | engine::QUADS) {
                self.index_buffer(list, ctx!(self, at::INDEX));
            }
            Some(work)
        }
    }

    unsafe fn index_buffer(&mut self, list: &ID3D12GraphicsCommandList7, object: usize) {
        // SAFETY: the caller's: an index buffer object of the engine's, or none.
        unsafe {
            let fast_stage = fast_stage_on();
            let mut raw_key = None;
            let mut set = if object == 0 {
                self.fixed.index_raw = None;
                (0, 0, false)
            } else {
                let (raw_addr, count, stride) = (get::<u64>(object + 0x38), get::<u32>(object + 8), u32::from(get::<u16>(object + 0xc)) & 0xfff);
                if draw_fast_state_on()
                    && self.fixed.index_raw == Some((raw_addr, count, stride))
                    && self.fixed.index.is_some_and(|(va, _, _)| va != 0)
                {
                    return;
                }
                raw_key = Some((raw_addr, count, stride));
                let address = self.r.space.title_address(raw_addr);
                let bytes = u64::from(count) * u64::from(stride);
                if fast_stage {
                    let va = self.r.space.va(address);
                    let candidate = (va, count * stride, stride == 4);
                    if va != 0 && self.fixed.index == Some(candidate) {
                        self.fixed.index_raw = raw_key;
                        return;
                    }
                    self.reach("indices", address, bytes);
                    (self.r.space.va(address), count * stride, stride == 4)
                } else {
                    self.reach("indices", address, bytes);
                    (self.r.space.va(address), count * stride, stride == 4)
                }
            };
            if self.fixed.index != Some(set) {
                self.fixed.index = Some(set);
                let view = D3D12_INDEX_BUFFER_VIEW {
                    BufferLocation: set.0,
                    SizeInBytes: set.1,
                    Format: if set.2 { DXGI_FORMAT_R32_UINT } else { DXGI_FORMAT_R16_UINT },
                };
                let cost = super::call_cost::begins();
                list.IASetIndexBuffer((set.0 != 0).then_some(&raw const view));
                super::call_cost::ends(super::call_cost::Call::Buffers, cost);
            }
            self.fixed.index_raw = if set.0 != 0 { raw_key } else { None };
            let _ = &mut set;
        }
    }

    unsafe fn vertex_buffers(&mut self, list: &ID3D12GraphicsCommandList7) {
        let count = ctx!(self, at::VERTEX_COUNT, u32).min(16) as usize;
        let mut raw = [(0u64, 0u32, 0u32, 0u64); 16];
        let mut n = 0;
        for i in 0..count {
            let object: usize = ctx!(self, at::VERTEX + 8 * i);
            // (Places with nothing in them are left out and the rest moves up, as the engine does it.)
            if object == 0 {
                continue;
            }
            let place: u64 = ctx!(self, at::VERTEX_PLACE + 8 * i);
            // SAFETY: the caller's: a vertex buffer object of the engine's.
            let (address, elements, stride) =
                unsafe { (get::<u64>(object + 0x38), get::<u32>(object + 8), u32::from(get::<u16>(object + 0xc)) & 0xfff) };
            raw[n] = (address, elements, stride, place);
            n += 1;
        }
        if draw_fast_state_on()
            && self.vertex_raw.len() == n
            && self.vertices.len() == n
            && self.vertex_raw == raw[..n]
            && self.vertices.iter().all(|v| v.BufferLocation != 0)
        {
            return;
        }
        let fast_stage = fast_stage_on();
        let mut views = [D3D12_VERTEX_BUFFER_VIEW::default(); 16];
        let mut reach_info = [(0u64, 0u64); 16];
        let mut all_backed = true;
        for k in 0..n {
            let (raw_addr, elements, stride, place) = raw[k];
            let (offset, step) = (place >> 32, place as u32);
            let bytes = u64::from(stride) * u64::from(elements);
            let address = self.r.space.title_address(raw_addr) + offset;
            let len = bytes.saturating_sub(offset).max(1);
            if !fast_stage {
                self.reach("vertices", address, len);
            }
            let va = self.r.space.va(address);
            all_backed &= va != 0;
            reach_info[k] = (address, len);
            views[k] = D3D12_VERTEX_BUFFER_VIEW {
                BufferLocation: va,
                SizeInBytes: bytes.saturating_sub(offset) as u32,
                StrideInBytes: step,
            };
        }
        if fast_stage && all_backed && self.vertices == views[..n] {
            self.vertex_raw.clear();
            self.vertex_raw.extend_from_slice(&raw[..n]);
            return;
        }
        if fast_stage {
            for k in 0..n {
                let (address, len) = reach_info[k];
                self.reach("vertices", address, len);
                views[k].BufferLocation = self.r.space.va(address);
            }
        }
        if self.vertices != views[..n] {
            self.vertices.clear();
            self.vertices.extend_from_slice(&views[..n]);
            // (What lies in places behind them is not read.)
            if n != 0 {
                let cost = super::call_cost::begins();
                // SAFETY: views on our stack.
                unsafe { list.IASetVertexBuffers(0, Some(&views[..n])) };
                super::call_cost::ends(super::call_cost::Call::Buffers, cost);
            }
        }
        if views[..n].iter().all(|v| v.BufferLocation != 0) {
            self.vertex_raw.clear();
            self.vertex_raw.extend_from_slice(&raw[..n]);
        } else {
            self.vertex_raw.clear();
        }
    }

    /// Sets a pipeline, its root signature and everything its plan names. `false`: it cannot run.
    unsafe fn arguments(&mut self, list: &ID3D12GraphicsCommandList7, pipe: Pipe, made: &Made, quad: u32) -> bool {
        self.depth_override = None;
        self.exposure_override = None;
        let (Some(state), Some(signature)) = (made.state(), made.signature.as_ref()) else { return false };
        let n = usize::from(pipe != Pipe::Graphics);
        // SAFETY: the caller's.
        let Some(roots) = (unsafe { pipe.roots(self.ctx) }) else {
            self.r.why("a draw or dispatch without the engine's layout");
            return false;
        };
        self.puts_together(n == 1);
        let fast_tables = fast_tables_on();
        for i in 0..4 {
            if self.v2 {
                let current = match roots.layout(i) {
                    None => {
                        let t = &self.tables[n][i];
                        t.run == NONE && t.stamp == 0
                    }
                    Some(layout) => {
                        let ready = ctx!(self, pipe.values().0 + 8 * i);
                        if fast_tables {
                            // SAFETY: the caller's; live engine layout.
                            let id = unsafe { self.layouts.id(layout) };
                            self.tables[n][i].current_id(id, ready)
                        } else {
                            self.tables[n][i].current(layout.address(), ready)
                        }
                    }
                };
                if current {
                    gap::did(Did::Tables, 1, 1);
                    continue;
                }
            }
            gap::did(Did::Tables, 0, 1);
            // SAFETY: the caller's.
            unsafe { self.table(pipe, n, i, &roots) };
        }
        if n == 1 {
            // SAFETY: the caller's; tables for this compute dispatch are up to date.
            unsafe { self.check_reflection_depth(&roots) };
            if self.hashes()[0].is_some_and(smoke_light::of) {
                // SAFETY: the same.
                unsafe { self.lights_smoke(&roots) };
            }
        }
        if n == 0 && exposure_direct::watches() && self.hashes()[2] == Some(exposure_direct::LUMA_SOURCE) {
            // SAFETY: the caller's; graphics tables for this draw are up to date.
            unsafe { self.apply_exposure_direct(&roots) };
        }
        // SAFETY: the caller's; the tables are up to date.
        if unsafe { self.asks_too_early(n, &roots, &made.plan) } {
            return false;
        }
        // SAFETY: objects that live as long as the pipelines do; a list of ours.
        unsafe {
            if self.state != state.as_raw() as usize {
                self.state = state.as_raw() as usize;
                let cost = super::call_cost::begins();
                match &self.open {
                    Some(open) if self.scribe.is_some() => made.set_first_in(list, || {
                        self.written();
                        &open.list
                    }),
                    _ => made.set(list),
                };
                super::call_cost::ends(super::call_cost::Call::Pipeline, cost);
            }
            if self.sets[n].signature != signature.as_raw() as usize {
                self.sets[n].anew(signature.as_raw() as usize);
                let cost = super::call_cost::begins();
                if n == 0 { list.SetGraphicsRootSignature(signature) } else { list.SetComputeRootSignature(signature) }
                super::call_cost::ends(super::call_cost::Call::Signature, cost);
            }
        }
        let plan = &made.plan;
        if let Some(param) = plan.system
            && !self.sets[n].system
        {
            self.sets[n].system = true;
            let value = self.r.views.card(SYSTEM).ptr;
            self.set(list, n, param, Kind::Views, value);
        }
        if let Some(param) = plan.heap_views
            && !self.sets[n].heap_views
        {
            self.sets[n].heap_views = true;
            let value = self.r.views.card(0).ptr;
            self.set(list, n, param, Kind::Views, value);
        }
        for (stage_no, stage) in plan.stages.iter().enumerate() {
            // SAFETY: the caller's.
            unsafe { self.stage(list, pipe, n, &roots, plan, stage_no as u32, stage, quad) };
        }
        self.had_room()
    }

    /// Something begins that asks [`Self::had_room`] at its end. `must`: it may not be left out ([`Blocks::take`]).
    pub(super) fn puts_together(&mut self, must: bool) {
        self.must = must;
        // (Somebody only looked something up meanwhile, and there was no room for what goes with that: no reason to leave this out.)
        if self.no_room {
            self.lets_go();
        }
    }

    /// Whether all that was put together since then lies where only this recorder writes and lists may read. If not, what it is for has to be left out, and
    /// nothing of it is used again: the next draw looks everything up anew, as at a list's beginning.
    pub(super) fn had_room(&mut self) -> bool {
        if !self.no_room {
            return true;
        }
        self.r.short.left_out[usize::from(self.must)].fetch_add(1, Relaxed);
        self.lets_go();
        false
    }

    /// Nothing that was looked up is used again. (The tables' entries neither: they name slots, and somebody may ask for one before the next draw.)
    #[cold]
    fn lets_go(&mut self) {
        self.no_room = false;
        self.sets = Default::default();
        self.beside.clear();
        self.copies.clear();
        self.same.clear();
        self.table_words.clear();
        self.ray_cache.2 = 0;
        self.depth_state = None;
        self.depth_override = None;
        self.exposure_override = None;
        if self.exposure_direct.take().is_some() {
            exposure_direct::note_missed();
        }
        self.sun_prop_cull = None;
        self.sun_cull_override = None;
        self.grass_sibling = None;
        self.opaque_chain = mirror_rest::OpaqueChain::Idle;
        self.lamp_reach = None;
        if let Some(rc) = &mut self.read_cache {
            rc.begin();
        }
        self.tables.iter_mut().flatten().for_each(Table::none);
        (self.piece.1, self.ring.1) = (PIECE, BLOCK);
    }

    #[inline]
    fn set(&mut self, list: &ID3D12GraphicsCommandList7, n: usize, param: u32, kind: Kind, value: u64) {
        let bit = 1u64 << param;
        let set = &mut self.sets[n];
        if set.valid & bit != 0 && set.values[param as usize] == value {
            return;
        }
        set.valid |= bit;
        set.values[param as usize] = value;
        let handle = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: value };
        let cost = super::call_cost::begins();
        // SAFETY: a parameter of the root signature in place, of this kind (the plan is made with it), and a value for it.
        unsafe {
            match (n, kind) {
                (0, Kind::Constants) => list.SetGraphicsRootConstantBufferView(param, value),
                (0, Kind::Shader) => list.SetGraphicsRootShaderResourceView(param, value),
                (0, Kind::Unordered) => list.SetGraphicsRootUnorderedAccessView(param, value),
                (0, Kind::Views) => list.SetGraphicsRootDescriptorTable(param, handle),
                (_, Kind::Constants) => list.SetComputeRootConstantBufferView(param, value),
                (_, Kind::Shader) => list.SetComputeRootShaderResourceView(param, value),
                (_, Kind::Unordered) => list.SetComputeRootUnorderedAccessView(param, value),
                (_, Kind::Views) => list.SetComputeRootDescriptorTable(param, handle),
            }
        }
        super::call_cost::ends(if matches!(kind, Kind::Views) { super::call_cost::Call::Table } else { super::call_cost::Call::Address }, cost);
    }

    /// Brings table `i` of a pipe up to date: a ready one of the engine's, or the entries of what is bound to the engine's slots now.
    unsafe fn table(&mut self, pipe: Pipe, n: usize, i: usize, roots: &Roots) {
        let Some(layout) = roots.layout(i) else {
            self.tables[n][i].none();
            return;
        };
        let ready: u64 = ctx!(self, pipe.values().0 + 8 * i);
        let fast_tables = fast_tables_on();
        // SAFETY: the caller's; live engine layout.
        let layout_id = if fast_tables { unsafe { self.layouts.id(layout) } } else { 0 };
        let r = self.shared();
        let t = &mut self.tables[n][i];
        if if fast_tables { t.current_id(layout_id, ready) } else { t.current(layout.address(), ready) } {
            return;
        }
        (t.dirty, t.layout, t.layout_id, t.ready) = (false, layout.address(), layout_id, ready);
        let keep_cells = keep_table_cells_on();
        let can_keep = keep_cells && ready == 0 && t.run == NONE && !t.snaps.is_empty();
        if can_keep {
            std::mem::swap(&mut t.cells, &mut t.prev_cells);
            std::mem::swap(&mut t.snaps, &mut t.prev_snaps);
        } else {
            t.prev_cells.clear();
            t.prev_snaps.clear();
        }
        t.words.clear();
        t.cells.clear();
        t.snaps.clear();
        if ready != 0 {
            // SAFETY: variables of the engine's.
            let (first, delta) = unsafe { (get::<u64>(r.engine.views), get::<u64>(r.engine.views_delta)) };
            let slot = ready.wrapping_sub(delta).wrapping_sub(first) / 32;
            if slot < u64::from(TITLE) {
                (t.run, t.stamp) = (slot as u32, 1 << 40 | slot);
                self.tally.ready += 1;
                return;
            }
            r.why("a ready table outside the engine's heap");
        }
        self.stamps += 1;
        (t.run, t.stamp) = (NONE, 2 << 40 | self.stamps);
        let (mut checked, mut kept_count) = (0u64, 0u64);
        // SAFETY: the caller's; a layout of the engine's.
        unsafe {
            let size = layout.size();
            t.cells.resize(size as usize, EMPTY);
            if ready != 0 {
                return;
            }
            if keep_cells {
                t.snaps.resize(size as usize, CellSnap::NONE);
            }
            let (counts, mut lines) = layout.lines();
            let persistent = if self.v2 || can_keep { get::<u64>(r.engine.views) } else { 0 };
            if fast_tables {
                let async_off = if pipe == Pipe::Async { 2 } else { 0 };
                for (kind, count) in counts.into_iter().enumerate() {
                    if count == 0 {
                        continue;
                    }
                    let (objects, lazy, rec_off) = match kind {
                        0 => (at::SHADER, Some((at::SHADER_LAZY, 0usize)), engine::VIEW_RECORD),
                        1 => (at::UNORDERED, None, engine::VIEW_RECORD),
                        _ => (at::CONSTANT, Some((at::CONSTANT_LAZY, 1usize)), engine::CONSTANT_RECORD),
                    };
                    let obj_base = self.ctx + objects;
                    for line in lines.by_ref().take(count) {
                        let place = obj_base + 8 * line.slot;
                        let mut object = get::<usize>(place);
                        if let Some((sizes, which)) = lazy
                            && let bytes @ 1.. = get::<u16>(self.ctx + sizes + 2 * line.slot)
                        {
                            ((self.ctx + sizes + 2 * line.slot) as *mut u16).write(0);
                            object = r.engine.resolve[which + async_off](self.ctx, line.slot, object, bytes.into());
                            (place as *mut usize).write(object);
                        }
                        let record = if object == 0 { r.engine.null(kind, line.null) } else { get::<u64>(object + rec_off) };
                        let entry = line.entry as usize;
                        if let Some(c) = t.cells.get_mut(entry) {
                            if can_keep && is_non_persistent_view_record(record, persistent) {
                                checked += 1;
                                if let Some((kept_cell, kept_snap)) = find_kept_cell(&t.prev_cells, &t.prev_snaps, entry, record, &r.space) {
                                    kept_count += 1;
                                    *c = kept_cell;
                                    if let Some(s) = t.snaps.get_mut(entry) {
                                        *s = kept_snap;
                                    }
                                    continue;
                                }
                            }
                            #[cfg(target_arch = "x86_64")]
                            if self.v2 && is_non_persistent_view_record(record, persistent) {
                                std::arch::x86_64::_mm_prefetch::<{ std::arch::x86_64::_MM_HINT_T0 }>(record as *const i8);
                            }
                            *c = Cell { record, known: false, ..EMPTY };
                            if let Some(s) = t.snaps.get_mut(entry) {
                                *s = CellSnap::NONE;
                            }
                        }
                    }
                }
            } else {
                for (kind, count) in counts.into_iter().enumerate() {
                    for line in lines.by_ref().take(count) {
                        let record = r.engine.record(self.ctx, pipe, kind, line);
                        let entry = line.entry as usize;
                        if let Some(c) = t.cells.get_mut(entry) {
                            if can_keep && is_non_persistent_view_record(record, persistent) {
                                checked += 1;
                                if let Some((kept_cell, kept_snap)) = find_kept_cell(&t.prev_cells, &t.prev_snaps, entry, record, &r.space) {
                                    kept_count += 1;
                                    *c = kept_cell;
                                    if let Some(s) = t.snaps.get_mut(entry) {
                                        *s = kept_snap;
                                    }
                                    continue;
                                }
                            }
                            #[cfg(target_arch = "x86_64")]
                            if self.v2 && is_non_persistent_view_record(record, persistent) {
                                std::arch::x86_64::_mm_prefetch::<{ std::arch::x86_64::_MM_HINT_T0 }>(record as *const i8);
                            }
                            *c = Cell { record, known: false, ..EMPTY };
                            if let Some(s) = t.snaps.get_mut(entry) {
                                *s = CellSnap::NONE;
                            }
                        }
                    }
                }
            }
        }
        self.tally.table_cells_checked += checked;
        self.tally.table_cells_kept += kept_count;
        self.tally.tables += 1;
    }

    /// The persistent place of a record of the engine's, if it has one.
    fn persistent(&self, record: u64) -> Option<u32> {
        // SAFETY: a variable of the engine's.
        let first = unsafe { get::<u64>(self.r.engine.views) };
        let place = record.wrapping_sub(first) / 32;
        (place < u64::from(TITLE)).then_some(place as u32)
    }

    /// Tracks and optionally refills an empty `t0.56` depth/stencil slot for the reflections' culler and SSR resolve.
    unsafe fn check_reflection_depth(&mut self, roots: &Roots) {
        use super::reflection_depth::{self, ENTRY, Kept, Pass, TABLE_SLOT};
        let Some(pass) = self.hashes()[0].and_then(Pass::of) else { return };
        let Some(i) = roots.table_at(TABLE_SLOT) else { return };
        let r = self.shared();
        let run = self.tables[1][i].run;
        // SAFETY: the caller's; the table for this dispatch was just brought up to date.
        let record = unsafe {
            if run != NONE {
                let place = run + ENTRY;
                if place < TITLE { get::<u64>(r.engine.views) + 32 * u64::from(place) } else { 0 }
            } else {
                self.tables[1][i].cells.get(ENTRY as usize).map_or(0, |c| c.record)
            }
        };
        if record != 0 {
            // SAFETY: a live view record from the engine's table.
            match unsafe { r.views.read(record) } {
                Some(Says::Shader { resource, .. }) if resource.object != 0 => {
                    if let Some(tex) = r.textures.get(resource.object) {
                        reflection_depth::remember(pass, Kept {
                            record,
                            tex_object: resource.object,
                            tex_id: tex.id,
                            place: self.persistent(record),
                            frame: r.space.frames(),
                        });
                    } else {
                        reflection_depth::saw_other(pass);
                    }
                    return;
                }
                Some(Says::Shader { resource, .. } | Says::Unordered { resource, .. }) if resource.object == 0 => {}
                Some(_) => {
                    reflection_depth::saw_other(pass);
                    return;
                }
                None => {}
            }
        }
        let Some(kept) = reflection_depth::on_empty(pass, r.space.frames()) else { return };
        if !r.textures.get(kept.tex_object).is_some_and(|t| t.id == kept.tex_id) {
            return;
        }
        let slot = if let Some(place) = kept.place {
            let slot = r.views.of(place);
            if slot == NONE || r.views.tex_id(slot) != Some(kept.tex_id) {
                return;
            }
            slot
        } else {
            // SAFETY: checked below that the record still describes the same live texture object.
            let still_same = matches!(unsafe { r.views.read(kept.record) }, Some(Says::Shader { resource, .. }) if resource.object == kept.tex_object);
            if !still_same {
                return;
            }
            let slot = self.ring_slots(1);
            // SAFETY: verified live shader view record of `kept.tex_object`.
            if !unsafe { r.views.transient(slot, kept.record) } {
                return;
            }
            slot
        };
        if run == NONE {
            if let Some(cell) = self.tables[1][i].cells.get_mut(ENTRY as usize) {
                *cell = Cell { record: kept.record, slot, short: 0, va: 0, known: true };
                if let Some(s) = self.tables[1][i].snaps.get_mut(ENTRY as usize) {
                    *s = CellSnap::NONE;
                }
                self.tables[1][i].words.clear();
                reflection_depth::mark_filled(pass);
            }
        } else {
            self.depth_override = Some((i, kept.record, slot));
            reflection_depth::mark_filled(pass);
        }
    }

    /// The rays of the bounced light on glass and smoke get the light caches' constants where nobody bound them ([`smoke_light`]).
    ///
    /// # Safety
    /// The caller's; the tables for this dispatch were just brought up to date.
    unsafe fn lights_smoke(&mut self, roots: &Roots) {
        let (slot, entry) = smoke_light::CONSTANTS;
        let Some(i) = roots.table_at(slot) else { return };
        // (A ready table of the engine's has them, and is not ours to change.)
        if self.tables[1][i].run != NONE {
            return;
        }
        let Some(record) = self.tables[1][i].cells.get(entry as usize).map(|c| c.record) else { return };
        // SAFETY: a record the engine wrote for this dispatch, or one that stands for nothing.
        let words = (record != 0).then(|| unsafe { get::<Words>(record as usize) });
        if let Some(record) = smoke_light::stands_in(words.as_ref(), self.r.space.frames()) {
            let table = &mut self.tables[1][i];
            table.cells[entry as usize] = Cell { record, known: false, ..EMPTY };
            if let Some(s) = table.snaps.get_mut(entry as usize) {
                *s = CellSnap::NONE;
            }
            table.words.clear();
            // (For this dispatch alone: the next one's table is put together anew.)
            table.dirty = true;
        }
    }

    /// The entry of a table, looked up.
    unsafe fn cell(&mut self, n: usize, i: usize, entry: u32) -> Cell {
        if n == 1
            && entry == super::reflection_depth::ENTRY
            && let Some((ti, record, slot)) = self.depth_override
            && ti == i
        {
            return Cell { record, slot, short: 0, va: self.r.views.va(slot), known: true };
        }
        if n == 1
            && (entry == sun_prop_cull::CBV.1 || entry == sun_prop_cull::RAW.1)
            && let Some((record, va)) = self.sun_cull_override.and_then(|ov| ov.cell(i, entry))
        {
            return Cell { record, slot: NULL, short: 0, va, known: true };
        }
        let t = &self.tables[n][i];
        if t.run != NONE {
            let place = t.run + entry;
            if place >= TITLE {
                return EMPTY;
            }
            // SAFETY: a variable of the engine's.
            let record = unsafe { get::<u64>(self.r.engine.views) } + 32 * u64::from(place);
            let slot = self.r.views.of(place);
            return Cell { record, slot, short: 0, va: self.r.views.va(slot), known: true };
        }
        let Some(&c) = t.cells.get(entry as usize) else { return EMPTY };
        if c.known {
            return c;
        }
        // SAFETY: the caller's: a record the engine wrote.
        let (c, snap) = unsafe { self.look_up(c.record) };
        self.tables[n][i].cells[entry as usize] = c;
        if let Some(s) = self.tables[n][i].snaps.get_mut(entry as usize) {
            *s = snap;
        }
        c
    }

    unsafe fn look_up(&mut self, record: u64) -> (Cell, CellSnap) {
        if record == 0 {
            return (EMPTY, CellSnap::NONE);
        }
        let r = self.shared();
        if let Some(place) = self.persistent(record) {
            let slot = r.views.of(place);
            return (Cell { record, slot, short: 0, va: 0, known: true }, CellSnap::NONE);
        }
        // Made for this draw. Constants stand whole in their record.
        // SAFETY: the caller's: 32 bytes the engine wrote.
        let words = unsafe { get::<Words>(record as usize) };
        let constants = super::records::constants_of(&words);
        let want_snap = keep_table_cells_on();
        let mut snap = CellSnap::NONE;
        let bytes = match constants {
            Some((address, size)) => Some((address, u64::from(size))),
            None => match r.views.raw_view_of(&words) {
                RawView::Buffer(v) => {
                    if want_snap {
                        snap = CellSnap { words, address: v.address, shift: v.shift };
                    }
                    let raw = (v.form == super::decode::Form::Raw && !v.unordered)
                        .then(|| (v.address + u64::from(v.shift), v.bytes() - u64::from(v.shift)));
                    self.last_view = Some((record, v));
                    raw
                }
                RawView::Other => {
                    // SAFETY: the caller's: a record the engine wrote.
                    unsafe { r.views.raw_bytes(record) }
                }
                RawView::None => None,
            },
        };
        match bytes {
            Some((address, len)) => {
                let address = r.space.title_address(address);
                // (Vertices that rest may still be known here for some frames: they come back first, `rests`.)
                if r.space.rests.reached(address, len) {
                    super::buffers::wakes(&r.space, address, len);
                }
                let (short, va) = match r.space.known_bytes(address, len) {
                    Some((va, short)) => (if short != 0 { short_word(short) } else { 0 }, va),
                    None => {
                        self.reach("a view of bytes", address, len);
                        let short = if address % 16 == 0 { r.space.short(address, len).map_or(0, short_word) } else { 0 };
                        (short, r.space.va(address))
                    }
                };
                if short == 0 && constants.is_some() {
                    // SAFETY: bytes the card would read.
                    if let Some((va, short)) = unsafe { self.copy_constants(address, len as u32) } {
                        return (Cell { record, slot: NONE, short: short_word(short), va, known: true }, CellSnap::NONE);
                    }
                    r.why_of("constants of a draw the programs cannot name", || format!("{len} bytes at {address:#x}"));
                }
                if want_snap && constants.is_some() && short != 0 && va % 256 == 0 {
                    snap = CellSnap { words, address, shift: 0 };
                }
                (Cell { record, slot: NONE, short, va, known: true }, snap)
            }
            None => (Cell { record, slot: NONE, short: 0, va: 0, known: true }, snap),
        }
    }

    /// The view in the slot is about to be read, by work that may be done only once: a texture that is on its way is waited for ([`Views::bring`]).
    /// (Entries a program names itself, nearly all of them the engine's own. What it looks up by numbers of its material comes when it comes.)
    #[inline]
    fn bring(&self, slot: u32) {
        if self.r.views.is_coming(slot) {
            self.r.views.bring(slot);
        }
    }

    /// The slot with the view of an entry, made now if it is a draw's own.
    #[inline]
    unsafe fn slot_of(&mut self, n: usize, i: usize, entry: u32) -> u32 {
        if n == 1
            && entry == super::reflection_depth::ENTRY
            && let Some((ti, _, slot)) = self.depth_override
            && ti == i
        {
            return slot;
        }
        if n == 0
            && entry == exposure_direct::LUMA_SRV_ENTRY
            && let Some((ti, slot, _)) = &self.exposure_override
            && *ti == i
        {
            return *slot;
        }
        // Ready tables are a run of persistent records: their slot is known without making a Cell
        // (which would also read the record and its card address, neither needed here).
        let run = self.tables[n][i].run;
        // A table put together for the draw keeps the slot it already gave the entry.
        if run == NONE
            && let Some(c) = self.tables[n][i].cells.get(entry as usize)
            && c.known
            && c.slot != NONE
        {
            self.last_view = None;
            return c.slot;
        }
        if run != NONE {
            let place = run + entry;
            if place >= TITLE {
                return NULL;
            }
            let slot = self.r.views.of(place);
            if slot != NONE {
                if super::hudless::aces_override_active()
                    && let Some(tex_id) = self.r.views.tex_id(slot)
                    && let Some(replace) = super::hudless::aces_override_tex(tex_id)
                {
                    return replace;
                }
                return slot;
            }
        }
        self.last_view = None;
        // SAFETY: the caller's.
        let c = unsafe { self.cell(n, i, entry) };
        // SAFETY: `c` is the cell of this entry, and `last_view` (if any) is the view `cell` just decoded for it.
        let slot = unsafe { self.slot_of_cell(n, i, entry, c) };
        if super::hudless::aces_override_active()
            && let Some(tex_id) = self.r.views.tex_id(slot)
            && let Some(replace) = super::hudless::aces_override_tex(tex_id)
        {
            return replace;
        }
        slot
    }

    /// The slot of an entry whose cell is already looked up. A ready table resolves its place anew, as [`Self::slot_of`] did (its
    /// persistent place may borrow another's slot); one put together for the draw reuses `c` and the view its lookup decoded.
    unsafe fn slot_after_cell(&mut self, n: usize, i: usize, entry: u32, c: Cell) -> u32 {
        let run = self.tables[n][i].run;
        if run != NONE && !super::hudless::aces_override_active() {
            let place = run + entry;
            if place >= TITLE {
                return NULL;
            }
            let slot = self.r.views.of(place);
            if slot != NONE {
                return slot;
            }
            self.last_view = None;
            // SAFETY: the caller's.
            let c = unsafe { self.cell(n, i, entry) };
            // SAFETY: the cell was just looked up for this entry.
            return unsafe { self.slot_of_cell(n, i, entry, c) };
        }
        if c.slot != NONE {
            return c.slot;
        }
        // SAFETY: the caller's cell and the view its lookup may have decoded.
        unsafe { self.slot_of_cell(n, i, entry, c) }
    }

    /// The slot with the view of an entry whose cell is already looked up. `last_view`, when set, is the buffer view that
    /// lookup just decoded for `c`, so it is used instead of decoding the record a second time.
    unsafe fn slot_of_cell(&mut self, n: usize, i: usize, entry: u32, c: Cell) -> u32 {
        if c.slot != NONE {
            return c.slot;
        }
        if let Some(rc) = &self.read_cache
            && let Some((record, v)) = self.last_view
            && record == c.record
            && let Some(slot) = rc.find(&v)
            && self.r.views.same_buffer(slot, &v)
        {
            gap::did(Did::Views, 1, 1);
            self.last_view = None;
            self.r.short.shared.fetch_add(1, Relaxed);
            if let Some(cell) = self.tables[n][i].cells.get_mut(entry as usize) {
                cell.slot = slot;
                if cell.va == 0 {
                    cell.va = self.r.views.va(slot);
                }
            }
            return slot;
        }
        gap::did(Did::Views, 0, u64::from(self.last_view.as_ref().is_some_and(|(record, _)| *record == c.record)));
        // (A buffer another draw of this frame was shown already: its slot does for this one too.)
        let same = self.last_view.filter(|(record, _)| *record == c.record && SAME_VIEWS.on()).map(|(_, v)| v.row(self.r.space.va(v.address)));
        if let Some(slot) = same.and_then(|row| self.same.get(&row)) {
            self.last_view = None;
            self.r.short.shared.fetch_add(1, Relaxed);
            if let Some(cell) = self.tables[n][i].cells.get_mut(entry as usize) {
                cell.slot = slot;
                if cell.va == 0 {
                    cell.va = self.r.views.va(slot);
                }
            }
            return slot;
        }
        // (Or one that has a slot of its own from frame to frame, and is written there no more: [`Views::kept_view`]. The slot is this list's to name,
        // as the cell is: the next list looks again.)
        if let Some((record, v)) = self.last_view
            && record == c.record
            && let Some(slot) = self.r.views.kept_view(&v)
        {
            self.last_view = None;
            if let Some(cell) = self.tables[n][i].cells.get_mut(entry as usize) {
                cell.slot = slot;
                if cell.va == 0 {
                    cell.va = self.r.views.va(slot);
                }
            }
            return slot;
        }
        let slot = self.ring_slots(1);
        if let Some(row) = same {
            self.same.insert(&row, slot);
        }
        // SAFETY: the engine's record of this draw.
        unsafe {
            // (If `look_up` already decoded `c.record` as a `BufferView`, it is not constants: skip re-reading its 32 bytes.)
            let decoded_buffer = fast_stage_on() && self.last_view.as_ref().is_some_and(|(record, _)| *record == c.record);
            match if !decoded_buffer && c.record != 0 && c.va != 0 { Views::constants_at(c.record) } else { None } {
                Some((_, size)) => {
                    let va = if c.va % 256 == 0 { c.va } else { self.beside(n, i, entry).map_or(0, |(va, _)| va) };
                    self.r.views.copied(slot, va, size);
                }
                None => {
                    if let Some((record, v)) = self.last_view.take()
                        && record == c.record
                    {
                        self.r.views.buffer_ring(slot, &v);
                        if let Some(rc) = &mut self.read_cache
                            && self.r.views.same_buffer(slot, &v)
                        {
                            rc.insert(&v, slot);
                        }
                    } else {
                        self.r.views.transient(slot, c.record);
                    }
                }
            }
        }
        if let Some(cell) = self.tables[n][i].cells.get_mut(entry as usize) {
            cell.slot = slot;
            if cell.va == 0 {
                cell.va = self.r.views.va(slot);
            }
        }
        slot
    }

    /// The card's address of an entry's bytes (0: it has none).
    unsafe fn bytes_of(&mut self, n: usize, i: usize, entry: u32) -> u64 {
        if n == 1
            && (entry == sun_prop_cull::CBV.1 || entry == sun_prop_cull::RAW.1)
            && let Some(va) = self.sun_cull_override.and_then(|ov| ov.va(i, entry))
        {
            return va;
        }
        // Ready tables: only the slot's card address is needed, not a whole Cell.
        let run = self.tables[n][i].run;
        // A table put together for the draw keeps the address it already looked up.
        if run == NONE
            && let Some(c) = self.tables[n][i].cells.get(entry as usize)
            && c.known
            && c.va != 0
        {
            return c.va;
        }
        if run != NONE && !super::hudless::aces_override_active() {
            let place = run + entry;
            if place >= TITLE {
                return 0;
            }
            let slot = self.r.views.of(place);
            if slot != NONE {
                return self.r.views.va(slot);
            }
        }
        // SAFETY: the caller's.
        unsafe {
            let c = self.cell(n, i, entry);
            if c.va != 0 {
                return c.va;
            }
            if c.slot != NONE {
                return self.r.views.va(c.slot);
            }
            let slot = self.slot_of(n, i, entry);
            self.r.views.va(slot)
        }
    }

    /// The card's address of a copy of an entry's constants that begins on 256 bytes, made once a list, and their size. (Blocks of constants in
    /// the game's files begin on 16 bytes, which a card of a PC does not take as constants.) `None`: they are no constants, or have no memory.
    unsafe fn beside(&mut self, n: usize, i: usize, entry: u32) -> Option<(u64, u32)> {
        // SAFETY: the caller's: a record the engine wrote, and bytes the card would read.
        unsafe {
            let record = self.cell(n, i, entry).record;
            if record == 0 {
                return None;
            }
            let (address, size) = Views::constants_at(record)?;
            let (va, _) = self.copy_constants(self.r.space.title_address(address), size)?;
            Some((va, size.min(65536)))
        }
    }

    /// A copy of constants of the title's on a multiple of 256 bytes: its address on the card, and the short one. It serves until their memory
    /// is written again ([`Kept`]); where nobody sees that it is one of this list's, in the tables' buffer. `None`: they have no memory.
    unsafe fn copy_constants(&mut self, address: u64, size: u32) -> Option<(u64, u64)> {
        let size = size.min(65536);
        if let Some(&found) = self.beside.get(&(address, size)) {
            return Some(found);
        }
        // SAFETY: the caller's: bytes the card would read.
        if let Some(found) = unsafe { self.r.kept.get(address, size) } {
            self.beside.insert((address, size), found);
            return Some(found);
        }
        let (at, to) = self.room(u64::from(size), 256);
        // SAFETY: the caller's: bytes the card would read; the room is this long.
        if !unsafe { self.r.space.read(address, to.cast(), u64::from(size)) } {
            return None;
        }
        self.tally.beside += 1;
        self.tally.beside_bytes += u64::from(size);
        let t = &self.r.views.tables;
        let found = (t.va + at, t.short + at);
        self.beside.insert((address, size), found);
        Some(found)
    }

    /// Since when lists are held up by this one, if one is open: from the first of the segment on. (Those sent before it lie in the engine's list, which goes
    /// to the card only once this thread is through with the segment. To wait for them is to wait for oneself.)
    fn mine(&self) -> Option<Instant> {
        self.open.is_some().then_some(self.first.unwrap_or(self.began))
    }

    /// `count` slots of the ring in a row.
    fn ring_slots(&mut self, count: u32) -> u32 {
        debug_assert!(count <= BLOCK);
        if self.ring.1 + count > BLOCK {
            let blocks = &self.r.views.blocks;
            let block = blocks.take(self.must, self.mine(), |when| self.r.lists.through(when));
            self.no_room |= block.is_none();
            self.ring = (block.unwrap_or_else(|| blocks.waste(self.seat)), 0);
        }
        let slot = Views::ring_slot(self.ring.0, self.ring.1);
        self.ring.1 += count;
        slot
    }

    /// Room in the tables' buffer: its place there and where to write.
    fn room(&mut self, bytes: u64, align: u64) -> (u64, *mut u32) {
        debug_assert!(bytes <= PIECE);
        let mut at = self.piece.1.next_multiple_of(align);
        if at + bytes > PIECE {
            let piece = self.r.pieces.take(self.must, self.mine(), |when| self.r.lists.through(when));
            self.no_room |= piece.is_none();
            self.piece.0 = WORDS + piece.unwrap_or_else(|| self.r.pieces.waste(self.seat)) * PIECE;
            at = 0;
        }
        self.piece.1 = at + bytes;
        let place = self.piece.0 + at;
        (place, (self.r.views.tables.cpu + place as usize) as *mut u32)
    }

    /// Where the words of table `i` lie in the tables' buffer, for a program that wants them so.
    ///
    /// Most programs take a word with a short address as well as a slot's number. `plan` names the entries it takes as a number only, and
    /// `stage`'s halves those it wants shown another way: a table with such an entry gets words of its own.
    #[expect(clippy::too_many_arguments, reason = "all of it is the call's")]
    unsafe fn words(&mut self, n: usize, i: usize, title_slot: u8, packed: bool, plan: &Plan, stage_no: u32, stage: &StagePlan) -> u64 {
        let r = self.shared();
        let numbers = plan.entries_of(title_slot);
        let halves = stage.halves_of(title_slot);
        if n == 1 {
            for &(_, e) in numbers {
                // SAFETY: the caller's.
                let slot = unsafe { self.slot_of(n, i, e) };
                self.bring(slot);
            }
        }
        let run = self.tables[n][i].run;
        let depth_ov = (n == 1).then_some(self.depth_override).flatten().filter(|(ti, _, _)| *ti == i).map(|(_, _, slot)| slot);
        let special = if run != NONE {
            depth_ov.is_some()
                || !halves.is_empty()
                || numbers.iter().any(|&(_, e)| run + e < TITLE && r.views.is_short(r.views.of(run + e)))
        } else {
            !halves.is_empty() || !numbers.is_empty()
        };
        if run != NONE && !special {
            return Views::table(run, packed);
        }
        // (Words without special entries are the same for every program: they are made once a table.)
        let (of_plan, stage, slot) = if special { (std::ptr::from_ref(plan) as usize, stage_no, title_slot) } else { (0, 0, 0) };
        let key = WordsKey { packed, plan: of_plan, stage, slot };
        if depth_ov.is_none()
            && let Some(&(_, at)) = self.tables[n][i].words.iter().find(|w| w.0 == key)
        {
            return at;
        }
        // SAFETY: the caller's.
        unsafe {
            let last = numbers
                .last()
                .into_iter()
                .chain(halves.last())
                .map(|e| e.1 + 1)
                .chain(depth_ov.map(|_| super::reflection_depth::ENTRY + 1))
                .max()
                .unwrap_or(0);
            let count = if run != NONE {
                self.tally.ready_copied += 1;
                let said = u32::from(get::<u16>(self.tables[n][i].layout + 8));
                if said == 0 { UNSAID.max(last) } else { said.max(last) }
            } else {
                self.tables[n][i].cells.len() as u32
            };
            // (Looked up first: a view made on the way takes room of the ring, not of the words.)
            let mut words = std::mem::take(&mut self.word_scratch);
            words.clear();
            if words.capacity() < count as usize {
                words.reserve(count as usize);
            }
            let fast_tables = fast_tables_on();
            if halves.is_empty() && numbers.is_empty() && depth_ov.is_none() {
                // (Read once for this table.)
                let first = get::<u64>(r.engine.views);
                for e in 0..count {
                    self.last_view = None;
                    let known = self.tables[n][i].cells.get(e as usize).copied();
                    let word = if fast_tables {
                        match known {
                            Some(c) if c.known => {
                                if c.short != 0 {
                                    c.short
                                } else if c.slot != NONE {
                                    r.views.word(c.slot, packed)
                                } else {
                                    let slot = self.slot_of_cell(n, i, e, c);
                                    r.views.word(slot, packed)
                                }
                            }
                            Some(c) if c.record != 0 && c.record.wrapping_sub(first) / 32 < u64::from(TITLE) => {
                                r.views.told_word((c.record.wrapping_sub(first) / 32) as u32, packed)
                            }
                            Some(c) => {
                                let (c, snap) = self.look_up(c.record);
                                self.tables[n][i].cells[e as usize] = c;
                                if let Some(s) = self.tables[n][i].snaps.get_mut(e as usize) {
                                    *s = snap;
                                }
                                if c.short != 0 {
                                    c.short
                                } else if c.slot != NONE {
                                    r.views.word(c.slot, packed)
                                } else {
                                    let slot = self.slot_of_cell(n, i, e, c);
                                    r.views.word(slot, packed)
                                }
                            }
                            None => r.views.word(NULL, packed),
                        }
                    } else {
                        let c = match known {
                            Some(c) if c.known => c,
                            Some(c) if c.record != 0 && c.record.wrapping_sub(first) / 32 < u64::from(TITLE) => {
                                let place = (c.record.wrapping_sub(first) / 32) as u32;
                                let slot = r.views.of(place);
                                let c = Cell { record: c.record, slot, short: 0, va: 0, known: true };
                                self.tables[n][i].cells[e as usize] = c;
                                c
                            }
                            Some(c) => {
                                let (c, snap) = self.look_up(c.record);
                                self.tables[n][i].cells[e as usize] = c;
                                if let Some(s) = self.tables[n][i].snaps.get_mut(e as usize) {
                                    *s = snap;
                                }
                                c
                            }
                            None => EMPTY,
                        };
                        if c.short != 0 {
                            c.short
                        } else if c.slot != NONE {
                            r.views.word(c.slot, packed)
                        } else {
                            // (The cell was just looked up for this entry.)
                            let slot = self.slot_of_cell(n, i, e, c);
                            r.views.word(slot, packed)
                        }
                    };
                    words.push(word);
                }
            } else {
                // Both lists are sorted: one cursor each replaces a binary search for every entry.
                let first = if fast_tables { get::<u64>(r.engine.views) } else { 0 };
                let (mut ni, mut hi) = (0usize, 0usize);
                for e in 0..count {
                    while ni < numbers.len() && numbers[ni].1 < e {
                        ni += 1;
                    }
                    while hi < halves.len() && halves[hi].1 < e {
                        hi += 1;
                    }
                    self.last_view = None;
                    if let Some(ov) = depth_ov
                        && e == super::reflection_depth::ENTRY
                    {
                        words.push(r.views.word(ov, packed));
                        continue;
                    }
                    let half = hi < halves.len() && halves[hi].1 == e;
                    let number = ni < numbers.len() && numbers[ni].1 == e;
                    if fast_tables && !half && !number {
                        if run != NONE {
                            let place = run + e;
                            let word = if place < TITLE { r.views.told_word(place, packed) } else { r.views.word(NULL, packed) };
                            words.push(word);
                            continue;
                        }
                        if let Some(c) = self.tables[n][i].cells.get(e as usize).copied()
                            && !c.known
                            && c.record != 0
                            && c.record.wrapping_sub(first) / 32 < u64::from(TITLE)
                        {
                            words.push(r.views.told_word((c.record.wrapping_sub(first) / 32) as u32, packed));
                            continue;
                        }
                    }
                    let c = self.cell(n, i, e);
                    let word = if half {
                        let twin = self.ring_slots(1);
                        if c.record != 0 && r.views.twin(twin, c.record) {
                            r.views.slot_word(twin, packed)
                        } else {
                            let slot = self.slot_after_cell(n, i, e, c);
                            r.views.slot_word(slot, packed)
                        }
                    } else if number {
                        let va = if c.va != 0 { c.va } else if c.slot != NONE { r.views.va(c.slot) } else { 0 };
                        let copy = if va % 256 != 0 { self.beside(n, i, e) } else { None };
                        if let Some((va, size)) = copy {
                            let slot = self.ring_slots(1);
                            r.views.copied(slot, va, size);
                            slot
                        } else {
                            let slot = self.slot_after_cell(n, i, e, c);
                            r.views.slot_word(slot, packed)
                        }
                    } else if c.short != 0 {
                        c.short
                    } else {
                        let slot = self.slot_after_cell(n, i, e, c);
                        r.views.word(slot, packed)
                    };
                    words.push(word);
                }
            }
            let at = if fast_tables
                && let Some(found) = self.table_words.get(&words)
            {
                u64::from(found) * 16
            } else {
                let (at, to) = self.room(u64::from(count.max(1)) * 4, 16);
                std::ptr::copy_nonoverlapping(words.as_ptr(), to, words.len());
                if fast_tables
                    && !self.no_room
                    && let Ok(key_at) = u32::try_from(at / 16)
                {
                    self.table_words.insert(&words, key_at);
                }
                self.tally.table_words += u64::from(count);
                at
            };
            self.word_scratch = words;
            if depth_ov.is_none() {
                self.tables[n][i].words.push((key, at));
            }
            at
        }
    }

    /// Sets what one program of a pipeline wants.
    #[expect(clippy::too_many_arguments, reason = "all of it is the draw's")]
    unsafe fn stage(&mut self, list: &ID3D12GraphicsCommandList7, pipe: Pipe, n: usize, roots: &Roots, plan: &Plan, stage_no: u32, stage: &StagePlan, quad: u32) {
        let r = self.shared();
        let (nothing, written) = (r.nothing.va, r.nothing.written);
        let (_, constants, shader, unordered) = pipe.values();
        // SAFETY: the caller's, all the way down.
        unsafe {
            let mut shifts = 0u32;
            for v in &stage.raw_srvs {
                let va = match roots.table_at(v.slot) {
                    Some(i) => self.bytes_of(n, i, v.entry),
                    None => 0,
                };
                shifts |= ((va % 16 / 4) as u32) << (2 * v.shift_index);
                self.set(list, n, v.param, Kind::Shader, if va == 0 { nothing } else { va & !15 });
            }
            let fast_stage = fast_stage_on();
            for v in &stage.structures {
                if fast_stage {
                    let (_, shown, beside) = match roots.table_at(v.slot) {
                        Some(i) => self.structure_with_places(n, i, v.entry, v.places.is_some()),
                        None => (r.rays.of_no_table(), r.rays.of_no_table(), None),
                    };
                    self.set(list, n, v.param, Kind::Shader, shown);
                    if let Some(param) = v.places {
                        let places = beside.map_or(nothing, |place| r.rays.pool() + place);
                        self.set(list, n, param, Kind::Unordered, places);
                    }
                } else {
                    let [at, shown] = roots.table_at(v.slot).map_or([r.rays.of_no_table(); 2], |i| self.structure_of(n, i, v.entry));
                    self.set(list, n, v.param, Kind::Shader, shown);
                    if let Some(param) = v.places {
                        let places = r.rays.beside(at).map_or(nothing, |place| r.rays.pool() + place);
                        self.set(list, n, param, Kind::Unordered, places);
                    }
                }
            }
            if let Some(param) = stage.pool {
                self.set(list, n, param, Kind::Unordered, r.rays.pool());
            }
            for v in &stage.cbvs {
                let va = match roots.table_at(v.slot) {
                    Some(i) => match self.bytes_of(n, i, v.entry) {
                        va if va % 256 == 0 => va,
                        _ => self.beside(n, i, v.entry).map_or(0, |(va, _)| va),
                    },
                    None => 0,
                };
                if va == 0 {
                    let c = roots.table_at(v.slot).map(|i| self.cell(n, i, v.entry)).filter(|c| c.record != 0);
                    let says = c.and_then(|c| Views::constants_at(c.record));
                    // (The engine has records that say there are none.)
                    if !matches!(says, Some((0, _) | (_, 0))) && !c.is_some_and(|c| r.engine.no_constants(c.record as usize)) {
                        r.why_of("a program's constants that are nowhere", || format!("entry {} of table {}: {:?} says {}", v.entry, v.slot, c.map(|c| (c.slot, c.short)), r.of_record(c.map_or(0, |c| c.record))));
                    }
                }
                self.set(list, n, v.param, Kind::Constants, if va == 0 { nothing } else { va });
            }
            for (all, (first, count), values, kind) in
                [(&stage.root_srvs, roots.shader, shader, Kind::Shader), (&stage.root_uavs, roots.unordered, unordered, Kind::Unordered)]
            {
                for v in all {
                    let i = v.slot.wrapping_sub(first);
                    let mut va = 0;
                    if i < count {
                        let address = r.space.title_address(ctx!(self, values + 8 * usize::from(i)));
                        self.reach("a root address", address, 4);
                        if matches!(kind, Kind::Unordered) {
                            // (The card writes through it, as through an unordered view: `Space::card_writes`. Nobody says how far it writes, so it is
                            // the part of the frames' data the address lies in.)
                            r.space.card_writes(address, 4);
                        }
                        va = r.space.va(address);
                    }
                    self.set(list, n, v.param, kind, if va != 0 { va } else if matches!(kind, Kind::Unordered) { written } else { nothing });
                }
            }
            if !stage.root_cbvs.is_empty() {
                r.why("a root constant view of the title's");
                stage.root_cbvs.iter().for_each(|v| self.set(list, n, v.param, Kind::Constants, nothing));
            }
            for run in stage.srvs.iter().chain(&stage.uavs) {
                let (slot, of_run) = self.run(n, roots, run);
                shifts |= of_run;
                self.set(list, n, run.param, Kind::Views, r.views.card(slot).ptr);
            }
            for s in &stage.samplers {
                // (All of them name the engine's sampler heap itself, by number.)
                if s.slot != 0xff {
                    r.why("samplers out of a table");
                }
                self.set(list, n, s.param, Kind::Views, r.views.sampler_card(self.samplers, s.first).ptr);
            }
            let Some(w) = &stage.words else { return };
            let mut words = [0u32; 64];
            for &(i, from) in &w.from {
                let word = match from {
                    Source::Constant { dword, .. } => ctx!(self, constants + 4 * dword as usize),
                    Source::Table { slot, packed } => match roots.table_at(slot) {
                        Some(i) => (self.words(n, i, slot, packed, plan, stage_no, stage) * 8) as u32,
                        None => {
                            r.why("a program wants a table the engine's layout does not have");
                            0
                        }
                    },
                    Source::Halves => super::half_gather::word(self.hashes()[0], r.space.frames()),
                    Source::Zero => {
                        if n == 0 && i == 17 {
                            if stage.stage == super::desc::Stage::Pixel && super::renewed::foliage_pixels_live() {
                                super::renewed::foliage_pixel_word(self.hashes()[2])
                            } else if stage.stage == super::desc::Stage::Mesh && super::renewed::foliage_mesh_wind_live() {
                                super::renewed::foliage_mesh_wind_word(self.program.as_ref().and_then(|(_, p)| p.mesh()))
                            } else {
                                0
                            }
                        } else {
                            0
                        }
                    }
                    Source::FirstGroupX => 0,
                    Source::Address { slot, entry, high } => {
                        let at = roots.table_at(slot).and_then(|i| self.structure_named(n, i, entry)).unwrap_or(0);
                        if high { (at >> 32) as u32 } else { at as u32 }
                    }
                    Source::QuadMask => quad,
                    Source::RawShifts => shifts,
                    Source::Frames => r.space.frames() as u32,
                    Source::Closer => super::nvidia::closer_for(self.hashes()[0]),
                    Source::PlantsNear => super::nvidia::plants_near(),
                    Source::Vote => super::nvidia::votes_for_a_draw(),
                    Source::Strands => super::hair::strands(),
                    Source::Other(what) => {
                        r.why(&format!("a program wants a word of kind {what:#x}"));
                        0
                    }
                };
                if let Some(to) = words.get_mut(i as usize) {
                    *to = word;
                }
            }
            if n == 1
                && let Some(hash) = self.hashes()[0]
                && let Some(cells) = super::gi_pace::cells_for(hash, r.space.frames())
            {
                super::gi_pace::apply_budget(hash, cells, &w.from, &mut words);
            }
            let words = &words[..(w.count as usize).min(64)];
            match w.at {
                WordsAt::Constants { param } => {
                    if self.sets[n].has(param, words) {
                        return;
                    }
                    let cost = super::call_cost::begins();
                    if n == 0 {
                        list.SetGraphicsRoot32BitConstants(param, words.len() as u32, words.as_ptr().cast(), 0);
                    } else {
                        list.SetComputeRoot32BitConstants(param, words.len() as u32, words.as_ptr().cast(), 0);
                    }
                    super::call_cost::ends(super::call_cost::Call::Words, cost);
                }
                WordsAt::View { param } => {
                    if self.sets[n].has(param, words) {
                        return;
                    }
                    let (at, to) = self.room(256, 256);
                    std::ptr::copy_nonoverlapping(words.as_ptr(), to, words.len());
                    self.set(list, n, param, Kind::Constants, r.views.tables.va + at);
                }
            }
        }
    }

    /// The first of the slots with a run of views: the view's own where it is one, else copies in the ring. And the bits of
    /// [`Source::RawShifts`] that belong to the raw views among them: their descriptors begin on 16 bytes, the program adds the rest.
    ///
    /// (What came of a run is not kept by its tables: that answered 15 of 1000 in 326 runs of players, and a place that names another slot, a
    /// shift that changed or other slots of the same tables all have to be in such a key.)
    #[inline]
    unsafe fn run(&mut self, n: usize, roots: &Roots, run: &Run) -> (u32, u32) {
        // SAFETY: the caller's.
        unsafe {
            if let (1, [(0, v)]) = (run.count, &run.views[..])
                && !run.is_half[0]
            {
                let r = self.shared();
                return match roots.table_at(v.slot) {
                    Some(i) => {
                        let slot = self.slot_of(n, i, v.entry);
                        self.bring(slot);
                        let shifts = if v.shift_index < 16 { r.views.shift(slot) << (2 * v.shift_index) } else { 0 };
                        (slot, shifts)
                    }
                    None => (NULL, 0),
                };
            }
            self.run_many(n, roots, run)
        }
    }

    #[inline(never)]
    unsafe fn run_many(&mut self, n: usize, roots: &Roots, run: &Run) -> (u32, u32) {
        let r = self.shared();
        let shift = |v: &super::plan::TableView, slot: u32| if v.shift_index < 16 { r.views.shift(slot) << (2 * v.shift_index) } else { 0 };
        // SAFETY: the caller's.
        unsafe {
            /// Nearly all runs are shorter: those take no memory of the heap's.
            const SHORT: usize = 64;
            let (mut few, mut many);
            let from: &mut [u32] = if run.count as usize <= SHORT {
                few = [NULL; SHORT];
                &mut few[..run.count as usize]
            } else {
                many = vec![NULL; run.count as usize];
                &mut many
            };
            let mut shifts = 0;
            for ((place, v), &is_half) in run.views.iter().zip(&run.is_half) {
                let Some(i) = roots.table_at(v.slot) else { continue };
                let mut slot = self.slot_of(n, i, v.entry);
                self.bring(slot);
                if is_half {
                    let (twin, record) = (self.ring_slots(1), self.cell(n, i, v.entry).record);
                    if record != 0 && r.views.twin(twin, record) {
                        slot = twin;
                    }
                }
                if let Some(f) = from.get_mut(*place as usize) {
                    *f = slot;
                }
                shifts |= shift(v, slot);
            }
            if from.windows(2).all(|w| w[1] == w[0] + 1) {
                self.tally.runs_in_place += 1;
                return (from[0], shifts);
            }
            // (Views may have come back to textures made anew in the middle of this list: copies from before show nothing.)
            let went = r.views.went();
            if self.went != went {
                self.went = went;
                self.copies.clear();
            }
            // Check kept persistent runs before `self.copies` and do not cache them in `self.copies`:
            // `self.copies` is keyed by slot numbers alone and would bypass `Views::rev` validation on mid-frame rewrites.
            if let Some((first, hit)) = r.views.kept_run(from) {
                if hit {
                    self.tally.runs_again += 1;
                } else {
                    self.tally.runs += 1;
                }
                return (first, shifts);
            }
            if let Some(first) = self.copies.get(from) {
                self.tally.runs_again += 1;
                return (first, shifts);
            }
            let first = self.ring_slots(run.count);
            if from.iter().any(|&slot| !r.views.has_plain(slot)) {
                for ((place, v), &is_half) in run.views.iter().zip(&run.is_half) {
                    let Some(&slot) = from.get(*place as usize) else { continue };
                    if !r.views.has_plain(slot)
                        && let Some(i) = roots.table_at(v.slot)
                    {
                        let record = self.cell(n, i, v.entry).record;
                        r.views.ensure_plain(slot, record, is_half);
                    }
                }
            }
            r.views.copy_run(first, &from);
            self.tally.runs += 1;
            self.copies.insert(from, first);
            (first, shifts)
        }
    }
}

/// Whether exact acceleration-structure barriers should bracket a draw or dispatch.
fn wants_exact_rt(rays_on: bool, exact_barriers: bool, has_structures: bool) -> bool {
    rays_on && exact_barriers && has_structures
}

/// Counts why and gives nothing.
fn why<T>(r: &Renderer, why: &str) -> Option<T> {
    r.why(why);
    None
}

/// A list of rectangles as the pipeline draws them.
fn rectangles(how: Rectangles, work: Work) -> Option<Work> {
    match (how, work) {
        (Rectangles::GeometryStage, w) => Some(w),
        (Rectangles::Itself, Work::Vertices { count, instances, first }) => Some(Work::Vertices { count: 2 * count, instances, first: 2 * first }),
        _ => None,
    }
}

#[cfg(test)]
#[path = "recorder_tests.rs"]
mod tests;
