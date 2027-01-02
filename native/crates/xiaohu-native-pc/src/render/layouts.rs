//! The layouts of our textures in the list being recorded, and the barriers between its commands (`docs/PC_RENDER.md`, "Barriers").
//!
//! The rule that keeps lists independent of each other: every texture is at **home** (`COMMON`) when a list begins and when it ends. Home
//! is good for reading and copying on any queue, so only three things leave it: what shaders write, targets, and depth.
//!
//! * What shaders write is what the engine says: its barriers, and its note of the first state it wants a texture in in a segment
//!   ([`Tracker::state`]). That is remembered over the ends of our lists ([`Tracker::enter`]).
//! * A target is one as long as it is bound ([`Tracker::bind`]): the next draw into something else, a dispatch or a copy takes it back to
//!   what the engine said of it. So the engine's own barriers for its targets are not needed, and neither is its book-keeping of them.
//!
//! What a barrier without a change of layout waits for ([`super::waits`]) is everything in front of it, or, between two commands of the engine's and
//! with `XIAOHU_NATIVE_PC_EXACT_WAITS=1`, what the engine says. On an idle card that is 1 us either way; where there is work, a wait for everything
//! keeps the card from doing side by side what has nothing to do with each other. What does count too is that a texture's barrier says
//! exactly what is done in the layout it is written in ([`Layout::uses`]): "anything by anybody" on both sides took 2.6 us instead of a half
//! (measured in `barriers_cost.rs`), and there are some hundred in a frame.
//!
//! Before a command, only the way from the first layout of a part to the last counts ([`Tracker::settle`]): no command has seen the ones between.
//! So each part changes once at the most, and one call does for all.
use std::sync::Arc;

use windows::Win32::Graphics::Direct3D12::*;

use super::decode::Part;
use super::fast::Map;
use super::textures::{DEPTH, TARGET, Tex, UNORDERED};
use super::waits::{Wait, Waits};
use crate::engine::parts::{COMPUTE_WAITS, DEPTH_COPY_DIRECT, FEWER_CHANGES, LAMP_MAPS_WHOLE, TWIN_ANEW, TWIN_PLANES, TWIN_PLANES_LATE, WRITTEN_LATE, WRITTEN_NAMED};

/// A layout a texture of ours can have.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub(crate) enum Layout {
    Home,
    /// Shaders write it.
    Written,
    Target,
    Depth,
    /// Depth that is tested against and may be read by shaders at the same time.
    DepthRead,
    /// At home in `COMMON` for a pass outside the direct queue's own layouts ([`Tex::near`]).
    Open,
}

/// Whether a texture has the direct queue's own layouts. A card may keep it packed in those, where it has to unpack it for a layout of every queue. Only
/// while the title has that one queue.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Near {
    #[default]
    No,
    /// At home: targets and depth (`XIAOHU_NATIVE_PC_RENDER_NEAR=1`).
    Home,
    /// Where shaders write it as well, and textures that shaders write and nothing is drawn into, too (`XIAOHU_NATIVE_PC_RENDER_NEAR_WRITTEN=1`).
    Written,
}

impl Near {
    /// What a texture with these flags has of it.
    pub(crate) fn of(self, flags: u32) -> Near {
        let whose = match self {
            Near::No => 0,
            Near::Home => TARGET | DEPTH,
            Near::Written => TARGET | DEPTH | UNORDERED,
        };
        if flags & whose != 0 { self } else { Near::No }
    }

    /// The layout such a texture rests in.
    pub(crate) fn home(self) -> D3D12_BARRIER_LAYOUT {
        Layout::Home.api(self)
    }
}

#[cfg(test)]
thread_local! {
    /// [`targets_left_out`] on this thread.
    static TEST_TARGETS_OUT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `XIAOHU_NATIVE_PC_WAITS_BUT_TARGETS=1` (off until runs on each kind of card have shown the same pictures): a wait for everything leaves out the stages that draw
/// into targets and test depth ([`super::waits::Wait::but_targets`]), and a texture at home is waited for by programs and copies alone. Else every one of some hundred waits in a frame lets
/// the card finish and put away all it draws. (Whose the idea and its form are: CREDITS.md.)
fn targets_left_out() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    #[cfg(test)]
    if TEST_TARGETS_OUT.get() {
        return true;
    }
    let env_on = *ON.get_or_init(|| {
        let asked = xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_WAITS_BUT_TARGETS");
        // (With another maker's card some waits for everything stand where its driver lets a smaller one through.)
        let on = asked && super::card::is_nvidias();
        if asked {
            tracing::info!(
                "PC renderer: a wait for everything {} (XIAOHU_NATIVE_PC_WAITS_BUT_TARGETS=1)",
                if on { "leaves out targets and depth" } else { "is one for everything as ever: the switch counts with an NVIDIA card alone" }
            );
        }
        on
    });
    env_on || (COMPUTE_WAITS.on() && super::card::is_nvidias())
}

#[cfg(test)]
thread_local! {
    /// [`written_late`] on this thread.
    static TEST_LATE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `XIAOHU_NATIVE_PC_WRITTEN_LATE=1` (the part `written_late`; off until a run has shown the same pictures and what it saves): in a list for the graphics
/// queue, what shaders write leaves home only when a command may write it ([`Tracker::writes_late`]). `XIAOHU_NATIVE_PC_WRITTEN_NAMED=1` brings that with it.
fn written_late() -> bool {
    #[cfg(test)]
    if TEST_LATE.get() {
        return true;
    }
    WRITTEN_LATE.on() || WRITTEN_NAMED.on()
}

#[cfg(test)]
thread_local! {
    /// [`twins_late`] on this thread.
    static TEST_TWINS_LATE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
thread_local! {
    /// [`depth_copy_direct`] on this thread.
    static TEST_DEPTH_COPY_DIRECT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `XIAOHU_NATIVE_PC_DEPTH_COPY_DIRECT=1` (off by default): keeps single-plane depth textures at home when
/// transitioned to `WRITTEN` (both at list entry and mid-list in [`Tracker::state`]) so whole-texture
/// `CS_DepthCopy` dispatches can copy directly via `CopyResource` without twin hand-overs.
pub(super) fn depth_copy_direct() -> bool {
    #[cfg(test)]
    if TEST_DEPTH_COPY_DIRECT.get() {
        return true;
    }
    DEPTH_COPY_DIRECT.on()
}

/// Whether a depth texture goes to its twin only for the command that may write it, each for its own ([`LAMP_MAPS_WHOLE`]), and not all in front of a list's first
/// one. The engine says at the beginning of a segment that programs write a lamp's maps; only where the writer is known is it known that it writes all of one
/// ([`Tracker::made_whole`]).
fn twins_late() -> bool {
    #[cfg(test)]
    if TEST_TWINS_LATE.get() {
        return true;
    }
    LAMP_MAPS_WHOLE.on() || depth_copy_direct()
}

#[cfg(test)]
thread_local! {
    /// [`twin_planes`] on this thread.
    static TEST_PLANES: std::cell::Cell<[bool; 2]> = const { std::cell::Cell::new([false; 2]) };
}

/// Whether a list keeps count of what a depth texture with a stencil and its twins have in common ([`TWIN_PLANES`]), and whether it takes the engine at its word
/// where that gives both planes up ([`TWIN_ANEW`], which brings the first with it).
fn twin_planes() -> [bool; 2] {
    #[cfg(test)]
    if TEST_PLANES.get() != [false; 2] {
        return TEST_PLANES.get();
    }
    // (Both are asked, so that each is in place for its turns.)
    let (planes, anew) = (TWIN_PLANES.on(), TWIN_ANEW.on());
    [planes || anew, anew]
}

#[cfg(test)]
thread_local! {
    /// [`twin_planes_late`] on this thread.
    static TEST_TWIN_PLANES_LATE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether single-mip, single-slice two-plane depth textures stay at home until a command writes a plane through a UAV ([`TWIN_PLANES_LATE`]).
fn twin_planes_late() -> bool {
    #[cfg(test)]
    if TEST_TWIN_PLANES_LATE.get() {
        return true;
    }
    TWIN_PLANES_LATE.on()
}

impl Layout {
    pub(crate) fn api(self, near: Near) -> D3D12_BARRIER_LAYOUT {
        match self {
            Layout::Home if near != Near::No => D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON,
            Layout::Home | Layout::Open => D3D12_BARRIER_LAYOUT_COMMON,
            Layout::Written if near == Near::Written => D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_UNORDERED_ACCESS,
            Layout::Written => D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
            Layout::Target => D3D12_BARRIER_LAYOUT_RENDER_TARGET,
            Layout::Depth => D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE,
            Layout::DepthRead => D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_GENERIC_READ,
        }
    }

    /// Who does something with a texture in this layout, and what.
    pub(crate) fn uses(self) -> (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS) {
        match self {
            // (Read by anybody, and copied from and into.)
            Layout::Home | Layout::Open if targets_left_out() => (
                D3D12_BARRIER_SYNC(D3D12_BARRIER_SYNC_ALL_SHADING.0 | D3D12_BARRIER_SYNC_COPY.0),
                D3D12_BARRIER_ACCESS(D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0 | D3D12_BARRIER_ACCESS_COPY_SOURCE.0 | D3D12_BARRIER_ACCESS_COPY_DEST.0),
            ),
            Layout::Home | Layout::Open => (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_ACCESS_COMMON),
            Layout::Written => (
                D3D12_BARRIER_SYNC(D3D12_BARRIER_SYNC_ALL_SHADING.0 | D3D12_BARRIER_SYNC_CLEAR_UNORDERED_ACCESS_VIEW.0),
                D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            ),
            Layout::Target => (D3D12_BARRIER_SYNC_RENDER_TARGET, D3D12_BARRIER_ACCESS_RENDER_TARGET),
            Layout::Depth => (D3D12_BARRIER_SYNC_DEPTH_STENCIL, D3D12_BARRIER_ACCESS_DEPTH_STENCIL_WRITE),
            Layout::DepthRead => (
                D3D12_BARRIER_SYNC(D3D12_BARRIER_SYNC_DEPTH_STENCIL.0 | D3D12_BARRIER_SYNC_ALL_SHADING.0),
                D3D12_BARRIER_ACCESS(D3D12_BARRIER_ACCESS_DEPTH_STENCIL_READ.0 | D3D12_BARRIER_ACCESS_SHADER_RESOURCE.0),
            ),
        }
    }
}

/// A part of a texture: levels, slices and planes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Range {
    pub(crate) mips: [u32; 2],
    pub(crate) slices: [u32; 2],
    pub(crate) planes: [u32; 2],
}

/// `[mips, slices, planes]` of a texture.
fn shape(tex: &Tex) -> [u32; 3] {
    [tex.title.mips.max(1), tex.title.slices(), tex.planes.max(1)]
}

impl Range {
    pub(crate) fn whole(tex: &Tex) -> Range {
        let [m, s, p] = shape(tex);
        Range { mips: [0, m], slices: [0, s], planes: [0, p] }
    }

    /// The engine's short form of a part (`+0x4dbe170`): first level, plane and slice; their numbers; the texture's levels, or everything.
    pub(crate) fn of_engine(words: [u16; 3], tex: &Tex) -> Range {
        if words[2] >= 0xf000 {
            return Range::whole(tex);
        }
        let [first, count, _] = words.map(u32::from);
        Range { mips: [first & 0xf, count & 0xf], slices: [first >> 5, count >> 5], planes: [first >> 4 & 1, 1 + (count >> 4 & 1)] }.within(tex)
    }

    /// A barrier's `D3D12_BARRIER_SUBRESOURCE_RANGE`.
    pub(crate) fn of_barrier(sub: [u32; 6], tex: &Tex) -> Range {
        let [mips, slices, _] = shape(tex);
        if sub[1] != 0 {
            return Range { mips: [sub[0], sub[1]], slices: [sub[2], sub[3]], planes: [sub[4], sub[5]] }.within(tex);
        }
        if sub[0] == u32::MAX {
            return Range::whole(tex);
        }
        Range::one(sub[0], mips, slices).within(tex)
    }

    /// The subresource of number `n`.
    pub(crate) fn one(n: u32, mips: u32, slices: u32) -> Range {
        Range { mips: [n % mips, 1], slices: [n / mips % slices, 1], planes: [n / (mips * slices), 1] }
    }

    /// What a target view names, of plane `plane`.
    pub(crate) fn of_part(part: &Part, plane: u32) -> Range {
        Range { mips: [part.first_mip, part.mips], slices: [part.first_slice, part.slices], planes: [plane, 1] }
    }

    fn within(self, tex: &Tex) -> Range {
        let cut = |[first, count]: [u32; 2], of: u32| {
            let first = first.min(of);
            [first, count.min(of - first)]
        };
        let [m, s, p] = shape(tex);
        Range { mips: cut(self.mips, m), slices: cut(self.slices, s), planes: cut(self.planes, p) }
    }

    /// The numbers of its subresources in a texture of `mips` levels and `slices` slices.
    fn each(self, mips: u32, slices: u32) -> impl Iterator<Item = usize> {
        let run = |[first, count]: [u32; 2]| first..first + count;
        run(self.planes).flat_map(move |p| run(self.slices).flat_map(move |s| run(self.mips).map(move |m| (m + mips * (s + slices * p)) as usize)))
    }

    fn api(self) -> D3D12_BARRIER_SUBRESOURCE_RANGE {
        D3D12_BARRIER_SUBRESOURCE_RANGE {
            IndexOrFirstMipLevel: self.mips[0],
            NumMipLevels: self.mips[1],
            FirstArraySlice: self.slices[0],
            NumArraySlices: self.slices[1],
            FirstPlane: self.planes[0],
            NumPlanes: self.planes[1],
        }
    }
}

/// `XIAOHU_NATIVE_PC_BARRIERS_IN_PLACE=1` (off by default): keeps small subresource layout arrays
/// inline in [`State`], emits global barriers from stack storage, reuses bound target storage and
/// hook barrier buffers, and skips already-home textures on list leave.
pub(super) fn barriers_in_place() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_PC_BARRIERS_IN_PLACE"))
}

/// Subresources kept inline without a heap allocation (covers full mip chains).
const FEW: usize = 22;
/// Stack capacity for global barriers in [`put`]; falls back to the heap vector only if exceeded.
const STACK_GLOBALS: usize = 16;

#[derive(Clone)]
enum Layouts {
    Few([Layout; FEW], u8),
    Many(Box<[Layout]>),
}

impl Layouts {
    fn home(count: usize, in_place: bool) -> Self {
        if in_place && count <= FEW {
            Self::Few([Layout::Home; FEW], count as u8)
        } else {
            Self::Many(vec![Layout::Home; count].into())
        }
    }

    #[cfg(test)]
    fn is_heap(&self) -> bool {
        matches!(self, Self::Many(_))
    }
}

/// (What stands behind the last of a few says nothing.)
impl PartialEq for Layouts {
    fn eq(&self, other: &Self) -> bool {
        self[..] == other[..]
    }
}

impl std::ops::Deref for Layouts {
    type Target = [Layout];

    fn deref(&self) -> &[Layout] {
        match self {
            Self::Few(all, n) => &all[..usize::from(*n)],
            Self::Many(all) => all,
        }
    }
}

impl std::ops::DerefMut for Layouts {
    fn deref_mut(&mut self) -> &mut [Layout] {
        match self {
            Self::Few(all, n) => &mut all[..usize::from(*n)],
            Self::Many(all) => all,
        }
    }
}

struct State {
    tex: Arc<Tex>,
    /// Of each subresource: the layout it has, and the one the engine said.
    now: Layouts,
    want: Layouts,
    /// The list being recorded may write it.
    wrote: bool,
    /// Deferred `DISCARD` planes noted by [`Tracker::anew_of`] while a two-plane depth texture stayed at home ([`TWIN_PLANES_LATE`]).
    anew_planes: u8,
    /// This two-plane depth texture was deferred at `Layout::Home` on the current list ([`TWIN_PLANES_LATE`]); sticky until moved or list end so a concurrent compute-queue hand-over cannot orphan it.
    deferred_planes: bool,
    twin: Twin,
}

/// Every plane there can be, one bit for each.
const PLANES: u8 = 0b11;

/// What is known in a segment of a depth texture and the twins shaders write in place of it, one bit for each plane ([`TWIN_PLANES`]). At a segment's beginning
/// that is nothing. It goes by what is written into the lists of one recorder, which run one behind the other; a texture that a compute queue hands over as well
/// is not counted ([`Tex::handed_here_alone`]), and nor is one with several levels or slices.
///
/// The engine writes both planes of its material masks with one program, reads them, and then writes the stencil alone with another. The copies there and back
/// were of both planes each time: before the second program the twins have all of it still, and behind it the depth is as it was. (Our classic engine has the same:
/// `XIAOHU_TWIN_ONE_PLANE`.)
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Twin {
    /// The twin holds what the texture does.
    alike: u8,
    /// A program may have written the twin since it took over.
    wrote: u8,
    /// A command of ours is at work on the texture itself ([`Tracker::visit`]): nothing stays alike.
    held: bool,
}

impl Twin {
    /// The planes whose texels have to go along with the change, which is being written into the list.
    fn goes(&mut self, c: &Change) -> u8 {
        let [first, count] = c.parts().planes;
        let of = (((1u32 << count) - 1) << first) as u8 & PLANES;
        let mut go = 0;
        if c.hands_over() {
            go = match (c.anew, c.from) {
                (true, _) => 0,
                // (What no program wrote is there as it was: either it went to the twin from there, or the engine gave it up and it never went.)
                (false, Layout::Written) => of & self.wrote,
                (false, _) => of & !self.alike,
            };
            self.wrote &= !of;
            self.alike |= go;
        }
        // (From here on something may be drawn there.)
        if matches!(c.to, Layout::Target | Layout::Depth) {
            self.alike &= !of;
        }
        if self.held {
            self.alike = 0;
        }
        go
    }

    /// A program may write these planes of the twins.
    fn written(&mut self, planes: u8) {
        self.wrote |= planes;
        self.alike &= !planes;
    }
}

/// Whether the planes of this texture are counted one by one ([`Twin`]).
fn counted(tex: &Tex) -> bool {
    shape(tex)[..2] == [1, 1] && tex.alias_slot.is_none() && tex.handed_here_alone()
}

/// A bound target: the texture, its part and the layout it must have.
#[derive(Clone)]
pub(crate) struct Bound {
    pub(crate) tex: Arc<Tex>,
    pub(crate) range: Range,
    pub(crate) layout: Layout,
}

impl Bound {
    /// For people.
    pub(crate) fn says(&self) -> String {
        format!("tex{}:{:?}", self.tex.id, self.layout)
    }
}

/// One texture barrier to come. Of a depth texture whose twins shaders write ([`Tex::twins`]), [`Layout::Written`] is the twins': the texture
/// itself is at home meanwhile, and the texels go to the other side when that one is next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Change {
    /// The texture's ([`Tex::id`]).
    id: u32,
    resource: usize,
    near: Near,
    /// What shaders write in place of each of its planes (0: the texture has none such).
    twins: [usize; 2],
    /// The levels and slices there are.
    of: [u32; 2],
    from: Layout,
    to: Layout,
    /// `None`: all of it.
    range: Option<Range>,
    /// What is there is not needed any more, so no texels are copied to the twins or back ([`Tracker::anew`]).
    anew: bool,
    /// The planes whose texels are copied, one bit for each, where both sides are not the same already ([`Twin::goes`]).
    go: u8,
}

/// The texture barriers to come. Those of one batch go into one call, in no order; what changes a part a second time waits for the next.
#[derive(Default)]
struct Pending {
    changes: Vec<Change>,
    /// Where the last batch begins, and those before it.
    batch: usize,
    before: Vec<usize>,
}

impl Pending {
    fn clear(&mut self) {
        self.changes.clear();
        self.before.clear();
        self.batch = 0;
    }

    /// `true`: two changes of a part took each other back, but what was written between must still be seen.
    fn push(&mut self, c: Change) -> bool {
        if let Some(i) = self.changes[self.batch..].iter().position(|o| o.resource == c.resource && o.meets(&c)) {
            let i = self.batch + i;
            if self.changes[i].range == c.range {
                debug_assert_eq!(self.changes[i].to, c.from);
                self.changes[i].to = c.to;
                self.changes[i].anew = false;
                // (The twins may have been made between the two: with none the depth texture itself would become what no shader may write.)
                if c.twins[0] != 0 {
                    self.changes[i].twins = c.twins;
                }
                if self.changes[i].from == c.to {
                    self.changes.swap_remove(i);
                    return true;
                }
                return false;
            }
            self.before.push(self.batch);
            self.batch = self.changes.len();
        }
        self.changes.push(c);
        false
    }
}

impl Pending {
    /// The one change of this texture that waits goes: nobody needs it. (What comes behind it moves up, and with it where the batches begin.)
    fn take_out(&mut self, id: u32) {
        let Some(i) = self.changes.iter().position(|c| c.id == id) else { return };
        self.changes.remove(i);
        for begins in self.before.iter_mut().chain([&mut self.batch]) {
            *begins -= usize::from(i < *begins);
        }
    }
}

/// One texture barrier.
fn barrier(resource: usize, near: Near, from: Layout, to: Layout, range: Option<Range>) -> D3D12_TEXTURE_BARRIER {
    let ((before, wrote), (after, does)) = (from.uses(), to.uses());
    D3D12_TEXTURE_BARRIER {
        SyncBefore: before,
        SyncAfter: after,
        AccessBefore: wrote,
        AccessAfter: does,
        LayoutBefore: from.api(near),
        LayoutAfter: to.api(near),
        // SAFETY: the texture's own pointer, which its state keeps alive; it is only lent (nothing counts it).
        pResource: unsafe { std::mem::transmute::<usize, std::mem::ManuallyDrop<Option<ID3D12Resource>>>(resource) },
        Subresources: range.map_or(D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() }, Range::api),
        Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
    }
}

