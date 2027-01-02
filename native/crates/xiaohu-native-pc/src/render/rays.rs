//! Structures rays are traced through (`docs/PC_RENDER.md`, "Structures").
//!
//! The engine describes geometry, asks how big a structure of it gets, takes memory for it, and has it built, updated and made smaller by the
//! console's builder. Here the card's own builder does that, and the engine deals in the card's own addresses: the memory it takes for
//! structures is a [`Field`] of ours. So what it writes into its lists of instances, binds, compares and gives back is right as it stands, and
//! nothing is looked up or exchanged on the way.
//!
//! Three things a PC's builder does not know are done for it here and in the recorder's part ([`super::recorder`], `structures.rs`):
//!
//! * Triangles whose corners are packed in blocks and positions in 8 bytes are unpacked just before a build ([`Geometry`]).
//! * A structure that comes finished in one of the game's files is the console's own. The geometry it was made of comes with it, and it is
//!   built from that.
//! * A program that hit something reads the triangle's corners out of the console's structure. They are kept in a pool beside ours, or its
//!   normal alone ([`wants_normals`]).
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::Hasher;
use std::sync::atomic::{
    AtomicBool, AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Arc, Mutex, MutexGuard, Weak, PoisonError, RwLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory4};
use windows::Win32::System::Memory::{MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, VirtualAlloc, VirtualFree};
use windows::core::{Interface, w};

use super::card::Radeon;
use super::careful::{self, Part};
use super::fast::{Map, Sum};
use super::field::{ALIGN, Field};
use super::handed::{self, Handed};
use super::mapper::Mapper;
use super::space::buffer_desc;
use super::views::Mapped;
use crate::d3d::err;
use crate::engine::parts::{RAY_BUILDS_FAST, RAY_FAR_BEAT, RAY_REFIT_CULL, RAY_STILL_TRACE};
use crate::title::get;

/// Addresses for structures; and for what is kept beside them, which programs reach by 32 bits.
const SPAN: u64 = 2 << 30;
// (`rays.hlsl` computes `low + 256 * offset` in 32 bits with single-carry high increment.)
const _: () = assert!(SPAN <= 1u64 << 32);
const POOL: u64 = 4 << 30;
/// "Nowhere", where a program looks for the triangles it hit.
pub(super) const NOWHERE: u32 = u32::MAX;
/// What the list of places says of a structure whose triangles are not kept. (Of memory without one it says [`NOWHERE`].)
const UNKEPT: u32 = NOWHERE - 1;

/// Kinds of structures, as the API numbers them: one of instances, one of geometry.
pub(super) const TOP: u32 = 0;
const BOTTOM: u32 = 1;
pub(super) const ALLOW_UPDATE: u32 = 1;
pub(super) const ALLOW_COMPACTION: u32 = 2;

const SMALL_BENCH: &str = "XIAOHU_NATIVE_RAY_BENCH_SMALL";
const REFIT_CACHE: &str = "XIAOHU_NATIVE_BLAS_REFIT_CACHE";
const REFIT_SUBMITTED: &str = "XIAOHU_NATIVE_RAY_REFIT_SUBMITTED";

#[cfg(test)]
thread_local! {
    /// [`refit_cache_wanted`] on this thread.
    pub(super) static TEST_REFIT_CACHE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// [`refit_submitted_wanted`] on this thread.
    pub(super) static TEST_REFIT_SUBMITTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `XIAOHU_NATIVE_BLAS_REFIT_CACHE=1` (off by default): cache dynamic BLAS `update_scratch`
/// prebuild sizes and persistent unpacked 16-bit index buffers across `PERFORM_UPDATE` refits.
/// Allocates no `ib_cache` virtual memory when off.
pub(super) fn refit_cache_wanted() -> bool {
    #[cfg(test)]
    if TEST_REFIT_CACHE.get() {
        return true;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| xiaohu_native_core::switch::on(REFIT_CACHE))
}

/// `XIAOHU_NATIVE_RAY_REFIT_SUBMITTED=1` (off by default): a bottom-level `PERFORM_UPDATE` refit
/// only reuses a source BLAS whose build command list has already been handed over to a GPU queue
/// (or is the same recording list), preventing cross-thread refits from reading unbuilt BVH memory
/// (from upstream PR #446, duckey-dev, GPL-3.0-or-later).
pub(super) fn refit_submitted_wanted() -> bool {
    #[cfg(test)]
    if TEST_REFIT_SUBMITTED.get() {
        return true;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on(REFIT_SUBMITTED);
        if on {
            tracing::info!("PC renderer: BLAS refits require a submitted build source ({REFIT_SUBMITTED}=1)");
        }
        on
    })
}

/// Whether the buffers builds work in begin small (`XIAOHU_NATIVE_RAY_BENCH_SMALL=0`: as large as they were). Each recorder that has built has one for good, 256 MiB with
/// eight of them.
pub(super) fn small_bench() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::system::ram::on(SMALL_BENCH))
}

/// The list of places where no rays are traced: nobody looks into it then.
const SHORT_LIST: u64 = 64 << 10;
#[cfg(test)]
thread_local! {
    /// [`short_list`] on this thread.
    static TEST_SHORT_LIST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `XIAOHU_NATIVE_RAY_LIST_SHORT=1`: with ray tracing off the list of places is [`SHORT_LIST`] bytes and not 32 MiB, which lie on the card for good.
fn short_list() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    #[cfg(test)]
    if TEST_SHORT_LIST.get() {
        return true;
    }
    *ON.get_or_init(|| super::limit::in_set("XIAOHU_NATIVE_RAY_LIST_SHORT") || std::env::var_os("XIAOHU_NATIVE_RAY_LIST_SHORT").is_none() && super::hollow::small())
}

/// The bytes of the list of places: a word for every [`ALIGN`] bytes of the structures' memory, if anybody (`on`) looks into it.
fn list_of(on: bool, short: bool, span: u64) -> u64 {
    if on || !short { span / ALIGN * 4 } else { SHORT_LIST }
}

const HOLD_FREED_SWITCH: &str = "XIAOHU_NATIVE_RADEON_HOLD_FREED";
const RADEON_PLACES_SWITCH: &str = "XIAOHU_NATIVE_RADEON_PLACES";
const EXACT_BARRIERS_SWITCH: &str = "XIAOHU_NATIVE_RT_EXACT_BARRIERS";
const PLACED_SWITCH: &str = "XIAOHU_NATIVE_RT_PLACED";
/// Safety cap for freed bottom-level structures held while a top-level structure has not rebuilt yet (512 MiB).
const HELD_CAP: u64 = 512 << 20;
/// Default placed structure buffer size when `XIAOHU_NATIVE_RT_PLACED=1` (640 MiB).
const PLACED_DEFAULT: u64 = 640 << 20;

#[cfg(test)]
thread_local! {
    pub(super) static TEST_HOLD_FREED: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    pub(super) static TEST_BY_CARD: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
    pub(super) static TEST_EXACT_BARRIERS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static TEST_PLACED: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

fn parse_bool_switch(name: &str) -> Option<bool> {
    match std::env::var(name).ok()?.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

/// Whether freed bottom-level structures wait until every living top-level scene has rebuilt (or been freed).
/// On by itself on Radeon cards under Windows (`XIAOHU_NATIVE_RADEON_HOLD_FREED=0` turns it off, `1` turns it on everywhere).
fn hold_freed_wanted(radeon: Option<Radeon>) -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_HOLD_FREED.get() {
        return v;
    }
    parse_bool_switch(HOLD_FREED_SWITCH).unwrap_or_else(|| radeon.is_some() && !crate::panels::on_wine())
}

/// Whether the list of structure places lives in a default-heap Enhanced-Barriers buffer updated by `WriteBufferImmediate`
/// (`XIAOHU_NATIVE_RADEON_PLACES`: on by itself on Radeon cards under Windows when supported on both DIRECT and COMPUTE queues).
fn places_by_card_wanted(radeon: Option<Radeon>) -> bool {
    #[cfg(test)]
    if let Some(v) = TEST_BY_CARD.get() {
        return v;
    }
    if let Some(v) = parse_bool_switch(RADEON_PLACES_SWITCH) {
        return v;
    }
    if let Some(v) = parse_bool_switch("XIAOHU_NATIVE_RX9000_PLACES") {
        return v;
    }
    careful::on(Part::Places) || (radeon.is_some() && !crate::panels::on_wine())
}

/// Whether `device` supports `WriteBufferImmediate` on both DIRECT and COMPUTE command lists.
fn supports_write_immediate(device: &ID3D12Device) -> bool {
    const BOTH: i32 = D3D12_COMMAND_LIST_SUPPORT_FLAG_DIRECT.0 | D3D12_COMMAND_LIST_SUPPORT_FLAG_COMPUTE.0;
    let mut opts = D3D12_FEATURE_DATA_D3D12_OPTIONS3::default();
    // SAFETY: plain D3D12 feature query into our stack struct.
    let ok = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS3, (&raw mut opts).cast(), size_of_val(&opts) as u32) }.is_ok();
    ok && (opts.WriteBufferImmediateSupportFlags.0 & BOTH) == BOTH
}

/// `XIAOHU_NATIVE_RT_EXACT_BARRIERS=1` (off by default): emits exact Enhanced Barriers around acceleration-structure
/// builds, copies, postbuild info, and every shader pass that binds a ray-tracing structure.
pub(super) fn exact_barriers() -> bool {
    #[cfg(test)]
    if TEST_EXACT_BARRIERS.get() {
        return true;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on(EXACT_BARRIERS_SWITCH);
        if on {
            tracing::info!("PC renderer: exact acceleration-structure barriers around builds and ray passes ({EXACT_BARRIERS_SWITCH}=1)");
        }
        on
    })
}

/// `XIAOHU_NATIVE_RT_PLACED` (off by default): `1` uses a 640 MiB placed buffer for ray structures instead of the 2 GiB
/// reserved tiled resource; a number `<MiB>` chooses that size (64..=2048 MiB).
fn placed_span() -> Option<u64> {
    #[cfg(test)]
    if let Some(span) = TEST_PLACED.get() {
        return Some(span);
    }
    let raw = std::env::var(PLACED_SWITCH).ok()?;
    let trimmed = raw.trim().to_ascii_lowercase();
    match trimmed.as_str() {
        "" | "0" | "off" | "false" | "no" => None,
        "1" | "on" | "true" | "yes" => Some(PLACED_DEFAULT),
        _ => trimmed.parse::<u64>().ok().filter(|&mib| mib > 0).map(|mib| mib.clamp(64, 2048) << 20),
    }
}

/// So many answers of the builder are kept ([`Rays::sizes`]). With more all of them go: that many different ones are a sign that few come again.
const ANSWERS: usize = 1 << 16;
#[cfg(test)]
thread_local! {
    /// [`keeps_sizes`] on this thread.
    pub(super) static TEST_SIZES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `XIAOHU_NATIVE_RAY_SIZES_KEPT=1` (off until it is measured): what the card's builder said of a structure's size is not asked again for one of the same shape.
/// The engine asks 40 to 150 times a frame, nearly always for shapes it asked for before.
/// (Whose idea it is: CREDITS.md. Written anew here.)
fn keeps_sizes() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    #[cfg(test)]
    if TEST_SIZES.get() {
        return true;
    }
    *ON.get_or_init(|| xiaohu_native_core::switch::on("XIAOHU_NATIVE_RAY_SIZES_KEPT"))
}

const NORMALS: &str = "XIAOHU_NATIVE_RAY_NORMALS";
/// The programs that look a hit's triangle up all find a normal there, too ([`the_programs_find_normals`]).
static FOUND: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
thread_local! {
    /// Structures made on this thread are taken to have such programs.
    pub(super) static TEST_NORMALS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `XIAOHU_NATIVE_RAY_NORMALS=1`: beside a structure each triangle's normal is kept, 4 bytes, and not its corners, 36. It is all that the six programs that look
/// there make of them. They have to be newer ones than those of 4.1.1 ([`super::renewed`]); a pack for a Radeon has its own, and corners stay there.
pub(super) fn wants_normals() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| super::limit::in_set(NORMALS))
}

/// Said before the first [`Rays`] is made: whether each of those programs, as the pack hands it out, finds normals. Else corners are kept as ever.
pub(super) fn the_programs_find_normals(they_do: bool) {
    FOUND.store(they_do, Relaxed);
    if wants_normals() {
        let what = if they_do { "a triangle's normal is kept beside its structure, 4 bytes in place of 36" } else { "corners are kept as before, for a program of this pack finds nothing else" };
        tracing::info!("PC renderer: {NORMALS}=1: {what}");
    }
}

fn normals_are_kept() -> bool {
    #[cfg(test)]
    if TEST_NORMALS.get() {
        return true;
    }
    FOUND.load(Relaxed)
}

/// The bytes beside a structure of so many geometries and triangles, with the words in front of them (`rays.hlsl`).
fn beside_of(normals: bool, geometries: u64, triangles: u64) -> u64 {
    if normals { 4 * (geometries + 3) + 4 * triangles } else { 4 * (geometries + 2) + 36 * triangles }
}

const FAST_TRACE: u32 = 4;
const FAST_BUILD: u32 = 8;
const PERFORM_UPDATE: u32 = 0x20;
/// The flags a PC has. (The engine's others are the console's own.)
const KNOWN: u32 = 0x3f;

/// What a structure is built for by its flags: 0 to be traced fast, 1 to be built fast, 2 neither.
pub(super) fn made_for(flags: u32) -> usize {
    if flags & FAST_TRACE != 0 { 0 } else if flags & FAST_BUILD != 0 { 1 } else { 2 }
}

/// Formats the console has and a PC does not: numbers of corners packed in blocks (a PC's "16 bits of any kind"), positions in 8 bytes (a
/// PC's two floats).
const PACKED: u32 = 53;
const SMALL: u32 = 16;
const NUMBERS_16: u32 = 57;
const NUMBERS_32: u32 = 42;
const FLOATS_3: u32 = 6;
/// The bytes in front of positions in 8 bytes that say how to read them.
pub(super) const SMALL_HEAD: u64 = 32;
/// Words before a packed buffer's blocks, and the least it has behind them.
pub(super) const PACKED_HEAD: u64 = 12;

/// What a structure is made of: the API's description of it, as the engine has written it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Inputs {
    pub(super) kind: u32,
    pub(super) flags: u32,
    /// Geometries, or instances.
    pub(super) count: u32,
    /// Geometries: one behind the other (0), or an address for each.
    layout: u32,
    /// Where they are.
    pub(super) at: u64,
}

/// How a structure of instances is built that the engine wants fast to build (`XIAOHU_NATIVE_PC_RENDER_TOP_BUILD`, a trial). By Direct3D's rule of thumb
/// one to be traced fast takes two to three times as long as one of which nothing is said, and one to be built fast a half to a third as long.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tops {
    /// To be traced fast: what is done where nothing is asked.
    Traced,
    /// `1`: as the engine asks.
    Asked,
    /// `2`: neither.
    Between,
}

impl Tops {
    fn said(value: Option<&str>) -> Tops {
        match value.map(str::trim) {
            Some("1") => Tops::Asked,
            Some("2") => Tops::Between,
            _ => Tops::Traced,
        }
    }

    fn wanted() -> Tops {
        static SAID: std::sync::OnceLock<Tops> = std::sync::OnceLock::new();
        *SAID.get_or_init(|| {
            let tops = Tops::said(std::env::var("XIAOHU_NATIVE_PC_RENDER_TOP_BUILD").ok().as_deref());
            match tops {
                Tops::Traced => {}
                Tops::Asked => tracing::info!("PC renderer: structures of instances are built as the engine asks"),
                Tops::Between => tracing::info!("PC renderer: structures of instances are built neither to be traced fast nor to be built fast"),
            }
            tops
        })
    }

    /// The flags for the card's builder, for the engine's.
    fn flags(self, flags: u32) -> u32 {
        match self {
            _ if flags & FAST_BUILD == 0 => flags,
            Tops::Traced => flags & !FAST_BUILD | FAST_TRACE,
            Tops::Asked => flags,
            Tops::Between => flags & !(FAST_BUILD | FAST_TRACE),
        }
    }
}

const MINIMIZE_MEMORY: u32 = 0x10;
/// So much has to be free on the card for [`still_ones_traced`] to do anything, textures that are only kept counted as free: the line below which the card is short
/// of memory, and as much again for a world that comes into sight. (Its structures stand at their first size for some seconds, and some of them twice.)
const ROOMY: u64 = 2 * super::card::SHORT;

#[cfg(test)]
thread_local! {
    /// The switch is on for this thread, with so much room on the card.
    pub(super) static TEST_ROOM: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    /// Per-thread override for [`RAY_STILL_TRACE`] in unit tests (`None`: follow the part).
    pub(super) static TEST_STILL_TRACE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

/// Whether [`RAY_STILL_TRACE`] is active just now.
#[inline]
pub(super) fn still_trace_on() -> bool {
    #[cfg(test)]
    if let Some(on) = TEST_STILL_TRACE.get() {
        return on;
    }
    RAY_STILL_TRACE.on()
}

/// `XIAOHU_NATIVE_RAY_STILL_TRACED=1` (off until it is measured), beside `XIAOHU_NATIVE_RT_SMALL_FILES=1`: a structure of a file is built to be traced fast and for
/// nothing else. The game asks for the least memory in the same breath, which may make rays slower (Direct3D's own words for that flag). It is built once, and
/// traced for as long as it is there. What it takes more is gone when it has been copied to its real size; where less than [`ROOMY`] is free it stays as the
/// game asks. (Whose idea it is: CREDITS.md.)
pub(super) fn still_ones_traced() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = xiaohu_native_core::switch::on("XIAOHU_NATIVE_RAY_STILL_TRACED");
        if on {
            tracing::info!("PC renderer: structures of files are built for tracing alone while {} MiB are free on the card (XIAOHU_NATIVE_RAY_STILL_TRACED=1)", ROOMY >> 20);
        }
        on
    })
}

/// The room there is for that, if it is wanted.
fn room_for_tracing() -> Option<u64> {
    #[cfg(test)]
    if let Some(room) = TEST_ROOM.get() {
        return Some(room);
    }
    still_ones_traced().then(super::card::room)
}

/// Room on the card for [`RAY_STILL_TRACE`] file builds, if the part is active.
fn room_for_still_trace() -> Option<u64> {
    #[cfg(test)]
    if let Some(room) = TEST_ROOM.get() {
        return still_trace_on().then_some(room);
    }
    still_trace_on().then(super::card::room)
}

/// Whether one with these flags is built for tracing alone, with so much `room` on the card.
fn for_tracing_alone(flags: u32, room: u64) -> bool {
    room >= ROOMY && flags & (ALLOW_UPDATE | ALLOW_COMPACTION | MINIMIZE_MEMORY) == ALLOW_COMPACTION | MINIMIZE_MEMORY
}

/// Whether a static file structure (`of_file`, with or without compaction) drops `MINIMIZE_MEMORY` while `room` is free.
fn file_for_tracing_alone(flags: u32, room: u64) -> bool {
    room >= ROOMY && flags & (ALLOW_UPDATE | MINIMIZE_MEMORY) == MINIMIZE_MEMORY
}

/// Promotes a long-lived static engine BLAS (`ALLOW_COMPACTION | FAST_BUILD`, no `ALLOW_UPDATE`) to `FAST_TRACE`.
/// Leaves TLAS (`TOP`), updatable/skinned BLASes (`ALLOW_UPDATE`), static file BLASes (`FAST_TRACE | MINIMIZE_MEMORY`),
/// and uncompacted `FAST_BUILD` structures untouched.
fn promote_still_flags(kind: u32, flags: u32, still_trace: bool) -> u32 {
    if still_trace && kind == BOTTOM && flags & (ALLOW_UPDATE | ALLOW_COMPACTION | FAST_BUILD) == ALLOW_COMPACTION | FAST_BUILD {
        (flags & !(FAST_BUILD | MINIMIZE_MEMORY)) | FAST_TRACE
    } else {
        flags
    }
}

/// How far builds, and the programs of ours before them, hold up the rest of the card (`XIAOHU_NATIVE_STRUCTURE_WAITS`, a trial).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Waits {
    /// Between any two parts of it everything waits for everything ([`barrier`]): what is done where nothing is asked.
    All,
    /// `1`: each part waits for those whose work it reads, and no caches but theirs are emptied. In front of the whole and behind it everything waits.
    Own,
    /// `2`: and what the engine draws behind it need not wait for the builds; what computes, copies or builds does. Not on an RX 6000, where nothing is to
    /// run beside builds ([`Rays::at_once`]).
    Beside,
}

impl Waits {
    fn said(value: Option<&str>, radeon: Option<Radeon>) -> Waits {
        match value.map(str::trim) {
            Some("1") => Waits::Own,
            Some("2") if radeon == Some(Radeon::Rdna2) => Waits::Own,
            Some("2") => Waits::Beside,
            _ => Waits::All,
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The switch's value for the [`Rays`] made on this thread.
    pub(super) static TEST_WAITS: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

fn waits(radeon: Option<Radeon>) -> Waits {
    #[cfg(test)]
    if let Some(value) = TEST_WAITS.get() {
        return Waits::said(Some(value), radeon);
    }
    let said = Waits::said(std::env::var("XIAOHU_NATIVE_STRUCTURE_WAITS").ok().as_deref(), radeon);
    match said {
        Waits::All => {}
        Waits::Own => tracing::info!("PC renderer: the parts of a build of structures for rays wait for each other alone (XIAOHU_NATIVE_STRUCTURE_WAITS)"),
        Waits::Beside => tracing::info!("PC renderer: the parts of a build of structures for rays wait for each other alone, and draws do not wait for them (XIAOHU_NATIVE_STRUCTURE_WAITS=2)"),
    }
    said
}

impl Inputs {
    /// A structure rays go through without hitting anything.
    pub(super) fn of_nothing() -> Inputs {
        Inputs { kind: BOTTOM, flags: FAST_TRACE, count: 0, layout: 0, at: 0 }
    }

    #[cfg(test)]
    pub(super) fn new(kind: u32, flags: u32, count: u32, at: u64) -> Inputs {
        Inputs { kind, flags, count, layout: 0, at }
    }

    /// The flags for the card's builder without [`RAY_STILL_TRACE`] promotion.
    pub(super) fn wanted_raw(&self) -> u32 {
        let flags = self.flags & KNOWN & !PERFORM_UPDATE;
        if self.kind == TOP { Tops::wanted().flags(flags) } else { flags }
    }

    /// The flags for the card's builder. Rays go through the structures of instances many times a frame, and they are small: they are built to
    /// be traced fast, not to be built fast ([`Tops`]). Static BLAS promotion requires [`ROOMY`] free card memory so 6-8 GB cards stay compact.
    pub(super) fn wanted(&self) -> u32 {
        let promote = room_for_still_trace().is_some_and(|room| room >= ROOMY);
        promote_still_flags(self.kind, self.wanted_raw(), promote)
    }

    /// The same for a structure that can be made smaller. (Not one that is brought up to date: on some cards it must not be both.)
    fn to_go_small(self) -> Inputs {
        if self.flags & ALLOW_UPDATE != 0 { self } else { Inputs { flags: self.flags | ALLOW_COMPACTION, ..self } }
    }

    fn goes_small(&self) -> bool {
        self.kind == BOTTOM && self.flags & (ALLOW_UPDATE | ALLOW_COMPACTION) == ALLOW_COMPACTION
    }

    /// The geometries of a structure (none of one of instances).
    ///
    /// # Safety
    /// The engine's own, alive for the call.
    pub(super) unsafe fn geometries(&self) -> Vec<Geometry> {
        if self.kind == TOP || self.at == 0 {
            return Vec::new();
        }
        // SAFETY: the caller's: so many descriptions, or addresses of them, of seven words each.
        (0..self.count as usize)
            .map(|i| unsafe { Geometry(if self.layout == 0 { get(self.at as usize + 56 * i) } else { get(get::<usize>(self.at as usize + 8 * i)) }) })
            .collect()
    }

    /// All that the builder goes by when it says how much a structure takes: no address, but whether there is one.
    fn shape_with(&self, flags: u32, geometries: &[Geometry], to: &mut Vec<u64>) {
        to.clear();
        to.push(u64::from(self.kind) << 32 | u64::from(flags));
        to.push(if self.kind == TOP { self.count.into() } else { geometries.len() as u64 });
        for g in geometries {
            let (formats, counts) = if g.of_triangles() { (g.0[2], g.0[3]) } else { (0, g.0[1]) };
            to.extend([g.0[0], u64::from(g.transform() != 0), formats, counts, g.stride()]);
        }
    }

    /// A number for all that must be the same for a structure to be brought up to date and not built anew.
    pub(super) fn sum_with(&self, flags: u32, geometries: &[Geometry]) -> u64 {
        let mut sum = Sum::default();
        sum.write_u32(self.kind);
        sum.write_u32(flags);
        // (Instances come and go: a structure of them is always built.)
        sum.write_u32(if self.kind == TOP { 0 } else { self.count });
        for g in geometries {
            let [kind, transform, formats, counts, ..] = g.0;
            [kind, u64::from(transform != 0), formats, counts].iter().for_each(|&w| sum.write_u64(w));
        }
        sum.finish()
    }

    #[cfg(test)]
    pub(super) fn sum(&self, geometries: &[Geometry]) -> u64 {
        self.sum_with(self.wanted(), geometries)
    }
}

/// One geometry of a structure: the API's description with the console's formats in it. In words of 8 bytes: what it is and its flags; where
/// it is moved to (an address of 3 rows of 4 floats, or 0); the formats of the corners' numbers and of the corners; how many of each; where the
/// numbers are; where the corners are; from one to the next. Boxes have how many, where, and from one to the next from the second word on.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Geometry(pub(super) [u64; 7]);

impl Geometry {
    /// (Everything else the API knows is boxes.)
    pub(super) fn of_triangles(&self) -> bool {
        self.0[0] as u32 == 0
    }
    pub(super) fn transform(&self) -> u64 {
        if self.of_triangles() { self.0[1] } else { 0 }
    }
    /// The formats of the corners' numbers and of the corners.
    fn formats(&self) -> (u32, u32) {
        (self.0[2] as u32, (self.0[2] >> 32) as u32)
    }
    /// How many numbers of corners and how many corners there are.
    pub(super) fn counts(&self) -> (u32, u32) {
        let (numbers, corners) = (self.0[3] as u32, (self.0[3] >> 32) as u32);
        (if self.formats().0 == 0 { 0 } else { numbers }, corners)
    }
    pub(super) fn numbers_at(&self) -> u64 {
        self.0[4]
    }
    /// Where the corners (or the boxes) are.
    pub(super) fn corners_at(&self) -> u64 {
        if self.of_triangles() { self.0[5] } else { self.0[2] }
    }
    /// Bytes from one corner (or box) to the next. (The highest of the 16 bits the console has for it says something else.)
    pub(super) fn stride(&self) -> u64 {
        if self.of_triangles() { self.0[6] & 0x7fff } else { self.0[3] }
    }
    /// A packed triangle's first and last corner change places.
    pub(super) fn turned(&self) -> bool {
        self.of_triangles() && self.0[6] & 0x8000 != 0
    }
    pub(super) fn packed(&self) -> bool {
        self.of_triangles() && self.formats().0 == PACKED
    }
    pub(super) fn small(&self) -> bool {
        self.of_triangles() && self.formats().1 == SMALL
    }

    pub(super) fn triangles(&self) -> u32 {
        if !self.of_triangles() {
            return 0;
        }
        let (numbers, corners) = self.counts();
        (if self.formats().0 == 0 { corners } else { numbers }) / 3
    }

    /// The bytes its corners' numbers take when they are unpacked (two triangles at a time), and its corners.
    pub(super) fn unpacked(&self) -> [u64; 2] {
        let numbers = if self.packed() { 12 * u64::from(self.triangles().div_ceil(2)) } else { 0 };
        let corners = if self.small() { 12 * u64::from(self.counts().1) } else { 0 };
        [numbers, corners].map(|n| n.next_multiple_of(ALIGN))
    }

    /// Bytes of one corner (or box) in the source buffer, as read by DXR and `rays.hlsl`.
    fn corner_element_bytes(&self) -> u64 {
        if !self.of_triangles() {
            return 24;
        }
        match self.formats().1 {
            FLOATS_3 => 12,
            SMALL | 10 | 11 | 13 => 8,
            34 | 35 | 37 | 24 | 28 | 31 => 4,
            49 | 51 => 2,
            _ => 12,
        }
    }

    /// The bytes of its corners' numbers and of its corners, as the engine has them, at least.
    /// For `PACKED` numbers, prefer [`Self::packed_bytes`] which reads the block count, triangle count,
    /// and block vertex-list offsets from the data head (or falls back to the buffer's own size).
    pub(super) fn bytes(&self) -> [u64; 2] {
        let (numbers, corners) = self.counts();
        let of_numbers = match self.formats().0 {
            0 => 0,
            PACKED => PACKED_HEAD + 4 * u64::from(self.triangles()),
            NUMBERS_32 => 4 * u64::from(numbers),
            _ => 2 * u64::from(numbers),
        };
        let all = if self.of_triangles() { u64::from(corners) } else { self.0[1] };
        let stride = self.stride();
        let of_corners = if all == 0 { 0 } else { (all - 1).saturating_mul(stride).saturating_add(self.corner_element_bytes()).max(all.saturating_mul(stride)) };
        [of_numbers, of_corners]
    }

    /// True byte length of a `PACKED` triangle-index buffer starting at `address`: reads `blocks` at `+0`,
    /// `described` at `+4`, and each block's vertex-list start from the `16 * blocks` records so the 16-bit
    /// corner numbers behind the triangle words are covered too. When the processor cannot read the head (or
    /// all block records), falls back to the safe upper bound `cap` from the title's buffer/memory size. `cap` is told how much is enough.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn packed_bytes(&self, address: u64, read: impl FnMut(u64, &mut [u8]) -> bool, cap: impl Fn(u64) -> Option<u64>) -> u64 {
        self.packed_length(address, read, cap).0
    }

    /// [`Self::packed_bytes`], and whether that is what the list itself says: its head and all of its blocks were read and say something. Only such a
    /// length is the same as long as the list is (`engine::parts::RAY_LENGTHS_KEPT`); what stands in for it is a guess for the moment.
    pub(super) fn packed_length(&self, address: u64, mut read: impl FnMut(u64, &mut [u8]) -> bool, cap: impl Fn(u64) -> Option<u64>) -> (u64, bool) {
        let step = super::space::STEP;
        if !self.packed() || self.counts().0 == 0 {
            return (self.bytes()[0], false);
        }
        let mut head = [0u8; PACKED_HEAD as usize];
        if !read(address, &mut head) {
            return (cap(step).unwrap_or_else(|| self.bytes()[0]).min(step), false);
        }
        let h0 = u32::from_le_bytes(head[0..4].try_into().unwrap());
        let h1 = u32::from_le_bytes(head[4..8].try_into().unwrap());
        let blocks = u64::from(h0 & 0x1ffff);
        let described = u64::from(h1);
        if blocks == 0 || described == 0 {
            return (cap(PACKED_HEAD).map_or(PACKED_HEAD, |c| PACKED_HEAD.min(c)), false);
        }
        let blocks_end = PACKED_HEAD.saturating_add(16 * blocks);
        let words_end = blocks_end.saturating_add(4 * described);
        if words_end > step {
            return (cap(step).unwrap_or(PACKED_HEAD).min(step), false);
        }
        let mut max_first = 0u64;
        let mut buf = [0u8; 64 * 16];
        let mut done = 0u64;
        while done < blocks {
            let n = (blocks - done).min(64);
            let slice = &mut buf[..(n * 16) as usize];
            if !read(address.saturating_add(PACKED_HEAD + done * 16), slice) {
                return (cap(step).unwrap_or(words_end).min(step), false);
            }
            for rec in slice.chunks_exact(16) {
                let w0 = u32::from_le_bytes(rec[0..4].try_into().unwrap());
                let w1 = u32::from_le_bytes(rec[4..8].try_into().unwrap());
                let first = u64::from(((w0 >> 14) & 1) << 16 | (w1 & 0xffff));
                max_first = max_first.max(first);
            }
            done += n;
        }
        // Each triangle's 7-bit local corner index adds 0..=127 to its block's `first` entry.
        let upper = words_end.saturating_add(2 * (max_first + 128)).next_multiple_of(4);
        // (What the title's buffer has behind it is part of the answer: a buffer that is made anew is one the engine builds anew of.)
        (cap(upper).map_or(upper, |c| upper.min(c)).min(step), true)
    }

    /// What a packed list of triangles is known by from one update to the next: where it is, and its counts as the engine has them.
    pub(super) fn packed_key(&self) -> [u64; 2] {
        [self.0[4], self.0[3]]
    }

    /// For the card: `places` are where it is moved to, its corners' numbers and its corners (or boxes), the way the card takes them.
    pub(super) fn for_card(&self, places: [u64; 3]) -> D3D12_RAYTRACING_GEOMETRY_DESC {
        let [transform, numbers_at, corners_at] = places;
        let flags = D3D12_RAYTRACING_GEOMETRY_FLAGS((self.0[0] >> 32) as i32 & 3);
        if !self.of_triangles() {
            let boxes = D3D12_RAYTRACING_GEOMETRY_AABBS_DESC {
                AABBCount: self.0[1],
                AABBs: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: corners_at, StrideInBytes: self.stride() },
            };
            return D3D12_RAYTRACING_GEOMETRY_DESC {
                Type: D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS,
                Flags: flags,
                Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 { AABBs: boxes },
            };
        }
        let (numbers, corners) = self.counts();
        let (of_numbers, of_corners) = self.formats();
        let triangles = D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
            Transform3x4: transform,
            IndexFormat: DXGI_FORMAT(if self.packed() { NUMBERS_16 } else { of_numbers } as i32),
            VertexFormat: DXGI_FORMAT(self.corners_format() as i32),
            IndexCount: if self.packed() { 3 * self.triangles() } else { numbers },
            VertexCount: corners,
            IndexBuffer: numbers_at,
            VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: corners_at, StrideInBytes: if of_corners == SMALL { 12 } else { self.stride() } },
        };
        D3D12_RAYTRACING_GEOMETRY_DESC { Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES, Flags: flags, Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 { Triangles: triangles } }
    }

    /// The format of its corners on the card.
    pub(super) fn corners_format(&self) -> u32 {
        if self.small() { FLOATS_3 } else { self.formats().1 }
    }
    /// The bytes of one of its corners' numbers on the card.
    pub(super) fn number_bytes(&self) -> u32 {
        match self.formats().0 {
            0 => 0,
            NUMBERS_32 => 4,
            _ => 2,
        }
    }
}

/// What a structure was built as.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Built {
    pub(super) flags: u32,
    /// See [`Inputs::sum`].
    pub(super) sum: u64,
    /// Made smaller since.
    pub(super) small: bool,
    /// Cached `UpdateScratchDataSizeInBytes` from the build's prebuild query.
    pub(super) update_scratch: u64,
}

/// Cached unpacked 16-bit index buffer for an updatable BLAS sub-geometry.
#[derive(Clone, Debug)]
struct CachedIb {
    key: (u64, u32, u32, bool),
    off: u64,
    bytes: u64,
    /// Recording list (`listing::number()`) that scheduled `Step::Triangles` into `off`.
    list: u64,
    /// Flipped to `true` once `list` is handed over to a GPU queue ([`ran`]).
    /// Entries whose list has not been handed over only hit on `list` itself, so an unsubmitted
    /// list never leaves another list reading an unfilled buffer.
    ready: Arc<AtomicBool>,
}

static PENDING_IBS: Mutex<Vec<(u64, Weak<AtomicBool>)>> = Mutex::new(Vec::new());
static HAS_PENDING_IB: AtomicBool = AtomicBool::new(false);

fn pending_ib_ready(list: u64) -> Arc<AtomicBool> {
    let mut pending = PENDING_IBS.lock().unwrap_or_else(|e| e.into_inner());
    pending.retain(|(_, w)| w.strong_count() > 0);
    if let Some((_, w)) = pending.iter().find(|(n, _)| *n == list)
        && let Some(ready) = w.upgrade()
    {
        return ready;
    }
    let ready = Arc::new(AtomicBool::new(false));
    pending.push((list, Arc::downgrade(&ready)));
    HAS_PENDING_IB.store(true, Release);
    ready
}

/// List `list` has been handed over to a GPU queue: any unpacked index buffers recorded in it
/// now count as filled for subsequent `PERFORM_UPDATE` refits.
pub(super) fn ran(list: u64) {
    if !HAS_PENDING_IB.load(Acquire) {
        return;
    }
    let mut pending = PENDING_IBS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = pending.iter().position(|(n, _)| *n == list) {
        let (_, w) = pending.swap_remove(i);
        if let Some(ready) = w.upgrade() {
            ready.store(true, Release);
        }
    }
    pending.retain(|(_, w)| w.strong_count() > 0);
    if pending.is_empty() {
        HAS_PENDING_IB.store(false, Release);
    }
}

/// The first of the structures' addresses have no memory: they are names of [`NAME`] bytes for structures of files, which lie elsewhere, and somewhere
/// else later. The list of places says where, in the entry behind the name's own.
/// Static file BLAS compaction via handle indirection (Avngr001, GPL-3.0).
const NAMES: u64 = 16 << 20;
const NAME: u64 = 2 * ALIGN;

struct Names {
    free: Vec<u64>,
    /// Those whose memory was taken for a structure that is built for tracing alone ([`still_ones_traced`]). (Said as a name is dealt out, and once: the card may
    /// be full by the time it is built.)
    alone: HashSet<u64>,
    /// Given back in which frame.
    leaving: VecDeque<(u64, u64)>,
}

/// The one in front, if it is its turn.
fn next_if<T>(all: &mut VecDeque<T>, turn: impl Fn(&T) -> bool) -> Option<T> {
    if all.front().is_some_and(turn) { all.pop_front() } else { None }
}

/// Where a structure lies that goes by a name.
#[derive(Clone, Copy, Debug)]
struct Lies {
    at: u64,
    bytes: u64,
    /// No other has this number, whatever name it goes by.
    id: u64,
    /// The card was asked how small it can be.
    asked: bool,
}

/// A name, and whose it was then.
type Which = (u64, u64);

fn lies_of(taken: &HashMap<u64, Taken>, (at, id): Which) -> Option<Lies> {
    taken.get(&at)?.lies.filter(|l| l.id == id)
}