/// Puts what takes a texture of `mips` levels and `slices` slices from one set of layouts to another into parts: each subresource that changes is in
/// one of them, none that stays is in any. Levels next to each other are one part, and so are slices whose levels all do the same.
fn parts([mips, slices]: [u32; 2], was: &[Layout], then: &[Layout], mut put: impl FnMut(Layout, Layout, Option<Range>)) {
    let step = |i: usize| (was[i], then[i]);
    let first = step(0);
    if (1..was.len()).all(|i| step(i) == first) {
        if first.0 != first.1 {
            put(first.0, first.1, None);
        }
        return;
    }
    let of_plane = (mips * slices) as usize;
    for plane in 0..was.len() / of_plane {
        let at = |s: u32, m: u32| step(plane * of_plane + (s * mips + m) as usize);
        let mut s = 0;
        while s < slices {
            let end = (s + 1..slices).find(|&e| (0..mips).any(|m| at(e, m) != at(s, m))).unwrap_or(slices);
            let mut m = 0;
            while m < mips {
                let (from, to) = at(s, m);
                let over = (m + 1..mips).find(|&o| at(s, o) != (from, to)).unwrap_or(mips);
                if from != to {
                    put(from, to, Some(Range { mips: [m, over - m], slices: [s, end - s], planes: [plane as u32, 1] }));
                }
                m = over;
            }
            s = end;
        }
    }
}

/// One call's barriers: these waits (`globals`: room for them), and these layouts change. `compute`: the list is for a compute queue, which has none of the stages
/// that draw.
fn put(
    list: &ID3D12GraphicsCommandList7,
    compute: bool,
    waits: &Waits,
    globals: &mut Vec<D3D12_GLOBAL_BARRIER>,
    textures: &[D3D12_TEXTURE_BARRIER],
    in_place: bool,
) -> bool {
    let mut stack = [D3D12_GLOBAL_BARRIER::default(); STACK_GLOBALS];
    let written: &mut [D3D12_GLOBAL_BARRIER] = if in_place
        && let Some(n) = waits.write_into(&mut stack)
    {
        crate::engine::gap::did(crate::engine::gap::Did::Barriers, 1, 1);
        &mut stack[..n]
    } else {
        crate::engine::gap::did(crate::engine::gap::Did::Barriers, 0, 1);
        waits.write(globals);
        globals.as_mut_slice()
    };
    if !compute && targets_left_out() {
        Waits::leave_targets_out(written, super::card::traces());
    }
    let group = |kind, n: usize, anonymous| D3D12_BARRIER_GROUP { Type: kind, NumBarriers: n as u32, Anonymous: anonymous };
    let global = group(D3D12_BARRIER_TYPE_GLOBAL, written.len(), D3D12_BARRIER_GROUP_0 { pGlobalBarriers: written.as_ptr() });
    let texture = group(D3D12_BARRIER_TYPE_TEXTURE, textures.len(), D3D12_BARRIER_GROUP_0 { pTextureBarriers: textures.as_ptr() });
    let groups = [global, texture];
    let which = match (written.is_empty(), textures.is_empty()) {
        (false, false) => &groups[..],
        (false, true) => &groups[..1],
        (true, false) => &groups[1..],
        (true, true) => return false,
    };
    // SAFETY: the arrays live for the call, the textures in the tracker's states.
    unsafe { list.Barrier(which) };
    true
}

/// The same barriers for a compute queue: that has one stage with programs and may not be told of others.
fn for_compute(barriers: &mut [D3D12_TEXTURE_BARRIER]) {
    for sync in barriers.iter_mut().flat_map(|b| [&mut b.SyncBefore, &mut b.SyncAfter]) {
        if sync.0 & D3D12_BARRIER_SYNC_ALL_SHADING.0 != 0 {
            sync.0 = sync.0 & !D3D12_BARRIER_SYNC_ALL_SHADING.0 | D3D12_BARRIER_SYNC_COMPUTE_SHADING.0;
        }
    }
}

/// Copies the parts of a texture whose twins take over, or give back.
fn hand_over(list: &ID3D12GraphicsCommandList7, c: &Change) {
    let [mips, slices] = c.of;
    for i in c.parts().each(mips, slices) {
        let (plane, of_plane) = (i as u32 / (mips * slices), i as u32 % (mips * slices));
        if c.go >> plane & 1 == 0 {
            continue;
        }
        let place = |resource: usize, part: u32| D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as in [`barrier`].
            pResource: unsafe { std::mem::transmute::<usize, std::mem::ManuallyDrop<Option<ID3D12Resource>>>(resource) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: part },
        };
        // (A twin has the one plane it stands for.)
        let (own, twin) = (place(c.resource, i as u32), place(c.twins[plane as usize], of_plane));
        let (to, from) = if c.to == Layout::Written { (twin, own) } else { (own, twin) };
        // SAFETY: a plane and a texture of the same shape and family, both at home.
        unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, None) };
    }
}

/// Moves a texture that rests in the direct queue's own layout into `COMMON` (`open`) and back, in a list without a [`Tracker`].
///
/// # Safety
/// `list` is open on a direct queue, and `tex` rests at home and lives until `list` has run.
pub(super) unsafe fn lay_open(list: &ID3D12GraphicsCommandList7, tex: &Tex, open: bool) {
    if tex.near == Near::No {
        return;
    }
    let (from, to) = if open { (Layout::Home, Layout::Open) } else { (Layout::Open, Layout::Home) };
    let b = [barrier(windows::core::Interface::as_raw(&tex.resource) as usize, tex.near, from, to, None)];
    put(list, false, &Waits::default(), &mut Vec::new(), &b, barriers_in_place());
}

impl Change {
    fn new(tex: &Tex, from: Layout, to: Layout, range: Option<Range>) -> Change {
        let [mips, slices, _] = shape(tex);
        Change {
            id: tex.id,
            resource: windows::core::Interface::as_raw(&tex.resource) as usize,
            near: tex.near,
            twins: tex.twins().map(|t| t.map_or(0, |t| windows::core::Interface::as_raw(t) as usize)),
            of: [mips, slices],
            from,
            to,
            range,
            anew: false,
            go: PLANES,
        }
    }

    /// It hands the texels to the twins or back.
    fn hands_over(&self) -> bool {
        self.twins[0] != 0 && (self.from == Layout::Written) != (self.to == Layout::Written)
    }

    /// It copies texels on the way.
    fn copies(&self) -> bool {
        self.hands_over() && !self.anew && self.go != 0
    }

    /// The part it is of, of a texture with twins.
    fn parts(&self) -> Range {
        let planes = 1 + u32::from(self.twins[1] != 0);
        self.range.unwrap_or(Range { mips: [0, self.of[0]], slices: [0, self.of[1]], planes: [0, planes] })
    }

    /// The barriers of the twins for its part.
    fn of_twins(&self, from: Layout, to: Layout) -> impl Iterator<Item = D3D12_TEXTURE_BARRIER> {
        let (twins, of, parts) = (self.twins, self.range, self.parts());
        (parts.planes[0]..parts.planes[0] + parts.planes[1])
            .map(move |plane| barrier(twins[plane as usize], Near::No, from, to, of.map(|r| Range { planes: [0, 1], ..r })))
    }

    /// Whether the two have a subresource in common (of the same texture).
    fn meets(&self, other: &Change) -> bool {
        let (Some(a), Some(b)) = (self.range, other.range) else { return true };
        let runs = [(a.mips, b.mips), (a.slices, b.slices), (a.planes, b.planes)];
        runs.iter().all(|(x, y)| x[0] < y[0] + y[1] && y[0] < x[0] + x[1])
    }
}

/// Since the start (one recorder's).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Counts {
    pub(crate) emitted: u64,
    pub(crate) textures: u64,
    pub(crate) entered: u64,
    /// Parts of depth textures copied to what shaders write, or back; and those that were not, because the engine writes them anew.
    pub(crate) handed: u64,
    pub(crate) anew: u64,
    /// Planes of depth textures that were not copied to what shaders write, or back, because both sides were the same ([`TWIN_PLANES`]).
    pub(crate) alike: u64,
    /// Textures that shaders were to write and that stayed at home for a whole list, because nothing in it could write them ([`WRITTEN_LATE`]).
    pub(crate) stayed: u64,
    /// Planes of two-plane depth textures that shaders were to write and that stayed at home for a whole list ([`TWIN_PLANES_LATE`]).
    pub(crate) stayed_planes: u64,
    /// Forward two-plane depth hand-overs skipped before `CS_GenerateMaterialMasks` ([`MASKS_WHOLE`]).
    pub(crate) masks_whole: u64,
}

/// See the module. One for each context.
pub(crate) struct Tracker {
    states: Map<u32, State>,
    /// Its lists are for a compute queue.
    compute: bool,
    in_place: bool,
    /// Some of what shaders write, as the engine said before this list began, is at home still: nothing in the list has written it yet.
    owed: bool,
    /// It was said what the next command writes ([`Self::writes`]).
    told: bool,
    /// The list is for the graphics queue and began with what shaders write at home ([`WRITTEN_LATE`], [`Self::writes_late`]).
    late: bool,
    /// The same of depth textures without a stencil alone ([`twins_late`]): all else went where the engine wants it as the list began.
    twins: bool,
    /// Defer whole single-plane depth `Home -> Written` transitions in [`Self::state`] as well as [`Self::enter`] ([`depth_copy_direct`]).
    defer_twins: bool,
    /// Defer single-mip, single-slice two-plane depth `Home -> Written` transitions per-plane until a command writes them ([`twin_planes_late`]).
    defer_planes: bool,
    /// Some plane of a deferred two-plane depth texture that shaders are to write is at home still.
    owed_planes: bool,
    /// It was said which planes of two-plane depth textures the next command writes ([`Self::writes_planes_late`] / [`Self::writes_no_plane`]).
    told_planes: bool,
    /// The list keeps count of what depth textures and their twins have in common; and it takes the engine at its word for both planes ([`twin_planes`]).
    planes: bool,
    both_anew: bool,
    /// Programs write the twins of some such texture just now.
    out: bool,
    /// What the next command may write of twins: textures by their numbers, and their planes, one bit for each. `None`: nobody says, so it may be any.
    coming: Option<Vec<(u32, u8)>>,
    bound: Vec<Bound>,
    /// The bound targets are in their layouts.
    settled: bool,
    pending: Pending,
    /// What was written before must be seen by what comes: these waits.
    waits: Waits,
    /// Scratch lists of barriers and layouts, kept between emits.
    before: Vec<D3D12_TEXTURE_BARRIER>,
    after: Vec<D3D12_TEXTURE_BARRIER>,
    globals: Vec<D3D12_GLOBAL_BARRIER>,
    last: Vec<Layout>,
    /// Changes are counted for people ([`super::layout_ledger`]), and the ones that wait take everything home behind a list's last command.
    ledger: bool,
    leaving: bool,
    pub(crate) counts: Counts,
}

impl Default for Tracker {
    fn default() -> Self {
        Self {
            states: Map::default(),
            compute: false,
            in_place: barriers_in_place(),
            owed: false,
            told: false,
            late: false,
            twins: false,
            defer_twins: false,
            defer_planes: false,
            owed_planes: false,
            told_planes: false,
            planes: false,
            both_anew: false,
            out: false,
            coming: None,
            bound: Vec::new(),
            settled: false,
            pending: Pending::default(),
            waits: Waits::default(),
            before: Vec::new(),
            after: Vec::new(),
            globals: Vec::new(),
            last: Vec::new(),
            ledger: super::layout_ledger::on(),
            leaving: false,
            counts: Counts::default(),
        }
    }
}

impl Tracker {
    /// Changes the layout of a part: one barrier where all of it was in one layout, else one for each subresource.
    fn turn(pending: &mut Pending, waits: &mut Waits, state: &mut State, range: Range, to: impl Fn(usize) -> Layout) {
        let [mips, slices, _] = shape(&state.tex);
        let mut each = range.each(mips, slices);
        let Some(first) = each.next() else { return };
        state.wrote |= range.each(mips, slices).any(|i| !matches!(to(i), Layout::Home | Layout::Open));
        let (from, target) = (state.now[first], to(first));
        let alike = each.all(|i| state.now[i] == from && to(i) == target);
        if alike {
            if from != target {
                let whole = range == Range::whole(&state.tex);
                if pending.push(Change::new(&state.tex, from, target, (!whole).then_some(range))) {
                    waits.all();
                }
                range.each(mips, slices).for_each(|i| state.now[i] = target);
            }
            return;
        }
        for i in range.each(mips, slices) {
            let (from, to) = (state.now[i], to(i));
            if from != to {
                if pending.push(Change::new(&state.tex, from, to, Some(Range::one(i as u32, mips, slices)))) {
                    waits.all();
                }
                state.now[i] = to;
            }
        }
    }

    fn entry(&mut self, tex: &Arc<Tex>) -> &mut State {
        let in_place = self.in_place;
        self.states.entry(tex.id).or_insert_with(|| {
            tex.touch();
            let n = shape(tex).iter().product::<u32>() as usize;
            State { tex: tex.clone(), now: Layouts::home(n, in_place), want: Layouts::home(n, in_place), wrote: false, anew_planes: 0, deferred_planes: false, twin: Twin::default() }
        })
    }

    /// The engine says how a part of a texture is used from here on: shaders write it, or not. `now`: the change is due (a list of ours is
    /// being recorded, and it is no target the part becomes, which binding it sees to). Returns whether every subresource in `range` just
    /// transitioned out of [`Layout::Written`] to [`Layout::Home`] with a layout barrier (or a round-trip cancel that added a full wait).
    pub(crate) fn state(&mut self, tex: &Arc<Tex>, range: Range, written: bool, now: bool) -> bool {
        let to = if written && tex.written() { Layout::Written } else { Layout::Home };
        if to == Layout::Home && !self.states.contains_key(&tex.id) {
            return false;
        }
        let [mips, slices, _] = shape(tex);
        let state = self.entry(tex);
        range.each(mips, slices).for_each(|i| state.want[i] = to);
        if to == Layout::Home {
            let [first, count] = range.planes;
            let mask = (((1u32 << count) - 1) << first) as u8 & PLANES;
            state.anew_planes &= !mask;
            if !Self::is_owed(state) {
                state.deferred_planes = false;
            }
        }
        let defer = now
            && self.defer_twins
            && !self.compute
            && to == Layout::Written
            && matches!(tex.twins(), [Some(_), None])
            && range == Range::whole(tex)
            && self.states.get(&tex.id).is_some_and(|s| s.now.iter().all(|&l| l == Layout::Home));
        let defer_planes = now
            && self.defer_planes
            && !self.compute
            && to == Layout::Written
            && Self::is_deferrable_planes(tex)
            && self.states.get(&tex.id).is_some_and(|s| range.each(mips, slices).all(|i| s.now[i] == Layout::Home));
        let left_written = if defer {
            if !self.late {
                (self.late, self.twins) = (true, true);
            }
            self.owed = true;
            false
        } else if defer_planes {
            let state = self.states.get_mut(&tex.id).expect("just there");
            state.deferred_planes = true;
            self.owed_planes = true;
            false
        } else if now {
            let state = self.states.get_mut(&tex.id).expect("just there");
            let mut each = range.each(mips, slices);
            let all_written = to == Layout::Home && each.next().is_some_and(|first| state.now[first] == Layout::Written && each.all(|i| state.now[i] == Layout::Written));
            Self::turn(&mut self.pending, &mut self.waits, state, range, |_| to);
            all_written
        } else {
            if self.compute && to == Layout::Written {
                self.owed = true;
            }
            false
        };
        if self.owed_planes && to == Layout::Home {
            self.owed_planes = self.states.values().any(Self::is_owed_planes);
        }
        if self.bound.iter().any(|b| b.tex.id == tex.id) {
            self.settled = false;
        }
        left_written
    }

    /// Behind [`Self::state`] for the same part, which shaders write from here on: the engine says that what was in it is not needed any more
    /// (`DISCARD`), so nothing of it has to come along to a depth texture's twins. What they hold is as good as what is there: neither means anything.
    #[cfg(test)]
    pub(crate) fn anew(&mut self, tex: &Tex, range: Range) {
        self.anew_of(tex, range, true);
    }