/// Something the card does in a list, which some lists are through with before others that began earlier.
struct PendingList {
    list: Handed,
    /// The frame it was first seen to be handed over in.
    since: Option<u64>,
}

impl PendingList {
    fn new(list: u64) -> PendingList {
        PendingList { list: handed::of(list), since: None }
    }

    /// Nothing more comes of it: the card is through with it, or it never runs.
    fn is_over(&mut self, now: u64) -> bool {
        if self.since.is_none() && self.list.is_over() {
            self.since = Some(now);
        }
        self.list.is_lost() || self.since.is_some_and(|since| since + super::field::FRAMES <= now)
    }
}

/// The card was asked for the size of a structure, and writes it under a number.
struct Asked {
    list: PendingList,
    number: u64,
    which: Which,
}

/// A structure is copied to where it stays.
struct Moving {
    list: PendingList,
    which: Which,
    to: u64,
    bytes: u64,
}

/// Structures of files on their way from where they were built to where they stay. The oldest are in front.
struct Small {
    /// The card writes smaller sizes here, for the processor: numbers of 8 bytes.
    buffer: ID3D12Resource,
    cpu: usize,
    /// Numbers nobody writes.
    free: Vec<u64>,
    asked: Vec<Asked>,
    known: VecDeque<(Which, u64)>,
    /// Since which frame the first of them is.
    since: u64,
    /// There was no room for a copy: none is tried before this frame.
    later: u64,
    moving: Vec<Moving>,
    /// Where those lay that have moved: since which frame, where, and how many bytes.
    old: VecDeque<(u64, u64, u64)>,
    /// All bytes of these.
    waits: u64,
    /// [`TWICE`].
    twice_at_most: u64,
}

/// What a small structure of instances was built of, for us to build it again: the engine's descriptions as they were, in the pool.
#[derive(Clone, Debug)]
pub(super) struct Kept {
    pub(super) of: Inputs,
    pub(super) place: u64,
    /// The structures it names, each with its number. (Names and addresses are dealt out again, and the list of places says of a new one that it is built as soon as
    /// that is recorded. A list of ours that runs before it would have the builder go through memory nobody has written.)
    names: Arc<[Which]>,
}

impl Kept {
    fn bytes(&self) -> u64 {
        INSTANCE * u64::from(self.of.count)
    }
}

/// What a top-level structure holds once the lists recorded so far have run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SceneContent {
    /// Never built yet.
    #[default]
    Never,
    /// Built with zero instances (every ray misses; points at no bottom-level structure).
    Empty,
    /// Built with instances at this monotonic `TopHistory::order`.
    Instances(u64),
}

/// The engine has one of instances built in a list that is not seen to be handed over yet.
struct Next {
    frame: u64,
    /// The list's number, and what becomes of it.
    on: u64,
    list: Handed,
    kept: Option<Kept>,
    content: SceneContent,
}

/// When a structure of instances was built.
#[derive(Default)]
struct TopBuilt {
    /// The frame of the last list that built it and was handed over.
    sure: Option<u64>,
    /// What that last handed-over build put into this top-level structure.
    content: SceneContent,
    /// What that one was built of.
    kept: Option<Kept>,
    next: Option<Next>,
    /// The frame a program last read it in.
    read: u64,
    /// The one we built since, which programs get in its place: where, and how many bytes.
    ours: Option<(u64, u64)>,
}

/// What structures of instances leave behind.
#[derive(Default)]
struct Left {
    kept: Vec<Kept>,
    ours: Vec<(u64, u64)>,
}

impl TopBuilt {
    fn look(&mut self, left: &mut Left) {
        if !self.next.as_ref().is_some_and(|n| n.list.is_over() || n.list.is_lost()) {
            return;
        }
        let Some(next) = self.next.take() else { return };
        if next.list.is_lost() {
            left.kept.extend(next.kept);
        } else {
            left.kept.extend(std::mem::replace(&mut self.kept, next.kept));
            left.ours.extend(self.ours.take());
            self.sure = Some(next.frame);
            self.content = next.content;
        }
    }

    fn goes(self, left: &mut Left) {
        left.kept.extend(self.kept);
        left.kept.extend(self.next.and_then(|n| n.kept));
        left.ours.extend(self.ours);
    }

    /// The engine has it built in a list that may run yet.
    fn is_on_its_way(&self) -> bool {
        self.next.as_ref().is_some_and(|n| !n.list.is_lost())
    }

    /// For the lists that ran.
    fn oldest(&self) -> Option<u64> {
        self.sure.or(self.next.as_ref().map(|n| n.frame))
    }

    /// Oldest non-empty instance-build order that this top-level structure (or a live pending build of it) may still hold.
    fn oldest_content_order(&self) -> Option<u64> {
        let pending = self.next.as_ref().filter(|n| !n.list.is_lost()).map(|n| n.content);
        match (self.content, pending) {
            (SceneContent::Instances(a), Some(SceneContent::Instances(b))) => Some(a.min(b)),
            (SceneContent::Instances(a), _) => Some(a),
            (_, Some(SceneContent::Instances(b))) => Some(b),
            _ => None,
        }
    }

    /// Whether an empty scene owning this top-level structure must rebuild it to empty because it was never built or still holds instances.
    fn is_stale_for_empty(&self) -> bool {
        if let Some(next) = self.next.as_ref().filter(|n| !n.list.is_lost()) {
            return !matches!(next.content, SceneContent::Empty);
        }
        matches!(self.content, SceneContent::Never | SceneContent::Instances(_))
    }

    /// Somebody may still read it: it was built or read not long ago, or we can build it again, and then old places do not wait for it for long.
    fn is_in_use(&self, now: u64) -> bool {
        let newest = self.next.as_ref().filter(|n| !n.list.is_lost()).map(|n| n.frame).or(self.sure);
        self.kept.is_some() || newest.unwrap_or(0).max(self.read) + IN_USE > now
    }
}

/// One we build again.
struct Again {
    list: PendingList,
    /// The frame it is recorded in, and the one of the engine's it is built of: which, and since when.
    now: u64,
    of: (u64, u64),
    to: u64,
    bytes: u64,
}

/// Structures of instances, by their places.
struct TopHistory {
    built: HashMap<u64, TopBuilt>,
    again: Vec<Again>,
    /// What was built up to this frame may name places that are somebody else's by now.
    lost: Option<u64>,
    /// Monotonic counter shared by top-level non-empty builds and freed bottom-level structure retirements.
    order: u64,
    /// Non-empty top-level builds at or before this order may point at bottom-level structures released early under memory pressure.
    lost_order: Option<u64>,
}

impl Default for TopHistory {
    fn default() -> Self {
        Self { built: HashMap::new(), again: Vec::new(), lost: None, order: 1, lost_order: None }
    }
}

/// A freed bottom-level structure held back until every living top-level scene has rebuilt past `cleared_order`.
struct HeldBlas {
    at: u64,
    len: u64,
    lies: Option<Lies>,
    beside: Option<(u64, u64)>,
    unpacked_ibs: Vec<(u64, u64)>,
    since_frame: u64,
    /// Order assigned once `fading` cleared `places[at]` to `NOWHERE`.
    cleared_order: Option<u64>,
}

impl HeldBlas {
    fn bytes(&self) -> u64 {
        self.lies.map_or(self.len, |l| l.bytes)
    }
}

/// The bytes of one description of an instance.
const INSTANCE: u64 = 64;
/// Frames after which a structure of instances that is neither built nor read holds no old place back, if we cannot build it again ([`FEW`]). (One that is
/// shown is built every frame as a rule. But the engine goes on reading some it no longer builds: for hundreds of frames while a world loads, and in play the
/// one the rays of shadows go through. In a session of 78 minutes that one was empty 20,245 times where old places had gone by the frame alone.)
const IN_USE: u64 = 600;
/// One the engine no longer has built is built again by us so many frames later, if something has moved: else all that moves would wait for it.
const AGAIN: u64 = 60;
/// Those of so many instances at the most. (The large ones are built every frame. What the engine leaves off building and still reads has one.)
const FEW: u32 = 64;
/// So many sizes can be asked for at once.
const SMALL_ASKED: u64 = 8192;
/// So many structures are copied at once.
const MOVES: usize = 64;
/// Fewer than so many wait for others, for so many frames: the card waits for its copies once for all of them.
const COMPANY: usize = 16;
const TOGETHER: u64 = 4;
/// So many bytes may lie on the card twice: copies on their way, and old places a structure of instances from before may still name. What is over it stays as it
/// is for the moment, and rays hit it there. (While a world loads some two thousand new ones come within a few frames. All of them twice would be 150 MiB and
/// more on a card that is full as it is. And where something holds old places back, no more of them pile up.)
const TWICE: u64 = 64 << 20;
/// Frames until a copy is tried again that there was no room for.
const LATER: u64 = 60;

/// `XIAOHU_NATIVE_RT_SMALL_FILES=1` (off by default): structures of the game's files are copied to a place of their real size once the card has said what that is.
/// (The console's come finished in the files, so the engine makes only its own smaller.) Not on a Radeon, until somebody has run it there with the care those
/// cards get here: four builds at once on an RX 6000, and no memory taken from behind a field. Who wants to try says `radeon`.
fn files_go_small(said: Option<&str>, radeon: bool) -> bool {
    said.is_some_and(|v| match v.trim().to_ascii_lowercase().as_str() {
        "radeon" => true,
        "1" | "on" | "true" | "yes" => !radeon,
        _ => false,
    })
}

impl Small {
    fn new(device: &ID3D12Device) -> Result<Small, String> {
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let desc = buffer_desc(8 * SMALL_ASKED, D3D12_RESOURCE_FLAG_NONE);
        let mut buffer: Option<ID3D12Resource> = None;
        let mut cpu = std::ptr::null_mut();
        // SAFETY: a plain creation, mapped for good.
        unsafe {
            device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut buffer)
                .map_err(err("the smaller sizes of structures"))?;
            let buffer = buffer.ok_or("no buffer for the smaller sizes of structures")?;
            buffer.Map(0, None, Some(&mut cpu)).map_err(err("the smaller sizes' mapping"))?;
            let free = (0..SMALL_ASKED).rev().map(|n| 8 * n).collect();
            Ok(Small {
                buffer,
                cpu: cpu as usize,
                free,
                asked: Vec::new(),
                known: VecDeque::new(),
                since: 0,
                later: 0,
                moving: Vec::new(),
                old: VecDeque::new(),
                waits: 0,
                twice_at_most: TWICE,
            })
        }
    }

    /// How small one can be is known now.
    fn knows(&mut self, which: Which, bytes: u64, now: u64) {
        if self.known.is_empty() {
            self.since = now;
        }
        self.known.push_back((which, bytes));
    }

    /// The bytes that lie on the card twice.
    fn twice(&self) -> u64 {
        self.waits + self.moving.iter().map(|m| m.bytes).sum::<u64>()
    }

    fn number(&self, at: u64) -> *mut u64 {
        (self.cpu + at as usize) as *mut u64
    }
}

/// Memory of one structure.
#[derive(Clone, Debug, Default)]
struct Taken {
    len: u64,
    /// No other has this number, whatever address it goes by.
    id: u64,
    /// It lies somewhere else than its address says, which is a name.
    lies: Option<Lies>,
    /// It lies in the stretch the engine deals out by itself.
    dealt: bool,
    built: Option<Built>,
    /// Recording list that built this BLAS and its queue-handover status (`XIAOHU_NATIVE_RAY_REFIT_SUBMITTED=1`).
    built_on: Option<(u64, Handed)>,
    /// What was built is one of instances.
    top: bool,
    /// What is kept beside it, in the pool: where, and how much.
    beside: Option<(u64, u64)>,
    /// Per-geometry cached unpacked 16-bit index buffers in [`Rays::ib_cache`].
    unpacked_ibs: Vec<Option<CachedIb>>,
    /// Of each packed list of triangles it is built of: [`Geometry::packed_key`] and its bytes ([`Rays::packed_are`]).
    packed: Vec<[u64; 3]>,
    /// Memory was sized for a static file structure without `MINIMIZE_MEMORY` (`RAY_STILL_TRACE`).
    no_minimize: bool,
}

impl Taken {
    /// How many addresses are its own.
    fn span(&self) -> u64 {
        if self.lies.is_some() { NAME } else { self.len }
    }
}

/// Programs of ours that run for builds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Program {
    Triangles,
    Corners,
    Positions,
    Instances,
    /// In place of [`Program::Positions`] ([`wants_normals`]).
    Normals,
}

const CODE: [&[u8]; 5] = [
    include_bytes!("../../shaders/rays_triangles.dxil"),
    include_bytes!("../../shaders/rays_corners.dxil"),
    include_bytes!("../../shaders/rays_positions.dxil"),
    include_bytes!("../../shaders/rays_instances.dxil"),
    include_bytes!("../../shaders/rays_normals.dxil"),
];
/// In place of the fourth for a Radeon: an instance left out has no mask either, and none lies flat in the world (`rays.hlsl`).
const INSTANCES_OF_RADEON: &[u8] = include_bytes!("../../shaders/rays_instances_radeon.dxil");

/// In place of the second for a Radeon: corners that are no numbers lie at one point (`rays.hlsl`).
const CORNERS_OF_RADEON: &[u8] = include_bytes!("../../shaders/rays_corners_radeon.dxil");

/// `XIAOHU_NATIVE_RADEON_BROKEN_POINTS=0`: a Radeon gets [`CODE`]'s, too.
fn broken_points() -> bool {
    crate::system::ram::on("XIAOHU_NATIVE_RADEON_BROKEN_POINTS")
}

/// Whether a structure stays in the list of places that was built where one given back lately began, when a piece further on is dealt out over the old one's
/// end. (The list then lost the new one, and what it belongs to was missing from all rays until it was built again.) Off by itself until a
/// run on a Radeon has shown it; `XIAOHU_NATIVE_RADEON_NEIGHBOURS=1` turns it on, on every card.
fn neighbours_stay() -> bool {
    xiaohu_native_core::switch::on("XIAOHU_NATIVE_RADEON_NEIGHBOURS")
}

/// `XIAOHU_NATIVE_RADEON_UNBUILT=0`: on a Radeon, too, a pass over a structure nobody built yet runs, over the one with nothing in it. (AMD's own driver, under
/// Windows.)
fn unbuilt_is_left_out() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !crate::panels::on_wine() && crate::system::ram::on("XIAOHU_NATIVE_RADEON_UNBUILT"))
}

/// [`Rays::at_once`]. `asked`: `XIAOHU_NATIVE_RADEON_BUILDS=<n>`, so many on any Radeon (off by itself: an RX 6000 has 4, a later one no limit). For who looks for
/// the reason a later card is lost with rays: these alone build without an end beside each other and beside our own programs.
fn builds_at_once(radeon: Option<Radeon>, asked: Option<usize>) -> Option<usize> {
    let usual = (radeon? == Radeon::Rdna2).then_some(4);
    asked.filter(|&n| n != 0).or(usual)
}

/// Since the start.
#[derive(Default)]
pub(crate) struct Counts {
    pub(super) built: AtomicU64,
    pub(super) updated: AtomicU64,
    /// Packed lists of triangles whose length was not looked up for an update, as it was kept (`engine::parts::RAY_LENGTHS_KEPT`).
    pub(super) lengths_kept: AtomicU64,
    /// Those the engine wanted brought up to date, but there was nothing the same to start from.
    pub(super) anew: AtomicU64,
    pub(super) of_files: AtomicU64,
    pub(super) of_instances: AtomicU64,
    pub(super) instances: AtomicU64,
    pub(super) made_small: AtomicU64,
    /// Structures of files that were copied to where they stay, and how many bytes less they take there.
    files_small: AtomicU64,
    files_less: AtomicU64,
    /// Times there was no room for such a copy, and times one waited as too much lay on the card twice ([`TWICE`]).
    no_room: AtomicU64,
    twice: AtomicU64,
    /// The most bytes of old places that waited for structures of instances in use, and how many of those we built again as the engine did not.
    old_most: AtomicU64,
    of_ours: AtomicU64,
    /// Structures of files whose memory was taken to build them for tracing alone.
    alone: AtomicU64,
    /// Of the engine's own that are never brought up to date: built to be traced fast, to be built fast, or neither.
    pub(super) still: [AtomicU64; 3],
    /// Static file BLASes stripped of `MINIMIZE_MEMORY`, static compacted engine BLASes promoted from `FAST_BUILD` to `FAST_TRACE`,
    /// and promoted builds that fell back to engine flags when an earlier off-turn allocation was smaller (`RAY_STILL_TRACE`).
    pub(super) still_trace_files: AtomicU64,
    pub(super) still_trace_promoted: AtomicU64,
    pub(super) still_trace_fallback: AtomicU64,
    pub(super) unpacked: AtomicU64,
    /// Packed index buffers reused from `ib_cache` on dynamic refits without re-unpacking (`RAY_BUILDS_FAST`).
    pub(super) ib_cached: AtomicU64,
    /// Unpack dispatches skipped by reusing an identical unpack in the same batch (`RAY_BUILDS_FAST` / `RAY_UNPACK_ONCE`).
    pub(super) unpacked_shared: AtomicU64,
    pub(super) triangles: AtomicU64,
    /// The buffers builds work in, one of each recorder that has built, and their bytes. They stay.
    pub(super) benches: AtomicU64,
    pub(super) bench_bytes: AtomicU64,
    /// Where they begin small: the most one build needed, how often others waited for want of room there, and how often one got a larger buffer.
    pub(super) bench_most: AtomicU64,
    pub(super) bench_full: AtomicU64,
    pub(super) bench_grew: AtomicU64,
    /// Sizes the engine asked for; memory it took and gave back; what there was none for.
    pub(super) asked: AtomicU64,
    /// Of the sizes, those the builder was not asked for again.
    known: AtomicU64,
    taken: AtomicU64,
    given_back: AtomicU64,
    refused: AtomicU64,
    /// The most materials of what rays may hit in a frame, the most new structures of files, and frames with as many of those as may be.
    materials: AtomicU64,
    files_new: AtomicU64,
    files_full: AtomicU64,
    /// The most bytes the engine counted in a frame for its own structures, and how many it allows.
    counted: AtomicU64,
    allowed: AtomicU64,
    /// How often a new one of a file had to wait for room ([`turns`]), and the most in one frame.
    waited: AtomicU64,
    waited_most: AtomicU64,
    /// Programs that were given one that has memory, but was never built: they get the one with nothing in it.
    pub(super) early: AtomicU64,
    /// Freed bottom-level structures held while living scenes have not rebuilt yet (`XIAOHU_NATIVE_RADEON_HOLD_FREED`).
    held_now: AtomicU64,
    held_bytes: AtomicU64,
    held_peak: AtomicU64,
    held_released: AtomicU64,
    held_evicted: AtomicU64,
    empty_scenes: AtomicU64,
}

/// Storage for the list of structure places: either CPU-mapped (`GPU_UPLOAD`) or a default-heap Enhanced-Barriers buffer
/// updated exclusively by GPU `WriteBufferImmediate` (no legacy `COMMON` state, no CPU/GPU write-combining race).
enum Places {
    Mapped(Mapped),
    Card {
        resource: ID3D12Resource,
        va: u64,
        bytes: u64,
        pending: Mutex<Vec<(u64, u32)>>,
    },
}

impl Places {
    fn new_card(device: &ID3D12Device, queue: &ID3D12CommandQueue, bytes: u64) -> Result<Places, String> {
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let dev10: ID3D12Device10 = device.cast().map_err(err("the device is no ID3D12Device10"))?;
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain Enhanced-Barriers default-heap buffer creation + GPU 0xFF initialization on our startup queue.
        unsafe {
            dev10
                .CreateCommittedResource3(&props, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_UNDEFINED, None, None, None, &mut made)
                .map_err(err("a card-only list of structures"))?;
            let resource = made.ok_or("no card-only list of structures")?;
            let _ = resource.SetName(w!("the list of structures (card)"));
            super::card::stays(device, &resource, false);
            let va = resource.GetGPUVirtualAddress();

            // Initialize the whole buffer to 0xFF (`NOWHERE`) in chunks via a small temporary UPLOAD buffer.
            let chunk = bytes.min(1 << 20);
            let up_props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
            let up_desc = buffer_desc(chunk, D3D12_RESOURCE_FLAG_NONE);
            let mut up: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(&up_props, D3D12_HEAP_FLAG_NONE, &up_desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut up)
                .map_err(err("a staging buffer for the list of structures"))?;
            let up = up.ok_or("no staging buffer for the list of structures")?;
            let mut p = std::ptr::null_mut();
            up.Map(0, None, Some(&mut p)).map_err(err("mapping staging buffer"))?;
            std::ptr::write_bytes(p as *mut u8, 0xff, chunk as usize);
            up.Unmap(0, None);

            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(err("places allocator"))?;
            let list: ID3D12GraphicsCommandList7 = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).map_err(err("places list"))?;
            let mut off = 0u64;
            while off < bytes {
                let n = (bytes - off).min(chunk);
                list.CopyBufferRegion(&resource, off, &up, 0, n);
                off += n;
            }
            places_post_barrier(&list);
            list.Close().map_err(err("closing places init list"))?;
            queue.ExecuteCommandLists(&[Some(list.cast().map_err(err("places list cast"))?)]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err("places fence"))?;
            queue.Signal(&fence, 1).map_err(err("places signal"))?;
            fence.SetEventOnCompletion(1, Default::default()).map_err(err("places wait"))?;
            device.GetDeviceRemovedReason().map_err(err("the card, after initializing places"))?;
            Ok(Places::Card { resource, va, bytes, pending: Mutex::new(Vec::new()) })
        }
    }

    fn va(&self) -> u64 {
        match self {
            Places::Mapped(m) => m.va,
            Places::Card { va, .. } => *va,
        }
    }

    fn bytes(&self) -> u64 {
        match self {
            Places::Mapped(m) => m.bytes,
            Places::Card { bytes, .. } => *bytes,
        }
    }

    fn resource(&self) -> &ID3D12Resource {
        match self {
            Places::Mapped(m) => &m.resource,
            Places::Card { resource, .. } => resource,
        }
    }

    #[cfg(test)]
    fn cpu(&self) -> Option<usize> {
        match self {
            Places::Mapped(m) => Some(m.cpu),
            Places::Card { .. } => None,
        }
    }

    fn put_entry(&self, entry: u32, word: u32) {
        match self {
            Places::Mapped(m) => m.put(entry, word),
            Places::Card { va, pending, .. } => {
                pending.lock().unwrap_or_else(PoisonError::into_inner).push((*va + 4 * u64::from(entry), word));
            }
        }
    }

    fn drain_pending(&self) -> Vec<(u64, u32)> {
        match self {
            Places::Mapped(_) => Vec::new(),
            Places::Card { pending, .. } => std::mem::take(&mut *pending.lock().unwrap_or_else(PoisonError::into_inner)),
        }
    }
}

/// Result of a combined [`Rays::resolve`] lookup (`at`, `reads`, `beside` in one `taken` lock + one `tops` lock).
#[derive(Clone, Copy)]
pub(super) struct Resolved {
    pub(super) in_field: bool,
    pub(super) built: bool,
    pub(super) shown: Option<u64>,
    pub(super) beside: Option<u64>,
    pub(super) cacheable: bool,
}

/// See the module.
pub(crate) struct Rays {
    device: ID3D12Device5,
    structures: Field,
    /// See [`apart`].
    _numbers: Option<Numbers>,
    /// Where the triangles of a structure's geometry are kept, and for one of instances where each instance's are.
    pool: Field,
    /// Persistent unpacked 16-bit index buffers for updatable bottom-level structures (`XIAOHU_NATIVE_BLAS_REFIT_CACHE=1`).
    ib_cache: Option<Field>,
    /// Whether `XIAOHU_NATIVE_BLAS_REFIT_CACHE=1` (or `TEST_REFIT_CACHE`) was on when `Rays` was created.
    refit_cache_static: bool,
    /// For every [`ALIGN`] bytes of the structures' memory: where in the pool the triangles of the one that begins there are.
    places: Places,
    /// By their places. Each belongs to whoever took it, until it is given back.
    taken: Mutex<HashMap<u64, Taken>>,
    /// Structures of files are made smaller ([`files_go_small`]).
    pub(super) files_small: AtomicBool,
    /// (Locked before `taken`.)
    small: Mutex<Small>,
    names: Mutex<Names>,
    /// (Locked behind `taken`.)
    tops: Mutex<TopHistory>,
    /// Freed bottom-level structures held until living scenes rebuild (`hold_freed`). (Locked behind `tops`.)
    held: Mutex<VecDeque<HeldBlas>>,
    /// Given back, but still a structure for the card: since which frame, where, and its bytes. (Locked after `taken`, never before it.)
    fading: Mutex<Vec<(u64, u64, u64)>>,
    /// The stretch the engine deals out by itself.
    dealt: Mutex<Vec<(u64, u64)>>,
    /// Which new ones of files the engine takes into a frame.
    turns: Turns,
    /// Which updates of far things are left out.
    beat: Beat,
    /// Distance-, behind-camera-, and angular-size-aware BLAS refit culling (`RAY_REFIT_CULL`).
    refit_cull: RefitCull,
    pub(super) signature: ID3D12RootSignature,
    programs: [ID3D12PipelineState; 5],
    /// Normals are kept beside structures and not corners ([`wants_normals`]).
    normals: bool,
    /// A structure with no instances, for programs whose own is not there.
    pub(super) nothing: u64,
    /// The bytes a structure without geometry takes.
    pub(super) least: u64,
    /// The card can build structures at all.
    builds: bool,
    /// Structures are built (else rays hit nothing: [`super::light::rays`]).
    on: bool,
    /// Flags a structure is not brought up to date with, though it was built with them.
    not_again: u32,
    /// One of AMD's cards: see [`Self::may_be_updated`] and [`Self::at_once`].
    radeon: Option<Radeon>,
    pub(super) waits: Waits,
    /// The card writes the list of places itself where a structure is built ([`Self::noted`], [`Part::Places`]).
    by_card: bool,
    /// Freed bottom-level structures wait until every living scene rebuilds (`XIAOHU_NATIVE_RADEON_HOLD_FREED`).
    hold_freed: bool,
    /// [`neighbours_stay`].
    neighbours: bool,
    frame: AtomicU64,
    /// Bumped whenever `taken` or `tops` changes in a way that affects `resolve` (`built`, `made_small`, `given_back`, `piece`, `settle`).
    generation: AtomicU64,
    old: Mutex<Vec<(u64, ID3D12Resource)>>,
    /// What became of each structure, if somebody looks at them ([`super::listing::follows_rays`]): when, what, its address, and a number.
    past: Mutex<Vec<(u64, &'static str, u64, u64)>>,
    pub(super) counts: Counts,
    /// What the builder said, by [`Inputs::shape`] ([`keeps_sizes`]).
    answers: RwLock<Map<Box<[u64]>, [u64; 3]>>,
    /// Looks after the memory of all of them, for whoever changes something here (off by itself).
    pub(super) watch: Option<Watch>,
}

// SAFETY: D3D12 objects are free-threaded; the rest is atomics and mutexes.
unsafe impl Send for Rays {}
// SAFETY: as above.
unsafe impl Sync for Rays {}

/// Where in a build something waits, with [`Waits::Own`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    /// Behind our own programs, whose triangles and instances the builds read, and others of our programs.
    Unpacked,
    /// Between builds that have nothing of each other's, for cards that are to have few at once.
    Row,
    /// Behind builds and smaller copies: for who traces them, builds on them or copies them, reads what was kept beside them or their sizes, or writes over
    /// what they were built from.
    Done,
    /// As [`Place::Done`], when `WriteBufferImmediate` also updated `places` right before it.
    DoneWithNotes,
}

impl Place {
    /// The stages and accesses that are waited for, and those that wait. Each stage does one of the accesses at least, and each access is one of a stage's,
    /// or Direct3D does not take it (DirectX-Specs, D3D12EnhancedBarriers.md, "Access Bits Barrier Sync Compatibility"). A build reads triangles and
    /// instances as a shader's resource; its notes are writes of its own.
    fn between(self) -> [(D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS); 2] {
        const COMPUTE: D3D12_BARRIER_SYNC = D3D12_BARRIER_SYNC_COMPUTE_SHADING;
        const BUILD: D3D12_BARRIER_SYNC = D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE;
        const SMALLER: D3D12_BARRIER_SYNC = D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE;
        const SIZES: D3D12_BARRIER_SYNC = D3D12_BARRIER_SYNC_EMIT_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO;
        const WRITTEN: D3D12_BARRIER_ACCESS = D3D12_BARRIER_ACCESS_UNORDERED_ACCESS;
        const READ: D3D12_BARRIER_ACCESS = D3D12_BARRIER_ACCESS_SHADER_RESOURCE;
        let structures = D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ;
        let done_after = (
            COMPUTE | BUILD | SMALLER | SIZES | D3D12_BARRIER_SYNC_COPY,
            WRITTEN | READ | structures | D3D12_BARRIER_ACCESS_COPY_SOURCE | D3D12_BARRIER_ACCESS_COPY_DEST,
        );
        match self {
            Place::Unpacked => [(COMPUTE, WRITTEN), (COMPUTE | BUILD, WRITTEN | READ | structures)],
            Place::Row => [(BUILD, structures); 2],
            Place::Done => [(COMPUTE | BUILD | SMALLER | SIZES, WRITTEN | structures), done_after],
            Place::DoneWithNotes => [(COMPUTE | BUILD | SMALLER | SIZES | D3D12_BARRIER_SYNC_COPY, WRITTEN | structures | D3D12_BARRIER_ACCESS_COPY_DEST), done_after],
        }
    }
}

/// [`barrier`], or no more than `place` needs.
pub(super) fn wait(list: &ID3D12GraphicsCommandList7, waits: Waits, place: Place) {
    if waits == Waits::All {
        return barrier(list);
    }
    let [before, after] = place.between();
    let one = [D3D12_GLOBAL_BARRIER { SyncBefore: before.0, SyncAfter: after.0, AccessBefore: before.1, AccessAfter: after.1 }];
    let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: one.as_ptr() } };
    // SAFETY: a list of the caller's; the barrier lives for the call.
    unsafe { list.Barrier(&[group]) };
}

/// What reads and writes structures, and what builds them, waits for what did before.
pub(super) fn barrier(list: &ID3D12GraphicsCommandList7) {
    let structures = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE
            | D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE
            | D3D12_BARRIER_SYNC_EMIT_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO
            | D3D12_BARRIER_SYNC_ALL_SHADING,
        SyncAfter: D3D12_BARRIER_SYNC_ALL,
        AccessBefore: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ,
        AccessAfter: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ,
    };
    let memory = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_ALL,
        SyncAfter: D3D12_BARRIER_SYNC_ALL,
        AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
        AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
    };
    let all = [memory, structures];
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: all.len() as u32,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: all.as_ptr() },
    };
    // SAFETY: a list of the caller's; the barriers live for the call.
    unsafe { list.Barrier(&[group]) };
}

/// Exact barrier before `BuildRaytracingAccelerationStructure` / `CopyRaytracingAccelerationStructure` (`XIAOHU_NATIVE_RT_EXACT_BARRIERS=1`).
pub(super) fn before_build_barrier(list: &ID3D12GraphicsCommandList7) {
    let b = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_ALL_SHADING
            | D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE
            | D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE
            | D3D12_BARRIER_SYNC_EMIT_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO,
        SyncAfter: D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE
            | D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE
            | D3D12_BARRIER_SYNC_EMIT_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO
            | D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        AccessBefore: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ
            | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE
            | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
            | D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
        AccessAfter: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE
            | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ
            | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
            | D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
    };
    let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &b } };
    // SAFETY: a list of the caller's; the barrier lives for the call.
    unsafe { list.Barrier(&[group]) };
}

/// Exact barrier before a shader pass that binds a ray-tracing acceleration structure (`XIAOHU_NATIVE_RT_EXACT_BARRIERS=1`).
pub(super) fn before_trace_barrier(list: &ID3D12GraphicsCommandList7) {
    let b = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE | D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE,
        SyncAfter: D3D12_BARRIER_SYNC_ALL_SHADING,
        AccessBefore: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE,
        AccessAfter: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ,
    };
    let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &b } };
    // SAFETY: a list of the caller's; the barrier lives for the call.
    unsafe { list.Barrier(&[group]) };
}

/// Exact barrier after a shader pass that read a ray-tracing acceleration structure (`XIAOHU_NATIVE_RT_EXACT_BARRIERS=1`).
pub(super) fn after_trace_barrier(list: &ID3D12GraphicsCommandList7) {
    let b = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_ALL_SHADING,
        SyncAfter: D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE | D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE,
        AccessBefore: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ,
        AccessAfter: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE,
    };
    let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &b } };
    // SAFETY: a list of the caller's; the barrier lives for the call.
    unsafe { list.Barrier(&[group]) };
}

/// Enhanced barrier before `WriteBufferImmediate` updates the places buffer (`COPY / COPY_DEST`).
fn places_pre_barrier(list: &ID3D12GraphicsCommandList7) {
    let b = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING
            | D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE
            | D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE
            | D3D12_BARRIER_SYNC_COPY,
        SyncAfter: D3D12_BARRIER_SYNC_COPY,
        AccessBefore: D3D12_BARRIER_ACCESS_SHADER_RESOURCE
            | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
            | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ
            | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE
            | D3D12_BARRIER_ACCESS_COPY_DEST,
        AccessAfter: D3D12_BARRIER_ACCESS_COPY_DEST,
    };
    let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &b } };
    // SAFETY: a list of the caller's; the barrier lives for the call.
    unsafe { list.Barrier(&[group]) };
}

/// Enhanced barrier after `WriteBufferImmediate` / `CopyBufferRegion` updates the places buffer.
fn places_post_barrier(list: &ID3D12GraphicsCommandList7) {
    let b = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COPY,
        SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING
            | D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE
            | D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE,
        AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
        AccessAfter: D3D12_BARRIER_ACCESS_SHADER_RESOURCE
            | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ
            | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE,
    };
    let group = D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_GLOBAL, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &b } };
    // SAFETY: a list of the caller's; the barrier lives for the call.
    unsafe { list.Barrier(&[group]) };
}

/// Has the card write these words where they belong ([`Rays::noted`]), and what follows find them.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn note(list: &ID3D12GraphicsCommandList7, words: &[(u64, u32)]) {
    let _ = note_with(list, Waits::All, words);
}

/// As [`note`], skipping the full post-barrier when `waits != Waits::All` so the caller can fold it into [`Place::DoneWithNotes`].
/// Always emits the pre-barrier into `COPY / COPY_DEST` and passes `MARKER_OUT` modes so writes wait for prior work.
/// Returns whether any words were written.
pub(super) fn note_with(list: &ID3D12GraphicsCommandList7, waits: Waits, words: &[(u64, u32)]) -> bool {
    if words.is_empty() {
        return false;
    }
    places_pre_barrier(list);
    let all: Vec<_> = words.iter().map(|&(at, word)| D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: at, Value: word }).collect();
    let modes = vec![D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_OUT; all.len()];
    // SAFETY: a list of the caller's; arrays of `all.len()`, read during the call; places in a buffer of ours that lives as long as the renderer.
    unsafe { list.WriteBufferImmediate(all.len() as u32, all.as_ptr(), Some(modes.as_ptr())) };
    if waits == Waits::All {
        barrier(list);
    }
    true
}

/// The API's description of a build's inputs. (`descriptions` has to live as long as it is used.)
pub(super) fn inputs(kind: u32, flags: u32, count: u32, instances: u64, descriptions: &[D3D12_RAYTRACING_GEOMETRY_DESC]) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE(kind as i32),
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(flags as i32),
        NumDescs: count,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: if kind == TOP {
            D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { InstanceDescs: instances }
        } else {
            D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { pGeometryDescs: descriptions.as_ptr() }
        },
    }
}

/// How much a structure takes, a build's own notes, and an update's.
fn ask(device: &ID3D12Device5, inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS) -> [u64; 3] {
    let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: a description that lives for the call, and our own answer.
    unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(inputs, &mut info) };
    [info.ResultDataMaxSizeInBytes, info.ScratchDataSizeInBytes, info.UpdateScratchDataSizeInBytes].map(|n| n.max(1).next_multiple_of(ALIGN))
}

/// A buffer of the card's own memory that builds work in: programs of ours and the builder read some of it and write some at the same time.
/// (It is made without a state for the whole of it, which would be one or the other.)
pub(super) fn own_buffer(device: &ID3D12Device, bytes: u64) -> Result<ID3D12Resource, String> {
    let desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let properties = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let device: ID3D12Device10 = device.cast().map_err(err("the device is no ID3D12Device10"))?;
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a plain creation.
    unsafe { device.CreateCommittedResource3(&properties, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_UNDEFINED, None, None, None, &mut made) }
        .map_err(err("a buffer for builds"))?;
    let made = made.ok_or("no buffer for builds")?;
    // SAFETY: a name for whoever looks at a capture.
    let _ = unsafe { made.SetName(w!("the builds' bench")) };
    // (Every build writes and reads here. Without a word of ours it would leave a full card before what is drawn into.)
    super::stale::count(&[&made], false);
    Ok(made)
}

impl Rays {
    /// `mapper`: who puts memory behind the structures' addresses.
    pub(crate) fn new(device: &ID3D12Device, mapper: &Arc<Mapper>) -> Result<Rays, String> {
        Rays::on_a_card(device, mapper, super::card::rays_of(device), super::card::radeon())
    }