    /// The same. `all`: of every depth texture ([`crate::engine::parts::DISCARDS`]); else of those with a stencil alone ([`TWIN_ANEW`]).
    pub(crate) fn anew_of(&mut self, tex: &Tex, range: Range, all: bool) {
        if tex.twins()[0].is_none() {
            return;
        }
        let of = [tex.title.mips.max(1), tex.title.slices()];
        let within = |r: Range| {
            let all: Vec<usize> = range.each(of[0], of[1]).collect();
            r.each(of[0], of[1]).all(|i| all.contains(&i))
        };
        // (With a second plane, a stencil's, the engine may write one of the two alone: then the other's old texels would come back with it. Those are copied, but
        // where it is counted which plane programs wrote: no other comes back then.)
        let two = tex.twins()[1].is_some();
        let both = two && self.both_anew && counted(tex);
        let is = |c: &Change| {
            c.id == tex.id
                && c.hands_over()
                && match (c.from, c.to) {
                    (_, Layout::Written) => if two { both } else { all },
                    (Layout::Written, Layout::Home) => all || both,
                    _ => false,
                }
        };
        for c in self.pending.changes[self.pending.batch..].iter_mut().filter(|c| is(c)) {
            c.anew |= within(c.range.unwrap_or_else(|| Range::whole(tex)));
        }
        if self.defer_planes
            && both
            && let Some(state) = self.states.get_mut(&tex.id)
        {
            for p in range.planes[0]..range.planes[0] + range.planes[1] {
                if let Some((&Layout::Home, &Layout::Written)) = state.now.get(p as usize).zip(state.want.get(p as usize)) {
                    state.anew_planes |= 1 << p;
                }
            }
        }
    }

    /// The next command writes `points` (across, down, slices) of these textures, by their numbers, from the first on. Where that is all of a depth texture,
    /// nothing has to come along to its twin. The engine does not say so, as with [`Self::anew`]; whoever calls this knows the program. Not for one with more
    /// levels, nor with a stencil, whose two planes have a twin each.
    pub(crate) fn made_whole(&mut self, these: &[u32], points: [u32; 3]) {
        for c in self.pending.changes.iter_mut().filter(|c| these.contains(&c.id) && c.to == Layout::Written && c.hands_over() && c.twins[1] == 0 && c.of[0] == 1) {
            c.anew |= self.states.get(&c.id).is_some_and(|s| {
                let size = [s.tex.title.width as u32, s.tex.title.height, c.of[1]];
                size.iter().zip(points).all(|(size, written)| written >= *size)
            });
        }
    }

    /// As [`Self::made_whole`], for a two-plane depth+stencil texture whose program unconditionally writes every pixel of both planes
    /// (`CS_GenerateMaterialMasks`, `MASKS_WHOLE`). Only skips the forward hand-over when the pending barrier transitions the whole single-mip
    /// two-plane texture into `Layout::Written` and `points` covers `[width, height, slices]`.
    pub(crate) fn made_whole_planes(&mut self, these: &[u32], points: [u32; 3]) {
        for c in self
            .pending
            .changes
            .iter_mut()
            .filter(|c| these.contains(&c.id) && c.to == Layout::Written && c.hands_over() && c.twins[1] != 0 && c.of[0] == 1 && c.range.is_none())
        {
            let whole = self.states.get(&c.id).is_some_and(|s| {
                let size = [s.tex.title.width as u32, s.tex.title.height, c.of[1]];
                size.iter().zip(points).all(|(size, written)| written >= *size)
            });
            if whole && !c.anew {
                c.anew = true;
                self.counts.masks_whole += 1;
            }
        }
    }

    /// The command that was to write these textures, by their numbers, is left out: what still waits to be a program's to write stays at home, and of a depth
    /// texture nothing is copied to its twin or back. Only where the change waits still and is the one there is; else all stays as it was said.
    pub(crate) fn stays_home(&mut self, these: &[u32]) {
        for id in these {
            let Some(state) = self.states.get_mut(id).filter(|s| s.now.len() == 1 && s.want[0] == Layout::Written) else { continue };
            let waits: Vec<_> = self.pending.changes.iter().filter(|c| c.id == *id).map(|c| (c.from, c.to)).collect();
            // (With `WRITTEN_LATE` it may be at home still, and nothing waits.)
            let there = match waits[..] {
                [] => state.now[0] != Layout::Home,
                [(Layout::Home, Layout::Written)] => false,
                _ => true,
            };
            if !there {
                self.pending.take_out(*id);
                (state.now[0], state.want[0]) = (Layout::Home, Layout::Home);
            }
        }
    }

    /// Textures just written on a concurrent compute queue (`sun_tiled_queue`) are already back at
    /// `Home` (`COMMON`) when that list ends: clear their `want` layout on the graphics tracker so
    /// the immediately following graphics list does not transition them into `Written` while the
    /// sixth queue is still executing.
    pub(crate) fn clear_wanted(&mut self, ids: &[u32]) {
        for id in ids {
            if let Some(state) = self.states.get_mut(id) {
                state.want.fill(Layout::Home);
                state.anew_planes = 0;
            }
        }
    }

    /// What was written before is seen by what comes, whatever either is.
    pub(crate) fn memory(&mut self) {
        self.waits.all();
    }

    /// What comes waits for this, and for no more.
    pub(crate) fn wait(&mut self, w: Wait) {
        self.waits.add(w);
    }

    /// Whether the currently bound targets are already in their required layouts.
    #[inline]
    pub(crate) fn targets_settled(&self) -> bool {
        self.settled
    }

    /// The next draw's targets. (Told again for every draw: nothing to do as long as they are the same and nothing moved them.)
    pub(crate) fn bind(&mut self, targets: &[Bound]) {
        let same = self.bound.len() == targets.len()
            && self.bound.iter().zip(targets).all(|(a, b)| a.tex.id == b.tex.id && a.range == b.range && a.layout == b.layout);
        if same && self.settled {
            return;
        }
        if !same {
            // What is no target any more goes back; what stays one keeps its layout.
            let mut before = std::mem::take(&mut self.bound);
            for b in before.iter().filter(|b| !targets.iter().any(|t| t.tex.id == b.tex.id && t.range == b.range)) {
                self.back(b);
            }
            if self.in_place {
                before.clear();
                before.extend_from_slice(targets);
                self.bound = before;
            } else {
                self.bound = targets.to_vec();
            }
        }
        for b in targets {
            self.entry(&b.tex);
            let state = self.states.get_mut(&b.tex.id).expect("just there");
            Self::turn(&mut self.pending, &mut self.waits, state, b.range, |_| b.layout);
        }
        self.settled = true;
    }

    /// Nothing is drawn into for now: targets go back to what the engine said of them.
    #[cfg(test)]
    pub(crate) fn unbind(&mut self) {
        for b in std::mem::take(&mut self.bound) {
            self.back(&b);
        }
        self.settled = false;
    }

    fn back(&mut self, b: &Bound) {
        if let Some(state) = self.states.get_mut(&b.tex.id) {
            let want = state.want.clone();
            Self::turn(&mut self.pending, &mut self.waits, state, b.range, |i| want[i]);
        }
    }

    /// A command of ours (a copy) takes the part at home; [`Self::after_visit`] says that it is over.
    pub(crate) fn visit(&mut self, tex: &Arc<Tex>, range: Range) {
        tex.touch();
        // (What is owed goes first: else the barriers in front of this very command would take the part from home again.)
        if self.owed {
            self.writes(None);
        }
        if let Some(state) = self.states.get_mut(&tex.id) {
            // (It may be copied into; deferred two-plane depth textures stay at home without a round-trip twin copy.)
            state.twin.held = true;
            state.anew_planes = 0;
            Self::turn(&mut self.pending, &mut self.waits, state, range, |_| Layout::Home);
        }
    }

    /// As [`Self::visit`], and into `COMMON` where the texture rests in the direct queue's own layout ([`Tex::near`]), for a library of another's.
    pub(crate) fn open(&mut self, tex: &Arc<Tex>) {
        if tex.near == Near::No {
            self.visit(tex, Range::whole(tex));
            return;
        }
        tex.touch();
        if self.owed {
            self.writes(None);
        }
        self.entry(tex);
        let state = self.states.get_mut(&tex.id).expect("just there");
        state.twin.held = true;
        state.anew_planes = 0;
        Self::turn(&mut self.pending, &mut self.waits, state, Range::whole(tex), |_| Layout::Open);
    }

    /// What was at home for a command goes back to what the engine said.
    pub(crate) fn after_visit(&mut self, tex: &Arc<Tex>, range: Range) {
        if let Some(state) = self.states.get_mut(&tex.id) {
            (state.twin.held, state.twin.alike) = (false, 0);
            let want = state.want.clone();
            Self::turn(&mut self.pending, &mut self.waits, state, range, |i| want[i]);
            if !Self::is_owed(state) {
                state.deferred_planes = false;
            }
        }
        if self.owed_planes {
            self.owed_planes = self.states.values().any(Self::is_owed_planes);
        }
        if self.bound.iter().any(|b| b.tex.id == tex.id) {
            self.settled = false;
        }
    }

    /// Returns a texture opened for an inline [`super::recorder::Recorder::aside`] pass to `Layout::Home`,
    /// clearing twin-held state without emitting an intermediate transition to `state.want`.
    pub(crate) fn after_visit_home(&mut self, tex: &Arc<Tex>, range: Range) {
        if let Some(state) = self.states.get_mut(&tex.id) {
            (state.twin.held, state.twin.alike) = (false, 0);
            Self::turn(&mut self.pending, &mut self.waits, state, range, |_| Layout::Home);
        }
        if self.bound.iter().any(|b| b.tex.id == tex.id) {
            self.settled = false;
        }
    }

    /// Hands over tracked segment state (`want`) from a widened `old` texture (now at `Layout::Home`)
    /// to its full-cast replacement `new` (freshly created at `Layout::Home`), transitioning `new` to
    /// any non-`Home` layout the engine declared for `old` so subsequent UAV writes never hit an invalid
    /// `COMMON` layout, and clearing `old`'s `want` and bound target entries.
    pub(crate) fn hand_over_widened(&mut self, old: &Arc<Tex>, new: &Arc<Tex>) {
        if self.bound.iter().any(|b| b.tex.id == old.id) {
            self.bound.retain(|b| b.tex.id != old.id);
            self.settled = false;
        }
        let Some(want) = self.states.get_mut(&old.id).map(|state| {
            let prev = state.want.clone();
            state.want.fill(Layout::Home);
            prev
        }) else {
            return;
        };
        if want.iter().all(|&l| l == Layout::Home) {
            return;
        }
        self.entry(new);
        let state = self.states.get_mut(&new.id).expect("just entered");
        let len = state.want.len().min(want.len());
        state.want[..len].copy_from_slice(&want[..len]);
        let whole = Range::whole(new);
        Self::turn(&mut self.pending, &mut self.waits, state, whole, |i| want[i.min(want.len() - 1)]);
    }

    /// Whether this list defers single-plane depth `Home -> Written` transitions for direct `CopyResource` ([`depth_copy_direct`]).
    pub(crate) fn defers_twins(&self) -> bool {
        self.defer_twins
    }

    /// Prepares a direct `CopyResource(dst, src)` at `Layout::Home` in place of `CS_DepthCopy`, keeping deferred
    /// single-plane depth textures at home so neither source nor destination performs twin hand-over copies.
    /// Returns `false` (leaving tracker state unchanged) if either texture is already in `Layout::Written` or has
    /// a pending twin hand-over, or if `dst` is bound as a target.
    pub(crate) fn prepare_direct_depth_copy(&mut self, src: &Arc<Tex>, dst: &Arc<Tex>) -> bool {
        if self.compute || self.bound.iter().any(|b| b.tex.id == dst.id) {
            return false;
        }
        for tex in [src, dst] {
            if self.states.get(&tex.id).is_some_and(|s| s.now.iter().any(|&l| l == Layout::Written))
                || self.pending.changes.iter().any(|c| c.id == tex.id && c.hands_over())
            {
                return false;
            }
        }
        src.touch();
        dst.touch();
        for tex in [src, dst] {
            if let Some(state) = self.states.get_mut(&tex.id)
                && state.now.iter().any(|&l| l != Layout::Home)
            {
                Self::turn(&mut self.pending, &mut self.waits, state, Range::whole(tex), |_| Layout::Home);
                if self.bound.iter().any(|b| b.tex.id == tex.id) {
                    self.settled = false;
                }
            }
        }
        if let Some(state) = self.states.get_mut(&dst.id) {
            state.twin.alike = 0;
        }
        if self.owes_late() {
            self.writes(Some(&[]));
        }
        self.writes_no_plane();
        self.memory();
        true
    }

    /// A list begins: whether it counts planes ([`Twin`]). What was known is forgotten where it does not, for then nobody writes down what becomes of it.
    fn begins_planes(&mut self, [planes, both_anew]: [bool; 2]) {
        if self.planes && !planes {
            self.nothing_is_alike();
        }
        (self.planes, self.both_anew, self.out, self.coming) = (planes, both_anew, false, None);
    }

    /// What was written into a list may never run: nothing is known of any depth texture and its twins.
    pub(crate) fn nothing_is_alike(&mut self) {
        self.states.values_mut().for_each(|s| {
            s.twin = Twin::default();
            s.anew_planes = 0;
            s.deferred_planes = false;
        });
    }

    /// Whether [`Self::writes_planes`] wants to be told of the next command: twins are programs' to write, or will be by the barriers in front of it.
    #[inline]
    pub(crate) fn watches_planes(&self) -> bool {
        self.planes && (self.out || self.pending.changes.iter().any(|c| c.to == Layout::Written && c.twins[0] != 0 && c.of == [1, 1]))
    }

    /// What the next command may write of depth textures' twins, by the textures' numbers and the bits of their planes, and nothing else; `None`: any. Said right
    /// in front of its barriers ([`Self::emit_said`]), and for that one command. (A command nobody says this of may write any.)
    pub(crate) fn writes_planes(&mut self, these: Option<Vec<(u32, u8)>>) {
        self.coming = these;
    }

    /// The same for one that writes through no view: a copy, a clear of targets.
    pub(crate) fn writes_no_plane(&mut self) {
        if self.owed_planes {
            self.told_planes = true;
        }
        if self.watches_planes() {
            self.coming = Some(Vec::new());
        }
    }

    /// The barriers in front of a command are in the list, and it is next: what it may write of twins is not what the textures have any more.
    fn planes_are_written(&mut self) {
        let coming = self.coming.take();
        if !self.out {
            return;
        }
        for state in self.states.values_mut().filter(|s| s.tex.twins()[0].is_some() && shape(&s.tex)[..2] == [1, 1]) {
            let out = state.now.iter().enumerate().filter(|(_, l)| **l == Layout::Written).fold(0u8, |all, (plane, _)| all | 1 << plane);
            let may = coming.as_ref().map_or(PLANES, |these| these.iter().filter(|(id, _)| *id == state.tex.id).fold(0u8, |all, (_, planes)| all | *planes));
            state.twin.written(out & may);
        }
    }

    /// A change goes into the list: which planes' texels have to go with it ([`Twin::goes`]).
    fn plane_by_plane(&mut self, c: &mut Change) {
        let Some(state) = self.states.get_mut(&c.id) else { return };
        if self.compute {
            if c.hands_over() {
                state.tex.handed_on_another_queue();
            }
            return;
        }
        if !self.planes || !counted(&state.tex) {
            return;
        }
        let planes = c.parts().planes[1];
        c.go = state.twin.goes(c);
        if c.hands_over() {
            if !c.anew {
                self.counts.alike += u64::from(planes.saturating_sub(c.go.count_ones()));
            }
            self.out = self.states.values().any(|s| s.tex.twins()[0].is_some() && counted(&s.tex) && s.now.contains(&Layout::Written));
        }
    }

    /// The list being recorded copies something into the texture.
    pub(crate) fn wrote(&mut self, tex: &Arc<Tex>) {
        if tex.in_place.is_some() {
            self.entry(tex).wrote = true;
        }
    }

    /// The textures the list may have written so far (since this was last asked) that the title's processor reads in place ([`Tex::in_place`]).
    pub(crate) fn written(&mut self) -> Vec<Arc<Tex>> {
        let read = |s: &mut State| (std::mem::take(&mut s.wrote) && s.tex.in_place.is_some()).then(|| s.tex.clone());
        self.states.values_mut().filter_map(read).collect()
    }

    /// A list for a compute queue begins. What the engine said of textures in this segment holds for it too, but what shaders write stays at home until a
    /// command of this list may write it: the list before may have ended at a word, and who waited for that on another queue reads the texture there.
    pub(crate) fn enter_of_compute(&mut self) {
        (self.compute, self.late, self.twins, self.defer_twins, self.defer_planes, self.owed_planes, self.told_planes) = (true, false, false, false, false, false, false);
        self.states.values_mut().for_each(|s| s.deferred_planes = false);
        self.begins_planes([false; 2]);
        self.leaving = false;
        self.waits.all();
        self.settled = false;
        debug_assert!(self.pending.changes.is_empty());
        (self.owed, self.told) = (self.states.values().any(|s| s.now != s.want), false);
    }

    /// Whether [`Self::writes`] wants to be told of the next command.
    pub(crate) fn owes(&self) -> bool {
        self.owed
    }

    /// The same in a list for the graphics queue ([`WRITTEN_LATE`]): there draws and clears are asked too.
    pub(crate) fn owes_late(&self) -> bool {
        self.late && self.owed
    }

    /// Whether what stayed is depth textures alone ([`twins_late`]): then each command is asked which textures it writes, as with `WRITTEN_NAMED`.
    pub(crate) fn owes_twins(&self) -> bool {
        self.twins && self.owed
    }

    /// Whether any single-mip, single-slice two-plane depth texture has a plane that shaders are to write still at home ([`TWIN_PLANES_LATE`]).
    #[inline]
    pub(crate) fn owes_planes(&self) -> bool {
        self.owed_planes
    }

    fn is_deferrable_planes(tex: &Tex) -> bool {
        matches!(tex.twins(), [Some(_), Some(_)]) && counted(tex)
    }

    fn is_owed_planes(state: &State) -> bool {
        state.deferred_planes && Self::is_owed(state)
    }

    fn owed_plane_count(state: &State) -> u64 {
        state.now.iter().zip(state.want.iter()).filter(|&(now, want)| *now == Layout::Home && *want == Layout::Written).count() as u64
    }