    /// `tier`: how much of ray tracing the card has. Below 1.1 rays hit nothing, below 1.0 nothing is ever built.
    fn on_a_card(device: &ID3D12Device, mapper: &Arc<Mapper>, tier: i32, radeon: Option<Radeon>) -> Result<Rays, String> {
        let builds = tier >= D3D12_RAYTRACING_TIER_1_0.0;
        let own: ID3D12Device5 = device.cast().map_err(err("the device's ray tracing"))?;
        // SAFETY: plain creations; programs of ours, whose root signature stands in each of them.
        let (queue, signature, programs) = unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .map_err(err("the structures' queue"))?;
            let signature: ID3D12RootSignature = device.CreateRootSignature(0, CODE[0]).map_err(err("the builds' root signature"))?;
            let make = |code: &[u8]| {
                let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::ManuallyDrop::new(Some(signature.clone())),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                };
                let made = device.CreateComputePipelineState::<ID3D12PipelineState>(&desc);
                std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
                made.map_err(err("a program for builds"))
            };
            (queue, signature.clone(), [make(CODE[0])?, make(if radeon.is_some() && broken_points() { CORNERS_OF_RADEON } else { CODE[1] })?, make(CODE[2])?, make(if radeon.is_some() { INSTANCES_OF_RADEON } else { CODE[3] })?, make(CODE[4])?])
        };
        let on = tier >= D3D12_RAYTRACING_TIER_1_1.0 && super::light::rays();
        let placed = on.then(placed_span).flatten();
        let (structures, numbers) = if let Some(span) = placed {
            tracing::info!("PC renderer: ray structures live in a single placed {} MiB buffer ({PLACED_SWITCH})", span >> 20);
            apart(|| Field::new_placed(device, mapper, span, builds))?
        } else {
            apart(|| Field::new(device, mapper, SPAN, builds))?
        };
        let pool = Field::new(device, mapper, POOL, false)?;
        let refit_cache_static = refit_cache_wanted();
        let fast_builds = on && RAY_BUILDS_FAST.wanted();
        if fast_builds {
            RAY_BUILDS_FAST.is_there("ray-structure builds use narrow waits, shared unpacks, and cached sizes/refits");
        }
        if on && RAY_STILL_TRACE.wanted() {
            RAY_STILL_TRACE.is_there("static ray structures are built for fast tracing without MINIMIZE_MEMORY while the card has room");
        }
        if on && RAY_REFIT_CULL.wanted() {
            RAY_REFIT_CULL.is_there("dynamic ray structures that are far, behind the camera or tiny are refitted every 2nd to 4th frame");
        }
        let effective_vram = super::limit::of(super::card::get().map_or_else(super::card::memory_of_the_first, |c| c.memory));
        let ib_cache = if on && ib_cache_wanted(refit_cache_static, fast_builds, effective_vram) {
            tracing::info!("PC renderer: caching dynamic BLAS refit scratch and unpacked index buffers ({REFIT_CACHE}=1 or XIAOHU_NATIVE_PC_RAY_BUILDS_FAST=1)");
            Some(Field::new(device, mapper, 128 << 20, false)?)
        } else {
            None
        };
        let hold_freed = on && hold_freed_wanted(radeon);
        if hold_freed {
            tracing::info!("PC renderer: freed ray structures wait until living scenes rebuild ({HOLD_FREED_SWITCH})");
        }
        let want_by_card = on && places_by_card_wanted(radeon);
        let can_immediate = want_by_card && supports_write_immediate(device);
        if want_by_card && !can_immediate {
            tracing::warn!("PC renderer: WriteBufferImmediate unsupported on DIRECT+COMPUTE queues; falling back to CPU-written places list");
        }
        let by_card = on && can_immediate;
        let places_bytes = list_of(on, short_list(), structures.span);
        let places = if by_card {
            tracing::info!("PC renderer: list of ray structures lives on the card in a default-heap Enhanced-Barriers buffer ({RADEON_PLACES_SWITCH})");
            Places::new_card(device, &queue, places_bytes)?
        } else {
            let mapped = Mapped::new(device, places_bytes)?;
            if mapped.bytes == SHORT_LIST {
                tracing::info!("PC renderer: no rays, and the list of their structures takes {} KiB in place of {} MiB", mapped.bytes >> 10, list_of(true, true, structures.span) >> 20);
            }
            // SAFETY: the whole mapping, which is ours.
            unsafe { std::ptr::write_bytes(mapped.cpu as *mut u8, 0xff, mapped.bytes as usize) };
            Places::Mapped(mapped)
        };
        let least = if builds { ask(&own, &inputs(BOTTOM, FAST_TRACE, 0, 0, &[]))[0] } else { NOBODY };
        let names = structures.take_bare(NAMES);
        if names != Some(0) {
            return Err("the names of structures are not the first addresses".into());
        }
        // (A view in the heap names the engine's own structure of instances, and goes on doing so when we have built another in its place.)
        let said = std::env::var("XIAOHU_NATIVE_RT_SMALL_FILES").ok();
        let (asked, in_heap) = (files_go_small(said.as_deref(), radeon.is_some()), super::views::shows_lamp_structures());
        let files_small = asked && !in_heap;
        if files_small {
            tracing::info!("PC renderer: structures of the game's files are compacted after build (XIAOHU_NATIVE_RT_SMALL_FILES=1)");
        } else if !asked && files_go_small(said.as_deref(), false) {
            tracing::info!("PC renderer: structures of the game's files stay as big as they are built: XIAOHU_NATIVE_RT_SMALL_FILES=1 is not for a Radeon yet");
        } else if asked {
            tracing::warn!("PC renderer: structures of the game's files stay as big as they are built: XIAOHU_NATIVE_LAMP_STRUCTURES shows some of instances in the heap");
        }
        // (Without builds an address with memory behind it, which no program looks at.)
        let nothing = if builds { empty(device, &own, &queue, &structures, mapper, far::far(radeon))? } else { structures.va + structures.take(NOBODY)? };
        // (The first of the pool is nobody's and stays noughts: where a program is led there, no triangle is found.)
        pool.take(ALIGN)?;
        for (va, bytes, what) in [(structures.va, structures.span, careful::STRUCTURES), (pool.va, POOL, careful::BESIDE), (places.va(), places.bytes(), careful::PLACES)] {
            careful::lies(va, bytes, what, 0);
        }
        if on {
            ready::start(device);
        }
        Ok(Rays {
            device: own,
            nothing,
            least,
            on,
            builds,
            not_again: if of_nvidia(device) { ALLOW_COMPACTION } else { 0 },
            radeon,
            waits: waits(radeon),
            by_card,
            hold_freed,
            neighbours: neighbours_stay(),
            structures,
            _numbers: numbers,
            pool,
            ib_cache,
            refit_cache_static,
            places,
            taken: Mutex::default(),
            files_small: AtomicBool::new(files_small),
            small: Mutex::new(Small::new(device)?),
            names: Mutex::new(Names { free: (0..NAMES / NAME).rev().map(|n| n * NAME).collect(), alone: HashSet::new(), leaving: VecDeque::new() }),
            tops: Mutex::default(),
            held: Mutex::default(),
            fading: Mutex::default(),
            dealt: Mutex::default(),
            turns: Turns::new(new_ones_wait()),
            beat: Beat::new(),
            refit_cull: RefitCull::new(),
            signature,
            programs,
            normals: normals_are_kept(),
            frame: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            old: Mutex::default(),
            past: Mutex::default(),
            counts: Counts::default(),
            answers: RwLock::default(),
            watch: Watch::asked(),
        })
    }

    /// Structures are built.
    pub(super) fn on(&self) -> bool {
        self.on
    }

    /// Virtual address span of the ray-structure field in bytes.
    pub(super) fn structures_span(&self) -> u64 {
        self.structures.span
    }

    /// Whether the persistent IB cache field was allocated.
    pub(super) fn has_ib_cache(&self) -> bool {
        self.ib_cache.is_some()
    }

    /// Whether dynamic BLAS `update_scratch` caching is active just now (zero VRAM; active even when `ib_cache` is omitted on 8 GB cards).
    pub(super) fn scratch_cache(&self) -> bool {
        self.refit_cache_static || RAY_BUILDS_FAST.on()
    }

    /// Whether persistent unpacked IB caching is active just now.
    pub(super) fn refit_cache(&self) -> bool {
        self.ib_cache.is_some() && self.scratch_cache()
    }

    /// Effective barrier scope for ray-structure builds right now, honoring both `XIAOHU_NATIVE_STRUCTURE_WAITS`
    /// and per-turn [`RAY_BUILDS_FAST`].
    pub(super) fn effective_waits(&self) -> Waits {
        effective_waits_of(self.waits, self.radeon, RAY_BUILDS_FAST.on())
    }

    /// Whether a structure built with the flags `was` may be brought up to date with `now`, by its card. On AMD's a structure of instances is built
    /// anew instead (the update can stop the card for good), and any other whose smaller copy is wanted now and was not then, or the other way
    /// round. (From NOTICE#04, GPL-3.0-or-later: VGLALALA and iceboerg00.)
    pub(super) fn may_be_updated(&self, top: bool, was: u32, now: u32) -> bool {
        self.radeon.is_none() || !top && (was ^ now) & ALLOW_COMPACTION == 0
    }

    /// So many builds run beside each other at the most, if there is a limit. RX 6000 cards are lost in long rows of them; there nothing of ours runs
    /// beside them either. (NOTICE#04's, too.)
    pub(super) fn at_once(&self) -> Option<usize> {
        static ASKED: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
        builds_at_once(self.radeon, *ASKED.get_or_init(|| std::env::var("XIAOHU_NATIVE_RADEON_BUILDS").ok()?.trim().parse().ok()))
    }

    /// The flags a structure built with `flags` is brought up to date with.
    pub(super) fn again(&self, flags: u32) -> u32 {
        flags & !self.not_again | PERFORM_UPDATE
    }

    /// What fills the room beside a structure of so many geometries and triangles, and how large that is.
    pub(super) fn keeps(&self, geometries: u64, triangles: u64) -> (Program, u64) {
        (if self.normals { Program::Normals } else { Program::Positions }, beside_of(self.normals, geometries, triangles))
    }

    pub(super) fn program(&self, which: Program) -> &ID3D12PipelineState {
        &self.programs[which as usize]
    }

    fn taken(&self) -> MutexGuard<'_, HashMap<u64, Taken>> {
        self.taken.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn fading(&self) -> MutexGuard<'_, Vec<(u64, u64, u64)>> {
        self.fading.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The card's address of the pool, and what programs that look instances up in it want to know of the structures' memory.
    pub(super) fn pool(&self) -> u64 {
        self.pool.va
    }
    pub(super) fn places(&self) -> (u64, [u32; 4]) {
        let names = if self.files_small.load(Relaxed) { (NAMES / ALIGN) as u32 } else { 0 };
        (self.places.va(), [self.structures.va as u32, (self.structures.va >> 32) as u32, (self.places.bytes() / 4) as u32, names])
    }

    /// Writes down what an instance finds of the structure that begins at `at`. (A short list has room for the first ones alone, and no reader.)
    fn place_is(&self, at: u64, word: u32) {
        let entry = at / ALIGN;
        if entry < self.places.bytes() / 4 {
            self.places.put_entry(entry as u32, word);
        }
    }

    /// Flushes any pending `places` clears/updates queued for the card-only default-heap places buffer before `Step::Instances` or builds read it.
    pub(super) fn flush_places(&self, list: &ID3D12GraphicsCommandList7, waits: Waits) {
        if !self.on {
            return;
        }
        let pending = self.places.drain_pending();
        if pending.is_empty() {
            return;
        }
        places_pre_barrier(list);
        let all: Vec<_> = pending.iter().map(|&(at, word)| D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: at, Value: word }).collect();
        let modes = vec![D3D12_WRITEBUFFERIMMEDIATE_MODE_MARKER_OUT; all.len()];
        // SAFETY: a list of the caller's; arrays of `all.len()`; places buffer lives as long as the renderer.
        unsafe { list.WriteBufferImmediate(all.len() as u32, all.as_ptr(), Some(modes.as_ptr())) };
        if waits == Waits::All {
            barrier(list);
        } else {
            places_post_barrier(list);
        }
    }

    /// Whether freed bottom-level structures are held until living scenes rebuild.
    pub(crate) fn hold_freed(&self) -> bool {
        self.hold_freed
    }

    /// Whether any top-level structure of an empty scene still holds instances (or was never built) and should be rebuilt to empty.
    pub(crate) fn scene_is_stale(&self, addresses: &[u64]) -> bool {
        if !self.on || !self.hold_freed {
            return false;
        }
        let taken = self.taken();
        let tops = self.tops();
        let stale = addresses.iter().copied().any(|va| {
            if !self.holds(va) {
                return false;
            }
            let at = va - self.structures.va;
            match tops.built.get(&at) {
                Some(top) => top.is_stale_for_empty(),
                None => taken.get(&at).is_some_and(|t| t.built.is_none()),
            }
        });
        if stale {
            self.counts.empty_scenes.fetch_add(1, Relaxed);
        }
        stale
    }

    /// An address lies in the structures' memory.
    pub(crate) fn holds(&self, at: u64) -> bool {
        at.wrapping_sub(self.structures.va) < self.structures.span
    }

    // -----------------------------------------------------------------------
    // What the engine asks.
    // -----------------------------------------------------------------------

    /// How big a structure gets.
    pub(super) fn sizes(&self, of: &Inputs, geometries: &[Geometry]) -> [u64; 3] {
        self.sizes_with(of, of.wanted(), geometries)
    }

    /// How big a structure gets when built with explicit `flags`.
    pub(super) fn sizes_with(&self, of: &Inputs, flags: u32, geometries: &[Geometry]) -> [u64; 3] {
        self.counts.asked.fetch_add(1, Relaxed);
        if !self.builds {
            return [NOBODY; 3];
        }
        if !keeps_sizes() && !RAY_BUILDS_FAST.on() {
            return self.asks_with(of, flags, geometries);
        }
        thread_local! {
            static SHAPE: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        SHAPE.with_borrow_mut(|shape| {
            of.shape_with(flags, geometries, shape);
            if let Some(&said) = self.answers.read().unwrap_or_else(PoisonError::into_inner).get(&shape[..]) {
                self.counts.known.fetch_add(1, Relaxed);
                return said;
            }
            let said = self.asks_with(of, flags, geometries);
            let mut answers = self.answers.write().unwrap_or_else(PoisonError::into_inner);
            if answers.len() >= ANSWERS {
                answers.clear();
            }
            answers.insert(shape[..].into(), said);
            said
        })
    }

    /// The same from the builder, with explicit `flags`.
    fn asks_with(&self, of: &Inputs, flags: u32, geometries: &[Geometry]) -> [u64; 3] {
        // (The builder looks whether an address is there, not where it is.)
        let there = |address: u64| if address != 0 { ALIGN } else { 0 };
        let all: Vec<_> = geometries.iter().map(|g| g.for_card([there(g.transform()), if g.counts().0 != 0 { ALIGN } else { 0 }, ALIGN])).collect();
        ask(&self.device, &inputs(of.kind, flags, if of.kind == TOP { of.count } else { all.len() as u32 }, ALIGN, &all))
    }

    /// The same for a description of the engine's. Where none are built those of geometry take nothing: that is the engine's own word for none, and it
    /// takes no memory and builds nothing then.
    ///
    /// # Safety
    /// It and its geometries are alive for the call.
    pub(crate) unsafe fn sizes_of(&self, description: usize) -> [u64; 3] {
        // SAFETY: the caller's.
        unsafe {
            let of = get::<Inputs>(description);
            if !self.on && of.kind != TOP {
                return [0; 3];
            }
            // (Nor is one of instances ever built: as on a card that builds none. The engine's five took 16 MiB.)
            if !self.on && super::hollow::small() {
                return [NOBODY; 3];
            }
            self.sizes(&of, &of.geometries())
        }
    }

    /// What a structure of one of the game's files is built from.
    pub(super) fn of_file(&self, of: Inputs) -> Inputs {
        if self.files_small.load(Relaxed) { of.to_go_small() } else { of }
    }

    /// The same for the one that goes by `address`: with the flags its memory was taken for.
    pub(super) fn of_file_at(&self, address: u64, of: Inputs) -> Inputs {
        let of = self.of_file(of);
        let at = address.wrapping_sub(self.structures.va);
        let alone = self.names().alone.contains(&at);
        let no_minimize = !alone && self.taken().get(&at).is_some_and(|t| t.no_minimize);
        if alone || no_minimize { Inputs { flags: of.flags & !MINIMIZE_MEMORY, ..of } } else { of }
    }

    /// Memory for a structure of one of the game's files, by the description in its record: the address it goes by.
    ///
    /// # Safety
    /// As [`Self::sizes_of`].
    pub(crate) unsafe fn take_of_file(&self, description: usize) -> Option<u64> {
        // SAFETY: the caller's.
        let (mut of, geometries) = unsafe {
            let of = self.of_file(get(description));
            (of, of.geometries())
        };
        let name = if self.files_small.load(Relaxed) && of.goes_small() { self.names().free.pop() } else { None };
        let mut strip_file = false;
        // (Not without a name for `XIAOHU_NATIVE_RAY_STILL_TRACED`: it expects compaction. `RAY_STILL_TRACE` drops `MINIMIZE_MEMORY` directly while `ROOMY` is free.)
        if let Some(name) = name {
            let by_part = still_trace_on();
            if let Some(room) = room_for_tracing().or_else(room_for_still_trace)
                && for_tracing_alone(of.flags, room)
            {
                of.flags &= !MINIMIZE_MEMORY;
                self.counts.alone.fetch_add(1, Relaxed);
                if by_part {
                    self.counts.still_trace_files.fetch_add(1, Relaxed);
                }
                self.names().alone.insert(name);
            } else {
                // Recycled names keep their prior `alone` bit unless cleared even when `RAY_STILL_TRACE` is toggled off live (e.g. Photo Mode).
                self.names().alone.remove(&name);
            }
        } else if room_for_still_trace().is_some_and(|room| file_for_tracing_alone(of.flags, room)) {
            of.flags &= !MINIMIZE_MEMORY;
            strip_file = true;
        }
        let [bytes, ..] = self.sizes(&of, &geometries);
        // (Without a name to spare it lies where its address says, as big as it is.)
        let Some(name) = name else {
            let va = self.take(bytes)?;
            if strip_file {
                if let Some(t) = self.taken().get_mut(&(va - self.structures.va)) {
                    t.no_minimize = true;
                }
                self.counts.still_trace_files.fetch_add(1, Relaxed);
            }
            return Some(va);
        };
        match self.structures.take(bytes) {
            Ok(place) => {
                let id = self.counts.taken.fetch_add(1, Relaxed) + 1;
                self.notes("taken", name, bytes);
                self.place_is(name + ALIGN, (place / ALIGN) as u32);
                self.taken().insert(name, Taken { len: bytes, id, lies: Some(Lies { at: place, bytes, id, asked: false }), ..Default::default() });
                if let Some(watch) = &self.watch {
                    watch.taken(self.structures.va + name, self.structures.va + place, bytes);
                }
                Some(self.structures.va + name)
            }
            Err(_) => {
                self.names().free.push(name);
                self.counts.refused.fetch_add(1, Relaxed);
                None
            }
        }
    }

    /// Where a structure lies that goes by an address, and how much memory it has there.
    pub(super) fn lies(&self, address: u64) -> Option<(u64, u64)> {
        self.taken().get(&address.wrapping_sub(self.structures.va)).map(|t| t.lies.map_or((address, t.len), |l| (self.structures.va + l.at, l.bytes)))
    }

    /// It has been built at its full size and is on its way to a smaller place, or there.
    /// (Not if the list that built it never ran: then there is nothing yet.)
    pub(super) fn gets_small(&self, address: u64) -> bool {
        let at = address.wrapping_sub(self.structures.va);
        let s = self.small();
        let lies = self.taken().get(&at).and_then(|t| t.lies);
        lies.is_some_and(|l| l.asked && !s.asked.iter().any(|a| a.which == (at, l.id) && a.list.list.is_lost()))
    }

    /// The open list `list` builds a file's structure and writes how small it can be: where to. `None`: nobody wants to know.
    pub(super) fn asks_small(&self, address: u64, list: u64) -> Option<(ID3D12Resource, u64)> {
        let at = address.wrapping_sub(self.structures.va);
        let mut s = self.small();
        let mut taken = self.taken();
        let lies = taken.get_mut(&at)?.lies.as_mut()?;
        let which = (at, lies.id);
        // (Whoever asked before did so in a list that never runs.)
        if lies.asked
            && let Some(n) = s.asked.iter().position(|a| a.which == which)
        {
            let before = s.asked.remove(n);
            s.free.push(before.number);
        }
        let number = s.free.pop();
        lies.asked = number.is_some();
        let number = number?;
        // SAFETY: a number of the mapping, which no list on its way writes.
        unsafe { s.number(number).write_volatile(0) };
        s.asked.push(Asked { list: PendingList::new(list), number, which });
        Some((s.buffer.clone(), number))
    }

    /// Structures of files whose smaller size is known: from where to where the open list `list` has to copy them.
    pub(super) fn moves(&self, list: u64) -> Vec<(u64, u64)> {
        let mut s = self.small();
        let now = self.frame.load(Relaxed);
        let mut all = Vec::new();
        if s.known.is_empty() || now < s.later || (s.known.len() < COMPANY && now < s.since + TOGETHER) {
            return all;
        }
        let mut twice = s.twice();
        let taken = self.taken();
        while all.len() < MOVES
            && let Some((which, bytes)) = s.known.pop_front()
        {
            // (One that was given back needs none.)
            let Some(lies) = lies_of(&taken, which) else { continue };
            if twice != 0 && twice + bytes > s.twice_at_most {
                s.known.push_front((which, bytes));
                self.counts.twice.fetch_add(1, Relaxed);
                break;
            }
            twice += bytes;
            // (Nobody waits for memory here: every recorder that builds needs these locks.)
            let Ok(to) = self.structures.take_behind(bytes) else {
                // It stays where it is, and rays hit it there. There may be room when others have gone.
                s.known.push_front((which, bytes));
                s.later = now + LATER;
                self.counts.no_room.fetch_add(1, Relaxed);
                break;
            };
            s.moving.push(Moving { list: PendingList::new(list), which, to, bytes });
            all.push((self.structures.va + lies.at, self.structures.va + to));
        }
        all
    }

    /// What lists of some frames ago did for structures of files: their smaller size is there, or they are where they stay.
    fn settle(&self, now: u64) {
        let mut s = self.small();
        let mut taken = self.taken();
        let asked: Vec<_> = s.asked.extract_if(.., |a| a.list.is_over(now)).collect();
        for Asked { list, number, which } in asked {
            // SAFETY: a number of the mapping, and the list that writes it is through or never runs.
            let bytes = unsafe { s.number(number).read_volatile() }.next_multiple_of(ALIGN);
            s.free.push(number);
            let Some(lies) = lies_of(&taken, which) else { continue };
            if list.list.is_lost() {
                // (It was not built either: the engine may have that done again.)
                if let Some(l) = taken.get_mut(&which.0).and_then(|t| t.lies.as_mut()) {
                    l.asked = false;
                }
            } else if bytes != 0 && bytes < lies.bytes {
                s.knows(which, bytes, now);
            }
        }
        let moved: Vec<_> = s.moving.extract_if(.., |m| m.list.is_over(now)).collect();
        for Moving { list, which, to, bytes } in moved {
            if list.list.is_lost() {
                s.knows(which, bytes, now);
            }
            if list.list.is_lost() || lies_of(&taken, which).is_none() {
                self.structures.leave(to, bytes, now);
                continue;
            }
            let Some(t) = taken.get_mut(&which.0) else { continue };
            let Some(l) = &mut t.lies else { continue };
            // Lists of instances built from here on name the new place. Those on their way may name either.
            self.place_is(which.0 + ALIGN, (to / ALIGN) as u32);
            s.old.push_back((now, l.at, l.bytes));
            s.waits += l.bytes;
            self.counts.files_small.fetch_add(1, Relaxed);
            self.counts.files_less.fetch_add(l.bytes - bytes, Relaxed);
            (l.at, l.bytes) = (to, bytes);
            if let Some(watch) = &self.watch {
                watch.moved(self.structures.va + which.0, self.structures.va + to, bytes);
            }
            t.built = t.built.map(|b| Built { small: true, ..b });
        }
        drop(taken);
        let mut tops = self.tops();
        let mut left = Left::default();
        tops.built.values_mut().for_each(|t| t.look(&mut left));
        let over: Vec<_> = tops.again.extract_if(.., |a| a.list.is_over(now)).collect();
        for a in over {
            // (Not if the engine had it built since, or gave it back.)
            let top = tops.built.get_mut(&a.of.0).filter(|t| !a.list.list.is_lost() && !t.is_on_its_way() && t.sure == Some(a.of.1));
            let Some(top) = top else {
                left.ours.push((a.to, a.bytes));
                continue;
            };
            left.ours.extend(top.ours.replace((a.to, a.bytes)));
            top.sure = Some(a.now);
            self.counts.of_ours.fetch_add(1, Relaxed);
        }
        self.leave_these(left, now);
        let of_all = tops.built.values().filter_map(TopBuilt::oldest).min().unwrap_or(u64::MAX);
        let in_use = tops.built.values().filter(|t| t.is_in_use(now)).filter_map(TopBuilt::oldest).min().unwrap_or(u64::MAX);
        self.counts.old_most.fetch_max(s.waits, Relaxed);
        while let Some((since, at, bytes)) = next_if(&mut s.old, |o| o.0 < in_use) {
            // (One that was neither built nor read for long still names it: it is shown empty until it is built anew.)
            if since >= of_all {
                tops.lost = Some(since);
            }
            s.waits -= bytes;
            if let Some(watch) = &self.watch {
                watch.leaves(self.structures.va + at);
            }
            self.structures.leave(at, bytes, now);
        }
        let mut released_held = Vec::new();
        if self.hold_freed {
            let oldest_all = tops.built.values().filter_map(TopBuilt::oldest_content_order).min();
            let oldest_in_use = tops.built.values().filter(|t| t.is_in_use(now)).filter_map(TopBuilt::oldest_content_order).min();
            let mut held = self.held();
            let mut i = 0;
            while i < held.len() {
                if let Some(ord) = held[i].cleared_order
                    && oldest_in_use.is_none_or(|min_ord| ord < min_ord)
                {
                    if oldest_all.is_some_and(|all_min| ord >= all_min) {
                        tops.lost_order = Some(tops.lost_order.map_or(ord, |prev| prev.max(ord)));
                    }
                    released_held.push(held.remove(i).expect("in range"));
                } else {
                    i += 1;
                }
            }
            let mut bytes: u64 = held.iter().map(HeldBlas::bytes).sum();
            while bytes > HELD_CAP {
                let Some(pos) = held.iter().position(|h| h.cleared_order.is_some()) else { break };
                let h = held.remove(pos).expect("in range");
                bytes = bytes.saturating_sub(h.bytes());
                if let Some(ord) = h.cleared_order {
                    tops.lost_order = Some(tops.lost_order.map_or(ord, |prev| prev.max(ord)));
                }
                self.counts.held_evicted.fetch_add(1, Relaxed);
                released_held.push(h);
            }
            self.counts.held_now.store(held.len() as u64, Relaxed);
            self.counts.held_bytes.store(bytes, Relaxed);
        }
        drop(tops);
        drop(s);
        for h in released_held {
            self.release_held(h, now);
        }
        self.bump();
    }

    fn held(&self) -> MutexGuard<'_, VecDeque<HeldBlas>> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn release_held(&self, h: HeldBlas, now: u64) {
        self.counts.held_released.fetch_add(1, Relaxed);
        if let Some(watch) = &self.watch {
            watch.given_back(self.structures.va + h.at);
        }
        if let Some((place, bytes)) = h.beside {
            self.pool.leave(place, bytes, now);
        }
        if let Some(ib_cache) = &self.ib_cache {
            for (off, bytes) in h.unpacked_ibs {
                ib_cache.leave(off, bytes, now);
            }
        }
        if let Some(l) = h.lies {
            self.structures.leave(l.at, l.bytes, now);
            self.names().leaving.push_back((now, h.at));
        } else {
            self.structures.leave(h.at, h.len, now);
        }
    }

    fn leave_these(&self, left: Left, now: u64) {
        left.kept.iter().for_each(|k| self.pool.leave(k.place, k.bytes(), now));
        left.ours.iter().for_each(|&(at, bytes)| self.structures.leave(at, bytes, now));
        if let Some(watch) = &self.watch {
            left.ours.iter().for_each(|(at, _)| watch.given_back(self.structures.va + at));
        }
    }

    /// For the watch: ours is built at `to` in the list that was begun then, of what is kept.
    pub(super) fn tells_of_ours(&self, kept: &Kept, to: u64, began: std::time::Instant) {
        if let Some(watch) = &self.watch {
            watch.scene(to, kept.names.iter().map(|(at, _)| self.structures.va + at), began);
        }
    }

    /// A program of the open list `list` reads the structure of instances at `address`: which one it gets, the engine's or the one we built since. What that
    /// names stays for some frames. `None`: it was built so long ago that what it names may not be there any more.
    pub(super) fn reads(&self, address: u64, list: u64) -> Option<u64> {
        let mut tops = self.tops();
        let (lost, lost_order) = (tops.lost, tops.lost_order);
        let Some(top) = tops.built.get_mut(&address.wrapping_sub(self.structures.va)) else { return Some(address) };
        top.read = self.frame.load(Relaxed);
        // (The engine's newest stands there for the list that builds it, and for those begun when that one was handed over. Others may run in front of it.)
        let newest = top.next.as_ref().filter(|n| n.on == list || n.list.is_over());
        let ours = top.ours.filter(|_| newest.is_none());
        let built = newest.map(|n| n.frame).or(top.sure).or(top.next.as_ref().map(|n| n.frame));
        let content = newest.map(|n| n.content).unwrap_or(top.content);
        // (Ours is as old as `sure` says, and can be too old like any other: once nothing is kept of it no old place waits for it for good.)
        let is_lost = lost.is_some_and(|lost| built.is_some_and(|built| built <= lost))
            || lost_order.is_some_and(|lo| matches!(content, SceneContent::Instances(ord) if ord <= lo));
        (!is_lost).then(|| ours.map_or(address, |(at, _)| self.structures.va + at))
    }

    /// Room in the pool for the descriptions of a structure of few instances, with which structures they name (`named`: their addresses, as the engine wrote them;
    /// asked for only if it is needed). (`None`: nothing moves, it has more, one of them is nobody's or not built, or there is no room. Then it is not built again
    /// by us.)
    pub(super) fn keeps_instances(&self, of: &Inputs, named: impl FnOnce() -> Option<Vec<u64>>) -> Option<Kept> {
        if !self.files_small.load(Relaxed) || of.kind != TOP || !(1..=FEW).contains(&of.count) {
            return None;
        }
        let named = named()?;
        let names: Option<Arc<[Which]>> = {
            let taken = self.taken();
            // (One nobody has built yet does not count: it could be built for the first time in a list beside ours.)
            let who = |address: u64| {
                let at = address.wrapping_sub(self.structures.va);
                taken.get(&at).filter(|t| t.built.is_some()).map(|t| (at, t.id))
            };
            named.into_iter().filter(|&address| address != 0).map(who).collect()
        };
        let names = names?;
        let place = self.pool.take(INSTANCE * u64::from(of.count)).ok()?;
        Some(Kept { of: *of, place, names })
    }

    /// The open list that builds the structure of instances at `address` ([`Self::built`]) writes them there, too.
    pub(super) fn keeps_these(&self, address: u64, kept: Kept) {
        let at = address.wrapping_sub(self.structures.va);
        let before = match self.tops().built.get_mut(&at).and_then(|t| t.next.as_mut()) {
            Some(next) => next.kept.replace(kept),
            None => Some(kept),
        };
        if let Some(k) = before {
            self.pool.leave(k.place, k.bytes(), self.frame.load(Relaxed));
        }
    }

    /// Structures of instances the engine has not had built for some time, though something they may name has moved since. (Whether they are read or not: after a
    /// long pause the first frame reads them, and then it is too late.)
    pub(super) fn stale(&self) -> Vec<u64> {
        if !self.files_small.load(Relaxed) {
            return Vec::new();
        }
        let now = self.frame.load(Relaxed);
        let waits = self.small().old.back().map(|o| o.0);
        let (mut stale, mut left) = (Vec::new(), Left::default());
        {
            let taken = self.taken();
            let mut tops = self.tops();
            let TopHistory { built, again, lost, .. } = &mut *tops;
            let Some(moved) = waits.max(*lost) else { return stale };
            for (&at, top) in built.iter_mut() {
                let is_stale = !top.is_on_its_way() && top.sure.is_some_and(|s| s <= moved && s + AGAIN <= now) && again.iter().all(|a| a.of.0 != at);
                let Some(kept) = top.kept.as_ref().filter(|_| is_stale) else { continue };
                if kept.names.iter().all(|(at, id)| taken.get(at).is_some_and(|t| t.id == *id)) {
                    stale.push(at);
                } else {
                    // (One it names was given back since. Nobody reads it any more, or whoever does finds what the engine left there: it is not for us to build.)
                    left.kept.extend(top.kept.take());
                }
            }
        }
        self.leave_these(left, now);
        stale
    }

    /// What one of these was built of.
    pub(super) fn kept_of(&self, stale: u64) -> Option<Inputs> {
        self.tops().built.get(&stale)?.kept.as_ref().map(|k| k.of)
    }

    /// One of these is built again in the open list `list`: what of, and where to. (Not where it is: programs read it there.)
    pub(super) fn again_at(&self, stale: u64, bytes: u64, list: u64) -> Option<(Kept, u64)> {
        let to = self.structures.take_now(bytes).ok()?;
        let mut tops = self.tops();
        let now = self.frame.load(Relaxed);
        let of = tops.built.get(&stale).and_then(|top| Some((top.kept.clone()?, top.sure?)));
        let Some((kept, since)) = of else {
            self.structures.leave(to, bytes, now);
            return None;
        };
        tops.again.push(Again { list: PendingList::new(list), now, of: (stale, since), to, bytes });
        let to = self.structures.va + to;
        if let Some(watch) = &self.watch {
            watch.taken(to, to, bytes);
        }
        Some((kept, to))
    }

    #[cfg(test)]
    pub(super) fn twice_at_most(&self, bytes: u64) {
        self.small().twice_at_most = bytes;
    }

    /// The most bytes of old places that waited.
    #[cfg(test)]
    pub(super) fn old_most(&self) -> u64 {
        self.counts.old_most.load(Relaxed)
    }

    /// Where some lay that have moved, as long as those places are kept.
    #[cfg(test)]
    pub(super) fn old_places(&self) -> Vec<u64> {
        self.small().old.iter().map(|o| self.structures.va + o.1).collect()
    }

    /// What is dealt out: bytes of structures, bytes beside them, and names.
    #[cfg(test)]
    pub(super) fn used(&self) -> (u64, u64, usize) {
        (self.structures.bytes().0, self.pool.bytes().0, (NAMES / NAME) as usize - self.names().free.len())
    }

    /// All addresses nobody has, so that there are none to be had: for tests.
    #[cfg(test)]
    pub(super) fn take_the_rest(&self) -> Vec<(u64, u64)> {
        let sizes = (0..32).rev().map(|n| ALIGN << n);
        sizes.flat_map(|bytes| std::iter::from_fn(move || self.structures.take_bare(bytes)).map(move |at| (at, bytes))).collect()
    }

    #[cfg(test)]
    pub(super) fn leave_the_rest(&self, rest: Vec<(u64, u64)>) {
        rest.into_iter().for_each(|(at, bytes)| self.structures.leave_bare(at, bytes, self.frame.load(Relaxed)));
    }

    fn tops(&self) -> MutexGuard<'_, TopHistory> {
        self.tops.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn names(&self) -> MutexGuard<'_, Names> {
        self.names.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn small(&self) -> MutexGuard<'_, Small> {
        self.small.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Memory for a structure: its address.
    pub(crate) fn take(&self, bytes: u64) -> Option<u64> {
        match self.structures.take(bytes) {
            Ok(at) => {
                let id = self.counts.taken.fetch_add(1, Relaxed) + 1;
                self.notes("taken", at, bytes);
                self.taken().insert(at, Taken { len: bytes, id, ..Default::default() });
                if let Some(watch) = &self.watch {
                    watch.taken(self.structures.va + at, self.structures.va + at, bytes);
                }
                Some(self.structures.va + at)
            }
            Err(_) => {
                self.counts.refused.fetch_add(1, Relaxed);
                None
            }
        }
    }

    /// A stretch the engine deals out by itself: memory comes behind the pieces.
    pub(crate) fn take_stretch(&self, bytes: u64) -> Option<u64> {
        let at = self.structures.take_bare(bytes)?;
        self.dealt.lock().unwrap_or_else(|e| e.into_inner()).push((at, bytes));
        Some(self.structures.va + at)
    }

    /// The engine dealt out a piece of its stretch. `false`: there is no memory for it.
    pub(crate) fn piece(&self, address: u64, bytes: u64) -> bool {
        if !self.holds(address) || bytes == 0 {
            return false;
        }
        let at = address - self.structures.va;
        if self.structures.back(at, bytes).is_err() {
            self.counts.refused.fetch_add(1, Relaxed);
            return false;
        }
        let id = self.counts.taken.fetch_add(1, Relaxed) + 1;
        self.notes("dealt out", at, bytes);
        // (What lay there and began elsewhere is overwritten soon. One that begins at the same place gets a new entry when it is built.)
        let before = {
            let mut taken = self.taken();
            self.fading().retain(|&(_, from, len)| {
                let over = from != at && from < at + bytes && at < from + len;
                // (Where one was built anew at its beginning, the entry is that one's.)
                let is_anothers = self.neighbours && taken.get(&from).is_some_and(|t| t.built.is_some());
                if over && !is_anothers {
                    self.place_is(from, NOWHERE);
                }
                // (Where the card notes them, a list from before may do that after this: see [`Self::overlaid`].)
                !over || self.by_card
            });
            taken.insert(at, Taken { len: bytes, id, dealt: true, ..Default::default() })
        };
        // (One that began there and that nobody told us the end of.)
        if let Some(t) = before {
            self.leaves(at, &t, self.frame.load(Relaxed));
            self.bump();
        }
        if let Some(watch) = &self.watch {
            watch.dealt(address, bytes);
        }
        true
    }

    /// The engine gives an address back (`why`: for whoever looks at it later). `true`: it was ours to deal out, and nobody else has to hear
    /// of it.
    pub(crate) fn given_back(&self, address: u64, why: &'static str) -> bool {
        if !self.holds(address) {
            return false;
        }
        let at = address - self.structures.va;
        self.notes(why, at, 0);
        let now = self.frame.load(Relaxed);
        // (The first piece of a stretch begins where the stretch does. The engine gives the stretch back when nothing of it is used.)
        let gone = self.taken().remove(&at);
        if let Some(t) = gone {
            self.leaves(at, &t, now);
            self.bump();
            return !t.dealt;
        }
        let mut stretches = self.dealt.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = stretches.iter().position(|s| s.0 == at) {
            let (at, bytes) = stretches.swap_remove(i);
            let left: Vec<_> = self.taken().extract_if(|a, _| (at..at + bytes).contains(a)).collect();
            left.iter().for_each(|(at, t)| self.leaves(*at, t, now));
            self.structures.leave_bare(at, bytes, now);
            self.bump();
            return true;
        }
        // (A piece nobody told us of is the engine's own to give back.)
        !stretches.iter().any(|&(from, bytes)| (from..from + bytes).contains(&at))
    }

    fn notes(&self, what: &'static str, at: u64, number: u64) {
        if super::listing::follows_rays() {
            self.past.lock().unwrap_or_else(|e| e.into_inner()).push((self.frame.load(Relaxed), what, at, number));
        }
    }

    /// What became of each structure, a line each: the frame, what, its address, and a number (bytes, an entry, flags, or another address).
    pub(super) fn past(&self) -> String {
        let all = self.past.lock().unwrap_or_else(|e| e.into_inner());
        let mut text = format!("now {}\n", self.frame.load(Relaxed));
        all.iter().for_each(|(frame, what, at, number)| text.push_str(&format!("{frame} {what} {:#x} {number:#x}\n", self.structures.va + at)));
        text
    }

    /// There is no structure of instances there any more.
    fn forgets(&self, at: u64, now: u64) {
        let Some(top) = self.tops().built.remove(&at) else { return };
        let mut left = Left::default();
        top.goes(&mut left);
        self.leave_these(left, now);
    }

    fn leaves(&self, at: u64, t: &Taken, now: u64) {
        self.counts.given_back.fetch_add(1, Relaxed);
        self.forgets(at, now);
        // The list of places keeps it until its memory goes ([`Rays::frame`]): the card reads that list when it builds, and may be two frames behind.
        // The engine gives a structure back a frame or two after its last use. (Until 12-24 it was struck out at once, and what it belonged to was
        // missing from reflections for a frame.)
        let mut fading = self.fading();
        fading.retain(|f| f.1 != at);
        fading.push((now, at, t.span()));
        drop(fading);
        if self.hold_freed && !t.top && !t.dealt {
            let h = HeldBlas {
                at,
                len: t.len,
                lies: t.lies,
                beside: t.beside,
                unpacked_ibs: t.unpacked_ibs.iter().flatten().map(|e| (e.off, e.bytes)).collect(),
                since_frame: now,
                cleared_order: None,
            };
            let bytes = h.bytes();
            let mut held = self.held();
            held.push_back(h);
            let total_count = held.len() as u64;
            drop(held);
            self.counts.held_now.store(total_count, Relaxed);
            let total_bytes = self.counts.held_bytes.fetch_add(bytes, Relaxed) + bytes;
            self.counts.held_peak.fetch_max(total_bytes, Relaxed);
            return;
        }
        if let Some(watch) = &self.watch {
            watch.given_back(self.structures.va + at);
        }
        if let Some((place, bytes)) = t.beside {
            self.pool.leave(place, bytes, now);
        }
        if let Some(ib_cache) = &self.ib_cache {
            for entry in t.unpacked_ibs.iter().flatten() {
                ib_cache.leave(entry.off, entry.bytes, now);
            }
        }
        if let Some(l) = t.lies {
            self.structures.leave(l.at, l.bytes, now);
            self.names().leaving.push_back((now, at));
        } else if t.dealt {
            self.structures.leave_memory(at, t.len, now);
        } else {
            self.structures.leave(at, t.len, now);
        }
    }

    // -----------------------------------------------------------------------
    // What the recorder does.
    // -----------------------------------------------------------------------

    /// How much memory a structure's address has, and what was built there.
    pub(super) fn at(&self, address: u64) -> Option<(u64, Option<Built>)> {
        if !self.holds(address) {
            return None;
        }
        self.taken().get(&(address - self.structures.va)).map(|t| (t.len, t.built))
    }

    #[inline]
    fn bump(&self) {
        self.generation.fetch_add(1, Release);
    }

    /// Monotonic generation of structure state visible to [`Self::resolve`].
    #[inline]
    pub(super) fn generation(&self) -> u64 {
        self.generation.load(Acquire)
    }

    /// Combined lookup of `at`, `reads`, and `beside` taking `taken` once and `tops` once.
    pub(super) fn resolve(&self, address: u64, list: u64) -> Resolved {
        if !self.holds(address) {
            return Resolved { in_field: false, built: false, shown: None, beside: None, cacheable: false };
        }
        let at = address - self.structures.va;
        let (in_field, built, beside) = match self.taken().get(&at) {
            Some(t) => (true, t.built.is_some(), t.beside.map(|(place, _)| place)),
            None => (false, false, None),
        };
        if !built {
            return Resolved { in_field, built: false, shown: None, beside: None, cacheable: false };
        }
        let mut tops = self.tops();
        let (lost, lost_order) = (tops.lost, tops.lost_order);
        let Some(top) = tops.built.get_mut(&at) else {
            return Resolved { in_field: true, built: true, shown: Some(address), beside, cacheable: self.watch.is_none() };
        };
        top.read = self.frame.load(Relaxed);
        let newest = top.next.as_ref().filter(|n| n.on == list || n.list.is_over());
        let pending_other = top.next.is_some() && newest.is_none();
        let ours = top.ours.filter(|_| newest.is_none());
        let built_frame = newest.map(|n| n.frame).or(top.sure).or(top.next.as_ref().map(|n| n.frame));
        let content = newest.map(|n| n.content).unwrap_or(top.content);
        let is_lost = lost.is_some_and(|lost| built_frame.is_some_and(|built| built <= lost))
            || lost_order.is_some_and(|lo| matches!(content, SceneContent::Instances(ord) if ord <= lo));
        let shown = (!is_lost).then(|| ours.map_or(address, |(at, _)| self.structures.va + at));
        Resolved { in_field: true, built: true, shown, beside, cacheable: shown.is_some() && !pending_other && self.watch.is_none() }
    }

    /// Records which recording list built the structure at `address` so cross-list refits can
    /// verify that list has been handed over to a GPU queue.
    pub(super) fn built_on(&self, address: u64, list: u64) {
        if !refit_submitted_wanted() || !self.holds(address) {
            return;
        }
        let at = address - self.structures.va;
        let mut taken = self.taken();
        if let Some(t) = taken.get_mut(&at) {
            t.built_on = Some((list, handed::of(list)));
        }
    }

    /// Whether the structure at `address` has a build usable as a `PERFORM_UPDATE` source on
    /// recording list `list`: always true when `XIAOHU_NATIVE_RAY_REFIT_SUBMITTED` is off, or when
    /// the build was recorded on `list` itself or on a list already handed over to a GPU queue.
    pub(super) fn source_submitted(&self, address: u64, list: u64) -> bool {
        if !refit_submitted_wanted() || !self.holds(address) {
            return true;
        }
        let at = address - self.structures.va;
        let ready = self.taken().get(&at).is_none_or(|t| {
            t.built_on.as_ref().is_none_or(|(built_list, h)| *built_list == list || h.is_over())
        });
        if !ready {
            static UNBUILT: AtomicU64 = AtomicU64::new(0);
            let n = UNBUILT.fetch_add(1, Relaxed) + 1;
            if n <= 8 || n.is_power_of_two() {
                tracing::info!(
                    refits = n,
                    address = format_args!("{address:#x}"),
                    list,
                    "PC renderer: refit source build not handed over yet, building anew ({REFIT_SUBMITTED}=1)"
                );
            }
        }
        ready
    }

    /// Checks which packed sub-geometries of `address` already have a ready unpacked 16-bit index buffer
    /// in `ib_cache` under a single `taken` lock so refits can skip `packed_input_bytes`, `on_card`, and `bench`.
    pub(super) fn cached_ib_hits(&self, address: u64, geometries: &[Geometry], list: u64) -> Vec<Option<u64>> {
        let mut hits = vec![None; geometries.len()];
        let Some(ib_cache) = self.ib_cache.as_ref() else { return hits };
        if !self.holds(address) {
            return hits;
        }
        let at = address - self.structures.va;
        let taken = self.taken();
        let Some(t) = taken.get(&at) else { return hits };
        for (i, g) in geometries.iter().enumerate() {
            let bytes = g.unpacked()[0];
            if bytes == 0 {
                continue;
            }
            let key = (g.numbers_at(), g.triangles(), g.counts().1, g.turned());
            if let Some(Some(entry)) = t.unpacked_ibs.get(i)
                && entry.key == key
                && entry.bytes >= bytes
                && (entry.ready.load(Acquire) || entry.list == list)
            {
                hits[i] = Some(ib_cache.va + entry.off);
            }
        }
        hits
    }

    /// Returns `(gpu_va, hit)` for an unpacked 16-bit index buffer belonging to `address` sub-geometry
    /// `geom_idx`. When `allow_hit` is true, `key` matches, and the recording list has been handed over
    /// to a queue ([`ran`]) — or is `list` itself — returns `(va, true)` so `Step::Triangles` can be skipped.
    pub(super) fn cached_ib(&self, address: u64, geom_idx: usize, key: (u64, u32, u32, bool), bytes: u64, allow_hit: bool, list: u64) -> Option<(u64, bool)> {
        let ib_cache = self.ib_cache.as_ref()?;
        if !self.holds(address) || bytes == 0 {
            return None;
        }
        let at = address - self.structures.va;
        let now = self.frame.load(Relaxed);
        let mut taken = self.taken();
        let t = taken.get_mut(&at)?;
        if t.unpacked_ibs.len() <= geom_idx {
            t.unpacked_ibs.resize(geom_idx + 1, None);
        }
        if allow_hit
            && let Some(entry) = &t.unpacked_ibs[geom_idx]
            && entry.key == key
            && entry.bytes >= bytes
            && (entry.ready.load(Acquire) || entry.list == list)
        {
            return Some((ib_cache.va + entry.off, true));
        }
        if let Some(old) = t.unpacked_ibs[geom_idx].take() {
            ib_cache.leave(old.off, old.bytes, now);
        }
        // Optional cache called under `self.taken()`: never stall 525 ms in `Field::take` or pin new 2 MiB heaps when VRAM is short.
        if super::card::short() {
            return None;
        }
        let off = ib_cache.take_now(bytes).ok()?;
        let ready = pending_ib_ready(list);
        t.unpacked_ibs[geom_idx] = Some(CachedIb { key, off, bytes, list, ready });
        Some((ib_cache.va + off, false))
    }

    /// What [`Self::packed_are`] was told of the structure at `address`.
    pub(super) fn packed_before(&self, address: u64) -> Vec<[u64; 3]> {
        self.taken().get(&address.wrapping_sub(self.structures.va)).map(|t| t.packed.clone()).unwrap_or_default()
    }

    /// The packed lists of triangles the structure at `address` is built of and how long each is, for the next time it is brought up to date: its
    /// triangles are the same then (the builder asks for that), and so are the lists' lengths. Empty: it is built anew, and nothing is known of it.
    pub(super) fn packed_are(&self, address: u64, packed: Vec<[u64; 3]>) {
        if let Some(t) = self.taken().get_mut(&address.wrapping_sub(self.structures.va))
            && t.packed != packed
        {
            t.packed = packed;
        }
    }

    /// Releases any previously cached unpacked index buffers for `address`.
    pub(super) fn clear_cached_ibs(&self, address: u64) {
        let Some(ib_cache) = &self.ib_cache else { return };
        if !self.holds(address) {
            return;
        }
        let at = address - self.structures.va;
        let now = self.frame.load(Relaxed);
        let mut taken = self.taken();
        if let Some(t) = taken.get_mut(&at) {
            for entry in t.unpacked_ibs.drain(..).flatten() {
                ib_cache.leave(entry.off, entry.bytes, now);
            }
        }
    }

    /// Whether a structure of instances was built at an address and is there still: one a ray may begin in.
    pub(super) fn stands(&self, address: u64) -> bool {
        self.holds(address) && self.taken().get(&(address - self.structures.va)).is_some_and(|t| t.top && t.built.is_some())
    }

    /// For people: what lies at an address where no structure's memory begins, and since when.
    pub(super) fn whereabouts(&self, address: u64) -> String {
        if !self.holds(address) {
            return format!("{address:#x}, not among the structures");
        }
        let at = address - self.structures.va;
        if let Some((from, len)) = self.taken().iter().map(|(from, t)| (*from, t.span())).find(|&(from, len)| (from..from + len).contains(&at)) {
            return format!("{address:#x}, {} bytes into one of {len}", at - from);
        }
        let now = self.frame.load(Relaxed);
        if let Some(&(since, from, _)) = self.fading().iter().find(|&&(_, from, len)| (from..from + len).contains(&at)) {
            return format!("{address:#x}, given back {} frames ago{}", now.saturating_sub(since), if from == at { "" } else { ", inside another" });
        }
        let dealt = self.dealt.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|&(from, len)| (from..from + len).contains(&at));
        format!("{address:#x}, {}", if dealt { "in a stretch of the engine's, dealt out to nobody" } else { "given back long ago or never dealt out" })
    }

    /// A structure is built at an address from here on. `beside`: the bytes that are kept beside it, `top`: it is one of instances, and next time it may be
    /// some more. Where they go (the same place as before if it serves), or [`NOWHERE`].
    ///
    /// The list of places does not name one of instances. It is what instances are looked up in, and one that still names a structure long given back
    /// may find that of instances at the same address, which no instance can be of: what the builder makes of it nobody knows.
    pub(super) fn built(&self, address: u64, built: Built, beside: u64, top: Option<u64>) -> u32 {
        self.built_with(address, built, beside, top.map(|list| (list, 1)))
    }

    /// As [`Self::built`], with the instance count (`0` for an empty scene that points at no bottom-level structure).
    pub(super) fn built_with(&self, address: u64, built: Built, beside: u64, top: Option<(u64, u32)>) -> u32 {
        let at = address.wrapping_sub(self.structures.va);
        let now = self.frame.load(Relaxed);
        self.notes("built", at, built.flags.into());
        let mut taken = self.taken();
        let Some(t) = taken.get_mut(&at) else { return NOWHERE };
        let serves = |have: u64| have >= beside && have <= 2 * beside.next_multiple_of(4096);
        if let Some((place, bytes)) = t.beside.filter(|&(_, bytes)| beside == 0 || !serves(bytes)) {
            self.pool.leave(place, bytes, now);
            t.beside = None;
        }
        if t.beside.is_none() && beside != 0 {
            let bytes = if top.is_some() { beside + beside / 4 } else { beside };
            t.beside = self.pool.take(bytes).ok().map(|place| (place, bytes));
        }
        t.built = Some(built);
        t.top = top.is_some();
        if let Some((list, count)) = top {
            let mut left = Left::default();
            {
                let mut tops = self.tops();
                let content = if count == 0 {
                    SceneContent::Empty
                } else {
                    tops.order += 1;
                    SceneContent::Instances(tops.order)
                };
                let top = tops.built.entry(at).or_default();
                top.look(&mut left);
                let next = Next { frame: now, on: list, list: handed::of(list), kept: None, content };
                left.kept.extend(top.next.replace(next).and_then(|n| n.kept));
            }
            self.leave_these(left, now);
        } else {
            self.forgets(at, now);
        }
        let place = t.beside.map(|(place, _)| place as u32);
        if !self.by_card {
            self.place_is(at, if top.is_some() { NOWHERE } else { place.unwrap_or(UNKEPT) });
        }
        drop(taken);
        self.bump();
        place.unwrap_or(NOWHERE)
    }

    /// A structure was made smaller: what is kept beside it goes along. (The first one's lists still find it where it was.)
    pub(super) fn made_small(&self, from: u64, to: u64) {
        let [from, to] = [from, to].map(|a| a.wrapping_sub(self.structures.va));
        self.notes("made smaller at", from, self.structures.va + to);
        let mut taken = self.taken();
        let Some(source) = taken.get(&from).cloned() else { return };
        if !taken.contains_key(&to) {
            return;
        }
        if let Some(t) = taken.get_mut(&from) {
            t.beside = None;
            t.unpacked_ibs.clear();
        }
        if let Some(t) = taken.get_mut(&to) {
            let now = self.frame.load(Relaxed);
            if let Some((place, bytes)) = t.beside.take() {
                self.pool.leave(place, bytes, now);
            }
            if let Some(ib_cache) = &self.ib_cache {
                for entry in t.unpacked_ibs.drain(..).flatten() {
                    ib_cache.leave(entry.off, entry.bytes, now);
                }
            }
            (t.built, t.built_on, t.beside, t.unpacked_ibs) = (source.built.map(|b| Built { small: true, ..b }), source.built_on, source.beside, source.unpacked_ibs);
            t.top = source.top;
            t.packed = source.packed;
        }
        if !self.by_card {
            self.place_is(to, source.beside.map_or(UNKEPT, |(place, _)| place as u32));
        }
        drop(taken);
        self.bump();
    }

    /// With [`Part::Places`]: what the list of places has to say of the structure at `address`, which the list being recorded has just built (`top`: one of
    /// instances) or made smaller, and where the card writes that ([`note`]). `None`: the processor has written it.
    ///
    /// The processor writes there as soon as something is recorded, and lists from before may still be on their way: they then take a structure for built
    /// that is not yet, and the builder and the rays go through whatever lies there. Our classic engine gives each list a table of its own. Here there is
    /// one table for all, and with this each list finds in it what those before it have built, and no more.
    pub(super) fn noted(&self, address: u64, top: bool) -> Option<(u64, u32)> {
        let entry = address.wrapping_sub(self.structures.va) / ALIGN;
        if !self.by_card || entry >= self.places.bytes() / 4 {
            return None;
        }
        let taken = self.taken();
        let t = taken.get(&(entry * ALIGN)).filter(|t| t.built.is_some())?;
        let word = if top { NOWHERE } else { t.beside.map_or(UNKEPT, |(place, _)| place as u32) };
        Some((self.places.va() + 4 * entry, word))
    }

    /// With [`Part::Places`]: the entries of structures given back lately over whose memory the one at `address` lies, which the list being recorded builds.
    /// [`Self::piece`] has struck them out, but a list from before that built one of them may note it after that, and then it would stand there for good: the
    /// builder would go into the middle of another structure. So the card strikes them out itself, where their memory is written over ([`note`]).
    pub(super) fn overlaid(&self, address: u64) -> Vec<(u64, u32)> {
        if !self.by_card {
            return Vec::new();
        }
        let at = address.wrapping_sub(self.structures.va);
        let taken = self.taken();
        let Some(end) = taken.get(&at).map(|t| at + t.span()) else { return Vec::new() };
        let fading = self.fading();
        let over = fading.iter().filter(|(_, from, len)| {
            *from != at && *from < end && at < from + len && from / ALIGN < self.places.bytes() / 4 && taken.get(from).is_none_or(|t| t.built.is_none())
        });
        over.map(|(_, from, _)| (self.places.va() + 4 * (from / ALIGN), NOWHERE)).collect()
    }

    /// What a program gets that asks for a structure in a table nobody set. (On a Radeon it can stop the card for good to begin a ray in what lies at
    /// address nought. Others take that for a structure with nothing in it, and get it as before.)
    pub(super) fn of_no_table(&self) -> u64 {
        if self.radeon.is_some() { self.nothing } else { 0 }
    }

    /// Whether a pass that names a structure with memory of its own waits for the first build of that, which is to say that it is left out until then. While a world
    /// loads the engine has rays begin in some it has not had built yet. Radeons are reported to stop for good there, in the structure with nothing in it that stands
    /// for them. It is a matter of a few passes: 3 in each of four runs of up to 20 minutes on another card. (Not where nothing is ever built: with the
    /// rays off all of them would be missing for good.)
    pub(super) fn waits_for_the_first_build(&self) -> bool {
        self.on && self.radeon.is_some() && unbuilt_is_left_out()
    }

    /// For the report of a lost card: which heap of ours Windows means by `object`.
    pub(super) fn heap_there(&self, object: usize) -> Option<String> {
        let all = [(&self.structures, careful::STRUCTURES), (&self.pool, careful::BESIDE)];
        all.into_iter().find_map(|(field, what)| Some(format!("a heap for {what}, tile {}", field.heap_there(object)?)))
    }

    /// For a structure of instances: where in the pool it is said where each one's triangles are.
    pub(super) fn beside(&self, address: u64) -> Option<u64> {
        self.taken().get(&address.wrapping_sub(self.structures.va))?.beside.map(|(place, _)| place)
    }

    /// A buffer the lists recorded so far still use.
    pub(super) fn no_longer(&self, buffer: ID3D12Resource) {
        self.old.lock().unwrap_or_else(|e| e.into_inner()).push((self.frame.load(Relaxed), buffer));
    }

    /// Whether a new structure of a file the engine is about to take into the frame waits for a later one ([`turns`]). `most`: the bytes there is room
    /// for in the engine's books.
    pub(super) fn waits(&self, most: u64) -> bool {
        self.on && self.turns.waits(most)
    }

    /// One that did not wait was counted with so many bytes.
    pub(super) fn came(&self, bytes: u64) {
        self.turns.came(bytes);
    }

    /// How full the engine's own lists for rays were in a frame ([`Counts`]), now that it is over.
    pub(super) fn full(&self, materials: u64, files: [u64; 2], bytes: [u64; 2]) {
        let c = &self.counts;
        c.materials.fetch_max(materials, Relaxed);
        c.files_new.fetch_max(files[0], Relaxed);
        c.files_full.fetch_add(u64::from(files[0] != 0 && files[0] >= files[1]), Relaxed);
        c.counted.fetch_max(bytes[0], Relaxed);
        c.allowed.store(bytes[1], Relaxed);
        let waited = self.turns.ended(bytes[0]);
        c.waited.fetch_add(waited, Relaxed);
        c.waited_most.fetch_max(waited, Relaxed);
    }

    /// A list of `count` instances is built: which of them [`Self::far_seen`] wants to have ([`Beat::window`]).
    pub(super) fn far_window(&self, count: u32) -> Option<(u32, usize)> {
        self.beat.window(self.frame.load(Relaxed), count)
    }

    pub(super) fn far_seen(&self, count: u32, instances: &[[u32; 16]]) {
        self.beat.sees(count, instances);
    }

    /// Whether a structure that is there already goes without an update this time ([`beat`]).
    pub(super) fn rests(&self, address: u64) -> bool {
        self.beat.rests(address, self.frame.load(Relaxed))
    }

    /// One of geometry is built anew at `address`.
    pub(super) fn far_anew(&self, address: u64) {
        self.beat.anew(address);
    }

    /// Slice of `count` TLAS instances for [`RAY_REFIT_CULL`].
    pub(super) fn cull_window(&self, count: u32) -> Option<(u32, usize)> {
        self.refit_cull.window(self.frame.load(Relaxed), count)
    }

    pub(super) fn cull_seen(&self, count: u32, instances: &[[u32; 16]]) {
        self.refit_cull.sees(count, instances, crate::engine::camera_place::stance_now());
    }

    /// Whether a BLAS refit at `address` is skipped by [`RAY_REFIT_CULL`].
    pub(super) fn cull_rests(&self, address: u64) -> bool {
        self.refit_cull.rests(address, self.frame.load(Relaxed))
    }

    /// A BLAS is built anew at `address` (`RAY_REFIT_CULL`).
    pub(super) fn cull_anew(&self, address: u64) {
        self.refit_cull.anew(address);
    }

    /// Periodic log line for [`RAY_REFIT_CULL`].
    pub(crate) fn cull_line(&self) -> Option<String> {
        self.refit_cull.line()
    }

    pub(super) fn frame(&self) {
        let now = self.frame.fetch_add(1, Relaxed) + 1;
        if RAY_FAR_BEAT.is_in_place() {
            self.beat.frame(now);
        }
        if RAY_REFIT_CULL.is_in_place() {
            self.refit_cull.note_camera(crate::engine::camera_place::stance_now());
            self.refit_cull.frame(now);
        }
        // (Before the memory is anybody's again. Where something was built since, the entry is that one's.)
        {
            let taken = self.taken();
            self.fading().retain(|&(since, at, _)| {
                let stays = since + super::field::FRAMES > now;
                if !stays && taken.get(&at).is_none_or(|t| t.built.is_none()) {
                    self.place_is(at, NOWHERE);
                }
                stays
            });
        }
        if self.hold_freed {
            let mut tops = self.tops();
            let mut held = self.held();
            let mut bumped = None;
            for h in held.iter_mut() {
                if h.cleared_order.is_none() && h.since_frame + super::field::FRAMES <= now {
                    let ord = *bumped.get_or_insert_with(|| {
                        tops.order += 1;
                        tops.order
                    });
                    h.cleared_order = Some(ord);
                }
            }
        }
        self.settle(now);
        {
            let mut names = self.names();
            while let Some((_, name)) = next_if(&mut names.leaving, |n| n.0 + super::field::FRAMES <= now) {
                names.free.push(name);
            }
        }
        self.structures.frame(now);
        self.pool.frame(now);
        if let Some(ib_cache) = &self.ib_cache {
            ib_cache.frame(now);
        }
        self.old.lock().unwrap_or_else(|e| e.into_inner()).retain(|(since, _)| since + super::field::FRAMES > now);
    }

    /// The buffers programs look a hit's triangle up in, for files: what their names end in, and the bytes that are used.
    pub(super) fn all(&self) -> [(&'static str, &ID3D12Resource, u64); 2] {
        [("-corners.bin", self.pool.resource(), self.pool.end()), ("-places.bin", self.places.resource(), self.places.bytes())]
    }

    /// Every structure in a line: its address, how much memory it has, what it was built as, and what is kept beside it.
    pub(super) fn text(&self) -> String {
        let mut lines: Vec<(u64, Taken)> = self.taken().iter().map(|(&at, t)| (at, t.clone())).collect();
        lines.sort_unstable_by_key(|(at, _)| *at);
        let mut text = format!("from {:#x}\n", self.structures.va);
        for (at, t) in lines {
            let built = t.built.map_or("not built".into(), |b| format!("flags {:#x}{}", b.flags, if b.small { " made smaller" } else { "" }));
            let beside = t.beside.map_or("nothing beside".into(), |(place, bytes)| format!("beside {place:#x}+{bytes:#x}"));
            let (lies, bytes) = t.lies.map_or((at, t.len), |l| (l.at, l.bytes));
            text.push_str(&format!("{:#x} {bytes:#x} {built} {beside} at {:#x}\n", self.structures.va + at, self.structures.va + lies));
        }
        text
    }

    /// The counters in one line.
    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        let (mut alive, mut pieces, mut built) = (0u64, 0u64, 0u64);
        // Those of files that go by a name: how many, how many of them are small, their bytes, and what they had when they were built.
        let mut files = [0u64; 4];
        for t in self.taken().values() {
            alive += 1;
            pieces += if t.dealt { t.len } else { 0 };
            built += u64::from(t.built.is_some());
            if let Some(l) = t.lies {
                [1, u64::from(l.bytes < t.len), l.bytes, t.len].into_iter().zip(&mut files).for_each(|(n, all)| *all += n);
            }
        }
        let of_files = if self.files_small.load(Relaxed) {
            format!(
                " ({} there now, {} of them small, {} MiB in place of {}; {} times one waited as {} MiB lay twice; at most {} MiB of old places waited; {} of instances built again by us; {} built for tracing alone)",
                files[0],
                files[1],
                files[2] >> 20,
                files[3] >> 20,
                n(&c.twice),
                TWICE >> 20,
                n(&c.old_most) >> 20,
                n(&c.of_ours),
                n(&c.alone)
            )
        } else {
            String::new()
        };
        let small = if small_bench() {
            format!(" (one build needed {} KiB at the most; {} times the others had to wait for room, {} grew)", n(&c.bench_most) >> 10, n(&c.bench_full), n(&c.bench_grew))
        } else {
            String::new()
        };
        let stretch: u64 = self.dealt.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|s| s.1).sum();
        let ((taken, memory), (kept, pool)) = (self.structures.bytes(), self.pool.bytes());
        let lengths = match n(&c.lengths_kept) {
            0 => String::new(),
            kept => format!(" ({kept} lengths of packed triangles kept and not looked up)"),
        };
        let rested = self.beat.line();
        let skipped_unpacks = match (n(&c.ib_cached), n(&c.unpacked_shared)) {
            (0, 0) => String::new(),
            (ib, 0) => format!(" ({ib} cached indices reused)"),
            (0, shared) => format!(" ({shared} shared in batch)"),
            (ib, shared) => format!(" ({ib} cached indices reused, {shared} shared in batch)"),
        };
        let still_trace = if RAY_STILL_TRACE.is_in_place()
            || n(&c.still_trace_files) != 0
            || n(&c.still_trace_promoted) != 0
            || n(&c.still_trace_fallback) != 0
        {
            format!(
                " (still_trace: {} files without minimize-memory, {} static fast-build->fast-trace, {} kept for room)",
                n(&c.still_trace_files),
                n(&c.still_trace_promoted),
                n(&c.still_trace_fallback),
            )
        } else {
            String::new()
        };
        format!(
            "structures: {} built ({} of the game's files, {} in place of an update), {} brought up to date{lengths}{rested}, {} of instances ({} instances), {} made smaller; {} buffers unpacked{skipped_unpacks}, \
             {} triangles kept; {alive} there ({built} built), {} MiB in pieces of the engine's {} MiB, {} MiB in all with {} MiB of memory, triangles beside them {} of {} MiB; \
             {} sizes asked{}, {} taken, {} given back, {} without memory; {} of files copied to where they stay, {} MiB less, {} times there was no room for that{of_files}; still ones of the engine's: {} to be traced fast, {} to be built fast, {} neither{still_trace}; {} times one was named before it was built; at most in a frame since the last line: \
             {} materials (16384 fit), {} new of files; {} frames with as many new ones as may be; {} of the engine's {} MiB counted; \
             {} times a new one of files waited for room, at most {} in a frame; \
             the builds work in {} buffers of {} MiB{small}{}{}{}",
            n(&c.built),
            n(&c.of_files),
            n(&c.anew),
            n(&c.updated),
            n(&c.of_instances),
            n(&c.instances),
            n(&c.made_small),
            n(&c.unpacked),
            n(&c.triangles),
            pieces >> 20,
            stretch >> 20,
            taken >> 20,
            memory >> 20,
            kept >> 20,
            pool >> 20,
            n(&c.asked),
            if keeps_sizes() || RAY_BUILDS_FAST.is_in_place() { format!(" ({} of them known)", n(&c.known)) } else { String::new() },
            n(&c.taken),
            n(&c.given_back),
            n(&c.refused),
            n(&c.files_small),
            n(&c.files_less) >> 20,
            n(&c.no_room),
            n(&c.still[0]),
            n(&c.still[1]),
            n(&c.still[2]),
            n(&c.early),
            c.materials.swap(0, Relaxed),
            c.files_new.swap(0, Relaxed),
            n(&c.files_full),
            c.counted.swap(0, Relaxed) >> 20,
            n(&c.allowed) >> 20,
            n(&c.waited),
            c.waited_most.swap(0, Relaxed),
            n(&c.benches),
            n(&c.bench_bytes) >> 20,
            if self.normals { "; beside them are normals alone" } else { "" },
            if self.hold_freed {
                format!(
                    "; freed waiting: {} ({} MiB, peak {} MiB, {} released, {} evicted, {} empty scenes built)",
                    n(&c.held_now),
                    n(&c.held_bytes) >> 20,
                    n(&c.held_peak) >> 20,
                    n(&c.held_released),
                    n(&c.held_evicted),
                    n(&c.empty_scenes)
                )
            } else {
                String::new()
            },
            self.watch.as_ref().map(Watch::line).unwrap_or_default()
        )
    }
}

/// Card memory held by ray-tracing structures and their support buffers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RaysMemory {
    pub(crate) bvh: u64,
    pub(crate) triangles: u64,
    pub(crate) benches: u64,
    pub(crate) places: u64,
    pub(crate) other: u64,
}

impl RaysMemory {
    pub(crate) fn total(self) -> u64 {
        self.bvh + self.triangles + self.benches + self.places + self.other
    }
}

impl Rays {
    /// Bytes of card memory currently backed for ray-tracing structures, triangles/normals, build benches, and places.
    pub(crate) fn bytes_on_card(&self) -> RaysMemory {
        RaysMemory {
            bvh: self.structures.bytes().1,
            triangles: self.pool.bytes().1,
            benches: self.counts.bench_bytes.load(Relaxed),
            places: self.places.bytes(),
            other: self.ib_cache.as_ref().map_or(0, |c| c.bytes().1),
        }
    }
}

/// The engine's memory never begins at or above this (`system/memory.rs`).
const ENGINES: u64 = 1 << 40;

/// A range of the processor's addresses with nothing behind it, which Windows gives to nobody else.
struct Numbers(usize);

impl Numbers {
    fn keep(at: u64, bytes: u64) -> Option<Numbers> {
        // SAFETY: a reservation at a place of our choice. It fails where anything lies already.
        let got = unsafe { VirtualAlloc(Some(at as *const _), bytes as usize, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        (got != 0).then_some(Numbers(got))
    }
}

impl Drop for Numbers {
    fn drop(&mut self) {
        // SAFETY: our own reservation, with nothing committed in it.
        let _ = unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
    }
}

/// The structures' memory, at numbers the engine's own memory does not have.
///
/// The engine keeps both kinds of address in the same places: a structure of one of the game's files is named by where the file lies until there
/// is one of ours ([`Rays::holds`] tells them apart). The card counts its addresses by itself, from low numbers on like Windows does, so without
/// this a file can lie at the number of a structure. It then passes for one that is ours, gets no memory, and is never built.
fn apart(mut make: impl FnMut() -> Result<Field, String>) -> Result<(Field, Option<Numbers>), String> {
    // (Those that did not serve stay until there is one that does: the next would be made at the same place.)
    let mut others = Vec::new();
    loop {
        let field = make()?;
        let numbers = if field.va < ENGINES { Numbers::keep(field.va, field.span) } else { None };
        let (alone, tries) = (numbers.is_some() || field.va >= ENGINES, others.len());
        if alone || tries == 7 {
            tracing::info!("PC renderer: structures for rays lie at {:#x}, {tries} places were taken{}", field.va, if alone { "" } else { ", and so is this one" });
            return Ok((field, numbers));
        }
        others.push(field);
    }
}

/// Whether the card is one of NVIDIA's. (Its driver may stop for good where a structure that can be made smaller is brought up to date as one.)
fn of_nvidia(device: &ID3D12Device) -> bool {
    // SAFETY: plain queries.
    unsafe {
        let of = |f: IDXGIFactory4| f.EnumAdapterByLuid::<IDXGIAdapter1>(device.GetAdapterLuid())?.GetDesc1();
        CreateDXGIFactory1().and_then(of).is_ok_and(|d| d.VendorId == 0x10DE)
    }
}

/// What a structure takes on a card that builds none: the engine keeps memory for it, and nobody ever fills or reads it.
const NOBODY: u64 = 1024;

/// Builds a structure without instances, or with one distant triangle no ray reaches (`far`), and waits for it: its address.
fn empty(device: &ID3D12Device, own: &ID3D12Device5, queue: &ID3D12CommandQueue, structures: &Field, mapper: &Mapper, far: bool) -> Result<u64, String> {
    let far = if far { Some(Far::new(device, own, structures)?) } else { None };
    let of = far.as_ref().map_or_else(|| inputs(TOP, FAST_TRACE, 0, 0, &[]), Far::top);
    let [bytes, notes, _] = ask(own, &of);
    let at = structures.va + structures.take(bytes)?;
    let scratch = own_buffer(device, notes)?;
    // SAFETY: a list of our own with one build into memory of ours, run to its end before anything of it goes.
    unsafe {
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(err("an allocator"))?;
        let list: ID3D12GraphicsCommandList7 = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).map_err(err("a list"))?;
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: at,
            Inputs: of,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
        };
        if let Some(far) = &far {
            tracing::info!("PC renderer: rays without a scene walk a structure with one distant triangle (XIAOHU_NATIVE_RT_EMPTY_FAR)");
            far.build(&list);
        }
        list.BuildRaytracingAccelerationStructure(&desc, None);
        list.Close().map_err(err("the empty structure's list"))?;
        mapper.before(queue)?;
        queue.ExecuteCommandLists(&[Some(list.cast().map_err(err("a list"))?)]);
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err("a fence"))?;
        queue.Signal(&fence, 1).map_err(err("a signal"))?;
        fence.SetEventOnCompletion(1, Default::default()).map_err(err("a wait"))?;
        device.GetDeviceRemovedReason().map_err(err("the card, after an empty structure"))?;
    }
    Ok(at)
}