    /// Transitions only the owed planes of deferred two-plane depth textures that the next command may write (`these`: `(tex_id, plane_mask)` pairs;
    /// `None`: any). Fails closed on `None` by moving every owed plane of every deferred two-plane depth texture out of home.
    pub(crate) fn writes_planes_late(&mut self, these: Option<&[(u32, u8)]>) {
        if !self.owed_planes {
            return;
        }
        self.told_planes = true;
        let mut still_owed = false;
        for state in self.states.values_mut().filter(|s| Self::is_owed_planes(s)) {
            let mask = match these {
                Some(list) => list.iter().filter(|(id, _)| *id == state.tex.id).fold(0u8, |all, (_, planes)| all | *planes),
                None => PLANES,
            };
            let to_move = [0usize, 1].into_iter().fold(0u8, |m, p| {
                if (mask >> p) & 1 != 0 && state.now[p] == Layout::Home && state.want[p] == Layout::Written {
                    m | (1 << p)
                } else {
                    m
                }
            });
            if to_move != 0 {
                let range = match to_move {
                    PLANES => Range::whole(&state.tex),
                    1 => Range { mips: [0, 1], slices: [0, 1], planes: [0, 1] },
                    _ => Range { mips: [0, 1], slices: [0, 1], planes: [1, 1] },
                };
                self.counts.entered += 1;
                Self::turn(&mut self.pending, &mut self.waits, state, range, |_| Layout::Written);
                if state.anew_planes & to_move == to_move {
                    for c in self.pending.changes[self.pending.batch..].iter_mut().rev() {
                        if c.id == state.tex.id && c.to == Layout::Written && c.hands_over() {
                            c.anew = true;
                            break;
                        }
                    }
                }
                state.anew_planes &= !to_move;
            }
            if Self::is_owed(state) {
                still_owed = true;
            } else {
                state.deferred_planes = false;
            }
        }
        self.owed_planes = still_owed;
    }

    /// The list is one of our own, which has what it uses at home ([`super::recorder::Recorder::aside`]) and touches nothing else: what shaders are to write
    /// stays at home through it ([`WRITTEN_LATE`]).
    pub(crate) fn writes_nothing_of_the_engines(&mut self) {
        if self.owes_late() {
            self.counts.stayed += self.states.values().filter(|s| !s.deferred_planes && Self::is_owed(s)).count() as u64;
            self.owed = false;
        }
        if self.owed_planes {
            for state in self.states.values_mut().filter(|s| s.deferred_planes) {
                self.counts.stayed_planes += Self::owed_plane_count(state);
                state.deferred_planes = false;
            }
            self.owed_planes = false;
        }
    }

    /// The next command may write these textures, by their numbers, and no others; `None`: any. (A command nobody says this of may write any.)
    pub(crate) fn writes(&mut self, these: Option<&[u32]>) {
        if !self.owed {
            return;
        }
        if self.late {
            self.writes_late(these);
            return;
        }
        (self.owed, self.told) = (false, true);
        for state in self.states.values_mut().filter(|s| s.now != s.want) {
            if these.is_some_and(|these| !these.contains(&state.tex.id)) {
                self.owed = true;
                continue;
            }
            self.counts.entered += 1;
            let (whole, want) = (Range::whole(&state.tex), state.want.clone());
            Self::turn(&mut self.pending, &mut self.waits, state, whole, |i| want[i]);
        }
    }

    /// A list begins: what the engine said of textures in this segment holds for it too. `waited`: whatever runs in front of it in the same call ends
    /// with a wait for everything ([`Self::leave`]), so this one needs none.
    pub(crate) fn enter(&mut self, waited: bool) {
        debug_assert!(self.pending.changes.is_empty());
        self.enter_states(waited);
    }

    /// Re-arms per-list deferred-write and state tracking after an inline [`super::recorder::Recorder::aside`]
    /// pass left textures at `Layout::Home` with pending `Open -> Home` transitions and `waits.all()` already queued.
    pub(crate) fn reenter_after_aside(&mut self) {
        self.enter_states(true);
    }

    fn enter_states(&mut self, waited: bool) {
        (self.compute, self.owed, self.told, self.defer_twins, self.defer_planes, self.owed_planes, self.told_planes) =
            (false, false, false, depth_copy_direct(), twin_planes_late(), false, false);
        // (Asked once for each list, as the next.)
        self.begins_planes(twin_planes());
        self.leaving = false;
        if !waited {
            self.waits.all();
        }
        self.settled = false;
        // (Asked once for each list: a list is written in one form from its beginning to its end, so the part can take turns.)
        (self.late, self.twins) = (written_late(), false);
        if self.late {
            let defer_planes = self.defer_planes;
            for state in self.states.values_mut() {
                state.deferred_planes = false;
                if defer_planes && Self::is_deferrable_planes(&state.tex) && Self::is_owed(state) {
                    state.deferred_planes = true;
                    self.owed_planes = true;
                } else if state.want.iter().any(|w| *w != Layout::Home) {
                    self.owed = true;
                }
            }
            return;
        }
        let twins_stay = twins_late();
        let defer_planes = self.defer_planes;
        for state in self.states.values_mut() {
            state.deferred_planes = false;
            if state.want.iter().any(|w| *w != Layout::Home) {
                if twins_stay && matches!(state.tex.twins(), [Some(_), None]) && state.want.iter().all(|w| *w == Layout::Written) {
                    (self.late, self.twins, self.owed) = (true, true, true);
                    continue;
                }
                if defer_planes && Self::is_deferrable_planes(&state.tex) && state.want.iter().all(|w| *w == Layout::Written) {
                    state.deferred_planes = true;
                    self.owed_planes = true;
                    continue;
                }
                self.counts.entered += 1;
                let (whole, want) = (Range::whole(&state.tex), state.want.clone());
                Self::turn(&mut self.pending, &mut self.waits, state, whole, |i| want[i]);
            }
        }
    }

    /// Whether a part of the texture that shaders are to write is at home still.
    fn is_owed(state: &State) -> bool {
        state.now.iter().zip(state.want.iter()).any(|(now, want)| *now == Layout::Home && *want == Layout::Written)
    }

    /// [`Self::writes`] in a list for the graphics queue that began with what shaders write at home ([`WRITTEN_LATE`]). The first command that may write one
    /// of those textures takes all of them there, in the one call a list's beginning had for it: so no list has more calls with barriers than it had. (That
    /// call now stands in front of that command, which waits for what the list did before it; the beginning had nothing to wait for.) A command that can
    /// write none of them (a draw or a clear without views that shaders write through, a copy of bytes, a dispatch that writes buffers or other textures)
    /// leaves them at home, and a list of such commands alone never moves them: each was two changes of a layout, there and back, for nothing. What is a
    /// target or depth just now is not touched: it goes to what the engine said of it when it is bound no more ([`Self::back`]).
    fn writes_late(&mut self, these: Option<&[u32]>) {
        self.told = true;
        let regular = |s: &State| !s.deferred_planes && Self::is_owed(s);
        if let Some(these) = these
            && !these.iter().any(|id| self.states.get(id).is_some_and(regular))
        {
            return;
        }
        self.owed = false;
        let alone = these.filter(|_| self.twins);
        for state in self.states.values_mut().filter(|s| regular(s)) {
            // (Of depth textures each goes for its own writer: with the others' texels nothing would be won.)
            if alone.is_some_and(|these| !these.contains(&state.tex.id)) {
                self.owed = true;
                continue;
            }
            self.counts.entered += 1;
            let (whole, now, want) = (Range::whole(&state.tex), state.now.clone(), state.want.clone());
            Self::turn(&mut self.pending, &mut self.waits, state, whole, |i| if now[i] == Layout::Home { want[i] } else { now[i] });
        }
    }

    /// A list ends: everything goes home. Its [`Self::written`].
    pub(crate) fn leave(&mut self) -> Vec<Arc<Tex>> {
        let written = self.written();
        if self.late && self.owed {
            self.counts.stayed += self.states.values().filter(|s| !s.deferred_planes && Self::is_owed(s)).count() as u64;
        }
        if self.owed_planes {
            self.counts.stayed_planes += self.states.values().filter(|s| s.deferred_planes).map(Self::owed_plane_count).sum::<u64>();
        }
        // (What is at home still stays there.)
        self.owed = false;
        self.owed_planes = false;
        self.told_planes = false;
        self.leaving = true;
        self.bound.clear();
        self.settled = false;
        self.waits.all();
        for state in self.states.values_mut() {
            state.anew_planes = 0;
            state.deferred_planes = false;
            if self.in_place && state.now.iter().all(|&l| l == Layout::Home) {
                continue;
            }
            let whole = Range::whole(&state.tex);
            Self::turn(&mut self.pending, &mut self.waits, state, whole, |_| Layout::Home);
        }
        written
    }

    /// Nothing recorded in the list is worth running: it is as if it had not begun (nothing was sent, everything is at home).
    pub(crate) fn forget(&mut self) {
        self.leaving = false;
        self.owed_planes = false;
        self.told_planes = false;
        self.pending.clear();
        self.waits.clear();
        self.nothing_is_alike();
    }

    /// The textures that left home in this segment.
    pub(crate) fn seen(&self) -> Vec<Arc<Tex>> {
        self.states.values().map(|s| s.tex.clone()).collect()
    }

    /// A segment of the engine's ended (no list is open): it says anew what it wants of a texture from here on.
    pub(crate) fn segment(&mut self) {
        debug_assert!(self.states.values().all(|s| s.now.iter().all(|l| *l == Layout::Home)));
        self.states.clear();
    }

    /// Whether a texture is written by shaders as far as the engine said (for the log).
    #[cfg(test)]
    pub(crate) fn layout(&self, tex: &Tex, subresource: usize) -> Layout {
        self.states.get(&tex.id).map_or(Layout::Home, |s| s.now[subresource])
    }

    /// No command has seen a layout between two changes that wait. So of a texture that changes only the way from the first to the last counts, in as few
    /// parts as there can be, and none has to wait for another: one call does for all. (A part that went to and fro has no barrier left, but what
    /// was written before it must still be seen.) Where a depth texture's twins take over or give back, texels are copied on the way, and all stays
    /// as it was said.
    fn settle(&mut self) {
        let Pending { changes, batch, before } = &mut self.pending;
        if changes.len() < 2 {
            // (The rest of its batch may have gone to and fro.)
            *batch = 0;
            before.clear();
            return;
        }
        if changes.iter().any(Change::hands_over) {
            return;
        }
        let (all, mut fro) = (std::mem::take(changes), false);
        for (i, c) in all.iter().enumerate() {
            if all[..i].iter().any(|o| o.id == c.id) {
                continue;
            }
            if !all[i + 1..].iter().any(|o| o.id == c.id) {
                changes.push(*c);
                continue;
            }
            let state = self.states.get_mut(&c.id).expect("a texture with a change that waits has a state");
            let whole = Range::whole(&state.tex);
            let of = |o: &Change| o.range.unwrap_or(whole).each(c.of[0], c.of[1]);
            self.last.clear();
            self.last.extend_from_slice(&state.now);
            // (Backwards: each part to where it was before.)
            for o in all.iter().rev().filter(|o| o.id == c.id) {
                of(o).for_each(|i| state.now[i] = o.from);
            }
            fro |= all.iter().filter(|o| o.id == c.id).any(|o| of(o).any(|i| state.now[i] == self.last[i]));
            parts(c.of, &state.now, &self.last, |from, to, range| changes.push(Change::new(&state.tex, from, to, range)));
            state.now.copy_from_slice(&self.last);
        }
        *batch = 0;
        before.clear();
        if fro {
            self.waits.all();
        }
    }

    /// Puts the barriers that wait into the list, in front of a command of our own: what the engine says waits for what does not speak of that.
    pub(crate) fn emit(&mut self, list: &ID3D12GraphicsCommandList7) {
        if !self.waits.none() {
            self.waits.all();
        }
        self.emit_said(list);
    }

    /// The same in front of a command of the engine's: what waits is what it said.
    pub(crate) fn emit_said(&mut self, list: &ID3D12GraphicsCommandList7) {
        self.emit_changes(list);
        self.planes_are_written();
    }