/// Resolves the active structure barrier mode from the static switch, GPU kind, and [`RAY_BUILDS_FAST`].
fn effective_waits_of(configured: Waits, radeon: Option<Radeon>, fast: bool) -> Waits {
    if configured != Waits::All || !fast {
        configured
    } else if radeon == Some(Radeon::Rdna2) {
        Waits::Own
    } else {
        Waits::Beside
    }
}

/// Minimum effective card memory (11 GiB) for auto-allocating the persistent dynamic BLAS `ib_cache` under
/// `RAY_BUILDS_FAST`; 6/8/10 GB cards keep zero-VRAM `update_scratch` caching unless `XIAOHU_NATIVE_BLAS_REFIT_CACHE=1`.
const IB_CACHE_MIN_VRAM: u64 = 11 << 30;

fn ib_cache_wanted(explicit: bool, fast_builds: bool, effective_vram: u64) -> bool {
    explicit || (fast_builds && effective_vram >= IB_CACHE_MIN_VRAM)
}

/// Whether new structures of files wait once the engine's room is full (`XIAOHU_NATIVE_RAYS_WAIT=0` turns it off).
pub(super) fn new_ones_wait() -> bool {
    crate::system::ram::on("XIAOHU_NATIVE_RAYS_WAIT")
}

#[path = "rays_ready.rs"]
mod ready;

#[path = "rays_far.rs"]
mod far;
use far::Far;

#[path = "rays_beat.rs"]
mod beat;
use beat::{Beat, RefitCull};
pub(super) use beat::{CULL_PIECE as FAR_CULL_PIECE, PIECE as FAR_PIECE};

#[path = "rays_turns.rs"]
mod turns;
use turns::Turns;

#[path = "rays_watch.rs"]
mod watch;
#[cfg(test)]
pub(super) use watch::TEST_WATCH;
pub(super) use watch::Watch;

#[cfg(test)]
#[path = "rays_tests.rs"]
mod tests;