    fn emit_changes(&mut self, list: &ID3D12GraphicsCommandList7) {
        let as_list_ended = std::mem::take(&mut self.leaving);
        if !std::mem::take(&mut self.told) {
            self.writes(None);
            self.told = false;
        }
        if !std::mem::take(&mut self.told_planes) {
            self.writes_planes_late(None);
            self.told_planes = false;
        }
        if self.pending.changes.is_empty() {
            if !self.waits.none() {
                self.counts.emitted += u64::from(put(list, self.compute, &self.waits, &mut self.globals, &[], self.in_place));
                self.waits.clear();
            }
            self.pending.clear();
            return;
        }
        if FEWER_CHANGES.on() {
            self.settle();
        }
        let mut changes = std::mem::take(&mut self.pending.changes);
        let mut starts = std::mem::take(&mut self.pending.before);
        starts.push(self.pending.batch);
        let mut before = std::mem::take(&mut self.before);
        let mut after = std::mem::take(&mut self.after);
        for (n, &from) in starts.iter().enumerate() {
            let end = starts.get(n + 1).copied().unwrap_or(changes.len());
            if self.planes || self.compute {
                changes[from..end].iter_mut().for_each(|c| self.plane_by_plane(c));
            }
            let of = &changes[from..end];
            // What hands texels to twins or back has the copy between two barriers: both sides at home, then where they go.
            // Aliased placed textures switching heap owners also flush outgoing work before their UNDEFINED -> target + DISCARD barrier.
            before.clear();
            after.clear();
            let mut alias_switch = false;
            for c in of {
                if self.ledger
                    && let Some(state) = self.states.get(&c.id)
                {
                    let (title, [mips, slices]) = (&state.tex.title, c.of);
                    let (mips, slices) = c.range.map_or(([0, mips], slices), |r| (r.mips, r.slices[1]));
                    super::layout_ledger::change(state.tex.flags, (title.width, title.height), mips, slices, c.from, c.to, c.near, as_list_ended);
                }
                if matches!(c.to, Layout::Target | Layout::Depth | Layout::Written)
                    && let Some(state) = self.states.get(&c.id)
                {
                    state.tex.mark_written();
                }
                if !c.hands_over() {
                    if let Some(slot) = self.states.get(&c.id).and_then(|s| s.tex.alias_slot.as_ref()) {
                        let writes = matches!(c.to, Layout::Target | Layout::Depth | Layout::Written);
                        if writes && slot.activate(c.id) {
                            let (_, tex_b) = super::alias::activation_barriers(c.resource, c.near, c.to);
                            after.push(tex_b);
                            alias_switch = true;
                            continue;
                        } else if !writes && !slot.is_active(c.id) {
                            slot.activate(c.id);
                            let (_, tex_b) = super::alias::activation_barriers(c.resource, c.near, c.to);
                            after.push(tex_b);
                            alias_switch = true;
                            continue;
                        }
                    }
                    before.push(barrier(c.resource, c.near, c.from, c.to, c.range));
                    continue;
                }
                match (c.from, c.to) {
                    (Layout::Written, to) => {
                        before.extend(c.of_twins(Layout::Written, Layout::Home));
                        if to != Layout::Home {
                            after.push(barrier(c.resource, c.near, Layout::Home, to, c.range));
                        }
                    }
                    (from, _) => {
                        if from != Layout::Home {
                            before.push(barrier(c.resource, c.near, from, Layout::Home, c.range));
                        }
                        after.extend(c.of_twins(Layout::Home, Layout::Written));
                    }
                }
            }
            let hands = of.iter().filter(|c| c.copies()).count() as u64;
            self.counts.anew += of.iter().filter(|c| c.anew).count() as u64;
            if self.compute {
                for_compute(&mut before);
                for_compute(&mut after);
            }
            if hands != 0 {
                self.waits.all();
            } else if !alias_switch {
                before.append(&mut after);
            }
            self.counts.emitted += u64::from(put(list, self.compute, &self.waits, &mut self.globals, &before, self.in_place));
            self.waits.clear();
            if hands != 0 {
                of.iter().filter(|c| c.copies()).for_each(|c| hand_over(list, c));
                self.counts.handed += hands;
                self.waits.all();
                self.counts.emitted += u64::from(put(list, self.compute, &self.waits, &mut self.globals, &after, self.in_place));
                self.waits.clear();
            } else if alias_switch && !after.is_empty() {
                // Full unstripped SYNC_ALL global barrier + UNDEFINED -> target + DISCARD texture barriers per D3D12 Enhanced Barriers aliasing spec.
                let global = D3D12_GLOBAL_BARRIER {
                    SyncBefore: D3D12_BARRIER_SYNC_ALL,
                    SyncAfter: D3D12_BARRIER_SYNC_ALL,
                    AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
                    AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
                };
                let groups = [
                    D3D12_BARRIER_GROUP {
                        Type: D3D12_BARRIER_TYPE_GLOBAL,
                        NumBarriers: 1,
                        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &global },
                    },
                    D3D12_BARRIER_GROUP {
                        Type: D3D12_BARRIER_TYPE_TEXTURE,
                        NumBarriers: after.len() as u32,
                        Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: after.as_ptr() },
                    },
                ];
                // SAFETY: `global` and `after` live for the call; textures live in `self.states`.
                unsafe { list.Barrier(&groups) };
                self.counts.emitted += 1;
            }
        }
        self.before = before;
        self.after = after;
        self.counts.textures += changes.len() as u64;
        // (Their room is used again.)
        (self.pending.changes, self.pending.before) = (changes, starts);
        self.pending.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;
    use crate::render::textures::{Shape, Textures};

    fn texture(textures: &Textures, mips: u32, slices: u32, format: u32, flags: u32) -> Arc<Tex> {
        Arc::new(textures.make(Shape { dimension: 3, width: 64, height: 64, depth: slices, mips, format, samples: 1, flags }).expect("a texture"))
    }

    #[test]
    fn on_a_compute_queue_no_stage_that_draws_is_waited_for() {
        for (from, to) in [(Layout::Home, Layout::Written), (Layout::Written, Layout::Home)] {
            let asked = barrier(0, Near::No, from, to, None);
            let mut b = [barrier(0, Near::No, from, to, None)];
            for_compute(&mut b);
            let [b] = b;
            for (asked, is, layout) in [(asked.SyncBefore, b.SyncBefore, from), (asked.SyncAfter, b.SyncAfter, to)] {
                if layout == Layout::Home {
                    assert_eq!(is, asked, "everything, as before");
                } else {
                    assert_eq!(is.0, D3D12_BARRIER_SYNC_COMPUTE_SHADING.0 | D3D12_BARRIER_SYNC_CLEAR_UNORDERED_ACCESS_VIEW.0);
                }
            }
            assert_eq!((b.AccessBefore, b.AccessAfter, b.LayoutBefore, b.LayoutAfter), (asked.AccessBefore, asked.AccessAfter, asked.LayoutBefore, asked.LayoutAfter));
        }
        let mut t = Tracker::default();
        t.enter_of_compute();
        assert!(t.compute);
        t.enter(false);
        assert!(!t.compute);
    }

    #[test]
    fn the_engines_short_ranges_and_barriers_name_the_same_parts() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let t = texture(&textures, 5, 3, 28, TARGET);
        let r = |mips, slices, planes| Range { mips, slices, planes };
        assert_eq!(Range::of_engine([0xffff, 0xffff, 0xffff], &t), r([0, 5], [0, 3], [0, 1]));
        // Level 2 to 3 of slice 1.
        assert_eq!(Range::of_engine([2 | 1 << 5, 2 | 1 << 5, 0x5003], &t), r([2, 2], [1, 1], [0, 1]));
        assert_eq!(Range::of_barrier([2, 2, 1, 1, 0, 1], &t), r([2, 2], [1, 1], [0, 1]));
        assert_eq!(Range::of_barrier([u32::MAX, 0, 0, 0, 0, 0], &t), Range::whole(&t));
        assert_eq!(Range::of_barrier([7, 0, 0, 0, 0, 0], &t), r([2, 1], [1, 1], [0, 1]));
        // Past the end: what there is of it.
        assert_eq!(Range::of_barrier([4, 9, 2, 9, 0, 9], &t), r([4, 1], [2, 1], [0, 1]));
        assert_eq!(r([1, 2], [1, 2], [0, 1]).each(5, 3).collect::<Vec<_>>(), [6, 7, 11, 12]);
    }

    /// Goes through what a frame does to textures; the debug layer checks every barrier against the ones before it.
    #[test]
    fn textures_leave_home_and_come_back_with_barriers_the_card_takes() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let colour = texture(&textures, 4, 2, 28, TARGET | UNORDERED);
        let other = texture(&textures, 1, 1, 10, TARGET);
        let depth = texture(&textures, 1, 1, 45, DEPTH);
        let mut t = Tracker::default();
        let target = |tex: &Arc<Tex>, range, layout| Bound { tex: tex.clone(), range, layout };
        let level = |m| Range { mips: [m, 1], slices: [0, 1], planes: [0, 1] };
        let work = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        // (Whatever changed several times goes in one call: [`Tracker::settle`].)
        for calls in [2, 2] {
            t.enter(false);
            gpu.run(|l| {
                // (A list of barriers alone is something the debug layer remarks on.)
                // SAFETY: a buffer of ours that outlives the run.
                unsafe { l.WriteBufferImmediate(1, &D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: work.GetGPUVirtualAddress(), Value: 1 }, None) };
                // Shaders write two levels, one is then drawn into and back.
                t.state(&colour, Range { mips: [1, 2], slices: [0, 2], planes: [0, 1] }, true, true);
                t.emit(l);
                assert_eq!((t.layout(&colour, 0), t.layout(&colour, 1), t.layout(&colour, 6)), (Layout::Home, Layout::Written, Layout::Written));
                let planes = |p| Range { mips: [0, 1], slices: [0, 1], planes: [p, 1] };
                let first = [target(&colour, level(1), Layout::Target), target(&depth, planes(0), Layout::DepthRead), target(&depth, planes(1), Layout::Depth)];
                t.bind(&first);
                t.emit(l);
                let before = t.counts.textures;
                t.bind(&first);
                t.emit(l);
                assert_eq!((t.counts.textures, t.layout(&colour, 1)), (before, Layout::Target), "the same targets again cost nothing");
                // The engine reads the level while it is still bound; the next draw takes it back.
                t.state(&colour, level(1), false, true);
                t.emit(l);
                assert_eq!(t.layout(&colour, 1), Layout::Home);
                t.bind(&first);
                t.emit(l);
                assert_eq!(t.layout(&colour, 1), Layout::Target);
                // Another target: the first goes to what was said last, depth stays.
                t.bind(&[target(&other, Range::whole(&other), Layout::Target), first[1].clone(), first[2].clone()]);
                t.emit(l);
                assert_eq!((t.layout(&colour, 1), t.layout(&colour, 2), t.layout(&depth, 0)), (Layout::Home, Layout::Written, Layout::DepthRead));
                t.unbind();
                t.emit(l);
                assert_eq!((t.layout(&other, 0), t.layout(&depth, 1)), (Layout::Home, Layout::Home));
                // Changed twice before a command: one barrier where it is the same part, two calls where it is not.
                let before = (t.counts.emitted, t.counts.textures);
                t.state(&colour, level(2), false, true);
                t.bind(&[target(&colour, level(2), Layout::Target)]);
                t.emit(l);
                assert_eq!((t.counts.emitted - before.0, t.counts.textures - before.1), (1, 1));
                t.unbind();
                t.state(&colour, Range { mips: [1, 3], slices: [0, 1], planes: [0, 1] }, true, true);
                t.visit(&colour, level(2));
                t.emit(l);
                assert_eq!((t.counts.emitted - before.0, t.layout(&colour, 2), t.layout(&colour, 3)), (calls, Layout::Home, Layout::Written));
                t.after_visit(&colour, level(2));
                t.emit(l);
                assert_eq!(t.layout(&colour, 2), Layout::Written);
                t.leave();
                t.emit(l);
            });
            assert!((0..8).all(|i| t.layout(&colour, i) == Layout::Home), "everything is home at the end of a list");
        }
        // The second list began with what shaders write; a new segment does not.
        assert_eq!(t.counts.entered, 1);
        t.segment();
        t.enter(false);
        assert!(t.pending.changes.is_empty() && !t.waits.none());
        // Without a list only the wish is noted.
        t.state(&colour, level(3), true, false);
        assert!(t.pending.changes.is_empty());
        t.enter(false);
        assert_eq!(t.pending.changes.len(), 1);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    /// What stands in front of one command, given to a card that keeps count: every barrier must begin with the layout the part has, and no part may be in
    /// two barriers of one call.
    fn given(t: &mut Tracker, has: &mut Map<u32, Vec<Layout>>, tex: &[Arc<Tex>]) -> usize {
        let p = &t.pending;
        let mut starts = p.before.clone();
        starts.push(p.batch);
        starts.push(p.changes.len());
        for call in starts.windows(2) {
            let mut seen = Vec::new();
            for c in &p.changes[call[0]..call[1]] {
                let of = tex.iter().find(|t| t.id == c.id).expect("one of ours");
                let has = has.get_mut(&c.id).expect("one of ours");
                for i in c.range.unwrap_or(Range::whole(of)).each(c.of[0], c.of[1]) {
                    assert_eq!(has[i], c.from, "part {i} of {}", c.id);
                    assert!(!seen.contains(&(c.id, i)), "part {i} of {} twice in one call", c.id);
                    seen.push((c.id, i));
                    has[i] = c.to;
                }
            }
        }
        let calls = starts.len() - 1;
        t.pending.clear();
        calls
    }

    /// Long sequences of what the engine says and binds and what copies visit, told to two trackers: one settles, the other gives every step. Both end each
    /// part where the other does and in the layout the tracker thinks it has; the first takes one call, and it waits for everything wherever the
    /// other does.
    #[test]
    fn what_is_settled_ends_where_every_step_ends() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let tex = [texture(&textures, 4, 3, 28, TARGET | UNORDERED), texture(&textures, 1, 1, 28, TARGET | UNORDERED), texture(&textures, 3, 2, 45, DEPTH)];
        let mut n = 0x9e37_79b9_7f4a_7c15_u64;
        let mut any = |of: u32| {
            n ^= n << 13;
            n ^= n >> 7;
            n ^= n << 17;
            (n >> 33) as u32 % of
        };
        let (mut t, mut has) = ([Tracker::default(), Tracker::default()], [Map::default(), Map::default()]);
        for has in &mut has {
            tex.iter().for_each(|t| drop(has.insert(t.id, vec![Layout::Home; shape(t).iter().product::<u32>() as usize])));
        }
        let (mut fewer, mut open) = (0, false);
        for _ in 0..4000 {
            if !open {
                t.iter_mut().for_each(|t| t.enter(true));
                open = true;
            }
            for _ in 0..any(12) {
                let which = any(3) as usize;
                let of = &tex[which];
                let [m, s, p] = shape(of);
                let run = |of: u32, any: &mut dyn FnMut(u32) -> u32| {
                    let first = any(of);
                    [first, 1 + any(of - first)]
                };
                let range = Range { mips: run(m, &mut any), slices: run(s, &mut any), planes: run(p, &mut any) };
                match any(4) {
                    0 | 1 => {
                        let written = any(2) == 0;
                        t.iter_mut().for_each(|t| {
                            t.state(of, range, written, true);
                        });
                    }
                    2 => {
                        let layout = if which == 2 { [Layout::Depth, Layout::DepthRead][any(2) as usize] } else { Layout::Target };
                        let one = Bound { tex: of.clone(), range: Range { mips: [range.mips[0], 1], ..range }, layout };
                        t.iter_mut().for_each(|t| t.bind(std::slice::from_ref(&one)));
                    }
                    _ => t.iter_mut().for_each(|t| t.visit(of, range)),
                }
            }
            if any(8) == 0 {
                t.iter_mut().for_each(|t| drop(t.leave()));
                open = false;
            }
            let [settled, each] = &mut t;
            settled.settle();
            assert!(each.waits.none() || !settled.waits.none(), "a wait is lost");
            let calls = [given(settled, &mut has[0], &tex), given(each, &mut has[1], &tex)];
            assert_eq!(calls[0], 1);
            fewer += calls[1] - calls[0];
            for (t, has) in t.iter_mut().zip(&has) {
                t.waits.clear();
                for of in &tex {
                    let now = &has[&of.id];
                    assert!((0..now.len()).all(|i| t.layout(of, i) == now[i]) && (open || now.iter().all(|l| *l == Layout::Home)));
                }
            }
            assert_eq!(has[0], has[1]);
        }
        assert!(fewer > 500, "only {fewer} calls fewer: the sequences are too tame");
    }

    /// The card takes every wait that can come of what the engine may say, alone and several at once: a list with one it does not take does not close.
    #[test]
    fn the_card_takes_every_wait_there_can_be() {
        let Some(gpu) = Gpu::get() else { return };
        let bits = [0x1u32, 0x4, 0x8, 0x10, 0x20, 0x40, 0x80, 0x200, 0x400, 0x800, 0x1000, 0x90, 0x880, 0x18];
        let accesses = [0u32, 0x1, 0x2, 0x4, 0x8, 0x10, 0x20, 0x40, 0x80, 0x200, 0x400, 0x800, 0x1000, 0x2000, 0x1_0000, 0x8000_0000, 0x90, 0xc00, 0x60];
        let mut all: Vec<Wait> = Vec::new();
        for s in bits.iter().flat_map(|&a| bits.map(|b| [a, b])) {
            for a in accesses.iter().flat_map(|&a| accesses.map(|b| [a, b])) {
                all.extend(Wait::said(s, a).filter(|w| !all.contains(w)).as_slice());
            }
        }
        assert!(all.len() > 500, "{}", all.len());
        let work = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let (mut globals, mut waits) = (Vec::new(), Waits::default());
        for each in [1, 3, 7] {
            gpu.run(|l| {
                for some in all.chunks(each) {
                    some.iter().for_each(|w| waits.add(*w));
                    assert!(put(l, false, &waits, &mut globals, &[], false));
                    waits.clear();
                    // (Something for them to stand between.)
                    // SAFETY: a buffer of ours that outlives the run.
                    unsafe { l.WriteBufferImmediate(1, &D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: work.GetGPUVirtualAddress(), Value: 1 }, None) };
                }
            });
        }
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    /// The same way there and back, with the targets left out of what everything waits for: the card takes it, and what was drawn is seen by who reads it.
    #[test]
    fn the_card_takes_waits_without_the_targets() {
        let Some(gpu) = Gpu::get() else { return };
        TEST_TARGETS_OUT.set(true);
        let textures = Textures::new(&gpu.device).expect("textures");
        let (colour, depth) = (texture(&textures, 1, 1, 28, TARGET | UNORDERED), texture(&textures, 1, 1, 45, DEPTH));
        let work = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        for compute in [false, true] {
            // (The list is one for graphics either way: only what is written into it differs.)
            let mut t = Tracker::default();
            gpu.run(|l| {
                let something = || {
                    // SAFETY: a buffer of ours that outlives the run.
                    unsafe { l.WriteBufferImmediate(1, &D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: work.GetGPUVirtualAddress(), Value: 1 }, None) };
                };
                if compute { t.enter_of_compute() } else { t.enter(false) }
                t.emit(l);
                something();
                t.state(&colour, Range::whole(&colour), true, true);
                t.emit(l);
                something();
                if !compute {
                    t.bind(&[Bound { tex: colour.clone(), range: Range::whole(&colour), layout: Layout::Target }, Bound { tex: depth.clone(), range: Range::whole(&depth), layout: Layout::Depth }]);
                    t.emit(l);
                    something();
                }
                t.visit(&colour, Range::whole(&colour));
                t.memory();
                t.emit(l);
                something();
                t.after_visit(&colour, Range::whole(&colour));
                t.leave();
                t.emit(l);
                assert_eq!((t.layout(&colour, 0), t.layout(&depth, 0)), (Layout::Home, Layout::Home));
            });
        }
        TEST_TARGETS_OUT.set(false);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    /// On a card with little memory a depth texture gets its twins as shaders are first to write it, which can be behind a change that still waits.
    #[test]
    fn a_change_that_waits_learns_of_twins_made_meanwhile() {
        let change = |twins, from, to| Change { id: 1, resource: 0x10, near: Near::No, twins, of: [1, 1], from, to, range: None, anew: false, go: PLANES };
        for (first, then) in [(Layout::Home, Layout::Written), (Layout::Depth, Layout::Written)] {
            let mut waits = Pending::default();
            assert!(!waits.push(change([0; 2], Layout::Target, first)));
            assert!(!waits.push(change([0x20, 0x30], first, then)));
            let [c] = waits.changes[..] else { panic!("one change") };
            assert_eq!((c.from, c.to, c.twins), (Layout::Target, Layout::Written, [0x20, 0x30]));
            assert!(c.hands_over() && c.copies(), "what was drawn comes along");
            // And back, before a command: nothing is left to do.
            assert!(waits.push(change([0x20, 0x30], Layout::Written, Layout::Target)) && waits.changes.is_empty());
        }
    }

    #[test]
    fn a_compute_queue_is_told_of_its_own_stage_alone() {
        for (from, to) in [(Layout::Home, Layout::Written), (Layout::Written, Layout::Home), (Layout::Written, Layout::Written)] {
            let mut all = [barrier(0, Near::No, from, to, None)];
            for_compute(&mut all);
            for (sync, is) in [(all[0].SyncBefore, from), (all[0].SyncAfter, to)] {
                let wanted = match is {
                    Layout::Written => D3D12_BARRIER_SYNC_COMPUTE_SHADING.0 | D3D12_BARRIER_SYNC_CLEAR_UNORDERED_ACCESS_VIEW.0,
                    _ => D3D12_BARRIER_SYNC_ALL.0,
                };
                assert_eq!(sync.0, wanted, "{is:?}");
            }
            assert_eq!((all[0].LayoutBefore, all[0].LayoutAfter), (from.api(Near::No), to.api(Near::No)));
        }
    }

    /// The list before may have ended at a word, and then another queue reads what was written, at home. So the next list for a compute queue leaves it there
    /// until something in it writes it.
    #[test]
    fn on_a_compute_queue_a_texture_leaves_home_for_who_writes_it() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let (a, b) = (texture(&textures, 1, 1, 28, UNORDERED), texture(&textures, 1, 1, 28, UNORDERED));
        let (home, written) = (Layout::Home, Layout::Written);
        let are = |t: &Tracker| [t.layout(&a, 0), t.layout(&b, 0)];
        let mut t = Tracker::default();
        gpu.run(|l| {
            t.enter_of_compute();
            assert!(!t.owes(), "nothing was said yet");
            t.state(&a, Range::whole(&a), true, true);
            t.state(&b, Range::whole(&b), true, true);
            t.emit_said(l);
            assert_eq!(are(&t), [written; 2], "what is said in the list itself is done at once");
            t.leave();
            t.emit(l);
            // The next list of the segment: one that only reads, one that writes the first, and one of which nobody says anything.
            t.enter_of_compute();
            assert!(t.owes() && t.pending.changes.is_empty());
            t.writes(Some(&[]));
            t.emit_said(l);
            assert_eq!(are(&t), [home; 2]);
            t.writes(Some(&[a.id]));
            t.emit_said(l);
            assert!(are(&t) == [written, home] && t.owes());
            t.emit_said(l);
            assert!(are(&t) == [written; 2] && !t.owes());
            t.leave();
            t.emit(l);
            // A copy has its texture at home, whatever was owed.
            t.enter_of_compute();
            t.visit(&a, Range::whole(&a));
            t.emit(l);
            assert_eq!(are(&t), [home, written]);
            t.after_visit(&a, Range::whole(&a));
            t.leave();
            t.emit(l);
            // A list that ends with some of it owed leaves that at home; and on the graphics queue all is as ever.
            t.enter_of_compute();
            t.leave();
            t.emit(l);
            assert_eq!(are(&t), [home; 2]);
            t.enter(true);
            assert!(are(&t) == [written; 2] && !t.owes());
            t.leave();
            t.emit(l);
        });
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    /// With `WRITTEN_LATE` a list for the graphics queue begins with what shaders write at home. Commands that can write none of it leave it there, the first that
    /// may write some of it takes all of it in one call, and a list that never does is spared both ways. The debug layer checks every barrier.
    #[test]
    fn on_the_graphics_queue_what_shaders_write_leaves_home_late_and_all_at_once() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let (a, b) = (texture(&textures, 1, 1, 28, UNORDERED), texture(&textures, 1, 1, 28, UNORDERED));
        let (target, both) = (texture(&textures, 1, 1, 28, TARGET), texture(&textures, 1, 1, 28, TARGET | UNORDERED));
        let (home, written) = (Layout::Home, Layout::Written);
        let are = |t: &Tracker| [t.layout(&a, 0), t.layout(&b, 0)];
        let bound = |tex: &Arc<Tex>| [Bound { tex: tex.clone(), range: Range::whole(tex), layout: Layout::Target }];
        let mut t = Tracker::default();
        gpu.run(|l| {
            // Without the part a list begins with all of it where shaders write it, as ever.
            t.enter(false);
            t.state(&a, Range::whole(&a), true, true);
            t.state(&b, Range::whole(&b), true, true);
            t.emit_said(l);
            t.leave();
            t.emit(l);
            t.enter(true);
            assert!(are(&t) == [written; 2] && !t.owes() && !t.owes_late() && t.counts.entered == 2);
            t.leave();
            t.emit(l);
            TEST_LATE.set(true);
            // A list of draws and clears: nothing moves, neither at its beginning nor at its end.
            let calls = t.counts.emitted;
            t.enter(true);
            assert!(t.owes_late() && t.pending.changes.is_empty() && are(&t) == [home; 2]);
            t.bind(&bound(&target));
            t.writes(Some(&[]));
            t.emit_said(l);
            assert!(are(&t) == [home; 2] && t.owes_late() && t.layout(&target, 0) == Layout::Target);
            t.writes(Some(&[]));
            t.emit_said(l);
            t.leave();
            t.emit(l);
            assert_eq!((are(&t), t.counts.entered, t.counts.stayed, t.layout(&target, 0)), ([home; 2], 2, 2, home));
            assert_eq!(t.counts.emitted - calls, 2, "the target's way there and back, and no call more");
            // A dispatch that writes another texture leaves them; the first that writes one of them takes both, in one call; then nothing is owed.
            t.enter(true);
            t.writes(Some(&[target.id]));
            t.emit_said(l);
            assert!(are(&t) == [home; 2] && t.owes_late());
            let calls = t.counts.emitted;
            t.writes(Some(&[b.id]));
            t.emit_said(l);
            assert!(are(&t) == [written; 2] && !t.owes() && t.counts.emitted - calls == 1 && t.counts.entered == 4);
            t.leave();
            t.emit(l);
            assert_eq!((are(&t), t.counts.stayed), ([home; 2], 2));
            // A command nobody says anything of may write any of them.
            t.enter(true);
            t.emit_said(l);
            assert!(are(&t) == [written; 2] && !t.owes());
            t.leave();
            t.emit(l);
            // A pass of our own has what it uses at home and touches nothing else.
            t.enter(true);
            t.writes_nothing_of_the_engines();
            t.open(&a);
            t.emit(l);
            assert!(are(&t) == [home; 2] && !t.owes() && t.counts.stayed == 4);
            t.after_visit(&a, Range::whole(&a));
            t.leave();
            t.emit(l);
            // A copy has its texture at home, whatever was owed, and gives it back to who writes it.
            t.enter(true);
            t.visit(&a, Range::whole(&a));
            t.emit(l);
            assert_eq!(are(&t), [home, written]);
            t.after_visit(&a, Range::whole(&a));
            t.emit_said(l);
            assert_eq!(are(&t), [written; 2]);
            t.leave();
            t.emit(l);
            // What the engine says in the list itself is done at once, and what was owed before stays owed.
            t.enter(true);
            t.state(&both, Range::whole(&both), true, true);
            t.writes(Some(&[]));
            t.emit_said(l);
            assert!(t.layout(&both, 0) == written && are(&t) == [home; 2] && t.owes_late());
            // A target that shaders are to write as well stays a target while what is owed leaves home, and goes to them when it is bound no more.
            t.bind(&bound(&both));
            t.writes(Some(&[]));
            t.emit_said(l);
            assert_eq!(t.layout(&both, 0), Layout::Target);
            t.writes(None);
            t.emit_said(l);
            assert!(t.layout(&both, 0) == Layout::Target && are(&t) == [written; 2] && t.targets_settled());
            t.bind(&[]);
            t.emit_said(l);
            assert_eq!(t.layout(&both, 0), written);
            t.leave();
            t.emit(l);
            assert_eq!((are(&t), t.layout(&both, 0)), ([home; 2], home));
            // Where it leaves home only as a target, the others are those that stayed.
            let stayed = t.counts.stayed;
            t.enter(true);
            t.bind(&bound(&both));
            t.writes(Some(&[]));
            t.emit_said(l);
            assert!(t.layout(&both, 0) == Layout::Target && t.owes_late());
            t.leave();
            t.emit(l);
            assert_eq!((t.counts.stayed - stayed, t.layout(&both, 0)), (2, home), "the two that nobody wrote; the target went as targets do");
            // The engine takes back what it said while it is owed: nothing to do, and nothing owed any more.
            t.enter(true);
            for tex in [&a, &b, &both] {
                t.state(tex, Range::whole(tex), false, true);
            }
            assert!(t.pending.changes.is_empty());
            t.writes(None);
            assert!(t.pending.changes.is_empty() && !t.owes());
            t.leave();
            t.emit(l);
            TEST_LATE.set(false);
        });
        TEST_LATE.set(false);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    /// "Not needed any more" holds for the part it is said of, and only until something else is said.
    #[test]
    fn what_is_written_anew_is_the_part_that_is_said_and_no_more() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let tex = texture(&textures, 1, 3, 53, DEPTH | UNORDERED);
        let slices = |first, count| Range { mips: [0, 1], slices: [first, count], planes: [0, 1] };
        let mut t = Tracker::default();
        let copied = |t: &Tracker| t.pending.changes.iter().map(Change::copies).collect::<Vec<_>>();
        t.enter(true);
        t.state(&tex, slices(0, 1), true, true);
        t.state(&tex, slices(1, 2), true, true);
        t.anew(&tex, slices(1, 2));
        assert_eq!(copied(&t), [true, false]);
        // A part of one that is on its way whole: that one is copied.
        t = Tracker::default();
        t.enter(true);
        t.state(&tex, slices(0, 3), true, true);
        t.anew(&tex, slices(0, 2));
        assert_eq!(copied(&t), [true]);
        t.anew(&tex, slices(0, 3));
        assert_eq!(copied(&t), [false]);
        // It is a target meanwhile: what is drawn there comes along.
        t.bind(&[Bound { tex: tex.clone(), range: slices(0, 3), layout: Layout::Depth }]);
        assert_eq!(t.pending.changes.iter().map(|c| (c.to, c.anew)).collect::<Vec<_>>(), [(Layout::Depth, false)]);
        // On the way back it is copied, unless what comes is nothing.
        t = Tracker::default();
        t.enter(true);
        t.state(&tex, slices(0, 3), true, true);
        t.pending.clear();
        t.state(&tex, slices(0, 3), false, true);
        assert_eq!(copied(&t), [true]);
        t.anew(&tex, slices(0, 3));
        assert_eq!(copied(&t), [false]);
        // A target right behind it: then it was something after all.
        t.bind(&[Bound { tex: tex.clone(), range: slices(0, 3), layout: Layout::Depth }]);
        assert_eq!(copied(&t), [true]);
        // One with a stencil is copied on its way there, whatever is said.
        t = Tracker::default();
        let both = texture(&textures, 1, 1, 19, DEPTH | UNORDERED);
        t.enter(true);
        t.state(&both, Range::whole(&both), true, true);
        t.anew(&both, Range::whole(&both));
        assert!(!copied(&t).is_empty() && copied(&t).iter().all(|c| *c), "{:?}", copied(&t));
        t = Tracker::default();
        let other = texture(&textures, 1, 1, 28, UNORDERED);
        t.enter(true);
        t.state(&other, Range::whole(&other), true, true);
        t.anew(&other, Range::whole(&other));
        assert!(t.pending.changes.iter().all(|c| !c.anew), "a texture without twins has nothing to copy");
    }

    #[test]
    fn a_depth_that_is_written_whole_or_not_at_all_is_not_copied_there() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let (tex, other) = (texture(&textures, 1, 1, 39, DEPTH | UNORDERED), texture(&textures, 1, 1, 39, DEPTH | UNORDERED));
        let waiting = |t: &Tracker| t.pending.changes.iter().map(|c| (c.id == tex.id, c.copies())).collect::<Vec<_>>();
        let begun = || {
            let mut t = Tracker::default();
            t.enter(true);
            t.state(&tex, Range::whole(&tex), true, true);
            t.state(&other, Range::whole(&other), true, true);
            t
        };
        let mut t = begun();
        assert_eq!(waiting(&t), [(true, true), (false, true)]);
        // Written whole: nothing goes there, and what was written comes back as ever.
        t.made_whole(&[tex.id], [64, 64, 1]);
        assert_eq!(waiting(&t), [(true, false), (false, true)]);
        t.pending.clear();
        t.state(&tex, Range::whole(&tex), false, true);
        t.made_whole(&[tex.id], [64, 64, 1]);
        assert_eq!(waiting(&t), [(true, true)]);
        // Only a part of it is written: all of it goes there. (A cube with five of its six sides, and with all.)
        t = begun();
        t.made_whole(&[tex.id], [64, 32, 1]);
        assert_eq!(waiting(&t), [(true, true), (false, true)]);
        let cube = texture(&textures, 1, 6, 53, DEPTH | UNORDERED);
        for (sides, goes) in [(5, true), (6, false)] {
            let mut t = Tracker::default();
            t.enter(true);
            t.state(&cube, Range::whole(&cube), true, true);
            t.made_whole(&[cube.id], [64, 64, sides]);
            assert_eq!(t.pending.changes.iter().map(Change::copies).collect::<Vec<_>>(), [goes], "{sides}");
        }
        // Left out: it never leaves, and the other goes its way.
        t = begun();
        t.stays_home(&[tex.id]);
        assert_eq!((waiting(&t), t.layout(&tex, 0), t.layout(&other, 0)), (vec![(false, true)], Layout::Home, Layout::Written));
        t.state(&tex, Range::whole(&tex), false, true);
        assert_eq!(waiting(&t).len(), 1);
        t.pending.clear();
        t.leave();
        assert_eq!(waiting(&t), [(false, true)], "nothing of it comes back");
        // It went there for a command before: it stays there.
        t = begun();
        t.pending.clear();
        t.stays_home(&[tex.id]);
        assert_eq!(t.layout(&tex, 0), Layout::Written);
    }

    /// The engine wants two maps written by programs for a whole segment; one command writes each, behind others that write neither.
    #[test]
    fn a_depth_goes_to_its_twin_for_who_writes_it_and_without_its_texels_if_that_writes_all() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let [one, two] = [(); 2].map(|()| texture(&textures, 1, 6, 53, DEPTH | UNORDERED));
        let plain = texture(&textures, 1, 1, 28, UNORDERED);
        let waiting = |t: &Tracker| {
            let mut all = t.pending.changes.iter().map(|c| (c.id, c.to, c.copies())).collect::<Vec<_>>();
            all.sort_by_key(|c| c.0);
            all
        };
        let begun = |t: &mut Tracker| {
            (t.pending.clear(), t.waits.clear());
            t.enter(true);
        };
        let written = Layout::Written;
        for late in [false, true] {
            TEST_TWINS_LATE.set(late);
            let mut t = Tracker::default();
            // Said outside a list, as a texture's first use is.
            [&one, &two, &plain].into_iter().for_each(|tex| _ = t.state(tex, Range::whole(tex), true, false));
            begun(&mut t);
            assert_eq!((t.owes_late(), t.owes_twins()), (late, late));
            if !late {
                assert_eq!(waiting(&t), [(one.id, written, true), (two.id, written, true), (plain.id, written, false)], "all in front of the first command");
                continue;
            }
            assert_eq!(waiting(&t), [(plain.id, written, false)]);
            t.pending.clear();
            // Two that write buffers and the other texture.
            t.writes(Some(&[]));
            t.writes(Some(&[plain.id]));
            assert!(waiting(&t).is_empty() && t.owes_twins());
            // Each for its own writer, and with nothing of what it held.
            for (tex, more) in [(&one, true), (&two, false)] {
                t.writes(Some(&[tex.id]));
                t.made_whole(&[tex.id], [64, 64, 6]);
                assert_eq!((waiting(&t), t.owes_twins()), (vec![(tex.id, written, false)], more));
                t.pending.clear();
            }
            t.leave();
            assert!([&one, &two].iter().all(|tex| waiting(&t).contains(&(tex.id, Layout::Home, true))), "and come back whole");
            // The next list writes none of them: they never leave. Nor is one brought back that did not go.
            begun(&mut t);
            t.pending.clear();
            t.writes(Some(&[one.id]));
            t.pending.clear();
            t.leave();
            assert!(!waiting(&t).iter().any(|c| c.0 == two.id));
            // For a command nobody can say anything of all go, with what they hold.
            begun(&mut t);
            t.pending.clear();
            t.writes(None);
            assert_eq!((waiting(&t), t.owes_twins()), (vec![(one.id, written, true), (two.id, written, true)], false));
        }
        TEST_TWINS_LATE.set(false);
    }

    #[test]
    fn a_change_that_goes_leaves_the_batches_as_they_were() {
        let change = |id| Change { id, resource: 0x10 * id as usize, near: Near::No, twins: [0; 2], of: [1, 1], from: Layout::Home, to: Layout::Written, range: None, anew: false, go: PLANES };
        let mut waits = Pending { changes: vec![change(1), change(2), change(3), change(4)], batch: 2, before: vec![0] };
        waits.take_out(4);
        assert_eq!((waits.changes.len(), waits.batch, &waits.before[..]), (3, 2, &[0][..]));
        waits.take_out(1);
        assert_eq!((waits.changes.iter().map(|c| c.id).collect::<Vec<_>>(), waits.batch, &waits.before[..]), (vec![2, 3], 1, &[0][..]));
        waits.take_out(9);
        assert_eq!(waits.changes.len(), 2);
    }

    /// What the engine does with its material masks: one program writes both planes, they are read, another writes the stencil alone, and then there is drawing.
    #[test]
    fn of_depth_and_its_twins_only_what_differs_is_copied() {
        const DEPTH_PLANE: u8 = 1;
        const STENCIL: u8 = 2;
        let change = |from, to, range, anew| Change { id: 1, resource: 0x10, near: Near::No, twins: [0x20, 0x30], of: [1, 1], from, to, range, anew, go: PLANES };
        let (out, home) = (change(Layout::Home, Layout::Written, None, false), change(Layout::Written, Layout::Home, None, false));
        let mut t = Twin::default();
        // At first nothing is known.
        assert_eq!(t.goes(&out), PLANES);
        t.written(PLANES);
        assert_eq!(t.goes(&home), PLANES);
        // Read, and written again: the twins have it all. Of two planes one is written: one comes back.
        assert_eq!(t.goes(&out), 0);
        t.written(STENCIL);
        assert_eq!(t.goes(&home), STENCIL);
        assert_eq!((t.goes(&out), t.goes(&home)), (0, 0), "nobody wrote any");
        // Straight to be drawn into: then neither is the same any more.
        assert_eq!(t.goes(&out), 0);
        t.written(STENCIL);
        assert_eq!(t.goes(&change(Layout::Written, Layout::Depth, None, false)), STENCIL);
        assert_eq!(t.goes(&change(Layout::Depth, Layout::Home, None, false)), 0);
        assert_eq!(t.goes(&out), PLANES);
        assert_eq!(t.goes(&home), 0, "what went there and was not written is there as it was");
        // Only tested against: as it was. One plane drawn into: that one goes.
        assert_eq!(t.goes(&change(Layout::Home, Layout::DepthRead, None, false)), 0);
        assert_eq!(t.goes(&change(Layout::DepthRead, Layout::Written, None, false)), 0);
        assert_eq!(t.goes(&home), 0);
        let stencil = Some(Range { mips: [0, 1], slices: [0, 1], planes: [1, 1] });
        assert_eq!(t.goes(&change(Layout::Home, Layout::Depth, stencil, false)), 0);
        assert_eq!(t.goes(&change(Layout::Depth, Layout::Home, stencil, false)), 0);
        assert_eq!(t.goes(&out), STENCIL);
        assert_eq!(t.goes(&home), 0);
        // Given up: nothing goes there, only what was written comes back, and only that is the same then.
        t = Twin::default();
        assert_eq!(t.goes(&change(Layout::Home, Layout::Written, None, true)), 0);
        t.written(STENCIL);
        assert_eq!(t.goes(&home), STENCIL);
        assert_eq!(t.goes(&out), DEPTH_PLANE);
        // And what comes back to be nothing does not: the two differ then.
        t.written(DEPTH_PLANE);
        assert_eq!(t.goes(&change(Layout::Written, Layout::Home, None, true)), 0);
        assert_eq!(t.goes(&out), DEPTH_PLANE);
        // While a copy of ours has the texture nothing stays the same.
        t.held = true;
        t.written(PLANES);
        assert_eq!((t.goes(&home), t.alike), (PLANES, 0));
    }

    /// The same on the card: both planes hold at each step what they hold with all copies made.
    #[test]
    fn with_fewer_copies_depth_and_stencil_are_the_same() {
        const ROW: u64 = 256;
        const PART: u64 = 64 * ROW;
        let Some(gpu) = Gpu::get() else { return };
        let device = &gpu.device;
        let textures = Textures::new(device).expect("textures");
        let lent = |r: &ID3D12Resource| std::mem::ManuallyDrop::new(Some(r.clone()));
        let kind = |k: u32| k as f32 * 1.525_902_2e-5;
        let mut handed = Vec::new();
        for form in [[false; 2], [true, false], [true; 2]] {
            TEST_PLANES.set(form);
            let tex = texture(&textures, 1, 1, 118, DEPTH | UNORDERED);
            let bytes = crate::render::testgpu::committed(device, D3D12_HEAP_TYPE_DEFAULT, 4 * PART, D3D12_RESOURCE_FLAG_NONE);
            // Depth of kind 9 and stencil 9 everywhere.
            let mut first = kind(9).to_le_bytes().repeat(PART as usize / 4);
            first.extend(std::iter::repeat_n(9u8, PART as usize));
            gpu.write_buffer(&bytes, 0, &first);
            let texels = |part: u32| D3D12_TEXTURE_COPY_LOCATION {
                pResource: lent(&tex.resource),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: part },
            };
            let place = |at: u64, part: u32| D3D12_TEXTURE_COPY_LOCATION {
                pResource: lent(&bytes),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: at + u64::from(part) * PART,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(if part == 0 { 39 } else { 60 }),
                            Width: 64,
                            Height: 64,
                            Depth: 1,
                            RowPitch: ROW as u32,
                        },
                    },
                },
            };
            // SAFETY: heaps of our own, views of a live texture.
            let (seen, plain, step) = unsafe {
                let heap = |flags| -> ID3D12DescriptorHeap {
                    let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 2, Flags: flags, NodeMask: 0 };
                    device.CreateDescriptorHeap(&desc).expect("a heap")
                };
                let (seen, plain) = (heap(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE), heap(D3D12_DESCRIPTOR_HEAP_FLAG_NONE));
                let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
                for plane in 0..2 {
                    let (w, of) = tex.view(Some(&[[56, 62][plane as usize], 4, 0, plane, 0, 0, 0, 0, 0, 0]), true).expect("a view");
                    assert_eq!(of.plane, plane);
                    let w = crate::render::textures::as_desc::<D3D12_UNORDERED_ACCESS_VIEW_DESC, 10>(&w);
                    for h in [&seen, &plain] {
                        let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: h.GetCPUDescriptorHandleForHeapStart().ptr + (plane * step) as usize };
                        device.CreateUnorderedAccessView(tex.viewed(true, plane), None, Some(&w), at);
                    }
                }
                (seen, plain, step)
            };
            let write = |l: &ID3D12GraphicsCommandList7, plane: u32, value: u32| {
                // SAFETY: the views just made; the heap stays until the work is done.
                unsafe {
                    l.SetDescriptorHeaps(&[Some(seen.clone())]);
                    let card = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: seen.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(plane * step) };
                    let here = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: plain.GetCPUDescriptorHandleForHeapStart().ptr + (plane * step) as usize };
                    if plane == 0 {
                        l.ClearUnorderedAccessViewFloat(card, here, tex.viewed(true, 0), &[kind(value); 4], &[]);
                    } else {
                        l.ClearUnorderedAccessViewUint(card, here, tex.viewed(true, 1), &[value; 4], &[]);
                    }
                }
            };
            let holds = |depth: u32, stencil: u8, when: &str| {
                gpu.run(|l| {
                    // SAFETY: whole parts, both sides at home.
                    (0..2).for_each(|p| unsafe { l.CopyTextureRegion(&place(2 * PART, p), 0, 0, 0, &texels(p), None) });
                });
                let all = gpu.read_buffer(&bytes, 2 * PART, 2 * PART);
                for y in [0, 31, 63] {
                    let (d, s) = (y * ROW as usize, PART as usize + y * ROW as usize);
                    assert_eq!((&all[d..][..256], &all[s..][..64]), (&kind(depth).to_le_bytes().repeat(64)[..], &[stencil; 64][..]), "{form:?}, {when}, row {y}");
                }
            };
            let mut t = Tracker::default();
            let fill = |t: &mut Tracker, l: &ID3D12GraphicsCommandList7| {
                t.visit(&tex, Range::whole(&tex));
                t.emit(l);
                // SAFETY: whole parts, both sides at home.
                (0..2).for_each(|p| unsafe { l.CopyTextureRegion(&texels(p), 0, 0, 0, &place(0, p), None) });
                t.after_visit(&tex, Range::whole(&tex));
                t.memory();
            };
            let tell = |t: &mut Tracker, planes: u8| {
                if form[0] {
                    assert!(t.watches_planes());
                    t.writes_planes(Some(vec![(tex.id, planes)]));
                }
            };
            // Both planes by one program; home with the list's end; then in another list the stencil alone.
            t.enter(false);
            gpu.run(|l| {
                fill(&mut t, l);
                t.state(&tex, Range::whole(&tex), true, true);
                tell(&mut t, PLANES);
                t.emit(l);
                write(l, 0, 3);
                write(l, 1, 7);
                t.state(&tex, Range::whole(&tex), false, true);
                t.leave();
                t.emit(l);
            });
            holds(3, 7, "both written");
            t.enter(false);
            gpu.run(|l| {
                t.state(&tex, Range::whole(&tex), true, true);
                tell(&mut t, 2);
                t.emit(l);
                write(l, 1, 8);
                t.state(&tex, Range::whole(&tex), false, true);
                t.leave();
                t.emit(l);
            });
            holds(3, 8, "the stencil alone");
            handed.push((t.counts.handed, t.counts.alike));
            // Something is copied into the texture itself: the twins are behind, and nobody says what is written.
            t.enter(false);
            gpu.run(|l| {
                fill(&mut t, l);
                t.state(&tex, Range::whole(&tex), true, true);
                t.emit(l);
                write(l, 1, 5);
                t.state(&tex, Range::whole(&tex), false, true);
                t.leave();
                t.emit(l);
            });
            holds(9, 5, "behind a copy");
            // The engine gives both up and one is written: what it did not write is not overwritten with what the twin has of before.
            t.enter(false);
            gpu.run(|l| {
                t.state(&tex, Range::whole(&tex), true, true);
                tell(&mut t, PLANES);
                t.emit(l);
                write(l, 0, 2);
                write(l, 1, 6);
                t.state(&tex, Range::whole(&tex), false, true);
                t.emit(l);
                fill(&mut t, l);
                t.state(&tex, Range::whole(&tex), true, true);
                t.anew_of(&tex, Range::whole(&tex), false);
                assert_eq!(t.pending.changes.iter().filter(|c| c.hands_over()).all(|c| c.anew), form[1]);
                tell(&mut t, 2);
                t.emit(l);
                write(l, 1, 4);
                t.state(&tex, Range::whole(&tex), false, true);
                t.leave();
                t.emit(l);
            });
            holds(9, 4, "given up");
            // What a list wrote that never runs is not relied on.
            assert!(!form[0] || t.states.values().any(|s| s.twin.alike != 0));
            t.nothing_is_alike();
            assert!(t.states.values().all(|s| s.twin == Twin::default()));
            // Once a compute queue has handed it over, its planes are not counted any more.
            assert!(counted(&tex));
            tex.handed_on_another_queue();
            assert!(!counted(&tex));
        }
        TEST_PLANES.set([false; 2]);
        // (Four changes that copy, without; with it the second way there is none, and both its planes and the depth on the way back stay.)
        assert_eq!(handed, [(4, 0), (3, 3), (3, 3)]);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn neighbours_that_change_alike_are_one_part() {
        use Layout::{Home as H, Target as T, Written as W};
        let of = |shape: [u32; 2], was: &[Layout], then: &[Layout]| {
            let mut all = Vec::new();
            parts(shape, was, then, |from, to, range| all.push((from, to, range.map(|r| (r.mips, r.slices, r.planes)))));
            all
        };
        assert_eq!(of([2, 2], &[H; 4], &[H; 4]), []);
        assert_eq!(of([2, 2], &[H; 4], &[W; 4]), [(H, W, None)]);
        // Levels 1 and 2 of both slices.
        assert_eq!(of([4, 2], &[H; 8], &[H, W, W, H, H, W, W, H]), [(H, W, Some(([1, 2], [0, 2], [0, 1])))]);
        // From different layouts, and one slice alone.
        assert_eq!(of([2, 2], &[H, T, H, H], &[W, W, H, W]), [
            (H, W, Some(([0, 1], [0, 1], [0, 1]))),
            (T, W, Some(([1, 1], [0, 1], [0, 1]))),
            (H, W, Some(([1, 1], [1, 1], [0, 1])))
        ]);
        // One plane of two.
        assert_eq!(of([1, 2], &[H; 4], &[H, H, W, W]), [(H, W, Some(([0, 1], [0, 2], [1, 1])))]);
    }

    /// The card has no depth texture that shaders write: the texels go to another one, and come back when something else is next.
    #[test]
    fn what_shaders_write_of_a_depth_texture_goes_there_and_comes_back() {
        const ROW: u64 = 256;
        const SLICE: u64 = 64 * ROW;
        let Some(gpu) = Gpu::get() else { return };
        let device = &gpu.device;
        let textures = Textures::new(device).expect("textures");
        let tex = texture(&textures, 1, 3, 53, DEPTH | UNORDERED);
        let twin = tex.twins()[0].cloned().expect("one for shaders to write");
        let bytes = crate::render::testgpu::committed(device, D3D12_HEAP_TYPE_DEFAULT, 6 * SLICE, D3D12_RESOURCE_FLAG_NONE);
        let texels: Vec<u8> = (0..3 * SLICE / 2).flat_map(|i| ((i * 37 + 11) as u16).to_le_bytes()).collect();
        gpu.write_buffer(&bytes, 0, &texels);
        let slice = |s| Range { mips: [0, 1], slices: [s, 1], planes: [0, 1] };
        let lent = |r: &ID3D12Resource| std::mem::ManuallyDrop::new(Some(r.clone()));
        let texel_side = |s: u32| D3D12_TEXTURE_COPY_LOCATION {
            pResource: lent(&tex.resource),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: s },
        };
        let byte_side = |at: u64| D3D12_TEXTURE_COPY_LOCATION {
            pResource: lent(&bytes),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: at,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(53), Width: 64, Height: 64, Depth: 1, RowPitch: ROW as u32 },
                },
            },
        };
        // Views of what shaders write, one for each slice: where the processor finds them, and where the card does.
        // SAFETY: heaps of our own, views of a live texture.
        let (seen, plain, step) = unsafe {
            let heap = |flags| -> ID3D12DescriptorHeap {
                let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 3, Flags: flags, NodeMask: 0 };
                device.CreateDescriptorHeap(&desc).expect("a heap")
            };
            let (seen, plain) = (heap(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE), heap(D3D12_DESCRIPTOR_HEAP_FLAG_NONE));
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            for s in 0..3 {
                let asked = [57, 5, 0, s, 1, 0, 0, 0, 0, 0];
                let (w, _) = tex.view(Some(&asked), true).expect("a view for shaders to write");
                let w = crate::render::textures::as_desc::<D3D12_UNORDERED_ACCESS_VIEW_DESC, 10>(&w);
                for h in [&seen, &plain] {
                    let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: h.GetCPUDescriptorHandleForHeapStart().ptr + (s * step) as usize };
                    device.CreateUnorderedAccessView(tex.viewed(true, 0), None, Some(&w), at);
                }
            }
            (seen, plain, step)
        };
        let write = |l: &ID3D12GraphicsCommandList7, s: u32, value: u32| {
            // SAFETY: the views just made; the heap stays until the work is done.
            unsafe {
                l.SetDescriptorHeaps(&[Some(seen.clone())]);
                let card = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: seen.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(s * step) };
                let here = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: plain.GetCPUDescriptorHandleForHeapStart().ptr + (s * step) as usize };
                l.ClearUnorderedAccessViewUint(card, here, &twin, &[value; 4], &[]);
            }
        };
        let mut t = Tracker::default();
        t.enter(false);
        gpu.run(|l| {
            t.emit(l);
            // SAFETY: whole slices, both sides at home.
            (0..3).for_each(|s| unsafe { l.CopyTextureRegion(&texel_side(s), 0, 0, 0, &byte_side(u64::from(s) * SLICE), None) });
            t.memory();
            // Slice 1: from home and home again.
            t.state(&tex, slice(1), true, true);
            t.emit(l);
            assert_eq!((t.counts.handed, t.layout(&tex, 1), t.layout(&tex, 0)), (1, Layout::Written, Layout::Home));
            write(l, 1, 0x1234);
            // Said twice before a command, there and back: nothing to do.
            t.state(&tex, slice(1), false, true);
            t.state(&tex, slice(1), true, true);
            t.memory();
            t.emit(l);
            assert_eq!(t.counts.handed, 1);
            t.state(&tex, slice(1), false, true);
            // Slice 2: a target, then written, then a target again, and home with the list's end.
            let target = [Bound { tex: tex.clone(), range: slice(2), layout: Layout::Depth }];
            t.bind(&target);
            t.emit(l);
            t.unbind();
            t.state(&tex, slice(2), true, true);
            t.emit(l);
            write(l, 2, 0x4321);
            t.state(&tex, slice(2), false, false);
            t.bind(&target);
            t.emit(l);
            assert_eq!((t.counts.handed, t.layout(&tex, 2)), (4, Layout::Depth));
            t.leave();
            t.emit(l);
        });
        let read_back = || {
            gpu.run(|l| {
                // SAFETY: as above.
                (0..3).for_each(|s| unsafe { l.CopyTextureRegion(&byte_side((3 + u64::from(s)) * SLICE), 0, 0, 0, &texel_side(s), None) });
            });
            let all = gpu.read_buffer(&bytes, 3 * SLICE, 3 * SLICE);
            // (Of each row what the texture has: 128 bytes.)
            move |s: u64, y: u64| all[(s * SLICE + y * ROW) as usize..][..128].to_vec()
        };
        let of = |value: u16| value.to_le_bytes().repeat(64);
        let row = read_back();
        for y in [0, 63] {
            assert_eq!(row(0, y), texels[(y * ROW) as usize..][..128], "nobody wrote the first slice");
            assert_eq!((row(1, y), row(2, y)), (of(0x1234), of(0x4321)));
        }
        // On a compute queue too.
        // SAFETY: objects of our own; the wait returns when the queue is done.
        unsafe {
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COMPUTE, ..Default::default() }).expect("a queue");
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COMPUTE).expect("an allocator");
            let l: ID3D12GraphicsCommandList7 = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COMPUTE, &allocator, None).expect("a list");
            t.segment();
            t.enter(false);
            t.state(&tex, slice(0), true, true);
            // (All of it is written, and the engine says so: nothing is copied there. Of the slice that is read below nothing is said.)
            let handed = t.counts.handed;
            t.anew(&tex, slice(0));
            t.emit(&l);
            assert_eq!((t.counts.handed, t.counts.anew), (handed, 1));
            write(&l, 0, 0x777);
            t.leave();
            t.emit(&l);
            l.Close().expect("closed");
            queue.ExecuteCommandLists(&[Some(windows::core::Interface::cast(&l).expect("a list"))]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
            queue.Signal(&fence, 1).expect("a signal");
            fence.SetEventOnCompletion(1, Default::default()).expect("done");
        }
        let row = read_back();
        assert_eq!((row(0, 0), row(0, 63), row(1, 5), row(2, 5)), (of(0x777), of(0x777), of(0x1234), of(0x4321)));
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }
    /// Depth with a stencil: compute programs write each half on its own, and the other one keeps what it has.
    #[test]
    fn both_halves_of_depth_with_a_stencil_go_there_and_come_back() {
        const ROW: u64 = 256;
        const PART: u64 = 64 * ROW;
        let Some(gpu) = Gpu::get() else { return };
        let device = &gpu.device;
        let textures = Textures::new(device).expect("textures");
        // Two slices; the parts in the buffer as the texture numbers them: depth, depth, stencil, stencil.
        let tex = texture(&textures, 1, 2, 118, DEPTH | UNORDERED);
        let bytes = crate::render::testgpu::committed(device, D3D12_HEAP_TYPE_DEFAULT, 8 * PART, D3D12_RESOURCE_FLAG_NONE);
        let mut first = vec![0u8; 4 * PART as usize];
        for i in 0..2 * PART as usize / 4 {
            first[4 * i..][..4].copy_from_slice(&((i % 9973) as f32 / 9973.0).to_le_bytes());
        }
        for (i, b) in first[2 * PART as usize..].iter_mut().enumerate() {
            *b = if i % 256 < 64 { (i * 7 / 3) as u8 } else { 0 };
        }
        gpu.write_buffer(&bytes, 0, &first);
        let lent = |r: &ID3D12Resource| std::mem::ManuallyDrop::new(Some(r.clone()));
        let texels = |part: u32| D3D12_TEXTURE_COPY_LOCATION {
            pResource: lent(&tex.resource),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: part },
        };
        let place = |at: u64, part: u32| D3D12_TEXTURE_COPY_LOCATION {
            pResource: lent(&bytes),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                    Offset: at + u64::from(part) * PART,
                    Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(if part < 2 { 39 } else { 60 }),
                        Width: 64,
                        Height: 64,
                        Depth: 1,
                        RowPitch: ROW as u32,
                    },
                },
            },
        };
        // The views compute programs write through: 16-bit numbers and bytes, as the engine asks for them.
        // SAFETY: heaps of our own, views of a live texture.
        let (seen, plain, step) = unsafe {
            let heap = |flags| -> ID3D12DescriptorHeap {
                let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 4, Flags: flags, NodeMask: 0 };
                device.CreateDescriptorHeap(&desc).expect("a heap")
            };
            let (seen, plain) = (heap(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE), heap(D3D12_DESCRIPTOR_HEAP_FLAG_NONE));
            let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            for part in 0..4 {
                let (slice, plane) = (part % 2, part / 2);
                let (w, of) = tex.view(Some(&[[56, 62][plane as usize], 5, 0, slice, 1, plane, 0, 0, 0, 0]), true).expect("a view");
                assert_eq!(of.plane, plane);
                let w = crate::render::textures::as_desc::<D3D12_UNORDERED_ACCESS_VIEW_DESC, 10>(&w);
                for h in [&seen, &plain] {
                    let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: h.GetCPUDescriptorHandleForHeapStart().ptr + (part * step) as usize };
                    device.CreateUnorderedAccessView(tex.viewed(true, plane), None, Some(&w), at);
                }
            }
            (seen, plain, step)
        };
        // A kind of light, as the engine writes it down and compares it, and bits beside it.
        let kind = |k: u32| k as f32 * 1.525_902_2e-5;
        let write = |l: &ID3D12GraphicsCommandList7, part: u32, value: u32| {
            // SAFETY: the views just made; the heap stays until the work is done.
            unsafe {
                l.SetDescriptorHeaps(&[Some(seen.clone())]);
                let card = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: seen.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(part * step) };
                let here = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: plain.GetCPUDescriptorHandleForHeapStart().ptr + (part * step) as usize };
                if part < 2 {
                    l.ClearUnorderedAccessViewFloat(card, here, tex.viewed(true, 0), &[kind(value); 4], &[]);
                } else {
                    l.ClearUnorderedAccessViewUint(card, here, tex.viewed(true, 1), &[value; 4], &[]);
                }
            }
        };
        let read_back = || {
            gpu.run(|l| {
                // SAFETY: whole parts, both sides at home.
                (0..4).for_each(|p| unsafe { l.CopyTextureRegion(&place(4 * PART, p), 0, 0, 0, &texels(p), None) });
            });
            let all = gpu.read_buffer(&bytes, 4 * PART, 4 * PART);
            // (Of each row what the part has.)
            move |part: usize, y: usize| all[part * PART as usize + y * ROW as usize..][..if part < 2 { 256 } else { 64 }].to_vec()
        };
        let before = |part: usize, y: usize| first[part * PART as usize + y * ROW as usize..][..if part < 2 { 256 } else { 64 }].to_vec();
        let depth = |k: u32| kind(k).to_le_bytes().repeat(64);
        let mut t = Tracker::default();
        t.enter(false);
        gpu.run(|l| {
            t.emit(l);
            // SAFETY: whole parts, both sides at home.
            (0..4).for_each(|p| unsafe { l.CopyTextureRegion(&texels(p), 0, 0, 0, &place(0, p), None) });
            t.memory();
            // The stencil of the second slice alone, then both halves of the first.
            t.state(&tex, Range { mips: [0, 1], slices: [1, 1], planes: [1, 1] }, true, true);
            t.emit(l);
            assert_eq!((t.counts.handed, t.layout(&tex, 3), t.layout(&tex, 1)), (1, Layout::Written, Layout::Home));
            write(l, 3, 0x85);
            t.state(&tex, Range { mips: [0, 1], slices: [0, 1], planes: [0, 2] }, true, true);
            t.emit(l);
            write(l, 0, 3);
            write(l, 2, 7);
            t.leave();
            t.emit(l);
        });
        let row = read_back();
        for y in [0, 31, 63] {
            assert_eq!((row(0, y), row(2, y)), (depth(3), vec![7; 64]), "row {y}: both halves written");
            assert_eq!((row(1, y), row(3, y)), (before(1, y), vec![0x85; 64]), "row {y}: the stencil alone");
        }
        // All of it at once, of which one part is written, on its way to be a target that is only compared.
        t.segment();
        t.enter(false);
        gpu.run(|l| {
            t.state(&tex, Range::whole(&tex), true, true);
            t.emit(l);
            write(l, 1, 254);
            t.state(&tex, Range::whole(&tex), false, false);
            t.bind(&[Bound { tex: tex.clone(), range: Range::whole(&tex), layout: Layout::DepthRead }]);
            t.emit(l);
            assert_eq!(t.layout(&tex, 1), Layout::DepthRead);
            t.leave();
            t.emit(l);
        });
        let row = read_back();
        for y in [0, 63] {
            assert_eq!((row(0, y), row(1, y), row(2, y), row(3, y)), (depth(3), depth(254), vec![7; 64], vec![0x85; 64]), "row {y}");
        }
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn near_textures_rest_in_direct_queue_common_and_open_into_common() {
        assert_eq!(Layout::Home.api(Near::No), D3D12_BARRIER_LAYOUT_COMMON);
        assert_eq!(Layout::Home.api(Near::Home), D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON);
        assert_eq!(Layout::Open.api(Near::Home), D3D12_BARRIER_LAYOUT_COMMON);
        let rest = barrier(0, Near::Home, Layout::Target, Layout::Home, None);
        assert_eq!((rest.LayoutBefore, rest.LayoutAfter), (D3D12_BARRIER_LAYOUT_RENDER_TARGET, D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON));
        let open = barrier(0, Near::Home, Layout::Home, Layout::Open, None);
        assert_eq!((open.LayoutBefore, open.LayoutAfter), (D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON, D3D12_BARRIER_LAYOUT_COMMON));
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures").on_one_queue(Near::Home);
        let (target, depth, plain) = (texture(&textures, 1, 1, 28, TARGET), texture(&textures, 1, 1, 45, DEPTH), texture(&textures, 1, 1, 28, UNORDERED));
        assert_eq!((target.near, depth.near, plain.near), (Near::Home, Near::Home, Near::No));
        let mut ro = Tracker::default();
        ro.enter(false);
        ro.open(&target);
        assert!(!ro.states.get(&target.id).expect("opened").wrote);
        let work = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 256, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
        let mut t = Tracker::default();
        t.enter(false);
        gpu.run(|l| {
            // SAFETY: a buffer of ours that outlives the run.
            unsafe { l.WriteBufferImmediate(1, &D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: work.GetGPUVirtualAddress(), Value: 1 }, None) };
            t.bind(&[Bound { tex: target.clone(), range: Range::whole(&target), layout: Layout::Target }, Bound { tex: depth.clone(), range: Range::whole(&depth), layout: Layout::Depth }]);
            t.emit(l);
            t.open(&target);
            t.emit(l);
            t.after_visit(&target, Range::whole(&target));
            t.leave();
            t.emit(l);
            // SAFETY: direct queue list; target rests at home.
            unsafe {
                lay_open(l, &target, true);
                lay_open(l, &target, false);
            }
        });
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn what_shaders_write_has_the_direct_queues_layouts_only_when_asked() {
        for flags in [0, TARGET, DEPTH, UNORDERED, TARGET | UNORDERED] {
            assert_eq!(Near::No.of(flags), Near::No);
            assert_eq!(Near::Home.of(flags), if flags & (TARGET | DEPTH) != 0 { Near::Home } else { Near::No }, "as without the second switch");
            assert_eq!(Near::Written.of(flags), if flags != 0 { Near::Written } else { Near::No });
        }
        let written = [Near::No, Near::Home, Near::Written].map(|near| Layout::Written.api(near));
        assert_eq!(written, [D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS, D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS, D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_UNORDERED_ACCESS]);
        assert_eq!([Near::No, Near::Written].map(Near::home), [D3D12_BARRIER_LAYOUT_COMMON, D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON]);
        assert_eq!(Layout::Open.api(Near::Written), D3D12_BARRIER_LAYOUT_COMMON, "a library of another's gets it as before");
        for of in [Layout::Target, Layout::Depth, Layout::DepthRead] {
            assert_eq!(of.api(Near::Written), of.api(Near::No));
        }
    }

    /// Textures that shaders write, one of them a target too, and depth with a twin go the ways a frame has for them. The debug layer holds each layout
    /// against the one before, and what was written is read back.
    #[test]
    fn what_shaders_write_goes_to_and_fro_in_the_direct_queues_layouts() {
        const PLAIN: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT = windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures").on_one_queue(Near::Written);
        let (alone, both) = (texture(&textures, 2, 2, 28, UNORDERED), texture(&textures, 1, 1, 28, TARGET | UNORDERED));
        let depth = texture(&textures, 1, 1, 53, DEPTH | UNORDERED);
        assert_eq!([&alone, &both, &depth].map(|t| t.near), [Near::Written; 3]);
        assert!(depth.twins()[0].is_some());
        // SAFETY: heaps of our own; each view is of a texture that lives to the end of the test.
        let (seen, plain, step) = unsafe {
            let heap = |flags| -> ID3D12DescriptorHeap {
                let desc = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 2, Flags: flags, NodeMask: 0 };
                gpu.device.CreateDescriptorHeap(&desc).expect("a heap")
            };
            let (seen, plain) = (heap(D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE), heap(D3D12_DESCRIPTOR_HEAP_FLAG_NONE));
            let step = gpu.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            for (i, t) in [&alone, &both].into_iter().enumerate() {
                let view = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: PLAIN,
                    ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2DARRAY,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2DArray: D3D12_TEX2D_ARRAY_UAV { ArraySize: t.title.slices(), ..Default::default() } },
                };
                for h in [&seen, &plain] {
                    let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: h.GetCPUDescriptorHandleForHeapStart().ptr + i * step as usize };
                    gpu.device.CreateUnorderedAccessView(&t.resource, None, Some(&view), at);
                }
            }
            (seen, plain, step)
        };
        let write = |l: &ID3D12GraphicsCommandList7, i: u32, t: &Tex, value: f32| {
            // SAFETY: the views just made; the texture is where shaders write it.
            unsafe {
                l.SetDescriptorHeaps(&[Some(seen.clone())]);
                let card = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: seen.GetGPUDescriptorHandleForHeapStart().ptr + u64::from(i * step) };
                let here = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: plain.GetCPUDescriptorHandleForHeapStart().ptr + (i * step) as usize };
                l.ClearUnorderedAccessViewFloat(card, here, &t.resource, &[value; 4], &[]);
            }
        };
        let rows = crate::render::testgpu::committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, 64 * 256, D3D12_RESOURCE_FLAG_NONE);
        let first = Range { mips: [0, 1], slices: [0, 2], planes: [0, 1] };
        let mut t = Tracker::default();
        for value in [1.0, 0.0, 1.0] {
            t.enter(false);
            gpu.run(|l| {
                t.state(&alone, first, true, true);
                t.state(&both, Range::whole(&both), true, true);
                t.state(&depth, Range::whole(&depth), true, true);
                t.emit(l);
                write(l, 0, &alone, value);
                write(l, 1, &both, 1.0 - value);
                // Drawn into (nothing is), given to a library of another's, and back to what shaders write.
                t.bind(&[Bound { tex: both.clone(), range: Range::whole(&both), layout: Layout::Target }]);
                t.emit(l);
                t.open(&both);
                t.open(&alone);
                t.emit(l);
                t.after_visit(&both, Range::whole(&both));
                t.after_visit(&alone, Range::whole(&alone));
                t.emit(l);
                assert_eq!((t.layout(&alone, 0), t.layout(&alone, 1), t.layout(&both, 0)), (Layout::Written, Layout::Home, Layout::Written));
                t.leave();
                t.emit(l);
            });
            t.segment();
            // (Copied from where it rests, without a barrier.)
            for (tex, is) in [(&alone, value), (&both, 1.0 - value)] {
                gpu.copy_rows(&tex.resource, &rows, PLAIN, [64, 64], 256, false);
                assert!(gpu.read_buffer(&rows, 0, 64 * 256).iter().all(|&b| f32::from(b) == is * 255.0), "tex{} at {value}", tex.id);
            }
        }
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn barriers_in_place_is_off_by_default_and_layouts_stay_inline_up_to_few() {
        if std::env::var_os("XIAOHU_NATIVE_PC_BARRIERS_IN_PLACE").is_none() {
            assert!(!barriers_in_place());
        }
        let inline = Layouts::home(FEW, true);
        assert!(!inline.is_heap() && inline.len() == FEW && inline.iter().all(|&l| l == Layout::Home));
        let spilled = Layouts::home(FEW + 1, true);
        assert!(spilled.is_heap() && spilled.len() == FEW + 1);
        let boxed = Layouts::home(1, false);
        assert!(boxed.is_heap() && boxed.len() == 1);

        let mut waits = Waits::default();
        waits.all();
        let mut vec_out = Vec::new();
        waits.write(&mut vec_out);
        let mut stack_out = [D3D12_GLOBAL_BARRIER::default(); STACK_GLOBALS];
        let n = waits.write_into(&mut stack_out).expect("fits on stack");
        assert_eq!(n, vec_out.len());
        assert_eq!(stack_out[0].SyncBefore, vec_out[0].SyncBefore);
        assert_eq!(stack_out[0].AccessAfter, vec_out[0].AccessAfter);
    }

    #[test]
    fn direct_depth_copy_defers_mid_list_state_and_skips_twin_copies() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let [src1, dst1] = [(); 2].map(|()| texture(&textures, 1, 3, 53, DEPTH | UNORDERED));
        let [src2, dst2] = [(); 2].map(|()| texture(&textures, 1, 6, 53, DEPTH | UNORDERED));
        TEST_DEPTH_COPY_DIRECT.set(true);
        let mut t = Tracker::default();
        t.enter(true);
        assert!(t.defers_twins());
        // `Said::First` / `Said::Texture` arrive inside `barriers()` after `enter()` (`now = true`).
        assert!(!t.state(&dst1, Range::whole(&dst1), true, true));
        assert!(!t.state(&dst2, Range::whole(&dst2), true, true));
        assert!(t.pending.changes.is_empty() && t.owes_twins(), "mid-list single-plane depth stays at home");
        // Preceding culling dispatches write buffers alone.
        t.writes(Some(&[]));
        assert!(t.pending.changes.is_empty() && t.owes_twins());
        // Direct `CopyResource` for both maps leaves both at home with zero twin hand-overs.
        assert!(t.prepare_direct_depth_copy(&src1, &dst1));
        assert!(t.pending.changes.is_empty() && t.told && t.owes_twins());
        t.told = false;
        assert!(t.prepare_direct_depth_copy(&src2, &dst2));
        assert!(t.pending.changes.is_empty() && t.told && t.owes_twins());
        // End of list: neither map ever left home, so zero copies back.
        t.leave();
        assert!(t.pending.changes.is_empty() && t.counts.stayed == 2);
        // Fallback: once a texture is actually in `Written` (or bound as Depth), direct copy declines.
        t.enter(true);
        t.writes(Some(&[dst1.id]));
        t.pending.clear();
        assert!(!t.prepare_direct_depth_copy(&src1, &dst1), "already Written declines direct copy");
        t.leave();
        t.pending.clear();
        t.enter(true);
        t.bind(&[Bound { tex: dst2.clone(), range: Range::whole(&dst2), layout: Layout::Depth }]);
        assert!(!t.prepare_direct_depth_copy(&src2, &dst2), "bound Depth target declines direct copy");
        TEST_DEPTH_COPY_DIRECT.set(false);
    }

    #[test]
    fn masks_whole_and_twin_planes_late_skip_unwritten_planes_and_full_overwrites() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let tex = texture(&textures, 1, 1, 118, DEPTH | UNORDERED);
        assert!(tex.twins()[0].is_some() && tex.twins()[1].is_some());

        // 1. `made_whole_planes` fails closed on partial extent and single-plane transitions, and marks full two-plane overwrites anew.
        let mut t = Tracker::default();
        t.enter(true);
        t.state(&tex, Range::whole(&tex), true, true);
        t.made_whole_planes(&[tex.id], [64, 32, 1]);
        assert!(t.pending.changes.iter().all(|c| !c.anew), "partial extent must not skip forward copy");
        t.made_whole_planes(&[tex.id], [64, 64, 1]);
        assert_eq!(t.pending.changes.iter().filter(|c| c.hands_over() && c.anew).count(), 1);
        t.pending.clear();
        t.leave();
        t.pending.clear();

        let mut single = Tracker::default();
        single.enter(true);
        single.state(&tex, Range { mips: [0, 1], slices: [0, 1], planes: [1, 1] }, true, true);
        single.made_whole_planes(&[tex.id], [64, 64, 1]);
        assert!(single.pending.changes.iter().all(|c| !c.anew), "single-plane change must not be marked anew");

        // 2. `twin_planes_late` defers two-plane depth Home -> Written per plane and fails closed on `None`.
        TEST_TWIN_PLANES_LATE.set(true);
        TEST_PLANES.set([true, false]);
        let mut t = Tracker::default();
        t.enter(true);
        assert!(!t.state(&tex, Range::whole(&tex), true, true));
        assert!(t.pending.changes.is_empty() && t.owes_planes(), "two-plane depth stays at home");
        // Preceding command writing no depth plane keeps both planes at home.
        t.writes_planes_late(Some(&[]));
        assert!(t.pending.changes.is_empty() && t.owes_planes());
        // Stencil-only command (plane 1 = 0b10) moves only plane 1, leaving plane 0 at home even on a fresh segment.
        t.writes_planes_late(Some(&[(tex.id, 0b10)]));
        assert_eq!((t.layout(&tex, 0), t.layout(&tex, 1)), (Layout::Home, Layout::Written));
        assert_eq!(t.pending.changes.len(), 1);
        assert_eq!(t.pending.changes[0].range, Some(Range { mips: [0, 1], slices: [0, 1], planes: [1, 1] }));
        assert!(t.owes_planes(), "plane 0 is still owed");
        gpu.run(|l| {
            t.writes_planes(Some(vec![(tex.id, 0b10)]));
            t.emit_said(l);
            t.leave();
            t.emit(l);
        });
        assert_eq!(t.counts.stayed_planes, 1, "plane 0 stayed at home for the whole list");

        // 3. `twin_planes_late` + `masks_whole` together: `visit` on an unrelated texture keeps deferred planes at home,
        // and two separate plane tuples combine to 0b11, transition whole, skip forward copy, and bump `masks_whole`.
        let other = texture(&textures, 1, 1, 28, TARGET);
        t.segment();
        t.enter(true);
        let handed_before = t.counts.handed;
        let anew_before = t.counts.anew;
        let masks_before = t.counts.masks_whole;
        t.state(&tex, Range::whole(&tex), true, true);
        t.visit(&other, Range::whole(&other));
        assert_eq!((t.layout(&tex, 0), t.layout(&tex, 1)), (Layout::Home, Layout::Home), "visit on unrelated texture must not flush deferred planes");
        assert!(t.owes_planes());
        t.after_visit(&other, Range::whole(&other));
        t.writes_planes_late(Some(&[(tex.id, 0b01), (tex.id, 0b10)]));
        assert_eq!((t.layout(&tex, 0), t.layout(&tex, 1)), (Layout::Written, Layout::Written));
        assert!(!t.owes_planes());
        t.made_whole_planes(&[tex.id], [64, 64, 1]);
        gpu.run(|l| {
            t.writes_planes(Some(vec![(tex.id, 0b01), (tex.id, 0b10)]));
            t.emit_said(l);
            assert_eq!((t.counts.handed - handed_before, t.counts.anew - anew_before, t.counts.masks_whole - masks_before), (0, 1, 1));
            t.leave();
            t.emit(l);
        });

        // 4. Unknown views (`None`) fail closed and move every owed plane out of home.
        t.segment();
        t.enter(true);
        t.state(&tex, Range::whole(&tex), true, true);
        t.writes_planes_late(None);
        assert_eq!((t.layout(&tex, 0), t.layout(&tex, 1)), (Layout::Written, Layout::Written));
        assert!(!t.owes_planes());
        t.leave();
        t.pending.clear();
        // 5. A concurrent compute-queue hand-over (`handed_on_another_queue`) after deferral must never orphan deferred planes at Home.
        t.segment();
        t.enter(true);
        t.state(&tex, Range::whole(&tex), true, true);
        assert!(t.owes_planes());
        tex.handed_on_another_queue();
        t.writes_planes_late(Some(&[(tex.id, 0b11)]));
        assert_eq!((t.layout(&tex, 0), t.layout(&tex, 1)), (Layout::Written, Layout::Written));
        assert!(!t.owes_planes());
        TEST_PLANES.set([false; 2]);
        TEST_TWIN_PLANES_LATE.set(false);
        let said = gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }

    #[test]
    fn clear_wanted_keeps_concurrent_queue_outputs_at_home_on_next_enter() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let [tex_a, tex_b] = [(); 2].map(|()| texture(&textures, 1, 1, 28, UNORDERED));
        let mut t = Tracker::default();
        // Segment has both textures marked Written before entering the sixth compute queue list.
        t.enter(true);
        t.state(&tex_a, Range::whole(&tex_a), true, true);
        t.state(&tex_b, Range::whole(&tex_b), true, true);
        t.leave();
        t.pending.clear();
        // Sixth compute queue list writes only `tex_a`, then leaves to Home and clears `tex_a`'s `want`.
        t.enter_of_compute();
        assert!(t.owes());
        t.writes(Some(&[tex_a.id]));
        assert_eq!((t.layout(&tex_a, 0), t.layout(&tex_b, 0)), (Layout::Written, Layout::Home));
        t.leave();
        t.pending.clear();
        t.clear_wanted(&[tex_a.id]);
        // The immediately following graphics list leaves `tex_a` untouched at Home while still restoring `tex_b`.
        t.enter(true);
        assert_eq!(t.layout(&tex_a, 0), Layout::Home);
        assert!(t.pending.changes.iter().all(|c| c.id != tex_a.id));
        assert!(t.pending.changes.iter().any(|c| c.id == tex_b.id && c.to == Layout::Written));
    }

    #[test]
    fn deferred_compute_state_rearms_owed_without_eager_transition() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let [tex_a, tex_b] = [(); 2].map(|()| texture(&textures, 1, 1, 28, UNORDERED));
        let mut t = Tracker::default();
        t.enter_of_compute();
        assert!(!t.owes());
        // Recording a Written barrier with `now = false` while `beside_tiled` is open must not emit an eager barrier,
        // yet must re-arm `owes()` so `writes(Some(&[...]))` transitions only textures actually written by the compute list.
        t.state(&tex_b, Range::whole(&tex_b), true, false);
        assert!(t.owes());
        assert_eq!(t.layout(&tex_b, 0), Layout::Home);
        assert!(t.pending.changes.is_empty());
        t.writes(Some(&[tex_a.id]));
        assert_eq!(t.layout(&tex_b, 0), Layout::Home);
        assert!(t.owes());
        t.writes(Some(&[tex_b.id]));
        assert_eq!(t.layout(&tex_b, 0), Layout::Written);
        assert!(!t.owes());
    }

    #[test]
    fn hand_over_widened_transfers_written_layout_to_replacement() {
        let Some(gpu) = Gpu::get() else { return };
        let textures = Textures::new(&gpu.device).expect("textures");
        let [old, new] = [(); 2].map(|()| texture(&textures, 1, 1, 28, TARGET | UNORDERED));
        let mut t = Tracker::default();
        t.enter(true);
        t.state(&old, Range::whole(&old), true, true);
        assert_eq!(t.layout(&old, 0), Layout::Written);
        t.visit(&old, Range::whole(&old));
        t.pending.clear();
        t.after_visit_home(&old, Range::whole(&old));
        t.hand_over_widened(&old, &new);
        assert_eq!(t.layout(&old, 0), Layout::Home);
        assert_eq!(t.layout(&new, 0), Layout::Written);
        assert!(t.pending.changes.iter().any(|c| c.id == new.id && c.from == Layout::Home && c.to == Layout::Written));
        // On subsequent list leave + enter, `old` stays at Home while `new` inherits Written.
        t.leave();
        t.pending.clear();
        t.enter(true);
        assert_eq!(t.layout(&old, 0), Layout::Home);
        assert_eq!(t.layout(&new, 0), Layout::Written);
    }
}
